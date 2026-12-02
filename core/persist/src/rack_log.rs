// SPDX-License-Identifier: AGPL-3.0-or-later
//! The VisionCB rack's event log in its NOR (rack_rt1176 `rack_log`): ADC health events and a
//! counters row every 10 s, kept over power cycles and replayed on the USB log at the next boot.
//!
//! [`SECTORS`] 4 KiB sectors at [`REGION`], used as a ring of 64-byte records ([`BYTES`]), each
//! self-checking (magic, CRC-32) and numbered ([`Record::seq`], rising over all boots).  Every
//! boot starts writing at the start of the sector after the one holding the newest record, and
//! erases a sector only right before its first record: a power cut mid-erase or mid-program
//! leaves at most that one record or that one (oldest) sector bad, and a record is never
//! programmed twice.
//!
//! Wrapping arithmetic where the compiler cannot bound it (the rack builds with overflow checks,
//! and each check's panic location is a constant in its full DTCM).
use core::ops::Range;

pub const SECTOR: u32 = 4096;
pub const SECTORS: u32 = 32;
/// In the NOR layout's reserved range 0x62_0000..0x7B_FFFF (docs/FIRMWARE_UPDATE_PACKAGES.md §5),
/// just below the settings (`mix_names::REGION`).
pub const REGION: u32 = 0x007A_0000;
pub const END: u32 = REGION + SECTORS * SECTOR;
pub const BYTES: usize = 64;
pub const PER_SECTOR: u32 = SECTOR / BYTES as u32;
pub const RECORDS: u32 = SECTORS * PER_SECTOR;
pub const WORDS: usize = 11;
const MAGIC: u16 = 0x4C52;
const _: () = assert!(REGION % SECTOR == 0 && END <= crate::mix_names::REGION);

/// [`Record::kind`].
pub mod kind {
    /// The 10 s counters row (`words` in the rack's `rack_log::summary` order).
    pub const SUMMARY: u8 = 1;
    /// An ADC health event from the M4 (`osrf_rt1176_ipc::control::AdcEvent` kinds are 2..).
    pub const ADC: u8 = 2;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub seq: u32,
    pub boot: u32,
    pub uptime_ms: u32,
    pub kind: u8,
    /// Free per kind (the summary: events not written in its window).
    pub aux: u8,
    pub words: [u32; WORDS],
}

impl Record {
    pub fn encode(&self) -> [u8; BYTES] {
        let mut b = [0u8; BYTES];
        b[0..4].copy_from_slice(&self.seq.to_le_bytes());
        b[4..8].copy_from_slice(&self.boot.to_le_bytes());
        b[8..12].copy_from_slice(&self.uptime_ms.to_le_bytes());
        b[12] = self.kind;
        b[13] = self.aux;
        b[14..16].copy_from_slice(&MAGIC.to_le_bytes());
        // zips, not computed indices: no panic paths (the rack's DTCM, where its constants go,
        // is full)
        for (c, w) in b[16..BYTES - 4].chunks_exact_mut(4).zip(self.words) {
            c.iter_mut().zip(w.to_le_bytes()).for_each(|(d, v)| *d = v);
        }
        let c = crc32(&b[..BYTES - 4]);
        b[BYTES - 4..].iter_mut().zip(c.to_le_bytes()).for_each(|(d, v)| *d = v);
        b
    }

    /// None for an erased, torn or foreign slot.
    pub fn decode(b: &[u8; BYTES]) -> Option<Self> {
        let mut w = [0u32; BYTES / 4];
        for (d, c) in w.iter_mut().zip(b.chunks_exact(4)) {
            *d = c.iter().rev().fold(0, |a, &v| a << 8 | v as u32);
        }
        if b[14..16] != MAGIC.to_le_bytes() || w[BYTES / 4 - 1] != crc32(&b[..BYTES - 4]) {
            return None;
        }
        let mut words = [0u32; WORDS];
        words.iter_mut().zip(&w[4..]).for_each(|(d, v)| *d = *v);
        Some(Record { seq: w[0], boot: w[1], uptime_ms: w[2], kind: b[12], aux: b[13], words })
    }
}

/// Record `i`'s NOR offset.
pub const fn addr(i: u32) -> u32 {
    REGION.wrapping_add((i % RECORDS).wrapping_mul(BYTES as u32))
}

/// The boot scan: every slot's record seen in turn; where this boot writes and its numbers.
#[derive(Default)]
pub struct Scan {
    /// The newest record's (seq, index).
    newest: Option<(u32, u32)>,
    max_boot: u32,
}

impl Scan {
    pub fn see(&mut self, index: u32, r: Option<&Record>) {
        let Some(r) = r else { return };
        if self.newest.is_none_or(|(s, _)| r.seq > s) {
            self.newest = Some((r.seq, index));
        }
        self.max_boot = self.max_boot.max(r.boot);
    }
    /// This boot's first record index (a sector's start, erased before it is written).
    pub fn start(&self) -> u32 {
        self.newest.map_or(0, |(_, i)| (i / PER_SECTOR).wrapping_add(1) % SECTORS * PER_SECTOR)
    }
    pub fn next_seq(&self) -> u32 {
        self.newest.map_or(1, |(s, _)| s.wrapping_add(1))
    }
    pub fn boot(&self) -> u32 {
        self.max_boot.wrapping_add(1)
    }
}

/// The record indices older than this boot's `start`, oldest first: the sectors after `start`'s
/// round the ring (`start`'s own sector is erased for this boot).
pub fn older(start: u32) -> Range<u32> {
    let s = start / PER_SECTOR % SECTORS;
    (s + 1) * PER_SECTOR..(s + SECTORS) * PER_SECTOR
}

/// The next record after `i` must be preceded by an erase of its sector.
pub const fn needs_erase(i: u32) -> bool {
    i % PER_SECTOR == 0
}

fn crc32(b: &[u8]) -> u32 {
    let mut c = !0u32;
    for &v in b {
        c ^= v as u32;
        for _ in 0..8 {
            c = (c >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(c & 1));
        }
    }
    !c
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::vec::Vec;

    fn rec(seq: u32, boot: u32) -> Record {
        Record { seq, boot, uptime_ms: seq * 10, kind: kind::SUMMARY, aux: 0, words: [seq; WORDS] }
    }

    #[test]
    fn round_trip_and_rejects() {
        let r = Record { seq: 7, boot: 3, uptime_ms: 123_456, kind: kind::ADC, aux: 9, words: core::array::from_fn(|i| i as u32 * 0x0101_0101) };
        let b = r.encode();
        assert_eq!(Record::decode(&b), Some(r));
        assert_eq!(Record::decode(&[0xFF; BYTES]), None);
        assert_eq!(Record::decode(&[0; BYTES]), None);
        // a torn program (NOR bits only go 1 -> 0): any byte left erased fails
        for i in 0..BYTES {
            let mut t = b;
            t[i] = 0xFF;
            if t != b {
                assert_eq!(Record::decode(&t), None, "byte {i}");
            }
        }
    }

    /// A RAM model of the region: boots write rows, the scan finds the head, older() replays
    /// in seq order, and a torn last record is passed over.
    #[test]
    fn ring_over_boots_and_wrap() {
        let mut nor: Vec<Option<[u8; BYTES]>> = std::vec![None; RECORDS as usize];
        let scan = |nor: &Vec<Option<[u8; BYTES]>>| {
            let mut s = Scan::default();
            for i in 0..RECORDS {
                s.see(i, nor[i as usize].as_ref().and_then(Record::decode).as_ref());
            }
            s
        };
        let mut expect_boot = 1;
        // boots of varying length, enough to wrap the ring twice
        for (n, len) in [5u32, 200, 1, 64, 1500, 3000, 70].into_iter().enumerate() {
            let s = scan(&nor);
            assert_eq!(s.boot(), expect_boot, "boot {n}");
            let start = s.start();
            assert_eq!(start % PER_SECTOR, 0);
            // replay: strictly rising seqs, all from earlier boots
            let mut last = 0;
            for i in older(start) {
                if let Some(r) = nor[(i % RECORDS) as usize].as_ref().and_then(Record::decode) {
                    assert!(r.seq > last && r.boot < expect_boot);
                    last = r.seq;
                }
            }
            assert_eq!(s.next_seq(), last + 1);
            let mut seq = s.next_seq();
            for k in 0..len {
                let i = (start + k) % RECORDS;
                if needs_erase(i) {
                    for j in i..i + PER_SECTOR {
                        nor[j as usize] = None;
                    }
                }
                nor[i as usize] = Some(rec(seq, expect_boot).encode());
                seq += 1;
            }
            // a power cut tore the next record
            let i = ((start + len) % RECORDS) as usize;
            if !needs_erase(i as u32) {
                let mut t = rec(seq, expect_boot).encode();
                t[40..].fill(0xFF);
                nor[i] = Some(t);
            }
            expect_boot += 1;
        }
        // the newest boot's 70 records all still there after the wraps
        let s = scan(&nor);
        let n = older(s.start()).filter(|&i| nor[(i % RECORDS) as usize].as_ref().and_then(Record::decode).is_some_and(|r| r.boot == 7)).count();
        assert_eq!(n, 70);
    }

    #[test]
    fn empty_region_starts_at_zero() {
        let s = Scan::default();
        assert_eq!((s.start(), s.next_seq(), s.boot()), (0, 1, 1));
        assert_eq!(older(0), PER_SECTOR..SECTORS * PER_SECTOR);
    }
}
