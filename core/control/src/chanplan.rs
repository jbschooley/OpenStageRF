// SPDX-License-Identifier: AGPL-3.0-or-later
//! Channel plans in the control API (API.md §1.7, §2.5; `docs/rf/channel_plan.md` §7).
//!
//! The groups and channels are host-generated tables (`osrf-chanplan-tables`); the rack runs no
//! coordination maths.  Each carrier's radio picks its own channel; the operator picks it,
//! and nothing here picks one.  What this module adds is lookups: the warnings for the
//! carriers as they are ([`warnings`]) and, for a client choosing, the advice for every channel of
//! a carrier's table against the other carriers ([`write_carrier_plan`]).  A warning never
//! changes what the rack transmits and never refuses a pick: the same channel on
//! both radios and an incompatible pair are allowed.

use crate::json::write_str;
use crate::*;
use core::fmt::{self, Write};
use osrf_chanplan_tables::{GroupKind, PairAdvice, ProfileTable, FLOOR_KHZ, REGIONS, TABLES};

/// One warning about a carrier, or about a candidate channel against another carrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Note {
    /// The carrier's radio has no channel-plan table in the carrier's region.
    NoTable,
    /// The frequency is not a channel of the carrier's table (entered by hand): its pairs are not
    /// checked.
    NotInTable,
    /// The same frequency as carrier `with` (allowed).
    SameChannel { with: u8 },
    /// Fails the table's compatibility check with carrier `with`; `margin_khz` is the worst
    /// margin (negative).
    Incompatible { with: u8, margin_khz: i16 },
    /// Not checked against carrier `with`: one of the two frequencies is not a table channel.
    Unchecked { with: u8 },
    /// Carrier `with` uses another table (another radio profile or region): no table covers the
    /// pair.
    OtherTable { with: u8 },
}

impl Note {
    pub fn code(self) -> &'static str {
        match self {
            Note::NoTable => "no_table",
            Note::NotInTable => "not_in_table",
            Note::SameChannel { .. } => "same_channel",
            Note::Incompatible { .. } => "incompatible",
            Note::Unchecked { .. } => "unchecked",
            Note::OtherTable { .. } => "other_table",
        }
    }

    /// `{"code":"incompatible","carrier":1,"margin_khz":-300}`
    pub fn write_json<W: Write>(self, w: &mut W) -> fmt::Result {
        write!(w, "{{\"code\":\"{}\"", self.code())?;
        match self {
            Note::SameChannel { with } | Note::Unchecked { with } | Note::OtherTable { with } => {
                write!(w, ",\"carrier\":{with}")?
            }
            Note::Incompatible { with, margin_khz } => {
                write!(w, ",\"carrier\":{with},\"margin_khz\":{margin_khz}")?
            }
            Note::NoTable | Note::NotInTable => {}
        }
        w.write_char('}')
    }
}

/// Advice for carrier `c` on `khz` against carrier `d` as it is now; `None` when compatible or
/// when either slot has no radio.
pub fn pair_note(st: &State, c: usize, khz: u32, d: usize) -> Option<Note> {
    let (a, b) = (&st.carriers[c], &st.carriers[d]);
    if c == d || a.radio.is_none() || b.radio.is_none() {
        return None;
    }
    let with = d as u8;
    let (Some(ta), Some(tb)) = (a.table_index(), b.table_index()) else {
        return Some(Note::Unchecked { with });
    };
    if ta != tb {
        return Some(Note::OtherTable { with });
    }
    match TABLES[ta as usize].pair(khz, b.freq_khz) {
        PairAdvice::SameChannel => Some(Note::SameChannel { with }),
        PairAdvice::Compatible => None,
        PairAdvice::Incompatible { margin_khz } => Some(Note::Incompatible { with, margin_khz }),
        PairAdvice::NotInTable => Some(Note::Unchecked { with }),
    }
}

/// The warnings of carrier `c` as it is now, in a fixed order: its own (no table, not in the
/// table), then one per other carrier.
pub fn warnings(st: &State, c: usize, f: &mut dyn FnMut(Note)) {
    let car = &st.carriers[c];
    if car.radio.is_none() {
        return;
    }
    match car.table() {
        None => f(Note::NoTable),
        Some(t) if t.channel_index(car.freq_khz).is_none() => f(Note::NotInTable),
        Some(_) => {}
    }
    for d in 0..MAX_CARRIERS {
        if let Some(n) = pair_note(st, c, car.freq_khz, d) {
            f(n);
        }
    }
}

/// `/carriers/{c}/warnings`: a JSON array of [`Note`]s.
pub fn write_warnings<W: Write>(st: &State, c: usize, w: &mut W) -> fmt::Result {
    w.write_char('[')?;
    let mut first = true;
    let mut res = Ok(());
    warnings(st, c, &mut |n| {
        if res.is_err() {
            return;
        }
        res = (|| {
            if !first {
                w.write_char(',')?;
            }
            first = false;
            n.write_json(w)
        })();
    });
    res?;
    w.write_char(']')
}

/// `/carriers/{c}/channel_label`: `"G1 ch1"`, or null without a pick.
pub fn write_label<W: Write>(st: &State, c: usize, w: &mut W) -> fmt::Result {
    match st.carriers[c].selection() {
        Some(s) => write!(w, "\"{}\"", s.label()),
        None => w.write_str("null"),
    }
}

fn kind_str(k: GroupKind) -> &'static str {
    k.label()
}

fn write_list<W: Write, T: fmt::Display>(w: &mut W, xs: &[T]) -> fmt::Result {
    w.write_char('[')?;
    for (k, x) in xs.iter().enumerate() {
        if k > 0 {
            w.write_char(',')?;
        }
        write!(w, "{x}")?;
    }
    w.write_char(']')
}

/// `"region":..,"profile":..,"radio_profile":..,"occupied_khz":..,"provisional":..`
fn write_table_head<W: Write>(t: &ProfileTable, w: &mut W) -> fmt::Result {
    w.write_str("\"region\":")?;
    write_str(w, t.region)?;
    w.write_str(",\"profile\":")?;
    write_str(w, t.profile)?;
    w.write_str(",\"radio_profile\":")?;
    write_str(w, t.radio_profile)?;
    write!(
        w,
        ",\"occupied_khz\":{},\"provisional\":{}",
        t.occupied_khz, t.provisional
    )
}

/// `GET /api/v1/chanplan`: every table this build carries, as the host tool wrote them.
///
/// ```jsonc
/// {"floor_khz":470000,"regions":["us_part15","us_part74_part15"],"tables":[
///   {"region":"us_part15","profile":"si4463_dual_gapless","radio_profile":"si4463_dual_1m",
///    "occupied_khz":1300,"provisional":false,
///    "groups":[{"name":"G1","kind":"band","tv_channels":[14,18,20,22],
///               "channels_khz":[472000,475250,495400,511350,523150]},..],
///    "incompatible":[[474000,475250,-350],..]}]}      // [a_khz, b_khz, margin_khz]
/// ```
pub fn write_tables<W: Write>(w: &mut W) -> fmt::Result {
    write!(w, "{{\"floor_khz\":{FLOOR_KHZ},\"regions\":[")?;
    for (k, r) in REGIONS.iter().enumerate() {
        if k > 0 {
            w.write_char(',')?;
        }
        write_str(w, r)?;
    }
    w.write_str("],\"tables\":[")?;
    for (k, t) in TABLES.iter().enumerate() {
        if k > 0 {
            w.write_char(',')?;
        }
        w.write_char('{')?;
        write_table_head(t, w)?;
        w.write_str(",\"groups\":[")?;
        for (gi, g) in t.groups.iter().enumerate() {
            if gi > 0 {
                w.write_char(',')?;
            }
            w.write_str("{\"name\":")?;
            write_str(w, g.name)?;
            write!(w, ",\"kind\":\"{}\",\"tv_channels\":", kind_str(g.kind))?;
            write_list(w, g.tv_channels)?;
            w.write_str(",\"channels_khz\":")?;
            write_list(w, g.channels_khz)?;
            w.write_char('}')?;
        }
        w.write_str("],\"incompatible\":[")?;
        for (ci, c) in t.incompatible.iter().enumerate() {
            if ci > 0 {
                w.write_char(',')?;
            }
            write!(
                w,
                "[{},{},{}]",
                t.channels_khz[c.a as usize], t.channels_khz[c.b as usize], c.margin_khz
            )?;
        }
        w.write_str("]}")?;
    }
    w.write_str("]}")
}

/// `GET /api/v1/chanplan?carrier=c`: the groups and channels of carrier `c`'s table, each
/// channel with the advice it would get against the other carriers as they are now, and the
/// carrier's current pick.  Display data for a client choosing; picking is a write to
/// `/carriers/{c}/group` + `/carriers/{c}/channel`.
///
/// ```jsonc
/// {"carrier":0,"freq_khz":472000,"group":"G1","channel":0,"floor_khz":470000,
///  "region":"us_part15","profile":"si4463_dual_gapless",...,      // null profile: no table
///  "groups":[{"name":"G1","kind":"band","tv_channels":[14,18,20,22],
///             "channels":[{"khz":472000,"notes":[]},
///                         {"khz":475250,"notes":[{"code":"same_channel","carrier":1}]},..]},..]}
/// ```
pub fn write_carrier_plan<W: Write>(st: &State, c: usize, w: &mut W) -> fmt::Result {
    let car = &st.carriers[c];
    write!(w, "{{\"carrier\":{c},\"freq_khz\":{}", car.freq_khz)?;
    let sel = car.selection();
    match sel {
        Some(s) => {
            w.write_str(",\"group\":")?;
            write_str(w, s.group().name)?;
            write!(w, ",\"channel\":{}", s.channel_index())?;
        }
        None => w.write_str(",\"group\":null,\"channel\":null")?,
    }
    write!(w, ",\"floor_khz\":{FLOOR_KHZ},")?;
    let Some(t) = car.table() else {
        w.write_str("\"region\":")?;
        write_str(w, car.region_name())?;
        return w.write_str(",\"profile\":null,\"groups\":[]}");
    };
    write_table_head(t, w)?;
    w.write_str(",\"groups\":[")?;
    for (gi, g) in t.groups.iter().enumerate() {
        if gi > 0 {
            w.write_char(',')?;
        }
        w.write_str("{\"name\":")?;
        write_str(w, g.name)?;
        write!(w, ",\"kind\":\"{}\",\"tv_channels\":", kind_str(g.kind))?;
        write_list(w, g.tv_channels)?;
        w.write_str(",\"channels\":[")?;
        for (ci, &khz) in g.channels_khz.iter().enumerate() {
            if ci > 0 {
                w.write_char(',')?;
            }
            write!(w, "{{\"khz\":{khz},\"notes\":[")?;
            let mut first = true;
            for d in 0..MAX_CARRIERS {
                if let Some(n) = pair_note(st, c, khz, d) {
                    if !first {
                        w.write_char(',')?;
                    }
                    first = false;
                    n.write_json(w)?;
                }
            }
            w.write_str("]}")?;
        }
        w.write_str("]}")?;
    }
    w.write_str("]}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::BufWriter;

    fn two() -> State {
        let mut st = State::new();
        st.carriers[0].radio = Some(si4463_radio());
        st.carriers[1].radio = Some(si4463_radio());
        st
    }
    fn notes(st: &State, c: usize) -> heapless::Vec<Note, 4> {
        let mut v = heapless::Vec::new();
        warnings(st, c, &mut |n| {
            let _ = v.push(n);
        });
        v
    }

    #[test]
    fn warnings_follow_the_pair_advice() {
        let mut st = two();
        // Two channels of G1: compatible, no warnings.
        st.carriers[0].freq_khz = 472_000;
        st.carriers[1].freq_khz = 475_250;
        assert!(notes(&st, 0).is_empty() && notes(&st, 1).is_empty());
        // Both on one channel: allowed, a warning on each.
        st.carriers[1].freq_khz = 472_000;
        assert_eq!(&notes(&st, 0)[..], &[Note::SameChannel { with: 1 }]);
        assert_eq!(&notes(&st, 1)[..], &[Note::SameChannel { with: 0 }]);
        // 475.250 (G1) and 474.000 (G2): channels of different groups that fail the check.
        st.carriers[0].freq_khz = 475_250;
        st.carriers[1].freq_khz = 474_000;
        assert_eq!(
            &notes(&st, 0)[..],
            &[Note::Incompatible {
                with: 1,
                margin_khz: -350
            }]
        );
        // A hand-entered frequency: not in the table, and its pairs are not checked.
        st.carriers[1].freq_khz = 471_552;
        assert_eq!(
            &notes(&st, 1)[..],
            &[Note::NotInTable, Note::Unchecked { with: 0 }]
        );
        assert_eq!(&notes(&st, 0)[..], &[Note::Unchecked { with: 1 }]);
        // No radio in slot 1: nothing to compare with.
        st.carriers[1].radio = None;
        assert!(notes(&st, 0).is_empty() && notes(&st, 1).is_empty());
    }

    #[test]
    fn a_radio_without_a_table_or_on_another_table() {
        let mut st = two();
        st.carriers[0].freq_khz = 472_000;
        st.carriers[1].freq_khz = 475_250;
        st.carriers[1].radio.as_mut().unwrap().plan_profile = "si4463_narrow";
        assert_eq!(&notes(&st, 0)[..], &[Note::OtherTable { with: 1 }]);
        st.carriers[1].radio.as_mut().unwrap().plan_profile = "";
        assert_eq!(
            &notes(&st, 1)[..],
            &[Note::NoTable, Note::Unchecked { with: 0 }]
        );
    }

    #[test]
    fn json_shapes() {
        let mut st = two();
        st.carriers[0].freq_khz = 472_000;
        st.carriers[1].freq_khz = 472_000;
        let mut b = [0u8; 256];
        let mut w = BufWriter::new(&mut b);
        write_warnings(&st, 0, &mut w).unwrap();
        assert_eq!(w.as_str(), r#"[{"code":"same_channel","carrier":1}]"#);

        let mut b = vec_buf();
        let mut w = BufWriter::new(&mut b);
        write_carrier_plan(&st, 1, &mut w).unwrap();
        let s = w.as_str();
        assert!(s.starts_with(r#"{"carrier":1,"freq_khz":472000,"group":null,"channel":null,"floor_khz":470000,"region":"us_part15","profile":"si4463_dual_gapless""#), "{s}");
        assert!(s.contains(r#"{"khz":472000,"notes":[{"code":"same_channel","carrier":0}]}"#));
        assert!(s.contains(r#"{"khz":475250,"notes":[]}"#));
        let mut r = crate::json::Reader::new(s);
        r.skip().unwrap();
        assert!(r.done());

        let mut b = vec_buf();
        let mut w = BufWriter::new(&mut b);
        write_tables(&mut w).unwrap();
        let s = w.as_str();
        assert!(s.starts_with(
            r#"{"floor_khz":470000,"regions":["us_part15","us_part74_part15"],"tables":[{"region":"us_part15""#
        ));
        assert!(s.contains(r#"{"name":"G1","kind":"band","tv_channels":[14,18,20,22],"channels_khz":[472000,475250,495400,511350,523150]}"#));
        assert!(s.contains("[474000,475250,-350]"));
        let mut r = crate::json::Reader::new(s);
        r.skip().unwrap();
        assert!(r.done());
    }

    /// GET /api/v1/chanplan with every table is ~53 KB (14 tables, 2026-10-16): room to grow.
    fn vec_buf() -> [u8; 131072] {
        [0u8; 131072]
    }
}
