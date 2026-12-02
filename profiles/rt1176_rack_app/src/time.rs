// SPDX-License-Identifier: AGPL-3.0-or-later
//! GPT1 at 1 MHz (its root the 24 MHz crystal, its prescaler / 24; not the root / 24, the
//! bring-up app's `time.rs`, see [`init`]): the free-running count behind [`now_us`] (delays, the I2C guard's deadlines, defmt timestamps)
//! and embassy-time's driver, the Teensy rack's GPT1 driver (`profiles/teensy41_audio_app`
//! main.rs) on this chip: OCR2 at half the count's range and the rollover advance a period
//! counter, so `now()` is 64 bits without a lock; OCR1 is the alarm.

use core::cell::{Cell, RefCell};
use core::sync::atomic::{compiler_fence, AtomicU32, Ordering};
use core::task::Waker;

use critical_section::{CriticalSection, Mutex};
use embassy_time_driver::Driver;
use embassy_time_queue_utils::Queue;

use crate::board::clocks::{self, lpcg, mux, root};
use crate::ral;
use crate::ral::interrupt;

const _: () = assert!(embassy_time_driver::TICK_HZ == 1_000_000);

fn gpt1() -> ral::gpt::GPT1 {
    // SAFETY: GPT1's registers; after `init` the driver and its interrupt are their only users
    unsafe { ral::gpt::GPT1::instance() }
}

/// Microseconds since `init`, wrapping at 2^32 (71 minutes).
pub fn now_us() -> u32 {
    ral::read_reg!(ral::gpt, gpt1(), CNT)
}

/// Busy-wait at least `us` microseconds.
pub fn delay_us(us: u32) {
    let start = now_us();
    while now_us().wrapping_sub(start) <= us {}
}

defmt::timestamp!("{=u32:us}", now_us());

/// Half of the 32-bit counter range: OCR2 fires here so `period` advances twice per wrap.
const HALF_PERIOD: u32 = 0x8000_0000;

struct AlarmState {
    /// Tick the armed alarm is due at; `u64::MAX` when nothing is armed.
    timestamp: Cell<u64>,
}

struct GptDriver {
    /// Half-wraps seen: incremented at CNT == 0x8000_0000 (OCR2) and at the rollover.
    period: AtomicU32,
    alarm: Mutex<AlarmState>,
    queue: Mutex<RefCell<Queue>>,
}

embassy_time_driver::time_driver_impl!(static DRIVER: GptDriver = GptDriver {
    period: AtomicU32::new(0),
    alarm: Mutex::new(AlarmState { timestamp: Cell::new(u64::MAX) }),
    queue: Mutex::new(RefCell::new(Queue::new())),
});

/// 64-bit tick from the period counter and the 32-bit CNT: `period`'s parity says which half
/// CNT is in, so a stale `period` (its interrupt not yet serviced) still gives the right value.
fn calc_now(period: u32, counter: u32) -> u64 {
    ((period as u64) << 31) + ((counter ^ ((period & 1) << 31)) as u64)
}

impl Driver for GptDriver {
    fn now(&self) -> u64 {
        let period = self.period.load(Ordering::Relaxed);
        compiler_fence(Ordering::Acquire);
        calc_now(period, now_us())
    }

    fn schedule_wake(&self, at: u64, waker: &Waker) {
        critical_section::with(|cs| {
            let mut queue = self.queue.borrow(cs).borrow_mut();
            if queue.schedule_wake(at, waker) {
                let mut next = queue.next_expiration(self.now());
                while !self.set_alarm(cs, next) {
                    next = queue.next_expiration(self.now());
                }
            }
        })
    }
}

impl GptDriver {
    /// Arm OCR1 for `at`; `false` if `at` is already past (nothing stays armed).
    fn set_alarm(&self, cs: CriticalSection, at: u64) -> bool {
        let alarm = self.alarm.borrow(cs);
        alarm.timestamp.set(at);
        let gpt = gpt1();
        // only the low 32 bits are compared: an alarm more than 2^32 ticks out fires early and
        // `on_interrupt` re-arms it
        ral::write_reg!(ral::gpt, gpt, OCR[0], at as u32);
        ral::modify_reg!(ral::gpt, gpt, IR, OF1IE: 1);
        if at <= self.now() {
            ral::modify_reg!(ral::gpt, gpt, IR, OF1IE: 0);
            ral::write_reg!(ral::gpt, gpt, SR, OF1: 1);
            alarm.timestamp.set(u64::MAX);
            false
        } else {
            true
        }
    }

    fn trigger_alarm(&self, cs: CriticalSection) {
        let mut next = self
            .queue
            .borrow(cs)
            .borrow_mut()
            .next_expiration(self.now());
        while !self.set_alarm(cs, next) {
            next = self
                .queue
                .borrow(cs)
                .borrow_mut()
                .next_expiration(self.now());
        }
    }

    fn on_interrupt(&self) {
        let gpt = gpt1();
        let sr = ral::read_reg!(ral::gpt, gpt, SR);
        // each flag cleared with its own write-1, so one that sets between the read and the
        // write is not lost
        if sr & ral::gpt::SR::OF2::mask != 0 {
            ral::write_reg!(ral::gpt, gpt, SR, OF2: 1);
            self.period.fetch_add(1, Ordering::Relaxed);
        }
        if sr & ral::gpt::SR::ROV::mask != 0 {
            ral::write_reg!(ral::gpt, gpt, SR, ROV: 1);
            self.period.fetch_add(1, Ordering::Relaxed);
        }
        if sr & ral::gpt::SR::OF1::mask != 0 {
            critical_section::with(|cs| {
                ral::write_reg!(ral::gpt, gpt, SR, OF1: 1);
                let due = self.alarm.borrow(cs).timestamp.get();
                if due <= self.now() {
                    self.trigger_alarm(cs);
                }
            });
        }
    }
}

/// GPT1 at 1 MHz, counting up from 0 and wrapping at 2^32, with the driver's interrupts (OCR2
/// at half range, rollover) on.  Once, before the executor runs anything that waits.
pub fn init(ccm: &ral::ccm::CCM) {
    clocks::set_gate(ccm, lpcg::GPT1, false);
    // the root at 24 MHz and the count / 24 by GPT's prescaler: a read of CNT waits for the
    // GPT's clock domain, ~1-2 us on a 1 MHz root, and holds the peripheral bridge FlexIO2 is on
    // while it waits; with both cores reading it, the I2S DMA missed its 10.4 us word deadline
    // ~3.5 times a second from the M4's reads alone (2026-10-22; the Teensy's GPT1, 1.3-1.8k
    // cycles a read on a 1 MHz clock, ~95 on 24 MHz)
    clocks::set_root(ccm, root::GPT1, mux::OSC_24M, 1);
    clocks::set_gate(ccm, lpcg::GPT1, true);
    let g = gpt1();
    ral::write_reg!(ral::gpt, g, CR, 0);
    ral::write_reg!(ral::gpt, g, CR, SWR: 1);
    while ral::read_reg!(ral::gpt, g, CR, SWR == 1) {}
    ral::write_reg!(ral::gpt, g, PR, PRESCALER: 23);
    ral::write_reg!(ral::gpt, g, OCR[1], HALF_PERIOD);
    // NXP's order (RM, GPT "selecting the clock source"; ERR003777, a clock-source change can
    // raise a stale flag): interrupts off, the clock source chosen, every status flag cleared,
    // then enabled, then the interrupts on.  A stale ROV or OF2 taken as real would advance the
    // half-wrap count and move now() by ~35 min.
    ral::write_reg!(ral::gpt, g, IR, 0);
    // CLKSRC 1: the peripheral clock (the GPT1 root); free-run; reset the counter on enable
    ral::write_reg!(ral::gpt, g, CR, CLKSRC: 1, FRR: 1, ENMOD: 1);
    ral::write_reg!(ral::gpt, g, SR, 0x3F);
    ral::modify_reg!(ral::gpt, g, CR, EN: 1);
    ral::write_reg!(ral::gpt, g, IR, OF2IE: 1, ROVIE: 1);
    // SAFETY: the handler below is the only consumer of GPT1's interrupt
    // below the watchdog's interrupt (priority 0), so a stuck handler still gets its note
    unsafe {
        let mut cp = cortex_m::Peripherals::steal();
        cp.NVIC.set_priority(interrupt::GPT1, 0x40);
        cortex_m::peripheral::NVIC::unmask(interrupt::GPT1)
    };
}

#[imxrt_rt::interrupt]
fn GPT1() {
    DRIVER.on_interrupt();
}
