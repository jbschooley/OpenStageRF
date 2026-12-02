// SPDX-License-Identifier: AGPL-3.0-or-later
//! Applied-state synchronisation for a rack that applies settings itself (decision C14,
//! `docs/control/VISIONCB_HTTP_API.md`).
//!
//! On the VisionCB rack the M7's audio core owns what is applied (`RackLink` in
//! `apps/audio_link`); the front panel (Pico, through the M4) and every network client only
//! *ask*.  This module is the network side of that rule, with no transport and no platform in
//! it, so the host mock and the rack's control core run the same code:
//!
//! - [`Snapshot`]: what the rack has applied, as it publishes it (on the rack, decoded from the
//!   M7's state packet).  The only input that changes [`Sync::st`].
//! - [`project`]: writes a snapshot into the API's [`State`] and lists the leaves that moved.
//! - [`plan`]: validates a client's `changes` exactly as the API does ([`Txn`], all of C7/C12/
//!   C13), refuses paths this rack does not apply (`unsupported`), and turns the rest into
//!   [`RackRequest`]s.  Nothing in the published state changes here.
//! - [`Sync`]: pending requests, a coalescing [`Outbox`] towards the rack, and the fan-out:
//!   every applied change goes to every client through [`Clients::changed`] (the client that
//!   asked included), and each request settles once through [`Clients::settled`] when the
//!   snapshot shows its values, the rack refuses it, or its deadline passes.
//! - [`sim::SimRack`]: a host stand-in for the M7 (its validation, approximated) for tests and
//!   the mock's `--rack-sim` mode.
//!
//! The panel is not a [`Clients`] sink: on the rack it reads the same snapshot directly (the
//! M4's `mirror`), so a network change reaches the panel exactly when it reaches the network
//! clients, and a panel change reaches the network clients through [`Sync::observe`].

use crate::apply::{self, Applied, Code, Error, Txn};
use crate::json::{JsonError, Reader};
use crate::tree::{self, Field, Leaf, Node, Target};
use crate::*;
use core::fmt;
use heapless::{Deque, Vec};
use osrf_link_mode::label::LABEL_LEN;
use osrf_mix_layout::{Entries, Layout, Mix as LayoutMix, Width as LayoutWidth};

/// "No input" in a rack route (`osrf_panel::rack::NO_INPUT`, `Settings::SILENT`).
pub const NO_INPUT: u8 = 255;
/// `by` of a change no network client asked for: the front panel or the rack itself.
pub const RACK: u32 = 0;
/// Rack input channels a route can name (`osrf_mix_layout::Settings::valid`).
pub const RACK_INPUTS: u8 = 32;
/// Pending requests at once, over every client.
pub const MAX_PENDING: usize = 16;
/// Leaves a pending request checks against the snapshot.
pub const MAX_EXPECT: usize = 16;
/// Rack requests one client request can turn into.
/// (A name and the settings for each mix on this rack's one carrier, a retune, a layout, the
/// radio's and the system's RF switch: [`plan`] refuses the mixes not on air there.)
pub const MAX_PLAN: usize = MAX_MIXES_PER_CARRIER * 2 + 4;
/// Rack requests waiting for the transport (after coalescing).
pub const OUTBOX: usize = 16;

/// One mix definition as the rack applied it (`osrf_mix_layout::Definition`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MixDef {
    /// Space padded, the mix-name rule (`osrf_link_mode::label`).
    pub name: [u8; LABEL_LEN],
    pub left: u8,
    pub right: u8,
    pub gain: Db10,
    pub mute: bool,
}

/// One input slot the rack reports, in the rack's channel numbering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputSlot {
    pub name: Short,
    pub first: u8,
    pub channels: u8,
    pub lock: Option<bool>,
}

/// What the rack has applied, for its one radio (`radio`, the API carrier index).
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub radio: u8,
    pub khz: u32,
    /// Index into `osrf_link_mode::MENU` (the rack's), not `ALL` (the API's).
    pub mode: u8,
    /// The rack's layout revision: what a layout request must name (stale otherwise).
    pub revision: u32,
    /// Active mixes in position order, then the retained inactive ones.
    pub entries: Entries,
    pub definitions: [Option<MixDef>; MAX_MIXES],
    pub slots: Vec<InputSlot, MAX_SLOTS>,
    /// The rack's answer to the last layout request it refused: (its revision, why).
    pub layout_result: Option<(u32, osrf_mix_layout::Error)>,
    /// The operator's channel pick the rack holds for its radio, when the radio is on it
    /// (`osrf_chanplan_tables::Selection::to_words`); `None`: a typed frequency (Custom).
    pub pick: Option<[u32; 2]>,
    /// The radio's own RF switch (`/carriers/{radio}/rf_on`).
    pub rf_on: bool,
    /// The system RF switch (`/system/rf_on`): off, no radio transmits; each keeps its own.
    pub system_rf_on: bool,
}

impl Snapshot {
    /// The position on the carrier of the active mix `id`.
    pub fn position(&self, id: u8) -> Option<usize> {
        self.entries
            .iter()
            .filter(|m| m.active)
            .position(|m| m.id == id)
    }
    /// The rack's current layout, as a layout request names it.
    pub fn entries_layout(&self) -> Layout {
        Layout {
            mode: self.mode,
            entries: self.entries.clone(),
        }
    }
    pub fn active_count(&self) -> usize {
        self.entries.iter().filter(|m| m.active).count()
    }
}

/// What the network side asks the rack to do (on the rack: a `RackCommand` or a layout
/// request on the M4's `RackLink`, the same queues the panel uses).
#[derive(Clone, Debug, PartialEq)]
pub enum RackRequest {
    /// Position `position`'s mix hears rack channels `left` / `right` at `gain`, `mute`.
    MixSettings {
        position: u8,
        left: u8,
        right: u8,
        gain: Db10,
        mute: bool,
    },
    /// Mix `id` (on air on this radio) is called `name` (space padded).
    MixName { id: u8, name: [u8; LABEL_LEN] },
    /// The radio moves to `khz` (frequency follow on the rack: hold, announce, retune).  With
    /// `pick`, `khz` is that channel-plan pick's channel and the rack keeps the pick
    /// (`Selection::to_words`); without, it is a typed frequency and the rack drops its pick
    /// unless `khz` is the pick's channel.
    Retune { radio: u8, khz: u32, pick: Option<[u32; 2]> },
    /// A whole mix layout / link mode, revision checked by the rack.
    Layout(LayoutRequest),
    /// The RF switch: radio `radio`'s own (`Some`) or the system switch (`None`), at once.
    Rf { radio: Option<u8>, on: bool },
}

/// A layout request as this module sends it: `osrf_mix_layout::Request` without definition
/// edits (the API sends none here), so a request is ~70 bytes, not ~550 (the M4's stack holds a
/// plan's worth of them).
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutRequest {
    pub radio: u8,
    pub revision: u32,
    pub layout: Layout,
    pub confirm_deactivation: bool,
}

impl LayoutRequest {
    /// The request the rack's layout queue takes.
    pub fn request(&self) -> osrf_mix_layout::Request {
        osrf_mix_layout::Request {
            definitions: Default::default(),
            radio: self.radio,
            revision: self.revision,
            layout: self.layout.clone(),
            confirm_deactivation: self.confirm_deactivation,
        }
    }
    /// `r` without its definition edits (a panel's request, in tests and the mock).
    pub fn from_request(r: &osrf_mix_layout::Request) -> Self {
        LayoutRequest {
            radio: r.radio,
            revision: r.revision,
            layout: r.layout.clone(),
            confirm_deactivation: r.confirm_deactivation,
        }
    }
}

/// What two requests have in common when the later one replaces the earlier ([`Outbox`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Settings(u8),
    Name(u8),
    Retune(u8),
    Layout(u8),
    /// A radio's RF switch, or (`None`) the system's.
    Rf(Option<u8>),
}

impl RackRequest {
    pub fn key(&self) -> Key {
        match self {
            RackRequest::MixSettings { position, .. } => Key::Settings(*position),
            RackRequest::MixName { id, .. } => Key::Name(*id),
            RackRequest::Retune { radio, .. } => Key::Retune(*radio),
            RackRequest::Layout(r) => Key::Layout(r.radio),
            RackRequest::Rf { radio, .. } => Key::Rf(*radio),
        }
    }
}

/// Requests on their way to the rack.  A newer request with the same [`Key`] replaces the
/// queued one in place (latest wins: a dragged fader is one command per transport slot, not
/// thirty), so the queue is bounded by the keys, not by the clients' message rate.
pub struct Outbox {
    q: Deque<RackRequest, OUTBOX>,
}

impl Outbox {
    pub const fn new() -> Self {
        Outbox { q: Deque::new() }
    }
    fn room_for(&self, reqs: &[RackRequest]) -> bool {
        let new = reqs
            .iter()
            .filter(|r| !self.q.iter().any(|q| q.key() == r.key()))
            .count();
        self.q.len() + new <= OUTBOX
    }
    /// Queues `r`, replacing a queued request with its key.  `false` when full.
    pub fn push(&mut self, r: RackRequest) -> bool {
        if let Some(q) = self.q.iter_mut().find(|q| q.key() == r.key()) {
            *q = r;
            return true;
        }
        self.q.push_back(r).is_ok()
    }
    pub fn pop(&mut self) -> Option<RackRequest> {
        self.q.pop_front()
    }
    /// Puts back a request the transport could not take this time.  A newer one with the
    /// same key, queued meanwhile, wins.
    pub fn retry(&mut self, r: RackRequest) {
        if self.q.iter().any(|q| q.key() == r.key()) {
            return;
        }
        let _ = self.q.push_front(r);
    }
    pub fn len(&self) -> usize {
        self.q.len()
    }
    pub fn is_empty(&self) -> bool {
        self.q.is_empty()
    }
}

impl Default for Outbox {
    fn default() -> Self {
        Self::new()
    }
}

// --- routes and sends -----------------------------------------------------------------

/// The API input id of rack channel `ch` (C5: `slot * INPUTS_PER_SLOT + channel`).
pub fn api_input(slots: &[InputSlot], ch: u8) -> Option<usize> {
    slots.iter().enumerate().find_map(|(s, sl)| {
        (ch >= sl.first && (ch as u16) < sl.first as u16 + sl.channels as u16)
            .then(|| s * INPUTS_PER_SLOT + (ch - sl.first) as usize)
    })
}

/// The rack channel of API input id `id`.
pub fn rack_channel(slots: &[InputSlot], id: usize) -> Option<u8> {
    let sl = slots.get(id / INPUTS_PER_SLOT)?;
    let k = (id % INPUTS_PER_SLOT) as u8;
    (k < sl.channels)
        .then(|| sl.first.checked_add(k))
        .flatten()
        .filter(|ch| *ch < RACK_INPUTS)
}

const OFF: Send = Send {
    gain: DB_OFF,
    pan: 0,
    mute: false,
};

/// The send matrix a rack route stands for: one channel (or the same on both sides) is one
/// send at 0 dB, centred; two channels are two sends at 0 dB, hard left and hard right.
pub fn sends_of_route(slots: &[InputSlot], left: u8, right: u8) -> [Send; MAX_INPUTS] {
    let mut sends = [OFF; MAX_INPUTS];
    let l = api_input(slots, left);
    let r = api_input(slots, right);
    let on = |pan| Send {
        gain: 0,
        pan,
        mute: false,
    };
    match (l, r) {
        (Some(a), Some(b)) if a == b => sends[a] = on(0),
        (Some(a), Some(b)) => {
            sends[a] = on(-100);
            sends[b] = on(100);
        }
        (Some(a), None) | (None, Some(a)) => sends[a] = on(0),
        (None, None) => {}
    }
    sends
}

/// Why a send matrix is not a route this rack can apply.
pub const NOT_A_ROUTE: &str = "this rack routes one input, or a pair, to a mix at 0 dB (one send centred, or two hard left and right); send levels and matrix summing are not built yet";

/// The rack route a send matrix stands for, the inverse of [`sends_of_route`].  On a mono mix
/// pan is ignored (two sends are the rack's mono sum of a pair).
pub fn route_of_sends(
    slots: &[InputSlot],
    sends: &[Send; MAX_INPUTS],
    width: Width,
) -> Result<(u8, u8), &'static str> {
    let mut on: Vec<(usize, Send), 3> = Vec::new();
    for (i, s) in sends.iter().enumerate() {
        if s.gain > DB_OFF && !s.mute && on.push((i, *s)).is_err() {
            return Err(NOT_A_ROUTE);
        }
    }
    let ch = |i: usize| rack_channel(slots, i).ok_or(NOT_A_ROUTE);
    if on.iter().any(|(_, s)| s.gain != 0) {
        return Err(NOT_A_ROUTE);
    }
    match on.as_slice() {
        [] => Ok((NO_INPUT, NO_INPUT)),
        [(i, s)] if s.pan == 0 || width == Width::Mono => Ok((ch(*i)?, ch(*i)?)),
        [(a, sa), (b, sb)] => match width {
            Width::Mono => Ok((ch(*a)?, ch(*b)?)),
            Width::Stereo if sa.pan == -100 && sb.pan == 100 => Ok((ch(*a)?, ch(*b)?)),
            Width::Stereo if sa.pan == 100 && sb.pan == -100 => Ok((ch(*b)?, ch(*a)?)),
            _ => Err(NOT_A_ROUTE),
        },
        _ => Err(NOT_A_ROUTE),
    }
}

// --- link modes -------------------------------------------------------------------------

/// The API's link-mode index ([`crate::LINK_MODES`]) of the rack's menu index.  The API's list
/// is the rack's menu (Q6), so this is the same index; `None` past its end.
pub fn api_mode(menu: u8) -> Option<u8> {
    let m = osrf_link_mode::MENU.get(menu as usize)?;
    crate::LINK_MODES
        .iter()
        .position(|a| a.id == m.id)
        .map(|i| i as u8)
}

/// The rack's menu index of the API's link-mode index.
pub fn menu_mode(api: u8) -> Option<u8> {
    let a = crate::LINK_MODES.get(api as usize)?;
    osrf_link_mode::MENU
        .iter()
        .position(|m| m.id == a.id)
        .map(|i| i as u8)
}

fn api_width(w: LayoutWidth) -> Width {
    match w {
        LayoutWidth::Mono => Width::Mono,
        LayoutWidth::Stereo => Width::Stereo,
    }
}

fn layout_width(w: Width) -> LayoutWidth {
    match w {
        Width::Mono => LayoutWidth::Mono,
        Width::Stereo => LayoutWidth::Stereo,
    }
}

// --- projection: applied snapshot -> API state ------------------------------------------

fn trimmed(name: &[u8; LABEL_LEN]) -> Option<Name> {
    let s = core::str::from_utf8(name).ok()?;
    Some(crate::name(s.trim()))
}

/// Writes what the rack applied into `st` and lists what moved; bumps `rev` when anything
/// did (C6), `topo` when the input slots changed (the list then says `reload`).  The rack's
/// applied state is the truth: nothing here is validated against the API's own rules.
pub fn project(st: &mut State, snap: &Snapshot) -> Applied {
    let mut a = Applied::default();
    let r = snap.radio as usize;
    if r >= MAX_CARRIERS {
        return a;
    }
    let car_leaf = |f| Leaf {
        node: Node::Carrier(r as u8),
        field: f,
    };
    // input slots (topology)
    for s in 0..MAX_SLOTS {
        let want = snap.slots.get(s);
        let have = &st.slots[s];
        let same = match (want, &have.module) {
            (None, None) => true,
            (Some(w), Some(m)) => {
                m.channels_in == w.channels
                    && m.name.as_str() == w.name.as_str()
                    && have.lock == w.lock
            }
            _ => false,
        };
        if !same {
            st.slots[s] = match want {
                None => Slot {
                    state: SlotState::Empty,
                    module: None,
                    lock: None,
                },
                Some(w) => {
                    let mut m = analog_module("");
                    m.kind = short("rack_input");
                    m.name = heapless::String::try_from(w.name.as_str()).unwrap_or_default();
                    m.channels_in = w.channels;
                    m.gain_range = None;
                    Slot {
                        state: SlotState::Ok,
                        module: Some(m),
                        lock: w.lock,
                    }
                }
            };
            st.topo = st.topo.wrapping_add(1);
            a.reload = true;
        }
    }
    // the carrier, and the rack's channel pick (never derived from the frequency: only a pick
    // the rack reports for the frequency it is on, in this carrier's own table)
    let car = &mut st.carriers[r];
    let pick = snap
        .pick
        .and_then(osrf_chanplan_tables::Selection::from_words)
        .filter(|s| Some(s.table_index()) == car.table_index() && s.khz() == snap.khz)
        .map(|s| (s.group_index(), s.channel_index()));
    if car.freq_khz != snap.khz || (car.group, car.channel) != pick.unzip() {
        car.freq_khz = snap.khz;
        (car.group, car.channel) = pick.unzip();
        for f in [
            Field::FreqKhz,
            Field::Group,
            Field::Channel,
            Field::ChannelLabel,
        ] {
            a.push(car_leaf(f));
        }
        for c in 0..MAX_CARRIERS {
            a.push(Leaf {
                node: Node::Carrier(c as u8),
                field: Field::Warnings,
            });
        }
    }
    if let Some(m) = api_mode(snap.mode) {
        if car.link_mode != m {
            car.link_mode = m;
            for f in [Field::LinkMode, Field::LatencyUs, Field::WmasOk] {
                a.push(car_leaf(f));
            }
        }
    }
    let mut layout: Vec<Width, MAX_MIXES_PER_CARRIER> = Vec::new();
    let mut mixes: Vec<Option<u8>, MAX_MIXES_PER_CARRIER> = Vec::new();
    let mut inactive = Entries::new();
    for e in &snap.entries {
        if e.active {
            let _ = layout.push(api_width(e.width));
            let _ = mixes.push(Some(e.id));
        } else {
            let _ = inactive.push(*e);
        }
    }
    if car.layout != layout || car.mixes != mixes {
        car.layout = layout;
        car.mixes = mixes;
        // every mix's carrier/position/width may have moved: clients refetch (as a layout
        // change through the API does)
        for f in [Field::Layout, Field::Mixes, Field::WmasOk] {
            a.push(car_leaf(f));
        }
        a.reload = true;
    }
    if car.inactive != inactive {
        car.inactive = inactive;
        a.push(car_leaf(Field::InactiveLayout));
        a.push(car_leaf(Field::InactiveMixes));
    }
    // the RF switches: the radio's own, and the system's (every carrier's state follows it)
    if car.rf_on != snap.rf_on {
        car.rf_on = snap.rf_on;
        a.push(car_leaf(Field::RfOn));
        a.push(car_leaf(Field::State));
    }
    if st.system.rf_on != snap.system_rf_on {
        st.system.rf_on = snap.system_rf_on;
        a.push(Leaf { node: Node::System, field: Field::RfOn });
        for c in 0..MAX_CARRIERS {
            a.push(Leaf { node: Node::Carrier(c as u8), field: Field::State });
        }
    }
    // the mixes
    for (m, def) in snap.definitions.iter().enumerate() {
        let Some(d) = def else { continue };
        let mix = &mut st.mixes[m];
        if let Some(n) = trimmed(&d.name) {
            if mix.name != n {
                mix.name = n;
                a.push(Leaf {
                    node: Node::Mix(m as u8),
                    field: Field::Name,
                });
            }
        }
        if mix.master_gain != d.gain {
            mix.master_gain = d.gain;
            a.push(Leaf {
                node: Node::Master(m as u8),
                field: Field::GainDb,
            });
        }
        if mix.master_mute != d.mute {
            mix.master_mute = d.mute;
            a.push(Leaf {
                node: Node::Master(m as u8),
                field: Field::Mute,
            });
        }
        let sends = sends_of_route(&snap.slots, d.left, d.right);
        if mix.sends != sends {
            a.push(Leaf {
                node: Node::Mix(m as u8),
                field: Field::Route,
            });
        }
        for (i, (have, want)) in mix.sends.iter_mut().zip(sends.iter()).enumerate() {
            let node = Node::Send(m as u8, i as u8);
            if have.gain != want.gain {
                a.push(Leaf {
                    node,
                    field: Field::GainDb,
                });
            }
            if have.pan != want.pan {
                a.push(Leaf {
                    node,
                    field: Field::Pan,
                });
            }
            if have.mute != want.mute {
                a.push(Leaf {
                    node,
                    field: Field::Mute,
                });
            }
            *have = *want;
        }
    }
    if !a.is_empty() {
        st.rev = st.rev.wrapping_add(1);
    }
    a
}

// --- planning: a client's changes -> rack requests --------------------------------------

/// Whether this rack applies `leaf` (on its radio `radio`).  Everything else a client may
/// write in the API is refused `unsupported` on this rack until it has an owner there.
pub fn owned(leaf: Leaf, radio: u8) -> bool {
    match (leaf.node, leaf.field) {
        (Node::Mix(_), Field::Name | Field::Route) => true,
        (Node::Master(_), Field::GainDb | Field::Mute) => true,
        (Node::Send(..), Field::GainDb | Field::Pan | Field::Mute) => true,
        (
            Node::Carrier(c),
            Field::FreqKhz
            | Field::Group
            | Field::Channel
            | Field::LinkMode
            | Field::Layout
            | Field::Mixes
            | Field::InactiveLayout
            | Field::InactiveMixes
            | Field::RfOn,
        ) => c == radio,
        (Node::System, Field::RfOn) => true,
        _ => false,
    }
}

/// Whether `leaf` is held by the API server itself, not by the rack: the staged air settings
/// and the show lock (`/air`, put on air by `apply`), and how clients pick inputs (a stereo
/// mix's `linked`, an input pair's `stereo`).  Committed at once and sent to every client; not
/// stored (lost at reboot, when the lock is on again).
pub fn local(leaf: Leaf) -> bool {
    matches!(
        (leaf.node, leaf.field),
        (Node::Air, Field::Lock) | (Node::AirCarrier(_), _) | (Node::Mix(_), Field::Linked) | (Node::Input(_), Field::Stereo)
    )
}

/// `(true, staged)` when every path of `changes` is a [`local`] leaf (`staged`: one of them is a
/// staged air setting), `(false, _)` when none is; a request mixing both is refused.
fn all_local(st: &State, changes: &str) -> Result<(bool, bool), Error> {
    let (mut l, mut r, mut staged) = (false, false, false);
    Reader::new(changes)
        .object::<64>(|path, rd| {
            rd.skip()?;
            match tree::parse(st, path) {
                Some(Target::Leaf(x)) if local(x) => {
                    l = true;
                    staged |= crate::air::staged_leaf(x);
                }
                _ => r = true,
            }
            Ok(())
        })
        .map_err(bad_json)?;
    if l && r {
        return Err(Error::new(
            Code::Conflict,
            None,
            "staged air settings (/air) and live settings go in separate requests",
        ));
    }
    Ok((l, staged))
}

/// FNV-1a over a leaf's JSON: what a pending request compares, without a buffer.
struct Fnv(u32);
impl fmt::Write for Fnv {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            self.0 ^= b as u32;
            self.0 = self.0.wrapping_mul(0x0100_0193);
        }
        Ok(())
    }
}
pub fn leaf_hash(st: &State, l: Leaf) -> u32 {
    let mut h = Fnv(0x811C_9DC5);
    let _ = tree::write_leaf(st, l, &mut h);
    h.0
}

/// A client's request, checked and turned into rack requests.
#[derive(Debug, Default)]
pub struct Plan {
    pub requests: Vec<RackRequest, MAX_PLAN>,
    /// The leaves the client asked to change, with the value each must show once applied.
    pub expect: Vec<(Leaf, u32), MAX_EXPECT>,
    /// The layout revision a layout request names (its refusal settles it).
    pub layout: Option<u32>,
}

fn bad_json(_: JsonError) -> Error {
    Error::new(Code::BadJson, None, "malformed JSON")
}

fn unsupported(l: Leaf, m: &'static str) -> Error {
    Error::new(Code::Unsupported, Some(l), m)
}

/// The rack's own tuning rule (`control_line::frequency_valid`): the carrier wholly inside
/// 470..608 MHz, nothing below 470.000 MHz.
pub fn rack_frequency_valid(khz: u32) -> bool {
    let half = osrf_link_mode::CARRIER_KHZ.div_ceil(2);
    khz >= 470_000 + half && khz <= 608_000 - half
}

/// Validates `changes` (a `{path: value}` object) against `st` exactly as the API does, then
/// maps it onto the rack.  `st` is not changed: it moves only when the rack publishes.  Out of
/// line: its copy of the state stays out of the callers' frames (the M4's stack).
#[inline(never)]
pub fn plan(
    st: &State,
    snap: &Snapshot,
    changes: &str,
    confirm: bool,
    if_rev: Option<u32>,
) -> Result<Plan, Error> {
    if let Some(r) = if_rev {
        if r != st.rev {
            return Err(Error::new(
                Code::RevMismatch,
                None,
                "state changed since that revision",
            ));
        }
    }
    let radio = snap.radio;
    let r = radio as usize;
    let mut txn = Txn::new(st, confirm);
    let mut asked: Vec<Leaf, 64> = Vec::new();
    let mut err: Option<Error> = None;
    Reader::new(changes)
        .object::<64>(|path, rd| {
            let v = rd.value()?;
            if err.is_none() {
                match txn.set_path(path, &v) {
                    Err(e) => err = Some(e),
                    Ok(()) => {
                        if let Some(Target::Leaf(l)) = tree::parse(&txn.st, path) {
                            if asked.push(l).is_err() {
                                err = Some(Error::new(
                                    Code::Busy,
                                    Some(l),
                                    "too many changes in one request",
                                ));
                            }
                        }
                    }
                }
            }
            Ok(())
        })
        .map_err(bad_json)?;
    if let Some(mut e) = err {
        if e.leaf.is_none() && e.code == Code::BadPath {
            e.message = "no such path";
        }
        return Err(e);
    }
    for l in &asked {
        if !owned(*l, radio) {
            let m = match (l.node, l.field) {
                (Node::System, Field::Name) | (Node::Panel, _) => "on this rack: PUT /api/v1/config/system",
                (Node::Network, _) => "on this rack: PUT /api/v1/config/network",
                _ => "this rack does not apply this setting yet",
            };
            return Err(unsupported(*l, m));
        }
    }
    apply::check(&txn.st)?;
    let next = &txn.st;
    let (a, b) = (&st.carriers[r], &next.carriers[r]);
    let layout_changed = a.link_mode != b.link_mode
        || a.layout != b.layout
        || a.mixes != b.mixes
        || a.inactive != b.inactive;
    // a mix the client wrote to is sent whole even when a value equals the applied one: an
    // earlier request for it may still be on its way, and this one must win
    let mut name_asked = [false; MAX_MIXES];
    let mut settings_asked = [false; MAX_MIXES];
    let (mut rf_asked, mut system_rf_asked) = (false, false);
    for l in &asked {
        match (l.node, l.field) {
            (Node::Carrier(_), Field::RfOn) => rf_asked = true,
            (Node::System, Field::RfOn) => system_rf_asked = true,
            (Node::Mix(m), Field::Name) => name_asked[m as usize] = true,
            (Node::Mix(m), Field::Route) | (Node::Master(m), _) | (Node::Send(m, _), _) => settings_asked[m as usize] = true,
            _ => {}
        }
    }
    let mixes_changed = name_asked.iter().chain(settings_asked.iter()).any(|x| *x);
    let mut p = Plan::default();
    if layout_changed
        && (mixes_changed || a.freq_khz != b.freq_khz || (a.group, a.channel) != (b.group, b.channel))
    {
        return Err(Error::new(
            Code::Conflict,
            Some(Leaf {
                node: Node::Carrier(radio),
                field: Field::Layout,
            }),
            "change the mix layout or link mode in a request of its own",
        ));
    }
    if layout_changed {
        let mode = menu_mode(b.link_mode).ok_or(unsupported(
            Leaf {
                node: Node::Carrier(radio),
                field: Field::LinkMode,
            },
            "this rack has no such link mode",
        ))?;
        let mut entries = Entries::new();
        for (w, m) in b.layout.iter().zip(b.mixes.iter()) {
            let Some(id) = m else {
                return Err(unsupported(
                    Leaf {
                        node: Node::Carrier(radio),
                        field: Field::Mixes,
                    },
                    "this rack keeps a mix on every position",
                ));
            };
            let _ = entries.push(LayoutMix {
                id: *id,
                width: layout_width(*w),
                active: true,
            });
        }
        for e in &b.inactive {
            if entries.push(*e).is_err() {
                return Err(Error::new(Code::Range, None, "too many mixes"));
            }
        }
        let _ = p
            .requests
            .push(RackRequest::Layout(LayoutRequest {
                radio,
                revision: snap.revision,
                layout: Layout { mode, entries },
                confirm_deactivation: confirm,
            }));
        p.layout = Some(snap.revision);
    }
    if a.freq_khz != b.freq_khz || (a.group, a.channel) != (b.group, b.channel) {
        if !rack_frequency_valid(b.freq_khz) {
            return Err(Error::new(
                Code::Range,
                Some(Leaf {
                    node: Node::Carrier(radio),
                    field: Field::FreqKhz,
                }),
                "outside this rack's tuning range (the carrier wholly inside 470-608 MHz)",
            ));
        }
        let _ = p.requests.push(RackRequest::Retune {
            radio,
            khz: b.freq_khz,
            pick: b.selection().map(|s| s.to_words()),
        });
    }
    for m in 0..MAX_MIXES {
        let y = &next.mixes[m];
        let (name_changed, settings_changed) = (name_asked[m], settings_asked[m]);
        if !name_changed && !settings_changed {
            continue;
        }
        let leaf = Leaf {
            node: Node::Mix(m as u8),
            field: Field::Name,
        };
        let Some((c, pos, width)) = next.mix_placement(m) else {
            return Err(unsupported(
                leaf,
                "this rack changes only mixes on air (edit others with edit_mixes)",
            ));
        };
        if c != r {
            return Err(unsupported(
                leaf,
                "that mix is on a carrier this rack does not have",
            ));
        }
        if name_changed {
            let name = osrf_link_mode::label::pad(y.name.as_str())
                .map_err(|e| Error::new(Code::Range, Some(leaf), e.message()))?;
            let _ = p.requests.push(RackRequest::MixName { id: m as u8, name });
        }
        if settings_changed {
            let (left, right) = route_of_sends(&snap.slots, &y.sends, width).map_err(|msg| {
                Error::new(
                    Code::Unsupported,
                    Some(Leaf {
                        node: Node::Sends(m as u8),
                        field: Field::GainDb,
                    }),
                    msg,
                )
            })?;
            let _ = p.requests.push(RackRequest::MixSettings {
                position: pos as u8,
                left,
                right,
                gain: y.master_gain,
                mute: y.master_mute,
            });
        }
    }
    // the RF switches, sent even when equal to the applied value (as a mix's settings: an
    // earlier request may still be on its way, and this one must win)
    if rf_asked {
        let _ = p.requests.push(RackRequest::Rf { radio: Some(radio), on: b.rf_on });
    }
    if system_rf_asked {
        let _ = p.requests.push(RackRequest::Rf { radio: None, on: next.system.rf_on });
    }
    for l in &asked {
        if !p.expect.iter().any(|(x, _)| x == l) {
            // a partial check past MAX_EXPECT (VISIONCB_HTTP_API.md §5)
            let _ = p.expect.push((*l, leaf_hash(next, *l)));
        }
    }
    Ok(p)
}

// --- the fan-out ------------------------------------------------------------------------

/// How one request settled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Settled<'a> {
    /// The applied state shows every value asked for: the leaves, read back from it.
    Applied(&'a Applied),
    /// The same client asked for the same values again before this one settled (a dragged
    /// fader): the later request carries the intent and settles on its own.  Encoded as
    /// `ok: true, superseded: true` so a client does not report an error.
    Superseded,
    /// Refused (by this module, the transport or the rack), or not applied by its deadline.
    Failed(&'a Error),
}

/// Where [`Sync`] delivers: every client of the network transport.  The panel is not one of
/// them (it reads the rack's snapshot itself).
pub trait Clients {
    /// To every client, the one that asked included: what the rack applied (C6, C14).
    fn changed(&mut self, st: &State, applied: &Applied, by: u32);
    /// To the one client that asked: how its request settled.
    fn settled(&mut self, st: &State, client: u32, id: Option<u32>, outcome: Settled<'_>);
}

/// The WebSocket `result` (and REST body) for a settled request: `proto::write_ok` with the
/// applied leaves, `ok: true, superseded: true`, or `proto::write_result_err`.
pub fn write_settled<W: fmt::Write>(
    st: &State,
    id: Option<u32>,
    outcome: Settled<'_>,
    w: &mut W,
) -> fmt::Result {
    match outcome {
        Settled::Applied(a) => proto::write_ok(st, id, Some(a), w),
        Settled::Superseded => {
            w.write_str("{\"op\":\"result\"")?;
            if let Some(id) = id {
                write!(w, ",\"id\":{id}")?;
            }
            write!(w, ",\"ok\":true,\"rev\":{},\"superseded\":true}}", st.rev)
        }
        Settled::Failed(e) => proto::write_result_err(id, e, w),
    }
}

struct Pending {
    client: u32,
    id: Option<u32>,
    /// A step of the running `apply` ([`Sync::apply`]): it settles the apply, not a client.
    job: bool,
    expect: Vec<(Leaf, u32), MAX_EXPECT>,
    keys: Vec<Key, MAX_PLAN>,
    layout: Option<u32>,
    deadline: u64,
}

/// How a request was taken.
#[derive(Debug, PartialEq)]
pub enum Submitted {
    /// The state already holds every value asked for: settled at once, nothing sent.
    Done(Applied),
    /// Sent towards the rack; it settles through [`Clients::settled`].
    Pending,
}

/// The network side's copy of the applied state and its pending requests.
pub struct Sync {
    /// What clients read (`GET /api/v1/state`): changed only by [`Sync::observe`].
    pub st: State,
    snap: Option<Snapshot>,
    pending: Vec<Pending, MAX_PENDING>,
    pub outbox: Outbox,
    /// How long a request may wait for the rack, ms.
    pub deadline_ms: u64,
    /// The same for a retune (the rack holds the old frequency for its follow hold, 4 s).
    pub retune_deadline_ms: u64,
    /// The running `apply`.
    job: Option<Job>,
    /// [`Sync::apply`] is taking the first steps itself: an apply that ends there (every step
    /// already on air, or refused at once) is answered by its return value, not through
    /// [`Clients::settled`] (a REST connection waits for its answer only once `apply` returns).
    job_inline: bool,
    job_end: Option<Result<Applied, Error>>,
    /// The latest time a call brought (`observe` has none of its own).
    now: u64,
}

/// An `apply` under way: its steps ([`crate::air::step`]) go to the rack one after the other.
#[derive(Clone, Copy, Debug)]
struct Job {
    client: u32,
    id: Option<u32>,
    steps: u8,
}

/// The API's error for the rack's answer to a layout request.
pub fn layout_error(e: osrf_mix_layout::Error) -> Error {
    use osrf_mix_layout::Error as E;
    match e {
        E::Stale => Error::new(
            Code::RevMismatch,
            None,
            "the rack's layout changed since that revision",
        ),
        E::Confirm(_) => Error::new(
            Code::NeedsConfirm,
            None,
            "this takes mixes off air: confirm",
        ),
        E::NoCapacity => Error::new(
            Code::Conflict,
            None,
            "layout does not fit this radio in this link mode",
        ),
        E::NoProfile => Error::new(
            Code::Conflict,
            None,
            "no link profile for this layout in this link mode",
        ),
        E::LastMix => Error::new(Code::Conflict, None, "a carrier keeps at least one mix"),
        E::Unavailable => Error::new(Code::Busy, None, "the rack is applying another layout"),
        E::Invalid | E::Unverified => {
            Error::new(Code::Conflict, None, "the rack refused this layout")
        }
    }
}

impl Sync {
    pub fn new(st: State) -> Self {
        Sync {
            st,
            snap: None,
            pending: Vec::new(),
            outbox: Outbox::new(),
            deadline_ms: 1_500,
            retune_deadline_ms: 6_000,
            job: None,
            job_inline: false,
            job_end: None,
            now: 0,
        }
    }

    /// Whether an `apply` is under way.
    pub fn applying(&self) -> bool {
        self.job.is_some()
    }

    /// The `apply` action: the staged air settings go on air, a step at a time (layout, then
    /// frequency, then on/off), and the request settles once all are applied, or with the first
    /// step's refusal (what is still staged stays staged).
    pub fn apply<C: Clients>(&mut self, client: u32, id: Option<u32>, now_ms: u64, clients: &mut C) -> Result<Submitted, Error> {
        self.now = now_ms;
        if self.snap.is_none() {
            return Err(Error::new(Code::Busy, None, "the rack has not published its state yet"));
        }
        if self.job.is_some() {
            return Err(Error::new(Code::Busy, None, "an apply is under way"));
        }
        if !crate::air::begin_apply(&mut self.st)? {
            return Ok(Submitted::Done(Applied::default()));
        }
        self.job = Some(Job { client, id, steps: 0 });
        self.job_inline = true;
        self.advance(clients);
        self.job_inline = false;
        match self.job_end.take() {
            Some(Ok(a)) => Ok(Submitted::Done(a)),
            Some(Err(e)) => Err(e),
            None => Ok(Submitted::Pending),
        }
    }

    /// The running apply ends: answered now (`settled`) or by [`Sync::apply`]'s return.
    fn end_job<C: Clients>(&mut self, job: Job, r: Result<Applied, Error>, clients: &mut C) {
        self.job = None;
        if self.job_inline {
            self.job_end = Some(r);
            return;
        }
        match &r {
            Ok(a) => clients.settled(&self.st, job.client, job.id, Settled::Applied(a)),
            Err(e) => clients.settled(&self.st, job.client, job.id, Settled::Failed(e)),
        }
    }

    /// The next step of the running `apply`, or its end.
    fn advance<C: Clients>(&mut self, clients: &mut C) {
        while let Some(mut job) = self.job {
            let mut bytes = [0u8; 1024];
            let mut buf = crate::json::BufWriter::new(&mut bytes);
            let j0 = job;
            let fail = move |e: Error, me: &mut Self, clients: &mut C| me.end_job(j0, Err(e), clients);
            match crate::air::step(&self.st, &mut buf) {
                Err(_) => return fail(Error::new(Code::Busy, None, "staged settings too long for one step"), self, clients),
                Ok(None) => {
                    let a = crate::air::end_apply(&mut self.st);
                    clients.changed(&self.st, &a, job.client);
                    return self.end_job(job, Ok(a), clients);
                }
                Ok(Some(_)) if job.steps >= crate::air::MAX_STEPS => {
                    return fail(Error::new(Code::NotApplied, None, "the rack applied something else than was staged"), self, clients)
                }
                Ok(Some(_)) => {
                    job.steps += 1;
                    self.job = Some(job);
                    let now = self.now;
                    let n = buf.len;
                    let changes = core::str::from_utf8(&bytes[..n]).unwrap_or("");
                    match self.request(job.client, None, changes, true, None, now, clients) {
                        Ok(Submitted::Pending) => {
                            if let Some(p) = self.pending.last_mut() {
                                p.job = true;
                            }
                            return;
                        }
                        // the state shows it already: the next step
                        Ok(Submitted::Done(_)) => continue,
                        Err(e) => return fail(e, self, clients),
                    }
                }
            }
        }
    }

    /// A pending request settled: a client's is answered, an `apply` step moves the apply on
    /// (or ends it with the refusal).  `true` when the apply should take its next step.
    fn settle<C: Clients>(&mut self, p: &Pending, outcome: Result<(), &Error>, clients: &mut C) -> bool {
        if !p.job {
            match outcome {
                Ok(()) => self.settle_ok(p, clients),
                Err(e) => clients.settled(&self.st, p.client, p.id, Settled::Failed(e)),
            }
            return false;
        }
        match (outcome, self.job.take()) {
            (Ok(()), Some(j)) => {
                self.job = Some(j);
                true
            }
            (Err(e), Some(j)) => {
                clients.settled(&self.st, j.client, j.id, Settled::Failed(e));
                false
            }
            (_, None) => false,
        }
    }

    /// The actions a rack runs (API.md §2.4), by name: the air settings' `apply` (with
    /// `confirm`), `discard` and `undo`.  The rest answer `unsupported`, as `/features` says.
    pub fn action<C: Clients>(&mut self, client: u32, id: Option<u32>, name: &str, confirm: bool, now_ms: u64, clients: &mut C) -> Result<Submitted, Error> {
        let no = |m| Err(Error::new(Code::Unsupported, None, m));
        match name {
            "apply" if !confirm => Err(Error::new(Code::NeedsConfirm, None, "apply interrupts audio; resend with confirm")),
            "apply" => self.apply(client, id, now_ms, clients),
            "discard" => self.local_action(client, false, clients).map(Submitted::Done),
            "undo" => self.local_action(client, true, clients).map(Submitted::Done),
            "pair" => no("pairing is not on this rack (/features/pairing)"),
            "preset_store" | "preset_recall" | "preset_delete" => no("presets are not on this rack yet (/features/presets)"),
            _ => no("this rack does not run that action"),
        }
    }

    /// `discard` and `undo`: the staged settings only, at once, to every client.
    pub fn local_action<C: Clients>(&mut self, client: u32, undo: bool, clients: &mut C) -> Result<Applied, Error> {
        if self.job.is_some() {
            return Err(Error::new(Code::Busy, None, "an apply is under way"));
        }
        let a = if undo { crate::air::undo(&mut self.st)? } else { crate::air::discard(&mut self.st) };
        if !a.is_empty() {
            clients.changed(&self.st, &a, client);
        }
        Ok(a)
    }

    /// Whether the rack has published its state (requests are refused `busy` before).
    pub fn ready(&self) -> bool {
        self.snap.is_some()
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snap.as_ref()
    }

    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// A client's `changes` (PATCH body, WebSocket `patch`).  Nothing a client reads changes
    /// until the rack publishes the result.  An older pending request of the same client for
    /// the same leaves settles [`Settled::Superseded`] here.
    #[allow(clippy::too_many_arguments)]
    pub fn request<C: Clients>(
        &mut self,
        client: u32,
        id: Option<u32>,
        changes: &str,
        confirm: bool,
        if_rev: Option<u32>,
        now_ms: u64,
        clients: &mut C,
    ) -> Result<Submitted, Error> {
        self.now = self.now.max(now_ms);
        let (local, staged) = all_local(&self.st, changes)?;
        if local {
            if self.job.is_some() && staged {
                return Err(Error::new(Code::Busy, None, "an apply is under way"));
            }
            let a = proto::apply_changes(&mut self.st, changes, confirm, if_rev)?;
            if !a.is_empty() {
                clients.changed(&self.st, &a, client);
            }
            return Ok(Submitted::Done(a));
        }
        let snap = self.snap.as_ref().ok_or(Error::new(
            Code::Busy,
            None,
            "the rack has not published its state yet",
        ))?;
        let plan = plan(&self.st, snap, changes, confirm, if_rev)?;
        if plan.requests.is_empty() {
            return Ok(Submitted::Done(Applied::default()));
        }
        let same = |p: &Pending| {
            p.client == client
                && p.expect.len() == plan.expect.len()
                && p.expect
                    .iter()
                    .all(|(l, _)| plan.expect.iter().any(|(x, _)| x == l))
        };
        if let Some(k) = self.pending.iter().position(same) {
            let old = self.pending.swap_remove(k);
            clients.settled(&self.st, old.client, old.id, Settled::Superseded);
        }
        if self.pending.is_full() || !self.outbox.room_for(&plan.requests) {
            return Err(Error::new(
                Code::Busy,
                None,
                "too many requests in flight; retry",
            ));
        }
        let retune = plan
            .requests
            .iter()
            .any(|r| matches!(r, RackRequest::Retune { .. } | RackRequest::Layout(_)));
        let mut keys = Vec::new();
        for r in plan.requests {
            let _ = keys.push(r.key());
            self.outbox.push(r);
        }
        let _ = self.pending.push(Pending {
            client,
            id,
            job: false,
            expect: plan.expect,
            keys,
            layout: plan.layout,
            deadline: now_ms
                + if retune {
                    self.retune_deadline_ms
                } else {
                    self.deadline_ms
                },
        });
        Ok(Submitted::Pending)
    }

    /// One `set` (PUT, WebSocket `set`): `value` is the raw JSON.
    #[allow(clippy::too_many_arguments)]
    pub fn request_one<C: Clients>(
        &mut self,
        client: u32,
        id: Option<u32>,
        path: &str,
        value: &str,
        confirm: bool,
        now_ms: u64,
        clients: &mut C,
    ) -> Result<Submitted, Error> {
        let mut s: heapless::String<512> = heapless::String::new();
        let ok = (|| {
            s.push('{').ok()?;
            crate::json::write_str(&mut s, path).ok()?;
            s.push(':').ok()?;
            s.push_str(value).ok()?;
            s.push('}').ok()
        })();
        if ok.is_none() {
            return Err(Error::new(Code::BadJson, None, "value too long"));
        }
        self.request(client, id, &s, confirm, None, now_ms, clients)
    }

    fn matched(&self, p: &Pending) -> bool {
        p.expect.iter().all(|(l, h)| leaf_hash(&self.st, *l) == *h)
    }

    fn settle_ok<C: Clients>(&self, p: &Pending, clients: &mut C) {
        let mut a = Applied::default();
        for (l, _) in &p.expect {
            a.push(*l);
        }
        clients.settled(&self.st, p.client, p.id, Settled::Applied(&a));
    }

    /// The rack published: project it, tell every client what moved, settle what it answers.
    pub fn observe<C: Clients>(&mut self, snap: Snapshot, clients: &mut C) {
        let applied = project(&mut self.st, &snap);
        let refused = snap.layout_result;
        self.snap = Some(snap);
        // settle in arrival order; the first request the change satisfies is its author
        let mut done: Vec<(usize, Option<Error>), MAX_PENDING> = Vec::new();
        for (k, p) in self.pending.iter().enumerate() {
            if let (Some(rev), Some((r, e))) = (p.layout, refused) {
                if rev == r {
                    let _ = done.push((k, Some(layout_error(e))));
                    continue;
                }
            }
            if self.matched(p) {
                let _ = done.push((k, None));
            }
        }
        if !applied.is_empty() {
            let by = done
                .iter()
                .find(|(_, e)| e.is_none())
                .map_or(RACK, |(k, _)| self.pending[*k].client);
            clients.changed(&self.st, &applied, by);
        }
        // highest index first (they were found in order), so the indices stay valid
        let mut next = false;
        for (k, e) in done.iter().rev() {
            let p = self.pending.swap_remove(*k);
            next |= self.settle(&p, e.as_ref().map_or(Ok(()), Err), clients);
        }
        if next {
            self.advance(clients);
        }
    }

    /// Settles requests past their deadline: `ok` if the applied state shows them after all,
    /// else `not_applied` (refused by the rack, or overtaken by a later change).
    pub fn tick<C: Clients>(&mut self, now_ms: u64, clients: &mut C) {
        self.now = self.now.max(now_ms);
        let mut k = 0;
        let mut next = false;
        while k < self.pending.len() {
            if self.pending[k].deadline > now_ms {
                k += 1;
                continue;
            }
            let p = self.pending.swap_remove(k);
            if self.matched(&p) {
                next |= self.settle(&p, Ok(()), clients);
            } else {
                let e = Error::new(
                    Code::NotApplied,
                    p.expect.first().map(|(l, _)| *l),
                    "the rack did not apply this: refused, or overtaken by a later change",
                );
                next |= self.settle(&p, Err(&e), clients);
            }
        }
        if next {
            self.advance(clients);
        }
    }

    /// The next request for the transport.
    pub fn next_request(&mut self) -> Option<RackRequest> {
        self.outbox.pop()
    }

    /// The transport could not take `r` now (its queue towards the rack is full): try again
    /// on the next pass.
    pub fn retry(&mut self, r: RackRequest) {
        self.outbox.retry(r);
    }

    /// The transport refused `r` outright (the rack side's own check before queueing, e.g.
    /// a layout already being applied): settles every pending request that sent it.
    pub fn refused<C: Clients>(&mut self, r: &RackRequest, e: &Error, clients: &mut C) {
        let key = r.key();
        let mut k = 0;
        while k < self.pending.len() {
            if self.pending[k].keys.contains(&key) {
                let p = self.pending.swap_remove(k);
                self.settle(&p, Err(e), clients);
            } else {
                k += 1;
            }
        }
    }

    /// A client went away: its pending requests still go to the rack, but settle silently.
    pub fn forget_client(&mut self, client: u32) {
        for p in self.pending.iter_mut() {
            if p.client == client {
                p.id = None;
            }
        }
        if let Some(j) = self.job.as_mut().filter(|j| j.client == client) {
            j.id = None;
        }
    }
}

/// End to end on the bench (2026-10-25): analog loop through a Scarlett, VisionSOM rack to a
/// Teensy pack, radio TX ring at 12 words (2c04638f), rate matcher on: the mean of two runs of 20
/// chirps (each run's sd 0.05-0.12 ms).  Re-measure and replace an entry when the firmware changes
/// what it depends on.
pub const VISIONCB_MEASURED: &[crate::MeasuredLatency] = &[
    crate::MeasuredLatency { mode: "standard", us: 2754, note: "2026-10-26, one clock, VisionSOM rack + Teensy pack, after 5 min in the mode" },
    crate::MeasuredLatency { mode: "direct", us: 2220, note: "2026-10-26, one clock, VisionSOM rack + Teensy pack, after 5 min in the mode" },
    crate::MeasuredLatency { mode: "high_quality", us: 2793, note: "2026-10-26, one clock, VisionSOM rack + Teensy pack, after 5 min in the mode" },
    crate::MeasuredLatency { mode: "max_quality", us: 2752, note: "2026-10-26, one clock, VisionSOM rack + Teensy pack, after 5 min in the mode" },
    crate::MeasuredLatency { mode: "low_latency", us: 2579, note: "2026-10-26, one clock, VisionSOM rack + Teensy pack, after 5 min in the mode" },
    crate::MeasuredLatency { mode: "range", us: 3109, note: "2026-10-26, one clock, VisionSOM rack + Teensy pack, after 5 min in the mode" },
    crate::MeasuredLatency { mode: "clear", us: 2757, note: "2026-10-26, one clock, VisionSOM rack + Teensy pack, after 5 min in the mode" },
];

/// The API state a one-radio rack starts from before its first snapshot: carrier `radio`
/// has the launch Si4463, the other carrier has no radio and no mixes.
pub fn rack_state(radio: u8) -> State {
    let mut st = State::new();
    // what the VisionCB IEM rack has (the radios follow from the carriers): no pairing, pack
    // status or cue yet; the M7 applies carrier on/off (the RF switch, and the system's) but not
    // RF power from the API; meters are the inputs' peaks.  Scan and presets come with their
    // rack sides.
    st.features = Features {
        pairing: false,
        packs: false,
        scan: false,
        presets: false,
        cue: false,
        tx_power: false,
        rf_switch: true,
        mix_meters: false,
    };
    // input pairs (1/2, 3/4 of a slot) linked: a linked stereo mix takes a pair the right way
    // round from a click on either input (the rack UI's matrix); held by the API server
    for (i, x) in st.inputs.iter_mut().enumerate() {
        x.stereo = i % 2 == 0;
    }
    st.measured = VISIONCB_MEASURED;
    for (c, car) in st.carriers.iter_mut().enumerate() {
        if c == radio as usize {
            car.radio = Some(si4463_radio());
        } else {
            car.radio = None;
            car.rf_on = false;
            for m in car.mixes.iter_mut() {
                *m = None;
            }
        }
    }
    st
}

pub mod sim {
    //! A host stand-in for the rack's M7: it applies [`RackRequest`]s with the checks the M7
    //! makes (`control_line`, `apply_mix`, `layout::validate`; approximated, not the M7's code)
    //! and publishes [`Snapshot`]s.  Used by the tests below, the IPC wire test and the mock's
    //! `--rack-sim` mode.  It applies at once: the real rack applies a retune after its follow
    //! hold and publishes about ten times a second.
    use super::*;

    pub struct SimRack {
        pub snap: Snapshot,
        /// Test hook: refuse every request.
        pub refuse: bool,
        pub applied: u32,
        pub refused: u32,
    }

    fn pad(s: &str) -> [u8; LABEL_LEN] {
        osrf_link_mode::label::pad(s).unwrap_or([b' '; LABEL_LEN])
    }

    impl SimRack {
        /// The VisionCB bench rack: one Si4463 at 471.552 MHz in `standard`, two stereo mixes
        /// (ids 0 and 1) on the Studio ADC's two channels, the other definitions silent.
        pub fn launch() -> Self {
            let mut entries = Entries::new();
            for id in 0..2 {
                let _ = entries.push(LayoutMix {
                    id,
                    width: LayoutWidth::Stereo,
                    active: true,
                });
            }
            let definitions = core::array::from_fn(|m| {
                let mut n: heapless::String<8> = heapless::String::new();
                let _ = fmt::Write::write_fmt(&mut n, format_args!("Mix {}", m + 1));
                let (left, right) = if m < 2 { (0, 1) } else { (NO_INPUT, NO_INPUT) };
                Some(MixDef {
                    name: pad(&n),
                    left,
                    right,
                    gain: 0,
                    mute: false,
                })
            });
            let mut slots = Vec::new();
            let _ = slots.push(InputSlot {
                name: short("ADC"),
                first: 0,
                channels: 2,
                lock: Some(true),
            });
            SimRack {
                snap: Snapshot {
                    radio: 0,
                    khz: 471_552,
                    mode: 0,
                    revision: 1,
                    entries,
                    definitions,
                    slots,
                    layout_result: None,
                    pick: None,
                    rf_on: true,
                    system_rf_on: true,
                },
                refuse: false,
                applied: 0,
                refused: 0,
            }
        }

        pub fn snapshot(&self) -> Snapshot {
            self.snap.clone()
        }

        /// Applies `r` as the M7 would, or refuses it (counted, nothing changes).
        pub fn apply(&mut self, r: &RackRequest) -> bool {
            let ok = !self.refuse && self.try_apply(r);
            if ok {
                self.applied += 1;
            } else {
                self.refused += 1;
            }
            ok
        }

        fn try_apply(&mut self, r: &RackRequest) -> bool {
            let s = &mut self.snap;
            match r {
                RackRequest::MixSettings {
                    position,
                    left,
                    right,
                    gain,
                    mute,
                } => {
                    let Some(id) = s
                        .entries
                        .iter()
                        .filter(|m| m.active)
                        .nth(*position as usize)
                        .map(|m| m.id)
                    else {
                        return false;
                    };
                    let settings = osrf_mix_layout::Settings {
                        left: *left,
                        right: *right,
                        gain: *gain,
                        mute: *mute,
                    };
                    if !settings.valid() {
                        return false;
                    }
                    let Some(Some(d)) = s.definitions.get_mut(id as usize) else {
                        return false;
                    };
                    d.left = *left;
                    d.right = *right;
                    d.gain = *gain;
                    d.mute = *mute;
                    true
                }
                RackRequest::MixName { id, name } => {
                    if s.position(*id).is_none() {
                        return false;
                    }
                    let Ok(text) = core::str::from_utf8(name) else {
                        return false;
                    };
                    let Ok(text) = osrf_link_mode::label::check(text) else {
                        return false;
                    };
                    let Ok(name) = osrf_link_mode::label::pad(text) else {
                        return false;
                    };
                    let Some(Some(d)) = s.definitions.get_mut(*id as usize) else {
                        return false;
                    };
                    d.name = name;
                    true
                }
                RackRequest::Retune { radio, khz, pick } => {
                    if *radio != s.radio || !rack_frequency_valid(*khz) {
                        return false;
                    }
                    // the M7's rule: a pick is kept with its channel; a typed frequency drops
                    // the pick unless it is the pick's channel
                    match pick {
                        Some(w) if w[1] != *khz => return false,
                        Some(w) => s.pick = Some(*w),
                        None if s.pick.is_some_and(|w| w[1] == *khz) => {}
                        None => s.pick = None,
                    }
                    s.khz = *khz;
                    true
                }
                // the M7's `layout::Shared::queue` takes an unchanged layout as done
                RackRequest::Layout(q)
                    if q.layout == s.entries_layout() && q.revision == s.revision =>
                {
                    true
                }
                RackRequest::Rf { radio: Some(r), on } => {
                    if *r != s.radio {
                        return false;
                    }
                    s.rf_on = *on;
                    true
                }
                RackRequest::Rf { radio: None, on } => {
                    s.system_rf_on = *on;
                    true
                }
                RackRequest::Layout(q) => match Self::check_layout(s, q) {
                    Ok(()) => {
                        s.entries = q.layout.entries.clone();
                        s.mode = q.layout.mode;
                        s.revision = s.revision.wrapping_add(1);
                        s.layout_result = None;
                        true
                    }
                    Err(e) => {
                        s.layout_result = Some((q.revision, e));
                        false
                    }
                },
            }
        }

        fn check_layout(
            s: &Snapshot,
            q: &LayoutRequest,
        ) -> Result<(), osrf_mix_layout::Error> {
            use osrf_mix_layout::Error as E;
            if q.revision != s.revision {
                return Err(E::Stale);
            }
            if q.radio != s.radio || q.layout.clone().canonical() != q.layout {
                return Err(E::Invalid);
            }
            q.layout.validate()?;
            let mode = osrf_link_mode::MENU
                .get(q.layout.mode as usize)
                .ok_or(E::Invalid)?;
            let widths: Vec<Width, MAX_MIXES_PER_CARRIER> = q
                .layout
                .entries
                .iter()
                .filter(|m| m.active)
                .map(|m| api_width(m.width))
                .collect();
            if osrf_link_mode::profiles::find(mode, &widths).is_none() {
                return Err(E::NoProfile);
            }
            if !osrf_link_mode::layouts::valid(
                mode,
                &widths,
                &osrf_link_mode::radio::SI4463_DUAL_1M,
            ) {
                return Err(E::NoCapacity);
            }
            if q.layout.mode != s.mode && !q.confirm_deactivation {
                let n = s
                    .entries
                    .iter()
                    .filter(|old| {
                        old.active && !q.layout.entries.iter().any(|m| m.id == old.id && m.active)
                    })
                    .count();
                if n > 0 {
                    return Err(E::Confirm(n as u8));
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sim::SimRack;
    use super::*;
    extern crate std;
    use std::string::String as S;
    use std::vec::Vec as V;

    /// Records what each client receives, the way a WebSocket client would see it.
    #[derive(Default)]
    struct Log {
        /// (by, rev, the `changed` message's changes as JSON)
        changed: V<(u32, u32, S)>,
        /// (client, id, ok, code)
        settled: V<(u32, Option<u32>, bool, &'static str)>,
    }
    impl Clients for Log {
        fn changed(&mut self, st: &State, applied: &Applied, by: u32) {
            let mut s = S::new();
            proto::write_changes(st, applied, &mut s).unwrap();
            self.changed.push((by, st.rev, s));
        }
        fn settled(&mut self, _: &State, client: u32, id: Option<u32>, outcome: Settled<'_>) {
            match outcome {
                Settled::Applied(_) => self.settled.push((client, id, true, "")),
                Settled::Superseded => self.settled.push((client, id, true, "superseded")),
                Settled::Failed(e) => self.settled.push((client, id, false, e.code.as_str())),
            }
        }
    }

    /// Every connected client keeps a copy of the state the way the web UI does: a full GET
    /// at connect, then each `changed` broadcast applied.  A copy here is a clone of the
    /// network side's state after each broadcast, which is what applying the broadcast
    /// yields; `same_view` checks the values the test cares about.
    fn value(st: &State, path: &str) -> S {
        let mut s = S::new();
        match tree::parse(st, path).unwrap() {
            Target::Leaf(l) => tree::write_leaf(st, l, &mut s).unwrap(),
            Target::Node(n) => tree::write_node(st, n, &mut s).unwrap(),
        }
        s
    }

    struct Bench {
        rack: SimRack,
        sync: Sync,
        log: Log,
        now: u64,
    }

    impl Bench {
        fn new() -> Self {
            let rack = SimRack::launch();
            let mut b = Bench {
                sync: Sync::new(rack_state(0)),
                rack,
                log: Log::default(),
                now: 0,
            };
            b.publish();
            b.log = Log::default();
            b
        }
        /// The M7 publishes (about ten times a second on the rack).
        fn publish(&mut self) {
            self.now += 100;
            let snap = self.rack.snapshot();
            self.sync.observe(snap, &mut self.log);
            self.sync.tick(self.now, &mut self.log);
        }
        /// The transport forwards everything queued; the M7 applies it.
        fn forward(&mut self) {
            while let Some(r) = self.sync.next_request() {
                self.rack.apply(&r);
            }
        }
        /// What the panel shows: the rack's own snapshot (the M4 mirrors exactly this).
        fn panel(&self) -> &Snapshot {
            &self.rack.snap
        }
    }

    #[test]
    fn route_and_sends_round_trip() {
        let rack = SimRack::launch();
        let slots = &rack.snap.slots;
        for (l, r) in [(0, 1), (1, 0), (0, 0), (1, 1), (NO_INPUT, NO_INPUT)] {
            let sends = sends_of_route(slots, l, r);
            assert_eq!(
                route_of_sends(slots, &sends, Width::Stereo),
                Ok((l, r)),
                "{l} {r}"
            );
        }
        // a mono mix: pan is ignored, two sends are the rack's sum of the pair
        let mut sends = sends_of_route(slots, 0, 1);
        sends[0].pan = 30;
        assert_eq!(route_of_sends(slots, &sends, Width::Mono), Ok((0, 1)));
        // a send level the rack cannot apply
        let mut sends = sends_of_route(slots, 0, 0);
        sends[0].gain = -60;
        assert_eq!(
            route_of_sends(slots, &sends, Width::Stereo),
            Err(NOT_A_ROUTE)
        );
        // an input id with no rack channel behind it (slot B is empty)
        let mut sends = [OFF; MAX_INPUTS];
        sends[INPUTS_PER_SLOT].gain = 0;
        assert_eq!(
            route_of_sends(slots, &sends, Width::Stereo),
            Err(NOT_A_ROUTE)
        );
    }

    #[test]
    fn first_snapshot_fills_the_state() {
        let b = Bench::new();
        assert!(b.sync.ready());
        let st = &b.sync.st;
        assert_eq!(st.carriers[0].freq_khz, 471_552);
        assert_eq!(st.carriers[0].mixes.as_slice(), &[Some(0), Some(1)]);
        assert_eq!(st.mixes[0].name.as_str(), "Mix 1");
        assert_eq!(st.mixes[0].sends[0].pan, -100);
        assert_eq!(st.mixes[0].sends[1].pan, 100);
        assert!(st.input_present(0) && st.input_present(1) && !st.input_present(2));
        assert!(st.carriers[1].radio.is_none());
        apply::check(st).unwrap();
    }

    /// C14, panel → network: a change made on the panel (applied by the rack, no network
    /// request involved) reaches every network client, `by` the rack.
    #[test]
    fn panel_change_reaches_every_network_client() {
        let mut b = Bench::new();
        let rev = b.sync.st.rev;
        // the panel's level edit: the M4 forwards it, the M7 applies it
        assert!(b.rack.apply(&RackRequest::MixSettings {
            position: 1,
            left: 0,
            right: 1,
            gain: -120,
            mute: true,
        }));
        b.publish();
        assert_eq!(b.log.changed.len(), 1, "one broadcast to all clients");
        let (by, r, changes) = &b.log.changed[0];
        assert_eq!(*by, RACK);
        assert_eq!(*r, rev + 1);
        assert!(
            changes.contains(r#""/mixes/1/master/gain_db":-12"#),
            "{changes}"
        );
        assert!(
            changes.contains(r#""/mixes/1/master/mute":true"#),
            "{changes}"
        );
        assert!(b.log.settled.is_empty());
        assert_eq!(value(&b.sync.st, "/mixes/1/master/gain_db"), "-12.0");
    }

    /// C14, network → everyone: an HTTP/WebSocket change is invisible until the rack applies
    /// it; then every client (the sender too) gets one `changed`, the sender its result, and
    /// the panel shows the same value.
    #[test]
    fn network_change_reaches_every_client_and_the_panel_once_applied() {
        let mut b = Bench::new();
        let rev = b.sync.st.rev;
        let r = b
            .sync
            .request(
                7,
                Some(1),
                r#"{"/mixes/0/master/gain_db":-6,"/mixes/0/name":"Vox"}"#,
                false,
                None,
                b.now,
                &mut b.log,
            )
            .unwrap();
        assert_eq!(r, Submitted::Pending);
        // not applied yet: nobody sees it, GET still answers the applied value
        assert_eq!(b.sync.st.rev, rev);
        assert_eq!(value(&b.sync.st, "/mixes/0/master/gain_db"), "0.0");
        assert!(b.log.changed.is_empty());
        b.forward();
        b.publish();
        assert_eq!(b.log.changed.len(), 1);
        let (by, _, changes) = &b.log.changed[0];
        assert_eq!(*by, 7);
        assert!(
            changes.contains(r#""/mixes/0/master/gain_db":-6"#),
            "{changes}"
        );
        assert!(changes.contains(r#""/mixes/0/name":"Vox""#), "{changes}");
        assert_eq!(b.log.settled, [(7, Some(1), true, "")]);
        // the panel (the rack's own state) shows it
        let d = b.panel().definitions[0].unwrap();
        assert_eq!(d.gain, -60);
        assert_eq!(&d.name, b"Vox     ");
    }

    /// Two network clients and the panel edit the same fader; whatever the rack applied last
    /// is what every client and the panel end on, and the overtaken request says so.
    #[test]
    fn last_applied_wins_and_everyone_agrees() {
        let mut b = Bench::new();
        b.sync
            .request(
                1,
                Some(10),
                r#"{"/mixes/0/master/gain_db":-3}"#,
                false,
                None,
                b.now,
                &mut b.log,
            )
            .unwrap();
        b.sync
            .request(
                2,
                Some(20),
                r#"{"/mixes/0/master/gain_db":-9}"#,
                false,
                None,
                b.now,
                &mut b.log,
            )
            .unwrap();
        // coalesced: one command for the position, the later value
        assert_eq!(b.sync.outbox.len(), 1);
        b.forward();
        // the panel moves the same fader before the rack publishes
        b.rack.apply(&RackRequest::MixSettings {
            position: 0,
            left: 0,
            right: 1,
            gain: -150,
            mute: false,
        });
        b.publish();
        assert_eq!(value(&b.sync.st, "/mixes/0/master/gain_db"), "-15.0");
        assert_eq!(b.panel().definitions[0].unwrap().gain, -150);
        assert_eq!(b.log.changed.last().unwrap().0, RACK);
        // both requests time out as not applied, with the applied value in everyone's view
        for _ in 0..20 {
            b.publish();
        }
        let mut s = b.log.settled.clone();
        s.sort();
        assert_eq!(
            s,
            [
                (1, Some(10), false, "not_applied"),
                (2, Some(20), false, "not_applied")
            ]
        );
    }

    #[test]
    fn rack_refusal_reaches_only_the_requester() {
        let mut b = Bench::new();
        b.rack.refuse = true;
        b.sync
            .request(
                3,
                Some(5),
                r#"{"/carriers/0/freq_khz":500000}"#,
                true,
                None,
                b.now,
                &mut b.log,
            )
            .unwrap();
        b.forward();
        for _ in 0..70 {
            b.publish();
        }
        assert!(
            b.log.changed.is_empty(),
            "nothing applied, nothing broadcast"
        );
        assert_eq!(b.log.settled, [(3, Some(5), false, "not_applied")]);
        assert_eq!(b.sync.st.carriers[0].freq_khz, 471_552);
    }

    #[test]
    fn retune_needs_confirm_and_stays_above_470() {
        let mut b = Bench::new();
        let e = b
            .sync
            .request(
                3,
                None,
                r#"{"/carriers/0/freq_khz":500000}"#,
                false,
                None,
                b.now,
                &mut b.log,
            )
            .unwrap_err();
        assert_eq!(e.code, Code::NeedsConfirm);
        let e = b
            .sync
            .request(
                3,
                None,
                r#"{"/carriers/0/freq_khz":470200}"#,
                true,
                None,
                b.now,
                &mut b.log,
            )
            .unwrap_err();
        assert_eq!(e.code, Code::Range);
        b.sync
            .request(
                3,
                None,
                r#"{"/carriers/0/freq_khz":500000}"#,
                true,
                None,
                b.now,
                &mut b.log,
            )
            .unwrap();
        b.forward();
        b.publish();
        assert_eq!(b.sync.st.carriers[0].freq_khz, 500_000);
        assert_eq!(b.panel().khz, 500_000);
    }

    #[test]
    fn a_channel_pick_goes_to_the_rack_and_comes_back_from_it() {
        let mut b = Bench::new();
        // this build's tables (teensy_bench, us_part15 si4463_dual_gapless): G1 ch 2 is 475.250
        b.sync
            .request(
                3,
                None,
                r#"{"/carriers/0/group":"G1","/carriers/0/channel":1}"#,
                true,
                None,
                b.now,
                &mut b.log,
            )
            .unwrap();
        // not applied until the rack says so
        assert_eq!(b.sync.st.carriers[0].group, None);
        b.forward();
        b.publish();
        assert_eq!(b.panel().khz, 475_250);
        let words = b.panel().pick.unwrap();
        assert_eq!(words[1], 475_250);
        let car = &b.sync.st.carriers[0];
        assert_eq!((car.freq_khz, car.group, car.channel), (475_250, Some(0), Some(1)));
        assert_eq!(value(&b.sync.st, "/carriers/0/channel_label"), r#""G1 ch2""#);
        // a typed frequency at 1 kHz resolution: the rack drops the pick (Custom)
        b.sync
            .request(3, None, r#"{"/carriers/0/freq_khz":500001}"#, true, None, b.now, &mut b.log)
            .unwrap();
        b.forward();
        b.publish();
        assert_eq!(b.panel().khz, 500_001);
        assert_eq!(b.panel().pick, None);
        let car = &b.sync.st.carriers[0];
        assert_eq!((car.freq_khz, car.group, car.channel), (500_001, None, None));
        // a pick the rack reports for another frequency is not shown; neither is a frequency
        // that is a channel but carries no pick
        b.rack.snap.khz = 495_400;
        b.rack.snap.pick = Some(words);
        b.publish();
        let car = &b.sync.st.carriers[0];
        assert_eq!((car.freq_khz, car.group, car.channel), (495_400, None, None));
        b.rack.snap.pick = None;
        b.publish();
        assert_eq!(b.sync.st.carriers[0].group, None);
        // a pick at the frequency the radio is already on: sent with the pick, no other change
        b.sync
            .request(3, None, r#"{"/carriers/0/group":"G1","/carriers/0/channel":2}"#, true, None, b.now, &mut b.log)
            .unwrap();
        let r = b.sync.next_request().unwrap();
        match &r {
            RackRequest::Retune { khz, pick: Some(w), .. } => assert_eq!((*khz, w[1]), (495_400, 495_400)),
            other => panic!("{other:?}"),
        }
        b.rack.apply(&r);
        b.publish();
        assert_eq!(b.sync.st.carriers[0].channel, Some(2));
        assert_eq!(b.panel().khz, 495_400);
    }

    #[test]
    fn paths_the_rack_does_not_apply_are_refused() {
        let mut b = Bench::new();
        for (changes, code) in [
            (r#"{"/mixes/0/color":3}"#, Code::Unsupported),
            (r#"{"/system/name":"Rack"}"#, Code::Unsupported),
            (r#"{"/carriers/0/tx_power_mw":10}"#, Code::Unsupported),
            (r#"{"/mixes/0/sends/0/gain_db":-6}"#, Code::Unsupported),
            (r#"{"/mixes/5/master/gain_db":-6}"#, Code::Unsupported),
            (r#"{"/system/uptime_s":3}"#, Code::ReadOnly),
            (r#"{"/nope":3}"#, Code::BadPath),
            (r#"{"/mixes/0/name":"a_b"}"#, Code::Range),
        ] {
            let e = b
                .sync
                .request(1, None, changes, true, None, b.now, &mut b.log)
                .unwrap_err();
            assert_eq!(e.code, code, "{changes}");
        }
        assert!(b.sync.outbox.is_empty());
        assert_eq!(b.sync.pending(), 0);
    }

    #[test]
    fn quick_source_is_a_route() {
        let mut b = Bench::new();
        // the web UI's quick source: input 1 at 0 dB centred, the rest off
        b.sync
            .request(
                1,
                None,
                r#"{"/mixes/1/sends/0/gain_db":-90,"/mixes/1/sends/1/gain_db":0,"/mixes/1/sends/1/pan":0}"#,
                false,
                None,
                b.now,
                &mut b.log,
            )
            .unwrap();
        b.forward();
        b.publish();
        let d = b.panel().definitions[1].unwrap();
        assert_eq!((d.left, d.right), (1, 1));
        assert_eq!(b.log.settled, [(1, None, true, "")]);
    }

    #[test]
    fn layout_change_is_revision_checked_by_the_rack() {
        let mut b = Bench::new();
        // two stereo -> stereo + mono (mix 2 joins); a layout change alone
        let e = b
            .sync
            .request(
                1,
                None,
                r#"{"/carriers/0/layout":["stereo","mono"],"/carriers/0/mixes":[0,2],"/mixes/0/master/gain_db":-1}"#,
                true,
                None,
                b.now,
                &mut b.log,
            )
            .unwrap_err();
        assert_eq!(e.code, Code::Conflict);
        b.sync
            .request(
                1,
                Some(4),
                r#"{"/carriers/0/layout":["stereo","mono"],"/carriers/0/mixes":[0,2]}"#,
                true,
                None,
                b.now,
                &mut b.log,
            )
            .unwrap();
        let Some(RackRequest::Layout(q)) = b.sync.next_request() else {
            panic!()
        };
        assert_eq!(q.revision, 1);
        // the panel changed the layout first: the rack refuses the stale request
        let mut panel = q.clone();
        panel.layout.entries.truncate(1);
        assert!(b.rack.apply(&RackRequest::Layout(panel)));
        assert!(!b.rack.apply(&RackRequest::Layout(q)));
        b.publish();
        assert_eq!(b.log.settled, [(1, Some(4), false, "rev_mismatch")]);
        assert_eq!(b.sync.st.carriers[0].mixes.as_slice(), &[Some(0)]);
        assert!(b.log.changed[0].2.contains("/carriers/0/layout"));
    }

    #[test]
    fn nothing_to_do_settles_at_once_and_unready_is_busy() {
        let mut b = Bench::new();
        let r = b
            .sync
            .request(
                1,
                None,
                r#"{"/carriers/0/layout":["stereo","stereo"]}"#,
                true,
                None,
                b.now,
                &mut b.log,
            )
            .unwrap();
        assert_eq!(r, Submitted::Done(Applied::default()));
        let mut s = Sync::new(rack_state(0));
        let e = s
            .request(
                1,
                None,
                r#"{"/mixes/0/master/gain_db":-1}"#,
                false,
                None,
                0,
                &mut Log::default(),
            )
            .unwrap_err();
        assert_eq!(e.code, Code::Busy);
    }

    #[test]
    fn a_dragged_fader_is_one_command_per_transport_slot() {
        let mut b = Bench::new();
        for k in 0..30 {
            let v = std::format!("{}", -(k as i32));
            b.sync
                .request_one(
                    1,
                    Some(k),
                    "/mixes/0/master/gain_db",
                    &v,
                    false,
                    b.now,
                    &mut b.log,
                )
                .unwrap();
        }
        // one pending request and one queued command: each set superseded the one before
        assert_eq!(b.sync.pending(), 1);
        assert_eq!(b.sync.outbox.len(), 1);
        assert_eq!(b.log.settled.len(), 29);
        assert!(b.log.settled.iter().all(|s| s.2 && s.3 == "superseded"));
        b.forward();
        b.publish();
        assert_eq!(b.panel().definitions[0].unwrap().gain, -290);
        assert_eq!(value(&b.sync.st, "/mixes/0/master/gain_db"), "-29.0");
        assert_eq!(b.log.settled.last(), Some(&(1, Some(29), true, "")));
    }

    #[test]
    fn transport_refusal_settles_the_request() {
        let mut b = Bench::new();
        b.sync
            .request(
                4,
                Some(2),
                r#"{"/mixes/0/name":"Keys"}"#,
                false,
                None,
                b.now,
                &mut b.log,
            )
            .unwrap();
        let r = b.sync.next_request().unwrap();
        let e = Error::new(Code::Busy, None, "the rack is applying a layout");
        b.sync.refused(&r, &e, &mut b.log);
        assert_eq!(b.log.settled, [(4, Some(2), false, "busy")]);
        assert_eq!(b.sync.pending(), 0);
    }

    #[test]
    fn if_rev_is_the_applied_revision() {
        let mut b = Bench::new();
        let rev = b.sync.st.rev;
        b.rack.apply(&RackRequest::MixSettings {
            position: 0,
            left: 0,
            right: 1,
            gain: -10,
            mute: false,
        });
        b.publish();
        let e = b
            .sync
            .request(
                1,
                None,
                r#"{"/mixes/0/master/mute":true}"#,
                false,
                Some(rev),
                b.now,
                &mut b.log,
            )
            .unwrap_err();
        assert_eq!(e.code, Code::RevMismatch);
    }
}
