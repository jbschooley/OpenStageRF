// SPDX-License-Identifier: AGPL-3.0-or-later
//! Teensy 4.1 audio RACK on the Si4463 in direct mode: the chip's TX_DATA_CLK (module GPIO1 ->
//! pin 3) clocks a FlexIO1 transmit shifter whose data (pin 2 -> module GPIO0) carries the stream
//! frames; the rack encoder runs on the M7 with generated tones (`[audio] input = "tone"`) or,
//! later, a codec.  Everything about the link (`LINK`, `KEYS`, `ROUTES`, `STREAM_CONFIG`) comes
//! from the TOML profile through `build.rs`, exactly as on the Pico 2.
//!
//! Wiring (module -> Teensy): SPI as `radio_partinfo` (SCK 13, MOSI 11, MISO 12, NSEL 10, SDN 9,
//! IRQ 6), GPIO0 <- pin 2 (TX_DATA), GPIO1 -> pin 3 (TX_DATA_CLK).  No LED: pin 13 is SCK.

#![no_std]
#![no_main]
// one role per image (`osrf_pack`, build.rs): the other role's items go unused
#![cfg_attr(osrf_pack, allow(dead_code, unused_imports, unused_variables, unused_mut, unreachable_code))]
// the M7 capacity bench image (src/m7_bench.rs) never reaches the rack's code
#![cfg_attr(feature = "m7-bench", allow(dead_code, unused_imports, unused_variables, unused_mut, unreachable_code))]
#![cfg_attr(any(feature = "panel-bench", feature = "panel-update"), allow(dead_code, unused_imports, unused_variables, unused_mut, unreachable_code))]

include!(concat!(env!("OUT_DIR"), "/config.rs"));

#[cfg(all(feature = "adc-i2c4", any(osrf_pack, not(osrf_input_pcm1863), feature="adc-cold-probe", feature="adc-bus-probe", feature="adc-release-probe", feature="panel-bench", feature="panel-update", feature="m7-bench")))]
compile_error!("adc-i2c4 requires the PCM186x live rack profile without pin18/19 diagnostics or maintenance modes");

#[cfg(feature = "adc-cold-probe")]
mod adc_cold_probe;
#[cfg(all(feature = "adc-cold-probe", any(osrf_pack, not(osrf_input_pcm1863), feature="adc-bus-probe", feature="adc-release-probe", feature="adc-slow-control", feature="panel-bench", feature="panel-update", feature="pico-panel", feature="m7-bench")))]
compile_error!("adc-cold-probe requires the PCM186x rack profile without other diagnostic or panel features");

#[cfg(all(feature = "adc-bus-probe", any(osrf_pack, not(osrf_input_pcm1863), feature="panel-bench", feature="panel-update", feature="m7-bench")))]
compile_error!("adc-bus-probe requires the PCM186x live rack profile");

#[cfg(all(any(feature = "panel-bench", feature = "panel-update"), osrf_pack))]
compile_error!("panel-bench requires a rack profile; pack pin assignments differ");
#[cfg(all(feature = "panel-bench", feature = "m7-bench"))]
compile_error!("Select only one bench mode");
#[cfg(feature = "panel-bench")]
mod panel_bench;
#[cfg(feature = "panel-update")]
mod panel_update;
#[cfg(all(feature="panel-update",any(feature="pico-panel",feature="panel-bench",feature="m7-bench")))]
compile_error!("panel-update is a separate updater image, not a live-audio or bench feature");
#[cfg(all(feature = "pico-panel", osrf_pack))]
compile_error!("pico-panel currently implements only the rack pin map");
#[cfg(all(feature = "pico-panel", any(feature = "panel-bench", feature = "m7-bench")))]
compile_error!("pico-panel is a live audio feature; select no bench mode");
#[cfg(feature = "pico-panel")]
mod panel_host;
#[cfg(all(feature="pico-panel",feature="native-layout"))]
mod panel_layouts;

use core::cell::{Cell, RefCell};
use core::sync::atomic::{compiler_fence, AtomicU32, Ordering};
use core::task::Waker;

use teensy4_bsp as bsp;

use bsp::board;
use bsp::hal;
use bsp::interrupt;
use bsp::ral;

use critical_section::{CriticalSection, Mutex};
use embassy_executor::Spawner;
use embassy_futures::yield_now;
use embassy_time::{Instant, Timer};
use embassy_time_driver::Driver;
use embassy_time_queue_utils::Queue;

// (defmt timestamp: embassy-time's `defmt-timestamp-uptime`, pulled in by osrf-app-radio-bench)

// --- embassy-time driver on GPT1 ----------------------------------------------------------

/// PERCLK, the root clock of GPT1 (and of the PIT and GPT2, which these images do not use), set
/// by `perclk_from_oscillator`: the 24 MHz crystal undivided, as PJRC's Teensy core runs it
/// (cores/teensy4/startup.c).  The bsp leaves it at 1 MHz (`board::PERCLK_FREQUENCY`, no longer
/// true here), where an `Instant::now()` (a read of GPT1's CNT) was measured at ~1.3-1.8k
/// cycles on the rack: the read waits on the slow counter clock.
const PERCLK_HZ: u32 = board::XTAL_OSCILLATOR_FREQUENCY;
const _: () = assert!(PERCLK_HZ == 24_000_000);
/// GPT1's prescaler brings PERCLK back to the 1 MHz embassy tick the code is written for.
const GPT_DIVIDER: u32 = PERCLK_HZ / embassy_time_driver::TICK_HZ as u32;
const _: () = assert!(PERCLK_HZ as u64 == GPT_DIVIDER as u64 * embassy_time_driver::TICK_HZ);

/// PERCLK from the oscillator with no division (CCM_CSCMR1 PERCLK_CLK_SEL = 1, PERCLK_PODF =
/// 0, i.MX RT1060 reference manual, CCM chapter), its clock gates off while it changes as the
/// bsp does when it sets the clock up; they are back on (the bsp's setting) after.
fn perclk_from_oscillator(ccm: &mut ral::ccm::CCM) {
    use hal::ccm::{clock_gate, perclk_clk};
    for gate in clock_gate::PERCLK_CLOCK_GATES {
        gate.set(ccm, clock_gate::OFF);
    }
    perclk_clk::set_selection(ccm, perclk_clk::Selection::Oscillator);
    perclk_clk::set_divider(ccm, 1);
    for gate in clock_gate::PERCLK_CLOCK_GATES {
        gate.set(ccm, clock_gate::ON);
    }
}

/// Half of the 32-bit counter range: OCR2 fires here so `period` advances twice per wrap.
const HALF_PERIOD: u32 = 0x8000_0000;

struct AlarmState {
    /// Tick the armed alarm is due at; `u64::MAX` when nothing is armed.
    timestamp: Cell<u64>,
}

struct GptDriver {
    /// Number of half-wraps seen: incremented at CNT == 0x8000_0000 (OCR2) and
    /// at rollover.  `now()` combines it with CNT without a lock; the arithmetic
    /// stays correct as long as each interrupt is serviced within 2^31 ticks.
    period: AtomicU32,
    alarm: Mutex<AlarmState>,
    queue: Mutex<RefCell<Queue>>,
}

embassy_time_driver::time_driver_impl!(static DRIVER: GptDriver = GptDriver {
    period: AtomicU32::new(0),
    alarm: Mutex::new(AlarmState { timestamp: Cell::new(u64::MAX) }),
    queue: Mutex::new(RefCell::new(Queue::new())),
});

/// The GPT1 register block.  The `Gpt` handle from the BSP is consumed by
/// [`init`]; afterwards the driver and its ISR are the block's only users.
fn gpt1() -> ral::gpt::GPT1 {
    // SAFETY: a pointer to GPT1's registers; the driver is the sole owner after `init`.
    unsafe { ral::gpt::GPT1::instance() }
}

/// 64-bit tick from the period counter and the 32-bit CNT.  `period` advances
/// at the half-way mark and at the wrap, so its parity says which half CNT is
/// in; XOR-ing that in makes a stale `period` (interrupt not yet serviced)
/// still produce the right value.
fn calc_now(period: u32, counter: u32) -> u64 {
    ((period as u64) << 31) + ((counter ^ ((period & 1) << 31)) as u64)
}

impl Driver for GptDriver {
    fn now(&self) -> u64 {
        let period = self.period.load(Ordering::Relaxed);
        compiler_fence(Ordering::Acquire);
        let counter = ral::read_reg!(ral::gpt, gpt1(), CNT);
        calc_now(period, counter)
    }

    fn schedule_wake(&self, at: u64, waker: &Waker) {
        critical_section::with(|cs| {
            let mut queue = self.queue.borrow(cs).borrow_mut();
            if queue.schedule_wake(at, waker) {
                let mut next = queue.next_expiration(self.now());
                while !self.set_alarm(cs, next) {
                    next = queue.next_expiration(self.now());
                }
            }
        })
    }
}

impl GptDriver {
    /// Arm OCR1 for `at`.  Returns `false` if `at` is already in the past (the
    /// compare may have been missed), in which case nothing stays armed.
    fn set_alarm(&self, cs: CriticalSection, at: u64) -> bool {
        let alarm = self.alarm.borrow(cs);
        alarm.timestamp.set(at);
        let gpt = gpt1();
        // Only the low 32 bits are compared: an alarm more than 2^32 ticks out
        // fires early and `on_interrupt` re-arms it (it leaves OCR1 as is).
        ral::write_reg!(ral::gpt, gpt, OCR[0], at as u32);
        ral::modify_reg!(ral::gpt, gpt, IR, OF1IE: 1);
        if at <= self.now() {
            ral::modify_reg!(ral::gpt, gpt, IR, OF1IE: 0);
            ral::write_reg!(ral::gpt, gpt, SR, OF1: 1);
            alarm.timestamp.set(u64::MAX);
            false
        } else {
            true
        }
    }

    fn trigger_alarm(&self, cs: CriticalSection) {
        let mut next = self.queue.borrow(cs).borrow_mut().next_expiration(self.now());
        while !self.set_alarm(cs, next) {
            next = self.queue.borrow(cs).borrow_mut().next_expiration(self.now());
        }
    }

    fn on_interrupt(&self) {
        let gpt = gpt1();
        let sr = ral::read_reg!(ral::gpt, gpt, SR);
        // Each flag is cleared with its own write-1 so a flag that sets between
        // the read and the write is not lost (the HAL's `clear_elapsed` would
        // write back every flag it read).
        if sr & ral::gpt::SR::OF2::mask != 0 {
            ral::write_reg!(ral::gpt, gpt, SR, OF2: 1);
            self.period.fetch_add(1, Ordering::Relaxed);
        }
        if sr & ral::gpt::SR::ROV::mask != 0 {
            ral::write_reg!(ral::gpt, gpt, SR, ROV: 1);
            self.period.fetch_add(1, Ordering::Relaxed);
        }
        if sr & ral::gpt::SR::OF1::mask != 0 {
            critical_section::with(|cs| {
                ral::write_reg!(ral::gpt, gpt, SR, OF1: 1);
                let due = self.alarm.borrow(cs).timestamp.get();
                if due <= self.now() {
                    self.trigger_alarm(cs);
                }
                // else: an early fire of a far-future alarm; OCR1 still holds
                // its low 32 bits and fires again on the next wrap.
            });
        }
    }

    /// Start GPT1 as the time base.  Called once, before the executor runs.
    fn init(gpt: hal::gpt::Gpt) {
        let mut gpt = gpt;
        // PERCLK (24 MHz, `perclk_from_oscillator`) over GPT_DIVIDER: a 1 MHz free-running
        // 32-bit count.
        gpt.set_clock_source(hal::gpt::ClockSource::PeripheralClock);
        gpt.set_divider(GPT_DIVIDER);
        gpt.set_mode(hal::gpt::Mode::FreeRunning);
        gpt.set_reset_on_enable(true);
        gpt.set_wait_mode_enable(true);
        gpt.set_output_compare_count(hal::gpt::OutputCompareRegister::OCR2, HALF_PERIOD);
        gpt.set_output_interrupt_on_compare(hal::gpt::OutputCompareRegister::OCR2, true);
        gpt.set_rollover_interrupt_enable(true);
        gpt.enable();
        // The handle is just a pointer; keep it from ever running a destructor.
        core::mem::forget(gpt);
        // SAFETY: the handler below is the only consumer of GPT1's interrupt.
        unsafe { cortex_m::peripheral::NVIC::unmask(interrupt::GPT1) };
    }
}

#[imxrt_rt::interrupt]
fn GPT1() {
    DRIVER.on_interrupt();
}


// --- radio glue (as si4463_tx) -------------------------------------------------------------

use embassy_sync::waitqueue::AtomicWaker;
use embedded_hal::digital::ErrorType;
use osrf_app_audio_link::CoreEncoder;
use osrf_audio::input::{Matched, Router, Stereo};
use osrf_audio_runtime::{capture_loop, CaptureChannel, CaptureQueue};

#[cfg(osrf_pack)]
mod flexio_rx;
#[cfg(osrf_pack)]
mod pack;
#[cfg(osrf_pack)]
mod pinmap;
mod nor_flash;
#[cfg(not(osrf_pack))]
mod rack_names;
mod clk_pad;
mod sai_in;
#[cfg(osrf_input_pcm1863)]
mod studio_adc;
#[cfg(not(osrf_pack))]
mod radio_off;
#[cfg(not(osrf_pack))]
mod control_line;
// the rack's codec / ADC bus (a pack builds it unused: the rack's bring-up compiles there too)
mod i2c_guard;
#[cfg(feature = "m7-bench")]
mod m7_bench;
#[cfg(osrf_pack)]
mod sai_out;

/// A boot step done: the rack's boot-phase watchdog refreshed (`radio_off`); nothing on a pack.
fn boot_step() {
    #[cfg(not(osrf_pack))]
    radio_off::boot_step();
}

/// The configured carrier against this board's own clock harmonics (`osrf_clock_plan`): a
/// warning in the boot log when one falls in the declared band plus the guard, with the nearest
/// clear centre within 3 MHz on a 25 kHz grid.  Nothing is changed: the radio stays on
/// `frequency_khz`.
fn clock_plan_check() {
    use osrf_clock_plan::{self as plan, Band};
    // a tone rack never starts SAI1
    let clocks = if cfg!(osrf_pack) || !INPUT_TONE { plan::teensy41::AUDIO } else { plan::teensy41::NO_SAI };
    let band = Band::new(FREQUENCY_HZ as u64, CARRIER_KHZ as u64 * 1000);
    let mut hits = plan::hits(band, clocks);
    let Some(first) = hits.next() else {
        if let Some(n) = plan::nearest(band.centre_hz, clocks) {
            defmt::info!(
                "clock plan: {=u64} Hz +-{=u64} kHz (+{=u64} kHz guard) clear of this board's clock harmonics; nearest {=str} x{=u64} at {=u64} Hz",
                band.centre_hz, band.width_hz / 2000, band.guard_hz / 1000, clocks[n.clock].name, n.n, n.hz
            );
        }
        return;
    };
    for h in core::iter::once(first).chain(hits) {
        defmt::warn!(
            "clock plan: {=str} x{=u64} = {=u64} Hz (+-{=u64} Hz) is inside the carrier {=u64} Hz +-{=u64} kHz (+{=u64} kHz guard), {=i64} Hz from the centre",
            clocks[h.clock].name, h.n, h.hz, h.spread_hz, band.centre_hz, band.width_hz / 2000, band.guard_hz / 1000, h.offset_hz
        );
    }
    const WINDOW_HZ: u64 = 3_000_000;
    match plan::clean_centre(band, clocks, band.centre_hz - WINDOW_HZ, band.centre_hz + WINDOW_HZ, 25_000) {
        Some(c) => defmt::warn!("clock plan: nearest clear centre {=u64} Hz (within 3 MHz, 25 kHz grid); frequency_khz is left as configured", c),
        None => defmt::warn!("clock plan: no clear centre within 3 MHz on a 25 kHz grid; frequency_khz is left as configured"),
    }
}
use osrf_phy_api::Phy;
use osrf_phy_si446x_stream::Si446xStreamPhy;
use osrf_stream::phy::BitPort;

/// 30 MHz crystal on the AS10-M4463D.
const SI4463_XO_HZ: u32 = 30_000_000;
const SPI_HZ: u32 = 4_000_000;

struct BlockingAsyncSpi<S>(S);
impl<S: embedded_hal::spi::ErrorType> embedded_hal::spi::ErrorType for BlockingAsyncSpi<S> {
    type Error = S::Error;
}
impl<S: embedded_hal::spi::SpiBus> embedded_hal_async::spi::SpiBus for BlockingAsyncSpi<S> {
    async fn read(&mut self, words: &mut [u8]) -> Result<(), S::Error> {
        self.0.read(words)
    }
    async fn write(&mut self, words: &[u8]) -> Result<(), S::Error> {
        self.0.write(words)
    }
    async fn transfer(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), S::Error> {
        self.0.transfer(read, write)
    }
    async fn transfer_in_place(&mut self, words: &mut [u8]) -> Result<(), S::Error> {
        self.0.transfer_in_place(words)
    }
    async fn flush(&mut self) -> Result<(), S::Error> {
        self.0.flush()
    }
}

// the blocking side too, for the transmit path's power writes between blocks (the fade
// emulator, `OSRF_RACK_FADE`): an ExclusiveDevice over it is then a blocking SpiDevice
impl<S: embedded_hal::spi::SpiBus> embedded_hal::spi::SpiBus for BlockingAsyncSpi<S> {
    fn read(&mut self, words: &mut [u8]) -> Result<(), S::Error> {
        self.0.read(words)
    }
    fn write(&mut self, words: &[u8]) -> Result<(), S::Error> {
        self.0.write(words)
    }
    fn transfer(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), S::Error> {
        self.0.transfer(read, write)
    }
    fn transfer_in_place(&mut self, words: &mut [u8]) -> Result<(), S::Error> {
        self.0.transfer_in_place(words)
    }
    fn flush(&mut self) -> Result<(), S::Error> {
        self.0.flush()
    }
}

/// How long the boot waits for the host to open the USB log port before it goes on (ms;
/// `OSRF_USB_WAIT_MS` at build): 2000 on a rack, 0 on a pack.  The wait was 2 s on both
/// until 2026-10-15, the pack's first 2 s from power-on to the codec (bench boot logs,
/// 2026-10-14/15).  Without it the logger queues the log (imxrt-log's 1 KB buffer) until the
/// host reads, dropping frames that do not fit (imxrt-log 0.2's source; not yet seen on the
/// board): the boot lines come first, the stats records from ~0.5 s may be cut until the port
/// is open.  A bench image that wants all of its first seconds sets 2000.
const USB_WAIT_MS: u32 = match option_env!("OSRF_USB_WAIT_MS") {
    Some(v) => parse_u32(v.as_bytes()),
    None if cfg!(osrf_pack) => 0,
    None => 2000,
};

/// Bench fade emulator: `OSRF_RACK_FADE=<hi>:<lo>:<ms>` at build alternates the transmit power
/// between PA_PWR_LVL `hi` and `lo` every `ms` (a fast fade at the pack, repeatable), applied
/// by the transmit path at its next block.
const fn parse_u32_field(s: &[u8], field: usize) -> Option<u32> {
    let (mut i, mut f, mut v, mut any) = (0, 0, 0u32, false);
    while i < s.len() {
        let c = s[i];
        if c == b':' {
            if f == field {
                return if any { Some(v) } else { None };
            }
            f += 1;
            v = 0;
            any = false;
        } else if f == field && c >= b'0' && c <= b'9' {
            v = v * 10 + (c - b'0') as u32;
            any = true;
        }
        i += 1;
    }
    if f == field && any { Some(v) } else { None }
}
const FADE: Option<(u8, u8, u32)> = match option_env!("OSRF_RACK_FADE") {
    Some(s) => match (parse_u32_field(s.as_bytes(), 0), parse_u32_field(s.as_bytes(), 1), parse_u32_field(s.as_bytes(), 2)) {
        (Some(h), Some(l), Some(ms)) => Some((h as u8, l as u8, ms)),
        _ => None,
    },
    None => None,
};

#[embassy_executor::task]
async fn fade_task(hi: u8, lo: u8, ms: u32) {
    use core::sync::atomic::Ordering::Relaxed;
    let mut low = false;
    loop {
        Timer::after_millis(ms as u64).await;
        low = !low;
        osrf_phy_si446x_stream::TX_POWER_REQUEST.store(0x100 | if low { lo } else { hi } as u32, Relaxed);
    }
}

/// The codec's control bus: the LPI2C driver is blocking; the codec driver wants the async
/// trait.  A register write is a few hundred microseconds at 100 kHz, once at start-up.  (The
/// studio ADC's bus yields instead: `i2c_guard::YieldingLpi2c`.)
#[cfg_attr(osrf_input_pcm1863, allow(dead_code))]
struct BlockingAsyncI2c<T>(T);
impl<T: embedded_hal::i2c::ErrorType> embedded_hal::i2c::ErrorType for BlockingAsyncI2c<T> {
    type Error = T::Error;
}
impl<T: embedded_hal::i2c::I2c> embedded_hal_async::i2c::I2c for BlockingAsyncI2c<T> {
    async fn transaction(&mut self, address: u8, operations: &mut [embedded_hal::i2c::Operation<'_>]) -> Result<(), T::Error> {
        self.0.transaction(address, operations)
    }
}

/// The rack's capture, drained by its own task so the SAI interrupt's ring never waits
/// on the pump; rate-matched to the air by the pump (`rate_match`: the codec runs on
/// PLL4, the Si4463 on its crystal).
static CAPTURE: CaptureChannel<embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex, 2> = CaptureChannel::new();

/// The rack's audio clock steered to the radio (`OSRF_RACK_I2S_MASTER=1`): the feed takes a
/// block from the SAI ring per audio period at the air's pace, so the ring's backlog drifts
/// with the clock difference; the loop holds its low point (just before each header, where
/// the feed has read ahead of the header hole) at `TARGET` words.  A ppm of rate moves the
/// backlog ~0.096 words/s; KP 2.6 ppm/word is a ~4 s time constant.
#[embassy_executor::task]
async fn rack_trim_task(base_ppm: i32) {
    // words: twelve frames of margin until 2026-10-01 (8 let the feed find the ring empty ~5
    // times a second with the interrupt at 16 words, 2026-09-30); 8 with the interrupt at 2
    // words: the feed waits for samples now and then, the port does not underrun (2 did);
    // `OSRF_RACK_TRIM_TARGET=<words>`
    const TARGET: f32 = match option_env!("OSRF_RACK_TRIM_TARGET") {
        Some(v) => parse_u32(v.as_bytes()),
        None => 8,
    } as f32;
    const KP: f32 = 2.6;
    const KI: f32 = 0.05;
    const DT: f32 = 0.5;
    let mut integ = 0f32;
    let mut ticker = embassy_time::Ticker::every(embassy_time::Duration::from_millis((DT * 1000.0) as u64));
    loop {
        ticker.next().await;
        let m = sai_in::BACKLOG_MIN.swap(usize::MAX, core::sync::atomic::Ordering::Relaxed);
        if m == usize::MAX || m > 4096 {
            continue; // no blocks taken yet
        }
        let e = m as f32 - TARGET;
        integ = (integ + KI * e * DT).clamp(-300.0, 300.0);
        // backlog above target: the input clock runs ahead of the air, slow it (−ppm)
        let adj = (-(KP * e + integ)).clamp(-500.0, 500.0);
        sai_in::set_rate_ppm(base_ppm + adj as i32);
        RACK_TRIM_LAST_MIN.store(m as u32, core::sync::atomic::Ordering::Relaxed);
    }
}
static RACK_TRIM_LAST_MIN: AtomicU32 = AtomicU32::new(0);

#[embassy_executor::task]
async fn capture_task(input: sai_in::SaiIn) -> ! {
    capture_loop(Stereo(input), CAPTURE.sender()).await
}

/// nIRQ as an async `Wait`: poll the pad, yield to the executor between looks.
struct PollIrq(hal::gpio::Input);
impl ErrorType for PollIrq {
    type Error = core::convert::Infallible;
}
impl embedded_hal_async::digital::Wait for PollIrq {
    async fn wait_for_high(&mut self) -> Result<(), Self::Error> {
        while !self.0.is_set() {
            yield_now().await;
        }
        Ok(())
    }
    async fn wait_for_low(&mut self) -> Result<(), Self::Error> {
        while self.0.is_set() {
            yield_now().await;
        }
        Ok(())
    }
    async fn wait_for_rising_edge(&mut self) -> Result<(), Self::Error> {
        self.wait_for_low().await?;
        self.wait_for_high().await
    }
    async fn wait_for_falling_edge(&mut self) -> Result<(), Self::Error> {
        self.wait_for_high().await?;
        self.wait_for_low().await
    }
    async fn wait_for_any_edge(&mut self) -> Result<(), Self::Error> {
        if self.0.is_set() {
            self.wait_for_low().await
        } else {
            self.wait_for_high().await
        }
    }
}

// --- the FlexIO1 transmit bit port -----------------------------------------------------------
//
// Shifter 0 transmits MSB first on pin 2 (FXIO1_D04); timer 0 counts both edges of the data
// clock on pin 3 (FXIO1_D05, the radio's GPIO1) and reloads the shifter every 32 edges -- the
// pin-clocked transmitter that ran bit-exact in `flexio_loopback`, with the radio as the clock
// source instead of timer 2.  The ISR refills SHIFTBUF from a word ring the phy fills through
// `BitPort::write`; an empty ring sends zeros and counts an underrun.

use hal::iomuxc::{self, flexio as fxio_pin};

const TX_DATA_LINE: u32 = 4;
const TX_DCLK_LINE: u32 = 5;
const _: () = assert!(<bsp::pins::t41::P2 as fxio_pin::Pin<1>>::OFFSET as u32 == TX_DATA_LINE);
const _: () = assert!(<bsp::pins::t41::P3 as fxio_pin::Pin<1>>::OFFSET as u32 == TX_DCLK_LINE);
const TX_SHIFTER: usize = 0;
const TX_TIMER: usize = 0;
const BITS_PER_WORD: u32 = 32;
const FLEXIO_PRED: u32 = 2;
const FLEXIO_PODF: u32 = 4;

mod regs {
    use super::*;
    use ral::flexio::{SHIFTCTL, TIMCFG, TIMCMP, TIMCTL};
    pub(crate) const fn shiftctl(timsel: u32, timpol: u32, pincfg: u32, pinsel: u32, pinpol: u32, smod: u32) -> u32 {
        timsel << SHIFTCTL::TIMSEL::offset
            | timpol << SHIFTCTL::TIMPOL::offset
            | pincfg << SHIFTCTL::PINCFG::offset
            | pinsel << SHIFTCTL::PINSEL::offset
            | pinpol << SHIFTCTL::PINPOL::offset
            | smod << SHIFTCTL::SMOD::offset
    }
    pub(crate) const fn timctl(trgsel: u32, trgpol: u32, trgsrc: u32, pincfg: u32, pinsel: u32, pinpol: u32, timod: u32) -> u32 {
        trgsel << TIMCTL::TRGSEL::offset
            | trgpol << TIMCTL::TRGPOL::offset
            | trgsrc << TIMCTL::TRGSRC::offset
            | pincfg << TIMCTL::PINCFG::offset
            | pinsel << TIMCTL::PINSEL::offset
            | pinpol << TIMCTL::PINPOL::offset
            | timod << TIMCTL::TIMOD::offset
    }
    pub(crate) const fn timcfg(timout: u32, timdec: u32, timrst: u32, timdis: u32, timena: u32, tstop: u32, tstart: u32) -> u32 {
        timout << TIMCFG::TIMOUT::offset
            | timdec << TIMCFG::TIMDEC::offset
            | timrst << TIMCFG::TIMRST::offset
            | timdis << TIMCFG::TIMDIS::offset
            | timena << TIMCFG::TIMENA::offset
            | tstop << TIMCFG::TSTOP::offset
            | tstart << TIMCFG::TSTART::offset
    }
    const SMOD_TRANSMIT: u32 = 2;
    pub(crate) const PIN_INPUT: u32 = 0;
    const PIN_OUTPUT: u32 = 3;
    pub(crate) const TIMOD_COUNTER16: u32 = 3;
    pub(crate) const TIMDEC_PIN_BOTH: u32 = 2;
    pub(crate) const TIMENA_ALWAYS: u32 = 0;
    pub(crate) const TIMDIS_NEVER: u32 = 0;
    pub(crate) const TIMOUT_ZERO: u32 = 1;
    pub(crate) const EDGES_PER_WORD_M1: u32 = 2 * BITS_PER_WORD - 1;
    pub const TX_SHIFTCTL: u32 = shiftctl(TX_TIMER as u32, 1, PIN_OUTPUT, TX_DATA_LINE, 0, SMOD_TRANSMIT);
    pub const TX_SHIFTCFG: u32 = 0;
    pub const TX_TIMCTL: u32 = timctl(0, 0, 0, PIN_INPUT, TX_DCLK_LINE, 0, TIMOD_COUNTER16);
    pub const TX_TIMCFG: u32 = timcfg(TIMOUT_ZERO, TIMDEC_PIN_BOTH, 0, TIMDIS_NEVER, TIMENA_ALWAYS, 0, 0);
    pub const TX_TIMCMP: u32 = EDGES_PER_WORD_M1 << TIMCMP::CMP::offset;
}

const RING_WORDS: usize = 1024;

struct Ring {
    buf: [u32; RING_WORDS],
    head: usize, // next to pop (ISR)
    tail: usize, // next to push (phy)
    words: u32,
    underruns: u32,
}

impl Ring {
    const fn new() -> Self {
        Ring { buf: [0; RING_WORDS], head: 0, tail: 0, words: 0, underruns: 0 }
    }
    fn len(&self) -> usize {
        self.tail.wrapping_sub(self.head) % RING_WORDS
    }
    fn push(&mut self, w: u32) -> bool {
        // the pump runs at most TX_FILL_WORDS ahead of the air (the ring itself is bigger only
        // so the ISR's pops and the pump's pushes never meet)
        if self.len() >= TX_FILL_WORDS {
            return false;
        }
        self.buf[self.tail] = w;
        self.tail = (self.tail + 1) % RING_WORDS;
        true
    }
    fn pop(&mut self) -> Option<u32> {
        if self.head == self.tail {
            return None;
        }
        let w = self.buf[self.head];
        self.head = (self.head + 1) % RING_WORDS;
        Some(w)
    }
}

static RING: Mutex<RefCell<Ring>> = Mutex::new(RefCell::new(Ring::new()));
/// The shifter sends zeros until the ring first holds PRIME words: the rack produces exactly one
/// frame per block period, just in time, so without a head start every long step is an underrun
/// (a zero word spliced into the stream).  The pack's deframer finds the first sync word after
/// the zeros.
/// A tone source fills the ring on demand; a capture delivers a block every 333 us and the
/// pump waits for it, so the ring must hold more than a block's air time (2026-09-29:
/// 8 words underran ~20 times a minute with the codec input and the pack lost a sixth of
/// its blocks).
/// As I2S master the capture is on the air's clock and the SAI backlog keeps a block ready, so
/// the tone's small ring holds (2026-09-30).
const PRIME_WORDS: usize = if INPUT_TONE { 6 } else if sai_in::MASTER { TX_FILL_WORDS * 3 / 4 } else { 16 };
/// Words the port lets the pump run ahead of the air: `write` waits above this.  The ring
/// used to fill to its 1 022-word brim (the source is paced faster than the air and
/// back-pressure ruled), which was 32.8 ms of latency sitting in this buffer -- most of the
/// link's end-to-end delay (2026-09-28).  32 words = 3 blocks = 1 ms of slack against the
/// pump's step jitter (its longest step is ~350 us) ran a day without an underrun, 16 words
/// an evening; 8 words (0.26 ms) since 2026-09-28 night: the pump produces the next block
/// while the ring drains from ~18 words, so its ~80 us encode has ~0.5 ms of room; underruns
/// are counted in the port line.
/// As I2S master, 4 and 6 words underran (150 and 20-30 zero words per 40 s, 2026-10-01: the
/// pump's step varies more than that); `OSRF_RACK_TX_FILL=<words>`.  Sending a block a group
/// at a time (`OSRF_RACK_STREAM=1`) the pump writes small pieces as they are encoded and 4
/// words held with no underrun (capture to air 355 -> 224 us, 2026-10-02), so that is the
/// default, and 8 with `OSRF_RACK_STREAM=0`.
const TX_FILL_WORDS: usize = if INPUT_TONE {
    8
} else if sai_in::MASTER {
    match option_env!("OSRF_RACK_TX_FILL") {
        Some(v) => parse_u32(v.as_bytes()) as usize,
        None => match option_env!("OSRF_RACK_STREAM") {
            Some(v) if v.len() == 1 && v.as_bytes()[0] == b'0' => 8,
            _ => 4,
        },
    }
} else {
    24
};
/// A build-time number (`OSRF_RACK_*` knobs).
pub(crate) const fn parse_u32(b: &[u8]) -> u32 {
    let mut i = 0;
    let mut n = 0u32;
    while i < b.len() {
        assert!(b[i] >= b'0' && b[i] <= b'9', "an OSRF_RACK_* knob must be a plain number");
        n = n * 10 + (b[i] - b'0') as u32;
        i += 1;
    }
    n
}
static PRIMED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Where main got to (stats task reports it): 1 banner, 2 radio built, 3 port built, 4 configured,
/// 100 + round*10 + step inside the experiment.
static PROGRESS: AtomicU32 = AtomicU32::new(0);
fn at(p: u32) {
    PROGRESS.store(p, Ordering::Relaxed);
}
static RING_SPACE: AtomicWaker = AtomicWaker::new();

fn flexio1() -> ral::flexio::FLEXIO1 {
    // SAFETY: a pointer to FlexIO1's registers; the ISR is the only user after set-up.
    unsafe { ral::flexio::FLEXIO1::instance() }
}

#[imxrt_rt::interrupt]
fn FLEXIO1() {
    #[cfg(osrf_pack)]
    {
        flexio_rx::on_irq();
        return;
    }
    let f = flexio1();
    let err = ral::read_reg!(ral::flexio, f, SHIFTERR);
    if err != 0 {
        ral::write_reg!(ral::flexio, f, SHIFTERR, err);
    }
    if ral::read_reg!(ral::flexio, f, SHIFTSTAT) & (1 << TX_SHIFTER) != 0 {
        let w = critical_section::with(|cs| {
            let mut r = RING.borrow(cs).borrow_mut();
            r.words = r.words.wrapping_add(1);
            if !PRIMED.load(Ordering::Relaxed) {
                if r.len() >= PRIME_WORDS {
                    PRIMED.store(true, Ordering::Relaxed);
                } else {
                    return 0;
                }
            }
            match r.pop() {
                Some(w) => w,
                None => {
                    r.underruns = r.underruns.wrapping_add(1);
                    0
                }
            }
        });
        // Bit-swapped alias: bit 31 goes out first.  The write clears the flag; wait for it so the
        // level-sensitive interrupt is not re-entered on the stale flag.
        ral::write_reg!(ral::flexio, f, SHIFTBUFBIS[TX_SHIFTER], w);
        let mut spins = 0;
        while ral::read_reg!(ral::flexio, f, SHIFTSTAT) & (1 << TX_SHIFTER) != 0 {
            spins += 1;
            if spins > 256 {
                break;
            }
        }
        RING_SPACE.wake();
    }
}

/// The transmit side of a direct-mode bit port on FlexIO1.
struct FlexIoTx;

impl FlexIoTx {
    fn new(
        tx_data: &mut bsp::pins::t41::P2,
        tx_dclk: &mut bsp::pins::t41::P3,
        ccm: &mut ral::ccm::CCM,
        ccm_analog: &mut ral::ccm_analog::CCM_ANALOG,
    ) -> Self {
        // the data pad's drive and slew: `clk_pad` (OSRF_CLK_PAD)
        const OUT: iomuxc::Config = clk_pad::out(clk_pad::Load::RadioData);
        const IN: iomuxc::Config = iomuxc::Config::zero()
            .set_pull_keeper(Some(iomuxc::PullKeeper::Pulldown100k))
            .set_hysteresis(iomuxc::Hysteresis::Enabled);
        iomuxc::configure(tx_data, OUT);
        iomuxc::configure(tx_dclk, IN);
        fxio_pin::prepare::<1, _>(tx_data);
        fxio_pin::prepare::<1, _>(tx_dclk);
        {
            use hal::ccm::{clock_gate, flexio1_clk};
            hal::ccm::analog::pll3::restart(ccm_analog);
            clock_gate::flexio::<1>().set(ccm, clock_gate::OFF);
            flexio1_clk::set_selection(ccm, flexio1_clk::Selection::Pll3SwClk);
            flexio1_clk::set_predivider(ccm, FLEXIO_PRED);
            flexio1_clk::set_divider(ccm, FLEXIO_PODF);
            clock_gate::flexio::<1>().set(ccm, clock_gate::ON);
        }
        let f = flexio1();
        ral::write_reg!(ral::flexio, f, CTRL, SWRST: 1);
        ral::write_reg!(ral::flexio, f, CTRL, 0);
        ral::write_reg!(ral::flexio, f, CTRL, FLEXEN: 1);
        ral::write_reg!(ral::flexio, f, SHIFTCFG[TX_SHIFTER], regs::TX_SHIFTCFG);
        ral::write_reg!(ral::flexio, f, SHIFTCTL[TX_SHIFTER], regs::TX_SHIFTCTL);
        ral::write_reg!(ral::flexio, f, SHIFTBUFBIS[TX_SHIFTER], 0);   // word 0: idle zeros
        ral::write_reg!(ral::flexio, f, TIMCMP[TX_TIMER], regs::TX_TIMCMP);
        ral::write_reg!(ral::flexio, f, TIMCFG[TX_TIMER], regs::TX_TIMCFG);
        ral::write_reg!(ral::flexio, f, TIMCTL[TX_TIMER], regs::TX_TIMCTL);
        ral::write_reg!(ral::flexio, f, SHIFTERR, 0xF);
        ral::write_reg!(ral::flexio, f, SHIFTSIEN, 1 << TX_SHIFTER);
        // SAFETY: the handler above is the only consumer of FlexIO1's interrupt.
        unsafe { cortex_m::peripheral::NVIC::unmask(interrupt::FLEXIO1) };
        FlexIoTx
    }

    fn stats() -> (u32, u32, usize) {
        critical_section::with(|cs| {
            let r = RING.borrow(cs).borrow();
            (r.words, r.underruns, r.len())
        })
    }
}

/// Bench, capture to air per 5 s (µs; sums, count, least and most of the total): a taken
/// block's last sample from the SAI to the first word of its write starting out of the
/// port: its age at the take (FIFO + ring), take to write (route, encode, frame) and the
/// words already queued ahead of it.  The first word also carries the previous block's
/// tail bits, so this is the first bit to within a word (32 us).
static CTA_AGE_US: AtomicU32 = AtomicU32::new(0);
static CTA_PUMP_US: AtomicU32 = AtomicU32::new(0);
static CTA_QUEUE_US: AtomicU32 = AtomicU32::new(0);
static CTA_N: AtomicU32 = AtomicU32::new(0);
static CTA_MIN_US: AtomicU32 = AtomicU32::new(u32::MAX);
static CTA_MAX_US: AtomicU32 = AtomicU32::new(0);
/// Air time of one port word: 32 bits at two bits per symbol.
const WORD_NS: u32 = (32_000_000_000u64 / (2 * STREAM_CONFIG.setup.symbol_rate as u64)) as u32;

fn capture_to_air_mark() {
    use core::sync::atomic::Ordering::Relaxed;
    if !sai_in::TAKE_PENDING.swap(false, Ordering::Acquire) {
        return;
    }
    let now = cortex_m::peripheral::DWT::cycle_count();
    let level = critical_section::with(|cs| RING.borrow(cs).borrow().len()) as u32;
    let cyc_us = board::ARM_FREQUENCY / 1_000_000;
    let age = sai_in::TAKE_AGE_CYC.load(Relaxed) / cyc_us;
    let pump = now.wrapping_sub(sai_in::TAKE_CYC.load(Relaxed)) / cyc_us;
    let queue = level * WORD_NS / 1000;
    let total = age.saturating_add(pump).saturating_add(queue);
    if total > 100_000 {
        return; // start-up backlog or a stale take: not a block's latency
    }
    CTA_AGE_US.fetch_add(age, Relaxed);
    CTA_PUMP_US.fetch_add(pump, Relaxed);
    CTA_QUEUE_US.fetch_add(queue, Relaxed);
    CTA_N.fetch_add(1, Relaxed);
    CTA_MIN_US.fetch_min(total, Relaxed);
    CTA_MAX_US.fetch_max(total, Relaxed);
}

impl BitPort for FlexIoTx {
    type Error = core::convert::Infallible;
    async fn write(&mut self, words: &[u32]) -> Result<(), Self::Error> {
        // the pump is producing and the port draining: the watchdog's proof of life
        #[cfg(not(osrf_pack))]
        radio_off::feed();
        capture_to_air_mark();
        let mut i = 0;
        while i < words.len() {
            let pushed = critical_section::with(|cs| {
                let mut r = RING.borrow(cs).borrow_mut();
                let mut n = 0;
                while i + n < words.len() && r.push(words[i + n]) {
                    n += 1;
                }
                n
            });
            i += pushed;
            if i < words.len() {
                // ring full: sleep until the ISR frees a slot
                core::future::poll_fn(|cx| {
                    RING_SPACE.register(cx.waker());
                    let full = critical_section::with(|cs| RING.borrow(cs).borrow().len() >= TX_FILL_WORDS);
                    if full { core::task::Poll::Pending } else { core::task::Poll::Ready(()) }
                })
                .await;
            }
        }
        Ok(())
    }
    async fn read(&mut self, _words: &mut [u32]) -> Result<usize, Self::Error> {
        core::future::pending().await   // transmit-only port
    }
}

// --- the input: generated tones ---------------------------------------------------------------

/// Four generated tones as the rack's input channels, paced by the timer at the block rate:
/// 440 / 660 Hz on channels 0/1 (mix A under the default routes), 1000 / 1500 Hz on 2/3 (mix B),
/// about -12 dBFS.  Same as the Pico profile's.
struct ToneSource {
    phase: [u32; 4],
    next: Instant,
}

impl ToneSource {
    const STEP: [u32; 4] = [
        (440.0 / 48_000.0 * 4_294_967_296.0) as u32,
        (660.0 / 48_000.0 * 4_294_967_296.0) as u32,
        (1000.0 / 48_000.0 * 4_294_967_296.0) as u32,
        (1500.0 / 48_000.0 * 4_294_967_296.0) as u32,
    ];
    // Paced a little faster than the air (333.3 us per block) so the port's ring stays full and
    // its back-pressure sets the rate: a source slower than the air drains the ring and the
    // FlexIO port then sends zero words inside blocks (2026-09-25: 2978 blocks/s from a 336 us
    // CPU-bound step put a 32-bit hole in one block of eight and the pack never held its grid).
    const BLOCK: embassy_time::Duration = embassy_time::Duration::from_micros(320);
    const AMPLITUDE: i32 = 2_000_000;

    fn new() -> Self {
        ToneSource { phase: [0; 4], next: Instant::now() }
    }

    fn sine(phase: u32) -> i32 {
        const Q: [i32; 65] = {
            let mut t = [0i32; 65];
            let mut i = 0;
            while i < 65 {
                let x = i as f32 * core::f32::consts::PI / 128.0;
                let x2 = x * x;
                let sn = x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0))));
                t[i] = (sn * 32767.0) as i32;
                i += 1;
            }
            t
        };
        let idx = (phase >> 24) as usize;
        let (quad, k) = (idx / 64, idx % 64);
        let v = match quad {
            0 => Q[k],
            1 => Q[64 - k],
            2 => -Q[k],
            _ => -Q[64 - k],
        };
        v * (Self::AMPLITUDE / 32767)
    }
}

impl osrf_audio::input::ChannelSource for ToneSource {
    type Error = core::convert::Infallible;
    fn channels(&self) -> usize {
        4
    }
    async fn read_channels(&mut self, out: &mut [osrf_audio::input::ChannelBlock]) -> Result<(), Self::Error> {
        self.next += Self::BLOCK;
        Timer::at(self.next).await;
        for (ch, block) in out.iter_mut().enumerate().take(4) {
            for group in block.iter_mut() {
                for s in group.iter_mut() {
                    *s = Self::sine(self.phase[ch]);
                    self.phase[ch] = self.phase[ch].wrapping_add(Self::STEP[ch]);
                }
            }
        }
        Ok(())
    }
}

// --- tasks and main ---------------------------------------------------------------------------

/// The USB CDC logger's engine: poll, yield, repeat.
/// The USB logger lives in a static so the panic handler can drain it.
static LOG: critical_section::Mutex<core::cell::RefCell<Option<imxrt_log::Poller>>> =
    critical_section::Mutex::new(core::cell::RefCell::new(None));

// out of ITCM (OCRAM, cached; `build.rs` cold_code_to_ocram): the logger's poll is no audio or
// radio path, and the hq gig pack's code had outgrown ITCM by ~1 KB (2026-10-25)
#[inline(never)]
#[link_section = ".osrf_cold.poll_log"]
fn poll_log() {
    // out of the static for the poll and back after, so the poll runs with interrupts on: the
    // bit port's interrupt has a word (32 us) to answer in, and the USB backend needs no lock
    // of its own (polled from this one context; imxrt-log builds it without critical sections).
    // A panic in an interrupt during the poll finds it out and cannot drain it.
    let p = critical_section::with(|cs| LOG.borrow(cs).try_borrow_mut().ok().and_then(|mut p| p.take()));
    if let Some(mut p) = p {
        p.poll();
        critical_section::with(|cs| *LOG.borrow(cs).borrow_mut() = Some(p));
    }
}

/// The host opened the port at 134 baud (tools/teensy_reboot.py, as Teensyduino's soft reboot):
/// into the bootloader, so a new image needs no button press.  From the USB task, or from the
/// rack's USB watch while the executor is stuck.
fn bootloader_if_asked() {
    if imxrt_log::HOST_DATA_RATE.load(core::sync::atomic::Ordering::Relaxed) == 134 {
        // the bootloader neither drives the radio nor feeds the watchdog: the radio off
        // (2026-10-14: the Si4463 kept a carrier up through HalfKay) and the watchdog with it
        #[cfg(not(osrf_pack))]
        {
            radio_off::radio_off();
            radio_off::disarm();
        }
        // the pack's watchdog likewise (`pack::watchdog`)
        #[cfg(osrf_pack)]
        pack::watchdog::disarm();
        defmt::info!("host asked for the bootloader (134 baud): rebooting into it");
        for _ in 0..2000 {
            poll_log();
        }
        // SAFETY: the Teensy's bootloader chip catches this breakpoint and takes over
        unsafe { core::arch::asm!("bkpt #251") };
    }
}

/// Rounds of the USB task (the rack's USB watch looks for it standing still).
static USB_POLLS: AtomicU32 = AtomicU32::new(0);

#[embassy_executor::task]
async fn usb_poll(poller: imxrt_log::Poller) {
    critical_section::with(|cs| *LOG.borrow(cs).borrow_mut() = Some(poller));
    // the rack's control lines from the host (control_line.rs)
    #[cfg(not(osrf_pack))]
    let mut lines = osrf_control::line::LineBuf::new();
    loop {
        poll_log();
        #[cfg(not(osrf_pack))]
        control_line::service(&mut lines);
        bootloader_if_asked();
        USB_POLLS.fetch_add(1, Ordering::Relaxed);
        yield_now().await;
    }
}

/// The rack's USB watch: the logger is polled by a task on the one executor, so anything that
/// blocks the executor (2026-10-14: the boot stopped in a blocking I2C wait) leaves USB dead --
/// the port does not open and the 134-baud reboot is never seen.  The PIT's channel 0 ticks
/// every [`USB_WATCH_MS`] at the lowest interrupt priority; when the USB task has not run for
/// [`USB_WATCH_STALE`] ticks, the tick polls the logger itself and answers the 134-baud reboot.
/// While the task runs the tick only compares a counter.  The poller is never used from both:
/// whoever polls takes it out of `LOG` first (`poll_log`), the other finds it gone and skips.
/// The faults and the panic handler (interrupts off) are not covered: the watchdog resets those.
#[cfg(not(osrf_pack))]
const USB_WATCH_MS: u32 = 10;
#[cfg(not(osrf_pack))]
const USB_WATCH_STALE: u32 = 20;

#[cfg(not(osrf_pack))]
fn usb_watch_start() {
    use hal::ccm::clock_gate;
    // SAFETY: the PIT (no other user in these images: the board's `Pit` set it up and is
    // dropped) and its clock gate; the handler below only reads atomics and polls the logger
    unsafe {
        let mut ccm = ral::ccm::CCM::instance();
        clock_gate::pit().set(&mut ccm, clock_gate::ON);
        let pit = ral::pit::PIT::instance();
        ral::modify_reg!(ral::pit, pit, MCR, MDIS: 0);
        let t = &pit.TIMER[0];
        ral::write_reg!(ral::pit::timer, t, TCTRL, 0);
        ral::write_reg!(ral::pit::timer, t, LDVAL, PERCLK_HZ / 1000 * USB_WATCH_MS - 1);
        ral::write_reg!(ral::pit::timer, t, TFLG, TIF: 1);
        ral::write_reg!(ral::pit::timer, t, TCTRL, TIE: 1, TEN: 1);
        let mut cp = cortex_m::Peripherals::steal();
        cp.NVIC.set_priority(interrupt::PIT, 0xF0);
        cortex_m::peripheral::NVIC::unmask(interrupt::PIT);
    }
}

/// The USB task's round count at the last tick, and the ticks it has stood still (the PIT
/// handler's own).
#[cfg(not(osrf_pack))]
static USB_WATCH_LAST: AtomicU32 = AtomicU32::new(0);
#[cfg(not(osrf_pack))]
static USB_WATCH_STILL: AtomicU32 = AtomicU32::new(0);

#[cfg(not(osrf_pack))]
#[imxrt_rt::interrupt]
fn PIT() {
    // SAFETY: channel 0's flag, write 1 to clear
    let pit = unsafe { ral::pit::PIT::instance() };
    ral::write_reg!(ral::pit::timer, &pit.TIMER[0], TFLG, TIF: 1);
    let n = USB_POLLS.load(Ordering::Relaxed);
    if n != USB_WATCH_LAST.swap(n, Ordering::Relaxed) {
        USB_WATCH_STILL.store(0, Ordering::Relaxed);
        return;
    }
    let still = USB_WATCH_STILL.load(Ordering::Relaxed).saturating_add(1);
    USB_WATCH_STILL.store(still, Ordering::Relaxed);
    if still >= USB_WATCH_STALE {
        poll_log();
        bootloader_if_asked();
    }
}

/// Log the panic over USB and keep polling so it reaches the host.  A pack then resets at once
/// (after `pack::watchdog::PANIC_DRAIN_MS`; its watchdog backs that up): it comes back on its
/// own.  A rack polls ~3 s, then blinks SOS on the LED forever the way teensy4-panic does
/// (which cannot be linked beside this handler); its radio goes off first, and the watchdog
/// resets the chip ~1 s into the blinking (3 s in the boot phase).
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    cortex_m::interrupt::disable();
    #[cfg(not(osrf_pack))]
    {
        let sdn = radio_off::radio_off();
        defmt::error!("radio off: SDN pad reads {} (1 = high = shutdown)", sdn as u8);
    }
    defmt::error!("PANIC: {}", defmt::Display2Format(info));
    // SAFETY: the panic path owns the machine
    let mut cp = unsafe { cortex_m::Peripherals::steal() };
    cp.DCB.enable_trace();
    cp.DWT.enable_cycle_counter();
    let start = cortex_m::peripheral::DWT::cycle_count();
    // The DWT wraps every 7.16 s at 600 MHz; 3 s fits.
    #[cfg(not(osrf_pack))]
    let drain = 3 * board::ARM_FREQUENCY;
    #[cfg(osrf_pack)]
    let drain = pack::watchdog::PANIC_DRAIN_MS * (board::ARM_FREQUENCY / 1000);
    while cortex_m::peripheral::DWT::cycle_count().wrapping_sub(start) < drain {
        poll_log();
        // the drain gets out; the watchdog (when the stream had armed it) resets the chip after
        #[cfg(not(osrf_pack))]
        radio_off::refresh();
        #[cfg(osrf_pack)]
        pack::watchdog::refresh();
    }
    // a pack: back up now
    #[cfg(osrf_pack)]
    pack::watchdog::reset_now();
    #[cfg(not(osrf_pack))]
    sos_forever()
}

/// The panic's SOS on the LED, forever (the rack's: its watchdog resets it).
#[cfg(not(osrf_pack))]
fn sos_forever() -> ! {
    // GPIO2 bit 3 is the LED (GPIO_B0_03)
    let gpio2 = unsafe { ral::gpio::GPIO2::instance() };
    ral::modify_reg!(ral::gpio, gpio2, GDIR, |g| g | (1 << 3));
    let unit = board::ARM_FREQUENCY / 8; // ~125 ms
    let blink = |on: u32| {
        ral::write_reg!(ral::gpio, gpio2, DR_SET, 1 << 3);
        cortex_m::asm::delay(on);
        ral::write_reg!(ral::gpio, gpio2, DR_CLEAR, 1 << 3);
        cortex_m::asm::delay(unit);
    };
    loop {
        for _ in 0..3 {
            blink(unit);
        }
        cortex_m::asm::delay(2 * unit);
        for _ in 0..3 {
            blink(3 * unit);
        }
        cortex_m::asm::delay(2 * unit);
        for _ in 0..3 {
            blink(unit);
        }
        cortex_m::asm::delay(6 * unit);
    }
}

/// Bit-port statistics every 5 s.
#[embassy_executor::task]
async fn port_stats() {
    let mut last = 0u32;
    loop {
        Timer::after_secs(5).await;
        let (words, underruns, level) = FlexIoTx::stats();
        if !INPUT_TONE {
            use core::sync::atomic::Ordering::Relaxed;
            defmt::info!(
                "sai: clock {} ppm, backlog low point {} words; {} raw steps (last ch<<8|index {=u32:#x}, d2 {}); {} reader restarts (42 ms cuts); {} interrupts, {} words, {} overruns, {} blocks read ({} waited, {} ready), backlog {} words; last words {=u32:#010x} {=u32:#010x} {=u32:#010x} {=u32:#010x}",
                sai_in::RATE_PPM.load(Relaxed), RACK_TRIM_LAST_MIN.load(Relaxed), sai_in::STEPS.load(Relaxed), sai_in::STEP_LAST[0].load(Relaxed), sai_in::STEP_LAST[1].load(Relaxed), sai_in::RESTARTS.load(Relaxed), sai_in::IRQS.swap(0, Relaxed), sai_in::WORDS.swap(0, Relaxed), sai_in::OVERRUNS.load(Relaxed), sai_in::BLOCKS.swap(0, Relaxed), sai_in::WAITED.swap(0, Relaxed), sai_in::READY.swap(0, Relaxed), sai_in::backlog_words(),
                sai_in::LAST_WORDS[0].load(Relaxed), sai_in::LAST_WORDS[1].load(Relaxed), sai_in::LAST_WORDS[2].load(Relaxed), sai_in::LAST_WORDS[3].load(Relaxed)
            );
            let n = CTA_N.swap(0, Relaxed).max(1);
            let (age, pump, queue) = (CTA_AGE_US.swap(0, Relaxed) / n, CTA_PUMP_US.swap(0, Relaxed) / n, CTA_QUEUE_US.swap(0, Relaxed) / n);
            defmt::info!(
                "capture to air per 5 s: a block's last sample to its first word on air mean {} us (least {}, most {}) over {} blocks = age at take {} (SAI FIFO + ring) + take to write {} (route, encode, frame) + port queue {}",
                age + pump + queue, CTA_MIN_US.swap(u32::MAX, Relaxed), CTA_MAX_US.swap(0, Relaxed), n, age, pump, queue
            );
        }
        defmt::info!(
            "port: {} words ({} b/s), {} underruns, ring {} words; main at {}",
            words,
            words.wrapping_sub(last) * 32 / 5,
            underruns,
            level,
            PROGRESS.load(Ordering::Relaxed)
        );
        last = words;
    }
}

static RACK_LINK: osrf_app_audio_link::RackLink = osrf_app_audio_link::RackLink::new();

/// What PJRC's Teensy core does at the top of `usb_init` (cores/teensy4/usb.c) and the bsp does
/// not, so the device attaches after a warm boot from the bootloader (HalfKay) as it does after
/// a power-up: the USB PHY's 3.0 V regulator is set and enabled (PMU_REG_3P0 written with the
/// core's value: OUTPUT_TRG 0x0F, BO_OFFSET 6, ENABLE_LINREG), and when any of the PHY's
/// power-down bits is set (USBPHY1_PWD TXPWDFS, TXPWDIBIAS, TXPWDV2I, RXPWDENV, RXPWD1PT1,
/// RXPWDDIFF, RXPWDRX) or the controller has a mode chosen (USB1_USBMODE CM != 0), the PHY is
/// held in soft reset (USBPHY1_CTRL SFTRST) across a controller reset (USB1_USBCMD RST, which
/// clears itself), the controller's pending interrupt is cleared, and 25 ms pass before the
/// driver attaches.  Register fields per the i.MX RT1060 reference manual (PMU, USBPHY and USB
/// chapters).  Called before the USB logger starts; the bsp has the USB clock gate on by then.
fn usb_from_clean_slate() {
    // SAFETY: the PMU's 3.0 V regulator and the USB1 controller and PHY, before the USB driver
    // takes them (nothing else touches them)
    let (pmu, usb1, phy1) =
        unsafe { (ral::pmu::PMU::instance(), ral::usb::USB1::instance(), ral::usbphy::USBPHY1::instance()) };
    ral::write_reg!(ral::pmu, pmu, REG_3P0, OUTPUT_TRG: 0x0F, BO_OFFSET: 6, ENABLE_LINREG: 1);
    use ral::usbphy::PWD;
    const PWD_MASK: u32 = PWD::RXPWDRX::mask
        | PWD::RXPWDDIFF::mask
        | PWD::RXPWD1PT1::mask
        | PWD::RXPWDENV::mask
        | PWD::TXPWDV2I::mask
        | PWD::TXPWDIBIAS::mask
        | PWD::TXPWDFS::mask;
    let pwd = ral::read_reg!(ral::usbphy, phy1, PWD);
    let mode = ral::read_reg!(ral::usb, usb1, USBMODE, CM);
    if pwd & PWD_MASK != 0 || mode != 0 {
        ral::write_reg!(ral::usbphy, phy1, CTRL_SET, SFTRST: 1);
        ral::modify_reg!(ral::usb, usb1, USBCMD, RST: 1);
        while ral::read_reg!(ral::usb, usb1, USBCMD, RST == 1) {}
        cortex_m::peripheral::NVIC::unpend(interrupt::USB_OTG1);
        ral::write_reg!(ral::usbphy, phy1, CTRL_CLR, SFTRST: 1);
        // at least 25 ms (`delay` takes at least the cycles asked for); no timer runs yet
        cortex_m::asm::delay(board::ARM_FREQUENCY / 40);
    }
}

#[embassy_executor::main(entry = "imxrt_rt::entry")]
async fn main(spawner: Spawner) {
    let board::Resources {
        mut pins,
        mut gpio1,
        mut gpio2,
        #[cfg(osrf_pack)]
        mut gpio3,
        #[cfg(osrf_pack)]
        mut gpio4,
        gpt1,
        #[cfg(osrf_pack)]
        lpspi3,
        lpspi4,
        lpi2c1,
        #[cfg(any(osrf_pack, feature = "panel-bench", feature = "panel-update", feature = "pico-panel"))]
        lpi2c3,
        #[cfg(osrf_volume_pot)]
        adc1,
        usb,
        mut ccm,
        mut ccm_analog,
        ..
    } = board::t41(board::instances());
    // a reset in the middle of a transmission can leave SDN low (the pad's keeper, on a pad this
    // has not set up yet): the radio off before the 2 s USB wait below, and the pad's pull-up on
    // from here
    #[cfg(not(osrf_pack))]
    radio_off::radio_off();
    // the boot-phase watchdog (radio_off.rs): a boot that stops resets instead of sitting there
    // with USB dead; `boot_step` refreshes it between the steps below
    #[cfg(not(osrf_pack))]
    radio_off::boot_arm();
    // Caches on: the bsp runtime puts .rodata (every codec table) and .uninit (the rack's
    // codec set) in OCRAM, which the M7 reaches uncached over AXI -- the codec ran 3.6x its
    // benchmarked cycles (123 us per stereo block instead of ~35) until this.  Nothing here
    // DMAs into OCRAM: the USB logger's endpoint memory is in DTCM, the rack's transmit bit
    // port is interrupt-fed, and the pack's receive ports are eDMA-fed into rings that must stay
    // in DTCM, which the M7 does not cache (`flexio_rx` checks where they are at its start).
    {
        let mut cp = unsafe { cortex_m::Peripherals::steal() };
        cp.SCB.enable_icache();
        cp.SCB.enable_dcache(&mut cp.CPUID);
    }
    usb_from_clean_slate();
    let poller = imxrt_log::defmt::usbd(usb, imxrt_log::Interrupts::Disabled)
        .ok()
        .expect("USB logger initialised once");
    perclk_from_oscillator(&mut ccm);
    GptDriver::init(gpt1);
    #[cfg(all(not(osrf_pack),not(any(feature="panel-update",feature="panel-bench",feature="adc-cold-probe",feature="adc-bus-probe",feature="adc-release-probe",feature="m7-bench"))))]
    {
        // Only the live device runtime owns settings/migration. Maintenance and
        // read-only diagnostics leave the settings region untouched.
        rack_names::boot().await;
        spawner.spawn(rack_names::task().unwrap());
    }
    // the rack takes control API lines on its log port (control_line.rs); set before the poll
    // task runs, so no host byte is dropped as upstream drops them
    #[cfg(not(osrf_pack))]
    imxrt_log::set_host_rx(control_line::on_host_bytes);
    spawner.spawn(usb_poll(poller).unwrap());
    #[cfg(not(osrf_pack))]
    usb_watch_start();
    #[cfg(feature = "adc-cold-probe")]
    {
        // Diverge before any ADC controller setup, bus recovery, SAI clocks, panel bus,
        // or radio configuration. USB logging/reboot and the boot watchdog remain live.
        adc_cold_probe::run(lpi2c1, pins.p19, pins.p18).await;
    }
    // the time for the host to open the port (`USB_WAIT_MS`), in steps of at most 1 s with a
    // boot step after each (the boot-phase watchdog's longest normal gap; radio_off.rs,
    // `BOOT_TIMEOUT_MS`)
    let mut wait_ms = USB_WAIT_MS;
    while wait_ms > 0 {
        let ms = wait_ms.min(1000);
        Timer::after_millis(ms as u64).await;
        boot_step();
        wait_ms -= ms;
    }
    #[cfg(not(osrf_pack))]
    if option_env!("OSRF_SETTINGS_AUDIT")==Some("1") {rack_names::audit().await;}
    #[cfg(all(feature = "panel-update", not(osrf_pack)))]
    {
        // Explicit maintenance image; no ADC/radio/audio initialization below this point.
        // Retain the boot watchdog; the maintenance transport feeds it between bounded steps.
        panel_update::run(lpi2c3,pins.p16,pins.p17).await;
    }
    #[cfg(all(feature = "panel-bench", not(osrf_pack)))]
    {
        // This diverges before any ADC, radio configuration or audio task starts.
        radio_off::disarm();
        panel_bench::run(lpi2c3, pins.p16, pins.p17).await;
    }
    #[cfg(osrf_pack)]
    {
        defmt::info!(
            "OpenStageRF audio pack -- Teensy 4 (i.MX RT1062), Si4463 direct mode on FlexIO1, {} MHz, mix {} of {}",
            FREQUENCY_HZ / 1_000_000,
            LINK.mix,
            LINK.layout.len()
        );
        clk_pad::log();
        clock_plan_check();
        // the profile's pin map (`pinmap`, default `breadboard`): src/pinmap.rs
        let p = pinmap::take(pins);
        let (lpspi, lpi2c) = pinmap::buses(lpspi3, lpspi4, lpi2c1, lpi2c3);
        let gpio = [&mut gpio1, &mut gpio2, &mut gpio3, &mut gpio4];
        // ADC1 for the volume pot (`volume_pot = true`), nothing otherwise
        #[cfg(osrf_volume_pot)]
        let pot_adc = adc1;
        #[cfg(not(osrf_volume_pot))]
        let pot_adc = ();
        pack::run(spawner, p, gpio, lpspi, lpi2c, &mut ccm, &mut ccm_analog, pot_adc).await
    }
    #[cfg(all(feature = "pico-panel", not(osrf_pack)))]
    spawner.spawn(panel_host::task(lpi2c3, pins.p16, pins.p17).unwrap());
    defmt::info!(
        "OpenStageRF audio rack -- Teensy 4.1, Si4463 direct mode on FlexIO1, {} MHz, {} mixes, input tone = {}",
        FREQUENCY_HZ / 1_000_000,
        LINK.layout.len(),
        INPUT_TONE
    );
    clk_pad::log();
    clock_plan_check();
    #[cfg(not(osrf_pack))]
    {
        radio_off::log_state();
        defmt::info!(
            "radio off at boot: SDN pad read {} (1 = high = shutdown); it stays off until it is configured, the last step before the stream",
            radio_off::sdn_read_high() as u8
        );
    }
    // feature m7-bench: the M7 capacity bench instead of the rack (src/m7_bench.rs)
    #[cfg(feature = "m7-bench")]
    {
        // the bench's length is not known: no boot-phase watchdog across it (as OSRF_CHECK_BENCH)
        #[cfg(not(osrf_pack))]
        radio_off::disarm();
        m7_bench::run(&mut pins, &mut ccm, &mut ccm_analog).await;
    }
    // OSRF_CHECK_BENCH=1 at build: this core's cost of the pack's block check and pairing (bench)
    if matches!(option_env!("OSRF_CHECK_BENCH"), Some("1")) {
        // the benches' lengths are not known: no boot-phase watchdog across them
        #[cfg(not(osrf_pack))]
        radio_off::disarm();
        Timer::after_secs(2).await;
        {
            let mut cp = unsafe { cortex_m::Peripherals::steal() };
            cp.DCB.enable_trace();
            cp.DWT.enable_cycle_counter();
        }
        for kind in [osrf_crypto::stream::StreamKind::ChaCha20Poly1305, osrf_crypto::stream::StreamKind::Aes128] {
            for mode in 0..4 {
                // SAFETY: the rack has not started; nothing else holds its codec storage yet
                let _ = osrf_app_audio_link::check_bench(kind, mode, unsafe { &mut *core::ptr::addr_of_mut!(RACK_CODECS) }).await;
                Timer::after_millis(300).await; // the USB logger is polled only between them
            }
        }
        #[cfg(not(osrf_pack))]
        {
            radio_off::boot_arm();
            radio_off::log_state();
        }
    }
    at(1);
    // the radio's SPI, CS, SDN, nIRQ (as si4463_tx)
    hal::iomuxc::lpspi::prepare(&mut pins.p13);
    hal::iomuxc::lpspi::prepare(&mut pins.p11);
    hal::iomuxc::lpspi::prepare(&mut pins.p12);
    let mut spi = hal::lpspi::Lpspi::without_pins(lpspi4);
    spi.disabled(|spi| spi.set_clock_hz(board::LPSPI_FREQUENCY, SPI_HZ));
    let cs = gpio2.output(pins.p10).ok().expect("p10 is a GPIO2 pin");
    cs.set();
    let sdn = gpio2.output(pins.p9).ok().expect("p9 is a GPIO2 pin");
    sdn.set();
    let nirq = PollIrq(gpio2.input(pins.p6).ok().expect("p6 is a GPIO2 pin"));
    let dev = embedded_hal_bus::spi::ExclusiveDevice::new(BlockingAsyncSpi(spi), cs, embassy_time::Delay)
        .ok()
        .expect("CS idle high");
    let mut radio = osrf_radio_si446x::Si446x::new(dev, sdn, nirq, embassy_time::Delay, SI4463_XO_HZ);

    at(2);
    // the bit port, then the stream phy on top
    let port = FlexIoTx::new(&mut pins.p2, &mut pins.p3, &mut ccm, &mut ccm_analog);
    spawner.spawn(port_stats().unwrap());
    at(3);
    let mut stream_config=STREAM_CONFIG;
    #[cfg(not(osrf_pack))]
    {stream_config.setup.frequency_hz=rack_names::boot_frequency(STREAM_CONFIG.setup.frequency_hz/1000)*1000;}
    let mut phy = Si446xStreamPhy::new(&mut radio, port, stream_config);
    if FADE.is_some() {
        phy = phy.with_tx_power_hook(|r, level| r.set_tx_power_blocking(level).is_ok());
    }
    // The radio stays in shutdown (SDN high, set just above; the driver only takes it low in
    // `configure`'s reset) until this, the last step before the stream: 2026-10-14 a boot that
    // stopped in the studio ADC's bring-up, after the radio was configured, left it configured
    // with nothing driving it.  The bench paths that need no audio input (tone, PN9) configure
    // it right away; the rest after the input's bring-up, below.
    macro_rules! radio_up {
        () => {{
            // retry until it works, repeating the error every 2 s (a one-shot line at boot is
            // lost before the host opens the port); a part-info read alongside says whether SPI
            // itself still answers
            loop {
                match phy.configure(&stream_config).await {
                    Ok(()) => break,
                    Err(e) => {
                        let pi = phy.radio().part_info().await.map(|p| p.part);
                        defmt::error!("radio configure failed: {} (part_info now: {})", defmt::Debug2Format(&e), defmt::Debug2Format(&pi));
                        boot_step();
                        Timer::after_secs(2).await;
                        boot_step();
                    }
                }
            }
            at(4);
            if let Some(level) = TX_POWER_LEVEL {
                match phy.radio().set_tx_power(level).await {
                    Ok(()) => defmt::info!("radio: PA_PWR_LVL {=u8:#04x} (config tx_power_level; the setup's is {=u8:#04x})", level, STREAM_CONFIG.setup.tx_power_level),
                    Err(e) => defmt::error!("radio: PA_PWR_LVL write failed: {}", defmt::Debug2Format(&e)),
                }
            }
            defmt::info!("radio configured: {} Hz, direct mode; rack encoder starting", stream_config.setup.frequency_hz);
            #[cfg(feature = "pico-panel")]
            RACK_LINK.channel_khz.store(stream_config.setup.frequency_hz / 1000, Ordering::Relaxed);
            // from here the bit port's writes feed the watchdog, on its 1 s
            #[cfg(not(osrf_pack))]
            radio_off::run_phase();
            // OSRF_RACK_SAFETY_TEST=<what> at build: stop the firmware on purpose later (bench,
            // radio_off.rs; `bootstall` stops the boot instead, below)
            #[cfg(not(osrf_pack))]
            if let Some(what) = radio_off::SAFETY_TEST {
                if what != "bootstall" {
                    spawner.spawn(radio_off::safety_test(what, radio_off::SAFETY_TEST_S).unwrap());
                }
            }
            if let Some((hi, lo, ms)) = FADE {
                defmt::info!("rack: fade emulator, PA_PWR_LVL {} / {} every {} ms", hi, lo, ms);
                spawner.spawn(fade_task(hi, lo, ms).unwrap());
            }
        }};
    }
    // bring-up: OSRF_RACK_STAGE=pn9 makes the chip transmit its own PN9 sequence (no data from the
    // port) so the receiver's bits can be checked against the known recurrence
    const STAGE: &str = match option_env!("OSRF_RACK_STAGE") { Some(s) => s, None => "full" };
    if INPUT_TONE || STAGE == "pn9" {
        radio_up!();
    }
    // OSRF_RACK_STEPS=1 at build: the step detector on the captured audio (bench)
    osrf_audio_runtime::STEP_PROBE_ON.store(matches!(option_env!("OSRF_RACK_STEPS"), Some("1")), core::sync::atomic::Ordering::Relaxed);
    // each audio block to the radio a group at a time as its frames come in (D49 S3), the
    // default; OSRF_RACK_STREAM=0 at build sends a block once all 16 frames are in
    if !matches!(option_env!("OSRF_RACK_STREAM"), Some("0")) {
        osrf_app_audio_link::RACK_STREAM.store(true, core::sync::atomic::Ordering::Relaxed);
        defmt::info!("rack: blocks streamed a group at a time");
    }
    if STAGE == "pn9" {
        // no bit-port writes here to feed the watchdog: off for this bench path
        #[cfg(not(osrf_pack))]
        {
            radio_off::disarm();
            defmt::warn!("OSRF_RACK_STAGE=pn9: watchdog off");
        }
        use osrf_radio_si446x::{ModSource, ModType, State};
        let radio = phy.radio();
        let _ = radio.change_state(State::Ready).await;
        const TABLE: &str = match option_env!("OSRF_PN9_TABLE") { Some(t) => t, None => "h25" };
        if TABLE == "h33" {
            let a = radio.apply(&osrf_radio_si446x::Setup::DUAL_470_H33).await.map(|p| p.part);
            defmt::info!("PN9 table: DUAL_470_H33 (h = 0.33): {}", defmt::Debug2Format(&a));
        }
        const MOD: &str = match option_env!("OSRF_PN9_MOD") { Some(m) => m, None => "gfsk4" };
        let mt = if MOD == "gfsk2" { ModType::Gfsk2 } else { ModType::Gfsk4 };
        defmt::info!("PN9 modulation: {}", MOD);
        let r = radio.set_modulation(mt, ModSource::Pn9).await;
        let t = radio.start_direct_tx().await;
        defmt::info!("PN9 source: set_modulation {} start_tx {}", defmt::Debug2Format(&r), defmt::Debug2Format(&t));
        // OSRF_PN9_RAMP=cycle: re-start the PN9 carrier every 10 s with another MODEM_TX_RAMP_DELAY
        // (the driver now writes 0x01 for the packet handler's sake; the continuous carrier came
        // out ~60 dB weak on the first try with it) -- the receiver's per-second RSSI max says
        // which values give full power
        const RAMP: &str = match option_env!("OSRF_PN9_RAMP") { Some(r) => r, None => "fixed" };
        if RAMP == "cycle" {
            loop {
                for v in [0x05u8, 0x01, 0x02, 0x03, 0x04, 0x08, 0x10] {
                    let a = radio.change_state(State::Ready).await;
                    let b = radio.set_property(0x2018, &[v]).await;
                    let c = radio.start_direct_tx().await;
                    let st = radio.device_state().await.map(|(s, _)| s);
                    defmt::info!("RAMP {=u8:#04x}: ready {} set {} start {} state {}", v, defmt::Debug2Format(&a), defmt::Debug2Format(&b), defmt::Debug2Format(&c), defmt::Debug2Format(&st));
                    Timer::after_secs(10).await;
                }
            }
        }
        loop {
            Timer::after_secs(5).await;
            let st = radio.device_state().await.map(|(s, _)| s);
            defmt::info!("PN9 transmitting: state {}", defmt::Debug2Format(&st));
        }
    }
    #[cfg_attr(feature = "hq", link_section = ".uninit.osrf_rack_codecs")]
    static mut RACK_CODECS: osrf_app_audio_link::RackCodecs = osrf_app_audio_link::RACK_CODECS_UNINIT;
    // SAFETY: main runs once; the storage is handed out exactly once
    let codecs = unsafe { &mut *core::ptr::addr_of_mut!(RACK_CODECS) };
    if INPUT_TONE {
        let mut feed = Router::new(ToneSource::new(), ROUTES);
        return osrf_app_audio_link::run_rack_with(&mut phy, &mut feed, &LINK, &KEYS, INPUT_SLOTS, &RACK_LINK, None::<&mut CoreEncoder>, codecs).await;
    }
    // the Audio Shield: SAI1 in, MCLK out, the codec over LPI2C1 (see `sai_in`).  A log
    // line and a yield between the steps: a step that hangs then names itself.
    defmt::info!("sai: pins");
    Timer::after_millis(10).await;
    // OSRF_RACK_NOCODEC=1 at build: the I2S input is an external master (a USB-audio bridge
    // on 21/20/8), no SGTL5000 on the bus: skip the codec entirely
    // (the rack as I2S master drives an external slave input on the bench; no codec either,
    // unless the input is the PCM1863, which has its own bring-up below)
    let no_codec = !INPUT_PCM1863 && (matches!(option_env!("OSRF_RACK_NOCODEC"), Some("1")) || sai_in::MASTER);
    if no_codec {
        // bench: are the external master's clocks and data arriving?  The pins as GPIO inputs
        // for 20 ms (the way the radio's nIRQ is read), then handed to the SAI as usual
        // SAFETY: duplicate handles to pads the SAI takes over right after this block
        let (p21, p20, p8) = unsafe { (bsp::pins::t41::P21::new(), bsp::pins::t41::P20::new(), bsp::pins::t41::P8::new()) };
        let b = gpio1.input(p21).ok().expect("p21 is a GPIO1 pin");
        let l = gpio1.input(p20).ok().expect("p20 is a GPIO1 pin");
        let d = gpio2.input(p8).ok().expect("p8 is a GPIO2 pin");
        let (mut eb, mut el, mut ed) = (0u32, 0u32, 0u32);
        let (mut pb, mut pl, mut pd) = (b.is_set(), l.is_set(), d.is_set());
        let end = Instant::now() + embassy_time::Duration::from_millis(20);
        while Instant::now() < end {
            let (nb, nl, nd) = (b.is_set(), l.is_set(), d.is_set());
            eb += (nb != pb) as u32;
            el += (nl != pl) as u32;
            ed += (nd != pd) as u32;
            pb = nb;
            pl = nl;
            pd = nd;
        }
        defmt::info!("sai pins as GPIO inputs for 20 ms: edges BCLK(21) {} LRCLK(20) {} data(8) {}; levels {} {} {} (a 3.072 MHz BCLK shows thousands, LRCLK ~1920)", eb, el, ed, pb, pl, pd);
        drop((b, l, d)); // the SAI's prepare below takes the pads back
    }
    let mut sai = sai_in::SaiIn::new(&mut pins.p23, &mut pins.p21, &mut pins.p20, &mut pins.p8);
    defmt::info!("sai: clocks (PLL4, SAI1 root, MCLK out)");
    Timer::after_millis(10).await;
    sai.clocks(&mut ccm, &mut ccm_analog);
    boot_step();
    // The stream's audio rate: the period clock (the radio's symbol rate over the block's
    // bits) less the control and packet-handler header periods, which carry no audio.  The
    // dual carrier's rate makes this 48 kHz to within a ppm (`osrf_stream::DUAL_994K`).  As I2S master the rack
    // runs its audio clock there, steered to the radio by `rack_trim_task`.
    let stream_ppm = {
        let drops = STREAM_CONFIG.shape.caps.drops;
        const SPAN: u32 = 30_000;
        let ctl = if LINK.in_band_control {
            osrf_audio::control::Control::in_band(STREAM_CONFIG.shape.format.payload_bytes as usize)
        } else {
            osrf_audio::control::Control::new(STREAM_CONFIG.shape.format.payload_bytes as usize)
        };
        let audio = SPAN - ctl.count_up_to(SPAN) - drops.count_up_to(SPAN);
        // the period rate is the radio's: symbols a second × bits a symbol / bits a block
        let bits_per_symbol = match STREAM_CONFIG.setup.mod_type {
            osrf_radio_si446x::ModType::Gfsk4 => 2.0,
            _ => 1.0,
        };
        let periods_per_s = STREAM_CONFIG.setup.symbol_rate as f64 * bits_per_symbol / STREAM_CONFIG.shape.format.block_bits() as f64;
        let fs = periods_per_s * audio as f64 / SPAN as f64 * (osrf_audio::GROUPS_PER_BLOCK * osrf_codec::GROUP) as f64;
        ((fs / 48_000.0 - 1.0) * 1e6) as i32
    };
    if sai_in::MASTER {
        sai_in::set_rate_ppm(stream_ppm);
        defmt::info!("OSRF_RACK_I2S_MASTER: SAI1 drives 21 BCLK / 20 LRCLK at the stream rate, {} ppm; input on 8 follows", stream_ppm);
    }
    defmt::info!("sai: receiver");
    Timer::after_millis(10).await;
    sai.start();
    boot_step();
    // OSRF_RACK_SAFETY_TEST=bootstall: the boot stops here, where 2026-10-14's did (bench)
    #[cfg(not(osrf_pack))]
    radio_off::boot_stall().await;
    #[cfg(all(osrf_input_pcm1863, not(feature = "adc-i2c4")))]
    studio_adc::bring_up(spawner, lpi2c1, pins.p19, pins.p18).await;
    #[cfg(all(osrf_input_pcm1863, feature = "adc-i2c4"))]
    {
        // The BSP exposes only LPI2C1/3 and leaves LPI2C4's gate off. Its shared
        // 8MHz root is already configured: enable only this gate, without changing
        // the root used by the live panel on LPI2C3.
        hal::ccm::clock_gate::lpi2c::<4>().set(&mut ccm, hal::ccm::clock_gate::ON);
        // SAFETY: the BSP drops this instance; this is its sole owner in this image.
        let lpi2c4 = unsafe { ral::lpi2c::LPI2C4::instance() };
        // Do not configure or recover the original, possibly damaged pads.
        let _ = (lpi2c1, pins.p19, pins.p18);
        studio_adc::bring_up(spawner, lpi2c4, pins.p24, pins.p25).await;
    }
    #[cfg(not(osrf_input_pcm1863))]
    if no_codec {
        defmt::info!("OSRF_RACK_NOCODEC: external I2S master on 21 BCLK / 20 LRCLK / 8 data; no codec");
        let _ = (lpi2c1, pins.p19, pins.p18);
    } else {
        defmt::info!("i2c: LPI2C1 on 19/18");
        Timer::after_millis(10).await;
        // the bus freed first, then the controller with a deadline on every transaction
        // (`i2c_guard`)
        let i2c = i2c_guard::lpi2c1(lpi2c1, pins.p19, pins.p18, board::Lpi2cClockSpeed::KHz100);
        {
            // bench: the SCL/SDA pad levels as the pads see them (SION puts the pad input on the
            // GPIO1 status register even while the pad is muxed to LPI2C: AD_B1_00 = SCL =
            // GPIO1[16], AD_B1_01 = SDA = GPIO1[17]) and the controller's status
            // SAFETY: IOMUXC and GPIO1 register reads/one-bit writes
            let iomuxc = unsafe { ral::iomuxc::IOMUXC::instance() };
            ral::modify_reg!(ral::iomuxc, iomuxc, SW_MUX_CTL_PAD_GPIO_AD_B1_00, SION: 1);
            ral::modify_reg!(ral::iomuxc, iomuxc, SW_MUX_CTL_PAD_GPIO_AD_B1_01, SION: 1);
            let gpio1 = unsafe { ral::gpio::GPIO1::instance() };
            let psr = ral::read_reg!(ral::gpio, gpio1, PSR);
            defmt::info!("i2c pads: SCL {} SDA {} (1 = high); controller status {}", (psr >> 16) & 1, (psr >> 17) & 1, defmt::Debug2Format(&i2c.controller_status()));
        }
        defmt::info!("codec: init");
        Timer::after_millis(10).await;
        let mut codec = osrf_driver_audio_sgtl5000::Sgtl5000::new(BlockingAsyncI2c(i2c));
        let cfg = osrf_driver_audio_sgtl5000::Config::TEENSY_SHIELD;
        // keeps trying: a shield wired or powered up later is found without a reflash
        // (BUS_BUSY is what an unpowered shield's floating I2C lines look like)
        loop {
            match codec.init_retry(&cfg, &mut embassy_time::Delay, 5, 100).await {
                Ok(v) => {
                    defmt::info!("codec up: CLK_CTRL {=u16:#06x} I2S_CTRL {=u16:#06x} PLL {=u16:#06x}", v.clk_ctrl, v.i2s_ctrl, v.pll_ctrl);
                    break;
                }
                Err(e) => {
                    defmt::error!("codec init failed: {} -- is the Audio Shield wired and powered (23 MCLK, 21 BCLK, 20 LRCLK, 8 data, 18 SDA, 19 SCL, 3.3V, GND)? retrying", defmt::Debug2Format(&e));
                    // 5 s, a boot step each second (the radio is still off: waiting is safe)
                    for _ in 0..5 {
                        boot_step();
                        Timer::after_secs(1).await;
                    }
                    boot_step();
                }
            }
        }
        match embassy_time::with_timeout(embassy_time::Duration::from_secs(2), codec.unmute(cfg.hp_volume, cfg.line_out)).await {
            Ok(Ok(())) => defmt::info!("codec unmuted (headphone monitor)"),
            Ok(Err(e)) => defmt::warn!("codec unmute: {}", defmt::Debug2Format(&e)),
            Err(_) => defmt::warn!("codec unmute: I2C did not finish in 2 s"),
        }
        // the rack's headphone jack monitors the input: the codec's DAC fed from its own ADC
        // (SSS_CTRL DAC_SELECT = ADC), no I2S data from this side involved -- what reaches the
        // ADC is what the jack plays
        if let Err(e) = codec.write(osrf_driver_audio_sgtl5000::reg::CHIP_SSS_CTRL, 0x0000).await {
            defmt::warn!("codec: monitor routing failed: {}", defmt::Debug2Format(&e));
        } else {
            defmt::info!("codec: headphone jack monitors line in (ADC -> DAC inside the codec)");
        }
        {
            // bench: the registers that decide whether the ADC reaches I2S out
            use osrf_driver_audio_sgtl5000::reg;
            let mut r = [0u16; 7];
            for (i, a) in [reg::CHIP_ANA_POWER, reg::CHIP_DIG_POWER, reg::CHIP_ANA_CTRL, reg::CHIP_SSS_CTRL, reg::CHIP_I2S_CTRL, reg::CHIP_ANA_ADC_CTRL, reg::CHIP_ADCDAC_CTRL].iter().enumerate() {
                r[i] = codec.read(*a).await.unwrap_or(0xFFFF);
            }
            defmt::info!("codec regs: ANA_POWER {=u16:#06x} DIG_POWER {=u16:#06x} ANA_CTRL {=u16:#06x} SSS_CTRL {=u16:#06x} I2S_CTRL {=u16:#06x} ANA_ADC_CTRL {=u16:#06x} ADCDAC_CTRL {=u16:#06x}", r[0], r[1], r[2], r[3], r[4], r[5], r[6]);
        }
        Timer::after_millis(20).await;
        defmt::info!("sai: {} interrupts, {} words, {} overruns in the first 20 ms", sai_in::IRQS.load(core::sync::atomic::Ordering::Relaxed), sai_in::WORDS.load(core::sync::atomic::Ordering::Relaxed), sai_in::OVERRUNS.load(core::sync::atomic::Ordering::Relaxed));
    }
    boot_step();
    // the input is up (or given up on): the radio now, then straight into the stream
    radio_up!();
    if sai_in::MASTER {
        // one clock from the input to the air: no capture queue and no rate matcher; the
        // feed takes blocks straight off the SAI's ring and the trim keeps the ring's low
        // point at a small margin
        spawner.spawn(rack_trim_task(stream_ppm).unwrap());
        let mut feed = Router::new(Stereo(sai), ROUTES);
        osrf_app_audio_link::run_rack_with(&mut phy, &mut feed, &LINK, &KEYS, INPUT_SLOTS, &RACK_LINK, None::<&mut CoreEncoder>, codecs).await
    }
    spawner.spawn(capture_task(sai).unwrap());
    let queue = CaptureQueue::new(CAPTURE.receiver(), 2);
    if LINK.rate_match {
        let mut feed = Router::new(Matched::<_, 2>::new(queue), ROUTES);
        osrf_app_audio_link::run_rack_with(&mut phy, &mut feed, &LINK, &KEYS, INPUT_SLOTS, &RACK_LINK, None::<&mut CoreEncoder>, codecs).await
    } else {
        let mut feed = Router::new(queue, ROUTES);
        osrf_app_audio_link::run_rack_with(&mut phy, &mut feed, &LINK, &KEYS, INPUT_SLOTS, &RACK_LINK, None::<&mut CoreEncoder>, codecs).await
    }
}
