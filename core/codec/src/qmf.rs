// SPDX-License-Identifier: AGPL-3.0-or-later
//! Two-band quadrature mirror filter (QMF) pair with near-perfect
//! reconstruction, and the two-stage tree that makes four bands of it.
//!
//! Analysis: `h0` is an even-length linear-phase low-pass with cutoff at
//! fs/4; `h1[n] = (-1)^n h0[n]` is its mirror.  Synthesis uses `f0 = h0`,
//! `f1 = -h1`, which cancels aliasing exactly; amplitude distortion is
//! the ripple of `|H0(w)|² + |H0(w+π)|²`, listed per prototype below.
//! Delay of analysis + synthesis is `N − 2` samples at the stage's rate
//! with the pair-in/pair-out phase convention used here (see
//! [`Taps::stage_delay`]).
//!
//! Prototypes were designed numerically (Kaiser-windowed sinc refined by
//! coordinate descent on reconstruction ripple + stop-band level;
//! `scratchpad/qmf/design.py` in the 2026-09-09 session):
//!
//! | taps | recon ripple | stop band (>0.65 π) | delay per stage |
//! |-----:|-------------:|--------------------:|----------------:|
//! |  8   | 0.046 dB     | −9.5 dB             | 6 samples       |
//! | 16   | 0.027 dB     | −27 dB              | 14 samples      |
//! | 24   | 0.015 dB     | −33 dB              | 22 samples      |
//! | 32   | 0.026 dB     | −33 dB              | 30 samples      |

pub const H8: [f32; 8] = [
    0.00960133,
    -0.06928474,
    0.06795458,
    0.49039746,
    0.49039746,
    0.06795458,
    -0.06928474,
    0.00960133,
];
pub const H16: [f32; 16] = [
    0.00656125,
    -0.01874518,
    0.00267303,
    0.04087364,
    -0.02090197,
    -0.09966721,
    0.11516801,
    0.47366372,
    0.47366372,
    0.11516801,
    -0.09966721,
    -0.02090197,
    0.04087364,
    0.00267303,
    -0.01874518,
    0.00656125,
];
pub const H24: [f32; 24] = [
    0.00272097,
    -0.00575285,
    -0.00110909,
    0.01263956,
    -0.00099141,
    -0.02535015,
    0.00764539,
    0.05224107,
    -0.03560437,
    -0.09846449,
    0.12291568,
    0.46930461,
    0.46930461,
    0.12291568,
    -0.09846449,
    -0.03560437,
    0.05224107,
    0.00764539,
    -0.02535015,
    -0.00099141,
    0.01263956,
    -0.00110909,
    -0.00575285,
    0.00272097,
];
pub const H32: [f32; 32] = [
    0.00435312,
    -0.00705401,
    -0.00037298,
    0.00919240,
    -0.00072680,
    -0.01413278,
    0.00288090,
    0.02256501,
    -0.00845004,
    -0.03485191,
    0.01936740,
    0.05561857,
    -0.04590568,
    -0.09804055,
    0.13220803,
    0.46393716,
    0.46393716,
    0.13220803,
    -0.09804055,
    -0.04590568,
    0.05561857,
    0.01936740,
    -0.03485191,
    -0.00845004,
    0.02256501,
    0.00288090,
    -0.01413278,
    -0.00072680,
    0.00919240,
    -0.00037298,
    -0.00705401,
    0.00435312,
];

// Low-delay prototypes (2026-09-30).  The QMF structure cancels aliasing whatever h0 is, so h0
// need not be linear phase: these are 32-tap non-symmetric designs fitted by least squares so
// that (H0(z)² − H0(−z)²)/2 ≈ ½ z^−D with D well under N − 1, plus stop-band energy above
// 0.65 π (`scratchpad/qmf/ld.py` in the 2026-09-30 session).  Stage delay D − 1, tree delay
// 3 (D − 1): 24, 18 and 12 samples against the 16-tap linear-phase tree's 42.
/// Low-delay 32-tap prototype, system delay 9 (stage delay 8): stop band −37.7 dB, reconstruction ripple 0.11 dB.
pub const L32D9: [f32; 32] = [
    0.01010964,
    -0.00566919,
    -0.04633047,
    0.07040171,
    0.40800406,
    0.55158161,
    0.18406369,
    -0.20935331,
    -0.08435767,
    0.17881631,
    0.04397878,
    -0.16169428,
    -0.01698492,
    0.14063073,
    -0.00090265,
    -0.11432941,
    0.01009996,
    0.08589141,
    -0.01185936,
    -0.05936929,
    0.00874657,
    0.03781541,
    -0.00389001,
    -0.02240981,
    -0.00018404,
    0.01258431,
    0.00222093,
    -0.00680427,
    -0.00232473,
    0.00346276,
    0.00137072,
    -0.00143525,
];
/// Low-delay 32-tap prototype, system delay 7 (stage delay 6): stop band −28.1 dB, reconstruction ripple 0.09 dB.
pub const L32D7: [f32; 32] = [
    0.00298580,
    -0.03377035,
    0.04935346,
    0.39254334,
    0.58968068,
    0.19892782,
    -0.26572229,
    -0.09478741,
    0.25038026,
    0.04758304,
    -0.24174055,
    -0.01382664,
    0.22077492,
    -0.00832458,
    -0.18701815,
    0.01813253,
    0.14629456,
    -0.01731384,
    -0.10602403,
    0.01024326,
    0.07193143,
    -0.00205345,
    -0.04650182,
    -0.00340983,
    0.02915832,
    0.00486566,
    -0.01771706,
    -0.00329814,
    0.00992993,
    0.00075533,
    -0.00448954,
    0.00112378,
];
/// Low-delay 32-tap prototype, system delay 5 (stage delay 4): stop band −28.8 dB, reconstruction ripple 0.19 dB.
pub const L32D5: [f32; 32] = [
    -0.03367570,
    0.05081067,
    0.39129839,
    0.58952500,
    0.20164457,
    -0.26874972,
    -0.09856873,
    0.25831052,
    0.05154845,
    -0.25559344,
    -0.01691623,
    0.24041241,
    -0.00690146,
    -0.21107914,
    0.01856451,
    0.17256688,
    -0.01912295,
    -0.13205954,
    0.01254052,
    0.09566171,
    -0.00394826,
    -0.06660330,
    -0.00244065,
    0.04511276,
    0.00484820,
    -0.02962061,
    -0.00387773,
    0.01824073,
    0.00149485,
    -0.00977953,
    0.00049759,
    0.00371281,
];

/// Which prototype a codec instance uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taps {
    T8,
    T16,
    T24,
    T32,
    /// Low-delay 32-tap prototypes, by system delay (see [`L32D9`]).
    L32D9,
    L32D7,
    L32D5,
    /// Mixed trees (2026-09-30): the 16-tap prototype at the first split (12 kHz) and a
    /// shorter one at the two second-stage splits, 8-tap or low-delay D=9.
    M16x8,
    M16xD9,
}

impl Taps {
    /// The prototype of the tree's first stage (the 12 kHz split).
    pub const fn stage1(self) -> Taps {
        match self {
            Taps::M16x8 | Taps::M16xD9 => Taps::T16,
            t => t,
        }
    }
    /// The prototype of the tree's two second-stage splits.
    pub const fn stage2(self) -> Taps {
        match self {
            Taps::M16x8 => Taps::T8,
            Taps::M16xD9 => Taps::L32D9,
            t => t,
        }
    }
    pub const fn len(self) -> usize {
        match self {
            Taps::T8 => 8,
            Taps::T16 => 16,
            Taps::T24 => 24,
            Taps::T32 | Taps::L32D9 | Taps::L32D7 | Taps::L32D5 => 32,
            Taps::M16x8 | Taps::M16xD9 => self.stage1().len(),
        }
    }
    fn coef(self, k: usize) -> f32 {
        match self {
            Taps::T8 => H8[k],
            Taps::T16 => H16[k],
            Taps::T24 => H24[k],
            Taps::T32 => H32[k],
            Taps::L32D9 => L32D9[k],
            Taps::L32D7 => L32D7[k],
            Taps::L32D5 => L32D5[k],
            Taps::M16x8 | Taps::M16xD9 => self.stage1().coef(k),
        }
    }
    /// Delay of one analysis + synthesis stage, in samples at that stage's
    /// rate.  With the decimation/expansion phases used here (the pair
    /// `(x[2m], x[2m+1])` in, the pair `(y[2m], y[2m+1])` out) the Haar
    /// case (`N = 2`) has zero delay, and in general the delay is `N − 2`.
    /// `qmf::tests::measured_delay_matches` checks this by correlation.
    pub const fn stage_delay(self) -> u32 {
        match self {
            // non-symmetric: the system delay D minus the same one
            Taps::L32D9 => 8,
            Taps::L32D7 => 6,
            Taps::L32D5 => 4,
            Taps::M16x8 | Taps::M16xD9 => self.stage1().stage_delay(),
            _ => self.len() as u32 - 2,
        }
    }
}

const MAX_TAPS: usize = 32;

/// One two-band analysis filter: two samples in, (low, high) out.
#[derive(Clone)]
pub struct Analysis {
    taps: Taps,
    hist: [f32; MAX_TAPS],
    pos: usize,
}

impl Analysis {
    pub fn new(taps: Taps) -> Self {
        Analysis {
            taps,
            hist: [0.0; MAX_TAPS],
            pos: 0,
        }
    }
    pub fn reset(&mut self) {
        self.hist = [0.0; MAX_TAPS];
        self.pos = 0;
    }
    /// Set this filter's state to `wa·a + wb·b`.  The filter is linear, so
    /// this is exact; `a` and `b` must have been stepped in lockstep.
    pub fn combine(&mut self, a: &Self, wa: f32, b: &Self, wb: f32) {
        debug_assert!(a.pos == b.pos);
        for i in 0..MAX_TAPS {
            self.hist[i] = wa * a.hist[i] + wb * b.hist[i];
        }
        self.pos = a.pos;
    }
    #[inline]
    fn push(&mut self, x: f32) {
        let n = self.taps.len();
        self.pos = if self.pos == 0 { n - 1 } else { self.pos - 1 };
        self.hist[self.pos] = x;
    }
    /// Feed two consecutive samples; returns (low-band, high-band) at half rate.
    #[inline]
    pub fn process(&mut self, x0: f32, x1: f32) -> (f32, f32) {
        self.push(x0);
        self.push(x1);
        let n = self.taps.len();
        let mut lo = 0.0f32;
        let mut hi = 0.0f32;
        // hist[pos + k] (mod n) is x[t − k].
        for k in 0..n {
            let idx = self.pos + k;
            let idx = if idx >= n { idx - n } else { idx };
            let v = self.hist[idx] * self.taps.coef(k);
            lo += v;
            if k & 1 == 0 {
                hi += v;
            } else {
                hi -= v;
            }
        }
        (lo, hi)
    }
}

/// One two-band synthesis filter: (low, high) in, two samples out.
#[derive(Clone)]
pub struct Synthesis {
    taps: Taps,
    lo_hist: [f32; MAX_TAPS / 2],
    hi_hist: [f32; MAX_TAPS / 2],
    pos: usize,
}

impl Synthesis {
    pub fn new(taps: Taps) -> Self {
        Synthesis {
            taps,
            lo_hist: [0.0; MAX_TAPS / 2],
            hi_hist: [0.0; MAX_TAPS / 2],
            pos: 0,
        }
    }
    pub fn reset(&mut self) {
        self.lo_hist = [0.0; MAX_TAPS / 2];
        self.hi_hist = [0.0; MAX_TAPS / 2];
        self.pos = 0;
    }
    /// Set this filter's state to `wa·a + wb·b` (exact; see [`Analysis::combine`]).
    pub fn combine(&mut self, a: &Self, wa: f32, b: &Self, wb: f32) {
        debug_assert!(a.pos == b.pos);
        for i in 0..MAX_TAPS / 2 {
            self.lo_hist[i] = wa * a.lo_hist[i] + wb * b.lo_hist[i];
            self.hi_hist[i] = wa * a.hi_hist[i] + wb * b.hi_hist[i];
        }
        self.pos = a.pos;
    }
    /// Feed one (low, high) pair; returns two consecutive output samples.
    ///
    /// Polyphase form: with the upsampled signal u[2m] = v[m], u[2m+1] = 0,
    /// output y[2m+j] = 2·Σ_k f[k]·u[2m+j−k] only picks taps with
    /// k ≡ j (mod 2), i.e. y[2m+j] = 2·Σ_i f[2i+j]·v[m−i].
    #[inline]
    pub fn process(&mut self, lo: f32, hi: f32) -> (f32, f32) {
        let half = self.taps.len() / 2;
        self.pos = if self.pos == 0 {
            half - 1
        } else {
            self.pos - 1
        };
        self.lo_hist[self.pos] = lo;
        self.hi_hist[self.pos] = hi;
        let mut y0 = 0.0f32;
        let mut y1 = 0.0f32;
        for i in 0..half {
            let idx = self.pos + i;
            let idx = if idx >= half { idx - half } else { idx };
            let l = self.lo_hist[idx];
            let h = self.hi_hist[idx];
            // f0 = h0; f1 = −h1 = −(−1)^k h0 → for even k f1 = −h0, odd k f1 = +h0.
            let c_even = self.taps.coef(2 * i); // k = 2i (even)
            let c_odd = self.taps.coef(2 * i + 1); // k = 2i+1 (odd)
            y0 += c_even * (l - h);
            y1 += c_odd * (l + h);
        }
        (2.0 * y0, 2.0 * y1)
    }
}

/// Four-band analysis tree: 4 samples in, 4 band samples out, ordered by
/// frequency: `[0–6 kHz, 6–12 kHz, 12–18 kHz, 18–24 kHz]`.
///
/// The high branch of stage 1 is spectrally inverted after decimation, so
/// its stage-2 "low" output is the 18–24 kHz band and its "high" output is
/// 12–18 kHz; the tree reorders them.
#[derive(Clone)]
pub struct Tree4Analysis {
    s1: Analysis,
    s2_lo: Analysis,
    s2_hi: Analysis,
}

impl Tree4Analysis {
    pub fn new(taps: Taps) -> Self {
        Tree4Analysis {
            s1: Analysis::new(taps.stage1()),
            s2_lo: Analysis::new(taps.stage2()),
            s2_hi: Analysis::new(taps.stage2()),
        }
    }
    pub fn reset(&mut self) {
        self.s1.reset();
        self.s2_lo.reset();
        self.s2_hi.reset();
    }
    /// Set the tree's state to `wa·a + wb·b` (exact).
    pub fn combine(&mut self, a: &Self, wa: f32, b: &Self, wb: f32) {
        self.s1.combine(&a.s1, wa, &b.s1, wb);
        self.s2_lo.combine(&a.s2_lo, wa, &b.s2_lo, wb);
        self.s2_hi.combine(&a.s2_hi, wa, &b.s2_hi, wb);
    }
    pub fn process(&mut self, x: &[f32; 4]) -> [f32; 4] {
        let (l0, h0) = self.s1.process(x[0], x[1]);
        let (l1, h1) = self.s1.process(x[2], x[3]);
        let (ll, lh) = self.s2_lo.process(l0, l1);
        let (hl, hh) = self.s2_hi.process(h0, h1);
        [ll, lh, hh, hl]
    }
}

/// Four-band synthesis tree, inverse of [`Tree4Analysis`].
#[derive(Clone)]
pub struct Tree4Synthesis {
    s2_lo: Synthesis,
    s2_hi: Synthesis,
    s1: Synthesis,
}

impl Tree4Synthesis {
    pub fn new(taps: Taps) -> Self {
        Tree4Synthesis {
            s2_lo: Synthesis::new(taps.stage2()),
            s2_hi: Synthesis::new(taps.stage2()),
            s1: Synthesis::new(taps.stage1()),
        }
    }
    pub fn reset(&mut self) {
        self.s2_lo.reset();
        self.s2_hi.reset();
        self.s1.reset();
    }
    /// Set the tree's state to `wa·a + wb·b` (exact).
    pub fn combine(&mut self, a: &Self, wa: f32, b: &Self, wb: f32) {
        self.s2_lo.combine(&a.s2_lo, wa, &b.s2_lo, wb);
        self.s2_hi.combine(&a.s2_hi, wa, &b.s2_hi, wb);
        self.s1.combine(&a.s1, wa, &b.s1, wb);
    }
    pub fn process(&mut self, bands: &[f32; 4]) -> [f32; 4] {
        let [ll, lh, hh, hl] = *bands;
        let (l0, l1) = self.s2_lo.process(ll, lh);
        let (h0, h1) = self.s2_hi.process(hl, hh);
        let (y0, y1) = self.s1.process(l0, h0);
        let (y2, y3) = self.s1.process(l1, h1);
        [y0, y1, y2, y3]
    }
}

/// Total analysis + synthesis delay of the four-band tree, in samples.
pub const fn tree4_delay(taps: Taps) -> u32 {
    // Stage 1 at full rate: d.  Stage 2 at half rate: d half-rate samples
    // = 2d full-rate samples.  d = stage_delay().
    taps.stage1().stage_delay() + 2 * taps.stage2().stage_delay()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sinf(x: f32) -> f32 {
        let mut x = x % core::f32::consts::TAU;
        if x > core::f32::consts::PI {
            x -= core::f32::consts::TAU;
        }
        if x < -core::f32::consts::PI {
            x += core::f32::consts::TAU;
        }
        let x2 = x * x;
        x * (1.0
            - x2 / 6.0
                * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0 * (1.0 - x2 / 110.0)))))
    }

    fn reconstruction_error(taps: Taps, freq_hz: f32) -> f32 {
        let mut a = Tree4Analysis::new(taps);
        let mut s = Tree4Synthesis::new(taps);
        let delay = tree4_delay(taps) as usize;
        let n = 4800usize;
        let mut input = [0f32; 4800];
        let mut output = [0f32; 4800];
        for i in 0..n {
            input[i] = sinf(core::f32::consts::TAU * freq_hz * i as f32 / 48_000.0);
        }
        for g in 0..n / 4 {
            let x = [
                input[4 * g],
                input[4 * g + 1],
                input[4 * g + 2],
                input[4 * g + 3],
            ];
            let y = s.process(&a.process(&x));
            output[4 * g..4 * g + 4].copy_from_slice(&y);
        }
        let mut num = 0f32;
        let mut den = 0f32;
        for i in delay + 400..n {
            let e = output[i] - input[i - delay];
            num += e * e;
            den += input[i - delay] * input[i - delay];
        }
        num / den
    }

    #[test]
    fn tree_reconstructs_tones_across_the_band() {
        for taps in [Taps::T8, Taps::T16, Taps::T24, Taps::T32] {
            for f in [
                100.0, 1000.0, 5000.0, 7000.0, 11_000.0, 13_000.0, 17_000.0, 19_000.0, 22_000.0,
            ] {
                let rel = reconstruction_error(taps, f);
                // ripple ≤ 0.05 dB → error power ≤ ~1.2 % of signal; allow margin.
                assert!(rel < 0.03, "{taps:?} {f} Hz relative error power {rel}");
            }
        }
    }

    #[test]
    fn measured_delay_matches() {
        for taps in [Taps::T8, Taps::T16, Taps::T24, Taps::T32, Taps::L32D9, Taps::L32D7, Taps::L32D5, Taps::M16x8, Taps::M16xD9] {
            let mut a = Tree4Analysis::new(taps);
            let mut s = Tree4Synthesis::new(taps);
            // Impulse in, find where the peak comes out.
            let mut out = [0f32; 512];
            for g in 0..128 {
                let mut x = [0f32; 4];
                if g == 8 {
                    x[1] = 1.0; // impulse at sample 33
                }
                let y = s.process(&a.process(&x));
                out[4 * g..4 * g + 4].copy_from_slice(&y);
            }
            let mut best = 0;
            for i in 1..512 {
                if out[i].abs() > out[best].abs() {
                    best = i;
                }
            }
            assert_eq!(
                best as u32 - 33,
                tree4_delay(taps),
                "{taps:?}: impulse peak at {best}"
            );
            assert!(
                (out[best] - 1.0).abs() < 0.05,
                "{taps:?}: peak {}",
                out[best]
            );
        }
    }

    #[test]
    fn band_order_is_by_frequency() {
        let taps = Taps::T16;
        for (f, expect) in [(2000.0, 0usize), (9000.0, 1), (15_000.0, 2), (21_000.0, 3)] {
            let mut a = Tree4Analysis::new(taps);
            let mut energy = [0f32; 4];
            for g in 0..600 {
                let mut x = [0f32; 4];
                for i in 0..4 {
                    x[i] = sinf(core::f32::consts::TAU * f * (4 * g + i) as f32 / 48_000.0);
                }
                let b = a.process(&x);
                if g > 100 {
                    for k in 0..4 {
                        energy[k] += b[k] * b[k];
                    }
                }
            }
            let mut best = 0;
            for k in 1..4 {
                if energy[k] > energy[best] {
                    best = k;
                }
            }
            assert_eq!(
                best, expect,
                "{f} Hz landed in band {best}, energies {energy:?}"
            );
        }
    }
}
