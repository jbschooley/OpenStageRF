// SPDX-License-Identifier: AGPL-3.0-or-later
//! A codec / ADC control bus made safe to use from the boot and the executors: a bus recovery
//! before the controller starts, and transactions whose every wait has a deadline.  Any LPI2C
//! instance on two pads of GPIO1 ([`Bus`]): the rack's LPI2C1 on 19 SCL / 18 SDA ([`lpi2c1`]),
//! the breadboard pack's on the same pins, the protoboard pack's LPI2C3 on 16 SCL / 17 SDA
//! ([`timed`]).
//!
//! 2026-10-14 bench: after a watchdog reset the boot stopped in the studio ADC's bring-up, after
//! `studio adc: status read failed: I2c(ControllerStatus(BUS_BUSY | CONTROLLER_BUSY |
//! NACK_DETECTED))`, with USB dead (its poll is a task on the same executor).  imxrt-hal 0.6's
//! blocking LPI2C waits (`wait_for`, used by every transaction) loop until the wanted status bit
//! or an error bit (pin-low timeout, FIFO error, arbitration lost, NACK) appears; the pin-low
//! timeout is off unless configured (MCFGR3 PINLOW 0, not set anywhere here), so a controller
//! that never reaches its next state spins there forever.  Why this one did is not known
//! (unverified): a reset in the middle of a transfer can leave a slave holding SDA low until it
//! has clocked out the rest of its byte, which no START or STOP gets past.
//!
//! * [`recover_bus`]: the two pads as GPIO, SCL clocked (up to 9 times, 100 kHz) until SDA is
//!   released, then a STOP; the pads' multiplexing restored after.  Run before the controller
//!   is set up, and again after a transaction that failed and left the bus busy.
//! * [`TimedLpi2c`]: the hal's sequence of controller commands (as its `transaction`), each
//!   wait bounded by [`TRANSACTION_MS`] for the whole transaction; on any error a STOP if the
//!   controller still holds the bus, and the controller off, [`recover_bus`], on again if that
//!   did not free it.  An error is an error to the codec driver, which the boot already
//!   degrades on (retries, then streams without the ADC).
//! * [`TimedLpi2c::wait_idle`]: the controller's bus-busy flag waited out after the set-up.
//!   2026-10-15 bench (Teensy pack, LPI2C3 on 16/17, measured): the controller raises BUS_BUSY
//!   ~0.5 us after its first enable from reset and drops it ~19.8 us later, the bus idle
//!   timeout (MCFGR2 BUSIDLE 0x9a = 154 LPI2C clocks at 8 MHz = 19.25 us) with both lines
//!   high; a second disable / enable raises nothing.  A transaction started inside that window
//!   fails at once with `BUS_BUSY | TRANSMIT_DATA`, nothing put on the bus: the pack's codec
//!   init did, every boot, and waited 5 s for its retry.  The rack's first transaction meets
//!   the same window (its boot logs show the error and a recovery, then the ADC answers); the
//!   rack's studio ADC waits it out too since 2026-10-18 (`studio_adc`).
//! * [`YieldingLpi2c`]: the same transactions as an async bus that yields to the executor at
//!   every wait (and between the half clocks of a recovery), for a bus used while the rack
//!   streams on the same executor.  2026-10-18 overnight soak: the studio ADC found late by its
//!   retry was configured and its status read through the blocking bus, ~6.5 ms with the pump
//!   held (the rack's step max 6561 us, 208 port underruns, the pack lost 23 blocks and
//!   resynced).

use crate::{bsp, hal, ral};
use bsp::board;
use embassy_time::{Duration, Instant};
use embedded_hal::i2c::{ErrorKind, Operation};
use hal::iomuxc::{consts::Const, gpio, lpi2c as lpi2c_pin, Pad};
use hal::lpi2c::{ControllerCommand, ControllerStatus, Lpi2c};

/// The pads' GPIO function (ALT5).
const GPIO_ALT: u32 = 5;

/// One bus's two pads: their IOMUXC mux and pad-control registers and their GPIO1 bits.  The
/// rack's: SCL = GPIO_AD_B1_00 = GPIO1_IO16 (Teensy 19), SDA = GPIO_AD_B1_01 = GPIO1_IO17
/// (Teensy 18); the protoboard pack's: SCL = GPIO_AD_B1_07 = GPIO1_IO23 (Teensy 16), SDA =
/// GPIO_AD_B1_06 = GPIO1_IO22 (Teensy 17).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bus {
    scl_mux: u32,
    scl_pad: u32,
    sda_mux: u32,
    sda_pad: u32,
    scl_bit: u32,
    sda_bit: u32,
}

impl Bus {
    /// The bus on these two pads (both GPIO1 pads: every I2C pad pair the pin maps use is).
    pub fn of<const SM: u32, const SP: u32, const DM: u32, const DP: u32>(_scl: &Pad<SM, SP>, _sda: &Pad<DM, DP>) -> Self
    where
        Pad<SM, SP>: gpio::Pin<1>,
        Pad<DM, DP>: gpio::Pin<1>,
    {
        Self {
            scl_mux: SM,
            scl_pad: SP,
            sda_mux: DM,
            sda_pad: DP,
            scl_bit: <Pad<SM, SP> as gpio::Pin<1>>::OFFSET,
            sda_bit: <Pad<DM, DP> as gpio::Pin<1>>::OFFSET,
        }
    }
}

/// The pad control for the recovery: SRE 0, DSE 0b110, SPEED 0b10, ODE 0, PKE 1, PUE 1 (pull),
/// PUS 0b11 (22k up), HYS 1.
const RECOVERY_PAD: u32 = {
    use ral::iomuxc::SW_PAD_CTL_PAD_GPIO_AD_B1_00 as F;
    (0b110 << F::DSE::offset)
        | (0b10 << F::SPEED::offset)
        | (1 << F::PKE::offset)
        | (1 << F::PUE::offset)
        | (0b11 << F::PUS::offset)
        | (1 << F::HYS::offset)
};

/// What [`recover_bus`] found and did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recovery {
    /// SCL read low before anything was done (a slave stretching the clock, or no pull-up).
    pub scl_low: bool,
    /// SDA read low before anything was done (a slave in the middle of a byte).
    pub sda_low: bool,
    /// SCL pulses it took for SDA to come back (0..=9).
    pub pulses: u8,
    /// Both lines high after the STOP.
    pub released: bool,
}

/// Free the bus: SCL clocked by hand until a slave lets SDA go (at most 9 clocks: the rest of a
/// byte and its ACK), then a STOP (SDA low to high while SCL is high), at ~100 kHz.  The pads
/// are GPIO1 inputs with the i.MX's 22k pull-ups for the duration (a line is pulled low by
/// turning its output on with the data bit at 0: open drain by hand), and get their
/// multiplexing and pad settings back after, so this can run before the LPI2C set-up or between
/// its transactions (with the controller off).  Blocks for ~0.2 ms; no lock, thread mode.
pub fn recover_bus(bus: Bus) -> Recovery {
    block(recover_bus_paced(bus, &mut NoPause))
}

/// [`recover_bus`] with `pace` after every half clock: with [`Yield`] the executor runs other
/// tasks between the edges (I2C has no lowest clock rate, so a long pause only slows the
/// clocks down).
async fn recover_bus_paced<P: Pace>(bus: Bus, pace: &mut P) -> Recovery {
    use hal::ccm::clock_gate;
    const HALF: u32 = board::ARM_FREQUENCY / if cfg!(feature="adc-slow-control") {50_000} else {200_000};
    let (scl_bit, sda_bit) = (bus.scl_bit, bus.sda_bit);
    let reg = |addr: u32| addr as *mut u32;
    // SAFETY (every block below): the two I2C pads' mux and pad control (saved and restored),
    // their GPIO1 bits and the GPIO1/GPIO6 select for them; nothing else uses these pads, and
    // the LPI2C controller is not running while this does (before its set-up, or switched off
    // by the caller)
    let gpio1 = unsafe { ral::gpio::GPIO1::instance() };
    let high = |bit: u32| ral::read_reg!(ral::gpio, gpio1, PSR) & (1 << bit) != 0;
    let low = |bit: u32, on: bool| {
        if on {
            ral::modify_reg!(ral::gpio, gpio1, GDIR, |r| r | (1 << bit));
        } else {
            ral::modify_reg!(ral::gpio, gpio1, GDIR, |r| r & !(1 << bit));
        }
    };
    let (mux, pad) = unsafe {
        let mut ccm = ral::ccm::CCM::instance();
        if clock_gate::gpio::<1>().get(&ccm) == clock_gate::OFF {
            clock_gate::gpio::<1>().set(&mut ccm, clock_gate::ON);
        }
        let gpr = ral::iomuxc_gpr::IOMUXC_GPR::instance();
        let mux = (reg(bus.scl_mux).read_volatile(), reg(bus.sda_mux).read_volatile());
        let pad = (reg(bus.scl_pad).read_volatile(), reg(bus.sda_pad).read_volatile());
        let both = (1 << scl_bit) | (1 << sda_bit);
        // GPIO1 drives these pads, not GPIO6 (GPR26, one bit per pad; it resets to 0)
        ral::modify_reg!(ral::iomuxc_gpr, gpr, GPR26, |r| r & !both);
        ral::modify_reg!(ral::gpio, gpio1, GDIR, |r| r & !both);
        ral::write_reg!(ral::gpio, gpio1, DR_CLEAR, both);
        reg(bus.scl_pad).write_volatile(RECOVERY_PAD);
        reg(bus.sda_pad).write_volatile(RECOVERY_PAD);
        reg(bus.scl_mux).write_volatile(GPIO_ALT);
        reg(bus.sda_mux).write_volatile(GPIO_ALT);
        (mux, pad)
    };
    cortex_m::asm::delay(4 * HALF);
    pace.pause().await;
    let scl_low = !high(scl_bit);
    let sda_low = !high(sda_bit);
    let mut pulses = 0u8;
    if !scl_low {
        while !high(sda_bit) && pulses < 9 {
            low(scl_bit, true);
            cortex_m::asm::delay(HALF);
            pace.pause().await;
            release_scl(&high, &low, scl_bit, HALF);
            cortex_m::asm::delay(HALF);
            pace.pause().await;
            pulses += 1;
        }
        // STOP: SCL low, SDA low, SCL high, then SDA high
        low(scl_bit, true);
        cortex_m::asm::delay(HALF);
        pace.pause().await;
        low(sda_bit, true);
        cortex_m::asm::delay(HALF);
        pace.pause().await;
        release_scl(&high, &low, scl_bit, HALF);
        cortex_m::asm::delay(HALF);
        low(sda_bit, false);
        cortex_m::asm::delay(HALF);
    }
    let released = high(scl_bit) && high(sda_bit);
    unsafe {
        reg(bus.scl_pad).write_volatile(pad.0);
        reg(bus.sda_pad).write_volatile(pad.1);
        reg(bus.scl_mux).write_volatile(mux.0);
        reg(bus.sda_mux).write_volatile(mux.1);
    }
    Recovery { scl_low, sda_low, pulses, released }
}

/// SCL released and back high, a slave's clock stretching allowed up to 1 ms.
fn release_scl(high: &impl Fn(u32) -> bool, low: &impl Fn(u32, bool), scl_bit: u32, half: u32) {
    low(scl_bit, false);
    let mut n = 0;
    while !high(scl_bit) && n < 200 {
        cortex_m::asm::delay(half);
        n += 1;
    }
}

/// What the bus does at each wait of a transaction or a recovery.
trait Pace {
    async fn pause(&mut self);
}

/// Nothing: the wait spins (the blocking [`TimedLpi2c`]).
struct NoPause;
impl Pace for NoPause {
    async fn pause(&mut self) {}
}

/// A yield to the executor, and the longest time between two (how long the bus held the
/// executor at once).
#[cfg_attr(not(osrf_input_pcm1863), allow(dead_code))]
struct Yield {
    resumed: Instant,
    longest: Duration,
}
impl Pace for Yield {
    async fn pause(&mut self) {
        self.longest = self.longest.max(self.resumed.elapsed());
        embassy_futures::yield_now().await;
        self.resumed = Instant::now();
    }
}

/// A future whose waits never pend ([`NoPause`]) run to the end in one poll.
fn block<F: core::future::Future>(f: F) -> F::Output {
    let mut f = core::pin::pin!(f);
    let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
    loop {
        if let core::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

/// Log what a recovery found.
pub fn log_recovery(what: &str, r: &Recovery) {
    if r.released {
        defmt::info!(
            "i2c bus recovery ({}): SCL {} SDA {} before, {} clocks, then a STOP: released",
            what,
            if r.scl_low { "low" } else { "high" },
            if r.sda_low { "low" } else { "high" },
            r.pulses
        );
    } else {
        defmt::warn!(
            "i2c bus recovery ({}): SCL {} SDA {} before, {} clocks, then a STOP: STILL HELD (a line shorted, or a slave stretching SCL)",
            what,
            if r.scl_low { "low" } else { "high" },
            if r.sda_low { "low" } else { "high" },
            r.pulses
        );
    }
}

/// The deadline of one transaction, all its waits together.  The longest the codec drivers
/// make (the SGTL5000's 16-bit register writes and reads, the PCM1863's byte registers) is
/// ~6 bytes on the bus, ~0.6 ms at 100 kHz; 10 ms is >15x that.
pub const TRANSACTION_MS: u64 = 10;

/// The error bits (as the hal's own: pin-low timeout, FIFO error, arbitration lost, NACK).
const ERRORS: ControllerStatus = ControllerStatus::PIN_LOW_TIMEOUT
    .union(ControllerStatus::FIFO_ERROR)
    .union(ControllerStatus::ARBITRATION_LOST)
    .union(ControllerStatus::NACK_DETECTED);

/// [`TimedLpi2c::wait_idle`]'s fixed wait: over twice the bus idle timeout at 100 kHz (19.25 us).
pub const IDLE_SETTLE_US: u32 = 50;

/// A [`TimedLpi2c`] error: the controller's status at the error, or at the deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// An error bit, or the bus busy with another master (or a slave holding it) at the start.
    Status(ControllerStatus),
    /// The transaction's deadline passed with the controller still waiting.
    Timeout(ControllerStatus),
}

impl embedded_hal::i2c::Error for Error {
    fn kind(&self) -> ErrorKind {
        match self {
            Error::Status(s) => embedded_hal::i2c::Error::kind(s),
            Error::Timeout(_) => ErrorKind::Other,
        }
    }
}

/// LPI2C with deadlines (see the module doc).  Wraps the hal's driver for its set-up (clock,
/// timings, FIFO watermarks) and its register helpers.
pub struct TimedLpi2c {
    i2c: Lpi2c,
    /// The pads, for [`recover_bus`] after an error.
    bus: Bus,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    Tx,
    Rx,
}

impl TimedLpi2c {
    pub fn new(i2c: Lpi2c, bus: Bus) -> Self {
        Self { i2c, bus }
    }

    /// Short-wire panel experiment without external resistors. Not a production bus setting.
    #[cfg(any(feature = "panel-bench", feature = "pico-panel", feature = "panel-update", feature="adc-slow-control"))]
    pub fn panel_internal_pullups_25khz(&mut self) {
        use hal::lpi2c::{ClockConfiguration, Prescaler, Timing};
        use ral::iomuxc::SW_PAD_CTL_PAD_GPIO_AD_B1_00 as F;
        // 8 MHz / 4 / (26 + 52 + 2) = nominal 25 kHz before line-rise latency.
        const _: () = assert!(board::LPI2C_FREQUENCY == 8_000_000);
        let timing = Timing::new(ClockConfiguration {
            clkhi: 26, clklo: 52, sethold: 26, datavd: 13,
            filtsda: 0, filtscl: 0,
        }, Prescaler::Prescaler4);
        self.i2c.disabled(|i2c| i2c.set_timings(&timing));
        for address in [self.bus.scl_pad, self.bus.sda_pad] {
            // SAFETY: this TimedLpi2c exclusively owns these pads, consumed by board::lpi2c.
            // Preserve the HAL's open-drain, drive and hysteresis settings; change pulls only.
            unsafe {
                let pad = address as *mut u32;
                let value = pad.read_volatile();
                pad.write_volatile((value & !(0b11 << F::PUS::offset))
                    | (0b11 << F::PUS::offset) | (1 << F::PKE::offset) | (1 << F::PUE::offset));
            }
        }
    }

    /// After the set-up: [`IDLE_SETTLE_US`] for the bus-busy flag to rise and the bus idle
    /// timeout to run (see the module doc: it rises ~0.5 us after the enable, so a flag read
    /// at once says idle), then a wait (to `limit` in all) for the controller to see the bus
    /// idle; how long it all took, or the status at the limit.
    #[cfg_attr(not(osrf_pack), allow(dead_code))]
    pub fn wait_idle(&self, limit: Duration) -> Result<Duration, ControllerStatus> {
        let start = Instant::now();
        // on the timer, not `asm::delay`: on the M7 that ran 50 us of cycles in ~25 us (bench)
        while Instant::now() - start < Duration::from_micros(IDLE_SETTLE_US as u64) {}
        loop {
            let s = self.i2c.controller_status();
            if !s.contains(ControllerStatus::BUS_BUSY) {
                return Ok(Instant::now() - start);
            }
            if Instant::now() - start >= limit {
                return Err(s);
            }
        }
    }

    /// The controller's status (as the hal's; the SGTL5000 rack's bring-up logs it).
    #[cfg_attr(osrf_input_pcm1863, allow(dead_code))]
    pub fn controller_status(&self) -> ControllerStatus {
        self.i2c.controller_status()
    }

    async fn wait<T, P: Pace>(&self, pace: &mut P, deadline: Instant, what: impl Fn(&Lpi2c, ControllerStatus) -> Option<T>) -> Result<T, Error> {
        loop {
            let s = self.i2c.controller_status();
            if s.intersects(ERRORS) {
                return Err(Error::Status(s));
            }
            if let Some(v) = what(&self.i2c, s) {
                return Ok(v);
            }
            if Instant::now() >= deadline {
                return Err(Error::Timeout(s));
            }
            pace.pause().await;
        }
    }

    async fn tx_space<P: Pace>(&self, pace: &mut P, deadline: Instant) -> Result<(), Error> {
        self.wait(pace, deadline, |_, s| s.contains(ControllerStatus::TRANSMIT_DATA).then_some(())).await
    }

    /// The hal's transaction (imxrt-hal 0.6 `lpi2c::transaction::Runner`), command for command,
    /// with the deadline (`deadline_ms` for all of it) on every wait and `pace` in each.
    async fn run<P: Pace>(&mut self, pace: &mut P, deadline_ms: u64, address: u8, operations: &mut [Operation<'_>]) -> Result<(), Error> {
        let deadline = Instant::now() + Duration::from_millis(deadline_ms);
        let s = self.i2c.controller_status();
        if s.contains(ControllerStatus::BUS_BUSY) && !s.contains(ControllerStatus::CONTROLLER_BUSY) {
            return Err(Error::Status(s));
        }
        self.i2c.clear_fifo();
        self.i2c.clear_controller_status(ControllerStatus::all());
        let mut dir: Option<Dir> = None;
        for op in operations.iter_mut() {
            match op {
                Operation::Write(bytes) => {
                    if dir != Some(Dir::Tx) {
                        self.tx_space(pace, deadline).await?;
                        self.i2c.enqueue_controller_command(ControllerCommand::write(address));
                    }
                    for &byte in bytes.iter() {
                        self.tx_space(pace, deadline).await?;
                        self.i2c.enqueue_controller_command(ControllerCommand::Transmit { byte });
                    }
                    dir = Some(Dir::Tx);
                }
                Operation::Read(buffer) => {
                    if dir != Some(Dir::Rx) {
                        self.tx_space(pace, deadline).await?;
                        self.i2c.enqueue_controller_command(ControllerCommand::read(address));
                    }
                    if !buffer.is_empty() {
                        self.tx_space(pace, deadline).await?;
                        self.i2c.enqueue_controller_command(ControllerCommand::Receive { count: buffer.len() as u8 });
                        for slot in buffer.iter_mut() {
                            *slot = self.wait(pace, deadline, |i2c, _| i2c.read_data_register()).await?;
                        }
                    }
                    dir = Some(Dir::Rx);
                }
            }
        }
        self.tx_space(pace, deadline).await?;
        self.i2c.enqueue_controller_command(ControllerCommand::Stop);
        self.wait(pace, deadline, |_, s| s.contains(ControllerStatus::END_PACKET).then_some(())).await?;
        self.wait(pace, deadline, |_, s| (!s.contains(ControllerStatus::CONTROLLER_BUSY)).then_some(())).await?;
        Ok(())
    }

    /// After an error: the FIFOs and flags cleared, a STOP if the controller still holds the bus
    /// (1 ms for it), and if the bus is still busy, or the transaction ran out of time, the
    /// controller off, the bus recovered by hand, the controller on again.
    async fn clean_up<P: Pace>(&mut self, pace: &mut P, err: Error) {
        self.i2c.clear_fifo();
        self.i2c.clear_controller_status(ControllerStatus::all());
        if self.i2c.controller_status().contains(ControllerStatus::CONTROLLER_BUSY) {
            self.i2c.enqueue_controller_command(ControllerCommand::Stop);
            let deadline = Instant::now() + Duration::from_millis(1);
            while self.i2c.controller_status().contains(ControllerStatus::CONTROLLER_BUSY) && Instant::now() < deadline {
                pace.pause().await;
            }
        }
        let s = self.i2c.controller_status();
        let stuck = s.intersects(ControllerStatus::BUS_BUSY | ControllerStatus::CONTROLLER_BUSY);
        if stuck || matches!(err, Error::Timeout(_)) {
            self.i2c.set_controller_enable(false);
            let r = recover_bus_paced(self.bus, pace).await;
            self.i2c.clear_fifo();
            self.i2c.clear_controller_status(ControllerStatus::all());
            self.i2c.set_controller_enable(true);
            defmt::warn!("i2c: {} left the bus busy (status now {}): recovering", defmt::Debug2Format(&err), defmt::Debug2Format(&s));
            log_recovery("after an error", &r);
        }
    }
}

impl embedded_hal::i2c::ErrorType for TimedLpi2c {
    type Error = Error;
}

impl embedded_hal::i2c::I2c for TimedLpi2c {
    fn transaction(&mut self, address: u8, operations: &mut [Operation<'_>]) -> Result<(), Error> {
        block(self.paced(&mut NoPause, TRANSACTION_MS, address, operations))
    }
}

impl TimedLpi2c {
    async fn paced<P: Pace>(&mut self, pace: &mut P, deadline_ms: u64, address: u8, operations: &mut [Operation<'_>]) -> Result<(), Error> {
        let r = self.run(pace, deadline_ms, address, operations).await;
        if let Err(e) = r {
            self.clean_up(pace, e).await;
        }
        r
    }
}

/// [`YieldingLpi2c`]'s deadline for a whole transaction: [`TRANSACTION_MS`] is ~15x the bus
/// time, but here each wait can also sit behind a step of the rack's pump (up to ~0.5 ms) per
/// yield, so 5x that.
#[cfg_attr(not(osrf_input_pcm1863), allow(dead_code))]
pub const YIELDING_TRANSACTION_MS: u64 = 50;

/// A [`TimedLpi2c`] as an async bus that yields to the executor at every wait of a
/// transaction, at each half clock of a recovery and while a clean-up waits for its STOP: the
/// executor's other tasks (the rack's pump) run while the bus moves its bytes.  What is left
/// between two yields is register work: a few us (the longest is logged, [`Self::take_longest`]).
#[cfg_attr(not(osrf_input_pcm1863), allow(dead_code))]
pub struct YieldingLpi2c {
    i2c: TimedLpi2c,
    pace: Yield,
}

#[cfg_attr(not(osrf_input_pcm1863), allow(dead_code))]
impl YieldingLpi2c {
    pub fn new(i2c: TimedLpi2c) -> Self {
        Self { i2c, pace: Yield { resumed: Instant::now(), longest: Duration::from_ticks(0) } }
    }

    /// The longest the bus held the executor at once since the last call (from the start of
    /// a transaction or a yield to the next yield or the end), and back to 0.
    pub fn take_longest(&mut self) -> Duration {
        core::mem::replace(&mut self.pace.longest, Duration::from_ticks(0))
    }

    /// The controller off, the bus freed by hand ([`recover_bus`], yielding), the controller on:
    /// a STOP for a slave whose state machine is out of step, before a retry.
    pub async fn recover(&mut self) -> Recovery {
        self.pace.resumed = Instant::now();
        self.i2c.i2c.set_controller_enable(false);
        let r = recover_bus_paced(self.i2c.bus, &mut self.pace).await;
        self.i2c.i2c.clear_fifo();
        self.i2c.i2c.clear_controller_status(ControllerStatus::all());
        self.i2c.i2c.set_controller_enable(true);
        self.pace.longest = self.pace.longest.max(self.pace.resumed.elapsed());
        r
    }
}

impl embedded_hal_async::i2c::ErrorType for YieldingLpi2c {
    type Error = Error;
}

impl embedded_hal_async::i2c::I2c for YieldingLpi2c {
    async fn transaction(&mut self, address: u8, operations: &mut [Operation<'_>]) -> Result<(), Error> {
        self.pace.resumed = Instant::now();
        let r = self.i2c.paced(&mut self.pace, YIELDING_TRANSACTION_MS, address, operations).await;
        self.pace.longest = self.pace.longest.max(self.pace.resumed.elapsed());
        r
    }
}

/// The bus freed (and logged, needed or not: the bench sees it ran), then LPI2C1 on 19/18 at
/// `speed` with deadlines.
pub fn lpi2c1(
    lpi2c1: ral::lpi2c::LPI2C1,
    scl: bsp::pins::t41::P19,
    sda: bsp::pins::t41::P18,
    speed: board::Lpi2cClockSpeed,
) -> TimedLpi2c {
    timed(lpi2c1, scl, sda, speed)
}

/// [`lpi2c1`] for any LPI2C instance on two GPIO1 pads that carry its SCL and SDA: the bus
/// freed (and logged), then the controller at `speed` with deadlines.  No
/// [`TimedLpi2c::wait_idle`] here: the caller decides (the rack's bring-up runs as before).
pub fn timed<const N: u8, const SM: u32, const SP: u32, const DM: u32, const DP: u32>(
    instance: ral::lpi2c::Instance<N>,
    scl: Pad<SM, SP>,
    sda: Pad<DM, DP>,
    speed: board::Lpi2cClockSpeed,
) -> TimedLpi2c
where
    Pad<SM, SP>: lpi2c_pin::Pin<Signal = lpi2c_pin::Scl, Module = Const<N>> + gpio::Pin<1>,
    Pad<DM, DP>: lpi2c_pin::Pin<Signal = lpi2c_pin::Sda, Module = Const<N>> + gpio::Pin<1>,
{
    let bus = Bus::of(&scl, &sda);
    let r = recover_bus(bus);
    log_recovery("at boot", &r);
    TimedLpi2c::new(board::lpi2c(instance, scl, sda, speed), bus)
}
