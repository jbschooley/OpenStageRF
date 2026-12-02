// SPDX-License-Identifier: AGPL-3.0-or-later
//! The pack's pin map, chosen by `pinmap` in the profile (`build.rs` turns it into
//! `cfg(osrf_pinmap = "...")`; default `breadboard`, the bench pack's wiring).  Each map is a
//! module below: one type per [`crate::pack::PackPins`] field, the SPI and I2C instances those
//! pins carry, the FlexIO block of each radio's receive port, and [`take`] / [`buses`], which
//! hand the board's pins and buses to the pack.  A pin that cannot do its job fails to compile
//! rather than misbehaving.
//!
//! Adding a map:
//! 1. copy a module under `#[cfg(osrf_pinmap = "...")]` and change the pins;
//! 2. add the name to `PINMAPS` in `build.rs`;
//! 3. set `pinmap = "..."` in that board's profile.
//!
//! What may move (i.MX RT1062 pad muxing; check the reference manual's mux table for each new
//! pin):
//! * `nsel`, `sdn`, `nsel_b`, `sdn_b`, `codec_rst`: plain GPIO, any free pin; `pack.rs` takes
//!   each from the GPIO port its pad is on.
//! * `sck`/`sdo`/`sdi` (one LPSPI instance, [`Lpspi`]), `scl`/`sda` (one LPI2C instance,
//!   [`Lpi2c`]): only pins that carry that instance's signal.
//! * `mclk`/`bclk`/`lrclk`/`tx_data` (SAI1): `sai_out` drives the clocks out of the receiver's
//!   pins (the receiver synchronous to the transmitter), so `bclk`/`lrclk` are SAI1's RX_BCLK and
//!   RX_SYNC pads (21 and 20 on the Teensy 4.1); `mclk` is 23; `tx_data` any SAI1 TX_DATA0 pad (7
//!   or 39).
//! * `rx_data`/`rx_dclk` (radio A's receive port, FlexIO block [`RX_BLOCK`]) and
//!   `rx_b_data`/`rx_b_dclk` (radio B's, block [`RX_B_BLOCK`]): any two pads of that block;
//!   `flexio_rx` takes the FlexIO line numbers from the pin types.  The two radios need different
//!   blocks (a block's shifters share one DMA request), and only FlexIO1 and FlexIO2 have DMA.
//! * `vol` (the volume pot's wiper): an ADC1 input; read only by a profile with
//!   `volume_pot = true` (`pack::pot_task`), otherwise reserved.

use crate::pack::PackPins;
use crate::{bsp, ral};

#[cfg(osrf_pinmap = "breadboard")]
mod map {
    use super::{bsp, ral, PackPins};
    use bsp::pins::common::*;

    pub type Sck = P13;
    pub type Sdo = P11;
    pub type Sdi = P12;
    pub type Nsel = P10;
    pub type Sdn = P9;
    pub type RxData = P2;
    pub type RxDclk = P3;
    pub type NselB = P0;
    pub type SdnB = P1;
    pub type RxBData = P8;
    pub type RxBDclk = P6;
    pub type Mclk = P23;
    pub type Bclk = P21;
    pub type Lrclk = P20;
    pub type TxData = P7;
    pub type Scl = P19;
    pub type Sda = P18;
    pub type CodecRst = P22;
    /// The volume pot's wiper (A0): no pot on the bench pack; reserved.
    pub type Vol = P14;
    pub type Lpspi = ral::lpspi::LPSPI4;
    pub type Lpi2c = ral::lpi2c::LPI2C1;
    pub const RX_BLOCK: u8 = 1;
    pub const RX_B_BLOCK: u8 = 2;

    /// The bench pack: radio A on SPI 13/11/12 with NSEL 10 and SDN 9, receive port on FlexIO1
    /// (GPIO0 -> 2, GPIO1 -> 3); radio B's NSEL 0 and SDN 1, receive port on FlexIO2 (GPIO0 -> 8,
    /// GPIO1 -> 6); the DAC's SAI1 on 23/21/20/7, its I2C on 19/18 and reset on 22.
    pub fn take(pins: bsp::pins::t41::Pins) -> PackPins {
        PackPins {
            sck: pins.p13,
            sdo: pins.p11,
            sdi: pins.p12,
            nsel: pins.p10,
            sdn: pins.p9,
            rx_data: pins.p2,
            rx_dclk: pins.p3,
            nsel_b: pins.p0,
            sdn_b: pins.p1,
            rx_b_data: pins.p8,
            rx_b_dclk: pins.p6,
            mclk: pins.p23,
            bclk: pins.p21,
            lrclk: pins.p20,
            tx_data: pins.p7,
            scl: pins.p19,
            sda: pins.p18,
            codec_rst: pins.p22,
            #[cfg(osrf_volume_pot)]
            vol: pins.p14,
        }
    }

    /// The radios' SPI and the codec's I2C.
    pub fn buses(
        _lpspi3: ral::lpspi::LPSPI3,
        lpspi4: ral::lpspi::LPSPI4,
        lpi2c1: ral::lpi2c::LPI2C1,
        _lpi2c3: ral::lpi2c::LPI2C3,
    ) -> (Lpspi, Lpi2c) {
        (lpspi4, lpi2c1)
    }
}

#[cfg(osrf_pinmap = "protoboard")]
mod map {
    use super::{bsp, ral, PackPins};
    use bsp::pins::common::*;
    use bsp::pins::t41::{P34, P39};

    pub type Sck = P27;
    pub type Sdo = P26;
    pub type Sdi = P39;
    pub type Nsel = P30;
    pub type Sdn = P29;
    pub type RxData = P32;
    pub type RxDclk = P34;
    pub type NselB = P0;
    pub type SdnB = P1;
    pub type RxBData = P2;
    pub type RxBDclk = P3;
    pub type Mclk = P23;
    pub type Bclk = P21;
    pub type Lrclk = P20;
    pub type TxData = P7;
    pub type Scl = P16;
    pub type Sda = P17;
    pub type CodecRst = P25;
    /// The volume pot's wiper (A8): pad GPIO_AD_B1_08, ADC1 (and ADC2) input 13 -- i.MX RT1060
    /// reference manual rev. 3, table 10-1 and table 66-2; PJRC's teensy4/core_pins.h
    /// (CORE_PIN22_CONFIG) and analog.c (`pin_to_channel`, 22/A8 -> 13).  Read when the profile
    /// sets `volume_pot = true`.
    pub type Vol = P22;
    pub type Lpspi = ral::lpspi::LPSPI3;
    pub type Lpi2c = ral::lpi2c::LPI2C3;
    pub const RX_BLOCK: u8 = 2;
    pub const RX_B_BLOCK: u8 = 1;

    /// The perfboard pack (OpenStageRF-Hardware proto/, `proto_sch.py` PACK_PINMAP): every module on the
    /// labeled side, the Teensy across the lower part with its USB end at the right (D0..D12 on the row facing
    /// the radios), the radios in the top corners.  Each module's pins go to Teensy pins near them, so the
    /// jumpers are short and cross little: radio A (left) NSEL 30, SDN 29, receive port on FlexIO2 (GPIO0 ->
    /// 32, GPIO1 -> 34); radio B (right) NSEL 0, SDN 1, receive port on FlexIO1 (GPIO0 -> 2, GPIO1 -> 3); SPI
    /// on LPSPI3 (27 SCK, 26 SDO, 39 SDI); the headphone board's SAI1 on 23/21/20 and data 7, its I2C on LPI2C3
    /// (16 SCL, 17 SDA) and reset on 25; the volume pot's wiper on 22 (A8).
    pub fn take(pins: bsp::pins::t41::Pins) -> PackPins {
        PackPins {
            sck: pins.p27,
            sdo: pins.p26,
            sdi: pins.p39,
            nsel: pins.p30,
            sdn: pins.p29,
            rx_data: pins.p32,
            rx_dclk: pins.p34,
            nsel_b: pins.p0,
            sdn_b: pins.p1,
            rx_b_data: pins.p2,
            rx_b_dclk: pins.p3,
            mclk: pins.p23,
            bclk: pins.p21,
            lrclk: pins.p20,
            tx_data: pins.p7,
            scl: pins.p16,
            sda: pins.p17,
            codec_rst: pins.p25,
            #[cfg(osrf_volume_pot)]
            vol: pins.p22,
        }
    }

    /// The radios' SPI and the codec's I2C.
    pub fn buses(
        lpspi3: ral::lpspi::LPSPI3,
        _lpspi4: ral::lpspi::LPSPI4,
        _lpi2c1: ral::lpi2c::LPI2C1,
        lpi2c3: ral::lpi2c::LPI2C3,
    ) -> (Lpspi, Lpi2c) {
        (lpspi3, lpi2c3)
    }
}

pub use map::*;

/// What the drivers do not check themselves, checked here at compile time: the SPI pins carry
/// [`Lpspi`]'s SCK, SDO and SDI, and the pot's wiper is an ADC1 input.
#[allow(dead_code)]
fn checks() {
    use crate::hal::iomuxc::{adc, consts::Const, lpspi};
    use core::marker::PhantomData;
    fn spi<const N: u8, K, O, I>(_: PhantomData<ral::lpspi::Instance<N>>)
    where
        K: lpspi::Pin<Signal = lpspi::Sck, Module = Const<N>>,
        O: lpspi::Pin<Signal = lpspi::Sdo, Module = Const<N>>,
        I: lpspi::Pin<Signal = lpspi::Sdi, Module = Const<N>>,
    {
    }
    fn adc1<P: adc::Pin<1>>() {}
    spi::<_, Sck, Sdo, Sdi>(PhantomData::<Lpspi>);
    adc1::<Vol>();
}
