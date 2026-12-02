// SPDX-License-Identifier: AGPL-3.0-or-later
//! The parameter table: type, range and flags of every leaf, and its JSON
//! form for `GET /api/v1/meta`.  Validation ([`crate::apply`]), OSC's
//! normalized addresses and generic clients all read it from here.

use crate::json::write_str;
use crate::tree::{for_each_leaf, Field, Leaf, Node};
use crate::*;
use core::fmt::{self, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Bool,
    Int,
    Num,
    Str,
    Enum,
    Ip,
    List,
    /// Read-only value of any other shape (objects-as-null, arrays of numbers).
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Desc {
    pub rw: bool,
    pub disruptive: bool,
    pub kind: Kind,
    pub unit: &'static str,
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub options: &'static [&'static str],
    /// dB value shown on a fader: normalized form uses the fader law.
    pub fader: bool,
}

const RO: Desc = Desc {
    rw: false,
    disruptive: false,
    kind: Kind::Other,
    unit: "",
    min: 0.0,
    max: 0.0,
    step: 0.0,
    options: &[],
    fader: false,
};

const fn rw(kind: Kind) -> Desc {
    Desc {
        rw: true,
        kind,
        ..RO
    }
}
const fn ro(kind: Kind) -> Desc {
    Desc { kind, ..RO }
}
const fn disruptive(kind: Kind) -> Desc {
    Desc {
        rw: true,
        disruptive: true,
        kind,
        ..RO
    }
}
const fn fader() -> Desc {
    Desc {
        rw: true,
        kind: Kind::Num,
        unit: "dB",
        min: -90.0,
        max: 10.0,
        step: 0.1,
        fader: true,
        ..RO
    }
}

/// The names of [`crate::LINK_MODES`], in its order.
pub const LINK_MODE_NAMES: &[&str] = &LINK_MODE_NAME_TABLE;
const LINK_MODE_NAME_TABLE: [&str; crate::LINK_MODES.len()] = {
    let mut names = [""; crate::LINK_MODES.len()];
    let mut i = 0;
    while i < names.len() {
        names[i] = crate::LINK_MODES[i].name;
        i += 1;
    }
    names
};
pub const POWER_NAMES: &[&str] = &["1", "10", "25", "50", "100"];

pub fn desc(leaf: Leaf) -> Desc {
    use Field as F;
    use Kind::*;
    match (leaf.node, leaf.field) {
        // staged air settings: the applied carrier's description, but staging interrupts
        // nothing (`apply` does)
        (Node::AirCarrier(c), f) => match f {
            F::RfOn | F::FreqKhz | F::Group | F::Channel | F::LinkMode | F::Layout | F::Mixes | F::InactiveMixes | F::InactiveLayout => Desc {
                disruptive: false,
                ..desc(Leaf { node: Node::Carrier(c), field: f })
            },
            F::ChannelLabel => ro(Str),
            _ => ro(Int),
        },
        (Node::Air, F::Lock) => rw(Bool),
        (Node::Air, F::Preset) => ro(Int),
        (Node::Preset(_), F::Id) => ro(Int),
        (Node::Preset(_), F::Name | F::LinkMode) => ro(Str),
        (Node::Preset(_), _) => ro(List),
        (Node::Features, F::Radios) => ro(Int),
        (Node::Air, _) | (Node::Features, _) => ro(Bool),
        (Node::Mix(_), F::Route) => rw(List),
        (Node::Mix(_), F::Linked) => rw(Bool),
        (Node::System, F::Name) => rw(Str),
        // the system RF switch: at once, not staged; it takes every carrier off air (or back)
        (Node::System, F::RfOn) => disruptive(Bool),
        (Node::Network, F::Dhcp) => disruptive(Bool),
        (Node::Network, F::Ip | F::Netmask | F::Gateway) => disruptive(Ip),
        (Node::Network, F::IpNow) => ro(Ip),
        (Node::Network, F::Dns) => disruptive(Ip),
        (Node::Network, F::Enabled) => disruptive(Bool),
        (Node::Network, F::Hostname) => ro(Str),
        (Node::Panel, F::Brightness) => Desc {
            min: settings::Panel::MIN_BRIGHTNESS as f32,
            max: 100.0,
            step: 1.0,
            ..rw(Int)
        },
        (Node::Panel, F::TimeoutS) => Desc {
            min: 0.0,
            max: settings::Panel::MAX_TIMEOUT_S as f32,
            step: 1.0,
            ..rw(Int)
        },
        (Node::Panel, F::Lock) => rw(Bool),
        (Node::Auth, F::Enabled) => ro(Bool),
        (Node::Osc, F::Enabled | F::Write) => rw(Bool),
        (Node::Osc, F::Port) => Desc {
            min: 1024.0,
            max: 65535.0,
            step: 1.0,
            ..rw(Int)
        },
        (Node::Clock, F::Source) => Desc {
            options: apply::CLOCK_SOURCES,
            ..disruptive(Enum)
        },
        (Node::Clock, F::Reference) => Desc {
            options: apply::CLOCK_REFS,
            ..disruptive(Enum)
        },
        (Node::Clock, F::TrimPpm) => Desc {
            unit: "ppm",
            ..ro(Num)
        },
        (Node::Input(_), F::Name) => rw(Str),
        (Node::Input(_), F::TrimDb) => Desc {
            unit: "dB",
            min: -12.0,
            max: 12.0,
            step: 0.1,
            ..rw(Num)
        },
        // Range per module (gain_range); 0..42 is the launch ADC.
        (Node::Input(_), F::GainDb) => Desc {
            unit: "dB",
            min: 0.0,
            max: 42.0,
            step: 0.1,
            ..rw(Num)
        },
        (Node::Input(_), F::Stereo) => rw(Bool),
        (Node::Carrier(_), F::RfOn) => rw(Bool),
        // any kHz (Jacob 2026-10-24); the channel plans' raster is theirs
        (Node::Carrier(_), F::FreqKhz) => Desc {
            unit: "kHz",
            min: DEFAULT_BAND_KHZ.0 as f32,
            max: DEFAULT_BAND_KHZ.1 as f32,
            step: 1.0,
            ..disruptive(Int)
        },
        // The channel plan (API.md §1.7): the region only says which tables apply; the pick
        // retunes, so it is disruptive like `freq_khz`.
        (Node::Carrier(_), F::Region) => Desc {
            options: osrf_chanplan_tables::REGIONS,
            ..rw(Enum)
        },
        (Node::Carrier(_), F::Group) => disruptive(Str),
        (Node::Carrier(_), F::Channel) => Desc {
            min: 0.0,
            max: 255.0,
            step: 1.0,
            ..disruptive(Int)
        },
        (Node::Carrier(_), F::Profile | F::ChannelLabel) => ro(Str),
        (Node::Carrier(_), F::TxPowerMw) => Desc {
            unit: "mW",
            options: POWER_NAMES,
            ..rw(Int)
        },
        (Node::Carrier(_), F::LinkMode) => Desc {
            options: LINK_MODE_NAMES,
            ..disruptive(Enum)
        },
        (Node::Carrier(_), F::Layout) => Desc {
            options: &["stereo", "mono"],
            ..disruptive(List)
        },
        (Node::Carrier(_), F::Mixes) => disruptive(List),
        (Node::Carrier(_), F::InactiveMixes | F::InactiveLayout) => disruptive(List),
        (Node::Carrier(_), F::LatencyUs) => Desc {
            unit: "us",
            ..ro(Int)
        },
        (Node::Mix(_), F::Name) => rw(Str),
        (Node::Mix(_), F::Color) => Desc {
            min: 0.0,
            max: 7.0,
            step: 1.0,
            ..rw(Int)
        },
        (Node::Master(_), F::GainDb) | (Node::Send(..), F::GainDb) => fader(),
        (Node::Master(_), F::Mute) | (Node::Send(..), F::Mute) => rw(Bool),
        (Node::Send(..), F::Pan) => Desc {
            min: -100.0,
            max: 100.0,
            step: 1.0,
            ..rw(Int)
        },
        (Node::Pack(_), F::Name) => rw(Str),
        (Node::Pack(_), F::Mix) => Desc {
            min: 0.0,
            max: (MAX_MIXES - 1) as f32,
            step: 1.0,
            ..rw(Int)
        },
        (Node::Pack(_), F::Listen) => Desc {
            options: apply::LISTEN,
            ..rw(Enum)
        },
        (
            _,
            F::Name
            | F::Model
            | F::Serial
            | F::Version
            | F::Build
            | F::Label
            | F::Type
            | F::Vendor
            | F::HwRev
            | F::KeyFp,
        ) => ro(Str),
        (
            _,
            F::Present
            | F::Lock
            | F::Active
            | F::Online
            | F::ClockMaster
            | F::HasClkRec
            | F::WmasOk
            | F::Experimental,
        ) => ro(Bool),
        (_, F::Update | F::Link | F::State | F::Width | F::Listen) => ro(Enum),
        (_, F::Temp) => Desc {
            unit: "C",
            ..ro(Num)
        },
        (Node::Processing, _) => ro(Bool),
        _ => RO,
    }
}

pub fn kind_str(k: Kind) -> &'static str {
    match k {
        Kind::Bool => "bool",
        Kind::Int => "int",
        Kind::Num => "number",
        Kind::Str => "string",
        Kind::Enum => "enum",
        Kind::Ip => "ipv4",
        Kind::List => "array",
        Kind::Other => "value",
    }
}

/// The path with indices replaced by placeholders: `/mixes/{m}/sends/{i}/gain_db`.
pub fn write_pattern<W: Write>(leaf: Leaf, w: &mut W) -> fmt::Result {
    let n = match leaf.node {
        Node::Slot(_) => "/slots/{s}",
        Node::Module(_) => "/slots/{s}/module",
        Node::Input(_) => "/inputs/{i}",
        Node::Carrier(_) => "/carriers/{c}",
        Node::Radio(_) => "/carriers/{c}/radio",
        Node::Mix(_) => "/mixes/{m}",
        Node::Master(_) => "/mixes/{m}/master",
        Node::Send(..) => "/mixes/{m}/sends/{i}",
        Node::Pack(_) => "/packs/{id}",
        Node::Scene(_) => "/scenes/{k}",
        Node::AirCarrier(_) => "/air/carriers/{c}",
        Node::Preset(_) => "/presets/{k}",
        other => {
            return Leaf {
                node: other,
                field: leaf.field,
            }
            .write_path(w)
        }
    };
    w.write_str(n)?;
    w.write_char('/')?;
    w.write_str(leaf.field.key())
}

fn representative(n: Node) -> bool {
    match n {
        Node::Slot(s)
        | Node::Module(s)
        | Node::Carrier(s)
        | Node::Radio(s)
        | Node::Mix(s)
        | Node::Master(s)
        | Node::AirCarrier(s)
        | Node::Preset(s) => s == 0,
        Node::Input(i) => i == 0,
        Node::Send(m, i) => m == 0 && i == 0,
        Node::Scene(k) => k == 0,
        _ => true,
    }
}

/// A state with every optional part present, so the table lists every leaf once.
fn template() -> State {
    let mut st = State::new();
    st.slots[0].module = Some(analog_module("0"));
    st.slots[1].module = Some(analog_module("0"));
    st.carriers[0].radio = Some(si4463_radio());
    st.carriers[1].radio = Some(si4463_radio());
    // A channel pick on each, so `group` and `channel` have something to work on.
    for c in 0..MAX_CARRIERS {
        let s = osrf_chanplan_tables::Selection::by_name(
            "us_part15",
            "si4463_dual_gapless",
            "G1",
            c as u8,
        )
        .unwrap();
        st.carriers[c].group = Some(s.group_index());
        st.carriers[c].channel = Some(s.channel_index());
        st.carriers[c].freq_khz = s.khz();
    }
    let _ = st.packs.push(Pack {
        id: 0,
        name: Name::new(),
        mix: None,
        listen: Listen::Stereo,
        online: false,
        rssi: [None, None],
        quality: None,
        battery: None,
        fw_version: None,
    });
    let _ = st.scenes.push(SceneInfo {
        id: 0,
        name: Name::new(),
    });
    // the staged air settings take writes
    st.air.lock = false;
    let _ = st.presets.push(crate::preset::Preset::capture(&st, Name::new()).info(0));
    st
}

/// Every leaf pattern once, in document order, with its descriptor (what `GET /api/v1/meta`
/// lists; the OpenAPI document's state paths too).
pub fn each_pattern(f: &mut dyn FnMut(Leaf, Desc)) {
    let st = template();
    for_each_leaf(&st, Node::Root, &mut |leaf| {
        if representative(leaf.node) {
            f(leaf, desc(leaf));
        }
    });
}

/// `GET /api/v1/meta`: a JSON array of parameter descriptors.
pub fn write_meta<W: Write>(w: &mut W) -> fmt::Result {
    let st = template();
    w.write_char('[')?;
    let mut first = true;
    let mut res = Ok(());
    for_each_leaf(&st, Node::Root, &mut |leaf| {
        if res.is_err() || !representative(leaf.node) {
            return;
        }
        res = (|| {
            if !first {
                w.write_char(',')?;
            }
            first = false;
            let d = desc(leaf);
            w.write_str("{\"path\":\"")?;
            write_pattern(leaf, w)?;
            write!(w, "\",\"type\":\"{}\",\"rw\":{}", kind_str(d.kind), d.rw)?;
            if d.disruptive {
                w.write_str(",\"disruptive\":true")?;
            }
            if !d.unit.is_empty() {
                w.write_str(",\"unit\":")?;
                write_str(w, d.unit)?;
            }
            if d.step > 0.0 {
                write!(
                    w,
                    ",\"min\":{},\"max\":{},\"step\":{}",
                    d.min, d.max, d.step
                )?;
            }
            if !d.options.is_empty() {
                w.write_str(",\"options\":[")?;
                for (k, o) in d.options.iter().enumerate() {
                    if k > 0 {
                        w.write_char(',')?;
                    }
                    write_str(w, o)?;
                }
                w.write_char(']')?;
            }
            if d.fader {
                w.write_str(",\"fader\":true")?;
            }
            w.write_char('}')
        })();
    });
    res?;
    w.write_char(']')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apply::{Code, Txn};
    use crate::json::{BufWriter, Item, Value};
    use heapless::String;

    #[test]
    fn link_mode_names_match_the_link_mode_crate() {
        let names: heapless::Vec<&str, 8> = crate::LINK_MODES.iter().map(|m| m.name).collect();
        assert_eq!(&names[..], LINK_MODE_NAMES);
        // without the rack's `hq-menu` the menu is the legacy list
        assert_eq!(&LINK_MODE_NAMES[..5], &["standard", "low_latency", "direct", "range", "clear"]);
    }

    /// Every leaf the table calls writable has a setter that accepts a value of its type.
    #[test]
    fn every_rw_leaf_has_a_setter() {
        let st = template();
        let mut n = 0;
        for_each_leaf(&st, Node::Root, &mut |leaf| {
            let d = desc(leaf);
            if !d.rw {
                return;
            }
            let v = match (d.kind, leaf.field) {
                (Kind::Bool, _) => Value::Bool(true),
                (Kind::Num, _) => Value::Num(1.0),
                (Kind::Int, Field::TxPowerMw) => Value::Num(10.0),
                (Kind::Int, Field::FreqKhz) => Value::Num(if leaf.node == Node::Carrier(0) {
                    471_552.0
                } else {
                    520_000.0
                }),
                // The template's carriers have a G1 pick.
                (Kind::Str, Field::Group) => Value::Str(String::try_from("G1").unwrap()),
                (Kind::Int, Field::Port) => Value::Num(9000.0),
                (Kind::Int, Field::Brightness) => Value::Num(50.0),
                (Kind::Int, _) => Value::Num(1.0),
                (Kind::Str, _) => Value::Str(String::try_from("x").unwrap()),
                (Kind::Ip, _) => Value::Str(String::try_from("10.0.0.2").unwrap()),
                (Kind::Enum, _) => Value::Str(
                    String::try_from(if leaf.field == Field::Source {
                        "internal"
                    } else {
                        d.options[0]
                    })
                    .unwrap(),
                ),
                (Kind::List, Field::InactiveMixes | Field::InactiveLayout) => Value::List(heapless::Vec::new()),
                (Kind::List, Field::Layout) => Value::List(
                    heapless::Vec::from_slice(&[
                        Item::Str(String::try_from("stereo").unwrap()),
                        Item::Str(String::try_from("stereo").unwrap()),
                    ])
                    .unwrap(),
                ),
                (Kind::List, _) => {
                    Value::List(heapless::Vec::from_slice(&[Item::Null, Item::Null]).unwrap())
                }
                (Kind::Other, _) => panic!("rw leaf without a type: {leaf:?}"),
            };
            let mut t = Txn::new(&st, true);
            match t.set(leaf, &v) {
                Ok(()) => {}
                Err(e) => panic!("{leaf:?}: {:?} {}", e.code, e.message),
            }
            let mut s2 = st.clone();
            assert!(t.commit(&mut s2).is_ok(), "{leaf:?}");
            n += 1;
        });
        assert!(n > 200, "{n}");
        // And a read-only one is refused.
        let mut t = Txn::new(&st, true);
        assert_eq!(
            t.set_path("/system/uptime_s", &Value::Num(1.0))
                .unwrap_err()
                .code,
            Code::ReadOnly
        );
    }

    #[test]
    fn meta_lists_each_pattern_once() {
        let mut b = [0u8; 16384];
        let mut w = BufWriter::new(&mut b);
        write_meta(&mut w).unwrap();
        let s = w.as_str();
        assert_eq!(s.matches("\"/mixes/{m}/sends/{i}/gain_db\"").count(), 1);
        assert!(s.contains(
            "\"path\":\"/carriers/{c}/freq_khz\",\"type\":\"int\",\"rw\":true,\"disruptive\":true"
        ));
        let mut r = crate::json::Reader::new(s);
        r.skip().unwrap();
        assert!(r.done());
    }
}
