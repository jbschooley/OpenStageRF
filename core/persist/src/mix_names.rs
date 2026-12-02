// SPDX-License-Identifier: AGPL-3.0-or-later
//! CRC-32 journal records for stable API mix IDs (not carrier positions). No keys are stored.
//! Unknown schemas, invalid names and torn/corrupt records are ignored at boot.
use osrf_link_mode::label::{self, LABEL_LEN};

// Schema 1 reserves eight bytes per name; changing the label width needs a new schema.
const _: () = assert!(LABEL_LEN == 8);

pub type Names = [Option<[u8; LABEL_LEN]>; 8];
/// Successfully applied routing and master controls, by stable API mix ID.
pub type Mixes = [Option<Mix>; 8];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mix { pub left: u8, pub right: u8, pub gain: i16, pub mute: bool }
impl Mix {
    fn valid(self) -> bool {
        (self.left < 32 || self.left == 255) && (self.right < 32 || self.right == 255)
            && (-900..=100).contains(&self.gain)
    }
}
pub const BYTES: usize = 128;
pub const SECTOR: u32 = 4096;
// Teensy4.1's HalfKay-preserved EEPROM area, first two sectors only. The
// factory recovery image in the final sector at0x7ff000 must never be touched.
// This is OSRF's journal format, not Arduino EEPROM emulation; do not mix users.
pub const REGION: u32 = 0x007C_0000;
pub const SLOTS_PER_SECTOR: u32 = SECTOR / BYTES as u32;
pub const SLOTS: u32 = 2 * SLOTS_PER_SECTOR;
const MAGIC: [u8; 4] = *b"RMN1";

/// Recognizable newer data must be retained on a firmware downgrade. Do not
/// silently replace it with defaults just because this firmware cannot decode it.
pub fn newer_schema(b: &[u8; BYTES]) -> bool {
    b[..4] == MAGIC && u32::from_le_bytes(b[4..8].try_into().unwrap()) > 2
        && b[BYTES-4..] == crc32(&b[..BYTES-4]).to_le_bytes()
}

/// A torn first save may have only a prefix of the magic programmed. Recognize
/// that prefix so a power cut before the first valid record does not lock storage.
pub fn foreign_data(b: &[u8; BYTES]) -> bool {
    if b == &[255; BYTES] { return false; }
    let mut erased_tail = false;
    for (got, expected) in b[..4].iter().zip(MAGIC) {
        if *got == 255 { erased_tail = true; }
        else if erased_tail || *got != expected { return true; }
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub seq: u32,
    pub names: Names,
    pub mixes: Mixes,
}

impl Record {
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.mix_journal_encode")]
    #[inline(never)]
    pub fn encode(self) -> [u8; BYTES] {
        let mut b = [0u8; BYTES];
        b[..4].copy_from_slice(&MAGIC);
        b[4..8].copy_from_slice(&2u32.to_le_bytes());
        b[8..12].copy_from_slice(&self.seq.to_le_bytes());
        for (i, name) in self.names.iter().enumerate() {
            if let Some(name) = name {
                b[12] |= 1 << i;
                b[16 + i * LABEL_LEN..16 + (i + 1) * LABEL_LEN].copy_from_slice(name);
            }
        }
        for (i, mix) in self.mixes.iter().enumerate() {
            if let Some(m) = mix {
                b[13] |= 1 << i;
                let o = 80 + i * 5;
                b[o] = m.left; b[o+1] = m.right;
                b[o+2..o+4].copy_from_slice(&m.gain.to_le_bytes()); b[o+4] = m.mute as u8;
            }
        }
        let crc = crc32(&b[..BYTES - 4]);
        b[BYTES - 4..].copy_from_slice(&crc.to_le_bytes());
        b
    }

    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.mix_journal_decode")]
    #[inline(never)]
    pub fn decode(b: &[u8; BYTES]) -> Option<Self> {
        let schema = u32::from_le_bytes(b[4..8].try_into().ok()?);
        if b[..4] != MAGIC || !(1..=2).contains(&schema)
            || b[BYTES - 4..] != crc32(&b[..BYTES - 4]).to_le_bytes()
            || b[14..16] != [0; 2] || b[120..BYTES - 4].iter().any(|&v| v != 0)
            || (schema == 1 && (b[13] != 0 || b[80..120].iter().any(|&v| v != 0)))
        {
            return None;
        }
        let mut names = [None; 8];
        let mut mixes = [None; 8];
        for (i, dst) in names.iter_mut().enumerate() {
            let name: [u8; LABEL_LEN] = b[16 + i * LABEL_LEN..16 + (i + 1) * LABEL_LEN].try_into().ok()?;
            if b[12] & (1 << i) != 0 {
                let text = core::str::from_utf8(&name).ok()?;
                if label::pad(text).ok()? != name { return None; }
                *dst = Some(name);
            } else if name != [0; LABEL_LEN] {
                return None;
            }
        }
        if schema == 2 {
            for (i, dst) in mixes.iter_mut().enumerate() {
                let o = 80 + i * 5;
                if b[13] & (1 << i) != 0 {
                    let m = Mix { left: b[o], right: b[o+1], gain: i16::from_le_bytes([b[o+2],b[o+3]]), mute: b[o+4] != 0 };
                    if b[o+4] > 1 || !m.valid() { return None; }
                    *dst = Some(m);
                } else if b[o..o+5] != [0; 5] { return None; }
            }
        }
        Some(Self { seq: u32::from_le_bytes(b[8..12].try_into().ok()?), names, mixes })
    }
}

/// Incorporate a scanned slot, ignoring torn/unknown records and comparing wrapping sequences.
pub fn scan(newest: &mut Option<(u32, Record)>, slot: u32, bytes: &[u8; BYTES]) {
    if let Some(r) = Record::decode(bytes) {
        if newest.is_none_or(|(_, n)| newer(r.seq, n.seq)) { *newest = Some((slot, r)); }
    }
}

/// Serial number comparison across wrap; a two-sector journal spans much less than 2^31 saves.
pub fn newer(a: u32, b: u32) -> bool { a != b && a.wrapping_sub(b) < 0x8000_0000 }

/// The sector containing the previous valid record must never be erased before its replacement.
pub fn may_erase(slot: u32, newest_slot: Option<u32>) -> bool {
    slot % SLOTS_PER_SECTOR == 0
        && newest_slot.is_none_or(|n| n / SLOTS_PER_SECTOR != slot / SLOTS_PER_SECTOR)
}

fn crc32(b: &[u8]) -> u32 {
    let mut c = !0u32;
    for &v in b {
        c ^= v as u32;
        for _ in 0..8 { c = (c >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(c & 1)); }
    }
    !c
}

#[cfg(test)]
mod tests {
    use super::*;
    fn example() -> Record {
        let mut names = [None; 8];
        names[0] = Some(*b"Vocals  "); names[7] = Some(*b"        ");
        Record { seq: u32::MAX, names, mixes: [None; 8] }
    }
    #[test]
    fn stable_ids_blank_and_defaults_roundtrip() {
        let r = example(); assert_eq!(Record::decode(&r.encode()), Some(r));
        assert_eq!(Record::decode(&[255; BYTES]), None);
        assert_eq!(Record::decode(&[0; BYTES]), None);
    }
    #[test]
    fn every_single_bit_error_and_program_prefix_rejected() {
        let r = example().encode();
        for i in 0..BYTES * 8 {
            let mut b = r; b[i / 8] ^= 1 << (i % 8);
            assert_eq!(Record::decode(&b), None, "bit {i}");
        }
        for n in 0..BYTES {
            let mut b = [255; BYTES]; b[..n].copy_from_slice(&r[..n]);
            assert_eq!(Record::decode(&b), None, "prefix {n}");
        }
    }
    #[test]
    fn rejects_bad_names_schema_reserved_even_with_good_crc() {
        for (i, v) in [(4, 3), (16, b'_'), (16, 0xff), (16, b' '), (14, 1), (80, 1), (24, 1)] {
            let mut b = example().encode(); b[i] = v;
            let c = crc32(&b[..BYTES - 4]); b[BYTES - 4..].copy_from_slice(&c.to_le_bytes());
            assert_eq!(Record::decode(&b), None, "offset {i}");
        }
    }
    #[test]
    fn boot_scan_keeps_previous_record_for_every_torn_replacement() {
        let old = Record { seq: u32::MAX, ..example() };
        let mut new = old; new.seq = 0; new.names[0] = Some(*b"Keys-L  ");
        let encoded = new.encode();
        for cut in 0..=BYTES {
            let mut b = [255; BYTES]; b[..cut].copy_from_slice(&encoded[..cut]);
            let mut latest = None;
            // Replacement in the lower-address sector, scanned first after wrap.
            scan(&mut latest, 0, &b); scan(&mut latest, SLOTS - 1, &old.encode());
            assert_eq!(latest, if cut == BYTES { Some((0, new)) } else { Some((SLOTS - 1, old)) });
        }
        let mut unknown = encoded; unknown[4] = 3;
        let c = crc32(&unknown[..BYTES - 4]); unknown[BYTES - 4..].copy_from_slice(&c.to_le_bytes());
        let mut latest = None;
        scan(&mut latest, 0, &old.encode()); scan(&mut latest, 1, &unknown);
        assert_eq!(latest, Some((0, old)));
    }

    #[test]
    fn wrap_and_sector_safety() {
        assert!(newer(0, u32::MAX)); assert!(!newer(u32::MAX, 0)); assert!(!newer(7, 7));
        assert!(may_erase(0, None)); assert!(may_erase(32, Some(31)));
        assert!(may_erase(0, Some(63))); assert!(!may_erase(0, Some(4)));
        assert!(!may_erase(1, Some(63)));
    }

    #[test]
    fn applied_settings_roundtrip_legacy_migration_and_validation() {
        let mut r = example();
        r.mixes[0] = Some(Mix { left: 1, right: 0, gain: -120, mute: true });
        r.mixes[7] = Some(Mix { left: 255, right: 31, gain: 100, mute: false });
        assert_eq!(Record::decode(&r.encode()), Some(r));
        // Genuine v1 layout: names only, otherwise-zero reserved bytes, its own CRC.
        let mut old = example().encode(); old[4] = 1;
        let c = crc32(&old[..BYTES-4]); old[BYTES-4..].copy_from_slice(&c.to_le_bytes());
        assert_eq!(Record::decode(&old), Some(example()));
        for (offset,value) in [(80,32),(84,2),(83,4),(120,1)] {
            let mut b = r.encode(); b[offset] = value;
            let c = crc32(&b[..BYTES-4]); b[BYTES-4..].copy_from_slice(&c.to_le_bytes());
            assert_eq!(Record::decode(&b), None);
        }
    }

    #[test]
    fn protected_region_and_future_schema_guard() {
        assert!(REGION >= 0x7c0000 && REGION + 2*SECTOR <= 0x7ff000);
        let mut b = example().encode(); b[4] = 3;
        let c = crc32(&b[..BYTES-4]); b[BYTES-4..].copy_from_slice(&c.to_le_bytes());
        assert!(newer_schema(&b)); assert_eq!(Record::decode(&b), None);
        b[80] ^= 1; assert!(!newer_schema(&b));
        let record = example().encode();
        for cut in 0..=BYTES {
            let mut torn = [255; BYTES]; torn[..cut].copy_from_slice(&record[..cut]);
            assert!(!foreign_data(&torn));
        }
        assert!(foreign_data(&[0; BYTES]));
    }

    #[test]
    fn every_torn_settings_save_keeps_the_previous_complete_snapshot() {
        let old = example(); let mut new = old; new.seq = 0;
        new.mixes[0] = Some(Mix { left: 255, right: 1, gain: -900, mute: false });
        new.names[0] = Some(*b"Mix 69  ");
        let bytes = new.encode();
        for cut in 0..=BYTES {
            let mut torn = [255; BYTES]; torn[..cut].copy_from_slice(&bytes[..cut]);
            let mut latest = None;
            scan(&mut latest, 0, &torn); scan(&mut latest, SLOTS-1, &old.encode());
            assert_eq!(latest, if cut == BYTES {Some((0,new))} else {Some((SLOTS-1,old))});
        }
    }
}
