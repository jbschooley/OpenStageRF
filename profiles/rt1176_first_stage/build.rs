// SPDX-License-Identifier: AGPL-3.0-or-later
//! The first stage's runtime: imxrt-rt's 1170 FlexSPI boot header (FCB at 0x400, IVT at 0x1000)
//! with the code copied to ITCM (the ROM NOR API must not run under code read from the NOR) and
//! the data and stack in DTCM.  The FlexRAM split is imxrt-rt's default, the main image's, so
//! the main's start-up finds the banks as it expects.  The image must stay inside the first
//! stage's 64 KiB (`osrf_board_rt1176::slots::FIRST_STAGE_BYTES`).
use imxrt_rt::{Family, Memory, RuntimeBuilder};

fn main() {
    RuntimeBuilder::from_flexspi(Family::Imxrt1170, 16 * 1024 * 1024)
        .text(Memory::Itcm)
        .vectors(Memory::Dtcm)
        .rodata(Memory::Dtcm)
        .data(Memory::Dtcm)
        .bss(Memory::Dtcm)
        .uninit(Memory::Dtcm)
        .stack(Memory::Dtcm)
        .stack_size(16 * 1024)
        .heap(Memory::Dtcm)
        .heap_size(0)
        .linker_script_name("osrf_first_stage.x")
        .build()
        .unwrap();
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let path = out.join("osrf_first_stage.x");
    let text = std::fs::read_to_string(&path).unwrap();
    // the whole image (the boot header to the last loaded byte) inside the first stage's span
    let text = text
        + "\n__osrf_fs_end = MAX(MAX(LOADADDR(.text) + SIZEOF(.text), LOADADDR(.rodata) + SIZEOF(.rodata)), LOADADDR(.data) + SIZEOF(.data));\n"
        + "ASSERT(__osrf_fs_end <= ORIGIN(FLASH) + 0x10000, \"the first stage is over its 64 KiB (slots::FIRST_STAGE_BYTES)\");\n";
    std::fs::write(&path, text).unwrap();
    println!("cargo:rustc-link-arg=-Tosrf_first_stage.x");
    println!("cargo:rerun-if-changed=build.rs");
}
