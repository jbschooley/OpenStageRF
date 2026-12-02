// SPDX-License-Identifier: AGPL-3.0-or-later
//! A volume pot on the DAC's digital volume: the wiper's ADC readings in, the
//! [`DacLevel`](crate::DacLevel) to write out, only when it changes.
//!
//! Why the digital volume (page 0 / registers 65 and 66, mute in register 64) and not the
//! headphone analog volume (page 1 / registers 36 and 37), which this first drove: the digital
//! volume is "implemented with a soft-stepping algorithm, which only changes the actual volume
//! by 0.125 dB per input sample" (datasheet 6.3.10.2), one step per sample or per two (page 0 /
//! register 63 D1–D0, table 6-75).  The analog volume "includes soft-stepping logic" timed by
//! the same bits (6.3.10.11.2), but its steps are its table's codes -- 0.5 dB, then 0.5-0.6 dB
//! to −42 dB and up to 6 dB at the bottom (table 6-24) -- with no zero-crossing detection
//! documented, so each change is a gain step of half a dB or more in the analog signal; on the
//! bench (2026-10-17) turning the pot clicked.  The cost: the digital volume scales the
//! samples ahead of the DAC, so the analog noise floor stays where the fixed analog volume
//! puts it (the hiss at low listening levels with sensitive IEMs that the analog volume would
//! have turned down too).
//!
//! The pot (assumed linear, 3.3 V to GND, the wiper on the ADC) maps to an attenuation linear in
//! dB -- an audio taper -- over [`RANGE_TENTHS`] (the digital volume's 0 to −63.5 dB), with a
//! mute zone at the bottom of the travel and a 0 dB zone at the top.  The readings pass a
//! first-order low-pass, and the target level has hysteresis in output space: it changes only
//! once the filtered reading is more than [`HYSTERESIS`] counts past the boundary of the level
//! it holds, so a noisy wiper at rest makes no writes even when it rests on a boundary between
//! two levels; the level then moves to the target at most [`STEP_TENTHS`] a reading, so a
//! glitch is a short ramp, and mute is entered and left only through the floor (−63.5 dB).

use crate::DacLevel;

/// Full scale of the ADC reading (12 bits).
pub const ADC_MAX: u16 = 4095;
/// Below this reading (2 % of the travel): mute.
pub const MUTE_BELOW: u16 = 82;
/// At or above this reading (98 % of the travel): 0 dB.
pub const FULL_ABOVE: u16 = 4013;
/// The taper's range: from 0 dB at [`FULL_ABOVE`] down to −63.5 dB at [`MUTE_BELOW`], the
/// digital volume's whole range at and below 0 dB (table 6-77).
pub const RANGE_TENTHS: u16 = 635;
/// The attenuation grid of the taper: the digital volume's 0.5 dB step.
pub const GRID_TENTHS: u16 = 5;
/// The floor, −63.5 dB (register value 0x81, table 6-77): the level mute is entered from and
/// left to.
pub const FLOOR_TENTHS: u16 = RANGE_TENTHS;
/// The hysteresis of the target level, in ADC counts of the filtered reading (~1.6 % of the
/// travel, ~1 dB of taper): the target moves to a neighbouring level only once the filtered
/// reading is this far past the boundary between the two (and then follows it, this far
/// behind, while the knob keeps turning).  So the up and down switch points of a boundary are
/// 2 x 64 counts apart.  Sized from the bench (2026-10-17, the Teensy pack's wiper on pin 22,
/// 12 bits, 32 hardware averages): the knob at rest read 3147..3303 over 15 minutes (45
/// readings, one a 20 s log line), a standard deviation of ~34 counts; through the filter
/// (~0.38 of that if the noise is white, ~13 counts) 128 counts is ~10 of it.  The 24-count
/// band on the position it replaced was ~2 of it: ~3 writes a second at rest.
pub const HYSTERESIS: u16 = 64;
/// The low-pass: each reading moves the filter 1 / 2^`FILTER_SHIFT` of the way (a time constant
/// of ~4 readings).
pub const FILTER_SHIFT: u32 = 2;
/// The most the level moves a reading (6 dB): at 50 readings a second, the whole 63.5 dB in
/// 0.22 s; the chip then soft-steps each write (6 dB in 48 samples, or 96 at one step per two).
pub const STEP_TENTHS: u16 = 60;

/// A level on the way to the register: an attenuation in tenths of a dB, or mute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Atten(u16),
    Mute,
}

impl Level {
    /// The register setting: the attenuation in the digital volume's 0.5 dB steps, or mute.
    pub fn dac(self) -> DacLevel {
        match self {
            Level::Atten(t) => DacLevel::HalfDb(-((t.min(FLOOR_TENTHS) / GRID_TENTHS) as i8)),
            Level::Mute => DacLevel::Mute,
        }
    }
}

/// The taper: a pot reading (0..=[`ADC_MAX`]) to its target level, linear in dB over
/// [`RANGE_TENTHS`] on a [`GRID_TENTHS`] grid.
pub fn taper(pos: u16) -> Level {
    if pos < MUTE_BELOW {
        return Level::Mute;
    }
    if pos >= FULL_ABOVE {
        return Level::Atten(0);
    }
    let span = (FULL_ABOVE - MUTE_BELOW) as u32;
    let from_top = (FULL_ABOVE - pos) as u32;
    let steps = RANGE_TENTHS as u32 / GRID_TENTHS as u32;
    // rounded to the nearest grid step
    let k = (from_top * steps * 2 + span) / (span * 2);
    Level::Atten((k * GRID_TENTHS as u32) as u16)
}

/// One step of the ramp from `now` toward `target`: at most [`STEP_TENTHS`], and mute only
/// from (and back to) [`FLOOR_TENTHS`].
pub fn ramp(now: Level, target: Level) -> Level {
    let toward = |n: u16, t: u16| {
        if t > n {
            n + (t - n).min(STEP_TENTHS)
        } else {
            n - (n - t).min(STEP_TENTHS)
        }
    };
    match (now, target) {
        (Level::Mute, Level::Mute) => Level::Mute,
        (Level::Mute, Level::Atten(_)) => Level::Atten(FLOOR_TENTHS),
        (Level::Atten(n), Level::Mute) if n >= FLOOR_TENTHS => Level::Mute,
        (Level::Atten(n), Level::Mute) => Level::Atten(toward(n, FLOOR_TENTHS)),
        (Level::Atten(n), Level::Atten(t)) => Level::Atten(toward(n, t)),
    }
}

/// Loudness order of the levels: mute lowest, then attenuations from the most.
fn louder(a: Level, b: Level) -> bool {
    match (a, b) {
        (Level::Mute, _) => false,
        (Level::Atten(_), Level::Mute) => true,
        (Level::Atten(x), Level::Atten(y)) => x < y,
    }
}

/// The pot's state: the filter, the held target, the ramp and the last setting written.
#[derive(Clone, Copy, Debug)]
pub struct PotVolume {
    /// The low-passed reading, in 1/16 counts.
    filt: i32,
    /// The target level, held with [`HYSTERESIS`].
    target: Level,
    now: Level,
    written: DacLevel,
}

impl PotVolume {
    /// Start from a first reading, taken before the codec is set up: the level is the pot's at
    /// once (no ramp), and [`Self::initial`] is the volume to set the codec up with.
    pub fn new(raw: u16) -> Self {
        let raw = raw.min(ADC_MAX);
        let now = taper(raw);
        let written = match now {
            Level::Mute => Level::Atten(FLOOR_TENTHS).dac(),
            l => l.dac(),
        };
        PotVolume { filt: (raw as i32) << 4, target: now, now, written }
    }

    /// The DAC volume to set the codec up with (`Config::dac_volume_half_db`), in 0.5 dB steps:
    /// the pot's level, or the floor (−127, −63.5 dB) if the pot is in its mute zone (the first
    /// [`Self::update`] then mutes).
    pub fn initial(&self) -> i8 {
        match self.written {
            DacLevel::HalfDb(h) => h,
            DacLevel::Mute => -127,
        }
    }

    /// One reading: the setting to write if it changed.
    pub fn update(&mut self, raw: u16) -> Option<DacLevel> {
        let raw = raw.min(ADC_MAX) as i32;
        self.filt += ((raw << 4) - self.filt) >> FILTER_SHIFT;
        let f = ((self.filt + 8) >> 4).clamp(0, ADC_MAX as i32) as u16;
        // the levels the reading is in with the hysteresis taken off toward each end: the held
        // target stays while it lies between them (the taper rises with the reading)
        let up = taper(f.saturating_sub(HYSTERESIS));
        let down = taper((f + HYSTERESIS).min(ADC_MAX));
        if louder(up, self.target) {
            self.target = up;
        } else if louder(self.target, down) {
            self.target = down;
        }
        self.now = ramp(self.now, self.target);
        let d = self.now.dac();
        (d != self.written).then(|| {
            self.written = d;
            d
        })
    }

    /// The filtered reading, in ADC counts.
    pub fn position(&self) -> u16 {
        ((self.filt + 8) >> 4).clamp(0, ADC_MAX as i32) as u16
    }
    /// The target level (the taper of the filtered reading, held with [`HYSTERESIS`]).
    pub fn target(&self) -> Level {
        self.target
    }
    /// The level the ramp is at.
    pub fn level(&self) -> Level {
        self.now
    }
    /// The setting last returned (or the initial one).
    pub fn written(&self) -> DacLevel {
        self.written
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{vec, vec::Vec};

    /// A setting's attenuation in tenths of a dB, or `None` for mute.
    fn atten(d: DacLevel) -> Option<u16> {
        match d {
            DacLevel::HalfDb(h) => Some((-(h as i16)) as u16 * GRID_TENTHS),
            DacLevel::Mute => None,
        }
    }
    /// A setting's step below 0 dB (0..=127), panicking on mute.
    fn step(d: DacLevel) -> u8 {
        match d {
            DacLevel::HalfDb(h) => (-(h as i16)) as u8,
            DacLevel::Mute => panic!("mute"),
        }
    }

    /// A small deterministic noise source (an LCG): −a..=a counts.
    struct Noise(u32);
    impl Noise {
        fn next(&mut self, a: i32) -> i32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((self.0 >> 8) % (2 * a as u32 + 1)) as i32 - a
        }
    }
    fn noisy(pos: i32, n: &mut Noise, a: i32) -> u16 {
        (pos + n.next(a)).clamp(0, ADC_MAX as i32) as u16
    }

    #[test]
    fn taper_ends_and_zones() {
        assert_eq!(taper(0), Level::Mute);
        assert_eq!(taper(MUTE_BELOW - 1), Level::Mute);
        assert_eq!(taper(MUTE_BELOW), Level::Atten(RANGE_TENTHS));
        assert_eq!(taper(FULL_ABOVE), Level::Atten(0));
        assert_eq!(taper(ADC_MAX), Level::Atten(0));
        assert_eq!(taper(FULL_ABOVE - 1), Level::Atten(0)); // rounds to the top grid step
    }

    #[test]
    fn taper_is_linear_in_db_on_the_half_db_grid() {
        let mut last = RANGE_TENTHS;
        for pos in MUTE_BELOW..=ADC_MAX {
            let Level::Atten(t) = taper(pos) else { panic!("mute above the zone at {pos}") };
            assert_eq!(t % GRID_TENTHS, 0);
            assert!(t <= last, "attenuation rises with the pot at {pos}");
            last = t;
        }
        // the middle of the taper's travel is the middle of its range (−31.75 dB: −32 on the grid)
        let mid = (MUTE_BELOW + FULL_ABOVE) / 2;
        assert_eq!(taper(mid), Level::Atten(320));
        // a quarter of the travel down from the top is a quarter of the range (−15.9 dB: −16)
        let q = FULL_ABOVE - (FULL_ABOVE - MUTE_BELOW) / 4;
        assert_eq!(taper(q), Level::Atten(160));
    }

    #[test]
    fn levels_map_to_the_digital_volume() {
        assert_eq!(Level::Atten(0).dac(), DacLevel::HalfDb(0));
        assert_eq!(Level::Atten(175).dac(), DacLevel::HalfDb(-35));
        assert_eq!(Level::Atten(320).dac(), DacLevel::HalfDb(-64));
        assert_eq!(Level::Atten(FLOOR_TENTHS).dac(), DacLevel::HalfDb(-127));
        assert_eq!(Level::Atten(FLOOR_TENTHS).dac().volume_reg(), 0x81); // −63.5 dB (table 6-77)
        assert_eq!(Level::Mute.dac(), DacLevel::Mute);
        // every level the taper or the ramp reaches is on the register's grid
        for t in (0..=FLOOR_TENTHS).step_by(GRID_TENTHS as usize) {
            assert_eq!(atten(Level::Atten(t).dac()), Some(t));
        }
    }

    #[test]
    fn a_noisy_pot_at_rest_writes_nothing() {
        for &pos in &[0, 60, 120, 900, 2048, 3000, 4000, 4060, 4095] {
            let mut n = Noise(pos as u32 + 1);
            let mut p = PotVolume::new(pos as u16);
            let mut writes = 0;
            // ±20 counts of uniform noise, 10 minutes at 50 readings a second (the bench's is
            // larger: the tests on the bench case below); the first second may settle the mute
            // from the floor
            for i in 0..30_000 {
                if p.update(noisy(pos, &mut n, 20)).is_some() && i >= 50 {
                    writes += 1;
                }
            }
            assert_eq!(writes, 0, "writes at rest at {pos}");
        }
    }

    #[test]
    fn a_slow_turn_moves_in_small_monotonic_steps() {
        let mut n = Noise(7);
        let mut p = PotVolume::new(0);
        assert_eq!(p.initial(), -127);
        assert_eq!(p.update(0), Some(DacLevel::Mute));
        let mut out = vec![];
        // bottom to top in 10 s with ±8 counts of noise, then held at the top for a second
        for i in 0..=550 {
            let pos = (i * ADC_MAX as i32 / 500).min(ADC_MAX as i32);
            if let Some(d) = p.update(noisy(pos, &mut n, 8)) {
                out.push(d);
            }
        }
        assert_eq!(*out.last().unwrap(), DacLevel::HalfDb(0));
        // out of mute through the floor, then only up, by at most 1 dB a write
        assert_eq!(out[0], DacLevel::HalfDb(-127));
        let a: Vec<u8> = out.iter().map(|&d| step(d)).collect();
        for w in a.windows(2) {
            assert!(w[1] < w[0], "not monotonic: {w:?}");
            assert!(w[0] - w[1] <= 2, "a step of {} half-dB on a slow turn", w[0] - w[1]);
        }
        // a write each 0.5-1 dB, not one per reading
        assert!(out.len() <= 130, "{} writes", out.len());
    }

    #[test]
    fn a_fast_turn_is_ramped_and_mutes_only_from_the_floor() {
        let mut p = PotVolume::new(ADC_MAX);
        assert_eq!(p.initial(), 0);
        let mut out = vec![];
        for _ in 0..50 {
            if let Some(d) = p.update(0) {
                out.push(d);
            }
        }
        assert_eq!(*out.last().unwrap(), DacLevel::Mute);
        assert_eq!(out[out.len() - 2], DacLevel::HalfDb(-127));
        let a: Vec<u16> = out[..out.len() - 1].iter().map(|&d| atten(d).unwrap()).collect();
        let mut prev = 0;
        for &t in &a {
            assert!(t - prev <= STEP_TENTHS, "a jump of {} tenths", t - prev);
            prev = t;
        }
        // the filter's lag plus 63.5 dB at 6 dB a reading, then mute
        assert!(out.len() <= 20, "{} writes", out.len());
        // and back up: through the floor first
        let first = (0..50).find_map(|_| p.update(ADC_MAX)).unwrap();
        assert_eq!(first, DacLevel::HalfDb(-127));
    }

    #[test]
    fn a_pot_started_in_the_mute_zone_sets_up_at_the_floor_then_mutes() {
        let mut p = PotVolume::new(10);
        assert_eq!(p.initial(), -127);
        assert_eq!(p.written(), DacLevel::HalfDb(-127));
        assert_eq!(p.update(10), Some(DacLevel::Mute));
        assert_eq!(p.update(10), None);
        let p = PotVolume::new((MUTE_BELOW + FULL_ABOVE) / 2);
        assert_eq!(p.initial(), -64);
        assert_eq!(p.level(), Level::Atten(320));
    }

    /// Gaussian noise (Irwin-Hall: 12 uniforms) of standard deviation `sigma` counts.
    struct Gauss(u64);
    impl Gauss {
        fn next(&mut self, sigma: f64) -> f64 {
            let mut s = 0.0;
            for _ in 0..12 {
                self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                s += (self.0 >> 11) as f64 / (1u64 << 53) as f64;
            }
            (s - 6.0) * sigma
        }
    }
    fn gauss_reading(pos: f64, g: &mut Gauss, sigma: f64) -> u16 {
        (pos + g.next(sigma)).round().clamp(0.0, ADC_MAX as f64) as u16
    }

    /// The bench's noise (2026-10-17, the Teensy pack, the knob at rest): readings 3147..3303,
    /// a standard deviation of ~34 counts.
    const BENCH_SIGMA: f64 = 34.0;
    /// The bench knob's mean (oriented) reading (then −12 dB on the analog volume's taper).
    const BENCH_POS: f64 = 3235.0;

    /// The update the hysteresis replaced (hysteresis of 24 counts on the filtered position,
    /// the level its taper), on this taper: writes at rest under the bench's noise, as the
    /// board did.
    struct OldPot {
        filt: i32,
        accepted: u16,
        now: Level,
        written: DacLevel,
    }
    impl OldPot {
        fn new(raw: u16) -> Self {
            let now = taper(raw);
            OldPot { filt: (raw as i32) << 4, accepted: raw, now, written: now.dac() }
        }
        fn update(&mut self, raw: u16) -> bool {
            self.filt += (((raw as i32) << 4) - self.filt) >> FILTER_SHIFT;
            let f = ((self.filt + 8) >> 4).clamp(0, ADC_MAX as i32) as u16;
            if f.abs_diff(self.accepted) > 24 {
                self.accepted = f;
            }
            self.now = ramp(self.now, taper(self.accepted));
            let d = self.now.dac();
            let w = d != self.written;
            self.written = d;
            w
        }
    }

    /// The start-up reading: the mean of [`START_READINGS`], as the pack takes it.
    const START_READINGS: u32 = 16;
    fn start_reading(pos: f64, g: &mut Gauss, sigma: f64) -> u16 {
        let sum: u32 = (0..START_READINGS).map(|_| gauss_reading(pos, g, sigma) as u32).sum();
        ((sum + START_READINGS / 2) / START_READINGS) as u16
    }

    /// Writes in `secs` seconds of 50 Hz readings at rest at `pos`, after a first second, by
    /// this update and the old one.
    fn rest_writes(pos: f64, sigma: f64, secs: u32, seed: u64) -> (u32, u32) {
        let mut g = Gauss(seed);
        let first = start_reading(pos, &mut g, sigma);
        let (mut new, mut old) = (PotVolume::new(first), OldPot::new(first));
        let (mut nw, mut ow) = (0, 0);
        for i in 0..50 * (secs + 1) {
            let r = gauss_reading(pos, &mut g, sigma);
            let (n, o) = (new.update(r).is_some(), old.update(r));
            if i >= 50 {
                nw += n as u32;
                ow += o as u32;
            }
        }
        (nw, ow)
    }

    /// The readings at which the taper changes level (grid boundaries, and the mute and 0 dB
    /// zones' edges).
    fn boundaries() -> Vec<u16> {
        (1..=ADC_MAX).filter(|&p| taper(p) != taper(p - 1)).collect()
    }
    fn nearest_boundary(pos: f64) -> u16 {
        *boundaries().iter().min_by_key(|&&p| (p as f64 - pos).abs() as u32).unwrap()
    }

    #[test]
    fn the_bench_case_dithered_the_old_update_and_not_this_one() {
        // the bench knob, and the nearest level boundary to it
        let b = nearest_boundary(BENCH_POS);
        for &pos in &[BENCH_POS, b as f64, b as f64 - 0.5] {
            let (new, old) = rest_writes(pos, BENCH_SIGMA, 60, 17);
            // the board: ~3.3 writes a second
            assert!(old >= 60, "the old update wrote only {old} times in 60 s at {pos}");
            assert_eq!(new, 0, "{new} writes in 60 s at rest at {pos} (the old update: {old})");
        }
    }

    #[test]
    fn no_writes_at_rest_on_any_boundary_under_the_bench_noise() {
        for (i, &b) in boundaries().iter().enumerate() {
            for &pos in &[b as f64 - 0.5, b as f64 + 0.5] {
                let (new, _) = rest_writes(pos, BENCH_SIGMA, 60, 1000 + i as u64);
                assert_eq!(new, 0, "{new} writes in 60 s at rest at {pos}");
            }
        }
    }

    #[test]
    fn no_writes_at_rest_for_an_hour_at_the_bench_knob() {
        let b = nearest_boundary(BENCH_POS);
        for &pos in &[BENCH_POS, b as f64] {
            let (new, _) = rest_writes(pos, BENCH_SIGMA, 3600, 99);
            assert_eq!(new, 0, "{new} writes in an hour at rest at {pos}");
        }
    }

    /// A sweep at `counts_per_reading` from `from` to `to` under the bench's noise, then held
    /// for a second: the writes, and the worst lag in readings of a written level behind the
    /// first reading at which the knob's own (noise-free) taper reached it, while the knob turns
    /// (once it stops, the level stays within the hysteresis of the knob's).
    fn sweep(from: f64, to: f64, counts_per_reading: f64, seed: u64, old: bool) -> (Vec<DacLevel>, usize) {
        let mut g = Gauss(seed);
        let n = ((to - from).abs() / counts_per_reading).ceil() as usize;
        let at = |i: usize| from + (to - from) * (i.min(n) as f64 / n as f64);
        let mut new = PotVolume::new(at(0) as u16);
        let mut oldp = OldPot::new(at(0) as u16);
        let (mut out, mut lag) = (vec![], 0usize);
        // the first reading at which the knob's taper reached each level, by step below 0 dB
        let mut reached: Vec<Option<usize>> = vec![None; 128];
        for i in 0..n + 50 {
            if let DacLevel::HalfDb(_) = taper(at(i).round() as u16).dac() {
                reached[step(taper(at(i).round() as u16).dac()) as usize].get_or_insert(i);
            }
            let r = gauss_reading(at(i), &mut g, BENCH_SIGMA);
            let w = if old {
                oldp.update(r).then_some(oldp.written)
            } else {
                new.update(r)
            };
            if let Some(d) = w {
                out.push(d);
                if let DacLevel::HalfDb(_) = d {
                    if let Some(t) = reached[step(d) as usize] {
                        if i <= n {
                            lag = lag.max(i - t);
                        }
                    }
                }
            }
        }
        (out, lag)
    }

    #[test]
    fn a_turn_under_the_bench_noise_tracks_without_dither() {
        // −2 dB to −50 dB and back, a third of the travel to all of it in a second down to ten
        let (hi, lo) = (3880.0, 940.0);
        for &(cpr, max_added) in &[(160.0, 1), (82.0, 1), (41.0, 2), (16.0, 4), (8.0, 8)] {
            for &(a, b) in &[(hi, lo), (lo, hi)] {
                let (out, lag) = sweep(a, b, cpr, cpr as u64, false);
                let (_, old_lag) = sweep(a, b, cpr, cpr as u64, true);
                let steps: Vec<u8> = out.iter().map(|&d| step(d)).collect();
                // one way only: no dither on the way, nor once held
                let down = a > b;
                for w in steps.windows(2) {
                    assert!(if down { w[1] > w[0] } else { w[1] < w[0] }, "not monotonic at {cpr}: {w:?}");
                }
                // it gets there: within the hysteresis of the knob's level
                let e = step(taper(b as u16).dac());
                let last = *steps.last().unwrap();
                assert!(last.abs_diff(e) <= 3, "ended {last} half-dB down, the knob's is {e} ({cpr} counts a reading)");
                // the lag the hysteresis adds over the old update's, in 20 ms readings
                assert!(lag <= old_lag + max_added, "lag {lag} readings, the old update's {old_lag}, at {cpr} counts a reading");
                if cpr <= 41.0 {
                    for w in steps.windows(2) {
                        assert!(w[0].abs_diff(w[1]) <= 2, "a step of {w:?} at {cpr} counts a reading");
                    }
                }
            }
        }
    }
}
