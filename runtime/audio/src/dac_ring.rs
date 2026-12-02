// SPDX-License-Identifier: AGPL-3.0-or-later
//! A DAC feed's block ring, fed to the output a frame at a time by an interrupt that tops a
//! FIFO up (the Teensy pack's SAI1, `profiles/teensy41_audio_app/src/sai_out.rs`), with the
//! Pico pack's `board::audio::I2sOut` protocol:
//!
//! - each block is two parts, a head and a [`TAIL_FRAMES`] tail; a block is taken (written)
//!   once only the playing block's tail is left ([`DacRing::full`]);
//! - the DAC trim's start step leaves frames out of the next heads ([`DacRing::take_drop`]);
//! - a block written in part (D49 streaming) gets its later groups while it plays, and a
//!   group is on time if the feed has not reached its first word; a late one keeps the fill
//!   whole ([`DacRing::write_groups`]).
//!
//! No hardware here: the interrupt calls [`DacRing::next_frame`] for each frame it puts in its
//! FIFO, the sink side calls the rest, so a host test can run both against a simulated clock.

use core::sync::atomic::{AtomicU32, Ordering::*};
use osrf_audio::{MixBlock, GROUPS_PER_BLOCK};
use osrf_codec::GROUP;

/// One block: 16 frames of two 32-bit words.
pub const WORDS: usize = GROUPS_PER_BLOCK * GROUP * 2;
/// Blocks in the ring: the one playing and the one taken while its tail plays.
const SLOTS: usize = 2;
/// The tail a block is taken during (frames): the Pico's default (`OSRF_PACK_DAC_TAIL`).
pub const TAIL_FRAMES: usize = 8;
const TAIL_WORDS: usize = TAIL_FRAMES * 2;
const HEAD_WORDS: usize = WORDS - TAIL_WORDS;
/// Parts written but not played at which the ring is full: the playing block's tail.
const FULL_PARTS: u32 = 2;
/// The most frames one block's head leaves out: two of its frames always play.
pub const MAX_DROP_FRAMES: u32 = (HEAD_WORDS / 2 - 2) as u32;

struct Buf(core::cell::UnsafeCell<[[u32; WORDS]; SLOTS]>);
// SAFETY: slot `filled / 2 % SLOTS` is written by the sink side before `filled` advances (or,
// a streamed block's later groups, only those the feed has not reached, decided and written
// in one critical section by `write_groups`), read by the feed, free once `done` passes it.
unsafe impl Sync for Buf {}

pub struct DacRing {
    buf: Buf,
    slot_drop: [AtomicU32; SLOTS],
    /// Parts (two a block) written, and fed out (all their words gone to the output).
    filled: AtomicU32,
    done: AtomicU32,
    /// The feed's place: the part it is feeding (= parts started), the next word of it in its
    /// block's buffer, and that part's end word (0: none being fed).
    cur: AtomicU32,
    pos: AtomicU32,
    end: AtomicU32,
    /// When (us) a block's head was last fed out: the next block starts its tail later.
    head_done_at: AtomicU32,
    /// Bench: blocks fed out, and frames of silence fed for want of a block.
    pub blocks: AtomicU32,
    pub empty_frames: AtomicU32,
}

/// A block written in part: its first part's number and when (us) its first frame is due.
#[derive(Clone, Copy, Debug)]
pub struct Part {
    filled: u32,
    start: u64,
}

impl Default for DacRing {
    fn default() -> Self {
        Self::new()
    }
}

impl DacRing {
    pub const fn new() -> Self {
        DacRing {
            buf: Buf(core::cell::UnsafeCell::new([[0; WORDS]; SLOTS])),
            slot_drop: [const { AtomicU32::new(0) }; SLOTS],
            filled: AtomicU32::new(0),
            done: AtomicU32::new(0),
            cur: AtomicU32::new(0),
            pos: AtomicU32::new(0),
            end: AtomicU32::new(0),
            head_done_at: AtomicU32::new(0),
            blocks: AtomicU32::new(0),
            empty_frames: AtomicU32::new(0),
        }
    }

    /// Parts fed out so far (the output's progress; for the sink's stall counts).
    pub fn done(&self) -> u32 {
        self.done.load(Relaxed)
    }

    /// Start part `p` if it is written: its slot's words from the head's drop or the tail.
    fn start_part(&self, p: u32) -> bool {
        if self.filled.load(Acquire).wrapping_sub(p) as i32 <= 0 {
            return false;
        }
        let slot = (p / 2) as usize % SLOTS;
        let (from, to) = if p % 2 == 0 {
            (2 * self.slot_drop[slot].load(Relaxed) as usize, HEAD_WORDS)
        } else {
            (HEAD_WORDS, WORDS)
        };
        self.pos.store(from as u32, Relaxed);
        self.end.store(to as u32, Relaxed);
        true
    }

    /// The feed (the output's interrupt): the next frame's (left, right) words, silence when no
    /// block is written; and whether a part finished with it (wake the sink side).  `now_us`
    /// stamps a head's end.
    pub fn next_frame(&self, now_us: u32) -> ((u32, u32), bool) {
        let cur = self.cur.load(Relaxed);
        if self.end.load(Relaxed) == 0 && !self.start_part(cur) {
            self.empty_frames.fetch_add(1, Relaxed);
            return ((0, 0), false);
        }
        let (pos, end) = (self.pos.load(Relaxed) as usize, self.end.load(Relaxed));
        let slot = (cur / 2) as usize % SLOTS;
        // SAFETY: part `cur` was written (`filled` passed it) and is not freed before `done` is
        let words = unsafe {
            let b = &(*self.buf.0.get())[slot];
            (core::ptr::read_volatile(&b[pos]), core::ptr::read_volatile(&b[pos + 1]))
        };
        let pos = pos as u32 + 2;
        self.pos.store(pos, Relaxed);
        if pos < end {
            return (words, false);
        }
        // the part is all out: the Pico's DMA completion
        if cur % 2 == 0 {
            self.head_done_at.store(now_us, Relaxed);
        } else {
            self.blocks.fetch_add(1, Relaxed);
        }
        self.end.store(0, Relaxed);
        self.cur.store(cur.wrapping_add(1), Relaxed);
        self.done.store(cur.wrapping_add(1), Release);
        (words, true)
    }

    /// Whether the ring is full: more than the playing block's tail is left to feed.
    pub fn full(&self) -> bool {
        self.filled.load(Relaxed).wrapping_sub(self.done.load(Acquire)) >= FULL_PARTS
    }

    /// Up to a block's worth of `drop` (frames still to leave out) for `slot`.
    fn take_drop(&self, slot: usize, drop: &AtomicU32) {
        let d = drop.load(Relaxed).min(MAX_DROP_FRAMES);
        if d > 0 {
            drop.fetch_sub(d, Relaxed);
        }
        self.slot_drop[slot].store(d, Relaxed);
    }

    /// A whole block into the next slot (the ring must not be [`full`](Self::full)); its head
    /// leaves out up to a block's worth of `drop`.
    pub fn write_block(&self, block: &MixBlock, drop: &AtomicU32) {
        let filled = self.filled.load(Relaxed);
        let slot = (filled / 2) as usize % SLOTS;
        // SAFETY: this slot is free (`done` passed it; the caller checked `full`) and only the
        // sink side writes the ring
        let buf = unsafe { &mut (*self.buf.0.get())[slot] };
        put_groups(buf, block, 0, GROUPS_PER_BLOCK);
        self.take_drop(slot, drop);
        self.filled.store(filled.wrapping_add(2), Release);
    }

    /// Groups `0..ready` of a block now, the last of them repeated where the rest go until
    /// [`write_groups`](Self::write_groups) brings them.  The block plays from the end of the
    /// tail before it: [`TAIL_FRAMES`] after that block's head was fed out, not after this
    /// write (the Pico's reasoning, 2026-10-02).
    pub fn write_block_part(&self, block: &MixBlock, ready: usize, drop: &AtomicU32, now_us: u64) -> Part {
        let filled = self.filled.load(Relaxed);
        let slot = (filled / 2) as usize % SLOTS;
        // SAFETY: as in `write_block`
        let buf = unsafe { &mut (*self.buf.0.get())[slot] };
        let ready = ready.clamp(1, GROUPS_PER_BLOCK);
        put_groups(buf, block, 0, ready);
        let mut fill = MixBlock::SILENCE;
        for g in ready..GROUPS_PER_BLOCK {
            fill.left[g] = block.left[ready - 1];
            fill.right[g] = block.right[ready - 1];
        }
        put_groups(buf, &fill, ready, GROUPS_PER_BLOCK);
        self.take_drop(slot, drop);
        let since_head = (now_us as u32).wrapping_sub(self.head_done_at.load(Relaxed)) as u64;
        let since_head = if since_head <= 1_000_000 / 3000 { since_head } else { 0 };
        let start = now_us - since_head + (TAIL_FRAMES as u64 * 1_000_000 / 48_000);
        self.filled.store(filled.wrapping_add(2), Release);
        Part { filled, start }
    }

    /// Where the feed is in the block whose first part is `first`: words of it already fed
    /// (its whole length once both parts are done), and whether it has started.
    fn read_position(&self, first: u32) -> (u32, bool) {
        let (cur, pos, end, done) = critical_section::with(|_| {
            (self.cur.load(Relaxed), self.pos.load(Relaxed), self.end.load(Relaxed), self.done.load(Acquire))
        });
        let parts_done = done.wrapping_sub(first) as i32;
        if parts_done >= 2 {
            (WORDS as u32, true)
        } else if cur == first.wrapping_add(1) {
            (if end != 0 { pos } else { HEAD_WORDS as u32 }, true)
        } else if cur == first && end != 0 {
            (pos, true)
        } else {
            (0, false)
        }
    }

    /// Groups `from..to` of the block `part` was written for: `None` once both its parts are
    /// fed (the slot may hold the next block), else whether group `from` was in before the
    /// feed reached it and the margin (us; negative: late).  `ahead_frames` is how far the
    /// feed runs ahead of the output (its FIFO), for a block that has not started.
    ///
    /// Decided a group at a time, at group boundaries: a group goes in only if the feed has
    /// not reached its first word.  One the feed has reached (late) keeps the fill it is
    /// playing to its end: written over, the rest of it switched from the fill to the real
    /// data mid-group, a step in the waveform.  The look and the writes are one critical
    /// section (at most 32 words), so the feed cannot move between them.
    pub fn write_groups(&self, part: Part, block: &MixBlock, from: usize, to: usize, ahead_frames: u32, now_us: u64) -> Option<(bool, i32)> {
        let to = to.min(GROUPS_PER_BLOCK);
        let slot = (part.filled / 2) as usize % SLOTS;
        let (read_words, started) = critical_section::with(|_| {
            if self.done.load(Acquire).wrapping_sub(part.filled) as i32 >= 2 {
                return None;
            }
            // where the feed is: the groups from the first whose first word it has not read
            let (read_words, started) = self.read_position(part.filled);
            let first = (from..to).find(|&g| read_words <= (g * GROUP * 2) as u32).unwrap_or(to);
            // SAFETY: the slot is this block's until `done` passes both its parts (checked
            // above, and the feed is held off until the writes are done)
            let buf = unsafe { &mut (*self.buf.0.get())[slot] };
            put_groups(buf, block, first, to);
            Some((read_words, started))
        })?;
        let from_word = (from * GROUP * 2) as u32;
        let on_time = read_words <= from_word;
        let drop = self.slot_drop[slot].load(Relaxed);
        let margin = if started {
            (from_word as i64 - read_words as i64) / 2 * 1_000_000 / 48_000
        } else {
            let at_frames = ((from * GROUP) as i64 - drop as i64 - ahead_frames as i64).max(0) as u64;
            (part.start + at_frames * 1_000_000 / 48_000) as i64 - now_us as i64
        };
        Some((on_time, margin.clamp(-100_000, 100_000) as i32))
    }
}

/// Groups `from..to` of `block` into a ring slot as 24-bit-in-32 words.
fn put_groups(buf: &mut [u32; WORDS], block: &MixBlock, from: usize, to: usize) {
    for g in from..to {
        for i in 0..GROUP {
            let f = g * GROUP + i;
            buf[2 * f] = (block.left[g][i].clamp(-(1 << 23), (1 << 23) - 1) as u32) << 8;
            buf[2 * f + 1] = (block.right[g][i].clamp(-(1 << 23), (1 << 23) - 1) as u32) << 8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames are numbered on the left channel (sample = frame number), so the output says
    /// exactly which frames played, in what order.  The right channel carries the block.
    fn numbered(block: u32) -> MixBlock {
        let mut b = MixBlock::SILENCE;
        for g in 0..GROUPS_PER_BLOCK {
            for i in 0..GROUP {
                b.left[g][i] = (block * 16 + (g * GROUP + i) as u32) as i32 + 1;
                b.right[g][i] = block as i32 + 1;
            }
        }
        b
    }
    fn sample(w: u32) -> i32 {
        (w as i32) >> 8
    }

    /// Whole blocks, written whenever there is room: every frame of every block plays once,
    /// in order, with no silence after the first block.
    #[test]
    fn whole_blocks_play_every_frame_in_order() {
        let r = DacRing::new();
        let drop = AtomicU32::new(0);
        let mut next_block = 0u32;
        let mut out = std::vec::Vec::new();
        for t in 0..16 * 200u32 {
            while !r.full() {
                r.write_block(&numbered(next_block), &drop);
                next_block += 1;
            }
            let ((l, _), _) = r.next_frame(t * 21);
            out.push(sample(l));
        }
        for (k, v) in out.iter().enumerate() {
            assert_eq!(*v, k as i32 + 1, "frame {k}");
        }
        assert_eq!(r.empty_frames.load(Relaxed), 0);
        // the ring never held more than the playing block and one more
        assert!(r.filled.load(Relaxed).wrapping_sub(r.done.load(Relaxed)) <= 4);
    }

    /// A block is taken (room is there) only once the playing block's tail is left: the
    /// tail's [`TAIL_FRAMES`] frames are the take-to-start wait.
    #[test]
    fn a_block_is_taken_when_only_the_tail_is_left() {
        let r = DacRing::new();
        let drop = AtomicU32::new(0);
        r.write_block(&numbered(0), &drop);
        r.write_block(&numbered(1), &drop);
        assert!(r.full());
        let mut frames = 0;
        while r.full() {
            r.next_frame(0);
            frames += 1;
        }
        // block 0 is all out after 16 frames; room comes when block 1's head is out
        assert_eq!(frames, 16 + 16 - TAIL_FRAMES);
    }

    /// The start step: frames left out of the next heads, at most `MAX_DROP_FRAMES` a block,
    /// the rest carried to the blocks after; the tail always plays.
    #[test]
    fn drop_frames_leave_frames_out_of_the_heads() {
        let r = DacRing::new();
        let drop = AtomicU32::new(MAX_DROP_FRAMES + 3);
        let mut next_block = 0u32;
        let mut out = std::vec::Vec::new();
        for _ in 0..16 * 4 {
            while !r.full() && next_block < 4 {
                r.write_block(&numbered(next_block), &drop);
                next_block += 1;
            }
            let ((l, _), _) = r.next_frame(0);
            out.push(sample(l));
        }
        assert_eq!(drop.load(Relaxed), 0);
        let played = |b: u32| out.iter().filter(|&&v| v > 0 && ((v - 1) as u32) / 16 == b).count();
        assert_eq!(played(0), 16 - MAX_DROP_FRAMES as usize);
        assert_eq!(played(1), 16 - 3);
        assert_eq!(played(2), 16);
        // block 0 starts at its first kept frame and its tail plays whole
        assert_eq!(out[0], MAX_DROP_FRAMES as i32 + 1);
        assert!(out.contains(&16));
    }

    /// No block written: the feed plays silence and says so, then the next block starts at
    /// once and plays whole.
    #[test]
    fn an_empty_ring_feeds_silence_then_resumes() {
        let r = DacRing::new();
        let drop = AtomicU32::new(0);
        for _ in 0..5 {
            assert_eq!(r.next_frame(0).0, (0, 0));
        }
        assert_eq!(r.empty_frames.load(Relaxed), 5);
        r.write_block(&numbered(7), &drop);
        let first = sample(r.next_frame(0).0 .0);
        assert_eq!(first, 7 * 16 + 1);
    }

    /// Streaming (D49): a block written with one group, the rest written group by group as
    /// the feed goes.  Groups in before the feed reaches them play and are on time with a
    /// positive margin; a group written after the feed passed its first word is late, with
    /// a negative margin, and the repeated last group played in its place.
    #[test]
    fn streamed_groups_on_time_and_late() {
        let r = DacRing::new();
        let drop = AtomicU32::new(0);
        // block 0 whole, so block 1 is the one fed while its groups arrive
        r.write_block(&numbered(0), &drop);
        let b1 = numbered(1);
        let part = r.write_block_part(&b1, 1, &drop, 0);
        // feed block 0 and four frames of block 1 (its group 0)
        let mut out = std::vec::Vec::new();
        for _ in 0..16 + GROUP {
            out.push(sample(r.next_frame(0).0 .0));
        }
        // group 1 now: the feed is at its first word -- not yet read, so on time, margin 0
        let (on, m) = r.write_groups(part, &b1, 1, 2, 0, 0).unwrap();
        assert!(on && m == 0, "{on} {m}");
        // feed group 1 and one frame of group 2, then write groups 2..4: group 2 is late
        for _ in 0..GROUP + 1 {
            out.push(sample(r.next_frame(0).0 .0));
        }
        let (on, m) = r.write_groups(part, &b1, 2, 4, 0, 0).unwrap();
        assert!(!on && m < 0, "{on} {m}");
        for _ in 0..16 {
            out.push(sample(r.next_frame(0).0 .0));
        }
        // block 1's frames: groups 0 and 1 as written; group 2, which the feed had started
        // when its data came, the fill (group 0 repeated) to its end, not switched to the real
        // data mid-group (a waveform step); group 3, not reached then, as written
        let b1_frames: std::vec::Vec<i32> = out[16..32].to_vec();
        let f = |k: i32| 16 + k + 1;
        assert_eq!(&b1_frames[0..8], &[f(0), f(1), f(2), f(3), f(4), f(5), f(6), f(7)]);
        assert_eq!(&b1_frames[8..12], &[f(0), f(1), f(2), f(3)], "the late group plays the fill whole");
        assert_eq!(&b1_frames[12..16], &[f(12), f(13), f(14), f(15)]);
        // both parts fed: the slot is no longer this block's
        assert!(r.write_groups(part, &b1, 3, 4, 0, 0).is_none());
    }

    /// Randomised: blocks written with their first group as soon as there is room, the other
    /// groups at random delays after, the feed a frame per step.  Whatever `write_groups`
    /// says is what played: an on-time group played whole, a late group's first frame played
    /// the fill (the block's group 0 repeated), and every block's frames came out in order.
    #[test]
    fn streamed_verdicts_match_what_played() {
        let r = DacRing::new();
        let drop = AtomicU32::new(0);
        let mut seed = 0x2545_f491u32;
        let mut rnd = |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        // (block, part, the groups still to write with the step each is due)
        let mut pending: std::vec::Vec<(u32, Part, [u32; GROUPS_PER_BLOCK])> = std::vec::Vec::new();
        let mut verdicts = std::vec::Vec::new(); // (block, group, on time)
        let mut out = std::vec::Vec::new();
        let mut next_block = 0u32;
        for step in 0..16 * 3000u32 {
            if !r.full() {
                let b = numbered(next_block);
                let part = r.write_block_part(&b, 1, &drop, step as u64 * 21);
                // groups 1..4 due 0..33 frames from now, in order (a group plays 8 + 4 g
                // frames after the write)
                let mut due = [0u32; GROUPS_PER_BLOCK];
                let mut t = step;
                for g in 1..GROUPS_PER_BLOCK {
                    t += rnd(12);
                    due[g] = t;
                }
                pending.push((next_block, part, due));
                next_block += 1;
            }
            for (blk, part, due) in pending.iter_mut() {
                for g in 1..GROUPS_PER_BLOCK {
                    if due[g] != 0 && due[g] <= step {
                        if let Some((on, m)) = r.write_groups(*part, &numbered(*blk), g, g + 1, 0, step as u64 * 21) {
                            assert_eq!(on, m >= 0, "the margin's sign is the verdict");
                            verdicts.push((*blk, g, on));
                        }
                        due[g] = 0;
                    }
                }
            }
            pending.retain(|p| p.2.iter().any(|&d| d != 0));
            out.push(sample(r.next_frame(step * 21).0 .0));
        }
        // where each block's frames landed in the output
        let mut at = std::collections::HashMap::new();
        for (k, &v) in out.iter().enumerate() {
            if v > 0 {
                at.entry(((v - 1) / 16) as u32).or_insert(k);
            }
        }
        let (mut on, mut late) = (0, 0);
        for &(blk, g, ontime) in &verdicts {
            let Some(&start) = at.get(&blk) else { continue };
            let first = out[start + g * GROUP];
            let real = (blk * 16 + (g * GROUP) as u32) as i32 + 1;
            let fill = (blk * 16) as i32 + 1;
            if ontime {
                on += 1;
                for i in 0..GROUP {
                    assert_eq!(out[start + g * GROUP + i], real + i as i32, "block {blk} group {g} on time");
                }
            } else {
                late += 1;
                assert_eq!(first, fill, "block {blk} group {g} late: its first frame is the fill");
            }
        }
        // no group of any block switched source part-way: each played its own four frames or
        // the fill's four (group 0 repeated), never a fill frame followed by real ones
        let mut seen = std::collections::HashSet::new();
        for (&blk, &start) in &at {
            if !seen.insert(blk) || start + 16 > out.len() {
                continue;
            }
            for g in 1..GROUPS_PER_BLOCK {
                let got: std::vec::Vec<i32> = out[start + g * GROUP..start + (g + 1) * GROUP].to_vec();
                let real: std::vec::Vec<i32> = (0..GROUP).map(|i| (blk * 16 + (g * GROUP + i) as u32) as i32 + 1).collect();
                let fill: std::vec::Vec<i32> = (0..GROUP).map(|i| (blk * 16 + i as u32) as i32 + 1).collect();
                assert!(got == real || got == fill, "block {blk} group {g} spliced: {got:?}");
            }
        }
        // both kinds happened, and most were on time
        assert!(late > 100 && on > 3 * late, "on time {on}, late {late}");
    }

    /// A streamed block not yet started: the margin comes from its due time, the tail after
    /// the head before it, less the feed's lead.
    #[test]
    fn margin_before_the_block_starts() {
        let r = DacRing::new();
        let drop = AtomicU32::new(0);
        r.write_block(&numbered(0), &drop);
        // feed block 0's head; its end is stamped at t = 1000 us
        for _ in 0..16 - TAIL_FRAMES - 1 {
            r.next_frame(0);
        }
        assert!(r.next_frame(1000).1);
        let b1 = numbered(1);
        // written 50 us after the head was out: due at 1000 + 8 frames (166 us)
        let part = r.write_block_part(&b1, 1, &drop, 1050);
        // group 1 at 1100 us, the feed 6 frames ahead: due 1000 + 166 + (4 - 6 -> 0) frames
        let (on, m) = r.write_groups(part, &b1, 1, 2, 6, 1100).unwrap();
        assert!(on);
        assert_eq!(m, (1000 + 166) - 1100);
    }
}
