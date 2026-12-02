// SPDX-License-Identifier: AGPL-3.0-or-later
//! A bit-banged open-drain I2C master on two GPIOs, for the codec.
//!
//! The RP2350's I2C block through embassy-rp hung on one bench board
//! (2026-09-14): the controller had aborted the transfer (a NACK from a
//! codec whose clock or power was marginal) and the future never woke,
//! while a bit-banged address scan on the same pins answered fine.  The
//! codec needs ~30 register writes at start and a 90-step volume ramp,
//! nothing that needs a hardware controller; this runs at up to ~100 kHz on
//! timer waits and can never wait on anything but a line level, which it
//! bounds (a stuck SCL is an error, not a hang).

use embassy_rp::gpio::{Flex, Pull};
use embedded_hal_async::i2c::{ErrorKind, ErrorType, I2c, NoAcknowledgeSource, Operation};

pub struct BitBangI2c {
    sda: Flex<'static>,
    scl: Flex<'static>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitBangError {
    /// The addressed device did not acknowledge.
    Nack(NoAcknowledgeSource),
    /// SCL stayed low (a device stretching forever, or the wire).
    SclStuck,
}

impl embedded_hal_async::i2c::Error for BitBangError {
    fn kind(&self) -> ErrorKind {
        match self {
            BitBangError::Nack(s) => ErrorKind::NoAcknowledge(*s),
            BitBangError::SclStuck => ErrorKind::Bus,
        }
    }
}

impl ErrorType for BitBangI2c {
    type Error = BitBangError;
}

fn dwt_cycles() -> u32 {
    // SAFETY: DWT_CYCCNT, a read-only counter
    unsafe { core::ptr::read_volatile(0xE000_1004 as *const u32) }
}

impl BitBangI2c {
    /// Both pins released (inputs with the pull-up on) to start.
    pub fn new(mut sda: Flex<'static>, mut scl: Flex<'static>) -> Self {
        for p in [&mut sda, &mut scl] {
            p.set_pull(Pull::Up);
            p.set_low();
            p.set_as_input();
        }
        // the bit timing runs on the cycle counter
        // SAFETY: DEMCR.TRCENA and DWT_CTRL.CYCCNTENA, set-only
        unsafe {
            let demcr = 0xE000_EDFC as *mut u32;
            core::ptr::write_volatile(demcr, core::ptr::read_volatile(demcr) | 1 << 24);
            let ctrl = 0xE000_1000 as *mut u32;
            core::ptr::write_volatile(ctrl, core::ptr::read_volatile(ctrl) | 1);
        }
        let mut bus = BitBangI2c { sda, scl };
        bus.recover();
        bus
    }

    /// Bus recovery: a reset in the middle of a transfer (the trim loop writes the PLL
    /// about once a second) can leave the codec driving SDA low, and every START after
    /// that is NACKed ("codec init failed: I2c(Nack(Address))", 2026-09-28).  Nine clock
    /// pulses with SDA released let it finish the byte it was in, then a STOP.
    /// Free a bus a device holds mid-transaction: up to nine clocks until SDA is
    /// released, then a STOP.
    pub fn recover(&mut self) {
        Self::release(&mut self.sda);
        for _ in 0..9 {
            if self.sda.is_high() {
                break;
            }
            Self::pull_low(&mut self.scl);
            Self::half_bit();
            Self::release(&mut self.scl);
            Self::half_bit();
        }
        // STOP: SDA low to high while SCL is high
        Self::pull_low(&mut self.sda);
        Self::half_bit();
        Self::release(&mut self.scl);
        Self::half_bit();
        Self::release(&mut self.sda);
        Self::half_bit();
    }

    /// Half a bit time by the cycle counter: 5 µs, a 100 kHz bus (the SGTL5000 takes 400).
    /// The old 600-iteration spin was ~9 µs at 200 MHz, a 55 kHz bus.
    #[inline(always)]
    fn half_bit() {
        const HALF_BIT_CYCLES: u32 = crate::SYS_HZ / 200_000;
        let c0 = dwt_cycles();
        while dwt_cycles().wrapping_sub(c0) < HALF_BIT_CYCLES {
            core::hint::spin_loop();
        }
    }
    /// Half a bit time as a timer wait: the task is polled again only when the next edge is
    /// due.  Spinning each half bit and yielding after every bit held the thread executor
    /// ~10-15 us a poll, once for every yield the audio task made, and a trim write put the
    /// streaming pack's audio task a block behind (whole-only bursts at each write,
    /// 2026-10-01).  I2C has no minimum clock rate, so a late wake only slows the bus.
    async fn half_bit_wait() {
        embassy_time::Timer::after_micros(5).await;
    }
    fn release(p: &mut Flex<'static>) {
        p.set_as_input();
    }
    fn pull_low(p: &mut Flex<'static>) {
        p.set_as_output();
    }
    /// Release SCL and wait for it to actually rise (clock stretching, or a slow rise on a
    /// long wire with only the pad's pull-up).  Waits on the timer between looks: the
    /// old 200 000-iteration spin held the thread executor ~1.4 ms per trim write on a
    /// breadboard pack, longer than the 0.67 ms playout lead, and every write was a pop
    /// (2026-09-30).  Gives up after ~2 ms of bus time.
    async fn scl_high(&mut self) -> Result<(), BitBangError> {
        Self::release(&mut self.scl);
        let c0 = dwt_cycles();
        loop {
            if self.scl.is_high() {
                return Ok(());
            }
            if dwt_cycles().wrapping_sub(c0) > crate::SYS_HZ / 500 {
                return Err(BitBangError::SclStuck);
            }
            embassy_time::Timer::after_micros(1).await;
        }
    }
    async fn start(&mut self) -> Result<(), BitBangError> {
        Self::release(&mut self.sda);
        self.scl_high().await?;
        Self::half_bit_wait().await;
        Self::pull_low(&mut self.sda);
        Self::half_bit_wait().await;
        Self::pull_low(&mut self.scl);
        Self::half_bit_wait().await;
        Ok(())
    }
    async fn stop(&mut self) -> Result<(), BitBangError> {
        Self::pull_low(&mut self.sda);
        Self::half_bit_wait().await;
        self.scl_high().await?;
        Self::half_bit_wait().await;
        Self::release(&mut self.sda);
        Self::half_bit_wait().await;
        Ok(())
    }
    /// Write a byte; `true` if acknowledged.  Every half bit is a timer wait (a whole byte
    /// of spin, ~160 us, held the audio task off the DAC at every PLL trim write,
    /// 2026-09-28; see `half_bit_wait`).
    async fn write_byte(&mut self, b: u8) -> Result<bool, BitBangError> {
        for bit in (0..8).rev() {
            if (b >> bit) & 1 == 1 {
                Self::release(&mut self.sda);
            } else {
                Self::pull_low(&mut self.sda);
            }
            Self::half_bit_wait().await;
            self.scl_high().await?;
            Self::half_bit_wait().await;
            Self::pull_low(&mut self.scl);
        }
        Self::release(&mut self.sda);
        Self::half_bit_wait().await;
        self.scl_high().await?;
        Self::half_bit_wait().await;
        let ack = self.sda.is_low();
        Self::pull_low(&mut self.scl);
        Self::half_bit_wait().await;
        Ok(ack)
    }
    async fn read_byte(&mut self, ack: bool) -> Result<u8, BitBangError> {
        Self::release(&mut self.sda);
        let mut b = 0u8;
        for _ in 0..8 {
            Self::half_bit_wait().await;
            self.scl_high().await?;
            Self::half_bit_wait().await;
            b = (b << 1) | self.sda.is_high() as u8;
            Self::pull_low(&mut self.scl);
        }
        if ack {
            Self::pull_low(&mut self.sda);
        } else {
            Self::release(&mut self.sda);
        }
        Self::half_bit_wait().await;
        self.scl_high().await?;
        Self::half_bit_wait().await;
        Self::pull_low(&mut self.scl);
        Self::release(&mut self.sda);
        Self::half_bit_wait().await;
        Ok(b)
    }
    /// One transaction, a timer wait every half bit (see `half_bit_wait`).
    /// I2C has no minimum clock rate, so the gaps cost nothing on the bus.
    async fn run(&mut self, address: u8, ops: &mut [Operation<'_>]) -> Result<(), BitBangError> {
        let n = ops.len();
        for (i, op) in ops.iter_mut().enumerate() {
            // a START before every operation (a repeated START between them)
            self.start().await?;
            match op {
                Operation::Write(bytes) => {
                    if !self.write_byte(address << 1).await? {
                        let _ = self.stop().await;
                        return Err(BitBangError::Nack(NoAcknowledgeSource::Address));
                    }
                    for b in bytes.iter() {
                        if !self.write_byte(*b).await? {
                            let _ = self.stop().await;
                            return Err(BitBangError::Nack(NoAcknowledgeSource::Data));
                        }
                    }
                }
                Operation::Read(buf) => {
                    if !self.write_byte((address << 1) | 1).await? {
                        let _ = self.stop().await;
                        return Err(BitBangError::Nack(NoAcknowledgeSource::Address));
                    }
                    let last = buf.len().saturating_sub(1);
                    for (k, b) in buf.iter_mut().enumerate() {
                        *b = self.read_byte(k != last).await?;
                    }
                }
            }
            if i + 1 == n {
                self.stop().await?;
            }
        }
        Ok(())
    }
}

impl I2c for BitBangI2c {
    async fn transaction(
        &mut self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), Self::Error> {
        self.run(address, operations).await
    }
}
