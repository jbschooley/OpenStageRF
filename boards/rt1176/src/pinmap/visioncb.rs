// SPDX-License-Identifier: AGPL-3.0-or-later
//! SoMLabs VisionCB-RT1176-STD v1.2 carrier with a VisionSOM-RT1176 (or our CPU module) in it.
//! From the carrier schematic (sheets 04 SO-DIMM, 09 audio codec, 11 headers/LEDs/buttons, 12
//! debug); pads from CONTRACTS.md section 1's SO-DIMM table.  Untested on hardware.
//!
//! | Role | SO-DIMM pin | Pad | Function | Carrier |
//! |---|---|---|---|---|
//! | MCLK | 60 | GPIO_DISP_B2_03 | SAI1_MCLK (out) | NAU88C22 MCLK (pin 11) |
//! | BCLK | 68 | GPIO_DISP_B2_05 | SAI1_RX_BCLK (out) | NAU88C22 BCLK (8), TP603 |
//! | FS | 66 | GPIO_DISP_B2_04 | SAI1_RX_SYNC (out) | NAU88C22 FS (7), TP602 |
//! | TX data | 64 | GPIO_DISP_B2_07 | SAI1_TX_DATA00 | NAU88C22 DACIN (10), TP601 |
//! | RX data | 62 | GPIO_DISP_B2_06 | SAI1_RX_DATA00 | NAU88C22 ADCOUT (9), TP600 |
//! | I2C SCL | 149 | GPIO_LPSR_09 | LPI2C5_SCL | NAU88C22 SCLK (16), TP605 |
//! | I2C SDA | 151 | GPIO_LPSR_08 | LPI2C5_SDA | NAU88C22 SDIO (17), TP606 |
//! | console TX | 18 | GPIO_DISP_B2_10 | LPUART2_TXD | J903 to the on-board LPC11U35 (DAP/Cons USB) |
//! | console RX | 16 | GPIO_DISP_B2_11 | LPUART2_RXD | J903 |
//! | USER LED 1 | 145 | GPIO_LPSR_00 | GPIO12_IO00 | D803 amber via 74LVC14 (pad high = on) |
//! | USER LED 2 | 143 | GPIO_LPSR_01 | GPIO12_IO01 | D802 green (SoMLabs' demo LED) |
//! | USER LED 3 | 141 | GPIO_LPSR_04 | GPIO12_IO04 | D801 red |
//! | USER LED 4 | 139 | GPIO_LPSR_05 | GPIO12_IO05 | D800 yellow |
//! | S801 | 20 | GPIO_AD_34 | GPIO10_IO01 | button to GND via 100R (no pull-up on the carrier) |
//! | S802 | 22 | GPIO_AD_35 | GPIO10_IO02 | button |
//! | S803 | 24 | GPIO_AD_16 | GPIO9_IO15 | button |
//! | S804 | 26 | GPIO_AD_15 | GPIO9_IO14 | button |
//!
//! The LEDs hang off 74LVC14 inverters whose outputs sink the LED current from 3.3 V (sheet 11),
//! so a pad driven high lights its LED.  The buttons are UART10's pins on header J801 as well.
//!
//! The rack on the expansion headers (`profiles/rt1176_rack_app`; the wiring with header pin
//! numbers is `docs/hardware_guides/visioncb_rack_wiring.md`): one Si4463 and a HiFiBerry Studio
//! ADC (PCM1863) on J801/J802 (sheet 11; SO-DIMM pins from sheet 04).  Every pad's function is
//! checked below against NXP's mux table (`crate::pads`, imxrt-iomuxc's GPIO and FlexIO impls).
//!
//! | Role | Header pin | Net | SO-DIMM pin | Pad | Function |
//! |---|---|---|---|---|---|
//! | radio SCK | J802-12 | UART1-EXT.TXD | 35 | GPIO_AD_24 | LPSPI2_SCK (ALT1) |
//! | radio nSEL | J802-11 | UART1-EXT.RXD | 33 | GPIO_AD_25 | GPIO9_IO24 (ALT10; LPSPI2_PCS0 is ALT1) |
//! | radio MOSI (SDI) | J802-13 | UART1-EXT.CTS | 29 | GPIO_AD_26 | LPSPI2_SDO (ALT1) |
//! | radio MISO (SDO) | J802-14 | UART1-EXT.RTS | 31 | GPIO_AD_27 | LPSPI2_SDI (ALT1) |
//! | radio SDN | J802-2 | SPI4.OUT | — | GPIO_DISP_B2_14 | GPIO11_IO15 (ALT10) |
//! | radio GPIO0 (TX data) | J802-9 | CAN2.TXD | — | GPIO_AD_00 | FLEXIO2_D00 (ALT8) |
//! | radio GPIO1 (TX data clock) | J802-10 | CAN2.RXD | — | GPIO_AD_01 | FLEXIO2_D01 (ALT8) |
//! | ADC BCK (both) | J802-7 | I2C2.SDA | 84 | GPIO_AD_19 | FLEXIO2_D19 (ALT8) |
//! | ADC LRCK (both) | J802-8 | I2C2.SCL | 82 | GPIO_AD_18 | FLEXIO2_D18 (ALT8) |
//! | ADC 1 DOUT | J801-2 | — | — | GPIO_AD_30 | FLEXIO2_D30 (ALT8) |
//! | ADC 1 SCL | J802-1 | SPI4 | — | GPIO_DISP_B2_12 | LPI2C4_SCL (ALT6) |
//! | ADC 1 SDA | J802-3 | SPI4 | — | GPIO_DISP_B2_13 | LPI2C4_SDA (ALT6) |
//! | ADC 2 DOUT | J801-3 | UART5.RXD | 32 | GPIO_AD_29 | FLEXIO2_D29 (ALT8) |
//! | ADC 2 SDA | J802-5 | I2C1.SDA | 88 | GPIO_AD_33 | LPI2C1_SDA (ALT0) |
//! | ADC 2 SCL | J802-6 | I2C1.SCL | 86 | GPIO_AD_32 | LPI2C1_SCL (ALT0) |
//!
//! The carrier pulls I2C1 and I2C2 up to its 3.3 V with 4.7 kOhm (R100-R103, sheet 04), so BCK
//! and LRCK on the I2C2 pins carry those pull-ups too.  The radio's nIRQ is not wired (direct
//! mode transmits without it).  The I2C1 pads' GPIO ports differ (AD_32 = GPIO9_IO31, AD_33 =
//! GPIO10_IO00): the bus recovery drives each on its own.
//!
//! ADC 2 is the rack's first, single-ADC wiring (its bus, LPI2C1, is shared with the panel);
//! ADC 1 (`visioncb_rack_wiring.md`, "Second ADC without an I2C mux") shares BCK and LRCK and
//! has its own control bus, LPI2C4, so both keep address 0x4A.  The carrier has no pull-ups on
//! the SPI4 pads; the rack turns the pads' own on as well.  ADC 1's bus recovery drives the
//! pads as GPIO5 (ALT5), not GPIO11: GPIO11 is the radio SDN's port, which the M7 writes from
//! its watchdog interrupt while the M4 would recover this bus.
//!
//! Radio A's SPI is SPI4 on J802, but its DATA/DCLK pads (AD_04/05, pins 94/92) reach only an
//! RS-485 transceiver through DNP resistors, so radio A's bit port is not reachable on this
//! carrier.

use crate::iomuxc::imxrt1170::{gpio_ad, gpio_disp_b2, gpio_lpsr, Pads};
use crate::pads::sig::*;

pub type UsbHostPower = gpio_ad::GPIO_AD_12;
pub type Mclk = gpio_disp_b2::GPIO_DISP_B2_03;
pub type Bclk = gpio_disp_b2::GPIO_DISP_B2_05;
pub type Sync = gpio_disp_b2::GPIO_DISP_B2_04;
pub type TxData = gpio_disp_b2::GPIO_DISP_B2_07;
pub type RxData = gpio_disp_b2::GPIO_DISP_B2_06;
pub type Scl = gpio_lpsr::GPIO_LPSR_09;
pub type Sda = gpio_lpsr::GPIO_LPSR_08;
pub type ConsoleTx = gpio_disp_b2::GPIO_DISP_B2_10;
pub type ConsoleRx = gpio_disp_b2::GPIO_DISP_B2_11;
pub type Led1 = gpio_lpsr::GPIO_LPSR_00;
pub type Led2 = gpio_lpsr::GPIO_LPSR_01;
pub type Led3 = gpio_lpsr::GPIO_LPSR_04;
pub type Led4 = gpio_lpsr::GPIO_LPSR_05;
pub type S801 = gpio_ad::GPIO_AD_34;
pub type S802 = gpio_ad::GPIO_AD_35;
pub type S803 = gpio_ad::GPIO_AD_16;
pub type S804 = gpio_ad::GPIO_AD_15;
// the rack on the headers (module doc)
pub type RackRadioSck = gpio_ad::GPIO_AD_24;
pub type RackRadioNsel = gpio_ad::GPIO_AD_25;
pub type RackRadioMosi = gpio_ad::GPIO_AD_26;
pub type RackRadioMiso = gpio_ad::GPIO_AD_27;
pub type RackRadioSdn = gpio_disp_b2::GPIO_DISP_B2_14;
pub type RackRadioData = gpio_ad::GPIO_AD_00;
pub type RackRadioDclk = gpio_ad::GPIO_AD_01;
pub type RackAdc2Dout = gpio_ad::GPIO_AD_29;
pub type RackAdcBck = gpio_ad::GPIO_AD_19;
pub type RackAdcLrck = gpio_ad::GPIO_AD_18;
pub type RackAdc2Scl = gpio_ad::GPIO_AD_32;
pub type RackAdc2Sda = gpio_ad::GPIO_AD_33;
pub type RackAdc1Dout = gpio_ad::GPIO_AD_30;
pub type RackAdc1Scl = gpio_disp_b2::GPIO_DISP_B2_12;
pub type RackAdc1Sda = gpio_disp_b2::GPIO_DISP_B2_13;

/// The SAI instance on the codec, and its data lines.
pub const SAI: u8 = 1;
pub const SAI_TX_LINE: u8 = 0;
pub const SAI_RX_LINE: u8 = 0;
/// The codec's LPI2C instance, and the console's LPUART.
pub const LPI2C: u8 = 5;
pub const LPUART: u8 = 2;
/// GPIO ports: the LEDs' (LPSR bank) and the buttons'.
pub const LED_PORT: u8 = 12;
pub const S801_S802_PORT: u8 = 10;
pub const S803_S804_PORT: u8 = 9;
/// The rack: the radio's LPSPI, ADC 2's LPI2C (the panel's too), the FlexIO both share, the
/// GPIO port of the radio's nSEL, the separate shutdown port, and ADC 2's bus pads' GPIO ports.
pub const RACK_LPSPI: u8 = 2;
pub const RACK_ADC2_LPI2C: u8 = 1;
pub const RACK_FLEXIO: u8 = 2;
pub const RACK_RADIO_GPIO_PORT: u8 = 9;
pub const RACK_RADIO_SDN_GPIO_PORT: u8 = 11;
pub const RACK_ADC2_SCL_PORT: u8 = 9;
pub const RACK_ADC2_SDA_PORT: u8 = 10;
/// ADC 1's LPI2C instance and its bus pads' GPIO port (both pads; module doc).
pub const RACK_ADC1_LPI2C: u8 = 4;
pub const RACK_ADC1_I2C_PORT: u8 = 5;

/// The carrier's pads, taken from the chip's.
pub struct Pins {
    pub usb_host_power: UsbHostPower,
    pub mclk: Mclk,
    pub bclk: Bclk,
    pub sync: Sync,
    pub tx_data: TxData,
    pub rx_data: RxData,
    pub scl: Scl,
    pub sda: Sda,
    pub console_tx: ConsoleTx,
    pub console_rx: ConsoleRx,
    pub led1: Led1,
    pub led2: Led2,
    pub led3: Led3,
    pub led4: Led4,
    pub s801: S801,
    pub s802: S802,
    pub s803: S803,
    pub s804: S804,
    pub rack_radio_sck: RackRadioSck,
    pub rack_radio_nsel: RackRadioNsel,
    pub rack_radio_mosi: RackRadioMosi,
    pub rack_radio_miso: RackRadioMiso,
    pub rack_radio_sdn: RackRadioSdn,
    pub rack_radio_data: RackRadioData,
    pub rack_radio_dclk: RackRadioDclk,
    pub rack_adc2_dout: RackAdc2Dout,
    pub rack_adc_bck: RackAdcBck,
    pub rack_adc_lrck: RackAdcLrck,
    pub rack_adc2_scl: RackAdc2Scl,
    pub rack_adc2_sda: RackAdc2Sda,
    pub rack_adc1_dout: RackAdc1Dout,
    pub rack_adc1_scl: RackAdc1Scl,
    pub rack_adc1_sda: RackAdc1Sda,
}

pub fn take(pads: Pads) -> Pins {
    let Pads {
        gpio_ad: ad,
        gpio_disp_b2: b2,
        gpio_lpsr: lpsr,
        ..
    } = pads;
    Pins {
        usb_host_power: ad.p12,
        mclk: b2.p03,
        bclk: b2.p05,
        sync: b2.p04,
        tx_data: b2.p07,
        rx_data: b2.p06,
        scl: lpsr.p09,
        sda: lpsr.p08,
        console_tx: b2.p10,
        console_rx: b2.p11,
        led1: lpsr.p00,
        led2: lpsr.p01,
        led3: lpsr.p04,
        led4: lpsr.p05,
        s801: ad.p34,
        s802: ad.p35,
        s803: ad.p16,
        s804: ad.p15,
        rack_radio_sck: ad.p24,
        rack_radio_nsel: ad.p25,
        rack_radio_mosi: ad.p26,
        rack_radio_miso: ad.p27,
        rack_radio_sdn: b2.p14,
        rack_radio_data: ad.p00,
        rack_radio_dclk: ad.p01,
        rack_adc2_dout: ad.p29,
        rack_adc_bck: ad.p19,
        rack_adc_lrck: ad.p18,
        rack_adc2_scl: ad.p32,
        rack_adc2_sda: ad.p33,
        rack_adc1_dout: ad.p30,
        rack_adc1_scl: b2.p12,
        rack_adc1_sda: b2.p13,
    }
}

/// Every role's pad can do its job (see the module table).
#[allow(dead_code)]
fn checks() {
    use super::{flexio, gpio, signal};
    signal::<SaiMclk<SAI>, Mclk>();
    signal::<SaiRxBclk<SAI>, Bclk>();
    signal::<SaiRxSync<SAI>, Sync>();
    signal::<SaiTxData<SAI, SAI_TX_LINE>, TxData>();
    signal::<SaiRxData<SAI, SAI_RX_LINE>, RxData>();
    signal::<I2cScl<LPI2C>, Scl>();
    signal::<I2cSda<LPI2C>, Sda>();
    signal::<UartTx<LPUART>, ConsoleTx>();
    signal::<UartRx<LPUART>, ConsoleRx>();
    gpio::<UsbHostPower, 9>();
    gpio::<Led1, LED_PORT>();
    gpio::<Led2, LED_PORT>();
    gpio::<Led3, LED_PORT>();
    gpio::<Led4, LED_PORT>();
    gpio::<S801, S801_S802_PORT>();
    gpio::<S802, S801_S802_PORT>();
    gpio::<S803, S803_S804_PORT>();
    gpio::<S804, S803_S804_PORT>();
    // the rack on the headers
    signal::<SpiSck<RACK_LPSPI>, RackRadioSck>();
    signal::<SpiSdo<RACK_LPSPI>, RackRadioMosi>();
    signal::<SpiSdi<RACK_LPSPI>, RackRadioMiso>();
    // nSEL runs as a GPIO (the driver holds it across a whole command), but the pad is also
    // LPSPI2's PCS0
    signal::<SpiPcs0<RACK_LPSPI>, RackRadioNsel>();
    gpio::<RackRadioNsel, RACK_RADIO_GPIO_PORT>();
    gpio::<RackRadioSdn, RACK_RADIO_SDN_GPIO_PORT>();
    flexio::<RackRadioData, RACK_FLEXIO>();
    flexio::<RackRadioDclk, RACK_FLEXIO>();
    flexio::<RackAdc2Dout, RACK_FLEXIO>();
    flexio::<RackAdcBck, RACK_FLEXIO>();
    flexio::<RackAdcLrck, RACK_FLEXIO>();
    signal::<I2cScl<RACK_ADC2_LPI2C>, RackAdc2Scl>();
    signal::<I2cSda<RACK_ADC2_LPI2C>, RackAdc2Sda>();
    gpio::<RackAdc2Scl, RACK_ADC2_SCL_PORT>();
    gpio::<RackAdc2Sda, RACK_ADC2_SDA_PORT>();
    flexio::<RackAdc1Dout, RACK_FLEXIO>();
    signal::<I2cScl<RACK_ADC1_LPI2C>, RackAdc1Scl>();
    signal::<I2cSda<RACK_ADC1_LPI2C>, RackAdc1Sda>();
    gpio::<RackAdc1Scl, RACK_ADC1_I2C_PORT>();
    gpio::<RackAdc1Sda, RACK_ADC1_I2C_PORT>();
}

/// The FlexIO2 lines the rack's register words name (`crate::flexio::plan`) are these pads'.
const _: () = {
    use crate::flexio::plan;
    use crate::iomuxc::flexio::Pin;
    const N: u8 = RACK_FLEXIO;
    assert!(<RackRadioData as Pin<N>>::OFFSET as u32 == plan::RADIO_DATA_LINE);
    assert!(<RackRadioDclk as Pin<N>>::OFFSET as u32 == plan::RADIO_DCLK_LINE);
    assert!(<RackAdc2Dout as Pin<N>>::OFFSET as u32 == plan::I2S_ADC2_LINE);
    assert!(<RackAdc1Dout as Pin<N>>::OFFSET as u32 == plan::I2S_ADC1_LINE);
    assert!(<RackAdcBck as Pin<N>>::OFFSET as u32 == plan::I2S_BCK_LINE);
    assert!(<RackAdcLrck as Pin<N>>::OFFSET as u32 == plan::I2S_LRCK_LINE);
};

/// Enable the VisionCB USB-A's protected 5 V output before powered peripherals
/// initialize. This only drives U301 EN2; it does not start a USB host stack.
/// Sources: carrier schematic sheet6, VisionSOM pin79 (GPIO_AD_12), NXP SDK
/// IOMUXC_GPIO_AD_12_GPIO9_IO11 (ALT10). Preserve USB1/OTG device power policy.
pub fn enable_usb_host_power(
    mut pin: UsbHostPower,
    port: &mut crate::hal::gpio::Port,
) -> Result<crate::hal::gpio::Output, crate::hal::gpio::PinPortIncompatibleError<UsbHostPower>> {
    crate::pads::set_ctl(&mut pin, crate::pads::ctl::DSE_HIGH);
    // Allow pad-state readback while driving the switch enable.
    crate::iomuxc::set_sion(&mut pin);
    let output = port.output::<_, 9>(pin)?;
    output.set();
    Ok(output)
}
