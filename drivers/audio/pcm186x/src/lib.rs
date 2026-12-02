// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]

//! PCM186x control (TI SLAS831D, the PCM1860..PCM1865 data sheet, rev. D, March 2018), for the
//! PCM1863 on HiFiBerry's ADC boards (the Studio ADC XLR among them).
//!
//! What the board gives us (Raspberry Pi kernel, `hifiberry-adc-overlay.dts`, "HiFiBerry ADC, no
//! onboard clocks", and `sound/soc/bcm/hifiberry_adc.c`): the PCM1863 on I2C at 0x4A, no crystal
//! and no MCLK on the header, the host the I2S clock master (`SND_SOC_DAIFMT_CBS_CFS`, I2S,
//! normal polarity).  The chip then runs as a slave on BCK alone: with its auto clock detector on
//! (`CLKDET_EN`, the reset default) and no SCK it enters "BCK PLL mode" and makes its own system
//! clock from BCK (SLAS831D 9.3.9.4.4 and table 15).  BCK must be 32, 48, 64 or 256 × fs for
//! that (table 11; 48 kHz × 64 = 3.072 MHz is in it, and 10.2.2.2 asks for 64 × fs "for automatic
//! PLL setting to function").
//!
//! Slave timing (SLAS831D 7.11): LRCK is sampled on BCK's rising edge (50 ns set-up, 10 ns hold)
//! and DOUT changes 10 ns before to 40 ns after BCK's falling edge -- standard I2S: the host must
//! sample DOUT on the rising edge and move LRCK on the falling one.
//!
//! Register access: 8-bit address, 8-bit data, one register per transaction (the data sheet's
//! I2C section, 9.5.1.4, describes no auto-increment; Linux's regmap reads one at a time too).
//! Pages are selected by writing the page number to register 0 on any page; writing 0xFE there
//! resets every register (13.1).
//!
//! Inputs on the Studio ADC (HiFiBerry's Studio ADC data sheet page): balanced is
//! `{VIN1P, VIN1M}[DIFF]` left and `{VIN2P, VIN2M}[DIFF]` right, unbalanced `VINL1[SE]` /
//! `VINR1[SE]` -- [`Input::Balanced`] and [`Input::Unbalanced1`].  VIN1P/VIN1M are the VINL1 and
//! VINL2 pins, VIN2P/VIN2M VINR1 and VINR2 (SLAS831D pin functions table).

use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::i2c::I2c;

/// 7-bit address with the AD pin low: 1001 01x (SLAS831D table 23; table 21 gives the 8-bit
/// 0x94).  HiFiBerry's overlay uses this one.
pub const I2C_ADDR: u8 = 0x4A;
/// 7-bit address with the AD pin high (8-bit 0x96).
pub const I2C_ADDR_AD_HIGH: u8 = 0x4B;

/// Page 0 registers (SLAS831D 13.3; names as Linux's `pcm186x.h`).
pub mod reg {
    /// Page select on every page; [`super::PAGE_RESET`] resets the registers.
    pub const PAGE: u8 = 0x00;
    pub const PGA_VAL_CH1_L: u8 = 0x01;
    pub const PGA_VAL_CH1_R: u8 = 0x02;
    pub const PGA_CTRL: u8 = 0x05;
    pub const ADC1_INPUT_SEL_L: u8 = 0x06;
    pub const ADC1_INPUT_SEL_R: u8 = 0x07;
    pub const PCM_CFG: u8 = 0x0B;
    pub const GPIO1_0_CTRL: u8 = 0x10;
    pub const GPIO3_2_CTRL: u8 = 0x11;
    pub const GPIO1_0_DIR_CTRL: u8 = 0x12;
    pub const GPIO3_2_DIR_CTRL: u8 = 0x13;
    pub const GPIO_IN_OUT: u8 = 0x14;
    pub const DPGA_MIC_CTRL: u8 = 0x1A;
    pub const CLK_CTRL: u8 = 0x20;
    pub const PLL_CTRL: u8 = 0x28;
    pub const POWER_CTRL: u8 = 0x70;
    /// DSP_CTRL in the data sheet: filter type, HPF, mutes.
    pub const FILTER_MUTE_CTRL: u8 = 0x71;
    pub const DEVICE_STATUS: u8 = 0x72;
    pub const FSAMPLE_STATUS: u8 = 0x73;
    pub const DIV_STATUS: u8 = 0x74;
    pub const CLK_STATUS: u8 = 0x75;
    pub const SUPPLY_STATUS: u8 = 0x78;
}

/// Written to [`reg::PAGE`]: reset every register to its default (SLAS831D 13.1).
pub const PAGE_RESET: u8 = 0xFE;

/// What feeds ADC1 (registers 0x06 / 0x07, SLAS831D tables 32 and 33).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Input {
    /// Differential: {VIN1P, VIN1M} left, {VIN2P, VIN2M} right.  The Studio ADC's balanced
    /// setting (its XLR / TRS combo jacks).
    Balanced,
    /// Single-ended VINL1 / VINR1: the Studio ADC's unbalanced setting.
    Unbalanced1,
    /// Single-ended VINL2 / VINR2.
    Unbalanced2,
}

impl Input {
    /// (ADC1_INPUT_SEL_L, ADC1_INPUT_SEL_R): bit 6 is reserved and "always write 1" (table 32),
    /// polarity normal.
    pub const fn sel(self) -> (u8, u8) {
        match self {
            Input::Balanced => (0x50, 0x50),
            Input::Unbalanced1 => (0x41, 0x41),
            Input::Unbalanced2 => (0x42, 0x42),
        }
    }
}

/// PGA gain in half decibels, −12 dB (−24) to +40 dB (80): PGA_VAL is two's complement in
/// 0.5 dB steps (SLAS831D table 27).  HiFiBerry quotes −12..+32 dB for the Studio ADC; their
/// mixer control (`hifiberry_adc_controls.h`) offers the chip's full −12..+40.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct Gain(i8);

impl Gain {
    pub const MIN_HALF_DB: i8 = -24;
    pub const MAX_HALF_DB: i8 = 80;
    pub const ZERO: Gain = Gain(0);
    /// Clamped to the chip's range.
    pub const fn from_half_db(h: i8) -> Gain {
        Gain(if h < Self::MIN_HALF_DB {
            Self::MIN_HALF_DB
        } else if h > Self::MAX_HALF_DB {
            Self::MAX_HALF_DB
        } else {
            h
        })
    }
    /// Whole decibels, clamped to the chip's range.
    pub const fn from_db(db: i32) -> Gain {
        let h = if db < -12 {
            -24
        } else if db > 40 {
            80
        } else {
            db * 2
        };
        Gain(h as i8)
    }
    pub const fn half_db(self) -> i8 {
        self.0
    }
    /// The PGA_VAL register value.
    pub const fn reg(self) -> u8 {
        self.0 as u8
    }
}

/// The I2S word the chip sends (PCM_CFG TX_WLEN, SLAS831D table 37).  In 64 × fs frames each
/// word sits MSB first in its 32-bit slot, the rest zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum WordLength {
    W32,
    W24,
    W20,
    W16,
}

impl WordLength {
    const fn bits(self) -> u8 {
        match self {
            WordLength::W32 => 0,
            WordLength::W24 => 1,
            WordLength::W20 => 2,
            WordLength::W16 => 3,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub input: Input,
    /// Both channels' PGA.
    pub gain: Gain,
    pub word_length: WordLength,
    /// The low-latency IIR decimation filter, 10 samples of group delay, instead of the classic
    /// FIR's 30 (SLAS831D 7.7; FLT in register 0x71).
    pub low_latency_filter: bool,
    /// The 1 Hz high-pass (DC removal) filter, on by default.
    pub high_pass: bool,
    /// The HiFiBerry boards' LED on GPIO2 (the overlay's `leds_off` clears it).
    pub led: bool,
}

impl Config {
    /// The HiFiBerry Studio ADC as the rack's input: balanced, 0 dB, 24-bit I2S, low-latency
    /// filter, LED on.
    pub const STUDIO_ADC: Config = Config {
        input: Input::Balanced,
        gain: Gain::ZERO,
        word_length: WordLength::W24,
        low_latency_filter: true,
        high_pass: true,
        led: true,
    };

    /// The register writes [`Pcm186x::init`] makes after the reset, in order, all on page 0.
    pub const fn writes(&self) -> [(u8, u8); 12] {
        let (sel_l, sel_r) = self.input.sel();
        [
            // slave, SCK/XTAL mux default, auto clock detection on: with no SCK it locks its PLL
            // to BCK (SLAS831D table 54, 9.3.9.4.4)
            (reg::CLK_CTRL, 0x01),
            // I2S, the same word length both ways (table 37; the RX half is unused on the ADC)
            (
                reg::PCM_CFG,
                (self.word_length.bits() << 6) | (self.word_length.bits() << 2),
            ),
            (reg::ADC1_INPUT_SEL_L, sel_l),
            (reg::ADC1_INPUT_SEL_R, sel_r),
            (reg::PGA_VAL_CH1_L, self.gain.reg()),
            (reg::PGA_VAL_CH1_R, self.gain.reg()),
            // the first filter pair processes the analog ADC, not a digital mic (table 52)
            (reg::DPGA_MIC_CTRL, 0x00),
            // 2CH = 0 (4-channel devices only), FLT, HPF_EN, all unmuted (table 104)
            (
                reg::FILTER_MUTE_CTRL,
                ((self.low_latency_filter as u8) << 5) | ((self.high_pass as u8) << 4),
            ),
            // the board's LED: GPIO2 a GPIO output, GPIO3 a GPIO input (hifiberry_adc.c)
            (reg::GPIO3_2_CTRL, 0x00),
            (reg::GPIO3_2_DIR_CTRL, 0x04),
            (reg::GPIO_IN_OUT, if self.led { LED_BIT } else { 0 }),
            // power up, no sleep, run; bits 7..3 "always write 0 1110b" (table 103)
            (reg::POWER_CTRL, 0x70),
        ]
    }
}

/// GPIO2_OUT in [`reg::GPIO_IN_OUT`]: the HiFiBerry boards' LED.
pub const LED_BIT: u8 = 0x40;

/// Page 0 status registers (SLAS831D 9.5.2 and 13.3.35, 13.3.79..83).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct Status {
    /// 0x72 STATE: 0x0 power down, 0x1 wait clock stable, 0x2 release reset, 0x3 standby,
    /// 0x4 fade in, 0x5 fade out, 0x9 sleep, 0xF run.
    pub state: u8,
    /// 0x73 INFO: 0 out of range low / LRCK halt, 1 8 kHz, 2 16 kHz, 3 32..48 kHz,
    /// 4 88.2..96 kHz, 5 176.4..192 kHz, 6 out of range high, 7 invalid.
    pub fs_info: u8,
    /// 0x74: BCK_RATIO in bits 6..4 (3 = 64), SCK_RATIO in 2..0 (0 = halt: the BCK PLL case).
    pub ratios: u8,
    /// 0x75 CLK_ERR_STAT: LRCKHLT 6, BCKHLT 5, SCKHLT 4, LRCKERR 2, BCKERR 1, SCKERR 0.
    pub clk_err: u8,
    /// 0x78: DVDD 2, AVDD 1, LDO 0 good.
    pub supply: u8,
    /// 0x28 PLL_CTRL; LOCK is bit 4.
    pub pll_ctrl: u8,
}

impl Status {
    pub const fn running(&self) -> bool {
        self.state & 0x0F == 0x0F
    }
    pub const fn pll_locked(&self) -> bool {
        self.pll_ctrl & 0x10 != 0
    }
    /// BCK per LRCK as the chip measures it, 0 if out of range or halted.
    pub const fn bck_ratio(&self) -> u16 {
        match (self.ratios >> 4) & 7 {
            1 => 32,
            2 => 48,
            3 => 64,
            4 => 256,
            _ => 0,
        }
    }
    /// The sample rate band the chip detected, as text.
    pub const fn fs_band(&self) -> &'static str {
        match self.fs_info & 7 {
            0 => "halt/low",
            1 => "8k",
            2 => "16k",
            3 => "32-48k",
            4 => "88.2-96k",
            5 => "176.4-192k",
            6 => "high",
            _ => "invalid",
        }
    }
    pub const fn state_name(&self) -> &'static str {
        match self.state & 0x0F {
            0x0 => "power down",
            0x1 => "wait clock",
            0x2 => "release reset",
            0x3 => "standby",
            0x4 => "fade in",
            0x5 => "fade out",
            0x9 => "sleep",
            0xF => "run",
            _ => "reserved",
        }
    }
    /// All three supply flags good.
    pub const fn supplies_good(&self) -> bool {
        self.supply & 0x07 == 0x07
    }
}

#[derive(Debug)]
pub enum Error<E> {
    I2c(E),
}

pub struct Pcm186x<I> {
    i2c: I,
    addr: u8,
}

impl<I: I2c> Pcm186x<I> {
    /// At [`I2C_ADDR`].
    pub fn new(i2c: I) -> Self {
        Self::new_at(i2c, I2C_ADDR)
    }
    pub fn new_at(i2c: I, addr: u8) -> Self {
        Pcm186x { i2c, addr }
    }
    pub fn address(&self) -> u8 {
        self.addr
    }
    pub fn release(self) -> I {
        self.i2c
    }
    /// The control bus, for recovery between failed initialisations.
    pub fn bus_mut(&mut self) -> &mut I {
        &mut self.i2c
    }

    pub async fn write(&mut self, reg: u8, value: u8) -> Result<(), Error<I::Error>> {
        self.i2c
            .write(self.addr, &[reg, value])
            .await
            .map_err(Error::I2c)
    }
    pub async fn read(&mut self, reg: u8) -> Result<u8, Error<I::Error>> {
        let mut d = [0u8; 1];
        self.i2c
            .write_read(self.addr, &[reg], &mut d)
            .await
            .map_err(Error::I2c)?;
        Ok(d[0])
    }
    async fn modify(&mut self, reg: u8, mask: u8, value: u8) -> Result<(), Error<I::Error>> {
        let v = self.read(reg).await?;
        self.write(reg, (v & !mask) | (value & mask)).await
    }

    /// Page 0, then the register reset, then `cfg` (the [`Config::writes`] table), leaving the
    /// chip running and waiting for clocks.  The first write doubles as the presence check: a
    /// missing chip NACKs it.  The data sheet gives no time after the reset write; 1 ms is
    /// allowed before the next access.
    pub async fn init(
        &mut self,
        cfg: &Config,
        delay: &mut impl DelayNs,
    ) -> Result<(), Error<I::Error>> {
        self.write(reg::PAGE, 0x00).await?;
        self.write(reg::PAGE, PAGE_RESET).await?;
        delay.delay_ms(1).await;
        self.write(reg::PAGE, 0x00).await?;
        for (r, v) in cfg.writes() {
            self.write(r, v).await?;
        }
        Ok(())
    }

    /// [`init`](Self::init), retried on an I2C error up to `tries` times with `pause_ms` between.
    pub async fn init_retry(
        &mut self,
        cfg: &Config,
        delay: &mut impl DelayNs,
        tries: u8,
        pause_ms: u32,
    ) -> Result<(), Error<I::Error>> {
        let mut attempt = 1;
        loop {
            match self.init(cfg, delay).await {
                Err(Error::I2c(_)) if attempt < tries => {
                    attempt += 1;
                    delay.delay_ms(pause_ms).await;
                }
                r => return r,
            }
        }
    }

    pub async fn set_input(&mut self, input: Input) -> Result<(), Error<I::Error>> {
        let (l, r) = input.sel();
        self.write(reg::ADC1_INPUT_SEL_L, l).await?;
        self.write(reg::ADC1_INPUT_SEL_R, r).await
    }

    /// Both channels' PGA (it ramps smoothly: PGA_CTRL SMOOTH is on by default).
    pub async fn set_gain(&mut self, gain: Gain) -> Result<(), Error<I::Error>> {
        self.write(reg::PGA_VAL_CH1_L, gain.reg()).await?;
        self.write(reg::PGA_VAL_CH1_R, gain.reg()).await
    }

    pub async fn set_led(&mut self, on: bool) -> Result<(), Error<I::Error>> {
        self.modify(reg::GPIO_IN_OUT, LED_BIT, if on { LED_BIT } else { 0 })
            .await
    }

    /// Both channels muted or not (MUTE_CH1_L / MUTE_CH1_R).
    pub async fn mute(&mut self, mute: bool) -> Result<(), Error<I::Error>> {
        self.modify(reg::FILTER_MUTE_CTRL, 0x03, if mute { 0x03 } else { 0 })
            .await
    }

    /// The status registers, one transaction each: six short reads.
    pub async fn status(&mut self) -> Result<Status, Error<I::Error>> {
        Ok(Status {
            state: self.read(reg::DEVICE_STATUS).await?,
            fs_info: self.read(reg::FSAMPLE_STATUS).await?,
            ratios: self.read(reg::DIV_STATUS).await?,
            clk_err: self.read(reg::CLK_STATUS).await?,
            supply: self.read(reg::SUPPLY_STATUS).await?,
            pll_ctrl: self.read(reg::PLL_CTRL).await?,
        })
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use embedded_hal_async::i2c::{ErrorKind, ErrorType, Operation};
    use std::vec::Vec;

    /// Records every transaction; a read returns the value set for its register (else 0), and an
    /// address other than `present` NACKs.
    struct Mock {
        present: u8,
        regs: [u8; 256],
        log: Vec<(u8, Vec<u8>)>,
    }
    impl Mock {
        fn new(present: u8) -> Self {
            Mock {
                present,
                regs: [0; 256],
                log: Vec::new(),
            }
        }
        fn writes(&self) -> Vec<(u8, u8)> {
            self.log
                .iter()
                .filter(|(_, b)| b.len() == 2)
                .map(|(_, b)| (b[0], b[1]))
                .collect()
        }
    }
    impl ErrorType for Mock {
        type Error = ErrorKind;
    }
    impl I2c for Mock {
        async fn transaction(
            &mut self,
            address: u8,
            ops: &mut [Operation<'_>],
        ) -> Result<(), ErrorKind> {
            if address != self.present {
                return Err(ErrorKind::NoAcknowledge(
                    embedded_hal_async::i2c::NoAcknowledgeSource::Address,
                ));
            }
            let mut at = 0usize;
            for op in ops {
                match op {
                    Operation::Write(b) => {
                        at = b[0] as usize;
                        self.log.push((address, b.to_vec()));
                    }
                    Operation::Read(d) => {
                        for x in d.iter_mut() {
                            *x = self.regs[at];
                        }
                    }
                }
            }
            Ok(())
        }
    }
    struct NoDelay(Vec<u32>);
    impl DelayNs for NoDelay {
        async fn delay_ns(&mut self, ns: u32) {
            self.0.push(ns);
        }
    }

    fn block_on<F: core::future::Future>(f: F) -> F::Output {
        let mut f = core::pin::pin!(f);
        let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
        loop {
            if let core::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }

    #[test]
    fn studio_adc_init_writes_exactly_this() {
        let mut dev = Pcm186x::new(Mock::new(0x4A));
        let mut d = NoDelay(Vec::new());
        block_on(dev.init(&Config::STUDIO_ADC, &mut d)).unwrap();
        assert_eq!(
            dev.bus_mut().writes(),
            [
                (0x00, 0x00), // page 0: the presence check
                (0x00, 0xFE), // register reset
                (0x00, 0x00), // page 0
                (0x20, 0x01), // slave, auto clock detect (BCK PLL with no SCK)
                (0x0B, 0x44), // I2S, 24-bit
                (0x06, 0x50), // {VIN1P, VIN1M} diff, reserved bit 6 set
                (0x07, 0x50), // {VIN2P, VIN2M} diff
                (0x01, 0x00), // 0 dB
                (0x02, 0x00),
                (0x1A, 0x00), // no digital mic
                (0x71, 0x30), // low-latency IIR, HPF on, unmuted
                (0x11, 0x00), // GPIO2/3 as GPIO
                (0x13, 0x04), // GPIO2 out, GPIO3 in
                (0x14, 0x40), // LED on
                (0x70, 0x70), // power up, run
            ]
        );
        assert!(dev.bus_mut().log.iter().all(|(a, _)| *a == 0x4A));
        // 1 ms after the reset
        assert_eq!(d.0, [1_000_000]);
    }

    #[test]
    fn variants_change_only_their_registers() {
        let w = |cfg: Config| {
            let mut dev = Pcm186x::new(Mock::new(0x4A));
            block_on(dev.init(&cfg, &mut NoDelay(Vec::new()))).unwrap();
            dev.release().writes()
        };
        let base = w(Config::STUDIO_ADC);
        let diff = |other: Vec<(u8, u8)>| -> Vec<(u8, u8)> {
            base.iter()
                .zip(other.iter())
                .filter(|(a, b)| a != b)
                .map(|(_, b)| *b)
                .collect()
        };
        assert_eq!(
            diff(w(Config {
                input: Input::Unbalanced1,
                ..Config::STUDIO_ADC
            })),
            [(0x06, 0x41), (0x07, 0x41)]
        );
        assert_eq!(
            diff(w(Config {
                input: Input::Unbalanced2,
                ..Config::STUDIO_ADC
            })),
            [(0x06, 0x42), (0x07, 0x42)]
        );
        assert_eq!(
            diff(w(Config {
                gain: Gain::from_db(32),
                ..Config::STUDIO_ADC
            })),
            [(0x01, 0x40), (0x02, 0x40)]
        );
        assert_eq!(
            diff(w(Config {
                gain: Gain::from_db(-12),
                ..Config::STUDIO_ADC
            })),
            [(0x01, 0xE8), (0x02, 0xE8)]
        );
        assert_eq!(
            diff(w(Config {
                led: false,
                ..Config::STUDIO_ADC
            })),
            [(0x14, 0x00)]
        );
        assert_eq!(
            diff(w(Config {
                low_latency_filter: false,
                ..Config::STUDIO_ADC
            })),
            [(0x71, 0x10)]
        );
        assert_eq!(
            diff(w(Config {
                word_length: WordLength::W32,
                ..Config::STUDIO_ADC
            })),
            [(0x0B, 0x00)]
        );
        assert_eq!(
            diff(w(Config {
                word_length: WordLength::W16,
                ..Config::STUDIO_ADC
            })),
            [(0x0B, 0xCC)]
        );
    }

    #[test]
    fn gain_matches_the_register_table() {
        // SLAS831D table 27: 0xE8 -12 dB, 0xFE -1 dB, 0x00 0 dB, 0x01 +0.5, 0x18 +12, 0x28 +20,
        // 0x40 +32, 0x50 +40 (max)
        assert_eq!(Gain::from_db(-12).reg(), 0xE8);
        assert_eq!(Gain::from_db(-1).reg(), 0xFE);
        assert_eq!(Gain::from_half_db(1).reg(), 0x01);
        assert_eq!(Gain::from_db(12).reg(), 0x18);
        assert_eq!(Gain::from_db(20).reg(), 0x28);
        assert_eq!(Gain::from_db(40).reg(), 0x50);
        // clamped
        assert_eq!(Gain::from_db(60).reg(), 0x50);
        assert_eq!(Gain::from_db(-30).reg(), 0xE8);
        assert_eq!(Gain::from_half_db(-100).half_db(), -24);
    }

    #[test]
    fn missing_chip_fails_on_the_first_write_and_retries() {
        let mut dev = Pcm186x::new(Mock::new(0x4B));
        let mut d = NoDelay(Vec::new());
        let r = block_on(dev.init_retry(&Config::STUDIO_ADC, &mut d, 3, 50));
        assert!(matches!(r, Err(Error::I2c(ErrorKind::NoAcknowledge(_)))));
        // two pauses between three attempts, no reset delay (the first write failed each time)
        assert_eq!(d.0, [50_000_000, 50_000_000]);
        // the second address works
        let mut dev = Pcm186x::new_at(Mock::new(0x4B), I2C_ADDR_AD_HIGH);
        block_on(dev.init(&Config::STUDIO_ADC, &mut NoDelay(Vec::new()))).unwrap();
    }

    #[test]
    fn status_reads_and_decodes() {
        let mut m = Mock::new(0x4A);
        m.regs[0x72] = 0x0F; // run
        m.regs[0x73] = 0x03; // 32-48 kHz
        m.regs[0x74] = 0x30; // BCK 64, SCK halt
        m.regs[0x75] = 0x10; // SCK halt (no MCLK: expected)
        m.regs[0x78] = 0x07;
        m.regs[0x28] = 0x11; // locked, enabled
        let mut dev = Pcm186x::new(m);
        let s = block_on(dev.status()).unwrap();
        assert!(s.running() && s.pll_locked() && s.supplies_good());
        assert_eq!(s.bck_ratio(), 64);
        assert_eq!(s.fs_band(), "32-48k");
        assert_eq!(s.state_name(), "run");
        // one write of the register address per read, nothing else
        let regs: Vec<u8> = dev.bus_mut().log.iter().map(|(_, b)| b[0]).collect();
        assert_eq!(regs, [0x72, 0x73, 0x74, 0x75, 0x78, 0x28]);
        assert!(dev.bus_mut().log.iter().all(|(_, b)| b.len() == 1));
        let s = Status::default();
        assert!(!s.running() && !s.pll_locked());
        assert_eq!(s.bck_ratio(), 0);
        assert_eq!(s.state_name(), "power down");
    }

    /// A bus that pends once at the start of every transaction (as the rack's yielding LPI2C
    /// does at each wait), counting the transactions it ran.
    struct YieldOnce {
        bus: Mock,
        armed: bool,
        transactions: usize,
    }
    impl ErrorType for YieldOnce {
        type Error = ErrorKind;
    }
    impl I2c for YieldOnce {
        async fn transaction(
            &mut self,
            address: u8,
            ops: &mut [Operation<'_>],
        ) -> Result<(), ErrorKind> {
            self.armed = true;
            core::future::poll_fn(|cx| {
                if self.armed {
                    self.armed = false;
                    cx.waker().wake_by_ref();
                    core::task::Poll::Pending
                } else {
                    core::task::Poll::Ready(())
                }
            })
            .await;
            self.transactions += 1;
            self.bus.transaction(address, ops).await
        }
    }

    /// Polls `f` to the end; the number of polls it took (each a point where an executor
    /// would run its other tasks).
    fn polls_to_finish<F: core::future::Future>(f: F) -> (F::Output, usize) {
        let mut f = core::pin::pin!(f);
        let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
        let mut polls = 0;
        loop {
            polls += 1;
            if let core::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return (v, polls);
            }
        }
    }

    #[test]
    fn init_and_status_hand_back_between_every_transaction() {
        // the rack configures a board found late while it streams on the same executor
        // (2026-10-18: through a blocking bus that was ~6.5 ms with the pump held); over a bus
        // that yields, no poll may run more than one transaction
        let mut dev = Pcm186x::new(YieldOnce {
            bus: Mock::new(0x4A),
            armed: false,
            transactions: 0,
        });
        let mut d = NoDelay(Vec::new());
        let (r, polls) = polls_to_finish(dev.init(&Config::STUDIO_ADC, &mut d));
        r.unwrap();
        let n = dev.bus_mut().transactions;
        assert_eq!(n, 15);
        assert_eq!(polls, n + 1);
        let (r, polls) = polls_to_finish(dev.status());
        r.unwrap();
        assert_eq!(dev.bus_mut().transactions - n, 6);
        assert_eq!(polls, 6 + 1);
    }

    #[test]
    fn led_and_mute_keep_the_other_bits() {
        let mut m = Mock::new(0x4A);
        m.regs[0x14] = 0x48; // LED on, GPIO3_IN set
        m.regs[0x71] = 0x30;
        let mut dev = Pcm186x::new(m);
        block_on(dev.set_led(false)).unwrap();
        block_on(dev.mute(true)).unwrap();
        assert_eq!(dev.bus_mut().writes(), [(0x14, 0x08), (0x71, 0x33)]);
    }
}
