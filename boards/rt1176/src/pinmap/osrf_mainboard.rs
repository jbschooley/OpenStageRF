// SPDX-License-Identifier: AGPL-3.0-or-later
//! Our half-rack mainboard with our CPU module (or a VisionSOM) in its SO-DIMM socket: the pads
//! for the rear-slot audio, the I2C buses and the two radios, as types and constants.  From
//! OpenStageRF-Hardware `design_review_package/CONTRACTS.md` sections 0, 1 and 4.1 and
//! `tools/imxrt1176_pins.py` (pad -> ALT, verified there against the reference manual's muxing
//! table).  No firmware drives this map yet; the board does not exist yet.  UNTESTED.
//!
//! | Role | SO-DIMM pin | Pad | Function |
//! |---|---|---|---|
//! | slot B MCLK | 60 | GPIO_DISP_B2_03 | SAI1_MCLK (**input**: from the CS2500 through gate U19) |
//! | slot B BCLK | 68 | GPIO_DISP_B2_05 | SAI1_RX_BCLK |
//! | slot B FCLK | 66 | GPIO_DISP_B2_04 | SAI1_RX_SYNC |
//! | slot B IN0 / OUT0 | 62 / 64 | GPIO_DISP_B2_06 / _07 | SAI1_RX_DATA00 / TX_DATA00 |
//! | slot B IN1 / OUT1 | 110 / 106 | GPIO_DISP_B2_00 / _02 | SAI1_RX_DATA01 / TX_DATA01 (strap pads) |
//! | slot B MCLK gate | 100 | GPIO_AD_14 | GPIO9_IO13 (U19 enable, 100k pull-down) |
//! | slot A MCLK | 139 | GPIO_LPSR_05 | SAI4_MCLK (input from the generator through U24) |
//! | slot A BCLK / FCLK | 150 / 151 | GPIO_LPSR_07 / _08 | SAI4_RX_BCLK / RX_SYNC |
//! | slot A IN0 / OUT0 | 152 / 149 | GPIO_LPSR_06 / _09 | SAI4_RX_DATA / TX_DATA |
//! | slot A IN1 / OUT1 | 154 / 156 | GPIO_EMC_B2_07 / _08 | SAI2_RX_DATA / TX_DATA (our module only) |
//! | slot A BCLK / FCLK to SAI2 | module | GPIO_EMC_B2_06 / _05 | SAI2_RX_BCLK / RX_SYNC |
//! | slot A IN2 / OUT2 | 165 / 166 | GPIO_EMC_B2_13 / _14 | SAI3_RX_DATA / TX_DATA (our module only) |
//! | slot A BCLK / FCLK to SAI3 | module | GPIO_EMC_B2_12 / _11 | SAI3_RX_BCLK / RX_SYNC |
//! | slot A MCLK gate | 145 | GPIO_LPSR_00 | GPIO12_IO00 (U24 enable, 10k pull-down) |
//! | I2C (slots, radio cards, CS2500 0x4F, TCA9546A 0x70) | 86 / 88 | GPIO_AD_32 / _33 | LPI2C1 SCL / SDA |
//! | I2C switch reset | 143 | GPIO_LPSR_01 | GPIO12_IO01 (10k pull-down) |
//! | front-panel I2C | 82 / 84 | GPIO_AD_18 / _19 | LPI2C2 SCL / SDA |
//! | radio A SCK / MISO / MOSI / nSEL | 124 / 120 / 122 / 118 | GPIO_DISP_B2_12 / _13 / _14 / _15 | LPSPI4 SCK / SDI / SDO / PCS0 |
//! | radio A DATA / DCLK | 94 / 92 | GPIO_AD_04 / _05 | FlexIO2 D04 / D05 |
//! | radio A nIRQ / SDN | 98 / 96 | GPIO_AD_02 / _03 | GPIO9_IO01 / IO02 |
//! | radio B SCK / nSEL / MOSI / MISO | 35 / 33 / 29 / 31 | GPIO_AD_24 / _25 / _26 / _27 | LPSPI2 SCK / PCS0 / SDO / SDI |
//! | radio B DATA / DCLK | 30 / 28 | GPIO_AD_30 / _31 | FlexIO2 D30 / D31 |
//! | radio B nIRQ / SDN | 34 / 32 | GPIO_AD_28 / _29 | GPIO9_IO27 / IO28 |
//! | radio nBOOT (both slots) | 141 | GPIO_LPSR_04 | GPIO12_IO04 |
//!
//! Each SAI runs TX synchronous to RX, so only the RX_BCLK/RX_SYNC pads carry the clocks
//! (tools/imxrt1176_pins.py).  On this board MCLK comes from the CS2500 clock generator into the
//! SAI MCLK pads, so IOMUXC_GPR's SAI1_MCLK_DIR must stay 0 (input), unlike on the VisionCB
//! carrier where SAI1 drives the codec's MCLK.  Whether SAI4's MCLK direction and DMA requests
//! sit on the LPSR side (IOMUXC_LPSR_GPR, DMAMUX_LPSR) is open (tools/imxrt1176_pins.py,
//! bring-up checklist item 3).

use crate::iomuxc::imxrt1170::{gpio_ad, gpio_disp_b2, gpio_emc_b2, gpio_lpsr};
use crate::pads::sig::*;

// slot B, SAI1
pub type SlotBMclk = gpio_disp_b2::GPIO_DISP_B2_03;
pub type SlotBBclk = gpio_disp_b2::GPIO_DISP_B2_05;
pub type SlotBFclk = gpio_disp_b2::GPIO_DISP_B2_04;
pub type SlotBIn0 = gpio_disp_b2::GPIO_DISP_B2_06;
pub type SlotBOut0 = gpio_disp_b2::GPIO_DISP_B2_07;
pub type SlotBIn1 = gpio_disp_b2::GPIO_DISP_B2_00;
pub type SlotBOut1 = gpio_disp_b2::GPIO_DISP_B2_02;
pub type SlotBMclkEn = gpio_ad::GPIO_AD_14;
// slot A, SAI4 (lane 0), SAI2 (lane 1), SAI3 (lane 2)
pub type SlotAMclk = gpio_lpsr::GPIO_LPSR_05;
pub type SlotABclk = gpio_lpsr::GPIO_LPSR_07;
pub type SlotAFclk = gpio_lpsr::GPIO_LPSR_08;
pub type SlotAIn0 = gpio_lpsr::GPIO_LPSR_06;
pub type SlotAOut0 = gpio_lpsr::GPIO_LPSR_09;
pub type SlotAIn1 = gpio_emc_b2::GPIO_EMC_B2_07;
pub type SlotAOut1 = gpio_emc_b2::GPIO_EMC_B2_08;
pub type SlotABclkSai2 = gpio_emc_b2::GPIO_EMC_B2_06;
pub type SlotAFclkSai2 = gpio_emc_b2::GPIO_EMC_B2_05;
pub type SlotAIn2 = gpio_emc_b2::GPIO_EMC_B2_13;
pub type SlotAOut2 = gpio_emc_b2::GPIO_EMC_B2_14;
pub type SlotABclkSai3 = gpio_emc_b2::GPIO_EMC_B2_12;
pub type SlotAFclkSai3 = gpio_emc_b2::GPIO_EMC_B2_11;
pub type SlotAMclkEn = gpio_lpsr::GPIO_LPSR_00;
// I2C
pub type BusI2cScl = gpio_ad::GPIO_AD_32;
pub type BusI2cSda = gpio_ad::GPIO_AD_33;
pub type I2cSwNReset = gpio_lpsr::GPIO_LPSR_01;
pub type FpI2cScl = gpio_ad::GPIO_AD_18;
pub type FpI2cSda = gpio_ad::GPIO_AD_19;
// radio A
pub type RadioASck = gpio_disp_b2::GPIO_DISP_B2_12;
pub type RadioAMiso = gpio_disp_b2::GPIO_DISP_B2_13;
pub type RadioAMosi = gpio_disp_b2::GPIO_DISP_B2_14;
pub type RadioANsel = gpio_disp_b2::GPIO_DISP_B2_15;
pub type RadioAData = gpio_ad::GPIO_AD_04;
pub type RadioADclk = gpio_ad::GPIO_AD_05;
pub type RadioANirq = gpio_ad::GPIO_AD_02;
pub type RadioASdn = gpio_ad::GPIO_AD_03;
// radio B
pub type RadioBSck = gpio_ad::GPIO_AD_24;
pub type RadioBNsel = gpio_ad::GPIO_AD_25;
pub type RadioBMosi = gpio_ad::GPIO_AD_26;
pub type RadioBMiso = gpio_ad::GPIO_AD_27;
pub type RadioBData = gpio_ad::GPIO_AD_30;
pub type RadioBDclk = gpio_ad::GPIO_AD_31;
pub type RadioBNirq = gpio_ad::GPIO_AD_28;
pub type RadioBSdn = gpio_ad::GPIO_AD_29;
pub type RadioNBoot = gpio_lpsr::GPIO_LPSR_04;

/// Peripheral instances (CONTRACTS.md section 0).
pub const SLOT_B_SAI: u8 = 1;
pub const SLOT_A_SAI: u8 = 4;
pub const SLOT_A_LANE1_SAI: u8 = 2;
pub const SLOT_A_LANE2_SAI: u8 = 3;
pub const I2C: u8 = 1;
pub const FP_I2C: u8 = 2;
pub const RADIO_A_LPSPI: u8 = 4;
pub const RADIO_B_LPSPI: u8 = 2;
/// Both radios' bit ports are on FlexIO2.
pub const RADIO_FLEXIO: u8 = 2;
/// GPIO ports the control lines are driven on: GPIO_AD_00..31 on GPIO9, GPIO_LPSR on GPIO12.
pub const AD_PORT: u8 = 9;
pub const LPSR_PORT: u8 = 12;

/// Every role's pad can do its job (see the module table).
#[allow(dead_code)]
fn checks() {
    use super::{flexio, gpio, signal};
    // slot B
    signal::<SaiMclk<SLOT_B_SAI>, SlotBMclk>();
    signal::<SaiRxBclk<SLOT_B_SAI>, SlotBBclk>();
    signal::<SaiRxSync<SLOT_B_SAI>, SlotBFclk>();
    signal::<SaiRxData<SLOT_B_SAI, 0>, SlotBIn0>();
    signal::<SaiTxData<SLOT_B_SAI, 0>, SlotBOut0>();
    signal::<SaiRxData<SLOT_B_SAI, 1>, SlotBIn1>();
    signal::<SaiTxData<SLOT_B_SAI, 1>, SlotBOut1>();
    gpio::<SlotBMclkEn, AD_PORT>();
    // slot A
    signal::<SaiMclk<SLOT_A_SAI>, SlotAMclk>();
    signal::<SaiRxBclk<SLOT_A_SAI>, SlotABclk>();
    signal::<SaiRxSync<SLOT_A_SAI>, SlotAFclk>();
    signal::<SaiRxData<SLOT_A_SAI, 0>, SlotAIn0>();
    signal::<SaiTxData<SLOT_A_SAI, 0>, SlotAOut0>();
    signal::<SaiRxData<SLOT_A_LANE1_SAI, 0>, SlotAIn1>();
    signal::<SaiTxData<SLOT_A_LANE1_SAI, 0>, SlotAOut1>();
    signal::<SaiRxBclk<SLOT_A_LANE1_SAI>, SlotABclkSai2>();
    signal::<SaiRxSync<SLOT_A_LANE1_SAI>, SlotAFclkSai2>();
    signal::<SaiRxData<SLOT_A_LANE2_SAI, 0>, SlotAIn2>();
    signal::<SaiTxData<SLOT_A_LANE2_SAI, 0>, SlotAOut2>();
    signal::<SaiRxBclk<SLOT_A_LANE2_SAI>, SlotABclkSai3>();
    signal::<SaiRxSync<SLOT_A_LANE2_SAI>, SlotAFclkSai3>();
    gpio::<SlotAMclkEn, LPSR_PORT>();
    // I2C
    signal::<I2cScl<I2C>, BusI2cScl>();
    signal::<I2cSda<I2C>, BusI2cSda>();
    signal::<I2cScl<FP_I2C>, FpI2cScl>();
    signal::<I2cSda<FP_I2C>, FpI2cSda>();
    gpio::<I2cSwNReset, LPSR_PORT>();
    // radio A
    signal::<SpiSck<RADIO_A_LPSPI>, RadioASck>();
    signal::<SpiSdi<RADIO_A_LPSPI>, RadioAMiso>();
    signal::<SpiSdo<RADIO_A_LPSPI>, RadioAMosi>();
    signal::<SpiPcs0<RADIO_A_LPSPI>, RadioANsel>();
    flexio::<RadioAData, RADIO_FLEXIO>();
    flexio::<RadioADclk, RADIO_FLEXIO>();
    gpio::<RadioANirq, AD_PORT>();
    gpio::<RadioASdn, AD_PORT>();
    // radio B
    signal::<SpiSck<RADIO_B_LPSPI>, RadioBSck>();
    signal::<SpiPcs0<RADIO_B_LPSPI>, RadioBNsel>();
    signal::<SpiSdo<RADIO_B_LPSPI>, RadioBMosi>();
    signal::<SpiSdi<RADIO_B_LPSPI>, RadioBMiso>();
    flexio::<RadioBData, RADIO_FLEXIO>();
    flexio::<RadioBDclk, RADIO_FLEXIO>();
    gpio::<RadioBNirq, AD_PORT>();
    gpio::<RadioBSdn, AD_PORT>();
    gpio::<RadioNBoot, LPSR_PORT>();
}
