// SPDX-License-Identifier: AGPL-3.0-or-later
//! Host-backed mix editing. Panel and network adapters submit the same revisioned
//! request; only registered profiles fitting the selected physical radio are admitted.
use crate::{apply, State, Width, MAX_CARRIERS, MAX_MIXES};
use osrf_mix_layout::Width as EditWidth;
const _: () = assert!(MAX_MIXES == osrf_mix_layout::MAX);
pub use osrf_mix_layout::{Admission, Draft, Entries, Error, Layout, Mix, Request, Usage};
fn width(w: EditWidth) -> Width {
    match w {
        EditWidth::Mono => Width::Mono,
        EditWidth::Stereo => Width::Stereo,
    }
}
fn edit_width(w: Width) -> EditWidth {
    match w {
        Width::Mono => EditWidth::Mono,
        Width::Stereo => EditWidth::Stereo,
    }
}
pub struct Host<'a> {
    pub state: &'a State,
    pub radio: usize,
}
impl Admission for Host<'_> {
    fn usage(&self, mode: u8, entries: &[Mix]) -> Result<Usage, Error> {
        Layout {
            mode,
            entries: Entries::from_slice(entries).map_err(|_| Error::Invalid)?,
        }
        .validate()?;
        let car = self.state.carriers.get(self.radio).ok_or(Error::Invalid)?;
        let mode = crate::LINK_MODES
            .get(mode as usize)
            .ok_or(Error::Invalid)?;
        let mut layout = heapless::Vec::<Width, { crate::MAX_MIXES_PER_CARRIER }>::new();
        for mix in entries.iter().filter(|m| m.active) {
            layout
                .push(width(mix.width))
                .map_err(|_| Error::NoCapacity)?;
        }
        if osrf_link_mode::profiles::find(mode, &layout).is_none() {
            return Err(Error::NoProfile);
        }
        if !osrf_link_mode::layouts::valid(mode, &layout, car.radio_profile()) {
            return Err(Error::NoCapacity);
        }
        Ok(Usage {
            used: mode.bits_per_block(&layout) - osrf_link_mode::BLOCK_HEADER_BITS,
            total: car.radio_profile().block_payload_bytes as u32 * 8 - 1,
        })
    }
}
fn available(st: &State, radio: usize) -> Result<u16, Error> {
    if radio >= MAX_CARRIERS {
        return Err(Error::Invalid);
    }
    let mut mask = u16::MAX;
    for (_, car) in st.carriers.iter().enumerate().filter(|(c, _)| *c != radio) {
        for id in car
            .mixes
            .iter()
            .flatten()
            .copied()
            .chain(car.inactive.iter().map(|m| m.id))
        {
            if id as usize >= MAX_MIXES {
                return Err(Error::Invalid);
            }
            mask &= !(1 << id);
        }
    }
    Ok(mask)
}
pub fn snapshot(st: &State, radio: usize) -> Result<Layout, Error> {
    let car = st.carriers.get(radio).ok_or(Error::Invalid)?;
    let mut entries = Entries::new();
    for (p, id) in car.mixes.iter().enumerate() {
        if let Some(id) = id {
            entries
                .push(Mix {
                    id: *id,
                    width: edit_width(*car.layout.get(p).ok_or(Error::Invalid)?),
                    active: true,
                })
                .map_err(|_| Error::Invalid)?;
        }
    }
    for mix in &car.inactive {
        entries.push(*mix).map_err(|_| Error::Invalid)?;
    }
    let layout = Layout {
        mode: car.link_mode,
        entries,
    };
    layout.validate()?;
    Ok(layout)
}
pub fn begin(st: &State, radio: usize) -> Result<Draft, Error> {
    Draft::new(
        radio as u8,
        st.rev,
        snapshot(st, radio)?,
        available(st, radio)?,
        &Host { state: st, radio },
    )
}
/// All validation precedes replacing State. Mix definitions (names, sends, master
/// settings) are never indexed by position or reset by deleting/reordering a row.
/// A network adapter publishes this result's change/reload notification as usual.
pub fn commit(st: &mut State, request: &Request) -> Result<apply::Applied, Error> {
    if !request.definitions.is_empty() {return Err(Error::Unavailable);}
    if st.rev != request.revision {
        return Err(Error::Stale);
    }
    request.layout.validate()?;
    let radio = request.radio as usize;
    let allowed = available(st, radio)?;
    if request
        .layout
        .entries
        .iter()
        .any(|m| allowed & (1 << m.id) == 0)
    {
        return Err(Error::Unavailable);
    }
    Host { state: st, radio }.usage(request.layout.mode, &request.layout.entries)?;
    let old = &st.carriers[radio];
    if old.link_mode != request.layout.mode && !request.confirm_deactivation {
        let dropped = old
            .mixes
            .iter()
            .flatten()
            .filter(|id| {
                !request
                    .layout
                    .entries
                    .iter()
                    .any(|m| m.id == **id && m.active)
            })
            .count();
        if dropped > 0 {
            return Err(Error::Confirm(dropped as u8));
        }
    }
    let mut next = st.clone();
    let car = &mut next.carriers[radio];
    car.layout.clear();
    car.mixes.clear();
    car.inactive.clear();
    car.link_mode = request.layout.mode;
    for mix in &request.layout.entries {
        if mix.active {
            car.layout
                .push(width(mix.width))
                .map_err(|_| Error::NoCapacity)?;
            car.mixes
                .push(Some(mix.id))
                .map_err(|_| Error::NoCapacity)?;
        } else {
            car.inactive.push(*mix).map_err(|_| Error::Invalid)?;
        }
    }
    apply::check(&next).map_err(|_| Error::Invalid)?;
    if next.carriers[radio] == st.carriers[radio] {
        return Ok(apply::Applied::default());
    }
    next.rev = st.rev.wrapping_add(1);
    *st = next;
    // Placement changes also affect derived /mixes/* carrier/position/width.
    // Require a full snapshot rather than leaving subscribed clients half updated.
    let mut applied = apply::Applied {
        reload: true,
        ..apply::Applied::default()
    };
    for field in [
        crate::tree::Field::Layout,
        crate::tree::Field::Mixes,
        crate::tree::Field::InactiveMixes,
        crate::tree::Field::InactiveLayout,
        crate::tree::Field::LinkMode,
        crate::tree::Field::LatencyUs,
        crate::tree::Field::WmasOk,
    ] {
        applied.push(crate::tree::Leaf {
            node: crate::tree::Node::Carrier(request.radio),
            field,
        });
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use osrf_mix_layout::Width::{Mono, Stereo};
    fn mono_four(st: &mut State) -> Draft {
        let host = Host {
            state: st,
            radio: 0,
        };
        let mut d = begin(st, 0).unwrap();
        d.width(0, Mono, &host).unwrap();
        d.width(1, Mono, &host).unwrap();
        d.add(4, Mono, &host).unwrap();
        d.add(5, Mono, &host).unwrap();
        d
    }
    #[test]
    fn actual_capacity_gates_add_and_width_without_mutating_failed_drafts() {
        let mut st = State::new();
        let d = mono_four(&mut st);
        let host = Host {
            state: &st,
            radio: 0,
        };
        assert!(!d.can_add(&host));
        assert!(!d.can_stereo(0, &host));
        let mut next = d.clone();
        let before = next.layout().clone();
        assert!(next.width(0, Stereo, &host).is_err());
        assert_eq!(next.layout(), &before);
        assert!(next.add(6, Mono, &host).is_err());
        assert_eq!(next.layout(), &before);
        assert!(next.usage(&host).unwrap().used <= next.usage(&host).unwrap().total);
    }
    #[test]
    fn reorder_and_delete_keep_mix_identity_and_all_definition_settings() {
        let mut st = State::new();
        st.mixes[0].name = crate::name("Guitar");
        st.mixes[0].master_gain = -125;
        st.mixes[0].sends[3].gain = -77;
        let definitions = st.mixes.clone();
        let mut d = mono_four(&mut st);
        d.move_to(
            0,
            3,
            &Host {
                state: &st,
                radio: 0,
            },
        )
        .unwrap();
        commit(&mut st, &d.request()).unwrap();
        assert_eq!(
            st.carriers[0].mixes.as_slice(),
            &[Some(1), Some(4), Some(5), Some(0)]
        );
        assert_eq!(st.mixes, definitions);
        let mut d = begin(&st, 0).unwrap();
        d.remove(
            1,
            &Host {
                state: &st,
                radio: 0,
            },
        )
        .unwrap();
        commit(&mut st, &d.request()).unwrap();
        assert_eq!(st.mixes, definitions);
    }
    #[test]
    fn low_latency_keeps_four_mono_and_explicit_inactive_definitions_keep_their_ids() {
        let mut st = State::new();
        let d = mono_four(&mut st);
        commit(&mut st, &d.request()).unwrap();
        let low = osrf_link_mode::ALL
            .iter()
            .position(|m| m.id == osrf_link_mode::LOW_LATENCY.id)
            .unwrap() as u8;
        let mut d = begin(&st, 0).unwrap();
        d.mode(low, false, &Host {state:&st,radio:0}).unwrap();
        assert_eq!(d.layout().entries.iter().filter(|m|m.active).count(), 4);
        // Deliberately deactivate one while changing mode: the host still
        // requires explicit confirmation, despite there being enough capacity.
        d.activate(3, false, &Host {state:&st,radio:0}).unwrap();
        let mut forged = d.request();
        forged.confirm_deactivation = false;
        assert_eq!(commit(&mut st, &forged), Err(Error::Confirm(1)));
        let mut confirmed = d.request(); confirmed.confirm_deactivation = true;
        commit(&mut st, &confirmed).unwrap();
        assert_eq!(
            st.carriers[0].inactive.as_slice(),
            &[Mix {
                id: 5,
                width: Mono,
                active: false
            }]
        );
        let mut d = begin(&st, 0).unwrap();
        d.mode(
            0,
            false,
            &Host {
                state: &st,
                radio: 0,
            },
        )
        .unwrap();
        assert!(!d.layout().entries.last().unwrap().active);
        d.activate(
            3,
            true,
            &Host {
                state: &st,
                radio: 0,
            },
        )
        .unwrap();
        commit(&mut st, &d.request()).unwrap();
        assert!(st.carriers[0].inactive.is_empty());
        assert_eq!(st.carriers[0].mixes.len(), 4);
    }
    #[test]
    fn no_overflow_needs_no_confirmation_and_cancel_is_local() {
        let mut st = State::new();
        let mut d = begin(&st, 0).unwrap();
        let original = d.layout().clone();
        let mode = osrf_link_mode::ALL
            .iter()
            .position(|m| m.id == osrf_link_mode::CLEAR.id)
            .unwrap() as u8;
        d.mode(
            mode,
            false,
            &Host {
                state: &st,
                radio: 0,
            },
        )
        .unwrap();
        assert!(d.changed());
        d.cancel();
        assert!(!d.changed());
        assert_eq!(d.layout(), &original);
        let revision = st.rev;
        let applied = commit(&mut st, &d.request()).unwrap();
        assert!(applied.is_empty());
        assert_eq!(st.rev, revision);
    }
    #[test]
    fn stale_or_foreign_ids_cannot_overwrite_another_client_or_radio() {
        let mut st = State::new();
        let mut d = begin(&st, 0).unwrap();
        d.width(
            0,
            Mono,
            &Host {
                state: &st,
                radio: 0,
            },
        )
        .unwrap();
        let defs = st.mixes.clone();
        st.rev += 1;
        assert_eq!(commit(&mut st, &d.request()), Err(Error::Stale));
        assert_eq!(st.mixes, defs);
        let mut r = begin(&st, 0).unwrap().request();
        r.layout.entries[0].id = 2;
        let before = st.carriers.clone();
        assert_eq!(commit(&mut st, &r), Err(Error::Unavailable));
        assert_eq!(st.carriers, before);
    }
    #[test]
    fn last_mix_and_duplicate_ids_are_rejected_before_mutating_state() {
        let st = State::new();
        let host = Host {
            state: &st,
            radio: 0,
        };
        let mut d = begin(&st, 0).unwrap();
        d.remove(1, &host).unwrap();
        let before = d.layout().clone();
        assert_eq!(d.remove(0, &host), Err(Error::LastMix));
        assert_eq!(d.layout(), &before);
        let mut st = st;
        let mut r = begin(&st, 0).unwrap().request();
        r.layout.entries[1].id = 0;
        assert_eq!(commit(&mut st, &r), Err(Error::Invalid));
    }
    #[test]
    fn inactive_state_is_observable_and_cannot_be_placed_twice() {
        let mut st = State::new();
        st.carriers[0]
            .inactive
            .push(Mix {
                id: 4,
                width: Mono,
                active: false,
            })
            .unwrap();
        apply::check(&st).unwrap();
        let leaf = crate::tree::Leaf {
            node: crate::tree::Node::Carrier(0),
            field: crate::tree::Field::InactiveMixes,
        };
        let mut output = heapless::String::<128>::new();
        crate::tree::write_leaf(&st, leaf, &mut output).unwrap();
        assert_eq!(output.as_str(), "[4]");
        st.carriers[1].mixes[0] = Some(4);
        assert!(apply::check(&st).is_err());
    }
}

/// Build a self-contained admission catalog for a small client, from precisely
/// the same registry and radio budget used when committing its request.
pub fn catalog(st: &State, radio: usize, mode: u8) -> Result<osrf_mix_layout::Catalog, Error> {
    let car = st.carriers.get(radio).ok_or(Error::Invalid)?;
    if crate::LINK_MODES.get(mode as usize).is_none() {
        return Err(Error::Invalid);
    }
    let mut catalog = osrf_mix_layout::Catalog::new(
        mode,
        car.radio_profile().block_payload_bytes as u32 * 8 - 1,
    )?;
    for &(_, layout) in &osrf_link_mode::layouts::REGISTRY {
        let mut entries = Entries::new();
        let mut mask = 0;
        for (i, w) in layout.iter().enumerate() {
            if *w == Width::Stereo {
                mask |= 1 << i;
            }
            entries
                .push(Mix {
                    id: i as u8,
                    width: edit_width(*w),
                    active: true,
                })
                .map_err(|_| Error::Invalid)?;
        }
        if let Ok(usage) = (Host { state: st, radio }).usage(mode, &entries) {
            catalog.insert(osrf_mix_layout::Row {
                count: entries.len() as u8,
                stereo_mask: mask,
                used: usage.used,
            })?;
        }
    }
    Ok(catalog)
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    #[test]
    fn generic_host_refuses_native_definition_extension_without_mutating_state() {
        let mut st=State::new();let mut r=begin(&st,0).unwrap().request();
        let before=osrf_mix_layout::Definition{name:[b' ';8],settings:osrf_mix_layout::Settings::SILENT};let mut after=before;after.settings.gain=-120;
        r.definitions.push(osrf_mix_layout::DefinitionEdit{id:r.layout.entries[0].id,before,after}).unwrap();
        let rev=st.rev;let layout=snapshot(&st,0).unwrap();
        assert_eq!(commit(&mut st,&r),Err(Error::Unavailable));assert_eq!(st.rev,rev);assert_eq!(snapshot(&st,0).unwrap(),layout);
    }
    #[test]
    fn advertised_rows_agree_with_commit_admission_for_all_modes() {
        let st = State::new();
        for mode in 0..osrf_link_mode::ALL.len() as u8 {
            let catalog = catalog(&st, 0, mode).unwrap();
            for &(_, layout) in &osrf_link_mode::layouts::REGISTRY {
                let entries: Entries = layout
                    .iter()
                    .enumerate()
                    .map(|(id, w)| Mix {
                        id: id as u8,
                        width: edit_width(*w),
                        active: true,
                    })
                    .collect();
                let expected = (Host {
                    state: &st,
                    radio: 0,
                })
                .usage(mode, &entries);
                let actual = catalog.usage(mode, &entries);
                assert_eq!(actual.is_ok(), expected.is_ok());
                if let Ok(u) = expected {
                    assert_eq!(actual.unwrap(), u);
                }
            }
        }
    }
    #[test]
    fn action_uses_shared_commit_and_preserves_revision_exactly() {
        let mut st = State::new();
        st.rev = 0xfffffff0;
        let action=crate::actions::parse("edit_mixes",r#"{"carrier":0,"revision":"4294967280","mode":0,"layout":["stereo","stereo"],"mixes":[1,0]}"#).unwrap();
        struct Scenes;
        impl crate::actions::SceneStore for Scenes {
            fn load(&self, _: u8) -> Option<crate::actions::SceneData> {
                None
            }
            fn store(&mut self, _: u8, _: crate::actions::SceneData) {}
            fn delete(&mut self, _: u8) {}
        }
        let mut scenes = Scenes;
        assert!(matches!(
            crate::actions::run(&mut st, action.clone(), false, &mut scenes).unwrap(),
            crate::actions::Outcome::Changed(_)
        ));
        assert_eq!(st.rev, 0xfffffff1);
        assert_eq!(st.carriers[0].mixes.as_slice(), &[Some(1), Some(0)]);
        assert_eq!(
            crate::actions::run(&mut st, action, false, &mut scenes)
                .err()
                .unwrap()
                .code,
            crate::apply::Code::RevMismatch
        );
    }
    #[test]
    fn exported_configuration_roundtrips_inactive_widths_and_definitions() {
        let mut st = State::new();
        st.carriers[0]
            .inactive
            .push(Mix {
                id: 4,
                width: EditWidth::Stereo,
                active: false,
            })
            .unwrap();
        st.mixes[4].name = crate::name("Spare");
        st.mixes[4].master_gain = -63;
        let mut bytes = [0; 131072];
        let mut w = crate::json::BufWriter::new(&mut bytes);
        crate::proto::write_config(&st, &mut w).unwrap();
        let mut restored = State::new();
        crate::proto::apply_changes(&mut restored, w.as_str(), true, None).unwrap();
        assert_eq!(restored.carriers[0].inactive, st.carriers[0].inactive);
        assert_eq!(restored.mixes[4], st.mixes[4]);
    }
}
