// SPDX-License-Identifier: AGPL-3.0-or-later
//! The VisionSOM's 64 MiB SDRAM brought up and tested at boot, before the M4 starts
//! (`board::sdram` has the register set-up and the test).  Nothing runs from it unless this
//! image is built with `m4-sdram-code` (the M4's slow code, copied there by `crate::m4::start`).
//! Data in it: the M4's web UI files (`osrf_rt1176_ipc::RACK_M4_UI_SDRAM_ADDR`) and the rack
//! image updater's staging (`osrf_rt1176_ipc::RACK_UPDATE_SDRAM_ADDR`, `update::use_sdram`,
//! from a pass on; a rack whose SDRAM did not pass stages in OCRAM2 as before).
//!
//! **Rule.**  The M4 is started only when the SDRAM passed ([`early`]).  A rack whose SDRAM
//! failed, or was skipped, boots the M7 alone and says why in the log: the USB log and updater
//! port (`usb_poll`, from early boot), the rack image updater, the settings and the radio stay;
//! the M4's work (panel, ADC set-up, network, the Pico panel updater) does not run.
//!
//! Safeguards, so that a missing or bad chip, or a bus that stalls on it, cannot leave the
//! rack unreachable:
//!
//! * **After the USB wait.**  [`early`] runs after `USB_WAIT_MS`, so the USB log and updater
//!   port has served for that long on every boot whatever happens next.
//! * **Watchdog.**  RTWDOG3's boot phase (`radio_off::BOOT_TIMEOUT_MS`, 3 s, system reset) is
//!   refreshed after each slice of the test: a stalled AXI read stops the core and the refreshes
//!   with it, and the chip resets.
//! * **One try.**  An attempt marker (`reset_note::set_sdram_attempt`, two words in the uncached
//!   reset-note block in OCRAM, `.uninit`) is set before the clock root is touched and cleared
//!   when the attempt finishes (passed, failed, or stopped by an init error).  A boot that finds
//!   it still set (the last attempt never finished: the reset came in the middle) skips the
//!   SDRAM, so the M4 does not start, and logs that; [`boot_check`] clears the marker, so the
//!   boot after that tries again.  A hang costs one boot without the M4, never a boot loop
//!   without USB.
//! * **No PLL changes.**  The SEMC root is set to SYS_PLL2 / 4 only if SYS_PLL2 already runs as
//!   the boot ROM left it (powered, locked, enabled, ungated, not bypassed, no spread spectrum);
//!   otherwise nothing is tried.  No PLL or PFD register is written.
//! * **Window.**  The SDRAM window stays behind the strict map's no-access background until the
//!   SEMC is set up; then MPU region [`crate::m4::mpu_region::SDRAM`] opens it for this core as
//!   Normal, not cacheable, never executed (the test, and a copy, reach the chip, not the cache).
//!   A failed test closes it again and turns the SEMC off.
//! * **Quick.**  The data bus, the address bus and every [`STRIDE`]-th word (one per KiB: every
//!   row of every bank) written and read back, in slices of [`SLICE_WORDS`] words with a
//!   watchdog refresh and a yield after each.  The result line has the time it took (the boot
//!   waits for it).
//!
//! Untested on hardware.

use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use embassy_futures::yield_now;
use embassy_time::Timer;

use crate::board::clocks;
use crate::board::sdram::{self, Fault, InitError, MemTest, Step, Window};
use crate::{radio_off, ral, reset_note, time};

/// Words a slice: ~256 uncached accesses, tens of microseconds, between yields.
const SLICE_WORDS: usize = 256;
/// The pattern pass's stride in words (1 KiB apart: every row of every bank).
const STRIDE: usize = 256;

static SKIP: AtomicBool = AtomicBool::new(false);

/// Bench only (`OSRF_RACK_SDRAM_FORCE_FAIL=1` at build; off by default): every boot reports the
/// SDRAM as failed without touching it (no clock root, no pads, the window stays no-access), so
/// the M7-alone boot and the rack image updater's OCRAM2 staging can be tried on a good board.
const FORCE_FAIL: bool = match option_env!("OSRF_RACK_SDRAM_FORCE_FAIL") {
    Some(v) => crate::flexio2::parse_u32(v.as_bytes()) == 1,
    None => false,
};

/// At boot, after `reset_note::report` (its SRSR): skip this boot's attempt if the last one never
/// finished.  The marker is cleared either way, so only one boot is skipped.
pub fn boot_check(srsr: u32) {
    let marked = reset_note::sdram_attempt_marked();
    reset_note::set_sdram_attempt(false);
    if marked && srsr & 1 == 0 {
        SKIP.store(true, Relaxed);
        defmt::warn!(
            "sdram: skipped this boot: the attempt marker was still set, so the last attempt never finished (reset during it; SRSR {=u32:#010x}); the next boot tries again",
            srsr
        );
    }
}

/// [`early`]'s result.
#[derive(Clone, Copy, defmt::Format)]
pub enum Outcome {
    Pass,
    /// The last boot's attempt never finished ([`boot_check`]).
    Skipped,
    /// Not tried: a bench image built to act as if it failed ([`FORCE_FAIL`]).
    Forced,
    /// SYS_PLL2 is not running as the boot ROM left it: CTRL, SS.
    NoClock(u32, u32),
    InitFailed(InitError),
    TestFailed(Fault),
}

impl Outcome {
    pub fn passed(&self) -> bool {
        matches!(self, Outcome::Pass)
    }
}

const XN: u32 = 1 << 28;
const AP_RW: u32 = 0b011 << 24;
const TEX1: u32 = 0b001 << 19;
const S: u32 = 1 << 18;

/// MPU region `m4::mpu_region::SDRAM` over the window: open (Normal, not cacheable, shareable,
/// read/write, never executed) or off (the strict map's no-access background again).
fn window(open: bool) {
    const SIZE: u32 = (sdram::BYTES.trailing_zeros() - 1) << 1;
    const _: () = assert!(sdram::BASE as usize % sdram::BYTES == 0);
    critical_section::with(|_| {
        // SAFETY: one MPU region over memory nothing else uses; the MPU stays on, the region's
        // registers written in one critical section and then synchronised
        unsafe {
            let mpu = &*cortex_m::peripheral::MPU::PTR;
            mpu.rnr.write(crate::m4::mpu_region::SDRAM);
            if open {
                mpu.rbar.write(sdram::BASE);
                mpu.rasr.write(XN | AP_RW | TEX1 | S | SIZE | 1);
            } else {
                mpu.rasr.write(0);
            }
        }
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    });
}

/// SYS_PLL2 as the boot ROM left it, running (`clocks::pll2_pfd3_free`'s test): CTRL, SS, ok.
fn sys_pll2_running() -> (u32, u32, bool) {
    use ral::anadig_pll::SYS_PLL2_CTRL as C;
    // SAFETY: two read-only reads of the PLL block
    let pll = unsafe { ral::anadig_pll::ANADIG_PLL::instance() };
    let (ctrl, ss) = (pll.SYS_PLL2_CTRL.read(), pll.SYS_PLL2_SS.read());
    let want = C::POWERUP::mask | C::ENABLE_CLK::mask | C::SYS_PLL2_STABLE::mask;
    let ok = ctrl & want == want
        && ctrl & (C::SYS_PLL2_GATE::mask | C::BYPASS::mask) == 0
        && ss & ral::anadig_pll::SYS_PLL2_SS::ENABLE::mask == 0;
    (ctrl, ss, ok)
}

/// What the result line reports beside the outcome.
#[derive(Default)]
struct Seen {
    root: u32,
    observed: u32,
    worst_us: u32,
}

/// The boot-time bring-up and test (module doc), before the M4 starts; logs one result line
/// with the time it took.  On a pass the window is open (uncached, never executed by this core).
pub async fn early() -> Outcome {
    let t0 = time::now_us();
    let mut seen = Seen::default();
    let outcome = attempt(&mut seen).await;
    let ms = time::now_us().wrapping_sub(t0) / 1000;
    match outcome {
        Outcome::Pass => defmt::info!(
            "sdram: Pass, 64 MiB 32-bit at 0x80000000; SEMC root {=u32:#x} = SYS_PLL2/4, {=u32} Hz wanted, {=u32} Hz observed; data bus, address bus, 1 word/KiB; init + test {=u32} ms (the boot waited for it), longest slice {=u32} us; window open (M7: uncached, no execute)",
            seen.root,
            sdram::SEMC_HZ,
            seen.observed,
            ms,
            seen.worst_us
        ),
        o => defmt::error!(
            "sdram: {} after {=u32} ms (SEMC root {=u32:#x}, {=u32} Hz observed); window no access",
            o,
            ms,
            seen.root,
            seen.observed
        ),
    }
    outcome
}

async fn attempt(seen: &mut Seen) -> Outcome {
    if FORCE_FAIL {
        return Outcome::Forced;
    }
    if SKIP.load(Relaxed) {
        return Outcome::Skipped;
    }
    let (pll2, ss, ok) = sys_pll2_running();
    if !ok {
        return Outcome::NoClock(pll2, ss);
    }
    reset_note::set_sdram_attempt(true);
    // SAFETY: the CCM's SEMC root and LPCG only (nothing else in the image uses either)
    let ccm = unsafe { ral::ccm::CCM::instance() };
    clocks::set_gate(&ccm, sdram::LPCG, false);
    clocks::set_root(&ccm, sdram::ROOT, sdram::SEMC_ROOT_MUX, sdram::SEMC_ROOT_DIV);
    clocks::set_gate(&ccm, sdram::LPCG, true);
    seen.root = clocks::root_control(&ccm, sdram::ROOT);
    sdram::pads();
    clocks::observe_start(sdram::OBS);
    // the observer's first reading takes more than 20 ms; the chip's power-up wait (100-200 us
    // of clock before PRECHARGE ALL) is inside it
    Timer::after_millis(40).await;
    radio_off::boot_step();
    seen.observed = clocks::observe_read(sdram::OBS);

    let outcome = match sdram::init(time::now_us) {
        Err(e) => Outcome::InitFailed(e),
        Ok(()) => {
            window(true);
            let mut t = MemTest::new(Window);
            t.restart_pattern(STRIDE);
            loop {
                let s = time::now_us();
                let step = t.step(SLICE_WORDS);
                seen.worst_us = seen.worst_us.max(time::now_us().wrapping_sub(s));
                radio_off::boot_step();
                match step {
                    Step::More => yield_now().await,
                    Step::Pass => break Outcome::Pass,
                    Step::Fail(f) => break Outcome::TestFailed(f),
                }
            }
        }
    };
    if !outcome.passed() {
        window(false);
        sdram::disable();
    }
    reset_note::set_sdram_attempt(false);
    outcome
}
