// SPDX-License-Identifier: AGPL-3.0-or-later
//! Two-band ADPCM: one QMF stage splits each channel at 12 kHz and each half gets its own
//! band coder (own step size and predictor).  Lab, 2026-09-30.
//!
//! Why: the full-band coder (`direct` mode, [`crate::fullband`]) has one step size for the
//! whole spectrum, so a note's low-frequency energy raises the noise everywhere, and on a
//! quiet background the high half of it is heard as a scratch riding on each note.  Split
//! once, the high band's step follows the high band's own (small) signal.  One stage keeps
//! the delay to a single stage's: 6 samples (0.125 ms) with the 8-tap prototype, 4 with the
//! low-delay 32-tap one, against the four-band tree's 42.
//!
//! A group of 4 samples is 2 half-rate samples per band per channel; the group's bits are
//! channel A's two low-band codes then its two high-band codes, then channel B's likewise,
//! MSB-first.

use crate::adpcm::{BandCoder, Leaks};
use crate::qmf::{Analysis, Synthesis, Taps};
use crate::{clamp24, push_bits, BitReader, Decoder, Encoder, Group, GroupBits, FULL_SCALE, GROUP};

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub taps: Taps,
    pub mono: bool,
    pub mid_side: bool,
    pub bits_lo: u8,
    pub bits_hi: u8,
    pub pred_lo: u8,
    pub pred_hi: u8,
    pub adapt: f32,
    pub floor: f32,
    pub mu: f32,
    pub preemph: f32,
    pub leaks: Leaks,
}

impl Config {
    pub const fn bits_per_group(&self) -> u32 {
        let per_ch = (GROUP as u32 / 2) * (self.bits_lo as u32 + self.bits_hi as u32);
        if self.mono {
            per_ch
        } else {
            2 * per_ch
        }
    }
}

pub mod presets {
    use super::Config;
    use crate::adpcm::Leaks;
    use crate::qmf::Taps;

    const fn cfg(taps: Taps, lo: u8, hi: u8) -> Config {
        Config {
            taps,
            mono: false,
            mid_side: false,
            bits_lo: lo,
            bits_hi: hi,
            pred_lo: 26,
            pred_hi: 14,
            adapt: 0.7,
            floor: -14.0,
            mu: 8.0,
            preemph: 0.6,
            leaks: Leaks::DEFAULT,
        }
    }
    /// 384 kb/s stereo: low band 5 bits, high band 3, by prototype.
    pub const TB384_53_T8: Config = cfg(Taps::T8, 5, 3);
    pub const TB384_53_LD5: Config = cfg(Taps::L32D5, 5, 3);
    pub const TB384_53_T16: Config = cfg(Taps::T16, 5, 3);
    /// 384 kb/s stereo: low band 6 bits, high band 2 (about standard's split of the halves).
    pub const TB384_62_T8: Config = cfg(Taps::T8, 6, 2);
    pub const TB384_62_LD5: Config = cfg(Taps::L32D5, 6, 2);
    pub const TB384_62_T16: Config = cfg(Taps::T16, 6, 2);

    /// Lab presets.
    pub const LAB: [(&str, Config); 6] = [
        ("tb384_53_t8", TB384_53_T8),
        ("tb384_53_ld5", TB384_53_LD5),
        ("tb384_53_t16", TB384_53_T16),
        ("tb384_62_t8", TB384_62_T8),
        ("tb384_62_ld5", TB384_62_LD5),
        ("tb384_62_t16", TB384_62_T16),
    ];
}

struct Chan {
    an: Analysis,
    sy: Synthesis,
    lo: BandCoder,
    hi: BandCoder,
    pre: f32,
    de: f32,
}

impl Chan {
    fn new(cfg: &Config) -> Self {
        let mk = |bits: u8, order: u8| {
            BandCoder::with_all4(bits, order, cfg.adapt, 0.5, 0.5, cfg.floor, cfg.mu, 0.0, false, 0.0, cfg.leaks)
        };
        Chan {
            an: Analysis::new(cfg.taps),
            sy: Synthesis::new(cfg.taps),
            lo: mk(cfg.bits_lo, cfg.pred_lo),
            hi: mk(cfg.bits_hi, cfg.pred_hi),
            pre: 0.0,
            de: 0.0,
        }
    }
    fn reset(&mut self) {
        self.an.reset();
        self.sy.reset();
        self.lo.reset();
        self.hi.reset();
        self.pre = 0.0;
        self.de = 0.0;
    }
}

pub struct TwoBandAdpcm {
    cfg: Config,
    a: Chan,
    b: Chan,
}

impl TwoBandAdpcm {
    pub fn new(cfg: Config) -> Self {
        TwoBandAdpcm { cfg, a: Chan::new(&cfg), b: Chan::new(&cfg) }
    }
    #[inline]
    fn to_f(v: i32) -> f32 {
        v as f32 / FULL_SCALE as f32
    }
    #[inline]
    fn to_i(v: f32) -> i32 {
        clamp24((v * FULL_SCALE as f32) as i32)
    }
    fn encode_chan(c: &mut Chan, cfg: &Config, x: [f32; GROUP], w: &mut GroupBits) {
        let alpha = cfg.preemph;
        let mut p = [0f32; GROUP];
        for i in 0..GROUP {
            p[i] = x[i] - alpha * c.pre;
            c.pre = x[i];
        }
        let (l0, h0) = c.an.process(p[0], p[1]);
        let (l1, h1) = c.an.process(p[2], p[3]);
        for v in [l0, l1] {
            push_bits(w, c.lo.encode(v), cfg.bits_lo);
        }
        for v in [h0, h1] {
            push_bits(w, c.hi.encode(v), cfg.bits_hi);
        }
    }
    fn synth_chan(c: &mut Chan, cfg: &Config, lo: [f32; 2], hi: [f32; 2]) -> [f32; GROUP] {
        let (y0, y1) = c.sy.process(lo[0], hi[0]);
        let (y2, y3) = c.sy.process(lo[1], hi[1]);
        let mut y = [y0, y1, y2, y3];
        for v in y.iter_mut() {
            *v += cfg.preemph * c.de;
            c.de = *v;
        }
        y
    }
    fn emit(&self, ya: [f32; GROUP], yb: [f32; GROUP], left: &mut Group, right: &mut Group) {
        for i in 0..GROUP {
            let (l, r) = if self.cfg.mono {
                (ya[i], ya[i])
            } else if self.cfg.mid_side {
                (ya[i] + yb[i], ya[i] - yb[i])
            } else {
                (ya[i], yb[i])
            };
            left[i] = Self::to_i(l);
            right[i] = Self::to_i(r);
        }
    }
}

impl Encoder for TwoBandAdpcm {
    fn bits_per_group(&self) -> u32 {
        self.cfg.bits_per_group()
    }
    fn algorithmic_delay(&self) -> u32 {
        self.cfg.taps.stage_delay()
    }
    fn encode(&mut self, left: &Group, right: &Group) -> GroupBits {
        let mut w = GroupBits::EMPTY;
        let mut xa = [0f32; GROUP];
        let mut xb = [0f32; GROUP];
        for i in 0..GROUP {
            let (l, r) = (Self::to_f(left[i]), Self::to_f(right[i]));
            (xa[i], xb[i]) = if self.cfg.mono {
                (l, 0.0)
            } else if self.cfg.mid_side {
                (0.5 * (l + r), 0.5 * (l - r))
            } else {
                (l, r)
            };
        }
        let cfg = self.cfg;
        Self::encode_chan(&mut self.a, &cfg, xa, &mut w);
        if !cfg.mono {
            Self::encode_chan(&mut self.b, &cfg, xb, &mut w);
        }
        w
    }
    fn channels(&self) -> u8 {
        if self.cfg.mono {
            1
        } else {
            2
        }
    }
    fn reset(&mut self) {
        self.a.reset();
        self.b.reset();
    }
}

impl Decoder for TwoBandAdpcm {
    fn decode(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group) {
        let mut rd = BitReader::new(bits);
        let cfg = self.cfg;
        let mut dec = |c: &mut Chan| {
            let lo = [c.lo.decode(rd.pop(cfg.bits_lo)), c.lo.decode(rd.pop(cfg.bits_lo))];
            let hi = [c.hi.decode(rd.pop(cfg.bits_hi)), c.hi.decode(rd.pop(cfg.bits_hi))];
            (lo, hi)
        };
        let (la, ha) = dec(&mut self.a);
        let ya = Self::synth_chan(&mut self.a, &cfg, la, ha);
        let yb = if cfg.mono {
            [0.0; GROUP]
        } else {
            let (lb, hb) = dec(&mut self.b);
            Self::synth_chan(&mut self.b, &cfg, lb, hb)
        };
        self.emit(ya, yb, left, right);
    }
    /// A lost group: silence, no state moves (as the four-band codec).
    fn conceal(&mut self, left: &mut Group, right: &mut Group) {
        *left = [0; GROUP];
        *right = [0; GROUP];
    }
    fn reset(&mut self) {
        self.a.reset();
        self.b.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_and_delay() {
        let c = TwoBandAdpcm::new(presets::TB384_53_T8);
        assert_eq!(c.bits_per_group(), 32);
        assert_eq!(c.algorithmic_delay(), 6);
        assert_eq!(TwoBandAdpcm::new(presets::TB384_62_LD5).algorithmic_delay(), 4);
    }
}
