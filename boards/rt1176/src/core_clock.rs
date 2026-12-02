// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Cortex-M7's clock: the ARM PLL at 798 MHz, the core supply in overdrive and the M7's
//! forward body bias, as NXP's `BOARD_BootClockRUN_800M()` does it (MIMXRT1176 DFP 26.09.00,
//! `project_template/clock_config.c`; `CLOCK_InitArmPll()` in `drivers/fsl_clock.c`,
//! `DCDC_BootIntoDCM()` / `DCDC_SetVDD1P0BuckModeTargetVoltage()` in `fsl_dcdc.c/.h`,
//! `PMU_EnableBodyBias(kPMU_FBB_CM7)` in `fsl_pmu.c`), only the M7's part of it: the other
//! PLLs and clock roots stay as the boot ROM and this app left them.
//!
//! The operating point (IMXRT1170IEC rev. 5, Table 11 "Operating ranges"): the M7 at 800 MHz
//! needs VDD_SOC_IN 1.1-1.15 V ("overdrive"), and above 600 MHz forward body bias when the
//! FBB_DISABLE fuse is 0 (fuse word 7 bit 4; the SDK's test).  The SDK sets the DCDC's VDD1P0
//! target to 1.125 V for production parts (1.15 V only for one sample lot it names by its
//! unique ID), so this does too.  The VisionSOM's VDD_SOC_IN is taken to be the RT1176's own
//! DCDC_DIG output (the SoM brings the DCDC's 1.8 V out as VOUT-1V8; its schematic is not
//! public): an inference, not checked.
//!
//! The part: SoMLabs sell the VisionSOM-RT1176 only as "800C" (800 MHz; their ordering table),
//! the industrial MIMXRT1176CVM8A's rated clock.  The consumer DVMAA (1 GHz, 996 MHz in the
//! SDK's default `BOARD_BootClockRUN`) is not offered.  The SPEED_GRADING fuse (word 19, spsdk's
//! RT1170 fuse map) is read and logged, but its encoding is not published, so it does not
//! choose the clock.

use crate::clocks::{root, Analog};
use crate::ral;

/// The ARM PLL's loop divider and post divider for 798 MHz: Fout = 24 MHz x 133 / (2 x 2)
/// (`armPllConfig_BOARD_BootClockRUN_800M`: loopDivider 133, kCLOCK_PllPostDiv2 = 0).
pub const ARM_PLL_LOOP: u32 = 133;
/// POST_DIV_SEL 0 = divide by 2.
pub const ARM_PLL_POST_SEL: u32 = 0;
/// The M7's clock after [`raise_m7`].
pub const M7_HZ: u32 = 24_000_000 / 4 * ARM_PLL_LOOP;
const _: () = assert!(M7_HZ == 798_000_000);
/// The DCDC's VDD1P0 target in 25 mV steps from 0.6 V: 21 = 1.125 V
/// (`kDCDC_1P0BuckTarget1P125V`).
pub const VDD1P0_1P125V: u32 = 21;
/// The M7 root's mux input from the ARM PLL (`kCLOCK_M7_ClockRoot_MuxArmPllOut`).
const M7_MUX_ARM_PLL: u32 = 4;
/// The M7 root's mux input from the 24 MHz crystal oscillator (`kCLOCK_M7_ClockRoot_MuxOsc24MOut`),
/// where it waits while the PLL is set up.  (The SDK parks it on OSC_RC_48M_DIV2, which it
/// enables first; the crystal is known to run here: GPT1 counts it.)
const M7_MUX_OSC_24M: u32 = 1;
/// The longest any wait below may take before the raise gives up.
const WAIT_US: u32 = 50_000;

/// OTP fuse word `n` (OCOTP FUSEN[n], the shadow copy the ROM loaded).
pub fn fuse(n: usize) -> u32 {
    // SAFETY: a read of an OCOTP shadow register
    let o = unsafe { ral::ocotp::OCOTP::instance() };
    o.FUSEN[n].FUSE.read()
}

/// What [`raise_m7`] found and did, for the log.
#[derive(Clone, Copy, Debug, defmt::Format)]
pub struct Report {
    /// Fuse word 7 (FBB_DISABLE is bit 4), 16/17 (the unique ID the SDK tests), 18 (SI_REV in
    /// bits 27:24), 19 (SPEED_GRADING: M7 in bits 1:0, M4 in bits 3:2).
    pub fuse7: u32,
    pub fuse16: u32,
    pub fuse17: u32,
    pub fuse18: u32,
    pub fuse19: u32,
    /// DCDC CTRL0 (CONTROL_MODE is bit 31: 1 = setpoint-controlled), CTRL1 (VDD1P0 target in
    /// bits 12:8) and REG0 (STS_DC_OK bit 31) before and after.
    pub dcdc_ctrl0: u32,
    pub dcdc_ctrl1_before: u32,
    pub dcdc_ctrl1_after: u32,
    pub dcdc_reg0_after: u32,
    /// FBB turned on (FBB_DISABLE = 0), and PMU_BIAS_CTRL2 afterwards (WB_OK is bit 26).
    pub fbb: bool,
    pub bias_ctrl2: u32,
    /// ARM_PLL_CTRL before and after (STABLE bit 29), the M7 root before and after.
    pub arm_pll_before: u32,
    pub arm_pll_after: u32,
    pub m7_root_before: u32,
    pub m7_root_after: u32,
    /// Which wait timed out, if one did: 1 DCDC DC_OK, 2 FBB WB_OK, 3 ARM PLL lock.
    pub timed_out: u32,
}

/// The M7 to [`M7_HZ`]: the core supply to 1.125 V in DCM (and waits for DC_OK), FBB if the
/// fuse asks for it, the M7 parked on the 24 MHz crystal, the ARM PLL set up and locked, the M7
/// on it undivided.  `now_us` must not depend on the core clock (GPT1 here).
///
/// Refuses (returns `Err` with nothing changed) if the DCDC is setpoint-controlled
/// (CTRL0[CONTROL_MODE] = 1): then the GPC owns the voltage and a CTRL1 write would not hold.
/// Every wait has a [`WAIT_US`] deadline on `now_us` (a free-running microsecond count); on a
/// timeout it returns `Err` with the M7 back on the root the boot ROM left (the voltage and
/// FBB changes, if made, stay: both are within the 1.0-1.15 V range of every mode).
pub fn raise_m7(analog: &Analog, ccm: &ral::ccm::CCM, now_us: fn() -> u32) -> Result<Report, Report> {
    let mut delay_us = |us: u32| {
        let t = now_us();
        while now_us().wrapping_sub(t) <= us {}
    };
    // `true` once `cond` holds, `false` after WAIT_US without it
    let wait = |cond: &dyn Fn() -> bool| {
        let t = now_us();
        loop {
            if cond() {
                return true;
            }
            if now_us().wrapping_sub(t) > WAIT_US {
                return false;
            }
        }
    };
    use ral::anadig_pll::ARM_PLL_CTRL as A;
    use ral::dcdc::{CTRL1, REG0, REG1, REG2, REG3};
    // SAFETY: the DCDC's registers; only this function writes them
    let dcdc = unsafe { ral::dcdc::DCDC::instance() };
    let mut r = Report {
        fuse7: fuse(7),
        fuse16: fuse(16),
        fuse17: fuse(17),
        fuse18: fuse(18),
        fuse19: fuse(19),
        dcdc_ctrl0: dcdc.CTRL0.read(),
        dcdc_ctrl1_before: dcdc.CTRL1.read(),
        dcdc_ctrl1_after: 0,
        dcdc_reg0_after: 0,
        fbb: false,
        bias_ctrl2: 0,
        arm_pll_before: analog.pll.ARM_PLL_CTRL.read(),
        arm_pll_after: 0,
        m7_root_before: ccm.CLOCK_ROOT[root::M7].CLOCK_ROOT_CONTROL.read(),
        m7_root_after: 0,
        timed_out: 0,
    };
    if r.dcdc_ctrl0 & (1 << 31) != 0 {
        return Err(r);
    }

    // DCDC_BootIntoDCM
    dcdc.REG0.write(dcdc.REG0.read() & !(REG0::PWD_ZCD::mask | REG0::PWD_CMP_OFFSET::mask));
    dcdc.REG1.write((dcdc.REG1.read() & !REG1::RLOAD_REG_EN_LPSR::mask) | REG1::DM_CTRL::mask);
    dcdc.REG2.write((dcdc.REG2.read() & !REG2::LOOPCTRL_EN_RCSCALE::mask) | (5 << REG2::LOOPCTRL_EN_RCSCALE::offset));
    dcdc.REG3.write(
        (dcdc.REG3.read() & !(REG3::DISABLE_IDLE_SKIP::mask | REG3::DISABLE_PULSE_SKIP::mask)) | REG3::ENABLE_FF::mask,
    );
    // DCDC_SetVDD1P0BuckModeTargetVoltage(1.125 V): stepping on, the target, wait for DC_OK
    dcdc.REG3.write(dcdc.REG3.read() & !REG3::VDD1P0CTRL_DISABLE_STEP::mask);
    dcdc.CTRL1.write((dcdc.CTRL1.read() & !CTRL1::VDD1P0CTRL_TRG::mask) | (VDD1P0_1P125V << CTRL1::VDD1P0CTRL_TRG::offset));
    if !wait(&|| dcdc.REG0.read() & REG0::STS_DC_OK::mask != 0) {
        r.timed_out = 1;
        return Err(r);
    }
    r.dcdc_ctrl1_after = dcdc.CTRL1.read();
    r.dcdc_reg0_after = dcdc.REG0.read();
    // the SDK's ramp has no wait beyond DC_OK; a margin for the rail to settle before the clock
    // goes up [unverified need]
    delay_us(100);

    // FBB for the M7 (PMU_EnableBodyBias(kPMU_FBB_CM7, true)) unless FBB_DISABLE is fused
    if (r.fuse7 >> 4) & 1 == 0 {
        use ral::anadig_pmu::PMU_BIAS_CTRL2 as B2;
        let p = &analog.pmu;
        // PMU_BIAS_CTRL: WB_NW_LVL_1P8 (31:28) = 1, WB_PW_LVL_1P8 (27:24) = 1, WB_CFG_1P8 (12:0)
        // = PULL_DOWN_OPTION (bit 12) | VOLTAGE_THRESHOLD (bit 1) (fsl_pmu.c's private masks)
        let v = (p.PMU_BIAS_CTRL.read() & !(0xF000_0000 | 0x0F00_0000 | 0x1FFF)) | (1 << 28) | (1 << 24) | 0x1000 | 0x2;
        p.PMU_BIAS_CTRL.write(v);
        let v = (p.PMU_BIAS_CTRL2.read() & !B2::WB_PWR_SW_EN_1P8::mask) | (1 << B2::WB_PWR_SW_EN_1P8::offset) | B2::WB_EN::mask;
        p.PMU_BIAS_CTRL2.write(v);
        r.fbb = true;
        if !wait(&|| p.PMU_BIAS_CTRL2.read() & B2::WB_OK::mask != 0) {
            r.timed_out = 2;
            r.bias_ctrl2 = p.PMU_BIAS_CTRL2.read();
            return Err(r);
        }
        r.bias_ctrl2 = p.PMU_BIAS_CTRL2.read();
    }

    // the M7 off whatever it ran on, onto 24 MHz, while the ARM PLL is set up
    set_m7_root(ccm, M7_MUX_OSC_24M);

    // CLOCK_InitArmPll(loopDivider 133, post divider 2)
    analog.enable_pll_ldo(&mut delay_us);
    let ctrl = &analog.pll.ARM_PLL_CTRL;
    let mut reg = ctrl.read() & !A::ARM_PLL_STABLE::mask;
    if reg & (A::POWERUP::mask | A::ENABLE_CLK::mask) != 0 {
        reg &= !(A::POWERUP::mask | A::ENABLE_CLK::mask);
        reg |= A::ARM_PLL_GATE::mask;
        ctrl.write(reg);
    }
    reg &= !(A::DIV_SELECT::mask | A::POST_DIV_SEL::mask);
    reg |= (ARM_PLL_LOOP << A::DIV_SELECT::offset)
        | (ARM_PLL_POST_SEL << A::POST_DIV_SEL::offset)
        | A::ARM_PLL_GATE::mask
        | A::POWERUP::mask
        | A::HOLD_RING_OFF::mask;
    ctrl.write(reg);
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
    delay_us(30);
    reg &= !A::HOLD_RING_OFF::mask;
    ctrl.write(reg);
    if !wait(&|| ctrl.read() & A::ARM_PLL_STABLE::mask != 0) {
        r.timed_out = 3;
        r.arm_pll_after = ctrl.read();
        // back on what the ROM left
        ccm.CLOCK_ROOT[root::M7].CLOCK_ROOT_CONTROL.write(r.m7_root_before);
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
        r.m7_root_after = ccm.CLOCK_ROOT[root::M7].CLOCK_ROOT_CONTROL.read();
        return Err(r);
    }
    reg |= A::ENABLE_CLK::mask;
    reg &= !A::ARM_PLL_GATE::mask;
    ctrl.write(reg);
    r.arm_pll_after = ctrl.read();

    set_m7_root(ccm, M7_MUX_ARM_PLL);
    r.m7_root_after = ccm.CLOCK_ROOT[root::M7].CLOCK_ROOT_CONTROL.read();
    Ok(r)
}

/// The M7 root on mux input `mux`, undivided (`CLOCK_SetRootClock`: one write, DSB, ISB).
fn set_m7_root(ccm: &ral::ccm::CCM, mux: u32) {
    ccm.CLOCK_ROOT[root::M7].CLOCK_ROOT_CONTROL.write(mux << 8);
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
}
