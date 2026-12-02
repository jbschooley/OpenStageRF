// SPDX-License-Identifier: AGPL-3.0-or-later
//! Each mix's master gain and mute (`docs/control/API.md` §1.8: `/mixes/{m}/master/gain_db`,
//! `/mixes/{m}/master/mute`; signal flow source -> trim -> master -> codec), applied by the
//! rack's [`Router`](crate::input::Router) to every mix it feeds the encoders.
//!
//! **Parameters.** [`MasterGains`] holds one word per mix (the gain in tenths of a dB, the
//! control crate's `Db10`, and the mute bit), written from any task with atomic stores and
//! loaded by the feed once per group: nothing on the audio path locks or waits.  Range and
//! quantisation are the control crate's (`core/control`, `DB_OFF`, `GAIN_MAX`): -90.0..+10.0 dB
//! in 0.1 dB steps, -90.0 = off (silence), out-of-range values clamped (C12).  [`MASTER`] is
//! the block the rack's feed reads; the control API's `master` setters land there.
//!
//! **Gain law.** The linear gain is unsigned Q4.28 ([`UNITY`] = 1 << 28): a table of the 200
//! tenths of one 20 dB decade, divided down by a power of ten for the decades below
//! ([`db10_to_q28`]); within 1 LSB of `10^(dB/20)` everywhere.  Off and mute are an exact 0.
//!
//! **Ramps.** A change moves the gain linearly, per sample, from where it is to the new
//! target over [`RAMP_SAMPLES`] (10 ms), gain and mute alike; a change during a ramp starts a
//! new one from where the gain is.  The largest step one sample can take is the whole range
//! (off to +10 dB) over 480, under 1/150 of full scale.
//!
//! **Arithmetic.** `y = sat24((sat24(x) * g + 2^27) >> 28)`, one 32x32->64 multiply.  At unity
//! with no ramp running the stage does nothing at all, so a default build sends exactly the
//! samples it sent before the stage existed (the golden test in the crate root); at 0 (off,
//! muted) it writes zeros.
//!
//! **Next: the send matrix** (API.md §1.8a, not in v1).  Per mix, per input: a send gain,
//! pan and mute, summed, then this master.  It belongs in [`Router`](crate::input::Router)'s
//! two read paths, where the route copy is now: for each mix, accumulate
//! `sum += x[i] * send[m][i]` over the inputs whose send is not off into an i64 per sample
//! and side, then `sat24(sum >> 28)` and the master as here (or fold the master into the
//! sends and keep one multiply per term).  The send words go in a block like
//! [`MasterGains`] (one atomic word per send, a [`GainRamp`] per send).  Cost from the M7
//! bench (`private/switch-fast-bench`, `~/osrf_soak/bench_20261013_switch`: a standard stereo
//! mix-block encodes in 19.2k cycles, a period is 200k at 600 MHz, four stereo mixes take
//! 82 % of it at worst), **estimated, not measured**: one SMLAL plus its load per term,
//! about 2 cycles, and 32 terms per input per stereo mix-block (16 samples x 2 sides), so
//! ~64 cycles per input per mix per block, plus the ramp bookkeeping of a send that is
//! moving.  4 inputs x 4 mixes ~1k cycles a period (0.5 %); 16 x 8 ~8k (4 %); the API's
//! 64 x 8 maximum ~33k (16 %; this crate stops at 32 inputs and 4 mixes today).  A send at
//! off costs nothing if the loop skips it, so the cost follows the sends in use, not the
//! matrix size.

use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use osrf_codec::{Group, GROUP};

use crate::MAX_MIXES;

/// Tenths of a dB, as the control crate stores them.
pub type Db10 = i16;
/// The bottom of the range, which means off (silence).
pub const DB_OFF: Db10 = -900;
/// The top of the range, +10.0 dB.
pub const GAIN_MAX: Db10 = 100;
/// Fraction bits of the linear gain.
pub const Q: u32 = 28;
/// 0 dB.
pub const UNITY: u32 = 1 << Q;
/// Length of a gain or mute ramp: 10 ms at 48 kHz.
pub const RAMP_SAMPLES: u32 = 480;

const MAX24: i32 = (1 << 23) - 1;
const MIN24: i32 = -(1 << 23);
const MUTE_BIT: u32 = 1 << 16;

/// `round(10^(r/200) * 2^28)` for r = 0..199: one 20 dB decade in 0.1 dB steps.
#[rustfmt::skip]
static DECADE: [u32; 200] = [
    268435456, 271543792, 274688121, 277868860, 281086429, 284341257, 287633773, 290964415,
    294333625, 297741847, 301189535, 304677146, 308205141, 311773988, 315384161, 319036137,
    322730402, 326467444, 330247758, 334071847, 337940217, 341853380, 345811856, 349816168,
    353866849, 357964434, 362109467, 366302497, 370544080, 374834778, 379175160, 383565801,
    388007284, 392500197, 397045135, 401642701, 406293504, 410998161, 415757295, 420571538,
    425441527, 430367908, 435351333, 440392464, 445491968, 450650522, 455868809, 461147521,
    466487358, 471889027, 477353244, 482880734, 488472230, 494128472, 499850210, 505638202,
    511493217, 517416029, 523407424, 529468197, 535599149, 541801095, 548074856, 554421264,
    560841160, 567335394, 573904828, 580550333, 587272789, 594073088, 600952130, 607910827,
    614950103, 622070890, 629274131, 636560782, 643931808, 651388187, 658930907, 666560967,
    674279380, 682087167, 689985364, 697975018, 706057188, 714232945, 722503372, 730869567,
    739332638, 747893706, 756553907, 765314389, 774176312, 783140851, 792209195, 801382545,
    810662117, 820049142, 829544864, 839150540, 848867446, 858696867, 868640109, 878698487,
    888873336, 899166004, 909577856, 920110271, 930764646, 941542392, 952444939, 963473732,
    974630232, 985915918, 997332286, 1008880850, 1020563140, 1032380704, 1044335109, 1056427940,
    1068660799, 1081035307, 1093553106, 1106215855, 1119025230, 1131982932, 1145090676, 1158350202,
    1171763265, 1185331644, 1199057137, 1212941565, 1226986766, 1241194603, 1255566959, 1270105740,
    1284812871, 1299690303, 1314740007, 1329963979, 1345364236, 1360942820, 1376701795, 1392643250,
    1408769299, 1425082079, 1441583751, 1458276505, 1475162551, 1492244128, 1509523501, 1527002959,
    1544684820, 1562571427, 1580665151, 1598968391, 1617483573, 1636213150, 1655159605, 1674325450,
    1693713225, 1713325500, 1733164874, 1753233977, 1773535470, 1794072043, 1814846418, 1835861349,
    1857119622, 1878624053, 1900377495, 1922382829, 1944642973, 1967160877, 1989939527, 2012981940,
    2036291173, 2059870313, 2083722487, 2107850856, 2132258619, 2156949010, 2181925303, 2207190807,
    2232748872, 2258602885, 2284756274, 2311212505, 2337975084, 2365047560, 2392433520, 2420136594,
    2448160455, 2476508817, 2505185438, 2534194118, 2563538703, 2593223082, 2623251190, 2653627007,
];

/// The linear gain (Q4.28) of a gain in tenths of a dB: 0 at or below [`DB_OFF`], the gain of
/// [`GAIN_MAX`] above it.
pub fn db10_to_q28(db10: Db10) -> u32 {
    if db10 <= DB_OFF {
        return 0;
    }
    let d = db10.min(GAIN_MAX) as i32;
    // -899..=100 = 200 q + r with q in -5..=0
    let (q, r) = (d.div_euclid(200), d.rem_euclid(200) as usize);
    let t = DECADE[r];
    if q == 0 {
        return t;
    }
    let div = 10u32.pow((-q) as u32);
    // t < 2.66e9 and div / 2 <= 50 000: no overflow
    (t + div / 2) / div
}

/// A gain clamped to the control range (C12).
pub const fn clamp_db10(db10: Db10) -> Db10 {
    if db10 < DB_OFF {
        DB_OFF
    } else if db10 > GAIN_MAX {
        GAIN_MAX
    } else {
        db10
    }
}

const fn pack(db10: Db10, mute: bool) -> u32 {
    (db10 as u16 as u32) | if mute { MUTE_BIT } else { 0 }
}
const fn unpack(word: u32) -> (Db10, bool) {
    (word as u16 as i16, word & MUTE_BIT != 0)
}
/// The linear gain a parameter word asks for: 0 when muted or off.
fn target_of(word: u32) -> u32 {
    match unpack(word) {
        (_, true) => 0,
        (db10, false) => db10_to_q28(db10),
    }
}

/// Every mix's master gain and mute, one atomic word each.  The setters clamp and return what
/// they stored; they may run in any task or interrupt, the feed only ever loads.
pub struct MasterGains {
    word: [AtomicU32; MAX_MIXES],
}

impl MasterGains {
    /// 0 dB, unmuted, every mix.
    pub const fn new() -> Self {
        MasterGains {
            word: [const { AtomicU32::new(pack(0, false)) }; MAX_MIXES],
        }
    }
    /// Gain and mute of mix `mix` in one store; the gain stored, `None` for no such mix.
    pub fn set(&self, mix: usize, db10: Db10, mute: bool) -> Option<Db10> {
        let w = self.word.get(mix)?;
        let db10 = clamp_db10(db10);
        w.store(pack(db10, mute), Relaxed);
        Some(db10)
    }
    /// Gain of mix `mix`, its mute left as it is; the gain stored.
    pub fn set_gain(&self, mix: usize, db10: Db10) -> Option<Db10> {
        let w = self.word.get(mix)?;
        let db10 = clamp_db10(db10);
        let _ = w.fetch_update(Relaxed, Relaxed, |old| Some(pack(db10, unpack(old).1)));
        Some(db10)
    }
    /// Mute of mix `mix`, its gain left as it is; `None` for no such mix.
    pub fn set_mute(&self, mix: usize, mute: bool) -> Option<()> {
        let w = self.word.get(mix)?;
        let _ = w.fetch_update(Relaxed, Relaxed, |old| Some(pack(unpack(old).0, mute)));
        Some(())
    }
    /// Gain and mute of mix `mix` as stored.
    pub fn get(&self, mix: usize) -> Option<(Db10, bool)> {
        Some(unpack(self.word.get(mix)?.load(Relaxed)))
    }
    /// Every mix back to 0 dB, unmuted (`mix_reset`'s master half).
    pub fn reset(&self) {
        for w in &self.word {
            w.store(pack(0, false), Relaxed);
        }
    }
    /// The raw word of mix `mix`, what [`GainRamp::follow`] takes (0 dB unmuted past the last
    /// mix).
    #[inline]
    pub fn word(&self, mix: usize) -> u32 {
        match self.word.get(mix) {
            Some(w) => w.load(Relaxed),
            None => pack(0, false),
        }
    }
}

impl Default for MasterGains {
    fn default() -> Self {
        Self::new()
    }
}

/// The master gains the rack's feed applies.
pub static MASTER: MasterGains = MasterGains::new();

/// `sat24(sat24(x) * g / 2^28)`, rounded half up.
#[inline(always)]
fn mul(x: i32, g: u32) -> i32 {
    let x = x.clamp(MIN24, MAX24) as i64;
    // |x| <= 2^23 and g < 2^30: the product fits, and so does the result before the clamp
    // (wrapping: no overflow check in a caller built with them on); g as i32, which it fits:
    // one signed multiply-accumulate, not two multiplies
    let y = (x.wrapping_mul(g as i32 as i64).wrapping_add(1 << (Q - 1)) >> Q) as i32;
    y.clamp(MIN24, MAX24)
}

/// One mix's gain as it plays: where it is, where it is going, and how fast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GainRamp {
    /// The parameter word last followed.
    word: u32,
    target: u32,
    cur: u32,
    step: i32,
    /// Samples left in the ramp; 0 = settled at `target`.
    left: u32,
}

impl GainRamp {
    /// Settled at whatever `word` asks for (start-up: no ramp from 0 dB to a stored gain).
    pub fn settled(word: u32) -> Self {
        let t = target_of(word);
        GainRamp {
            word,
            target: t,
            cur: t,
            step: 0,
            left: 0,
        }
    }
    /// The linear gain (Q4.28) the last sample got.
    pub fn gain(&self) -> u32 {
        self.cur
    }
    /// Not ramping.
    pub fn is_settled(&self) -> bool {
        self.left == 0
    }
    /// Take a parameter word; a new target starts a ramp from the current gain.
    #[inline]
    pub fn follow(&mut self, word: u32) {
        if word == self.word {
            return;
        }
        self.word = word;
        let t = target_of(word);
        if t == self.target {
            return;
        }
        self.target = t;
        // both at most the +10 dB gain, 8.5e8 < 2^31
        self.step = (t as i32).wrapping_sub(self.cur as i32) / RAMP_SAMPLES as i32;
        self.left = RAMP_SAMPLES;
    }
    /// One group of one mix, both channels at the same gain per sample.  At unity with no
    /// ramp running: two compares, inline, and the samples untouched.
    #[inline]
    pub fn apply(&mut self, l: &mut Group, r: &mut Group) {
        if self.left == 0 && self.cur == UNITY {
            return;
        }
        self.scale(l, r);
    }
    /// [`Self::apply`] when the gain is not unity or is moving.  Not `#[inline]`: built here
    /// (opt-level 3, no overflow checks) rather than in the generic feed's crate.
    #[inline(never)]
    fn scale(&mut self, l: &mut Group, r: &mut Group) {
        if self.left == 0 {
            match self.cur {
                UNITY => {}
                0 => {
                    *l = [0; GROUP];
                    *r = [0; GROUP];
                }
                g => {
                    for i in 0..GROUP {
                        l[i] = mul(l[i], g);
                        r[i] = mul(r[i], g);
                    }
                }
            }
            return;
        }
        // the gains first, then the samples: the multiplies stay single multiply-accumulates
        let mut gains = [0u32; GROUP];
        for g in gains.iter_mut() {
            if self.left > 0 {
                self.left -= 1;
                self.cur = if self.left == 0 {
                    self.target
                } else {
                    (self.cur as i32).wrapping_add(self.step) as u32
                };
            }
            *g = self.cur;
        }
        for i in 0..GROUP {
            l[i] = mul(l[i], gains[i]);
            r[i] = mul(r[i], gains[i]);
        }
    }
}

/// Error in a bench gain spec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpecError;

/// A bench spec: per mix, in mix order and comma separated, a gain in dB (`-6`, `-6.5`, `+3`;
/// tenths kept, rounded half away from zero) and/or a trailing `m` for muted; an empty entry is
/// 0 dB, unmuted.  `-6,,m,-90` = mix 0 at -6 dB, mix 1 at 0 dB, mix 2 muted, mix 3 off.
/// Gains are clamped like the API's.
pub fn parse_spec(s: &str) -> Result<[(Db10, bool); MAX_MIXES], SpecError> {
    let mut out = [(0, false); MAX_MIXES];
    for (m, e) in s.split(',').enumerate() {
        if m >= MAX_MIXES {
            return Err(SpecError);
        }
        let e = e.trim();
        let (num, mute) = match e.strip_suffix('m') {
            Some(n) => (n.trim(), true),
            None => (e, false),
        };
        out[m] = (if num.is_empty() { 0 } else { parse_db10(num)? }, mute);
    }
    Ok(out)
}

fn parse_db10(s: &str) -> Result<Db10, SpecError> {
    let (neg, s) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    let digits = |t: &str| t.bytes().all(|b| b.is_ascii_digit());
    if (int.is_empty() && frac.is_empty()) || !digits(int) || !digits(frac) || int.len() > 4 {
        return Err(SpecError);
    }
    let mut v: i32 = 0;
    for b in int.bytes() {
        v = v * 10 + (b - b'0') as i32;
    }
    let f = frac.as_bytes();
    v = v * 10 + f.first().map_or(0, |b| (b - b'0') as i32);
    if f.get(1).is_some_and(|b| *b >= b'5') {
        v += 1;
    }
    let v = if neg { -v } else { v };
    Ok(clamp_db10(v.clamp(i16::MIN as i32, i16::MAX as i32) as Db10))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn exact(db10: Db10) -> f64 {
        10f64.powf(db10 as f64 / 200.0) * UNITY as f64
    }

    #[test]
    fn gain_law_matches_ten_to_the_db_over_twenty() {
        assert_eq!(db10_to_q28(0), UNITY);
        assert_eq!(db10_to_q28(DB_OFF), 0);
        assert_eq!(db10_to_q28(-1000), 0);
        assert_eq!(db10_to_q28(GAIN_MAX), db10_to_q28(500));
        for d in (DB_OFF + 1)..=GAIN_MAX {
            let got = db10_to_q28(d) as f64;
            assert!((got - exact(d)).abs() <= 1.0, "{d}: {got} vs {}", exact(d));
        }
        // -6.0 dB = 0.5011872..
        assert_eq!(db10_to_q28(-60), 134_536_424);
        assert!(((DB_OFF + 1)..GAIN_MAX).all(|d| db10_to_q28(d) < db10_to_q28(d + 1)));
    }

    #[test]
    fn setters_clamp_and_keep_the_other_half() {
        let g = MasterGains::new();
        assert_eq!(g.get(0), Some((0, false)));
        assert_eq!(g.set(1, 400, false), Some(GAIN_MAX));
        assert_eq!(g.set(2, -2000, true), Some(DB_OFF));
        assert_eq!(g.get(2), Some((DB_OFF, true)));
        assert_eq!(g.set_gain(3, -123), Some(-123));
        g.set_mute(3, true).unwrap();
        assert_eq!(g.get(3), Some((-123, true)));
        assert_eq!(g.set_gain(3, -60), Some(-60));
        assert_eq!(g.get(3), Some((-60, true)));
        assert_eq!(g.set(MAX_MIXES, 0, false), None);
        assert_eq!(g.set_mute(MAX_MIXES, true), None);
        assert_eq!(g.word(MAX_MIXES), MasterGains::new().word(0));
        g.reset();
        assert!((0..MAX_MIXES).all(|m| g.get(m) == Some((0, false))));
    }

    /// A constant `x` on the left and `-x` on the right through `groups` groups; the left
    /// side's output.
    fn run(r: &mut GainRamp, x: i32, groups: usize) -> Vec<i32> {
        let mut out = Vec::new();
        for _ in 0..groups {
            let (mut l, mut rr) = ([x; GROUP], [-x; GROUP]);
            r.apply(&mut l, &mut rr);
            for i in 0..GROUP {
                // the same gain on both sides (the rounding is half up, so -x may land 1 off)
                assert!((l[i] + rr[i]).abs() <= 1, "{} {}", l[i], rr[i]);
            }
            out.extend_from_slice(&l);
        }
        out
    }

    #[test]
    fn unity_is_the_identity_even_out_of_range() {
        let mut r = GainRamp::settled(pack(0, false));
        let mut l = [i32::MAX, i32::MIN, 12_345_678, -7];
        let mut rr = [0, 1 << 23, -(1 << 23) - 5, 42];
        let (l0, r0) = (l, rr);
        r.apply(&mut l, &mut rr);
        assert_eq!((l, rr), (l0, r0));
        // the same word again starts nothing
        r.follow(pack(0, false));
        assert!(r.is_settled());
    }

    #[test]
    fn a_change_ramps_over_ten_ms_with_bounded_steps() {
        let x = MAX24;
        for (from, to) in [
            (0, -60),
            (-60, 0),
            (0, GAIN_MAX),
            (DB_OFF, GAIN_MAX),
            (GAIN_MAX, DB_OFF),
            (-200, -199),
            (-899, DB_OFF),
        ] {
            let mut r = GainRamp::settled(pack(from, false));
            let before = run(&mut r, x, 2);
            assert!(before.windows(2).all(|w| w[0] == w[1]));
            r.follow(pack(to, false));
            let ramp = run(&mut r, x, RAMP_SAMPLES as usize / GROUP + 4);
            // the largest step a full-scale input can take: the gain's per-sample step, the
            // last sample's snap to the target, rounding
            let (g0, g1) = (db10_to_q28(from) as i64, db10_to_q28(to) as i64);
            let per =
                ((g1 - g0).abs() / RAMP_SAMPLES as i64 + RAMP_SAMPLES as i64) as f64 / UNITY as f64;
            let bound = (per * x as f64).ceil() as i32 + 1;
            let mut all = before.clone();
            all.extend_from_slice(&ramp);
            let worst = all.windows(2).map(|w| (w[1] - w[0]).abs()).max().unwrap();
            assert!(worst <= bound, "{from}->{to}: step {worst} > {bound}");
            // at the target after exactly RAMP_SAMPLES samples, and settled there
            let end = RAMP_SAMPLES as usize;
            assert_eq!(ramp[end - 1], mul(x, db10_to_q28(to)), "{from}->{to}");
            assert!(ramp[end..].iter().all(|v| *v == ramp[end - 1]));
            assert!(r.is_settled());
            assert_eq!(r.gain(), db10_to_q28(to));
            let up = g1 > g0;
            assert!(
                ramp.windows(2)
                    .all(|w| if up { w[1] >= w[0] } else { w[1] <= w[0] }),
                "{from}->{to}"
            );
        }
        // the whole range in one ramp: no step above 1/150 of full scale (about -43.5 dBFS)
        assert!(
            (db10_to_q28(GAIN_MAX) / RAMP_SAMPLES) as i64 * MAX24 as i64 / UNITY as i64
                <= MAX24 as i64 / 150
        );
    }

    #[test]
    fn mute_ramps_to_exact_zero_and_back_to_unity_exactly() {
        let x = 3_000_000;
        let mut r = GainRamp::settled(pack(0, false));
        r.follow(pack(0, true));
        let down = run(&mut r, x, RAMP_SAMPLES as usize / GROUP + 2);
        assert!(
            down[0] < x && down[0] > x - x / 100,
            "the first sample moves by one step"
        );
        // one step: x / 480, the last sample's snap a fraction of a step more
        let bound =
            ((UNITY / RAMP_SAMPLES + RAMP_SAMPLES) as i64 * x as i64 / UNITY as i64) as i32 + 1;
        assert!(down
            .windows(2)
            .all(|w| w[1] <= w[0] && w[0] - w[1] <= bound));
        assert!(down[RAMP_SAMPLES as usize - 1..].iter().all(|v| *v == 0));
        assert_eq!(r.gain(), 0);
        // muted and settled: zeros whatever comes in
        let (mut l, mut rr) = ([i32::MAX; GROUP], [i32::MIN; GROUP]);
        r.apply(&mut l, &mut rr);
        assert_eq!((l, rr), ([0; GROUP], [0; GROUP]));
        // a gain change while muted does not unmute
        r.follow(pack(-60, true));
        assert!(r.is_settled());
        r.follow(pack(0, false));
        let up = run(&mut r, x, RAMP_SAMPLES as usize / GROUP + 2);
        assert!(up.windows(2).all(|w| w[1] >= w[0]));
        assert_eq!(r.gain(), UNITY);
        assert!(r.is_settled());
        // back at unity the stage is the identity again
        let (mut l, mut rr) = ([i32::MAX, 5, -5, i32::MIN], [1, 2, 3, 4]);
        r.apply(&mut l, &mut rr);
        assert_eq!((l, rr), ([i32::MAX, 5, -5, i32::MIN], [1, 2, 3, 4]));
    }

    #[test]
    fn a_change_mid_ramp_turns_from_where_the_gain_is() {
        let mut r = GainRamp::settled(pack(0, false));
        r.follow(pack(DB_OFF, false));
        run(&mut r, 1000, 30);
        let mid = r.gain();
        assert!(mid < UNITY && mid > 0);
        r.follow(pack(0, false));
        let out = run(&mut r, MAX24, 1);
        assert!(out[0] >= mul(MAX24, mid), "no jump back down");
        assert!(out[0] - mul(MAX24, mid) <= MAX24 / 150);
    }

    #[test]
    fn gain_saturates_at_24_bits() {
        let g = db10_to_q28(GAIN_MAX);
        assert_eq!(mul(MAX24, g), MAX24);
        assert_eq!(mul(MIN24, g), MIN24);
        assert_eq!(mul(i32::MAX, g), MAX24);
        assert_eq!(mul(i32::MIN, g), MIN24);
        assert_eq!(mul(1 << 22, g), MAX24);
        assert_eq!(
            mul(1 << 20, g),
            (((1i64 << 20) * g as i64 + (1 << 27)) >> 28) as i32
        );
        // below unity a full-scale sample scales without clipping
        let h = db10_to_q28(-60);
        assert_eq!(
            mul(MIN24, h),
            ((MIN24 as i64 * h as i64 + (1 << 27)) >> 28) as i32
        );
        let mut r = GainRamp::settled(pack(GAIN_MAX, false));
        let (mut l, mut rr) = ([MAX24, MIN24, 1 << 21, -(1 << 21)], [0; GROUP]);
        r.apply(&mut l, &mut rr);
        assert_eq!(l, [MAX24, MIN24, mul(1 << 21, g), mul(-(1 << 21), g)]);
        assert!(mul(1 << 21, g) > 6_600_000);
    }

    /// Host microbench, one stereo mix-block (4 groups, 32 samples) per state:
    /// `cargo test -p osrf-audio --release --target aarch64-apple-darwin --lib gain_cost -- --ignored --nocapture`.
    /// Host nanoseconds, not M7 cycles: the ratio between the states, nothing more.
    #[test]
    #[ignore]
    fn gain_cost() {
        use crate::{MixBlock, GROUPS_PER_BLOCK};
        use std::hint::black_box;
        use std::time::Instant;
        const N: u32 = 2_000_000;
        let block = |k: u32| {
            let mut b = MixBlock::SILENCE;
            for g in 0..GROUPS_PER_BLOCK {
                for i in 0..GROUP {
                    b.left[g][i] =
                        ((k as i32).wrapping_mul(7919) + (g * GROUP + i) as i32 * 104_729) % MAX24;
                    b.right[g][i] = -b.left[g][i];
                }
            }
            b
        };
        let states: [(&str, u32, Option<u32>); 4] = [
            ("unity, settled", pack(0, false), None),
            ("-6 dB, settled", pack(-60, false), None),
            ("muted, settled", pack(0, true), None),
            ("ramping", pack(0, false), Some(pack(-60, false))),
        ];
        for (name, from, to) in states {
            let mut r = GainRamp::settled(from);
            let mut b = block(1);
            let t0 = Instant::now();
            for k in 0..N {
                if let Some(to) = to {
                    // a new ramp every block, so every sample is a ramp sample
                    r.follow(if k % 2 == 0 { to } else { from });
                }
                for g in 0..GROUPS_PER_BLOCK {
                    let (l, rr) = (&mut b.left[g], &mut b.right[g]);
                    r.apply(l, rr);
                }
                black_box(&mut b);
            }
            let ns = t0.elapsed().as_nanos() as f64 / N as f64;
            std::println!("gain_cost {name}: {ns:.1} ns per stereo mix-block");
        }
    }

    #[test]
    fn bench_specs_parse() {
        assert_eq!(parse_spec("").unwrap(), [(0, false); MAX_MIXES]);
        assert_eq!(
            parse_spec("-6,,m,-90").unwrap()[..4],
            [(-60, false), (0, false), (0, true), (DB_OFF, false)]
        );
        assert_eq!(
            parse_spec("-6.5m, +3.04").unwrap()[..2],
            [(-65, true), (30, false)]
        );
        assert_eq!(
            parse_spec("-0.05,0.15,40,-200").unwrap()[..4],
            [(-1, false), (2, false), (GAIN_MAX, false), (DB_OFF, false)]
        );
        // one more entry than mixes (4, or 8 with the `air-2m` layouts)
        let over = ["1"; MAX_MIXES + 1].join(",");
        assert_eq!(parse_spec(&over), Err(SpecError));
        assert_eq!(parse_spec("x"), Err(SpecError));
        assert_eq!(parse_spec("-"), Err(SpecError));
        assert_eq!(parse_spec("1e3"), Err(SpecError));
    }
}
