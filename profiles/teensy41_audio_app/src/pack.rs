// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Teensy 4 (i.MX RT1062) pack: the Pico 2 pack's streaming receiver on one core.
//!
//! The Pico pack splits its work over two cores: the radio reader (an interrupt executor), the
//! sink side (another) and the audio task (the thread executor) on core 0, and the decoder --
//! decodes and takes' checks -- on core 1.  Here the decoder runs from an interrupt
//! ([`PRIO_DECODER`]) that every job handed to it pends (`osrf_app_audio_link::DECODER_KICK`),
//! under the audio task's executor, which is under the radio's, which is under the sink
//! side's: the Pico's order, with the decoder preempted where it had a core of its own.  The
//! thread executor below them all runs the USB logger (it only transmits polled from thread
//! mode, see `teensy41_stack_and_usb_log`), the stats, the walk trace (and its flash saves) and the DAC trim, so no
//! print can hold up the audio.
//!
//! Wiring: the profile's pin map (`pinmap.rs`).  The default `breadboard` map is the rack's
//! (`main.rs`): the Si4463 on SPI 13/11/12, NSEL 10, SDN 9, nIRQ 6, GPIO0 (RX_DATA) -> pin 2,
//! GPIO1 (RX_DATA_CLK) -> pin 3; the Audio Shield's SGTL5000 on 23 MCLK, 21 BCLK, 20 LRCLK,
//! 7 data to the codec, 18 SDA, 19 SCL.  Every pin of that map is on the Teensy 4.0 too.
//!
//! The stack is build.rs's (88 KB, `OSRF_TEENSY_STACK_SIZE` overrides).  The bench found 89 KB used
//! before the decoder had run (2026-10-06), when the decoder and codec frames still took ~19 KB
//! each; with the codecs built in place static analysis puts the worst case at ~55 KB
//! (2026-10-08, not yet read on a board).

use crate::{bsp, flexio_rx, hal, interrupt, ral, sai_in, sai_out};
use crate::BlockingAsyncI2c;
use crate::{KEYS, LINK, STREAM_CONFIG};

// The stream format's block and the radio profile's must be one size: the plans (`osrf_link_mode`,
// `FillAll`) are sized by the profile, the frames by the format.  A rack built against a stale
// `osrf-link-mode` (another checkout's artifact in a shared target dir) framed the 8-bit sync
// word's 39-byte blocks with 38-byte plans and no pack could decode it (bench, 2026-10-25).
// And every mode's own block (`LinkMode::dual_frame_bytes`: 38 bytes behind the 16-bit sync
// word for `high_quality` and `low_latency`, 39 behind the 8-bit one for the rest) must be one
// the shape frames and finds.
const _: () = {
    let shape = STREAM_CONFIG.shape;
    let carrier = shape.format.payload_bytes as usize;
    assert!(
        carrier == osrf_link_mode::radio::SI4463_DUAL_1M.block_payload_bytes,
        "the stream format's block and SI4463_DUAL_1M's differ: a stale osrf-link-mode or osrf-stream build?"
    );
    let lists: [&[&osrf_link_mode::LinkMode]; 3] = [LINK.modes, &osrf_link_mode::ALL, &osrf_link_mode::WIDE_MODES];
    let mut l = 0;
    while l < lists.len() {
        let mut i = 0;
        while i < lists[l].len() {
            assert!(shape.carries(lists[l][i].dual_frame_bytes(carrier)), "a link mode's block is not one the stream shape frames");
            i += 1;
        }
        l += 1;
    }
};
use core::sync::atomic::{AtomicI32, AtomicU32, Ordering::Relaxed};
use embassy_executor::{InterruptExecutor, Spawner};
use embassy_time::{Duration, Timer};
use osrf_app_audio_link::{PackLink, PackShared};
use osrf_phy_api::Phy;
use osrf_phy_si446x_stream::Si446xStreamPhy;

#[path = "../../pico2_audio_app/src/walk.rs"]
mod walk;
/// The walk trace's per-radio words (`walk::EXT`): radio A's and B's RSSI apart and the periods
/// played from radio B.
const WALK_EXT: bool = true;
/// The walk trace saved to the boot NOR every 30 s and printed at the next boot.
#[path = "walk_flash.rs"]
mod walk_flash;
/// Every pack's watchdog (fed on the audio pipeline's progress), its reset after a panic or a
/// fault, and the bench's fault injection.
#[path = "pack_watchdog.rs"]
pub(crate) mod watchdog;
/// The DAC trim's clocks' difference kept across a reset (heard sooner after a fault).
#[path = "trim_note.rs"]
mod trim_note;
/// The gig image (`OSRF_PACK_GIG=1`; a private bench/gig-only exception, Jacob 2026-10-18, never
/// a product build): the channel record and the lock beep.
#[cfg(osrf_gig)]
#[path = "gig.rs"]
pub(crate) mod gig;
#[cfg(not(osrf_gig))]
const _: () = assert!(!osrf_audio::follow::gig::ON, "OSRF_PACK_GIG seen by the libraries and not by this crate's build.rs");

/// NVIC priorities (four bits, the top of the byte): the bit port's word above the DAC
/// FIFO's refill above the time driver above the executors, sink side over radio over audio
/// over the decoder, as on the Pico.
pub const PRIO_FLEXIO: u8 = 0;
/// The receive port's DMA wake (`flexio_rx`), level with the DAC's refill: the words themselves
/// need no interrupt (the DMA moves them).
pub const PRIO_PORT_WAKE: u8 = 16;
pub const PRIO_SAI: u8 = 16;
pub const PRIO_TIMER: u8 = 32;
pub const PRIO_DAC: u8 = 48;
pub const PRIO_RADIO: u8 = 64;
pub const PRIO_AUDIO: u8 = 80;
pub const PRIO_DECODER: u8 = 96;

const MHZ: u32 = bsp::board::ARM_FREQUENCY / 1_000_000;

static DAC_EXECUTOR: InterruptExecutor = InterruptExecutor::new();
static RADIO_EXECUTOR: InterruptExecutor = InterruptExecutor::new();
static AUDIO_EXECUTOR: InterruptExecutor = InterruptExecutor::new();

/// Bench: each executor's interrupt's own time (64-cycle units, the interrupts that preempted
/// it left out) and runs.  In units, not cycles: at 600 MHz a 32-bit cycle sum wraps in 7 s
/// and the bring-up line reads it every 20 s (the shares it printed were noise, one over 1000).
static EXEC_CYCLES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
static EXEC_RUNS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// Cycles spent in the executors' interrupts so far, wrapping: an interrupt's own time is its
/// span less what this advanced by meanwhile (the ones nested in it; they nest strictly).
static EXEC_NESTED: AtomicU32 = AtomicU32::new(0);
/// The cycle counter and `EXEC_NESTED` read together (an interrupt between the two reads would
/// count in one and not the other, and the difference wrapped to billions).
fn exec_mark() -> (u32, u32) {
    cortex_m::interrupt::free(|_| (dwt_cycles(), EXEC_NESTED.load(Relaxed)))
}
fn exec_account(k: usize, c0: u32, nested0: u32) {
    cortex_m::interrupt::free(|_| {
        let span = dwt_cycles().wrapping_sub(c0);
        let own = span.saturating_sub(EXEC_NESTED.load(Relaxed).wrapping_sub(nested0));
        EXEC_CYCLES[k].fetch_add(own >> 6, Relaxed);
        EXEC_NESTED.fetch_add(own, Relaxed);
    });
    EXEC_RUNS[k].fetch_add(1, Relaxed);
}

fn dwt_cycles() -> u32 {
    cortex_m::peripheral::DWT::cycle_count()
}

#[imxrt_rt::interrupt]
fn ENC1() {
    let (c0, n0) = exec_mark();
    // SAFETY: the executor started on this interrupt
    unsafe { DAC_EXECUTOR.on_interrupt() }
    exec_account(0, c0, n0);
}
#[imxrt_rt::interrupt]
fn ENC2() {
    let (c0, n0) = exec_mark();
    // SAFETY: as above
    unsafe { RADIO_EXECUTOR.on_interrupt() }
    exec_account(1, c0, n0);
}
#[imxrt_rt::interrupt]
fn ENC3() {
    let (c0, n0) = exec_mark();
    // SAFETY: as above
    unsafe { AUDIO_EXECUTOR.on_interrupt() }
    exec_account(2, c0, n0);
}

/// The decoder: set once before its interrupt is unmasked, then touched only there.
static mut DECODER: Option<osrf_app_audio_link::DecoderLoop> = None;
#[cfg(not(feature = "hq"))]
static DECODER_CODEC: static_cell::StaticCell<osrf_app_audio_link::MixCodec> = static_cell::StaticCell::new();
// Raw uninitialised storage has no StaticCell taken flag to initialise. Main
// claims it once, before ENC4 is unmasked, and writes the entire codec in place.
#[cfg(feature = "hq")]
#[link_section = ".uninit.osrf_decoder_codec"]
static mut DECODER_CODEC: core::mem::MaybeUninit<osrf_app_audio_link::MixCodec> = core::mem::MaybeUninit::uninit();
#[cfg(feature = "hq")]
#[link_section = ".uninit.osrf_audio_fallback_codec"]
static mut AUDIO_FALLBACK_CODEC: core::mem::MaybeUninit<osrf_app_audio_link::MixCodec> = core::mem::MaybeUninit::uninit();

#[imxrt_rt::interrupt]
fn ENC4() {
    let (c0, n0) = exec_mark();
    // SAFETY: set before the interrupt was unmasked; this handler is its only user and does
    // not nest in itself
    if let Some(d) = unsafe { (*core::ptr::addr_of_mut!(DECODER)).as_mut() } {
        while d.poll() {}
    }
    exec_account(3, c0, n0);
}

/// `osrf_app_audio_link::DECODER_KICK`: pend the decoder's interrupt.
fn kick_decoder() {
    cortex_m::peripheral::NVIC::pend(interrupt::ENC4);
}

fn set_priority(irq: interrupt, prio: u8) {
    // SAFETY: priorities are set before the interrupts they order run any task
    unsafe { cortex_m::Peripherals::steal().NVIC.set_priority(irq, prio) };
}

// --- the radio --------------------------------------------------------------------------------

/// The radios' SPI bus, shared by radio A and (a diversity pack) radio B: each transaction holds
/// it, in a critical section, for its own length only -- the bus is blocking underneath, so a
/// transaction never awaits, and the longest (a property write, ~16 bytes at 4 MHz) masks
/// interrupts ~35 us, under the DAC FIFO's ~60 us at its refill watermark.  The bit ports are
/// DMA-fed and need no interrupt in time.
static SPI_BUS: critical_section::Mutex<core::cell::RefCell<Option<hal::lpspi::Lpspi>>> = critical_section::Mutex::new(core::cell::RefCell::new(None));

/// One radio on [`SPI_BUS`], selected by its chip-select pin.
pub struct SharedSpi {
    cs: hal::gpio::Output,
}
impl embedded_hal::spi::ErrorType for SharedSpi {
    type Error = <hal::lpspi::Lpspi as embedded_hal::spi::ErrorType>::Error;
}
impl embedded_hal::spi::SpiDevice for SharedSpi {
    fn transaction(&mut self, operations: &mut [embedded_hal::spi::Operation<'_, u8>]) -> Result<(), Self::Error> {
        use embedded_hal::spi::{Operation, SpiBus};
        critical_section::with(|cs| {
            let mut bus = SPI_BUS.borrow_ref_mut(cs);
            let bus = bus.as_mut().expect("the radios' SPI bus is set up before the radios");
            self.cs.clear();
            let mut r = Ok(());
            for op in operations.iter_mut() {
                r = match op {
                    Operation::Read(b) => bus.read(b),
                    Operation::Write(b) => bus.write(b),
                    Operation::Transfer(rd, wr) => bus.transfer(rd, wr),
                    Operation::TransferInPlace(b) => bus.transfer_in_place(b),
                    Operation::DelayNs(ns) => {
                        cortex_m::asm::delay(*ns / 1000 * MHZ + MHZ);
                        Ok(())
                    }
                };
                if r.is_err() {
                    break;
                }
            }
            let f = bus.flush();
            self.cs.set();
            r.and(f)
        })
    }
}
impl embedded_hal_async::spi::SpiDevice for SharedSpi {
    async fn transaction(&mut self, operations: &mut [embedded_hal::spi::Operation<'_, u8>]) -> Result<(), Self::Error> {
        embedded_hal::spi::SpiDevice::transaction(self, operations)
    }
}

/// The radios' nIRQ, never waited on: the stream reads the bit port, not the chip's interrupts
/// (they are for the packet modes), so no pin is spent on it -- pin 6, the rack's nIRQ, is radio
/// B's clock on a diversity pack.
pub struct NoIrq;
impl embedded_hal::digital::ErrorType for NoIrq {
    type Error = core::convert::Infallible;
}
impl embedded_hal_async::digital::Wait for NoIrq {
    async fn wait_for_high(&mut self) -> Result<(), Self::Error> {
        core::future::pending().await
    }
    async fn wait_for_low(&mut self) -> Result<(), Self::Error> {
        core::future::pending().await
    }
    async fn wait_for_rising_edge(&mut self) -> Result<(), Self::Error> {
        core::future::pending().await
    }
    async fn wait_for_falling_edge(&mut self) -> Result<(), Self::Error> {
        core::future::pending().await
    }
    async fn wait_for_any_edge(&mut self) -> Result<(), Self::Error> {
        core::future::pending().await
    }
}

type Sdn = hal::gpio::Output;
type Radio = osrf_radio_si446x::Si446x<SharedSpi, Sdn, NoIrq, embassy_time::Delay>;
type PackStreamPhy = Si446xStreamPhy<'static, SharedSpi, Sdn, NoIrq, embassy_time::Delay, flexio_rx::FlexIoRx>;
static SI4463: static_cell::StaticCell<Radio> = static_cell::StaticCell::new();
static PHY: static_cell::StaticCell<PackStreamPhy> = static_cell::StaticCell::new();
static SI4463_B: static_cell::StaticCell<Radio> = static_cell::StaticCell::new();
static PHY_B: static_cell::StaticCell<PackStreamPhy> = static_cell::StaticCell::new();

static PACK_SHARED: PackShared = PackShared::new();
static PACK_LINK: PackLink = PackLink::new();

#[embassy_executor::task]
async fn radio_task(phy: &'static mut PackStreamPhy) -> ! {
    osrf_phy_api::timed(
        osrf_app_audio_link::pack_radio(phy, &LINK, &PACK_LINK, &PACK_SHARED),
        &osrf_app_audio_link::RADIO_POLL_CYCLES,
        &osrf_app_audio_link::RADIO_POLLS,
    )
    .await
}

/// A diversity pack's radio B, on the radio executor beside radio A.
#[embassy_executor::task]
async fn radio_b_task(phy: &'static mut PackStreamPhy) -> ! {
    osrf_app_audio_link::pack_radio_b(phy, &PACK_LINK, &PACK_SHARED).await
}

#[embassy_executor::task]
async fn dac_task(output: sai_out::SaiOut) -> ! {
    let mut output = output;
    osrf_app_audio_link::pack_dac_side(&mut output).await
}

#[embassy_executor::task]
async fn audio_task() -> ! {
    let mut stage = osrf_app_audio_link::CoreDecoder::new();
    let mut sink = osrf_audio_runtime::NullSink;
    #[cfg(not(feature = "hq"))]
    let audio = osrf_app_audio_link::pack_audio_with(&mut sink, &LINK, &KEYS, &PACK_LINK, &PACK_SHARED, Some(&mut stage));
    #[cfg(feature = "hq")]
    // SAFETY: this task has one instance and owns its fallback storage for life.
    let audio = osrf_app_audio_link::pack_audio_with_storage(&mut sink, &LINK, &KEYS, &PACK_LINK, &PACK_SHARED, Some(&mut stage),
        unsafe { &mut *core::ptr::addr_of_mut!(AUDIO_FALLBACK_CODEC) });
    watchdog::audio_with_fault(osrf_phy_api::timed(
        audio,
        &osrf_app_audio_link::AUDIO_POLL_CYCLES,
        &osrf_app_audio_link::AUDIO_POLLS,
    ))
    .await
}

// --- the DAC trim -----------------------------------------------------------------------------

/// The air-to-take setpoint the trim holds (us; 0 = learn it), as the Pico's
/// `OSRF_PACK_AIR_TAKE_US`: the playback timing, fixed.  The stats' "air mean" is this plus
/// the DAC's take-to-start (`sai_out::TAKE_TO_START_FRAMES`, ~165 us), as on the Pico.
/// This pack's own was the Pico's 315, and it held there: the ~580 us it showed was 315 + 100
/// + 165, not the trim failing.  Measured on the perfboard diversity pack (2026-10-12, 2 min
/// a setting, radio A's copy of every other period corrupted so that radio B carried half the
/// periods): 415, 315, 250, 200, 150 all 0 concealed, 0 lost; at 100 ~430 blocks/s taken
/// part-streamed.  With 2 correctable bits in every block of both radios (~6,000 corrected
/// bits/s): 250 no late block after the start, 200 2-4 a 30 s.  So 150, and a diversity pack
/// 250 with its margin.  A single-radio pack at 150 is not measured on its own.
/// The TLV320DAC3100's headphone analog volume as its register code (0 = 0 dB, then 0.5 dB
/// steps down to 117 = -78.3 dB, table 6-24), fixed: `OSRF_PACK_HP_VOL` at build time, else
/// the driver's default (40, -20.1 dB) -- or, with the volume pot (which drives the DAC's
/// digital volume), 0 dB.
#[allow(dead_code)]
const PACK_HP_VOL_SET: Option<u8> = match option_env!("OSRF_PACK_HP_VOL") {
    Some(v) => {
        let n = crate::parse_u32(v.as_bytes());
        assert!(n <= 117, "OSRF_PACK_HP_VOL is a register code, 0 (0 dB) ..= 117");
        Some(n as u8)
    }
    None => None,
};
#[allow(dead_code)]
const PACK_HP_VOL: u8 = match PACK_HP_VOL_SET {
    Some(n) => n,
    None => osrf_driver_audio_tlv320dac3100::Config::ADAFRUIT_PACK.hp_analog_volume,
};
/// With the volume pot: the analog volume it leaves fixed, `OSRF_PACK_HP_VOL` or 0 dB (the
/// pot's 0 dB end is then the level `OSRF_PACK_HP_VOL=0` gave without the pot).
#[allow(dead_code)]
const PACK_POT_HP_VOL: u8 = match PACK_HP_VOL_SET {
    Some(n) => n,
    None => 0,
};
const PACK_AIR_TAKE_US: i32 = match option_env!("OSRF_PACK_AIR_TAKE_US") {
    Some(v) => crate::parse_u32(v.as_bytes()) as i32,
    None => 150 + if crate::DIVERSITY { DIVERSITY_MARGIN_US } else { 0 },
};
/// A diversity pack's playback later than one radio's by this (us): room for the later radio's
/// copy of every period, so the timing stays the same whichever radio a period comes from.  In
/// the host simulation (`sim_pack::pack_runtime_two_branches`, 2026-10-07), with a 40 us skew
/// between the radios: at 100 every case -- clean, fades, damaged copies -- played 551-571 us
/// (1-99 %) and concealed 59-77 periods a minute against one radio's 59; at 50, 76-83 in the
/// fade and damage runs; at 0, 78 clean and 119 fading.  The radios' ports wake their readers
/// every four words, so the skew on the board may reach ~128 us.  Measured on the perfboard
/// pack (2026-10-12, the bring-up line's "radio copies" figure): 40-80 us on average, most
/// ~220 us; at 250 us setpoint radio B's copies covered radio A's losses with 0 concealed
/// (`OSRF_PACK_AIR_TAKE_US` overrides).
const DIVERSITY_MARGIN_US: i32 = 100;
/// The slack the trim holds when it has no air setpoint (us), as the Pico's.
const PACK_SLACK_TARGET_US: i32 = match option_env!("OSRF_PACK_SLACK_US") {
    Some(v) => crate::parse_u32(v.as_bytes()) as i32,
    None => 150,
};

static SLACK_WORST_US: AtomicI32 = AtomicI32::new(i32::MIN);
static STEP_FRAMES: AtomicU32 = AtomicU32::new(0);
static TRIM_PPM_NOW: AtomicI32 = AtomicI32::new(0);
static TRIM_WRITES: AtomicU32 = AtomicU32::new(0);

/// The Pico pack's `dac_trim_task` (its history is there) on PLL4's fraction: the audio clock
/// is the Teensy's here, so a trim is one register write and the codec is never touched.  The
/// demand goes to the fraction as it is (`sai_in::set_rate_ppm_fine`, ~0.035 ppm a count):
/// rounded to whole ppm, the clock ran up to 0.5 ppm off the demand and the fit, told the
/// rounded value, could not see it, so the air-to-take time drifted across the trim's 10 us
/// band and back (-11 / -12 ppm written turn about, ~1 write a second once the clocks'
/// difference sat near a half; soak 2026-10-12).
#[embassy_executor::task]
async fn dac_trim_task(base_ppm: i32) {
    let mut trim = osrf_audio_runtime::DacTrim::new(PACK_SLACK_TARGET_US);
    trim.set_air_setpoint((PACK_AIR_TAKE_US > 0).then_some(PACK_AIR_TAKE_US));
    if let Some(ppm) = trim_note::kept() {
        trim.restore_offset(ppm);
        defmt::info!("pack: trim starts from the clocks' difference kept over the reset: {} ppm", ppm);
    }
    let mut kept: Option<f32> = None;
    osrf_audio_runtime::OUTPUT_HOLD.store(true, Relaxed);
    let mut stream_looks = 0u32;
    let mut last_written: Option<f32> = Some(0.0);
    let mut last_resyncs: Option<u32> = None;
    let mut last_rejoins: Option<u32> = None;
    let mut ticker = embassy_time::Ticker::every(Duration::from_millis((osrf_audio_runtime::DacTrim::DT * 1000.0) as u64));
    loop {
        ticker.next().await;
        let start_generation = osrf_audio_runtime::output_start_generation();
        // the cycle counter the looks are timed on stopped (a debugger's disconnect clears
        // DEMCR, `keep_cycle_counter`): started again, this look skipped, the rate written stays
        if osrf_audio_runtime::keep_cycle_counter() {
            let _ = osrf_audio_runtime::take_air_to_take_mean();
            osrf_audio_runtime::DAC_SLACK_MIN_CYC.store(i32::MAX, Relaxed);
            osrf_audio_runtime::DAC_SLACK_MISSED.store(false, Relaxed);
            sai_out::GROUP_MARGIN_MIN_US.store(i32::MAX, Relaxed);
            trim.timebase_lost();
            defmt::warn!("pack: the cycle counter had stopped (a debugger's disconnect?): started again, trim look skipped");
            continue;
        }
        const BLOCK_US: f32 = 1_000_000.0 / 3000.0;
        let air_mean = osrf_audio_runtime::take_air_to_take_mean();
        trim.set_air_to_take(air_mean);
        let _ = osrf_audio_runtime::DAC_MARGIN_MIN.swap(i32::MAX, Relaxed);
        let cyc = osrf_audio_runtime::DAC_SLACK_MIN_CYC.swap(i32::MAX, Relaxed);
        let missed = osrf_audio_runtime::DAC_SLACK_MISSED.swap(false, Relaxed);
        let sample = if missed {
            Some(-(BLOCK_US as i32))
        } else if cyc != i32::MAX {
            Some(cyc / MHZ as i32)
        } else {
            None
        };
        let group = sai_out::GROUP_MARGIN_MIN_US.swap(i32::MAX, Relaxed);
        let sample = match (sample, group) {
            (s, i32::MAX) => s,
            (Some(s), g) => Some(s.min(g.max(-(BLOCK_US as i32) + 1))),
            (None, g) => Some(g.max(-(BLOCK_US as i32) + 1)),
        };
        // Use the synchronous DAC boundary token, not the audio task's later
        // statistics publication. A DAC interrupt can restart playout while
        // that task is still completing its previous step.
        let resyncs = start_generation;
        if last_resyncs.is_some_and(|r| r != resyncs) {
            osrf_audio_runtime::OUTPUT_HOLD.store(true, Relaxed);
            stream_looks = 0;
            defmt::info!("pack: playout resync: output held while the trim steps");
        }
        last_resyncs = Some(resyncs);
        // back on the same stream after a gap (`Playout::REJOIN_LEAD`): heard at once, no steps
        let rejoins = osrf_app_audio_link::PACK_PLAYOUT_REJOINS.load(Relaxed);
        if last_rejoins.is_some_and(|r| r != rejoins) {
            defmt::info!("pack: back on the same stream after a gap: output not held");
        }
        last_rejoins = Some(rejoins);
        trim.set_rejoins(rejoins);
        let held = osrf_audio_runtime::OUTPUT_HOLD.load(Relaxed);
        trim.set_audible(!held);
        let (worst, demand) = trim.look(sample, osrf_app_audio_link::PACK_LEAD_ERROR.load(Relaxed), resyncs, last_written.unwrap_or(0.0));
        SLACK_WORST_US.store(worst.unwrap_or(i32::MIN), Relaxed);
        if sample.is_some() {
            stream_looks += 1;
        }
        let stepping = trim.stepping();
        if held && ((trim.settled() && !stepping) || (stream_looks >= 10 && !stepping) || stream_looks >= 40)
            && osrf_audio_runtime::release_output_start_hold(start_generation)
        {
            defmt::info!("pack: output on ({}), {} frames stepped, air to take ref {} us", if trim.settled() && !stepping { "trim settled" } else { "stream time" },
                STEP_FRAMES.load(Relaxed), trim.air_ref().map_or(-1, |r| r as i32));
        }
        // heard and steady: the clocks' difference kept for the boot after a reset
        if !held && trim.settled() && !stepping {
            if let Some(o) = trim.held_offset().filter(|o| kept.is_none_or(|k| (k - o).abs() >= 0.05)) {
                trim_note::keep(o);
                kept = Some(o);
            }
        }
        let drop = trim.take_drop_frames();
        if drop > 0 {
            sai_out::OUT_DROP_FRAMES.fetch_add(drop, Relaxed);
            STEP_FRAMES.fetch_add(drop, Relaxed);
        }
        let insert = trim.take_insert_blocks();
        if insert > 0 {
            osrf_audio_runtime::OUT_INSERT_BLOCKS.fetch_add(insert, Relaxed);
            defmt::info!("pack: start step inserts {} block(s): slack was under the target", insert);
        }
        if option_env!("OSRF_PACK_TRIM_TRACE").is_some() {
            let (off, st, sk, se) = trim.bench_state();
            defmt::info!("trimtrace: air {} sample {} worst {} demand {} offset {} stepping {} slack_k {} settle {} written {}",
                air_mean, sample, worst, demand.map(|d| d.0), off, st, sk, se, last_written);
        }
        let Some((want, _)) = demand else { continue };
        if sai_in::set_rate_ppm_fine(base_ppm as f32 + want) {
            TRIM_WRITES.fetch_add(1, Relaxed);
        }
        last_written = Some(want);
        TRIM_PPM_NOW.store(if want >= 0.0 { (want + 0.5) as i32 } else { (want - 0.5) as i32 }, Relaxed);
    }
}

// --- the volume pot ---------------------------------------------------------------------------

/// ADC1 for the volume pot (`volume_pot = true` in the profile); nothing in the images without one.
#[cfg(osrf_volume_pot)]
pub type PotAdc = hal::adc::Adc;
#[cfg(not(osrf_volume_pot))]
pub type PotAdc = ();

/// `OSRF_PACK_VOLPOT=0` at build: a pot profile's image without the pot (the set-up's fixed
/// headphone level, no ADC reads, no volume writes), for comparing on the same board.
#[cfg(osrf_volume_pot)]
fn pot_on() -> bool {
    !matches!(option_env!("OSRF_PACK_VOLPOT"), Some("0"))
}
/// The pot's readings a second: plenty for a hand on a knob (the knob's filter has a ~4-reading
/// time constant, `osrf_driver_audio_tlv320dac3100::pot`).
#[cfg(osrf_volume_pot)]
const POT_HZ: u64 = 50;

/// Bench: the last raw reading, the readings not finished by the next tick, the volume writes
/// and the failed ones (the bring-up line).
#[cfg(osrf_volume_pot)]
static POT_RAW: AtomicU32 = AtomicU32::new(0);
#[cfg(osrf_volume_pot)]
static POT_TIMEOUTS: AtomicU32 = AtomicU32::new(0);
#[cfg(osrf_volume_pot)]
static POT_WRITES: AtomicU32 = AtomicU32::new(0);
#[cfg(osrf_volume_pot)]
static POT_WRITE_ERRORS: AtomicU32 = AtomicU32::new(0);
/// The level last written: page 0 / register 65's value (`DacLevel::volume_reg`), register 64's
/// (`DacLevel::control_reg`) in bits 15..8.
#[cfg(osrf_volume_pot)]
static POT_REG: AtomicU32 = AtomicU32::new(0);
/// The lowest and highest raw (oriented) reading and filtered position since the last
/// bring-up line: the wiper's noise at rest, which the knob's hysteresis must cover.
#[cfg(osrf_volume_pot)]
static POT_SPREAD: [AtomicU32; 4] = [AtomicU32::new(u32::MAX), AtomicU32::new(0), AtomicU32::new(u32::MAX), AtomicU32::new(0)];
/// The readings averaged for the first (set-up) reading: one noisy reading would start the
/// knob's held level up to a few codes off, for its hysteresis to correct with a write later.
#[cfg(osrf_volume_pot)]
const POT_START_READINGS: u32 = 16;

#[cfg(osrf_volume_pot)]
type PotCodec = osrf_driver_audio_tlv320dac3100::Tlv320dac3100<BlockingAsyncI2c<crate::i2c_guard::TimedLpi2c>>;

/// A 12-bit reading as the knob is turned: as read, or turned round for a pot wired with its
/// ends swapped (`volume_pot_reversed = true`), so the off end is the quiet end either way.
#[cfg(osrf_volume_pot)]
fn pot_oriented(raw: u16) -> u16 {
    if cfg!(osrf_volume_pot_reversed) { 4095u16.saturating_sub(raw) } else { raw }
}

/// The wiper's ADC1 channel, and ADC1 itself held so nothing else takes it.
#[cfg(osrf_volume_pot)]
struct PotInput {
    _adc: hal::adc::Adc,
    channel: u32,
}

/// ADC1 for the pot: 12 bits, 32 hardware averages (a conversion of 32 x 42 ADACK/8 cycles,
/// ~0.54 ms at the bsp's 20 MHz typical ADACK / 8 -- data sheet IMXRT1060CEC rev. 4 table 55;
/// the bsp calibrated it at boot), the wiper's pad an ADC input (keeper off,
/// `iomuxc::adc::prepare`).  Then [`POT_START_READINGS`] blocking readings averaged (~9 ms), in
/// thread mode before the codec set-up and before the radios and the stream start.
#[cfg(osrf_volume_pot)]
fn pot_start(mut adc: hal::adc::Adc, pin: crate::pinmap::Vol) -> (PotInput, u16) {
    adc.set_resolution(hal::adc::ResolutionBits::Res12);
    adc.set_averaging(hal::adc::AveragingCount::Avg32);
    let mut input = adc.input::<_, 1>(pin).ok().expect("the pin map's Vol is an ADC1 input (pinmap::checks)");
    let sum: u32 = (0..POT_START_READINGS).map(|_| adc.read_blocking(&mut input) as u32).sum();
    let raw = pot_oriented(((sum + POT_START_READINGS / 2) / POT_START_READINGS) as u16);
    POT_RAW.store(raw as u32, Relaxed);
    (PotInput { _adc: adc, channel: input.channel() }, raw)
}

/// Readings without spinning or timers of their own: each tick takes the conversion the last
/// one started (20 ms ago; it takes ~0.54 ms) and starts the next.
#[cfg(osrf_volume_pot)]
impl PotInput {
    fn adc1() -> ral::adc::ADC1 {
        // SAFETY: ADC1 is the pot's (`PotInput` holds the driver that set it up, unused
        // meanwhile); only its software-trigger channel, status and result registers are used
        unsafe { ral::adc::ADC1::instance() }
    }
    /// Start a conversion: a write to HC0 starts one (software trigger, CFG ADTRG = 0).
    fn convert(&self) {
        let adc1 = Self::adc1();
        ral::write_reg!(ral::adc, adc1, HC0, ADCH: self.channel);
    }
    /// The finished conversion's result, if it finished (reading R0 clears COCO0).
    fn take(&self) -> Option<u16> {
        let adc1 = Self::adc1();
        ral::read_reg!(ral::adc, adc1, HS, COCO0 == 1).then(|| ral::read_reg!(ral::adc, adc1, R0, CDATA) as u16)
    }
}

/// [`POT_REG`]'s value for a level.
#[cfg(osrf_volume_pot)]
fn pot_reg(level: osrf_driver_audio_tlv320dac3100::DacLevel) -> u32 {
    level.volume_reg() as u32 | (level.control_reg() as u32) << 8
}

/// The volume pot, on the thread executor -- under every interrupt executor, the decoder's and
/// the bit ports' and the DAC refill's interrupts, so neither the ADC reading (it converts
/// between ticks; no timer but the ticker) nor the volume writes can hold up the audio or the
/// radios.  The writes are the codec's I2C on the hardware LPI2C, polled (no critical section,
/// so preemptible); nothing else uses that bus once the codec is up (the DAC trim is PLL4's,
/// never the codec's).  A change is three 3-byte writes on page 0 (left and right volume, then
/// the mute bits), ~0.9 ms of this executor's time at 100 kHz; at rest, none.
#[cfg(osrf_volume_pot)]
#[embassy_executor::task]
async fn pot_task(input: PotInput, mut codec: PotCodec, mut knob: osrf_driver_audio_tlv320dac3100::pot::PotVolume) {
    let mut ticker = embassy_time::Ticker::every(Duration::from_hz(POT_HZ));
    let mut pending = None;
    input.convert();
    loop {
        ticker.next().await;
        let reading = input.take();
        input.convert();
        match reading {
            Some(raw) => {
                let raw = pot_oriented(raw);
                POT_RAW.store(raw as u32, Relaxed);
                pending = knob.update(raw).or(pending);
                let pos = knob.position() as u32;
                POT_SPREAD[0].fetch_min(raw as u32, Relaxed);
                POT_SPREAD[1].fetch_max(raw as u32, Relaxed);
                POT_SPREAD[2].fetch_min(pos, Relaxed);
                POT_SPREAD[3].fetch_max(pos, Relaxed);
            }
            None => {
                POT_TIMEOUTS.fetch_add(1, Relaxed);
            }
        }
        let Some(level) = pending else { continue };
        match codec.set_dac_level(level).await {
            Ok(()) => {
                pending = None;
                POT_WRITES.fetch_add(1, Relaxed);
                POT_REG.store(pot_reg(level), Relaxed);
            }
            Err(e) => {
                // the same setting again on the next reading, unless the pot has moved on
                if POT_WRITE_ERRORS.fetch_add(1, Relaxed) < 10 {
                    defmt::warn!("volume pot: DAC volume write failed: {}", defmt::Debug2Format(&e));
                }
            }
        }
    }
}

// --- stats ------------------------------------------------------------------------------------

/// S v7: v6 layout/size, but words 18/19 carry cumulative output-PLC loss onsets/blocks.
/// The Pico remains v6, whose words 18/19 are I2S read-back. See docs/pack_stats.md.
const STATS_RECORD: u32 = 0x5354_0007;

/// Once a second (ten a second for the first 3 s) the fixed S record, the C records of the
/// BCH corrections since, and the walk trace's second; every 20 s a bring-up line.
#[embassy_executor::task]
async fn stats_task() {
    // OSRF_PACK_FULL_STATS=1 (a diagnostic build): the audio task's full stats lines (decoded,
    // gated, bad tags, the last uncorrectable blocks and their lengths, beacons), not the brief
    // S record's counters, which then stay at zero (they are filled only in brief mode)
    if !matches!(option_env!("OSRF_PACK_FULL_STATS"), Some("1")) {
        osrf_app_audio_link::STATS_BRIEF.store(true, Relaxed);
    }
    let mut walk = walk::Walk::start();
    let mut last_cost = 0u32;
    let mut next_line_ms = 20_000u64;
    loop {
        let early = embassy_time::Instant::now().as_millis() < 3000;
        Timer::after_millis(if early { 100 } else { 1000 }).await;
        let t = dwt_cycles();
        let a = &osrf_audio_runtime::AIR_TO_TAKE_US;
        let (sum, n) = (a[0].swap(0, Relaxed), a[1].swap(0, Relaxed));
        let (lo, hi) = (a[2].swap(u32::MAX, Relaxed), a[3].swap(0, Relaxed));
        let late = osrf_audio_runtime::WHOLE_ENTRY_N[0].swap(0, Relaxed) + osrf_audio_runtime::WHOLE_ENTRY_N[1].swap(0, Relaxed);
        let c = |i: usize| osrf_app_audio_link::PACK_COUNTS[i].load(Relaxed);
        let start = (sai_out::TAKE_TO_START_FRAMES as u32) * 1_000_000 / 48_000;
        let words: [u32; 21] = [
            STATS_RECORD,
            embassy_time::Instant::now().as_millis() as u32,
            if n > 0 { sum / n + start } else { 0 },
            if n > 0 { lo + start } else { 0 },
            if n > 0 { hi + start } else { 0 },
            osrf_app_audio_link::PACK_DAC.concealed.swap(0, Relaxed),
            SLACK_WORST_US.load(Relaxed) as u32,
            late,
            (TRIM_PPM_NOW.load(Relaxed) as u32 & 0xFFFF) | (STEP_FRAMES.load(Relaxed) << 16),
            c(0),
            c(1),
            c(3),
            c(4),
            c(5),
            (c(6) << 16) | (c(7) & 0xFFFF),
            (last_cost << 16) | (TRIM_WRITES.load(Relaxed) & 0xFFFF),
            osrf_audio_runtime::STREAM_LATE_GROUPS.swap(0, Relaxed),
            osrf_audio_runtime::STREAM_PART_TAKES.swap(0, Relaxed),
            osrf_app_audio_link::DAC_PLC[0].load(Relaxed),
            osrf_app_audio_link::DAC_PLC[1].load(Relaxed),
            (osrf_audio::KS_ON_DEMAND.swap(0, Relaxed) << 16) | (sai_out::OUT_STALLS.load(Relaxed) & 0xFFFF),
        ];
        walk.note(words[1] / 1000, words[5], osrf_phy_si446x_stream::DEFRAMER.load()[1]);
        let mut rec = [0u8; 84];
        for (k, w) in words.iter().enumerate() {
            rec[k * 4..k * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        defmt::info!("S{=[u8]}", rec);
        framing_record(words[1]);
        // each BCH correction since the last record, as the Pico's 20-byte C records (no codec
        // writes here: the nearest-write fields say none)
        {
            static SENT: AtomicU32 = AtomicU32::new(0);
            let n = osrf_audio::CORRECTIONS_N.load(Relaxed);
            let mut s = SENT.load(Relaxed);
            if n.wrapping_sub(s) > osrf_audio::CORRECTIONS.len() as u32 {
                s = n.wrapping_sub(osrf_audio::CORRECTIONS.len() as u32);
            }
            while s != n {
                let e = &osrf_audio::CORRECTIONS[s as usize % osrf_audio::CORRECTIONS.len()];
                let mut c = [0u8; 20];
                c[0..4].copy_from_slice(&(embassy_time::Instant::now().as_millis() as u32).to_le_bytes());
                c[4..8].copy_from_slice(&e[0].load(Relaxed).to_le_bytes());
                c[8..12].copy_from_slice(&e[1].load(Relaxed).to_le_bytes());
                c[12..16].copy_from_slice(&i32::MAX.to_le_bytes());
                c[16..20].copy_from_slice(&0u32.to_le_bytes());
                defmt::info!("C{=[u8]}", c);
                s = s.wrapping_add(1);
            }
            SENT.store(s, Relaxed);
        }
        last_cost = dwt_cycles().wrapping_sub(t) / MHZ;
        if matches!(option_env!("OSRF_PACK_PINPROBE"), Some("1")) {
            let a = flexio_rx::pin_edges(0, 20_000);
            let b = if crate::DIVERSITY { flexio_rx::pin_edges(1, 20_000) } else { (0, 0) };
            defmt::info!("pinprobe: A data {} clk {} edges, B data {} clk {} edges (20000 reads each); words A {} B {}",
                a.0, a.1, b.0, b.1, flexio_rx::WORDS[0].load(Relaxed), flexio_rx::WORDS[1].load(Relaxed));
            {
                use osrf_phy_si446x_stream::{PH_ARMS, RX_PINS_RAW, RX_PINS_SEEN, RX_STATE};
                defmt::info!("pinprobe: last armed radio: pins seen {=u32:#010x} (per GPIO nibble: 1 low, 2 high), cfg {=u32:#010x}, state {=u32:#06x}, arms {}",
                    RX_PINS_SEEN.load(Relaxed), RX_PINS_RAW.load(Relaxed), RX_STATE.load(Relaxed), PH_ARMS.load(Relaxed));
            }
        }
        let now_ms = embassy_time::Instant::now().as_millis();
        if now_ms >= next_line_ms {
            next_line_ms = now_ms + 20_000;
            bring_up_line();
            health_line();
        }
    }
}

/// Every 20 s: each radio's state read-back (`osrf_phy_si446x_stream::HEALTH`).  Out of ITCM.
#[inline(never)]
#[link_section = ".osrf_cold.health_line"]
fn health_line() {
    for (r, h) in osrf_phy_si446x_stream::HEALTH.iter().enumerate().take(if crate::DIVERSITY { 2 } else { 1 }) {
        let [rounds, bad, recoveries, failed, fault] = h.load();
        defmt::info!("radio {} read-back: {} rounds, {} bad, {} recoveries ({} re-applies failed), last fault {=u32:#06x} (state | groups << 8 | no answer << 12 | stalled << 13); {} bench faults", r, rounds, bad, recoveries, failed, fault, osrf_phy_si446x_stream::FAULTS_INJECTED.load(Relaxed));
    }
}

/// F v1 (`docs/pack_stats.md`): each radio's framing counters, once a second after the S record.
const FRAMING_RECORD: u32 = 0x4652_0001;

/// The F record: magic, uptime (ms, the S record's), then for radio A and radio B
/// `osrf_phy_si446x_stream::FRAMING`'s eight cumulative counters (fresh locks, relocks on the
/// grid, unlocks, sync-failed blocks, slips, false locks, blocks without a period, overruns): 18
/// little-endian words, 72 bytes.  `tools/pack_events.py` prints their changes.  Out of ITCM
/// (as `bring_up_line`).
#[inline(never)]
#[link_section = ".osrf_cold.framing_record"]
fn framing_record(uptime_ms: u32) {
    let mut rec = [0u8; 72];
    rec[0..4].copy_from_slice(&FRAMING_RECORD.to_le_bytes());
    rec[4..8].copy_from_slice(&uptime_ms.to_le_bytes());
    for (r, f) in osrf_phy_si446x_stream::FRAMING.iter().enumerate() {
        for (k, w) in f.load().iter().enumerate() {
            let at = 8 + (r * 8 + k) * 4;
            rec[at..at + 4].copy_from_slice(&w.to_le_bytes());
        }
    }
    defmt::info!("F{=[u8]}", rec);
}

/// Bench, every 20 s: the port, the DAC feed, the executors' and the decoder's share of the
/// core, the stack's high-water mark.  Out of ITCM (as `poll_log`): once every 20 s.
#[inline(never)]
#[link_section = ".osrf_cold.bring_up_line"]
fn bring_up_line() {
    static LAST_US: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
    let pct = |k: usize| {
        let c = EXEC_CYCLES[k].swap(0, Relaxed) as u64 * 64;
        let now = embassy_time::Instant::now().as_micros() as u32;
        let span_us = now.wrapping_sub(LAST_US[k].swap(now, Relaxed)).max(1) as u64;
        (c * 1000 / (span_us * MHZ as u64)) as u32
    };
    let (dac, radio, audio, dec) = (pct(0), pct(1), pct(2), pct(3));
    defmt::info!(
        "teensy pack: port {} words, {} overruns (last at {} ms), {} idle irqs, {} wakes, {} stall fires, {} zero reads, {} sheds, lag {} words; dac {} blocks, {} stalls, {} silent frames, {} ready timeouts, {} irqs; core per mille: dac side {}, radio {}, audio {}, decoder {} ({} jobs, {} checks); stack used {} of {} bytes",
        flexio_rx::WORDS[0].load(Relaxed), flexio_rx::OVERRUNS[0].load(Relaxed), flexio_rx::OVERRUN_LAST_MS[0].load(Relaxed), flexio_rx::IDLE_IRQS[0].load(Relaxed), flexio_rx::WAKES[0].load(Relaxed),
        flexio_rx::STALL_FIRES[0].load(Relaxed), flexio_rx::READ_ZERO[0].load(Relaxed), flexio_rx::SHED[0].load(Relaxed), flexio_rx::fill(0),
        sai_out::RING.blocks.load(Relaxed), sai_out::OUT_STALLS.load(Relaxed), sai_out::RING.empty_frames.load(Relaxed), sai_out::OUT_READY_TIMEOUTS.load(Relaxed), sai_out::OUT_IRQS.load(Relaxed),
        dac, radio, audio, dec,
        osrf_app_audio_link::DECODER_CORE_JOBS.load(Relaxed), osrf_app_audio_link::DECODER_CHECK_N.load(Relaxed),
        stack_used(), stack_size()
    );
    defmt::info!(
        "teensy pack: output PLC totals: {} loss onsets, {} blocks concealed wholly or partly; last pitch lag {} samples; {} reconfirm mutes, {} gated takes, {} silent blocks (decoded, peak <= -90 dBFS)",
        osrf_app_audio_link::DAC_PLC[0].load(Relaxed),
        osrf_app_audio_link::DAC_PLC[1].load(Relaxed),
        osrf_app_audio_link::DAC_PLC[2].load(Relaxed),
        osrf_app_audio_link::PACK_RECONFIRMS.load(Relaxed),
        osrf_app_audio_link::PACK_COUNTS[2].load(Relaxed),
        osrf_audio_runtime::OUT_QUIET_GROUPS.load(Relaxed) / 4
    );
    // the block check's cost on this board (docs/link/detect_all.md: compare with the M7
    // model's counts): the decoder core's checks (one copy), the receiver's paired checks (two
    // radios' differing copies, on the audio executor) and the decode stages a block, means
    // and the worst since the last line, in CPU cycles (600 MHz: 1 us = 600; a block 333 us)
    {
        static LAST_CHECKS: AtomicU32 = AtomicU32::new(0);
        let n_all = osrf_app_audio_link::DECODER_CHECK_N.load(Relaxed);
        let n = n_all.wrapping_sub(LAST_CHECKS.swap(n_all, Relaxed));
        let sum = osrf_app_audio_link::DECODER_CHECK_CYCLES.swap(0, Relaxed);
        let worst = osrf_app_audio_link::DECODER_CHECK_WORST.swap(0, Relaxed);
        let pp = &osrf_audio::PAIR_PROBE;
        let (psum, pn, pworst) = (pp[0].swap(0, Relaxed), pp[1].swap(0, Relaxed), pp[2].swap(0, Relaxed));
        let nblk = osrf_audio::DECODE_PROBE[4].swap(0, Relaxed);
        let stage = |i: usize| osrf_audio::DECODE_PROBE[i].swap(0, Relaxed) / nblk.max(1);
        defmt::info!(
            "teensy pack: block check cycles: {} checks mean {} worst {}; {} paired checks mean {} worst {}; decode a block over {} blocks: keystream {} fec {} tag {} (gathering {}) unpack {}",
            n, if n > 0 { sum / n } else { 0 }, worst, pn, if pn > 0 { psum / pn } else { 0 }, pworst,
            nblk, stage(0), stage(1), stage(2), stage(5), stage(3)
        );
    }
    // the labels the pack took last and how many windows it has taken (a rename on the rack
    // shows here after USB is up; the change itself is logged by the audio task)
    let labels = osrf_app_audio_link::PACK_LABELS.lock(|c| c.get());
    let names = labels.map(|(l, n)| osrf_app_audio_link::labels_text(&l, n as usize)).unwrap_or_default();
    defmt::info!(
        "teensy pack: labels: {} windows accepted, now '{=str}'",
        osrf_app_audio_link::PACK_LABELS_ACCEPTED.load(Relaxed),
        names.as_str()
    );
    if crate::DIVERSITY {
        let r = PACK_SHARED.rssi();
        defmt::info!(
            "teensy pack: port B {} words, {} overruns (last at {} ms), {} stall fires, {} zero reads, {} sheds, lag {} words; RSSI A {} B {} dBm",
            flexio_rx::WORDS[1].load(Relaxed), flexio_rx::OVERRUNS[1].load(Relaxed), flexio_rx::OVERRUN_LAST_MS[1].load(Relaxed),
            flexio_rx::STALL_FIRES[1].load(Relaxed), flexio_rx::READ_ZERO[1].load(Relaxed), flexio_rx::SHED[1].load(Relaxed), flexio_rx::fill(1),
            r[0], r[1]
        );
        let k = &osrf_audio_runtime::BRANCH_SKEW;
        let (sum, n, max, a_first) = (k[0].swap(0, Relaxed), k[1].swap(0, Relaxed), k[2].swap(0, Relaxed), k[3].swap(0, Relaxed));
        defmt::info!("teensy pack: radio copies of a period {} us apart on average (most {}) over {} periods, radio A's first in {}; {} blocks flipped (bench); {} part-played blocks redone from the other radio's copy, the rest concealed, {} streams stopped at a radio switch (PBV R1)",
            if n > 0 { sum / n } else { 0 }, max, n, a_first, osrf_audio_runtime::FLIPPED_BLOCKS.load(Relaxed),
            osrf_audio_runtime::STREAM_OTHER_COPY_HELD.load(Relaxed), osrf_audio_runtime::STREAM_OTHER_COPY_STOPPED.load(Relaxed));
        let (a, b) = (PACK_SHARED.radio_stats(), PACK_SHARED.radio_stats_b());
        let pc = |i: usize| osrf_app_audio_link::PACK_PAIR_COUNTS[i].load(Relaxed);
        defmt::info!("teensy pack: radio A {} frames, {} sync fail, {} dropped, {} errors; radio B {} frames, {} sync fail, {} dropped, {} errors; audio task: {} arrivals, {} partials, {} held by the radio side; receiver: {} paired, {} alternates, {} duplicates, {} stale",
            a.frames, a.crc_fail, a.dropped, a.rx_errors, b.frames, b.crc_fail, b.dropped, b.rx_errors,
            osrf_audio_runtime::AD_ARRIVALS.load(Relaxed), osrf_audio_runtime::PARTIALS.load(Relaxed), osrf_audio_runtime::STREAM_RADIO_HELD.load(Relaxed),
            pc(0), pc(1), pc(2), pc(3));
    }
    #[cfg(osrf_volume_pot)]
    if pot_on() {
        let s = &POT_SPREAD;
        let (rlo, rhi, flo, fhi) = (s[0].swap(u32::MAX, Relaxed), s[1].swap(0, Relaxed), s[2].swap(u32::MAX, Relaxed), s[3].swap(0, Relaxed));
        defmt::info!("teensy pack: volume pot raw {} of 4095 ({}..{} since the last line, filtered {}..{}), {} writes ({} failed), DAC volume registers 64/65 {=u32:#06x}, {} readings unfinished",
            POT_RAW.load(Relaxed), rlo, rhi, flo, fhi, POT_WRITES.load(Relaxed), POT_WRITE_ERRORS.load(Relaxed), POT_REG.load(Relaxed), POT_TIMEOUTS.load(Relaxed));
    }
}

// --- the stack --------------------------------------------------------------------------------

unsafe extern "C" {
    static __estack: u32;
    static __sstack: u32;
}
const STACK_PAINT: u32 = 0xC5C5_C5C5;
fn stack_size() -> u32 {
    (core::ptr::addr_of!(__sstack) as u32).wrapping_sub(core::ptr::addr_of!(__estack) as u32)
}
/// Paint the stack below the current frame (less a margin) so its high-water mark can be read.
#[inline(never)]
fn paint_stack() {
    let bottom = core::ptr::addr_of!(__estack) as u32;
    let sp = cortex_m::register::msp::read();
    let mut p = bottom;
    while p + 4 < sp.saturating_sub(1024) {
        // SAFETY: stack words below the live frames, not yet in use
        unsafe { core::ptr::write_volatile(p as *mut u32, STACK_PAINT) };
        p += 4;
    }
}
fn stack_used() -> u32 {
    let bottom = core::ptr::addr_of!(__estack) as u32;
    let mut p = bottom;
    // SAFETY: reading stack words
    while p < core::ptr::addr_of!(__sstack) as u32 && unsafe { core::ptr::read_volatile(p as *const u32) } == STACK_PAINT {
        p += 4;
    }
    (core::ptr::addr_of!(__sstack) as u32).wrapping_sub(p)
}

// --- start ------------------------------------------------------------------------------------

/// The audio rate of the stream in ppm from 48 kHz: the period clock less the control and
/// header periods, which carry no audio (the Pico pack's `fs_trim_ppm`).
fn stream_ppm() -> i32 {
    let drops = STREAM_CONFIG.shape.caps.drops;
    const SPAN: u32 = 30_000;
    let ctl = if LINK.in_band_control {
        osrf_audio::control::Control::in_band(STREAM_CONFIG.shape.format.payload_bytes as usize)
    } else {
        osrf_audio::control::Control::new(STREAM_CONFIG.shape.format.payload_bytes as usize)
    };
    let audio = SPAN - ctl.count_up_to(SPAN) - drops.count_up_to(SPAN);
    let bits_per_symbol = match STREAM_CONFIG.setup.mod_type {
        osrf_radio_si446x::ModType::Gfsk4 => 2.0,
        _ => 1.0,
    };
    let periods_per_s = STREAM_CONFIG.setup.symbol_rate as f64 * bits_per_symbol / STREAM_CONFIG.shape.format.block_bits() as f64;
    let fs = periods_per_s * audio as f64 / SPAN as f64 * (osrf_audio::GROUPS_PER_BLOCK * osrf_codec::GROUP) as f64;
    ((fs / 48_000.0 - 1.0) * 1e6) as i32
}

pub struct PackPins {
    pub sck: crate::pinmap::Sck,
    pub sdo: crate::pinmap::Sdo,
    pub sdi: crate::pinmap::Sdi,
    pub nsel: crate::pinmap::Nsel,
    pub sdn: crate::pinmap::Sdn,
    pub rx_data: crate::pinmap::RxData,
    pub rx_dclk: crate::pinmap::RxDclk,
    /// Radio B (a diversity pack): its NSEL, SDN, GPIO0 (RX_DATA) and GPIO1 (RX_DATA_CLK).
    pub nsel_b: crate::pinmap::NselB,
    pub sdn_b: crate::pinmap::SdnB,
    pub rx_b_data: crate::pinmap::RxBData,
    pub rx_b_dclk: crate::pinmap::RxBDclk,
    pub mclk: crate::pinmap::Mclk,
    pub bclk: crate::pinmap::Bclk,
    pub lrclk: crate::pinmap::Lrclk,
    pub tx_data: crate::pinmap::TxData,
    pub scl: crate::pinmap::Scl,
    pub sda: crate::pinmap::Sda,
    /// The TLV320DAC3100 board's RESET (`[audio] output = "tlv320dac3100"`); unused with the SGTL5000.
    pub codec_rst: crate::pinmap::CodecRst,
    /// The volume pot's wiper (`volume_pot = true`): an ADC1 input.
    #[cfg(osrf_volume_pot)]
    pub vol: crate::pinmap::Vol,
}

/// A GPIO output on the port its pad is on (`gpio` = GPIO1..GPIO4).
fn output<P: hal::iomuxc::gpio::Pin<N>, const N: u8>(gpio: &mut [&mut hal::gpio::Port; 4], pin: P) -> hal::gpio::Output {
    gpio[N as usize - 1].output(pin).ok().expect("a pin on its own GPIO port")
}

/// Codec set-up attempts before the pack carries on without one (muted: the SAI runs, nothing
/// is configured to play it), and the wait between them: a missing or unpowered codec board
/// holds the radio side up for seconds (~2 s with the TLV320DAC3100, ~7 s with the SGTL5000's
/// own five tries per attempt), not forever.
const CODEC_TRIES: u32 = 10;
const CODEC_RETRY_MS: u64 = 200;

/// The codec's I2C (`i2c_guard`): the bus recovered by hand, the controller at 100 kHz with a
/// deadline on every transaction, then its bus-busy flag waited out -- right after the enable
/// the controller holds BUS_BUSY for its bus idle timeout (~20 us), and a first transaction
/// inside that failed every boot (`i2c_guard` module doc, 2026-10-15).
fn codec_i2c(lpi2c: crate::pinmap::Lpi2c, scl: crate::pinmap::Scl, sda: crate::pinmap::Sda) -> crate::i2c_guard::TimedLpi2c {
    let i2c = crate::i2c_guard::timed(lpi2c, scl, sda, bsp::board::Lpi2cClockSpeed::KHz100);
    match i2c.wait_idle(Duration::from_millis(1)) {
        Ok(t) => defmt::info!("codec i2c: bus idle {} us after the controller's enable", t.as_micros()),
        Err(s) => defmt::warn!("codec i2c: bus still busy 1 ms after the enable ({}); trying anyway", defmt::Debug2Format(&s)),
    }
    i2c
}

/// Set up and start the pack; the thread executor then runs the logger, stats and trim.
pub async fn run(
    spawner: Spawner,
    mut pins: PackPins,
    mut gpio: [&mut hal::gpio::Port; 4],
    lpspi: crate::pinmap::Lpspi,
    lpi2c: crate::pinmap::Lpi2c,
    ccm: &mut ral::ccm::CCM,
    ccm_analog: &mut ral::ccm_analog::CCM_ANALOG,
    pot_adc: PotAdc,
) -> ! {
    // the cycle counter (DEMCR.TRCENA, DWT_CTRL.CYCCNTENA): the runtime's slack and decode probes
    {
        // SAFETY: two debug-block bits
        let mut cp = unsafe { cortex_m::Peripherals::steal() };
        cp.DCB.enable_trace();
        cp.DWT.enable_cycle_counter();
    }
    paint_stack();
    watchdog::boot_arm();
    osrf_audio_runtime::CYC_PER_US.store(MHZ, Relaxed);
    osrf_phy_si446x_stream::CYC_PER_US.store(MHZ, Relaxed);
    set_priority(interrupt::GPT1, PRIO_TIMER);
    defmt::info!("teensy pack: {} MHz core, stream audio rate {} ppm", MHZ, stream_ppm());
    if matches!(option_env!("OSRF_PACK_SHELF"), Some("0")) {
        osrf_audio_runtime::OUTPUT_SHELF.store(false, Relaxed);
    }
    // OSRF_PACK_PLC: 0 codec only, 1 pitch repetition, 3 repetition + long cross-fade (default 2, mute)
    match option_env!("OSRF_PACK_PLC") {
        Some("0") => osrf_audio_runtime::PLC_MODE.store(0, Relaxed),
        Some("1") => osrf_audio_runtime::PLC_MODE.store(1, Relaxed),
        Some("2") => osrf_audio_runtime::PLC_MODE.store(2, Relaxed),
        Some("3") => osrf_audio_runtime::PLC_MODE.store(3, Relaxed),
        _ => {}
    }

    // the DAC feed first: the codec wants its MCLK before it answers on I2C
    let base_ppm = stream_ppm();
    let no_codec = matches!(option_env!("OSRF_PACK_NOCODEC"), Some("1"));
    let mut out = sai_out::SaiOut::new(&mut pins.mclk, &mut pins.bclk, &mut pins.lrclk, &mut pins.tx_data, !no_codec);
    sai_in::sai1_clocks(ccm, ccm_analog);
    sai_in::set_rate_ppm(base_ppm);
    out.start();
    defmt::info!("teensy pack: SAI1 transmitting (master, the pin map's MCLK, BCLK, LRCLK, data) at {} ppm", base_ppm);
    Timer::after_millis(10).await;

    // the codec as the clock's slave: line out off, headphones on, no trim writes ever
    if no_codec {
        defmt::info!("OSRF_PACK_NOCODEC: no codec set-up, the data pin not driven");
        let _ = (lpi2c, pins.scl, pins.sda, pot_adc);
    } else if crate::OUTPUT_TLV320DAC3100 {
        // the Adafruit TLV320DAC3100 board: its RESET is only pulled up, so pulse it low with MCLK
        // already running (datasheet 6.3.2: >= 10 ns low; 6.3.3: initialized within 1 ms of
        // RESET high), then the set-up as the clock's slave from MCLK (no codec PLL, so the PLL4
        // trim needs no I2C writes); the board's own jack is the headphone output
        let mut rst = output(&mut gpio, pins.codec_rst);
        rst.clear();
        Timer::after_millis(1).await;
        rst.set();
        Timer::after_millis(2).await;
        core::mem::forget(rst); // keep RESET driven high for good
        let i2c = codec_i2c(lpi2c, pins.scl, pins.sda);
        let mut codec = osrf_driver_audio_tlv320dac3100::Tlv320dac3100::new(BlockingAsyncI2c(i2c));
        // OSRF_PACK_HP_VOL's level (or the driver's default); with the volume pot, the analog
        // volume fixed (OSRF_PACK_HP_VOL or 0 dB) and the DAC's digital volume the pot's, read
        // before the set-up, which then starts at the pot's level, soft-stepped one 0.125 dB
        // step per two samples (page 0 / register 63 D1-D0 = 01, table 6-75)
        let cfg = osrf_driver_audio_tlv320dac3100::Config {
            hp_analog_volume: PACK_HP_VOL,
            ..osrf_driver_audio_tlv320dac3100::Config::ADAFRUIT_PACK
        };
        #[cfg(osrf_volume_pot)]
        let (pot, cfg) = if pot_on() {
            let (input, raw) = pot_start(pot_adc, pins.vol);
            let knob = osrf_driver_audio_tlv320dac3100::pot::PotVolume::new(raw);
            defmt::info!("volume pot: wiper reads {} of 4095 -> DAC volume {} half-dB, headphone analog volume code {}", raw, knob.initial(), PACK_POT_HP_VOL);
            let cfg = osrf_driver_audio_tlv320dac3100::Config {
                hp_analog_volume: PACK_POT_HP_VOL,
                dac_volume_half_db: knob.initial(),
                soft_step: osrf_driver_audio_tlv320dac3100::SoftStep::PerTwoSamples,
                ..cfg
            };
            (Some((input, knob)), cfg)
        } else {
            defmt::info!("OSRF_PACK_VOLPOT=0: volume pot not read, headphone level fixed");
            let _ = (pot_adc, pins.vol);
            (None, cfg)
        };
        let mut up = false;
        for attempt in 1..=CODEC_TRIES {
            match codec.init(&cfg, &mut embassy_time::Delay, 500).await {
                Ok(v) => {
                    defmt::info!(
                        "codec up (TLV320DAC3100, slave from MCLK) on attempt {}: NDAC {} MDAC {} DOSR {}, HP {=u8:#04x}",
                        attempt, v.dividers.ndac, v.dividers.mdac, v.dividers.dosr, v.hp_drivers_on
                    );
                    up = true;
                    break;
                }
                Err(e) => {
                    defmt::error!("codec init failed (attempt {} of {}): {} -- is the TLV320DAC3100 board wired (MCLK, BCK, WSEL, DIN, SDA, SCL, RST as the pin map says, VIN, GND)?", attempt, CODEC_TRIES, defmt::Debug2Format(&e));
                    Timer::after_millis(CODEC_RETRY_MS).await;
                }
            }
        }
        if up {
            match embassy_time::with_timeout(Duration::from_secs(2), codec.unmute()).await {
                Ok(Ok(())) => defmt::info!("codec unmuted"),
                Ok(Err(e)) => defmt::warn!("codec unmute: {}", defmt::Debug2Format(&e)),
                Err(_) => defmt::warn!("codec unmute: I2C did not finish in 2 s"),
            }
        } else {
            defmt::error!("no codec after {} tries: the radio side runs on, no audio out (reboot to try again)", CODEC_TRIES);
        }
        // the pot only drives a codec that came up
        #[cfg(osrf_volume_pot)]
        if let (true, Some((input, knob))) = (up, pot) {
            POT_REG.store(pot_reg(knob.written()), Relaxed);
            spawner.spawn(pot_task(input, codec, knob).unwrap());
        }
    } else {
        let _ = pot_adc;
        let i2c = codec_i2c(lpi2c, pins.scl, pins.sda);
        let mut codec = osrf_driver_audio_sgtl5000::Sgtl5000::new(BlockingAsyncI2c(i2c));
        let cfg = osrf_driver_audio_sgtl5000::Config { master: false, ..osrf_driver_audio_sgtl5000::Config::TEENSY_SHIELD };
        let mut up = false;
        for attempt in 1..=CODEC_TRIES {
            match codec.init_retry(&cfg, &mut embassy_time::Delay, 5, 100).await {
                Ok(v) => {
                    defmt::info!("codec up (slave) on attempt {}: CLK_CTRL {=u16:#06x} I2S_CTRL {=u16:#06x} PLL {=u16:#06x}", attempt, v.clk_ctrl, v.i2s_ctrl, v.pll_ctrl);
                    up = true;
                    break;
                }
                Err(e) => {
                    defmt::error!("codec init failed (attempt {} of {}): {} -- is the Audio Shield wired (23 MCLK, 21 BCLK, 20 LRCLK, 7 data, 18 SDA, 19 SCL, 3.3V, GND)?", attempt, CODEC_TRIES, defmt::Debug2Format(&e));
                    Timer::after_millis(CODEC_RETRY_MS).await;
                }
            }
        }
        if up {
            match embassy_time::with_timeout(Duration::from_secs(2), codec.unmute(cfg.hp_volume, cfg.line_out)).await {
                Ok(Ok(())) => defmt::info!("codec unmuted"),
                Ok(Err(e)) => defmt::warn!("codec unmute: {}", defmt::Debug2Format(&e)),
                Err(_) => defmt::warn!("codec unmute: I2C did not finish in 2 s"),
            }
        } else {
            defmt::error!("no codec after {} tries: the radio side runs on, no audio out (reboot to try again)", CODEC_TRIES);
        }
    }

    // the radio (as the rack's) and the receive port on its data clock
    hal::iomuxc::lpspi::prepare(&mut pins.sck);
    hal::iomuxc::lpspi::prepare(&mut pins.sdo);
    hal::iomuxc::lpspi::prepare(&mut pins.sdi);
    let mut spi = hal::lpspi::Lpspi::without_pins(lpspi);
    spi.disabled(|spi| spi.set_clock_hz(bsp::board::LPSPI_FREQUENCY, crate::SPI_HZ));
    critical_section::with(|cs| *SPI_BUS.borrow_ref_mut(cs) = Some(spi));
    let cs = output(&mut gpio, pins.nsel);
    cs.set();
    let sdn = output(&mut gpio, pins.sdn);
    sdn.set();
    // radio B's select is held high from the start, a diversity pack or not: an unwired pin
    // costs nothing, and a wired radio B never answers radio A's transactions
    let cs_b = output(&mut gpio, pins.nsel_b);
    cs_b.set();
    let radio = SI4463.init(osrf_radio_si446x::Si446x::new(SharedSpi { cs }, sdn, NoIrq, embassy_time::Delay, crate::SI4463_XO_HZ));
    let port = flexio_rx::FlexIoRx::new(&mut pins.rx_data, &mut pins.rx_dclk, ccm, ccm_analog);
    spawner.spawn(flexio_rx::stall_watch().unwrap());
    let phy = PHY.init({
        // OSRF_PACK_RSSI=0 at build: no SPI RSSI read between blocks
        // the chip's state read back once a second while it receives, the configuration
        // re-applied if it reset (a battery sag) or lost a setting (`osrf_radio_si446x::health`)
        let phy = Si446xStreamPhy::new(radio, port, STREAM_CONFIG).with_health(|r, c, o| r.command_nowait(c, o).map_err(|_| ()));
        if matches!(option_env!("OSRF_PACK_RSSI"), Some("0")) {
            phy
        } else {
            phy.with_rssi_probe(|r, send| if send { r.rssi_request_blocking().ok(); None } else { r.rssi_reply_blocking().ok() })
        }
    });
    // MODEM_AGC_CONTROL 0x82 over the table's 0xE2, as the Pico pack (body fades, 2026-10-06)
    let agc = match option_env!("OSRF_PACK_AGC_CONTROL") {
        Some(v) => crate::parse_u32(v.as_bytes()) & 0xFF,
        None => 0x82,
    };
    osrf_radio_si446x::AGC_CONTROL_OVERRIDE.store(0x100 | agc, Relaxed);
    loop {
        match phy.configure(&STREAM_CONFIG).await {
            // a dead MISO reads 0xFF, which is also the chip's "clear to send": every command
            // then looks accepted, so the part number is the proof that the radio answered
            Ok(()) => match phy.radio().part_info().await.map(|p| p.part) {
                Ok(0x4463) => break,
                pi => {
                    defmt::error!("radio configured but its part number reads {}: no radio on the SPI (MISO, NSEL, SDN, power?)", defmt::Debug2Format(&pi));
                    Timer::after_secs(2).await;
                }
            },
            Err(e) => {
                let pi = phy.radio().part_info().await.map(|p| p.part);
                defmt::error!("radio configure failed: {} (part_info now: {})", defmt::Debug2Format(&e), defmt::Debug2Format(&pi));
                Timer::after_secs(2).await;
            }
        }
    }
    defmt::info!("radio configured: {} Hz, direct mode receive, MODEM_AGC_CONTROL {=u32:#04x}", STREAM_CONFIG.setup.frequency_hz, agc);
    // the channel the pack starts on: where the frequency follow's tuner starts from (the gig
    // image: the last channel its flash record holds, both radios there)
    let config_khz = STREAM_CONFIG.setup.frequency_hz / 1000;
    #[cfg(osrf_gig)]
    let start_khz = gig::boot(config_khz).await;
    #[cfg(not(osrf_gig))]
    let start_khz = config_khz;
    #[cfg(osrf_gig)]
    if start_khz != config_khz {
        if let Err(e) = phy.set_frequency_khz(start_khz).await {
            defmt::warn!("gig: radio A to {} kHz failed: {}", start_khz, defmt::Debug2Format(&e));
        }
    }
    PACK_LINK.channel_khz.store(start_khz, Relaxed);
    // a diversity pack's radio B: its own shutdown line, so it boots after A as on the Pico
    let phy_b = if crate::DIVERSITY {
        let sdn_b = output(&mut gpio, pins.sdn_b);
        sdn_b.set();
        let radio_b = SI4463_B.init(osrf_radio_si446x::Si446x::new(SharedSpi { cs: cs_b }, sdn_b, NoIrq, embassy_time::Delay, crate::SI4463_XO_HZ));
        let port_b = flexio_rx::FlexIoRx::new_b(&mut pins.rx_b_data, &mut pins.rx_b_dclk, ccm, ccm_analog);
        let phy_b = PHY_B.init({
            let phy = Si446xStreamPhy::new(radio_b, port_b, STREAM_CONFIG).with_branch(1).with_health(|r, c, o| r.command_nowait(c, o).map_err(|_| ()));
            if matches!(option_env!("OSRF_PACK_RSSI"), Some("0")) {
                phy
            } else {
                phy.with_rssi_probe(|r, send| if send { r.rssi_request_blocking().ok(); None } else { r.rssi_reply_blocking().ok() })
            }
        });
        loop {
            match phy_b.configure(&STREAM_CONFIG).await {
                // a dead MISO reads 0xFF, which is also the chip's "clear to send": every command
                // then looks accepted, so the part number is the proof that the radio answered
                Ok(()) => match phy_b.radio().part_info().await.map(|p| p.part) {
                    Ok(0x4463) => break,
                    pi => {
                        defmt::error!("radio B configured but its part number reads {}: no radio on the SPI (MISO, NSEL, SDN, power?)", defmt::Debug2Format(&pi));
                        Timer::after_secs(2).await;
                    }
                },
                Err(e) => {
                    let pi = phy_b.radio().part_info().await.map(|p| p.part);
                    defmt::error!("radio B configure failed: {} (part_info now: {})", defmt::Debug2Format(&e), defmt::Debug2Format(&pi));
                    Timer::after_secs(2).await;
                }
            }
        }
        defmt::info!("radio B configured: whole blocks into the same channel (branch 1)");
        // both radios on one frequency
        #[cfg(osrf_gig)]
        if start_khz != config_khz {
            if let Err(e) = phy_b.set_frequency_khz(start_khz).await {
                defmt::warn!("gig: radio B to {} kHz failed: {}", start_khz, defmt::Debug2Format(&e));
            }
        }
        Some(phy_b)
    } else {
        let _ = (cs_b, pins.sdn_b, pins.rx_b_data, pins.rx_b_dclk);
        None
    };
    // bench fault injection (off unless set at build): `OSRF_FAULT_RADIO=freq:<s>` writes a
    // wrong frequency into a radio, `reset:<s>` pulses its SDN, that many seconds from here; the
    // first radio receiving with its read-back on takes it (`osrf_phy_si446x_stream::arm_fault`)
    const RADIO_FAULT: (u32, u32) = match option_env!("OSRF_FAULT_RADIO") {
        Some(v) => osrf_phy_si446x_stream::parse_fault(v),
        None => (0, 0),
    };
    if RADIO_FAULT.0 != 0 {
        osrf_phy_si446x_stream::arm_fault(RADIO_FAULT.0, RADIO_FAULT.1 * 1000);
        defmt::warn!("bench: radio fault {=str} armed for {} s from now (OSRF_FAULT_RADIO)", option_env!("OSRF_FAULT_RADIO").unwrap_or(""), RADIO_FAULT.1);
    }

    // the streaming pack (D49): blocks handed up in parts, decoded and played a group at a
    // time, only in a mode that streams (`LinkMode::streams_play`: direct; whole checked blocks
    // in the rest, 2026-10-25: under one codeword a block every streamed group is unchecked),
    // switched as the pack follows the rack's mode.  OSRF_PACK_STREAM=0 at build: whole blocks
    // in every mode; =1: streamed in every mode.  The takes' checks on the decoder, the reader
    // on its own executor (so the audio task need not yield to it)
    let stream_fixed = match option_env!("OSRF_PACK_STREAM") {
        Some("0") => Some(false),
        Some("1") => Some(true),
        _ => None,
    };
    let stream = stream_fixed.unwrap_or(LINK.mode().streams_play());
    osrf_stream::phy::PARTIAL_BLOCKS.store(stream_fixed != Some(false), Relaxed);
    osrf_audio_runtime::STREAM_ON.store(stream, Relaxed);
    osrf_audio_runtime::STREAM_TRIM_EARLY.store(stream, Relaxed);
    // whole blocks: no partials from the radios until a switch to a streamed mode
    // (`osrf_audio_runtime::set_streaming`)
    osrf_phy_api::PARTIALS_PAUSED.store(!stream, Relaxed);
    osrf_app_audio_link::STREAM_BY_MODE.store(stream_fixed.is_none(), Relaxed);
    osrf_app_audio_link::DECODER_CHECKS.store(true, Relaxed);
    osrf_audio_runtime::YIELD_FOR_RADIO.store(false, Relaxed);
    osrf_stream::phy::WORD_CYCLES.store((bsp::board::ARM_FREQUENCY as u64 * 32 / (2 * STREAM_CONFIG.setup.symbol_rate as u64)) as u32, Relaxed);

    // the decoder, from its interrupt
    {
        let width = LINK.layout.get(LINK.mix).copied().unwrap_or(osrf_link_mode::Width::Mono);
        // in place (osrf_app_audio_link::codec_into): by value, the codec's ~18.8 KB sat in this
        // start-up future's poll frame for good
        #[cfg(not(feature = "hq"))]
        let storage = DECODER_CODEC.uninit();
        #[cfg(feature = "hq")]
        // SAFETY: main runs once; only the decoder owns this after initialisation.
        let storage = unsafe { &mut *core::ptr::addr_of_mut!(DECODER_CODEC) };
        let codec = osrf_app_audio_link::codec_into(storage, LINK.mode().codec(width));
        // SAFETY: before its interrupt is unmasked
        unsafe { *core::ptr::addr_of_mut!(DECODER) = Some(osrf_app_audio_link::DecoderLoop::new(codec, width)) };
        osrf_app_audio_link::DECODER_KICK.store(kick_decoder as fn() as usize, Relaxed);
        set_priority(interrupt::ENC4, PRIO_DECODER);
        // SAFETY: its handler is above
        unsafe { cortex_m::peripheral::NVIC::unmask(interrupt::ENC4) };
    }
    // silent until the trim has settled (its start step is a jump in the audio): held before
    // the audio can start, released by the trim
    let trim_on = !matches!(option_env!("OSRF_PACK_DACTRIM"), Some("0"));
    if trim_on {
        osrf_audio_runtime::enable_output_start_hold();
    }
    set_priority(interrupt::ENC1, PRIO_DAC);
    set_priority(interrupt::ENC2, PRIO_RADIO);
    set_priority(interrupt::ENC3, PRIO_AUDIO);
    let dac = DAC_EXECUTOR.start(interrupt::ENC1);
    let radio = RADIO_EXECUTOR.start(interrupt::ENC2);
    let audio = AUDIO_EXECUTOR.start(interrupt::ENC3);
    dac.spawn(dac_task(out).unwrap());
    radio.spawn(radio_task(phy).unwrap());
    if let Some(phy_b) = phy_b {
        radio.spawn(radio_b_task(phy_b).unwrap());
    }
    audio.spawn(audio_task().unwrap());
    if trim_on {
        spawner.spawn(dac_trim_task(base_ppm).unwrap());
    }
    spawner.spawn(stats_task().unwrap());
    if !matches!(option_env!("OSRF_PACK_WALK"), Some("0")) {
        spawner.spawn(walk::dump_task().unwrap());
        // OSRF_PACK_WALK_FLASH=1: the trace also saved to flash every 30 s and replayed at the
        // next boot (walk images); otherwise in RAM only, so no flash writes unless asked for
        if matches!(option_env!("OSRF_PACK_WALK_FLASH"), Some("1")) || cfg!(osrf_gig) {
            spawner.spawn(walk_flash::task().unwrap());
            spawner.spawn(walk_flash::replay_task().unwrap());
        }
    }
    #[cfg(osrf_gig)]
    spawner.spawn(gig::task(config_khz, &PACK_LINK).unwrap());
    spawner.spawn(watchdog::watchdog_task().unwrap());
    if watchdog::SAI_FAULT {
        spawner.spawn(watchdog::sai_fault_task().unwrap());
    }
    defmt::info!("teensy pack: running (decoder on ENC4, executors on ENC1-3)");
    loop {
        Timer::after_secs(3600).await;
    }
}
