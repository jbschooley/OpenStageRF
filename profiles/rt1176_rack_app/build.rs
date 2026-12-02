// SPDX-License-Identifier: AGPL-3.0-or-later
//! The RT1176 runtime (imxrt-rt's linker script for the 1170 booting from FlexSPI1, as
//! `profiles/rt1176_audio_app/build.rs` builds it) and the rack profile baked in at build time.
//!
//! The profile schema is the Teensy/Pico audio apps' (`configs/README.md`), the rack's part of
//! it: this generator is `profiles/teensy41_audio_app/build.rs` cut down to one rack on one
//! Si4463 in direct mode (keep the two in step).  Reads the TOML file named by `OSRF_PROFILE`
//! and the key file named by `OSRF_KEYS_FILE` (default `osrf-keys.toml`), validates them
//! against `core/link_mode` and `core/audio`, and writes `$OUT_DIR/config.rs` (`LINK`, `KEYS`,
//! `ROUTES`, `STREAM_CONFIG`, ...), which `src/main.rs` includes.
//!
//! Keys besides the shared ones: `pinmap` (only `visioncb`: the headers of SoMLabs' carrier,
//! `osrf_board_rt1176::pinmap::visioncb`) and `log` (only `usb`: the log port is also the
//! firmware-update port, `src/update.rs` of the bring-up app).
//!
//! Validation (all fatal): `role = "iem_tx"`, `phy = "si446x_stream"`, `[audio] input` is
//! `pcm1863` or `tone`; every `link_modes` entry names a shipping mode that fits the layout;
//! `labels` one per mix; routes name the input's channels.
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use osrf_audio::control::LABEL_LEN;
use osrf_link_mode::{layouts, Width};

const KNOWN_TOP: &[&str] = &[
    "app",
    "board",
    "role",
    "name",
    "keys",
    "link_modes",
    "frequency_khz",
    "tx_power_level",
    "phy",
    "rate_match",
    "stream_crypto",
    "audio",
    "pinmap",
    "log",
];
const KNOWN_AUDIO: &[&str] = &["mixes", "labels", "carrier_mode", "input", "routes"];
/// `[audio] input` names -> channels the capture delivers: two Studio ADCs (stereo each, the
/// rack their I2S master on FlexIO2; either may be absent, its pair then silence) or four
/// generated tones (bench, no ADC).
const INPUTS: &[(&str, usize)] = &[("pcm1863", 4), ("tone", 4)];
/// Channels the default routes walk: ADC 1's only for `pcm1863`, so every mix hears ADC 1 unless
/// the profile or the saved settings route it to ADC 2 (`src/main.rs` `boot_routes` moves them
/// to ADC 2 when only ADC 2 runs).
const DEFAULT_ROUTE_CHANNELS: &[(&str, usize)] = &[("pcm1863", 2)];

/// Rust paths of the layouts, in [`layouts::ALL`] order (checked below).
const LAYOUT_CONSTS: [(&str, &[Width]); 4] = [
    ("DUAL_STEREO", &osrf_link_mode::DUAL_STEREO),
    ("QUAD_MONO", &osrf_link_mode::QUAD_MONO),
    ("SINGLE_STEREO", &osrf_link_mode::SINGLE_STEREO),
    ("SINGLE_MONO", &osrf_link_mode::SINGLE_MONO),
];

/// The VisionSOM's QSPI NOR (W25Q128FW, `osrf-board-rt1176` `fcb`).
const FLASH_BYTES: usize = 16 * 1024 * 1024;
/// The stack (DTCM).  The Teensy rack's deepest chain was ~20 KB by static analysis
/// (2026-10-08; `profiles/teensy41_audio_app/build.rs`); this is 3x that.
/// `OSRF_RT1176_STACK_SIZE` overrides it.
const STACK_SIZE: usize = 64 * 1024;

fn runtime() {
    use imxrt_rt::{Family, Memory, RuntimeBuilder};
    // The 1170's FlexRAM at its fuse default (256 KB ITCM, 256 KB DTCM; changing the split
    // wrongly would leave a board with no debugger unbootable, CAPACITY.md), plus OCRAM.
    // Code runs from ITCM (copied from the NOR at boot: nothing runs from the NOR afterwards,
    // DUAL_CORE_PLAN DC3), the stack, data, the codec states and tables (.rodata) in DTCM;
    // `.uninit` (the codecs, the radio TX DMA buffer; the I2S DMA ring is in DTCM since the
    // shaped encoders, `.dtcm_dma`) in OCRAM.  Not .rodata in OCRAM: it
    // lands at OCRAM1's start, which the boot ROM's NOR API overwrites (0x2024_0000..0x2024_02FF,
    // measured, profiles/rt1176_audio_app/README.md) while a USB update writes the NOR.  First
    // build (2026-10-15): DTCM ~221 of 256 KB (stack 64, .bss 118, .rodata 34), ITCM 136 KB.
    RuntimeBuilder::from_flexspi(Family::Imxrt1170, FLASH_BYTES)
        .text(Memory::Itcm)
        .vectors(Memory::Dtcm)
        .rodata(Memory::Dtcm)
        .data(Memory::Dtcm)
        .bss(Memory::Dtcm)
        .uninit(Memory::Ocram)
        .stack(Memory::Dtcm)
        .stack_size(STACK_SIZE)
        .stack_size_env_override("OSRF_RT1176_STACK_SIZE")
        .heap(Memory::Dtcm)
        .heap_size(0)
        .linker_script_name("osrf_rt1176rack.x")
        .build()
        .unwrap();
    println!("cargo:rustc-link-arg=-Tosrf_rt1176rack.x");
}

/// The M7's OCRAM code region: the OCRAM1 ECC bank, 64 KiB at 0x2034_0000, plain RAM while the
/// OCRAM ECC is off ("When ECC function is disabled, ECC OCRAM can be also used to store data",
/// the i.MX RT1170 data sheet, MECC64; imxrt-rt counts it in the 1170's 1.25 MB of OCRAM; nothing
/// in these images turns the ECC on).  The rest of OCRAM is taken (`src/ocram_code.rs` has the
/// map).  Inside the strict MPU map's OCRAM region (Normal write-back, executable), so cached by
/// both caches; outside the boot ROM NOR driver's scratch (0x2024_0000..0x2024_02FF).
const OCRAM_CODE_ADDR: u32 = 0x2034_0000;
/// 128 KiB since 2026-10-27 (was 64): OCRAM1's ECC bank and OCRAM2's after it
/// (0x2035_0000..0x2035_FFFF, plain RAM too while the ECC is off; `ocram_code::load` reads the
/// whole copy back and panics if it is not), for the signed firmware package's check (src/pkg.rs:
/// the Ed25519 verify, its tables and state).
const OCRAM_CODE_BYTES: u32 = 128 * 1024;

/// What runs from [`OCRAM_CODE_ADDR`] instead of ITCM, by input section name (`.text.` and the
/// mangled name: with fat LTO there is one object, so not by crate archive as the Teensy's
/// `COLD_CRATES`).  None of it is reached from the audio, radio, I2S, DMA, interrupt, USB or
/// one-clock paths or from the panic and fault handlers (checked on the call graph of the
/// 2026-10-26 build): the settings store (`rack_names` and its `Cold` futures, `osrf_persist`,
/// the mix layout record, the NOR driver), the rack image updater's staging, check and inflate
/// (`write_staged`, `update`, `zimage`, `miniz_oxide`), the staged update's stepped checks and its
/// confirmation (`staged`, the `check_step`s, `osrf_panel::update`'s package check; sha2 stays,
/// below), the Pico panel update job, and the saved
/// mixes' restore at the encoder's start (`restore_mixes`).  Kept in ITCM although cold:
/// `update::reset` and `serial_downloader` (the panic path's), `pico_update::on_host_bytes` (the
/// USB receive callback), `osrf_mix_layout`'s other functions (the encoder loop's layout
/// service), the panel status code (the control task shares the encoder's executor) and sha2
/// (the stream cipher's).
const OCRAM_CODE: &[&str] = &[
    ".osrf_cold",
    ".osrf_cold.*",
    ".text.*rack_names*",
    ".text.*12osrf_persist*",
    ".text.*osrf_persist..*",
    ".text.*15osrf_mix_layout6record*",
    ".text.*osrf_mix_layout..record*",
    ".text.*9nor_flash*",
    // the event log in the NOR (src/rack_log.rs): its task, scan, replay and record code
    ".text.*8rack_log*",
    ".text.*rack_log..*",
    ".rodata.*8rack_log*",
    ".text.*12write_staged*",
    ".text.*6update12check_staged*",
    ".text.*6update12poll_timeout*",
    ".text.*6update9reply_hex*",
    ".text.*6update7pending*",
    ".text.*6zimage*",
    ".text.*miniz_oxide*",
    ".text.*11pico_update4poll*",
    ".text.*11pico_update6handle*",
    ".text.*11pico_update5queue*",
    ".text.*11pico_update11queue_empty*",
    ".text.*11pico_update6finish*",
    ".text.*11pico_update4Line*",
    ".text.*pico_update..*",
    ".text.*9panel_job*",
    // a staged update's receive-time checks and its confirmation (staged.rs, FU16): stepped
    // from the USB task with a time budget, never from an interrupt
    ".text.*6staged*",
    ".text.*6update10check_step*",
    ".text.*6update12drop_waiting*",
    ".text.*6update12lock_waiting*",
    ".text.*11pico_update10check_step*",
    ".text.*11pico_update7checked*",
    ".text.*11pico_update12drop_waiting*",
    ".text.*11pico_update12lock_waiting*",
    ".text.*11pico_update3say*",
    ".text.*10osrf_panel6update*",
    // the M4's restart (its task, the copies, the rules)
    ".text.*10m4_restart*",
    ".text.*m4_restart..*",
    ".text.*15osrf_rt1176_ipc7restart*",
    ".text.*osrf_rt1176_ipc..restart*",
    ".text.*2m45again*",
    ".text.*m4..again*",
    ".text.*13restore_mixes*",
    // the signed firmware package (src/pkg.rs): its receive-time check runs from the USB task in
    // steps, like the image's; the Ed25519 verify and the container's parser with it
    ".text.*11rack_rt11763pkg*",
    ".text.*rack_rt1176..pkg..*",
    ".text.*11package_job*",
    ".text.*11pico_update4post*",
    ".text.*11pico_update9resetting*",
    ".text.*15osrf_rt1176_ipc7package*",
    ".text.*5image11check_image*",
    ".text.*5image14check_image_at*",
    ".text.*5image19check_image_head_at*",
    ".text.*ed25519_compact*",
    ".text.*osrf_fw_package*",
    // their constants (the DTCM, where .rodata goes, is full) and the check's state (pkg.rs
    // `CHECKER`, `.osrf_cold.pkg_checker`, matched by `.osrf_cold.*` above)
    ".rodata.*ed25519_compact*",
    ".rodata.*osrf_fw_package*",
    ".rodata.*11rack_rt11763pkg*",
    // the A/B slots (src/slots.rs, osrf_board_rt1176::slots): boot records at boot, the trial's
    // confirmation task, the writes during an update; none of it on an audio or fault path
    ".text.*11rack_rt11765slots*",
    ".text.*rack_rt1176..slots..*",
    ".text.*17osrf_board_rt11765slots*",
    ".text.*osrf_board_rt1176..slots..*",
];

/// The OCRAM code section, before `.text` so that its patterns claim their input sections
/// first: run at [`OCRAM_CODE_ADDR`], loaded from the NOR after `.xip` and copied by
/// `src/ocram_code.rs` first thing in main, as imxrt-rt copies `.text`.  The OCRAM region
/// shrinks to OCRAM1 + OCRAM2 (0x2024_0000..0x2033_FFFF) so `.uninit` can never grow into it.
fn ocram_code(path: &Path, text: String) -> String {
    let region = "OCRAM (RWX) : ORIGIN = 0x20240000, LENGTH = 0x140000";
    assert_eq!(text.matches(region).count(), 1, "imxrt-rt's OCRAM region changed: {region:?} not once in {}", path.display());
    let text = text.replace(
        region,
        &format!("OCRAM (RWX) : ORIGIN = 0x20240000, LENGTH = 0x100000\nOCRAM_CODE (RWX) : ORIGIN = {OCRAM_CODE_ADDR:#x}, LENGTH = {OCRAM_CODE_BYTES:#x}"),
    );
    let text_out = "  .text : ALIGN(4)\n";
    assert_eq!(text.matches(text_out).count(), 1, "imxrt-rt's .text section changed: {text_out:?} not once in {}", path.display());
    let rules: String = OCRAM_CODE.iter().map(|p| format!("    *({p});\n")).collect();
    let section = format!(
        "  .osrf_ocram_text : ALIGN(32)\n  {{\n    FILL(0xff);\n    __socram_code = .;\n{rules}    . = ALIGN(32);\n    __eocram_code = .;\n  }} > OCRAM_CODE AT> REGION_LOAD_TEXT\n  __siocram_code = LOADADDR(.osrf_ocram_text);\n\n"
    );
    text.replace(text_out, &format!("{section}{text_out}"))
        + &format!("\nASSERT(ADDR(.osrf_ocram_text) == {OCRAM_CODE_ADDR:#x} && __siocram_code % 4 == 0, \"the OCRAM code is not at OCRAM_CODE_ADDR (src/ocram_code.rs)\");\n")
}

/// The image tag (`osrf_board_rt1176::image`, checked by the USB updaters before they write an
/// image): 32 bytes at 0x3000_0600, in the boot header's empty space after the FCB, written as
/// linker-script words: "OSRFIMG1", the board name (16 bytes, NUL padded), the image's length
/// (from 0x3000_0000 to the end of the last loaded section, the length `rust-objcopy -O binary`
/// gives) and its complement.  `profiles/rt1176_audio_app/build.rs`'s `image_tag` on this
/// crate's linker script (keep the two in step; `tools/test_rt1176_update.py` checks the built
/// images).
fn image_tag(board: &str) {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let path = out.join("osrf_rt1176rack.x");
    let text = fs::read_to_string(&path).unwrap();
    let anchor = "KEEP(*(.fcb));";
    assert_eq!(text.matches(anchor).count(), 1, "imxrt-rt's boot header changed: {anchor:?} not once in {}", path.display());
    assert!(board.len() <= 16, "board name {board:?} longer than the tag's 16 bytes");
    let mut name = [0u8; 16];
    name[..board.len()].copy_from_slice(board.as_bytes());
    let mut words = vec![u32::from_le_bytes(*b"OSRF"), u32::from_le_bytes(*b"IMG1")];
    words.extend(name.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])));
    let mut tag = format!("{anchor}\n    . = ORIGIN(FLASH) + 0x600;\n    __osrf_image_tag = .;\n");
    for w in words {
        tag += &format!("    LONG({w:#010x});\n");
    }
    tag += "    LONG(__osrf_image_end - ORIGIN(FLASH));\n    LONG(~(__osrf_image_end - ORIGIN(FLASH)));\n";
    let end = "LOADADDR(.vector_table) + SIZEOF(.vector_table), LOADADDR(.xip) + SIZEOF(.xip)";
    let end2 = "LOADADDR(.text) + SIZEOF(.text), LOADADDR(.rodata) + SIZEOF(.rodata)";
    let end3 = "LOADADDR(.osrf_ocram_text) + SIZEOF(.osrf_ocram_text)";
    let text = text.replace(anchor, &tag)
        + &format!("\n__osrf_image_end = MAX(MAX(MAX(MAX({end}), MAX({end2})), LOADADDR(.data) + SIZEOF(.data)), {end3});\n");
    // the cold code (the shared Teensy modules' `.osrf_cold.*` sections with it) to OCRAM
    let text = ocram_code(&path, text);
    // linked for A/B slot A (osrf_board_rt1176::slots: the first stage at the NOR's start boots
    // slot A as it is and slot B through the FlexSPI remap at these same addresses), 2 MiB
    let flash = "FLASH (RX) : ORIGIN = 0x30000000, LENGTH = 0x1000000";
    assert_eq!(text.matches(flash).count(), 1, "imxrt-rt's FLASH region changed: {flash:?} not once in {}", path.display());
    let text = text.replace(flash, "FLASH (RX) : ORIGIN = 0x30020000, LENGTH = 0x200000")
        + "\nASSERT(__osrf_image_end <= 0x30220000, \"the image is over its A/B slot (osrf_board_rt1176::slots::SLOT_BYTES)\");\n";
    // the I2S DMA ring (flexio2.rs, 16 KiB aligned to its size for its MPU region) in its own
    // DTCM section straight after the stack: the stack's 64 KiB keeps it aligned with no padding,
    // where in .bss its alignment could cost up to 16 KiB as .rodata/.data grow
    let stack_end = "} > REGION_STACK";
    assert_eq!(text.matches(stack_end).count(), 1, "imxrt-rt's .stack rule changed: {stack_end:?} not once in {}", path.display());
    let text = text.replace(
        stack_end,
        &format!("{stack_end}\n\n  .dtcm_dma (NOLOAD) : ALIGN(16384)\n  {{\n    KEEP(*(.dtcm_dma .dtcm_dma.*));\n  }} > REGION_STACK"),
    );
    // the M4's data stored in the NOR (`http-api`: the rack UI's files, rack_m4 memory.x
    // `.m4_nor`, copied to the SDRAM at boot, m4.rs): at osrf_rt1176_ipc::RACK_M4_NOR_ADDR, first in `.xip`, at its first
    // 4 KiB boundary (the boot header and the vectors' load end at 0x3000_23A8)
    let text = if env::var_os("CARGO_FEATURE_HTTP_API").is_some() {
        let xip_in = "*(.xip .xip.*);";
        assert_eq!(text.matches(xip_in).count(), 1, "imxrt-rt's .xip rule changed: {xip_in:?} not once in {}", path.display());
        text.replace(xip_in, &format!(". = ALIGN(4096);\n    __osrf_m4_nor = .;\n    KEEP(*(.xip.osrf_m4_nor));\n    {xip_in}"))
            + "\nASSERT(__osrf_m4_nor == 0x30023000, \"the M4's NOR data is not at osrf_rt1176_ipc::RACK_M4_NOR_ADDR\");\n"
    } else {
        text
    };
    fs::write(&path, text + "\nASSERT(ADDR(.uninit) + SIZEOF(.uninit) <= 0x2027D000, \"M7 OCRAM overlaps the M4's slice (osrf_rt1176_ipc::RACK_M4_OCRAM_ADDR)\");\n").unwrap();
}

fn m4_image() {
    use std::process::Command;
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.join("../..").canonicalize().unwrap();
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let target_dir = root.join("target/rt1176_rack_m4");
    for d in ["../rt1176_rack_m4/src", "../rt1176_rack_m4/memory.x", "../rt1176_rack_m4/Cargo.toml", "../rt1176_rack_m4/build.rs", "../rt1176_audio_app/ipc/src", "../common", "../teensy41_audio_app/src/panel_layouts.rs", "../rt1176_audio_app/src/i2c_guard.rs", "src/control_line.rs"] {
        println!("cargo:rerun-if-changed={}", manifest.join(d).display());
    }
    println!("cargo:rerun-if-changed={}", root.join("boards/rt1176/src/romapi.rs").display());
    // the M4's server and its web UI (http-api): the M4 is only rebuilt when this script runs
    for d in ["core/control/src", "core/control/Cargo.toml", "core/web_ui", "web/rack-ui"] {
        println!("cargo:rerun-if-changed={}", root.join(d).display());
    }
    // the M4's panel host and updater (osrf-panel)
    println!("cargo:rerun-if-changed={}", root.join("core/panel/src").display());
    // the M4 reads the ADC options (profiles/common/rack_adc_config.rs); its build only runs
    // when this one does
    for k in ["OSRF_RACK_ADC_INPUT", "OSRF_RACK_ADC_GAIN_DB", "OSRF_RACK_ADC_LED", "OSRF_RACK_ADC_FIR", "OSRF_FAULT_ADC2_RESET_S"] {
        println!("cargo:rerun-if-env-changed={k}");
    }
    println!("cargo:rerun-if-changed={}", root.join("boards/rt1176/src/image.rs").display());
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.env("OSRF_M4_CONFIG", out.join("config.rs"));
    // the M4 reports the rack image's version (this crate's) and build, not its own crate's
    let (n, id) = build_number(&root);
    cmd.env("OSRF_FW_VERSION", env::var("CARGO_PKG_VERSION").unwrap()).env("OSRF_FW_BUILD_NUM", n.to_string()).env("OSRF_FW_BUILD_ID", id);
    cmd.current_dir(&root)
        .args(["build", "--offline", "--release", "--target", "thumbv7em-none-eabihf", "-p", "osrf-rt1176-rack-m4", "--target-dir"])
        .arg(&target_dir)
        // the control API's code for size (it runs from the M4's OCRAM slice, which the socket
        // buffers and the system settings fill too): ~26 KB less than at "s"
        .args(["--config", "profile.release.package.osrf-control.opt-level=\"z\""]);
    // the menu (mode indices on the wire) must be the M7's; the panel updater's M4 half with
    // the M7's
    let mut features = Vec::new();
    if env::var_os("CARGO_FEATURE_HQ").is_some() {
        features.push("hq");
    }
    if env::var_os("CARGO_FEATURE_M4_FAULT_TEST").is_some() {
        features.push("m4-fault-test");
    }
    if env::var_os("CARGO_FEATURE_FW_UPDATE").is_some() {
        features.push("fw-update");
    }
    // the M4's Ethernet and API (docs/control/VISIONCB_HTTP_API.md §7): the M7 prepares its
    // clocks and pads and logs its status, so both images have it or neither does
    let http_api = env::var_os("CARGO_FEATURE_HTTP_API").is_some();
    if http_api {
        features.push("http-api");
    }
    if !features.is_empty() {
        let features = features.join(",");
        cmd.args(["--features", features.as_str()]);
    }
    // a static address instead of DHCP (`a.b.c.d/len[,gateway]`), read by the M4's build
    println!("cargo:rerun-if-env-changed=OSRF_RACK_NET_STATIC");
    // the outer build's per-package settings are not the M4's
    for (k, _) in env::vars_os() {
        let k = k.to_string_lossy().into_owned();
        if k.starts_with("CARGO_FEATURE_") || k.starts_with("CARGO_CFG_") || k == "CARGO_TARGET_DIR" || k == "OSRF_PROFILE" {
            cmd.env_remove(&k);
        }
    }
    let st = cmd.status().expect("cargo for the M4 image");
    assert!(st.success(), "the M4 image did not build");
    let elf = target_dir.join("thumbv7em-none-eabihf/release/rack_m4");
    let bin = out.join("rt1176_m4.bin");
    // the code TCM image without the M4's OCRAM sections (memory.x; they have no load address
    // in the TCM, so a flat binary of everything would span the gap between the two)
    let st = Command::new("rust-objcopy")
        .args(["-O", "binary", "--remove-section=.ocram_text", "--remove-section=.ocram_bss", "--remove-section=.m4_nor"])
        .arg(&elf)
        .arg(&bin)
        .status()
        .expect("rust-objcopy (cargo install cargo-binutils; rustup component add llvm-tools)");
    assert!(st.success(), "rust-objcopy failed on the M4 image");
    let len = fs::metadata(&bin).unwrap().len();
    assert!(len > 0x400 && len <= 128 * 1024, "M4 image of {len} bytes: not 1 KiB..128 KiB");
    // the OCRAM part (the network code), copied by the M7 to the M4's OCRAM slice
    // (`rt1176_audio_app/src/m4.rs`, cfg `osrf_m4_ocram`)
    println!("cargo:rustc-check-cfg=cfg(osrf_m4_ocram)");
    if http_api {
        let ocram = out.join("rt1176_m4_ocram.bin");
        let st = Command::new("rust-objcopy")
            .args(["-O", "binary", "--only-section=.ocram_text"])
            .arg(&elf)
            .arg(&ocram)
            .status()
            .expect("rust-objcopy");
        assert!(st.success(), "rust-objcopy failed on the M4 image's OCRAM part");
        let len = fs::metadata(&ocram).unwrap().len();
        assert!(len <= 160 * 1024, "M4 OCRAM code of {len} bytes: over 160 KiB of its 204 KiB slice (the rest is the ENET's rings and the TCP transmit buffers, 41,216 B)");
        println!("cargo:rustc-cfg=osrf_m4_ocram");
        // the part left in the NOR (the rack UI's files), carried by this image at
        // osrf_rt1176_ipc::RACK_M4_NOR_ADDR (`image_tag`) and never copied
        let nor = out.join("rt1176_m4_nor.bin");
        let st = Command::new("rust-objcopy")
            .args(["-O", "binary", "--only-section=.m4_nor"])
            .arg(&elf)
            .arg(&nor)
            .status()
            .expect("rust-objcopy");
        assert!(st.success(), "rust-objcopy failed on the M4 image's NOR part");
        let len = fs::metadata(&nor).unwrap().len();
        assert!(len <= 64 * 1024, "M4 NOR data of {len} bytes: over osrf_rt1176_ipc::RACK_M4_NOR_BYTES");
        // its CRC, checked by the M7 after copying it to the SDRAM (`rt1176_audio_app/src/m4.rs`)
        println!("cargo:rustc-env=OSRF_M4_UI_CRC={}", crc32(&fs::read(&nor).unwrap()));
    }
    println!("cargo:rustc-check-cfg=cfg(osrf_m4_nor)");
    if http_api {
        println!("cargo:rustc-cfg=osrf_m4_nor");
    }
    // next to the M7's ELF (target/<triple>/<profile>/), for decoding its addresses
    if let Some(profile_dir) = out.ancestors().nth(3) {
        let _ = fs::copy(&elf, profile_dir.join("rt1176_m4.elf"));
    }
}

/// CRC-32 (IEEE, reflected, as zlib's): the M4's data copied into the SDRAM, checked again by
/// the M7 after its copy (`rt1176_audio_app/src/m4.rs` `crc32`, the same function).
fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg());
        }
    }
    !c
}

/// This image's build number and id: `OSRF_FW_BUILD` when set, else the git commit count of
/// the checkout (so every committed build has its own, rising number), else 0; the id is the
/// short commit hash with `-dirty` for uncommitted changes.  Both images (M7 and M4) report the
/// same pair, and the package tool reads the number back out of the image (`pkg.rs`
/// `VERSION_RECORD`), so a package never names a version its image does not carry.
fn build_number(root: &Path) -> (u32, String) {
    use std::process::Command;
    println!("cargo:rerun-if-env-changed=OSRF_FW_BUILD");
    let git = |args: &[&str]| -> Option<String> {
        let o = Command::new("git").current_dir(root).args(args).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    // rerun at every commit or checkout of this worktree
    if let Some(d) = git(&["rev-parse", "--absolute-git-dir"]) {
        println!("cargo:rerun-if-changed={d}/logs/HEAD");
        println!("cargo:rerun-if-changed={d}/HEAD");
    }
    let n = match env::var("OSRF_FW_BUILD") {
        Ok(v) => v.parse().expect("OSRF_FW_BUILD is a number"),
        Err(_) => git(&["rev-list", "--count", "HEAD"]).and_then(|c| c.parse().ok()).unwrap_or(0),
    };
    let mut id = git(&["rev-parse", "--short=8", "HEAD"]).unwrap_or_default();
    if git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty()) {
        id.push_str("-dirty");
    }
    (n, id)
}

fn main() {
    // the workspace's default target is the STM32's thumbv7m-none-eabi: built for it, the M4
    // sub-build failed to link ("region 'FLASH' already defined", 2026-10-30), far from the cause
    let target = env::var("TARGET").unwrap();
    assert!(target == "thumbv7em-none-eabihf", "the rack builds for thumbv7em-none-eabihf, not {target}: pass --target thumbv7em-none-eabihf (README.md)");
    // the nRF and Teensy boards share this target triple, so the script is chosen per crate
    runtime();
    println!("cargo:rerun-if-changed=build.rs");
    {
        let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
        let (n, id) = build_number(&manifest.join("../..").canonicalize().unwrap());
        println!("cargo:rustc-env=OSRF_FW_BUILD_NUM={n}");
        println!("cargo:rustc-env=OSRF_FW_BUILD_ID={id}");
    }
    println!("cargo:rerun-if-env-changed=OSRF_PROFILE");
    println!("cargo:rerun-if-env-changed=OSRF_KEYS_FILE");

    for (i, (_, l)) in LAYOUT_CONSTS.iter().enumerate() {
        assert_eq!(layouts::id(l), Some(i as u8), "LAYOUT_CONSTS order");
    }

    let mut role = String::from("iem_tx");
    let mut name = String::from("rt1176 rack");
    let mut link_modes: Vec<String> = vec![String::from("standard")];
    let mut frequency_khz: i64 = 471_552;
    // `PA_PWR_LVL` (0..=127); None keeps the radio setup's level
    let mut tx_power_level: Option<i64> = None;
    let mut phy = String::from("si446x_stream");
    let mut carrier_mode = String::from("dual_gapless");
    let mut rate_match = true;
    let mut stream_crypto = String::from("chacha20poly1305");
    let mut mixes: Vec<String> = vec![String::from("stereo"), String::from("stereo")];
    let mut labels: Option<Vec<String>> = None;
    let mut input = String::from("pcm1863");
    let mut routes: Option<Vec<toml::Value>> = None;
    let mut pinmap = String::from("visioncb");
    let mut log = String::from("usb");

    match env::var_os("OSRF_PROFILE") {
        Some(p) => {
            let path = PathBuf::from(p);
            println!("cargo:rerun-if-changed={}", path.display());
            let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("OSRF_PROFILE {}: {e}", path.display()));
            let t: toml::Table = text
                .parse()
                .unwrap_or_else(|e| panic!("{}: invalid TOML: {e}", path.display()));
            for k in t.keys() {
                if !KNOWN_TOP.contains(&k.as_str()) {
                    println!("cargo:warning=OSRF: {}: unknown key `{k}` ignored", path.display());
                }
            }
            let s = |k: &str| t.get(k).and_then(|v| v.as_str()).map(String::from);
            if let Some(v) = s("role") {
                role = v;
            }
            if let Some(v) = s("name") {
                name = v;
            }
            if let Some(v) = s("phy") {
                phy = v;
            }
            if let Some(v) = s("stream_crypto") {
                stream_crypto = v;
            }
            if let Some(v) = s("pinmap") {
                pinmap = v;
            }
            if let Some(v) = s("log") {
                log = v;
            }
            if let Some(v) = t.get("frequency_khz").and_then(|v| v.as_integer()) {
                frequency_khz = v;
            }
            if let Some(v) = t.get("tx_power_level").and_then(|v| v.as_integer()) {
                assert!(
                    (0..=127).contains(&v),
                    "{}: tx_power_level = {v} is outside PA_PWR_LVL's 0..=127",
                    path.display()
                );
                tx_power_level = Some(v);
            }
            if let Some(v) = t.get("rate_match").and_then(|v| v.as_bool()) {
                rate_match = v;
            }
            if let Some(arr) = t.get("link_modes").and_then(|v| v.as_array()) {
                link_modes = strings(arr, "link_modes", &path);
                assert!(!link_modes.is_empty(), "{}: link_modes is empty", path.display());
            }
            if let Some(a) = t.get("audio").and_then(|v| v.as_table()) {
                for k in a.keys() {
                    if !KNOWN_AUDIO.contains(&k.as_str()) {
                        println!("cargo:warning=OSRF: {}: unknown key `audio.{k}` ignored", path.display());
                    }
                }
                if let Some(arr) = a.get("mixes").and_then(|v| v.as_array()) {
                    mixes = strings(arr, "audio.mixes", &path);
                }
                if let Some(arr) = a.get("labels").and_then(|v| v.as_array()) {
                    labels = Some(strings(arr, "audio.labels", &path));
                }
                if let Some(v) = a.get("carrier_mode").and_then(|v| v.as_str()) {
                    carrier_mode = v.to_string();
                }
                if let Some(v) = a.get("input").and_then(|v| v.as_str()) {
                    input = v.to_string();
                }
                if let Some(arr) = a.get("routes").and_then(|v| v.as_array()) {
                    routes = Some(arr.clone());
                }
            }
        }
        None => println!(
            "cargo:warning=OSRF: OSRF_PROFILE not set -- building the defaults (Studio ADC, two stereo mixes, 471.552 MHz). \
             Build a profile with `cargo xtask build rt1176_visioncb_rack`."
        ),
    }

    // ── validate ─────────────────────────────────────────────────────────
    assert!(
        role == "iem_tx",
        "role = {role:?}: this image is a rack only (iem_tx)"
    );
    assert!(
        phy == "si446x_stream",
        "phy = {phy:?}: this image drives one Si4463 in direct mode (si446x_stream)"
    );
    assert!(
        pinmap == "visioncb",
        "pinmap = {pinmap:?}: the rack's pads are the VisionCB carrier's headers (visioncb)"
    );
    println!("cargo:rustc-check-cfg=cfg(osrf_pinmap, values(\"visioncb\"))");
    println!("cargo:rustc-cfg=osrf_pinmap=\"visioncb\"");
    // the board name the bring-up app's tag gives this carrier: either image updates the other
    image_tag(&format!("rt1176-{pinmap}"));
    assert!(
        log == "usb",
        "log = {log:?}: the rack logs over USB CDC, which is also its firmware-update port"
    );
    assert!(
        (400_000..=1_100_000).contains(&frequency_khz),
        "frequency_khz = {frequency_khz} is outside the Si4463's range"
    );
    let stream_config = match carrier_mode.as_str() {
        "dual" => "DUAL_470",
        "dual_raw" => "DUAL_470_RAW",
        "dual_gapless" => "DUAL_470_GAPLESS",
        "narrow" => "NARROW_470",
        other => panic!(
            "audio.carrier_mode = {other:?}; expected dual, dual_raw, dual_gapless or narrow"
        ),
    };
    let in_band_control = carrier_mode == "dual_gapless";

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
            "audio.mixes = {mixes:?} is not a layout the block descriptor can name; \
             use [\"stereo\", \"stereo\"], [\"mono\", \"mono\", \"mono\", \"mono\"], [\"stereo\"] or [\"mono\"]"
        )
    }) as usize;
    let (layout_const, layout) = LAYOUT_CONSTS[layout_idx];
    if carrier_mode == "narrow" && layout.len() != 1 {
        panic!("audio.carrier_mode = \"narrow\" carries one stereo mix; audio.mixes = {mixes:?}");
    }

    let mut mode_consts: Vec<String> = Vec::new();
    for m in &link_modes {
        let mode = osrf_link_mode::by_name(m).unwrap_or_else(|| {
            panic!(
                "link_modes entry {m:?} is not a shipping mode (have: {})",
                osrf_link_mode::ALL
                    .iter()
                    .map(|m| m.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        });
        // Native layout selection can retain overflow mixes inactive. Only the
        // boot mode must fit the boot layout; alternatives must fit a registered
        // row of the same carrier (the Teensy rack's build.rs).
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
    for l in &labels {
        if l.len() > LABEL_LEN {
            println!(
                "cargo:warning=OSRF: label {l:?} is longer than the {LABEL_LEN} bytes the labels block carries; packs will see {:?}",
                &l[..LABEL_LEN]
            );
        }
    }
    let stream_crypto_variant = match stream_crypto.as_str() {
        "aes128" => "Aes128",
        "sha256" => "Sha256",
        "chacha20poly1305" => "ChaCha20Poly1305",
        other => panic!("stream_crypto = \"{other}\": expected aes128, sha256 or chacha20poly1305"),
    };

    // ── input and routes ─────────────────────────────────────────────────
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
    println!(r#"cargo:rustc-check-cfg=cfg(feature, values("panel-cold-ocram"))"#);
    let input_tone = input == "tone";
    println!("cargo:rustc-check-cfg=cfg(osrf_input_pcm1863)");
    if input == "pcm1863" { println!("cargo:rustc-cfg=osrf_input_pcm1863"); }
    let slots_lit = match input.as_str() {
        "tone" => "&[osrf_audio::input::Slot { name: \"Tone\", channels: 4 }]",
        _ => "&[osrf_audio::input::Slot { name: \"Studio ADC\", channels: 2 }, osrf_audio::input::Slot { name: \"Studio ADC 2\", channels: 2 }]",
    };
    let default_route_channels = DEFAULT_ROUTE_CHANNELS
        .iter()
        .find(|(n, _)| *n == input)
        .map_or(input_channels, |(_, c)| *c);
    let routes_lit = match &routes {
        None => format!(
            "osrf_audio::input::default_routes(&osrf_link_mode::{layout_const}, {default_route_channels})"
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
         pub const FREQUENCY_HZ: u32 = {frequency_hz};\n\
         pub const TX_POWER_LEVEL: Option<u8> = {tx_power_level};\n\
         /// The rack's input modules, as the UI names them (`[audio] input`).\n\
         pub const INPUT_SLOTS: &[osrf_audio::input::Slot] = {slots_lit};\n\
         pub const STREAM_CONFIG: osrf_phy_si446x_stream::StreamConfig = osrf_phy_si446x_stream::StreamConfig {{\n\
         \x20   setup: osrf_radio_si446x::Setup {{ frequency_hz: {frequency_hz}, ..osrf_radio_si446x::Setup::{stream_config} }},\n\
         \x20   ..osrf_phy_si446x_stream::StreamConfig::{stream_config}\n\
         }};\n\
         /// `[audio] input`: channels the rack's capture delivers.\n\
         pub const INPUT_CHANNELS: usize = {input_channels};\n\
         /// `[audio] input = \"tone\"`: generated test tones instead of the ADC (bench).\n\
         pub const INPUT_TONE: bool = {input_tone};\n\
         /// `[audio] routes`: which input channels feed each mix at boot.\n\
         /// No `[audio] routes`: [`ROUTES`] are the default walk.\n\
         pub const ROUTES_DEFAULT: bool = {routes_default};\n\
         pub const ROUTES: osrf_audio::input::Routes = {routes_lit};\n\
         pub const LINK: osrf_app_audio_link::LinkConfig = osrf_app_audio_link::LinkConfig {{\n\
         \x20   name: {name:?},\n\
         \x20   modes: &[{modes_lit}],\n\
         \x20   layout: &osrf_link_mode::{layout_const},\n\
         \x20   labels: &[{labels_lit}],\n\
         \x20   mix: 0,\n\
         \x20   listen: osrf_link_mode::Listen::Stereo,\n\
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
        routes_default = routes.is_none(),
        tx_power_level = match tx_power_level {
            Some(l) => format!("Some({l})"),
            None => String::from("None"),
        },
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("config.rs"), generated).unwrap();
    m4_image();
    println!("cargo:rustc-env=OSRF_PROFILE_NAME={name}");
}

/// One `audio.routes` entry: `[l, r]` for a stereo mix, `[ch]` for a mono one (or `[ch]` to feed
/// a stereo mix one channel on both ears), or the string `"none"` for silence.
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

/// The key store: (display name, key) pairs, the active index, and the device id.  The file
/// format of `osrf-keys.toml.example`; no file bakes a TEST key and warns.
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
                    println!("cargo:warning=OSRF: {} top-level `{table_name}` is not a key table — ignored.", key_path.display());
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
                println!("cargo:warning=OSRF: {} has no key tables — baking a TEST key. NOT FOR PRODUCTION.", key_path.display());
            }
        }
        Err(_) => println!(
            "cargo:warning=OSRF: no key file at {} (set OSRF_KEYS_FILE or create osrf-keys.toml) — \
             baking TEST key [0x42;32]. NOT FOR PRODUCTION.",
            key_path.display()
        ),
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
