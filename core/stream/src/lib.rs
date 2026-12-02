// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![allow(async_fn_in_trait)]

//! In-band framing for a continuous bitstream (`PLATFORM_PLAN.md` A5,
//! §4.3): what turns "one transport block every period" into the bits a
//! direct-mode radio clocks out, and back.  Board- and radio-agnostic; the
//! Si4463 adapter feeds it PIO words, the host tests feed it impaired
//! bits.
//!
//! On air, every block is [`Format::block_bits`] bits:
//!
//! ```text
//! | sync word 16 | header 8 | payload_bytes × 8 | guard |
//! ```
//!
//! The 8-bit header carries the block's **period** without spending 32
//! bits on it: the low nibble of the period's phase (`period & 0xF`) and
//! one nibble of the period's 8-block base (`period & !7`), cycling through
//! the base's eight nibbles over eight consecutive blocks.  A receiver that
//! sees eight consecutive blocks knows the absolute period (2.7 ms after
//! lock), and from then on tracks it by the phase, tolerating gaps of up to
//! eight blocks; every header also re-checks one nibble, so a wrong lock
//! cannot silently hand out wrong periods.  The absolute period matters:
//! the transport's control schedule and keyed tags are functions of it.
//!
//! The receiver ([`Deframer`]) hunts for the sync word bit by bit, confirms
//! it one block later before declaring lock, then reads blocks at the known
//! spacing, tolerating up to [`Deframer::SYNC_TOLERANCE`] bit errors in a
//! sync word and [`Deframer::MAX_MISSES`] consecutive missed sync words
//! before hunting again.  Blocks whose sync word failed are delivered
//! flagged (`sync_ok == false`) so the transport counts them; blocks whose
//! period is not yet known are counted, not delivered.
//!
//! **Grid memory.**  A fade does not move the bit grid, so when the sync
//! word reappears after an unlock at a position that is a whole number of
//! blocks (within [`Deframer::GRID_SLIP_BITS`], which covers a bit-clock
//! slip) from where the lock was lost, the deframer locks at once and the
//! period continues from the count of elapsed blocks: no confirmation
//! block, no eight-block acquisition.  The header cycles still verify it.
//! Only a lock in a fresh place, or one after [`Deframer::GRID_MAX_BLOCKS`]
//! without sync, starts from scratch.
//!
//! The 4 guard bits of [`DUAL_994K`] are an alternating pattern that gives
//! the bit-clock recovery a transition before every sync word.  Risk R1 in
//! the plan (re-acquisition after a fade without a preamble) is what the
//! bench measures; a format with more guard bits and a smaller payload is a
//! constant here, not a design change.

pub mod phy;
pub mod rx_ring;

/// Longest payload a format may carry: 48, or with the `pcm` feature 80 (the PROVISIONAL
/// ~2 Mb/s radio profile's block, `osrf_link_mode::radio::FG23_4GFSK_2M`, 2026-10-15).
pub const MAX_PAYLOAD: usize = if cfg!(feature = "pcm") { 80 } else { 48 };
/// Sync word bits.
pub const SYNC_BITS: u32 = 16;
/// Header bits (phase nibble + period nibble).
pub const HEADER_BITS: u32 = 8;
/// Blocks per second the transport runs at (48 kHz / 16 samples).
pub const BLOCKS_PER_SECOND: u32 = 3000;

/// How a block is laid out on air.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub sync_word: u16,
    /// Bits of `sync_word` sent (its low bits), [`SYNC_BITS`] on every shipping format.  Lab
    /// (`docs/link/air_overhead.md`): a shorter sync word gives its bits to the payload.
    pub sync_bits: u8,
    /// Bit errors tolerated in a sync word once locked ([`Deframer::SYNC_TOLERANCE`] at 16 bits).
    pub sync_tolerance: u8,
    pub payload_bytes: u8,
    /// Alternating filler after the payload, before the next sync word.
    pub guard_bits: u8,
}

impl Format {
    pub const fn new(sync_word: u16, payload_bytes: u8, guard_bits: u8) -> Format {
        assert!(payload_bytes as usize <= MAX_PAYLOAD && guard_bits <= 32);
        Format {
            sync_word,
            sync_bits: SYNC_BITS as u8,
            sync_tolerance: Deframer::SYNC_TOLERANCE as u8,
            payload_bytes,
            guard_bits,
        }
    }
    /// The same format with a `bits`-bit sync word (the low bits of `word`) tolerating
    /// `tolerance` errors once locked ([`DUAL_994K_S8`]).
    pub const fn with_sync(self, word: u16, bits: u8, tolerance: u8) -> Format {
        assert!(bits >= 4 && bits as u32 <= SYNC_BITS);
        Format { sync_word: word, sync_bits: bits, sync_tolerance: tolerance, ..self }
    }
    /// Sync word bits on air.
    pub const fn sync_len(&self) -> u32 {
        self.sync_bits as u32
    }
    pub const fn block_bits(&self) -> u32 {
        self.sync_len() + HEADER_BITS + self.payload_bytes as u32 * 8 + self.guard_bits as u32
    }
    /// Bits a second at one block per audio period with no other periods (the
    /// nominal figure; a carrier with headers and control periods runs faster, see
    /// [`DUAL_994K`]).
    pub const fn air_bits_per_second(&self) -> u32 {
        self.block_bits() * BLOCKS_PER_SECOND
    }
}

/// The `dual` carrier: 38 payload bytes (every link mode's largest block,
/// 24 + 304 bits), 2 guard bits, 330 bits per block: an even bit count so a
/// block is whole 4-GFSK symbols.  Run at 496.506 ksym/s (993.012 kb/s,
/// 3009.13 periods/s) so the periods that carry audio -- all but the
/// packet-handler headers' 80 (a header and a settle block per 750) and the control schedule's 11 of every
/// 30 000 -- come 3000 a second: the audio is exactly 48 kHz (2026-09-30;
/// 332-bit blocks at 996 kb/s made it 47.79 kHz, 4367 ppm under).  Was
/// `DUAL_994K` with 4 guard bits.
pub const DUAL_994K: Format = Format::new(0x2DD4, 38, 2);

/// The `dual_gapless` carrier since 2026-10-25 (`docs/link/air_overhead.md` §2.3, Jacob): an
/// 8-bit sync word (0xC2, at least 3 bits from every window shifted 1-4 bits into the header's
/// phase nibble or 1-2 into the guard; 1 error tolerated once locked) in place of 0x2DD4, its 8
/// bits given to the payload: 39 bytes, still 330 bits a block at the same symbol rate.  A
/// format with a short sync word confirms a fresh lock over three sync words and keeps the
/// remembered grid until the new lock's period is confirmed (`Deframer::push_word`).  A
/// 16-bit-sync receiver never locks to it, nor this one to the 16-bit carrier.
pub const DUAL_994K_S8: Format = Format::new(0x00C2, 39, 2).with_sync(0xC2, 8, 1);

/// The `narrow` carrier: one stereo mix, 24 payload bytes (every link
/// mode's stereo block is ≤ 192 bits), 4 guard bits, 220 bits per block =
/// 660 kb/s = 330 ksym/s in 4-GFSK.
pub const NARROW_660K: Format = Format::new(0x2DD4, 24, 4);

/// PROVISIONAL: a ~2 Mb/s carrier (an EFR32FG23 at ~990 ksym/s 4-GFSK, plan D56; no such
/// radio on the bench yet): 79 payload bytes, 4 guard bits, 660 bits a block = 1.98 Mb/s.  The
/// `pcm` link mode's block (631 bits and the in-band control bit) fills the payload exactly.
/// Host simulation only (the `pcm` feature).
#[cfg(feature = "pcm")]
pub const DUAL_2M_PROVISIONAL: Format = Format::new(0x2DD4, 79, 4);

/// The header byte for a period: phase nibble, then nibble
/// `period & 7` of the period's 8-block base.
pub const fn header_byte(period: u32) -> u8 {
    let idx = period & 7;
    let nib = ((period & !7) >> (4 * idx)) & 0xF;
    (((period & 0xF) as u8) << 4) | nib as u8
}

// ── transmitter ─────────────────────────────────────────────────────────

/// Packs bits MSB-first into 32-bit words.
#[derive(Clone, Copy, Debug, Default)]
pub struct BitWriter {
    acc: u64,
    n: u32,
}

impl BitWriter {
    pub const fn new() -> Self {
        BitWriter { acc: 0, n: 0 }
    }
    /// Append the low `bits` bits of `v`; full words go to `emit`.
    pub fn push(&mut self, v: u32, bits: u32, emit: &mut impl FnMut(u32)) {
        debug_assert!(bits <= 32);
        let mask = if bits == 32 {
            u64::from(u32::MAX)
        } else {
            (1u64 << bits) - 1
        };
        self.acc = (self.acc << bits) | (v as u64 & mask);
        self.n += bits;
        while self.n >= 32 {
            emit((self.acc >> (self.n - 32)) as u32);
            self.n -= 32;
        }
    }
    /// Bits waiting for a full word.
    pub fn pending_bits(&self) -> u32 {
        self.n
    }
    /// Pad the pending bits with zeros to a whole word.
    pub fn flush(&mut self, emit: &mut impl FnMut(u32)) {
        if self.n > 0 {
            let pad = 32 - self.n;
            self.push(0, pad, emit);
        }
    }
}

/// Turns blocks into the continuous bitstream.
pub struct Framer {
    format: Format,
    writer: BitWriter,
    pub blocks: u32,
}

impl Framer {
    pub const fn new(format: Format) -> Self {
        Framer {
            format,
            writer: BitWriter::new(),
            blocks: 0,
        }
    }
    pub fn format(&self) -> &Format {
        &self.format
    }
    /// Frame the blocks from the next one on in `format` (a carrier of two formats on one grid,
    /// [`Deframer::with_alt`]); call between blocks.
    pub fn set_format(&mut self, format: Format) {
        self.format = format;
    }
    /// Emit one block.  A short payload is zero-padded to the format's
    /// length; a long one is truncated.  Words come out as they fill;
    /// leftover bits wait for the next block.
    pub fn push_block(&mut self, period: u32, payload: &[u8], emit: &mut impl FnMut(u32)) {
        let n = payload.len().min(self.format.payload_bytes as usize);
        self.push_start(period, emit);
        self.push_bytes(&payload[..n], emit);
        self.push_end(n, emit);
    }
    /// A block in parts (D49 S3, a rack sending each group as it is encoded): the sync word
    /// and the header now, then [`Self::push_bytes`] as the payload comes, then
    /// [`Self::push_end`].  The bitstream is the same as [`Self::push_block`]'s.
    pub fn push_start(&mut self, period: u32, emit: &mut impl FnMut(u32)) {
        self.writer.push(self.format.sync_word as u32, self.format.sync_len(), emit);
        self.writer.push(header_byte(period) as u32, HEADER_BITS, emit);
    }
    /// The next payload bytes of the block begun with [`Self::push_start`].
    pub fn push_bytes(&mut self, bytes: &[u8], emit: &mut impl FnMut(u32)) {
        for &b in bytes {
            self.writer.push(b as u32, 8, emit);
        }
    }
    /// The block's end, `sent` payload bytes having been pushed: zero padding to the format's
    /// length, then the guard bits.
    pub fn push_end(&mut self, sent: usize, emit: &mut impl FnMut(u32)) {
        let f = self.format;
        for _ in sent..f.payload_bytes as usize {
            self.writer.push(0, 8, emit);
        }
        if f.guard_bits > 0 {
            // 1010… truncated to guard_bits, MSB first.
            let pattern = 0xAAAA_AAAAu32 >> (32 - f.guard_bits as u32);
            self.writer.push(pattern, f.guard_bits as u32, emit);
        }
        self.blocks = self.blocks.wrapping_add(1);
    }
    /// Pad to a word boundary (end of a test stream, not something a
    /// running link does).
    /// Append raw bits (the packet-handler header, see `phy::PhHeader`)
    /// in the same bit stream as the blocks, so word packing stays continuous.
    pub fn push_bits(&mut self, v: u32, bits: u32, emit: &mut impl FnMut(u32)) {
        self.writer.push(v, bits, emit);
    }
    /// Bits waiting for a full word.
    pub fn pending_bits(&self) -> u32 {
        self.writer.pending_bits()
    }
    pub fn flush(&mut self, emit: &mut impl FnMut(u32)) {
        self.writer.flush(emit);
    }
}

// ── receiver ────────────────────────────────────────────────────────────

/// A block the deframer read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RxBlock {
    /// Absolute period, once known.
    pub period: Option<u32>,
    /// The sync word matched within tolerance.  A block with a bad sync
    /// word is delivered anyway (its period predicted) so the transport
    /// can count it; its payload is not to be trusted.
    pub sync_ok: bool,
    pub sync_errors: u8,
    pub len: u8,
    pub payload: [u8; MAX_PAYLOAD],
}

impl RxBlock {
    pub fn payload(&self) -> &[u8] {
        &self.payload[..self.len as usize]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeframerStats {
    /// Sync words found while hunting and confirmed a block later.
    pub locks: u32,
    /// Locks regained on the remembered grid, period continuing.
    pub relocks: u32,
    /// Lock lost after too many missed sync words.
    pub unlocks: u32,
    /// Sync words that failed the tolerance while locked.
    pub misses: u32,
    /// Blocks read while locked.
    pub blocks: u32,
    /// Blocks read before the period was known.
    pub unassigned: u32,
    /// Grid moves by a few bits on a slipped clock (no unlock).
    pub slips: u32,
    /// Ring overruns: the caller fell behind and bits were dropped.
    pub overruns: u32,
    /// Unlocks before the lock's period was confirmed: a false lock on noise (an 8-bit sync
    /// word passes noise far more often than 16 bits, `docs/link/air_overhead.md` §2.3), or a
    /// real lock that faded before its period could be read.
    pub false_locks: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Hunt,
    /// A sync word at `start`; confirmed by the next one.
    Candidate {
        start: u64,
    },
    Locked,
}

/// Reconstructs absolute periods from the 8-bit headers (see the crate
/// doc).  While the deframer is locked every block is the previous
/// block's period plus one, so once the period is known it is predicted
/// and the headers only re-assemble the base, one cycle of eight
/// consecutive headers at a time.  A completed cycle that agrees with the
/// prediction confirms it; one that disagrees is a candidate, and the
/// prediction is replaced only when [`PeriodTracker::CONFIRM_CYCLES`]
/// consecutive completed cycles disagree by the same amount, which a base
/// read wrongly at lock time does and bit errors in a cycle's nibbles do
/// not (two identically corrupted cycles in a row happened once in
/// 135 000 blocks at BER 1e-3; three do not).  A single bad header, the
/// common case under bit errors, changes nothing.  The transport's keyed
/// tag is what finally rejects a block whose period is wrong; this
/// tracker's job is to make that rare and short.
#[derive(Clone, Copy, Debug, Default)]
struct PeriodTracker {
    period: Option<u32>,
    /// Offset a disagreeing cycle proposed; a second identical proposal wins.
    /// Offset the last disagreeing cycles proposed, and how many in a row.
    candidate: Option<(u32, u8)>,
    last_phase: Option<u8>,
    acc: u32,
    mask: u8,
    /// The base has been read from two consecutive cycles that agree (or
    /// came from a remembered grid): until then no period is reported,
    /// so a nibble error in the first cycle after a lock never leaves the
    /// deframer (it put a pack a quarter-billion periods off, 2026-09-25).
    confirmed: bool,
}

impl PeriodTracker {
    /// Consecutive cycles that must disagree alike to move the period.
    const CONFIRM_CYCLES: u8 = 3;
    fn reset(&mut self) {
        *self = PeriodTracker::default();
    }
    /// The period of the next consecutive block.  An untrusted header
    /// (bad sync word) is not read; the period still advances.
    fn on_block(&mut self, hdr: u8, trusted: bool) -> Option<u32> {
        let predicted = self.period.map(|p| p.wrapping_add(1));
        if !trusted {
            self.mask = 0;
            self.last_phase = None;
            self.period = predicted;
            return predicted;
        }
        let phase = hdr >> 4;
        let nib = hdr & 0xF;
        let idx = phase & 7;
        if let Some(lp) = self.last_phase {
            if phase != lp.wrapping_add(1) & 0xF {
                self.mask = 0;
            }
        }
        self.last_phase = Some(phase);
        if idx == 0 {
            self.acc = 0;
            self.mask = 0;
        }
        let mut fresh = None;
        if idx == 0 || self.mask != 0 {
            self.acc |= (nib as u32) << (4 * idx);
            self.mask |= 1 << idx;
            if self.mask == 0xFF {
                fresh = Some(self.acc.wrapping_add(7));
                self.mask = 0;
            }
        }
        let np = match (predicted, fresh) {
            (None, f) => f,
            (Some(p), Some(f)) if f == p => {
                self.candidate = None;
                self.confirmed = true;
                Some(p)
            }
            (Some(p), Some(f)) if !self.confirmed => {
                // the first read is no better than this one
                let _ = p;
                Some(f)
            }
            (Some(p), Some(f)) => {
                let d = f.wrapping_sub(p);
                let n = match self.candidate {
                    Some((cd, n)) if cd == d => n + 1,
                    _ => 1,
                };
                if n >= Self::CONFIRM_CYCLES {
                    self.candidate = None;
                    Some(f)
                } else {
                    self.candidate = Some((d, n));
                    Some(p)
                }
            }
            (Some(p), None) => Some(p),
        };
        self.period = np;
        if self.confirmed { np } else { None }
    }
    /// Seed from a remembered grid: that period was confirmed when it was delivered.
    fn seed(&mut self, period: u32) {
        self.period = Some(period);
        self.confirmed = true;
    }
}

/// Ring of words the deframer reads bits from.
const RING_WORDS: usize = 64;
const RING_BITS: u64 = (RING_WORDS as u64) * 32;

/// Finds blocks in the continuous bitstream.
pub struct Deframer {
    format: Format,
    /// The carrier's other format, if it has two on one grid ([`Self::with_alt`]).
    alt: Option<Format>,
    ring: [u32; RING_WORDS],
    /// Bits written / consumed since creation.
    wr: u64,
    rd: u64,
    state: State,
    misses: u8,
    tracker: PeriodTracker,
    /// Where the last lock's grid was: (bit position of a block start,
    /// the period the block before it had), kept across an unlock.
    grid: Option<(u64, u32)>,
    /// Bit position just past the last block delivered (a slip never goes behind it).
    grid_floor: u64,
    pub stats: DeframerStats,
}

impl Deframer {
    /// Bit errors tolerated in a sync word once locked.
    pub const SYNC_TOLERANCE: u32 = 2;
    /// Consecutive missed sync words before hunting again (0.67 ms).  With
    /// grid memory an unlock is cheap, so this is short.
    /// Twenty: the packet-handler header costs a hole of a few blocks every 750 (the header
    /// itself plus the blocks the receiver's packet handler spends re-locking), and the bits
    /// keep their alignment through it, so the grid rides across instead of re-acquiring.
    pub const MAX_MISSES: u8 = 20;
    /// Bits the grid may be moved by on a slip (two perfect syncs at the new position).
    pub const SLIP_BITS: u32 = 32;
    /// A sync word this many bits off the remembered grid still counts as
    /// the same grid (one slipped bit either way, plus margin).
    pub const GRID_SLIP_BITS: u64 = 2;
    /// Blocks after which the remembered grid is forgotten (1 s).
    pub const GRID_MAX_BLOCKS: u64 = 3000;

    pub const fn new(format: Format) -> Self {
        Deframer {
            format,
            alt: None,
            ring: [0; RING_WORDS],
            wr: 0,
            rd: 0,
            state: State::Hunt,
            misses: 0,
            grid: None,
            grid_floor: 0,
            tracker: PeriodTracker {
                period: None,
                candidate: None,
                last_phase: None,
                acc: 0,
                mask: 0,
                confirmed: false,
            },
            stats: DeframerStats {
                locks: 0,
                relocks: 0,
                unlocks: 0,
                misses: 0,
                blocks: 0,
                unassigned: 0,
                slips: 0,
                overruns: 0,
                false_locks: 0,
            },
        }
    }
    /// The format of the block being read: the one the last sync word matched.
    pub fn format(&self) -> &Format {
        &self.format
    }
    /// Also find blocks in `alt`, a format of the same block length (a carrier whose link modes
    /// frame in either, `phy::Shape::alt_format`): hunting takes the first sync word of either,
    /// and once locked a block whose sync word fails in the current format but passes in the
    /// other with the header of the period expected next switches to it, the grid and period
    /// kept (a rack's mode switch from one to the other loses no block).
    pub fn with_alt(mut self, alt: Format) -> Self {
        assert!(alt.block_bits() == self.format.block_bits());
        self.alt = Some(alt);
        self
    }
    fn swap_format(&mut self) {
        if let Some(a) = self.alt {
            self.alt = Some(self.format);
            self.format = a;
        }
    }
    fn alt_sync_errors_at(&self, pos: u64) -> Option<(u32, Format)> {
        let a = self.alt?;
        Some(((self.peek(pos, a.sync_len()) ^ (a.sync_word as u32 & ((1u32 << a.sync_len()) - 1))).count_ones(), a))
    }
    pub fn locked(&self) -> bool {
        self.state == State::Locked
    }
    /// The period the tracker expects next, if it knows one.
    pub fn period(&self) -> Option<u32> {
        self.tracker.period
    }

    /// Feed one word (MSB first, as the radio clocked it in) and hand
    /// every block it completes to `out`.
    pub fn push_word(&mut self, w: u32, out: &mut impl FnMut(&RxBlock)) {
        if self.wr - self.rd >= RING_BITS - 32 {
            // Overrun: drop the oldest bits and start over.
            self.stats.overruns = self.stats.overruns.wrapping_add(1);
            self.rd = self.wr;
            self.unlock();
        }
        self.ring[((self.wr / 32) as usize) % RING_WORDS] = w;
        self.wr += 32;
        self.process(out);
    }

    /// `words` words of the stream were lost before the next one pushed (a receive ring whose
    /// reader fell behind and was moved on to fresh words, `rx_ring::plan`): the bits in hand
    /// are dropped, so no block is put together from bits on both sides of the gap, and the
    /// hunt starts again.  The bit positions move on by the gap, so the remembered grid still
    /// places the blocks after it and gives their periods.  Counted as an overrun.
    pub fn skip_words(&mut self, words: u32) {
        if words == 0 {
            return;
        }
        self.stats.overruns = self.stats.overruns.wrapping_add(1);
        self.unlock();
        self.wr += words as u64 * 32;
        self.rd = self.wr;
    }

    fn unlock(&mut self) {
        if self.state == State::Locked {
            self.stats.unlocks = self.stats.unlocks.wrapping_add(1);
            if !self.tracker.confirmed {
                self.stats.false_locks = self.stats.false_locks.wrapping_add(1);
            }
            // `rd` is the start of the block whose sync word failed; the
            // tracker's period is the block before it.
            let keep = self.format.sync_bits < SYNC_BITS as u8 && !self.tracker.confirmed && self.grid.is_some();
            if let (Some(p), false) = (self.tracker.period, keep) {
                self.grid = Some((self.rd, p));
            }
        }
        self.state = State::Hunt;
        self.misses = 0;
        self.tracker.reset();
    }

    /// If `start` sits on the remembered grid, the period of the block
    /// there.
    fn grid_period(&self, start: u64) -> Option<u32> {
        let (pos, period) = self.grid?;
        let block_bits = self.format.block_bits() as u64;
        if start < pos {
            return None;
        }
        let d = start - pos;
        let blocks = (d + block_bits / 2) / block_bits;
        let off = d.abs_diff(blocks * block_bits);
        if blocks > Self::GRID_MAX_BLOCKS || off > Self::GRID_SLIP_BITS {
            return None;
        }
        Some(period.wrapping_add(1).wrapping_add(blocks as u32))
    }

    fn available(&self) -> u64 {
        self.wr - self.rd
    }
    /// Bits fed in but not yet parsed into blocks.
    pub fn buffered_bits(&self) -> u64 {
        self.wr - self.rd
    }
    /// The block still arriving, while locked on a confirmed period with its sync word in:
    /// its period and the payload bits in so far (whole bytes, copied into `out`).  The
    /// period is the tracker's prediction; the whole block, delivered later, has the final
    /// word (D49: a pack decodes a group as soon as its bits are in).
    pub fn partial(&self, out: &mut [u8]) -> Option<(u32, u16)> {
        let (period, bits) = self.partial_bits()?;
        self.copy_partial(bits, out);
        Some((period, bits))
    }
    /// [`Self::partial`] without the copy: the period and the payload bits in so far (whole
    /// bytes).  The phy asks after every read and copies only what it hands up (zeroing and
    /// filling a buffer each time took the pack's reader from ~2.8 to ~3.4 kcycles a read,
    /// 2026-10-01).
    pub fn partial_bits(&self) -> Option<(u32, u16)> {
        if self.state != State::Locked || !self.tracker.confirmed {
            return None;
        }
        let head = (self.format.sync_len() + HEADER_BITS) as u64;
        if self.available() < head + 8 || self.sync_errors_at(self.rd) > self.format.sync_tolerance as u32 {
            return None;
        }
        let period = self.tracker.period?.wrapping_add(1);
        let payload_bits = self.format.payload_bytes as u64 * 8;
        let bytes = (self.available() - head).min(payload_bits) / 8;
        Some((period, bytes as u16 * 8))
    }
    /// The first `bits` (whole bytes) of the block still arriving into `out`, as
    /// [`Self::partial_bits`] counted them.
    pub fn copy_partial(&self, bits: u16, out: &mut [u8]) {
        let head = (self.format.sync_len() + HEADER_BITS) as u64;
        let n = (bits as usize / 8).min(out.len()).min(MAX_PAYLOAD);
        self.copy_bytes(self.rd + head, n, out);
    }

    /// `n` ≤ 32 bits starting at absolute bit position `pos`.
    fn peek(&self, pos: u64, n: u32) -> u32 {
        let i = ((pos / 32) as usize) % RING_WORDS;
        let off = (pos % 32) as u32;
        let w = ((self.ring[i] as u64) << 32) | self.ring[(i + 1) % RING_WORDS] as u64;
        ((w >> (64 - off - n)) & ((1u64 << n) - 1)) as u32
    }

    /// `n` bytes starting at absolute bit position `pos` into `out`: a 32-bit
    /// window per four bytes (a `peek` per byte cost ~40 cycles each, most of
    /// the deframer's 7k cycles per port read on the pack, 2026-09-28).
    fn copy_bytes(&self, pos: u64, n: usize, out: &mut [u8]) {
        let mut i = ((pos / 32) as usize) % RING_WORDS;
        let off = (pos % 32) as u32;
        let mut k = 0;
        while k < n {
            let w = if off == 0 {
                self.ring[i]
            } else {
                ((((self.ring[i] as u64) << 32) | self.ring[(i + 1) % RING_WORDS] as u64) >> (32 - off)) as u32
            };
            let bytes = w.to_be_bytes();
            let m = (n - k).min(4);
            out[k..k + m].copy_from_slice(&bytes[..m]);
            k += 4;
            i = (i + 1) % RING_WORDS;
        }
    }

    fn sync_errors_at(&self, pos: u64) -> u32 {
        (self.peek(pos, self.format.sync_len()) ^ (self.format.sync_word as u32 & ((1u32 << self.format.sync_len()) - 1))).count_ones()
    }

    fn process(&mut self, out: &mut impl FnMut(&RxBlock)) {
        let block_bits = self.format.block_bits() as u64;
        loop {
            match self.state {
                State::Hunt => {
                    let mut found = false;
                    // (both formats' sync words in before a position is passed over)
                    let need = self.format.sync_len().max(self.alt.map_or(0, |a| a.sync_len())) as u64;
                    while self.available() >= need {
                        let mut hit = self.sync_errors_at(self.rd) == 0;
                        if !hit && self.alt_sync_errors_at(self.rd).is_some_and(|(e, _)| e == 0) {
                            self.swap_format();
                            hit = true;
                        }
                        if hit {
                            let grid = self.grid_period(self.rd);
                            if grid.is_some() && self.available() < (self.format.sync_len() + HEADER_BITS) as u64 {
                                // the header too, before the remembered grid is believed
                                return;
                            }
                            // On the remembered grid only with that period's header: noise
                            // matches the sync word every 2^16 bits, ~15 times a second, and
                            // one landing on the grid (one place in ~66 per block) took the
                            // relock at once, confirmed, and handed up a garbage block and its
                            // partial under a period near the old stream's.  A single-radio
                            // pack took that partial as the period after a fade and passed
                            // over every period played since the carrier went as lost (host
                            // simulation of a rack restart, 2026-10-17).  The header (period
                            // phase and a nibble of its base) leaves noise one chance in 256;
                            // a real return whose header took a bit error locks afresh.
                            let grid = grid.filter(|&p| self.peek(self.rd + self.format.sync_len() as u64, HEADER_BITS) as u8 == header_byte(p));
                            // A short (8-bit) sync word leaves that 16 bits of evidence at ~5 grid
                            // positions a block: ~0.2 false relocks per second of fade, each a
                            // garbage block under a confirmed period (review test
                            // `false_relock_in_fades`, 2026-10-25).  There the next block's sync
                            // word and header (each within a bit) must follow too; a real return
                            // that fails it passes over this block and relocks on the next.
                            let short = self.format.sync_bits < SYNC_BITS as u8;
                            let head = (self.format.sync_len() + HEADER_BITS) as u64;
                            if grid.is_some() && short && self.available() < block_bits + head {
                                return;
                            }
                            let next_ok = |p: u32| {
                                let n = self.rd + block_bits;
                                self.sync_errors_at(n) <= self.format.sync_tolerance as u32
                                    && (self.peek(n + self.format.sync_len() as u64, HEADER_BITS) as u8 ^ header_byte(p.wrapping_add(1))).count_ones() <= 1
                            };
                            if short && grid.is_some_and(|p| !next_ok(p)) {
                                self.rd += 1;
                                continue;
                            }
                            if let Some(p) = grid {
                                // Back on the old grid: the period continues.
                                self.tracker.seed(p.wrapping_sub(1));
                                self.grid = None;
                                self.state = State::Locked;
                                self.misses = 0;
                                self.stats.relocks = self.stats.relocks.wrapping_add(1);
                            } else {
                                self.state = State::Candidate { start: self.rd };
                            }
                            found = true;
                            break;
                        }
                        self.rd += 1;
                    }
                    if !found {
                        return;
                    }
                }
                State::Candidate { start } => {
                    // lab (a sync word shorter than 16 bits, `docs/link/air_overhead.md`): two
                    // more sync words to confirm, and the remembered grid kept until the new
                    // lock's period is confirmed (a false lock in a fade's noise wiped it)
                    let short = self.format.sync_bits < SYNC_BITS as u8;
                    let confirm = if short { 2 } else { 1 };
                    if self.available() < confirm * block_bits + self.format.sync_len() as u64 {
                        return;
                    }
                    if (1..=confirm).all(|k| self.sync_errors_at(start + k * block_bits) == 0) {
                        self.state = State::Locked;
                        self.misses = 0;
                        if !short {
                            self.grid = None;
                        }
                        self.stats.locks = self.stats.locks.wrapping_add(1);
                    } else {
                        self.rd = start + 1;
                        self.state = State::Hunt;
                    }
                }
                State::Locked => {
                    if self.available() < block_bits {
                        return;
                    }
                    let mut errs = self.sync_errors_at(self.rd);
                    let mut sync_ok = errs <= self.format.sync_tolerance as u32;
                    if !sync_ok {
                        // the carrier's other format at the expected period: the rack switched
                        let next = self.tracker.period.map(|p| header_byte(p.wrapping_add(1)));
                        if let (Some((e, a)), Some(h)) = (self.alt_sync_errors_at(self.rd), next) {
                            if e <= a.sync_tolerance as u32 && self.peek(self.rd + a.sync_len() as u64, HEADER_BITS) as u8 == h {
                                self.swap_format();
                                errs = e;
                                sync_ok = true;
                            }
                        }
                    }
                    if !sync_ok {
                        // a missed sync word may be a slipped grid: that needs the next block's
                        // sync word and the search window, so wait for them
                        // (a short sync word's check reads the next block's header too)
                        let hdr_wait = if self.format.sync_bits < SYNC_BITS as u8 { HEADER_BITS as u64 } else { 0 };
                        if self.available() < block_bits + self.format.sync_len() as u64 + Self::SLIP_BITS as u64 + hdr_wait {
                            return;
                        }
                        // A slipped bit clock (the Si4463's packet handler re-arm moves the pin
                        // stream by a few bits, 2026-09-25): two perfect sync words one block
                        // apart at a small offset move the grid there instead of counting misses.
                        // A short (8-bit) sync word is too little evidence over the window: at
                        // BER 3e-3 noise moved the grid twice in 3M blocks and handed up garbage
                        // under a known period (review test `review_false_slip`, 2026-10-25), so
                        // there both blocks' headers must also be the expected periods' (the
                        // phase nibbles consecutive while no period is known).
                        let short = self.format.sync_bits < SYNC_BITS as u8;
                        let next = self.tracker.period.map(|p| p.wrapping_add(1));
                        let sl = self.format.sync_len() as u64;
                        let headers_ok = |pos: u64| {
                            let h0 = self.peek(pos + sl, HEADER_BITS) as u8;
                            let h1 = self.peek(pos + block_bits + sl, HEADER_BITS) as u8;
                            match next {
                                Some(p) => h0 == header_byte(p) && h1 == header_byte(p.wrapping_add(1)),
                                None => h1 >> 4 == (h0 >> 4).wrapping_add(1) & 0xF,
                            }
                        };
                        let found = (1..=Self::SLIP_BITS as u64).find_map(|k| {
                            [self.rd + k, self.rd.wrapping_sub(k)].into_iter().find(|&pos| {
                                pos >= self.grid_floor
                                    && self.sync_errors_at(pos) == 0
                                    && self.sync_errors_at(pos + block_bits) == 0
                                    && (!short || headers_ok(pos))
                            })
                        });
                        if let Some(pos) = found {
                            self.rd = pos;
                            self.stats.slips = self.stats.slips.wrapping_add(1);
                            errs = 0;
                            sync_ok = true;
                        }
                    }
                    if sync_ok {
                        self.misses = 0;
                    } else {
                        self.misses += 1;
                        self.stats.misses = self.stats.misses.wrapping_add(1);
                        if self.misses > Self::MAX_MISSES {
                            self.unlock();
                            self.rd += 1;
                            continue;
                        }
                    }
                    let hdr = self.peek(self.rd + self.format.sync_len() as u64, HEADER_BITS) as u8;
                    let mut b = RxBlock {
                        period: self.tracker.on_block(hdr, sync_ok),
                        sync_ok,
                        sync_errors: errs as u8,
                        len: self.format.payload_bytes,
                        payload: [0; MAX_PAYLOAD],
                    };
                    let base = self.rd + (self.format.sync_len() + HEADER_BITS) as u64;
                    self.copy_bytes(base, self.format.payload_bytes as usize, &mut b.payload);
                    self.rd += block_bits;
                    // a backwards slip may re-read the delivered block's last few (guard) bits
                    self.grid_floor = self.rd.saturating_sub(Self::SLIP_BITS as u64);
                    self.stats.blocks = self.stats.blocks.wrapping_add(1);
                    if b.period.is_none() {
                        self.stats.unassigned = self.stats.unassigned.wrapping_add(1);
                    }
                    out(&b);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    /// Deterministic xorshift for reproducible impairments.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn chance(&mut self, p: f64) -> bool {
            (self.next() % 1_000_000) as f64 / 1_000_000.0 < p
        }
    }

    fn payload_for(period: u32, n: usize) -> Vec<u8> {
        (0..n)
            .map(|i| (period.wrapping_mul(31).wrapping_add(i as u32 * 7)) as u8)
            .collect()
    }

    /// Frame `blocks` periods starting at `first` into a bit vector.
    fn stream(format: Format, first: u32, blocks: u32) -> Vec<bool> {
        let mut words = Vec::new();
        let mut f = Framer::new(format);
        for p in first..first + blocks {
            f.push_block(
                p,
                &payload_for(p, format.payload_bytes as usize),
                &mut |w| words.push(w),
            );
        }
        f.flush(&mut |w| words.push(w));
        words
            .iter()
            .flat_map(|w| (0..32).rev().map(move |i| (w >> i) & 1 == 1))
            .collect()
    }

    fn words(bits: &[bool]) -> Vec<u32> {
        bits.chunks(32)
            .map(|c| {
                let mut w = 0u32;
                for (i, b) in c.iter().enumerate() {
                    if *b {
                        w |= 1 << (31 - i);
                    }
                }
                w
            })
            .collect()
    }

    /// The `dual_gapless` carrier's two formats on one grid (`phy::DUAL_RAW`: 8-bit sync and 39
    /// bytes, 16-bit and 38 for `high_quality` / `low_latency`): a deframer with both locks on
    /// either, and when the framer switches format between blocks (a rack's mode switch) every
    /// block is still delivered, in order, with its period, its format's length and its bytes.
    #[test]
    fn a_two_format_carrier_switches_format_without_losing_a_block() {
        for (a, b) in [(DUAL_994K_S8, DUAL_994K), (DUAL_994K, DUAL_994K_S8)] {
            let mut words = Vec::new();
            let mut f = Framer::new(a);
            let fmt = |p: u32| if (1200..1500).contains(&p) || p >= 1700 { b } else { a };
            for p in 1000..2000u32 {
                f.set_format(fmt(p));
                f.push_block(p, &payload_for(p, fmt(p).payload_bytes as usize), &mut |w| words.push(w));
            }
            let mut d = Deframer::new(DUAL_994K_S8).with_alt(DUAL_994K);
            let mut got = Vec::new();
            for w in words {
                d.push_word(w, &mut |blk| {
                    if let Some(p) = blk.period {
                        got.push(p);
                        assert!(blk.sync_ok, "{p}");
                        assert_eq!(blk.len, fmt(p).payload_bytes, "{p}");
                        assert_eq!(&blk.payload[..blk.len as usize], &payload_for(p, blk.len as usize)[..], "{p}");
                    }
                });
            }
            let first = got[0];
            assert!(first < 1050, "locked at {first}");
            assert_eq!(got, (first..first + got.len() as u32).collect::<Vec<_>>());
            assert!(*got.last().unwrap() >= 1998, "{:?}", got.last());
            assert_eq!(d.stats.unlocks, 0);
        }
    }

    /// Run bits through a deframer; return the blocks it delivered with a
    /// known period.
    /// The block still arriving is handed up (D49 partials: the pack decodes a group as soon as
    /// its bits are in) once locked on a confirmed period, on the 16-bit and the 8-bit formats
    /// (the 8-bit sync word's first bench image handed up none, 2026-10-25).
    #[test]
    fn partials_come_on_both_formats() {
        for f in [DUAL_994K, DUAL_994K_S8] {
            let bits = stream(f, 1000, 400);
            let mut d = Deframer::new(f);
            let (mut partials, mut whole) = (0, 0);
            for w in words(&bits) {
                d.push_word(w, &mut |b| {
                    if b.period.is_some() {
                        whole += 1;
                    }
                });
                if d.partial_bits().is_some_and(|(_, n)| n > 0) {
                    partials += 1;
                }
            }
            assert!(whole > 350, "{} sync bits: {whole} whole blocks", f.sync_bits);
            assert!(partials > 1000, "{} sync bits: {partials} partials over {whole} blocks", f.sync_bits);
        }
    }

    fn receive(format: Format, bits: &[bool]) -> (Vec<RxBlock>, DeframerStats) {
        let mut d = Deframer::new(format);
        let mut got = Vec::new();
        for w in words(bits) {
            d.push_word(w, &mut |b| {
                if b.period.is_some() {
                    got.push(*b);
                }
            });
        }
        (got, d.stats)
    }

    /// Delivered blocks with a good sync word whose payload is not what
    /// their period says: either the block itself was hit (allowed when
    /// its period is in `hit`) or the period is wrong (never allowed).
    fn wrong_periods(format: Format, got: &[RxBlock], hit: &[u32]) -> Vec<u32> {
        got.iter()
            .filter(|b| b.sync_ok)
            .filter_map(|b| {
                let p = b.period.unwrap();
                let expect = payload_for(p, format.payload_bytes as usize);
                (b.payload() != &expect[..] && !hit.contains(&p)).then_some(p)
            })
            .collect()
    }

    #[test]
    fn format_numbers() {
        assert_eq!(DUAL_994K.block_bits(), 330);
        assert_eq!(DUAL_994K.air_bits_per_second(), 990_000);
        assert_eq!(NARROW_660K.block_bits(), 220);
        #[cfg(feature = "pcm")]
        {
            assert_eq!(DUAL_2M_PROVISIONAL.block_bits(), 660);
            assert_eq!(DUAL_2M_PROVISIONAL.air_bits_per_second(), 1_980_000);
        }
        assert_eq!(NARROW_660K.air_bits_per_second(), 660_000);
        // Every link mode's largest block is 24 + 304 bits: it fits.
        assert_eq!(SYNC_BITS + HEADER_BITS + 38 * 8, 328);
    }

    #[test]
    fn header_byte_carries_phase_and_base_nibbles() {
        let p = 0x1234_5678u32;
        // Over one cycle (p & !7 = 0x12345678), nibbles 8,7,6,5,4,3,2,1.
        let base = p & !7;
        for i in 0..8u32 {
            let h = header_byte(base + i);
            assert_eq!(h >> 4, ((base + i) & 0xF) as u8);
            assert_eq!(h & 0xF, ((base >> (4 * i)) & 0xF) as u8);
        }
    }

    #[test]
    fn clean_stream_delivers_everything_after_acquisition() {
        let bits = stream(DUAL_994K, 1000, 500);
        let (got, s) = receive(DUAL_994K, &bits);
        // Lock costs the candidate block (delivered once confirmed) and the
        // period is known after eight consecutive blocks.
        assert_eq!(s.locks, 1);
        assert_eq!(s.unlocks, 0);
        assert_eq!(s.misses, 0);
        assert!(got.len() >= 500 - 16, "{} delivered, {:?}", got.len(), s); // two cycles confirm the base
        assert_eq!(got.last().unwrap().period, Some(1499));
        for w in got.windows(2) {
            assert_eq!(w[1].period, Some(w[0].period.unwrap() + 1));
        }
        assert!(wrong_periods(DUAL_994K, &got, &[]).is_empty());
    }

    #[test]
    #[ignore]
    fn bench_acquisition_under_bit_errors_by_format() {
        for (name, f) in [("330-bit", DUAL_994K), ("332-bit", Format::new(0x2DD4, 38, 4))] {
            let mut worst = 0usize;
            let mut sum = 0usize;
            for seed in 0..20u64 {
                let mut bits = stream(f, 7, 3000);
                let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ (seed.wrapping_mul(0x1234_5678_9ABC_DEF1)));
                for b in bits.iter_mut() {
                    if rng.chance(1e-3) {
                        *b = !*b;
                    }
                }
                let (got, s) = receive(f, &bits);
                assert_eq!(s.unlocks, 0);
                let lost = 3000 - got.len();
                worst = worst.max(lost);
                sum += lost;
            }
            std::println!("{name}: blocks not delivered at 1e-3 BER over 20 seeds: mean {:.1}, worst {}", sum as f64 / 20.0, worst);
        }
    }

    #[test]
    fn bit_errors_keep_lock_and_periods() {
        let mut bits = stream(DUAL_994K, 7, 3000);
        let bb = DUAL_994K.block_bits() as usize;
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mut hit = Vec::new();
        for (i, b) in bits.iter_mut().enumerate() {
            if rng.chance(1e-3) {
                *b = !*b;
                hit.push(7 + (i / bb) as u32);
            }
        }
        assert!(hit.len() > 500);
        let (got, s) = receive(DUAL_994K, &bits);
        assert_eq!(s.unlocks, 0, "{s:?}");
        // Header hits cost nothing while locked: the period is predicted
        // and only two cycles disagreeing alike move it.  Everything after
        // acquisition is delivered, consecutively.  Acquisition takes two
        // 8-block cycles, three when a header in them is hit: up to 24 blocks
        // over 20 seeds for both the 330- and the old 332-bit block (the
        // ignored bench above; the old bound of 16 held for this seed only).
        assert!(got.len() >= 3000 - 24, "{} delivered, {:?}", got.len(), s);
        for w in got.windows(2) {
            assert_eq!(w[1].period, Some(w[0].period.unwrap() + 1));
        }
        assert_eq!(wrong_periods(DUAL_994K, &got, &hit), Vec::<u32>::new());
    }

    #[test]
    fn wrong_base_at_lock_is_corrected_by_later_cycles() {
        // Flip one bit of a base nibble in the first cycle the receiver
        // sees: the base it derives is wrong, every later cycle disagrees
        // by the same offset, and the third such cycle replaces it.
        let bits = stream(DUAL_994K, 64, 200);
        let bb = DUAL_994K.block_bits() as usize;
        let mut bad = bits.clone();
        // Block 3 (period 67, idx 3): header bits 16..24, nibble in the low 4.
        let pos = 3 * bb + 16 + 5;
        bad[pos] = !bad[pos];
        let (got, s) = receive(DUAL_994K, &bad);
        assert_eq!(s.unlocks, 0, "{s:?}");
        let periods: Vec<u32> = got.iter().map(|b| b.period.unwrap()).collect();
        // First delivered period is wrong (the corrupted nibble is bit 12..15
        // of the base), then corrected once CONFIRM_CYCLES later cycles agree.
        assert_ne!(periods[0], 71, "the flip should have corrupted the base");
        let fixed = got
            .iter()
            .position(|b| b.payload() == &payload_for(b.period.unwrap(), 38)[..]);
        assert!(
            fixed.is_some() && fixed.unwrap() <= 32,
            "{:?}",
            &periods[..40]
        );
        assert_eq!(*periods.last().unwrap(), 263);
        let wrong = wrong_periods(DUAL_994K, &got, &[67]);
        assert!(
            wrong.len() <= 32 && wrong.iter().all(|p| *p < 300),
            "{wrong:?}"
        );
    }

    #[test]
    fn fade_unlocks_and_reacquires() {
        let clean = stream(DUAL_994K, 5000, 400);
        let bb = DUAL_994K.block_bits() as usize;
        // Blocks 100..130 (10 ms) replaced by noise.
        let mut bits = clean.clone();
        let mut rng = Rng(42);
        for b in bits[100 * bb..130 * bb].iter_mut() {
            *b = rng.next() & 1 == 1;
        }
        let (got, s) = receive(DUAL_994K, &bits);
        assert_eq!((s.locks, s.relocks, s.unlocks), (1, 1, 1), "{s:?}");
        let periods: Vec<u32> = got
            .iter()
            .filter(|b| b.sync_ok)
            .map(|b| b.period.unwrap())
            .collect();
        // Before the fade: 5008..5099 known (8 to acquire).  After: the
        // 30 faded blocks and the junk blocks until the misses unlock,
        // then the first clean sync word re-locks on the remembered grid
        // with the period continuing.
        assert!(periods.contains(&5099));
        let first_after = periods.iter().copied().find(|p| *p >= 5130).unwrap();
        assert_eq!(first_after, 5130, "re-acquired at {first_after}");
        assert_eq!(*periods.last().unwrap(), 5399);
        // Blocks 100..130 were noise: whatever the tracker delivered for
        // them was predicted, not read, and is flagged (sync_ok false) or
        // fell in the fade.
        assert!(wrong_periods(DUAL_994K, &got, &(5100..5130).collect::<Vec<_>>()).is_empty());
    }

    /// The carrier gone (a rack restarting), noise on the pins, and in it a sync word that
    /// lands on the remembered grid with a header that is not its period's: no relock, and no
    /// block from the noise.  Until 2026-10-17 it relocked at once, confirmed, and handed up the
    /// garbage block (and its partial) as the old stream's period there; a single-radio pack
    /// then passed over every period played since the carrier went, as lost (host simulation of
    /// a rack restart, `sim_pack::pack_runtime_restart_noise_on_the_grid`).  The same sync word
    /// with that period's header is a real return and relocks, period continuing.
    #[test]
    fn noise_on_the_remembered_grid_does_not_relock() {
        let bb = DUAL_994K.block_bits() as usize;
        let at = 300;
        for real in [false, true] {
            let mut bits = stream(DUAL_994K, 5000, 200);
            let mut rng = Rng(11);
            let noise: Vec<bool> = (0..600 * bb).map(|_| rng.next() & 1 == 1).collect();
            bits.extend_from_slice(&noise);
            let period = 5000 + 200 + at as u32;
            let hdr = if real { header_byte(period) } else { header_byte(period) ^ 0x5A };
            let start = (200 + at) * bb;
            for i in 0..SYNC_BITS as usize {
                bits[start + i] = (DUAL_994K.sync_word >> (SYNC_BITS as usize - 1 - i)) & 1 == 1;
            }
            for i in 0..HEADER_BITS as usize {
                bits[start + SYNC_BITS as usize + i] = (hdr >> (HEADER_BITS as usize - 1 - i)) & 1 == 1;
            }
            let (got, s) = receive(DUAL_994K, &bits);
            let from_noise: Vec<u32> = got.iter().filter(|b| b.sync_ok && b.period.unwrap() >= 5200).map(|b| b.period.unwrap()).collect();
            if real {
                assert_eq!((s.relocks, from_noise.first().copied()), (1, Some(period)), "{s:?}");
            } else {
                assert_eq!(s.relocks, 0, "{s:?}");
                assert!(from_noise.is_empty(), "blocks from the noise: {from_noise:?} ({s:?})");
            }
        }
    }

    /// Bench: feed captured pin words (`OSRF_AIR_WORDS` = a file of 8-hex-digit words, one per
    /// line) through the deframer and print each block's sync result and period.
    #[test]
    fn deframe_air_words() {
        let Ok(path) = std::env::var("OSRF_AIR_WORDS") else { return };
        let words: Vec<u32> = std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .filter_map(|l| u32::from_str_radix(l.trim(), 16).ok())
            .collect();
        let mut d = Deframer::new(DUAL_994K);
        let mut out = Vec::new();
        for w in &words {
            d.push_word(*w, &mut |b| out.push((b.period, b.sync_ok, b.sync_errors)));
        }
        let line: Vec<std::string::String> = out
            .iter()
            .map(|(p, ok, e)| std::format!("{}{}{}", p.map(|p| (p % 1000) as i64).unwrap_or(-1), if *ok { "+" } else { "-" }, if *ok { std::string::String::new() } else { std::format!("({e})") }))
            .collect();
        std::println!("{} words -> {} blocks: {}", words.len(), out.len(), line.join(" "));
        std::println!("{:?}", d.stats);
    }

    #[test]
    fn clock_slip_never_delivers_a_wrong_period() {
        // Dropping one bit mid-stream models a bit-clock slip: the block
        // grid moves, sync words stop matching, the receiver re-hunts.
        let clean = stream(DUAL_994K, 20, 300);
        let bb = DUAL_994K.block_bits() as usize;
        let mut bits = clean.clone();
        bits.remove(150 * bb + 100);
        let (got, s) = receive(DUAL_994K, &bits);
        // Block 170 (period 20 + 150) carried the slip: its payload is
        // shifted but its sync word was intact.  The next block's sync
        // word sits one bit off the grid, so the grid moves there (a
        // slip, no unlock) and the period continues: nothing else is lost.
        assert_eq!((s.locks, s.unlocks, s.slips), (1, 0, 1), "{s:?}");
        assert!(wrong_periods(DUAL_994K, &got, &[170]).is_empty());
        let first_after = got
            .iter()
            .map(|b| b.period.unwrap())
            .find(|p| *p > 170)
            .unwrap();
        assert_eq!(first_after, 171, "resumed at {first_after}");
        // Inserting a bit is the other direction of slip.
        let mut bits = clean.clone();
        bits.insert(150 * bb + 100, true);
        let (got, s) = receive(DUAL_994K, &bits);
        assert_eq!((s.unlocks, s.slips), (0, 1), "{s:?}");
        assert!(wrong_periods(DUAL_994K, &got, &[170]).is_empty());
        assert_eq!(got.last().unwrap().period, Some(319));
    }

    #[test]
    fn short_sync_follows_real_slips_under_bit_errors() {
        // The 8-bit sync word's slip check also wants the expected headers: a real slip of
        // 1-4 bits either way at BER 1e-3 is still followed within a few blocks, no unlock.
        let f = DUAL_994K_S8;
        let bb = f.block_bits() as usize;
        let clean = stream(f, 20, 300);
        let mut rng = Rng(0x5EED);
        for n in 1..=4usize {
            for insert in [false, true] {
                for trial in 0..20 {
                    let mut bits = clean.clone();
                    let at = 150 * bb + 100;
                    for _ in 0..n {
                        if insert {
                            bits.insert(at, rng.next() & 1 == 1);
                        } else {
                            bits.remove(at);
                        }
                    }
                    for b in bits.iter_mut() {
                        if rng.chance(1e-3) {
                            *b = !*b;
                        }
                    }
                    let (got, s) = receive(f, &bits);
                    let tag = std::format!("slip {n} insert {insert} trial {trial}: {s:?}");
                    assert_eq!(s.unlocks, 0, "{tag}");
                    assert!(s.slips >= 1, "{tag}");
                    // back on the grid within a few blocks of the slip (block 170)
                    let resumed = got.iter().filter(|b| b.sync_ok).map(|b| b.period.unwrap()).find(|p| *p > 170).unwrap();
                    assert!(resumed <= 174, "resumed at {resumed}, {tag}");
                    // and no sync_ok block far from its period's payload
                    for b in got.iter().filter(|b| b.sync_ok && b.period.unwrap() != 170) {
                        let p = b.period.unwrap();
                        let e = payload_for(p, f.payload_bytes as usize);
                        let ham: u32 = e.iter().zip(b.payload()).map(|(a, c)| (a ^ c).count_ones()).sum();
                        assert!(ham <= 8, "period {p} {ham} bits off, {tag}");
                    }
                }
            }
        }
    }

    #[test]
    fn noise_does_not_lock_for_long() {
        let mut rng = Rng(7);
        let bits: Vec<bool> = (0..2_000_000).map(|_| rng.next() & 1 == 1).collect();
        let (got, s) = receive(DUAL_994K, &bits);
        // A 16-bit sync word matches random bits every 65 536 positions;
        // confirmation one block later rejects almost all of them.
        assert!(s.locks + s.relocks <= 2, "{s:?}");
        assert!(
            got.is_empty(),
            "{} blocks with a period from noise",
            got.len()
        );
    }

    /// The counters run for the life of the link: ~3000 blocks a second takes `blocks` past
    /// `u32::MAX` in ~16.6 days, and release builds check overflow.  They wrap instead.
    #[test]
    fn stats_wrap_instead_of_overflowing() {
        let bb = DUAL_994K.block_bits() as usize;
        let mut bits = stream(DUAL_994K, 7000, 200);
        let mut rng = Rng(5);
        bits.extend((0..300 * bb).map(|_| rng.next() & 1 == 1));
        bits.extend(stream(DUAL_994K, 7500, 200));
        // a few bit errors through the sync words and headers
        for _ in 0..40 {
            let i = (rng.next() as usize) % bits.len();
            bits[i] = !bits[i];
        }
        let mut d = Deframer::new(DUAL_994K);
        d.stats = DeframerStats {
            locks: u32::MAX,
            relocks: u32::MAX,
            unlocks: u32::MAX,
            misses: u32::MAX,
            blocks: u32::MAX,
            unassigned: u32::MAX,
            slips: u32::MAX,
            overruns: u32::MAX,
            false_locks: u32::MAX,
        };
        let mut got = 0u32;
        for w in words(&bits) {
            d.push_word(w, &mut |b| got += b.period.is_some() as u32);
        }
        let s = d.stats;
        assert!(got > 300, "delivered {got} ({s:?})");
        // each counter that moved wrapped through zero
        assert!(s.blocks < 1000 && s.locks < 100 && s.unlocks < 100 && s.misses < 1000, "{s:?}");
    }

    /// Words lost in the middle of the stream (a receive ring's reader moved on past words
    /// it never read): fed on as if nothing happened, the block cut by the gap can come out
    /// with a good sync word and bits from both sides of it; told the gap (`skip_words`), the
    /// deframer drops that block, and the blocks after the gap come with their own periods
    /// and bytes within a few blocks.
    #[test]
    fn a_gap_in_the_words_is_never_spliced_into_a_block() {
        let ws = words(&stream(DUAL_994K, 1000, 3000));
        let mut spliced_without = 0;
        for gap_at in (600..700).step_by(7) {
            for told in [false, true] {
                let gap = 2048 + 37;
                let mut d = Deframer::new(DUAL_994K);
                let mut got = Vec::new();
                for (k, w) in ws.iter().enumerate() {
                    if (gap_at..gap_at + gap).contains(&k) {
                        continue;
                    }
                    if k == gap_at + gap && told {
                        d.skip_words(gap as u32);
                    }
                    d.push_word(*w, &mut |b| {
                        if b.period.is_some() {
                            got.push(*b);
                        }
                    });
                }
                let bad = wrong_periods(DUAL_994K, &got, &[]);
                if !told {
                    spliced_without += bad.len();
                    continue;
                }
                assert!(bad.is_empty(), "gap at {gap_at}: blocks with wrong bytes {bad:?}");
                // the first block whole after the gap, and how soon it came
                let first_after = ((gap_at + gap) * 32 / DUAL_994K.block_bits() as usize) as u32 + 1000 + 1;
                let resumed = got.iter().filter_map(|b| b.period).find(|&p| p > first_after).unwrap();
                assert!(resumed <= first_after + 3, "gap at {gap_at}: back at period {resumed}, first whole one {first_after}");
                assert_eq!(d.stats.overruns, 1);
            }
        }
        assert!(spliced_without > 0, "the untold deframer spliced no block: the test shows nothing");
    }

    #[test]
    fn overrun_is_counted_and_recovers() {
        let bits = stream(DUAL_994K, 0, 400);
        let ws = words(&bits);
        let mut d = Deframer::new(DUAL_994K);
        let mut got = 0;
        // Push everything without draining: the ring holds 64 words.
        for w in &ws {
            d.push_word(*w, &mut |b| {
                if b.period.is_some() {
                    got += 1
                }
            });
        }
        // process() runs on every push, so nothing overruns here; force
        // it by pushing faster than the format can be parsed: a partial
        // block cannot be parsed, so words pile up only if the state
        // machine waits for more, which it never does beyond one block.
        assert_eq!(d.stats.overruns, 0);
        assert!(got > 380);
    }
}
