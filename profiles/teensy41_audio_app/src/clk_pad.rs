// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pad drive and slew of the pins that carry a continuous clock or clocked data: SAI1's MCLK,
//! BCLK, LRCLK and data out, and the rack's radio transmit data (FlexIO).  Their harmonics reach
//! the radios' band (the rack's 466.944 / 470.016 / 479.232 MHz lines, BCLK x 152 / 153 / 156,
//! 2026-10-14), and what sets a harmonic's level up there is the edge: the faster and the harder
//! driven, the further up the spectrum reaches.
//!
//! `OSRF_CLK_PAD` at build picks the setting:
//! * `default` (or unset): what every image had before, R0/6 (26 ohm at 3.3 V), SPEED 150 MHz,
//!   fast slew, on every one of these outputs.  An image built with it is the old image.
//! * `low`: per receiver, the weakest drive and slow slew that keep that receiver's own edge
//!   and timing specification at the bench's load (below).
//! * `min`: R0 (157 ohm), slow slew, SPEED 50 MHz on everything, and the MCLK pad left alone
//!   when nothing takes MCLK.  OUTSIDE the TLV320DAC3100's 4 ns rise/fall limit: for measuring
//!   how much the last step buys, not for use.
//!
//! The numbers (i.MX RT1060 data sheet IMXRT1060CEC rev 0.1 tables 25 and 27, 3.3 V, 15 pF,
//! 20-80 %; the reference manual IMXRT1060RM rev 3 SW_PAD_CTL fields):
//!
//! | DSE | ohm (table 27) | slow slew tr/tf | fast slew tr/tf |
//! |-----|----------------|-----------------|-----------------|
//! | 001 R0   | 157 | 5.14 / 5.57 ns | 4.77 / 5.15 ns |
//! | 010 R0/2 |  78 | 3.13 / 3.29 ns | 2.46 / 2.60 ns |
//! | 011 R0/3 |  53 | 2.35 / 2.43 ns | 1.74 / 1.77 ns |
//! | 101 R0/5 |  32 | 1.70 / 1.79 ns | 1.06 / 1.15 ns |
//! | 110 R0/6 |  26 | not in table 25 (today's setting, fast slew: under ~1.1 ns) |
//!
//! SPEED (RM: "sets electrical characteristics of a pin in a given frequency range ... reduce
//! the switching noise in the lower frequency range"): 50 MHz is 4x the fastest signal here
//! (MCLK 12.288 MHz).  The data sheet does not say how SPEED moves the edge times above, so
//! where a receiver's limit is tight (the TLV320's 4 ns) `low` keeps today's SPEED and changes
//! only DSE and SRE, the two fields the table characterises.
//!
//! Load: the bench boards are perfboard with short jumpers, 5-15 cm to the codec or ADC board:
//! ~1 pF/cm of wire plus a few pF of input, 10-25 pF.  The edge times scale roughly with the
//! load (R x C) above the table's 15 pF.  ALL EDGE TIMES HERE ARE ESTIMATES (unverified): a
//! scope on MCLK and BCLK at the receiver's pin is the check (bench plan).
//!
//! The receivers' limits:
//! * TLV320DAC3100 (pack, `output = "tlv320dac3100"`; TI SLAS671C §4.8, I2S slave, IOVDD 3.3 V):
//!   BCLK, WCLK and DIN rise/fall at most 4 ns; BCLK high/low at least 35 ns; setup/hold 6 ns.
//!   MCLK: up to 50 MHz, no edge limit given.  `low`: R0/3 slow (2.35/2.43 ns at 15 pF, ~3-4 ns
//!   at 25 pF), SPEED kept at 150 MHz.  R0/2 (3.13/3.29 ns at 15 pF) would leave no margin.
//! * SGTL5000 (Teensy Audio Shield; NXP SGTL5000 data sheet rev 6, electrical
//!   characteristics): SYS_MCLK rise/fall 0.5-10 ns; I2S setup/hold 10 ns, no edge limit.
//!   `low`: MCLK R0/2 slow SPEED 50 MHz (3.13/3.29 ns at 15 pF, ~6-7 ns at 30 pF); BCLK, LRCLK
//!   and data R0 slow SPEED 50 MHz (5-6 ns at 15 pF) against a 163 ns half period at 3.072 MHz.
//! * PCM1863 (HiFiBerry Studio ADC; TI SLAS831D §7.11, slave): rise/fall of all signals at most
//!   20 ns, 10-90 % (the 20-80 % table values x ~1.6); BCK high/low at least 1.5 SCKI periods;
//!   LRCK setup 50 ns.  `low`: R0/2 slow SPEED 50 MHz (~5 ns 10-90 % at 15 pF, ~10 ns at 30 pF;
//!   R0 would be ~9 ns at 15 pF and ~18 ns at 30 pF, too close to 20).  MCLK goes nowhere on this
//!   board (`studio_adc.rs`: "Teensy 23 (MCLK) stays unconnected"), so `low` does not drive the
//!   pad at all: the SAI's bit clock comes from the SAI1 root inside the chip (IOMUXC_GPR_GPR1
//!   SAI1_MCLK1_SEL 0, RM table 14-4), not from the pad.
//! * A USB-audio bridge as the rack's I2S slave (`OSRF_RACK_I2S_MASTER=1`, an RP2040's GPIO
//!   inputs, no edge limit known): as the PCM1863.
//! * Si4463 direct-mode TX data (rack, FlexIO): clocked by the radio's own DCLK at ~1 MHz; no
//!   input edge limit found in the Si4463 data sheet (unverified).  `low`: R0 slow SPEED 50 MHz,
//!   ~5-10 ns edges in a ~1 us bit.
//!
//! Inputs (the codec's data and clocks when it is the master, the radios' DCLK/DATA on the pack)
//! are not driven by the Teensy, and the radio SPI, I2C and GPIO lines are bursty or static: none
//! of them is changed here.

use crate::hal::iomuxc::{Config, DriveStrength, Speed, SlewRate};

#[derive(Clone, Copy, PartialEq, Eq, defmt::Format)]
pub enum Mode {
    Default,
    Low,
    Min,
}

const fn eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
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

/// `OSRF_CLK_PAD=default|low|min` at build; unset is `default`.
pub const MODE: Mode = match option_env!("OSRF_CLK_PAD") {
    None => Mode::Default,
    Some(v) if eq(v, "default") => Mode::Default,
    Some(v) if eq(v, "low") => Mode::Low,
    Some(v) if eq(v, "min") => Mode::Min,
    Some(_) => panic!("OSRF_CLK_PAD must be default, low or min"),
};

/// What an output drives.  (A rack image uses some, a pack image others.)
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Load {
    /// TLV320DAC3100: BCLK, WCLK, DIN (4 ns) and MCLK.
    Tlv320,
    /// SGTL5000 SYS_MCLK (10 ns).
    SgtlMclk,
    /// SGTL5000 BCLK, LRCLK, data in (setup/hold only).
    SgtlI2s,
    /// PCM1863 or the USB bridge as slave: BCK, LRCK (20 ns).
    Slave20ns,
    /// Si4463 direct-mode TX data.
    RadioData,
}

/// Every one of these outputs before `OSRF_CLK_PAD` (sai_in, sai_out and the rack's FlexIO TX).
const DEFAULT: Config = Config::zero()
    .set_drive_strength(DriveStrength::R0_6)
    .set_speed(Speed::Fast)
    .set_slew_rate(SlewRate::Fast);

const fn slow(dse: DriveStrength, speed: Speed) -> Config {
    Config::zero().set_drive_strength(dse).set_speed(speed).set_slew_rate(SlewRate::Slow)
}

/// The pad setting for an output to `load` under [`MODE`].
pub const fn out(load: Load) -> Config {
    match MODE {
        Mode::Default => DEFAULT,
        Mode::Min => slow(DriveStrength::R0, Speed::Low),
        Mode::Low => match load {
            Load::Tlv320 => slow(DriveStrength::R0_3, Speed::Fast),
            Load::SgtlMclk => slow(DriveStrength::R0_2, Speed::Low),
            Load::SgtlI2s => slow(DriveStrength::R0, Speed::Low),
            Load::Slave20ns => slow(DriveStrength::R0_2, Speed::Low),
            Load::RadioData => slow(DriveStrength::R0, Speed::Low),
        },
    }
}

/// Whether to drive an MCLK pad nothing on the board takes (the Studio ADC rack): only the
/// default keeps the old behaviour of driving it anyway.
pub const fn drive_unused_mclk() -> bool {
    matches!(MODE, Mode::Default)
}

/// One line for the boot log.
pub fn log() {
    match MODE {
        Mode::Default => defmt::info!("clock pads: default (OSRF_CLK_PAD): SAI and radio data out at R0/6, 150 MHz, fast slew"),
        Mode::Low => defmt::info!("clock pads: low (OSRF_CLK_PAD): per receiver's edge limit, slow slew (clk_pad.rs)"),
        Mode::Min => defmt::warn!("clock pads: min (OSRF_CLK_PAD): R0, 50 MHz, slow slew on every clock: outside the TLV320's 4 ns edge limit, bench only"),
    }
}
