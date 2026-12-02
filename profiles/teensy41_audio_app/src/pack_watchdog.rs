// SPDX-License-Identifier: AGPL-3.0-or-later
//! Every pack image's watchdog (the RTWDOG) and its way down after a panic or a fault: a pack
//! that stops resets and comes back on its own, it never sits silent until a power cycle.
//!
//! Until 2026-10-26 only the gig image (`gig.rs`) armed the watchdog, fed whenever the DAC
//! feed's interrupt and the radio task moved; both keep moving while the audio task is wedged
//! (the sink side plays silence).  Here, in every pack image:
//! * [`boot_arm`], first thing in the pack's set-up: [`BOOT_TIMEOUT_MS`] for the set-up (the
//!   codec's tries, the radios' configuration);
//! * [`watchdog_task`] (thread executor, the lowest priority) then runs it at
//!   [`RUN_TIMEOUT_MS`], refreshed only when `osrf_app_audio_link::pack_watch::Feeder` says the
//!   audio pipeline advanced: the DAC feed's interrupt, the sink side and the radio task moved,
//!   and the audio task finished a step -- or no block came for it to process (no rack on the
//!   air is not a fault).  The task running at all says the thread executor, under every
//!   interrupt, is not starved;
//! * a panic (main.rs) logs, drains the log for [`PANIC_DRAIN_MS`] and resets ([`reset_now`]);
//!   a HardFault (the configurable faults escalate to it) or an interrupt with no handler
//!   resets at once.  Should the system reset request not take, the watchdog, no longer
//!   refreshed, resets within [`RUN_TIMEOUT_MS`].
//!
//! The RTWDOG stops while a debugger halts the core (CS[DBG] = 0), as before; it is off again
//! before the reboot into the bootloader ([`disarm`]).
//!
//! Bench fault injection (`OSRF_PACK_FAULT=<what>` at build, off by default):
//! [`FAULT_AFTER_S`] seconds after the pack's set-up ends (`OSRF_PACK_FAULT_S`, default 20),
//! `panic` panics in the audio task, `spin` spins in it forever (its interrupt starves the
//! decoder and the thread executor), `stall` stops polling it (a wedge: everything else runs;
//! only seen with blocks arriving, i.e. the rack on the air) and `sai_fault` executes an
//! undefined instruction in the SAI1 (DAC feed) interrupt (a HardFault).  The boot after says
//! why it reset (SRC_SRSR).

use crate::ral;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use embassy_time::Timer;
use osrf_app_audio_link::pack_watch::{Feeder, Progress, Verdict};

/// From the start of the pack's set-up to [`watchdog_task`]'s start: the codec's ten tries
/// (500 ms I2C timeout, 200 ms apart) and its unmute (2 s) fit with room; a radio that never
/// answers resets the board every this often (the gig image's figure).
pub const BOOT_TIMEOUT_MS: u32 = 12_000;
/// Running: [`watchdog_task`] looks every [`LOOK_MS`]; this many ms with no look that feeds
/// resets the pack.  2 s (the gig image's figure) until 2026-10-26; the looks' own stats then
/// put the longest time between looks at 100 ms over 10 min on the bench, so 1 s is ten times
/// that and halves a spin's wait (a spin that starves the thread executor stops the looks; a
/// stall is caught sooner by [`STALL_LOOKS`]).
pub const RUN_TIMEOUT_MS: u32 = 1_000;
pub const LOOK_MS: u64 = 100;
/// Looks in a row that see the audio pipeline stood still (the thread executor still running)
/// before the pack resets itself, not waiting out [`RUN_TIMEOUT_MS`]: a stall then costs ~0.3 s
/// before the reset, not ~2 s.  Each look covers 100 ms, in which a running pack takes ~300 DAC
/// interrupts and blocks, so even one still look is a stop; three leave room for a look that
/// straddles a long log write.  A spin that starves the thread executor stops the looks
/// themselves and still waits for the RTWDOG.
pub const STALL_LOOKS: u32 = 3;
/// Looks between the watchdog's own stats lines (20 s).
const STATS_LOOKS: u32 = 200;
/// A panic's log drain before the reset.
pub const PANIC_DRAIN_MS: u32 = 100;
/// The RTWDOG counts the 32 kHz LPO / 256 (CS[PRES]) here: 128 Hz.
const TICK_HZ: u32 = 32_768 / 256;
const BOOT_TOVAL: u32 = TICK_HZ * BOOT_TIMEOUT_MS / 1000;
const RUN_TOVAL: u32 = TICK_HZ * RUN_TIMEOUT_MS / 1000;
const _: () = assert!(BOOT_TOVAL <= 0xFFFF && RUN_TOVAL <= 0xFFFF);
const UNLOCK: u32 = 0xD928_C520;
const REFRESH: u32 = 0xB480_A602;
static RUNNING: AtomicBool = AtomicBool::new(false);
static LAST_CS: AtomicU32 = AtomicU32::new(0);

fn rtwdog() -> ral::rtwdog::RTWDOG {
    // SAFETY: the RTWDOG's registers; on a pack this module is their only user after the
    // runtime's start-up code turned the watchdog off
    unsafe { ral::rtwdog::RTWDOG::instance() }
}

/// (Re)start it with `toval` ticks (as the rack's `radio_off::start`, without its interrupt:
/// the pack has no radio transmitting to take down first).  `false` when CS[UPDATE] is 0 (the
/// configuration locked until the next reset) or it did not take.
fn start(toval: u32) -> bool {
    let w = rtwdog();
    if ral::read_reg!(ral::rtwdog, w, CS, UPDATE == 0) {
        LAST_CS.store(ral::read_reg!(ral::rtwdog, w, CS), Relaxed);
        return false;
    }
    let unlocked = cortex_m::interrupt::free(|_| {
        ral::write_reg!(ral::rtwdog, w, CNT, UNLOCK);
        let mut spins = 0u32;
        while ral::read_reg!(ral::rtwdog, w, CS, ULK == 0) {
            spins += 1;
            if spins > 10_000 {
                return false;
            }
        }
        ral::write_reg!(ral::rtwdog, w, WIN, 0);
        ral::write_reg!(ral::rtwdog, w, TOVAL, toval);
        ral::write_reg!(ral::rtwdog, w, CS,
            CMD32EN: 1, CLK: 1, EN: 1, INT: 0, UPDATE: 1, WAIT: 1, DBG: 0, STOP: 0, PRES: 1, WIN: 0, FLG: 1);
        true
    });
    let mut spins = 0u32;
    while unlocked && ral::read_reg!(ral::rtwdog, w, CS, RCS == 0) {
        spins += 1;
        if spins > 1_000_000 {
            break;
        }
    }
    let running = ral::read_reg!(ral::rtwdog, w, CS, EN == 1);
    if running {
        ral::write_reg!(ral::rtwdog, w, CNT, REFRESH);
    }
    RUNNING.store(running, Relaxed);
    LAST_CS.store(ral::read_reg!(ral::rtwdog, w, CS), Relaxed);
    running
}

/// First thing in the pack's set-up: the reset that started this boot (SRC_SRSR, cleared
/// after), then the boot phase.
pub fn boot_arm() {
    // SAFETY: SRC_SRSR, read and its sticky bits cleared (write 1 to clear); nothing else here
    // uses it
    let src = unsafe { ral::src::SRC::instance() };
    let srsr = ral::read_reg!(ral::src, src, SRSR);
    ral::write_reg!(ral::src, src, SRSR, srsr);
    // RT1060 reference manual, SRC_SRSR: bit 0 power-on/pin reset, 1 lockup or system reset
    // request, 4 WDOG1, 5/6 JTAG, 7 WDOG3 (the RTWDOG), 8 temperature
    defmt::info!("pack: reset cause SRC_SRSR {=u32:#06x}{}{}", srsr,
        if srsr & (1 << 7) != 0 { " (watchdog)" } else { "" },
        if srsr & (1 << 1) != 0 { " (system reset request: a panic or fault reset)" } else { "" });
    if start(BOOT_TOVAL) {
        defmt::info!("pack watchdog: armed, {} ms for the set-up", BOOT_TIMEOUT_MS);
    } else {
        defmt::error!("pack watchdog: not armed (CS {=u32:#010x}): running without it", LAST_CS.load(Relaxed));
    }
}

fn run_phase() {
    if !RUNNING.load(Relaxed) {
        return;
    }
    if start(RUN_TOVAL) {
        defmt::info!("pack watchdog: {} ms, fed while the audio pipeline advances (looks every {} ms)", RUN_TIMEOUT_MS, LOOK_MS);
    } else {
        defmt::error!("pack watchdog: run phase did not take (CS {=u32:#010x})", LAST_CS.load(Relaxed));
    }
}

/// Refresh now if it runs.
pub fn refresh() {
    if RUNNING.load(Relaxed) {
        ral::write_reg!(ral::rtwdog, rtwdog(), CNT, REFRESH);
    }
}

/// Off (before the reboot into the bootloader, which would not feed it).
pub fn disarm() {
    if !RUNNING.swap(false, Relaxed) {
        return;
    }
    let w = rtwdog();
    cortex_m::interrupt::free(|_| {
        ral::write_reg!(ral::rtwdog, w, CNT, UNLOCK);
        let mut spins = 0u32;
        while ral::read_reg!(ral::rtwdog, w, CS, ULK == 0) && spins < 10_000 {
            spins += 1;
        }
        ral::modify_reg!(ral::rtwdog, w, CS, EN: 0, INT: 0);
    });
}

/// The watchdog's feeder (thread executor): every [`LOOK_MS`], a refresh when the
/// `pack_watch::Feeder` says the audio pipeline advanced.  The first look that does not is
/// logged (which part stood still); the reset follows [`RUN_TIMEOUT_MS`] after the last
/// refresh.
#[embassy_executor::task]
pub async fn watchdog_task() {
    run_phase();
    let mut feeder = Feeder::new();
    let mut last = Verdict::Feed;
    // still looks in a row; the most in a row and the longest time between looks (ms) since the
    // last stats line, and over the boot
    let mut still = 0u32;
    let (mut still_most, mut still_most_boot) = (0u32, 0u32);
    let (mut gap_most, mut gap_most_boot) = (0u64, 0u64);
    let mut looks = 0u32;
    let mut at = embassy_time::Instant::now();
    loop {
        Timer::after_millis(LOOK_MS).await;
        let now = embassy_time::Instant::now();
        let gap = (now - at).as_millis();
        at = now;
        gap_most = gap_most.max(gap);
        gap_most_boot = gap_most_boot.max(gap);
        let v = feeder.look(Progress::now(crate::sai_out::OUT_IRQS.load(Relaxed)));
        if v == Verdict::Feed {
            refresh();
            still = 0;
        } else {
            still += 1;
            still_most = still_most.max(still);
            still_most_boot = still_most_boot.max(still);
            if last == Verdict::Feed {
                defmt::warn!("pack watchdog: not fed: {} stood still for {} ms", v, LOOK_MS);
            }
            if still >= STALL_LOOKS {
                // the panic path drains the log and resets (`reset_now`)
                panic!("pack watchdog: {:?} stood still for {} looks ({} ms): reset", v, still, still as u64 * LOOK_MS);
            }
        }
        last = v;
        looks = looks.wrapping_add(1);
        if looks % STATS_LOOKS == 0 {
            defmt::info!("pack watchdog: most still looks in a row {} (boot {}), longest between looks {} ms (boot {}), every {} ms", still_most, still_most_boot, gap_most, gap_most_boot, LOOK_MS);
            still_most = 0;
            gap_most = 0;
        }
    }
}

/// The machine stops for good (a panic after its log, a fault): reset now by the system reset
/// request.  Should that not take, the watchdog (no longer refreshed) resets within
/// [`RUN_TIMEOUT_MS`] (or [`BOOT_TIMEOUT_MS`] in the set-up).
pub fn reset_now() -> ! {
    cortex_m::peripheral::SCB::sys_reset()
}

/// A fault (the configurable ones escalate here: nothing sets their SHCSR enables): reset.
#[imxrt_rt::exception]
unsafe fn HardFault(_frame: &imxrt_rt::ExceptionFrame) -> ! {
    reset_now()
}

/// An interrupt or exception with no handler of its own (the runtime's default spins): reset.
#[imxrt_rt::exception]
unsafe fn DefaultHandler(_irqn: i16) {
    reset_now()
}

// --- bench fault injection ---------------------------------------------------------------------

/// `OSRF_PACK_FAULT` at build (see the module doc); `None` in every normal image.
pub const FAULT: Option<&str> = option_env!("OSRF_PACK_FAULT");
pub const FAULT_AFTER_S: u64 = match option_env!("OSRF_PACK_FAULT_S") {
    Some(v) => crate::parse_u32(v.as_bytes()) as u64,
    None => 20,
};
const _: () = assert!(
    FAULT.is_none() || fault_is("panic") || fault_is("spin") || fault_is("stall") || fault_is("sai_fault"),
    "OSRF_PACK_FAULT is one of panic, spin, stall, sai_fault"
);
const fn fault_is(what: &str) -> bool {
    match FAULT {
        Some(w) => {
            let (a, b) = (w.as_bytes(), what.as_bytes());
            if a.len() != b.len() {
                return false;
            }
            let mut i = 0;
            while i < a.len() {
                if a[i] != b[i] {
                    return false;
                }
                i += 1;
            }
            true
        }
        None => false,
    }
}
/// `sai_fault`: set when it is time; the SAI1 interrupt then faults ([`sai_fault_check`]).
static SAI_FAULT_NOW: AtomicBool = AtomicBool::new(false);

/// The audio task's future, with `OSRF_PACK_FAULT=panic|spin|stall` acted on in it
/// [`FAULT_AFTER_S`] after the start; as it is otherwise.  A future of its own, not an async
/// fn: an async wrapper held the audio task's future twice over in its state and the image's
/// DTCM overflowed by ~46 KB.
pub fn audio_with_fault<F: core::future::Future>(f: F) -> AudioFault<F> {
    let on = fault_is("panic") || fault_is("spin") || fault_is("stall");
    if on {
        defmt::warn!("OSRF_PACK_FAULT: {} in the audio task in {} s", FAULT, FAULT_AFTER_S);
    }
    AudioFault { inner: f, timer: on.then(|| Timer::after_secs(FAULT_AFTER_S)), stalled: false }
}

pub struct AudioFault<F> {
    inner: F,
    timer: Option<Timer>,
    stalled: bool,
}

impl<F: core::future::Future> core::future::Future for AudioFault<F> {
    type Output = F::Output;
    fn poll(self: core::pin::Pin<&mut Self>, cx: &mut core::task::Context<'_>) -> core::task::Poll<F::Output> {
        // SAFETY: `inner` is pinned with `self` and never moved out (it is only polled in
        // place below); `timer` and `stalled` are not structurally pinned
        let this = unsafe { self.get_unchecked_mut() };
        if this.stalled {
            return core::task::Poll::Pending;
        }
        if let Some(t) = this.timer.as_mut() {
            if core::pin::Pin::new(t).poll(cx).is_ready() {
                this.timer = None;
                defmt::warn!("OSRF_PACK_FAULT: {} in the audio task now", FAULT);
                if fault_is("panic") {
                    panic!("OSRF_PACK_FAULT=panic");
                }
                if fault_is("spin") {
                    loop {
                        cortex_m::asm::nop();
                    }
                }
                // stall: the audio task is never polled again
                this.stalled = true;
                return core::task::Poll::Pending;
            }
        }
        // SAFETY: see above
        unsafe { core::pin::Pin::new_unchecked(&mut this.inner) }.poll(cx)
    }
}

/// `OSRF_PACK_FAULT=sai_fault`: arm the SAI1 interrupt's fault [`FAULT_AFTER_S`] from now.
#[embassy_executor::task]
pub async fn sai_fault_task() {
    defmt::warn!("OSRF_PACK_FAULT: sai_fault (a HardFault in the SAI1 interrupt) in {} s", FAULT_AFTER_S);
    Timer::after_secs(FAULT_AFTER_S).await;
    defmt::warn!("OSRF_PACK_FAULT: sai_fault now");
    Timer::after_millis(50).await; // the line out first
    SAI_FAULT_NOW.store(true, Relaxed);
}

/// Whether this image injects `sai_fault` (the pack spawns [`sai_fault_task`]).
pub const SAI_FAULT: bool = fault_is("sai_fault");

/// From the SAI1 interrupt: the injected fault, once armed (compiled out unless `sai_fault`).
#[inline(always)]
pub fn sai_fault_check() {
    if SAI_FAULT && SAI_FAULT_NOW.load(Relaxed) {
        cortex_m::asm::udf();
    }
}
