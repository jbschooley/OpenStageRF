// SPDX-License-Identifier: AGPL-3.0-or-later
//! Which pad carries which peripheral signal on the i.MX RT1176, for the pads the two pin maps
//! use.
//!
//! Source: NXP MCUXpresso SDK, `devices/MIMXRT1176/drivers/fsl_iomuxc.h` (mcux-sdk `main`,
//! fetched 2026-10-13).  Each `pad_fn!` line below is one of that header's
//! `IOMUXC_<PAD>_<SIGNAL> muxRegister, muxMode, inputRegister, inputDaisy, configRegister`
//! macros, transcribed.  The mux and config register addresses are checked at compile time
//! against `imxrt-iomuxc`'s pad type (a pad type is `Pad<MUX, PAD>`; the `const _` in the macro
//! only compiles when the two agree), so a typo in a pad name or an address fails the build.
//! The ALT numbers also agree with OpenStageRF-Hardware `tools/imxrt1176_pins.py` (taken from
//! the reference manual's muxing table).
//!
//! One entry is not in `fsl_iomuxc.h`: GPIO_DISP_B2_00 as SAI1 RX_DATA01 (the header names that
//! pad's ALT4 only as TX_DATA03).  `tools/imxrt1176_pins.py` read it from the reference manual
//! (p.404, the SW_MUX_CTL_PAD_GPIO_DISP_B2_00 description): the pad is one of TX_DATA3/RX_DATA1,
//! which the SAI's enabled channels decide.  Unverified on hardware.

use crate::iomuxc::imxrt1170::{gpio_ad::*, gpio_disp_b2::*, gpio_emc_b2::*, gpio_lpsr::*};
use crate::iomuxc::{Iomuxc, Pad};

/// Peripheral signals; `N` is the instance (SAI1 = 1), `L` a data line.
pub mod sig {
    pub struct SaiMclk<const N: u8>;
    pub struct SaiRxBclk<const N: u8>;
    pub struct SaiRxSync<const N: u8>;
    pub struct SaiRxData<const N: u8, const L: u8>;
    pub struct SaiTxData<const N: u8, const L: u8>;
    pub struct I2cScl<const N: u8>;
    pub struct I2cSda<const N: u8>;
    pub struct UartTx<const N: u8>;
    pub struct UartRx<const N: u8>;
    pub struct SpiSck<const N: u8>;
    pub struct SpiSdo<const N: u8>;
    pub struct SpiSdi<const N: u8>;
    pub struct SpiPcs0<const N: u8>;
}

/// A pad that can carry signal `S`: its ALT mode and input select ([`Daisy`]).
pub trait PadFn<S>: Iomuxc {
    const ALT: u32;
    const DAISY: Option<Daisy>;
}

/// An input select ("daisy") register and the value that routes this pad to the peripheral.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Daisy {
    pub reg: u32,
    pub value: u32,
}

macro_rules! pad_fn {
    ($pad:ident, $sig:ty, mux $mux:literal, alt $alt:literal, daisy $daisy:expr, ctl $ctl:literal) => {
        const _: fn($pad) -> Pad<$mux, $ctl> = |p| p;
        impl PadFn<$sig> for $pad {
            const ALT: u32 = $alt;
            const DAISY: Option<Daisy> = $daisy;
        }
    };
}

const fn d(reg: u32, value: u32) -> Option<Daisy> {
    Some(Daisy { reg, value })
}

use sig::*;

// --- SAI1 on GPIO_DISP_B2 (VisionSOM pins 60-68; the mainboard's slot B) ---
pad_fn!(GPIO_DISP_B2_03, SaiMclk<1>,       mux 0x400E_8220, alt 4, daisy d(0x400E_866C, 1), ctl 0x400E_8464);
pad_fn!(GPIO_DISP_B2_04, SaiRxSync<1>,     mux 0x400E_8224, alt 4, daisy d(0x400E_8678, 1), ctl 0x400E_8468);
pad_fn!(GPIO_DISP_B2_05, SaiRxBclk<1>,     mux 0x400E_8228, alt 4, daisy d(0x400E_8670, 1), ctl 0x400E_846C);
pad_fn!(GPIO_DISP_B2_06, SaiRxData<1, 0>,  mux 0x400E_822C, alt 4, daisy d(0x400E_8674, 1), ctl 0x400E_8470);
pad_fn!(GPIO_DISP_B2_07, SaiTxData<1, 0>,  mux 0x400E_8230, alt 4, daisy None,              ctl 0x400E_8474);
pad_fn!(GPIO_DISP_B2_02, SaiTxData<1, 1>,  mux 0x400E_821C, alt 4, daisy None,              ctl 0x400E_8460);
pad_fn!(GPIO_DISP_B2_00, SaiTxData<1, 3>,  mux 0x400E_8214, alt 4, daisy None,              ctl 0x400E_8458);
// not in fsl_iomuxc.h (see the module comment): the same ALT4 as RX_DATA01
pad_fn!(GPIO_DISP_B2_00, SaiRxData<1, 1>,  mux 0x400E_8214, alt 4, daisy None,              ctl 0x400E_8458);

// --- SAI4 on GPIO_LPSR (VisionSOM pins 139, 149-152; the mainboard's slot A lane 0) ---
pad_fn!(GPIO_LPSR_05, SaiMclk<4>,          mux 0x40C0_8014, alt 2, daisy d(0x40C0_80C8, 1), ctl 0x40C0_8054);
pad_fn!(GPIO_LPSR_06, SaiRxData<4, 0>,     mux 0x40C0_8018, alt 2, daisy d(0x40C0_80D0, 0), ctl 0x40C0_8058);
pad_fn!(GPIO_LPSR_07, SaiRxBclk<4>,        mux 0x40C0_801C, alt 2, daisy d(0x40C0_80CC, 0), ctl 0x40C0_805C);
pad_fn!(GPIO_LPSR_08, SaiRxSync<4>,        mux 0x40C0_8020, alt 2, daisy d(0x40C0_80D4, 0), ctl 0x40C0_8060);
pad_fn!(GPIO_LPSR_09, SaiTxData<4, 0>,     mux 0x40C0_8024, alt 7, daisy None,              ctl 0x40C0_8064);

// --- SAI2 / SAI3 on GPIO_EMC_B2 (our module only: SO-DIMM pins the VisionSOM leaves NC) ---
pad_fn!(GPIO_EMC_B2_05, SaiRxSync<2>,      mux 0x400E_80CC, alt 2, daisy None,              ctl 0x400E_8310);
pad_fn!(GPIO_EMC_B2_06, SaiRxBclk<2>,      mux 0x400E_80D0, alt 2, daisy None,              ctl 0x400E_8314);
pad_fn!(GPIO_EMC_B2_07, SaiRxData<2, 0>,   mux 0x400E_80D4, alt 2, daisy None,              ctl 0x400E_8318);
pad_fn!(GPIO_EMC_B2_08, SaiTxData<2, 0>,   mux 0x400E_80D8, alt 2, daisy None,              ctl 0x400E_831C);
pad_fn!(GPIO_EMC_B2_11, SaiRxSync<3>,      mux 0x400E_80E4, alt 3, daisy None,              ctl 0x400E_8328);
pad_fn!(GPIO_EMC_B2_12, SaiRxBclk<3>,      mux 0x400E_80E8, alt 3, daisy None,              ctl 0x400E_832C);
pad_fn!(GPIO_EMC_B2_13, SaiRxData<3, 0>,   mux 0x400E_80EC, alt 3, daisy None,              ctl 0x400E_8330);
pad_fn!(GPIO_EMC_B2_14, SaiTxData<3, 0>,   mux 0x400E_80F0, alt 3, daisy None,              ctl 0x400E_8334);

// --- LPI2C ---
// LPI2C5 on LPSR_08/09 (VisionSOM pins 151/149: the carrier's codec bus)
pad_fn!(GPIO_LPSR_09, I2cScl<5>,           mux 0x40C0_8024, alt 6, daisy d(0x40C0_8084, 1), ctl 0x40C0_8064);
pad_fn!(GPIO_LPSR_08, I2cSda<5>,           mux 0x40C0_8020, alt 6, daisy d(0x40C0_8088, 1), ctl 0x40C0_8060);
// LPI2C1 on AD_32/33 (pins 86/88), LPI2C2 on AD_18/19 (pins 82/84)
pad_fn!(GPIO_AD_32, I2cScl<1>,             mux 0x400E_818C, alt 0, daisy d(0x400E_85AC, 1), ctl 0x400E_83D0);
pad_fn!(GPIO_AD_33, I2cSda<1>,             mux 0x400E_8190, alt 0, daisy d(0x400E_85B0, 1), ctl 0x400E_83D4);
pad_fn!(GPIO_AD_18, I2cScl<2>,             mux 0x400E_8154, alt 9, daisy d(0x400E_85B4, 1), ctl 0x400E_8398);
pad_fn!(GPIO_AD_19, I2cSda<2>,             mux 0x400E_8158, alt 9, daisy d(0x400E_85B8, 1), ctl 0x400E_839C);
// LPI2C4 on DISP_B2_12/13 (the carrier's SPI4 pads J802-1/3: the rack's ADC 1)
pad_fn!(GPIO_DISP_B2_12, I2cScl<4>,        mux 0x400E_8244, alt 6, daisy d(0x400E_85C4, 1), ctl 0x400E_8488);
pad_fn!(GPIO_DISP_B2_13, I2cSda<4>,        mux 0x400E_8248, alt 6, daisy d(0x400E_85C8, 1), ctl 0x400E_848C);

// --- LPUART2 on DISP_B2_10/11 (pins 18/16: the carrier's console, through J903) ---
pad_fn!(GPIO_DISP_B2_10, UartTx<2>,        mux 0x400E_823C, alt 2, daisy None,              ctl 0x400E_8480);
pad_fn!(GPIO_DISP_B2_11, UartRx<2>,        mux 0x400E_8240, alt 2, daisy None,              ctl 0x400E_8484);

// --- LPSPI2 on AD_24..27 (radio B), LPSPI4 on DISP_B2_12..15 (radio A) ---
pad_fn!(GPIO_AD_24, SpiSck<2>,             mux 0x400E_816C, alt 1, daisy d(0x400E_85E4, 0), ctl 0x400E_83B0);
pad_fn!(GPIO_AD_25, SpiPcs0<2>,            mux 0x400E_8170, alt 1, daisy d(0x400E_85DC, 0), ctl 0x400E_83B4);
pad_fn!(GPIO_AD_26, SpiSdo<2>,             mux 0x400E_8174, alt 1, daisy d(0x400E_85EC, 0), ctl 0x400E_83B8);
pad_fn!(GPIO_AD_27, SpiSdi<2>,             mux 0x400E_8178, alt 1, daisy d(0x400E_85E8, 0), ctl 0x400E_83BC);
pad_fn!(GPIO_DISP_B2_12, SpiSck<4>,        mux 0x400E_8244, alt 9, daisy d(0x400E_8610, 1), ctl 0x400E_8488);
pad_fn!(GPIO_DISP_B2_13, SpiSdi<4>,        mux 0x400E_8248, alt 9, daisy d(0x400E_8614, 1), ctl 0x400E_848C);
pad_fn!(GPIO_DISP_B2_14, SpiSdo<4>,        mux 0x400E_824C, alt 9, daisy d(0x400E_8618, 1), ctl 0x400E_8490);
pad_fn!(GPIO_DISP_B2_15, SpiPcs0<4>,       mux 0x400E_8250, alt 9, daisy d(0x400E_860C, 1), ctl 0x400E_8494);

/// Route `pad` to signal `S`: its ALT mode, SION (so the peripheral sees the pad's input, as
/// imxrt-iomuxc's own `prepare()` functions do), and its input select.
pub fn mux<S, P: PadFn<S>>(pad: &mut P) {
    crate::iomuxc::alternate(pad, P::ALT);
    crate::iomuxc::set_sion(pad);
    if let Some(daisy) = P::DAISY {
        // SAFETY: an IOMUXC SELECT_INPUT register address from NXP's header; the caller owns the
        // pad, and with it the input select that names it
        unsafe { core::ptr::write_volatile(daisy.reg as *mut u32, daisy.value) };
    }
}

/// Pad control register fields of the GPIO_AD, GPIO_DISP_B2 and GPIO_LPSR banks (imxrt-ral's
/// `SW_PAD_CTL_PAD_GPIO_AD_*`, `_DISP_B2_*`, `_LPSR_*`).  The other banks differ (GPIO_EMC_B2:
/// PDRV bit 1, PULL bits 3:2), so check the bank before using these.
pub mod ctl {
    pub const SRE_FAST: u32 = 1 << 0;
    pub const DSE_HIGH: u32 = 1 << 1;
    pub const PUE: u32 = 1 << 2;
    /// with [`PUE`]: pull up (0 = pull down)
    pub const PUS_UP: u32 = 1 << 3;
    /// open drain, GPIO_AD / GPIO_DISP_B2
    pub const ODE: u32 = 1 << 4;
    /// open drain, GPIO_LPSR
    pub const ODE_LPSR: u32 = 1 << 5;
}

/// A pad's mux and pad-control register addresses, from its type: for code that must touch a
/// pad without owning it (the rack's radio-off path runs from the panic and fault handlers).
pub trait PadAddr {
    const MUX: u32;
    const CTL: u32;
}

impl<const MUX: u32, const CTL: u32> PadAddr for Pad<MUX, CTL> {
    const MUX: u32 = MUX;
    const CTL: u32 = CTL;
}

/// Write a pad's control register (drive, slew, pulls, open drain; [`ctl`]).
pub fn set_ctl<P: Iomuxc>(pad: &mut P, value: u32) {
    // SAFETY: the pad's own control register (imxrt-iomuxc's address); the caller owns the pad
    unsafe { core::ptr::write_volatile(pad.pad(), value) };
}
