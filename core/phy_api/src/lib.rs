// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg_attr(not(feature = "std"), no_std)]
#![allow(async_fn_in_trait)]

//! The radio boundary (`PLATFORM_PLAN.md` §4.2, D4).
//!
//! Everything above this crate (transport, audio pump, MIDI runtime,
//! diversity merge) talks to a radio only through [`Phy`] and reads what
//! the radio can do from [`PhyCaps`] once at start-up.  A radio adapter in
//! `drivers/phy/*` implements [`Phy`]; the four planned adapters map onto
//! it like this:
//!
//! | | SX1262 (MIDI) | Si4463 direct mode | Si4463 packet mode | wideband FPGA |
//! |---|---|---|---|---|
//! | [`PhyKind`] | `PacketRadio` | `ContinuousStream` | `PacketRadio` | `Superframe` |
//! | slot period | on demand (0) | 500 µs | 500–1000 µs | ~1 ms superframe |
//! | tx slots | 1 × ≤64 B | 1 × ~40 B | 1 × ≤64 B | 8 down + N up |
//! | FEC | none, software adds | none, software adds | none | internal LDPC |
//! | CRC | internal | none, software adds | internal | internal |
//! | sync tick | no | yes | no | yes |
//!
//! Two things the trait must already express for the wideband PHY to be
//! "just another radio layer" (§4.4): **several sub-slots per period** and
//! **PHY-internal FEC**.  Both are in [`PhyCaps`] and both have simulator
//! tests so they cannot rot.
//!
//! The simulator ([`sim`], feature `sim`, host only) is the PHY the desktop
//! transport tests run against: configurable caps, loss and burst models,
//! bit errors, delay and reorder.

#[cfg(feature = "sim")]
pub mod sim;

/// Bench: a future wrapped so that the cycles spent in each of its polls
/// (the DWT counter; wall cycles, nested interrupts included) accumulate in
/// a static, with a poll count.  `timed(fut, &CYCLES, &POLLS).await`.
pub struct Timed<F> {
    f: F,
    cycles: &'static core::sync::atomic::AtomicU32,
    polls: &'static core::sync::atomic::AtomicU32,
}
pub fn timed<F: core::future::Future>(
    f: F,
    cycles: &'static core::sync::atomic::AtomicU32,
    polls: &'static core::sync::atomic::AtomicU32,
) -> Timed<F> {
    Timed { f, cycles, polls }
}
#[inline(always)]
fn dwt_cycles() -> u32 {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::ptr::read_volatile(0xE000_1004 as *const u32)
    }
    #[cfg(not(target_arch = "arm"))]
    {
        0
    }
}
impl<F: core::future::Future> core::future::Future for Timed<F> {
    type Output = F::Output;
    fn poll(self: core::pin::Pin<&mut Self>, cx: &mut core::task::Context<'_>) -> core::task::Poll<F::Output> {
        // SAFETY: `f` is never moved out of the pinned wrapper
        let this = unsafe { self.get_unchecked_mut() };
        let c0 = dwt_cycles();
        let r = unsafe { core::pin::Pin::new_unchecked(&mut this.f) }.poll(cx);
        this.cycles.fetch_add(dwt_cycles().wrapping_sub(c0), core::sync::atomic::Ordering::Relaxed);
        this.polls.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        r
    }
}

/// The payload bit counts at which a stream PHY's block still arriving is worth handing up
/// (`RxMeta::partial_bits`): where each of the receiver's groups is whole, set by the audio
/// side.  A partial goes up only when it crosses one not yet crossed; all zero, after every
/// read.  Each hand-up cost the pack's radio task ~2.7 kcycles beyond its read, and after
/// every read there were ~4 a block (2026-10-01).
pub static PARTIAL_AT_BITS: [core::sync::atomic::AtomicU16; 4] = [const { core::sync::atomic::AtomicU16::new(0) }; 4];
/// The audio side cannot use partial blocks now (before its first checked block, or after a
/// failed one until one passes: it streams nothing then), so a stream PHY hands none up.
/// Handed up anyway they kept the streaming pack's audio task behind while it waited for its
/// first beacon, whole blocks were dropped, the beacon never completed and the pack sat gated
/// for ~20 s (bench, 2026-10-02).
pub static PARTIALS_PAUSED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// How many of [`PARTIAL_AT_BITS`] `bits` payload bits have crossed (`None`: none are set).
pub fn partial_steps_crossed(bits: u16) -> Option<usize> {
    let mut set = false;
    let mut n = 0;
    for t in PARTIAL_AT_BITS.iter() {
        let t = t.load(core::sync::atomic::Ordering::Relaxed);
        if t != 0 {
            set = true;
            if bits >= t {
                n += 1;
            }
        }
    }
    set.then_some(n)
}

/// How the radio presents air time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhyKind {
    /// Send a frame whenever asked; receive whole frames as they arrive.
    PacketRadio,
    /// A continuous bitstream the adapter frames itself; a TX slot opens
    /// every `slot_period_us` and RX delivers one frame per period.
    ContinuousStream,
    /// A fixed superframe with several sub-slots per period.
    Superframe,
}

/// Direction of a slot as seen from the transmitter of the audio (rack / MIDI TX).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// Rack → pack (audio), or MIDI TX → RX.
    Down,
    /// Pack → rack (telemetry, later microphone audio).
    Up,
}

/// One sub-slot of the period.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotDesc {
    pub id: u8,
    /// Payload bytes the slot carries (after the PHY's own framing/FEC).
    pub bytes: u16,
    pub dir: Dir,
}

/// Whether the PHY corrects errors itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FecCaps {
    /// Software (`core/fec`) must add FEC if the profile wants it.
    None,
    /// The PHY corrects errors; software FEC is skipped.  `rate` is the
    /// code rate as (numerator, denominator), informational.
    Internal { rate: (u8, u8) },
}

/// Whether the PHY checks frame integrity itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrcCaps {
    /// Software must add a check; `RxMeta::crc_ok` is always `true`.
    None,
    /// `RxMeta::crc_ok` is meaningful.
    Internal,
}

/// Which measurements come back with a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct MetaCaps {
    pub rssi: bool,
    pub snr: bool,
    /// The PHY has internal diversity and reports the branch in `RxMeta::antenna`.
    pub antenna: bool,
}

/// Periods the PHY takes for its own signalling and never carries a
/// block for: `blocks` consecutive periods ending at `phase` in every
/// `interval` (a stream PHY's packet-handler header and its settle
/// period).  `interval` 0 = none.  Both ends leave those periods out of
/// the audio timeline: the transmitter reads no input for them and the
/// receiver plays nothing for them, so the audio runs 0.3 % slower than
/// the period clock and the rate matchers at both ends absorb it --
/// concealing them instead put a tick on every one (2026-09-25).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DropSchedule {
    pub interval: u32,
    pub phase: u32,
    pub blocks: u32,
}

impl DropSchedule {
    pub const NONE: DropSchedule = DropSchedule { interval: 0, phase: 0, blocks: 0 };
    /// The first dropped period's offset within an interval.
    const fn start(&self) -> u32 {
        (self.phase + self.interval + 1 - self.blocks) % self.interval
    }
    /// Whether `period` is dropped.
    pub const fn drops(&self, period: u32) -> bool {
        if self.interval == 0 {
            return false;
        }
        let n = self.interval;
        (period % n + n - self.start()) % n < self.blocks
    }
    /// Dropped periods in `0..period`.
    pub const fn count_up_to(&self, period: u32) -> u32 {
        if self.interval == 0 {
            return 0;
        }
        let n = self.interval as u64;
        // shift so the dropped run starts at offset 0, then count in [0, x)
        let s0 = (n - self.start() as u64) % n;
        (Self::before(s0 + period as u64, n, self.blocks as u64) - Self::before(s0, n, self.blocks as u64)) as u32
    }
    /// Offsets in `0..x` whose remainder mod `n` is below `blocks`.
    const fn before(x: u64, n: u64, blocks: u64) -> u64 {
        let r = x % n;
        (x / n) * blocks + if r < blocks { r } else { blocks }
    }
}

/// What a PHY can do.  Read once at init by the slot mapper and runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhyCaps {
    pub kind: PhyKind,
    /// Periods the PHY keeps for itself (see [`DropSchedule`]).
    pub drops: DropSchedule,
    /// How often a TX slot opens; 0 = on demand (packet radios).
    pub slot_period_us: u32,
    pub tx_slots: &'static [SlotDesc],
    pub rx_slots: &'static [SlotDesc],
    pub fec: FecCaps,
    pub crc: CrcCaps,
    /// Delivers an air-frame tick for clock recovery (`RxMeta::sync_tick`).
    pub sync_tick: bool,
    pub meta: MetaCaps,
    pub freq_min_khz: u32,
    pub freq_max_khz: u32,
    pub freq_step_khz: u32,
    pub tx_power_min_dbm: i8,
    pub tx_power_max_dbm: i8,
}

impl PhyCaps {
    pub fn tx_slot(&self, id: u8) -> Option<&SlotDesc> {
        self.tx_slots.iter().find(|s| s.id == id)
    }
    pub fn rx_slot(&self, id: u8) -> Option<&SlotDesc> {
        self.rx_slots.iter().find(|s| s.id == id)
    }
    /// Payload bytes per second in one direction, summed over the TX
    /// slots (0 for on-demand packet radios, whose rate depends on use).
    pub fn bytes_per_second(&self, dir: Dir) -> u32 {
        if self.slot_period_us == 0 {
            return 0;
        }
        let per_period: u32 = self
            .tx_slots
            .iter()
            .filter(|s| s.dir == dir)
            .map(|s| s.bytes as u32)
            .sum();
        (per_period as u64 * 1_000_000 / self.slot_period_us as u64) as u32
    }
}

/// A TX opportunity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TxSlot {
    /// Sub-slot to fill.  Packet radios and single-slot streams use 0.
    pub slot: u8,
    /// Period counter since `configure`; wraps.  Superframe and stream PHYs
    /// open every sub-slot of a period in ascending id before the counter
    /// advances.
    pub period: u32,
}

/// What came with a received frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RxMeta {
    pub slot: u8,
    pub len: usize,
    /// Period counter at the receiver; on PHYs with a sync tick it is the
    /// air-frame count and `sync_tick` says this frame carried the tick.
    pub period: u32,
    pub rssi_dbm: Option<i16>,
    pub snr_db: Option<i8>,
    /// Diversity branch that produced the frame (0 when the PHY has none).
    pub antenna: u8,
    /// `false` when `CrcCaps::Internal` and the check failed, or when a
    /// stream PHY's own framing check (its sync word) failed; the bytes
    /// are still delivered so software can decide.
    pub crc_ok: bool,
    pub sync_tick: bool,
    /// 0: the whole frame.  Otherwise a stream PHY's block still arriving (D49): the first
    /// `partial_bits` bits of its payload are in the buffer, `len` bytes of them, and the
    /// whole block follows later as a frame of its own.
    pub partial_bits: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhyError {
    /// Bad `Config`, frequency or power for this PHY.
    Config,
    /// Bus, pin or chip failure.
    Io,
    /// The slot closed before the frame was handed over, or no frame arrived.
    Timeout,
    /// Frame longer than `max_frame_len(slot)`, or unknown slot id.
    Frame,
    /// Operation not supported by this PHY kind (e.g. `rx` on a TX-only slot).
    Unsupported,
}

/// A radio, as the transport sees it.
pub trait Phy {
    /// Radio-specific settings: GFSK parameters, a PHY id + MCS, or a
    /// superframe layout.  Baked from the profile config.
    type Config;

    fn caps(&self) -> &PhyCaps;
    async fn configure(&mut self, cfg: &Self::Config) -> Result<(), PhyError>;
    async fn set_frequency_khz(&mut self, khz: u32) -> Result<(), PhyError>;
    async fn set_tx_power_dbm(&mut self, dbm: i8) -> Result<(), PhyError>;
    /// Wait for the next TX opportunity.  Packet radios return at once;
    /// stream and superframe PHYs return when the slot opens.
    async fn next_tx_slot(&mut self) -> TxSlot;
    /// Hand `bytes` to the PHY for `slot`.  Must be called before the slot's
    /// deadline; the PHY frames, checks and (if internal) codes them.
    async fn tx(&mut self, slot: u8, bytes: &[u8]) -> Result<(), PhyError>;
    /// A frame in parts (D49 S3: a rack sending each group as soon as it is encoded): begin
    /// `slot`'s frame, hand its bytes over in order with [`Self::tx_part`], and end it with
    /// [`Self::tx_end`].  On the air it is the frame [`Self::tx`] would send for the same
    /// bytes.  Only a stream PHY can; the others refuse at the begin.
    async fn tx_begin(&mut self, _slot: u8) -> Result<(), PhyError> {
        Err(PhyError::Unsupported)
    }
    async fn tx_part(&mut self, _bytes: &[u8]) -> Result<(), PhyError> {
        Err(PhyError::Unsupported)
    }
    async fn tx_end(&mut self) -> Result<(), PhyError> {
        Err(PhyError::Unsupported)
    }
    /// Move the transmit symbol rate by `steps` of the radio's finest data-rate setting,
    /// leaving the carrier where it is (plan D61: a rack following a console clock trims the
    /// symbol rate, never the carrier).  Returns the total offset from the configured rate, in
    /// steps.  Radios that cannot refuse.
    async fn trim_symbol_rate(&mut self, _steps: i32) -> Result<i32, PhyError> {
        Err(PhyError::Unsupported)
    }
    /// The radio profile (`osrf_link_mode::radio` id) this radio runs, for radios that know
    /// more than one.
    fn radio_profile(&self) -> Option<u8> {
        None
    }
    /// Run radio profile `id` from now on: modulation, rate and block framing
    /// (`docs/link/mode_profile_id.md` MP4).  A rack calls it at the period its switch is due; a
    /// pack while it scans its list of profiles (both of its radios together).
    /// What arrives meanwhile is lost.  Radios that run one profile refuse (the Si4463 stream
    /// PHYs today); the FG23 PHY is to implement it.
    async fn set_radio_profile(&mut self, _id: u8) -> Result<(), PhyError> {
        Err(PhyError::Unsupported)
    }
    /// Receive the next frame into `buf`.
    async fn rx(&mut self, buf: &mut [u8]) -> Result<RxMeta, PhyError>;
    async fn rssi_inst(&mut self) -> Result<i16, PhyError>;
    /// The frames from the next on are `bytes` long: a carrier that frames blocks of two
    /// lengths in two formats (`osrf_stream::phy::Shape::alt_format`, the `dual_gapless`
    /// carrier's 16- and 8-bit sync words) picks the format by it.  The others ignore it.
    fn set_frame_bytes(&mut self, _bytes: usize) {}
    /// Longest payload `tx(slot, …)` accepts.
    fn max_frame_len(&self, slot: u8) -> usize;
    /// Whether the PHY itself takes `period` (see [`DropSchedule`]): the
    /// block handed to `tx` for it is not sent.
    fn drops(&self, period: u32) -> bool {
        self.caps().drops.drops(period)
    }
}

/// Drive a future that never actually waits (the simulator, unit tests).
/// Panics if the future pends: a real PHY must run on an executor.
#[cfg(feature = "std")]
pub fn block_on<F: core::future::Future>(f: F) -> F::Output {
    use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
    fn noop(_: *const ()) {}
    fn clone(p: *const ()) -> RawWaker {
        RawWaker::new(p, &VTABLE)
    }
    static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, noop, noop, noop);
    let waker = unsafe { Waker::from_raw(RawWaker::new(core::ptr::null(), &VTABLE)) };
    let mut cx = Context::from_waker(&waker);
    let mut f = core::pin::pin!(f);
    match f.as_mut().poll(&mut cx) {
        Poll::Ready(v) => v,
        Poll::Pending => panic!("block_on: future pended; this PHY needs an executor"),
    }
}

#[cfg(test)]
mod drop_schedule_tests {
    use super::DropSchedule;

    /// The stream header: the settle period and the header period end at `phase`.
    #[test]
    fn drops_the_run_ending_at_phase_and_counts_it() {
        let d = DropSchedule { interval: 750, phase: 375, blocks: 2 };
        assert!(!d.drops(373) && d.drops(374) && d.drops(375) && !d.drops(376));
        assert!(d.drops(750 + 374) && d.drops(750 + 375));
        assert!(!DropSchedule::NONE.drops(0));
        for p in (0..4000).step_by(7) {
            let brute = (0..p).filter(|&q| d.drops(q)).count() as u32;
            assert_eq!(d.count_up_to(p), brute, "count_up_to({p})");
        }
        assert_eq!(DropSchedule::NONE.count_up_to(12345), 0);
        // a run at the start of the interval
        let e = DropSchedule { interval: 24, phase: 0, blocks: 1 };
        assert!(e.drops(0) && !e.drops(1) && e.drops(24));
        for p in 0..100 {
            let brute = (0..p).filter(|&q| e.drops(q)).count() as u32;
            assert_eq!(e.count_up_to(p), brute, "count_up_to({p})");
        }
    }
}

/// Bench: how old the last bit of the block a PHY's `rx` just returned was at that return, in
/// the receiving core's cycles, for a PHY that can tell (a bit-stream PHY sets it on each
/// return); `u32::MAX` otherwise.  The pack's radio task takes it after each `rx`.
pub static RX_LAST_BIT_AGE_CYC: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);
