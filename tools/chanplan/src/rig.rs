// SPDX-License-Identifier: AGPL-3.0-or-later
//! The hardware of a rig for a plan: built-in platforms (`osrf_chanplan::hardware`) with their
//! measured lines from `channel_plans/spurs/<platform>.csv`, and the spurs they put in the band
//! (`docs/rf/channel_plan.md` §6).
//!
//! Measured-line file, one per platform (the bench spur scan writes or extends it):
//!
//! ```text
//! # comment lines start with '#'
//! freq_hz,spread_hz,level_db,policy,source
//! 470016000,50000,7,exclude,SAI1 BCLK x153; xG28 sweep 2026-10-14 next to the rack Teensy
//! ```
//!
//! `freq_hz` the line's centre, `spread_hz` the half-width counted around it (the sweep's bin
//! and the line's drift), `level_db` dB over the sweep's floor (0 when not recorded), `policy`
//! `exclude`, `flag` or `off`, and `source` the rest of the row (commas allowed): what the line
//! was attributed to and where it was measured.  Integers only.  The engine's ports parse the
//! same format (`parseLines` / `parse_lines`).
//!
//! **Measured lines only**: a measured file lists lines an engineer marked
//! on a bench sweep of our own hardware.  Nothing here, and nothing that writes these files, may
//! threshold a scan into lines on its own.

use std::path::{Path, PathBuf};

use osrf_chanplan::hardware;
use osrf_chanplan::spur::{self, HwSet, Line, Platform, Policy, Spur};
use osrf_chanplan::{Hz, Span, MHZ};

/// The hardware of one plan.
#[derive(Clone)]
pub struct Rig<'a> {
    /// The hardware set's name, or "custom" for a list of platforms.
    pub name: &'a str,
    pub summary: &'a str,
    /// With their measured lines.
    pub platforms: Vec<&'a Platform<'a>>,
}

impl Rig<'static> {
    /// No hardware: no spurs.
    pub fn none() -> Self {
        Rig {
            name: "none",
            summary: "no hardware spurs",
            platforms: vec![],
        }
    }
}

/// How far past the planning span lines are listed: more than any carrier's half width plus the
/// guard, so a line just outside the span still counts.
pub const SPUR_MARGIN: Hz = 10 * MHZ;

/// What the rule does with the platforms' own policies.  `Data` keeps them (the tables); the
/// others turn every listed line into one policy, for a what-if (`cargo chanplan plan`'s
/// `spur_policy`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpurRule {
    Data,
    AllExclude,
    AllFlag,
}

impl SpurRule {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "data" => Ok(SpurRule::Data),
            "exclude" => Ok(SpurRule::AllExclude),
            "flag" => Ok(SpurRule::AllFlag),
            o => Err(format!("spur_policy `{o}`: data, exclude or flag")),
        }
    }
}

/// Every spur of the rig's platforms within [`SPUR_MARGIN`] of `limit`, under `rule`.
pub fn spurs_of(rig: &Rig, limit: Span, rule: SpurRule) -> Vec<Spur> {
    let window = Span::new(limit.lo - SPUR_MARGIN, limit.hi + SPUR_MARGIN);
    let mut out = vec![
        Spur {
            span: Span::new(0, 0),
            policy: Policy::Off,
            basis: spur::Basis::Computed,
            platform: 0,
            source: 0,
            n: 0,
        };
        65_536
    ];
    let n = spur::spurs(&rig.platforms, window, &mut out);
    assert!(n < out.len(), "spur buffer full");
    out.truncate(n);
    for s in &mut out {
        s.policy = match rule {
            SpurRule::Data => s.policy,
            SpurRule::AllExclude => Policy::Exclude,
            SpurRule::AllFlag => Policy::Flag,
        };
    }
    out
}

/// A spur as text: `teensy41_rack SAI1 BCLK 3.072 MHz x153 470.016 MHz +-47 kHz (computed)`.
pub fn describe_spur(rig: &Rig, s: &Spur) -> String {
    let p = rig.platforms[s.platform as usize];
    let c = s.span.centre();
    let what = if s.n == 0 {
        p.lines[s.source as usize].source.to_string()
    } else {
        format!("{} x{}", p.clocks[s.source as usize].name, s.n)
    };
    format!(
        "{} {} at {} MHz +-{} kHz ({})",
        p.name,
        what,
        crate::render::mhz(c),
        (s.span.hi - c + 500) / 1000,
        s.basis.label()
    )
}

pub fn default_spur_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../channel_plans/spurs")
}

/// One row of a measured-line file: `(freq_hz, spread_hz, level_db, policy, source)`.
pub type LineRow = (Hz, Hz, i16, Policy, String);

/// Parses a measured-line file (format above).
pub fn parse_lines(text: &str) -> Result<Vec<LineRow>, String> {
    let mut rows = Vec::new();
    let mut header = false;
    for (k, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if !header {
            if line != "freq_hz,spread_hz,level_db,policy,source" {
                return Err(format!(
                    "line {}: the header must be `freq_hz,spread_hz,level_db,policy,source`",
                    k + 1
                ));
            }
            header = true;
            continue;
        }
        let f: Vec<&str> = line.splitn(5, ',').collect();
        if f.len() != 5 {
            return Err(format!("line {}: five fields expected", k + 1));
        }
        let int = |x: &str, what: &str| -> Result<i64, String> {
            x.trim()
                .parse::<i64>()
                .map_err(|_| format!("line {}: {what} `{}` is not an integer", k + 1, x.trim()))
        };
        let hz = int(f[0], "freq_hz")?;
        let spread = int(f[1], "spread_hz")?;
        let level = int(f[2], "level_db")?;
        if hz <= 0 || spread < 0 || !(i16::MIN as i64..=i16::MAX as i64).contains(&level) {
            return Err(format!("line {}: out of range", k + 1));
        }
        let policy = match f[3].trim() {
            "exclude" => Policy::Exclude,
            "flag" => Policy::Flag,
            "off" => Policy::Off,
            o => {
                return Err(format!(
                    "line {}: policy `{o}`: exclude, flag or off",
                    k + 1
                ))
            }
        };
        rows.push((hz, spread, level as i16, policy, f[4].trim().to_string()));
    }
    Ok(rows)
}

fn leak<T>(t: T) -> &'static T {
    Box::leak(Box::new(t))
}

/// A built-in platform with the measured lines of `dir/<name>.csv` (none when the file is
/// missing).
pub fn with_lines(
    p: &'static Platform<'static>,
    dir: &Path,
) -> Result<&'static Platform<'static>, String> {
    let path = dir.join(format!("{}.csv", p.name));
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(p);
    };
    let rows = parse_lines(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    if rows.is_empty() {
        return Ok(p);
    }
    let lines: Vec<Line<'static>> = rows
        .into_iter()
        .map(|(hz, spread, level_db, policy, source)| Line {
            hz,
            spread,
            level_db,
            policy,
            source: leak(source).as_str(),
        })
        .collect();
    Ok(leak(Platform {
        lines: Box::leak(lines.into_boxed_slice()),
        ..*p
    }))
}

/// A built-in hardware set with its platforms' measured lines.
pub fn of_set(set: &'static HwSet<'static>, dir: &Path) -> Result<Rig<'static>, String> {
    Ok(Rig {
        name: set.name,
        summary: set.summary,
        platforms: set
            .platforms
            .iter()
            .map(|p| with_lines(p, dir))
            .collect::<Result<_, _>>()?,
    })
}

/// A set by name, or a comma-separated list of platform names (a mixed rig).
pub fn by_name(name: &str, dir: &Path) -> Result<Rig<'static>, String> {
    if let Some(set) = hardware::set_by_name(name) {
        return of_set(set, dir);
    }
    let platforms = name
        .split(',')
        .map(|n| {
            hardware::platform_by_name(n.trim())
                .ok_or_else(|| format!("unknown hardware set or platform `{n}`"))
                .and_then(|p| with_lines(p, dir))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Rig {
        name: "custom",
        summary: "platforms named on the command line or in the venue file",
        platforms,
    })
}
