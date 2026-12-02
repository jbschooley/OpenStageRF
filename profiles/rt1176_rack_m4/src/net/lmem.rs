// SPDX-License-Identifier: AGPL-3.0-or-later
//! The M4's LMEM system bus cache (feature `http-api`): turned on forced write-through, and
//! invalidated by line ahead of every read of memory another master writes (the rule:
//! `crate::cache`).  Here, under `net`, so that it runs from the OCRAM slice beside its callers
//! (memory.x `.ocram_text`; the code TCM has about 1 KB left).
//!
//! The bench facts behind it [measured 2026-10-26]: the cache holds OCRAM lines even where the
//! M4's MPU says Normal non-cacheable (the ENET's receive descriptors at 0x202A_C840 read stale
//! for good, the MAC counting frames and the stack seeing none, unless the cache was invalidated
//! before each descriptor read); the RT1176's LMEM has no region-mode registers to exclude a
//! range; peripheral space (0x4xxx_xxxx) behaved with the cache on; the M4's TCMs are not behind
//! it.  With it on the OCRAM code (`.ocram_text`) made the API 2.5x and the network pass 50x
//! faster.
//!
//! Line size: NXP SDK MCUX_2.14.0 `devices/MIMXRT1176/drivers/cm4/fsl_cache.h` says 16 bytes in
//! its comments (`L1SYSTEMBUSCACHE_LINESIZE_BYTE`, "16B = 128b") while the value it uses,
//! `MIMXRT1176_cm4_features.h` `FSL_FEATURE_L1DCACHE_LINESIZE_BYTE`, is 32 (not measured here).
//! A range is therefore widened to 32-byte boundaries and walked in 16-byte steps: every line is
//! hit at least once whichever is right (twice if lines are 32 bytes).
//!
//! No interrupt handler runs on this core (the panel future, the network and the time driver are
//! all polled from the main loop), so the line command registers have one user and need no lock.

use imxrt_ral as ral;

/// The widening boundary and the walking step (module comment).
const ALIGN: usize = 32;
const STEP: usize = 16;
/// Above this a range is dropped with the whole-cache invalidate instead (one command; the
/// cache is write-through, so nothing is lost but the cached code's lines, refetched on use).
/// 4 KiB is 256 line commands; where the crossover with that refetch lies is a guess, not
/// measured (a 1536-byte frame stays below it, the 512 KiB Pico panel package goes above).
const WHOLE_ABOVE: usize = 4 * 1024;

fn lmem() -> ral::lmem::LMEM {
    // SAFETY: this core's LMEM; this module is its only user, from the main loop only
    unsafe { ral::lmem::LMEM::instance() }
}

/// Every line of both ways invalidated (NXP SDK `L1CACHE_InvalidateSystemCache`), then a DSB.
#[inline(never)]
pub fn invalidate_all() {
    let l = lmem();
    ral::modify_reg!(ral::lmem, l, PSCCR, INVW0: 1, INVW1: 1, GO: 1);
    while ral::read_reg!(ral::lmem, l, PSCCR, GO == 1) {}
    // as the SDK: the way bits cleared so a later GO does not repeat it
    ral::modify_reg!(ral::lmem, l, PSCCR, INVW0: 0, INVW1: 0);
    cortex_m::asm::dsb();
}

/// The lines holding any byte of `addr..addr + len` invalidated, by physical address (NXP SDK
/// `L1CACHE_InvalidateSystemCacheByRange`: PSCLCR line command invalidate with LADSEL, each line
/// PSCSAR = address | LGO, wait for LGO to clear), then a DSB.  Ranges past [`WHOLE_ABOVE`] take
/// [`invalidate_all`].  `len` 0 does nothing.
#[inline(never)]
pub fn invalidate(addr: usize, len: usize) {
    if len == 0 {
        return;
    }
    if len > WHOLE_ABOVE {
        invalidate_all();
        return;
    }
    let l = lmem();
    ral::modify_reg!(ral::lmem, l, PSCLCR, LCMD: 1, LADSEL: 1);
    let mut a = addr & !(ALIGN - 1);
    let end = (addr + len + ALIGN - 1) & !(ALIGN - 1);
    while a < end {
        ral::write_reg!(ral::lmem, l, PSCSAR, (a as u32 & ral::lmem::PSCSAR::PHYADDR::mask) | ral::lmem::PSCSAR::LGO::mask);
        while ral::read_reg!(ral::lmem, l, PSCSAR, LGO == 1) {}
        a += STEP;
    }
    cortex_m::asm::dsb();
}

/// The cache turned on, forced write-through (PSCR2: every store reaches the memory at once, so
/// the M7 and the DMA always see this core's writes and nothing ever needs a clean), its write
/// buffer off (ENWRBUF 0: no store waits in it past the DSB before a doorbell), after a
/// whole-cache invalidate (whatever the lines held before this boot, and everything the M7 wrote
/// before releasing this core: the shared block's set-up, the OCRAM code, the web UI's SDRAM
/// copy).  Then [`invalidate`] is the shared block's hook (`osrf_rt1176_ipc::set_invalidate`).
#[inline(never)]
pub fn enable() {
    let l = lmem();
    ral::write_reg!(ral::lmem, l, PSCCR, INVW0: 1, INVW1: 1, GO: 1);
    while ral::read_reg!(ral::lmem, l, PSCCR, GO == 1) {}
    ral::write_reg!(ral::lmem, l, PSCCR, ENCACHE: 1, PSCR2: 1);
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
    // the scheme rests on no line ever being dirty (the shared block's words of both cores
    // share lines): unless PSCCR reads back write-through forced and the write buffer off, the
    // cache goes off again and this core runs uncached, as before (Fable review 2026-10-26)
    if ral::read_reg!(ral::lmem, l, PSCCR, ENCACHE, PSCR2, ENWRBUF) != (1, 1, 0) {
        ral::write_reg!(ral::lmem, l, PSCCR, 0);
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
        return;
    }
    osrf_rt1176_ipc::set_invalidate(invalidate);
}
