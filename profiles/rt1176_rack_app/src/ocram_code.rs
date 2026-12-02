// SPDX-License-Identifier: AGPL-3.0-or-later
//! The M7's cold code in OCRAM (`.osrf_ocram_text`, build.rs `OCRAM_CODE`): loaded from the NOR
//! with the image and copied here first thing in main, as imxrt-rt copies `.text` to ITCM before
//! main.  Not from the NOR in place (the M7 and the M4 write the NOR for settings and updates)
//! and not in the SDRAM (the USB updater, part of this code, must work when the SDRAM does not).
//!
//! The region is OCRAM1's and OCRAM2's ECC banks, 0x2034_0000..0x2035_FFFF (128 KiB since
//! 2026-10-27, for the firmware package's check): RAM while the OCRAM ECC is off
//! (the data sheet's MECC64: "When ECC function is disabled, ECC OCRAM can be also used to store
//! data"; nothing in these images enables it).  The M7's strict MPU map
//! (`rt1176_audio_app/src/m4.rs` `strict_map`) covers it with its OCRAM region 3
//! (0x2020_0000, 2 MiB: Normal write-back, executable), and no higher region (7-12) overlaps it,
//! so both L1 caches serve it.
//!
//! The rest of the M7's view of OCRAM (2026-10-26):
//!
//! | range | what |
//! |---|---|
//! | 0x2024_0000..0x2024_02FF | the boot ROM NOR driver's scratch (measured, `osrf_board_rt1176::romapi`), inside the reset note |
//! | 0x2024_0000..0x2024_03FF | `.uninit`: the reset note (`reset_note`, its one-try marker at 0x2024_03F0) |
//! | 0x2024_0400..0x2027_BC5F | `.uninit`: `RACK_CODECS` (0x3B860 B) |
//! | 0x2027_C000..0x2027_C7FF | `.uninit`: the radio TX DMA buffer (`flexio2::TX_MEMORY`) |
//! | 0x2027_D000..0x202A_FFFF | the M4's slice (`ipc::RACK_M4_OCRAM_ADDR`): its network code, ENET rings and TCP buffers (used to 0x202A_8440) |
//! | 0x202B_0000..0x202B_FFFF | the shared block (`ipc::SHARED_ADDR`), the 32 KiB log ring in it, the fallback words at its top |
//! | 0x202C_0000..0x2033_FFFF | OCRAM2: the image / Pico panel update staging (`ipc::STAGE_ADDR`, 512 KiB), the inflater's work area at its top |
//! | 0x2034_0000..0x2035_FFFF | this code (and the package check's state, `pkg.rs` `CHECKER`) |
//! | 0x2036_0000..0x2037_FFFF | unused (the FlexRAM ECC bank) |
//!
//! The I2S DMA ring is in DTCM (`.dtcm_dma`); the SDRAM holds the M4's web UI files.

extern "C" {
    static mut __socram_code: u32;
    static __eocram_code: u32;
    static __siocram_code: u32;
}

/// Copy the OCRAM code from the NOR, check it, and make it visible to instruction fetches.  Call
/// before anything that may run it (first in main); runs from ITCM.  Panics (the panic path is
/// all ITCM) when the copy does not read back, that is when the region is not plain RAM.
#[inline(never)]
pub fn load() {
    // SAFETY: the linker's symbols bound the section (build.rs); nothing runs from or uses the
    // region yet, and the NOR is not being written before main starts the settings task
    unsafe {
        let dst = core::ptr::addr_of_mut!(__socram_code);
        let end = core::ptr::addr_of!(__eocram_code);
        let src = core::ptr::addr_of!(__siocram_code);
        let words = (end as usize - dst as usize) / 4;
        for i in 0..words {
            dst.add(i).write_volatile(src.add(i).read_volatile());
        }
        let mut cp = cortex_m::Peripherals::steal();
        if cortex_m::peripheral::SCB::dcache_enabled() {
            // cleaned to the RAM and dropped, so the check below reads the RAM itself
            cp.SCB.clean_invalidate_dcache_by_address(dst as usize, words * 4);
        }
        cortex_m::asm::dsb();
        for i in 0..words {
            let (got, want) = (dst.add(i).read_volatile(), src.add(i).read_volatile());
            if got != want {
                panic!("OCRAM code copy: {:#010x} reads {:#010x}, {:#010x} wanted", dst.add(i) as usize, got, want);
            }
        }
        cp.SCB.invalidate_icache();
        cortex_m::asm::isb();
    }
}
