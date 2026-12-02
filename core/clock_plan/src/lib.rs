// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]

//! Channel plan against the boards' own clocks.
//!
//! A square-wave clock on a board wire puts lines at every integer multiple of its frequency;
//! the edges decide how far up they reach.  Near the rack Teensy 4.1 the xG28 sweep of
//! 2026-10-14 saw weak lines (~7 dB over the floor) at 466.944, 470.016 and 479.232 MHz that
//! came with SAI1's clocks and went with a reset: the 152nd, 153rd and 156th harmonics of
//! BCLK = 3.072 MHz (152 and 156 are also MCLK = 12.288 MHz harmonics).  The bench channel,
//! 470.000 MHz, is 16 kHz from one of them.
//!
//! This crate answers, for a carrier centre and its occupied band: which harmonic of which
//! clock is nearest, whether any falls inside the band plus a guard, and the nearest centre
//! that is clear.  The boards' clocks are data ([`teensy41`], [`pico2`], [`si4463`]): only
//! clocks that reach a pin or a board wire, each with its source.  A harmonic is a range, not
//! a point: [`Clock::tol_ppm`] spreads the n-th harmonic by n·f·tol (a trimmed audio clock
//! moves, a crystal is only so accurate).
//!
//! Left out on purpose (a family whose spacing is narrower than the band always has a member
//! in it, so a plan cannot avoid it, and a check that always fires says nothing):
//! * LRCLK (48 kHz) and the 32.768 kHz RTC crystal: a line every 48 / 32.8 kHz, n ~ 10^4 at
//!   470 MHz, so each line is ~36 dB (48 kHz) under BCLK's at the same edges (1/n).
//! * The radios' own data clock (the Si4463's GPIO DCLK, ~1 MHz in direct mode): spaced under
//!   the 1.3 MHz carrier; the radio drives it, so its drive strength is the radio's setting.
//! * Bursty buses (radio SPI at 4 MHz, I2C at 100 kHz, the Teensy's FlexSPI flash clock with
//!   the code in ITCM): they toggle in short bursts, not as a standing line.
//! * Clocks that stay inside the chip (the i.MX RT1062's 600 MHz core and AHB, 150 MHz IPG,
//!   PLL4 at 688 MHz; the RP2350's 200 MHz system clock): no pin carries them.  Supply-current
//!   noise at those rates is real but is not a pin's harmonic series; not modelled.

/// One clock that reaches a pin or a board wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    pub name: &'static str,
    pub hz: u64,
    /// How far (ppm) the clock may sit from `hz`: crystal tolerance, trim range.
    pub tol_ppm: u32,
}

impl Clock {
    pub const fn new(name: &'static str, hz: u64, tol_ppm: u32) -> Self {
        Clock { name, hz, tol_ppm }
    }
    /// The n-th harmonic's nominal frequency and how far it may move (Hz).
    pub const fn harmonic(&self, n: u64) -> (u64, u64) {
        let h = self.hz * n;
        (h, h / 1_000_000 * self.tol_ppm as u64 + (h % 1_000_000) * self.tol_ppm as u64 / 1_000_000)
    }
}

/// A carrier: centre, occupied (declared) width, and a guard on each side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Band {
    pub centre_hz: u64,
    pub width_hz: u64,
    pub guard_hz: u64,
}

/// The guard [`Band::new`] uses: 100 kHz each side of the declared band.  A choice, not a
/// measurement: room for the receiver's channel filter skirt and for a line the bench reads
/// one sweep bin (100 kHz) wide.
pub const DEFAULT_GUARD_HZ: u64 = 100_000;

impl Band {
    pub const fn new(centre_hz: u64, width_hz: u64) -> Self {
        Band { centre_hz, width_hz, guard_hz: DEFAULT_GUARD_HZ }
    }
    pub const fn with_guard(self, guard_hz: u64) -> Self {
        Band { guard_hz, ..self }
    }
    /// Lowest and highest frequency that counts (band plus guard).
    pub const fn span(&self) -> (u64, u64) {
        let half = self.width_hz / 2 + self.guard_hz;
        (self.centre_hz.saturating_sub(half), self.centre_hz + half)
    }
}

/// One harmonic of one clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Harmonic {
    /// Index into the clock list passed in.
    pub clock: usize,
    pub n: u64,
    pub hz: u64,
    /// How far the harmonic may move either way (n·f·tol).
    pub spread_hz: u64,
    /// `hz` minus the band's centre.
    pub offset_hz: i64,
}

/// The harmonic (over every clock) whose nominal frequency is nearest the centre; `None` for
/// an empty list.  Ties go to the earlier clock.
pub fn nearest(centre_hz: u64, clocks: &[Clock]) -> Option<Harmonic> {
    let mut best: Option<Harmonic> = None;
    for (i, c) in clocks.iter().enumerate() {
        if c.hz == 0 {
            continue;
        }
        let lo = (centre_hz / c.hz).max(1);
        for n in [lo, lo + 1] {
            let (h, s) = c.harmonic(n);
            let off = h as i64 - centre_hz as i64;
            if best.is_none_or(|b| off.unsigned_abs() < b.offset_hz.unsigned_abs()) {
                best = Some(Harmonic { clock: i, n, hz: h, spread_hz: s, offset_hz: off });
            }
        }
    }
    best
}

/// Every harmonic whose range (nominal ± spread) touches the band plus guard, clock by clock
/// and in rising order within a clock.
pub fn hits(band: Band, clocks: &[Clock]) -> Hits<'_> {
    Hits { band, clocks, clock: 0, n: 0 }
}

pub struct Hits<'a> {
    band: Band,
    clocks: &'a [Clock],
    clock: usize,
    /// The next harmonic to try for `clock` (0: not started).
    n: u64,
}

impl Iterator for Hits<'_> {
    type Item = Harmonic;
    fn next(&mut self) -> Option<Harmonic> {
        let (lo, hi) = self.band.span();
        while let Some(c) = self.clocks.get(self.clock) {
            if c.hz == 0 {
                self.clock += 1;
                continue;
            }
            if self.n == 0 {
                // the first n whose upper reach can touch `lo`: n·f·(1 + tol) >= lo
                let top = c.hz + c.hz * c.tol_ppm as u64 / 1_000_000 + 1;
                self.n = (lo / top).max(1);
            }
            let (h, s) = c.harmonic(self.n);
            if h.saturating_sub(s) > hi {
                self.clock += 1;
                self.n = 0;
                continue;
            }
            let n = self.n;
            self.n += 1;
            if h + s >= lo {
                return Some(Harmonic {
                    clock: self.clock,
                    n,
                    hz: h,
                    spread_hz: s,
                    offset_hz: h as i64 - self.band.centre_hz as i64,
                });
            }
        }
        None
    }
}

/// No harmonic of any clock touches the band plus guard.
pub fn is_clean(band: Band, clocks: &[Clock]) -> bool {
    hits(band, clocks).next().is_none()
}

/// The lowest frequency a suggested carrier may reach, edge included: the product's band starts
/// at 470.000 MHz (TV band, 47 CFR 74.861 / 15.236), and nothing below it is ours to use.
pub const BAND_FLOOR_HZ: u64 = 470_000_000;

/// The clean centre nearest `band.centre_hz` on the grid `band.centre_hz + k·step_hz` whose
/// whole occupied band (without the guard) stays inside `lo_hz..=hi_hz`; `None` if there is
/// none.  Of two at the same distance the lower one.  The window's floor is never below
/// [`BAND_FLOOR_HZ`]: no suggestion has its lower edge (centre minus half the width) under
/// 470.000 MHz, whatever `lo_hz` asks for.
pub fn clean_centre(band: Band, clocks: &[Clock], lo_hz: u64, hi_hz: u64, step_hz: u64) -> Option<u64> {
    if step_hz == 0 {
        return None;
    }
    let lo_hz = lo_hz.max(BAND_FLOOR_HZ);
    let half = band.width_hz / 2;
    let fits = |c: u64| c >= lo_hz + half && c + half <= hi_hz;
    let clean = |c: u64| is_clean(Band { centre_hz: c, ..band }, clocks);
    let reach = (hi_hz - lo_hz.min(hi_hz)) / step_hz + 1;
    for k in 0..=reach {
        let d = k * step_hz;
        let down = band.centre_hz.checked_sub(d).filter(|&c| fits(c) && clean(c));
        if down.is_some() {
            return down;
        }
        let up = band.centre_hz + d;
        if fits(up) && clean(up) {
            return Some(up);
        }
    }
    None
}

/// Si4463 module (Ashining AS10-M4463D on the bench, `profiles/teensy41_audio_app` `SI4463_XO_HZ`).
pub mod si4463 {
    use super::Clock;
    /// The radio module's 30 MHz crystal (its pins and the module's traces carry it).
    /// Tolerance assumed (50 ppm), not from the module's data.
    pub const XO: Clock = Clock::new("Si4463 30 MHz XO", 30_000_000, 50);
}

/// Teensy 4.1 (i.MX RT1062), the audio rack and pack (`profiles/teensy41_audio_app`).
pub mod teensy41 {
    use super::Clock;
    /// The 24 MHz crystal on XTALI/XTALO (i.MX RT1060 data sheet IMXRT1060CEC rev 0.1, table 3
    /// "Special signal considerations": "A 24.0 MHz crystal should be connected between XTALI
    /// and XTALO").  Tolerance assumed (50 ppm).
    pub const XTAL: Clock = Clock::new("24 MHz crystal", 24_000_000, 50);
    /// USB high speed, 480 Mb/s on D+/D- (imxrt-log's `BusAdapter` defaults to high speed;
    /// USB 2.0 §7.1.11: HS data rate ±500 ppm).  Only while the host link is up; the 480 MHz
    /// multiples coincide with the crystal's (20 × 24 MHz) anyway.
    pub const USB_HS: Clock = Clock::new("USB HS 480 Mb/s", 480_000_000, 500);
    /// SAI1 MCLK on pin 23: PLL4 688.128 MHz / 56 = 12.288 MHz (`sai_in.rs`).  Tolerance: the
    /// crystal plus the DAC/air trim (the pack's fit holds up to 60 ppm, `runtime/audio`
    /// `OFFSET_MAX_PPM`): 100 ppm.
    pub const SAI_MCLK: Clock = Clock::new("SAI1 MCLK 12.288 MHz", 12_288_000, 100);
    /// SAI1 BCLK on pin 21: MCLK / 4 = 64 fs = 3.072 MHz (`sai_in.rs` RCR2 DIV 1; on a rack
    /// with the codec as master, the SGTL5000's BCLK from the same MCLK at the same rate).
    pub const SAI_BCLK: Clock = Clock::new("SAI1 BCLK 3.072 MHz", 3_072_000, 100);
    /// The ENET 50 MHz RMII reference clock out of GPIO_B1_10 to the DP83825I
    /// (`boards/teensy41/src/bin/enet_linkdown.rs`, after PJRC's teensy41_ethernet).  Not in
    /// any audio image (none enables ENET); listed for a build that does.
    pub const ENET_REF: Clock = Clock::new("ENET ref 50 MHz", 50_000_000, 50);
    /// An image with SAI1 running (every rack input but `tone`, every pack).
    pub const AUDIO: &[Clock] = &[SAI_BCLK, SAI_MCLK, XTAL, USB_HS, super::si4463::XO];
    /// A rack with `input = "tone"`: SAI1 never starts.
    pub const NO_SAI: &[Clock] = &[XTAL, USB_HS, super::si4463::XO];
}

/// Raspberry Pi Pico 2 (RP2350), `profiles/pico2_audio_app`.
pub mod pico2 {
    use super::Clock;
    /// The 12 MHz crystal (Pico 2 board).  Tolerance assumed (50 ppm).
    pub const XOSC: Clock = Clock::new("12 MHz crystal", 12_000_000, 50);
    /// Codec MCLK on GPIO 21: PLL_SYS 200 MHz / 16 = 12.5 MHz (`boards/pico2` `MCLK_DIV`),
    /// trimmed through the fractional divider (`set_mclk_trim_ppm`): 100 ppm.
    pub const MCLK: Clock = Clock::new("codec MCLK 12.5 MHz", 12_500_000, 100);
    /// I2S BCLK, 64 fs at 48 kHz (`boards/pico2/src/audio.rs`: two 32-bit slots a frame).
    pub const BCLK: Clock = Clock::new("I2S BCLK 3.072 MHz", 3_072_000, 100);
    /// QSPI flash SCK: 200 MHz / `FLASH_CLKDIV` 2 = 100 MHz, toggling at every XIP cache miss
    /// (frequent: the pack misses hundreds of times a block).
    pub const QSPI_SCK: Clock = Clock::new("QSPI SCK 100 MHz", 100_000_000, 50);
    pub const AUDIO: &[Clock] = &[BCLK, MCLK, XOSC, QSPI_SCK, super::si4463::XO];
}

#[cfg(test)]
mod tests {
    use super::*;

    const MHZ: u64 = 1_000_000;

    #[test]
    fn bench_channel_hits_bclk_153() {
        let band = Band::new(470 * MHZ, 1_300_000);
        let n = nearest(band.centre_hz, teensy41::AUDIO).unwrap();
        assert_eq!(teensy41::AUDIO[n.clock], teensy41::SAI_BCLK);
        assert_eq!((n.n, n.hz, n.offset_hz), (153, 470_016_000, 16_000));
        let h: [Option<Harmonic>; 2] = {
            let mut it = hits(band, teensy41::AUDIO);
            [it.next(), it.next()]
        };
        let first = h[0].unwrap();
        assert_eq!((first.clock, first.n, first.hz), (0, 153, 470_016_000));
        assert!(h[1].is_none(), "only BCLK 153 is within 470.0 +- 0.75 MHz");
        assert!(!is_clean(band, teensy41::AUDIO));
    }

    #[test]
    fn spread_is_n_times_tolerance() {
        let (h, s) = teensy41::SAI_BCLK.harmonic(153);
        assert_eq!(h, 470_016_000);
        assert_eq!(s, 47_001); // 470.016 MHz x 100 ppm, rounded down
    }

    #[test]
    fn measured_lines_are_harmonics() {
        // 466.944 (BCLK 152 = MCLK 38) and 479.232 (BCLK 156 = MCLK 39), as seen 2026-10-14
        for (f, bclk_n, mclk_n) in [(466_944_000u64, 152, Some(38)), (479_232_000, 156, Some(39)), (470_016_000, 153, None)] {
            let band = Band::new(f, 0).with_guard(0);
            let found: [Option<Harmonic>; 3] = {
                let mut it = hits(band, teensy41::AUDIO);
                [it.next(), it.next(), it.next()]
            };
            assert_eq!(found[0].map(|h| (h.clock, h.n)), Some((0, bclk_n)));
            assert_eq!(found[1].map(|h| (h.clock, h.n)), mclk_n.map(|n| (1, n)));
        }
    }

    #[test]
    fn clean_centre_near_470() {
        let band = Band::new(470 * MHZ, 1_300_000);
        let c = clean_centre(band, teensy41::AUDIO, 464 * MHZ, 476 * MHZ, 25_000).unwrap();
        // BCLK 153 at 470.016 +- 0.047 must stay under the band's bottom - guard (c - 0.75 MHz):
        // c >= 470.814 MHz; on the 25 kHz grid 470.825.  (469.200, under the BCLK line, is
        // nearer, but its band reaches below 470.000 MHz: never suggested, BAND_FLOOR_HZ.)
        assert_eq!(c, 470_825_000);
        assert!(is_clean(Band { centre_hz: c, ..band }, teensy41::AUDIO));
        assert!(!is_clean(Band { centre_hz: c - 25_000, ..band }, teensy41::AUDIO));
        // already clean: stays put
        assert_eq!(clean_centre(Band { centre_hz: c, ..band }, teensy41::AUDIO, 464 * MHZ, 476 * MHZ, 25_000), Some(c));
    }

    #[test]
    fn clean_centre_never_reaches_under_470() {
        // whatever the window asks for, no suggested band's lower edge (centre - width / 2) is
        // under 470.000 MHz: from a centre below the floor, at it, and inside it
        for (centre, width) in [(468 * MHZ, 1_300_000), (470 * MHZ, 1_300_000), (470_300_000, 900_000), (465 * MHZ, 600_000)] {
            let band = Band::new(centre, width);
            for clocks in [teensy41::AUDIO, teensy41::NO_SAI, pico2::AUDIO, &[][..]] {
                let c = clean_centre(band, clocks, 460 * MHZ, 476 * MHZ, 25_000).unwrap();
                assert!(c - width / 2 >= BAND_FLOOR_HZ, "{c} with width {width}");
                assert!(is_clean(Band { centre_hz: c, ..band }, clocks));
            }
        }
        // no clocks at all: the lowest centre the floor allows on the grid, 470.650 for 1.3 MHz
        assert_eq!(clean_centre(Band::new(468 * MHZ, 1_300_000), &[], 460 * MHZ, 476 * MHZ, 25_000), Some(470_650_000));
        // a window wholly under 470 MHz has nothing to offer
        assert_eq!(clean_centre(Band::new(465 * MHZ, 1_300_000), &[], 460 * MHZ, 469 * MHZ, 25_000), None);
    }

    #[test]
    fn no_clean_centre_in_a_window_too_small() {
        let band = Band::new(470 * MHZ, 1_300_000);
        assert_eq!(clean_centre(band, teensy41::AUDIO, 469_300_000, 470_700_000, 25_000), None);
        assert_eq!(clean_centre(band, teensy41::AUDIO, 464 * MHZ, 476 * MHZ, 0), None);
    }

    #[test]
    fn tone_rack_has_no_sai_lines() {
        // 470.0 is clean of the crystal, USB and the radio's XO alone (456 / 480 / 450 MHz)
        assert!(is_clean(Band::new(470 * MHZ, 1_300_000), teensy41::NO_SAI));
        // but 480 MHz is hit three ways (24 MHz x 20, USB HS, 30 MHz x 16)
        let mut it = hits(Band::new(480 * MHZ, 1_300_000), teensy41::NO_SAI);
        let got: [Option<(usize, u64)>; 4] = [(); 4].map(|_| it.next().map(|h| (h.clock, h.n)));
        assert_eq!(got, [Some((0, 20)), Some((1, 1)), Some((2, 16)), None]);
    }

    #[test]
    fn nearest_ignores_zero_and_empty() {
        assert_eq!(nearest(470 * MHZ, &[]), None);
        assert_eq!(nearest(470 * MHZ, &[Clock::new("off", 0, 0)]), None);
        assert!(is_clean(Band::new(470 * MHZ, 1_300_000), &[Clock::new("off", 0, 0)]));
    }

    #[test]
    fn nearest_below_first_harmonic() {
        // a centre under the clock's own frequency: the fundamental
        let n = nearest(1_000_000, &[teensy41::SAI_BCLK]).unwrap();
        assert_eq!((n.n, n.offset_hz), (1, 2_072_000));
    }

    #[test]
    fn pico2_bench_channel() {
        // the Pico pack's BCLK is the same 3.072 MHz: the same 470.016 line
        let n = nearest(470 * MHZ, pico2::AUDIO).unwrap();
        assert_eq!((pico2::AUDIO[n.clock].name, n.n), (pico2::BCLK.name, 153));
        assert!(!is_clean(Band::new(470 * MHZ, 1_300_000), pico2::AUDIO));
    }
}
