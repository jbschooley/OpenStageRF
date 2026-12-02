// SPDX-License-Identifier: AGPL-3.0-or-later
//! The RT1176 runtime (imxrt-rt's linker script for the 1170 booting from FlexSPI1) and the
//! profile: `OSRF_PROFILE` names a TOML file (set by the xtask from `configs/<name>.toml`, the
//! Teensy and Pico 2 profiles' mechanism) whose keys here are
//!
//! * `pinmap`: `visioncb` (the default; SoMLabs' VisionCB-RT1176-STD carrier) or
//!   `osrf_mainboard` (our half-rack mainboard) -> `cfg(osrf_pinmap = "...")`.  This bring-up
//!   drives the carrier's NAU88C22, which only the carrier has, so `osrf_mainboard` is refused
//!   here; that map is compiled and checked in `osrf-board-rt1176` for the application that
//!   will use it.
//! * `log`: `usb` (the default; defmt over USB1 CDC, the VisionSOM's USB1 pins 63/65/67, the
//!   same connector as the serial downloader) or `uart` (defmt over LPUART2, the carrier's
//!   console through J903 to its LPC11U35's USB serial) -> `cfg(osrf_log = "...")`.
//!
//! * `usb_core`: `m4` (the default; DUAL_CORE_PLAN step 4: the M7 serves USB for a window after
//!   boot, then hands USB1 to the M4, which sends the M7's log and takes updates) or `m7` (the
//!   M7 keeps USB; the M4 is still started, after the same window, and reports through the
//!   shared block) -> `cfg(osrf_usb_core = "...")`; `"none"` with `log = "uart"` (no USB).
//!
//! With no `OSRF_PROFILE` it builds the defaults (`visioncb`, `usb`, `m4`) and says so.
//!
//! The M4 image (`m4/`, crate `osrf-rt1176-m4`) is built here by a nested cargo into its own
//! target directory (`target/rt1176_m4`), flattened with `rust-objcopy` and embedded in the M7
//! image (`src/m4.rs`); its ELF is copied next to the M7's build output as `rt1176_m4.elf`.
//!
//! The linker script's OCRAM is narrowed to 0x2024_1000..0x2029_0000: below is the boot ROM NOR
//! driver's scratch (the M4 writes the NOR while the M7 runs), above are the M4's OCRAM slice
//! and the shared block (`osrf-rt1176-ipc`).
use std::env;
use std::fs;
use std::path::PathBuf;

const KNOWN: &[&str] = &["app", "board", "name", "pinmap", "log", "usb_core"];
/// `pinmap` names: the board layer's maps (`osrf-board-rt1176` `pinmap`); the first is the default.
const PINMAPS: &[&str] = &["visioncb", "osrf_mainboard"];
const LOGS: &[&str] = &["usb", "uart"];
const USB_CORES: &[&str] = &["m4", "m7"];

/// The VisionSOM's QSPI NOR (W25Q128FW, `osrf-board-rt1176` `fcb`).
const FLASH_BYTES: usize = 16 * 1024 * 1024;

fn runtime() {
    use imxrt_rt::{Family, Memory, RuntimeBuilder};
    let bench = env::var_os("CARGO_FEATURE_CAPACITY_BENCH").is_some();
    // The 1170's FlexRAM at its fuse default (8 x 32 KiB ITCM, 8 DTCM), plus the dedicated
    // OCRAM.  Code runs from ITCM (copied from flash at boot), data and the stack in DTCM; the
    // DMA buffers are `.uninit` in OCRAM, which the D-cache could cover, so main checks it.
    RuntimeBuilder::from_flexspi(Family::Imxrt1170, FLASH_BYTES)
        .text(Memory::Itcm)
        .vectors(Memory::Dtcm)
        .rodata(Memory::Dtcm)
        .data(Memory::Dtcm)
        .bss(Memory::Dtcm)
        .uninit(Memory::Ocram)
        .stack(Memory::Dtcm)
        // the capacity bench keeps its carriers on the stack: its deepest direct frame chain is
        // 36.7 KB by disassembly (main -> bench::run -> carriers_run's 27.9 KB frame -> a codec
        // build), under 39 KB with the deepest dyn codec call and an interrupt on top.  48 KB,
        // not 56: standard-fast and the handoff fix left 56 KB 7.2 KB over DTCM
        .stack_size(if bench { 48 * 1024 } else { 32 * 1024 })
        .heap(Memory::Dtcm)
        .heap_size(0)
        .linker_script_name("osrf_rt1176link.x")
        .build()
        .unwrap();
    narrow_ocram();
    println!("cargo:rustc-link-arg=-Tosrf_rt1176link.x");
}

/// The OCRAM the M7's linker script places `.uninit` in: above the boot ROM NOR driver's scratch
/// and below the M4's slice and the shared block (module comment; the addresses are `osrf-rt1176-ipc`'s).
const OCRAM_FROM: u32 = 0x2024_1000;
const OCRAM_TO: u32 = 0x2029_0000;

fn narrow_ocram() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let path = out.join("osrf_rt1176link.x");
    let text = fs::read_to_string(&path).unwrap();
    let old = "OCRAM (RWX) : ORIGIN = 0x20240000, LENGTH = 0x140000";
    assert!(text.contains(old), "imxrt-rt's OCRAM line changed: {old:?} not in {}", path.display());
    let new = format!("OCRAM (RWX) : ORIGIN = {OCRAM_FROM:#x}, LENGTH = {:#x}", OCRAM_TO - OCRAM_FROM);
    fs::write(&path, text.replace(old, &new)).unwrap();
}

/// The image tag (`osrf_board_rt1176::image`, checked by the USB updaters before they write an
/// image): 32 bytes at 0x3000_0600, in the boot header's empty space after the FCB, written as
/// linker-script words: "OSRFIMG1", the board name (16 bytes, NUL padded), the image's length
/// (from 0x3000_0000 to the end of the last loaded section, the length `rust-objcopy -O binary`
/// gives) and its complement.
fn image_tag(board: &str) {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let path = out.join("osrf_rt1176link.x");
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
    let text = text.replace(anchor, &tag)
        + &format!("\n__osrf_image_end = MAX(MAX(MAX({end}), MAX({end2})), LOADADDR(.data) + SIZEOF(.data));\n");
    fs::write(&path, text).unwrap();
}

/// Build the M4 image (module comment) and leave `rt1176_m4.bin` in OUT_DIR.
fn m4_image() {
    use std::process::Command;
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.join("../..").canonicalize().unwrap();
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let target_dir = root.join("target/rt1176_m4");
    for d in ["m4/src", "m4/memory.x", "m4/Cargo.toml", "m4/build.rs", "ipc/src", "ipc/Cargo.toml"] {
        println!("cargo:rerun-if-changed={}", manifest.join(d).display());
    }
    println!("cargo:rerun-if-changed={}", root.join("boards/rt1176/src/romapi.rs").display());
    println!("cargo:rerun-if-changed={}", root.join("boards/rt1176/src/image.rs").display());
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.current_dir(&root)
        .args(["build", "--release", "--target", "thumbv7em-none-eabihf", "-p", "osrf-rt1176-m4", "--target-dir"])
        .arg(&target_dir);
    // the outer build's per-package settings are not the M4's
    for (k, _) in env::vars_os() {
        let k = k.to_string_lossy().into_owned();
        if k.starts_with("CARGO_FEATURE_") || k.starts_with("CARGO_CFG_") || k == "CARGO_TARGET_DIR" || k == "OSRF_PROFILE" {
            cmd.env_remove(&k);
        }
    }
    let st = cmd.status().expect("cargo for the M4 image");
    assert!(st.success(), "the M4 image did not build");
    let elf = target_dir.join("thumbv7em-none-eabihf/release/rt1176_m4");
    let bin = out.join("rt1176_m4.bin");
    let st = Command::new("rust-objcopy")
        .args(["-O", "binary"])
        .arg(&elf)
        .arg(&bin)
        .status()
        .expect("rust-objcopy (cargo install cargo-binutils; rustup component add llvm-tools)");
    assert!(st.success(), "rust-objcopy failed on the M4 image");
    let len = fs::metadata(&bin).unwrap().len();
    assert!(len > 0x400 && len <= 128 * 1024, "M4 image of {len} bytes: not 1 KiB..128 KiB");
    // next to the M7's ELF (target/<triple>/<profile>/), for decoding its addresses
    if let Some(profile_dir) = out.ancestors().nth(3) {
        let _ = fs::copy(&elf, profile_dir.join("rt1176_m4.elf"));
    }
}

fn main() {
    // the nRF and Teensy boards share this target triple, so the script is chosen per crate
    runtime();
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=OSRF_PROFILE");

    let mut pinmap = PINMAPS[0].to_string();
    let mut log = LOGS[0].to_string();
    let mut usb_core = USB_CORES[0].to_string();
    let mut name = String::from("rt1176 bring-up");
    match env::var_os("OSRF_PROFILE") {
        Some(p) => {
            let path = PathBuf::from(p);
            println!("cargo:rerun-if-changed={}", path.display());
            let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("OSRF_PROFILE {}: {e}", path.display()));
            let t: toml::Table = text.parse().unwrap_or_else(|e| panic!("{}: invalid TOML: {e}", path.display()));
            for k in t.keys() {
                if !KNOWN.contains(&k.as_str()) {
                    println!("cargo:warning=OSRF: {}: unknown key `{k}` ignored", path.display());
                }
            }
            if let Some(v) = t.get("pinmap").and_then(|v| v.as_str()) {
                pinmap = v.to_string();
            }
            if let Some(v) = t.get("log").and_then(|v| v.as_str()) {
                log = v.to_string();
            }
            if let Some(v) = t.get("usb_core").and_then(|v| v.as_str()) {
                usb_core = v.to_string();
            }
            if let Some(v) = t.get("name").and_then(|v| v.as_str()) {
                name = v.to_string();
            }
        }
        None => println!(
            "cargo:warning=OSRF: OSRF_PROFILE not set -- building the defaults (pinmap = \"visioncb\", log = \"usb\", usb_core = \"m4\"). \
             Build a profile with `cargo xtask build rt1176_visioncb`."
        ),
    }

    let values: Vec<String> = PINMAPS.iter().map(|m| format!("\"{m}\"")).collect();
    println!(
        "cargo:rustc-check-cfg=cfg(osrf_pinmap, values({}))",
        values.join(", ")
    );
    if !PINMAPS.contains(&pinmap.as_str()) {
        panic!(
            "pinmap = {pinmap:?} is not a pin map (have: {})",
            PINMAPS.join(", ")
        );
    }
    if pinmap != "visioncb" {
        panic!(
            "pinmap = {pinmap:?}: this bring-up drives the VisionCB carrier's NAU88C22 codec, which only the carrier has \
             (the map itself is compiled and checked in osrf-board-rt1176)"
        );
    }
    println!("cargo:rustc-cfg=osrf_pinmap=\"{pinmap}\"");
    image_tag(&format!("rt1176-{pinmap}"));

    let values: Vec<String> = LOGS.iter().map(|m| format!("\"{m}\"")).collect();
    println!(
        "cargo:rustc-check-cfg=cfg(osrf_log, values({}))",
        values.join(", ")
    );
    if !LOGS.contains(&log.as_str()) {
        panic!("log = {log:?}; expected one of {}", LOGS.join(", "));
    }
    println!("cargo:rustc-cfg=osrf_log=\"{log}\"");

    // set by the VisionCB rack's build.rs (its M4 image's OCRAM and NOR parts, `src/m4.rs`); never here
    println!("cargo:rustc-check-cfg=cfg(osrf_m4_ocram)");
    println!("cargo:rustc-check-cfg=cfg(osrf_m4_nor)");
    let values: Vec<String> = USB_CORES.iter().chain(&["none"]).map(|m| format!("\"{m}\"")).collect();
    println!(
        "cargo:rustc-check-cfg=cfg(osrf_usb_core, values({}))",
        values.join(", ")
    );
    if !USB_CORES.contains(&usb_core.as_str()) {
        panic!("usb_core = {usb_core:?}; expected one of {}", USB_CORES.join(", "));
    }
    // a UART-log build has no USB on either core (the M4 is still started and reports)
    let usb_core = if log == "usb" { usb_core.as_str() } else { "none" };
    println!("cargo:rustc-cfg=osrf_usb_core=\"{usb_core}\"");
    m4_image();
    println!("cargo:rustc-env=OSRF_PROFILE_NAME={name}");
}
