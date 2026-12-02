// SPDX-License-Identifier: AGPL-3.0-or-later
//! Packet-loss concealment on the decoded output, codec-agnostic.
//!
//! A lost block is filled by continuing the last good audio one pitch
//! period back (pitch found by autocorrelation over the last 256 samples
//! when a loss starts), fading to silence over [`FADE_BLOCKS`].  The
//! first good block after a loss is cross-faded in over one block, or,
//! after a loss long enough that the fill is near silence, ramped in over
//! [`FADE_IN_BLOCKS`] so a re-lock never lands as a step.  The codec keeps
//! doing its own concealment underneath (its state must advance); this
//! only replaces what is played.  Costs ~1 ms once per loss (the pitch
//! search) and a few hundred cycles per block otherwise.
use crate::{MixBlock, GROUP, GROUPS_PER_BLOCK};

const BLOCK: usize = GROUPS_PER_BLOCK * GROUP;
/// History kept per channel: 1024 samples, 21 ms at 48 kHz (the search window plus the longest lag).
const HIST: usize = 1024;
const MASK: usize = HIST - 1;
/// Pitch search window (samples back from the loss) and lag range: 120 Hz
/// to 1.5 kHz at 48 kHz.
const SEARCH: usize = 256;
const MIN_LAG: usize = 32;
const MAX_LAG: usize = 400;
/// Consecutive lost blocks over which the fill fades to silence (32 ms).
pub const FADE_BLOCKS: u32 = 96;
/// A loss at least this long (10 ms) is a dropout: the return ramps in.
pub const FADE_IN_AFTER: u32 = 30;
/// Blocks the return ramps in over after a dropout (2 ms).
pub const FADE_IN_BLOCKS: u32 = 6;
/// Blocks a short loss's return is cross-faded over, from the fill's continuation to
/// the decoded audio on a squared curve.  After a loss the decoder's state no longer matches
/// the encoder's and its output is wrong until the leaks pull it back: on `sb384as` half that
/// error's energy lands in the first 3-4 ms after the return and 90 % within ~11 ms, at
/// −11 to −19 dBFS in the first 2 ms even after a single lost block (codec lab, 2026-09-30).
/// A one-block cross-fade passed it straight through, and a 0.3 ms loss was heard as a glitch.
///
/// Default 1 (the old one-block cross-fade): measured over real decoded music (the ignored
/// `bench_return_error_on_music`) a longer fade moves the output further from the source, not
/// closer: error in the first 11 ms after a 1-block loss −23.3 dBFS at 1 block, −18.1 at 12,
/// −14.9 at 24, −12.6 at 48 -- the decoder's output, mismatched state and all, is nearer the
/// music than the pitch fill.  The fill's error is smooth and the decoder's a burst, so the
/// ear may still prefer a fade: `OSRF_PLC_RECOVER=<blocks>` at build sets it for a listening A/B.
pub const RECOVER_BLOCKS: u32 = match option_env!("OSRF_PLC_RECOVER") {
    Some(v) => parse_u32(v.as_bytes()),
    None => 1,
};

const fn parse_u32(b: &[u8]) -> u32 {
    let mut i = 0;
    let mut n = 0u32;
    while i < b.len() {
        assert!(b[i] >= b'0' && b[i] <= b'9', "OSRF_PLC_RECOVER must be a number of blocks");
        n = n * 10 + (b[i] - b'0') as u32;
        i += 1;
    }
    assert!(n >= 1, "OSRF_PLC_RECOVER must be at least 1");
    n
}

const _: () = assert!(HIST.is_power_of_two() && HIST >= SEARCH + MAX_LAG);
// the coarse pitch pass steps window and lag by 4 on a decimated copy (`Plc::pitch`)
const _: () = assert!(MIN_LAG % 4 == 0 && SEARCH % 4 == 0);

/// How lost blocks are hidden ([`Plc::set_style`]).  [`Style::Mute`] ships (2026-10-11: Jacob
/// preferred it on music in a blind listen, `codec_listen/fade_handling_blind`); the other two stay
/// as options.  Each is one technique for the
/// whole loss, with fixed lengths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// Pitch-period repetition fading to silence over [`FADE_BLOCKS`], cross-faded back over
    /// [`RECOVER_BLOCKS`] (a dropout of [`FADE_IN_AFTER`] or more ramps in instead).
    Repeat,
    /// No repetition: the output slides from its last sample to zero over [`MUTE_RAMP`]
    /// samples (only so there is no step), stays silent, and the audio that returns is
    /// ramped in over [`FADE_IN_BLOCKS`] (2 ms).
    Mute,
    /// [`Style::Repeat`] with a longer fixed cross-fade back: [`LONG_RECOVER_BLOCKS`].
    RepeatLong,
}
/// [`Style::Mute`]'s slide to zero: 96 samples, 2 ms.
pub const MUTE_RAMP: u32 = 96;
/// [`Style::RepeatLong`]'s cross-fade back: 12 blocks, 4 ms.
pub const LONG_RECOVER_BLOCKS: u32 = 12;

/// One block's recovery work while it goes out in parts ([`Plc::play_begin`]).
#[derive(Clone, Copy)]
pub struct PlayPlan {
    cont: Option<MixBlock>,
    done: i64,
    fade: Option<(i64, i64)>,
    /// [`Style::Mute`] after a loss shorter than the slide: the slide's start values and the
    /// samples of it already done; the rest of the slide is added under the ramp-in so the
    /// output does not drop from the slide's value to zero.
    slide: Option<([i32; 2], u32)>,
}

#[derive(Clone)]
pub struct Plc {
    hist: [[i32; HIST]; 2],
    /// Next write index (samples written so far, mod HIST).
    head: usize,
    /// Consecutive lost blocks so far (0 = playing decoded audio).
    lost: u32,
    lag: usize,
    /// Blocks of fade-in still to apply to decoded audio, of `fade_in_of`.
    fade_in: u32,
    fade_in_of: u32,
    /// Blocks of the post-loss cross-fade still to go, of `recover`.
    xfade: u32,
    style: Style,
    /// The cross-fade back's length in blocks (the style's).
    recover: u32,
    /// [`Style::Mute`]: the last sample before the loss (each channel) and the samples of
    /// the slide to zero done so far.
    mute_from: [i32; 2],
    mute_n: u32,
    /// Bench: losses concealed, pitch lags found.
    pub stats: PlcStats,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PlcStats {
    pub losses: u32,
    pub lost_blocks: u32,
    pub last_lag: u16,
}

impl Default for Plc {
    fn default() -> Self {
        Self::new()
    }
}

impl Plc {
    pub const fn new() -> Self {
        Plc {
            hist: [[0; HIST]; 2],
            head: 0,
            lost: 0,
            lag: 0,
            fade_in: 0,
            fade_in_of: 1,
            xfade: 0,
            style: Style::Mute,
            recover: RECOVER_BLOCKS,
            mute_from: [0; 2],
            mute_n: 0,
            stats: PlcStats { losses: 0, lost_blocks: 0, last_lag: 0 },
        }
    }
    /// Choose how losses are hidden.  Takes effect once nothing is being recovered
    /// ([`Self::idle`]); until then the current style finishes its loss.
    pub fn set_style(&mut self, style: Style) {
        if style != self.style && self.idle() {
            self.style = style;
            self.recover = if style == Style::RepeatLong { LONG_RECOVER_BLOCKS } else { RECOVER_BLOCKS };
        }
    }
    pub fn style(&self) -> Style {
        self.style
    }
    /// [`Style::Mute`]: groups `from..` of `out` slide from `mute_from` to zero (continuing
    /// the slide), and the block goes into the history.
    fn mute_fill(&mut self, out: &mut MixBlock, from: usize) {
        for g in from.min(GROUPS_PER_BLOCK)..GROUPS_PER_BLOCK {
            for k in 0..GROUP {
                let left = MUTE_RAMP.saturating_sub(self.mute_n) as i64;
                let v = |x: i32| ((x as i64 * left) / MUTE_RAMP as i64) as i32;
                out.left[g][k] = v(self.mute_from[0]);
                out.right[g][k] = v(self.mute_from[1]);
                self.mute_n = self.mute_n.saturating_add(1);
            }
        }
        self.push(out);
    }
    pub fn concealing(&self) -> bool {
        self.lost > 0
    }
    fn write(&mut self, ch: usize, i: usize, v: i32) {
        self.hist[ch][(self.head + i) & MASK] = v;
    }
    fn at(&self, ch: usize, back: usize) -> i32 {
        self.hist[ch][(self.head.wrapping_sub(back)) & MASK]
    }
    /// The block that was played: remember it.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    fn push(&mut self, b: &MixBlock) {
        for (ch, side) in [&b.left, &b.right].iter().enumerate() {
            for g in 0..GROUPS_PER_BLOCK {
                for k in 0..GROUP {
                    self.write(ch, g * GROUP + k, side[g][k]);
                }
            }
        }
        self.head = (self.head + BLOCK) & MASK;
    }
    /// Lag of the strongest periodicity in the last `SEARCH` samples (mono
    /// sum): a coarse search at a quarter rate, then ±3 samples refined at
    /// full rate.  About 7 000 multiply-adds; the plain full search (95 000,
    /// several ms with ring indexing) ran at every loss onset and starved the
    /// pack's core once losses started (2026-09-27).  It runs on the pack's sink
    /// side, whose refill deadline with a short DAC ring is ~165-250 us, and cost
    /// 360 us there with 64-bit products over a 657-sample copy (2026-09-30).  So:
    /// only the samples each pass reads leave the ring (every fourth for the coarse
    /// pass, whose window and lags both step by 4; two short windows for the fine
    /// one), halved to 16 bits and packed in pairs for two products an instruction
    /// (SMLALD).  Halving the input does not move the lag on tones and mixes
    /// (`pitch_matches_the_indexed_search`).
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    fn pitch(&self) -> usize {
        use osrf_codec::fx::dsp::{pack, smlald};
        // the mono sum n samples back, halved to fit 16 bits
        let m = |n: usize| ((self.at(0, n) >> 8) + (self.at(1, n) >> 8)) >> 1;
        let corr = |a: &[u32], b: &[u32]| -> i64 { a.iter().zip(b).fold(0i64, |acc, (&p, &q)| smlald(acc, p, q)) };
        // coarse: d[j] = m(4j + 1), the products d[j]·d[j + lag/4] for j < SEARCH/4, in pairs
        // from both alignments of d
        const TERMS: usize = SEARCH / 4;
        const D: usize = TERMS + MAX_LAG / 4 + 1;
        let mut d = [0i32; D];
        for (j, v) in d.iter_mut().enumerate() {
            *v = m(4 * j + 1);
        }
        let mut even = [0u32; D / 2];
        let mut odd = [0u32; (D - 1) / 2];
        for (k, v) in even.iter_mut().enumerate() {
            *v = pack(d[2 * k], d[2 * k + 1]);
        }
        for (k, v) in odd.iter_mut().enumerate() {
            *v = pack(d[2 * k + 1], d[2 * k + 2]);
        }
        let (mut best, mut best_lag) = (i64::MIN, MIN_LAG);
        let mut lag = MIN_LAG;
        while lag <= MAX_LAG {
            let (k, is_odd) = (lag / 8, (lag / 4) % 2 == 1);
            let b = if is_odd { &odd[k..k + TERMS / 2] } else { &even[k..k + TERMS / 2] };
            let acc = corr(&even[..TERMS / 2], b);
            if acc > best {
                best = acc;
                best_lag = lag;
            }
            lag += 4;
        }
        // fine: m(n)·m(n + lag) for n = 1 ..= SEARCH/2 and lag within ±3 of the coarse pick
        let (lo, hi) = (best_lag.saturating_sub(3).max(MIN_LAG), (best_lag + 3).min(MAX_LAG));
        const HALF: usize = SEARCH / 2;
        let mut a = [0u32; HALF / 2];
        for (k, v) in a.iter_mut().enumerate() {
            *v = pack(m(2 * k + 1), m(2 * k + 2));
        }
        // w[i] = m(1 + lo + i), long enough for the widest offset (6) at either alignment
        const W: usize = HALF + 7;
        let mut w = [0i32; W];
        for (i, v) in w.iter_mut().enumerate() {
            *v = m(1 + lo + i);
        }
        let mut w_even = [0u32; W / 2];
        let mut w_odd = [0u32; (W - 1) / 2];
        for (k, v) in w_even.iter_mut().enumerate() {
            *v = pack(w[2 * k], w[2 * k + 1]);
        }
        for (k, v) in w_odd.iter_mut().enumerate() {
            *v = pack(w[2 * k + 1], w[2 * k + 2]);
        }
        best = i64::MIN;
        let mut fine = lo;
        for lag in lo..=hi {
            let o = lag - lo;
            let b = if o % 2 == 1 { &w_odd[o / 2..o / 2 + HALF / 2] } else { &w_even[o / 2..o / 2 + HALF / 2] };
            let acc = corr(&a, b);
            if acc > best {
                best = acc;
                fine = lag;
            }
        }
        fine
    }
    /// One block of fill for a lost period, written into `out` and into
    /// the history so the next lost block continues it.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    fn fill(&mut self, out: &mut MixBlock) {
        let g = FADE_BLOCKS.saturating_sub(self.lost) as i64; // gain numerator, of FADE_BLOCKS
        for i in 0..BLOCK {
            for ch in 0..2 {
                let v = self.at(ch, self.lag - i.min(self.lag - 1)); // lag samples back, moving forward
                let v = ((v as i64 * g) / FADE_BLOCKS as i64) as i32;
                self.write(ch, i, v);
            }
        }
        // the writes above land where this block goes; copy them out
        for g in 0..GROUPS_PER_BLOCK {
            for k in 0..GROUP {
                let i = g * GROUP + k;
                out.left[g][k] = self.hist[0][(self.head + i) & MASK];
                out.right[g][k] = self.hist[1][(self.head + i) & MASK];
            }
        }
        self.head = (self.head + BLOCK) & MASK;
    }

    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    pub fn conceal(&mut self, out: &mut MixBlock) {
        if self.style == Style::Mute {
            if self.lost == 0 {
                self.stats.losses += 1;
                self.mute_from = [self.at(0, 1), self.at(1, 1)];
                self.mute_n = 0;
            }
            self.stats.lost_blocks += 1;
            self.mute_fill(out, 0);
            self.lost += 1;
            return;
        }
        if self.lost == 0 {
            self.lag = self.pitch();
            self.stats.losses += 1;
            self.stats.last_lag = self.lag as u16;
        }
        // lost again mid cross-fade: keep the same fill going, and cross-fade anew after it
        self.xfade = 0;
        self.stats.lost_blocks += 1;
        self.fill(out);
        self.lost += 1;
    }
    /// A block that went out in part ([`Self::play_begin`] and [`Self::play_groups`] on its
    /// groups `..from`, D49 streaming) and then turned out lost (its check failed, or a group
    /// was concealed): its groups `from..` become the fill, as [`Self::conceal`] would have
    /// made them for the whole block, and the block as played goes into the history.  The
    /// codec's own concealment is silence (it freezes, 2026-10-11), so without this the rest
    /// of such a block played as zeros.  The pitch search (at a loss's first block) still
    /// runs over the history before this block, as for a whole lost block.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    pub fn conceal_rest(&mut self, plan: &PlayPlan, out: &mut MixBlock, from: usize) {
        if self.style == Style::Mute {
            if self.lost == 0 {
                self.stats.losses += 1;
                self.mute_from = if from > 0 {
                    [out.left[from - 1][GROUP - 1], out.right[from - 1][GROUP - 1]]
                } else {
                    [self.at(0, 1), self.at(1, 1)]
                };
                self.mute_n = 0;
            }
            self.stats.lost_blocks += 1;
            self.mute_fill(out, from);
            self.lost += 1;
            return;
        }
        let fill = match &plan.cont {
            // already lost again mid cross-fade: play_begin made this block's fill
            Some(cont) => *cont,
            None => {
                if self.lost == 0 {
                    self.lag = self.pitch();
                    self.stats.losses += 1;
                    self.stats.last_lag = self.lag as u16;
                }
                let mut f = MixBlock::SILENCE;
                let saved = self.head;
                self.fill(&mut f);
                self.head = saved;
                self.lost += 1;
                f
            }
        };
        for g in from.min(GROUPS_PER_BLOCK)..GROUPS_PER_BLOCK {
            out.left[g] = fill.left[g];
            out.right[g] = fill.right[g];
        }
        self.xfade = 0;
        self.stats.lost_blocks += 1;
        self.push(out);
    }
    /// A decoded block to play: after a loss, cross-fade or ramp it in.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    /// Not recovering from a loss: `play` leaves the audio as it is and only keeps history,
    /// so a block may go out in parts before `play` sees it (D49 streaming).
    pub fn idle(&self) -> bool {
        self.lost == 0 && self.xfade == 0 && self.fade_in == 0
    }
    pub fn play(&mut self, out: &mut MixBlock) {
        let plan = self.play_begin();
        self.play_groups(&plan, out, 0, GROUPS_PER_BLOCK);
        self.play_end(&plan, out);
    }
    /// [`Self::play`] for a block that goes out a few groups at a time (D49 streaming):
    /// `play_begin` before its first group, `play_groups` on each run of groups in order,
    /// `play_end` with the whole block as it went out.  Same arithmetic, sample for sample.
    pub fn play_begin(&mut self) -> PlayPlan {
        if self.lost > 0 && self.xfade == 0 {
            if self.lost >= FADE_IN_AFTER || self.style == Style::Mute {
                self.fade_in = FADE_IN_BLOCKS;
                self.fade_in_of = FADE_IN_BLOCKS;
                self.lost = 0;
            } else {
                self.xfade = self.recover;
            }
        }
        let mut plan = PlayPlan { cont: None, done: 0, fade: None, slide: None };
        if self.xfade > 0 {
            // the fill's continuation (still fading as it would) against the decoded audio,
            // weight (t)^2 on the decoded side over the cross-fade (`recover` blocks)
            let mut cont = MixBlock::SILENCE;
            let saved = self.head;
            self.fill(&mut cont);
            self.head = saved;
            self.lost += 1;
            plan.cont = Some(cont);
            plan.done = (self.recover - self.xfade) as i64 * BLOCK as i64;
        }
        if self.fade_in > 0 {
            plan.fade = Some((self.fade_in_of as i64 - self.fade_in as i64, self.fade_in_of as i64));
        }
        if self.style == Style::Mute && self.mute_n < MUTE_RAMP {
            plan.slide = Some((self.mute_from, self.mute_n));
        }
        plan
    }
    pub fn play_groups(&self, plan: &PlayPlan, out: &mut MixBlock, from: usize, to: usize) {
        if let Some(cont) = &plan.cont {
            let span = (self.recover as i64) * BLOCK as i64;
            for g in from..to {
                for k in 0..GROUP {
                    let t = plan.done + (g * GROUP + k) as i64 + 1;
                    let w = t * t; // of span^2
                    let d = span * span;
                    let mix = |a: i32, b: i32| -> i32 { ((a as i64 * (d - w) + b as i64 * w) / d) as i32 };
                    out.left[g][k] = mix(cont.left[g][k], out.left[g][k]);
                    out.right[g][k] = mix(cont.right[g][k], out.right[g][k]);
                }
            }
        }
        if let Some((g0, of)) = plan.fade {
            // ramp within the block from (of - fade_in) / of to (of - fade_in + 1) / of
            for g in from..to {
                for k in 0..GROUP {
                    let i = (g * GROUP + k) as i64;
                    let gain = |v: i32| -> i32 { ((v as i64 * (g0 * BLOCK as i64 + i)) / (of * BLOCK as i64)) as i32 };
                    out.left[g][k] = gain(out.left[g][k]);
                    out.right[g][k] = gain(out.right[g][k]);
                }
            }
        }
        if let Some((from_v, n0)) = plan.slide {
            // the mute's fixed slide runs on to zero under the ramp-in (same length and shape
            // as on a long loss)
            for g in from..to {
                for k in 0..GROUP {
                    let n = n0 + (g * GROUP + k) as u32;
                    let left = MUTE_RAMP.saturating_sub(n) as i64;
                    let v = |x: i32| ((x as i64 * left) / MUTE_RAMP as i64) as i32;
                    out.left[g][k] = out.left[g][k].saturating_add(v(from_v[0]));
                    out.right[g][k] = out.right[g][k].saturating_add(v(from_v[1]));
                }
            }
        }
    }
    pub fn play_end(&mut self, plan: &PlayPlan, out: &MixBlock) {
        if plan.cont.is_some() {
            self.xfade -= 1;
            if self.xfade == 0 {
                self.lost = 0;
            }
        }
        if plan.fade.is_some() {
            self.fade_in -= 1;
        }
        if plan.slide.is_some() {
            self.mute_n = self.mute_n.saturating_add(BLOCK as u32);
        }
        self.push(out);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn sine_block(n0: usize, hz: f64, amp: f64) -> MixBlock {
        let mut b = MixBlock::SILENCE;
        for g in 0..GROUPS_PER_BLOCK {
            for k in 0..GROUP {
                let n = n0 + g * GROUP + k;
                let v = (amp * (2.0 * core::f64::consts::PI * hz * n as f64 / 48_000.0).sin()) as i32;
                b.left[g][k] = v;
                b.right[g][k] = -v / 2;
            }
        }
        b
    }
    /// The pitch search before the decimated rewrite (2026-09-30), kept to check that the
    /// rewrite picks the same lag.
    fn pitch_indexed(p: &Plc) -> usize {
        const N: usize = SEARCH + MAX_LAG + 1;
        let mut x = [0i32; N];
        for (n, v) in x.iter_mut().enumerate() {
            *v = (p.at(0, n) >> 8) + (p.at(1, n) >> 8);
        }
        let (mut best, mut best_lag) = (i64::MIN, MIN_LAG);
        let mut lag = MIN_LAG;
        while lag <= MAX_LAG {
            let mut acc = 0i64;
            let mut n = 1;
            while n <= SEARCH {
                acc += x[n] as i64 * x[n + lag] as i64;
                n += 4;
            }
            if acc > best {
                best = acc;
                best_lag = lag;
            }
            lag += 4;
        }
        let (lo, hi) = (best_lag.saturating_sub(3).max(MIN_LAG), (best_lag + 3).min(MAX_LAG));
        best = i64::MIN;
        let mut fine = lo;
        for lag in lo..=hi {
            let mut acc = 0i64;
            for n in 1..=SEARCH / 2 {
                acc += x[n] as i64 * x[n + lag] as i64;
            }
            if acc > best {
                best = acc;
                fine = lag;
            }
        }
        fine
    }

    #[test]
    fn pitch_matches_the_indexed_search() {
        // tones across the lag range, a two-tone mix and noise, each at a few history offsets
        let mut seed = 0x1234_5678u32;
        let mut noise = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed as i32) >> 9
        };
        for case in 0..12 {
            let mut plc = Plc::new();
            for k in 0..(64 + case * 3) {
                let mut b = match case {
                    0..=7 => sine_block(k * BLOCK, 130.0 + 190.0 * case as f64, 3.0e6),
                    8 | 9 => {
                        let mut a = sine_block(k * BLOCK, 220.0, 2.0e6);
                        let c = sine_block(k * BLOCK, 331.0 + 40.0 * case as f64, 1.5e6);
                        for g in 0..GROUPS_PER_BLOCK {
                            for i in 0..GROUP {
                                a.left[g][i] += c.left[g][i];
                                a.right[g][i] += c.right[g][i];
                            }
                        }
                        a
                    }
                    _ => {
                        let mut a = MixBlock::SILENCE;
                        for g in 0..GROUPS_PER_BLOCK {
                            for i in 0..GROUP {
                                a.left[g][i] = noise();
                                a.right[g][i] = noise();
                            }
                        }
                        a
                    }
                };
                plc.play(&mut b);
            }
            assert_eq!(plc.pitch(), pitch_indexed(&plc), "case {case}");
        }
    }

    /// Bench (ignored): the concealment over the codec lab's decodes of a reference track with
    /// a loss, return cross-fade against the clean decode.  Needs the /tmp/plc_*.raw files the
    /// session wrote (i32 stereo interleaved, 0.3 s from 19.9 s, loss at 20.0 s).
    #[test]
    #[ignore]
    fn bench_return_error_on_music() {
        use std::println;
        let read = |p: &str| -> Vec<i32> {
            std::fs::read(p).unwrap().chunks(4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
        };
        let clean = read("/tmp/plc_clean.raw");
        let blocks = clean.len() / 2 / BLOCK;
        let gap0 = 4800 / BLOCK; // the loss starts at sample 4800 of the excerpt
        for (name, lost_blocks) in [("0.000333", 1usize), ("0.00133", 4), ("0.00667", 20)] {
            let dec = read(&std::format!("/tmp/plc_gap_{name}.raw"));
            let mut plc = Plc::new();
            let (mut e_first, mut e_after) = (0f64, 0f64);
            for b in 0..blocks {
                let mut m = MixBlock::SILENCE;
                for i in 0..BLOCK {
                    m.left[i / GROUP][i % GROUP] = dec[2 * (b * BLOCK + i)];
                    m.right[i / GROUP][i % GROUP] = dec[2 * (b * BLOCK + i) + 1];
                }
                if b >= gap0 && b < gap0 + lost_blocks {
                    plc.conceal(&mut m);
                } else {
                    plc.play(&mut m);
                }
                if b >= gap0 + lost_blocks && b < gap0 + lost_blocks + 150 {
                    for i in 0..BLOCK {
                        let k = b * BLOCK + i;
                        let el = (m.left[i / GROUP][i % GROUP] - clean[2 * k]) as f64;
                        let er = (m.right[i / GROUP][i % GROUP] - clean[2 * k + 1]) as f64;
                        let e = el * el + er * er;
                        if b < gap0 + lost_blocks + 33 {
                            e_first += e;
                        } else {
                            e_after += e;
                        }
                    }
                }
            }
            let db = |e: f64, n: f64| 10.0 * ((e / n).max(1e-3)).log10() - 20.0 * (8_388_608f64).log10();
            println!("loss {lost_blocks:2} blocks, RECOVER_BLOCKS {RECOVER_BLOCKS}: error rms first 11 ms {:6.1} dBFS, next 39 ms {:6.1} dBFS",
                db(e_first, 33.0 * BLOCK as f64 * 2.0), db(e_after, 117.0 * BLOCK as f64 * 2.0));
        }
    }
    fn flat(b: &MixBlock) -> Vec<i32> {
        b.left.iter().flat_map(|g| g.iter().copied()).collect()
    }
    fn max_step(samples: &[i32]) -> i32 {
        samples.windows(2).map(|w| (w[1] - w[0]).abs()).max().unwrap_or(0)
    }

    /// A short loss in a tone is filled with the tone and cross-faded back:
    /// no sample-to-sample step beyond the tone's own slope.
    #[test]
    fn a_short_loss_in_a_tone_stays_a_tone() {
        let amp = 1_000_000.0;
        let mut plc = Plc::new();
        plc.set_style(Style::Repeat); // the repetition style's behaviour (mute ships)
        let mut played = Vec::new();
        let mut n = 0;
        for blk in 0..120 {
            let mut b = sine_block(n, 440.0, amp);
            if (60..63).contains(&blk) {
                plc.conceal(&mut b);
            } else {
                plc.play(&mut b);
            }
            played.extend(flat(&b));
            n += BLOCK;
        }
        assert_eq!(plc.stats.losses, 1);
        let lag = plc.stats.last_lag as f64;
        assert!((lag - 48_000.0 / 440.0).abs() < 2.0, "lag {lag}");
        // the tone's own slope at 440 Hz: amp * 2π·440/48000 ≈ 5.8 % of amp per sample
        let slope = (amp * 2.0 * core::f64::consts::PI * 440.0 / 48_000.0) as i32;
        let during = &played[58 * BLOCK..66 * BLOCK];
        assert!(max_step(during) < slope * 3 / 2, "step {} vs slope {}", max_step(during), slope);
        // and the fill kept most of the level (three blocks in, gain ≥ 96 %)
        let peak = during.iter().map(|v| v.abs()).max().unwrap();
        assert!(peak > (amp * 0.9) as i32, "peak {peak}");
    }

    /// A long loss fades to silence, and the return ramps in over a few blocks.
    #[test]
    fn a_long_loss_fades_out_and_the_return_ramps_in() {
        let amp = 1_000_000.0;
        let mut plc = Plc::new();
        let mut n = 0;
        let mut last_fill_peak = 0;
        let back = 40 + FADE_BLOCKS as usize + 20;
        let mut after: Vec<i32> = Vec::new();
        for blk in 0..300 {
            let mut b = sine_block(n, 440.0, amp);
            if (40..back).contains(&blk) {
                plc.conceal(&mut b);
                last_fill_peak = flat(&b).iter().map(|v| v.abs()).max().unwrap();
            } else {
                plc.play(&mut b);
                if blk == back {
                    let first = flat(&b).iter().map(|v| v.abs()).max().unwrap();
                    assert!(first < (amp * 0.25) as i32, "first block back should be quiet: {first}");
                }
                if blk > back + FADE_IN_BLOCKS as usize {
                    after.extend(flat(&b));
                }
            }
            n += BLOCK;
        }
        assert_eq!(last_fill_peak, 0, "faded to silence");
        // a whole period of blocks after the ramp: full level again
        let full = after[..8 * BLOCK].iter().map(|v| v.abs()).max().unwrap();
        assert!(full > (amp * 0.9) as i32, "back to full level: {full}");
    }

    /// A block lost after its first groups went out (D49 streaming): the rest is the fill a
    /// whole lost block gets, and the blocks after it go on as after a whole lost block;
    /// also when the loss lands in the cross-fade back from an earlier one.
    #[test]
    fn a_block_lost_in_part_gets_the_whole_blocks_fill_for_the_rest() {
        let amp = 2_000_000.0;
        for (lost_at, again) in [(40usize, false), (40, true)] {
            let (mut whole, mut part) = (Plc::new(), Plc::new());
            // the repetition style, whose fill is the same whole or in part (the mute's slide
            // starts at the last sample played, so a part block's differs by design)
            whole.set_style(Style::Repeat);
            part.set_style(Style::Repeat);
            let mut n = 0;
            for blk in 0..80 {
                let b = sine_block(n, 300.0, amp);
                let (mut bw, mut bp) = (b, b);
                let lost = blk == lost_at || (again && blk == lost_at + 2);
                if again && blk == lost_at + 1 {
                    // a block lost whole first, so the part one lands in the cross-fade back
                    whole.conceal(&mut bw);
                    part.conceal(&mut bp);
                } else if lost {
                    whole.conceal(&mut bw);
                    let plan = part.play_begin();
                    part.play_groups(&plan, &mut bp, 0, 2);
                    let played = bp;
                    part.conceal_rest(&plan, &mut bp, 2);
                    assert_eq!(bp.left[..2], played.left[..2], "the groups out stay as played");
                    assert_eq!(bp.left[2..], bw.left[2..], "block {blk}: the rest is the whole block's fill");
                    assert_eq!(bp.right[2..], bw.right[2..], "block {blk}");
                } else {
                    whole.play(&mut bw);
                    part.play(&mut bp);
                    if blk > lost_at + 4 {
                        assert_eq!(bp, bw, "block {blk} after the loss");
                    }
                }
                n += BLOCK;
            }
            assert_eq!(part.stats.losses, whole.stats.losses);
            assert_eq!(part.stats.lost_blocks, whole.stats.lost_blocks);
        }
    }

    /// Style::Mute: no repetition; the output slides from its last sample to zero in
    /// MUTE_RAMP samples, stays silent, and the return ramps in over FADE_IN_BLOCKS.
    #[test]
    fn mute_slides_to_silence_and_ramps_back() {
        let amp = 2_000_000.0;
        let mut plc = Plc::new();
        plc.set_style(Style::Mute);
        let mut n = 0;
        let mut last = 0;
        let mut lost_out = Vec::new();
        let mut back = Vec::new();
        for blk in 0..60 {
            let mut b = sine_block(n, 300.0, amp);
            if (30..45).contains(&blk) {
                plc.conceal(&mut b);
                lost_out.extend(flat(&b));
            } else {
                plc.play(&mut b);
                if blk < 30 {
                    last = b.left[GROUPS_PER_BLOCK - 1][GROUP - 1];
                }
                if (45..45 + FADE_IN_BLOCKS as usize).contains(&blk) {
                    back.extend(b.left.iter().flatten().copied());
                }
            }
            n += BLOCK;
        }
        // (flat() is the left channel)
        assert!((lost_out[0] - last).abs() <= last.abs() / 90 + 1, "starts at the last sample");
        assert!(lost_out[MUTE_RAMP as usize..].iter().all(|&v| v == 0), "silent after the slide");
        assert!(lost_out[MUTE_RAMP as usize - 1] != 0 || last == 0);
        assert!(back[0].abs() < (amp * 0.02) as i32 && back[back.len() - 1].abs() <= amp as i32, "ramped in");
        assert_eq!(plc.stats.losses, 1);
    }

    /// Style::Mute after a loss shorter than the slide (one block): the rest of the slide runs
    /// on under the ramp-in, so the return has no step (until 2026-10-11 the ramp-in started
    /// from zero and the output dropped from the slide's value to zero: up to ~83 % of the
    /// last sample after one lost block).
    #[test]
    fn mute_after_a_short_loss_returns_without_a_step() {
        let amp = 2_000_000.0;
        for lost_blocks in [1usize, 2, 5] {
            let mut plc = Plc::new();
            plc.set_style(Style::Mute);
            let mut n = 0;
            let mut out = Vec::new();
            for blk in 0..50 {
                let mut b = sine_block(n, 330.0, amp); // near its peak at the loss (300 Hz crosses zero there)
                if (30..30 + lost_blocks).contains(&blk) {
                    plc.conceal(&mut b);
                } else {
                    plc.play(&mut b);
                }
                out.extend(flat(&b));
                n += BLOCK;
            }
            // a 330 Hz tone moves at most amp·2π·330/48000 (~4.3 % of amp) a sample; the slide
            // and the ramp add ~1 % each
            let around = &out[29 * BLOCK..(31 + lost_blocks + FADE_IN_BLOCKS as usize) * BLOCK];
            let step = max_step(around);
            assert!(step < (amp * 0.08) as i32, "{lost_blocks} block(s) lost: step {step}");
        }
    }

    /// Style::RepeatLong: the same fill, cross-faded back over LONG_RECOVER_BLOCKS.
    #[test]
    fn long_crossfade_style_takes_longer_to_rejoin() {
        let amp = 2_000_000.0;
        let run = |style: Style| -> usize {
            let mut plc = Plc::new();
            plc.set_style(style);
            let mut n = 0;
            let mut last_diff = 0;
            for blk in 0..80 {
                let mut b = sine_block(n, 300.0, amp);
                let orig = b;
                if (30..33).contains(&blk) {
                    plc.conceal(&mut b);
                } else {
                    plc.play(&mut b);
                    if blk >= 33 && b != orig {
                        last_diff = blk;
                    }
                }
                n += BLOCK;
            }
            last_diff
        };
        assert_eq!(run(Style::Repeat), 33 + RECOVER_BLOCKS as usize - 1);
        assert_eq!(run(Style::RepeatLong), 33 + LONG_RECOVER_BLOCKS as usize - 1);
    }
}
