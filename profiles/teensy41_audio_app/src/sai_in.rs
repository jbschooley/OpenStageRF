// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Teensy Audio Shield's SGTL5000 as the rack's stereo input: SAI1
//! receives I2S (32-bit slots, 24-bit samples MSB first) with the codec as
//! bus master, its 12.288 MHz MCLK coming from PLL4 through the SAI1 clock
//! root on pin 23.  The receive FIFO's request interrupt drains the FIFO
//! into a word ring; [`SaiIn`] hands out one 16-frame block at a time.
//!
//! Pins (shield beside the board, not stacked: the shield's SD socket and
//! flash footprint sit on the radio's SPI, CS and nIRQ pins): 23 MCLK,
//! 21 BCLK, 20 LRCLK, 8 data from the codec, 18/19 I2C.

use crate::{bsp, hal, interrupt, ral};
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use embassy_sync::waitqueue::AtomicWaker;
use hal::iomuxc;
use osrf_audio::io::AudioSource;
use osrf_audio::MixBlock;

/// Words the ring holds: 4096 = 64 blocks = 21 ms at 48 kHz stereo.
const RING_WORDS: usize = 4096;
/// One block: 16 frames of two 32-bit words.
const BLOCK_WORDS: usize = osrf_audio::GROUPS_PER_BLOCK * osrf_codec::GROUP * 2;

struct Ring(core::cell::UnsafeCell<[u32; RING_WORDS]>);
// SAFETY: the interrupt writes at `WR`, the reader reads below it; the indices are atomics.
unsafe impl Sync for Ring {}
// in OCRAM (the BSP's `.uninit`), not the tight DTCM; nothing reads it before the
// interrupt has written it
#[link_section = ".uninit.osrf_sai_ring"]
static RING: Ring = Ring(core::cell::UnsafeCell::new([0; RING_WORDS]));
/// Words the interrupt has written, and the reader's position (for the wake test).
static WR: AtomicUsize = AtomicUsize::new(0);
static RD: AtomicUsize = AtomicUsize::new(0);
/// Word count at the last FIFO (re)start: frames begin on its parity.
static ORIGIN: AtomicUsize = AtomicUsize::new(0);
static WAKER: AtomicWaker = AtomicWaker::new();
/// The write index the reader waits for (a block's end, or with `read_group` a group's):
/// the interrupt wakes it once the ring has reached it.
static WAKE_AT: AtomicUsize = AtomicUsize::new(0);
/// Bench: FIFO overruns (the interrupt came too late), interrupts, words.
pub static OVERRUNS: AtomicU32 = AtomicU32::new(0);
pub static IRQS: AtomicU32 = AtomicU32::new(0);
pub static WORDS: AtomicU32 = AtomicU32::new(0);
/// Bench: blocks the reader found already waiting (no wait) and blocks it waited for.
pub static READY: AtomicU32 = AtomicU32::new(0);
pub static WAITED: AtomicU32 = AtomicU32::new(0);
/// Bench: the first four raw words of the last block read (L0 R0 L1 R1) and the blocks read.
pub static LAST_WORDS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// Reads that found the ring a lap behind and started over near the write side (a 42 ms cut).
pub static RESTARTS: AtomicU32 = AtomicU32::new(0);
/// Bench: discontinuities in the raw SAI samples (second difference over 8x the previous
/// block's largest and over 20 000), before the rate matcher; and the last one's
/// (channel << 8 | index, d2).
pub static STEPS: AtomicU32 = AtomicU32::new(0);
pub static STEP_LAST: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
pub static BLOCKS: AtomicU32 = AtomicU32::new(0);
/// Bench, capture to air: DWT cycles at the last interrupt (its newest word was then fresh),
/// and at the last block take with how old (cycles) that block's last sample was then: the
/// time since that interrupt plus the frames that came in after it.  The port's write for the
/// block finishes the measurement (`TAKE_PENDING`).
pub static LAST_IRQ_CYC: AtomicU32 = AtomicU32::new(0);
pub static TAKE_CYC: AtomicU32 = AtomicU32::new(0);
pub static TAKE_AGE_CYC: AtomicU32 = AtomicU32::new(0);
pub static TAKE_PENDING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
const CYC_PER_FRAME: u32 = bsp::board::ARM_FREQUENCY / 48_000;
pub fn backlog_words() -> usize {
    WR.load(Ordering::Relaxed).wrapping_sub(RD.load(Ordering::Relaxed))
}

fn sai1() -> ral::sai::SAI1 {
    // SAFETY: the SAI1 register block; this module is its only user
    unsafe { ral::sai::SAI1::instance() }
}

/// PLL4 at 24 MHz x (28 + 672/1000) = 688.128 MHz; the SAI1 root divides
/// by 4 x 14 = 56: 12.288 MHz = 256 x 48 kHz.  (The Teensy Audio
/// Library's numbers for 48 kHz.)
const PLL4_DIV_SELECT: u32 = 28;
const PLL4_NUM: u32 = 672_000;
/// Fine enough to steer the audio clock (1 in 10^6 of 24 MHz: ~0.035 ppm of 688 MHz).
const PLL4_DENOM: u32 = 1_000_000;

/// The rack is the I2S master (`OSRF_RACK_I2S_MASTER=1` at build), as the product rack is:
/// SAI1 drives BCLK (21) and LRCLK (20) from its own audio PLL, steered to the radio's rate
/// ([`set_rate_ppm`]), and the input (a USB bridge, later the ADC) follows.  Otherwise the
/// codec or the bridge drives them and a rate matcher bridges the two clocks.  The PCM1863
/// (`[audio] input = "pcm1863"`) has no clock of its own, so that input is always the master case.
pub const MASTER: bool = crate::INPUT_PCM1863
    || match option_env!("OSRF_RACK_I2S_MASTER") {
        Some(v) => v.len() == 1 && v.as_bytes()[0] == b'1',
        None => false,
    };
/// RCR2 BCP, see `start`.  `OSRF_RACK_SAI_BCP=0|1` at build overrides it (bench).
const BCP: u32 = match option_env!("OSRF_RACK_SAI_BCP") {
    Some(v) => crate::parse_u32(v.as_bytes()),
    // As master, BCP 0: with 1 the SAI sampled the slave's data on the edge it changed on
    // and every sample came in scrambled (a 1 kHz tone through the chain at -32 dB SNR,
    // heard as static; with 0, +5..8 dB and aligned words, 2026-09-30; the USB bridge).  As
    // slave to the SGTL5000, 1 as before.  To the PCM1863, 1: BCP 1 drives LRCLK on BCLK's
    // falling edge and samples data on the rising one, which is what the ADC's slave timing
    // asks for (TI SLAS831D 7.11: LRCK set up 50 ns before BCK rising, DOUT valid -10..40 ns
    // around BCK falling, so a falling-edge sample can catch the next bit).
    None => (!MASTER || crate::INPUT_PCM1863) as u32,
};
const _: () = assert!(BCP <= 1);

/// Run the audio clock at 48 kHz × (1 + ppm·10⁻⁶): PLL4's fraction, live (the i.MX RT audio PLL
/// takes a new NUM without a relock).
pub fn set_rate_ppm(ppm: i32) {
    set_rate_ppm_fine(ppm as f32);
}
/// [`set_rate_ppm`] at the fraction's own resolution (one count of NUM is ~0.035 ppm): the
/// pack's DAC trim writes its demand as it is.  Whether the register changed (an unchanged
/// value is not written again).
pub fn set_rate_ppm_fine(ppm: f32) -> bool {
    let ratio = (PLL4_DIV_SELECT as f64 + PLL4_NUM as f64 / PLL4_DENOM as f64) * (1.0 + ppm as f64 * 1e-6);
    let num = ((ratio - PLL4_DIV_SELECT as f64) * PLL4_DENOM as f64) as u32;
    if LAST_NUM.swap(num, Ordering::Relaxed) == num {
        return false;
    }
    // SAFETY: one register of the audio PLL, which only this module uses
    let a = unsafe { ral::ccm_analog::CCM_ANALOG::instance() };
    ral::write_reg!(ral::ccm_analog, a, PLL_AUDIO_NUM, num);
    RATE_PPM.store(if ppm >= 0.0 { (ppm + 0.5) as i32 } else { (ppm - 0.5) as i32 }, Ordering::Relaxed);
    true
}
/// The audio clock's current offset from 48 kHz (ppm, rounded), as last set.
pub static RATE_PPM: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
/// The NUM last written (none yet: every value is new).
static LAST_NUM: AtomicU32 = AtomicU32::new(u32::MAX);
/// The least backlog (words) left in the ring after a block was taken, since the last swap:
/// what the rack's clock trim holds at a small margin.
pub static BACKLOG_MIN: AtomicUsize = AtomicUsize::new(usize::MAX);
/// Words in the receive FIFO that raise the interrupt.  Every word waits here until then, so
/// this is latency: 16 (half a block, until 2026-10-01) left samples up to 167 us in the FIFO
/// and made the ring's backlog move in 8-frame steps.  `OSRF_RACK_SAI_WATERMARK=<words>`.
const FIFO_WATERMARK: u32 = match option_env!("OSRF_RACK_SAI_WATERMARK") {
    Some(v) => crate::parse_u32(v.as_bytes()),
    None => 2,
};
const _: () = assert!(FIFO_WATERMARK >= 1 && FIFO_WATERMARK <= 32);
const SAI1_PRED: u32 = 4;
const SAI1_PODF: u32 = 14;
pub const MCLK_HZ: u32 = 12_288_000;

pub struct SaiIn {
    rd: usize,
    /// Bench: the previous block, for the step detector.
    prev: MixBlock,
    /// Whether any group of the block being read had to wait (`read_group`).
    group_waited: bool,
}

impl SaiIn {
    /// Pins and clocks; `start` then runs the receiver.  Split so the profile can log
    /// between the steps (a step that spins with no yield starves the USB logger).
    pub fn new(
        mclk: &mut bsp::pins::t41::P23,
        bclk: &mut bsp::pins::t41::P21,
        lrclk: &mut bsp::pins::t41::P20,
        data: &mut bsp::pins::t41::P8,
    ) -> Self {
        use crate::clk_pad::{self, Load};
        // the pads' drive and slew: `clk_pad` (OSRF_CLK_PAD); as master the clocks go to the
        // PCM1863 or a bridge's GPIO, MCLK to the SGTL5000 (or a bridge, which may take it)
        const MCLK_OUT: iomuxc::Config = clk_pad::out(Load::SgtlMclk);
        const CLK_OUT: iomuxc::Config = clk_pad::out(Load::Slave20ns);
        const IN: iomuxc::Config = iomuxc::Config::zero().set_hysteresis(iomuxc::Hysteresis::Enabled);
        // the Studio ADC takes no MCLK (`studio_adc.rs`): the pad is driven only by the default
        const MCLK_PAD: bool = !crate::INPUT_PCM1863 || clk_pad::drive_unused_mclk();
        if MCLK_PAD {
            iomuxc::configure(mclk, MCLK_OUT);
        }
        iomuxc::configure(bclk, if MASTER { CLK_OUT } else { IN });
        iomuxc::configure(lrclk, if MASTER { CLK_OUT } else { IN });
        iomuxc::configure(data, IN);
        if MCLK_PAD {
            iomuxc::sai::prepare::<iomuxc::consts::U1, _>(mclk);
        }
        iomuxc::sai::prepare::<iomuxc::consts::U1, _>(bclk);
        iomuxc::sai::prepare::<iomuxc::consts::U1, _>(lrclk);
        iomuxc::sai::prepare::<iomuxc::consts::U1, _>(data);
        SaiIn { rd: 0, prev: MixBlock::SILENCE, group_waited: false }
    }
    /// PLL4 and the SAI1 clock root, MCLK out.
    pub fn clocks(&mut self, ccm: &mut ral::ccm::CCM, ccm_analog: &mut ral::ccm_analog::CCM_ANALOG) {
        sai1_clocks(ccm, ccm_analog);
    }
    /// The receiver itself and its interrupt.
    pub fn start(&mut self) {
        let s = sai1();
        ral::write_reg!(ral::sai, s, RCSR, SR: 1);
        ral::write_reg!(ral::sai, s, RCSR, 0);
        // interrupt at RFW + 1 words in the 32-word FIFO
        ral::write_reg!(ral::sai, s, RCR1, RFW: FIFO_WATERMARK - 1);
        // bit clock and frame sync from the codec (slave), sample on the rising edge; as
        // master, BCLK = MCLK / (2 (DIV + 1)) = 12.288 MHz / 4 = 3.072 MHz = 64 fs, driven here
        let bcd = MASTER as u32;
        // bit clock polarity: see `BCP`
        ral::write_reg!(ral::sai, s, RCR2, SYNC: 0, BCP: BCP, MSEL: 1, BCD: bcd, DIV: 1);
        ral::write_reg!(ral::sai, s, RCR3, RCE: 1);
        // two 32-bit words a frame, MSB first, frame sync a bit early and active low: I2S
        ral::write_reg!(ral::sai, s, RCR4, FRSZ: 1, SYWD: 31, MF: 1, FSE: 1, FSP: 1, FSD: bcd);
        ral::write_reg!(ral::sai, s, RCR5, WNW: 31, W0W: 31, FBT: 31);
        ral::write_reg!(ral::sai, s, RMR, 0);
        ORIGIN.store(0, Ordering::Relaxed);
        ral::write_reg!(ral::sai, s, RCSR, RE: 1, FR: 1, FRIE: 1, FEIE: 1);
        // SAFETY: the handler below
        unsafe { cortex_m::peripheral::NVIC::unmask(interrupt::SAI1) };
    }
    /// Words waiting in the ring.
    pub fn backlog(&self) -> usize {
        WR.load(Ordering::Acquire).wrapping_sub(self.rd)
    }
}

/// PLL4 and the SAI1 clock root, MCLK out on pin 23 (the rack's capture and the pack's DAC feed).
pub fn sai1_clocks(ccm: &mut ral::ccm::CCM, ccm_analog: &mut ral::ccm_analog::CCM_ANALOG) {
    {
        use hal::ccm::analog::pll4;
        use hal::ccm::clock_gate;
        clock_gate::sai::<1>().set(ccm, clock_gate::OFF);
        pll4::reconfigure(ccm_analog, PLL4_DIV_SELECT, PLL4_NUM, PLL4_DENOM, pll4::PostDivider::U1);
        ral::modify_reg!(ral::ccm, ccm, CSCMR1, SAI1_CLK_SEL: 2);
        ral::modify_reg!(ral::ccm, ccm, CS1CDR, SAI1_CLK_PRED: SAI1_PRED - 1, SAI1_CLK_PODF: SAI1_PODF - 1);
        clock_gate::sai::<1>().set(ccm, clock_gate::ON);
    }
    {
        // the SAI1 root out on the MCLK pin
        // SAFETY: IOMUXC_GPR, one field of GPR1
        let gpr = unsafe { ral::iomuxc_gpr::IOMUXC_GPR::instance() };
        ral::modify_reg!(ral::iomuxc_gpr, gpr, GPR1, SAI1_MCLK_DIR: 1, SAI1_MCLK1_SEL: 0);
    }
}

#[imxrt_rt::interrupt]
fn SAI1() {
    #[cfg(osrf_pack)]
    {
        crate::sai_out::on_irq();
        return;
    }
    let s = sai1();
    IRQS.fetch_add(1, Ordering::Relaxed);
    let csr = ral::read_reg!(ral::sai, s, RCSR);
    if csr & ral::sai::RCSR::FEF::mask != 0 {
        // overrun: the FIFO restarts on the next frame, so the ring's frame parity does too
        OVERRUNS.fetch_add(1, Ordering::Relaxed);
        ral::modify_reg!(ral::sai, s, RCSR, FEF: 1, FR: 1);
        ORIGIN.store(WR.load(Ordering::Relaxed), Ordering::Relaxed);
    }
    let mut wr = WR.load(Ordering::Relaxed);
    let mut n = 0u32;
    loop {
        let rfr = ral::read_reg!(ral::sai, s, RFR[0]);
        let rfp = (rfr & ral::sai::RFR::RFP::mask) >> ral::sai::RFR::RFP::offset;
        let wfp = (rfr & ral::sai::RFR::WFP::mask) >> ral::sai::RFR::WFP::offset;
        if rfp == wfp {
            break;
        }
        let w = ral::read_reg!(ral::sai, s, RDR[0]);
        // SAFETY: the interrupt is the ring's only writer
        unsafe { core::ptr::write_volatile((*RING.0.get()).as_mut_ptr().add(wr % RING_WORDS), w) };
        wr = wr.wrapping_add(1);
        n += 1;
    }
    WORDS.fetch_add(n, Ordering::Relaxed);
    LAST_IRQ_CYC.store(cortex_m::peripheral::DWT::cycle_count(), Ordering::Relaxed);
    WR.store(wr, Ordering::Release);
    if (wr.wrapping_sub(WAKE_AT.load(Ordering::Relaxed)) as isize) >= 0 {
        WAKER.wake();
    }
}

#[derive(Debug, Clone, Copy)]
pub enum SaiError {}

impl SaiIn {
    /// Bench: the step detector on the raw block (see [`STEPS`]).
    fn step_check(&mut self, out: &MixBlock) {
        const N: usize = osrf_audio::GROUPS_PER_BLOCK * osrf_codec::GROUP;
        let at = |b: &[[i32; osrf_codec::GROUP]; osrf_audio::GROUPS_PER_BLOCK], n: usize| b[n / osrf_codec::GROUP][n % osrf_codec::GROUP] as i64;
        let mut worst = (0i64, 0usize, 0usize, 1i64);
        for (ch, (p, o)) in [(&self.prev.left, &out.left), (&self.prev.right, &out.right)].into_iter().enumerate() {
            let mut env = 1i64;
            for n in 2..N {
                env = env.max((at(p, n) - 2 * at(p, n - 1) + at(p, n - 2)).abs());
            }
            let (mut a, mut b) = (at(p, N - 2), at(p, N - 1));
            for n in 0..N {
                let v = at(o, n);
                let d2 = (v - 2 * b + a).abs();
                if d2 * worst.3 > worst.0 * env {
                    worst = (d2, ch, n, env);
                }
                a = b;
                b = v;
            }
        }
        if worst.0 > 8 * worst.3 && worst.0 > 20_000 {
            STEPS.fetch_add(1, Ordering::Relaxed);
            STEP_LAST[0].store(((worst.1 as u32) << 8) | worst.2 as u32, Ordering::Relaxed);
            STEP_LAST[1].store(worst.0.min(u32::MAX as i64) as u32, Ordering::Relaxed);
        }
        self.prev = *out;
    }
}

impl SaiIn {
    /// A block's start: frames on the origin's parity, a reader too far behind starts over.
    fn block_start(&mut self) {
        // frames start on the origin's parity
        let origin = ORIGIN.load(Ordering::Relaxed);
        if self.rd.wrapping_sub(origin) % 2 == 1 {
            self.rd = self.rd.wrapping_add(1);
        }
        // a reader that fell a ring behind starts over near the write side; as I2S master, so
        // does one more than 8 blocks behind (the ring fills while the radio configures, 23 ms
        // at one start, and the clock trim drains only ~48 words/s at its limit, 2026-09-30)
        let wr = WR.load(Ordering::Acquire);
        let behind_limit = if MASTER { 8 * BLOCK_WORDS } else { RING_WORDS - BLOCK_WORDS };
        if wr.wrapping_sub(self.rd) > behind_limit {
            RESTARTS.fetch_add(1, Ordering::Relaxed);
            let back = wr.wrapping_sub(BLOCK_WORDS * 2);
            self.rd = if back.wrapping_sub(origin) % 2 == 1 { back.wrapping_add(1) } else { back };
        }
        RD.store(self.rd, Ordering::Relaxed);
    }
    /// Until the ring holds `words` from the block's start; whether it had to wait.
    async fn wait_for(&self, words: usize) -> bool {
        let mut waited = false;
        let at = self.rd.wrapping_add(words);
        core::future::poll_fn(|cx| {
            if WR.load(Ordering::Acquire).wrapping_sub(self.rd) >= words {
                return core::task::Poll::Ready(());
            }
            WAKE_AT.store(at, Ordering::Relaxed);
            WAKER.register(cx.waker());
            if WR.load(Ordering::Acquire).wrapping_sub(self.rd) >= words {
                return core::task::Poll::Ready(());
            }
            waited = true;
            core::task::Poll::Pending
        })
        .await;
        waited
    }
    /// Frames `from..to` of the block into `out`.
    fn copy_frames(&self, out: &mut MixBlock, from: usize, to: usize) {
        for f in from..to {
            // SAFETY: below the interrupt's write index
            let (l, r) = unsafe {
                let p = (*RING.0.get()).as_ptr();
                (
                    core::ptr::read_volatile(p.add(self.rd.wrapping_add(2 * f) % RING_WORDS)),
                    core::ptr::read_volatile(p.add(self.rd.wrapping_add(2 * f + 1) % RING_WORDS)),
                )
            };
            // 24-bit samples, MSB first in the 32-bit slot
            out.left[f / osrf_codec::GROUP][f % osrf_codec::GROUP] = (l as i32) >> 8;
            out.right[f / osrf_codec::GROUP][f % osrf_codec::GROUP] = (r as i32) >> 8;
        }
    }
    /// A block's end, all of it read: the bench probes, and on to the next block.
    fn block_end(&mut self, out: &MixBlock, waited: bool) {
        if waited {
            WAITED.fetch_add(1, Ordering::Relaxed);
        } else {
            READY.fetch_add(1, Ordering::Relaxed);
        }
        self.step_check(out);
        for k in 0..4 {
            // SAFETY: as above
            let w = unsafe { core::ptr::read_volatile((*RING.0.get()).as_ptr().add(self.rd.wrapping_add(k) % RING_WORDS)) };
            LAST_WORDS[k].store(w, Ordering::Relaxed);
        }
        BLOCKS.fetch_add(1, Ordering::Relaxed);
        self.rd = self.rd.wrapping_add(BLOCK_WORDS);
        let after = WR.load(Ordering::Acquire).wrapping_sub(self.rd);
        BACKLOG_MIN.fetch_min(after, Ordering::Relaxed);
        let now = cortex_m::peripheral::DWT::cycle_count();
        // saturating: at start-up the ring can hold thousands of words, and before the first
        // interrupt the stamp is 0 (an overflow here panicked the rack at boot, 2026-10-01)
        let frames_after = (after as u32 / 2).saturating_mul(CYC_PER_FRAME);
        TAKE_AGE_CYC.store(now.wrapping_sub(LAST_IRQ_CYC.load(Ordering::Relaxed)).saturating_add(frames_after), Ordering::Relaxed);
        TAKE_CYC.store(now, Ordering::Relaxed);
        TAKE_PENDING.store(true, Ordering::Release);
        RD.store(self.rd, Ordering::Relaxed);
    }
}

impl AudioSource for SaiIn {
    type Error = SaiError;
    async fn read_block(&mut self, out: &mut MixBlock) -> Result<(), SaiError> {
        self.block_start();
        let waited = self.wait_for(BLOCK_WORDS).await;
        self.copy_frames(out, 0, osrf_audio::GROUPS_PER_BLOCK * osrf_codec::GROUP);
        self.block_end(out, waited);
        Ok(())
    }
    /// D49 S3: a group as soon as its 4 frames are in the ring.
    async fn read_group(&mut self, g: usize, out: &mut MixBlock) -> Result<(), SaiError> {
        if g == 0 {
            self.block_start();
            self.group_waited = false;
        }
        let g_words = osrf_codec::GROUP * 2;
        self.group_waited |= self.wait_for((g + 1) * g_words).await;
        self.copy_frames(out, g * osrf_codec::GROUP, (g + 1) * osrf_codec::GROUP);
        if g + 1 == osrf_audio::GROUPS_PER_BLOCK {
            self.block_end(out, self.group_waited);
        }
        Ok(())
    }
}
