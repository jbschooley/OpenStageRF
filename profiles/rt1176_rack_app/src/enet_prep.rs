// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the M7 prepares for the M4's Ethernet (feature `http-api`,
//! `docs/control/VISIONCB_HTTP_API.md` §7 stage B) before it releases the M4: the M7 owns clocks
//! and pads, as for LPI2C1.  The M4 then owns the ENET_1G MAC and the PHY's MDIO.
//!
//! * Clock: SYS_PLL1 (1 GHz) / 2 = 500 MHz, / 4 = 125 MHz on the ENET2 root (ENET_1G's RGMII
//!   transmit clock), as NXP's EVK ENET_1G examples (`BOARD_InitModuleClock`: `{.mux = 4,
//!   .div = 4}` on `kCLOCK_Root_Enet2`); LPCG `kCLOCK_Enet_1g` on.
//! * IOMUXC_GPR5 ENET1G_RGMII_EN (the RGMII TX clock output), TX_CLK_SEL and REF_CLK_DIR left 0,
//!   as the same examples.
//! * Pads (SoMLabs VisionCB datasheet p. 26 / VisionSOM SO-DIMM 95-129; NXP `fsl_iomuxc.h`):
//!   RGMII on GPIO_DISP_B1_00..11 (ALT1, with the input selects for the receive side and
//!   TX_CLK), MDC / MDIO on GPIO_EMC_B2_19 / _20 (ALT2), the PHY's reset on GPIO_EMC_B1_41
//!   (GPIO8_IO09, ALT10).  Pad controls are left at their reset values (logged).
//! * The KSZ9031RN's reset: low 10 ms, then high, then 1 ms before anyone talks MDIO (its data
//!   sheet: >= 10 ms low, >= 100 us before the first MDIO access).
//!
//! None of this touches a pad, clock or DMA channel the audio uses (pin map
//! `boards/rt1176/src/pinmap/visioncb.rs`: SAI/FlexIO on GPIO_DISP_B2 and GPIO_AD, the radio's
//! SDN on GPIO_DISP_B2_14).  SYS_PLL1 is unused by anything else on this image.

use crate::board::clocks::{self, lpcg, mux, root};
use crate::ral;

/// (mux register, ALT, input select register or 0, its value).
const PADS: [(u32, u32, u32, u32); 14] = [
    (0x400E_81E4, 1, 0x400E_84E0, 2), // DISP_B1_00 ENET_1G_RX_EN
    (0x400E_81E8, 1, 0x400E_84CC, 2), // DISP_B1_01 ENET_1G_RX_CLK
    (0x400E_81EC, 1, 0x400E_84D0, 2), // DISP_B1_02 ENET_1G_RX_DATA00
    (0x400E_81F0, 1, 0x400E_84D4, 2), // DISP_B1_03 ENET_1G_RX_DATA01
    (0x400E_81F4, 1, 0x400E_84D8, 2), // DISP_B1_04 ENET_1G_RX_DATA02
    (0x400E_81F8, 1, 0x400E_84DC, 2), // DISP_B1_05 ENET_1G_RX_DATA03
    (0x400E_81FC, 1, 0, 0),           // DISP_B1_06 ENET_1G_TX_DATA03
    (0x400E_8200, 1, 0, 0),           // DISP_B1_07 ENET_1G_TX_DATA02
    (0x400E_8204, 1, 0, 0),           // DISP_B1_08 ENET_1G_TX_DATA01
    (0x400E_8208, 1, 0, 0),           // DISP_B1_09 ENET_1G_TX_DATA00
    (0x400E_820C, 1, 0, 0),           // DISP_B1_10 ENET_1G_TX_EN
    (0x400E_8210, 1, 0x400E_84E8, 2), // DISP_B1_11 ENET_1G_TX_CLK_IO
    (0x400E_8104, 2, 0, 0),           // EMC_B2_19 ENET_1G_MDC
    (0x400E_8108, 2, 0x400E_84C8, 1), // EMC_B2_20 ENET_1G_MDIO
];
/// Pad control registers logged: DISP_B1_00 (RX_EN), DISP_B1_11 (TXC), EMC_B2_20 (MDIO).
const CTL_LOGGED: [u32; 3] = [0x400E_8428, 0x400E_8454, 0x400E_834C];

#[derive(defmt::Format, Clone, Copy)]
pub struct Prepared {
    pub sys_pll1_before: u32,
    pub sys_pll1_after: u32,
    pub sys_pll1_locked: bool,
    pub enet2_root: u32,
    pub gpr5: u32,
    /// IOMUXC_GPR64: GPIO_DISP_B1's compensation cell (COMPOK bit 20, supply detect).
    pub gpr64: u32,
    /// Pad controls of RX_EN, TXC, MDIO (reset values).
    pub ctl: [u32; 3],
}

/// Clocks, GPR and pads (module comment).  `delay_us` must wait at least its argument.
pub fn prepare(ccm: &ral::ccm::CCM, analog: &clocks::Analog, delay_us: &mut impl FnMut(u32)) -> Prepared {
    let (sys_pll1_before, sys_pll1_after, sys_pll1_locked) = analog.sys_pll1_div2_on(delay_us);
    clocks::set_gate(ccm, lpcg::ENET_1G, false);
    clocks::set_root(ccm, root::ENET2, mux::ENET2_SYS_PLL1_DIV2, 4);
    clocks::set_gate(ccm, lpcg::ENET_1G, true);
    // SAFETY: IOMUXC_GPR's GPR5 (ENET_1G's bits, nobody else's) and GPR64 (read)
    let gpr = unsafe { ral::iomuxc_gpr::IOMUXC_GPR::instance() };
    ral::modify_reg!(ral::iomuxc_gpr, gpr, GPR5, ENET1G_RGMII_EN: 1, ENET1G_TX_CLK_SEL: 0, ENET1G_REF_CLK_DIR: 0);
    for (mux_reg, alt, daisy, value) in PADS {
        // SAFETY: IOMUXC mux / input select registers of pads no other code uses (module comment)
        unsafe {
            core::ptr::write_volatile(mux_reg as *mut u32, alt);
            if daisy != 0 {
                core::ptr::write_volatile(daisy as *mut u32, value);
            }
        }
    }
    // SAFETY: reads of IOMUXC pad control registers
    let ctl = CTL_LOGGED.map(|r| unsafe { core::ptr::read_volatile(r as *const u32) });
    Prepared {
        sys_pll1_before,
        sys_pll1_after,
        sys_pll1_locked,
        enet2_root: clocks::root_control(ccm, root::ENET2),
        gpr5: gpr.GPR5.read(),
        gpr64: gpr.GPR64.read(),
        ctl,
    }
}

/// The PHY's reset pulse (module comment) on GPIO8_IO09 (GPIO_EMC_B1_41, ALT10 by the HAL's
/// output); the pad stays an output, high, from here on.
pub async fn phy_reset() {
    use crate::hal;
    // SAFETY: GPIO8 and the pad GPIO_EMC_B1_41: only this function uses them
    let mut gpio8 = hal::gpio::Port::new(unsafe { ral::gpio::GPIO8::instance() });
    let pad = unsafe { imxrt_iomuxc::imxrt1170::gpio_emc_b1::GPIO_EMC_B1_41::new() };
    let Ok(reset) = gpio8.output::<_, 8>(pad) else {
        defmt::error!("enet: GPIO8_IO09 (the PHY's reset) not available");
        return;
    };
    reset.clear();
    embassy_time::Timer::after_millis(10).await;
    reset.set();
    embassy_time::Timer::after_millis(1).await;
    core::mem::forget(reset);
}
