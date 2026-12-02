// SPDX-License-Identifier: AGPL-3.0-or-later
//! Panel-owned rack UI. The host remains authoritative for device settings and validation.
use crate::Page;
use core::fmt::Write;
use heapless::String;
pub const MAX_INPUTS: usize = 32;
pub const MAX_MIXES: usize = 16;
pub const MAX_SLOTS: usize = 8;
pub const NO_INPUT: u8 = 255;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    Mono,
    Stereo,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub name: String<12>,
    pub first: u8,
    pub channels: u8,
    pub lock: Option<bool>,
}
/// Observed per-radio configuration and explicit write capability. No inferred group/channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Radio {
    pub first: u8,
    pub count: u8,
    pub khz: u32,
    pub group: String<8>,
    pub channel: Option<u16>,
    pub profile: String<20>,
    pub frequency_editable: bool,
    pub min_khz: u32,
    pub max_khz: u32,
    pub step_khz: u16,
}
impl Radio {
    pub const fn new(first: u8, count: u8, khz: u32) -> Self {
        Self {
            first,
            count,
            khz,
            group: String::new(),
            channel: None,
            profile: String::new(),
            frequency_editable: false,
            min_khz: 0,
            max_khz: 0,
            step_khz: 1,
        }
    }
}
/// Display data only: no radio, codec, cryptography or board-driver dependencies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub slots: heapless::Vec<Slot, MAX_SLOTS>,
    pub radios: heapless::Vec<Radio, 2>,
    pub levels: [u8; MAX_INPUTS],
    pub routes: [(u8, u8); MAX_MIXES],
    pub mixes: heapless::Vec<Width, MAX_MIXES>,
    pub labels: [[u8; 8]; MAX_MIXES],
    pub mix_ids: [u8; MAX_MIXES],
    pub masters: [(i16, bool); MAX_MIXES],
    pub master_supported: bool,
    pub name_supported: bool,
    /// Per mix strip: (left, right) level after the mix's master gain, 0..100 as [`Self::levels`]
    /// (100 = full scale: clipping).  Shown only when [`Self::mix_metered`]; otherwise a strip's
    /// meter is its routed inputs' levels.
    pub mix_levels: [(u8, u8); MAX_MIXES],
    pub mix_metered: bool,
}
impl View {
    pub const fn empty() -> Self {
        Self {
            slots: heapless::Vec::new(),
            radios: heapless::Vec::new(),
            levels: [0; MAX_INPUTS],
            routes: [(NO_INPUT, NO_INPUT); MAX_MIXES],
            mixes: heapless::Vec::new(),
            labels: [[b' '; 8]; MAX_MIXES],
            mix_ids: [0; MAX_MIXES],
            masters: [(0, false); MAX_MIXES],
            master_supported: false,
            name_supported: false,
            mix_levels: [(0, 0); MAX_MIXES],
            mix_metered: false,
        }
    }
    pub fn channels(&self) -> u8 {
        self.slots
            .iter()
            .fold(0u8, |n, s| n.saturating_add(s.channels))
    }
    pub fn slot_of(&self, ch: u8) -> Option<&Slot> {
        self.slots
            .iter()
            .find(|s| ch >= s.first && (ch as u16) < s.first as u16 + s.channels as u16)
    }
    pub fn level(&self, ch: u8) -> u8 {
        self.levels.get(ch as usize).copied().unwrap_or(0)
    }
    /// Mix strip `i`'s (left, right) meter: after its master gain when the rack measures mixes,
    /// else its routed inputs.
    pub fn mix_level(&self, i: usize) -> (u8, u8) {
        if self.mix_metered {
            self.mix_levels.get(i).copied().unwrap_or((0, 0))
        } else {
            let (l, r) = self.routes.get(i).copied().unwrap_or((NO_INPUT, NO_INPUT));
            (self.level(l), self.level(r))
        }
    }
}
type RackView = View;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    pub mix: u8,
    pub left: u8,
    pub right: u8,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Frequency {
        radio: u8,
        khz: u32,
    },
    Settings {
        route: Route,
        master: Option<(i16, bool)>,
    },
    Rename {
        mix: u8,
        name: [u8; 8],
    },
    /// The operator's pick: channel `khz` of group `group` (an index into the rack's plan).
    Pick {
        radio: u8,
        group: u8,
        khz: u32,
    },
}

#[derive(Clone)]
pub struct Ui {
    pub view: RackView,
    show_lock: bool,
    pub locked: bool,
    pub selected: usize,
    home_return: usize,
    radio_focus: Option<usize>,
    radio_screen: Option<usize>,
    radio_draft: u32,
    radio_original: u32,
    editing: bool,
    pub(crate) field: usize,
    draft: (u8, u8),
    draft_master: (i16, bool),
    original_master: (i16, bool),
    picker: Option<crate::picker::Picker>,
    pub(crate) name_editor: Option<crate::name::Editor>,
    original_name: [u8; 8],
    original_id: u8,
    rename_waiting: Option<[u8; 8]>,
    original: (u8, u8),
    awaiting: bool,
    message: &'static str,
}
impl Ui {
    pub fn new() -> Self {
        Self::with_show_lock(cfg!(feature = "show-lock"))
    }
    pub fn with_show_lock(enabled: bool) -> Self {
        Self {
            view: RackView::empty(),
            show_lock: enabled,
            locked: enabled,
            selected: 0,
            home_return: 0,
            radio_focus: None,
            radio_screen: None,
            radio_draft: 0,
            radio_original: 0,
            editing: false,
            field: 0,
            draft: (NO_INPUT, NO_INPUT),
            draft_master: (0, false),
            original_master: (0, false),
            picker: None,
            name_editor: None,
            original_name: [b' '; 8],
            original_id: 0,
            rename_waiting: None,
            original: (NO_INPUT, NO_INPUT),
            awaiting: false,
            message: "",
        }
    }
    #[cfg(feature = "graphics")]
    pub fn graphics(&self, fresh: bool, khz: u32, adc: u8) -> crate::graphics::Frame {
        crate::graphics::Frame {
            view: self.view.clone(),
            radio_focus: self.radio_focus,
            radio_screen: self.radio_screen,
            radio_draft: self.radio_draft,
            show_lock: self.show_lock,
            locked: self.locked,
            selected: self.selected,
            editing: self.editing,
            field: self.field,
            draft: self.draft,
            master: self.draft_master,
            picker: self.picker,
            name_editor: self.name_editor,
            awaiting: self.awaiting,
            message: self.message,
            fresh,
            khz,
            adc,
        }
    }
    /// Home focus on radio `r`'s header (`None`: a mix tile, `selected`), for an entry the
    /// live controller adds to the home cycle (the System button).
    #[cfg(feature = "graphics")]
    pub(crate) fn focus_header(&mut self, r: Option<usize>, x: usize) {
        self.radio_focus = r;
        self.home_return = x;
    }
    /// Return from a child editor to the same radio after an observed count/layout change.
    pub fn open_radio(&mut self,index:usize){
        if let Some(r)=self.view.radios.get(index){self.radio_screen=Some(index);self.field=3;self.radio_original=r.khz;self.radio_draft=r.khz;self.editing=false;self.awaiting=false;self.message="";}
    }
    pub fn open_mix(&mut self,position:usize)->bool {
        if position>=self.view.mixes.len() || self.awaiting {return false;}
        self.selected=position;self.radio_screen=None;self.radio_focus=None;
        self.editing=true;self.field=0;self.picker=None;self.name_editor=None;self.rename_waiting=None;
        self.reset_draft();true
    }
    pub fn observe(&mut self, view: RackView) {
        let selected_id=self.view.mix_ids.get(self.selected).copied().filter(|id|*id!=0);
        let radios_changed = self
            .view
            .radios
            .iter()
            .map(|r| (r.first, r.count))
            .ne(view.radios.iter().map(|r| (r.first, r.count)));
        self.view = view;
        if let Some(id)=selected_id {
            if let Some(position)=self.view.mix_ids[..self.view.mixes.len()].iter().position(|v|*v==id){self.selected=position;}
        }
        if radios_changed {
            self.radio_focus = None;
            self.radio_screen = None;
            self.awaiting = false;
        }
        if let Some(r) = self.radio_screen.and_then(|i| self.view.radios.get(i)) {
            if self.awaiting && r.khz == self.radio_draft {
                self.awaiting = false;
                self.radio_original = r.khz;
                self.message = "Applied / read back";
            }
        }
        let last = if self.show_lock {
            self.view.mixes.len()
        } else {
            self.view.mixes.len().saturating_sub(1)
        };
        if self.selected > last {
            self.selected = last;
            self.editing = false;
            self.picker = None;
            self.name_editor = None;
            self.rename_waiting = None;
            self.awaiting = false;
        }
        if self.editing && self.selected >= self.view.mixes.len() {
            self.editing = false;
            self.picker = None;
            self.name_editor = None;
            self.rename_waiting = None;
            self.awaiting = false;
        }
        if self.editing
            && self.awaiting
            && self.view.mix_ids[self.selected] == self.original_id
            && if let Some(name) = self.rename_waiting {
                self.view.labels[self.selected] == name
            } else {
                self.view.routes[self.selected] == self.draft
                    && (!self.view.master_supported
                        || self.view.masters[self.selected] == self.draft_master)
            }
        {
            self.awaiting = false;
            if let Some(name) = self.rename_waiting.take() {
                self.original_name = name;
                if let Some(editor) = &mut self.name_editor {
                    editor.text = name;
                }
            } else {
                self.original = self.draft;
                self.original_master = self.draft_master;
            }
            self.message = "Applied / read back";
        }
    }
    pub fn disconnect(&mut self) {
        self.radio_focus = None;
        self.radio_screen = None;
        self.locked = self.show_lock;
        self.editing = false;
        self.picker = None;
        self.name_editor = None;
        self.rename_waiting = None;
        self.awaiting = false;
        self.message = "";
    }
    pub fn awaiting(&self) -> bool {
        self.awaiting
    }
    #[cfg(feature = "graphics")]
    /// A channel pick is about to be sent: its frequency is what the readback must show.
    pub(crate) fn begin_pick(&mut self, khz: u32) {
        self.radio_draft = khz;
        self.message = "";
    }
    #[cfg(feature = "graphics")]
    /// A pick failed or timed out: the frequency draft goes back to the radio's frequency.
    pub(crate) fn end_pick(&mut self) {
        if let Some(r) = self.radio_screen.and_then(|i| self.view.radios.get(i)) {
            self.radio_draft = r.khz;
        }
    }
    pub fn submitted(&mut self, accepted: bool) {
        self.awaiting = accepted;
        self.message = if accepted {
            "Applying; awaiting readback"
        } else {
            "Rack busy; press A again"
        };
    }
    pub fn timed_out(&mut self) {
        self.awaiting = false;
        self.message = "Not verified; check rack";
    }
    pub fn rejected(&mut self, message: &'static str) {
        self.awaiting = false;
        self.message = message;
    }
    pub(crate) fn reset_draft(&mut self) {
        self.original_id = self.view.mix_ids[self.selected];
        self.draft = self.view.routes[self.selected];
        self.original = self.draft;
        self.draft_master = self.view.masters[self.selected];
        self.original_master = self.draft_master;
        self.message = "";
    }
    pub fn pending_master(&self) -> Option<(i16, bool)> {
        self.view.master_supported.then_some(self.draft_master)
    }
    fn dirty(&self) -> bool {
        self.draft != self.view.routes[self.selected]
            || (self.view.master_supported && self.draft_master != self.view.masters[self.selected])
    }
    /// A line for the status row (the next action's message replaces it).
    pub fn say(&mut self, message: &'static str) {
        self.message = message;
    }
    /// Navigation and source selection only stage edits. Only explicit Apply emits a command.
    #[inline(never)]
    pub fn input(&mut self, code: u8, fresh: bool) -> Option<Command> {
        if code == 0x85 {
            if self.awaiting {
                return None;
            }
            self.editing = false;
            self.radio_screen = None;
            self.radio_focus = None;
            self.picker = None;
            self.name_editor = None;
            self.message = "";
            return None;
        }
        if code == 0x89 {
            if self.show_lock {
                self.locked = !self.locked;
            }
            return None;
        }
        if code & 0x80 != 0 {
            return None;
        }
        if !fresh || self.view.mixes.is_empty() {
            self.message = "Waiting for rack";
            return None;
        }
        if let Some(mut editor) = self.name_editor {
            match editor.input(code, !self.locked && !self.awaiting) {
                crate::name::Action::Apply if !self.locked && !self.awaiting => {
                    if self.view.mix_ids[self.selected] != self.original_id
                        || self.view.labels[self.selected] != self.original_name
                    {
                        self.message = "Name changed elsewhere; Undo first";
                    } else if let Some(name) = editor.valid() {
                        if name != self.view.labels[self.selected] {
                            self.rename_waiting = Some(name);
                            return Some(Command::Rename {
                                mix: self.selected as u8,
                                name,
                            });
                        }
                    } else {
                        self.message = "Name cannot be empty";
                    }
                }
                crate::name::Action::Apply if self.locked => self.message = "Unlock to apply name",
                crate::name::Action::Undo if !self.awaiting => {
                    editor = crate::name::Editor::new(self.view.labels[self.selected]);
                    self.original_name = editor.text;
                    self.original_id = self.view.mix_ids[self.selected];
                    self.message = "";
                }
                crate::name::Action::Back if !self.awaiting => {
                    self.name_editor = None;
                    self.rename_waiting = None;
                    self.message = "";
                    return None;
                }
                _ => {
                    if !self.awaiting {
                        self.message = "";
                    }
                }
            }
            self.name_editor = Some(editor);
            return None;
        }
        if let Some(mut picker) = self.picker {
            match picker.input(code, &self.view, self.view.mixes[self.selected]) {
                crate::picker::Action::Pick(route) if !self.locked && !self.awaiting => {
                    self.draft = route;
                    self.picker = None;
                    self.message = "";
                }
                crate::picker::Action::Pick(_) => {
                    self.message = "Unlock to change inputs";
                    self.picker = Some(picker);
                }
                crate::picker::Action::Back => self.picker = None,
                _ => self.picker = Some(picker),
            }
            return None;
        }
        if let Some(index) = self.radio_screen {
            let fallback=Radio::new(0,self.view.mixes.len() as u8,0);
            let r=self.view.radios.get(index).unwrap_or(&fallback);
            let code = if code == 5 {
                match self.field {
                    4 => 6,
                    5 => 8,
                    6 => 7,
                    _ => 5,
                }
            } else {
                code
            };
            match code {
                7 if !self.awaiting => {
                    self.radio_screen = None;
                    self.message = "";
                }
                8 if !self.awaiting => {
                    self.radio_draft = r.khz;
                    self.radio_original = r.khz;
                    self.message = "";
                }
                1 => {
                    self.field = if self.field == 0 {
                        4
                    } else if self.field >= 4 {
                        3
                    } else {
                        self.field - 1
                    }
                }
                2 => self.field = if self.field >= 4 { 0 } else { self.field + 1 },
                3 | 4 if self.field >= 4 => {
                    self.field = 4 + (self.field - 4 + if code == 3 { 2 } else { 1 }) % 3
                }
                3 | 4
                    if self.field == 0
                        && !self.awaiting
                        && !self.locked
                        && r.frequency_editable =>
                {
                    self.radio_draft=crate::frequency::frequency_step(self.radio_draft,if code==3{-1}else{1},r.min_khz,r.max_khz,r.step_khz.max(1) as u32).unwrap_or(self.radio_draft);
                    self.message = "";
                }
                6 if !self.awaiting
                    && !self.locked
                    && r.frequency_editable
                    && self.radio_draft != r.khz =>
                {
                    if r.khz != self.radio_original {
                        self.message = "Radio changed elsewhere; Undo first";
                    } else {
                        return Some(Command::Frequency {
                            radio: index as u8,
                            khz: self.radio_draft,
                        });
                    }
                }
                _ => {}
            }
            return None;
        }
        if !self.editing {
            let count = self.view.mixes.len();
            if let Some(r) = self.radio_focus {
                match code {
                    3 | 4 => {
                        if self.show_lock && r + 1 == crate::grid::radios(&self.view) {
                            self.selected = count;
                            self.radio_focus = None;
                        } else {
                            self.radio_focus = Some((r + 1) % crate::grid::radios(&self.view));
                        }
                    }
                    1 | 2 => {
                        self.selected =
                            crate::grid::edge(&self.view, r, code == 1, self.home_return as i32);
                        self.radio_focus = None;
                    }
                    5 => {
                        self.radio_screen = Some(r);
                        self.field = 0;
                        self.radio_draft = self.view.radios.get(r).map_or(0, |r| r.khz);
                        self.radio_original = self.radio_draft;
                        self.message = "";
                    }
                    7 => self.radio_focus = None,
                    _ => {}
                }
            } else if self.show_lock && self.selected == count {
                match code {
                    1 | 2 => self.selected = 0,
                    5 => self.locked = !self.locked,
                    _ => {}
                }
            } else {
                match code {
                    1..=4 => {
                        let cell = crate::grid::cell(&self.view, self.selected);
                        if let Some(i) = crate::grid::neighbor(&self.view, self.selected, code) {
                            self.selected = i;
                        } else {
                            self.home_return = (cell.x + cell.w as i32 / 2) as usize;
                            self.radio_focus = Some(cell.radio);
                        }
                    }
                    5 => {
                        self.editing = true;
                        self.field = 0;
                        self.reset_draft();
                    }
                    _ => {}
                }
            }
            return None;
        }
        let code = if code == 5 {
            match self.field {
                5 => 6,
                6 => 8,
                7 => 7,
                _ => 5,
            }
        } else {
            code
        };
        match code {
            7 if !self.awaiting => {
                self.editing = false;
                self.message = "";
            }
            8 if !self.awaiting => self.reset_draft(),
            1 => {
                self.field = if self.field >= 5 {
                    4
                } else {
                    if self.field == 0 {
                        5
                    } else {
                        self.field - 1
                    }
                };
                if !self.awaiting {
                    self.message = "";
                }
            }
            2 if self.field < 5 => {
                self.field += 1;
                if !self.awaiting {
                    self.message = "";
                }
            }
            2 => self.field = 0,
            3 if self.field >= 5 => self.field = if self.field == 5 { 7 } else { self.field - 1 },
            4 if self.field >= 5 => self.field = if self.field == 7 { 5 } else { self.field + 1 },
            5 if self.field == 0 && !self.awaiting => {
                if self.view.name_supported {
                    self.original_name = self.view.labels[self.selected];
                    self.original_id = self.view.mix_ids[self.selected];
                    self.name_editor = Some(crate::name::Editor::new(self.original_name));
                } else {
                    self.message = "Rename unavailable on this host";
                }
            }
            5 if self.field == 1 && !self.awaiting => {
                self.picker = Some(crate::picker::Picker::new(
                    &self.view,
                    self.view.mixes[self.selected],
                    self.draft,
                ));
            }
            3 | 4 | 5 if self.field == 4 => self.message = "Format fixed by rack firmware",
            3 | 4 | 5 if self.locked || self.awaiting => self.message = "Unlock to change settings",
            3 | 4 if self.field == 2 && self.view.master_supported => {
                self.draft_master.0 =
                    (self.draft_master.0 + if code == 4 { 5 } else { -5 }).clamp(-900, 100);
                self.message = "";
            }
            3 | 4 | 5 if self.field == 3 && self.view.master_supported => {
                self.draft_master.1 = if code == 5 {
                    !self.draft_master.1
                } else {
                    code == 4
                };
                self.message = "";
            }
            6 if !self.locked && !self.awaiting && self.dirty() => {
                if self.view.mix_ids[self.selected] != self.original_id
                    || self.view.routes[self.selected] != self.original
                    || (self.view.master_supported
                        && self.view.masters[self.selected] != self.original_master)
                {
                    self.message = "Changed elsewhere; Undo first";
                    return None;
                }
                let valid = |ch| ch == NO_INPUT || self.view.slot_of(ch).is_some();
                if !valid(self.draft.0) || !valid(self.draft.1) {
                    self.message = "Input no longer available";
                    return None;
                }
                self.rename_waiting = None;
                return Some(Command::Settings {
                    route: Route {
                        mix: self.selected as u8,
                        left: self.draft.0,
                        right: self.draft.1,
                    },
                    master: self.pending_master(),
                });
            }
            6 if self.locked => self.message = "Unlock to apply settings",
            _ => {}
        }
        None
    }
    #[inline(never)]
    pub fn page(&self, mut page: Page, fresh: bool, khz: u32, adc: &str) -> Page {
        row(
            &mut page,
            0,
            0xffff,
            if !self.show_lock {
                "Rack"
            } else if self.locked {
                "Rack | Show lock"
            } else {
                "Rack | Unlocked"
            },
        );
        let mut text = String::<64>::new();
        if khz == 0 {
            let _ = text.push_str("Frequency not reported");
        } else {
            let _ = write!(text, "Frequency {}.{:03} MHz", khz / 1000, khz % 1000);
        }
        row(&mut page, 1, 0xffff, &text);
        row(&mut page, 2, 0xffe0, adc);
        if !fresh {
            row(&mut page, 4, 0xf800, "Waiting for rack status");
            return page;
        }
        if !self.editing {
            row(&mut page, 3, 0x07ff, "Mix / input meters");
            let first = (self.selected / 6) * 6;
            for i in first..self.view.mixes.len().min(first + 6) {
                text.clear();
                let label = label(&self.view, i);
                let (l, r) = self.view.routes[i];
                let _ = write!(
                    text,
                    "{} {}  L{} R{}",
                    if i == self.selected { ">" } else { " " },
                    label,
                    self.view.level(l),
                    self.view.level(r)
                );
                row(&mut page, 4 + i - first, 0xffff, &text);
            }
            row(&mut page, 10, 0xffff, "Up/Down select; C open");
            if self.show_lock {
                row(&mut page, 11, 0xffff, "Hold Y: show lock");
            }
            return page;
        }
        text.clear();
        let _ = write!(text, "{} / inputs", label(&self.view, self.selected));
        row(&mut page, 3, 0x07ff, &text);
        let observed = self.view.routes[self.selected];
        for (i, (name, draft, current)) in [
            ("Left", self.draft.0, observed.0),
            ("Right", self.draft.1, observed.1),
        ]
        .into_iter()
        .enumerate()
        {
            text.clear();
            let _ = write!(
                text,
                "{} {} input: {}",
                if self.field == i { ">" } else { " " },
                name,
                channel(draft)
            );
            row(
                &mut page,
                4 + i,
                if draft == current { 0xffff } else { 0xf800 },
                &text,
            );
        }
        text.clear();
        let _ = write!(
            text,
            "Observed L{} R{}",
            channel(observed.0),
            channel(observed.1)
        );
        row(&mut page, 7, 0xffff, &text);
        row(
            &mut page,
            8,
            if self.draft == observed {
                0x07e0
            } else {
                0xf800
            },
            if self.message.is_empty() {
                if self.draft == observed {
                    "Matches rack"
                } else {
                    "Pending"
                }
            } else {
                self.message
            },
        );
        row(&mut page, 9, 0xffff, "A Apply; X Undo; B Back");
        row(&mut page, 10, 0xffff, "Up/Down L/R; <> change");
        if self.show_lock {
            row(&mut page, 11, 0xffff, "Hold Y: show lock");
        }
        page
    }
}
fn channel(ch: u8) -> String<8> {
    let mut text = String::new();
    if ch == NO_INPUT {
        let _ = text.push_str("Off");
    } else {
        let _ = write!(text, "{}", ch as u16 + 1);
    }
    text
}
fn label(view: &RackView, i: usize) -> String<16> {
    let mut out = String::new();
    for &b in &view.labels[i] {
        let _ = out.push(if (32..=126).contains(&b) {
            b as char
        } else {
            '?'
        });
    }
    if out.trim().is_empty() {
        out.clear();
        let _ = write!(out, "Mix {}", i + 1);
    }
    out
}
fn row(page: &mut Page, index: usize, color: u16, text: &str) {
    let mut out = String::<25>::new();
    for ch in text.chars().take(25) {
        let _ = out.push(if ch.is_ascii_graphic() || ch == ' ' {
            ch
        } else {
            '?'
        });
    }
    page.set_row(index, color, &out).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn radio_headers_open_correct_radio_and_only_apply_writes() {
        let mut u = Ui::with_show_lock(false);
        let mut v = ui().view;
        v.mixes.push(Width::Stereo).unwrap();
        for (first, khz) in [(0, 471552), (1, 486912)] {
            let mut r = Radio::new(first, 1, khz);
            r.frequency_editable = true;
            r.min_khz = 471000;
            r.max_khz = 607000;
            r.step_khz = 25;
            v.radios.push(r).unwrap();
        }
        u.observe(v);
        u.input(4, true);
        assert_eq!(u.selected, 1);
        u.input(1, true);
        assert_eq!(u.radio_focus, Some(1));
        u.input(5, true);
        assert_eq!(u.radio_screen, Some(1));
        assert_eq!(u.input(4, true), None);
        assert_eq!(u.view.radios[1].khz, 486912);
        assert_eq!(u.radio_draft, 486925);
        assert_eq!(
            u.input(6, true),
            Some(Command::Frequency {
                radio: 1,
                khz: 486925
            })
        );
        u.submitted(true);
        assert_eq!(u.input(7, true), None);
        u.observe(u.view.clone());
        assert!(u.awaiting());
        let mut v = u.view.clone();
        v.radios[1].khz = 486925;
        u.observe(v);
        assert!(!u.awaiting());
        assert_eq!(u.message, "Applied / read back");
        u.input(3, true);
        u.input(8, true);
        assert_eq!(u.radio_draft, 486925);
        u.input(7, true);
        assert_eq!(u.radio_screen, None);
        assert_eq!(u.radio_focus, Some(1));
        u.input(3, true);
        assert_eq!(u.radio_focus, Some(0));
        u.input(2, true);
        assert_eq!(u.selected, 0);
    }
    #[test]
    fn disabled_show_lock_stays_editable_and_wraps_without_a_lock_stop() {
        let mut u = Ui::with_show_lock(false);
        u.observe(ui().view);
        for _ in 1..4 {
            u.view.mixes.push(Width::Stereo).unwrap();
        }
        assert!(!u.locked);
        u.input(0x89, true);
        assert!(!u.locked); // hidden shortcut cannot re-enable it
        assert_eq!(u.input(1, true), None);
        assert_eq!(u.radio_focus, Some(0));
        assert_eq!(u.input(2, true), None);
        assert_eq!(u.selected, 0);
        u.input(5, true);
        off(&mut u);
        assert!(u.input(6, true).is_some()); // explicit Apply remains required
        u.disconnect();
        assert!(!u.locked);
        assert!(!u.show_lock);
        assert_eq!(Ui::new().locked, cfg!(feature = "show-lock"));
    }
    #[test]
    fn vertical_wrap_preserves_spatial_navigation_and_never_applies() {
        for count in 1..=16 {
            let mut u = ui();
            for _ in 1..count {
                u.view.mixes.push(Width::Stereo).unwrap();
            }
            assert_eq!(u.input(1, true), None); // first tile -> header
            assert_eq!(u.radio_focus, Some(0));
            assert_eq!(u.input(1, true), None); // header -> bottom left
            assert_eq!(
                u.selected,
                crate::grid::edge(
                    &u.view,
                    0,
                    true,
                    crate::grid::cell(&u.view, 0).x + crate::grid::cell(&u.view, 0).w as i32 / 2
                )
            );
            assert_eq!(u.input(2, true), None); // bottom -> header
            assert_eq!(u.radio_focus, Some(0));
            assert_eq!(u.input(2, true), None);
            assert_eq!(crate::grid::cell(&u.view, u.selected).y, 50); // nearest top-row tile
            u.selected = 0;
            u.input(5, true); // settings
            assert_eq!(u.input(1, true), None);
            assert_eq!(u.field, 5); // Name -> bottom action row
            assert_eq!(u.input(2, true), None);
            assert_eq!(u.field, 0); // bottom -> Name
            for _ in 0..5 {
                assert_eq!(u.input(2, true), None);
            }
            assert_eq!(u.field, 5);
            assert_eq!(u.input(1, true), None);
            assert_eq!(u.field, 4); // footer -> Format stays spatial
            assert_eq!(u.view.routes[0], (0, 1));
        }
    }
    #[test]
    fn rename_is_capability_gated_explicit_and_verified_separately_from_settings() {
        let mut u = ui();
        u.input(5, true);
        u.input(5, true);
        assert!(u.name_editor.is_none());
        u.view.name_supported = true;
        u.view.labels[0] = *b"Vocals  ";
        u.input(5, true);
        for key in [2, 4, 5] {
            assert_eq!(u.input(key, true), None);
        }
        assert_eq!(u.name_editor.unwrap().text, *b"Vocals  "); // locked
        u.input(0x89, true);
        u.input(5, true); // A replaces V
        assert_eq!(u.view.labels[0], *b"Vocals  ");
        let command = u.input(6, true).unwrap();
        assert_eq!(
            command,
            Command::Rename {
                mix: 0,
                name: *b"Aocals  "
            }
        );
        u.submitted(true);
        assert_eq!(u.input(7, true), None); // cannot hide in-flight operation
        assert!(u.name_editor.is_some());
        u.observe(u.view.clone());
        assert!(u.awaiting());
        let mut v = u.view.clone();
        v.labels[0] = *b"Aocals  ";
        u.observe(v);
        assert!(!u.awaiting());
        assert_eq!(u.message, "Applied / read back");
        u.input(7, true);
        assert!(u.name_editor.is_none());
        assert!(!u.dirty());
        assert_eq!(u.view.routes[0], (0, 1));
    }
    #[test]
    fn rename_conflicts_undo_blank_timeout_and_disconnect_do_not_write() {
        let mut u = ui();
        u.view.name_supported = true;
        u.view.labels[0] = *b"Old     ";
        for key in [0x89, 5, 5, 2, 4, 5] {
            u.input(key, true);
        }
        let mut v = u.view.clone();
        v.labels[0] = *b"Remote  ";
        u.observe(v);
        assert_eq!(u.input(6, true), None);
        assert_eq!(u.message, "Name changed elsewhere; Undo first");
        u.input(8, true);
        assert_eq!(u.name_editor.unwrap().text, *b"Remote  ");
        let mut v = u.view.clone();
        v.mix_ids[0] = 2;
        u.observe(v);
        assert_eq!(u.input(6, true), None); // stable identity changed, even with the same label
        u.input(8, true);
        u.name_editor.as_mut().unwrap().text = [b' '; 8];
        assert_eq!(u.input(6, true), None);
        assert_eq!(u.message, "Name cannot be empty");
        u.name_editor.as_mut().unwrap().text = *b"New     ";
        assert!(u.input(6, true).is_some());
        u.submitted(true);
        u.timed_out();
        assert!(!u.awaiting());
        assert_eq!(u.name_editor.unwrap().text, *b"New     ");
        u.disconnect();
        assert!(u.name_editor.is_none());
        assert_eq!(u.input(6, true), None);
    }
    fn ui() -> Ui {
        let mut ui = Ui::with_show_lock(true);
        let mut view = RackView::empty();
        view.mixes.push(Width::Stereo).unwrap();
        view.slots
            .push(Slot {
                name: "Analog".try_into().unwrap(),
                channels: 2,
                first: 0,
                lock: None,
            })
            .unwrap();
        view.routes[0] = (0, 1);
        view.mix_ids[0] = 1;
        ui.observe(view);
        ui
    }
    fn off(ui: &mut Ui) {
        ui.field = 1;
        ui.input(5, true); // open source grid
        ui.input(2, true); // Off below the only source row
        ui.input(5, true); // stage, never apply
    }
    #[test]
    fn joystick_only_lock_staging_apply_and_long_home() {
        let mut u = ui();
        u.input(1, true);
        u.input(4, true);
        u.input(5, true);
        assert!(!u.locked);
        u.observe(u.view.clone());
        assert_eq!(u.selected, 1);
        u.input(2, true);
        u.input(5, true);
        off(&mut u);
        let original = u.view.routes[0];
        for _ in 0..4 {
            u.input(2, true);
        }
        assert_eq!(u.field, 5);
        assert_eq!(u.view.routes[0], original);
        assert!(u.input(5, true).is_some());
        assert_eq!(u.input(0x85, true), None);
        assert!(!u.editing);
        assert_eq!(u.view.routes[0], original);
    }
    #[test]
    fn spatial_grid_header_and_footer_navigation_never_applies() {
        let mut u = ui();
        for _ in 1..8 {
            u.view.mixes.push(Width::Stereo).unwrap();
        }
        // one radio: its mixes in one column, top to bottom
        u.input(2, true);
        assert_eq!(u.selected, 1);
        u.input(1, true);
        assert_eq!(u.selected, 0);
        u.input(1, true);
        assert_eq!(u.radio_focus, Some(0));
        u.input(2, true);
        assert_eq!(u.selected, 0);
        let next = crate::grid::neighbor(&u.view, 0, 2).unwrap();
        u.input(2, true);
        assert_eq!(u.selected, next);
        u.selected = 7;
        u.input(1, true);
        assert_eq!(u.selected, 6);
        // nothing beside a tile in one column: left and right stay on it
        u.input(4, true);
        assert_eq!(u.selected, 6);
        u.input(3, true);
        assert_eq!(u.selected, 6);
        u.selected = 0;
        u.input(5, true);
        for _ in 0..5 {
            u.input(2, true);
        }
        for (key, i) in [(4, 6), (4, 7), (4, 5), (3, 7), (3, 6), (3, 5)] {
            assert_eq!(u.input(key, true), None);
            assert_eq!(u.field, i);
        }
        u.input(1, true);
        assert_eq!(u.field, 4);
        assert_eq!(u.draft, u.view.routes[0]);
    }
    #[test]
    fn lock_staging_and_observed_readback() {
        let mut u = ui();
        u.input(5, true);
        off(&mut u);
        assert!(!u.dirty());
        assert!(u.picker.is_some());
        u.input(7, true);
        u.input(0x89, true);
        off(&mut u);
        let Command::Settings { route: r, .. } = u.input(6, true).unwrap() else {
            panic!("expected settings");
        };
        assert_eq!((r.left, r.right), (NO_INPUT, NO_INPUT));
        u.submitted(true);
        assert_eq!(u.input(6, true), None);
        u.observe(u.view.clone());
        assert!(u.awaiting());
        let mut v = u.view.clone();
        v.routes[0] = (NO_INPUT, NO_INPUT);
        u.observe(v);
        assert!(!u.awaiting());
    }
    #[test]
    fn busy_stale_held_and_disconnect_never_replay_apply() {
        let mut u = ui();
        u.input(0x89, true);
        u.input(5, true);
        off(&mut u);
        assert_eq!(u.input(6, false), None);
        assert_eq!(u.input(0x86, true), None);
        assert!(u.input(6, true).is_some());
        u.submitted(false);
        assert!(u.input(6, true).is_some());
        u.submitted(true);
        u.timed_out();
        assert!(!u.awaiting());
        u.disconnect();
        assert!(u.locked);
        assert_eq!(u.input(6, true), None);
    }
    #[test]
    fn external_change_requires_explicit_undo() {
        let mut u = ui();
        u.input(0x89, true);
        u.input(5, true);
        off(&mut u);
        let mut v = u.view.clone();
        v.routes[0] = (1, 1);
        u.observe(v);
        assert_eq!(u.input(6, true), None);
        assert_eq!(u.message, "Changed elsewhere; Undo first");
        u.input(8, true);
        assert_eq!(u.draft, (1, 1));
        assert!(!u.dirty());
    }
    #[test]
    fn master_edits_wait_for_both_route_and_master_readback() {
        let mut u = ui();
        u.view.master_supported = true;
        u.input(0x89, true);
        u.input(5, true);
        u.input(2, true);
        u.input(2, true);
        u.input(3, true);
        assert_eq!(u.pending_master(), Some((-5, false)));
        u.input(2, true);
        u.input(4, true);
        assert_eq!(u.pending_master(), Some((-5, true)));
        assert!(u.input(6, true).is_some());
        u.submitted(true);
        u.observe(u.view.clone());
        assert!(u.awaiting());
        let mut v = u.view.clone();
        v.masters[0] = (-5, true);
        u.observe(v);
        assert!(!u.awaiting());
        u.input(1, true);
        u.input(3, true);
        let mut v = u.view.clone();
        v.masters[0] = (0, false);
        u.observe(v);
        assert_eq!(u.input(6, true), None);
        u.input(8, true);
        assert_eq!(u.pending_master(), Some((0, false)));
    }
    #[test]
    fn unavailable_controls_and_format_cannot_change_state() {
        let mut u = ui();
        u.input(0x89, true);
        u.input(5, true);
        u.input(2, true);
        u.input(2, true);
        u.input(4, true);
        assert_eq!(u.pending_master(), None);
        assert!(!u.dirty());
        u.input(2, true);
        u.input(2, true);
        u.input(4, true);
        assert_eq!(u.view.mixes[0], Width::Stereo);
        assert_eq!(u.input(6, true), None);
    }
}
