// SPDX-License-Identifier: AGPL-3.0-or-later
//! The staged air settings (`/air`, API.md §1.12) and a mix's route (`/mixes/{m}/route`).
//!
//! Air settings are what changes the air: a carrier's link mode, its mixes in slot order with
//! their widths, its Deactivated list, its frequency or channel pick, and its on/off.  A client
//! edits them under `/air/carriers/{c}/...` (one draft shared by every client, held by the API
//! server, never stored); `apply` puts them on air, `discard` drops them, `undo` stages what was
//! on air before the last `apply` (`docs/ui/RADIO_CODEC_UI.md` §4.1).  The show lock
//! (`/air/lock`, on at boot) refuses edits and `apply`.  Names, routes, levels and mutes stay
//! live (no apply).
//!
//! Rules the API keeps here (from RADIO_CODEC_UI.md): nothing is re-packed or
//! moved to Deactivated unless the operator asks (an edit that does not fit is refused);
//! the operator picks every frequency, nothing retunes by itself, and `apply` is explicit.
//!
//! [`step`] is how `apply` reaches the air: the next group of differences between the staged
//! and the applied carriers as one `changes` object of the ordinary write path, so the host
//! model applies it as any PATCH and the rack (`rack_sync`) sends it as its usual requests.  The
//! groups go one at a time because the rack takes nothing else while a layout change is pending:
//! first every carrier's layout (mode, mixes, Deactivated), then the frequencies, then on/off.

use crate::json::write_str;
use crate::tree::{write_leaf, Field, Leaf, Node};
use crate::*;
use core::fmt::{self, Write};

/// A stereo mix's two sides, or a mono mix's one or two summed inputs: API input ids.
pub type Route = [Option<usize>; 2];

/// Mix `m`'s sends as a route: none on, one centred (both sides), or two at 0 dB hard left and
/// right (a mono mix plays the pair summed).  `None` when the sends are a matrix (levels, more
/// inputs) no route describes.
pub fn route(st: &State, m: usize) -> Option<Route> {
    let mut on: heapless::Vec<(usize, Send), 2> = heapless::Vec::new();
    for (i, s) in st.mixes[m].sends.iter().enumerate() {
        if s.gain > DB_OFF && !s.mute {
            if s.gain != 0 || on.push((i, *s)).is_err() {
                return None;
            }
        }
    }
    match on.as_slice() {
        [] => Some([None, None]),
        [(a, s)] if s.pan == 0 => Some([Some(*a), Some(*a)]),
        [(a, sa), (b, sb)] if sa.pan == -100 && sb.pan == 100 => Some([Some(*a), Some(*b)]),
        [(a, sa), (b, sb)] if sa.pan == 100 && sb.pan == -100 => Some([Some(*b), Some(*a)]),
        _ => None,
    }
}

/// The sends a route stands for (the inverse of [`route`]): a route with one side empty plays
/// its one input on both.
pub fn sends_of(r: Route) -> [Send; MAX_INPUTS] {
    let off = Send { gain: DB_OFF, pan: 0, mute: false };
    let mut sends = [off; MAX_INPUTS];
    let on = |pan| Send { gain: 0, pan, mute: false };
    match r {
        [None, None] => {}
        [Some(a), None] | [None, Some(a)] => sends[a] = on(0),
        [Some(a), Some(b)] if a == b => sends[a] = on(0),
        [Some(a), Some(b)] => {
            sends[a] = on(-100);
            sends[b] = on(100);
        }
    }
    sends
}

/// Whether `leaf` is an air setting a client stages (`/air/carriers/{c}/...`, writable).
pub fn staged_leaf(leaf: Leaf) -> bool {
    matches!(leaf.node, Node::AirCarrier(_))
}

/// The carriers' air fields as a staged edit or an apply moves them; the rest of a carrier
/// (its radio, fault, region, power) stays the applied one.
pub fn copy_air(to: &mut Carrier, from: &Carrier) {
    to.rf_on = from.rf_on;
    to.freq_khz = from.freq_khz;
    to.group = from.group;
    to.channel = from.channel;
    to.link_mode = from.link_mode;
    to.layout = from.layout.clone();
    to.mixes = from.mixes.clone();
    to.inactive = from.inactive.clone();
}

/// Which group of differences [`step`] wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Layout,
    Frequency,
    OnOff,
    /// A recalled preset's live part: names, routes, levels and mutes of the mixes on air.
    Live,
}

fn layout_differs(a: &Carrier, b: &Carrier) -> bool {
    a.link_mode != b.link_mode || a.layout != b.layout || a.mixes != b.mixes || a.inactive != b.inactive
}

fn freq_differs(a: &Carrier, b: &Carrier) -> bool {
    a.freq_khz != b.freq_khz || a.group != b.group || a.channel != b.channel
}

fn entry(w: &mut crate::json::BufWriter<'_>, first: &mut bool, c: usize, f: Field) -> fmt::Result {
    if !*first {
        w.write_char(',')?;
    }
    *first = false;
    write!(w, "\"/carriers/{c}/{}\":", f.key())
}

/// Writes the next group of staged changes as a `changes` object into `w`; `None` when the
/// staged settings are on air (or nothing is staged).
///
/// Into a [`crate::json::BufWriter`] only: the leaf writer is generic, and one more writer type
/// would put a second copy of it in the M4's slice.
pub fn step(st: &State, w: &mut crate::json::BufWriter<'_>) -> Result<Option<Step>, fmt::Error> {
    if !st.air.dirty && st.air.preset.is_none() {
        return Ok(None);
    }
    let staged = |c: usize| &st.air.carriers[c];
    let mut first = true;
    let which = if (0..MAX_CARRIERS).any(|c| layout_differs(staged(c), &st.carriers[c])) {
        w.write_char('{')?;
        for c in (0..MAX_CARRIERS).filter(|&c| layout_differs(staged(c), &st.carriers[c])) {
            let leaf = |field| Leaf { node: Node::AirCarrier(c as u8), field };
            for f in [Field::LinkMode, Field::Layout, Field::Mixes, Field::InactiveLayout, Field::InactiveMixes] {
                entry(w, &mut first, c, f)?;
                write_leaf(st, leaf(f), w)?;
            }
        }
        Step::Layout
    } else if (0..MAX_CARRIERS).any(|c| freq_differs(staged(c), &st.carriers[c])) {
        w.write_char('{')?;
        for c in (0..MAX_CARRIERS).filter(|&c| freq_differs(staged(c), &st.carriers[c])) {
            let car = staged(c);
            match car.selection() {
                // a pick: the group and the channel (the frequency follows from them)
                Some(s) => {
                    entry(w, &mut first, c, Field::Group)?;
                    write_str(w, s.group().name)?;
                    entry(w, &mut first, c, Field::Channel)?;
                    write!(w, "{}", s.channel_index())?;
                }
                None => {
                    entry(w, &mut first, c, Field::FreqKhz)?;
                    write!(w, "{}", car.freq_khz)?;
                }
            }
        }
        Step::Frequency
    } else if (0..MAX_CARRIERS).any(|c| staged(c).rf_on != st.carriers[c].rf_on) {
        w.write_char('{')?;
        for c in (0..MAX_CARRIERS).filter(|&c| staged(c).rf_on != st.carriers[c].rf_on) {
            entry(w, &mut first, c, Field::RfOn)?;
            w.write_str(if staged(c).rf_on { "true" } else { "false" })?;
        }
        Step::OnOff
    } else if let Some((_, mixes)) = &st.air.preset {
        // the mixes on air now (a rack changes no other mix's settings)
        let mut any = false;
        for (m, p) in mixes.iter().enumerate() {
            if st.mix_placement(m).is_none() {
                continue;
            }
            let x = &st.mixes[m];
            let name = core::str::from_utf8(&p.name).unwrap_or("").trim();
            let mut put = |w: &mut crate::json::BufWriter<'_>, f: &str| -> fmt::Result {
                w.write_char(if any { ',' } else { '{' })?;
                any = true;
                write!(w, "\"/mixes/{m}/{f}\":")
            };
            if !name.is_empty() && name != x.name.as_str() {
                put(w, "name")?;
                write_str(w, name)?;
            }
            if route(st, m) != Some(p.route) {
                put(w, "route")?;
                w.write_char('[')?;
                for (k, s) in p.route.iter().enumerate() {
                    if k > 0 {
                        w.write_char(',')?;
                    }
                    match s {
                        Some(i) => write!(w, "{i}")?,
                        None => w.write_str("null")?,
                    }
                }
                w.write_char(']')?;
            }
            if p.gain != x.master_gain {
                put(w, "master/gain_db")?;
                crate::json::write_db10(w, p.gain)?;
            }
            if p.mute != x.master_mute {
                put(w, "master/mute")?;
                w.write_str(if p.mute { "true" } else { "false" })?;
            }
        }
        if !any {
            return Ok(None);
        }
        Step::Live
    } else {
        return Ok(None);
    };
    w.write_char('}')?;
    Ok(Some(which))
}

/// The leaves an `apply`, `discard` or `undo` moves under `/air` (clients re-read the staged
/// carriers from them: without edits they are the applied ones).
pub fn air_leaves(a: &mut crate::apply::Applied) {
    for f in [Field::Dirty, Field::Undo, Field::Preset] {
        a.push(Leaf { node: Node::Air, field: f });
    }
    for c in 0..MAX_CARRIERS as u8 {
        for f in [
            Field::RfOn,
            Field::FreqKhz,
            Field::Group,
            Field::Channel,
            Field::ChannelLabel,
            Field::LinkMode,
            Field::Layout,
            Field::Mixes,
            Field::InactiveMixes,
            Field::InactiveLayout,
        ] {
            a.push(Leaf { node: Node::AirCarrier(c), field: f });
        }
    }
}

/// `discard`: the staged settings are the applied ones again.
pub fn discard(st: &mut State) -> crate::apply::Applied {
    let mut a = crate::apply::Applied::default();
    if st.air.dirty || st.air.preset.is_some() {
        st.air.dirty = false;
        st.air.preset = None;
        air_leaves(&mut a);
        st.rev = st.rev.wrapping_add(1);
    }
    a
}

/// `undo`: stages what was on air before the last `apply` (then `apply` puts it back).
pub fn undo(st: &mut State) -> Result<crate::apply::Applied, crate::apply::Error> {
    use crate::apply::{Code, Error};
    if st.air.lock {
        return Err(locked());
    }
    let Some(prev) = st.air.undo.clone() else {
        return Err(Error::new(Code::Conflict, None, "nothing to undo"));
    };
    for c in 0..MAX_CARRIERS {
        let mut car = st.carriers[c].clone();
        copy_air(&mut car, &prev[c]);
        st.air.carriers[c] = car;
    }
    st.air.dirty = true;
    st.air.preset = None;
    let mut a = crate::apply::Applied::default();
    air_leaves(&mut a);
    st.rev = st.rev.wrapping_add(1);
    Ok(a)
}

/// The show lock's refusal.
pub fn locked() -> crate::apply::Error {
    crate::apply::Error::new(
        crate::apply::Code::Locked,
        Some(Leaf { node: Node::Air, field: Field::Lock }),
        "air settings are locked (show lock): unlock them first",
    )
}

/// Before the first step of an `apply`: refused while locked; otherwise remembers what is on
/// air for `undo`.  `Ok(false)` when nothing is staged.
pub fn begin_apply(st: &mut State) -> Result<bool, crate::apply::Error> {
    if st.air.lock {
        return Err(locked());
    }
    if !st.air.dirty && st.air.preset.is_none() {
        return Ok(false);
    }
    st.air.undo = Some(st.carriers.clone());
    Ok(true)
}

/// After the last step: nothing staged any more.
pub fn end_apply(st: &mut State) -> crate::apply::Applied {
    st.air.dirty = false;
    st.air.preset = None;
    let mut a = crate::apply::Applied::default();
    air_leaves(&mut a);
    st.rev = st.rev.wrapping_add(1);
    a
}

/// Steps an `apply` takes at most (layout, frequency, on/off, a preset's live part, and one to
/// spare): a step the
/// rack applied differently would otherwise repeat for ever.
pub const MAX_STEPS: u8 = 5;

/// `GET /api/v1/link_modes?carrier=c`: the link modes this rack offers, in their fixed order
/// (never filtered or ranked by the mixes), each with the layouts carrier `c`'s
/// radio takes in it: one letter per position, `S` stereo, `M` mono, in slot order.  What a
/// client shows as a radio's slots and fit; [`crate::apply::check`] decides the same.
///
/// ```jsonc
/// {"carrier":0,"radio_profile":"si4463_dual_1m","modes":[
///   {"id":0,"name":"standard","label":"Standard","latency_us":2333,"measured_us":3410,
///    "measured":"2026-10-25 ...","layouts":["S","M","SS",..]},..]}
/// ```
///
/// `latency_us` is the design model ([`osrf_link_mode::LinkMode::latency_us`]); `measured_us`
/// the end-to-end figure measured on this rack's hardware ([`crate::State::measured`]), with
/// `measured` saying when and on what, both `null` for a mode not measured.
pub fn write_link_modes<W: Write>(st: &State, c: usize, w: &mut W) -> fmt::Result {
    let car = &st.carriers[c];
    let radio = car.radio_profile();
    write!(w, "{{\"carrier\":{c},\"radio_profile\":")?;
    write_str(w, radio.name)?;
    w.write_str(",\"modes\":[")?;
    for (k, m) in LINK_MODES.iter().enumerate() {
        if k > 0 {
            w.write_char(',')?;
        }
        write!(w, "{{\"id\":{},\"name\":", m.id)?;
        write_str(w, m.name)?;
        w.write_str(",\"label\":")?;
        write_str(w, m.label)?;
        write!(w, ",\"latency_us\":{},", m.latency_us())?;
        match st.measured.iter().find(|x| x.mode == m.name) {
            Some(x) => {
                write!(w, "\"measured_us\":{},\"measured\":", x.us)?;
                write_str(w, x.note)?;
            }
            None => w.write_str("\"measured_us\":null,\"measured\":null")?,
        }
        w.write_str(",\"layouts\":[")?;
        let mut first = true;
        for n in 1..=MAX_MIXES_PER_CARRIER {
            for mask in 0u32..(1 << n) {
                let mut layout: heapless::Vec<Width, MAX_MIXES_PER_CARRIER> = heapless::Vec::new();
                for p in 0..n {
                    let _ = layout.push(if mask >> (n - 1 - p) & 1 == 0 { Width::Stereo } else { Width::Mono });
                }
                if !osrf_link_mode::layouts::valid(m, &layout, radio) {
                    continue;
                }
                if !first {
                    w.write_char(',')?;
                }
                first = false;
                w.write_char('"')?;
                for x in &layout {
                    w.write_char(if *x == Width::Stereo { 'S' } else { 'M' })?;
                }
                w.write_char('"')?;
            }
        }
        w.write_str("]}")?;
    }
    w.write_str("]}")
}
