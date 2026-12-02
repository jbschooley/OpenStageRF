// SPDX-License-Identifier: AGPL-3.0-or-later
//! L3/L7 of `BRINGUP_PLAN.md`: the async runtime on the Teensy 4.1.
//!
//! `embassy-executor`'s Cortex-M thread executor with an `embassy-time` driver
//! written here against **GPT1** (BRINGUP_PLAN.md R-Teensy-3 proposed the PIT;
//! see "Why GPT" below).  Three tasks:
//!
//! - `blink`: LED (pin 13) toggled every 500 ms through `Timer::after`.
//! - `usb_poll`: `poller.poll()` in a loop that yields to the executor after
//!   every call.  imxrt-log's USB CDC logger only transmits when polled from
//!   the main thread/a task (found on this board 2026-09-17: the interrupt-driven
//!   mode and polling from an ISR produced zero bytes), so this task is the
//!   logger's engine and the executor never idles.
//! - `accuracy`: every 5 s compares the elapsed `embassy-time` ticks against the
//!   DWT cycle counter (600 MHz) and logs the error in ppm.  Both derive from
//!   the 24 MHz crystal (DWT via the ARM PLL, GPT1 via PERCLK), so this checks
//!   the driver's tick arithmetic (prescaler, 64-bit extension), not the crystal.
//!
//! # Why GPT, and the tick rate
//!
//! The PIT's channels are 32-bit *down* counters with no compare register: an
//! alarm means re-loading a one-shot channel with a delta, and `now()` is the
//! chained LTMR64 value inverted.  The GPT is a 32-bit *up* counter with three
//! output-compare registers and a rollover interrupt, the shape every embassy
//! time driver is built on: OCR1 is the alarm, OCR2 at 0x8000_0000 plus the
//! rollover interrupt bump a `period` counter twice per wrap, and `now()` is a
//! lock-free `period`/`CNT` combination (the embassy-stm32 pattern).  GPT1 is
//! clocked from PERCLK, which `teensy4-bsp` sets to exactly 1 MHz
//! (`board::PERCLK_FREQUENCY`, 24 MHz crystal / 24), so the tick is 1 MHz with a
//! divider of 1 -- embassy-time's `tick-hz-1_000_000`, asserted at compile time
//! below.  A 32-bit counter at 1 MHz wraps every 71.6 min; the period counter
//! extends it to 64 bits.
//!
//! Status: builds for `thumbv7em-none-eabihf`; NOT flashed or run on hardware.

#![no_std]
#![no_main]

use core::cell::{Cell, RefCell};
use core::sync::atomic::{compiler_fence, AtomicU32, Ordering};
use core::task::Waker;

use teensy4_bsp as bsp;
use teensy4_panic as _;

use bsp::board;
use bsp::hal;
use bsp::interrupt;
use bsp::ral;

use critical_section::{CriticalSection, Mutex};
use embassy_executor::Spawner;
use embassy_futures::yield_now;
use embassy_time::{Instant, Timer};
use embassy_time_driver::Driver;
use embassy_time_queue_utils::Queue;

defmt::timestamp!("{=u64:us}", Instant::now().as_micros());

// --- embassy-time driver on GPT1 ----------------------------------------------------------

/// GPT1 counts PERCLK ticks with a divider of 1: the embassy tick must be PERCLK.
const _: () = assert!(board::PERCLK_FREQUENCY as u64 == embassy_time_driver::TICK_HZ);

/// Half of the 32-bit counter range: OCR2 fires here so `period` advances twice per wrap.
const HALF_PERIOD: u32 = 0x8000_0000;

struct AlarmState {
    /// Tick the armed alarm is due at; `u64::MAX` when nothing is armed.
    timestamp: Cell<u64>,
}

struct GptDriver {
    /// Number of half-wraps seen: incremented at CNT == 0x8000_0000 (OCR2) and
    /// at rollover.  `now()` combines it with CNT without a lock; the arithmetic
    /// stays correct as long as each interrupt is serviced within 2^31 ticks.
    period: AtomicU32,
    alarm: Mutex<AlarmState>,
    queue: Mutex<RefCell<Queue>>,
}

embassy_time_driver::time_driver_impl!(static DRIVER: GptDriver = GptDriver {
    period: AtomicU32::new(0),
    alarm: Mutex::new(AlarmState { timestamp: Cell::new(u64::MAX) }),
    queue: Mutex::new(RefCell::new(Queue::new())),
});

/// The GPT1 register block.  The `Gpt` handle from the BSP is consumed by
/// [`init`]; afterwards the driver and its ISR are the block's only users.
fn gpt1() -> ral::gpt::GPT1 {
    // SAFETY: a pointer to GPT1's registers; the driver is the sole owner after `init`.
    unsafe { ral::gpt::GPT1::instance() }
}

/// 64-bit tick from the period counter and the 32-bit CNT.  `period` advances
/// at the half-way mark and at the wrap, so its parity says which half CNT is
/// in; XOR-ing that in makes a stale `period` (interrupt not yet serviced)
/// still produce the right value.
fn calc_now(period: u32, counter: u32) -> u64 {
    ((period as u64) << 31) + ((counter ^ ((period & 1) << 31)) as u64)
}

impl Driver for GptDriver {
    fn now(&self) -> u64 {
        let period = self.period.load(Ordering::Relaxed);
        compiler_fence(Ordering::Acquire);
        let counter = ral::read_reg!(ral::gpt, gpt1(), CNT);
        calc_now(period, counter)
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
    /// Arm OCR1 for `at`.  Returns `false` if `at` is already in the past (the
    /// compare may have been missed), in which case nothing stays armed.
    fn set_alarm(&self, cs: CriticalSection, at: u64) -> bool {
        let alarm = self.alarm.borrow(cs);
        alarm.timestamp.set(at);
        let gpt = gpt1();
        // Only the low 32 bits are compared: an alarm more than 2^32 ticks out
        // fires early and `on_interrupt` re-arms it (it leaves OCR1 as is).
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
        let mut next = self.queue.borrow(cs).borrow_mut().next_expiration(self.now());
        while !self.set_alarm(cs, next) {
            next = self.queue.borrow(cs).borrow_mut().next_expiration(self.now());
        }
    }

    fn on_interrupt(&self) {
        let gpt = gpt1();
        let sr = ral::read_reg!(ral::gpt, gpt, SR);
        // Each flag is cleared with its own write-1 so a flag that sets between
        // the read and the write is not lost (the HAL's `clear_elapsed` would
        // write back every flag it read).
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
                // else: an early fire of a far-future alarm; OCR1 still holds
                // its low 32 bits and fires again on the next wrap.
            });
        }
    }

    /// Start GPT1 as the time base.  Called once, before the executor runs.
    fn init(gpt: hal::gpt::Gpt) {
        let mut gpt = gpt;
        // PERCLK (1 MHz on this board), no further division, free-running 32-bit count.
        gpt.set_clock_source(hal::gpt::ClockSource::PeripheralClock);
        gpt.set_divider(1);
        gpt.set_mode(hal::gpt::Mode::FreeRunning);
        gpt.set_reset_on_enable(true);
        gpt.set_wait_mode_enable(true);
        gpt.set_output_compare_count(hal::gpt::OutputCompareRegister::OCR2, HALF_PERIOD);
        gpt.set_output_interrupt_on_compare(hal::gpt::OutputCompareRegister::OCR2, true);
        gpt.set_rollover_interrupt_enable(true);
        gpt.enable();
        // The handle is just a pointer; keep it from ever running a destructor.
        core::mem::forget(gpt);
        // SAFETY: the handler below is the only consumer of GPT1's interrupt.
        unsafe { cortex_m::peripheral::NVIC::unmask(interrupt::GPT1) };
    }
}

#[bsp::rt::interrupt]
fn GPT1() {
    DRIVER.on_interrupt();
}

// --- tasks --------------------------------------------------------------------------------

#[embassy_executor::task]
async fn blink(led: board::Led) {
    loop {
        led.toggle();
        Timer::after_millis(500).await;
    }
}

/// The USB CDC logger's engine: poll, yield, repeat.
#[embassy_executor::task]
async fn usb_poll(mut poller: imxrt_log::Poller) {
    loop {
        poller.poll();
        yield_now().await;
    }
}

/// Every 5 s: elapsed embassy ticks vs elapsed DWT cycles, error in ppm.  The
/// DWT wraps every 7.16 s at 600 MHz, so a 5 s interval fits in one wrap.
#[embassy_executor::task]
async fn accuracy() {
    const INTERVAL_S: u64 = 5;
    let mut last_cycles = cortex_m::peripheral::DWT::cycle_count();
    let mut last_instant = Instant::now();
    let mut n: u32 = 0;
    loop {
        Timer::after_secs(INTERVAL_S).await;
        let cycles = cortex_m::peripheral::DWT::cycle_count();
        let instant = Instant::now();
        let d_cycles = cycles.wrapping_sub(last_cycles) as u64;
        let d_ticks = (instant - last_instant).as_ticks();
        last_cycles = cycles;
        last_instant = instant;
        n += 1;
        // Elapsed time by the DWT, in embassy ticks (1 MHz).
        let dwt_ticks =
            d_cycles * embassy_time_driver::TICK_HZ / board::ARM_FREQUENCY as u64;
        let err_ppm = (d_ticks as i64 - dwt_ticks as i64) * 1_000_000 / dwt_ticks as i64;
        defmt::info!(
            "accuracy #{=u32}: embassy {=u64} ticks vs DWT {=u64} ticks ({=u64} cycles): error {=i64} ppm; now={=u64} us",
            n,
            d_ticks,
            dwt_ticks,
            d_cycles,
            err_ppm,
            instant.as_micros()
        );
    }
}

#[embassy_executor::main(entry = "teensy4_bsp::rt::entry")]
async fn main(spawner: Spawner) {
    let board::Resources {
        pins,
        mut gpio2,
        gpt1,
        usb,
        ..
    } = board::t41(board::instances());
    let led = board::led(&mut gpio2, pins.p13);

    // defmt -> circular buffer -> USB CDC; polled by `usb_poll`, interrupts off.
    let poller = imxrt_log::defmt::usbd(usb, imxrt_log::Interrupts::Disabled)
        .ok()
        .expect("USB logger initialised once");

    {
        // SAFETY: single core; only the DWT cycle counter is touched.
        let mut cp = unsafe { cortex_m::Peripherals::steal() };
        cp.DCB.enable_trace();
        cp.DWT.enable_cycle_counter();
    }

    GptDriver::init(gpt1);

    defmt::info!(
        "OpenStageRF embassy_blink -- Teensy 4.1 / i.MX RT1062, ARM {=u32} Hz, embassy-time on GPT1 @ {=u64} Hz (PERCLK {=u32} Hz)",
        board::ARM_FREQUENCY,
        embassy_time_driver::TICK_HZ,
        board::PERCLK_FREQUENCY
    );

    spawner.spawn(usb_poll(poller).unwrap());
    spawner.spawn(blink(led).unwrap());
    spawner.spawn(accuracy().unwrap());
}
