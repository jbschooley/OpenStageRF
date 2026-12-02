// SPDX-License-Identifier: AGPL-3.0-or-later
//! A staged firmware update waits for a person to confirm it (the VisionCB rack; owner's
//! decision 2026-10-26: a USB host sending data must never stop a show;
//! docs/VISIONCB_FIRMWARE_UPDATER.md FU16).
//!
//! The M7 stages a rack image or a panel package from its USB log port and checks it with audio
//! running.  It then offers it here ([`Gate::offer`]) and publishes it in the shared block
//! ([`Board`]); the M4 shows it to the front panel and the control API, and writes back the
//! decision a person made there (confirm or cancel).  Only a confirmed update stops the audio.
//! An offer nobody decides is dropped after [`TIMEOUT_US`]; a new staged image replaces a
//! waiting one ([`Gate::offer`] again, or [`Gate::withdraw`] as a new transfer overwrites the
//! staging buffer).
//!
//! * [`Gate`]: the M7's state (pure: the caller supplies the time and the M4's decision word).
//! * [`Board`]: the shared block's fields, one writer each: the offer the M7's, the decision the
//!   M4's.
use core::sync::atomic::{AtomicU32, Ordering::*};

/// An offer nobody decides is dropped after this long (5 minutes).
pub const TIMEOUT_US: u32 = 300_000_000;

/// What is staged ([`Waiting::kind`]).
pub mod kind {
    /// The rack's own image (M7 + M4), written to the NOR ("Main").
    pub const RACK: u32 = 1;
    /// A Pico panel package, sent to the panel by the M4 ("UI").
    pub const PANEL: u32 = 2;
    /// Reserved: a radio module's firmware (not updatable yet).
    pub const RADIO: u32 = 3;
    /// Reserved: an audio I/O module's firmware (not updatable yet).
    pub const IO: u32 = 4;
}

/// [`Waiting::phase`].
pub mod phase {
    /// Waiting for a confirm or a cancel.
    pub const WAITING: u32 = 1;
    /// Confirmed: the M7 is stopping the audio and running the update (the rack resets after);
    /// [`Waiting::step`] and `done` / `total` say how far.
    pub const INSTALLING: u32 = 2;
    /// Arriving over USB (`done` of `total` bytes); not an offer: nothing to decide.
    pub const UPLOADING: u32 = 3;
    /// Arrived, its receive-time check running (`done` of `total` bytes checked).
    pub const CHECKING: u32 = 4;
    /// Installed; the rack restarts.
    pub const DONE: u32 = 5;
    /// The install failed: [`Waiting::step`] where, [`Waiting::reason`] the status's low byte.
    pub const FAILED: u32 = 6;
}

/// [`Waiting::step`] while installing (or where it failed).
pub mod step {
    pub const NONE: u32 = 0;
    /// The staged image checked again before anything is written.
    pub const CHECK: u32 = 1;
    pub const ERASE: u32 = 2;
    pub const WRITE: u32 = 3;
    /// The written image read back.
    pub const VERIFY: u32 = 4;
    /// A part's firmware sent to it (the panel's loader).
    pub const SEND: u32 = 5;
    // 6.. as `osrf_panel::system::step` (receiving, waiting for confirm, stopping audio,
    // restarting): the M4 names those from the phase; the values stay one list
}

/// The id [`Board::publish`] uses for what is not an offer (uploading, checking): the top bit
/// set, so it is never an offer's (those stay below 2^31).  The M4 offers only `WAITING` ones
/// to a decision.
pub const fn activity_id(gen: u32) -> u32 {
    0x8000_0000 | (gen & 0x7FFF_FFFF)
}

/// An offer as the M4 sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waiting {
    /// Nonzero; a new offer gets a new one (a decision names the offer it is for).
    pub id: u32,
    pub kind: u32,
    pub phase: u32,
    pub len: u32,
    pub crc: u32,
    /// Seconds until it is dropped (while waiting).
    pub left_s: u32,
    /// [`step`] (installing or failed).
    pub step: u32,
    /// Progress: `done` of `total` bytes (0 of 0: not known).
    pub done: u32,
    pub total: u32,
    /// Why it failed (FAILED): the low byte of the step's status.
    pub reason: u32,
}

/// The decision word ([`Board::decision`]): the offer's id and confirm (1) or cancel (0).
pub const fn decision(id: u32, confirm: bool) -> u32 {
    id << 1 | confirm as u32
}

/// How an offer ended ([`Gate::poll`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// Confirmed: run the update (`kind`, `len`, `crc` as offered).
    Confirmed { kind: u32, len: u32, crc: u32 },
    /// Cancelled on the panel or through the API: drop the staged image.
    Cancelled { kind: u32 },
    /// Nobody decided within [`TIMEOUT_US`]: drop the staged image.
    Expired { kind: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Offer {
    id: u32,
    kind: u32,
    len: u32,
    crc: u32,
    at: u32,
}

/// The M7's side (module comment).
pub struct Gate {
    offer: Option<Offer>,
    last: u32,
}

impl Default for Gate {
    fn default() -> Self {
        Self::new()
    }
}

impl Gate {
    pub const fn new() -> Self {
        Gate { offer: None, last: 0 }
    }

    /// Offer a checked staged image (replacing any waiting one); its id.  Ids grow from 1 and
    /// stay below 2^31 (the decision word keeps one bit for the verdict).
    pub fn offer(&mut self, kind: u32, len: u32, crc: u32, now_us: u32) -> u32 {
        let id = (self.last.wrapping_add(1) & 0x7FFF_FFFF).max(1);
        self.last = id;
        self.offer = Some(Offer { id, kind, len, crc, at: now_us });
        id
    }

    /// The waiting offer is gone (its bytes are being overwritten by a new transfer): its kind.
    pub fn withdraw(&mut self) -> Option<u32> {
        self.offer.take().map(|o| o.kind)
    }

    /// The offer waiting, for [`Board::publish`].
    pub fn waiting(&self, now_us: u32) -> Option<Waiting> {
        self.offer.map(|o| Waiting {
            id: o.id,
            kind: o.kind,
            phase: phase::WAITING,
            len: o.len,
            crc: o.crc,
            left_s: TIMEOUT_US.saturating_sub(now_us.wrapping_sub(o.at)).div_ceil(1_000_000),
            step: step::NONE,
            done: 0,
            total: 0,
            reason: 0,
        })
    }

    /// The offer's end, once: `decision` is the M4's word ([`Board::decision`]); one for an
    /// earlier offer is ignored.
    pub fn poll(&mut self, now_us: u32, decision: u32) -> Option<Ended> {
        let o = self.offer?;
        let end = if decision >> 1 == o.id {
            if decision & 1 == 1 {
                Ended::Confirmed { kind: o.kind, len: o.len, crc: o.crc }
            } else {
                Ended::Cancelled { kind: o.kind }
            }
        } else if now_us.wrapping_sub(o.at) >= TIMEOUT_US {
            Ended::Expired { kind: o.kind }
        } else {
            return None;
        };
        self.offer = None;
        Some(end)
    }
}

/// The offer in the shared block (module comment).  `id`, `kind`, `phase`, `len`, `crc`,
/// `left_s` are the M7's, `decision` the M4's; all zero at boot (`Shared::init`).
#[repr(C)]
pub struct Board {
    /// 0: nothing offered.  Written last (release) by the M7, after the fields it publishes.
    pub id: AtomicU32,
    pub kind: AtomicU32,
    pub phase: AtomicU32,
    pub len: AtomicU32,
    pub crc: AtomicU32,
    pub left_s: AtomicU32,
    /// M4: [`decision`] for the offer a person decided.
    pub decision: AtomicU32,
    /// M7: [`Waiting::step`], `done`, `total`, `reason`.
    pub step: AtomicU32,
    pub done: AtomicU32,
    pub total: AtomicU32,
    pub reason: AtomicU32,
}

impl Default for Board {
    fn default() -> Self {
        Self::new()
    }
}

impl Board {
    pub const fn new() -> Self {
        Board {
            id: AtomicU32::new(0),
            kind: AtomicU32::new(0),
            phase: AtomicU32::new(0),
            len: AtomicU32::new(0),
            crc: AtomicU32::new(0),
            left_s: AtomicU32::new(0),
            decision: AtomicU32::new(0),
            step: AtomicU32::new(0),
            done: AtomicU32::new(0),
            total: AtomicU32::new(0),
            reason: AtomicU32::new(0),
        }
    }

    /// M7: the offer now (`None`: nothing), or `w` with its phase.  The id goes 0 while the
    /// fields of a new offer are written, then to the offer's (one writer, so no torn offer
    /// reaches a reader that checks the id on both sides, [`Board::read`]).
    pub fn publish(&self, w: Option<Waiting>) {
        let Some(w) = w else {
            self.id.store(0, Release);
            return;
        };
        let same = self.id.load(Relaxed) == w.id;
        if !same {
            self.id.store(0, Release);
        }
        self.kind.store(w.kind, Relaxed);
        self.phase.store(w.phase, Relaxed);
        self.len.store(w.len, Relaxed);
        self.crc.store(w.crc, Relaxed);
        self.left_s.store(w.left_s, Relaxed);
        self.step.store(w.step, Relaxed);
        self.done.store(w.done, Relaxed);
        self.total.store(w.total, Relaxed);
        self.reason.store(w.reason, Relaxed);
        self.id.store(w.id, Release);
    }

    /// M7: the M4's decision word.
    pub fn decision(&self) -> u32 {
        self.decision.load(Acquire)
    }

    /// M4: the offer the M7 publishes, if any (`None` too while it writes a new one).
    #[inline]
    pub fn read(&self) -> Option<Waiting> {
        crate::invalidate_of(self);
        let id = self.id.load(Acquire);
        if id == 0 {
            return None;
        }
        let w = Waiting {
            id,
            kind: self.kind.load(Relaxed),
            phase: self.phase.load(Relaxed),
            len: self.len.load(Relaxed),
            crc: self.crc.load(Relaxed),
            left_s: self.left_s.load(Relaxed),
            step: self.step.load(Relaxed),
            done: self.done.load(Relaxed),
            total: self.total.load(Relaxed),
            reason: self.reason.load(Relaxed),
        };
        crate::invalidate_of(&self.id);
        (self.id.load(Acquire) == id).then_some(w)
    }

    /// M4: a person confirmed (or cancelled) offer `id`.
    #[inline]
    pub fn decide(&self, id: u32, confirm: bool) {
        self.decision.store(decision(id, confirm), Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offer_waits_for_its_own_decision_or_the_timeout() {
        let mut g = Gate::new();
        let b = Board::new();
        assert_eq!(g.poll(0, 0), None);
        let a = g.offer(kind::RACK, 300_000, 0xABCD, 1_000);
        b.publish(g.waiting(1_000));
        assert_eq!(b.read(), Some(Waiting { id: a, kind: kind::RACK, phase: phase::WAITING, len: 300_000, crc: 0xABCD, left_s: 300, step: 0, done: 0, total: 0, reason: 0 }));
        // nothing decided: it waits (and counts down)
        assert_eq!(g.poll(200_000_000, 0), None);
        assert_eq!(g.waiting(200_001_000).unwrap().left_s, 100);
        // a decision for another offer is not this one's
        assert_eq!(g.poll(200_000_000, decision(a + 1, true)), None);
        b.decide(a, true);
        assert_eq!(g.poll(200_000_000, b.decision()), Some(Ended::Confirmed { kind: kind::RACK, len: 300_000, crc: 0xABCD }));
        // once
        assert_eq!(g.poll(200_000_000, b.decision()), None);
        b.publish(None);
        assert_eq!(b.read(), None);
    }

    #[test]
    fn a_new_offer_replaces_the_waiting_one_and_old_decisions_do_not_carry_over() {
        let mut g = Gate::new();
        let a = g.offer(kind::PANEL, 100_000, 1, 0);
        let c = g.offer(kind::RACK, 200_000, 2, 10);
        assert_ne!(a, c);
        // the confirm someone gave the first one does not start the second
        assert_eq!(g.poll(20, decision(a, true)), None);
        assert_eq!(g.poll(20, decision(c, false)), Some(Ended::Cancelled { kind: kind::RACK }));
        // a withdrawn offer (a new transfer started) ends nothing later
        let d = g.offer(kind::RACK, 1, 3, 30);
        assert_eq!(g.withdraw(), Some(kind::RACK));
        assert_eq!(g.poll(40, decision(d, true)), None);
        assert_eq!(g.withdraw(), None);
    }

    #[test]
    fn nobody_deciding_expires_it_even_across_the_clock_wrap() {
        let mut g = Gate::new();
        let start = u32::MAX - 1_000;
        g.offer(kind::PANEL, 5, 6, start);
        assert_eq!(g.poll(start.wrapping_add(TIMEOUT_US - 1), 0), None);
        assert_eq!(g.poll(start.wrapping_add(TIMEOUT_US), 0), Some(Ended::Expired { kind: kind::PANEL }));
        assert_eq!(g.waiting(0), None);
    }

    #[test]
    fn progress_round_trips_and_no_decision_names_an_activity() {
        let b = Board::new();
        let w = Waiting { id: activity_id(5), kind: kind::PANEL, phase: phase::UPLOADING, len: 9_000, crc: 0, left_s: 0, step: step::NONE, done: 4_096, total: 9_000, reason: 0 };
        b.publish(Some(w));
        assert_eq!(b.read(), Some(w));
        let w2 = Waiting { phase: phase::INSTALLING, step: step::WRITE, done: 8_192, ..w };
        b.publish(Some(w2));
        assert_eq!(b.read(), Some(w2));
        // an activity's id is never an offer's (offer ids stay below 2^31)
        assert_ne!(activity_id(0), 0);
        let mut g = Gate::new();
        let id = g.offer(kind::RACK, 1, 1, 0);
        assert!(activity_id(id) >= 0x8000_0000 && id < 0x8000_0000);
    }

    #[test]
    fn ids_stay_nonzero_and_fit_the_decision_word() {
        let mut g = Gate { offer: None, last: 0x7FFF_FFFF };
        let id = g.offer(kind::RACK, 1, 1, 0);
        assert_eq!(id, 1);
        assert_eq!(decision(0x7FFF_FFFF, true) >> 1, 0x7FFF_FFFF);
    }
}
