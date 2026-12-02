// Copied from profiles/pico2_audio_app/build.rs (the profile schema is shared; keep them in step).
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bakes an audio deployment profile into the firmware at build time.
//!
//! Reads the TOML file named by `OSRF_PROFILE` (set by the xtask from
//! `configs/<name>.toml`) and the key file named by `OSRF_KEYS_FILE`
//! (default `osrf-keys.toml`), validates them against the tables in
//! `core/link_mode` and `core/audio`, and emits `$OUT_DIR/config.rs` with
//! `ROLE` / `FREQUENCY_HZ` / `LINK` / `KEYS` that `src/main.rs` `include!`s.
//! The schema is in `configs/README.md`.
//!
//! Validation (all fatal): the role is `iem_tx` or `iem_rx`; every entry of
//! `link_modes` names a shipping mode; `[audio] mixes` is one of the four
//! layouts a block descriptor can name; every listed mode fits that layout
//! on the carrier; `labels` has one entry per mix; `mix` indexes the
//! layout; `listen` is a known preference.  Unknown keys are warnings; a
//! label that breaks the mix-name rule (`osrf_link_mode::label`: 1 to 8
//! characters of A-Z, a-z, 0-9, space and `-`) stops the build.
//!
//! With no `OSRF_PROFILE` set it builds a default (pack, `standard`, one
//! mono mix) and warns — use `cargo xtask run <profile>`.
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use osrf_link_mode::{layouts, Listen, Width};

const KNOWN_TOP: &[&str] = &[
    "app",
    "board",
    "role",
    "name",
    "keys",
    "link_modes",
    "frequency_khz",
    "tx_power_level",
    "diversity",
    "phy",
    "rate_match",
    "stream_crypto",
    "ui",
    "band_plans",
    "audio",
    "pinmap",
    "volume_pot",
    "volume_pot_reversed",
];
const KNOWN_AUDIO: &[&str] = &[
    "mixes",
    "labels",
    "mix",
    "listen",
    "carrier_mode",
    "input",
    "output",
    "routes",
];
/// `pinmap` names: the pack's pin maps (`src/pinmap.rs`); the first is the default.
const PINMAPS: &[&str] = &["breadboard", "protoboard"];
/// `[audio] output` names: the pack's playback codec.
const OUTPUTS: &[&str] = &["sgtl5000", "tlv320dac3100"];
/// `[audio] input` names → channels the capture delivers.
const INPUTS: &[(&str, usize)] = &[("i2s", 2), ("tone", 4), ("pcm1863", 2)];   // tone: four generated test tones, no codec (bench); pcm1863: the HiFiBerry Studio ADC, the rack its I2S master

/// Rust paths of the layouts, in [`layouts::ALL`] order (checked below).
const LAYOUT_CONSTS: [(&str, &[Width]); 4] = [
    ("DUAL_STEREO", &osrf_link_mode::DUAL_STEREO),
    ("QUAD_MONO", &osrf_link_mode::QUAD_MONO),
    ("SINGLE_STEREO", &osrf_link_mode::SINGLE_STEREO),
    ("SINGLE_MONO", &osrf_link_mode::SINGLE_MONO),
];
const LISTEN_NAMES: [(&str, &str); 5] = [
    ("stereo", "Stereo"),
    ("left", "Left"),
    ("right", "Right"),
    ("sum", "Sum"),
    ("mono", "Mono"),
];

/// FlexRAM banks (32 KB each, 16 in all) for code (ITCM) and for data and the stack (DTCM).
/// teensy4-bsp's runtime fixes 6 + 10, and the diversity pack's code had outgrown its 192 KB of
/// ITCM (~185 KB in release; a debug build, ~227 KB, did not link) while most of DTCM was a
/// 160 KB stack; with the codecs built in place the stack needs far less (2026-10-08), so code
/// gets two banks more.
const ITCM_BANKS: u32 = 8;
const DTCM_BANKS: u32 = 16 - ITCM_BANKS;
/// The stack (DTCM), unless `OSRF_TEENSY_STACK_SIZE` says otherwise.  Static analysis (each
/// interrupt level's deepest call chain, the levels nested by priority) put the diversity pack
/// at ~55 KB in release and ~75 KB in a debug build, the rack at ~20 KB (2026-10-08); the
/// pack's stats line reports the high-water mark on the board.  DTCM also holds the statics
/// (the diversity pack's are ~144 KB in release, ~160 KB in debug), so a larger stack fails
/// the debug link.
const STACK_SIZE: usize = 88 * 1024;

/// The Teensy 4 runtime: teensy4-bsp's own layout (its `rt` feature, off here) but for the
/// FlexRAM split and the stack.  Its own script name, so it cannot be confused with the bsp's
/// t4link.x if a build of several crates turns the bsp's `rt` on.
fn runtime() {
    use imxrt_rt::{Family, FlexRamBanks, Memory, RuntimeBuilder};
    // The M7 capacity bench (feature `m7-bench`, src/m7_bench.rs): its code is a fraction of the
    // rack's, so DTCM gets 12 banks for eight codec states, and `OSRF_M7_BENCH_RODATA=dtcm` puts
    // .rodata (every codec table) in DTCM instead of OCRAM behind the data cache.
    let bench = env::var("CARGO_FEATURE_M7_BENCH").is_ok();
    let rodata_dtcm = bench && env::var("OSRF_M7_BENCH_RODATA").is_ok_and(|v| v == "dtcm");
    let (itcm, dtcm) = if bench { (4, 12) } else { (ITCM_BANKS, DTCM_BANKS) };
    let mut rt = RuntimeBuilder::from_flexspi(Family::Imxrt1060, 1984 * 1024);
    if rodata_dtcm {
        rt.rodata(Memory::Dtcm);
    }
    rt.flexram_banks(FlexRamBanks { ocram: 0, itcm, dtcm })
        .heap(Memory::Ocram)
        .heap_size(16 * 1024)
        .heap_size_env_override("TEENSY4_HEAP_SIZE")
        .stack(Memory::Dtcm)
        .stack_size(STACK_SIZE)
        // not TEENSY4_STACK_SIZE: .cargo/config.toml sets that for the boards/teensy41 apps
        .stack_size_env_override("OSRF_TEENSY_STACK_SIZE")
        .vectors(Memory::Dtcm)
        .text(Memory::Itcm)
        .data(Memory::Dtcm)
        .bss(Memory::Dtcm)
        .uninit(Memory::Ocram)
        .linker_script_name("osrf_t4link.x")
        .build()
        .unwrap();
    if !rodata_dtcm {
        cold_code_to_ocram();
    }
    println!("cargo:rustc-link-arg=-Tosrf_t4link.x");
}

/// Crates whose code never runs on the audio or radio paths: the USB logger and its USB stack
/// (the debug log's transport; its interrupt and polls only move log bytes).  Their code goes to
/// OCRAM with the `.osrf_cold.*` sections (the frequency follow's, `cold-ocram`), out of the 256
/// KB of ITCM the pack's code had filled to the last 0.5 KB (2026-10-16).  Matched by archive
/// name, so only in builds without LTO (the `cargo xtask build` images); with fat LTO the code is
/// one object and stays in ITCM.
const COLD_CRATES: &[&str] = &["usb_device", "usbd_serial", "imxrt_usbd", "imxrt_log", "bbqueue"];

/// Put the cold code in `.rodata` (OCRAM, copied from flash at reset by imxrt-rt like the rest
/// of it, executable and cached there): the `.osrf_cold.*` sections and the [`COLD_CRATES`]'
/// `.text`.  Not `.xip` (run from flash): the walk trace (`src/walk_flash.rs`) erases and
/// programs the boot NOR with interrupts on, and code fetched from it then would stall or fault.
fn cold_code_to_ocram() {
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("osrf_t4link.x");
    let script = std::fs::read_to_string(&out).unwrap();
    let files: Vec<String> = COLD_CRATES.iter().map(|c| format!("*lib{c}-*.rlib:*")).collect();
    let files = files.join(" ");
    let text = "*(.text .text.*);";
    let rodata = "*(.rodata .rodata.*);";
    assert!(script.matches(text).count() == 1 && script.matches(rodata).count() == 1, "imxrt-rt's script changed");
    let script = script
        .replace(text, &format!("*(EXCLUDE_FILE({files}) .text EXCLUDE_FILE({files}) .text.*);"))
        .replace(rodata, &format!("*(.osrf_cold .osrf_cold.*);\n    {files_text}\n    {rodata}", files_text = COLD_CRATES.iter().map(|c| format!("*lib{c}-*.rlib:*(.text .text.*);")).collect::<Vec<_>>().join(" ")));
    // Async fn attributes apply to their constructors, not necessarily to generated
    // Future::poll functions after LTO. Select only control namespaces explicitly.
    // Put the existing .rodata output section first so it claims those input sections
    // before .text's wildcard. Startup still copies the same named RAM sections using
    // __si*/__s*/__e* symbols; no code runs from NOR during settings writes.
    let text_at=script.find("  .text :").expect("text section");
    let rodata_at=script.find("  .rodata :").expect("rodata section");
    let data_at=script.find("  .data :").expect("data section");
    assert!(text_at<rodata_at&&rodata_at<data_at);
    // walk_flash: the pack's walk-trace saves and replay (thread executor, never on the audio
    // path); with them in ITCM the OSRF_PACK_WALK_FLASH image overflowed it (2026-11-06)
    let cold_generated="*(.text.*panel_host* .text.*panel_layouts* .text.*rack_names* .text.*osrf_panel* .text.*osrf_mix_layout* .text.*osrf_app_audio_link6layout* .text.*walk_flash*);";
    let rodata=script[rodata_at..data_at].replace("    *(.osrf_cold .osrf_cold.*);",&format!("    {cold_generated}\n    *(.osrf_cold .osrf_cold.*);"));
    let script=format!("{}{}{}{}",&script[..text_at],rodata,&script[text_at..rodata_at],&script[data_at..]);
    std::fs::write(&out, script).unwrap();
}

/// The M7 capacity bench (feature `m7-bench`, with a rack config): the optional PCM excerpt it
/// encodes after the synthetic programme (`OSRF_M7_BENCH_PCM=<file>`, s16le stereo 48 kHz,
/// looped; copied to OUT_DIR, empty when unset).
fn m7_bench() {
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("m7_bench_input.pcm");
    match env::var("OSRF_M7_BENCH_PCM") {
        Ok(p) if !p.is_empty() => {
            println!("cargo:rerun-if-changed={p}");
            fs::copy(&p, &out).unwrap_or_else(|e| panic!("OSRF_M7_BENCH_PCM={p}: {e}"));
        }
        _ => fs::write(&out, []).unwrap(),
    }
}

fn main() {
    // Teensy 4 links with this crate's runtime script (the nRF board shares the target triple, so
    // the script is chosen per crate, as boards/teensy41/build.rs does)
    runtime();
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=OSRF_PROFILE");
    println!("cargo:rerun-if-env-changed=OSRF_KEYS_FILE");
    println!("cargo:rerun-if-env-changed=OSRF_M7_BENCH_RODATA");
    println!("cargo:rerun-if-env-changed=OSRF_M7_BENCH_PCM");
    m7_bench();
    println!("cargo:rerun-if-env-changed=OSRF_PANEL_PACKAGE");
    if env::var_os("CARGO_FEATURE_PANEL_UPDATE").is_some() {
        let path = PathBuf::from(env::var_os("OSRF_PANEL_PACKAGE")
            .expect("panel-update requires OSRF_PANEL_PACKAGE (.osp)"));
        let bytes = fs::read(&path).expect("read panel .osp package");
        assert!(bytes.len() >= 320 && bytes.len() <= 64 + 768 * 1024, "panel package size");
        assert_eq!(&bytes[..8], b"OSPUI001", "not a panel update package");
        println!("cargo:rerun-if-changed={}", path.display());
        let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
        fs::write(out.join("panel.osp"), bytes).unwrap();
    }

    for (i, (_, l)) in LAYOUT_CONSTS.iter().enumerate() {
        assert_eq!(layouts::id(l), Some(i as u8), "LAYOUT_CONSTS order");
    }

    let mut role = String::from("iem_rx");
    let mut name = String::new();
    let mut link_modes: Vec<String> = vec![String::from("standard")];
    let mut frequency_khz: i64 = 915_000;
    // `PA_PWR_LVL` (0..=127); None keeps the radio setup's level (0x20 in the 470 MHz tables)
    let mut tx_power_level: Option<i64> = None;
    let mut phy = String::from("sx126x");
    let mut carrier_mode = String::from(osrf_link_mode::carrier::DEFAULT.name());
    let mut diversity = false;
    let mut rate_match = true;
    let mut stream_crypto = String::from("chacha20poly1305");
    let mut ui = String::from("none");
    let mut band_plans: Vec<String> = Vec::new();
    let mut mixes: Vec<String> = vec![String::from("mono")];
    let mut labels: Option<Vec<String>> = None;
    let mut mix: i64 = 0;
    let mut listen = String::from("stereo");
    let mut input = String::from("i2s");
    let mut output = String::from("sgtl5000");
    let mut routes: Option<Vec<toml::Value>> = None;
    let mut pinmap: Option<String> = None;
    let mut volume_pot = false;
    let mut volume_pot_reversed = false;

    match env::var_os("OSRF_PROFILE") {
        Some(p) => {
            let path = PathBuf::from(p);
            println!("cargo:rerun-if-changed={}", path.display());
            let text = fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("OSRF_PROFILE {}: {e}", path.display()));
            let t: toml::Table = text
                .parse()
                .unwrap_or_else(|e| panic!("{}: invalid TOML: {e}", path.display()));
            for k in t.keys() {
                if !KNOWN_TOP.contains(&k.as_str()) {
                    println!(
                        "cargo:warning=OSRF: {}: unknown key `{k}` ignored",
                        path.display()
                    );
                }
            }
            if let Some(v) = t.get("pinmap").and_then(|v| v.as_str()) {
                pinmap = Some(v.to_string());
            }
            if let Some(v) = t.get("volume_pot").and_then(|v| v.as_bool()) {
                volume_pot = v;
            }
            if let Some(v) = t.get("volume_pot_reversed").and_then(|v| v.as_bool()) {
                volume_pot_reversed = v;
            }
            if let Some(v) = t.get("role").and_then(|v| v.as_str()) {
                role = v.to_string();
            }
            if let Some(v) = t.get("name").and_then(|v| v.as_str()) {
                name = v.to_string();
            }
            if let Some(v) = t.get("frequency_khz").and_then(|v| v.as_integer()) {
                frequency_khz = v;
            }
            if let Some(v) = t.get("tx_power_level").and_then(|v| v.as_integer()) {
                assert!((0..=127).contains(&v), "{}: tx_power_level = {v} is outside PA_PWR_LVL's 0..=127", path.display());
                tx_power_level = Some(v);
            }
            if let Some(v) = t.get("phy").and_then(|v| v.as_str()) {
                phy = v.to_string();
            }
            if let Some(v) = t.get("diversity").and_then(|v| v.as_bool()) {
                diversity = v;
            }
            if let Some(v) = t.get("rate_match").and_then(|v| v.as_bool()) {
                rate_match = v;
            }
            if let Some(v) = t.get("stream_crypto").and_then(|v| v.as_str()) {
                stream_crypto = v.to_string();
            }
            if let Some(v) = t.get("ui").and_then(|v| v.as_str()) {
                ui = v.to_string();
            }
            if let Some(arr) = t.get("band_plans").and_then(|v| v.as_array()) {
                band_plans = strings(arr, "band_plans", &path);
            }
            if let Some(arr) = t.get("link_modes").and_then(|v| v.as_array()) {
                link_modes = strings(arr, "link_modes", &path);
                assert!(
                    !link_modes.is_empty(),
                    "{}: link_modes is empty",
                    path.display()
                );
            }
            if let Some(a) = t.get("audio").and_then(|v| v.as_table()) {
                for k in a.keys() {
                    if !KNOWN_AUDIO.contains(&k.as_str()) {
                        println!(
                            "cargo:warning=OSRF: {}: unknown key `audio.{k}` ignored",
                            path.display()
                        );
                    }
                }
                if let Some(arr) = a.get("mixes").and_then(|v| v.as_array()) {
                    mixes = strings(arr, "audio.mixes", &path);
                }
                if let Some(arr) = a.get("labels").and_then(|v| v.as_array()) {
                    labels = Some(strings(arr, "audio.labels", &path));
                }
                if let Some(v) = a.get("mix").and_then(|v| v.as_integer()) {
                    mix = v;
                }
                if let Some(v) = a.get("listen").and_then(|v| v.as_str()) {
                    listen = v.to_string();
                }
                if let Some(v) = a.get("carrier_mode").and_then(|v| v.as_str()) {
                    carrier_mode = v.to_string();
                }
                if let Some(v) = a.get("input").and_then(|v| v.as_str()) {
                    input = v.to_string();
                }
                if let Some(v) = a.get("output").and_then(|v| v.as_str()) {
                    output = v.to_string();
                }
                if let Some(arr) = a.get("routes").and_then(|v| v.as_array()) {
                    routes = Some(arr.clone());
                }
            }
        }
        None => {
            println!(
                "cargo:warning=OSRF: OSRF_PROFILE not set — building default (iem_rx, standard, [\"mono\"]). \
                 Flash a real profile with `cargo xtask run <profile>`."
            );
        }
    }

    // ── validate against the real tables ─────────────────────────────────
    let role_variant = match role.as_str() {
        "iem_tx" => "IemTx",
        "iem_rx" => "IemRx",
        "mic_tx" | "mic_rx" => panic!("role = {role:?} is not implemented yet (plan §5.3 A7)"),
        other => panic!("role = {other:?}; expected iem_tx or iem_rx"),
    };
    assert!(
        (100_000..=1_100_000).contains(&frequency_khz),
        "frequency_khz = {frequency_khz} is outside the radios' range"
    );
    let stream_phy = match phy.as_str() {
        "sx126x" => false,
        "si446x_stream" => true,
        other => panic!("phy = {other:?}; expected sx126x or si446x_stream"),
    };
    if diversity && (!stream_phy || role != "iem_rx") {
        panic!("diversity = true needs phy = \"si446x_stream\" and role = \"iem_rx\" (the two-radio pack)");
    }
    // OSRF_PACK_GIG=1: the temporary gig pack (src/gig.rs; a private bench/gig-only exception,
    // Jacob 2026-10-18, never a product build).  Its sweep is group 1 of the Si4463
    // dual_gapless table, so only on that pack.
    println!("cargo:rerun-if-env-changed=OSRF_PACK_GIG");
    if env::var("OSRF_PACK_GIG").is_ok_and(|v| v == "1")
        && (role != "iem_rx" || !stream_phy || carrier_mode != "dual_gapless")
    {
        panic!("OSRF_PACK_GIG=1 is the Si4463 dual_gapless pack's (role = \"iem_rx\", phy = \"si446x_stream\", audio.carrier_mode = \"dual_gapless\")");
    }
    // the profile's gig code is compiled in only then (`osrf_audio::follow::gig::ON` reads the
    // same variable for the library crates)
    println!("cargo:rustc-check-cfg=cfg(osrf_gig)");
    // the RT1176 rack's cross-core NOR gate (nor_flash.rs, set by profiles/rt1176_rack_app/build.rs)
    println!("cargo:rustc-check-cfg=cfg(osrf_m4_nor)");
    if env::var("OSRF_PACK_GIG").is_ok_and(|v| v == "1") {
        println!("cargo:rustc-cfg=osrf_gig");
    }
    // The 150 KB framebuffer only exists in builds with a display: as a
    // static it would otherwise eat the RAM the main task's future is
    // built on (the rack hung silently at boot once the encoder core's
    // task pool joined it, 2026-09-14).
    println!("cargo:rustc-check-cfg=cfg(osrf_ui)");
    // a pack image holds the pack's code only, a rack image the rack's: the two together do
    // not fit the Teensy's ITCM and DTCM
    println!("cargo:rustc-check-cfg=cfg(osrf_pack)");
    if role == "iem_rx" {
        println!("cargo:rustc-cfg=osrf_pack");
    }
    if env::var("CARGO_FEATURE_M7_BENCH").is_ok() && role == "iem_rx" {
        panic!("the m7-bench feature replaces a rack image's main: build it with a rack config (role = \"iem_tx\")");
    }
    // the pack's pin map (src/pinmap.rs); a rack keeps its pins in main.rs
    let values: Vec<String> = PINMAPS.iter().map(|m| format!("\"{m}\"")).collect();
    println!("cargo:rustc-check-cfg=cfg(osrf_pinmap, values({}))", values.join(", "));
    if role == "iem_rx" {
        let m = pinmap.clone().unwrap_or_else(|| PINMAPS[0].to_string());
        if !PINMAPS.contains(&m.as_str()) {
            panic!("pinmap = {m:?} is not a pin map (have: {}); add one in src/pinmap.rs", PINMAPS.join(", "));
        }
        println!("cargo:rustc-cfg=osrf_pinmap=\"{m}\"");
    } else if let Some(m) = &pinmap {
        panic!("pinmap = {m:?}: pin maps are for the pack (role = \"iem_rx\"); the rack's pins are in src/main.rs");
    }
    if ui != "none" {
        println!("cargo:rustc-cfg=osrf_ui");
    }
    // the volume pot (the pin map's `Vol` wiper on ADC1, the TLV320DAC3100's DAC digital
    // volume): its code is in the images that have one only
    println!("cargo:rustc-check-cfg=cfg(osrf_volume_pot)");
    if volume_pot {
        if role != "iem_rx" || output != "tlv320dac3100" {
            panic!("volume_pot = true needs role = \"iem_rx\" and [audio] output = \"tlv320dac3100\" (the pot sets the TLV320DAC3100's headphone volume)");
        }
        println!("cargo:rustc-cfg=osrf_volume_pot");
    }
    // a pot wired with its ends swapped (the off end on 3.3 V): the readings are turned round,
    // so the off end is still the quiet end, without rewiring
    println!("cargo:rustc-check-cfg=cfg(osrf_volume_pot_reversed)");
    if volume_pot_reversed {
        if !volume_pot {
            panic!("volume_pot_reversed = true needs volume_pot = true");
        }
        println!("cargo:rustc-cfg=osrf_volume_pot_reversed");
    }
    // the Studio ADC's control code is in the images that use it only
    println!("cargo:rustc-check-cfg=cfg(osrf_input_pcm1863)");
    if input == "pcm1863" {
        println!("cargo:rustc-cfg=osrf_input_pcm1863");
    }
    let (ui_pack, ui_rack) = match ui.as_str() {
        "none" => (false, false),
        "pack" => (true, false),
        "rack" => (false, true),
        other => panic!("ui = {other:?}; expected none, pack or rack"),
    };
    if ui_pack && (!stream_phy || role != "iem_rx") {
        panic!("ui = \"pack\" needs phy = \"si446x_stream\" and role = \"iem_rx\" (the display shares the SX1262's pins)");
    }
    if ui_rack && (!stream_phy || role != "iem_tx") {
        panic!("ui = \"rack\" needs phy = \"si446x_stream\" and role = \"iem_tx\" (the display shares the SX1262's pins)");
    }
    let slots_lit = match input.as_str() {
        "i2s" => "&[osrf_audio::input::Slot { name: \"Analog 1\", channels: 2 }]",
        "tone" => "&[osrf_audio::input::Slot { name: \"Tone\", channels: 4 }]",
        "pcm1863" => "&[osrf_audio::input::Slot { name: \"Studio ADC\", channels: 2 }]",
        _ => "&[]",
    };
    // `dual` and `dual_raw` (control blocks in place of audio blocks) were retired 2026-10-16
    // and are refused by name (`osrf_link_mode::carrier`)
    let carrier = osrf_link_mode::carrier::CarrierMode::parse(&carrier_mode).unwrap_or_else(|e| panic!("{e}"));
    let stream_config = carrier.stream_config();
    // only the Si4463 stream carriers carry the control bit; the SX1262 bench keeps its control periods
    let in_band_control = stream_phy && carrier.in_band_control();
    // the carrier's declared width, for the boot's clock-harmonic check (`osrf_clock_plan`):
    // the dual carrier's 1.3 MHz (`osrf_link_mode::CARRIER_KHZ`), the narrow one's ~0.9 MHz
    // (`osrf_radio_si446x::Setup::NARROW_470`, docs/regulatory/wmas_mask_check.md)
    let carrier_khz = if carrier_mode == "narrow" { 900 } else { osrf_link_mode::CARRIER_KHZ };
    // Nothing transmits below 470.000 MHz, carrier edges included (Jacob 2026-10-14): the
    // carrier's occupied width comes from its channel-plan table (`channel_plans/<hardware set>/us_part15/`).
    if stream_phy {
        let chan_profile = if carrier_mode == "narrow" { "si4463_narrow" } else { "si4463_dual_gapless" };
        // The floor is the table's: the widest known edge (-40 dB skirt included) 100 kHz above.
        let t = osrf_chanplan_tables::table("us_part15", chan_profile)
            .unwrap_or_else(|| panic!("no channel_plans/{}/us_part15/{chan_profile}.toml", osrf_chanplan_tables::HW_SET));
        assert!(
            t.above_floor(frequency_khz as u32),
            "frequency_khz = {frequency_khz}: the {carrier_mode} carrier's widest edge would come within the \
             margin of 470.000 MHz (nothing transmits under 470, -40 dB skirt included; the lowest centre is {} kHz)",
            t.lowest_khz
        );
    }

    let widths: Vec<Width> = mixes
        .iter()
        .map(|m| match m.as_str() {
            "stereo" => Width::Stereo,
            "mono" => Width::Mono,
            other => panic!("audio.mixes entry {other:?}; expected \"stereo\" or \"mono\""),
        })
        .collect();
    let layout_idx = layouts::id(&widths).unwrap_or_else(|| {
        panic!(
            "audio.mixes = {mixes:?} is not a row of the layout table (docs/link/layouts_any.md); \
             at 1 Mb/s any order of up to four mono mixes or a stereo and up to two mono mixes, or two stereo"
        )
    }) as usize;
    // the 2026 layouts by their constants (the generated code as before), any other row as a
    // literal of its widths
    let (layout_const, layout): (String, &[Width]) = match LAYOUT_CONSTS.get(layout_idx) {
        Some((c, l)) => (format!("osrf_link_mode::{c}"), l),
        None => (
            format!(
                "[{}]",
                widths
                    .iter()
                    .map(|w| if *w == Width::Stereo { "osrf_link_mode::Width::Stereo" } else { "osrf_link_mode::Width::Mono" })
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            layouts::by_id(layout_idx as u8).unwrap(),
        ),
    };

    let mut mode_consts: Vec<String> = Vec::new();
    if carrier_mode == "narrow" && layout.len() != 1 {
        panic!("audio.carrier_mode = \"narrow\" carries one stereo mix; audio.mixes = {mixes:?}");
    }
    for m in &link_modes {
        let mode = osrf_link_mode::by_name(m).unwrap_or_else(|| {
            panic!(
                "link_modes entry {m:?} is not a shipping mode (have: {})",
                osrf_link_mode::MENU
                    .iter()
                    .map(|m| m.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        });
        // Native layout selection can retain overflow mixes inactive. Only the
        // boot mode must fit the boot layout; alternatives must fit a registered
        // row of the same carrier. Legacy fixed-layout profiles keep the guard.
        let native_alternative = env::var_os("CARGO_FEATURE_NATIVE_LAYOUT").is_some()
            && role == "iem_tx" && phy == "si446x_stream" && m != &link_modes[0];
        assert!(
            native_alternative || mode.fits(layout),
            "link mode {m:?} needs {} kb/s for layout {mixes:?}; the carrier is {} kb/s",
            mode.air_bits_per_second(layout) / 1000,
            osrf_link_mode::AIR_BITS_PER_SECOND / 1000
        );
        assert!(
            if native_alternative {
                osrf_link_mode::layouts::offered(mode, &osrf_link_mode::radio::SI4463_DUAL_1M).next().is_some()
            } else {
                osrf_link_mode::profiles::find(mode, layout).is_some()
            },
            "link mode {m:?} has no link profile for layout {mixes:?}"
        );
        let c = m.to_ascii_uppercase();
        assert!(!mode_consts.contains(&c), "link_modes lists {m:?} twice");
        mode_consts.push(c);
    }

    let labels = labels.unwrap_or_else(|| (1..=layout.len()).map(|i| format!("Mix {i}")).collect());
    assert_eq!(
        labels.len(),
        layout.len(),
        "audio.labels has {} entries for {} mixes",
        labels.len(),
        layout.len()
    );
    // the mix-name rule the control API and the labels block use (`osrf_link_mode::label`)
    let labels: Vec<String> = labels
        .iter()
        .map(|l| match osrf_link_mode::label::check(l) {
            Ok(t) => t.to_string(),
            Err(e) => panic!("audio.labels entry {l:?}: {} (the mix-name rule, configs/README.md)", e.message()),
        })
        .collect();

    assert!(
        (0..layout.len() as i64).contains(&mix),
        "audio.mix = {mix} but the layout has {} mixes",
        layout.len()
    );
    let stream_crypto_variant = match stream_crypto.as_str() {
        "aes128" => "Aes128",
        "sha256" => "Sha256",
        "chacha20poly1305" => "ChaCha20Poly1305",
        other => panic!("stream_crypto = \"{other}\": expected aes128, sha256 or chacha20poly1305"),
    };
    let listen_variant = LISTEN_NAMES
        .iter()
        .find(|(n, _)| *n == listen)
        .map(|(_, v)| *v)
        .unwrap_or_else(|| {
            panic!("audio.listen = {listen:?}; expected stereo, left, right, sum or mono")
        });
    if !Listen::selectable(layout[mix as usize]) && listen != "mono" && listen != "stereo" {
        println!(
            "cargo:warning=OSRF: audio.listen = {listen:?} on a mono mix plays mono (Listen::resolve)"
        );
    }

    // ── rack inputs and routes ───────────────────────────────────────────
    let input_channels = INPUTS
        .iter()
        .find(|(n, _)| *n == input)
        .map(|(_, c)| *c)
        .unwrap_or_else(|| {
            panic!(
                "audio.input = {input:?}; expected one of {:?}",
                INPUTS.iter().map(|(n, _)| *n).collect::<Vec<_>>()
            )
        });
    let input_tone = input == "tone";
    let input_pcm1863 = input == "pcm1863";
    assert!(OUTPUTS.contains(&output.as_str()), "audio.output = {output:?}; expected one of {OUTPUTS:?}");
    let output_tlv320dac3100 = output == "tlv320dac3100";
    let routes_lit = match &routes {
        None => format!(
            "osrf_audio::input::default_routes(&{layout_const}, {input_channels})"
        ),
        Some(arr) => {
            assert_eq!(
                arr.len(),
                layout.len(),
                "audio.routes has {} entries for {} mixes",
                arr.len(),
                layout.len()
            );
            let mut entries: Vec<String> = arr
                .iter()
                .enumerate()
                .map(|(i, v)| route_literal(i, v, layout[i], &input, input_channels))
                .collect();
            while entries.len() < osrf_audio::MAX_MIXES {
                entries.push(String::from("osrf_audio::input::Route::SILENT"));
            }
            format!("[{}]", entries.join(", "))
        }
    };

    // ── band plans: the Channel / Scan menus' lists, as the T114 builds
    // them (`profiles/t114_ui_app/build.rs`): registry order is the sorted
    // `band_plans/*.toml` stems, matching `core/ui/build.rs`.
    let plans_dir = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../band_plans");
    println!("cargo:rerun-if-changed={}", plans_dir.display());
    let mut registry: Vec<String> = fs::read_dir(&plans_dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", plans_dir.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("toml"))
        .map(|p| p.file_stem().unwrap().to_str().unwrap().to_string())
        .collect();
    registry.sort();
    if band_plans.is_empty() {
        band_plans.push(String::from(if stream_phy { "band470" } else { "ism915" }));
    }
    let mut plan_indices: Vec<usize> = Vec::new();
    for entry in &band_plans {
        let matched: Vec<usize> = if let Some(prefix) = entry.strip_suffix('*') {
            registry
                .iter()
                .enumerate()
                .filter(|(_, id)| id.starts_with(prefix))
                .map(|(i, _)| i)
                .collect()
        } else {
            match registry.iter().position(|id| id == entry) {
                Some(i) => vec![i],
                None => panic!(
                    "band_plans entry {entry:?} matches no band_plans/<id>.toml (have: {})",
                    registry.join(", ")
                ),
            }
        };
        if matched.is_empty() {
            panic!("band_plans glob {entry:?} matched nothing");
        }
        for i in matched {
            if !plan_indices.contains(&i) {
                plan_indices.push(i);
            }
        }
    }
    let plans_lit = plan_indices
        .iter()
        .map(|i| format!("osrf_ui::BandPlan({i})"))
        .collect::<Vec<_>>()
        .join(", ");

    let (keys, active, device_id) = read_keys();

    // ── emit ──────────────────────────────────────────────────────────────
    let modes_lit = mode_consts
        .iter()
        .map(|c| format!("&osrf_link_mode::{c}"))
        .collect::<Vec<_>>()
        .join(", ");
    let labels_lit = labels
        .iter()
        .map(|l| format!("{l:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut keys_lit = String::new();
    for (n, k) in &keys {
        keys_lit.push_str(&format!("        ({n:?}, {}),\n", byte_array_literal(k)));
    }
    let generated = format!(
        "// @generated by build.rs\n\
         pub const ROLE: osrf_app_audio_link::Role = osrf_app_audio_link::Role::{role_variant};\n\
         pub const FREQUENCY_HZ: u32 = {frequency_hz};\n\
         /// The carrier's declared (occupied) width, kHz: `audio.carrier_mode`'s.\n\
         pub const CARRIER_KHZ: u32 = {carrier_khz};\n\
         pub const TX_POWER_LEVEL: Option<u8> = {tx_power_level};\n\
         /// `phy = \"si446x_stream\"`: the Si4463 in direct mode instead of the SX1262.\n\
         pub const STREAM_PHY: bool = {stream_phy};\n\
         /// `diversity = true`: the two-radio pack (`resources_diversity_pack`).\n\
         pub const DIVERSITY: bool = {diversity};\n\
         /// `ui = \"pack\"`: display and joystick, the live pack UI.\n\
         pub const UI_PACK: bool = {ui_pack};\n\
         /// `ui = \"rack\"`: display and joystick, the live rack UI.\n\
         pub const UI_RACK: bool = {ui_rack};\n\
         /// The rack's input modules, as the UI names them (`[audio] input`).\n\
         pub const INPUT_SLOTS: &[osrf_audio::input::Slot] = {slots_lit};\n\
         pub const STREAM_CONFIG: osrf_phy_si446x_stream::StreamConfig = osrf_phy_si446x_stream::StreamConfig {{\n\
         \x20   setup: osrf_radio_si446x::Setup {{ frequency_hz: {frequency_hz}, ..osrf_radio_si446x::Setup::{stream_config} }},\n\
         \x20   ..osrf_phy_si446x_stream::StreamConfig::{stream_config}\n\
         }};\n\
         /// `band_plans`: the Channel / Scan menus' plans, first is the boot plan.\n\
         pub const BAND_PLANS: &[osrf_ui::BandPlan] = &[{plans_lit}];\n\
         /// `[audio] input`: channels the rack's capture delivers.\n\
         pub const INPUT_CHANNELS: usize = {input_channels};\n\
         /// `[audio] input = \"tone\"`: generated test tones instead of the codec (rack bench without a shield).\n\
         pub const INPUT_TONE: bool = {input_tone};\n\
         /// `[audio] input = \"pcm1863\"`: a PCM1863 ADC (the HiFiBerry Studio ADC) at I2C 0x4A, the rack\n\
         /// its I2S master (no MCLK: the ADC's PLL runs from BCK).\n\
         pub const INPUT_PCM1863: bool = {input_pcm1863};\n\
         /// `[audio] output = \"tlv320dac3100\"`: the pack plays through a TLV320DAC3100 (the Adafruit\n\
         /// board, reset on pin 22) instead of the Audio Shield's SGTL5000.\n\
         pub const OUTPUT_TLV320DAC3100: bool = {output_tlv320dac3100};\n\
         /// `[audio] routes`: which input channels feed each mix at boot.\n\
         pub const ROUTES: osrf_audio::input::Routes = {routes_lit};\n\
         pub const LINK: osrf_app_audio_link::LinkConfig = osrf_app_audio_link::LinkConfig {{\n\
         \x20   name: {name:?},\n\
         \x20   modes: &[{modes_lit}],\n\
         \x20   layout: &{layout_const},\n\
         \x20   labels: &[{labels_lit}],\n\
         \x20   mix: {mix},\n\
         \x20   listen: osrf_link_mode::Listen::{listen_variant},\n\
         \x20   rate_match: {rate_match},\n\
         \x20   stream_crypto: osrf_app_audio_link::StreamKind::{stream_crypto_variant},\n\
         \x20   in_band_control: {in_band_control},\n\
         }};\n\
         pub const KEYS: osrf_app_audio_link::KeyStore = osrf_app_audio_link::KeyStore {{\n\
         \x20   keys: &[\n{keys_lit}    ],\n\
         \x20   active: {active},\n\
         \x20   device_id: {device_id},\n\
         }};\n",
        frequency_hz = frequency_khz * 1000,
        tx_power_level = match tx_power_level { Some(l) => format!("Some({l})"), None => String::from("None") },
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("config.rs"), generated).unwrap();
}

/// One `audio.routes` entry: `[l, r]` for a stereo mix, `[ch]` for a mono
/// one (or `[ch]` to feed a stereo mix one channel on both ears), or the
/// string `"none"` for silence.
fn route_literal(
    mix: usize,
    v: &toml::Value,
    width: Width,
    input: &str,
    channels: usize,
) -> String {
    if v.as_str() == Some("none") {
        return String::from("osrf_audio::input::Route::SILENT");
    }
    let chans: Vec<i64> = v
        .as_array()
        .unwrap_or_else(|| panic!("audio.routes[{mix}] = {v:?}; expected [l, r], [ch] or \"none\""))
        .iter()
        .map(|c| {
            c.as_integer()
                .unwrap_or_else(|| panic!("audio.routes[{mix}] = {v:?}; channels are integers"))
        })
        .collect();
    for c in &chans {
        assert!(
            (0..channels as i64).contains(c),
            "audio.routes[{mix}] names channel {c}; audio.input = {input:?} has channels 0..{channels}"
        );
    }
    match (width, chans.as_slice()) {
        (_, [ch]) => format!("osrf_audio::input::Route::mono({ch})"),
        (Width::Stereo, [l, r]) => format!("osrf_audio::input::Route::stereo({l}, {r})"),
        (Width::Mono, [_, _]) => {
            panic!("audio.routes[{mix}] = {v:?} names two channels for a mono mix; use [ch]")
        }
        _ => panic!("audio.routes[{mix}] = {v:?}; expected [l, r], [ch] or \"none\""),
    }
}

fn strings(arr: &[toml::Value], key: &str, path: &Path) -> Vec<String> {
    arr.iter()
        .map(|v| {
            v.as_str()
                .unwrap_or_else(|| panic!("{}: {key} entries must be strings", path.display()))
                .to_string()
        })
        .collect()
}

/// The key store: (display name, key) pairs, the active index, and the
/// device id.  Same file format as `profiles/t114_ui/build.rs` reads
/// (`osrf-keys.toml.example`); no file bakes a TEST key and warns.
fn read_keys() -> (Vec<(String, [u8; 32])>, usize, u32) {
    let manifest = env::var("CARGO_MANIFEST_DIR").unwrap();
    let key_path = env::var_os("OSRF_KEYS_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(&manifest).join("../../osrf-keys.toml"));
    println!("cargo:rerun-if-changed={}", key_path.display());

    let mut keys: Vec<(String, [u8; 32])> = Vec::new();
    let mut device_id: u32 = 1;
    let mut active: Option<String> = None;
    match fs::read_to_string(&key_path) {
        Ok(content) => {
            let tbl: toml::Table = content
                .parse()
                .unwrap_or_else(|e| panic!("{}: invalid TOML: {e}", key_path.display()));
            if let Some(v) = tbl.get("device_id").and_then(|v| v.as_integer()) {
                device_id = u32::try_from(v).unwrap_or_else(|_| {
                    panic!("{}: device_id out of u32 range", key_path.display())
                });
            }
            active = tbl.get("active").and_then(|v| v.as_str()).map(String::from);
            for (table_name, val) in &tbl {
                if matches!(table_name.as_str(), "device_id" | "active") {
                    continue;
                }
                let Some(t) = val.as_table() else {
                    println!(
                        "cargo:warning=OSRF: {} top-level `{table_name}` is not a key table — ignored.",
                        key_path.display()
                    );
                    continue;
                };
                let display = t
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(table_name)
                    .to_string();
                keys.push((display, parse_hex32(t, table_name, &key_path)));
            }
            if keys.is_empty() {
                println!(
                    "cargo:warning=OSRF: {} has no key tables — baking a TEST key. NOT FOR PRODUCTION.",
                    key_path.display()
                );
            }
        }
        Err(_) => {
            println!(
                "cargo:warning=OSRF: no key file at {} (set OSRF_KEYS_FILE or create osrf-keys.toml) — \
                 baking TEST key [0x42;32]. NOT FOR PRODUCTION.",
                key_path.display()
            );
        }
    }
    if keys.is_empty() {
        keys.push((String::from("Test"), [0x42u8; 32]));
    }
    let active_idx = match &active {
        Some(n) => keys
            .iter()
            .position(|(k, _)| k == n)
            .unwrap_or_else(|| panic!("{}: active = {n:?} matches no key", key_path.display())),
        None => 0,
    };
    (keys, active_idx, device_id)
}

fn parse_hex32(t: &toml::Table, slot: &str, path: &Path) -> [u8; 32] {
    let hex = t
        .get("hex")
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("{}: key `{slot}` has no `hex`", path.display()));
    assert_eq!(
        hex.len(),
        64,
        "{}: key `{slot}`: hex must be 64 chars (32 bytes)",
        path.display()
    );
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16)
            .unwrap_or_else(|_| panic!("{}: key `{slot}`: bad hex at byte {i}", path.display()));
    }
    out
}

fn byte_array_literal(k: &[u8; 32]) -> String {
    let inner = k
        .iter()
        .map(|b| format!("{b:#04x}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{inner}]")
}
