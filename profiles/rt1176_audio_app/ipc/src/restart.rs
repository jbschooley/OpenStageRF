// SPDX-License-Identifier: AGPL-3.0-or-later
//! The VisionCB rack's watch over its M4 (the network, the control API, mDNS, the front panel's
//! host): when the M4 panics or its loop stops, the M7 restarts it, audio untouched.  A pure
//! state machine (host-tested below); the rack M7's `m4_restart.rs` feeds it from the shared
//! block every 100 ms and does the restart.  The bring-up app's USB hand-over has its own
//! ([`crate::supervise`]: it resets the chip, which the rack must not).
//!
//! **Rules.**
//! * Nothing is watched until the M4 first reports `ready == 1` (its ADC set-up done): a panic
//!   or hang before that, at the first start, is left alone (no restart can repair what the
//!   ADC set-up needs, and a restart that skipped it would leave the inputs unconfigured).
//! * From `ready == 1` the M4 has [`START_MS`] to enter its main loop ([`Restart::running`]):
//!   its network bring-up (`start_api`: the MAC reset, the PHY over MDIO, the stored setting's
//!   wait of up to 0.5 s) does not beat.
//! * In its loop it beats every 10 ms; [`STALL_MS`] without a beat is a stall.  Its longest
//!   legitimate gap is one pass: a panel I2C transaction (10 ms deadline, `i2c_guard`), the
//!   network pass (~6 ms measured), the quiet interval (1 ms).  The NOR is the M7's to write;
//!   the M4 does not wait on it.
//! * `ready == 3` (its panic or HardFault handler) is a failure at once.
//! * While [`Snapshot::excluded`] (a Pico panel job posted or running, a rack image or panel
//!   package arriving or staged) nothing fails and the stall clock restarts: the panel job owns
//!   the M4's loop and ends in a reset of the rack, and a restart must not race an update.
//! * After a restart the M4 is watched from its release: [`START_MS`] to `ready == 1` and its
//!   loop together.
//! * Rate limit: at most [`MAX_PER_WINDOW`] restarts in any [`WINDOW_MS`]; and after a restart
//!   that did not hold for [`HEALTHY_MS`], the next waits [`BACKOFF_FIRST_MS`], doubling each
//!   time up to [`BACKOFF_MAX_MS`].  A failure that has to wait is [`Verdict::Held`] once, then
//!   [`Verdict::Restart`] when due.  There is no giving up: at the cap one try a minute.

/// From `ready == 1` (or a restart's release) to the M4's main loop.
pub const START_MS: u64 = 5_000;
/// No beat for this long in the M4's loop is a stall.
pub const STALL_MS: u64 = 500;
/// At most this many restarts in [`WINDOW_MS`].
pub const MAX_PER_WINDOW: usize = 3;
pub const WINDOW_MS: u64 = 60_000;
/// A restarted M4 that runs this long resets the backoff.
pub const HEALTHY_MS: u64 = 60_000;
pub const BACKOFF_FIRST_MS: u64 = 1_000;
pub const BACKOFF_MAX_MS: u64 = 64_000;

/// What the M7 reads for one check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// `control.ready`.
    pub ready: u32,
    /// `control.beat`.
    pub beat: u32,
    /// [`crate::Restart::running`] is 1: the M4 is in its main loop.
    pub running: bool,
    /// A panel job or an update owns the M4 or the host stream (module comment).
    pub excluded: bool,
}

/// Why the M4 is restarted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// `ready == 3`: its panic or HardFault handler ran.
    Panicked,
    /// Its loop stopped beating for [`STALL_MS`].
    Stalled,
    /// It did not reach its loop within [`START_MS`].
    NoStart,
}

impl Why {
    pub fn text(self) -> &'static str {
        match self {
            Why::Panicked => "panicked or faulted (ready 3)",
            Why::Stalled => "its loop stopped (no beat for 500 ms)",
            Why::NoStart => "did not reach its loop within 5 s",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Ok,
    /// Restart the M4 now, then call [`Watch::restarted`].
    Restart(Why),
    /// Failed, but the rate limit holds the restart until `at_ms` (returned once per failure).
    Held { why: Why, at_ms: u64 },
    /// A held failure cleared before its restart was due (the beat moved again, or the loop
    /// was reached): no restart; watched as running from now.
    Recovered(Why),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Before the first `ready == 1` of this boot.
    Unarmed,
    /// Waiting for the loop since `since`.
    Starting { since: u64 },
    /// In its loop; `beat` last moved at `at`; in the loop since `since`.
    Running { beat: u32, at: u64, since: u64 },
    /// Failed; restart due at `at`; the beat when it failed.
    Down { why: Why, at: u64, beat: u32 },
}

pub struct Watch {
    phase: Phase,
    /// The last restarts' times (0 = none), oldest first.
    recent: [Option<u64>; MAX_PER_WINDOW],
    /// Restarts in a row that did not hold for [`HEALTHY_MS`].
    unhealthy: u32,
    /// Restarts this boot.
    count: u32,
}

impl Default for Watch {
    fn default() -> Self {
        Self::new()
    }
}

impl Watch {
    pub const fn new() -> Watch {
        Watch { phase: Phase::Unarmed, recent: [None; MAX_PER_WINDOW], unhealthy: 0, count: 0 }
    }

    /// Restarts this boot.
    pub fn count(&self) -> u32 {
        self.count
    }

    pub fn check(&mut self, now: u64, s: &Snapshot) -> Verdict {
        match self.phase {
            Phase::Unarmed => {
                if s.ready == 1 {
                    self.phase = Phase::Starting { since: now };
                    return self.check(now, s);
                }
                Verdict::Ok
            }
            _ if s.excluded => {
                // a job or an update owns the M4: no verdicts (a due restart waits), and a
                // fresh stall clock after
                match self.phase {
                    Phase::Starting { .. } => self.phase = Phase::Starting { since: now },
                    Phase::Running { since, .. } => self.phase = Phase::Running { beat: s.beat, at: now, since },
                    _ => {}
                }
                Verdict::Ok
            }
            Phase::Down { why, at, beat } => {
                // a stall or a start that came good while the restart waited is no failure
                // any more (a panic does not come back: its handler never returns)
                let back = match why {
                    Why::Stalled => s.ready == 1 && s.beat != beat,
                    Why::NoStart => s.ready == 1 && s.running,
                    Why::Panicked => false,
                };
                if back {
                    self.phase = Phase::Running { beat: s.beat, at: now, since: now };
                    return Verdict::Recovered(why);
                }
                if now >= at {
                    Verdict::Restart(why)
                } else {
                    Verdict::Ok
                }
            }
            Phase::Starting { since } => {
                if s.ready == 3 {
                    return self.fail(now, Why::Panicked, s.beat);
                }
                if s.ready == 1 && s.running {
                    self.phase = Phase::Running { beat: s.beat, at: now, since: now };
                    return Verdict::Ok;
                }
                if now.saturating_sub(since) > START_MS {
                    return self.fail(now, Why::NoStart, s.beat);
                }
                Verdict::Ok
            }
            Phase::Running { beat, at, since } => {
                if s.ready == 3 {
                    return self.fail(now, Why::Panicked, s.beat);
                }
                if now.saturating_sub(since) >= HEALTHY_MS {
                    self.unhealthy = 0;
                }
                if s.beat != beat {
                    self.phase = Phase::Running { beat: s.beat, at: now, since };
                    return Verdict::Ok;
                }
                if now.saturating_sub(at) > STALL_MS {
                    return self.fail(now, Why::Stalled, s.beat);
                }
                Verdict::Ok
            }
        }
    }

    /// The caller restarted the M4 (released it) at `now`.
    pub fn restarted(&mut self, now: u64) {
        self.recent.rotate_left(1);
        self.recent[MAX_PER_WINDOW - 1] = Some(now);
        self.unhealthy = self.unhealthy.saturating_add(1);
        self.count = self.count.wrapping_add(1);
        self.phase = Phase::Starting { since: now };
    }

    /// When the next restart may happen, from a failure at `now`.
    fn due(&self, now: u64) -> u64 {
        let mut at = now;
        // the window: the oldest of the last MAX_PER_WINDOW restarts must be WINDOW_MS old
        if let Some(oldest) = self.recent[0] {
            at = at.max(oldest + WINDOW_MS);
        }
        // the backoff after restarts that did not hold
        if self.unhealthy > 0 {
            let shift = (self.unhealthy - 1).min(16);
            let wait = (BACKOFF_FIRST_MS << shift).min(BACKOFF_MAX_MS);
            if let Some(last) = self.recent[MAX_PER_WINDOW - 1] {
                at = at.max(last + wait);
            }
        }
        at
    }

    fn fail(&mut self, now: u64, why: Why, beat: u32) -> Verdict {
        let at = self.due(now);
        self.phase = Phase::Down { why, at, beat };
        if at <= now {
            Verdict::Restart(why)
        } else {
            Verdict::Held { why, at_ms: at }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The M4 as the shared block shows it.
    struct M4 {
        s: Snapshot,
    }

    impl M4 {
        fn booted() -> M4 {
            M4 { s: Snapshot { ready: 1, beat: 0, running: true, excluded: false } }
        }
        fn beat(&mut self) {
            self.s.beat = self.s.beat.wrapping_add(1);
        }
    }

    /// The supervisor every 100 ms from `from` to `to` (the M4 beating every 10 ms if `beating`,
    /// so between two checks), the first verdict that is not `Ok` with its time.
    fn run(w: &mut Watch, m4: &mut M4, from: u64, to: u64, beating: bool) -> Option<(u64, Verdict)> {
        let mut t = from;
        while t < to {
            if beating {
                m4.beat();
            }
            let v = w.check(t, &m4.s);
            if v != Verdict::Ok {
                return Some((t, v));
            }
            t += 100;
        }
        None
    }

    #[test]
    fn nothing_before_the_first_ready() {
        let mut w = Watch::new();
        let mut m4 = M4::booted();
        m4.s.ready = 0;
        m4.s.running = false;
        assert_eq!(run(&mut w, &mut m4, 0, 60_000, false), None);
        // a panic in the ADC set-up (ready 3 without a 1 first): left alone
        m4.s.ready = 3;
        assert_eq!(run(&mut w, &mut m4, 60_000, 120_000, false), None);
    }

    #[test]
    fn panic_restarts_at_once() {
        let mut w = Watch::new();
        let mut m4 = M4::booted();
        assert_eq!(run(&mut w, &mut m4, 0, 10_000, true), None);
        m4.s.ready = 3;
        assert_eq!(w.check(10_000, &m4.s), Verdict::Restart(Why::Panicked));
    }

    #[test]
    fn a_stall_restarts_after_500_ms_not_before() {
        let mut w = Watch::new();
        let mut m4 = M4::booted();
        assert_eq!(run(&mut w, &mut m4, 0, 10_000, true), None);
        // last beat seen at 9.9 s
        let got = run(&mut w, &mut m4, 10_000, 20_000, false).unwrap();
        assert_eq!(got.1, Verdict::Restart(Why::Stalled));
        assert!(got.0 - 9_900 > STALL_MS && got.0 - 9_900 <= STALL_MS + 100, "at {}", got.0);
    }

    /// The network bring-up after `ready == 1` (up to ~0.5 s without a beat) is not a stall; not
    /// reaching the loop at all within 5 s is.
    #[test]
    fn start_grace_then_no_start() {
        let mut w = Watch::new();
        let mut m4 = M4::booted();
        m4.s.running = false;
        assert_eq!(run(&mut w, &mut m4, 0, 4_000, false), None);
        m4.s.running = true;
        assert_eq!(run(&mut w, &mut m4, 4_000, 10_000, true), None);

        let mut w = Watch::new();
        let mut m4 = M4::booted();
        m4.s.running = false;
        let got = run(&mut w, &mut m4, 0, 10_000, true).unwrap();
        assert_eq!(got.1, Verdict::Restart(Why::NoStart));
        assert!(got.0 > START_MS && got.0 <= START_MS + 100);
    }

    /// A panel job or an update in progress: no verdict however long the beat stops, and a
    /// fresh 500 ms after it.
    #[test]
    fn excluded_while_a_job_or_update_runs() {
        let mut w = Watch::new();
        let mut m4 = M4::booted();
        assert_eq!(run(&mut w, &mut m4, 0, 1_000, true), None);
        m4.s.excluded = true;
        assert_eq!(run(&mut w, &mut m4, 1_000, 60_000, false), None);
        m4.s.ready = 3;
        assert_eq!(run(&mut w, &mut m4, 60_000, 70_000, false), None, "a panic during a job is the job's");
        m4.s.ready = 1;
        m4.s.excluded = false;
        let got = run(&mut w, &mut m4, 70_000, 80_000, false).unwrap();
        assert_eq!(got.1, Verdict::Restart(Why::Stalled));
        assert!(got.0 - 69_900 > STALL_MS, "from the end of the exclusion");
    }

    /// After a restart: the M4 must reach its loop within 5 s of the release.
    #[test]
    fn restarted_m4_is_watched_from_its_release() {
        let mut w = Watch::new();
        let mut m4 = M4::booted();
        assert_eq!(run(&mut w, &mut m4, 0, 1_000, true), None);
        m4.s.ready = 3;
        assert_eq!(w.check(1_000, &m4.s), Verdict::Restart(Why::Panicked));
        // the restart clears ready and running before the release
        m4.s.ready = 0;
        m4.s.running = false;
        w.restarted(1_050);
        assert_eq!(w.count(), 1);
        let got = run(&mut w, &mut m4, 1_100, 10_000, false).unwrap();
        // past the first backoff (1 s) already: at once
        assert_eq!(got.1, Verdict::Restart(Why::NoStart));
        assert!(got.0 - 1_050 > START_MS && got.0 - 1_050 <= START_MS + 100, "at {}", got.0);
        // and one that comes up is watched as before
        let mut w = Watch::new();
        let mut m4 = M4::booted();
        assert_eq!(run(&mut w, &mut m4, 0, 1_000, true), None);
        w.restarted(1_000);
        m4.s.ready = 0;
        m4.s.running = false;
        assert_eq!(run(&mut w, &mut m4, 1_000, 1_500, false), None);
        m4.s.ready = 1;
        m4.s.running = true;
        assert_eq!(run(&mut w, &mut m4, 1_500, 20_000, true), None);
    }

    /// A restart that holds (runs over a minute) resets the backoff: the next failure restarts
    /// at once.
    #[test]
    fn healthy_restart_resets_the_backoff() {
        let mut w = Watch::new();
        let mut m4 = M4::booted();
        assert_eq!(run(&mut w, &mut m4, 0, 1_000, true), None);
        m4.s.ready = 3;
        assert_eq!(w.check(1_000, &m4.s), Verdict::Restart(Why::Panicked));
        w.restarted(1_000);
        m4.s.ready = 1;
        assert_eq!(run(&mut w, &mut m4, 1_100, 200_000, true), None);
        m4.s.ready = 3;
        assert_eq!(w.check(200_000, &m4.s), Verdict::Restart(Why::Panicked));
    }

    /// An M4 that dies right after every restart: restarts back off 1, 2, 4 ... s and never
    /// more than 3 in a minute; the cap is one a minute or so.
    #[test]
    fn a_crash_loop_is_rate_limited() {
        let mut w = Watch::new();
        let mut m4 = M4::booted();
        assert_eq!(run(&mut w, &mut m4, 0, 1_000, true), None);
        m4.s.ready = 3;
        let mut t = 1_000;
        let mut at = std::vec::Vec::new();
        while t < 1_000_000 {
            match w.check(t, &m4.s) {
                Verdict::Restart(_) => {
                    at.push(t);
                    w.restarted(t);
                    // panics again 200 ms after each release
                    m4.s.ready = 0;
                    let _ = w.check(t + 100, &m4.s);
                    m4.s.ready = 3;
                    t += 200;
                    continue;
                }
                Verdict::Held { at_ms, .. } => assert!(at_ms > t),
                Verdict::Recovered(w) => panic!("a panic does not recover ({w:?})"),
                Verdict::Ok => {}
            }
            t += 100;
        }
        for win in at.windows(MAX_PER_WINDOW + 1) {
            assert!(win[MAX_PER_WINDOW] - win[0] >= WINDOW_MS, "{at:?}");
        }
        let gaps: std::vec::Vec<u64> = at.windows(2).map(|p| p[1] - p[0]).collect();
        assert!(gaps[0] >= BACKOFF_FIRST_MS && gaps[0] < BACKOFF_FIRST_MS + 300, "{gaps:?}");
        assert!(gaps[1] >= 2 * BACKOFF_FIRST_MS, "{gaps:?}");
        assert!(*gaps.iter().max().unwrap() <= BACKOFF_MAX_MS + 300, "{gaps:?}");
        assert!(at.len() > 12, "keeps trying: {}", at.len());
    }

    /// `Held` is returned once per failure, then `Restart` when due.
    #[test]
    fn held_once_then_restart() {
        let mut w = Watch::new();
        let mut m4 = M4::booted();
        assert_eq!(run(&mut w, &mut m4, 0, 1_000, true), None);
        m4.s.ready = 3;
        assert_eq!(w.check(1_000, &m4.s), Verdict::Restart(Why::Panicked));
        w.restarted(1_000);
        m4.s.ready = 3;
        let v = w.check(1_100, &m4.s);
        assert_eq!(v, Verdict::Held { why: Why::Panicked, at_ms: 2_000 });
        assert_eq!(w.check(1_500, &m4.s), Verdict::Ok);
        assert_eq!(w.check(2_000, &m4.s), Verdict::Restart(Why::Panicked));
    }

    /// A stall held by the rate limit whose beat comes back before the restart is due: no
    /// restart; a panic held the same way is still restarted.
    #[test]
    fn a_held_stall_that_recovers_is_not_restarted() {
        let mut w = Watch::new();
        let mut m4 = M4::booted();
        assert_eq!(run(&mut w, &mut m4, 0, 1_000, true), None);
        m4.s.ready = 3;
        assert_eq!(w.check(1_000, &m4.s), Verdict::Restart(Why::Panicked));
        w.restarted(1_000);
        m4.s.ready = 1;
        assert_eq!(run(&mut w, &mut m4, 1_100, 3_000, true), None);
        // stalls: held by the 1 s backoff? no, past it; force a hold with two more restarts
        let got = run(&mut w, &mut m4, 3_000, 4_000, false).unwrap();
        assert_eq!(got.1, Verdict::Restart(Why::Stalled));
        w.restarted(got.0);
        assert_eq!(run(&mut w, &mut m4, got.0 + 100, got.0 + 600, true), None);
        let t = got.0 + 600;
        let got = run(&mut w, &mut m4, t, t + 2_000, false).unwrap();
        let Verdict::Held { why: Why::Stalled, at_ms } = got.1 else { panic!("{:?}", got.1) };
        assert!(at_ms > got.0 + 100);
        // the beat moves again before the restart is due
        m4.beat();
        assert_eq!(w.check(got.0 + 100, &m4.s), Verdict::Recovered(Why::Stalled));
        assert_eq!(run(&mut w, &mut m4, got.0 + 200, at_ms + 10_000, true), None, "no restart");
        // a held panic stays a restart
        m4.s.ready = 3;
        let t = at_ms + 10_000;
        let v = w.check(t, &m4.s);
        assert!(matches!(v, Verdict::Restart(Why::Panicked) | Verdict::Held { why: Why::Panicked, .. }));
        m4.beat();
        if let Verdict::Held { at_ms, .. } = v {
            assert_eq!(run(&mut w, &mut m4, t + 100, at_ms + 200, true).map(|g| g.1), Some(Verdict::Restart(Why::Panicked)));
        }
    }

    #[test]
    fn beat_wrap_is_a_change() {
        let mut w = Watch::new();
        let mut m4 = M4::booted();
        m4.s.beat = u32::MAX - 3;
        assert_eq!(run(&mut w, &mut m4, 0, 5_000, true), None);
    }

    extern crate std;
}
