// SPDX-License-Identifier: AGPL-3.0-or-later
//! Clock roots, LPCG clock gates and the audio PLL of the i.MX RT1176, by register.
//!
//! imxrt-hal 0.6's 1170 CCM support is the clock gates and the clock outputs; nothing sets a
//! clock root or a PLL.  The numbers below are from NXP's MCUXpresso SDK for the MIMXRT1176
//! (`drivers/fsl_clock.h`: `clock_root_t`, the per-root `clock_root_mux_source_t` lists and
//! `clock_lpcg_t`), and the audio PLL sequence is `CLOCK_InitAudioPll()` in `fsl_clock.c` with
//! its helpers in `fsl_anatop_ai.c` and `PMU_StaticEnablePllLdo()` in `fsl_pmu.c` (mcux-sdk
//! `main`, fetched 2026-10-13), redone against imxrt-ral's register blocks.  Untested on
//! hardware.

use crate::ral;

/// Clock root indices (`clock_root_t`).
pub mod root {
    pub const M7: usize = 0;
    pub const BUS: usize = 2;
    pub const BUS_LPSR: usize = 3;
    pub const FLEXIO2: usize = 13;
    pub const GPT1: usize = 14;
    pub const LPUART2: usize = 26;
    pub const LPI2C1: usize = 37;
    pub const LPI2C4: usize = 40;
    pub const LPI2C5: usize = 41;
    pub const LPSPI2: usize = 44;
    /// ENET_1G's root (`kCLOCK_Root_Enet2`): its RGMII transmit clock.
    pub const ENET2: usize = 52;
    pub const SAI1: usize = 64;
}

/// Mux inputs (`kCLOCK_<ROOT>_ClockRoot_Mux*`): the 24 MHz crystal oscillator is input 1 of
/// every root used here; the audio PLL is input 4 of SAI1's.
pub mod mux {
    pub const OSC_24M: u32 = 1;
    pub const SAI1_AUDIO_PLL: u32 = 4;
    /// SYS_PLL3 / 2 (240 MHz) on FlexIO2's root (`kCLOCK_FLEXIO2_ClockRoot_MuxSysPll3Div2`); its
    /// root has no audio-PLL input (`crate::flexio`).
    pub const FLEXIO2_SYS_PLL3_DIV2: u32 = 4;
    /// SYS_PLL2 PFD3 on FlexIO2's root (`kCLOCK_FLEXIO2_ClockRoot_MuxSysPll2Pfd3`): retunable,
    /// so BCK can sit within 81 ppm of 3.072 MHz (`crate::flexio::clock`).
    pub const FLEXIO2_SYS_PLL2_PFD3: u32 = 7;
    /// SYS_PLL1 / 2 (500 MHz) on the ENET2 root (`kCLOCK_ENET2_ClockRoot_MuxSysPll1Div2`); NXP's
    /// EVK ENET_1G examples take 125 MHz from it with a divider of 4.
    pub const ENET2_SYS_PLL1_DIV2: u32 = 4;
}

/// LPCG indices (`clock_lpcg_t`).
pub mod lpcg {
    pub const WDOG3: usize = 16;
    pub const EDMA: usize = 22;
    pub const IOMUXC: usize = 49;
    pub const IOMUXC_LPSR: usize = 50;
    pub const GPIO: usize = 51;
    pub const FLEXIO2: usize = 54;
    pub const GPT1: usize = 64;
    pub const LPUART2: usize = 87;
    pub const LPI2C1: usize = 98;
    pub const LPI2C4: usize = 101;
    pub const LPI2C5: usize = 102;
    pub const LPSPI2: usize = 105;
    /// `kCLOCK_Enet_1g`.
    pub const ENET_1G: usize = 113;
    pub const USB: usize = 115;
    pub const SAI1: usize = 123;
}

/// The crystal oscillator's frequency.
pub const OSC_HZ: u32 = 24_000_000;

/// Set clock root `idx` to mux input `mux`, divided by `div` (1..=256).
pub fn set_root(ccm: &ral::ccm::CCM, idx: usize, mux: u32, div: u32) {
    assert!((1..=256).contains(&div) && mux < 8);
    ccm.CLOCK_ROOT[idx]
        .CLOCK_ROOT_CONTROL
        .write((mux << 8) | (div - 1));
}

/// The raw CLOCK_ROOT_CONTROL of root `idx` (mux in bits 10:8, divider - 1 in bits 7:0, OFF in
/// bit 24): for the boot log, to see what the ROM left.
pub fn root_control(ccm: &ral::ccm::CCM, idx: usize) -> u32 {
    ccm.CLOCK_ROOT[idx].CLOCK_ROOT_CONTROL.read()
}

/// Turn LPCG `idx` on or off (its DIRECT register at CCM + 0x6000 + 0x20 x idx, bit 0; the same
/// formula imxrt-hal's 11xx `clock_gate` uses).
pub fn set_gate(ccm: &ral::ccm::CCM, idx: usize, on: bool) {
    let base: *const ral::ccm::RegisterBlock = &**ccm;
    // SAFETY: the LPCG DIRECT register of gate `idx` inside the CCM's register block
    unsafe {
        let r = (base as *const u8).add(0x6000 + idx * 0x20) as *mut u32;
        let v = core::ptr::read_volatile(r);
        core::ptr::write_volatile(r, (v & !1) | on as u32);
    }
}

/// An audio PLL setting: Fout = 24 MHz x (`div` + `num` / `denom`) / 2^`post` (the SDK's
/// formula; `div` 27..=54, `post` 0..=5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioPll {
    pub div: u32,
    pub num: u32,
    pub denom: u32,
    pub post: u32,
}

impl AudioPll {
    /// 24 MHz x (32 + 96/125) / 2 = 393.216 MHz = 32 x 12.288 MHz: SAI1's root divided by 32 is
    /// 256 x 48 kHz exactly.  (NXP's EVK SAI example uses 30 + 2/1 -> 384 MHz with a /32 for
    /// its own codec; this is the same PLL with a fraction chosen for an exact 48 kHz.)
    pub const MHZ_393_216: AudioPll = AudioPll {
        div: 32,
        num: 96,
        denom: 125,
        post: 1,
    };

    pub const fn hz(&self) -> u64 {
        ((OSC_HZ as u64 * (self.div as u64 * self.denom as u64 + self.num as u64))
            / self.denom as u64)
            >> self.post
    }
}

const _: () = assert!(AudioPll::MHZ_393_216.hz() == 393_216_000);
const _: () = assert!(AudioPll::MHZ_393_216.hz() / 32 == 256 * 48_000);

// The analog interface ("AI") registers of the audio PLL and the PLL LDO (fsl_anatop_ai.h).
const AI_CTRL0: u32 = 0x00;
const AI_CTRL0_SET: u32 = 0x04;
const AI_CTRL0_CLR: u32 = 0x08;
const AI_CTRL2: u32 = 0x20;
const AI_CTRL3: u32 = 0x30;
const AI_CTRL0_HOLD_RING_OFF: u32 = 0x2000;
const AI_CTRL0_POWER_UP: u32 = 0x4000;
const AI_CTRL0_ENABLE: u32 = 0x8000;
const AI_CTRL0_BYPASS: u32 = 0x1_0000;
const AI_CTRL0_PLL_REG_EN: u32 = 0x40_0000;
const AI_PHY_LDO_CTRL0: u32 = 0x00;
const AI_PHY_LDO_CTRL0_LINREG_EN: u32 = 0x1;
const AI_PHY_LDO_CTRL0_LIMIT_EN: u32 = 0x4;
const AI_PHY_LDO_CTRL0_OUTPUT_TRG_0X10: u32 = 0x10 << 4;

/// The analog register blocks the audio PLL bring-up touches.
pub struct Analog {
    pub misc: ral::anadig_misc::ANADIG_MISC,
    pub pll: ral::anadig_pll::ANADIG_PLL,
    pub pmu: ral::anadig_pmu::ANADIG_PMU,
}

impl Analog {
    /// A write through the audio PLL's AI port (`ANATOP_AI_Access`, kAI_Itf_Audio): address,
    /// data, toggle, wait for the done bit to follow.
    fn audio_write(&self, addr: u32, data: u32) {
        use ral::anadig_misc::VDDSOC2PLL_AI_CTRL_AUDIO as C;
        let m = &self.misc;
        let done = m.VDDSOC2PLL_AI_CTRL_AUDIO.read() & C::VDDSOC2PLL_AITOGGLE_DONE_AUDIO::mask;
        let v = m.VDDSOC2PLL_AI_CTRL_AUDIO.read() & !C::VDDSOC2PLL_AIRWB_AUDIO::mask;
        m.VDDSOC2PLL_AI_CTRL_AUDIO.write(v);
        let v = (m.VDDSOC2PLL_AI_CTRL_AUDIO.read() & !C::VDDSOC2PLL_AI_ADDR_AUDIO::mask)
            | (addr & C::VDDSOC2PLL_AI_ADDR_AUDIO::mask);
        m.VDDSOC2PLL_AI_CTRL_AUDIO.write(v);
        m.VDDSOC2PLL_AI_WDATA_AUDIO.write(data);
        m.VDDSOC2PLL_AI_CTRL_AUDIO
            .write(m.VDDSOC2PLL_AI_CTRL_AUDIO.read() ^ C::VDDSOC2PLL_AITOGGLE_AUDIO::mask);
        while m.VDDSOC2PLL_AI_CTRL_AUDIO.read() & C::VDDSOC2PLL_AITOGGLE_DONE_AUDIO::mask == done {}
        let v = m.VDDSOC2PLL_AI_CTRL_AUDIO.read() & !C::VDDSOC2PLL_AIRWB_AUDIO::mask;
        m.VDDSOC2PLL_AI_CTRL_AUDIO.write(v);
    }

    fn audio_read(&self, addr: u32) -> u32 {
        use ral::anadig_misc::VDDSOC2PLL_AI_CTRL_AUDIO as C;
        let m = &self.misc;
        let done = m.VDDSOC2PLL_AI_CTRL_AUDIO.read() & C::VDDSOC2PLL_AITOGGLE_DONE_AUDIO::mask;
        m.VDDSOC2PLL_AI_CTRL_AUDIO
            .write(m.VDDSOC2PLL_AI_CTRL_AUDIO.read() | C::VDDSOC2PLL_AIRWB_AUDIO::mask);
        let v = (m.VDDSOC2PLL_AI_CTRL_AUDIO.read() & !C::VDDSOC2PLL_AI_ADDR_AUDIO::mask)
            | (addr & C::VDDSOC2PLL_AI_ADDR_AUDIO::mask);
        m.VDDSOC2PLL_AI_CTRL_AUDIO.write(v);
        m.VDDSOC2PLL_AI_CTRL_AUDIO
            .write(m.VDDSOC2PLL_AI_CTRL_AUDIO.read() ^ C::VDDSOC2PLL_AITOGGLE_AUDIO::mask);
        while m.VDDSOC2PLL_AI_CTRL_AUDIO.read() & C::VDDSOC2PLL_AITOGGLE_DONE_AUDIO::mask == done {}
        m.VDDSOC2PLL_AI_RDATA_AUDIO.read()
    }

    /// The PLL LDO's AI port (kAI_Itf_Ldo): no done bit, the SDK just toggles.
    fn ldo_write(&self, addr: u32, data: u32) {
        use ral::anadig_misc::VDDSOC_AI_CTRL as C;
        let m = &self.misc;
        m.VDDSOC_AI_CTRL
            .write(m.VDDSOC_AI_CTRL.read() & !C::VDDSOC_AIRWB::mask);
        m.VDDSOC_AI_CTRL.write(
            (m.VDDSOC_AI_CTRL.read() & !C::VDDSOC_AI_ADDR::mask) | (addr & C::VDDSOC_AI_ADDR::mask),
        );
        m.VDDSOC_AI_WDATA.write(data);
        self.pmu.PMU_LDO_PLL.write(
            self.pmu.PMU_LDO_PLL.read() ^ ral::anadig_pmu::PMU_LDO_PLL::LDO_PLL_AI_TOGGLE::mask,
        );
    }

    fn ldo_read(&self, addr: u32) -> u32 {
        use ral::anadig_misc::VDDSOC_AI_CTRL as C;
        let m = &self.misc;
        m.VDDSOC_AI_CTRL
            .write(m.VDDSOC_AI_CTRL.read() | C::VDDSOC_AIRWB::mask);
        m.VDDSOC_AI_CTRL.write(
            (m.VDDSOC_AI_CTRL.read() & !C::VDDSOC_AI_ADDR::mask) | (addr & C::VDDSOC_AI_ADDR::mask),
        );
        self.pmu.PMU_LDO_PLL.write(
            self.pmu.PMU_LDO_PLL.read() ^ ral::anadig_pmu::PMU_LDO_PLL::LDO_PLL_AI_TOGGLE::mask,
        );
        m.VDDSOC_AI_RDATA.read()
    }

    /// `PMU_StaticEnablePllLdo()`: the PLLs' LDO at its 0x10 trim with the current limit on,
    /// 100 us, the limit off, then the PLL voltage reference buffer.
    pub(crate) fn enable_pll_ldo(&self, delay_us: &mut impl FnMut(u32)) {
        let want = AI_PHY_LDO_CTRL0_OUTPUT_TRG_0X10 | AI_PHY_LDO_CTRL0_LINREG_EN;
        if self.ldo_read(AI_PHY_LDO_CTRL0) != want {
            self.ldo_write(AI_PHY_LDO_CTRL0, want | AI_PHY_LDO_CTRL0_LIMIT_EN);
            delay_us(100);
            let v = self.ldo_read(AI_PHY_LDO_CTRL0);
            self.ldo_write(AI_PHY_LDO_CTRL0, v & !AI_PHY_LDO_CTRL0_LIMIT_EN);
            let r = &self.pmu.PMU_REF_CTRL;
            r.write(r.read() | ral::anadig_pmu::PMU_REF_CTRL::EN_PLL_VOL_REF_BUFFER::mask);
        }
    }

    /// `CLOCK_InitAudioPll()` without spread spectrum: LDO, bypass, power the PLL down if it was
    /// running, configure, power up, toggle hold-ring-off, wait for lock, enable and ungate the
    /// output, leave bypass.  `delay_us` must wait at least its argument in microseconds.
    pub fn init_audio_pll(&self, cfg: &AudioPll, delay_us: &mut impl FnMut(u32)) {
        use ral::anadig_pll::PLL_AUDIO_CTRL as A;
        assert!(
            (27..=54).contains(&cfg.div) && cfg.post <= 5 && cfg.denom != 0 && cfg.num < cfg.denom
        );
        let ctrl = &self.pll.PLL_AUDIO_CTRL;
        self.enable_pll_ldo(delay_us);
        let stable = ctrl.read() & (A::PLL_AUDIO_STABLE::mask | A::ENABLE_CLK::mask)
            == (A::PLL_AUDIO_STABLE::mask | A::ENABLE_CLK::mask);
        self.audio_write(AI_CTRL0_SET, AI_CTRL0_BYPASS);
        if stable {
            ctrl.write(ctrl.read() & !A::ENABLE_CLK::mask);
            ctrl.write(ctrl.read() | A::PLL_AUDIO_GATE::mask);
            self.audio_write(AI_CTRL0_CLR, AI_CTRL0_ENABLE);
            self.audio_write(AI_CTRL0_CLR, AI_CTRL0_POWER_UP);
            self.audio_write(AI_CTRL0_CLR, AI_CTRL0_PLL_REG_EN);
        }
        ctrl.write(ctrl.read() | A::ENABLE_CLK::mask);
        // ANATOP_PllConfigure: power down, (no spread spectrum: CTRL1, at 0x10, left), denominator,
        // numerator, DIV_SELECT in bits 6:0, the post divider in bits 27:25, the regulator,
        // 100 us, power up (with hold-ring-off)
        self.audio_write(AI_CTRL0_CLR, AI_CTRL0_POWER_UP);
        self.audio_write(AI_CTRL3, cfg.denom);
        self.audio_write(AI_CTRL2, cfg.num);
        let c0 = self.audio_read(AI_CTRL0);
        self.audio_write(AI_CTRL0, (c0 & !0x7F) | (cfg.div & 0x7F));
        let c0 = self.audio_read(AI_CTRL0);
        self.audio_write(
            AI_CTRL0,
            (c0 & !0x0E00_0000) | ((cfg.post << 25) & 0x0E00_0000),
        );
        self.audio_write(AI_CTRL0_SET, AI_CTRL0_PLL_REG_EN);
        delay_us(100);
        self.audio_write(AI_CTRL0_SET, AI_CTRL0_POWER_UP | AI_CTRL0_HOLD_RING_OFF);
        // ANATOP_PllToggleHoldRingOff(225 us)
        self.audio_write(AI_CTRL0_SET, AI_CTRL0_HOLD_RING_OFF);
        delay_us(225);
        self.audio_write(AI_CTRL0_CLR, AI_CTRL0_HOLD_RING_OFF);
        while ctrl.read() & A::PLL_AUDIO_STABLE::mask == 0 {}
        self.audio_write(AI_CTRL0_SET, AI_CTRL0_ENABLE);
        ctrl.write(ctrl.read() & !A::PLL_AUDIO_GATE::mask);
        self.audio_write(AI_CTRL0_CLR, AI_CTRL0_BYPASS);
    }

    /// A write through SYS_PLL1's AI port (`ANATOP_AI_Access`, kAI_Itf_1g): as
    /// [`Self::audio_write`] on the 1G registers (the same bit layout).
    fn pll1g_write(&self, addr: u32, data: u32) {
        use ral::anadig_misc::VDDSOC2PLL_AI_CTRL_1G as C;
        let m = &self.misc;
        let done = m.VDDSOC2PLL_AI_CTRL_1G.read() & C::VDDSOC2PLL_AITOGGLE_DONE_1G::mask;
        let v = m.VDDSOC2PLL_AI_CTRL_1G.read() & !C::VDDSOC2PLL_AIRWB_1G::mask;
        m.VDDSOC2PLL_AI_CTRL_1G.write(v);
        let v = (m.VDDSOC2PLL_AI_CTRL_1G.read() & !C::VDDSOC2PLL_AIADDR_1G::mask)
            | (addr & C::VDDSOC2PLL_AIADDR_1G::mask);
        m.VDDSOC2PLL_AI_CTRL_1G.write(v);
        m.VDDSOC2PLL_AI_WDATA_1G.write(data);
        m.VDDSOC2PLL_AI_CTRL_1G
            .write(m.VDDSOC2PLL_AI_CTRL_1G.read() ^ C::VDDSOC2PLL_AITOGGLE_1G::mask);
        while m.VDDSOC2PLL_AI_CTRL_1G.read() & C::VDDSOC2PLL_AITOGGLE_DONE_1G::mask == done {}
        let v = m.VDDSOC2PLL_AI_CTRL_1G.read() & !C::VDDSOC2PLL_AIRWB_1G::mask;
        m.VDDSOC2PLL_AI_CTRL_1G.write(v);
    }

    fn pll1g_read(&self, addr: u32) -> u32 {
        use ral::anadig_misc::VDDSOC2PLL_AI_CTRL_1G as C;
        let m = &self.misc;
        let done = m.VDDSOC2PLL_AI_CTRL_1G.read() & C::VDDSOC2PLL_AITOGGLE_DONE_1G::mask;
        m.VDDSOC2PLL_AI_CTRL_1G
            .write(m.VDDSOC2PLL_AI_CTRL_1G.read() | C::VDDSOC2PLL_AIRWB_1G::mask);
        let v = (m.VDDSOC2PLL_AI_CTRL_1G.read() & !C::VDDSOC2PLL_AIADDR_1G::mask)
            | (addr & C::VDDSOC2PLL_AIADDR_1G::mask);
        m.VDDSOC2PLL_AI_CTRL_1G.write(v);
        m.VDDSOC2PLL_AI_CTRL_1G
            .write(m.VDDSOC2PLL_AI_CTRL_1G.read() ^ C::VDDSOC2PLL_AITOGGLE_1G::mask);
        while m.VDDSOC2PLL_AI_CTRL_1G.read() & C::VDDSOC2PLL_AITOGGLE_DONE_1G::mask == done {}
        m.VDDSOC2PLL_AI_RDATA_1G.read()
    }

    /// SYS_PLL1 at 1 GHz with its /2 output (500 MHz, the ENET2 root's input) on: NXP's
    /// `CLOCK_InitSysPll1()` (fsl_clock.c) without spread spectrum.  A PLL already locked with its
    /// output enabled keeps its configuration (only the /2 output is switched on and the output
    /// ungated).  Otherwise: the PLL LDO, bypass, the output enabled in software, the
    /// configuration (24 MHz x (41 + 178956970 / 0x0FFF_FFFF) = 1 GHz; `ANATOP_PllConfigure`
    /// for kAI_Itf_1g: no power-down first and no post divider), the regulator, 100 us, power up,
    /// hold-ring-off toggled for 225 us, the lock waited for (`delay_us(1)` steps, up to 10 ms),
    /// the output enabled and ungated, bypass off, the /2 output on.  Returns SYS_PLL1_CTRL
    /// before and after, and whether it reads locked (STABLE, bit 29).  Untested on hardware
    /// until the rack's `http-api` bring-up.
    pub fn sys_pll1_div2_on(&self, delay_us: &mut impl FnMut(u32)) -> (u32, u32, bool) {
        use ral::anadig_pll::SYS_PLL1_CTRL as C;
        let ctrl = &self.pll.SYS_PLL1_CTRL;
        let before = ctrl.read();
        let running = before & (C::SYS_PLL1_STABLE::mask | C::ENABLE_CLK::mask)
            == (C::SYS_PLL1_STABLE::mask | C::ENABLE_CLK::mask);
        if !running {
            self.enable_pll_ldo(delay_us);
            self.pll1g_write(AI_CTRL0_SET, AI_CTRL0_BYPASS);
            ctrl.write(ctrl.read() | C::ENABLE_CLK::mask);
            self.pll1g_write(AI_CTRL3, 0x0FFF_FFFF);
            self.pll1g_write(AI_CTRL2, 178_956_970);
            let c0 = self.pll1g_read(AI_CTRL0);
            self.pll1g_write(AI_CTRL0, (c0 & !0x7F) | 41);
            self.pll1g_write(AI_CTRL0_SET, AI_CTRL0_PLL_REG_EN);
            delay_us(100);
            self.pll1g_write(AI_CTRL0_SET, AI_CTRL0_POWER_UP | AI_CTRL0_HOLD_RING_OFF);
            self.pll1g_write(AI_CTRL0_SET, AI_CTRL0_HOLD_RING_OFF);
            delay_us(225);
            self.pll1g_write(AI_CTRL0_CLR, AI_CTRL0_HOLD_RING_OFF);
            let mut waited = 0;
            while ctrl.read() & C::SYS_PLL1_STABLE::mask == 0 && waited < 10_000 {
                delay_us(1);
                waited += 1;
            }
            self.pll1g_write(AI_CTRL0_SET, AI_CTRL0_ENABLE);
            ctrl.write(ctrl.read() & !C::SYS_PLL1_GATE::mask);
            self.pll1g_write(AI_CTRL0_CLR, AI_CTRL0_BYPASS);
        } else {
            ctrl.write(ctrl.read() & !C::SYS_PLL1_GATE::mask);
        }
        ctrl.write(ctrl.read() | C::SYS_PLL1_DIV2::mask);
        let after = ctrl.read();
        (before, after, after & C::SYS_PLL1_STABLE::mask != 0)
    }

    /// PLL_AUDIO_CTRL, raw (STABLE is bit 29): for the boot log.
    pub fn audio_pll_ctrl(&self) -> u32 {
        self.pll.PLL_AUDIO_CTRL.read()
    }

    /// SYS_PLL3 (480 MHz) running with its /2 output (240 MHz, FlexIO2's clock here) on: NXP's
    /// `CLOCK_InitSysPll3()` (fsl_clock.c).  A PLL that is already powered up (the boot ROM's,
    /// as the SDK assumes it may be) keeps its configuration: its output enabled and ungated,
    /// and the /2 output switched on, which the SDK's early return leaves as it was.  Otherwise
    /// the SDK's sequence: the PLL LDO, every PFD gated, the regulator on and the output gated,
    /// 30 us, power up with hold-ring-off, 30 us, hold-ring-off released, the lock waited for
    /// (`delay_us(1)` steps, up to 10 ms), then the output and its /2 on and ungated.  Returns
    /// SYS_PLL3_CTRL before and after, and whether it reads locked (STABLE, bit 29).
    pub fn sys_pll3_div2_on(&self, delay_us: &mut impl FnMut(u32)) -> (u32, u32, bool) {
        use ral::anadig_pll::SYS_PLL3_CTRL as C;
        let ctrl = &self.pll.SYS_PLL3_CTRL;
        let before = ctrl.read();
        if before & C::POWERUP::mask != 0 {
            ctrl.write(ctrl.read() | C::ENABLE_CLK::mask | C::SYS_PLL3_DIV2::mask);
            ctrl.write(ctrl.read() & !C::SYS_PLL3_GATE::mask);
        } else {
            self.enable_pll_ldo(delay_us);
            use ral::anadig_pll::SYS_PLL3_PFD as P;
            let pfd = &self.pll.SYS_PLL3_PFD;
            pfd.write(
                pfd.read()
                    | P::PFD0_DIV1_CLKGATE::mask
                    | P::PFD1_DIV1_CLKGATE::mask
                    | P::PFD2_DIV1_CLKGATE::mask
                    | P::PFD3_DIV1_CLKGATE::mask,
            );
            ctrl.write(ctrl.read() | C::PLL_REG_EN::mask | C::SYS_PLL3_GATE::mask);
            delay_us(30);
            ctrl.write(ctrl.read() | C::POWERUP::mask | C::HOLD_RING_OFF::mask);
            delay_us(30);
            ctrl.write(ctrl.read() & !C::HOLD_RING_OFF::mask);
            let mut waited = 0;
            while ctrl.read() & C::SYS_PLL3_STABLE::mask == 0 && waited < 10_000 {
                delay_us(1);
                waited += 1;
            }
            ctrl.write(ctrl.read() | C::ENABLE_CLK::mask | C::SYS_PLL3_DIV2::mask);
            ctrl.write(ctrl.read() & !C::SYS_PLL3_GATE::mask);
        }
        let after = ctrl.read();
        (before, after, after & C::SYS_PLL3_STABLE::mask != 0)
    }

    /// SYS_PLL2_CTRL, SYS_PLL2_SS and SYS_PLL2_PFD, raw: for the boot log and [`pll2_pfd3_free`].
    pub fn sys_pll2_regs(&self) -> (u32, u32, u32) {
        (
            self.pll.SYS_PLL2_CTRL.read(),
            self.pll.SYS_PLL2_SS.read(),
            self.pll.SYS_PLL2_PFD.read(),
        )
    }

    /// SYS_PLL2's PFD3 at 528 MHz x 18 / `frac` (13..=35): NXP's `CLOCK_InitPfd()` (fsl_clock.c):
    /// a PFD already at `frac` and ungated is left alone; otherwise gated, the fraction written,
    /// the update bit toggled, ungated, and its STABLE bit waited for to toggle (`delay_us(1)`
    /// steps, up to 10 ms; the SDK waits forever).  SYS_PLL2 itself is the boot ROM's (see
    /// [`pll2_pfd3_free`]).  Returns SYS_PLL2_PFD before and after, and whether STABLE toggled
    /// (true when nothing needed changing).
    pub fn sys_pll2_pfd3(&self, frac: u32, delay_us: &mut impl FnMut(u32)) -> (u32, u32, bool) {
        use ral::anadig_pll::SYS_PLL2_PFD as P;
        use ral::anadig_pll::SYS_PLL2_UPDATE as U;
        assert!((13..=35).contains(&frac));
        let pfd = &self.pll.SYS_PLL2_PFD;
        let before = pfd.read();
        if (before & P::PFD3_FRAC::mask) >> P::PFD3_FRAC::offset == frac
            && before & P::PFD3_DIV1_CLKGATE::mask == 0
        {
            return (before, before, true);
        }
        let stable = before & P::PFD3_STABLE::mask;
        pfd.write(pfd.read() | P::PFD3_DIV1_CLKGATE::mask);
        pfd.write((pfd.read() & !P::PFD3_FRAC::mask) | frac << P::PFD3_FRAC::offset);
        let up = &self.pll.SYS_PLL2_UPDATE;
        up.write(up.read() ^ U::PFD3_UPDATE::mask);
        pfd.write(pfd.read() & !P::PFD3_DIV1_CLKGATE::mask);
        let mut waited = 0;
        while pfd.read() & P::PFD3_STABLE::mask == stable && waited < 10_000 {
            delay_us(1);
            waited += 1;
        }
        let after = pfd.read();
        (before, after, after & P::PFD3_STABLE::mask != stable)
    }
}

/// SYS_PLL2 at its 528 MHz (24 MHz x 22, integer: the boot ROM's), the input of [`pfd3_millihz`].
pub const SYS_PLL2_HZ: u64 = 528_000_000;

/// PFD3's output for `frac`, in millihertz (528 MHz x 18 / `frac` is not whole hertz).
pub const fn pfd3_millihz(frac: u32) -> u64 {
    SYS_PLL2_HZ * 18 * 1000 / frac as u64
}

/// The clock roots that can take SYS_PLL2 PFD3, with the mux input that is PFD3 on each (NXP SDK
/// `fsl_clock.h`, every `kCLOCK_<ROOT>_ClockRoot_MuxSysPll2Pfd3` against `clock_root_t`).
pub const PFD3_ROOTS: [(usize, u32); 41] = [
    (2, 7), (5, 7), (9, 7), (10, 7), (11, 7), (12, 7), (13, 7), (22, 7), (23, 7), (24, 6),
    (25, 7), (26, 7), (27, 7), (28, 7), (29, 7), (30, 7), (31, 7), (32, 7), (33, 7), (34, 7),
    (35, 6), (36, 6), (37, 7), (38, 7), (39, 7), (40, 7), (41, 6), (42, 6), (43, 7), (44, 7),
    (45, 7), (46, 7), (49, 7), (50, 7), (60, 7), (61, 7), (63, 7), (64, 7), (65, 7), (66, 7),
    (78, 4),
];

/// Whether PFD3 may be retuned for `except` (a root index): SYS_PLL2 powered, locked, enabled,
/// ungated, unbypassed and without spread spectrum, and no other root that is on selects PFD3.
/// `Err` carries the first root found on it (or `usize::MAX` for SYS_PLL2 itself).
pub fn pll2_pfd3_free(ccm: &ral::ccm::CCM, analog: &Analog, except: usize) -> Result<(), usize> {
    use ral::anadig_pll::SYS_PLL2_CTRL as C;
    let (ctrl, ss, _) = analog.sys_pll2_regs();
    let want = C::POWERUP::mask | C::ENABLE_CLK::mask | C::SYS_PLL2_STABLE::mask;
    if ctrl & want != want
        || ctrl & (C::SYS_PLL2_GATE::mask | C::BYPASS::mask) != 0
        || ss & ral::anadig_pll::SYS_PLL2_SS::ENABLE::mask != 0
    {
        return Err(usize::MAX);
    }
    for &(idx, m) in PFD3_ROOTS.iter() {
        let c = root_control(ccm, idx);
        if idx != except && (c >> 8) & 7 == m && c & (1 << 24) == 0 {
            return Err(idx);
        }
    }
    Ok(())
}

/// The CCM's clock observers (CCM_OBS): (signal, slice) pairs from NXP's SDK `fsl_clock.h`
/// `CCM_OBS_*` defines.
pub mod obs {
    pub const M7_CLK_ROOT: (u32, usize) = (128, 4);
    pub const FLEXIO2_CLK_ROOT: (u32, usize) = (141, 2);
    pub const GPT1_CLK_ROOT: (u32, usize) = (142, 2);
    /// `CCM_OBS_ENET2_CLK_ROOT` (ENET_1G's root).
    pub const ENET2_CLK_ROOT: (u32, usize) = (180, 2);
}

/// A clock's frequency in Hz by the CCM's observer, or 0 if it read nothing within 200 ms of
/// `now_us`; `idle` runs while it waits.  The SDK's `CLOCK_GetFreqFromObs`, as the bring-up
/// app's `rate::observe_hz` (`profiles/rt1176_audio_app/src/rate.rs`; measured there
/// 2026-10-15: readings in 256 Hz steps, the first only after more than 20 ms).
pub fn observe_hz(
    (signal, slice): (u32, usize),
    now_us: impl Fn() -> u32,
    mut idle: impl FnMut(),
) -> u32 {
    // SAFETY: the CCM_OBS slice's registers; the caller is their only user
    let obs = unsafe { ral::ccm_obs::CCM_OBS::instance() };
    let o = &obs.OBSERVE[slice];
    const OBS_DIV: u32 = 3; // divide by 4
    const RAW: u32 = 1 << 12;
    const RESET: u32 = 1 << 15;
    const OFF: u32 = 1 << 24;
    o.OBSERVE_CONTROL.write(OFF);
    o.OBSERVE_CONTROL_SET.write(RESET);
    o.OBSERVE_CONTROL_CLR.write(RAW);
    o.OBSERVE_CONTROL
        .write((o.OBSERVE_CONTROL.read() & !0x1FF) | signal | (OBS_DIV << 16));
    o.OBSERVE_CONTROL_CLR.write(RESET | OFF);
    let start = now_us();
    while now_us().wrapping_sub(start) < 200_000 {
        let f = o.OBSERVE_FREQUENCY_CURRENT.read();
        if f != 0 {
            return f * (OBS_DIV + 1);
        }
        idle();
    }
    0
}

/// [`observe_hz`] in two halves, for a caller that must not busy-wait (an async task):
/// [`observe_start`] sets the observer up, [`observe_read`] (more than 20 ms later) reads it, 0
/// if it has no reading yet.
pub fn observe_start((signal, slice): (u32, usize)) {
    // SAFETY: the CCM_OBS slice's registers; the caller is their only user
    let obs = unsafe { ral::ccm_obs::CCM_OBS::instance() };
    let o = &obs.OBSERVE[slice];
    o.OBSERVE_CONTROL.write(1 << 24);
    o.OBSERVE_CONTROL_SET.write(1 << 15);
    o.OBSERVE_CONTROL_CLR.write(1 << 12);
    o.OBSERVE_CONTROL
        .write((o.OBSERVE_CONTROL.read() & !0x1FF) | signal | (3 << 16));
    o.OBSERVE_CONTROL_CLR.write((1 << 15) | (1 << 24));
}

/// See [`observe_start`]: the frequency in Hz (the observer divides by 4).
pub fn observe_read((_, slice): (u32, usize)) -> u32 {
    // SAFETY: as observe_start
    let obs = unsafe { ral::ccm_obs::CCM_OBS::instance() };
    obs.OBSERVE[slice].OBSERVE_FREQUENCY_CURRENT.read() * 4
}
