// SPDX-License-Identifier: AGPL-3.0-or-later
//! The M7's watch over the M4 after the USB hand-over, as a pure state machine (host-tested
//! below; the M7's `m4.rs` feeds it from the shared block once per main-loop pass).
//!
//! **Why it is here.** The first version (rt1176-dualcore .. rt1176-update-safety 1e1647ad)
//! measured the M4's stall from its last beat only, and let a stall pass only while the M4's
//! update event read `FLASHING`.  The M4 does not beat while it writes an update (one ROM erase
//! call for the whole image, then the pages), so when the write took over [`STALL_US`] (images
//! of ~210 KB and up; ns_app's 95 KB and the 134 KB probe images did not) the event's change to
//! `FLASH_OK` made the beat look 2+ s stale at once: the M7 wrote the fallback note and reset the
//! chip (SRC SRSR 0x0800_0002, the M7's request) before the M4's own reset (0x0002_0800), and
//! the freshly written image then kept USB on the M7 for its first boot (RT1176_HANDOFF.md).
//! After a `FLASH_ERR` the same stale beat would have reset a chip whose NOR holds no bootable
//! image.
//!
//! **Rules now.**
//! * The M4 is alive if its beat **or** its update event count moved within [`STALL_US`].
//! * `FLASHING`: no stall check for [`FLASHING_US`]; past that, [`Verdict::Stuck`] (logged, no
//!   reset: resetting a half-written NOR bricks the board, and the M4 may still finish).
//! * `FLASH_OK`: the M4 resets the chip itself 0.5 s later; if it has not after
//!   [`RESET_GRACE_US`], [`Verdict::Reset`] (the image is written and verified: no fallback note).
//! * From the first `FLASHING` of this boot until a `FLASH_OK`, the NOR may hold no bootable
//!   image (`FLASH_ERR` at steps 5-7): nothing here resets; a stall or a panic is
//!   [`Verdict::Stuck`].
//! * Otherwise as before: USB not configured by the host within [`CONFIGURE_US`] of the
//!   hand-over, an M4 panic, or a stall of [`STALL_US`] is [`Verdict::Fallback`] (note it and
//!   reset; the next boot keeps USB on the M7).

use crate::ev;

/// The host must configure the M4's USB within this of the hand-over.
pub const CONFIGURE_US: u32 = 10_000_000;
/// The M4's loop (beat or update events) may not stop for longer than this outside a write.
pub const STALL_US: u32 = 2_000_000;
/// The longest an update write may run without the M7 calling it stuck (512 KiB at the
/// measured ~41 KB/2.7 s is ~35 s).
pub const FLASHING_US: u32 = 60_000_000;
/// After `FLASH_OK` the M4 resets the chip in 0.5 s (0.6 s if its own request does not take and
/// it asks the M7); past this the M7 resets.
pub const RESET_GRACE_US: u32 = 3_000_000;

/// What the M7 reads from the shared block for one check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub usb_configured: bool,
    pub panicked: bool,
    pub beat: u32,
    /// `Shared::m4_update` (an [`ev`] code, 0 before any).
    pub update: u32,
    pub update_seq: u32,
}

/// Why the M7 falls back ([`Verdict::Fallback`]); kept in the fallback note through the reset
/// and logged by the next boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Reason {
    NotConfigured = 1,
    Panicked = 2,
    Stalled = 3,
}

impl Reason {
    pub fn text(self) -> &'static str {
        match self {
            Reason::NotConfigured => "the host did not configure the M4's USB within 10 s of the hand-over",
            Reason::Panicked => "the M4 stopped (panic or HardFault, logged above)",
            Reason::Stalled => "the M4's loop stopped for 2 s (no beat, no update event)",
        }
    }

    pub fn from_u32(v: u32) -> Option<Reason> {
        match v {
            1 => Some(Reason::NotConfigured),
            2 => Some(Reason::Panicked),
            3 => Some(Reason::Stalled),
            _ => None,
        }
    }
}

/// Why the M7 does nothing although something is wrong ([`Verdict::Stuck`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StuckWhy {
    /// `FLASHING` for over [`FLASHING_US`].
    WriteTooLong,
    /// The M4 stalled or stopped after a write began without a `FLASH_OK` (the NOR may hold no
    /// bootable image).
    NorUnsafe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Ok,
    /// Write the fallback note with the reason and reset.
    Fallback(Reason),
    /// Reset without the note (the M4 wrote and verified an image but did not reset the chip).
    Reset,
    /// Log once and carry on: a reset could leave the board unbootable.
    Stuck(StuckWhy),
}

pub struct Supervisor {
    handed_at: u32,
    configured: bool,
    beat: u32,
    seq: u32,
    /// When the beat or the event count last moved.
    alive_at: u32,
    /// When the current update event was first seen.
    event_at: u32,
    /// A write began this boot and no `FLASH_OK` followed yet.
    nor_unsafe: bool,
    /// [`Verdict::Stuck`] already returned for this cause.
    stuck_told: Option<StuckWhy>,
}

impl Supervisor {
    /// At the hand-over; `s` the shared block as it is then (the M4 has just started).
    pub fn new(now: u32, s: &Snapshot) -> Supervisor {
        Supervisor {
            handed_at: now,
            configured: false,
            beat: s.beat,
            seq: s.update_seq,
            alive_at: now,
            event_at: now,
            nor_unsafe: false,
            stuck_told: None,
        }
    }

    pub fn check(&mut self, now: u32, s: &Snapshot) -> Verdict {
        if s.usb_configured {
            self.configured = true;
        }
        if s.beat != self.beat {
            self.beat = s.beat;
            self.alive_at = now;
        }
        if s.update_seq != self.seq {
            self.seq = s.update_seq;
            self.alive_at = now;
            self.event_at = now;
            match s.update {
                ev::FLASHING => self.nor_unsafe = true,
                ev::FLASH_OK => self.nor_unsafe = false,
                _ => {}
            }
        }
        let stalled = now.wrapping_sub(self.alive_at) > STALL_US;
        match s.update {
            ev::FLASHING => {
                if now.wrapping_sub(self.event_at) > FLASHING_US {
                    return self.stuck(StuckWhy::WriteTooLong);
                }
                return Verdict::Ok;
            }
            ev::FLASH_OK => {
                if now.wrapping_sub(self.event_at) > RESET_GRACE_US {
                    return Verdict::Reset;
                }
                return Verdict::Ok;
            }
            _ => {}
        }
        if self.nor_unsafe {
            if s.panicked || stalled {
                return self.stuck(StuckWhy::NorUnsafe);
            }
            return Verdict::Ok;
        }
        if !self.configured && now.wrapping_sub(self.handed_at) > CONFIGURE_US {
            return Verdict::Fallback(Reason::NotConfigured);
        }
        if s.panicked {
            return Verdict::Fallback(Reason::Panicked);
        }
        if stalled {
            return Verdict::Fallback(Reason::Stalled);
        }
        Verdict::Ok
    }

    fn stuck(&mut self, why: StuckWhy) -> Verdict {
        if self.stuck_told == Some(why) {
            return Verdict::Ok;
        }
        self.stuck_told = Some(why);
        Verdict::Stuck(why)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u32 = 1000;

    /// A model of the M4 as `m4/src/main.rs` and `m4/src/update.rs` drive the shared block.
    struct M4 {
        s: Snapshot,
    }

    impl M4 {
        fn new() -> M4 {
            M4 { s: Snapshot { usb_configured: false, panicked: false, beat: 0, update: 0, update_seq: 0 } }
        }
        fn beat(&mut self) {
            self.s.beat = self.s.beat.wrapping_add(1);
        }
        fn post(&mut self, code: u32) {
            self.s.update = code;
            self.s.update_seq = self.s.update_seq.wrapping_add(1);
        }
    }

    /// Run the supervisor every millisecond from `from` to `to`, the M4 beating if `beating`;
    /// the first verdict that is not `Ok`, with its time.
    fn run(sv: &mut Supervisor, m4: &mut M4, from: u32, to: u32, beating: bool) -> Option<(u32, Verdict)> {
        let mut t = from;
        while t < to {
            if beating {
                m4.beat();
            }
            let v = sv.check(t, &m4.s);
            if v != Verdict::Ok {
                return Some((t, v));
            }
            t += MS;
        }
        None
    }

    /// Hand-over at 5 s, the host configures at 6 s, then an update of `write_us` and FLASH_OK.
    fn update_of(write_us: u32) -> (Supervisor, M4, u32) {
        let mut m4 = M4::new();
        let t0 = 5_000 * MS;
        let mut sv = Supervisor::new(t0, &m4.s);
        assert_eq!(run(&mut sv, &mut m4, t0, t0 + 1_000 * MS, true), None);
        m4.s.usb_configured = true;
        let mut t = t0 + 1_000 * MS;
        assert_eq!(run(&mut sv, &mut m4, t, t + 3_000 * MS, true), None);
        t += 3_000 * MS;
        // header, image, RECEIVED (beats go on: the M4 polls USB in its loop)
        m4.post(ev::READY);
        m4.post(ev::RECEIVED);
        assert_eq!(run(&mut sv, &mut m4, t, t + 200 * MS, true), None);
        t += 200 * MS;
        // write_staged: FLASHING, 20 ms of polls, apply (no beats from here)
        m4.post(ev::FLASHING);
        assert_eq!(run(&mut sv, &mut m4, t, t + 20 * MS + write_us, false), None, "during the write");
        t += 20 * MS + write_us;
        (sv, m4, t)
    }

    /// The bench's case (2026-10-15, cap_f1 / cap_b3 / cap_b5 / nsc_cap: 214-228 KB images): a
    /// write of ~3 s, FLASH_OK, and the M4's own reset 0.5 s later.  The old supervisor fell
    /// back the moment FLASH_OK appeared; this one lets the M4 reset.
    #[test]
    fn long_write_then_flash_ok_is_not_a_fallback() {
        for write_ms in [1_000, 2_100, 3_000, 10_000, 35_000] {
            let (mut sv, mut m4, t) = update_of(write_ms * MS);
            m4.post(ev::FLASH_OK);
            assert_eq!(run(&mut sv, &mut m4, t, t + 600 * MS, false), None, "write {write_ms} ms");
        }
    }

    /// The M4's reset did not take (nor its request to the M7): the M7 resets, without a note.
    #[test]
    fn flash_ok_without_the_m4_reset_resets_without_a_fallback() {
        let (mut sv, mut m4, t) = update_of(3_000 * MS);
        m4.post(ev::FLASH_OK);
        let got = run(&mut sv, &mut m4, t, t + 10_000 * MS, false);
        assert_eq!(got.map(|g| g.1), Some(Verdict::Reset));
        assert!(got.unwrap().0 - t > RESET_GRACE_US);
    }

    /// FLASH_ERR after a long write: the M4 polls USB 0.5 s without beating, then its loop beats
    /// again.  The old supervisor reset here (the NOR possibly unbootable).
    #[test]
    fn flash_err_after_a_long_write_does_not_reset() {
        let (mut sv, mut m4, t) = update_of(3_000 * MS);
        m4.post(ev::FLASH_ERR);
        assert_eq!(run(&mut sv, &mut m4, t, t + 500 * MS, false), None);
        assert_eq!(run(&mut sv, &mut m4, t + 500 * MS, t + 10_000 * MS, true), None);
    }

    /// FLASH_ERR, and then the M4 stops: logged as stuck once, never a reset.
    #[test]
    fn m4_stall_after_flash_err_is_stuck_not_reset() {
        let (mut sv, mut m4, t) = update_of(3_000 * MS);
        m4.post(ev::FLASH_ERR);
        let got = run(&mut sv, &mut m4, t, t + 10_000 * MS, false).unwrap();
        assert_eq!(got.1, Verdict::Stuck(StuckWhy::NorUnsafe));
        assert_eq!(run(&mut sv, &mut m4, got.0 + MS, got.0 + 60_000 * MS, false), None, "told once, no reset");
    }

    /// FLASH_ERR, then a retry that succeeds: back to the normal rules (a later stall falls back).
    #[test]
    fn retry_ok_after_flash_err_restores_the_normal_rules() {
        let (mut sv, mut m4, t) = update_of(3_000 * MS);
        m4.post(ev::FLASH_ERR);
        assert_eq!(run(&mut sv, &mut m4, t, t + 1_000 * MS, true), None);
        let t = t + 1_000 * MS;
        m4.post(ev::READY);
        m4.post(ev::RECEIVED);
        m4.post(ev::FLASHING);
        assert_eq!(run(&mut sv, &mut m4, t, t + 4_000 * MS, false), None);
        let t = t + 4_000 * MS;
        m4.post(ev::FLASH_OK);
        assert_eq!(sv.check(t, &m4.s), Verdict::Ok);
        assert!(!sv.nor_unsafe);
        // say the M4's reset did not happen and it went back to its loop, then stopped
        m4.post(ev::READY);
        assert_eq!(run(&mut sv, &mut m4, t, t + 1_000 * MS, true), None);
        let got = run(&mut sv, &mut m4, t + 1_000 * MS, t + 10_000 * MS, false).unwrap();
        assert_eq!(got.1, Verdict::Fallback(Reason::Stalled));
    }

    /// The rule of 1e1647ad's `m4::Supervisor::check` (the stall from the beat only, excused
    /// only while the event reads FLASHING), kept to show it reproduces the bench: a fallback
    /// the moment FLASH_OK appears after any write over 2 s, none after a shorter one.
    fn old_check(handed_at: u32, configured: &mut bool, beat: &mut (u32, u32), now: u32, s: &Snapshot) -> bool {
        if s.usb_configured {
            *configured = true;
        }
        if !*configured && now.wrapping_sub(handed_at) > CONFIGURE_US {
            return true;
        }
        if s.panicked {
            return true;
        }
        if s.beat != beat.0 {
            *beat = (s.beat, now);
            false
        } else {
            let flashing = s.update == ev::FLASHING;
            (!flashing && now.wrapping_sub(beat.1) > STALL_US) || (flashing && now.wrapping_sub(beat.1) > FLASHING_US)
        }
    }

    #[test]
    fn old_rule_falls_back_after_a_write_over_2_s() {
        for (write_ms, falls_back) in [(1_200, false), (1_900, false), (2_100, true), (3_000, true)] {
            let mut m4 = M4::new();
            let (mut configured, mut beat) = (false, (0, 0));
            let mut t = 0;
            m4.s.usb_configured = true;
            while t < 1_000 * MS {
                m4.beat();
                assert!(!old_check(0, &mut configured, &mut beat, t, &m4.s));
                t += MS;
            }
            m4.post(ev::FLASHING);
            let end = t + 20 * MS + write_ms * MS;
            while t < end {
                assert!(!old_check(0, &mut configured, &mut beat, t, &m4.s));
                t += MS;
            }
            m4.post(ev::FLASH_OK);
            assert_eq!(old_check(0, &mut configured, &mut beat, t, &m4.s), falls_back, "write {write_ms} ms");
        }
    }

    /// A write that never ends: stuck once after 60 s, never a reset.
    #[test]
    fn endless_write_is_stuck_not_reset() {
        let (mut sv, mut m4, t) = update_of(0);
        let got = run(&mut sv, &mut m4, t, t + 70_000 * MS, false).unwrap();
        assert_eq!(got.1, Verdict::Stuck(StuckWhy::WriteTooLong));
        assert!(got.0 - t > FLASHING_US - 20 * MS);
        assert_eq!(run(&mut sv, &mut m4, got.0 + MS, got.0 + 30_000 * MS, false), None);
    }

    /// The fallbacks the hand-over is for still happen.
    #[test]
    fn no_host_falls_back_after_10_s() {
        let mut m4 = M4::new();
        let mut sv = Supervisor::new(0, &m4.s);
        let got = run(&mut sv, &mut m4, 0, 20_000 * MS, true).unwrap();
        assert_eq!(got.1, Verdict::Fallback(Reason::NotConfigured));
        assert!(got.0 > CONFIGURE_US && got.0 <= CONFIGURE_US + 2 * MS);
    }

    #[test]
    fn m4_stall_outside_a_write_falls_back() {
        let mut m4 = M4::new();
        let mut sv = Supervisor::new(0, &m4.s);
        m4.s.usb_configured = true;
        assert_eq!(run(&mut sv, &mut m4, 0, 3_000 * MS, true), None);
        let got = run(&mut sv, &mut m4, 3_000 * MS, 10_000 * MS, false).unwrap();
        assert_eq!(got.1, Verdict::Fallback(Reason::Stalled));
        assert!(got.0 - 2_999 * MS > STALL_US, "from the last beat at 2.999 s");
    }

    #[test]
    fn m4_panic_falls_back() {
        let mut m4 = M4::new();
        let mut sv = Supervisor::new(0, &m4.s);
        m4.s.usb_configured = true;
        assert_eq!(run(&mut sv, &mut m4, 0, 1_000 * MS, true), None);
        m4.s.panicked = true;
        assert_eq!(sv.check(1_000 * MS, &m4.s), Verdict::Fallback(Reason::Panicked));
    }

    /// Update events alone (a host sending header after header, the M4 replying) keep the M4
    /// alive; the beat counter wrapping is a change like any other.
    #[test]
    fn events_count_as_alive_and_beats_wrap() {
        let mut m4 = M4::new();
        m4.s.beat = u32::MAX;
        let mut sv = Supervisor::new(0, &m4.s);
        m4.s.usb_configured = true;
        m4.beat();
        assert_eq!(sv.check(MS, &m4.s), Verdict::Ok);
        for i in 1..10 {
            m4.post(ev::TIMEOUT);
            assert_eq!(sv.check(i * 1_500 * MS, &m4.s), Verdict::Ok);
        }
    }

    #[test]
    fn reason_codes_round_trip() {
        for r in [Reason::NotConfigured, Reason::Panicked, Reason::Stalled] {
            assert_eq!(Reason::from_u32(r as u32), Some(r));
        }
        assert_eq!(Reason::from_u32(0), None);
    }
}
