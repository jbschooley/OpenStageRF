// SPDX-License-Identifier: AGPL-3.0-or-later
//! Actions (API.md §2.4) and scenes (C11).
//!
//! Actions that only touch the state run here ([`run`]).  The rest (pairing,
//! identify, rekey, firmware, reboot) need the radio or the platform; [`run`]
//! hands them back as [`Outcome::Platform`] for the transport to carry out.

use crate::apply::{check, Applied, Code, Error};
use crate::json::{JsonError, Reader, Value};
use crate::*;
use heapless::String;

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Pair { mix: u8, seconds: u16 },
    ForgetPack { id: u32 },
    IdentifyPack { id: u32 },
    IdentifySlot { slot: u8 },
    /// A new rack key (one for every carrier, `/system/key_fp`).
    Rekey,
    SceneStore { id: u8, name: Name },
    SceneRecall { id: u8 },
    SceneRename { id: u8, name: Name },
    SceneDelete { id: u8 },
    MixCopy { from: u8, to: u8 },
    MixReset { mix: u8 },
    /// The operator moves mix `mix` to position `position` of the other carrier `carrier`
    /// (2026-10-16): that position must be free; the target is the operator's
    /// pick, never chosen or suggested here.  With `follow` (the operator's "packs follow" tick,
    /// off unless sent) the rack announces the move on the carrier the mix leaves, so packs on it
    /// retune to the new carrier and keep playing it ([`MixFollow`]); without it they stay where
    /// they are and show "mix moved or removed".
    MoveMix { mix: u8, carrier: u8, position: u8, follow: bool },
    EditMixes { request: crate::mix_editor::Request },
    /// The staged air settings on air (`/air`, [`crate::air`]).  `follow`: the mixes moved to
    /// another radio whose packs follow (the operator's ticks; off unless sent).
    Apply { follow: heapless::Vec<u8, MAX_MIXES> },
    /// The staged air settings dropped.
    Discard,
    /// What was on air before the last `apply`, staged.
    Undo,
    FirmwareApply,
    Reboot,
    FactoryReset,
}

impl Action {
    pub fn needs_confirm(&self) -> bool {
        matches!(
            self,
            Action::Rekey
                | Action::MoveMix { .. }
                | Action::Apply { .. }
                | Action::FirmwareApply
                | Action::Reboot
                | Action::FactoryReset
        )
    }
}

#[derive(Default)]
struct Args {
    mix: Option<f32>,
    seconds: Option<f32>,
    id: Option<f32>,
    id_hex: Option<u32>,
    pack: Option<u32>,
    slot: Option<f32>,
    carrier: Option<f32>,
    name: Option<Name>,
    from: Option<f32>,
    to: Option<f32>,
    position: Option<f32>,
    follow: Option<bool>,
    follow_ids: Option<heapless::Vec<u8, MAX_MIXES>>,
    revision: Option<u32>,
    mode: Option<f32>,
    layout: Option<Value>,
    mixes: Option<Value>,
    inactive_layout: Option<Value>,
    inactive_mixes: Option<Value>,
}

fn hex_or_num(v: &Value) -> Option<u32> {
    match v {
        Value::Str(s) => u32::from_str_radix(s, 16).ok(),
        Value::Num(n) if *n >= 0.0 => Some(*n as u32),
        _ => None,
    }
}

fn bad(msg: &'static str) -> Error {
    Error::new(Code::BadType, None, msg)
}

/// Parses an action by name with its JSON `args` object (`""` = none).
pub fn parse(name: &str, args: &str) -> Result<Action, Error> {
    let mut a = Args::default();
    if !args.trim().is_empty() {
        let mut r = Reader::new(args);
        r.object::<16>(|k, r| {
            let v = r.value()?;
            let n = if let Value::Num(n) = v { Some(n) } else { None };
            match k {
                "mix" => a.mix = n,
                "seconds" => a.seconds = n,
                "id" => {
                    a.id = n;
                    a.id_hex = hex_or_num(&v);
                }
                "pack" => a.pack = hex_or_num(&v),
                "slot" => a.slot = n,
                "carrier" => a.carrier = n,
                "revision" => a.revision = match &v { Value::Str(s) => s.parse().ok(), _ => return Err(JsonError::Syntax) },
                "mode" => a.mode = n,
                "layout" => a.layout = Some(v),
                "mixes" => a.mixes = Some(v),
                "inactive_layout" => a.inactive_layout = Some(v),
                "inactive_mixes" => a.inactive_mixes = Some(v),
                "from" => a.from = n,
                "to" => a.to = n,
                "position" => a.position = n,
                "follow" => match v {
                    Value::Bool(b) => a.follow = Some(b),
                    Value::List(items) => {
                        let mut ids = heapless::Vec::new();
                        for it in items.iter() {
                            match it {
                                crate::json::Item::Num(n) if *n >= 0.0 && (*n as usize) < MAX_MIXES && whole(*n) => {
                                    ids.push(*n as u8).map_err(|_| JsonError::TooLong)?
                                }
                                _ => return Err(JsonError::Syntax),
                            }
                        }
                        a.follow_ids = Some(ids);
                    }
                    _ => return Err(JsonError::Syntax),
                },
                "name" => {
                    if let Value::Str(s) = &v {
                        a.name = Some(Name::try_from(s.as_str()).map_err(|_| JsonError::TooLong)?);
                    }
                }
                _ => {}
            }
            Ok(())
        })
        .map_err(|_| {
            Error::new(
                Code::BadJson,
                None,
                "args must be a JSON object; names at most 16 bytes",
            )
        })?;
    }
    let idx = |v: Option<f32>, max: usize, what: &'static str| -> Result<u8, Error> {
        match v {
            Some(n) if n >= 0.0 && (n as usize) < max && whole(n) => Ok(n as u8),
            Some(_) => Err(Error::new(Code::Range, None, what)),
            None => Err(bad(what)),
        }
    };
    Ok(match name {
        "edit_mixes" => {
            let mut entries = crate::mix_editor::Entries::new();
            for (layout, mixes, active) in [(a.layout, a.mixes, true), (a.inactive_layout, a.inactive_mixes, false)] {
                let (layout,mixes) = match (layout,mixes) {
                    (Some(Value::List(l)),Some(Value::List(m))) if l.len()==m.len() => (l,m),
                    (None,None) if !active => continue,
                    _ => return Err(bad("edit_mixes needs matching layout and mix arrays")),
                };
                for (w,id) in layout.iter().zip(mixes.iter()) {
                    let width = match w {
                        crate::json::Item::Str(s) if s=="mono" => osrf_mix_layout::Width::Mono,
                        crate::json::Item::Str(s) if s=="stereo" => osrf_mix_layout::Width::Stereo,
                        _ => return Err(bad("layout widths are mono or stereo")),
                    };
                    let crate::json::Item::Num(id) = id else { return Err(bad("mixes are mix ids")); };
                    let id=idx(Some(*id),MAX_MIXES,"invalid mix id")?;
                    entries.push(crate::mix_editor::Mix{id,width,active}).map_err(|_|bad("too many mixes"))?;
                }
            }
            Action::EditMixes { request: crate::mix_editor::Request {
                definitions:Default::default(),
                radio:idx(a.carrier,MAX_CARRIERS,"edit_mixes needs a carrier")?,
                revision:a.revision.ok_or(bad("revision must be a decimal string"))?,
                layout:crate::mix_editor::Layout {mode:idx(a.mode,crate::LINK_MODES.len(),"edit_mixes needs a mode")?,entries},
                confirm_deactivation:false,
            }}
        },
        "pair" => Action::Pair {
            mix: idx(a.mix, MAX_MIXES, "pair needs a mix id")?,
            seconds: a.seconds.unwrap_or(60.0).clamp(5.0, 600.0) as u16,
        },
        "forget_pack" => Action::ForgetPack {
            id: a
                .id_hex
                .or(a.pack)
                .ok_or(bad("forget_pack needs a pack id"))?,
        },
        "identify" => match (a.pack, a.slot) {
            (Some(id), _) => Action::IdentifyPack { id },
            (None, Some(_)) => Action::IdentifySlot {
                slot: idx(a.slot, MAX_SLOTS, "no such slot")?,
            },
            _ => return Err(bad("identify needs a pack or a slot")),
        },
        // the key is the rack's (2026-10-16); a `carrier` from an older client is ignored
        "rekey" => Action::Rekey,
        "scene_store" => Action::SceneStore {
            id: idx(a.id, MAX_SCENES, "scene id 0..15")?,
            name: a.name.unwrap_or_else(|| crate::name("Scene")),
        },
        "scene_recall" => Action::SceneRecall {
            id: idx(a.id, MAX_SCENES, "scene id 0..15")?,
        },
        "scene_rename" => Action::SceneRename {
            id: idx(a.id, MAX_SCENES, "scene id 0..15")?,
            name: a.name.ok_or(bad("scene_rename needs a name"))?,
        },
        "scene_delete" => Action::SceneDelete {
            id: idx(a.id, MAX_SCENES, "scene id 0..15")?,
        },
        "mix_copy" => Action::MixCopy {
            from: idx(a.from, MAX_MIXES, "mix_copy needs from")?,
            to: idx(a.to, MAX_MIXES, "mix_copy needs to")?,
        },
        "mix_reset" => Action::MixReset {
            mix: idx(a.mix, MAX_MIXES, "mix_reset needs a mix")?,
        },
        "move_mix" => Action::MoveMix {
            mix: idx(a.mix, MAX_MIXES, "move_mix needs a mix")?,
            carrier: idx(a.carrier, MAX_CARRIERS, "move_mix needs the carrier to move it to")?,
            position: idx(a.position, MAX_MIXES_PER_CARRIER, "move_mix needs a position on that carrier")?,
            follow: a.follow.unwrap_or(false),
        },
        "apply" => Action::Apply { follow: a.follow_ids.unwrap_or_default() },
        "discard" => Action::Discard,
        "undo" => Action::Undo,
        "firmware_apply" => Action::FirmwareApply,
        "reboot" => Action::Reboot,
        "factory_reset" => Action::FactoryReset,
        _ => return Err(Error::new(Code::BadPath, None, "no such action")),
    })
}

/// What a scene holds (C11): mix content and input names/trims, never RF.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneData {
    pub mixes: [SceneMix; MAX_MIXES],
    pub inputs: [(Name, Db10, bool); MAX_INPUTS],
}

#[derive(Clone, Debug, PartialEq)]
pub struct SceneMix {
    pub name: Name,
    pub color: u8,
    pub master_gain: Db10,
    pub master_mute: bool,
    pub sends: [Send; MAX_INPUTS],
}

impl SceneData {
    pub fn capture(st: &State) -> Self {
        SceneData {
            mixes: core::array::from_fn(|m| {
                let x = &st.mixes[m];
                SceneMix {
                    name: x.name.clone(),
                    color: x.color,
                    master_gain: x.master_gain,
                    master_mute: x.master_mute,
                    sends: x.sends,
                }
            }),
            inputs: core::array::from_fn(|i| {
                let c = &st.inputs[i];
                (c.name.clone(), c.trim, c.stereo)
            }),
        }
    }
    pub fn restore(&self, st: &mut State) {
        for (m, s) in self.mixes.iter().enumerate() {
            let x = &mut st.mixes[m];
            x.name = s.name.clone();
            x.color = s.color;
            x.master_gain = s.master_gain;
            x.master_mute = s.master_mute;
            x.sends = s.sends;
        }
        for (i, (n, t, s)) in self.inputs.iter().enumerate() {
            st.inputs[i].name = n.clone();
            st.inputs[i].trim = *t;
            st.inputs[i].stereo = *s;
        }
    }
}

/// Where scene contents live: flash on the rack, memory in the mock.
pub trait SceneStore {
    fn load(&self, id: u8) -> Option<SceneData>;
    fn store(&mut self, id: u8, data: SceneData);
    fn delete(&mut self, id: u8);
    /// Presets (`crate::preset`), where the store keeps them too.
    fn load_preset(&self, _id: u8) -> Option<crate::preset::Preset> {
        None
    }
    fn store_preset(&mut self, _id: u8, _p: crate::preset::Preset) {}
    fn delete_preset(&mut self, _id: u8) {}
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// State changed; broadcast as a reload (`changed` with `reload`).
    Changed(Applied),
    /// Nothing for the state; the platform must do it.
    Platform(Action),
    /// A mix moved to the other carrier (`move_mix`): the state changed (broadcast as for
    /// [`Self::Changed`]), and with the operator's "packs follow" the platform holds the mix on
    /// the carrier it leaves for its hold time and announces the move there before it makes it
    /// (`osrf_audio_runtime::TxPump::schedule_mix_move`); without, it makes the move at once.
    Moved { applied: Applied, follow: Option<MixFollow> },
}

/// What the rack announces for a move with "packs follow": on carrier `from`,
/// in band, `{mix id, new_frequency, key_fingerprint}` for a hold time of the rack's own.  Only
/// these: the hold, the position and the other carrier's anything stay off the air.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MixFollow {
    /// The mix's id on air ([`crate::air_mix_id`]).
    pub air_id: u8,
    pub from: u8,
    pub to: u8,
    /// The frequency of carrier `to`.
    pub khz: u32,
}

/// Runs a state-only action, or hands a platform action back.
pub fn run(
    st: &mut State,
    action: Action,
    confirm: bool,
    scenes: &mut dyn SceneStore,
) -> Result<Outcome, Error> {
    if action.needs_confirm() && !confirm {
        return Err(Error::new(
            Code::NeedsConfirm,
            None,
            "this action interrupts audio; resend with confirm",
        ));
    }
    let reload = || Applied {
        leaves: heapless::Vec::new(),
        reload: true,
    };
    match action {
        Action::ForgetPack { id } => {
            let k = st
                .pack_index(id)
                .ok_or(Error::new(Code::BadPath, None, "no such pack"))?;
            st.packs.remove(k);
        }
        Action::SceneStore { id, name } => {
            scenes.store(id, SceneData::capture(st));
            match st.scenes.iter_mut().find(|s| s.id == id) {
                Some(s) => s.name = name,
                None => {
                    let _ = st.scenes.push(SceneInfo { id, name });
                    st.scenes.sort_unstable_by_key(|s| s.id);
                }
            }
        }
        Action::SceneRecall { id } => {
            let data = scenes
                .load(id)
                .ok_or(Error::new(Code::BadPath, None, "no such scene"))?;
            let mut next = st.clone();
            data.restore(&mut next);
            check(&next)?;
            *st = next;
        }
        Action::SceneRename { id, name } => {
            let s = st.scenes.iter_mut().find(|s| s.id == id).ok_or(Error::new(
                Code::BadPath,
                None,
                "no such scene",
            ))?;
            s.name = name;
        }
        Action::SceneDelete { id } => {
            let k = st.scenes.iter().position(|s| s.id == id).ok_or(Error::new(
                Code::BadPath,
                None,
                "no such scene",
            ))?;
            st.scenes.remove(k);
            scenes.delete(id);
        }
        Action::MixCopy { from, to } => {
            let src = st.mixes[from as usize].clone();
            let dst = &mut st.mixes[to as usize];
            dst.master_gain = src.master_gain;
            dst.master_mute = src.master_mute;
            dst.sends = src.sends;
        }
        Action::MixReset { mix } => {
            let x = &mut st.mixes[mix as usize];
            x.master_gain = 0;
            x.master_mute = false;
            x.sends = [Send {
                gain: DB_OFF,
                pan: 0,
                mute: false,
            }; MAX_INPUTS];
        }
        Action::MoveMix { mix, carrier, position, follow } => {
            let (from, p, _) = st
                .mix_placement(mix as usize)
                .ok_or(Error::new(Code::Conflict, None, "that mix is on no carrier: place it with /carriers/{c}/mixes"))?;
            let to = carrier as usize;
            if from == to {
                return Err(Error::new(
                    Code::Conflict,
                    None,
                    "the mix is on that carrier already: reorder with /carriers/{c}/mixes",
                ));
            }
            match st.carriers[to].mixes.get(position as usize) {
                Some(None) => {}
                Some(Some(_)) => return Err(Error::new(Code::Conflict, None, "that position carries another mix")),
                None => return Err(Error::new(Code::Range, None, "no such position on that carrier")),
            }
            let follow = if follow {
                let b = &st.carriers[to];
                if st.carrier_state(from) != CarrierState::OnAir || st.carrier_state(to) != CarrierState::OnAir {
                    return Err(Error::new(Code::Conflict, None, "packs can follow only between two carriers on air"));
                }
                // (a pack keys the new carrier with the key it holds: the rack's, `/system/key_fp`)
                Some(MixFollow { air_id: air_mix_id(mix as usize), from: from as u8, to: carrier, khz: b.freq_khz })
            } else {
                None
            };
            let mut next = st.clone();
            next.carriers[from].mixes[p] = None;
            next.carriers[to].mixes[position as usize] = Some(mix);
            check(&next)?;
            *st = next;
            st.rev = st.rev.wrapping_add(1);
            let mut applied = Applied::default();
            for c in [from, to] {
                applied.push(crate::tree::Leaf { node: crate::tree::Node::Carrier(c as u8), field: crate::tree::Field::Mixes });
            }
            return Ok(Outcome::Moved { applied, follow });
        }
        Action::EditMixes { mut request } => {
            request.confirm_deactivation=confirm;
            let applied=crate::mix_editor::commit(st,&request).map_err(|e| {
                use osrf_mix_layout::Error as E;
                match e {
                    E::Stale => Error::new(Code::RevMismatch,None,"mix layout changed; refresh before saving"),
                    E::Confirm(_) => Error::new(Code::NeedsConfirm,None,"this mode leaves mixes inactive; resend with confirm"),
                    E::Unavailable => Error::new(Code::Conflict,None,"mix belongs to another radio"),
                    _ => Error::new(Code::Conflict,None,"mix layout is invalid or exceeds this radio's capacity"),
                }
            })?;
            return Ok(Outcome::Changed(applied));
        }
        Action::Discard => return Ok(Outcome::Changed(crate::air::discard(st))),
        Action::Undo => return Ok(Outcome::Changed(crate::air::undo(st)?)),
        // the host model applies every step at once (a rack: `rack_sync::Sync::apply`); with
        // one model there is no announcement to make, so `follow` changes nothing here
        Action::Apply { .. } => {
            if !crate::air::begin_apply(st)? {
                return Ok(Outcome::Changed(Applied::default()));
            }
            let mut all = Applied::default();
            for _ in 0..crate::air::MAX_STEPS {
                let mut bytes = [0u8; 1024];
                let mut buf = crate::json::BufWriter::new(&mut bytes);
                match crate::air::step(st, &mut buf).map_err(|_| Error::new(Code::Busy, None, "staged settings too long for one step"))? {
                    None => {
                        // every staged and applied carrier leaf may have moved: clients refetch
                        let _ = crate::air::end_apply(st);
                        all.reload = true;
                        return Ok(Outcome::Changed(all));
                    }
                    Some(_) => {
                        let n = buf.len;
                        crate::proto::apply_changes(st, core::str::from_utf8(&bytes[..n]).unwrap_or(""), true, None)?;
                    }
                }
            }
            return Err(Error::new(Code::NotApplied, None, "the staged settings did not go on air"));
        }
        other => return Ok(Outcome::Platform(other)),
    }
    st.rev = st.rev.wrapping_add(1);
    Ok(Outcome::Changed(reload()))
}

/// For the transport: a short string id for logs.
pub fn label(a: &Action) -> String<16> {
    let s = match a {
        Action::Pair { .. } => "pair",
        Action::ForgetPack { .. } => "forget_pack",
        Action::IdentifyPack { .. } | Action::IdentifySlot { .. } => "identify",
        Action::Rekey => "rekey",
        Action::SceneStore { .. } => "scene_store",
        Action::SceneRecall { .. } => "scene_recall",
        Action::SceneRename { .. } => "scene_rename",
        Action::SceneDelete { .. } => "scene_delete",
        Action::MixCopy { .. } => "mix_copy",
        Action::MixReset { .. } => "mix_reset",
        Action::MoveMix { .. } => "move_mix",
        Action::FirmwareApply => "firmware_apply",
        Action::Reboot => "reboot",
        Action::FactoryReset => "factory_reset",
        Action::EditMixes { .. } => "edit_mixes",
        Action::Apply { .. } => "apply",
        Action::Discard => "discard",
        Action::Undo => "undo",
    };
    String::try_from(s).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mem([Option<SceneData>; 2]);
    impl SceneStore for Mem {
        fn load(&self, id: u8) -> Option<SceneData> {
            self.0.get(id as usize).cloned().flatten()
        }
        fn store(&mut self, id: u8, d: SceneData) {
            self.0[id as usize] = Some(d);
        }
        fn delete(&mut self, id: u8) {
            self.0[id as usize] = None;
        }
    }

    #[test]
    fn scene_store_recall_keeps_rf() {
        let mut st = State::new();
        let mut mem = Mem([None, None]);
        st.mixes[0].sends[3].gain = -60;
        run(
            &mut st,
            parse("scene_store", r#"{"id":1,"name":"Song 2"}"#).unwrap(),
            false,
            &mut mem,
        )
        .unwrap();
        assert_eq!(st.scenes[0].name.as_str(), "Song 2");
        st.mixes[0].sends[3].gain = 0;
        st.carriers[0].freq_khz = 500_000;
        run(
            &mut st,
            parse("scene_recall", r#"{"id":1}"#).unwrap(),
            false,
            &mut mem,
        )
        .unwrap();
        assert_eq!(st.mixes[0].sends[3].gain, -60);
        assert_eq!(st.carriers[0].freq_khz, 500_000);
        assert_eq!(st.rev, 2);
    }

    #[test]
    fn move_mix_with_and_without_packs_follow() {
        let mut st = State::new();
        let mut mem = Mem([None, None]);
        for c in 0..2 {
            st.carriers[c].radio = Some(si4463_radio());
        }
        // carrier 0 carries mixes 0, 1; carrier 1 carries 2 and has position 1 free
        st.carriers[1].mixes[1] = None;
        let mv = |follow: bool| parse("move_mix", if follow { r#"{"mix":1,"carrier":1,"position":1,"follow":true}"# } else { r#"{"mix":1,"carrier":1,"position":1}"# }).unwrap();
        assert_eq!(mv(false), Action::MoveMix { mix: 1, carrier: 1, position: 1, follow: false }, "follow is off unless sent");
        assert_eq!(run(&mut st.clone(), mv(true), false, &mut mem).unwrap_err().code, Code::NeedsConfirm);
        let mut s2 = st.clone();
        match run(&mut s2, mv(true), true, &mut mem).unwrap() {
            Outcome::Moved { follow, applied } => {
                assert_eq!(follow, Some(MixFollow { air_id: 2, from: 0, to: 1, khz: s2.carriers[1].freq_khz }));
                assert_eq!(applied.leaves.len(), 2);
            }
            o => panic!("{o:?}"),
        }
        assert_eq!(s2.mix_placement(1).map(|x| (x.0, x.1)), Some((1, 1)));
        assert_eq!(s2.carriers[0].mixes[1], None);
        assert_eq!((s2.air_ids(0).as_slice(), s2.air_ids(1).as_slice()), (&[1u8, 0][..], &[3u8, 2][..]));
        let mut s3 = st.clone();
        assert!(matches!(run(&mut s3, mv(false), true, &mut mem).unwrap(), Outcome::Moved { follow: None, .. }));
        assert_eq!(s3.carriers, s2.carriers, "the same placement either way");
        // refused: a taken position, the same carrier, a mix on no carrier, a carrier off air
        let e = |st: &mut State, a: &str| run(st, parse("move_mix", a).unwrap(), true, &mut Mem([None, None])).unwrap_err();
        assert_eq!(e(&mut st.clone(), r#"{"mix":1,"carrier":1,"position":0}"#).code, Code::Conflict);
        assert_eq!(e(&mut st.clone(), r#"{"mix":1,"carrier":0,"position":1}"#).code, Code::Conflict);
        assert_eq!(e(&mut st.clone(), r#"{"mix":5,"carrier":1,"position":1}"#).code, Code::Conflict);
        let mut off = st.clone();
        off.carriers[1].rf_on = false;
        assert_eq!(e(&mut off.clone(), r#"{"mix":1,"carrier":1,"position":1,"follow":true}"#).code, Code::Conflict);
        assert!(matches!(run(&mut off, mv(false), true, &mut mem).unwrap(), Outcome::Moved { follow: None, .. }), "without follow it moves");
        // the key is the rack's: `rekey` names no carrier (an older client's is ignored)
        assert_eq!(parse("rekey", r#"{"carrier":1}"#).unwrap(), Action::Rekey);
        assert_eq!(parse("rekey", "").unwrap(), Action::Rekey);
        assert_eq!(parse("move_mix", r#"{"mix":1,"carrier":1,"position":1,"follow":1}"#).unwrap_err().code, Code::BadJson);
        assert_eq!(st.rev, 0, "a refused move changes nothing");
    }

    #[test]
    fn platform_actions_and_confirm() {
        let mut st = State::new();
        let mut mem = Mem([None, None]);
        assert_eq!(
            run(
                &mut st,
                parse("pair", r#"{"mix":2}"#).unwrap(),
                false,
                &mut mem
            )
            .unwrap(),
            Outcome::Platform(Action::Pair {
                mix: 2,
                seconds: 60
            })
        );
        assert_eq!(
            run(&mut st, Action::Reboot, false, &mut mem)
                .unwrap_err()
                .code,
            Code::NeedsConfirm
        );
        assert_eq!(parse("nope", "").unwrap_err().code, Code::BadPath);
        assert_eq!(parse("pair", r#"{"mix":16}"#).unwrap_err().code, Code::Range);
        assert_eq!(
            parse("identify", r#"{"pack":"3fa21c"}"#).unwrap(),
            Action::IdentifyPack { id: 0x3fa21c }
        );
    }
}
