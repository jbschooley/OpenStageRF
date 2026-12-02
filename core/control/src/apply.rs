// SPDX-License-Identifier: AGPL-3.0-or-later
//! Validating and applying changes (C7, C12).
//!
//! A [`Txn`] works on a copy of the state: every change is checked against
//! the copy with the earlier changes of the same request already applied,
//! then [`Txn::commit`] runs the whole-state checks (carrier edges above
//! 470 MHz, a channel pick with its group, a mix on one position, layouts
//! that fit) and swaps the copy in.  Nothing is
//! applied unless everything passes.

use crate::json::Value;
use crate::meta::desc;
use crate::tree::{self, Field, Leaf, Node, Target};
use crate::*;
use heapless::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    BadPath,
    BadType,
    Range,
    ReadOnly,
    NeedsConfirm,
    Conflict,
    RevMismatch,
    Busy,
    BadJson,
    /// A rack that applies settings itself (`rack_sync`) does not apply this path (yet).
    Unsupported,
    /// The rack did not apply the request before its deadline: refused by the rack, or
    /// overtaken by a later change from another client or the front panel (`rack_sync`).
    NotApplied,
    /// The show lock is on (`/air/lock`): staged air settings and `apply` are refused.
    Locked,
    /// A password is set (`/system/auth`) and the request did not give it, or gave another.
    Unauthorized,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::BadPath => "bad_path",
            Code::BadType => "bad_type",
            Code::Range => "range",
            Code::ReadOnly => "read_only",
            Code::NeedsConfirm => "needs_confirm",
            Code::Conflict => "conflict",
            Code::RevMismatch => "rev_mismatch",
            Code::Busy => "busy",
            Code::BadJson => "bad_json",
            Code::Unsupported => "unsupported",
            Code::NotApplied => "not_applied",
            Code::Locked => "locked",
            Code::Unauthorized => "unauthorized",
        }
    }
    /// HTTP status for REST.
    pub fn http(self) -> u16 {
        match self {
            Code::BadPath => 404,
            Code::ReadOnly => 403,
            Code::Unauthorized => 401,
            Code::NeedsConfirm | Code::Conflict | Code::NotApplied | Code::Locked => 409,
            Code::RevMismatch => 412,
            Code::Busy => 503,
            Code::Unsupported => 501,
            _ => 400,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Error {
    pub code: Code,
    pub leaf: Option<Leaf>,
    pub message: &'static str,
}

impl Error {
    pub fn new(code: Code, leaf: Option<Leaf>, message: &'static str) -> Self {
        Error {
            code,
            leaf,
            message,
        }
    }
}

/// Leaves a commit changed, for the `changed` broadcast.  When more moved
/// than fit, `reload` tells clients to refetch the state.
pub const MAX_APPLIED: usize = 48;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Applied {
    pub leaves: Vec<Leaf, MAX_APPLIED>,
    pub reload: bool,
}

impl Applied {
    pub fn push(&mut self, l: Leaf) {
        if self.leaves.contains(&l) {
            return;
        }
        if self.leaves.push(l).is_err() {
            self.reload = true;
        }
    }
    pub fn is_empty(&self) -> bool {
        self.leaves.is_empty() && !self.reload
    }
}

pub struct Txn {
    pub st: State,
    pub applied: Applied,
    pub confirm: bool,
    /// A staged air setting was edited: the commit checks the staged carriers too.
    pub staged_edit: bool,
}

fn num(v: &Value, leaf: Leaf) -> Result<f32, Error> {
    match v {
        Value::Num(n) if n.is_finite() => Ok(*n),
        _ => Err(Error::new(Code::BadType, Some(leaf), "expected a number")),
    }
}
fn boolean(v: &Value, leaf: Leaf) -> Result<bool, Error> {
    match v {
        Value::Bool(b) => Ok(*b),
        _ => Err(Error::new(
            Code::BadType,
            Some(leaf),
            "expected true or false",
        )),
    }
}
fn string<'v>(v: &'v Value, leaf: Leaf) -> Result<&'v str, Error> {
    match v {
        Value::Str(s) => Ok(s.as_str()),
        _ => Err(Error::new(Code::BadType, Some(leaf), "expected a string")),
    }
}
fn a_name(v: &Value, leaf: Leaf) -> Result<Name, Error> {
    let s = string(v, leaf)?;
    if s.chars().any(|c| c.is_control()) {
        return Err(Error::new(
            Code::Range,
            Some(leaf),
            "control characters in a name",
        ));
    }
    Name::try_from(s).map_err(|_| Error::new(Code::Range, Some(leaf), "name longer than 16 bytes"))
}
/// A mix's name: the mix-name rule (`osrf_link_mode::label`), what the packs show; stored
/// trimmed, as it goes on air.
fn a_mix_name(v: &Value, leaf: Leaf) -> Result<Name, Error> {
    let s = string(v, leaf)?;
    let t = osrf_link_mode::label::check(s).map_err(|e| Error::new(Code::Range, Some(leaf), e.message()))?;
    Ok(name(t))
}
/// dB to tenths, rounded and clamped (C12).
fn db10(v: f32, min: Db10, max: Db10) -> Db10 {
    let t = v * 10.0;
    let r = if t >= 0.0 {
        (t + 0.5) as i32
    } else {
        (t - 0.5) as i32
    };
    r.clamp(min as i32, max as i32) as Db10
}
fn int(v: f32) -> i64 {
    if v >= 0.0 {
        (v + 0.5) as i64
    } else {
        (v - 0.5) as i64
    }
}
fn ip(v: &Value, leaf: Leaf) -> Result<[u8; 4], Error> {
    let s = string(v, leaf)?;
    let mut out = [0u8; 4];
    let mut n = 0;
    for part in s.split('.') {
        if n == 4 || part.is_empty() || part.len() > 3 {
            return Err(Error::new(Code::Range, Some(leaf), "not an IPv4 address"));
        }
        out[n] = part
            .parse()
            .map_err(|_| Error::new(Code::Range, Some(leaf), "not an IPv4 address"))?;
        n += 1;
    }
    if n != 4 {
        return Err(Error::new(Code::Range, Some(leaf), "not an IPv4 address"));
    }
    Ok(out)
}
fn pick<'a>(v: &Value, leaf: Leaf, options: &'a [&'a str]) -> Result<usize, Error> {
    let s = string(v, leaf)?;
    options.iter().position(|o| *o == s).ok_or(Error::new(
        Code::Range,
        Some(leaf),
        "not one of the options",
    ))
}

impl Txn {
    pub fn new(st: &State, confirm: bool) -> Self {
        Txn {
            st: st.clone(),
            applied: Applied::default(),
            confirm,
            staged_edit: false,
        }
    }

    pub fn set_path(&mut self, path: &str, v: &Value) -> Result<(), Error> {
        match tree::parse(&self.st, path) {
            Some(Target::Leaf(l)) => self.set(l, v),
            Some(Target::Node(_)) => Err(Error::new(
                Code::BadPath,
                None,
                "path names an object, not a value",
            )),
            None => Err(Error::new(Code::BadPath, None, "no such path")),
        }
    }

    pub fn set(&mut self, leaf: Leaf, v: &Value) -> Result<(), Error> {
        let d = desc(leaf);
        if !d.rw {
            return Err(Error::new(Code::ReadOnly, Some(leaf), "read-only"));
        }
        if d.disruptive && !self.confirm {
            return Err(Error::new(
                Code::NeedsConfirm,
                Some(leaf),
                "interrupts audio; resend with confirm",
            ));
        }
        if let Node::AirCarrier(c) = leaf.node {
            return self.set_staged(c, leaf, v);
        }
        let st = &mut self.st;
        use Field as F;
        match (leaf.node, leaf.field) {
            (Node::Air, F::Lock) => st.air.lock = boolean(v, leaf)?,
            (Node::Mix(m), F::Linked) => st.mixes[m as usize].linked = boolean(v, leaf)?,
            (Node::Mix(m), F::Route) => {
                let mut r: crate::air::Route = [None, None];
                match v {
                    Value::Null => {}
                    Value::List(items) if items.len() == 2 => {
                        for (k, it) in items.iter().enumerate() {
                            r[k] = match it {
                                crate::json::Item::Null => None,
                                crate::json::Item::Num(n) if *n >= 0.0 && whole(*n) && st.input_present(*n as usize) => Some(*n as usize),
                                _ => return Err(Error::new(Code::Range, Some(leaf), "a route names inputs this rack has, or null")),
                            };
                        }
                    }
                    _ => return Err(Error::new(Code::BadType, Some(leaf), "expected [left, right] input ids (null for none)")),
                }
                let sends = crate::air::sends_of(r);
                let mx = &mut st.mixes[m as usize];
                for (i, (have, want)) in mx.sends.iter_mut().zip(sends.iter()).enumerate() {
                    for (f, moved) in [(F::GainDb, have.gain != want.gain), (F::Pan, have.pan != want.pan), (F::Mute, have.mute != want.mute)] {
                        if moved {
                            self.applied.push(Leaf { node: Node::Send(m, i as u8), field: f });
                        }
                    }
                    *have = *want;
                }
            }
            (Node::System, F::Name) => st.system.name = a_name(v, leaf)?,
            (Node::System, F::RfOn) => {
                // at once like a hold button, but not past the show lock (C15's rule for air)
                if st.air.lock {
                    return Err(crate::air::locked());
                }
                st.system.rf_on = boolean(v, leaf)?;
                for c in 0..MAX_CARRIERS as u8 {
                    self.applied.push(Leaf { node: Node::Carrier(c), field: F::State });
                }
            }
            (Node::Network, F::Dhcp) => st.system.dhcp = boolean(v, leaf)?,
            (Node::Network, F::Ip) => st.system.ip = ip(v, leaf)?,
            (Node::Network, F::Netmask) => st.system.netmask = ip(v, leaf)?,
            (Node::Network, F::Gateway) => st.system.gateway = ip(v, leaf)?,
            (Node::Network, F::Dns) => st.system.dns = ip(v, leaf)?,
            (Node::Network, F::Enabled) => st.system.net_enabled = boolean(v, leaf)?,
            (Node::Panel, F::Lock) => st.system.panel.lock = boolean(v, leaf)?,
            (Node::Panel, F::Brightness | F::TimeoutS) => {
                let n = int(num(v, leaf)?);
                let mut p = st.system.panel;
                if leaf.field == F::Brightness {
                    p.brightness = n.clamp(0, 255) as u8;
                } else {
                    p.timeout_s = n.clamp(0, u16::MAX as i64) as u16;
                }
                p.valid().map_err(|m| Error::new(Code::Range, Some(leaf), m))?;
                st.system.panel = p;
            }
            (Node::Osc, F::Enabled) => st.system.osc_enabled = boolean(v, leaf)?,
            (Node::Osc, F::Write) => st.system.osc_write = boolean(v, leaf)?,
            (Node::Osc, F::Port) => {
                let p = int(num(v, leaf)?);
                if !(1024..=65535).contains(&p) {
                    return Err(Error::new(
                        Code::Range,
                        Some(leaf),
                        "port outside 1024..65535",
                    ));
                }
                st.system.osc_port = p as u16;
            }
            (Node::Clock, F::Source) => {
                st.clock.source = match pick(v, leaf, CLOCK_SOURCES)? {
                    0 => ClockSource::Internal,
                    k => ClockSource::Slot(k as u8 - 1),
                }
            }
            (Node::Clock, F::Reference) => {
                st.clock.reference =
                    [ClockRef::Auto, ClockRef::ClkRec, ClockRef::Fclk][pick(v, leaf, CLOCK_REFS)?]
            }
            (Node::Input(i), f) => {
                let iu = i as usize;
                match f {
                    F::Name => st.inputs[iu].name = a_name(v, leaf)?,
                    F::TrimDb => st.inputs[iu].trim = db10(num(v, leaf)?, TRIM_MIN, TRIM_MAX),
                    F::GainDb => {
                        let Some((lo, hi)) = st.input_module(iu).and_then(|m| m.gain_range) else {
                            return Err(Error::new(
                                Code::ReadOnly,
                                Some(leaf),
                                "this module has no analog gain",
                            ));
                        };
                        st.inputs[iu].gain = db10(num(v, leaf)?, lo, hi);
                    }
                    F::Stereo => st.inputs[iu].stereo = boolean(v, leaf)?,
                    _ => return Err(Error::new(Code::ReadOnly, Some(leaf), "read-only")),
                }
            }
            (Node::Carrier(c), f) => {
                let cu = c as usize;
                match f {
                    F::RfOn => {
                        st.carriers[cu].rf_on = boolean(v, leaf)?;
                        self.applied.push(Leaf { node: Node::Carrier(c), field: F::State });
                    }
                    F::FreqKhz => {
                        let khz = int(num(v, leaf)?);
                        let (lo, hi) = st.carriers[cu].band();
                        if khz < lo as i64 || khz > hi as i64 {
                            return Err(Error::new(
                                Code::Range,
                                Some(leaf),
                                "outside the radio's band",
                            ));
                        }
                        if !st.carriers[cu].above_floor(khz as u32) {
                            return Err(Error::new(Code::Range, Some(leaf), BELOW_FLOOR));
                        }
                        let car = &mut st.carriers[cu];
                        car.freq_khz = khz as u32;
                        // A frequency typed by hand is not a pick, unless it is the picked one.
                        if car.selection().map(|s| s.khz()) != Some(khz as u32) {
                            car.group = None;
                            car.channel = None;
                        }
                        self.pick_changed(c);
                    }
                    F::Region => {
                        let i = pick(v, leaf, osrf_chanplan_tables::REGIONS)?;
                        let car = &mut st.carriers[cu];
                        if let Some(p) = car.plan_profile() {
                            if osrf_chanplan_tables::select::table_index(
                                osrf_chanplan_tables::REGIONS[i],
                                p,
                            )
                            .is_none()
                            {
                                return Err(Error::new(
                                    Code::Range,
                                    Some(leaf),
                                    "no channel plan for this radio in that region",
                                ));
                            }
                        }
                        if car.region != i as u8 {
                            car.region = i as u8;
                            car.group = None;
                            car.channel = None;
                        }
                        self.pick_changed(c);
                    }
                    F::Group => {
                        let car = &mut st.carriers[cu];
                        match v {
                            Value::Null => {
                                car.group = None;
                                car.channel = None;
                            }
                            Value::Str(name) => {
                                let t = car.table().ok_or(Error::new(
                                    Code::Conflict,
                                    Some(leaf),
                                    "this radio has no channel plan in its region",
                                ))?;
                                let g = t
                                    .groups
                                    .iter()
                                    .position(|g| g.name == name.as_str())
                                    .ok_or(Error::new(Code::Range, Some(leaf), "no such group"))?;
                                car.group = Some(g as u8);
                                // The channel comes with the group (same patch) or after it;
                                // only a frequency the group already has keeps its place.
                                car.channel = t.groups[g]
                                    .channels_khz
                                    .iter()
                                    .position(|&k| k == car.freq_khz)
                                    .map(|k| k as u8);
                            }
                            _ => {
                                return Err(Error::new(
                                    Code::BadType,
                                    Some(leaf),
                                    "expected a group name or null",
                                ))
                            }
                        }
                        self.pick_changed(c);
                    }
                    F::Channel => {
                        let car = &mut st.carriers[cu];
                        match v {
                            Value::Null => {
                                car.group = None;
                                car.channel = None;
                            }
                            Value::Num(n) if *n >= 0.0 && whole(*n) => {
                                let (Some(t), Some(g)) = (car.table(), car.group) else {
                                    return Err(Error::new(
                                        Code::Conflict,
                                        Some(leaf),
                                        "pick a group first",
                                    ));
                                };
                                let khz = t.groups[g as usize]
                                    .channels_khz
                                    .get(*n as usize)
                                    .copied()
                                    .ok_or(Error::new(
                                        Code::Range,
                                        Some(leaf),
                                        "no such channel in the group",
                                    ))?;
                                // The tables keep every edge above the floor (their tests);
                                // checked again so no table can put a carrier under it.
                                if !car.above_floor(khz) {
                                    return Err(Error::new(Code::Range, Some(leaf), BELOW_FLOOR));
                                }
                                car.channel = Some(*n as u8);
                                car.freq_khz = khz;
                            }
                            Value::Num(_) => {
                                return Err(Error::new(
                                    Code::Range,
                                    Some(leaf),
                                    "no such channel in the group",
                                ))
                            }
                            _ => {
                                return Err(Error::new(
                                    Code::BadType,
                                    Some(leaf),
                                    "expected a channel number or null",
                                ))
                            }
                        }
                        self.pick_changed(c);
                    }
                    F::TxPowerMw => {
                        let mw = int(num(v, leaf)?);
                        if !TX_POWER_OPTIONS.iter().any(|&o| o as i64 == mw) {
                            return Err(Error::new(
                                Code::Range,
                                Some(leaf),
                                "not one of the power options",
                            ));
                        }
                        st.carriers[cu].tx_power_mw = mw as u16;
                    }
                    F::LinkMode => {
                        let names: Vec<&str, 8> =
                            crate::LINK_MODES.iter().map(|m| m.name).collect();
                        st.carriers[cu].link_mode = pick(v, leaf, &names)? as u8;
                        self.applied.push(Leaf {
                            node: leaf.node,
                            field: F::LatencyUs,
                        });
                    }
                    F::InactiveLayout | F::InactiveMixes => {
                        let Value::List(items) = v else { return Err(Error::new(Code::BadType, Some(leaf), "expected an array")); };
                        if items.len() > MAX_MIXES { return Err(Error::new(Code::Range, Some(leaf), "too many inactive mixes")); }
                        // Both leaves can be supplied in either order in one transaction.
                        // Placeholder IDs are checked only at the atomic commit boundary.
                        let mut entries = st.carriers[cu].inactive.clone();
                        entries.truncate(items.len());
                        while entries.len() < items.len() {
                            let _ = entries.push(osrf_mix_layout::Mix{id:0,width:osrf_mix_layout::Width::Mono,active:false});
                        }
                        for (p,item) in items.iter().enumerate() {
                            if f == F::InactiveMixes {
                                let crate::json::Item::Num(n) = item else { return Err(Error::new(Code::BadType, Some(leaf), "inactive mixes are mix ids")); };
                                if !(0.0..MAX_MIXES as f32).contains(n) || !whole(*n) { return Err(Error::new(Code::Range, Some(leaf), "no such mix")); }
                                entries[p].id = *n as u8;
                            } else {
                                entries[p].width = match item {
                                    crate::json::Item::Str(s) if s == "mono" => osrf_mix_layout::Width::Mono,
                                    crate::json::Item::Str(s) if s == "stereo" => osrf_mix_layout::Width::Stereo,
                                    _ => return Err(Error::new(Code::Range, Some(leaf), "inactive widths are mono or stereo")),
                                };
                            }
                        }
                        st.carriers[cu].inactive = entries;
                    }
                    F::Layout => {
                        let Value::List(items) = v else {
                            return Err(Error::new(Code::BadType, Some(leaf), "expected an array"));
                        };
                        if items.is_empty() || items.len() > MAX_MIXES_PER_CARRIER {
                            return Err(Error::new(
                                Code::Range,
                                Some(leaf),
                                "layout needs 1..mixes_per_carrier positions",
                            ));
                        }
                        let mut layout = Vec::new();
                        for it in items {
                            let w = match it {
                                crate::json::Item::Str(s) if s == "stereo" => Width::Stereo,
                                crate::json::Item::Str(s) if s == "mono" => Width::Mono,
                                _ => {
                                    return Err(Error::new(
                                        Code::Range,
                                        Some(leaf),
                                        "positions are \"stereo\" or \"mono\"",
                                    ))
                                }
                            };
                            let _ = layout.push(w);
                        }
                        let car = &mut st.carriers[cu];
                        car.layout = layout;
                        car.mixes.truncate(car.layout.len());
                        while car.mixes.len() < car.layout.len() {
                            let _ = car.mixes.push(None);
                        }
                        self.placement_changed(c);
                    }
                    F::Mixes => {
                        let Value::List(items) = v else {
                            return Err(Error::new(Code::BadType, Some(leaf), "expected an array"));
                        };
                        let mut mixes = Vec::new();
                        for it in items {
                            let m = match it {
                                crate::json::Item::Null => None,
                                crate::json::Item::Num(n)
                                    if (0.0..MAX_MIXES as f32).contains(n) && whole(*n) =>
                                {
                                    Some(*n as u8)
                                }
                                _ => {
                                    return Err(Error::new(
                                        Code::Range,
                                        Some(leaf),
                                        "entries are mix ids or null",
                                    ))
                                }
                            };
                            mixes.push(m).map_err(|_| {
                                Error::new(Code::Range, Some(leaf), "too many entries")
                            })?;
                        }
                        st.carriers[cu].mixes = mixes;
                        self.placement_changed(c);
                    }
                    _ => return Err(Error::new(Code::ReadOnly, Some(leaf), "read-only")),
                }
            }
            (Node::Mix(m), F::Name) => st.mixes[m as usize].name = a_mix_name(v, leaf)?,
            (Node::Mix(m), F::Color) => {
                st.mixes[m as usize].color = int(num(v, leaf)?).clamp(0, 7) as u8
            }
            (Node::Master(m), F::GainDb) => {
                st.mixes[m as usize].master_gain = db10(num(v, leaf)?, DB_OFF, GAIN_MAX)
            }
            (Node::Master(m), F::Mute) => st.mixes[m as usize].master_mute = boolean(v, leaf)?,
            (Node::Send(m, i), f) => {
                let s = &mut st.mixes[m as usize].sends[i as usize];
                match f {
                    F::GainDb => s.gain = db10(num(v, leaf)?, DB_OFF, GAIN_MAX),
                    F::Pan => s.pan = int(num(v, leaf)?).clamp(-100, 100) as i8,
                    F::Mute => s.mute = boolean(v, leaf)?,
                    _ => return Err(Error::new(Code::ReadOnly, Some(leaf), "read-only")),
                }
            }
            (Node::Pack(id), f) => {
                let k = st.pack_index(id).ok_or(Error::new(
                    Code::BadPath,
                    Some(leaf),
                    "no such pack",
                ))?;
                match f {
                    F::Name => st.packs[k].name = a_name(v, leaf)?,
                    F::Mix => {
                        st.packs[k].mix = match v {
                            Value::Null => None,
                            Value::Num(n) if (0.0..MAX_MIXES as f32).contains(n) && whole(*n) => {
                                Some(*n as u8)
                            }
                            Value::Num(_) => {
                                return Err(Error::new(Code::Range, Some(leaf), "no such mix"))
                            }
                            _ => {
                                return Err(Error::new(
                                    Code::BadType,
                                    Some(leaf),
                                    "expected a mix id or null",
                                ))
                            }
                        }
                    }
                    F::Listen => {
                        st.packs[k].listen =
                            [Listen::Stereo, Listen::Left, Listen::Right, Listen::Sum]
                                [pick(v, leaf, LISTEN)?]
                    }
                    _ => return Err(Error::new(Code::ReadOnly, Some(leaf), "read-only")),
                }
            }
            // desc() said rw but there is no setter: refuse rather than pretend
            // (the meta test checks every rw leaf has one).
            _ => return Err(Error::new(Code::ReadOnly, Some(leaf), "read-only")),
        }
        self.applied.push(leaf);
        Ok(())
    }

    /// A staged air setting (`/air/carriers/{c}/...`): the carrier's own setter, run on the
    /// staged carriers (the first edit copies the applied ones), so a staged value is checked
    /// exactly as an applied one (fit, the 470 MHz floor, a pick with its group), and committed
    /// only if the staged carriers pass [`check_carriers`].  Refused while the show lock is on.
    fn set_staged(&mut self, c: u8, leaf: Leaf, v: &Value) -> Result<(), Error> {
        if self.st.air.lock {
            return Err(crate::air::locked());
        }
        let st = &mut self.st;
        let was_dirty = st.air.dirty;
        if !was_dirty {
            st.air.carriers = st.carriers.clone();
            st.air.dirty = true;
        }
        self.staged_edit = true;
        core::mem::swap(&mut st.carriers, &mut st.air.carriers);
        let (mark, reload, confirm) = (self.applied.leaves.len(), self.applied.reload, self.confirm);
        // staging interrupts nothing: `apply` is the disruptive step
        self.confirm = true;
        let r = self.set(Leaf { node: Node::Carrier(c), field: leaf.field }, v);
        self.confirm = confirm;
        let st = &mut self.st;
        core::mem::swap(&mut st.carriers, &mut st.air.carriers);
        // what the setter listed for the applied carrier and the placements (they did not move)
        // is not what changed: the staged leaves are
        self.applied.leaves.truncate(mark);
        self.applied.reload = reload;
        r?;
        if was_dirty {
            for f in [leaf.field, Field::FreqKhz, Field::Group, Field::Channel, Field::ChannelLabel, Field::Layout, Field::Mixes] {
                self.applied.push(Leaf { node: Node::AirCarrier(c), field: f });
            }
        } else {
            // the first edit: every staged value, so a client holding an older copy of them
            // (they read the applied carriers until now) has them all
            crate::air::air_leaves(&mut self.applied);
        }
        Ok(())
    }

    /// A carrier's frequency or pick moved: its pick fields, and every carrier's warnings
    /// (pair advice depends on both ends).
    fn pick_changed(&mut self, c: u8) {
        for f in [
            Field::FreqKhz,
            Field::Region,
            Field::Group,
            Field::Channel,
            Field::ChannelLabel,
        ] {
            self.applied.push(Leaf {
                node: Node::Carrier(c),
                field: f,
            });
        }
        for d in 0..MAX_CARRIERS as u8 {
            self.applied.push(Leaf {
                node: Node::Carrier(d),
                field: Field::Warnings,
            });
        }
    }

    fn placement_changed(&mut self, c: u8) {
        let n = Node::Carrier(c);
        self.applied.push(Leaf {
            node: n,
            field: Field::Layout,
        });
        self.applied.push(Leaf {
            node: n,
            field: Field::Mixes,
        });
        self.applied.push(Leaf {
            node: n,
            field: Field::WmasOk,
        });
        for m in 0..MAX_MIXES as u8 {
            for f in [Field::Carrier, Field::Position, Field::Width] {
                self.applied.push(Leaf {
                    node: Node::Mix(m),
                    field: f,
                });
            }
        }
    }

    /// Whole-state checks, then swap in.  Bumps `rev` when anything changed.
    pub fn commit(self, st: &mut State) -> Result<Applied, Error> {
        check(&self.st)?;
        if self.staged_edit {
            check_carriers(&self.st.air.carriers, Node::AirCarrier)?;
        }
        let applied = self.applied;
        let rev = st.rev;
        *st = self.st;
        st.rev = if applied.is_empty() {
            rev
        } else {
            rev.wrapping_add(1)
        };
        Ok(applied)
    }
}

pub const BELOW_FLOOR: &str =
    "the carrier would reach below 470.000 MHz (its -40 dB skirt and a 100 kHz margin count)";

pub const CLOCK_SOURCES: &[&str] = &["internal", "slot0", "slot1"];
pub const CLOCK_REFS: &[&str] = &["auto", "clk_rec", "fclk"];
pub const LISTEN: &[&str] = &["stereo", "left", "right", "sum"];

/// The invariants a committed state keeps.
pub fn check(st: &State) -> Result<(), Error> {
    check_carriers(&st.carriers, Node::Carrier)?;
    if let ClockSource::Slot(s) = st.clock.source {
        let ok = st.slots[s as usize]
            .module
            .as_ref()
            .map(|m| m.clock_master || m.has_clk_rec)
            .unwrap_or(false);
        if !ok {
            return Err(Error::new(
                Code::Conflict,
                Some(Leaf {
                    node: Node::Clock,
                    field: Field::Source,
                }),
                "that slot has no module that can be the clock source",
            ));
        }
    }
    Ok(())
}

/// What every set of carriers keeps, applied or staged (`node` names them in the error): layouts
/// the link mode and the radio take, each mix placed once, edges above 470 MHz, a pick with its
/// group and frequency.
pub fn check_carriers(carriers: &[Carrier; MAX_CARRIERS], node: fn(u8) -> Node) -> Result<(), Error> {
    let car_leaf = |c: usize, f: Field| {
        Some(Leaf {
            node: node(c as u8),
            field: f,
        })
    };
    let mut seen = [false; MAX_MIXES];
    for (c, car) in carriers.iter().enumerate() {
        // a row of the layout table that the carrier's link mode has a profile for (what the
        // beacon names: anything else a pack mutes on, MP6), whose plan and in-band control bit
        // fit the block of the carrier's radio (`docs/link/layouts_any.md`)
        if osrf_link_mode::profiles::find(car.mode(), &car.layout).is_none() {
            return Err(Error::new(
                Code::Conflict,
                car_leaf(c, Field::Layout),
                "no link profile for this layout in this link mode",
            ));
        }
        if !osrf_link_mode::layouts::valid(car.mode(), &car.layout, car.radio_profile()) {
            return Err(Error::new(
                Code::Conflict,
                car_leaf(c, Field::Layout),
                "layout does not fit this radio in this link mode",
            ));
        }
        if car.mixes.len() != car.layout.len() {
            return Err(Error::new(
                Code::Conflict,
                car_leaf(c, Field::Mixes),
                "mixes and layout differ in length",
            ));
        }
        for m in car.mixes.iter().flatten() {
            if *m as usize >= MAX_MIXES || seen[*m as usize] {
                return Err(Error::new(
                    Code::Conflict,
                    car_leaf(c, Field::Mixes),
                    "a mix is on two positions",
                ));
            }
            seen[*m as usize] = true;
        }
    }
    for (c, car) in carriers.iter().enumerate() {
        for mix in &car.inactive {
            if mix.active || mix.id as usize >= MAX_MIXES || seen[mix.id as usize] {
                return Err(Error::new(Code::Conflict, car_leaf(c, Field::InactiveMixes), "inactive mix must have one owner and no active placement"));
            }
            seen[mix.id as usize] = true;
        }
    }
    // The channel plan.  Spacing between the carriers is advice (`/carriers/{c}/warnings`),
    // never a reason to refuse (rules 4.7, 8.4; the same channel on both radios is allowed,
    // Jacob 2026-10-14).  What is refused: a carrier edge under 470.000 MHz, and a group
    // without a channel.
    for (c, car) in carriers.iter().enumerate() {
        if !car.above_floor(car.freq_khz) {
            return Err(Error::new(
                Code::Range,
                car_leaf(c, Field::FreqKhz),
                BELOW_FLOOR,
            ));
        }
        match (car.group, car.channel) {
            (Some(_), None) => {
                return Err(Error::new(
                    Code::Conflict,
                    car_leaf(c, Field::Channel),
                    "pick a channel in the group",
                ))
            }
            (None, Some(_)) => {
                return Err(Error::new(
                    Code::Conflict,
                    car_leaf(c, Field::Group),
                    "a channel needs its group",
                ))
            }
            _ => {}
        }
        if let Some(s) = car.selection() {
            if s.khz() != car.freq_khz {
                return Err(Error::new(
                    Code::Conflict,
                    car_leaf(c, Field::Channel),
                    "the pick and the frequency differ",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::{Item, Value};
    use heapless::String;

    fn demo() -> State {
        let mut st = State::new();
        st.slots[0].module = Some(analog_module("A1"));
        st.carriers[0].radio = Some(si4463_radio());
        st.carriers[1].radio = Some(si4463_radio());
        st
    }
    fn s(x: &str) -> Value {
        Value::Str(String::try_from(x).unwrap())
    }
    fn apply(st: &mut State, confirm: bool, changes: &[(&str, Value)]) -> Result<Applied, Error> {
        let mut t = Txn::new(st, confirm);
        for (p, v) in changes {
            t.set_path(p, v)?;
        }
        t.commit(st)
    }

    #[test]
    fn send_gain_is_clamped_and_quantized() {
        let mut st = demo();
        apply(
            &mut st,
            false,
            &[("/mixes/0/sends/1/gain_db", Value::Num(-6.04))],
        )
        .unwrap();
        assert_eq!(st.mixes[0].sends[1].gain, -60);
        apply(
            &mut st,
            false,
            &[("/mixes/0/sends/1/gain_db", Value::Num(40.0))],
        )
        .unwrap();
        assert_eq!(st.mixes[0].sends[1].gain, GAIN_MAX);
        apply(
            &mut st,
            false,
            &[("/mixes/0/sends/1/gain_db", Value::Num(-500.0))],
        )
        .unwrap();
        assert_eq!(st.mixes[0].sends[1].gain, DB_OFF);
        assert_eq!(st.rev, 3);
    }

    #[test]
    fn types_are_not_coerced() {
        let mut st = demo();
        let e = apply(&mut st, false, &[("/mixes/0/master/mute", Value::Num(1.0))]).unwrap_err();
        assert_eq!(e.code, Code::BadType);
        let e = apply(
            &mut st,
            false,
            &[("/mixes/0/name", s("this name is far too long"))],
        )
        .unwrap_err();
        assert_eq!(e.code, Code::Range);
        assert_eq!(st.rev, 0);
    }

    #[test]
    fn mix_names_follow_the_mix_name_rule() {
        let mut st = demo();
        // accepted: 1 to 8 characters of A-Z, a-z, 0-9, space and -, stored without the spaces
        // around them
        for (given, stored) in [
            ("Vox", "Vox"),
            ("Keys L", "Keys L"),
            ("  Bass  ", "Bass"),
            ("In-ear 2", "In-ear 2"),
            ("DRUMMER1", "DRUMMER1"),
            ("1", "1"),
        ] {
            apply(&mut st, false, &[("/mixes/3/name", s(given))]).unwrap();
            assert_eq!(st.mixes[3].name.as_str(), stored, "{given:?}");
        }
        let rev = st.rev;
        // refused with `range` and the rule's message; nothing applied
        let bad = "a mix name takes only letters A-Z and a-z, digits 0-9, space and -";
        for (given, why) in [
            ("", "a mix name needs 1 to 8 characters"),
            ("   ", "a mix name needs 1 to 8 characters"),
            ("Drummer 2", "a mix name has at most 8 characters"),
            ("this name is far too long", "a mix name has at most 8 characters"),
            ("Keys_L", bad),
            ("~!@#$%", bad),
            ("Gtr.", bad),
            ("Gitarr\u{e9}", bad),
            ("\u{1F3B8}", bad),
            ("Vox\t", bad),
        ] {
            let e = apply(&mut st, false, &[("/mixes/3/name", s(given))]).unwrap_err();
            assert_eq!((e.code, e.message), (Code::Range, why), "{given:?}");
            assert_eq!(e.leaf.map(|l| l.field), Some(Field::Name));
        }
        assert_eq!(st.rev, rev);
        assert_eq!(st.mixes[3].name.as_str(), "1");
        let e = apply(&mut st, false, &[("/mixes/3/name", Value::Num(1.0))]).unwrap_err();
        assert_eq!(e.code, Code::BadType);
        // other names keep the 16-byte rule: a pack name may be longer than a mix's
        apply(&mut st, false, &[("/inputs/0/name", s("Kick drum in"))]).unwrap();
        // the rule is the one `[audio] labels` and the labels encoder use
        for given in ["Vox", "  Bass  ", "", "Drums 2", "Drummer 2", "Keys_L", "Gitarr\u{e9}"] {
            let api = apply(&mut st, false, &[("/mixes/3/name", s(given))]).map(|_| st.mixes[3].name.clone());
            let rule = osrf_link_mode::label::check(given).map(name);
            assert_eq!(api.ok(), rule.ok(), "{given:?}");
        }
        assert_eq!(MIX_NAME_LEN, osrf_link_mode::label::LABEL_LEN);
    }

    #[test]
    fn air_labels_follow_the_placement() {
        let mut st = demo();
        // launch default: mixes 0 and 1 on carrier 0, 2 and 3 on carrier 1
        apply(&mut st, false, &[("/mixes/0/name", s("Vox")), ("/mixes/3/name", s("Drums"))]).unwrap();
        assert_eq!(&st.air_labels(0)[..], &["Vox", "Mix 2"]);
        assert_eq!(&st.air_labels(1)[..], &["Mix 3", "Drums"]);
        // a position without a mix has no name; a mix moved takes its name along
        let l0 = heapless::Vec::from_slice(&[Item::Num(3.0), Item::Null]).unwrap();
        let l1 = heapless::Vec::from_slice(&[Item::Num(2.0), Item::Null]).unwrap();
        apply(&mut st, true, &[("/carriers/1/mixes", Value::List(l1)), ("/carriers/0/mixes", Value::List(l0))]).unwrap();
        assert_eq!(&st.air_labels(0)[..], &["Drums", ""]);
        assert_eq!(&st.air_labels(1)[..], &["Mix 3", ""]);
        assert!(st.air_labels(2).is_empty(), "no such carrier");
    }

    #[test]
    fn air_ids_follow_the_mix_not_the_position() {
        let mut st = demo();
        // launch default: mixes 0 and 1 on carrier 0, 2 and 3 on carrier 1: ids 1, 2 and 3, 4
        assert_eq!(&st.air_ids(0)[..], &[1, 2]);
        assert_eq!(&st.air_ids(1)[..], &[3, 4]);
        // swapped on carrier 0: the ids swap with them; renaming changes no id
        let l0 = heapless::Vec::from_slice(&[Item::Num(1.0), Item::Num(0.0)]).unwrap();
        apply(&mut st, true, &[("/carriers/0/mixes", Value::List(l0)), ("/mixes/0/name", s("Vox"))]).unwrap();
        assert_eq!(&st.air_ids(0)[..], &[2, 1]);
        assert_eq!(&st.air_labels(0)[..], &["Mix 2", "Vox"]);
        // a mix moved to the other carrier takes its id along; an empty position has none
        let l0 = heapless::Vec::from_slice(&[Item::Num(1.0), Item::Null]).unwrap();
        let l1 = heapless::Vec::from_slice(&[Item::Num(2.0), Item::Num(0.0)]).unwrap();
        apply(&mut st, true, &[("/carriers/1/mixes", Value::List(l1)), ("/carriers/0/mixes", Value::List(l0))]).unwrap();
        assert_eq!(&st.air_ids(0)[..], &[2, 0]);
        assert_eq!(&st.air_ids(1)[..], &[3, 1]);
        // the API's `/mixes/{m}/id` is the definition id the air id is made from
        for m in 0..MAX_MIXES {
            assert_eq!(crate::air_mix_id(m) as usize, m + 1);
        }
        assert!(st.air_ids(2).is_empty(), "no such carrier");
    }

    #[test]
    fn the_system_rf_switch_keeps_each_carriers_own() {
        let mut st = demo();
        st.air.lock = true;
        let e = apply(&mut st, true, &[("/system/rf_on", Value::Bool(false))]).unwrap_err();
        assert_eq!(e.code, Code::Locked);
        st.air.lock = false;
        let e = apply(&mut st, false, &[("/system/rf_on", Value::Bool(false))]).unwrap_err();
        assert_eq!(e.code, Code::NeedsConfirm);
        assert!(st.system.rf_on);
        st.carriers[1].rf_on = false;
        let a = apply(&mut st, true, &[("/system/rf_on", Value::Bool(false))]).unwrap();
        assert!(a.leaves.contains(&Leaf { node: Node::Carrier(0), field: Field::State }));
        assert!(!st.system.rf_on);
        assert_eq!(st.carrier_state(0), CarrierState::Off);
        // each carrier's own switch is untouched: back on restores exactly what was on
        assert!(st.carriers[0].rf_on && !st.carriers[1].rf_on);
        apply(&mut st, true, &[("/system/rf_on", Value::Bool(true))]).unwrap();
        assert_eq!(st.carrier_state(0), CarrierState::OnAir);
        assert_eq!(st.carrier_state(1), CarrierState::Off);
    }

    #[test]
    fn disruptive_needs_confirm_and_read_only_refused() {
        let mut st = demo();
        let e = apply(
            &mut st,
            false,
            &[("/carriers/0/freq_khz", Value::Num(500_000.0))],
        )
        .unwrap_err();
        assert_eq!(e.code, Code::NeedsConfirm);
        apply(
            &mut st,
            true,
            &[("/carriers/0/freq_khz", Value::Num(500_000.0))],
        )
        .unwrap();
        assert_eq!(st.carriers[0].freq_khz, 500_000);
        let e = apply(
            &mut st,
            true,
            &[("/carriers/0/latency_us", Value::Num(1.0))],
        )
        .unwrap_err();
        assert_eq!(e.code, Code::ReadOnly);
        let e = apply(
            &mut st,
            true,
            &[("/carriers/0/freq_khz", Value::Num(900_000.0))],
        )
        .unwrap_err();
        assert_eq!(e.code, Code::Range);
    }

    #[test]
    fn patch_is_atomic() {
        let mut st = demo();
        let before = st.clone();
        let e = apply(
            &mut st,
            false,
            &[
                ("/mixes/0/master/gain_db", Value::Num(-3.0)),
                ("/mixes/0/master/mute", s("yes")),
            ],
        )
        .unwrap_err();
        assert_eq!(e.code, Code::BadType);
        assert_eq!(st, before);
    }

    #[test]
    fn overlapping_carriers_are_allowed_with_a_warning() {
        let mut st = demo();
        // 518.500 against 518.000: not refused (rule 4.7); both are hand-entered frequencies,
        // so the warnings say so and the pair is unchecked.
        apply(
            &mut st,
            true,
            &[("/carriers/1/freq_khz", Value::Num(518_500.0))],
        )
        .unwrap();
        assert_eq!(st.carriers[1].freq_khz, 518_500);
        let mut n = heapless::Vec::<crate::chanplan::Note, 4>::new();
        crate::chanplan::warnings(&st, 1, &mut |x| {
            let _ = n.push(x);
        });
        assert_eq!(
            &n[..],
            &[
                crate::chanplan::Note::NotInTable,
                crate::chanplan::Note::Unchecked { with: 0 }
            ]
        );
    }

    #[test]
    fn nothing_below_470_mhz_edges_included() {
        let mut st = demo();
        // The Si4463 dual carrier's table: 1.3 MHz widest edge plus the 100 kHz margin, so
        // 470.750 is the lowest centre; 470.650 (occupied edge exactly on 470.000) is refused.
        for khz in [470_000.0, 470_650.0, 470_749.0, 469_000.0] {
            let e = apply(&mut st, true, &[("/carriers/0/freq_khz", Value::Num(khz))]).unwrap_err();
            assert_eq!(e.code, Code::Range, "{khz}");
            assert_eq!(e.message, BELOW_FLOOR);
        }
        apply(
            &mut st,
            true,
            &[("/carriers/0/freq_khz", Value::Num(470_750.0))],
        )
        .unwrap();
        apply(
            &mut st,
            true,
            &[("/carriers/0/freq_khz", Value::Num(471_552.0))],
        )
        .unwrap();
        // A state that somehow holds one does not commit.
        st.carriers[1].freq_khz = 470_000;
        let e = apply(&mut st, false, &[("/mixes/0/name", s("x"))]).unwrap_err();
        assert_eq!(e.code, Code::Range);
    }

    fn sel(st: &State, c: usize) -> (Option<&'static str>, Option<u8>, u32) {
        let car = &st.carriers[c];
        (
            car.selection().map(|s| s.group().name),
            car.selection().map(|s| s.channel_index()),
            car.freq_khz,
        )
    }

    #[test]
    fn picking_a_group_and_channel_sets_the_frequency() {
        let mut st = demo();
        // Group and channel in one patch.
        let a = apply(
            &mut st,
            true,
            &[
                ("/carriers/0/group", s("G1")),
                ("/carriers/0/channel", Value::Num(1.0)),
            ],
        )
        .unwrap();
        assert_eq!(sel(&st, 0), (Some("G1"), Some(1), 475_250));
        for f in [Field::FreqKhz, Field::ChannelLabel, Field::Warnings] {
            assert!(a.leaves.contains(&Leaf {
                node: Node::Carrier(0),
                field: f
            }));
        }
        // The other carrier's warnings move too.
        assert!(a.leaves.contains(&Leaf {
            node: Node::Carrier(1),
            field: Field::Warnings
        }));
        // A channel alone within the picked group.
        apply(&mut st, true, &[("/carriers/0/channel", Value::Num(0.0))]).unwrap();
        assert_eq!(sel(&st, 0), (Some("G1"), Some(0), 472_000));
        // It retunes, so it needs confirm.
        let e = apply(&mut st, false, &[("/carriers/0/channel", Value::Num(1.0))]).unwrap_err();
        assert_eq!(e.code, Code::NeedsConfirm);
        // A group alone, when the frequency is not one of its channels: refused at commit.
        let e = apply(&mut st, true, &[("/carriers/0/group", s("G2"))]).unwrap_err();
        assert_eq!(e.code, Code::Conflict);
        assert_eq!(sel(&st, 0), (Some("G1"), Some(0), 472_000));
        // A group that has the current frequency keeps it: 495.400, entered by hand, is G1's
        // third channel.
        apply(
            &mut st,
            true,
            &[("/carriers/0/freq_khz", Value::Num(495_400.0))],
        )
        .unwrap();
        assert_eq!(sel(&st, 0), (None, None, 495_400));
        apply(&mut st, true, &[("/carriers/0/group", s("G1"))]).unwrap();
        assert_eq!(sel(&st, 0), (Some("G1"), Some(2), 495_400));
        // Unknown group, channel past the group's end, wrong types.
        assert_eq!(
            apply(&mut st, true, &[("/carriers/0/group", s("G99"))])
                .unwrap_err()
                .code,
            Code::Range
        );
        assert_eq!(
            apply(&mut st, true, &[("/carriers/0/channel", Value::Num(9.0))])
                .unwrap_err()
                .code,
            Code::Range
        );
        assert_eq!(
            apply(&mut st, true, &[("/carriers/0/channel", s("1"))])
                .unwrap_err()
                .code,
            Code::BadType
        );
        // No group: a channel number means nothing.
        let e = apply(&mut st, true, &[("/carriers/1/channel", Value::Num(0.0))]).unwrap_err();
        assert_eq!(e.code, Code::Conflict);
    }

    #[test]
    fn a_hand_entered_frequency_clears_the_pick() {
        let mut st = demo();
        apply(
            &mut st,
            true,
            &[
                ("/carriers/0/group", s("G1")),
                ("/carriers/0/channel", Value::Num(0.0)),
            ],
        )
        .unwrap();
        // The picked channel's own frequency keeps the pick.
        apply(
            &mut st,
            true,
            &[("/carriers/0/freq_khz", Value::Num(472_000.0))],
        )
        .unwrap();
        assert_eq!(sel(&st, 0), (Some("G1"), Some(0), 472_000));
        apply(
            &mut st,
            true,
            &[("/carriers/0/freq_khz", Value::Num(471_552.0))],
        )
        .unwrap();
        assert_eq!(sel(&st, 0), (None, None, 471_552));
        // Null clears a pick and leaves the frequency.
        apply(
            &mut st,
            true,
            &[
                ("/carriers/0/group", s("G3")),
                ("/carriers/0/channel", Value::Num(1.0)),
            ],
        )
        .unwrap();
        apply(&mut st, true, &[("/carriers/0/group", Value::Null)]).unwrap();
        assert_eq!(sel(&st, 0), (None, None, 486_650));
    }

    #[test]
    fn same_channel_and_incompatible_picks_are_allowed() {
        let mut st = demo();
        apply(
            &mut st,
            true,
            &[
                ("/carriers/0/group", s("G1")),
                ("/carriers/0/channel", Value::Num(0.0)),
                ("/carriers/1/group", s("G1")),
                ("/carriers/1/channel", Value::Num(0.0)),
            ],
        )
        .unwrap();
        assert_eq!(st.carriers[0].freq_khz, st.carriers[1].freq_khz);
        // G1's 475.250 against G2's 474.000: different groups, incompatible, still applied.
        apply(
            &mut st,
            true,
            &[
                ("/carriers/0/group", s("G1")),
                ("/carriers/0/channel", Value::Num(1.0)),
                ("/carriers/1/group", s("G2")),
                ("/carriers/1/channel", Value::Num(1.0)),
            ],
        )
        .unwrap();
        assert_eq!(
            (st.carriers[0].freq_khz, st.carriers[1].freq_khz),
            (475_250, 474_000)
        );
        let mut b = [0u8; 128];
        let mut w = crate::json::BufWriter::new(&mut b);
        crate::chanplan::write_warnings(&st, 1, &mut w).unwrap();
        assert_eq!(
            w.as_str(),
            r#"[{"code":"incompatible","carrier":0,"margin_khz":-350}]"#
        );
    }

    #[test]
    fn region_must_have_a_table_for_the_radio() {
        let mut st = demo();
        apply(&mut st, false, &[("/carriers/0/region", s("us_part15"))]).unwrap();
        assert_eq!(
            apply(&mut st, false, &[("/carriers/0/region", s("mars"))])
                .unwrap_err()
                .code,
            Code::Range
        );
        // A radio with no table: no group to pick, and it says so.
        st.carriers[0].radio.as_mut().unwrap().plan_profile = "";
        assert_eq!(
            apply(&mut st, true, &[("/carriers/0/group", s("G1"))])
                .unwrap_err()
                .code,
            Code::Conflict
        );
    }

    #[test]
    fn layout_and_mix_placement() {
        let mut st = demo();
        let mono4 = Value::List(
            heapless::Vec::from_slice(&[
                Item::Str(String::try_from("mono").unwrap()),
                Item::Str(String::try_from("mono").unwrap()),
                Item::Str(String::try_from("mono").unwrap()),
                Item::Str(String::try_from("mono").unwrap()),
            ])
            .unwrap(),
        );
        let mixes = Value::List(
            heapless::Vec::from_slice(&[
                Item::Num(0.0),
                Item::Num(1.0),
                Item::Num(4.0),
                Item::Num(5.0),
            ])
            .unwrap(),
        );
        let a = apply(
            &mut st,
            true,
            &[
                ("/carriers/0/layout", mono4.clone()),
                ("/carriers/0/mixes", mixes),
            ],
        )
        .unwrap();
        assert_eq!(st.mix_placement(4), Some((0, 2, Width::Mono)));
        assert!(a.reload || a.leaves.len() > 3);
        // Mix 2 sits on carrier 1 already: putting it on carrier 0 as well is a conflict.
        let dup = Value::List(
            heapless::Vec::from_slice(&[Item::Num(2.0), Item::Null, Item::Null, Item::Null])
                .unwrap(),
        );
        assert_eq!(
            apply(&mut st, true, &[("/carriers/0/mixes", dup)])
                .unwrap_err()
                .code,
            Code::Conflict
        );
        // Three stereo mixes are a row of the layout table, but only on the ~2 Mb/s block: an
        // Si4463 carrier refuses them, an EFR32FG23 one takes them.
        let st3 = Value::List(
            heapless::Vec::from_slice(&[
                Item::Str(String::try_from("stereo").unwrap()),
                Item::Str(String::try_from("stereo").unwrap()),
                Item::Str(String::try_from("stereo").unwrap()),
            ])
            .unwrap(),
        );
        let e = apply(&mut st, true, &[("/carriers/0/layout", st3.clone())]).unwrap_err();
        assert_eq!((e.code, e.message), (Code::Conflict, "layout does not fit this radio in this link mode"));
        st.carriers[0].radio.as_mut().unwrap().kind = crate::RadioKind::Efr32fg23;
        apply(&mut st, true, &[("/carriers/0/layout", st3)]).unwrap();
        assert_eq!(st.carriers[0].mixes.len(), 3);
    }

    fn layout_value(layout: &[Width]) -> Value {
        let mut v = heapless::Vec::new();
        for w in layout {
            let name = if *w == Width::Stereo { "stereo" } else { "mono" };
            v.push(Item::Str(String::try_from(name).unwrap())).unwrap();
        }
        Value::List(v)
    }

    /// Every row of the layout table in every link mode on both radios
    /// (`docs/link/layouts_any.md`): a carrier takes exactly the rows its mode has a link profile
    /// for whose plan fits its radio's block (`osrf_link_mode::layouts::valid`), mixes on every
    /// position.
    #[test]
    fn a_carrier_takes_exactly_the_valid_rows_of_the_layout_table() {
        // the cap is the link-mode table's, not a constant: every row fits it and one fills it
        let longest = osrf_link_mode::layouts::REGISTRY.iter().map(|(_, l)| l.len()).max().unwrap();
        assert_eq!(MAX_MIXES_PER_CARRIER, longest);
        assert!(MAX_MIXES_PER_CARRIER <= MAX_MIXES, "a full carrier needs that many mix definitions");
        let mut taken = [0usize; 2];
        for (mi, mode) in osrf_link_mode::ALL.iter().enumerate() {
            for &(_, layout) in osrf_link_mode::layouts::REGISTRY.iter() {
                for (ri, kind) in [crate::RadioKind::Si4463, crate::RadioKind::Efr32fg23].into_iter().enumerate() {
                    let mut st = demo();
                    st.carriers[0].radio.as_mut().unwrap().kind = kind;
                    let mut mixes = heapless::Vec::new();
                    for m in 0..layout.len() {
                        mixes.push(Item::Num(m as f32)).unwrap();
                    }
                    let got = apply(
                        &mut st,
                        true,
                        &[
                            ("/carriers/1/mixes", Value::List(heapless::Vec::from_slice(&[Item::Null, Item::Null]).unwrap())),
                            ("/carriers/0/link_mode", s(mode.name)),
                            ("/carriers/0/layout", layout_value(layout)),
                            ("/carriers/0/mixes", Value::List(mixes)),
                        ],
                    );
                    let want = osrf_link_mode::layouts::valid(mode, layout, kind.radio_profile());
                    assert_eq!(got.is_ok(), want, "{} on {layout:?}, {kind:?}: {got:?}", mode.name);
                    if want {
                        taken[ri] += 1;
                        assert_eq!(st.carriers[0].link_mode as usize, mi);
                        let n = layout.len();
                        assert_eq!(st.mix_placement(n - 1), Some((0, n - 1, layout[n - 1])));
                    } else {
                        assert_eq!(got.unwrap_err().code, Code::Conflict);
                    }
                }
            }
        }
        // Every visible mode offers four units at 1 Mb/s or eight at 2 Mb/s.
        assert_eq!(taken, [5 * 11, 5 * 87]);
        // The revised Low latency mono codec fits four mono mixes with in-band control.
        let mut st = demo();
        let mono4 = layout_value(&[Width::Mono; 4]);
        apply(&mut st, true, &[("/carriers/0/link_mode", s("low_latency")), ("/carriers/0/layout", mono4)]).unwrap();
        // a sequence that is no row (five stereo mixes fit no mode) is refused on any radio
        let mut st = demo();
        st.carriers[0].radio.as_mut().unwrap().kind = crate::RadioKind::Efr32fg23;
        let e = apply(&mut st, true, &[("/carriers/0/layout", layout_value(&[Width::Stereo; 5]))]).unwrap_err();
        assert_eq!((e.code, e.message), (Code::Conflict, "no link profile for this layout in this link mode"));
        // Legacy nine-unit Range rows remain decodable but are not offered for new edits.
        let sm5 = [Width::Stereo, Width::Stereo, Width::Stereo, Width::Stereo, Width::Mono];
        let e = apply(&mut st, true, &[("/carriers/0/link_mode", s("range")), ("/carriers/0/layout", layout_value(&sm5))]).unwrap_err();
        assert_eq!((e.code, e.message), (Code::Conflict, "layout does not fit this radio in this link mode"));
        // and every mode of the menu has the four 2026 layouts on the launch radio
        assert!(osrf_link_mode::ALL.iter().all(|m| osrf_link_mode::layouts::ALL.iter().all(|l| {
            osrf_link_mode::layouts::valid(m, l, &osrf_link_mode::radio::SI4463_DUAL_1M)
        })));
    }

    #[test]
    fn clock_source_needs_a_clock_module() {
        let mut st = demo();
        let e = apply(&mut st, true, &[("/clock/source", s("slot0"))]).unwrap_err();
        assert_eq!(e.code, Code::Conflict);
        st.slots[1].module = Some(Module {
            clock_master: true,
            has_clk_rec: true,
            ..analog_module("X")
        });
        apply(&mut st, true, &[("/clock/source", s("slot1"))]).unwrap();
        assert_eq!(st.clock.source, ClockSource::Slot(1));
    }

    #[test]
    fn analog_gain_follows_the_module() {
        let mut st = demo();
        apply(&mut st, false, &[("/inputs/0/gain_db", Value::Num(60.0))]).unwrap();
        assert_eq!(st.inputs[0].gain, 420);
        st.slots[0].module.as_mut().unwrap().gain_range = None;
        assert_eq!(
            apply(&mut st, false, &[("/inputs/0/gain_db", Value::Num(6.0))])
                .unwrap_err()
                .code,
            Code::ReadOnly
        );
    }
}
