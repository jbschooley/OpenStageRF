// SPDX-License-Identifier: AGPL-3.0-or-later
//! The pack's frequency (2026-10-16): where both of its radios are, the one frequency a follow
//! announced, and the order it tries frequencies in when its carrier is gone:
//!
//! * The pack **stores** the frequency a verified announcement named ([`Tuner::announce`]) and
//!   keeps playing where it is.  It moves only when the old carrier is gone: no block from either
//!   radio for [`GONE_PERIODS`], longer than the output concealment's fade.  A mix that
//!   moved to the other carrier is also followed when the old carrier's verified labels no
//!   longer list it ([`Tuner::follow_now`]).  Never on a timer or a count carried in the
//!   message (there is none), never on a channel-quality threshold.
//! * Every frequency change is one frequency for **both** radios: [`Tuner::period`] and
//!   [`Tuner::follow_now`] hand the caller one frequency to put both radios on.
//! * When the carrier is gone the pack tries, in order: the stored new frequency, the last
//!   frequency it heard its rack on, its own history (frequencies where this pack itself verified
//!   its rack's beacon, newest first, [`HISTORY`] entries, learned here and cleared on re-pair),
//!   then the caller's raster from the bottom, both radios together at each step; and again from
//!   the top.  Nothing here comes from the rack but the one announced frequency: the rack never
//!   sends a list of channels.
//! * One rack, one pending frequency: a new announcement replaces the old one; a re-pair
//!   ([`Tuner::repair`]) clears the history and the pending frequency.
//! * The pack never transmits: nothing here produces anything to send.
//!
//! Cold code: with the `cold-ocram` feature (the Teensy images, whose ITCM is full) it runs from
//! OCRAM (`.osrf_cold.*`), not from tightly coupled RAM.
//!
//! Time is counted in block periods (333 us): the caller calls [`Tuner::period`] once per period
//! (or [`Tuner::periods`] for several), saying whether a block arrived from either radio and
//! whether a beacon of its own rack verified.

/// No block from either radio for this many periods (50 ms): the carrier is gone.  Longer than
/// the output concealment's fade to silence ([`crate::plc::FADE_BLOCKS`], 32 ms), so a lost
/// stretch the concealment covers never moves the pack.
pub const GONE_PERIODS: u32 = 150;
const _: () = assert!(GONE_PERIODS > crate::plc::FADE_BLOCKS);
/// How long the pack waits on a frequency for a verified beacon of its rack: one in-band beacon
/// cycle (100 ms) and a window and a half of margin (250 ms in all).
pub const TRY_PERIODS: u32 = 750;
/// On a history entry or a raster step: no block at all for this long (10 ms) and the pack
/// moves on (the gate on sync).
pub const SYNC_PERIODS: u32 = 30;
/// Frequencies of the pack's own history.
pub const HISTORY: usize = 4;

/// Where the pack is in the recovery order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The frequency an announcement named.
    Pending,
    /// The last frequency the pack heard its rack on.
    Last,
    /// Entry `i` of the pack's own history (newest first).
    History(u8),
    /// Entry `i` of the caller's raster.
    Sweep(u16),
}

impl Step {
    /// Steps that give up early when nothing at all is heard.
    const fn gated(self) -> bool {
        matches!(self, Step::History(_) | Step::Sweep(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Hearing the rack on `khz`.
    Locked,
    /// On `khz` for `since` periods, waiting for a verified beacon; `heard`: any block came.
    Trying { step: Step, since: u32, heard: bool },
}

/// The pack's frequency, for both radios.
///
/// The waits are parameters with the shipping values as defaults ([`TRY_PERIODS`],
/// [`SYNC_PERIODS`], and `TRY_PERIODS` on the last frequency too), so `Tuner` is the pack's
/// tuner everywhere; only the Teensy gig image (`OSRF_PACK_GIG`, apps/audio_link `gig`) names
/// other ones: `TRY` on a frequency with no verified beacon yet, `SYNC` when nothing at all is
/// heard on a history entry or a raster step, `HOLD` on the last frequency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tuner<const TRY: u32 = TRY_PERIODS, const SYNC: u32 = SYNC_PERIODS, const HOLD: u32 = TRY_PERIODS> {
    khz: u32,
    last: u32,
    pending: Option<u32>,
    history: [u32; HISTORY],
    hist_len: usize,
    quiet: u32,
    phase: Phase,
    /// Times the carrier was found gone, and frequency changes made.
    pub losses: u32,
    pub retunes: u32,
}

impl Tuner {
    /// A pack paired on `khz` (its one pairing): both radios there, nothing learned yet.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    pub const fn new(khz: u32) -> Self {
        Self::with_waits(khz)
    }
}

/// What a tuner has learned, for keeping across a power cycle (the gig image's flash record):
/// the last frequency, the pending one, the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    pub last: u32,
    pub pending: Option<u32>,
    pub history: [u32; HISTORY],
    pub hist_len: u8,
}

impl<const TRY: u32, const SYNC: u32, const HOLD: u32> Tuner<TRY, SYNC, HOLD> {
    /// [`Tuner::new`] with this type's waits.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    pub const fn with_waits(khz: u32) -> Self {
        Tuner {
            khz,
            last: khz,
            pending: None,
            history: [0; HISTORY],
            hist_len: 0,
            quiet: 0,
            phase: Phase::Locked,
            losses: 0,
            retunes: 0,
        }
    }
    /// Where both radios are.
    pub const fn khz(&self) -> u32 {
        self.khz
    }
    /// The last frequency the pack heard its rack on.
    pub const fn last(&self) -> u32 {
        self.last
    }
    /// The frequency an announcement named, until the pack has heard its rack there.
    pub const fn pending(&self) -> Option<u32> {
        self.pending
    }
    /// The pack's own history, newest first.
    pub fn history(&self) -> &[u32] {
        &self.history[..self.hist_len]
    }
    /// Hearing its rack (not searching).
    pub const fn locked(&self) -> bool {
        matches!(self.phase, Phase::Locked)
    }
    /// The recovery step being tried, while searching.
    pub const fn trying(&self) -> Option<Step> {
        match self.phase {
            Phase::Trying { step, .. } => Some(step),
            Phase::Locked => None,
        }
    }
    /// A verified announcement of the pack's own rack named `khz` (whole carrier, or the mix the
    /// pack's user picked): kept, replacing any earlier one; the pack plays on where it is.  The
    /// caller keeps it in flash too when it can, and gives it back
    /// after a power cycle with this call.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    pub fn announce(&mut self, khz: u32) {
        if khz != 0 {
            self.pending = Some(khz);
        }
    }
    /// The pack's user picked another mix (or the pending move no longer concerns it).
    pub fn forget_pending(&mut self) {
        self.pending = None;
    }
    /// The mix the pack's user picked is gone from the old carrier's verified labels and a move
    /// of it is pending: both radios to the stored frequency now.  `None` if nothing is
    /// pending.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    pub fn follow_now(&mut self) -> Option<u32> {
        let p = self.pending?;
        self.phase = Phase::Trying { step: Step::Pending, since: 0, heard: false };
        self.tune(p)
    }
    /// A new pairing (IR) on `khz`: the one system the pack holds, history and pending
    /// frequency cleared.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    pub fn repair(&mut self, khz: u32) {
        *self = Self::with_waits(khz);
    }
    /// What this tuner has learned (see [`Memory`]).
    pub fn memory(&self) -> Memory {
        Memory { last: self.last, pending: self.pending, history: self.history, hist_len: self.hist_len as u8 }
    }
    /// A tuner on `m.last` that knows what `m` says, as one that heard its rack there before a
    /// power cycle: both radios on the last frequency, the pending frequency and the history
    /// kept.  (A record from another pairing is the caller's to drop.)
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    pub fn resume(m: Memory) -> Self {
        let mut t = Self::with_waits(m.last);
        t.pending = m.pending.filter(|&f| f != 0);
        let n = (m.hist_len as usize).min(HISTORY);
        t.history[..n].copy_from_slice(&m.history[..n]);
        t.hist_len = n;
        t
    }
    /// One block period: `heard` a block from either radio, `beacon` a beacon of the pack's own
    /// rack verified.  Returns the frequency to put **both** radios on when it changes.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    pub fn period(&mut self, heard: bool, beacon: bool, raster: &[u32]) -> Option<u32> {
        match self.phase {
            Phase::Locked => {
                if beacon {
                    self.commit();
                }
                if heard {
                    self.quiet = 0;
                    return None;
                }
                self.quiet += 1;
                if self.quiet < GONE_PERIODS {
                    return None;
                }
                // the carrier is gone: the recovery order, from the top
                self.losses += 1;
                self.start(Step::Pending, raster)
            }
            Phase::Trying { step, since, heard: h } => {
                if beacon {
                    self.phase = Phase::Locked;
                    self.quiet = 0;
                    self.commit();
                    return None;
                }
                let since = since + 1;
                let h = h || heard;
                self.phase = Phase::Trying { step, since, heard: h };
                // (`HOLD != TRY` first: with the default waits the branch is gone at compile time)
                let limit = if !h && step.gated() {
                    SYNC
                } else if HOLD != TRY && step == Step::Last {
                    HOLD
                } else {
                    TRY
                };
                if since < limit {
                    return None;
                }
                let next = match step {
                    Step::Pending => Step::Last,
                    Step::Last => Step::History(0),
                    Step::History(i) => Step::History(i + 1),
                    Step::Sweep(i) => Step::Sweep(i + 1),
                };
                self.start(next, raster)
            }
        }
    }
    /// [`Self::period`] for `n` periods alike (none heard, no beacon: a caller that only looks
    /// now and then); stops at the first frequency change and returns it.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    pub fn periods(&mut self, n: u32, heard: bool, beacon: bool, raster: &[u32]) -> Option<u32> {
        for k in 0..n {
            if let Some(f) = self.period(heard, beacon && k == 0, raster) {
                return Some(f);
            }
        }
        None
    }
    /// The first valid step from `from` on (wrapping to the top after the raster).
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    fn start(&mut self, from: Step, raster: &[u32]) -> Option<u32> {
        let mut step = from;
        // at most every step once, then from the top
        for _ in 0..(2 + HISTORY + raster.len() + 2) {
            let f = match step {
                Step::Pending => self.pending,
                Step::Last => Some(self.last),
                Step::History(i) => {
                    let i = i as usize;
                    if i >= self.hist_len {
                        step = if raster.is_empty() { Step::Pending } else { Step::Sweep(0) };
                        continue;
                    }
                    // already tried above
                    let f = self.history[i];
                    (Some(f) != self.pending && f != self.last).then_some(f)
                }
                Step::Sweep(i) => {
                    let Some(&f) = raster.get(i as usize) else {
                        step = Step::Pending;
                        continue;
                    };
                    Some(f)
                }
            };
            match f {
                Some(f) if f != 0 => {
                    self.phase = Phase::Trying { step, since: 0, heard: false };
                    return self.tune(f);
                }
                _ => {
                    step = match step {
                        Step::Pending => Step::Last,
                        Step::Last => Step::History(0),
                        Step::History(i) => Step::History(i + 1),
                        Step::Sweep(i) => Step::Sweep(i + 1),
                    };
                }
            }
        }
        // (unreachable: `Last` is always a frequency)
        self.phase = Phase::Trying { step: Step::Last, since: 0, heard: false };
        self.tune(self.last)
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    fn tune(&mut self, khz: u32) -> Option<u32> {
        if khz == self.khz {
            return None;
        }
        self.khz = khz;
        self.retunes += 1;
        Some(khz)
    }
    /// The rack verified here: the last frequency, the newest history entry; a pending frequency
    /// is done with once the pack hears its rack there.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    fn commit(&mut self) {
        self.last = self.khz;
        if self.pending == Some(self.khz) {
            self.pending = None;
        }
        let f = self.khz;
        let at = self.history[..self.hist_len].iter().position(|&x| x == f);
        let end = match at {
            Some(i) => i,
            None => {
                if self.hist_len < HISTORY {
                    self.hist_len += 1;
                }
                self.hist_len - 1
            }
        };
        self.history.copy_within(0..end, 1);
        self.history[0] = f;
    }
}

/// The Teensy gig pack (`OSRF_PACK_GIG=1` at build; off in every other build).
///
/// **A private bench/gig-only exception, decided by Jacob 2026-10-18: never for a product
/// build.**  A temporary image for the Teensy pack until it has a screen.  It sweeps a
/// channel-plan group, which `docs/rf/channel_plan.md` §5 (chanplan-bandgroups) calls a review
/// item and not a feature ("never hands packs pre-stored backup frequencies");
/// Jacob chose to do it anyway for this never-sold image.  What it does:
///
/// * At power-on both radios go to the last frequency the pack heard its rack on, kept in flash
///   with the pending frequency and the history ([`Record`]); with no record (or one from
///   another pairing, i.e. another configured channel) the profile's channel.
/// * The tuner's recovery order as everywhere, with [`GigTuner`]'s waits: [`HOLD`] on the
///   last frequency, [`TRY`] on every other one (no early give-up when nothing is heard), and
///   [`GROUP1_KHZ`] as the raster swept after the history, both radios together, round
///   and round until the rack's beacon verifies (magic, tag under a stored key, the key's
///   fingerprint: `RxAudio::on_beacon`).
/// * A rack-initiated retune is followed exactly as in every pack (announce, play on, move when
///   the old carrier is gone).
/// * It plays the mix whose stable id is [`MIX_ID`] (labels format 4), the build's pick;
///   on a carrier without ids it plays the profile's position.
pub mod gig {
    use super::{Memory, Tuner, HISTORY, SYNC_PERIODS, TRY_PERIODS};

    /// `OSRF_PACK_GIG=1` at build.
    pub const ON: bool = match option_env!("OSRF_PACK_GIG") {
        Some(v) => v.len() == 1 && v.as_bytes()[0] == b'1',
        None => false,
    };

    /// 600 ms on a frequency without a verified beacon.  After a retune the Si4463's packet
    /// handler finds the stream at its next header (every 750 periods, 250 ms, `osrf_stream::phy::
    /// DUAL`), and a beacon is 100 ms of control bits, so a window joined just after one starts
    /// takes up to 200 ms to hold a whole one: ~450 ms in the worst case, and a margin.
    /// (Inference from the stream's header interval and the beacon's length, not timed on a
    /// board.)
    pub const TRY: u32 = 1800;
    /// No early give-up on silence: the same as [`TRY`].
    pub const SYNC: u32 = TRY;
    /// 2 s on the last frequency before the sweep: a fade or a rack restart is waited out there.
    pub const HOLD: u32 = 6000;
    pub type GigTuner = Tuner<TRY, SYNC, HOLD>;

    /// The pack's tuner type: [`GigTuner`] in the gig image, else exactly [`Tuner`].
    pub type PackTuner = Tuner<PACK_TRY, PACK_SYNC, PACK_HOLD>;
    pub const PACK_TRY: u32 = if ON { TRY } else { TRY_PERIODS };
    pub const PACK_SYNC: u32 = if ON { SYNC } else { SYNC_PERIODS };
    pub const PACK_HOLD: u32 = if ON { HOLD } else { TRY_PERIODS };
    /// The raster the pack's tuner sweeps: [`GROUP1_KHZ`] in the gig image, else none.
    pub const PACK_RASTER: &[u32] = if ON { GROUP1_KHZ } else { &[] };

    /// Channel-plan group G1 of `us_part15` / `si4463_dual_gapless` (kHz), read from the build's
    /// channel-plan tables (`osrf_chanplan_tables::TABLES`, generated from
    /// `channel_plans/<set>/us_part15/si4463_dual_gapless.toml` by `cargo chanplan generate`).  In
    /// the gig image the set is `teensy_bench` (checked below), whose G1 avoids the bench Teensy's
    /// own clock lines (`docs/rf/channel_plan.md` §6.7): 472.000, 475.250, 495.400, 511.350,
    /// 523.150 MHz; or, for the VisionCB rack's pack, `visioncb_bench` (2026-10-24): 472.250,
    /// 474.000, 484.150, 499.150, 516.900, 521.400 MHz.  Empty when the build's set has no such
    /// group.
    pub const GROUP1_KHZ: &[u32] = table_group_khz("us_part15", "si4463_dual_gapless", "G1");

    // The gig image sweeps a bench set's G1 (the Teensy rack's, or the VisionCB rack's with the
    // pack's `hw-visioncb-bench`), and only that.
    const _: () = assert!(
        !ON || ((str_eq(osrf_chanplan_tables::HW_SET, "teensy_bench")
            || str_eq(osrf_chanplan_tables::HW_SET, "visioncb_bench"))
            && !GROUP1_KHZ.is_empty()),
        "OSRF_PACK_GIG=1 needs the teensy_bench or visioncb_bench channel-plan tables with a us_part15 si4463_dual_gapless G1"
    );

    const fn str_eq(a: &str, b: &str) -> bool {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        let mut i = 0;
        while i < a.len() {
            if a[i] != b[i] {
                return false;
            }
            i += 1;
        }
        true
    }

    /// A group's channels from the build's tables, at compile time; empty when absent.
    const fn table_group_khz(region: &str, profile: &str, group: &str) -> &'static [u32] {
        let tables = osrf_chanplan_tables::TABLES;
        let mut t = 0;
        while t < tables.len() {
            if str_eq(tables[t].region, region) && str_eq(tables[t].profile, profile) {
                let groups = tables[t].groups;
                let mut g = 0;
                while g < groups.len() {
                    if str_eq(groups[g].name, group) {
                        return groups[g].channels_khz;
                    }
                    g += 1;
                }
            }
            t += 1;
        }
        &[]
    }

    /// The mix the gig pack plays: stable mix id 1.
    pub const MIX_ID: u8 = 1;

    /// One flash record: the configured channel it belongs to and what the tuner learned.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Record {
        pub seq: u32,
        /// The profile's channel when it was written (another one: another pairing).
        pub paired_khz: u32,
        pub memory: Memory,
    }

    const MAGIC: u32 = 0x4347_4947; // "GIGC"
    const VERSION: u32 = 1;
    /// Bytes on flash: 12 little-endian words, the last a CRC-32 of the others.
    pub const RECORD_BYTES: usize = 48;

    impl Record {
        pub fn encode(&self) -> [u8; RECORD_BYTES] {
            let m = &self.memory;
            let mut w = [0u32; RECORD_BYTES / 4];
            w[0] = MAGIC;
            w[1] = VERSION;
            w[2] = self.seq;
            w[3] = self.paired_khz;
            w[4] = m.last;
            w[5] = m.pending.unwrap_or(0);
            w[6] = m.hist_len as u32;
            w[7..7 + HISTORY].copy_from_slice(&m.history);
            let mut b = [0u8; RECORD_BYTES];
            for (k, x) in w.iter().enumerate().take(RECORD_BYTES / 4 - 1) {
                b[k * 4..k * 4 + 4].copy_from_slice(&x.to_le_bytes());
            }
            let c = crc32(&b[..RECORD_BYTES - 4]);
            b[RECORD_BYTES - 4..].copy_from_slice(&c.to_le_bytes());
            b
        }
        /// A record whose magic, version, CRC and contents check (erased flash, a cut write or
        /// another layout: `None`).
        pub fn decode(b: &[u8]) -> Option<Record> {
            let b = b.get(..RECORD_BYTES)?;
            let word = |k: usize| u32::from_le_bytes([b[k * 4], b[k * 4 + 1], b[k * 4 + 2], b[k * 4 + 3]]);
            if word(0) != MAGIC || word(1) != VERSION || word(RECORD_BYTES / 4 - 1) != crc32(&b[..RECORD_BYTES - 4]) {
                return None;
            }
            let hist_len = word(6);
            if word(4) == 0 || hist_len as usize > HISTORY {
                return None;
            }
            let mut history = [0u32; HISTORY];
            for (i, h) in history.iter_mut().enumerate() {
                *h = word(7 + i);
            }
            Some(Record {
                seq: word(2),
                paired_khz: word(3),
                memory: Memory {
                    last: word(4),
                    pending: Some(word(5)).filter(|&f| f != 0),
                    history,
                    hist_len: hist_len as u8,
                },
            })
        }
    }

    /// What the tuner starts from at power-on: the record's memory when it belongs to the
    /// configured channel, else nothing learned, on the configured channel.
    pub fn boot_memory(config_khz: u32, rec: Option<&Record>) -> Memory {
        match rec {
            Some(r) if r.paired_khz == config_khz => r.memory,
            _ => Memory { last: config_khz, pending: None, history: [0; HISTORY], hist_len: 0 },
        }
    }

    /// Whether `now` needs writing over what flash holds (`stored`): only when the last
    /// frequency, the pending one or the history changed, so a pack that stays locked, or keeps
    /// searching without finding its rack, never writes.
    pub fn needs_save(stored: Option<&Memory>, now: &Memory) -> bool {
        let same = |a: &Memory, b: &Memory| {
            let (na, nb) = (a.hist_len as usize, b.hist_len as usize);
            a.last == b.last && a.pending == b.pending && na == nb && a.history[..na] == b.history[..nb]
        };
        !stored.is_some_and(|s| same(s, now))
    }

    /// Of the slots read back from flash, the newest valid record (highest `seq`, wrapping not
    /// expected in a gig image's life).
    pub fn newest<'a>(slots: impl Iterator<Item = &'a [u8]>) -> Option<(usize, Record)> {
        let mut best: Option<(usize, Record)> = None;
        for (i, s) in slots.enumerate() {
            if let Some(r) = Record::decode(s) {
                if best.is_none_or(|(_, b)| r.seq > b.seq) {
                    best = Some((i, r));
                }
            }
        }
        best
    }

    /// CRC-32 (IEEE, reflected), bitwise: a few dozen bytes once in a while.
    pub fn crc32(data: &[u8]) -> u32 {
        let mut c = !0u32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
            }
        }
        !c
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    /// Run `t` for `n` periods; `rack` says whether the rack is on air on a frequency (heard, and
    /// a beacon every 300th period).  Returns the frequency changes with their period.
    fn run<const A: u32, const B: u32, const C: u32>(
        t: &mut Tuner<A, B, C>,
        from: u32,
        n: u32,
        raster: &[u32],
        rack: impl Fn(u32, u32) -> bool,
    ) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        for p in from..from + n {
            let on = rack(p, t.khz());
            if let Some(f) = t.period(on, on && p % 300 == 143, raster) {
                out.push((p, f));
            }
        }
        out
    }

    #[test]
    fn plays_on_until_the_old_carrier_is_gone_then_moves() {
        let mut t = Tuner::new(500_000);
        assert!(run(&mut t, 0, 3000, &[], |_, f| f == 500_000).is_empty());
        assert_eq!(t.history(), [500_000]);
        t.announce(520_000);
        // the rack holds the old carrier: the pack stays, however long
        assert!(run(&mut t, 3000, 12_000, &[], |_, f| f == 500_000).is_empty());
        assert_eq!(t.pending(), Some(520_000));
        // the old carrier ends at 15 000: both radios move GONE_PERIODS later
        let moves = run(&mut t, 15_000, 3000, &[], |p, f| p >= 15_000 && f == 520_000);
        assert_eq!(moves, [(15_000 + GONE_PERIODS - 1, 520_000)]);
        assert!(t.locked());
        assert_eq!((t.pending(), t.last()), (None, 520_000));
        assert_eq!(t.history(), [520_000, 500_000]);
        // a short loss (shorter than the concealment) moves nothing
        t.announce(540_000);
        assert!(run(&mut t, 18_000, 3000, &[], |p, f| f == 520_000 && !(18_100..18_200).contains(&p)).is_empty());
    }

    #[test]
    fn a_pack_that_missed_the_announcement_recovers_in_order() {
        // its history: 470, 480, 500 (newest last); the rack moved from 500 to 530 without it
        let mut t = Tuner::new(470_000);
        for f in [470_000u32, 480_000, 500_000] {
            t.khz = f;
            t.commit();
        }
        assert_eq!(t.history(), [500_000, 480_000, 470_000]);
        let raster: Vec<u32> = (0..8).map(|k| 510_000 + 10_000 * k).collect();
        let rack = |_: u32, f: u32| f == 530_000;
        let moves = run(&mut t, 0, 20_000, &raster, rack);
        let freqs: Vec<u32> = moves.iter().map(|m| m.1).collect();
        // last (500, where it is: no retune, a full try), then its own history (newest first,
        // skipping 500), then the raster from the bottom until the rack is found
        assert_eq!(freqs, [480_000, 470_000, 510_000, 520_000, 530_000]);
        assert_eq!(moves[0].0, GONE_PERIODS - 1 + TRY_PERIODS);
        assert!(t.locked());
        assert_eq!(t.history(), [530_000, 500_000, 480_000, 470_000]);
        // with a stored frequency it goes there first
        let mut t = Tuner::new(500_000);
        t.announce(530_000);
        let moves = run(&mut t, 0, 5000, &raster, rack);
        assert_eq!(moves, [(GONE_PERIODS - 1, 530_000)]);
    }

    #[test]
    fn a_mix_move_follows_at_once_and_falls_back_when_nothing_is_there() {
        let mut t = Tuner::new(500_000);
        assert_eq!(t.follow_now(), None, "nothing pending");
        t.announce(520_000);
        assert_eq!(t.follow_now(), Some(520_000));
        assert_eq!(t.trying(), Some(Step::Pending));
        // found
        assert!(run(&mut t, 0, 1000, &[], |_, f| f == 520_000).is_empty());
        assert!(t.locked() && t.pending().is_none());
        // a follow to a frequency where nothing is: back to the last one after a try
        let mut t = Tuner::new(500_000);
        t.announce(520_000);
        t.follow_now();
        let moves = run(&mut t, 0, 3000, &[], |_, f| f == 500_000);
        assert_eq!(moves, [(TRY_PERIODS - 1, 500_000)]);
        assert!(t.locked());
        // a re-pair clears it all
        t.repair(600_000);
        assert_eq!((t.khz(), t.pending(), t.history().len()), (600_000, None, 0));
    }

    // --- the gig image's scan (`gig`) ------------------------------------------------------

    use super::gig::{self, GigTuner, Record, GROUP1_KHZ};

    fn mem(last: u32, hist: &[u32]) -> Memory {
        let mut history = [0; HISTORY];
        history[..hist.len()].copy_from_slice(hist);
        Memory { last, pending: None, history, hist_len: hist.len() as u8 }
    }

    // G1 of the bench Teensy set's us_part15 si4463_dual_gapless table (the gig rack runs on
    // 511 350); 471 552 is the old bench channel, off the table.  The tuner tests sweep it
    // explicitly, so they hold whichever set the build carries.
    const G1: [u32; 5] = [472_000, 475_250, 495_400, 511_350, 523_150];

    #[test]
    fn gig_group_1_is_the_bench_tables_g1() {
        match osrf_chanplan_tables::HW_SET {
            "teensy_bench" => assert_eq!(GROUP1_KHZ, &G1),
            // the VisionCB rack's pack (`hw-visioncb-bench`, 2026-10-24)
            "visioncb_bench" => {
                assert_eq!(GROUP1_KHZ, &[472_250, 474_000, 484_150, 499_150, 516_900, 521_400])
            }
            set => panic!("no gig raster for {set}"),
        }
    }

    #[test]
    fn gig_tunes_the_stored_channel_first_and_locks_there() {
        let mut t = GigTuner::resume(mem(511_350, &[511_350, 472_000]));
        assert_eq!(t.khz(), 511_350, "both radios start on the stored channel");
        // the rack is there: no retune at all, locked on its first beacon
        assert!(run(&mut t, 0, 3000, &G1, |_, f| f == 511_350).is_empty());
        assert!(t.locked());
        assert_eq!(t.history(), [511_350, 472_000]);
    }

    #[test]
    fn gig_holds_the_last_channel_then_sweeps_group_1_until_the_rack_is_found() {
        // stored: 471 552 (the old bench channel), history 471 552; the rack now on G1's 495 400
        let mut t = GigTuner::resume(mem(471_552, &[471_552]));
        let moves = run(&mut t, 0, 20_000, &G1, |_, f| f == 495_400);
        // nothing heard for GONE_PERIODS, then HOLD on the last channel (no retune: it is
        // there), then G1 from the bottom, TRY on each
        let t0 = GONE_PERIODS - 1 + gig::HOLD;
        assert_eq!(moves, [(t0, 472_000), (t0 + gig::TRY, 475_250), (t0 + 2 * gig::TRY, 495_400)]);
        assert!(t.locked());
        assert_eq!((t.last(), t.history()), (495_400, &[495_400, 471_552][..]));
    }

    #[test]
    fn gig_sweep_repeats_until_the_rack_comes_on() {
        // the rack is off for 30 s, then comes up on G1's 511 350
        let mut t = GigTuner::resume(mem(472_000, &[472_000]));
        let on_at = 90_000;
        let moves = run(&mut t, 0, 120_000, &G1, |p, f| p >= on_at && f == 511_350);
        let freqs: Vec<u32> = moves.iter().map(|m| m.1).collect();
        // round after round: last (472 000, a hold), then G1 (472 000 again is the sweep's
        // first step, no retune), 475 250 .. 523 150, back to the last
        let round = [475_250, 495_400, 511_350, 523_150, 472_000];
        assert!(freqs.len() > 2 * round.len());
        assert_eq!(&freqs[..round.len()], &round);
        assert_eq!(freqs.last(), Some(&511_350));
        assert!(t.locked() && t.khz() == 511_350);
        assert!(moves.last().unwrap().0 >= on_at, "found only once it was on");
    }

    #[test]
    fn gig_never_locks_on_a_carrier_without_a_verified_beacon() {
        // 475 250: frames heard all the time, no beacon that verifies (another rack, another key:
        // `RxAudio` counts only beacons whose tag verifies under a stored key); the pack's rack
        // on 511 350
        let mut t = GigTuner::resume(mem(472_000, &[472_000]));
        let mut out = Vec::new();
        for p in 0..30_000u32 {
            let f = t.khz();
            let heard = f == 475_250 || f == 511_350;
            let beacon = f == 511_350 && p % 300 == 143;
            if let Some(f) = t.period(heard, beacon, &G1) {
                out.push(f);
            }
        }
        assert_eq!(out, [475_250, 495_400, 511_350]);
        assert!(t.locked());
        assert!(!t.history().contains(&475_250));
    }

    #[test]
    fn gig_waits_out_a_short_loss_and_resweeps_after_a_long_one() {
        let mut t = GigTuner::resume(mem(495_400, &[495_400]));
        // a 1.5 s fade (shorter than GONE + HOLD): no retune
        assert!(run(&mut t, 0, 20_000, &G1, |p, f| f == 495_400 && !(6000..10_500).contains(&p)).is_empty());
        assert!(t.locked());
        // the rack moves to 523 150 without an announcement (restarted on another channel): the
        // pack holds 495 400, then sweeps G1 and finds it
        let moves = run(&mut t, 20_000, 30_000, &G1, |p, f| p < 20_000 || f == 523_150);
        assert_eq!(moves.last().map(|m| m.1), Some(523_150));
        assert_eq!(moves[0], (20_000 + GONE_PERIODS - 1 + gig::HOLD, 472_000));
        assert_eq!(t.losses, 2);
        assert!(t.locked());
    }

    #[test]
    fn gig_follows_a_rack_retune_first() {
        let mut t = GigTuner::resume(mem(495_400, &[495_400]));
        assert!(run(&mut t, 0, 3000, &G1, |_, f| f == 495_400).is_empty());
        // a verified announcement for 511 350 (not in G1's order: it is tried first anyway)
        t.announce(511_350);
        let moves = run(&mut t, 3000, 6000, &G1, |p, f| (p < 4000 && f == 495_400) || (p >= 4000 && f == 511_350));
        assert_eq!(moves, [(4000 + GONE_PERIODS - 1, 511_350)]);
        assert!(t.locked() && t.pending().is_none());
    }

    #[test]
    fn gig_record_round_trip_and_checks() {
        let r = Record { seq: 7, paired_khz: 511_350, memory: mem(495_400, &[495_400, 511_350]) };
        let b = r.encode();
        assert_eq!(Record::decode(&b), Some(r));
        let mut bad = b;
        bad[17] ^= 1;
        assert_eq!(Record::decode(&bad), None, "a flipped bit fails the CRC");
        assert_eq!(Record::decode(&[0xFF; gig::RECORD_BYTES]), None, "erased flash");
        // with a pending frequency
        let mut m = mem(495_400, &[495_400]);
        m.pending = Some(523_150);
        let r2 = Record { seq: 8, paired_khz: 511_350, memory: m };
        assert_eq!(Record::decode(&r2.encode()), Some(r2));
        // the newest of several slots, erased and cut ones skipped
        let mut cut = r2.encode();
        cut[40..].fill(0xFF);
        let slots = [b.to_vec(), std::vec![0xFF; gig::RECORD_BYTES], r2.encode().to_vec(), cut.to_vec()];
        assert_eq!(gig::newest(slots.iter().map(|s| s.as_slice())), Some((2, r2)));
    }

    #[test]
    fn gig_boot_memory_and_saves() {
        let r = Record { seq: 1, paired_khz: 511_350, memory: mem(495_400, &[495_400, 511_350]) };
        // the record of this pairing: its memory; of another configured channel: dropped
        assert_eq!(gig::boot_memory(511_350, Some(&r)), r.memory);
        assert_eq!(gig::boot_memory(471_552, Some(&r)), mem(471_552, &[]));
        assert_eq!(gig::boot_memory(511_350, None), mem(511_350, &[]));
        // a write only when what the tuner learned changed
        let mut t = GigTuner::resume(r.memory);
        assert!(!gig::needs_save(Some(&r.memory), &t.memory()));
        run(&mut t, 0, 3000, &G1, |_, f| f == 495_400);
        assert!(!gig::needs_save(Some(&r.memory), &t.memory()), "locked where it was: no write");
        assert!(gig::needs_save(None, &t.memory()), "nothing stored yet");
        let moved = mem(523_150, &[523_150, 495_400, 511_350]);
        assert!(gig::needs_save(Some(&r.memory), &moved));
        // the CRC is the usual CRC-32
        assert_eq!(gig::crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn the_default_tuner_waits_are_unchanged() {
        // the gig parameters leave every other build's tuner as it was
        assert_eq!((gig::PACK_TRY, gig::PACK_SYNC, gig::PACK_HOLD), if gig::ON { (gig::TRY, gig::SYNC, gig::HOLD) } else { (TRY_PERIODS, SYNC_PERIODS, TRY_PERIODS) });
        if !gig::ON {
            assert!(gig::PACK_RASTER.is_empty());
        }
    }
}
