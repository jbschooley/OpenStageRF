// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![allow(async_fn_in_trait)]

//! [`Phy`] over the Si4463 in synchronous direct mode (plan A5).  **Not
//! yet run on hardware.**
//!
//! The chip is brought up with a [`Setup`] like the packet adapter does,
//! then its modulator is fed bit by bit: on a transmitter the chip clocks
//! `TX_DATA_CLK` out and samples `TX_DATA` in, on a receiver it clocks
//! `RX_DATA_CLK` and `RX_DATA` out.  A board supplies a [`BitPort`] that
//! moves 32-bit words on those clocks (PIO and DMA on the RP2350), and
//! [`StreamPhy`] does the in-band framing, so this adapter only owns the
//! chip: it configures the pins for the role the first `tx` or `rx` call
//! reveals, starts the chip transmitting or receiving, and answers RSSI.
//!
//! A unit is a transmitter or a receiver, so both roles use the same two
//! chip GPIOs (`data_gpio`, `clk_gpio`) and the other two stay free for
//! an RF switch.  Open questions for the bench, all marked in the driver:
//! the clock edge the chip samples `TX_DATA` on, how 4-GFSK symbols are
//! clocked on one data pin (R2), and re-acquisition after a fade (R1).

use embedded_hal::digital::OutputPin;
use embedded_hal_async::{delay::DelayNs, digital::Wait, spi::SpiDevice};
use osrf_phy_api::{Phy, PhyCaps, PhyError, RxMeta, TxSlot};
use osrf_radio_si446x::health::{rf_switch_command, Reapply, Snapshot, Step, Verdict, Watch};
use osrf_radio_si446x::{prop, Error, Setup, Si446x};
use osrf_stream::phy::{BitPort, Shape, StreamPhy};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Bring-up counters a board can log from another task while `rx` is blocked in the port:
/// `rx` calls, `rx` returns, and the deframer's [locks, unlocks, misses, blocks, overruns].
pub static RX_CALLS: AtomicU32 = AtomicU32::new(0);
/// Bench: the longest single SPI command the adapter issued from the receive path (cycles),
/// and which: 1 = RSSI read, 2 = interrupt status, 3 = START_RX.
pub static SPI_MAX_CYCLES: AtomicU32 = AtomicU32::new(0);
pub static SPI_MAX_KIND: AtomicU32 = AtomicU32::new(0);
/// Wiring check, sampled right after the chip enters RX: per GPIO (nibble k = GPIO k) 1 = seen
/// low only, 2 = high only, 3 = toggling.  The clock (GPIO1) must toggle; a chip that clocks
/// while the port stays silent means the jumper to the host.
pub static RX_PINS_SEEN: AtomicU32 = AtomicU32::new(0);
/// Bench: the last raw GET_MODEM_STATUS reply (first four bytes, then AFC + RSSI control).
pub static MODEM_RAW_A: AtomicU32 = AtomicU32::new(0);
pub static MODEM_RAW_B: AtomicU32 = AtomicU32::new(0);
/// The raw GPIO_PIN_CFG reply (GPIO0..3 function|level) and the device state after START_RX.
pub static RX_PINS_RAW: AtomicU32 = AtomicU32::new(0);
pub static RX_STATE: AtomicU32 = AtomicU32::new(0);
/// Bench: the chip's RSSI sampled every 300 blocks (100 ms); per second the lowest sample
/// goes into a ring of the last 20 seconds (dBm + 200, 0 = none), and the deframer's unlocks
/// that second next to it.
/// (Indexed by the wall-clock second mod the ring length, so a walk away from the probe is
/// read back afterwards with `probe-rs attach`.)
pub const TRACE_SECONDS: usize = 300;
/// Blocks between RSSI samples on the raw carrier while blocks arrive: 100 ms.
const RAW_RSSI_EVERY_BLOCKS: u32 = 300;
/// The core's DWT cycles a microsecond, for the timings below (200 until the board sets it:
/// the Pico 2's; the Teensy pack runs at 600 and its 100 ms timers were ~33 ms, 2026-10-26).
pub static CYC_PER_US: AtomicU32 = AtomicU32::new(200);
fn cycles_ms(ms: u32) -> u32 {
    ms.saturating_mul(1000).saturating_mul(CYC_PER_US.load(Ordering::Relaxed).max(1))
}
/// Between RSSI samples on the raw carrier while no block arrives: 100 ms, as the dead-air
/// re-arm counts it.
const RAW_RSSI_EVERY_MS: u32 = 100;
pub static RSSI_RING: [AtomicU32; TRACE_SECONDS] = [const { AtomicU32::new(0) }; TRACE_SECONDS];
pub static RSSI_SECOND: AtomicU32 = AtomicU32::new(u32::MAX);
/// The lowest RSSI sample (dBm + 200, 0 = none) since a reader last swapped it to 0: the pack's
/// walk trace takes it once a second.
pub static RSSI_LOW: AtomicU32 = AtomicU32::new(0);
/// The same per radio (`with_branch`: 0 = radio A, 1 = radio B): a diversity pack's walk trace
/// keeps both.
pub static RSSI_LOW_BRANCH: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
/// Bench: a PA_PWR_LVL for the transmit path to apply at its next block, `0x100 | level`
/// (bit 8 cleared once applied), with a `tx_power_hook`; and how many it has applied.
pub static TX_POWER_REQUEST: AtomicU32 = AtomicU32::new(0);
pub static TX_POWER_CHANGES: AtomicU32 = AtomicU32::new(0);
/// Bench: cycles in this adapter after the inner receive returns (the bench bookkeeping).
pub static RX_POST_CYCLES: AtomicU32 = AtomicU32::new(0);
/// Bench: cycles in the inner (deframing) `rx` future's polls, and the polls.
/// Bench: keep the header trace, the per-period sync bitmap and the return-gap records
/// (~2 kcycles a block together; the profile turns them on with OSRF_PACK_TRACE=1).
pub static RX_TRACE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Bench: cycles from `rx` entry to the inner read (the role check).
pub static RX_ENTER_CYCLES: AtomicU32 = AtomicU32::new(0);
/// Bench: the inner stream phy's polls (all returns, and the partial-block ones).
pub static RX_INNER_CYCLES: AtomicU32 = AtomicU32::new(0);
pub static RX_INNER_POLLS: AtomicU32 = AtomicU32::new(0);
pub static RX_INNER_PARTIAL_CYCLES: AtomicU32 = AtomicU32::new(0);
pub static RX_RETURNS: AtomicU32 = AtomicU32::new(0);
pub static DEFRAMER: AtomicStats = AtomicStats::new();
/// Bench: each radio's framing (`with_branch`: 0 = radio A, 1 = radio B; [`DEFRAMER`] is
/// whichever radio wrote last): fresh locks, relocks on the remembered grid, unlocks, blocks
/// whose sync word failed while locked (dropped), slips, false locks (unlocked before the
/// period confirmed), blocks without a period, ring overruns.  Cumulative since boot.
pub static FRAMING: [FramingStats; 2] = [FramingStats::new(), FramingStats::new()];

/// [`FRAMING`]'s eight counters for one radio.
pub struct FramingStats([AtomicU32; 8]);
impl FramingStats {
    const fn new() -> Self {
        FramingStats([const { AtomicU32::new(0) }; 8])
    }
    fn store(&self, st: &osrf_stream::DeframerStats) {
        let v = [st.locks, st.relocks, st.unlocks, st.misses, st.slips, st.false_locks, st.unassigned, st.overruns];
        for (a, x) in self.0.iter().zip(v) {
            a.store(x, Ordering::Relaxed);
        }
    }
    /// `[locks, relocks, unlocks, sync-failed blocks, slips, false locks, blocks without a
    /// period, overruns]`.
    pub fn load(&self) -> [u32; 8] {
        core::array::from_fn(|i| self.0[i].load(Ordering::Relaxed))
    }
}
/// Packet-handler arms (start-up) and re-arms (before each header period).
pub static PH_ARMS: AtomicU32 = AtomicU32::new(0);
pub static PH_REARMS: AtomicU32 = AtomicU32::new(0);
/// START_RX issued because the port went silent (the radio's clock stopped: no signal).
pub static PH_DEAD_REARMS: AtomicU32 = AtomicU32::new(0);
pub static PH_DEAD_REARM_TRIES: AtomicU32 = AtomicU32::new(0);
/// Where the last eight holes began (period mod interval) and ended.
pub static HOLE_STARTS: [[AtomicU32; 2]; 8] = [const { [AtomicU32::new(0), AtomicU32::new(0)] }; 8];
/// Bench: blocks whose sync failed at a header period (period % interval == 0) and elsewhere.
pub static BAD_SYNC_AT_HEADER: AtomicU32 = AtomicU32::new(0);
pub static BAD_SYNC_ELSEWHERE: AtomicU32 = AtomicU32::new(0);
/// Bench: period discontinuities between consecutive blocks handed up (|step| > 4): count, and
/// the last four as (previous, new, crc_ok) packed into (prev, new, flags).
pub static PERIOD_JUMPS: AtomicU32 = AtomicU32::new(0);
/// Bench: (period mod interval + 1, packed with sync ok in bit 15) for the blocks around one header.
pub static HEADER_TRACE: [AtomicU32; 48] = [const { AtomicU32::new(0) }; 48];
pub static HEADER_TRACE_LEN: AtomicU32 = AtomicU32::new(0);
/// Bench: the longest a re-arm's START_RX took to go out (DWT cycles; the bus is shared).
pub static REARM_CYCLES_MAX: AtomicU32 = AtomicU32::new(0);
/// Bench: the longest gap between two `rx` returns (cycles) and the period mod 3000 it ended at.
pub static RX_GAP_MAX_CYCLES: AtomicU32 = AtomicU32::new(0);
pub static RX_GAP_MAX_AT: AtomicU32 = AtomicU32::new(0);
/// Bench: the last eight gaps over 20 ms as (period mod 3000 it ended at, gap in 100 us units).
pub static RX_LONG_GAPS: [[AtomicU32; 2]; 8] = [const { [AtomicU32::new(0), AtomicU32::new(0)] }; 8];
pub static RX_LONG_GAP_COUNT: AtomicU32 = AtomicU32::new(0);
/// Bench: packet-handler events seen once per block (GET_INT_STATUS): the last eight as
/// (period mod interval, ph_pend << 8 | chip_pend) and a count of PACKET_RX ends.
pub static PH_EVENTS: [[AtomicU32; 2]; 8] = [const { [AtomicU32::new(0), AtomicU32::new(0)] }; 8];
pub static PH_EVENT_COUNT: AtomicU32 = AtomicU32::new(0);
pub static PH_POLL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Bench: headers after which the chip reported SYNC_DETECT (read three blocks past each
/// header), and headers after which it did not.
pub static HEADERS_SYNCED: AtomicU32 = AtomicU32::new(0);
/// Bench: one bit per period of the current header cycle (1 = a good sync word), and the last
/// cycle that had a run of >= 20 bad periods outside the header window, with its count.
pub static CYCLE_BITS: [AtomicU32; 24] = [const { AtomicU32::new(0) }; 24];
pub static HOLE_CYCLE_BITS: [AtomicU32; 24] = [const { AtomicU32::new(0) }; 24];
pub static HOLE_CYCLES: AtomicU32 = AtomicU32::new(0);
pub static CYCLES: AtomicU32 = AtomicU32::new(0);
pub static HEADERS_UNSYNCED: AtomicU32 = AtomicU32::new(0);
pub static LAST_UNSYNCED_STATUS: AtomicU32 = AtomicU32::new(0);
static RX_LAST_RETURN: AtomicU32 = AtomicU32::new(0);
#[inline(always)]
fn cycles() -> u32 {
    #[cfg(target_os = "none")]
    unsafe {
        core::ptr::read_volatile(0xE000_1004 as *const u32)
    }
    #[cfg(not(target_os = "none"))]
    {
        0
    }
}
/// Bench: the last four re-arms as (block period in hand % interval, lag blocks).
pub static LAST_REARMS: [[AtomicU32; 2]; 4] = [const { [AtomicU32::new(0), AtomicU32::new(0)] }; 4];
pub static LAST_JUMPS: [[AtomicU32; 3]; 4] = [const { [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)] }; 4];
static LAST_PERIOD: AtomicU32 = AtomicU32::new(u32::MAX);

/// The state read-back (`with_health`, `osrf_radio_si446x::health`), per radio (`with_branch`):
/// rounds, bad rounds, recoveries (the configuration re-applied and the stream restarted),
/// recoveries whose re-apply failed, and the last bad round's fault packed as `state |
/// diff << 8 | no_answer << 12 | stalled << 13` (0 = none yet).  Cumulative since boot.
pub static HEALTH: [HealthStats; 2] = [HealthStats::new(), HealthStats::new()];

/// [`HEALTH`]'s counters for one radio.
pub struct HealthStats([AtomicU32; 5]);
impl HealthStats {
    const fn new() -> Self {
        HealthStats([const { AtomicU32::new(0) }; 5])
    }
    /// `[rounds, bad rounds, recoveries, failed re-applies, last fault]`.
    pub fn load(&self) -> [u32; 5] {
        core::array::from_fn(|i| self.0[i].load(Ordering::Relaxed))
    }
}

fn pack_fault(f: &osrf_radio_si446x::health::Fault) -> u32 {
    f.state as u32 | (f.diff as u32) << 8 | (f.no_answer as u32) << 12 | (f.stalled as u32) << 13
}

/// Bench fault injection (off unless a profile arms it, e.g. from `OSRF_FAULT_RADIO`): the
/// kind ([`FAULT_FREQUENCY`], [`FAULT_RESET`]) and the time it falls due (embassy ms).  The
/// first radio that is streaming with its read-back on at that time takes it, once.
pub static FAULT_KIND: AtomicU32 = AtomicU32::new(0);
pub static FAULT_AT_MS: AtomicU32 = AtomicU32::new(0);
/// The longest single step of a transmitter's re-apply (us), since boot.
pub static REAPPLY_LONGEST_US: AtomicU32 = AtomicU32::new(0);
/// Faults injected so far.
pub static FAULTS_INJECTED: AtomicU32 = AtomicU32::new(0);
/// The operator's RF switch, per radio (by `with_branch`): whether that transmitter may hold its
/// carrier on.  A board writes it (the rack: the radio's own switch and the system switch,
/// combined); the transmitter follows between two blocks without waiting on the chip
/// (`CHANGE_STATE` to `READY` off, `START_TX` on: `health::rf_switch_command`), the stream
/// running on meanwhile (the port drops the words while off: `BitPort::set_silent`), so the
/// framing and keystream counters keep advancing and turning back on needs no re-key.  The
/// read-back then holds the chip to the state switched to (`Watch::hold`): an intentional off is
/// never a fault, and a recovery while off ends in `READY` (`Reapply::set_transmit`).
pub static RF_ON: [AtomicBool; 2] = [const { AtomicBool::new(true) }; 2];
/// Per radio: the carrier's state as last switched (true = transmitting), the switches done, and
/// the block-to-block time of the last one (us, the call that sent the command).
pub static RF_HELD_ON: [AtomicBool; 2] = [const { AtomicBool::new(true) }; 2];
pub static RF_SWITCHES: AtomicU32 = AtomicU32::new(0);
pub static RF_SWITCH_LAST_US: AtomicU32 = AtomicU32::new(0);
/// Write a wrong `FREQ_CONTROL_FRAC` (~117 kHz above the carrier: never below it, the 470 MHz
/// floor holds), as a bad SPI write would leave it.
pub const FAULT_FREQUENCY: u32 = 1;
/// Pulse SDN: the chip back in its power-on state, unconfigured, as after a brown-out.
pub const FAULT_RESET: u32 = 2;

/// Arm a fault `after_ms` from now.
pub fn arm_fault(kind: u32, after_ms: u32) {
    FAULT_AT_MS.store(now_ms().wrapping_add(after_ms), Ordering::Relaxed);
    FAULT_KIND.store(kind, Ordering::Relaxed);
}

/// `OSRF_FAULT_RADIO`'s value, `freq:<seconds>` or `reset:<seconds>`, as (kind, seconds); for a
/// profile's `const` (a bad value fails the build).
pub const fn parse_fault(v: &str) -> (u32, u32) {
    let b = v.as_bytes();
    let (kind, mut i) = if b.len() > 5 && b[0] == b'f' && b[1] == b'r' && b[2] == b'e' && b[3] == b'q' && b[4] == b':' {
        (FAULT_FREQUENCY, 5)
    } else if b.len() > 6 && b[0] == b'r' && b[1] == b'e' && b[2] == b's' && b[3] == b'e' && b[4] == b't' && b[5] == b':' {
        (FAULT_RESET, 6)
    } else {
        panic!("OSRF_FAULT_RADIO is freq:<seconds> or reset:<seconds>")
    };
    let mut n = 0u32;
    while i < b.len() {
        assert!(b[i] >= b'0' && b[i] <= b'9', "OSRF_FAULT_RADIO: seconds must be a number");
        n = n * 10 + (b[i] - b'0') as u32;
        i += 1;
    }
    (kind, n)
}

fn now_ms() -> u32 {
    embassy_time::Instant::now().as_millis() as u32
}

/// The board's non-blocking command access for the read-back (`with_health`): the radio, a
/// command (or empty for its reply) and the reply's buffer; e.g. `|r, c, o|
/// r.command_nowait(c, o).map_err(|_| ())` where the SPI device implements the blocking trait.
pub type HealthIo<Spi, Sdn, Irq, Delay> = fn(&mut Si446x<Spi, Sdn, Irq, Delay>, &[u8], &mut [u8]) -> Result<bool, ()>;
/// What [`Si446xStreamPhy`]'s non-awaiting read-back step left for the awaiting one.
enum Maintain {
    Fault(u32),
    Verdict(Verdict),
}
/// A failed re-apply is tried again after this.
const REAPPLY_RETRY_MS: u32 = 1000;

pub struct AtomicStats([AtomicU32; 6]);
impl AtomicStats {
    const fn new() -> Self {
        AtomicStats([const { AtomicU32::new(0) }; 6])
    }
    fn store(&self, v: [u32; 6], o: Ordering) {
        for (a, x) in self.0.iter().zip(v) {
            a.store(x, o);
        }
    }
    pub fn load(&self) -> [u32; 6] {
        [self.0[0].load(Ordering::Relaxed), self.0[1].load(Ordering::Relaxed), self.0[2].load(Ordering::Relaxed), self.0[3].load(Ordering::Relaxed), self.0[4].load(Ordering::Relaxed), self.0[5].load(Ordering::Relaxed)]
    }
}

/// Chip setup plus the framing shape and the two direct-mode pins.
#[derive(Clone, Copy, Debug)]
pub struct StreamConfig {
    pub setup: Setup,
    /// Framing: [`osrf_stream::phy::DUAL_RAW`] for the `dual_gapless` carrier,
    /// [`osrf_stream::phy::NARROW`] for `narrow`.  Its air rate must match
    /// `setup`'s symbol rate and modulation.
    pub shape: &'static Shape,
    /// Chip GPIO carrying the data (TX in / RX out).
    pub data_gpio: u8,
    /// Chip GPIO carrying the bit clock (out in both roles).
    pub clk_gpio: u8,
}

impl StreamConfig {
    /// The raw dual carrier at exactly 3000 periods a second, control in band, on GPIO0 (data)
    /// and GPIO1 (clock).  The `dual` (headers) and `dual_raw` configs, which gave periods to
    /// control blocks, were retired 2026-10-16.
    pub const DUAL_470_GAPLESS: StreamConfig = StreamConfig {
        setup: Setup::DUAL_470_GAPLESS,
        shape: &osrf_stream::phy::DUAL_RAW,
        data_gpio: 0,
        clk_gpio: 1,
    };
    /// The `narrow` carrier on the same pins.
    pub const NARROW_470: StreamConfig = StreamConfig {
        setup: Setup::NARROW_470,
        shape: &osrf_stream::phy::NARROW,
        data_gpio: 0,
        clk_gpio: 1,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Idle,
    Tx,
    Rx,
}

pub struct Si446xStreamPhy<'a, Spi, Sdn, Irq, Delay, P>
where
    Spi: SpiDevice,
    Sdn: OutputPin,
    Irq: Wait,
    Delay: DelayNs,
    P: BitPort,
{
    radio: &'a mut Si446x<Spi, Sdn, Irq, Delay>,
    inner: StreamPhy<'static, P>,
    cfg: StreamConfig,
    role: Role,
    /// The header period the handler was last re-armed by command for.
    fallback_for: Option<u32>,
    /// Bench: reads the chip's RSSI in the settle window before each header, without
    /// awaiting (blocking SPI; every await from the receive path is an executor round
    /// trip that costs an audio step).  Called with `true` to send the request (returns
    /// None), then with `false` on the next block for the reply.  None: no RSSI trace.
    rssi_probe: Option<fn(&mut Si446x<Spi, Sdn, Irq, Delay>, bool) -> Option<i16>>,
    /// Bench: applies a `TX_POWER_REQUEST` at the start of a block without awaiting (the
    /// rack's fade emulator).  Returns whether the chip took it.
    tx_power_hook: Option<fn(&mut Si446x<Spi, Sdn, Irq, Delay>, u8) -> bool>,
    /// The transmit symbol rate's offset from `cfg.setup`, in `MODEM_DATA_RATE` counts (D61).
    rate_trim: i32,
    /// An RSSI request is out; its reply is read with the next block.
    rssi_pending: bool,
    /// When the raw carrier's last RSSI request went out, or its last block arrived (cycles).
    rssi_at: u32,
    /// The raw carrier's next RSSI step (request or reply) is due at the start of the next `rx`.
    rssi_due: bool,
    /// Cycle count of the last re-arm for a silent port.
    dead_rearm_at: u32,
    /// The probe's last reading (dBm), handed up with every block (`RxMeta::rssi_dbm`).
    last_rssi: Option<i16>,
    /// The radio's branch (`with_branch`): which [`RSSI_LOW_BRANCH`] its samples go to.
    branch: u8,
    /// The state read-back (`with_health`): the board's non-blocking command access, and the
    /// watch over what the chip held when the stream started.
    health_io: Option<HealthIo<Spi, Sdn, Irq, Delay>>,
    watch: Watch,
    /// A recovery's re-apply failed: the next `tx` / `rx` re-applies the whole configuration
    /// (not just the stream's pins and start), at most every [`REAPPLY_RETRY_MS`].
    needs_apply: Option<(Role, Option<Snapshot>)>,
    reapply_at: u32,
    /// A transmitter's recovery in progress: one non-waiting step per `tx_begin`, the port
    /// dropping words meanwhile, so the encoder and pump never wait on it.
    tx_reapply: Option<TxReapply>,
    /// The port drops words (`BitPort::set_discard`): a stall seen, or a re-apply under way.
    discarding: bool,
    /// Bench: SDN released at this time (the reset fault's second half).
    sdn_release_at: Option<u32>,
    /// A transmitter's carrier as switched ([`RF_ON`]): on (`TX`) or held off (`READY`).
    rf_on: bool,
}

/// [`Si446xStreamPhy`]'s stepped re-apply of a transmitter.
struct TxReapply {
    plan: Reapply,
    /// No step before this (ms): SDN's settle times, a retry after a failed pass.
    wait_until: u32,
    started: u32,
    steps: u32,
    /// The longest single step's time in the caller (us).
    longest_us: u32,
}
/// A re-apply pass that has not finished in this long is abandoned and started over.
const TX_REAPPLY_LIMIT_MS: u32 = 1000;

fn map_err<E>(e: Error<E>) -> PhyError {
    match e {
        Error::PayloadTooLarge | Error::BufferTooSmall { .. } | Error::InvalidArgument => {
            PhyError::Frame
        }
        Error::WrongPart { .. }
        | Error::BadTable { .. }
        | Error::XoMismatch { .. }
        | Error::InvalidFrequency
        | Error::NoBand
        | Error::PatchRomMismatch { .. } => PhyError::Config,
        _ => PhyError::Io,
    }
}

impl<'a, Spi, Sdn, Irq, Delay, P> Si446xStreamPhy<'a, Spi, Sdn, Irq, Delay, P>
where
    Spi: SpiDevice,
    Sdn: OutputPin,
    Irq: Wait,
    Delay: DelayNs,
    P: BitPort,
{
    /// `port` must already be clocked by the chip's direct-mode pins on
    /// the board side; `cfg.shape` is the framing.
    pub fn new(radio: &'a mut Si446x<Spi, Sdn, Irq, Delay>, port: P, cfg: StreamConfig) -> Self {
        Si446xStreamPhy {
            radio,
            inner: StreamPhy::new(port, cfg.shape),
            cfg,
            role: Role::Idle,
            fallback_for: None,
            dead_rearm_at: 0,
            rssi_probe: None,
            tx_power_hook: None,
            rate_trim: 0,
            rssi_pending: false,
            rssi_at: 0,
            rssi_due: false,
            last_rssi: None,
            branch: 0,
            health_io: None,
            watch: Watch::new(),
            needs_apply: None,
            reapply_at: 0,
            tx_reapply: None,
            discarding: false,
            sdn_release_at: None,
            rf_on: true,
        }
    }
    fn four_level(&self) -> bool {
        matches!(self.cfg.setup.mod_type, osrf_radio_si446x::ModType::Fsk4 | osrf_radio_si446x::ModType::Gfsk4)
    }
    /// One step of the RSSI probe: the request goes out in `window`, its reply is read on the
    /// next call, and the second's lowest sample goes into [`RSSI_RING`].
    fn rssi_sample(&mut self, window: bool) {
        let mut best = 0i16;
        if let Some(probe) = self.rssi_probe {
            // (the read-back's request shares the chip's one reply buffer: its reply first)
            if self.rssi_pending || (window && !self.watch.busy()) {
                let c0 = cycles();
                let r = probe(self.radio, !self.rssi_pending);
                let dc = cycles().wrapping_sub(c0);
                if dc > SPI_MAX_CYCLES.load(Ordering::Relaxed) {
                    SPI_MAX_CYCLES.store(dc, Ordering::Relaxed);
                    SPI_MAX_KIND.store(1, Ordering::Relaxed);
                }
                self.rssi_pending = !self.rssi_pending;
                if let Some(dbm) = r {
                    if dbm > -134 {
                        best = dbm;
                        self.last_rssi = Some(dbm);
                    }
                }
            }
        }
        {
            if best != 0 && best > -134 {
                let v = (best + 200).clamp(1, 255) as u32;
                let _ = RSSI_LOW.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |c| (c == 0 || v < c).then_some(v));
                let _ = RSSI_LOW_BRANCH[self.branch as usize & 1].fetch_update(Ordering::Relaxed, Ordering::Relaxed, |c| (c == 0 || v < c).then_some(v));
                let sec = embassy_time::Instant::now().as_secs() as u32;
                let slot = sec as usize % RSSI_RING.len();
                if RSSI_SECOND.swap(sec, Ordering::Relaxed) != sec {
                    RSSI_RING[slot].store(v | (self.inner.deframer_stats().unlocks << 16), Ordering::Relaxed);
                } else {
                    let cur = RSSI_RING[slot].load(Ordering::Relaxed);
                    if v < cur & 0xFF {
                        RSSI_RING[slot].store((cur & !0xFF) | v, Ordering::Relaxed);
                    }
                }
            }
        }
    }
    /// See the `rssi_probe` field: e.g. `|r, send| if send { r.rssi_request_blocking().ok(); None }
    /// else { r.rssi_reply_blocking().ok() }` where the SPI device implements the blocking trait too.
    pub fn with_rssi_probe(mut self, probe: fn(&mut Si446x<Spi, Sdn, Irq, Delay>, bool) -> Option<i16>) -> Self {
        self.rssi_probe = Some(probe);
        self
    }
    /// See the `tx_power_hook` field.
    pub fn with_tx_power_hook(mut self, hook: fn(&mut Si446x<Spi, Sdn, Irq, Delay>, u8) -> bool) -> Self {
        self.tx_power_hook = Some(hook);
        self
    }
    fn apply_tx_power_request(&mut self) {
        let req = TX_POWER_REQUEST.load(Ordering::Relaxed);
        if req & 0x100 != 0 && !self.watch.busy() {
            if let Some(hook) = self.tx_power_hook {
                self.watch.cancel();
                if hook(self.radio, req as u8) {
                    if let Some(g) = self.watch.golden_mut() {
                        g.set_pa_level(req as u8 & 0x7F);
                    }
                    let _ = TX_POWER_REQUEST.compare_exchange(req, req & 0xFF, Ordering::Relaxed, Ordering::Relaxed);
                    TX_POWER_CHANGES.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
    pub fn with_branch(mut self, branch: u8) -> Self {
        self.inner = self.inner.with_branch(branch);
        self.branch = branch;
        self
    }
    pub fn radio(&mut self) -> &mut Si446x<Spi, Sdn, Irq, Delay> {
        self.role = Role::Idle;
        self.watch.disarm();
        self.radio
    }
    /// Read the chip's state back about once a second while it streams, and re-apply the whole
    /// configuration and restart the stream when it is confirmed wrong (a brown-out, ESD, a bad
    /// SPI write: `osrf_radio_si446x::health`).  `io` must not wait for the chip (see
    /// [`HealthIo`]); each `tx_begin` / `tx` / `rx` call then makes at most one SPI transaction
    /// of it, between blocks.
    pub fn with_health(mut self, io: HealthIo<Spi, Sdn, Irq, Delay>) -> Self {
        self.health_io = Some(io);
        self
    }
    /// The chip's watched properties, read with the waiting (async) commands: at the stream's
    /// start, where a wait holds up nothing.
    async fn snapshot(&mut self) -> Result<Snapshot, PhyError> {
        let mut s = Snapshot::default();
        self.radio.get_property(prop::MODEM_MOD_TYPE, &mut s.modem).await.map_err(map_err)?;
        self.radio.get_property(prop::PA_MODE, &mut s.pa).await.map_err(map_err)?;
        self.radio.get_property(prop::FREQ_CONTROL_INTE, &mut s.freq).await.map_err(map_err)?;
        let mut b = [0u8; 1];
        self.radio.get_property(prop::MODEM_CLKGEN_BAND, &mut b).await.map_err(map_err)?;
        s.band = b[0];
        Ok(s)
    }
    /// Between blocks, without awaiting (an async call here is a future built every block): a
    /// bench fault if one is due, else one step of the read-back.  What it returns needs the
    /// async [`Self::maintain`].
    fn health_poll(&mut self) -> Option<Maintain> {
        let io = self.health_io?;
        let now = now_ms();
        if let Some(at) = self.sdn_release_at {
            if (now.wrapping_sub(at) as i32) >= 0 {
                self.sdn_release_at = None;
                let _ = self.radio.set_shutdown(false);
            }
        }
        if !self.watch.armed() || self.rssi_pending {
            return None;
        }
        let kind = FAULT_KIND.load(Ordering::Relaxed);
        if kind != 0
            && !self.watch.busy()
            && (now.wrapping_sub(FAULT_AT_MS.load(Ordering::Relaxed)) as i32) >= 0
            && FAULT_KIND.compare_exchange(kind, 0, Ordering::Relaxed, Ordering::Relaxed).is_ok()
        {
            return Some(Maintain::Fault(kind));
        }
        let radio = &mut *self.radio;
        match self.watch.poll(now, &mut |c, o| io(radio, c, o))? {
            Verdict::Healthy => {
                HEALTH[self.branch as usize & 1].0[0].fetch_add(1, Ordering::Relaxed);
                // a stall that the chip's read-back does not confirm: the port takes words again
                if self.discarding && self.tx_reapply.is_none() {
                    self.set_discard(false);
                }
                None
            }
            v => Some(Maintain::Verdict(v)),
        }
    }
    async fn maintain(&mut self, m: Maintain) {
        match m {
            Maintain::Fault(kind) => self.inject_fault(kind).await,
            Maintain::Verdict(v) => self.verdict(v).await,
        }
    }
    async fn inject_fault(&mut self, kind: u32) {
        self.watch.cancel();
        let ok = match kind {
            FAULT_FREQUENCY => match self.watch.golden() {
                Some(g) => {
                    // FRAC + 0x2000 (of 2^19 per PFD step): upward only, carried into INTE
                    let mut inte = g.freq[0];
                    let mut frac = u32::from_be_bytes([0, g.freq[1], g.freq[2], g.freq[3]]) + 0x2000;
                    if frac >= 1 << 20 {
                        inte = inte.wrapping_add(1);
                        frac -= 1 << 19;
                    }
                    let f = frac.to_be_bytes();
                    self.radio.set_property(prop::FREQ_CONTROL_INTE, &[inte, f[1], f[2], f[3]]).await.is_ok()
                }
                None => false,
            },
            // SDN high now, low 10 ms later (`health_poll`): the chip back in its power-on state,
            // without the waiting `reset` holding up the caller
            FAULT_RESET => {
                self.sdn_release_at = Some(now_ms().wrapping_add(10));
                self.radio.set_shutdown(true).is_ok()
            }
            _ => false,
        };
        FAULTS_INJECTED.fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "defmt")]
        defmt::warn!("radio {}: bench fault {} injected ({}): {=str}", self.branch, kind, ok, if kind == FAULT_RESET { "SDN pulsed" } else { "FREQ_CONTROL written ~117 kHz high" });
        #[cfg(not(feature = "defmt"))]
        let _ = ok;
    }
    async fn verdict(&mut self, v: Verdict) {
        let h = &HEALTH[self.branch as usize & 1].0;
        h[0].fetch_add(1, Ordering::Relaxed);
        let f = match v {
            Verdict::Healthy => return,
            Verdict::Suspect(f) | Verdict::Recover(f) => f,
        };
        h[1].fetch_add(1, Ordering::Relaxed);
        h[4].store(pack_fault(&f), Ordering::Relaxed);
        #[cfg(feature = "defmt")]
        defmt::warn!("radio {}: read-back off ({}): state {} (expected {}), groups differing {=u8:#06b} (modem, PA, freq, band), no answer {}, stalled {}", self.branch, if matches!(v, Verdict::Recover(_)) { "confirmed: re-applying" } else { "suspect" }, f.state, self.watch.expected_state(), f.diff, f.no_answer, f.stalled);
        if let Verdict::Recover(_) = v {
            if self.role == Role::Tx && self.health_io.is_some() {
                self.start_tx_reapply();
            } else {
                self.recover().await;
            }
        }
    }
    fn set_discard(&mut self, on: bool) {
        self.discarding = on;
        self.inner.port().set_discard(on);
    }
    /// A transmitter's recovery: the port drops words, and `tx_begin` steps the re-apply.
    fn start_tx_reapply(&mut self) {
        let Some(golden) = self.watch.golden() else { return };
        let now = now_ms();
        self.watch.recovered(now);
        self.watch.disarm();
        HEALTH[self.branch as usize & 1].0[2].fetch_add(1, Ordering::Relaxed);
        self.set_discard(true);
        let c = &self.cfg;
        let mut plan = Reapply::new(c.setup, golden, self.radio.xo_hz(), c.data_gpio, c.clk_gpio);
        // the RF switch off: the re-apply ends holding READY, no carrier
        plan.set_transmit(self.rf_on);
        self.tx_reapply = Some(TxReapply {
            plan,
            wait_until: now,
            started: now,
            steps: 0,
            longest_us: 0,
        });
    }
    /// One step of a transmitter's re-apply, without awaiting: an SDN edge, a settle time, or one
    /// command (sent only if the chip is clear: a busy chip is tried again at the next call).
    fn tx_reapply_step(&mut self) {
        let Some(io) = self.health_io else { return };
        let Some(t) = self.tx_reapply.as_mut() else { return };
        let now = now_ms();
        if (now.wrapping_sub(t.wait_until) as i32) < 0 {
            return;
        }
        let t0 = embassy_time::Instant::now();
        let mut failed = now.wrapping_sub(t.started) > TX_REAPPLY_LIMIT_MS;
        let mut done = false;
        match t.plan.current() {
            Err(_) => failed = true,
            Ok(None) => done = true,
            Ok(Some(Step::Sdn(on))) => match self.radio.set_shutdown(on) {
                Ok(()) => t.plan.advance(),
                Err(_) => failed = true,
            },
            Ok(Some(Step::WaitMs(ms))) => {
                t.wait_until = now.wrapping_add(ms);
                t.plan.advance();
            }
            Ok(Some(Step::Send(c, n))) => match io(self.radio, &c[..n], &mut []) {
                Ok(true) => t.plan.advance(),
                Ok(false) => {}
                Err(()) => failed = true,
            },
        }
        t.steps += 1;
        t.longest_us = t.longest_us.max(t0.elapsed().as_micros() as u32);
        let h = &HEALTH[self.branch as usize & 1].0;
        if done {
            let t = self.tx_reapply.take().unwrap();
            let g = *t.plan.golden();
            self.radio.note_reapplied(&self.cfg.setup);
            self.set_discard(false);
            let st = if t.plan.transmits() { osrf_radio_si446x::State::Tx } else { osrf_radio_si446x::State::Ready };
            self.watch.arm(g, st, now);
            REAPPLY_LONGEST_US.fetch_max(t.longest_us, Ordering::Relaxed);
            #[cfg(feature = "defmt")]
            defmt::warn!(
                "radio {}: configuration re-applied in {} ms ({} steps between blocks, longest {} us), stream restarted (recovery {}); written: band {=u8:#04x}, freq {=[u8]:02x}, modem 0x2000.. {=[u8]:02x}, PA {=[u8]:02x}",
                self.branch, now.wrapping_sub(t.started), t.steps, t.longest_us, h[2].load(Ordering::Relaxed), g.band, g.freq, g.modem, g.pa
            );
        } else if failed {
            h[3].fetch_add(1, Ordering::Relaxed);
            // start over after a second, still dropping words (no watchdog feed meanwhile: a chip
            // that never comes back resets the rack)
            let tx = t.plan.transmits();
            t.plan = Reapply::new(self.cfg.setup, *t.plan.golden(), self.radio.xo_hz(), self.cfg.data_gpio, self.cfg.clk_gpio);
            t.plan.set_transmit(tx);
            t.started = now.wrapping_add(REAPPLY_RETRY_MS);
            t.wait_until = t.started;
            #[cfg(feature = "defmt")]
            defmt::error!("radio {}: re-apply did not finish (step {}); again in {} ms", self.branch, t.steps, REAPPLY_RETRY_MS);
        }
    }
    /// The whole configuration re-applied as at boot (`configure`: the table, the setup, then
    /// what the chip held when the stream started: frequency, symbol rate trim, PA), and the
    /// stream restarted in its role.
    async fn recover(&mut self) {
        let role = self.role;
        let golden = self.watch.golden();
        self.watch.recovered(now_ms());
        HEALTH[self.branch as usize & 1].0[2].fetch_add(1, Ordering::Relaxed);
        let r = self.reapply(role, golden).await;
        if r.is_err() {
            HEALTH[self.branch as usize & 1].0[3].fetch_add(1, Ordering::Relaxed);
            self.needs_apply = Some((role, golden));
            self.reapply_at = now_ms().wrapping_add(REAPPLY_RETRY_MS);
        }
        #[cfg(feature = "defmt")]
        match &r {
            Ok(()) => defmt::warn!("radio {}: configuration re-applied, stream restarted (recovery {})", self.branch, HEALTH[self.branch as usize & 1].0[2].load(Ordering::Relaxed)),
            Err(e) => defmt::error!("radio {}: re-apply failed: {}; again in {} ms", self.branch, defmt::Debug2Format(e), REAPPLY_RETRY_MS),
        }
    }
    async fn reapply(&mut self, role: Role, golden: Option<Snapshot>) -> Result<(), PhyError> {
        self.role = Role::Idle;
        self.watch.disarm();
        self.radio.apply(&self.cfg.setup).await.map_err(map_err)?;
        if let Some(g) = golden {
            let r = &mut *self.radio;
            r.set_property(prop::MODEM_CLKGEN_BAND, &[g.band]).await.map_err(map_err)?;
            r.set_property(prop::FREQ_CONTROL_INTE, &g.freq).await.map_err(map_err)?;
            r.set_property(prop::MODEM_MOD_TYPE, &g.modem[..12]).await.map_err(map_err)?;
            r.set_property(prop::MODEM_MOD_TYPE + 12, &g.modem[12..]).await.map_err(map_err)?;
            r.set_property(prop::PA_MODE, &g.pa).await.map_err(map_err)?;
        }
        self.needs_apply = None;
        self.enter(role).await
    }
    /// A recovery's re-apply failed earlier: try again when due (else wait a little, so a
    /// caller that loops on the error does not spin).
    async fn retry_apply(&mut self) -> Result<(), PhyError> {
        let Some((role, golden)) = self.needs_apply else { return Ok(()) };
        if (now_ms().wrapping_sub(self.reapply_at) as i32) < 0 {
            embassy_time::Timer::after_millis(20).await;
            return Err(PhyError::Io);
        }
        if let Err(e) = self.reapply(role, golden).await {
            HEALTH[self.branch as usize & 1].0[3].fetch_add(1, Ordering::Relaxed);
            self.needs_apply = Some((role, golden));
            self.reapply_at = now_ms().wrapping_add(REAPPLY_RETRY_MS);
            return Err(e);
        }
        #[cfg(feature = "defmt")]
        defmt::warn!("radio {}: configuration re-applied on retry, stream restarted", self.branch);
        Ok(())
    }
    /// Before a block: the power request, then a re-apply step or a read-back step.
    async fn tx_health(&mut self) {
        let want = RF_ON[self.branch as usize & 1].load(Ordering::Relaxed);
        if let Some(t) = self.tx_reapply.as_mut() {
            // a recovery under way: the switch decides only how it ends (START_TX or READY)
            if want != self.rf_on {
                t.plan.set_transmit(want);
                self.note_rf(want, 0);
            }
            self.tx_reapply_step();
            return;
        }
        if want != self.rf_on && self.role == Role::Tx && self.needs_apply.is_none() {
            // the read-back's reply first (the chip's one reply buffer); then the switch
            if !self.watch.busy() {
                self.rf_switch(want).await;
                return;
            }
        }
        self.apply_tx_power_request();
        if let Some(m) = self.health_poll() {
            self.maintain(m).await;
        }
    }
    /// The operator's RF switch, between two blocks: `READY` (no carrier) or `START_TX`, without
    /// waiting on the chip when the board gave non-blocking access (`with_health`; a busy chip is
    /// tried again at the next block), the port dropping words while off, and the read-back held
    /// to the new state.
    async fn rf_switch(&mut self, on: bool) {
        let t0 = embassy_time::Instant::now();
        if !on {
            // before the chip stops clocking: the block's words must not wait on it
            self.inner.port().set_silent(true);
        }
        let (c, n, st) = rf_switch_command(on);
        let sent = match self.health_io {
            Some(io) => matches!(io(self.radio, &c[..n], &mut []), Ok(true)),
            None if on => self.radio.start_direct_tx().await.is_ok(),
            None => self.radio.change_state(osrf_radio_si446x::State::Ready).await.is_ok(),
        };
        if !sent {
            return;
        }
        self.watch.hold(st, now_ms());
        if on {
            self.inner.port().set_silent(false);
        }
        self.note_rf(on, t0.elapsed().as_micros() as u32);
    }
    fn note_rf(&mut self, on: bool, us: u32) {
        self.rf_on = on;
        RF_HELD_ON[self.branch as usize & 1].store(on, Ordering::Relaxed);
        RF_SWITCHES.fetch_add(1, Ordering::Relaxed);
        RF_SWITCH_LAST_US.store(us, Ordering::Relaxed);
        if self.tx_reapply.is_some() {
            self.inner.port().set_silent(!on);
        }
        #[cfg(feature = "defmt")]
        defmt::warn!(
            "radio {}: RF switched {=str} ({=str}, {} us in the block's call); the read-back now expects state {}",
            self.branch,
            if on { "ON: START_TX" } else { "OFF: READY, no carrier" },
            if self.tx_reapply.is_some() { "at the end of the recovery under way" } else { "the stream runs on, words dropped while off" },
            us,
            self.watch.expected_state()
        );
    }
    /// A stalled port is the radio's trouble, not the pump's: the block's words are lost, but
    /// the call succeeds.  (An error here made the pump skip its period count while the framer
    /// had already counted the slot: the air's period and the keystream's then disagreed, and
    /// the packs lost lock repeatedly after the reset fault's recovery, bench 2026-10-26.)
    async fn tx_result(&mut self, r: Result<(), PhyError>) -> Result<(), PhyError> {
        if let Err(PhyError::Io) = r {
            if self.health_io.is_some() {
                self.tx_stalled().await;
                return Ok(());
            }
        }
        r
    }
    /// The transmit port did not drain (no data clock from the chip): a bad round for the watch,
    /// and the port drops words from here until the read-back clears the chip or it is set up
    /// again (the pump would otherwise wait 20 ms on every write).
    async fn tx_stalled(&mut self) {
        if self.health_io.is_none() {
            return;
        }
        self.set_discard(true);
        if let Some(v) = self.watch.stalled(now_ms()) {
            self.verdict(v).await;
        }
    }
    pub fn port(&mut self) -> &mut P {
        self.inner.port()
    }
    pub fn locked(&self) -> bool {
        self.inner.locked()
    }
    pub fn deframer_stats(&self) -> osrf_stream::DeframerStats {
        self.inner.deframer_stats()
    }

    async fn enter(&mut self, role: Role) -> Result<(), PhyError> {
        if self.role == role {
            return Ok(());
        }
        let c = self.cfg;
        match role {
            Role::Tx => {
                self.radio
                    .configure_direct_tx(c.setup.mod_type, c.data_gpio, c.clk_gpio)
                    .await
                    .map_err(map_err)?;
                // the RF switch: on, the carrier; off, the chip set up and held in READY
                let on = RF_ON[self.branch as usize & 1].load(Ordering::Relaxed);
                if on {
                    self.radio.start_direct_tx().await.map_err(map_err)?;
                } else {
                    self.radio.change_state(osrf_radio_si446x::State::Ready).await.map_err(map_err)?;
                }
                self.inner.port().set_silent(!on);
                self.rf_on = on;
                RF_HELD_ON[self.branch as usize & 1].store(on, Ordering::Relaxed);
            }
            Role::Rx => {
                // the packet handler finds the stream's header and then streams the bits to the
                // pins (see `PhHeader`); a shape without a header falls back to raw direct mode
                if c.shape.ph_header.interval() != 0 {
                    let span = c.shape.ph_header.span(c.shape.format.block_bits());
                    self.radio
                        .configure_ph_stream_rx(c.data_gpio, c.clk_gpio, self.four_level(), span)
                        .await
                        .map_err(map_err)?;
                    self.radio.start_ph_stream_rx().await.map_err(map_err)?;
                    PH_ARMS.fetch_add(1, Ordering::Relaxed);
                    let mut seen = 0u32;
                    for _ in 0..12 {
                        if let Ok(l) = self.radio.gpio_levels().await {
                            for (k, v) in l.iter().enumerate() {
                                seen |= (if *v { 2 } else { 1 }) << (4 * k);
                            }
                        }
                    }
                    RX_PINS_SEEN.store(seen, Ordering::Relaxed);
                    if let Ok(r) = self.radio.gpio_readback().await {
                        RX_PINS_RAW.store(u32::from_be_bytes([r[0], r[1], r[2], r[3]]), Ordering::Relaxed);
                    }
                    if let Ok((st, ch)) = self.radio.device_state().await {
                        RX_STATE.store(((st as u32) << 8) | ch as u32, Ordering::Relaxed);
                    }
                } else {
                    self.radio
                        .configure_direct_rx(c.data_gpio, c.clk_gpio)
                        .await
                        .map_err(map_err)?;
                    if self.four_level() {
                        self.radio.afc_no_pll_feedback().await.map_err(map_err)?;
                    }
                    self.radio.start_direct_rx().await.map_err(map_err)?;
                }
                self.fallback_for = None;
            }
            Role::Idle => {
                self.watch.disarm();
                self.radio
                    .change_state(osrf_radio_si446x::State::Ready)
                    .await
                    .map_err(map_err)?;
            }
        }
        self.role = role;
        // what the chip holds now is what the read-back holds it to
        if self.health_io.is_some() && role != Role::Idle {
            match self.snapshot().await {
                Ok(g) => {
                    let st = match role {
                        Role::Tx if self.rf_on => osrf_radio_si446x::State::Tx,
                        Role::Tx => osrf_radio_si446x::State::Ready,
                        _ => osrf_radio_si446x::State::Rx,
                    };
                    self.watch.arm(g, st, now_ms());
                }
                Err(_) => self.watch.disarm(),
            }
        }
        Ok(())
    }
}

impl<'a, Spi, Sdn, Irq, Delay, P> Phy for Si446xStreamPhy<'a, Spi, Sdn, Irq, Delay, P>
where
    Spi: SpiDevice,
    Sdn: OutputPin,
    Irq: Wait,
    Delay: DelayNs,
    P: BitPort,
{
    type Config = StreamConfig;

    fn caps(&self) -> &PhyCaps {
        self.inner.caps()
    }
    async fn configure(&mut self, cfg: &StreamConfig) -> Result<(), PhyError> {
        if cfg.data_gpio > 3 || cfg.clk_gpio > 3 || cfg.data_gpio == cfg.clk_gpio {
            return Err(PhyError::Config);
        }
        // The chip's air rate must carry one block per audio period, plus the periods that
        // carry none (packet-handler headers, control): at least the format's nominal rate and
        // at most 1 % over it.  (It was checked for exact equality with 3000 blocks a second
        // until the dual carrier ran 0.44 % faster for exact 48 kHz audio; the check then
        // refused the configuration before the chip was powered, 2026-09-30.)
        let bits_per_symbol = match cfg.setup.mod_type {
            osrf_radio_si446x::ModType::Fsk4 | osrf_radio_si446x::ModType::Gfsk4 => 2,
            _ => 1,
        };
        let air = cfg.setup.symbol_rate as u64 * bits_per_symbol;
        let nominal = cfg.shape.format.air_bits_per_second() as u64;
        if air < nominal || air > nominal + nominal / 100 {
            return Err(PhyError::Config);
        }
        self.cfg = *cfg;
        self.role = Role::Idle;
        self.watch.disarm();
        self.needs_apply = None;
        if self.tx_reapply.take().is_some() || self.discarding {
            self.set_discard(false);
        }
        self.radio.apply(&cfg.setup).await.map_err(map_err)?;
        // `apply` wrote the nominal symbol rate; a trim already in place (D61) stays
        if self.rate_trim != 0 {
            let s = &cfg.setup;
            let reg = (s.symbol_rate * s.tx_osr.factor()) as i64 + self.rate_trim as i64;
            if reg > 0 && reg < 1 << 24 {
                self.radio.set_data_rate_reg(reg as u32, s.tx_osr).await.map_err(map_err)?;
            } else {
                self.rate_trim = 0;
            }
        }
        self.inner.configure(&()).await
    }
    async fn set_frequency_khz(&mut self, khz: u32) -> Result<(), PhyError> {
        self.enter(Role::Idle).await?;
        self.radio.set_frequency(khz * 1000).await.map_err(map_err)?;
        // a recovery re-applies the configuration on the frequency the radio is on now
        self.cfg.setup.frequency_hz = khz * 1000;
        Ok(())
    }
    async fn trim_symbol_rate(&mut self, steps: i32) -> Result<i32, PhyError> {
        let s = &self.cfg.setup;
        let nominal = (s.symbol_rate * s.tx_osr.factor()) as i64;
        let trim = self.rate_trim.saturating_add(steps);
        let reg = nominal + trim as i64;
        if reg <= 0 || reg >= 1 << 24 {
            return Err(PhyError::Unsupported);
        }
        let tx_osr = s.tx_osr;
        self.watch.cancel();
        self.radio.set_data_rate_reg(reg as u32, tx_osr).await.map_err(map_err)?;
        self.rate_trim = trim;
        if let Some(g) = self.watch.golden_mut() {
            g.set_data_rate(reg as u32);
        }
        Ok(trim)
    }
    async fn set_tx_power_dbm(&mut self, dbm: i8) -> Result<(), PhyError> {
        let level = Setup::level_for_dbm(dbm);
        self.watch.cancel();
        self.radio.set_tx_power(level).await.map_err(map_err)?;
        if let Some(g) = self.watch.golden_mut() {
            g.set_pa_level(level);
        }
        Ok(())
    }
    async fn next_tx_slot(&mut self) -> TxSlot {
        self.inner.next_tx_slot().await
    }
    async fn tx(&mut self, slot: u8, bytes: &[u8]) -> Result<(), PhyError> {
        if self.needs_apply.is_some() {
            self.retry_apply().await?;
        }
        self.enter(Role::Tx).await?;
        self.tx_health().await;
        let r = self.inner.tx(slot, bytes).await;
        self.tx_result(r).await
    }
    async fn tx_begin(&mut self, slot: u8) -> Result<(), PhyError> {
        if self.needs_apply.is_some() {
            self.retry_apply().await?;
        }
        self.enter(Role::Tx).await?;
        self.tx_health().await;
        let r = self.inner.tx_begin(slot).await;
        self.tx_result(r).await
    }
    async fn tx_part(&mut self, bytes: &[u8]) -> Result<(), PhyError> {
        let r = self.inner.tx_part(bytes).await;
        self.tx_result(r).await
    }
    async fn tx_end(&mut self) -> Result<(), PhyError> {
        let r = self.inner.tx_end().await;
        self.tx_result(r).await
    }
    async fn rx(&mut self, buf: &mut [u8]) -> Result<RxMeta, PhyError> {
        let e0 = cycles();
        // (the async `enter` returns at once when already receiving, but building its
        // future -- it holds the chip commands' -- cost ~600 cycles a call, 2026-09-28)
        if self.needs_apply.is_some() {
            self.retry_apply().await?;
        }
        if self.role != Role::Rx {
            self.enter(Role::Rx).await?;
        }
        RX_CALLS.fetch_add(1, Ordering::Relaxed);
        // the read-back's step: between blocks, as the RSSI step below (not while a whole
        // block is already waiting)
        if self.health_io.is_some() && self.inner.air_lag_words() * 32 < self.cfg.shape.format.block_bits() as usize {
            if let Some(m) = self.health_poll() {
                self.maintain(m).await;
            }
        }
        // the raw carrier's RSSI step, between blocks: the last block is already handed up and
        // this call is about to wait for the next one's bits, so the SPI holds up no block --
        // unless a whole block is already waiting, when it goes to a later call
        if self.rssi_due && self.inner.air_lag_words() * 32 < self.cfg.shape.format.block_bits() as usize {
            self.rssi_due = false;
            self.rssi_sample(!self.rssi_pending);
        }
        RX_ENTER_CYCLES.fetch_add(cycles().wrapping_sub(e0), Ordering::Relaxed);
        let i0 = RX_INNER_CYCLES.load(Ordering::Relaxed);
        let r = osrf_phy_api::timed(self.inner.rx(buf), &RX_INNER_CYCLES, &RX_INNER_POLLS).await;
        if matches!(&r, Ok(m) if m.partial_bits > 0) {
            RX_INNER_PARTIAL_CYCLES.fetch_add(RX_INNER_CYCLES.load(Ordering::Relaxed).wrapping_sub(i0), Ordering::Relaxed);
        }
        let post0 = cycles();
        RX_RETURNS.fetch_add(1, Ordering::Relaxed);
        let trace = RX_TRACE.load(Ordering::Relaxed);
        if trace {
            let now = cycles();
            let last = RX_LAST_RETURN.swap(now, Ordering::Relaxed);
            if last != 0 {
                let gap = now.wrapping_sub(last);
                if gap > RX_GAP_MAX_CYCLES.load(Ordering::Relaxed) {
                    RX_GAP_MAX_CYCLES.store(gap, Ordering::Relaxed);
                    if let Ok(m) = &r { RX_GAP_MAX_AT.store(m.period % 3000, Ordering::Relaxed); }
                }
                if gap > cycles_ms(20) {
                    let k = RX_LONG_GAP_COUNT.fetch_add(1, Ordering::Relaxed) as usize % 8;
                    RX_LONG_GAPS[k][0].store(r.as_ref().map(|m| m.period % 3000).unwrap_or(9999), Ordering::Relaxed);
                    RX_LONG_GAPS[k][1].store(gap / (cycles_ms(1) / 10).max(1), Ordering::Relaxed);
                }
            }
        }
        // The packet handler's span ends a block before the next header, so it catches every
        // header on its own (`PhHeader`).  The host's part: if the stream is gone (no block for
        // 40 periods: a lost span, or a header the handler missed), START_RX once per header,
        // early enough for the chip's ~1.5 ms settle before the header.
        let interval = self.cfg.shape.ph_header.interval();
        let block_bits = self.cfg.shape.format.block_bits();
        if interval != 0 {
            let hdr = self.cfg.shape.ph_header;
            let h = hdr.phase();
            if let Err(PhyError::Timeout) = &r {
                let (idle_words, last) = self.inner.idle();
                if self.inner.port_silent() || last.is_none() {
                    // No words at all: the chip's data clock stopped (it lost the signal and
                    // left the packet, or never had one).  Or words but no period ever: the
                    // chip clocks noise (a rack that stopped mid-stream leaves it doing that,
                    // 2026-09-28) and nothing to time a header from.  START_RX every ~100 ms
                    // until a block comes; the chip settles and catches the next header on
                    // its own.
                    let now = cycles();
                    if now.wrapping_sub(self.dead_rearm_at) > cycles_ms(100) {
                        self.dead_rearm_at = now;
                        PH_DEAD_REARM_TRIES.fetch_add(1, Ordering::Relaxed);
                        self.watch.cancel();
                        if self.radio.start_ph_stream_rx().await.is_ok() {
                            PH_DEAD_REARMS.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                } else if let Some(last) = last {
                    let lag_blocks = (self.inner.air_lag_words() as u32 * 32 + block_bits - 1) / block_bits;
                    let est = last.wrapping_add(1 + idle_words as u32 * 32 / block_bits + lag_blocks);
                    let target = hdr.next_after(est);
                    let to_go = target.wrapping_sub(est);
                    // not within 40 blocks after a header: the handler may have just caught it
                    // and the deframer not yet re-locked (a START_RX there killed fresh locks)
                    let since_header = interval - to_go;
                    if to_go >= 8 && since_header >= 40 && self.fallback_for != Some(target) {
                        self.fallback_for = Some(target);
                        let c0 = cycles();
                        self.watch.cancel();
                        if self.radio.start_ph_stream_rx().await.is_ok() {
                            let k = PH_REARMS.fetch_add(1, Ordering::Relaxed) as usize % 4;
                            LAST_REARMS[k][0].store(est % interval, Ordering::Relaxed);
                            LAST_REARMS[k][1].store(to_go, Ordering::Relaxed);
                        }
                        REARM_CYCLES_MAX.fetch_max(cycles().wrapping_sub(c0), Ordering::Relaxed);
                    }
                }
            }
            if let Ok(m) = &r {
                // bench: record the blocks from 12 before a header to 35 after, once
                let phase = m.period % interval;
                if trace && phase + 12 >= h && phase <= h + 35 {
                    let n = HEADER_TRACE_LEN.load(Ordering::Relaxed) as usize;
                    if n < HEADER_TRACE.len() {
                        HEADER_TRACE[n].store(((m.crc_ok as u32) << 15) | (phase + 1), Ordering::Relaxed);
                        HEADER_TRACE_LEN.store(n as u32 + 1, Ordering::Relaxed);
                    }
                }
                // RSSI: the modem reports zero mid-packet, so read it while the packet handler
                // is between packets -- the settle period before the header, which the air is
                // in when the reader delivers the block two before it (the reader lags ~1-2
                // blocks).  One read, no waiting: a missed window is just no sample this time.
                // The chip takes ~90 us to answer, too long to wait for on this executor (it
                // held the pack's DAC interrupt off, 2026-09-30): the command goes out on the
                // settle block and its reply is read on the next block delivered.
                let settle = m.period % interval == h.wrapping_sub(1 + osrf_stream::phy::PhHeader::SETTLE_BLOCKS);
                self.rssi_sample(settle);
                // (the interrupt-status probe after each header is gone: it stalled the reader
                // 1.2 ms on the chip's CTS every header)
                let prev = LAST_PERIOD.swap(m.period, Ordering::Relaxed);
                // bench: the per-period sync bitmap of the header cycle; a missing period stays 0
                if trace && interval != 0 && interval <= 768 {
                    let ph = (m.period % interval) as usize;
                    if prev != u32::MAX && m.period / interval != prev / interval {
                        // a new cycle: judge the finished one, then clear
                        let mut bits = [0u32; 24];
                        for (k, a) in CYCLE_BITS.iter().enumerate() { bits[k] = a.swap(0, Ordering::Relaxed); }
                        CYCLES.fetch_add(1, Ordering::Relaxed);
                        let mut run = 0u32;
                        let mut hole: Option<(u32, u32)> = None;
                        let h = self.cfg.shape.ph_header.phase() as usize;
                        for i in 0..interval as usize {
                            let good = (bits[i / 32] >> (i % 32)) & 1 == 1;
                            let near_header = i + 10 >= h && i <= h + 20;
                            if good || near_header {
                                run = 0;
                            } else {
                                run += 1;
                                if run >= 20 {
                                    let start = i as u32 + 1 - run;
                                    hole = Some(match hole { Some((s, _)) => (s, i as u32), None => (start, i as u32) });
                                }
                            }
                        }
                        if let Some((start, end)) = hole {
                            let k = HOLE_CYCLES.fetch_add(1, Ordering::Relaxed) as usize % 8;
                            // the finished cycle's number mod 8 in the high half: 0 = the beacon's
                            HOLE_STARTS[k][0].store(start | ((prev / interval) % 8) << 16, Ordering::Relaxed);
                            HOLE_STARTS[k][1].store(end, Ordering::Relaxed);
                            for (k, a) in HOLE_CYCLE_BITS.iter().enumerate() { a.store(bits[k], Ordering::Relaxed); }
                        }
                    }
                    if m.crc_ok {
                        CYCLE_BITS[ph / 32].fetch_or(1 << (ph % 32), Ordering::Relaxed);
                    }
                }
                if prev != u32::MAX {
                    let step = m.period.wrapping_sub(prev) as i32;
                    if !(-4..=4).contains(&step) {
                        let k = PERIOD_JUMPS.fetch_add(1, Ordering::Relaxed) as usize % 4;
                        LAST_JUMPS[k][0].store(prev, Ordering::Relaxed);
                        LAST_JUMPS[k][1].store(m.period, Ordering::Relaxed);
                        LAST_JUMPS[k][2].store(m.crc_ok as u32, Ordering::Relaxed);
                    }
                }
                if !m.crc_ok {
                    if self.cfg.shape.ph_header.takes(m.period) {
                        BAD_SYNC_AT_HEADER.fetch_add(1, Ordering::Relaxed);
                    } else {
                        BAD_SYNC_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        } else {
            // the raw carrier: no packet handler, so the current RSSI reads at any time (the walk
            // trace's signal column, 2026-10-02).  While blocks arrive, a request every 300th
            // block and its reply after the next, each at the start of the following `rx` (above):
            // read here, before the block is returned, the SPI held up the block in hand, at a
            // wall-clock time that wandered through the block cycle, and those reads made the
            // pack's 13-17 stray sink misses per 30 min (0 with the probe off, 2026-10-02).
            // With no block arriving there is nothing to hold up: a request every ~100 ms by the
            // clock and its reply at the next return, so a fade that takes every block still
            // shows its level.
            match &r {
                Ok(m) if m.partial_bits == 0 => {
                    self.rssi_at = cycles();
                    if self.rssi_pending || m.period % RAW_RSSI_EVERY_BLOCKS == 0 {
                        self.rssi_due = true;
                    }
                }
                Ok(_) => {}
                Err(_) => {
                    let now = cycles();
                    let window = now.wrapping_sub(self.rssi_at) > cycles_ms(RAW_RSSI_EVERY_MS);
                    if window {
                        self.rssi_at = now;
                    }
                    self.rssi_due = false;
                    self.rssi_sample(window);
                }
            }
        }
        let st = self.inner.deframer_stats();
        DEFRAMER.store([st.locks, st.unlocks, st.misses, st.blocks, st.overruns, st.slips], Ordering::Relaxed);
        FRAMING[self.branch as usize & 1].store(&st);
        RX_POST_CYCLES.fetch_add(cycles().wrapping_sub(post0), Ordering::Relaxed);
        // the chip gives no RSSI with a block: the probe's last reading stands for it
        r.map(|mut m| {
            m.rssi_dbm = m.rssi_dbm.or(self.last_rssi);
            m
        })
    }
    /// Instantaneous RSSI; puts the chip in direct receive if it is not
    /// already (a scan calls this right after `set_frequency_khz`).
    async fn rssi_inst(&mut self) -> Result<i16, PhyError> {
        self.enter(Role::Rx).await?;
        self.watch.cancel();
        self.radio.rssi_inst().await.map_err(map_err)
    }
    fn set_frame_bytes(&mut self, bytes: usize) {
        self.inner.set_frame_bytes(bytes)
    }
    fn max_frame_len(&self, slot: u8) -> usize {
        self.inner.max_frame_len(slot)
    }
}
