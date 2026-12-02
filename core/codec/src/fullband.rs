// SPDX-License-Identifier: AGPL-3.0-or-later
//! Full-band ADPCM: the sub-band coder's [`BandCoder`] applied to the whole
//! 48 kHz signal, one coder per channel (or per mid/side channel).  No
//! filter bank, so the algorithmic delay is zero: this is the lowest-latency
//! option.  At 4 bits per sample it is 384 kb/s stereo like IMA, but with the
//! companded quantiser, pole-zero predictor and leaky state that let it
//! recover after lost groups, which IMA cannot.

use crate::adpcm::{BandCoder, Leaks, Trellis};
use crate::{clamp24, Decoder, Encoder, Group, GroupBits, FULL_SCALE, GROUP};

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// One channel only: `bits_a` codes `left`, `bits_b` must be 0, `mid_side` is ignored.
    pub mono: bool,
    pub mid_side: bool,
    pub bits_a: u8,
    pub bits_b: u8,
    pub pred_order: u8,
    pub adapt: f32,
    pub floor: f32,
    pub mu: f32,
    pub preemph: f32,
    pub leaks: Leaks,
    /// Encoder-side noise shaping strength γ in [0, 1) (0 = off): the fixed-point encoder
    /// feeds its reconstruction error back through a 16th-order LPC of the recent input,
    /// bandwidth-expanded by γ, so the noise follows the music's spectral envelope instead
    /// of lying flat under a quiet note (`crate::fx::FullbandAdpcmFx`).  The decoder and the
    /// bitstream are unchanged.  The float codec ignores it.
    pub shape: f32,
    /// The shaper's second γ: the noise follows A(z/γ2)/A(z/γ1) with γ1 = `shape`, the
    /// partial shaping perceptual weighting uses (γ2 < γ1; 0 = the full 1/A(z/γ1)).
    pub shape_zero: f32,
    /// Lab (2026-09-30): delayed-decision encoding in the float codec, `trellis_k` paths
    /// (0 = greedy) committing `trellis_d` samples late (+`trellis_d` samples of delay).
    pub trellis_k: u8,
    pub trellis_d: u8,
}

pub mod presets {
    use super::Config;
    use crate::adpcm::Leaks;

    const fn cfg(mid_side: bool, a: u8, b: u8) -> Config {
        Config {
            mono: false,
            mid_side,
            bits_a: a,
            bits_b: b,
            pred_order: 26,
            adapt: 0.7,
            floor: -14.0,
            mu: 8.0,
            preemph: 0.6,
            leaks: Leaks::DEFAULT,
            shape: 0.0,
            shape_zero: 0.0,
            trellis_k: 0,
            trellis_d: 0,
        }
    }
    /// **Shipping.** 384 kb/s, 4 bits per sample L/R, zero delay: the lowest-latency mode.
    pub const FB384: Config = cfg(false, 4, 4);
    /// Lab: 384 kb/s, mid 5 bits / side 3 bits.
    pub const FB384MS: Config = cfg(true, 5, 3);
    /// Lab: 480 kb/s, 5 bits per sample L/R.
    pub const FB480: Config = cfg(false, 5, 5);

    /// **Shipping.** 192 kb/s mono, 4 bits per sample: `direct` link mode's mono codec.
    pub const FB192M: Config = Config {
        mono: true,
        ..cfg(false, 4, 0)
    };

    /// Shipping presets.
    pub const ALL: [(&str, Config); 2] = [("fb384", FB384), ("fb192m", FB192M)];
    /// Lab: fb384 with encoder-side noise shaping, noise ∝ A(z/γ2)/A(z/γ1), (γ1, γ2).
    pub const FB384NS70: Config = Config { shape: 0.70, ..FB384 };
    pub const FB384PW9060: Config = Config { shape: 0.90, shape_zero: 0.60, ..FB384 };
    pub const FB384PW9470: Config = Config { shape: 0.94, shape_zero: 0.70, ..FB384 };
    pub const FB384PW8550: Config = Config { shape: 0.85, shape_zero: 0.50, ..FB384 };
    pub const FB384PW9480: Config = Config { shape: 0.94, shape_zero: 0.80, ..FB384 };

    /// Lab: fb384 with a 4-path trellis committing 4 samples late (+0.083 ms).
    pub const FB384TR: Config = Config { trellis_k: 4, trellis_d: 4, ..FB384 };

    /// Lab presets.
    pub const LAB: [(&str, Config); 8] = [
        ("fb384tr", FB384TR),
        ("fb384ms", FB384MS),
        ("fb480", FB480),
        ("fb384ns70", FB384NS70),
        ("fb384pw9060", FB384PW9060),
        ("fb384pw9470", FB384PW9470),
        ("fb384pw8550", FB384PW8550),
        ("fb384pw9480", FB384PW9480),
    ];
}

/// Most significant bits of every sample code that a group carries first, as one contiguous
/// run (the rest follow, in the same code order): the part of the group the `direct` link
/// mode's BCH protects.  A flipped low bit is a small error the decoder's leaks absorb; a
/// flipped top bit is a large one (2026-09-30).
pub const PROTECTED_MSBS: u8 = 2;

/// Codes per group: channel A's and, unless mono, channel B's, one a sample.
const fn codes(cfg: &Config) -> usize {
    if cfg.mono {
        GROUP
    } else {
        2 * GROUP
    }
}

/// Bits of the protected run at the start of a group ([`PROTECTED_MSBS`] of every code).
pub const fn protected_bits_per_group(cfg: &Config) -> u32 {
    let (pa, pb) = protected_split(cfg);
    (GROUP as u32) * (pa as u32 + pb as u32)
}

/// Protected bits of a channel A and a channel B code.
const fn protected_split(cfg: &Config) -> (u8, u8) {
    let pa = if cfg.bits_a < PROTECTED_MSBS { cfg.bits_a } else { PROTECTED_MSBS };
    let pb = if cfg.mono {
        0
    } else if cfg.bits_b < PROTECTED_MSBS {
        cfg.bits_b
    } else {
        PROTECTED_MSBS
    };
    (pa, pb)
}

/// Pack a group's codes (sample order, A then B each sample) as the top
/// [`PROTECTED_MSBS`] of every code, then the rest of every code.  At most 64 bits.
#[inline]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
pub fn pack_planes(cfg: &Config, codes_in: &[u32; 2 * GROUP]) -> GroupBits {
    let (pa, pb) = protected_split(cfg);
    let (mut hi, mut lo, mut lo_len, mut len) = (0u64, 0u64, 0u8, 0u8);
    for k in 0..codes(cfg) {
        let (n, p, c) = if cfg.mono {
            (cfg.bits_a, pa, codes_in[k])
        } else if k % 2 == 0 {
            (cfg.bits_a, pa, codes_in[k])
        } else {
            (cfg.bits_b, pb, codes_in[k])
        };
        let r = n - p;
        hi = (hi << p) | (c >> r) as u64;
        lo = (lo << r) | (c & ((1u32 << r) - 1)) as u64;
        lo_len += r;
        len += n;
    }
    GroupBits { bits: ((hi << lo_len) | lo) as u128, len }
}

/// The inverse of [`pack_planes`].  A short group's missing bits read as zero.
#[inline]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
pub fn unpack_planes(cfg: &Config, bits: GroupBits) -> [u32; 2 * GROUP] {
    let (pa, pb) = protected_split(cfg);
    let n_codes = codes(cfg);
    let total = GROUP as u32 * (cfg.bits_a as u32 + if cfg.mono { 0 } else { cfg.bits_b as u32 });
    // right-align what arrived as if the whole group had
    let word = if (bits.len as u32) >= total { bits.bits as u64 } else { (bits.bits as u64) << (total - bits.len as u32) };
    let hi_len = protected_bits_per_group(cfg);
    let lo_len = total - hi_len;
    let (mut hi_left, mut lo_left) = (hi_len, lo_len);
    let mut out = [0u32; 2 * GROUP];
    for k in 0..n_codes {
        let (n, p) = if cfg.mono || k % 2 == 0 { (cfg.bits_a, pa) } else { (cfg.bits_b, pb) };
        let r = (n - p) as u32;
        hi_left -= p as u32;
        lo_left -= r;
        let h = ((word >> (lo_len + hi_left)) as u32) & ((1u32 << p) - 1);
        let l = ((word >> lo_left) as u32) & ((1u32 << r) - 1);
        out[k] = (h << r) | l;
    }
    out
}

struct Chan {
    coder: BandCoder,
    trellis: Option<Trellis>,
    pre: f32,
    de: f32,
}

pub struct FullbandAdpcm {
    cfg: Config,
    a: Chan,
    b: Chan,
}

impl FullbandAdpcm {
    pub fn new(cfg: Config) -> Self {
        let mk = |bits: u8| {
            let coder = BandCoder::with_all4(bits, cfg.pred_order, cfg.adapt, 0.5, 0.5, cfg.floor, cfg.mu, 0.0, false, 0.0, cfg.leaks);
            Chan {
                coder,
                trellis: if cfg.trellis_k > 0 && bits > 0 {
                    Some(Trellis::new(coder, cfg.trellis_k as usize, cfg.trellis_d as usize))
                } else {
                    None
                },
                pre: 0.0,
                de: 0.0,
            }
        };
        FullbandAdpcm {
            cfg,
            a: mk(cfg.bits_a),
            b: mk(cfg.bits_b),
        }
    }
    /// Greedy, or the trellis's committed code (decoded into `coder` to track the decoder).
    fn encode_chan(c: &mut Chan, x: f32) -> u32 {
        match &mut c.trellis {
            Some(t) => {
                let code = t.step(x).unwrap_or(0);
                c.coder.decode(code);
                code
            }
            None => c.coder.encode(x),
        }
    }
    #[inline]
    fn to_f(v: i32) -> f32 {
        v as f32 / FULL_SCALE as f32
    }
    #[inline]
    fn to_i(v: f32) -> i32 {
        clamp24((v * FULL_SCALE as f32) as i32)
    }
    fn emit(&mut self, ya: [f32; GROUP], yb: [f32; GROUP], left: &mut Group, right: &mut Group) {
        let alpha = self.cfg.preemph;
        for i in 0..GROUP {
            let (mut oa, mut ob) = (ya[i], yb[i]);
            if alpha != 0.0 {
                oa += alpha * self.a.de;
                ob += alpha * self.b.de;
                self.a.de = oa;
                self.b.de = ob;
            }
            let (l, r) = if self.cfg.mono {
                (oa, oa)
            } else if self.cfg.mid_side {
                (oa + ob, oa - ob)
            } else {
                (oa, ob)
            };
            left[i] = Self::to_i(l);
            right[i] = Self::to_i(r);
        }
    }
}

impl Encoder for FullbandAdpcm {
    fn bits_per_group(&self) -> u32 {
        (GROUP as u32) * (self.cfg.bits_a as u32 + self.cfg.bits_b as u32)
    }
    fn algorithmic_delay(&self) -> u32 {
        if self.cfg.trellis_k > 0 {
            self.cfg.trellis_d as u32
        } else {
            0
        }
    }
    fn encode(&mut self, left: &Group, right: &Group) -> GroupBits {
        let mut codes_out = [0u32; 2 * GROUP];
        let alpha = self.cfg.preemph;
        for i in 0..GROUP {
            let l = Self::to_f(left[i]);
            let r = Self::to_f(right[i]);
            let (mut xa, mut xb) = if self.cfg.mono {
                (l, 0.0)
            } else if self.cfg.mid_side {
                (0.5 * (l + r), 0.5 * (l - r))
            } else {
                (l, r)
            };
            if alpha != 0.0 {
                let (va, vb) = (xa, xb);
                xa = va - alpha * self.a.pre;
                xb = vb - alpha * self.b.pre;
                self.a.pre = va;
                self.b.pre = vb;
            }
            if self.cfg.mono {
                codes_out[i] = Self::encode_chan(&mut self.a, xa);
            } else {
                codes_out[2 * i] = Self::encode_chan(&mut self.a, xa);
                codes_out[2 * i + 1] = Self::encode_chan(&mut self.b, xb);
            }
        }
        pack_planes(&self.cfg, &codes_out)
    }
    fn channels(&self) -> u8 {
        if self.cfg.mono {
            1
        } else {
            2
        }
    }
    fn reset(&mut self) {
        self.a.coder.reset();
        self.b.coder.reset();
        self.a.pre = 0.0;
        self.b.pre = 0.0;
        for c in [&mut self.a, &mut self.b] {
            if let Some(t) = &mut c.trellis {
                *t = Trellis::new(c.coder, t.k(), t.d());
            }
        }
    }
}

impl Decoder for FullbandAdpcm {
    fn decode(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group) {
        let c = unpack_planes(&self.cfg, bits);
        let mut ya = [0f32; GROUP];
        let mut yb = [0f32; GROUP];
        for i in 0..GROUP {
            if self.cfg.mono {
                ya[i] = self.a.coder.decode(c[i]);
            } else {
                ya[i] = self.a.coder.decode(c[2 * i]);
                yb[i] = self.b.coder.decode(c[2 * i + 1]);
            }
        }
        self.emit(ya, yb, left, right);
    }
    fn conceal(&mut self, left: &mut Group, right: &mut Group) {
        let mut ya = [0f32; GROUP];
        let mut yb = [0f32; GROUP];
        for i in 0..GROUP {
            ya[i] = self.a.coder.conceal();
            yb[i] = self.b.coder.conceal();
        }
        self.emit(ya, yb, left, right);
    }
    fn reset(&mut self) {
        self.a.coder.reset();
        self.b.coder.reset();
        self.a.de = 0.0;
        self.b.de = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planes_round_trip_and_put_the_top_bits_first() {
        for (_, cfg) in presets::ALL.iter().chain(presets::LAB.iter()) {
            let mut c = [0u32; 2 * GROUP];
            let mut seed = 0x9e37_79b9u32;
            for _ in 0..200 {
                for (k, v) in c.iter_mut().enumerate() {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let n = if cfg.mono || k % 2 == 0 { cfg.bits_a } else { cfg.bits_b };
                    *v = if cfg.mono && k >= GROUP { 0 } else { (seed >> 7) & ((1 << n) - 1) };
                }
                let g = pack_planes(cfg, &c);
                assert_eq!(g.len as u32, FullbandAdpcm::new(*cfg).bits_per_group());
                assert_eq!(unpack_planes(cfg, g), c);
                // the protected run is the top PROTECTED_MSBS of each code, in code order
                let hi_len = protected_bits_per_group(cfg);
                let hi = (g.bits >> (g.len as u32 - hi_len)) as u64;
                let n0 = cfg.bits_a;
                assert_eq!(hi >> (hi_len - PROTECTED_MSBS as u32), (c[0] >> (n0 - PROTECTED_MSBS)) as u64);
            }
        }
    }

    #[test]
    fn rates_and_width() {
        assert_eq!(FullbandAdpcm::new(presets::FB384).bits_per_group(), 32);
        assert_eq!(FullbandAdpcm::new(presets::FB384MS).bits_per_group(), 32);
        assert_eq!(FullbandAdpcm::new(presets::FB480).bits_per_group(), 40);
        let mut e = FullbandAdpcm::new(presets::FB384);
        let b = e.encode(&[1000; GROUP], &[-1000; GROUP]);
        assert_eq!(b.len, 32);
    }
}
