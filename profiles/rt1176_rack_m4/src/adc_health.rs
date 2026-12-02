// SPDX-License-Identifier: AGPL-3.0-or-later
//! The two PCM1863s watched while the rack runs (repo review R6): the boot's set-up
//! (`initialize`) is not the last word on an ADC.  Every [`CHECK_MS`] each ADC's `DEVICE_STATUS`
//! is read (the run state, which leaves "run" when the chip loses its clocks or its BCK PLL) and
//! [`REGS_PER_LOOK`] of the registers the set-up wrote (`Config::writes`, in turn: all of them
//! every two seconds), all plain register reads, which the data sheet's I2C interface allows at
//! any time.  `PLL_CTRL`'s lock bit is not used: in the BCK PLL mode this board runs in, what it
//! reads while running is unmeasured, and the run state already covers a lost lock.
//!
//! What follows (each step confirmed by a second look [`CONFIRM_MS`] later, never on one read):
//!
//! * Running but not flagged (a late ADC, or one back after a clock glitch): flagged
//!   [`adc::RUNNING`], so the M7 ungates its inputs at its next block.
//! * Flagged running but not running: flagged [`adc::NOT_RUNNING`] (the M7 gates its inputs to
//!   zero at its next block); not running for [`NOT_RUNNING_REINIT_MS`]: set up again.
//! * A register off what was written (a chip reset to its defaults: the input select, the LED's
//!   GPIO direction) or no answer twice: gated, then set up again.
//! * Never set up (no ACK, a bus error): set up again.
//!
//! Set-ups after boot back off, 1 s doubling to [`RETRY_MAX_MS`] while they keep failing; the
//! flag goes to `NOT_RUNNING` before the first register write, so the M7 never passes a
//! half-configured ADC's samples.  A register whose read-back differs from the value written at
//! the first look after a set-up is left out of the comparison from then on (a read-only or
//! status bit in it) unless more than [`MAX_QUIRKS`] differ, which is a reset, not a quirk.
//! After a warm start (the M7 restarted this core; the ADCs ran on) the flags stand as they
//! were and the same rules apply, so a broken ADC is set up again there too.
//!
//! **Bench** (off unless set at build): `OSRF_FAULT_ADC2_RESET_S=<n>` resets ADC 2's registers
//! (PAGE = 0xFE) n seconds after this core's start, to watch the check bring it back.

use core::sync::atomic::{AtomicU32, Ordering::{Relaxed, Release}};

use osrf_driver_audio_pcm186x::{reg, Pcm186x, LED_BIT, PAGE_RESET};

use crate::{adc, adc_config, ipc, set_up, PanelBus};
use ipc::control::adc_ev;

/// Between looks at an ADC whose state is settled.
const CHECK_MS: u32 = 500;
/// After a look that found something off, the confirming one.
const CONFIRM_MS: u32 = 50;
/// A set-up ADC not running this long is set up again.
const NOT_RUNNING_REINIT_MS: u32 = 3_000;
/// Set-ups after boot: the first at once, then held off 1 s doubling to this.
const RETRY_MS: u32 = 1_000;
const RETRY_MAX_MS: u32 = 30_000;
/// Written registers read back per look, in turn.
const REGS_PER_LOOK: usize = 3;
/// More registers than this off at the first look after a set-up is a reset, not a quirk.
const MAX_QUIRKS: u32 = 3;
const WRITES: [(u8, u8); 12] = adc_config::CONFIG.writes();

/// The bench's ADC 2 reset, seconds after start (0: none).
const FAULT_ADC2_RESET_S: u32 = match option_env!("OSRF_FAULT_ADC2_RESET_S") {
    Some(v) => {
        let b = v.as_bytes();
        let mut n = 0u32;
        let mut i = 0;
        while i < b.len() {
            assert!(b[i] >= b'0' && b[i] <= b'9', "OSRF_FAULT_ADC2_RESET_S is a number of seconds");
            n = n * 10 + (b[i] - b'0') as u32;
            i += 1;
        }
        n
    }
    None => 0,
};

/// The bits of a written register that read back as written (GPIO_IN_OUT's other bits are the
/// input pins' levels).
const fn mask(r: u8) -> u8 {
    if r == reg::GPIO_IN_OUT {
        LED_BIT
    } else {
        0xFF
    }
}

struct Watch {
    /// Registers (by `WRITES` index) left out of the comparison.
    ignore: u16,
    /// The quirk mask is known (the first look after a set-up, or after a warm start).
    learned: bool,
    rot: usize,
    /// Looks in a row that found the registers off or the chip silent.
    bad: u8,
    /// Looks in a row that found it not running while flagged running.
    stopped: u8,
    next_at: u32,
    /// Since when a set-up ADC has not been running.
    idle_since: Option<u32>,
    retry_ms: u32,
    retry_at: u32,
}

impl Watch {
    const fn new(now: u32) -> Self {
        Watch {
            ignore: 0,
            learned: false,
            rot: 0,
            bad: 0,
            stopped: 0,
            next_at: now.wrapping_add(CHECK_MS),
            idle_since: None,
            retry_ms: RETRY_MS,
            retry_at: 0,
        }
    }
}

struct Health {
    adc1_bus: PanelBus,
    w: [Watch; 2],
    fault_at: Option<u32>,
}

/// Set once by [`install`] before the loop, used only by [`service`] from the panel future: the
/// one task on this core.
static mut HEALTH: Option<Health> = None;

// in the code TCM (not this module's OCRAM, memory.x), as `install` and `emit`: the M4's OCRAM
// slice ran out when `service` went out of line
#[link_section = ".text.adc_health_tcm.now_ms"]
fn now_ms() -> u32 {
    embassy_time::Instant::now().as_millis() as u32
}

fn reached(now: u32, at: u32) -> bool {
    (now.wrapping_sub(at) as i32) >= 0
}

fn flag(i: usize) -> &'static AtomicU32 {
    let c = &ipc::shared().control;
    if i == 0 {
        &c.adc1
    } else {
        &c.adc2
    }
}

/// An event for the M7's event log (`ipc::control::adc_ev`); a full ring drops it (counted).
#[inline(never)]
#[link_section = ".text.adc_health_tcm.emit"]
fn emit(i: usize, kind: u32, before: u32, after: u32, status: u32, detail: u32) {
    let w1 = kind | (i as u32) << 8 | (before & 0xFF) << 16 | (after & 0xFF) << 24;
    ipc::shared().control.adc_log.push([crate::time::now_us(), w1, status, detail]);
}

/// Flag ADC `i` NOT_RUNNING from RUNNING (its inputs gated), counted.
fn gate(i: usize) {
    flag(i).store(adc::NOT_RUNNING, Release);
    ipc::shared().control.adc_gates.fetch_add(if i == 0 { 1 } else { 1 << 16 }, Release);
}

/// The status registers for an event (`adc_ev`'s snapshot), DEVICE_STATUS as the look read it
/// when it has one (the value the decision used).  Only on events: two or three more reads.
async fn snapshot(a: &mut Pcm186x<&mut PanelBus>, dev: Option<Result<u8, ()>>) -> u32 {
    let mut s = 0u32;
    for (k, r) in [reg::DEVICE_STATUS, reg::DIV_STATUS, reg::CLK_STATUS].into_iter().enumerate() {
        let v = match (k, dev) {
            (0, Some(d)) => d,
            _ => a.read(r).await.map_err(|_| ()),
        };
        if let Ok(v) = v {
            s |= (v as u32) << (8 * k) | 1 << (24 + k);
        }
    }
    s
}

/// A future polled from this module's code (OCRAM with `http-api`, memory.x), not inlined into
/// its caller's (the panel host's, in the full code TCM).
struct OutOfLine<F>(F);
impl<F: core::future::Future> core::future::Future for OutOfLine<F> {
    type Output = F::Output;
    #[inline(never)]
    fn poll(self: core::pin::Pin<&mut Self>, cx: &mut core::task::Context<'_>) -> core::task::Poll<F::Output> {
        // SAFETY: projecting the pinned future does not move it
        unsafe { self.map_unchecked_mut(|s| &mut s.0) }.poll(cx)
    }
}

/// Before the loop: ADC 1's bus (nothing else is on it) kept for the checks.
#[link_section = ".text.adc_health_tcm.install"]
pub fn install(adc1_bus: PanelBus) {
    let now = now_ms();
    let c = &ipc::shared().control;
    // the flags as the first start left them, on a warm start (only this core writes them while
    // it runs; the M7 kept them over the restart)
    ipc::invalidate(&c.adc1 as *const AtomicU32 as usize, 8);
    // SAFETY: once, before `run` starts the only future that calls `service`
    unsafe {
        *core::ptr::addr_of_mut!(HEALTH) = Some(Health {
            adc1_bus,
            w: [Watch::new(now), Watch::new(now)],
            fault_at: (FAULT_ADC2_RESET_S != 0).then(|| now.wrapping_add(FAULT_ADC2_RESET_S * 1000)),
        });
    }
}

/// Between panel exchanges (`rack_panel_host.rs` `between_exchanges`): the looks that are due,
/// ADC 2's on the panel's bus.  Polled out of line: inlined, the looks ran from the code TCM.
pub fn service(panel: &mut PanelBus) -> impl core::future::Future<Output = ()> + '_ {
    OutOfLine(serve(panel))
}

async fn serve(panel: &mut PanelBus) {
    // SAFETY: `install` ran before the loop; only this function, from the one panel future,
    // touches it, and it is not re-entered
    let Some(h) = (unsafe { (*core::ptr::addr_of_mut!(HEALTH)).as_mut() }) else { return };
    let now = now_ms();
    if let Some(at) = h.fault_at {
        if reached(now, at) {
            h.fault_at = None;
            // bench: ADC 2's registers back to their defaults, as a supply glitch would
            let _ = Pcm186x::new(&mut *panel).write(reg::PAGE, PAGE_RESET).await;
        }
    }
    let Health { adc1_bus, w, .. } = h;
    for (i, w) in w.iter_mut().enumerate() {
        if !reached(now, w.next_at) {
            continue;
        }
        let bus: &mut PanelBus = if i == 0 { &mut *adc1_bus } else { &mut *panel };
        look(i, bus, w, now).await;
    }
}

async fn look(i: usize, bus: &mut PanelBus, w: &mut Watch, now: u32) {
    let flag = flag(i);
    let state = flag.load(Relaxed);
    w.next_at = now.wrapping_add(CHECK_MS);
    if state != adc::RUNNING && state != adc::NOT_RUNNING {
        // never took a set-up (absent, no pull-ups, a held line), or nothing reported yet
        if reached(now, w.retry_at) {
            again(i, bus, w, now).await;
        }
        return;
    }
    let mut a = Pcm186x::new(&mut *bus);
    let status = a.read(reg::DEVICE_STATUS).await;
    // the written registers: all of them at the first look after a set-up, else a few in turn
    let mut off = 0u32;
    let mut silent = status.is_err();
    let (from, n) = if w.learned { (w.rot, REGS_PER_LOOK) } else { (0, WRITES.len()) };
    let mut quirks = 0u16;
    for k in 0..n {
        if silent {
            break;
        }
        let idx = (from + k) % WRITES.len();
        if w.learned && w.ignore & (1 << idx) != 0 {
            continue;
        }
        let (r, v) = WRITES[idx];
        match a.read(r).await {
            Ok(got) if (got ^ v) & mask(r) == 0 => {}
            Ok(_) => {
                off += 1;
                quirks |= 1 << idx;
            }
            Err(_) => silent = true,
        }
    }
    if !silent && !w.learned {
        if off <= MAX_QUIRKS {
            w.learned = true;
            w.ignore = quirks;
            off = 0;
        }
    } else if !silent {
        w.rot = (w.rot + REGS_PER_LOOK) % WRITES.len();
    }
    let dev = status.as_ref().copied().map_err(|_| ());
    // an event (kind, flag after, detail), logged with its status snapshot below
    let mut event = None;
    let mut setup = false;
    if silent || off != 0 {
        w.bad = w.bad.saturating_add(1);
        if w.bad == 1 {
            event = Some((adc_ev::REGS_OFF, state, off | (silent as u32) << 8 | (quirks as u32) << 16));
        }
        if w.bad < 2 {
            w.next_at = now.wrapping_add(CONFIRM_MS);
        } else {
            setup = reached(now, w.retry_at);
        }
    } else {
        w.bad = 0;
        let running = status.is_ok_and(|s| s & 0x0F == 0x0F);
        if running {
            w.stopped = 0;
            w.idle_since = None;
            if state != adc::RUNNING {
                flag.store(adc::RUNNING, Release);
                event = Some((adc_ev::CLEAR, adc::RUNNING, 0));
            } else {
                // clean and running: the next set-up, if one is ever needed, comes at once
                w.retry_ms = RETRY_MS;
            }
        } else {
            let since = *w.idle_since.get_or_insert(now);
            let mut confirming = false;
            if state == adc::RUNNING {
                w.stopped = w.stopped.saturating_add(1);
                if w.stopped < 2 {
                    event = Some((adc_ev::STOPPED, state, 0));
                    w.next_at = now.wrapping_add(CONFIRM_MS);
                    confirming = true;
                } else {
                    gate(i);
                    event = Some((adc_ev::GATE, adc::NOT_RUNNING, 0));
                }
            }
            setup = !confirming && now.wrapping_sub(since) >= NOT_RUNNING_REINIT_MS && reached(now, w.retry_at);
        }
    }
    if let Some((kind, after, detail)) = event {
        let st = snapshot(&mut a, Some(dev)).await;
        emit(i, kind, state, after, st, detail);
    }
    if setup {
        again(i, bus, w, now).await;
    }
}

/// A set-up after boot: the inputs gated first, the bus recovered if it failed, the set-up
/// (`set_up`: three tries 50 ms apart), the flag from its outcome, the back-off moved on.
async fn again(i: usize, bus: &mut PanelBus, w: &mut Watch, now: u32) {
    let flag = flag(i);
    let before = flag.load(Relaxed);
    if before == adc::RUNNING {
        gate(i);
        emit(i, adc_ev::GATE, before, adc::NOT_RUNNING, 0, 1);
    } else {
        flag.store(adc::NOT_RUNNING, Release);
    }
    // the M7 samples the flag at each block's start (333 us): past it before any write
    embassy_time::Timer::after_millis(2).await;
    if before == adc::BUS_ERROR || w.bad >= 2 {
        let r = bus.recover().await;
        let d = r.scl_low as u32 | (r.sda_low as u32) << 1 | (r.released as u32) << 2 | (r.pulses as u32) << 8;
        emit(i, adc_ev::RECOVER, before, adc::NOT_RUNNING, 0, d);
    }
    let mut a = Pcm186x::new(&mut *bus);
    let st = set_up(&mut a).await;
    let snap = if st == adc::NOT_RUNNING { snapshot(&mut a, None).await } else { 0 };
    flag.store(st, Release);
    emit(i, adc_ev::SETUP, before, st, snap, w.retry_ms);
    let c = &ipc::shared().control;
    c.adc_reinits.fetch_add(if i == 0 { 1 } else { 1 << 16 }, Release);
    *w = Watch {
        retry_ms: (w.retry_ms * 2).min(RETRY_MAX_MS),
        retry_at: now.wrapping_add(w.retry_ms),
        idle_since: (st == adc::NOT_RUNNING).then_some(now),
        ..Watch::new(now)
    };
    // the first look after a set-up comes soon: a running ADC is ungated in ~0.1 s
    w.next_at = now.wrapping_add(100);
}
