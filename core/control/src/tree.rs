// SPDX-License-Identifier: AGPL-3.0-or-later
//! The path space (C1).
//!
//! The document is a tree of [`Node`]s whose children are sub-nodes or
//! leaf [`Field`]s.  [`children`] is the one description of that tree:
//! the JSON writer, path parsing and leaf enumeration all walk it, so the
//! document, the REST paths, the WebSocket changes and the OSC addresses
//! cannot disagree.  A leaf is a `(Node, Field)` pair, [`Leaf`].

use crate::json::{write_db10, write_ip, write_str};
use crate::*;
use core::fmt::{self, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Node {
    Root,
    Limits,
    Processing,
    System,
    Firmware,
    Network,
    Osc,
    /// `/system/panel`: the front panel's display.
    Panel,
    /// `/system/auth`: whether a password guards the API's writes.
    Auth,
    Clock,
    Slots,
    Slot(u8),
    Module(u8),
    Inputs,
    Input(u8),
    Carriers,
    Carrier(u8),
    Radio(u8),
    Mixes,
    Mix(u8),
    Master(u8),
    Sends(u8),
    Send(u8, u8),
    Packs,
    Pack(u32),
    Scenes,
    Scene(u8),
    /// `/features`: what this rack offers.
    Features,
    /// `/air`: the staged air settings and the show lock.
    Air,
    AirCarriers,
    AirCarrier(u8),
    /// `/presets`: the presets the rack keeps (`crate::preset`).
    Presets,
    Preset(u8),
}

macro_rules! fields {
    ($($v:ident = $k:literal),* $(,)?) => {
        /// A leaf's key within its node.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Field { $($v),* }
        impl Field {
            pub const ALL: &'static [Field] = &[$(Field::$v),*];
            pub fn key(self) -> &'static str {
                match self { $(Field::$v => $k),* }
            }
            pub fn from_key(k: &str) -> Option<Field> {
                match k { $($k => Some(Field::$v),)* _ => None }
            }
        }
    };
}

fields! {
    Rev = "rev", Topo = "topo",
    Slots = "slots", InputsPerSlot = "inputs_per_slot", Inputs = "inputs", Carriers = "carriers",
    InactiveLayout = "inactive_layout", InactiveMixes = "inactive_mixes", Mixes = "mixes", MixesPerCarrier = "mixes_per_carrier", Packs = "packs", Scenes = "scenes",
    NameLen = "name_len", MixNameLen = "mix_name_len", LinkModes = "link_modes",
    Eq = "eq", Comp = "comp", Limiter = "limiter", Reverb = "reverb",
    Name = "name", Model = "model", Serial = "serial", Uptime = "uptime_s", Cpu = "cpu_pct", Temp = "temp_c",
    Version = "version", Build = "build", Update = "update", StagedVersion = "staged_version",
    Dhcp = "dhcp", Ip = "ip", Netmask = "netmask", Gateway = "gateway", IpNow = "ip_now", Mac = "mac", Link = "link",
    Dns = "dns", Hostname = "hostname", Brightness = "brightness", TimeoutS = "timeout_s",
    Enabled = "enabled", Port = "port", Write = "write",
    Source = "source", Reference = "reference", SampleRate = "sample_rate", State = "state",
    TrimPpm = "trim_ppm", SlotHz = "slot_hz",
    Id = "id", Label = "label", Present = "present", Lock = "lock", Module = "module",
    TypeId = "type_id", Type = "type", Vendor = "vendor", HwRev = "hw_rev", FwVersion = "fw_version",
    Contract = "contract", MinContract = "min_contract", ChannelsIn = "channels_in", ChannelsOut = "channels_out",
    LanesIn = "lanes_in", LanesOut = "lanes_out", ClockMaster = "clock_master", HasClkRec = "has_clk_rec",
    Slot = "slot", Channel = "channel", TrimDb = "trim_db", GainDb = "gain_db", GainRange = "gain_range",
    Stereo = "stereo", Active = "active",
    Radio = "radio", RfOn = "rf_on", FreqKhz = "freq_khz", BandwidthKhz = "bandwidth_khz", TxPowerMw = "tx_power_mw",
    LinkMode = "link_mode", LatencyUs = "latency_us", Layout = "layout", KeyFp = "key_fp", WmasOk = "wmas_ok",
    BandKhz = "band_khz", MaxStereo = "max_stereo", Experimental = "experimental",
    Region = "region", Profile = "profile", Group = "group", ChannelLabel = "channel_label",
    Warnings = "warnings",
    Color = "color", Carrier = "carrier", Position = "position", Width = "width",
    Mute = "mute", Pan = "pan", Mix = "mix", Listen = "listen", Online = "online",
    Rssi = "rssi_dbm", Quality = "quality_pct", Battery = "battery_pct",
    Route = "route", Linked = "linked",
    Dirty = "dirty", Undo = "undo",
    Radios = "radios", Pairing = "pairing", Scan = "scan", Presets = "presets", Cue = "cue",
    TxPower = "tx_power", RfSwitch = "rf_switch", MixMeters = "mix_meters",
    Preset = "preset",
}

/// One addressable value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Leaf {
    pub node: Node,
    pub field: Field,
}

/// How a child is named in a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Name(&'static str),
    Index(u32),
    Hex(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Child {
    Node(Key, Node),
    Field(Field),
}

impl Node {
    /// Whether the node is written as a JSON array (children keyed by id,
    /// not by position).
    pub fn is_array(self) -> bool {
        matches!(
            self,
            Node::Slots
                | Node::Inputs
                | Node::Carriers
                | Node::AirCarriers
                | Node::Presets
                | Node::Mixes
                | Node::Sends(_)
                | Node::Packs
                | Node::Scenes
        )
    }

    /// The node's path, e.g. `/mixes/2/sends/5`.  Empty for the root.
    pub fn write_path<W: Write>(self, w: &mut W) -> fmt::Result {
        match self {
            Node::Root => Ok(()),
            Node::Limits => w.write_str("/limits"),
            Node::Processing => w.write_str("/limits/processing"),
            Node::System => w.write_str("/system"),
            Node::Firmware => w.write_str("/system/firmware"),
            Node::Network => w.write_str("/system/network"),
            Node::Osc => w.write_str("/system/osc"),
            Node::Panel => w.write_str("/system/panel"),
            Node::Auth => w.write_str("/system/auth"),
            Node::Clock => w.write_str("/clock"),
            Node::Slots => w.write_str("/slots"),
            Node::Slot(s) => write!(w, "/slots/{s}"),
            Node::Module(s) => write!(w, "/slots/{s}/module"),
            Node::Inputs => w.write_str("/inputs"),
            Node::Input(i) => write!(w, "/inputs/{i}"),
            Node::Carriers => w.write_str("/carriers"),
            Node::Carrier(c) => write!(w, "/carriers/{c}"),
            Node::Radio(c) => write!(w, "/carriers/{c}/radio"),
            Node::Mixes => w.write_str("/mixes"),
            Node::Mix(m) => write!(w, "/mixes/{m}"),
            Node::Master(m) => write!(w, "/mixes/{m}/master"),
            Node::Sends(m) => write!(w, "/mixes/{m}/sends"),
            Node::Send(m, i) => write!(w, "/mixes/{m}/sends/{i}"),
            Node::Packs => w.write_str("/packs"),
            Node::Pack(id) => write!(w, "/packs/{id:06x}"),
            Node::Scenes => w.write_str("/scenes"),
            Node::Scene(k) => write!(w, "/scenes/{k}"),
            Node::Features => w.write_str("/features"),
            Node::Air => w.write_str("/air"),
            Node::AirCarriers => w.write_str("/air/carriers"),
            Node::AirCarrier(c) => write!(w, "/air/carriers/{c}"),
            Node::Presets => w.write_str("/presets"),
            Node::Preset(k) => write!(w, "/presets/{k}"),
        }
    }
}

impl Leaf {
    pub fn write_path<W: Write>(self, w: &mut W) -> fmt::Result {
        self.node.write_path(w)?;
        w.write_char('/')?;
        w.write_str(self.field.key())
    }
}

/// Visits a node's children in document order.  `f` returns `false` to stop.
pub fn children(st: &State, node: Node, f: &mut dyn FnMut(Child) -> bool) {
    use Field as F;
    macro_rules! go {
        ($($c:expr),* $(,)?) => {{ $( if !f($c) { return; } )* }};
    }
    let n = |k: &'static str, node: Node| Child::Node(Key::Name(k), node);
    let x = Child::Field;
    match node {
        Node::Root => go!(
            x(F::Rev),
            x(F::Topo),
            n("limits", Node::Limits),
            n("system", Node::System),
            n("clock", Node::Clock),
            n("slots", Node::Slots),
            n("inputs", Node::Inputs),
            n("carriers", Node::Carriers),
            n("mixes", Node::Mixes),
            n("packs", Node::Packs),
            n("scenes", Node::Scenes),
            n("features", Node::Features),
            n("air", Node::Air),
            n("presets", Node::Presets),
        ),
        Node::Limits => go!(
            x(F::Slots),
            x(F::InputsPerSlot),
            x(F::Inputs),
            x(F::Carriers),
            x(F::Mixes),
            x(F::MixesPerCarrier),
            x(F::Packs),
            x(F::Scenes),
            x(F::NameLen),
            x(F::MixNameLen),
            x(F::LinkModes),
            n("processing", Node::Processing),
        ),
        Node::Processing => go!(x(F::Eq), x(F::Comp), x(F::Limiter), x(F::Reverb)),
        Node::System => go!(
            x(F::Name),
            x(F::Model),
            x(F::Serial),
            x(F::KeyFp),
            n("firmware", Node::Firmware),
            n("network", Node::Network),
            n("osc", Node::Osc),
            n("panel", Node::Panel),
            n("auth", Node::Auth),
            x(F::RfOn),
            x(F::Uptime),
            x(F::Cpu),
            x(F::Temp),
        ),
        Node::Firmware => go!(
            x(F::Version),
            x(F::Build),
            x(F::Update),
            x(F::StagedVersion)
        ),
        Node::Network => go!(
            x(F::Dhcp),
            x(F::Ip),
            x(F::Netmask),
            x(F::Gateway),
            x(F::Dns),
            x(F::Enabled),
            x(F::Hostname),
            x(F::IpNow),
            x(F::Mac),
            x(F::Link)
        ),
        Node::Osc => go!(x(F::Enabled), x(F::Port), x(F::Write)),
        Node::Panel => go!(x(F::Brightness), x(F::TimeoutS), x(F::Lock)),
        Node::Auth => go!(x(F::Enabled)),
        Node::Clock => go!(
            x(F::Source),
            x(F::Reference),
            x(F::SampleRate),
            x(F::State),
            x(F::TrimPpm),
            x(F::SlotHz)
        ),
        Node::Slots => {
            for s in 0..MAX_SLOTS as u8 {
                go!(Child::Node(Key::Index(s as u32), Node::Slot(s)));
            }
        }
        Node::Slot(s) => {
            go!(x(F::Id), x(F::Label), x(F::Present), x(F::State));
            if st.slots[s as usize].module.is_some() {
                go!(n("module", Node::Module(s)));
            } else {
                go!(x(F::Module));
            }
            go!(x(F::Lock));
        }
        Node::Module(_) => go!(
            x(F::TypeId),
            x(F::Type),
            x(F::Name),
            x(F::Vendor),
            x(F::HwRev),
            x(F::FwVersion),
            x(F::Contract),
            x(F::MinContract),
            x(F::Serial),
            x(F::ChannelsIn),
            x(F::ChannelsOut),
            x(F::LanesIn),
            x(F::LanesOut),
            x(F::ClockMaster),
            x(F::HasClkRec),
        ),
        Node::Inputs => {
            for i in st.present_inputs() {
                go!(Child::Node(Key::Index(i as u32), Node::Input(i as u8)));
            }
        }
        Node::Input(i) => {
            go!(
                x(F::Id),
                x(F::Slot),
                x(F::Channel),
                x(F::Name),
                x(F::TrimDb),
                x(F::GainDb),
                x(F::GainRange)
            );
            if i % 2 == 0 {
                go!(x(F::Stereo));
            }
            go!(x(F::Active));
        }
        Node::Carriers => {
            for c in 0..MAX_CARRIERS as u8 {
                go!(Child::Node(Key::Index(c as u32), Node::Carrier(c)));
            }
        }
        Node::Carrier(c) => {
            go!(x(F::Id));
            if st.carriers[c as usize].radio.is_some() {
                go!(n("radio", Node::Radio(c)));
            } else {
                go!(x(F::Radio));
            }
            // The channel pick comes after `freq_khz`, so a config export re-imports to the
            // same pick (a hand-entered frequency clears it, the pick then sets it again).
            go!(
                x(F::RfOn),
                x(F::FreqKhz),
                x(F::BandwidthKhz),
                x(F::Region),
                x(F::Profile),
                x(F::Group),
                x(F::Channel),
                x(F::ChannelLabel),
                x(F::Warnings),
                x(F::TxPowerMw),
                x(F::LinkMode),
                x(F::LatencyUs),
                x(F::Layout),
                x(F::Mixes),
                x(F::InactiveMixes),
                x(F::InactiveLayout),
                x(F::State),
                x(F::WmasOk),
            );
        }
        Node::Radio(_) => go!(
            x(F::Present),
            x(F::Type),
            x(F::FwVersion),
            x(F::BandKhz),
            x(F::MaxStereo),
            x(F::Experimental)
        ),
        Node::Mixes => {
            for m in 0..MAX_MIXES as u8 {
                go!(Child::Node(Key::Index(m as u32), Node::Mix(m)));
            }
        }
        Node::Mix(m) => go!(
            x(F::Id),
            x(F::Name),
            x(F::Color),
            x(F::Carrier),
            x(F::Position),
            x(F::Width),
            x(F::Route),
            x(F::Linked),
            n("master", Node::Master(m)),
            n("sends", Node::Sends(m)),
        ),
        Node::Master(_) => go!(x(F::GainDb), x(F::Mute)),
        Node::Sends(m) => {
            for i in 0..MAX_INPUTS as u8 {
                go!(Child::Node(Key::Index(i as u32), Node::Send(m, i)));
            }
        }
        Node::Send(..) => go!(x(F::GainDb), x(F::Pan), x(F::Mute)),
        Node::Packs => {
            for p in st.packs.iter() {
                go!(Child::Node(Key::Hex(p.id), Node::Pack(p.id)));
            }
        }
        Node::Pack(_) => go!(
            x(F::Id),
            x(F::Name),
            x(F::Mix),
            x(F::Listen),
            x(F::Online),
            x(F::Rssi),
            x(F::Quality),
            x(F::Battery),
            x(F::FwVersion),
        ),
        Node::Scenes => {
            for k in 0..st.scenes.len() as u8 {
                go!(Child::Node(Key::Index(k as u32), Node::Scene(k)));
            }
        }
        Node::Scene(_) => go!(x(F::Id), x(F::Name)),
        Node::Features => go!(
            x(F::Radios),
            x(F::Pairing),
            x(F::Packs),
            x(F::Scan),
            x(F::Presets),
            x(F::Cue),
            x(F::TxPower),
            x(F::RfSwitch),
            x(F::MixMeters),
        ),
        Node::Air => go!(
            x(F::Lock),
            x(F::Dirty),
            x(F::Undo),
            x(F::Preset),
            n("carriers", Node::AirCarriers),
        ),
        Node::Presets => {
            for k in 0..st.presets.len() as u8 {
                go!(Child::Node(Key::Index(k as u32), Node::Preset(k)));
            }
        }
        Node::Preset(_) => go!(x(F::Id), x(F::Name), x(F::LinkMode), x(F::FreqKhz)),
        Node::AirCarriers => {
            for c in 0..MAX_CARRIERS as u8 {
                go!(Child::Node(Key::Index(c as u32), Node::AirCarrier(c)));
            }
        }
        Node::AirCarrier(_) => go!(
            x(F::Id),
            x(F::RfOn),
            x(F::FreqKhz),
            x(F::Group),
            x(F::Channel),
            x(F::ChannelLabel),
            x(F::LinkMode),
            x(F::Layout),
            x(F::Mixes),
            x(F::InactiveMixes),
            x(F::InactiveLayout),
        ),
    }
}

/// What a path names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Node(Node),
    Leaf(Leaf),
}

fn key_matches(key: Key, seg: &str) -> bool {
    match key {
        Key::Name(k) => k == seg,
        Key::Index(i) => {
            // Canonical decimal only, so "/mixes/01" is not "/mixes/1".
            let mut b = heapless::String::<10>::new();
            let _ = write!(b, "{i}");
            b == seg
        }
        Key::Hex(h) => {
            u32::from_str_radix(seg, 16).ok() == Some(h) && !seg.is_empty() && seg.len() <= 8
        }
    }
}

/// Resolves a path (`/mixes/0/sends/3/gain_db`, a trailing `/` allowed)
/// against the current state.  Absent inputs and packs do not resolve.
pub fn parse(st: &State, path: &str) -> Option<Target> {
    let path = path.strip_suffix('/').unwrap_or(path);
    let rest = if path.is_empty() {
        ""
    } else {
        path.strip_prefix('/')?
    };
    let mut node = Node::Root;
    if rest.is_empty() {
        return Some(Target::Node(node));
    }
    let mut segs = rest.split('/').peekable();
    while let Some(seg) = segs.next() {
        let last = segs.peek().is_none();
        let mut found: Option<Child> = None;
        children(st, node, &mut |c| {
            let hit = match c {
                Child::Node(k, _) => key_matches(k, seg),
                Child::Field(fld) => fld.key() == seg,
            };
            if hit {
                found = Some(c);
            }
            !hit
        });
        match found? {
            Child::Node(_, n) => node = n,
            Child::Field(field) => {
                return if last {
                    Some(Target::Leaf(Leaf { node, field }))
                } else {
                    None
                };
            }
        }
    }
    Some(Target::Node(node))
}

/// Calls `f` for every leaf under `node`, depth first, in document order.
pub fn for_each_leaf(st: &State, node: Node, f: &mut dyn FnMut(Leaf)) {
    children(st, node, &mut |c| {
        match c {
            Child::Node(_, n) => for_each_leaf(st, n, f),
            Child::Field(field) => f(Leaf { node, field }),
        }
        true
    });
}

/// Writes a node as JSON.
pub fn write_node<W: Write>(st: &State, node: Node, w: &mut W) -> fmt::Result {
    let arr = node.is_array();
    w.write_char(if arr { '[' } else { '{' })?;
    let mut first = true;
    let mut res = Ok(());
    children(st, node, &mut |c| {
        res = (|| {
            if !first {
                w.write_char(',')?;
            }
            first = false;
            match c {
                Child::Node(k, n) => {
                    if !arr {
                        if let Key::Name(k) = k {
                            write_str(w, k)?;
                            w.write_char(':')?;
                        }
                    }
                    write_node(st, n, w)
                }
                Child::Field(field) => {
                    write_str(w, field.key())?;
                    w.write_char(':')?;
                    write_leaf(st, Leaf { node, field }, w)
                }
            }
        })();
        res.is_ok()
    });
    res?;
    w.write_char(if arr { ']' } else { '}' })
}

/// Writes whatever a path names.
pub fn write_target<W: Write>(st: &State, t: Target, w: &mut W) -> fmt::Result {
    match t {
        Target::Node(n) => write_node(st, n, w),
        Target::Leaf(l) => write_leaf(st, l, w),
    }
}

fn opt_str<W: Write>(w: &mut W, s: Option<&str>) -> fmt::Result {
    match s {
        Some(s) => write_str(w, s),
        None => w.write_str("null"),
    }
}
fn opt_num<W: Write, T: fmt::Display>(w: &mut W, v: Option<T>) -> fmt::Result {
    match v {
        Some(v) => write!(w, "{v}"),
        None => w.write_str("null"),
    }
}
fn bool_<W: Write>(w: &mut W, b: bool) -> fmt::Result {
    w.write_str(if b { "true" } else { "false" })
}

pub fn width_str(wd: Width) -> &'static str {
    match wd {
        Width::Stereo => "stereo",
        Width::Mono => "mono",
    }
}
pub fn listen_str(l: Listen) -> &'static str {
    match l {
        Listen::Stereo | Listen::Mono => "stereo",
        Listen::Left => "left",
        Listen::Right => "right",
        Listen::Sum => "sum",
    }
}
pub fn clock_source_str(s: ClockSource) -> &'static str {
    match s {
        ClockSource::Internal => "internal",
        ClockSource::Slot(0) => "slot0",
        ClockSource::Slot(_) => "slot1",
    }
}

/// Writes one leaf's value as JSON.
pub fn write_leaf<W: Write>(st: &State, leaf: Leaf, w: &mut W) -> fmt::Result {
    use Field as F;
    let Leaf { node, field } = leaf;
    match (node, field) {
        (Node::Root, F::Rev) => write!(w, "{}", st.rev),
        (Node::Root, F::Topo) => write!(w, "{}", st.topo),

        (Node::Limits, f) => match f {
            F::Slots => write!(w, "{MAX_SLOTS}"),
            F::InputsPerSlot => write!(w, "{INPUTS_PER_SLOT}"),
            F::Inputs => write!(w, "{MAX_INPUTS}"),
            F::Carriers => write!(w, "{MAX_CARRIERS}"),
            F::Mixes => write!(w, "{MAX_MIXES}"),
            F::MixesPerCarrier => write!(w, "{MAX_MIXES_PER_CARRIER}"),
            F::Packs => write!(w, "{MAX_PACKS}"),
            F::Scenes => write!(w, "{MAX_SCENES}"),
            F::NameLen => write!(w, "{NAME_LEN}"),
            F::MixNameLen => write!(w, "{MIX_NAME_LEN}"),
            F::LinkModes => {
                w.write_char('[')?;
                for (k, m) in crate::LINK_MODES.iter().enumerate() {
                    if k > 0 {
                        w.write_char(',')?;
                    }
                    write_str(w, m.name)?;
                }
                w.write_char(']')
            }
            _ => Err(fmt::Error),
        },
        (Node::Processing, _) => bool_(w, false),

        (Node::System, f) => {
            let s = &st.system;
            match f {
                F::Name => write_str(w, &s.name),
                F::Model => write_str(w, &s.model),
                F::Serial => write_str(w, &s.serial),
                F::KeyFp => write_str(w, &s.key_fp),
                F::RfOn => bool_(w, s.rf_on),
                F::Uptime => write!(w, "{}", s.uptime_s),
                F::Cpu => write!(w, "{}", s.cpu_pct),
                F::Temp => write!(w, "{:.1}", s.temp_c),
                _ => Err(fmt::Error),
            }
        }
        (Node::Firmware, f) => {
            let s = &st.system;
            match f {
                F::Version => write_str(w, &s.fw_version),
                F::Build => write_str(w, &s.fw_build),
                F::Update => write_str(
                    w,
                    match s.update {
                        UpdateState::Idle => "idle",
                        UpdateState::Staged => "staged",
                        UpdateState::Applying => "applying",
                        UpdateState::Failed => "failed",
                    },
                ),
                F::StagedVersion => opt_str(w, s.staged_version.as_deref()),
                _ => Err(fmt::Error),
            }
        }
        (Node::Network, f) => {
            let s = &st.system;
            match f {
                F::Dhcp => bool_(w, s.dhcp),
                F::Ip => write_ip(w, &s.ip),
                F::Netmask => write_ip(w, &s.netmask),
                F::Gateway => write_ip(w, &s.gateway),
                F::Dns => write_ip(w, &s.dns),
                F::Enabled => bool_(w, s.net_enabled),
                F::Hostname => write_str(w, &s.hostname),
                F::IpNow => write_ip(w, &s.ip_now),
                F::Mac => {
                    let m = s.mac;
                    write!(
                        w,
                        "\"{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}\"",
                        m[0], m[1], m[2], m[3], m[4], m[5]
                    )
                }
                F::Link => write_str(
                    w,
                    match s.link {
                        LinkSpeed::Down => "down",
                        LinkSpeed::Half10 => "10h",
                        LinkSpeed::Full10 => "10f",
                        LinkSpeed::Half100 => "100h",
                        LinkSpeed::Full100 => "100f",
                    },
                ),
                _ => Err(fmt::Error),
            }
        }
        (Node::Panel, f) => match f {
            F::Brightness => write!(w, "{}", st.system.panel.brightness),
            F::TimeoutS => write!(w, "{}", st.system.panel.timeout_s),
            F::Lock => bool_(w, st.system.panel.lock),
            _ => Err(fmt::Error),
        },
        (Node::Auth, F::Enabled) => bool_(w, st.system.auth),
        (Node::Osc, f) => match f {
            F::Enabled => bool_(w, st.system.osc_enabled),
            F::Port => write!(w, "{}", st.system.osc_port),
            F::Write => bool_(w, st.system.osc_write),
            _ => Err(fmt::Error),
        },

        (Node::Clock, f) => {
            let c = &st.clock;
            match f {
                F::Source => write_str(w, clock_source_str(c.source)),
                F::Reference => write_str(
                    w,
                    match c.reference {
                        ClockRef::Auto => "auto",
                        ClockRef::ClkRec => "clk_rec",
                        ClockRef::Fclk => "fclk",
                    },
                ),
                F::SampleRate => w.write_str("48000"),
                F::State => write_str(
                    w,
                    match c.state {
                        ClockState::Locked => "locked",
                        ClockState::Acquiring => "acquiring",
                        ClockState::Unlocked => "unlocked",
                        ClockState::Holdover => "holdover",
                    },
                ),
                F::TrimPpm => write!(w, "{:.2}", c.trim_ppm),
                F::SlotHz => {
                    w.write_char('[')?;
                    for (k, hz) in c.slot_hz.iter().enumerate() {
                        if k > 0 {
                            w.write_char(',')?;
                        }
                        opt_num(w, *hz)?;
                    }
                    w.write_char(']')
                }
                _ => Err(fmt::Error),
            }
        }

        (Node::Slot(s), f) => {
            let sl = &st.slots[s as usize];
            match f {
                F::Id => write!(w, "{s}"),
                F::Label => write_str(w, SLOT_LABELS[s as usize]),
                F::Present => bool_(w, sl.module.is_some()),
                F::State => write_str(
                    w,
                    match sl.state {
                        SlotState::Ok => "ok",
                        SlotState::Empty => "empty",
                        SlotState::Incompatible => "incompatible",
                        SlotState::Resetting => "resetting",
                        SlotState::Error => "error",
                    },
                ),
                F::Module => w.write_str("null"),
                F::Lock => match sl.lock {
                    Some(b) => bool_(w, b),
                    None => w.write_str("null"),
                },
                _ => Err(fmt::Error),
            }
        }
        (Node::Module(s), f) => {
            let Some(m) = &st.slots[s as usize].module else {
                return w.write_str("null");
            };
            match f {
                F::TypeId => write!(w, "{}", m.type_id),
                F::Type => write_str(w, &m.kind),
                F::Name => write_str(w, &m.name),
                F::Vendor => write_str(w, &m.vendor),
                F::HwRev => write_str(w, &m.hw_rev),
                F::FwVersion => opt_str(w, m.fw_version.as_deref()),
                F::Contract => write!(w, "{}", m.contract),
                F::MinContract => write!(w, "{}", m.min_contract),
                F::Serial => write_str(w, &m.serial),
                F::ChannelsIn => write!(w, "{}", m.channels_in),
                F::ChannelsOut => write!(w, "{}", m.channels_out),
                F::LanesIn => write!(w, "{}", m.lanes_in),
                F::LanesOut => write!(w, "{}", m.lanes_out),
                F::ClockMaster => bool_(w, m.clock_master),
                F::HasClkRec => bool_(w, m.has_clk_rec),
                _ => Err(fmt::Error),
            }
        }

        (Node::Input(i), f) => {
            let iu = i as usize;
            let cfg = &st.inputs[iu];
            let module = st.input_module(iu);
            match f {
                F::Id => write!(w, "{i}"),
                F::Slot => write!(w, "{}", iu / INPUTS_PER_SLOT),
                F::Channel => write!(w, "{}", iu % INPUTS_PER_SLOT),
                F::Name => write_str(w, &cfg.name),
                F::TrimDb => write_db10(w, cfg.trim),
                F::GainDb => match module.and_then(|m| m.gain_range) {
                    Some(_) => write_db10(w, cfg.gain),
                    None => w.write_str("null"),
                },
                F::GainRange => match module.and_then(|m| m.gain_range) {
                    Some((a, b)) => {
                        w.write_char('[')?;
                        write_db10(w, a)?;
                        w.write_char(',')?;
                        write_db10(w, b)?;
                        w.write_char(']')
                    }
                    None => w.write_str("null"),
                },
                F::Stereo => bool_(w, cfg.stereo),
                F::Active => bool_(w, st.input_active(iu)),
                _ => Err(fmt::Error),
            }
        }

        (Node::Carrier(c), f) => write_carrier_leaf(st, c, &st.carriers[c as usize], f, w),
        (Node::AirCarrier(c), f) => write_carrier_leaf(st, c, st.staged(c as usize), f, w),
        (Node::Radio(c), f) => {
            let Some(r) = &st.carriers[c as usize].radio else {
                return w.write_str("null");
            };
            match f {
                F::Present => bool_(w, true),
                F::Type => write_str(
                    w,
                    match r.kind {
                        RadioKind::Si4463 => "si4463",
                        RadioKind::Efr32fg23 => "efr32fg23",
                    },
                ),
                F::FwVersion => opt_str(w, r.fw_version.as_deref()),
                F::BandKhz => write!(w, "[{},{}]", r.band_khz.0, r.band_khz.1),
                F::MaxStereo => write!(w, "{}", r.max_stereo),
                F::Experimental => bool_(w, r.experimental),
                _ => Err(fmt::Error),
            }
        }

        (Node::Mix(m), f) => {
            let mx = &st.mixes[m as usize];
            let place = st.mix_placement(m as usize);
            match f {
                F::Id => write!(w, "{m}"),
                F::Name => write_str(w, &mx.name),
                F::Color => write!(w, "{}", mx.color),
                F::Carrier => opt_num(w, place.map(|p| p.0)),
                F::Position => opt_num(w, place.map(|p| p.1)),
                F::Width => opt_str(w, place.map(|p| width_str(p.2))),
                F::Route => match crate::air::route(st, m as usize) {
                    Some(r) => {
                        w.write_char('[')?;
                        opt_num(w, r[0])?;
                        w.write_char(',')?;
                        opt_num(w, r[1])?;
                        w.write_char(']')
                    }
                    None => w.write_str("null"),
                },
                F::Linked => bool_(w, mx.linked),
                _ => Err(fmt::Error),
            }
        }
        (Node::Master(m), f) => {
            let mx = &st.mixes[m as usize];
            match f {
                F::GainDb => write_db10(w, mx.master_gain),
                F::Mute => bool_(w, mx.master_mute),
                _ => Err(fmt::Error),
            }
        }
        (Node::Send(m, i), f) => {
            let s = &st.mixes[m as usize].sends[i as usize];
            match f {
                F::GainDb => write_db10(w, s.gain),
                F::Pan => write!(w, "{}", s.pan),
                F::Mute => bool_(w, s.mute),
                _ => Err(fmt::Error),
            }
        }

        (Node::Pack(id), f) => {
            let Some(p) = st.packs.iter().find(|p| p.id == id) else {
                return w.write_str("null");
            };
            match f {
                F::Id => write!(w, "\"{:06x}\"", p.id),
                F::Name => write_str(w, &p.name),
                F::Mix => opt_num(w, p.mix),
                F::Listen => write_str(w, listen_str(p.listen)),
                F::Online => bool_(w, p.online),
                F::Rssi => {
                    w.write_char('[')?;
                    opt_num(w, p.rssi[0])?;
                    w.write_char(',')?;
                    opt_num(w, p.rssi[1])?;
                    w.write_char(']')
                }
                F::Quality => opt_num(w, p.quality),
                F::Battery => opt_num(w, p.battery),
                F::FwVersion => opt_str(w, p.fw_version.as_deref()),
                _ => Err(fmt::Error),
            }
        }
        (Node::Features, f) => {
            let x = &st.features;
            match f {
                F::Radios => write!(w, "{}", st.radios()),
                F::Pairing => bool_(w, x.pairing),
                F::Packs => bool_(w, x.packs),
                F::Scan => bool_(w, x.scan),
                F::Presets => bool_(w, x.presets),
                F::Cue => bool_(w, x.cue),
                F::TxPower => bool_(w, x.tx_power),
                F::RfSwitch => bool_(w, x.rf_switch),
                F::MixMeters => bool_(w, x.mix_meters),
                _ => Err(fmt::Error),
            }
        }
        (Node::Air, f) => match f {
            F::Lock => bool_(w, st.air.lock),
            F::Dirty => bool_(w, st.air.dirty),
            F::Undo => bool_(w, st.air.undo.is_some()),
            F::Preset => opt_num(w, st.air.preset.as_ref().map(|p| p.0)),
            _ => Err(fmt::Error),
        },
        (Node::Preset(k), f) => {
            let Some(p) = st.presets.get(k as usize) else {
                return w.write_str("null");
            };
            match f {
                F::Id => write!(w, "{}", p.id),
                F::Name => write_str(w, &p.name),
                F::LinkMode => write_str(w, p.mode),
                F::FreqKhz => {
                    w.write_char('[')?;
                    for (c, khz) in p.freq_khz.iter().enumerate() {
                        if c > 0 {
                            w.write_char(',')?;
                        }
                        write!(w, "{khz}")?;
                    }
                    w.write_char(']')
                }
                _ => Err(fmt::Error),
            }
        }
        (Node::Scene(k), f) => {
            let Some(s) = st.scenes.get(k as usize) else {
                return w.write_str("null");
            };
            match f {
                F::Id => write!(w, "{}", s.id),
                F::Name => write_str(w, &s.name),
                _ => Err(fmt::Error),
            }
        }
        _ => Err(fmt::Error),
    }
}

/// A carrier's leaf: the applied carrier (`/carriers/{c}`) or its staged settings
/// (`/air/carriers/{c}`).
fn write_carrier_leaf<W: Write>(st: &State, c: u8, car: &Carrier, f: Field, w: &mut W) -> fmt::Result {
    use Field as F;
    match f {
        F::Id => write!(w, "{c}"),
        F::Radio => w.write_str("null"),
        F::RfOn => bool_(w, car.rf_on),
        F::FreqKhz => write!(w, "{}", car.freq_khz),
        F::BandwidthKhz => write!(w, "{}", osrf_link_mode::CARRIER_KHZ),
        F::Region => write_str(w, car.region_name()),
        F::Profile => opt_str(w, car.plan_profile()),
        F::Group => opt_str(w, car.selection().map(|s| s.group().name)),
        F::Channel => opt_num(w, car.selection().map(|s| s.channel_index())),
        F::ChannelLabel => match car.selection() {
            Some(s) => write!(w, "\"{}\"", s.label()),
            None => w.write_str("null"),
        },
        F::Warnings => crate::chanplan::write_warnings(st, c as usize, w),
        F::TxPowerMw => write!(w, "{}", car.tx_power_mw),
        F::LinkMode => write_str(w, car.mode().name),
        F::LatencyUs => write!(w, "{}", car.mode().latency_us()),
        F::Layout => {
            w.write_char('[')?;
            for (k, wd) in car.layout.iter().enumerate() {
                if k > 0 {
                    w.write_char(',')?;
                }
                write_str(w, width_str(*wd))?;
            }
            w.write_char(']')
        }
        F::InactiveLayout | F::InactiveMixes => {
            w.write_char('[')?;
            for (p, mix) in car.inactive.iter().enumerate() {
                if p > 0 { w.write_char(',')?; }
                if f == F::InactiveMixes { write!(w,"{}",mix.id)?; }
                else { write_str(w, if mix.width == osrf_mix_layout::Width::Stereo { "stereo" } else { "mono" })?; }
            }
            w.write_char(']')
        }
        F::Mixes => {
            w.write_char('[')?;
            for (k, m) in car.mixes.iter().enumerate() {
                if k > 0 {
                    w.write_char(',')?;
                }
                opt_num(w, *m)?;
            }
            w.write_char(']')
        }
        F::State => write_str(
            w,
            // the system RF switch off: no carrier is on air
            match (car.state(), st.system.rf_on) {
                (CarrierState::OnAir, false) | (CarrierState::Off, _) => "off",
                (CarrierState::OnAir, true) => "on_air",
                (CarrierState::NoRadio, _) => "no_radio",
                (CarrierState::Fault, _) => "fault",
            },
        ),
        F::WmasOk => bool_(w, car.wmas_ok()),
        _ => Err(fmt::Error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::BufWriter;

    fn demo() -> State {
        let mut st = State::new();
        st.slots[0].module = Some(analog_module("A0001"));
        st.slots[0].state = SlotState::Ok;
        st.carriers[0].radio = Some(si4463_radio());
        st.packs
            .push(Pack {
                id: 0x3fa21c,
                name: name("Jacob"),
                mix: Some(0),
                listen: Listen::Stereo,
                online: true,
                rssi: [Some(-60), None],
                quality: None,
                battery: Some(80),
                fw_version: None,
            })
            .unwrap();
        st
    }

    #[test]
    fn every_leaf_path_parses_back_to_itself() {
        let st = demo();
        let mut n = 0;
        for_each_leaf(&st, Node::Root, &mut |leaf| {
            let mut b = [0u8; 64];
            let mut w = BufWriter::new(&mut b);
            leaf.write_path(&mut w).unwrap();
            assert_eq!(
                parse(&st, w.as_str()),
                Some(Target::Leaf(leaf)),
                "{}",
                w.as_str()
            );
            n += 1;
        });
        // 8 mixes x 64 sends x 3 fields dominate.
        assert!(n > 1536, "{n}");
    }

    #[test]
    fn node_paths_parse() {
        let st = demo();
        assert_eq!(parse(&st, "/mixes/2"), Some(Target::Node(Node::Mix(2))));
        assert_eq!(parse(&st, "/mixes/2/"), Some(Target::Node(Node::Mix(2))));
        assert_eq!(parse(&st, ""), Some(Target::Node(Node::Root)));
        assert_eq!(parse(&st, "/packs/3fa21c/name").is_some(), true);
        assert_eq!(parse(&st, "/inputs/1/name").is_some(), true);
        // Absent input (slot B empty), odd input has no stereo flag, leading zeros, junk.
        assert_eq!(parse(&st, "/inputs/32/name"), None);
        assert_eq!(parse(&st, "/inputs/1/stereo"), None);
        assert_eq!(parse(&st, "/mixes/02"), None);
        assert_eq!(parse(&st, "/mixes/0/name/x"), None);
        assert_eq!(parse(&st, "mixes/0"), None);
    }

    #[test]
    fn document_is_bounded_and_well_formed() {
        let st = demo();
        let mut b = [0u8; 65536];
        let mut w = BufWriter::new(&mut b);
        write_node(&st, Node::Root, &mut w).unwrap();
        let doc = w.as_str();
        assert!(doc.starts_with("{\"rev\":0,\"topo\":0,\"limits\":{"));
        assert!(doc.contains("\"inputs\":[{\"id\":0,\"slot\":0,\"channel\":0,\"name\":\"A1\""));
        // The reader can skip the whole thing: balanced and quoted correctly.
        let mut r = crate::json::Reader::new(doc);
        r.skip().unwrap();
        assert!(r.done());
    }
}
