// SPDX-License-Identifier: AGPL-3.0-or-later
//! The read side of a receive ring that a DMA writes round and round (the Teensy pack's FlexIO
//! bit ports, `profiles/teensy41_audio_app/src/flexio_rx.rs`), with the positions kept as
//! free-running word counts.
//!
//! With ring indices alone, the fill (`write - read` modulo the ring) cannot tell a reader a
//! few words behind from one a lap and a few words behind: the second read words the DMA had
//! already overwritten and handed them on as current, the stale bits spliced into the stream.
//! A free-running write position ([`extend`], kept up by whoever sees the DMA's index at least
//! once a lap: the port's major-loop interrupt) makes the real fill known, and [`plan`] skips a
//! reader that fell more than a lap behind (or past the shed point) to fresh data and says how
//! many words it skipped, for the deframer to drop what it held and hunt again
//! (`Deframer::skip_words`).

/// Words of margin under a whole lap: a reader this close to being lapped is treated as
/// lapped, as the DMA goes on writing (a word every ~32 us) while the reader copies.
pub const LAP_GUARD_WORDS: usize = 8;

/// The writer's free-running position from `last` (an earlier one) and its ring index now
/// (`index < ring`, `ring` a power of two dividing 2^32).  Right while fewer than `ring` words
/// were written since `last` was taken.
pub const fn extend(last: u32, index: usize, ring: usize) -> u32 {
    let step = (index as u32).wrapping_sub(last) & (ring as u32 - 1);
    last.wrapping_add(step)
}

/// A read's plan: take `n` words from free-running position `start`, after skipping `skipped`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Read {
    pub start: u32,
    pub n: usize,
    /// Words skipped from the reader's old position to `start` (0: none).
    pub skipped: u32,
    /// The reader was a lap or more behind (within [`LAP_GUARD_WORDS`]): its oldest words were
    /// overwritten.
    pub lapped: bool,
}

/// What a reader at free-running position `rd` takes of a ring written up to `wr`: at most
/// `want` words.  A reader more than `shed_above` words behind (load shedding), or lapped,
/// first skips to `shed_to` words behind the writer.  `shed_to` must be under
/// `ring - LAP_GUARD_WORDS`.  A reader "ahead" of the writer (impossible but for a lost
/// update) is treated as lapped.
pub fn plan(wr: u32, rd: u32, want: usize, ring: usize, shed_above: usize, shed_to: usize) -> Read {
    debug_assert!(shed_to + LAP_GUARD_WORDS < ring);
    let behind = wr.wrapping_sub(rd);
    let lapped = behind as u64 > (ring - LAP_GUARD_WORDS) as u64;
    let (start, fill, skipped) = if lapped || behind as u64 > shed_above as u64 {
        let start = wr.wrapping_sub(shed_to as u32);
        (start, shed_to, start.wrapping_sub(rd))
    } else {
        (rd, behind as usize, 0)
    };
    Read { start, n: want.min(fill), skipped, lapped }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    const RING: usize = 2048;
    const SHED_ABOVE: usize = 1350;
    const SHED_TO: usize = 310;

    /// A DMA writing word `k` (its free-running number) into `ring[k % RING]`, and the reader.
    struct Sim {
        ring: Vec<u32>,
        /// Words written so far (free-running), and the reader's position.
        written: u32,
        rd: u32,
        /// What an interrupt saw of the writer at least once a lap.
        wr_seen: u32,
    }
    impl Sim {
        fn new(start: u32) -> Self {
            Sim { ring: std::vec![0; RING], written: start, rd: start, wr_seen: start }
        }
        fn dma(&mut self, words: u32) {
            for _ in 0..words {
                self.ring[self.written as usize % RING] = self.written;
                self.written = self.written.wrapping_add(1);
                // the port's interrupt every four words
                if self.written % 4 == 0 {
                    self.wr_seen = extend(self.wr_seen, self.written as usize % RING, RING);
                }
            }
        }
    }

    /// A reader stalled for random times, up to several laps: every word it reads is the word
    /// the DMA wrote at that position (never an overwritten one taken as current), and every
    /// jump forward is reported as skipped words.
    #[test]
    fn a_stalled_reader_never_reads_overwritten_words() {
        for start in [0u32, u32::MAX - 5000] {
            let mut s = Sim::new(start);
            let mut seed = 0x1234_5678u32;
            let mut rnd = |n: u32| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed % n
            };
            let (mut laps, mut sheds, mut read) = (0, 0, 0u64);
            for step in 0..20_000 {
                // most reads come soon; now and then a long stall, up to three laps
                let stall = if step % 97 == 0 { 2000 + rnd(3 * RING as u32) } else { rnd(64) };
                s.dma(stall);
                let wr = extend(s.wr_seen, s.written as usize % RING, RING);
                assert_eq!(wr, s.written, "the free-running position follows the DMA");
                let r = plan(wr, s.rd, 64, RING, SHED_ABOVE, SHED_TO);
                let behind = s.written.wrapping_sub(s.rd) as usize;
                assert_eq!(r.lapped, behind > RING - LAP_GUARD_WORDS);
                if r.skipped > 0 {
                    assert_eq!(r.start, s.rd.wrapping_add(r.skipped));
                    assert!(behind > SHED_ABOVE);
                    sheds += 1;
                    laps += r.lapped as u32;
                }
                for k in 0..r.n as u32 {
                    let pos = r.start.wrapping_add(k);
                    assert_eq!(s.ring[pos as usize % RING], pos, "word {pos} read overwritten (reader at {}, writer at {})", s.rd, s.written);
                }
                s.rd = r.start.wrapping_add(r.n as u32);
                read += r.n as u64;
            }
            assert!(laps > 50 && sheds > laps && read > 100_000, "laps {laps} sheds {sheds} read {read}");
        }
    }

    /// The ring-index arithmetic this replaces: a reader stalled a lap and a bit sees a small
    /// fill and reads overwritten words as current (what the free-running position prevents).
    #[test]
    fn ring_indices_alone_cannot_see_a_lap() {
        let mut s = Sim::new(0);
        s.dma(100);
        s.rd = 100;
        s.dma(RING as u32 + 40);
        let (wr_i, rd_i) = (s.written as usize % RING, s.rd as usize % RING);
        let fill = wr_i.wrapping_sub(rd_i) % RING;
        assert_eq!(fill, 40, "a lap and 40 words behind looks like 40");
        // the first of those 40 "new" words is a lap newer than the reader's position
        assert_ne!(s.ring[rd_i], s.rd);
        // the plan sees it and skips to fresh words
        let r = plan(extend(s.wr_seen, wr_i, RING), s.rd, 64, RING, SHED_ABOVE, SHED_TO);
        assert!(r.lapped);
        assert_eq!(r.skipped, (RING + 40 - SHED_TO) as u32);
        assert_eq!(s.ring[r.start as usize % RING], r.start);
    }
}
