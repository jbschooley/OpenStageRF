// SPDX-License-Identifier: AGPL-3.0-or-later
//! The codec's control bus (LPI2C5 on GPIO_LPSR_09 SCL / GPIO_LPSR_08 SDA, the VisionCB's
//! NAU88C22) made safe to use at boot: the controller's first bus-busy window waited out, a bus
//! recovery by hand only when the bus stays busy, and transactions whose every wait has a
//! deadline.  A port of the Teensy apps' `profiles/teensy41_audio_app/src/i2c_guard.rs`
//! (d49-offline 34d9d142) to the RT1176: the pads' GPIO is GPIO12 (ALT10) instead of GPIO1, the
//! clock is GPT1's 1 MHz count ([`crate::time`]) instead of embassy-time, and the boot does not
//! recover an idle bus (below).
//!
//! The rack on the headers (`profiles/rt1176_rack_app`, which includes this file) runs its
//! PCM1863's bus, LPI2C1 on GPIO_AD_32 SCL / GPIO_AD_33 SDA, through the same guard: those two
//! pads sit on different GPIO ports (GPIO9_IO31, GPIO10_IO00), so a [`Bus`] keeps each line's
//! port ([`Bus::on_ports`]); [`Bus::of`] is the LPSR pair on GPIO12.  Not yet run on the board
//! for LPI2C1.  Its other ADC's bus (ADC 1), LPI2C4 on GPIO_DISP_B2_12 SCL / GPIO_DISP_B2_13
//! SDA, recovers on GPIO5 (its recovery not run on the board).
//!
//! 2026-10-15 bench (this board, measured):
//!
//! * In one of seven boots of the first bring-up the NAU88C22's first transfer failed at once
//!   with `ControllerStatus(BUS_BUSY | TRANSMIT_DATA)` and the board ran without the codec: the
//!   error the Teensy pack's TLV320 met every boot.  The controller raises BUS_BUSY right after
//!   its enable from reset and drops it after its bus idle timeout (MCFGR2 BUSIDLE), and
//!   imxrt-hal's transaction refuses to start while the bus is busy; imxrt-hal's `without_pins`
//!   resets and enables the controller and the codec driver's first read followed at once.
//!   Here [`TimedLpi2c::wait_idle`] saw BUS_BUSY from 4 us to 16-20 us after it started (every
//!   boot), the bus idle by 52 us.
//! * The Teensy's order (a hand recovery before the controller starts, on every boot) made the
//!   codec NACK its address on the first transaction in 11 of 26 USB-update and watchdog boots
//!   (first read ~0.2 ms after MCLK started), 12 of 16 with the first read 2 ms after MCLK, and
//!   4 of 8 with the recovery done after imxrt-hal's reset with the controller off; the bus
//!   was idle and both lines read high each time, so the recovery sent no clocks, only its
//!   STOP.  Exactly one read was NACKed; the next, ~0.3 ms
//!   later, was answered.  With no recovery: 0 of 16 (first read at 0.1 ms or at 2 ms after
//!   MCLK started).  Why the codec misses that START is not established (a glitch as the pads
//!   change function is a guess, unverified).  So the boot recovers by hand only when
//!   [`TimedLpi2c::wait_idle`] still sees the bus busy after 1 ms (a line held low), and a
//!   transaction error that leaves the bus busy recovers it as on the Teensy.
//!
//! * [`recover_bus`]: the two pads as GPIO12 inputs, SCL clocked (up to 9 times, ~100 kHz)
//!   until SDA is released, then a STOP; the pads' multiplexing and pad control restored after.
//! * [`TimedLpi2c::wait_idle`]: the bus-busy flag waited out after the enable, with when it was
//!   seen busy (for the log).
//! * [`TimedLpi2c`]: imxrt-hal 0.6's controller command sequence (as its `transaction`), each
//!   wait bounded by [`TRANSACTION_US`] for the whole transaction; on an error a STOP if the
//!   controller still holds the bus, and the controller off, [`recover_bus`], on again if that
//!   did not free it.  [`FIRST_FAILURE`] keeps where the first failed transaction stopped.

use embedded_hal::i2c::{ErrorKind, Operation};

use crate::board::hal::lpi2c::{ControllerCommand, ControllerStatus, Lpi2c};
use crate::board::iomuxc::{gpio, Pad};
use crate::ral;
use crate::time;

/// Core cycles between two status polls of a wait: a loop in the core, no bus access.  Polling
/// the controller and the GPT back to back for a whole transaction (~90 us a byte at 100 kHz)
/// kept the peripheral bus busy enough, from the M4, that the eDMA's FlexIO2 reads missed the
/// I2S's 10.4 us word deadline ~10 times a second (2026-10-22, with GPT1's slow reads: the rack's
/// time.rs); 1000 cycles is 1.25 us on the M7 at 798 MHz, a few us on the M4, against 90 us a byte.
const POLL_PAUSE_CYCLES: u32 = 1000;

fn poll_pause() {
    cortex_m::asm::delay(POLL_PAUSE_CYCLES);
}

/// The GPIO port the LPSR pads are read and driven on here (GPIO12, as the LEDs).
const PORT: u8 = 12;

/// One bus's two pads: their IOMUXC mux and pad-control registers, GPIO ports, bits and ALT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bus {
    scl_mux: u32,
    scl_pad: u32,
    sda_mux: u32,
    sda_pad: u32,
    scl_port: u8,
    sda_port: u8,
    scl_bit: u32,
    sda_bit: u32,
    scl_alt: u32,
    sda_alt: u32,
}

impl Bus {
    /// The bus on these two pads (both must be GPIO12 pads: checked at compile time).
    pub fn of<const SM: u32, const SP: u32, const DM: u32, const DP: u32>(
        scl: &Pad<SM, SP>,
        sda: &Pad<DM, DP>,
    ) -> Self
    where
        Pad<SM, SP>: gpio::Pin<PORT>,
        Pad<DM, DP>: gpio::Pin<PORT>,
    {
        Self::on_ports::<PORT, PORT, SM, SP, DM, DP>(scl, sda)
    }

    /// The bus on these two pads, SCL's GPIO function on port `CP` and SDA's on `DP_` (checked
    /// at compile time; [`gpio_port`] must know both ports).
    pub fn on_ports<
        const CP: u8,
        const DP_: u8,
        const SM: u32,
        const SP: u32,
        const DM: u32,
        const DP: u32,
    >(
        _scl: &Pad<SM, SP>,
        _sda: &Pad<DM, DP>,
    ) -> Self
    where
        Pad<SM, SP>: gpio::Pin<CP>,
        Pad<DM, DP>: gpio::Pin<DP_>,
    {
        const { assert!(gpio_port_known(CP) && gpio_port_known(DP_)) };
        Self {
            scl_mux: SM,
            scl_pad: SP,
            sda_mux: DM,
            sda_pad: DP,
            scl_port: CP,
            sda_port: DP_,
            scl_bit: <Pad<SM, SP> as gpio::Pin<CP>>::OFFSET,
            sda_bit: <Pad<DM, DP> as gpio::Pin<DP_>>::OFFSET,
            scl_alt: <Pad<SM, SP> as gpio::Pin<CP>>::ALT,
            sda_alt: <Pad<DM, DP> as gpio::Pin<DP_>>::ALT,
        }
    }
}

/// The GPIO ports [`gpio_port`] knows.
const fn gpio_port_known(port: u8) -> bool {
    port == 5 || port == 9 || port == 10 || port == 12
}

/// GPIO port `port`'s registers (GPIO5: GPIO_DISP_B2 at ALT5; GPIO9: GPIO_AD_01..31; GPIO10:
/// GPIO_AD_32 up; GPIO12: the LPSR pads).
fn gpio_port(port: u8) -> &'static ral::gpio::RegisterBlock {
    let p = match port {
        5 => ral::gpio::GPIO5,
        9 => ral::gpio::GPIO9,
        10 => ral::gpio::GPIO10,
        _ => ral::gpio::GPIO12,
    };
    // SAFETY: a GPIO port's register block, at its fixed address for the life of the program
    unsafe { &*p }
}

/// One line's direction bit (output on = the line pulled low: its data bit is 0), changed with
/// interrupts masked: the rack's radio-off path writes GPIO9's direction register from an
/// interrupt (the watchdog's), and GDIR has no set/clear aliases.
fn drive_low(port: u8, bit: u32, on: bool) {
    let g = gpio_port(port);
    cortex_m::interrupt::free(|_| {
        let r = g.GDIR.read();
        g.GDIR
            .write(if on { r | (1 << bit) } else { r & !(1 << bit) });
    });
}

/// The pad control for the recovery (`board::pads::ctl`, the same bits in the GPIO_AD and
/// GPIO_LPSR banks): pull-up on, no open drain (a line is pulled low by turning its output on
/// with the data bit at 0).
const RECOVERY_PAD: u32 = {
    use crate::board::pads::ctl;
    ctl::PUE | ctl::PUS_UP | ctl::DSE_HIGH
};

/// Half an SCL period of the recovery: ~100 kHz (GPT1's `delay_us` waits at least this).
const HALF_US: u32 = 5;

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
/// byte and its ACK), then a STOP (SDA low to high while SCL is high).  The pads are GPIO
/// inputs with their pull-ups for the duration and get their multiplexing and pad control back
/// after (their LPI2C daisy selects are not touched), so this runs before the controller's
/// set-up or between transactions with the controller off.  ~0.2 ms; main thread only (the
/// ports' direction registers are shared: GPIO12's with the LEDs, GPIO9's with the rack's
/// radio lines; each change here is a masked read-modify-write, [`drive_low`]).
pub fn recover_bus(bus: Bus) -> Recovery {
    let (scl_bit, sda_bit) = (bus.scl_bit, bus.sda_bit);
    let (scl_port, sda_port) = (bus.scl_port, bus.sda_port);
    let reg = |addr: u32| addr as *mut u32;
    // SAFETY: the two I2C pads' mux and pad control (saved and restored) and their GPIO bits;
    // nothing else uses these pads, and the LPI2C controller is not running while this does
    unsafe {
        let mux = (
            reg(bus.scl_mux).read_volatile(),
            reg(bus.sda_mux).read_volatile(),
        );
        let pad = (
            reg(bus.scl_pad).read_volatile(),
            reg(bus.sda_pad).read_volatile(),
        );
        drive_low(scl_port, scl_bit, false);
        drive_low(sda_port, sda_bit, false);
        gpio_port(scl_port).DR_CLEAR.write(1 << scl_bit);
        gpio_port(sda_port).DR_CLEAR.write(1 << sda_bit);
        reg(bus.scl_pad).write_volatile(RECOVERY_PAD);
        reg(bus.sda_pad).write_volatile(RECOVERY_PAD);
        // the ALT field only (bits 3:0), SION and the rest as they were
        reg(bus.scl_mux).write_volatile((mux.0 & !0xF) | bus.scl_alt);
        reg(bus.sda_mux).write_volatile((mux.1 & !0xF) | bus.sda_alt);
        time::delay_us(4 * HALF_US);
        let high = |line: (u8, u32)| gpio_port(line.0).PSR.read() & (1 << line.1) != 0;
        let low = |line: (u8, u32), on: bool| drive_low(line.0, line.1, on);
        let (scl_bit, sda_bit) = ((scl_port, scl_bit), (sda_port, sda_bit));
        // SCL released and back high, a slave's clock stretching allowed up to 1 ms
        let release_scl = || {
            low(scl_bit, false);
            let mut n = 0;
            while !high(scl_bit) && n < 200 {
                time::delay_us(HALF_US);
                n += 1;
            }
        };
        let scl_low = !high(scl_bit);
        let sda_low = !high(sda_bit);
        let mut pulses = 0u8;
        if !scl_low {
            while !high(sda_bit) && pulses < 9 {
                low(scl_bit, true);
                time::delay_us(HALF_US);
                release_scl();
                time::delay_us(HALF_US);
                pulses += 1;
            }
            // STOP: SCL low, SDA low, SCL high, then SDA high
            low(scl_bit, true);
            time::delay_us(HALF_US);
            low(sda_bit, true);
            time::delay_us(HALF_US);
            release_scl();
            time::delay_us(HALF_US);
            low(sda_bit, false);
            time::delay_us(HALF_US);
        }
        let released = high(scl_bit) && high(sda_bit);
        reg(bus.scl_pad).write_volatile(pad.0);
        reg(bus.sda_pad).write_volatile(pad.1);
        reg(bus.scl_mux).write_volatile(mux.0);
        reg(bus.sda_mux).write_volatile(mux.1);
        Recovery {
            scl_low,
            sda_low,
            pulses,
            released,
        }
    }
}

/// Log what a recovery found.
pub fn log_recovery(what: &str, r: &Recovery) {
    if r.released {
        defmt::info!(
            "i2c bus recovery ({=str}): SCL {=str} SDA {=str} before, {=u8} clocks, then a STOP: released",
            what,
            if r.scl_low { "low" } else { "high" },
            if r.sda_low { "low" } else { "high" },
            r.pulses
        );
    } else {
        defmt::warn!(
            "i2c bus recovery ({=str}): SCL {=str} SDA {=str} before, {=u8} clocks, then a STOP: STILL HELD (a line shorted, or a slave stretching SCL)",
            what,
            if r.scl_low { "low" } else { "high" },
            if r.sda_low { "low" } else { "high" },
            r.pulses
        );
    }
}

/// The deadline of one transaction, all its waits together.  The NAU88C22 driver's longest is
/// a register read (address + 1 byte written, 2 read: ~0.5 ms at 100 kHz); 10 ms is >15x that.
pub const TRANSACTION_US: u32 = 10_000;

/// The error bits (as the hal's own: pin-low timeout, FIFO error, arbitration lost, NACK).
const ERRORS: ControllerStatus = ControllerStatus::PIN_LOW_TIMEOUT
    .union(ControllerStatus::FIFO_ERROR)
    .union(ControllerStatus::ARBITRATION_LOST)
    .union(ControllerStatus::NACK_DETECTED);

/// [`TimedLpi2c::wait_idle`]'s fixed wait: over twice the bus idle timeout at 100 kHz (~20 us).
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

/// What [`TimedLpi2c::wait_idle`] saw: microseconds from its start to the first and the last
/// status read with BUS_BUSY (`None` if none had it), and to the end of the wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleWait {
    pub busy_from_us: Option<u32>,
    pub busy_to_us: Option<u32>,
    pub idle_at_us: u32,
}

/// LPI2C with deadlines (see the module doc).  Wraps the hal's driver for its set-up (clock,
/// timings, FIFO watermarks) and its register helpers.
pub struct TimedLpi2c {
    i2c: Lpi2c,
    /// The pads, for [`recover_bus`] after an error.
    bus: Bus,
    /// Waits passed in the transaction running now (for [`Failure::step`]).
    step: u8,
}

/// The first transaction that failed since boot (the codec driver owns the bus, so it is kept
/// here for the log).
pub static FIRST_FAILURE: critical_section::Mutex<core::cell::Cell<Option<Failure>>> =
    critical_section::Mutex::new(core::cell::Cell::new(None));

/// [`FIRST_FAILURE`]'s value.
pub fn first_failure() -> Option<Failure> {
    critical_section::with(|cs| FIRST_FAILURE.borrow(cs).get())
}

/// Where the first failed transaction stopped: GPT1 time at its start, microseconds into it,
/// how many of its waits had passed (0: refused at the start, bus busy), and the error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failure {
    pub started_us: u32,
    pub after_us: u32,
    pub step: u8,
    pub error: Error,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    Tx,
    Rx,
}

impl TimedLpi2c {
    pub fn new(i2c: Lpi2c, bus: Bus) -> Self {
        Self { i2c, bus, step: 0 }
    }

    /// The controller off, [`recover_bus`], the FIFOs and flags cleared, the controller on.
    pub fn recover(&mut self) -> Recovery {
        self.i2c.set_controller_enable(false);
        let r = recover_bus(self.bus);
        self.i2c.clear_fifo();
        self.i2c.clear_controller_status(ControllerStatus::all());
        self.i2c.set_controller_enable(true);
        r
    }

    /// Right after the controller's set-up: [`IDLE_SETTLE_US`] of status reads (the flag rises
    /// ~0.5 us after the enable, so one read at once says idle), then reads until the bus is
    /// idle, to `limit_us` in all.  What it saw, or the status at the limit.
    pub fn wait_idle(&self, limit_us: u32) -> Result<IdleWait, ControllerStatus> {
        let start = time::now_us();
        let mut seen = IdleWait {
            busy_from_us: None,
            busy_to_us: None,
            idle_at_us: 0,
        };
        loop {
            poll_pause();
            let s = self.i2c.controller_status();
            let t = time::now_us().wrapping_sub(start);
            let busy = s.contains(ControllerStatus::BUS_BUSY);
            if busy {
                seen.busy_from_us.get_or_insert(t);
                seen.busy_to_us = Some(t);
            }
            if t >= IDLE_SETTLE_US && !busy {
                seen.idle_at_us = t;
                return Ok(seen);
            }
            if t >= limit_us {
                return Err(s);
            }
        }
    }

    fn wait<T>(
        &mut self,
        start: u32,
        what: impl Fn(&Lpi2c, ControllerStatus) -> Option<T>,
    ) -> Result<T, Error> {
        let mut first = true;
        loop {
            if !first {
                poll_pause();
            }
            first = false;
            let s = self.i2c.controller_status();
            if s.intersects(ERRORS) {
                return Err(Error::Status(s));
            }
            if let Some(v) = what(&self.i2c, s) {
                self.step = self.step.wrapping_add(1);
                return Ok(v);
            }
            if time::now_us().wrapping_sub(start) >= TRANSACTION_US {
                return Err(Error::Timeout(s));
            }
        }
    }

    fn tx_space(&mut self, start: u32) -> Result<(), Error> {
        self.wait(start, |_, s| {
            s.contains(ControllerStatus::TRANSMIT_DATA).then_some(())
        })
    }

    /// The hal's transaction (imxrt-hal 0.6 `lpi2c::transaction::Runner`), command for command,
    /// with the deadline on every wait.
    fn run(&mut self, address: u8, operations: &mut [Operation<'_>]) -> Result<(), Error> {
        let start = time::now_us();
        let s = self.i2c.controller_status();
        if s.contains(ControllerStatus::BUS_BUSY) && !s.contains(ControllerStatus::CONTROLLER_BUSY)
        {
            return Err(Error::Status(s));
        }
        self.i2c.clear_fifo();
        self.i2c.clear_controller_status(ControllerStatus::all());
        let mut dir: Option<Dir> = None;
        for op in operations.iter_mut() {
            match op {
                Operation::Write(bytes) => {
                    if dir != Some(Dir::Tx) {
                        self.tx_space(start)?;
                        self.i2c
                            .enqueue_controller_command(ControllerCommand::write(address));
                    }
                    for &byte in bytes.iter() {
                        self.tx_space(start)?;
                        self.i2c
                            .enqueue_controller_command(ControllerCommand::Transmit { byte });
                    }
                    dir = Some(Dir::Tx);
                }
                Operation::Read(buffer) => {
                    if dir != Some(Dir::Rx) {
                        self.tx_space(start)?;
                        self.i2c
                            .enqueue_controller_command(ControllerCommand::read(address));
                    }
                    if !buffer.is_empty() {
                        self.tx_space(start)?;
                        self.i2c
                            .enqueue_controller_command(ControllerCommand::Receive {
                                count: buffer.len() as u8,
                            });
                        for slot in buffer.iter_mut() {
                            *slot = self.wait(start, |i2c, _| i2c.read_data_register())?;
                        }
                    }
                    dir = Some(Dir::Rx);
                }
            }
        }
        self.tx_space(start)?;
        self.i2c.enqueue_controller_command(ControllerCommand::Stop);
        self.wait(start, |_, s| {
            s.contains(ControllerStatus::END_PACKET).then_some(())
        })?;
        self.wait(start, |_, s| {
            (!s.contains(ControllerStatus::CONTROLLER_BUSY)).then_some(())
        })?;
        Ok(())
    }

    /// After an error: the FIFOs and flags cleared, a STOP if the controller still holds the bus
    /// (1 ms for it), and if the bus is still busy, or the transaction ran out of time, the
    /// controller off, the bus recovered by hand, the controller on again.
    fn clean_up(&mut self, err: Error) {
        self.i2c.clear_fifo();
        self.i2c.clear_controller_status(ControllerStatus::all());
        if self
            .i2c
            .controller_status()
            .contains(ControllerStatus::CONTROLLER_BUSY)
        {
            self.i2c.enqueue_controller_command(ControllerCommand::Stop);
            let start = time::now_us();
            while self
                .i2c
                .controller_status()
                .contains(ControllerStatus::CONTROLLER_BUSY)
                && time::now_us().wrapping_sub(start) < 1_000
            {}
        }
        let s = self.i2c.controller_status();
        let stuck = s.intersects(ControllerStatus::BUS_BUSY | ControllerStatus::CONTROLLER_BUSY);
        if stuck || matches!(err, Error::Timeout(_)) {
            let r = self.recover();
            defmt::warn!(
                "i2c: {} left the bus busy (status now {}): recovering",
                defmt::Debug2Format(&err),
                defmt::Debug2Format(&s)
            );
            log_recovery("after an error", &r);
        }
    }
}

impl embedded_hal::i2c::ErrorType for TimedLpi2c {
    type Error = Error;
}

impl embedded_hal::i2c::I2c for TimedLpi2c {
    fn transaction(&mut self, address: u8, operations: &mut [Operation<'_>]) -> Result<(), Error> {
        let start = time::now_us();
        self.step = 0;
        let r = self.run(address, operations);
        if let Err(e) = r {
            let f = Failure {
                started_us: start,
                after_us: time::now_us().wrapping_sub(start),
                step: self.step,
                error: e,
            };
            critical_section::with(|cs| {
                let c = FIRST_FAILURE.borrow(cs);
                if c.get().is_none() {
                    c.set(Some(f));
                }
            });
            self.clean_up(e);
        }
        r
    }
}
