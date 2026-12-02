// SPDX-License-Identifier: AGPL-3.0-or-later
//! Test only: the `direct` link mode's fixed-point codec (`fb384`, `fb192m`) exactly as it was
//! before `direct-fast` (2026-10-16, codec-update-inline ca41d3d0), kept verbatim (band coder,
//! noise shaper, plane packing; the portable DSP twins as the kernels) so a test can hold the
//! optimised `fx::FullbandAdpcmFx` to it bit for bit.  Do not edit: it is the reference.
#![allow(dead_code, clippy::all)]

use crate::adpcm::{exp2f, log2f, Leaks, MAX_ORDER};
use crate::fx::dsp::portable as dsp;
use crate::fx::EXP2_TAB;
use crate::{clamp24, Decoder, Encoder, Group, GroupBits, GROUP};


const Q16: i32 = 1 << 16;
const Q30: i64 = 1 << 30;
fn q30(x: f32) -> i32 {
    (x * Q30 as f32 + if x >= 0.0 { 0.5 } else { -0.5 }) as i32
}
fn q16(x: f32) -> i32 {
    (x * Q16 as f32 + if x >= 0.0 { 0.5 } else { -0.5 }) as i32
}
#[inline]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn exp2_q16_to_q30(x: i32) -> u32 {
    let x = x.clamp(-31 * Q16, 0);
    let n = ((-x) + (Q16 - 1)) >> 16; // shift right by n = ceil(−x / 2^16); the fraction f = x + n·2^16 is in [0, 2^16)
    let f = x + (n << 16);
    let k = (f >> 8) as usize;
    let r = (f & 255) as u64;
    let lo = EXP2_TAB[k] as u64;
    let hi = EXP2_TAB[k + 1] as u64;
    let t = lo + (((hi - lo) * r) >> 8);
    (t >> n) as u32
}

const LOG_STEP_MAX: i32 = -2 * Q16;
const LOG_STEP_MAX_1BIT: i32 = -3 * Q16;
const LMS_MU_F: f32 = 0.004;
const MAX_LEVELS: usize = 128;
const RING: usize = 2 * MAX_ORDER;
const PAIRS: usize = MAX_ORDER / 2;
/// One sample-unit (2^-23 of full scale) history value is 1/256 of a halfword.
const HIST_SHIFT: u32 = 8;
/// Coefficients are Q13; a product with a history value is pred·2^13/2^8 = pred·32.
const PRED_SHIFT: u32 = 13 - HIST_SHIFT;
const Q13: i32 = 1 << 13;

#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn to_hist(v: i32) -> i32 {
    ((v + (1 << (HIST_SHIFT - 1))) >> HIST_SHIFT).clamp(-32768, 32767)
}

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(PartialEq, Debug))] // the stereo switch's equivalence test
pub struct BandCoderFx {
    bits: u8,
    zeros: u8, // even
    levels: i32,
    floor: i32, // Q16
    attack: i32, // Q16
    zero_mu2: u32,       // ±zero_mu in Q13, both lanes
    zero_mu2_neg: u32,
    step_leak_shift: u8, // leak fraction is 2^-shift (Leaks::step must be one over a power of two)
    /// The pole leak as 1 - 2^-shift; 0: the default 1 - 2^-7 + 2^-9 (see [`leak_pole`]).
    pole_leak_shift: u8,
    /// The limit on |a2|, Q13 (0.75 unless set: `sbadpcm::Config::pole_a2_max`).
    a2_max: i32,
    /// Cell boundaries in the |residual| / (levels·step) domain, Q30, index b = 1..levels−1.
    thresh: [i32; MAX_LEVELS],
    /// Cell centres, same domain, index m = 0..levels−1.
    centre: [i32; MAX_LEVELS],
    /// Jayant log-multipliers by magnitude index, Q16, already × adapt.
    lm: [i32; MAX_LEVELS],
    lm_same_sign: i32, // 1-bit bands
    lm_diff_sign: i32,
    top_run: u8,
    last_sign: i8,
    log_step: i32,   // Q16
    a: u32,          // poles (a0 lo, a1 hi), Q13
    x: u32,          // reconstructed history (x0 lo = newest, x1 hi), 16-bit
    b: [u32; PAIRS], // zeros, Q13, pairs (even index in the low lane)
    d: [i16; RING],  // reconstructed-difference history, mirrored ring, d[dpos] newest
    dpos: usize,
}

#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn q13(x: f32) -> i32 {
    (x * Q13 as f32 + if x >= 0.0 { 0.5 } else { -0.5 }) as i32
}

/// Pole leak on a Q13 scalar: 1 − 2^−7 + 2^−9 = 0.9902 (the float codec's 0.99).
#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn leak_pole(v: i32) -> i32 {
    v - (v >> 7) + (v >> 9)
}

/// What a [`BandCoderFx`] changes as it codes (the quantiser tables are fixed): enough to put
/// a decoder back where it was (D49 streaming).
impl BandCoderFx {
    /// Same parameters as [`crate::adpcm::BandCoder::with_all4`].  The pole
    /// and zero leaks are fixed shifts (0.9902 and 1 − 2^−8 = 0.9961);
    /// `leaks.step` must be one over a power of two; `order − 2` (the zero
    /// count) is rounded up to even.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn new(
        bits: u8,
        order: u8,
        adapt: f32,
        shrink: f32,
        grow: f32,
        floor: f32,
        mu: f32,
        attack: f32,
        leaks: Leaks,
    ) -> Self {
        let order = order.clamp(2, (MAX_ORDER + 2) as u8);
        let zeros = ((order - 2) + 1) & !1;
        let levels = if bits == 0 { 0 } else { 1i32 << (bits - 1) }; // 0: an unused band (mono presets' channel B)
        let l = levels as f32;
        let mut thresh = [0i32; MAX_LEVELS];
        let mut centre = [0i32; MAX_LEVELS];
        let mut lm = [0i32; MAX_LEVELS];
        // µ-law companding: y = log2(1 + µ|x|) / log2(1 + µ); cell b of the
        // mid-rise quantiser covers y in [b/l, (b+1)/l); its centre is (b+0.5)/l.
        let expand = |y: f32| -> f32 {
            if mu <= 0.0 {
                y
            } else {
                (exp2f(y * log2f(1.0 + mu)) - 1.0) / mu
            }
        };
        for b in 1..levels as usize {
            thresh[b] = q30(expand(b as f32 / l).min(1.0));
        }
        for m in 0..levels as usize {
            centre[m] = q30(expand((m as f32 + 0.5) / l).min(1.0));
        }
        for m in 0..levels as usize {
            let v = if levels == 2 {
                if m == 0 {
                    -0.152
                } else {
                    1.0
                }
            } else {
                let mf = m as f32;
                let s_th = shrink * l;
                let g_th = grow * l;
                if mf < s_th {
                    -0.152
                } else if mf >= g_th {
                    let span = (l - g_th).max(1.0);
                    log2f(1.0 + 1.5 * (mf - g_th + 1.0) / span)
                } else {
                    0.0
                }
            };
            lm[m] = q16(v * adapt);
        }
        let mut shift = 0u8;
        while shift < 15 && (1.0 / (1u32 << (shift + 1)) as f32) >= leaks.step {
            shift += 1;
        }
        let zm = q13(leaks.zero_mu).max(1);
        BandCoderFx {
            bits,
            zeros,
            levels,
            floor: q16(floor),
            attack: q16(attack),
            zero_mu2: dsp::pack(zm, zm),
            zero_mu2_neg: dsp::pack(-zm, -zm),
            step_leak_shift: shift,
            pole_leak_shift: 0,
            a2_max: q13(0.75),
            thresh,
            centre,
            lm,
            lm_same_sign: q16(0.263 * adapt),
            lm_diff_sign: q16(-0.322 * adapt),
            top_run: 0,
            last_sign: 0,
            log_step: q16(floor),
            a: 0,
            x: 0,
            b: [0; PAIRS],
            d: [0; RING],
            dpos: 0,
        }
    }

    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    /// A pole leak of its own (`sbadpcm::Config::pole_leaks`): 0 keeps the default, any other
    /// leak becomes 1 - 2^-s with s rounded.
    pub fn with_pole_leak(mut self, leak: f32) -> Self {
        if leak > 0.0 && leak < 1.0 {
            self.pole_leak_shift = (-log2f(1.0 - leak) + 0.5) as u8;
        }
        self
    }
    /// A limit of its own on |a2| (`sbadpcm::Config::pole_a2_max`): 0 keeps 0.75.
    pub fn with_a2_max(mut self, a2_max: f32) -> Self {
        if a2_max > 0.0 && a2_max < 1.0 {
            self.a2_max = q13(a2_max);
        }
        self
    }
    /// log2 of the step size, Q16, and its floor (resync).
    pub fn log_step_q16(&self) -> i32 {
        self.log_step
    }
    pub fn floor_q16(&self) -> i32 {
        self.floor
    }
    /// Set the step (resync), within the floor and the band's ceiling.
    pub fn set_log_step_q16(&mut self, v: i32) {
        let max = if self.bits == 1 { LOG_STEP_MAX_1BIT } else { LOG_STEP_MAX };
        self.log_step = v.clamp(self.floor, max);
    }
    pub fn bits(&self) -> u8 {
        self.bits
    }

    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn reset(&mut self) {
        self.top_run = 0;
        self.last_sign = 0;
        self.log_step = self.floor;
        self.a = 0;
        self.x = 0;
        self.b = [0; PAIRS];
        self.d = [0; RING];
        self.dpos = 0;
    }

    /// Step in sample units (full scale 2^23), from the Q16 log2 step.
    #[inline]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn step_samples(&self) -> i32 {
        // 2^log_step · 2^23 = (2^log_step · 2^30) >> 7
        (exp2_q16_to_q30(self.log_step) >> 7) as i32
    }

    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn push_d(&mut self, v: i16) {
        self.dpos = if self.dpos == 0 { MAX_ORDER - 1 } else { self.dpos - 1 };
        self.d[self.dpos] = v;
        self.d[self.dpos + MAX_ORDER] = v;
    }

    #[inline]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn predict(&self) -> i32 {
        let acc = dsp::smlald(0, self.a, self.x);
        let np = self.zeros as usize / 2;
        // SAFETY of the kernel's reads: dpos + zeros ≤ MAX_ORDER - 1 + MAX_ORDER < RING.
        let acc = dsp::predict_pairs(acc, &self.b, unsafe { self.d.as_ptr().add(self.dpos) }, np);
        (acc >> PRED_SHIFT) as i32
    }

    // always inlined: out of line (LLVM's choice in every RT1176 bench image, and in the probe
    // image once it also called the decoder) it cost ~0.8k cycles a stereo mix-block on the M7
    // for ~190 more instructions (RT1176 CAPACITY.md §8)
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn update(&mut self, pred: i32, code_mag: i32, residual_sign: i32, recon: i32) {
        let dq = recon.wrapping_sub(pred);
        // poles: sign-sign LMS with leakage, clamped to the stability triangle (scalar, two taps)
        let (x0, x1) = (dsp::lo(self.x), dsp::hi(self.x));
        // sign-sign: a zero history value moves nothing (counting it positive drifted every
        // coefficient one way in quiet passages, where steps below the 256-count history
        // resolution leave the history at zero: soft onsets came out as loud bursts, 2026-10-02)
        let s0: i32 = x0.signum();
        let s1: i32 = x1.signum();
        let mu = q13(LMS_MU_F);
        let (l0, l1) = if self.pole_leak_shift == 0 {
            (leak_pole(dsp::lo(self.a)), leak_pole(dsp::hi(self.a)))
        } else {
            let s = self.pole_leak_shift;
            (dsp::lo(self.a) - (dsp::lo(self.a) >> s), dsp::hi(self.a) - (dsp::hi(self.a) >> s))
        };
        let a0 = l0 + mu * residual_sign * s0;
        let a1 = l1 + mu * residual_sign * s1;
        let a1 = a1.clamp(-self.a2_max, self.a2_max);
        let lim = q13(1.0 - 0.0625) - a1;
        let a0 = a0.clamp(-q13(1.9), q13(1.9)).clamp(-lim, lim);
        self.a = dsp::pack(a0, a1);
        // zeros: per pair, leak (b − b>>8) then ±zero_mu by the sign of d[i]·dq, saturate to ±2.0
        // (and an exact-zero dq, common in silence, moves none of them)
        let (pos, neg) = if dq > 0 {
            (self.zero_mu2, self.zero_mu2_neg)
        } else if dq < 0 {
            (self.zero_mu2_neg, self.zero_mu2)
        } else {
            (0, 0)
        };
        let np = self.zeros as usize / 2;
        let dptr = unsafe { self.d.as_ptr().add(self.dpos) };
        dsp::update_pairs(&mut self.b, dptr, np, pos, neg);
        self.push_d(to_hist(dq) as i16);
        self.x = dsp::pack(to_hist(recon), x0);
        // step: leaky log-domain Jayant
        let mut lm = if self.levels == 1 {
            if residual_sign as i8 == self.last_sign {
                self.lm_same_sign
            } else {
                self.lm_diff_sign
            }
        } else {
            self.lm[code_mag as usize]
        };
        if self.bits > 1 && code_mag == self.levels - 1 {
            lm += self.attack * self.top_run as i32;
            if self.top_run < 4 {
                self.top_run += 1;
            }
        } else {
            self.top_run = 0;
        }
        self.last_sign = residual_sign as i8;
        let max = if self.bits == 1 { LOG_STEP_MAX_1BIT } else { LOG_STEP_MAX };
        let ls = self.log_step;
        let leaked = ls + ((self.floor - ls) >> self.step_leak_shift);
        self.log_step = (leaked + lm).clamp(self.floor, max);
    }

    /// Magnitude index of |e| against the cell boundaries scaled by k = levels·step.
    #[inline]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn quantise_mag(&self, e_abs: i64, k: i32) -> i32 {
        let l = self.levels as usize;
        if l == 1 {
            return 0;
        }
        // thresholds thresh[1..l] are increasing; find the largest b with e_abs ≥ thresh[b]·k
        // thresh·k >> 30 as the high word of the 64-bit product shifted by 2: one
        // SMULL and no 64-bit shift (the two low bits dropped are below 2^-21 FS)
        let e_hi = (e_abs >> 2).min(i32::MAX as i64) as i32;
        let (mut lo, mut hi) = (0usize, l); // answer in [lo, hi)
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            let t = ((self.thresh[mid] as i64 * k as i64) >> 32) as i32;
            if e_hi >= t {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo as i32
    }

    /// Encode one band sample (24-bit scale).  Returns the `bits`-wide code.
    #[inline]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn encode(&mut self, sample: i32) -> u32 {
        self.encode_recon(sample).0
    }

    /// [`Self::encode`], also returning the reconstruction the decoder will produce (what an
    /// encoder-side noise shaper needs).
    #[inline]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
    pub fn encode_recon(&mut self, sample: i32) -> (u32, i32) {
        let pred = self.predict();
        let k = self.levels * self.step_samples(); // ≤ 128 · 2^21
        let e = sample as i64 - pred as i64;
        let (sign, e_abs) = if e >= 0 { (1i32, e) } else { (-1i32, -e) };
        let mag = self.quantise_mag(e_abs, k);
        let res = ((self.centre[mag as usize] as i64 * k as i64) >> 30) as i32;
        let recon = pred.wrapping_add(sign * res);
        let q = if sign > 0 { mag } else { -mag - 1 };
        let code = (q & ((1 << self.bits) - 1)) as u32;
        self.update(pred, mag, sign, recon);
        (code, recon)
    }

    /// The quantiser's range, levels·step, in sample units (lab: the noise shaper's bound).
    #[inline]
    pub fn range(&self) -> i32 {
        self.levels * self.step_samples()
    }

    /// Decode one code to a band sample.
    #[inline]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn decode(&mut self, code: u32) -> i32 {
        let shift = 32 - self.bits as u32;
        let q = ((code << shift) as i32) >> shift;
        let pred = self.predict();
        let k = self.levels * self.step_samples();
        let (sign, mag) = if q >= 0 { (1, q) } else { (-1, -q - 1) };
        let res = ((self.centre[mag as usize] as i64 * k as i64) >> 30) as i32;
        let recon = pred.wrapping_add(sign * res);
        self.update(pred, mag, sign, recon);
        recon
    }

    /// Decoder-side concealment for the full-band codec ([`FullbandAdpcmFx`], one coder on
    /// the whole signal): a slightly decayed prediction, histories kept consistent, step held
    /// (see the float version).  The sub-band codec does not use it: it freezes on a loss
    /// ([`SubbandAdpcmFx`]'s `conceal`).
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn conceal(&mut self) -> i32 {
        let pred = self.predict();
        let out = ((pred as i64 * 65_405) >> 16) as i32; // × 0.998 (see the float version)
        self.push_d(to_hist(out.wrapping_sub(pred)) as i16);
        self.x = dsp::pack(to_hist(out), dsp::lo(self.x));
        out
    }

    /// Last reconstructed sample, in the 16-bit history scale × 256.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn last(&self) -> i32 {
        dsp::lo(self.x) << HIST_SHIFT
    }
}
/// The fixed-point full-band ADPCM codec: [`crate::fullband::FullbandAdpcm`]'s structure
/// (one band coder per channel, first-order pre-emphasis, no filter bank, zero delay) on
/// [`BandCoderFx`].  The float one costs the pack's decoder core 315 us of every 333 us
/// block for `fb384`, so `direct` mode ran late and most blocks went stale (2026-09-30).
/// Both ends must use this one: an ADPCM decoder tracks its encoder's arithmetic.
/// Construct with any [`crate::fullband::presets`] config.  `Clone` as [`SubbandAdpcmFx`].
#[derive(Clone)]
pub struct FullbandAdpcmFx {
    cfg: crate::fullband::Config,
    a: BandCoderFx,
    b: BandCoderFx,
    preemph: i32, // Q15
    pre: [i32; 2],
    de: [i32; 2],
    /// Encoder-side noise shapers, one a channel (`Config::shape`).
    shapers: [NoiseShaper; 2],
}

/// Window, hop and order of the noise shaper's LPC.
const NS_WIN: usize = 256;
const NS_HOP: usize = 128;
const NS_ORDER: usize = 16;

/// Welch (parabolic) analysis window.
static NS_WELCH: [f32; NS_WIN] = {
    let mut w = [0f32; NS_WIN];
    let half = NS_WIN as f32 / 2.0;
    let mut i = 0;
    while i < NS_WIN {
        let t = (i as f32 + 0.5 - half) / half;
        w[i] = 1.0 - t * t;
        i += 1;
    }
    w
};
/// Gaussian lag window, ~60 Hz (exp(−x), x ≤ 0.008: three Taylor terms are exact to f32).
static NS_LAG: [f32; NS_ORDER + 1] = {
    let mut l = [1f32; NS_ORDER + 1];
    let w = 2.0 * core::f32::consts::PI * 60.0 / 48_000.0;
    let mut k = 0;
    while k <= NS_ORDER {
        let x = 0.5 * (w * k as f32) * (w * k as f32);
        l[k] = 1.0 - x + x * x / 2.0 - x * x * x / 6.0;
        k += 1;
    }
    l
};
/// Refit phases handed out to shapers, so the rack's four (two mixes, two channels) never
/// refit on the same block: four at once made 445 us steps and underran the transmitter.
static NS_PHASE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Encoder-side noise feedback for the full-band coder: the coder's output error is shaped
/// by N(z) = A(z/γ2)/A(z/γ1), A a 16th-order LPC of the recent input (γ2 = 0: 1/A(z/γ1)),
/// so it follows the signal's own spectral envelope, low where the music is quiet.  No
/// lookahead: the LPC is of samples already coded and the feedback is of past errors, so
/// it adds no delay.  f32 (the rack's M7 has an FPU; the pack never encodes).
#[derive(Clone)]
struct NoiseShaper {
    gamma: f32,
    gamma2: f32,
    /// d = (N − 1)·q: d[n] = Σ pole_k d[n−k] + Σ zero_k q[n−k], pole_k = α_k γ1^k,
    /// zero_k = α_k (γ1^k − γ2^k).
    pole: [f32; NS_ORDER],
    zero: [f32; NS_ORDER],
    /// Past d and q (q = reconstruction − target), mirrored rings, newest at `pos`.
    d: [f32; 2 * NS_ORDER],
    q: [f32; 2 * NS_ORDER],
    pos: usize,
    /// This sample's d, from `target` to `update`.
    pending: f32,
    /// Input history, mirrored: the last NS_WIN inputs in order are hist[hpos..hpos + NS_WIN].
    hist: [f32; 2 * NS_WIN],
    hpos: usize,
    count: usize,
}

impl NoiseShaper {
    fn new(gamma: f32, gamma2: f32) -> Self {
        let phase = NS_PHASE.fetch_add(NS_HOP as u32 / 4, core::sync::atomic::Ordering::Relaxed) as usize % NS_HOP;
        NoiseShaper {
            gamma,
            gamma2,
            pole: [0.0; NS_ORDER],
            zero: [0.0; NS_ORDER],
            d: [0.0; 2 * NS_ORDER],
            q: [0.0; 2 * NS_ORDER],
            pos: 0,
            pending: 0.0,
            hist: [0.0; 2 * NS_WIN],
            hpos: 0,
            count: phase,
        }
    }
    fn reset(&mut self) {
        let (g, g2, c) = (self.gamma, self.gamma2, self.count % NS_HOP);
        *self = NoiseShaper::new(g, g2);
        self.count = c;
    }
    /// The coder's target for input `x`: x plus the shaped past error.
    #[inline]
    fn target(&mut self, x: i32) -> i32 {
        if self.gamma == 0.0 {
            return x;
        }
        let (dw, qw) = (&self.d[self.pos..self.pos + NS_ORDER], &self.q[self.pos..self.pos + NS_ORDER]);
        let mut fb = 0f32;
        for k in 0..NS_ORDER {
            fb += self.pole[k] * dw[k] + self.zero[k] * qw[k];
        }
        // the feedback is a fraction of the noise; bound it so a bad LPC cannot run away
        let fb = fb.clamp(-(1 << 21) as f32, (1 << 21) as f32);
        self.pending = fb;
        (x as i64 + fb as i64).clamp(-(1 << 23), (1 << 23) - 1) as i32
    }
    /// After coding `x` (the input before shaping) to `recon`.
    #[inline]
    fn update(&mut self, x: i32, recon: i32) {
        if self.gamma == 0.0 {
            return;
        }
        let e = (recon as i64 - x as i64).clamp(-(1 << 22), 1 << 22) as f32;
        let d = self.pending;
        let q = (e - d).clamp(-(1 << 22) as f32, (1 << 22) as f32);
        self.pos = if self.pos == 0 { NS_ORDER - 1 } else { self.pos - 1 };
        self.d[self.pos] = d;
        self.d[self.pos + NS_ORDER] = d;
        self.q[self.pos] = q;
        self.q[self.pos + NS_ORDER] = q;
        let xf = x as f32;
        self.hist[self.hpos] = xf;
        self.hist[self.hpos + NS_WIN] = xf;
        self.hpos = if self.hpos + 1 == NS_WIN { 0 } else { self.hpos + 1 };
        self.count += 1;
        if self.count >= NS_HOP {
            self.count = 0;
            self.refit();
        }
    }
    /// LPC of the last NS_WIN inputs (Welch window, lag window, −40 dB white floor, Levinson).
    fn refit(&mut self) {
        let mut xw = [0f32; NS_WIN];
        let src = &self.hist[self.hpos..self.hpos + NS_WIN];
        for i in 0..NS_WIN {
            xw[i] = src[i] * NS_WELCH[i];
        }
        let mut r = [0f32; NS_ORDER + 1];
        for k in 0..=NS_ORDER {
            let (a, b) = (&xw[k..], &xw[..NS_WIN - k]);
            let mut acc = 0f32;
            for i in 0..NS_WIN - k {
                acc += a[i] * b[i];
            }
            r[k] = acc * NS_LAG[k];
        }
        if r[0] <= 1.0 {
            self.pole = [0.0; NS_ORDER];
            self.zero = [0.0; NS_ORDER];
            return; // silence: nothing to shape around
        }
        r[0] *= 1.0001;
        // Levinson-Durbin: a[1..=p] with A(z) = 1 − Σ a_k z^−k
        let mut a = [0f32; NS_ORDER + 1];
        let mut tmp = [0f32; NS_ORDER + 1];
        let mut err = r[0];
        for i in 1..=NS_ORDER {
            let mut acc = r[i];
            for j in 1..i {
                acc -= a[j] * r[i - j];
            }
            let k = acc / err;
            if !(k.abs() < 1.0) {
                self.pole = [0.0; NS_ORDER];
                self.zero = [0.0; NS_ORDER];
                return;
            }
            tmp[..i].copy_from_slice(&a[..i]);
            a[i] = k;
            for j in 1..i {
                a[j] = tmp[j] - k * tmp[i - j];
            }
            err *= 1.0 - k * k;
        }
        let (mut g1, mut g2) = (self.gamma, self.gamma2);
        for k in 0..NS_ORDER {
            self.pole[k] = a[k + 1] * g1;
            self.zero[k] = a[k + 1] * (g1 - g2);
            g1 *= self.gamma;
            g2 *= self.gamma2;
        }
    }
}

impl FullbandAdpcmFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    pub fn new(cfg: crate::fullband::Config) -> Self {
        // the float version's with_all4(bits, order, adapt, 0.5, 0.5, floor, mu, 0.0, no dither,
        // no noise feedback, leaks)
        let mk = |bits: u8| BandCoderFx::new(bits, cfg.pred_order, cfg.adapt, 0.5, 0.5, cfg.floor, cfg.mu, 0.0, cfg.leaks);
        FullbandAdpcmFx {
            cfg,
            a: mk(cfg.bits_a),
            b: mk(cfg.bits_b),
            preemph: (cfg.preemph * 32768.0 + 0.5) as i32,
            pre: [0; 2],
            de: [0; 2],
            shapers: [NoiseShaper::new(cfg.shape, cfg.shape_zero), NoiseShaper::new(cfg.shape, cfg.shape_zero)],
        }
    }
    /// [`Self::new`] built straight into `slot` (see [`SubbandAdpcmFx::new_in`]); the largest
    /// temporary is one noise shaper (~4.4 KB).
    pub fn new_in(slot: &mut core::mem::MaybeUninit<Self>, cfg: crate::fullband::Config) -> &mut Self {
        // SAFETY: a MaybeUninit's pointer is valid and aligned; write_at writes every field
        unsafe {
            Self::write_at(slot.as_mut_ptr(), cfg);
            slot.assume_init_mut()
        }
    }
    /// [`Self::new`] over this codec, in place (a mode change).
    pub fn rebuild(&mut self, cfg: crate::fullband::Config) {
        // SAFETY: from a &mut; the old value needs no drop (no field has one)
        unsafe { Self::write_at(self, cfg) }
    }
    /// [`Self::new`] written into `p` a part at a time; whatever was there is overwritten, not
    /// dropped.  The same state as `new`, field for field (the shapers take their phases in
    /// the same order).
    ///
    /// # Safety
    /// `p` is valid for writes and aligned.
    #[inline(never)]
    pub unsafe fn write_at(p: *mut Self, cfg: crate::fullband::Config) {
        // every field is written below: adding one to FullbandAdpcmFx fails this pattern
        let _ = |c: &Self| {
            let FullbandAdpcmFx { cfg: _, a: _, b: _, preemph: _, pre: _, de: _, shapers: _ } = c;
        };
        use core::ptr::addr_of_mut;
        let mk = |bits: u8| BandCoderFx::new(bits, cfg.pred_order, cfg.adapt, 0.5, 0.5, cfg.floor, cfg.mu, 0.0, cfg.leaks);
        addr_of_mut!((*p).cfg).write(cfg);
        addr_of_mut!((*p).a).write(mk(cfg.bits_a));
        addr_of_mut!((*p).b).write(mk(cfg.bits_b));
        addr_of_mut!((*p).preemph).write((cfg.preemph * 32768.0 + 0.5) as i32);
        addr_of_mut!((*p).pre).write([0; 2]);
        addr_of_mut!((*p).de).write([0; 2]);
        let shapers = addr_of_mut!((*p).shapers) as *mut NoiseShaper;
        for k in 0..2 {
            shapers.add(k).write(NoiseShaper::new(cfg.shape, cfg.shape_zero));
        }
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn emit(&mut self, ya: [i32; GROUP], yb: [i32; GROUP], left: &mut Group, right: &mut Group) {
        let alpha = self.preemph as i64;
        for i in 0..GROUP {
            let (mut oa, mut ob) = (ya[i], yb[i]);
            if alpha != 0 {
                oa = oa.wrapping_add(((alpha * self.de[0] as i64) >> 15) as i32);
                ob = ob.wrapping_add(((alpha * self.de[1] as i64) >> 15) as i32);
                self.de = [oa, ob];
            }
            let (l, r) = if self.cfg.mono {
                (oa, oa)
            } else if self.cfg.mid_side {
                (oa.wrapping_add(ob), oa.wrapping_sub(ob))
            } else {
                (oa, ob)
            };
            left[i] = clamp24(l);
            right[i] = clamp24(r);
        }
    }
}

impl Encoder for FullbandAdpcmFx {
    fn bits_per_group(&self) -> u32 {
        (GROUP as u32) * (self.cfg.bits_a as u32 + self.cfg.bits_b as u32)
    }
    fn algorithmic_delay(&self) -> u32 {
        0
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn encode(&mut self, left: &Group, right: &Group) -> GroupBits {
        let alpha = self.preemph as i64;
        let mut codes = [0u32; 2 * GROUP];
        for i in 0..GROUP {
            let (l, r) = (left[i], right[i]);
            let (mut xa, mut xb) = if self.cfg.mono {
                (l, 0)
            } else if self.cfg.mid_side {
                ((l + r) >> 1, (l - r) >> 1)
            } else {
                (l, r)
            };
            if alpha != 0 {
                let (va, vb) = (xa, xb);
                xa = va - ((alpha * self.pre[0] as i64) >> 15) as i32;
                xb = vb - ((alpha * self.pre[1] as i64) >> 15) as i32;
                self.pre = [va, vb];
            }
            let ta = self.shapers[0].target(xa);
            let (ca, ra) = self.a.encode_recon(ta);
            self.shapers[0].update(xa, ra);
            if self.cfg.mono {
                codes[i] = ca;
            } else {
                let tb = self.shapers[1].target(xb);
                let (cb, rb) = self.b.encode_recon(tb);
                self.shapers[1].update(xb, rb);
                codes[2 * i] = ca;
                codes[2 * i + 1] = cb;
            }
        }
        // the float codec's layout: every code's top bits first (the BCH-protected run)
        pack_planes(&self.cfg, &codes)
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
        self.pre = [0; 2];
        for s in &mut self.shapers {
            s.reset();
        }
    }
}

impl Decoder for FullbandAdpcmFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn decode(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group) {
        let c = unpack_planes(&self.cfg, bits);
        let mut ya = [0i32; GROUP];
        let mut yb = [0i32; GROUP];
        for i in 0..GROUP {
            if self.cfg.mono {
                ya[i] = self.a.decode(c[i]);
            } else {
                ya[i] = self.a.decode(c[2 * i]);
                yb[i] = self.b.decode(c[2 * i + 1]);
            }
        }
        self.emit(ya, yb, left, right);
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn conceal(&mut self, left: &mut Group, right: &mut Group) {
        let mut ya = [0i32; GROUP];
        let mut yb = [0i32; GROUP];
        for i in 0..GROUP {
            ya[i] = self.a.conceal();
            yb[i] = self.b.conceal();
        }
        self.emit(ya, yb, left, right);
    }
    fn reset(&mut self) {
        self.a.reset();
        self.b.reset();
        self.de = [0; 2];
    }
}


// ---- crate::fullband's plane packing, verbatim
use crate::fullband::Config;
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


#[cfg(test)]
mod tests {
    //! The optimised `fx::FullbandAdpcmFx` against this verbatim copy: every group's bits and
    //! every decoded sample, on synthetic and hostile input, garbage and short groups,
    //! concealment, decoder snapshots, resets and rebuilds; and (`--ignored`) on the codec-lab
    //! reference tracks.
    extern crate std;
    use super::FullbandAdpcmFx as RefFx;
    use crate::fullband::presets;
    use crate::fx::{DecoderSnapshot, FullbandAdpcmFx as NewFx};
    use crate::{Decoder, Encoder, Group, GroupBits, GROUP};
    use std::vec::Vec;

    const FS: i32 = 1 << 23;

    struct Rng(u32);
    impl Rng {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0
        }
        /// Uniform in [−2^23, 2^23).
        fn full(&mut self) -> i32 {
            (self.next() as i32) >> 8
        }
    }

    /// Stereo test programme, `n` samples: tones, sweeps, noise, and the hostile parts (full-scale
    /// squares and alternation, clipped noise, impulses, DC steps, silence, ±2^23 extremes).
    fn programme(n: usize, seed: u32) -> (Vec<i32>, Vec<i32>) {
        let mut r = Rng(seed | 1);
        let (mut l, mut rr) = (Vec::with_capacity(n), Vec::with_capacity(n));
        let seg = 6000;
        for i in 0..n {
            let t = i as f64 / 48_000.0;
            let k = (i / seg) % 14;
            let s = |f: f64, a: f64| ((2.0 * core::f64::consts::PI * f * t).sin() * a * FS as f64) as i32;
            let (a, b) = match k {
                0 => (s(440.0, 0.3) + s(1700.0, 0.1), s(220.0, 0.4) - s(5000.0, 0.05)),
                1 => (r.full() >> 4, r.full() >> 6),
                2 => (r.full(), r.full()),                                      // full-scale white noise
                3 => (if (i / 37) % 2 == 0 { FS - 1 } else { -FS }, if (i / 5) % 2 == 0 { -FS } else { FS - 1 }), // squares
                4 => (if i % 2 == 0 { FS - 1 } else { -FS }, if i % 2 == 0 { -FS } else { FS - 1 }), // Nyquist at full scale
                5 => (if i % 997 == 0 { FS - 1 } else { 0 }, if i % 431 == 0 { -FS } else { 0 }), // impulses
                6 => (if (i / 1500) % 2 == 0 { FS / 2 } else { -FS / 3 }, FS - 1),  // DC steps, DC at the rail
                7 => (0, 0),                                                     // silence
                8 => {
                    let f = 20.0 * (1200.0f64).powf((i % seg) as f64 / seg as f64); // 20 Hz-24 kHz sweep
                    let v = ((2.0 * core::f64::consts::PI * f * t).sin() * 0.9 * FS as f64) as i32;
                    (v, -v)
                }
                9 => ((r.full() as i64 * 3 / 2).clamp(-(FS as i64), FS as i64 - 1) as i32, (s(19_000.0, 1.2)).clamp(-FS, FS - 1)), // clipped
                10 => (s(1000.0, 0.000_01), s(30.0, 0.000_001)),                  // very quiet
                11 => (r.full() >> 20, r.full() >> 18),                           // a few LSBs of noise
                12 => (s(12_000.0, 0.5), s(23_000.0, 0.5)),
                _ => (r.full() & !0xFFFF, if r.next() & 1 == 0 { FS - 1 } else { -FS }), // random rails
            };
            l.push(a.clamp(-FS, FS - 1));
            rr.push(b.clamp(-FS, FS - 1));
        }
        (l, rr)
    }

    fn all_presets() -> impl Iterator<Item = (&'static str, crate::fullband::Config)> {
        presets::ALL.iter().chain(presets::LAB.iter()).copied()
    }

    /// Encode and decode `l`/`r` with both codecs; every group's bits and decoded samples must
    /// match.  `hostile`: also concealments, garbage and short groups into the decoders,
    /// snapshots restored, resets.
    fn compare(name: &str, cfg: crate::fullband::Config, l: &[i32], r: &[i32], hostile: bool, seed: u32) {
        let (mut eo, mut en) = (RefFx::new(cfg), NewFx::new(cfg));
        let (mut d_o, mut dn) = (RefFx::new(cfg), NewFx::new(cfg));
        // the shaped lab presets' refit phase comes from a shared counter: give both the same
        eo.set_phases(en.shaper_phases());
        let mut rng = Rng(seed ^ 0x5eed_1234 | 1);
        let mut snap = None;
        for g in 0..l.len() / GROUP {
            let mut gl: Group = [0; GROUP];
            let mut gr: Group = [0; GROUP];
            gl.copy_from_slice(&l[g * GROUP..][..GROUP]);
            gr.copy_from_slice(&r[g * GROUP..][..GROUP]);
            let bo = eo.encode(&gl, &gr);
            let bn = en.encode(&gl, &gr);
            assert!(bo.bits == bn.bits && bo.len == bn.len, "{name}: group {g} encodes differently");
            let mut bits = bo;
            let mut conceal = false;
            if hostile {
                match rng.next() % 64 {
                    0 => conceal = true,
                    1 => bits = GroupBits { bits: ((rng.next() as u128) << 32 | rng.next() as u128) & ((1u128 << bo.len) - 1), len: bo.len },
                    2 => bits = GroupBits { bits: bo.bits >> 3, len: bo.len.saturating_sub(3) },
                    3 => bits = GroupBits { bits: 0, len: 0 },
                    4 => snap = Some((d_o.save(), dn.save_decoder())),
                    5 => {
                        if let Some((so, sn)) = &snap {
                            d_o.restore(so);
                            dn.restore_decoder(sn);
                        }
                    }
                    6 if rng.next() % 16 == 0 => {
                        Decoder::reset(&mut d_o);
                        Decoder::reset(&mut dn);
                    }
                    _ => {}
                }
            }
            let (mut ol, mut or, mut nl, mut nr) = ([0; GROUP], [0; GROUP], [0; GROUP], [0; GROUP]);
            if conceal {
                d_o.conceal(&mut ol, &mut or);
                dn.conceal(&mut nl, &mut nr);
            } else {
                d_o.decode(bits, &mut ol, &mut or);
                dn.decode(bits, &mut nl, &mut nr);
            }
            assert!(ol == nl && or == nr, "{name}: group {g} decodes differently");
        }
    }

    #[test]
    fn direct_codec_is_bit_exact_with_the_verbatim_reference() {
        let (l, r) = programme(14 * 6000 + 4000, 7);
        for (name, cfg) in all_presets() {
            compare(name, cfg, &l, &r, false, 1);
            compare(name, cfg, &l, &r, true, 2);
        }
        // random full-scale input, and its mid/side extremes, from several seeds
        for seed in 1..6u32 {
            let mut rng = Rng(seed * 0x9e37_79b9 | 1);
            let n = 40_000;
            let l: Vec<i32> = (0..n).map(|_| rng.full()).collect();
            let r: Vec<i32> = l.iter().map(|&v| if seed % 2 == 0 { -v.max(-(FS - 1)) } else { v }).collect();
            for (name, cfg) in all_presets() {
                compare(name, cfg, &l, &r, seed % 2 == 1, seed);
            }
        }
    }

    /// The 32-bit 2^x the fast coder uses is the 64-bit one for every input it can see (and
    /// a margin either side of the clamp).
    #[test]
    fn exp2_in_32_bits_is_exact() {
        for x in -(32 << 16)..(1 << 12) {
            assert_eq!(crate::fx::exp2_u32_for_test(x), super::exp2_q16_to_q30(x), "x = {x}");
        }
    }

    #[test]
    fn rebuilt_and_reset_codecs_stay_bit_exact() {
        let (l, r) = programme(30_000, 11);
        for (name, cfg) in all_presets() {
            let (mut eo, mut d_o) = (RefFx::new(cfg), RefFx::new(cfg));
            let mut slot = core::mem::MaybeUninit::uninit();
            let en = NewFx::new_in(&mut slot, presets::FB192M);
            let mut dslot = core::mem::MaybeUninit::uninit();
            let dn = NewFx::new_in(&mut dslot, presets::FB384);
            // use them as another preset first, then rebuild in place
            for g in 0..500 {
                let gl: Group = [l[g * 4], l[g * 4 + 1], l[g * 4 + 2], l[g * 4 + 3]];
                let b = en.encode(&gl, &gl);
                let (mut a, mut c) = ([0; GROUP], [0; GROUP]);
                dn.decode(b, &mut a, &mut c);
            }
            en.rebuild(cfg);
            dn.rebuild(cfg);
            eo.set_phases(en.shaper_phases());
            for g in 0..l.len() / GROUP {
                if g == 3000 {
                    Encoder::reset(&mut eo);
                    Encoder::reset(en);
                    Decoder::reset(&mut d_o);
                    Decoder::reset(dn);
                }
                let gl: Group = l[g * 4..][..4].try_into().unwrap();
                let gr: Group = r[g * 4..][..4].try_into().unwrap();
                let (bo, bn) = (eo.encode(&gl, &gr), en.encode(&gl, &gr));
                assert!(bo.bits == bn.bits && bo.len == bn.len, "{name}: group {g}");
                let (mut ol, mut or, mut nl, mut nr) = ([0; GROUP], [0; GROUP], [0; GROUP], [0; GROUP]);
                d_o.decode(bo, &mut ol, &mut or);
                dn.decode(bn, &mut nl, &mut nr);
                assert!(ol == nl && or == nr, "{name}: group {g} decodes differently");
            }
        }
    }

    /// A 16/24/32-bit PCM WAV (stereo or mono), as 24-bit samples.
    fn read_wav(path: &str) -> Option<(Vec<i32>, Vec<i32>)> {
        let d = std::fs::read(path).ok()?;
        let (mut p, mut ch, mut bits, mut out) = (12usize, 0usize, 0usize, None);
        while p + 8 <= d.len() {
            let id = &d[p..p + 4];
            let n = u32::from_le_bytes(d[p + 4..p + 8].try_into().unwrap()) as usize;
            let body = &d[p + 8..(p + 8 + n).min(d.len())];
            if id == b"fmt " {
                ch = u16::from_le_bytes([body[2], body[3]]) as usize;
                bits = u16::from_le_bytes([body[14], body[15]]) as usize;
            } else if id == b"data" {
                let w = bits / 8;
                let frames = body.len() / (w * ch);
                let s = |f: usize, c: usize| -> i32 {
                    let o = (f * ch + c) * w;
                    match w {
                        2 => (i16::from_le_bytes([body[o], body[o + 1]]) as i32) << 8,
                        3 => (body[o] as i32) | (body[o + 1] as i32) << 8 | ((body[o + 2] as i8) as i32) << 16,
                        _ => i32::from_le_bytes(body[o..o + 4].try_into().unwrap()) >> 8,
                    }
                };
                let l: Vec<i32> = (0..frames).map(|f| s(f, 0)).collect();
                let r: Vec<i32> = (0..frames).map(|f| s(f, ch - 1)).collect();
                out = Some((l, r));
            }
            p += 8 + n + (n & 1);
        }
        out
    }

    /// The codec-lab reference tracks (`docs/codec/quality1.md`): `OSRF_DIRECT_TRACKS` (colon-
    /// separated WAVs) or the five in `~/Documents/codec_listen/quality1/`.  Whole tracks, both
    /// shipping presets and the lab ones, clean and with hostile decoder input.
    #[test]
    #[ignore = "needs the reference tracks; cargo test -- --ignored"]
    fn direct_codec_is_bit_exact_on_the_reference_tracks() {
        let list = std::env::var("OSRF_DIRECT_TRACKS").unwrap_or_else(|_| {
            let h = std::env::var("HOME").unwrap_or_default();
            ["frontier", "wintercircle", "creation", "notes", "synth"]
                .iter()
                .map(|t| std::format!("{h}/Documents/codec_listen/quality1/{t}_REF.wav"))
                .collect::<Vec<_>>()
                .join(":")
        });
        let mut done = 0;
        for path in list.split(':') {
            let Some((l, r)) = read_wav(path) else {
                std::eprintln!("skipped (unreadable): {path}");
                continue;
            };
            for (name, cfg) in all_presets() {
                compare(name, cfg, &l, &r, false, 3);
                compare(name, cfg, &l, &r, true, 4);
            }
            std::eprintln!("bit-exact: {path} ({} samples)", l.len());
            done += 1;
        }
        assert!(done > 0, "no track read");
    }
}

impl FullbandAdpcmFx {
    /// Test hooks: the noise shapers' refit phases, and the decoder state (verbatim fields).
    pub(crate) fn set_phases(&mut self, p: [usize; 2]) {
        self.shapers[0].count = p[0];
        self.shapers[1].count = p[1];
    }
    pub(crate) fn save(&self) -> (BandCoderFx, BandCoderFx, [i32; 2]) {
        (self.a, self.b, self.de)
    }
    pub(crate) fn restore(&mut self, s: &(BandCoderFx, BandCoderFx, [i32; 2])) {
        // only what the decoder changes (as fx::FullbandDecState): the quantiser tables are fixed
        self.a = s.0;
        self.b = s.1;
        self.de = s.2;
    }
}
