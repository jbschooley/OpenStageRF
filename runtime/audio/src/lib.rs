// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![allow(async_fn_in_trait)]

//! The audio pump (`PLATFORM_PLAN.md` A7, step B2).
//!
//! Rack side: [`TxPump`] reads one block per mix from an
//! [`AudioSource`], encodes it into the transport block, and hands the
//! PHY a frame.  On a stream PHY a frame is one block; on a packet PHY it
//! is [`FrameLayout::blocks_per_frame`] consecutive blocks with a period
//! header (`osrf_audio::frame`).
//!
//! Pack side, two tasks so a slow decode can never stall the radio drain
//! (the topology the MIDI runtime uses for diversity):
//!
//! * [`RxRadio`]: drains one PHY branch, splits frames into blocks, pushes
//!   `(period, bytes)` into a [`BlockChannel`].  One per diversity branch.
//! * [`RxAudio`]: paced by the [`AudioSink`]; each block period it drains
//!   the channel into the [`Receiver`]'s jitter buffer, asks the
//!   [`Playout`] which period is due, takes it (decoded or concealed) and
//!   writes it to the sink.
//!
//! Once a second the rack's block is a [`Beacon`] (plan §4.3a):
//! fingerprint, salt, mode and layout in the clear with a keyed tag; a
//! [`Labels`] block carries the mix names (in band every 0.2-0.6 s, else
//! every ten seconds).  A pack with a
//! [`KeyLookup`] uses the beacon to pick the key and salt this rack runs
//! on and to notice a mode or layout change ([`ControlEvent`]).
//!
//! Everything is a `step` function plus a `run` loop around it, so the
//! host tests drive the steps against the simulator PHY with no executor.

#[cfg(test)]
extern crate std;

pub mod dac_ring;
pub mod profile_scan;
pub use profile_scan::{ProfileScan, ScanAction, ScanConfig};
use embassy_futures::select::{select, Either};
use embassy_sync::blocking_mutex::raw::{CriticalSectionRawMutex, RawMutex};
use embassy_sync::blocking_mutex::Mutex as BlockingMutex;
use embassy_sync::waitqueue::AtomicWaker;
use embassy_sync::channel::{Channel, Receiver as ChanRx, Sender as ChanTx};
use osrf_crypto::StreamKind;
use osrf_audio::control::{self, Announcement, Assembler, Beacon, Control, Kind, Labels};
use osrf_audio::frame::{blocks, FrameBuilder, FrameLayout};
use osrf_audio::input::{ChannelBlock, ChannelSource, PolledSource, SILENT_CHANNEL};
use osrf_audio::io::{AudioSink, MixFeed};
use osrf_audio::playout::Playout;
use osrf_audio::rate::RateMatcher;
use osrf_audio::{
    check_block, open_key, BlockPlan, CheckIn, CheckOut, DecodeJob, EncodedBlock, MixBlock, Outcome, PlanEntry, Receiver,
    StreamKey, TakeBegin, Transmitter, GENERATIONS, GROUPS_PER_BLOCK, MAX_BLOCK_BYTES, MAX_MIXES,
};
use osrf_link_mode::profiles::ProfileId;
use osrf_link_mode::radio::RadioProfileId;
use osrf_link_mode::{LinkMode, Width};
use osrf_codec::{Decoder, Encoder};
use osrf_crypto::KEY_LEN;
use osrf_link_mode::Listen;
use osrf_phy_api::{DropSchedule, Phy, PhyError, PhyKind};
use osrf_audio::plc::Plc;

/// Blocks a capture task has read from its DMA, on their way to the
/// rack's router.  Deep enough that the pump's own timing never stalls
/// the capture: on a packet PHY the pump is away for a whole frame's
/// transmission (22 blocks, ~7 ms, on the SX1262 bench), and a full
/// channel stalls the capture's I2S state machine, losing audio.  Four
/// held 22 % of the audio on the bench (2026-09-13); two frames' worth
/// with margin holds all of it.
pub const CAPTURE_DEPTH: usize = 48;
/// One captured block with its place in the capture's own clock: `seq`
/// counts every block the DMA delivered, dropped or not.
#[derive(Clone, Copy)]
pub struct CaptureBlock<const N: usize> {
    pub seq: u32,
    pub ch: [ChannelBlock; N],
}

pub type CaptureChannel<M, const N: usize> = Channel<M, CaptureBlock<N>, CAPTURE_DEPTH>;
pub type CaptureSender<'a, M, const N: usize> = ChanTx<'a, M, CaptureBlock<N>, CAPTURE_DEPTH>;

/// A capture drained by its own task into a [`CaptureChannel`], seen by
/// the router as a [`PolledSource`]: the capture never misses a DMA
/// buffer, and the rate matcher can ask what has arrived without
/// waiting.  `channels` is how many of the `N` the capture fills.
pub struct CaptureQueue<'a, M: RawMutex, const N: usize> {
    rx: ChanRx<'a, M, CaptureBlock<N>, CAPTURE_DEPTH>,
    channels: usize,
    last_seq: Option<u32>,
}

impl<'a, M: RawMutex, const N: usize> CaptureQueue<'a, M, N> {
    pub fn new(rx: ChanRx<'a, M, CaptureBlock<N>, CAPTURE_DEPTH>, channels: usize) -> Self {
        CaptureQueue {
            rx,
            channels: channels.min(N),
            last_seq: None,
        }
    }
}

impl<'a, M: RawMutex, const N: usize> ChannelSource for CaptureQueue<'a, M, N> {
    type Error = core::convert::Infallible;
    fn channels(&self) -> usize {
        self.channels
    }
    async fn read_channels(&mut self, out: &mut [ChannelBlock]) -> Result<(), Self::Error> {
        let b = self.rx.receive().await;
        let n = self.channels.min(out.len());
        out[..n].copy_from_slice(&b.ch[..n]);
        self.last_seq = Some(b.seq);
        Ok(())
    }
    fn sequence(&self) -> Option<u32> {
        self.last_seq
    }
}

impl<'a, M: RawMutex, const N: usize> PolledSource for CaptureQueue<'a, M, N> {
    fn try_read_channels(&mut self, out: &mut [ChannelBlock]) -> Result<bool, Self::Error> {
        match self.rx.try_receive() {
            Ok(b) => {
                let n = self.channels.min(out.len());
                out[..n].copy_from_slice(&b.ch[..n]);
                self.last_seq = Some(b.seq);
                Ok(true)
            }
            Err(_) => Ok(false),
        }
    }
}

/// The capture task's loop: read blocks from a source forever and queue
/// them, numbered.  A full queue drops the block rather than stalling
/// the DMA (which would lose audio silently and stop the capture's clock);
/// the consumer sees the gap in the sequence.  Spawn one per capture with
/// the board's DMA source.
pub async fn capture_loop<S: ChannelSource, M: RawMutex, const N: usize>(
    mut source: S,
    tx: CaptureSender<'_, M, N>,
) -> ! {
    let n = source.channels().min(N);
    let mut seq = 0u32;
    loop {
        let mut b = CaptureBlock {
            seq,
            ch: [SILENT_CHANNEL; N],
        };
        let _ = source.read_channels(&mut b.ch[..n]).await;
        seq = seq.wrapping_add(1);
        let _ = tx.try_send(b);
    }
}

/// Blocks queued for a playback task: the DAC's DMA is one block deep
/// (the PIO FIFO holds 83 µs), so the audio task must not wait on it
/// between blocks; a task at higher priority drains this queue into the
/// sink while the audio task decodes the next block.
pub const PLAYBACK_DEPTH: usize = 4;
pub type PlaybackChannel<M> = Channel<M, MixBlock, PLAYBACK_DEPTH>;

/// The audio task's end of a [`PlaybackChannel`]: an [`AudioSink`] that
/// returns as soon as the block is queued.
pub struct ChannelSink<'a, M: RawMutex> {
    tx: ChanTx<'a, M, MixBlock, PLAYBACK_DEPTH>,
}

impl<'a, M: RawMutex> ChannelSink<'a, M> {
    pub fn new(tx: ChanTx<'a, M, MixBlock, PLAYBACK_DEPTH>) -> Self {
        ChannelSink { tx }
    }
}

impl<'a, M: RawMutex> AudioSink for ChannelSink<'a, M> {
    type Error = core::convert::Infallible;
    async fn write_block(&mut self, block: &MixBlock) -> Result<(), Self::Error> {
        self.tx.send(*block).await;
        Ok(())
    }
}

/// The playback task's loop: write every queued block to the real sink.
pub async fn playback_loop<K: AudioSink, M: RawMutex>(
    mut sink: K,
    rx: ChanRx<'_, M, MixBlock, PLAYBACK_DEPTH>,
) -> ! {
    loop {
        let b = rx.receive().await;
        let _ = sink.write_block(&b).await;
    }
}

/// One received block on its way from a radio task to the audio task.
#[derive(Clone, Copy)]
pub struct RxBlock {
    pub period: u32,
    pub len: u8,
    pub bytes: [u8; MAX_BLOCK_BYTES],
    pub branch: u8,
    /// 0: the whole block.  Otherwise the block is still arriving and these are its first
    /// `partial_bits` bits (D49 S2; the whole block follows).
    pub partial_bits: u16,
    /// The radio's RSSI handed up with the block (`RxMeta::rssi_dbm`: one level per block, the
    /// Si4463 stream PHY's latest sample), if any.  Used only to set which radio a paired
    /// take's tie goes to ([`RssiPref`]).
    pub rssi_dbm: Option<i16>,
}

/// Diversity: which radio a paired take's tie goes to (ties go to the
/// preferred radio, the only place the preference may enter), from each radio's per-block
/// RSSI (per block, never per symbol): each radio's level averaged over its
/// blocks (an exponential average over [`RSSI_AVG_SHIFT`] blocks), and the tie moving to the
/// other radio once its average is [`RSSI_HYSTERESIS_DB`] above the preferred one's.  It never
/// chooses a copy outright and never chooses bits: a copy that decodes better, or whose tag
/// passes where the other's fails, plays whatever the RSSI says.  Until both radios have
/// handed up a level (a PHY with no RSSI), and while the pack streams
/// (`RxAudio::note_streaming`), the tie goes to the runtime's preferred branch (the radio
/// whose partials stream) instead.
#[derive(Clone, Copy, Debug)]
pub struct RssiPref {
    /// Each radio's average, dBm << 16.
    avg: [Option<i32>; 2],
    pref: u8,
}
/// The average's span: 4096 blocks, ~1.4 s at the 333 us block (an exponential average,
/// weight 1/4096 per block).
pub const RSSI_AVG_SHIFT: u32 = 12;
/// How far (dB) the other radio's average must be above the preferred one's for the tie to
/// move to it.
pub const RSSI_HYSTERESIS_DB: i32 = 3;
impl RssiPref {
    pub const fn new() -> Self {
        RssiPref { avg: [None; 2], pref: 0 }
    }
    /// A block from `branch` came with `dbm`.
    pub fn note(&mut self, branch: u8, dbm: i16) {
        let i = (branch & 1) as usize;
        let x = (dbm as i32) << 16;
        self.avg[i] = Some(match self.avg[i] {
            None => x,
            Some(a) => a + ((x - a) >> RSSI_AVG_SHIFT),
        });
        if let (Some(p), Some(o)) = (self.avg[self.pref as usize], self.avg[1 - self.pref as usize]) {
            if o > p + (RSSI_HYSTERESIS_DB << 16) {
                self.pref = 1 - self.pref;
            }
        }
    }
    /// The radio ties go to, once both have a level.
    pub fn preferred(&self) -> Option<u8> {
        (self.avg[0].is_some() && self.avg[1].is_some()).then_some(self.pref)
    }
    /// Each radio's average, dBm (rounded down).
    pub fn average_dbm(&self) -> [Option<i16>; 2] {
        self.avg.map(|a| a.map(|a| (a >> 16) as i16))
    }
}
/// Takes in a row that did not stream before the ties leave the streamed radio for the RSSI's
/// (`RxAudio::note_streaming`): 48 periods, 16 ms.
pub const TIE_UNSTREAMED_TAKES: u16 = 48;
/// Bench, a diversity pack: the RSSI's radio paired takes' ties go to (0, 1; 0xFF while
/// streaming, when they go to the streamed radio, or before both radios handed up an RSSI) and
/// how many times the ties moved to the RSSI's radio ([`RssiPref`]).
pub static TIE_PREF: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0xFF);
pub static TIE_PREF_MOVES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Depth of the radio → audio handoff.  A packet PHY delivers a whole
/// frame of blocks at once, so this must hold at least one frame per
/// branch; two frames of the largest layout is plenty.
/// How a pack hides lost blocks: 0 = the codec's own output only (silence for the
/// sub-band codecs since 2026-10-11), 1 = [`osrf_audio::plc::Plc`] on the played audio
/// with pitch-period repetition (cross-fade back, fade-in after a dropout), 2 = the same with
/// [`osrf_audio::plc::Style::Mute`] (what ships since 2026-10-11), 3 = with
/// [`osrf_audio::plc::Style::RepeatLong`].  A bench switch so they can be compared by ear;
/// the profile sets it from `OSRF_PACK_PLC`.
pub static PLC_MODE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(2);

/// The output concealment's style for [`PLC_MODE`].
fn plc_style() -> osrf_audio::plc::Style {
    match PLC_MODE.load(core::sync::atomic::Ordering::Relaxed) {
        1 => osrf_audio::plc::Style::Repeat,
        3 => osrf_audio::plc::Style::RepeatLong,
        _ => osrf_audio::plc::Style::Mute,
    }
}

/// Bench: discontinuities in the played audio (a click in the data, as opposed to one made
/// after the samples): a second difference far above the previous block's largest, which for
/// a tone is within 20 % of its peak curvature whichever part of the cycle the block covers.
/// The codec's noise on a 440 Hz tone at -1 dBFS reaches 6.5x the block's largest, so the
/// bar is 8x.  Count, and the last eight as (period, second difference, channel << 8 |
/// index, lost flag).
pub static STEP_EVENTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: run the step detector at all (the profile sets it from `OSRF_PACK_STEPS=1`); it
/// costs ~10k cycles a block on the pack, a sixth of the core (2026-09-28).
pub static STEP_PROBE_ON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Bench: the largest (second difference / previous block's largest) × 100 since the last read.
pub static STEP_RATIO_MAX: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static STEP_LAST: [[core::sync::atomic::AtomicU32; 4]; 8] = [const { [const { core::sync::atomic::AtomicU32::new(0) }; 4] }; 8];
fn step_check(prev: &MixBlock, out: &MixBlock, period: u32, lost: bool) {
    const N: usize = osrf_audio::GROUPS_PER_BLOCK * osrf_codec::GROUP;
    let mut worst = (0i64, 0usize, 0usize, 1i64); // |d2|, channel, index, previous block's largest |d2|
    for (ch, (p, o)) in [(&prev.left, &out.left), (&prev.right, &out.right)].into_iter().enumerate() {
        let at = |b: &[[i32; osrf_codec::GROUP]; osrf_audio::GROUPS_PER_BLOCK], n: usize| b[n / osrf_codec::GROUP][n % osrf_codec::GROUP] as i64;
        // the previous block's curvature envelope
        let mut env = 1i64;
        for n in 2..N {
            env = env.max((at(p, n) - 2 * at(p, n - 1) + at(p, n - 2)).abs());
        }
        let (mut a, mut b) = (at(p, N - 2), at(p, N - 1));
        for n in 0..N {
            let v = at(o, n);
            let d2 = (v - 2 * b + a).abs();
            if d2 * worst.3 > worst.0 * env {
                worst = (d2, ch, n, env);
            }
            a = b;
            b = v;
        }
    }
    let ratio = (worst.0 * 100 / worst.3) as u32;
    STEP_RATIO_MAX.fetch_max(ratio, core::sync::atomic::Ordering::Relaxed);
    // eight times the tone's curvature, and not just noise floor
    if worst.0 > 8 * worst.3 && worst.0 > 20_000 {
        let k = STEP_EVENTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed) as usize % 8;
        STEP_LAST[k][0].store(period, core::sync::atomic::Ordering::Relaxed);
        STEP_LAST[k][1].store(worst.0.min(u32::MAX as i64) as u32, core::sync::atomic::Ordering::Relaxed);
        STEP_LAST[k][2].store(((worst.1 as u32) << 8) | worst.2 as u32, core::sync::atomic::Ordering::Relaxed);
        STEP_LAST[k][3].store(lost as u32, core::sync::atomic::Ordering::Relaxed);
    }
}

/// Bench: cycles of the pack's audio step by piece (DWT, nested interrupts included):
/// the result's PLC, the peak + step probes, the sink send's poll time, the collect's poll
/// time, and the produce (take) proper.
pub static STEP_PLC_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static STEP_PROBE_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static STEP_SEND_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static STEP_SEND_POLLS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static STEP_COLLECT_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static STEP_COLLECT_POLLS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static STEP_DRAIN_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Periods the arrival-driven path may have out to the stage at once.
const AD_DEPTH: usize = 8;
/// Bench, arrival-driven path: blocks handed to the stage on arrival, periods the sink side
/// had to hand over itself (lost, or arrived after they were due), cursor restarts after a
/// playout jump, and arrival events.
pub static AD_AHEAD: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static AD_LATE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static AD_RESTARTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static AD_ARRIVALS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: sink-side steps (one per block written), and the misses by phase in the 750-period
/// header cycle (8 buckets of 94 periods).
pub static DAC_SIDE_STEPS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Whole blocks a radio task offered the audio task (taken or dropped for a full channel): the
/// pack watchdog's "there was something to process" (`osrf_app_audio_link::pack_watch`).
pub static RX_BLOCKS_OFFERED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static DAC_SIDE_MISS_PHASE: [core::sync::atomic::AtomicU32; 8] = [const { core::sync::atomic::AtomicU32::new(0) }; 8];
/// Bench: the last four misses: period due, queue head period, queue length, newest arrival.
pub static DAC_SIDE_MISS_LAST: [[core::sync::atomic::AtomicU32; 4]; 4] = [const { [const { core::sync::atomic::AtomicU32::new(0) }; 4] }; 4];
/// Bench: sink-side miss bursts (consecutive periods missed count as one): the first period
/// due and the burst's length so far (the period is the time: 3013 a second), 16 deep, newest at
/// `DAC_MISS_BURSTS_N % 16`.
pub static DAC_MISS_BURSTS: [[core::sync::atomic::AtomicU32; 3]; 16] = [const { [const { core::sync::atomic::AtomicU32::new(0) }; 3] }; 16];
pub static DAC_MISS_BURSTS_N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// The least margin (periods the newest arrival is past the one the sink takes) since the last
/// swap, at the moment each block is taken for the DAC: 0 is a block that arrived just in
/// time, negative a miss.  What the pack's DAC trim holds at a block of margin: measured
/// where the misses happen, whatever made that period late (a header, a beacon, the decode).
pub static DAC_MARGIN_MIN: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(i32::MAX);
/// Bench: when (DWT cycles) each period's block reached the audio task, by period % 64, and
/// how old the blocks were (cycles) when the sink side took them for the DAC: sum, count,
/// least and most since the last swap.  The pack's latency from arrival to its first sample
/// playing is this age plus the ring's take-to-start, which the board knows.
static ARRIVAL_CYC: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(0) }; 64];
/// The period whose whole block last reached the audio task, by period % 64 (`on_block`): the
/// sink side tells a block that came but was not decoded in time (a timing miss, which the DAC
/// trim answers with slack) from one that never came (an outage, which it must not).
static ARRIVED_PERIOD: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(u32::MAX) }; 64];
/// Bench: when (DWT cycles) each period's last bit came off the radio, by period % 64, as a
/// bit-stream PHY reports it ([`osrf_phy_api::RX_LAST_BIT_AGE_CYC`]); and the receive side's
/// share (cycles: sums >> 4, count, least, most of radio to audio task) with the part up to
/// the PHY handing the block to the radio task.  Zero count: the PHY does not report it.
static AIR_CYC: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(0) }; 64];
/// Bench: the period each `AIR_CYC` slot holds; and, at the sink side's take, from the block's
/// last bit on air to the take (us: sum, count, least, most) and the takes with no air time for
/// their period yet (taken before the whole block was handed up).  The same reference in a
/// streaming and a whole-block build: the Mac chain's per-run offsets scatter too much to
/// compare them (2026-10-02).
static AIR_PERIOD: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(u32::MAX) }; 64];
pub static AIR_TO_TAKE_US: [core::sync::atomic::AtomicU32; 4] = [
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(u32::MAX),
    core::sync::atomic::AtomicU32::new(0),
];
pub static AIR_TO_TAKE_NONE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Cycles of `dwt()` per microsecond, for the bench figures: the board sets it from its
/// clock (200 MHz unless built for another).
pub static CYC_PER_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(200);
fn cyc_us(c: u32) -> u32 {
    c / CYC_PER_US.load(core::sync::atomic::Ordering::Relaxed).max(1)
}
fn note_air_take(period: u32) {
    use core::sync::atomic::Ordering::Relaxed;
    if AIR_PERIOD[period as usize % 64].load(Relaxed) != period {
        AIR_TO_TAKE_NONE.fetch_add(1, Relaxed);
        // taken before its block came off the air: timed when the block does (`note_air`)
        TAKE_EARLY_CYC[period as usize % 64].store(dwt(), Relaxed);
        TAKE_EARLY_PERIOD[period as usize % 64].store(period, Relaxed);
        return;
    }
    let us = cyc_us(dwt().wrapping_sub(AIR_CYC[period as usize % 64].load(Relaxed)));
    if us < 100_000 {
        DAC_AIR_SUM_US.fetch_add(us, Relaxed);
        DAC_AIR_N.fetch_add(1, Relaxed);
        AIR_TO_TAKE_US[0].fetch_add(us, Relaxed);
        AIR_TO_TAKE_US[1].fetch_add(1, Relaxed);
        AIR_TO_TAKE_US[2].fetch_min(us, Relaxed);
        AIR_TO_TAKE_US[3].fetch_max(us, Relaxed);
    }
}
/// The same, summed (us) and counted for the DAC trim since its last swap (take the count
/// first): the mean it fits the clocks' difference to (`DacTrim::set_air_to_take`).
/// Bench, a diversity pack: how much later the second radio's whole copy of a period arrived
/// than the first's (us): sum, count, most, and how many periods radio A's copy came first.
pub static BRANCH_SKEW: [core::sync::atomic::AtomicU32; 4] = [const { core::sync::atomic::AtomicU32::new(0) }; 4];
/// A diversity pack: the periods whose played copy was radio B's (branch 1; of two identical
/// copies, the one offered first), counted after each take (`note_branch`): the walk trace's
/// per-second "from radio B".
pub static PLAYED_FROM_B: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// The sink side: groups of decoded (not lost) blocks whose peak before the gain was at most
/// [`QUIET_PEAK`], counted as they go out (`DacSide::post`): the walk trace's per-second "silent
/// blocks", digital silence from the rack.  Never reset.
pub static OUT_QUIET_GROUPS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// -90 dBFS of the codec's 2^23 full scale.  Digital silence does not decode to exact zeros: the
/// codec's idle noise peaks at 11-36 on the high-quality and max presets, 29-30 on hf_a/hf_c,
/// but 350-1014 on the other standard presets (host check, 2026-11-06), so on those modes it
/// reads as audio.  The rack's input noise was about -80 dBFS (bench 2026-10-27).
pub const QUIET_PEAK: u32 = 256;
static BRANCH_SEEN: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(u32::MAX) }; 64];
static BRANCH_SEEN_CYC: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(0) }; 64];
fn note_branch_skew(period: u32, branch: u8) {
    use core::sync::atomic::Ordering::Relaxed;
    let i = period as usize % 64;
    let tag = (period & 0x7FFF_FFFF) | ((branch as u32 & 1) << 31);
    let seen = BRANCH_SEEN[i].load(Relaxed);
    if seen != u32::MAX && seen & 0x7FFF_FFFF == period & 0x7FFF_FFFF && seen != tag {
        let us = cyc_us(dwt().wrapping_sub(BRANCH_SEEN_CYC[i].load(Relaxed)));
        if us < 100_000 {
            BRANCH_SKEW[0].fetch_add(us, Relaxed);
            BRANCH_SKEW[1].fetch_add(1, Relaxed);
            BRANCH_SKEW[2].fetch_max(us, Relaxed);
            if seen >> 31 == 0 {
                BRANCH_SKEW[3].fetch_add(1, Relaxed);
            }
        }
        BRANCH_SEEN[i].store(u32::MAX, Relaxed);
    } else {
        BRANCH_SEEN_CYC[i].store(dwt(), Relaxed);
        BRANCH_SEEN[i].store(tag, Relaxed);
    }
}
pub static DAC_AIR_SUM_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static DAC_AIR_N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Takes before their block's last bit was on the air, by period % 64 (when, and the period):
/// the sink side running ahead of the arrivals.  Such a take has no air time at the take; its
/// block's air time, when it comes (`note_air`), gives it one, negative: summed (us, as a
/// magnitude) and counted for the DAC trim with the others (`take_air_to_take_mean`).  Until
/// 2026-10-15 these takes went uncounted, so a sink side a period ahead of the arrivals left
/// the trim with no air time at all and it held the clocks' difference with every take early:
/// the pack played concealment for tens of seconds to minutes (bench, packs near the rack's
/// range; host simulation `pack_runtime_dac_ahead`).
static TAKE_EARLY_CYC: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(0) }; 64];
static TAKE_EARLY_PERIOD: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(u32::MAX) }; 64];
pub static DAC_AIR_EARLY_SUM_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static DAC_AIR_EARLY_N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// A block's last bit came off the air at `air_cyc` (`dwt()` cycles): if the sink side took
/// its period before that, that take's air-to-take time, negative, for the trim.
pub fn note_air(period: u32, air_cyc: u32) {
    use core::sync::atomic::Ordering::Relaxed;
    let i = period as usize % 64;
    if TAKE_EARLY_PERIOD[i].load(Relaxed) != period {
        return;
    }
    TAKE_EARLY_PERIOD[i].store(u32::MAX, Relaxed);
    let early = air_cyc.wrapping_sub(TAKE_EARLY_CYC[i].load(Relaxed));
    // a block more than 20 ms after its take is not this timeline's (a stream that restarted)
    let us = cyc_us(early);
    if early < u32::MAX / 2 && us < 20_000 {
        DAC_AIR_EARLY_SUM_US.fetch_add(us, Relaxed);
        DAC_AIR_EARLY_N.fetch_add(1, Relaxed);
    }
}
/// The mean air-to-take time (us) of the takes since the last call, the early ones (negative)
/// included, for `DacTrim::set_air_to_take`; `None` with none.
pub fn take_air_to_take_mean() -> Option<i32> {
    use core::sync::atomic::Ordering::Relaxed;
    let n = DAC_AIR_N.swap(0, Relaxed);
    let sum = DAC_AIR_SUM_US.swap(0, Relaxed);
    let en = DAC_AIR_EARLY_N.swap(0, Relaxed);
    let esum = DAC_AIR_EARLY_SUM_US.swap(0, Relaxed);
    let total = n + en;
    (total > 0).then(|| ((sum as i64 - esum as i64) / total as i64) as i32)
}
static AIR_SET: [core::sync::atomic::AtomicBool; 64] = [const { core::sync::atomic::AtomicBool::new(false) }; 64];
pub static RX_AIR_TO_TASK_SUM: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static RX_AIR_TO_PHY_SUM: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static RX_AIR_N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static RX_AIR_MIN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);
pub static RX_AIR_MAX: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static RX_AIR_TO_PHY_LAST: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: the take age (cycles >> 4, sum and count) by quarter of the beacon interval the
/// period sits in: a sawtooth across the quarters is the beacon's one-block hole in the audio.
pub static DAC_TAKE_AGE_BY_QUARTER: [core::sync::atomic::AtomicU32; 4] = [const { core::sync::atomic::AtomicU32::new(0) }; 4];
pub static DAC_TAKE_AGE_BY_QUARTER_N: [core::sync::atomic::AtomicU32; 4] = [const { core::sync::atomic::AtomicU32::new(0) }; 4];
/// Bench (D49 S2a): when (DWT cycles) our mix's group 0 and group 3 of each period were whole
/// in a partial block, by period % 64, and how long before the whole block's arrival they
/// were (cycles >> 4 sums, count): what decoding per group can win.
static GROUP_CYC: [[core::sync::atomic::AtomicU32; 2]; 64] = [const { [const { core::sync::atomic::AtomicU32::new(0) }; 2] }; 64];
static GROUP_SET: [core::sync::atomic::AtomicU8; 64] = [const { core::sync::atomic::AtomicU8::new(0) }; 64];
pub static GROUP_LEAD_SUM: [core::sync::atomic::AtomicU32; 2] = [const { core::sync::atomic::AtomicU32::new(0) }; 2];
pub static GROUP_LEAD_N: [core::sync::atomic::AtomicU32; 2] = [const { core::sync::atomic::AtomicU32::new(0) }; 2];
pub static PARTIALS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// D49 S2: decode a block a group at a time while it arrives and hand the groups to the sink
/// side as they are decoded (play before verify).  Set by the profile; needs the split sink
/// side and a PHY that hands up blocks still arriving.
pub static STREAM_ON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// The DAC trim on a streamed block's first group (its push time) rather than its whole block:
/// what moves the DAC earlier.  Off, streaming changes nothing about the DAC's place (a
/// stable regime to measure the streaming in, D49).
pub static STREAM_TRIM_EARLY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Streaming on or off at run time (`STREAM_ON` and `STREAM_TRIM_EARLY` together), between
/// steps: a pack that streams only some link modes (`LinkMode::streams_play`) calls it at a
/// mode switch.  Safe between steps: a block already streamed in part keeps its record and its
/// take sends the rest of its groups (or redoes it) as before, whichever way streaming is now;
/// partials still in the channel are not streamed once it is off.  Off, the radios' partials
/// are paused (`osrf_phy_api::PARTIALS_PAUSED`, as when the receiver cannot speculate); on,
/// they stay paused until a take finds the receiver able to stream again.
pub fn set_streaming(on: bool) {
    use core::sync::atomic::Ordering::Relaxed;
    osrf_phy_api::PARTIALS_PAUSED.store(true, Relaxed);
    STREAM_ON.store(on, Relaxed);
    STREAM_TRIM_EARLY.store(on, Relaxed);
}
/// Bench: blocks streamed, redone after their check changed a group, taken by the sink side
/// in part, and groups that came after the output had reached them (or never came).
pub static STREAM_BLOCKS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static STREAM_REDOS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static STREAM_PART_TAKES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static STREAM_LATE_GROUPS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: blocks whose whole copy arrived with none of them streamed (they reach the sink
/// side a block's air time later than a streamed one).
pub static STREAM_WHOLE_ONLY: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: per period % 64, the most payload bits a partial of it brought to the audio task and
/// what streaming last made of it (1 not the cursor's period, 2 no room, 3 the receiver said
/// no, 4 no group whole yet, 5 streamed; 0 no partial reached it); the last eight whole-only
/// blocks as (period % 65536) << 16 | bits << 3 | reason; partials the radio side held back
/// for want of room.
static STREAM_PART_BITS: [core::sync::atomic::AtomicU16; 64] = [const { core::sync::atomic::AtomicU16::new(0) }; 64];
static STREAM_REASON: [core::sync::atomic::AtomicU8; 64] = [const { core::sync::atomic::AtomicU8::new(0) }; 64];
pub static STREAM_WHOLE_ONLY_LAST: [core::sync::atomic::AtomicU32; 8] = [const { core::sync::atomic::AtomicU32::new(0) }; 8];
pub static STREAM_RADIO_HELD: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: blocks taken whole-only by phase in the 750-period packet-handler header cycle, in
/// 30-period bins; and the beacon handling's cycles (most, total, count).
pub static STREAM_WHOLE_ONLY_PHASE: [core::sync::atomic::AtomicU32; 25] = [const { core::sync::atomic::AtomicU32::new(0) }; 25];
/// Bench: the board's codec bus is busy (a trim write); whole-only blocks taken while it is,
/// or within 10 ms after.
pub static CODEC_BUS_BUSY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub static CODEC_BUS_DONE_CYC: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static STREAM_WHOLE_ONLY_NEAR_BUS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static BEACON_CYCLES: [core::sync::atomic::AtomicU32; 3] = [const { core::sync::atomic::AtomicU32::new(0) }; 3];
/// Bench: the streaming path's last STREAM_EV_LEN events (cycles, kind, period, detail, decode cursor, stream
/// record's period), frozen 40 periods into a sink-side miss burst (or as TRACE_AT_* say)
/// once 600 000 events (~60 s) are in.  Kinds: 1 partial
/// received, 2 whole received, 3 partial drained, 4 whole drained, 5 stream start (detail:
/// groups first << 4 | end), 6 take (detail: lost), 7 the freeze, 8 stream record replaced
/// (detail: old period), 9 take start, 10 / 11 before / after the yield ahead of a
/// speculation, 12 / 13 codec bus write start / end, 14 no room to stream (detail:
/// decode-ahead entries << 8 | decoder core free << 4 | link has room), 15 groups pushed to
/// the link (detail: first << 4 | end), 16 a push that made no entry (detail: queue length
/// << 8 | first << 4 | end), 17 the sink side due to take a period, 18 a sink-side timing
/// miss (detail: queue length << 16 | queue head's period low bits).
pub static STREAM_EV: [[core::sync::atomic::AtomicU32; 4]; STREAM_EV_LEN] = [const { [const { core::sync::atomic::AtomicU32::new(0) }; 4] }; STREAM_EV_LEN];
pub const STREAM_EV_LEN: usize = 128;
/// Bench: freeze the trace at a streamed block's link entry made by all its groups at once
/// (a block that began streaming late), not at a sink miss.
pub static TRACE_AT_WHOLE_ENTRY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Bench: freeze the trace at the first sink miss rather than 40 periods into a miss burst.
pub static TRACE_AT_FIRST_MISS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Bench: freeze the trace at a take, or a streamed group (`freeze_trace_low`), with under
/// 60 us of slack while the output is heard (the rare ~150 us processing dips, 2026-10-03).
pub static TRACE_AT_LOW_SLACK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Bench: the last eight redos: side info differed (bit 24), the first group that differed
/// (bits 16-23, 0xFF none), how (bits 8-15: 1 the check's is concealed, 2 the speculation's
/// was, 3 both decoded and differ), and the groups speculated (low byte).
pub static REDO_WHY: [core::sync::atomic::AtomicU32; 8] = [const { core::sync::atomic::AtomicU32::new(0) }; 8];
pub static REDO_WHY_N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: freeze the streaming trace here (kind 7, detail 4 + the margin) if
/// `TRACE_AT_LOW_SLACK` is set and the output is heard; the board's low-margin hook.
pub fn freeze_trace_low(margin_us: i32) {
    use core::sync::atomic::Ordering::Relaxed;
    if TRACE_AT_LOW_SLACK.load(Relaxed) && !OUTPUT_HOLD.load(Relaxed) && !STREAM_EV_FROZEN.load(Relaxed) {
        stream_ev(7, 0, 4 | ((margin_us.clamp(-1000, 1000) + 1000) as u32) << 8, None, None);
        STREAM_EV_FROZEN.store(true, Relaxed);
    }
}
pub static STREAM_EV_N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static STREAM_EV_FROZEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Bench: an event from outside the runtime into the streaming trace (12 / 13: the codec bus
/// write starts / ends).
pub fn bench_ev(kind: u32, detail: u32) {
    stream_ev(kind, 0, detail, None, None);
}
fn stream_ev(kind: u32, period: u32, detail: u32, cursor: Option<u32>, stream: Option<u32>) {
    use core::sync::atomic::Ordering::Relaxed;
    if STREAM_EV_FROZEN.load(Relaxed) {
        return;
    }
    let k = STREAM_EV_N.fetch_add(1, Relaxed) as usize % STREAM_EV_LEN;
    STREAM_EV[k][0].store(dwt(), Relaxed);
    STREAM_EV[k][1].store((kind << 24) | (detail & 0xFF_FFFF), Relaxed);
    STREAM_EV[k][2].store(period, Relaxed);
    STREAM_EV[k][3].store(((cursor.unwrap_or(0xFFFF) & 0xFFFF) << 16) | (stream.unwrap_or(0xFFFF) & 0xFFFF), Relaxed);
}
fn stream_reason(period: u32, r: u8) {
    STREAM_REASON[period as usize % 64].store(r, core::sync::atomic::Ordering::Relaxed);
}
/// Bench: why a partial block was not streamed (by first failing test): not the decode
/// cursor's period, last block lost, concealment busy, no room, the receiver said no.
pub static STREAM_SKIP: [core::sync::atomic::AtomicU32; 5] = [const { core::sync::atomic::AtomicU32::new(0) }; 5];
/// Bench: the last "not next" skips: (partial's period − decode cursor) and its bits.
pub static STREAM_SKIP_LAST: [core::sync::atomic::AtomicU32; 4] = [const { core::sync::atomic::AtomicU32::new(0) }; 4];
/// A streamed period's arrival is stamped at its first group (by period % 64).
static STREAM_STAMPED: [core::sync::atomic::AtomicBool; 64] = [const { core::sync::atomic::AtomicBool::new(false) }; 64];
/// How far (periods) the playout's newest arrival must be from the decode cursor for a playout
/// resync to move the cursor: a rack that rebooted and numbers from zero, not a local slip.
const FAR_CURSOR_JUMP: u32 = 64;

/// Test trace of the streaming path (host simulation, `sim_pack`).
#[cfg(test)]
pub(crate) static SIM_TRACE: std::sync::Mutex<std::vec::Vec<std::string::String>> = std::sync::Mutex::new(std::vec::Vec::new());
/// The host simulation: the periods of each `STREAM_OTHER_COPY_HELD` event (PBV R1).
#[cfg(test)]
pub(crate) static SIM_OTHER_COPY_AT: std::sync::Mutex<std::vec::Vec<u32>> = std::sync::Mutex::new(std::vec::Vec::new());
/// The host simulation: every push into the sink side (period, groups, the left channel's
/// decoded groups, a redo from the other copy) while `Some` (a test sets it).
#[cfg(test)]
pub(crate) static SIM_PUSH_LOG: std::sync::Mutex<Option<std::vec::Vec<(u32, usize, usize, [[i32; osrf_codec::GROUP]; GROUPS_PER_BLOCK], bool)>>> = std::sync::Mutex::new(None);
#[cfg(test)]
macro_rules! sim_trace {
    ($($t:tt)*) => {{
        extern crate std;
        SIM_TRACE.lock().unwrap().push(std::format!("{:>9} {}", sim_pack::now(), std::format!($($t)*)));
    }};
}
#[cfg(not(test))]
macro_rules! sim_trace {
    ($($t:tt)*) => {{}};
}
/// The host simulation's core-0 cost of a piece of the audio task's work (see `sim_pack`):
/// the task owes the time before its next await.  Nothing on the target.
#[cfg(test)]
macro_rules! sim_cost {
    ($k:ident) => {{
        sim_pack::charge(sim_pack::Cost::$k);
    }};
}
#[cfg(not(test))]
macro_rules! sim_cost {
    ($k:ident) => {{}};
}

/// A block being streamed: its period, the groups handed out so far (as a job) and how many.
/// Not `valid` once the block before it was decoded again after its check (the groups here
/// were decoded from the state that check replaced): its take decodes it whole.
#[derive(Clone, Copy)]
struct Streaming {
    period: u32,
    spec: DecodeJob,
    from: usize,
    valid: bool,
    /// The radio (branch) whose copy streamed: every streamed group of a block is from one
    /// copy (PBV R1).
    branch: u8,
}
/// PBV R1 (2026-10-18): redos (or cascades) of a block the sink side had
/// already written in part from the other radio's streamed copy, decoded for the decoder's
/// state only, the rest of the block the output concealment.
pub static STREAM_OTHER_COPY_HELD: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// PBV R1: blocks whose stream stopped because the other radio's copy differed from the groups
/// already streamed (`RxAudio::stream_bits`; the take finishes them).
pub static STREAM_OTHER_COPY_STOPPED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: blocks streamed while the block before them was still unchecked (D49 pipelining),
/// and streamed blocks decoded whole again because the block before them was redone.
pub static STREAM_PIPELINED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static STREAM_CASCADES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// The radio reader shares the audio task's executor, so the streaming path yields to it before
/// a speculation and after a take (on).  Off when the reader runs on an executor of its own
/// above the audio task (it preempts anyway): then the yields only gave the other thread-mode
/// tasks (UI, stats, trim) a turn mid-stream, 50-90 us at times, and a block's first partial
/// waited behind them (standard mode, bench trace 2026-10-02).
pub static YIELD_FOR_RADIO: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
/// Stream a block while up to `STATE_SLOTS - 1` blocks before it are wholly streamed but not
/// yet taken and checked (on; the host simulation compares both).
pub static STREAM_PIPELINE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
pub static DAC_TAKE_AGE_SUM: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static DAC_TAKE_AGE_N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static DAC_TAKE_AGE_MIN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);
pub static DAC_TAKE_AGE_MAX: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// When (DWT cycles) each period's decoded block was pushed to the sink side, by period % 64,
/// and the least slack (cycles from that push to the sink side taking the block) since the
/// last swap: what the pack's DAC trim holds, in microseconds.  A period due whose block had
/// arrived but was not there yet sets `DAC_SLACK_MISSED` instead (its slack is negative by an
/// unknown amount).
static PUSH_CYC: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(0) }; 64];
pub static DAC_SLACK_MIN_CYC: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(i32::MAX);
/// Bench: the sink side's slack per block taken, in 50 us bins (the last bin 550 us and up), for
/// blocks whose entry was made by a streamed group ([0]) and by the whole block ([1]); and each
/// kind's least slack (cycles) since the last swap.
pub static SLACK_HIST: [[core::sync::atomic::AtomicU32; 12]; 2] = [const { [const { core::sync::atomic::AtomicU32::new(0) }; 12] }; 2];
pub static SLACK_MIN_BY_KIND: [core::sync::atomic::AtomicI32; 2] = [const { core::sync::atomic::AtomicI32::new(i32::MAX) }; 2];
/// Bench: per period % 64, the last period whose streaming started; link entries made by a
/// whole block (count whose period had started streaming, count whose had not), and the last
/// eight as period % 65536 << 16 | started << 8 | first << 4 | lost.
pub static STREAM_STARTED_P: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(u32::MAX) }; 64];
pub static WHOLE_ENTRY_N: [core::sync::atomic::AtomicU32; 2] = [const { core::sync::atomic::AtomicU32::new(0) }; 2];
pub static WHOLE_ENTRY_LAST: [core::sync::atomic::AtomicU32; 8] = [const { core::sync::atomic::AtomicU32::new(0) }; 8];
/// Per period % 64: its link entry was made by a streamed group (before the whole block).
static ENTRY_STREAMED: [core::sync::atomic::AtomicBool; 64] = [const { core::sync::atomic::AtomicBool::new(false) }; 64];
/// Bench: when (cycles) the board's stats logger last finished a line, and the blocks taken
/// with under 250 us of slack within 1 ms of one, and in all.
pub static BENCH_LOG_END_CYC: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static SLACK_LOW_NEAR_LOG: [core::sync::atomic::AtomicU32; 2] = [const { core::sync::atomic::AtomicU32::new(0) }; 2];
/// Bench: sink-side timing misses within 2 ms of a stats line, and in all.
pub static MISS_NEAR_LOG: [core::sync::atomic::AtomicU32; 2] = [const { core::sync::atomic::AtomicU32::new(0) }; 2];
/// Bench: where a block's time went, per period % 64 (cycles): its first item (partial or
/// whole) handed to the channel by the radio task, first seen by the audio task, and its first
/// decode job submitted; with the period each slot holds.  At the take: the mean of each
/// stage over all blocks ([radio→task, task→submit, submit→push] sums, count) and the last
/// eight blocks taken with under 250 us of slack (period, the three stages in us, slack in us).
pub static STAGE_RADIO: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(0) }; 64];
pub static STAGE_RADIO_P: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(u32::MAX) }; 64];
static STAGE_TASK: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(0) }; 64];
static STAGE_TASK_P: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(u32::MAX) }; 64];
static STAGE_SUBMIT: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(0) }; 64];
static STAGE_SUBMIT_P: [core::sync::atomic::AtomicU32; 64] = [const { core::sync::atomic::AtomicU32::new(u32::MAX) }; 64];
pub static STAGE_SUM_US: [core::sync::atomic::AtomicU32; 4] = [const { core::sync::atomic::AtomicU32::new(0) }; 4];
pub static STAGE_LOW: [[core::sync::atomic::AtomicU32; 5]; 8] = [const { [const { core::sync::atomic::AtomicU32::new(0) }; 5] }; 8];
pub static STAGE_LOW_N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Stamp `period`'s stage (`stamps`, `periods`) now, if not yet stamped for this period.
fn stage_stamp(stamps: &[core::sync::atomic::AtomicU32; 64], periods: &[core::sync::atomic::AtomicU32; 64], period: u32) {
    use core::sync::atomic::Ordering::Relaxed;
    let i = period as usize % 64;
    if periods[i].load(Relaxed) != period {
        stamps[i].store(dwt(), Relaxed);
        periods[i].store(period, Relaxed);
    }
}
pub fn stage_radio(period: u32) {
    stage_stamp(&STAGE_RADIO, &STAGE_RADIO_P, period);
}
fn note_stages(period: u32, slack: u32) {
    use core::sync::atomic::Ordering::Relaxed;
    let i = period as usize % 64;
    let ok = |p: &[core::sync::atomic::AtomicU32; 64]| p[i].load(Relaxed) == period;
    if !(ok(&STAGE_RADIO_P) && ok(&STAGE_TASK_P) && ok(&STAGE_SUBMIT_P)) {
        return;
    }
    let (r, t, sb, pu) = (STAGE_RADIO[i].load(Relaxed), STAGE_TASK[i].load(Relaxed), STAGE_SUBMIT[i].load(Relaxed), PUSH_CYC[i].load(Relaxed));
    let d = [cyc_us(t.wrapping_sub(r)), cyc_us(sb.wrapping_sub(t)), cyc_us(pu.wrapping_sub(sb))];
    if d.iter().any(|&x| x > 100_000) {
        return;
    }
    for k in 0..3 {
        STAGE_SUM_US[k].fetch_add(d[k], Relaxed);
    }
    STAGE_SUM_US[3].fetch_add(1, Relaxed);
    if cyc_us(slack) < 250 {
        let k = STAGE_LOW_N.fetch_add(1, Relaxed) as usize % 8;
        STAGE_LOW[k][0].store(period, Relaxed);
        for j in 0..3 {
            STAGE_LOW[k][j + 1].store(d[j], Relaxed);
        }
        STAGE_LOW[k][4].store(cyc_us(slack), Relaxed);
    }
}
fn note_slack(period: u32, slack: u32) {
    use core::sync::atomic::Ordering::Relaxed;
    note_stages(period, slack);
    let k = !ENTRY_STREAMED[period as usize % 64].load(Relaxed) as usize;
    if cyc_us(slack) < 250 {
        SLACK_LOW_NEAR_LOG[1].fetch_add(1, Relaxed);
        if cyc_us(dwt().wrapping_sub(BENCH_LOG_END_CYC.load(Relaxed))) < 1000 {
            SLACK_LOW_NEAR_LOG[0].fetch_add(1, Relaxed);
        }
    }
    SLACK_HIST[k][((cyc_us(slack) / 50) as usize).min(11)].fetch_add(1, Relaxed);
    SLACK_MIN_BY_KIND[k].fetch_min(slack as i32, Relaxed);
    if cyc_us(slack) < 60 {
        freeze_trace_low(cyc_us(slack) as i32);
    }
}
/// Bench: the last four timing misses: period mod 3000 (bits 20+) and cycles since the missed
/// block reached the audio task (low 20 bits, capped).
pub static MISS_AGE: [core::sync::atomic::AtomicU32; 4] = [const { core::sync::atomic::AtomicU32::new(0) }; 4];
pub static MISS_AGE_N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static DAC_SLACK_MISSED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static DAC_MISS_PREV: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);
fn note_miss_burst(period: u32) {
    use core::sync::atomic::Ordering::Relaxed;
    let prev = DAC_MISS_PREV.swap(period, Relaxed);
    let n = DAC_MISS_BURSTS_N.load(Relaxed);
    if n > 0 && period.wrapping_sub(prev) <= 4 {
        // same burst (control or header periods between misses do not split it)
        let len = DAC_MISS_BURSTS[(n - 1) as usize % 16][1].fetch_add(1, Relaxed).wrapping_add(1);
        // bench: the streaming trace stops 40 periods into a long burst (a stall, not a slip)
        if len == 40 && STREAM_EV_N.load(Relaxed) > 600_000 && !TRACE_AT_WHOLE_ENTRY.load(Relaxed) {
            stream_ev(7, period, len, None, None);
            STREAM_EV_FROZEN.store(true, Relaxed);
        }
        return;
    }
    let k = n as usize % 16;
    DAC_MISS_BURSTS[k][0].store(period, Relaxed);
    DAC_MISS_BURSTS[k][1].store(1, Relaxed);
    DAC_MISS_BURSTS_N.store(n.wrapping_add(1), Relaxed);
}
pub static DAC_SIDE_MISS_N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: periods left out of the audio (control, PHY drops) by the arrival side's cursor and
/// by the sink side's playout walk; they must agree.
pub static AD_SKIPPED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: longest arrival handling (on_block + drain), longest take, longest decode-ahead
/// pass (wall, with its collect waits), and control events seen, per report.
pub static AD_ONBLOCK_MAX: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: `OSRF_PACK_FLIP=<blocks>:<seconds>:<bits>[:<stride>]` at build flips the low `bits` bits of
/// byte 1 (block bits 14-15 for 2: mix 0's group 0 starts at bit 8, so its protected bits,
/// inside its BCH codeword: corrected, not lost, and a streamed speculation from the
/// uncorrected bits is redone) in `blocks` consecutive periods every `seconds`, on arrival, in
/// the partials and the whole block alike: a burst of corrected errors on demand, as a fast
/// fade gave (44 corrected bits in 2 s, 2026-10-05).
const fn flip_field(s: &[u8], field: usize) -> u32 {
    let (mut i, mut f, mut v) = (0, 0, 0u32);
    while i < s.len() {
        if s[i] == b':' {
            if f == field {
                return v;
            }
            f += 1;
            v = 0;
        } else if f == field {
            v = v * 10 + (s[i] - b'0') as u32;
        }
        i += 1;
    }
    if f == field { v } else { 0 }
}
const FLIP: (u32, u32, u32, u32) = match option_env!("OSRF_PACK_FLIP") {
    Some(v) => (flip_field(v.as_bytes(), 0), flip_field(v.as_bytes(), 1) * 3000, flip_field(v.as_bytes(), 2), flip_field(v.as_bytes(), 3)),
    None => (0, 0, 0, 0),
};
/// Bench: `OSRF_PACK_FLIP_BRANCH=<0|1>` limits the flips to one radio's copies (a diversity
/// pack: the other radio must cover them).
const FLIP_BRANCH: Option<u8> = match option_env!("OSRF_PACK_FLIP_BRANCH") {
    Some(v) => Some(flip_field(v.as_bytes(), 0) as u8),
    None => None,
};
/// Bench, every block the streaming pack's audio task takes off its channel, partial or whole,
/// in `step_arrivals` and in the batch after it (`drain_streaming`): the flip injector, and
/// `OSRF_PACK_DROP_EVERY=<n>` at build, which discards every block of each period that is a
/// multiple of n, partials too (a loss the sink side conceals; loss onsets on demand,
/// 2026-09-30).  False: the block is gone.  Until 2026-10-13 both ran in `step_arrivals` only,
/// which takes the first block of each wake: on the Teensy pack 13 % of the whole blocks came
/// in the batch and escaped them (35-min soak), and a dropped period's partials still streamed.
fn bench_arrival(b: &mut RxBlock) -> bool {
    flip_injected(b);
    !(DROP_EVERY != 0 && b.period % DROP_EVERY == 0)
}
/// Bench, every whole block the streaming pack's audio task takes (as [`bench_arrival`]): the
/// radios' copy skew, the arrivals count, and the arrival and air-to-task stamps.
fn whole_arrival_stamps(b: &RxBlock) {
    use core::sync::atomic::Ordering::Relaxed;
    note_branch_skew(b.period, b.branch);
    AD_ARRIVALS.fetch_add(1, Relaxed);
    // a streamed period arrived (for the DAC's purposes) with its first group
    if !STREAM_STAMPED[b.period as usize % 64].swap(false, Relaxed) {
        ARRIVAL_CYC[b.period as usize % 64].store(dwt(), Relaxed);
    }
    if AIR_SET[b.period as usize % 64].swap(false, core::sync::atomic::Ordering::Acquire) {
        let age = dwt().wrapping_sub(AIR_CYC[b.period as usize % 64].load(Relaxed));
        if age < 50_000_000 {
            RX_AIR_TO_TASK_SUM.fetch_add(age >> 4, Relaxed);
            RX_AIR_TO_PHY_SUM.fetch_add(RX_AIR_TO_PHY_LAST.load(Relaxed) >> 4, Relaxed);
            RX_AIR_N.fetch_add(1, Relaxed);
            RX_AIR_MIN.fetch_min(age, Relaxed);
            RX_AIR_MAX.fetch_max(age, Relaxed);
        }
    }
}
/// Bench: blocks the flip injector has hit.
pub static FLIPPED_BLOCKS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
fn flip_injected(b: &mut RxBlock) {
    // an optional 4th field: one block in `stride` of the run (a fade's errors are spread:
    // 44 corrected bits over ~2 s at 22:07, 2026-10-05), else consecutive
    let (blocks, every, bits, stride) = FLIP;
    if FLIP_BRANCH.is_some_and(|br| br != b.branch) {
        return;
    }
    let stride = stride.max(1);
    let k = if every == 0 { 0 } else { b.period % every };
    if blocks == 0 || every == 0 || k >= blocks * stride || k % stride != 0 {
        return;
    }
    if b.partial_bits > 0 && b.partial_bits < 16 {
        return;
    }
    for i in 0..bits.min(8) {
        b.bytes[1] ^= 1 << i;
    }
    if b.partial_bits == 0 {
        FLIPPED_BLOCKS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
}
const DROP_EVERY: u32 = match option_env!("OSRF_PACK_DROP_EVERY") {
    Some(v) => {
        let b = v.as_bytes();
        let mut i = 0;
        let mut n = 0u32;
        while i < b.len() {
            n = n * 10 + (b[i] - b'0') as u32;
            i += 1;
        }
        n
    }
    None => 0,
};
pub static AD_TAKE_MAX: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: the period (mod 3000) of the longest take, bit 16 set if it was a control period.
pub static AD_TAKE_MAX_AT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static AD_AHEAD_WALL_MAX: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static AD_EVENTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static DAC_SIDE_SKIPPED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: times the queue's head was not the period due (a logic error to look at), and
/// decoded blocks dropped because the playout skipped past them.
pub static AD_OUT_OF_STEP: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static AD_DROPPED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: the last eight cursor restarts and late handovers: kind (1 restart behind, 2 restart
/// far ahead, 3 late lost, 4 late present), period due, queue oldest, cursor, newest arrival.
pub static AD_TRACE: [[core::sync::atomic::AtomicU32; 5]; 8] = [const { [const { core::sync::atomic::AtomicU32::new(0) }; 5] }; 8];
pub static AD_TRACE_N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: what the arrival-driven step is in (0 waiting in the select, 1 arrival handling,
/// 2 decode-ahead, 3 sink-side handover, 4 collect, 5 write), for the port reader to count
/// against when it finds itself far behind the air.
pub static AD_STATE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static AD_LAG_BY_STATE: [core::sync::atomic::AtomicU32; 6] = [const { core::sync::atomic::AtomicU32::new(0) }; 6];
fn ad_state(s: u32) {
    AD_STATE.store(s, core::sync::atomic::Ordering::Relaxed);
}
fn ad_trace(kind: u32, period: u32, oldest: u32, cursor: u32, newest: u32) {
    use core::sync::atomic::Ordering::Relaxed;
    let k = AD_TRACE_N.fetch_add(1, Relaxed) as usize % 8;
    for (a, v) in AD_TRACE[k].iter().zip([kind, period, oldest, cursor, newest]) {
        a.store(v, Relaxed);
    }
}
pub static STEP_TAKE_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: the port reader's largest backlog (words the DMA wrote that it had not read) since
/// the last swap; the board's reader updates it.
pub static PORT_LAG_MAX_WORDS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: cycles the radio step spends delivering a frame's blocks into the channel.
pub static RX_DELIVER_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: cycles the radio step spends handing partial blocks into the channel.
pub static RX_PARTIAL_SEND_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
fn dwt() -> u32 {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::ptr::read_volatile(0xE000_1004 as *const u32)
    }
    // the host simulation's clock, in microseconds (one "cycle" a microsecond)
    #[cfg(all(test, not(target_arch = "arm")))]
    {
        sim_pack::cyc() as u32
    }
    #[cfg(all(not(test), not(target_arch = "arm")))]
    {
        0
    }
}

/// Times the cycle counter (`dwt()`) was found stopped and started again
/// (`keep_cycle_counter`).
pub static CYCLE_COUNTER_RESTARTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Starts the cycle counter every pack time is taken on (`dwt()`: air to take, slack, the radio's
/// air stamps) again if it has stopped, and says whether it had: then whatever was timed since
/// is not a time, and the DAC trim's look must not use it (`DacTrim::timebase_lost`).  Called
/// by the trim task at each look, on the core that times the blocks.
///
/// A debugger's disconnect stops it: probe-rs 0.31 writes 0 to DEMCR on every session's end
/// (`debug_core_stop`, "disable DWT and ITM blocks"), TRCENA with it, and the boards only set
/// TRCENA at boot.  With the counter stopped every take read as the radio's word-count age of
/// its block alone (16-145 us, whole port words), the trim held that against its 315 us
/// setpoint and pinned the DAC at -97 ppm: ~1 100 late block starts a second and a playout
/// skip every ~33 s, for 6 minutes until a reset (the Pico 2 pack, soak 2026-10-16, after two
/// `probe-rs attach` restarts).
pub fn keep_cycle_counter() -> bool {
    #[cfg(target_arch = "arm")]
    {
        const DEMCR: *mut u32 = 0xE000_EDFC as *mut u32;
        const DWT_CTRL: *mut u32 = 0xE000_1000 as *mut u32;
        const TRCENA: u32 = 1 << 24;
        const CYCCNTENA: u32 = 1;
        // SAFETY: DEMCR.TRCENA and DWT_CTRL.CYCCNTENA, set-only (read-modify-write), as at boot;
        // TRCENA first: the DWT's registers are not writable without it
        unsafe {
            let demcr = core::ptr::read_volatile(DEMCR);
            let mut stopped = demcr & TRCENA == 0;
            if stopped {
                core::ptr::write_volatile(DEMCR, demcr | TRCENA);
            }
            let ctrl = core::ptr::read_volatile(DWT_CTRL);
            if ctrl & CYCCNTENA == 0 {
                core::ptr::write_volatile(DWT_CTRL, ctrl | CYCCNTENA);
                stopped = true;
            }
            if stopped {
                CYCLE_COUNTER_RESTARTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
            stopped
        }
    }
    #[cfg(all(test, not(target_arch = "arm")))]
    {
        let stopped = sim_pack::cyc_restart();
        if stopped {
            CYCLE_COUNTER_RESTARTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        stopped
    }
    #[cfg(all(not(test), not(target_arch = "arm")))]
    {
        false
    }
}

/// The pack's DAC clock trim (was the profile's `dac_trim_task` arithmetic, moved here so the
/// host simulation runs the same loop, D49): every `DT` seconds a slack sample (us from a
/// block's push to the sink side taking it; a timing miss counts as a block short) and the
/// playout's lead error.  Holds the worst slack over 10 s (20 looks) at `target_us`: the
/// clocks' difference fitted from the slack's drift, plus a P term with a +-50 us dead band; before two slack looks, the lead error (half a block
/// of bias) with the faster lead loop.  Returns the worst slack and, unless the error is
/// beyond 3 blocks (acquisition, a resync), the demand (ppm) and its value on the PLL's 31 ppm
/// grid (error feedback on what was written).  See the profile for the history of each
/// constant.
pub struct DacTrim {
    pub target_us: i32,
    integ: f32,
    /// What has been written short of what was demanded, ppm·s (`on_grid`).
    owed: f32,
    last_resyncs: Option<u32>,
    slacks: [i32; 20],
    slack_k: usize,
    /// Looks still to pass before slack samples count: at the start and after a resync the
    /// first periods are missed or late by the start itself, and one such miss held the
    /// worst-of-10-s at a miss for 10 s, the trim slowing a DAC that had ~900 us to spare
    /// (bench trace, 2026-10-02).
    settle: u8,
    /// The last `FIT_LOOKS` sampled looks, for the clocks' difference (`look`): each look's
    /// number (`looks`) and its air-to-take mean (before one, its least slack) plus what the
    /// writes had moved the timeline by then (`moved`); how many are in, and that difference,
    /// smoothed.
    fit: [(u32, f32); Self::FIT_LOOKS],
    fit_k: usize,
    offset: Option<f32>,
    /// Looks so far, and the timeline's move by the writes so far (us: the ppm written,
    /// integrated over the looks), for the fit.
    looks: u32,
    moved: f32,
    /// The next look's sample is left out of the fit: a step after a resync lands during it,
    /// so its mean straddles the step (one such sample in a fit over a few looks reads as
    /// hundreds of ppm).
    fit_skip: bool,
    /// Start steps still allowed (`look`), and the DAC frames asked for, not yet taken
    /// (`take_drop_frames`).
    steps_left: u8,
    drop_frames: u32,
    /// Silent blocks the sink should play before its next period (`take_insert_blocks`), and
    /// how many this start or resync has had.
    insert_blocks: u32,
    inserted: u8,
    /// The air-to-take setpoint (us): the mean of `set_air_to_take` over `AIR_LEARN_LOOKS`
    /// once the first start has stepped and been heard and healthy for `AIR_REF_AFTER_LOOKS`,
    /// then fixed for the session.  The trim holds the air-to-take time on it, and after a
    /// resync the start steps put it back there (`air_step`: looks to wait; the looks measured,
    /// as sums of their means with the writes' move added, as the fit's samples, and of their
    /// look numbers, and how many; the rounds taken); the sum and count while it is learned.
    air_ref: Option<f32>,
    air_learn_sum: i32,
    air_learn_n: u16,
    air_step: bool,
    air_wait: u8,
    air_sum: f32,
    air_t: f32,
    air_n: u8,
    air_rounds: u8,
    /// In-tolerance rounds measured again for want of a confirmed fit (`AIR_RECHECKS`).
    air_rechecks: u8,
    /// Whether a fit over `FIT_FAST_MIN` looks has been held against the clocks' difference
    /// (kept within `FIT_WRONG_PPM`, or replaced): until then the start's steps do not end on
    /// it (`look`), as on one seeded wrong (`seed_offset`, the host simulation's bad start-up
    /// fit).
    offset_checked: bool,
    /// Looks heard and healthy in a row (`AIR_REF_AFTER_LOOKS`).
    heard_looks: u16,
    /// This look's mean time from air to take (`set_air_to_take`), for the fit, and whether
    /// there has been one.
    mean_us: Option<i32>,
    air_seen: bool,
    /// The output is heard (`set_audible`): start steps only while it is not.
    audible: bool,
    /// The playout's returns to the same stream so far (`set_rejoins`).
    last_rejoins: Option<u32>,
}

impl DacTrim {
    pub const DT: f32 = 0.5;
    const KP: f32 = 80.0;
    const KI: f32 = 2.0;
    const KP_SLACK: f32 = 20.0;
    const KP_SLACK_LOW: f32 = 60.0;
    /// The least worst slack (us) the trim holds without acting: under it a group is close to
    /// late (see `look`).
    const FLOOR_US: i32 = 25;
    pub const STEP_PPM: f32 = 31.0;
    /// Looks (2 s) not sampled after a start or a resync.
    const SETTLE_LOOKS: u8 = 4;
    /// Looks (0.5 s) not sampled at the start: with the playout held until keyed the start's
    /// misses are gone, and the output stays silent until the first step (`settled`).  2 until
    /// 2026-10-15; at 1 the host simulation's starts measure the same.
    const START_SETTLE_LOOKS: u8 = 1;
    const BLOCK_US: f32 = 1_000_000.0 / 3000.0;
    /// Looks (20 s) the clocks' difference is fitted over, and how many it needs (4 s: with
    /// the start step the slack sits ~60 us over the target, and at 10 s the clocks' ~8 ppm
    /// walked it to 46 us of slack before the fit came in, bench 2026-10-02; fitted to the
    /// air-to-take time, `set_air_to_take`, 4 s is enough).
    const FIT_LOOKS: usize = 40;
    const FIT_MIN: usize = 8;
    /// A fit over fewer looks (`FIT_FAST_MIN`, 2 s) replaces the clocks' difference held when
    /// it differs from it by more than `FIT_WRONG_PPM` (40 us of drift in 2 s, against an
    /// air-to-take mean the radio's word timing keeps smooth): the held one is plainly wrong.
    /// A bad start-up fit (the Pico 2 pack's trim at +85..+140 ppm early on, bench B1
    /// 2026-10-14) was otherwise held through every resync: the misses it caused came back
    /// sooner than the 2 s settle and the 4 s of looks the full fit needs.
    const FIT_FAST_MIN: usize = 4;
    const FIT_WRONG_PPM: f32 = 20.0;
    /// A fit sample this far (us) from the look before's is a step, not drift (`look`).
    const FIT_STEP_US: f32 = 50.0;
    /// A look with a miss still feeds the fit when its air-to-take mean is at least this (us):
    /// a take early of its block counts in the mean (negative) once the block comes off the air
    /// (`note_air`, since 2026-10-15), but a take whose block never comes has no air time and
    /// is left out, which biases the mean only when the takes sit near the air.  Left out, a
    /// miss in every look (a hold on the audio task at every beacon, bench B1 2026-10-14) kept
    /// the fit from ever seeing a sample.
    const FIT_MISS_AIR_MIN_US: i32 = 100;
    /// The clocks' difference the fit may hold (ppm): the rack's air and the pack's DAC run
    /// from two crystals (commodity parts, assumed tens of ppm each, not checked per part); the
    /// packs measured -10..-12 ppm against the bench rack (2026-10-12..14).  The P terms carry
    /// anything beyond it.
    const OFFSET_MAX_PPM: f32 = 60.0;
    /// The start steps (`look`), after a start or a resync: looks of slack each measures over
    /// and what it leaves over the target.  The first, after a second, leaves room for dips a
    /// second does not see (the host simulation's slack fell ~150 us under a second's least
    /// within 10 s); the second, on the whole 10 s worst-of window, lands inside the dead band
    /// (60 us over the target), so the P term does not pull it further toward the steps the
    /// reader's reads put in the slack (~190 us at once in the simulation as the DAC's phase
    /// crossed one, 2026-10-02).  Neither acts on less than `STEP_MIN_US`.
    const STEP_LOOKS: [usize; 2] = [4, 20];
    const STEP_MARGIN_US: [i32; 2] = [150, 60];
    const STEP_MIN_US: i32 = 60;
    const STEPS: u8 = 2;
    /// Blocks a start or resync may insert (`look`): one when the slack is under the target by
    /// more than `STEP_MIN_US` (the looks' jitter), a second when it was over a block late.
    const MAX_INSERTS: u8 = 2;
    /// The start's and a resync's steps (`look`): looks to wait before the first measurement
    /// (after the settle), looks to wait after a step (the look it lands in straddles it), looks
    /// a measurement takes until a fit has confirmed the clocks' difference (the fast fit's, which
    /// the measurement is extrapolated with) and after, how close to the reference it must land
    /// (us), and the most rounds of insert / drop / check before the output is let go
    /// regardless.  Each round's measurement is extrapolated to the look it is decided in with
    /// the clocks' difference, and an insert takes its excess out in the same step.  Until
    /// 2026-10-15 a round waited 3 looks and averaged 4, not extrapolated, and an insert took a
    /// round of its own: 3.5 s a round, and a start under the setpoint took three (insert, drop,
    /// check), the Teensy pack heard ~11 s after keying in 4 boots of 6 (bench, 2026-10-15).
    const AIR_WAIT_START_LOOKS: u8 = 0;
    const AIR_WAIT_LOOKS: u8 = 1;
    const AIR_STEP_LOOKS: u8 = 4;
    const AIR_CHECK_LOOKS: u8 = 1;
    /// Looks not sampled after the playout's return to the same stream (`set_rejoins`).
    const REJOIN_SETTLE_LOOKS: u8 = 2;
    /// Looks heard and healthy before they count toward the reference: just after a resync's
    /// steps the takes have not settled, and a reference learned there (one measured 1 s after
    /// a rack restart) put the next resync 40 us short (bench, 2026-10-03).
    const AIR_REF_AFTER_LOOKS: u16 = 20;
    /// Looks the setpoint is learned over (10 s), and what it is set over the learned mean:
    /// held exactly at that mean the worst slack sat ~25 us under the slack-band trim's (115 us
    /// median at a 150 us target) and blocks started late 18 times in 30 min against 5 (bench,
    /// 2026-10-03).
    const AIR_LEARN_LOOKS: u16 = 20;
    const AIR_SET_OVER_US: f32 = 25.0;
    /// The air-to-take band the trim leaves alone (us either side of the setpoint), and its
    /// gain (ppm per block of error past the band).  The mean moves smoothly (the radio's word
    /// timing), so the band need only cover the PLL's 31 ppm steps (~15 us a look).
    const AIR_BAND_US: i32 = 10;
    const KP_AIR: f32 = 60.0;
    const AIR_TOL_US: i32 = 30;
    const AIR_ROUNDS: u8 = 4;
    /// In-tolerance rounds measured again, not counted as rounds, while no fit has confirmed the
    /// clocks' difference (`offset_checked`); past these (8 s of looks) the steps end on the
    /// setpoint regardless.  Unbounded, a start whose air-to-take mean moved more than
    /// `FIT_STEP_US` look to look restarted the fit every look, never confirmed one, and never
    /// ended its steps: `stepping()` stayed true and the air-to-take loop never engaged (review,
    /// 2026-10-15).
    const AIR_RECHECKS: u8 = 4;
    pub const fn new(target_us: i32) -> Self {
        DacTrim {
            target_us,
            integ: 0.0,
            owed: 0.0,
            last_resyncs: None,
            slacks: [0; 20],
            slack_k: 0,
            settle: Self::START_SETTLE_LOOKS,
            fit: [(0, 0.0); Self::FIT_LOOKS],
            fit_k: 0,
            offset: None,
            looks: 0,
            moved: 0.0,
            fit_skip: false,
            steps_left: Self::STEPS,
            drop_frames: 0,
            insert_blocks: 0,
            inserted: 0,
            air_ref: None,
            air_learn_sum: 0,
            air_learn_n: 0,
            air_step: false,
            air_wait: 0,
            air_sum: 0.0,
            air_t: 0.0,
            air_n: 0,
            air_rounds: 0,
            air_rechecks: 0,
            offset_checked: false,
            heard_looks: 0,
            mean_us: None,
            air_seen: false,
            audible: false,
            last_rejoins: None,
        }
    }
    /// The mean time (us) from a block's last bit on air to its take, over the takes of the
    /// look about to be made: the fit uses it in place of the look's least slack.  Both move
    /// one for one with the DAC's timeline, but the slack is measured from the reads that
    /// handed a block up, and those sit at a fixed phase to the air, so the slack moves in
    /// steps as the DAC's phase slides; fitted over 5 s, the least slack (and the mean slack
    /// likewise) read the clocks wrong: the trim wrote -31 ppm three times and the latency rose
    /// ~80 us, back down only after ~70-90 s (bench, 2026-10-02).  The air time comes from the
    /// radio's word timing and moves smoothly (~0.7 us per 100 ms at the bench's clocks).
    pub fn set_air_to_take(&mut self, mean_us: Option<i32>) {
        self.mean_us = mean_us;
    }
    /// Whether the output is heard.  A start step (`take_drop_frames`) is a jump in the audio
    /// however it is made (a splice cross-faded over a block was still a glitch on a tone,
    /// bench 2026-10-02), so steps are taken only while it is not; heard, the trim moves the
    /// timeline by the clock alone.
    pub fn set_audible(&mut self, audible: bool) {
        self.audible = audible;
    }
    /// The first start step is decided and, if one was taken, applied (a look has passed
    /// since): the output can be heard.
    pub fn settled(&self) -> bool {
        self.steps_left < Self::STEPS && self.settle == 0
    }
    /// A configured air-to-take setpoint (us): held from the start, nothing learned.  Learned
    /// per boot it came out 290 us one boot and 336 us the next (where the slack-band trim
    /// happened to sit while it was learned), 70 us of latency between boots; a fixed one
    /// makes the latency the same at every boot and resync (bench, 2026-10-03).
    /// The start then steps to it as a resync does (insert / drop / check).
    pub fn set_air_setpoint(&mut self, us: Option<i32>) {
        if let Some(us) = us {
            self.air_ref = Some(us as f32);
            self.air_step = true;
            self.air_wait = Self::AIR_WAIT_START_LOOKS;
            self.air_sum = 0.0;
            self.air_t = 0.0;
            self.air_n = 0;
            self.air_rounds = 0;
            self.air_rechecks = 0;
        }
    }
    /// The playout's returns to the same stream after a gap so far (`Playout::rejoins`), before
    /// each look.  At a return nothing moved (no hold, no steps), but its first periods miss
    /// (the radio's guard drops the first frames after a gap): the next `REJOIN_SETTLE_LOOKS`
    /// looks' slack is left out, the low-slack guard included.  Taken, a 2 s fade's return
    /// slowed the DAC at -72 ppm for a look and the air-to-take time sat ~30 us over its
    /// setpoint for ~10 s after (host simulation, 2026-10-15).
    pub fn set_rejoins(&mut self, rejoins: u32) {
        if self.last_rejoins.is_some_and(|r| r != rejoins) {
            self.settle = self.settle.max(Self::REJOIN_SETTLE_LOOKS);
        }
        self.last_rejoins = Some(rejoins);
    }
    /// The steps after a resync are still running (`look`): the output should stay held.
    pub fn stepping(&self) -> bool {
        self.air_step
    }
    /// Bench: the clocks' difference fitted (ppm), whether the start / resync steps are
    /// running, the slack samples in the window, and the looks still settling.
    pub fn bench_state(&self) -> (Option<f32>, bool, usize, u8) {
        (self.offset, self.air_step, self.slack_k, self.settle)
    }
    /// The air-to-take reference (us) the steps after a resync aim for.
    pub fn air_ref(&self) -> Option<f32> {
        self.air_ref
    }
    /// DAC frames (48 kHz) the sink should leave out of its next blocks: the start step.
    pub fn take_drop_frames(&mut self) -> u32 {
        core::mem::take(&mut self.drop_frames)
    }
    /// Silent blocks the sink should play before it takes its next period: the start step
    /// when the slack is under the target (`look`).
    pub fn take_insert_blocks(&mut self) -> u32 {
        core::mem::take(&mut self.insert_blocks)
    }
    /// The clocks' difference (ppm the trim must hold for the slack to stand still), from the
    /// slack's drift over the fit window and what was written meanwhile: the slack moves by
    /// -(written + difference) us a second, so the slack plus the writes' move so far moves by
    /// -difference.  Fitted against each sample's own look: looks without a sample (misses)
    /// are gaps in time, not left out of it, and the writes are integrated look by look, not
    /// averaged (a mean of what was written, against the drift's slope, is right only for
    /// writes uncorrelated with time).  Fitted over looks taken as consecutive when seconds
    /// apart, against the mean written, it read -103 ppm for a +8 ppm crystal in the host
    /// simulation's beacon-hold run (2026-10-14).  Also returns how many looks it is over.
    fn fit_offset(&self) -> Option<(f32, usize)> {
        let n = self.fit_k.min(Self::FIT_LOOKS);
        if n < Self::FIT_FAST_MIN {
            return None;
        }
        // the oldest first
        let at = |i: usize| self.fit[(self.fit_k - n + i) % Self::FIT_LOOKS];
        let t0 = at(0).0;
        let (mut sx, mut sy, mut sxx, mut sxy) = (0f32, 0f32, 0f32, 0f32);
        for i in 0..n {
            let (t, y) = at(i);
            let x = t.wrapping_sub(t0) as f32 * Self::DT;
            sx += x;
            sy += y;
            sxx += x * x;
            sxy += x * y;
        }
        let nf = n as f32;
        let den = nf * sxx - sx * sx;
        if den <= 0.0 {
            return None;
        }
        Some((-(nf * sxy - sx * sy) / den, n))
    }
    /// Host simulation: start with this clocks' difference already fitted (a wrong one, to
    /// recover from).
    #[cfg(test)]
    pub(crate) fn seed_offset(&mut self, ppm: f32) {
        self.offset = Some(ppm);
    }
    /// The clocks' difference held (ppm) once a fit has confirmed one: what a pack keeps across
    /// a reset ([`restore_offset`](Self::restore_offset)).
    pub fn held_offset(&self) -> Option<f32> {
        self.offset.filter(|_| self.offset_checked)
    }
    /// The clocks' difference kept from the boot before (a reset, not a power cycle: the same
    /// two crystals), held as confirmed: the start's steps measure over one look each from the
    /// first, not over the fast fit's four (~1.5 s sooner heard).  Kept wrong (another rack),
    /// the first fast fit replaces it as it would any plainly wrong one (`FIT_WRONG_PPM`).
    pub fn restore_offset(&mut self, ppm: f32) {
        self.offset = Some(ppm.clamp(-Self::OFFSET_MAX_PPM, Self::OFFSET_MAX_PPM));
        self.offset_checked = true;
    }
    /// Forget what the integral learned (the codec was re-initialised).
    pub fn reset_integral(&mut self) {
        self.integ = 0.0;
    }
    /// The cycle counter the looks are timed on was found stopped (`keep_cycle_counter`): this
    /// look is not made (the caller skips it, the rate written stays), and the slack window and
    /// the clocks' fit, which may hold samples timed on it, start over; the next look's slack is
    /// left out (its takes straddle the restart).  The fitted clocks' difference stands, as at a
    /// resync: the stop is found within a look, and that look never reaches the fit.
    pub fn timebase_lost(&mut self) {
        self.slack_k = 0;
        self.fit_k = 0;
        self.fit_skip = false;
        self.mean_us = None;
        self.settle = self.settle.max(1);
    }
    /// One look: `slack_us` this look's least slack (`Some(-333)` for a miss, `None` for no
    /// sample), `lead_error` the playout's lead less its depth, `resyncs` the playout's
    /// resyncs so far, `written` the ppm the DAC clock runs at now (what was last written, as
    /// finely as the clock takes it: the fit reads the clocks' difference from it, and a value
    /// rounded to whole ppm put up to 0.5 ppm of the difference into the air-to-take drift).
    /// Returns (worst slack over the window, Some((demand ppm, grid ppm))).
    pub fn look(&mut self, slack_us: Option<i32>, lead_error: i32, resyncs: u32, written: f32) -> (Option<i32>, Option<(f32, i32)>) {
        let mean = self.mean_us.take();
        // the writes' move of the timeline to the end of this look, and to its middle (where its
        // mean is); rebased now and then, as a step is, to stay small against the samples (f32)
        self.looks = self.looks.wrapping_add(1);
        self.moved += written * Self::DT;
        if self.moved.abs() > 10_000.0 {
            let m = self.moved;
            self.moved = 0.0;
            for f in self.fit.iter_mut() {
                f.1 -= m;
            }
            self.air_sum -= m * self.air_n as f32;
        }
        let mid = self.moved - written * Self::DT * 0.5;
        if self.last_resyncs != Some(resyncs) {
            if self.last_resyncs.is_some() {
                // the timeline moved: what the window held was about the old one, and the
                // integral had learned from it, not from the clocks (the clocks' difference
                // fitted from the slack's drift stands: a step does not change a rate)
                self.slack_k = 0;
                self.fit_k = 0;
                self.settle = Self::SETTLE_LOOKS;
                self.integ = 0.0;
                self.steps_left = Self::STEPS;
                self.inserted = 0;
                // with a reference, step the air-to-take time back to it (deterministic: the
                // slack, measured from the reads that hand blocks up, jitters by more than a
                // step's tolerance, and reads every block late as a miss it cannot act on;
                // bench, four rack restarts, 2026-10-03)
                if self.air_ref.is_some() {
                    self.air_step = true;
                    self.air_wait = Self::AIR_WAIT_START_LOOKS;
                    self.air_sum = 0.0;
                    self.air_t = 0.0;
                    self.air_n = 0;
                    self.air_rounds = 0;
                    self.air_rechecks = 0;
                }
            }
            self.last_resyncs = Some(resyncs);
        }
        let settling = self.settle > 0;
        if self.settle > 0 {
            self.settle -= 1;
        } else if let Some(us) = slack_us {
            self.slacks[self.slack_k % 20] = us;
            self.slack_k += 1;
            // the air-to-take mean once there has been one (the two measures differ by an
            // offset, and a fit across both would read it as drift); the least slack before.
            // A look with a miss counts by its mean while that sits clear of the air
            let miss = us <= -(Self::BLOCK_US as i32);
            let y = match mean {
                Some(m) if !miss || m >= Self::FIT_MISS_AIR_MIN_US => Some(m),
                Some(_) => None,
                None if !self.air_seen && !miss => Some(us),
                None => None,
            };
            if let Some(y) = y.filter(|_| !core::mem::take(&mut self.fit_skip)) {
                if mean.is_some() && !self.air_seen {
                    self.air_seen = true;
                    self.fit_k = 0;
                }
                // a step in the timeline (the sink side's takes a block early or late at once):
                // the clocks move it at most ~30 us a look (`OFFSET_MAX_PPM`), so a sample this
                // far from the last one (`FIT_STEP_US`, 30 us more for each look between) starts
                // the fit over (read as drift, a block's step put the fitted difference ~20 ppm
                // off for tens of seconds, host simulation 2026-10-15)
                if self.fit_k > 0 {
                    let (t, last) = self.fit[(self.fit_k - 1) % Self::FIT_LOOKS];
                    let gap = self.looks.wrapping_sub(t);
                    if gap <= 8 && (y as f32 + mid - last).abs() > Self::FIT_STEP_US + 30.0 * (gap - 1) as f32 {
                        self.fit_k = 0;
                    }
                }
                self.fit[self.fit_k % Self::FIT_LOOKS] = (self.looks, y as f32 + mid);
                self.fit_k += 1;
            }
        }
        if let Some((f, n)) = self.fit_offset() {
            let f = f.clamp(-Self::OFFSET_MAX_PPM, Self::OFFSET_MAX_PPM);
            self.offset = match self.offset {
                // the held difference plainly wrong: the new one at once, on fewer looks
                Some(o) if (f - o).abs() > Self::FIT_WRONG_PPM => Some(f),
                Some(o) if n >= Self::FIT_MIN => Some(o + 0.2 * (f - o)),
                // unheard (a start, or a resync's steps), the fast fit at once: the steps'
                // measurements are extrapolated with it, and it is the trim's feed-forward from
                // the first step on (the full fit refines it)
                None if n >= Self::FIT_MIN || (n >= Self::FIT_FAST_MIN && !self.audible) => Some(f),
                o => o,
            };
            self.offset_checked |= self.offset.is_some();
        }
        let worst = self.slacks[..self.slack_k.min(20)].iter().copied().min();
        if let Some(m) = mean {
            // the reference: where the takes sit against the air with the output heard and the
            // slack healthy
            // healthy: no worst slack under the band over a full window
            let healthy = worst.is_some_and(|w| w >= self.target_us - 50) && self.slack_k >= 20
                && slack_us.is_some_and(|s| s > -(Self::BLOCK_US as i32));
            if self.audible && !self.air_step && healthy {
                self.heard_looks = self.heard_looks.saturating_add(1);
                if self.heard_looks > Self::AIR_REF_AFTER_LOOKS && self.air_ref.is_none() {
                    // where the slack-band trim holds the air-to-take time once settled: on
                    // the pack, setpoints derived from the air-to-take time less the slack came
                    // out wrong (the two are timed at different points, and short of slack the
                    // takes go partial and move both; 213 us gave 47 us of worst slack, bench
                    // 2026-10-03), while this one (~300 us) held ~140 us
                    self.air_learn_sum += m;
                    self.air_learn_n += 1;
                    if self.air_learn_n >= Self::AIR_LEARN_LOOKS {
                        self.air_ref = Some(self.air_learn_sum as f32 / self.air_learn_n as f32 + Self::AIR_SET_OVER_US);
                    }
                }
            } else {
                self.heard_looks = 0;
                if self.air_ref.is_none() {
                    // the setpoint is learned over one unbroken healthy stretch
                    self.air_learn_sum = 0;
                    self.air_learn_n = 0;
                }
            }
        }
        if self.air_step && !self.audible && !settling {
            if self.air_wait > 0 {
                self.air_wait -= 1;
            } else if let (Some(m), Some(r)) = (mean, self.air_ref) {
                // as the fit's samples: the mean with the writes' move to its look's middle
                self.air_sum += m as f32 + mid;
                self.air_t += self.looks as f32 - 0.5;
                self.air_n += 1;
                // a round over one look once a fit has confirmed the clocks' difference; over the
                // fast fit's looks before (a seeded difference is no fit: on one look a round at
                // -140 ppm against +8 ran its rounds out in 2 s and let the output go with the
                // DAC racing the arrivals, host simulation 2026-10-15)
                let need = if self.offset.is_some() && self.offset_checked { Self::AIR_CHECK_LOOKS } else { Self::AIR_STEP_LOOKS };
                if self.air_n >= need {
                    // where the takes are now, against the air: the measurement's mean, moved on
                    // to this look's end by the clocks' difference (the writes' part of the move
                    // is in `moved`).  Not extrapolated, a round's mean sat ~1 s back, 40 us off at
                    // a 40 ppm difference (host simulation, 2026-10-15)
                    let n = self.air_n as f32;
                    let fitted = || self.fit_offset().map(|f| f.0.clamp(-Self::OFFSET_MAX_PPM, Self::OFFSET_MAX_PPM));
                    let diff = if self.offset_checked { self.offset.or_else(fitted) } else { fitted().or(self.offset) }.unwrap_or(0.0);
                    let now = self.air_sum / n - diff * (self.looks as f32 - self.air_t / n) * Self::DT - self.moved;
                    let d = now - r;
                    self.air_sum = 0.0;
                    self.air_t = 0.0;
                    self.air_n = 0;
                    self.air_rounds += 1;
                    let done = self.air_rounds >= Self::AIR_ROUNDS;
                    let tol = Self::AIR_TOL_US as f32;
                    // the step: silent blocks while short of the reference (every later take a
                    // block later), then the excess out as frames, in the same step
                    let mut moved_us = 0.0f32;
                    if !done && d < -tol && self.inserted < Self::MAX_INSERTS {
                        let b = Self::BLOCK_US;
                        let k = (((-d / b) as u8).saturating_add(((-d) % b > 0.0) as u8)).min(Self::MAX_INSERTS - self.inserted);
                        self.inserted += k;
                        self.insert_blocks += k as u32;
                        moved_us += k as f32 * b;
                    }
                    let rest = d + moved_us;
                    if !done && rest > tol {
                        let frames = (rest * 0.048 + 0.5) as u32;
                        self.drop_frames += frames;
                        moved_us -= frames as f32 * 1000.0 / 48.0;
                    }
                    if moved_us != 0.0 {
                        for f in self.fit.iter_mut() {
                            f.1 += moved_us;
                        }
                        self.fit_skip = true;
                        self.slack_k = 0;
                        self.air_wait = Self::AIR_WAIT_LOOKS;
                    } else if self.offset_checked || done || self.air_rechecks >= Self::AIR_RECHECKS {
                        self.air_step = false;
                        self.steps_left = 0;
                        self.settle = 0;
                    } else {
                        // on the setpoint, but by a clocks' difference no fit has confirmed
                        // (one seeded): measured again, not as a round, until one has or
                        // `AIR_RECHECKS` have been
                        self.air_rechecks += 1;
                        self.air_rounds -= 1;
                    }
                }
            }
        }
        let stage = (Self::STEPS - self.steps_left.min(Self::STEPS)) as usize;
        if self.steps_left > 0 && !self.air_step && !self.audible && self.settle == 0 && slack_us.is_some() && self.slack_k >= Self::STEP_LOOKS[stage] {
            // the start step: where the DAC's blocks fall against the arrivals is wherever the
            // codec's clock happened to start, up to a block and more over the target, and the
            // trim walks it at ~30 us a second (~40 s from 1 ms at boot on the bench,
            // 2026-10-02).  The decode path's time is known by now, so take the excess out at
            // once: the sink leaves that many frames out, and the trim holds what is left.
            let recent = (self.slack_k - Self::STEP_LOOKS[stage]..self.slack_k).map(|k| self.slacks[k % 20]).min();
            if let Some(r) = recent.filter(|&r| r > -(Self::BLOCK_US as i32)) {
                let excess = r - self.target_us - Self::STEP_MARGIN_US[stage];
                if r < self.target_us - Self::STEP_MIN_US && self.inserted < Self::MAX_INSERTS {
                    // under the target, which a drop cannot fix: where the arrivals fall in the
                    // DAC's block is wherever the rack's clock restarted (a rack power cycle left
                    // the pack 50-80 us of slack at a 150 us target, late starts every few
                    // seconds and minutes of trim to walk it back, bench 2026-10-03).  A silent
                    // block before the next period takes every later one a block later, which
                    // puts the slack over the target by up to a block; this step then measures
                    // again and drops the excess, so the slack lands where a start puts it.
                    self.inserted += 1;
                    self.insert_blocks += 1;
                    let us = Self::BLOCK_US as i32;
                    for f in self.fit.iter_mut() {
                        f.1 += us as f32;
                    }
                    self.slack_k = 0;
                    self.settle = 1;
                } else {
                    self.steps_left -= 1;
                    if excess >= Self::STEP_MIN_US {
                        let frames = (excess as u32 * 48) / 1000;
                        self.drop_frames += frames;
                        // the worst-of window held the old timeline; the fit's samples move with
                        // it (a step does not change the clocks' difference), and one look to land
                        let us = (frames * 1000 / 48) as i32;
                        for f in self.fit.iter_mut() {
                            f.1 -= us as f32;
                        }
                        self.slack_k = 0;
                        self.settle = 1;
                    }
                }
            }
        }
        if slack_us.is_some() && self.slack_k < 2 {
            // settling, or slack is being measured but not two looks of it yet: only what the
            // integral knows of the clocks (0 after a resync).  The lead fallback's half-block
            // bias asked for -40 ppm at a lead error of 0 and slowed a DAC with ~900 us to
            // spare; holding the last value written instead kept a -31 ppm from an upset for
            // minutes (bench traces, 2026-10-02).  The lead loop is for no slack at all.
            let held = self.offset.map_or(self.integ, |o| -o);
            return (worst, Some((held, self.on_grid(held, written))));
        }
        if let (Some(r), Some(m)) = (self.air_ref, mean.filter(|_| !self.air_step)) {
            // the air-to-take time held on its setpoint (deterministic latency, and with it the
            // slack: the decode path's time is fixed, so the slack is the air-to-take time less
            // it, bench 2026-10-03).  The worst slack over 10 s let the timeline sit anywhere in
            // a 100 us band and moved it at every rare processing dip.  The guard: this look's
            // least slack under `FLOOR_US` slows the DAC at the low-side gain until it is over.
            let e_us = m - (r + 0.5) as i32;
            let d = if e_us > Self::AIR_BAND_US {
                e_us - Self::AIR_BAND_US
            } else if e_us < -Self::AIR_BAND_US {
                e_us + Self::AIR_BAND_US
            } else {
                0
            };
            let mut want = Self::KP_AIR * (d as f32 / Self::BLOCK_US).clamp(-3.0, 3.0) - self.offset.unwrap_or(0.0);
            if let Some(s) = slack_us.filter(|&s| s < Self::FLOOR_US && !settling) {
                let g = Self::KP_SLACK_LOW * ((s.max(-(Self::BLOCK_US as i32)) - Self::FLOOR_US) as f32 / Self::BLOCK_US) - self.offset.unwrap_or(0.0);
                want = want.min(g);
            }
            return (worst, Some((want, self.on_grid(want, written))));
        }
        if let Some(w) = worst.filter(|_| self.slack_k >= 2) {
            // the slack: proportional on its worst, over the clocks' difference as fitted from
            // its drift (feed-forward, no integral).  A PI loop on the slack (an integrator of
            // the clocks' difference) overshot whenever that difference pushed the way of the
            // approach: 21 us of slack at a 250 us target after the streaming pack's start,
            // heard as scratching (bench, 2026-10-02); until the fit has 10 s, its P alone.
            // a miss counts as no slack here, not a block short: held for the 10 s window at
            // the low-side gain, one miss (two blocks with bad tags in an RF upset) slowed the
            // DAC at -62 ppm and the latency rose ~570 us for two minutes (bench, 2026-10-02)
            //
            // The band runs from FLOOR_US to 50 us over the target.  Its lower edge was 50 us
            // under the target, and the rare dips there (a block or two taken in part, 42-48 us
            // of worst slack at a 150 us target) slowed the DAC for the 10 s they stayed in the
            // window, while over the band it pulled back at a tenth of that: the latency
            // ratcheted up ~100 us at each dip and bled back over minutes (453-577 us per 30 s,
            // bench 2026-10-02).  Under the floor is what is close to late.
            let w = w.max(0);
            let d = if w < Self::FLOOR_US {
                w - Self::FLOOR_US
            } else if w > self.target_us + 50 {
                w - (self.target_us + 50)
            } else {
                0
            };
            // capped, not given up on: past 3 blocks the loop used to leave the trim where it
            // was, and after an upset left the DAC late with the trim still slowing it (the
            // slack grew to 2 ms in the host simulation, 2026-10-01)
            let e = (d as f32 / Self::BLOCK_US).clamp(-3.0, 3.0);
            // under the band, hard: late groups are heard (scratching), more latency is not.
            // At the proportional gain a worst slack of 43 us at a 150 us target asked for
            // ~2 ppm and stayed there ~10 s (bench, 2026-10-02)
            let kp = if d < 0 { Self::KP_SLACK_LOW } else { Self::KP_SLACK };
            let want = kp * e - self.offset.unwrap_or(0.0);
            return (worst, Some((want, self.on_grid(want, written))));
        }
        let (e, bias, kp, ki) = match worst {
            _ => (lead_error as f32, 0.5, Self::KP, Self::KI),
        };
        if e.abs() > 3.0 {
            self.integ = 0.0;
            return (worst, None);
        }
        let e = e - bias;
        // the integral learns the clocks' difference near the target only: over a long
        // approach (1.3 ms of slack at the streaming pack's start) it learned the approach
        // and carried the DAC past the edge into seconds of misses (bench, 2026-10-02)
        if e.abs() < 1.0 {
            self.integ = (self.integ + ki * e * Self::DT).clamp(-300.0, 300.0);
        }
        let want = kp * e + self.integ;
        (worst, Some((want, self.on_grid(want, written))))
    }
    /// `want` ppm on the PLL's grid: of the two grid values either side, the one that pays
    /// back what the writes so far fell short of the demand (error feedback on what was
    /// written, `written`).  A sigma-delta over the looks assumed each look's value was
    /// written; the PLL takes one write a second, a step held two looks or more, and the
    /// average written ran ~2 ppm past the demand, enough to walk the slack off its target
    /// (trim test, 2026-10-02).
    fn on_grid(&mut self, want: f32, written: f32) -> i32 {
        let step = Self::STEP_PPM;
        self.owed = (self.owed + (want - written) * Self::DT).clamp(-2.0 * step, 2.0 * step);
        // floor without std: truncation, one step lower for a negative non-multiple
        let q = want / step;
        let qi = q as i32;
        let lo = (if (qi as f32) > q { qi - 1 } else { qi }) as f32 * step;
        if self.owed > 0.0 { (lo + step) as i32 } else { lo as i32 }
    }
}

pub const CHANNEL_DEPTH: usize = 2 * FrameBuilder::MAX_BLOCKS;

pub type BlockChannel<M> = Channel<M, RxBlock, CHANNEL_DEPTH>;
pub type BlockSender<'a, M> = ChanTx<'a, M, RxBlock, CHANNEL_DEPTH>;
pub type BlockReceiver<'a, M> = ChanRx<'a, M, RxBlock, CHANNEL_DEPTH>;

/// How blocks map onto the PHY.
pub fn frame_layout(plan: &BlockPlan, phy: &impl Phy) -> FrameLayout {
    match phy.caps().kind {
        // One bare block per slot: the PHY's period is the block period.
        PhyKind::ContinuousStream | PhyKind::Superframe => FrameLayout::bare(plan.bytes()),
        PhyKind::PacketRadio => FrameLayout::fit(plan.bytes(), phy.max_frame_len(0)),
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TxStats {
    pub blocks: u32,
    pub frames: u32,
    pub tx_errors: u32,
    pub source_errors: u32,
    /// Microseconds, only counted by [`TxPump::step_timed`] and
    /// [`TxPump::step_pipelined`]; `encode_us` spans submit, collect and
    /// pack on the pipelined path, and the last two are also split out.
    pub feed_us: u32,
    pub encode_us: u32,
    pub tx_us: u32,
    pub submit_us: u32,
    pub collect_us: u32,
    /// Periods skipped to follow the capture's clock (blocks the capture
    /// dropped because the pump was behind).
    pub skipped: u32,
    pub largest_jump: u32,
    pub last_jump: (u32, u32),
    /// Eight samples of the last block mix 0 fed the pump (bench inspection).
    pub last_samples: [i32; 8],
}

/// Rack side.
/// The pack's sink side plays silence while this is set (the profile sets it at boot and
/// clears it once the DAC trim has settled, `DacTrim::settled`): the blocks are taken and
/// timed as usual, so the trim can measure, and the audio fades in when it clears.
pub static OUTPUT_HOLD: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
// Only profiles with a running trim task opt in. Same-stream rejoins do not
// change the restart/resync count and must keep their immediate-return behavior.
static OUTPUT_START: OutputStart = OutputStart::new();
struct OutputStart {
    enabled: core::sync::atomic::AtomicBool,
    generation: core::sync::atomic::AtomicU32,
}
impl OutputStart {
    const fn new() -> Self {
        Self {
            enabled: core::sync::atomic::AtomicBool::new(false),
            generation: core::sync::atomic::AtomicU32::new(0),
        }
    }
    fn changed(&self, before: u32, after: u32, hold: &core::sync::atomic::AtomicBool) {
        use core::sync::atomic::Ordering::Relaxed;
        if before != after && self.enabled.load(Relaxed) {
            // Called inside the playout critical section, before the DAC can
            // consume the new cursor. Never wait for the background trim poll.
            hold.store(true, Relaxed);
            self.generation.fetch_add(1, Relaxed);
        }
    }
    fn update<T>(&self, p: &mut Playout, hold: &core::sync::atomic::AtomicBool, f: impl FnOnce(&mut Playout) -> T) -> T {
        let before = p.resyncs.wrapping_add(p.restarts);
        let result = f(p);
        self.changed(before, p.resyncs.wrapping_add(p.restarts), hold);
        result
    }
    fn release(&self, generation: u32, hold: &core::sync::atomic::AtomicBool) -> bool {
        use core::sync::atomic::Ordering::Relaxed;
        critical_section::with(|_| {
            if self.generation.load(Relaxed) != generation {
                return false;
            }
            hold.store(false, Relaxed);
            true
        })
    }
}
/// Enable the resync hold before starting the audio/DAC executors.
pub fn enable_output_start_hold() {
    use core::sync::atomic::Ordering::Relaxed;
    OUTPUT_HOLD.store(true, Relaxed);
    OUTPUT_START.enabled.store(true, Relaxed);
}
/// Snapshot at the beginning of a trim look. A later resync invalidates release.
pub fn output_start_generation() -> u32 {
    OUTPUT_START.generation.load(core::sync::atomic::Ordering::Relaxed)
}
pub fn release_output_start_hold(generation: u32) -> bool {
    OUTPUT_START.release(generation, &OUTPUT_HOLD)
}
/// Silent blocks the pack's sink side plays before it takes its next period, while
/// `OUTPUT_HOLD` is set (the DAC trim's start step, `DacTrim::take_insert_blocks`): every later
/// period is taken that many blocks later against its arrival.
pub static OUT_INSERT_BLOCKS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Make the next block's keystream as a block lands (`Receiver::prefetch_keystream`); on by
/// default (keystreams made on demand 3000/s -> 0 on the bench, 2026-10-02).
pub static PREFETCH_KEYSTREAM: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
/// Blocks the rack sent a group at a time (`TxPump::step_streamed`).
pub static RACK_STREAMED_BLOCKS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// How long a rack announces a link-profile switch before it makes it, in periods (0.5 s, five
/// in-band beacon windows): rack-local, never sent (MP5).  Every
/// pack that hears one of the five beacons switches within a block of the rack; one that hears
/// none mutes at the switch until the next beacon (MP5, MP7).
pub const SWITCH_HOLD: u32 = 1500;
/// A pack that heard nothing for this many periods (1 s), or saw the rack's period counter
/// jump back, no longer trusts what the 2-bit generation meant: it mutes until a verified
/// beacon says (MP7).  Four switches, the most before a generation repeats, take at least
/// three holds (1.5 s), so a shorter outage cannot hide a repeat.
pub const RECONFIRM_GAP: u32 = 3000;
/// How far a verified block moves the continuity mark on at least (a gap is seen up to this late).
const CONTINUITY_STEP: u32 = 256;
/// Takes (0.2 s) after the last block that verified in which a far block that does not is
/// taken for a radio locked on noise, not the rack's stream after an outage or a switch.
const VERIFIED_FRESH: u32 = 600;
const _: () = assert!(RECONFIRM_GAP < 3 * SWITCH_HOLD, "a generation could repeat inside an outage the pack trusts");

/// How long a rack holds what is leaving its carrier before it goes, in periods (4 s): a
/// whole-carrier retune ([`TxPump::schedule_retune`]) or one mix moving to the rack's other
/// carrier ([`TxPump::schedule_mix_move`]).  Rack-local and never sent:
/// the follow window comes every 1.2 s ([`control::FOLLOW_BITS`]), so a pack hears three or four
/// copies of the announcement; one that hears none is a pack that missed it.
pub const FOLLOW_HOLD: u32 = 12_000;

/// What a rack holds while it announces a follow: the announcement and the period it ends at
/// (rack-local, never sent).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Follow {
    pub announcement: Announcement,
    pub at: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowError {
    /// Control is not in band on this carrier (the legacy `dual` carrier has no follow window).
    NotInBand,
    /// A follow is already being announced on this carrier.
    Busy,
    /// No position of this carrier carries that mix id.
    NoSuchMix,
    /// Not a frequency a follow payload can name (0, or past 24 bits of kHz).
    BadFrequency,
}

/// A switch the rack has announced (MP5): from period `at` the blocks run as `plan` (the next
/// generation) and/or the radio runs `radio`.  The period is the rack's own; it is never sent.
#[derive(Clone, Copy, Debug)]
pub struct Switch {
    pub plan: Option<BlockPlan>,
    pub radio: Option<RadioProfileId>,
    pub at: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchError {
    /// A switch is already announced.
    Busy,
    /// The mode on that layout is not a link profile of the shared table, or not a plan.
    NoProfile,
    /// The plan leaves no room for the in-band control bit.
    DoesNotFit,
    /// Nothing would change.
    Nothing,
}

pub struct TxPump {
    tx: Transmitter,
    /// The announced switch, if any (MP5).
    switch: Option<Switch>,
    key: StreamKey,
    beacon: Beacon,
    labels: Labels,
    ctl: Control,
    frame: FrameBuilder,
    period: u32,
    /// The period whose block is packed on the next pipelined step, and
    /// its control chunk if it is one.
    /// The period whose audio the encoder core has, its control chunk, and
    /// whether the PHY drops it.
    pipeline: Option<(u32, Option<(Kind, u32)>, bool)>,
    /// Control and PHY-dropped periods take no audio from the feed (the
    /// packs leave them out of their timeline too; both ends rate-match).
    /// Off: their audio is read and discarded, and the packs conceal them.
    gapless: bool,
    /// In-band control: the bit of each block's payload that carries it, and the payloads
    /// being sent (encoded at their window's first period).
    ctl_bit: Option<u32>,
    /// In-band control: the carrier's block (`set_in_band_control`); each mode's frames are
    /// [`osrf_link_mode::LinkMode::dual_frame_bytes`] of it.
    carrier_bytes: usize,
    ib_beacon: [u8; control::MAX_LEN],
    /// The window `ib_beacon` was encoded for.
    ib_beacon_base: Option<u32>,
    ib_labels: [u8; control::MAX_LEN],
    /// The follow being announced (whole carrier or one mix), and its window as encoded (with
    /// the window's period).
    follow: Option<Follow>,
    ib_follow: [u8; control::MAX_LEN],
    ib_follow_base: Option<u32>,
    pub stats: TxStats,
    /// Bench: the previous captured block of mix 0, for the step detector.
    last_in: MixBlock,
}

impl TxPump {
    /// `key` is the system key; `salt` this transmitter's (its device id);
    /// `labels` the mix names the packs will show.
    pub fn new(
        plan: BlockPlan,
        key: &[u8; KEY_LEN],
        salt: u32,
        layout: FrameLayout,
        labels: &[&str],
        kind: StreamKind,
    ) -> Self {
        let sk = StreamKey::with_kind(kind, key, salt);
        // (0xFFFF is never a link profile: a pack would mute; every mode has a profile on every
        // layout of the table, `osrf_link_mode::profiles`)
        let beacon = Beacon::new(key, salt, plan.profile().map_or(u16::MAX, |p| p.id), plan.generation, kind);
        TxPump {
            tx: Transmitter::new(plan, sk.clone()),
            switch: None,
            key: sk,
            beacon,
            labels: Labels::new(labels),
            ctl: Control::new(plan.bytes()),
            frame: FrameBuilder::new(layout),
            period: 0,
            pipeline: None,
            gapless: false,
            ctl_bit: None,
            carrier_bytes: 0,
            ib_beacon: [0; control::MAX_LEN],
            ib_beacon_base: None,
            ib_labels: [0; control::MAX_LEN],
            follow: None,
            ib_follow: [0; control::MAX_LEN],
            ib_follow_base: None,
            stats: TxStats::default(),
            last_in: MixBlock::SILENCE,
        }
    }
    /// Mix `mix` (its position on this carrier) is now called `name` (blank: no name, packs
    /// show `Mix N`), from the next labels window on.  The name follows the mix-name rule
    /// (`osrf_link_mode::label`, as the control API's `/mixes/{m}/name` and `[audio] labels`);
    /// a name it refuses leaves the mix with no name and says why.  A window already under way
    /// keeps the names it began with (in band they are encoded at its first period).
    pub fn set_label(&mut self, mix: usize, name: &str) -> Result<(), osrf_link_mode::label::LabelError> {
        self.labels.set(mix, name)
    }
    /// Position `mix` now carries the mix whose rack-wide id is `id` ([`control::NO_MIX_ID`]:
    /// no mix there), from the next labels window on (labels format 4).  A pack follows the id
    /// its user picked to whatever position carries it, so a reorder or a new layout keeps every
    /// pack on its mix; ids are the control API's mix ids + 1 (`osrf_control::State::air_ids`),
    /// and a pump starts with position + 1 ([`Labels::new`]).  An id past
    /// [`control::MAX_MIX_ID`] is refused (false).  The audio at position `mix` changes with the
    /// mix feed. For an operator layout edit, use [`Self::schedule_layout_switch`] and move
    /// the feed and IDs together at [`Self::apply_switch`]. Changing an ID alone has no
    /// generation boundary: it is not a safe way to replace the audio at a position.
    pub fn set_mix_id(&mut self, mix: usize, id: u8) -> bool {
        self.labels.set_id(mix, id)
    }
    /// The names the labels block carries.
    pub fn labels(&self) -> &Labels {
        &self.labels
    }
    /// Carry control in band on a carrier whose blocks are `payload_bytes` long: the last bit
    /// of every block's payload, outside the audio plan (set after the keystream, so a pack
    /// reads it before it knows the key; the beacon's own tag authenticates it).  No period is
    /// given to control.  Refused (false) when the plan leaves no spare bit.  On the
    /// `dual_gapless` carrier a mode's blocks are its own length
    /// ([`osrf_link_mode::LinkMode::dual_frame_bytes`]: 38 bytes behind the 16-bit sync word
    /// for `high_quality` and `low_latency`), and the control bit the last of them; a switch
    /// moves both with the plan, and the PHY frames each block in its format
    /// ([`Phy::set_frame_bytes`]).
    pub fn set_in_band_control(&mut self, payload_bytes: usize) -> bool {
        let bytes = self.tx.plan().mode.dual_frame_bytes(payload_bytes);
        let bit = bytes as u32 * 8 - 1;
        if self.tx.plan().total_bits > bit || bytes > MAX_BLOCK_BYTES {
            return false;
        }
        self.ctl = Control::in_band(self.tx.plan().bytes()).with_mixes(self.tx.plan().n_mixes);
        self.ctl_bit = Some(bit);
        self.carrier_bytes = payload_bytes;
        // every block goes out as the whole payload: a plan shorter than it (direct's 36
        // bytes in 38) would otherwise cut the control bit off
        self.frame = FrameBuilder::new(FrameLayout::bare(bytes));
        true
    }
    /// The in-band control bit `plan`'s blocks would carry it in (the last of its frame).
    fn ctl_bit_for(&self, plan: &BlockPlan) -> Option<u32> {
        self.ctl_bit.map(|_| plan.mode.dual_frame_bytes(self.carrier_bytes) as u32 * 8 - 1)
    }
    /// Write `period`'s control bit into an encoded block; returns the length to send.
    fn put_control_bit(&mut self, period: u32, block: &mut [u8], len: usize) -> usize {
        let Some(pos) = self.ctl_bit else { return len };
        let bit = match self.ctl.bit(period) {
            Some((Kind::Beacon, i)) => {
                // encoded once a window, at its first period (the bit order turns by window:
                // payload bit 0 is not the first sent, `control::beacon_bit`), or at the first
                // period of a window sent at all
                let base = control::BEACON_BITS.base(period);
                if self.ib_beacon_base != Some(base) {
                    self.beacon.encode(&self.key, base, &mut self.ib_beacon);
                    self.ib_beacon_base = Some(base);
                }
                control::payload_bit(&self.ib_beacon, i)
            }
            Some((Kind::Labels, i)) => {
                // one name per mix of the layout; encoded at the window's first period (a switch
                // in the middle of a window sends that copy broken and the packs drop it)
                if i == 0 {
                    let base = self.ctl.labels_bits().base(period);
                    self.labels.encode(self.ctl.label_names, &self.key, base, &mut self.ib_labels);
                }
                control::payload_bit(&self.ib_labels, i)
            }
            None => match self.ctl.follow_bit(period) {
                // the follow window: the announcement while one is held, encoded at the window's
                // first period; zero bits otherwise, and for the rest of a window under way when
                // the hold ends (the payload stops in the period the carrier or the mix leaves)
                Some(i) => {
                    let base = control::FOLLOW_BITS.base(period);
                    if i == 0 {
                        self.ib_follow_base = None;
                        if let Some(f) = self.follow {
                            f.announcement.encode(&self.key, base, &mut self.ib_follow);
                            self.ib_follow_base = Some(base);
                        }
                    }
                    self.follow.is_some() && self.ib_follow_base == Some(base) && control::payload_bit(&self.ib_follow, i)
                }
                None => false,
            },
        };
        let (byte, mask) = ((pos / 8) as usize, 0x80u8 >> (pos % 8));
        let len = len.max(byte + 1);
        block[byte] = if bit { block[byte] | mask } else { block[byte] & !mask };
        len
    }
    pub fn beacon(&self) -> &Beacon {
        &self.beacon
    }
    /// Test hook: the beacon as sent (a rack naming a profile the pack lacks).
    #[cfg(test)]
    pub(crate) fn beacon_mut(&mut self) -> &mut Beacon {
        &mut self.beacon
    }
    /// The period the next step sends.
    pub fn period(&self) -> u32 {
        self.period
    }
    /// Announce a switch (MP5): to `to` (a mode on a layout: a link profile, as the next
    /// generation) and/or to radio profile `radio`, from period `at` (a rack-local choice; at
    /// least [`SWITCH_HOLD`] ahead so the packs hear the announcement).  A link-profile switch
    /// goes into the beacon as the next profile at once; a radio profile is never announced on
    /// air: the packs find it by scanning (`ProfileScan`).  The caller makes
    /// the switch with [`Self::apply_switch`] when [`Self::switch_due`].
    pub fn schedule_switch(
        &mut self,
        to: Option<(&'static LinkMode, &'static [Width])>,
        radio: Option<RadioProfileId>,
        at: u32,
    ) -> Result<(), SwitchError> {
        self.schedule_switch_inner(to, radio, at, false)
    }
    /// An operator edits the active mix list, including a reorder that keeps the same link
    /// profile. Always start a new generation: a position's identity must not change under
    /// the old descriptor. The caller changes feed/IDs and rebuilds codecs at `apply_switch`.
    /// Updated packs wait for verified labels from the new generation before selecting audio
    /// by their kept ID. Older pack firmware does not provide this identity guard.
    /// Uses the existing profile/generation announcement; no switch time is sent on air.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    pub fn schedule_layout_switch(
        &mut self,
        mode: &'static LinkMode,
        layout: &'static [Width],
        at: u32,
    ) -> Result<(), SwitchError> {
        self.schedule_switch_inner(Some((mode, layout)), None, at, true)
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    fn schedule_switch_inner(
        &mut self,
        to: Option<(&'static LinkMode, &'static [Width])>,
        radio: Option<RadioProfileId>,
        at: u32,
        identity_changed: bool,
    ) -> Result<(), SwitchError> {
        if self.switch.is_some() {
            return Err(SwitchError::Busy);
        }
        let plan = match to {
            None => None,
            Some((m, l)) => {
                let profile = osrf_link_mode::profiles::find(m, l).ok_or(SwitchError::NoProfile)?;
                let cur = self.tx.plan();
                if !identity_changed && profile.mode.id == cur.mode.id && profile.layout == cur.layout {
                    None
                } else {
                    let plan = BlockPlan::new(m, l).map_err(|_| SwitchError::NoProfile)?.with_generation(cur.generation.wrapping_add(1) % GENERATIONS);
                    if self.ctl_bit_for(&plan).is_some_and(|b| plan.total_bits > b) || plan.bytes() > MAX_BLOCK_BYTES {
                        return Err(SwitchError::DoesNotFit);
                    }
                    self.beacon.next = Some(profile.id);
                    Some(plan)
                }
            }
        };
        if plan.is_none() && radio.is_none() {
            return Err(SwitchError::Nothing);
        }
        self.switch = Some(Switch { plan, radio, at });
        Ok(())
    }
    /// Announce that this whole carrier moves to `khz` (frequency follow):
    /// the operator picked `khz`; the rack keeps the carrier where it is until period `at`
    /// (rack-local, at least [`FOLLOW_HOLD`] ahead in normal use, never sent) and fills the
    /// follow window with `{new_frequency, key_fingerprint}` meanwhile.  Beacon and labels go on
    /// as before.  When [`Self::follow_due`], the caller calls [`Self::apply_follow`] and retunes
    /// the radio to `khz` before the next step; nothing more goes out on the old frequency.
    pub fn schedule_retune(&mut self, khz: u32, at: u32) -> Result<(), FollowError> {
        let a = Announcement::Retune { khz, fingerprint: self.beacon.fingerprint };
        self.schedule_follow(a, at)
    }
    /// Announce that the mix with rack-wide id `id` (on this carrier now) moves to the rack's
    /// carrier on `khz` (only on the operator's word and with the operator's
    /// "packs follow"): until the hold ends the mix stays here only and the follow window carries
    /// `{mix id, new_frequency, key_fingerprint}`.  The hold ends at the first labels window that
    /// begins at or after `at` (so the packs read the mix gone from the very next labels; the
    /// moment follows the control schedule, never the audio); returns that period.  When
    /// [`Self::follow_due`], the caller calls [`Self::apply_follow`], which takes the mix's id
    /// and name off this carrier's labels, and in the same block period moves the mix's audio:
    /// off this carrier and onto the other one (break before make, never on both).
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    pub fn schedule_mix_move(&mut self, id: u8, khz: u32, at: u32) -> Result<u32, FollowError> {
        if self.labels.position_of(id, self.ctl.label_names).is_none() {
            return Err(FollowError::NoSuchMix);
        }
        let s = self.ctl.labels_bits();
        let mut at = at;
        while s.bit(at) != Some(0) {
            at = at.wrapping_add(1);
        }
        self.schedule_follow(Announcement::MixMove { id, khz, fingerprint: self.beacon.fingerprint }, at)?;
        Ok(at)
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    fn schedule_follow(&mut self, a: Announcement, at: u32) -> Result<(), FollowError> {
        if self.ctl_bit.is_none() {
            return Err(FollowError::NotInBand);
        }
        if self.follow.is_some() {
            return Err(FollowError::Busy);
        }
        if !a.valid() {
            return Err(FollowError::BadFrequency);
        }
        self.follow = Some(Follow { announcement: a, at });
        Ok(())
    }
    /// The follow being announced, if any.
    pub fn pending_follow(&self) -> Option<&Follow> {
        self.follow.as_ref()
    }
    /// Whether the held follow ends before the next step.
    pub fn follow_due(&self) -> bool {
        self.follow.is_some_and(|f| self.period.wrapping_sub(f.at) < u32::MAX / 2)
    }
    /// End the hold (call before the step that sends period `at`): the announcement stops from
    /// this period on.  A mix move takes the mix's id and name off this carrier's positions here;
    /// the caller moves its audio (and retunes the radio, for a retune).  Afterwards nothing about
    /// what left is sent on this carrier.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    pub fn apply_follow(&mut self) -> Option<Follow> {
        let f = self.follow.take()?;
        self.ib_follow_base = None;
        if let Announcement::MixMove { id, .. } = f.announcement {
            while let Some(p) = self.labels.position_of(id, control::MAX_LABELS) {
                self.labels.set_id(p, control::NO_MIX_ID);
                let _ = self.labels.set(p, "");
            }
        }
        Some(f)
    }
    /// Drop a held follow without making it (the operator changed their mind before the hold
    /// ended): the announcement stops.  Packs that stored the frequency keep playing here: what
    /// they wait for (the carrier gone, the mix gone from the labels) does not happen; one that
    /// later loses the carrier anyway tries the stored frequency first and comes back.
    pub fn cancel_follow(&mut self) -> Option<Follow> {
        self.ib_follow_base = None;
        self.follow.take()
    }
    pub fn pending_switch(&self) -> Option<&Switch> {
        self.switch.as_ref()
    }
    /// Cancel a locally refused operation before its boundary. A previously advertised
    /// next profile never becomes current; no feed/descriptor change has taken place.
    pub fn cancel_switch(&mut self) {
        if self.switch.take().is_some_and(|s| s.plan.is_some()) { self.beacon.next = None; }
    }

    /// Whether the announced switch is due before the next step.
    pub fn switch_due(&self) -> bool {
        self.switch.is_some_and(|s| self.period.wrapping_sub(s.at) < u32::MAX / 2)
    }
    /// Make the announced switch (call before the step that sends its period): from here on the
    /// blocks are the new plan's, a generation on, and the beacon names its profile as the one in
    /// force.  The caller rebuilds the encoders for the new plan (from their power-on state)
    /// and retunes the radio for `radio`; a pipelined encode stage loses the
    /// block it holds.  On a packet PHY the caller also sets the new frame layout.
    pub fn apply_switch(&mut self) -> Option<Switch> {
        let sw = self.switch.take()?;
        if let Some(plan) = sw.plan {
            self.tx = Transmitter::new(plan, self.key.clone());
            self.ctl = if self.ctl_bit.is_some() { Control::in_band(plan.bytes()) } else { Control::new(plan.bytes()) }
                .with_mixes(plan.n_mixes);
            if let Some(bit) = self.ctl_bit_for(&plan) {
                // the new mode's block length (and so its control bit and sync word)
                self.ctl_bit = Some(bit);
                self.frame = FrameBuilder::new(FrameLayout::bare(bit as usize / 8 + 1));
            }
            self.beacon.profile = plan.profile().map_or(u16::MAX, |p| p.id);
            self.beacon.generation = plan.generation;
            self.beacon.next = None;
            self.pipeline = None;
        }
        Some(sw)
    }
    /// A new frame layout (a packet PHY after a switch to a plan of another block size).
    pub fn set_frame_layout(&mut self, layout: FrameLayout) {
        self.frame = FrameBuilder::new(layout);
    }
    pub fn plan(&self) -> &BlockPlan {
        self.tx.plan()
    }
    /// The block encoder itself, for a bench that times it alone.
    pub fn tx_mut(&mut self) -> &mut Transmitter {
        &mut self.tx
    }
    /// Read this period's block of every mix from `feed`, encode, and if
    /// that completed a frame send it.  `encoders[i]` belongs to mix `i`;
    /// which inputs feed it is the feed's business (`osrf_audio::input`).
    pub async fn step<P: Phy, F: MixFeed>(
        &mut self,
        phy: &mut P,
        feed: &mut F,
        encoders: &mut [&mut dyn Encoder],
    ) -> Result<(), PhyError> {
        self.step_timed(phy, feed, encoders, None).await
    }
    /// See the `gapless` field: on when the link rate-matches (the packs
    /// then leave control and PHY periods out of their timeline).
    pub fn set_gapless(&mut self, on: bool) {
        self.gapless = on;
    }

    /// [`step`](Self::step) with a microsecond clock: adds the time spent
    /// waiting on the feed, encoding, and in the PHY to `stats`.
    pub async fn step_timed<P: Phy, F: MixFeed>(
        &mut self,
        phy: &mut P,
        feed: &mut F,
        encoders: &mut [&mut dyn Encoder],
        clock: Option<&dyn Fn() -> u32>,
    ) -> Result<(), PhyError> {
        let now = || clock.map_or(0, |c| c());
        let n = self.tx.plan().n_mixes;
        let mut audio = [MixBlock::SILENCE; MAX_MIXES];
        let control = self.ctl.chunk(self.period);
        let dropped = phy.drops(self.period);
        let t0 = now();
        // A control or PHY-dropped period carries no audio; gapless, it takes
        // none from the feed either (the packs leave it out of their timeline).
        if control.is_none() && !dropped || !self.gapless {
            if feed.read_mixes(&mut audio[..n]).await.is_err() {
                // The feed left silence in every mix.
                self.stats.source_errors = self.stats.source_errors.wrapping_add(1);
            }
        }
        let t1 = now();
        self.stats.feed_us = self.stats.feed_us.wrapping_add(t1.wrapping_sub(t0));
        if control.is_none() && !dropped && STEP_PROBE_ON.load(core::sync::atomic::Ordering::Relaxed) {
            // bench: discontinuities in the captured audio itself (before the codec and the air)
            step_check(&self.last_in, &audio[0], self.period, false);
            self.last_in = audio[0];
        }
        if control.is_none() && !dropped {
            self.follow_capture(feed, 0);
        }
        let mut block = [0u8; MAX_BLOCK_BYTES];
        let len = match control {
            Some((kind, i)) => {
                let mut full = [0u8; control::MAX_LEN];
                let sch = match kind {
                    Kind::Beacon => {
                        self.beacon
                            .encode(&self.key, self.ctl.beacon.base(self.period), &mut full);
                        self.ctl.beacon
                    }
                    Kind::Labels => {
                        self.labels
                            .encode(control::CHUNKED_LABELS, &self.key, self.ctl.labels.base(self.period), &mut full);
                        self.ctl.labels
                    }
                };
                let r = sch.slice(i);
                block[..r.len()].copy_from_slice(&full[r]);
                self.tx.plan().bytes()
            }
            None if dropped => self.tx.plan().bytes(),
            None => self
                .tx
                .encode_block(self.period, encoders, &audio[..n], &mut block),
        };
        let len = self.put_control_bit(self.period, &mut block, len);
        self.stats.blocks = self.stats.blocks.wrapping_add(1);
        let t2 = now();
        self.stats.encode_us = self.stats.encode_us.wrapping_add(t2.wrapping_sub(t1));
        let period = self.period;
        self.period = self.period.wrapping_add(1);
        if let Some(frame) = self.frame.push(period, &block[..len]) {
            let slot = phy.next_tx_slot().await;
            phy.set_frame_bytes(frame.len());
            let r = phy.tx(slot.slot, frame).await;
            self.stats.tx_us = self.stats.tx_us.wrapping_add(now().wrapping_sub(t2));
            match r {
                Ok(()) => self.stats.frames = self.stats.frames.wrapping_add(1),
                Err(e) => {
                    self.stats.tx_errors = self.stats.tx_errors.wrapping_add(1);
                    return Err(e);
                }
            }
        }
        Ok(())
    }
    /// [`Self::step_timed`] with each audio block sent a group at a time (D49 S3): the
    /// group's frames from the feed, its encode, its bytes to the PHY, then the next; the BCH
    /// parity and the tag after the last.  Waiting for a block's 16 frames before any of it
    /// went to the air cost every sample up to ~0.25 ms.  A control or PHY-dropped period,
    /// a PHY that cannot send in parts, or a layout of several blocks a frame goes whole.
    pub async fn step_streamed<P: Phy, F: MixFeed>(
        &mut self,
        phy: &mut P,
        feed: &mut F,
        encoders: &mut [&mut dyn Encoder],
        clock: Option<&dyn Fn() -> u32>,
    ) -> Result<(), PhyError> {
        let control = self.ctl.chunk(self.period);
        if control.is_some() || phy.drops(self.period) || self.frame.blocks_per_frame() != 1 || phy.caps().kind != PhyKind::ContinuousStream {
            return self.step_timed(phy, feed, encoders, clock).await;
        }
        let now = || clock.map_or(0, |c| c());
        let n = self.tx.plan().n_mixes;
        let period = self.period;
        let slot = phy.next_tx_slot().await;
        let t0 = now();
        phy.set_frame_bytes(self.frame.layout().frame_bytes());
        phy.tx_begin(slot.slot).await?;
        let side: [u8; MAX_MIXES] = core::array::from_fn(|m| if m < n { encoders[m].side_info() } else { 0 });
        let resync: [u32; MAX_MIXES] = core::array::from_fn(|m| if m < n { encoders[m].resync_field(period) } else { 0 });
        let mut w = self.tx.begin_block(period, &side, &resync);
        RACK_STREAMED_BLOCKS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        let mut audio = [MixBlock::SILENCE; MAX_MIXES];
        let mut sent = 0;
        let (mut feed_us, mut encode_us) = (0u32, 0u32);
        for g in 0..GROUPS_PER_BLOCK {
            let a = now();
            if feed.read_mixes_group(g, &mut audio[..n]).await.is_err() {
                // the feed left silence in the group
                if g == 0 {
                    self.stats.source_errors = self.stats.source_errors.wrapping_add(1);
                }
            }
            let b = now();
            let groups: [osrf_codec::GroupBits; MAX_MIXES] = core::array::from_fn(|m| {
                if m < n {
                    osrf_audio::encode_input_group(encoders[m], &audio[m].left[g], &audio[m].right[g])
                } else {
                    osrf_codec::GroupBits { bits: 0, len: 0 }
                }
            });
            let ready = self.tx.put_group(&mut w, g, &groups);
            encode_us = encode_us.wrapping_add(now().wrapping_sub(b));
            feed_us = feed_us.wrapping_add(b.wrapping_sub(a));
            phy.tx_part(&w.air[sent..ready]).await?;
            sent = ready;
        }
        if STEP_PROBE_ON.load(core::sync::atomic::Ordering::Relaxed) {
            step_check(&self.last_in, &audio[0], period, false);
            self.last_in = audio[0];
        }
        self.follow_capture(feed, 0);
        let c = now();
        let len = self.tx.finish_block(&mut w);
        // the in-band control bit sits after the tag, in bytes not yet sent
        let len = self.put_control_bit(period, &mut w.air, len);
        debug_assert!(self.ctl_bit.is_none_or(|p| p as usize / 8 >= sent));
        encode_us = encode_us.wrapping_add(now().wrapping_sub(c));
        let r = async {
            phy.tx_part(&w.air[sent..len]).await?;
            phy.tx_end().await
        }
        .await;
        self.stats.blocks = self.stats.blocks.wrapping_add(1);
        self.stats.feed_us = self.stats.feed_us.wrapping_add(feed_us);
        self.stats.encode_us = self.stats.encode_us.wrapping_add(encode_us);
        self.stats.tx_us = self.stats.tx_us.wrapping_add(now().wrapping_sub(t0).wrapping_sub(feed_us).wrapping_sub(encode_us));
        self.period = self.period.wrapping_add(1);
        match r {
            Ok(()) => {
                self.stats.frames = self.stats.frames.wrapping_add(1);
                Ok(())
            }
            Err(e) => {
                self.stats.tx_errors = self.stats.tx_errors.wrapping_add(1);
                Err(e)
            }
        }
    }
    pub async fn run<P: Phy, F: MixFeed>(
        &mut self,
        phy: &mut P,
        feed: &mut F,
        encoders: &mut [&mut dyn Encoder],
    ) -> ! {
        loop {
            let _ = self.step(phy, feed, encoders).await;
        }
    }

    /// [`step`](Self::step) with the codecs behind an [`EncodeStage`]
    /// (another core, typically): this period's audio goes to the stage,
    /// and the block packed and sent is the *previous* period's, whose
    /// codec output the stage has had a full period to produce.  One
    /// block (333 µs) of extra latency on the rack.  Control-block
    /// periods carry no audio and are not offered to the stage, so the
    /// encoders skip them exactly as [`step`](Self::step) does.
    pub async fn step_pipelined<P: Phy, F: MixFeed, E: EncodeStage>(
        &mut self,
        phy: &mut P,
        feed: &mut F,
        stage: &mut E,
        clock: Option<&dyn Fn() -> u32>,
    ) -> Result<(), PhyError> {
        let now = || clock.map_or(0, |c| c());
        let n = self.tx.plan().n_mixes;
        let mut audio = [MixBlock::SILENCE; MAX_MIXES];
        let period = self.period;
        self.period = self.period.wrapping_add(1);
        let control = self.ctl.chunk(period);
        let dropped = phy.drops(period);
        let t0 = now();
        // a control or PHY-dropped period carries no audio; gapless, it takes none from the feed
        let carries = control.is_none() && !dropped;
        if (carries || !self.gapless) && feed.read_mixes(&mut audio[..n]).await.is_err() {
            self.stats.source_errors = self.stats.source_errors.wrapping_add(1);
        }
        let t1 = now();
        self.stats.feed_us = self.stats.feed_us.wrapping_add(t1.wrapping_sub(t0));
        if carries && STEP_PROBE_ON.load(core::sync::atomic::Ordering::Relaxed) {
            // bench: discontinuities in the captured audio itself (before the codec and the air)
            step_check(&self.last_in, &audio[0], period, false);
            self.last_in = audio[0];
        }
        if carries {
            for k in 0..8 {
                self.stats.last_samples[k] = audio[0].left[k / 4][k % 4];
            }
            self.follow_capture(feed, 1);
            stage.submit(period, &audio[..n]).await;
        }
        let ts = now();
        self.stats.submit_us = self.stats.submit_us.wrapping_add(ts.wrapping_sub(t1));
        // now the previous period's block, if there is one yet
        let Some((prev, prev_control, prev_dropped)) = self.pipeline.replace((period, control, dropped)) else {
            return Ok(());
        };
        let mut block = [0u8; MAX_BLOCK_BYTES];
        let len = match prev_control {
            Some((kind, i)) => self.control_block(prev, kind, i, &mut block),
            None if prev_dropped => self.tx.plan().bytes(),
            None => {
                let enc = stage.collect(prev).await;
                let tc = now();
                self.stats.collect_us = self.stats.collect_us.wrapping_add(tc.wrapping_sub(ts));
                self.tx.pack_block(prev, &enc, &mut block)
            }
        };
        let len = self.put_control_bit(prev, &mut block, len);
        self.stats.blocks = self.stats.blocks.wrapping_add(1);
        let t2 = now();
        self.stats.encode_us = self.stats.encode_us.wrapping_add(t2.wrapping_sub(t1));
        if let Some(frame) = self.frame.push(prev, &block[..len]) {
            let slot = phy.next_tx_slot().await;
            phy.set_frame_bytes(frame.len());
            let r = phy.tx(slot.slot, frame).await;
            self.stats.tx_us = self.stats.tx_us.wrapping_add(now().wrapping_sub(t2));
            match r {
                Ok(()) => self.stats.frames = self.stats.frames.wrapping_add(1),
                Err(e) => {
                    self.stats.tx_errors = self.stats.tx_errors.wrapping_add(1);
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// The period counter is the capture's clock: when the feed numbers
    /// its blocks and the capture had to drop some (the pump fell behind),
    /// the block that starts the next frame takes the capture's number,
    /// so the packs see the missing periods as lost and conceal them
    /// instead of the whole stream drifting late.  Jumps only land on a
    /// frame boundary, since a frame's blocks are consecutive; `lag` is
    /// how many blocks the pipeline holds between this read and the
    /// frame builder.
    fn follow_capture<F: MixFeed>(&mut self, feed: &F, lag: usize) {
        let Some(seq) = feed.sequence() else { return };
        let bpf = self.frame.blocks_per_frame() as u32;
        let at_frame_start = (self.frame.count() + lag) % bpf as usize == 0;
        if !at_frame_start || seq.wrapping_sub(self.period) >= u32::MAX / 2 {
            return;
        }
        // Whole frames only, and only once a whole frame behind: a pack
        // conceals a 7 ms gap and its codec re-converges, while a block
        // or two dropped every frame kept its predictor from ever
        // converging (crackle, no music, on the SX1262 bench).  The
        // capture queue holds the lag meanwhile.
        let behind = seq.wrapping_sub(self.period);
        let jump = behind / bpf * bpf;
        if jump == 0 {
            return;
        }
        self.stats.skipped = self.stats.skipped.wrapping_add(jump);
        if jump > self.stats.largest_jump {
            self.stats.largest_jump = jump;
            self.stats.last_jump = (self.period, self.period.wrapping_add(jump));
        }
        self.period = self.period.wrapping_add(jump);
    }

    /// A control block's bytes for `period` (its audio is dropped; packs
    /// conceal it).
    fn control_block(&mut self, period: u32, kind: Kind, i: u32, block: &mut [u8]) -> usize {
        let mut full = [0u8; control::MAX_LEN];
        let sch = match kind {
            Kind::Beacon => {
                self.beacon
                    .encode(&self.key, self.ctl.beacon.base(period), &mut full);
                self.ctl.beacon
            }
            Kind::Labels => {
                self.labels
                    .encode(control::CHUNKED_LABELS, &self.key, self.ctl.labels.base(period), &mut full);
                self.ctl.labels
            }
        };
        let r = sch.slice(i);
        block[..r.len()].copy_from_slice(&full[r]);
        self.tx.plan().bytes()
    }
}

/// Where [`RxAudio::step_pipelined`] sends a period's [`DecodeJob`] and
/// gets the decoded block back.  `collect(seq)` follows `submit(seq, ..)`
/// one period later and may wait.
#[allow(async_fn_in_trait)]
pub trait DecodeStage {
    async fn submit(&mut self, seq: u32, job: &DecodeJob);
    async fn collect(&mut self, seq: u32) -> MixBlock;
    /// [`Self::collect`], and whether the stage could not decode the job as asked (a redo
    /// whose saved starting state was gone or of another codec): that block is concealed,
    /// not played.  Never, by default.
    async fn collect_marked(&mut self, seq: u32) -> (MixBlock, bool) {
        (self.collect(seq).await, false)
    }
    /// Whether `submit` would return at once (room for another job whose
    /// result is not collected yet).
    fn can_submit(&self) -> bool {
        true
    }
    /// Whether the next `collect` would return at once (the oldest job out
    /// is done).
    fn collect_ready(&self) -> bool {
        true
    }
    /// Wait until `collect_ready`; cancel-safe (nothing is taken).
    async fn wait_collect_ready(&mut self) {
        while !self.collect_ready() {
            embassy_futures::yield_now().await;
        }
    }
    /// Whether the stage runs the takes' checks (`osrf_audio::check_block`, the costly part
    /// of a take) for the receiver, off its task (D49: the decoder core has room the audio
    /// task's core has not).  Not by default: the task checks its own takes.
    fn checks(&self) -> bool {
        false
    }
    /// Room for another check.
    fn can_submit_check(&self) -> bool {
        false
    }
    /// Check `input` under the context `ctx_gen` names (`Receiver::check_context`); a new
    /// generation's context comes with it.  Results come back in order.
    async fn submit_check(&mut self, _ctx: (u32, &BlockPlan, usize, &StreamKey), _input: &CheckIn) {}
    /// Whether the oldest check out is done.
    fn check_ready(&self) -> bool {
        false
    }
    /// Wait until `check_ready`; cancel-safe.
    async fn wait_check_ready(&mut self) {
        while !self.check_ready() {
            embassy_futures::yield_now().await;
        }
    }
    /// The oldest check's result.
    async fn collect_check(&mut self) -> CheckOut {
        unreachable!("collect_check on a stage without checks")
    }
}

/// A take begun (`Receiver::take_begin`) and waiting for its check, or for the takes before
/// it to finish: they finish in period order.
#[derive(Clone, Copy)]
enum Begun {
    /// A period that carries no audio (control, or one the PHY drops): passed over.
    Skip(u32),
    Lost(u32),
    Check(CheckIn),
}
impl Begun {
    fn period(&self) -> u32 {
        match self {
            Begun::Skip(p) | Begun::Lost(p) => *p,
            Begun::Check(i) => i.period,
        }
    }
}
/// Takes begun and not finished at once.
const BEGUN_DEPTH: usize = 4;

/// Where [`TxPump::step_pipelined`] sends a period's audio and gets the
/// codecs' output back.  `collect(period)` follows `submit(period, ..)`
/// one period later and may wait.
#[allow(async_fn_in_trait)]
pub trait EncodeStage {
    async fn submit(&mut self, period: u32, audio: &[MixBlock]);
    async fn collect(&mut self, period: u32) -> EncodedBlock;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RadioStats {
    pub frames: u32,
    pub blocks: u32,
    pub crc_fail: u32,
    pub rx_errors: u32,
    pub dropped: u32,
    /// Frames dropped for a period header far from the stream.
    pub dropped_far: u32,
    /// Times a run of far frames was believed (the rack restarted).
    pub resynced: u32,
    /// The last far frame's period and the stream period it was far from.
    pub last_far: (u32, u32),
    pub last_rssi_dbm: Option<i16>,
}

impl RadioStats {
    pub const fn new() -> Self {
        RadioStats {
            frames: 0,
            blocks: 0,
            crc_fail: 0,
            rx_errors: 0,
            dropped: 0,
            dropped_far: 0,
            resynced: 0,
            last_far: (0, 0),
            last_rssi_dbm: None,
        }
    }
}

/// One diversity branch's drain task.
pub struct RxRadio<'a, M: RawMutex> {
    layout: FrameLayout,
    branch: u8,
    out: BlockSender<'a, M>,
    /// The frame buffer, here rather than on `step`'s stack: a 2 KB local
    /// in an async fn is zeroed and moved with the future every step
    /// (2026-09-28).
    buf: [u8; 4 + MAX_BLOCK_BYTES * FrameBuilder::MAX_BLOCKS],
    pub stats: RadioStats,
    /// Bench: the last step handed up a partial block.
    pub last_partial: bool,
    /// First period of the last frame accepted.
    last_period: Option<u32>,
    /// A run of frames far from the stream: (their period, how many).
    far_run: Option<(u32, u32)>,
}

/// A frame this many periods (half a second) or more from the last one
/// is suspect until [`FAR_RUN`] consecutive frames agree.
const FAR_PERIODS: u32 = 1500;
const FAR_RUN: u32 = 3;

impl<'a, M: RawMutex> RxRadio<'a, M> {
    /// A packet PHY's frame holds a plan-dependent number of blocks: set
    /// the new layout when the plan changes (stream PHYs are unaffected).
    pub fn set_layout(&mut self, layout: FrameLayout) {
        self.layout = layout;
    }
    pub fn new(layout: FrameLayout, branch: u8, out: BlockSender<'a, M>) -> Self {
        RxRadio {
            layout,
            branch,
            out,
            stats: RadioStats::default(),
            last_partial: false,
            last_period: None,
            far_run: None,
            buf: [0; 4 + MAX_BLOCK_BYTES * FrameBuilder::MAX_BLOCKS],
        }
    }
    /// Receive one frame and push its blocks.  A CRC failure or a PHY error
    /// is counted and swallowed; the caller decides whether to keep going.
    pub async fn step<P: Phy>(&mut self, phy: &mut P) -> Result<(), PhyError> {
        self.last_partial = false;
        let meta = match phy.rx(&mut self.buf).await {
            Ok(m) => m,
            Err(e) => {
                if e != PhyError::Timeout {
                    self.stats.rx_errors = self.stats.rx_errors.wrapping_add(1);
                }
                return Err(e);
            }
        };
        if meta.partial_bits > 0 {
            self.last_partial = true;
            stage_radio(meta.period);
            let c0 = dwt();
            // a block still arriving: straight to the audio task, outside the frame bookkeeping
            let n = meta.len.min(MAX_BLOCK_BYTES);
            // only into spare room: a newer partial supersedes this one, a whole block does not,
            // and partials crowding the channel dropped whole blocks when the audio task fell
            // behind (host simulation, 2026-10-01)
            if self.out.free_capacity() <= CHANNEL_DEPTH / 2 {
                STREAM_RADIO_HELD.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
            if self.out.free_capacity() > CHANNEL_DEPTH / 2 {
                let mut b = RxBlock { period: meta.period, len: n as u8, bytes: [0; MAX_BLOCK_BYTES], branch: self.branch, partial_bits: meta.partial_bits, rssi_dbm: meta.rssi_dbm };
                b.bytes[..n].copy_from_slice(&self.buf[..n]);
                let _ = self.out.try_send(b);
            }
            RX_PARTIAL_SEND_CYCLES.fetch_add(dwt().wrapping_sub(c0), core::sync::atomic::Ordering::Relaxed);
            return Ok(());
        }
        if !meta.crc_ok {
            self.stats.crc_fail = self.stats.crc_fail.wrapping_add(1);
            return Ok(());
        }
        // A frame's period header that lands nowhere near the stream is a
        // corrupted header that got past the CRC (one such frame moved the
        // pack's playout a billion periods ahead on the bench and every
        // real block was stale from then on).  It is believed only when
        // the next frames agree with it: a rack that really restarted.
        if let Some(first) = blocks(&self.layout, &self.buf[..meta.len], meta.period).next().map(|(p, _)| p) {
            let far = |a: u32, b: u32| {
                let d = a.wrapping_sub(b);
                d > FAR_PERIODS && d < u32::MAX - FAR_PERIODS
            };
            // a run continues only with a period a plausible frame or so
            // after the previous far one: stale buffer contents read
            // repeatedly agree with themselves and must not count
            let follows = |a: u32, b: u32| {
                let d = a.wrapping_sub(b);
                d >= 1 && d <= 4 * self.layout.blocks_per_frame as u32
            };
            // (The first frame is taken as it comes: if it was stale buffer
            // contents the playout falls back onto the real stream once
            // that keeps arriving behind it.)
            match self.last_period {
                Some(last) if far(first, last) => {
                    self.stats.last_far = (first, last);
                    match self.far_run {
                        Some((p, n)) if follows(first, p) && n + 1 >= FAR_RUN => {
                            self.far_run = None;
                            self.stats.resynced = self.stats.resynced.wrapping_add(1);
                        }
                        Some((p, n)) if follows(first, p) => {
                            self.far_run = Some((first, n + 1));
                            self.stats.dropped_far = self.stats.dropped_far.wrapping_add(1);
                            return Ok(());
                        }
                        _ => {
                            self.far_run = Some((first, 1));
                            self.stats.dropped_far = self.stats.dropped_far.wrapping_add(1);
                            return Ok(());
                        }
                    }
                }
                _ => self.far_run = None,
            }
            self.last_period = Some(first);
        }
        self.stats.frames = self.stats.frames.wrapping_add(1);
        self.stats.last_rssi_dbm = meta.rssi_dbm;
        let c0 = dwt();
        let air_age = osrf_phy_api::RX_LAST_BIT_AGE_CYC.swap(u32::MAX, core::sync::atomic::Ordering::Relaxed);
        if air_age != u32::MAX {
            RX_AIR_TO_PHY_LAST.store(air_age, core::sync::atomic::Ordering::Relaxed);
        }
        let layout = self.layout;
        for (period, bytes) in blocks(&layout, &self.buf[..meta.len], meta.period) {
            let mut b = RxBlock {
                period,
                len: bytes.len() as u8,
                bytes: [0; MAX_BLOCK_BYTES],
                branch: self.branch,
                partial_bits: 0,
                rssi_dbm: meta.rssi_dbm,
            };
            b.bytes[..bytes.len()].copy_from_slice(bytes);
            if air_age != u32::MAX {
                AIR_CYC[period as usize % 64].store(c0.wrapping_sub(air_age), core::sync::atomic::Ordering::Relaxed);
                AIR_PERIOD[period as usize % 64].store(period, core::sync::atomic::Ordering::Relaxed);
                AIR_SET[period as usize % 64].store(true, core::sync::atomic::Ordering::Release);
                note_air(period, c0.wrapping_sub(air_age));
            }
            stage_radio(period);
            RX_BLOCKS_OFFERED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            if self.out.try_send(b).is_ok() {
                self.stats.blocks = self.stats.blocks.wrapping_add(1);
            } else {
                self.stats.dropped = self.stats.dropped.wrapping_add(1);
            }
        }
        RX_DELIVER_CYCLES.fetch_add(dwt().wrapping_sub(c0), core::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    pub async fn run<P: Phy>(&mut self, phy: &mut P) -> ! {
        loop {
            let _ = self.step(phy).await;
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AudioStats {
    pub replans: u32,
    /// Times the pack followed its mix's id to another position ([`ControlEvent::MixMoved`]).
    pub mix_follows: u32,
    /// Verified-looking beacons of another transmitter (another salt, or another key) turned
    /// away while the pack is held to its own ([`RxAudio::release_transmitter`]).
    pub other_transmitter: u32,
    /// Beacons verified.
    pub beacons: u32,
    /// Per radio (diversity branch): beacon windows that verified on that radio's own control
    /// bits ([`RxAudio`]'s per-radio assembly), whether or not the other radio's did too.
    pub beacons_by: [u32; 2],
    /// Windows (beacon, labels or follow) whose two radios each verified a different payload:
    /// the preferred radio's was taken, whole.
    pub ctl_disagree: u32,
    /// Outages after which the generation had to be confirmed by a beacon again (MP7).
    pub reconfirms: u32,
    pub blocks: u32,
    pub decoded: u32,
    pub concealed: u32,
    pub gated: u32,
    pub sink_errors: u32,
    pub waiting: u32,
    /// Bench: microseconds in the matcher's pull, and in its observe/control.
    pub pull_us: u32,
    pub ctl_us: u32,
    /// Microseconds, only counted by [`RxAudio::step_timed`] and
    /// [`RxAudio::step_pipelined`]; the pipelined step also splits its
    /// produce time into the receiver's take, the submit and the collect.
    pub drain_us: u32,
    pub produce_us: u32,
    pub write_us: u32,
    pub take_us: u32,
    pub submit_us: u32,
    pub collect_us: u32,
    /// Diversity: ties (`RxStats::tie_played`) that played radio A's and radio B's copy while
    /// streaming (ties to the streamed radio) and while not (ties to the RSSI's radio,
    /// `RxAudio::note_streaming`).
    pub ties_streaming: [u32; 2],
    pub ties_unstreamed: [u32; 2],
}

/// The pack's audio task.
/// The pack's key store, as the control block needs it: a fingerprint in,
/// the key out.  "Manual" mode is a lookup that answers for one key only.
pub trait KeyLookup {
    fn key_for(&self, fingerprint: u32) -> Option<[u8; KEY_LEN]>;
}

/// A single key.
pub struct OneKey(pub [u8; KEY_LEN]);
impl KeyLookup for OneKey {
    fn key_for(&self, fingerprint: u32) -> Option<[u8; KEY_LEN]> {
        (osrf_crypto::stream::key_fingerprint(&self.0) == fingerprint).then_some(self.0)
    }
}

/// Beacons in a row that must name the same other format ([`ControlEvent::ForeignBeacon`]) or
/// the same key fingerprint this pack lacks ([`ControlEvent::UnknownKey`]) before it is
/// reported.  Both are read before any tag can be checked (another format's tag is another
/// construction; a key we lack cannot check one), so a beacon window with a wrong control bit
/// in its version byte or fingerprint said either: at a few per cent of wrong control bits the
/// Teensy pack logged "the rack's beacon is format 35 / 67 / 131 / 195 / 34 / 1 / 2, this
/// firmware's is 3" a few times a second (bench 2026-10-18; the Pico 2 pack "format 131" as a
/// carrier came back, 2026-10-17), and a pack not yet keyed could show "Key ???" with a
/// fingerprint no rack has.  Four in a row: a real one is reported 0.4 s after it is heard in
/// band (4 s where control takes periods); with ~20 % of windows naming a wrong version, one of
/// ~8 single-bit flips each time (estimated, as on that bench), about one window in 300 000
/// starts a run of four alike (~9 h in band).
pub const ODD_BEACON_REPEATS: u8 = 4;

/// What a control block changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlEvent {
    /// A verified control block named a key we hold (or a new salt): the
    /// receiver is now keyed for this rack.
    Keyed { fingerprint: u32, salt: u32, kind: StreamKind },
    /// The rack runs (or, from a block of the announced generation, now runs) another link
    /// profile than this receiver was built for: the caller rebuilds with [`plan_for`] and
    /// [`RxAudio::replan`], and a decoder for the new codec.  Muted until then.
    PlanChanged { profile: ProfileId, generation: u8 },
    /// The rack runs a link profile this build does not have (or cannot fit): muted, and the UI
    /// should say "unsupported profile" (MP6).  Reported once per profile id.
    Unsupported { profile: ProfileId },
    /// A control block named a key we do not hold (in [`ODD_BEACON_REPEATS`] beacons in a row).
    UnknownKey { fingerprint: u32 },
    /// A beacon of another format version than this build's
    /// ([`control::BEACON_VERSION`]): the rack and this pack need the same firmware generation.
    /// Reported once [`ODD_BEACON_REPEATS`] beacons in a row said so.
    ForeignBeacon { version: u8 },
    /// A verified labels block arrived (see [`RxAudio::labels`]).
    Labels,
    /// A verified labels block put the mix this pack's user picked (its mix id) at another
    /// position than the one playing, and the receiver now decodes position `to` (labels format
    /// 4): the operator reordered the mixes or changed the layout.  The caller gives `step` a
    /// decoder of position `to`'s width from the next call, as after [`RxAudio::set_mix`].
    /// Only within this carrier: a pack never changes carrier on its own.
    MixMoved { from: usize, to: usize, id: u8 },
    /// A verified follow announcement of this pack's rack (its fingerprint, tag under the key in
    /// use): the whole carrier is moving to `khz` (frequency follow).  The
    /// pack keeps playing; the caller stores `khz` (`osrf_audio::follow::Tuner::announce`) and
    /// moves both radios there once the carrier is gone.  Reported when the stored frequency
    /// changes, not for every copy.
    Retune { khz: u32 },
    /// A verified announcement that the mix this pack's user picked (its mix id) is moving to the
    /// rack's carrier on `khz`.  The pack keeps playing it here; the caller stores `khz` as
    /// for [`Self::Retune`].  Packs on other mixes never see this.
    MixLeaving { id: u8, khz: u32 },
    /// The carrier's verified labels no longer list the mix this pack's user picked, and a move
    /// of it to `khz` is stored: the caller puts **both** radios on `khz` now
    /// (`Tuner::follow_now`) and calls [`RxAudio::on_retune`].  Reported for each labels block
    /// until it does.
    MixLeft { id: u8, khz: u32 },
}

/// A follow a pack stored from a verified announcement: the frequency, and the mix id for a mix
/// move ([`control::NO_MIX_ID`]: the whole carrier).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingFollow {
    pub khz: u32,
    pub id: u8,
}

/// The block plan a [`ControlEvent::PlanChanged`] names.
pub fn plan_for(profile: ProfileId, generation: u8) -> Option<BlockPlan> {
    PlanEntry::from_id(generation, profile)?.plan().ok()
}

/// The pack's audio task.
pub struct RxAudio<'a, M: RawMutex> {
    rx: Receiver,
    /// The link profile the rack runs and this build lacks, while it does (MP6).
    unsupported: Option<ProfileId>,
    /// An event found during a take (a block of the announced generation): handed out by the
    /// step that follows.
    take_event: Option<ControlEvent>,
    /// The newest whole block's period.
    last_arrival: Option<u32>,
    /// The newest period a block verified at, moved on in [`CONTINUITY_STEP`]s, for
    /// [`RECONFIRM_GAP`].
    last_verified: Option<u32>,
    /// `stats.blocks` (the takes, one a period, lost or not) at the last block that verified.
    verified_at: u32,
    playout: Playout,
    output_peak: u32,
    /// The last block written to the sink (bench inspection).
    pub last_out: MixBlock,
    /// Jobs handed to a decode stage, and the one due back next.
    pipe_seq: u32,
    /// The job out on the pipelined path, and whether its period was lost.
    pipe_pending: Option<(u32, bool)>,
    /// Decode jobs out to the stage on the matched pipelined path (oldest first), with
    /// whether each period was lost.
    pipe_q: [(u32, bool); 2],
    pipe_n: usize,
    /// Arrival-driven path: the next period to hand to the stage (the stage
    /// gets every period in order, present or not), and the periods out to
    /// it with whether each was lost, oldest first.
    decode_next: Option<u32>,
    ad_q: [(u32, bool); AD_DEPTH],
    /// Each queued job's groups (first, end): a streamed block goes out in parts.
    ad_range: [(u8, u8); AD_DEPTH],
    /// Each queued job is a redo (or cascade) of a streamed block from the other radio's copy
    /// than the one that streamed (PBV R1, [`DacLink::push_groups_from`]).
    ad_other: [bool; AD_DEPTH],
    /// The blocks being streamed: the one taken next, and those after it while every block
    /// before each is wholly streamed (D49 pipelining).
    streams: [Option<Streaming>; osrf_audio::STATE_SLOTS],
    /// Takes begun and not finished, oldest first (`DecodeStage::checks`); `decode_next` is
    /// the period after the last finished.
    begun: [Option<Begun>; BEGUN_DEPTH],
    begun_head: usize,
    begun_len: usize,
    /// The newest block still arriving that `drain` took off the input: streamed once the
    /// arrivals before it are in (they move the decode cursor to it).
    held_partial: Option<RxBlock>,
    /// Diversity: the branch whose partial block of a period came first, by period % 16; the
    /// other branch's partials of that period are dropped ([`Self::partial_wanted`]).
    partial_owner: [(u32, u8); 16],
    /// Diversity: a block from a second branch has been seen; the preferred branch (whose copy
    /// last played, [`Self::note_branch`]); the branch of each period's first copy offered, by
    /// period % 16; a whole block from the other branch held until the preferred one's copy
    /// of its period (or a later block) arrives; the receiver's alternates count last seen.
    two_branches: bool,
    pref_branch: u8,
    first_branch: [(u32, u8); 16],
    held_whole: Option<RxBlock>,
    /// Diversity: the last period each branch handed up whole, and the period whose take has
    /// waited a step for the other branch's copy ([`Self::take_waits`]).
    last_whole: [u32; 2],
    take_waited: Option<u32>,
    alternates_seen: u32,
    /// Diversity: the branch whose copy the last take played (`None`: one branch, or no copy
    /// passed), from [`Self::note_branch`].
    played_branch: Option<u8>,
    /// The receiver's paired-take and paired-tag counts last seen (the host simulation charges
    /// each one).
    paired_seen: u32,
    paired_tags_seen: u32,
    /// Takes in a row that found the preferred branch's copy missing (the other's played).
    pref_misses: u8,
    /// The receiver's tie-to-the-second count and ties per radio last seen (`RxStats`).
    tie_seconds_seen: u32,
    tie_played_seen: [u32; 2],
    /// Which radio a paired take's tie goes to, from the radios' RSSI ([`RssiPref`]).
    rssi_pref: RssiPref,
    /// The pack is streaming for the ties' sake ([`Self::note_streaming`]): ties go to the
    /// radio whose partials stream (`pref_branch`), not the RSSI's; and the takes in a row
    /// that did not stream, toward leaving it.
    tie_streaming: bool,
    tie_unstreamed_run: u16,
    /// The branches (bit per branch) that handed up a partial of each period, by period % 16:
    /// a branch with a partial of a period has its whole block on the way.
    partial_seen: [(u32, u8); 16],
    ad_head: usize,
    ad_len: usize,
    /// The sink side running as its own task (see [`DacLink`]): the playout
    /// lives there and decoded blocks go there.
    dac: Option<&'static DacLink>,
    /// The playout's restart + resync count last seen by the arrival side.
    ad_generation: u32,
    /// Concealment on the played audio (see [`PLC_MODE`]); whether the last
    /// period produced was lost or gated.
    plc: Plc,
    last_lost: bool,
    /// The PHY's own periods, left out of the timeline when rate-matched.
    drops: DropSchedule,
    /// Rate-matched: control and PHY periods are not part of the audio.
    gapless: bool,
    /// Audio periods counted up to `progress_period` (the matcher's source
    /// progress), advanced a period at a time: the closed forms cost ~50 us
    /// of 64-bit division per block on the RP2350.
    progress: (u32, u64),
    input: BlockReceiver<'a, M>,
    ctl: Control,
    /// Every control payload's assembler is one per radio (diversity branch, `RxBlock::branch`),
    /// fed only that radio's blocks or control bits, and each radio's payload is checked on its
    /// own bits, every time, whatever the other's check said.  A payload is taken if either
    /// radio's verifies; if both verify the same window and differ, the preferred radio's is
    /// taken whole.  No bit of one radio's copy ever enters the other's payload (2026-10-18:
    /// until then a window took each period's bit from whichever copy came first, so it was
    /// put together from both radios' copies before its check).
    beacon_asm: [Assembler; 2],
    labels_asm: [Assembler; 2],
    /// In-band control: the payload bit every block's control bit is in, and its assemblers
    /// (per radio, as above).
    ctl_bit: Option<u32>,
    beacon_bits: [control::BeaconBits; 2],
    labels_bits: [control::LabelsBits; 2],
    follow_bits: [control::FollowBits; 2],
    /// The beacon window last accepted: its base period, the radio whose own window verified,
    /// and the body (a window of the same base from the other radio is only checked, and taken
    /// instead only when it is the preferred radio's and its body differs).
    beacon_win: Option<(u32, u8, [u8; control::BEACON_LEN - 4])>,
    /// As `beacon_win` for the labels and the follow window: base period and radio.
    labels_win: Option<(u32, u8)>,
    follow_win: Option<(u32, u8)>,
    /// The follow stored from a verified announcement (one at a time).
    pending_follow: Option<PendingFollow>,
    /// A kept mix identity is unresolved after retuning/replanning, or absent from the verified
    /// list. This is selection validity, independent of the per-block loss/PLC policy.
    awaiting_mix: bool,
    /// After a plan/generation change, reject labels windows older than this local arrival,
    /// then advance with accepted windows. A cached old window cannot resolve the new list;
    /// advancing the floor also permits long-running receivers across period wrapping.
    labels_after: Option<u32>,
    /// A move to a differently sized position needs the caller's decoder rebuild before
    /// decoding or streaming resumes. Repeated until acknowledged, even if drain saw labels
    /// or another informational event after the move.
    decoder_move: Option<ControlEvent>,
    /// Keyed and held to that transmitter (key fingerprint and salt): a beacon of any other,
    /// the same rack's other carrier included, is not accepted (2026-10-16, Jacob), so a pack
    /// that lost its carrier and searches comes back only to its own.  Released by a
    /// verified mix-move follow ([`Self::on_retune`]) or by the user's deliberate choice
    /// ([`Self::release_transmitter`]).
    held_to_transmitter: bool,
    keyed: Option<(u32, u32)>,
    /// No arrival reaches the playout before the first key (`hold_until_keyed`).
    hold_until_keyed: bool,
    /// The stream construction the key was built for.
    key_kind: Option<StreamKind>,
    beacon: Option<Beacon>,
    /// Per radio, the foreign format or unknown key the last beacons named, and how many in a
    /// row ([`ODD_BEACON_REPEATS`]).
    odd_beacon: [(Option<ControlEvent>, u8); 2],
    labels: Option<Labels>,
    /// Sink-clock rate matching (`with_rate_matching`): decoded blocks
    /// go through the matcher at the air rate and come out at the DAC's.
    matcher: Option<RateMatcher<2>>,
    /// Output gain in 1/256 (256 = unity), from `set_volume`.
    gain: u32,
    /// The mix asked for (profile or UI), before clamping to the plan:
    /// what a rebuild for a bigger plan goes back to.
    mix_wanted: usize,
    /// The mix this pack's user picked, by the rack's mix id (labels format 4), and the rack it
    /// belongs to ([`Self::mix_ref`]).
    mix_ref: MixRef,
    /// The picked mix's id is on none of the carrier's positions (the operator removed the mix
    /// or moved it to another carrier): the pack plays on at its position and says so.
    mix_gone: bool,
    pub stats: AudioStats,
}

/// The mix a pack's user picked, as the rack names it: its mix id (labels format 4) and the
/// rack that numbered it.  Ids are the rack's own, so an id only means something with the key
/// fingerprint and salt of the beacon whose labels carried it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MixRef {
    /// [`control::NO_MIX_ID`]: not learned yet (the pack adopts the id at the position it plays
    /// from the next labels block).
    pub id: u8,
    /// The rack's 24-bit key fingerprint, once known.
    pub fingerprint: Option<u32>,
    /// The transmitter's salt, once known (a reference restored from flash keeps only the
    /// fingerprint and takes the salt from the first labels block that confirms it).
    pub salt: Option<u32>,
}

/// Volume 0–100 → gain in 1/256: 100 is unity, the rest a square law so
/// the knob feels even; 0 is silence.
pub const fn volume_gain(volume: u8) -> u32 {
    let v = if volume > 100 { 100 } else { volume as u32 };
    v * v * 256 / 10_000
}

impl<'a, M: RawMutex> RxAudio<'a, M> {
    /// `depth` is the playout lead in blocks: at least one frame's worth
    /// on a packet PHY, one or two blocks on a stream PHY.  Starts with
    /// the open key; the first verified control block keys it.
    pub fn new(
        plan: BlockPlan,
        mix: usize,
        listen: Listen,
        depth: u32,
        input: BlockReceiver<'a, M>,
    ) -> Self {
        let ctl = Control::new(plan.bytes());
        RxAudio {
            rx: Receiver::new(plan, open_key(), mix, listen),
            unsupported: None,
            take_event: None,
            last_arrival: None,
            last_verified: None,
            verified_at: 0,
            playout: Playout::new(depth),
            output_peak: 0,
            last_out: MixBlock::SILENCE,
            pipe_seq: 0,
            pipe_pending: None,
            pipe_q: [(0, false); 2],
            pipe_n: 0,
            decode_next: None,
            ad_q: [(0, false); AD_DEPTH],
            ad_range: [(0, GROUPS_PER_BLOCK as u8); AD_DEPTH],
            ad_other: [false; AD_DEPTH],
            streams: [None; osrf_audio::STATE_SLOTS],
            begun: [None; BEGUN_DEPTH],
            begun_head: 0,
            begun_len: 0,
            held_partial: None,
            partial_owner: [(u32::MAX, 0); 16],
            two_branches: false,
            pref_branch: 0,
            first_branch: [(u32::MAX, 0); 16],
            held_whole: None,
            last_whole: [u32::MAX; 2],
            take_waited: None,
            alternates_seen: 0,
            played_branch: None,
            paired_seen: 0,
            paired_tags_seen: 0,
            pref_misses: 0,
            tie_seconds_seen: 0,
            tie_played_seen: [0; 2],
            rssi_pref: RssiPref::new(),
            tie_streaming: false,
            tie_unstreamed_run: 0,
            partial_seen: [(u32::MAX, 0); 16],
            ad_head: 0,
            ad_len: 0,
            dac: None,
            ad_generation: 0,
            plc: Plc::new(),
            last_lost: false,
            drops: DropSchedule::NONE,
            gapless: false,
            progress: (0, 0),
            input,
            ctl,
            beacon_asm: [Assembler::new(ctl.beacon); 2],
            labels_asm: [Assembler::new(ctl.labels); 2],
            ctl_bit: None,
            beacon_bits: [control::BeaconBits::new(); 2],
            labels_bits: [control::LabelsBits::new(ctl.label_names); 2],
            follow_bits: [control::FollowBits::new(); 2],
            beacon_win: None,
            labels_win: None,
            follow_win: None,
            pending_follow: None,
            awaiting_mix: false,
            labels_after: None,
            decoder_move: None,
            held_to_transmitter: false,
            keyed: None,
            hold_until_keyed: false,
            key_kind: None,
            beacon: None,
            odd_beacon: [(None, 0); 2],
            labels: None,
            matcher: None,
            gain: 256,
            mix_wanted: mix,
            mix_ref: MixRef::default(),
            mix_gone: false,
            stats: AudioStats::default(),
        }
    }
    /// Decode mix `mix` from now on; the caller gives `step` a decoder of
    /// that mix's width from the next call.  The user's pick: the pack takes the mix id at that
    /// position as the mix to follow (from the labels it has, or from the next ones), and any
    /// "mix moved or removed" hint ends.
    pub fn set_mix(&mut self, mix: usize) {
        self.decoder_move = None;
        self.mix_wanted = mix;
        self.rx.set_mix(mix);
        self.mix_gone = false;
        self.mix_ref = MixRef::default();
        // a move stored for the mix picked before no longer concerns this pack
        if self.pending_follow.is_some_and(|p| p.id != control::NO_MIX_ID) {
            self.pending_follow = None;
        }
        self.found_mix();
        if let (Some(l), Some((fp, salt))) = (self.labels, self.keyed) {
            self.adopt(&l, fp, salt);
        }
    }
    /// Follow mix `r` (a reference the pack kept, e.g. in flash across a power cycle): from the
    /// next labels block of that rack the pack plays the position carrying `r.id`.  A labels
    /// block of another rack drops it (the pack keeps its position and adopts that rack's id
    /// there).  [`control::NO_MIX_ID`] forgets the reference.
    pub fn set_mix_ref(&mut self, r: MixRef) {
        self.mix_ref = if r.id == control::NO_MIX_ID || r.id > control::MAX_MIX_ID { MixRef::default() } else { r };
        self.mix_gone = false;
        if self.mix_ref.id != control::NO_MIX_ID {
            self.awaiting_mix = true;
            self.rx.set_blocked(true);
            if let Some(l) = self.labels {
                self.on_labels(l);
            }
        } else {
            self.found_mix();
        }
    }
    /// The mix this pack follows: the rack's id for the mix its user picked, and the rack's
    /// identity ([`MixRef`]); `id` is [`control::NO_MIX_ID`] until a labels block taught it.
    pub fn mix_ref(&self) -> MixRef {
        self.mix_ref
    }
    /// Whether the picked mix is on none of this carrier's positions (labels format 4): removed
    /// by the operator or moved to another carrier. The pack waits without selecting another
    /// mix; the UI says "mix moved or removed". Ends when the id comes back or the user
    /// picks a mix.
    pub fn mix_gone(&self) -> bool {
        self.mix_gone
    }
    /// Take the id at the position playing as the picked mix's, for rack `(fp, salt)`.
    fn adopt(&mut self, l: &Labels, fp: u32, salt: u32) {
        let id = l.id(self.rx.mix());
        self.mix_ref = if id == control::NO_MIX_ID {
            MixRef::default()
        } else {
            MixRef { id, fingerprint: Some(fp), salt: Some(salt) }
        };
    }
    /// A verified labels block `l`: keep it, and follow the picked mix's id to its position
    /// (labels format 4).  Only positions of this carrier: the pack never changes carrier.
    fn on_labels(&mut self, l: Labels) -> ControlEvent {
        self.labels = Some(l);
        let Some((fp, salt)) = self.keyed else { return ControlEvent::Labels };
        let r = self.mix_ref;
        // an id is the rack's own: another rack's (or transmitter's) means nothing here
        let ours = r.id != control::NO_MIX_ID
            && r.fingerprint.is_none_or(|f| f == fp)
            && r.salt.is_none_or(|s| s == salt);
        if !ours {
            self.mix_gone = false;
            self.adopt(&l, fp, salt);
            self.found_mix();
            return ControlEvent::Labels;
        }
        self.mix_ref = MixRef { id: r.id, fingerprint: Some(fp), salt: Some(salt) };
        let from = self.rx.mix();
        match l.position_of(r.id, self.rx.plan().n_mixes) {
            Some(to) if to == from => {
                self.mix_gone = false;
                self.found_mix();
                ControlEvent::Labels
            }
            Some(to) => {
                self.mix_gone = false;
                self.mix_wanted = to;
                self.rx.set_mix(to);
                self.stats.mix_follows = self.stats.mix_follows.wrapping_add(1);
                let event = ControlEvent::MixMoved { from, to, id: r.id };
                if self.rx.plan().layout[from] != self.rx.plan().layout[to] {
                    self.decoder_move = Some(event);
                    self.awaiting_mix = true;
                    self.rx.set_blocked(true);
                } else {
                    self.found_mix();
                }
                event
            }
            None => {
                // No fallback to another mix. Retune only for a verified operator move,
                // never to search for this ID on another carrier.
                self.mix_gone = true;
                self.awaiting_mix = true;
                self.rx.set_blocked(true);
                self.gone_event(r.id)
            }
        }
    }
    /// The picked mix (`id`) is on none of the carrier's positions: [`ControlEvent::MixLeft`] if a
    /// move of it is stored, else plain labels.
    #[inline(never)]
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    fn gone_event(&self, id: u8) -> ControlEvent {
        match self.pending_follow {
            Some(p) if p.id == id => ControlEvent::MixLeft { id, khz: p.khz },
            _ => ControlEvent::Labels,
        }
    }
    /// Verified labels resolve the picked ID after a retune/replan, or its reactivation.
    /// Release selection blocking only when the beacon also confirms the plan.
    fn found_mix(&mut self) {
        if self.awaiting_mix && self.decoder_move.is_none() {
            self.end_awaiting_mix();
        }
    }
    #[inline(never)]
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    fn end_awaiting_mix(&mut self) {
        self.awaiting_mix = false;
        // Any move this pack followed is done with.
        if self.pending_follow.is_some_and(|p| p.id != control::NO_MIX_ID) {
            self.pending_follow = None;
        }
        if self.plan_confirmed() {
            self.rx.set_blocked(false);
        }
    }
    /// After handling `MixMoved`, the caller has installed the destination position's
    /// decoder (and updated any decoder core). A width-changing move stays blocked until
    /// this acknowledgement; an event alone must never decode a block with the old width.
    pub fn mix_decoder_ready(&mut self) {
        self.decoder_move = None;
        if self.labels.is_some_and(|l| l.id(self.rx.mix()) == self.mix_ref.id) {
            self.found_mix();
        }
    }
    /// The last verified beacon names the plan the receiver runs.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    fn plan_confirmed(&self) -> bool {
        self.unsupported.is_none()
            && self.beacon.is_some_and(|b| {
                PlanEntry::from_id(b.generation, b.profile).is_some_and(|e| self.rx.plan().plan_entry().is_some_and(|o| o.same(&e)))
            })
    }
    /// The follow this pack stored from a verified announcement, if any (for the caller to keep in
    /// flash: `frequency_follow.md` B1).
    pub fn pending_follow(&self) -> Option<PendingFollow> {
        self.pending_follow
    }
    /// Give back a follow kept across a power cycle (or `None` to forget it).  A mix move counts
    /// only for the mix reference it was stored with ([`Self::set_mix_ref`] first).
    pub fn set_pending_follow(&mut self, p: Option<PendingFollow>) {
        self.pending_follow = p.filter(|p| p.khz != 0);
    }
    /// The caller has put both radios on `khz` (a follow, or a step of the recovery order).  If
    /// that is the stored follow's frequency, the follow is done with: for a mix move the pack
    /// mutes until the new carrier's labels say where the mix is, and takes the new carrier's
    /// salt for its mix reference (the id is the rack's, the salt the transmitter's).
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    pub fn on_retune(&mut self, khz: u32) {
        self.labels_after = None;
        self.decoder_move = None;
        // windows begun on the old frequency are no use.  The beacon's too: kept, the window a
        // retune cut short was handed out at the first bit heard on the new frequency (a later
        // window's start closes it) and could stand there, keying the pack to the transmitter
        // it had just left (2026-10-18, `sim_follow` seed 1: keyed to carrier B back on A, held
        // to it, every beacon of A refused from then on)
        self.beacon_bits = [control::BeaconBits::new(); 2];
        self.beacon_asm = [Assembler::new(self.ctl.beacon); 2];
        self.labels_asm = [Assembler::new(self.ctl.labels); 2];
        self.labels_bits = [control::LabelsBits::new(self.ctl.label_names); 2];
        self.follow_bits = [control::FollowBits::new(); 2];
        self.beacon_win = None;
        self.labels_win = None;
        self.follow_win = None;
        let Some(p) = self.pending_follow.filter(|p| p.khz == khz) else { return };
        if p.id != control::NO_MIX_ID && p.id == self.mix_ref.id {
            // the verified announcement named this carrier: its transmitter (the same key, its
            // own salt) is the one to key to now.  The move stays stored until this carrier's
            // labels list the mix ([`Self::end_awaiting_mix`]): a pack that does not key here
            // before its tuner goes back to the old carrier follows again when the old
            // carrier's labels still lack the mix, instead of staying there for good
            // (2026-10-18, `sim_follow` seed 1)
            self.held_to_transmitter = false;
            self.mix_ref.salt = None;
            self.labels = None;
            self.awaiting_mix = true;
            self.rx.set_blocked(true);
        } else {
            self.pending_follow = None;
        }
    }
    /// The user chose deliberately (another channel from the menu, a scan's pick, a new
    /// pairing): the next verified beacon of any rack whose key the pack holds keys it, and the
    /// pack is held to that transmitter from then on.
    pub fn release_transmitter(&mut self) {
        self.held_to_transmitter = false;
    }
    /// The transmitter (key fingerprint, salt) the pack is held to, if any.
    pub fn held_transmitter(&self) -> Option<(u32, u32)> {
        self.keyed.filter(|_| self.held_to_transmitter)
    }
    /// Muted until the carrier the picked mix moved to says where it is.
    pub fn awaiting_mix(&self) -> bool {
        self.awaiting_mix
    }
    /// A verified follow window: a retune of the whole carrier, or a move of the picked mix.
    #[inline(never)]
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    fn on_follow_bit(&mut self, br: usize, period: u32, bit: bool) -> Option<ControlEvent> {
        // merged across this radio's own windows (`FollowBits`), checked
        // once on this radio's bits whatever the other radio's check said
        let c = self.follow_bits[br].push(period, bit)?;
        self.keyed?;
        let a = self.follow_bits[br].verify(&c, self.rx.key())?;
        self.on_announcement(br, a, c.base)
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    fn on_announcement(&mut self, br: usize, a: Announcement, base: u32) -> Option<ControlEvent> {
        let (fp, salt) = self.keyed?;
        if a.fingerprint() != fp {
            return None;
        }
        let (p, ev) = match a {
            Announcement::Retune { khz, .. } => (PendingFollow { khz, id: control::NO_MIX_ID }, ControlEvent::Retune { khz }),
            Announcement::MixMove { id, khz, .. } => {
                let r = self.mix_ref;
                let ours = r.id == id && r.fingerprint.is_none_or(|f| f == fp) && r.salt.is_none_or(|s| s == salt);
                if !ours {
                    return None;
                }
                (PendingFollow { khz, id }, ControlEvent::MixLeaving { id, khz })
            }
        };
        if self.pending_follow == Some(p) {
            return None;
        }
        // the other radio's own window of the same base stands (as `beacon_window`) unless this
        // one differs and is the preferred radio's
        if self.follow_win.is_some_and(|(wb, wbr)| wb == base && wbr as usize != br) {
            self.stats.ctl_disagree = self.stats.ctl_disagree.wrapping_add(1);
            if br != self.rx.preferred() as usize {
                return None;
            }
        }
        self.follow_win = Some((base, br as u8));
        self.pending_follow = Some(p);
        Some(ev)
    }
    /// The rack's beacon named another mode or layout
    /// ([`ControlEvent::PlanChanged`]): rebuild the receiver and the
    /// control schedule for it, keeping the key, the mix index (clamped)
    /// and the listen preference.  The caller swaps in a decoder for the
    /// mix's new width and, on a packet PHY, gives the radio drains the
    /// new [`FrameLayout`].
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    pub fn replan(&mut self, plan: BlockPlan) {
        self.decoder_move = None;
        self.labels_after = Some(self.last_arrival.unwrap_or(self.rx.period()));
        self.awaiting_mix |= self.mix_ref.id != control::NO_MIX_ID;
        let mix = self.mix_wanted.min(plan.n_mixes - 1);
        let listen = self.rx.listen();
        let key = self.rx.key().clone();
        let mut rx = Receiver::new(plan, key, mix, listen);
        rx.set_key(self.rx.key().clone());
        // what the beacon said each generation is goes on (a fast switch had no beacon since)
        rx.set_entries(self.rx.entries());
        rx.set_preferred(self.rx.preferred());
        self.rx = rx;
        // Receiver counters restart with the new plan. Their accounting baselines must
        // restart too; cumulative AudioStats and the current branch preference survive.
        self.alternates_seen = self.rx.stats.alternates;
        self.paired_seen = self.rx.stats.paired;
        self.paired_tags_seen = self.rx.stats.paired_tags;
        self.tie_seconds_seen = self.rx.stats.tie_seconds;
        self.tie_played_seen = self.rx.stats.tie_played;
        // A position may now carry another ID, even when the profile itself is unchanged.
        self.rx.set_blocked(self.awaiting_mix);
        self.take_event = None;
        let ctl = if self.ctl_bit.is_some() { Control::in_band(plan.bytes()) } else { Control::new(plan.bytes()) }
            .with_mixes(plan.n_mixes);
        self.ctl = ctl;
        self.beacon_asm = [Assembler::new(ctl.beacon); 2];
        self.labels_asm = [Assembler::new(ctl.labels); 2];
        // the labels' length and interval follow the layout: a window begun under the old one
        // is dropped
        self.labels_bits = [control::LabelsBits::new(ctl.label_names); 2];
        self.labels = None;
        self.labels_win = None;
        self.stats.replans = self.stats.replans.wrapping_add(1);
    }
    /// Control rides in band on a carrier whose blocks are `payload_bytes` long (the last
    /// bit of every block, [`TxPump::set_in_band_control`]): no period is a control period.
    /// The radio side must hand up whole payloads ([`FrameLayout::bare`] of the payload).
    pub fn set_in_band_control(&mut self, payload_bytes: usize) {
        self.ctl = Control::in_band(self.rx.plan().bytes()).with_mixes(self.rx.plan().n_mixes);
        self.labels_bits = [control::LabelsBits::new(self.ctl.label_names); 2];
        self.ctl_bit = Some(payload_bytes as u32 * 8 - 1);
    }
    /// An arrived block's in-band control bit into its payload's assembler, the one of the radio
    /// (branch) the block came from: each radio's windows hold only its own bits.
    fn take_control_bit(&mut self, b: &RxBlock, keys: &dyn KeyLookup) -> Option<ControlEvent> {
        // the last bit of the block as it came (a `dual_gapless` block is 38 or 39 bytes by its
        // sync word, `osrf_link_mode::LinkMode::dual_frame_bytes`), never past the carrier's
        let pos = self.ctl_bit?.min((b.len as u32 * 8).saturating_sub(1));
        let br = (b.branch as usize).min(1);
        let (byte, shift) = ((pos / 8) as usize, 7 - pos % 8);
        if byte >= b.len as usize {
            return None;
        }
        let bit = (b.bytes[byte] >> shift) & 1 != 0;
        let Some(k) = self.ctl.bit(b.period) else {
            // in band (a control bit is set), and not a beacon's or a labels' period: the follow
            // window's, if any (`Control::follow_bit`)
            control::FOLLOW_BITS.bit(b.period)?;
            return self.on_follow_bit(br, b.period, bit);
        };
        match k {
            (Kind::Beacon, _) => {
                let c = self.beacon_bits[br].push(b.period, bit)?;
                let mut bits = self.beacon_bits[br];
                let ev = self.beacon_window(br, c.base, &c.bytes, keys, &mut |key| bits.verify(&c, key));
                self.beacon_bits[br] = bits;
                ev
            }
            (Kind::Labels, _) => {
                // merged across this radio's own windows (`LabelsBits`),
                // checked once on this radio's bits whatever the other radio's check said
                let c = self.labels_bits[br].push(b.period, bit)?;
                let l = self.labels_bits[br].verify(&c, self.rx.key())?;
                self.labels_window(br, c.base, l)
            }
        }
    }
    pub fn plan(&self) -> &BlockPlan {
        self.rx.plan()
    }
    pub fn mix(&self) -> usize {
        self.rx.mix()
    }
    /// Output volume 0–100 ([`volume_gain`]), applied after decoding.
    pub fn set_volume(&mut self, volume: u8) {
        self.gain = volume_gain(volume);
        if let Some(l) = self.dac {
            l.gain.store(self.gain, core::sync::atomic::Ordering::Relaxed);
        }
    }
    /// Follow the air clock through a rate matcher instead of the
    /// playout's skips: for a DAC on its own crystal (every bench board;
    /// a product pack trims its DAC clock instead, §4.6).
    pub fn with_rate_matching(mut self) -> Self {
        self.matcher = Some(RateMatcher::new(2));
        self.gapless = true;
        self
    }
    /// The PHY's own periods (from its capabilities): with the rate matcher
    /// on, they and the control periods are left out of the audio timeline
    /// rather than concealed (see [`DropSchedule`]).
    pub fn set_drops(&mut self, drops: DropSchedule) {
        self.drops = drops;
        // a stream PHY's pack is gapless either way: with the matcher, or
        // with its DAC clock trimmed to the audio rate by the profile
        if drops.interval != 0 {
            self.gapless = true;
        }
    }
    /// Leave control and PHY periods out of the audio timeline.  A stream PHY's pack is gapless
    /// whether or not the PHY has periods of its own: the header-less dual carrier
    /// (`osrf_stream::phy::DUAL_RAW`) has an empty drop schedule but still 11 control periods
    /// in 30 000, and played as audio periods they ran the timeline 367 ppm fast, beyond the
    /// DAC trim, and it slipped two periods at a time (2026-09-30).  Before `attach_dac`.
    /// Gapless, the DAC trim holds the sink's clock and the playout settles to its depth at a
    /// start (`Playout::settle_at_start`).
    pub fn set_gapless(&mut self, on: bool) {
        self.gapless = on;
        if on {
            self.playout.settle_at_start();
        }
    }
    /// Start the playout on the first arrival after a key is in use, not before: the blocks
    /// before it cannot be decoded, and the sink side counted each of them as a timing miss
    /// (~300 in the streaming pack's first 0.6 s, 2026-10-02).
    pub fn hold_until_keyed(&mut self) {
        self.hold_until_keyed = true;
    }
    /// Audio periods among `0..period`: the source's progress for the matcher.
    fn audio_periods(&mut self, period: u32) -> u64 {
        let (at, count) = self.progress;
        let ahead = period.wrapping_sub(at);
        if ahead >= 4096 {
            // far from the last count (start, a restart): the closed form once
            let n = period as u64 - self.ctl.count_up_to(period) as u64 - self.drops.count_up_to(period) as u64;
            self.progress = (period, n);
            return n;
        }
        let mut n = count;
        for p in at..period {
            if !self.ctl.is_control(p) && !self.drops.drops(p) {
                n += 1;
            }
        }
        self.progress = (period, n);
        n
    }
    /// The output concealment's counters.
    pub fn plc_stats(&self) -> osrf_audio::plc::PlcStats {
        self.plc.stats
    }
    /// The played block through the output concealment (unless [`PLC_MODE`] is 0).
    fn plc_apply(&mut self, out: &mut MixBlock, lost: bool) {
        if PLC_MODE.load(core::sync::atomic::Ordering::Relaxed) == 0 {
            return;
        }
        self.plc.set_style(plc_style());
        if lost {
            self.plc.conceal(out);
        } else {
            self.plc.play(out);
        }
    }
    pub fn matcher(&self) -> Option<&RateMatcher<2>> {
        self.matcher.as_ref()
    }
    /// Key and salt currently in use, once a control block has been accepted.
    pub fn keyed(&self) -> Option<(u32, u32)> {
        self.keyed
    }
    /// The last accepted beacon.
    pub fn beacon(&self) -> Option<&Beacon> {
        self.beacon.as_ref()
    }
    /// The last accepted labels block.
    pub fn labels(&self) -> Option<&Labels> {
        self.labels.as_ref()
    }
    /// The link profile the rack runs that this build cannot decode, while it does (MP6).
    pub fn unsupported(&self) -> Option<ProfileId> {
        self.unsupported
    }
    /// Whether this pack can run `e`: a plan, and room for the in-band control bit.
    fn decodable(&self, e: &PlanEntry) -> bool {
        e.plan().is_ok_and(|p| p.bytes() <= MAX_BLOCK_BYTES && self.ctl_bit.is_none_or(|b| p.total_bits <= b))
    }
    /// A whole block of `period` arrived: after a long silence, or a jump back of the rack's
    /// periods (a restart), the 2-bit generation is not trusted until a beacon confirms it
    /// (MP7).  Only once a beacon has been heard (a pack built without one keeps its plan).
    /// A radio locked on noise hands up blocks of any period: while blocks verify (one within
    /// [`VERIFIED_FRESH`] takes), only one that verifies counts (a far one each time, a near
    /// one every [`CONTINUITY_STEP`], on every 16th period); after that, any far one does.
    fn note_continuity(&mut self, b: &RxBlock) {
        let period = b.period;
        let gap = |l: u32| {
            let ahead = period.wrapping_sub(l);
            (ahead < u32::MAX / 2, if ahead < u32::MAX / 2 { ahead > RECONFIRM_GAP } else { l.wrapping_sub(period) > RECONFIRM_GAP })
        };
        if self.last_arrival.is_none_or(|l| { let (on, far) = gap(l); on || far }) {
            self.last_arrival = Some(period);
        }
        let (far, step) = match self.last_verified {
            Some(l) => {
                let (on, far) = gap(l);
                (far, on && period.wrapping_sub(l) >= CONTINUITY_STEP && period % 16 == 0)
            }
            None => (false, period % 16 == 0),
        };
        if !(far || step) {
            return;
        }
        if self.rx.block_verifies(period, &b.bytes[..b.len as usize]) {
            self.verified_at = self.stats.blocks;
        } else if !far || self.stats.blocks.wrapping_sub(self.verified_at) <= VERIFIED_FRESH {
            return;
        }
        if far && self.stats.beacons > 0 && !self.rx.blocked() {
            self.rx.set_blocked(true);
            self.stats.reconfirms = self.stats.reconfirms.wrapping_add(1);
        }
        self.last_verified = Some(period);
    }
    /// The step's event, or one a take found.
    fn with_take_event(&mut self, ev: Option<ControlEvent>) -> Option<ControlEvent> {
        let ev = ev.or_else(|| self.take_event.take());
        if matches!(ev, Some(ControlEvent::PlanChanged { .. } | ControlEvent::Unsupported { .. })) {
            ev
        } else {
            self.decoder_move.or(ev)
        }
    }
    /// This pack's mix label, once known.
    pub fn label(&self) -> &str {
        self.labels
            .as_ref()
            .map(|l| l.label(self.rx.mix()))
            .unwrap_or("")
    }

    /// A beacon's event, a foreign format or an unknown key only once [`ODD_BEACON_REPEATS`]
    /// beacons in a row have named the same one.
    /// Counted per radio: each radio's beacons are its own.
    fn odd_reported(&mut self, br: usize, ev: Option<ControlEvent>) -> Option<ControlEvent> {
        let odd = &mut self.odd_beacon[br];
        match ev {
            Some(ControlEvent::ForeignBeacon { .. } | ControlEvent::UnknownKey { .. }) => {
                let n = if odd.0 == ev { odd.1.saturating_add(1) } else { 1 };
                *odd = (ev, n);
                ev.filter(|_| n >= ODD_BEACON_REPEATS)
            }
            ev => {
                *odd = (None, 0);
                ev
            }
        }
    }
    /// A beacon arrived for `period`: parse, look the key up, verify, adopt (as radio A's: the
    /// tests' entry; the arrival paths use [`Self::on_beacon_from`]).
    #[cfg(test)]
    fn on_beacon(
        &mut self,
        bytes: &[u8],
        period: u32,
        keys: &dyn KeyLookup,
    ) -> Option<ControlEvent> {
        self.on_beacon_from(0, bytes, period, keys)
    }
    /// [`Self::on_beacon`] for a beacon assembled from radio `br`'s control blocks only.
    fn on_beacon_from(&mut self, br: usize, bytes: &[u8], period: u32, keys: &dyn KeyLookup) -> Option<ControlEvent> {
        self.beacon_window(br, period, bytes, keys, &mut |key| Beacon::verify(bytes, key, period))
    }
    /// One radio's (`br`) beacon window for `base`, checked by `verify` on that radio's own bits
    /// only.  Taken if it verifies, unless the other radio's own window of the same base was
    /// taken already: then, with the same body, there is nothing more to take (this radio's
    /// check still runs, for its own merge); with another body, it is taken in place of the other
    /// only if this is the radio a paired take's tie goes to (`Receiver::preferred`: the
    /// streamed radio while streaming, else the RSSI's), never a mix of the two.
    fn beacon_window(
        &mut self,
        br: usize,
        base: u32,
        bytes: &[u8],
        keys: &dyn KeyLookup,
        verify: &mut dyn FnMut(&StreamKey) -> bool,
    ) -> Option<ControlEvent> {
        const T: usize = control::BEACON_LEN - 4;
        if let Some((wb, wbr, body)) = self.beacon_win {
            if wb == base && wbr as usize != br && self.beacon.is_some() {
                if bytes[..T] == body {
                    // the same beacon: the key in use is the one it names
                    if verify(self.rx.key()) {
                        self.stats.beacons_by[br] = self.stats.beacons_by[br].wrapping_add(1);
                    }
                    return self.odd_reported(br, None);
                }
                if br != self.rx.preferred() as usize {
                    if self.verify_named(bytes, keys, verify) {
                        self.stats.beacons_by[br] = self.stats.beacons_by[br].wrapping_add(1);
                        self.stats.ctl_disagree = self.stats.ctl_disagree.wrapping_add(1);
                    }
                    return self.odd_reported(br, None);
                }
            }
        }
        let before = self.stats.beacons;
        let ev = self.on_beacon_with(bytes, keys, verify);
        if self.stats.beacons != before {
            self.stats.beacons_by[br] = self.stats.beacons_by[br].wrapping_add(1);
            if self.beacon_win.is_some_and(|(wb, wbr, _)| wb == base && wbr as usize != br) {
                self.stats.ctl_disagree = self.stats.ctl_disagree.wrapping_add(1);
            }
            let mut body = [0u8; T];
            body.copy_from_slice(&bytes[..T]);
            self.beacon_win = Some((base, br as u8, body));
        }
        self.odd_reported(br, ev)
    }
    /// Whether a beacon verifies (`verify`) under the key it names, taking nothing.
    fn verify_named(&self, bytes: &[u8], keys: &dyn KeyLookup, verify: &mut dyn FnMut(&StreamKey) -> bool) -> bool {
        let Some(cb) = Beacon::parse(bytes) else { return false };
        if self.keyed == Some((cb.fingerprint, cb.salt)) && self.key_kind == Some(cb.kind) {
            return verify(self.rx.key());
        }
        let Some(key) = keys.key_for(cb.fingerprint) else { return false };
        verify(&StreamKey::with_kind(cb.kind, &key, cb.salt))
    }
    /// One radio's (`br`) verified labels for the window at `base`: as [`Self::beacon_window`],
    /// the other radio's labels of the same window stand unless these differ and are the
    /// preferred radio's.
    fn labels_window(&mut self, br: usize, base: u32, l: Labels) -> Option<ControlEvent> {
        if self.labels_after.is_some_and(|after| base.wrapping_sub(after) >= u32::MAX / 2) {
            return None;
        }
        if let Some((wb, wbr)) = self.labels_win {
            if wb == base && wbr as usize != br {
                if self.labels == Some(l) {
                    return None;
                }
                self.stats.ctl_disagree = self.stats.ctl_disagree.wrapping_add(1);
                if br != self.rx.preferred() as usize {
                    return None;
                }
            }
        }
        if self.labels_after.is_some() {
            self.labels_after = Some(base);
        }
        self.labels_win = Some((base, br as u8));
        Some(self.on_labels(l))
    }
    /// [`Self::on_beacon`] with the check made by `verify` with the key the beacon names (an
    /// in-band beacon's tag bits so far, [`control::BeaconBits::verify`]).
    fn on_beacon_with(
        &mut self,
        bytes: &[u8],
        keys: &dyn KeyLookup,
        verify: &mut dyn FnMut(&StreamKey) -> bool,
    ) -> Option<ControlEvent> {
        use core::sync::atomic::Ordering::Relaxed;
        let c0 = dwt();
        let r = self.on_beacon_inner(bytes, keys, verify);
        let dc = dwt().wrapping_sub(c0);
        BEACON_CYCLES[0].fetch_max(dc, Relaxed);
        BEACON_CYCLES[1].fetch_add(dc, Relaxed);
        BEACON_CYCLES[2].fetch_add(1, Relaxed);
        r
    }
    fn on_beacon_inner(
        &mut self,
        bytes: &[u8],
        keys: &dyn KeyLookup,
        verify: &mut dyn FnMut(&StreamKey) -> bool,
    ) -> Option<ControlEvent> {
        let Some(cb) = Beacon::parse(bytes) else {
            return match Beacon::version(bytes) {
                Some(v) if v != control::BEACON_VERSION => Some(ControlEvent::ForeignBeacon { version: v }),
                _ => None,
            };
        };
        let id = (cb.fingerprint, cb.salt);
        if self.held_to_transmitter && self.keyed.is_some_and(|k| k != id) {
            // another transmitter (the same rack's other carrier, or another rack): never taken
            // by itself; the user's choice or a verified follow releases the pack
            self.stats.other_transmitter = self.stats.other_transmitter.wrapping_add(1);
            return None;
        }
        let changed = self.keyed != Some(id) || self.key_kind != Some(cb.kind);
        if !changed {
            // the key in use (the key store is fixed at build): verify with it (building a
            // StreamKey -- two AES key schedules and a SHA-256 -- and finding the key by
            // fingerprint ten times a second held the audio task off, 2026-10-01)
            if !verify(self.rx.key()) {
                return None;
            }
            // released (a follow that came back, the user's pick of the same carrier): held to
            // this transmitter again, as a new one would be
            self.held_to_transmitter = true;
        } else {
            let Some(key) = keys.key_for(cb.fingerprint) else {
                return Some(ControlEvent::UnknownKey {
                    fingerprint: cb.fingerprint,
                });
            };
            let sk = StreamKey::with_kind(cb.kind, &key, cb.salt);
            if !verify(&sk) {
                return None;
            }
            // Key first, so a rebuild for another plan (`replan`) carries the
            // key the beacon just proved.
            self.rx.set_key(sk);
            // tag bits the labels and follow merges verified under the old key no longer count
            for l in self.labels_bits.iter_mut() {
                l.rekeyed();
            }
            for f in self.follow_bits.iter_mut() {
                f.rekeyed();
            }
            self.keyed = Some(id);
            self.key_kind = Some(cb.kind);
            self.held_to_transmitter = true;
        }
        self.beacon = Some(cb);
        self.stats.beacons = self.stats.beacons.wrapping_add(1);
        // what each generation means, as far as this build can decode it (MP3, MP6)
        let cur = PlanEntry::from_id(cb.generation, cb.profile).filter(|e| self.decodable(e));
        let next = cb.next.and_then(|n| PlanEntry::from_id(cb.generation.wrapping_add(1), n)).filter(|e| self.decodable(e));
        self.rx.set_entries([cur, next]);
        let Some(cur) = cur else {
            // a profile this build lacks: mute, never guess
            self.rx.set_blocked(true);
            let first = self.unsupported != Some(cb.profile);
            self.unsupported = Some(cb.profile);
            return (first || changed).then_some(ControlEvent::Unsupported { profile: cb.profile });
        };
        self.unsupported = None;
        if !self.rx.plan().plan_entry().is_some_and(|o| o.same(&cur)) {
            // muted until the caller rebuilds (a block that verifies under our plan proves
            // nothing about what it means)
            self.rx.set_blocked(true);
            return Some(ControlEvent::PlanChanged { profile: cur.profile.id, generation: cur.generation });
        }
        // confirmed (after an outage, MP7); still muted while following a mix to this carrier
        // until its labels say where the mix is
        self.rx.set_blocked(self.awaiting_mix);
        changed.then_some(ControlEvent::Keyed {
            fingerprint: cb.fingerprint,
            salt: cb.salt,
            kind: cb.kind,
        })
    }
    /// The largest sample sent to the sink since the last call (bench meter).
    pub fn take_output_peak(&mut self) -> u32 {
        core::mem::take(&mut self.output_peak)
    }
    pub fn receiver(&self) -> &Receiver {
        &self.rx
    }
    /// The playout (a copy: when the sink side is its own task the live one is in the link).
    pub fn playout(&self) -> Playout {
        match self.dac {
            Some(l) => l.playout(),
            None => self.playout,
        }
    }
    fn on_arrival(&mut self, period: u32) {
        if self.hold_until_keyed && self.keyed.is_none() {
            return;
        }
        match self.dac {
            Some(l) => l.playout_mut(|p| p.on_arrival(period)),
            None => self.playout.on_arrival(period),
        }
    }
    fn newest_arrival(&self) -> Option<u32> {
        match self.dac {
            Some(l) => l.playout_mut(|p| p.newest()),
            None => self.playout.newest(),
        }
    }
    /// Hand the sink side to its own task: the playout moves into `link`
    /// and [`Self::step_arrivals`] feeds it decoded blocks.
    pub fn attach_dac(&mut self, link: &'static DacLink) {
        link.playout_mut(|p| *p = self.playout);
        link.cfg.lock(|c| c.set(Some((self.gapless, self.ctl, self.drops))));
        link.gain.store(self.gain, core::sync::atomic::Ordering::Relaxed);
        self.dac = Some(link);
        // a stream PHY hands a block still arriving up only where another group is whole,
        // and none before a block has passed its check
        for (t, b) in osrf_phy_api::PARTIAL_AT_BITS.iter().zip(self.rx.group_end_bits()) {
            t.store(b.min(u16::MAX as u32) as u16, core::sync::atomic::Ordering::Relaxed);
        }
        self.note_partials_wanted();
    }
    pub fn dac_attached(&self) -> bool {
        self.dac.is_some()
    }
    pub fn set_listen(&mut self, l: Listen) {
        self.rx.set_listen(l);
    }
    /// Drain what the radio tasks delivered, then produce and write one
    /// block.  Before anything has arrived, writes silence so the sink
    /// keeps its clock running.
    pub async fn step<S: AudioSink>(
        &mut self,
        sink: &mut S,
        decoder: &mut dyn Decoder,
        keys: &dyn KeyLookup,
    ) -> Result<Option<ControlEvent>, S::Error> {
        self.step_timed(sink, decoder, keys, None).await
    }

    /// [`step`](Self::step) with a microsecond clock: adds the time spent
    /// taking blocks in, producing the output block, and writing it to
    /// the sink to `stats`.
    pub async fn step_timed<S: AudioSink>(
        &mut self,
        sink: &mut S,
        decoder: &mut dyn Decoder,
        keys: &dyn KeyLookup,
        clock: Option<&dyn Fn() -> u32>,
    ) -> Result<Option<ControlEvent>, S::Error> {
        let now = || clock.map_or(0, |c| c());
        let t0 = now();
        let event = self.drain(keys);
        let t1 = now();
        self.stats.drain_us = self.stats.drain_us.wrapping_add(t1.wrapping_sub(t0));
        let mut out = MixBlock::SILENCE;
        if self.matcher.is_none() {
            if self.produce(decoder, &mut out) {
                let lost = self.last_lost;
                self.plc_apply(&mut out, lost);
            }
        } else {
            // Decode as many periods as the matcher needs to hand out
            // one DAC block, then let it resample; hold the playout lead
            // at `depth` by trimming the ratio.
            let depth = self.playout.depth();
            let newest = self.playout.newest();
            let mut n = 0;
            while !self.matcher.as_ref().unwrap().ready() && n < 4 {
                let mut b = MixBlock::SILENCE;
                if !self.produce(decoder, &mut b) {
                    break;
                }
                let lost = self.last_lost;
                self.plc_apply(&mut b, lost);
                self.matcher.as_mut().unwrap().push(&[b.left, b.right]);
                n += 1;
            }
            let m = self.matcher.as_mut().unwrap();
            let mut ch = [SILENT_CHANNEL; 2];
            if m.pull(&mut ch) {
                out.left = ch[0];
                out.right = ch[1];
            }
            if let (Some(newest), Some(lead)) = (newest, self.playout.lead()) {
                let progress = self.audio_periods(newest) * osrf_audio::rate::BLOCK as u64;
                let m = self.matcher.as_mut().unwrap();
                m.observe(progress);
                m.control((lead - depth as i32).clamp(-8 * depth as i32, 8 * depth as i32) as f32 * osrf_audio::rate::BLOCK as f32);
            }
        }
        if self.gain != 256 {
            let g = self.gain as i64;
            for grp in out.left.iter_mut().chain(out.right.iter_mut()) {
                for s in grp.iter_mut() {
                    *s = ((*s as i64 * g) >> 8) as i32;
                }
            }
        }
        let t2 = now();
        self.stats.produce_us = self.stats.produce_us.wrapping_add(t2.wrapping_sub(t1));
        for grp in out.left.iter().chain(out.right.iter()) {
            for s in grp {
                self.output_peak = self.output_peak.max(s.unsigned_abs());
            }
        }
        if STEP_PROBE_ON.load(core::sync::atomic::Ordering::Relaxed) {
            step_check(&self.last_out, &out, self.rx.period(), self.last_lost);
            self.last_out = out;
        }
        let r = sink.write_block(&out).await;
        self.stats.write_us = self.stats.write_us.wrapping_add(now().wrapping_sub(t2));
        if let Err(e) = r {
            self.stats.sink_errors = self.stats.sink_errors.wrapping_add(1);
            return Err(e);
        }
        Ok(self.with_take_event(event))
    }
    /// The next due period as audio: decoded, concealed, or the silence
    /// of a control block.  `false` while nothing has arrived yet.
    /// [`step`](Self::step) with the codec behind a [`DecodeStage`]
    /// (another core): this period's block is checked, unpacked and
    /// handed over as a [`DecodeJob`], and the block written to the sink
    /// is the previous period's, decoded meanwhile.  One block (333 µs)
    /// of extra latency.  With the rate matcher, up to two jobs are out at
    /// a time and the matcher's fill adds ~1.5 blocks more.
    pub async fn step_pipelined<S: AudioSink, E: DecodeStage>(
        &mut self,
        sink: &mut S,
        stage: &mut E,
        keys: &dyn KeyLookup,
        clock: Option<&dyn Fn() -> u32>,
    ) -> Result<Option<ControlEvent>, S::Error> {
        let now = || clock.map_or(0, |c| c());
        let t0 = now();
        let cd = dwt();
        let event = self.drain(keys);
        STEP_DRAIN_CYCLES.fetch_add(dwt().wrapping_sub(cd), core::sync::atomic::Ordering::Relaxed);
        let t1 = now();
        self.stats.drain_us = self.stats.drain_us.wrapping_add(t1.wrapping_sub(t0));
        let mut out = if let Some(mut m) = self.matcher.take() {
            // Rate-matched: enough jobs go out (up to two) that, once they
            // land after this call's DAC write, the matcher's fill is at its
            // target plus a block; then one DAC block is pulled at the
            // matcher's ratio.  The jobs are collected after the write, so
            // the decoder core works while this core waits on the DAC.
            let tp0 = now();
            while self.pipe_n < 2 {
                let est = m.fill() - osrf_audio::rate::BLOCK as f32 + self.pipe_n as f32 * osrf_audio::rate::BLOCK as f32;
                if est >= osrf_audio::rate::TARGET_FILL + osrf_audio::rate::BLOCK as f32 {
                    break;
                }
                let mut job = DecodeJob::new(self.rx.effective_listen());
                let mut scratch = MixBlock::SILENCE;
                if !self.produce(&mut job, &mut scratch) {
                    break;
                }
                let seq = self.pipe_seq;
                self.pipe_seq = self.pipe_seq.wrapping_add(1);
                stage.submit(seq, &job).await;
                self.pipe_q[self.pipe_n] = (seq, self.last_lost);
                self.pipe_n += 1;
            }
            let ts = now();
            self.stats.take_us = self.stats.take_us.wrapping_add(ts.wrapping_sub(tp0));
            let mut out = MixBlock::SILENCE;
            let mut ch = [SILENT_CHANNEL; 2];
            if m.pull(&mut ch) {
                out.left = ch[0];
                out.right = ch[1];
            }
            let tq = now();
            self.stats.pull_us = self.stats.pull_us.wrapping_add(tq.wrapping_sub(ts));
            if let (Some(newest), Some(lead)) = (self.playout.newest(), self.playout.lead()) {
                let depth = self.playout.depth();
                let progress = self.audio_periods(newest) * osrf_audio::rate::BLOCK as u64;
                m.observe(progress);
                m.control((lead - depth as i32).clamp(-8 * depth as i32, 8 * depth as i32) as f32 * osrf_audio::rate::BLOCK as f32);
            }
            self.stats.ctl_us = self.stats.ctl_us.wrapping_add(now().wrapping_sub(tq));
            self.matcher = Some(m);
            out
        } else {
            let mut job = DecodeJob::new(self.rx.effective_listen());
            let mut scratch = MixBlock::SILENCE;
            let ct = dwt();
            let produced = self.produce(&mut job, &mut scratch);
            STEP_TAKE_CYCLES.fetch_add(dwt().wrapping_sub(ct), core::sync::atomic::Ordering::Relaxed);
            let tp = now();
            self.stats.take_us = self.stats.take_us.wrapping_add(tp.wrapping_sub(t1));
            let submitted = if produced {
                let seq = self.pipe_seq;
                self.pipe_seq = self.pipe_seq.wrapping_add(1);
                stage.submit(seq, &job).await;
                Some((seq, self.last_lost))
            } else {
                None
            };
            let ts = now();
            self.stats.submit_us = self.stats.submit_us.wrapping_add(ts.wrapping_sub(tp));
            // the previous period's block, if a job went out for it; silence
            // keeps the sink's pacing otherwise (nothing has arrived yet)
            let out = match self.pipe_pending.take() {
                Some((prev, lost)) => {
                    let mut b = osrf_phy_api::timed(stage.collect(prev), &STEP_COLLECT_CYCLES, &STEP_COLLECT_POLLS).await;
                    let cp = dwt();
                    self.plc_apply(&mut b, lost);
                    STEP_PLC_CYCLES.fetch_add(dwt().wrapping_sub(cp), core::sync::atomic::Ordering::Relaxed);
                    b
                }
                None => MixBlock::SILENCE,
            };
            self.stats.collect_us = self.stats.collect_us.wrapping_add(now().wrapping_sub(ts));
            self.pipe_pending = submitted;
            out
        };
        if self.gain != 256 {
            let g = self.gain as i64;
            for grp in out.left.iter_mut().chain(out.right.iter_mut()) {
                for s in grp.iter_mut() {
                    *s = ((*s as i64 * g) >> 8) as i32;
                }
            }
        }
        let t2 = now();
        self.stats.produce_us = self.stats.produce_us.wrapping_add(t2.wrapping_sub(t1));
        let cq = dwt();
        for grp in out.left.iter().chain(out.right.iter()) {
            for s in grp {
                self.output_peak = self.output_peak.max(s.unsigned_abs());
            }
        }
        if STEP_PROBE_ON.load(core::sync::atomic::Ordering::Relaxed) {
            step_check(&self.last_out, &out, self.rx.period(), self.last_lost);
            self.last_out = out;
        }
        STEP_PROBE_CYCLES.fetch_add(dwt().wrapping_sub(cq), core::sync::atomic::Ordering::Relaxed);
        let r = osrf_phy_api::timed(sink.write_block(&out), &STEP_SEND_CYCLES, &STEP_SEND_POLLS).await;
        let tw = now();
        self.stats.write_us = self.stats.write_us.wrapping_add(tw.wrapping_sub(t2));
        // rate-matched: the jobs sent above have had the DAC wait to finish
        if self.matcher.is_some() {
            for i in 0..self.pipe_n {
                let (seq, lost) = self.pipe_q[i];
                let mut b = stage.collect(seq).await;
                self.plc_apply(&mut b, lost);
                self.matcher.as_mut().unwrap().push(&[b.left, b.right]);
            }
            self.pipe_n = 0;
            self.stats.collect_us = self.stats.collect_us.wrapping_add(now().wrapping_sub(tw));
        }
        if let Err(e) = r {
            self.stats.sink_errors = self.stats.sink_errors.wrapping_add(1);
            return Err(e);
        }
        Ok(self.with_take_event(event))
    }

    /// Move every received block into the receiver (or the control
    /// assemblers); the control event, if one completed.
    /// One event of the arrival-driven pack: a block arriving (it is taken
    /// -- keystream, FEC, tag, unpacking -- and handed to the stage at
    /// once, in period order) or the sink having room (the period due is
    /// collected from the stage, concealed if it never came, and written).
    /// Against [`Self::step_pipelined`] this removes the decode's pipeline
    /// block from the latency and lets the playout lead cover only the
    /// arrival jitter plus the ~250 us of take and codec (2026-09-28).
    pub async fn step_arrival<S: AudioSink, E: DecodeStage>(
        &mut self,
        sink: &mut S,
        stage: &mut E,
        keys: &dyn KeyLookup,
    ) -> Result<Option<ControlEvent>, S::Error> {
        // the sink first: with both ready, refilling the DAC ring (the ~30 us collect and
        // write) comes before the ~100 us of taking the arrival
        ad_state(0);
        let ev = match select(sink.ready(), self.input.receive()).await {
            Either::Second(b) if b.partial_bits > 0 => {
                if self.partial_wanted(&b) {
                    self.on_partial(&b);
                }
                return Ok(None);
            }
            Either::Second(b) => {
                ad_state(1);
                AD_ARRIVALS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                let cd = dwt();
                let mut ev = self.on_block(&b, keys);
                if let Some(e) = self.drain(keys) {
                    ev = Some(e);
                }
                STEP_DRAIN_CYCLES.fetch_add(dwt().wrapping_sub(cd), core::sync::atomic::Ordering::Relaxed);
                ad_state(2);
                self.decode_ahead(stage).await;
                ad_state(0);
                return Ok(self.with_take_event(ev));
            }
            Either::First(()) => {
                ad_state(1);
                let cd = dwt();
                let ev = self.drain(keys);
                STEP_DRAIN_CYCLES.fetch_add(dwt().wrapping_sub(cd), core::sync::atomic::Ordering::Relaxed);
                ad_state(2);
                self.decode_ahead(stage).await;
                ev
            }
        };
        ad_state(3);
        // the period due now
        let gapless = self.gapless;
        let mut out = MixBlock::SILENCE;
        let mut passed = 0;
        loop {
            match self.playout.next_period() {
                None => {
                    self.stats.waiting = self.stats.waiting.wrapping_add(1);
                    break;
                }
                Some(period) if gapless && (self.ctl.is_control(period) || self.drops.drops(period)) => {
                    // not part of the audio: decode-ahead passed over it (it is not in the
                    // queue); only a cursor that has not reached it yet moves past it here
                    match self.decode_next {
                        Some(c) if c == period => {
                            self.rx.drop_period(period);
                            self.decode_next = Some(period.wrapping_add(1));
                        }
                        _ => {}
                    }
                    passed += 1;
                    if passed > 8 {
                        break;
                    }
                }
                Some(period) => {
                    self.ensure_decoded(period, stage).await;
                    // the queue's head is the period due; older entries (the playout skipped
                    // past them) are taken back and dropped
                    let (p, lost) = loop {
                        match self.ad_pop() {
                            Some((p, _)) if p != period && period.wrapping_sub(p) < u32::MAX / 2 => {
                                let _ = stage.collect(p).await;
                                AD_DROPPED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                            }
                            Some(x) => break x,
                            None => break (period, true),
                        }
                    };
                    if p != period {
                        AD_OUT_OF_STEP.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    }
                    ad_state(4);
                    let mut b = osrf_phy_api::timed(stage.collect(p), &STEP_COLLECT_CYCLES, &STEP_COLLECT_POLLS).await;
                    ad_state(3);
                    let cp = dwt();
                    self.plc_apply(&mut b, lost);
                    STEP_PLC_CYCLES.fetch_add(dwt().wrapping_sub(cp), core::sync::atomic::Ordering::Relaxed);
                    out = b;
                    break;
                }
            }
        }
        if self.gain != 256 {
            let g = self.gain as i64;
            for grp in out.left.iter_mut().chain(out.right.iter_mut()) {
                for s in grp.iter_mut() {
                    *s = ((*s as i64 * g) >> 8) as i32;
                }
            }
        }
        let cq = dwt();
        for grp in out.left.iter().chain(out.right.iter()) {
            for s in grp {
                self.output_peak = self.output_peak.max(s.unsigned_abs());
            }
        }
        if STEP_PROBE_ON.load(core::sync::atomic::Ordering::Relaxed) {
            step_check(&self.last_out, &out, self.rx.period(), self.last_lost);
            self.last_out = out;
        }
        STEP_PROBE_CYCLES.fetch_add(dwt().wrapping_sub(cq), core::sync::atomic::Ordering::Relaxed);
        ad_state(5);
        let r = osrf_phy_api::timed(sink.write_block(&out), &STEP_SEND_CYCLES, &STEP_SEND_POLLS).await;
        ad_state(0);
        match r {
            Ok(()) => Ok(self.with_take_event(ev)),
            Err(e) => {
                self.stats.sink_errors = self.stats.sink_errors.wrapping_add(1);
                Err(e)
            }
        }
    }

    /// One arrival of the split pack: the block goes into the receiver and
    /// the playout (in the link), then every period the stage can have from
    /// the cursor on is taken, decoded and pushed to the sink side as PCM.
    /// A period that never came is lost as soon as a later one has arrived
    /// (the stream is in order), so the sink side always finds the period
    /// due at its queue's head or knows it is gone.
    pub async fn step_arrivals<E: DecodeStage>(&mut self, stage: &mut E, keys: &dyn KeyLookup) -> Option<ControlEvent> {
        let mut b = self.input.receive().await;
        if !bench_arrival(&mut b) {
            return None;
        }
        if b.partial_bits > 0 {
            let wanted = self.partial_wanted(&b);
            if self.waiting_on_gone(b.period) {
                // the period the cursor waits for can no longer come: taken lost now, so the
                // next one streams, from the preferred branch's partial turned away meanwhile
                // (held) or this one
                self.decode_ahead_to_dac(stage).await;
                let held = self.held_partial.take();
                if let Some(pb) = held.filter(|_| !wanted) {
                    self.stream_partial(&pb, stage).await;
                }
            }
            if !wanted {
                return None;
            }
            stream_ev(1, b.period, b.partial_bits as u32, self.decode_next, self.stream_hint());
            self.on_partial(&b);
            self.stream_partial(&b, stage).await;
            if self.waiting_cursor().is_some_and(|c| b.period.wrapping_sub(c) == 1 && self.nothing_of(c))
                && !self.streams.iter().flatten().any(|x| x.period == b.period)
            {
                // turned away: the cursor waits for the period before, which may yet turn out lost
                self.held_partial = Some(b);
            }
            return None;
        }
        stream_ev(2, b.period, 0, self.decode_next, self.stream_hint());
        whole_arrival_stamps(&b);
        let cd = dwt();
        let mut ev = self.on_block(&b, keys);
        // the next block's keystream while it is still on the air (PREFETCH_KEYSTREAM)
        if PREFETCH_KEYSTREAM.load(core::sync::atomic::Ordering::Relaxed) {
            self.rx.prefetch_keystream(b.period.wrapping_add(1));
        }
        let drained = if STREAM_ON.load(core::sync::atomic::Ordering::Relaxed) {
            self.stream_whole(&b, stage).await;
            self.drain_streaming(stage, keys).await
        } else {
            self.drain(keys)
        };
        if let Some(e) = drained {
            ev = Some(e);
        }
        let dc = dwt().wrapping_sub(cd);
        STEP_DRAIN_CYCLES.fetch_add(dc, core::sync::atomic::Ordering::Relaxed);
        AD_ONBLOCK_MAX.fetch_max(dc, core::sync::atomic::Ordering::Relaxed);
        if ev.is_some() {
            AD_EVENTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        // (held with the playout until a key is in use: with the playout held alone, the start
        // counted 496 blocks lost, bench 2026-10-02)
        if self.decode_next.is_none() && !(self.hold_until_keyed && self.keyed.is_none()) {
            self.decode_next = Some(b.period);
        }
        // The playout started over on a stream far from the old one (a rack that
        // rebooted numbers its periods from zero): the receiver's cursor, the decode
        // cursor and the queue to the sink side follow it, or every new block reads as
        // stale and nothing plays (2026-09-29).
        let po = self.playout();
        let generation = po.restarts.wrapping_add(po.resyncs).wrapping_add(po.rejoins);
        if generation != self.ad_generation {
            self.ad_generation = generation;
            // only a far jump moves the decode cursor: a resync near the cursor (the sink side
            // found itself ahead of the newest arrival) is the playout's own business, and
            // moving the cursor back to the newest arrival took a period a second time (lost)
            // once a streamed period counts as arrived at its first group (D49, 2026-10-01)
            let far = |n: u32| match self.decode_next {
                None => true,
                Some(c) => {
                    let d = n.wrapping_sub(c);
                    d > FAR_CURSOR_JUMP && d < u32::MAX - FAR_CURSOR_JUMP
                }
            };
            if let Some(newest) = po.newest().filter(|&n| far(n)) {
                while let Some((p, _)) = self.ad_pop() {
                    let _ = stage.collect(p).await;
                }
                if let Some(link) = self.dac {
                    link.clear();
                }
                sim_trace!("generation {} -> cursor {:?} -> {} (restarts {} resyncs {})", generation, self.decode_next, newest, po.restarts, po.resyncs);
                self.rx.drop_period(newest.wrapping_sub(1));
                self.decode_next = Some(newest);
                // the old stream's partials say nothing of the new one's periods
                self.partial_seen = [(u32::MAX, 0); 16];
                AD_RESTARTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
        }
        let c0 = dwt();
        self.decode_ahead_to_dac(stage).await;
        AD_AHEAD_WALL_MAX.fetch_max(dwt().wrapping_sub(c0), core::sync::atomic::Ordering::Relaxed);
        if let Some(pb) = self.held_partial.take() {
            self.stream_partial(&pb, stage).await;
        }
        self.with_take_event(ev)
    }

    /// The jobs out to the stage are collected one behind the submit: a
    /// collect right after its submit waited the decoder core's ~130 us
    /// every block and the audio task fell behind the air (2026-09-29).
    /// A block is then in the link ~0.4 ms after it arrived, inside the
    /// 2-block lead.
    async fn decode_ahead_to_dac<E: DecodeStage>(&mut self, stage: &mut E) {
        let Some(link) = self.dac else { return };
        let Some(mut c) = self.decode_next else { return };
        sim_trace!("ahead enter c{}", c);
        // results already in: collect them first (they may be waited for)
        while self.ad_len > 0 && stage.collect_ready() && link.has_room() {
            self.collect_one_to_dac(stage, link).await;
        }
        // the takes' checks on the stage (D49): those done finish first, in order, and new
        // takes begin after the last begun
        let remote = stage.checks();
        if remote {
            self.finish_takes(stage, link).await;
            if let Some(last) = self.begun_last() {
                c = last.wrapping_add(1);
            } else if let Some(d) = self.decode_next {
                c = d;
            }
        }
        let newest = self.newest_arrival();
        let played_to = link.playout().current();
        while link.has_room() && self.ad_len < AD_DEPTH && stage.can_submit() {
            let control = self.ctl.is_control(c);
            if self.gapless && (control || self.drops.drops(c)) {
                self.rx.drop_period(c);
                AD_SKIPPED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                if remote && self.begun_len > 0 {
                    if self.begun_len >= BEGUN_DEPTH {
                        break;
                    }
                    self.begun_push(Begun::Skip(c));
                }
                c = c.wrapping_add(1);
                if remote && self.begun_len == 0 {
                    self.decode_next = Some(c);
                }
                continue;
            }
            let later = matches!(newest, Some(n) if n != c && n.wrapping_sub(c) < u32::MAX / 2);
            if !control && !self.rx.has(c) && !later && !self.passed_by_every_branch(c) {
                break;
            }
            if !control && self.lost_and_played(c, played_to) {
                // the sink side has played past it: no take, no decoder job.  After a 200 ms
                // fade on both radios the cursor took the ~600 periods of the fade one lost
                // take and one concealment at a time (~25 ms: the sink side's queue, which
                // drops them as stale, has room for 8 a period), the blocks after the fade
                // waited behind them, were decoded late and missed their takes, and the trim's
                // slack guard slowed the DAC at -67..-76 ppm, the latency ramping 1 -> 3.4 ms
                // until a playout skip (bench and host simulation, 2026-10-13).  The run of such
                // periods goes in one step, not a loop turn a period
                if remote && self.begun_len >= BEGUN_DEPTH {
                    break;
                }
                let to = played_to.unwrap_or(c);
                let mut end = c.wrapping_add(1);
                while end != to && !self.ctl.is_control(end) && !self.drops.drops(end) && self.nothing_of(end) {
                    end = end.wrapping_add(1);
                }
                self.pass_lost(c, end.wrapping_sub(c));
                if remote && self.begun_len > 0 {
                    self.begun_push(Begun::Skip(end.wrapping_sub(1)));
                } else if remote {
                    self.decode_next = Some(end);
                }
                c = end;
                continue;
            }
            // only a wholly streamed block's take goes to the stage: it is a check then, its
            // groups are out.  A block to decode whole (not streamed, or streamed from a state
            // a redo replaced) is taken here, after those begun: begun remotely its decode
            // waited for its check, and the blocks after it, unable to stream past it, went
            // whole too, one after another for good (host simulation, 2026-10-02)
            let streamed = self.streams.iter().flatten().any(|x| x.period == c && x.valid && x.from >= GROUPS_PER_BLOCK);
            if remote && !control && streamed {
                // begin the take here, check it on the stage, finish it in order later
                if self.begun_len >= BEGUN_DEPTH || !stage.can_submit_check() {
                    break;
                }
                stream_ev(9, c, 0, Some(c), self.stream_hint());
                stage_stamp(&STAGE_SUBMIT, &STAGE_SUBMIT_P, c);
                sim_cost!(TakeBegin);
                let b = match self.rx.take_begin(c) {
                    TakeBegin::Lost => Begun::Lost(c),
                    TakeBegin::Check(input) => {
                        let (g, plan, mix, key) = self.rx.check_context();
                        stage.submit_check((g, &plan, mix, key), &input).await;
                        Begun::Check(input)
                    }
                };
                self.begun_push(b);
                sim_trace!("begin p{}", c);
                c = c.wrapping_add(1);
                self.finish_takes(stage, link).await;
                continue;
            }
            if remote && self.begun_len > 0 {
                // taken here, after those begun
                break;
            }
            if !control && self.take_waits(c) {
                break;
            }
            stream_ev(9, c, 0, Some(c), self.stream_hint());
            stage_stamp(&STAGE_SUBMIT, &STAGE_SUBMIT_P, c);
            let mut job = DecodeJob::new(self.rx.effective_listen());
            let lost = self.take_into(c, &mut job);
            sim_cost!(Take);
            sim_trace!("take p{} lost {} has {} newest {:?}", c, lost, self.rx.has(c), newest);
            stream_ev(6, c, lost as u32, Some(c), self.stream_hint());
            if STREAM_ON.load(core::sync::atomic::Ordering::Relaxed) && YIELD_FOR_RADIO.load(core::sync::atomic::Ordering::Relaxed) {
                // a take is ~100 us of BCH and tag: the radio task reads in between
                embassy_futures::yield_now().await;
            }
            self.after_take(c, job, lost, stage, link).await;
            AD_AHEAD.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            c = c.wrapping_add(1);
            if remote {
                self.decode_next = Some(c);
            }
            // the one before this is normally done by now
            while self.ad_len > 1 && stage.collect_ready() && link.has_room() {
                self.collect_one_to_dac(stage, link).await;
            }
        }
        if !remote {
            self.decode_next = Some(c);
        }
        sim_trace!("ahead exit c{}", c);
        // the batch's last job: wait for it (~130 us, yielding) so the block is in the link
        // ~200 us after it arrived, not at the next arrival.  Streaming, not past an arrival:
        // the next block's partial waited here behind the decoder core finishing this one,
        // and its first groups went out as late as a whole block (2026-10-02); its job queues
        // behind this one and the stream's collect takes both, in order
        let streaming = STREAM_ON.load(core::sync::atomic::Ordering::Relaxed);
        // the checks out: finished as they come back, but never past an arrival
        while remote && self.begun_len > 0 {
            if !stage.check_ready() {
                if self.input.len() > 0 {
                    break;
                }
                if let Either::Second(()) = select(stage.wait_check_ready(), self.input.ready_to_receive()).await {
                    break;
                }
            }
            let before = self.begun_len;
            self.finish_takes(stage, link).await;
            if self.begun_len == before {
                break;
            }
        }
        while self.ad_len > 0 && link.has_room() {
            if streaming && !stage.collect_ready() {
                if self.input.len() > 0 {
                    break;
                }
                if let Either::Second(()) = select(stage.wait_collect_ready(), self.input.ready_to_receive()).await {
                    break;
                }
            }
            self.collect_one_to_dac(stage, link).await;
        }
    }

    fn begun_push(&mut self, b: Begun) {
        let i = (self.begun_head + self.begun_len) % BEGUN_DEPTH;
        self.begun[i] = Some(b);
        self.begun_len += 1;
    }
    fn begun_last(&self) -> Option<u32> {
        (self.begun_len > 0).then(|| self.begun[(self.begun_head + self.begun_len - 1) % BEGUN_DEPTH].map_or(0, |b| b.period()))
    }

    /// Finish the takes begun, in order, while the oldest's check is back (a lost or
    /// passed-over period's at once) and there is room for what follows.
    async fn finish_takes<E: DecodeStage>(&mut self, stage: &mut E, link: &'static DacLink) {
        while self.begun_len > 0 && link.has_room() && self.ad_len < AD_DEPTH && stage.can_submit() {
            let Some(b) = self.begun[self.begun_head] else { break };
            if matches!(b, Begun::Check(_)) && !stage.check_ready() {
                break;
            }
            self.begun[self.begun_head] = None;
            self.begun_head = (self.begun_head + 1) % BEGUN_DEPTH;
            self.begun_len -= 1;
            let c = b.period();
            if !matches!(b, Begun::Skip(_)) {
                let mut job = DecodeJob::new(self.rx.effective_listen());
                let mut scratch = MixBlock::SILENCE;
                sim_cost!(TakeFinish);
                let outcome = match b {
                    Begun::Check(input) => {
                        let chk = stage.collect_check().await;
                        self.rx.take_finish(&input, &chk, &mut job, &mut scratch)
                    }
                    _ => self.rx.take_lost(&mut job, &mut scratch),
                };
                self.stats.blocks = self.stats.blocks.wrapping_add(1);
                let lost = self.note_outcome(outcome);
                self.note_branch(c);
                sim_trace!("take p{} lost {} (checked off the task)", c, lost);
                stream_ev(6, c, lost as u32, Some(c), self.stream_hint());
                self.after_take(c, job, lost, stage, link).await;
                AD_AHEAD.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
            self.decode_next = Some(c.wrapping_add(1));
        }
    }

    /// After a take: whether a stream PHY should hand partial blocks up (only when they can be
    /// streamed: `osrf_phy_api::PARTIALS_PAUSED`).
    fn note_partials_wanted(&self) {
        if STREAM_ON.load(core::sync::atomic::Ordering::Relaxed) {
            osrf_phy_api::PARTIALS_PAUSED.store(!self.rx.can_speculate(), core::sync::atomic::Ordering::Relaxed);
        }
    }
    /// A take's outcome into the stats; whether the period counts as lost.
    fn note_outcome(&mut self, o: Outcome) -> bool {
        let lost = self.note_outcome_stats(o);
        self.note_partials_wanted();
        lost
    }
    fn note_outcome_stats(&mut self, o: Outcome) -> bool {
        self.last_lost = match o {
            Outcome::Decoded { concealed, .. } => {
                self.stats.decoded = self.stats.decoded.wrapping_add(1);
                // a group the codec concealed is silence (the codec freezes on a loss, 2026-10-11):
                // the output concealment fills the block like a lost one
                concealed > 0
            }
            Outcome::Lost => {
                self.stats.concealed = self.stats.concealed.wrapping_add(1);
                true
            }
            Outcome::PlanMismatch => {
                // blocks of the announced generation, authenticated under its plan: the rack
                // switched (MP5)
                if let Some(e) = self.rx.observed.and_then(|d| self.rx.entry(d >> 6)) {
                    self.take_event = Some(ControlEvent::PlanChanged { profile: e.profile.id, generation: e.generation });
                }
                self.stats.gated = self.stats.gated.wrapping_add(1);
                true
            }
            _ => {
                self.stats.gated = self.stats.gated.wrapping_add(1);
                true
            }
        };
        self.last_lost
    }

    /// A finished take of period `c` (`job`: the block's calls, checked): the rest of a
    /// streamed block's groups, a redo, a cascade, or the whole block.
    async fn after_take<E: DecodeStage>(&mut self, c: u32, mut job: DecodeJob, lost: bool, stage: &mut E, link: &'static DacLink) {
        job.slot = (c % osrf_audio::STATE_SLOTS as u32) as u8;
        // PBV R1: the take played the other radio's copy than the one that streamed
        let played = self.played_branch;
        let other_copy = move |st: &Streaming| played.is_some_and(|b| b != st.branch);
        match self.take_stream(c) {
            Some(st) if !st.valid => {
                // streamed from the state the block before's redo replaced: all of it,
                // from the state that redo left, keeping that state for a redo of its own
                job.snapshot = true;
                STREAM_CASCADES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                sim_trace!("cascade p{}", c);
                let other = other_copy(&st);
                stage.submit(c, &job).await;
                self.ad_push_redo(c, lost, 0, GROUPS_PER_BLOCK as u8, other);
            }
            Some(st) => {
                // the whole block, checked: the rest of its groups, or all of them again
                // from the block's start when the check changed one already out
                if job.same_as(&st.spec, st.from) {
                    job.first = st.from as u8;
                } else {
                    {
                        // bench: what differed (side info; the first group that did, and how)
                        use core::sync::atomic::Ordering::Relaxed;
                        let side = job.side_info != st.spec.side_info;
                        let g = (0..st.from).find(|&g| match (job.groups[g], st.spec.groups[g]) {
                            (Some(a), Some(b)) => a.bits != b.bits || a.len != b.len,
                            (None, None) => false,
                            _ => true,
                        });
                        let how = g.map_or(0, |g| match (job.groups[g], st.spec.groups[g]) {
                            (None, Some(_)) => 1,
                            (Some(_), None) => 2,
                            _ => 3,
                        });
                        let k = REDO_WHY_N.fetch_add(1, Relaxed) as usize % 8;
                        REDO_WHY[k].store(((side as u32) << 24) | ((g.unwrap_or(0xFF) as u32) << 16) | (how << 8) | st.from as u32, Relaxed);
                    }
                    job.restore = true;
                    STREAM_REDOS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    sim_trace!("redo p{} (spec from {})", c, st.from);
                    // the blocks after it, if streaming already, went from the old state
                    for x in self.streams.iter_mut().flatten() {
                        if x.period.wrapping_sub(c).wrapping_sub(1) < osrf_audio::STATE_SLOTS as u32 {
                            x.valid = false;
                        }
                    }
                }
                if job.first as usize >= GROUPS_PER_BLOCK {
                    link.push_groups(c, lost, GROUPS_PER_BLOCK, GROUPS_PER_BLOCK, &MixBlock::SILENCE);
                } else {
                    // a redo from the other radio's copy (PBV R1): whole into a block the sink
                    // side has not reached, for the decoder's state only into one it has
                    // written in part (`DacLink::push_groups_from`).  Not after a match: the
                    // groups streamed then equal the played copy's decode of them, so the
                    // block heard is that copy's whole decode.
                    let other = job.restore && other_copy(&st);
                    stage.submit(c, &job).await;
                    self.ad_push_redo(c, lost, job.first, GROUPS_PER_BLOCK as u8, other);
                }
            }
            _ => {
                if STREAM_ON.load(core::sync::atomic::Ordering::Relaxed) {
                    use core::sync::atomic::Ordering::Relaxed;
                    STREAM_WHOLE_ONLY_PHASE[(c % 750 / 30) as usize].fetch_add(1, Relaxed);
                    if CODEC_BUS_BUSY.load(Relaxed) || dwt().wrapping_sub(CODEC_BUS_DONE_CYC.load(Relaxed)) < 2_000_000 {
                        STREAM_WHOLE_ONLY_NEAR_BUS.fetch_add(1, Relaxed);
                    }
                    let k = STREAM_WHOLE_ONLY.fetch_add(1, Relaxed) as usize % 8;
                    let i = c as usize % 64;
                    let bits = STREAM_PART_BITS[i].load(Relaxed) as u32;
                    let r = STREAM_REASON[i].load(Relaxed) as u32;
                    STREAM_WHOLE_ONLY_LAST[k].store(((c & 0xFFFF) << 16) | (bits.min(0x1FFF) << 3) | r, Relaxed);
                }
                stage.submit(c, &job).await;
                self.ad_push(c, lost);
            }
        }
        // the period's streaming record is spent: a slot left over read 64 periods later
        // as that block's reason (every whole-only block looked streamed, 2026-10-01)
        STREAM_REASON[c as usize % 64].store(0, core::sync::atomic::Ordering::Relaxed);
        STREAM_PART_BITS[c as usize % 64].store(0, core::sync::atomic::Ordering::Relaxed);
    }

    /// The streaming record for period `c`, removed.
    fn take_stream(&mut self, c: u32) -> Option<Streaming> {
        self.streams.iter_mut().find(|x| x.is_some_and(|x| x.period == c)).and_then(|x| x.take())
    }
    /// Bench: a streaming record's period, for the trace.
    fn stream_hint(&self) -> Option<u32> {
        self.streams.iter().flatten().map(|x| x.period).next()
    }

    async fn collect_one_to_dac<E: DecodeStage>(&mut self, stage: &mut E, link: &DacLink) {
        let (first, end) = self.ad_range[self.ad_head];
        let other = self.ad_other[self.ad_head];
        let Some((p, lost)) = self.ad_pop() else { return };
        // a redo the stage could not restore for (`collect_marked`): decoded from the wrong
        // state, so concealed as a lost block
        let (out, failed) = osrf_phy_api::timed(stage.collect_marked(p), &STEP_COLLECT_CYCLES, &STEP_COLLECT_POLLS).await;
        link.push_groups_from(p, lost || failed, first as usize, end as usize, &out, other);
    }

    /// A block still arriving (D49 S2): decode its groups that are whole now and hand them to
    /// the sink side.  Only the period next in line, after a block that decoded and passed
    /// its tag, while the sink side's concealment is idle.
    async fn stream_partial<E: DecodeStage>(&mut self, b: &RxBlock, stage: &mut E) {
        self.stream_bits(b, b.partial_bits, false, stage).await;
    }

    /// A whole block just arrived: its remaining groups streamed from it now, unchecked, so
    /// the block after it may stream before this one's take (D49 pipelining; the take still
    /// checks it, and redoes it and the next block if the check changes anything).
    async fn stream_whole<E: DecodeStage>(&mut self, b: &RxBlock, stage: &mut E) {
        if !STREAM_PIPELINE.load(core::sync::atomic::Ordering::Relaxed) || b.len == 0 {
            return;
        }
        // diversity: the preferred branch's copies only, as for partials (the other's copy is
        // held, `on_block`, and may be the damaged one), and the copies of the radio a block
        // began streaming from, whichever is preferred now (PBV R1: the other
        // radio's copy goes on from what streamed only where it matches it, `stream_bits`)
        if self.two_branches && b.branch != self.pref_branch && !self.streams.iter().flatten().any(|x| x.period == b.period && x.branch == b.branch) {
            return;
        }
        self.stream_bits(b, b.len as u16 * 8, true, stage).await;
    }

    /// Stream `b`'s first `bits` payload bits.  `whole`: `b` is the whole block, whose arrival
    /// the playout has already heard of and stamped.
    async fn stream_bits<E: DecodeStage>(&mut self, b: &RxBlock, bits: u16, whole: bool, stage: &mut E) {
        use core::sync::atomic::Ordering::Relaxed;
        let Some(link) = self.dac else { return };
        if !STREAM_ON.load(Relaxed) {
            return;
        }
        let skip = |k: usize| STREAM_SKIP[k].fetch_add(1, Relaxed);
        {
            use core::sync::atomic::Ordering::Relaxed;
            let i = b.period as usize % 64;
            if !whole {
                if STREAM_PART_BITS[i].load(Relaxed) > bits || STREAM_REASON[i].load(Relaxed) == 0 {
                    STREAM_PART_BITS[i].store(0, Relaxed);
                }
                STREAM_PART_BITS[i].fetch_max(bits, Relaxed);
            }
        }
        // the block taken next; or one after it while every block from the next to it is
        // wholly streamed (the take before it, ~100 us of BCH and tag, held its first groups
        // back, 2026-10-02; the takes may run behind, they only check)
        let next = self.decode_next == Some(b.period);
        let after = !next
            && STREAM_PIPELINE.load(Relaxed)
            && self.decode_next.is_some_and(|c| {
                let ahead = b.period.wrapping_sub(c);
                ahead < osrf_audio::STATE_SLOTS as u32
                    && !(self.gapless && (self.ctl.is_control(b.period) || self.drops.drops(b.period)))
                    && (0..ahead).all(|d| {
                        let q = c.wrapping_add(d);
                        self.streams.iter().flatten().any(|x| x.period == q && x.valid && x.from >= GROUPS_PER_BLOCK)
                    })
            });
        if !next && !after {
            sim_trace!("nostream p{} bits {} whole {}: not next (cursor {:?}, records {:?})", b.period, bits, whole, self.decode_next, self.streams.map(|x| x.map(|x| (x.period, x.from, x.valid))));
            if whole {
                return;
            }
            stream_reason(b.period, 1);
            let k = skip(0) as usize % 4;
            let d = self.decode_next.map_or(0xFFFF, |c| b.period.wrapping_sub(c) & 0xFFFF);
            STREAM_SKIP_LAST[k].store((d << 16) | bits as u32, Relaxed);
            return;
        }

        let from = match self.streams.iter().flatten().find(|x| x.period == b.period) {
            Some(st) if !st.valid => {
                sim_trace!("nostream p{}: invalid", b.period);
                return;
            }
            Some(st) if st.branch != b.branch && st.from < GROUPS_PER_BLOCK => {
                // begun from the other radio's copy (the preferred radio moved, or the first
                // faded): this copy goes on from the next group only where its calls for the
                // groups already streamed are the same as the other's (side info and resync
                // field included), so that the block heard is this copy's whole decode, as when
                // a take matches a stream (`after_take`).  Otherwise this block streams no
                // further and its take finishes it: never one radio's first groups and the
                // other's later ones (PBV R1).
                let (streamed, spec) = (st.from, st.spec);
                let mut probe = DecodeJob::new(self.rx.effective_listen());
                let n = (b.len as usize).min(MAX_BLOCK_BYTES);
                sim_cost!(Speculate);
                let same = self.rx.speculate(b.period, &b.bytes[..n], bits as u32, 0, &mut probe).is_some_and(|end| end >= streamed) && probe.same_as(&spec, streamed);
                if !same {
                    STREAM_OTHER_COPY_STOPPED.fetch_add(1, Relaxed);
                    sim_trace!("nostream p{}: streamed to {} from branch {}, this copy differs", b.period, streamed, st.branch);
                    return;
                }
                if let Some(st) = self.streams.iter_mut().flatten().find(|x| x.period == b.period) {
                    st.branch = b.branch;
                }
                streamed
            }
            Some(st) => st.from,
            None => 0,
        };
        if from >= GROUPS_PER_BLOCK {
            return;
        }
        if self.ad_len >= AD_DEPTH || !stage.can_submit() || (from == 0 && !link.has_room()) {
            stream_ev(14, b.period, ((self.ad_len as u32) << 8) | ((stage.can_submit() as u32) << 4) | link.has_room() as u32, self.decode_next, self.stream_hint());
            sim_trace!("nostream p{}: room (ad {} submit {} link {})", b.period, self.ad_len, stage.can_submit(), link.has_room());
            stream_reason(b.period, 2);
            skip(3);
            return;
        }
        // let the radio task read first: its reads are what hand up the next partial, and a
        // read held off by the audio task's work arrives as the whole block (2026-10-01)
        stream_ev(10, b.period, 0, self.decode_next, self.stream_hint());
        if YIELD_FOR_RADIO.load(Relaxed) {
            embassy_futures::yield_now().await;
        }
        stream_ev(11, b.period, 0, self.decode_next, self.stream_hint());
        let mut job = DecodeJob::new(self.rx.effective_listen());
        let n = (b.len as usize).min(MAX_BLOCK_BYTES);
        sim_cost!(Speculate);
        let Some(end) = self.rx.speculate(b.period, &b.bytes[..n], bits as u32, from, &mut job) else {
            stream_reason(b.period, 3);
            skip(4);
            return;
        };
        if end <= from {
            if from == 0 {
                stream_reason(b.period, 4);
            }
            return;
        }
        stream_reason(b.period, 5);
        // groups of this block go out before its take: the ties go to the streamed radio
        // from here, this block's take's included
        if !self.tie_streaming {
            self.tie_streaming = true;
            self.sync_tie_pref();
        }
        self.tie_unstreamed_run = 0;
        sim_trace!("spec p{} bits {} groups {}..{}", b.period, bits, from, end);
        stream_ev(5, b.period, ((from as u32) << 4) | end as u32, self.decode_next, self.stream_hint());
        if from == 0 {
            if after {
                STREAM_PIPELINED.fetch_add(1, Relaxed);
            }
            // a free record, else one not for the block taken next or those after it
            let c = self.decode_next.unwrap_or(b.period);
            let keep = |x: &Option<Streaming>| x.is_some_and(|x| x.period.wrapping_sub(c) < osrf_audio::STATE_SLOTS as u32);
            let k = (0..self.streams.len()).find(|&k| !keep(&self.streams[k])).unwrap_or(0);
            if let Some(old) = self.streams[k] {
                stream_ev(8, b.period, old.period, self.decode_next, Some(old.period));
            }
            self.streams[k] = Some(Streaming { period: b.period, spec: job, from: 0, valid: true, branch: b.branch });
            STREAM_STARTED_P[b.period as usize % 64].store(b.period, Relaxed);
            stage_stamp(&STAGE_SUBMIT, &STAGE_SUBMIT_P, b.period);
            // the playout hears of the period now: the sink side may want it before its
            // whole block is in, and a period it has not heard of reads as not arrived (a
            // whole block's arrival already told it)
            if !whole {
                self.on_arrival(b.period);
                ARRIVAL_CYC[b.period as usize % 64].store(dwt(), Relaxed);
                STREAM_STAMPED[b.period as usize % 64].store(true, Relaxed);
            }
            STREAM_BLOCKS.fetch_add(1, Relaxed);
        }
        if let Some(st) = self.streams.iter_mut().flatten().find(|x| x.period == b.period) {
            st.spec.groups[from..end].copy_from_slice(&job.groups[from..end]);
            st.from = end;
        }
        stage.submit(b.period, &job).await;
        self.ad_push_range(b.period, false, from as u8, end as u8);
        // into the link as soon as decoded, but never holding an arrival back: waiting here
        // for the decoder core while blocks queued up let the sink side overtake the
        // arrivals; not waiting at all left the groups until the next arrival, by when the
        // whole block was in too (2026-10-01)
        while self.ad_len > 0 && link.has_room() {
            if !stage.collect_ready() {
                if self.input.len() > 0 {
                    break;
                }
                match select(stage.wait_collect_ready(), self.input.ready_to_receive()).await {
                    Either::First(()) => {}
                    Either::Second(()) => break,
                }
            }
            self.collect_one_to_dac(stage, link).await;
        }
    }

    /// Take period `c` out of the receiver into `job` (a control period is
    /// skipped); whether the period counts as lost for the concealment.
    fn take_into(&mut self, c: u32, job: &mut DecodeJob) -> bool {
        let mut scratch = MixBlock::SILENCE;
        let ct = dwt();
        self.stats.blocks = self.stats.blocks.wrapping_add(1);
        let lost = if self.ctl.is_control(c) {
            self.rx.skip(c, job, &mut scratch);
            // no audio in it, and the codec's concealment is silence: the output concealment fills it
            self.last_lost = true;
            true
        } else {
            let o = self.rx.take(c, job, &mut scratch);
            self.note_outcome_stats(o)
        };
        self.note_partials_wanted();
        self.note_branch(c);
        let tc = dwt().wrapping_sub(ct);
        STEP_TAKE_CYCLES.fetch_add(tc, core::sync::atomic::Ordering::Relaxed);
        if tc > AD_TAKE_MAX.fetch_max(tc, core::sync::atomic::Ordering::Relaxed) {
            AD_TAKE_MAX_AT.store((c % 3000) | ((self.ctl.is_control(c) as u32) << 16), core::sync::atomic::Ordering::Relaxed);
        }
        lost
    }

    /// Hand the stage every period it can have from the decode cursor on:
    /// blocks that have arrived, and control periods.  Stops at the first
    /// missing period (the sink side declares it lost when it is due) and
    /// when the stage has no room.
    async fn decode_ahead<E: DecodeStage>(&mut self, stage: &mut E) {
        let Some(mut c) = self.decode_next else { return };
        while stage.can_submit() && self.ad_len < AD_DEPTH {
            let control = self.ctl.is_control(c);
            if self.gapless && (control || self.drops.drops(c)) {
                self.rx.drop_period(c);
                c = c.wrapping_add(1);
                continue;
            }
            if !control && !self.rx.has(c) {
                break;
            }
            self.submit_period(c, stage).await;
            AD_AHEAD.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            c = c.wrapping_add(1);
        }
        self.decode_next = Some(c);
    }

    /// The stage has been handed `period`: normally it was, on arrival, and
    /// sits at the queue's head.  A period past the cursor (its block never
    /// came, or the playout skipped ahead) is taken now, lost or not, after
    /// the periods still out to the stage -- all older -- are taken back and
    /// dropped; a period before the queue (the playout fell back) likewise.
    async fn ensure_decoded<E: DecodeStage>(&mut self, period: u32, stage: &mut E) {
        let c = self.decode_next.unwrap_or(period);
        let oldest = if self.ad_len > 0 { self.ad_q[self.ad_head].0 } else { c };
        let behind = oldest != period && oldest.wrapping_sub(period) < u32::MAX / 2;
        let past_cursor = c == period || period.wrapping_sub(c) < u32::MAX / 2;
        if !behind && !past_cursor {
            return; // in the queue
        }
        ad_trace(if behind { 1 } else if self.rx.has(period) { 4 } else { 3 }, period, oldest, c, self.playout.newest().unwrap_or(0));
        while let Some((p, _)) = self.ad_pop() {
            let _ = stage.collect(p).await;
            AD_DROPPED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        if behind {
            AD_RESTARTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        } else {
            AD_LATE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        self.submit_period(period, stage).await;
        self.decode_next = Some(period.wrapping_add(1));
    }

    /// Take period `c` out of the receiver (or skip a control period) into a
    /// job for the stage, and queue it.
    async fn submit_period<E: DecodeStage>(&mut self, c: u32, stage: &mut E) {
        let mut job = DecodeJob::new(self.rx.effective_listen());
        let mut scratch = MixBlock::SILENCE;
        let ct = dwt();
        self.stats.blocks = self.stats.blocks.wrapping_add(1);
        let lost = if self.ctl.is_control(c) {
            self.rx.skip(c, &mut job, &mut scratch);
            // no audio in it, and the codec's concealment is silence: the output concealment fills it
            self.last_lost = true;
            true
        } else {
            let o = self.rx.take(c, &mut job, &mut scratch);
            self.note_outcome_stats(o)
        };
        STEP_TAKE_CYCLES.fetch_add(dwt().wrapping_sub(ct), core::sync::atomic::Ordering::Relaxed);
        stage.submit(c, &job).await;
        self.ad_push(c, lost);
    }

    fn ad_push(&mut self, period: u32, lost: bool) {
        self.ad_push_range(period, lost, 0, GROUPS_PER_BLOCK as u8);
    }
    fn ad_push_range(&mut self, period: u32, lost: bool, first: u8, end: u8) {
        self.ad_push_redo(period, lost, first, end, false);
    }
    /// As `ad_push_range`; `other`: a redo from the other radio's copy than the one that
    /// streamed (PBV R1).
    fn ad_push_redo(&mut self, period: u32, lost: bool, first: u8, end: u8, other: bool) {
        if self.ad_len < AD_DEPTH {
            let i = (self.ad_head + self.ad_len) % AD_DEPTH;
            self.ad_q[i] = (period, lost);
            self.ad_range[i] = (first, end);
            self.ad_other[i] = other;
            self.ad_len += 1;
        }
    }
    fn ad_pop(&mut self) -> Option<(u32, bool)> {
        if self.ad_len == 0 {
            return None;
        }
        let x = self.ad_q[self.ad_head];
        self.ad_head = (self.ad_head + 1) % AD_DEPTH;
        self.ad_len -= 1;
        Some(x)
    }

    /// A block still arriving (D49 S2a): note when our mix's first and last groups were whole.
    fn on_partial(&mut self, b: &RxBlock) {
        sim_cost!(Item);
        stage_stamp(&STAGE_TASK, &STAGE_TASK_P, b.period);
        use core::sync::atomic::Ordering::Relaxed;
        PARTIALS.fetch_add(1, Relaxed);
        let m = self.rx.plan().mixes[self.rx.mix()];
        let i = b.period as usize % 64;
        for (k, g) in [0usize, GROUPS_PER_BLOCK - 1].into_iter().enumerate() {
            let end = m.group_start[g] + m.bits_per_group;
            if b.partial_bits as u32 >= end && GROUP_SET[i].load(Relaxed) & (1 << k) == 0 {
                GROUP_CYC[i][k].store(dwt(), Relaxed);
                GROUP_SET[i].fetch_or(1 << k, Relaxed);
            }
        }
    }
    /// The whole block of a period whose groups were seen early: how early.
    fn note_group_leads(period: u32) {
        use core::sync::atomic::Ordering::Relaxed;
        let i = period as usize % 64;
        let set = GROUP_SET[i].swap(0, Relaxed);
        for k in 0..2 {
            if set & (1 << k) != 0 {
                let lead = dwt().wrapping_sub(GROUP_CYC[i][k].load(Relaxed));
                if lead < 50_000_000 {
                    GROUP_LEAD_SUM[k].fetch_add(lead >> 4, Relaxed);
                    GROUP_LEAD_N[k].fetch_add(1, Relaxed);
                }
            }
        }
    }

    /// Diversity: whether a partial block is the one to stream: only the preferred branch's
    /// ([`Self::note_branch`]), and a period from the branch whose partial came first; the
    /// other branch's partials of it are dropped (both
    /// branches' partials of one period cost the streaming pack ~500 blocks a minute in the host
    /// simulation, `sim_pack::pack_runtime_two_branches`, 2026-10-07), while a period the first
    /// branch lost still streams from the second.  With one branch, every partial.
    fn partial_wanted(&mut self, b: &RxBlock) -> bool {
        if b.branch != 0 {
            self.two_branches = true;
        }
        {
            let ps = &mut self.partial_seen[b.period as usize % 16];
            if ps.0 != b.period {
                *ps = (b.period, 0);
            }
            ps.1 |= 1 << b.branch.min(7);
        }
        // two branches: only the preferred one streams (the other's copy of a period it
        // damaged would stream bad groups and cost a redo when the good copy is taken)
        if self.two_branches && b.branch != self.pref_branch {
            return false;
        }
        let o = &mut self.partial_owner[b.period as usize % 16];
        if o.0 == b.period {
            return o.1 == b.branch;
        }
        *o = (b.period, b.branch);
        true
    }

    /// Whether no copy of `period` can still come: every branch has handed up part of a later
    /// period, and each branch hands its blocks up in order.  The decode cursor then takes
    /// `period` as lost at once and the next period streams from its first partial; until
    /// 2026-10-13 only a later whole block told it, so the period after a loss went whole after
    /// its arrival and missed its take, and the trim's slack guard slowed the DAC for every
    /// such miss (host simulation, both branches losing every 250th period: air to play 719 us
    /// against 420 clean).  A branch that hands up whole blocks only never says so early.
    /// With the sub-band codecs the later period may be up to [`Playout::FAR_PERIODS`] on (the
    /// periods between that the sink side has played are passed over, `lost_and_played`):
    /// after a fade the first period back is ~600 on, and with 16 its partials were turned
    /// away, it went whole after its arrival and missed its take once a fade (host simulation,
    /// 2026-10-13).  Not with `direct`, which takes each lost period: the walk then began at the
    /// first partial and the simulated fades gained a playout skip and a resync.
    fn passed_by_every_branch(&self, period: u32) -> bool {
        let all = if self.two_branches { 0b11 } else { 0b01 };
        let window = self.gone_window();
        self.partial_seen.iter().any(|&(p, m)| {
            let d = p.wrapping_sub(period);
            d >= 1 && d < window && m & all == all
        })
    }
    /// How far on a partial seen from every branch tells the cursor that a period is gone
    /// ([`Self::passed_by_every_branch`]).
    fn gone_window(&self) -> u32 {
        if self.lost_is_silence() {
            Playout::FAR_PERIODS
        } else {
            16
        }
    }
    /// The codec conceals a lost group as silence and moves no state (the sub-band codecs).
    fn lost_is_silence(&self) -> bool {
        let plan = self.rx.plan();
        matches!(plan.mode.codec(plan.mixes[self.rx.mix()].width), osrf_link_mode::Codec::Subband(_))
    }

    /// Nothing of `period` came, the sink side has played past it, and the codec's lost group
    /// is silence that moves no state (the sub-band codecs): a take would only make a block the
    /// sink side drops.  The full-band codec (`direct`) conceals with a decaying prediction,
    /// which moves its state, so its lost periods are still taken one by one.
    /// `played_to`: the playout's next period, read once per batch (the sink side only moves
    /// it on, so an older reading passes over fewer periods, never one still due).
    fn lost_and_played(&self, period: u32, played_to: Option<u32>) -> bool {
        self.lost_is_silence()
            && played_to.is_some_and(|cur| (1..u32::MAX / 2).contains(&cur.wrapping_sub(period)))
            && self.nothing_of(period)
    }
    /// Whole blocks (no streaming), two branches: the take of `c` waits one step -- for the next
    /// arrival, normally the other branch's copy of `c` -- when the one copy here fails its
    /// check and the other branch handed up the period before (its copy of `c` may be on the
    /// way; a branch gone quiet costs one wait, not one a period).  A take ran at a period's
    /// first copy, so the second, 66-220 us behind it, was never looked at, and a damaged first
    /// copy was concealed with a clean second one in hand (bench 2026-10-31, radio A slipping,
    /// B clean: up to 190 blocks a second).  The next step takes it with whatever came.
    fn take_waits(&mut self, c: u32) -> bool {
        if !self.two_branches || STREAM_ON.load(core::sync::atomic::Ordering::Relaxed) || self.take_waited == Some(c) {
            return false;
        }
        let Some(branch) = self.rx.lone_copy(c) else { return false };
        if self.last_whole[1 - (branch & 1) as usize] != c.wrapping_sub(1) {
            return false;
        }
        sim_cost!(Take);
        if !self.rx.pending_fails(c) {
            return false;
        }
        self.take_waited = Some(c);
        true
    }
    /// The `n` periods from `first` passed over by [`Self::lost_and_played`]: counted as lost
    /// takes count them.  The preferred branch stays: no copy came from either, which says
    /// nothing against it (a lost take moves it to the other branch, so the walk's ~600 lost
    /// takes a fade moved it 600 times, an even number; once for the whole run would switch it
    /// at every fade).
    fn pass_lost(&mut self, first: u32, n: u32) {
        self.rx.pass_lost(first, n);
        self.stats.blocks = self.stats.blocks.wrapping_add(n);
        self.stats.concealed = self.stats.concealed.wrapping_add(n);
        self.last_lost = true;
        self.note_partials_wanted();
    }

    /// The period the decode cursor takes next (after the takes begun on the stage).
    fn waiting_cursor(&self) -> Option<u32> {
        self.begun_last().map(|l| l.wrapping_add(1)).or(self.decode_next)
    }
    /// Nothing of `period` is here: no whole block, no streamed groups.
    fn nothing_of(&self, period: u32) -> bool {
        !self.rx.has(period) && !self.streams.iter().flatten().any(|x| x.period == period)
    }
    /// A partial of `seen` came while the decode cursor waits for an earlier period of which
    /// nothing came and none can still come ([`Self::passed_by_every_branch`]).
    fn waiting_on_gone(&self, seen: u32) -> bool {
        self.waiting_cursor().is_some_and(|c| {
            let d = seen.wrapping_sub(c);
            d >= 1 && d < self.gone_window() && !self.ctl.is_control(c) && self.nothing_of(c) && self.passed_by_every_branch(c)
        })
    }

    /// One arrived block into the receiver (or the control assembler) and the playout.
    fn on_block(&mut self, b: &RxBlock, keys: &dyn KeyLookup) -> Option<ControlEvent> {
        sim_cost!(Item);
        stage_stamp(&STAGE_TASK, &STAGE_TASK_P, b.period);
        if b.partial_bits > 0 {
            if self.partial_wanted(b) {
                self.on_partial(b);
            }
            return None;
        }
        ARRIVED_PERIOD[b.period as usize % 64].store(b.period, core::sync::atomic::Ordering::Relaxed);
        if b.branch != 0 {
            self.two_branches = true;
        }
        self.note_rssi(b);
        self.last_whole[(b.branch & 1) as usize] = b.period;
        if !self.two_branches || self.ctl.is_control(b.period) {
            return self.on_block_now(b, keys);
        }
        // Diversity: the preferred branch's copy is offered first, so a take finds it first and
        // the other branch's as its second copy (`Receiver::offer`; which copy a tie plays does
        // not depend on this order: each copy carries its branch, `Receiver::set_preferred`).  A copy from the other
        // branch waits for the preferred one's copy of its period, or for any later whole
        // block -- only while that copy is on the way (the preferred branch handed up a partial
        // of the period); a period it lost (none) is offered at once (held, such periods came
        // a block late and the stream lost two periods in seven when one in seven was lost,
        // host simulation, 2026-10-07).
        let mut event = None;
        let ps = self.partial_seen[b.period as usize % 16];
        let pref_coming = ps.0 == b.period && ps.1 & (1 << self.pref_branch.min(7)) != 0;
        if b.branch != self.pref_branch && pref_coming {
            if let Some(h) = self.held_whole.replace(*b) {
                if h.period != b.period {
                    event = self.on_block_now(&h, keys);
                }
            }
            return event;
        }
        let held = self.held_whole.take();
        if let Some(h) = held.filter(|h| h.period != b.period) {
            event = self.on_block_now(&h, keys);
        }
        if let Some(e) = self.on_block_now(b, keys) {
            event = Some(e);
        }
        if let Some(h) = held.filter(|h| h.period == b.period) {
            let _ = self.on_block_now(&h, keys);
        }
        event
    }

    /// Diversity, after a take of `period`: the preferred branch moves to the other one on
    /// evidence against it -- at once when its copy failed (the receiver played the other's,
    /// or neither passed), after two takes in a row without its copy (a fade on its antenna:
    /// one missing copy alone, the other branch's playing, switched there and straight back,
    /// and the stream lost its partials on every switch in the host simulation, 2026-10-07).
    fn note_branch(&mut self, period: u32) {
        self.played_branch = None;
        if !self.two_branches {
            return;
        }
        while self.paired_seen != self.rx.stats.paired {
            self.paired_seen = self.paired_seen.wrapping_add(1);
            sim_cost!(Pair);
        }
        while self.paired_tags_seen != self.rx.stats.paired_tags {
            self.paired_tags_seen = self.paired_tags_seen.wrapping_add(1);
            sim_cost!(PairTag);
        }
        let alt = self.rx.stats.alternates;
        let used_alt = alt != self.alternates_seen;
        self.alternates_seen = alt;
        // a tie that went to the second copy (the tie's radio's, `RssiPref`) is no evidence
        // against the first: only the copy played is counted from it
        let ts = self.rx.stats.tie_seconds;
        let tie_second = ts != self.tie_seconds_seen;
        self.tie_seconds_seen = ts;
        let f = self.first_branch[period as usize % 16];
        let first = if f.0 == period { f.1 } else { self.pref_branch };
        if !self.last_lost {
            let played = if used_alt || tie_second { 1 - first } else { first };
            self.played_branch = Some(played);
            if played == 1 {
                PLAYED_FROM_B.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
        }
        if used_alt || self.last_lost {
            // the first copy failed, or no copy passed: the other branch than the first's
            self.pref_branch = 1 - first;
            self.pref_misses = 0;
        } else if first != self.pref_branch {
            self.pref_misses = self.pref_misses.saturating_add(1);
            if self.pref_misses >= 2 {
                self.pref_branch = first;
                self.pref_misses = 0;
            }
        } else {
            self.pref_misses = 0;
        }
        let tp = self.rx.stats.tie_played;
        for i in 0..2 {
            let d = tp[i].wrapping_sub(self.tie_played_seen[i]);
            if self.tie_streaming {
                self.stats.ties_streaming[i] = self.stats.ties_streaming[i].wrapping_add(d);
            } else {
                self.stats.ties_unstreamed[i] = self.stats.ties_unstreamed[i].wrapping_add(d);
            }
        }
        self.tie_played_seen = tp;
        self.note_streaming();
        self.sync_tie_pref();
    }

    /// After each take (diversity): whether the pack streams, for the ties' sake.  Streaming
    /// is a pack streaming partials (`STREAM_ON`) whose receiver hands out groups before the
    /// check (`Receiver::can_speculate`: keyed, a block passed and none failed since, not
    /// muted; the radios' partials are paused otherwise, `PARTIALS_PAUSED`).  Streaming
    /// begins as soon as a block's groups go out before its take (`stream_partial`) or a take
    /// finds the receiver able to stream, so no streamed block is taken under the RSSI's tie;
    /// it ends after [`TIE_UNSTREAMED_TAKES`] takes in a row that could not stream, so a single
    /// failed block's pause does not move the tie back and forth.  While streaming the
    /// tie goes to the radio whose partials stream (`pref_branch`): a tie then never plays the
    /// copy that was not streamed, which would redo the streamed block with its groups already
    /// out (heard) left as they were.  Otherwise (muted, unkeyed or acquiring, after a restart,
    /// whole blocks only) the RSSI's, once both radios have a level.
    fn note_streaming(&mut self) {
        let streams = STREAM_ON.load(core::sync::atomic::Ordering::Relaxed) && self.rx.can_speculate();
        if streams {
            self.tie_streaming = true;
            self.tie_unstreamed_run = 0;
        } else if self.tie_streaming {
            self.tie_unstreamed_run = self.tie_unstreamed_run.saturating_add(1);
            if self.tie_unstreamed_run >= TIE_UNSTREAMED_TAKES {
                self.tie_streaming = false;
                self.tie_unstreamed_run = 0;
            }
        }
    }

    /// The radio a paired take's tie goes to, into the receiver: while
    /// streaming ([`Self::note_streaming`]) the radio whose partials stream; otherwise the
    /// RSSI's ([`RssiPref`]) once both radios handed up a level, the preferred branch's until
    /// then.
    fn sync_tie_pref(&mut self) {
        let t = if self.tie_streaming { None } else { self.rssi_pref.preferred() };
        let p = t.unwrap_or(self.pref_branch);
        if p != self.rx.preferred() {
            self.rx.set_preferred(p);
            if t.is_some() {
                TIE_PREF_MOVES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
        }
        TIE_PREF.store(t.map_or(0xFF, |t| t as u32), core::sync::atomic::Ordering::Relaxed);
    }
    /// A whole block's RSSI into the tie's preference (it has one once both radios handed up
    /// a level: one radio, never).
    fn note_rssi(&mut self, b: &RxBlock) {
        if let Some(dbm) = b.rssi_dbm {
            self.rssi_pref.note(b.branch, dbm);
            if self.rssi_pref.preferred().is_some() {
                self.sync_tie_pref();
            }
        }
    }

    /// One arrived whole block into the receiver (or the control assembler) and the playout.
    fn on_block_now(&mut self, b: &RxBlock, keys: &dyn KeyLookup) -> Option<ControlEvent> {
        self.note_continuity(b);
        {
            let f = &mut self.first_branch[b.period as usize % 16];
            if f.0 != b.period {
                *f = (b.period, b.branch);
            }
        }
        Self::note_group_leads(b.period);
        let mut event = self.take_control_bit(b, keys);
        let bytes = &b.bytes[..b.len as usize];
        match self.ctl.chunk(b.period) {
            Some((Kind::Beacon, _)) => {
                let br = (b.branch as usize).min(1);
                if let Some((base, full)) = self.beacon_asm[br].push(b.period, bytes) {
                    if let Some(ev) = self.on_beacon_from(br, &full[..control::BEACON_LEN], base, keys) {
                        event = Some(ev);
                    }
                }
                self.on_arrival(b.period);
            }
            Some((Kind::Labels, _)) => {
                let br = (b.branch as usize).min(1);
                if let Some((base, full)) = self.labels_asm[br].push(b.period, bytes) {
                    if let Some(l) = Labels::decode(control::CHUNKED_LABELS, &full[..control::LABELS_LEN], self.rx.key(), base) {
                        if let Some(ev) = self.labels_window(br, base, l) {
                            event = Some(ev);
                        }
                    }
                }
                self.on_arrival(b.period);
            }
            None => {
                self.rx.offer_from(b.period, bytes, b.branch);
                self.on_arrival(b.period);
            }
        }
        event
    }

    /// [`Self::drain`] for a streaming pack: every whole block in the queue is offered at once
    /// (the playout must hear of all of them before the sink side runs again: a backlog fed in
    /// between awaits left arrivals landing behind the sink side, three of them a resync onto
    /// an old period, about three blocks late, in the host simulation of a reader stall,
    /// 2026-10-01), then the newest partial is streamed unless its own whole block was in the
    /// batch.
    async fn drain_streaming<E: DecodeStage>(&mut self, stage: &mut E, keys: &dyn KeyLookup) -> Option<ControlEvent> {
        let mut event = None;
        let mut held: Option<RxBlock> = None;
        let mut whole_newest: Option<u32> = None;
        let mut budget = CHANNEL_DEPTH;
        while budget > 0 {
            budget -= 1;
            let Ok(mut b) = self.input.try_receive() else { break };
            if !bench_arrival(&mut b) {
                continue;
            }
            if b.partial_bits > 0 {
                if !self.partial_wanted(&b) {
                    continue;
                }
                stream_ev(3, b.period, b.partial_bits as u32, self.decode_next, self.stream_hint());
                self.on_partial(&b);
                held = Some(b);
                continue;
            }
            stream_ev(4, b.period, 0, self.decode_next, self.stream_hint());
            whole_arrival_stamps(&b);
            whole_newest = Some(b.period);
            if let Some(e) = self.on_block(&b, keys) {
                event = Some(e);
            }
            self.stream_whole(&b, stage).await;
        }
        if let Some(h) = held {
            let whole_in = whole_newest.is_some_and(|w| h.period.wrapping_sub(w) > u32::MAX / 2 || h.period == w);
            if !whole_in {
                // the block after the one taken next streams before that take when it may
                // (pipelining), else after it
                self.stream_partial(&h, stage).await;
                self.decode_ahead_to_dac(stage).await;
                self.stream_partial(&h, stage).await;
            }
        }
        event
    }

    fn drain(&mut self, keys: &dyn KeyLookup) -> Option<ControlEvent> {
        let mut event = None;
        while let Ok(b) = self.input.try_receive() {
            if b.partial_bits > 0 {
                if self.partial_wanted(&b) {
                    self.on_partial(&b);
                    self.held_partial = Some(b);
                }
                continue;
            }
            Self::note_group_leads(b.period);
            self.note_continuity(&b);
            self.note_rssi(&b);
            self.last_whole[(b.branch & 1) as usize] = b.period;
            if let Some(e) = self.take_control_bit(&b, keys) {
                event = Some(e);
            }
            let bytes = &b.bytes[..b.len as usize];
            match self.ctl.chunk(b.period) {
                Some((Kind::Beacon, _)) => {
                    let br = (b.branch as usize).min(1);
                    if let Some((base, full)) = self.beacon_asm[br].push(b.period, bytes) {
                        if let Some(ev) = self.on_beacon_from(br, &full[..control::BEACON_LEN], base, keys) {
                            event = Some(ev);
                        }
                    }
                    self.on_arrival(b.period);
                }
                Some((Kind::Labels, _)) => {
                    let br = (b.branch as usize).min(1);
                    if let Some((base, full)) = self.labels_asm[br].push(b.period, bytes) {
                        if let Some(l) =
                            Labels::decode(control::CHUNKED_LABELS, &full[..control::LABELS_LEN], self.rx.key(), base)
                        {
                            if let Some(ev) = self.labels_window(br, base, l) {
                                event = Some(ev);
                            }
                        }
                    }
                    self.on_arrival(b.period);
                }
                None => {
                    // the playout hears of every arrival: ones the receiver
                    // calls stale are how it notices it anchored on a bad
                    // period
                    self.rx.offer_from(b.period, bytes, b.branch);
                    self.on_arrival(b.period);
                }
            }
        }
        event
    }

    fn produce(&mut self, decoder: &mut dyn Decoder, out: &mut MixBlock) -> bool {
        // gapless: control and PHY periods are not part of the audio at all;
        // the matcher, or a DAC clock trimmed to the audio rate, absorbs the
        // 0.3 % they take from the period clock.  Otherwise they are concealed
        // (the sink would run dry).
        // (A field, not `matcher.is_some()`: the pipelined step holds the
        // matcher out of `self` while it produces.)
        let gapless = self.gapless;
        let mut passed = 0;
        loop {
            match self.playout.next_period() {
                None => {
                    self.stats.waiting = self.stats.waiting.wrapping_add(1);
                    return false;
                }
                Some(period) if gapless && (self.ctl.is_control(period) || self.drops.drops(period)) => {
                    self.rx.drop_period(period);
                    passed += 1;
                    if passed > 8 {
                        return false;
                    }
                }
                Some(period) if self.ctl.is_control(period) => {
                    self.stats.blocks = self.stats.blocks.wrapping_add(1);
                    self.rx.skip(period, decoder, out);
                    // no audio in it, and the codec's concealment is silence: the output
                    // concealment fills it
                    self.last_lost = true;
                    return true;
                }
                Some(period) => {
                    self.stats.blocks = self.stats.blocks.wrapping_add(1);
                    let o = self.rx.take(period, decoder, out);
                    self.note_outcome_stats(o);
                    return true;
                }
            }
        }
    }
    pub async fn run<S: AudioSink>(
        &mut self,
        sink: &mut S,
        decoder: &mut dyn Decoder,
        keys: &dyn KeyLookup,
    ) -> ! {
        loop {
            let _ = self.step(sink, decoder, keys).await;
        }
    }
}

/// Decoded blocks the sink side may hold ahead of the DAC.
const DAC_Q: usize = 8;

struct PcmQueue {
    /// (period, lost, block, groups decoded so far from 0)
    items: [(u32, bool, MixBlock, u8); DAC_Q],
    head: usize,
    len: usize,
    /// The block the sink side took in part (D49): later groups land here.
    cur: Option<(u32, bool, MixBlock, u8)>,
    /// `cur` had a redo from the other radio's copy (PBV R1): no later groups go into it.
    cur_held: bool,
}

/// What an arrival-driven pack's two halves share when the sink side runs
/// as its own task on an interrupt executor above the audio task: the
/// playout, the decoded blocks in period order, and the settings the sink
/// side needs.  The audio task (thread executor) takes, submits and
/// collects -- the decoder core's wake reaches the thread executor and not
/// an interrupt one -- and pushes PCM; the sink side only waits for room
/// in the DAC ring and writes the period due, so a refill is never behind
/// an arrival's take (2026-09-29).
pub struct DacLink {
    playout: BlockingMutex<CriticalSectionRawMutex, core::cell::RefCell<Playout>>,
    q: BlockingMutex<CriticalSectionRawMutex, core::cell::RefCell<PcmQueue>>,
    cfg: BlockingMutex<CriticalSectionRawMutex, core::cell::Cell<Option<(bool, Control, DropSchedule)>>>,
    /// The sink side, woken by a push while it waits for one (`pushed_after`).
    waker: AtomicWaker,
    /// The sink side waits for a push (`pushed_after`): only then does a push wake it.  The
    /// waker stays registered after a wake (embassy-sync's `AtomicWaker`), so from the first
    /// block taken in part on, every push woke the sink side's task for nothing: the Teensy
    /// pack's DAC side went from 22 to 29 per mille for good at its first part take, 35 min
    /// into a bench run (2026-10-17).
    push_waiting: core::sync::atomic::AtomicBool,
    /// The sink side's concealment is not recovering from a loss (streaming may go on).
    pub plc_idle: core::sync::atomic::AtomicBool,
    /// Pushes so far (the sink side waits for one while a block it took in part fills).
    pushes: core::sync::atomic::AtomicU32,
    gain: core::sync::atomic::AtomicU32,
    /// Bench: blocks written, periods due but not in the queue (concealed), queue entries
    /// older than the period due (dropped), writes before anything arrived, sink errors.
    pub blocks: core::sync::atomic::AtomicU32,
    pub concealed: core::sync::atomic::AtomicU32,
    /// `concealed`, never reset (the per-second loss ring reads it).
    pub concealed_total: core::sync::atomic::AtomicU32,
    pub dropped: core::sync::atomic::AtomicU32,
    pub waiting: core::sync::atomic::AtomicU32,
    pub sink_errors: core::sync::atomic::AtomicU32,
}

impl DacLink {
    pub const fn new() -> Self {
        DacLink {
            playout: BlockingMutex::new(core::cell::RefCell::new(Playout::new(4))),
            q: BlockingMutex::new(core::cell::RefCell::new(PcmQueue {
                items: [(0, false, MixBlock::SILENCE, 0); DAC_Q],
                head: 0,
                len: 0,
                cur: None,
                cur_held: false,
            })),
            plc_idle: core::sync::atomic::AtomicBool::new(true),
            pushes: core::sync::atomic::AtomicU32::new(0),
            cfg: BlockingMutex::new(core::cell::Cell::new(None)),
            waker: AtomicWaker::new(),
            push_waiting: core::sync::atomic::AtomicBool::new(false),
            gain: core::sync::atomic::AtomicU32::new(256),
            blocks: core::sync::atomic::AtomicU32::new(0),
            concealed: core::sync::atomic::AtomicU32::new(0),
            concealed_total: core::sync::atomic::AtomicU32::new(0),
            dropped: core::sync::atomic::AtomicU32::new(0),
            waiting: core::sync::atomic::AtomicU32::new(0),
            sink_errors: core::sync::atomic::AtomicU32::new(0),
        }
    }
    pub fn playout(&self) -> Playout {
        self.playout.lock(|p| *p.borrow())
    }
    fn playout_mut<T>(&self, f: impl FnOnce(&mut Playout) -> T) -> T {
        self.playout.lock(|p| {
            let mut p = p.borrow_mut();
            OUTPUT_START.update(&mut p, &OUTPUT_HOLD, f)
        })
    }
    fn has_room(&self) -> bool {
        self.q.lock(|q| q.borrow().len < DAC_Q)
    }
    /// Drop every queued block (the stream started over).
    fn clear(&self) {
        self.q.lock(|q| {
            let mut q = q.borrow_mut();
            q.head = 0;
            q.len = 0;
            q.cur = None;
            q.cur_held = false;
        });
    }
    /// Groups `first..end` of `period`'s block: a whole block (0..4), a streamed block's
    /// first groups (a new entry), or its later ones (into its entry, or into the block the
    /// sink side took in part).  `lost` sticks.  A redo (0..4 again) replaces what was not
    /// written yet; what was, stays as played.  A push of no groups (a checked block whose
    /// groups all went out streaming) carries its `lost` alone: it went straight to the link,
    /// ahead of those groups still on their way through the stage, and counting it as the
    /// block's last groups let the sink side take or finish the block with groups never
    /// copied, zeros, and drop the real ones when they came (on the bench at a 50 us target:
    /// about one all-zero group written per part take, heard as dropouts of a few frames,
    /// 14-16 a second; none after, 2026-10-02).
    fn push_groups(&self, period: u32, lost: bool, first: usize, end: usize, block: &MixBlock) {
        self.push_groups_from(period, lost, first, end, block, false);
    }
    /// As [`Self::push_groups`].  `other`: a redo (or cascade) decoded from the other radio's
    /// copy than the one that streamed.  PBV R1 (2026-10-18): into a block
    /// the sink side has not reached, it replaces every group as any redo does (the block
    /// plays whole from the chosen copy); into the block the sink side took in part, whose
    /// first groups have gone out from the streamed copy, none of its groups go in: the block
    /// is marked lost and the sink side fills the rest with the output concealment
    /// (`Plc::conceal_rest`, as for a failed check).  The redo has still run on the decoder,
    /// so the decoder's state follows the played copy.  Decided here, under the queue's lock,
    /// so a block the sink side takes between the take and this push is not spliced.  Later
    /// pushes into that block are dropped too.  Until 2026-10-18 the rest of the block was
    /// written from the redo's copy (PBV option R2).
    fn push_groups_from(&self, period: u32, lost: bool, first: usize, end: usize, block: &MixBlock, other: bool) {
        #[cfg(test)]
        if let Some(log) = SIM_PUSH_LOG.lock().unwrap().as_mut() {
            log.push((period, first, end, block.left, other));
        }
        let carries = end > first;
        stream_ev(15, period, ((first as u32) << 4) | end as u32, None, None);
        sim_trace!("push p{} groups {}..{}", period, first, end);
        let copy = |dst: &mut MixBlock| {
            for g in first..end.min(GROUPS_PER_BLOCK) {
                dst.left[g] = block.left[g];
                dst.right[g] = block.right[g];
            }
        };
        self.q.lock(|q| {
            let mut q = q.borrow_mut();
            let held = q.cur_held;
            if let Some(c) = q.cur.as_mut() {
                if c.0 == period {
                    if other {
                        STREAM_OTHER_COPY_HELD.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                        sim_trace!("push p{}: other copy, state only (PBV R1)", period);
                        #[cfg(test)]
                        SIM_OTHER_COPY_AT.lock().unwrap().push(period);
                    }
                    if other || held {
                        c.1 = true;
                        c.3 = c.3.max(end as u8);
                        q.cur_held = true;
                        return;
                    }
                    copy(&mut c.2);
                    c.1 |= lost;
                    if carries {
                        c.3 = c.3.max(end as u8);
                    }
                    return;
                }
            }
            // a streamed block's entry trims the DAC from its whole block unless early
            let stamp = end >= GROUPS_PER_BLOCK || STREAM_TRIM_EARLY.load(core::sync::atomic::Ordering::Relaxed);
            let (head, len) = (q.head, q.len);
            for k in 0..len {
                let it = &mut q.items[(head + k) % DAC_Q];
                if it.0 == period {
                    copy(&mut it.2);
                    it.1 |= lost;
                    let was = it.3;
                    if carries {
                        // from the other copy (PBV R1): its groups only, none left from the
                        // copy that streamed before
                        it.3 = if other { end as u8 } else { it.3.max(end as u8) };
                    }
                    if was < GROUPS_PER_BLOCK as u8 && it.3 >= GROUPS_PER_BLOCK as u8 && !STREAM_TRIM_EARLY.load(core::sync::atomic::Ordering::Relaxed) {
                        PUSH_CYC[period as usize % 64].store(dwt(), core::sync::atomic::Ordering::Relaxed);
                    }
                    return;
                }
            }
            if first != 0 || q.len >= DAC_Q {
                stream_ev(16, period, ((q.len as u32) << 8) | ((first as u32) << 4) | end as u32, None, None);
            }
            if first == 0 && q.len < DAC_Q {
                let i = (q.head + q.len) % DAC_Q;
                let mut b = MixBlock::SILENCE;
                copy(&mut b);
                q.items[i] = (period, lost, b, end as u8);
                q.len += 1;
                if end >= GROUPS_PER_BLOCK {
                    use core::sync::atomic::Ordering::Relaxed;
                    let started = STREAM_STARTED_P[period as usize % 64].load(Relaxed) == period;
                    if started && TRACE_AT_WHOLE_ENTRY.load(Relaxed) && STREAM_EV_N.load(Relaxed) > 600_000 {
                        stream_ev(7, period, 2, None, None);
                        STREAM_EV_FROZEN.store(true, Relaxed);
                    }
                    WHOLE_ENTRY_N[!started as usize].fetch_add(1, Relaxed);
                    let k = WHOLE_ENTRY_N[0].load(Relaxed).wrapping_add(WHOLE_ENTRY_N[1].load(Relaxed)) as usize % 8;
                    WHOLE_ENTRY_LAST[k].store(((period & 0xFFFF) << 16) | ((started as u32) << 8) | ((first as u32) << 4) | lost as u32, Relaxed);
                }
                ENTRY_STREAMED[period as usize % 64].store(end < GROUPS_PER_BLOCK, core::sync::atomic::Ordering::Relaxed);
                if stamp {
                    PUSH_CYC[period as usize % 64].store(dwt(), core::sync::atomic::Ordering::Relaxed);
                }
            }
        });
        self.pushes.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        if self.push_waiting.swap(false, core::sync::atomic::Ordering::SeqCst) {
            self.waker.wake();
        }
    }
    /// The block the sink side took in part: (period, lost, block, groups decoded).
    fn cur(&self) -> Option<(u32, bool, MixBlock, u8)> {
        self.q.lock(|q| q.borrow().cur)
    }
    fn end_cur(&self) {
        self.q.lock(|q| q.borrow_mut().cur = None);
    }
    /// Wait for the next push after `seen` pushes.
    async fn pushed_after(&self, seen: u32) {
        core::future::poll_fn(|cx| {
            if self.pushes.load(core::sync::atomic::Ordering::Acquire) != seen {
                return core::task::Poll::Ready(());
            }
            // waiting before registered: a push in between wakes (at worst the waker before)
            // and the check below sees it
            self.push_waiting.store(true, core::sync::atomic::Ordering::SeqCst);
            self.waker.register(cx.waker());
            if self.pushes.load(core::sync::atomic::Ordering::SeqCst) != seen {
                return core::task::Poll::Ready(());
            }
            core::task::Poll::Pending
        })
        .await
    }
    /// The block for `period` and how many of its groups are decoded: entries older than it
    /// are dropped first; one newer, or none, means the period is not there.  A block taken
    /// in part becomes the link's current one, where its later groups land.
    fn pop_for(&self, period: u32) -> Option<(bool, MixBlock, u8)> {
        self.q.lock(|q| {
            let mut q = q.borrow_mut();
            while q.len > 0 {
                let (p, lost, _, ready) = q.items[q.head];
                if p == period {
                    let b = q.items[q.head].2;
                    q.head = (q.head + 1) % DAC_Q;
                    q.len -= 1;
                    if (ready as usize) < GROUPS_PER_BLOCK {
                        q.cur = Some((p, lost, b, ready));
                        q.cur_held = false;
                    }
                    return Some((lost, b, ready));
                }
                if period.wrapping_sub(p) < u32::MAX / 2 {
                    // older than the period due
                    q.head = (q.head + 1) % DAC_Q;
                    q.len -= 1;
                    self.dropped.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    continue;
                }
                return None;
            }
            None
        })
    }
}

impl Default for DacLink {
    fn default() -> Self {
        Self::new()
    }
}

/// The sink side of a split pack: one block into the sink per step.
/// The pack's output high shelf on (see [`Shelf`]); the profile clears it from
/// `OSRF_PACK_SHELF=0` to compare by ear.
pub static OUTPUT_SHELF: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// A −2 dB high shelf at 12 kHz (RBJ biquad, S = 1, 48 kHz): −0.5 dB at 10 kHz, −1 at 12,
/// −1.5 at 14, −1.8 at 16, −2 at 20.  It takes back what `sb384as` adds up there: the top
/// two sub-bands' quantization noise measured +0.9 dB at 12–14 kHz, +1.5 at 14–16 and +2.4 at
/// 16–18 over the source on the lab's reference track, heard as a little too much treble
/// (2026-09-30).  Direct form I, f32, per channel.
pub struct Shelf {
    x: [[f32; 2]; 2],
    y: [[f32; 2]; 2],
}

impl Shelf {
    const B: [f32; 3] = [0.891_250_94, 0.060_081_866, 0.153_630_59];
    const A: [f32; 2] = [-0.067_412_962, 0.172_376_35];
    pub const fn new() -> Self {
        Shelf { x: [[0.0; 2]; 2], y: [[0.0; 2]; 2] }
    }
    pub fn process(&mut self, out: &mut MixBlock) {
        self.process_groups(out, 0, GROUPS_PER_BLOCK);
    }
    /// Groups `from..to` only, in order (a block written in parts, D49).
    pub fn process_groups(&mut self, out: &mut MixBlock, from: usize, to: usize) {
        for (ch, side) in [&mut out.left, &mut out.right].into_iter().enumerate() {
            let (x, y) = (&mut self.x[ch], &mut self.y[ch]);
            for grp in side[from..to].iter_mut() {
                for s in grp.iter_mut() {
                    let x0 = *s as f32;
                    let y0 = Self::B[0] * x0 + Self::B[1] * x[0] + Self::B[2] * x[1] - Self::A[0] * y[0] - Self::A[1] * y[1];
                    x[1] = x[0];
                    x[0] = x0;
                    y[1] = y[0];
                    y[0] = y0;
                    *s = y0 as i32;
                }
            }
        }
    }
}

pub struct DacSide {
    plc: Plc,
    last_lost: bool,
    last_out: MixBlock,
    output_peak: u32,
    shelf: Shelf,
    /// A block taken in part (D49): its period and the groups written so far, the
    /// concealment's plan for it and the block as it went out (for the concealment's history).
    part: Option<(u32, usize)>,
    part_plan: Option<osrf_audio::plc::PlayPlan>,
    part_out: MixBlock,
    /// Frames into the fade-in after silence for want of a stream (`FADE_FRAMES` and over:
    /// none).
    fade: u32,
}

impl DacSide {
    /// The fade-in when audio starts after the sink played silence for want of a stream (not
    /// attached, or the playout waiting) or held (`OUTPUT_HOLD`): a stream's first block at
    /// full level after silence was a step, found by a tone at every pack boot (bench,
    /// 2026-10-02).  5 ms.
    const FADE_FRAMES: u32 = 240;
    pub const fn new() -> Self {
        DacSide { plc: Plc::new(), last_lost: false, last_out: MixBlock::SILENCE, output_peak: 0, shelf: Shelf::new(), part: None, part_plan: None, part_out: MixBlock::SILENCE, fade: 0 }
    }
    /// Gain, output shelf and the peak meter on groups `from..to`; `decoded`: a block that
    /// arrived and was not lost (its quiet groups count in [`OUT_QUIET_GROUPS`]).
    fn post(&mut self, out: &mut MixBlock, from: usize, to: usize, link: &DacLink, decoded: bool) {
        if OUTPUT_HOLD.load(core::sync::atomic::Ordering::Relaxed) {
            for g in from..to {
                out.left[g] = [0; osrf_codec::GROUP];
                out.right[g] = [0; osrf_codec::GROUP];
            }
            self.fade = 0;
            return;
        }
        if decoded {
            let mut quiet = 0;
            for g in from..to {
                let p = out.left[g].iter().chain(out.right[g].iter()).fold(0, |p, s| p.max(s.unsigned_abs()));
                quiet += (p <= QUIET_PEAK) as u32;
            }
            if quiet > 0 {
                OUT_QUIET_GROUPS.fetch_add(quiet, core::sync::atomic::Ordering::Relaxed);
            }
        }
        let gain = link.gain.load(core::sync::atomic::Ordering::Relaxed);
        if gain != 256 {
            let g = gain as i64;
            for grp in out.left[from..to].iter_mut().chain(out.right[from..to].iter_mut()) {
                for s in grp.iter_mut() {
                    *s = ((*s as i64 * g) >> 8) as i32;
                }
            }
        }
        if OUTPUT_SHELF.load(core::sync::atomic::Ordering::Relaxed) {
            self.shelf.process_groups(out, from, to);
        }
        if self.fade < Self::FADE_FRAMES {
            for g in from..to {
                for i in 0..osrf_codec::GROUP {
                    let f = self.fade.min(Self::FADE_FRAMES) as i64;
                    out.left[g][i] = (out.left[g][i] as i64 * f / Self::FADE_FRAMES as i64) as i32;
                    out.right[g][i] = (out.right[g][i] as i64 * f / Self::FADE_FRAMES as i64) as i32;
                    self.fade += 1;
                }
            }
        }
        for grp in out.left[from..to].iter().chain(out.right[from..to].iter()) {
            for s in grp {
                self.output_peak = self.output_peak.max(s.unsigned_abs());
            }
        }
    }
    /// The block taken in part is done (whole, or the ring wants the next one): the
    /// concealment keeps its history (idle, it does not touch the audio).
    fn end_part(&mut self, link: &DacLink) {
        if let Some(plan) = self.part_plan.take() {
            self.plc.play_end(&plan, &self.part_out);
        }
        if let Some((_, lost, _, _)) = link.cur() {
            self.last_lost = lost;
        }
        link.end_cur();
        link.plc_idle.store(self.plc.idle(), core::sync::atomic::Ordering::Relaxed);
        self.part = None;
    }
    pub fn take_output_peak(&mut self) -> u32 {
        core::mem::take(&mut self.output_peak)
    }
    pub fn plc_stats(&self) -> osrf_audio::plc::PlcStats {
        self.plc.stats
    }
    /// Wait for room in the sink, then write the period due: the block from
    /// the link's queue, or concealment when it is not there.
    pub async fn step<S: AudioSink>(&mut self, sink: &mut S, link: &DacLink) -> Result<(), S::Error> {
        self.plc.set_style(plc_style());
        // a block taken in part: its groups go in as they are decoded, until the ring wants
        // the next block (then what has not come plays as the sink filled it, and is late)
        if let Some((period, written)) = self.part {
            let seen = link.pushes.load(core::sync::atomic::Ordering::Acquire);
            match link.cur() {
                Some((p, lost, block, ready)) if p == period => {
                    let ready = ready as usize;
                    if lost && written < GROUPS_PER_BLOCK {
                        if let Some(plan) = self.part_plan.take() {
                            // the block turned out lost (its check failed, or the codec
                            // concealed a group, which is silence since 2026-10-11): what has
                            // not gone out is the output concealment's fill
                            let mut out = self.part_out;
                            self.plc.conceal_rest(&plan, &mut out, written);
                            self.part_out = out;
                            self.post(&mut out, written, GROUPS_PER_BLOCK, link, false);
                            if !sink.write_groups(&out, written, GROUPS_PER_BLOCK) {
                                STREAM_LATE_GROUPS.fetch_add((GROUPS_PER_BLOCK - written) as u32, core::sync::atomic::Ordering::Relaxed);
                            }
                            self.part = Some((period, GROUPS_PER_BLOCK));
                            self.end_part(link);
                            return Ok(());
                        }
                    }
                    if ready > written {
                        let mut out = block;
                        if let Some(plan) = &self.part_plan {
                            self.plc.play_groups(plan, &mut out, written, ready);
                        }
                        for g in written..ready {
                            self.part_out.left[g] = out.left[g];
                            self.part_out.right[g] = out.right[g];
                        }
                        self.post(&mut out, written, ready, link, !lost);
                        if !sink.write_groups(&out, written, ready) {
                            STREAM_LATE_GROUPS.fetch_add((ready - written) as u32, core::sync::atomic::Ordering::Relaxed);
                        }
                        self.part = Some((period, ready));
                        if ready >= GROUPS_PER_BLOCK {
                            self.end_part(link);
                        }
                        return Ok(());
                    }
                    match select(sink.ready(), link.pushed_after(seen)).await {
                        Either::Second(()) => return Ok(()),
                        Either::First(()) => {
                            STREAM_LATE_GROUPS.fetch_add((GROUPS_PER_BLOCK - written) as u32, core::sync::atomic::Ordering::Relaxed);
                            self.end_part(link);
                        }
                    }
                }
                _ => self.end_part(link),
            }
        }
        sink.ready().await;
        DAC_SIDE_STEPS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        let (gapless, ctl, drops) = match link.cfg.lock(|c| c.get()) {
            Some(x) => x,
            None => {
                // not attached yet: keep the sink's clock running
                self.fade = 0;
                return sink.write_block(&MixBlock::SILENCE).await;
            }
        };
        if OUTPUT_HOLD.load(core::sync::atomic::Ordering::Relaxed) {
            use core::sync::atomic::Ordering::Relaxed;
            if OUT_INSERT_BLOCKS.load(Relaxed) > 0 {
                // the start step's inserted block: silence in this slot, the playout untouched
                OUT_INSERT_BLOCKS.fetch_sub(1, Relaxed);
                self.fade = 0;
                return sink.write_block(&MixBlock::SILENCE).await;
            }
        }
        let mut out = MixBlock::SILENCE;
        let mut decoded = false;
        let mut passed = 0;
        loop {
            match link.playout_mut(|p| p.next_period()) {
                None => {
                    link.waiting.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    self.fade = 0;
                    break;
                }
                Some(period) if gapless && (ctl.is_control(period) || drops.drops(period)) => {
                    DAC_SIDE_SKIPPED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    passed += 1;
                    if passed > 8 {
                        break;
                    }
                }
                Some(period) => {
                    stream_ev(17, period, 0, None, None);
                    sim_trace!("dac due p{} queue head {:?}", period, link.q.lock(|q| { let q = q.borrow(); (q.len > 0).then(|| (q.items[q.head].0, q.items[q.head].3)) }));
                    let lost = match link.pop_for(period) {
                        Some((lost, b, ready)) if (ready as usize) < GROUPS_PER_BLOCK => {
                            // streamed: the groups decoded so far now, the rest as they come
                            STREAM_PART_TAKES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                            out = b;
                            {
                                use core::sync::atomic::Ordering::Relaxed;
                                let age = dwt().wrapping_sub(ARRIVAL_CYC[period as usize % 64].load(Relaxed));
                                if age < 50_000_000 {
                                    DAC_TAKE_AGE_SUM.fetch_add(age >> 4, Relaxed);
                                    DAC_TAKE_AGE_N.fetch_add(1, Relaxed);
                                    DAC_TAKE_AGE_MIN.fetch_min(age, Relaxed);
                                    DAC_TAKE_AGE_MAX.fetch_max(age, Relaxed);
                                }
                                let slack = dwt().wrapping_sub(PUSH_CYC[period as usize % 64].load(Relaxed));
                                if slack < 50_000_000 {
                                    DAC_SLACK_MIN_CYC.fetch_min(slack as i32, Relaxed);
                                    note_slack(period, slack);
                                }
                                note_air_take(period);
                            }
                            let ready = ready as usize;
                            if PLC_MODE.load(core::sync::atomic::Ordering::Relaxed) != 0 {
                                let plan = self.plc.play_begin();
                                self.plc.play_groups(&plan, &mut out, 0, ready);
                                self.part_plan = Some(plan);
                            }
                            self.part_out = out;
                            self.post(&mut out, 0, ready, link, !lost);
                            self.part = Some((period, ready));
                            self.last_lost = lost;
                            let r = osrf_phy_api::timed(sink.write_block_part(&out, ready), &STEP_SEND_CYCLES, &STEP_SEND_POLLS).await;
                            link.blocks.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                            if r.is_err() {
                                link.sink_errors.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                            }
                            return r;
                        }
                        Some((lost, b, _)) => {
                            out = b;
                            {
                                use core::sync::atomic::Ordering::Relaxed;
                                let age = dwt().wrapping_sub(ARRIVAL_CYC[period as usize % 64].load(Relaxed));
                                if age < 50_000_000 {
                                    let q = ((period % osrf_audio::control::BEACON_INTERVAL) * 4 / osrf_audio::control::BEACON_INTERVAL) as usize;
                                    DAC_TAKE_AGE_BY_QUARTER[q].fetch_add(age >> 4, Relaxed);
                                    DAC_TAKE_AGE_BY_QUARTER_N[q].fetch_add(1, Relaxed);
                                    DAC_TAKE_AGE_SUM.fetch_add(age >> 4, Relaxed);
                                    DAC_TAKE_AGE_N.fetch_add(1, Relaxed);
                                    DAC_TAKE_AGE_MIN.fetch_min(age, Relaxed);
                                    DAC_TAKE_AGE_MAX.fetch_max(age, Relaxed);
                                }
                                let slack = dwt().wrapping_sub(PUSH_CYC[period as usize % 64].load(Relaxed));
                                if slack < 50_000_000 {
                                    DAC_SLACK_MIN_CYC.fetch_min(slack as i32, Relaxed);
                                    note_slack(period, slack);
                                }
                                note_air_take(period);
                            }
                            if let Some(newest) = link.playout.lock(|p| p.borrow().newest()) {
                                DAC_MARGIN_MIN.fetch_min(newest.wrapping_sub(period) as i32, core::sync::atomic::Ordering::Relaxed);
                            }
                            lost
                        }
                        None => {
                            link.concealed.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                            link.concealed_total.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                            DAC_SIDE_MISS_PHASE[((period % 750) / 94) as usize % 8].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                            let (head, len, newest) = link.q.lock(|q| {
                                let q = q.borrow();
                                (if q.len > 0 { q.items[q.head].0 } else { 0 }, q.len as u32, link.playout.lock(|p| p.borrow().newest().unwrap_or(0)))
                            });
                            // arrived but not decoded in time: a timing miss for the trim (one that
                            // never arrived is an outage, and slowing the DAC does not help it).
                            // Judged by the whole block having reached the audio task: "a later
                            // period has arrived" was true for the periods a fade took that fell
                            // due after the signal came back (bench 2026-10-12)
                            if ARRIVED_PERIOD[period as usize % 64].load(core::sync::atomic::Ordering::Relaxed) == period {
                                DAC_SLACK_MISSED.store(true, core::sync::atomic::Ordering::Relaxed);
                                stream_ev(18, period, (len << 16) | (head & 0xFFFF), None, None);
                                {
                                    use core::sync::atomic::Ordering::Relaxed;
                                    MISS_NEAR_LOG[1].fetch_add(1, Relaxed);
                                    if cyc_us(dwt().wrapping_sub(BENCH_LOG_END_CYC.load(Relaxed))) < 2000 {
                                        MISS_NEAR_LOG[0].fetch_add(1, Relaxed);
                                    }
                                }
                                if TRACE_AT_FIRST_MISS.load(core::sync::atomic::Ordering::Relaxed) && STREAM_EV_N.load(core::sync::atomic::Ordering::Relaxed) > 600_000 {
                                    STREAM_EV_FROZEN.store(true, core::sync::atomic::Ordering::Relaxed);
                                }
                                // bench: how long ago the missed block reached the audio task
                                let age = dwt().wrapping_sub(ARRIVAL_CYC[period as usize % 64].load(core::sync::atomic::Ordering::Relaxed));
                                let k = MISS_AGE_N.fetch_add(1, core::sync::atomic::Ordering::Relaxed) as usize % 4;
                                MISS_AGE[k].store(((period % 3000) << 20) | age.min(0xF_FFFF) , core::sync::atomic::Ordering::Relaxed);
                            }
                            note_miss_burst(period);
                            let k = DAC_SIDE_MISS_N.fetch_add(1, core::sync::atomic::Ordering::Relaxed) as usize % 4;
                            DAC_SIDE_MISS_LAST[k][0].store(period, core::sync::atomic::Ordering::Relaxed);
                            DAC_SIDE_MISS_LAST[k][1].store(head, core::sync::atomic::Ordering::Relaxed);
                            DAC_SIDE_MISS_LAST[k][2].store(len, core::sync::atomic::Ordering::Relaxed);
                            DAC_SIDE_MISS_LAST[k][3].store(newest, core::sync::atomic::Ordering::Relaxed);
                            true
                        }
                    };
                    if PLC_MODE.load(core::sync::atomic::Ordering::Relaxed) != 0 {
                        if lost {
                            self.plc.conceal(&mut out);
                        } else {
                            self.plc.play(&mut out);
                        }
                    }
                    self.last_lost = lost;
                    decoded = !lost;
                    break;
                }
            }
        }
        link.plc_idle.store(self.plc.idle(), core::sync::atomic::Ordering::Relaxed);
        self.post(&mut out, 0, GROUPS_PER_BLOCK, link, decoded);
        if STEP_PROBE_ON.load(core::sync::atomic::Ordering::Relaxed) {
            step_check(&self.last_out, &out, 0, self.last_lost);
            self.last_out = out;
        }
        let r = osrf_phy_api::timed(sink.write_block(&out), &STEP_SEND_CYCLES, &STEP_SEND_POLLS).await;
        link.blocks.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        if r.is_err() {
            link.sink_errors.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        r
    }
}

impl Default for DacSide {
    fn default() -> Self {
        Self::new()
    }
}

/// A sink that takes blocks and drops them: the audio task's sink when the
/// real one belongs to the sink side's own task.
pub struct NullSink;
impl AudioSink for NullSink {
    type Error = core::convert::Infallible;
    async fn write_block(&mut self, _block: &MixBlock) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// D49 S3: the rack's steps sending each block a group at a time put on the air exactly what
/// its whole-block steps do (standard mode, two stereo mixes, in-band control, a stream PHY).
#[cfg(test)]
mod streamed_tx {
    extern crate std;
    use super::*;
    use osrf_audio::DUAL_STEREO;
    use osrf_codec::fx::SubbandAdpcmFx;
    use osrf_codec::GROUP;
    use osrf_crypto::stream::StreamKind;
    use osrf_link_mode::{Codec, Width, STANDARD};
    use osrf_phy_api::block_on;
    use osrf_stream::phy::{BitPort, StreamPhy, DUAL_RAW};
    use std::vec::Vec;

    struct Words(Vec<u32>);
    impl BitPort for Words {
        type Error = ();
        async fn write(&mut self, words: &[u32]) -> Result<(), ()> {
            self.0.extend_from_slice(words);
            Ok(())
        }
        async fn read(&mut self, _words: &mut [u32]) -> Result<usize, ()> {
            Ok(0)
        }
    }
    /// Two moving tones, the same sequence for every feed made.
    struct Tones(u32);
    impl osrf_audio::io::MixFeed for Tones {
        type Error = ();
        async fn read_mixes(&mut self, out: &mut [MixBlock]) -> Result<(), ()> {
            for (i, m) in out.iter_mut().enumerate() {
                for g in 0..GROUPS_PER_BLOCK {
                    for k in 0..GROUP {
                        let n = (self.0 as usize * GROUPS_PER_BLOCK + g) * GROUP + k;
                        let v = (((n as f32) * (0.031 + 0.017 * i as f32)).sin() * 3_000_000.0) as i32;
                        m.left[g][k] = v;
                        m.right[g][k] = v / 2 + (n as i32 % 97) * 1000;
                    }
                }
            }
            self.0 += 1;
            Ok(())
        }
    }

    #[test]
    fn streamed_steps_send_the_same_bits_as_whole_steps() {
        let Codec::Subband(sb) = STANDARD.codec(Width::Stereo) else { panic!() };
        let plan = BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap();
        let key = [5u8; osrf_crypto::KEY_LEN];
        let run = |streamed: bool| -> Vec<u32> {
            let mut phy = StreamPhy::new(Words(Vec::new()), &DUAL_RAW);
            let layout = frame_layout(&plan, &phy);
            let mut pump = TxPump::new(plan, &key, 3, layout, &["A", "B"], StreamKind::ChaCha20Poly1305);
            pump.set_gapless(true);
            assert!(pump.set_in_band_control(phy.max_frame_len(0)));
            let (mut e0, mut e1) = (SubbandAdpcmFx::new(*sb), SubbandAdpcmFx::new(*sb));
            let mut feed = Tones(0);
            for _ in 0..3000 {
                let mut encs: [&mut dyn Encoder; 2] = [&mut e0, &mut e1];
                if streamed {
                    block_on(pump.step_streamed(&mut phy, &mut feed, &mut encs, None)).unwrap();
                } else {
                    block_on(pump.step_timed(&mut phy, &mut feed, &mut encs, None)).unwrap();
                }
            }
            core::mem::take(&mut phy.port().0)
        };
        let s0 = RACK_STREAMED_BLOCKS.load(core::sync::atomic::Ordering::Relaxed);
        let (whole, parts) = (run(false), run(true));
        let streamed = RACK_STREAMED_BLOCKS.load(core::sync::atomic::Ordering::Relaxed) - s0;
        assert!(streamed > 2900, "only {streamed} blocks went a group at a time");
        assert!(whole.len() > 30_000);
        assert_eq!(whole.len(), parts.len());
        let first = whole.iter().zip(parts.iter()).position(|(a, b)| a != b);
        assert_eq!(first, None, "the streamed steps' words differ from word {first:?}");
    }
}

#[cfg(test)]
mod sim_pack;

#[cfg(test)]
mod sim_switch;

#[cfg(test)]
mod sim_labels;

#[cfg(test)]
mod sim_follow;

#[cfg(test)]
mod sim_quad;

#[cfg(test)]
mod sim_pcm;

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    /// A push wakes the sink side only while it waits for one (`DacLink::pushed_after`, a block
    /// taken in part).  Until 2026-10-18 the waker stayed registered after the first such wait
    /// and every later push woke the sink side's task for nothing (the Teensy pack's DAC side
    /// 22 -> 29 per mille from its first part take on, bench 2026-10-17).
    #[test]
    fn push_wakes_the_sink_side_only_while_it_waits() {
        use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
        use core::future::Future;
        use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
        static WAKES: AtomicU32 = AtomicU32::new(0);
        fn clone(p: *const ()) -> RawWaker {
            RawWaker::new(p, &VTABLE)
        }
        fn wake(_: *const ()) {
            WAKES.fetch_add(1, Relaxed);
        }
        fn drop(_: *const ()) {}
        static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, wake, wake, drop);
        // SAFETY: the vtable's functions ignore the pointer
        let waker = unsafe { Waker::from_raw(RawWaker::new(core::ptr::null(), &VTABLE)) };
        let mut cx = Context::from_waker(&waker);
        let link = DacLink::new();
        let block = MixBlock::SILENCE;
        for round in 0..3 {
            let seen = link.pushes.load(Relaxed);
            let mut wait = core::pin::pin!(link.pushed_after(seen));
            assert!(wait.as_mut().poll(&mut cx).is_pending());
            let before = WAKES.load(Relaxed);
            link.push_groups(100 + round, false, 0, 1, &block);
            assert_eq!(WAKES.load(Relaxed), before + 1, "round {round}: the waiting sink side woken");
            assert_eq!(wait.as_mut().poll(&mut cx), Poll::Ready(()));
            // the wait is over: pushes no longer wake it
            for g in 1..GROUPS_PER_BLOCK {
                link.push_groups(100 + round, false, g, g + 1, &block);
            }
            link.push_groups(200 + round, false, 0, GROUPS_PER_BLOCK, &block);
            assert_eq!(WAKES.load(Relaxed), before + 1, "round {round}: pushes after the wait woke the sink side");
        }
        // a push before the wait's first look: ready at once, no wake needed
        let seen = link.pushes.load(Relaxed);
        link.push_groups(300, false, 0, 1, &block);
        let mut wait = core::pin::pin!(link.pushed_after(seen));
        assert_eq!(wait.as_mut().poll(&mut cx), Poll::Ready(()));
    }

    /// The DAC trim from a start-up's slack (the bench starts ~600-770 us of slack over a
    /// 150 us target, 2026-10-02): the take moves earlier by the written ppm a second (plus
    /// the crystals' difference), each look sees the slack less up to 60 us of jitter, and
    /// the PLL takes at most one write a second, as on the pack.  The lowest slack after the
    /// approach is how far it overshoots; the pack's misses start below ~0.
    fn trim_startup(start_us: f32, crystal_ppm: f32, print: bool) -> (f32, f32) {
        trim_run(start_us, crystal_ppm, None, print)
    }
    /// As `trim_startup`, with a resync at look `resync_at` (and misses for the 20 looks
    /// before it, an upset).
    fn trim_run(start_us: f32, crystal_ppm: f32, resync_at: Option<usize>, print: bool) -> (f32, f32) {
        trim_run_at(150, start_us, crystal_ppm, resync_at, print)
    }
    fn trim_run_at(target: i32, start_us: f32, crystal_ppm: f32, resync_at: Option<usize>, print: bool) -> (f32, f32) {
        trim_run_to(target, start_us, crystal_ppm, resync_at, None, None, print).0
    }
    /// As `trim_run_at`, the resync landing the slack at `resync_to` (a rack that restarted
    /// at another phase of the pack's DAC); also returns the lowest slack from 6 s after the
    /// resync.  The slack "at 200 s" is its mean over the last 10 s (20 looks): on the PLL's
    /// 31 ppm grid, one write a second, it dithers ~12 us (sd) about where the trim holds it,
    /// and one instant was a draw from that (43 us under the setpoint at one start, 2026-10-14).
    fn trim_run_to(target: i32, start_us: f32, crystal_ppm: f32, resync_at: Option<usize>, resync_to: Option<f32>, setpoint: Option<i32>, print: bool) -> ((f32, f32), f32) {
        let mut t = DacTrim::new(target);
        t.set_air_setpoint(setpoint);
        let mut first_heard: Option<f32> = None;
        let mut low_after = f32::MAX;
        // the output held at the start and after a resync until the trim has stepped, as on
        // the pack (steps are taken only unheard)
        let mut held = true;
        let mut air_after: Vec<f32> = Vec::new();
        let mut released_air: Option<f32> = None;
        let mut ref_at_resync: Option<f32> = None;
        let mut slack = start_us;
        let mut written = 0i32;
        let mut last_write = -10.0f32;
        let mut seed = 1u32;
        let mut low = f32::MAX;
        let mut end = 0.0;
        let mut high = slack;
        for k in 0..400 {
            let now = k as f32 * DacTrim::DT;
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let jitter = (seed >> 16) as f32 / 65536.0 * 60.0;
            // the start's own miss first, as on the pack; an upset's misses before a resync
            let upset = resync_at.is_some_and(|r| k + 20 >= r && k < r);
            let sample = if k == 0 || upset { -333 } else { (slack - jitter) as i32 };
            let resyncs = resync_at.map_or(0, |r| (k >= r) as u32);
            if resync_at == Some(k) {
                if let Some(v) = resync_to {
                    slack = v;
                }
                held = true;
            }
            t.set_audible(!held);
            // the look's mean: the slack less its mean jitter, a few us of noise
            t.set_air_to_take((k > 0 && !upset).then(|| (slack + 250.0 + jitter / 10.0) as i32));
            let (worst, demand) = t.look(Some(sample), 0, resyncs, written as f32);
            if held && t.settled() && !t.stepping() {
                held = false;
                if first_heard.is_none() {
                    first_heard = Some(slack + 250.0);
                }
                if resync_at.is_some_and(|r| k > r) {
                    released_air = Some(slack + 250.0);
                }
            }
            if resync_at == Some(k + 1) {
                ref_at_resync = t.air_ref();
            }
            if let Some((_, ppm)) = demand {
                if ppm != written && now - last_write >= 1.0 {
                    written = ppm;
                    last_write = now;
                }
            }
            slack -= (written as f32 + crystal_ppm) * DacTrim::DT;
            // the start step's frames come out of the next blocks at once (well within a look)
            slack -= t.take_drop_frames() as f32 * 1e6 / 48_000.0;
            // and an inserted block takes every later period a block later
            slack += t.take_insert_blocks() as f32 * DacTrim::BLOCK_US;
            if resync_at.is_some_and(|r| k >= r + 12) {
                low_after = low_after.min(slack);
            }
            // the air-to-take time just before the resync and 10 s after it
            if resync_at.is_some_and(|r| k + 1 == r || k == r + 20) {
                air_after.push(slack + 250.0);
            }
            high = high.max(slack);
            if now > 6.0 {
                low = low.min(slack);
            }
            if k >= 380 {
                end += slack / 20.0;
            }
            if print && k % 10 == 0 {
                std::println!("t {now:5.1} s: slack {slack:6.0} us, worst {worst:?}, written {written:+} ppm");
            }
        }
        // (with a setpoint the start inserts to reach it: moving later is then the point)
        if resync_at.is_none() && start_us >= target as f32 && setpoint.is_none() {
            assert!(high < start_us + 60.0, "the trim moved the DAC later at the start: slack {high:.0} us from {start_us:.0}");
        }
        AIR_AT_10S.with(|a| *a.borrow_mut() = (ref_at_resync.unwrap_or(f32::NAN), released_air.unwrap_or(f32::NAN)));
        FIRST_HEARD.with(|a| *a.borrow_mut() = first_heard.unwrap_or(f32::NAN));
        let _ = air_after;
        ((low, end), low_after)
    }
    /// Review (2026-10-15): the start's steps end on an in-tolerance round only once a fit has
    /// confirmed the clocks' difference (`offset_checked`); before that the round is measured
    /// again with `air_rounds` put back, so `AIR_ROUNDS` never bounds it.  With the look-to-look
    /// air-to-take mean moving more than `FIT_STEP_US` (here +-28 us about the setpoint, every
    /// round's mean on it) the fit restarts every look, never reaches `FIT_FAST_MIN`, and the
    /// steps never end: `stepping()` stays true (the profiles then let the output go at 40 looks
    /// with the steps still "running", and the air-to-take loop never engages).
    #[test]
    fn review_start_steps_end_without_a_fit() {
        let mut t = DacTrim::new(150);
        t.set_air_setpoint(Some(315));
        for k in 0..400 {
            t.set_audible(false);
            t.set_air_to_take(Some(if k % 2 == 0 { 315 + 28 } else { 315 - 28 }));
            t.look(Some(200), 0, 0, 0.0);
            t.take_drop_frames();
            t.take_insert_blocks();
        }
        assert!(!t.stepping(), "start steps still running after 200 s (offset {:?})", t.bench_state().0);
    }

    std::thread_local! {
        /// The last run's air-to-take reference at its resync, and the air-to-take time (the
        /// look's mean, without its jitter) when the output was let go after it.
        static AIR_AT_10S: core::cell::RefCell<(f32, f32)> = const { core::cell::RefCell::new((f32::NAN, f32::NAN)) };
        /// The last run's air-to-take time when its output was first let go (the start).
        static FIRST_HEARD: core::cell::RefCell<f32> = const { core::cell::RefCell::new(f32::NAN) };
    }

    #[test]
    fn dac_trim_settles_without_overshoot() {
        for (start, xtal) in [(700.0, 0.0), (770.0, 3.0), (600.0, -3.0), (150.0, 3.0), (1300.0, 3.0), (1300.0, -3.0)] {
            let (low, end) = trim_startup(start, xtal, std::env::var("TRIM_PRINT").is_ok());
            std::println!("start {start} us, crystals {xtal:+} ppm: lowest {low:.0} us after 6 s, {end:.0} us at 200 s");
            assert!(low > 0.0, "the trim overshot into misses from {start} us: lowest {low:.0} us");
        }
        // the bench's start at a 250 us target (2026-10-02): from ~1.1 ms the slack fell to
        // 21 us on the way in, groups went out late and it was heard as scratching
        for (start, xtal) in [(1100.0, 3.0), (1100.0, -3.0), (1100.0, 0.0), (1100.0, 10.0), (1100.0, -10.0), (1100.0, 20.0), (1100.0, -20.0)] {
            let (low, end) = trim_run_at(250, start, xtal, None, std::env::var("TRIM_PRINT").is_ok());
            std::println!("target 250, start {start} us, crystals {xtal:+} ppm: lowest {low:.0} us after 6 s, {end:.0} us at 200 s");
            assert!(low > 125.0, "the trim overshot from {start} us to {low:.0} us at a 250 us target");
        }
        // an upset and a resync at 60 s: the trim must come back to its target, not stay
        // blind with what it wrote during the upset (bench, 2026-10-02)
        let (low, end) = trim_run(400.0, 3.0, Some(120), std::env::var("TRIM_PRINT").is_ok());
        std::println!("resync at 60 s: lowest {low:.0} us, {end:.0} us at 200 s");
        assert!((50.0..400.0).contains(&end), "after a resync the slack ended at {end:.0} us");
    }

    /// A resync wherever the new arrivals land in the DAC's block (a rack power cycle left the
    /// pack 50-80 us of slack at a 150 us target for minutes, bench 2026-10-03): the start
    /// steps, an insert when under the target, put the slack back where a start does.
    #[test]
    fn dac_trim_resync_lands_at_the_target() {
        let print = std::env::var("TRIM_PRINT").is_ok();
        for xtal in [-3.0, 3.0] {
            for to in [-300.0, -200.0, 0.0, 40.0, 80.0, 140.0, 220.0, 400.0, 600.0] {
                let ((_, end), low_after) = trim_run_to(150, 700.0, xtal, Some(120), Some(to), None, print);
                let (reference, air) = AIR_AT_10S.with(|a| *a.borrow());
                std::println!("resync to {to} us, crystals {xtal:+} ppm: air to take {air:.0} us when heard again (reference {reference:.0}), lowest slack {low_after:.0} us from 6 s after, {end:.0} us at 200 s");
                assert!(low_after > 100.0, "after a resync to {to} us the slack fell to {low_after:.0} us");
                assert!((air - reference).abs() <= 40.0, "after a resync to {to} us the output came back at {air:.0} us air to take, the reference {reference:.0}");
            }
        }
    }
    /// A configured air-to-take setpoint: every start and every resync, wherever it lands,
    /// comes back to it (the latency the same at every boot, bench 2026-10-03).
    #[test]
    fn dac_trim_configured_setpoint_is_deterministic() {
        let print = std::env::var("TRIM_PRINT").is_ok();
        let set = 430; // sim units: the slack + 250, so ~180 us of slack
        for xtal in [-3.0, 0.0, 3.0] {
            for start in [150.0, 400.0, 700.0, 1300.0] {
                let ((low, end), _) = trim_run_to(150, start, xtal, None, None, Some(set), print);
                let first = FIRST_HEARD.with(|a| *a.borrow());
                std::println!("start {start} us, crystals {xtal:+}: air to take {first:.0} us when first heard, {:.0} at 200 s (set {set}), lowest slack {low:.0}", end + 250.0);
                assert!((first - set as f32).abs() <= 35.0, "a start from {start} us was first heard at {first:.0} us, the setpoint {set}");
                assert!((end + 250.0 - set as f32).abs() <= 35.0, "a start from {start} us ended at {:.0} us, the setpoint {set}", end + 250.0);
                assert!(low > 100.0, "a start from {start} us fell to {low:.0} us of slack");
            }
            for to in [-300.0, 0.0, 100.0, 300.0, 600.0] {
                let ((_, end), low_after) = trim_run_to(150, 700.0, xtal, Some(120), Some(to), Some(set), print);
                let (_, air) = AIR_AT_10S.with(|a| *a.borrow());
                std::println!("resync to {to} us, crystals {xtal:+}: air to take {air:.0} us when heard again, {:.0} at 200 s, lowest slack {low_after:.0}", end + 250.0);
                assert!((air - set as f32).abs() <= 35.0, "a resync to {to} us came back at {air:.0} us, the setpoint {set}");
                assert!(low_after > 100.0);
            }
        }
    }
    use embassy_sync::blocking_mutex::raw::NoopRawMutex;
    use osrf_audio::input::{default_routes, Router, Stereo};
    use osrf_audio::io::AudioSource;
    use osrf_audio::{GROUPS_PER_BLOCK, SINGLE_MONO};
    use osrf_codec::sbadpcm::SubbandAdpcm;
    use osrf_codec::{Group, GROUP};
    use osrf_link_mode::{Codec, Width, STANDARD};
    use osrf_phy_api::block_on;
    use osrf_phy_api::sim::{shapes, Air, Impairments};
    use std::vec::Vec;

    struct Tone {
        n: usize,
        pub sent: Vec<i32>,
    }
    impl AudioSource for Tone {
        type Error = ();
        async fn read_block(&mut self, out: &mut MixBlock) -> Result<(), ()> {
            for g in 0..GROUPS_PER_BLOCK {
                for i in 0..GROUP {
                    let t = self.n as f32;
                    let v = ((t * 0.0577).sin() * 0.6 + (t * 0.211).sin() * 0.3) * 4_000_000.0;
                    out.left[g][i] = v as i32;
                    out.right[g][i] = v as i32;
                    self.sent.push(v as i32);
                    self.n += 1;
                }
            }
            Ok(())
        }
    }
    struct Capture(Vec<i32>);
    impl AudioSink for Capture {
        type Error = ();
        async fn write_block(&mut self, b: &MixBlock) -> Result<(), ()> {
            for g in 0..GROUPS_PER_BLOCK {
                self.0.extend_from_slice(&b.left[g]);
            }
            Ok(())
        }
    }

    fn subband(c: Codec) -> SubbandAdpcm {
        match c {
            Codec::Subband(cfg) => SubbandAdpcm::new(*cfg),
            _ => unreachable!(),
        }
    }

    fn snr(refs: &[i32], outs: &[i32], lag: usize) -> f64 {
        let n = refs.len().min(outs.len().saturating_sub(lag));
        let (mut s, mut e) = (0f64, 0f64);
        for i in 0..n {
            let (x, y) = (refs[i] as f64, outs[i + lag] as f64);
            s += x * x;
            e += (x - y) * (x - y);
        }
        10.0 * (s / e.max(1e-9)).log10()
    }

    /// Mono over the packet-radio shape (the SX1262 bring-up link) with
    /// two diversity branches: the pack must play the tone.  Returns
    /// (best SNR, lag, concealed blocks, playout skips).
    fn packet_link(imp: Impairments) -> (f64, usize, u32, u32) {
        let air = Air::new(shapes::PACKET);
        let mut phy_tx = air.transmitter();
        let mut br0 = air.receiver(imp, 1);
        let mut br1 = air.receiver(imp, 2);
        let plan = BlockPlan::new(&STANDARD, &SINGLE_MONO).unwrap();
        let layout = frame_layout(&plan, &phy_tx);
        // 11 bytes (5 a packet) until every bit went under the codeword
        // (`docs/link/detect_all.md`): BCH(m 8, t 7) + 8 over 80 data bits since, 144 bits.  The
        // SX1262 carries no audio (MIDI only), so the packet count constrains no code choice.
        assert_eq!(plan.bytes(), 18);
        assert_eq!(
            layout.blocks_per_frame, 3,
            "64-byte packets carry 3 mono blocks"
        );
        let mut enc = subband(STANDARD.codec(Width::Mono));
        let mut dec = subband(STANDARD.codec(Width::Mono));
        let delay = enc.algorithmic_delay() as usize;
        let system_key = [0x42u8; KEY_LEN];
        let mut tx = TxPump::new(plan, &system_key, 0x1234_5678, layout, &["Guitar"], StreamKind::Sha256);
        let chan: BlockChannel<NoopRawMutex> = Channel::new();
        let mut r0 = RxRadio::new(layout, 0, chan.sender());
        let mut r1 = RxRadio::new(layout, 1, chan.sender());
        // The pack holds three keys; the rack's is the middle one.
        struct Store([[u8; KEY_LEN]; 3]);
        impl KeyLookup for Store {
            fn key_for(&self, fp: u32) -> Option<[u8; KEY_LEN]> {
                self.0
                    .iter()
                    .copied()
                    .find(|k| osrf_crypto::stream::key_fingerprint(k) == fp)
            }
        }
        let store = Store([[1u8; KEY_LEN], system_key, [3u8; KEY_LEN]]);
        let mut events = Vec::new();
        let mut audio = RxAudio::new(
            plan,
            0,
            Listen::Stereo,
            2 * layout.blocks_per_frame as u32,
            chan.receiver(),
        );
        let mut feed = Router::new(
            Stereo(Tone {
                n: 0,
                sent: Vec::new(),
            }),
            default_routes(&SINGLE_MONO, 2),
        );
        let mut cap = Capture(Vec::new());
        // Long enough for the three mono label chunks (periods 1500, 11500, 21500).
        let blocks = 22_000;
        for _ in 0..blocks {
            {
                let mut encs: [&mut dyn Encoder; 1] = [&mut enc];
                block_on(tx.step(&mut phy_tx, &mut feed, &mut encs)).unwrap();
            }
            // Each branch drains whatever the air has for it, then ticks.
            for (r, br) in [(&mut r0, &mut br0), (&mut r1, &mut br1)] {
                loop {
                    match block_on(r.step(br)) {
                        Ok(()) => {}
                        Err(PhyError::Timeout) => break,
                        Err(e) => panic!("{e:?}"),
                    }
                }
                br.tick();
            }
            if let Some(ev) =
                block_on(audio.step(&mut cap, &mut dec as &mut dyn Decoder, &store)).unwrap()
            {
                events.push(ev);
            }
        }
        assert_eq!(
            events.as_slice(),
            &[
                ControlEvent::Keyed {
                    fingerprint: osrf_crypto::stream::key_fingerprint(&system_key),
                    salt: 0x1234_5678,
                    kind: StreamKind::Sha256,
                },
                ControlEvent::Labels
            ]
        );
        assert_eq!(
            audio.label(),
            "Guitar",
            "labels block from period 1500 decoded"
        );
        // the control schedule's periods in the run, for the plan's block size: eight beacons of
        // two chunks each and three mono label chunks at 11 bytes (19), until every bit went
        // under the codeword (`docs/link/detect_all.md`); 18 bytes since
        assert_eq!(osrf_audio::control::Control::new(11).count_up_to(blocks as u32), 8 * 2 + 3);
        assert_eq!(
            audio.receiver().stats.control,
            osrf_audio::control::Control::new(plan.bytes()).count_up_to(blocks as u32),
            "the beacon and mono label chunks in 22 000 blocks"
        );
        assert_eq!(tx.stats.frames, (blocks / 3) as u32);
        assert!(r0.stats.frames > 1000 && r1.stats.frames > 1000);
        assert_eq!(
            r0.stats.dropped + r1.stats.dropped,
            0,
            "channel never overflowed"
        );
        let st = audio.stats;
        // The beacon is the first block, so the pack is keyed before any
        // audio; re-keying re-arms once.  Nothing else may be gated.
        assert!(st.gated <= 1, "{st:?}");
        assert!(st.decoded + st.concealed > 21_900, "{st:?}");
        // The pack plays a fixed lead behind the rack (playout depth minus
        // the first frame's head start, plus the codec delay); find it.
        // Skip the first frame (keying, re-arm).
        let from = 16 * 16;
        let (mut best, mut best_lag) = (f64::MIN, 0);
        let tone = &feed.source().0;
        for lag in 0..600 {
            let v = snr(&tone.sent[from..tone.sent.len() - 600], &cap.0[from..], lag);
            if v > best {
                best = v;
                best_lag = lag;
            }
        }
        assert!(
            best_lag >= delay
                && best_lag
                    <= delay + 16 * (audio.playout().depth() as usize + st.waiting as usize),
            "lag {best_lag}"
        );
        (best, best_lag, st.concealed, audio.playout().skips)
    }

    #[test]
    fn mono_over_packet_phy_clean() {
        let (snr, lag, concealed, skips) = packet_link(Impairments::CLEAN);
        assert_eq!(
            (concealed, skips),
            (0, 0),
            "control periods are not concealment"
        );
        // 30 dB until 2026-10-01: the 14-byte beacon takes two control periods a second on
        // this link's 11-byte mono blocks, twice the audio left out per second (29.2 dB).
        // 24.9 dB since 2026-10-11: those periods are muted (the shipping PLC style), not
        // filled by repetition, and the mute's slide runs on under the ramp-in (no step, a
        // little more error than stepping to zero).  Only this legacy packet carrier has control
        // periods; the gapless carrier that ships carries control in band.
        assert!(snr > 24.4, "SNR {snr:.1} dB at lag {lag}");
    }

    #[test]
    fn mono_over_packet_phy_with_diversity_and_fades() {
        // 1 ms fades starting at 2 % of packets on each branch independently.
        let (snr, _, concealed, skips) = packet_link(Impairments {
            loss: 0.02,
            burst: 3,
            ..Impairments::CLEAN
        });
        assert!(concealed > 0 && concealed < 200, "concealed {concealed}");
        assert_eq!(skips, 0);
        assert!(snr > 15.0, "SNR {snr:.1} dB with {concealed} concealed");
    }

    /// Mono over the stream shape: one block per slot, depth 1.
    #[test]
    fn mono_over_stream_phy() {
        let air = Air::new(shapes::STREAM_1);
        let mut phy_tx = air.transmitter();
        let mut br = air.receiver(Impairments::CLEAN, 3);
        let plan = BlockPlan::new(&STANDARD, &SINGLE_MONO).unwrap();
        let layout = frame_layout(&plan, &phy_tx);
        assert_eq!(layout.blocks_per_frame, 1);
        assert!(layout.frame_bytes() <= 39);
        let mut enc = subband(STANDARD.codec(Width::Mono));
        let mut dec = subband(STANDARD.codec(Width::Mono));
        let system_key = [7u8; KEY_LEN];
        let mut tx = TxPump::new(plan, &system_key, 9, layout, &["Mono"], StreamKind::Aes128);
        let chan: BlockChannel<NoopRawMutex> = Channel::new();
        let mut r0 = RxRadio::new(layout, 0, chan.sender());
        let mut audio = RxAudio::new(plan, 0, Listen::Stereo, 1, chan.receiver());
        let keys = OneKey(system_key);
        let mut feed = Router::new(
            Stereo(Tone {
                n: 0,
                sent: Vec::new(),
            }),
            default_routes(&SINGLE_MONO, 2),
        );
        let mut cap = Capture(Vec::new());
        for _ in 0..2000 {
            let mut encs: [&mut dyn Encoder; 1] = [&mut enc];
            block_on(tx.step(&mut phy_tx, &mut feed, &mut encs)).unwrap();
            while block_on(r0.step(&mut br)).is_ok() {}
            br.tick();
            block_on(audio.step(&mut cap, &mut dec as &mut dyn Decoder, &keys)).unwrap();
        }
        assert!(audio.stats.decoded > 1990, "{:?}", audio.stats);
        assert!(audio.keyed().is_some());
        let g: Group = cap.0[cap.0.len() - GROUP..].try_into().unwrap();
        assert!(g.iter().any(|&v| v != 0));
    }

    /// The per-block counters run for the life of the link (3000 blocks a second passes
    /// `u32::MAX` in ~16.6 days) and release builds check overflow: they wrap.  Seeded at the
    /// top, a lossy run through the rack's pump, the pack's radio and its audio must not panic.
    #[test]
    fn stats_wrap_instead_of_overflowing() {
        let air = Air::new(shapes::STREAM_1);
        let mut phy_tx = air.transmitter();
        let mut br = air.receiver(Impairments { loss: 0.05, burst: 2, ..Impairments::CLEAN }, 3);
        let plan = BlockPlan::new(&STANDARD, &SINGLE_MONO).unwrap();
        let layout = frame_layout(&plan, &phy_tx);
        let mut enc = subband(STANDARD.codec(Width::Mono));
        let mut dec = subband(STANDARD.codec(Width::Mono));
        let system_key = [7u8; KEY_LEN];
        let mut tx = TxPump::new(plan, &system_key, 9, layout, &["Mono"], StreamKind::Aes128);
        let chan: BlockChannel<NoopRawMutex> = Channel::new();
        let mut r0 = RxRadio::new(layout, 0, chan.sender());
        let mut audio = RxAudio::new(plan, 0, Listen::Stereo, 1, chan.receiver());
        let keys = OneKey(system_key);
        let mut feed = Router::new(Stereo(Tone { n: 0, sent: Vec::new() }), default_routes(&SINGLE_MONO, 2));
        let mut cap = Capture(Vec::new());
        const M: u32 = u32::MAX;
        let t = &mut tx.stats;
        (t.blocks, t.frames, t.tx_errors, t.source_errors, t.skipped) = (M, M, M, M, M);
        let r = &mut r0.stats;
        (r.frames, r.blocks, r.crc_fail, r.rx_errors, r.dropped, r.dropped_far, r.resynced) = (M, M, M, M, M, M, M);
        let a = &mut audio.stats;
        (a.replans, a.mix_follows, a.other_transmitter, a.beacons, a.beacons_by) = (M, M, M, M, [M; 2]);
        (a.ctl_disagree, a.reconfirms, a.blocks, a.decoded, a.concealed) = (M, M, M, M, M);
        (a.gated, a.sink_errors, a.waiting, a.ties_streaming, a.ties_unstreamed) = (M, M, M, [M; 2], [M; 2]);
        for _ in 0..2000 {
            let mut encs: [&mut dyn Encoder; 1] = [&mut enc];
            block_on(tx.step(&mut phy_tx, &mut feed, &mut encs)).unwrap();
            while block_on(r0.step(&mut br)).is_ok() {}
            br.tick();
            block_on(audio.step(&mut cap, &mut dec as &mut dyn Decoder, &keys)).unwrap();
        }
        // the counters that moved went through zero
        assert!(tx.stats.blocks < 2000 && tx.stats.frames < 2000, "{:?}", tx.stats);
        assert!(r0.stats.frames < 2000 && r0.stats.blocks < 2000, "{:?}", r0.stats);
        let a = audio.stats;
        assert!(a.blocks < 2000 && a.decoded < 2000 && a.decoded > 1000 && a.concealed < 2000, "{a:?}");
        assert!(audio.keyed().is_some());
    }

    /// The pack's DAC on its own crystal: the air delivers `ratio` blocks
    /// per DAC block.  Without the matcher the playout skips every few
    /// seconds; with it the lead holds, nothing is concealed after the
    /// start, and the tracked offset is the crystal offset.
    fn stream_with_sink_offset(ratio: f64, blocks: usize, matched: bool) -> (AudioStats, u32, i32) {
        let air = Air::new(shapes::STREAM_1);
        let mut phy_tx = air.transmitter();
        let mut br = air.receiver(Impairments::CLEAN, 3);
        let plan = BlockPlan::new(&STANDARD, &SINGLE_MONO).unwrap();
        let layout = frame_layout(&plan, &phy_tx);
        let mut enc = subband(STANDARD.codec(Width::Mono));
        let mut dec = subband(STANDARD.codec(Width::Mono));
        let system_key = [7u8; KEY_LEN];
        let mut tx = TxPump::new(plan, &system_key, 9, layout, &["Mono"], StreamKind::Aes128);
        tx.set_gapless(matched);
        let chan: BlockChannel<NoopRawMutex> = Channel::new();
        let mut r0 = RxRadio::new(layout, 0, chan.sender());
        let mut audio = RxAudio::new(plan, 0, Listen::Stereo, 2, chan.receiver());
        if matched {
            audio = audio.with_rate_matching();
        }
        let keys = OneKey(system_key);
        let mut feed = Router::new(
            Stereo(Tone {
                n: 0,
                sent: Vec::new(),
            }),
            default_routes(&SINGLE_MONO, 2),
        );
        let mut cap = Capture(Vec::new());
        let mut due = 2.0f64;
        let mut sent = 0u64;
        for _ in 0..blocks {
            due += ratio;
            while (sent as f64) < due {
                let mut encs: [&mut dyn Encoder; 1] = [&mut enc];
                block_on(tx.step(&mut phy_tx, &mut feed, &mut encs)).unwrap();
                while block_on(r0.step(&mut br)).is_ok() {}
                br.tick();
                sent += 1;
            }
            block_on(audio.step(&mut cap, &mut dec as &mut dyn Decoder, &keys)).unwrap();
        }
        let ppm = audio.matcher().map(|m| m.ratio_ppm()).unwrap_or(0);
        (audio.stats, audio.playout().skips, ppm)
    }

    /// The pack was built for one mono mix; the rack runs four.  The
    /// beacon says so, the pack rebuilds for the rack's plan and decodes
    /// mix 1 from then on.
    #[test]
    fn pack_rebuilds_for_the_racks_plan() {
        use osrf_audio::QUAD_MONO;
        let air = Air::new(shapes::STREAM_1);
        let mut phy_tx = air.transmitter();
        let mut br = air.receiver(Impairments::CLEAN, 3);
        let rack_plan = BlockPlan::new(&STANDARD, &QUAD_MONO).unwrap();
        let pack_plan = BlockPlan::new(&STANDARD, &SINGLE_MONO).unwrap();
        assert_ne!(rack_plan.bytes(), pack_plan.bytes());
        let layout = frame_layout(&rack_plan, &phy_tx);
        let mut encs_store: Vec<SubbandAdpcm> = (0..4)
            .map(|_| subband(STANDARD.codec(Width::Mono)))
            .collect();
        let mut dec = subband(STANDARD.codec(Width::Mono));
        let system_key = [7u8; KEY_LEN];
        let mut tx = TxPump::new(rack_plan, &system_key, 9, layout, &["A", "B", "C", "D"], StreamKind::ChaCha20Poly1305);
        let chan: BlockChannel<NoopRawMutex> = Channel::new();
        let mut r0 = RxRadio::new(frame_layout(&pack_plan, &phy_tx), 0, chan.sender());
        let mut audio = RxAudio::new(pack_plan, 1, Listen::Stereo, 1, chan.receiver());
        let keys = OneKey(system_key);
        // Four distinct mono inputs: mix i carries constant i + 1.
        struct Four;
        impl osrf_audio::io::MixFeed for Four {
            type Error = ();
            async fn read_mixes(&mut self, out: &mut [MixBlock]) -> Result<(), ()> {
                for (i, m) in out.iter_mut().enumerate() {
                    let v = 100_000 * (i as i32 + 1);
                    *m = MixBlock {
                        left: [[v; GROUP]; GROUPS_PER_BLOCK],
                        right: [[v; GROUP]; GROUPS_PER_BLOCK],
                    };
                }
                Ok(())
            }
        }
        let mut feed = Four;
        let mut cap = Capture(Vec::new());
        let mut replanned = false;
        for _ in 0..6000 {
            let mut encs: [&mut dyn Encoder; 4] = {
                let [a, b, c, d] = encs_store.as_mut_slice() else {
                    unreachable!()
                };
                [a, b, c, d]
            };
            block_on(tx.step(&mut phy_tx, &mut feed, &mut encs)).unwrap();
            while block_on(r0.step(&mut br)).is_ok() {}
            br.tick();
            let ev = block_on(audio.step(&mut cap, &mut dec as &mut dyn Decoder, &keys)).unwrap();
            if let Some(ControlEvent::PlanChanged { profile, generation }) = ev {
                let p = osrf_link_mode::profiles::by_id(profile).unwrap();
                assert_eq!(p.mode.name, STANDARD.name);
                assert_eq!(p.layout, &QUAD_MONO[..]);
                assert_eq!(generation, 0);
                audio.replan(plan_for(profile, generation).unwrap());
                dec = subband(STANDARD.codec(Width::Mono));
                replanned = true;
            }
        }
        assert!(replanned, "{:?}", audio.stats);
        assert_eq!(audio.stats.replans, 1);
        assert_eq!(audio.plan().n_mixes, 4);
        assert!(audio.stats.decoded > 4000, "{:?}", audio.stats);
        // Mix 1's constant, decoded: within the codec's error of 200 000.
        let tail = &cap.0[cap.0.len() - 4 * GROUP..];
        assert!(
            tail.iter().all(|&v| (v - 200_000).abs() < 20_000),
            "{:?}",
            tail
        );
    }

    #[test]
    fn volume_law() {
        assert_eq!(volume_gain(100), 256);
        assert_eq!(volume_gain(0), 0);
        assert_eq!(
            volume_gain(50),
            64,
            "square law: half the knob is a quarter of the gain"
        );
        assert_eq!(volume_gain(200), 256, "clamped");
    }

    #[test]
    fn sink_clock_offset_skips_without_the_matcher() {
        // 1000 ppm fast air: without matching the lead grows a block every
        // 1000 blocks and the playout skips -- 30 blocks of drift, a skip once
        // the lead is past the depth by the 8-block margin floor (2026-09-28).
        let (stats, skips, _) = stream_with_sink_offset(1.001, 30_000, false);
        assert!(skips >= 3, "skips {skips} {stats:?}");
    }

    #[test]
    fn sink_clock_offset_is_absorbed_by_the_matcher() {
        for ratio in [1.001, 0.999, 1.0002] {
            let (stats, skips, ppm) = stream_with_sink_offset(ratio, 90_000, true);
            // the control periods (a beacon of two chunks in 3000, three label chunks in
            // 30 000) are not audio: the matcher sees the source that much slower
            let want = ((ratio * (1.0 - 2.0 / 3000.0 - 3.0 / 30_000.0) - 1.0) * 1e6) as i32;
            assert_eq!(skips, 0, "ratio {ratio}: {stats:?}");
            assert!(
                stats.concealed < 10,
                "ratio {ratio}: concealed {} {stats:?}",
                stats.concealed
            );
            assert!(
                (ppm - want).abs() < 60,
                "ratio {ratio}: {ppm} ppm, want {want}"
            );
        }
    }
}

#[cfg(test)]
mod replan_counter_tests {
    use super::*;
    use embassy_sync::{blocking_mutex::raw::NoopRawMutex, channel::Channel};

    #[test]
    fn authenticated_standard_replans_rebase_receiver_counter_shadows() {
        let plan = BlockPlan::new(&osrf_link_mode::STANDARD, &osrf_link_mode::DUAL_STEREO).unwrap();
        let chan: BlockChannel<NoopRawMutex> = Channel::new();
        let mut audio = RxAudio::new(plan, 0, Listen::Stereo, 1, chan.receiver());
        audio.set_in_band_control(39);
        audio.two_branches = true;
        let bytes = [0x5a; KEY_LEN];
        let keys = OneKey(bytes);
        let key = StreamKey::with_kind(StreamKind::ChaCha20Poly1305, &bytes, 7);
        for (period, generation) in [(123, 1), (124, 2), (125, 3), (126, 0)] {
            audio.rx.stats.alternates = 5;
            audio.alternates_seen = 5;
            audio.rx.stats.paired = 7;
            audio.paired_seen = 7;
            audio.rx.stats.paired_tags = 9;
            audio.paired_tags_seen = 9;
            audio.rx.stats.tie_seconds = 4;
            audio.tie_seconds_seen = 4;
            audio.rx.stats.tie_played = [3, 2];
            audio.tie_played_seen = [3, 2];
            audio.stats.ties_unstreamed = [31, 23];
            audio.stats.ties_streaming = [11, 13];
            audio.pref_branch = 1;
            audio.pref_misses = 0;
            audio.first_branch[period as usize % 16] = (period, 1);
            let beacon = Beacon::new(&bytes, 7, 0x1300, generation, StreamKind::ChaCha20Poly1305);
            let mut raw = [0; control::BEACON_LEN];
            beacon.encode(&key, period, &mut raw);
            assert!(matches!(audio.on_beacon(&raw, period, &keys),
                Some(ControlEvent::PlanChanged { profile: 0x1300, generation: g }) if g == generation));
            audio.replan(plan_for(0x1300, generation).unwrap());
            // Fail before note_branch if stale pairing shadows would cause huge loops.
            assert_eq!((audio.alternates_seen, audio.paired_seen, audio.paired_tags_seen,
                audio.tie_seconds_seen, audio.tie_played_seen), (0, 0, 0, 0, [0, 0]));
            assert_eq!(audio.pref_branch, 1);
            audio.last_lost = false;
            audio.note_branch(period);
            assert_eq!(audio.pref_branch, 1);
            assert_eq!(audio.played_branch, Some(1));
            assert_eq!(audio.stats.ties_unstreamed, [31, 23]);
            assert_eq!(audio.stats.ties_streaming, [11, 13]);
            // Exercise the normal next take (missing period is allowed) and ensure no
            // artificial huge wrapped delta is charged after the receiver replacement.
            let mut job = DecodeJob::new(Listen::Stereo);
            audio.take_into(period + 100, &mut job);
            assert_eq!(audio.stats.ties_unstreamed, [31, 23]);
            assert_eq!(audio.stats.ties_streaming, [11, 13]);
            // Fresh post-replan receiver events must still be accounted exactly once.
            audio.tie_streaming = false;
            audio.rx.stats.tie_played = [1, 1];
            audio.note_branch(period + 101);
            assert_eq!(audio.stats.ties_unstreamed, [32, 24]);
            audio.note_branch(period + 101);
            assert_eq!(audio.stats.ties_unstreamed, [32, 24]);
        }
    }
}

#[cfg(test)]
mod replan_streaming_counter_tests {
    use super::*;
    use embassy_sync::{blocking_mutex::raw::NoopRawMutex, channel::Channel};
    #[test]
    fn authenticated_standard_replan_preserves_streaming_tie_totals() {
        let p = BlockPlan::new(&osrf_link_mode::STANDARD, &osrf_link_mode::DUAL_STEREO).unwrap();
        let chan: BlockChannel<NoopRawMutex> = Channel::new();
        let mut audio = RxAudio::new(p, 0, Listen::Stereo, 1, chan.receiver());
        audio.set_in_band_control(39);
        audio.two_branches = true;
        audio.tie_streaming = true;
        audio.rx.stats.tie_played = [3, 2];
        audio.tie_played_seen = [3, 2];
        audio.stats.ties_streaming = [3, 2];
        audio.stats.ties_unstreamed = [11, 13];
        let bytes = [0x5a; KEY_LEN];
        let keys = OneKey(bytes);
        let key = StreamKey::with_kind(StreamKind::ChaCha20Poly1305, &bytes, 7);
        let beacon = Beacon::new(&bytes, 7, 0x1300, 1, StreamKind::ChaCha20Poly1305);
        let mut raw = [0; control::BEACON_LEN];
        beacon.encode(&key, 123, &mut raw);
        assert!(matches!(audio.on_beacon(&raw, 123, &keys),
            Some(ControlEvent::PlanChanged { profile: 0x1300, generation: 1 })));
        audio.replan(plan_for(0x1300, 1).unwrap());
        assert!(audio.tie_streaming);
        let mut job = DecodeJob::new(Listen::Stereo);
        audio.take_into(124, &mut job);
        assert_eq!(audio.stats.ties_streaming, [3, 2]);
        assert_eq!(audio.stats.ties_unstreamed, [11, 13]);
    }
}

#[cfg(test)]
mod output_start_tests {
    use super::*;
    use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

    fn recover(enabled: bool, same_stream: bool) -> (bool, u32, Playout) {
        let gate = OutputStart::new();
        gate.enabled.store(enabled, Relaxed);
        let hold = AtomicBool::new(false);
        let mut p = Playout::new(2);
        let step = |p: &mut Playout, arrival: Option<u32>| {
            gate.update(p, &hold, |p| {
                if let Some(n) = arrival { p.on_arrival(n); }
                p.next_period()
            })
        };
        step(&mut p, Some(99_999));
        for n in 100_000..100_050 { step(&mut p, Some(n)); }
        for _ in 0..6000 { step(&mut p, None); }
        let start = if same_stream { 106_050 } else { 0 };
        for n in start..start + 50 { step(&mut p, Some(n)); }
        (hold.load(Relaxed), gate.generation.load(Relaxed), p)
    }
    #[test]
    fn restart_holds_before_any_trim_poll_and_rejoin_does_not() {
        let (held, generation, p) = recover(true, false);
        assert!(p.restarts > 0);
        assert!(held);
        assert!(generation > 0);
        let (held, generation, p) = recover(true, true);
        assert_eq!(p.rejoins, 1);
        assert!(!held);
        assert_eq!(generation, 0);
    }
    #[test]
    fn untrimmed_restart_keeps_existing_playback_policy() {
        let (held, generation, p) = recover(false, false);
        assert!(p.restarts > 0);
        assert!(!held);
        assert_eq!(generation, 0);
    }
    #[test]
    fn a_new_restart_invalidates_a_trim_look_ready_to_release() {
        let gate = OutputStart::new();
        gate.enabled.store(true, Relaxed);
        let hold = AtomicBool::new(true);
        let look = gate.generation.load(Relaxed);
        gate.changed(0, 1, &hold);
        assert!(!gate.release(look, &hold));
        assert!(hold.load(Relaxed));
        assert!(gate.release(gate.generation.load(Relaxed), &hold));
        assert!(!hold.load(Relaxed));
        gate.changed(u32::MAX, 0, &hold);
        assert!(hold.load(Relaxed));
    }
}
