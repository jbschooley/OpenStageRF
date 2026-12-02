// SPDX-License-Identifier: AGPL-3.0-or-later
//! FlexIO2 on the VisionCB's headers, both of its jobs (the plan, register words and clock are
//! `osrf_board_rt1176::flexio`; the pads `osrf_board_rt1176::pinmap::visioncb`):
//!
//! * the two PCM1863s' I2S: BCK on J802-7 (GPIO_AD_19 = D19) and LRCK on J802-8 (GPIO_AD_18 =
//!   D18) driven from the FlexIO clock, ADC 1's DOUT on J801-2 (GPIO_AD_30 = D30) into receive
//!   shifter 3 and ADC 2's on J801-3 (GPIO_AD_29 = D29) into receive shifter 2 on the same
//!   clocks; eDMA channel [`I2S_DMA_CH`] copies both shifters' words into [`I2S_RING`] for ever,
//!   two per request (`board::flexio::plan::I2S_DMA_SOURCE_MOD`);
//! * the Si4463's direct-mode transmit bit port: data out on J802-9 (GPIO_AD_00 = D00), the
//!   radio's data clock in on J802-10 (GPIO_AD_01 = D01), fed by eDMA channel [`TX_CH`] from a
//!   two-half ring that stops at each wrap until its interrupt has refilled it, so a software
//!   stall never repeats old encoded blocks (the transmit section below).
//!
//! [`start`] configures every shifter and timer with the module off and then sets FLEXEN, so
//! the BCK and LRCK timers start in the same FlexIO clock (their phase depends on it,
//! `board::flexio::plan`).  The radio's timer counts data-clock edges, so its shifter sits
//! idle until the radio transmits.
//!
//! The radio's DMA ring is checked in RAM at boot with RF still off.

use core::cell::{RefCell, UnsafeCell};
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

use critical_section::Mutex;

use crate::board::clocks::{self, lpcg, mux, root, Analog};
use crate::board::flexio::{clock, plan};
use crate::board::pads::{self, ctl};
use crate::map;
use crate::ral;
use crate::ral::interrupt;

/// The eDMA channel of the I2S receive shifter (the bring-up app's SAI1 uses 0 and 1, its UART
/// logger 7; this image runs none of those, the numbers are kept apart anyway).
pub const I2S_DMA_CH: usize = 2;

/// Words in the I2S ring: 4096 = 1024 frames of four words (ADC2 L, ADC1 L, ADC2 R, ADC1 R) =
/// 21.3 ms at 48.08 kHz.  The reader follows the channel's destination address and must look
/// at least once a lap (`board::flexio::ring`).  Not 8192 words (42.6 ms, the one-ADC ring's
/// lap): a 32 KB ring aligned to its size for the MPU does not fit the M7's OCRAM beside the
/// codecs.
pub const RING_WORDS: usize = 4096;
const RING_BYTES: usize = RING_WORDS * 4;

/// The I2S DMA ring, aligned to its size so [`mpu_uncached`] can make it one MPU region.
#[repr(C, align(16384))]
pub struct I2sRing(UnsafeCell<MaybeUninit<[u32; RING_WORDS]>>);
const _: () = assert!(core::mem::size_of::<I2sRing>() == RING_BYTES);
const _: () = assert!(core::mem::align_of::<I2sRing>() == RING_BYTES);
// SAFETY: the DMA writes it, the reader reads words the DMA has finished with (`i2s_in`)
unsafe impl Sync for I2sRing {}

/// In DTCM (2026-10-25: the noise-shaped encoders' larger codecs left no room for it in the
/// M7's OCRAM below the M4's slice), in its own section `.dtcm_dma` right above the stack
/// (build.rs), where its 16 KiB alignment costs no padding; not loaded or cleared at boot,
/// zeroed by [`start`] before the DMA runs.  The eDMA reaches the M7's DTCM at its own address
/// (as the USB logger's endpoint state in DTCM); the TCM is never cached, the MPU region below
/// changes nothing for it.
#[link_section = ".dtcm_dma.osrf_i2s_ring"]
pub static I2S_RING: I2sRing = I2sRing(UnsafeCell::new(MaybeUninit::uninit()));

fn ring_ptr() -> *mut u32 {
    I2S_RING.0.get().cast()
}

/// MPU region [`crate::m4::mpu_region::I2S_RING`] over [`I2S_RING`]: normal memory, not cacheable
/// (TEX 001, C 0, B 0), shareable, read/write, never executed; the rest of OCRAM stays cacheable
/// (the default map until `m4::strict_map` replaces it, then its OCRAM region).  Before the data
/// cache is turned on.  (The bring-up app's
/// `audio::mpu_uncached`, for this buffer.)
pub fn mpu_uncached(mpu: &mut cortex_m::peripheral::MPU) {
    let base = ring_ptr() as u32;
    // SAFETY: the MPU off while the region is written, then on with the default map behind it
    // (the first region written; `m4::strict_map` replaces the default map later)
    unsafe {
        mpu.ctrl.write(0);
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
        mpu.rnr.write(crate::m4::mpu_region::I2S_RING);
        mpu.rbar.write(base & !0x1F);
        const XN: u32 = 1 << 28;
        const AP_RW: u32 = 0b011 << 24;
        const TEX1: u32 = 0b001 << 19;
        const S: u32 = 1 << 18;
        const SIZE: u32 = (RING_BYTES.trailing_zeros() - 1) << 1;
        mpu.rasr.write(XN | AP_RW | TEX1 | S | SIZE | 1);
        mpu.ctrl.write(0b101); // PRIVDEFENA | ENABLE
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    }
}

fn flexio2() -> ral::flexio::FLEXIO2 {
    // SAFETY: FlexIO2's registers; this module (and the radio-off path, which only turns it
    // off) are their only users
    unsafe { ral::flexio::FLEXIO2::instance() }
}

/// What [`clocks`] found and set.
#[derive(Clone, Copy, defmt::Format)]
pub struct ClockReport {
    pub sys_pll3_before: u32,
    pub sys_pll3_after: u32,
    pub sys_pll3_locked: bool,
    /// SYS_PLL2_CTRL, SYS_PLL2_SS, and SYS_PLL2_PFD before and after.
    pub sys_pll2_ctrl: u32,
    pub sys_pll2_ss: u32,
    pub pfd_before: u32,
    pub pfd_after: u32,
    /// Whether PFD3 was taken; if not, the root that holds it (`usize::MAX`: SYS_PLL2 itself
    /// not usable, `usize::MAX - 1`: PFD3 never read stable).
    pub pfd3: Result<(), usize>,
    pub flexio2_root: u32,
}

/// The FlexIO2 source [`clocks`] chose: 0 not yet, 1 [`clock::PFD3`], 2 [`clock::PLL3_DIV2`].
static SOURCE: AtomicU8 = AtomicU8::new(0);

/// The FlexIO2 source in use ([`clock::PFD3`] until [`clocks`] has fallen back).
pub fn source() -> clock::Source {
    match SOURCE.load(Ordering::Relaxed) {
        2 => clock::PLL3_DIV2,
        _ => clock::PFD3,
    }
}

/// FlexIO2's root on SYS_PLL2 PFD3 ([`clock::PFD3`], BCK -81 ppm from 3.072 MHz) when no other
/// root uses PFD3, else on SYS_PLL3 / 2 ([`clock::PLL3_DIV2`], +1602 ppm).  SYS_PLL3 and its /2
/// are switched on either way (the bring-up's order; nothing else here needs them).
pub fn clocks(ccm: &ral::ccm::CCM, analog: &Analog) -> ClockReport {
    let (before, after, locked) = analog.sys_pll3_div2_on(&mut crate::time::delay_us);
    const _: () = assert!(clock::PFD3.mux == mux::FLEXIO2_SYS_PLL2_PFD3);
    const _: () = assert!(clock::PLL3_DIV2.mux == mux::FLEXIO2_SYS_PLL3_DIV2);
    let (pll2_ctrl, pll2_ss, pfd_before) = analog.sys_pll2_regs();
    let mut pfd_after = pfd_before;
    let mut pfd3 = clocks::pll2_pfd3_free(ccm, analog, root::FLEXIO2);
    if pfd3.is_ok() {
        let (_, a, stable) = analog.sys_pll2_pfd3(clock::PFD3_FRAC, &mut crate::time::delay_us);
        pfd_after = a;
        if !stable {
            pfd3 = Err(usize::MAX - 1);
        }
    }
    let src = if pfd3.is_ok() { clock::PFD3 } else { clock::PLL3_DIV2 };
    SOURCE.store(if pfd3.is_ok() { 1 } else { 2 }, Ordering::Relaxed);
    clocks::set_gate(ccm, lpcg::FLEXIO2, false);
    clocks::set_root(ccm, root::FLEXIO2, src.mux, src.div);
    clocks::set_gate(ccm, lpcg::FLEXIO2, true);
    ClockReport {
        sys_pll3_before: before,
        sys_pll3_after: after,
        sys_pll3_locked: locked,
        sys_pll2_ctrl: pll2_ctrl,
        sys_pll2_ss: pll2_ss,
        pfd_before,
        pfd_after,
        pfd3,
        flexio2_root: clocks::root_control(ccm, root::FLEXIO2),
    }
}

/// The six FlexIO2 pads: BCK, LRCK and the radio's data as outputs (high drive, slow slew:
/// the radio's 471.552 MHz is 0.78 MHz from BCK's 153rd harmonic, RACK_HEADERS.md), the two
/// DOUTs and the radio's data clock as inputs with a pull-down (a floating line reads 0, not
/// noise, with nothing wired: a missing ADC reads as silence).
pub fn pins(p: &mut map::Pins) {
    use crate::board::iomuxc::flexio::prepare;
    const OUT: u32 = ctl::DSE_HIGH;
    const IN: u32 = ctl::PUE; // PUS 0: pull-down
    pads::set_ctl(&mut p.rack_adc_bck, OUT);
    pads::set_ctl(&mut p.rack_adc_lrck, OUT);
    pads::set_ctl(&mut p.rack_radio_data, OUT);
    pads::set_ctl(&mut p.rack_adc2_dout, IN);
    pads::set_ctl(&mut p.rack_adc1_dout, IN);
    pads::set_ctl(&mut p.rack_radio_dclk, IN);
    const N: u8 = map::RACK_FLEXIO;
    prepare::<N, _>(&mut p.rack_adc_bck);
    prepare::<N, _>(&mut p.rack_adc_lrck);
    prepare::<N, _>(&mut p.rack_adc2_dout);
    prepare::<N, _>(&mut p.rack_adc1_dout);
    prepare::<N, _>(&mut p.rack_radio_data);
    prepare::<N, _>(&mut p.rack_radio_dclk);
}

/// The receive shifter samples DOUT on BCK's rising edge, unless `OSRF_RACK_I2S_EDGE=fall`
/// (bench: the alignment the decode assumes is then not the one in `board::flexio::i2s`).
const SHIFT_ON_FALLING: bool = match option_env!("OSRF_RACK_I2S_EDGE") {
    Some(v) => v.len() == 4 && v.as_bytes()[0] == b'f',
    None => false,
};

/// FlexIO2 reset and configured: the radio's shifter and timer, the I2S timers and both receive
/// shifters, shifter 2's DMA request and channel [`I2S_DMA_CH`] looping over
/// [`I2S_RING`], both shifters' words a request; then FLEXEN: BCK and LRCK run from here.
pub fn start() {
    // SAFETY: in bounds; the DMA does not own the ring yet
    for i in 0..RING_WORDS {
        unsafe { core::ptr::write_volatile(ring_ptr().add(i), 0) };
    }
    let f = flexio2();
    ral::write_reg!(ral::flexio, f, CTRL, SWRST: 1);
    ral::write_reg!(ral::flexio, f, CTRL, 0);
    // the radio's transmit bit port (idle until the radio's data clock moves)
    const R: usize = plan::RADIO_SHIFTER;
    const RT: usize = plan::RADIO_TIMER;
    ral::write_reg!(ral::flexio, f, SHIFTCFG[R], plan::RADIO_SHIFTCFG);
    ral::write_reg!(ral::flexio, f, SHIFTCTL[R], plan::RADIO_SHIFTCTL);
    ral::write_reg!(ral::flexio, f, SHIFTBUFBIS[R], 0); // word 0: idle zeros
    ral::write_reg!(ral::flexio, f, TIMCMP[RT], plan::RADIO_TIMCMP);
    ral::write_reg!(ral::flexio, f, TIMCFG[RT], plan::RADIO_TIMCFG);
    ral::write_reg!(ral::flexio, f, TIMCTL[RT], plan::RADIO_TIMCTL);
    // I2S: the receive shifters, then the two clock timers
    const A1: usize = plan::I2S_ADC1_SHIFTER;
    const A2: usize = plan::I2S_ADC2_SHIFTER;
    // the shifter whose request runs the DMA (ADC 2's, the first of the window)
    const S: usize = plan::I2S_DMA_SHIFTER;
    ral::write_reg!(ral::flexio, f, SHIFTCFG[A1], plan::I2S_RX_SHIFTCFG);
    ral::write_reg!(
        ral::flexio,
        f,
        SHIFTCTL[A1],
        plan::i2s_adc1_shiftctl(SHIFT_ON_FALLING)
    );
    ral::write_reg!(ral::flexio, f, SHIFTCFG[A2], plan::I2S_RX_SHIFTCFG);
    ral::write_reg!(
        ral::flexio,
        f,
        SHIFTCTL[A2],
        plan::i2s_adc2_shiftctl(SHIFT_ON_FALLING)
    );
    const B: usize = plan::I2S_BCK_TIMER;
    const L: usize = plan::I2S_LRCK_TIMER;
    ral::write_reg!(
        ral::flexio,
        f,
        TIMCMP[B],
        plan::i2s_bck_timcmp(clock::BCK_HALF)
    );
    ral::write_reg!(ral::flexio, f, TIMCFG[B], plan::I2S_BCK_TIMCFG);
    ral::write_reg!(
        ral::flexio,
        f,
        TIMCMP[L],
        plan::i2s_lrck_timcmp(clock::BCK_HALF)
    );
    ral::write_reg!(ral::flexio, f, TIMCFG[L], plan::I2S_LRCK_TIMCFG);
    ral::write_reg!(ral::flexio, f, TIMCTL[L], plan::I2S_LRCK_TIMCTL);
    ral::write_reg!(ral::flexio, f, TIMCTL[B], plan::I2S_BCK_TIMCTL);
    ral::write_reg!(ral::flexio, f, SHIFTERR, 0xFF);
    // that shifter's request only: the DMA reads the other's word with it
    ral::write_reg!(ral::flexio, f, SHIFTSDEN, 1 << S);

    // SAFETY: the eDMA and DMAMUX registers of channel I2S_DMA_CH, only this module's
    let dma = unsafe { ral::dma::DMA::instance() };
    let dmamux = unsafe { ral::dmamux::DMAMUX::instance() };
    // ADC has a 10.4 us word deadline; TX has 32.3 us.  Fixed priorities, unique in group 0
    // (2 and 3 swapped with 15 and 14), the I2S channel highest; CR: fixed arbitration (ERCA,
    // ERGA off), no continuous link (CLM), halt on error (HOE, bit 4: an error stops every
    // channel and the watchdog then takes the radio down).  Preempting the radio channel (DCHPRI
    // ECP) made no difference to the I2S overruns, which came from GPT1 reads (time.rs).
    dma.CR.write((dma.CR.read() & !((1 << 2) | (1 << 3) | (1 << 6))) | (1 << 4));
    dma.DCHPRI15.write(2);
    dma.DCHPRI14.write(3);
    dma.DCHPRI2.write(15);
    dma.DCHPRI3.write(14);
    let t = &dma.TCD[I2S_DMA_CH];
    t.TCD_CSR.write(0);
    // the bit-swapped alias: the first bit in lands in bit 31 (MSB first); both shifters' words
    // a request, the source wrapping in their 8-byte window (SMOD) back to shifter 2's
    const PER_REQUEST: usize = plan::I2S_WORDS_PER_REQUEST;
    t.TCD_SADDR
        .write(core::ptr::addr_of!(f.SHIFTBUFBIS[S]) as u32);
    t.TCD_SOFF.write(4);
    // SMOD, SSIZE = DSIZE = 32 bits
    t.TCD_ATTR
        .write(((plan::I2S_DMA_SOURCE_MOD as u16) << 11) | (2 << 8) | 2);
    t.TCD_NBYTES_MLNO.write(4 * PER_REQUEST as u32);
    t.TCD_SLAST.write(0);
    t.TCD_DADDR.write(ring_ptr() as u32);
    t.TCD_DOFF.write(4);
    t.TCD_CITER_ELINKNO.write((RING_WORDS / PER_REQUEST) as u16);
    t.TCD_BITER_ELINKNO.write((RING_WORDS / PER_REQUEST) as u16);
    t.TCD_DLASTSGA.write((RING_BYTES as u32).wrapping_neg());
    // no interrupts: the reader follows DADDR
    dmamux.CHCFG[I2S_DMA_CH].write((1 << 31) | plan::I2S_DMAMUX_SOURCE);
    dma.SERQ.write(I2S_DMA_CH as u8);

    // Radio words are refilled by DMA; no per-word FlexIO IRQ is enabled.
    ral::write_reg!(ral::flexio, f, CTRL, FLEXEN: 1);
    STARTED.store(true, Ordering::Relaxed);
    // which LRCK read-back works (boot log), then the frame phase it shows at the start, the
    // reference for every later look (`i2s_phase`): 0 if the line reads as
    // `board::flexio::capture::hw_phase` assumes; two looks at successive edges that agree (a
    // line that does not read back gives none)
    lrck_probe();
    let r = match (i2s_hw_phase(), i2s_hw_phase()) {
        (Some(a), Some(b)) if a == b => a as u8,
        _ => PHASE_UNKNOWN,
    };
    PHASE_REF.store(r, Ordering::Relaxed);
    defmt::info!(
        "i2s: frame phase reference {=u8} (255: none; 0 expected), LRCK read from {=str}",
        r,
        match LRCK_SOURCE.load(Ordering::Relaxed) {
            SRC_PIN => "FlexIO2 PIN bit 18",
            SRC_PSR => "GPIO9 PSR bit 17 (GPIO_AD_18, SION)",
            _ => "nothing (no read-back toggles with LRCK): no phase detection",
        }
    );
}

/// [`i2s_hw_phase`] at [`start`] ([`PHASE_UNKNOWN`]: no steady reading).
pub static PHASE_REF: AtomicU8 = AtomicU8::new(PHASE_UNKNOWN);
pub const PHASE_UNKNOWN: u8 = 0xFF;

/// Where the LRCK level is read: FLEXIO2 PIN (the line's input, the pad's SION on), or the
/// GPIO9 PSR bit of the same pad (GPIO_AD_18 = GPIO9_IO17, as the pin map's other GPIO_AD pads:
/// with SION a pad muxed to another module still drives the GPIO input, RT1170 RM IOMUXC/GPIO
/// PSR); [`lrck_probe`] picks the first that toggles at every LRCK edge, none if neither.
static LRCK_SOURCE: AtomicU8 = AtomicU8::new(SRC_NONE);
const SRC_NONE: u8 = 0;
const SRC_PIN: u8 = 1;
const SRC_PSR: u8 = 2;
const LRCK_PSR_BIT: u32 = 17;

fn lrck_pin() -> bool {
    (ral::read_reg!(ral::flexio, flexio2(), PIN) >> plan::I2S_LRCK_LINE) & 1 != 0
}

fn lrck_psr() -> bool {
    // SAFETY: a read of GPIO9's pad status register (the pin map's GPIO9 is main's; a read
    // changes nothing)
    (unsafe { (*ral::gpio::GPIO9).PSR.read() } >> LRCK_PSR_BIT) & 1 != 0
}

fn lrck_level() -> Option<bool> {
    match LRCK_SOURCE.load(Ordering::Relaxed) {
        SRC_PIN => Some(lrck_pin()),
        SRC_PSR => Some(lrck_psr()),
        _ => None,
    }
}

/// How an LRCK edge is seen: the LRCK timer's TIMSTAT flag, or (if the probe saw no flag) the
/// read-back level changing.
static EDGE_BY_LEVEL: AtomicBool = AtomicBool::new(false);

/// Wait for the next LRCK edge; false with none in 25 us.  By TIMSTAT: the flag cleared before
/// and after, so a later look can tell a new edge from this one.
fn lrck_edge() -> bool {
    use crate::time::now_us;
    const L: u32 = 1 << plan::I2S_LRCK_TIMER;
    if EDGE_BY_LEVEL.load(Ordering::Relaxed) {
        let Some(l0) = lrck_level() else { return false };
        let t = now_us();
        while lrck_level() == Some(l0) {
            if now_us().wrapping_sub(t) > 25 {
                return false;
            }
        }
        return true;
    }
    let f = flexio2();
    ral::write_reg!(ral::flexio, f, TIMSTAT, L);
    let t = now_us();
    while ral::read_reg!(ral::flexio, f, TIMSTAT) & L == 0 {
        if now_us().wrapping_sub(t) > 25 {
            return false;
        }
    }
    ral::write_reg!(ral::flexio, f, TIMSTAT, L);
    true
}

/// At [`start`]: 8 LRCK edges, 2 us after each the DMA position and both read-backs, logged
/// raw (the bench's proof the phase reference can work), and [`LRCK_SOURCE`] set to the first
/// read-back that alternates at every edge.  Interrupts off for ~9 slots (~95 us), once.
fn lrck_probe() {
    use crate::time::now_us;
    const N: usize = 8;
    let mut got = [(false, 0usize, false, false); N];
    critical_section::with(|_| {
        for g in got.iter_mut() {
            let edge = lrck_edge();
            let t = now_us();
            while now_us().wrapping_sub(t) < 2 {}
            *g = (edge, i2s_dma_pos(), lrck_pin(), lrck_psr());
        }
    });
    let alternates = |k: fn(&(bool, usize, bool, bool)) -> bool| {
        got.iter().all(|g| g.0) && got.windows(2).all(|w| k(&w[0]) != k(&w[1]))
    };
    let mut src = if alternates(|g| g.2) {
        SRC_PIN
    } else if alternates(|g| g.3) {
        SRC_PSR
    } else {
        SRC_NONE
    };
    // no TIMSTAT edges: whether either read-back changes level by itself, sampled for ~60 us
    // (about 6 slots): then edges are seen by the level
    let mut toggles = (0u32, 0u32);
    if src == SRC_NONE && !got.iter().any(|g| g.0) {
        critical_section::with(|_| {
            let (mut p, mut q) = (lrck_pin(), lrck_psr());
            let t = now_us();
            while now_us().wrapping_sub(t) < 60 {
                let (a, b) = (lrck_pin(), lrck_psr());
                toggles.0 += (a != p) as u32;
                toggles.1 += (b != q) as u32;
                (p, q) = (a, b);
            }
        });
        let ok = |n: u32| (4..=8).contains(&n);
        src = if ok(toggles.0) { SRC_PIN } else if ok(toggles.1) { SRC_PSR } else { SRC_NONE };
        EDGE_BY_LEVEL.store(src != SRC_NONE, Ordering::Relaxed);
    }
    LRCK_SOURCE.store(src, Ordering::Relaxed);
    let bits = |k: fn(&(bool, usize, bool, bool)) -> bool| {
        got.iter().enumerate().fold(0u8, |a, (i, g)| a | ((k(g) as u8) << i))
    };
    defmt::info!(
        "i2s LRCK probe, 8 edges (bit i = edge i): TIMSTAT edge seen {=u8:#010b}, FlexIO PIN {=u8:#010b}, GPIO9 PSR {=u8:#010b}; DMA positions {} (+2 a slot); level changes in 60 us without TIMSTAT: PIN {} PSR {} (not sampled: 0); edges by level {}",
        bits(|g| g.0),
        bits(|g| g.2),
        bits(|g| g.3),
        got.map(|g| g.1 as u32),
        toggles.0,
        toggles.1,
        EDGE_BY_LEVEL.load(Ordering::Relaxed)
    );
}

/// The frame phase the hardware shows now (`board::flexio::capture::hw_phase`), not relative to
/// [`PHASE_REF`]: wait for an LRCK edge ([`lrck_edge`], at most a slot, 10.4 us), let the DMA
/// store the slot that edge ended (its position moves, or 4 us), then read the DMA's position
/// and the LRCK line ([`lrck_level`]).  Interrupts off for at most ~16 us.  `None` with no
/// read-back, no edge in 25 us, or when the reading moved under it (a new edge since).
fn i2s_hw_phase() -> Option<usize> {
    use crate::time::now_us;
    const L: u32 = 1 << plan::I2S_LRCK_TIMER;
    if LRCK_SOURCE.load(Ordering::Relaxed) == SRC_NONE {
        return None;
    }
    let f = flexio2();
    critical_section::with(|_| {
        if !lrck_edge() {
            return None;
        }
        let p0 = i2s_dma_pos();
        let t = now_us();
        while i2s_dma_pos() == p0 && now_us().wrapping_sub(t) < 4 {}
        let pos = i2s_dma_pos();
        let high = lrck_level()?;
        let new_edge = if EDGE_BY_LEVEL.load(Ordering::Relaxed) {
            lrck_level() != Some(high)
        } else {
            ral::read_reg!(ral::flexio, f, TIMSTAT) & L != 0
        };
        let steady = !new_edge && i2s_dma_pos() == pos;
        if !steady {
            return None;
        }
        crate::board::flexio::capture::hw_phase(pos, high)
    })
}

/// The capture's frame phase now, relative to the start's (0 or 2: the reader's frames start
/// on words of that index modulo 4, `i2s_in`): two looks at successive edges that agree, up to
/// three tries; `None` if none agreed, or with no reference from the start (then nothing says
/// which phase is left).
pub fn i2s_phase() -> Option<usize> {
    let r = match PHASE_REF.load(Ordering::Relaxed) {
        PHASE_UNKNOWN => return None,
        r => r as usize,
    };
    for _ in 0..3 {
        if let (Some(a), Some(b)) = (i2s_hw_phase(), i2s_hw_phase()) {
            if a == b {
                return Some(a.wrapping_sub(r) % crate::board::flexio::capture::FRAME_WORDS);
            }
        }
    }
    None
}

/// Bench fault injection (`i2s-miss-test`): the I2S DMA request off for `slots` slots, so the
/// receive shifters overrun and the ring loses that many slots (an odd number swaps left and
/// right until the capture resynchronises, `i2s_in`).  Right after an LRCK edge and the DMA's
/// store, the request off; then `slots + 1` more edges (the first slot waits in the shifter,
/// each later one overwrites it), the request on again.  Interrupts off for `slots + 2` slots.
#[cfg(feature = "i2s-miss-test")]
pub fn inject_slot_loss(slots: u32) {
    use crate::time::now_us;
    const L: u32 = 1 << plan::I2S_LRCK_TIMER;
    let f = flexio2();
    // SAFETY: this module's channel's request enable
    let dma = unsafe { ral::dma::DMA::instance() };
    critical_section::with(|_| {
        let edge = || {
            ral::write_reg!(ral::flexio, f, TIMSTAT, L);
            let t = now_us();
            while ral::read_reg!(ral::flexio, f, TIMSTAT) & L == 0 && now_us().wrapping_sub(t) < 25 {}
        };
        edge();
        let t = now_us();
        while now_us().wrapping_sub(t) < 3 {}
        dma.CERQ.write(I2S_DMA_CH as u8);
        for _ in 0..slots + 1 {
            edge();
        }
        dma.SERQ.write(I2S_DMA_CH as u8);
    });
}

/// When the first block's words went to the radio (the transmit ring primed, GPT1 us; 0: not
/// yet): the boot timeline's end (main.rs `boot_mark`).
pub static FIRST_PRIME_US: AtomicU32 = AtomicU32::new(0);

/// [`start`] has run: the DMA channel's registers are this module's.
pub static STARTED: AtomicBool = AtomicBool::new(false);

/// Stop both jobs (before a firmware update writes the NOR): the radio first (`radio_off`
/// turns FlexIO2 off with SDN), then the DMA channel.
pub fn stop() {
    crate::radio_off::radio_off();
    // SAFETY: this module's channel
    let dma = unsafe { ral::dma::DMA::instance() };
    for ch in [I2S_DMA_CH, TX_CH] {
        dma.CERQ.write(ch as u8);
    }
}

/// The word index (in the ring) the DMA writes next.
pub fn i2s_dma_pos() -> usize {
    // SAFETY: a read of this module's channel's destination address
    let dma = unsafe { ral::dma::DMA::instance() };
    let daddr = dma.TCD[I2S_DMA_CH].TCD_DADDR.read() as usize;
    (daddr.wrapping_sub(ring_ptr() as usize) / 4) % RING_WORDS
}

/// Word `i` (any count; taken modulo the ring).
pub fn i2s_word(i: usize) -> u32 {
    // SAFETY: in bounds; uncached memory the DMA writes word by word
    unsafe { core::ptr::read_volatile(ring_ptr().add(i % RING_WORDS)) }
}

/// The eDMA error status and FlexIO2's shifter error flags (receive overruns: a word the DMA
/// did not take in time; the I2S shifters are bits [`plan::I2S_ADC2_SHIFTER`] and
/// [`plan::I2S_ADC1_SHIFTER`]), cleared after the read.
pub fn errors() -> (u32, u32) {
    // SAFETY: status reads and write-1-to-clear of this module's flags
    let dma = unsafe { ral::dma::DMA::instance() };
    let es = dma.ES.read();
    if es != 0 {
        dma.CERR.write(I2S_DMA_CH as u8);
    }
    let f = flexio2();
    let err = ral::read_reg!(ral::flexio, f, SHIFTERR)
        & ((1 << plan::I2S_ADC2_SHIFTER) | (1 << plan::I2S_ADC1_SHIFTER));
    if err != 0 {
        ral::write_reg!(ral::flexio, f, SHIFTERR, err);
    }
    (es, err)
}

// --- the radio's transmit bit port ------------------------------------------------------------

const RADIO_RING_WORDS: usize = 1024;

/// A build-time number (`OSRF_RACK_*` knobs).
pub(crate) const fn parse_u32(b: &[u8]) -> u32 {
    let mut i = 0;
    let mut n = 0u32;
    while i < b.len() {
        assert!(
            b[i] >= b'0' && b[i] <= b'9',
            "an OSRF_RACK_* knob must be a plain number"
        );
        n = n * 10 + (b[i] - b'0') as u32;
        i += 1;
    }
    n
}

/// Words the port lets the pump run ahead of the air (`write` waits above this).  The input is
/// a capture behind the rate matcher, the Teensy rack's slave-input case, so its numbers:
/// 24 words, sends zeros until 16 are queued (`profiles/teensy41_audio_app` main.rs,
/// `TX_FILL_WORDS` / `PRIME_WORDS`: a capture delivers a block every 333 us and the pump waits
/// for it; 8 words underran ~20 times a minute there).  Here 12 (2026-10-25): the matcher's
/// reservoir already absorbs the capture's block steps, so the ring only covers the pump's
/// jitter; 24 cost ~0.47 ms end to end (standard 3.76 -> 3.29 ms at 8 words), 8 underran 131
/// times in 32 min on this rack, 12 none in 31 min.  `OSRF_RACK_TX_FILL=<words>`.  The tone
/// source fills on demand: 8 and 6.
const TX_FILL_WORDS: usize = if crate::INPUT_TONE {
    8
} else {
    match option_env!("OSRF_RACK_TX_FILL") {
        Some(v) => parse_u32(v.as_bytes()) as usize,
        None => 12,
    }
};
const PRIME_WORDS: usize = if crate::INPUT_TONE {
    6
} else {
    TX_FILL_WORDS * 2 / 3
};
const _: () = assert!(TX_FILL_WORDS >= 2 && TX_FILL_WORDS < RADIO_RING_WORDS);

// The radio's words go out through eDMA channel [`TX_CH`] from a small circular buffer of two
// halves, [`HALF_WORDS`] each, with one fixed TCD: SLAST wraps the source, the half-way and
// major-loop interrupts refill the half the DMA just finished from the software ring (zeros when
// it is empty), and DREQ clears the channel's request at every wrap until the interrupt
// re-enables it.  So:
//
// * software never writes the TCD while the channel can run: it is written only with the
//   request off and the channel idle ([`prime`]); the running channel is only re-enabled (SERQ).
//   (The 2026-10-22 scatter/gather version patched the live TCD and re-primed it after a false
//   stop; its TCD was found corrupted, NBYTES 0 and DADDR 0x8056_0360, the channel hung on that
//   write and the whole eDMA with it, the I2S channel included.)
// * a late interrupt cannot replay old blocks: at the wrap the DMA stops until the interrupt has
//   refilled both halves; meanwhile the shifter repeats its last word (counted in SHIFTERR).
const TX_CH: usize = 3;
/// Half the hardware buffer: the interrupt runs once per half.  An underrun is the interrupt
/// finding fewer than a half's words queued, so the halves are small: 24 fill words, 4 (129 us).
/// `OSRF_RACK_TX_HALF=<words>`.
const HALF_WORDS: usize = match option_env!("OSRF_RACK_TX_HALF") {
    Some(v) => parse_u32(v.as_bytes()) as usize,
    None if TX_FILL_WORDS / 6 >= 2 => TX_FILL_WORDS / 6,
    None => 2,
};
const HW_WORDS: usize = 2 * HALF_WORDS;
/// The software ring's share of [`TX_FILL_WORDS`] once the DMA runs (at least a half, so the
/// interrupt always finds a half's worth when the pump keeps up).
const SOFT_WORDS: usize = TX_FILL_WORDS - HW_WORDS;
const START_WORDS: usize = if PRIME_WORDS > HW_WORDS { PRIME_WORDS } else { HW_WORDS };
const _: () = assert!(HALF_WORDS >= 2 && SOFT_WORDS >= HALF_WORDS && HW_WORDS <= 256);
/// The buffer and the probe word, one MPU region.
const DMA_REGION: usize = 2048;

#[repr(C)]
struct Payload {
    buf: [u32; HW_WORDS],
    probe: u32,
}
const _: () = assert!(core::mem::size_of::<Payload>() <= DMA_REGION);

/// Uncached (MPU region `m4::mpu_region::TX_RING`, [`tx_mpu`]) OCRAM the DMA reads.
#[repr(C, align(2048))]
struct TxMemory(UnsafeCell<MaybeUninit<Payload>>);
// SAFETY: the DMA reads the buffer; the interrupt and `prime` (with the request off) write it
unsafe impl Sync for TxMemory {}
#[link_section = ".uninit.osrf_radio_dma"]
static TX_MEMORY: TxMemory = TxMemory(UnsafeCell::new(MaybeUninit::uninit()));

fn payload() -> *mut Payload {
    TX_MEMORY.0.get().cast()
}
fn buf_ptr() -> *mut u32 {
    // SAFETY: a field of the static
    unsafe { core::ptr::addr_of_mut!((*payload()).buf).cast() }
}
fn probe_ptr() -> *mut u32 {
    // SAFETY: a field of the static
    unsafe { core::ptr::addr_of_mut!((*payload()).probe) }
}
fn dma() -> ral::dma::DMA {
    // SAFETY: channel TX_CH's registers are this module's (and the shared status registers,
    // which are written one channel at a time)
    unsafe { ral::dma::DMA::instance() }
}
fn shiftbuf() -> u32 {
    core::ptr::addr_of!(flexio2().SHIFTBUFBIS[plan::RADIO_SHIFTER]) as u32
}

/// MPU region `m4::mpu_region::TX_RING` over [`TX_MEMORY`]: normal, not cacheable, shareable, never executed.  Before the
/// data cache is turned on.
pub fn tx_mpu(mpu: &mut cortex_m::peripheral::MPU) {
    // SAFETY: the MPU off while the region is written, then on as it was; nothing else uses it
    unsafe {
        let ctrl = mpu.ctrl.read();
        mpu.ctrl.write(0);
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
        mpu.rnr.write(crate::m4::mpu_region::TX_RING);
        mpu.rbar.write(payload() as u32);
        const SIZE: u32 = (DMA_REGION.trailing_zeros() - 1) << 1;
        mpu.rasr.write((1 << 28) | (0b011 << 24) | (0b001 << 19) | (1 << 18) | SIZE | 1);
        mpu.ctrl.write(if ctrl & 1 != 0 { ctrl } else { 0b101 });
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    }
}

const CSR_INTMAJOR: u16 = 1 << 1;
const CSR_INTHALF: u16 = 1 << 2;
const CSR_DREQ: u16 = 1 << 3;
const CSR_ACTIVE: u16 = 1 << 6;
const CSR_DONE: u16 = 1 << 7;

/// Write the channel's TCD: the buffer to `destination`, one word a request, wrapping.  Only with
/// its request off and the channel idle.
fn write_tcd(destination: u32) {
    let d = dma();
    d.CERQ.write(TX_CH as u8);
    while d.TCD[TX_CH].TCD_CSR.read() & CSR_ACTIVE != 0 {}
    d.CDNE.write(TX_CH as u8);
    d.CINT.write(TX_CH as u8);
    d.CERR.write(TX_CH as u8);
    let t = &d.TCD[TX_CH];
    t.TCD_CSR.write(0);
    t.TCD_SADDR.write(buf_ptr() as u32);
    t.TCD_SOFF.write(4);
    t.TCD_ATTR.write((2 << 8) | 2); // SSIZE = DSIZE = 32 bits
    t.TCD_NBYTES_MLNO.write(4);
    t.TCD_SLAST.write(((HW_WORDS * 4) as u32).wrapping_neg());
    t.TCD_DADDR.write(destination);
    t.TCD_DOFF.write(0);
    t.TCD_CITER_ELINKNO.write(HW_WORDS as u16);
    t.TCD_BITER_ELINKNO.write(HW_WORDS as u16);
    t.TCD_DLASTSGA.write(0);
    t.TCD_CSR.write(CSR_DREQ | CSR_INTHALF | CSR_INTMAJOR);
    cortex_m::asm::dsb();
}

/// Software-trigger a whole loop into the probe word with the interrupt masked: each word in
/// order, the source wrapped and the request cleared at the end (DREQ), the DONE flag set.
fn tx_dma_selftest() -> bool {
    let d = dma();
    cortex_m::peripheral::NVIC::mask(interrupt::DMA3_DMA19);
    let mux = unsafe { ral::dmamux::DMAMUX::instance() };
    mux.CHCFG[TX_CH].write(0);
    write_tcd(probe_ptr() as u32);
    for i in 0..HW_WORDS {
        unsafe { core::ptr::write_volatile(buf_ptr().add(i), 0x5A00_0000 | (i as u32 + 1)) };
    }
    cortex_m::asm::dsb();
    for i in 0..HW_WORDS {
        d.SSRT.write(TX_CH as u8);
        let t = crate::time::now_us();
        while unsafe { core::ptr::read_volatile(probe_ptr()) } != 0x5A00_0000 | (i as u32 + 1) {
            if crate::time::now_us().wrapping_sub(t) > 200 {
                return false;
            }
        }
        while d.TCD[TX_CH].TCD_CSR.read() & CSR_ACTIVE != 0 {
            if crate::time::now_us().wrapping_sub(t) > 200 {
                return false;
            }
        }
        if i + 1 == HALF_WORDS && d.INT.read() & (1 << TX_CH) == 0 {
            return false; // the half-way interrupt flag
        }
    }
    let ok = d.ES.read() == 0
        && d.TCD[TX_CH].TCD_CSR.read() & CSR_DONE != 0
        && d.TCD[TX_CH].TCD_SADDR.read() == buf_ptr() as u32
        && d.TCD[TX_CH].TCD_NBYTES_MLNO.read() == 4
        && d.TCD[TX_CH].TCD_DADDR.read() == probe_ptr() as u32;
    d.CINT.write(TX_CH as u8);
    d.CDNE.write(TX_CH as u8);
    ok
}

static PRIMED: AtomicBool = AtomicBool::new(false);
static SHIFT_ERRORS: AtomicU32 = AtomicU32::new(0);
static ISR_CALLS: AtomicU32 = AtomicU32::new(0);
/// Radio DMA interrupts so far (the reset note).
pub fn isr_calls() -> u32 {
    ISR_CALLS.load(Ordering::Relaxed)
}

struct Ring {
    buf: [u32; RADIO_RING_WORDS],
    head: usize,
    tail: usize,
    len: usize,
    /// Words handed to the DMA buffer, underruns (zeros put in for want of a word), late wraps
    /// (the half-way interrupt not served before the major loop ended).
    words: u32,
    underruns: u32,
    stops: u32,
    /// The first half has been refilled since the last wrap.
    half0_done: bool,
}

impl Ring {
    const fn new() -> Self {
        Ring {
            buf: [0; RADIO_RING_WORDS],
            head: 0,
            tail: 0,
            len: 0,
            words: 0,
            underruns: 0,
            stops: 0,
            half0_done: false,
        }
    }
    fn push(&mut self, w: u32) {
        self.buf[self.tail] = w;
        self.tail = (self.tail + 1) % RADIO_RING_WORDS;
        self.len += 1;
    }
    fn pop(&mut self) -> Option<u32> {
        if self.len == 0 {
            return None;
        }
        let w = self.buf[self.head];
        self.head = (self.head + 1) % RADIO_RING_WORDS;
        self.len -= 1;
        Some(w)
    }
    /// Half `h` of the DMA buffer from the ring, zeros where it runs out.
    fn fill(&mut self, h: usize) {
        for i in 0..HALF_WORDS {
            let w = match self.pop() {
                Some(w) => w,
                None => {
                    self.underruns = self.underruns.wrapping_add(1);
                    0
                }
            };
            // SAFETY: in bounds; the DMA is in the other half (or stopped)
            unsafe { core::ptr::write_volatile(buf_ptr().add(h * HALF_WORDS + i), w) };
        }
        self.words = self.words.wrapping_add(HALF_WORDS as u32);
    }
}

static RING: Mutex<RefCell<Ring>> = Mutex::new(RefCell::new(Ring::new()));

/// The port's ring for the reset note: words, underruns, level, stops, primed; zeros if the
/// ring is borrowed (a fault inside the port).
pub fn note_state() -> (u32, u32, u32, u32, bool) {
    critical_section::with(|cs| match RING.borrow(cs).try_borrow() {
        Ok(r) => (r.words, r.underruns, r.len as u32, r.stops, PRIMED.load(Ordering::Relaxed)),
        Err(_) => (0, 0, 0, 0, PRIMED.load(Ordering::Relaxed)),
    })
}

/// Half-way: the first half went out, refill it.  Major loop: the second half went out (and the
/// first too if its half-way interrupt was folded into this one), the source wrapped and DREQ
/// cleared the request: refill, then the request back on.
#[imxrt_rt::interrupt]
fn DMA3_DMA19() {
    let d = dma();
    if d.INT.read() & (1 << TX_CH) == 0 {
        return;
    }
    d.CINT.write(TX_CH as u8);
    ISR_CALLS.fetch_add(1, Ordering::Relaxed);
    if !PRIMED.load(Ordering::Relaxed) {
        return;
    }
    let wrapped = d.TCD[TX_CH].TCD_CSR.read() & CSR_DONE != 0;
    critical_section::with(|cs| {
        let mut r = RING.borrow(cs).borrow_mut();
        if !wrapped {
            // only while the DMA is in the second half: a major loop that completed between
            // this handler's CINT and its DONE read raises the flag again after the re-enable,
            // with the DMA back in the first half, which must not be refilled again
            if !r.half0_done && d.TCD[TX_CH].TCD_CITER_ELINKNO.read() as usize <= HALF_WORDS {
                r.fill(0);
                r.half0_done = true;
            }
            return;
        }
        if !r.half0_done {
            // the half-way interrupt was folded into this one: late
            r.stops = r.stops.wrapping_add(1);
            r.fill(0);
        }
        r.fill(1);
        r.half0_done = false;
        d.CDNE.write(TX_CH as u8);
        // the shifter may already have asked for the next word: the request off at the wrap
        // means it waited; it is counted by the shifter's error flag, not here
        cortex_m::asm::dsb();
        d.SERQ.write(TX_CH as u8);
    });
}

/// Fill both halves from the ring, write the TCD and start the channel: once, with the request
/// off (the stream's first words).
fn prime(r: &mut Ring) {
    write_tcd(shiftbuf());
    r.fill(0);
    r.fill(1);
    r.half0_done = false;
    cortex_m::asm::dsb();
    ral::write_reg!(ral::flexio, flexio2(), SHIFTERR, 1 << plan::RADIO_SHIFTER);
    PRIMED.store(true, Ordering::Relaxed);
    // below the watchdog's interrupt (priority 0)
    unsafe {
        let mut cp = cortex_m::Peripherals::steal();
        cp.NVIC.set_priority(interrupt::DMA3_DMA19, 0x40);
        cortex_m::peripheral::NVIC::unmask(interrupt::DMA3_DMA19)
    };
    dma().SERQ.write(TX_CH as u8);
    ral::modify_reg!(ral::flexio, flexio2(), SHIFTSDEN, |v| v | (1 << plan::RADIO_SHIFTER));
}

pub struct FlexIoTx;

impl FlexIoTx {
    pub fn new() -> Self {
        // the shifter's DMA request off until `prime`
        ral::modify_reg!(ral::flexio, flexio2(), SHIFTSDEN, |v| v & !(1 << plan::RADIO_SHIFTER));
        // SAFETY: the (zeroed) buffer before the DMA reads it
        unsafe { core::ptr::write_bytes(payload().cast::<u8>(), 0, core::mem::size_of::<Payload>()) };
        assert!(tx_dma_selftest(), "radio DMA ring self-test failed; RF remains off");
        write_tcd(shiftbuf());
        let mux = unsafe { ral::dmamux::DMAMUX::instance() };
        // FlexIO2 shifter 0/1 request (shifter 2/3 is the I2S's, 5)
        mux.CHCFG[TX_CH].write((1 << 31) | 4);
        defmt::info!(
            "radio DMA: {} word ring ({} per interrupt), one fixed TCD, stops at the wrap until refilled: RAM self-test passed; RF still off",
            HW_WORDS,
            HALF_WORDS
        );
        FlexIoTx
    }

    /// Radio shifter underflows (the shifter repeated its last word) since the stream started.
    pub fn shift_errors() -> u32 {
        let f = flexio2();
        let err = ral::read_reg!(ral::flexio, f, SHIFTERR) & (1 << plan::RADIO_SHIFTER);
        if PRIMED.load(Ordering::Relaxed) && err != 0 {
            SHIFT_ERRORS.fetch_add(1, Ordering::Relaxed);
            ral::write_reg!(ral::flexio, f, SHIFTERR, err);
        }
        SHIFT_ERRORS.load(Ordering::Relaxed)
    }

    /// Words handed to the DMA, underrun words, words queued (ring and DMA buffer), late wraps.
    pub fn stats() -> (u32, u32, usize, u32) {
        critical_section::with(|cs| {
            let r = RING.borrow(cs).borrow();
            let hw = if PRIMED.load(Ordering::Relaxed) { HW_WORDS } else { 0 };
            (r.words, r.underruns, r.len + hw, r.stops)
        })
    }
}

/// A `write` that saw the ring take no word for [`STALL_US`]: the chip's data clock has
/// stopped (it reset or left TX), so the radio adapter's read-back can look at it instead of the
/// pump waiting here until the watchdog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stalled;
/// The ring holds ~0.4 ms of air ([`TX_FILL_WORDS`]); 20 ms without one word taken is no clock.
const STALL_US: u32 = 20_000;
/// `write`s that gave up with [`Stalled`] since boot.
pub static TX_STALLS: AtomicU32 = AtomicU32::new(0);
/// The radio adapter's `set_discard`: words dropped while it sets the chip up again, and how many.
static TX_DISCARD: AtomicBool = AtomicBool::new(false);
pub static TX_DISCARDED: AtomicU32 = AtomicU32::new(0);
/// The radio adapter's `set_silent` (the operator's RF switch off), and the words it dropped.
static TX_SILENT: AtomicBool = AtomicBool::new(false);
pub static TX_SILENCED: AtomicU32 = AtomicU32::new(0);

impl osrf_stream::phy::BitPort for FlexIoTx {
    type Error = Stalled;

    async fn write(&mut self, words: &[u32]) -> Result<(), Self::Error> {
        // the radio is being set up again: these words would wait on a chip that does not clock
        // (no watchdog feed either: a set-up that never ends still resets the rack)
        if TX_DISCARD.load(Ordering::Relaxed) {
            TX_DISCARDED.fetch_add(words.len() as u32, Ordering::Relaxed);
            return Ok(());
        }
        // RF switched off on purpose: the chip holds READY and clocks nothing; the pump is alive
        // (it keeps its pace from the input), so its calls feed the watchdog
        if TX_SILENT.load(Ordering::Relaxed) {
            TX_SILENCED.fetch_add(words.len() as u32, Ordering::Relaxed);
            crate::radio_off::feed();
            return Ok(());
        }
        let mut at = 0;
        // (the clock is read only while the ring takes nothing, and then every 64th look)
        let mut idle = 0u32;
        let mut since = None;
        while at < words.len() {
            let n = critical_section::with(|cs| {
                let mut r = RING.borrow(cs).borrow_mut();
                let primed = PRIMED.load(Ordering::Relaxed);
                let limit = if primed { SOFT_WORDS } else { TX_FILL_WORDS };
                let n = limit.saturating_sub(r.len).min(words.len() - at);
                for w in &words[at..at + n] {
                    r.push(*w);
                }
                at += n;
                if !primed && r.len >= START_WORDS {
                    prime(&mut r);
                    if FIRST_PRIME_US.load(Ordering::Relaxed) == 0 {
                        FIRST_PRIME_US.store(crate::time::now_us().max(1), Ordering::Relaxed);
                    }
                }
                n
            });
            if at < words.len() {
                if n != 0 {
                    idle = 0;
                    since = None;
                } else {
                    idle = idle.wrapping_add(1);
                    if idle % 64 == 0 {
                        let now = crate::time::now_us();
                        match since {
                            None => since = Some(now),
                            Some(t) if now.wrapping_sub(t) >= STALL_US => {
                                TX_STALLS.fetch_add(1, Ordering::Relaxed);
                                return Err(Stalled);
                            }
                            Some(_) => {}
                        }
                    }
                }
                embassy_futures::yield_now().await;
            }
        }
        // the watchdog is fed for words the air took, not for calls: a pump that only gets
        // `Stalled` back (a radio that never clocks again) still resets the rack
        crate::radio_off::feed();
        Ok(())
    }

    async fn read(&mut self, _: &mut [u32]) -> Result<usize, Self::Error> {
        core::future::pending().await
    }
    fn set_discard(&mut self, on: bool) {
        TX_DISCARD.store(on, Ordering::Relaxed);
    }
    fn set_silent(&mut self, on: bool) {
        TX_SILENT.store(on, Ordering::Relaxed);
    }
}
