// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]

//! TLV320DAC3100 control (TI datasheet SLAS671C, Rev C, January 2017: register
//! tables 6-31..6-115, the clock-divider rules of section 6.3.11 and the setup
//! sequence of section 6.3.10.14/15).  The Adafruit board (#6309) puts the chip
//! on I2C at 7-bit address 0x18, powers AVDD/HPVDD from its own 3.3 V regulator
//! (VIN in), DVDD from a 1.8 V regulator, and only pulls RESET up (10 kΩ): the
//! host must give RESET a low pulse before use (datasheet 6.3.2: at least 10 ns
//! low with the supplies up; then 1 ms before the codec is touched, 6.3.3).
//!
//! Clocking, the part that matters for the pack: the Teensy's SAI1 is the I2S
//! master and drives MCLK = 256 × fs (`sai_out.rs`; the PLL4 rate trim moves it).
//! The codec runs straight from that MCLK -- CODEC_CLKIN = MCLK, no codec PLL --
//! so the trim carries through with no I2C traffic, and the codec is a BCLK/WCLK
//! slave.  The dividers satisfy CODEC_CLKIN = NDAC × MDAC × DOSR × fs,
//! MDAC × DOSR / 32 ≥ RC (8 for processing block PRB_P1, table 6-11),
//! DAC_MOD_CLK = CODEC_CLKIN / (NDAC × MDAC) ≤ 6.758 MHz and
//! DAC_CLK = CODEC_CLKIN / NDAC ≤ 49.152 MHz (table 6-27), with NDAC as large as
//! the RC condition allows (6.3.10.14) and DOSR a multiple of 8 (filter A,
//! table 6-44 note 1).
//!
//! Output path: DAC → output mixer → the analog volume (0 to −78 dB, table 6-24)
//! → the headphone driver PGA (0..9 dB) → HPL/HPR.  Routing through the analog
//! volume keeps the DAC near full scale with sensitive, low-impedance IEMs (the
//! hiss falls with the volume), as Adafruit's driver also does.  The output
//! common mode is the highest setting at or below AVDD / 2 (datasheet 6.3.10.11).
//! A volume pot ([`pot`]) drives the DAC's digital volume instead, soft-stepped by the chip,
//! with the analog volume left fixed: the analog volume's steps clicked.
//!
//! Register access: 8-bit register, 8-bit data, registers in pages selected by
//! writing the page number to register 0.

#[cfg(test)]
extern crate std;

use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::i2c::I2c;

pub const I2C_ADDR: u8 = 0x18;

/// Register numbers, by page (datasheet tables 6-31..6-115).
pub mod reg {
    pub const PAGE: u8 = 0x00;
    // page 0
    pub const SW_RESET: u8 = 0x01;
    pub const CLOCK_MUX: u8 = 0x04;
    pub const NDAC: u8 = 0x0B;
    pub const MDAC: u8 = 0x0C;
    pub const DOSR_MSB: u8 = 0x0D;
    pub const DOSR_LSB: u8 = 0x0E;
    pub const INTERFACE_1: u8 = 0x1B;
    pub const DAC_FLAGS: u8 = 0x25;
    pub const PROCESSING_BLOCK: u8 = 0x3C;
    pub const DAC_DATAPATH: u8 = 0x3F;
    pub const DAC_VOLUME_CTRL: u8 = 0x40;
    pub const DAC_LEFT_VOLUME: u8 = 0x41;
    pub const DAC_RIGHT_VOLUME: u8 = 0x42;
    pub const VOL_PIN: u8 = 0x74;
    // page 1
    pub const HP_DRIVERS: u8 = 0x1F;
    pub const HP_POP: u8 = 0x21;
    pub const DAC_ROUTING: u8 = 0x23;
    pub const HPL_ANALOG_VOLUME: u8 = 0x24;
    pub const HPR_ANALOG_VOLUME: u8 = 0x25;
    pub const HPL_DRIVER: u8 = 0x28;
    pub const HPR_DRIVER: u8 = 0x29;
    pub const HP_DRIVER_CTRL: u8 = 0x2C;
}

/// Processing block PRB_P1: stereo, filter A, 3 biquads, resource class 8 (table 6-11).
const PRB_P1: u8 = 0x01;
const PRB_P1_RC: u32 = 8;
/// Filter A interpolates by 8, so DOSR must be a multiple of 8 (table 6-44 note 1).
const FILTER_A_INTERPOLATION: u32 = 8;
const DAC_MOD_CLK_MAX: u32 = 6_758_000;
const DAC_CLK_MAX: u32 = 49_152_000;

/// I2S word length (page 0 / register 27, D5–D4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WordLength {
    Bits16,
    Bits20,
    Bits24,
    Bits32,
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Audio sample rate.
    pub fs_hz: u32,
    /// MCLK as a multiple of the sample rate (256 on the Teensy's SAI1).
    pub mclk_per_fs: u32,
    /// I2S word length on the wire (32: the Teensy sends two 32-bit words a frame).
    pub word_length: WordLength,
    /// AVDD/HPVDD in millivolts; sets the output common mode (≤ AVDD / 2).
    pub avdd_mv: u16,
    /// Headphone analog volume, register code 0..=117 (0 = 0 dB, 0.5 dB steps
    /// to code 35, then table 6-24's non-linear steps down to −78.3 dB).
    pub hp_analog_volume: u8,
    /// Headphone driver PGA gain in dB, 0..=9.
    pub hp_driver_gain_db: u8,
    /// DAC digital volume in 0.5 dB steps, −127 (−63.5 dB) ..= 48 (+24 dB).
    pub dac_volume_half_db: i8,
    /// Program HPL/HPR as line-out drivers instead of headphone drivers.
    pub line_out: bool,
    /// HP driver power-on (de-pop) time and ramp step, page 1 / register 33
    /// D6–D1 as written there (0x3E: 304 ms, 3.9 ms steps -- the reset value).
    pub hp_pop: u8,
    /// The DAC volume's soft-stepping (page 0 / register 63, D1–D0, table 6-75).
    pub soft_step: SoftStep,
}

/// DAC digital-volume soft-stepping (page 0 / register 63, D1–D0, table 6-75): the chip moves
/// the actual volume 0.125 dB a step toward the programmed one (datasheet 6.3.10.2), one step
/// per sample period or per two.  The same bits set the analog volumes' soft-stepping time
/// (6.3.10.11.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoftStep {
    /// 00: one step per sample period (the reset value; TI's example script).
    PerSample,
    /// 01: one step per two sample periods.
    PerTwoSamples,
    /// 10: soft-stepping disabled.
    Off,
}

impl SoftStep {
    pub const fn bits(self) -> u8 {
        match self {
            SoftStep::PerSample => 0b00,
            SoftStep::PerTwoSamples => 0b01,
            SoftStep::Off => 0b10,
        }
    }
}

impl Config {
    /// The pack on the Adafruit board: 48 kHz, MCLK 256 × fs from the Teensy,
    /// 32-bit I2S words, AVDD 3.3 V, the headphones at −20 dB analog, 0 dB driver
    /// gain, the DAC at 0 dB.
    pub const ADAFRUIT_PACK: Config = Config {
        fs_hz: 48_000,
        mclk_per_fs: 256,
        word_length: WordLength::Bits32,
        avdd_mv: 3300,
        hp_analog_volume: 40,
        hp_driver_gain_db: 0,
        dac_volume_half_db: 0,
        line_out: false,
        hp_pop: 0x3E,
        soft_step: SoftStep::PerSample,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error<E> {
    I2c(E),
    /// After the software reset, DOSR LSB (page 0 / register 14) did not read
    /// back its reset value 0x80: not a TLV320DAC3100, or not reset.
    NotFound(u8),
    /// No divider set meets the datasheet's limits for this MCLK and rate, or a
    /// value is out of range.
    Config,
}

/// The CODEC_CLKIN dividers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dividers {
    pub ndac: u32,
    pub mdac: u32,
    pub dosr: u32,
}

impl Dividers {
    /// Dividers for CODEC_CLKIN = MCLK = `mclk_per_fs` × `fs_hz`: NDAC × MDAC ×
    /// DOSR = `mclk_per_fs`, DOSR a multiple of 8 (largest first), and NDAC as
    /// large as the RC condition allows, within the clock limits.
    pub fn for_ratio(mclk_per_fs: u32, fs_hz: u32) -> Option<Dividers> {
        let clkin = mclk_per_fs.checked_mul(fs_hz)?;
        let mut dosr = (mclk_per_fs.min(1024) / FILTER_A_INTERPOLATION) * FILTER_A_INTERPOLATION;
        while dosr >= FILTER_A_INTERPOLATION {
            if mclk_per_fs.is_multiple_of(dosr) {
                let nm = mclk_per_fs / dosr;
                let mut ndac = nm.min(128);
                while ndac >= 1 {
                    if nm.is_multiple_of(ndac) {
                        let mdac = nm / ndac;
                        if mdac <= 128
                            && mdac * dosr / 32 >= PRB_P1_RC
                            && clkin / (ndac * mdac) <= DAC_MOD_CLK_MAX
                            && clkin / ndac <= DAC_CLK_MAX
                        {
                            return Some(Dividers { ndac, mdac, dosr });
                        }
                    }
                    ndac -= 1;
                }
            }
            dosr -= FILTER_A_INTERPOLATION;
        }
        None
    }
}

/// One register write: (page, register, value).
pub type Write = (u8, u8, u8);

/// The register values [`Tlv320dac3100::init`] writes, computed from a [`Config`]
/// so they can be checked on the host against the datasheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InitValues {
    pub dividers: Dividers,
    pub clock_mux: u8,
    pub ndac: u8,
    pub mdac: u8,
    pub dosr_msb: u8,
    pub dosr_lsb: u8,
    pub interface_1: u8,
    /// Page 1 / register 31 with the drivers still off, then on.
    pub hp_drivers_off: u8,
    pub hp_drivers_on: u8,
    pub dac_routing: u8,
    pub hp_analog_volume: u8,
    pub hp_driver: u8,
    pub hp_driver_ctrl: u8,
    pub dac_datapath: u8,
    pub dac_volume: u8,
}

impl InitValues {
    pub fn from(cfg: &Config) -> Result<InitValues, Error<()>> {
        let d = Dividers::for_ratio(cfg.mclk_per_fs, cfg.fs_hz).ok_or(Error::Config)?;
        if cfg.hp_driver_gain_db > 9 || cfg.hp_analog_volume > 117 || !(-127..=48).contains(&cfg.dac_volume_half_db) {
            return Err(Error::Config);
        }
        // the 7-bit divider fields: 128 is written as 0 (tables 6-41, 6-42); DOSR 1024 as 0
        let div7 = |v: u32| (v & 0x7F) as u8;
        let dosr10 = d.dosr & 0x3FF;
        // CM ≤ AVDD / 2: 1.35 / 1.5 / 1.65 / 1.8 V (page 1 / register 31, D4–D3)
        let cm = [1350u16, 1500, 1650, 1800].iter().rposition(|&mv| mv <= cfg.avdd_mv / 2).unwrap_or(0) as u8;
        // D2 is reserved, "write only 1" (table 6-99; TI's own example script writes 0xC2, Adafruit 0x04 | ...)
        let hp_drivers_off = 0x04 | (cm << 3);
        let wl = match cfg.word_length {
            WordLength::Bits16 => 0,
            WordLength::Bits20 => 1,
            WordLength::Bits24 => 2,
            WordLength::Bits32 => 3,
        };
        Ok(InitValues {
            dividers: d,
            clock_mux: 0x00,                           // CODEC_CLKIN = MCLK, PLL unused
            ndac: 0x80 | div7(d.ndac),                 // powered up
            mdac: 0x80 | div7(d.mdac),
            dosr_msb: (dosr10 >> 8) as u8,
            dosr_lsb: (dosr10 & 0xFF) as u8,
            interface_1: wl << 4,                      // I2S, BCLK and WCLK inputs
            hp_drivers_off,
            hp_drivers_on: hp_drivers_off | 0xC0,      // HPL and HPR powered up
            dac_routing: (0b01 << 6) | (0b01 << 2),    // DAC_L/R to the left/right mixer (→ analog volume)
            hp_analog_volume: 0x80 | cfg.hp_analog_volume, // routed to the driver
            hp_driver: (cfg.hp_driver_gain_db << 3) | 0x04 | 0x02, // gain, unmuted, reserved D1 = 1
            hp_driver_ctrl: if cfg.line_out { 0x06 } else { 0x00 },
            dac_datapath: 0xD4 | cfg.soft_step.bits(), // both DACs up, L = left, R = right, soft step
            dac_volume: cfg.dac_volume_half_db as u8,
        })
    }

    /// The writes [`Tlv320dac3100::init`] makes after the software reset, in
    /// order (datasheet 6.3.10.14 steps 2–5), with the DAC left muted.
    pub fn writes(&self, cfg: &Config) -> [Write; 21] {
        [
            (0, reg::CLOCK_MUX, self.clock_mux),
            (0, reg::NDAC, self.ndac),
            (0, reg::MDAC, self.mdac),
            (0, reg::DOSR_MSB, self.dosr_msb),
            (0, reg::DOSR_LSB, self.dosr_lsb), // straight after MSB (table 6-44 note 2)
            (0, reg::INTERFACE_1, self.interface_1),
            (0, reg::PROCESSING_BLOCK, PRB_P1),
            (0, reg::VOL_PIN, 0x00), // volume from the registers, not the VOL pin
            (1, reg::HP_DRIVERS, self.hp_drivers_off), // common mode first, drivers off
            (1, reg::HP_POP, cfg.hp_pop & 0x7E),
            (1, reg::DAC_ROUTING, self.dac_routing),
            (1, reg::HP_DRIVER_CTRL, self.hp_driver_ctrl),
            (1, reg::HPL_DRIVER, self.hp_driver),
            (1, reg::HPR_DRIVER, self.hp_driver),
            (1, reg::HPL_ANALOG_VOLUME, self.hp_analog_volume),
            (1, reg::HPR_ANALOG_VOLUME, self.hp_analog_volume),
            (1, reg::HP_DRIVERS, self.hp_drivers_on),
            (0, reg::DAC_DATAPATH, self.dac_datapath),
            (0, reg::DAC_LEFT_VOLUME, self.dac_volume),
            (0, reg::DAC_RIGHT_VOLUME, self.dac_volume),
            (0, reg::DAC_VOLUME_CTRL, 0x0C), // both DAC channels still muted
        ]
    }
}

pub struct Tlv320dac3100<I: I2c> {
    i2c: I,
    addr: u8,
    page: Option<u8>,
}

impl<I: I2c> Tlv320dac3100<I> {
    pub fn new(i2c: I) -> Self {
        Tlv320dac3100 { i2c, addr: I2C_ADDR, page: None }
    }
    pub fn release(self) -> I {
        self.i2c
    }
    /// The control bus, for recovery between failed initialisations.
    pub fn bus_mut(&mut self) -> &mut I {
        &mut self.i2c
    }

    async fn select(&mut self, page: u8) -> Result<(), Error<I::Error>> {
        if self.page != Some(page) {
            self.i2c.write(self.addr, &[reg::PAGE, page]).await.map_err(Error::I2c)?;
            self.page = Some(page);
        }
        Ok(())
    }
    pub async fn write(&mut self, page: u8, reg: u8, value: u8) -> Result<(), Error<I::Error>> {
        self.select(page).await?;
        self.i2c.write(self.addr, &[reg, value]).await.map_err(Error::I2c)
    }
    pub async fn read(&mut self, page: u8, reg: u8) -> Result<u8, Error<I::Error>> {
        self.select(page).await?;
        let mut d = [0u8; 1];
        self.i2c.write_read(self.addr, &[reg], &mut d).await.map_err(Error::I2c)?;
        Ok(d[0])
    }

    /// Software reset, then the datasheet's setup sequence for `cfg`, leaving the
    /// DAC muted; call [`Self::unmute`] once the I2S clocks are running.  The
    /// host gives RESET its low pulse first (the board only pulls it up).
    /// Waits 2 ms after the reset (lockout ≤ 1 ms, datasheet 6.3.3) and, after
    /// powering the headphone drivers, until their power-on (de-pop) time has
    /// passed or `hp_settle_ms` runs out.
    pub async fn init(
        &mut self,
        cfg: &Config,
        delay: &mut impl DelayNs,
        hp_settle_ms: u32,
    ) -> Result<InitValues, Error<I::Error>> {
        let v = InitValues::from(cfg).map_err(|_| Error::Config)?;
        self.page = None;
        self.write(0, reg::SW_RESET, 0x01).await?;
        self.page = None; // the reset returns the chip to page 0, but say nothing we did not read
        delay.delay_ms(2).await;
        let probe = self.read(0, reg::DOSR_LSB).await?;
        if probe != 0x80 {
            return Err(Error::NotFound(probe));
        }
        let writes = v.writes(cfg);
        // everything up to and including powering the HP drivers (index 16), then the de-pop wait
        for &(page, r, val) in &writes[..17] {
            self.write(page, r, val).await?;
        }
        let mut waited = 0;
        while waited < hp_settle_ms {
            // page 0 / register 37: D5 HPL driver powered up, D1 HPR driver powered up (table 6-57)
            let flags = self.read(0, reg::DAC_FLAGS).await?;
            if flags & 0x22 == 0x22 {
                break;
            }
            delay.delay_ms(10).await;
            waited += 10;
        }
        for &(page, r, val) in &writes[17..] {
            self.write(page, r, val).await?;
        }
        Ok(v)
    }

    /// Unmute both DAC channels (soft-stepped: page 0 / register 63 D1–D0 = 00).
    pub async fn unmute(&mut self) -> Result<(), Error<I::Error>> {
        self.write(0, reg::DAC_VOLUME_CTRL, 0x00).await
    }
    pub async fn mute(&mut self, mute: bool) -> Result<(), Error<I::Error>> {
        self.write(0, reg::DAC_VOLUME_CTRL, if mute { 0x0C } else { 0x00 }).await
    }

    /// Headphone analog volume, register code 0..=117 (table 6-24; 0 = 0 dB,
    /// 117 = −78.3 dB), both channels; soft-stepped by the chip.
    pub async fn set_headphone_volume(&mut self, code: u8) -> Result<(), Error<I::Error>> {
        let v = 0x80 | code.min(117);
        self.write(1, reg::HPL_ANALOG_VOLUME, v).await?;
        self.write(1, reg::HPR_ANALOG_VOLUME, v).await
    }

    /// Both headphone channels' analog volume (page 1 / registers 36 and 37), or their mute; see
    /// [`HpLevel`].  Two register writes (one page select more if page 0 was last).
    pub async fn set_headphone_level(&mut self, level: HpLevel) -> Result<(), Error<I::Error>> {
        let v = level.reg();
        self.write(1, reg::HPL_ANALOG_VOLUME, v).await?;
        self.write(1, reg::HPR_ANALOG_VOLUME, v).await
    }

    /// DAC digital volume in 0.5 dB steps (−127 = −63.5 dB ..= 48 = +24 dB), both channels.
    pub async fn set_dac_volume(&mut self, half_db: i8) -> Result<(), Error<I::Error>> {
        let v = half_db.clamp(-127, 48) as u8;
        self.write(0, reg::DAC_LEFT_VOLUME, v).await?;
        self.write(0, reg::DAC_RIGHT_VOLUME, v).await
    }

    /// Both DAC channels' digital volume (page 0 / registers 65 and 66) and mute (register 64);
    /// see [`DacLevel`].  Three page 0 register writes (one page select more if page 1 was
    /// last): the volumes, then the mute bits, so an unmute starts from the new volume.
    pub async fn set_dac_level(&mut self, level: DacLevel) -> Result<(), Error<I::Error>> {
        let v = level.volume_reg();
        self.write(0, reg::DAC_LEFT_VOLUME, v).await?;
        self.write(0, reg::DAC_RIGHT_VOLUME, v).await?;
        self.write(0, reg::DAC_VOLUME_CTRL, level.control_reg()).await
    }
}

/// A DAC digital volume as page 0 / registers 64 to 66 hold it (tables 6-76 and 6-77), at or
/// below 0 dB: soft-stepped by the chip 0.125 dB a sample (or two) at a time (6.3.10.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DacLevel {
    /// The volume in 0.5 dB steps, −127 (−63.5 dB) ..= 0 (0 dB), unmuted.
    HalfDb(i8),
    /// Both channels muted (register 64 D3, D2), the volume left at −63.5 dB.  Reached only
    /// from −63.5 dB by [`pot::PotVolume`].
    Mute,
}

impl DacLevel {
    /// Registers 65 and 66: the volume, two's complement in 0.5 dB steps, capped to
    /// −127..=0 (0x80, −128, is reserved; table 6-77); −63.5 dB (0x81) when muted.
    pub const fn volume_reg(self) -> u8 {
        match self {
            DacLevel::HalfDb(h) => (if h > 0 { 0 } else if h < -127 { -127 } else { h }) as u8,
            DacLevel::Mute => (-127i8) as u8,
        }
    }
    /// Register 64: both channels muted (0x0C) or not (0x00), independent volumes (table 6-76).
    pub const fn control_reg(self) -> u8 {
        match self {
            DacLevel::HalfDb(_) => 0x00,
            DacLevel::Mute => 0x0C,
        }
    }
}

/// A headphone level as page 1 / registers 36 and 37 hold it (tables 6-104 and 6-105).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HpLevel {
    /// Analog volume code 0..=117 (table 6-24), routed to the driver: D7 = 1, D6–D0 = the code.
    Code(u8),
    /// Muted: D7 = 0 (the analog volume not routed to the driver) and D6–D0 = 127, which table
    /// 6-24's note (1) gives as mute.  Reached only from the floor (code 117, −78.3 dB) by
    /// [`pot::PotVolume`], so the cut is from near silence.
    Mute,
}

impl HpLevel {
    /// The register value: `0x80 | code` (code capped at 117, the last row of table 6-24), or
    /// 0x7F for mute.
    pub const fn reg(self) -> u8 {
        match self {
            HpLevel::Code(c) => 0x80 | if c > 117 { 117 } else { c },
            HpLevel::Mute => 0x7F,
        }
    }
}

pub mod pot;

/// Table 6-24: the analog volume register code for an attenuation in tenths of
/// a dB (0 = 0 dB, 783 = −78.3 dB): the code whose gain is closest.
pub fn analog_volume_code(atten_tenths_db: u16) -> u8 {
    let mut best = (0u8, u16::MAX);
    for (code, &g) in ANALOG_VOLUME_TENTHS_DB.iter().enumerate() {
        let d = g.abs_diff(atten_tenths_db);
        if d < best.1 {
            best = (code as u8, d);
        }
    }
    best.0
}

/// Table 6-24, codes 0..=117, attenuation in tenths of a dB.
pub const ANALOG_VOLUME_TENTHS_DB: [u16; 118] = [
    0, 5, 10, 15, 20, 25, 30, 35, 40, 45, 50, 55, 60, 65, 70, 75, 80, 85, 90, 95, // 0..19
    100, 105, 110, 115, 120, 125, 130, 135, 140, 145, 150, 155, 160, 165, 170, 175, // 20..35
    181, 186, 191, 196, 201, 206, 211, 216, 221, 226, 231, 236, 241, 246, 251, 256, // 36..51
    261, 266, 271, 276, 281, 286, 291, 296, 301, 306, 311, 316, 321, 326, 331, 336, // 52..67
    341, 346, 352, 357, 362, 367, 372, 377, 382, 387, 392, 397, 402, 407, 412, 417, // 68..83
    421, 427, 432, 438, 443, 448, 452, 458, 462, 467, 474, 479, 482, 487, 493, 500, // 84..99
    503, 510, 514, 518, 522, 527, 537, 542, 553, 567, 583, 602, 627, 643, 662, 687, // 100..115
    722, 783, // 116, 117
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dividers_for_the_pack_clock_meet_the_datasheet_limits() {
        // 256 × 48 kHz = 12.288 MHz: NDAC 1, MDAC 2, DOSR 128 -- MDAC × DOSR / 32 = 8 = RC of PRB_P1,
        // DAC_MOD_CLK 6.144 MHz ≤ 6.758; NDAC 2 / MDAC 1 would give 4 < RC.
        assert_eq!(Dividers::for_ratio(256, 48_000), Some(Dividers { ndac: 1, mdac: 2, dosr: 128 }));
        // 512 × fs: NDAC 2, MDAC 2, DOSR 128 (NDAC as large as RC allows)
        assert_eq!(Dividers::for_ratio(512, 48_000), Some(Dividers { ndac: 2, mdac: 2, dosr: 128 }));
        // 384 × fs: NDAC 3 / MDAC 1 fails RC (4 < 8), so NDAC 1, MDAC 3, DOSR 128 (DAC_MOD_CLK 6.144 MHz)
        assert_eq!(Dividers::for_ratio(384, 48_000), Some(Dividers { ndac: 1, mdac: 3, dosr: 128 }));
        for (r, fs) in [(256, 48_000), (384, 48_000), (512, 48_000), (256, 44_100), (512, 96_000)] {
            let d = Dividers::for_ratio(r, fs).unwrap();
            let clkin = r * fs;
            assert_eq!(d.ndac * d.mdac * d.dosr, r);
            assert!(d.mdac * d.dosr / 32 >= 8);
            assert!(clkin / (d.ndac * d.mdac) <= 6_758_000, "{r} {fs}");
            assert!(clkin / d.ndac <= 49_152_000);
            assert_eq!(d.dosr % 8, 0);
        }
    }

    #[test]
    fn adafruit_pack_values_match_the_register_tables() {
        let v = InitValues::from(&Config::ADAFRUIT_PACK).unwrap();
        assert_eq!(v.clock_mux, 0x00); // CODEC_CLKIN = MCLK (table 6-35)
        assert_eq!(v.ndac, 0x81); // powered, 1 (table 6-41)
        assert_eq!(v.mdac, 0x82); // powered, 2 (table 6-42)
        assert_eq!((v.dosr_msb, v.dosr_lsb), (0x00, 0x80)); // 128 (tables 6-43/44)
        assert_eq!(v.interface_1, 0x30); // I2S, 32-bit, BCLK/WCLK in (table 6-48)
        // AVDD 3.3 V → CM 1.65 V (10), reserved D2 = 1 (table 6-99)
        assert_eq!(v.hp_drivers_off, 0x14);
        assert_eq!(v.hp_drivers_on, 0xD4);
        assert_eq!(v.dac_routing, 0x44); // as TI's example script (table 6-103)
        assert_eq!(v.hp_analog_volume, 0x80 | 40); // routed, −20.1 dB (table 6-24)
        assert_eq!(v.hp_driver, 0x06); // 0 dB, unmuted, D1 = 1 (tables 6-108/109; TI's 0x06)
        assert_eq!(v.dac_datapath, 0xD4); // as TI's example (table 6-75)
        let two = Config { soft_step: SoftStep::PerTwoSamples, ..Config::ADAFRUIT_PACK };
        assert_eq!(InitValues::from(&two).unwrap().dac_datapath, 0xD5); // one step per 2 samples
        assert_eq!(v.dac_volume, 0x00); // 0 dB (table 6-77)
        let w = v.writes(&Config::ADAFRUIT_PACK);
        // DOSR LSB straight after MSB; HP drivers on last on page 1; DAC muted at the end
        let i = w.iter().position(|x| x.1 == reg::DOSR_MSB && x.0 == 0).unwrap();
        assert_eq!(w[i + 1].1, reg::DOSR_LSB);
        assert_eq!(w[16], (1, reg::HP_DRIVERS, 0xD4));
        assert_eq!(*w.last().unwrap(), (0, reg::DAC_VOLUME_CTRL, 0x0C));
    }

    #[test]
    fn common_mode_follows_avdd() {
        let cm = |mv| InitValues::from(&Config { avdd_mv: mv, ..Config::ADAFRUIT_PACK }).unwrap().hp_drivers_off >> 3 & 3;
        assert_eq!(cm(2700), 0); // 1.35 V
        assert_eq!(cm(3000), 1); // 1.5 V
        assert_eq!(cm(3300), 2); // 1.65 V
        assert_eq!(cm(3600), 3); // 1.8 V
    }

    #[test]
    fn out_of_range_settings_are_refused() {
        assert!(InitValues::from(&Config { hp_driver_gain_db: 10, ..Config::ADAFRUIT_PACK }).is_err());
        assert!(InitValues::from(&Config { hp_analog_volume: 118, ..Config::ADAFRUIT_PACK }).is_err());
        assert!(InitValues::from(&Config { mclk_per_fs: 100, ..Config::ADAFRUIT_PACK }).is_err());
        // −128 (0x80) is reserved (table 6-77)
        assert!(InitValues::from(&Config { dac_volume_half_db: -128, ..Config::ADAFRUIT_PACK }).is_err());
    }

    #[test]
    fn hp_level_registers_follow_tables_6_24_and_6_104() {
        assert_eq!(HpLevel::Code(0).reg(), 0x80); // routed, 0 dB
        assert_eq!(HpLevel::Code(40).reg(), 0xA8); // routed, −20.1 dB (the set-up's default)
        assert_eq!(HpLevel::Code(117).reg(), 0xF5); // routed, −78.3 dB
        assert_eq!(HpLevel::Code(127).reg(), 0xF5); // 118..=127 are −78.3 dB too: capped at 117
        assert_eq!(HpLevel::Mute.reg(), 0x7F); // not routed, 127: mute (table 6-24 note 1)
    }

    #[test]
    fn dac_level_registers_follow_tables_6_76_and_6_77() {
        assert_eq!(DacLevel::HalfDb(0).volume_reg(), 0x00); // 0 dB
        assert_eq!(DacLevel::HalfDb(-1).volume_reg(), 0xFF); // −0.5 dB
        assert_eq!(DacLevel::HalfDb(-126).volume_reg(), 0x82); // −63 dB
        assert_eq!(DacLevel::HalfDb(-127).volume_reg(), 0x81); // −63.5 dB
        assert_eq!(DacLevel::HalfDb(-128).volume_reg(), 0x81); // 0x80 is reserved
        assert_eq!(DacLevel::HalfDb(5).volume_reg(), 0x00); // no gain from the pot
        assert_eq!(DacLevel::Mute.volume_reg(), 0x81);
        assert_eq!(DacLevel::HalfDb(-40).control_reg(), 0x00);
        assert_eq!(DacLevel::Mute.control_reg(), 0x0C);
    }

    #[test]
    fn analog_volume_table_spot_checks() {
        assert_eq!(ANALOG_VOLUME_TENTHS_DB[35], 175);
        assert_eq!(ANALOG_VOLUME_TENTHS_DB[36], 181);
        assert_eq!(ANALOG_VOLUME_TENTHS_DB[60], 301);
        assert_eq!(ANALOG_VOLUME_TENTHS_DB[90], 452);
        assert_eq!(ANALOG_VOLUME_TENTHS_DB[99], 500);
        assert_eq!(ANALOG_VOLUME_TENTHS_DB[117], 783);
        assert!(ANALOG_VOLUME_TENTHS_DB.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(analog_volume_code(0), 0);
        assert_eq!(analog_volume_code(201), 40);
        assert_eq!(analog_volume_code(900), 117);
    }
}
