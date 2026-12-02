// SPDX-License-Identifier: AGPL-3.0-or-later
//! Generic backward-adaptive ADPCM coder for one sub-band sample stream.
//!
//! * `n`-bit mid-rise quantiser of the prediction residual, `n` = 1..8.
//! * Jayant step-size adaptation **in the log domain with leakage**: after
//!   each sample `log2(step) ← (1−β)·log2(step) + β·log2(nominal) + log2(m)`,
//!   where `m` depends on the code's magnitude.  The leak is what makes a
//!   decoder that missed some groups converge back onto the encoder: a
//!   purely multiplicative update would carry any step-ratio error forever.
//!   G.726 uses the same idea.
//! * Second-order sign-sign LMS predictor on the reconstructed signal,
//!   also with leakage, clamped to the stability triangle.
//! * 1-bit bands have no magnitude information; they adapt on sign runs
//!   (delta-modulation style) with a lower step ceiling.
//!
//! Nothing here depends on future samples, and every quantity the decoder
//! needs is derived from the codes it has already received, which is what
//! makes the whole codec frameless.  Float math is deterministic between
//! encoder and decoder as long as both run this exact code.

/// Longest predictor supported.
pub const MAX_ORDER: usize = 24;

#[derive(Clone, Copy)]
pub struct BandCoder {
    bits: u8,
    order: u8,    // 2 = sign-sign LMS pair (stable, cheap); 3..=16 = leaky NLMS FIR
    adapt: f32,   // scale on the Jayant log-multipliers: 1.0 = classic, smaller = calmer step
    shrink: f32,  // codes below shrink·levels shrink the step (classic Jayant: 0.5)
    grow: f32,    // codes at or above grow·levels grow the step (classic: 0.5)
    floor: f32,   // log2 of the smallest step (and the leak target)
    mu: f32,      // residual companding (0 = uniform quantiser; µ-law-style otherwise)
    attack: f32,  // extra log2 step growth per consecutive top-magnitude code
    top_run: u8,  // consecutive top-magnitude codes seen
    dither: bool, // subtractive dither from the code history (no side info)
    nfc: f32,     // noise-feedback shaping strength γ (encoder only; 0 = off)
    leaks: Leaks,
    a2_max: f32, // limit on |a2| (0.75 unless set)
    n: [f32; 2],   // encoder-only: last two quantisation errors (recon − input)
    log_step: f32, // log2(step)
    a: [f32; MAX_ORDER],
    x: [f32; MAX_ORDER], // reconstructed history, x[0] newest (poles / FIR on samples)
    b: [f32; MAX_ORDER], // zero predictor on reconstructed differences
    d: [f32; MAX_ORDER], // reconstructed-difference history, d[0] newest
    prng: u32,           // shared dither generator, advanced by the codes
    last_sign: f32,      // for 1-bit bands
    /// Lab (2026-10-15): backward-adaptive LPC of this order in place of the two poles (0 = off).
    blpc: u8,
    blpc_shift: u8, // forgetting 1 − 2^−shift
    blpc_bw: f32,   // bandwidth expansion of the fit, h_k ·= bw^k
    blpc_count: u16,
    blpc_r: [f32; BLPC_MAX + 1],
    blpc_h: [f32; BLPC_MAX],
    blpc_x: [f32; BLPC_MAX], // reconstructed history, newest first
}

/// Lab: longest backward LPC.
pub const BLPC_MAX: usize = 16;
/// Lab: backward LPC refit period (band samples) and white floor.
const BLPC_HOP: u16 = 16;
const BLPC_FLOOR: f32 = 1e-10 * 128.0;
/// Lab: lag window, λ^(k/2) (the running sums become the exact autocorrelation of an
/// exponentially windowed signal: positive definite) times a Gaussian, 60 Hz at a 12 kHz
/// band rate.
fn blpc_lag(k: usize) -> f32 {
    let w = 2.0 * core::f32::consts::PI * 60.0 / 12_000.0;
    let x = 0.5 * (w * k as f32) * (w * k as f32);
    1.0 - x + x * x / 2.0 - x * x * x / 6.0
}
/// √(1 − 2^−shift) by Newton's method (no `sqrt` in `core`).
fn sqrt_lambda(shift: u8) -> f32 {
    let l = 1.0 - 1.0 / (1u32 << shift) as f32;
    let mut y = 1.0f32;
    for _ in 0..6 {
        y = 0.5 * (y + l / y);
    }
    y
}

const LOG_STEP_NOMINAL: f32 = -15.0; // leak target: step = 1/32768 (−90 dBFS). Low so quiet passages are not floored; the leak only has to make encoder/decoder mismatch decay
const LOG_STEP_MAX: f32 = -2.0; // 0.25 full scale (raising it to 1.0 changed nothing on 0 dBFS material, 2026-09-10)
const LOG_STEP_MAX_1BIT: f32 = -3.0;
const LMS_MU: f32 = 0.004;

/// Forgetting rates.  Every piece of backward-adaptive state must decay so a
/// decoder that missed groups converges back onto the encoder; the faster
/// the decay, the quicker the recovery and the lower the steady-state
/// prediction gain.  `zero_mu` scales with `zero_leak`: the equilibrium
/// coefficient magnitude is about `zero_mu / (1 − zero_leak)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Leaks {
    pub pole: f32, // per-sample multiplier on the pole coefficients
    pub zero: f32, // per-sample multiplier on the zero coefficients
    pub zero_mu: f32,
    pub step: f32, // per-sample fraction of log-step pulled toward the floor
}

impl Leaks {
    pub const DEFAULT: Leaks = Leaks {
        pole: 0.99,
        zero: 0.996,
        zero_mu: 0.0035,
        step: 1.0 / 128.0,
    }; // 2026-09-10: step and pole leaks set for recovery after loss (1 % random group loss: 15.6 → 18.8 dB on the dense track for −0.5 dB clean); the zero-coefficient leak had almost no effect
}

/// `f32::round` is not in `core`; round half away from zero.
#[inline]
fn round_i32(x: f32) -> i32 {
    if x >= 0.0 {
        (x + 0.5) as i32
    } else {
        (x - 0.5) as i32
    }
}

/// 2^x for x in about [-30, 30].  Deterministic polynomial on the fraction.
#[inline]
pub fn exp2f(x: f32) -> f32 {
    let x = x.clamp(-30.0, 30.0);
    let fl = if x >= 0.0 { x as i32 } else { x as i32 - 1 }; // floor
    let f = x - fl as f32; // [0,1)
                           // 2^f ≈ minimax-ish polynomial, max rel error ~1e-4.
    let p = 1.0 + f * (0.693_122_5 + f * (0.240_713_6 + f * (0.053_368_7 + f * 0.012_768_9)));
    let e = ((fl + 127) as u32) << 23; // 2^fl as an f32 bit pattern
    f32::from_bits(e) * p
}

/// log2(x) for x > 0.  Deterministic, ~1e-4 absolute error.
#[inline]
pub fn log2f(x: f32) -> f32 {
    let bits = x.to_bits();
    let e = ((bits >> 23) & 0xff) as i32 - 127;
    let m = f32::from_bits((bits & 0x007f_ffff) | 0x3f80_0000); // [1,2)
                                                                // log2(m) ≈ polynomial in (m-1) on [1,2).
    let t = m - 1.0;
    let p = t
        * (1.442_532_7
            + t * (-0.716_099_4 + t * (0.439_516_5 + t * (-0.225_054_4 + t * 0.059_220_9))));
    e as f32 + p
}

impl BandCoder {
    pub const fn new(bits: u8) -> Self {
        Self::with_order(bits, 2)
    }

    pub const fn with_order(bits: u8, order: u8) -> Self {
        Self::with_params(bits, order, 1.0)
    }

    pub const fn with_params(bits: u8, order: u8, adapt: f32) -> Self {
        Self::with_loading(bits, order, adapt, 0.5, 0.5)
    }

    /// `shrink`/`grow` set the quantiser loading: the step shrinks on codes
    /// below `shrink·levels` and grows on codes at or above `grow·levels`.
    /// Classic Jayant is (0.5, 0.5); lower `shrink` leaves headroom for
    /// peaks, which dense material needs.
    pub const fn with_loading(bits: u8, order: u8, adapt: f32, shrink: f32, grow: f32) -> Self {
        Self::with_floor(bits, order, adapt, shrink, grow, LOG_STEP_NOMINAL)
    }

    /// `floor` is log2 of the smallest step and the leak target; −15 is
    /// −90 dBFS.  A higher floor limits slope overload after quiet passages
    /// at the cost of a higher noise floor.
    pub const fn with_floor(
        bits: u8,
        order: u8,
        adapt: f32,
        shrink: f32,
        grow: f32,
        floor: f32,
    ) -> Self {
        Self::with_all(bits, order, adapt, shrink, grow, floor, 0.0, 0.0)
    }

    /// `mu`: residual companding strength (0 = uniform quantiser).  `attack`:
    /// extra log2 of step growth for each consecutive top-magnitude code,
    /// so a real transient is caught in a couple of samples without making
    /// steady-state adaptation nervous.
    #[allow(clippy::too_many_arguments)]
    pub const fn with_all(
        bits: u8,
        order: u8,
        adapt: f32,
        shrink: f32,
        grow: f32,
        floor: f32,
        mu: f32,
        attack: f32,
    ) -> Self {
        Self::with_all2(bits, order, adapt, shrink, grow, floor, mu, attack, false)
    }

    /// Full parameter set.  `order`: 2 = two poles on reconstructed samples;
    /// 3..=18 = two poles plus `order − 2` zeros on reconstructed differences
    /// (the G.726 / aptX-class pole-zero structure).  `dither`: subtractive
    /// dither regenerated on both sides from the code history.
    #[allow(clippy::too_many_arguments)]
    pub const fn with_all2(
        bits: u8,
        order: u8,
        adapt: f32,
        shrink: f32,
        grow: f32,
        floor: f32,
        mu: f32,
        attack: f32,
        dither: bool,
    ) -> Self {
        Self::with_all3(
            bits, order, adapt, shrink, grow, floor, mu, attack, dither, 0.0,
        )
    }

    /// Lab: the limit on |a2| (0 keeps 0.75).
    pub const fn with_a2_max(mut self, a2_max: f32) -> Self {
        if a2_max > 0.0 {
            self.a2_max = a2_max;
        }
        self
    }

    /// `nfc`: noise-feedback coding strength γ in [0, 1).  Encoder only: the
    /// quantisation noise is shaped by 1/(1 − P(z/γ)) where P is the band's
    /// pole predictor, so it follows the signal's own spectral envelope
    /// instead of being flat across the band.  The decoder is unchanged.
    #[allow(clippy::too_many_arguments)]
    pub const fn with_all3(
        bits: u8,
        order: u8,
        adapt: f32,
        shrink: f32,
        grow: f32,
        floor: f32,
        mu: f32,
        attack: f32,
        dither: bool,
        nfc: f32,
    ) -> Self {
        Self::with_all4(
            bits,
            order,
            adapt,
            shrink,
            grow,
            floor,
            mu,
            attack,
            dither,
            nfc,
            Leaks::DEFAULT,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub const fn with_all4(
        bits: u8,
        order: u8,
        adapt: f32,
        shrink: f32,
        grow: f32,
        floor: f32,
        mu: f32,
        attack: f32,
        dither: bool,
        nfc: f32,
        leaks: Leaks,
    ) -> Self {
        let order = if order < 2 {
            2
        } else if order as usize > MAX_ORDER + 2 {
            (MAX_ORDER + 2) as u8
        } else {
            order
        };
        BandCoder {
            bits,
            order,
            adapt,
            shrink,
            grow,
            floor,
            mu,
            attack,
            top_run: 0,
            dither,
            nfc,
            leaks,
            a2_max: 0.75,
            n: [0.0, 0.0],
            log_step: floor,
            a: [0.0; MAX_ORDER],
            x: [0.0; MAX_ORDER],
            b: [0.0; MAX_ORDER],
            d: [0.0; MAX_ORDER],
            prng: 0x1234_5678,
            last_sign: 0.0,
            blpc: 0,
            blpc_shift: 7,
            blpc_bw: 1.0,
            blpc_count: 0,
            blpc_r: [0.0; BLPC_MAX + 1],
            blpc_h: [0.0; BLPC_MAX],
            blpc_x: [0.0; BLPC_MAX],
        }
    }

    /// Lab (2026-10-15): predict with a backward-adaptive LPC of `order` taps on the
    /// reconstructed signal (running autocorrelation, Levinson every 16 samples, the same at
    /// both ends) in place of the two sign-sign poles; the zero section stays.
    pub const fn with_blpc(mut self, order: u8) -> Self {
        self.blpc = if order as usize > BLPC_MAX { BLPC_MAX as u8 } else { order };
        self
    }
    /// Lab: the backward LPC's forgetting factor 1 − 2^−`shift` (0 keeps 7) and bandwidth
    /// expansion `bw` (0 keeps 1.0).
    pub const fn with_blpc_params(mut self, shift: u8, bw: f32) -> Self {
        if shift > 0 {
            self.blpc_shift = shift;
        }
        if bw > 0.0 {
            self.blpc_bw = bw;
        }
        self
    }

    /// Lab only: take parts of another coder's adaptive state (the encoder's, to see which
    /// part a decoder that missed groups needs back).  `parts`: 1 step size, 2 pole
    /// coefficients, 4 zero coefficients, 8 signal histories and dither state.
    pub fn copy_state_from(&mut self, src: &BandCoder, parts: u8) {
        if parts & 1 != 0 {
            self.log_step = src.log_step;
            self.top_run = src.top_run;
        }
        if parts & 2 != 0 {
            self.a = src.a;
        }
        if parts & 4 != 0 {
            self.b = src.b;
        }
        if parts & 8 != 0 {
            self.x = src.x;
            self.d = src.d;
            self.prng = src.prng;
            self.last_sign = src.last_sign;
        }
    }
    /// log2 of the step size (lab and resync).
    pub fn log_step(&self) -> f32 {
        self.log_step
    }
    pub fn set_log_step(&mut self, v: f32) {
        self.log_step = v;
    }
    pub fn bits(&self) -> u8 {
        self.bits
    }

    pub fn reset(&mut self) {
        *self = BandCoder::with_all4(
            self.bits,
            self.order,
            self.adapt,
            self.shrink,
            self.grow,
            self.floor,
            self.mu,
            self.attack,
            self.dither,
            self.nfc,
            self.leaks,
        )
        .with_blpc(self.blpc)
        .with_blpc_params(self.blpc_shift, self.blpc_bw);
    }

    /// Dither for the next sample in [-0.5, 0.5) cells; zero when disabled.
    #[inline]
    fn dither_value(&self) -> f32 {
        if !self.dither {
            return 0.0;
        }
        ((self.prng >> 8) as f32) / 16_777_216.0 - 0.5
    }

    /// Advance the shared generator with the code just sent/received.
    #[inline]
    fn advance_prng(&mut self, code: u32) {
        self.prng = self
            .prng
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223)
            ^ (code << 3);
    }

    /// Map a residual in units of steps to the companded domain [-1, 1]
    /// (where ±1 is the quantiser's full range of `levels` steps).
    #[inline]
    fn compand(&self, r_steps: f32) -> f32 {
        let l = self.levels() as f32;
        let x = (r_steps / l).clamp(-1.0, 1.0);
        if self.mu <= 0.0 {
            return x;
        }
        let mag = log2f(1.0 + self.mu * x.abs()) / log2f(1.0 + self.mu);
        if x < 0.0 {
            -mag
        } else {
            mag
        }
    }

    /// Inverse of [`compand`]: companded value in [-1, 1] → residual in steps.
    #[inline]
    fn expand(&self, y: f32) -> f32 {
        let l = self.levels() as f32;
        if self.mu <= 0.0 {
            return y * l;
        }
        let mag = (exp2f(y.abs() * log2f(1.0 + self.mu)) - 1.0) / self.mu;
        let x = if y < 0.0 { -mag } else { mag };
        x * l
    }

    /// Reconstructed residual (in steps) for quantiser index `q` in
    /// [-levels, levels-1] with the cell grid shifted by `dv` cells.
    #[inline]
    fn level_value_dithered(&self, q: i32, dv: f32) -> f32 {
        let l = self.levels() as f32;
        let y = (q as f32 + 0.5 - dv) / l; // centre of the (shifted) cell
        self.expand(y)
    }

    #[inline]
    fn levels(&self) -> i32 {
        1 << (self.bits - 1) // magnitude levels per sign
    }

    #[inline]
    fn step(&self) -> f32 {
        exp2f(self.log_step)
    }

    /// log2 of the Jayant multiplier for magnitude index `m` in `0..levels`.
    #[inline]
    fn log_multiplier(&self, m: i32, sign: f32) -> f32 {
        let l = self.levels();
        if l == 1 {
            return if sign == self.last_sign {
                0.263
            } else {
                -0.322
            }; // ×1.2 / ×0.8
        }
        if l == 2 {
            // 2-bit: one shrink level, one grow level.
            return if m == 0 { -0.152 } else { 1.0 };
        }
        let lf = l as f32;
        let mf = m as f32;
        let s_th = self.shrink * lf;
        let g_th = self.grow * lf;
        if mf < s_th {
            -0.152 // ×0.9
        } else if mf >= g_th {
            let span = (lf - g_th).max(1.0);
            log2f(1.0 + 1.5 * (mf - g_th + 1.0) / span)
        } else {
            0.0
        }
    }

    #[inline]
    fn zeros(&self) -> usize {
        (self.order as usize).saturating_sub(2).min(MAX_ORDER)
    }

    #[inline]
    fn predict(&self) -> f32 {
        let mut p = if self.blpc > 0 {
            let mut q = 0.0;
            for k in 0..self.blpc as usize {
                q += self.blpc_h[k] * self.blpc_x[k];
            }
            q
        } else {
            self.a[0] * self.x[0] + self.a[1] * self.x[1]
        };
        for i in 0..self.zeros() {
            p += self.b[i] * self.d[i];
        }
        p
    }

    #[inline]
    fn update(&mut self, code_mag: i32, residual_sign: f32, recon: f32) {
        // Reconstructed difference = what the quantiser added to the prediction.
        let dq = recon - self.predict();
        let sdq = if dq >= 0.0 { 1.0 } else { -1.0 };
        // Poles: sign-sign LMS with leakage, clamped to the stability triangle
        // of 1 − a0·z⁻¹ − a1·z⁻²: |a1| < 1 and |a0| < 1 − a1.
        let s0 = if self.x[0] >= 0.0 { 1.0 } else { -1.0 };
        let s1 = if self.x[1] >= 0.0 { 1.0 } else { -1.0 };
        let pl = self.leaks.pole;
        self.a[0] = (self.a[0] * pl + LMS_MU * residual_sign * s0).clamp(-1.9, 1.9);
        self.a[1] = (self.a[1] * pl + LMS_MU * residual_sign * s1).clamp(-self.a2_max, self.a2_max);
        let lim = 1.0 - self.a[1] - 0.0625;
        if self.a[0] > lim {
            self.a[0] = lim;
        } else if self.a[0] < -lim {
            self.a[0] = -lim;
        }
        // Zeros: sign-sign LMS on reconstructed differences, leaky.
        let nz = self.zeros();
        let (zl, zm) = (self.leaks.zero, self.leaks.zero_mu);
        for i in 0..nz {
            let sd = if self.d[i] >= 0.0 { 1.0 } else { -1.0 };
            self.b[i] = (self.b[i] * zl + zm * sdq * sd).clamp(-2.0, 2.0);
        }
        for i in (1..nz.max(1)).rev() {
            self.d[i] = self.d[i - 1];
        }
        self.d[0] = dq;
        self.x[1] = self.x[0];
        self.x[0] = recon;
        if self.blpc > 0 {
            self.blpc_update(recon);
        }
        // Step: leaky log-domain Jayant.
        let mut lm = self.log_multiplier(code_mag, residual_sign) * self.adapt;
        if self.bits > 1 && code_mag == self.levels() - 1 {
            lm += self.attack * self.top_run as f32;
            if self.top_run < 4 {
                self.top_run += 1;
            }
        } else {
            self.top_run = 0;
        }
        self.last_sign = residual_sign;
        let max = if self.bits == 1 {
            LOG_STEP_MAX_1BIT
        } else {
            LOG_STEP_MAX
        };
        let sl = self.leaks.step;
        self.log_step = (self.log_step * (1.0 - sl) + sl * self.floor + lm).clamp(self.floor, max);
    }

    fn blpc_update(&mut self, recon: f32) {
        let p = self.blpc as usize;
        let lam = 1.0 - 1.0 / (1u32 << self.blpc_shift) as f32;
        self.blpc_r[0] = lam * self.blpc_r[0] + recon * recon;
        for k in 1..=p {
            self.blpc_r[k] = lam * self.blpc_r[k] + recon * self.blpc_x[k - 1];
        }
        for k in (1..p).rev() {
            self.blpc_x[k] = self.blpc_x[k - 1];
        }
        self.blpc_x[0] = recon;
        self.blpc_count += 1;
        if self.blpc_count < BLPC_HOP {
            return;
        }
        self.blpc_count = 0;
        let mut r = [0f32; BLPC_MAX + 1];
        let sq = sqrt_lambda(self.blpc_shift);
        let mut sqk = 1f32;
        for k in 0..=p {
            r[k] = self.blpc_r[k] * blpc_lag(k) * sqk;
            sqk *= sq;
        }
        r[0] = r[0] * 1.0001 + BLPC_FLOOR;
        let mut a = [0f32; BLPC_MAX + 1];
        let mut tmp = [0f32; BLPC_MAX + 1];
        let mut err = r[0];
        for i in 1..=p {
            let mut acc = r[i];
            for j in 1..i {
                acc -= a[j] * r[i - j];
            }
            let k = acc / err;
            if !(k.abs() < 1.0) {
                break;
            }
            tmp[..i].copy_from_slice(&a[..i]);
            a[i] = k;
            for j in 1..i {
                a[j] = tmp[j] - k * tmp[i - j];
            }
            err *= 1.0 - k * k;
        }
        let mut g = self.blpc_bw;
        for k in 0..p {
            self.blpc_h[k] = a[k + 1] * g;
            g *= self.blpc_bw;
        }
    }

    /// Encode one sample (nominal range ±1).  Returns the `bits`-wide code.
    pub fn encode(&mut self, sample: f32) -> u32 {
        if self.bits == 0 {
            return 0; // a 0-bit band (lab): no code, and the coder never moves
        }
        let pred = self.predict();
        let step = self.step();
        // Noise feedback: subtract the shaped past noise from the target.
        // With F(z) = −P(z/γ) the output noise becomes Q(z)/(1 − P(z/γ)).
        let g = self.nfc;
        let w = -(self.a[0] * g * self.n[0] + self.a[1] * g * g * self.n[1]);
        let target = sample - w;
        let e = target - pred;
        let l = self.levels();
        // Mid-rise in the companded domain: cell q covers y in [q/l, (q+1)/l).
        // Subtractive dither shifts the cell grid by dv cells on both sides.
        let dv = self.dither_value();
        let y = self.compand(e / step);
        let mut q = round_i32(y * l as f32 - 0.5 + dv);
        q = q.clamp(-l, l - 1);
        let recon = pred + self.level_value_dithered(q, dv) * step;
        let mag = if q >= 0 { q } else { -q - 1 };
        let rs = if q >= 0 { 1.0 } else { -1.0 };
        let code = (q & ((1 << self.bits) - 1)) as u32;
        self.update(mag, rs, recon);
        self.advance_prng(code);
        self.n[1] = self.n[0];
        self.n[0] = recon - sample;
        code
    }

    /// Lab (trellis): the code `encode` would pick for `sample` (no noise feedback, no dither).
    pub fn nearest_q(&self, sample: f32) -> i32 {
        let pred = self.predict();
        let step = self.step();
        let l = self.levels();
        let y = self.compand((sample - pred) / step);
        round_i32(y * l as f32 - 0.5).clamp(-l, l - 1)
    }
    /// Lab (trellis): code `sample` with the cell `q` chosen by the caller (clamped to the
    /// quantiser's range) and update as `encode` does.  Returns the code and the
    /// reconstruction the decoder will produce.
    pub fn commit_q(&mut self, sample: f32, q: i32) -> (u32, f32) {
        let pred = self.predict();
        let step = self.step();
        let l = self.levels();
        let q = q.clamp(-l, l - 1);
        let dv = self.dither_value();
        let recon = pred + self.level_value_dithered(q, dv) * step;
        let mag = if q >= 0 { q } else { -q - 1 };
        let rs = if q >= 0 { 1.0 } else { -1.0 };
        let code = (q & ((1 << self.bits) - 1)) as u32;
        self.update(mag, rs, recon);
        self.advance_prng(code);
        self.n[1] = self.n[0];
        self.n[0] = recon - sample;
        (code, recon)
    }

    /// Decode one code to a sample.
    pub fn decode(&mut self, code: u32) -> f32 {
        if self.bits == 0 {
            return 0.0; // a 0-bit band (lab) decodes as silence
        }
        let shift = 32 - self.bits as u32;
        let q = ((code << shift) as i32) >> shift; // sign-extend
        let pred = self.predict();
        let step = self.step();
        let dv = self.dither_value();
        let recon = pred + self.level_value_dithered(q, dv) * step;
        let mag = if q >= 0 { q } else { -q - 1 };
        let rs = if q >= 0 { 1.0 } else { -1.0 };
        self.update(mag, rs, recon);
        self.advance_prng(code);
        recon
    }

    /// Decoder-side concealment for one lost sample: output a decayed
    /// prediction and let the step leak toward nominal.  The predictor
    /// history keeps moving so the next real code lands near the right
    /// place, and the log-domain leak erases the step mismatch over the
    /// following ~100 samples.
    pub fn conceal(&mut self) -> f32 {
        // Play a slightly decayed prediction; keep every history consistent
        // with what the decoder actually output, and hold the step where it
        // was (the encoder's step follows the music, and the music is far
        // more likely to continue at this level than to drop to the floor).
        // 0.998 per sample: a two-block stream header gap (32 samples) keeps 94 % of the
        // level, a 30 ms loss fades to 5 % (0.95 dipped a held tone to 19 % every 250 ms,
        // an audible 4 Hz flutter, 2026-09-25)
        let pred_full = self.predict();
        let out = pred_full * 0.998;
        let nz = self.zeros();
        for i in (1..nz.max(1)).rev() {
            self.d[i] = self.d[i - 1];
        }
        self.d[0] = out - pred_full;
        self.x[1] = self.x[0];
        self.x[0] = out;
        out
    }

    /// Last reconstructed sample (for tests and metering).
    pub fn last(&self) -> f32 {
        self.x[0]
    }

    /// Re-point this coder at the signal `wa·A + wb·B`, where `a` and `b`
    /// have been coding A and B in lockstep.  Used when the stereo domain
    /// switches (L/R ↔ M/S): the reconstruction and difference histories
    /// are linear in the signal and are combined exactly; the predictor
    /// coefficients come from the dominant contributor; the step becomes
    /// the weighted sum of the two steps.  Both ends do the same, so they
    /// stay in sync.  The quantiser itself (`bits`, companding) is this
    /// coder's own and is unchanged.
    pub fn combine(&mut self, a: &BandCoder, wa: f32, b: &BandCoder, wb: f32) {
        let dom = if wb.abs() > wa.abs() { b } else { a };
        for i in 0..MAX_ORDER {
            self.x[i] = wa * a.x[i] + wb * b.x[i];
            self.d[i] = wa * a.d[i] + wb * b.d[i];
        }
        self.a = dom.a;
        self.b = dom.b;
        for i in 0..BLPC_MAX {
            self.blpc_x[i] = wa * a.blpc_x[i] + wb * b.blpc_x[i];
        }
        self.blpc_r = dom.blpc_r;
        self.blpc_h = dom.blpc_h;
        self.blpc_count = dom.blpc_count;
        let max = if self.bits == 1 {
            LOG_STEP_MAX_1BIT
        } else {
            LOG_STEP_MAX
        };
        let step = wa.abs() * exp2f(a.log_step) + wb.abs() * exp2f(b.log_step);
        self.log_step = log2f(step.max(exp2f(self.floor))).clamp(self.floor, max);
        self.last_sign = dom.last_sign;
        self.top_run = 0;
        self.n = [0.0, 0.0];
    }
}

#[cfg(test)]
mod tests {

    /// The trellis's code stream decodes in step (the decoder never sees anything but valid
    /// codes) and its error is no worse than greedy coding's.
    #[test]
    fn trellis_codes_decode_and_beat_greedy() {
        extern crate std;
        for bits in [2u8, 3, 4] {
            let mk = || BandCoder::with_all4(bits, 6, 0.7, 0.5, 0.5, -14.0, 8.0, 0.0, false, 0.0, Leaks::DEFAULT);
            let (mut g_enc, mut g_dec) = (mk(), mk());
            let mut t = Trellis::new(mk(), 4, 4);
            let mut t_dec = mk();
            let d = 4;
            let (mut eg, mut et, mut sig) = (0f64, 0f64, 0f64);
            let mut xs = std::vec::Vec::new();
            let mut seed = 1u32;
            for n in 0..20_000 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = ((seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5) * 0.02;
                let x = 0.3 * (n as f32 * 0.031).sin() + 0.1 * (n as f32 * 0.17).sin() + noise;
                xs.push(x);
                let yg = g_dec.decode(g_enc.encode(x));
                if n > 1000 {
                    eg += ((x - yg) as f64).powi(2);
                    sig += (x as f64).powi(2);
                }
                if let Some(c) = t.step(x) {
                    let y = t_dec.decode(c);
                    // the code is for the sample d before this one (the first d are primed zeros)
                    let src = if n >= d { xs[n - d] } else { 0.0 };
                    if n > 1000 {
                        et += ((src - y) as f64).powi(2);
                    }
                }
            }
            let (sg, st) = (10.0 * (sig / eg).log10(), 10.0 * (sig / et).log10());
            std::println!("bits {bits}: greedy {sg:.2} dB, trellis {st:.2} dB");
            assert!(st > sg - 0.1, "bits {bits}: trellis {st:.2} dB vs greedy {sg:.2} dB");
        }
    }

    use super::*;

    fn tone(i: usize, f: f32) -> f32 {
        let x = core::f32::consts::TAU * f * i as f32 / 12_000.0;
        let mut x = x % core::f32::consts::TAU;
        if x > core::f32::consts::PI {
            x -= core::f32::consts::TAU;
        }
        let x2 = x * x;
        0.5 * x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0))))
    }

    fn log10(v: f32) -> f32 {
        log2f(v) * 0.301_03
    }

    #[test]
    fn exp2_and_log2_helpers() {
        for (x, want) in [
            (0.0f32, 1.0f32),
            (1.0, 2.0),
            (-1.0, 0.5),
            (3.5, 11.3137),
            (-8.0, 1.0 / 256.0),
        ] {
            let got = exp2f(x);
            assert!(
                (got - want).abs() / want < 2e-4,
                "exp2({x}) = {got}, want {want}"
            );
        }
        for (x, want) in [
            (1.0f32, 0.0f32),
            (2.0, 1.0),
            (0.5, -1.0),
            (10.0, 3.3219),
            (1.5, 0.585),
        ] {
            let got = log2f(x);
            assert!((got - want).abs() < 2e-3, "log2({x}) = {got}, want {want}");
        }
    }

    fn snr_db(bits: u8, f: f32) -> f32 {
        let mut e = BandCoder::new(bits);
        let mut d = BandCoder::new(bits);
        let mut sig = 0f32;
        let mut err = 0f32;
        for i in 0..24_000 {
            let x = tone(i, f);
            let c = e.encode(x);
            let y = d.decode(c);
            assert!(
                (y - e.last()).abs() < 1e-5,
                "encoder and decoder must track exactly"
            );
            if i > 2000 {
                sig += x * x;
                err += (x - y) * (x - y);
            }
        }
        10.0 * log10(sig / err)
    }

    #[test]
    fn more_bits_more_snr_and_decoder_tracks_encoder() {
        let s2 = snr_db(2, 300.0);
        let s3 = snr_db(3, 300.0);
        let s4 = snr_db(4, 300.0);
        let s6 = snr_db(6, 300.0);
        assert!(s2 < s3 && s3 < s4 && s4 < s6, "{s2} {s3} {s4} {s6}");
        assert!(
            s4 > 25.0,
            "4-bit band ADPCM on a low tone should exceed 25 dB, got {s4}"
        );
        assert!(s6 > 35.0, "6-bit band ADPCM should exceed 35 dB, got {s6}");
    }

    #[test]
    fn higher_order_predictor_helps_on_tones() {
        fn snr(order: u8) -> f32 {
            let mut e = BandCoder::with_order(4, order);
            let mut d = BandCoder::with_order(4, order);
            let (mut sig, mut err) = (0f32, 0f32);
            for i in 0..24_000 {
                let x = tone(i, 300.0) + 0.3 * tone(i, 1100.0);
                let y = d.decode(e.encode(x));
                assert!((y - e.last()).abs() < 1e-5);
                if i > 4000 {
                    sig += x * x;
                    err += (x - y) * (x - y);
                }
            }
            10.0 * log10(sig / err)
        }
        let s2 = snr(2);
        let s8 = snr(8);
        assert!(
            s8 > s2 + 2.0,
            "order 8 should beat order 2 by >2 dB on a two-tone: {s2} vs {s8}"
        );
    }

    #[test]
    fn one_bit_band_is_stable() {
        let mut e = BandCoder::new(1);
        let mut d = BandCoder::new(1);
        let mut peak = 0f32;
        for i in 0..24_000 {
            let x = 0.2 * tone(i, 700.0);
            let y = d.decode(e.encode(x));
            peak = peak.max(y.abs());
        }
        assert!(peak < 0.6, "1-bit band ran away: peak {peak}");
    }

    #[test]
    fn recovers_after_lost_groups() {
        let mut e = BandCoder::new(4);
        let mut d = BandCoder::new(4);
        for i in 0..4000 {
            let c = e.encode(tone(i, 200.0));
            if (1000..1040).contains(&i) {
                d.conceal(); // 40 samples lost
            } else {
                d.decode(c);
            }
        }
        let mut err = 0f32;
        let mut sig = 0f32;
        for i in 4000..8000 {
            let x = tone(i, 200.0);
            let c = e.encode(x);
            let y = d.decode(c);
            sig += x * x;
            err += (x - y) * (x - y);
        }
        let snr = 10.0 * log10(sig / err);
        assert!(
            snr > 20.0,
            "after a loss the decoder should re-converge; SNR {snr}"
        );
    }
}

/// Most paths and the longest decision delay a [`Trellis`] supports.
pub const TRELLIS_MAX_K: usize = 8;
pub const TRELLIS_MAX_D: usize = 8;

#[derive(Clone, Copy)]
struct TrellisPath {
    coder: BandCoder,
    cost: f32,
    codes: [u32; TRELLIS_MAX_D + 1],
    len: usize,
}

/// Lab (2026-09-30): delayed-decision (trellis / M-algorithm) encoding for a [`BandCoder`].
/// The greedy encoder picks each sample's code alone; this keeps the `k` lowest-error code
/// sequences, extends each by the nearest cell and its two neighbours for every new sample,
/// and commits a sample's code once the best path is `d` samples past it, dropping the paths
/// that disagree.  The decoder is unchanged: it sees one valid code stream, `d` samples late.
/// Primed with `d` zero samples, so the first `d` codes out are for silence.
#[derive(Clone)]
pub struct Trellis {
    k: usize,
    d: usize,
    paths: [TrellisPath; TRELLIS_MAX_K],
    n: usize,
}

impl Trellis {
    pub fn new(coder: BandCoder, k: usize, d: usize) -> Self {
        let k = k.clamp(1, TRELLIS_MAX_K);
        let d = d.min(TRELLIS_MAX_D);
        let p = TrellisPath { coder, cost: 0.0, codes: [0; TRELLIS_MAX_D + 1], len: 0 };
        let mut t = Trellis { k, d, paths: [p; TRELLIS_MAX_K], n: 1 };
        for _ in 0..d {
            let none = t.step(0.0);
            debug_assert!(none.is_none());
        }
        t
    }
    pub fn k(&self) -> usize {
        self.k
    }
    pub fn d(&self) -> usize {
        self.d
    }
    /// The coder state of the best path (for the encoder's own bookkeeping).
    pub fn best(&self) -> &BandCoder {
        &self.paths[0].coder
    }
    /// Feed one sample; returns the committed code of the sample `d` before it, once there is one.
    pub fn step(&mut self, x: f32) -> Option<u32> {
        let mut cand: [(f32, usize, i32); TRELLIS_MAX_K * 3] = [(f32::MAX, 0, 0); TRELLIS_MAX_K * 3];
        let mut nc = 0;
        for pi in 0..self.n {
            let q0 = self.paths[pi].coder.nearest_q(x);
            for dq in [0, -1, 1] {
                let mut c = self.paths[pi].coder;
                let (_, recon) = c.commit_q(x, q0 + dq);
                let e = x - recon;
                cand[nc] = (self.paths[pi].cost + e * e, pi, q0 + dq);
                nc += 1;
            }
        }
        // the k cheapest distinct extensions
        let cand = &mut cand[..nc];
        cand.sort_unstable_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(core::cmp::Ordering::Equal));
        let mut next = self.paths;
        let mut m = 0;
        for &(cost, pi, q) in cand.iter() {
            if m == self.k {
                break;
            }
            let src = &self.paths[pi];
            // a clamped neighbour can repeat the nearest cell: keep each extension once
            let mut c = src.coder;
            let (code, _) = c.commit_q(x, q);
            if next[..m].iter().any(|p| p.len == src.len + 1 && p.codes[src.len] == code && p.codes[..src.len] == src.codes[..src.len]) {
                continue;
            }
            let mut p = *src;
            p.coder = c;
            p.cost = cost;
            p.codes[p.len] = code;
            p.len += 1;
            next[m] = p;
            m += 1;
        }
        self.paths = next;
        self.n = m;
        if self.paths[0].len <= self.d {
            return None;
        }
        // commit the oldest code of the best path; keep only paths that agree with it
        let decided = self.paths[0].codes[0];
        let mut kept = 0;
        for i in 0..self.n {
            if self.paths[i].codes[0] == decided {
                let mut p = self.paths[i];
                p.codes.copy_within(1..p.len, 0);
                p.len -= 1;
                self.paths[kept] = p;
                kept += 1;
            }
        }
        self.n = kept;
        // costs relative to the best, so they stay small
        let base = self.paths[0].cost;
        for p in &mut self.paths[..self.n] {
            p.cost -= base;
        }
        Some(decided)
    }
}

#[cfg(test)]
mod blpc_tests {
    use super::*;

    /// Lab backward LPC: on a steady tone it predicts far better than the two sign-sign poles
    /// (the running sums only fit past order 1 with the λ^(k/2) lag window), and the pair
    /// stays in step.
    #[test]
    fn backward_lpc_predicts_a_tone() {
        let snr = |bl: u8| {
            let mk = || BandCoder::with_all4(8, 2, 0.7, 0.5, 0.5, -18.0, 8.0, 0.0, false, 0.0, Leaks::DEFAULT).with_blpc(bl);
            let (mut e, mut d) = (mk(), mk());
            let (mut s, mut n) = (0f64, 0f64);
            for i in 0..24_000 {
                let x = 0.1 * (2.0 * core::f32::consts::PI * 1000.0 * i as f32 / 12_000.0).sin();
                let y = d.decode(e.encode(x));
                assert_eq!(e.last().to_bits(), d.last().to_bits());
                if i >= 12_000 {
                    s += (x as f64) * (x as f64);
                    n += ((x - y) as f64) * ((x - y) as f64);
                }
            }
            10.0 * libm_log10(s / n)
        };
        let (poles, lpc2, lpc8) = (snr(0), snr(2), snr(8));
        assert!(lpc2 > poles + 8.0 && lpc8 > poles + 8.0, "poles {poles:.1} dB, LPC 2 {lpc2:.1}, LPC 8 {lpc8:.1}");
    }

    fn libm_log10(x: f64) -> f64 {
        // log10 without std: through the f32 log2 helper (enough for a dB comparison)
        log2f(x as f32) as f64 * core::f64::consts::LOG10_2
    }
}
