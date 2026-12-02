// SPDX-License-Identifier: AGPL-3.0-or-later
//! `cargo chanplan vectors`: shared test vectors for the engine's ports (`ports/`).
//!
//! The Rust crate (`core/chanplan`) is the reference.  This module runs it over a broad,
//! deterministic set of inputs and writes the inputs with the answers to
//! `core/chanplan/vectors/*.json`; the TypeScript and Python ports load the same files and must
//! give identical answers.  `vectors_are_current` (below) fails when the committed files are not
//! what this module makes.
//!
//! Format (all frequencies and widths integer Hz):
//!
//! * Every file is one JSON object.  Arrays of cases are written one case per line.
//! * `devices`: the devices the file uses, by name (built-in profiles and test devices).
//! * A carrier is `[centre, device_name]`.  An environment is `{region, excluded_tv, forbidden,
//!   spurs}` with `forbidden` as `[lo, hi]` pairs and `spurs` as spurs.  A problem is `{device,
//!   env, fixed, basis}`.
//! * A spur is `[lo, hi, policy, basis, platform, source, n]` (`policy` and `basis` the labels
//!   `exclude`/`flag`/`off` and `computed`/`measured`).  A platform is `{name, summary, clocks,
//!   lines}`, a clock `[name, hz, tol_ppm, policy, basis, source]`, a line `[hz, spread,
//!   level_db, policy, source]`.
//! * A term is `[kind, coeffs, sources, n_sources, victim, product_lo, product_hi, gap, guard,
//!   margin]`, `kind` being the Rust `imd::Kind` variant name.
//! * `Hz::MAX` as a margin ("no term") is `null`; a margin-floor of `null` is `Hz::MIN`.
//!
//! `plan.json` runs the host tool's own `plan_profile` and `firmware_table` (small settings), and
//! `tables.json` reads the committed firmware tables through `osrf-chanplan-tables`, so the ports
//! also match the group tables and the firmware lookups, not just the engine.
//!
//! The inputs come from a fixed xorshift generator and hand-picked edge cases, so the files only
//! change when the engine's answers (or this module) change.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use osrf_chanplan::device::{
    Class, Device, Guards, Spectrum, BUILTIN, FG23_2G2M, FG23_4G1M, FG23_4G1N, FG23_4G2M,
    OSRF_EDGE_MARGIN, OSRF_GUARDS, OSRF_MIN_EDGE, OSRF_RASTER, SI4463_DUAL_GAPLESS, SI4463_NARROW,
};
use osrf_chanplan::hardware;
use osrf_chanplan::imd::{self, Carrier, Kind, Options, Term, View, WidthBasis};
use osrf_chanplan::region::{
    place, Env, Placement, Refusal, Region, Segment, REGIONS, US_PART15, US_PART15_HAWAII,
    US_PART74, US_PART74_PART15,
};
use osrf_chanplan::search::{self, Limits, Problem, Scratch, Window, MAX_SET};
use osrf_chanplan::spur::{self, Basis, Clock, HwSet, Line, Platform, Policy, Spur};
use osrf_chanplan::{Hz, Span, KHZ, MHZ};
use osrf_chanplan_tables::select::key_hash;
use osrf_chanplan_tables::select::{above_floor, low_edge_khz};
use osrf_chanplan_tables::{label_of, PairAdvice, FLOOR_KHZ};

use crate::rig::{self, Rig, SpurRule};
use crate::{firmware_table, plan_profile, Settings};

// ---------------------------------------------------------------------------------------------
// A small JSON writer (the tool has no JSON dependency; key order is the order written).
// ---------------------------------------------------------------------------------------------

pub enum J {
    Null,
    Int(i64),
    Bool(bool),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    fn write(&self, out: &mut String) {
        match self {
            J::Null => out.push_str("null"),
            J::Int(i) => write!(out, "{i}").unwrap(),
            J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            J::Str(s) => {
                out.push('"');
                for c in s.chars() {
                    match c {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        c if (c as u32) < 0x20 => write!(out, "\\u{:04x}", c as u32).unwrap(),
                        c => out.push(c),
                    }
                }
                out.push('"');
            }
            J::Arr(v) => {
                out.push('[');
                for (i, x) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    x.write(out);
                }
                out.push(']');
            }
            J::Obj(v) => {
                out.push('{');
                for (i, (k, x)) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    J::Str(k.clone()).write(out);
                    out.push(':');
                    x.write(out);
                }
                out.push('}');
            }
        }
    }
}

fn s(x: &str) -> J {
    J::Str(x.to_string())
}
fn i(x: impl Into<i64>) -> J {
    J::Int(x.into())
}
fn arr<T>(v: impl IntoIterator<Item = T>, f: impl Fn(T) -> J) -> J {
    J::Arr(v.into_iter().map(f).collect())
}
fn obj(v: Vec<(&str, J)>) -> J {
    J::Obj(v.into_iter().map(|(k, x)| (k.to_string(), x)).collect())
}
fn opt_hz(x: Option<Hz>) -> J {
    x.map(J::Int).unwrap_or(J::Null)
}
/// `Hz::MAX` (no term) as null.
fn margin_j(m: Hz) -> J {
    if m == Hz::MAX {
        J::Null
    } else {
        J::Int(m)
    }
}
fn span_j(sp: Span) -> J {
    J::Arr(vec![J::Int(sp.lo), J::Int(sp.hi)])
}

/// A file: top-level fields, arrays of cases one per line.
fn file(fields: Vec<(&str, J)>) -> String {
    let mut out = String::from("{\n");
    let n = fields.len();
    for (k, (key, v)) in fields.into_iter().enumerate() {
        J::Str(key.to_string()).write(&mut out);
        out.push_str(": ");
        match v {
            J::Arr(items) if !items.is_empty() => {
                out.push_str("[\n");
                let m = items.len();
                for (j, x) in items.iter().enumerate() {
                    x.write(&mut out);
                    if j + 1 < m {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push(']');
            }
            J::Obj(items) if !items.is_empty() => {
                out.push_str("{\n");
                let m = items.len();
                for (j, (k2, x)) in items.iter().enumerate() {
                    J::Str(k2.clone()).write(&mut out);
                    out.push_str(": ");
                    x.write(&mut out);
                    if j + 1 < m {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push('}');
            }
            v => v.write(&mut out),
        }
        if k + 1 < n {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("}\n");
    out
}

// ---------------------------------------------------------------------------------------------
// Engine values as JSON.
// ---------------------------------------------------------------------------------------------

fn guards_j(g: &Guards) -> J {
    obj(vec![
        ("tx_tx", i(g.tx_tx)),
        ("im3_2tx", opt_hz(g.im3_2tx)),
        ("im3_3tx", opt_hz(g.im3_3tx)),
        ("im5_2tx", opt_hz(g.im5_2tx)),
        ("im5_3tx", opt_hz(g.im5_3tx)),
        ("im7_2tx", opt_hz(g.im7_2tx)),
        ("forbidden", i(g.forbidden)),
    ])
}

fn device_j(d: &Device) -> J {
    obj(vec![
        ("name", s(d.name)),
        ("radio_profile", s(d.radio_profile)),
        ("summary", s(d.summary)),
        ("class", s(d.class.label())),
        ("occupied", i(d.spectrum.occupied)),
        ("skirt", i(d.spectrum.skirt)),
        ("mask40", i(d.spectrum.mask40)),
        ("tuning", arr(d.tuning.iter(), |t| span_j(*t))),
        ("min_edge", i(d.min_edge)),
        ("edge_margin", i(d.edge_margin)),
        ("raster", i(d.raster)),
        ("guards", guards_j(&d.guards)),
        ("provisional", J::Bool(d.provisional)),
        ("source", s(d.source)),
        ("min_spacing", i(d.min_spacing())),
        ("widest", i(d.spectrum.widest())),
        ("lowest_centre", i(d.lowest_centre())),
    ])
}

fn segment_j(sg: &Segment) -> J {
    obj(vec![
        ("lo", i(sg.span.lo)),
        ("hi", i(sg.span.hi)),
        ("label", s(sg.label)),
        ("channel_width", i(sg.channel_width)),
        ("first_channel", i(sg.first_channel)),
        (
            "wmas",
            sg.wmas
                .map(|w| {
                    obj(vec![
                        ("max_bw", i(w.max_bw)),
                        ("single_channel", J::Bool(w.single_channel)),
                        ("power_le_1mhz_mw", i(w.power_le_1mhz_mw)),
                        ("power_gt_1mhz_mw", i(w.power_gt_1mhz_mw)),
                    ])
                })
                .unwrap_or(J::Null),
        ),
        (
            "mic",
            sg.mic
                .map(|m| {
                    obj(vec![
                        ("max_bw", i(m.max_bw)),
                        ("offset_step", i(m.offset_step)),
                        ("power_mw", i(m.power_mw)),
                    ])
                })
                .unwrap_or(J::Null),
        ),
        ("power_ref", s(sg.power_ref.label())),
        ("cite", s(sg.cite)),
    ])
}

fn region_j(r: &Region) -> J {
    obj(vec![
        ("name", s(r.name)),
        ("summary", s(r.summary)),
        ("segments", arr(r.segments.iter(), segment_j)),
    ])
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::TxTx => "TxTx",
        Kind::Im3x2 => "Im3x2",
        Kind::Im3x3 => "Im3x3",
        Kind::Im5x2 => "Im5x2",
        Kind::Im5x3 => "Im5x3",
        Kind::Im7x2 => "Im7x2",
    }
}

const KINDS: [Kind; 6] = [
    Kind::TxTx,
    Kind::Im3x2,
    Kind::Im3x3,
    Kind::Im5x2,
    Kind::Im5x3,
    Kind::Im7x2,
];

fn term_j(t: &Term) -> J {
    J::Arr(vec![
        s(kind_name(t.kind)),
        arr(t.coeffs.iter(), |&c| i(c)),
        arr(t.sources.iter(), |&c| i(c)),
        i(t.n_sources),
        i(t.victim),
        i(t.product.lo),
        i(t.product.hi),
        i(t.gap),
        i(t.guard),
        i(t.margin),
    ])
}

fn opt_term(t: &Option<Term>) -> J {
    t.as_ref().map(term_j).unwrap_or(J::Null)
}

fn basis_name(b: WidthBasis) -> &'static str {
    match b {
        WidthBasis::Occupied => "occupied",
        WidthBasis::Skirt => "skirt",
        WidthBasis::Point => "point",
    }
}

fn refusal_j(r: Refusal) -> Vec<J> {
    match r {
        Refusal::NotTunable => vec![s("NotTunable")],
        Refusal::BelowMinEdge => vec![s("BelowMinEdge")],
        Refusal::OffRaster => vec![s("OffRaster")],
        Refusal::OutsideBand => vec![s("OutsideBand")],
        Refusal::ClassNotAllowed => vec![s("ClassNotAllowed")],
        Refusal::TooWide => vec![s("TooWide")],
        Refusal::StraddlesTvChannel => vec![s("StraddlesTvChannel")],
        Refusal::ExcludedTvChannel(c) => vec![s("ExcludedTvChannel"), i(c)],
        Refusal::Forbidden(k) => vec![s("Forbidden"), i(k as i64)],
        Refusal::Spur(k) => vec![s("Spur"), i(k as i64)],
    }
}

/// `[centre, "ok", segment, channel|null, power_mw, power_ref]` or `[centre, refusal, arg?]`.
fn place_j(centre: Hz, r: Result<Placement, Refusal>) -> J {
    let mut v = vec![i(centre)];
    match r {
        Ok(p) => {
            v.push(s("ok"));
            v.push(i(p.segment as i64));
            v.push(p.channel.map(i).unwrap_or(J::Null));
            v.push(i(p.power_mw));
            v.push(s(p.power_ref.label()));
        }
        Err(e) => v.extend(refusal_j(e)),
    }
    J::Arr(v)
}

fn spur_j(x: &Spur) -> J {
    J::Arr(vec![
        i(x.span.lo),
        i(x.span.hi),
        s(x.policy.label()),
        s(x.basis.label()),
        i(x.platform),
        i(x.source),
        i(x.n),
    ])
}

fn clock_j(c: &Clock) -> J {
    J::Arr(vec![
        s(c.name),
        i(c.hz),
        i(c.tol_ppm),
        s(c.policy.label()),
        s(c.basis.label()),
        s(c.source),
    ])
}

fn line_j(l: &Line) -> J {
    J::Arr(vec![
        i(l.hz),
        i(l.spread),
        i(l.level_db),
        s(l.policy.label()),
        s(l.source),
    ])
}

fn platform_j(p: &Platform) -> J {
    obj(vec![
        ("name", s(p.name)),
        ("summary", s(p.summary)),
        ("clocks", arr(p.clocks.iter(), clock_j)),
        ("lines", arr(p.lines.iter(), line_j)),
    ])
}

fn set_j(h: &HwSet) -> J {
    obj(vec![
        ("name", s(h.name)),
        ("summary", s(h.summary)),
        ("platforms", arr(h.platforms.iter(), |p| s(p.name))),
        ("profiles", arr(h.profiles.iter(), |p| s(p))),
    ])
}

fn window_j(w: &Window) -> J {
    J::Arr(vec![
        i(w.span.lo),
        i(w.span.hi),
        i(w.first_channel),
        i(w.last_channel),
    ])
}

// ---------------------------------------------------------------------------------------------
// Test devices (besides the built-in profiles).
// ---------------------------------------------------------------------------------------------

const NO_GUARDS: Guards = Guards {
    tx_tx: 0,
    im3_2tx: None,
    im3_3tx: None,
    im5_2tx: None,
    im5_3tx: None,
    im7_2tx: None,
    forbidden: 0,
};
const MIC_GUARDS: Guards = Guards {
    tx_tx: 150 * KHZ,
    im3_2tx: Some(50 * KHZ),
    im3_3tx: Some(25 * KHZ),
    im5_2tx: Some(0),
    im5_3tx: None,
    im7_2tx: None,
    forbidden: 0,
};

/// `core/chanplan` tests' 200 kHz microphone tuning 470-700 MHz.
const TEST_MIC: Device<'static> = Device {
    name: "test_mic",
    radio_profile: "",
    summary: "200 kHz single-channel microphone, 470-700 MHz",
    class: Class::WirelessMic,
    spectrum: Spectrum {
        occupied: 200 * KHZ,
        skirt: 0,
        mask40: 0,
    },
    tuning: &[Span::new(470 * MHZ, 700 * MHZ)],
    min_edge: 0,
    edge_margin: 0,
    raster: 25 * KHZ,
    guards: MIC_GUARDS,
    provisional: true,
    source: "test",
};
/// Narrowband practice in point mode: 3rd order 150 kHz edge guard, no 5th.
const TEST_MIC_POINT: Device<'static> = Device {
    name: "test_mic_point",
    guards: Guards {
        im3_2tx: Some(150 * KHZ),
        im5_2tx: None,
        ..MIC_GUARDS
    },
    ..TEST_MIC
};
const TEST_MIC_5K: Device<'static> = Device {
    name: "test_mic_5k",
    raster: 5 * KHZ,
    ..TEST_MIC
};
const TEST_MIC_RASTER0: Device<'static> = Device {
    name: "test_mic_raster0",
    raster: 0,
    tuning: &[Span::new(50 * MHZ, 700 * MHZ)],
    ..TEST_MIC
};
const TEST_MIC_250K: Device<'static> = Device {
    name: "test_mic_250k",
    spectrum: Spectrum {
        occupied: 250 * KHZ,
        skirt: 0,
        mask40: 0,
    },
    ..TEST_MIC
};
/// Another system's narrowband carrier (venue `[[fixed]]`: only the given guards).
const OTHER_NARROW: Device<'static> = Device {
    name: "other_narrow",
    radio_profile: "",
    summary: "other system",
    class: Class::WirelessMic,
    spectrum: Spectrum {
        occupied: 200 * KHZ,
        skirt: 0,
        mask40: 0,
    },
    tuning: &[],
    min_edge: 0,
    edge_margin: 0,
    raster: 0,
    guards: Guards {
        tx_tx: 100 * KHZ,
        im3_2tx: Some(25 * KHZ),
        im3_3tx: Some(25 * KHZ),
        ..NO_GUARDS
    },
    provisional: true,
    source: "test",
};
const OTHER_IEM: Device<'static> = Device {
    name: "other_iem",
    spectrum: Spectrum {
        occupied: 174 * KHZ,
        skirt: 0,
        mask40: 0,
    },
    guards: Guards {
        tx_tx: 200 * KHZ,
        im3_2tx: Some(50 * KHZ),
        im5_2tx: Some(25 * KHZ),
        ..NO_GUARDS
    },
    ..OTHER_NARROW
};
/// Every product order on, odd guards, a skirt: exercises every pattern.
const TEST_ALL_ORDERS: Device<'static> = Device {
    name: "test_all_orders",
    radio_profile: "",
    summary: "every product order checked",
    class: Class::Wmas,
    spectrum: Spectrum {
        occupied: 600 * KHZ,
        skirt: 900 * KHZ,
        mask40: 1_000 * KHZ,
    },
    tuning: &[Span::new(400 * MHZ, 700 * MHZ)],
    min_edge: 0,
    edge_margin: 0,
    raster: 5 * KHZ,
    guards: Guards {
        tx_tx: 200 * KHZ,
        im3_2tx: Some(50 * KHZ),
        im3_3tx: Some(50 * KHZ),
        im5_2tx: Some(25 * KHZ),
        im5_3tx: Some(0),
        im7_2tx: Some(0),
        forbidden: 50 * KHZ,
    },
    provisional: true,
    source: "test",
};
/// Odd widths (integer halves round down on the low side), two tuning ranges, 1 kHz raster.
const TEST_ODD_WIDTH: Device<'static> = Device {
    name: "test_odd_width",
    radio_profile: "",
    summary: "odd widths",
    class: Class::Wmas,
    spectrum: Spectrum {
        occupied: 1_234_567,
        skirt: 1_500_001,
        mask40: 0,
    },
    tuning: &[
        Span::new(470 * MHZ, 600 * MHZ),
        Span::new(650 * MHZ, 700 * MHZ),
    ],
    min_edge: OSRF_MIN_EDGE,
    edge_margin: 0,
    raster: KHZ,
    guards: OSRF_GUARDS,
    provisional: true,
    source: "test",
};
const SI4463_NOFLOOR: Device<'static> = Device {
    name: "si4463_nofloor",
    min_edge: 0,
    ..SI4463_DUAL_GAPLESS
};
const FG23_4G1M_NOFLOOR: Device<'static> = Device {
    name: "fg23_4g1m_nofloor",
    min_edge: 0,
    ..FG23_4G1M
};
const TEST_WMAS_4500K: Device<'static> = Device {
    name: "test_wmas_4500k",
    radio_profile: "",
    summary: "4.5 MHz WMAS",
    class: Class::Wmas,
    spectrum: Spectrum {
        occupied: 4_500 * KHZ,
        skirt: 0,
        mask40: 0,
    },
    tuning: &[Span::new(400 * MHZ, 700 * MHZ)],
    min_edge: 0,
    edge_margin: 0,
    raster: OSRF_RASTER,
    guards: OSRF_GUARDS,
    provisional: true,
    source: "test",
};
const TEST_WMAS_6500K: Device<'static> = Device {
    name: "test_wmas_6500k",
    spectrum: Spectrum {
        occupied: 6_500 * KHZ,
        skirt: 0,
        mask40: 0,
    },
    ..TEST_WMAS_4500K
};
const TEST_VHF_WMAS: Device<'static> = Device {
    name: "test_vhf_wmas",
    radio_profile: "",
    summary: "1 MHz WMAS tuning VHF and UHF, no floor",
    class: Class::Wmas,
    spectrum: Spectrum {
        occupied: 1_000 * KHZ,
        skirt: 0,
        mask40: 0,
    },
    tuning: &[
        Span::new(50 * MHZ, 250 * MHZ),
        Span::new(470 * MHZ, 700 * MHZ),
    ],
    min_edge: 0,
    edge_margin: 0,
    raster: OSRF_RASTER,
    guards: OSRF_GUARDS,
    provisional: true,
    source: "test",
};

/// A 1.3 MHz WMAS with a wider -40 dB width (1.5 MHz) and no raster: the spur rule's edges to
/// the hertz.
const TEST_WMAS_RASTER0: Device<'static> = Device {
    name: "test_wmas_raster0",
    radio_profile: "",
    summary: "1.3 MHz WMAS, -40 dB 1.5 MHz, no raster, no floor",
    class: Class::Wmas,
    spectrum: Spectrum {
        occupied: 1_300 * KHZ,
        skirt: 0,
        mask40: 1_500 * KHZ,
    },
    tuning: &[Span::new(400 * MHZ, 700 * MHZ)],
    min_edge: 0,
    edge_margin: 0,
    raster: 0,
    guards: OSRF_GUARDS,
    provisional: true,
    source: "test",
};

const EXTRA: [&Device<'static>; 16] = [
    &TEST_MIC,
    &TEST_MIC_POINT,
    &TEST_MIC_5K,
    &TEST_MIC_RASTER0,
    &TEST_MIC_250K,
    &OTHER_NARROW,
    &OTHER_IEM,
    &TEST_ALL_ORDERS,
    &TEST_ODD_WIDTH,
    &SI4463_NOFLOOR,
    &FG23_4G1M_NOFLOOR,
    &TEST_WMAS_4500K,
    &TEST_WMAS_6500K,
    &TEST_VHF_WMAS,
    &SI4463_NARROW,
    &TEST_WMAS_RASTER0,
];

fn all_devices() -> Vec<&'static Device<'static>> {
    let mut v: Vec<&'static Device<'static>> = BUILTIN.to_vec();
    for d in EXTRA {
        if !v.iter().any(|x| x.name == d.name) {
            v.push(d);
        }
    }
    v
}

fn devices_j() -> J {
    J::Obj(
        all_devices()
            .into_iter()
            .map(|d| (d.name.to_string(), device_j(d)))
            .collect(),
    )
}

// ---------------------------------------------------------------------------------------------
// Inputs.
// ---------------------------------------------------------------------------------------------

/// xorshift64*: fixed seed per file, so the inputs never change.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn pick<T: Copy>(&mut self, v: &[T]) -> T {
        v[self.below(v.len() as u64) as usize]
    }
}

#[derive(Clone)]
struct EnvSpec {
    region: &'static Region<'static>,
    excluded: Vec<u8>,
    forbidden: Vec<Span>,
    spurs: Vec<Spur>,
}

impl EnvSpec {
    fn plain(region: &'static Region<'static>) -> Self {
        EnvSpec {
            region,
            excluded: vec![],
            forbidden: vec![],
            spurs: vec![],
        }
    }
    /// `plain` with a built-in hardware set's spurs (built-in clocks only, no measured files)
    /// under `rule`.
    fn with_set(
        region: &'static Region<'static>,
        set: &'static HwSet<'static>,
        rule: SpurRule,
    ) -> Self {
        EnvSpec {
            spurs: rig::spurs_of(&builtin_rig(set), SMALL.limit, rule),
            ..EnvSpec::plain(region)
        }
    }
    fn env(&self) -> Env<'_> {
        Env {
            region: self.region,
            excluded_tv: &self.excluded,
            forbidden: &self.forbidden,
            spurs: &self.spurs,
        }
    }
    fn json(&self) -> J {
        obj(vec![
            ("region", s(self.region.name)),
            ("excluded_tv", arr(self.excluded.iter(), |&c| i(c))),
            ("forbidden", arr(self.forbidden.iter(), |f| span_j(*f))),
            ("spurs", arr(self.spurs.iter(), spur_j)),
        ])
    }
}

fn envs() -> Vec<EnvSpec> {
    vec![
        EnvSpec::plain(&US_PART15),
        EnvSpec::plain(&US_PART15_HAWAII),
        EnvSpec::plain(&US_PART74),
        EnvSpec {
            region: &US_PART15,
            excluded: vec![14, 15, 22, 36],
            forbidden: vec![
                Span::new(480 * MHZ, 480 * MHZ),
                Span::new(500_950 * KHZ, 501_050 * KHZ),
                Span::new(655 * MHZ, 656 * MHZ),
                Span::new(660 * MHZ, 660 * MHZ),
            ],
            spurs: vec![],
        },
        EnvSpec {
            region: &US_PART74,
            excluded: vec![17],
            forbidden: vec![Span::new(524_500 * KHZ, 524_600 * KHZ)],
            spurs: vec![],
        },
        EnvSpec::plain(&US_PART74_PART15),
        // Our own hardware's lines: the bench Teensy rig, and the product rig with every line
        // excluding (its flag lines too).
        EnvSpec::with_set(&US_PART15, &hardware::TEENSY_BENCH, SpurRule::Data),
        EnvSpec::with_set(&US_PART74_PART15, &hardware::PRODUCT, SpurRule::AllExclude),
    ]
}

/// A built-in set's platforms as they are in the engine (no measured files: the vectors do not
/// depend on `channel_plans/spurs/`).
fn builtin_rig(set: &'static HwSet<'static>) -> Rig<'static> {
    Rig {
        name: set.name,
        summary: set.summary,
        platforms: set.platforms.to_vec(),
    }
}

struct Prob {
    dev: &'static Device<'static>,
    env: EnvSpec,
    fixed: Vec<(Hz, &'static Device<'static>)>,
    basis: WidthBasis,
}

impl Prob {
    fn new(dev: &'static Device<'static>, env: EnvSpec) -> Self {
        Prob {
            dev,
            env,
            fixed: vec![],
            basis: WidthBasis::Occupied,
        }
    }
    fn fixed(mut self, f: &[(Hz, &'static Device<'static>)]) -> Self {
        self.fixed = f.to_vec();
        self
    }
    fn basis(mut self, b: WidthBasis) -> Self {
        self.basis = b;
        self
    }
    fn with<R>(&self, f: impl FnOnce(&Problem) -> R) -> R {
        let env = self.env.env();
        let fixed: Vec<Carrier> = self
            .fixed
            .iter()
            .map(|&(c, d)| Carrier::new(c, d))
            .collect();
        let p = Problem {
            dev: self.dev,
            env: &env,
            fixed: &fixed,
            opts: Options { basis: self.basis },
        };
        f(&p)
    }
    fn json(&self) -> J {
        obj(vec![
            ("device", s(self.dev.name)),
            ("env", self.env.json()),
            ("fixed", carriers_j(&self.fixed)),
            ("basis", s(basis_name(self.basis))),
        ])
    }
}

fn carriers_j(v: &[(Hz, &'static Device<'static>)]) -> J {
    arr(v.iter(), |&(c, d)| J::Arr(vec![i(c), s(d.name)]))
}

fn mhz(x: f64) -> Hz {
    (x * 1e6).round() as Hz
}

// ---------------------------------------------------------------------------------------------
// data.json: constants, built-in devices and regions.
// ---------------------------------------------------------------------------------------------

fn data() -> String {
    file(vec![
        (
            "constants",
            obj(vec![
                ("KHZ", i(KHZ)),
                ("MHZ", i(MHZ)),
                ("MAX_SET", i(MAX_SET as i64)),
                ("OSRF_RASTER", i(OSRF_RASTER)),
                ("OSRF_MIN_EDGE", i(OSRF_MIN_EDGE)),
                ("OSRF_EDGE_MARGIN", i(OSRF_EDGE_MARGIN)),
                ("OSRF_GUARDS", guards_j(&OSRF_GUARDS)),
            ]),
        ),
        (
            "kinds",
            arr(KINDS, |k| J::Arr(vec![s(kind_name(k)), s(k.label())])),
        ),
        ("builtin", arr(BUILTIN, device_j)),
        ("regions", arr(REGIONS, region_j)),
        ("platforms", arr(hardware::PLATFORMS, platform_j)),
        ("sets", arr(hardware::SETS, set_j)),
    ])
}

// ---------------------------------------------------------------------------------------------
// spans.json: span arithmetic and segment channel helpers.
// ---------------------------------------------------------------------------------------------

fn spans() -> String {
    let mut rng = Rng(0x5eed_0001);
    let mut centred = Vec::new();
    for _ in 0..60 {
        let c = 400 * MHZ + rng.below(300 * MHZ as u64) as Hz;
        let w = rng.pick(&[
            0, 1, 2, 3, 199_999, 200_000, 1_234_567, 1_300_000, 6_000_001,
        ]);
        let sp = Span::centred(c, w);
        centred.push(J::Arr(vec![
            i(c),
            i(w),
            i(sp.lo),
            i(sp.hi),
            i(sp.width()),
            i(sp.centre()),
        ]));
    }
    let mut gaps = Vec::new();
    for _ in 0..80 {
        let a_lo = rng.below(1000) as Hz;
        let a = Span::new(a_lo, a_lo + rng.below(300) as Hz);
        let b_lo = rng.below(1000) as Hz;
        let b = Span::new(b_lo, b_lo + rng.below(300) as Hz);
        gaps.push(J::Arr(vec![
            span_j(a),
            span_j(b),
            i(a.gap(b)),
            J::Bool(a.contains(b)),
            J::Bool(a.contains_point(b.lo)),
        ]));
    }
    let mut segs = Vec::new();
    for r in REGIONS {
        for (k, sg) in r.segments.iter().enumerate() {
            let mut pts = vec![
                sg.span.lo - 1,
                sg.span.lo,
                sg.span.lo + 1,
                sg.span.hi - 1,
                sg.span.hi,
                sg.span.hi + 1,
            ];
            for _ in 0..12 {
                pts.push(sg.span.lo + rng.below(sg.span.width() as u64) as Hz);
            }
            if sg.channelised() {
                let mut e = sg.span.lo + sg.channel_width;
                while e < sg.span.hi {
                    pts.extend([e - 1, e, e + 1]);
                    e += sg.channel_width;
                }
            }
            let ch_of = arr(pts, |f| {
                J::Arr(vec![i(f), sg.channel_of(f).map(i).unwrap_or(J::Null)])
            });
            let lo = sg.first_channel.saturating_sub(1);
            let hi = sg.last_channel().map(|c| c + 1).unwrap_or(1);
            let ch_span = arr(lo..=hi, |c| {
                J::Arr(vec![
                    i(c),
                    sg.channel_span(c).map(span_j).unwrap_or(J::Null),
                ])
            });
            segs.push(obj(vec![
                ("region", s(r.name)),
                ("segment", i(k as i64)),
                ("channelised", J::Bool(sg.channelised())),
                ("last_channel", sg.last_channel().map(i).unwrap_or(J::Null)),
                ("allows_wmas", J::Bool(sg.allows(Class::Wmas))),
                ("allows_mic", J::Bool(sg.allows(Class::WirelessMic))),
                ("channel_of", ch_of),
                ("channel_span", ch_span),
            ]));
        }
    }
    let region_spans = arr(REGIONS, |r| {
        J::Arr(vec![s(r.name), r.span().map(span_j).unwrap_or(J::Null)])
    });
    file(vec![
        ("centred", J::Arr(centred)),
        ("gap", J::Arr(gaps)),
        ("region_span", region_spans),
        ("segments", J::Arr(segs)),
    ])
}

// ---------------------------------------------------------------------------------------------
// imd.json: product enumeration (every term), worst terms, margin floors.
// ---------------------------------------------------------------------------------------------

/// Carriers as `(centre, device)`.
type Carriers = Vec<(Hz, &'static Device<'static>)>;

fn random_set(rng: &mut Rng, n_chosen: usize, n_fixed: usize) -> (Carriers, Carriers) {
    let chosen_pool: [&'static Device<'static>; 8] = [
        &TEST_MIC,
        &SI4463_DUAL_GAPLESS,
        &FG23_4G1M,
        &FG23_4G2M,
        &TEST_ALL_ORDERS,
        &TEST_ODD_WIDTH,
        &TEST_MIC_POINT,
        &SI4463_NARROW,
    ];
    let fixed_pool: [&'static Device<'static>; 4] =
        [&OTHER_NARROW, &OTHER_IEM, &TEST_MIC, &FG23_4G1M];
    // One device for the whole chosen set half the time (as the search uses), mixed otherwise.
    let same = rng.below(2) == 0;
    let d0 = rng.pick(&chosen_pool);
    let spread = rng.pick(&[3 * MHZ, 6 * MHZ, 12 * MHZ, 24 * MHZ]);
    let step = rng.pick(&[KHZ, 25 * KHZ, 100 * KHZ]);
    let mut centre = || 490 * MHZ + (rng.below((spread / step) as u64) as Hz) * step;
    let mut chosen = Vec::new();
    for _ in 0..n_chosen {
        chosen.push((centre(), d0));
    }
    let mut fixed = Vec::new();
    for _ in 0..n_fixed {
        fixed.push((centre(), d0));
    }
    for c in chosen.iter_mut() {
        if !same {
            c.1 = rng.pick(&chosen_pool);
        }
    }
    for c in fixed.iter_mut() {
        c.1 = rng.pick(&fixed_pool);
    }
    (chosen, fixed)
}

fn with_view<R>(
    chosen: &[(Hz, &'static Device<'static>)],
    fixed: &[(Hz, &'static Device<'static>)],
    f: impl FnOnce(&View) -> R,
) -> R {
    let c: Vec<Carrier> = chosen.iter().map(|&(x, d)| Carrier::new(x, d)).collect();
    let x: Vec<Carrier> = fixed.iter().map(|&(x, d)| Carrier::new(x, d)).collect();
    f(&View::new(&c, &x))
}

const BASES: [WidthBasis; 3] = [WidthBasis::Occupied, WidthBasis::Skirt, WidthBasis::Point];

fn imd_cases() -> String {
    let mut rng = Rng(0x5eed_0002);
    // Structured sets first (the crate's own unit-test shapes), then random ones.
    let mut sets: Vec<(Carriers, Carriers)> = vec![
        (
            vec![
                (mhz(500.0), &TEST_MIC),
                (mhz(501.0), &TEST_MIC),
                (mhz(502.0), &TEST_MIC),
            ],
            vec![],
        ),
        (
            vec![
                (mhz(500.0), &TEST_MIC),
                (mhz(501.0), &TEST_MIC),
                (mhz(504.5), &TEST_MIC),
            ],
            vec![],
        ),
        (
            vec![
                (mhz(500.0), &TEST_MIC),
                (mhz(501.4), &TEST_MIC),
                (mhz(501.7), &TEST_MIC),
                (mhz(503.1), &TEST_MIC),
            ],
            vec![],
        ),
        (
            vec![
                (mhz(500.0), &SI4463_DUAL_GAPLESS),
                (mhz(505.0), &FG23_4G2M),
                (mhz(512.0), &FG23_4G1M),
                (mhz(530.0), &FG23_4G1M),
            ],
            vec![],
        ),
        (
            vec![
                (mhz(500.0), &SI4463_DUAL_GAPLESS),
                (mhz(503.0), &SI4463_DUAL_GAPLESS),
                (mhz(508.0), &SI4463_DUAL_GAPLESS),
            ],
            vec![],
        ),
        (
            vec![
                (mhz(500.0), &TEST_ALL_ORDERS),
                (mhz(500.8), &TEST_ALL_ORDERS),
                (mhz(503.3), &TEST_ALL_ORDERS),
                (mhz(504.1), &TEST_ALL_ORDERS),
            ],
            vec![(mhz(506.0), &OTHER_IEM)],
        ),
        (
            vec![(mhz(500.0), &SI4463_DUAL_GAPLESS)],
            vec![(mhz(501.0), &OTHER_NARROW), (mhz(502.0), &OTHER_NARROW)],
        ),
        (vec![(mhz(500.0), &SI4463_DUAL_GAPLESS)], vec![]),
        (
            vec![],
            vec![
                (mhz(500.0), &OTHER_NARROW),
                (mhz(501.0), &OTHER_NARROW),
                (mhz(502.0), &OTHER_NARROW),
            ],
        ),
        (
            vec![
                (mhz(500.0), &SI4463_DUAL_GAPLESS),
                (mhz(501.7), &SI4463_DUAL_GAPLESS),
            ],
            vec![],
        ),
    ];
    for k in 0..60 {
        let total = 2 + (k % 4);
        let nf = rng.below(3).min(total as u64 - 1) as usize;
        sets.push(random_set(&mut rng, total - nf, nf));
    }
    let mut walk_cases = Vec::new();
    for (k, (chosen, fixed)) in sets.iter().enumerate() {
        let n = chosen.len() + fixed.len();
        let basis = BASES[k % 3];
        let involves: Vec<Option<usize>> = if k % 3 == 2 && n > 0 {
            vec![None, Some(rng.below(n as u64) as usize)]
        } else {
            vec![None]
        };
        for inv in involves {
            let terms = with_view(chosen, fixed, |v| {
                let mut t = Vec::new();
                imd::walk(v, inv, &Options { basis }, |x| {
                    t.push(term_j(x));
                    true
                });
                t
            });
            walk_cases.push(obj(vec![
                ("chosen", carriers_j(chosen)),
                ("fixed", carriers_j(fixed)),
                ("involve", inv.map(|x| i(x as i64)).unwrap_or(J::Null)),
                ("basis", s(basis_name(basis))),
                ("terms", J::Arr(terms)),
            ]));
        }
    }

    // Worst terms and floors on bigger sets.
    let mut assess_cases = Vec::new();
    for k in 0..160 {
        let total = 2 + (k % 7);
        let nf = rng.below(3).min(total as u64 - 1) as usize;
        let (chosen, fixed) = random_set(&mut rng, total - nf, nf);
        let basis = BASES[rng.below(3) as usize];
        let opts = Options { basis };
        let n = chosen.len() + fixed.len();
        let mut per_involve = Vec::new();
        for inv in std::iter::once(None).chain((0..n).map(Some)) {
            let (w, floors) = with_view(&chosen, &fixed, |v| {
                let w = imd::assess(v, inv, &opts);
                let floors: Vec<J> = [None, Some(-500 * KHZ), Some(0), Some(200 * KHZ)]
                    .iter()
                    .map(|&fl| margin_j(imd::margin_floor(v, inv, &opts, fl.unwrap_or(Hz::MIN))))
                    .collect();
                (w, floors)
            });
            per_involve.push(obj(vec![
                ("involve", inv.map(|x| i(x as i64)).unwrap_or(J::Null)),
                ("any", opt_term(&w.any)),
                ("imd", opt_term(&w.imd)),
                ("margin", margin_j(w.margin())),
                ("floors", J::Arr(floors)),
            ]));
        }
        assess_cases.push(obj(vec![
            ("chosen", carriers_j(&chosen)),
            ("fixed", carriers_j(&fixed)),
            ("basis", s(basis_name(basis))),
            ("results", J::Arr(per_involve)),
        ]));
    }
    file(vec![
        ("devices", devices_j()),
        (
            "floors",
            J::Arr(vec![J::Null, i(-500 * KHZ), i(0), i(200 * KHZ)]),
        ),
        ("walk", J::Arr(walk_cases)),
        ("assess", J::Arr(assess_cases)),
    ])
}

// ---------------------------------------------------------------------------------------------
// place.json: the rules, one carrier at a time.
// ---------------------------------------------------------------------------------------------

fn place_cases() -> String {
    let mut rng = Rng(0x5eed_0003);
    let edges_mhz: [Hz; 27] = [
        54, 72, 76, 88, 174, 195, 216, 420, 470, 476, 482, 488, 494, 500, 524, 525, 530, 557, 602,
        608, 611, 614, 616, 653, 657, 663, 727,
    ];
    let offs: [Hz; 25] = [
        -3_250_000, -1_300_000, -700_000, -650_000, -625_000, -600_000, -500_000, -450_000,
        -100_000, -25_000, -5_000, -1_000, 0, 1_000, 5_000, 10_000, 25_000, 100_000, 450_000,
        500_000, 600_000, 650_000, 700_000, 1_300_000, 3_250_000,
    ];
    let mut base = Vec::new();
    for e in edges_mhz {
        for o in offs {
            base.push(e * MHZ + o);
        }
    }
    let mut cases = Vec::new();
    let es = envs();
    for d in all_devices() {
        for (k, e) in es.iter().enumerate() {
            // Every device on us_part15; the others for the built-ins and a few test devices.
            let wide = BUILTIN.iter().any(|b| b.name == d.name)
                || [
                    "test_mic",
                    "test_mic_raster0",
                    "test_vhf_wmas",
                    "test_wmas_4500k",
                ]
                .contains(&d.name);
            if k > 0 && !wide {
                continue;
            }
            let mut pts = base.clone();
            for _ in 0..40 {
                pts.push(460 * MHZ + rng.below(210_000) as Hz * KHZ);
            }
            for _ in 0..10 {
                pts.push(50 * MHZ + rng.below(200_000_000) as Hz);
            }
            let env = e.env();
            let res = arr(pts, |c| place_j(c, place(d, &env, c)));
            cases.push(obj(vec![
                ("device", s(d.name)),
                ("env", e.json()),
                ("results", res),
            ]));
        }
    }
    file(vec![("devices", devices_j()), ("cases", J::Arr(cases))])
}

// ---------------------------------------------------------------------------------------------
// sets.json: pair and set verdicts through `assess_set`.
// ---------------------------------------------------------------------------------------------

fn set_cases() -> String {
    let mut rng = Rng(0x5eed_0004);
    let us15 = EnvSpec::plain(&US_PART15);
    let mut probs: Vec<(Prob, Span)> = Vec::new();
    for d in BUILTIN {
        let w = if d.name == "fg23_2g2m" {
            Span::new(560 * MHZ, 572 * MHZ)
        } else {
            Span::new(470 * MHZ, 482 * MHZ)
        };
        probs.push((Prob::new(d, us15.clone()), w));
    }
    probs.push((
        Prob::new(&FG23_4G2M, us15.clone()).basis(WidthBasis::Skirt),
        Span::new(500 * MHZ, 512 * MHZ),
    ));
    probs.push((
        Prob::new(&TEST_MIC_POINT, us15.clone()).basis(WidthBasis::Point),
        Span::new(500 * MHZ, 504 * MHZ),
    ));
    probs.push((
        Prob::new(&SI4463_DUAL_GAPLESS, us15.clone()).fixed(&[
            (mhz(473.0), &TEST_MIC),
            (mhz(479.2), &OTHER_NARROW),
            (mhz(480.1), &OTHER_IEM),
        ]),
        Span::new(470 * MHZ, 482 * MHZ),
    ));
    probs.push((
        Prob::new(&TEST_ALL_ORDERS, us15.clone()),
        Span::new(500 * MHZ, 506 * MHZ),
    ));
    let mut cases = Vec::new();
    for (p, w) in probs {
        let cands = p.with(|pr| {
            let mut out = vec![0; 4096];
            let n = search::candidates(pr, w, 300 * KHZ, &mut out);
            out.truncate(n);
            out
        });
        // Every pair of the first 14 candidates, then random sets of 3 to 6.
        let mut sets: Vec<Vec<Hz>> = Vec::new();
        let m = cands.len().min(14);
        for a in 0..m {
            for b in a + 1..m {
                sets.push(vec![cands[a], cands[b]]);
            }
        }
        for _ in 0..25 {
            let k = 3 + rng.below(4) as usize;
            let mut v: Vec<Hz> = (0..k).map(|_| rng.pick(&cands)).collect();
            v.sort_unstable();
            v.dedup();
            sets.push(v);
        }
        let res = p.with(|pr| {
            arr(sets, |set| {
                let w = search::assess_set(pr, &set);
                J::Arr(vec![
                    arr(set.iter(), |&c| i(c)),
                    margin_j(w.margin()),
                    J::Bool(w.margin() >= 0),
                    opt_term(&w.any),
                    opt_term(&w.imd),
                ])
            })
        });
        cases.push(obj(vec![("problem", p.json()), ("sets", res)]));
    }
    file(vec![("devices", devices_j()), ("cases", J::Arr(cases))])
}

// ---------------------------------------------------------------------------------------------
// search.json: candidates, spacing bound, best set, TV windows.
// ---------------------------------------------------------------------------------------------

fn candidates_j(p: &Prob, window: Span, step: Hz, cap: usize) -> (J, Vec<Hz>) {
    let got = p.with(|pr| {
        let mut out = vec![0; cap];
        let n = search::candidates(pr, window, step, &mut out);
        out.truncate(n);
        out
    });
    (
        obj(vec![
            ("problem", p.json()),
            ("window", span_j(window)),
            ("step", i(step)),
            ("cap", i(cap as i64)),
            ("out", arr(got.iter(), |&c| i(c))),
        ]),
        got,
    )
}

struct BestCase {
    prob: Prob,
    window: Span,
    step: Hz,
    max_n: usize,
    budget: u32,
    /// `ub` and `idx`/`margin` lengths; `None` = the tool's (`n + 1`, `n * (MAX_SET + 1)`).
    ub_len: Option<usize>,
    slab: Option<usize>,
}

fn best_j(c: &BestCase) -> J {
    let cands = c.prob.with(|pr| {
        let mut out = vec![0; 20_000];
        let n = search::candidates(pr, c.window, c.step, &mut out);
        out.truncate(n);
        out
    });
    let n = cands.len();
    let ub_len = c.ub_len.unwrap_or(n + 1);
    let slab = c.slab.unwrap_or(n * (MAX_SET + 1));
    let (f, w) = c.prob.with(|pr| {
        let (mut ub, mut idx, mut mg) = (vec![0u16; ub_len], vec![0u16; slab], vec![0 as Hz; slab]);
        let f = search::best_set(
            pr,
            &cands,
            &mut Scratch {
                ub: &mut ub,
                idx: &mut idx,
                margin: &mut mg,
            },
            Limits {
                max_n: c.max_n,
                budget: c.budget,
            },
        );
        let w = search::assess_set(pr, f.centres());
        (f, w)
    });
    obj(vec![
        ("problem", c.prob.json()),
        ("window", span_j(c.window)),
        ("step", i(c.step)),
        ("candidates", arr(cands.iter(), |&x| i(x))),
        ("max_n", i(c.max_n as i64)),
        ("budget", i(c.budget)),
        ("ub_len", i(ub_len as i64)),
        ("slab", i(slab as i64)),
        (
            "found",
            obj(vec![
                ("n", i(f.n as i64)),
                ("centres", arr(f.centres().iter(), |&x| i(x))),
                ("margin", margin_j(f.margin)),
                ("exhaustive", J::Bool(f.exhaustive)),
                ("checks", i(f.checks)),
            ]),
        ),
        ("assess_any", opt_term(&w.any)),
        ("assess_imd", opt_term(&w.imd)),
    ])
}

fn search_cases() -> String {
    let mut rng = Rng(0x5eed_0005);
    let us15 = EnvSpec::plain(&US_PART15);
    let es = envs();
    let excl = es[3].clone();

    // Spacing bound.
    let mut sb = Vec::new();
    for k in 0..40 {
        let len = (k % 20) as usize;
        let mut v: Vec<Hz> = (0..len).map(|_| rng.below(60) as Hz).collect();
        v.sort_unstable();
        v.dedup();
        let spacing = 1 + rng.below(12) as Hz;
        let mut ub = vec![0u16; v.len() + 1];
        search::spacing_bound(&v, spacing, &mut ub);
        sb.push(J::Arr(vec![
            arr(v.iter(), |&x| i(x)),
            i(spacing),
            arr(ub.iter(), |&x| i(x)),
        ]));
    }

    // Candidates.
    let mut cand = Vec::new();
    let band15 = US_PART15.span().unwrap();
    for d in all_devices() {
        if d.name.starts_with("other_") {
            continue;
        }
        let p = Prob::new(d, us15.clone());
        cand.push(candidates_j(&p, band15, 250 * KHZ, 20_000).0);
        cand.push(candidates_j(&p, Span::new(470 * MHZ, 482 * MHZ), 100 * KHZ, 4096).0);
    }
    for (step, cap) in [
        (1, 4096),
        (25 * KHZ, 4096),
        (37 * KHZ, 4096),
        (500 * KHZ, 4096),
        (MHZ, 4096),
        (100 * KHZ, 5),
        (100 * KHZ, 0),
    ] {
        let p = Prob::new(&SI4463_DUAL_GAPLESS, us15.clone());
        cand.push(candidates_j(&p, Span::new(470 * MHZ, 494 * MHZ), step, cap).0);
    }
    for (d, w) in [
        (
            &TEST_MIC_RASTER0 as &'static Device,
            Span::new(613 * MHZ, 617 * MHZ),
        ),
        (&TEST_MIC, Span::new(612_900 * KHZ, 616_300 * KHZ)),
        (&TEST_VHF_WMAS, Span::new(50 * MHZ, 220 * MHZ)),
        (&FG23_4G2M, Span::new(600 * MHZ, 663 * MHZ)),
        (&TEST_ODD_WIDTH, Span::new(560 * MHZ, 663 * MHZ)),
        (&FG23_4G1M, Span::new(471_234_567, 476_765_433)),
    ] {
        cand.push(candidates_j(&Prob::new(d, us15.clone()), w, 200 * KHZ, 4096).0);
    }
    for e in es.iter() {
        cand.push(
            candidates_j(
                &Prob::new(&FG23_4G1M, e.clone()),
                Span::new(470 * MHZ, 663 * MHZ),
                500 * KHZ,
                4096,
            )
            .0,
        );
    }
    let fixed_si = Prob::new(&SI4463_DUAL_GAPLESS, us15.clone()).fixed(&[(mhz(473.0), &TEST_MIC)]);
    cand.push(candidates_j(&fixed_si, Span::new(470 * MHZ, 476 * MHZ), 25 * KHZ, 256).0);
    let fixed_fg = Prob::new(&FG23_4G1M, us15.clone())
        .fixed(&[
            (mhz(500.1), &OTHER_NARROW),
            (mhz(503.3), &OTHER_NARROW),
            (mhz(507.45), &OTHER_IEM),
        ])
        .basis(WidthBasis::Skirt);
    cand.push(candidates_j(&fixed_fg, Span::new(494 * MHZ, 512 * MHZ), 50 * KHZ, 4096).0);

    // Best sets.
    let mut bc: Vec<BestCase> = Vec::new();
    let bcase = |prob: Prob, window: Span, step: Hz, max_n: usize, budget: u32| BestCase {
        prob,
        window,
        step,
        max_n,
        budget,
        ub_len: None,
        slab: None,
    };
    // The crate's brute-force case.
    bc.push(bcase(
        Prob::new(&TEST_MIC, us15.clone()),
        Span::new(mhz(500.0), mhz(503.3)),
        225 * KHZ,
        16,
        10_000_000,
    ));
    for d in BUILTIN {
        let ch = if d.name == "fg23_2g2m" { 30 } else { 14 };
        let lo = 470 * MHZ + (ch - 14) * 6 * MHZ;
        bc.push(bcase(
            Prob::new(d, us15.clone()),
            Span::new(lo, lo + 6 * MHZ),
            100 * KHZ,
            MAX_SET,
            200_000,
        ));
    }
    bc.push(bcase(
        Prob::new(&FG23_4G1M, us15.clone()),
        Span::new(657 * MHZ, 663 * MHZ),
        100 * KHZ,
        MAX_SET,
        200_000,
    ));
    for budget in [0, 1, 5, 37, 200, 2_000] {
        bc.push(bcase(
            Prob::new(&SI4463_DUAL_GAPLESS, us15.clone()),
            Span::new(470 * MHZ, 482 * MHZ),
            100 * KHZ,
            MAX_SET,
            budget,
        ));
    }
    for max_n in [0, 1, 2, 3, 5] {
        bc.push(bcase(
            Prob::new(&SI4463_DUAL_GAPLESS, us15.clone()),
            Span::new(470 * MHZ, 494 * MHZ),
            250 * KHZ,
            max_n,
            5_000,
        ));
    }
    // Scratch that runs out (counts as budget), and a short `ub` (fewer candidates).
    for (ub_len, slab) in [
        (None, Some(10)),
        (None, Some(60)),
        (None, Some(200)),
        (Some(6), None),
        (Some(1), None),
    ] {
        bc.push(BestCase {
            ub_len,
            slab,
            ..bcase(
                Prob::new(&SI4463_DUAL_GAPLESS, us15.clone()),
                Span::new(470 * MHZ, 482 * MHZ),
                100 * KHZ,
                MAX_SET,
                100_000,
            )
        });
    }
    bc.push(bcase(
        fixed_si,
        Span::new(470 * MHZ, 476 * MHZ),
        25 * KHZ,
        8,
        100_000,
    ));
    bc.push(bcase(
        fixed_fg,
        Span::new(494 * MHZ, 512 * MHZ),
        250 * KHZ,
        MAX_SET,
        3_000,
    ));
    bc.push(bcase(
        Prob::new(&FG23_4G2M, us15.clone()).basis(WidthBasis::Skirt),
        Span::new(506 * MHZ, 518 * MHZ),
        100 * KHZ,
        MAX_SET,
        20_000,
    ));
    bc.push(bcase(
        Prob::new(&TEST_MIC_POINT, us15.clone()).basis(WidthBasis::Point),
        Span::new(500 * MHZ, 504 * MHZ),
        100 * KHZ,
        MAX_SET,
        20_000,
    ));
    bc.push(bcase(
        Prob::new(&FG23_4G1M, excl.clone()),
        Span::new(470 * MHZ, 494 * MHZ),
        200 * KHZ,
        MAX_SET,
        5_000,
    ));
    bc.push(bcase(
        Prob::new(&TEST_ALL_ORDERS, us15.clone()),
        Span::new(500 * MHZ, 506 * MHZ),
        100 * KHZ,
        MAX_SET,
        5_000,
    ));
    bc.push(bcase(
        Prob::new(&TEST_MIC, us15.clone()),
        Span::new(613 * MHZ, 617 * MHZ),
        25 * KHZ,
        MAX_SET,
        5_000,
    ));
    bc.push(bcase(
        Prob::new(&TEST_ODD_WIDTH, us15.clone()),
        Span::new(560 * MHZ, 572 * MHZ),
        100 * KHZ,
        MAX_SET,
        5_000,
    ));
    bc.push(bcase(
        Prob::new(&SI4463_NARROW, EnvSpec::plain(&US_PART74)),
        Span::new(482 * MHZ, 494 * MHZ),
        100 * KHZ,
        MAX_SET,
        20_000,
    ));
    let best = arr(bc.iter(), best_j);

    // TV windows.
    let mut tw = Vec::new();
    let mut wdevs: Vec<&'static Device<'static>> = BUILTIN.to_vec();
    wdevs.extend([
        &TEST_MIC as &'static Device,
        &TEST_VHF_WMAS,
        &TEST_WMAS_4500K,
        &SI4463_NOFLOOR,
    ]);
    for d in wdevs {
        for (k, e) in es.iter().enumerate() {
            for per in [0u8, 1, 2, 4, 6] {
                if k > 0 && per != 1 && per != 4 {
                    continue;
                }
                let p = Prob::new(d, e.clone());
                tw.push(tv_windows_j(&p, per, 20_000, 256));
            }
        }
    }
    tw.push(tv_windows_j(
        &Prob::new(&SI4463_DUAL_GAPLESS, us15.clone()).fixed(&[(mhz(473.0), &TEST_WMAS_6500K)]),
        1,
        20_000,
        256,
    ));
    tw.push(tv_windows_j(
        &Prob::new(&FG23_4G1M, us15.clone()),
        1,
        20_000,
        3,
    ));
    tw.push(tv_windows_j(
        &Prob::new(&FG23_4G1M, us15.clone()),
        1,
        0,
        256,
    ));

    file(vec![
        ("devices", devices_j()),
        ("spacing_bound", J::Arr(sb)),
        ("candidates", J::Arr(cand)),
        ("best_set", best),
        ("tv_windows", J::Arr(tw)),
    ])
}

fn tv_windows_j(p: &Prob, per: u8, probe: usize, cap: usize) -> J {
    let ws = p.with(|pr| {
        let mut pb = vec![0; probe];
        let mut out = vec![
            Window {
                span: Span::new(0, 0),
                first_channel: 0,
                last_channel: 0
            };
            cap
        ];
        let n = search::tv_windows(pr, per, &mut pb, &mut out);
        out.truncate(n);
        out
    });
    obj(vec![
        ("problem", p.json()),
        ("per_group", i(per)),
        ("probe", i(probe as i64)),
        ("cap", i(cap as i64)),
        ("out", arr(ws.iter(), window_j)),
    ])
}

// ---------------------------------------------------------------------------------------------
// plan.json: the host tool's group tables (`plan_profile`) and the firmware pair table
// (`firmware_table`), under small search settings so every port runs them in seconds.
// ---------------------------------------------------------------------------------------------

fn settings_j(st: &Settings) -> J {
    obj(vec![
        ("step", i(st.step)),
        ("budget", i(st.budget)),
        ("max_groups", i(st.max_groups as i64)),
        ("min_channels", i(st.min_channels as i64)),
        ("separation_pct", i(st.separation_pct)),
        ("compact_channels", i(st.compact_channels)),
        ("compact_step", i(st.compact_step)),
        ("compact_min", i(st.compact_min as i64)),
        ("max_n_table", i(st.max_n_table as i64)),
        ("limit", span_j(st.limit)),
    ])
}

/// Small settings: the same shape as `SETTINGS`, budgets a port in an interpreter can afford.
const SMALL: Settings = Settings {
    step: MHZ,
    budget: 4_000,
    max_groups: 4,
    min_channels: 2,
    separation_pct: 100,
    compact_channels: 4,
    compact_step: 500 * KHZ,
    compact_min: 2,
    max_n_table: 6,
    limit: Span::new(470 * MHZ, 663 * MHZ),
};

fn plan_j(p: &Prob, st: &Settings) -> J {
    let fixed: Vec<Carrier> = p.fixed.iter().map(|&(c, d)| Carrier::new(c, d)).collect();
    let plan = plan_profile(
        p.dev,
        p.env.region,
        Rig::none(),
        p.env.spurs.clone(),
        p.env.excluded.clone(),
        p.env.forbidden.clone(),
        fixed,
        Options { basis: p.basis },
        st,
    );
    let fw = firmware_table(&plan);
    let groups = arr(plan.groups.iter(), |g| {
        obj(vec![
            ("name", s(&g.name)),
            ("kind", s(g.kind)),
            ("window", span_j(g.window)),
            ("channels", arr(g.channels.iter(), |&c| i(c))),
            (
                "placement",
                arr(g.placement.iter(), |&(ch, mw, r)| {
                    J::Arr(vec![i(ch), i(mw), s(r.label())])
                }),
            ),
            ("tv_channels", arr(g.tv_channels(), i)),
            ("worst", opt_term(&g.worst)),
            ("worst_imd", opt_term(&g.worst_imd)),
            ("exhaustive", J::Bool(g.exhaustive)),
            ("checks", i(g.checks)),
        ])
    });
    let per_n = arr(plan.per_n.iter(), |r| {
        obj(vec![
            ("n", i(r.n as i64)),
            ("channels", arr(r.channels.iter(), |&c| i(c))),
            ("margin", opt_hz(r.margin)),
            ("exhaustive", J::Bool(r.exhaustive)),
        ])
    });
    obj(vec![
        ("problem", p.json()),
        ("settings", settings_j(st)),
        ("groups", groups),
        ("per_n", per_n),
        ("candidates_band", i(plan.candidates_band as i64)),
        (
            "flagged",
            arr(fw.channels.iter(), |&c| {
                arr(spur::flagged(plan.dev, &plan.spurs, c), |k| i(k as i64))
            }),
        ),
        (
            "firmware",
            obj(vec![
                ("channels", arr(fw.channels.iter(), |&c| i(c))),
                (
                    "incompatible",
                    arr(fw.incompatible.iter(), |&(a, b, m)| {
                        J::Arr(vec![i(a as i64), i(b as i64), i(m)])
                    }),
                ),
            ]),
        ),
    ])
}

fn plan_cases() -> String {
    let us15 = EnvSpec::plain(&US_PART15);
    let es = envs();
    let mut cases = Vec::new();
    for d in BUILTIN {
        cases.push(plan_j(&Prob::new(d, us15.clone()), &SMALL));
    }
    // Operator-entered exclusions and forbidden spans, another system's carriers, other bases.
    cases.push(plan_j(
        &Prob::new(&FG23_4G1M, es[3].clone())
            .fixed(&[(mhz(482.125), &OTHER_NARROW), (mhz(530.3), &OTHER_IEM)])
            .basis(WidthBasis::Skirt),
        &SMALL,
    ));
    cases.push(plan_j(
        &Prob::new(&SI4463_DUAL_GAPLESS, es[4].clone()).basis(WidthBasis::Point),
        &SMALL,
    ));
    cases.push(plan_j(
        &Prob::new(&SI4463_NARROW, EnvSpec::plain(&US_PART15_HAWAII)),
        &SMALL,
    ));
    cases.push(plan_j(
        &Prob::new(&FG23_2G2M, EnvSpec::plain(&US_PART74)),
        &SMALL,
    ));
    cases.push(plan_j(
        &Prob::new(&FG23_4G1M, EnvSpec::plain(&US_PART74_PART15)),
        &SMALL,
    ));
    // Our own hardware's lines: the bench Teensy rig on both Si4463 profiles, the product rig
    // (its own policies: flagged channels) on the FG23 1.3 MHz profile, and every line flagging.
    cases.push(plan_j(
        &Prob::new(&SI4463_DUAL_GAPLESS, es[6].clone()),
        &SMALL,
    ));
    cases.push(plan_j(
        &Prob::new(
            &SI4463_NARROW,
            EnvSpec::with_set(&US_PART15, &hardware::PICO2_BENCH, SpurRule::Data),
        ),
        &SMALL,
    ));
    cases.push(plan_j(
        &Prob::new(
            &FG23_4G1N,
            EnvSpec::with_set(&US_PART74_PART15, &hardware::PRODUCT, SpurRule::Data),
        ),
        &SMALL,
    ));
    cases.push(plan_j(
        &Prob::new(
            &FG23_4G2M,
            EnvSpec::with_set(&US_PART15, &hardware::PRODUCT, SpurRule::AllFlag),
        ),
        &SMALL,
    ));
    // A narrow limit, finer steps, single-channel wide groups, budgets that run out.
    cases.push(plan_j(
        &Prob::new(&TEST_MIC, us15.clone()),
        &Settings {
            step: 100 * KHZ,
            budget: 3_000,
            max_groups: 6,
            min_channels: 3,
            separation_pct: 50,
            compact_channels: 2,
            compact_step: 100 * KHZ,
            compact_min: 3,
            max_n_table: 12,
            limit: Span::new(470 * MHZ, 500 * MHZ),
        },
    ));
    cases.push(plan_j(
        &Prob::new(&FG23_4G2M, us15.clone()),
        &Settings {
            budget: 0,
            max_groups: 3,
            min_channels: 1,
            ..SMALL
        },
    ));
    cases.push(plan_j(
        &Prob::new(&TEST_ODD_WIDTH, us15.clone()),
        &Settings {
            step: 50 * KHZ,
            separation_pct: 0,
            compact_channels: 3,
            compact_step: 50 * KHZ,
            max_groups: 3,
            limit: Span::new(560 * MHZ, 663 * MHZ),
            ..SMALL
        },
    ));
    file(vec![("devices", devices_j()), ("cases", J::Arr(cases))])
}

// ---------------------------------------------------------------------------------------------
// tables.json: the committed firmware tables (core/chanplan_tables) and their lookups: pair
// advice, display labels, the stored-pick words and the 470 MHz floor.
// ---------------------------------------------------------------------------------------------

fn advice_j(a: PairAdvice) -> J {
    match a {
        PairAdvice::SameChannel => J::Arr(vec![s("SameChannel")]),
        PairAdvice::Compatible => J::Arr(vec![s("Compatible")]),
        PairAdvice::Incompatible { margin_khz } => J::Arr(vec![s("Incompatible"), i(margin_khz)]),
        PairAdvice::NotInTable => J::Arr(vec![s("NotInTable")]),
    }
}

fn table_cases() -> String {
    let mut rng = Rng(0x5eed_0007);
    let mut tables = Vec::new();
    let all = osrf_chanplan_tables::all::SETS;
    for (hw, t) in all
        .iter()
        .flat_map(|h| h.tables.iter().map(move |t| (h.name, t)))
    {
        let groups = arr(t.groups.iter(), |g| {
            let words = [key_hash(t.region, t.profile, g.name), g.channels_khz[0]];
            obj(vec![
                ("name", s(g.name)),
                ("kind", s(g.kind.label())),
                ("tv_channels", arr(g.tv_channels.iter(), |&c| i(c))),
                ("channels_khz", arr(g.channels_khz.iter(), |&c| i(c))),
                ("key", i(words[0])),
            ])
        });
        let ch = t.channels_khz;
        // Every incompatible pair both ways, every channel against itself, random pairs,
        // frequencies that are not channels of the table.
        let mut pairs: Vec<(u32, u32)> = Vec::new();
        for c in t.incompatible {
            pairs.push((ch[c.a as usize], ch[c.b as usize]));
            pairs.push((ch[c.b as usize], ch[c.a as usize]));
        }
        for &c in ch {
            pairs.push((c, c));
        }
        for _ in 0..200 {
            let a = ch[rng.below(ch.len() as u64) as usize];
            let b = ch[rng.below(ch.len() as u64) as usize];
            pairs.push((a, b));
        }
        for &c in ch.iter().take(4) {
            pairs.push((c, c + 1));
            pairs.push((c - 25, c));
            pairs.push((469_000, c));
        }
        let pairs = arr(pairs.iter(), |&(a, b)| {
            J::Arr(vec![i(a), i(b), advice_j(t.pair(a, b))])
        });
        // Labels: every channel, and frequencies the table does not have.
        let mut probe: Vec<u32> = ch.to_vec();
        probe.extend([
            0,
            1,
            469_999,
            470_000,
            ch[0] + 1,
            ch[ch.len() - 1] + 25,
            u32::MAX,
        ]);
        let labels = arr(probe.iter(), |&f| {
            let l = label_of(t, f);
            J::Arr(vec![
                i(f),
                l.map(|l| s(l.group)).unwrap_or(J::Null),
                l.map(|l| i(l.number)).unwrap_or(J::Null),
                l.map(|l| s(&l.to_string())).unwrap_or(J::Null),
            ])
        });
        let index = arr(probe.iter(), |&f| {
            J::Arr(vec![
                i(f),
                t.channel_index(f).map(|x| i(x as i64)).unwrap_or(J::Null),
            ])
        });
        tables.push(obj(vec![
            ("hw_set", s(hw)),
            ("region", s(t.region)),
            ("profile", s(t.profile)),
            ("radio_profile", s(t.radio_profile)),
            ("occupied_khz", i(t.occupied_khz)),
            ("provisional", J::Bool(t.provisional)),
            ("channels_khz", arr(ch.iter(), |&c| i(c))),
            ("groups", groups),
            (
                "incompatible",
                arr(t.incompatible.iter(), |c| {
                    J::Arr(vec![i(c.a), i(c.b), i(c.margin_khz)])
                }),
            ),
            ("pairs", pairs),
            ("labels", labels),
            ("channel_index", index),
        ]));
    }
    // The floor: low edges and the whole carrier at or above 470.000 MHz.
    let mut floor = Vec::new();
    for occ in [0u32, 1, 2, 3, 174, 200, 900, 999, 1000, 1001, 2000, 6000] {
        for c in [
            0u32,
            1,
            469_000,
            469_999,
            470_000,
            470_001,
            470_087,
            470_100,
            470_450,
            470_500,
            470_501,
            471_000,
            473_000,
            u32::MAX,
        ] {
            floor.push(J::Arr(vec![
                i(c),
                i(occ),
                i(low_edge_khz(c, occ)),
                J::Bool(above_floor(c, occ)),
            ]));
        }
    }
    file(vec![
        ("FLOOR_KHZ", i(FLOOR_KHZ)),
        (
            "sets",
            arr(all.iter(), |h| {
                obj(vec![
                    ("name", s(h.name)),
                    ("platforms", arr(h.platforms.iter(), |p| s(p))),
                    ("regions", arr(h.regions.iter(), |r| s(r))),
                ])
            }),
        ),
        ("floor", J::Arr(floor)),
        ("tables", J::Arr(tables)),
    ])
}

// ---------------------------------------------------------------------------------------------
// spurs.json: harmonic arithmetic, the line list per platform and set, the spur rule at its
// edges, flags, and the measured-line file format.
// ---------------------------------------------------------------------------------------------

/// Test platforms: lines of every policy, a clock with no frequency, a wide tolerance, a clock
/// whose lines are listed under Off, a measured line at the window's edge.
const TEST_CLOCKS: [Clock<'static>; 5] = [
    Clock {
        name: "test 3.072 MHz",
        hz: 3_072_000,
        tol_ppm: 100,
        policy: Policy::Exclude,
        basis: Basis::Computed,
        source: "test",
    },
    Clock {
        name: "test zero",
        hz: 0,
        tol_ppm: 50,
        policy: Policy::Exclude,
        basis: Basis::Computed,
        source: "test",
    },
    Clock {
        name: "test 77.7 MHz flag",
        hz: 77_700_000,
        tol_ppm: 5_000,
        policy: Policy::Flag,
        basis: Basis::Measured,
        source: "test",
    },
    Clock {
        name: "test off",
        hz: 1_000_000,
        tol_ppm: 0,
        policy: Policy::Off,
        basis: Basis::Computed,
        source: "test",
    },
    Clock {
        name: "test 999.999 kHz exact",
        hz: 999_999,
        tol_ppm: 0,
        policy: Policy::Exclude,
        basis: Basis::Computed,
        source: "test",
    },
];
const TEST_LINES: [Line<'static>; 4] = [
    Line {
        hz: 470_016_000,
        spread: 50_000,
        level_db: 7,
        policy: Policy::Exclude,
        source: "test measured",
    },
    Line {
        hz: 480_900_000,
        spread: 0,
        level_db: 0,
        policy: Policy::Flag,
        source: "test flag",
    },
    Line {
        hz: 500_000_000,
        spread: 1,
        level_db: -3,
        policy: Policy::Off,
        source: "test off",
    },
    Line {
        hz: 662_000_000,
        spread: 2_000_000,
        level_db: 20,
        policy: Policy::Exclude,
        source: "test wide",
    },
];
const TEST_PLATFORM: Platform<'static> = Platform {
    name: "test_platform",
    summary: "test",
    clocks: &TEST_CLOCKS,
    lines: &TEST_LINES,
};

fn spur_cases() -> String {
    let mut rng = Rng(0x5eed_0008);
    let mut plats: Vec<&'static Platform<'static>> = hardware::PLATFORMS.to_vec();
    plats.push(&TEST_PLATFORM);
    // Harmonics: every clock at chosen n, and the harmonic range over several windows.
    let windows = [
        Span::new(460 * MHZ, 673 * MHZ),
        Span::new(470 * MHZ, 470 * MHZ),
        Span::new(470_016_000 - 47_001, 470_016_000 - 47_001),
        Span::new(470_016_000 - 47_002, 470_016_000 - 47_002),
        Span::new(1, 10 * MHZ),
        Span::new(500 * MHZ, 499 * MHZ),
        Span::new(600 * MHZ, 600_100 * KHZ),
    ];
    let mut harm = Vec::new();
    for p in &plats {
        for c in p.clocks {
            let ns: Vec<Hz> = vec![1, 2, 13, 152, 153, 156, 216, 1000];
            let h = arr(ns, |n| {
                let sp = c.harmonic(n);
                J::Arr(vec![i(n), i(sp.lo), i(sp.hi)])
            });
            let r = arr(windows.iter(), |w| match c.harmonics_in(*w) {
                Some((a, b)) => J::Arr(vec![span_j(*w), i(a), i(b)]),
                None => J::Arr(vec![span_j(*w), J::Null]),
            });
            harm.push(obj(vec![
                ("platform", s(p.name)),
                ("clock", clock_j(c)),
                ("harmonic", h),
                ("harmonics_in", r),
            ]));
        }
    }
    // The line list: each platform alone, each set, the test platform, short buffers.
    let mut lists = Vec::new();
    let mut list = |ps: Vec<&'static Platform<'static>>, w: Span, cap: usize| {
        let mut out = vec![
            Spur {
                span: Span::new(0, 0),
                policy: Policy::Off,
                basis: Basis::Computed,
                platform: 0,
                source: 0,
                n: 0,
            };
            cap
        ];
        let n = spur::spurs(&ps, w, &mut out);
        lists.push(obj(vec![
            ("platforms", arr(ps.iter(), |p| s(p.name))),
            ("window", span_j(w)),
            ("cap", i(cap as i64)),
            ("spurs", arr(out[..n].iter(), spur_j)),
        ]));
    };
    for p in &plats {
        list(vec![p], Span::new(460 * MHZ, 673 * MHZ), 4096);
    }
    for h in hardware::SETS {
        list(h.platforms.to_vec(), Span::new(460 * MHZ, 673 * MHZ), 4096);
    }
    list(
        vec![&TEST_PLATFORM, &hardware::SI4463_MODULE],
        Span::new(469 * MHZ, 482 * MHZ),
        4096,
    );
    list(vec![&TEST_PLATFORM], Span::new(460 * MHZ, 673 * MHZ), 5);
    list(vec![&TEST_PLATFORM], Span::new(460 * MHZ, 673 * MHZ), 0);
    list(
        vec![&TEST_PLATFORM],
        Span::new(470_066_001, 480_900_000),
        4096,
    );
    list(vec![], Span::new(460 * MHZ, 673 * MHZ), 16);
    // The rule at its edges: the raster-free test device next to every line of the test
    // platform, and the built-ins on their raster near the bench rig's lines; margin, place and
    // flagged.
    let tp_spurs = {
        let mut out = vec![
            Spur {
                span: Span::new(0, 0),
                policy: Policy::Off,
                basis: Basis::Computed,
                platform: 0,
                source: 0,
                n: 0,
            };
            4096
        ];
        let n = spur::spurs(&[&TEST_PLATFORM], Span::new(470 * MHZ, 663 * MHZ), &mut out);
        out.truncate(n);
        out
    };
    let mut rule = Vec::new();
    let mut probe = |d: &'static Device<'static>,
                     spurs: &[Spur],
                     region: &'static Region<'static>,
                     centres: Vec<Hz>| {
        let env = Env {
            region,
            excluded_tv: &[],
            forbidden: &[],
            spurs,
        };
        let res = arr(centres, |c| {
            // Margins against every line only for short lists (the edge cases); the rig-sized
            // lists carry place and flagged.
            let m = if spurs.len() <= 4 {
                arr(spurs.iter(), |x| i(spur::margin(d, c, x)))
            } else {
                J::Null
            };
            let f = arr(spur::flagged(d, spurs, c), |k| i(k as i64));
            J::Arr(vec![place_j(c, place(d, &env, c)), m, f])
        });
        rule.push(obj(vec![
            ("device", s(d.name)),
            ("region", s(region.name)),
            ("spurs", arr(spurs.iter(), spur_j)),
            ("results", res),
        ]));
    };
    // Raster-free: centres where the widest edge plus the guard meets each line's edge, +-1 Hz.
    let half = TEST_WMAS_RASTER0.spectrum.widest() / 2 + OSRF_GUARDS.forbidden;
    for x in tp_spurs.iter().take(40) {
        let mut c = Vec::new();
        for edge in [x.span.lo - half, x.span.hi + half] {
            for o in [-2, -1, 0, 1, 2] {
                c.push(edge + o);
            }
        }
        c.push(x.span.centre());
        probe(&TEST_WMAS_RASTER0, std::slice::from_ref(x), &US_PART15, c);
    }
    probe(
        &TEST_WMAS_RASTER0,
        &tp_spurs,
        &US_PART15,
        (0..60)
            .map(|_| 470 * MHZ + rng.below(193_000_000) as Hz)
            .collect(),
    );
    for (set, d) in [
        (&hardware::TEENSY_BENCH, &SI4463_DUAL_GAPLESS),
        (&hardware::TEENSY_BENCH, &SI4463_NARROW),
        (&hardware::PICO2_BENCH, &SI4463_DUAL_GAPLESS),
        (&hardware::PRODUCT, &FG23_4G1N),
        (&hardware::PRODUCT, &FG23_2G2M),
    ] {
        let sp = rig::spurs_of(&builtin_rig(set), SMALL.limit, SpurRule::Data);
        let mut c: Vec<Hz> = (0..120).map(|k| 470_000 * KHZ + k * 25 * KHZ).collect();
        c.extend((0..40).map(|_| 470 * MHZ + rng.below(7_720) as Hz * 25 * KHZ));
        probe(d, &sp, &US_PART15, c);
    }
    // The measured-line file format: the rows, or an error.
    let texts = [
        "freq_hz,spread_hz,level_db,policy,source\n470016000,50000,7,exclude,SAI1 BCLK x153, inferred; sweep\n",
        "# comment\n\n  freq_hz,spread_hz,level_db,policy,source  \n# more\n480900000, 0 ,-2, flag ,a,b,c\n500000000,1,0,off,\n",
        "",
        "# only comments\n",
        "freq_hz,spread_hz,level_db,policy\n1,2,3,exclude\n",
        "freq_hz,spread_hz,level_db,policy,source\n1,2,3,exclude\n",
        "freq_hz,spread_hz,level_db,policy,source\n1.5,2,3,exclude,x\n",
        "freq_hz,spread_hz,level_db,policy,source\n0,2,3,exclude,x\n",
        "freq_hz,spread_hz,level_db,policy,source\n1,-1,3,exclude,x\n",
        "freq_hz,spread_hz,level_db,policy,source\n1,1,40000,exclude,x\n",
        "freq_hz,spread_hz,level_db,policy,source\n1,1,1,maybe,x\n",
        "470016000,50000,7,exclude,no header\n",
    ];
    let parse = arr(texts.iter(), |t| {
        let r = match rig::parse_lines(t) {
            Ok(rows) => arr(rows.iter(), |(hz, sp, lv, po, src)| {
                J::Arr(vec![i(*hz), i(*sp), i(*lv), s(po.label()), s(src)])
            }),
            Err(_) => J::Null,
        };
        J::Arr(vec![s(t), r])
    });
    file(vec![
        ("devices", devices_j()),
        ("test_platform", platform_j(&TEST_PLATFORM)),
        ("harmonics", J::Arr(harm)),
        ("lists", J::Arr(lists)),
        ("rule", J::Arr(rule)),
        ("parse", parse),
    ])
}

// ---------------------------------------------------------------------------------------------
// Files.
// ---------------------------------------------------------------------------------------------

pub fn default_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../core/chanplan/vectors")
}

/// Every vector file, by name.
pub fn files() -> Vec<(&'static str, String)> {
    vec![
        ("data.json", data()),
        ("spans.json", spans()),
        ("imd.json", imd_cases()),
        ("place.json", place_cases()),
        ("sets.json", set_cases()),
        ("search.json", search_cases()),
        ("plan.json", plan_cases()),
        ("spurs.json", spur_cases()),
        ("tables.json", table_cases()),
    ]
}

/// Writes the files (`check` false) or reports the stale ones (`check` true).  Returns whether
/// everything is current.
pub fn run(dir: &Path, check: bool) -> bool {
    let mut ok = true;
    if !check {
        std::fs::create_dir_all(dir).expect("create vectors dir");
    }
    for (name, body) in files() {
        let path = dir.join(name);
        if check {
            if std::fs::read_to_string(&path).ok().as_deref() != Some(body.as_str()) {
                eprintln!("stale: {}", path.display());
                ok = false;
            }
        } else {
            std::fs::write(&path, body).expect("write");
            println!("wrote {}", path.display());
        }
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors_are_current() {
        for (name, body) in files() {
            let path = default_dir().join(name);
            let old = std::fs::read_to_string(&path).unwrap_or_default();
            assert!(
                old == body,
                "{} is stale: run `cargo chanplan vectors`",
                path.display()
            );
        }
    }

    #[test]
    fn vectors_are_deterministic() {
        assert!(files() == files());
    }
}
