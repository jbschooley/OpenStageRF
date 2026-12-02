// SPDX-License-Identifier: AGPL-3.0-or-later
//! A pack's runtime on a simulated clock (D49 S2c): the bench's radio reader (partial blocks at
//! each read, whole blocks once landed), the arrival-driven audio task, a decoder core with a
//! per-job and per-group cost, the link, the sink side, an I2S ring that plays a block per
//! period at a rate the DAC trim sets ([`DacTrim`], the pack's own loop) on top of a crystal
//! offset.  Deterministic, so a misbehaving sequence can be traced block by block; compares what
//! the ring played with the same blocks decoded whole.

extern crate std;
use super::*;
use core::cell::Cell;
use core::future::Future;
use core::pin::pin;
use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use osrf_audio::{Transmitter, DUAL_STEREO, SAMPLES_PER_BLOCK};
use osrf_codec::fx::{DecoderSnapshot, FullbandAdpcmFx, SubbandAdpcmFx};
use osrf_codec::{Decoder, Encoder, GROUP};
use osrf_link_mode::{Codec, LinkMode, Width, DIRECT};
use std::boxed::Box;
use std::collections::VecDeque;
use std::vec::Vec;

/// One block on air, us (330 bits at 990 kb/s).
const BLOCK_US: f64 = 1_000_000.0 / 3000.0;
/// The most frames a block's head may leave out (the pack's `MAX_DROP_FRAMES`).
const DROP_PER_BLOCK: u32 = 6;
const HEAD_BITS: f64 = 24.0;
/// Simulated time per poll of the tasks, us.
const STEP_US: u64 = 2;
/// The ring takes a block when 8 frames of the one before are left (the pack's default tail).
const TAKE_TO_START_US: f64 = 8.0 * 1e6 / 48_000.0;

std::thread_local! {
    static NOW: Cell<u64> = const { Cell::new(0) };
    /// The audio task's counts as of its last step: lost takes (concealed), the receiver's
    /// stale offers, decoded takes.
    static TAKES: Cell<(u32, u32, u32, u32)> = const { Cell::new((0, 0, 0, 0)) };
}
pub(crate) fn now() -> u64 {
    NOW.with(|n| n.get())
}

std::thread_local! {
    /// The pack's cycle counter (`dwt()`): `now()` less the time it stood stopped, and when it
    /// stopped if it is stopped (`Setup::halt_stops_counter`, a debugger's disconnect).
    static CYC_STOPPED_AT: Cell<Option<u64>> = const { Cell::new(None) };
    static CYC_LOST: Cell<u64> = const { Cell::new(0) };
}
/// The pack's cycle counter, a "cycle" a microsecond: `now()` unless it was stopped.
pub(crate) fn cyc() -> u64 {
    let lost = CYC_LOST.with(|l| l.get());
    CYC_STOPPED_AT.with(|s| s.get()).unwrap_or_else(now) - lost
}
fn cyc_stop() {
    CYC_STOPPED_AT.with(|s| {
        if s.get().is_none() {
            s.set(Some(now()));
        }
    });
}
/// `keep_cycle_counter` on the simulated pack: the counter runs on (from where it stood) and
/// whether it had stopped.
pub(crate) fn cyc_restart() -> bool {
    match CYC_STOPPED_AT.with(|s| s.take()) {
        Some(at) => {
            CYC_LOST.with(|l| l.set(l.get() + now() - at));
            true
        }
        None => false,
    }
}

/// Core 0, where the audio task shares the CPU with the radio reader (P3) and the sink side
/// (P2), both of which preempt it.  The audio task's work is charged as it runs (`sim_cost!`);
/// it is not polled again until the core has given it that much time.  Measured on the bench
/// 2026-10-01 (200 MHz, streaming build): a take ~65 us unpreempted (the default build's
/// takes average 70 us of wall), a speculation ~20 us, a channel item ~5 us, a reader poll
/// every ~120 us costing ~16 us and ~14 us more for each partial block it hands up (one
/// after every read, ~4 a block, made the reader ~38 us a poll), the sink side ~52 us a block.
#[derive(Clone, Copy)]
pub(crate) enum Cost {
    Take,
    Speculate,
    Item,
    TakeBegin,
    TakeFinish,
    /// A take whose two branches' copies differed and were both decoded (`check_pair`).
    Pair,
    /// A tag such a take computed (beyond the first copy's check).
    PairTag,
}
#[derive(Clone, Copy, Default)]
pub(crate) struct Core0 {
    pub take_us: u64,
    /// A take split for a check on the decoder core: its begin and its finish here.
    pub take_begin_us: u64,
    pub take_finish_us: u64,
    pub speculate_us: u64,
    pub item_us: u64,
    pub read_us: u64,
    /// The reader's extra cost for each partial block it hands up.
    pub partial_us: u64,
    pub sink_block_us: u64,
    /// A paired take's (`osrf_audio::check_pair`) cost besides its tags: comparing the copies,
    /// the scores (and in the BCH modes the second copy's codewords; `direct`, simulated here,
    /// has none).  ESTIMATED for the RP2350 (2026-10-11): 10 us, ~2 000 cycles of gathers and
    /// parity, not measured.
    pub pair_us: u64,
    /// Each tag a paired take computes: the period's one-time key is reused from the first
    /// copy's check (`osrf_audio::CheckOut::tag_prefix`), so Poly1305 over the tag input only.
    /// From the Pico 2 measurement in `osrf_crypto::stream` (ChaCha20 tag ~3 900 cycles, of
    /// which the key's ChaCha20 block is ~2 000): ~1 900 cycles + the gather, 12 us at 200 MHz.
    pub pair_tag_us: u64,
}
std::thread_local! {
    static CORE0: Cell<Core0> = const { Cell::new(Core0 { take_us: 0, take_begin_us: 0, take_finish_us: 0, speculate_us: 0, item_us: 0, read_us: 0, partial_us: 0, sink_block_us: 0, pair_us: 0, pair_tag_us: 0 }) };
    /// The audio task's unpaid time and the preempting work's, us.
    static AUDIO_OWES: Cell<u64> = const { Cell::new(0) };
    static PREEMPT_OWES: Cell<u64> = const { Cell::new(0) };
}
pub(crate) fn charge(k: Cost) {
    let c = CORE0.with(|c| c.get());
    let us = match k {
        Cost::Take => c.take_us,
        Cost::Speculate => c.speculate_us,
        Cost::Item => c.item_us,
        Cost::TakeBegin => c.take_begin_us,
        Cost::TakeFinish => c.take_finish_us,
        Cost::Pair => c.pair_us,
        Cost::PairTag => c.pair_tag_us,
    };
    AUDIO_OWES.with(|o| o.set(o.get() + us));
}
fn preempt(us: u64) {
    PREEMPT_OWES.with(|o| o.set(o.get() + us));
}

fn noop_waker() -> Waker {
    fn clone(_: *const ()) -> RawWaker {
        RawWaker::new(core::ptr::null(), &VTABLE)
    }
    fn noop(_: *const ()) {}
    static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, noop, noop, noop);
    // SAFETY: every entry is a no-op on a null pointer
    unsafe { Waker::from_raw(RawWaker::new(core::ptr::null(), &VTABLE)) }
}

/// A small deterministic generator for the reader's jitter.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
}

/// The decoder core: jobs in order, each done its cost after the one before it, with the
/// snapshot/restore the real core does.
struct FakeCore<D: Decoder + DecoderSnapshot> {
    dec: D,
    saved: [Option<D::State>; osrf_audio::STATE_SLOTS],
    q: VecDeque<(u32, MixBlock, u64)>,
    /// Takes' checks on this core (`DecodeStage::checks`), on the decoding's timeline.
    remote: bool,
    check_us: u64,
    ctx: Option<(u32, BlockPlan, usize, StreamKey)>,
    checks: VecDeque<(CheckOut, u64)>,
    job_us: u64,
    group_us: u64,
    busy_until: u64,
    pub redos: u32,
}

impl<D: Decoder + DecoderSnapshot> DecodeStage for FakeCore<D> {
    async fn submit(&mut self, seq: u32, job: &DecodeJob) {
        let k = job.slot as usize % osrf_audio::STATE_SLOTS;
        if job.restore {
            if let Some(s) = &self.saved[k] {
                self.dec.restore_decoder(s);
                self.redos += 1;
            }
        }
        if job.snapshot {
            self.saved[k] = Some(self.dec.save_decoder());
        }
        let mut out = MixBlock::SILENCE;
        job.replay(&mut self.dec, &mut out);
        let groups = if job.restore { GROUPS_PER_BLOCK } else { (job.end - job.first) as usize };
        let done = self.busy_until.max(now()) + self.job_us + self.group_us * groups as u64;
        self.busy_until = done;
        self.q.push_back((seq, out, done));
    }
    fn checks(&self) -> bool {
        self.remote
    }
    fn can_submit_check(&self) -> bool {
        self.checks.len() < 4
    }
    async fn submit_check(&mut self, ctx: (u32, &BlockPlan, usize, &StreamKey), input: &CheckIn) {
        if self.ctx.as_ref().is_none_or(|c| c.0 != ctx.0) {
            self.ctx = Some((ctx.0, *ctx.1, ctx.2, ctx.3.clone()));
        }
        let (_, plan, mix, key) = self.ctx.as_ref().unwrap();
        let out = check_block(plan, *mix, key, input);
        let done = self.busy_until.max(now()) + self.check_us;
        self.busy_until = done;
        self.checks.push_back((out, done));
    }
    fn check_ready(&self) -> bool {
        self.checks.front().is_some_and(|&(_, done)| done <= now())
    }
    async fn wait_check_ready(&mut self) {
        core::future::poll_fn(|_| if self.check_ready() { Poll::Ready(()) } else { Poll::Pending }).await
    }
    async fn collect_check(&mut self) -> CheckOut {
        self.wait_check_ready().await;
        self.checks.pop_front().unwrap().0
    }
    async fn collect(&mut self, seq: u32) -> MixBlock {
        core::future::poll_fn(|_| match self.q.front() {
            Some(&(_, _, done)) if done <= now() => Poll::Ready(()),
            _ => Poll::Pending,
        })
        .await;
        let (s, out, _) = self.q.pop_front().unwrap();
        assert_eq!(s, seq, "decoder core: collected out of order");
        out
    }
    fn can_submit(&self) -> bool {
        self.q.len() < 7
    }
    fn collect_ready(&self) -> bool {
        matches!(self.q.front(), Some(&(_, _, done)) if done <= now())
    }
    async fn wait_collect_ready(&mut self) {
        core::future::poll_fn(|_| if self.collect_ready() { Poll::Ready(()) } else { Poll::Pending }).await
    }
}

/// The I2S ring: blocks play back to back at a period the DAC rate sets; a write waits until
/// only the playing block's tail is left.  Records every sample, and whether each streamed
/// group was written before the output's FIFO (4 frames ahead) reached it.
struct FakeRing {
    /// Start time (us) of every block written.
    starts: Vec<f64>,
    /// The DAC's rate offset, ppm: the crystal's and the trim's (the trim task writes it).
    crystal_ppm: f64,
    trim_ppm: &'static Cell<f64>,
    /// Frames still to leave out (the trim's start step), at most `DROP_PER_BLOCK` a block,
    /// as the pack's ring does.
    drop: &'static Cell<u32>,
    /// How much later than its take the first block starts (us): on the pack the codec's
    /// clock runs from boot, so where its blocks fall against the arrivals is wherever it
    /// happened to be, and the playout's start allows a block over its depth.
    first_late_us: f64,
    out: Vec<i32>,
    part_block: Option<usize>,
    pub late_groups: u32,
    pub part_writes: u32,
    part_starts: Vec<usize>,
    /// A block written after its start (the output ran dry: `Setup::halts_s`) starts when it is
    /// written, as the DAC's FIFO does, not at its place on the timeline.
    underrun: bool,
}

impl FakeRing {
    fn period(&self) -> f64 {
        BLOCK_US / (1.0 + (self.crystal_ppm + self.trim_ppm.get()) * 1e-6)
    }
    fn next_start(&self) -> Option<f64> {
        self.starts.last().map(|s| s + self.period())
    }
    fn begin(&mut self) -> usize {
        // frames left out of a block's head: it ends, and the next starts, that much earlier
        let d = self.drop.get().min(DROP_PER_BLOCK);
        self.drop.set(self.drop.get() - d);
        let start = self.next_start().map_or(now() as f64 + TAKE_TO_START_US, |s| s - d as f64 * 1e6 / 48_000.0);
        let start = if self.starts.is_empty() { start + self.first_late_us } else { start };
        let start = if self.underrun { start.max(now() as f64) } else { start };
        self.starts.push(start);
        self.starts.len() - 1
    }
    fn put(&mut self, n: usize, block: &MixBlock, from: usize, to: usize) {
        let base = n * SAMPLES_PER_BLOCK;
        if self.out.len() < base + SAMPLES_PER_BLOCK {
            self.out.resize(base + SAMPLES_PER_BLOCK, 0);
        }
        for g in from..to {
            for i in 0..GROUP {
                self.out[base + g * GROUP + i] = block.left[g][i];
            }
        }
    }
}

impl AudioSink for FakeRing {
    type Error = ();
    async fn ready(&mut self) {
        core::future::poll_fn(|_| match self.next_start() {
            None => Poll::Ready(()),
            Some(s) => {
                if now() as f64 >= s - TAKE_TO_START_US { Poll::Ready(()) } else { Poll::Pending }
            }
        })
        .await
    }
    async fn write_block(&mut self, block: &MixBlock) -> Result<(), ()> {
        self.ready().await;
        let n = self.begin();
        self.put(n, block, 0, GROUPS_PER_BLOCK);
        self.part_block = None;
        Ok(())
    }
    async fn write_block_part(&mut self, block: &MixBlock, ready: usize) -> Result<(), ()> {
        self.ready().await;
        let n = self.begin();
        let mut fill = *block;
        for g in ready..GROUPS_PER_BLOCK {
            fill.left[g] = block.left[ready - 1];
            fill.right[g] = block.right[ready - 1];
        }
        self.put(n, &fill, 0, GROUPS_PER_BLOCK);
        self.part_block = Some(n);
        self.part_writes += 1;
        self.part_starts.push(n);
        Ok(())
    }
    fn write_groups(&mut self, block: &MixBlock, from: usize, to: usize) -> bool {
        let Some(n) = self.part_block else { return false };
        let due = self.starts[n] + (from * GROUP) as f64 * 1e6 / 48_000.0 - 4.0 * 1e6 / 48_000.0;
        if now() as f64 > due {
            self.late_groups += (to - from) as u32;
            return false; // as heard: the fill went out
        }
        self.put(n, block, from, to);
        true
    }
}

/// One simulated run's setting.
#[derive(Clone, Copy)]
pub(crate) struct Setup {
    pub seconds: f64,
    pub stream: bool,
    /// The trim holds the slack from a streamed block's first group (else its whole block).
    pub trim_early: bool,
    pub slack_target_us: i32,
    /// Reader: a read every `read_us` +- `jitter_us`.
    pub read_us: u64,
    pub jitter_us: u64,
    pub job_us: u64,
    pub group_us: u64,
    pub crystal_ppm: f64,
    /// The reader stalls for `stall_us` about every `stall_every_ms` (0: never): a read held
    /// off, as the bench's shared executor did, hands blocks up whole.
    pub stall_every_ms: u64,
    pub stall_us: u64,
    /// One long reader stall (us) at 20 s (0: none): a disturbance to recover from.
    pub upset_us: u64,
    /// The audio task held this long (us, 0: never) once every in-band beacon window, as the
    /// whole block that closes the window arrives: the pack verifying and acting on a beacon
    /// (air format 3 rebuilt a block plan there, 2026-10-14).  The simulated air carries no
    /// control bits, so the hold is charged here, not by the runtime.
    pub beacon_hold_us: u64,
    /// The reader hands a partial block up after every read (else only where another group
    /// became whole, `osrf_phy_api::PARTIAL_AT_BITS`).
    pub partial_every_read: bool,
    /// Stream the next block while the one before is unchecked (`STREAM_PIPELINE`).
    pub pipeline: bool,
    /// The takes' checks on the decoder core, `check_us` each there.
    pub remote_checks: bool,
    pub check_us: u64,
    /// Flip a bit of group 0 in the partial blocks (not the whole block) of every this many
    /// periods (0: never): a speculation the take's check changes, so a redo, and with
    /// pipelining the next block's cascade.
    pub corrupt_partial_every: u32,
    pub depth: u32,
    /// Diversity: a second branch (1) hands up the same blocks, `b_delay_us` later.
    /// The DAC trim's air-to-take setpoint (us), as the pack's `OSRF_PACK_AIR_TAKE_US` (0:
    /// learned, the trim's own fallback).
    pub air_setpoint_us: i32,
    pub branch_b: bool,
    pub b_delay_us: u64,
    /// Branch B hands partial blocks up too (else whole blocks only).
    pub b_partials: bool,
    /// Per branch, a damaged copy (partials and whole block alike, two bytes flipped: the tag
    /// fails) of every period with `period % every == phase` (`every` 0: none).
    pub damage_every: [u32; 2],
    pub damage_phase: [u32; 2],
    /// Per branch, lose the copies instead (hand nothing up for those periods: a fade on that
    /// antenna, its deframer out of lock).
    pub lose: [bool; 2],
    /// Per branch, damage or lose in bursts instead: the periods with
    /// `(period / every) % 10 == phase` (`every` periods in every 10 `every`).
    pub burst: [bool; 2],
    /// Per branch, random bit errors at this rate on everything it hands up (its partials of
    /// a period carry the same errors as its whole copy: they are the same bits off the air).
    /// With `real_phy` (one radio), branch A's rate is on the air's bits instead: sync words,
    /// period headers and the noise between carriers too.
    pub ber: [f64; 2],
    /// Per branch, the RSSI (dBm) handed up with each block, as the Si4463 stream PHY hands
    /// up its latest sample (`RxBlock::rssi_dbm`); `None` (the default) hands up none.
    pub rssi_dbm: [Option<i16>; 2],
    /// Per branch, one unprotected bit (mix 0, group 1's first bit outside its codeword) flipped
    /// in everything it hands up, every period from `ber_from_s`: copies whose codewords and tag
    /// agree and whose unprotected bits differ, so every paired take is a tie.
    pub flip_unprotected: [bool; 2],
    /// The bit errors start at this time (s): after the run's alignment block at 20 s, so the
    /// output still lines up with the reference to time it.
    pub ber_from_s: f64,
    /// Streaming switched at these times (s) as a switch to each mode switches it
    /// (`set_streaming(mode.streams_play())`, as `osrf_app_audio_link::stream_follow_mode` at a
    /// `PlanChanged`); the blocks stay the run's `mode`'s (no plan or codec change).
    pub stream_modes: &'static [(f64, &'static LinkMode)],
    /// Core 0's costs (all zero: the audio task's work takes no time).
    pub core0: Core0,
    /// Print the trim's state every this many seconds (0: never).
    pub report_s: f64,
    /// The DAC's first block starts this late (us, `FakeRing::first_late_us`).
    pub first_late_us: f64,
    /// The link mode the rack sends, for its codec (`direct`, full band, unless set).
    pub mode: &'static LinkMode,
    /// Fades on both antennas at once (the rack's fade emulator, `OSRF_RACK_FADE`, at PA 0):
    /// neither branch hands anything up in the off phase.
    pub fade: Option<Fade>,
    /// Rack restarts (a reflash or a power cycle): nothing on the air from `.0` s to `.1` s,
    /// then the rack's stream starts over from period 0 with fresh encoders.  (0, 0): none.
    pub rack_off: [(f64, f64); 2],
    /// Each rack restart's air this much later (us) than the block grid before it: a rebooted
    /// rack's periods start at any phase of the pack's DAC timeline.
    pub restart_shift_us: f64,
    /// The rack's in-band control on the air (a [`TxPump`]: beacons and labels in every block's
    /// control bit), so the pack keys from beacons and, after a restart, mutes until one
    /// confirms the generation (MP7), as on the bench.  Its reference is silence, so a run with
    /// it has no mismatch figures.  Off: blocks with no control (the runs from before
    /// 2026-10-17).
    pub in_band: bool,
    /// With `in_band`: the first this many periods of each restarted stream not heard (the
    /// pack's radio not yet locked, or the rack's first blocks before its radio is up): the
    /// first beacon window after a restart is then incomplete when this reaches into it.
    pub restart_unheard: u32,
    /// The pack's real radio path: the rack's blocks framed into the bitstream (`osrf_stream`,
    /// `DUAL_994K`), noise bits while nothing is on the air, read by the stream PHY
    /// ([`osrf_stream::phy::StreamPhy`] on `DUAL_RAW`: sync hunt, period headers, partial blocks)
    /// and the pack's [`RxRadio`] (its far-period guard), as the Pico 2 pack does.  Off: the
    /// simulation's own reader (whole blocks at their air time, partials of the block arriving).
    pub real_phy: bool,
    /// The DAC trim starts with this clocks' difference already fitted (ppm; `None`: none):
    /// a wrong one, as a bad start-up fit left it (bench B1, 2026-10-14).
    pub trim_offset_ppm: Option<f32>,
    /// The DAC trim starts with this clocks' difference kept from the boot before, as a pack
    /// that reset keeps it (`DacTrim::restore_offset`: held as confirmed); `None`: a cold start.
    pub trim_restored_ppm: Option<f32>,
    /// A weak, intermittent link on each antenna (`Weak`): `None`, none.
    pub weak: Option<Weak>,
    /// At `.0` s the DAC leaves `.1` frames out of its next blocks (as a start step does, at
    /// most `DROP_PER_BLOCK` a block) with the output heard: its timeline moves that much
    /// earlier against the arrivals.  `None`: never.
    pub dac_jump: Option<(f64, u32)>,
    /// The radios hand no partial blocks up while the audio side has paused them
    /// (`osrf_phy_api::PARTIALS_PAUSED`, after a loss until a block passes), as the stream PHY
    /// does.  Off for the runs from before 2026-10-15, whose figures were taken without it.
    pub partials_pause: bool,
    /// The pack's core held `halt_us` at each of these times (s; 0: none), as a debugger's
    /// attach or disconnect holds it (~20 ms on the Pico 2 pack, soak 2026-10-16): the radio's
    /// words wait in its port, the DAC runs dry and starts again where the sink side's next
    /// block comes; with `halt_stops_counter` the cycle counter stops at each (the disconnect's
    /// DEMCR write, `keep_cycle_counter`).
    pub halts_s: [f64; 2],
    pub halt_us: u64,
    pub halt_stops_counter: bool,
    /// Diversity: branch A's air this much later (us), so that B's copy of a period comes first
    /// (with `b_delay_us` 0).
    pub a_delay_us: u64,
    /// The pack starts unkeyed, as a pack switched on: the receiver on the open key until a
    /// beacon keys it, the playout held until then (`RxAudio::hold_until_keyed`).  Off: the
    /// receiver starts with the rack's key (the runs from before 2026-10-18).
    pub cold: bool,
}

/// [`Setup::weak`]: from `from_s` to `to_s`, each branch's air drawn afresh every `burst_ms`:
/// lost (nothing handed up: its deframer out of lock), damaged (handed up with the tag failing),
/// cut (the partials of the first half of the block, then nothing: lock lost inside it), no
/// whole (every partial, then the whole block dropped: its sync word failed), or clean; with
/// probability `p_both` a burst's draw is the same on both branches (a dip on both antennas, as
/// a body between rack and pack).  Blocks may also be handed up under wrong periods (`label`).
/// Only the `branches` given (bit per branch).  Deterministic in `seed`.
#[derive(Clone, Copy)]
pub(crate) struct Weak {
    pub from_s: f64,
    pub to_s: f64,
    pub burst_ms: f64,
    pub p_lost: f64,
    pub p_damaged: f64,
    pub p_cut: f64,
    pub p_both: f64,
    pub seed: u64,
    /// Per branch and block: its period header read wrong (by up to +-`bogus_span`), the
    /// block handed up under that period (its tag fails).
    pub p_bogus: f64,
    pub bogus_span: u32,
    /// Per burst and branch: the deframer's period off by `slip` for the whole burst (its
    /// numbering slipped), its blocks and partials handed up under the wrong periods.
    pub p_slip: f64,
    pub slip: i32,
    pub branches: u8,
    pub p_nowhole: f64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Hit {
    Clean,
    Lost,
    Damaged,
    Cut,
    /// Every partial, then no whole block (its sync word failed: the radio drops it).
    NoWhole,
}

impl Weak {
    fn mix(mut z: u64) -> u64 {
        z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn unit(z: u64) -> f64 {
        (z >> 11) as f64 / (1u64 << 53) as f64
    }
    /// The period branch `br` hands air slot `k`'s block up under, for its real `period`.
    pub fn label(&self, br: usize, k: u32, period: u32) -> u32 {
        let t = k as f64 / 3000.0;
        if t < self.from_s || t >= self.to_s || self.branches & (1 << br) == 0 {
            return period;
        }
        let burst = ((t - self.from_s) * 1000.0 / self.burst_ms) as u64;
        if Self::unit(Self::mix(self.seed ^ burst.wrapping_mul(11) ^ ((br as u64) << 50) ^ 0xABCD)) < self.p_slip {
            return period.wrapping_add(self.slip as u32);
        }
        let z = Self::mix(self.seed ^ (k as u64).wrapping_mul(13) ^ ((br as u64) << 48) ^ 0x1234);
        if Self::unit(z) < self.p_bogus {
            let off = 1 + (Self::mix(z) % self.bogus_span.max(1) as u64) as u32;
            return if z & 1 == 0 { period.wrapping_add(off) } else { period.wrapping_sub(off) };
        }
        period
    }
    /// What branch `br` makes of air slot `k`.
    pub fn hit(&self, br: usize, k: u32) -> Hit {
        let t = k as f64 / 3000.0;
        if t < self.from_s || t >= self.to_s || self.branches & (1 << br) == 0 {
            return Hit::Clean;
        }
        let burst = ((t - self.from_s) * 1000.0 / self.burst_ms) as u64;
        let both = Self::unit(Self::mix(self.seed ^ burst.wrapping_mul(3) ^ 0x5555)) < self.p_both;
        let who = if both { 2 } else { br as u64 };
        let u = Self::unit(Self::mix(self.seed ^ burst.wrapping_mul(7) ^ (who << 56)));
        if u < self.p_lost {
            Hit::Lost
        } else if u < self.p_lost + self.p_damaged {
            Hit::Damaged
        } else if u < self.p_lost + self.p_damaged + self.p_cut {
            Hit::Cut
        } else if u < self.p_lost + self.p_damaged + self.p_cut + self.p_nowhole {
            Hit::NoWhole
        } else {
            Hit::Clean
        }
    }
}

/// [`Setup::fade`]: from `from_s` to `to_s`, `on_ms` received then `off_ms` lost, over and over.
#[derive(Clone, Copy)]
pub(crate) struct Fade {
    pub from_s: f64,
    pub to_s: f64,
    pub on_ms: f64,
    pub off_ms: f64,
}

impl Fade {
    /// Whether air slot `k` (block `k` of the run's timeline) falls in an off phase.
    fn lost(&self, k: u32) -> bool {
        let t = k as f64 / 3000.0;
        if t < self.from_s || t >= self.to_s {
            return false;
        }
        let ms = (t - self.from_s) * 1000.0;
        ms % (self.on_ms + self.off_ms) >= self.on_ms
    }
}

impl Setup {
    pub const BENCH: Setup = Setup {
        seconds: 60.0,
        stream: true,
        trim_early: true,
        slack_target_us: 150,
        read_us: 90,
        jitter_us: 40,
        job_us: 20,
        group_us: 25,
        crystal_ppm: 3.0,
        stall_every_ms: 0,
        stall_us: 400,
        upset_us: 0,
        beacon_hold_us: 0,
        partial_every_read: false,
        pipeline: true,
        remote_checks: false,
        check_us: 63,
        corrupt_partial_every: 0,
        depth: 2,
        air_setpoint_us: 0,
        branch_b: false,
        b_delay_us: 0,
        b_partials: true,
        damage_every: [0, 0],
        damage_phase: [0, 0],
        lose: [false, false],
        burst: [false, false],
        ber: [0.0, 0.0],
        rssi_dbm: [None, None],
        flip_unprotected: [false, false],
        ber_from_s: 0.0,
        stream_modes: &[],
        core0: Core0 { take_us: 0, take_begin_us: 0, take_finish_us: 0, speculate_us: 0, item_us: 0, read_us: 0, partial_us: 0, sink_block_us: 0, pair_us: 0, pair_tag_us: 0 },
        report_s: 0.0,
        first_late_us: 0.0,
        mode: &DIRECT,
        fade: None,
        rack_off: [(0.0, 0.0); 2],
        restart_shift_us: 0.0,
        in_band: false,
        restart_unheard: 0,
        real_phy: false,
        trim_offset_ppm: None,
        trim_restored_ppm: None,
        weak: None,
        dac_jump: None,
        partials_pause: false,
        halts_s: [0.0; 2],
        halt_us: 0,
        halt_stops_counter: false,
        a_delay_us: 0,
        cold: false,
    };
    /// As the bench measured it (2026-10-01): see `Core0`.
    /// The RT1062 (Teensy 4.x) pack, ESTIMATED, not measured: [`Self::BENCH_CORE0`] (the
    /// RP2350 at 200 MHz) scaled by the clock alone, `mhz / 200`.  The M7's dual issue and its
    /// zero-wait ITCM, where the RP2350 ran its hot code from SRAM behind the XIP setup, are
    /// left out, so this should overstate the RT1062's costs (2026-10-10).  Except the pairing's
    /// two figures, MEASURED on the RT1062 at 600 MHz (2026-10-11, `OSRF_CHECK_BENCH`, two-stereo
    /// `direct` blocks, ChaCha20-Poly1305, 3 bit errors in 1 000 on each copy): a paired take's
    /// extra work 10 556 cycles with 0.23 tags each, one tag with the prefix reused 2 247 cycles,
    /// so 10 040 cycles besides its tags; taken here as cycles, so at another clock they scale
    /// by the clock (memory wait states not modelled).  The scaled Pico figures had them at
    /// 3 us and 4 us at 600 MHz; the measurement is 17 us and 3.7 us.
    pub fn rt1062_core0_estimate(mhz: f64) -> Core0 {
        let k = 200.0 / mhz;
        let c = Self::BENCH_CORE0;
        let s = |us: u64| (us as f64 * k).round() as u64;
        Core0 {
            take_us: s(c.take_us),
            take_begin_us: s(c.take_begin_us),
            take_finish_us: s(c.take_finish_us),
            speculate_us: s(c.speculate_us),
            item_us: s(c.item_us),
            read_us: s(c.read_us),
            partial_us: s(c.partial_us),
            sink_block_us: s(c.sink_block_us),
            pair_us: (Self::RT1062_PAIR_CYCLES as f64 / mhz).round() as u64,
            pair_tag_us: (Self::RT1062_PAIR_TAG_CYCLES as f64 / mhz).round() as u64,
        }
    }
    /// Measured on the RT1062 (see [`Self::rt1062_core0_estimate`]).
    pub const RT1062_PAIR_CYCLES: u64 = 10_040;
    pub const RT1062_PAIR_TAG_CYCLES: u64 = 2_247;
    pub const BENCH_CORE0: Core0 = Core0 { take_us: 65, take_begin_us: 5, take_finish_us: 15, speculate_us: 20, item_us: 5, read_us: 16, partial_us: 14, sink_block_us: 52, pair_us: 10, pair_tag_us: 12 };
}

pub(crate) struct Run {
    pub stats: AudioStats,
    pub link_concealed: u32,
    pub link_dropped: u32,
    pub resyncs: u32,
    pub skips: u32,
    pub redos: u32,
    pub late_groups: u32,
    pub part_writes: u32,
    pub whole_only: u32,
    pub pipelined: u32,
    pub cascades: u32,
    /// Redos from the other radio's copy into a block the sink side had written in part:
    /// decoded for state only, the rest concealed (PBV R1, `STREAM_OTHER_COPY_HELD`).
    pub other_copy_held: u32,
    /// The periods of those events.
    pub other_copy_at: Vec<u32>,
    pub mismatched_blocks: usize,
    /// The audio task's `ForeignBeacon` and `UnknownKey` events (the run's rack is neither).
    pub foreign_events: u32,
    /// Periods the receiver concealed muted (MP6, MP7: until a beacon confirms).
    pub muted: u32,
    /// The simulated time (us) of each beacon the pack accepted.
    pub beacons_at_us: Vec<u64>,
    /// The periods of the first mismatched blocks.
    pub mismatched_at: Vec<u32>,
    pub played_blocks: usize,
    /// The mean time (us) from a block's last bit on air to its first sample's start, over the
    /// last 10 s.
    pub air_to_play_us: f64,
    /// Air to play (us) over every block from 10 s on: least, 1st and 99th percentile, most.
    pub air_to_play_spread: [f64; 4],
    /// A whole block's last bit to the audio task's handling of it (the bench's "air to audio
    /// task"), us.
    pub air_to_task_us: f64,
    /// The DAC trim's every look (every `DacTrim::DT`), as the pack's 1 s stats see the run.
    pub timeline: Vec<Look>,
    /// The receiver's paired takes, ties among them, ties that played the second copy, and
    /// paired takes the second copy won outright (`RxStats`); periods played from radio B
    /// (`PLAYED_FROM_B`).
    pub paired: u32,
    pub ties: u32,
    pub tie_seconds: u32,
    pub alternates: u32,
    pub played_from_b: u32,
    /// Ties that played radio A's copy and radio B's (`RxStats::tie_played`).
    pub tie_played: [u32; 2],
}

/// One look of the DAC trim: what it was told and wrote, and the sink side's counts so far.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Look {
    pub t_s: f64,
    /// The look's mean air to take (us; the bench stats' air mean less take-to-start), when a
    /// take measured one.
    pub air_to_take: Option<i32>,
    pub trim_ppm: f64,
    /// The output held (silent) for a start or a resync.
    pub held: bool,
    /// So far: periods the sink side concealed, those of them whose whole block had reached the
    /// audio task (timing misses), takes of a block in part, takes with no air time for their
    /// period, the playout's resyncs (restarts included) and skips.
    pub concealed: u32,
    pub arrived_misses: u32,
    pub part_takes: u32,
    pub no_air: u32,
    pub resyncs: u32,
    pub skips: u32,
    /// So far: groups the sink side wrote after the DAC had played their fill (late, heard).
    pub late_groups: u32,
    /// The trim's fitted clocks' difference (ppm), once it has one.
    pub offset: Option<f32>,
    /// So far: takes lost (the audio task's concealed), the receiver's stale offers, takes
    /// decoded.
    pub lost: u32,
    pub stale: u32,
    pub decoded: u32,
    /// So far: takes that failed (the audio task's gated: uncorrectable, bad tag, re-armed).
    pub gated: u32,
}

impl Run {
    /// The start-up hold: when the output came on (s, the first look not held) and the takes
    /// failed and the DAC concealments by then; `None` if it never came on.
    pub fn output_on(&self) -> Option<(f64, u32, u32)> {
        self.timeline.iter().find(|l| !l.held).map(|l| (l.t_s, l.gated, l.concealed))
    }
    /// Takes failed and DAC concealments from the output coming on to the run's end (the whole
    /// run if it never came on).
    pub fn after_on(&self) -> (u32, u32) {
        let (_, g, c) = self.output_on().unwrap_or((0.0, 0, 0));
        (self.stats.gated - g, self.link_concealed - c)
    }
}

impl core::fmt::Debug for Run {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "air->play {:.0} us (from 10 s: {:.0} / {:.0} .. {:.0} / {:.0}) air->task {:.0} us | played {} mismatched {} | decoded {} concealed {} gated {} | link concealed {} dropped {} | resyncs {} skips {} | whole-only {} pipelined {} redos {} cascades {} other-copy held {} part writes {} late groups {} | paired {} ties {} tie->2nd {} alt {} from B {}",
            self.air_to_play_us, self.air_to_play_spread[0], self.air_to_play_spread[1], self.air_to_play_spread[2], self.air_to_play_spread[3], self.air_to_task_us, self.played_blocks, self.mismatched_blocks, self.stats.decoded, self.stats.concealed, self.stats.gated,
            self.link_concealed, self.link_dropped, self.resyncs, self.skips, self.whole_only, self.pipelined, self.redos, self.cascades, self.other_copy_held, self.part_writes, self.late_groups,
            self.paired, self.ties, self.tie_seconds, self.alternates, self.played_from_b
        )
    }
}

/// One run at a time in the process: the runtime's bench counters are statics, and two tests
/// on parallel threads mixed their figures.
static RUN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn run(s: Setup) -> Run {
    match s.mode.codec(Width::Stereo) {
        Codec::Fullband(c) => run_with(s, || FullbandAdpcmFx::new(*c)),
        Codec::Subband(c) => run_with(s, || SubbandAdpcmFx::new(*c)),
        Codec::Pcm(c) => run_with(s, || osrf_codec::pcm::PcmLink::new(*c)),
    }
}

fn run_with<C: Decoder + Encoder + DecoderSnapshot>(s: Setup, codec: impl Fn() -> C) -> Run {
    let _one = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    use core::sync::atomic::Ordering::Relaxed;
    NOW.with(|n| n.set(0));
    CYC_STOPPED_AT.with(|c| c.set(None));
    CYC_LOST.with(|c| c.set(0));
    // the simulation's clock counts a "cycle" a microsecond (`dwt`)
    CYC_PER_US.store(1, Relaxed);
    CORE0.with(|c| c.set(s.core0));
    STREAM_PIPELINE.store(s.pipeline, Relaxed);
    STREAM_PIPELINED.store(0, Relaxed);
    STREAM_CASCADES.store(0, Relaxed);
    STREAM_OTHER_COPY_HELD.store(0, Relaxed);
    SIM_OTHER_COPY_AT.lock().unwrap().clear();
    RX_AIR_TO_TASK_SUM.store(0, Relaxed);
    RX_AIR_N.store(0, Relaxed);
    AUDIO_OWES.with(|o| o.set(0));
    PREEMPT_OWES.with(|o| o.set(0));
    STREAM_ON.store(s.stream, Relaxed);
    osrf_phy_api::PARTIALS_PAUSED.store(false, Relaxed);
    PLAYED_FROM_B.store(0, Relaxed);
    let pause_obeyed = s.partials_pause;
    STREAM_TRIM_EARLY.store(s.trim_early, Relaxed);
    OUTPUT_SHELF.store(false, Relaxed);
    STREAM_WHOLE_ONLY.store(0, Relaxed);
    DAC_SLACK_MIN_CYC.store(i32::MAX, Relaxed);
    DAC_SLACK_MISSED.store(false, Relaxed);
    for c in [&MISS_NEAR_LOG[0], &MISS_NEAR_LOG[1], &STREAM_PART_TAKES, &AIR_TO_TAKE_NONE, &STREAM_LATE_GROUPS, &DAC_AIR_N, &DAC_AIR_SUM_US, &DAC_AIR_EARLY_N, &DAC_AIR_EARLY_SUM_US] {
        c.store(0, Relaxed);
    }
    // stamps of an earlier run (or of the stream before a restart) must not match a period
    for i in 0..64 {
        AIR_PERIOD[i].store(u32::MAX, Relaxed);
        AIR_SET[i].store(false, Relaxed);
        TAKE_EARLY_PERIOD[i].store(u32::MAX, Relaxed);
        ARRIVED_PERIOD[i].store(u32::MAX, Relaxed);
    }
    let blocks = (s.seconds * 3000.0) as u32;
    let plan = BlockPlan::new(s.mode, &DUAL_STEREO).unwrap();
    let key = [5u8; KEY_LEN];
    let sk = StreamKey::with_kind(StreamKind::ChaCha20Poly1305, &key, 77);
    // the rack's blocks by air slot (block `k` of the run's timeline: its period, or nothing
    // while the rack is off), and the reference: the same blocks decoded whole
    let mut tx = Transmitter::new(plan, sk.clone());
    let mut encs = [codec(), codec()];
    let mut ref_dec = codec();
    let mut ref_rx = Receiver::new(plan, sk.clone(), 0, Listen::Stereo);
    ref_rx.set_key(sk.clone());
    let mut air: Vec<Option<(u32, [u8; 39])>> = Vec::with_capacity(blocks as usize);
    let mut reference: Vec<i32> = Vec::with_capacity(blocks as usize * SAMPLES_PER_BLOCK);
    let rack_off = |k: u32| s.rack_off.iter().any(|&(a, b)| b > a && k as f64 >= a * 3000.0 && (k as f64) < b * 3000.0);
    let (mut p, mut was_off, mut boots) = (0u32, false, 0u32);
    if s.in_band {
        // the rack's pump on the simulator's stream PHY, a listener taking each period's block off
        // it; a restart is a fresh pump on a fresh air (its periods from zero)
        use osrf_phy_api::sim::{shapes, Air, Impairments};
        struct Sine(u32);
        impl osrf_audio::io::MixFeed for Sine {
            type Error = ();
            async fn read_mixes(&mut self, out: &mut [MixBlock]) -> Result<(), ()> {
                for g in 0..GROUPS_PER_BLOCK {
                    for i in 0..GROUP {
                        let n = (self.0 as usize * SAMPLES_PER_BLOCK + g * GROUP + i) as f32;
                        let v = ((n * 0.031).sin() * 3_000_000.0) as i32;
                        out[0].left[g][i] = v;
                        out[0].right[g][i] = v / 2;
                        out[1].left[g][i] = -v;
                        out[1].right[g][i] = v;
                    }
                }
                self.0 += 1;
                Ok(())
            }
        }
        let fresh = || {
            let air = Air::new(shapes::STREAM_1);
            let tx_phy = air.transmitter();
            let rx_phy = air.receiver(Impairments::CLEAN, 1);
            let mut pump = TxPump::new(plan, &key, 77, FrameLayout::bare(39), &["Mix A", "Mix B"], StreamKind::ChaCha20Poly1305);
            assert!(pump.set_in_band_control(39));
            (tx_phy, rx_phy, pump)
        };
        let (mut tx_phy, mut rx_phy, mut pump) = fresh();
        let mut feed = Sine(0);
        for k in 0..blocks {
            if rack_off(k) {
                air.push(None);
                reference.extend_from_slice(&[0; SAMPLES_PER_BLOCK]);
                was_off = true;
                continue;
            }
            if was_off {
                was_off = false;
                (tx_phy, rx_phy, pump) = fresh();
                encs = [codec(), codec()];
                boots += 1;
            }
            let [a, b] = &mut encs;
            let mut er: [&mut dyn osrf_codec::Encoder; 2] = [a, b];
            osrf_phy_api::block_on(pump.step(&mut tx_phy, &mut feed, &mut er)).unwrap();
            let mut buf = [0u8; 128];
            let mut got = None;
            while let Ok(m) = osrf_phy_api::block_on(rx_phy.rx(&mut buf)) {
                let mut b38 = [0u8; 39];
                b38.copy_from_slice(&buf[..39]);
                got = Some((m.period, b38));
            }
            rx_phy.tick();
            air.push(got.filter(|g| boots == 0 || g.0 >= s.restart_unheard));
            reference.extend_from_slice(&[0; SAMPLES_PER_BLOCK]);
        }
    }
    for k in 0..if s.in_band { 0 } else { blocks } {
        if rack_off(k) {
            air.push(None);
            reference.extend_from_slice(&[0; SAMPLES_PER_BLOCK]);
            was_off = true;
            continue;
        }
        if was_off {
            // the rack starts over: its periods from zero, its encoders fresh
            was_off = false;
            boots += 1;
            p = 0;
            tx = Transmitter::new(plan, sk.clone());
            encs = [codec(), codec()];
            ref_dec = codec();
            ref_rx = Receiver::new(plan, sk.clone(), 0, Listen::Stereo);
            ref_rx.set_key(sk.clone());
        }
        let mut audio = [MixBlock::SILENCE; 2];
        for g in 0..GROUPS_PER_BLOCK {
            for i in 0..GROUP {
                let n = (k as usize * SAMPLES_PER_BLOCK + g * GROUP + i) as f32;
                // each boot of the rack a little quieter: its blocks are not the last boot's
                let v = ((n * 0.031).sin() * 3_000_000.0 / (1.0 + boots as f32 * 0.25)) as i32;
                audio[0].left[g][i] = v;
                audio[0].right[g][i] = v / 2;
                audio[1].left[g][i] = -v;
                audio[1].right[g][i] = v;
            }
        }
        let mut buf = [0u8; MAX_BLOCK_BYTES];
        let [a, b] = &mut encs;
        let mut er: [&mut dyn osrf_codec::Encoder; 2] = [a, b];
        tx.encode_block(p, &mut er, &audio, &mut buf);
        let mut b38 = [0u8; 39];
        b38.copy_from_slice(&buf[..39]);
        air.push(Some((p, b38)));
        let mut out = MixBlock::SILENCE;
        ref_rx.offer(p, &buf[..39]);
        ref_rx.take(p, &mut ref_dec, &mut out);
        for g in 0..GROUPS_PER_BLOCK {
            reference.extend_from_slice(&out.left[g]);
        }
        p += 1;
    }
    // `real_phy`: the air as the radio's bitstream (noise where nothing is sent), each block's
    // end on it, and each restart's air `restart_shift_us` later on the old grid
    let bit_us = BLOCK_US / osrf_stream::DUAL_994K_S8.block_bits() as f64;
    let mut words: Vec<u32> = Vec::new();
    let mut ends: Vec<(u32, f64)> = Vec::new();
    if s.real_phy {
        let mut fr = osrf_stream::Framer::new(osrf_stream::DUAL_994K_S8);
        // the noise drawn afresh for each setting of the restart
        let mut rng = Lcg(0x5EED ^ s.restart_shift_us.to_bits() ^ ((s.restart_unheard as u64) << 40) ^ s.rack_off[0].1.to_bits());
        let mut bits: u64 = 0;
        let mut was_off = false;
        let noise = |fr: &mut osrf_stream::Framer, words: &mut Vec<u32>, n: u32, rng: &mut Lcg| {
            let mut left = n;
            while left > 0 {
                let k = left.min(32);
                let v = ((rng.next() << 1) ^ rng.next()) as u32;
                fr.push_bits(v >> (32 - k), k, &mut |w| words.push(w));
                left -= k;
            }
        };
        let block_bits = osrf_stream::DUAL_994K_S8.block_bits();
        for k in 0..blocks {
            let off = rack_off(k);
            if !off && was_off {
                let extra = (s.restart_shift_us / bit_us) as u32;
                noise(&mut fr, &mut words, extra, &mut rng);
                bits += extra as u64;
            }
            was_off = off;
            match air[k as usize] {
                Some((period, bytes)) => {
                    fr.push_block(period, &bytes, &mut |w| words.push(w));
                    bits += block_bits as u64;
                    ends.push((period, bits as f64 * bit_us));
                }
                None => {
                    noise(&mut fr, &mut words, block_bits, &mut rng);
                    bits += block_bits as u64;
                }
            }
        }
    }
    if s.real_phy && s.ber[0] > 0.0 {
        let mut r = Lcg(0xB17E ^ s.ber[0].to_bits());
        let from = (s.ber_from_s * 1e6 / (32.0 * bit_us)) as usize;
        for w in words.iter_mut().skip(from) {
            for b in 0..32 {
                if ((r.next() % 1_000_000) as f64) < s.ber[0] * 1e6 {
                    *w ^= 1 << b;
                }
            }
        }
    }
    // the pack
    let link: &'static DacLink = Box::leak(Box::new(DacLink::new()));
    let trim_ppm: &'static Cell<f64> = Box::leak(Box::new(Cell::new(0.0)));
    let drop: &'static Cell<u32> = Box::leak(Box::new(Cell::new(0)));
    let chan: BlockChannel<NoopRawMutex> = Channel::new();
    let mut audio = RxAudio::new(plan, 0, Listen::Stereo, s.depth, chan.receiver());
    audio.set_gapless(true);
    audio.set_in_band_control(39);
    if s.cold {
        audio.hold_until_keyed();
    } else {
        audio.rx.set_key(sk.clone());
    }
    audio.attach_dac(link);
    let group_ends = audio.rx.group_end_bits();
    let mut core = FakeCore { dec: codec(), saved: [const { None }; osrf_audio::STATE_SLOTS], q: VecDeque::new(), remote: s.remote_checks, check_us: s.check_us, ctx: None, checks: VecDeque::new(), job_us: s.job_us, group_us: s.group_us, busy_until: 0, redos: 0 };
    let mut ring = FakeRing { starts: Vec::new(), crystal_ppm: s.crystal_ppm, trim_ppm, drop, first_late_us: s.first_late_us, out: Vec::new(), part_block: None, late_groups: 0, part_writes: 0, part_starts: Vec::new(), underrun: s.halt_us > 0 };
    let mut side = DacSide::new();
    let keys = OneKey(key);
    let end_us = (blocks as f64 * BLOCK_US) as u64 + 20_000;
    let tx_chan = chan.sender();
    let mut trim_log: Vec<std::string::String> = Vec::new();
    let mut timeline: Vec<Look> = Vec::new();
    let foreign_events = Cell::new(0u32);
    let beacons_at_us = core::cell::RefCell::new(Vec::new());
    {
        let audio_task = async {
            let mut switches = s.stream_modes.iter().peekable();
            loop {
                // between steps, as the pack's task after a step's PlanChanged
                while let Some(&&(at_s, mode)) = switches.peek() {
                    if (now() as f64) < at_s * 1e6 {
                        break;
                    }
                    set_streaming(mode.streams_play());
                    switches.next();
                }
                let before = audio.stats.beacons;
                if let Some(ControlEvent::ForeignBeacon { .. } | ControlEvent::UnknownKey { .. }) = audio.step_arrivals(&mut core, &keys).await {
                    foreign_events.set(foreign_events.get() + 1);
                }
                if audio.stats.beacons != before {
                    beacons_at_us.borrow_mut().push(now());
                }
                TAKES.with(|t| t.set((audio.stats.concealed, audio.rx.stats.stale, audio.stats.decoded, audio.stats.gated)));
            }
        };
        let dac_task = async {
            loop {
                let _ = side.step(&mut ring, link).await;
                preempt(s.core0.sink_block_us);
            }
        };
        let radio = async {
            let mut rng = Lcg(42);
            // per branch: the next air slot to hand up whole, the last partial handed up (its
            // slot), and the radio's frame bookkeeping (`RxRadio::step`: the last period it took,
            // and a run of frames far from it, believed at the third that follows)
            let mut whole = [0u32; 2];
            let mut last_part = [(u32::MAX, 0u16); 2];
            let mut last_period: [Option<u32>; 2] = [None; 2];
            let mut far_run: [Option<(u32, u32)>; 2] = [None; 2];
            let faded = |k: u32| s.fade.is_some_and(|f| f.lost(k));
            // air slot `w`'s start (us): the block grid, moved by each restart before it
            let slot_us = |w: u32| w as f64 * BLOCK_US + s.rack_off.iter().filter(|&&(a, b)| b > a && w as f64 >= b * 3000.0).count() as f64 * s.restart_shift_us;
            let weak_hit = |br: usize, k: u32| s.weak.map_or(Hit::Clean, |w| w.hit(br, k));
            let mut next_read = s.read_us;
            let damaged = |br: usize, p: u32| {
                s.damage_every[br] > 0
                    && if s.burst[br] { (p / s.damage_every[br]) % 10 == s.damage_phase[br] } else { p % s.damage_every[br] == s.damage_phase[br] }
            };
            // a branch's bit errors for a period: the same for its partials and its whole copy
            let bit_errors = |br: usize, p: u32, b: &mut RxBlock| {
                if s.ber[br] <= 0.0 || (p as f64) < s.ber_from_s * 3000.0 {
                    return;
                }
                // seeded through SplitMix64's finaliser: seeded with the period itself,
                // consecutive periods' draws were far from independent (at 2e-2 no 144-period
                // beacon window of a branch's control bits came clean in 400, where ~5 % should)
                let mut r = Lcg(Weak::mix(0x9E37_79B9_7F4A_7C15 ^ ((br as u64) << 40) ^ p as u64));
                for _ in 0..4 {
                    r.next();
                }
                for i in 0..39 * 8 {
                    let hit = ((r.next() % 1_000_000) as f64) < s.ber[br] * 1e6;
                    if hit && i / 8 < b.len as usize {
                        b.bytes[i / 8] ^= 0x80 >> (i % 8);
                    }
                }
            };
            let flip_at = plan.mixes[0].rest_at(1) as usize;
            assert!(!s.flip_unprotected.contains(&true) || plan.mixes[0].rest_bits > 0, "flip_unprotected: the mode has no unprotected bits");
            let flip_unprotected = |br: usize, p: u32, b: &mut RxBlock| {
                if s.flip_unprotected[br] && (p as f64) >= s.ber_from_s * 3000.0 && flip_at / 8 < b.len as usize {
                    b.bytes[flip_at / 8] ^= 0x80 >> (flip_at % 8);
                }
            };
            let damage = |b: &mut RxBlock| {
                for at in [3usize, 30] {
                    if (at as u8) < b.len {
                        b.bytes[at] ^= 0xFF;
                    }
                }
            };
            struct SimPort<'w> {
                words: &'w [u32],
                word_us: f64,
                next: usize,
            }
            impl SimPort<'_> {
                fn landed(&self) -> usize {
                    ((now() as f64 / self.word_us) as usize).min(self.words.len())
                }
            }
            impl osrf_stream::phy::BitPort for SimPort<'_> {
                type Error = ();
                async fn write(&mut self, _: &[u32]) -> Result<(), ()> {
                    Err(())
                }
                async fn read(&mut self, out: &mut [u32]) -> Result<usize, ()> {
                    let n = out.len().min(self.landed().saturating_sub(self.next));
                    out[..n].copy_from_slice(&self.words[self.next..self.next + n]);
                    self.next += n;
                    Ok(n)
                }
                fn lag_words(&self) -> usize {
                    self.landed().saturating_sub(self.next)
                }
            }
            osrf_stream::phy::PARTIAL_BLOCKS.store(s.real_phy && s.stream, Relaxed);
            let mut phy = osrf_stream::phy::StreamPhy::new(SimPort { words: &words, word_us: 32.0 * bit_us, next: 0 }, &osrf_stream::phy::DUAL_RAW);
            let mid: &'static BlockChannel<NoopRawMutex> = Box::leak(Box::new(Channel::new()));
            let mut rradio = RxRadio::new(FrameLayout::bare(39), 0, mid.sender());
            let mut ei = 0usize;
            loop {
                if s.real_phy {
                    if now() >= next_read {
                        let j = s.jitter_us.min(s.read_us - 1);
                        next_read += s.read_us - j + rng.next() % (2 * j + 1);
                        preempt(s.core0.read_us);
                        if s.stall_every_ms > 0 && rng.next() % (s.stall_every_ms * 1000 / s.read_us).max(1) == 0 {
                            next_read += s.stall_us;
                        }
                        while ei < ends.len() && ends[ei].1 <= now() as f64 {
                            ei += 1;
                        }
                        loop {
                            let r = rradio.step(&mut phy).await;
                            while let Ok(b) = mid.receiver().try_receive() {
                                if b.partial_bits > 0 {
                                    if tx_chan.free_capacity() > CHANNEL_DEPTH / 2 {
                                        preempt(s.core0.partial_us);
                                        let _ = tx_chan.try_send(b);
                                    }
                                    continue;
                                }
                                // its last bit's air time (the latest block of that period on the air)
                                if let Some(&(_, end)) = ends[..ei].iter().rev().take(4096).find(|e| e.0 == b.period) {
                                    let age = (now() as u32).wrapping_sub(end as u32);
                                    let air_cyc = (cyc() as u32).wrapping_sub(age);
                                    AIR_CYC[b.period as usize % 64].store(air_cyc, Relaxed);
                                    AIR_PERIOD[b.period as usize % 64].store(b.period, Relaxed);
                                    AIR_SET[b.period as usize % 64].store(true, Relaxed);
                                    note_air(b.period, air_cyc);
                                }
                                let _ = tx_chan.try_send(b);
                            }
                            if r.is_err() {
                                break;
                            }
                        }
                    }
                    embassy_futures::yield_now().await;
                    continue;
                }
                if now() >= next_read {
                    let j = s.jitter_us.min(s.read_us - 1);
                    next_read += s.read_us - j + rng.next() % (2 * j + 1);
                    preempt(s.core0.read_us);
                    if s.stall_every_ms > 0 && rng.next() % (s.stall_every_ms * 1000 / s.read_us).max(1) == 0 {
                        next_read += s.stall_us;
                    }
                    if s.upset_us > 0 && now() < 20_000_000 && next_read >= 20_000_000 {
                        next_read += s.upset_us;
                    }
                    for br in 0..if s.branch_b { 2 } else { 1 } {
                        // branch B's air is `b_delay_us` behind
                        let t = now() as f64 - if br == 1 { s.b_delay_us as f64 } else { s.a_delay_us as f64 };
                        while whole[br] < blocks && slot_us(whole[br]) + BLOCK_US <= t {
                            let w = whole[br];
                            whole[br] += 1;
                            let Some((period, bytes)) = air[w as usize] else { continue };
                            let period = s.weak.map_or(period, |x| x.label(br, w, period));
                            if faded(w) {
                                continue;
                            }
                            let hit = weak_hit(br, w);
                            if matches!(hit, Hit::Lost | Hit::Cut | Hit::NoWhole) {
                                continue;
                            }
                            let mut b = RxBlock { period, len: 39, bytes: [0; MAX_BLOCK_BYTES], branch: br as u8, partial_bits: 0, rssi_dbm: s.rssi_dbm[br] };
                            b.bytes[..39].copy_from_slice(&bytes);
                            bit_errors(br, w, &mut b);
                            flip_unprotected(br, w, &mut b);
                            if hit == Hit::Damaged {
                                damage(&mut b);
                            }
                            if damaged(br, w) {
                                if s.lose[br] {
                                    continue;
                                }
                                damage(&mut b);
                            }
                            // the radio's guard against a corrupt period header: a frame far
                            // from the last one is dropped until three follow each other
                            if let Some(last) = last_period[br] {
                                let d = period.wrapping_sub(last);
                                if d > FAR_PERIODS && d < u32::MAX - FAR_PERIODS {
                                    let follows = |a: u32, b: u32| (1..=4).contains(&a.wrapping_sub(b));
                                    match far_run[br] {
                                        Some((fp, n)) if follows(period, fp) && n + 1 >= FAR_RUN => far_run[br] = None,
                                        Some((fp, n)) if follows(period, fp) => {
                                            far_run[br] = Some((period, n + 1));
                                            continue;
                                        }
                                        _ => {
                                            far_run[br] = Some((period, 1));
                                            continue;
                                        }
                                    }
                                } else {
                                    far_run[br] = None;
                                }
                            }
                            last_period[br] = Some(period);
                            if br == 0 || (s.lose[0] && damaged(0, w)) || matches!(weak_hit(0, w), Hit::Lost | Hit::Cut | Hit::NoWhole) {
                                // its last bit's air time, for the air-to-task figure (the
                                // branch that delivers it: A's, or B's for a period A lost)
                                // on the cycle counter, as the stream PHY stamps it: the counter
                                // now less the block's age (from the port's word count, a time)
                                let age = (now() as u32).wrapping_sub((slot_us(w) + BLOCK_US) as u32);
                                let air_cyc = (cyc() as u32).wrapping_sub(age);
                                AIR_CYC[period as usize % 64].store(air_cyc, Relaxed);
                                AIR_PERIOD[period as usize % 64].store(period, Relaxed);
                                AIR_SET[period as usize % 64].store(true, Relaxed);
                                note_air(period, air_cyc);
                            }
                            let _ = tx_chan.try_send(b);
                            let window = osrf_audio::control::BEACON_BITS;
                            if br == 0 && s.beacon_hold_us > 0 && period.wrapping_sub(window.phase) % window.interval == window.len_bits - 1 {
                                AUDIO_OWES.with(|o| o.set(o.get() + s.beacon_hold_us));
                            }
                        }
                        if whole[br] < blocks && (br == 0 || s.b_partials) && !faded(whole[br]) && air[whole[br] as usize].is_some() && weak_hit(br, whole[br]) != Hit::Lost {
                            let p = whole[br];
                            let (period, bytes) = air[p as usize].unwrap();
                            let period = s.weak.map_or(period, |x| x.label(br, p, period));
                            let into = t - slot_us(p);
                            let bits = ((into / BLOCK_US * 330.0 - HEAD_BITS).clamp(0.0, 304.0) as u16) / 8 * 8;
                            let bits = if weak_hit(br, p) == Hit::Cut { bits.min(152) } else { bits };
                            let crossed = |b: u16| group_ends.iter().filter(|&&e| b as u32 >= e).count();
                            let lp = last_part[br];
                            let new_group = s.partial_every_read || crossed(bits) > if lp.0 == p { crossed(lp.1) } else { 0 };
                            // partial blocks only when streaming, as on the pack (OSRF_PACK_STREAM)
                            let paused = pause_obeyed && osrf_phy_api::PARTIALS_PAUSED.load(Relaxed);
                            if s.stream && !paused && bits >= 8 && p >= 16 && (p, bits) != lp && new_group && tx_chan.free_capacity() > CHANNEL_DEPTH / 2 {
                                preempt(s.core0.partial_us);
                                last_part[br] = (p, bits);
                                let mut b = RxBlock { period, len: (bits / 8) as u8, bytes: [0; MAX_BLOCK_BYTES], branch: br as u8, partial_bits: bits, rssi_dbm: s.rssi_dbm[br] };
                                b.bytes[..(bits / 8) as usize].copy_from_slice(&bytes[..(bits / 8) as usize]);
                                bit_errors(br, p, &mut b);
                                flip_unprotected(br, p, &mut b);
                                if s.corrupt_partial_every > 0 && p % s.corrupt_partial_every == 0 && bits >= 32 {
                                    // a bit of group 0's codeword, after the descriptor byte
                                    b.bytes[2] ^= 0x10;
                                }
                                if damaged(br, p) {
                                    if s.lose[br] {
                                        continue;
                                    }
                                    damage(&mut b);
                                }
                                if weak_hit(br, p) == Hit::Damaged {
                                    damage(&mut b);
                                }
                                let _ = tx_chan.try_send(b);
                            }
                        }
                    }
                }
                embassy_futures::yield_now().await;
            }
        };
        let trim_task = async {
            let mut trim = DacTrim::new(s.slack_target_us);
            trim.set_air_setpoint((s.air_setpoint_us > 0).then_some(s.air_setpoint_us));
            if let Some(o) = s.trim_offset_ppm {
                trim.seed_offset(o);
            }
            if let Some(o) = s.trim_restored_ppm {
                trim.restore_offset(o);
            }
            if std::env::var("SIM_NO_STEP").is_ok() {
                trim.steps_left = 0;
            }
            let mut next = 500_000u64;
            let mut next_report = (s.report_s * 1e6) as u64;
            // the pack's output hold (`dac_trim_task`): silent from the start until the trim's
            // steps are done (the sink applies its inserted blocks only while held), and again
            // at a resync
            OUTPUT_HOLD.store(true, Relaxed);
            let mut stream_looks = 0u32;
            let mut last_resyncs: Option<u32> = None;
            let mut jump = s.dac_jump;
            loop {
                if let Some((_, frames)) = jump.filter(|j| now() as f64 >= j.0 * 1e6) {
                    drop.set(drop.get() + frames);
                    jump = None;
                }
                if now() >= next {
                    next += (DacTrim::DT * 1e6) as u64;
                    if keep_cycle_counter() {
                        // as the packs' trim tasks: the look's times are not times, so it is not
                        // made (the rate written stays)
                        let _ = take_air_to_take_mean();
                        DAC_SLACK_MIN_CYC.store(i32::MAX, Relaxed);
                        DAC_SLACK_MISSED.store(false, Relaxed);
                        trim.timebase_lost();
                        embassy_futures::yield_now().await;
                        continue;
                    }
                    let air_to_take = take_air_to_take_mean();
                    trim.set_air_to_take(air_to_take);
                    let cyc = DAC_SLACK_MIN_CYC.swap(i32::MAX, Relaxed);
                    let missed = DAC_SLACK_MISSED.swap(false, Relaxed);
                    let sample = if missed { Some(-(BLOCK_US as i32)) } else if cyc != i32::MAX { Some(cyc) } else { None };
                    let po = link.playout();
                    let lead_error = po.lead().map_or(i32::MIN, |l| l as i32 - s.depth as i32);
                    let resyncs = po.resyncs.wrapping_add(po.restarts);
                    if last_resyncs.is_some_and(|r| r != resyncs) {
                        OUTPUT_HOLD.store(true, Relaxed);
                        stream_looks = 0;
                    }
                    last_resyncs = Some(resyncs);
                    let held = OUTPUT_HOLD.load(Relaxed);
                    trim.set_audible(!held);
                    trim.set_rejoins(po.rejoins);
                    let (worst, demand) = trim.look(sample, lead_error, resyncs, trim_ppm.get() as f32);
                    if sample.is_some() {
                        stream_looks += 1;
                    }
                    let stepping = trim.stepping();
                    if held && ((trim.settled() && !stepping) || (stream_looks >= 10 && !stepping) || stream_looks >= 40) {
                        OUTPUT_HOLD.store(false, Relaxed);
                    }
                    drop.set(drop.get() + trim.take_drop_frames());
                    OUT_INSERT_BLOCKS.fetch_add(trim.take_insert_blocks(), Relaxed);
                    if let Some((want, _)) = demand {
                        // the trim's demand every look, as the packs write it (the Pico's master
                        // clock divider, the Teensy's PLL4), not the codec PLL's 31 ppm grid
                        trim_ppm.set(want as f64);
                    }
                    timeline.push(Look {
                        t_s: now() as f64 / 1e6,
                        air_to_take,
                        trim_ppm: trim_ppm.get(),
                        held,
                        concealed: link.concealed.load(Relaxed),
                        arrived_misses: MISS_NEAR_LOG[1].load(Relaxed),
                        part_takes: STREAM_PART_TAKES.load(Relaxed),
                        no_air: AIR_TO_TAKE_NONE.load(Relaxed),
                        resyncs: po.resyncs,
                        skips: po.skips,
                        late_groups: STREAM_LATE_GROUPS.load(Relaxed),
                        offset: trim.bench_state().0,
                        lost: TAKES.with(|t| t.get().0),
                        stale: TAKES.with(|t| t.get().1),
                        decoded: TAKES.with(|t| t.get().2),
                        gated: TAKES.with(|t| t.get().3),
                    });
                    if s.report_s > 0.0 && now() >= next_report {
                        next_report += (s.report_s * 1e6) as u64;
                        trim_log.push(std::format!(
                            "  t {:5.1} s: sample {:?} worst slack {:?} us, lead {:?}, resyncs {} (behind {} dry {} restarts {} rejoins {}), trim {:+.0} ppm, concealed {}",
                            now() as f64 / 1e6, sample, worst, po.lead(), po.resyncs, po.resync_behind, po.resync_dry, po.restarts, po.rejoins, trim_ppm.get(), link.concealed.load(Relaxed)
                        ));
                    }
                }
                embassy_futures::yield_now().await;
            }
        };
        let mut audio_task = pin!(audio_task);
        let mut rest = pin!(embassy_futures::join::join3(dac_task, radio, trim_task));
        let waker = noop_waker();
        let mut cx = Context::from_waker(&waker);
        let mut was_halted = false;
        while now() < end_us {
            // the core held (`Setup::halts_s`): nothing runs on it; the counter stops as it is let go
            let halted = s.halt_us > 0 && s.halts_s.iter().any(|&h| h > 0.0 && now() >= (h * 1e6) as u64 && now() < (h * 1e6) as u64 + s.halt_us);
            if halted {
                was_halted = true;
                NOW.with(|n| n.set(n.get() + STEP_US));
                continue;
            }
            if core::mem::take(&mut was_halted) && s.halt_stops_counter {
                cyc_stop();
            }
            let _ = rest.as_mut().poll(&mut cx);
            // core 0's time this step: the preempting work first, then what the audio task
            // owes; it runs again only once paid up
            let mut left = STEP_US;
            PREEMPT_OWES.with(|o| {
                let d = o.get().min(left);
                o.set(o.get() - d);
                left -= d;
            });
            AUDIO_OWES.with(|o| {
                let d = o.get().min(left);
                o.set(o.get() - d);
                left -= d;
            });
            if left > 0 && AUDIO_OWES.with(|o| o.get()) == 0 {
                let _ = audio_task.as_mut().poll(&mut cx);
            }
            NOW.with(|n| n.set(n.get() + STEP_US));
        }
    }
    OUTPUT_HOLD.store(false, Relaxed);
    OUT_INSERT_BLOCKS.store(0, Relaxed);
    for l in trim_log.iter() {
        std::println!("{l}");
    }
    // what the ring played against the reference, aligned on a block in the steady state
    let played = ring.out.len() / SAMPLES_PER_BLOCK;
    // aligned on a block at 20 s (1 s in a shorter run): past the start's output hold (silent,
    // as on the pack) and its fade-in
    // (with bit errors on the air that block may be a damaged one: the first of the next
    // second's blocks found in the reference)
    let n_first = if played > 3000 * 25 { 3000 * 20 } else { 3000.min(played.saturating_sub(1)) };
    let mut n0 = n_first;
    let mut k0 = None;
    for n in n_first..(n_first + 3000).min(played) {
        let pick = &ring.out[n * SAMPLES_PER_BLOCK..(n + 1) * SAMPLES_PER_BLOCK];
        if pick.iter().all(|&v| v == 0) {
            continue;
        }
        if let Some(k) = (0..reference.len() / SAMPLES_PER_BLOCK).find(|&k| &reference[k * SAMPLES_PER_BLOCK..(k + 1) * SAMPLES_PER_BLOCK] == pick) {
            (n0, k0) = (n, Some(k));
            break;
        }
    }
    let mut mismatched = 0;
    let mut mismatched_at: Vec<u32> = Vec::new();
    let mut air_to_play = (0f64, 0u32);
    let mut atp_all: Vec<f64> = Vec::new();
    let t_end = ring.starts.last().copied().unwrap_or(0.0);
    if let Some(k0) = k0 {
        let off = k0 as isize - n0 as isize;
        for n in n0..played.saturating_sub(4) {
            let k = (n as isize + off) as usize;
            if (k + 1) * SAMPLES_PER_BLOCK > reference.len() {
                break;
            }
            if reference[k * SAMPLES_PER_BLOCK..(k + 1) * SAMPLES_PER_BLOCK] != ring.out[n * SAMPLES_PER_BLOCK..(n + 1) * SAMPLES_PER_BLOCK] {
                mismatched += 1;
                if mismatched_at.len() < 32 {
                    mismatched_at.push(k as u32);
                }
                if std::env::var("SIM_GROUP_DIFF").is_ok() && mismatched <= 12 {
                    // which samples of the block differ, and how they relate to the reference
                    let (rf, out) = (&reference[k * SAMPLES_PER_BLOCK..(k + 1) * SAMPLES_PER_BLOCK], &ring.out[n * SAMPLES_PER_BLOCK..(n + 1) * SAMPLES_PER_BLOCK]);
                    let diff: Vec<usize> = (0..SAMPLES_PER_BLOCK).filter(|&i| rf[i] != out[i]).collect();
                    let part = ring.part_starts.contains(&n);
                    std::println!("mismatch block {k} (ring {n}, part take {part}): samples {:?}\n  ref {:?}\n  out {:?}", diff, rf, out);
                }
            }
            // block k's last bit landed at (k + 1) * BLOCK_US; ring block n started then
            if ring.starts[n] > 10e6 {
                atp_all.push(ring.starts[n] - (k + 1) as f64 * BLOCK_US);
            }
            if ring.starts[n] > t_end - 10e6 {
                air_to_play.0 += ring.starts[n] - (k + 1) as f64 * BLOCK_US;
                air_to_play.1 += 1;
            }
        }
    } else {
        mismatched = played;
    }
    let po = link.playout();
    Run {
        foreign_events: foreign_events.get(),
        muted: audio.rx.stats.muted,
        beacons_at_us: beacons_at_us.take(),
        stats: audio.stats,
        link_concealed: link.concealed.load(Relaxed),
        link_dropped: link.dropped.load(Relaxed),
        resyncs: po.resyncs,
        skips: po.skips,
        redos: core.redos,
        late_groups: ring.late_groups,
        part_writes: ring.part_writes,
        whole_only: STREAM_WHOLE_ONLY.load(Relaxed),
        pipelined: STREAM_PIPELINED.load(Relaxed),
        cascades: STREAM_CASCADES.load(Relaxed),
        other_copy_held: STREAM_OTHER_COPY_HELD.load(Relaxed),
        other_copy_at: SIM_OTHER_COPY_AT.lock().unwrap().clone(),
        mismatched_blocks: mismatched,
        mismatched_at,
        played_blocks: played,
        air_to_play_us: air_to_play.0 / air_to_play.1.max(1) as f64,
        air_to_play_spread: {
            atp_all.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let at = |q: f64| atp_all.get(((atp_all.len() as f64 - 1.0) * q) as usize).copied().unwrap_or(0.0);
            [at(0.0), at(0.01), at(0.99), at(1.0)]
        },
        air_to_task_us: RX_AIR_TO_TASK_SUM.load(Relaxed) as f64 * 16.0 / RX_AIR_N.load(Relaxed).max(1) as f64,
        timeline,
        paired: audio.rx.stats.paired,
        ties: audio.rx.stats.ties,
        tie_seconds: audio.rx.stats.tie_seconds,
        alternates: audio.rx.stats.alternates,
        played_from_b: PLAYED_FROM_B.load(Relaxed),
        tie_played: audio.rx.stats.tie_played,
    }
}

#[test]
fn pack_runtime_on_a_simulated_clock() {
    let base = Setup::BENCH;
    for (name, setup) in [
        ("whole blocks", Setup { stream: false, trim_early: false, ..base }),
        ("streamed early, slack 150", base),
        ("streamed early, slack 250", Setup { slack_target_us: 250, ..base }),
        ("whole blocks, stalls 1/s", Setup { stream: false, trim_early: false, stall_every_ms: 1000, ..base }),
        ("streamed early, slack 150, stalls 1/s", Setup { stall_every_ms: 1000, ..base }),
        ("streamed early, slack 250, stalls 1/s", Setup { slack_target_us: 250, stall_every_ms: 1000, ..base }),
        ("whole blocks, upset", Setup { stream: false, trim_early: false, upset_us: 20_000, ..base }),
        ("streamed early, slack 150, upset", Setup { upset_us: 20_000, ..base }),
        ("streamed early, slack 250, upset", Setup { slack_target_us: 250, upset_us: 20_000, ..base }),
        ("streamed early, slack 150, a bad partial every 1000", Setup { corrupt_partial_every: 1000, ..base }),
        ("streamed early, slack 150, a bad partial every 1000, not pipelined", Setup { corrupt_partial_every: 1000, pipeline: false, ..base }),
    ] {
        std::println!("{name}:");
        let r = run(setup);
        std::println!("  {r:?}");
    }
}

/// The same runs with core 0's costs as the bench measured them, and the bench's reader
/// interval.  With a partial block handed up after every read the bench's streaming build ran
/// its audio task saturated, a whole block ~570 us in the channel before the task saw it and
/// most blocks whole-only (2026-10-01).  Whole blocks here match the bench (~860 us air to first
/// sample).  Not modelled, so the streamed runs are optimistic: the reader reading more often
/// when it hands partials up, other thread-executor tasks (the codec bus at a trim write), the
/// codec PLL writes themselves, and the copies and polls of the channel and the link.
#[test]
fn pack_runtime_with_core0_costs() {
    let base = Setup { core0: Setup::BENCH_CORE0, read_us: 120, jitter_us: 40, ..Setup::BENCH };
    for (name, setup) in [
        ("whole blocks", Setup { stream: false, trim_early: false, ..base }),
        ("streamed early, slack 250, partial every read", Setup { slack_target_us: 250, partial_every_read: true, ..base }),
        ("streamed early, slack 250", Setup { slack_target_us: 250, ..base }),
        ("streamed early, slack 150", base),
        ("streamed early, slack 150, not pipelined", Setup { pipeline: false, ..base }),
        ("streamed early, slack 150, stalls 1/s", Setup { stall_every_ms: 1000, ..base }),
        ("streamed early, slack 150, a bad partial every 1000", Setup { corrupt_partial_every: 1000, ..base }),
        ("streamed early, slack 150, a bad partial every 1000, not pipelined", Setup { corrupt_partial_every: 1000, pipeline: false, ..base }),
        ("whole blocks, checks on the decoder core", Setup { stream: false, trim_early: false, remote_checks: true, ..base }),
        ("streamed early, slack 150, checks on the decoder core", Setup { remote_checks: true, ..base }),
        ("streamed early, slack 150, checks on the decoder core, a bad partial every 1000", Setup { remote_checks: true, corrupt_partial_every: 1000, ..base }),
    ] {
        std::println!("{name}:");
        let r = run(setup);
        std::println!("  {r:?}");
    }
}

/// Diversity (the Teensy pack's second radio, 2026-10-07): two branches with the same blocks,
/// B 40 us behind A (or level).  The receiver keeps both copies of a period and, when they
/// differ, decodes both and plays the better one whole (`Receiver::take_finish`, pairing since
/// 2026-10-10; this test began with the first copy that passed); the pack offers the preferred branch's copy
/// first and streams only its partials, the preferred branch moving on evidence against it
/// (`RxAudio::note_branch`).
///
/// The playback timing is the DAC trim's fixed air-to-take setpoint, as on the pack
/// (`OSRF_PACK_AIR_TAKE_US`): one branch at 300 us, two at 400 -- the Teensy pack's 100 us
/// diversity margin, room for the later branch's copy, so which branch a period comes from never
/// moves the timeline.  Under the margin the later copies miss (two branches at 300 us: 78
/// concealed a minute clean, 119 in the fade run; at 350, 60 and 76).  Asserted, against one
/// clean branch at its setpoint: two clean branches; a fade on A (100 ms lost once a second, or
/// 1 s at 1 s and 11 s); A handing up damaged copies, every 7th period or 300 in a row once a
/// second, B behind or level -- each, from the output coming on, within 25 concealed periods and
/// 10 gated (the start-up hold checked apart, since 2026-10-18: D67), and with air to play (1st
/// to 99th percentile from 10 s) inside 500-600 us: the same timing faded or not.
///
/// Printed, not asserted: A alone losing one period in seven.  The period A lost comes from B
/// whole (its partials are not streamed: when B's first partial lands it cannot yet be told
/// from A's merely being late) and mostly late, so mostly concealed -- beside one branch losing
/// the same periods.
#[test]
fn pack_runtime_two_branches() {
    // the receiver's work on a period's second copy is not charged here (it never was before
    // pairing, 2026-10-10); `pack_runtime_two_branches_paired_cost` prints it charged
    let free = Core0 { pair_us: 0, pair_tag_us: 0, ..Setup::BENCH_CORE0 };
    let base = Setup { core0: free, read_us: 120, jitter_us: 40, remote_checks: true, branch_b: true, b_delay_us: 40, air_setpoint_us: 400, ..Setup::BENCH };
    let one = run(Setup { branch_b: false, air_setpoint_us: 300, ..base });
    std::println!("one branch, clean, setpoint 300 us:\n  {one:?}");
    // Counted from the output coming on (the start-up hold's release, 4.0 s in these runs),
    // with a separate start-up check: PBV R1 (PLATFORM_PLAN D67, Jacob's decision 2026-10-18,
    // "R1 do option 1 for now").  R1's stream stop at a radio switch moved failed takes about
    // within the first second, while the output is held silent: over the burst sweep
    // (`pack_runtime_two_branches_burst_sweep`) 297 failed takes in the hold against 217 before
    // R1 (most in a run 45 against 47), and from the output coming on 0 failed takes and 58 DAC
    // concealments a run, before R1 and with it alike.  Start-up: the output on by 4.5 s (every
    // sweep run 4.0 s; one look of margin) and at most 60 failed takes in the hold (the
    // sweep's most, 45, plus a third).
    let (_, one_after) = one.after_on();
    let near = |r: &Run, name: &str| {
        let on = r.output_on();
        assert!(on.is_some_and(|(t, _, _)| t <= 4.5), "{name}: output on at {on:?} (s, failed takes, concealed by then), not by 4.5 s");
        let (_, held_gated, _) = on.unwrap();
        assert!(held_gated <= 60, "{name}: {held_gated} failed takes in the start-up hold");
        let (gated, concealed) = r.after_on();
        assert!(concealed <= one_after + 25, "{name}: concealed {concealed} from the output on, against one branch's {one_after}");
        assert!(gated <= 10, "{name}: gated {gated} from the output on");
        let [_, lo, hi, _] = r.air_to_play_spread;
        assert!(lo >= 500.0 && hi <= 600.0, "{name}: air to play {lo:.0}..{hi:.0} us (1-99 %) outside 500..600");
    };
    let fade = Setup { damage_every: [300, 0], damage_phase: [3, 0], burst: [true, false], ..base };
    for (name, setup) in [
        ("two branches, clean", base),
        ("two branches, A fades (300 periods lost) once a second", Setup { lose: [true, false], ..fade }),
        ("two branches, A fades for 1 s at 1 s and 11 s", Setup { damage_every: [3000, 0], damage_phase: [1, 0], burst: [true, false], lose: [true, false], ..base }),
        ("two branches, A damages every 7th (handed up), B clean", Setup { damage_every: [7, 0], ..base }),
        ("as above, B level", Setup { damage_every: [7, 0], b_delay_us: 0, ..base }),
        ("two branches, A damages 300 periods once a second (handed up), B clean", fade),
        ("as above, B level", Setup { b_delay_us: 0, ..fade }),
    ] {
        let r = run(setup);
        std::println!("{name}:\n  {r:?}\n  output on, failed takes and concealed by then: {:?}; after: {:?}", r.output_on(), r.after_on());
        near(&r, name);
    }
    for (name, setup) in [
        ("two branches at one branch's setpoint (300 us)", Setup { air_setpoint_us: 300, ..base }),
        ("two branches at 350 us", Setup { air_setpoint_us: 350, ..base }),
        ("two branches, A loses every 7th period", Setup { damage_every: [7, 0], lose: [true, false], ..base }),
        ("one branch losing every 7th period", Setup { branch_b: false, air_setpoint_us: 300, damage_every: [7, 0], lose: [true, false], ..base }),
    ] {
        std::println!("{name}:\n  {:?}", run(setup));
    }
}

/// Diversity under random bit errors on both antennas (independent, as receiver noise is),
/// from 21 s (after the run's alignment block at 20 s; past the first concealed group the output
/// no longer matches the reference bit for bit, the decoder's state, so `mismatched` means
/// nothing here).  One branch against two, the receiver decoding both copies of a period that
/// differ and playing the better (`osrf_audio::check_pair`).  Asserted with the pairing's work
/// not charged (the receiver's logic): two branches fail fewer blocks than one, and their
/// 99th-percentile air to play stays within one branch's plus the 100 us diversity margin
/// (+20).  Bit errors move one branch's timing too (472..750 us at 1e-3, against 472 clean).
#[test]
fn pack_runtime_two_branches_bit_errors() {
    let free = Core0 { pair_us: 0, pair_tag_us: 0, ..Setup::BENCH_CORE0 };
    let base = Setup { core0: free, read_us: 120, jitter_us: 40, remote_checks: true, branch_b: true, b_delay_us: 40, air_setpoint_us: 400, ber_from_s: 21.0, ..Setup::BENCH };
    for ber in [1e-3, 3e-3] {
        let one = run(Setup { branch_b: false, air_setpoint_us: 300, ber: [ber, 0.0], ..base });
        std::println!("BER {ber:.0e}: one branch (setpoint 300 us): {}", brief(&one));
        let two = run(Setup { ber: [ber, ber], ..base });
        std::println!("BER {ber:.0e}: two branches: {}", brief(&two));
        assert!(two.stats.gated < one.stats.gated, "BER {ber}: two branches failed {} against one's {}", two.stats.gated, one.stats.gated);
        let ([_, _, hi1, _], [_, _, hi2, _]) = (one.air_to_play_spread, two.air_to_play_spread);
        assert!(hi2 <= hi1 + 120.0, "BER {ber}: 99th-percentile air to play {hi2:.0} us against one branch's {hi1:.0} + the 100 us margin");
    }
}

fn brief(r: &Run) -> std::string::String {
    let [_, lo, hi, _] = r.air_to_play_spread;
    std::format!("failed blocks {} link concealed {} air to play {lo:.0}..{hi:.0} us", r.stats.gated, r.link_concealed)
}

/// The pairing's work charged (`check_pair`: a paired take's own cost, and a tag per copy whose
/// tag input differs, from the period's reused one-time key) at the RP2350 bench's costs
/// (`Setup::BENCH_CORE0`, 200 MHz; the pairing's own two figures there estimated from the Pico 2
/// cycle counts, not measured) and at the RT1062 pack's ESTIMATED costs
/// (`Setup::rt1062_core0_estimate`: the RP2350's scaled by the clock alone), on the scenarios
/// where both copies keep differing.  Each against one branch at the same costs.  Asserted for
/// the RT1062 at 600 MHz: two branches conceal at the DAC within one branch's +25 and their
/// 99th-percentile air to play stays within one branch's plus the 100 us margin (+20).
/// 2026-10-11 (tag key reused, shortcuts): RP2350 burst on A with B level 101 DAC concealments
/// against one branch's 59 (225 with each tag charged as a whole 63 us check); RT1062 600 MHz
/// 59 against 59.  At 300 MHz two branches' 99th percentile is 644 us against 473 with or
/// without much pairing (the A-every-7th case pairs one period in seven): the two-branch
/// runtime at that clock, not the pairing.  2026-10-11, with the RT1062's pairing cycles
/// measured (17 us + 3.7 us a tag at 600 MHz, not the scaled 3 + 4): 600 MHz conceals 58/59/81/117
/// against one branch's 59/59/91/184 (the four scenarios in order), air to play's 99th percentile
/// 565/564/706/724 us against 470/470/661/691; 300 MHz 58/60/115/295 against 59/59/105/266.
#[test]
fn pack_runtime_two_branches_paired_cost() {
    for (cpu, core0, assert_it) in [
        ("RP2350 200 MHz (bench)", Setup::BENCH_CORE0, false),
        ("RT1062 300 MHz (estimate)", Setup::rt1062_core0_estimate(300.0), false),
        ("RT1062 600 MHz (estimate)", Setup::rt1062_core0_estimate(600.0), true),
    ] {
        let base = Setup { core0, read_us: 120, jitter_us: 40, remote_checks: true, branch_b: true, b_delay_us: 40, air_setpoint_us: 400, ..Setup::BENCH };
        let fade = Setup { damage_every: [300, 0], damage_phase: [3, 0], burst: [true, false], ..base };
        for (name, setup, one_setup) in [
            ("A damages every 7th (handed up), B level", Setup { damage_every: [7, 0], b_delay_us: 0, ..base }, Setup { branch_b: false, air_setpoint_us: 300, ..base }),
            ("A damages 300 periods once a second (handed up), B level", Setup { b_delay_us: 0, ..fade }, Setup { branch_b: false, air_setpoint_us: 300, ..base }),
            ("bit errors 1e-3 on both", Setup { ber: [1e-3, 1e-3], ber_from_s: 21.0, ..base }, Setup { branch_b: false, air_setpoint_us: 300, ber: [1e-3, 0.0], ber_from_s: 21.0, ..base }),
            ("bit errors 3e-3 on both", Setup { ber: [3e-3, 3e-3], ber_from_s: 21.0, ..base }, Setup { branch_b: false, air_setpoint_us: 300, ber: [3e-3, 0.0], ber_from_s: 21.0, ..base }),
        ] {
            let (two, one) = (run(setup), run(one_setup));
            std::println!("{cpu}: {name}: two branches, pairing charged: {} | one branch: {}", brief(&two), brief(&one));
            if assert_it {
                assert!(two.link_concealed <= one.link_concealed + 25, "{cpu} {name}: DAC concealed {} against one branch's {}", two.link_concealed, one.link_concealed);
                let ([_, _, hi1, _], [_, _, hi2, _]) = (one.air_to_play_spread, two.air_to_play_spread);
                assert!(hi2 <= hi1 + 120.0, "{cpu} {name}: 99th-percentile air to play {hi2:.0} us against one branch's {hi1:.0}");
            }
        }
    }
}

/// Streaming follows the link mode (`LinkMode::streams_play`, 2026-10-25): switched at run time
/// standard -> direct -> standard and direct -> standard -> direct (`set_streaming`, between
/// steps, as the Teensy pack at a mode switch), on the Teensy pack's two radios with bit errors
/// 3e-3 on both, its blocks a direct block (the switch's own plan and codec change, muted until
/// the rebuild, is `sim_switch`'s).  The switched runs lose and mismatch no more blocks than
/// the unswitched ones in streaming and whole-only, beyond a small margin: no half-streamed block
/// or stale stream record goes wrong at a switch.
#[test]
/// Streaming follows the link mode (`LinkMode::streams_play`, 2026-10-25), switched at run time
/// (`set_streaming`, between steps, as the Teensy pack after a `PlanChanged`) standard -> direct
/// at 28 s and back at 36 s, and direct -> standard -> direct, on the Teensy pack's two radios,
/// clean and with bit errors 3e-3 on both; the blocks stay direct blocks throughout (the
/// switch's own plan and codec change, muted until the rebuild, is `sim_switch`'s).  Against
/// the same run unswitched (streamed throughout, whole throughout), second by second from 20 s:
/// outside the 2 s after each switch nothing more is concealed and the playout never resyncs
/// (no stale stream record or half-streamed block goes wrong later).  The 2 s after a switch
/// carry its cost, the DAC's place moving between the two regimes' (the trim holds air to take
/// clean ~245 us streamed, ~304 us whole, at the 250 us setpoint), 2026-10-25: into streaming
/// 0 clean and 19-24 blocks concealed at 3e-3; out of streaming 181 clean (the DAC ~60 us
/// early for whole blocks until the trim slews it later) and 0 at 3e-3.  Bounded here at 30
/// and 200.
#[test]
fn pack_runtime_streaming_follows_the_mode_at_run_time() {
    use osrf_link_mode::STANDARD;
    let per_s = |r: &Run| -> Vec<u32> {
        let at = |t: f64| r.timeline.iter().filter(|l| l.t_s <= t).last().map_or(0, |l| l.concealed);
        (20..45).map(|t| at(t as f64 + 1.0) - at(t as f64)).collect()
    };
    for ber in [0.0, 3e-3] {
        let base = Setup { mode: &DIRECT, partials_pause: true, ber: [ber, ber], ber_from_s: 21.0, seconds: 45.0, ..trim_pack(false) };
        let streamed = run(base);
        let whole = run(Setup { stream: false, trim_early: false, ..base });
        let line = |r: &Run| std::format!("mismatched {} DAC concealed {} resyncs {} redos {} | per s from 20 s {:?}", r.mismatched_blocks, r.link_concealed, r.resyncs, r.redos, per_s(r));
        std::println!("BER {ber:e} streamed throughout: {}\nBER {ber:e} whole throughout: {}", line(&streamed), line(&whole));
        let (ps, pw) = (per_s(&streamed), per_s(&whole));
        for (name, modes) in [
            ("standard, direct 28-36 s, standard", &[(0.0, &STANDARD), (28.0, &DIRECT), (36.0, &STANDARD)][..]),
            ("direct, standard 28-36 s, direct", &[(28.0, &STANDARD), (36.0, &DIRECT)][..]),
        ] {
            let r = run(Setup { stream_modes: modes, ..base });
            std::println!("BER {ber:e} {name}: {}", line(&r));
            assert_eq!(r.resyncs, 0, "{name}: playout resyncs");
            let p = per_s(&r);
            for &(at, mode) in modes.iter().filter(|m| m.0 >= 20.0) {
                let k = at as usize - 20;
                let cost: u32 = p[k..k + 2].iter().sum::<u32>().saturating_sub(ps[k..k + 2].iter().zip(&pw[k..k + 2]).map(|(a, b)| *a.max(b)).sum());
                let most = if mode.streams_play() { 30 } else { 200 };
                std::println!("  switch at {at} s to {}: {cost} blocks concealed beyond the unswitched runs'", mode.name);
                assert!(cost <= most, "BER {ber:e} {name}: the switch at {at} s cost {cost} blocks");
            }
            for (k, &n) in p.iter().enumerate() {
                if modes.iter().any(|m| m.0 >= 20.0 && k + 20 >= m.0 as usize && k + 20 < m.0 as usize + 2) {
                    continue;
                }
                assert!(n <= ps[k].max(pw[k]) + 1, "BER {ber:e} {name}: {n} blocks concealed in second {} (unswitched {} / {})", k + 20, ps[k], pw[k]);
            }
        }
    }
}

/// Debugging aid, not run by default: one streamed run with the runtime's trace, printing the
/// trace around the first mismatched blocks.
#[test]
#[ignore]
fn pack_runtime_trace_mismatches() {
    SIM_TRACE.lock().unwrap().clear();
    let base = Setup { core0: Setup::BENCH_CORE0, read_us: 120, jitter_us: 40, seconds: 10.0, ..Setup::BENCH };
    let setup = match std::env::var("SIM_SCENARIO").as_deref() {
        Ok("remote_whole") => Setup { stream: false, trim_early: false, remote_checks: true, ..base },
        Ok("remote_bad") => Setup { remote_checks: true, corrupt_partial_every: 1000, ..base },
        Ok("part60") => Setup { remote_checks: true, slack_target_us: std::env::var("SIM_TARGET").ok().and_then(|v| v.parse().ok()).unwrap_or(60), seconds: 20.0, ..base },
        Ok("part") => Setup { slack_target_us: 250, seconds: 20.0, ..base },
        Ok("startup") => Setup { remote_checks: true, seconds: 90.0, report_s: 5.0, ..base },
        Ok("startup_1s") => Setup { remote_checks: true, seconds: 30.0, report_s: 0.5, first_late_us: 600.0, ..base },
        Ok("startup_whole") => Setup { stream: false, trim_early: false, seconds: 90.0, report_s: 5.0, ..base },
        _ => base,
    };
    let r = run(setup);
    std::println!("{r:?}\nmismatched at {:?}", r.mismatched_at);
    let t = SIM_TRACE.lock().unwrap();
    if let Ok(w) = std::env::var("SIM_TRACE_WINDOW") {
        let (a, b) = w.split_once('-').unwrap();
        let (a, b): (u64, u64) = (a.parse().unwrap(), b.parse().unwrap());
        for l in t.iter() {
            let ts: u64 = l.split_whitespace().next().unwrap().parse().unwrap();
            if ts >= a && ts <= b {
                std::println!("{l}");
            }
        }
        return;
    }
    for &k in r.mismatched_at.iter().take(3) {
        let tags = [std::format!("p{} ", k), std::format!("p{} ", k - 1), std::format!("p{} ", k + 1)];
        std::println!("--- around p{k}");
        for l in t.iter().filter(|l| tags.iter().any(|g| l.contains(g.as_str()) || l.ends_with(&g[..g.len() - 1]))) {
            std::println!("{l}");
        }
    }
}

/// Both radios losing the same isolated periods (every 250th, every 1000th: losses diversity
/// cannot cover), and one radio alone losing them: the period after each loss streams and makes
/// its take, so only the lost periods are concealed and the latency stays the clean run's.
/// Until 2026-10-13 the decode cursor took a lost period only once a later whole block came,
/// the period after it went whole after its arrival and missed its take, and the trim's slack
/// guard slowed the DAC for each such miss: two branches (setpoint 250 us) 719 us (every
/// 250th) and 636 us (every 1000th) of air to play against 420 clean, one branch (150 us) 608
/// and 540 against 306; now 465 / 427 and 367 / 334, with no period concealed at the DAC
/// besides the lost ones and the start's (29 and 57 before, two branches, 60 s).
#[test]
fn pack_runtime_isolated_losses() {
    let two = Setup { core0: Setup::rt1062_core0_estimate(600.0), read_us: 120, jitter_us: 40, remote_checks: true, branch_b: true, b_delay_us: 70, air_setpoint_us: 250, ..Setup::BENCH };
    let one = Setup { branch_b: false, air_setpoint_us: 150, ..two };
    for (name, base) in [("two branches", two), ("one branch", one)] {
        let clean = run(base);
        std::println!("{name}, clean:\n  {clean:?}");
        for every in [250, 1000] {
            let r = run(Setup { damage_every: [every, every], lose: [true, true], ..base });
            std::println!("{name}, every {every}th period lost:\n  {r:?}");
            let extra = r.link_concealed as i64 - r.stats.concealed as i64 - clean.link_concealed as i64;
            assert!(extra <= 5, "{name}, every {every}th lost: {extra} periods concealed at the DAC besides the lost ones");
            assert!(
                r.air_to_play_us <= clean.air_to_play_us + 80.0,
                "{name}, every {every}th lost: air to play {:.0} us against {:.0} clean",
                r.air_to_play_us,
                clean.air_to_play_us
            );
        }
    }
}

/// The bench's fade protocol (bench_20261013): the Teensy pack (two branches, setpoint 250 us,
/// the RT1062's estimated costs, `standard` unless `SIM_MODE=direct`) on a clean rack; the rack
/// restarts onto its fade image (off `off1`), fades 200 ms on / 200 ms off on both antennas,
/// then restarts onto its plain image (off `off2`).
fn bench_fade_setup(mode: &'static LinkMode) -> Setup {
    Setup {
        core0: Setup::rt1062_core0_estimate(600.0),
        read_us: 120,
        jitter_us: 40,
        remote_checks: true,
        branch_b: true,
        b_delay_us: 70,
        air_setpoint_us: 250,
        mode,
        seconds: 75.0,
        fade: Some(Fade { from_s: 18.0, to_s: 40.0, on_ms: 200.0, off_ms: 200.0 }),
        rack_off: [(10.0, 18.0), (40.0, 48.0)],
        ..Setup::BENCH
    }
}

/// One row a second of a run's timeline, as `tools/pack_stats.py` prints the bench's.
fn print_timeline(r: &Run) {
    std::println!("   t s  air-to-take  concealed  arrived-miss  part  no-air  trim  resyncs skips held  fit  | lost stale decoded");
    let mut prev: Option<Look> = None;
    for w in r.timeline.chunks(2) {
        let l = *w.last().unwrap();
        let p = prev.unwrap_or(Look { concealed: 0, arrived_misses: 0, part_takes: 0, no_air: 0, lost: 0, stale: 0, decoded: 0, gated: 0, ..l });
        let air: Vec<i32> = w.iter().filter_map(|x| x.air_to_take).collect();
        let air = if air.is_empty() { std::string::String::from("-") } else { std::format!("{}", air.iter().sum::<i32>() / air.len() as i32) };
        std::println!(
            "{:6.1} {:>12} {:>10} {:>13} {:>5} {:>7} {:+5.0} {:>8} {:>5} {:>5} {} | {} {} {}",
            l.t_s,
            air,
            l.concealed - p.concealed,
            l.arrived_misses - p.arrived_misses,
            l.part_takes - p.part_takes,
            l.no_air - p.no_air,
            l.trim_ppm,
            l.resyncs,
            l.skips,
            w.iter().any(|x| x.held),
            l.offset.map_or(std::string::String::from("-"), |o| std::format!("{o:+.1}")),
            l.lost - p.lost,
            l.stale - p.stale,
            l.decoded - p.decoded
        );
        prev = Some(l);
    }
}

/// Debugging aid, not run by default: the bench's fade protocol, printed a second a row.
#[test]
#[ignore]
fn pack_runtime_bench_fade_protocol() {
    let mode = if std::env::var("SIM_MODE").as_deref() == Ok("direct") { &DIRECT } else { &osrf_link_mode::STANDARD };
    SIM_TRACE.lock().unwrap().clear();
    let r = run(bench_fade_setup(mode));
    std::println!("{r:?}");
    print_timeline(&r);
    if let Ok(w) = std::env::var("SIM_TRACE_WINDOW") {
        let (a, b) = w.split_once('-').unwrap();
        let (a, b): (u64, u64) = (a.parse().unwrap(), b.parse().unwrap());
        for l in SIM_TRACE.lock().unwrap().iter() {
            let ts: u64 = l.split_whitespace().next().unwrap().parse().unwrap();
            if ts >= a && ts <= b {
                std::println!("{l}");
            }
        }
    }
}

/// Seconds from `from_s` until the pack plays cleanly for good (to the run's end, at least
/// 10 s of it): the output heard, no period concealed at the DAC, and each look's air to take
/// within 40 us of `setpoint_us` (none missing: a take before its block's arrival has no air
/// time).  `None`: never.
fn clean_from(r: &Run, from_s: f64, setpoint_us: i32) -> Option<f64> {
    let ok = |w: &[Look]| w[1].concealed == w[0].concealed && !w[1].held && w[1].air_to_take.is_some_and(|a| (a - setpoint_us).abs() <= 40);
    let looks: Vec<&[Look]> = r.timeline.windows(2).filter(|w| w[1].t_s > from_s).collect();
    let mut start = None;
    for w in looks.iter() {
        if ok(w) {
            start.get_or_insert(w[1].t_s);
        } else {
            start = None;
        }
    }
    let end = r.timeline.last()?.t_s;
    start.filter(|&s| end - s >= 10.0).map(|s| s - from_s)
}

/// Rapid fades on both radios at once (the rack's fade emulator, PA 117 / 0 every 200 ms;
/// diversity cannot cover them): a fifth of the air of 25 s lost in 200 ms gaps, the Teensy
/// pack's two branches at the 250 us setpoint.  Until 2026-10-13 the decode cursor took each
/// gap's ~600 lost periods one lost take and concealment at a time, ~25 ms per gap (the sink
/// side's queue, which drops them as stale, has room for 8 a period); the blocks after the gap
/// waited, missed their takes, and the trim's slack guard held the DAC at -68 ppm: `standard`
/// 846 timing misses a second, air to take up to 1124 us (258 clean), a playout skip and a
/// resync.  Now the sub-band codecs' lost periods the sink side has played are passed over with
/// no take, and the period after a gap streams from its first partials: asserted, under 1
/// timing miss a second, no skip or resync, air to take within 130 us of the clean run's
/// (2026-10-13: 0.2 a second, 343 us).  The first pass-over tried (not kept: lost periods up to
/// the one due next, the period after a gap still whole) gave 0.6 and 377 us.  `direct` (full
/// band) still takes each lost period, its concealment moving its decoder's state: printed,
/// not asserted (845 timing misses a second, 1297 us, as before).  The margin was 100 us until
/// 2026-10-15: with the fades from 5, 8, 10, 12 or 15 s (`SIM_FADE_FROM`) the tree before the
/// fast start peaked at 338-359 us against its clean 256 (+103 from 10 s, over it), the fast
/// start at 344-373 against 244 -- the clean run lands anywhere in the trim's +-10 us band, and
/// the peaks are the slack guard's -67 ppm look after a miss, a few us apart.  The ramp this
/// guards against was +860 us.
#[test]
fn pack_runtime_fades_on_both_radios() {
    let fade = Fade { from_s: std::env::var("SIM_FADE_FROM").ok().and_then(|v| v.parse().ok()).unwrap_or(5.0), to_s: 30.0, on_ms: 200.0, off_ms: 200.0 };
    for (name, mode, assert_it) in [("standard", &osrf_link_mode::STANDARD, true), ("direct", &DIRECT, false)] {
        let base = Setup { seconds: 35.0, fade: None, rack_off: [(0.0, 0.0); 2], ..bench_fade_setup(mode) };
        let clean = run(base);
        let r = run(Setup { fade: Some(fade), ..base });
        if std::env::var("SIM_PRINT").is_ok() {
            print_timeline(&r);
        }
        let in_fades = |l: &&Look| l.t_s > 10.0 && l.t_s <= 30.0;
        let (first, last) = (r.timeline.iter().find(in_fades).unwrap(), r.timeline.iter().filter(in_fades).last().unwrap());
        let misses_per_s = (last.arrived_misses - first.arrived_misses) as f64 / (last.t_s - first.t_s);
        let worst_air = r.timeline.iter().filter(in_fades).filter_map(|l| l.air_to_take).max().unwrap_or(0);
        let clean_air = clean.timeline.iter().filter(in_fades).filter_map(|l| l.air_to_take).max().unwrap_or(0);
        let low_trim = r.timeline.iter().filter(in_fades).map(|l| l.trim_ppm).fold(f64::MAX, f64::min);
        std::println!(
            "{name}: fades 10-30 s: {misses_per_s:.1} timing misses/s, air to take at most {worst_air} us (clean {clean_air}), trim down to {low_trim:+.0} ppm, skips {} resyncs {} (clean {})",
            r.skips,
            r.resyncs,
            clean.resyncs
        );
        if assert_it {
            assert!(misses_per_s < 1.0, "{name}: {misses_per_s:.1} timing misses a second in the fades");
            assert!(worst_air <= clean_air + 130, "{name}: air to take {worst_air} us in the fades against {clean_air} clean");
            assert!(r.skips == 0 && r.resyncs == clean.resyncs, "{name}: skips {} resyncs {} (clean {})", r.skips, r.resyncs, clean.resyncs);
        }
    }
}

/// A rack restart (reflash or power cycle): 8 s with nothing on the air, then the rack's stream
/// from period 0 with fresh encoders, on a clean link and after 22 s of the fades above (the
/// bench's protocol: fade image, then the plain one).  The playout starts over on the new
/// numbering, the decode cursor follows it, the trim steps the air-to-take time back to its
/// setpoint with the output held, and the pack plays cleanly again.  Asserted for `standard`:
/// clean (`clean_from`) within 12 s of the air's return either way (2026-10-13: 5.5 s and
/// 9 s, as before the fade fix).  The pass-over tried first (not kept) took 12.5 s after the
/// fades here, and left the bench's pack without takes ~90 s after the plain image came back:
/// its fades had driven the trim to +78..+86 ppm, which ran the DAC ahead of the arrivals until
/// no take had an air time, and the trim, blind to it, held the clocks' difference with the
/// takes early (the slack band counts a miss as no slack: ~4 ppm toward later).
#[test]
fn pack_runtime_rack_restart() {
    for (name, mode, assert_it) in [("standard", &osrf_link_mode::STANDARD, true), ("direct", &DIRECT, false)] {
        let protocol = bench_fade_setup(mode);
        let plain = Setup { fade: None, rack_off: [(10.0, 18.0), (0.0, 0.0)], seconds: 45.0, ..protocol };
        for (what, setup, back_s) in [("on a clean link", plain, 18.0), ("after the fades", protocol, 48.0)] {
            let r = run(setup);
            let t = clean_from(&r, back_s, setup.air_setpoint_us);
            let after: Vec<&Look> = r.timeline.iter().filter(|l| l.t_s > back_s + 15.0).collect();
            let (a, z) = (after[0], after[after.len() - 1]);
            std::println!(
                "{name}, rack restart, {what}: clean {t:?} s after the air came back; skips {} resyncs {}; from 15 s on, takes in part {} and with no air time {}",
                r.skips,
                r.resyncs,
                z.part_takes - a.part_takes,
                z.no_air - a.no_air
            );
            if assert_it {
                assert!(t.is_some_and(|t| t <= 12.0), "{name}, rack restart, {what}: clean {t:?} s after the air came back");
            }
        }
    }
}

/// When the output was last held (s): the start, a resync's steps, or the trap's resyncs.
fn last_held_s(r: &Run) -> f64 {
    r.timeline.iter().filter(|l| l.held).map(|l| l.t_s).fold(0.0, f64::max)
}

/// Asserts a run of `trim_pack` recovered: from `from_s` on no resync and the output never
/// held, the fitted clocks' difference within 2 ppm of the crystal's, and no more periods
/// concealed than `most`.
fn assert_recovered(r: &Run, from_s: f64, crystal_ppm: f64, most: u32, what: &str) {
    let t = trim_tail(r, from_s);
    assert!(t.resyncs == 0 && t.held == 0, "{what}: from {from_s} s, {} resyncs and {} looks held", t.resyncs, t.held);
    assert!(t.fit.is_some_and(|f| (f as f64 - crystal_ppm).abs() <= 2.0), "{what}: clocks' difference fitted {:?} ppm, the crystal {crystal_ppm:+}", t.fit);
    assert!(t.concealed <= most, "{what}: {} periods concealed from {from_s} s (at most {most})", t.concealed);
}

/// The audio task held once every in-band beacon window while it handles the beacon (bench B1,
/// 2026-10-14): format 3's pack built a block plan, two BCH generators from scratch, at every
/// verified beacon (~300 us on the RP2350, estimated from the host's ratio to a tag check, not
/// measured; f8c4b34c made it a table lookup).  On the bench the Pico 2 pack's trim sat at
/// +137..+145 ppm, the playout resynced every ~6.5 s and 300-450 periods a second missed.
///
/// The trap was the trim's clock fit, not the hold: every look had a miss (the period after a
/// hold), and a look with a miss gave the fit no sample, so it fitted the few looks between,
/// taken as consecutive when seconds apart; the wrong difference (-103 ppm at +8 ppm, here)
/// then outlived every resync, whose misses came back before the fit had its 8 looks again.  Until 2026-10-14 a 300 us hold here pinned the trim at
/// +98..+125 ppm with 5 resyncs and 10-12 thousand periods concealed in the last 30 s (Pico 2 pack;
/// 250 us at -8 ppm likewise).  Now (the fit on each sample's own look, misses counted while
/// their mean is clear of the air, a plainly wrong difference replaced on 2 s of looks):
/// asserted for both packs (`trim_pack`) at 40 us (about a tag check and the cheap plan) and
/// 300 us, crystals +-8 ppm: from 20 s no resync and nothing held, the clocks' difference
/// fitted within 2 ppm, and at most 100 periods concealed in the 40 s (2026-10-14: Pico 2 pack
/// 50 / 58 at 40 us and 59 / 45 at 300 us -- it misses at the 315 us setpoint with these
/// costs with no hold too, 45 in the last 30 s; the Teensy pack 0 / 0 and 33 / 33).  The hold's misses themselves
/// remain: the slack guard moves the timeline later after each (air to take ~640 us with
/// 300 us on the Pico 2 pack) and the setpoint pulls it back.
#[test]
fn pack_runtime_beacon_hold() {
    for pico in [true, false] {
        let base = trim_pack(pico);
        let name = if pico { "Pico 2" } else { "Teensy" };
        for (hold, ppm) in [(40u64, 8.0), (40, -8.0), (300, 8.0), (300, -8.0)] {
            let r = run(Setup { beacon_hold_us: hold, crystal_ppm: ppm, ..base });
            std::println!("{name}, beacon hold {hold:3} us, crystal {ppm:+} ppm: held last at {:.1} s; from 20 s: {:?}", last_held_s(&r), trim_tail(&r, 20.0));
            assert_recovered(&r, 20.0, ppm, 100, &std::format!("{name}, beacon hold {hold} us, crystal {ppm:+} ppm"));
        }
    }
}

/// A clocks' difference fitted wrong from the start (+-140 ppm, where the Pico 2 pack's early
/// fits landed on bench B1, 2026-10-14), with no hold, alone and with a rack restart (off 10 to
/// 18 s), crystals +-8 ppm, on both packs.  Until 2026-10-14 -140 ppm was never unlearned: the
/// trim held +136..+155 ppm, resynced every ~6 s and concealed 3-15 thousand periods in the last
/// 30 s, whatever the pack (the misses came back before the fit had its 8 looks); +140 ppm was,
/// the Teensy pack clean after 31 s.  Asserted:
/// from 30 s (40 s with the restart) as `pack_runtime_beacon_hold` (2026-10-14: Pico 2 pack 38-45
/// concealed, as its clean run; Teensy pack 0), and the Teensy pack clean (`clean_from`) within
/// 30 s of its start or of the air's return (11.5-24.5 s from the start; after the restart 5.5 s,
/// as with no wrong fit, or 12.5-26.5 s when -140 ppm had not been unlearned by the time the air
/// went: the DAC ran ahead of every arrival, so no take had an air time to fit, until the
/// playout resynced).
#[test]
fn pack_runtime_wrong_clock_fit() {
    for pico in [true, false] {
        let base = trim_pack(pico);
        let name = if pico { "Pico 2" } else { "Teensy" };
        for ppm in [8.0, -8.0] {
            for (seed, off) in [(140.0, false), (-140.0, false), (140.0, true), (-140.0, true)] {
                let rack_off = if off { [(10.0, 18.0), (0.0, 0.0)] } else { [(0.0, 0.0); 2] };
                let r = run(Setup { crystal_ppm: ppm, trim_offset_ppm: Some(seed), rack_off, ..base });
                let back = if off { 18.0 } else { 0.0 };
                let clean = clean_from(&r, back, base.air_setpoint_us);
                let what = std::format!("{name}, crystal {ppm:+} ppm, fit {seed:+} ppm at the start{}", if off { ", rack off 10-18 s" } else { "" });
                let from = if off { 40.0 } else { 30.0 };
                std::println!("{what}: held last at {:.1} s, clean {clean:?} s; from {from} s: {:?}", last_held_s(&r), trim_tail(&r, from));
                assert_recovered(&r, from, ppm, 100, &what);
                if !pico {
                    assert!(clean.is_some_and(|t| t <= 30.0), "{what}: clean {clean:?} s");
                }
            }
        }
    }
}

/// The two packs as the trim-recovery tests run them: the Pico 2 pack (one branch, the bench's
/// RP2350 costs, setpoint 315 us, the DAC's first block 700 us late, as bench B1) and the
/// Teensy pack (two branches 70 us apart, the RT1062's estimated costs at 600 MHz, checks on
/// the decoder core, setpoint 250 us); both `standard`.
fn trim_pack(pico: bool) -> Setup {
    let s = Setup { read_us: 120, jitter_us: 40, mode: &osrf_link_mode::STANDARD, seconds: 60.0, ..Setup::BENCH };
    if pico {
        Setup { core0: Setup::BENCH_CORE0, air_setpoint_us: 315, first_late_us: 700.0, ..s }
    } else {
        Setup { core0: Setup::rt1062_core0_estimate(600.0), remote_checks: true, branch_b: true, b_delay_us: 70, air_setpoint_us: 250, ..s }
    }
}

/// From `from_s` to the end: periods concealed, playout resyncs, looks held, the trim's range
/// (ppm), the fitted clocks' difference at the end, and the mean air to take (us).
struct TrimTail {
    concealed: u32,
    resyncs: u32,
    held: usize,
    trim: (f64, f64),
    fit: Option<f32>,
    air: i32,
}
fn trim_tail(r: &Run, from_s: f64) -> TrimTail {
    let late: Vec<&Look> = r.timeline.iter().filter(|l| l.t_s > from_s).collect();
    let (a, z) = (late[0], late[late.len() - 1]);
    let air: Vec<i32> = late.iter().filter_map(|l| l.air_to_take).collect();
    TrimTail {
        concealed: z.concealed - a.concealed,
        resyncs: z.resyncs - a.resyncs,
        held: late.iter().filter(|l| l.held).count(),
        trim: (late.iter().map(|l| l.trim_ppm).fold(f64::MAX, f64::min), late.iter().map(|l| l.trim_ppm).fold(f64::MIN, f64::max)),
        fit: z.offset,
        air: air.iter().sum::<i32>() / air.len().max(1) as i32,
    }
}
impl core::fmt::Debug for TrimTail {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "concealed {} resyncs {} held looks {} trim {:+.0}..{:+.0} ppm fit {} air to take {} us",
            self.concealed,
            self.resyncs,
            self.held,
            self.trim.0,
            self.trim.1,
            self.fit.map_or(std::string::String::from("-"), |o| std::format!("{o:+.1}")),
            self.air
        )
    }
}

/// Debugging aid, not run by default: the trim-recovery scenarios on both packs, a row each
/// (when the pack first plays cleanly for good, `clean_from`, and from 30 s on).
#[test]
#[ignore]
fn pack_runtime_trim_recovery_table() {
    for pico in [true, false] {
        let base = trim_pack(pico);
        let name = if pico { "Pico 2" } else { "Teensy" };
        for ppm in [8.0, -8.0] {
            for (what, setup) in [
                ("clean", base),
                ("beacon hold 150 us", Setup { beacon_hold_us: 150, ..base }),
                ("beacon hold 250 us", Setup { beacon_hold_us: 250, ..base }),
                ("beacon hold 300 us", Setup { beacon_hold_us: 300, ..base }),
                ("fit seeded +140 ppm", Setup { trim_offset_ppm: Some(140.0), ..base }),
                ("fit seeded -140 ppm", Setup { trim_offset_ppm: Some(-140.0), ..base }),
                ("fit seeded +140, hold 300 us", Setup { trim_offset_ppm: Some(140.0), beacon_hold_us: 300, ..base }),
                ("rack off 10-18 s", Setup { rack_off: [(10.0, 18.0), (0.0, 0.0)], ..base }),
                ("fit seeded +140, rack off 10-18 s", Setup { trim_offset_ppm: Some(140.0), rack_off: [(10.0, 18.0), (0.0, 0.0)], ..base }),
            ] {
                let r = run(Setup { crystal_ppm: ppm, ..setup });
                let back = if setup.rack_off[0].1 > 0.0 { setup.rack_off[0].1 } else { 0.0 };
                std::println!("{name} {ppm:+} ppm, {what}: clean {:?} s | from 30 s: {:?}", clean_from(&r, back, setup.air_setpoint_us), trim_tail(&r, 30.0));
            }
        }
    }
}

/// Debugging aid, not run by default: one run of a pack (`trim_pack`: the Pico 2 pack, or the
/// Teensy pack with `SIM_PACK=teensy`) printed a second a row; `SIM_HOLD` (us), `SIM_PPM` (the
/// crystal), `SIM_OFFSET` (a fitted clocks' difference to start with), `SIM_SETPOINT`,
/// `SIM_RACK_OFF` (s, 8 s off), `SIM_FIRST_LATE` (us, the DAC's phase at the start),
/// `SIM_GAP_S` (s out of range from 20 s), `SIM_REPORT_S` (the trim's state every so many s)
/// and `SIM_SECONDS` set it.
#[test]
#[ignore]
fn pack_runtime_trim_timeline() {
    let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<f64>().ok());
    let base = trim_pack(std::env::var("SIM_PACK").as_deref() != Ok("teensy"));
    let r = run(Setup {
        air_setpoint_us: env("SIM_SETPOINT").map_or(base.air_setpoint_us, |v| v as i32),
        seconds: env("SIM_SECONDS").unwrap_or(60.0),
        beacon_hold_us: env("SIM_HOLD").unwrap_or(0.0) as u64,
        crystal_ppm: env("SIM_PPM").unwrap_or(8.0),
        trim_offset_ppm: env("SIM_OFFSET").map(|v| v as f32),
        rack_off: [env("SIM_RACK_OFF").map_or((0.0, 0.0), |t| (t, t + 8.0)), (0.0, 0.0)],
        first_late_us: base.first_late_us + env("SIM_FIRST_LATE").unwrap_or(0.0),
        fade: env("SIM_GAP_S").map(|g| Fade { from_s: 20.0, to_s: 20.0 + g, on_ms: 0.0, off_ms: 1e9 }),
        report_s: env("SIM_REPORT_S").unwrap_or(0.0),
        dac_jump: std::env::var("SIM_JUMP").ok().map(|v| {
            let (a, b) = v.split_once(':').unwrap();
            (a.parse().unwrap(), b.parse().unwrap())
        }),
        ..base
    });
    std::println!("{r:?}");
    print_timeline(&r);
}

/// How quickly a pack is heard again, and how cleanly (`lock_report`): from `back_s` (the
/// start, or the air's return) to the first look heard (not held) with nothing concealed in it;
/// then to `back_s + 60` s, while heard: periods concealed, late groups, timing misses, and the
/// playout's resyncs and the looks held again; and over the run's last 20 s the mean air to
/// take and periods concealed (the steady state).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Lock {
    pub out_s: Option<f64>,
    pub heard_concealed: u32,
    pub heard_late_groups: u32,
    pub heard_misses: u32,
    pub resyncs: u32,
    pub held_again: usize,
    pub steady_air: i32,
    pub steady_concealed: u32,
}
pub(crate) fn lock_report(r: &Run, back_s: f64) -> Lock {
    let end = (back_s + 60.0).min(r.timeline.last().map_or(0.0, |l| l.t_s));
    let w: Vec<&[Look]> = r.timeline.windows(2).filter(|w| w[1].t_s > back_s && w[1].t_s <= end).collect();
    let out = w.iter().find(|w| !w[1].held && w[1].concealed == w[0].concealed).map(|w| w[1].t_s);
    let heard: Vec<&&[Look]> = w.iter().filter(|w| out.is_some_and(|o| w[1].t_s > o) && !w[1].held).collect();
    let sum = |f: &dyn Fn(&Look) -> u32| heard.iter().map(|w| f(&w[1]) - f(&w[0])).sum::<u32>();
    let t_end = r.timeline.last().map_or(0.0, |l| l.t_s);
    let tail: Vec<&Look> = r.timeline.iter().filter(|l| l.t_s > t_end - 20.0).collect();
    let air: Vec<i32> = tail.iter().filter_map(|l| l.air_to_take).collect();
    Lock {
        out_s: out.map(|o| o - back_s),
        heard_concealed: sum(&|l| l.concealed),
        heard_late_groups: sum(&|l| l.late_groups),
        heard_misses: sum(&|l| l.arrived_misses),
        resyncs: w.last().map_or(0, |l| l[1].resyncs) - w.first().map_or(0, |l| l[0].resyncs),
        held_again: w.iter().filter(|w| out.is_some_and(|o| w[1].t_s > o) && w[1].held).count(),
        steady_air: air.iter().sum::<i32>() / air.len().max(1) as i32,
        steady_concealed: tail.last().unwrap().concealed - tail.first().unwrap().concealed,
    }
}

/// The fast-lock scenarios (`pack_runtime_fast_lock_table`, `pack_runtime_fast_lock`): a cold
/// boot (the air there from 0 s, the DAC's first block `first_late_us` later than its take,
/// three phases), a rack restart (off 10 to 18 s), and the pack out of range (both antennas,
/// the rack running on) for 2 s and 10 s from 20 s.  Each with when the air came back.
pub(crate) fn fast_lock_scenarios(base: Setup, ppm: f64) -> Vec<(std::string::String, Setup, f64)> {
    let mut v = Vec::new();
    for late in [0.0, 120.0, 240.0] {
        v.push((std::format!("cold boot, DAC phase +{late:.0} us"), Setup { crystal_ppm: ppm, first_late_us: base.first_late_us + late, seconds: 60.0, ..base }, 0.0));
    }
    v.push((std::string::String::from("rack restart (off 10-18 s)"), Setup { crystal_ppm: ppm, rack_off: [(10.0, 18.0), (0.0, 0.0)], seconds: 78.0, ..base }, 18.0));
    for len in [2.0, 10.0] {
        let fade = Fade { from_s: 20.0, to_s: 20.0 + len, on_ms: 0.0, off_ms: 1e9 };
        v.push((std::format!("out of range {len:.0} s at 20 s"), Setup { crystal_ppm: ppm, fade: Some(fade), seconds: 20.0 + len + 60.0, ..base }, 20.0 + len));
    }
    v
}

fn lock_row(name: &str, ppm: f64, what: &str, l: &Lock) -> std::string::String {
    std::format!(
        "{name:6} {ppm:+3.0} ppm {what:30}: heard after {:>5} s | heard, 60 s: concealed {:3} late groups {:3} misses {:3} resyncs {} held again {:2} | last 20 s: air {} us concealed {}",
        l.out_s.map_or(std::string::String::from("never"), |o| std::format!("{o:.1}")),
        l.heard_concealed,
        l.heard_late_groups,
        l.heard_misses,
        l.resyncs,
        l.held_again,
        l.steady_air,
        l.steady_concealed
    )
}

/// How soon a pack is heard (`lock_report`), and how cleanly, after a cold boot, a rack restart
/// and the pack out of range (`fast_lock_scenarios`).  Until 2026-10-15 (the tree at 272eccbe,
/// `pack_runtime_fast_lock_table`) the Teensy pack was heard 4.5-11.5 s after a cold boot at
/// +-8 ppm and 4.5-22.5 s at +-40 ppm, depending on where the DAC's first block fell (one, two
/// or three rounds of 3.5 s: insert, drop, check), 5.5 s after a rack restart, and 5.5 s after
/// 2 s or 10 s out of range (the far run restarted the playout on the same stream, and the
/// output was held for the steps); the Pico 2 pack 8-15 s, 9.5-13 s and 9-9.5 s.  Asserted
/// now, the Teensy pack (2026-10-15 in brackets): heard within 4.5 s of a cold boot at +-8 ppm
/// (3-4 s) and 7 s at -40 (3-4 s), 4 s after a rack restart (3 s), 1.5 s after the air comes
/// back from out of range (1 s, the look) with no resync and no hold; nothing concealed and no
/// late group once heard; no resync after a start; and the last 20 s at the setpoint (+-15 us).
/// The Pico 2 pack (it conceals ~1 period a second at its setpoint with these costs anyway):
/// heard within 6.5 s of a cold boot (5 s) and 1.5 s after out of range (1 s), no resync.
#[test]
fn pack_runtime_fast_lock() {
    let check = |pico: bool, ppm: f64, what: &str, setup: Setup, back: f64, within: f64| {
        let r = run(setup);
        let l = lock_report(&r, back);
        let name = if pico { "Pico 2" } else { "Teensy" };
        std::println!("{}", lock_row(name, ppm, what, &l));
        let row = std::format!("{name} {ppm:+} ppm, {what}");
        assert!(l.out_s.is_some_and(|t| t <= within), "{row}: heard after {:?} s (at most {within})", l.out_s);
        assert_eq!(l.held_again, 0, "{row}: held again");
        let out_of_range = setup.fade.is_some();
        if out_of_range || setup.rack_off[0].1 == 0.0 {
            assert_eq!(l.resyncs, 0, "{row}: resyncs");
        }
        if !pico {
            assert!(l.heard_concealed == 0 && l.heard_late_groups == 0, "{row}: heard, {} concealed and {} late groups", l.heard_concealed, l.heard_late_groups);
            assert!((l.steady_air - setup.air_setpoint_us).abs() <= 15, "{row}: air to take {} us at the end", l.steady_air);
        }
    };
    for (ppm, cold_within) in [(8.0, 4.5), (-40.0, 7.0)] {
        for (what, setup, back) in fast_lock_scenarios(trim_pack(false), ppm) {
            let within = if back == 0.0 { cold_within } else if setup.fade.is_some() { 1.5 } else { 4.0 };
            if ppm < 0.0 && back > 0.0 && setup.fade.is_none() {
                continue;
            }
            check(false, ppm, &what, setup, back, within);
        }
    }
    let pico = fast_lock_scenarios(trim_pack(true), 8.0);
    for k in [0, 4] {
        let (what, setup, back) = &pico[k];
        check(true, 8.0, what, *setup, *back, if *back == 0.0 { 6.5 } else { 1.5 });
    }
}

/// Debugging aid, not run by default: `fast_lock_scenarios` on both packs at +-8 and +-40 ppm,
/// a row each (`SIM_PACK=teensy` or `pico` for one pack).
#[test]
#[ignore]
fn pack_runtime_fast_lock_table() {
    let only = std::env::var("SIM_PACK").ok();
    for pico in [false, true] {
        let name = if pico { "Pico 2" } else { "Teensy" };
        if only.as_deref().is_some_and(|o| o != if pico { "pico" } else { "teensy" }) {
            continue;
        }
        for ppm in [8.0, -8.0, 40.0, -40.0] {
            for (what, setup, back) in fast_lock_scenarios(trim_pack(pico), ppm) {
                let r = run(setup);
                std::println!("{}", lock_row(name, ppm, &what, &lock_report(&r, back)));
            }
        }
    }
}

/// A debugger attached to the Pico 2 pack and let go, twice, ~20 s apart, 38 and 60 s after
/// keying (soak 2026-10-16, set A, `next` 645e99e1: two `probe-rs attach` restarts).  Each held
/// the core ~20 ms (`Setup::halts_s`: the arrivals wait in the radio's port, the DAC runs dry and
/// a playout skip takes the lead back), and each disconnect stopped the cycle counter
/// (`Setup::halt_stops_counter`; probe-rs writes 0 to DEMCR at a session's end, TRCENA with
/// it).  With the counter stopped every take read as its block's age off the radio's word count
/// alone, the trim held that (~60 us) against its 315 us setpoint and the clocks' fit read its
/// own writes as the clocks' difference (+56..+60 ppm, at its bound): the bench pinned at -97
/// ppm with ~1 100 late block starts a second and a playout skip every ~33 s, no recovery in 6
/// minutes; the host simulation before the fix -100 ppm (-121 at each skip), air to take 61 us,
/// a skip every ~33 s, the fit +56.4 / +59.6 ppm at +-8 ppm.  The halts alone (the counter
/// running) never trapped it.  Now the trim task starts the counter again at each look
/// (`keep_cycle_counter`) and skips a look timed on a stopped one (`DacTrim::timebase_lost`).
/// Asserted at +-8 ppm, with and without the counter stopping: after the second halt no
/// playout skip and the output never held (no steps); the fitted clocks' difference within 2
/// ppm of the crystal; the air to take back within 40 us of a run with no halts within 15 s of
/// the second halt and the last 20 s within 30 us of it (2026-10-16: back in 12 s with the
/// counter stopped, 11.5 s without, the last 20 s 355 / 362 us against 355; nothing pinned:
/// the time is the halt's own, its skip leaving the takes ~500 us later, walked back by the
/// air-to-take loop with the output heard; with the fix disabled this test fails: 2 skips, the
/// fit +56.4 ppm, air to take 61 us).
#[test]
fn pack_runtime_probe_detach() {
    for ppm in [8.0, -8.0] {
        let base = Setup { crystal_ppm: ppm, seconds: 100.0, ..trim_pack(true) };
        let clean = run(base);
        let tail_air = |r: &Run| trim_tail(r, 80.0).air;
        let steady = tail_air(&clean);
        for stops in [false, true] {
            let r = run(Setup { halts_s: [38.0, 60.0], halt_us: 20_000, halt_stops_counter: stops, ..base });
            if std::env::var("SIM_PRINT").is_ok() {
                print_timeline(&r);
            }
            let after: Vec<&Look> = r.timeline.iter().filter(|l| l.t_s > 62.0).collect();
            let skips = after.last().unwrap().skips - after[0].skips;
            let held = r.timeline.iter().filter(|l| l.t_s > 30.0 && l.held).count();
            let fit = r.timeline.last().unwrap().offset;
            // back: from when on every look's air to take stays within 40 us of the clean run's
            let mut back = None;
            for l in r.timeline.iter().filter(|l| l.t_s > 60.0) {
                if l.air_to_take.is_some_and(|a| (a - steady).abs() <= 40) {
                    back.get_or_insert(l.t_s - 60.0);
                } else {
                    back = None;
                }
            }
            let what = std::format!("Pico 2 {ppm:+} ppm, halts at 38 / 60 s{}", if stops { ", the cycle counter stopped" } else { "" });
            std::println!("{what}: back {back:?} s after the second; from 62 s skips {skips}; held looks {held}; fit {fit:?}; last 20 s air {} us (no halts {steady}); from 70 s {:?}", tail_air(&r), trim_tail(&r, 70.0));
            assert_eq!(skips, 0, "{what}: playout skips after the second halt");
            assert_eq!(held, 0, "{what}: output held after the start");
            assert!(fit.is_some_and(|f| (f as f64 - ppm).abs() <= 2.0), "{what}: clocks' difference fitted {fit:?}");
            assert!(back.is_some_and(|t| t <= 15.0), "{what}: air to take back {back:?} s after the second halt");
            assert!((tail_air(&r) - steady).abs() <= 30, "{what}: last 20 s air to take {} us, {steady} with no halts", tail_air(&r));
        }
    }
}

/// The sink side a block ahead of the arrivals (the Teensy pack's DAC leaves a block's 16 frames
/// out at 20 s, with the output heard): every take comes before its block is off the air, so
/// takes go in part or miss (2026-10-15 bench: a pack near the rack's range sat like this for
/// tens of seconds, every period concealed).  Such takes had no air time, so the trim had
/// nothing to hold and kept the clocks' difference with the takes early: the host simulation
/// played concealment for 21 s (24 000 periods) until the slack band's ~4 ppm walked the DAC
/// past the arrivals.  Now an early take is timed when its block's air time comes in
/// (`note_air`, negative) and a step in the takes' timing restarts the clocks' fit
/// (`DacTrim::FIT_STEP_US`).  Asserted, at +-8 ppm: clean again (`clean_from`) within 10 s
/// (2026-10-15: 5.5 / 5.5 s), no resync, the fitted difference within 2 ppm of the crystal.
#[test]
fn pack_runtime_dac_ahead() {
    for ppm in [8.0, -8.0] {
        let r = run(Setup { crystal_ppm: ppm, seconds: 50.0, dac_jump: Some((20.0, 16)), ..trim_pack(false) });
        let t = clean_from(&r, 20.0, 250);
        let tail = trim_tail(&r, 35.0);
        std::println!("Teensy {ppm:+} ppm, DAC a block ahead at 20 s: clean {t:?} s after; from 35 s: {tail:?}; resyncs {}", r.resyncs);
        assert!(t.is_some_and(|t| t <= 10.0), "{ppm:+} ppm: clean {t:?} s after the DAC went a block ahead");
        assert_eq!(r.resyncs, 0, "{ppm:+} ppm: resyncs");
        assert!(tail.fit.is_some_and(|f| (f as f64 - ppm).abs() <= 2.0), "{ppm:+} ppm: fit {:?}", tail.fit);
    }
}

/// Periods taken lost (the audio task's concealed takes) in the run's last `last_s` seconds.
fn lost_takes_tail(r: &Run, last_s: f64) -> u32 {
    let tl = &r.timeline;
    let end = tl.last().unwrap();
    let from = tl.iter().find(|l| l.t_s > end.t_s - last_s).unwrap();
    end.lost - from.lost
}

/// One radio (B) handing blocks up under periods ten million on, in bursts from 10 to 12 s (a
/// deframer that slipped its numbering; the radio's guard believes a run of three, and the
/// playout ignores them while radio A's arrivals break its run), radio A clean, the Teensy pack.
/// The receiver kept each such block in the jitter-buffer slot of its period, where no take
/// ever reaches it, and turned every real period landing in that slot away as stale: on the
/// bench a third of the periods concealed for minutes at full signal (2026-10-15, B), and every
/// period taken lost, every arrival stale, the takes ~570 us after the air and the trim
/// swinging -75 / +30 ppm until a reboot (A, twice).  The host simulation before the fix, the
/// last 20 s of 45 (clean air from 12 s): 47 674, 58 500 and 58 500 of 60 000 periods lost, the
/// takes ~525 us after the air and the trim swinging -67 / +52 ppm, as on the bench.  Now a
/// block that far ahead of the takes gives its slot up (`Receiver::offer`): asserted, nothing
/// lost and nothing concealed in the last 20 s, no resync.
#[test]
fn pack_runtime_far_slipped_branch() {
    for (burst_ms, seed) in [(7.0, 1u64), (7.0, 7920), (50.0, 1)] {
        let weak = Weak {
            from_s: 10.0,
            to_s: 12.0,
            burst_ms,
            p_lost: 0.0,
            p_damaged: 0.0,
            p_cut: 0.0,
            p_both: 0.0,
            seed,
            p_bogus: 0.0,
            bogus_span: 1,
            p_slip: 0.05,
            slip: 10_000_000,
            branches: 0b10,
            p_nowhole: 0.0,
        };
        let r = run(Setup { seconds: 45.0, weak: Some(weak), partials_pause: true, ..trim_pack(false) });
        let lost = lost_takes_tail(&r, 20.0);
        let tail = trim_tail(&r, 25.0);
        std::println!("radio B slipped 10M periods in {burst_ms} ms bursts (seed {seed}): last 20 s lost takes {lost}; {tail:?}; resyncs {}", r.resyncs);
        assert_eq!(lost, 0, "{burst_ms} ms bursts, seed {seed}: {lost} periods lost in the last 20 s");
        assert_eq!(tail.concealed, 0, "{burst_ms} ms bursts, seed {seed}: concealed");
        assert_eq!(r.resyncs, 0, "{burst_ms} ms bursts, seed {seed}: resyncs");
    }
}

/// Review (2026-10-15): `pack_runtime_far_slipped_branch` with slips other than ten million:
/// inside `Receiver::near`'s window (100), past it but inside `Playout::FAR_PERIODS` (300,
/// 1000: arrivals the playout takes as the newest), and behind (-300).  Same assertions.
/// A known limit, not fixed: ignored until it is (Jacob left finding 4 as is, 2026-10-15).
#[test]
#[ignore = "known limit, not fixed: slips of 64..127 periods cost a period, larger ones resync (review finding 4, left as is 2026-10-15)"]
fn review_slipped_branch_other_slips() {
    let mut fails = Vec::new();
    for slip in [100i32, 300, 1000, -300] {
        for (burst_ms, seed) in [(7.0, 1u64), (50.0, 1)] {
            let weak = Weak {
                from_s: 10.0,
                to_s: 12.0,
                burst_ms,
                p_lost: 0.0,
                p_damaged: 0.0,
                p_cut: 0.0,
                p_both: 0.0,
                seed,
                p_bogus: 0.0,
                bogus_span: 1,
                p_slip: 0.05,
                slip,
                branches: 0b10,
                p_nowhole: 0.0,
            };
            let r = run(Setup { seconds: 45.0, weak: Some(weak), partials_pause: true, ..trim_pack(false) });
            let lost = lost_takes_tail(&r, 20.0);
            let tail = trim_tail(&r, 25.0);
            let row = std::format!("radio B slipped {slip} in {burst_ms} ms bursts (seed {seed}): last 20 s lost takes {lost}, concealed {}, resyncs {} skips {}", tail.concealed, r.resyncs, r.skips);
            std::println!("{row}");
            if lost != 0 || tail.concealed != 0 || r.resyncs != 0 {
                fails.push(row);
            }
        }
    }
    assert!(fails.is_empty(), "{fails:#?}");
}

/// Review (2026-10-15): both radios hand every block up under a period ten million on from 10
/// to 12 s (all arrivals far ahead of the takes, as after a transmitter restart with a jumped
/// counter that then jumps back), clean after: the pack must be clean again in the last 20 s.
#[test]
fn review_both_branches_slipped() {
    let mut fails = Vec::new();
    for slip in [10_000_000i32, 300] {
        let weak = Weak {
            from_s: 10.0,
            to_s: 12.0,
            burst_ms: 2000.0,
            p_lost: 0.0,
            p_damaged: 0.0,
            p_cut: 0.0,
            p_both: 0.0,
            seed: 1,
            p_bogus: 0.0,
            bogus_span: 1,
            p_slip: 1.0,
            slip,
            branches: 0b11,
            p_nowhole: 0.0,
        };
        let r = run(Setup { seconds: 45.0, weak: Some(weak), partials_pause: true, ..trim_pack(false) });
        let lost = lost_takes_tail(&r, 20.0);
        let tail = trim_tail(&r, 25.0);
        let row = std::format!("both radios slipped {slip}: last 20 s lost takes {lost}, concealed {}, resyncs {} skips {}", tail.concealed, r.resyncs, r.skips);
        std::println!("{row}");
        if lost != 0 || tail.concealed != 0 {
            fails.push(row);
        }
    }
    assert!(fails.is_empty(), "{fails:#?}");
}

/// Bench (2026-11-06, overnight at 2 m): 19 reconfirm mutes (20-170 ms each) while radio B was
/// locked on noise (~30 false locks a second) and radio A clean.  B's blocks, handed up under
/// slipped periods far from the stream, set the MP7 mute before their tag was checked.  Here B
/// slips 5000 periods in a third of its 50 ms bursts from 5 to 35 s: no reconfirm, no more
/// gated or concealed than with B clean.
#[test]
fn pack_runtime_one_radio_slipped_far_does_not_mute() {
    let weak = Weak {
        from_s: 5.0,
        to_s: 35.0,
        burst_ms: 50.0,
        p_lost: 0.0,
        p_damaged: 0.0,
        p_cut: 0.0,
        p_both: 0.0,
        seed: 3,
        p_bogus: 0.0,
        bogus_span: 1,
        p_slip: 0.3,
        slip: 5000,
        branches: 0b10,
        p_nowhole: 0.0,
    };
    let base = Setup { stream: false, in_band: true, branch_b: true, b_delay_us: 70, air_setpoint_us: 250, core0: Setup::rt1062_core0_estimate(600.0), read_us: 120, jitter_us: 40, mode: &osrf_link_mode::STANDARD, seconds: 40.0, ..Setup::BENCH };
    let clean = run(base);
    let r = run(Setup { weak: Some(weak), ..base });
    std::println!("B slipped 5000 in 30 % of bursts: reconfirms {}, gated {} (clean {}), muted {}, concealed {} (clean {}), beacons {}", r.stats.reconfirms, r.stats.gated, clean.stats.gated, r.muted, r.stats.concealed, clean.stats.concealed, r.stats.beacons);
    assert!(r.stats.beacons > 0);
    assert_eq!(r.stats.reconfirms, 0);
    assert!(r.muted == 0 && r.stats.gated <= clean.stats.gated && r.stats.concealed <= clean.stats.concealed);
}

/// Review (2026-10-15): a cold boot under a weak, intermittent link (0 to 8 s; both packs),
/// clean after: the start's steps (`DacTrim::look`, which since 2026-10-15 end only once a fit
/// has confirmed the clocks' difference) must end and the output be heard within 6 s of the
/// clean air, not by the profiles' 40-look backstop with the steps still running.
#[test]
fn review_weak_cold_boot() {
    let mut fails = Vec::new();
    for pico in [false, true] {
        for (burst_ms, p_lost, p_both) in [(20.0, 0.4, 0.5), (50.0, 0.3, 0.8), (7.0, 0.2, 0.2)] {
            for seed in [1u64, 7920, 15839] {
                let weak = Weak {
                    from_s: 0.0,
                    to_s: 8.0,
                    burst_ms,
                    p_lost,
                    p_damaged: 0.05,
                    p_cut: 0.05,
                    p_both,
                    seed,
                    p_bogus: 0.0,
                    bogus_span: 1,
                    p_slip: 0.0,
                    slip: 0,
                    branches: 0b11,
                    p_nowhole: 0.0,
                };
                let r = run(Setup { seconds: 40.0, weak: Some(weak), partials_pause: true, ..trim_pack(pico) });
                let l = lock_report(&r, 0.0);
                let first_unheld = r.timeline.iter().find(|x| !x.held).map(|x| x.t_s);
                let row = std::format!("{} weak boot {burst_ms} ms, lost {p_lost}, both {p_both}, seed {seed}: heard (clean) {:?} s, first unheld {:?} s, resyncs {}, concealed in last 20 s {}", if pico { "Pico 2" } else { "Teensy" }, l.out_s, first_unheld, l.resyncs, l.steady_concealed);
                std::println!("{row}");
                if !l.out_s.is_some_and(|t| t <= 14.0) {
                    fails.push(row);
                }
            }
        }
    }
    assert!(fails.is_empty(), "{fails:#?}");
}

/// Debugging aid, not run by default: the Teensy pack through a weak, intermittent link
/// (`Weak`) from 10 to 40 s, clean after; a row per run (`SIM_SEEDS` seeds, `SIM_WEAK` =
/// "burst_ms,p_lost,p_damaged,p_cut,p_both"), with the last 20 s's concealment.
#[test]
#[ignore]
fn pack_runtime_weak_scan() {
    let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<f64>().ok());
    let seeds = env("SIM_SEEDS").unwrap_or(8.0) as u64;
    let w: Vec<f64> = std::env::var("SIM_WEAK").unwrap_or("20,0.4,0.1,0.1,0.5".into()).split(',').map(|x| x.parse().unwrap()).collect();
    let base = trim_pack(false);
    for seed in 0..seeds {
        let weak = Weak {
            from_s: 10.0,
            to_s: env("SIM_WEAK_TO").unwrap_or(40.0),
            burst_ms: w[0],
            p_lost: w[1],
            p_damaged: w[2],
            p_cut: w[3],
            p_both: w[4],
            seed: seed * 7919 + 1,
            p_bogus: w.get(5).copied().unwrap_or(0.0),
            bogus_span: w.get(6).copied().unwrap_or(1500.0) as u32,
            p_slip: w.get(7).copied().unwrap_or(0.0),
            slip: w.get(8).copied().unwrap_or(1.0) as i32,
            branches: env("SIM_WEAK_BRANCHES").unwrap_or(3.0) as u8,
            p_nowhole: w.get(9).copied().unwrap_or(0.0),
        };
        let r = run(Setup { seconds: env("SIM_SECONDS").unwrap_or(70.0), crystal_ppm: env("SIM_PPM").unwrap_or(8.0), weak: Some(weak), ..base });
        let tl = &r.timeline;
        let k = tl.iter().position(|l| l.t_s > tl.last().unwrap().t_s - 20.0).unwrap();
        let lost = tl.last().unwrap().lost - tl[k].lost;
        std::println!("seed {seed}: {:?} | last 20 s: lost takes {lost} | resyncs {} skips {}", trim_tail(&r, tl.last().unwrap().t_s - 20.0), r.resyncs, r.skips);
        if std::env::var("SIM_PRINT").is_ok() {
            print_timeline(&r);
        }
    }
}

/// One BCH codeword per block against one per mix (lab, `docs/link/one_codeword.md`): the
/// Teensy pack (`rt1062_core0_estimate(600)`, checks on the decoder core) on two-stereo blocks
/// of `standard`, its one-codeword variants (`standard_1cw`: one BCH(m 8, t 3), 24 parity bits;
/// `_s`: the same and 4 detection bits, 28 as today) and `direct` against `direct_1cw` (one
/// BCH(m 9, t 1) for two (m 8, t 1)) and `direct_1cw_f` (one BCH(m 9, t 3) and 4 detection bits
/// in the block's spare bits), under random bit errors on one and on both branches from
/// 21 s, and the bench's fades on both radios.  Not run by default (~2-3 min in release); the figures are
/// the doc's.  The check's cost is the per-mix one for every mode (`check_us`): the emulated
/// counts (`tools/link_m7count`) are in the doc.  Asserted: the one-codeword variants of
/// `standard` fail no more blocks than `standard` at 3e-3 and 1e-2, and the fades cost every
/// mode the same.
#[test]
#[ignore]
fn pack_runtime_one_codeword() {
    use osrf_link_mode::lab;
    let modes: [(&str, &'static LinkMode); 6] = [
        ("standard", &osrf_link_mode::STANDARD),
        ("standard_1cw", &lab::STANDARD_1CW),
        ("standard_1cw_s", &lab::STANDARD_1CW_S),
        ("direct", &DIRECT),
        ("direct_1cw", &lab::DIRECT_1CW),
        ("direct_1cw_f", &lab::DIRECT_1CW_F),
    ];
    let base = |mode: &'static LinkMode| Setup {
        core0: Setup::rt1062_core0_estimate(600.0),
        read_us: 120,
        jitter_us: 40,
        remote_checks: true,
        mode,
        seconds: 40.0,
        ber_from_s: 21.0,
        ..Setup::BENCH
    };
    let mut gated = std::collections::HashMap::new();
    for (name, mode) in modes {
        let one = |ber: f64| Setup { air_setpoint_us: 300, ber: [ber, 0.0], ..base(mode) };
        let two = |ber: f64| Setup { branch_b: true, b_delay_us: 40, air_setpoint_us: 400, ber: [ber, ber], ..base(mode) };
        let fade = Setup {
            seconds: 35.0,
            ber_from_s: 0.0,
            fade: Some(Fade { from_s: 5.0, to_s: 30.0, on_ms: 200.0, off_ms: 200.0 }),
            rack_off: [(0.0, 0.0); 2],
            ..bench_fade_setup(mode)
        };
        for (sc, s) in [
            ("one branch, BER 1e-3", one(1e-3)),
            ("one branch, BER 3e-3", one(3e-3)),
            ("one branch, BER 1e-2", one(1e-2)),
            ("two branches, BER 1e-3", two(1e-3)),
            ("two branches, BER 3e-3", two(3e-3)),
            ("two branches, BER 1e-2", two(1e-2)),
            ("fades on both radios 5-30 s", fade),
        ] {
            let r = run(s);
            std::println!("{name:15} {sc:28}: {} | decoder concealed {} resyncs {} skips {}", brief(&r), r.stats.concealed, r.resyncs, r.skips);
            gated.insert((name, sc), (r.stats.gated, r.link_concealed));
        }
    }
    for sc in ["one branch, BER 3e-3", "one branch, BER 1e-2", "two branches, BER 3e-3", "two branches, BER 1e-2"] {
        for v in ["standard_1cw", "standard_1cw_s"] {
            assert!(gated[&(v, sc)].0 <= gated[&("standard", sc)].0, "{v} {sc}: {:?} against standard's {:?}", gated[&(v, sc)], gated[&("standard", sc)]);
        }
    }
    let f = "fades on both radios 5-30 s";
    for v in ["standard_1cw", "standard_1cw_s"] {
        assert!(gated[&(v, f)].1.abs_diff(gated[&("standard", f)].1) <= 25, "{v} fades: {:?} against standard's {:?}", gated[&(v, f)], gated[&("standard", f)]);
    }
}

/// A rack restart heard through the pack's real radio path (`real_phy`: the bitstream, noise
/// while the carrier is gone, the stream PHY and `RxRadio`), the Pico 2 pack (one radio, checks
/// on the decoder core, streaming, the radio's partials paused as the audio side asks) and the
/// in-band control (the restart mutes until a beacon confirms, MP7).  Bench, 2026-10-17
/// (one-codeword candidate, plain Pico image): 695 and 2695 periods lost and concealed at two of
/// five restarts, more than the second could carry.  The cause, here: a sync word in the
/// noise landed on the deframer's remembered grid within a second of the carrier going, the
/// deframer relocked at once with the old stream's period there and handed up the garbage
/// block and its partial; the pack's only radio's partial said every period before it was gone
/// (`passed_by_every_branch`), and the decode cursor passed over every period the output had
/// played since the carrier went (`lost_and_played`), counting them lost and concealed, which
/// the sink side had already counted as misses.  (That the bench saw them only in the second the
/// stream came back fits the pack publishing its counts every 64 audio steps, few in an outage:
/// inferred, not traced on the board.)  In a sweep of 120 random restarts (air phase, outage
/// length, periods unheard) 6 did so, 42 to 1223 periods passed over at once, the same 6 on
/// `next` 645e99e1.  Two of them, asserted: at most 50 periods lost over the run (1233 and 1166
/// before the deframer relocked on the grid only with that period's header, `osrf_stream`,
/// 2026-10-17; 1 each since).
#[test]
fn pack_runtime_restart_noise_on_the_grid() {
    let base = Setup { remote_checks: true, partials_pause: true, stream: true, in_band: true, real_phy: true, ..trim_pack(true) };
    for (back, shift, unheard) in [(16.0 + 636.0 / 1000.0, 301.0, 128), (16.0 + 15.0 / 1000.0, 21.0, 73)] {
        let r = run(Setup { rack_off: [(10.0, back), (0.0, 0.0)], restart_shift_us: shift, restart_unheard: unheard, seconds: back + 6.0, ..base });
        std::println!(
            "rack off 10 to {back:.3} s, its air {shift} us later, first {unheard} periods unheard: lost {} gated {} decoded {} resyncs {} skips {}",
            r.stats.concealed, r.stats.gated, r.stats.decoded, r.resyncs, r.skips
        );
        assert!(r.stats.concealed <= 50, "rack off 10 to {back:.3} s: {} periods lost", r.stats.concealed);
    }
}

/// Sweep (bench item, 2026-10-18): random rack restarts through the real radio path on the
/// Pico 2 pack, as `pack_runtime_restart_noise_on_the_grid`, printing per restart the takes
/// lost after the return, the output's hold, and the air to take of the looks after the return.
/// `OSRF_SWEEP_N` restarts (default 120), `OSRF_SWEEP_SEED`.
#[test]
#[ignore]
fn pack_runtime_restart_sweep() {
    let n: u32 = std::env::var("OSRF_SWEEP_N").ok().and_then(|v| v.parse().ok()).unwrap_or(120);
    let seed: u64 = std::env::var("OSRF_SWEEP_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let env = |k: &str, d: f64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let base = Setup {
        remote_checks: true,
        partials_pause: true,
        stream: true,
        in_band: true,
        real_phy: true,
        read_us: env("OSRF_SWEEP_READ_US", 120.0) as u64,
        jitter_us: env("OSRF_SWEEP_JITTER_US", 40.0) as u64,
        stall_every_ms: env("OSRF_SWEEP_STALL_EVERY_MS", 0.0) as u64,
        stall_us: env("OSRF_SWEEP_STALL_US", 400.0) as u64,
        crystal_ppm: env("OSRF_SWEEP_PPM", 3.0),
        ..trim_pack(true)
    };
    let (shift_lo, shift_hi) = (env("OSRF_SWEEP_SHIFT_LO", 0.0) as u64, env("OSRF_SWEEP_SHIFT_HI", 333.0) as u64);
    let mut rng = Lcg(seed);
    let mut worst = (0u32, 0i32);
    for i in 0..n {
        let back = 12.0 + (rng.next() % 6000) as f64 / 1000.0;
        let shift = (shift_lo + rng.next() % (shift_hi - shift_lo).max(1)) as f64;
        let unheard = (rng.next() % 400) as u32;
        // OSRF_SWEEP_TWO=1: a first restart (off 4 to 10 s) at the same shift before this one,
        // which then comes back at twice the shift on the first boot's grid (as the bench's R1
        // and R2 followed each other)
        let two = env("OSRF_SWEEP_TWO", 0.0) > 0.0;
        let (back, rack_off) = if two { (back + 10.0, [(4.0, 10.0), (20.0, back + 10.0)]) } else { (back, [(10.0, back), (0.0, 0.0)]) };
        let we = |i: usize| WHOLE_ENTRY_N[i].load(core::sync::atomic::Ordering::Relaxed);
        let we0 = we(0) + we(1);
        let r = run(Setup { rack_off, restart_shift_us: shift, restart_unheard: unheard, seconds: back + 8.0, ..base });
        let whole_entries = we(0) + we(1) - we0;
        let before = r.timeline.iter().filter(|l| l.t_s <= back).last().map_or(0, |l| l.lost);
        let after: Vec<&Look> = r.timeline.iter().filter(|l| l.t_s > back).collect();
        let first_air = after.iter().find_map(|l| l.air_to_take);
        let airs: Vec<i32> = after.iter().take(6).map(|l| l.air_to_take.unwrap_or(-1)).collect();
        let held_to = after.iter().filter(|l| l.held).map(|l| l.t_s).fold(back, f64::max);
        let lost = after.last().map_or(0, |l| l.lost) - before;
        std::println!(
            "{i:3} back {back:.3} shift {shift:3} unheard {unheard:3}: lost after return {lost:4} (run {}) held to +{:.1} s, air looks {airs:?} part {} resyncs {} skips {} whole entries {whole_entries}",
            r.stats.concealed, held_to - back, after.last().map_or(0, |l| l.part_takes), r.resyncs, r.skips
        );
        worst.0 = worst.0.max(lost);
        worst.1 = worst.1.max(first_air.unwrap_or(0));
    }
    std::println!("worst lost after a return {} worst first air {} us", worst.0, worst.1);
}

/// One restart of [`pack_runtime_restart_sweep`] with the trim's report: `OSRF_RESTART` =
/// "back_s,shift_us,unheard".
#[test]
#[ignore]
fn pack_runtime_restart_one() {
    let v: Vec<f64> = std::env::var("OSRF_RESTART").unwrap_or("14.746,246,2".into()).split(',').map(|x| x.parse().unwrap()).collect();
    let base = Setup { remote_checks: true, partials_pause: true, stream: true, in_band: true, real_phy: true, report_s: 0.25, ..trim_pack(true) };
    let r = run(Setup { rack_off: [(10.0, v[0]), (0.0, 0.0)], restart_shift_us: v[1], restart_unheard: v[2] as u32, seconds: v[0] + 5.0, ..base });
    for l in r.timeline.iter().filter(|l| l.t_s > v[0] - 1.0 && l.t_s < v[0] + 4.5) {
        std::println!("{l:?}");
    }
}

/// PBV R1 (2026-10-18), on the sink side alone: a block the DAC took in part
/// from the streamed copy (A), redone from the other radio's copy (B), is not spliced: the
/// groups not yet written get the output concealment, never B's.  A same-copy redo still
/// finishes the block from the redo (unchanged), and a block the DAC has not reached plays whole
/// from the redo's copy.
#[test]
fn pbv_r1_part_written_redo_not_spliced() {
    use core::sync::atomic::Ordering::Relaxed;
    let _one = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    OUTPUT_HOLD.store(false, Relaxed);
    OUT_INSERT_BLOCKS.store(0, Relaxed);
    // no shelf: each group's sign is its source's (the fade-in after silence only scales)
    OUTPUT_SHELF.store(false, Relaxed);
    assert_ne!(PLC_MODE.load(Relaxed), 0, "the output concealment is on by default");
    /// What the sink side wrote of the one block it is given, group by group.
    struct Groups {
        out: MixBlock,
        written: [bool; GROUPS_PER_BLOCK],
    }
    impl AudioSink for Groups {
        type Error = ();
        async fn write_block(&mut self, block: &MixBlock) -> Result<(), ()> {
            self.out = *block;
            self.written = [true; GROUPS_PER_BLOCK];
            Ok(())
        }
        async fn write_block_part(&mut self, block: &MixBlock, ready: usize) -> Result<(), ()> {
            for g in 0..ready {
                self.out.left[g] = block.left[g];
                self.out.right[g] = block.right[g];
                self.written[g] = true;
            }
            Ok(())
        }
        fn write_groups(&mut self, block: &MixBlock, from: usize, to: usize) -> bool {
            for g in from..to {
                self.out.left[g] = block.left[g];
                self.out.right[g] = block.right[g];
                self.written[g] = true;
            }
            true
        }
    }
    let fill = |v: i32| {
        let mut b = MixBlock::SILENCE;
        for g in 0..GROUPS_PER_BLOCK {
            b.left[g] = [v; GROUP];
            b.right[g] = [v; GROUP];
        }
        b
    };
    // copy A's streamed groups and copy B's decode (redo) differ in every sample
    let (a, b) = (fill(1_000_000), fill(-2_000_000));
    // `queued`: the redo lands before the DAC reaches the block; `other`: it is from the other
    // radio's copy.  The DAC writes period 10's groups 0..2 (streamed) first unless queued.
    let run = |queued: bool, other: bool| -> Groups {
        static LINK: DacLink = DacLink::new();
        LINK.clear();
        LINK.cfg.lock(|c| c.set(Some((false, Control::new(39), DropSchedule::NONE))));
        LINK.playout_mut(|p| {
            *p = osrf_audio::playout::Playout::new(4);
            p.on_arrival(10);
        });
        let mut side = DacSide::new();
        let mut sink = Groups { out: MixBlock::SILENCE, written: [false; GROUPS_PER_BLOCK] };
        LINK.push_groups(10, false, 0, 2, &a);
        if queued {
            LINK.push_groups_from(10, false, 0, GROUPS_PER_BLOCK, &b, other);
        }
        osrf_phy_api::block_on(side.step(&mut sink, &LINK)).unwrap();
        if !queued {
            assert_eq!(sink.written, [true, true, false, false], "the DAC took the block in part");
            LINK.push_groups_from(10, false, 0, GROUPS_PER_BLOCK, &b, other);
            osrf_phy_api::block_on(side.step(&mut sink, &LINK)).unwrap();
        }
        assert_eq!(sink.written, [true; GROUPS_PER_BLOCK]);
        sink
    };
    let held0 = STREAM_OTHER_COPY_HELD.load(Relaxed);
    // as written by the sink side, `a` and `b` went through the same output stages
    let same_copy = run(false, false);
    let other_copy = run(false, true);
    let whole_b = run(true, true);
    let whole_b_same = run(true, false);
    assert_eq!(STREAM_OTHER_COPY_HELD.load(Relaxed), held0 + 1, "one redo from the other copy into a part-written block");
    // the streamed groups went out from A either way
    for g in 0..2 {
        assert_eq!(other_copy.out.left[g], same_copy.out.left[g]);
        assert!(other_copy.out.left[g].iter().all(|&v| v >= 0) && other_copy.out.left[g].iter().any(|&v| v > 0), "group {g} from A");
    }
    // same copy (unchanged): the rest from the redo; other copy (R1): never B's groups
    for g in 2..GROUPS_PER_BLOCK {
        assert!(same_copy.out.left[g].iter().all(|&v| v < 0), "same-copy redo: group {g} from the redo");
        assert!(other_copy.out.left[g].iter().all(|&v| v >= 0), "other-copy redo: group {g} written from B: {:?}", other_copy.out.left[g]);
        assert_ne!(other_copy.out.left[g], same_copy.out.left[g]);
        assert_ne!(other_copy.out.right[g], same_copy.out.right[g]);
    }
    // not reached yet: the whole block from the redo's copy, as any redo
    for g in 0..GROUPS_PER_BLOCK {
        assert!(whole_b.out.left[g].iter().all(|&v| v <= 0) && whole_b.out.left[g].iter().any(|&v| v < 0), "queued block, group {g} not from B");
    }
    assert_eq!(whole_b.out.left, whole_b_same.out.left);
}

/// PBV R1 in the host simulation: two branches under bit errors (3e-3 on both radios from
/// 21 s, as `pack_runtime_two_branches_bit_errors`), where some take plays the other radio's
/// copy of a block the DAC already took in part from the streamed one.  Each such event's redo
/// still went to the decoder (the whole block from the played copy, `restore`: the decoder's
/// state follows that copy) and reached the sink side as a redo from the other copy, which keeps
/// that copy's groups out of the part-written block (`pbv_r1_part_written_redo_not_spliced`).
/// With bit errors on both radios the output is not compared with the reference bit for bit.
#[test]
fn pbv_r1_other_copy_in_simulation() {
    let free = Core0 { pair_us: 0, pair_tag_us: 0, ..Setup::BENCH_CORE0 };
    let base = Setup { core0: free, read_us: 120, jitter_us: 40, remote_checks: true, branch_b: true, b_delay_us: 40, air_setpoint_us: 400, ber_from_s: 21.0, ..Setup::BENCH };
    *SIM_PUSH_LOG.lock().unwrap() = Some(Vec::new());
    let r = run(Setup { ber: [3e-3, 3e-3], ..base });
    let log = SIM_PUSH_LOG.lock().unwrap().take().unwrap();
    std::println!("BER 3e-3 on both radios:\n  {r:?}\n  other-copy events at {:?}", r.other_copy_at);
    for &p in &r.other_copy_at {
        assert!(
            log.iter().any(|e| e.0 == p && e.1 == 0 && e.2 == GROUPS_PER_BLOCK && e.4),
            "event p{p}: no whole-block decode from the played copy reached the link"
        );
    }
    assert!(r.other_copy_held > 0, "no redo from the other copy into a part-written block: the scenario no longer tests R1");
}

/// The two-radio burst sweep behind PLATFORM_PLAN D67 (not run by default): A damaging 300
/// periods a second (handed up), damage phases 0-9, B level or 40 us behind, 60 s each.
/// Prints per run when the output came on and the failed takes and DAC concealments in the
/// start-up hold and after it.
#[test]
#[ignore]
fn pack_runtime_two_branches_burst_sweep() {
    let free = Core0 { pair_us: 0, pair_tag_us: 0, ..Setup::BENCH_CORE0 };
    let base = Setup { core0: free, read_us: 120, jitter_us: 40, remote_checks: true, branch_b: true, b_delay_us: 40, air_setpoint_us: 400, ..Setup::BENCH };
    let mut tot = [0u32; 4];
    for bd in [0u64, 40] {
        for ph in 0..10u32 {
            let r = run(Setup { damage_every: [300, 0], damage_phase: [ph, 0], burst: [true, false], b_delay_us: bd, ..base });
            let (on, g0, c0) = r.output_on().unwrap_or((f64::NAN, r.stats.gated, r.link_concealed));
            let (g1, c1) = r.after_on();
            std::println!("B {bd:2} us behind, phase {ph}: output on at {on:.1} s; hold: failed takes {g0} concealed {c0}; after: failed takes {g1} concealed {c1}");
            for (t, v) in tot.iter_mut().zip([g0, c0, g1, c1]) {
                *t += v;
            }
        }
    }
    std::println!("totals: hold: failed takes {} concealed {}; after the output came on: failed takes {} concealed {}", tot[0], tot[1], tot[2], tot[3]);
}

/// A rack of another beacon format or with a key this pack lacks is still reported, once
/// `ODD_BEACON_REPEATS` beacons in a row say so; a beacon in between saying otherwise starts the
/// count over.
#[test]
fn a_foreign_format_or_unknown_key_is_reported_when_it_repeats() {
    let plan = BlockPlan::new(&osrf_link_mode::STANDARD, &DUAL_STEREO).unwrap();
    let chan: &'static BlockChannel<NoopRawMutex> = Box::leak(Box::new(Channel::new()));
    let mut audio = RxAudio::new(plan, 0, Listen::Stereo, 2, chan.receiver());
    let keys = OneKey([5u8; KEY_LEN]);
    let mut foreign = [0u8; control::BEACON_LEN];
    foreign[..2].copy_from_slice(&[control::BEACON_MAGIC, control::BEACON_VERSION + 1]);
    let unknown_key = [9u8; KEY_LEN];
    let mut unknown = [0u8; control::BEACON_LEN];
    Beacon::new(&unknown_key, 1, plan.profile().map_or(u16::MAX, |p| p.id), plan.generation, StreamKind::ChaCha20Poly1305)
        .encode(&StreamKey::with_kind(StreamKind::ChaCha20Poly1305, &unknown_key, 1), 0, &mut unknown);
    for (what, bytes, want) in [
        ("foreign format", foreign, ControlEvent::ForeignBeacon { version: control::BEACON_VERSION + 1 }),
        ("unknown key", unknown, ControlEvent::UnknownKey { fingerprint: osrf_crypto::stream::key_fingerprint(&unknown_key) }),
    ] {
        let evs: Vec<Option<ControlEvent>> = (0..ODD_BEACON_REPEATS as u32 + 1).map(|i| audio.on_beacon(&bytes, i * 3000, &keys)).collect();
        let first = evs.iter().position(|e| e.is_some());
        assert_eq!(first, Some(ODD_BEACON_REPEATS as usize - 1), "{what}: {evs:?}");
        assert!(evs[first.unwrap()..].iter().all(|e| *e == Some(want)), "{what}: {evs:?}");
        // another odd beacon between: the count starts over
        let other = if what == "foreign format" { unknown } else { foreign };
        let _ = audio.on_beacon(&other, 0, &keys);
        assert_eq!(audio.on_beacon(&bytes, 0, &keys), None, "{what} after another");
    }
}

/// The beacon after a rack restart and at a cold start with one or both radios' control bits
/// in error, as a table (`OSRF_BEACON_TABLE` picks rows by substring; all by default): the
/// Teensy pack (two radios, in band, partials paused while muted or unkeyed), streaming and
/// whole-only.  Printed, not asserted: for comparing builds (per-radio beacon assembly,
/// 2026-10-18).
#[test]
#[ignore]
fn beacon_with_control_bit_errors_table() {
    let pick = std::env::var("OSRF_BEACON_TABLE").unwrap_or_default();
    let first_after = |r: &Run, t_s: f64| r.beacons_at_us.iter().find(|&&t| t as f64 >= t_s * 1e6).map(|&t| t as f64 / 1e3 - t_s * 1e3);
    // (name, BER per branch, B first, blocks lost per branch in 1 ms bursts)
    let mut rows: Vec<(std::string::String, [f64; 2], bool, f64)> = Vec::new();
    for ber in [4e-2, 1e-1, 2e-1] {
        rows.push((std::format!("B {ber:e} first, A clean"), [0.0, ber], true, 0.0));
        rows.push((std::format!("A {ber:e} first, B clean"), [ber, 0.0], false, 0.0));
    }
    for ber in [1e-2, 2e-2, 3e-2, 5e-2] {
        rows.push((std::format!("both {ber:e}, B first"), [ber, ber], true, 0.0));
    }
    // each radio's control bits missing (blocks lost) in different places, as across a body
    for (lost, ber) in [(0.1, 0.0), (0.3, 0.0), (0.5, 0.0), (0.1, 1e-2), (0.3, 1e-2)] {
        rows.push((std::format!("both lose {:.0} %, BER {ber:e}, B first", lost * 100.0), [ber, ber], true, lost));
    }
    for stream in [true, false] {
        for (name, ber, b_first, lost) in &rows {
            let (a_delay_us, b_delay_us) = if *b_first { (70, 0) } else { (0, 70) };
            let weak = (*lost > 0.0).then_some(Weak {
                from_s: 0.0,
                to_s: 1e9,
                burst_ms: 1.0,
                p_lost: *lost,
                p_damaged: 0.0,
                p_cut: 0.0,
                p_both: 0.0,
                seed: 0xB1,
                p_bogus: 0.0,
                bogus_span: 0,
                p_slip: 0.0,
                slip: 0,
                branches: 0b11,
                p_nowhole: 0.0,
            });
            let teensy = Setup { in_band: true, partials_pause: true, stream, a_delay_us, b_delay_us, ber: *ber, weak, ..trim_pack(false) };
            for (what, s) in [
                ("restart", Setup { ber_from_s: 5.0, rack_off: [(10.0, 10.05), (0.0, 0.0)], seconds: 25.0, ..teensy }),
                ("cold", Setup { ber_from_s: 0.0, cold: true, seconds: 40.0, ..teensy }),
            ] {
                let row = std::format!("stream {stream:5} {what:7} {name}");
                if !row.contains(pick.as_str()) {
                    continue;
                }
                let r = run(s);
                let t = if what == "restart" { first_after(&r, 10.05) } else { first_after(&r, 0.0) };
                std::println!(
                    "ROW | {row} | muted {} | first beacon {} ms | beacons {} | decoded {} | foreign {}",
                    r.muted,
                    t.map_or("never".into(), |t| std::format!("{t:.0}")),
                    r.stats.beacons,
                    r.stats.decoded,
                    r.foreign_events
                );
            }
        }
    }
}

/// The in-band beacon is assembled and checked per radio (per diversity branch): a window whose
/// periods came half from one radio and half from the other is never put together (both radios'
/// windows lack bits, so neither is checked whole; until 2026-10-18 the pack took each period's
/// bit from the first copy and verified the spliced window), a radio's own whole window
/// verifies, the same window verified on both radios is taken once, and two radios verifying
/// different bodies for one window give the preferred radio's, whole, in either order.
#[test]
fn in_band_beacon_windows_are_per_radio() {
    let plan = BlockPlan::new(&osrf_link_mode::STANDARD, &DUAL_STEREO).unwrap();
    let key = [5u8; KEY_LEN];
    let keys = OneKey(key);
    let profile = plan.profile().map_or(u16::MAX, |p| p.id);
    let window = |gen: u8, base: u32| {
        let mut bytes = [0u8; control::BEACON_LEN];
        Beacon::new(&key, 1, profile, gen, StreamKind::ChaCha20Poly1305).encode(&StreamKey::with_kind(StreamKind::ChaCha20Poly1305, &key, 1), base, &mut bytes);
        bytes
    };
    // radio `branch`'s block of `period` carrying its control bit for beacon `bytes`
    let block = |period: u32, branch: u8, bytes: &[u8; control::BEACON_LEN]| {
        let (_, i) = control::beacon_bit(period).unwrap();
        let mut b = RxBlock { period, len: 39, bytes: [0; MAX_BLOCK_BYTES], branch, partial_bits: 0, rssi_dbm: None };
        if control::payload_bit(bytes, i) {
            b.bytes[38] |= 1;
        }
        b
    };
    let len = control::BEACON_BITS.len_bits;
    let new_audio = || {
        let chan: &'static BlockChannel<NoopRawMutex> = Box::leak(Box::new(Channel::new()));
        let mut a = RxAudio::new(plan, 0, Listen::Stereo, 2, chan.receiver());
        a.set_in_band_control(39);
        a.two_branches = true;
        a
    };

    // half a window from each radio: nothing verifies
    let mut audio = new_audio();
    let w0 = window(0, 0);
    for o in 0..len {
        let br = if o < len / 2 { 0 } else { 1 };
        let _ = audio.take_control_bit(&block(o, br, &w0), &keys);
    }
    // the next window's first bit ends this one on both radios
    let w1 = window(0, 300);
    let _ = audio.take_control_bit(&block(300, 0, &w1), &keys);
    let _ = audio.take_control_bit(&block(300, 1, &w1), &keys);
    assert_eq!(audio.stats.beacons, 0, "a window spliced from both radios was taken");
    // the rest of window 1 from radio B alone (its first bit came above): B's own window
    for o in 1..len {
        let _ = audio.take_control_bit(&block(300 + o, 1, &w1), &keys);
    }
    assert_eq!((audio.stats.beacons, audio.stats.beacons_by), (1, [0, 1]), "radio B's own whole window");

    // both radios whole and clean, B's copies first: taken once, checked on each
    let mut audio = new_audio();
    let mut evs = 0;
    for o in 0..len {
        for br in [1, 0] {
            evs += audio.take_control_bit(&block(o, br, &w0), &keys).is_some() as u32;
        }
    }
    assert_eq!((audio.stats.beacons, audio.stats.beacons_by, audio.stats.ctl_disagree, evs), (1, [1, 1], 0, 1));

    // the two radios verify different bodies (generation 0 on one, 1 on the other) for one
    // window: the preferred radio's (A, branch 0, at switch-on) whichever came first
    let w0b = window(1, 0);
    for (first, want) in [(1u8, 0u8), (0, 0)] {
        let mut audio = new_audio();
        for o in 0..len {
            for br in [first, 1 - first] {
                let w = if br == 0 { &w0 } else { &w0b };
                let _ = audio.take_control_bit(&block(o, br, w), &keys);
            }
        }
        let got = audio.beacon.map(|b| b.generation);
        assert_eq!(got, Some(want), "radio {first} first");
        assert_eq!((audio.stats.beacons_by, audio.stats.ctl_disagree), ([1, 1], 1), "radio {first} first");
    }
}

/// One radio past its knee, the other clean (bench 2026-10-18, xG28 to Si4463 at -16.9 dBm:
/// radio B at a PN9 BER of 4e-2, its copy first in 74 % of periods): the Teensy pack with the
/// weak radio's copies 70 us ahead of the clean one's, its partials paused while muted or
/// unkeyed, streaming and whole-only, B weak and then A weak (the radio preferred at switch-on),
/// each at a control-bit BER of 1e-1: a rack restart (off 10 to 10.05 s, muted until a beacon
/// confirms, MP7) and a cold start (unkeyed, the receiver on the open key).  Each radio's beacon
/// windows hold only its own control bits and are checked on them (`RxAudio::beacon_window`), so
/// the clean radio's windows verify whatever the weak one's copies do.  On `next` (666547d7, the
/// first copy's bit into one window for both radios) each of these stayed muted for the 15 s
/// after the restart and never keyed in 40 s (`beacon_with_control_bit_errors_table`, 25 s and
/// 40 s runs); with per-radio windows, muted 139
/// periods, first beacon 49 ms after the return, keyed at 48 ms (2026-10-18).  Asserted: muted
/// at most 600 periods, keyed within 0.5 s, no foreign-format or unknown-key event.
#[test]
fn pack_runtime_beacon_per_radio_with_one_radio_weak() {
    let first_after = |r: &Run, t_s: f64| r.beacons_at_us.iter().find(|&&t| t as f64 >= t_s * 1e6).map(|&t| t as f64 / 1e3 - t_s * 1e3);
    for stream in [true, false] {
        for (name, ber, a_delay_us, b_delay_us) in [("B 1e-1 and first", [0.0, 1e-1], 70, 0), ("A 1e-1 and first", [1e-1, 0.0], 0, 70)] {
            let teensy = Setup { in_band: true, partials_pause: true, stream, a_delay_us, b_delay_us, ber, ..trim_pack(false) };
            let r = run(Setup { ber_from_s: 5.0, rack_off: [(10.0, 10.05), (0.0, 0.0)], seconds: 20.0, ..teensy });
            let back = first_after(&r, 10.05);
            std::println!(
                "stream {stream}: restart, {name}: muted {} periods, first beacon {back:?} ms after the return, beacons {} (per radio {:?}), foreign {}",
                r.muted, r.stats.beacons, r.stats.beacons_by, r.foreign_events
            );
            assert_eq!(r.stats.reconfirms, 1, "stream {stream}: {name}");
            assert!(r.muted <= 600, "stream {stream}: restart, {name}: muted {} periods", r.muted);
            assert_eq!(r.foreign_events, 0, "stream {stream}: restart, {name}");
            let c = run(Setup { ber_from_s: 0.0, cold: true, seconds: 5.0, ..teensy });
            let keyed = first_after(&c, 0.0);
            std::println!("stream {stream}: cold, {name}: keyed at {keyed:?} ms, beacons per radio {:?}, foreign {}", c.stats.beacons_by, c.foreign_events);
            assert!(keyed.is_some_and(|t| t < 500.0), "stream {stream}: cold, {name}: keyed at {keyed:?} ms");
            assert_eq!(c.foreign_events, 0, "stream {stream}: cold, {name}");
        }
    }
}

/// The single-radio Pico 2 pack (the real radio path) with air bit errors at 2e-2 from 5 s and a
/// rack restart at 10 s (c98982d3's case): printed, not asserted.  Per-radio assembly changes
/// nothing with one radio; c98982d3's known-body confirmation (not taken)
/// brought it from 30 863 muted periods to 380.
#[test]
#[ignore]
fn pack_runtime_restart_one_radio_with_air_bit_errors() {
    let s = Setup { remote_checks: true, partials_pause: true, stream: true, in_band: true, real_phy: true, ber: [2e-2, 0.0], ber_from_s: 5.0, rack_off: [(10.0, 10.05), (0.0, 0.0)], seconds: 25.0, ..trim_pack(true) };
    let r = run(s);
    let back = r.beacons_at_us.iter().find(|&&t| t as f64 >= 10.05e6).map(|&t| t as f64 / 1e3 - 10.05e3);
    std::println!(
        "Pico 2, one radio, air BER 2e-2: muted {} periods, first beacon {back:?} ms after the return, beacons {}, reconfirms {}, decoded {}, foreign {}",
        r.muted, r.stats.beacons, r.stats.reconfirms, r.stats.decoded, r.foreign_events
    );
}

/// A paired take's tie goes to the preferred radio, whichever copy came
/// first.  The preferred radio is the RSSI's (`RssiPref`) while the pack is not streaming
/// (whole blocks only, muted, unkeyed, after a restart) and the radio whose partials stream
/// (`pref_branch`) while it is (`RxAudio::note_streaming`): a tie then never plays the copy
/// that was not streamed.  Until 2026-10-18 the tie went to the copy offered first.  The
/// Teensy pack (two radios, B 70 us behind A), standard mode: one radio's copies carry one
/// unprotected bit flipped every period, so the copies' codewords and tags agree and every
/// paired take is a tie.  Only the periods whose later copy (B's) reached the take pair at all
/// (about 1 in 8 streaming, 1 in 3 whole-only; the rest play A's copy alone: the take
/// does not wait for it).
///
/// Asserted: every paired take is a tie and no copy differing only in unprotected bits wins
/// outright; every tie while not streaming plays the RSSI's radio (25 dB stronger); while
/// streaming, the redos and late groups are those of the same run without RSSI (the ties do
/// not leave the streamed copy); steady streaming takes every tie as streaming, whole blocks
/// none.
#[test]
fn pack_runtime_ties_go_to_the_preferred_radio() {
    let base = Setup {
        core0: Setup::rt1062_core0_estimate(600.0),
        read_us: 120,
        jitter_us: 40,
        remote_checks: true,
        branch_b: true,
        b_delay_us: 70,
        air_setpoint_us: 250,
        // a mode with unprotected bits: since 2026-10-24 no shipping BCH mode has any (every bit
        // under the one codeword, `docs/link/detect_all.md`), so `standard`'s family-7 form (the
        // codeword over the low band only), kept as a lab variant; the pairing code is the same
        mode: &osrf_link_mode::lab::STANDARD_1CW_S,
        seconds: 30.0,
        ber_from_s: 21.0,
        ..Setup::BENCH
    };
    let rssi = |strong: usize| if strong == 1 { [Some(-85), Some(-60)] } else { [Some(-60), Some(-85)] };
    let restart = |s: Setup| Setup { partials_pause: true, in_band: true, rack_off: [(10.0, 12.0), (0.0, 0.0)], ber_from_s: 0.0, seconds: 20.0, ..s };
    for stream in [true, false] {
        for (what, scene, steady) in [
            ("A's unprotected bit flipped", Setup { flip_unprotected: [true, false], ..base }, true),
            ("B's unprotected bit flipped", Setup { flip_unprotected: [false, true], ..base }, true),
            ("rack restart (muted, partials paused), A flipped", restart(Setup { flip_unprotected: [true, false], ..base }), false),
        ] {
            let plain = run(Setup { stream, ..scene });
            for strong in [None, Some(0usize), Some(1)] {
                let owned;
                let r = match strong {
                    None => &plain,
                    Some(x) => {
                        owned = run(Setup { stream, rssi_dbm: rssi(x), ..scene });
                        &owned
                    }
                };
                let name = std::format!("{what}, RSSI {}, stream {stream}", strong.map_or("none".into(), |x| std::format!("{} 25 dB stronger", ["A", "B"][x])));
                std::println!(
                    "{name}:\n  {r:?}\n  muted {} ties played: streaming A {} B {}, not streaming A {} B {}",
                    r.muted, r.stats.ties_streaming[0], r.stats.ties_streaming[1], r.stats.ties_unstreamed[0], r.stats.ties_unstreamed[1]
                );
                assert!(r.ties >= 1000, "{name}: {} ties of {} paired", r.ties, r.paired);
                assert_eq!(r.ties, r.paired, "{name}: ties of paired");
                assert_eq!(r.alternates, 0, "{name}: a copy differing only in unprotected bits won outright");
                let [s, u] = [r.stats.ties_streaming, r.stats.ties_unstreamed];
                assert_eq!(s[0] + s[1] + u[0] + u[1], r.ties, "{name}: ties counted by state");
                if let Some(x) = strong {
                    assert_eq!(u[1 - x], 0, "{name}: a tie while not streaming played the weaker radio");
                    if !stream || !steady {
                        assert!(u[x] > 0, "{name}: no tie while not streaming");
                    }
                }
                if stream {
                    assert_eq!((r.redos, r.late_groups), (plain.redos, plain.late_groups), "{name}: redos and late groups against no RSSI");
                    if steady {
                        assert_eq!(u[0] + u[1], 0, "{name}: steady streaming");
                    }
                } else {
                    assert_eq!(s[0] + s[1], 0, "{name}: whole blocks only never stream");
                }
            }
        }
    }
}

/// `RssiPref`: no preference until both radios handed up a level; the tie moves to the other
/// radio only once its ~1.4 s average is more than 3 dB above the preferred one's, and stays
/// while the two are within the margin (no flapping).
#[test]
fn rssi_preference_has_hysteresis() {
    let mut p = RssiPref::new();
    assert_eq!(p.preferred(), None);
    p.note(1, -60);
    assert_eq!(p.preferred(), None, "one radio's level only");
    p.note(0, -80);
    assert_eq!(p.preferred(), Some(1), "B 20 dB above A from the first levels");
    // A comes up to 2 dB above B and stays: within the margin, B stays preferred
    for _ in 0..20_000 {
        p.note(0, -58);
        p.note(1, -60);
    }
    assert_eq!(p.preferred(), Some(1), "2 dB is within the 3 dB margin: {:?}", p.average_dbm());
    // A 6 dB above: the tie moves to A within the average's span, not at once
    let mut moved_at = None;
    for i in 0..20_000u32 {
        p.note(0, -54);
        p.note(1, -60);
        if moved_at.is_none() && p.preferred() == Some(0) {
            moved_at = Some(i);
        }
    }
    let at = moved_at.expect("A 6 dB above B: the tie moves to A");
    assert!(at > 100 && at < 8192, "moved after {at} blocks a radio");
    // back to level, alternating 1 dB either way: stays on A
    for i in 0..20_000 {
        p.note(0, if i % 2 == 0 { -59 } else { -61 });
        p.note(1, -60);
        assert_eq!(p.preferred(), Some(0));
    }
}
/// Per-radio beacon windows with the RSSI's tie preference: radio A weak (control-bit and block
/// BER 4e-2) and its copies 70 us first, B clean, A's RSSI 20 dB under B's (the RSSI names the
/// clean radio) or 20 dB over it (misleading: the RSSI names the weak one), a cold start and a
/// rack restart, streaming and whole-only.  The beacon is taken from whichever radio's own
/// window verifies, so the RSSI changes nothing about when (it enters only a paired take's tie
/// and the rare window both radios verify with different bodies).  Asserted: keyed within
/// 0.5 s, muted at most 600 periods after the restart, no foreign-format or unknown-key event.
#[test]
fn pack_runtime_beacon_per_radio_with_rssi_preference() {
    let first_after = |r: &Run, t_s: f64| r.beacons_at_us.iter().find(|&&t| t as f64 >= t_s * 1e6).map(|&t| t as f64 / 1e3 - t_s * 1e3);
    for stream in [true, false] {
        for (name, rssi_dbm) in [("A's RSSI 20 dB under B's", [Some(-85), Some(-65)]), ("misleading: A's RSSI 20 dB over B's", [Some(-65), Some(-85)])] {
            let teensy = Setup { in_band: true, partials_pause: true, stream, a_delay_us: 0, b_delay_us: 70, ber: [4e-2, 0.0], rssi_dbm, ..trim_pack(false) };
            let c = run(Setup { ber_from_s: 0.0, cold: true, seconds: 5.0, ..teensy });
            let keyed = first_after(&c, 0.0);
            std::println!(
                "stream {stream}: cold, A 4e-2 and first, {name}: keyed at {keyed:?} ms, beacons per radio {:?}, disagree {}, decoded {}, concealed {}, foreign {}",
                c.stats.beacons_by, c.stats.ctl_disagree, c.stats.decoded, c.stats.concealed, c.foreign_events
            );
            assert!(keyed.is_some_and(|t| t < 500.0), "stream {stream}: cold, {name}: keyed at {keyed:?} ms");
            assert_eq!(c.foreign_events, 0);
            let r = run(Setup { ber_from_s: 5.0, rack_off: [(10.0, 10.05), (0.0, 0.0)], seconds: 20.0, ..teensy });
            std::println!(
                "stream {stream}: restart, A 4e-2 and first, {name}: muted {} periods, first beacon {:?} ms after the return, beacons per radio {:?}, decoded {}, concealed {}, foreign {}",
                r.muted, first_after(&r, 10.05), r.stats.beacons_by, r.stats.decoded, r.stats.concealed, r.foreign_events
            );
            assert_eq!(r.stats.reconfirms, 1);
            assert!(r.muted <= 600, "stream {stream}: restart, {name}: muted {} periods", r.muted);
            assert_eq!(r.foreign_events, 0);
        }
    }
}

/// The bench's chain on the `dual_gapless` carrier: the rack's pump sending each block a group
/// at a time (`TxPump::step_streamed`, as the VisionCB rack does) through the stream PHY's
/// framer (`phy::DUAL_RAW`: the 8-bit sync word's 39-byte blocks), the bits into the pack's
/// stream PHY, and every whole block it hands up checked by a receiver: every one decodes.
/// The first 8-bit-sync bench images (2026-10-25) locked, decoded the in-band labels and failed
/// every audio block's check.
#[test]
fn streamed_rack_blocks_decode_through_the_dual_raw_framing() {
    let (whole, decoded, first, lens) = stream_through_dual_raw(&osrf_link_mode::STANDARD, &DUAL_STEREO);
    assert!(whole > 800, "{whole} blocks deframed");
    assert!(decoded + 3 >= whole, "{decoded} of {whole} blocks decoded (first period {first:?})");
    assert_eq!(lens, [39].into(), "every block behind the 8-bit sync word");
}

/// `high_quality` keeps the 16-bit sync word and its 38-byte block on the `dual_gapless` carrier
/// (`LinkMode::dual_frame_bytes`, 2026-10-25), `standard` the 8-bit one and 39: a rack and a
/// pack of each lock and decode through the one `DUAL_RAW` shape, every block in its mode's
/// format.
#[test]
fn high_quality_streams_on_the_16_bit_sync_word_and_standard_on_the_8_bit() {
    use osrf_link_mode::{HIGH_QUALITY, STANDARD};
    let rows: [(&'static LinkMode, &'static [Width], usize); 2] = [(&HIGH_QUALITY, &osrf_link_mode::SINGLE_STEREO, 38), (&STANDARD, &DUAL_STEREO, 39)];
    for (mode, layout, bytes) in rows {
        assert_eq!(mode.dual_frame_bytes(osrf_stream::phy::DUAL_RAW.format.payload_bytes as usize), bytes);
        let (whole, decoded, first, lens) = stream_through_dual_raw(mode, layout);
        assert!(whole > 800, "{}: {whole} blocks deframed", mode.name);
        assert!(decoded + 3 >= whole, "{}: {decoded} of {whole} blocks decoded (first period {first:?})", mode.name);
        assert_eq!(lens, [bytes as u8].into(), "{}", mode.name);
    }
}

/// 900 blocks of `mode` on `layout` from a rack's streamed steps through the `DUAL_RAW` stream
/// PHY to a receiver of mix 0: (whole blocks, decoded, the first period, the block lengths seen).
fn stream_through_dual_raw(mode: &'static LinkMode, layout: &'static [Width]) -> (u32, u32, Option<u32>, std::collections::BTreeSet<u8>) {
    use osrf_stream::phy::{BitPort, StreamPhy, DUAL_RAW};
    use std::cell::RefCell;
    use std::rc::Rc;
    #[derive(Clone)]
    struct Wire(Rc<RefCell<VecDeque<u32>>>);
    impl BitPort for Wire {
        type Error = core::convert::Infallible;
        async fn write(&mut self, words: &[u32]) -> Result<(), Self::Error> {
            self.0.borrow_mut().extend(words.iter().copied());
            Ok(())
        }
        async fn read(&mut self, words: &mut [u32]) -> Result<usize, Self::Error> {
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
    struct Sine(u32);
    impl osrf_audio::io::MixFeed for Sine {
        type Error = ();
        async fn read_mixes(&mut self, out: &mut [MixBlock]) -> Result<(), ()> {
            for g in 0..GROUPS_PER_BLOCK {
                for i in 0..GROUP {
                    let n = (self.0 as usize * SAMPLES_PER_BLOCK + g * GROUP + i) as f32;
                    let v = ((n * 0.031).sin() * 3_000_000.0) as i32;
                    for m in out.iter_mut() {
                        m.left[g][i] = v;
                        m.right[g][i] = -v / 2;
                    }
                }
            }
            self.0 += 1;
            Ok(())
        }
    }
    trait Both: Encoder + Decoder {}
    impl<T: Encoder + Decoder> Both for T {}
    // (`high_quality`'s 10-bit band 0 takes the 10-bit build, as a board running it would)
    let codec = |w: Width| -> std::boxed::Box<dyn Both> {
        let Codec::Subband(c) = mode.codec(w) else { unreachable!() };
        if c.alloc_a.iter().chain(c.alloc_b.iter()).any(|&b| b > 8) {
            std::boxed::Box::new(osrf_codec::hq::fx::SubbandAdpcmFx::new(*c))
        } else {
            std::boxed::Box::new(SubbandAdpcmFx::new(*c))
        }
    };
    let plan = BlockPlan::new(mode, layout).unwrap();
    let key = [5u8; KEY_LEN];
    let payload = DUAL_RAW.format.payload_bytes as usize;
    let wire = Wire(Rc::new(RefCell::new(VecDeque::new())));
    let mut tx = StreamPhy::new(wire.clone(), &DUAL_RAW);
    let mut rx = StreamPhy::new(wire, &DUAL_RAW);
    osrf_phy_api::block_on(tx.configure(&())).unwrap();
    osrf_phy_api::block_on(rx.configure(&())).unwrap();
    let mut pump = TxPump::new(plan, &key, 77, FrameLayout::bare(payload), &["Mix A", "Mix B", "Mix C", "Mix D"][..layout.len()], StreamKind::ChaCha20Poly1305);
    assert!(pump.set_in_band_control(payload));
    let mut recv = Receiver::new(plan, StreamKey::with_kind(StreamKind::ChaCha20Poly1305, &key, 77), 0, Listen::Stereo);
    let mut encs: Vec<std::boxed::Box<dyn Both>> = layout.iter().map(|&w| codec(w)).collect();
    let mut dec = codec(layout[0]);
    let mut feed = Sine(0);
    let (mut whole, mut decoded, mut first, mut lens) = (0u32, 0u32, None, std::collections::BTreeSet::new());
    for _ in 0..900 {
        let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| e.as_mut() as &mut dyn Encoder).collect();
        osrf_phy_api::block_on(pump.step_streamed(&mut tx, &mut feed, &mut er, None)).unwrap();
        let mut buf = [0u8; 128];
        while let Ok(m) = osrf_phy_api::block_on(rx.rx(&mut buf)) {
            if m.partial_bits != 0 || !m.crc_ok {
                continue;
            }
            whole += 1;
            lens.insert(m.len as u8);
            first.get_or_insert(m.period);
            recv.offer(m.period, &buf[..m.len]);
            let mut out = MixBlock::SILENCE;
            if matches!(recv.take(m.period, dec.as_mut() as &mut dyn Decoder, &mut out), Outcome::Decoded { .. }) {
                decoded += 1;
            }
        }
    }
    (whole, decoded, first, lens)
}

/// The rack and the pack size their blocks the same way: the `dual_gapless` shape's block (what
/// both frame) is the radio profile's (what both plan), and `standard`'s two stereo mixes fill it
/// but for the control bit.  The first 8-bit-sync rack image planned 38 bytes in a 39-byte frame
/// (a stale `osrf-link-mode` artifact), and its pack gated every block (bench, 2026-10-25).
/// Each mode against its own block ([`LinkMode::dual_frame_bytes`]): the shape frames it (39
/// bytes behind the 8-bit sync word, 38 behind the 16-bit one), every 1 Mb/s plan of the mode
/// fits it with the control bit, and a mode is on the 16-bit sync word exactly when all its
/// plans fit 38 bytes (`high_quality`, `low_latency`).
#[test]
fn the_carrier_block_is_the_radio_profiles_and_the_plans_fill_it() {
    use osrf_stream::phy::DUAL_RAW;
    let shape = DUAL_RAW.format.payload_bytes as usize;
    assert_eq!(shape, osrf_link_mode::radio::SI4463_DUAL_1M.block_payload_bytes);
    assert_eq!(DUAL_RAW.format, osrf_stream::DUAL_994K_S8);
    assert_eq!(DUAL_RAW.alt_format, Some(osrf_stream::DUAL_994K));
    let plan = BlockPlan::new(&osrf_link_mode::STANDARD, &DUAL_STEREO).unwrap();
    assert_eq!(plan.bytes(), shape);
    assert_eq!(plan.total_bits + 1, shape as u32 * 8);
    let sync16: Vec<&str> = osrf_link_mode::ALL.iter().chain(osrf_link_mode::WIDE_MODES.iter()).filter(|m| m.dual_sync16()).map(|m| m.name).collect();
    assert_eq!(sync16, ["low_latency", "high_quality"]);
    for m in osrf_link_mode::ALL.iter().chain(osrf_link_mode::WIDE_MODES.iter()) {
        let bytes = m.dual_frame_bytes(shape);
        assert!(DUAL_RAW.carries(bytes), "{}", m.name);
        let want = if m.dual_sync16() { osrf_stream::DUAL_994K } else { osrf_stream::DUAL_994K_S8 };
        assert_eq!(want.payload_bytes as usize, bytes, "{}", m.name);
        let mut all_fit_38 = true;
        for (_, l) in osrf_link_mode::layouts::offered(m, &osrf_link_mode::radio::SI4463_DUAL_1M) {
            let p = BlockPlan::new(m, l).unwrap();
            assert!(p.total_bits < bytes as u32 * 8, "{} {l:?}: {} bits in {bytes} bytes", m.name, p.total_bits);
            all_fit_38 &= p.total_bits < osrf_stream::DUAL_994K.payload_bytes as u32 * 8;
        }
        assert_eq!(all_fit_38, m.dual_sync16(), "{}", m.name);
    }
}

/// A pack that reset (a fault: the watchdog, a panic, not a power cycle) starts with the clocks'
/// difference it held before (`DacTrim::restore_offset`; the Teensy pack keeps it in RAM that a
/// reset leaves, `pack.rs`).  Asserted for the Teensy pack (`trim_pack`) at +-8 ppm: kept right,
/// the output on at least a second sooner than a cold start, with no more failed takes or
/// concealments after it than the cold start's (+5); kept 30 ppm wrong either way (another rack
/// under the same key), still on no later than a cold start and recovered as
/// `assert_recovered` from 30 s.
#[test]
fn pack_runtime_restored_clock_fit() {
    let base = trim_pack(false);
    for ppm in [8.0, -8.0] {
        let cold = run(Setup { crystal_ppm: ppm, ..base });
        let (cold_on, _, _) = cold.output_on().expect("cold start heard");
        let (cold_gated, cold_concealed) = cold.after_on();
        std::println!("crystal {ppm:+} ppm, cold start: output on {:?}, after: {:?}", cold.output_on(), cold.after_on());
        for (what, kept) in [("kept", ppm as f32), ("kept 30 ppm high", ppm as f32 + 30.0), ("kept 30 ppm low", ppm as f32 - 30.0)] {
            let r = run(Setup { crystal_ppm: ppm, trim_restored_ppm: Some(kept), ..base });
            let name = std::format!("crystal {ppm:+} ppm, {what} ({kept:+} ppm)");
            let on = r.output_on();
            let (gated, concealed) = r.after_on();
            std::println!("{name}: output on {on:?}, after: {:?}; from 30 s: {:?}", r.after_on(), trim_tail(&r, 30.0));
            let (t, _, _) = on.expect("heard");
            assert!(t <= cold_on, "{name}: output on at {t:.1} s, the cold start's {cold_on:.1} s");
            if what == "kept" {
                assert!(t <= cold_on - 1.0, "{name}: output on at {t:.1} s, not a second before the cold start's {cold_on:.1} s");
                assert!(gated <= cold_gated + 5 && concealed <= cold_concealed + 5, "{name}: after the output on {gated} failed takes, {concealed} concealed; cold start {cold_gated}, {cold_concealed}");
            }
            assert_recovered(&r, 30.0, ppm, 100, &name);
        }
    }
}

/// Whole blocks (no streaming: the Teensy pack in every mode but direct since 7e7ac3ae) on two
/// radios, radio A's copy of every period first and damaged every 7th, radio B's clean 70 or
/// 150 us behind, at the pack's 250 us setpoint.  The take of a damaged first copy waits a step
/// for B's (`RxAudio::take_waits`): from the output coming on no take fails (before, every
/// damaged copy was concealed with B's clean copy in hand, ~860 a second here; bench
/// 2026-10-31, radio A slipping), and from 10 s (the trim settled: a waited block lands ~skew
/// later, which the DAC's start-up place has no room for) the DAC conceals 1-2 periods in 30 s.
/// With radio B silent nothing waits for it: the DAC conceals no more than with one radio.
#[test]
fn pack_runtime_whole_blocks_wait_for_the_other_copy() {
    let base = Setup { stream: false, branch_b: true, b_delay_us: 70, air_setpoint_us: 250, core0: Setup::rt1062_core0_estimate(600.0), read_us: 120, jitter_us: 40, mode: &osrf_link_mode::STANDARD, seconds: 40.0, damage_every: [7, 0], ..Setup::BENCH };
    let from = |r: &Run, t0: f64| r.timeline.last().map_or(0, |l| l.concealed) - r.timeline.iter().filter(|l| l.t_s <= t0).last().map_or(0, |l| l.concealed);
    for (name, s) in [("B +70 us", base), ("B +150 us", Setup { b_delay_us: 150, ..base })] {
        let r = run(s);
        std::println!("{name}: {r:?}\n  on {:?} after {:?} from 10 s {} mismatched at {:?}", r.output_on(), r.after_on(), from(&r, 10.0), r.mismatched_at);
        assert_eq!(r.resyncs, 0, "{name}: playout resyncs");
        assert!(r.output_on().is_some_and(|(t, _, _)| t <= 4.5), "{name}: output on {:?}", r.output_on());
        assert_eq!(r.after_on().0, 0, "{name}: {} failed takes from the output on", r.after_on().0);
        assert!(from(&r, 10.0) <= 10, "{name}: {} DAC concealments from 10 s", from(&r, 10.0));
    }
    let one = run(Setup { branch_b: false, ..base });
    let silent = run(Setup { damage_every: [7, 1], lose: [false, true], ..base });
    std::println!("one radio: {one:?}\nB silent: {silent:?}");
    assert!(silent.after_on().1 <= one.after_on().1 + 25, "B silent: concealed {} from the output on, one radio {}", silent.after_on().1, one.after_on().1);
}
