// SPDX-License-Identifier: AGPL-3.0-or-later
//! The rack's radio off whenever the firmware stops driving it, and the watchdog that catches a
//! hung transmit path: the Teensy rack's `radio_off.rs` (its reasons and bench history are
//! there: 2026-10-14, a Si4463 left in TX kept a carrier up through a reboot) on this chip.
//!
//! [`radio_off`] drives SDN (J802-2, GPIO_DISP_B2_14 = GPIO11_IO15, active high) high, puts the pad's
//! pull-up on, and stops FlexIO2 (the radio's bit port, and BCK/LRCK with it), with plain
//! register writes: no lock, no executor, safe from the panic handler, the fault handlers and
//! an interrupt.  Called at boot (right after the clock gates are on), before a firmware update
//! writes the NOR, first in the panic handler, in `HardFault` and `DefaultHandler`, and from
//! the watchdog's interrupt before its reset.  Whether a watchdog or software reset of the 1170
//! keeps the pad's pull-up (IOMUXC not reset) is not established here; the boot's
//! [`radio_off`] covers either way.
//!
//! The watchdog is RTWDOG3 (the 1170's WDOG3, an RTWDOG like the 1060's WDOG3, which the
//! Teensy uses): it can be turned off again (CS[UPDATE]), which the firmware update needs (the
//! NOR write masks interrupts for seconds).  Two phases, as on the Teensy: boot
//! ([`boot_arm`], [`BOOT_TIMEOUT_MS`], refreshed by [`boot_step`]) and run ([`run_phase`] once
//! the radio is configured, [`TIMEOUT_MS`], fed by the bit port's writes, [`feed`]).  Its reset
//! goes to the whole system: SRC SRMR WDOG3_RESET_MODE is set to 0 ("reset system") when it is
//! armed (pyOCD's RT1170 target rewrites SRMR, update.rs).
//!
//! Unverified on this chip (nothing here has run on the board): that CS[CLK] = 1 is a 32 kHz
//! LPO on the 1170 (the RT1060's RTWDOG chapter says so for that chip), whether the boot ROM or
//! the runtime leaves RTWDOG3 updatable, and the reset's reach.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

use crate::board::clocks::lpcg;
use crate::board::iomuxc::gpio::Pin as GpioPin;
use crate::board::pads::{ctl, PadAddr};
use crate::map;
use crate::ral;
use crate::ral::interrupt;

const PORT: u8 = map::RACK_RADIO_SDN_GPIO_PORT;
/// SDN's bit on GPIO11 and its pad's GPIO function and registers.
const SDN_BIT: u32 = <map::RackRadioSdn as GpioPin<PORT>>::OFFSET;
const SDN_ALT: u32 = <map::RackRadioSdn as GpioPin<PORT>>::ALT;
const SDN_MUX: u32 = <map::RackRadioSdn as PadAddr>::MUX;
const SDN_CTL: u32 = <map::RackRadioSdn as PadAddr>::CTL;
const _: () = assert!(PORT == 11);

static SDN_READ_HIGH: AtomicBool = AtomicBool::new(false);

/// An LPCG's DIRECT register (CCM + 0x6000 + 0x20 x index, bit 0 on), as `board::clocks::set_gate`.
fn gate(idx: usize) -> *mut u32 {
    (ral::ccm::CCM as usize + 0x6000 + idx * 0x20) as *mut u32
}

/// Shut the radio down (module doc).  Returns whether SDN's pad reads back high (GPIO11 PSR).
pub fn radio_off() -> bool {
    // SAFETY: single-register writes to clock gates, to the SDN pad's GPIO, mux and pad control,
    // and to FlexIO2's control; whoever owned them is not coming back (a reset, a panic, a
    // fault) or not yet started (boot)
    unsafe {
        for g in [lpcg::GPIO, lpcg::IOMUXC] {
            let r = gate(g);
            if r.read_volatile() & 1 == 0 {
                r.write_volatile(r.read_volatile() | 1);
            }
        }
        let gpio11 = &*ral::gpio::GPIO11;
        // SDN first: the carrier stops here
        gpio11.DR_SET.write(1 << SDN_BIT);
        cortex_m::interrupt::free(|_| gpio11.GDIR.write(gpio11.GDIR.read() | (1 << SDN_BIT)));
        (SDN_MUX as *mut u32).write_volatile(SDN_ALT | (1 << 4));
        // the pull-up for when the GPIO lets go (a reset); normal drive
        (SDN_CTL as *mut u32).write_volatile(ctl::PUE | ctl::PUS_UP);
        // the bit port and the I2S clocks: without the interrupt first (a disabled shifter's
        // stale flag would hold the level-sensitive interrupt), then the module off
        cortex_m::peripheral::NVIC::mask(interrupt::FLEXIO2);
        if gate(lpcg::FLEXIO2).read_volatile() & 1 != 0 {
            let f = &*ral::flexio::FLEXIO2;
            f.SHIFTSIEN.write(0);
            f.CTRL.write(0);
        }
        let high = gpio11.PSR.read() & (1 << SDN_BIT) != 0;
        SDN_READ_HIGH.store(high, Ordering::Relaxed);
        high
    }
}

/// What the last [`radio_off`] read back from SDN's pad.
pub fn sdn_read_high() -> bool {
    SDN_READ_HIGH.load(Ordering::Relaxed)
}

// --- the watchdog ----------------------------------------------------------------------------

/// The run phase's timeout (the Teensy's: ~50x the gap between the feeds of a running pump).
pub const TIMEOUT_MS: u32 = 1000;
/// The boot phase's timeout (the Teensy's: ~3x the longest gap between boot steps, the 1 s
/// halves of the USB wait).
pub const BOOT_TIMEOUT_MS: u32 = 3000;
/// The watchdog's clock, CS[CLK] = 1 (LPO, assumed 32.768 kHz: module doc).
const LPO_HZ: u32 = 32_768;
const TOVAL: u32 = (LPO_HZ as u64 * TIMEOUT_MS as u64 / 1000) as u32;
const _: () = assert!(TOVAL <= 0xFFFF);
/// The boot phase counts with CS[PRES] = 1: LPO / 256.
const BOOT_TOVAL: u32 = (LPO_HZ as u64 / 256 * BOOT_TIMEOUT_MS as u64 / 1000) as u32;
const _: () = assert!(BOOT_TOVAL <= 0xFFFF);
/// Writes between counter refreshes.
const FEED_EVERY: u32 = 64;
/// RTWDOG CNT words (32-bit command mode, CS[CMD32EN]).
const UNLOCK: u32 = 0xD928_C520;
const REFRESH: u32 = 0xB480_A602;

static PHASE: AtomicU8 = AtomicU8::new(PHASE_OFF);
const PHASE_OFF: u8 = 0;
const PHASE_BOOT: u8 = 1;
const PHASE_RUN: u8 = 2;
static RUNNING: AtomicBool = AtomicBool::new(false);
static WRITES: AtomicU32 = AtomicU32::new(0);
static LAST_CS: AtomicU32 = AtomicU32::new(0);
static LAST_OK: AtomicBool = AtomicBool::new(false);

fn wdog() -> ral::rtwdog::RTWDOG3 {
    // SAFETY: RTWDOG3's registers; this module is their only user
    unsafe { ral::rtwdog::RTWDOG3::instance() }
}

/// Unlock, then `f` writes the new configuration with interrupts off (the window after the
/// unlock is short); `false` if the watchdog never confirmed it (CS[RCS]).
fn reconfigure(f: impl FnOnce(&ral::rtwdog::RTWDOG3)) -> bool {
    let w = wdog();
    let unlocked = cortex_m::interrupt::free(|_| {
        ral::write_reg!(ral::rtwdog, w, CNT, UNLOCK);
        let mut spins = 0u32;
        while ral::read_reg!(ral::rtwdog, w, CS, ULK == 0) {
            spins += 1;
            if spins > 10_000 {
                return false;
            }
        }
        f(&w);
        true
    });
    if !unlocked {
        return false;
    }
    let mut spins = 0u32;
    while ral::read_reg!(ral::rtwdog, w, CS, RCS == 0) {
        spins += 1;
        if spins > 1_000_000 {
            return false;
        }
    }
    true
}

/// (Re)configure and start the watchdog: LPO clock, `toval` counts (of LPO / 256 with
/// `prescale`), no window, 32-bit commands, its interrupt on ([`radio_off`] before the reset),
/// off while a debugger halts the core, updatable.  `false`, and left as it was, when CS[UPDATE]
/// is 0 (locked until the next reset).
fn start(toval: u32, prescale: bool, phase: u8) -> bool {
    // its clock gate, and its reset to the whole system
    // SAFETY: the LPCG of WDOG3 and SRC's reset-mode register (bits 3:2 only)
    unsafe {
        let g = gate(lpcg::WDOG3);
        g.write_volatile(g.read_volatile() | 1);
        let src = &*ral::src::SRC;
        src.SRMR
            .write(src.SRMR.read() & !ral::src::SRMR::WDOG3_RESET_MODE::mask);
    }
    if ral::read_reg!(ral::rtwdog, wdog(), CS, UPDATE == 0) {
        LAST_CS.store(ral::read_reg!(ral::rtwdog, wdog(), CS), Ordering::Relaxed);
        LAST_OK.store(false, Ordering::Relaxed);
        return false;
    }
    let ok = reconfigure(|w| {
        ral::write_reg!(ral::rtwdog, w, WIN, 0);
        ral::write_reg!(ral::rtwdog, w, TOVAL, toval);
        ral::write_reg!(ral::rtwdog, w, CS,
            CMD32EN: 1, CLK: 1, EN: 1, INT: 1, UPDATE: 1, WAIT: 1, DBG: 0, STOP: 0, PRES: prescale as u32, WIN: 0, FLG: 1);
    });
    let running = ral::read_reg!(ral::rtwdog, wdog(), CS, EN == 1);
    if running {
        ral::write_reg!(ral::rtwdog, wdog(), CNT, REFRESH);
    }
    RUNNING.store(running, Ordering::Relaxed);
    LAST_CS.store(ral::read_reg!(ral::rtwdog, wdog(), CS), Ordering::Relaxed);
    LAST_OK.store(ok && running, Ordering::Relaxed);
    if running {
        PHASE.store(phase, Ordering::Relaxed);
        // SAFETY: the handler below only runs `radio_off`
        unsafe { cortex_m::peripheral::NVIC::unmask(interrupt::RTWDOG3) };
    }
    ok && running
}

/// The boot phase, early in main ([`log_state`] reports it once the port is up).
pub fn boot_arm() {
    start(BOOT_TOVAL, true, PHASE_BOOT);
}

/// A boot step done: refresh the boot phase's count.
pub fn boot_step() {
    if PHASE.load(Ordering::Relaxed) == PHASE_BOOT {
        refresh();
    }
}

/// The run phase: the radio is configured and the stream about to start; from here the bit
/// port's writes feed it.
pub fn run_phase() {
    WRITES.store(0, Ordering::Relaxed);
    if start(TOVAL, false, PHASE_RUN) {
        defmt::info!(
            "watchdog: RTWDOG3 run phase, {} ms, fed by the bit port",
            TIMEOUT_MS
        );
    } else {
        log_state();
    }
}

/// Say what the watchdog is doing.
pub fn log_state() {
    let cs = LAST_CS.load(Ordering::Relaxed);
    let running = RUNNING.load(Ordering::Relaxed);
    let ok = LAST_OK.load(Ordering::Relaxed);
    match PHASE.load(Ordering::Relaxed) {
        PHASE_BOOT if running && ok => {
            defmt::info!("watchdog: RTWDOG3 boot phase, {} ms, refreshed at each boot step (CS {=u32:#010x})", BOOT_TIMEOUT_MS, cs)
        }
        PHASE_RUN if running && ok => defmt::info!(
            "watchdog: RTWDOG3 run phase, {} ms (CS {=u32:#010x})",
            TIMEOUT_MS,
            cs
        ),
        _ if !running && cs & ral::rtwdog::CS::UPDATE::mask == 0 => {
            defmt::error!(
                "watchdog: RTWDOG3 not updatable (CS {=u32:#010x}): running without it",
                cs
            )
        }
        _ if !running => defmt::error!("watchdog: RTWDOG3 off (CS {=u32:#010x})", cs),
        _ => defmt::error!(
            "watchdog: RTWDOG3 did not confirm its configuration (CS {=u32:#010x})",
            cs
        ),
    }
}

/// From the bit port's `write`: refreshes the run phase every [`FEED_EVERY`] calls.  Thread
/// mode only.
pub fn feed() {
    if PHASE.load(Ordering::Relaxed) != PHASE_RUN {
        if PHASE.load(Ordering::Relaxed) == PHASE_BOOT {
            run_phase();
        }
        return;
    }
    if !RUNNING.load(Ordering::Relaxed) {
        return;
    }
    let n = WRITES.load(Ordering::Relaxed).wrapping_add(1);
    WRITES.store(n, Ordering::Relaxed);
    if n % FEED_EVERY == 0 {
        ral::write_reg!(ral::rtwdog, wdog(), CNT, REFRESH);
    }
}

/// Refresh now if it runs (the panic handler's log drain).
pub fn refresh() {
    if RUNNING.load(Ordering::Relaxed) {
        ral::write_reg!(ral::rtwdog, wdog(), CNT, REFRESH);
    }
}

/// Turn the watchdog off (before the firmware update's NOR write, which masks interrupts for
/// seconds, and before the serial downloader).
pub fn disarm() {
    PHASE.store(PHASE_OFF, Ordering::Relaxed);
    if !RUNNING.swap(false, Ordering::Relaxed) {
        return;
    }
    let start = cortex_m::peripheral::DWT::cycle_count();
    let confirmed = reconfigure(|w| {
        ral::modify_reg!(ral::rtwdog, w, CS, EN: 0, INT: 0);
    });
    cortex_m::peripheral::NVIC::mask(interrupt::RTWDOG3);
    // The disable is judged by CS[EN] reading 0, not by CS[RCS] alone: in the boot phase the
    // watchdog counts the LPO / 256 (128 Hz), and its reconfiguration flag came up only after
    // `reconfigure`'s spins ran out, so a disable that took was reported as failed (the parts
    // job at boot ran 125 s without a reset; EN read 0 after 45.5 ms there, 2026-10-27).  Up to `DISABLE_WAIT_MS` for EN.
    const DISABLE_WAIT_MS: u32 = 200;
    let budget = DISABLE_WAIT_MS * (osrf_board_rt1176::core_clock::M7_HZ / 1000);
    // the spin count bounds it too, should the cycle counter not be running yet
    let mut spins = 0u32;
    let off = loop {
        if ral::read_reg!(ral::rtwdog, wdog(), CS, EN == 0) {
            break true;
        }
        spins += 1;
        if cortex_m::peripheral::DWT::cycle_count().wrapping_sub(start) > budget || spins > 20_000_000 {
            break false;
        }
    };
    let us = cortex_m::peripheral::DWT::cycle_count().wrapping_sub(start) / (osrf_board_rt1176::core_clock::M7_HZ / 1_000_000);
    if !off {
        defmt::error!("watchdog: RTWDOG3 did not take the disable (CS {=u32:#010x} after {} us)", ral::read_reg!(ral::rtwdog, wdog(), CS), us);
    } else if !confirmed {
        defmt::info!("watchdog: RTWDOG3 off (EN 0 after {} us; its reconfiguration flag came later)", us);
    }
}

/// The watchdog ran out: the reset follows shortly.  SDN first with one store, then the rest.
#[imxrt_rt::interrupt]
fn RTWDOG3() {
    // SAFETY: a write-1-to-set of SDN's bit
    unsafe { (*ral::gpio::GPIO11).DR_SET.write(1 << SDN_BIT) };
    radio_off();
    // the interrupted code's PC and LR: the exception frame sits just above the registers this
    // handler pushed, the last of which is EXC_RETURN (0xFFFF_FFxx)
    let (mut pc, mut lr) = (0, 0);
    let sp: u32;
    unsafe { core::arch::asm!("mov {}, sp", out(reg) sp) };
    for k in 0..48u32 {
        let v = unsafe { core::ptr::read_volatile((sp + 4 * k) as *const u32) };
        if v & 0xFFFF_FF00 == 0xFFFF_FF00 && matches!(v & 0xF, 1 | 9 | 0xD) {
            let frame = (sp + 4 * (k + 1)) as *const u32;
            unsafe {
                lr = core::ptr::read_volatile(frame.add(5));
                pc = core::ptr::read_volatile(frame.add(6));
            }
            break;
        }
    }
    crate::reset_note::leave(crate::reset_note::KIND_WATCHDOG, pc, lr);
}

// --- faults ----------------------------------------------------------------------------------

/// A fault (the configurable ones escalate here): the radio off, a few seconds for the reset by
/// the watchdog, then a reset of our own (the USB update window comes back after a reboot;
/// the radio stays off through the boot's [`radio_off`]).
#[imxrt_rt::exception]
unsafe fn HardFault(frame: &imxrt_rt::ExceptionFrame) -> ! {
    radio_off();
    crate::reset_note::leave(crate::reset_note::KIND_HARDFAULT, frame.pc(), frame.lr());
    let start = crate::time::now_us();
    while crate::time::now_us().wrapping_sub(start) < 2_000_000 {}
    crate::update::reset()
}

/// An interrupt or exception with no handler of its own: as a fault.
#[imxrt_rt::exception]
unsafe fn DefaultHandler(irqn: i16) {
    radio_off();
    crate::reset_note::leave(crate::reset_note::KIND_DEFAULT, irqn as u32, 0);
    let start = crate::time::now_us();
    while crate::time::now_us().wrapping_sub(start) < 2_000_000 {}
    crate::update::reset()
}
