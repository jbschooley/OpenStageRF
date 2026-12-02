// SPDX-License-Identifier: AGPL-3.0-or-later
//! Which period to play next: the jitter/lead policy.
//!
//! The sink clocks the receive side, one block per call.  The playout
//! keeps a lead of `depth` blocks behind the newest arrival so that a
//! frame of several blocks, or a late branch, has time to land before its
//! blocks are due.  Two things can break the lead:
//!
//! * the sink's clock runs slow relative to the transmitter's, or a burst
//!   of frames arrives: the newest period pulls far ahead and stays there
//!   for `depth` periods → **skip** to `newest − depth` (one audible
//!   discontinuity, then normal).  Not on the first look: a task stall of
//!   a few ms drains a burst of arrivals before the sink's backlog is
//!   refilled, and that backlog is what the next calls play, so the lead is
//!   back to normal within `depth` calls (skips every few seconds on the
//!   stream PHY, each costing ~16 blocks as stale, 2026-09-25); beyond
//!   `8 × depth` ahead it skips at once;
//! * the sink runs fast, or frames stop: playout catches up with the
//!   newest → keep going (concealing, silence decaying) and when arrivals
//!   resume behind us, **re-sync** onto them the same way.
//!
//! Clock recovery (trimming the DAC clock to the air stream) replaces
//! these skips on the stream PHY; the packet-PHY bring-up link lives with
//! a skip every few minutes at typical crystal offsets.

#[derive(Clone, Copy, Debug)]
pub struct Playout {
    depth: u32,
    current: Option<u32>,
    newest: Option<u32>,
    /// First period ever offered: playout never starts before it.
    first: Option<u32>,
    /// Consecutive periods played with nothing newer having arrived.
    dry: u32,
    /// Consecutive periods played past the newest arrival with the newest unchanged: `dry`,
    /// but not ended by an arrival older than the newest (`REJOIN_LEAD`).
    quiet: u32,
    /// Periods played past the newest arrival while arrivals kept coming.
    behind: u32,
    /// Consecutive periods played with the newest arrival more than
    /// `2 * depth` ahead.
    over: u32,
    /// The most recent arrival, whatever its period: where the stream is
    /// when `newest` was a bad anchor.
    latest: Option<u32>,
    /// A run of arrivals far from `newest` (a corrupt period header, or a
    /// stream with a new numbering), and how many followed each other.
    far_run: Option<(u32, u32)>,
    pub skips: u32,
    pub resyncs: u32,
    /// Bench: the largest lead seen, and the lead and `over` run at the last skip.
    pub max_ahead: u32,
    pub last_skip: (u32, u32),
    /// Bench: resyncs by cause (arrivals behind us; dry; a far run), and the longest dry run.
    pub resync_behind: u32,
    pub resync_dry: u32,
    pub restarts: u32,
    /// Returns to the same stream after a gap (`REJOIN_LEAD`): the arrivals far from the newest
    /// one before the gap, but where the periods played through it have carried the playout.
    pub rejoins: u32,
    pub max_dry: u32,
    /// Calls still to make after a gap before a call past the newest arrival counts toward
    /// `behind` (`AFTER_GAP_CALLS`).
    after_gap: u32,
    /// Periods played since the playout started (or restarted), up to `SETTLE_PERIODS`; and
    /// whether a start settles at all (`settle_at_start`).
    young: u32,
    settle: bool,
}

impl Playout {
    pub const fn new(depth: u32) -> Self {
        Playout {
            depth,
            current: None,
            newest: None,
            first: None,
            dry: 0,
            quiet: 0,
            behind: 0,
            over: 0,
            latest: None,
            far_run: None,
            skips: 0,
            resyncs: 0,
            max_ahead: 0,
            last_skip: (0, 0),
            resync_behind: 0,
            resync_dry: 0,
            restarts: 0,
            rejoins: 0,
            max_dry: 0,
            after_gap: 0,
            young: Self::SETTLE_PERIODS,
            settle: false,
        }
    }
    /// Settle to the depth at each start (`SETTLE_PERIODS`): for a sink whose clock the DAC
    /// trim holds (a stream PHY).  Not with a rate matcher: its clock offset wanders the lead
    /// a few blocks while it converges, which is not a start's error.
    pub fn settle_at_start(&mut self) {
        self.settle = true;
        if self.current.is_none() {
            self.young = 0;
        }
    }
    /// A playout past its start: the steady-state rules.
    #[cfg(test)]
    fn settled(depth: u32) -> Self {
        Self::new(depth)
    }
    pub fn depth(&self) -> u32 {
        self.depth
    }
    /// The newest period that has arrived.
    pub fn newest(&self) -> Option<u32> {
        self.newest
    }
    /// The period the sink plays next, once it has started: those before it are played.
    pub fn current(&self) -> Option<u32> {
        self.current
    }
    /// How many periods the newest arrival is ahead of the one to play
    /// next, once both exist: what a rate matcher holds at `depth`.
    pub fn lead(&self) -> Option<i32> {
        let (n, c) = (self.newest?, self.current?);
        Some(n.wrapping_sub(c) as i32)
    }
    /// Arrivals this far from the newest one (either way) are a corrupt
    /// period header or a stream with a new numbering: ignored unless
    /// [`Self::FAR_RUN`] of them follow each other, which restarts the playout
    /// on them (one garbage period ahead moved `newest` a quarter-billion
    /// periods and pinned the rate matcher at its limit, 2026-09-25).
    pub const FAR_PERIODS: u32 = 1500;
    pub const FAR_RUN: u32 = 3;
    /// The least the newest arrival may run ahead of the depth, and for how
    /// many periods, before the playout skips forward.
    pub const MIN_SKIP_MARGIN: u32 = 8;
    /// For this long after it starts (10 s) the playout skips on a lead one block over its
    /// depth, not `MIN_SKIP_MARGIN`: the start's lead is off by however long the sink took to
    /// get going (4 blocks on the streaming pack), and left to the DAC trim it was walked off
    /// over ~80 s and overshot into seconds of misses (bench, 2026-10-02).  One skip at the
    /// start is one fill where the audio is only beginning.
    pub const SETTLE_PERIODS: u32 = 30_000;
    /// After a gap (more than `2 × depth` calls with nothing arriving: a fade on every antenna)
    /// this many calls do not count toward falling back onto arrivals behind us.  Through 200
    /// ms fades on both radios the first periods back came in up to two behind the period due
    /// (the radio's re-lock: why is not yet known), the gap's first call and two of them made
    /// a resync, the timeline moved 4 periods back, and the output held while the trim stepped
    /// it forward again, every 7-10 s (bench, 2026-10-13: 17 resyncs in 150 s, all "behind";
    /// the arrivals reached the audio task within 200 us of their air time).  A stream really
    /// landing behind us keeps landing there and still falls back, ~10 ms later.
    pub const AFTER_GAP_CALLS: u32 = 32;
    /// Back after a gap (nothing arrived for more than `2 × depth` calls, the playout playing on
    /// through it, as a pack walking back into range): an arrival far from the newest one
    /// before the gap but at most this far ahead of the period to play next is the same stream,
    /// where the sink's clock has carried the playout through the gap, not a new numbering.
    /// The playout goes on from it with no restart, so nothing moves: the sink's timeline is
    /// the one the DAC trim held before the gap.  A far run restarted it, the pack held its
    /// output for the trim's steps, and a 2 s fade was heard for ~5.5 s after the air came back
    /// (host simulation, 2026-10-15).  A rack that restarted numbers its periods from zero,
    /// nowhere near.
    ///
    /// The return may also land up to `REJOIN_BEHIND` periods behind the period to play next
    /// (through fades the first periods back came in up to two behind, `AFTER_GAP_CALLS`); a
    /// stream that keeps landing behind falls back onto it as any arrivals behind us do.  The
    /// gap is counted in periods played since the newest arrival last moved on (`quiet`): an
    /// arrival older than it late in the gap (the other radio's late copy, a part held back)
    /// says nothing on where the stream is, and ending the gap on it turned the return a moment
    /// later into a restart (review, 2026-10-15).
    pub const REJOIN_LEAD: u32 = 1;
    pub const REJOIN_BEHIND: u32 = 2;
    /// A block for `period` arrived (whether or not the receiver kept it:
    /// blocks behind the playout are how a bad anchor gets noticed).
    pub fn on_arrival(&mut self, period: u32) {
        if let Some(n) = self.newest {
            let d = period.wrapping_sub(n);
            if d > Self::FAR_PERIODS && d < u32::MAX - Self::FAR_PERIODS {
                let rejoin = self.quiet > 2 * self.depth
                    && self.current.is_some_and(|c| {
                        let a = period.wrapping_sub(c);
                        a <= self.depth + Self::REJOIN_LEAD || a >= 0u32.wrapping_sub(Self::REJOIN_BEHIND)
                    });
                if rejoin {
                    self.far_run = None;
                    self.newest = Some(period);
                    self.latest = Some(period);
                    self.behind = 0;
                    self.over = 0;
                    self.after_gap = Self::AFTER_GAP_CALLS;
                    self.dry = 0;
                    self.quiet = 0;
                    self.rejoins += 1;
                    return;
                }
                let follows = |a: u32, b: u32| {
                    let d = a.wrapping_sub(b);
                    (1..=16).contains(&d)
                };
                match self.far_run {
                    // the run's last period again: a two-radio pack hands both radios' copies
                    // of a period up, and the second copy neither extends the run nor breaks
                    // it (it reset the run, so a diversity pack never heard a rack restart:
                    // every new block stale for minutes, bench 2026-10-12)
                    Some((p, _)) if period == p => {}
                    Some((p, k)) if follows(period, p) && k + 1 >= Self::FAR_RUN => {
                        // a real stream: start over on it
                        self.far_run = None;
                        self.newest = Some(period);
                        self.first = Some(period);
                        self.latest = Some(period);
                        self.current = None;
                        if self.settle {
                            self.young = 0;
                        }
                        self.dry = 0;
                        self.quiet = 0;
                        self.behind = 0;
                        self.over = 0;
                        self.resyncs += 1;
                        self.restarts += 1;
                    }
                    Some((p, k)) if follows(period, p) => self.far_run = Some((period, k + 1)),
                    _ => self.far_run = Some((period, 1)),
                }
                return;
            }
        }
        if self.newest == Some(period) && self.dry > 2 * self.depth {
            // the newest period again after a gap (the other radio's copy, or a part of it held
            // back): nothing new on where the stream is, and taken as an arrival it ended the
            // gap, so the stream's return a moment later read as a new numbering (host
            // simulation, 2026-10-15)
            return;
        }
        self.far_run = None;
        self.latest = Some(period);
        match self.newest {
            Some(n) if period.wrapping_sub(n) > u32::MAX / 2 => {}
            _ => {
                self.newest = Some(period);
                self.quiet = 0;
            }
        }
        match self.first {
            Some(f) if period.wrapping_sub(f) < u32::MAX / 2 => {}
            _ => self.first = Some(period),
        }
        if self.dry > 2 * self.depth {
            // the first arrival after a gap: see `AFTER_GAP_CALLS`
            self.behind = 0;
            self.after_gap = Self::AFTER_GAP_CALLS;
        }
        self.dry = 0;
    }
    /// The period to play now, or `None` while nothing has arrived yet.
    pub fn next_period(&mut self) -> Option<u32> {
        let newest = self.newest?;
        let cur = match self.current {
            None => {
                // Start `depth` behind the newest, but never before the
                // first block that exists.
                let first = self.first.unwrap_or(newest);
                if newest.wrapping_sub(first) < self.depth {
                    first
                } else {
                    newest.wrapping_sub(self.depth)
                }
            }
            Some(c) => {
                self.after_gap = self.after_gap.saturating_sub(1);
                let ahead = newest.wrapping_sub(c); // how far newest is ahead of us
                if ahead < u32::MAX / 2 && ahead > self.max_ahead {
                    self.max_ahead = ahead;
                }
                // Too far ahead: a restarted stream, a long stall, or the DAC clock
                // trim letting the lead wander.  The margin has a floor so a short
                // depth (4 blocks, 2026-09-28) does not skip on a few blocks of wander.
                let margin = if self.young < Self::SETTLE_PERIODS { 1 } else { self.depth.max(Self::MIN_SKIP_MARGIN) };
                self.young = (self.young + 1).min(Self::SETTLE_PERIODS);
                if ahead < u32::MAX / 2 && ahead > self.depth + margin {
                    self.over += 1;
                    // far ahead (a restarted stream, a long stall): at once
                    if self.over > margin || ahead > self.depth + 6 * margin {
                        self.last_skip = (ahead, self.over);
                        self.over = 0;
                        self.skips += 1;
                        newest.wrapping_sub(self.depth)
                    } else {
                        c
                    }
                } else if ahead >= u32::MAX / 2 {
                    self.over = 0;
                    // We are past the newest arrival.
                    // Arrivals keep landing behind us: the stream restarted
                    // (or we anchored on a bad period) and we are playing
                    // ahead of it.  After `depth` such periods, fall back
                    // onto it.
                    if self.dry == 0 && self.after_gap == 0 {
                        self.behind += 1;
                    }
                    self.dry += 1;
                    self.quiet = self.quiet.saturating_add(1);
                    if self.dry > self.max_dry {
                        self.max_dry = self.dry;
                    }
                    if self.behind > self.depth {
                        // onto where the arrivals actually are
                        let latest = self.latest.unwrap_or(newest);
                        self.newest = Some(latest);
                        self.resyncs += 1;
                        self.resync_behind += 1;
                        self.dry = 0;
                        self.quiet = 0;
                        self.behind = 0;
                        latest.wrapping_sub(self.depth)
                    } else if self.dry > 3 * self.depth && c.wrapping_sub(newest) < self.depth {
                        self.resyncs += 1;
                        self.resync_dry += 1;
                        self.dry = 0;
                        self.quiet = 0;
                        self.behind = 0;
                        newest.wrapping_sub(self.depth)
                    } else {
                        c
                    }
                } else {
                    self.behind = 0;
                    self.over = 0;
                    c
                }
            }
        };
        self.current = Some(cur.wrapping_add(1));
        Some(cur)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_depth_behind_and_advances() {
        let mut p = Playout::new(12);
        assert_eq!(p.next_period(), None);
        for k in 0..12 {
            p.on_arrival(k);
        }
        assert_eq!(
            p.next_period(),
            Some(0),
            "starts at the first block when fewer than depth have arrived"
        );
        for k in 12..24 {
            p.on_arrival(k);
        }
        // Advances one per call regardless of arrivals.
        let a = p.next_period().unwrap();
        assert_eq!(p.next_period(), Some(a + 1));
    }

    #[test]
    fn settles_to_its_depth_at_the_start_only() {
        // a lead three blocks over the depth: skipped while young, left alone once settled
        let mut p = Playout::new(2);
        p.settle_at_start();
        let mut newest = 100u32;
        for _ in 0..10 {
            newest += 1;
            p.on_arrival(newest);
        }
        let mut c = p.next_period().unwrap();
        for _ in 0..3 {
            // the sink started late: three more blocks arrived meanwhile
            newest += 1;
            p.on_arrival(newest);
        }
        for _ in 0..10 {
            newest += 1;
            p.on_arrival(newest);
            c = p.next_period().unwrap();
        }
        assert!(newest - c <= 3, "young: back to its depth (at most one more), lead {}", newest - c);
        assert_eq!(p.skips, 1);
        for _ in 0..Playout::SETTLE_PERIODS {
            newest += 1;
            p.on_arrival(newest);
            p.next_period();
        }
        for _ in 0..3 {
            newest += 1;
            p.on_arrival(newest);
        }
        for _ in 0..10 {
            newest += 1;
            p.on_arrival(newest);
            c = p.next_period().unwrap();
        }
        assert!(newest - c >= 5, "settled: a few blocks of wander are the trim's, lead {}", newest - c);
        assert_eq!(p.skips, 1);
    }

    #[test]
    fn skips_forward_when_left_far_behind() {
        let mut p = Playout::settled(12);
        p.on_arrival(100);
        let first = p.next_period().unwrap();
        assert_eq!(first, 100);
        for k in 101..150 {
            p.on_arrival(k);
        }
        // not at once: a burst after a stall is played out from the backlog
        for i in 1..=12 {
            assert_eq!(p.next_period(), Some(100 + i));
        }
        assert_eq!(p.skips, 0);
        let n = p.next_period().unwrap();
        assert_eq!(n, 149 - 12);
        assert_eq!(p.skips, 1);
        // far ahead (more than 8 × depth): at once
        for k in 150..300 {
            p.on_arrival(k);
        }
        assert_eq!(p.next_period(), Some(299 - 12));
        assert_eq!(p.skips, 2);
    }

    /// A stall drains a burst of arrivals, then the sink's backlog is refilled
    /// from the lead: no skip, no stale blocks.
    #[test]
    fn a_short_stall_does_not_skip() {
        let mut p = Playout::settled(12);
        for k in 0..20 {
            p.on_arrival(k);
        }
        let mut cur = p.next_period().unwrap();
        for k in 20..60 {
            p.on_arrival(k);
            cur = p.next_period().unwrap();
        }
        assert_eq!(cur, 60 - 12 - 1);
        // a 6 ms stall: 18 arrivals, then 18 sink calls
        for k in 60..78 {
            p.on_arrival(k);
        }
        for _ in 0..18 {
            cur = p.next_period().unwrap();
        }
        assert_eq!(cur, 78 - 12 - 1);
        assert_eq!(p.skips, 0);
    }

    #[test]
    fn falls_back_onto_a_stream_that_keeps_arriving_behind() {
        let mut p = Playout::settled(12);
        for k in 0..30 {
            p.on_arrival(k);
        }
        for _ in 0..100 {
            p.next_period();
        }
        // Blocks keep arriving far behind where we play (a bad anchor, or a
        // rack that restarted): each period one arrives and we play on.  (After
        // the gap the first `AFTER_GAP_CALLS` do not count.)
        let mut n = 0;
        for k in 40..120u32 {
            p.on_arrival(k);
            n = p.next_period().unwrap();
        }
        assert_eq!(p.resyncs, 1);
        assert!(n < 120 && n >= 119 - 12 - 1, "back onto the stream: {n}");
    }

    /// After a gap the first periods back may come in a period or two behind the one due
    /// (bench, 200 ms fades on both radios, 2026-10-13): no resync for that.
    #[test]
    fn a_gap_then_a_few_periods_behind_does_not_resync() {
        let mut p = Playout::settled(2);
        let mut n = 100u32;
        for _ in 0..10 {
            p.on_arrival(n);
            p.next_period();
            n += 1;
        }
        // a 200 ms gap: 600 calls with nothing arriving
        for _ in 0..600 {
            p.next_period();
            n += 1;
        }
        // the first ten periods back each come two behind the period due
        for _ in 0..10 {
            p.on_arrival(n - 2);
            p.next_period();
            n += 1;
        }
        for _ in 0..40 {
            p.on_arrival(n);
            p.next_period();
            n += 1;
        }
        assert_eq!(p.resyncs, 0);
    }

    #[test]
    fn a_bad_anchor_far_ahead_is_abandoned_for_the_stream() {
        let mut p = Playout::settled(12);
        p.on_arrival(1_000_000); // garbage
        p.next_period();
        let mut n = 0;
        for k in 0..40u32 {
            p.on_arrival(k);
            n = p.next_period().unwrap();
        }
        assert_eq!(p.resyncs, 1);
        assert!(n < 40, "playing the real stream: {n}");
        assert_eq!(p.newest(), Some(39));
    }

    /// One arrival with a garbage period far ahead of the stream changes
    /// nothing; a run of three that follow each other is a new stream.
    #[test]
    fn a_single_far_arrival_is_ignored_and_a_run_restarts() {
        let mut p = Playout::settled(12);
        let mut cur = 0;
        for k in 0..12 {
            p.on_arrival(k);
        }
        for k in 12..60 {
            p.on_arrival(k);
            cur = p.next_period().unwrap();
        }
        assert_eq!(cur, 59 - 12);
        p.on_arrival(268_962_907); // one corrupt header
        for k in 60..90 {
            p.on_arrival(k);
            cur = p.next_period().unwrap();
        }
        assert_eq!(p.newest(), Some(89));
        assert_eq!(p.skips, 0);
        assert_eq!(cur, 89 - 12);
        // the rack restarted its numbering: three in a row are believed
        for k in 5000..5003u32 {
            p.on_arrival(k);
        }
        assert_eq!(p.newest(), Some(5002));
        assert_eq!(p.resyncs, 1);
        assert_eq!(p.next_period(), Some(5002), "starts on the block that completed the run");
    }

    /// A diversity pack hears every period twice (one copy per radio): a restarted stream's
    /// run of three still completes, and a period repeated on its own never does.
    #[test]
    fn a_far_run_heard_twice_per_period_restarts() {
        let mut p = Playout::settled(12);
        for k in 0..60 {
            p.on_arrival(k);
            p.on_arrival(k);
            p.next_period();
        }
        assert_eq!(p.newest(), Some(59));
        for k in 5000..5003u32 {
            p.on_arrival(k);
            p.on_arrival(k);
        }
        assert_eq!(p.newest(), Some(5002));
        assert_eq!(p.resyncs, 1);
        // the same far period over and over is not a stream
        for _ in 0..10 {
            p.on_arrival(268_962_907);
        }
        assert_eq!(p.newest(), Some(5002));
        assert_eq!(p.resyncs, 1);
    }

    #[test]
    fn keeps_going_when_arrivals_stop_then_resyncs() {
        let mut p = Playout::settled(12);
        for k in 0..30 {
            p.on_arrival(k);
        }
        let mut last = 0;
        for _ in 0..100 {
            last = p.next_period().unwrap();
        }
        assert!(last > 29, "played past the newest, concealing");
        assert_eq!(p.resyncs, 0);
        // The transmitter restarts its counter behind us.
        for k in 1000..1020u32 {
            p.on_arrival(k);
        }
        let n = p.next_period().unwrap();
        assert_eq!(n, 1019 - 12, "skip forward onto the restarted stream");
    }

    /// The stream as the streaming pack hears it: each period's block (its first part) arrives
    /// just before it is due.
    fn steady(p: &mut Playout, n: &mut u32, periods: u32) {
        for _ in 0..periods {
            p.on_arrival(*n);
            assert_eq!(p.next_period(), Some(*n), "plays each period as it arrives");
            *n += 1;
        }
    }

    /// Out of range for 2 s (6000 periods, far past `FAR_PERIODS`) on a stream that ran on:
    /// the arrivals come back where the periods played through the gap have carried the
    /// playout, and it goes on with them -- no restart, no resync, nothing skipped -- whether or
    /// not the other radio's copy of the last period before the gap turns up first.
    #[test]
    fn a_gap_on_the_same_stream_rejoins_it() {
        for repeat in [false, true] {
            let mut p = Playout::settled(2);
            let mut n = 100u32;
            p.on_arrival(n - 1);
            p.next_period();
            steady(&mut p, &mut n, 50);
            let last = n - 1;
            for _ in 0..6000 {
                p.next_period();
                n += 1;
            }
            if repeat {
                p.on_arrival(last);
            }
            steady(&mut p, &mut n, 50);
            assert_eq!((p.rejoins, p.restarts, p.resyncs, p.skips), (1, 0, 0, 0), "repeat {repeat}");
        }
    }

    /// A rack that restarted after the same gap numbers from zero: still a restart.
    #[test]
    fn a_new_numbering_after_a_gap_restarts() {
        let mut p = Playout::settled(2);
        let mut n = 100_000u32;
        p.on_arrival(n - 1);
        p.next_period();
        steady(&mut p, &mut n, 50);
        for _ in 0..6000 {
            p.next_period();
        }
        for k in 0..10u32 {
            p.on_arrival(k);
            p.next_period();
        }
        assert_eq!((p.rejoins, p.restarts), (0, 1));
    }

    /// Review (2026-10-15): the stream returns after a 2 s gap, but an older period (one before
    /// the newest, e.g. the other radio's late copy or a held-back part) turns up shortly before
    /// it.  That arrival is not the newest one, so it ends the gap (`dry = 0`), and the return a
    /// few calls later no longer counts as after a gap: a far run, a restart (output held, trim
    /// steps) instead of a rejoin.
    #[test]
    fn review_older_straggler_before_the_return_still_rejoins() {
        let mut p = Playout::settled(2);
        let mut n = 100u32;
        p.on_arrival(n - 1);
        p.next_period();
        steady(&mut p, &mut n, 50);
        let last = n - 1;
        for _ in 0..6000 {
            p.next_period();
            n += 1;
        }
        p.on_arrival(last - 1);
        for _ in 0..50 {
            p.on_arrival(n);
            p.next_period();
            n += 1;
        }
        assert_eq!((p.rejoins, p.restarts), (1, 0), "rejoins, restarts");
    }

    /// Review (2026-10-15): the stream returns after a 2 s gap with its first periods landing
    /// one behind the period due (the bench saw up to two behind after fades, `AFTER_GAP_CALLS`):
    /// `REJOIN_LEAD` only looks ahead of `current`, so this is a restart, not a rejoin.
    #[test]
    fn review_return_one_behind_rejoins() {
        let mut p = Playout::settled(2);
        let mut n = 100u32;
        p.on_arrival(n - 1);
        p.next_period();
        steady(&mut p, &mut n, 50);
        for _ in 0..6000 {
            p.next_period();
            n += 1;
        }
        for _ in 0..50 {
            // the period due is n; the arrival is the one before it
            p.on_arrival(n - 1);
            p.next_period();
            n += 1;
        }
        assert_eq!((p.rejoins, p.restarts), (1, 0), "rejoins, restarts");
    }
}
