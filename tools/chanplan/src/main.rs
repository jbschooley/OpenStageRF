// SPDX-License-Identifier: AGPL-3.0-or-later
//! `cargo chanplan`: group tables and venue plans from `core/chanplan`
//! (`docs/rf/channel_plan.md`).
//!
//! ```text
//! cargo chanplan generate [--out DIR] [--fw-out DIR]   # built-in profiles, TABLE_REGIONS
//! cargo chanplan check [--out DIR] [--fw-out DIR]      # the committed tables are what `generate` makes
//! cargo chanplan plan VENUE.toml                       # one plan for a venue (Markdown on stdout)
//! cargo chanplan vectors [--out DIR] [--check]         # shared test vectors for the ports (ports/)
//! cargo chanplan spurs SET                             # a hardware set's lines in the planning span
//! ```
//!
//! `generate` writes two sets of files: the documentation tables (TOML + JSON + Markdown,
//! `docs/rf/channel_plans/<set>/<region>/`) and the firmware tables (`channel_plans/<set>/<region>/<profile>.toml`,
//! compiled into consts by `core/chanplan_tables`).  `--out` and `--fw-out` name the two roots.  The firmware never runs the engine (Jacob,
//! 2026-10-15): it reads the groups and the precomputed pair advice from those tables.

mod render;
mod rig;
mod vectors;
mod venue;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use osrf_chanplan::device::{Device, BUILTIN};
use osrf_chanplan::imd::{Carrier, Options, Term, View};
use osrf_chanplan::region::{place, Env, PowerRef, Region, US_PART15, US_PART74_PART15};
use osrf_chanplan::search::{self, Limits, Problem, Window};
use osrf_chanplan::spur::Spur;

use osrf_chanplan::{Hz, Span, KHZ, MHZ};
pub use rig::Rig;

/// Search settings for the generated tables.  **[design values]**: chosen so the whole set runs
/// in seconds on a laptop; the Markdown says per group whether the search finished.
pub struct Settings {
    /// Candidate step for the groups and the per-N table.
    pub step: Hz,
    /// Candidate checks per group (and per row of the per-N table).
    pub budget: u32,
    /// Most groups in a table.
    pub max_groups: usize,
    /// A group with fewer channels than this ends the list (it is not kept).
    pub min_channels: usize,
    /// Centre-to-centre distance a group's channels keep from every channel of the groups before
    /// it, in percent of the device's occupied width, so each group offers other frequencies.
    pub separation_pct: u32,
    /// TV channels per compact group's window.
    pub compact_channels: u8,
    /// Candidate step inside a compact group's window.
    pub compact_step: Hz,
    /// A window whose best set has fewer channels than this gets no compact group.
    pub compact_min: usize,
    /// Largest N in the per-N table.
    pub max_n_table: usize,
    /// Only plan inside this span: the product's range (470-608 MHz radio card, D52) plus the
    /// 653-663 MHz duplex gap the FG23 can reach.
    pub limit: Span,
}

pub const SETTINGS: Settings = Settings {
    step: 250 * KHZ,
    budget: 400_000,
    max_groups: 12,
    min_channels: 4,
    separation_pct: 50,
    compact_channels: 4,
    compact_step: 100 * KHZ,
    compact_min: 2,
    max_n_table: 12,
    limit: Span::new(470 * MHZ, 663 * MHZ),
};

/// One group of a table.
pub struct Group {
    pub name: String,
    pub kind: &'static str,
    pub window: Span,
    pub channels: Vec<Hz>,
    /// Per channel: TV channel (0 for a non-channelised segment), power limit, reference.
    pub placement: Vec<(u8, u16, PowerRef)>,
    pub worst: Option<Term>,
    pub worst_imd: Option<Term>,
    pub exhaustive: bool,
    pub checks: u32,
}

/// Owned working memory for `search::best_set`.
struct Slab {
    ub: Vec<u16>,
    idx: Vec<u16>,
    margin: Vec<Hz>,
}

impl Slab {
    fn new(n: usize) -> Self {
        let cap = n * (search::MAX_SET + 1);
        Slab {
            ub: vec![0; n + 1],
            idx: vec![0; cap],
            margin: vec![0; cap],
        }
    }
    fn scratch(&mut self) -> search::Scratch<'_> {
        search::Scratch {
            ub: &mut self.ub,
            idx: &mut self.idx,
            margin: &mut self.margin,
        }
    }
}

impl Group {
    pub fn tv_channels(&self) -> Vec<u8> {
        let mut v: Vec<u8> = self
            .placement
            .iter()
            .map(|p| p.0)
            .filter(|&c| c != 0)
            .collect();
        v.dedup();
        v
    }
}

/// Best set for N carriers anywhere in the band.
pub struct PerN {
    pub n: usize,
    pub channels: Vec<Hz>,
    pub margin: Option<Hz>,
    pub exhaustive: bool,
}

pub struct ProfilePlan<'a> {
    pub dev: &'a Device<'a>,
    pub region: &'a Region<'a>,
    /// The hardware whose spurs the plan avoids (`docs/rf/channel_plan.md` §6).
    pub rig: Rig<'a>,
    /// The rig's lines, as given to the engine (`Env::spurs`).
    pub spurs: Vec<Spur>,
    pub excluded_tv: Vec<u8>,
    pub forbidden: Vec<Span>,
    pub fixed: Vec<Carrier<'a>>,
    pub opts: Options,
    pub groups: Vec<Group>,
    pub per_n: Vec<PerN>,
    pub candidates_band: usize,
}

fn make_group(
    p: &Problem,
    name: String,
    kind: &'static str,
    window: Span,
    cands: &[Hz],
    budget: u32,
    max_n: usize,
) -> Group {
    let f = search::best_set(
        p,
        cands,
        &mut Slab::new(cands.len()).scratch(),
        Limits { max_n, budget },
    );
    let channels = f.centres().to_vec();
    let w = search::assess_set(p, &channels);
    let placement = channels
        .iter()
        .map(|&c| {
            let pl = place(p.dev, p.env, c).expect("search returned an illegal centre");
            (pl.channel.unwrap_or(0), pl.power_mw, pl.power_ref)
        })
        .collect();
    Group {
        name,
        kind,
        window,
        channels,
        placement,
        worst: w.any,
        worst_imd: w.imd,
        exhaustive: f.exhaustive,
        checks: f.checks,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn plan_profile<'a>(
    dev: &'a Device<'a>,
    region: &'a Region<'a>,
    rig: Rig<'a>,
    spurs: Vec<Spur>,
    excluded_tv: Vec<u8>,
    forbidden: Vec<Span>,
    fixed: Vec<Carrier<'a>>,
    opts: Options,
    s: &Settings,
) -> ProfilePlan<'a> {
    let env = Env {
        region,
        excluded_tv: &excluded_tv,
        forbidden: &forbidden,
        spurs: &spurs,
    };
    let p = Problem {
        dev,
        env: &env,
        fixed: &fixed,
        opts,
    };
    // The planning span: the region's span cut to the limit.
    let r = region.span().unwrap();
    let band = Span::new(r.lo.max(s.limit.lo), r.hi.min(s.limit.hi));
    let mut all = vec![0; 20_000];
    let nc = search::candidates(&p, band, s.step, &mut all);
    let all = &all[..nc];

    // Groups: each the largest compatible set the search finds over the whole band, among the
    // candidates at least `separation_pct` of the occupied width from every channel of the groups
    // found before it.  Then numbered G1, G2, ... by size, largest first (a stable sort, so equal
    // sizes keep the order they were found in).
    let sep = dev.spectrum.occupied * s.separation_pct as Hz / 100;
    let mut groups: Vec<Group> = Vec::new();
    let mut used: Vec<Hz> = Vec::new();
    for _ in 0..s.max_groups {
        let cands: Vec<Hz> = all
            .iter()
            .copied()
            .filter(|&c| used.iter().all(|&u| (c - u).abs() >= sep))
            .collect();
        if cands.is_empty() {
            break;
        }
        let g = make_group(
            &p,
            String::new(),
            "band",
            band,
            &cands,
            s.budget,
            search::MAX_SET,
        );
        if g.channels.len() < s.min_channels.max(1) {
            break;
        }
        used.extend(g.channels.iter().copied());
        groups.push(g);
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.channels.len()));
    for (k, g) in groups.iter_mut().enumerate() {
        g.name = format!("G{}", k + 1);
    }

    // Compact groups C1, C2, ...: one per window of `compact_channels` consecutive TV channels
    // (tiled from the lowest usable channel; a segment without TV channels, such as 657-663, is
    // a window of its own).  Each holds as many channels as its window can, packed as close
    // together as the guards allow: among the window's candidates in frequency order, the
    // shortest run from the bottom whose best set is still that large.  For a venue where only
    // part of the band is clear.  The windows do not overlap, so neither do the compact groups.
    let mut probe = vec![0; 20_000];
    let mut wins = vec![
        Window {
            span: Span::new(0, 0),
            first_channel: 0,
            last_channel: 0
        };
        256
    ];
    let nw = search::tv_windows(&p, s.compact_channels, &mut probe, &mut wins);
    let mut k = 0;
    for w in wins[..nw].iter().filter(|w| band.contains(w.span)) {
        let mut cands = vec![0; 20_000];
        let n = search::candidates(&p, w.span, s.compact_step, &mut cands);
        if n == 0 {
            continue;
        }
        let cands = &cands[..n];
        // The most channels the window holds, then packed: the fewest candidates from the
        // bottom of the window that still hold that many (a binary search on the top).
        let most = |m: usize| {
            search::best_set(
                &p,
                &cands[..m],
                &mut Slab::new(m).scratch(),
                Limits {
                    max_n: search::MAX_SET,
                    budget: s.budget,
                },
            )
            .n
        };
        let full = most(n);
        let (mut lo, mut hi) = (full.max(1), n);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if most(mid) >= full {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        let mut g = make_group(
            &p,
            String::new(),
            "compact",
            w.span,
            &cands[..hi],
            s.budget,
            search::MAX_SET,
        );
        if g.channels.len() < s.compact_min.max(1) {
            continue;
        }
        k += 1;
        g.name = format!("C{k}");
        groups.push(g);
    }

    // Per N, band-wide: the largest worst margin found for N carriers.
    let mut slab = Slab::new(nc);
    let mut per_n = Vec::new();
    let top = groups
        .iter()
        .find(|g| g.kind == "band")
        .map(|g| g.channels.len())
        .unwrap_or(0);
    for n in 1..=top.min(s.max_n_table) {
        let f = search::best_set(
            &p,
            all,
            &mut slab.scratch(),
            Limits {
                max_n: n,
                budget: s.budget,
            },
        );
        if f.n < n {
            break;
        }
        per_n.push(PerN {
            n,
            channels: f.centres().to_vec(),
            margin: (f.margin != Hz::MAX).then_some(f.margin),
            exhaustive: f.exhaustive,
        });
    }
    ProfilePlan {
        dev,
        region,
        rig,
        spurs,
        excluded_tv,
        forbidden,
        fixed,
        opts,
        groups,
        per_n,
        candidates_band: nc,
    }
}

/// Regions with committed tables: Part 15 (470-608 and 657-663 MHz in the planning span) and a
/// Part 74 licensee (470-608, 653-657 under Part 74 and 657-663 under Part 15).
pub const TABLE_REGIONS: [&Region<'static>; 2] = [&US_PART15, &US_PART74_PART15];

/// Every hardware set (`osrf_chanplan::hardware::SETS`), every table region, every profile the
/// set's radios run, no venue exclusions: the committed tables.  Each set's tables avoid its
/// platforms' spurs (built-in clocks plus `channel_plans/spurs/<platform>.csv`).
fn tables() -> Vec<ProfilePlan<'static>> {
    let mut out = Vec::new();
    for set in osrf_chanplan::hardware::SETS {
        let rig = rig::of_set(set, &rig::default_spur_dir()).expect("measured spur files");
        let spurs = rig::spurs_of(&rig, SETTINGS.limit, rig::SpurRule::Data);
        for r in TABLE_REGIONS {
            for d in BUILTIN.iter().filter(|d| set.profiles.contains(&d.name)) {
                out.push(plan_profile(
                    d,
                    r,
                    rig.clone(),
                    spurs.clone(),
                    vec![],
                    vec![],
                    vec![],
                    Options::DEFAULT,
                    &SETTINGS,
                ));
            }
        }
    }
    out
}

/// The firmware's view of one profile: every channel its groups use, ascending, and the pairs of
/// those channels that two radios of one rack must not run together.
pub struct FwTable {
    pub channels: Vec<Hz>,
    /// `(a, b, margin)`: indices into `channels` with `a < b`, sorted, and the pair's worst
    /// margin (negative).  Every pair not listed (with `a != b`) is compatible.
    pub incompatible: Vec<(usize, usize, Hz)>,
}

/// Checks every pair of the profile's channels with the engine, under the plan's own environment
/// and options.  Two carriers make no product that lands on a third of ours, so with the
/// built-in guards a pair's only term is Tx-Tx; the check still goes through `assess_set`, so a
/// device whose guards or model add terms is covered too.
pub fn firmware_table(p: &ProfilePlan) -> FwTable {
    let mut channels: Vec<Hz> = p
        .groups
        .iter()
        .flat_map(|g| g.channels.iter().copied())
        .collect();
    channels.sort_unstable();
    channels.dedup();
    let env = Env {
        region: p.region,
        excluded_tv: &p.excluded_tv,
        forbidden: &p.forbidden,
        spurs: &p.spurs,
    };
    let prob = Problem {
        dev: p.dev,
        env: &env,
        fixed: &p.fixed,
        opts: p.opts,
    };
    let mut incompatible = Vec::new();
    for a in 0..channels.len() {
        for b in a + 1..channels.len() {
            let m = search::assess_set(&prob, &[channels[a], channels[b]]).margin();
            if m < 0 {
                incompatible.push((a, b, m));
            }
        }
    }
    FwTable {
        channels,
        incompatible,
    }
}

/// The plans of each (hardware set, region), in table order.
fn by_region<'p, 'a>(
    plans: &'p [ProfilePlan<'a>],
) -> Vec<((&'a str, &'a str), Vec<&'p ProfilePlan<'a>>)> {
    let mut out: Vec<((&str, &str), Vec<&ProfilePlan>)> = Vec::new();
    for p in plans {
        let key = (p.rig.name, p.region.name);
        match out.iter_mut().find(|(r, _)| *r == key) {
            Some((_, v)) => v.push(p),
            None => out.push((key, vec![p])),
        }
    }
    out
}

/// Documentation tables, by path under the docs directory (`<set>/<region>/<file>`, plus
/// `<set>/spurs.md` per set).
fn files(plans: &[ProfilePlan]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut sets: Vec<&str> = Vec::new();
    for ((set, region), ps) in by_region(plans) {
        if !sets.contains(&set) {
            sets.push(set);
            out.push((format!("{set}/spurs.md"), render::spurs_md(ps[0])));
        }
        for p in &ps {
            out.push((
                format!("{set}/{region}/{}.toml", p.dev.name),
                render::toml(p),
            ));
            out.push((
                format!("{set}/{region}/{}.json", p.dev.name),
                render::json(p),
            ));
            out.push((
                format!("{set}/{region}/{}.md", p.dev.name),
                render::markdown(p),
            ));
        }
        out.push((format!("{set}/{region}/README.md"), render::index(&ps)));
    }
    out
}

/// Firmware tables, by path under the firmware directory (`<set>/<region>/<profile>.toml`).  A
/// profile with no group in a set (no channel clear of the set's lines, as for the 3.2 MHz
/// `fg23_2g2m` between 3.072 MHz BCLK lines) gets no firmware table; its documentation table says
/// so.
fn fw_files(plans: &[ProfilePlan]) -> Vec<(String, String)> {
    plans
        .iter()
        .filter(|p| !p.groups.is_empty())
        .map(|p| {
            (
                format!("{}/{}/{}.toml", p.rig.name, p.region.name, p.dev.name),
                render::firmware_toml(p, &firmware_table(p)),
            )
        })
        .collect()
}

/// Both sets, as full paths.
fn outputs(plans: &[ProfilePlan], docs: &Path, fw: &Path) -> Vec<(PathBuf, String)> {
    let mut out: Vec<(PathBuf, String)> = files(plans)
        .into_iter()
        .map(|(n, b)| (docs.join(n), b))
        .collect();
    out.extend(fw_files(plans).into_iter().map(|(n, b)| (fw.join(n), b)));
    out
}

fn default_out() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/rf/channel_plans")
}

fn default_fw_out() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../channel_plans")
}

fn arg_dir(args: &[String], flag: &str, default: fn() -> PathBuf) -> PathBuf {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .unwrap_or_else(default)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("generate") => {
            let docs = arg_dir(&args, "--out", default_out);
            let fw = arg_dir(&args, "--fw-out", default_fw_out);
            for (path, body) in outputs(&tables(), &docs, &fw) {
                std::fs::create_dir_all(path.parent().unwrap()).expect("create output dir");
                std::fs::write(&path, body).expect("write");
                println!("wrote {}", path.display());
            }
            ExitCode::SUCCESS
        }
        Some("check") => {
            let docs = arg_dir(&args, "--out", default_out);
            let fw = arg_dir(&args, "--fw-out", default_fw_out);
            let mut ok = true;
            for (path, body) in outputs(&tables(), &docs, &fw) {
                match std::fs::read_to_string(&path) {
                    Ok(old) if old == body => {}
                    _ => {
                        eprintln!("stale: {}", path.display());
                        ok = false;
                    }
                }
            }
            if ok {
                println!("tables up to date");
                ExitCode::SUCCESS
            } else {
                eprintln!("run `cargo chanplan generate`");
                ExitCode::FAILURE
            }
        }
        Some("vectors") => {
            let dir = arg_dir(&args, "--out", vectors::default_dir);
            let check = args.iter().any(|a| a == "--check");
            if vectors::run(&dir, check) {
                if check {
                    println!("vectors up to date");
                }
                ExitCode::SUCCESS
            } else {
                eprintln!("run `cargo chanplan vectors`");
                ExitCode::FAILURE
            }
        }
        Some("spurs") if args.len() >= 2 => {
            let r = match rig::by_name(&args[1], &rig::default_spur_dir()) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("error: {e}");
                    return ExitCode::FAILURE;
                }
            };
            for sp in rig::spurs_of(&r, SETTINGS.limit, rig::SpurRule::Data) {
                println!("{:<8} {}", sp.policy.label(), rig::describe_spur(&r, &sp));
            }
            ExitCode::SUCCESS
        }
        Some("plan") if args.len() >= 2 => match venue::run(&args[1]) {
            Ok(text) => {
                print!("{text}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!("usage: cargo chanplan generate [--out DIR] [--fw-out DIR]");
            eprintln!("       cargo chanplan check [--out DIR] [--fw-out DIR]");
            eprintln!("       cargo chanplan plan VENUE.toml");
            eprintln!("       cargo chanplan spurs SET|PLATFORM,PLATFORM,...");
            eprintln!("       cargo chanplan vectors [--out DIR] [--check]");
            ExitCode::FAILURE
        }
    }
}

/// A product as text: `2f(1) - f(3)` with channel numbers 1-based within the set, fixed carriers
/// as `x1`, `x2`, ...
pub fn describe(t: &Term, n_chosen: usize) -> String {
    let name = |i: u16| {
        let i = i as usize;
        if i < n_chosen {
            format!("{}", i + 1)
        } else {
            format!("x{}", i - n_chosen + 1)
        }
    };
    if t.kind == osrf_chanplan::imd::Kind::TxTx {
        return format!("tx-tx {} / {}", name(t.sources[0]), name(t.victim));
    }
    let mut s = String::new();
    for k in 0..t.n_sources as usize {
        let c = t.coeffs[k];
        let mag = c.unsigned_abs();
        let term = if mag == 1 {
            format!("f{}", name(t.sources[k]))
        } else {
            format!("{mag}f{}", name(t.sources[k]))
        };
        if k == 0 {
            s.push_str(&term);
        } else {
            s.push_str(if c < 0 { " - " } else { " + " });
            s.push_str(&term);
        }
    }
    format!("{} {} on {}", t.kind.label(), s, name(t.victim))
}

/// Margin of a found set against the fixed carriers, for the venue tool.
pub fn margin_with_fixed(
    dev: &Device,
    fixed: &[Carrier],
    chosen: &[Hz],
    opts: &Options,
) -> Option<Hz> {
    let set: Vec<Carrier> = chosen.iter().map(|&c| Carrier::new(c, dev)).collect();
    let w = osrf_chanplan::imd::assess(&View::new(&set, fixed), None, opts);
    w.any.map(|t| t.margin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;

    /// The compiled firmware table of a plan (every set, `osrf_chanplan_tables::all`).
    fn fw(p: &ProfilePlan) -> &'static osrf_chanplan_tables::ProfileTable {
        osrf_chanplan_tables::all::set(p.rig.name)
            .and_then(|h| h.table(p.region.name, p.dev.name))
            .unwrap_or_else(|| {
                panic!(
                    "{} {} {} missing from osrf-chanplan-tables",
                    p.rig.name, p.region.name, p.dev.name
                )
            })
    }

    /// The tables, made once for all the tests (a run takes seconds).
    fn cached() -> &'static [ProfilePlan<'static>] {
        static T: OnceLock<Vec<ProfilePlan<'static>>> = OnceLock::new();
        T.get_or_init(tables)
    }

    #[test]
    fn committed_tables_are_current() {
        for (path, body) in outputs(cached(), &default_out(), &default_fw_out()) {
            let old = std::fs::read_to_string(&path).unwrap_or_default();
            assert!(
                old == body,
                "{} is stale: run `cargo chanplan generate`",
                path.display()
            );
        }
    }

    #[test]
    fn generation_is_deterministic() {
        assert_eq!(files(cached()), files(&tables()));
        assert_eq!(fw_files(cached()), fw_files(&tables()));
    }

    /// The contract between the engine and the firmware: the consts `core/chanplan_tables`
    /// compiled from the committed firmware tables carry the same groups as the plans, and their
    /// pair advice equals the engine's verdict on every pair of the profile's channels.
    #[test]
    fn compiled_firmware_tables_match_the_engine() {
        use osrf_chanplan_tables::PairAdvice;
        for p in cached().iter().filter(|p| !p.groups.is_empty()) {
            let t = fw(p);
            assert_eq!(t.radio_profile, p.dev.radio_profile);
            assert_eq!(t.occupied_khz as Hz * KHZ, p.dev.spectrum.occupied);
            assert_eq!(t.groups.len(), p.groups.len());
            for (fg, g) in t.groups.iter().zip(&p.groups) {
                assert_eq!(fg.name, g.name);
                assert_eq!(fg.kind.label(), g.kind);
                assert_eq!(fg.tv_channels, &g.tv_channels()[..]);
                let khz: Vec<Hz> = fg.channels_khz.iter().map(|&k| k as Hz * KHZ).collect();
                assert_eq!(khz, g.channels);
            }
            let env = Env {
                spurs: &p.spurs,
                ..Env::new(p.region)
            };
            let prob = Problem {
                dev: p.dev,
                env: &env,
                fixed: &[],
                opts: p.opts,
            };
            for &a in t.channels_khz {
                for &b in t.channels_khz {
                    let got = t.pair(a, b);
                    if a == b {
                        assert_eq!(got, PairAdvice::SameChannel);
                        continue;
                    }
                    let m = search::assess_set(&prob, &[a as Hz * KHZ, b as Hz * KHZ]).margin();
                    let want = if m < 0 {
                        PairAdvice::Incompatible {
                            margin_khz: (m / KHZ) as i16,
                        }
                    } else {
                        PairAdvice::Compatible
                    };
                    assert_eq!(got, want, "{} {a} {b}", p.dev.name);
                }
            }
        }
    }

    #[test]
    fn every_group_is_compatible_and_legal() {
        for p in cached() {
            let env = Env {
                spurs: &p.spurs,
                ..Env::new(p.region)
            };
            for g in &p.groups {
                assert!(!g.channels.is_empty());
                if let Some(t) = g.worst {
                    assert!(t.margin >= 0, "{} {}: {:?}", p.dev.name, g.name, t);
                }
                for &c in &g.channels {
                    assert!(
                        place(p.dev, &env, c).is_ok(),
                        "{} {} {c}",
                        p.dev.name,
                        g.name
                    );
                    assert!(g.window.contains(Span::centred(c, p.dev.spectrum.occupied)));
                }
            }
        }
    }

    #[test]
    fn no_planned_edge_below_470() {
        for p in cached() {
            let all = p
                .groups
                .iter()
                .flat_map(|g| g.channels.iter())
                .chain(p.per_n.iter().flat_map(|r| r.channels.iter()));
            for &c in all {
                assert!(
                    c - p.dev.spectrum.occupied / 2 >= 470 * MHZ,
                    "{} {c}",
                    p.dev.name
                );
            }
        }
    }

    /// Jacob, 2026-10-16: the floor holds at the -40 dB skirt (the widest known width), with the
    /// margin for widths that are not analyser measurements.  The lowest planned channel of each
    /// table is the lowest centre the floor allows on the 25 kHz raster.
    #[test]
    fn the_40db_skirt_stays_above_470_with_its_margin() {
        for p in cached() {
            let d = p.dev;
            assert_eq!(d.min_edge, 470 * MHZ);
            assert_eq!(d.edge_margin, 100 * KHZ, "{}", d.name);
            let w = d.spectrum.widest();
            assert!(w >= d.spectrum.mask40 && w >= d.spectrum.occupied);
            let Some(low) = p
                .groups
                .iter()
                .flat_map(|g| g.channels.iter())
                .chain(p.per_n.iter().flat_map(|r| r.channels.iter()))
                .copied()
                .min()
            else {
                continue;
            };
            assert!(low - w / 2 - d.edge_margin >= 470 * MHZ, "{} {low}", d.name);
            assert!(low >= d.lowest_centre(), "{} {low}", d.name);
        }
        // The first channels (kHz): the -40 dB floor (si4463_dual_gapless 470.750, si4463_narrow
        // 470.550, fg23_4g1m 471.125, fg23_4g1n 470.775, fg23_4g2m 471.375, fg23_2g1m 471.300
        // with no spurs), then the first candidate clear of the set's lines.
        let first = |set: &str, name: &str| {
            cached()
                .iter()
                .find(|p| p.rig.name == set && p.dev.name == name)
                .unwrap()
                .groups
                .iter()
                .flat_map(|g| g.channels.iter().copied())
                .min()
                .unwrap()
                / KHZ
        };
        assert_eq!(first("teensy_bench", "si4463_dual_gapless"), 470_850);
        assert_eq!(first("teensy_bench", "si4463_narrow"), 470_650);
        assert_eq!(first("pico2_bench", "si4463_dual_gapless"), 471_000);
        assert_eq!(first("visioncb_bench", "si4463_dual_gapless"), 471_000);
        assert_eq!(first("visioncb_bench", "si4463_narrow"), 470_800);
        assert_eq!(first("product", "fg23_4g1m"), 471_375);
        assert_eq!(first("product", "fg23_4g1n"), 471_025);
        assert_eq!(first("product", "fg23_4g2m"), 471_625);
        assert_eq!(first("product", "fg23_2g1m"), 471_550);
    }

    /// Compact groups `C1`..: inside one window of `compact_channels` TV channels (or one segment
    /// without TV channels), at least `compact_min` channels, all compatible, in frequency order,
    /// and no channel in two of them.
    #[test]
    fn compact_groups_sit_in_one_window() {
        use osrf_chanplan_tables::PairAdvice;
        for p in cached().iter().filter(|p| !p.groups.is_empty()) {
            let t = fw(p);
            let compact: Vec<&Group> = p.groups.iter().filter(|g| g.kind == "compact").collect();
            assert!(!compact.is_empty(), "{} {}", p.region.name, p.dev.name);
            let mut seen: Vec<Hz> = Vec::new();
            for (k, g) in compact.iter().enumerate() {
                assert_eq!(g.name, format!("C{}", k + 1));
                assert!(g.channels.len() >= SETTINGS.compact_min);
                assert!(g.window.width() <= SETTINGS.compact_channels as Hz * 6 * MHZ);
                for &c in &g.channels {
                    assert!(g.window.contains(Span::centred(c, p.dev.spectrum.occupied)));
                    assert!(!seen.contains(&c));
                    seen.push(c);
                }
                if k > 0 {
                    assert!(compact[k - 1].window.hi <= g.window.lo);
                }
                for &a in &g.channels {
                    for &b in &g.channels {
                        if a != b {
                            let (a, b) = ((a / KHZ) as u32, (b / KHZ) as u32);
                            assert_eq!(t.pair(a, b), PairAdvice::Compatible);
                        }
                    }
                }
            }
            // Spread groups come first, then compact ones.
            let kinds: Vec<&str> = p.groups.iter().map(|g| g.kind).collect();
            assert!(kinds
                .windows(2)
                .all(|w| !(w[0] == "compact" && w[1] == "band")));
        }
    }

    #[test]
    fn si4463_tables_stay_below_525_and_fg23_covers_the_band() {
        for p in cached() {
            let all: Vec<Hz> = p
                .groups
                .iter()
                .flat_map(|g| g.channels.iter().copied())
                .collect();
            let b = p.dev.spectrum.occupied;
            // Inside 470-608 or the duplex gap, edges included; nothing in 608-614 (channel 37)
            // or 616-653; 653-657 only for a Part 74 licensee.
            for &c in &all {
                let (lo, hi) = (c - b / 2, c + (b - b / 2));
                let tv = lo >= 470 * MHZ && hi <= 608 * MHZ;
                let p74 = lo >= 653 * MHZ && hi <= 657 * MHZ;
                let p15 = lo >= 657 * MHZ && hi <= 663 * MHZ;
                assert!(
                    tv || p15 || (p74 && p.region.name == "us_part74_part15"),
                    "{} {} {c}",
                    p.region.name,
                    p.dev.name
                );
            }
            if p.dev.name.starts_with("si4463") {
                assert!(all.iter().all(|&c| c <= 525_000_000));
            }
            if p.dev.name == "fg23_4g1m" || p.dev.name == "fg23_4g1n" {
                assert!(all.iter().any(|&c| c > 600 * MHZ && c < 608 * MHZ));
                assert!(all.iter().any(|&c| c > 657 * MHZ));
                if p.region.name == "us_part74_part15" {
                    assert!(all.iter().any(|&c| c > 653 * MHZ && c < 657 * MHZ));
                }
            }
        }
    }

    /// Groups as Shure and Sennheiser lay them out: `G1`..`Gn`, largest first, each spread over
    /// the band, channels ascending, every two channels of a group compatible for two radios of
    /// one rack, and a later-found group's channels clear of the earlier ones' by the separation.
    #[test]
    fn groups_span_the_band() {
        use osrf_chanplan_tables::PairAdvice;
        for p in cached().iter().filter(|p| !p.groups.is_empty()) {
            let spread: Vec<&Group> = p.groups.iter().filter(|g| g.kind == "band").collect();
            assert!(!spread.is_empty(), "{} {}", p.region.name, p.dev.name);
            let r = p.region.span().unwrap();
            let band = Span::new(r.lo.max(SETTINGS.limit.lo), r.hi.min(SETTINGS.limit.hi));
            let t = fw(p);
            for (k, g) in spread.iter().enumerate() {
                assert_eq!(g.name, format!("G{}", k + 1));
                assert_eq!(g.kind, "band");
                assert_eq!(g.window, band);
                assert!(g.channels.len() >= SETTINGS.min_channels);
                assert!(g.channels.windows(2).all(|w| w[0] < w[1]));
                if k > 0 {
                    assert!(spread[k - 1].channels.len() >= g.channels.len());
                }
                for &a in &g.channels {
                    for &b in &g.channels {
                        if a != b {
                            let (a, b) = ((a / KHZ) as u32, (b / KHZ) as u32);
                            assert_eq!(t.pair(a, b), PairAdvice::Compatible, "{} {}", g.name, a);
                        }
                    }
                }
            }
            // G1 reaches both ends of the device's part of the band: within 10 % of its width.
            let top = band
                .hi
                .min(p.dev.tuning.iter().map(|s| s.hi).max().unwrap());
            let bottom = band
                .lo
                .max(p.dev.tuning.iter().map(|s| s.lo).min().unwrap());
            let slack = (top - bottom) / 10;
            let g1 = &spread[0].channels;
            assert!(g1[0] - bottom <= slack, "{} {}", p.region.name, p.dev.name);
            assert!(
                top - g1[g1.len() - 1] <= slack,
                "{} {}",
                p.region.name,
                p.dev.name
            );
            // No two spread groups share a channel (the separation is above zero).
            let mut all: Vec<Hz> = spread
                .iter()
                .flat_map(|g| g.channels.iter().copied())
                .collect();
            let n = all.len();
            all.sort_unstable();
            all.dedup();
            assert_eq!(all.len(), n, "{} {}", p.region.name, p.dev.name);
        }
    }

    /// docs/rf/channel_plan.md §6: no planned channel (groups and the per-N table) holds an
    /// `exclude` line of its set within its widest known span plus the guard, and every set's
    /// firmware tables name the set and its platforms.
    #[test]
    fn no_channel_holds_an_excluded_line() {
        use osrf_chanplan::spur::{self, Policy};
        for p in cached() {
            assert!(!p.spurs.is_empty(), "{}", p.rig.name);
            let all = p
                .groups
                .iter()
                .flat_map(|g| g.channels.iter())
                .chain(p.per_n.iter().flat_map(|r| r.channels.iter()));
            for &c in all {
                for x in p.spurs.iter().filter(|x| x.policy == Policy::Exclude) {
                    assert!(
                        spur::margin(p.dev, c, x) >= 0,
                        "{} {} {c}: {}",
                        p.rig.name,
                        p.dev.name,
                        rig::describe_spur(&p.rig, x)
                    );
                }
            }
            if !p.groups.is_empty() {
                let h = osrf_chanplan_tables::all::set(p.rig.name).unwrap();
                let names: Vec<&str> = p.rig.platforms.iter().map(|x| x.name).collect();
                assert_eq!(h.platforms, &names[..]);
            }
        }
        // Each set has the profiles its radios run, in both regions.
        for set in osrf_chanplan::hardware::SETS {
            for r in TABLE_REGIONS {
                for name in set.profiles {
                    assert!(cached().iter().any(|p| p.rig.name == set.name
                        && p.region.name == r.name
                        && p.dev.name == *name));
                }
            }
        }
    }

    /// Jacob's finding (2026-10-18): G1 of us_part15 `si4463_dual_gapless` before the spur model
    /// (470.750, 472.500, 482.900, 499.350, 518.650, 523.350 MHz).  On the bench Teensy the
    /// 3.072 MHz BCLK harmonics fall inside the carrier at 472.500 (x154 473.088), 482.900
    /// (x157 482.304) and 518.650 (x169 519.168), and 470.750 has x153 (470.016) 84 kHz under its
    /// edge, inside the 100 kHz guard; 499.350 and 523.350 are clear of BCLK.
    #[test]
    fn the_old_bench_g1_meets_the_teensy_lines() {
        use osrf_chanplan::region::Refusal;
        use osrf_chanplan::spur::Policy;
        let p = cached()
            .iter()
            .find(|p| {
                p.rig.name == "teensy_bench"
                    && p.region.name == "us_part15"
                    && p.dev.name == "si4463_dual_gapless"
            })
            .unwrap();
        let env = Env {
            spurs: &p.spurs,
            ..Env::new(p.region)
        };
        let bclk = |c: Hz| -> Option<u32> {
            p.spurs
                .iter()
                .filter(|x| x.policy == Policy::Exclude && x.n > 0)
                .filter(|x| {
                    p.rig.platforms[x.platform as usize].clocks[x.source as usize].hz == 3_072_000
                })
                .find(|x| osrf_chanplan::spur::margin(p.dev, c, x) < 0)
                .map(|x| x.n)
        };
        assert_eq!(bclk(470_750 * KHZ), Some(153));
        assert_eq!(bclk(472_500 * KHZ), Some(154));
        assert_eq!(bclk(482_900 * KHZ), Some(157));
        assert_eq!(bclk(518_650 * KHZ), Some(169));
        assert_eq!(bclk(499_350 * KHZ), None);
        assert_eq!(bclk(523_350 * KHZ), None);
        for c in [470_750, 472_500, 482_900, 518_650] {
            assert!(
                matches!(place(p.dev, &env, c * KHZ), Err(Refusal::Spur(_))),
                "{c}"
            );
        }
        // and the other two are clear of every line of the rig
        for c in [499_350, 523_350] {
            assert!(place(p.dev, &env, c * KHZ).is_ok(), "{c}");
        }
    }

    /// The engine's Teensy and Pico platforms carry the same clocks as `osrf-clock-plan`, which
    /// the Teensy boot log and the xtask config check use.
    #[test]
    fn platforms_agree_with_the_clock_plan() {
        use osrf_chanplan::hardware::{PICO2_CLOCKS, SI4463_MODULE, TEENSY41_CLOCKS};
        use osrf_clock_plan as cp;
        let find = |v: &[osrf_chanplan::spur::Clock<'static>], hz: u64| {
            v.iter().find(|c| c.hz as u64 == hz).copied()
        };
        for c in [
            cp::teensy41::SAI_BCLK,
            cp::teensy41::SAI_MCLK,
            cp::teensy41::XTAL,
            cp::teensy41::USB_HS,
        ] {
            let e = find(&TEENSY41_CLOCKS, c.hz).unwrap_or_else(|| panic!("{}", c.name));
            assert_eq!(e.tol_ppm, c.tol_ppm, "{}", c.name);
        }
        for c in [
            cp::pico2::XOSC,
            cp::pico2::MCLK,
            cp::pico2::BCLK,
            cp::pico2::QSPI_SCK,
        ] {
            let e = find(&PICO2_CLOCKS, c.hz).unwrap_or_else(|| panic!("{}", c.name));
            assert_eq!(e.tol_ppm, c.tol_ppm, "{}", c.name);
        }
        // the radio module's crystal: the same frequency (the engine takes the bench's 20 ppm
        // budget, the clock plan assumes 50 ppm)
        assert_eq!(SI4463_MODULE.clocks[0].hz as u64, cp::si4463::XO.hz);
        // the same harmonic arithmetic
        let (h, spread) = cp::teensy41::SAI_BCLK.harmonic(153);
        let e = find(&TEENSY41_CLOCKS, 3_072_000).unwrap().harmonic(153);
        assert_eq!(
            (e.lo, e.hi),
            (h as Hz - spread as Hz, h as Hz + spread as Hz)
        );
    }
}
