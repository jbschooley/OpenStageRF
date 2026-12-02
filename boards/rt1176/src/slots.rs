// SPDX-License-Identifier: AGPL-3.0-or-later
//! The rack's boot NOR as a fixed first stage and two main-image slots, A and B, with
//! confirm-or-revert (docs/FIRMWARE_UPDATE_PACKAGES.md §5-§6).  The layout and the boot records
//! are shared by the first stage (`profiles/rt1176_first_stage`), which only reads the records
//! and appends to them, and the rack's main (`profiles/rt1176_rack_app/src/slots.rs`), which
//! also compacts them.  **The layout is frozen**: the first stage is never updated by a package
//! (decided 2026-10-27), so everything here must stay readable by the first stage that ships.
//!
//! * 0x00_0000..0x01_0000: the first stage (FCB at 0x400, IVT at 0x1000: the ROM boots it).
//! * 0x01_0000..0x01_2000: the boot records, two 4 KiB sectors used in turn ([`RECORDS`]).
//! * 0x02_0000 and 0x22_0000: slots A and B, 2 MiB each ([`SLOT_BYTES`]).
//!
//! Every main image is linked once, for slot A ([`LINK_BASE`], 0x3002_0000).  To boot slot B the
//! first stage turns on the FlexSPI's AHB remap (HADDRSTART/HADDREND/HADDROFFSET) so that slot
//! A's addresses read slot B, and leaves it on: the main then sees its own image at its link
//! address whichever slot holds it.  NOR writes go by IP commands at physical offsets, which
//! the remap does not touch.
//!
//! **Records** are [`RECORD_BYTES`] each, appended into an erased sector and never rewritten;
//! record 0 of a sector is its header (a generation number), written last when the sector is
//! filled by a compaction, so a sector is live only once complete.  The live sector is the valid
//! one with the higher generation.  Replaying the live sector's records in order gives the
//! [`State`]: what each slot holds (`SLOT`, written by the main after writing and reading back a
//! slot; `SLOT` with length 0 before it erases one), which slot is confirmed (`CONFIRM`), which is
//! on trial and how many boots it has left (`TRIAL`, then one `ATTEMPT` per boot the first stage
//! gives it), and which are bad (`BAD`).  A record that is neither valid nor erased (a write cut
//! by a reset) counts as an `ATTEMPT` against a pending trial: the safe direction.
//!
//! [`decide`] is the first stage's choice, kept here so the host tests run it.
//!
//! Pure `core` code (no registers), so it is also tested on the host:
//! `rustc --edition 2021 --test boards/rt1176/src/slots.rs -o /tmp/slots_test && /tmp/slots_test`.

/// The boot NOR's AHB address (as `image::FLASH_BASE`; kept here so this file builds alone).
pub const FLASH_BASE: u32 = 0x3000_0000;
/// The first stage's span (it is far smaller).
pub const FIRST_STAGE_BYTES: u32 = 0x1_0000;
/// The boot records' first sector; the second follows it.
pub const RECORDS: u32 = 0x1_0000;
pub const SECTOR_BYTES: u32 = 4096;
/// Slot A and slot B (NOR offsets) and their size.
pub const SLOT_A: u32 = 0x2_0000;
pub const SLOT_B: u32 = 0x22_0000;
pub const SLOT_BYTES: u32 = 0x20_0000;
/// Where every main image is linked: slot A in the AHB window.
pub const LINK_BASE: u32 = FLASH_BASE + SLOT_A;
/// Boots a trial gets before the first stage marks it bad and boots the confirmed slot.
pub const TRIAL_ATTEMPTS: u8 = 2;

pub const RECORD_BYTES: usize = 64;
pub const RECORDS_PER_SECTOR: usize = SECTOR_BYTES as usize / RECORD_BYTES;
const MAGIC: [u8; 4] = *b"OSB1";

const _: () = assert!(RECORDS + 2 * SECTOR_BYTES <= SLOT_A && SLOT_A + SLOT_BYTES == SLOT_B);
// the settings store starts at 0x7C_0000 (osrf_persist::mix_names::REGION)
const _: () = assert!(SLOT_B + SLOT_BYTES <= 0x7C_0000);

/// The NOR offset of slot `s` (0 = A, 1 = B).
pub const fn slot_offset(s: u8) -> u32 {
    if s == 0 {
        SLOT_A
    } else {
        SLOT_B
    }
}

/// The NOR offset of record `k` of sector `sector`.
pub const fn record_offset(sector: usize, k: usize) -> u32 {
    RECORDS + sector as u32 * SECTOR_BYTES + (k * RECORD_BYTES) as u32
}

/// The remap that makes slot `s`'s image appear at [`LINK_BASE`]: (HADDRSTART with REMAPEN,
/// HADDREND, HADDROFFSET), or `None` for slot A (no remap).
pub const fn remap(s: u8) -> Option<(u32, u32, u32)> {
    if s == 0 {
        None
    } else {
        Some((LINK_BASE | 1, LINK_BASE + SLOT_BYTES, SLOT_B - SLOT_A))
    }
}

pub mod op {
    /// A sector's header (record 0): `gen` its generation.
    pub const HEADER: u8 = 1;
    /// The slot now holds the image named (`len` 0: being erased, holds nothing).
    pub const SLOT: u8 = 2;
    /// Boot the slot next as a trial, `n` boots at most.
    pub const TRIAL: u8 = 3;
    /// The first stage booted the trial once.
    pub const ATTEMPT: u8 = 4;
    /// The slot's image confirmed itself: the active slot from now on.
    pub const CONFIRM: u8 = 5;
    /// The slot must not be booted (`n`: why, [`super::bad`]).
    pub const BAD: u8 = 6;
}

/// Why a slot was marked bad.
pub mod bad {
    /// Its trial used all its boots without confirming.
    pub const NOT_CONFIRMED: u8 = 1;
    /// Its image does not match its SHA-256 (or its record).
    pub const HASH: u8 = 2;
}

/// A slot's image as its `SLOT` record names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Desc {
    pub len: u32,
    pub sha: [u8; 32],
    /// major, minor, patch, build (the image's `OSRFVER1` record).
    pub version: (u16, u16, u16, u32),
}

/// One record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Record {
    pub op: u8,
    pub slot: u8,
    /// TRIAL: boots; BAD: why.
    pub n: u8,
    pub desc: Desc,
    /// HEADER: the generation.
    pub gen: u32,
}

impl Record {
    pub const fn new(op: u8, slot: u8, n: u8) -> Self {
        Record { op, slot, n, desc: Desc { len: 0, sha: [0; 32], version: (0, 0, 0, 0) }, gen: 0 }
    }

    pub fn slot(s: u8, desc: Desc) -> Self {
        Record { desc, ..Record::new(op::SLOT, s, 0) }
    }

    pub fn header(gen: u32) -> Self {
        Record { gen, ..Record::new(op::HEADER, 0, 0) }
    }

    /// The record as stored: magic, op, slot, n, 0, len, SHA-256, version (u16 x 3, 0, u32),
    /// gen, CRC-32 of the 60 bytes before it.
    pub fn encode(&self) -> [u8; RECORD_BYTES] {
        let mut r = [0u8; RECORD_BYTES];
        r[0..4].copy_from_slice(&MAGIC);
        r[4] = self.op;
        r[5] = self.slot;
        r[6] = self.n;
        r[8..12].copy_from_slice(&self.desc.len.to_le_bytes());
        r[12..44].copy_from_slice(&self.desc.sha);
        let (a, b, c, d) = self.desc.version;
        r[44..46].copy_from_slice(&a.to_le_bytes());
        r[46..48].copy_from_slice(&b.to_le_bytes());
        r[48..50].copy_from_slice(&c.to_le_bytes());
        r[52..56].copy_from_slice(&d.to_le_bytes());
        r[56..60].copy_from_slice(&self.gen.to_le_bytes());
        let crc = crc32(&r[..60]);
        r[60..64].copy_from_slice(&crc.to_le_bytes());
        r
    }

    pub fn decode(r: &[u8]) -> Option<Self> {
        if r.len() < RECORD_BYTES || r[0..4] != MAGIC || crc32(&r[..60]) != u32_at(r, 60) || r[5] > 1 {
            return None;
        }
        let mut sha = [0u8; 32];
        sha.copy_from_slice(&r[12..44]);
        let h = |at: usize| u16::from_le_bytes([r[at], r[at + 1]]);
        Some(Record {
            op: r[4],
            slot: r[5],
            n: r[6],
            desc: Desc { len: u32_at(r, 8), sha, version: (h(44), h(46), h(48), u32_at(r, 52)) },
            gen: u32_at(r, 56),
        })
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// CRC-32 (zlib's), bitwise: small, and the records are short.
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg());
        }
    }
    !c
}

/// One slot's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Slot {
    pub desc: Option<Desc>,
    /// Its image confirmed itself (and nothing replaced it since).
    pub confirmed: bool,
    pub bad: Option<u8>,
}

impl Slot {
    /// Bootable as a confirmed image.
    pub fn good(&self) -> bool {
        self.desc.is_some() && self.confirmed && self.bad.is_none()
    }
}

/// The boot records replayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct State {
    /// A live sector was found (no records at all: a rack just installed).
    pub tracked: bool,
    /// The live sector and its generation.
    pub sector: usize,
    pub gen: u32,
    /// The next free record of the live sector ([`RECORDS_PER_SECTOR`]: full).
    pub next: usize,
    pub slots: [Slot; 2],
    /// The slot confirmed last.
    pub active: Option<u8>,
    /// The slot on trial and its boots left.
    pub trial: Option<(u8, u8)>,
}

impl State {
    /// Replay the two sectors (each [`SECTOR_BYTES`], as read from the NOR).
    pub fn read(sectors: [&[u8]; 2]) -> State {
        let gen = |s: &[u8]| Record::decode(&s[..RECORD_BYTES]).filter(|r| r.op == op::HEADER).map(|r| r.gen);
        let live = match (gen(sectors[0]), gen(sectors[1])) {
            (Some(a), Some(b)) => Some(if b > a { 1 } else { 0 }),
            (Some(_), None) => Some(0),
            (None, Some(_)) => Some(1),
            (None, None) => None,
        };
        let mut st = State::default();
        let Some(sec) = live else {
            return st;
        };
        st.tracked = true;
        st.sector = sec;
        st.gen = gen(sectors[sec]).unwrap_or(0);
        st.next = RECORDS_PER_SECTOR;
        let data = sectors[sec];
        for k in 1..RECORDS_PER_SECTOR {
            let raw = &data[k * RECORD_BYTES..(k + 1) * RECORD_BYTES];
            if raw.iter().all(|&b| b == 0xFF) {
                st.next = k;
                break;
            }
            match Record::decode(raw) {
                Some(r) => st.apply(&r),
                // a torn record: an attempt, if a trial is pending
                None => st.apply(&Record::new(op::ATTEMPT, st.trial.map_or(0, |t| t.0), 0)),
            }
        }
        st
    }

    /// One record's effect.
    pub fn apply(&mut self, r: &Record) {
        let s = (r.slot & 1) as usize;
        match r.op {
            op::SLOT => {
                self.slots[s] = Slot { desc: (r.desc.len > 0).then_some(r.desc), confirmed: false, bad: None };
                if self.trial.is_some_and(|t| t.0 as usize == s) {
                    self.trial = None;
                }
                if self.active == Some(s as u8) {
                    self.active = None;
                }
            }
            op::TRIAL if self.slots[s].desc.is_some() => self.trial = Some((s as u8, r.n)),
            op::ATTEMPT => {
                if let Some((t, n)) = self.trial {
                    if t as usize == s {
                        self.trial = Some((t, n.saturating_sub(1)));
                    }
                }
            }
            op::CONFIRM if self.slots[s].desc.is_some() => {
                self.slots[s].confirmed = true;
                self.slots[s].bad = None;
                self.active = Some(s as u8);
                if self.trial.is_some_and(|t| t.0 as usize == s) {
                    self.trial = None;
                }
            }
            op::BAD => {
                self.slots[s].bad = Some(r.n);
                if self.trial.is_some_and(|t| t.0 as usize == s) {
                    self.trial = None;
                }
                if self.active == Some(s as u8) {
                    self.active = None;
                }
            }
            _ => {}
        }
    }

    /// Free records left in the live sector.
    pub fn free(&self) -> usize {
        if self.tracked {
            RECORDS_PER_SECTOR - self.next
        } else {
            0
        }
    }

    /// The confirmed slot other than the active one, if still good (the fallback).
    pub fn previous(&self) -> Option<u8> {
        let other = match self.active {
            Some(a) => 1 - a,
            None => return [0u8, 1].into_iter().find(|&s| self.slots[s as usize].good()),
        };
        self.slots[other as usize].good().then_some(other)
    }

    /// The records that rebuild this state in a fresh sector (after its header): every slot's
    /// image, the previous slot's confirmation before the active one's, the bad marks and the
    /// pending trial.  At most 7.
    pub fn snapshot(&self) -> ([Record; 8], usize) {
        let mut out = [Record::default(); 8];
        let mut n = 0;
        let mut push = |r: Record| {
            out[n] = r;
            n += 1;
        };
        for s in 0..2u8 {
            if let Some(d) = self.slots[s as usize].desc {
                push(Record::slot(s, d));
            }
        }
        let first = self.active.map_or(0, |a| 1 - a);
        for s in [first, 1 - first] {
            let sl = &self.slots[s as usize];
            if sl.desc.is_some() && sl.confirmed {
                push(Record::new(op::CONFIRM, s, 0));
            }
        }
        for s in 0..2u8 {
            if let Some(why) = self.slots[s as usize].bad {
                push(Record::new(op::BAD, s, why));
            }
        }
        if let Some((s, left)) = self.trial {
            push(Record::new(op::TRIAL, s, left));
        }
        (out, n)
    }
}

/// What the first stage boots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boot {
    /// A slot whose image checked out against its record; `trial`: as a trial.
    Slot { slot: u8, trial: bool },
    /// No records at all (a rack just installed): a slot with a valid image tag, unchecked.
    Untracked(u8),
    /// Nothing bootable: the ROM's serial downloader.
    Nothing,
}

/// The first stage's choice (module comment).  `check(slot, desc)`: the slot's image matches
/// its record (length and SHA-256); `tagged(slot)`: the slot holds an image with a valid tag
/// (used only with no records); `append(record)`: the record reached the live sector.
///
/// A pending trial with boots left is booted after its `ATTEMPT` is recorded (if that write
/// fails, no trial this boot); out of boots, or failing its check, it is marked bad.  Then the
/// active slot, then the previous, each checked (twice before a slot is marked bad: a bad
/// mark is permanent until the slot is written again).
pub fn decide(st: &State, mut check: impl FnMut(u8, &Desc) -> bool, mut tagged: impl FnMut(u8) -> bool, mut append: impl FnMut(&Record) -> bool) -> Boot {
    if !st.tracked {
        return [0u8, 1].into_iter().find(|&s| tagged(s)).map_or(Boot::Nothing, Boot::Untracked);
    }
    let full = st.free() < 2;
    if let Some((s, left)) = st.trial {
        let desc = st.slots[s as usize].desc;
        if left == 0 {
            append(&Record::new(op::BAD, s, bad::NOT_CONFIRMED));
        } else if let Some(d) = desc.filter(|d| check(s, d)) {
            let _ = d;
            if !full && append(&Record::new(op::ATTEMPT, s, 0)) {
                return Boot::Slot { slot: s, trial: true };
            }
        } else {
            append(&Record::new(op::BAD, s, bad::HASH));
        }
    }
    let trial = st.trial.map(|t| t.0);
    let mut order = [None; 2];
    order[0] = st.active.filter(|&a| st.slots[a as usize].good());
    order[1] = st.previous().filter(|&p| Some(p) != order[0]);
    for s in order.into_iter().flatten() {
        if Some(s) == trial {
            continue;
        }
        let d = st.slots[s as usize].desc.unwrap();
        if check(s, &d) || check(s, &d) {
            return Boot::Slot { slot: s, trial: false };
        }
        append(&Record::new(op::BAD, s, bad::HASH));
    }
    Boot::Nothing
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec;
    use std::vec::Vec;

    struct Nor {
        sec: [Vec<u8>; 2],
    }

    impl Nor {
        fn new() -> Nor {
            Nor { sec: [vec![0xFF; SECTOR_BYTES as usize], vec![0xFF; SECTOR_BYTES as usize]] }
        }
        fn state(&self) -> State {
            State::read([&self.sec[0], &self.sec[1]])
        }
        fn put(&mut self, sector: usize, k: usize, r: &Record) {
            let at = k * RECORD_BYTES;
            assert!(self.sec[sector][at..at + RECORD_BYTES].iter().all(|&b| b == 0xFF), "written twice");
            self.sec[sector][at..at + RECORD_BYTES].copy_from_slice(&r.encode());
        }
        fn append(&mut self, r: &Record) -> bool {
            let st = self.state();
            if st.free() == 0 {
                return false;
            }
            self.put(st.sector, st.next, r);
            true
        }
        /// As the main compacts: the other sector erased, the snapshot, the header last.
        fn compact(&mut self) {
            let st = self.state();
            let to = if st.tracked { 1 - st.sector } else { 0 };
            self.sec[to].fill(0xFF);
            let (recs, n) = st.snapshot();
            for (k, r) in recs[..n].iter().enumerate() {
                self.put(to, k + 1, r);
            }
            self.put(to, 0, &Record::header(st.gen + 1));
        }
    }

    fn desc(tag: u8) -> Desc {
        Desc { len: 1000 + tag as u32, sha: [tag; 32], version: (0, 1, 0, tag as u32) }
    }

    /// A rack installed and bootstrapped by its main: slot A confirmed.
    fn installed() -> Nor {
        let mut n = Nor::new();
        n.compact();
        assert!(n.append(&Record::slot(0, desc(1))));
        assert!(n.append(&Record::new(op::CONFIRM, 0, 0)));
        n
    }

    fn boot(n: &mut Nor, good: [bool; 2]) -> Boot {
        let st = n.state();
        let mut writes = Vec::new();
        let b = decide(&st, |s, _| good[s as usize], |_| true, |r| {
            writes.push(*r);
            true
        });
        for w in writes {
            assert!(n.append(&w));
        }
        b
    }

    fn update(n: &mut Nor, s: u8, d: Desc) {
        n.append(&Record::slot(s, Desc::default()));
        n.append(&Record::slot(s, d));
        n.append(&Record::new(op::TRIAL, s, TRIAL_ATTEMPTS));
    }

    #[test]
    fn record_round_trip() {
        let r = Record { gen: 7, n: 3, ..Record::slot(1, desc(9)) };
        assert_eq!(Record::decode(&r.encode()), Some(r));
        let mut e = r.encode();
        e[20] ^= 1;
        assert_eq!(Record::decode(&e), None);
    }

    #[test]
    fn no_records_boots_a_tagged_slot() {
        let st = Nor::new().state();
        assert!(!st.tracked);
        assert_eq!(decide(&st, |_, _| true, |s| s == 1, |_| true), Boot::Untracked(1));
        assert_eq!(decide(&st, |_, _| true, |_| false, |_| true), Boot::Nothing);
    }

    #[test]
    fn trial_confirms_then_next_update_goes_to_the_other_slot() {
        let mut n = installed();
        assert_eq!(boot(&mut n, [true, true]), Boot::Slot { slot: 0, trial: false });
        update(&mut n, 1, desc(2));
        assert_eq!(boot(&mut n, [true, true]), Boot::Slot { slot: 1, trial: true });
        n.append(&Record::new(op::CONFIRM, 1, 0));
        let st = n.state();
        assert_eq!((st.active, st.trial, st.previous()), (Some(1), None, Some(0)));
        assert_eq!(boot(&mut n, [true, true]), Boot::Slot { slot: 1, trial: false });
        // the next update: slot A (not running), then A's trial
        update(&mut n, 0, desc(3));
        assert_eq!(n.state().previous(), None, "A being replaced is no fallback");
        assert_eq!(boot(&mut n, [true, true]), Boot::Slot { slot: 0, trial: true });
    }

    #[test]
    fn unconfirmed_trial_reverts_after_its_boots() {
        let mut n = installed();
        update(&mut n, 1, desc(2));
        for _ in 0..TRIAL_ATTEMPTS {
            assert_eq!(boot(&mut n, [true, true]), Boot::Slot { slot: 1, trial: true });
        }
        assert_eq!(boot(&mut n, [true, true]), Boot::Slot { slot: 0, trial: false });
        let st = n.state();
        assert_eq!((st.slots[1].bad, st.trial, st.active), (Some(bad::NOT_CONFIRMED), None, Some(0)));
        assert_eq!(boot(&mut n, [true, true]), Boot::Slot { slot: 0, trial: false });
    }

    #[test]
    fn corrupt_trial_and_corrupt_active_fall_back() {
        let mut n = installed();
        update(&mut n, 1, desc(2));
        assert_eq!(boot(&mut n, [true, false]), Boot::Slot { slot: 0, trial: false });
        assert_eq!(n.state().slots[1].bad, Some(bad::HASH));
        // B confirmed, then B corrupted: A (previous) boots
        let mut n = installed();
        update(&mut n, 1, desc(2));
        boot(&mut n, [true, true]);
        n.append(&Record::new(op::CONFIRM, 1, 0));
        assert_eq!(boot(&mut n, [true, false]), Boot::Slot { slot: 0, trial: false });
        assert_eq!(n.state().slots[1].bad, Some(bad::HASH));
        assert_eq!(boot(&mut n, [false, false]), Boot::Nothing);
    }

    #[test]
    fn interrupted_slot_write_keeps_the_old_slot() {
        let mut n = installed();
        // the main erased B (its record) and was cut before SLOT + TRIAL
        n.append(&Record::slot(1, Desc::default()));
        assert_eq!(boot(&mut n, [true, true]), Boot::Slot { slot: 0, trial: false });
        // a torn TRIAL record (cut while programming): no trial, A boots
        let mut n = installed();
        n.append(&Record::slot(1, Desc::default()));
        n.append(&Record::slot(1, desc(2)));
        let st = n.state();
        n.sec[st.sector][st.next * RECORD_BYTES..st.next * RECORD_BYTES + 10].fill(0);
        assert_eq!(n.state().trial, None);
        assert_eq!(boot(&mut n, [true, true]), Boot::Slot { slot: 0, trial: false });
    }

    #[test]
    fn torn_attempt_counts() {
        let mut n = installed();
        update(&mut n, 1, desc(2));
        let st = n.state();
        n.sec[st.sector][st.next * RECORD_BYTES] = 0;
        assert_eq!(n.state().trial, Some((1, TRIAL_ATTEMPTS - 1)));
    }

    #[test]
    fn compaction_keeps_the_state_and_is_atomic() {
        let mut n = installed();
        update(&mut n, 1, desc(2));
        boot(&mut n, [true, true]);
        let before = n.state();
        n.compact();
        let after = n.state();
        assert_eq!((after.slots, after.active, after.trial), (before.slots, before.active, before.trial));
        assert_eq!(after.gen, before.gen + 1);
        // cut before the header: the old sector stays live
        let mut m = installed();
        let st = m.state();
        let to = 1 - st.sector;
        m.put(to, 1, &Record::slot(1, desc(5)));
        assert_eq!(m.state(), st);
    }

    #[test]
    fn full_sector_gives_no_trial() {
        let mut n = installed();
        update(&mut n, 1, desc(2));
        while n.state().free() > 1 {
            n.append(&Record::new(0x7F, 0, 0));
        }
        assert_eq!(boot(&mut n, [true, true]), Boot::Slot { slot: 0, trial: false });
    }

    #[test]
    fn remap_values() {
        assert_eq!(remap(0), None);
        assert_eq!(remap(1), Some((0x3002_0001, 0x3022_0000, 0x20_0000)));
    }
}
