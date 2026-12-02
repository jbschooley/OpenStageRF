// SPDX-License-Identifier: AGPL-3.0-or-later
//! Mix-list gestures over the shared revisioned draft. A transport must supply
//! authoritative admission/capabilities and verified readback before enabling it.
use super::{
    components::{self as c, ListState, Row},
    screens::{self, Screen},
};
use embedded_graphics::{pixelcolor::Rgb565, prelude::*};
use osrf_mix_layout::{Admission, Draft, Error, Layout, Request, Width, MAX};
const _: () = assert!(MAX == crate::rack::MAX_MIXES);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Center,
    HoldCenter,
    Back,
    Cancel,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    List,
    Item,
    Format,
    Add,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Save(Request),
    Closed,
    Cancelled,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Controller {
    draft: Draft,
    pub page: Page,
    pub list: ListState,
    item: ListState,
    format: ListState,
    moving: bool,
    pending: Option<Request>,
    unverified: Option<Request>,
    error: Option<Error>,
    stale: bool,
    format_only: bool,
}
impl Controller {
    pub fn new(draft: Draft) -> Self {
        Self {
            draft,
            page: Page::List,
            list: ListState::default(),
            item: ListState::default(),
            format: ListState::default(),
            moving: false,
            pending: None,
            unverified: None,
            error: None,
            stale: false,
            format_only: false,
        }
    }
    pub fn selected_mix(&self)->Option<osrf_mix_layout::Mix>{self.draft.layout().entries.get(self.list.selected).copied()}
    pub fn open_format(&mut self,id:u8,only:bool)->Result<(),Error>{
        self.list.selected=self.draft.layout().entries.iter().position(|m|m.id==id).ok_or(Error::Invalid)?;
        self.page=Page::Format;self.format_only=only;
        self.format=ListState::new((self.draft.layout().entries[self.list.selected].width==Width::Stereo)as usize,2,5);Ok(())
    }
    pub fn edit_definition(&mut self,id:u8,before:osrf_mix_layout::Definition,after:osrf_mix_layout::Definition)->Result<(),Error>{self.draft.edit_definition(id,before,after)}
    pub fn definitions_verified(&self,metadata:&crate::layouts::Metadata)->bool{
        self.pending.as_ref().or(self.unverified.as_ref()).is_none_or(|p|p.definitions.iter().all(|e|metadata.definition(e.id)==Some(e.after)))
    }
    pub fn toggle_selected(&mut self,host:&impl Admission)->Result<(),Error>{
        let m=self.selected_mix().ok_or(Error::Invalid)?;self.draft.activate(self.list.selected,!m.active,host)?;
        self.list.selected=self.draft.layout().entries.iter().position(|v|v.id==m.id).unwrap();self.page=Page::List;Ok(())
    }
    pub fn remove_selected(&mut self,host:&impl Admission)->Result<(),Error>{self.draft.remove(self.list.selected,host)?;self.list.reveal(self.draft.layout().entries.len()+self.draft.can_add(host)as usize,5);self.page=Page::List;Ok(())}
    pub fn draft(&self) -> &Draft {
        &self.draft
    }
    pub fn moving(&self) -> bool {
        self.moving
    }
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }
    pub fn error(&self) -> Option<Error> {
        self.error
    }
    /// A snapshot is not an acknowledgement. Close only on a newer verified
    /// revision with the requested complete list; stale/failed writes keep drafts.
    pub fn observe(&mut self, revision: u32, layout: &Layout) -> Option<Event> {
        let base = self.draft.request().revision;
        if revision.wrapping_sub(base) as i32 <= 0 {
            return None;
        }
        if let Some(request) = self.pending.as_ref().or(self.unverified.as_ref()) {
            if layout == &request.layout {
                self.pending = None;
                self.unverified = None;
                self.error = None;
                return Some(Event::Closed);
            }
        }
        self.pending = None;
        self.stale = true;
        self.error = Some(Error::Stale);
        None
    }
    pub fn failed(&mut self, error: Error) {
        self.unverified = if error == Error::Unverified {
            self.pending.take()
        } else {
            None
        };
        self.pending = None;
        self.error = Some(error);
        if error == Error::Stale {
            self.stale = true;
        }
    }
    pub fn input(&mut self, key: Key, host: &impl Admission) -> Result<Option<Event>, Error> {
        if self.pending.is_some() {
            return Ok(None);
        }
        if key == Key::Cancel {
            self.draft.cancel();
            return Ok(Some(Event::Cancelled));
        }
        if self.error.is_some() {
            if matches!(key, Key::Back | Key::Cancel | Key::Center) {
                self.error = None;
            }
            return Ok(None);
        }
        let result = self.edit(key, host);
        if let Err(error) = result {
            self.error = Some(error);
        }
        result
    }
    fn edit(&mut self, key: Key, host: &impl Admission) -> Result<Option<Event>, Error> {
        match self.page {
            Page::List => {
                let count = self.draft.layout().entries.len();
                let len = count + self.draft.can_add(host) as usize;
                match key {
                    Key::Up | Key::Down => {
                        let delta = if key == Key::Up { -1 } else { 1 };
                        if self.moving {
                            let from = self.list.selected;
                            let active = self.draft.layout().entries[from].active;
                            let first = self
                                .draft
                                .layout()
                                .entries
                                .iter()
                                .position(|m| m.active == active)
                                .unwrap();
                            let last = self
                                .draft
                                .layout()
                                .entries
                                .iter()
                                .rposition(|m| m.active == active)
                                .unwrap();
                            let to = first
                                + (from as i32 - first as i32 + delta)
                                    .rem_euclid((last - first + 1) as i32)
                                    as usize;
                            self.draft.move_to(from, to, host)?;
                            self.list.selected = to;
                            self.list.reveal(count, 5);
                        } else {
                            self.list.step(delta, len, 5);
                        }
                    }
                    Key::HoldCenter if self.list.selected < count => self.moving = !self.moving,
                    Key::Center if self.moving => self.moving = false,
                    Key::Center if self.list.selected == count => {
                        self.page = Page::Add;
                        self.format = ListState::default();
                    }
                    Key::Center => {
                        self.page = Page::Item;
                        self.item = ListState::default();
                    }
                    Key::Back if self.moving => self.moving = false,
                    Key::Back => {
                        if self.stale {
                            return Err(Error::Stale);
                        }
                        if !self.draft.changed() {
                            return Ok(Some(Event::Closed));
                        }
                        let request = self.draft.request();
                        self.pending = Some(request.clone());
                        return Ok(Some(Event::Save(request)));
                    }
                    _ => {}
                }
            }
            Page::Item => match key {
                Key::Up => self.item.step(-1, 3, 5),
                Key::Down => self.item.step(1, 3, 5),
                Key::Back => self.page = Page::List,
                Key::Center => match self.item.selected {
                    0 => {
                        self.page = Page::Format;
                        self.format = ListState::new(
                            (self.draft.layout().entries[self.list.selected].width == Width::Stereo)
                                as usize,
                            2,
                            5,
                        );
                    }
                    1 => {
                        let active = self.draft.layout().entries[self.list.selected].active;
                        let id = self.draft.layout().entries[self.list.selected].id;
                        self.draft.activate(self.list.selected, !active, host)?;
                        self.list.selected = self
                            .draft
                            .layout()
                            .entries
                            .iter()
                            .position(|m| m.id == id)
                            .unwrap();
                        self.list.reveal(
                            self.draft.layout().entries.len() + self.draft.can_add(host) as usize,
                            5,
                        );
                        self.page = Page::List;
                    }
                    _ => {
                        self.draft.remove(self.list.selected, host)?;
                        self.list.reveal(
                            self.draft.layout().entries.len() + self.draft.can_add(host) as usize,
                            5,
                        );
                        self.page = Page::List;
                    }
                },
                _ => {}
            },
            Page::Add => match key {
                Key::Up | Key::Down => self.format.step(1, 2, 5),
                Key::Back => self.page = Page::List,
                Key::Center => {
                    let id = self.draft.next_id().ok_or(Error::NoCapacity)?;
                    self.draft.add(
                        id,
                        if self.format.selected == 0 {
                            Width::Mono
                        } else {
                            Width::Stereo
                        },
                        host,
                    )?;
                    self.list.selected = self
                        .draft
                        .layout()
                        .entries
                        .iter()
                        .position(|m| m.id == id)
                        .unwrap();
                    self.list.reveal(
                        self.draft.layout().entries.len() + self.draft.can_add(host) as usize,
                        5,
                    );
                    self.page = Page::List;
                }
                _ => {}
            },
            Page::Format => match key {
                Key::Up | Key::Down => self.format.step(1, 2, 5),
                Key::Back => self.page = Page::Item,
                Key::Center => {
                    self.draft.width(
                        self.list.selected,
                        if self.format.selected == 0 {
                            Width::Mono
                        } else {
                            Width::Stereo
                        },
                        host,
                    )?;
                    self.page = Page::Item;
                }
                _ => {}
            },
        }
        if self.format_only && self.page==Page::Item {self.page=Page::List;return self.edit(Key::Back,host);}
        Ok(None)
    }
    pub fn paint<D: DrawTarget<Color = Rgb565>>(
        &self,
        d: &mut D,
        names: &[&str; MAX],
        host: &impl Admission,
    ) -> Result<(), D::Error> {
        if self.pending.is_some() {
            screens::paint(
                &Screen::Message {
                    title: "Saving mixes",
                    line1: "Verifying settings",
                    line2: "",
                    error: false,
                },
                d,
            )?;
            return c::footer(d, "", "Saving");
        }
        if let Some(error) = self.error {
            let message = match error {
                Error::Stale => "Settings changed; reopen",
                Error::Unverified => "Could not verify settings",
                Error::LastMix => "Keep at least one mix",
                Error::NoCapacity | Error::NoProfile => "No capacity for that layout",
                _ => "Change was refused",
            };
            screens::paint(
                &Screen::Message {
                    title: "Mixes",
                    line1: message,
                    line2: "",
                    error: true,
                },
                d,
            )?;
            return c::footer(d, "X: Cancel", "B: Back");
        }
        let entries = &self.draft.layout().entries;
        match self.page {
            Page::List => {
                let fallback: heapless::Vec<heapless::String<8>, MAX> = entries
                    .iter()
                    .map(|m| {
                        use core::fmt::Write;
                        let mut s = heapless::String::new();
                        let _ = write!(s, "Mix {}", m.id + 1);
                        s
                    })
                    .collect();
                let mut rows = heapless::Vec::<Row<'_>, MAX>::new();
                for (index, mix) in entries.iter().enumerate() {
                    let mut row = Row::new(
                        if names[mix.id as usize].is_empty() {
                            &fallback[index]
                        } else {
                            names[mix.id as usize]
                        },
                        match (mix.active, mix.width) {
                            (true, Width::Mono) => "Mono",
                            (true, Width::Stereo) => "Stereo",
                            (false, Width::Mono) => "Mono / inactive",
                            (false, Width::Stereo) => "Stereo / inactive",
                        },
                    );
                    row.changed = self.draft.entry_changed(index);
                    let _ = rows.push(row);
                }
                screens::paint(
                    &Screen::Mixes {
                        radio: self.draft.radio(),
                        rows: &rows,
                        list: self.list,
                        used_units: osrf_mix_layout::capacity_units(entries),
                        total_units: host.unit_capacity(self.draft.layout().mode),
                        moving: self.moving,
                        inactive: entries.iter().filter(|m| !m.active).count() as u8,
                        can_add: self.draft.can_add(host),
                    },
                    d,
                )
            }
            Page::Add => {
                let mut mono = Row::new("Mono", "");
                mono.enabled = self.draft.can_add_width(Width::Mono, host);
                let mut stereo = Row::new("Stereo", "");
                stereo.enabled = self.draft.can_add_width(Width::Stereo, host);
                screens::paint(
                    &Screen::List {
                        title: "Add mix",
                        context: "Choose format",
                        rows: &[mono, stereo],
                        list: self.format,
                        note: "",
                        footer: ("X: Cancel", "B: Back"),
                    },
                    d,
                )
            }
            Page::Item => {
                let mix = entries[self.list.selected];
                let rows = [
                    Row::new(
                        "Format",
                        if mix.width == Width::Mono {
                            "Mono"
                        } else {
                            "Stereo"
                        },
                    ),
                    Row::new(
                        if mix.active {
                            "Deactivate"
                        } else {
                            "Reactivate"
                        },
                        "",
                    ),
                    Row::new("Remove mix", ""),
                ];
                screens::paint(
                    &Screen::List {
                        title: names[mix.id as usize],
                        context: "Mix options",
                        rows: &rows,
                        list: self.item,
                        note: "",
                        footer: ("X: Cancel", "B: Back"),
                    },
                    d,
                )
            }
            Page::Format => {
                let mix = entries[self.list.selected];
                screens::paint(
                    &Screen::MixFormat {
                        name: names[mix.id as usize],
                        stereo: mix.width == Width::Stereo,
                        can_mono: self.draft.can_width(self.list.selected, Width::Mono, host),
                        can_stereo: self.draft.can_stereo(self.list.selected, host),
                        list: self.format,
                    },
                    d,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use osrf_mix_layout::{Entries, Mix, Usage};
    struct Host;
    impl Admission for Host {
        fn usage(&self, mode: u8, entries: &[Mix]) -> Result<Usage, Error> {
            let used = entries
                .iter()
                .filter(|m| m.active)
                .map(|m| if m.width == Width::Mono { 1 } else { 2 })
                .sum();
            let total = if mode == 0 { 4 } else { 3 };
            if used > total {
                return Err(Error::NoCapacity);
            }
            Ok(Usage { used, total })
        }
    }
    fn controller() -> Controller {
        let layout = Layout {
            mode: 0,
            entries: Entries::from_slice(&[
                Mix {
                    id: 0,
                    width: Width::Stereo,
                    active: true,
                },
                Mix {
                    id: 1,
                    width: Width::Stereo,
                    active: true,
                },
            ])
            .unwrap(),
        };
        Controller::new(Draft::new(0, 7, layout, u16::MAX, &Host).unwrap())
    }
    #[test]
    fn full_list_wraps_without_add_and_hold_moves_then_back_saves_once() {
        let mut ui = controller();
        assert!(!ui.draft.can_add(&Host));
        ui.input(Key::Up, &Host).unwrap();
        assert_eq!(ui.list.selected, 1);
        ui.input(Key::HoldCenter, &Host).unwrap();
        ui.input(Key::Up, &Host).unwrap();
        assert_eq!(ui.draft.layout().entries[0].id, 1);
        assert!(ui.moving());
        ui.input(Key::Center, &Host).unwrap();
        assert!(!ui.moving());
        let Some(Event::Save(request)) = ui.input(Key::Back, &Host).unwrap() else {
            panic!()
        };
        assert_eq!(request.revision, 7);
        assert!(ui.pending());
        assert_eq!(ui.input(Key::Back, &Host).unwrap(), None);
        assert_eq!(ui.observe(7, &request.layout), None);
        assert!(ui.pending());
        assert_eq!(ui.observe(8, &request.layout), Some(Event::Closed));
    }
    #[test]
    fn edit_format_returns_to_list_without_writing_until_exit_and_cancel_discards() {
        let mut ui = controller();
        ui.input(Key::Center, &Host).unwrap();
        ui.input(Key::Center, &Host).unwrap();
        assert_eq!(ui.page, Page::Format);
        ui.input(Key::Up, &Host).unwrap();
        ui.input(Key::Center, &Host).unwrap();
        assert_eq!(ui.page, Page::Item);
        assert!(!ui.pending());
        ui.input(Key::Back, &Host).unwrap();
        assert_eq!(ui.page, Page::List);
        assert!(ui.draft.changed());
        assert!(ui.draft.can_add(&Host));
        assert_eq!(
            ui.input(Key::Cancel, &Host).unwrap(),
            Some(Event::Cancelled)
        );
        assert!(!ui.draft.changed());
    }
    #[test]
    fn no_capacity_cannot_be_bypassed_by_an_input_event() {
        let mut ui = controller();
        ui.draft.width(0, Width::Mono, &Host).unwrap();
        ui.draft.width(1, Width::Mono, &Host).unwrap();
        ui.draft.add(2, Width::Mono, &Host).unwrap();
        ui.draft.add(3, Width::Mono, &Host).unwrap();
        ui.input(Key::Center, &Host).unwrap();
        ui.input(Key::Center, &Host).unwrap();
        ui.input(Key::Down, &Host).unwrap();
        let before = ui.draft.layout().clone();
        assert_eq!(ui.input(Key::Center, &Host), Err(Error::NoCapacity));
        assert_eq!(ui.draft.layout(), &before);
    }
    #[test]
    fn stale_readback_and_failed_write_keep_draft_without_auto_replay() {
        let mut ui = controller();
        ui.draft.width(0, Width::Mono, &Host).unwrap();
        let observed = controller().draft.layout().clone();
        assert!(matches!(
            ui.input(Key::Back, &Host).unwrap(),
            Some(Event::Save(_))
        ));
        assert_eq!(ui.observe(8, &observed), None);
        assert_eq!(ui.error(), Some(Error::Stale));
        assert!(!ui.pending());
        assert!(ui.draft.changed());
        ui.input(Key::Back, &Host).unwrap();
        assert_eq!(ui.input(Key::Back, &Host), Err(Error::Stale));
    }
    #[test]
    fn deletion_never_removes_last_active_mix() {
        let mut ui = controller();
        ui.draft.remove(1, &Host).unwrap();
        ui.input(Key::Center, &Host).unwrap();
        ui.input(Key::Up, &Host).unwrap();
        assert_eq!(ui.input(Key::Center, &Host), Err(Error::LastMix));
        assert_eq!(ui.draft.layout().entries.len(), 1);
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use osrf_mix_layout::{Entries, Mix, Usage};
    struct Host;
    impl Admission for Host {
        fn usage(&self, _: u8, _: &[Mix]) -> Result<Usage, Error> {
            Ok(Usage { used: 1, total: 4 })
        }
    }
    #[test]
    fn unverified_result_keeps_draft_and_later_readback_can_verify_without_replay() {
        let layout = Layout {
            mode: 0,
            entries: Entries::from_slice(&[Mix {
                id: 0,
                width: Width::Mono,
                active: true,
            }])
            .unwrap(),
        };
        let mut ui = Controller::new(Draft::new(0, u32::MAX, layout, u16::MAX, &Host).unwrap());
        ui.draft.width(0, Width::Stereo, &Host).unwrap();
        let Some(Event::Save(request)) = ui.input(Key::Back, &Host).unwrap() else {
            panic!()
        };
        ui.failed(Error::Unverified);
        assert!(!ui.pending());
        assert!(ui.draft.changed());
        assert_eq!(ui.observe(u32::MAX, &request.layout), None);
        assert_eq!(ui.observe(0, &request.layout), Some(Event::Closed));
        assert_eq!(ui.error(), None);
    }
}

#[cfg(test)]
mod bounded_tests {
    use super::*;
    use osrf_mix_layout::{Entries, Mix, Usage};
    struct Host;
    impl Admission for Host {
        fn usage(&self, _: u8, _: &[Mix]) -> Result<Usage, Error> {
            Ok(Usage { used: 1, total: 4 })
        }
    }
    #[test]
    fn sixteen_definitions_scroll_wrap_and_keep_inactive_reorder_separate() {
        let entries: Entries = (0..16)
            .map(|id| Mix {
                id,
                width: Width::Mono,
                active: id == 0,
            })
            .collect();
        let mut ui = Controller::new(
            Draft::new(1, 4, Layout { mode: 0, entries }, u16::MAX, &Host).unwrap(),
        );
        assert!(!ui.draft.can_add(&Host));
        ui.input(Key::Up, &Host).unwrap();
        assert_eq!(ui.list.selected, 15);
        assert_eq!(ui.list.first, 11);
        ui.input(Key::HoldCenter, &Host).unwrap();
        ui.input(Key::Down, &Host).unwrap();
        assert_eq!(ui.list.selected, 1);
        assert_eq!(ui.draft.layout().entries[1].id, 15);
        assert_eq!(ui.draft.layout().entries[0].id, 0);
        assert!(ui.draft.layout().entries[0].active);
    }
}
