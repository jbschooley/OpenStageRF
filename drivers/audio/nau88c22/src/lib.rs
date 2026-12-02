// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]

//! Nuvoton NAU88C22 control over its 2-wire (I2C) interface.  Every register value here comes
//! from the NAU88C22 data sheet, Rev 2.2 (Nuvoton, January 2025): the register overview (section
//! 6.13, pages 71-73), the per-register descriptions (section 6.14, pages 74 on), the 2-wire
//! protocol (section 6.9.4/6.9.5, pages 52-53) and the power-up guidance (section 6.2.4.1,
//! pages 20-21).  Untested on hardware: written before the board arrived.
//!
//! The board it was written for is SoMLabs' VisionCB-RT1176-STD v1.2 carrier (sheet 09): the
//! codec runs from the carrier's 3.3 V on every supply (VDDA, VDDB, VDDC and VDDSPK), MODE (pin
//! 18) is tied to GND, so the control port is the 2-wire bus at the fixed 7-bit address 0x1A
//! (data sheet 6.9.4: "0011010"); MCLK, BCLK, FS, DACIN and ADCOUT go to the i.MX RT1176's SAI1;
//! LHP/RHP drive the jack J600 through 100 uF capacitors (so the ordinary, capacitor-coupled
//! headphone mode, no ground-referenced trick); the microphone comes in on J600 pin 1, biased
//! from MICBIAS through 2.2 kOhm and AC-coupled into both LMICP and RMICP, with LMICN and RMICN
//! AC-coupled to analog ground.
//!
//! Clocking: the host's SAI is the I2S master and drives MCLK = 256 x fs; the codec takes MCLK
//! straight (CLKM = 0, MCLKSEL = divide by 1: the data sheet's "FS is always IMCLK/256") and is
//! a BCLK/FS slave (CLKIOEN = 0).  No codec PLL.
//!
//! Register access: 7-bit register address, 9-bit data.  A write is the address shifted left
//! one with data bit 8 in bit 0, then data bits 7..0 (Figure 20); a read writes the shifted
//! address, then reads two bytes, data bit 8 first (section 6.9.5).

use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::i2c::I2c;

/// 7-bit 2-wire address (data sheet 6.9.4: "permanently programmed with 0011010").
pub const I2C_ADDR: u8 = 0x1A;
/// R63's fixed value (section 6.13: DEVICE ID default 0x01A).
pub const DEVICE_ID: u16 = 0x01A;

/// Register numbers (section 6.13).
pub mod reg {
    pub const RESET: u8 = 0;
    pub const POWER_1: u8 = 1;
    pub const POWER_2: u8 = 2;
    pub const POWER_3: u8 = 3;
    pub const AUDIO_INTERFACE: u8 = 4;
    pub const COMPANDING: u8 = 5;
    pub const CLOCK_1: u8 = 6;
    pub const CLOCK_2: u8 = 7;
    pub const DAC_CONTROL: u8 = 10;
    pub const LEFT_DAC_VOLUME: u8 = 11;
    pub const RIGHT_DAC_VOLUME: u8 = 12;
    pub const ADC_CONTROL: u8 = 14;
    pub const LEFT_ADC_VOLUME: u8 = 15;
    pub const RIGHT_ADC_VOLUME: u8 = 16;
    pub const INPUT_CONTROL: u8 = 44;
    pub const LEFT_PGA_GAIN: u8 = 45;
    pub const RIGHT_PGA_GAIN: u8 = 46;
    pub const LEFT_ADC_BOOST: u8 = 47;
    pub const RIGHT_ADC_BOOST: u8 = 48;
    pub const OUTPUT_CONTROL: u8 = 49;
    pub const LEFT_MIXER: u8 = 50;
    pub const RIGHT_MIXER: u8 = 51;
    pub const LHP_VOLUME: u8 = 52;
    pub const RHP_VOLUME: u8 = 53;
    pub const DEVICE_ID: u8 = 63;
}

/// Bits used below (section 6.14).
pub mod bit {
    // R1 POWER MANAGEMENT 1
    pub const DCBUFEN: u16 = 1 << 8;
    pub const MICBIASEN: u16 = 1 << 4;
    pub const ABIASEN: u16 = 1 << 3;
    pub const IOBUFEN: u16 = 1 << 2;
    /// REFIMP = 01: 80 kOhm at VREF, the slow-charge setting of the power-up guidance.
    pub const REFIMP_80K: u16 = 0b01;
    // R2 POWER MANAGEMENT 2
    pub const RHPEN: u16 = 1 << 8;
    pub const LHPEN: u16 = 1 << 7;
    pub const RBSTEN: u16 = 1 << 5;
    pub const LBSTEN: u16 = 1 << 4;
    pub const RPGAEN: u16 = 1 << 3;
    pub const LPGAEN: u16 = 1 << 2;
    pub const RADCEN: u16 = 1 << 1;
    pub const LADCEN: u16 = 1 << 0;
    // R3 POWER MANAGEMENT 3
    pub const RMIXEN: u16 = 1 << 3;
    pub const LMIXEN: u16 = 1 << 2;
    pub const RDACEN: u16 = 1 << 1;
    pub const LDACEN: u16 = 1 << 0;
    // R4 AUDIO INTERFACE: WLEN bits 6:5, AIFMT bits 4:3
    pub const WLEN_24: u16 = 0b10 << 5;
    pub const AIFMT_I2S: u16 = 0b10 << 3;
    // R10 / R14: 128x oversampling
    pub const DACOS_128: u16 = 1 << 3;
    pub const ADCOS_128: u16 = 1 << 3;
    pub const HPFEN: u16 = 1 << 8;
    /// The update bit of the volume pairs (R11/12, R15/16, R45/46, R52/53).
    pub const VU: u16 = 1 << 8;
    /// The headphone volumes' mute bit (R52/R53 bit 6).
    pub const HP_MUTE: u16 = 1 << 6;
    // R44 INPUT CONTROL: MICBIASV bits 8:7; the four MIC-to-PGA switches
    pub const RMICNRPGA: u16 = 1 << 5;
    pub const RMICPRPGA: u16 = 1 << 4;
    pub const LMICNLPGA: u16 = 1 << 1;
    pub const LMICPLPGA: u16 = 1 << 0;
    // R47/R48: PGA to ADC boost stage +20 dB
    pub const PGABST: u16 = 1 << 8;
    // R49 OUTPUT CONTROL
    pub const TSEN: u16 = 1 << 1;
    // R50/R51: DAC to the main mixer
    pub const DAC_TO_MIX: u16 = 1 << 0;
}

/// MICBIAS open-circuit voltage as a fraction of VDDA (R44 MICBIASV, normal mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum MicBias {
    /// 0.9 x VDDA (the reset value)
    X0_90 = 0b00,
    X0_65 = 0b01,
    X0_75 = 0b10,
    X0_50 = 0b11,
}

/// What the init sets.  Codes, not dB, so every value is the register field exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct Config {
    /// LHPGAIN/RHPGAIN (R52/R53 bits 5:0): 1 dB steps, 0x39 = 0 dB, 0x00 = -57 dB, 0x3F = +6 dB.
    pub hp_gain: u8,
    /// LPGAGAIN/RPGAGAIN (R45/R46 bits 5:0): 0.75 dB steps, 0x10 = 0 dB, 0x00 = -12 dB,
    /// 0x3F = +35.25 dB.  The +20 dB boost stage (R47/R48 PGABST) comes on top.
    pub pga_gain: u8,
    /// MICBIAS level; [`MicBias::X0_75`] is about 2.5 V from 3.3 V.
    pub mic_bias: MicBias,
    /// VDDSPK above 3.6 V needs the output boost bits and DCBUFEN (R49, R1); the carrier runs it
    /// at 3.3 V, and only `false` is implemented.
    pub vddspk_above_3v6: bool,
}

impl Config {
    /// The VisionCB carrier: headphones at -6 dB, the microphone PGA at +6 dB (+20 dB boost),
    /// MICBIAS at 0.75 x 3.3 V.  Starting points for the bench, not tuned.
    pub const VISIONCB: Config = Config {
        hp_gain: 0x39 - 6,
        pga_gain: 0x10 + 8,
        mic_bias: MicBias::X0_75,
        vddspk_above_3v6: false,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Error<E> {
    I2c(E),
    /// R63 did not read 0x01A: not this chip, or no chip.
    WrongId(u16),
    /// A setting outside its register field, or a mode not implemented.
    Config,
}

/// One register write: (register, 9-bit value).
pub type Write = (u8, u16);

/// The writes before the reference is charged: reset, output stage for VDDSPK <= 3.6 V,
/// headphones muted, tie-off buffers on (section 6.2.4.1, steps one to three).
pub fn reset_writes(cfg: &Config) -> Result<[Write; 5], Error<()>> {
    check(cfg)?;
    let hp = cfg.hp_gain as u16;
    Ok([
        // "writing any value to register 0" resets every register (6.2.3)
        (reg::RESET, 0x000),
        // SPKBST, AUX2BST, AUX1BST = 0 for VDDSPK <= 3.6 V; TSEN (thermal shutdown) left on as at reset
        (reg::OUTPUT_CONTROL, bit::TSEN),
        // headphones muted while the paths are set up; R53's update bit applies both
        (reg::LHP_VOLUME, bit::HP_MUTE | hp),
        (reg::RHP_VOLUME, bit::VU | bit::HP_MUTE | hp),
        // "R1 Bit 2, IOBUFEN = 1; Bit 8, DCBUFEN = 1 if setting up for greater than 3.60V". The
        // guidance's example value (0x104) includes DCBUFEN; the text limits it to > 3.6 V, and
        // VDDSPK here is 3.3 V, so DCBUFEN stays 0.
        (reg::POWER_1, bit::IOBUFEN),
    ])
}

/// The write that starts the slow charge of VREF (REFIMP = 80 kOhm, ABIASEN); the guidance then
/// waits "approximately 250ms, or longer" ([`REF_CHARGE_MS`]).
pub fn charge_write(cfg: &Config) -> Result<Write, Error<()>> {
    check(cfg)?;
    Ok((reg::POWER_1, bit::ABIASEN | bit::IOBUFEN | bit::REFIMP_80K))
}

/// Section 6.2.4.1: "the system should wait approximately 250ms, or longer".
pub const REF_CHARGE_MS: u32 = 250;

/// The writes after the charge: MICBIAS, the interface and clocks, the paths, the blocks
/// powered with the headphones still muted, then the headphones unmuted.
pub fn path_writes(cfg: &Config) -> Result<[Write; 22], Error<()>> {
    check(cfg)?;
    let hp = cfg.hp_gain as u16;
    let pga = cfg.pga_gain as u16;
    let mic_switches = bit::RMICNRPGA | bit::RMICPRPGA | bit::LMICNLPGA | bit::LMICPLPGA;
    Ok([
        (
            reg::POWER_1,
            bit::MICBIASEN | bit::ABIASEN | bit::IOBUFEN | bit::REFIMP_80K,
        ),
        // I2S, 24-bit words (also the reset value 0x050); 32-bit slots carry them MSB first
        (reg::AUDIO_INTERFACE, bit::WLEN_24 | bit::AIFMT_I2S),
        (reg::COMPANDING, 0x000),
        // CLKM = 0 (MCLK pin), MCLKSEL = 000 (divide by 1), CLKIOEN = 0 (BCLK/FS inputs, slave)
        (reg::CLOCK_1, 0x000),
        // SMPLR = 000 (48 kHz filter coefficients), no slow timer, no 4-wire SPI
        (reg::CLOCK_2, 0x000),
        (reg::DAC_CONTROL, bit::DACOS_128),
        // high-pass filter on (its reset state, 3.7 Hz DC block), ADC 128x
        (reg::ADC_CONTROL, bit::HPFEN | bit::ADCOS_128),
        // digital volumes 0 dB (0xFF), the second write of each pair with its update bit
        (reg::LEFT_DAC_VOLUME, 0x0FF),
        (reg::RIGHT_DAC_VOLUME, bit::VU | 0x0FF),
        (reg::LEFT_ADC_VOLUME, 0x0FF),
        (reg::RIGHT_ADC_VOLUME, bit::VU | 0x0FF),
        // MICBIAS level; MICP and MICN into both PGAs (the reset switches, 0x033)
        (
            reg::INPUT_CONTROL,
            (cfg.mic_bias as u16) << 7 | mic_switches,
        ),
        (reg::LEFT_PGA_GAIN, pga),
        (reg::RIGHT_PGA_GAIN, bit::VU | pga),
        // PGA to the ADC boost stage with +20 dB; line and aux inputs disconnected (reset 0x100)
        (reg::LEFT_ADC_BOOST, bit::PGABST),
        (reg::RIGHT_ADC_BOOST, bit::PGABST),
        // the main mixers take the DAC only (reset 0x001): no analog bypass of the microphone
        (reg::LEFT_MIXER, bit::DAC_TO_MIX),
        (reg::RIGHT_MIXER, bit::DAC_TO_MIX),
        // outputs enabled while muted ("outputs may be enabled, but with the drivers still in the
        // mute condition"): headphone drivers, boost stages, PGAs, ADCs; then mixers and DACs
        (
            reg::POWER_2,
            bit::RHPEN
                | bit::LHPEN
                | bit::RBSTEN
                | bit::LBSTEN
                | bit::RPGAEN
                | bit::LPGAEN
                | bit::RADCEN
                | bit::LADCEN,
        ),
        (
            reg::POWER_3,
            bit::RMIXEN | bit::LMIXEN | bit::RDACEN | bit::LDACEN,
        ),
        // "The final step ... will be to unmute any outputs"
        (reg::LHP_VOLUME, hp),
        (reg::RHP_VOLUME, bit::VU | hp),
    ])
}

fn check(cfg: &Config) -> Result<(), Error<()>> {
    if cfg.hp_gain > 0x3F || cfg.pga_gain > 0x3F || cfg.vddspk_above_3v6 {
        return Err(Error::Config);
    }
    Ok(())
}

/// The two bytes of a write (Figure 20): address and data bit 8, then data bits 7..0.
pub fn encode((reg, value): Write) -> [u8; 2] {
    [(reg << 1) | ((value >> 8) & 1) as u8, value as u8]
}

/// The 9-bit value from the two bytes a read returns (section 6.9.5: data bit 8 first).
pub fn decode(bytes: [u8; 2]) -> u16 {
    ((bytes[0] as u16 & 1) << 8) | bytes[1] as u16
}

pub struct Nau88c22<I: I2c> {
    i2c: I,
}

impl<I: I2c> Nau88c22<I> {
    pub fn new(i2c: I) -> Self {
        Self { i2c }
    }

    pub fn release(self) -> I {
        self.i2c
    }

    pub async fn write(&mut self, w: Write) -> Result<(), Error<I::Error>> {
        self.i2c
            .write(I2C_ADDR, &encode(w))
            .await
            .map_err(Error::I2c)
    }

    pub async fn read(&mut self, reg: u8) -> Result<u16, Error<I::Error>> {
        let mut b = [0u8; 2];
        self.i2c
            .write_read(I2C_ADDR, &[reg << 1], &mut b)
            .await
            .map_err(Error::I2c)?;
        Ok(decode(b))
    }

    /// Check the device ID, then power up as section 6.2.4.1 says: reset, mute, tie-off
    /// buffers, the slow VREF charge and its 250 ms wait, the paths, the outputs enabled while
    /// muted, and the unmute.  MCLK should be running first (the host's SAI), so the digital
    /// blocks start clocked.
    pub async fn init(
        &mut self,
        cfg: &Config,
        delay: &mut impl DelayNs,
    ) -> Result<(), Error<I::Error>> {
        let id = self.read(reg::DEVICE_ID).await?;
        if id != DEVICE_ID {
            return Err(Error::WrongId(id));
        }
        for w in reset_writes(cfg).map_err(|_| Error::Config)? {
            self.write(w).await?;
        }
        self.write(charge_write(cfg).map_err(|_| Error::Config)?)
            .await?;
        delay.delay_ms(REF_CHARGE_MS).await;
        for w in path_writes(cfg).map_err(|_| Error::Config)? {
            self.write(w).await?;
        }
        Ok(())
    }

    /// Mute or unmute both headphone outputs at `gain` (R52/R53 code).
    pub async fn set_headphone(&mut self, gain: u8, mute: bool) -> Result<(), Error<I::Error>> {
        if gain > 0x3F {
            return Err(Error::Config);
        }
        let m = if mute { bit::HP_MUTE } else { 0 };
        self.write((reg::LHP_VOLUME, m | gain as u16)).await?;
        self.write((reg::RHP_VOLUME, bit::VU | m | gain as u16))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_encode_as_figure_20() {
        // R4 = 0x050: address 4 << 1, D8 = 0; then 0x50
        assert_eq!(encode((reg::AUDIO_INTERFACE, 0x050)), [0x08, 0x50]);
        // R53 = 0x133: D8 = 1 goes into bit 0 of the first byte
        assert_eq!(encode((reg::RHP_VOLUME, 0x133)), [(53 << 1) | 1, 0x33]);
        assert_eq!(decode([0x00, 0x1A]), DEVICE_ID);
        assert_eq!(decode([0x01, 0xFF]), 0x1FF);
    }

    #[test]
    fn visioncb_values_match_the_register_tables() {
        let c = Config::VISIONCB;
        let r = reset_writes(&c).unwrap();
        assert_eq!(r[0], (0, 0x000));
        assert_eq!(r[1], (49, 0x002)); // the reset value with the three boosts 0
        assert_eq!(r[2], (52, 0x040 | 0x33)); // muted, -6 dB
        assert_eq!(r[3], (53, 0x140 | 0x33));
        assert_eq!(r[4], (1, 0x004));
        // the guidance's own number for the charge step is 0x10D, which also has DCBUFEN
        assert_eq!(charge_write(&c).unwrap(), (1, 0x10D & !bit::DCBUFEN));
        let p = path_writes(&c).unwrap();
        assert_eq!(p[0], (1, 0x01D));
        assert_eq!(p[1], (4, 0x050)); // = the reset value: I2S, 24 bit
        assert_eq!(p[3], (6, 0x000)); // reset is 0x140 (PLL, /2): MCLK direct, /1
        assert_eq!(p[11], (44, 0x133)); // 0.75 x VDDA, switches as at reset (0x033)
        assert_eq!(p[12], (45, 0x018));
        assert_eq!(p[13], (46, 0x118));
        assert_eq!(p[18], (2, 0x1BF));
        assert_eq!(p[19], (3, 0x00F));
        assert_eq!(p[20], (52, 0x033)); // unmuted last
        assert_eq!(p[21], (53, 0x133));
        // nothing writes outside 9 bits, and every register number is one the table lists
        for (reg, v) in r.iter().chain(p.iter()) {
            assert!(*v <= 0x1FF);
            assert!(*reg <= 63);
        }
    }

    #[test]
    fn out_of_range_settings_are_refused() {
        assert!(reset_writes(&Config {
            hp_gain: 0x40,
            ..Config::VISIONCB
        })
        .is_err());
        assert!(path_writes(&Config {
            pga_gain: 0x40,
            ..Config::VISIONCB
        })
        .is_err());
        assert!(charge_write(&Config {
            vddspk_above_3v6: true,
            ..Config::VISIONCB
        })
        .is_err());
    }
}
