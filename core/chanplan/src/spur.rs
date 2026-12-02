// SPDX-License-Identifier: AGPL-3.0-or-later
//! Our own hardware's spurs: the lines a rig's clocks put into the band, and the channels they
//! rule out (`docs/rf/channel_plan.md` §6).
//!
//! A square-wave clock on a pin or a board trace radiates a line at every integer multiple of its
//! frequency; a receiver whose carrier covers one of those lines hears it.  A [`Platform`] is one
//! piece of hardware (a rack board, a pack board, a radio module or card) described as the
//! clocks it runs, each with its tolerance, and optionally the lines a bench sweep measured on it.
//! A [`HwSet`] is the hardware of one rig: every platform whose lines can reach a receiver of that
//! rig.  [`spurs`] lists every line of a set's platforms in a window; put them in
//! [`crate::region::Env::spurs`] and [`crate::region::place`] refuses a centre whose widest known
//! span (the -40 dB width where known, [`crate::device::Spectrum::widest`]) comes within
//! `Guards::forbidden` of a line whose policy is [`Policy::Exclude`]
//! ([`crate::region::Refusal::Spur`]).  Lines with [`Policy::Flag`] do not refuse; [`flagged`]
//! names them for a channel so tables and tools can mark it.
//!
//! Every clock and line says where its number comes from ([`Basis`]): `Computed` from the clock
//! setup in the code and the hardware documents, `Measured` from a bench sweep.  Measured lines
//! enter as data ([`Line`], from `channel_plans/spurs/<platform>.csv` in the host tool), so the
//! bench spur scan can be added without touching the engine.
//!
//! A harmonic is a range, not a point: the n-th harmonic of a clock at `f` with tolerance `tol`
//! covers `n·f ± n·f·tol` (the same arithmetic as `osrf-clock-plan`'s `Clock::harmonic`).

use crate::device::Device;
use crate::{Hz, Span};

/// Where a clock's frequency or a line comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Basis {
    /// From the clock setup in the firmware and the hardware documents: the harmonic series is
    /// arithmetic, not a measurement.
    Computed,
    /// Seen on a bench sweep.
    Measured,
}

impl Basis {
    pub const fn label(self) -> &'static str {
        match self {
            Basis::Computed => "computed",
            Basis::Measured => "measured",
        }
    }
}

/// What a line does to a channel whose band plus guard it falls in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// The channel is refused ([`crate::region::Refusal::Spur`]).
    Exclude,
    /// The channel stays, marked: [`flagged`] reports the line.
    Flag,
    /// Not modelled: [`spurs`] does not list the clock's lines.  For clocks whose lines are closer
    /// together than any carrier (a plan cannot avoid them, so a check that always fires says
    /// nothing) and clocks that do not run in the rig's images.  The data keeps them, with the
    /// reason, so the omission is visible.
    Off,
}

impl Policy {
    pub const fn label(self) -> &'static str {
        match self {
            Policy::Exclude => "exclude",
            Policy::Flag => "flag",
            Policy::Off => "off",
        }
    }
}

/// One clock of a platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock<'a> {
    pub name: &'a str,
    /// Nominal frequency.
    pub hz: Hz,
    /// How far (ppm) the clock may sit from `hz`: crystal tolerance, trim range.
    pub tol_ppm: u32,
    pub policy: Policy,
    pub basis: Basis,
    /// Where the frequency, the tolerance and the policy come from.
    pub source: &'a str,
}

impl Clock<'_> {
    /// The span the n-th harmonic may occupy: `n·hz ± n·hz·tol_ppm / 10^6` (rounded down, as
    /// `osrf-clock-plan` does).
    pub const fn harmonic(&self, n: Hz) -> Span {
        let h = self.hz * n;
        let tol = self.tol_ppm as Hz;
        let spread = h / 1_000_000 * tol + (h % 1_000_000) * tol / 1_000_000;
        Span::new(h - spread, h + spread)
    }
    /// The lowest and highest harmonic numbers whose span touches `window` (`None` when none
    /// does, or the clock has no frequency).
    pub fn harmonics_in(&self, window: Span) -> Option<(Hz, Hz)> {
        if self.hz <= 0 || window.hi < window.lo {
            return None;
        }
        // The first n whose top can reach `window.lo`: n·hz·(1 + tol) >= lo.
        let top = self.hz + self.hz * self.tol_ppm as Hz / 1_000_000 + 1;
        let mut n = (window.lo / top).max(1);
        while self.harmonic(n).hi < window.lo {
            n += 1;
        }
        let first = n;
        let mut last = 0;
        while self.harmonic(n).lo <= window.hi {
            last = n;
            n += 1;
        }
        (last >= first).then_some((first, last))
    }
}

/// One measured line of a platform (a bench sweep), always [`Basis::Measured`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line<'a> {
    /// Centre of the line.
    pub hz: Hz,
    /// Half-width counted around it: the sweep's bin and the line's drift.
    pub spread: Hz,
    /// Level, dB over the sweep's noise floor (0 when not recorded).
    pub level_db: i16,
    pub policy: Policy,
    /// What the line was attributed to, and where it was measured.
    pub source: &'a str,
}

impl Line<'_> {
    pub const fn span(&self) -> Span {
        Span::new(self.hz - self.spread, self.hz + self.spread)
    }
}

/// One piece of hardware: a rack or pack board, a radio module or card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Platform<'a> {
    pub name: &'a str,
    pub summary: &'a str,
    pub clocks: &'a [Clock<'a>],
    /// Measured lines (none in the built-ins; the host tool adds them from
    /// `channel_plans/spurs/<name>.csv`).
    pub lines: &'a [Line<'a>],
}

/// The hardware of one rig: every platform whose lines can reach one of its receivers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HwSet<'a> {
    pub name: &'a str,
    pub summary: &'a str,
    pub platforms: &'a [&'a Platform<'a>],
    /// The carrier profiles (`device::Device` names) this rig's radios run: the profiles the
    /// firmware tables are made for.
    pub profiles: &'a [&'a str],
}

/// One line in the band: a harmonic of a clock, or a measured line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spur {
    /// Where the line may sit (nominal plus or minus its spread).
    pub span: Span,
    pub policy: Policy,
    pub basis: Basis,
    /// Index of the platform in the list given to [`spurs`].
    pub platform: u16,
    /// Index into the platform's `clocks` (when `n >= 1`) or `lines` (when `n == 0`).
    pub source: u16,
    /// Harmonic number, 0 for a measured line.
    pub n: u32,
}

/// Fills `out` with every line of `platforms` whose span touches `window`: platform by platform,
/// each platform's clocks in order (harmonics rising, clocks with [`Policy::Off`] left out), then
/// its measured lines in order (`Off` ones left out).  Returns the count; when `out` is full the
/// list stops there, so pass a buffer larger than the count you expect and check it.
pub fn spurs(platforms: &[&Platform], window: Span, out: &mut [Spur]) -> usize {
    let mut k = 0;
    for (pi, p) in platforms.iter().enumerate() {
        for (ci, c) in p.clocks.iter().enumerate() {
            if c.policy == Policy::Off {
                continue;
            }
            let Some((first, last)) = c.harmonics_in(window) else {
                continue;
            };
            for n in first..=last {
                if k == out.len() {
                    return k;
                }
                out[k] = Spur {
                    span: c.harmonic(n),
                    policy: c.policy,
                    basis: c.basis,
                    platform: pi as u16,
                    source: ci as u16,
                    n: n as u32,
                };
                k += 1;
            }
        }
        for (li, l) in p.lines.iter().enumerate() {
            if l.policy == Policy::Off || l.span().gap(window) > 0 {
                continue;
            }
            if k == out.len() {
                return k;
            }
            out[k] = Spur {
                span: l.span(),
                policy: l.policy,
                basis: Basis::Measured,
                platform: pi as u16,
                source: li as u16,
                n: 0,
            };
            k += 1;
        }
    }
    k
}

/// Edge-to-edge distance from a carrier of `dev` on `centre`, at its widest known width, to the
/// line, less the device's `guards.forbidden`: negative when the line is inside the band plus the
/// guard.
pub fn margin(dev: &Device, centre: Hz, s: &Spur) -> Hz {
    Span::centred(centre, dev.spectrum.widest()).gap(s.span) - dev.guards.forbidden
}

/// Indices into `spurs` of the [`Policy::Flag`] lines inside the band plus guard of a carrier of
/// `dev` on `centre`, in order.
pub fn flagged<'s>(
    dev: &'s Device<'s>,
    spurs: &'s [Spur],
    centre: Hz,
) -> impl Iterator<Item = usize> + 's {
    spurs
        .iter()
        .enumerate()
        .filter(move |(_, s)| s.policy == Policy::Flag && margin(dev, centre, s) < 0)
        .map(|(i, _)| i)
}
