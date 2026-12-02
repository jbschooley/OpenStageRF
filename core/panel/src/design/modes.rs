// SPDX-License-Identifier: AGPL-3.0-or-later
//! Operator-selected mode edits. Admission comes from the host; no guessed budgets.
use super::{
    components::{self as c, ListState, Row},
    screens::{self, Screen},
};
use embedded_graphics::{pixelcolor::Rgb565, prelude::*};
use heapless::Vec;
use osrf_mix_layout::{Admission, Draft, Error, Layout, Request};

#[derive(Clone, Copy)]
pub struct Choice<'a> {
    pub id: u8,
    pub name: &'a str,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Save(Request),
    Closed,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Controller {
    draft: Draft,
    pub list: ListState,
    confirm: Option<u8>,
    confirm_selected: bool,
    first: usize,
    pending: Option<Request>,
    unverified: Option<Request>,
    stale: bool,
    error: Option<Error>,
}
impl Controller {
    pub fn new(draft: Draft, choices: &[Choice<'_>]) -> Result<Self, Error> {
        if choices.is_empty()
            || choices.len() > 16
            || choices
                .iter()
                .enumerate()
                .any(|(i, c)| choices[..i].iter().any(|o| o.id == c.id))
        {
            return Err(Error::Invalid);
        }
        let selected = choices
            .iter()
            .position(|c| c.id == draft.layout().mode)
            .ok_or(Error::Unavailable)?;
        Ok(Self {
            draft,
            list: ListState::new(selected, choices.len(), 5),
            confirm: None,
            confirm_selected: false,
            first: 0,
            pending: None,
            unverified: None,
            stale: false,
            error: None,
        })
    }
    pub fn draft(&self) -> &Draft {
        &self.draft
    }
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }
    pub fn failed(&mut self, error: Error) {
        self.unverified = if error == Error::Unverified {
            self.pending.take()
        } else {
            None
        };
        self.pending = None;
        self.error = Some(error);
        self.stale |= error == Error::Stale;
    }
    pub fn observe(&mut self, revision: u32, layout: &Layout) -> Option<Event> {
        if revision.wrapping_sub(self.draft.request().revision) as i32 <= 0 {
            return None;
        }
        if self
            .pending
            .as_ref()
            .or(self.unverified.as_ref())
            .is_some_and(|r| r.layout == *layout)
        {
            self.pending = None;
            self.unverified = None;
            self.error = None;
            return Some(Event::Closed);
        }
        self.pending = None;
        self.confirm = None;
        self.stale = true;
        self.error = Some(Error::Stale);
        None
    }
    fn inactive(&self, mode: u8, host: &impl Admission) -> Result<Vec<u8, 16>, Error> {
        let mut trial = self.draft.clone();
        trial.mode(mode, true, host)?;
        Ok(self
            .draft
            .layout()
            .entries
            .iter()
            .filter(|m| {
                m.active
                    && trial
                        .layout()
                        .entries
                        .iter()
                        .any(|n| n.id == m.id && !n.active)
            })
            .map(|m| m.id)
            .collect())
    }
    /// Same physical key codes as the live adapter. Back saves once; X cancels.
    pub fn input(
        &mut self,
        key: u8,
        choices: &[Choice<'_>],
        host: &impl Admission,
    ) -> Result<Option<Event>, Error> {
        if self.pending() {
            return Ok(None);
        }
        if key == 8 {
            self.draft.cancel();
            return Ok(Some(Event::Closed));
        }
        if self.error.is_some() {
            if matches!(key, 5 | 7) {
                self.error = None;
            }
            return Ok(None);
        }
        if self.stale || self.unverified.is_some() {
            return Ok(None);
        }
        if let Some(mode) = self.confirm {
            match key {
                3 => self.confirm_selected = false,
                4 => self.confirm_selected = true,
                1 | 2 => {
                    let count = self.inactive(mode, host)?.len();
                    let pages = ((count + 3) / 4).max(1);
                    self.first =
                        ((self.first / 4 + if key == 2 { 1 } else { pages - 1 }) % pages) * 4;
                }
                5 => {
                    if self.confirm_selected {
                        self.draft.mode(mode, true, host)?;
                    }
                    self.confirm = None;
                }
                7 => self.confirm = None,
                _ => {}
            }
            return Ok(None);
        }
        match key {
            1 | 2 => self
                .list
                .step(if key == 1 { -1 } else { 1 }, choices.len(), 5),
            5 => {
                let mode = choices.get(self.list.selected).ok_or(Error::Invalid)?.id;
                match self.draft.mode(mode, false, host) {
                    Err(Error::Confirm(_)) => {
                        self.confirm = Some(mode);
                        self.confirm_selected = false;
                        self.first = 0;
                    }
                    other => other?,
                }
            }
            6 | 7 => {
                if !self.draft.changed() {
                    return Ok(Some(Event::Closed));
                }
                // Recheck the complete draft, then wait for observed application.
                self.draft.usage(host)?;
                let request = self.draft.request();
                self.pending = Some(request.clone());
                return Ok(Some(Event::Save(request)));
            }
            _ => {}
        }
        Ok(None)
    }
    pub fn paint<D: DrawTarget<Color = Rgb565>>(
        &self,
        d: &mut D,
        choices: &[Choice<'_>],
        names: &[[u8; 8]; 16],
        host: &impl Admission,
    ) -> Result<(), D::Error> {
        if self.pending() {
            screens::paint(
                &Screen::Message {
                    title: "Saving",
                    line1: "Changing mode",
                    line2: "Waiting for confirmation",
                    error: false,
                },
                d,
            )?;
            return c::footer(d, "", "Saving");
        }
        if self.stale || self.unverified.is_some() || self.error.is_some() {
            screens::paint(
                &Screen::Message {
                    title: "Mode not confirmed",
                    line1: if self.stale {
                        "Configuration changed"
                    } else {
                        "Check current settings"
                    },
                    line2: "Reopen with current settings",
                    error: true,
                },
                d,
            )?;
            return c::footer(d, "X: Discard", "");
        }
        if let Some(mode) = self.confirm {
            let ids = self.inactive(mode, host).unwrap_or_default();
            let labels: Vec<&str, 16> = ids
                .iter()
                .map(|id| {
                    core::str::from_utf8(&names[*id as usize])
                        .unwrap_or("")
                        .trim()
                })
                .collect();
            return screens::paint(
                &Screen::Confirm {
                    mode: choices.iter().find(|c| c.id == mode).map_or("", |c| c.name),
                    inactive: &labels,
                    first: self.first,
                    confirm_selected: self.confirm_selected,
                },
                d,
            );
        }
        let rows: Vec<Row<'_>, 16> = choices
            .iter()
            .map(|choice| {
                let mut trial = self.draft.clone();
                let result = trial.mode(choice.id, true, host);
                Row {
                    label: choice.name,
                    value: if choice.id == self.draft.layout().mode {
                        "Selected"
                    } else {
                        ""
                    },
                    changed: choice.id == self.draft.layout().mode && self.draft.changed(),
                    enabled: result.is_ok(),
                }
            })
            .collect();
        screens::paint(
            &Screen::List {
                title: "Mode",
                context: "Radio",
                rows: &rows,
                list: self.list,
                note: "Back saves; X cancels",
                footer: ("B: Back", "Select"),
            },
            d,
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use osrf_mix_layout::{Mix, Usage, Width};
    struct Host;
    impl Admission for Host {
        fn usage(&self, mode: u8, entries: &[Mix]) -> Result<Usage, Error> {
            let total = match mode {
                0 => 4,
                1 => 2,
                2 => 16,
                _ => return Err(Error::Unavailable),
            };
            let used = entries
                .iter()
                .filter(|m| m.active)
                .map(|m| if m.width == Width::Stereo { 2 } else { 1 })
                .sum();
            if used > total {
                Err(Error::NoCapacity)
            } else {
                Ok(Usage { used, total })
            }
        }
    }
    const CHOICES: [Choice<'static>; 4] = [
        Choice {
            id: 0,
            name: "Standard",
        },
        Choice {
            id: 1,
            name: "Low latency",
        },
        Choice {
            id: 2,
            name: "Wide",
        },
        Choice {
            id: 3,
            name: "Unavailable",
        },
    ];
    fn make() -> Controller {
        let entries = (0..4)
            .map(|id| Mix {
                id,
                width: Width::Mono,
                active: id < 3,
            })
            .collect();
        Controller::new(
            Draft::new(0, 7, Layout { mode: 0, entries }, u16::MAX, &Host).unwrap(),
            &CHOICES,
        )
        .unwrap()
    }
    fn key(c: &mut Controller, k: u8) -> Option<Event> {
        c.input(k, &CHOICES, &Host).unwrap()
    }
    #[test]
    fn overflow_needs_explicit_confirmation_and_back_saves_once() {
        let mut c = make();
        key(&mut c, 2);
        key(&mut c, 5);
        assert_eq!(c.confirm, Some(1));
        assert!(!c.confirm_selected);
        assert_eq!(c.draft.layout().mode, 0);
        key(&mut c, 5);
        assert!(c.confirm.is_none());
        assert!(!c.draft.changed());
        key(&mut c, 5);
        key(&mut c, 4);
        key(&mut c, 5);
        assert_eq!(c.draft.layout().mode, 1);
        assert_eq!(
            c.draft.layout().entries.iter().filter(|m| m.active).count(),
            2
        );
        assert_eq!(c.draft.layout().entries.len(), 4);
        let Event::Save(r) = key(&mut c, 7).unwrap() else {
            panic!()
        };
        assert!(r.confirm_deactivation);
        assert!(c.pending());
        assert_eq!(key(&mut c, 7), None);
        assert_eq!(key(&mut c, 8), None);
        assert_eq!(c.observe(7, &r.layout), None);
        assert_eq!(c.observe(8, &r.layout), Some(Event::Closed));
    }
    #[test]
    fn widening_has_no_popup_and_never_reactivates_old_entries() {
        let mut c = make();
        key(&mut c, 2);
        key(&mut c, 2);
        key(&mut c, 5);
        assert!(c.confirm.is_none());
        assert_eq!(c.draft.layout().mode, 2);
        assert!(
            !c.draft
                .layout()
                .entries
                .iter()
                .find(|m| m.id == 3)
                .unwrap()
                .active
        );
        assert!(!c.draft.request().confirm_deactivation);
        key(&mut c, 8);
        assert!(!c.draft.changed());
    }
    #[test]
    fn stale_or_uncertain_mode_changes_are_not_replayed() {
        let mut c = make();
        key(&mut c, 2);
        key(&mut c, 2);
        key(&mut c, 5);
        let Event::Save(r) = key(&mut c, 7).unwrap() else {
            panic!()
        };
        c.failed(Error::Unverified);
        key(&mut c, 7);
        assert_eq!(key(&mut c, 7), None);
        assert_eq!(c.observe(8, &r.layout), Some(Event::Closed));
        let mut c = make();
        let external = c.draft.layout().clone();
        assert_eq!(c.observe(8, &external), None);
        key(&mut c, 5);
        assert_eq!(key(&mut c, 7), None);
        assert!(c.stale);
        assert_eq!(key(&mut c, 8), Some(Event::Closed));
    }
    #[test]
    fn unavailable_modes_do_not_mutate_and_choices_wrap() {
        let mut c = make();
        key(&mut c, 1);
        assert_eq!(c.list.selected, 3);
        assert_eq!(c.input(5, &CHOICES, &Host), Err(Error::Unavailable));
        assert!(!c.draft.changed());
        key(&mut c, 2);
        assert_eq!(c.list.selected, 0);
        let duplicate = [CHOICES[0], CHOICES[0]];
        assert_eq!(
            Controller::new(c.draft.clone(), &duplicate),
            Err(Error::Invalid)
        );
    }
    #[test]
    fn overflow_names_can_page_in_both_directions() {
        let entries = (0..12)
            .map(|id| Mix {
                id,
                width: Width::Mono,
                active: true,
            })
            .collect();
        let draft = Draft::new(0, 7, Layout { mode: 2, entries }, u16::MAX, &Host).unwrap();
        let mut c = Controller::new(draft, &CHOICES).unwrap();
        key(&mut c, 1);
        key(&mut c, 5);
        assert_eq!(c.inactive(1, &Host).unwrap().len(), 10);
        key(&mut c, 2);
        assert_eq!(c.first, 4);
        key(&mut c, 2);
        assert_eq!(c.first, 8);
        key(&mut c, 2);
        assert_eq!(c.first, 0);
        key(&mut c, 1);
        assert_eq!(c.first, 8);
        key(&mut c, 7);
        assert!(!c.draft.changed());
    }
}
