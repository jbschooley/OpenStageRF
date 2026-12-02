// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
//! Shared bounded mix-list edits. The host supplies exact profile admission;
//! this crate knows neither codecs nor radios, and never invents capacity.
pub mod record;
use heapless::Vec;
pub const MAX: usize = 16;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    Mono,
    Stereo,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mix {
    pub id: u8,
    pub width: Width,
    pub active: bool,
}
pub type Entries = Vec<Mix, MAX>;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    pub used: u32,
    pub total: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    NoCapacity,
    NoProfile,
    LastMix,
    Unavailable,
    Stale,
    Unverified,
    Confirm(u8),
}
/// Admission is evaluated for the whole ordered layout, not a sum of guessed
/// mono/stereo slots. Host adapters use their actual registered link profiles.
pub trait Admission {
    fn usage(&self, mode: u8, entries: &[Mix]) -> Result<Usage, Error>;
    /// Presentation only: one mono is one unit, one stereo is two. Admission
    /// still uses exact registered rows and wire budgets, never these counts.
    fn unit_capacity(&self, mode: u8) -> u16 {
        let mut best = 0;
        for width in [Width::Mono, Width::Stereo] {
            let mut entries = Entries::new();
            for id in 0..MAX {
                let _ = entries.push(Mix { id: id as u8, width, active: true });
                if self.usage(mode, &entries).is_ok() {
                    best = best.max(capacity_units(&entries));
                }
            }
        }
        best
    }
}
/// Number of active audio capacity units, excluding retained inactive mixes.
pub fn capacity_units(entries: &[Mix]) -> u16 {
    entries.iter().filter(|m| m.active).map(|m| if m.width == Width::Mono { 1 } else { 2 }).sum()
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub mode: u8,
    pub entries: Entries,
}
impl Layout {
    pub fn canonical(mut self) -> Self {
        let mut entries = Entries::new();
        for active in [true, false] {
            for mix in self.entries.iter().filter(|m| m.active == active) {
                let _ = entries.push(*mix);
            }
        }
        self.entries = entries;
        self
    }
    pub fn validate(&self) -> Result<(), Error> {
        let mut ids = 0u16;
        let mut active = 0;
        for mix in &self.entries {
            if mix.id as usize >= MAX || ids & (1 << mix.id) != 0 {
                return Err(Error::Invalid);
            }
            ids |= 1 << mix.id;
            active += mix.active as usize;
        }
        if active == 0 {
            return Err(Error::LastMix);
        }
        Ok(())
    }
}
/// Device-independent settings for a stable mix definition, including inactive ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings { pub left: u8, pub right: u8, pub gain: i16, pub mute: bool }
impl Settings {
    pub const SILENT: Self = Self { left:255, right:255, gain:0, mute:false };
    pub fn valid(self) -> bool {
        [self.left,self.right].iter().all(|v| *v==255 || *v<32) && (-900..=100).contains(&self.gain)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Definition { pub name: [u8;8], pub settings: Settings }
impl Definition {
    pub fn valid(self) -> bool {
        self.settings.valid() && self.name.iter().all(|b| b.is_ascii_alphanumeric() || *b==b' ' || *b==b'-')
    }
}
/// Compare-before-write prevents a staged edit overwriting a concurrent setting change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DefinitionEdit { pub id:u8, pub before:Definition, pub after:Definition }
pub type DefinitionEdits = Vec<DefinitionEdit, MAX>;
pub fn validate_definitions(edits:&[DefinitionEdit], layout:&Layout) -> Result<(),Error> {
    let mut seen=0u16;
    for e in edits {
        if e.id as usize>=MAX || seen&(1<<e.id)!=0 || !layout.entries.iter().any(|m|m.id==e.id)
            || !e.before.valid() || !e.after.valid() {return Err(Error::Invalid);}
        seen|=1<<e.id;
    }
    Ok(())
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub definitions: DefinitionEdits,
    pub radio: u8,
    pub revision: u32,
    pub layout: Layout,
    pub confirm_deactivation: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    definitions: DefinitionEdits,
    radio: u8,
    revision: u32,
    original: Layout,
    desired: Layout,
    /// IDs not owned by another radio. Existing local inactive IDs are allowed.
    available: u16,
    confirm_deactivation: bool,
}
impl Draft {
    pub fn new(
        radio: u8,
        revision: u32,
        layout: Layout,
        available: u16,
        host: &impl Admission,
    ) -> Result<Self, Error> {
        layout.validate()?;
        host.usage(layout.mode, &layout.entries)?;
        if layout.entries.iter().any(|m| available & (1 << m.id) == 0) {
            return Err(Error::Unavailable);
        }
        let layout = layout.canonical();
        Ok(Self {
            definitions: DefinitionEdits::new(),
            radio,
            revision,
            original: layout.clone(),
            desired: layout,
            available,
            confirm_deactivation: false,
        })
    }
    pub fn radio(&self) -> u8 {
        self.radio
    }
    pub fn layout(&self) -> &Layout {
        &self.desired
    }
    pub fn entry_changed(&self, index: usize) -> bool {
        self.desired.entries.get(index) != self.original.entries.get(index)
    }
    pub fn changed(&self) -> bool {
        self.desired != self.original || !self.definitions.is_empty()
    }
    pub fn usage(&self, host: &impl Admission) -> Result<Usage, Error> {
        host.usage(self.desired.mode, &self.desired.entries)
    }
    pub fn cancel(&mut self) {
        self.definitions.clear();
        self.desired = self.original.clone();
        self.confirm_deactivation = false;
    }
    pub fn request(&self) -> Request {
        Request {
            definitions: self.definitions.clone(),
            radio: self.radio,
            revision: self.revision,
            layout: self.desired.clone(),
            confirm_deactivation: self.confirm_deactivation,
        }
    }
    pub fn definition(&self, id:u8, fallback:Definition) -> Definition {
        self.definitions.iter().find(|e|e.id==id).map_or(fallback,|e|e.after)
    }
    pub fn edit_definition(&mut self,id:u8,before:Definition,after:Definition) -> Result<(),Error> {
        if !self.desired.entries.iter().any(|m|m.id==id) || !before.valid() || !after.valid() {return Err(Error::Invalid);}
        if let Some(i)=self.definitions.iter().position(|e|e.id==id) {
            if self.definitions[i].before!=before {return Err(Error::Stale);}
            if before==after {self.definitions.remove(i);} else {self.definitions[i].after=after;}
        } else if before!=after {
            self.definitions.push(DefinitionEdit{id,before,after}).map_err(|_|Error::NoCapacity)?;
        }
        Ok(())
    }
    fn replace(&mut self, next: Layout, host: &impl Admission) -> Result<(), Error> {
        next.validate()?;
        host.usage(next.mode, &next.entries)?;
        self.definitions.retain(|e|next.entries.iter().any(|m|m.id==e.id));
        self.desired = next.canonical();
        Ok(())
    }
    pub fn add(&mut self, id: u8, width: Width, host: &impl Admission) -> Result<(), Error> {
        if id as usize >= MAX
            || self.available & (1 << id) == 0
            || self.desired.entries.iter().any(|m| m.id == id)
        {
            return Err(Error::Unavailable);
        }
        let mut next = self.desired.clone();
        next.entries
            .push(Mix {
                id,
                width,
                active: true,
            })
            .map_err(|_| Error::NoCapacity)?;
        self.replace(next, host)
    }
    pub fn next_id(&self) -> Option<u8> {
        (0..MAX as u8).find(|id| {
            self.available & (1 << id) != 0 && !self.desired.entries.iter().any(|m| m.id == *id)
        })
    }
    pub fn can_add_width(&self, width: Width, host: &impl Admission) -> bool {
        self.next_id().is_some_and(|id| {
            let mut d = self.clone();
            d.add(id, width, host).is_ok()
        })
    }
    pub fn can_add(&self, host: &impl Admission) -> bool {
        self.can_add_width(Width::Mono, host) || self.can_add_width(Width::Stereo, host)
    }
    pub fn remove(&mut self, index: usize, host: &impl Admission) -> Result<(), Error> {
        if index >= self.desired.entries.len() {
            return Err(Error::Invalid);
        }
        let mut next = self.desired.clone();
        next.entries.remove(index);
        self.replace(next, host)
    }
    pub fn width(
        &mut self,
        index: usize,
        width: Width,
        host: &impl Admission,
    ) -> Result<(), Error> {
        let mut next = self.desired.clone();
        next.entries.get_mut(index).ok_or(Error::Invalid)?.width = width;
        self.replace(next, host)
    }
    pub fn can_width(&self, index: usize, width: Width, host: &impl Admission) -> bool {
        let mut d = self.clone();
        d.width(index, width, host).is_ok()
    }
    pub fn can_stereo(&self, index: usize, host: &impl Admission) -> bool {
        self.can_width(index, Width::Stereo, host)
    }
    pub fn activate(
        &mut self,
        index: usize,
        active: bool,
        host: &impl Admission,
    ) -> Result<(), Error> {
        let mut next = self.desired.clone();
        next.entries.get_mut(index).ok_or(Error::Invalid)?.active = active;
        self.replace(next, host)
    }
    pub fn move_to(&mut self, from: usize, to: usize, host: &impl Admission) -> Result<(), Error> {
        let mut next = self.desired.clone();
        if from >= next.entries.len() || to >= next.entries.len() {
            return Err(Error::Invalid);
        }
        if next.entries[from].active != next.entries[to].active {
            return Err(Error::Invalid);
        }
        let mix = next.entries.remove(from);
        next.entries.insert(to, mix).map_err(|_| Error::Invalid)?;
        self.replace(next, host)
    }
    /// The proposed mode never moves a mix to another radio or changes width.
    /// Overflow is retained inactive, in list order; widening a mode does not
    /// silently reactivate anything. A refused confirmation changes nothing.
    pub fn mode(&mut self, mode: u8, confirmed: bool, host: &impl Admission) -> Result<(), Error> {
        let mut next = self.desired.clone();
        next.mode = mode;
        let mut count = 0;
        loop {
            match host.usage(mode, &next.entries) {
                Ok(_) => break,
                Err(Error::NoCapacity | Error::NoProfile) => {
                    if next.entries.iter().filter(|m| m.active).count() <= 1 {
                        return Err(Error::NoProfile);
                    }
                    next.entries
                        .iter_mut()
                        .rev()
                        .find(|m| m.active)
                        .unwrap()
                        .active = false;
                    count += 1;
                }
                Err(e) => return Err(e),
            }
        }
        if count > 0 && !confirmed {
            return Err(Error::Confirm(count));
        }
        self.replace(next, host)?;
        self.confirm_deactivation |= count > 0 && confirmed;
        Ok(())
    }
}

/// Exact registered rows advertised by a host for one chosen mode/radio. A UI
/// can run admission without linking radio/codec code or guessing slot costs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub count: u8,
    pub stereo_mask: u16,
    pub used: u32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Catalog {
    mode: u8,
    total: u32,
    rows: Vec<Row, 128>,
}
impl Catalog {
    pub fn new(mode: u8, total: u32) -> Result<Self, Error> {
        if total == 0 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            mode,
            total,
            rows: Vec::new(),
        })
    }
    pub fn total(&self) -> u32 {
        self.total
    }
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }
    pub fn insert(&mut self, row: Row) -> Result<(), Error> {
        if row.count == 0
            || row.count as usize > MAX
            || (row.stereo_mask as u32 >> row.count) != 0
            || row.used > self.total
            || self
                .rows
                .iter()
                .any(|r| r.count == row.count && r.stereo_mask == row.stereo_mask)
        {
            return Err(Error::Invalid);
        }
        self.rows.push(row).map_err(|_| Error::NoCapacity)
    }
}
impl Admission for Catalog {
    fn unit_capacity(&self, mode: u8) -> u16 {
        if mode != self.mode { return 0; }
        self.rows.iter().map(|r| r.count as u16 + r.stereo_mask.count_ones() as u16).max().unwrap_or(0)
    }
    fn usage(&self, mode: u8, entries: &[Mix]) -> Result<Usage, Error> {
        if mode != self.mode {
            return Err(Error::Invalid);
        }
        let layout = Layout {
            mode,
            entries: Entries::from_slice(entries).map_err(|_| Error::Invalid)?,
        };
        layout.validate()?;
        let mut count = 0;
        let mut mask = 0;
        for mix in entries.iter().filter(|m| m.active) {
            if mix.width == Width::Stereo {
                mask |= 1 << count;
            }
            count += 1;
        }
        self.rows
            .iter()
            .find(|row| row.count == count && row.stereo_mask == mask)
            .map(|r| Usage {
                used: r.used,
                total: self.total,
            })
            .ok_or(Error::NoProfile)
    }
}

#[cfg(test)]
mod capacity_tests {
    use super::*;
    #[test]
    fn staged_definitions_preserve_original_compare_value_and_cancel_cleanly() {
        let mut catalog=Catalog::new(0,4).unwrap();catalog.insert(Row{count:1,stereo_mask:0,used:1}).unwrap();
        let layout=Layout{mode:0,entries:[Mix{id:1,width:Width::Mono,active:true},Mix{id:9,width:Width::Mono,active:false}].into_iter().collect()};
        let mut draft=Draft::new(0,7,layout,u16::MAX,&catalog).unwrap();
        let before=Definition{name:[b' ';8],settings:Settings::SILENT};let mut after=before;after.settings.gain=-120;
        draft.edit_definition(9,before,after).unwrap();assert!(draft.changed());
        assert_eq!(draft.definition(9,before),after);
        assert_eq!(draft.edit_definition(9,after,before),Err(Error::Stale));
        assert_eq!(draft.request().definitions[0].before,before);
        draft.edit_definition(9,before,before).unwrap();assert!(!draft.changed());
        draft.edit_definition(9,before,after).unwrap();draft.remove(1,&catalog).unwrap();assert!(draft.request().definitions.is_empty());
        draft.cancel();assert!(!draft.changed());assert_eq!(draft.layout().entries.len(),2);
        assert_eq!(draft.edit_definition(7,before,after),Err(Error::Invalid));
    }
    #[test]
    fn unit_counts_are_independent_of_wire_bit_percentages() {
        let mut catalog = Catalog::new(6, 303).unwrap();
        catalog.insert(Row { count: 1, stereo_mask: 1, used: 301 }).unwrap();
        catalog.insert(Row { count: 2, stereo_mask: 0, used: 303 }).unwrap();
        let stereo = [Mix { id: 3, width: Width::Stereo, active: true }];
        let mono = [Mix { id: 3, width: Width::Mono, active: true }, Mix { id: 9, width: Width::Mono, active: true }];
        assert_eq!(catalog.unit_capacity(6), 2);
        assert_eq!(capacity_units(&stereo), 2);
        assert_eq!(capacity_units(&mono), 2);
        assert_eq!(catalog.usage(6, &stereo).unwrap().used, 301);
        assert_eq!(catalog.usage(6, &mono).unwrap().used, 303);
        assert_eq!(capacity_units(&[Mix { id: 14, width: Width::Stereo, active: false }]), 0);
    }
}
