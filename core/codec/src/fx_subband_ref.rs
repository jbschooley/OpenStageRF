// SPDX-License-Identifier: AGPL-3.0-or-later
//! Test only: the sub-band fixed-point codec (`standard`, `clear`, `low_latency`, `range`, the
//! lab presets, the noise-shaped encoder `SubbandAdpcmNsFx`) exactly as it was before
//! `standard-fast` (2026-10-16, direct-fast ffb76c77), kept verbatim (band coder, QMF banks,
//! stereo switch, noise shaper, decoder snapshot; the portable DSP twins as the kernels) so a
//! test can hold the optimised `fx::SubbandAdpcmFx` / `fx::SubbandAdpcmNsFx` to it bit for bit.
//! Do not edit: it is the reference.
#![allow(dead_code, clippy::all)]

use crate::adpcm::{exp2f, log2f, Leaks, MAX_ORDER};
use crate::fx::dsp::portable as dsp;
use crate::fx::EXP2_TAB;
use crate::qmf::{Taps, H16, H24, H32, H8, L32D5, L32D7, L32D9};
use crate::sbadpcm::{Alloc, Config, StereoMode};
use crate::{clamp24, Decoder, Encoder, Group, GroupBits, GROUP};

const Q16: i32 = 1 << 16;
const Q30: i64 = 1 << 30;


/// 2^(x/65536) as Q30 for x in [−31·65536, 0].  Result in [2^−31, 1]·2^30.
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

/// log2 of a Q30 value in (0, 2^31): Q16 result in [−30, 1]·65536.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn log2_q30_to_q16(v: u32) -> i32 {
    if v == 0 {
        return -31 * Q16;
    }
    let lz = v.leading_zeros() as i32; // 0 for [2^31, 2^32), 1 for [2^30, 2^31) ...
    let n = 1 - lz; // integer part: v ≈ 2^(30 + n)
    let m = if lz >= 1 { v << (lz - 1) } else { v }; // normalised to [2^30, 2^31)
    // binary search k with TAB[k] ≤ m < TAB[k+1] (k ≤ 255): the largest such k, a bit at a
    // time, eight steps with no branch on the data (the table is increasing, so this is the
    // k a bisection of [0, 256] finds, 255 when m is past the table's top)
    let mut a = 0usize;
    let mut step = 128;
    while step > 0 {
        a += if EXP2_TAB[a + step] <= m { step } else { 0 };
        step >>= 1;
    }
    let lo = EXP2_TAB[a];
    let hi = EXP2_TAB[a + 1];
    // 0..256 → 1/65536 units.  For v below 2^31 (m normalised, below the table's top) in 32
    // bits: m − lo < hi − lo < 2^23 (the table's widest step, `log2_division_fits_32_bits`),
    // so the dividend is below 2^31 and the quotient is the one the 64-bit division gives.  The
    // M7 has a 32-bit divide; a 64-bit one is a library call.
    let frac = if lz >= 1 {
        ((m - lo) << 8) / (hi - lo).max(1)
    } else {
        (((m as u64 - lo as u64) << 8) / (hi - lo).max(1) as u64) as u32
    };
    n * Q16 + ((a as i32) << 8) + frac as i32
}

#[inline]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn q30(x: f32) -> i32 {
    (x * Q30 as f32 + if x >= 0.0 { 0.5 } else { -0.5 }) as i32
}
#[inline]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn q16(x: f32) -> i32 {
    (x * Q16 as f32 + if x >= 0.0 { 0.5 } else { -0.5 }) as i32
}


// ------------------------------------------------------------- band coder

const LOG_STEP_MAX: i32 = -2 * Q16;
const LOG_STEP_MAX_1BIT: i32 = -3 * Q16;
const LMS_MU_F: f32 = 0.004;
const MAX_LEVELS: usize = 128;

/// Predictor arithmetic is packed 16-bit: coefficients in Q13 (±4.0) as
/// halfword pairs, the reconstructed-sample and difference histories as
/// 16-bit values (the 24-bit band sample scaled down by 256), so each pair
/// of taps is one `SMLALD` and each pair of coefficient updates a handful
/// of lane-wise instructions.  The precision cost was measured at
/// ≤ 0.1 dB before this was written (the `_fx16` lab variant).  The
/// difference history is a mirrored ring of halfwords: every value is
/// written at `pos` and `pos + MAX_ORDER`, so the newest `n` are the
/// contiguous halfwords `d[pos..pos + n]`, read as pairs (unaligned word
/// reads, which the M33 does natively).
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
#[derive(Clone, Copy)]
pub struct BandState {
    top_run: u8,
    last_sign: i8,
    log_step: i32,
    a: u32,
    x: u32,
    b: [u32; PAIRS],
    d: [i16; RING],
    dpos: usize,
}

impl BandCoderFx {
    fn state_into(&self, s: &mut BandState) {
        s.top_run = self.top_run;
        s.last_sign = self.last_sign;
        s.log_step = self.log_step;
        s.a = self.a;
        s.x = self.x;
        s.b = self.b;
        s.d = self.d;
        s.dpos = self.dpos;
    }
    fn state(&self) -> BandState {
        BandState { top_run: self.top_run, last_sign: self.last_sign, log_step: self.log_step, a: self.a, x: self.x, b: self.b, d: self.d, dpos: self.dpos }
    }
    fn set_state(&mut self, s: &BandState) {
        self.top_run = s.top_run;
        self.last_sign = s.last_sign;
        self.log_step = s.log_step;
        self.a = s.a;
        self.x = s.x;
        self.b = s.b;
        self.d = s.d;
        self.dpos = s.dpos;
    }
}

/// A decoder's state, saved and put back: a pack copies it at a streamed block's start and
/// restores it when the block's check changed a group already decoded (D49).  Only what the
/// decoder changes, not the tables or the encoder's half: a few hundred bytes to ~2 KB,
/// where a copy of the whole codec was 8.5-18.8 KB and ~90 us on the RP2350 (2026-10-01).
pub trait DecoderSnapshot {
    type State: Copy;
    fn save_decoder(&self) -> Self::State;
    /// The same into an existing state, written in place.
    fn save_decoder_into(&self, s: &mut Self::State);
    fn restore_decoder(&mut self, s: &Self::State);
}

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

    /// Re-point at `wa·A + wb·B` with weights in half units (`wa2 = 2·wa`,
    /// each of −2, −1, 0, 1, 2), the exact linear transform the stereo
    /// domain switch needs.  See [`crate::adpcm::BandCoder::combine`].
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn combine(&mut self, a: &Self, wa2: i32, b: &Self, wb2: i32) {
        debug_assert!(a.dpos == b.dpos);
        let dom = if wb2.abs() > wa2.abs() { b } else { a };
        let mix = |p: i32, q: i32| -> i32 { ((wa2 * p + wb2 * q) >> 1).clamp(-32768, 32767) };
        self.x = dsp::pack(mix(dsp::lo(a.x), dsp::lo(b.x)), mix(dsp::hi(a.x), dsp::hi(b.x)));
        for i in 0..RING {
            self.d[i] = mix(a.d[i] as i32, b.d[i] as i32) as i16;
        }
        self.dpos = a.dpos;
        self.a = dom.a;
        self.b = dom.b;
        let max = if self.bits == 1 { LOG_STEP_MAX_1BIT } else { LOG_STEP_MAX };
        let sa = exp2_q16_to_q30(a.log_step) as u64;
        let sb = exp2_q16_to_q30(b.log_step) as u64;
        let step2 = wa2.unsigned_abs() as u64 * sa + wb2.unsigned_abs() as u64 * sb; // 2·step, Q30
        let floor2 = 2 * exp2_q16_to_q30(self.floor) as u64;
        let v = step2.max(floor2).min(u32::MAX as u64) as u32;
        self.log_step = (log2_q30_to_q16(v) - Q16).clamp(self.floor, max);
        self.last_sign = dom.last_sign;
        self.top_run = 0;
    }

    /// [`Self::combine`] on both coders of a pair at once, in place: `a` becomes
    /// `combine(a, t[0][0], b, t[0][1])` and `b` becomes `combine(a, t[1][0], b, t[1][1])` of
    /// the old pair, the same function bit for bit with no copy of either coder (see
    /// [`ChannelFx::switch_pair`]).  Every element of the histories is read once, before
    /// either output is written.
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn switch_pair(a: &mut Self, b: &mut Self, t: [[i32; 2]; 2]) {
        debug_assert!(a.dpos == b.dpos);
        let (ax, bx) = (a.x, b.x);
        let (lo, hi) = ((dsp::lo(ax), dsp::lo(bx)), (dsp::hi(ax), dsp::hi(bx)));
        a.x = dsp::pack(mix_hist(t[0], lo.0, lo.1), mix_hist(t[0], hi.0, hi.1));
        b.x = dsp::pack(mix_hist(t[1], lo.0, lo.1), mix_hist(t[1], hi.0, hi.1));
        mix_hist_pair_in_place(&mut a.d, &mut b.d, t);
        b.dpos = a.dpos;
        // the predictor and the last sign come from the heavier input (combine's `dom`)
        match (t[0][1].abs() > t[0][0].abs(), t[1][1].abs() > t[1][0].abs()) {
            (false, true) => {}
            (true, false) => {
                core::mem::swap(&mut a.a, &mut b.a);
                core::mem::swap(&mut a.b, &mut b.b);
                core::mem::swap(&mut a.last_sign, &mut b.last_sign);
            }
            (false, false) => {
                b.a = a.a;
                b.b = a.b;
                b.last_sign = a.last_sign;
            }
            (true, true) => {
                a.a = b.a;
                a.b = b.b;
                a.last_sign = b.last_sign;
            }
        }
        let (la, lb) = (a.log_step, b.log_step);
        a.log_step = a.combined_log_step(la, t[0][0], lb, t[0][1]);
        b.log_step = b.combined_log_step(la, t[1][0], lb, t[1][1]);
        a.top_run = 0;
        b.top_run = 0;
    }

    /// [`Self::combine`]'s step: `log2(|wa2|·2^la + |wb2|·2^lb)` (the weights in half units),
    /// held to this coder's floor and ceiling.  A zero weight's 2^x is not computed (it is
    /// multiplied by 0 in combine).
    #[inline(never)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn combined_log_step(&self, la: i32, wa2: i32, lb: i32, wb2: i32) -> i32 {
        let max = if self.bits == 1 { LOG_STEP_MAX_1BIT } else { LOG_STEP_MAX };
        let term = |w: i32, l: i32| if w == 0 { 0 } else { w.unsigned_abs() as u64 * exp2_q16_to_q30(l) as u64 };
        let step2 = term(wa2, la) + term(wb2, lb); // 2·step, Q30
        let floor2 = 2 * exp2_q16_to_q30(self.floor) as u64;
        let v = step2.max(floor2).min(u32::MAX as u64) as u32;
        (log2_q30_to_q16(v) - Q16).clamp(self.floor, max)
    }
}


const MAX_TAPS: usize = 32;
const TAP_RING: usize = 2 * MAX_TAPS;

#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn coefs(taps: Taps) -> [i32; MAX_TAPS] {
    let mut c = [0i32; MAX_TAPS];
    let src: &[f32] = match taps {
        Taps::T8 => &H8,
        Taps::T16 => &H16,
        Taps::T24 => &H24,
        Taps::T32 => &H32,
        Taps::L32D9 => &L32D9,
        Taps::L32D7 => &L32D7,
        Taps::L32D5 => &L32D5,
        // the trees build each stage from its own prototype (Taps::stage1 / stage2)
        Taps::M16x8 | Taps::M16xD9 => &H16,
    };
    for (i, v) in src.iter().enumerate() {
        c[i] = q30(*v);
    }
    c
}

#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq, Debug))] // the stereo switch's equivalence test
pub struct AnalysisFx {
    n: usize,
    h: [i32; MAX_TAPS],
    hist: [i32; TAP_RING], // mirrored ring, newest at pos
    pos: usize,
}

impl AnalysisFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn new(taps: Taps) -> Self {
        AnalysisFx {
            n: taps.len(),
            h: coefs(taps),
            hist: [0; TAP_RING],
            pos: 0,
        }
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn reset(&mut self) {
        self.hist = [0; TAP_RING];
        self.pos = 0;
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn combine(&mut self, a: &Self, wa2: i32, b: &Self, wb2: i32) {
        debug_assert!(a.pos == b.pos);
        for i in 0..TAP_RING {
            self.hist[i] = ((wa2 as i64 * a.hist[i] as i64 + wb2 as i64 * b.hist[i] as i64) >> 1) as i32;
        }
        self.pos = a.pos;
    }
    /// [`Self::combine`] on a pair in place (as [`BandCoderFx::switch_pair`]).
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn switch_pair(a: &mut Self, b: &mut Self, t: [[i32; 2]; 2]) {
        debug_assert!(a.pos == b.pos);
        mix_pair_in_place(&mut a.hist, &mut b.hist, t);
        b.pos = a.pos;
    }
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn push(&mut self, x: i32) {
        self.pos = if self.pos == 0 { MAX_TAPS - 1 } else { self.pos - 1 };
        self.hist[self.pos] = x;
        self.hist[self.pos + MAX_TAPS] = x;
    }
    /// Two samples in, (low, high) out at half rate.
    #[inline]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn process(&mut self, x0: i32, x1: i32) -> (i32, i32) {
        self.push(x0);
        self.push(x1);
        let n = self.n;
        let mut even = 0i64; // taps with even k
        let mut odd = 0i64;
        let win = &self.hist[self.pos..self.pos + n];
        let (e, o) = dsp::fir_even_odd(win, &self.h[..n], n / 2);
        even += e;
        odd += o;
        (((even + odd) >> 30) as i32, ((even - odd) >> 30) as i32)
    }
}

#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq, Debug))] // the stereo switch's equivalence test
pub struct SynthesisFx {
    half: usize,
    h: [i32; MAX_TAPS],
    lo_hist: [i32; MAX_TAPS], // mirrored rings of MAX_TAPS / 2, newest at pos
    hi_hist: [i32; MAX_TAPS],
    pos: usize,
}

impl SynthesisFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn new(taps: Taps) -> Self {
        SynthesisFx {
            half: taps.len() / 2,
            h: coefs(taps),
            lo_hist: [0; MAX_TAPS],
            hi_hist: [0; MAX_TAPS],
            pos: 0,
        }
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn reset(&mut self) {
        self.lo_hist = [0; MAX_TAPS];
        self.hi_hist = [0; MAX_TAPS];
        self.pos = 0;
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn combine(&mut self, a: &Self, wa2: i32, b: &Self, wb2: i32) {
        debug_assert!(a.pos == b.pos);
        for i in 0..MAX_TAPS {
            self.lo_hist[i] = ((wa2 as i64 * a.lo_hist[i] as i64 + wb2 as i64 * b.lo_hist[i] as i64) >> 1) as i32;
            self.hi_hist[i] = ((wa2 as i64 * a.hi_hist[i] as i64 + wb2 as i64 * b.hi_hist[i] as i64) >> 1) as i32;
        }
        self.pos = a.pos;
    }
    /// [`Self::combine`] on a pair in place (as [`BandCoderFx::switch_pair`]).
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn switch_pair(a: &mut Self, b: &mut Self, t: [[i32; 2]; 2]) {
        debug_assert!(a.pos == b.pos);
        mix_pair_in_place(&mut a.lo_hist, &mut b.lo_hist, t);
        mix_pair_in_place(&mut a.hi_hist, &mut b.hi_hist, t);
        b.pos = a.pos;
    }
    /// One (low, high) pair in, two samples out.
    #[inline]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn process(&mut self, lo: i32, hi: i32) -> (i32, i32) {
        const HALF_RING: usize = MAX_TAPS / 2;
        let half = self.half;
        self.pos = if self.pos == 0 { HALF_RING - 1 } else { self.pos - 1 };
        self.lo_hist[self.pos] = lo;
        self.lo_hist[self.pos + HALF_RING] = lo;
        self.hi_hist[self.pos] = hi;
        self.hi_hist[self.pos + HALF_RING] = hi;
        let mut y0 = 0i64;
        let mut y1 = 0i64;
        let lw = &self.lo_hist[self.pos..self.pos + half];
        let hw = &self.hi_hist[self.pos..self.pos + half];
        let (a, b) = dsp::synth_pairs(lw, hw, &self.h[..2 * half], half);
        y0 += a;
        y1 += b;
        ((y0 >> 29) as i32, (y1 >> 29) as i32)
    }
}

#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq, Debug))] // the stereo switch's equivalence test
pub struct Tree4AnalysisFx {
    s1: AnalysisFx,
    s2_lo: AnalysisFx,
    s2_hi: AnalysisFx,
}

impl Tree4AnalysisFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn new(taps: Taps) -> Self {
        Tree4AnalysisFx {
            s1: AnalysisFx::new(taps.stage1()),
            s2_lo: AnalysisFx::new(taps.stage2()),
            s2_hi: AnalysisFx::new(taps.stage2()),
        }
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn reset(&mut self) {
        self.s1.reset();
        self.s2_lo.reset();
        self.s2_hi.reset();
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn combine(&mut self, a: &Self, wa2: i32, b: &Self, wb2: i32) {
        self.s1.combine(&a.s1, wa2, &b.s1, wb2);
        self.s2_lo.combine(&a.s2_lo, wa2, &b.s2_lo, wb2);
        self.s2_hi.combine(&a.s2_hi, wa2, &b.s2_hi, wb2);
    }
    /// [`Self::combine`] on a pair in place (as [`BandCoderFx::switch_pair`]).
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn switch_pair(a: &mut Self, b: &mut Self, t: [[i32; 2]; 2]) {
        AnalysisFx::switch_pair(&mut a.s1, &mut b.s1, t);
        AnalysisFx::switch_pair(&mut a.s2_lo, &mut b.s2_lo, t);
        AnalysisFx::switch_pair(&mut a.s2_hi, &mut b.s2_hi, t);
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn process(&mut self, x: &[i32; 4]) -> [i32; 4] {
        let (l0, h0) = self.s1.process(x[0], x[1]);
        let (l1, h1) = self.s1.process(x[2], x[3]);
        let (ll, lh) = self.s2_lo.process(l0, l1);
        let (hl, hh) = self.s2_hi.process(h0, h1);
        [ll, lh, hh, hl]
    }
}

#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq, Debug))] // the stereo switch's equivalence test
pub struct Tree4SynthesisFx {
    s2_lo: SynthesisFx,
    s2_hi: SynthesisFx,
    s1: SynthesisFx,
}

impl Tree4SynthesisFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn new(taps: Taps) -> Self {
        Tree4SynthesisFx {
            s2_lo: SynthesisFx::new(taps.stage2()),
            s2_hi: SynthesisFx::new(taps.stage2()),
            s1: SynthesisFx::new(taps.stage1()),
        }
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn reset(&mut self) {
        self.s2_lo.reset();
        self.s2_hi.reset();
        self.s1.reset();
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn combine(&mut self, a: &Self, wa2: i32, b: &Self, wb2: i32) {
        self.s2_lo.combine(&a.s2_lo, wa2, &b.s2_lo, wb2);
        self.s2_hi.combine(&a.s2_hi, wa2, &b.s2_hi, wb2);
        self.s1.combine(&a.s1, wa2, &b.s1, wb2);
    }
    /// [`Self::combine`] on a pair in place (as [`BandCoderFx::switch_pair`]).
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn switch_pair(a: &mut Self, b: &mut Self, t: [[i32; 2]; 2]) {
        SynthesisFx::switch_pair(&mut a.s2_lo, &mut b.s2_lo, t);
        SynthesisFx::switch_pair(&mut a.s2_hi, &mut b.s2_hi, t);
        SynthesisFx::switch_pair(&mut a.s1, &mut b.s1, t);
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn process(&mut self, bands: &[i32; 4]) -> [i32; 4] {
        let [ll, lh, hh, hl] = *bands;
        let (l0, l1) = self.s2_lo.process(ll, lh);
        let (h0, h1) = self.s2_hi.process(hl, hh);
        let (y0, y1) = self.s1.process(l0, h0);
        let (y2, y3) = self.s1.process(l1, h1);
        [y0, y1, y2, y3]
    }
}


/// Cycle profile of the pieces, for the on-chip bench: `cyc` reads a cycle
/// counter.  Returns cycles per call for (band encode order 26, band decode
/// order 26, band encode order 14, QMF analysis per group, QMF synthesis
/// per group, exp2 step, quantise 8-bit).  Runs in this crate's build
/// profile and from RAM like the codec itself.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
pub fn profile(cyc: fn() -> u32) -> [u32; 7] {
    const N: u32 = 4000;
    let mut seed = 0x9e37_79b9u32;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed >> 9) as i32 - (1 << 22)
    };
    let mut out = [0u32; 7];
    let mut e26 = BandCoderFx::new(8, 26, 0.7, 0.5, 0.5, -14.0, 8.0, 0.0, Leaks::DEFAULT);
    let mut d26 = e26;
    let mut e14 = BandCoderFx::new(8, 14, 0.7, 0.5, 0.5, -14.0, 8.0, 0.0, Leaks::DEFAULT);
    let (mut c0, mut c1, mut c2) = (0u64, 0u64, 0u64);
    for _ in 0..N {
        let x = noise();
        let t0 = cyc();
        let code = e26.encode(x);
        let t1 = cyc();
        let _ = d26.decode(code);
        let t2 = cyc();
        let _ = e14.encode(x);
        let t3 = cyc();
        c0 += t1.wrapping_sub(t0) as u64;
        c1 += t2.wrapping_sub(t1) as u64;
        c2 += t3.wrapping_sub(t2) as u64;
    }
    out[0] = (c0 / N as u64) as u32;
    out[1] = (c1 / N as u64) as u32;
    out[2] = (c2 / N as u64) as u32;
    let mut an = Tree4AnalysisFx::new(Taps::T16);
    let mut sy = Tree4SynthesisFx::new(Taps::T16);
    let (mut c3, mut c4) = (0u64, 0u64);
    for _ in 0..N {
        let x = [noise(), noise(), noise(), noise()];
        let t0 = cyc();
        let b = an.process(&x);
        let t1 = cyc();
        let _ = sy.process(&b);
        let t2 = cyc();
        c3 += t1.wrapping_sub(t0) as u64;
        c4 += t2.wrapping_sub(t1) as u64;
    }
    out[3] = (c3 / N as u64) as u32;
    out[4] = (c4 / N as u64) as u32;
    let (mut c5, mut c6) = (0u64, 0u64);
    let mut acc = 0i32;
    for i in 0..N {
        let ls = -14 * Q16 + (i as i32 % 700) * 1000;
        let t0 = cyc();
        let st = (exp2_q16_to_q30(ls) >> 7) as i32;
        let t1 = cyc();
        let m = e26.quantise_mag((noise().unsigned_abs() as i64) << 2, 128 * st.max(1));
        let t2 = cyc();
        acc = acc.wrapping_add(st).wrapping_add(m);
        c5 += t1.wrapping_sub(t0) as u64;
        c6 += t2.wrapping_sub(t1) as u64;
    }
    out[5] = (c5 / N as u64) as u32;
    out[6] = (c6 / N as u64) as u32 + (acc == 0x7fff_ffff) as u32;
    out
}

// ------------------------------------------------------------- the codec

const MODE_SMOOTH_SHIFT: u32 = 8; // 1/256 per group
const MODE_DWELL: u32 = 96;

#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq, Debug))] // the stereo switch's equivalence test
struct ChannelFx {
    analysis: Tree4AnalysisFx,
    synthesis: Tree4SynthesisFx,
    bands: [BandCoderFx; 4],
    pre: i32,
    de: i32,
    e0_pre: i32,
    e0_de: i32,
}

impl ChannelFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn new(taps: Taps, alloc: Alloc, cfg: &Config) -> Self {
        let mk = |k: usize| {
            BandCoderFx::new(
                alloc[k],
                cfg.pred_orders[k],
                cfg.adapt,
                cfg.shrink,
                cfg.grow,
                cfg.floor,
                cfg.mu,
                cfg.attack,
                cfg.leaks,
            )
            .with_pole_leak(cfg.pole_leaks[k])
            .with_a2_max(cfg.pole_a2_max[k])
        };
        ChannelFx {
            analysis: Tree4AnalysisFx::new(taps),
            synthesis: Tree4SynthesisFx::new(taps),
            bands: [mk(0), mk(1), mk(2), mk(3)],
            pre: 0,
            de: 0,
            e0_pre: 0,
            e0_de: 0,
        }
    }
    /// [`Self::new`] written into `p` a part at a time (see [`SubbandAdpcmFx::write_at`]).
    ///
    /// # Safety
    /// `p` is valid for writes and aligned.
    #[inline(never)]
    unsafe fn write_at(p: *mut Self, taps: Taps, alloc: Alloc, cfg: &Config) {
        // every field is written below: adding one to ChannelFx fails this pattern
        let _ = |c: &Self| {
            let ChannelFx { analysis: _, synthesis: _, bands: _, pre: _, de: _, e0_pre: _, e0_de: _ } = c;
        };
        use core::ptr::addr_of_mut;
        addr_of_mut!((*p).analysis).write(Tree4AnalysisFx::new(taps));
        addr_of_mut!((*p).synthesis).write(Tree4SynthesisFx::new(taps));
        let bands = addr_of_mut!((*p).bands) as *mut BandCoderFx;
        for k in 0..4 {
            bands.add(k).write(
                BandCoderFx::new(alloc[k], cfg.pred_orders[k], cfg.adapt, cfg.shrink, cfg.grow, cfg.floor, cfg.mu, cfg.attack, cfg.leaks)
                    .with_pole_leak(cfg.pole_leaks[k])
                    .with_a2_max(cfg.pole_a2_max[k]),
            );
        }
        addr_of_mut!((*p).pre).write(0);
        addr_of_mut!((*p).de).write(0);
        addr_of_mut!((*p).e0_pre).write(0);
        addr_of_mut!((*p).e0_de).write(0);
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn reset(&mut self) {
        self.analysis.reset();
        self.synthesis.reset();
        for b in &mut self.bands {
            b.reset();
        }
        self.pre = 0;
        self.de = 0;
        self.e0_pre = 0;
        self.e0_de = 0;
    }
    /// The stereo domain switch on both channels at once: `a` becomes `t[0]` of the old pair,
    /// `b` becomes `t[1]`, every component as its `combine` (`a.combine(a0, t[0][0], b0,
    /// t[0][1])`, `b.combine(a0, t[1][0], b0, t[1][1])` over the old `a0`, `b0`) and bit for bit
    /// the same.  Each component is done in place, element by element (every output element
    /// reads only the same element of the old pair), so nothing is copied: copying the old
    /// pair a component at a time and combining it back was 21.0 kcycles a switch on the M7
    /// (half of it the copies), ~4.4x a group (2026-10-13, `osrf-app-m7-bench`).
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn switch_pair(a: &mut ChannelFx, b: &mut ChannelFx, t: [[i32; 2]; 2]) {
        Tree4AnalysisFx::switch_pair(&mut a.analysis, &mut b.analysis, t);
        Tree4SynthesisFx::switch_pair(&mut a.synthesis, &mut b.synthesis, t);
        for (ba, bb) in a.bands.iter_mut().zip(b.bands.iter_mut()) {
            // a 0-bit band (lab) never moves: its ring is all zeros, so its position may follow
            // the coded partner's (the pair's histories are mixed position by position)
            if ba.bits == 0 {
                ba.dpos = bb.dpos;
            } else if bb.bits == 0 {
                bb.dpos = ba.dpos;
            }
            BandCoderFx::switch_pair(ba, bb, t);
            // and it stays silent: back to the power-on state it never left (its part in the
            // other coder's new state was that state: zero histories, floor step)
            if ba.bits == 0 {
                ba.reset();
            }
            if bb.bits == 0 {
                bb.reset();
            }
        }
        // band 0's emphasis state into the new basis, as the float codec does
        for (p, q) in [(&mut a.pre, &mut b.pre), (&mut a.de, &mut b.de), (&mut a.e0_pre, &mut b.e0_pre), (&mut a.e0_de, &mut b.e0_de)] {
            (*p, *q) = (mix_wide(t[0], *p, *q), mix_wide(t[1], *p, *q));
        }
    }
}

/// `(w[0]·p + w[1]·q) / 2` in i64, rounded down, wrapped to i32: the filter banks' and the
/// emphasis' combine.
#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn mix_wide(w: [i32; 2], p: i32, q: i32) -> i32 {
    ((w[0] as i64 * p as i64 + w[1] as i64 * q as i64) >> 1) as i32
}

/// `(w[0]·p + w[1]·q) / 2` rounded down and held to 16 bits: the band coders' history
/// combine (`p`, `q` are 16-bit, so the sum never overflows an i32).
#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn mix_hist(w: [i32; 2], p: i32, q: i32) -> i32 {
    ((w[0] * p + w[1] * q) >> 1).clamp(-32768, 32767)
}

/// Runs `$body` with `$t` a constant for each of the five transforms a switch uses
/// ([`stereo_transform`]), and as given for any other: each gets its own copy of the loop with
/// its weights folded in as constants.
macro_rules! with_const_transform {
    ($t:ident, $body:expr) => {
        match $t {
            [[0, 2], [2, 0]] => {
                let $t = [[0, 2], [2, 0]];
                $body
            }
            [[1, 1], [1, -1]] => {
                let $t = [[1, 1], [1, -1]];
                $body
            }
            [[1, 1], [-1, 1]] => {
                let $t = [[1, 1], [-1, 1]];
                $body
            }
            [[2, 2], [2, -2]] => {
                let $t = [[2, 2], [2, -2]];
                $body
            }
            [[2, -2], [2, 2]] => {
                let $t = [[2, -2], [2, 2]];
                $body
            }
            _ => $body,
        }
    };
}

/// A pair of filter histories into the new basis, in place: `a[i]` becomes `mix_wide(t[0],
/// a[i], b[i])` and `b[i]` `mix_wide(t[1], a[i], b[i])` of the old values.
#[inline(never)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn mix_pair_in_place(a: &mut [i32], b: &mut [i32], t: [[i32; 2]; 2]) {
    // each arm is mix_wide with the weights put in, in 32-bit operations (see half_sum)
    match t {
        [[0, 2], [2, 0]] => each(a, b, |p, q| (q, p)),
        [[1, 1], [1, -1]] => each(a, b, |p, q| (half_sum(p, q), half_diff(p, q))),
        [[1, 1], [-1, 1]] => each(a, b, |p, q| (half_sum(p, q), half_diff(q, p))),
        [[2, 2], [2, -2]] => each(a, b, |p, q| (p.wrapping_add(q), p.wrapping_sub(q))),
        [[2, -2], [2, 2]] => each(a, b, |p, q| (p.wrapping_sub(q), p.wrapping_add(q))),
        _ => each(a, b, |p, q| (mix_wide(t[0], p, q), mix_wide(t[1], p, q))),
    }
}

/// `(a[i], b[i]) = f(a[i], b[i])` for every i, `f` inlined.
#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn each<T: Copy>(a: &mut [T], b: &mut [T], f: impl Fn(T, T) -> (T, T)) {
    for (p, q) in a.iter_mut().zip(b.iter_mut()) {
        (*p, *q) = f(*p, *q);
    }
}

/// ⌊(p + q) / 2⌋ with no wider type: p + q = (p ^ q) + 2·(p & q), and the shift of the odd
/// part rounds down as the i64 sum's would (`mix_wide([1, 1], p, q)`, exactly, for every
/// p, q; the result always fits).
#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn half_sum(p: i32, q: i32) -> i32 {
    (p & q).wrapping_add((p ^ q) >> 1)
}

/// ⌊(p − q) / 2⌋: p − q = (p ^ q) − 2·(!p & q) (`mix_wide([1, -1], p, q)`, exactly).
#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn half_diff(p: i32, q: i32) -> i32 {
    ((p ^ q) >> 1).wrapping_sub(!p & q)
}

/// The same for a pair of band-coder difference histories, with [`mix_hist`].
#[inline(never)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn mix_hist_pair_in_place(a: &mut [i16], b: &mut [i16], t: [[i32; 2]; 2]) {
    with_const_transform!(t, {
        for (p, q) in a.iter_mut().zip(b.iter_mut()) {
            let (dp, dq) = (*p as i32, *q as i32);
            (*p, *q) = (mix_hist(t[0], dp, dq) as i16, mix_hist(t[1], dp, dq) as i16);
        }
    })
}

/// T = forward(new) · inverse(old) in half units (`t2 = f2 · g1`): the state transform of a
/// switch from `old` to `new`.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn stereo_transform(old: StereoMode, new: StereoMode) -> [[i32; 2]; 2] {
    let f = forward2(new);
    let g = inverse1(old);
    let mut t = [[0i32; 2]; 2];
    for i in 0..2 {
        for j in 0..2 {
            t[i][j] = f[i][0] * g[0][j] + f[i][1] * g[1][j];
        }
    }
    t
}

/// (L, R) → (A, B) in half units: A = (f[0][0]·L + f[0][1]·R) / 2.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn forward2(m: StereoMode) -> [[i32; 2]; 2] {
    match m {
        StereoMode::MidSide => [[1, 1], [1, -1]],
        StereoMode::LeftRight => [[2, 0], [0, 2]],
        StereoMode::RightLeft => [[0, 2], [2, 0]],
    }
}
/// (A, B) → (L, R), whole units.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn inverse1(m: StereoMode) -> [[i32; 2]; 2] {
    match m {
        StereoMode::MidSide => [[1, 1], [1, -1]],
        StereoMode::LeftRight => [[1, 0], [0, 1]],
        StereoMode::RightLeft => [[0, 1], [1, 0]],
    }
}

/// The fixed-point four-band sub-band ADPCM codec.  Construct with any
/// [`crate::sbadpcm::presets`] config.  `Clone`: a pack copies its decoder's state at a
/// streamed block's start and puts it back if the block's check changed a group (D49).
#[derive(Clone)]
pub struct SubbandAdpcmFx {
    cfg: Config,
    a: ChannelFx,
    b: ChannelFx,
    mode: StereoMode,
    energy: [i64; 3],
    dwell: u32,
    switches: u32,
    preemph: i32, // Q15
    band0_emph: i32, // Q15 (Config::band0_emph)
}

impl SubbandAdpcmFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn new(cfg: Config) -> Self {
        let mode = if cfg.mid_side && !cfg.mono {
            StereoMode::MidSide
        } else {
            StereoMode::LeftRight
        };
        SubbandAdpcmFx {
            cfg,
            a: ChannelFx::new(cfg.taps, cfg.alloc_a, &cfg),
            b: ChannelFx::new(cfg.taps, cfg.alloc_b, &cfg),
            mode,
            energy: [0; 3],
            dwell: 0,
            switches: 0,
            preemph: (cfg.preemph * 32768.0 + 0.5) as i32,
            band0_emph: (cfg.band0_emph * 32768.0 + 0.5) as i32,
        }
    }
    /// [`Self::new`] built straight into `slot`.  By value a codec (8.5-18.8 KB) is a temporary in
    /// the caller's frame, and every caller up to where it is stored reserves that stack; here
    /// the largest temporary is one filter bank or band coder (~1.7 KB) (2026-10-08, the
    /// Teensy pack's stack).
    pub fn new_in(slot: &mut core::mem::MaybeUninit<Self>, cfg: Config) -> &mut Self {
        // SAFETY: a MaybeUninit's pointer is valid and aligned; write_at writes every field
        unsafe {
            Self::write_at(slot.as_mut_ptr(), cfg);
            slot.assume_init_mut()
        }
    }
    /// [`Self::new`] over this codec, in place (a mode change).
    pub fn rebuild(&mut self, cfg: Config) {
        // SAFETY: from a &mut; the old value needs no drop (no field has one)
        unsafe { Self::write_at(self, cfg) }
    }
    /// [`Self::new`] written into `p` a part at a time; whatever was there is overwritten, not
    /// dropped.  The same state as `new`, field for field.
    ///
    /// # Safety
    /// `p` is valid for writes and aligned.
    #[inline(never)]
    pub unsafe fn write_at(p: *mut Self, cfg: Config) {
        // every field is written below: adding one to SubbandAdpcmFx fails this pattern
        let _ = |c: &Self| {
            let SubbandAdpcmFx {
                cfg: _,
                a: _,
                b: _,
                mode: _,
                energy: _,
                dwell: _,
                switches: _,
                preemph: _,
                band0_emph: _,
            } = c;
        };
        use core::ptr::addr_of_mut;
        let mode = if cfg.mid_side && !cfg.mono {
            StereoMode::MidSide
        } else {
            StereoMode::LeftRight
        };
        addr_of_mut!((*p).cfg).write(cfg);
        ChannelFx::write_at(addr_of_mut!((*p).a), cfg.taps, cfg.alloc_a, &cfg);
        ChannelFx::write_at(addr_of_mut!((*p).b), cfg.taps, cfg.alloc_b, &cfg);
        addr_of_mut!((*p).mode).write(mode);
        addr_of_mut!((*p).energy).write([0; 3]);
        addr_of_mut!((*p).dwell).write(0);
        addr_of_mut!((*p).switches).write(0);
        addr_of_mut!((*p).preemph).write((cfg.preemph * 32768.0 + 0.5) as i32);
        addr_of_mut!((*p).band0_emph).write((cfg.band0_emph * 32768.0 + 0.5) as i32);
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn config(&self) -> &Config {
        &self.cfg
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn stereo_mode(&self) -> StereoMode {
        self.mode
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn stereo_switches(&self) -> u32 {
        self.switches
    }

    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn reset_mode(&mut self) {
        self.mode = if self.cfg.mid_side && !self.cfg.mono {
            StereoMode::MidSide
        } else {
            StereoMode::LeftRight
        };
        self.energy = [0; 3];
        self.dwell = 0;
        self.switches = 0;
    }

    // out of line: its code stays out of every group's `adapt_mode` / `apply_side_info`
    #[inline(never)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn switch_mode(&mut self, new: StereoMode) {
        if new == self.mode {
            return;
        }
        ChannelFx::switch_pair(&mut self.a, &mut self.b, stereo_transform(self.mode, new));
        self.mode = new;
        self.dwell = 0;
        self.switches += 1;
    }

    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn adapt_mode(&mut self) {
        if !self.cfg.adaptive_stereo || self.cfg.mono {
            return;
        }
        let g = inverse1(self.mode);
        let (mut el, mut er, mut es) = (0i64, 0i64, 0i64);
        for k in 0..4 {
            let (a, b) = (self.a.bands[k].last() as i64, self.b.bands[k].last() as i64);
            let l = g[0][0] as i64 * a + g[0][1] as i64 * b;
            let r = g[1][0] as i64 * a + g[1][1] as i64 * b;
            let s = (l - r) >> 1;
            el += l * l;
            er += r * r;
            es += s * s;
        }
        let fresh = [es, er, el];
        for i in 0..3 {
            self.energy[i] += (fresh[i] - self.energy[i]) >> MODE_SMOOTH_SHIFT;
        }
        self.dwell = self.dwell.saturating_add(1);
        if self.dwell < MODE_DWELL {
            return;
        }
        let cur = self.energy[self.mode as usize];
        let mut best = self.mode;
        let mut best_e = cur;
        for m in [StereoMode::MidSide, StereoMode::LeftRight, StereoMode::RightLeft] {
            let e = self.energy[m as usize];
            if e < best_e {
                best = m;
                best_e = e;
            }
        }
        if best != self.mode && best_e * 4 < cur {
            self.switch_mode(best);
        }
    }

    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn emit(&mut self, mut ya: [i32; 4], mut yb: [i32; 4], left: &mut Group, right: &mut Group) {
        let beta = self.band0_emph as i64;
        if beta != 0 {
            ya[0] = ya[0].wrapping_add(((beta * self.a.e0_de as i64) >> 15) as i32);
            self.a.e0_de = ya[0];
            yb[0] = yb[0].wrapping_add(((beta * self.b.e0_de as i64) >> 15) as i32);
            self.b.e0_de = yb[0];
        }
        let mut oa = self.a.synthesis.process(&ya);
        let alpha = self.preemph as i64;
        if self.cfg.mono {
            for i in 0..GROUP {
                if alpha != 0 {
                    oa[i] = oa[i].wrapping_add(((alpha * self.a.de as i64) >> 15) as i32);
                    self.a.de = oa[i];
                }
                left[i] = clamp24(oa[i]);
                right[i] = left[i];
            }
            return;
        }
        let mut ob = self.b.synthesis.process(&yb);
        if alpha != 0 {
            for i in 0..GROUP {
                oa[i] = oa[i].wrapping_add(((alpha * self.a.de as i64) >> 15) as i32);
                ob[i] = ob[i].wrapping_add(((alpha * self.b.de as i64) >> 15) as i32);
                self.a.de = oa[i];
                self.b.de = ob[i];
            }
        }
        let g = inverse1(self.mode);
        for i in 0..GROUP {
            left[i] = clamp24(g[0][0] * oa[i] + g[0][1] * ob[i]);
            right[i] = clamp24(g[1][0] * oa[i] + g[1][1] * ob[i]);
        }
        self.adapt_mode();
    }
}

impl Encoder for SubbandAdpcmFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn bits_per_group(&self) -> u32 {
        self.cfg.bits_per_group()
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn algorithmic_delay(&self) -> u32 {
        crate::qmf::tree4_delay(self.cfg.taps)
    }
    fn resync_bits(&self) -> u8 {
        self.cfg.resync_bits
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn resync_field(&mut self, period: u32) -> u32 {
        if self.cfg.resync_bits == 0 {
            return 0;
        }
        let k = self.cfg.resync_band(period);
        let b = if k < 4 { &mut self.a.bands[k] } else { &mut self.b.bands[k - 4] };
        let field = crate::resync_quantize(b.log_step_q16(), b.floor_q16(), self.cfg.resync_bits);
        // the step the decoder will set from the field (apply_resync), set here too: both ends
        // stay bit-exact, and the field is applied in every block, not only after a loss
        let v = crate::resync_dequantize(field, b.floor_q16());
        b.set_log_step_q16(v);
        field
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn encode(&mut self, left: &Group, right: &Group) -> GroupBits {
        self.encode_with(left, right, |_, _, b, x| b.encode(x))
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn channels(&self) -> u8 {
        self.cfg.channels()
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn reset(&mut self) {
        self.a.reset();
        self.b.reset();
        self.reset_mode();
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn side_info(&self) -> u8 {
        self.mode as u8
    }
}

impl SubbandAdpcmFx {
    /// The encoder, each band sample coded by `code(channel, band, coder, sample)` (the
    /// shipping encoder: `coder.encode(sample)`; the lab's noise-shaped one wraps it).
    #[inline(always)]
    fn encode_with(
        &mut self,
        left: &Group,
        right: &Group,
        mut code: impl FnMut(usize, usize, &mut BandCoderFx, i32) -> u32,
    ) -> GroupBits {
        let mut xa = [0i32; GROUP];
        let mut xb = [0i32; GROUP];
        let f = forward2(self.mode);
        for i in 0..GROUP {
            let (l, r) = (left[i], right[i]);
            xa[i] = (f[0][0] * l + f[0][1] * r) >> 1;
            xb[i] = (f[1][0] * l + f[1][1] * r) >> 1;
        }
        let alpha = self.preemph as i64;
        if alpha != 0 {
            for i in 0..GROUP {
                let (va, vb) = (xa[i], xb[i]);
                xa[i] = va - ((alpha * self.a.pre as i64) >> 15) as i32;
                xb[i] = vb - ((alpha * self.b.pre as i64) >> 15) as i32;
                self.a.pre = va;
                self.b.pre = vb;
            }
        }
        // the group is packed in a u64 (every sub-band preset is ≤ 64 bits) and
        // widened once: u128 shifts are library calls on a 32-bit core
        let mut ba = self.a.analysis.process(&xa);
        let beta = self.band0_emph as i64;
        if beta != 0 {
            let v = ba[0];
            ba[0] = v.wrapping_sub(((beta * self.a.e0_pre as i64) >> 15) as i32);
            self.a.e0_pre = v;
        }
        let (mut w, mut len) = (0u64, 0u8);
        for k in 0..4 {
            let n = self.a.bands[k].bits();
            // a 0-bit band (lab) codes nothing and its coder never moves: the band is silent
            if n == 0 {
                continue;
            }
            let c = code(0, k, &mut self.a.bands[k], ba[k]);
            w = (w << n) | c as u64;
            len += n;
        }
        if self.cfg.mono {
            return GroupBits { bits: w as u128, len };
        }
        let mut bb = self.b.analysis.process(&xb);
        if beta != 0 {
            let v = bb[0];
            bb[0] = v.wrapping_sub(((beta * self.b.e0_pre as i64) >> 15) as i32);
            self.b.e0_pre = v;
        }
        for k in 0..4 {
            let n = self.b.bands[k].bits();
            if n == 0 {
                continue;
            }
            let c = code(1, k, &mut self.b.bands[k], bb[k]);
            w = (w << n) | c as u64;
            len += n;
        }
        self.adapt_mode();
        GroupBits { bits: w as u128, len }
    }
}

impl Decoder for SubbandAdpcmFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn decode(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group) {
        // fields come out in the order they went in; the whole group fits a u64
        let word = bits.bits as u64;
        let mut remaining = bits.len as u32;
        let mut pop = |n: u8| -> u32 {
            remaining -= n as u32;
            ((word >> remaining) as u32) & ((1u32 << n) - 1)
        };
        let mut ya = [0i32; 4];
        let mut yb = [0i32; 4];
        // a 0-bit band (lab) has no code: it decodes as silence and its coder never moves
        for k in 0..4 {
            let n = self.a.bands[k].bits();
            if n != 0 {
                ya[k] = self.a.bands[k].decode(pop(n));
            }
        }
        if !self.cfg.mono {
            for k in 0..4 {
                let n = self.b.bands[k].bits();
                if n != 0 {
                    yb[k] = self.b.bands[k].decode(pop(n));
                }
            }
        }
        self.emit(ya, yb, left, right);
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    /// A lost group: silence, and no state moves.  The band coders (predictors, histories,
    /// steps), the filter banks, the emphasis and the stereo statistics stay as they were;
    /// what is heard is the output concealment's (`osrf_audio::plc`).  No per-band
    /// replacement is made or synthesised (until 2026-10-11 each band coasted its predictor through the synthesis bank).
    fn conceal(&mut self, left: &mut Group, right: &mut Group) {
        *left = [0; GROUP];
        *right = [0; GROUP];
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn reset(&mut self) {
        self.a.reset();
        self.b.reset();
        self.reset_mode();
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn apply_resync(&mut self, period: u32, field: u32) {
        if self.cfg.resync_bits == 0 {
            return;
        }
        // every block, whatever came before it: the encoder set the same step when it sent
        // the field (resync_field)
        let k = self.cfg.resync_band(period);
        let b = if k < 4 { &mut self.a.bands[k] } else { &mut self.b.bands[k - 4] };
        let v = crate::resync_dequantize(field, b.floor_q16());
        b.set_log_step_q16(v);
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn apply_side_info(&mut self, info: u8) {
        if self.cfg.adaptive_stereo && !self.cfg.mono {
            let m = match info {
                0 => Some(StereoMode::MidSide),
                1 => Some(StereoMode::LeftRight),
                2 => Some(StereoMode::RightLeft),
                _ => None,
            };
            if let Some(m) = m {
                self.switch_mode(m);
            }
        }
    }
}

// ------------------------------------------------------------- lab: in-band noise feedback

/// Most taps of a band shaper's LPC.
pub const NSB_MAX_ORDER: usize = 16;
/// Band samples between refits of a band shaper's LPC (1.33 ms at the 12 kHz band rate).
const NSB_HOP: u16 = 16;
/// Forgetting factor of the shaper's running autocorrelation: 1 − 2^−7 a band sample, a
/// ~10.7 ms time constant at 12 kHz.
const NSB_LAMBDA: f32 = 1.0 - 1.0 / 128.0;
/// The autocorrelation's white floor: the fit of a band quieter than about −100 dBFS goes flat.
const NSB_FLOOR: f32 = 1e-10 * 128.0;
/// Band samples (24-bit scale) to the shaper's float scale (full scale 1.0).
const NSB_SCALE: f32 = 1.0 / (1u32 << 23) as f32;
/// Lag window: λ^(k/2), which makes the running sums the exact autocorrelation of an
/// exponentially windowed signal (positive definite: without it a pure tone's fit failed at
/// order 2), times a Gaussian, 60 Hz at the 12 kHz band rate (bandwidth expansion).
static NSB_LAG: [f32; NSB_MAX_ORDER + 1] = {
    let mut l = [1f32; NSB_MAX_ORDER + 1];
    let w = 2.0 * core::f32::consts::PI * 60.0 / 12_000.0;
    let mut sq = 1f32;
    let mut k = 0;
    while k <= NSB_MAX_ORDER {
        let x = 0.5 * (w * k as f32) * (w * k as f32);
        l[k] = (1.0 - x + x * x / 2.0 - x * x * x / 6.0) * sq;
        sq *= 0.996_086_1; // √λ
        k += 1;
    }
    l
};

/// Band samples a batched autocorrelation update covers (`Config::ns_dec` ≥ 1).
const NSB_BATCH: usize = 16;
/// λ^16: the batched autocorrelation's decay per batch.
const NSB_LAMBDA16: f32 = {
    let mut v = 1f32;
    let mut i = 0;
    while i < NSB_BATCH {
        v *= NSB_LAMBDA;
        i += 1;
    }
    v
};

/// Lab (2026-10-15): encoder-side noise feedback for one band coder.
///
/// The coder is given `x + Σ c_k·e[n−k]` instead of the band sample `x`, where `e` is the
/// coding error **recon − x** (the reconstruction against the original band sample, never
/// against the quantiser's input).  With 1 − Σ c_k z^−k =
/// A(z/γ)·(1 − β z^−1) the error becomes E(z) = Q(z) / (A(z/γ)·(1 − β z^−1)): white
/// quantisation noise Q coloured by the band signal's own envelope 1/A (A(z) = 1 − Σ α_k z^−k,
/// an LPC of the band's recent input: a running autocorrelation refitted every `hop`
/// samples, [`NSB_HOP`] unless set) and by a fixed tilt β away from the band's sub-band
/// Nyquist.  Past samples only: no look-ahead, no delay, and the decoder never sees any of
/// it.  A failed Levinson step keeps the fit of the order before it: no
/// reflection-coefficient threshold switches the shaping off or ramps it back.
/// f32: the rack's encoder cores have an FPU.
///
/// The autocorrelation either decays every band sample (`dec` 0, as first built) or
/// (2026-10-15, `codec-ns-cheap`) is updated in batches: the inputs are kept, and every 16 band
/// samples the lag products of every `dec`-th one are added at once and the sums decayed by
/// λ^16 (the same ~10.7 ms window in steps; one store a sample instead of `order` + 1
/// multiply-adds and the history shift).
///
/// With `int` (2026-10-15, `codec-ns-cheap`) the per-sample feedback is integer: the taps in
/// Q28, the errors in sample units (the same ±full-scale bound), a 64-bit sum; the fit stays
/// f32.  No float conversion a sample, and the form an FPGA datapath would take.
#[derive(Clone, Copy)]
pub struct BandShaper {
    gamma: f32,
    tilt: f32,
    order: u8,
    /// Feedback taps in use: `order`, plus one with a tilt.
    taps: u8,
    /// Band samples between refits.
    hop: u16,
    /// 0: the autocorrelation decays every sample; d ≥ 1: batched, every d-th sample's lag
    /// products.
    dec: u8,
    /// Batched: where the next input goes in `xb`.
    pos: u8,
    /// Integer feedback (`ci`, `ei`).
    int: bool,
    count: u16,
    r: [f32; NSB_MAX_ORDER + 1],
    /// Past inputs, newest first (`dec` 0).
    x: [f32; NSB_MAX_ORDER],
    /// Batched: the `order` inputs before the batch, then the batch, oldest first.
    xb: [f32; NSB_MAX_ORDER + NSB_BATCH],
    /// Past coding errors recon − x, newest first.
    e: [f32; NSB_MAX_ORDER + 1],
    /// Feedback taps.
    c: [f32; NSB_MAX_ORDER + 1],
    /// Integer feedback: the taps, Q28.
    ci: [i32; NSB_MAX_ORDER + 1],
    /// Integer feedback: past errors recon − x in sample units, newest first.
    ei: [i32; NSB_MAX_ORDER + 1],
}

/// The integer feedback's taps: Q28 (|c| < 8: an order-4 fit of a pure tone at γ 1 reaches 6).
const NSB_CI_SHIFT: u32 = 28;

/// The coder's input for band sample `x` and feedback `fb` (full scale 1.0): the feedback
/// bounded to ±the quantiser's range so a bad fit or an overload cannot run away.  (i32
/// throughout: the values were the same as i64, and an f32-i64 conversion is a library call
/// on the M7.)  The range's exp2 only when the feedback is past its power-of-two floor: the
/// same bound, mostly without the table.
#[inline(always)]
fn ns_input(x: i32, fb: f32, b: &BandCoderFx) -> i32 {
    let fb = fb * (1u32 << 23) as f32;
    let floor = ns_range_pow2(b) as f32;
    let fb = if fb < -floor || fb > floor {
        let lim = ns_range(b) as f32;
        clampf(fb, -lim, lim)
    } else {
        fb
    };
    (x + fb as i32).clamp(-(1 << 24), 1 << 24)
}

/// `f32::clamp` for `lo` ≤ `hi` without its panic path, and without `f32::max`/`min`, which
/// are library calls on the M7's FPU.
#[inline(always)]
fn clampf(v: f32, lo: f32, hi: f32) -> f32 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

/// [`BandCoderFx::range`], the same value in 32-bit arithmetic: [`exp2_q16_to_q30`]'s
/// interpolation product is below 2^32 (table steps < 5.9·10^6, times ≤ 255), and the 64-bit
/// one cost the shaper ~45 cycles a sample on the M7.
#[inline(always)]
fn ns_range(b: &BandCoderFx) -> i32 {
    let x = b.log_step.clamp(-31 * Q16, 0);
    let n = ((-x) + (Q16 - 1)) >> 16;
    let f = x + (n << 16);
    let k = (f >> 8) as usize;
    let r = (f & 255) as u32;
    let lo = EXP2_TAB[k];
    let hi = EXP2_TAB[k + 1];
    let t = lo + (((hi - lo) * r) >> 8);
    b.levels * ((t >> n) >> 7) as i32
}

/// A lower bound of [`BandCoderFx::range`] within a factor 2: levels · 2^floor(log2 step) (no
/// table, no interpolation: the table's entries are ≥ 2^30).
#[inline(always)]
fn ns_range_pow2(b: &BandCoderFx) -> i32 {
    let x = b.log_step.clamp(-31 * Q16, 0);
    let n = ((-x) + (Q16 - 1)) >> 16;
    b.levels * (((1u32 << 30) >> n) >> 7) as i32
}

impl BandShaper {
    pub const fn new(gamma: f32, order: u8, tilt: f32) -> Self {
        let order = if gamma <= 0.0 {
            0
        } else if order as usize > NSB_MAX_ORDER {
            NSB_MAX_ORDER as u8
        } else {
            order
        };
        let mut c = [0.0; NSB_MAX_ORDER + 1];
        c[0] = tilt; // until the first fit: the tilt alone
        BandShaper {
            gamma,
            tilt,
            order,
            taps: order + (tilt != 0.0) as u8,
            hop: NSB_HOP,
            dec: 0,
            pos: order,
            int: false,
            count: 0,
            r: [0.0; NSB_MAX_ORDER + 1],
            x: [0.0; NSB_MAX_ORDER],
            xb: [0.0; NSB_MAX_ORDER + NSB_BATCH],
            e: [0.0; NSB_MAX_ORDER + 1],
            c,
            ci: [0; NSB_MAX_ORDER + 1],
            ei: [0; NSB_MAX_ORDER + 1],
        }
        .with_taps_q28()
    }
    /// `ci` from `c`.
    const fn with_taps_q28(mut self) -> Self {
        let mut k = 0;
        while k <= NSB_MAX_ORDER {
            self.ci[k] = q28(self.c[k]);
            k += 1;
        }
        self
    }
    /// Refit every `hop` band samples (0: [`NSB_HOP`]); autocorrelation `dec` (0: decayed every
    /// sample; d ≥ 1: batched, every d-th sample's lag products; see the type's docs).
    pub const fn with_update(mut self, hop: u8, dec: u8) -> Self {
        self.hop = if hop == 0 { NSB_HOP } else { hop as u16 };
        self.dec = dec;
        self
    }
    /// Integer per-sample feedback (see the type's docs).
    pub const fn with_int(mut self, int: bool) -> Self {
        self.int = int;
        self
    }
    pub fn reset(&mut self) {
        let (hop, dec, int) = (self.hop, self.dec, self.int);
        *self = BandShaper::new(self.gamma, self.order, self.tilt).with_update(0, dec).with_int(int);
        self.hop = hop;
    }
    /// Forget the error history (the coder's signal changed under it: a stereo domain switch).
    pub fn clear_errors(&mut self) {
        self.e = [0.0; NSB_MAX_ORDER + 1];
        self.ei = [0; NSB_MAX_ORDER + 1];
    }
    pub fn active(&self) -> bool {
        self.taps > 0
    }
    /// The coder's input for band sample `x` coded on `b` (the feedback bounded by `b`'s range).
    #[inline]
    pub fn target(&self, x: i32, b: &BandCoderFx) -> i32 {
        ns_input(x, self.feedback(self.taps as usize), b)
    }
    #[inline(always)]
    fn feedback(&self, taps: usize) -> f32 {
        let mut fb = 0f32;
        for k in 0..taps {
            fb += self.c[k] * self.e[k];
        }
        fb
    }
    /// After band sample `x` was coded to `recon`.
    #[inline]
    pub fn update(&mut self, x: i32, recon: i32) {
        self.update_n(self.taps as usize, self.order as usize, x, recon);
    }
    #[inline(always)]
    fn update_n(&mut self, n: usize, p: usize, x: i32, recon: i32) {
        if self.int {
            let e = (recon - x).clamp(-(1 << 23), 1 << 23);
            for k in (1..n).rev() {
                self.ei[k] = self.ei[k - 1];
            }
            if n > 0 {
                self.ei[0] = e;
            }
        } else {
            let e = (recon - x) as f32 * NSB_SCALE;
            for k in (1..n).rev() {
                self.e[k] = self.e[k - 1];
            }
            if n > 0 {
                self.e[0] = clampf(e, -1.0, 1.0);
            }
        }
        if p == 0 {
            return;
        }
        let xf = x as f32 * NSB_SCALE;
        if self.dec == 0 {
            self.r[0] = NSB_LAMBDA * self.r[0] + xf * xf;
            for k in 1..p + 1 {
                self.r[k] = NSB_LAMBDA * self.r[k] + xf * self.x[k - 1];
            }
            for k in (1..p).rev() {
                self.x[k] = self.x[k - 1];
            }
            self.x[0] = xf;
        } else {
            let i = self.pos as usize;
            if i < NSB_MAX_ORDER + NSB_BATCH {
                self.xb[i] = xf;
            }
            self.pos += 1;
            if self.pos as usize == p + NSB_BATCH {
                self.batch(p);
            }
        }
        self.count += 1;
        if self.count >= self.hop {
            self.count = 0;
            self.refit_any(p);
        }
    }
    /// The batched autocorrelation update (out of line: once every 16 samples).
    #[inline(never)]
    fn batch(&mut self, p: usize) {
        // the common (order, stride) pairs unrolled, their sums in registers
        match (p, self.dec) {
            (4, 1) => self.batch_k::<4, 1>(),
            (4, 2) => self.batch_k::<4, 2>(),
            (3, 1) => self.batch_k::<3, 1>(),
            (2, 1) => self.batch_k::<2, 1>(),
            (2, 2) => self.batch_k::<2, 2>(),
            (1, 1) => self.batch_k::<1, 1>(),
            (p, d) => self.batch_n(p, d as usize),
        }
    }
    /// [`Self::batch_n`] for a fixed order and stride: every lag's sum at once, sample by
    /// sample (P + 1 independent accumulations; one lag after another waited on the FPU's
    /// multiply-add latency at every step).
    #[inline(always)]
    fn batch_k<const P: usize, const D: usize>(&mut self) {
        let mut s = [0f32; 8];
        let mut i = P;
        while i < P + NSB_BATCH {
            let x = self.xb[i];
            for k in 0..P + 1 {
                s[k] += x * self.xb[i - k];
            }
            i += D;
        }
        for k in 0..P + 1 {
            self.r[k] = NSB_LAMBDA16 * self.r[k] + s[k];
        }
        for k in 0..P {
            self.xb[k] = self.xb[NSB_BATCH + k];
        }
        self.pos = P as u8;
    }
    #[inline(always)]
    fn batch_n(&mut self, p: usize, d: usize) {
        let mut s = [0f32; NSB_MAX_ORDER + 1];
        let mut i = p;
        while i < p + NSB_BATCH {
            let x = self.xb[i];
            for k in 0..p + 1 {
                s[k] += x * self.xb[i - k];
            }
            i += d;
        }
        for k in 0..p + 1 {
            self.r[k] = NSB_LAMBDA16 * self.r[k] + s[k];
        }
        for k in 0..p {
            self.xb[k] = self.xb[NSB_BATCH + k];
        }
        self.pos = p as u8;
    }
    /// Code band sample `x` on `b` with the feedback (the shaped encoder's step for a shaped
    /// band), out of line: the unshaped bands' calls stay as cheap as the plain encoder's.
    #[inline(never)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
    pub fn code(&mut self, b: &mut BandCoderFx, x: i32) -> u32 {
        // the common shapes with their loops unrolled (taps, order); the rest out of line
        match (self.taps, self.order) {
            (4, 4) => self.code_n(b, x, 4, 4),
            (3, 3) => self.code_n(b, x, 3, 3),
            (2, 2) => self.code_n(b, x, 2, 2),
            (1, 1) => self.code_n(b, x, 1, 1),
            (1, 0) => self.code_n(b, x, 1, 0), // a fixed tilt, no fit
            _ => self.code_any(b, x),
        }
    }
    #[inline(never)]
    fn code_any(&mut self, b: &mut BandCoderFx, x: i32) -> u32 {
        self.code_n(b, x, self.taps as usize, self.order as usize)
    }
    #[inline(always)]
    fn code_n(&mut self, b: &mut BandCoderFx, x: i32, n: usize, p: usize) -> u32 {
        // the range again inside encode_recon (~30 cycles): a variant of encode_recon taking
        // it made BandCoderFx::update a second call site, and the shipping encoder's inlining
        // of it moved (+1.5 % on the M7, tools/codec_m7count)
        let input = if self.int {
            let mut acc = 0i64;
            for k in 0..n {
                acc += self.ci[k] as i64 * self.ei[k] as i64;
            }
            let fb = (acc >> NSB_CI_SHIFT) as i32;
            let floor = ns_range_pow2(b);
            let fb = if fb.unsigned_abs() > floor as u32 {
                let lim = ns_range(b);
                fb.clamp(-lim, lim)
            } else {
                fb
            };
            (x + fb).clamp(-(1 << 24), 1 << 24)
        } else {
            ns_input(x, self.feedback(n), b)
        };
        let (code, recon) = b.encode_recon(input);
        self.update_n(n, p, x, recon);
        code
    }
    #[inline(never)]
    fn refit_any(&mut self, p: usize) {
        if p < 8 {
            self.refit::<8>();
        } else {
            self.refit::<{ NSB_MAX_ORDER + 1 }>();
        }
    }
    /// Levinson-Durbin on the lag-windowed autocorrelation with a white floor, then the taps
    /// of A(z/γ)·(1 − β z^−1).  `N` > order: the scratch arrays' size.
    #[inline(always)]
    fn refit<const N: usize>(&mut self) {
        let p = self.order as usize;
        let mut r = [0f32; N];
        for k in 0..p + 1 {
            r[k] = self.r[k] * NSB_LAG[k];
        }
        if self.dec > 1 {
            // every dec-th sample summed: the white floor on the same scale
            let s = self.dec as f32;
            for v in r.iter_mut().take(p + 1) {
                *v *= s;
            }
        }
        r[0] = r[0] * 1.0001 + NSB_FLOOR;
        let mut a = [0f32; N];
        let mut err = r[0];
        for i in 1..p + 1 {
            let mut acc = r[i];
            for j in 1..i {
                acc -= a[j] * r[i - j];
            }
            let k = acc / err;
            if !(k.abs() < 1.0) {
                break; // keep the order-(i − 1) fit
            }
            // a[j] − k·a[i − j] for j = 1..i − 1, in place a pair at a time (the same values)
            let (mut j, mut l) = (1, i - 1);
            while j < l {
                let (aj, al) = (a[j], a[l]);
                a[j] = aj - k * al;
                a[l] = al - k * aj;
                j += 1;
                l -= 1;
            }
            if j == l {
                a[j] = a[j] - k * a[j];
            }
            a[i] = k;
            err *= 1.0 - k * k;
        }
        // 1 − C(z) = (1 − Σ g_k z^−k)(1 − β z^−1), g_k = α_k γ^k
        let b = self.tilt;
        let mut g = self.gamma;
        let mut prev = 0f32;
        for k in 0..p {
            let gk = a[k + 1] * g;
            self.c[k] = gk - b * prev + if k == 0 { b } else { 0.0 };
            prev = gk;
            g *= self.gamma;
        }
        if b != 0.0 {
            self.c[p] = -b * prev;
        }
        if self.int {
            for k in 0..p + 1 {
                self.ci[k] = q28(self.c[k]);
            }
        }
    }
}

/// A feedback tap in Q28, rounded and saturated (|c| < 8).
#[inline(always)]
const fn q28(c: f32) -> i32 {
    let v = c * (1u32 << NSB_CI_SHIFT) as f32;
    let v = if v > 2_147_483_520.0 { 2_147_483_520.0 } else if v < -2_147_483_520.0 { -2_147_483_520.0 } else { v };
    (v + if v >= 0.0 { 0.5 } else { -0.5 }) as i32
}

/// Lab (2026-10-15): [`SubbandAdpcmFx`] with in-band noise feedback in its encoder
/// ([`BandShaper`], `Config::ns_gamma` / `ns_order`).  Same stream, same decoder: the
/// decoder half is the shipping one, untouched.  Not with a trellis (none in fixed point).
#[derive(Clone)]
pub struct SubbandAdpcmNsFx {
    inner: SubbandAdpcmFx,
    ns: [[BandShaper; 4]; 2],
    switches: u32,
}

impl SubbandAdpcmNsFx {
    pub fn new(cfg: Config) -> Self {
        SubbandAdpcmNsFx { inner: SubbandAdpcmFx::new(cfg), ns: Self::shapers(&cfg), switches: 0 }
    }
    /// The band shapers `cfg` asks for, channel A's then B's (`ns_a_only`: B's off).
    fn shapers(cfg: &Config) -> [[BandShaper; 4]; 2] {
        let mk = |k: usize, on: bool| {
            let g = if on { cfg.ns_gamma[k] } else { 0.0 };
            let t = if on { cfg.ns_tilt[k] } else { 0.0 };
            BandShaper::new(g, cfg.ns_order, t).with_update(cfg.ns_hop, cfg.ns_dec).with_int(cfg.ns_int)
        };
        let b = !cfg.ns_a_only;
        [[mk(0, true), mk(1, true), mk(2, true), mk(3, true)], [mk(0, b), mk(1, b), mk(2, b), mk(3, b)]]
    }
    pub fn inner(&self) -> &SubbandAdpcmFx {
        &self.inner
    }
}

impl Encoder for SubbandAdpcmNsFx {
    fn bits_per_group(&self) -> u32 {
        self.inner.bits_per_group()
    }
    fn algorithmic_delay(&self) -> u32 {
        self.inner.algorithmic_delay()
    }
    fn resync_bits(&self) -> u8 {
        self.inner.resync_bits()
    }
    fn resync_field(&mut self, period: u32) -> u32 {
        self.inner.resync_field(period)
    }
    fn encode(&mut self, left: &Group, right: &Group) -> GroupBits {
        let ns = &mut self.ns;
        // the shaped bands out of line (BandShaper::code), the rest as the plain encoder: this
        // closure stays small enough to inline (as one function it ran its whole prologue for
        // every band, shaped or not: ~1k of the first build's +5.0k cycles a block on the M7)
        let bits = self.inner.encode_with(left, right, |ch, k, b, x| {
            let s = &mut ns[ch][k];
            if s.active() {
                s.code(b, x)
            } else {
                b.encode(x)
            }
        });
        if self.inner.switches != self.switches {
            // a stereo domain switch: the band signals changed under the shapers
            self.switches = self.inner.switches;
            for ch in &mut self.ns {
                for s in ch {
                    s.clear_errors();
                }
            }
        }
        bits
    }
    fn channels(&self) -> u8 {
        Encoder::channels(&self.inner)
    }
    fn reset(&mut self) {
        Encoder::reset(&mut self.inner);
        for ch in &mut self.ns {
            for s in ch {
                s.reset();
            }
        }
        self.switches = 0;
    }
    fn side_info(&self) -> u8 {
        self.inner.side_info()
    }
}

impl Decoder for SubbandAdpcmNsFx {
    fn decode(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group) {
        self.inner.decode(bits, left, right)
    }
    fn conceal(&mut self, left: &mut Group, right: &mut Group) {
        self.inner.conceal(left, right)
    }
    fn reset(&mut self) {
        Decoder::reset(&mut self.inner)
    }
    fn apply_resync(&mut self, period: u32, field: u32) {
        self.inner.apply_resync(period, field)
    }
    fn apply_side_info(&mut self, info: u8) {
        self.inner.apply_side_info(info)
    }
}

/// [`SubbandAdpcmFx`]'s decoder state: per channel the synthesis tree, the band coders and
/// the de-emphasis; the stereo mode.
#[derive(Clone, Copy)]
pub struct SubbandDecState {
    synthesis: [Tree4SynthesisState; 2],
    bands: [[BandState; 4]; 2],
    de: [i32; 2],
    /// Band 0's de-emphasis state (`Config::band0_emph`).
    e0_de: [i32; 2],
    mode: StereoMode,
}

/// A synthesis filter's ring length: its `lo_hist` / `hi_hist` hold the ring twice (as
/// `SynthesisFx::process` keeps them, its `HALF_RING`).
const SYNTH_RING: usize = MAX_TAPS / 2;

/// The synthesis tree's history (its coefficients are fixed): each filter's rings are
/// mirrored (`hist[i] == hist[i + SYNTH_RING]`), so one half of each is the state; copying both
/// made the streaming pack's per-block snapshot ~4.3 kcycles on the decoder core (2026-10-02).
#[derive(Clone, Copy)]
struct Tree4SynthesisState {
    hist: [([i32; SYNTH_RING], [i32; SYNTH_RING], usize); 3],
}

impl Tree4SynthesisFx {
    fn state_into(&self, s: &mut Tree4SynthesisState) {
        for (f, h) in [&self.s2_lo, &self.s2_hi, &self.s1].into_iter().zip(s.hist.iter_mut()) {
            h.0.copy_from_slice(&f.lo_hist[..SYNTH_RING]);
            h.1.copy_from_slice(&f.hi_hist[..SYNTH_RING]);
            h.2 = f.pos;
        }
    }
    fn state(&self) -> Tree4SynthesisState {
        let mut s = Tree4SynthesisState { hist: [([0; SYNTH_RING], [0; SYNTH_RING], 0); 3] };
        self.state_into(&mut s);
        s
    }
    fn set_state(&mut self, s: &Tree4SynthesisState) {
        for (f, h) in [&mut self.s2_lo, &mut self.s2_hi, &mut self.s1].into_iter().zip(s.hist.iter()) {
            f.lo_hist[..SYNTH_RING].copy_from_slice(&h.0);
            f.lo_hist[SYNTH_RING..].copy_from_slice(&h.0);
            f.hi_hist[..SYNTH_RING].copy_from_slice(&h.1);
            f.hi_hist[SYNTH_RING..].copy_from_slice(&h.1);
            f.pos = h.2;
        }
    }
}

impl DecoderSnapshot for SubbandAdpcmFx {
    type State = SubbandDecState;
    fn save_decoder(&self) -> SubbandDecState {
        let bands = |c: &ChannelFx| [c.bands[0].state(), c.bands[1].state(), c.bands[2].state(), c.bands[3].state()];
        SubbandDecState {
            synthesis: [self.a.synthesis.state(), self.b.synthesis.state()],
            bands: [bands(&self.a), bands(&self.b)],
            de: [self.a.de, self.b.de],
            e0_de: [self.a.e0_de, self.b.e0_de],
            mode: self.mode,
        }
    }
    fn save_decoder_into(&self, s: &mut SubbandDecState) {
        for (c, k) in [&self.a, &self.b].into_iter().zip(0..2) {
            c.synthesis.state_into(&mut s.synthesis[k]);
            for (band, st) in c.bands.iter().zip(s.bands[k].iter_mut()) {
                band.state_into(st);
            }
            s.de[k] = c.de;
            s.e0_de[k] = c.e0_de;
        }
        s.mode = self.mode;
    }
    fn restore_decoder(&mut self, s: &SubbandDecState) {
        for (c, k) in [&mut self.a, &mut self.b].into_iter().zip(0..2) {
            c.synthesis.set_state(&s.synthesis[k]);
            for (band, st) in c.bands.iter_mut().zip(s.bands[k].iter()) {
                band.set_state(st);
            }
            c.de = s.de[k];
            c.e0_de = s.e0_de[k];
        }
        self.mode = s.mode;
    }
}

#[cfg(test)]
mod tests {
    //! The optimised `fx::SubbandAdpcmFx` / `fx::SubbandAdpcmNsFx` against this verbatim copy:
    //! every resync field, side info, group's bits and decoded sample, on synthetic and hostile
    //! input (with stereo-domain switches), random full scale, garbage, short and empty groups,
    //! garbage side info and resync fields, concealment, decoder snapshots, resets and rebuilds;
    //! and (`--ignored`) on the codec-lab reference tracks.
    extern crate std;
    use super::{DecoderSnapshot as RefSnap, SubbandAdpcmFx as RefFx, SubbandAdpcmNsFx as RefNs};
    use crate::fx::{DecoderSnapshot, SubbandAdpcmFx as NewFx, SubbandAdpcmNsFx as NewNs};
    use crate::sbadpcm::{presets, Config};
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

    /// Stereo test programme, `n` samples: tones, sweeps, noise, hard pans either way and
    /// anti-phase (the adaptive stereo's domain switches), and the hostile parts (full-scale
    /// squares and alternation, clipped noise, impulses, DC steps, silence, ±2^23 extremes).
    fn programme(n: usize, seed: u32) -> (Vec<i32>, Vec<i32>) {
        let mut r = Rng(seed | 1);
        let (mut l, mut rr) = (Vec::with_capacity(n), Vec::with_capacity(n));
        let seg = 6000;
        for i in 0..n {
            let t = i as f64 / 48_000.0;
            let k = (i / seg) % 18;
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
                13 => (s(330.0, 0.5) + (r.full() >> 5), 0),                       // hard left
                14 => (0, s(2500.0, 0.6) + (r.full() >> 7)),                      // hard right
                15 => {
                    let v = s(700.0, 0.7) + (r.full() >> 6);                      // anti-phase
                    (v, -v)
                }
                16 => (s(90.0, 0.8), s(90.0, 0.8) / 64 + (r.full() >> 12)),       // nearly hard left, bass
                _ => (r.full() & !0xFFFF, if r.next() & 1 == 0 { FS - 1 } else { -FS }), // random rails
            };
            l.push(a.clamp(-FS, FS - 1));
            rr.push(b.clamp(-FS, FS - 1));
        }
        (l, rr)
    }

    /// Every shipping and lab preset this build can construct (bands up to 8 bits: `sb576`'s
    /// 9-bit band panics in either build).
    fn all_presets() -> Vec<(&'static str, Config)> {
        let fits = |c: &Config| c.alloc_a.iter().chain(c.alloc_b.iter()).all(|&b| b <= 8);
        presets::ALL.iter().chain(presets::LAB.iter()).copied().filter(|(_, c)| fits(c)).collect()
    }

    fn ns_active(cfg: &Config) -> bool {
        cfg.ns_gamma.iter().any(|&g| g > 0.0) || cfg.ns_tilt.iter().any(|&t| t != 0.0)
    }

    /// An encoder pair (reference, new), plain or noise-shaped.
    enum Enc {
        Plain(RefFx, NewFx),
        Shaped(RefNs, NewNs),
    }
    impl Enc {
        fn new(cfg: Config, shaped: bool) -> Self {
            if shaped {
                Enc::Shaped(RefNs::new(cfg), NewNs::new(cfg))
            } else {
                Enc::Plain(RefFx::new(cfg), NewFx::new(cfg))
            }
        }
        fn pair(&mut self) -> (&mut dyn Encoder, &mut dyn Encoder) {
            match self {
                Enc::Plain(a, b) => (a, b),
                Enc::Shaped(a, b) => (a, b),
            }
        }
    }

    /// Encode and decode `l`/`r` with both codecs, a block (four groups) at a time as the link
    /// does (side info and resync field first); every field, group and decoded sample must
    /// match.  `hostile`: also concealments, garbage / short / empty groups, garbage side info
    /// and resync fields, decoder snapshots restored, resets on either side.
    fn compare(name: &str, cfg: Config, l: &[i32], r: &[i32], hostile: bool, shaped: bool, seed: u32) {
        let mut enc = Enc::new(cfg, shaped);
        let (mut d_o, mut dn) = (RefFx::new(cfg), NewFx::new(cfg));
        let mut rng = Rng(seed ^ 0x5eed_1234 | 1);
        let mut snap = None;
        let mut snap_into = (RefSnap::save_decoder(&d_o), dn.save_decoder());
        let rbits = cfg.resync_bits;
        for g in 0..l.len() / GROUP {
            let mut gl: Group = [0; GROUP];
            let mut gr: Group = [0; GROUP];
            gl.copy_from_slice(&l[g * GROUP..][..GROUP]);
            gr.copy_from_slice(&r[g * GROUP..][..GROUP]);
            let (eo, en) = enc.pair();
            if hostile && rng.next() % 4096 == 0 {
                eo.reset();
                en.reset();
            }
            let period = (g / 4) as u32;
            let (mut side, mut field) = (0u8, 0u32);
            if g % 4 == 0 {
                side = eo.side_info();
                assert_eq!(side, en.side_info(), "{name}: group {g} side info");
                field = eo.resync_field(period);
                assert_eq!(field, en.resync_field(period), "{name}: group {g} resync field");
            }
            let bo = eo.encode(&gl, &gr);
            let bn = en.encode(&gl, &gr);
            assert!(bo.bits == bn.bits && bo.len == bn.len, "{name}: group {g} encodes differently");
            let mut bits = bo;
            let mut conceal = false;
            if hostile {
                match rng.next() % 64 {
                    0 => conceal = true,
                    // garbage in every bit of the group, and garbage above it
                    1 => bits = GroupBits { bits: ((rng.next() as u128) << 32 | rng.next() as u128) & ((1u128 << bo.len) - 1), len: bo.len },
                    2 => bits = GroupBits { bits: (rng.next() as u128) << 96 | (rng.next() as u128) << 64 | (rng.next() as u128) << 32 | rng.next() as u128, len: bo.len },
                    // short and empty groups (the decoder's field arithmetic wraps: release only, a
                    // debug build of the reference panics on them)
                    3 if !cfg!(debug_assertions) => bits = GroupBits { bits: bo.bits >> 3, len: bo.len.saturating_sub(3) },
                    4 if !cfg!(debug_assertions) => bits = GroupBits { bits: 0, len: 0 },
                    5 => snap = Some((RefSnap::save_decoder(&d_o), dn.save_decoder())),
                    6 => {
                        if let Some((so, sn)) = &snap {
                            RefSnap::restore_decoder(&mut d_o, so);
                            dn.restore_decoder(sn);
                        }
                    }
                    7 => {
                        RefSnap::save_decoder_into(&d_o, &mut snap_into.0);
                        dn.save_decoder_into(&mut snap_into.1);
                    }
                    8 => {
                        RefSnap::restore_decoder(&mut d_o, &snap_into.0);
                        dn.restore_decoder(&snap_into.1);
                    }
                    9 if rng.next() % 16 == 0 => {
                        Decoder::reset(&mut d_o);
                        Decoder::reset(&mut dn);
                    }
                    10 => side = (rng.next() % 4) as u8, // a wrong (or invalid) domain
                    11 if rbits > 0 => field = rng.next() & ((1 << rbits) - 1),
                    _ => {}
                }
            }
            if g % 4 == 0 {
                d_o.apply_resync(period, field);
                dn.apply_resync(period, field);
                d_o.apply_side_info(side);
                dn.apply_side_info(side);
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
            assert_eq!(d_o.stereo_switches(), dn.stereo_switches(), "{name}: group {g} decoder switches");
        }
        if let Enc::Plain(a, b) = &enc {
            assert_eq!(a.stereo_switches(), b.stereo_switches(), "{name}: encoder switches");
        }
    }

    /// Every preset, plain and (where it shapes) noise-shaped, in parallel.
    fn compare_all(l: &[i32], r: &[i32], hostile: bool, seed: u32) {
        std::thread::scope(|sc| {
            for (name, cfg) in all_presets() {
                sc.spawn(move || {
                    compare(name, cfg, l, r, hostile, false, seed);
                    if ns_active(&cfg) {
                        compare(name, cfg, l, r, hostile, true, seed);
                    }
                });
            }
        });
    }

    #[test]
    fn subband_codec_is_bit_exact_with_the_verbatim_reference() {
        let (l, r) = programme(18 * 6000 + 4000, 7);
        compare_all(&l, &r, false, 1);
        compare_all(&l, &r, true, 2);
        // the domain switches happen (the programme pans hard)
        let mut e = NewFx::new(presets::SB372HF_A);
        for g in 0..l.len() / GROUP {
            e.encode(l[g * 4..][..4].try_into().unwrap(), r[g * 4..][..4].try_into().unwrap());
        }
        assert!(e.stereo_switches() >= 3, "{} switches", e.stereo_switches());
    }

    #[test]
    fn subband_codec_is_bit_exact_on_random_full_scale_input() {
        // random full-scale input, and its mid/side extremes (L = R, L = −R), from several seeds
        for seed in 1..6u32 {
            let mut rng = Rng(seed * 0x9e37_79b9 | 1);
            let n = 40_000;
            let l: Vec<i32> = (0..n).map(|_| rng.full()).collect();
            let r: Vec<i32> = match seed % 3 {
                0 => l.iter().map(|&v| -v.max(-(FS - 1))).collect(),
                1 => l.clone(),
                _ => (0..n).map(|_| rng.full()).collect(),
            };
            compare_all(&l, &r, seed % 2 == 1, seed);
        }
    }

    #[test]
    fn rebuilt_and_reset_codecs_stay_bit_exact() {
        let (l, r) = programme(40_000, 11);
        for (name, cfg) in all_presets() {
            let (mut eo, mut d_o) = (RefFx::new(cfg), RefFx::new(cfg));
            let mut slot = core::mem::MaybeUninit::uninit();
            let en = NewFx::new_in(&mut slot, presets::SB192M_M168);
            let mut dslot = core::mem::MaybeUninit::uninit();
            let dn = NewFx::new_in(&mut dslot, presets::SB384AS_T8);
            // use them as another preset first, then rebuild in place
            for g in 0..500 {
                let gl: Group = [l[g * 4], l[g * 4 + 1], l[g * 4 + 2], l[g * 4 + 3]];
                let b = en.encode(&gl, &gl);
                let (mut a, mut c) = ([0; GROUP], [0; GROUP]);
                dn.decode(b, &mut a, &mut c);
            }
            en.rebuild(cfg);
            dn.rebuild(cfg);
            for g in 0..l.len() / GROUP {
                if g == 3000 || g == 7000 {
                    Encoder::reset(&mut eo);
                    Encoder::reset(en);
                }
                if g == 3000 || g == 5000 {
                    Decoder::reset(&mut d_o);
                    Decoder::reset(dn);
                }
                let gl: Group = l[g * 4..][..4].try_into().unwrap();
                let gr: Group = r[g * 4..][..4].try_into().unwrap();
                if g % 4 == 0 {
                    let p = (g / 4) as u32;
                    let (fo, fnew) = (eo.resync_field(p), en.resync_field(p));
                    assert_eq!(fo, fnew, "{name}: group {g} resync field");
                    let si = eo.side_info();
                    assert_eq!(si, en.side_info());
                    d_o.apply_resync(p, fo);
                    dn.apply_resync(p, fo);
                    d_o.apply_side_info(si);
                    dn.apply_side_info(si);
                }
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

    /// The codec-lab reference tracks (`docs/codec/quality1.md`): `OSRF_SUBBAND_TRACKS` (colon-
    /// separated WAVs) or the five in `~/Documents/codec_listen/quality1/`.  Whole tracks, every
    /// preset plain and noise-shaped, clean and with hostile decoder input.
    #[test]
    #[ignore = "needs the reference tracks; cargo test -- --ignored"]
    fn subband_codec_is_bit_exact_on_the_reference_tracks() {
        let list = std::env::var("OSRF_SUBBAND_TRACKS").unwrap_or_else(|_| {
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
            compare_all(&l, &r, false, 3);
            compare_all(&l, &r, true, 4);
            std::eprintln!("bit-exact: {path} ({} samples)", l.len());
            done += 1;
        }
        assert!(done > 0, "no track read");
    }
}
