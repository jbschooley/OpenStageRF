// SPDX-License-Identifier: AGPL-3.0-or-later
//! Presets (API.md §1.13, `docs/ui/RADIO_CODEC_UI.md` §6): the whole setup under a name, the air
//! settings of every carrier (link mode, mixes in slot order with widths, Deactivated, on/off,
//! frequency and pick) and the live part of every mix (name, route, level, mute).
//!
//! - `preset_store {name}` captures the applied setup ([`Preset::capture`]); `preset_delete {id}`.
//! - `preset_recall {id, frequencies}` stages it ([`stage`]): the air settings under `/air`
//!   (the frequencies and picks only with `frequencies: true`, the default keeps the ones on
//!   air), and the live part waits in `/air` too (`/air/preset`), so `apply` puts the whole
//!   preset on air and `discard` drops all of it.  Nothing is applied by the recall itself.
//!
//! Stored by stable ids, never by table positions (API.md §9): the link mode's
//! [`osrf_link_mode::PresetId`], mix ids, API input ids (C5), and a pick as the channel plan's
//! words (`Selection::to_words`: a regenerated table keeps the channel or drops the pick, it
//! never lands elsewhere).  [`Preset::encode`] is the record a rack stores (fixed size,
//! [`RECORD_BYTES`]).
//!
//! On a target the functions are in `.text.osrf_tcm.*` sections: the VisionCB M4 links the rest
//! of this crate into its OCRAM slice by mangled name, and these into its code TCM (room there,
//! none left in the slice).

use crate::*;
use crate::tree::{Field, Leaf, Node};
use osrf_mix_layout::{Entries, Mix as Entry, Width as LWidth};

/// Presets a rack keeps.
pub const MAX_PRESETS: usize = 8;
/// Bytes of a stored preset ([`Preset::encode`]).
pub const RECORD_BYTES: usize = 1 + NAME_LEN + MAX_CARRIERS * CARRIER_BYTES + MAX_MIXES * MIX_BYTES;
const CARRIER_BYTES: usize = 1 + 4 + 1 + 8 + 1 + 1 + 2 * osrf_mix_layout::MAX;
const MIX_BYTES: usize = MIX_NAME_LEN + 2 + 2 + 1;
const VERSION: u8 = 1;
const NONE: u8 = 255;

/// One carrier's air settings in a preset.
#[derive(Clone, Debug, PartialEq)]
pub struct PresetCarrier {
    pub rf_on: bool,
    pub freq_khz: u32,
    /// The channel-plan pick as `Selection::to_words`, if the carrier had one.
    pub pick: Option<[u32; 2]>,
    /// The link mode's stable id (`osrf_link_mode::LinkMode::id`).
    pub mode: osrf_link_mode::PresetId,
    /// Active mixes in slot order, then the Deactivated ones.
    pub entries: Entries,
}

/// One mix's live part in a preset.
#[derive(Clone, Debug, PartialEq)]
pub struct PresetMix {
    /// Space padded; all spaces = no name kept.
    pub name: [u8; MIX_NAME_LEN],
    pub route: crate::air::Route,
    pub gain: Db10,
    pub mute: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    pub name: Name,
    pub carriers: [PresetCarrier; MAX_CARRIERS],
    pub mixes: [PresetMix; MAX_MIXES],
}

/// What a client sees of a preset (`/presets/{k}`).
#[derive(Clone, Debug, PartialEq)]
pub struct PresetInfo {
    pub id: u8,
    pub name: Name,
    /// The first radio's link mode name (one mode for every radio, RADIO_CODEC_UI.md §1).
    pub mode: &'static str,
    pub freq_khz: [u32; MAX_CARRIERS],
}

impl Preset {
    /// The applied setup (what `preset_store` keeps).
    #[cfg_attr(target_os = "none", link_section = ".text.osrf_tcm.preset_capture")]
    pub fn capture(st: &State, name: Name) -> Preset {
        Preset {
            name,
            carriers: core::array::from_fn(|c| {
                let car = &st.carriers[c];
                let mut entries = Entries::new();
                for (w, m) in car.layout.iter().zip(car.mixes.iter()) {
                    if let Some(id) = m {
                        let _ = entries.push(Entry { id: *id, width: lw(*w), active: true });
                    }
                }
                for e in &car.inactive {
                    let _ = entries.push(*e);
                }
                PresetCarrier {
                    rf_on: car.rf_on,
                    freq_khz: car.freq_khz,
                    pick: car.selection().map(|s| s.to_words()),
                    mode: car.mode().id,
                    entries,
                }
            }),
            mixes: core::array::from_fn(|m| {
                let x = &st.mixes[m];
                PresetMix {
                    name: osrf_link_mode::label::pad(x.name.as_str()).unwrap_or([b' '; MIX_NAME_LEN]),
                    route: crate::air::route(st, m).unwrap_or([None, None]),
                    gain: x.master_gain,
                    mute: x.master_mute,
                }
            }),
        }
    }

    #[cfg_attr(target_os = "none", link_section = ".text.osrf_tcm.preset_info")]
    pub fn info(&self, id: u8) -> PresetInfo {
        PresetInfo {
            id,
            name: self.name.clone(),
            mode: osrf_link_mode::by_id(self.carriers[0].mode).map_or("", |m| m.name),
            freq_khz: core::array::from_fn(|c| self.carriers[c].freq_khz),
        }
    }

    /// The stored record.
    #[cfg_attr(target_os = "none", link_section = ".text.osrf_tcm.preset_encode")]
    pub fn encode(&self) -> [u8; RECORD_BYTES] {
        let mut b = [0u8; RECORD_BYTES];
        b[0] = VERSION;
        let n = self.name.len().min(NAME_LEN);
        b[1..1 + n].copy_from_slice(&self.name.as_bytes()[..n]);
        let mut k = 1 + NAME_LEN;
        for c in &self.carriers {
            b[k] = c.rf_on as u8;
            b[k + 1..k + 5].copy_from_slice(&c.freq_khz.to_le_bytes());
            if let Some(w) = c.pick {
                b[k + 5] = 1;
                b[k + 6..k + 10].copy_from_slice(&w[0].to_le_bytes());
                b[k + 10..k + 14].copy_from_slice(&w[1].to_le_bytes());
            }
            b[k + 14] = c.mode;
            b[k + 15] = c.entries.len() as u8;
            for (j, e) in c.entries.iter().enumerate() {
                b[k + 16 + 2 * j] = e.id;
                b[k + 17 + 2 * j] = (e.width == LWidth::Stereo) as u8 | (e.active as u8) << 1;
            }
            k += CARRIER_BYTES;
        }
        for m in &self.mixes {
            b[k..k + MIX_NAME_LEN].copy_from_slice(&m.name);
            k += MIX_NAME_LEN;
            for side in m.route {
                b[k] = side.map_or(NONE, |i| i as u8);
                k += 1;
            }
            b[k..k + 2].copy_from_slice(&m.gain.to_le_bytes());
            b[k + 2] = m.mute as u8;
            k += 3;
        }
        b
    }

    /// A stored record; `None` when it is not one (another version, a bad name or count).
    #[cfg_attr(target_os = "none", link_section = ".text.osrf_tcm.preset_decode")]
    pub fn decode(b: &[u8]) -> Option<Preset> {
        if b.len() != RECORD_BYTES || b[0] != VERSION {
            return None;
        }
        let raw = &b[1..1 + NAME_LEN];
        let end = raw.iter().position(|&x| x == 0).unwrap_or(NAME_LEN);
        let name = Name::try_from(core::str::from_utf8(&raw[..end]).ok()?).ok()?;
        let mut k = 1 + NAME_LEN;
        let mut carriers: heapless::Vec<PresetCarrier, MAX_CARRIERS> = heapless::Vec::new();
        for _ in 0..MAX_CARRIERS {
            let word = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
            let n = b[k + 15] as usize;
            if n > osrf_mix_layout::MAX || b[k] > 1 || b[k + 5] > 1 {
                return None;
            }
            let mut entries = Entries::new();
            for j in 0..n {
                let (id, f) = (b[k + 16 + 2 * j], b[k + 17 + 2 * j]);
                if id as usize >= MAX_MIXES || f > 3 {
                    return None;
                }
                let _ = entries.push(Entry { id, width: if f & 1 == 1 { LWidth::Stereo } else { LWidth::Mono }, active: f & 2 == 2 });
            }
            let _ = carriers.push(PresetCarrier {
                rf_on: b[k] == 1,
                freq_khz: word(k + 1),
                pick: (b[k + 5] == 1).then(|| [word(k + 6), word(k + 10)]),
                mode: b[k + 14],
                entries,
            });
            k += CARRIER_BYTES;
        }
        let mut mixes: heapless::Vec<PresetMix, MAX_MIXES> = heapless::Vec::new();
        for _ in 0..MAX_MIXES {
            let mut name = [b' '; MIX_NAME_LEN];
            name.copy_from_slice(&b[k..k + MIX_NAME_LEN]);
            k += MIX_NAME_LEN;
            let side = |x: u8| (x != NONE).then_some(x as usize).filter(|&i| i < MAX_INPUTS);
            let route = [side(b[k]), side(b[k + 1])];
            k += 2;
            let _ = mixes.push(PresetMix { name, route, gain: i16::from_le_bytes([b[k], b[k + 1]]), mute: b[k + 2] == 1 });
            k += 3;
        }
        Some(Preset { name, carriers: carriers.into_array().ok()?, mixes: mixes.into_array().ok()? })
    }
}

fn lw(w: Width) -> LWidth {
    match w {
        Width::Stereo => LWidth::Stereo,
        Width::Mono => LWidth::Mono,
    }
}

/// `preset_recall`: the preset's air settings staged under `/air` (its frequencies and picks
/// only with `frequencies`), its live part kept for `apply`.  Checked as any staged edit
/// ([`crate::apply::check_carriers`]); refused while locked.  A link mode this build does not
/// know, a carrier without a radio now, or a pick its tables no longer have keep the carrier's
/// current value for that part.
#[cfg_attr(target_os = "none", link_section = ".text.osrf_tcm.preset_stage")]
pub fn stage(st: &mut State, id: u8, p: &Preset, frequencies: bool) -> Result<crate::apply::Applied, crate::apply::Error> {
    use crate::apply::{Code, Error};
    if st.air.lock {
        return Err(crate::air::locked());
    }
    let mut next: [Carrier; MAX_CARRIERS] = core::array::from_fn(|c| st.staged(c).clone());
    for (c, (car, pc)) in next.iter_mut().zip(p.carriers.iter()).enumerate() {
        if st.carriers[c].radio.is_none() {
            continue;
        }
        car.rf_on = pc.rf_on;
        if let Some(i) = LINK_MODES.iter().position(|m| m.id == pc.mode) {
            car.link_mode = i as u8;
        }
        car.layout.clear();
        car.mixes.clear();
        car.inactive.clear();
        for e in &pc.entries {
            if e.active {
                let _ = car.layout.push(match e.width {
                    LWidth::Stereo => Width::Stereo,
                    LWidth::Mono => Width::Mono,
                });
                let _ = car.mixes.push(Some(e.id));
            } else {
                let _ = car.inactive.push(*e);
            }
        }
        if frequencies {
            car.freq_khz = pc.freq_khz;
            let pick = pc
                .pick
                .and_then(osrf_chanplan_tables::Selection::from_words)
                .filter(|s| Some(s.table_index()) == car.table_index());
            car.group = pick.map(|s| s.group_index());
            car.channel = pick.map(|s| s.channel_index());
        }
    }
    crate::apply::check_carriers(&next, Node::AirCarrier).map_err(|e| Error { message: if e.code == Code::Conflict { "this preset does not fit the radios as they are now" } else { e.message }, ..e })?;
    for (c, car) in next.into_iter().enumerate() {
        let mut have = st.carriers[c].clone();
        crate::air::copy_air(&mut have, &car);
        st.air.carriers[c] = have;
    }
    st.air.dirty = true;
    st.air.preset = Some((id, p.mixes.clone()));
    let mut a = crate::apply::Applied::default();
    crate::air::air_leaves(&mut a);
    a.push(Leaf { node: Node::Air, field: Field::Preset });
    st.rev = st.rev.wrapping_add(1);
    Ok(a)
}

/// What a preset action needs done.
#[derive(Debug)]
pub enum Op {
    /// `preset_recall`: staged (the leaves that moved).
    Staged(crate::apply::Applied),
    /// `preset_store`: keep `preset` as preset `slot`.
    Store { slot: u8, preset: Preset },
    /// `preset_delete`.
    Delete { slot: u8 },
}

/// A preset action by name (`preset_store {name}`, `preset_recall {id, frequencies}`,
/// `preset_delete {id}`); `None` for another action.  `load` reads a kept preset.  The store and
/// delete are the caller's to carry out (the mock in memory, a rack through its settings
/// store), followed by [`set_info`].
#[cfg_attr(target_os = "none", link_section = ".text.osrf_tcm.preset_action")]
pub fn action(st: &mut State, name: &str, args: &str, load: &mut dyn FnMut(u8) -> Option<Preset>) -> Option<Result<Op, crate::apply::Error>> {
    use crate::apply::{Code, Error};
    if !matches!(name, "preset_store" | "preset_recall" | "preset_delete") {
        return None;
    }
    let mut id: Option<f32> = None;
    let mut label: Option<Name> = None;
    let mut frequencies = false;
    if !args.trim().is_empty() {
        let r = crate::json::Reader::new(args).object::<16>(|k, r| {
            match k {
                "id" => id = Some(r.number()?),
                "name" => label = Some(r.string()?),
                "frequencies" => frequencies = r.value()? == crate::json::Value::Bool(true),
                _ => {
                    r.skip()?;
                }
            }
            Ok(())
        });
        if r.is_err() {
            return Some(Err(Error::new(Code::BadJson, None, "args: {id, name (16 bytes at most), frequencies}")));
        }
    }
    let slot = id.filter(|n| *n >= 0.0 && *n < MAX_PRESETS as f32 && whole(*n)).map(|n| n as u8);
    let kept = |st: &State, s: u8| st.presets.iter().any(|p| p.id == s);
    Some(match name {
        "preset_store" => {
            let name = label.filter(|n| !n.trim().is_empty());
            match (0..MAX_PRESETS as u8).find(|s| !kept(st, *s)) {
                None => Err(Error::new(Code::Range, None, "every preset slot is in use: delete one first")),
                Some(slot) => {
                    let name = name.unwrap_or_else(|| {
                        let mut n = Name::new();
                        let _ = core::fmt::Write::write_fmt(&mut n, format_args!("Preset {}", slot + 1));
                        n
                    });
                    Ok(Op::Store { slot, preset: Preset::capture(st, name) })
                }
            }
        }
        _ => match slot.filter(|s| kept(st, *s)) {
            None => Err(Error::new(Code::BadPath, None, "no such preset")),
            Some(slot) if name == "preset_delete" => Ok(Op::Delete { slot }),
            Some(slot) => match load(slot) {
                None => Err(Error::new(Code::NotApplied, None, "that preset could not be read")),
                Some(p) => stage(st, slot, &p, frequencies).map(Op::Staged),
            },
        },
    })
}

/// Preset `slot` is now `p` (or gone): `/presets` follows.  Bumps `rev`; clients refetch the list.
#[cfg_attr(target_os = "none", link_section = ".text.osrf_tcm.preset_set_info")]
pub fn set_info(st: &mut State, slot: u8, p: Option<&Preset>) -> crate::apply::Applied {
    st.presets.retain(|x| x.id != slot);
    if let Some(p) = p {
        let at = st.presets.iter().position(|x| x.id > slot).unwrap_or(st.presets.len());
        let _ = st.presets.insert(at, p.info(slot));
    }
    st.rev = st.rev.wrapping_add(1);
    crate::apply::Applied { leaves: heapless::Vec::new(), reload: true }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_round_trips() {
        let mut st = State::new();
        st.carriers[0].radio = Some(si4463_radio());
        st.mixes[1].name = name("Drums");
        st.mixes[1].master_gain = -65;
        st.mixes[1].sends = crate::air::sends_of([Some(0), Some(1)]);
        let p = Preset::capture(&st, name("Band B"));
        assert_eq!(p.mixes[1].route, [Some(0), Some(1)]);
        let b = p.encode();
        assert_eq!(b.len(), RECORD_BYTES);
        assert!(RECORD_BYTES <= 400, "{RECORD_BYTES}");
        assert_eq!(Preset::decode(&b), Some(p.clone()));
        let mut bad = b;
        bad[0] = 9;
        assert_eq!(Preset::decode(&bad), None);
        assert_eq!(p.info(3).mode, "standard");
    }
}
