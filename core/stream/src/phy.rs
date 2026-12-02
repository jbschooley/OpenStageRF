// SPDX-License-Identifier: AGPL-3.0-or-later
//! [`Phy`] over any word-level bit port: a `ContinuousStream` radio as
//! the transport sees it.  The Si4463 direct-mode adapter supplies a
//! [`BitPort`] backed by PIO and DMA on the chip's data clocks; the host
//! tests supply a loopback.
//!
//! `tx` frames the block for the period `next_tx_slot` handed out and
//! writes the words; the port's back-pressure (a full DMA ring) is what
//! paces the transmitter to the air rate.  `rx` reads words, deframes,
//! and returns one block per call with its recovered period; a block
//! whose sync word failed comes back with `crc_ok == false` (this PHY has
//! no CRC of its own, so that flag is the framing check), and blocks whose
//! period is not yet known are counted and dropped.

use crate::{Deframer, DeframerStats, Format, Framer, RxBlock, MAX_PAYLOAD};
use osrf_phy_api::{
    CrcCaps, Dir, DropSchedule, FecCaps, MetaCaps, Phy, PhyCaps, PhyError, PhyKind, RxMeta, SlotDesc, TxSlot,
};

/// A full-duplex-agnostic word pipe to a radio's direct-mode pins.
/// Bring-up counters: words the port delivered to the deframer, and the first non-empty read's
/// first word (low bit forced to 1 so "never set" is distinguishable).
pub static PORT_WORDS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Words the port skipped (`BitPort::take_skipped`) and the deframer was told of.
pub static PORT_SKIPPED_WORDS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Blocks the deframer produced in one read batch beyond the `PENDING` slots (dropped).
pub static PENDING_DROPPED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: cycles spent deframing (after the port read returns) and reads counted.
pub static RX_CPU_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static RX_READS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: cycles popping a pending block into the caller's buffer, and the wall cycles of the
/// port read await (the wait included: minus the deframe and pop, what the async path costs).
pub static RX_POP_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static RX_PORT_WALL_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
#[inline(always)]
fn cyc() -> u32 {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::ptr::read_volatile(0xE000_1004 as *const u32)
    }
    #[cfg(not(target_arch = "arm"))]
    {
        0
    }
}
pub static FIRST_WORDS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// The first eight words of the most recent port read (raw, as the port delivered them).
pub static LAST_WORDS: [core::sync::atomic::AtomicU32; 8] = [const { core::sync::atomic::AtomicU32::new(0) }; 8];
/// A contiguous snapshot of 64 received words (2048 bits, about six frames), for the bench.
pub static SNAP: [core::sync::atomic::AtomicU32; 192] = [const { core::sync::atomic::AtomicU32::new(0) }; 192];
pub static SNAP_LEN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
use core::sync::atomic::Ordering;

pub trait BitPort {
    type Error;
    /// Queue words for transmission, MSB first; waits while the ring is full.
    async fn write(&mut self, words: &[u32]) -> Result<(), Self::Error>;
    /// Read received words; waits until at least one is available and
    /// returns how many were written into `words`.
    async fn read(&mut self, words: &mut [u32]) -> Result<usize, Self::Error>;
    /// Words received from the air but not yet read (a port that buffers
    /// behind the reader reports its fill): how far the reader lags the air.
    fn lag_words(&self) -> usize {
        0
    }
    /// Words of the stream the port dropped before the words of its last read (its reader
    /// fell a lap or more behind, or past its shed point: `rx_ring::plan`), taken: the
    /// deframer drops the bits it held (`Deframer::skip_words`).  None by default.
    fn take_skipped(&mut self) -> u32 {
        0
    }
    /// A transmitter whose radio is down (being set up again): drop the words written instead
    /// of waiting for room, so the producer keeps its pace from its own input.  Default: no-op.
    fn set_discard(&mut self, _on: bool) {}
    /// A transmitter switched off on purpose (the operator's RF switch: the radio holds no
    /// carrier and clocks nothing): drop the words written, as [`Self::set_discard`] does but
    /// independently of it, the producer counting as alive (a board's watchdog fed by the air's
    /// words may count these).  Default: [`Self::set_discard`].
    fn set_silent(&mut self, on: bool) {
        self.set_discard(on)
    }
}

/// Format plus the capability descriptor it implies.
#[derive(Debug)]
pub struct Shape {
    pub format: Format,
    /// A second format of the same block length the carrier also carries, chosen per link mode
    /// ([`Phy::set_frame_bytes`] by its payload; the receiver finds either,
    /// [`Deframer::with_alt`]), or `None`.
    pub alt_format: Option<Format>,
    pub caps: PhyCaps,
    /// The radio packet handler's preamble + sync word, sent in place of
    /// one block every `interval` periods (0 = never).
    pub ph_header: PhHeader,
}

impl Shape {
    /// Whether the shape frames (and finds) blocks of `bytes` payload: its format's or its
    /// [`Self::alt_format`]'s.
    pub const fn carries(&self, bytes: usize) -> bool {
        self.format.payload_bytes as usize == bytes
            || match self.alt_format {
                Some(a) => a.payload_bytes as usize == bytes,
                None => false,
            }
    }
}

/// The packet-handler header: the receiving Si4463 finds a two-level
/// preamble + sync word with its packet handler, then puts every following
/// bit on the RX_DATA / RX_DATA_CLK pins bit-exact (its raw direct-mode
/// output is not a four-level decision -- plan R2, 2026-09-25).  So the
/// transmitter, still in direct mode, sends that header in place of one
/// block every `interval` periods: a long preamble + sync (copy A), a
/// one-bit pad, then a short preamble + sync (copy B) that ends exactly at
/// the block's end.  Two copies because the chip pairs the direct-mode bits
/// into 4-FSK symbols on a phase the host cannot see, and the odd pad puts
/// one of the two on it.  The receiver's packet handler counts a span
/// ([`Self::span`]) that ends one block before the next header, so it
/// re-arms itself in hardware, with no command from the host, and catches
/// every header; the host only issues a `START_RX` when the stream has been
/// gone for 40 periods.  Cost: the header period and the block before it,
/// dropped and concealed like any missed block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhHeader {
    None,
    /// 4(G)FSK: on the pins each two-level symbol is a bit pair, `10` = +3
    /// and `00` = -3 (measured on the Si4463: preamble `1000 1000 ...`, the
    /// sync word 0xB42B as pairs of its bits with each byte LSB-first).
    FourLevel { interval: u32 },
    /// 2(G)FSK: one bit per symbol, preamble 1010..., sync 0xB42B with each
    /// byte LSB-first (= 0x2DD4 MSB-first).
    TwoLevel { interval: u32 },
}

impl PhHeader {
    pub const fn interval(self) -> u32 {
        match self {
            PhHeader::None => 0,
            PhHeader::FourLevel { interval } | PhHeader::TwoLevel { interval } => interval,
        }
    }
    /// The period within each interval the header takes: half way, so it never
    /// lands on the control schedule's beacon (period 0 mod 3000) or labels
    /// (1500 mod 30000) blocks -- a header at phase 0 ate every beacon and the
    /// pack never got its key (2026-09-25).
    pub const fn phase(self) -> u32 {
        self.interval() / 2
    }
    /// Periods a header takes: the settle block and the header block.
    pub const BLOCKS: u32 = 1 + Self::SETTLE_BLOCKS;
    /// Whether `period` is the header block's period.
    pub const fn is_header(self, period: u32) -> bool {
        let n = self.interval();
        n != 0 && period % n == self.phase()
    }
    /// Whether `period` is a settle block's: the [`Self::SETTLE_BLOCKS`]
    /// before the header, which the receiver's packet handler leaves out of
    /// its span.  They carry no block: filler with no sync word, so the
    /// two-level garbage the pins show for them can never pass as a block
    /// with a corrupt period (a real block there, cut off by the span's end,
    /// passed the sync check in half the cycles and its garbage header byte
    /// threw the playout forward, 2026-09-25).
    pub const fn is_settle(self, period: u32) -> bool {
        let n = self.interval();
        if n == 0 {
            return false;
        }
        let before = (self.phase() + n - period % n) % n;
        before >= 1 && before <= Self::SETTLE_BLOCKS
    }
    /// Whether `period` carries no block (settle or header).
    pub const fn takes(self, period: u32) -> bool {
        self.is_header(period) || self.is_settle(period)
    }
    /// The same as a [`DropSchedule`] for the PHY's capabilities.
    pub const fn schedule(self) -> DropSchedule {
        if self.interval() == 0 {
            DropSchedule::NONE
        } else {
            DropSchedule { interval: self.interval(), phase: self.phase(), blocks: Self::BLOCKS }
        }
    }
    /// Push a settle period into a framer: the sync word's complement,
    /// then a fixed pseudo-random fill (a 16-bit LFSR) for the modem to
    /// settle on.
    pub fn push_settle(self, framer: &mut Framer, emit: &mut impl FnMut(u32)) {
        let block_bits = framer.format().block_bits();
        framer.push_bits(!framer.format().sync_word as u32 & 0xFFFF, 16, emit);
        let mut left = block_bits - 16;
        let mut lfsr: u16 = 0xACE1;
        while left > 0 {
            let mut w = 0u32;
            for _ in 0..32 {
                let bit = (lfsr ^ (lfsr >> 2) ^ (lfsr >> 3) ^ (lfsr >> 5)) & 1;
                lfsr = (lfsr >> 1) | (bit << 15);
                w = (w << 1) | bit as u32;
            }
            let take = left.min(32);
            framer.push_bits(w >> (32 - take), take, emit);
            left -= take;
        }
    }
    /// The first header period after `period`.
    pub const fn next_after(self, period: u32) -> u32 {
        let n = self.interval();
        let base = (period / n) * n + self.phase();
        if base > period { base } else { base + n }
    }
    /// The preamble pattern on the pins, MSB first, repeating every 4 bits.
    const fn preamble_word(self) -> u32 {
        match self {
            PhHeader::None => 0,
            PhHeader::FourLevel { .. } => 0x8888_8888,
            PhHeader::TwoLevel { .. } => 0xAAAA_AAAA,
        }
    }
    /// The sync word on the pins (value, bits).
    const fn sync(self) -> (u32, u32) {
        match self {
            PhHeader::None => (0, 0),
            PhHeader::FourLevel { .. } => (0x08A2_A220, 32),
            PhHeader::TwoLevel { .. } => (0x2DD4, 16),
        }
    }
    /// Copy B's preamble: 48 symbols (data sheet table 13, AFC on).
    const fn short_preamble_bits(self) -> u32 {
        match self {
            PhHeader::None => 0,
            PhHeader::FourLevel { .. } => 96,
            PhHeader::TwoLevel { .. } => 48,
        }
    }
    /// (filler bits, copy A's preamble bits) for a block of `block_bits`:
    /// filler + A + sync + pad + B + sync = block_bits, with A a whole
    /// number of preamble repeats so the pad alone sets B's symbol phase.
    const fn layout(self, block_bits: u32) -> (u32, u32) {
        let (_, sync_bits) = self.sync();
        let rest = block_bits - 1 - 2 * sync_bits - self.short_preamble_bits();
        let filler = rest % 4;
        (filler, rest - filler)
    }
    /// Blocks before the header block that the packet handler's span leaves
    /// out: its packet ends there and the modem gets that long on the stream
    /// before the preamble (a packet ending at the header block itself kept
    /// the next lock only ~21 blocks in 1 cycle of 7, 2026-09-25).  Those
    /// blocks are lost, sync words included, so the receiver sees clean misses.
    /// One (two until 2026-09-30, when the header's no-audio gap turned out to cost its
    /// length in end-to-end latency: three periods, a millisecond).  A lock on copy B,
    /// whose packet runs [`Self::copy_a_lead_bits`] into the settle (see [`Self::span`]),
    /// leaves the rest of the block, ~200 bits, before the header's preamble.
    pub const SETTLE_BLOCKS: u32 = 1;
    /// Bits a lock on copy A starts earlier than one on copy B: the pad, copy
    /// B's preamble and its sync word.
    pub const fn copy_a_lead_bits(self) -> u32 {
        1 + self.short_preamble_bits() + self.sync().1
    }
    /// Bytes the packet handler counts after its lock so that the packet
    /// covers every block up to the settle: sized for a lock on copy A, so a
    /// lock on copy B (which starts [`Self::copy_a_lead_bits`] later) runs
    /// that far into the settle.  Which copy the receiver locks on is set by
    /// the transmitter's symbol phase, unknowable here and constant for a
    /// run: sized for copy B, a copy-A run cut the last 129 bits off the
    /// block before the settle every cycle (standard mode's BCH parity:
    /// 4 dropped blocks a second, 2026-09-29).
    pub const fn span(self, block_bits: u32) -> u32 {
        ((self.interval() - 1 - Self::SETTLE_BLOCKS) * block_bits + self.copy_a_lead_bits() + 7) / 8
    }
    /// Push the header period into a framer: filler, copy A, pad, copy B.
    pub fn push(self, framer: &mut Framer, emit: &mut impl FnMut(u32)) {
        let block_bits = framer.format().block_bits();
        let (filler, pre_a) = self.layout(block_bits);
        let (sync, sync_bits) = self.sync();
        framer.push_bits(0, filler, emit);
        self.push_preamble(framer, pre_a, emit);
        framer.push_bits(sync, sync_bits, emit);
        framer.push_bits(0, 1, emit);
        self.push_preamble(framer, self.short_preamble_bits(), emit);
        framer.push_bits(sync, sync_bits, emit);
    }
    fn push_preamble(self, framer: &mut Framer, mut bits: u32, emit: &mut impl FnMut(u32)) {
        while bits > 0 {
            let take = bits.min(32);
            framer.push_bits(self.preamble_word() >> (32 - take), take, emit);
            bits -= take;
        }
    }
}

static DUAL_SLOTS: [SlotDesc; 1] = [SlotDesc {
    id: 0,
    bytes: crate::DUAL_994K.payload_bytes as u16,
    dir: Dir::Down,
}];

/// The `dual` carrier shape: one 38-byte block per 333 µs period.
/// 250 ms: 2 periods per header; the self-arming span held every cycle at 375 and 750
/// (2026-09-25); the chip's five 8191-byte fields allow up to ~985.
const DUAL_HEADER: PhHeader = PhHeader::FourLevel { interval: 750 };

pub static DUAL: Shape = Shape {
    format: crate::DUAL_994K,
    alt_format: None,
    ph_header: DUAL_HEADER,
    caps: PhyCaps {
        kind: PhyKind::ContinuousStream,
        drops: DUAL_HEADER.schedule(),
        slot_period_us: 333,
        tx_slots: &DUAL_SLOTS,
        rx_slots: &DUAL_SLOTS,
        fec: FecCaps::None,
        crc: CrcCaps::None,
        sync_tick: true,
        meta: MetaCaps {
            rssi: false,
            snr: false,
            antenna: false,
        },
        freq_min_khz: 142_000,
        freq_max_khz: 1_050_000,
        freq_step_khz: 1,
        tx_power_min_dbm: -20,
        tx_power_max_dbm: 20,
    },
};

static DUAL_RAW_SLOTS: [SlotDesc; 1] = [SlotDesc {
    id: 0,
    bytes: crate::DUAL_994K_S8.payload_bytes as u16,
    dir: Dir::Down,
}];

/// The `dual` carrier received raw, without packet-handler headers (2026-09-30): the Si4463
/// decides 4-GFSK cleanly in raw direct mode once its AFC stops feeding the synthesizer, so
/// the stream needs no header and settle periods; blocks are found by their own sync words.
/// Since 2026-10-25 an 8-bit sync word and 39-byte blocks ([`crate::DUAL_994K_S8`]; was
/// [`crate::DUAL_994K`]'s 16 and 38), but for the link modes whose plans fit 38 bytes
/// (`osrf_link_mode::LinkMode::dual_frame_bytes`: `high_quality`, `low_latency`), which keep
/// [`crate::DUAL_994K`]: same grid, the format chosen block by block.
pub static DUAL_RAW: Shape = Shape {
    format: crate::DUAL_994K_S8,
    alt_format: Some(crate::DUAL_994K),
    ph_header: PhHeader::None,
    caps: PhyCaps {
        drops: PhHeader::None.schedule(),
        tx_slots: &DUAL_RAW_SLOTS,
        rx_slots: &DUAL_RAW_SLOTS,
        ..DUAL.caps
    },
};

static NARROW_SLOTS: [SlotDesc; 1] = [SlotDesc {
    id: 0,
    bytes: crate::NARROW_660K.payload_bytes as u16,
    dir: Dir::Down,
}];

/// The `narrow` carrier shape: one 24-byte block per period.
pub static NARROW: Shape = Shape {
    format: crate::NARROW_660K,
    alt_format: None,
    ph_header: DUAL_HEADER,
    caps: PhyCaps {
        tx_slots: &NARROW_SLOTS,
        rx_slots: &NARROW_SLOTS,
        ..DUAL.caps
    },
};

/// Words per block, rounded up: what one `tx` writes at most.
const TX_WORDS: usize =
    (crate::SYNC_BITS as usize + crate::HEADER_BITS as usize + MAX_PAYLOAD * 8 + 32) / 32 + 1;
/// Hand up blocks still arriving (`RxMeta::partial_bits`), after each port read that added
/// bits to one (D49 S2).  Off by default; a pack that decodes per group turns it on.
pub static PARTIAL_BLOCKS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Bench: the receiving core's cycles per port word on air (32 bits at the stream's bit
/// rate), set by the board; 0 leaves [`osrf_phy_api::RX_LAST_BIT_AGE_CYC`] alone.
pub static WORD_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Words one `rx` pulls from the port at a time.
const RX_WORDS: usize = 16;
/// Blocks that may complete from one read.
const PENDING: usize = 4;

pub struct StreamPhy<'a, P: BitPort> {
    port: P,
    shape: &'a Shape,
    framer: Framer,
    deframer: Deframer,
    tx_period: u32,
    pending: [RxBlock; PENDING],
    /// When (cycles) each pending block's last bit came off the radio, estimated from the
    /// words that had arrived behind it by the read that completed it.
    pending_air: [u32; PENDING],
    pending_len: usize,
    branch: u8,
    /// Port words read since the deframer last delivered a block, and the
    /// count at which `rx` last reported them as a timeout.
    idle_words: usize,
    idle_reported: usize,
    last_period: Option<u32>,
    /// The last `Timeout` came from a read that returned no words at all (no clock).
    port_silent: bool,
    /// The partial block last handed up: (period, payload bits).
    last_partial: (u32, u16),
    /// A frame being sent in parts (`tx_begin`): the payload bytes pushed so far, or `None`
    /// when the period is the packet-handler header's or settle's (its parts are dropped,
    /// as `tx` drops the block).
    tx_part: Option<usize>,
}

/// Blocks' worth of port words without a delivered block after which `rx`
/// gives up with `Timeout`, so the radio adapter can re-arm its chip.
const IDLE_BLOCKS: usize = 40;

impl<'a, P: BitPort> StreamPhy<'a, P> {
    pub fn new(port: P, shape: &'a Shape) -> Self {
        let empty = RxBlock {
            period: None,
            sync_ok: false,
            sync_errors: 0,
            len: 0,
            payload: [0; MAX_PAYLOAD],
        };
        StreamPhy {
            port,
            shape,
            framer: Framer::new(shape.format),
            deframer: Self::deframer(shape),
            tx_period: 0,
            pending: [empty; PENDING],
            pending_air: [0; PENDING],
            pending_len: 0,
            branch: 0,
            idle_words: 0,
            idle_reported: 0,
            last_period: None,
            port_silent: false,
            last_partial: (u32::MAX, 0),
            tx_part: None,
        }
    }
    fn deframer(shape: &Shape) -> Deframer {
        match shape.alt_format {
            Some(a) => Deframer::new(shape.format).with_alt(a),
            None => Deframer::new(shape.format),
        }
    }
    pub fn with_branch(mut self, branch: u8) -> Self {
        self.branch = branch;
        self
    }
    pub fn port(&mut self) -> &mut P {
        &mut self.port
    }
    pub fn release(self) -> P {
        self.port
    }
    /// How far the block last returned by `rx` lags the air, in port words:
    /// what the port still holds, what the deframer has not parsed, and the
    /// blocks parsed but not yet handed up.
    pub fn air_lag_words(&self) -> usize {
        self.port.lag_words()
            + (self.deframer.buffered_bits() / 32) as usize
            + self.pending_len * (self.shape.format.block_bits() as usize / 32 + 1)
    }
    pub fn locked(&self) -> bool {
        self.deframer.locked()
    }
    /// Port words read since the last delivered block, and that block's period.
    pub fn idle(&self) -> (usize, Option<u32>) {
        (self.idle_words, self.last_period)
    }
    /// Whether the last `Timeout` was the port delivering nothing (the radio's clock stopped).
    pub fn port_silent(&self) -> bool {
        self.port_silent
    }
    pub fn deframer_stats(&self) -> DeframerStats {
        self.deframer.stats
    }
    /// The block still arriving, if handing up partial blocks is on and it has bits not
    /// handed up yet ([`PARTIAL_BLOCKS`]).
    fn take_partial(&mut self, buf: &mut [u8]) -> Option<RxMeta> {
        if !PARTIAL_BLOCKS.load(Ordering::Relaxed) || osrf_phy_api::PARTIALS_PAUSED.load(Ordering::Relaxed) {
            return None;
        }
        let (period, bits) = self.deframer.partial_bits()?;
        let (lp, lb) = self.last_partial;
        if period == lp && bits <= lb {
            return None;
        }
        // only where another group became whole, when the audio side said where those are
        if let Some(now) = osrf_phy_api::partial_steps_crossed(bits) {
            let before = if period == lp { osrf_phy_api::partial_steps_crossed(lb).unwrap_or(0) } else { 0 };
            if now <= before {
                return None;
            }
        }
        self.last_partial = (period, bits);
        let n = (bits as usize / 8).min(buf.len()).min(MAX_PAYLOAD);
        self.deframer.copy_partial(bits, &mut buf[..n]);
        Some(RxMeta {
            slot: 0,
            len: n,
            period,
            rssi_dbm: None,
            snr_db: None,
            antenna: self.branch,
            crc_ok: true,
            sync_tick: false,
            partial_bits: bits,
        })
    }
}

impl<'a, P: BitPort> Phy for StreamPhy<'a, P> {
    /// Nothing to configure at this level; the radio adapter owning the
    /// port configures the chip.
    type Config = ();

    fn caps(&self) -> &PhyCaps {
        &self.shape.caps
    }
    async fn configure(&mut self, _: &()) -> Result<(), PhyError> {
        self.framer = Framer::new(self.shape.format);
        self.deframer = Self::deframer(self.shape);
        self.tx_period = 0;
        self.pending_len = 0;
        Ok(())
    }
    async fn set_frequency_khz(&mut self, _khz: u32) -> Result<(), PhyError> {
        Err(PhyError::Unsupported)
    }
    async fn set_tx_power_dbm(&mut self, _dbm: i8) -> Result<(), PhyError> {
        Err(PhyError::Unsupported)
    }
    /// Every call is the next period; the port's back-pressure paces it.
    async fn next_tx_slot(&mut self) -> TxSlot {
        let p = self.tx_period;
        self.tx_period = self.tx_period.wrapping_add(1);
        TxSlot { slot: 0, period: p }
    }
    async fn tx(&mut self, slot: u8, bytes: &[u8]) -> Result<(), PhyError> {
        if slot != 0 || bytes.len() > self.shape.format.payload_bytes as usize {
            return Err(PhyError::Frame);
        }
        // The period this block belongs to is the one just handed out.
        let period = self.tx_period.wrapping_sub(1);
        let mut words = [0u32; TX_WORDS];
        let mut n = 0;
        if self.shape.ph_header.is_header(period) {
            // the packet-handler header takes this period; the block is dropped
            self.shape.ph_header.push(&mut self.framer, &mut |w| {
                words[n] = w;
                n += 1;
            });
        } else if self.shape.ph_header.is_settle(period) {
            self.shape.ph_header.push_settle(&mut self.framer, &mut |w| {
                words[n] = w;
                n += 1;
            });
        } else {
            self.framer.push_block(period, bytes, &mut |w| {
                words[n] = w;
                n += 1;
            });
        }
        self.port.write(&words[..n]).await.map_err(|_| PhyError::Io)
    }
    async fn tx_begin(&mut self, slot: u8) -> Result<(), PhyError> {
        if slot != 0 {
            return Err(PhyError::Frame);
        }
        let period = self.tx_period.wrapping_sub(1);
        let mut words = [0u32; TX_WORDS];
        let mut n = 0;
        let mut emit = |w| {
            words[n] = w;
            n += 1;
        };
        if self.shape.ph_header.is_header(period) {
            self.shape.ph_header.push(&mut self.framer, &mut emit);
            self.tx_part = None;
        } else if self.shape.ph_header.is_settle(period) {
            self.shape.ph_header.push_settle(&mut self.framer, &mut emit);
            self.tx_part = None;
        } else {
            self.framer.push_start(period, &mut emit);
            self.tx_part = Some(0);
        }
        self.port.write(&words[..n]).await.map_err(|_| PhyError::Io)
    }
    async fn tx_part(&mut self, bytes: &[u8]) -> Result<(), PhyError> {
        let Some(sent) = self.tx_part else { return Ok(()) };
        let room = (self.framer.format().payload_bytes as usize).saturating_sub(sent);
        let bytes = &bytes[..bytes.len().min(room)];
        let mut words = [0u32; TX_WORDS];
        let mut n = 0;
        self.framer.push_bytes(bytes, &mut |w| {
            words[n] = w;
            n += 1;
        });
        self.tx_part = Some(sent + bytes.len());
        self.port.write(&words[..n]).await.map_err(|_| PhyError::Io)
    }
    async fn tx_end(&mut self) -> Result<(), PhyError> {
        let Some(sent) = self.tx_part.take() else { return Ok(()) };
        let mut words = [0u32; TX_WORDS];
        let mut n = 0;
        self.framer.push_end(sent, &mut |w| {
            words[n] = w;
            n += 1;
        });
        self.port.write(&words[..n]).await.map_err(|_| PhyError::Io)
    }
    async fn rx(&mut self, buf: &mut [u8]) -> Result<RxMeta, PhyError> {
        loop {
            if self.pending_len > 0 {
                let c0 = cyc();
                let b = self.pending[0];
                if WORD_CYCLES.load(Ordering::Relaxed) != 0 {
                    osrf_phy_api::RX_LAST_BIT_AGE_CYC.store(cyc().wrapping_sub(self.pending_air[0]), Ordering::Relaxed);
                }
                self.pending.copy_within(1..self.pending_len, 0);
                self.pending_air.copy_within(1..self.pending_len, 0);
                self.pending_len -= 1;
                let n = (b.len as usize).min(buf.len());
                buf[..n].copy_from_slice(&b.payload[..n]);
                self.idle_words = 0;
                self.idle_reported = 0;
                self.last_period = b.period;
                RX_POP_CYCLES.fetch_add(cyc().wrapping_sub(c0), Ordering::Relaxed);
                return Ok(RxMeta {
                    slot: 0,
                    len: n,
                    period: b.period.unwrap_or(0),
                    rssi_dbm: None,
                    snr_db: None,
                    antenna: self.branch,
                    crc_ok: b.sync_ok,
                    sync_tick: true,
                    partial_bits: 0,
                });
            }
            // the read that completed the last block may already hold the next one's start
            if let Some(meta) = self.take_partial(buf) {
                return Ok(meta);
            }
            let mut words = [0u32; RX_WORDS];
            let r0 = cyc();
            let n = self.port.read(&mut words).await.map_err(|_| PhyError::Io)?;
            // the words already behind this read: the last bit of a block completed by word j
            // is (n - 1 - j + behind) words plus about half a word old now
            let t_read = cyc();
            let behind = self.port.lag_words() as u32;
            // words lost before these (the port's reader moved on past them): no block from
            // bits on both sides of the gap
            let skipped = self.port.take_skipped();
            if skipped > 0 {
                self.deframer.skip_words(skipped);
                PORT_SKIPPED_WORDS.fetch_add(skipped, Ordering::Relaxed);
            }
            RX_PORT_WALL_CYCLES.fetch_add(cyc().wrapping_sub(r0), Ordering::Relaxed);
            let c0 = cyc();
            PORT_WORDS.fetch_add(n as u32, Ordering::Relaxed);
            for (k, w) in words.iter().take(n.min(8)).enumerate() {
                LAST_WORDS[k].store(*w, Ordering::Relaxed);
            }
            // a contiguous 64-word snapshot for the bench (refilled when SNAP_LEN is reset to 0)
            let mut len = SNAP_LEN.load(Ordering::Relaxed) as usize;
            if len < SNAP.len() {
                for w in words.iter().take(n) {
                    if len >= SNAP.len() {
                        break;
                    }
                    SNAP[len].store(*w, Ordering::Relaxed);
                    len += 1;
                }
                SNAP_LEN.store(len as u32, Ordering::Relaxed);
            }
            if n > 0 && FIRST_WORDS.load(Ordering::Relaxed) == 0 {
                FIRST_WORDS.store(words[0] | 1, Ordering::Relaxed);
            }
            if n == 0 {
                self.port_silent = true;
                return Err(PhyError::Timeout);
            }
            self.port_silent = false;
            self.idle_words = self.idle_words.wrapping_add(n);
            let (pending, pending_air, pending_len) = (&mut self.pending, &mut self.pending_air, &mut self.pending_len);
            let word_cyc = WORD_CYCLES.load(Ordering::Relaxed);
            for (j, w) in words[..n].iter().enumerate() {
                let after = (n - 1 - j) as u32 + behind;
                let air = t_read.wrapping_sub(after * word_cyc + word_cyc / 2);
                self.deframer.push_word(*w, &mut |b| {
                    if b.period.is_some() && *pending_len < PENDING {
                        pending[*pending_len] = *b;
                        pending_air[*pending_len] = air;
                        *pending_len += 1;
                    } else if b.period.is_some() {
                        PENDING_DROPPED.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
            RX_CPU_CYCLES.fetch_add(cyc().wrapping_sub(c0), Ordering::Relaxed);
            RX_READS.fetch_add(1, Ordering::Relaxed);
            if self.pending_len == 0 {
                if let Some(meta) = self.take_partial(buf) {
                    return Ok(meta);
                }
            }
            if self.pending_len == 0
                && self.idle_words.wrapping_sub(self.idle_reported)
                    > IDLE_BLOCKS * (self.shape.format.block_bits() as usize / 32 + 1)
            {
                self.idle_reported = self.idle_words;
                self.port_silent = false;
                return Err(PhyError::Timeout);
            }
        }
    }
    async fn rssi_inst(&mut self) -> Result<i16, PhyError> {
        Err(PhyError::Unsupported)
    }
    /// The next blocks in the format whose payload is `bytes` long ([`Shape::alt_format`]'s or
    /// else the shape's own).
    fn set_frame_bytes(&mut self, bytes: usize) {
        let f = match self.shape.alt_format {
            Some(a) if a.payload_bytes as usize == bytes => a,
            _ => self.shape.format,
        };
        if *self.framer.format() != f {
            self.framer.set_format(f);
        }
    }
    fn max_frame_len(&self, slot: u8) -> usize {
        if slot == 0 {
            self.shape.format.payload_bytes as usize
        } else {
            0
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use core::convert::Infallible;
    use osrf_phy_api::block_on;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    /// Words written by one end come out of the other.
    #[derive(Clone)]
    struct Loopback(Rc<RefCell<VecDeque<u32>>>);
    impl BitPort for Loopback {
        type Error = Infallible;
        async fn write(&mut self, words: &[u32]) -> Result<(), Infallible> {
            self.0.borrow_mut().extend(words.iter().copied());
            Ok(())
        }
        async fn read(&mut self, words: &mut [u32]) -> Result<usize, Infallible> {
            let mut q = self.0.borrow_mut();
            let mut n = 0;
            while n < words.len() {
                match q.pop_front() {
                    Some(w) => {
                        words[n] = w;
                        n += 1;
                    }
                    None => break,
                }
            }
            Ok(n)
        }
    }

    /// The `dual_gapless` shape end to end through the stream PHY on both sides (the 8-bit
    /// sync word's 39-byte blocks, 2026-10-25): every block comes back whole and bit for bit,
    /// with its period, the in-band control bit (the slot's last bit) included.
    #[test]
    fn dual_raw_round_trips_every_payload_bit() {
        let pipe = Loopback(Rc::new(RefCell::new(VecDeque::new())));
        let mut tx = StreamPhy::new(pipe.clone(), &DUAL_RAW);
        let mut rx = StreamPhy::new(pipe, &DUAL_RAW);
        block_on(tx.configure(&())).unwrap();
        block_on(rx.configure(&())).unwrap();
        let n = DUAL_RAW.format.payload_bytes as usize;
        assert_eq!(n, 39);
        let mut sent = std::collections::BTreeMap::new();
        let mut got = std::vec::Vec::new();
        let mut x = 0x1234_5678u32;
        for _ in 0..300 {
            let slot = block_on(tx.next_tx_slot());
            let payload: std::vec::Vec<u8> = (0..n).map(|_| { x ^= x << 13; x ^= x >> 17; x ^= x << 5; x as u8 }).collect();
            // every other block in parts, as the rack's group streaming sends it
            if slot.period % 2 == 0 {
                block_on(tx.tx(slot.slot, &payload)).unwrap();
            } else {
                block_on(tx.tx_begin(slot.slot)).unwrap();
                for chunk in payload.chunks(1 + slot.period as usize % 9) {
                    block_on(tx.tx_part(chunk)).unwrap();
                }
                block_on(tx.tx_end()).unwrap();
            }
            sent.insert(slot.period, payload);
            let mut buf = [0u8; MAX_PAYLOAD];
            while let Ok(m) = block_on(rx.rx(&mut buf)) {
                if m.partial_bits == 0 && m.crc_ok {
                    got.push((m.period, buf[..m.len].to_vec()));
                }
            }
        }
        assert!(got.len() > 250, "{} blocks back", got.len());
        for (p, b) in &got {
            assert_eq!(Some(b), sent.get(p), "period {p}");
        }
    }

    /// D49 S3: a block sent in parts (`tx_begin`, `tx_part` in pieces, `tx_end`) is the same
    /// bitstream as the block sent whole, short payloads padded the same way.
    #[test]
    fn a_frame_sent_in_parts_is_the_frame_sent_whole() {
        let q = |_| Loopback(Rc::new(RefCell::new(VecDeque::new())));
        let (mut whole, mut parts) = (StreamPhy::new(q(0), &DUAL), StreamPhy::new(q(1), &DUAL));
        let n = DUAL.format.payload_bytes as usize;
        for k in 0..40u32 {
            let len = if k % 5 == 4 { n - 3 } else { n };
            let payload: std::vec::Vec<u8> = (0..len).map(|i| (i as u32 * 37 + k * 11) as u8).collect();
            let s = block_on(whole.next_tx_slot()).slot;
            block_on(whole.tx(s, &payload)).unwrap();
            let s = block_on(parts.next_tx_slot()).slot;
            block_on(parts.tx_begin(s)).unwrap();
            for chunk in payload.chunks(1 + (k as usize % 7)) {
                block_on(parts.tx_part(chunk)).unwrap();
            }
            block_on(parts.tx_end()).unwrap();
        }
        let a: std::vec::Vec<u32> = whole.port().0.borrow().iter().copied().collect();
        let b: std::vec::Vec<u32> = parts.port().0.borrow().iter().copied().collect();
        assert!(a.len() > 300);
        assert_eq!(a, b);
    }

    /// The header block on the pins: filler, copy A (long preamble + sync), a pad, copy B
    /// (48 symbols + sync) ending at the block's end; the packet-handler spans that follow.
    #[test]
    fn packet_handler_header_layout_and_spans() {
        let h = PhHeader::FourLevel { interval: 375 };
        let mut fr = Framer::new(DUAL.format);
        let mut words = std::vec::Vec::new();
        h.push(&mut fr, &mut |w| words.push(w));
        fr.flush(&mut |w| words.push(w));
        let bit = |i: usize| (words[i / 32] >> (31 - i % 32)) & 1;
        let bits = |from: usize, n: usize| -> u64 { (from..from + n).fold(0u64, |a, i| (a << 1) | bit(i) as u64) };
        let sync = 0x08A2_A220u64;
        let b = DUAL.format.block_bits() as usize;
        let filler = (b - 161) % 4;
        assert_eq!(bits(b - 32, 32), sync, "copy B's sync ends the block");
        for i in 0..24 {
            assert_eq!(bits(b - 128 + 4 * i, 4), 0b1000, "copy B preamble at {i}");
        }
        assert_eq!(bit(b - 129), 0, "the pad");
        assert_eq!(bits(b - 161, 32), sync, "copy A's sync");
        for i in 0..(b - 161 - filler) / 4 {
            assert_eq!(bits(filler + 4 * i, 4), 0b1000, "copy A preamble at {i}");
        }
        if filler > 0 {
            assert_eq!(bits(0, filler), 0, "filler");
        }
        // 373 blocks for a copy-A lock plus its 129-bit lead, rounded up to bytes
        assert_eq!(h.copy_a_lead_bits(), 129);
        assert_eq!(b, 330);
        assert_eq!(h.span(330), (373 * 330 + 129 + 7) / 8);
        assert_eq!(h.span(330), 15403);
    }

    /// Every `interval` periods the transmitter sends the settle period and the packet-handler
    /// header instead of blocks: the receiver drops exactly those periods and keeps its lock.
    #[test]
    fn packet_handler_header_takes_one_period_and_keeps_the_lock() {
        static SHAPE: Shape = Shape {
            ph_header: PhHeader::FourLevel { interval: 24 },
            ..DUAL
        };
        // two copies + 2 pads + filler: one block
        let mut fr = Framer::new(DUAL.format);
        let mut words = 0;
        SHAPE.ph_header.push(&mut fr, &mut |_| words += 1);
        assert_eq!(words * 32 + fr.pending_bits(), DUAL.format.block_bits());

        let pipe = Loopback(Rc::new(RefCell::new(VecDeque::new())));
        let mut tx = StreamPhy::new(pipe.clone(), &SHAPE);
        let mut rx = StreamPhy::new(pipe, &SHAPE);
        block_on(tx.configure(&())).unwrap();
        block_on(rx.configure(&())).unwrap();
        let mut got = std::vec::Vec::new();
        for _ in 0..240 {
            let slot = block_on(tx.next_tx_slot());
            let payload = [slot.period as u8; 38];
            block_on(tx.tx(slot.slot, &payload)).unwrap();
            let mut buf = [0u8; 64];
            loop {
                match block_on(rx.rx(&mut buf)) {
                    // a header period comes out as the grid's block with a failed sync
                    Ok(m) if !m.crc_ok => assert!(SHAPE.ph_header.takes(m.period), "bad sync at period {}", m.period),
                    Ok(m) => got.push((m.period, buf[0])),
                    Err(PhyError::Timeout) => break,
                    Err(e) => panic!("{e:?}"),
                }
            }
        }
        for (period, first) in &got {
            assert_eq!(*first, *period as u8);
            assert!(!SHAPE.ph_header.takes(*period), "header period {period} came out as a block");
        }
        // the absolute period (all 32 bits, not just the low byte) must stay contiguous across
        // the header periods: the pack's keystream and playout are indexed by it
        for w in got.windows(2) {
            let (a, b) = (w[0].0, w[1].0);
            let taken = PhHeader::BLOCKS;
            assert!(b == a + 1 || (b == a + 1 + taken && (a + taken) % 24 == 12), "period jumped {a} -> {b}");
        }
        assert_eq!(SHAPE.ph_header.next_after(0), 12);
        assert_eq!(SHAPE.ph_header.next_after(12), 36);
        assert_eq!(SHAPE.ph_header.next_after(35), 36);
        assert!(got.iter().all(|(p, _)| *p < 240), "a period above the 240 sent: {:?}", got.iter().map(|g| g.0).max());
        // 240 periods, 10 headers of `BLOCKS` periods, acquisition after the first header, the
        // last block waits
        assert!(got.len() >= 240 - 10 * PhHeader::BLOCKS as usize - 25, "{} {:?}", got.len(), rx.deframer_stats());
        assert!(rx.locked());
        assert_eq!(rx.deframer_stats().unlocks, 0, "{:?}", rx.deframer_stats());
    }

    /// The pack's re-arm puts ~5 blocks of two-level garbage on the pins before each header
    /// (bit-continuous with the stream): the deframer must ride through garbage + header and be
    /// back on its grid at the first good block after, without unlocking.
    #[test]
    fn garbage_before_the_header_does_not_cost_the_lock() {
        static SHAPE: Shape = Shape {
            ph_header: PhHeader::FourLevel { interval: 96 },
            ..DUAL
        };
        let pipe = Loopback(Rc::new(RefCell::new(VecDeque::new())));
        let mut tx = StreamPhy::new(pipe.clone(), &SHAPE);
        let mut rx = StreamPhy::new(pipe.clone(), &SHAPE);
        block_on(tx.configure(&())).unwrap();
        block_on(rx.configure(&())).unwrap();
        let mut got = std::vec::Vec::new();
        let mut trace: std::vec::Vec<(u32, bool, u8, u32)> = std::vec::Vec::new();
        let mut seed = 0x1234_5678u32;
        for _ in 0..480 {
            let slot = block_on(tx.next_tx_slot());
            let payload = [slot.period as u8; 38];
            block_on(tx.tx(slot.slot, &payload)).unwrap();
            // the five periods before a header: replace what the framer wrote with garbage
            let to_header = SHAPE.ph_header.next_after(slot.period).wrapping_sub(slot.period);
            if (1..=5).contains(&to_header) {
                let mut q = pipe.0.borrow_mut();
                let n = q.len();
                for w in q.iter_mut().skip(n.saturating_sub(10)) {
                    seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5;
                    *w = seed;
                }
            }
            let mut buf = [0u8; 64];
            loop {
                match block_on(rx.rx(&mut buf)) {
                    Ok(m) if !m.crc_ok => trace.push((m.period, false, buf[0], rx.deframer_stats().unlocks)),
                    Ok(m) => {
                        trace.push((m.period, true, buf[0], rx.deframer_stats().unlocks));
                        got.push((m.period, buf[0]));
                    }
                    Err(PhyError::Timeout) => break,
                    Err(e) => panic!("{e:?}"),
                }
            }
        }
        for (period, first) in &got {
            // a garbage period can match the sync word by chance (the transport's tag rejects
            // it); every real block must carry its period
            let to_header = SHAPE.ph_header.next_after(*period).wrapping_sub(*period);
            if (1..=5).contains(&to_header) {
                continue;
            }
            if *first != *period as u8 {
                let i = trace.iter().position(|t| t.0 == *period && t.1).unwrap();
                std::println!("trace (period, sync ok, first byte, unlocks): {:?}", &trace[i.saturating_sub(40)..(i + 4).min(trace.len())]);
            }
            assert_eq!(*first, *period as u8, "period {period}");
        }
        // 480 periods, 5 headers, 6 garbage-or-header periods each, ~16 to acquire once
        let st = rx.deframer_stats();
        assert_eq!(st.unlocks, 0, "{st:?}");
        assert!(got.len() >= 480 - 5 * 7 - 17, "{} {:?}", got.len(), st);
    }

    /// A few-bit slip in the pin stream (what the Si4463's re-arm does) moves the grid without
    /// an unlock: the blocks after it come out with the right periods and payloads.
    #[test]
    fn a_small_bit_slip_moves_the_grid_without_unlocking() {
        /// A loopback that carries bits, so extra bits shift everything after them.
        #[derive(Clone)]
        struct BitPipe(Rc<RefCell<VecDeque<bool>>>);
        impl BitPort for BitPipe {
            type Error = Infallible;
            async fn write(&mut self, words: &[u32]) -> Result<(), Infallible> {
                let mut q = self.0.borrow_mut();
                for w in words {
                    for k in 0..32 {
                        q.push_back((w >> (31 - k)) & 1 == 1);
                    }
                }
                Ok(())
            }
            async fn read(&mut self, words: &mut [u32]) -> Result<usize, Infallible> {
                let mut q = self.0.borrow_mut();
                let mut n = 0;
                while n < words.len() && q.len() >= 32 {
                    let mut w = 0u32;
                    for _ in 0..32 {
                        w = (w << 1) | q.pop_front().unwrap() as u32;
                    }
                    words[n] = w;
                    n += 1;
                }
                Ok(n)
            }
        }
        for slip in [4usize, 1, 7] {
            let pipe = BitPipe(Rc::new(RefCell::new(VecDeque::new())));
            let mut tx = StreamPhy::new(pipe.clone(), &DUAL);
            let mut rx = StreamPhy::new(pipe.clone(), &DUAL);
            block_on(tx.configure(&())).unwrap();
            block_on(rx.configure(&())).unwrap();
            let mut got = std::vec::Vec::new();
            for n in 0..300 {
                if n == 150 {
                    // extra bits on the pins: everything after them shifts
                    let mut q = pipe.0.borrow_mut();
                    for _ in 0..slip {
                        q.push_back(false);
                    }
                }
                let slot = block_on(tx.next_tx_slot());
                let payload = [slot.period as u8; 38];
                block_on(tx.tx(slot.slot, &payload)).unwrap();
                let mut buf = [0u8; 64];
                loop {
                    match block_on(rx.rx(&mut buf)) {
                        Ok(m) if m.crc_ok => got.push((m.period, buf[0])),
                        Ok(_) => {}
                        Err(PhyError::Timeout) => break,
                        Err(e) => panic!("{e:?}"),
                    }
                }
            }
            for (period, first) in &got {
                assert_eq!(*first, *period as u8, "slip {slip}: period {period}");
            }
            let st = rx.deframer_stats();
            assert_eq!((st.unlocks, st.slips), (0, 1), "slip {slip}: {st:?}");
            assert!(got.len() >= 300 - 17 - 2, "slip {slip}: {} {st:?}", got.len());
        }
    }

    #[test]
    fn blocks_cross_the_phy_with_their_periods() {
        let pipe = Loopback(Rc::new(RefCell::new(VecDeque::new())));
        let mut tx = StreamPhy::new(pipe.clone(), &DUAL);
        let mut rx = StreamPhy::new(pipe, &DUAL);
        block_on(tx.configure(&())).unwrap();
        block_on(rx.configure(&())).unwrap();
        assert_eq!(tx.caps().bytes_per_second(Dir::Down), 38 * 1_000_000 / 333);
        assert_eq!(tx.max_frame_len(0), 38);

        let mut got = std::vec::Vec::new();
        for _ in 0..100 {
            let slot = block_on(tx.next_tx_slot());
            let payload = [slot.period as u8; 38];
            block_on(tx.tx(slot.slot, &payload)).unwrap();
            let mut buf = [0u8; 64];
            loop {
                match block_on(rx.rx(&mut buf)) {
                    Ok(m) => got.push((m.period, buf[0], m.crc_ok, m.sync_tick)),
                    Err(PhyError::Timeout) => break,
                    Err(e) => panic!("{e:?}"),
                }
            }
        }
        // Period 0 is the packet-handler header; acquisition after it takes ~16 blocks, and
        // the last block waits for the next sync word.
        assert!(got.len() >= 100 - 17, "{}", got.len());
        for (period, first, crc_ok, tick) in &got {
            assert_eq!(*first, *period as u8);
            assert!(*crc_ok && *tick);
        }
        assert!(rx.locked());
        assert_eq!(rx.deframer_stats().unlocks, 0);
        assert_eq!(block_on(tx.tx(1, &[0; 8])), Err(PhyError::Frame));
        assert_eq!(block_on(tx.tx(0, &[0; 39])), Err(PhyError::Frame));
    }
}
