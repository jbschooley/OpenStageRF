// SPDX-License-Identifier: AGPL-3.0-or-later
//! Rate matching between two sample clocks: an ADC or a console on one
//! crystal, the air on another (the Si4463's), a DAC on a third.
//!
//! [`RateMatcher`] is a small per-channel reservoir read through a
//! fractional-position cubic interpolator.  Blocks go in at the source's
//! rate, blocks come out at the consumer's rate, and the ratio between
//! them is trimmed by a slow loop on whatever the caller measures as
//! "how far ahead is the source" — the reservoir fill on a rack input,
//! the playout lead on a pack.  A few hundred ppm between crystals, or
//! the 1.7 % of a PCM1808 clocked from the RP2350's 12.5 MHz, both end
//! up as a constant ratio and a constant fill; nothing is dropped or
//! repeated.
//!
//! Cost: four multiply-adds per output sample per channel.  Latency: the
//! fill target, [`TARGET_FILL`] samples (250 µs at 48 kHz) — the price of
//! absorbing the 16-sample granularity of the blocks.  A rack whose ADC
//! and radio share one clock (§3.9) runs without the matcher and pays
//! nothing.

use crate::input::{ChannelBlock, SILENT_CHANNEL};
use crate::GROUPS_PER_BLOCK;
use osrf_codec::GROUP;

/// Samples per block per channel.
pub const BLOCK: usize = GROUPS_PER_BLOCK * GROUP;
/// Reservoir per channel, in samples (power of two).  Room above the
/// target for the first seconds, while the rate estimate is coarse.
pub const RING: usize = 256;
const _: () = assert!(RING.is_power_of_two());
/// Where the loop keeps the fill (measured after a pull) once the rate is
/// known: the next pull needs 16 × ratio + 3 samples whether or not the
/// source's next block has landed by then, so 20 is the floor; a
/// lower target would stall on the source's block phase.  While the count-based rate is still coarse (the first
/// [`ACQUIRE_BLOCKS`]) the target is [`ACQUIRE_FILL`], so the drift the
/// coarse estimate lets through cannot reach the bottom of the reservoir.
pub const TARGET_FILL: f32 = 20.0;
pub const ACQUIRE_FILL: f32 = 48.0;
/// Output blocks after which the rate estimate is good to ~60 ppm and the
/// fill target and gain drop to their steady values (2^14 ≈ 5.5 s).
pub const ACQUIRE_BLOCKS: u64 = 1 << 14;
/// Samples the cubic interpolator needs beyond the read position.
const MARGIN: usize = 3;
/// Largest ratio deviation followed (±2 %: covers the 12.5 MHz-clocked
/// PCM1808 with room).
const MAX_DEV: f32 = 0.02;
/// Fill-error gain per output block.  Input arrives 16 samples at a time,
/// so the fill carries a ±8-sample sawtooth the loop must not follow:
/// 1e-5 turns it into < 100 ppm of ratio wobble, below what pitch
/// perception notices.  The rate itself comes from counting and from a
/// slow integrator, not from this term.
const KP: f32 = 1.0e-5;
/// Gains while the counted rate is still coarse: the first
/// [`ACQUIRE_FAST_BLOCKS`] (0.3 s, wobble up to 0.8 %) and the rest of
/// acquisition (wobble under 0.1 %).
const KP_FAST: f32 = 1.0e-3;
const KP_ACQUIRE: f32 = 1.0e-4;
pub const ACQUIRE_FAST_BLOCKS: u64 = 1 << 10;
/// Integrator on the rate, active once acquired: removes the residual
/// the counted rate leaves (its block-phase bias) at a few ppm per
/// second, follows temperature drift after the count is frozen, and
/// makes the fill converge exactly.
const KI: f32 = 3.0e-10;
const MAX_INTEG: f32 = 2000e-6;
/// Largest correction the fill loop adds to the counted rate.
const MAX_CORR: f32 = 0.005;
/// Fill-error low-pass, per block.
const ALPHA: f32 = 1.0 / 64.0;
/// Blocks the count-based rate estimate needs before it is used
/// (quantisation 1/256 = 0.4 %), and the window after which it is frozen
/// (2^16 blocks ≈ 22 s, 15 ppm); from then on the integrator carries the
/// residual and follows crystal drift.
const EST_MIN: u64 = 256;
const EST_MAX: u64 = 1 << 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RateStats {
    /// Pulls with too little in the reservoir (the caller got silence).
    pub starved: u32,
    /// Pushes that had to discard old samples to make room.
    pub overflowed: u32,
    pub pushed: u32,
    pub pulled: u32,
}

pub struct RateMatcher<const N: usize> {
    ring: [[i32; RING]; N],
    /// Samples written so far (ring index = value % RING).
    head: u64,
    /// Read position in the same count, with a fraction.
    pos: u64,
    frac: f32,
    /// Input samples consumed per output sample: counted rate plus the
    /// fill correction.
    ratio: f32,
    rate: f32,
    /// Board-supplied physical clock ratio: software stalls must not be counted as drift.
    clock_ratio: Option<f32>,
    integ: f32,
    err_f: f32,
    /// Count-based rate estimate: (source progress, output samples) at
    /// the window start; `None` until the first pull.
    reference: Option<(u64, u64)>,
    out_samples: u64,
    channels: usize,
    pub stats: RateStats,
}

impl<const N: usize> RateMatcher<N> {
    pub fn new(channels: usize) -> Self {
        debug_assert!(channels <= N);
        RateMatcher {
            ring: [[0; RING]; N],
            head: 0,
            pos: 0,
            frac: 0.0,
            ratio: 1.0,
            rate: 1.0,
            clock_ratio: None,
            integ: 0.0,
            err_f: 0.0,
            reference: None,
            out_samples: 0,
            channels,
            stats: RateStats::default(),
        }
    }
    pub fn reset(&mut self) {
        let (c, clock_ratio) = (self.channels, self.clock_ratio);
        *self = RateMatcher::new(c);
        if let Some(ratio) = clock_ratio { self.set_clock_ratio(ratio); }
    }
    /// Use independently known source/output hardware rates instead of inferring the
    /// clocks from software progress. The existing fill servo still tracks small crystal
    /// error; its target never depends on reception quality.
    pub fn set_clock_ratio(&mut self, ratio: f32) {
        assert!(ratio.is_finite() && (1.0 - MAX_DEV..=1.0 + MAX_DEV).contains(&ratio));
        self.clock_ratio = Some(ratio);
        self.rate = ratio;
        self.ratio = ratio;
        self.reference = None;
    }
    pub fn channels(&self) -> usize {
        self.channels
    }
    /// Input samples ahead of the read position.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    pub fn fill(&self) -> f32 {
        (self.head - self.pos) as f32 - self.frac
    }
    /// Input samples pushed so far.
    pub fn pushed_samples(&self) -> u64 {
        self.head
    }
    /// Whether the rate estimate has had its acquisition time.
    pub fn acquired(&self) -> bool {
        self.stats.pulled as u64 >= ACQUIRE_BLOCKS
    }
    /// The fill the loop is holding right now.
    pub fn target_fill(&self) -> f32 {
        if self.acquired() {
            TARGET_FILL
        } else {
            ACQUIRE_FILL
        }
    }
    /// The source clock's offset from the output clock as the loop has
    /// tracked it, in parts per million (what a UI shows next to the
    /// input).  Excludes the fill correction, which follows the block
    /// phase by up to ±80 ppm.
    pub fn ratio_ppm(&self) -> i32 {
        ((self.rate + self.integ - 1.0) * 1e6) as i32
    }
    /// Bench: the measured rate alone, the integrator, and the ratio in use, in ppm.
    pub fn parts_ppm(&self) -> (i32, i32, i32) {
        (((self.rate - 1.0) * 1e6) as i32, (self.integ * 1e6) as i32, ((self.ratio - 1.0) * 1e6) as i32)
    }
    /// Whether one block can be pulled now.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    pub fn ready(&self) -> bool {
        self.fill() >= BLOCK as f32 * self.ratio + MARGIN as f32
    }
    /// Append one block of every channel.  When the reservoir cannot hold
    /// it, the oldest samples are discarded (counted); the loop should
    /// never let it get there.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    pub fn push(&mut self, block: &[ChannelBlock]) {
        let need = self.fill() + BLOCK as f32 + 1.0;
        if need > RING as f32 {
            let drop = (need - RING as f32) as u64 + 1;
            self.pos += drop;
            self.stats.overflowed += 1;
        }
        for c in 0..self.channels.min(N).min(block.len()) {
            let mut h = (self.head & (RING as u64 - 1)) as usize;
            for g in 0..GROUPS_PER_BLOCK {
                for i in 0..GROUP {
                    self.ring[c][h] = block[c][g][i];
                    h = (h + 1) & (RING - 1);
                }
            }
        }
        self.head += BLOCK as u64;
        self.stats.pushed += 1;
    }
    /// Produce one block of every channel at the current ratio.  Returns
    /// `false`, writing silence, when the reservoir is too short.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    pub fn pull(&mut self, out: &mut [ChannelBlock]) -> bool {
        if !self.ready() {
            for o in out.iter_mut() {
                *o = SILENT_CHANNEL;
            }
            self.stats.starved += 1;
            // the output clock ran on: counted, or the rate estimate reads the
            // source as faster, pulls faster, starves more (pinned at +2 %, 2026-09-25)
            self.out_samples += BLOCK as u64;
            return false;
        }
        // (masks, not `%`: 64-bit remainders in this loop cost the RP2350
        // ~125 us per block and the pack's audio step overran, 2026-09-25)
        const MASK: usize = RING - 1;
        let (mut pos, mut frac) = (self.pos, self.frac);
        let channels = self.channels.min(N).min(out.len());
        for g in 0..GROUPS_PER_BLOCK {
            for i in 0..GROUP {
                let base = (pos & MASK as u64) as usize;
                let (i0, i1, i2, i3) = ((base + RING - 1) & MASK, base, (base + 1) & MASK, (base + 2) & MASK);
                for c in 0..channels {
                    let r = &self.ring[c];
                    out[c][g][i] =
                        hermite(r[i0] as f32, r[i1] as f32, r[i2] as f32, r[i3] as f32, frac)
                            as i32;
                }
                frac += self.ratio;
                let whole = frac as u32;
                pos += whole as u64;
                frac -= whole as f32;
            }
        }
        self.pos = pos;
        self.frac = frac;
        self.out_samples += BLOCK as u64;
        self.stats.pulled += 1;
        true
    }
    /// Tell the loop how far the source has come, in its own samples,
    /// once per output block.  A rack input passes what it pushed
    /// ([`RateMatcher::pushed_samples`]); a pack passes the newest air
    /// period × 16.  The rate is the ratio of source progress to output
    /// samples over a growing window — exact up to one source block per
    /// window, so it is used from 256 blocks and frozen at 2^16.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    pub fn observe(&mut self, progress: u64) {
        if self.clock_ratio.is_some() { return; }
        let out = self.out_samples;
        let (p0, o0) = match self.reference {
            // Reference from the first pull, not from before the source
            // and the output were both running.
            None => {
                if out >= BLOCK as u64 {
                    self.reference = Some((progress, out));
                }
                return;
            }
            // The source went backwards (a new session on the air, a
            // resync): start the window again rather than run the
            // subtraction below off the end.
            Some((p0, _)) if progress < p0 => {
                self.reference = Some((progress, out));
                return;
            }
            Some(r) => r,
        };
        let blocks = (out - o0) / BLOCK as u64;
        if (EST_MIN..=EST_MAX).contains(&blocks) {
            self.rate =
                ((progress - p0) as f32 / (out - o0) as f32).clamp(1.0 - MAX_DEV, 1.0 + MAX_DEV);
        }
    }
    /// Feed the fill loop once per output block with how far the source
    /// is ahead of where it should be, in samples (positive = source
    /// fast).  Small and slow by design: it holds the fill, the rate
    /// comes from [`RateMatcher::observe`].
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    pub fn control(&mut self, error: f32) {
        self.err_f += ALPHA * (error - self.err_f);
        let pulled = self.stats.pulled as u64;
        let kp = if pulled < ACQUIRE_FAST_BLOCKS {
            KP_FAST
        } else if pulled < ACQUIRE_BLOCKS {
            KP_ACQUIRE
        } else {
            self.integ = (self.integ + KI * self.err_f).clamp(-MAX_INTEG, MAX_INTEG);
            KP
        };
        let corr = (kp * self.err_f).clamp(-MAX_CORR, MAX_CORR);
        self.ratio = (self.rate + self.integ + corr).clamp(1.0 - MAX_DEV, 1.0 + MAX_DEV);
    }
    /// The rack-input form: the source's progress is what was pushed,
    /// the error is the fill against [`TARGET_FILL`].
    pub fn control_on_fill(&mut self) {
        self.observe(self.head);
        let e = self.fill() - self.target_fill();
        self.control(e);
    }
}

/// 4-point Catmull-Rom between `y1` and `y2` at fraction `t`.
#[inline]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
fn hermite(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * t + c2) * t + c1) * t + y1
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    /// Sine source at `ratio` input samples per output sample; returns
    /// output SNR against the ideal resampled sine after `settle` blocks.
    fn run(ratio: f64, blocks: usize, settle: usize) -> (f64, RateStats, i32, f32) {
        let mut m: RateMatcher<2> = RateMatcher::new(2);
        let w = 2.0 * core::f64::consts::PI * 997.0 / 48_000.0;
        let mut produced = 0u64; // input samples generated
        let mut due = BLOCK as f64; // the source has a block's head start
        let (mut s, mut e) = (0f64, 0f64);
        let mut out = [SILENT_CHANNEL; 2];
        for b in 0..blocks {
            // The source delivers whole blocks as its clock allows; prime
            // one block so the first pull can happen.
            due += BLOCK as f64 * ratio;
            while (produced as f64) < due {
                let mut blk = [SILENT_CHANNEL; 2];
                for g in 0..GROUPS_PER_BLOCK {
                    for i in 0..GROUP {
                        let n = produced + (g * GROUP + i) as u64;
                        let v = ((n as f64 * w).sin() * 4_000_000.0) as i32;
                        blk[0][g][i] = v;
                        blk[1][g][i] = -v;
                    }
                }
                m.push(&blk);
                produced += BLOCK as u64;
            }
            let pos0 = m.pos as f64 + m.frac as f64;
            let r = m.ratio as f64;
            let ok = m.pull(&mut out);
            m.control_on_fill();
            if b >= settle {
                assert!(ok, "starved at block {b}");
                for g in 0..GROUPS_PER_BLOCK {
                    for i in 0..GROUP {
                        let k = (g * GROUP + i) as f64;
                        let ideal = ((pos0 + k * r) * w).sin() * 4_000_000.0;
                        let got = out[0][g][i] as f64;
                        s += ideal * ideal;
                        e += (ideal - got) * (ideal - got);
                        assert_eq!(out[1][g][i], -out[0][g][i]);
                    }
                }
            }
        }
        (
            10.0 * (s / e.max(1e-9)).log10(),
            m.stats,
            m.ratio_ppm(),
            m.fill(),
        )
    }

    #[test]
    fn physical_clock_ratio_ignores_stalled_software_and_survives_reset() {
        let mut matcher = RateMatcher::<1>::new(1);
        let ratio = 48_076.923 / 48_000.0;
        matcher.set_clock_ratio(ratio);
        let block = [SILENT_CHANNEL];
        let mut out = [SILENT_CHANNEL];
        for _ in 0..400 { matcher.push(&block); }
        assert!(matcher.stats.overflowed > 0);
        for _ in 0..1024 {
            while !matcher.ready() { matcher.push(&block); }
            assert!(matcher.pull(&mut out));
            matcher.control_on_fill();
        }
        assert!((matcher.parts_ppm().0 - 1602).abs() <= 2);
        matcher.reset();
        assert!((matcher.parts_ppm().0 - 1602).abs() <= 2);
        assert_eq!(matcher.stats, RateStats::default());
    }

    #[test]
    fn unity_passes_the_signal_through() {
        let (snr, st, ppm, fill) = run(1.0, 60_000, 1000);
        assert!(snr > 60.0, "snr {snr}");
        assert_eq!(st.starved, 0);
        assert_eq!(st.overflowed, 0);
        assert!(ppm.abs() < 20, "ppm {ppm}");
        assert!((fill - TARGET_FILL).abs() < 12.0, "fill {fill}");
    }

    #[test]
    fn crystal_offsets_settle_to_a_constant_ratio() {
        for r in [1.0 + 100e-6, 1.0 - 100e-6, 1.0 + 20e-6] {
            let (snr, st, ppm, fill) = run(r, 240_000, 200_000);
            let want = ((r - 1.0) * 1e6) as i32;
            assert!(snr > 60.0, "ratio {r}: snr {snr}");
            assert_eq!(st.starved, 0, "ratio {r}");
            assert_eq!(st.overflowed, 0, "ratio {r}");
            assert!((ppm - want).abs() < 10, "ratio {r}: ppm {ppm} want {want}");
            assert!((fill - TARGET_FILL).abs() < 12.0, "ratio {r}: fill {fill}");
        }
    }

    #[test]
    fn pcm1808_on_the_pico_clock() {
        // 12.5 MHz / 256 = 48.83 kHz: 1.7 % fast.
        let (snr, st, ppm, _) = run(1.0 + 0.017, 240_000, 200_000);
        assert!(snr > 55.0, "snr {snr}");
        assert_eq!(st.starved, 0);
        assert_eq!(st.overflowed, 0);
        assert!((ppm - 17_000).abs() < 100, "ppm {ppm}");
    }

    #[test]
    fn starts_silent_and_reports_it() {
        let mut m: RateMatcher<1> = RateMatcher::new(1);
        let mut out = [SILENT_CHANNEL; 1];
        assert!(!m.pull(&mut out));
        assert_eq!(m.stats.starved, 1);
        m.push(&[[[7; GROUP]; GROUPS_PER_BLOCK]]);
        assert!(!m.ready(), "one block is not enough for the margin");
        m.push(&[[[7; GROUP]; GROUPS_PER_BLOCK]]);
        assert!(m.pull(&mut out));
        assert!(out[0].iter().all(|g| g.iter().all(|s| *s == 7)));
    }
}
