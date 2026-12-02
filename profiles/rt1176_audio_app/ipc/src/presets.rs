// SPDX-License-Identifier: AGPL-3.0-or-later
//! The presets the M7 keeps in its settings store (`preset/NN`, `rack_names`), for the M4's
//! control API (`osrf_control::preset`): the M7 writes a slot after its boot load and after each
//! save, the M4 reads them (`/presets`, `preset_recall`) and never the NOR.  Records are opaque
//! here (`osrf_control::preset::Preset::encode`).  A sequence lock over the whole table: `seq`
//! odd while the M7 writes, even (and not 0) once the table is published.
use core::sync::atomic::{fence, AtomicU32, Ordering::*};

pub const SLOTS: usize = 8;
/// Largest record, bytes.
pub const RECORD_BYTES: usize = 400;
const WORDS: usize = RECORD_BYTES / 4;

#[repr(C)]
pub struct Presets {
    pub seq: AtomicU32,
    /// Per slot: the record's length, 0 = no preset.
    len: [AtomicU32; SLOTS],
    words: [[AtomicU32; WORDS]; SLOTS],
}

impl Presets {
    pub const fn new() -> Presets {
        Presets { seq: AtomicU32::new(0), len: [const { AtomicU32::new(0) }; SLOTS], words: [const { [const { AtomicU32::new(0) }; WORDS] }; SLOTS] }
    }

    /// M7: slot `slot` is `record` now (`None`: empty).  `false` for a slot or length out of range.
    pub fn publish(&self, slot: usize, record: Option<&[u8]>) -> bool {
        if slot >= SLOTS || record.is_some_and(|r| r.is_empty() || r.len() > RECORD_BYTES) {
            return false;
        }
        let seq = self.seq.load(Relaxed);
        let start = if seq % 2 == 0 { seq.wrapping_add(1) } else { seq };
        self.seq.store(start, Release);
        fence(Release);
        match record {
            None => self.len[slot].store(0, Relaxed),
            Some(r) => {
                for (k, w) in self.words[slot].iter().enumerate() {
                    let mut b = [0u8; 4];
                    for (j, x) in b.iter_mut().enumerate() {
                        *x = r.get(4 * k + j).copied().unwrap_or(0);
                    }
                    w.store(u32::from_le_bytes(b), Relaxed);
                }
                self.len[slot].store(r.len() as u32, Relaxed);
            }
        }
        self.seq.store(start.wrapping_add(1).max(2), Release);
        true
    }

    /// M7: the table is complete (after its boot load), even with no preset in it.
    pub fn ready(&self) {
        let seq = self.seq.load(Relaxed);
        if seq == 0 {
            self.seq.store(2, Release);
        }
    }

    /// M4: the table's generation (`None` until the M7 published it, or while it writes).
    pub fn generation(&self) -> Option<u32> {
        crate::invalidate_of(&self.seq);
        let a = self.seq.load(Acquire);
        (a != 0 && a % 2 == 0).then_some(a)
    }

    /// M4: slot `slot`'s record into `out`; `Some(0)` for an empty slot, `None` while the M7
    /// writes (retry) or for a bad slot.
    pub fn read(&self, slot: usize, out: &mut [u8]) -> Option<usize> {
        // the sequence (generation), the length, the words, the sequence again: each read of
        // the M7's words after an invalidate of their lines (crate::invalidate)
        let a = self.generation()?;
        let len_word = self.len.get(slot)?;
        crate::invalidate_of(len_word);
        let len = len_word.load(Relaxed) as usize;
        if len > RECORD_BYTES || len > out.len() {
            return None;
        }
        crate::invalidate(self.words[slot].as_ptr() as usize, len);
        for (k, w) in self.words[slot].iter().enumerate().take(len.div_ceil(4)) {
            let b = w.load(Relaxed).to_le_bytes();
            for (j, x) in b.iter().enumerate() {
                if let Some(o) = out.get_mut(4 * k + j).filter(|_| 4 * k + j < len) {
                    *o = *x;
                }
            }
        }
        fence(Acquire);
        crate::invalidate_of(&self.seq);
        (self.seq.load(Relaxed) == a).then_some(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slot_round_trips() {
        let p = Presets::new();
        assert_eq!(p.generation(), None);
        p.ready();
        assert_eq!(p.generation(), Some(2));
        let rec: [u8; 321] = core::array::from_fn(|i| i as u8);
        assert!(p.publish(3, Some(&rec)));
        let mut out = [0u8; RECORD_BYTES];
        assert_eq!(p.read(3, &mut out), Some(321));
        assert_eq!(&out[..321], &rec[..]);
        assert_eq!(p.read(2, &mut out), Some(0));
        assert!(p.publish(3, None));
        assert_eq!(p.read(3, &mut out), Some(0));
        assert!(!p.publish(8, None) && !p.publish(0, Some(&[0u8; RECORD_BYTES + 1])));
        assert!(p.generation().unwrap() > 2);
    }
}
