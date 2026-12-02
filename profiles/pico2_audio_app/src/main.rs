// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![no_main]
// a rack image holds no pack branch (`osrf_rack`, build.rs): the pack's items go unused
#![cfg_attr(osrf_rack, allow(dead_code, unreachable_code))]

//! Pico 2 audio unit, rack or pack by profile: Teensy Audio Shield
//! (SGTL5000) on I2S, and either the SX1262 on SPI0 (packet frames) or
//! the Si4463 in direct mode (`phy = "si446x_stream"`, the continuous
//! stream through PIO1).  `ROLE` / `FREQUENCY_HZ` / `STREAM_PHY` /
//! `STREAM_CONFIG` / `LINK` / `KEYS` come from `build.rs`
//! (`configs/<profile>.toml`).

mod walk;
/// The walk trace's per-radio words (`walk::EXT`): the Teensy pack's only.
const WALK_EXT: bool = false;

use embassy_executor::Spawner;
use embassy_rp::interrupt;
use embassy_rp::interrupt::{InterruptExt, Priority};
use embassy_futures::select::{select, Either};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Ticker, Timer};
use osrf_app_audio_link::{PackCommand, PackLink, RackCommand, RackLink, RadioCommand, Role};
use osrf_audio::input::{Matched, Router, Stereo};
use osrf_audio_runtime::{capture_loop, CaptureChannel, CaptureQueue};
use osrf_board_pico2 as board;
use osrf_driver_audio_sgtl5000::{Config, Mclk, Sgtl5000};
use osrf_driver_display_st7789::Framebuffer320x240;
use osrf_driver_input_joystick5way::JoystickEvent;
use osrf_phy_api::Phy;
use osrf_phy_si446x_stream::Si446xStreamPhy;
use osrf_phy_sx126x::{Sx126xConfig, Sx126xPhy};
use osrf_ui::render::{MeterTheme, Renderer};
use osrf_ui::{
    band_plan_channel, max_channel_index, AboutData, BandPlan, Command, LinkStatus, ScreenId,
    Settings, UiState, WidgetList,
};

use defmt_rtt as _;
use panic_probe as _;

/// A rack's fault, and its panic (panic-probe ends in `udf`, which lands here): the Si4463 off
/// before the core spins, so a dead rack stops transmitting (2026-10-14: the Teensy rack's kept a
/// carrier up through its bootloader).  With a probe that catches hard faults (`probe-rs run`
/// does) the core halts on entry and this runs only once it is resumed.
#[cfg(osrf_rack)]
#[cortex_m_rt::exception]
unsafe fn HardFault(_frame: &cortex_m_rt::ExceptionFrame) -> ! {
    board::si4463_off();
    loop {
        cortex_m::asm::nop();
    }
}

/// An interrupt with no handler of its own on a rack (the runtime's default spins): the same.
#[cfg(osrf_rack)]
#[cortex_m_rt::exception]
unsafe fn DefaultHandler(_irqn: i16) {
    board::si4463_off();
    loop {
        cortex_m::asm::nop();
    }
}

include!(concat!(env!("OUT_DIR"), "/config.rs"));

/// The bench radio setting on the profile's carrier, with the long frames
/// the audio pump wants.
const RADIO: Sx126xConfig = Sx126xConfig {
    frequency_hz: FREQUENCY_HZ,
    payload_max: 255,
    ..Sx126xConfig::BENCH_915
};

/// The rack's capture, drained by its own task so the I2S DMA never
/// waits on the pump, and rate-matched to the air when the profile says
/// so (`rate_match`: the shield's codec runs on the Pico's clock, the
/// Si4463 on its own crystal).
static CAPTURE: CaptureChannel<CriticalSectionRawMutex, 2> = CaptureChannel::new();

#[embassy_executor::task]
async fn capture_task(input: board::audio::I2sIn) -> ! {
    capture_loop(Stereo(input), CAPTURE.sender()).await
}

/// The pack's DAC feed: the output DMA's interrupt arms each next block
/// from the sink's ring itself, so the sink is the I2S output directly.
fn playback_sink(_high: embassy_executor::SendSpawner, output: board::audio::I2sOut) -> board::audio::I2sOut {
    let (bclk, lrclk) = board::audio::clock_activity(10);
    defmt::info!("codec clocks: BCLK {} edges, LRCLK {} edges in 10 ms (48 kHz = 960)", bclk, lrclk);
    output
}

/// The capture runs on its own, higher-priority executor: in the thread
/// executor it only ran when the pump yielded, so the pump burst through
/// the queue while the capture's I2S state machine stalled and lost
/// audio (2666 of 3000 blocks a second on the bench, 2026-09-14).
static CAPTURE_EXECUTOR: embassy_executor::InterruptExecutor = embassy_executor::InterruptExecutor::new();

/// Start the interrupt-priority executor (capture, the pack's radio task
/// live there) and hand out its spawner.  The DMA interrupt is raised
/// above it so a finished transfer wakes its task at once.
fn high_spawner() -> embassy_executor::SendSpawner {
    // Above the playback executor (P1): on the pack this executor runs the radio-pin pump, whose
    // 8-word PIO FIFO holds 256 us, and a concealment on the playback executor (~1 ms, run for
    // the header period 12 blocks after it arrives) used to starve it -- lost bits, a slipped
    // grid, a 30-block hole after every header (2026-09-25).
    interrupt::DMA_IRQ_0.set_priority(Priority::P0);
    interrupt::SWI_IRQ_1.set_priority(Priority::P0);
    CAPTURE_EXECUTOR.start(interrupt::SWI_IRQ_1)
}

/// The pack's radio task on the interrupt executor: a packet is read out
/// of the SX1262 within microseconds of its IRQ, never behind the audio
/// task (the chip's 256-byte buffer is overwritten by the next packet if
/// the read is late, and it cost ~60 frames a second on the bench).
static PACK_SHARED: osrf_app_audio_link::PackShared = osrf_app_audio_link::PackShared::new();
static RADIO0: static_cell::StaticCell<board::Radio0> = static_cell::StaticCell::new();

#[embassy_executor::task]
async fn pack_radio_task(radio: &'static mut board::Radio0) -> ! {
    let mut phy = Sx126xPhy::new(radio);
    configure_or_halt(&mut phy, &RADIO).await;
    defmt::info!("radio configured");
    raw_rx_probe(&mut phy).await;
    osrf_app_audio_link::pack_radio(&mut phy, &LINK, &PACK_LINK, &PACK_SHARED).await
}

#[interrupt]
unsafe fn SWI_IRQ_1() {
    let c0 = dwt_cycles();
    unsafe { CAPTURE_EXECUTOR.on_interrupt() }
    P0_CYCLES.fetch_add(dwt_cycles().wrapping_sub(c0), core::sync::atomic::Ordering::Relaxed);
    P0_RUNS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}
/// Bench: cycles and runs of the pump's interrupt executor (it nests inside whatever runs below).
static P0_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static P0_RUNS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Copies `.ramtext` (the per-block hot code, see the board's memory.x) from flash into
/// RAM.  Called first thing in `main`, before the executor (which lives there) starts;
/// `__pre_init` would be earlier but embassy-rp owns it.  Word by word through volatile
/// pointers so the compiler cannot turn the loop into a call.
unsafe extern "C" {
    static mut __sramtext: u32;
    static mut __eramtext: u32;
    static __siramtext: u32;
}

#[inline(never)]
fn copy_ram_text() {
    unsafe {
        let mut dst = core::ptr::addr_of_mut!(__sramtext);
        let end = core::ptr::addr_of_mut!(__eramtext);
        let mut src = core::ptr::addr_of!(__siramtext);
        while dst < end {
            core::ptr::write_volatile(dst, core::ptr::read_volatile(src));
            dst = dst.add(1);
            src = src.add(1);
        }
    }
}

/// Bench: the thread executor's longest unavailability.  A task that asks to run every
/// 250 us and records the longest overshoot, with when: whatever held the executor that
/// long (a task's non-yielding stretch, a critical section) shows up here.
static HOLD_MAX_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static HOLD_MAX_AT_MS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static HOLD_OVER_1MS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static HOLD_OVER_300: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static HOLD_OVER_600: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static HOLD_LAST_600_AT_MS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: [`board::audio::out_check`] polled well inside its ring's 10 ms.
#[embassy_executor::task]
async fn out_check_task() {
    loop {
        Timer::after_millis(2).await;
        board::audio::out_check::out_check_poll();
    }
}

#[embassy_executor::task]
async fn hold_watch() {
    let mut last = embassy_time::Instant::now();
    loop {
        Timer::after_micros(250).await;
        let now = embassy_time::Instant::now();
        let over = (now - last).as_micros().saturating_sub(250) as u32;
        last = now;
        if over > HOLD_MAX_US.load(core::sync::atomic::Ordering::Relaxed) {
            HOLD_MAX_US.store(over, core::sync::atomic::Ordering::Relaxed);
            HOLD_MAX_AT_MS.store(now.as_millis() as u32, core::sync::atomic::Ordering::Relaxed);
        }
        if over > 1000 {
            HOLD_OVER_1MS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        if over > 300 {
            HOLD_OVER_300.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        if over > 600 {
            HOLD_OVER_600.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            HOLD_LAST_600_AT_MS.store(now.as_millis() as u32, core::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// The split pack's sink side on its own interrupt executor (P2: under the DAC's DMA
/// interrupt at P1, above the thread executor), so a DAC refill is never behind an
/// arrival's take.  See `osrf_audio_runtime::DacLink`.
static DAC_EXECUTOR: embassy_executor::InterruptExecutor = embassy_executor::InterruptExecutor::new();

#[interrupt]
unsafe fn SWI_IRQ_2() {
    let c0 = dwt_cycles();
    unsafe { DAC_EXECUTOR.on_interrupt() }
    P2_CYCLES.fetch_add(dwt_cycles().wrapping_sub(c0), core::sync::atomic::Ordering::Relaxed);
    P2_RUNS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}
/// The stream pack's radio reader on its own interrupt executor (P3: under the sink side at
/// P2, so a DAC refill is never behind a read; above the thread executor, so the audio task's
/// longer steps never hold a read off and a block is handed up in parts as it lands, D49).
/// At P0 it emptied the whole-only blocks but held DAC refills off (5 stalls in 6 min).
static RADIO_EXECUTOR: embassy_executor::InterruptExecutor = embassy_executor::InterruptExecutor::new();

#[interrupt]
unsafe fn SWI_IRQ_3() {
    unsafe { RADIO_EXECUTOR.on_interrupt() }
}

/// Bench: cycles and runs of the sink side's executor.
static P2_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static P2_RUNS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The audio task's sink: the I2S output itself, or nothing when the sink side's task
/// has it.
enum PackSink {
    Real(board::audio::I2sOut),
    Null,
}
impl osrf_audio::io::AudioSink for PackSink {
    type Error = core::convert::Infallible;
    async fn ready(&mut self) {
        if let PackSink::Real(o) = self {
            o.ready().await
        }
    }
    async fn write_block(&mut self, block: &osrf_audio::MixBlock) -> Result<(), Self::Error> {
        match self {
            PackSink::Real(o) => o.write_block(block).await,
            PackSink::Null => Ok(()),
        }
    }
}

#[embassy_executor::task]
async fn pack_dac_task(output: board::audio::I2sOut) -> ! {
    let mut output = output;
    osrf_app_audio_link::pack_dac_side(&mut output).await
}

/// The Si4463 pack's radio loop as its own task on the thread executor.  Joined with the
/// audio loop in one task, every DAC completion (3 000 a second) polled the radio half too,
/// ~8 kcycles a time: a fifth of the core (2026-09-28).  Two tasks on one executor wake
/// separately and share it cooperatively just the same.
type PackStreamPhy = Si446xStreamPhy<'static, board::Si4463Spi, board::Si4463Sdn, board::Si4463Irq, embassy_time::Delay, BufferedRx>;
static SI4463: static_cell::StaticCell<board::Si4463> = static_cell::StaticCell::new();
static PACK_STREAM_PHY: static_cell::StaticCell<PackStreamPhy> = static_cell::StaticCell::new();

// Bench (`OSRF_PACK_PROFILE=1`): core 0's program counter sampled by SysTick, ~5 kHz, the
// highest exception priority, 60 s after boot; printed once full, for symbolizing against the
// ELF.  The handler reads the interrupted PC from the exception frame on the main stack
// (nothing here runs on the process stack).
core::arch::global_asm!(
    ".section .text.osrf_audio_runtime_prof_systick,\"ax\",%progbits",
    ".global SysTick",
    ".type SysTick,%function",
    ".thumb_func",
    "SysTick:",
    "    tst lr, #4",
    "    ite eq",
    "    mrseq r0, msp",
    "    mrsne r0, psp",
    "    ldr r0, [r0, #24]",
    "    b {sample}",
    sample = sym prof_sample,
);
const PROF_SAMPLES: usize = 2048;
static PROF_PC: [core::sync::atomic::AtomicU32; PROF_SAMPLES] = [const { core::sync::atomic::AtomicU32::new(0) }; PROF_SAMPLES];
static PROF_N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
#[unsafe(link_section = ".text.osrf_audio_runtime_prof_sample")]
extern "C" fn prof_sample(pc: u32) {
    use core::sync::atomic::Ordering::Relaxed;
    let n = PROF_N.load(Relaxed) as usize;
    if n < PROF_SAMPLES {
        PROF_PC[n].store(pc, Relaxed);
        PROF_N.store(n as u32 + 1, Relaxed);
    }
}
#[embassy_executor::task]
async fn profile_task() {
    use core::sync::atomic::Ordering::Relaxed;
    // OSRF_PACK_PROFILE_AT=<s>: when to sample (default 60 s after boot)
    let at = match option_env!("OSRF_PACK_PROFILE_AT") {
        Some(v) => v.bytes().fold(0u64, |n, b| n * 10 + (b - b'0') as u64),
        None => 60,
    };
    embassy_time::Timer::after_secs(at).await;
    // SysTick: processor clock, reload ~40 k cycles (a prime-ish period, off the 3 kHz blocks)
    unsafe {
        let mut p = cortex_m::Peripherals::steal();
        p.SCB.set_priority(cortex_m::peripheral::scb::SystemHandler::SysTick, 0);
        p.SYST.set_clock_source(cortex_m::peripheral::syst::SystClkSource::Core);
        p.SYST.set_reload(39_989);
        p.SYST.clear_current();
        p.SYST.enable_interrupt();
        p.SYST.enable_counter();
    }
    while (PROF_N.load(Relaxed) as usize) < PROF_SAMPLES {
        embassy_time::Timer::after_millis(50).await;
    }
    unsafe {
        let mut p = cortex_m::Peripherals::steal();
        p.SYST.disable_interrupt();
        p.SYST.disable_counter();
    }
    for c in 0..PROF_SAMPLES / 8 {
        let w = |k: usize| PROF_PC[c * 8 + k].load(Relaxed);
        defmt::info!("prof {:x} {:x} {:x} {:x} {:x} {:x} {:x} {:x}", w(0), w(1), w(2), w(3), w(4), w(5), w(6), w(7));
        embassy_time::Timer::after_millis(2).await;
    }
    defmt::info!("prof done");
}

#[embassy_executor::task]
async fn pack_stream_radio_task(phy: &'static mut PackStreamPhy) -> ! {
    osrf_phy_api::timed(
        osrf_app_audio_link::pack_radio(phy, &LINK, &PACK_LINK, &PACK_SHARED),
        &osrf_app_audio_link::RADIO_POLL_CYCLES,
        &osrf_app_audio_link::RADIO_POLLS,
    )
    .await
}

/// The codecs run on the second core (`encoder_core`); the pump on this
/// one packs, tags and transmits.  One core could not do both for even a
/// mono mix (~364 µs of work per 333 µs block, 2026-09-14).
/// The decoder core runs the codec from a static and little else; its high-water mark is
/// painted and printed with the port stats (`OSRF_PACK_STACKS=1`).  The pack's is 16 KB: it
/// used 6,748 bytes on the bench (2026-10-16, `next` + trim-trap-fix), and the 48 KB this frees
/// is core 0's stack, which reached 34,384 bytes at boot (the one-codeword image had 12 KB left
/// with 64 KB here and hard-faulted at boot).  The rack's encoder core keeps 64 KB (unmeasured).
#[cfg(not(osrf_rack))]
const CORE1_STACK_BYTES: usize = 16384;
#[cfg(osrf_rack)]
const CORE1_STACK_BYTES: usize = 65536;
static mut CORE1_STACK: embassy_rp::multicore::Stack<CORE1_STACK_BYTES> = embassy_rp::multicore::Stack::new();
fn paint_core1_stack() {
    let base = core::ptr::addr_of_mut!(CORE1_STACK) as *mut u32;
    for i in 0..CORE1_STACK_BYTES / 4 {
        // SAFETY: the core 1 stack, not yet in use
        unsafe { core::ptr::write_volatile(base.add(i), STACK_PAINT) };
    }
}
fn core1_stack_low_water() -> u32 {
    let base = core::ptr::addr_of!(CORE1_STACK) as *const u32;
    let mut i = 0;
    // SAFETY: reading the painted stack
    while i < CORE1_STACK_BYTES / 4 && unsafe { core::ptr::read_volatile(base.add(i)) } == STACK_PAINT {
        i += 1;
    }
    (CORE1_STACK_BYTES - i * 4) as u32
}
#[cfg(osrf_rack)]
static ENCODER_CODECS: static_cell::StaticCell<[osrf_app_audio_link::MixCodec; osrf_audio::MAX_MIXES]> =
    static_cell::StaticCell::new();
static DECODER_CODEC: static_cell::StaticCell<osrf_app_audio_link::MixCodec> = static_cell::StaticCell::new();

/// The pack's codec on the second core: the audio task checks and unpacks
/// each block, core 1 decodes it while the next one is checked.
fn decoder_stage(core1: embassy_rp::Peri<'static, embassy_rp::peripherals::CORE1>) -> osrf_app_audio_link::CoreDecoder {
    // the DWT cycle counter for the decode probes: DEMCR.TRCENA, DWT_CTRL.CYCCNTENA
    unsafe {
        let demcr = 0xE000_EDFC as *mut u32;
        core::ptr::write_volatile(demcr, core::ptr::read_volatile(demcr) | (1 << 24));
        let ctrl = 0xE000_1000 as *mut u32;
        core::ptr::write_volatile(ctrl, core::ptr::read_volatile(ctrl) | 1);
    }
    let width = LINK.layout.get(LINK.mix).copied().unwrap_or(osrf_link_mode::Width::Mono);
    let codec = DECODER_CODEC.init(osrf_app_audio_link::MixCodec::new(LINK.mode().codec(width)));
    embassy_rp::multicore::spawn_core1(
        core1,
        { paint_core1_stack(); unsafe { &mut *core::ptr::addr_of_mut!(CORE1_STACK) } },
        move || {
            // core 1 has its own DWT: enable its cycle counter for the decoder-core probe
            unsafe {
                let demcr = 0xE000_EDFC as *mut u32;
                core::ptr::write_volatile(demcr, core::ptr::read_volatile(demcr) | (1 << 24));
                let ctrl = 0xE000_1000 as *mut u32;
                core::ptr::write_volatile(ctrl, core::ptr::read_volatile(ctrl) | 1);
            }
            osrf_app_audio_link::decoder_core(codec, width)
        },
    );
    defmt::info!("core 0: decoder core launched");
    osrf_app_audio_link::CoreDecoder::new()
}

/// Bench aid on the rack: the SX1262 driver's per-packet timing every
/// four seconds.
#[embassy_executor::task]
async fn tx_timing_task() -> ! {
    use core::sync::atomic::Ordering;
    loop {
        Timer::after_secs(4).await;
        let st = &osrf_radio_sx126x::TX_STATS;
        let n = st[3].swap(0, Ordering::Relaxed).max(1);
        defmt::info!(
            "sx1262 tx per packet: start {} us, finish wait {} us, SetTx to TX_DONE {} us ({} packets)",
            st[0].swap(0, Ordering::Relaxed) / n,
            st[1].swap(0, Ordering::Relaxed) / n,
            st[2].swap(0, Ordering::Relaxed) / n,
            n
        );
    }
}

/// `[audio] input = "tone"`: four generated tones as the rack's input channels, paced by the
/// timer at the block rate, so a rack without a codec shield streams something recognisable
/// (mix 0 = channels 0/1, mix 1 = channels 2/3 under the default routes): 440 / 660 Hz on the
/// first stereo pair, 1000 / 1500 Hz on the second, about -12 dBFS.
struct ToneSource {
    phase: [u32; 4],
    next: embassy_time::Instant,
}

impl ToneSource {
    /// Phase increments for a 48 kHz sample clock, 32-bit phase accumulator.
    const STEP: [u32; 4] = [
        (440.0 / 48_000.0 * 4_294_967_296.0) as u32,
        (660.0 / 48_000.0 * 4_294_967_296.0) as u32,
        (1000.0 / 48_000.0 * 4_294_967_296.0) as u32,
        (1500.0 / 48_000.0 * 4_294_967_296.0) as u32,
    ];
    const BLOCK: Duration = Duration::from_micros(osrf_audio::SAMPLES_PER_BLOCK as u64 * 1_000_000 / 48_000);
    const AMPLITUDE: i32 = 2_000_000; // of a 24-bit full scale, about -12 dBFS

    fn new() -> Self {
        ToneSource { phase: [0; 4], next: embassy_time::Instant::now() }
    }

    /// Sine from a quarter-wave table, 256 steps per turn (plenty for a test tone).
    fn sine(phase: u32) -> i32 {
        const Q: [i32; 65] = {
            let mut t = [0i32; 65];
            let mut i = 0;
            while i < 65 {
                // sin(i * pi / 128) * 32767, via a polynomial good to ~1e-4
                let x = i as f32 * core::f32::consts::PI / 128.0;
                let x2 = x * x;
                let sn = x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0))));
                t[i] = (sn * 32767.0) as i32;
                i += 1;
            }
            t
        };
        let idx = (phase >> 24) as usize; // 0..256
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

/// `rate_match` decides whether the pump reads the capture through the
/// rate matcher.
#[cfg(osrf_rack)]
static mut RACK_CODECS: osrf_app_audio_link::RackCodecs = osrf_app_audio_link::RACK_CODECS_UNINIT;

/// The rack's codec storage, handed out once (the rack's main loop never returns).
#[cfg(osrf_rack)]
fn rack_codecs() -> &'static mut osrf_app_audio_link::RackCodecs {
    // SAFETY: called once per boot, by run_rack
    unsafe { &mut *core::ptr::addr_of_mut!(RACK_CODECS) }
}

#[cfg(osrf_rack)]
async fn run_rack<P: Phy>(
    _spawner: Spawner,
    phy: &mut P,
    input: board::audio::I2sIn,
    core1: Option<embassy_rp::Peri<'static, embassy_rp::peripherals::CORE1>>,
) -> ! {
    let high = high_spawner();
    if !INPUT_TONE {
        high.spawn(capture_task(input).unwrap());
    }
    let mut stage = core1.map(|core1| {
        // built here, on core 0's stack, which has the room for it
        let codecs = ENCODER_CODECS.init(osrf_app_audio_link::codecs_for(LINK.mode(), LINK.layout));
        embassy_rp::multicore::spawn_core1(
            core1,
            { paint_core1_stack(); unsafe { &mut *core::ptr::addr_of_mut!(CORE1_STACK) } },
            move || osrf_app_audio_link::encoder_core(codecs, LINK.layout),
        );
        defmt::info!("core 0: encoder core launched");
        osrf_app_audio_link::CoreEncoder::new()
    });
    if INPUT_TONE {
        let mut feed = Router::new(ToneSource::new(), ROUTES);
        return osrf_app_audio_link::run_rack_with(phy, &mut feed, &LINK, &KEYS, INPUT_SLOTS, &RACK_LINK, stage.as_mut(), rack_codecs()).await;
    }
    let queue = CaptureQueue::new(CAPTURE.receiver(), 2);
    if LINK.rate_match {
        let mut feed = Router::new(Matched::<_, 2>::new(queue), ROUTES);
        osrf_app_audio_link::run_rack_with(phy, &mut feed, &LINK, &KEYS, INPUT_SLOTS, &RACK_LINK, stage.as_mut(), rack_codecs()).await
    } else {
        let mut feed = Router::new(queue, ROUTES);
        osrf_app_audio_link::run_rack_with(phy, &mut feed, &LINK, &KEYS, INPUT_SLOTS, &RACK_LINK, stage.as_mut(), rack_codecs()).await
    }
}

/// Bench: one line of the port-stats burst, timed (the RTT logger holds interrupts off for
/// the whole frame).
/// One line of the 20 s port stats, then a turn for the other tasks: the whole burst
/// (~400 us) held the executor from the audio task and the DAC ring's one block of slack
/// at 3 slots was not enough (2026-09-28); a line is at most ~80 us.
macro_rules! port_line {
    ($($t:tt)*) => {{
        let t = embassy_time::Instant::now();
        defmt::info!($($t)*);
        osrf_audio_runtime::BENCH_LOG_END_CYC.store(dwt_cycles(), core::sync::atomic::Ordering::Relaxed);
        PORT_LINE_MAX_US.fetch_max(t.elapsed().as_micros() as u32, core::sync::atomic::Ordering::Relaxed);
        // spread the burst so an RTT reader keeps up (the lines of one burst were dropped
        // under `probe-rs attach`, 2026-09-29); the sink side no longer depends on this task
        embassy_time::Timer::after_millis(10).await;
    }};
}
static PORT_LINE_MAX_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Trim writes whose PLL_CTRL read-back differed from what was written.
static TRIM_MISMATCHES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Blocks of margin the I2S-master trim (`pio_trim_task`) holds at the sink's worst moment
/// over 10 s (see `DAC_MARGIN_MIN`); `OSRF_PACK_MARGIN=0` at build for none.  The codec trim
/// holds microseconds of slack instead (`PACK_SLACK_TARGET_US`).
const PACK_MARGIN_TARGET: i32 = match option_env!("OSRF_PACK_MARGIN") {
    Some(v) if v.len() == 1 && v.as_bytes()[0] == b'0' => 0,
    _ => 1,
};
/// Microseconds of slack the DAC trim holds at the worst take over 10 s: from a block's
/// decode being pushed to the sink side to the sink side taking it (see
/// `osrf_audio_runtime::DAC_SLACK_MIN_CYC`).  `OSRF_PACK_SLACK_US=<us>` at build.
/// The DAC trim's air-to-take setpoint (us from a block's last bit on air to its take): the
/// latency it holds at every start and resync.  `OSRF_PACK_AIR_TAKE_US=<us>` at build, 0 to
/// learn it per boot instead.  315 sits between the bench's 290 (18 late starts in 30 min)
/// and 361 (none, 70 us more latency), 2026-10-03.
const PACK_AIR_TAKE_US: i32 = match option_env!("OSRF_PACK_AIR_TAKE_US") {
    Some(v) => parse_i32(v.as_bytes()),
    None => 315,
};
const PACK_SLACK_TARGET_US: i32 = match option_env!("OSRF_PACK_SLACK_US") {
    Some(v) => parse_i32(v.as_bytes()),
    None => 150,
};
const fn parse_i32(b: &[u8]) -> i32 {
    let mut i = 0;
    let mut n = 0i32;
    while i < b.len() {
        assert!(b[i] >= b'0' && b[i] <= b'9', "OSRF_PACK_SLACK_US must be a number of microseconds");
        n = n * 10 + (b[i] - b'0') as i32;
        i += 1;
    }
    n
}
/// The worst slack over the last 10 s as the trim sees it (us; a timing miss counts as -333).
static SLACK_WORST_US: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(i32::MIN);
/// The bench stats record's first word: "ST" and its layout version (see tools/pack_stats.py).
const STATS_RECORD: u32 = 0x5354_0006;
/// Frames the trim's start steps have left out of the DAC's blocks so far.
static STEP_FRAMES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// The trim (ppm) last written to the codec's PLL.
static TRIM_PPM_NOW: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
/// The sink's worst margin over the last 10 s, as the trim sees it (periods; see DAC_MARGIN_MIN).
static MARGIN_WORST: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(i32::MIN);
static PORT_BURST_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Bench (2026-09-28): the SHA-256 accelerator against the stream's software AES, for the
/// stream's crypto to move onto it.  Checks the block against a known digest first.
fn sha_bench() {
    // the DWT cycle counter (the decoder stage enables it later; this runs first)
    unsafe {
        let demcr = 0xE000_EDFC as *mut u32;
        core::ptr::write_volatile(demcr, core::ptr::read_volatile(demcr) | (1 << 24));
        let ctrl = 0xE000_1000 as *mut u32;
        core::ptr::write_volatile(ctrl, core::ptr::read_volatile(ctrl) | 1);
    }
    board::sha256::enable();
    osrf_crypto::stream::install_sha256(board::sha256::digest);
    if matches!(option_env!("OSRF_PACK_TRACE"), Some("1")) {
        osrf_phy_si446x_stream::RX_TRACE.store(true, core::sync::atomic::Ordering::Relaxed);
    }
    if matches!(option_env!("OSRF_PACK_BENCH"), Some("1")) {
        osrf_app_audio_link::BOOT_BENCH.store(true, core::sync::atomic::Ordering::Relaxed);
    }
    if matches!(option_env!("OSRF_PACK_DACSPLIT"), Some("0")) {
        osrf_app_audio_link::DAC_SPLIT.store(false, core::sync::atomic::Ordering::Relaxed);
    }
    if matches!(option_env!("OSRF_PACK_ARRIVAL"), Some("0")) {
        osrf_app_audio_link::ARRIVAL_DRIVEN.store(false, core::sync::atomic::Ordering::Relaxed);
    }
    {
        let (timing, rfmt, rcmd) = board::qmi_flash_setup();
        defmt::info!("qmi flash: TIMING {=u32:#010x} (clkdiv {}, rxdelay {}) RFMT {=u32:#010x} RCMD {=u32:#010x}", timing, timing & 0xff, (timing >> 8) & 7, rfmt, rcmd);
        // OSRF_PACK_FLASHCLK=3 at build keeps the ROM's divider
        if !matches!(option_env!("OSRF_PACK_FLASHCLK"), Some("3")) {
            let before = board::flash_image_checksum();
            let t = board::set_flash_clkdiv(board::FLASH_CLKDIV, 3);
            let mut bad = 0u32;
            for _ in 0..3 {
                if board::flash_image_checksum() != before {
                    bad += 1;
                }
            }
            defmt::info!("qmi flash: TIMING now {=u32:#010x}; image checksum {=u32:#010x}, {} of 3 re-reads differed", t, before, bad);
            if bad != 0 {
                defmt::error!("qmi flash: the faster timing corrupts reads; restoring the ROM's");
                board::set_flash_clkdiv((timing & 0xff) as u8, ((timing >> 8) & 7) as u8);
            }
        }
    }
    if matches!(option_env!("OSRF_PACK_STEPS"), Some("1")) {
        osrf_audio_runtime::STEP_PROBE_ON.store(true, core::sync::atomic::Ordering::Relaxed);
    }
    let d = board::sha256::digest(b"abc");
    let ok = d[..4] == [0xba, 0x78, 0x16, 0xbf] && d[28..] == [0xf2, 0x00, 0x15, 0xad];
    let cyc = || unsafe { core::ptr::read_volatile(0xE000_1004 as *const u32) };
    let msg = [0x5au8; 48];
    let c0 = cyc();
    let mut acc = 0u8;
    for _ in 0..1000 {
        acc ^= board::sha256::digest(&msg)[0];
    }
    let one = cyc().wrapping_sub(c0) / 1000;
    let msg2 = [0x5au8; 100];
    let c0 = cyc();
    for _ in 0..1000 {
        acc ^= board::sha256::digest(&msg2)[0];
    }
    let two = cyc().wrapping_sub(c0) / 1000;
    // the stream's three constructions, keystream over a 38-byte block and the tag over 40
    let mut kinds = [[0u32; 2]; 3];
    for (i, kind) in [osrf_crypto::StreamKind::Aes128, osrf_crypto::StreamKind::Sha256, osrf_crypto::StreamKind::ChaCha20Poly1305].into_iter().enumerate() {
        let key = osrf_crypto::stream::StreamKey::with_kind(kind, &[7u8; osrf_crypto::KEY_LEN], 1);
        let mut buf = [0u8; 38];
        let c0 = cyc();
        for p in 0..500u32 {
            key.xor_keystream(p, &mut buf);
        }
        kinds[i][0] = cyc().wrapping_sub(c0) / 500;
        let data = [0x5au8; 40];
        let c0 = cyc();
        for p in 0..500u32 {
            acc ^= key.tag8(p, &data);
        }
        kinds[i][1] = cyc().wrapping_sub(c0) / 500;
    }
    // the MIDI AEADs (the `chacha20poly1305` / `aes` crates, constant-time software) on a
    // 40-byte body: keystream + authentication tag in one call
    let mut aead = [0u32; 2];
    for (i, cipher) in [osrf_crypto::CipherId::ChaCha20Poly1305, osrf_crypto::CipherId::Aes128Ccm].into_iter().enumerate() {
        let key = [7u8; osrf_crypto::KEY_LEN];
        let nonce = [1u8; 13];
        let mut body = [0x5au8; 40];
        let c0 = cyc();
        for _ in 0..200 {
            if let Ok(t) = osrf_crypto::encrypt(cipher, &key, &nonce[..cipher.nonce_len()], &[], &mut body) {
                acc ^= t[0];
            }
        }
        aead[i] = cyc().wrapping_sub(c0) / MHZ;
    }
    defmt::info!(
        "sha-256 block: known digest {}; 48-byte message (1 block) {} cycles, 100-byte (2 blocks) {} cycles; stream kinds, keystream + tag cycles: aes128 {} + {}, sha256 {} + {}, chacha20poly1305 {} + {}; the MIDI AEAD crates on 40 bytes: ChaCha20-Poly1305 {}, AES-128-CCM {} (acc {})",
        ok, one, two, kinds[0][0], kinds[0][1], kinds[1][0], kinds[1][1], kinds[2][0], kinds[2][1], aead[0], aead[1], acc
    );
}

/// Bench: the last eight codec trim writes, (start, end) in DWT cycles (`dac_trim_task`).
static BUS_WRITES: [[core::sync::atomic::AtomicU32; 2]; 8] = [const { [const { core::sync::atomic::AtomicU32::new(0) }; 2] }; 8];
static BUS_WRITES_N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Bench (OSRF_PACK_TRACE_AT=slack): once the streaming trace has frozen, send its 128 events
/// oldest first as 16 fixed binary records (`T`: capture, record index, 0, 0, then 8 events of
/// four little-endian words: DWT cycles, kind << 24 | detail, period, cursor << 16 | stream),
/// one every 20 ms, and re-arm a minute later.  Fixed records, as the stats record: formatted
/// lines were 128 log calls of varying size in a burst, and ~70 % were dropped (2026-10-05).
/// `tools/stream_trace.py` decodes them.
#[embassy_executor::task]
async fn trace_print_task() {
    use core::sync::atomic::Ordering::Relaxed;
    use osrf_audio_runtime::{STREAM_EV, STREAM_EV_FROZEN, STREAM_EV_LEN, STREAM_EV_N};
    const PER: usize = 8;
    let mut capture = 0u8;
    loop {
        embassy_time::Timer::after_millis(200).await;
        if !STREAM_EV_FROZEN.load(Relaxed) {
            continue;
        }
        capture = capture.wrapping_add(1);
        let n = STREAM_EV_N.load(Relaxed) as usize;
        for r in 0..STREAM_EV_LEN / PER {
            let mut rec = [0u8; 4 + PER * 16];
            rec[0] = capture;
            rec[1] = r as u8;
            for k in 0..PER {
                let e = &STREAM_EV[(n + r * PER + k) % STREAM_EV_LEN];
                for w in 0..4 {
                    let o = 4 + k * 16 + w * 4;
                    rec[o..o + 4].copy_from_slice(&e[w].load(Relaxed).to_le_bytes());
                }
            }
            defmt::info!("T{=[u8]}", rec);
            embassy_time::Timer::after_millis(20).await;
        }
        embassy_time::Timer::after_secs(60).await;
        STREAM_EV_FROZEN.store(false, Relaxed);
    }
}

/// Bring-up: the stream phy's port-level counters every 4 s, from a task of its own so a blocked
/// `rx` (no clock from the chip) still shows as "rx calls 1, returns 0, port words 0".
#[embassy_executor::task]
async fn stream_port_stats() {
    // OSRF_PACK_QUIET=1 at build time: no periodic prints at all (they run on the audio
    // task's executor and a burst starved the DAC -- a tick every 20 s, 2026-09-25)
    if matches!(option_env!("OSRF_PACK_QUIET"), Some("1")) {
        osrf_app_audio_link::STATS_QUIET.store(true, core::sync::atomic::Ordering::Relaxed);
        core::future::pending::<()>().await;
    }
    // OSRF_PACK_PORTSTATS=0: this task's burst alone off (bisecting the 20 s tick, 2026-09-28)
    if matches!(option_env!("OSRF_PACK_PORTSTATS"), Some("0")) {
        core::future::pending::<()>().await;
    }
    // OSRF_PACK_STATS=full: the whole set below.  Otherwise a fixed 64-byte record once a
    // second (`STATS_RECORD`, decoded by tools/pack_stats.py): one byte slice to encode, the
    // same cost every time (its own cost is in the next record), and the audio task prints
    // nothing (`STATS_BRIEF`).
    let brief = !matches!(option_env!("OSRF_PACK_STATS"), Some("full"));
    osrf_app_audio_link::STATS_BRIEF.store(brief, core::sync::atomic::Ordering::Relaxed);
    let mut last_cost = 0u32;
    // the pack's walk trace (`walk`): fed from these records
    let mut walk = (brief && matches!(ROLE, Role::IemRx)).then(walk::Walk::start);
    loop {
        if brief {
            use core::sync::atomic::Ordering::Relaxed;
            // ten a second for the first 3 s: the start, at a resolution to see it settle
            let early = embassy_time::Instant::now().as_millis() < 3000;
            Timer::after_millis(if early { 100 } else { 1000 }).await;
            let a = &osrf_audio_runtime::AIR_TO_TAKE_US;
            let (sum, n) = (a[0].swap(0, Relaxed), a[1].swap(0, Relaxed));
            let (lo, hi) = (a[2].swap(u32::MAX, Relaxed), a[3].swap(0, Relaxed));
            let late = osrf_audio_runtime::WHOLE_ENTRY_N[0].swap(0, Relaxed) + osrf_audio_runtime::WHOLE_ENTRY_N[1].swap(0, Relaxed);
            let c = |i: usize| osrf_app_audio_link::PACK_COUNTS[i].load(Relaxed);
            let words: [u32; 21] = [
                STATS_RECORD,
                embassy_time::Instant::now().as_millis() as u32,
                if n > 0 { sum / n + 166 } else { 0 },
                if n > 0 { lo + 166 } else { 0 },
                if n > 0 { hi + 166 } else { 0 },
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
                // version 4: streamed groups that came too late for the DAC (it played the
                // block's last group again in their place: heard as scratching) and blocks the
                // DAC took in part, since the last record
                osrf_audio_runtime::STREAM_LATE_GROUPS.swap(0, Relaxed),
                osrf_audio_runtime::STREAM_PART_TAKES.swap(0, Relaxed),
                // version 5 (bench, OSRF_PACK_OUT_CHECK): the data line read back, since the
                // last record: spikes left << 16 | right; framing slips << 16 | words / 100
                {
                    use board::audio::out_check::SPIKES;
                    (SPIKES[0].swap(0, Relaxed) << 16) | (SPIKES[1].swap(0, Relaxed) & 0xFFFF)
                },
                {
                    use board::audio::out_check::{SLIPS, WORDS};
                    (SLIPS.swap(0, Relaxed) << 16) | ((WORDS.swap(0, Relaxed) / 100) & 0xFFFF)
                },
                // version 6: keystreams made on demand since the last record << 16 | the DAC's
                // PIO TX stalls so far
                (osrf_audio::KS_ON_DEMAND.swap(0, Relaxed) << 16) | (board::audio::OUT_STALLS.load(Relaxed) & 0xFFFF),
            ];
            if let Some(w) = walk.as_mut() {
                w.note((words[1] / 1000) as u32, words[5], osrf_phy_si446x_stream::DEFRAMER.load()[1]);
            }
            let mut rec = [0u8; 84];
            for (k, w) in words.iter().enumerate() {
                rec[k * 4..k * 4 + 4].copy_from_slice(&w.to_le_bytes());
            }
            let t = dwt_cycles();
            osrf_audio_runtime::bench_ev(21, 0);
            defmt::info!("S{=[u8]}", rec);
            osrf_audio_runtime::bench_ev(21, 1);
            // each BCH correction since the last record (osrf_audio::CORRECTIONS), as fixed 20-byte
            // C records: uptime ms, the block's period, mix | bits | positions, then the us from the
            // start of the nearest codec trim write to the correction (i32, + after) and that
            // write's length in us (rare: ~1 / 30 min)
            {
                static SENT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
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
                    let at = e[2].load(Relaxed);
                    let mhz = board::SYS_HZ / 1_000_000;
                    let (mut best, mut len) = (i32::MAX, 0u32);
                    for w in BUS_WRITES.iter() {
                        let (s0, s1) = (w[0].load(Relaxed), w[1].load(Relaxed));
                        if s0 == 0 {
                            continue;
                        }
                        let d = at.wrapping_sub(s0) as i32 / mhz as i32;
                        if d.unsigned_abs() < best.unsigned_abs() {
                            best = d;
                            len = s1.wrapping_sub(s0) / mhz;
                        }
                    }
                    c[12..16].copy_from_slice(&best.to_le_bytes());
                    c[16..20].copy_from_slice(&len.to_le_bytes());
                    defmt::info!("C{=[u8]}", c);
                    s = s.wrapping_add(1);
                }
                SENT.store(s, Relaxed);
            }
            last_cost = dwt_cycles().wrapping_sub(t) / MHZ;
            continue;
        }
        // 20 s: a burst of log lines blocks the writer while the probe drains RTT (~100 ms seen)
        Timer::after_secs(20).await;
        PORT_STATS_LAST_MS.store(embassy_time::Instant::now().as_millis() as u32, core::sync::atomic::Ordering::Relaxed);
        let burst_t0 = embassy_time::Instant::now();
        let d = osrf_phy_si446x_stream::DEFRAMER.load();
        if false && osrf_stream::phy::SNAP_LEN.load(core::sync::atomic::Ordering::Relaxed) >= 192 {
            for row in 0..24 {
                let w = |k: usize| osrf_stream::phy::SNAP[row * 8 + k].load(core::sync::atomic::Ordering::Relaxed);
                port_line!("snap{}: {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x}",
                    row, w(0), w(1), w(2), w(3), w(4), w(5), w(6), w(7));
            }
            osrf_stream::phy::SNAP_LEN.store(0, core::sync::atomic::Ordering::Relaxed);
        }
        let mut last = [0u32; 8];
        for (k, a) in osrf_stream::phy::LAST_WORDS.iter().enumerate() {
            last[k] = a.load(core::sync::atomic::Ordering::Relaxed);
        }
        port_line!("stream port: last words {=u32:#010x} {=u32:#010x} {=u32:#010x} {=u32:#010x} {=u32:#010x} {=u32:#010x} {=u32:#010x} {=u32:#010x}", last[0], last[1], last[2], last[3], last[4], last[5], last[6], last[7]);
        port_line!(
            "stream port: rx calls {} returns {}, port words {}, first word {=u32:#010x}; deframer locks {} unlocks {} misses {} blocks {} overruns {} slips {}",
            osrf_phy_si446x_stream::RX_CALLS.load(core::sync::atomic::Ordering::Relaxed),
            osrf_phy_si446x_stream::RX_RETURNS.load(core::sync::atomic::Ordering::Relaxed),
            osrf_stream::phy::PORT_WORDS.load(core::sync::atomic::Ordering::Relaxed),
            osrf_stream::phy::FIRST_WORDS.load(core::sync::atomic::Ordering::Relaxed),
            d[0], d[1], d[2], d[3], d[4], d[5]
        );
        port_line!(
            "stream port: read gap max {} us, {} gaps over the PIO FIFO (256 us)",
            board::direct::RX_READ_GAP_MAX_US.swap(0, core::sync::atomic::Ordering::Relaxed),
            board::direct::RX_READ_GAPS_OVER_FIFO.load(core::sync::atomic::Ordering::Relaxed)
        );
        {
            use core::sync::atomic::Ordering::Relaxed;
            let c = osrf_app_audio_link::DECODER_CORE_CYCLES.swap(0, Relaxed);
            let j = osrf_app_audio_link::DECODER_CORE_JOBS.swap(0, Relaxed).max(1);
            port_line!("decoder core: per job, submit -> pick-up {} us, pick-up -> done {} us, done -> collect {} us",
                osrf_app_audio_link::DECODE_WAKE_US.swap(0, Relaxed) / j,
                osrf_app_audio_link::DECODE_WALL_US.swap(0, Relaxed) / j,
                osrf_app_audio_link::DECODE_COLLECT_LAG_US.swap(0, Relaxed) / j);
            port_line!("decoder core: {} cycles per block ({} us at {} MHz), {} jobs", c / j, c / j / (board::SYS_HZ / 1_000_000), board::SYS_HZ / 1_000_000, j);
        }
        port_line!("playback: {} blocks to the DAC in 20 s; {} PIO TX stalls so far (last at {} ms); DMA irq gap max {} us, isr {} kcycles; trim writes {} last at {} ms; port stats last at {} ms (burst {} us, longest line {} us); last stats burst {} us at {} ms",
            board::audio::OUT_BLOCKS.load(core::sync::atomic::Ordering::Relaxed), board::audio::OUT_STALLS.load(core::sync::atomic::Ordering::Relaxed), board::audio::OUT_STALL_LAST_MS.load(core::sync::atomic::Ordering::Relaxed),
            board::audio::OUT_IRQ_GAP_MAX.swap(0, core::sync::atomic::Ordering::Relaxed), board::audio::OUT_ISR_CYCLES.load(core::sync::atomic::Ordering::Relaxed) / 1000,
            TRIM_WRITES.load(core::sync::atomic::Ordering::Relaxed), TRIM_LAST_WRITE_MS.load(core::sync::atomic::Ordering::Relaxed), PORT_STATS_LAST_MS.load(core::sync::atomic::Ordering::Relaxed), PORT_BURST_US.load(core::sync::atomic::Ordering::Relaxed), PORT_LINE_MAX_US.swap(0, core::sync::atomic::Ordering::Relaxed), osrf_app_audio_link::STATS_BURST_US.load(core::sync::atomic::Ordering::Relaxed), osrf_app_audio_link::STATS_BURST_AT_MS.load(core::sync::atomic::Ordering::Relaxed));
        {
            // the XIP cache's counters (they saturate, so cleared every burst): flash fetches
            // that missed the 16 KB cache cost tens of cycles each
            let (acc, hit) = board::xip_cache_counters_and_clear();
            port_line!("xip cache: {} accesses, {} hits, {} misses per 20 s ({} per block)", acc, hit, acc.wrapping_sub(hit), acc.wrapping_sub(hit) / 59820);
        }
        // OSRF_PACK_STACKS=1: the scans and the repaint held the executor ~4 ms every 20 s
        if matches!(option_env!("OSRF_PACK_STACKS"), Some("1")) {
            // the mark since boot on the first line, then repainted: the lines after show
            // the steady state alone (the start-up path is the deep one)
            let (bottom, low) = stack_low_water();
            port_line!("main stack: statics end {=u32:#010x}, lowest word touched {=u32:#010x} ({} bytes of the {} free); core 1 stack {} of {} bytes used so far", bottom, low, 0x2008_0000u32.wrapping_sub(low), 0x2008_0000u32.wrapping_sub(bottom), core1_stack_low_water(), CORE1_STACK_BYTES);
            paint_stack();
        }
        port_line!("dac ring: empty last at {} ms; completion-to-block max {} us at {} ms", board::audio::OUT_EMPTY_LAST_MS.load(core::sync::atomic::Ordering::Relaxed), board::audio::OUT_WAKE_LAT_MAX_US.swap(0, core::sync::atomic::Ordering::Relaxed), board::audio::OUT_WAKE_LAT_MAX_AT_MS.load(core::sync::atomic::Ordering::Relaxed));
        port_line!("dac dma (ch0 ctrl/count/read, ch1 ctrl/count/read, inte1, ints1, filled, armed, done, late irqs, empty irqs): {:08x}", board::audio::out_debug());
        port_line!("stream port: blocks dropped past the pending slots {}", osrf_stream::phy::PENDING_DROPPED.load(core::sync::atomic::Ordering::Relaxed));
        port_line!("stream port: PIO stalls {}", RX_PIO_STALLS.load(core::sync::atomic::Ordering::Relaxed));
        let (ls, ln) = (osrf_app_audio_link::PACK_LEAD_SUM.swap(0, core::sync::atomic::Ordering::Relaxed), osrf_app_audio_link::PACK_LEAD_N.swap(0, core::sync::atomic::Ordering::Relaxed).max(1));
        port_line!("lead per 20 s: mean {} /100 blocks over {} steps; post-header low point {} from depth; sink's worst margin over 10 s {} periods", ls * 100 / ln, ln, osrf_app_audio_link::PACK_LEAD_MIN_ERROR.load(core::sync::atomic::Ordering::Relaxed), MARGIN_WORST.load(core::sync::atomic::Ordering::Relaxed));
        {
            use core::sync::atomic::Ordering::Relaxed;
            use osrf_audio_runtime::{DAC_TAKE_AGE_MAX, DAC_TAKE_AGE_MIN, DAC_TAKE_AGE_N, DAC_TAKE_AGE_SUM};
            let us = |cyc: u32| cyc / (board::SYS_HZ / 1_000_000);
            let n = DAC_TAKE_AGE_N.swap(0, Relaxed).max(1);
            let mean = us(((DAC_TAKE_AGE_SUM.swap(0, Relaxed) as u64 * 16) / n as u64) as u32);
            let tail = board::audio::TAKE_TO_START_FRAMES as u32 * 1_000_000 / 48_000;
            let ma = |k: usize| { let v = osrf_audio_runtime::MISS_AGE[k].load(Relaxed); (v >> 20, us(v & 0xF_FFFF)) };
            port_line!("last timing misses (period mod 3000, us since the block arrived): {} {} {} {} of {}", ma(0), ma(1), ma(2), ma(3), osrf_audio_runtime::MISS_AGE_N.load(Relaxed));
            port_line!("longest take was at period {} mod 3000 (control {})", osrf_audio_runtime::AD_TAKE_MAX_AT.load(Relaxed) & 0xFFFF, osrf_audio_runtime::AD_TAKE_MAX_AT.load(Relaxed) >> 16);
            port_line!("arrival to DAC per 20 s: taken at mean {} us (least {}, most {}) over {} blocks; + {} us take-to-start = {} us to the first sample; worst slack over 10 s {} us (target {})", mean, us(DAC_TAKE_AGE_MIN.swap(u32::MAX, Relaxed)), us(DAC_TAKE_AGE_MAX.swap(0, Relaxed)), n, tail, mean + tail, SLACK_WORST_US.load(Relaxed), PACK_SLACK_TARGET_US);
            {
                use osrf_audio_runtime::{DAC_TAKE_AGE_BY_QUARTER as Q, DAC_TAKE_AGE_BY_QUARTER_N as QN};
                let q = |k: usize| { let n = QN[k].swap(0, Relaxed).max(1); us(((Q[k].swap(0, Relaxed) as u64 * 16) / n as u64) as u32) };
                port_line!("take age by quarter of the beacon second (us): {} {} {} {}", q(0), q(1), q(2), q(3));
            }
            {
                use osrf_audio_runtime::{GROUP_LEAD_N as GN, GROUP_LEAD_SUM as GS, PARTIALS};
                let lead = |k: usize| { let n = GN[k].swap(0, Relaxed); (us(((GS[k].swap(0, Relaxed) as u64 * 16) / n.max(1) as u64) as u32), n) };
                let (l0, n0) = lead(0);
                let (l3, n3) = lead(1);
                port_line!("groups per 20 s: our mix's group 0 whole {} us before its block's arrival ({} blocks), group 3 {} us ({}); {} partial blocks", l0, n0, l3, n3, PARTIALS.swap(0, Relaxed));
                use osrf_audio_runtime::{STREAM_BLOCKS, STREAM_LATE_GROUPS, STREAM_PART_TAKES, STREAM_REDOS};
                use osrf_app_audio_link::{DECODER_REDOS, DECODER_SNAPSHOTS, DECODER_SNAPSHOT_CYCLES};
                let snaps = DECODER_SNAPSHOTS.swap(0, Relaxed);
                let sk = |k: usize| osrf_audio_runtime::STREAM_SKIP[k].swap(0, Relaxed);
                port_line!("streaming skips per 20 s (not next, last lost, plc busy, no room, receiver): {} {} {} {} {}", sk(0), sk(1), sk(2), sk(3), sk(4));
                let sl = |k: usize| { let v = osrf_audio_runtime::STREAM_SKIP_LAST[k].load(Relaxed); ((v >> 16) as i16, v & 0xFFFF) };
                port_line!("last not-next skips (period - cursor, bits): {} {} {} {}", sl(0), sl(1), sl(2), sl(3));
                port_line!("streaming per 20 s: {} blocks arrived whole without being streamed; radio held back {} partials", osrf_audio_runtime::STREAM_WHOLE_ONLY.swap(0, Relaxed), osrf_audio_runtime::STREAM_RADIO_HELD.swap(0, Relaxed));
                let wl = |k: usize| { let v = osrf_audio_runtime::STREAM_WHOLE_ONLY_LAST[k].load(Relaxed); (v >> 16, (v >> 3) & 0x1FFF, v & 7) };
                {
                    use osrf_audio_runtime::{STREAM_EV, STREAM_EV_FROZEN, STREAM_EV_LEN, STREAM_EV_N};
                    static PRINTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
                    if STREAM_EV_FROZEN.load(Relaxed) && !PRINTED.swap(true, Relaxed) {
                        let n = STREAM_EV_N.load(Relaxed) as usize;
                        let c0 = STREAM_EV[n % STREAM_EV_LEN][0].load(Relaxed);
                        for i in 0..STREAM_EV_LEN {
                            let e = &STREAM_EV[(n + i) % STREAM_EV_LEN];
                            let (us, kd, p, cs) = (e[0].load(Relaxed).wrapping_sub(c0) / MHZ, e[1].load(Relaxed), e[2].load(Relaxed), e[3].load(Relaxed));
                            port_line!("stream ev {}: {} us kind {} period {} detail {} cursor {} stream {}", i, us, kd >> 24, p, kd & 0xFF_FFFF, cs >> 16, cs & 0xFFFF);
                        }
                    }
                }
                {
                    use osrf_audio_runtime::{BEACON_CYCLES as B, STREAM_WHOLE_ONLY_PHASE as P};
                    let h: [u32; 25] = core::array::from_fn(|i| P[i].swap(0, Relaxed));
                    port_line!("whole-only by header-cycle phase (30-period bins of 750): {}; {} during or within 10 ms of a codec trim write; beacon handling most {} us, mean {} us over {}",
                        h, osrf_audio_runtime::STREAM_WHOLE_ONLY_NEAR_BUS.swap(0, Relaxed),
                        B[0].swap(0, Relaxed) / MHZ, B[1].swap(0, Relaxed) / MHZ / B[2].load(Relaxed).max(1), B[2].swap(0, Relaxed));
                }
                {
                    use osrf_audio_runtime::{SLACK_HIST as H, SLACK_MIN_BY_KIND as M};
                    for (k, name) in [(0usize, "streamed"), (1, "whole")] {
                        let h: [u32; 12] = core::array::from_fn(|i| H[k][i].swap(0, Relaxed));
                        let m = M[k].swap(i32::MAX, Relaxed);
                        port_line!("sink slack per 20 s, {} entries (50 us bins): {}; least {} us", name, h, if m == i32::MAX { -1 } else { m / MHZ as i32 });
                    }
                    {
                        use osrf_audio_runtime::{AIR_TO_TAKE_NONE as AN, AIR_TO_TAKE_US as A};
                        let (sum, n) = (A[0].swap(0, Relaxed), A[1].swap(0, Relaxed));
                        let (lo, hi) = (A[2].swap(u32::MAX, Relaxed), A[3].swap(0, Relaxed));
                        port_line!("air (block's last bit) to DAC take per 20 s: mean {} us (least {}, most {}) over {}; + 166 us take-to-start = {} us to the first sample; {} taken before their last bit was handed up",
                            sum / n.max(1), lo, hi, n, sum / n.max(1) + 166, AN.swap(0, Relaxed));
                    }
                    {
                        use osrf_audio_runtime::{STAGE_LOW as L, STAGE_SUM_US as S};
                        let n = S[3].swap(0, Relaxed).max(1);
                        let (a, b, c) = (S[0].swap(0, Relaxed) / n, S[1].swap(0, Relaxed) / n, S[2].swap(0, Relaxed) / n);
                        let l = |k: usize| (L[k][0].load(Relaxed) % 100_000, L[k][1].load(Relaxed), L[k][2].load(Relaxed), L[k][3].load(Relaxed), L[k][4].load(Relaxed));
                        port_line!("block stages per 20 s, mean us: radio to task {}, task to decode submit {}, submit to link {} over {}; last low-slack (period, radio-task, task-submit, submit-link, slack): {} {} {} {} {} {} {} {}",
                            a, b, c, n, l(0), l(1), l(2), l(3), l(4), l(5), l(6), l(7));
                    }
                    let n = |i: usize| osrf_audio_runtime::SLACK_LOW_NEAR_LOG[i].swap(0, Relaxed);
                    port_line!("sink slack under 250 us: {} within 1 ms of a stats line, of {}", n(0), n(1));
                    let m = |i: usize| osrf_audio_runtime::MISS_NEAR_LOG[i].swap(0, Relaxed);
                    port_line!("sink timing misses: {} within 2 ms of a stats line, of {}", m(0), m(1));
                    use osrf_audio_runtime::{WHOLE_ENTRY_LAST as WL, WHOLE_ENTRY_N as WN};
                    let w = |i: usize| { let v = WL[i].load(Relaxed); (v >> 16, (v >> 8) & 1, (v >> 4) & 0xF, v & 1) };
                    port_line!("link entries made by a whole block per 20 s: {} after streaming started, {} not; last (period, started, first, lost): {} {} {} {} {} {} {} {}",
                        WN[0].swap(0, Relaxed), WN[1].swap(0, Relaxed), w(0), w(1), w(2), w(3), w(4), w(5), w(6), w(7));
                }
                {
                    static PRINTED_TRIM: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
                    if TRIM_TRACE_N.load(Relaxed) as usize >= 240 && !PRINTED_TRIM.swap(true, Relaxed) {
                        // SAFETY: the trim task stopped writing it once full
                        let t = unsafe { &*core::ptr::addr_of!(TRIM_TRACE) };
                        for c in 0..30 {
                            let r = |i: usize| t[c * 8 + i];
                            port_line!("trim trace {}: {} {} {} {} {} {} {} {}", c * 8, r(0), r(1), r(2), r(3), r(4), r(5), r(6), r(7));
                        }
                    }
                }
                port_line!("last whole-only (period, partial bits seen, reason 0 none 1 cursor 2 room 3 receiver 4 no group 5 streamed): {} {} {} {} {} {} {} {}", wl(0), wl(1), wl(2), wl(3), wl(4), wl(5), wl(6), wl(7));
                port_line!("pipelining per 20 s: {} blocks streamed before the block ahead was checked, {} decoded again after that block's redo",
                    osrf_audio_runtime::STREAM_PIPELINED.swap(0, Relaxed), osrf_audio_runtime::STREAM_CASCADES.swap(0, Relaxed));
                {
                    let n = osrf_app_audio_link::DECODER_CHECK_N.swap(0, Relaxed);
                    port_line!("checks on the decoder core per 20 s: {} ({} us each)", n, osrf_app_audio_link::DECODER_CHECK_CYCLES.swap(0, Relaxed) / n.max(1) / MHZ);
                }
                {
                    let w = |k: usize| { let v = osrf_audio_runtime::REDO_WHY[k].load(Relaxed); (v >> 24, (v >> 16) & 0xFF, (v >> 8) & 0xFF, v & 0xFF) };
                    port_line!("last redos (side info differed, first group, how 1 check concealed 2 spec concealed 3 differ, groups speculated): {} {} {} {} {} {} {} {} of {}", w(0), w(1), w(2), w(3), w(4), w(5), w(6), w(7), osrf_audio_runtime::REDO_WHY_N.load(Relaxed));
                }
                port_line!("streaming per 20 s: {} blocks streamed, {} taken by the DAC in part, {} redone ({} on the decoder core), {} late groups; state copy {} cycles each over {}", STREAM_BLOCKS.swap(0, Relaxed), STREAM_PART_TAKES.swap(0, Relaxed), STREAM_REDOS.swap(0, Relaxed), DECODER_REDOS.swap(0, Relaxed), STREAM_LATE_GROUPS.swap(0, Relaxed), DECODER_SNAPSHOT_CYCLES.swap(0, Relaxed) / snaps.max(1), snaps);
            }
            {
                use osrf_audio_runtime::{RX_AIR_MAX, RX_AIR_MIN, RX_AIR_N, RX_AIR_TO_PHY_SUM, RX_AIR_TO_TASK_SUM};
                let n = RX_AIR_N.swap(0, Relaxed).max(1);
                let task = us(((RX_AIR_TO_TASK_SUM.swap(0, Relaxed) as u64 * 16) / n as u64) as u32);
                let phy = us(((RX_AIR_TO_PHY_SUM.swap(0, Relaxed) as u64 * 16) / n as u64) as u32);
                port_line!("air to audio task per 20 s: a block's last bit off the radio to its arrival mean {} us (least {}, most {}) over {} blocks = to the phy handing it up {} (port ring + read + deframe) + to the audio task {}", task, us(RX_AIR_MIN.swap(u32::MAX, Relaxed)), us(RX_AIR_MAX.swap(0, Relaxed)), n, phy, task.saturating_sub(phy));
            }
        }
        port_line!("dac trim: {} ppm demanded, lead error {} blocks; PLL read-back mismatches {}; output stall recoveries {} (last at {} ms)", DAC_TRIM_PPM.load(core::sync::atomic::Ordering::Relaxed), osrf_app_audio_link::PACK_LEAD_ERROR.load(core::sync::atomic::Ordering::Relaxed), TRIM_MISMATCHES.load(core::sync::atomic::Ordering::Relaxed), board::audio::OUT_RECOVERIES.load(core::sync::atomic::Ordering::Relaxed), board::audio::OUT_RECOVERY_LAST_MS.load(core::sync::atomic::Ordering::Relaxed));
        port_line!("stream port: longest SPI command from the receive path {} us (kind {}: 1 rssi, 2 int status)", osrf_phy_si446x_stream::SPI_MAX_CYCLES.swap(0, core::sync::atomic::Ordering::Relaxed) / (board::SYS_HZ / 1_000_000), osrf_phy_si446x_stream::SPI_MAX_KIND.load(core::sync::atomic::Ordering::Relaxed));
        port_line!("ui: {} frames, longest render {} us, longest flush {} us", UI_FRAMES.swap(0, core::sync::atomic::Ordering::Relaxed), UI_RENDER_MAX_US.swap(0, core::sync::atomic::Ordering::Relaxed), UI_FLUSH_MAX_US.swap(0, core::sync::atomic::Ordering::Relaxed));
        {
            use core::sync::atomic::Ordering::Relaxed;
            let mut bits = [0u32; 24];
            for (k, a) in osrf_phy_si446x_stream::HOLE_CYCLE_BITS.iter().enumerate() { bits[k] = a.load(Relaxed); }
            port_line!("stream port: {} hole cycles of {}; last hole cycle sync bitmap (period 0 = bit 0 of word 0, interval {}): {:?}",
                osrf_phy_si446x_stream::HOLE_CYCLES.load(Relaxed), osrf_phy_si446x_stream::CYCLES.load(Relaxed), osrf_stream::phy::DUAL.ph_header.interval(), bits);
        }
        {
            use core::sync::atomic::Ordering::Relaxed;
            port_line!("stream port: headers with a sync {} without {} (last status ph/modem/chip {=u32:#08x})",
                osrf_phy_si446x_stream::HEADERS_SYNCED.load(Relaxed), osrf_phy_si446x_stream::HEADERS_UNSYNCED.load(Relaxed), osrf_phy_si446x_stream::LAST_UNSYNCED_STATUS.load(Relaxed));
        }
        {
            use core::sync::atomic::Ordering::Relaxed;
            let e = |k: usize, i: usize| osrf_phy_si446x_stream::PH_EVENTS[k][i].load(Relaxed);
            port_line!("stream port: {} packet-handler events; last (period mod 750, ph<<8|chip): ({}, {=u32:#06x}) ({}, {=u32:#06x}) ({}, {=u32:#06x}) ({}, {=u32:#06x}) ({}, {=u32:#06x}) ({}, {=u32:#06x}) ({}, {=u32:#06x}) ({}, {=u32:#06x})",
                osrf_phy_si446x_stream::PH_EVENT_COUNT.load(Relaxed), e(0,0), e(0,1), e(1,0), e(1,1), e(2,0), e(2,1), e(3,0), e(3,1), e(4,0), e(4,1), e(5,0), e(5,1), e(6,0), e(6,1), e(7,0), e(7,1));
        }
        {
            use core::sync::atomic::Ordering::Relaxed;
            let g = |k: usize, i: usize| osrf_phy_si446x_stream::RX_LONG_GAPS[k][i].load(Relaxed);
            port_line!("stream port: {} gaps over 20 ms; last (period mod 3000, gap in 100 us): ({}, {}) ({}, {}) ({}, {}) ({}, {}) ({}, {}) ({}, {}) ({}, {}) ({}, {})",
                osrf_phy_si446x_stream::RX_LONG_GAP_COUNT.load(Relaxed), g(0,0), g(0,1), g(1,0), g(1,1), g(2,0), g(2,1), g(3,0), g(3,1), g(4,0), g(4,1), g(5,0), g(5,1), g(6,0), g(6,1), g(7,0), g(7,1));
            port_line!("stream port: longest gap between rx returns {} us, ending at period {} mod 3000",
                osrf_phy_si446x_stream::RX_GAP_MAX_CYCLES.swap(0, Relaxed) / (board::SYS_HZ / 1_000_000),
                osrf_phy_si446x_stream::RX_GAP_MAX_AT.load(Relaxed));
        }
        {
            use core::sync::atomic::Ordering::Relaxed;
            let n = osrf_phy_si446x_stream::HEADER_TRACE_LEN.load(Relaxed) as usize;
            if n >= 48 {
                let mut buf = [0u32; 48];
                for (k, a) in osrf_phy_si446x_stream::HEADER_TRACE.iter().enumerate() { buf[k] = a.load(Relaxed); }
                port_line!("header trace (period mod 750 + 1, bit 15 = sync ok): {:?}", buf);
                osrf_phy_si446x_stream::HEADER_TRACE_LEN.store(0, Relaxed);
            }
        }
        port_line!("stream port: ring dropped {} words, shed {} times, fill now {} words", RX_RING_DROPPED.load(core::sync::atomic::Ordering::Relaxed), RX_RING_SHED.load(core::sync::atomic::Ordering::Relaxed), rx_ring_fill());
        {
            let r = board::direct::ring_dma_regs(RX_DMA_CH.load(core::sync::atomic::Ordering::Relaxed));
            port_line!("stream port: ring dma ch {}: ctrl {=u32:#010x} read {=u32:#010x} write {=u32:#010x} count {=u32:#010x}; pio1 fstat {=u32:#010x} fdebug {=u32:#010x}; ring base {=u32:#010x}",
                RX_DMA_CH.load(core::sync::atomic::Ordering::Relaxed), r[0], r[1], r[2], r[3], r[4], r[5], RX_RING.base() as u32);
        }
        {
            use core::sync::atomic::Ordering::Relaxed;
            let j = |k: usize, i: usize| osrf_phy_si446x_stream::LAST_JUMPS[k][i].load(Relaxed);
            {
                let reads = osrf_stream::phy::RX_READS.swap(0, Relaxed).max(1);
                let rets = osrf_phy_si446x_stream::RX_RETURNS.load(Relaxed).max(1);
                port_line!("stream port: radio task cpu: deframer {} cycles per port read ({} reads), adapter bookkeeping {} cycles per block",
                    osrf_stream::phy::RX_CPU_CYCLES.swap(0, Relaxed) / reads, reads,
                    osrf_phy_si446x_stream::RX_POST_CYCLES.swap(0, Relaxed) / (rets / 1).max(1));
                // the whole radio task's CPU, and where it goes, per 20 s (cycles / 1000)
                let k = |a: &core::sync::atomic::AtomicU32| a.swap(0, Relaxed) / 1000;
                port_line!("radio task cpu per 20 s (kcycles): task {} in {} polls; deframing {} pop {}, ring polls {} costing {}, phy post-processing {}, enter {}; deliver {}; loop bookkeeping {}",
                    k(&osrf_app_audio_link::RADIO_POLL_CYCLES), osrf_app_audio_link::RADIO_POLLS.swap(0, Relaxed),
                    k(&osrf_stream::phy::RX_CPU_CYCLES), k(&osrf_stream::phy::RX_POP_CYCLES), RX_READ_POLLS.swap(0, Relaxed), k(&RX_READ_POLL_CYCLES),
                    k(&osrf_phy_si446x_stream::RX_POST_CYCLES), k(&osrf_phy_si446x_stream::RX_ENTER_CYCLES),
                    k(&osrf_audio_runtime::RX_DELIVER_CYCLES), k(&osrf_app_audio_link::RADIO_LOOP_CYCLES));
                {
                    use osrf_app_audio_link::{RADIO_STEP_KIND_CYCLES as C, RADIO_STEP_KIND_N as N};
                    port_line!("radio steps per 20 s (kcycles, count): partial {} in {}, frame {} in {}, error {} in {}",
                        k(&C[0]), N[0].swap(0, Relaxed), k(&C[1]), N[1].swap(0, Relaxed), k(&C[2]), N[2].swap(0, Relaxed));
                    port_line!("radio step pieces per 20 s (kcycles): inner phy {} in {} polls ({} for partials), partial sends {}",
                        k(&osrf_phy_si446x_stream::RX_INNER_CYCLES), osrf_phy_si446x_stream::RX_INNER_POLLS.swap(0, Relaxed),
                        k(&osrf_phy_si446x_stream::RX_INNER_PARTIAL_CYCLES), k(&osrf_audio_runtime::RX_PARTIAL_SEND_CYCLES));
                }
                port_line!("audio step pieces per 20 s (kcycles): drain {} take {} collect {} in {} polls, plc {} probes {} send {} in {} polls; pump executor {} in {} runs; DAC isr {} in {} blocks; loop outside the step {}",
                    k(&osrf_audio_runtime::STEP_DRAIN_CYCLES), k(&osrf_audio_runtime::STEP_TAKE_CYCLES), k(&osrf_audio_runtime::STEP_COLLECT_CYCLES), osrf_audio_runtime::STEP_COLLECT_POLLS.swap(0, Relaxed),
                    k(&osrf_audio_runtime::STEP_PLC_CYCLES), k(&osrf_audio_runtime::STEP_PROBE_CYCLES), k(&osrf_audio_runtime::STEP_SEND_CYCLES), osrf_audio_runtime::STEP_SEND_POLLS.swap(0, Relaxed),
                    k(&P0_CYCLES), P0_RUNS.swap(0, Relaxed), k(&board::audio::OUT_ISR_CYCLES), board::audio::OUT_BLOCKS.swap(0, Relaxed), k(&osrf_app_audio_link::LOOP_CYCLES));
                port_line!("arrival-driven per 20 s: {} arrival events, {} blocks decoded ahead, {} handed over late (lost or after due), {} cursor restarts, {} dropped past, {} out of step",
                    osrf_audio_runtime::AD_ARRIVALS.swap(0, Relaxed), osrf_audio_runtime::AD_AHEAD.swap(0, Relaxed), osrf_audio_runtime::AD_LATE.swap(0, Relaxed), osrf_audio_runtime::AD_RESTARTS.swap(0, Relaxed), osrf_audio_runtime::AD_DROPPED.swap(0, Relaxed), osrf_audio_runtime::AD_OUT_OF_STEP.load(Relaxed));
                {
                    let t = |k: usize, i: usize| osrf_audio_runtime::AD_TRACE[k][i].load(Relaxed);
                    port_line!("arrival-driven trace (kind 1 restart behind, 2 far ahead, 3 late lost, 4 late present; period, oldest, cursor, newest), {} so far: {} {} {} {} {} | {} {} {} {} {} | {} {} {} {} {} | {} {} {} {} {} | {} {} {} {} {} | {} {} {} {} {} | {} {} {} {} {} | {} {} {} {} {}",
                        osrf_audio_runtime::AD_TRACE_N.load(Relaxed),
                        t(0,0),t(0,1),t(0,2),t(0,3),t(0,4), t(1,0),t(1,1),t(1,2),t(1,3),t(1,4), t(2,0),t(2,1),t(2,2),t(2,3),t(2,4), t(3,0),t(3,1),t(3,2),t(3,3),t(3,4),
                        t(4,0),t(4,1),t(4,2),t(4,3),t(4,4), t(5,0),t(5,1),t(5,2),t(5,3),t(5,4), t(6,0),t(6,1),t(6,2),t(6,3),t(6,4), t(7,0),t(7,1),t(7,2),t(7,3),t(7,4));
                }
                {
                    let l = |i: usize| osrf_audio_runtime::AD_LAG_BY_STATE[i].swap(0, Relaxed);
                    port_line!("reader reads that found >100 words waiting, by what the audio step was in (select, arrivals, decode-ahead, handover, collect, write): {} {} {} {} {} {}", l(0), l(1), l(2), l(3), l(4), l(5));
                }
                {
                    let d = &osrf_app_audio_link::PACK_DAC;
                    port_line!("sink side per 20 s: {} blocks written, {} periods due but not queued (concealed), {} queue entries dropped as older, {} writes before anything arrived, {} sink errors; executor {} kcycles in {} runs; concealment: {} losses, {} blocks filled, last pitch lag {}",
                        d.blocks.swap(0, Relaxed), d.concealed.swap(0, Relaxed), d.dropped.swap(0, Relaxed), d.waiting.swap(0, Relaxed), d.sink_errors.load(Relaxed), k(&P2_CYCLES), P2_RUNS.swap(0, Relaxed),
                        osrf_app_audio_link::DAC_PLC[0].load(Relaxed), osrf_app_audio_link::DAC_PLC[1].load(Relaxed), osrf_app_audio_link::DAC_PLC[2].load(Relaxed));
                }
                {
                    // the last 20 s, oldest first: RSSI (dBm; -200 = no sample that second) and
                    // periods concealed, per second
                    const N: usize = osrf_phy_si446x_stream::TRACE_SECONDS;
                    let now = embassy_time::Instant::now().as_secs() as usize;
                    let mut dbm = [0i16; 20];
                    let mut con = [0u16; 20];
                    for k in 0..20 {
                        let s = now + N - 19 + k;
                        dbm[k] = (osrf_phy_si446x_stream::RSSI_RING[s % N].load(Relaxed) & 0xFF) as i16 - 200;
                        con[k] = osrf_app_audio_link::CONCEALED_RING[s % N].load(Relaxed);
                    }
                    port_line!("last 20 s per second: rssi {:?} lost {:?}", dbm, con);
                }
                {
                    use board::audio::{OUT_READY_LAT_MAX_US, OUT_READY_LAT_SUM_US, OUT_READY_WAITS};
                    let n = OUT_READY_WAITS.swap(0, Relaxed).max(1);
                    port_line!("sink ready(): completion-to-return max {} us, mean {} us over {} waits; sink-side steps {}", OUT_READY_LAT_MAX_US.swap(0, Relaxed), OUT_READY_LAT_SUM_US.swap(0, Relaxed) / n, n, osrf_audio_runtime::DAC_SIDE_STEPS.swap(0, Relaxed));
                }
                {
                    let m = |i: usize| osrf_audio_runtime::DAC_SIDE_MISS_PHASE[i].swap(0, Relaxed);
                    port_line!("sink-side misses by header-cycle phase (8 x 94 periods): {} {} {} {} {} {} {} {}", m(0), m(1), m(2), m(3), m(4), m(5), m(6), m(7));
                    port_line!("thread executor held: longest {} us at {} ms; holds over 300 us {}, over 600 us {} (last at {} ms), over 1 ms {}; last trim write at {} ms", HOLD_MAX_US.swap(0, Relaxed), HOLD_MAX_AT_MS.load(Relaxed), HOLD_OVER_300.swap(0, Relaxed), HOLD_OVER_600.swap(0, Relaxed), HOLD_LAST_600_AT_MS.load(Relaxed), HOLD_OVER_1MS.swap(0, Relaxed), TRIM_LAST_WRITE_MS.load(Relaxed));
                    port_line!("periods left out of the audio per 20 s: arrival side {}, sink side {}; longest arrival handling {} us, longest take {} us, longest decode-ahead pass {} us wall, {} control events",
                        osrf_audio_runtime::AD_SKIPPED.swap(0, Relaxed), osrf_audio_runtime::DAC_SIDE_SKIPPED.swap(0, Relaxed),
                        osrf_audio_runtime::AD_ONBLOCK_MAX.swap(0, Relaxed) / MHZ, osrf_audio_runtime::AD_TAKE_MAX.swap(0, Relaxed) / MHZ, osrf_audio_runtime::AD_AHEAD_WALL_MAX.swap(0, Relaxed) / MHZ, osrf_audio_runtime::AD_EVENTS.swap(0, Relaxed));
                    {
                        // miss bursts, oldest first: absolute period, its place in the beacon (3000),
                        // labels (30 000) and header (750) cycles, length, time
                        let n = osrf_audio_runtime::DAC_MISS_BURSTS_N.load(Relaxed);
                        let b = |k: u32, i: usize| osrf_audio_runtime::DAC_MISS_BURSTS[(k % 16) as usize][i].load(Relaxed);
                        let first = n.saturating_sub(8);
                        for k in first..n {
                            let p = b(k, 0);
                            port_line!("miss burst {}: period {} (mod 750 {}, mod 3000 {}, mod 30000 {}), {} periods", k, p, p % 750, p % 3000, p % 30000, b(k, 1));
                        }
                    }
                    let t = |k: usize, i: usize| osrf_audio_runtime::DAC_SIDE_MISS_LAST[k][i].load(Relaxed);
                    port_line!("last misses (period due mod 750, queue head - due, queue len, newest - due): ({}, {}, {}, {}) ({}, {}, {}, {}) ({}, {}, {}, {}) ({}, {}, {}, {})",
                        t(0,0) % 750, t(0,1).wrapping_sub(t(0,0)) as i32, t(0,2), t(0,3).wrapping_sub(t(0,0)) as i32,
                        t(1,0) % 750, t(1,1).wrapping_sub(t(1,0)) as i32, t(1,2), t(1,3).wrapping_sub(t(1,0)) as i32,
                        t(2,0) % 750, t(2,1).wrapping_sub(t(2,0)) as i32, t(2,2), t(2,3).wrapping_sub(t(2,0)) as i32,
                        t(3,0) % 750, t(3,1).wrapping_sub(t(3,0)) as i32, t(3,2), t(3,3).wrapping_sub(t(3,0)) as i32);
                }
                port_line!("decode ring: submitted {} done {} collected {} mode request {}", osrf_app_audio_link::decode_ring_counters()[0], osrf_app_audio_link::decode_ring_counters()[1], osrf_app_audio_link::decode_ring_counters()[2], osrf_app_audio_link::decode_ring_counters()[3]);
                port_line!("audio task cpu per 20 s (kcycles): {} in {} polls ({} waits for the decoder core); port-read wall {}",
                    k(&osrf_app_audio_link::AUDIO_POLL_CYCLES), osrf_app_audio_link::AUDIO_POLLS.swap(0, Relaxed), osrf_app_audio_link::DECODE_WAITS.swap(0, Relaxed),
                    k(&osrf_stream::phy::RX_PORT_WALL_CYCLES));
            }
            // OSRF_PACK_TRACE=1 at build: the five-minute trace rows too.  Off by default: their
            // ten long lines made the burst 1.5 ms and starved the DAC every 20 s (2026-09-28)
            if matches!(option_env!("OSRF_PACK_TRACE"), Some("1")) {
                // the five-minute trace, oldest first, ending at this second, in 60 s rows;
                // a second without an RSSI sample shows -200 (unlocked, or the window missed)
                const N: usize = osrf_phy_si446x_stream::TRACE_SECONDS;
                let now = embassy_time::Instant::now().as_secs() as usize;
                for row in 0..N / 60 {
                    let mut dbm = [0i16; 60];
                    let mut unl = [0u16; 60];
                    let mut con = [0u16; 60];
                    for k in 0..60 {
                        // (now + 1 + j) mod N is the slot of second now + 1 - N + j: no underflow
                        let s = now + 1 + row * 60 + k;
                        let v = osrf_phy_si446x_stream::RSSI_RING[s % N].load(Relaxed);
                        dbm[k] = (v & 0xFF) as i16 - 200;
                        unl[k] = (v >> 16) as u16;
                        con[k] = osrf_app_audio_link::CONCEALED_RING[s % N].load(Relaxed);
                    }
                    let ago = N - row * 60;
                    port_line!("trace -{}s: rssi {:?}", ago, dbm);
                    port_line!("trace -{}s: unlocks {:?} lost {:?}", ago, unl, con);
                }
            }
            port_line!("stream port: radio GPIO0..3 in RX (1 = low only, 2 = high only, 3 = toggling; data on 0, clock on 1): {=u32:#06x}; raw cfg|level {=u32:#010x}; device state {=u32:#06x} (state << 8 | channel; RX = 8)",
                osrf_phy_si446x_stream::RX_PINS_SEEN.load(Relaxed), osrf_phy_si446x_stream::RX_PINS_RAW.load(Relaxed), osrf_phy_si446x_stream::RX_STATE.load(Relaxed));
            let hs = |k: usize, i: usize| osrf_phy_si446x_stream::HOLE_STARTS[k][i].load(Relaxed) & 0xFFFF;
            let hc = |k: usize| osrf_phy_si446x_stream::HOLE_STARTS[k][0].load(Relaxed) >> 16;
            port_line!("stream port: last holes (cycle mod 8: start..end mod interval): {}:{}..{} {}:{}..{} {}:{}..{} {}:{}..{} {}:{}..{} {}:{}..{} {}:{}..{} {}:{}..{}",
                hc(0), hs(0,0), hs(0,1), hc(1), hs(1,0), hs(1,1), hc(2), hs(2,0), hs(2,1), hc(3), hs(3,0), hs(3,1), hc(4), hs(4,0), hs(4,1), hc(5), hs(5,0), hs(5,1), hc(6), hs(6,0), hs(6,1), hc(7), hs(7,0), hs(7,1));
            let r = |k: usize, i: usize| osrf_phy_si446x_stream::LAST_REARMS[k][i].load(Relaxed);
            port_line!("stream port: last re-arms (period mod 750, lag blocks): ({}, {}) ({}, {}) ({}, {}) ({}, {}); slowest START_RX {} us", r(0,0), r(0,1), r(1,0), r(1,1), r(2,0), r(2,1), r(3,0), r(3,1), osrf_phy_si446x_stream::REARM_CYCLES_MAX.swap(0, Relaxed) / (board::SYS_HZ / 1_000_000));
            port_line!("stream port: period jumps {}; last (prev -> new, sync ok): ({} -> {}, {}) ({} -> {}, {}) ({} -> {}, {}) ({} -> {}, {})",
                osrf_phy_si446x_stream::PERIOD_JUMPS.load(Relaxed), j(0,0), j(0,1), j(0,2), j(1,0), j(1,1), j(1,2), j(2,0), j(2,1), j(2,2), j(3,0), j(3,1), j(3,2));
        }
        port_line!(
            "stream port: packet handler arms {} re-arms {} (silent-port re-arms {}, of {} tries; stall watch {} ticks, fired {}, zero-word reads {}, reader irq wakes {}); bad sync at header periods {} elsewhere {}",
            osrf_phy_si446x_stream::PH_ARMS.load(core::sync::atomic::Ordering::Relaxed),
            osrf_phy_si446x_stream::PH_REARMS.load(core::sync::atomic::Ordering::Relaxed),
            osrf_phy_si446x_stream::PH_DEAD_REARMS.load(core::sync::atomic::Ordering::Relaxed),
            osrf_phy_si446x_stream::PH_DEAD_REARM_TRIES.load(core::sync::atomic::Ordering::Relaxed),
            RX_STALL_TICKS.load(core::sync::atomic::Ordering::Relaxed),
            RX_STALL_FIRES.load(core::sync::atomic::Ordering::Relaxed),
            RX_READ_ZERO.load(core::sync::atomic::Ordering::Relaxed),
            RX_IRQ_WAKES.load(core::sync::atomic::Ordering::Relaxed),
            osrf_phy_si446x_stream::BAD_SYNC_AT_HEADER.load(core::sync::atomic::Ordering::Relaxed),
            osrf_phy_si446x_stream::BAD_SYNC_ELSEWHERE.load(core::sync::atomic::Ordering::Relaxed)
        );
        PORT_BURST_US.store(burst_t0.elapsed().as_micros() as u32, core::sync::atomic::Ordering::Relaxed);
    }
}

// --- buffered receive port ----------------------------------------------------------------------
// The PIO's receive FIFO is 8 words (256 us at 996 kb/s) and the pack's audio task pauses for
// longer than that (a BCH decode with errors is ~1 ms), which stalled the state machine and lost
// bits: 2026-09-25, read gaps up to 6.6 ms, the deframer never held its grid.  A pump task on the
// high-priority executor drains the PIO into a 4096-word ring (131 ms) and the phy reads from that.

/// The receive ring the DMA fills on its own (see `board::direct::RxRing`), the
/// reader's head into it, and the reader's wake: `PIO1_IRQ_1` on "RX FIFO not empty",
/// armed only while the reader sleeps.
// at the start of RAM (the board's memory.x): in .bss its 16 KB alignment padded the core-0 stack away
#[link_section = ".osrf_rxring"]
static RX_RING: board::direct::RxRing = board::direct::RxRing::new();
static RX_HEAD: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static RX_DMA_CH: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
static RX_RING_WAKER: embassy_sync::waitqueue::AtomicWaker = embassy_sync::waitqueue::AtomicWaker::new();
/// Whether the reader is waiting, and the stall watch's verdict that nothing came for 20 ms.
static RX_RING_WAITING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static RX_RING_STALLED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Bench: stall-watch fires and ticks, zero-word reads handed to the phy, reader wakes.
static RX_STALL_FIRES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static RX_STALL_TICKS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static RX_READ_ZERO: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static RX_IRQ_WAKES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

#[interrupt]
unsafe fn PIO1_IRQ_1() {
    board::direct::rx_irq_disarm();
    RX_IRQ_WAKES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    RX_RING_WAKER.wake();
}

/// Words the DMA has written that the reader has not taken.
fn rx_ring_fill() -> usize {
    let w = board::direct::ring_write_index(RX_DMA_CH.load(core::sync::atomic::Ordering::Relaxed), &RX_RING);
    w.wrapping_sub(RX_HEAD.load(core::sync::atomic::Ordering::Relaxed)) % board::direct::RX_RING_WORDS
}

/// The ring reader's stall watch: a 20 ms tick that wakes a waiting reader with "no words"
/// when the DMA wrote nothing since the last tick.  This replaces a timeout future per port
/// read, whose timer-queue work cost ~2 000 cycles a read (4 % of the core, 2026-09-28).
#[embassy_executor::task]
async fn rx_stall_watch() {
    let mut last = board::direct::ring_write_index(RX_DMA_CH.load(core::sync::atomic::Ordering::Relaxed), &RX_RING);
    loop {
        Timer::after_millis(20).await;
        RX_STALL_TICKS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        let now = board::direct::ring_write_index(RX_DMA_CH.load(core::sync::atomic::Ordering::Relaxed), &RX_RING);
        if now == last && RX_RING_WAITING.load(core::sync::atomic::Ordering::Relaxed) {
            RX_RING_STALLED.store(true, core::sync::atomic::Ordering::Release);
            RX_STALL_FIRES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            RX_RING_WAKER.wake();
        }
        last = now;
    }
}

/// Bench: the ring reader's polls and the cycles inside them.
static RX_READ_POLLS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static RX_READ_POLL_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
fn dwt_cycles() -> u32 {
    unsafe { core::ptr::read_volatile(0xE000_1004 as *const u32) }
}
/// Words dropped: none can be, the DMA overwrites the oldest instead (the reader sheds first).
pub static RX_RING_DROPPED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Times the reader was jumped forward because it fell too far behind the air.
pub static RX_RING_SHED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Times the PIO state machine stalled on a full FIFO (bits lost on the pins).
pub static RX_PIO_STALLS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The phy's side of the ring: the receive port, whose DMA fills the ring.
struct BufferedRx {
    rx: board::direct::DirectRx,
}
impl BufferedRx {
    fn new(mut rx: board::direct::DirectRx) -> Self {
        RX_DMA_CH.store(rx.dma_channel(), core::sync::atomic::Ordering::Relaxed);
        rx.start_ring(&RX_RING);
        interrupt::PIO1_IRQ_1.set_priority(Priority::P0);
        unsafe { interrupt::PIO1_IRQ_1.enable() };
        BufferedRx { rx }
    }
}
impl osrf_stream::phy::BitPort for BufferedRx {
    type Error = board::direct::DirectError;
    async fn write(&mut self, _words: &[u32]) -> Result<(), Self::Error> {
        Err(board::direct::DirectError::WrongDirection)
    }
    fn lag_words(&self) -> usize {
        rx_ring_fill()
    }
    async fn read(&mut self, words: &mut [u32]) -> Result<usize, Self::Error> {
        if words.is_empty() {
            return Ok(0);
        }
        // Not forever: the radio's data clock stops when the packet handler has no signal,
        // and a read that waited for it wedged the pack for good after a walk out of range
        // (2026-09-25).  Zero words back is the phy's cue to re-arm the chip; `rx_stall_watch`
        // says so after 20 ms without words.
        core::future::poll_fn(|cx| {
            let c0 = dwt_cycles();
            RX_READ_POLLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            let ch = RX_DMA_CH.load(core::sync::atomic::Ordering::Relaxed);
            let n = {
                let w = board::direct::ring_write_index(ch, &RX_RING);
                core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
                let mut head = RX_HEAD.load(core::sync::atomic::Ordering::Relaxed);
                let fill = w.wrapping_sub(head) % board::direct::RX_RING_WORDS;
                // Load shedding: a reader more than ~130 blocks (45 ms) behind the air is
                // starving on bad blocks; drop to ~30 blocks so its playout anchor and the
                // packet-handler re-arm stay near the air (the deframer re-acquires in 8 blocks).
                let fill = if fill > 1350 {
                    head = (head + (fill - 310)) % board::direct::RX_RING_WORDS;
                    RX_RING_SHED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    310
                } else {
                    fill
                };
                osrf_audio_runtime::PORT_LAG_MAX_WORDS.fetch_max(fill as u32, core::sync::atomic::Ordering::Relaxed);
                if fill > 100 {
                    let st = osrf_audio_runtime::AD_STATE.load(core::sync::atomic::Ordering::Relaxed) as usize;
                    osrf_audio_runtime::AD_LAG_BY_STATE[st.min(5)].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                }
                let n = words.len().min(fill);
                for (k, wd) in words[..n].iter_mut().enumerate() {
                    *wd = RX_RING.word(head + k);
                }
                if n > 0 {
                    RX_HEAD.store((head + n) % board::direct::RX_RING_WORDS, core::sync::atomic::Ordering::Relaxed);
                }
                n
            };
            let r = if n > 0 {
                RX_RING_WAITING.store(false, core::sync::atomic::Ordering::Relaxed);
                if self.rx.stalled() {
                    RX_PIO_STALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                }
                core::task::Poll::Ready(Ok(n))
            } else if RX_RING_STALLED.swap(false, core::sync::atomic::Ordering::AcqRel) {
                RX_RING_WAITING.store(false, core::sync::atomic::Ordering::Relaxed);
                RX_READ_ZERO.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                core::task::Poll::Ready(Ok(0))
            } else {
                RX_RING_WAITING.store(true, core::sync::atomic::Ordering::Relaxed);
                RX_RING_WAKER.register(cx.waker());
                self.rx.arm_rx_irq();
                // a word may have landed between the check and the arming
                if board::direct::ring_write_index(ch, &RX_RING) != RX_HEAD.load(core::sync::atomic::Ordering::Relaxed) {
                    cx.waker().wake_by_ref();
                }
                core::task::Poll::Pending
            };
            RX_READ_POLL_CYCLES.fetch_add(dwt_cycles().wrapping_sub(c0), core::sync::atomic::Ordering::Relaxed);
            r
        })
        .await
    }
}

/// The pack's UI ↔ audio task link (`ui = "pack"`); unread otherwise.
static PACK_LINK: PackLink = PackLink::new();
/// The rack's (`ui = "rack"`).
static RACK_LINK: RackLink = RackLink::new();
/// 150 KB: lives in BSS, not on the task stack.
#[cfg(osrf_ui)]
static mut FRAMEBUFFER: Framebuffer320x240 = Framebuffer320x240::new_320x240();

/// The display's framebuffer; builds without a display never get here.
fn framebuffer() -> &'static mut Framebuffer320x240 {
    #[cfg(osrf_ui)]
    {
        // SAFETY: the only borrow of FRAMEBUFFER.
        unsafe { &mut *core::ptr::addr_of_mut!(FRAMEBUFFER) }
    }
    #[cfg(not(osrf_ui))]
    {
        unreachable!("no display in this build")
    }
}
static EVENTS: Channel<CriticalSectionRawMutex, JoystickEvent, 8> = Channel::new();

#[embassy_executor::task]
async fn joystick_task(mut js: board::display::Joystick) {
    loop {
        let ev = js.next_event().await;
        EVENTS.send(ev).await;
    }
}

/// The two panel flavours (own SPI bus on the single-radio pack, the
/// shared bus on the diversity pack) behind one surface for the UI loop.
trait Panel {
    async fn init(&mut self);
    async fn flush(&mut self, fb: &mut Framebuffer320x240);
}
impl Panel for board::display::Display {
    async fn init(&mut self) {
        board::display::Display::init(self).await
    }
    async fn flush(&mut self, fb: &mut Framebuffer320x240) {
        board::display::Display::flush(self, fb).await
    }
}
impl Panel for board::display::SharedDisplay {
    async fn init(&mut self) {
        board::display::SharedDisplay::init(self).await
    }
    async fn flush(&mut self, fb: &mut Framebuffer320x240) {
        board::display::SharedDisplay::flush(self, fb).await
    }
}

#[embassy_executor::task]
async fn ui_task(
    role: osrf_ui::Role,
    display: board::display::Display,
    backlight: board::display::Backlight,
    flash: board::storage::Flash,
) -> ! {
    unit_ui(role, display, backlight, flash).await
}

#[embassy_executor::task]
async fn ui_task_shared(
    role: osrf_ui::Role,
    display: board::display::SharedDisplay,
    backlight: board::display::Backlight,
    flash: board::storage::Flash,
) -> ! {
    unit_ui(role, display, backlight, flash).await
}

/// The live UI, pack or rack: the Idle screen and menus of `core/ui`
/// with the audio task's status snapshot behind them, and its commands
/// sent on to it — mix / listen / volume on a pack, sources / link mode
/// on a rack.  Settings start from the profile, then whatever was saved
/// (`osrf_persist`, `board::storage::SETTINGS_RANGE`) overrides it;
/// every change is saved.
async fn unit_ui<D: Panel>(
    role: osrf_ui::Role,
    mut display: D,
    mut backlight: board::display::Backlight,
    mut flash: board::storage::Flash,
) -> ! {
    let range = board::storage::SETTINGS_RANGE;
    display.init().await;
    let fb: &'static mut Framebuffer320x240 = framebuffer();
    let mut renderer = Renderer::new().with_meters(MeterTheme::DEFAULT);
    let mut widgets: WidgetList = WidgetList::new();
    // The rack picks its channel from the carrier's channel-plan table (groups and channels,
    // the profile's `frequency_khz` with no pick); the pack keeps its band-plan menus and only
    // names its frequency with the table (display only).
    let mut state = UiState::with_role_bands(role, BAND_PLANS, LINK.name)
        .with_panel(35, 12)
        .with_chan_table(CHAN_TABLE, role == osrf_ui::Role::Rack, FREQUENCY_HZ / 1000);
    // Boot plan and channel: the profile's frequency if the first plan
    // has it, else that plan's first channel; flash overrides below.
    let boot_plan = BAND_PLANS[0];
    let boot_channel = (0..=max_channel_index(boot_plan))
        .find(|&i| band_plan_channel(boot_plan, i).frequency_khz == FREQUENCY_HZ / 1000)
        .unwrap_or(0);
    let mut settings = Settings {
        mix: LINK.mix as u8,
        listen: LINK.listen,
        band_plan: boot_plan,
        channel: boot_channel,
        ..Settings::default()
    };
    if role == osrf_ui::Role::Rack {
        // Slots and boot routes so the screens are right before the
        // first snapshot lands.
        let mut first: u8 = 0;
        for s in INPUT_SLOTS {
            let mut name = heapless::String::new();
            for c in s.name.chars().take(12) {
                let _ = name.push(c);
            }
            let _ = state.rack.slots.push(osrf_ui::SlotView {
                name,
                channels: s.channels,
                first,
                lock: None,
            });
            first = first.saturating_add(s.channels);
        }
        for (r, boot) in state.rack.routes.iter_mut().zip(ROUTES.iter()) {
            *r = (boot.left, boot.right);
        }
        settings.routes = state.rack.routes;
    }
    // The boot link mode is the profile's first; the menu indexes ALL.
    settings.link_mode = osrf_link_mode::menu_index(LINK.mode()).unwrap_or(0);
    osrf_persist::load_settings(&mut flash, range.clone(), &mut settings).await;
    if !BAND_PLANS.contains(&settings.band_plan) {
        settings.band_plan = boot_plan;
        settings.channel = boot_channel;
    }
    settings.channel = settings.channel.min(max_channel_index(settings.band_plan));
    if state.plan_menus().is_some() {
        // The stored pick, if this build's table still has it; else the profile's frequency.
        settings.chan_pick = osrf_persist::load_chan_pick(&mut flash, range.clone(), 0)
            .await
            .filter(|s| core::ptr::eq(s.table(), CHAN_TABLE))
            .map(|s| (s.group_index(), s.channel_index()));
    }
    retune(role, &state, &settings);
    if role == osrf_ui::Role::Rack {
        state.rack.routes = settings.routes;
        // the router feeds osrf_audio::MAX_MIXES mixes (the UI holds up to eight)
        for (m, r) in settings.routes.iter().enumerate().take(osrf_audio::MAX_MIXES) {
            let _ = RACK_LINK.commands.try_send(RackCommand::Route {
                mix: m as u8,
                left: r.0,
                right: r.1,
            });
        }
        let _ = RACK_LINK
            .commands
            .try_send(RackCommand::LinkMode(settings.link_mode));
    } else {
        let _ = PACK_LINK.commands.try_send(PackCommand::Mix(settings.mix));
        // the mix the user picked, by the rack's id: followed if the operator moved it while
        // the pack was off
        let _ = PACK_LINK.commands.try_send(PackCommand::MixRef(settings.mix_ref));
        let _ = PACK_LINK
            .commands
            .try_send(PackCommand::Listen(settings.listen));
    }
    let keys = osrf_ui::KeyStore::new();
    let status = LinkStatus::default();
    let about = AboutData {
        firmware_version: concat!("v", env!("CARGO_PKG_VERSION")),
        git_hash: "",
        session_id: 0,
        last_panic: None,
    };
    state.audio.mode = osrf_link_mode::id(LINK.mode());
    state.audio.layout = osrf_link_mode::layouts::id(LINK.layout).unwrap_or(0);
    state.audio.latency_us = LINK.mode().latency_us();
    if role == osrf_ui::Role::Rack {
        // A rack knows its own labels.
        for (i, l) in LINK.labels.iter().enumerate().take(state.audio.labels.len()) {
            let b = l.as_bytes();
            let n = b.len().min(state.audio.labels[i].len());
            state.audio.labels[i][..n].copy_from_slice(&b[..n]);
        }
        state.audio.keyed = true;
    }

    osrf_ui::build_screen(&mut state, &settings, &keys, &status, &about, &mut widgets);
    let _ = renderer.render_with(&widgets, &state.scan, &state.rack, fb);
    display.flush(fb).await;
    backlight.set_high();
    // The pack's audio task starts at the UI's volume.
    if role == osrf_ui::Role::Pack {
        let _ = PACK_LINK
            .commands
            .try_send(PackCommand::Volume(settings.volume));
    }

    let mut tick = Ticker::every(Duration::from_millis(250));
    let mut scan_running = false;
    // What the running scan sweeps: a band plan, or (channel-plan rack) a group of the table.
    let mut scan_plan: Option<ScanList> = None;
    loop {
        match select(EVENTS.receive(), tick.next()).await {
            Either::First(ev) => {
                if let Some(cmd) = state.handle_event(&mut settings, &keys, ev) {
                    defmt::info!("ui command: {:?}", cmd);
                    let sent = match cmd {
                        Command::ApplyMix(m) => {
                            osrf_persist::save_mix(&mut flash, range.clone(), m).await;
                            PACK_LINK.commands.try_send(PackCommand::Mix(m)).is_ok()
                        }
                        Command::ApplyListen(l) => {
                            osrf_persist::save_listen(&mut flash, range.clone(), l).await;
                            PACK_LINK.commands.try_send(PackCommand::Listen(l)).is_ok()
                        }
                        Command::ApplyVolume(v) => {
                            osrf_persist::save_volume(&mut flash, range.clone(), v).await;
                            PACK_LINK.commands.try_send(PackCommand::Volume(v)).is_ok()
                        }
                        Command::ApplyRoute { mix, left, right } => {
                            settings.routes[(mix as usize).min(osrf_ui::rack::MAX_MIXES - 1)] = (left, right);
                            osrf_persist::save_routes(&mut flash, range.clone(), &settings.routes)
                                .await;
                            RACK_LINK
                                .commands
                                .try_send(RackCommand::Route { mix, left, right })
                                .is_ok()
                        }
                        Command::ApplyLinkMode(m) => {
                            osrf_persist::save_link_mode(&mut flash, range.clone(), m).await;
                            RACK_LINK
                                .commands
                                .try_send(RackCommand::LinkMode(m))
                                .is_ok()
                        }
                        Command::ApplyChannel(ch) => {
                            osrf_persist::save_channel(&mut flash, range.clone(), ch).await;
                            retune(role, &state, &settings)
                        }
                        Command::ApplyBandPlan(plan) => {
                            osrf_persist::save_band_plan(&mut flash, range.clone(), plan).await;
                            osrf_persist::save_channel(&mut flash, range.clone(), settings.channel)
                                .await;
                            retune(role, &state, &settings)
                        }
                        Command::ApplyPlanChannel { group, channel } => {
                            let pick = osrf_chanplan_tables::select::table_index(
                                CHAN_TABLE.region,
                                CHAN_TABLE.profile,
                            )
                            .and_then(|t| osrf_chanplan_tables::Selection::new(t, group, channel));
                            osrf_persist::save_chan_pick(&mut flash, range.clone(), 0, pick).await;
                            retune(role, &state, &settings)
                        }
                        _ => true,
                    };
                    if !sent {
                        defmt::warn!("ui: audio task busy, command dropped");
                    }
                }
            }
            Either::Second(()) => {}
        }
        // The Scan screen sweeps the current plan on the unit's own
        // receiver (a rack stops transmitting while it does).
        let want_scan = state.screen == ScreenId::Scan;
        let list = match state.plan_menus() {
            Some(_) => ScanList::Group(state.chan_group),
            None => ScanList::Plan(settings.band_plan),
        };
        match (scan_running, want_scan, scan_plan == Some(list)) {
            (false, true, _) | (true, true, false) => {
                let mut freqs = [0u32; osrf_app_audio_link::SCAN_MAX];
                let n = scan_frequencies(list, &mut freqs);
                let scan = if role == osrf_ui::Role::Rack {
                    &RACK_LINK.scan
                } else {
                    &PACK_LINK.scan
                };
                scan.set_frequencies(&freqs[..n]);
                let _ = radio_send(role, RadioCommand::Scan(true), false);
                scan_running = true;
                scan_plan = Some(list);
            }
            (true, false, _) => {
                let _ = radio_send(role, RadioCommand::Scan(false), false);
                scan_running = false;
                scan_plan = None;
            }
            _ => {}
        }
        if scan_running {
            let mut buf = [osrf_ui::SCAN_NO_DATA; osrf_app_audio_link::SCAN_MAX];
            let scan = if role == osrf_ui::Role::Rack {
                &RACK_LINK.scan
            } else {
                &PACK_LINK.scan
            };
            let n = scan.read_results(&mut buf);
            state.apply_scan_pass(&buf[..n]);
        }
        if let Some(s) = PACK_LINK.status.try_take() {
            // the audio task followed the picked mix to another position, or learned its id:
            // keep both, so a power cycle finds the mix again
            if state.apply_audio_status(&mut settings, s) {
                osrf_persist::save_mix(&mut flash, range.clone(), settings.mix).await;
                osrf_persist::save_mix_ref(&mut flash, range.clone(), settings.mix_ref).await;
            }
        }
        if let Some(r) = RACK_LINK.status.try_take() {
            state.rack = r;
        }
        osrf_ui::build_screen(&mut state, &settings, &keys, &status, &about, &mut widgets);
        let t0 = embassy_time::Instant::now();
        let _ = renderer.render_with(&widgets, &state.scan, &state.rack, fb);
        let t1 = embassy_time::Instant::now();
        display.flush(fb).await;
        let t2 = embassy_time::Instant::now();
        UI_RENDER_MAX_US.fetch_max((t1 - t0).as_micros() as u32, core::sync::atomic::Ordering::Relaxed);
        UI_FLUSH_MAX_US.fetch_max((t2 - t1).as_micros() as u32, core::sync::atomic::Ordering::Relaxed);
        UI_FRAMES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
}
/// Bench: the UI's longest render (CPU, on the thread executor with the radio and audio
/// tasks) and flush per stats interval, and frames drawn.
static UI_RENDER_MAX_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static UI_FLUSH_MAX_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static UI_FRAMES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// A list the Scan screen sweeps.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanList {
    /// A band plan's channels.
    Plan(BandPlan),
    /// The channels of a group of [`CHAN_TABLE`] (a rack picking from the table): the channels
    /// the operator can pick on that screen.
    Group(u8),
}

/// The frequencies of a scan list, kHz, channel order.
fn scan_frequencies(list: ScanList, out: &mut [u32; osrf_app_audio_link::SCAN_MAX]) -> usize {
    match list {
        ScanList::Plan(plan) => {
            let n = (max_channel_index(plan) as usize + 1).min(out.len());
            for (i, slot) in out.iter_mut().enumerate().take(n) {
                *slot = band_plan_channel(plan, i as u8).frequency_khz;
            }
            n
        }
        ScanList::Group(g) => {
            let ch = CHAN_TABLE
                .groups
                .get(g as usize)
                .map(|g| g.channels_khz)
                .unwrap_or(&[]);
            let n = ch.len().min(out.len());
            out[..n].copy_from_slice(&ch[..n]);
            n
        }
    }
}

/// Send a radio command to this unit's radio(s): the rack's one, or
/// the pack's branch A and, with `both`, branch B as well (the diversity
/// pack retunes both; only A scans).
fn radio_send(role: osrf_ui::Role, cmd: RadioCommand, both: bool) -> bool {
    if role == osrf_ui::Role::Rack {
        RACK_LINK.radio.try_send(cmd).is_ok()
    } else {
        let a = PACK_LINK.radio[0].try_send(cmd).is_ok();
        if both && DIVERSITY {
            let _ = PACK_LINK.radio[1].try_send(cmd);
        }
        a
    }
}

/// Retune to the settings' channel: the channel-plan pick (else the profile's frequency) on a
/// rack picking from the table, the band-plan channel otherwise.
fn retune(role: osrf_ui::Role, state: &UiState, settings: &Settings) -> bool {
    let khz = if state.plan_menus().is_some() {
        state.plan_frequency_khz(settings)
    } else {
        band_plan_channel(settings.band_plan, settings.channel).frequency_khz
    };
    if role == osrf_ui::Role::Rack {
        RACK_LINK
            .channel_khz
            .store(khz, core::sync::atomic::Ordering::Relaxed);
    } else {
        PACK_LINK
            .channel_khz
            .store(khz, core::sync::atomic::Ordering::Relaxed);
    }
    radio_send(role, RadioCommand::Frequency(khz), true)
}

/// The single-radio pack with its display: the pack board layout
/// (display on SPI0, joystick), the Si4463 in direct mode, the UI task
/// beside the audio tasks.
async fn run_pack_with_ui(spawner: Spawner) -> ! {
    let r = board::resources_pack();
    defmt::info!(
        "OpenStageRF audio pack (UI) — Pico 2; {} MHz; codec MCLK {} Hz",
        FREQUENCY_HZ / 1_000_000,
        r.mclk.get_freq()
    );
    let board::PackResources {
        mut si4463,
        direct,
        codec_i2c,
        i2s,
        display,
        backlight,
        joystick,
        flash,
        ..
    } = r;
    let _ = codec_up(codec_i2c).await;
    spawner.spawn(joystick_task(joystick).unwrap());
    spawner.spawn(ui_task(osrf_ui::Role::Pack, display, backlight, flash).unwrap());
    let board::audio::I2sSlave { mut output, .. } = i2s;
    let mut phy = Si446xStreamPhy::new(&mut si4463, direct.into_rx(), STREAM_CONFIG);
    configure_or_halt(&mut phy, &STREAM_CONFIG).await;
    osrf_app_audio_link::run_pack(&mut phy, &mut output, &LINK, &KEYS, &PACK_LINK).await
}

/// The rack with its display: the same board layout as the UI pack,
/// the Si4463 transmitting, the UI task beside the capture and pump.
#[cfg(osrf_rack)]
async fn run_rack_with_ui(spawner: Spawner) -> ! {
    let r = board::resources_pack();
    defmt::info!(
        "OpenStageRF audio rack (UI) — Pico 2; {} MHz; codec MCLK {} Hz",
        FREQUENCY_HZ / 1_000_000,
        r.mclk.get_freq()
    );
    let board::PackResources {
        mut si4463,
        direct,
        codec_i2c,
        i2s,
        display,
        backlight,
        joystick,
        flash,
        ..
    } = r;
    let _ = codec_up(codec_i2c).await;
    spawner.spawn(joystick_task(joystick).unwrap());
    spawner.spawn(ui_task(osrf_ui::Role::Rack, display, backlight, flash).unwrap());
    let board::audio::I2sSlave { input, .. } = i2s;
    let mut phy = Si446xStreamPhy::new(&mut si4463, direct.into_tx(), STREAM_CONFIG);
    configure_or_halt(&mut phy, &STREAM_CONFIG).await;
    run_rack(spawner, &mut phy, input, None).await
}

/// Bench: the main stack's high-water mark.  The free RAM between the last static and the
/// stack top is painted at boot; the port stats report the lowest word the stack touched.
unsafe extern "C" {
    static mut __euninit: u32;
}
const STACK_PAINT: u32 = 0xC5C5_C5C5;
fn paint_stack() {
    let sp = cortex_m::register::msp::read() as usize;
    let mut p = core::ptr::addr_of_mut!(__euninit) as usize;
    p = (p + 3) & !3;
    while p + 256 < sp {
        // SAFETY: free RAM below the current stack pointer, above every static
        unsafe { core::ptr::write_volatile(p as *mut u32, STACK_PAINT) };
        p += 4;
    }
}
fn stack_low_water() -> (u32, u32) {
    let mut p = core::ptr::addr_of!(__euninit) as usize;
    p = (p + 3) & !3;
    let bottom = p as u32;
    // SAFETY: reading painted RAM
    while unsafe { core::ptr::read_volatile(p as *const u32) } == STACK_PAINT {
        p += 4;
    }
    (bottom, p as u32)
}

#[cortex_m_rt::entry]
fn main() -> ! {
    paint_stack();
    copy_ram_text();
    static EXECUTOR: static_cell::StaticCell<embassy_executor::Executor> = static_cell::StaticCell::new();
    let executor = EXECUTOR.init(embassy_executor::Executor::new());
    executor.run(|spawner| spawner.spawn(main_task(spawner).unwrap()))
}

/// The system clock in MHz: DWT cycles per microsecond.
const MHZ: u32 = board::SYS_HZ / 1_000_000;
#[embassy_executor::task]
async fn main_task(spawner: Spawner) {
    osrf_audio_runtime::CYC_PER_US.store(MHZ, core::sync::atomic::Ordering::Relaxed);
    osrf_phy_si446x_stream::CYC_PER_US.store(MHZ, core::sync::atomic::Ordering::Relaxed);
    {
        // bench: what one loss onset costs the sink side (the pitch search) and one more lost block
        let mut plc = osrf_audio::plc::Plc::new();
        let mut b = osrf_audio::MixBlock::SILENCE;
        for k in 0..64 {
            for g in 0..osrf_audio::GROUPS_PER_BLOCK {
                for i in 0..osrf_codec::GROUP {
                    let n = (k * osrf_audio::GROUPS_PER_BLOCK + g) * osrf_codec::GROUP + i;
                    let t = (n % 96) as i32; // a 500 Hz triangle
                    let v = (if t < 48 { t } else { 96 - t } - 24) * 150_000;
                    b.left[g][i] = v;
                    b.right[g][i] = v / 2;
                }
            }
            plc.play(&mut b);
        }
        unsafe {
            // DEMCR.TRCENA, then DWT_CTRL.CYCCNTENA: the cycle counter may not be running yet
            core::ptr::write_volatile(0xE000_EDFC as *mut u32, core::ptr::read_volatile(0xE000_EDFC as *const u32) | (1 << 24));
            core::ptr::write_volatile(0xE000_1000 as *mut u32, core::ptr::read_volatile(0xE000_1000 as *const u32) | 1);
        }
        let dwt = || unsafe { core::ptr::read_volatile(0xE000_1004 as *const u32) };
        let c0 = dwt();
        plc.conceal(&mut b);
        let c1 = dwt();
        plc.conceal(&mut b);
        let c2 = dwt();
        defmt::info!("plc bench: loss onset {} us, next lost block {} us", c1.wrapping_sub(c0) / (board::SYS_HZ / 1_000_000), c2.wrapping_sub(c1) / (board::SYS_HZ / 1_000_000));
    }
    #[cfg(not(osrf_rack))]
    if DIVERSITY {
        run_diversity_pack(spawner).await
    }
    #[cfg(not(osrf_rack))]
    if UI_PACK && matches!(ROLE, Role::IemRx) {
        run_pack_with_ui(spawner).await
    }
    #[cfg(osrf_rack)]
    if UI_RACK && matches!(ROLE, Role::IemTx) {
        run_rack_with_ui(spawner).await
    }
    let r = board::resources();
    if STREAM_PHY {
        spawner.spawn(stream_port_stats().unwrap());
        // OSRF_PACK_WALK=0: no walk-trace dumps (bisecting the stray misses, 2026-10-02)
        if matches!(ROLE, Role::IemRx) && !matches!(option_env!("OSRF_PACK_STATS"), Some("full")) && !matches!(option_env!("OSRF_PACK_QUIET"), Some("1"))
            && !matches!(option_env!("OSRF_PACK_WALK"), Some("0"))
        {
            spawner.spawn(walk::dump_task().unwrap());
        }
    }
    if matches!(option_env!("OSRF_PACK_PROFILE"), Some("1")) {
        spawner.spawn(profile_task().unwrap());
    }
    defmt::info!(
        "OpenStageRF audio {} — Pico 2; {} MHz; codec MCLK {} Hz",
        ROLE,
        FREQUENCY_HZ / 1_000_000,
        r.mclk.get_freq()
    );
    {
        // the pack reset on its own three times on 2026-09-29 (power?): say why we are here
        let v = board::last_reset_reason();
        defmt::info!(
            "last reset: CHIP_RESET {=u32:#010x}: power-on {} brown-out {} run-pin {} debugger {} watchdog {} glitch {} sysresetreq {}",
            v, v >> 16 & 1, v >> 17 & 1, v >> 18 & 1, v >> 19 & 1, (v >> 22 & 7) | (v >> 28 & 1), v >> 26 & 1, v >> 27 & 1
        );
    }
    sha_bench();
    let board::Resources {
        mut radio0,
        mut si4463,
        direct,
        codec_i2c,
        i2s,
        core1,
        ..
    } = r;

    // Codec: PLL from the 12.5 MHz we give it, I2S master, line in.  A pack on the
    // stream PHY plays at the stream's audio rate: the period clock less the control
    // and packet-handler header periods, which carry no audio (`DropSchedule`).
    let mut codec = Sgtl5000::new(codec_i2c);
    let fs_trim_ppm = {
        if matches!(ROLE, Role::IemRx) && STREAM_PHY {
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
        } else {
            0
        }
    };
    defmt::info!("codec sample rate trim {} ppm", fs_trim_ppm);
    // OSRF_PACK_SHELF=0 at build time: no output high shelf (see `osrf_audio_runtime::Shelf`)
    if matches!(option_env!("OSRF_PACK_SHELF"), Some("0")) {
        osrf_audio_runtime::OUTPUT_SHELF.store(false, core::sync::atomic::Ordering::Relaxed);
    }
    defmt::info!("output high shelf (-2 dB above 12 kHz): {}", osrf_audio_runtime::OUTPUT_SHELF.load(core::sync::atomic::Ordering::Relaxed));
    // OSRF_PACK_PLC=0 at build time: the codec's output only (silence on a loss)
    // OSRF_PACK_PLC=1 / 3: the pitch repetition / long cross-fade styles (osrf_audio::plc::Style);
    // the default is 2, mute (what ships since 2026-10-11)
    match option_env!("OSRF_PACK_PLC") {
        Some("0") => osrf_audio_runtime::PLC_MODE.store(0, core::sync::atomic::Ordering::Relaxed),
        Some("1") => osrf_audio_runtime::PLC_MODE.store(1, core::sync::atomic::Ordering::Relaxed),
        Some("2") => osrf_audio_runtime::PLC_MODE.store(2, core::sync::atomic::Ordering::Relaxed),
        Some("3") => osrf_audio_runtime::PLC_MODE.store(3, core::sync::atomic::Ordering::Relaxed),
        _ => {}
    }
    defmt::info!("output concealment mode {} (0 = codec only, 1 = pitch repetition + fades, 2 = mute, 3 = repetition + 4 ms cross-fade)", osrf_audio_runtime::PLC_MODE.load(core::sync::atomic::Ordering::Relaxed));
    let cfg = Config {
        mclk: Mclk::Pll { hz: board::MCLK_HZ },
        fs_trim_ppm,
        ..Config::TEENSY_SHIELD
    };
    // OSRF_PACK_NOCODEC=1 at build: a board with the radio but no audio shield yet (bring-up):
    // no codec, no DAC task; the stream is received and decoded and the stats say how well
    let no_codec: bool = matches!(option_env!("OSRF_PACK_NOCODEC"), Some("1"));
    let codec_wanted = !(INPUT_TONE && matches!(ROLE, Role::IemTx)) && !no_codec && !board::audio::I2S_MASTER;
    if board::audio::I2S_MASTER {
        // An SGTL5000 may still be wired (sharing 9/10/11 with the recorder) and, having no
        // reset line, still set up as I2S master by an earlier image: make it a slave (clear
        // I2S_CTRL.MS) before the pack drives the clocks.  No codec answering is fine.
        match embassy_time::with_timeout(Duration::from_millis(200), codec.read(osrf_driver_audio_sgtl5000::reg::CHIP_I2S_CTRL)).await {
            Ok(Ok(v)) => {
                let slave = v & !(1 << 7);
                let _ = codec.write(osrf_driver_audio_sgtl5000::reg::CHIP_I2S_CTRL, slave).await;
                defmt::info!("OSRF_PACK_I2S_MASTER: codec on the bus, I2S_CTRL {=u16:#06x} -> {=u16:#06x} (slave)", v, slave);
            }
            _ => defmt::info!("OSRF_PACK_I2S_MASTER: no codec answering"),
        }
        board::audio::start_master();
        // the pack drives BCLK/LRCLK at the stream's audio rate; the trim loop steers the PIO
        // divider instead of the codec's PLL
        board::audio::set_master_rate_ppm(fs_trim_ppm);
        defmt::info!("OSRF_PACK_I2S_MASTER: no codec; the pack is the I2S master on 9 BCLK / 10 LRCLK / 11 data at {} ppm", fs_trim_ppm);
        if matches!(ROLE, Role::IemRx) {
            spawner.spawn(pio_trim_task(fs_trim_ppm).unwrap());
        }
    }
    if no_codec {
        defmt::info!("OSRF_PACK_NOCODEC: no codec, no DAC: radio bring-up only");
    } else if !codec_wanted {
        defmt::info!("input = tone: no codec on this rack, generated 440/660 + 1000/1500 Hz");
    }
    if codec_wanted {
    // The SGTL5000 has no reset line, and after some resets of this chip it answers
    // nothing on I2C (NACK at its address, three times on 2026-09-29) until it is
    // power-cycled: nothing runs without it (it is the I2S master), so keep freeing
    // the bus and asking, and say so every 5 s
    let mut rounds = 0u32;
    loop {
        match codec.init_retry(&cfg, &mut embassy_time::Delay, 10, 100).await {
            Ok(v) => {
                defmt::info!(
                    "codec up: CLK_CTRL {=u16:#06x} I2S_CTRL {=u16:#06x} PLL {=u16:#06x}",
                    v.clk_ctrl,
                    v.i2s_ctrl,
                    v.pll_ctrl
                );
                break;
            }
            Err(e) => {
                rounds += 1;
                if rounds % 5 == 1 {
                    defmt::error!("codec init failed ({} rounds): {}; freeing the bus and retrying", rounds, defmt::Debug2Format(&e));
                }
                codec.bus_mut().recover();
                Timer::after_millis(1000).await;
            }
        }
    }
    Timer::after_millis(50).await;
    // the unmute ramps the headphone volume in ~90 I2C writes; a stuck bus
    // (SCL held low) would hang here forever, so bound it
    match embassy_time::with_timeout(Duration::from_secs(2), codec.unmute(cfg.hp_volume, cfg.line_out)).await {
        Ok(Ok(())) => defmt::info!("codec unmuted"),
        Ok(Err(e)) => defmt::warn!("codec unmute: {}", defmt::Debug2Format(&e)),
        Err(_) => defmt::warn!("codec unmute: I2C bus did not finish in 2 s"),
    }
    // hold the playout lead at its depth by trimming the DAC clock (see `dac_trim_task`)
    // (OSRF_PACK_DACTRIM=0 at build time holds the trim loop off, to hear whether the
    // PLL rewrites themselves click; the lead then drifts and skips every couple of minutes)
    // (on the stream PHY, whatever the nominal offset: at exactly 48 kHz it is 0 ppm, and
    // gating on a non-zero offset left the loop unstarted and the DAC free-running, 2026-09-30)
    if matches!(ROLE, Role::IemRx) && STREAM_PHY && !matches!(option_env!("OSRF_PACK_DACTRIM"), Some("0")) {
        spawner.spawn(dac_trim_task(codec, cfg).unwrap());
    } else {
        defmt::info!("dac trim loop off");
    }
    }

    #[cfg_attr(osrf_rack, allow(unused_variables))] // a rack image has no pack branch
    let board::audio::I2sSlave { input, output } = i2s;
    if STREAM_PHY {
        // The Si4463 clocks the bits; the SX1262 stays in reset.
        match ROLE {
            #[cfg(osrf_rack)]
            Role::IemTx => {
                let mut phy = Si446xStreamPhy::new(&mut si4463, direct.into_tx(), STREAM_CONFIG);
                configure_or_halt(&mut phy, &STREAM_CONFIG).await;
                run_rack(spawner, &mut phy, input, Some(core1)).await
            }
            #[cfg(not(osrf_rack))]
            Role::IemTx => unreachable!("a rack role needs a rack image"),
            // the pack's code and statics only in a pack image: a rack image with them did not
            // fit the RAM (2026-10-07)
            #[cfg(osrf_rack)]
            Role::IemRx => unreachable!("a pack role needs a pack image"),
            #[cfg(not(osrf_rack))]
            Role::IemRx => {
                let high = high_spawner();
                let port = BufferedRx::new(direct.into_rx());
                spawner.spawn(rx_stall_watch().unwrap());
                spawner.spawn(hold_watch().unwrap());
                // OSRF_PACK_OUT_CHECK=1: the I2S data line read back on chip (board::audio::out_check)
                if matches!(option_env!("OSRF_PACK_OUT_CHECK"), Some("1")) {
                    board::audio::out_check::start();
                    spawner.spawn(out_check_task().unwrap());
                    defmt::info!("out check: the I2S data line read back on PIO2");
                }
                let phy = PACK_STREAM_PHY.init(
                    {
                        // OSRF_PACK_RSSI=0 at build: no SPI RSSI read at period h-2 (bench: the
                        // blocks at period 373 of 750 failed their BCH with it on, 2026-09-29)
                        let phy = Si446xStreamPhy::new(SI4463.init(si4463), port, STREAM_CONFIG);
                        if matches!(option_env!("OSRF_PACK_RSSI"), Some("0")) { phy } else { phy.with_rssi_probe(|r, send| {
                            osrf_audio_runtime::bench_ev(20, send as u32);
                            let v = if send { r.rssi_request_blocking().ok(); None } else { r.rssi_reply_blocking().ok() };
                            osrf_audio_runtime::bench_ev(20, 2 + send as u32);
                            v
                        }) }
                    },
                );
                // MODEM_AGC_CONTROL 0x82 over the table's 0xE2: gain reductions in 6 dB steps after the
                // first (IFPDSLOW / RFPDSLOW off) on a rising signal.  The datasheet's risk for an
                // abrupt rise at 3 dB steps is compression in the RX chain; body fades on the bench
                // (2026-10-06, 6 ft) gave 13.9 and 16.9 corrected bits per second of >=6 dB swing at
                // 0xE2 (one fade 90 blocks lost) and 1.2 and 1.4 at 0x82, none lost.
                // OSRF_PACK_AGC_CONTROL=<decimal> sets another value (226 = the table's 0xE2).
                let agc = match option_env!("OSRF_PACK_AGC_CONTROL") {
                    Some(v) => parse_i32(v.as_bytes()) as u32 & 0xFF,
                    None => 0x82,
                };
                osrf_radio_si446x::AGC_CONTROL_OVERRIDE.store(0x100 | agc, core::sync::atomic::Ordering::Relaxed);
                defmt::info!("radio: MODEM_AGC_CONTROL {=u32:#04x} over the table's", agc);
                configure_or_halt(phy, &STREAM_CONFIG).await;
                // the channel the pack starts on: where the frequency follow's tuner starts from
                // (as the Teensy pack).  Only the UI's retune set it, so a pack without the UI
                // heard a retune's announcement and never moved (bench, 2026-10-16).
                PACK_LINK.channel_khz.store(STREAM_CONFIG.setup.frequency_hz / 1000, core::sync::atomic::Ordering::Relaxed);

                let mut stage = decoder_stage(core1);
                // receive-side latency figure: cycles per port word on air (32 bits, 2 per symbol)
                // D49: streaming is the default on the stream pack: blocks handed up while still
                // arriving, decoded and played a group at a time, the DAC trimmed from a block's
                // first group, the reader on its own interrupt executor.  OSRF_PACK_STREAM=0 at
                // build for whole blocks (OSRF_PACK_PARTIAL=1 still hands partials up then, to time
                // them); OSRF_PACK_STREAM_EARLY=0 and OSRF_PACK_RADIO_HIGH=0 undo one piece each.
                let stream = !matches!(option_env!("OSRF_PACK_STREAM"), Some("0"));
                if matches!(option_env!("OSRF_PACK_PARTIAL"), Some("1")) || stream {
                    osrf_stream::phy::PARTIAL_BLOCKS.store(true, core::sync::atomic::Ordering::Relaxed);
                }
                // D49 S2: decode and play each block a group at a time as it arrives
                if stream {
                    osrf_audio_runtime::STREAM_ON.store(true, core::sync::atomic::Ordering::Relaxed);
                    // the streamed blocks' checks on the decoder core (D49; =0 keeps them here)
                    if !matches!(option_env!("OSRF_PACK_CHECKS_CORE1"), Some("0")) {
                        osrf_app_audio_link::DECODER_CHECKS.store(true, core::sync::atomic::Ordering::Relaxed);
                    }
                }
                // OSRF_PACK_TRACE_AT=whole: the streaming trace freezes at a late-started block
                if matches!(option_env!("OSRF_PACK_TRACE_AT"), Some("whole")) {
                    osrf_audio_runtime::TRACE_AT_WHOLE_ENTRY.store(true, core::sync::atomic::Ordering::Relaxed);
                }
                if matches!(option_env!("OSRF_PACK_TRACE_AT"), Some("miss")) {
                    osrf_audio_runtime::TRACE_AT_FIRST_MISS.store(true, core::sync::atomic::Ordering::Relaxed);
                }
                // OSRF_PACK_TRACE_AT=slack: freeze at a take or a streamed group with under 60 us of
                // slack, print the trace, re-arm a minute later (bench, the rare processing dips)
                if matches!(option_env!("OSRF_PACK_TRACE_AT"), Some("slack")) {
                    osrf_audio_runtime::TRACE_AT_LOW_SLACK.store(true, core::sync::atomic::Ordering::Relaxed);
                    board::audio::ON_LOW_MARGIN.store(osrf_audio_runtime::freeze_trace_low as fn(i32) as usize, core::sync::atomic::Ordering::Relaxed);
                    spawner.spawn(trace_print_task().unwrap());
                }
                // the next block's keystream is made as a block lands; OSRF_PACK_KS_PREFETCH=0 not
                if matches!(option_env!("OSRF_PACK_KS_PREFETCH"), Some("0")) {
                    osrf_audio_runtime::PREFETCH_KEYSTREAM.store(false, core::sync::atomic::Ordering::Relaxed);
                }
                if stream && !matches!(option_env!("OSRF_PACK_STREAM_EARLY"), Some("0")) {
                    osrf_audio_runtime::STREAM_TRIM_EARLY.store(true, core::sync::atomic::Ordering::Relaxed);
                }
                osrf_stream::phy::WORD_CYCLES.store((board::SYS_HZ as u64 * 32 / (2 * STREAM_CONFIG.setup.symbol_rate as u64)) as u32, core::sync::atomic::Ordering::Relaxed);
                // the stream reader on its own interrupt executor (P3), so the audio task's longer
                // steps do not hold its reads off: a held-off read hands a block up whole instead of
                // in parts (D49 streaming, 2026-10-01); OSRF_PACK_RADIO_HIGH=0 keeps it on the
                // thread executor
                if !matches!(option_env!("OSRF_PACK_RADIO_HIGH"), Some("0")) {
                    // the reader preempts the audio task: it need not yield to it
                    osrf_audio_runtime::YIELD_FOR_RADIO.store(false, core::sync::atomic::Ordering::Relaxed);
                    interrupt::SWI_IRQ_3.set_priority(Priority::P3);
                    let radio = RADIO_EXECUTOR.start(interrupt::SWI_IRQ_3);
                    radio.spawn(pack_stream_radio_task(phy).unwrap());
                } else {
                    spawner.spawn(pack_stream_radio_task(phy).unwrap());
                }
                // one sink type either way: two instantiations of the pack's audio future
                // (each holding the receiver's 224 pending slots) did not fit in RAM
                let output = playback_sink(high, output);
                let mut sink = if no_codec {
                    PackSink::Null
                } else if osrf_app_audio_link::DAC_SPLIT.load(core::sync::atomic::Ordering::Relaxed) {
                    interrupt::SWI_IRQ_2.set_priority(Priority::P2);
                    let dac = DAC_EXECUTOR.start(interrupt::SWI_IRQ_2);
                    dac.spawn(pack_dac_task(output).unwrap());
                    PackSink::Null
                } else {
                    PackSink::Real(output)
                };
                osrf_phy_api::timed(
                    osrf_app_audio_link::pack_audio_with(&mut sink, &LINK, &KEYS, &PACK_LINK, &PACK_SHARED, Some(&mut stage)),
                    &osrf_app_audio_link::AUDIO_POLL_CYCLES,
                    &osrf_app_audio_link::AUDIO_POLLS,
                )
                .await
            }
        }
    } else {
        match ROLE {
            #[cfg(osrf_rack)]
            Role::IemTx => {
                let mut phy = Sx126xPhy::new(&mut radio0);
                configure_or_halt(&mut phy, &RADIO).await;
                defmt::info!("radio configured");
                spawner.spawn(tx_timing_task().unwrap());
                run_rack(spawner, &mut phy, input, Some(core1)).await
            }
            #[cfg(not(osrf_rack))]
            Role::IemTx => unreachable!("a rack role needs a rack image"),
            // the pack's code and statics only in a pack image: a rack image with them did not
            // fit the RAM (2026-10-07)
            #[cfg(osrf_rack)]
            Role::IemRx => unreachable!("a pack role needs a pack image"),
            #[cfg(not(osrf_rack))]
            Role::IemRx => {
                let high = high_spawner();
                high.spawn(pack_radio_task(RADIO0.init(radio0)).unwrap());
                let _ = input;
                let mut sink = playback_sink(high, output);
                let mut stage = decoder_stage(core1);
                osrf_app_audio_link::pack_audio_with(&mut sink, &LINK, &KEYS, &PACK_LINK, &PACK_SHARED, Some(&mut stage)).await
            }
        }
    }
}

/// Bench aid: five one-second waits for any frame at the PHY level, with
/// the RSSI, before the pack starts.  Separates "nothing on the air" from
/// "frames arrive but the pack rejects them".  (Reading packets keeps the
/// chip's buffer drained; a plain RSSI watch here left it full of stale
/// frames that the pack then read as garbage periods.)
async fn raw_rx_probe<P: Phy>(phy: &mut P) {
    let mut buf = [0u8; 255];
    for _ in 0..5 {
        let rssi = phy.rssi_inst().await.ok();
        match embassy_time::with_timeout(Duration::from_secs(1), phy.rx(&mut buf)).await {
            Ok(Ok(m)) => defmt::info!(
                "raw rx: frame of {} bytes, rssi {:?} dBm, snr {:?}, crc ok {}",
                m.len,
                m.rssi_dbm,
                m.snr_db,
                m.crc_ok
            ),
            Ok(Err(e)) => defmt::warn!("raw rx: error {}", defmt::Debug2Format(&e)),
            Err(_) => defmt::info!("raw rx: nothing in 1 s (rssi before {:?} dBm)", rssi),
        }
    }
}

/// The two-radio pack: both Si4463s on the shared bus, two direct-mode
/// receive ports, the live UI on the shared-bus display when the
/// profile asks for it, audio through both branches.
async fn run_diversity_pack(spawner: Spawner) -> ! {
    let r = board::resources_diversity_pack();
    defmt::info!(
        "OpenStageRF audio pack (diversity) — Pico 2; {} MHz; codec MCLK {} Hz",
        FREQUENCY_HZ / 1_000_000,
        r.mclk.get_freq()
    );
    let board::DiversityPackResources {
        mut radio_a,
        mut radio_b,
        rx_a,
        rx_b,
        codec_i2c,
        i2s,
        mut display,
        mut backlight,
        joystick,
        flash,
        ..
    } = r;
    let cfg = codec_up(codec_i2c).await;
    let _ = cfg;
    if UI_PACK {
        spawner.spawn(joystick_task(joystick).unwrap());
        spawner.spawn(ui_task_shared(osrf_ui::Role::Pack, display, backlight, flash).unwrap());
    } else {
        display.init().await;
        backlight.set_high();
    }
    // Radio A's shutdown pulse resets both chips; B boots after A.
    let mut phy_a = Si446xStreamPhy::new(&mut radio_a, rx_a, STREAM_CONFIG);
    configure_or_halt(&mut phy_a, &STREAM_CONFIG).await;
    let mut phy_b = Si446xStreamPhy::new(&mut radio_b, rx_b, STREAM_CONFIG).with_branch(1);
    configure_or_halt(&mut phy_b, &STREAM_CONFIG).await;
    let board::audio::I2sSlave { mut output, .. } = i2s;
    osrf_app_audio_link::run_pack_diversity(
        &mut phy_a,
        &mut phy_b,
        &mut output,
        &LINK,
        &KEYS,
        &PACK_LINK,
    )
    .await
}

/// Bring the SGTL5000 up (PLL from the board's 12.5 MHz, line in,
/// headphones); halts on failure.
async fn codec_up(codec_i2c: board::CodecI2c) -> Config {
    let mut codec = Sgtl5000::new(codec_i2c);
    let cfg = Config {
        mclk: Mclk::Pll { hz: board::MCLK_HZ },
        ..Config::TEENSY_SHIELD
    };
    // The SGTL5000 has no reset line, and after some resets of this chip it answers
    // nothing on I2C (NACK at its address, three times on 2026-09-29) until it is
    // power-cycled: nothing runs without it (it is the I2S master), so keep freeing
    // the bus and asking, and say so every 5 s
    let mut rounds = 0u32;
    loop {
        match codec.init_retry(&cfg, &mut embassy_time::Delay, 10, 100).await {
            Ok(v) => {
                defmt::info!(
                    "codec up: CLK_CTRL {=u16:#06x} I2S_CTRL {=u16:#06x} PLL {=u16:#06x}",
                    v.clk_ctrl,
                    v.i2s_ctrl,
                    v.pll_ctrl
                );
                break;
            }
            Err(e) => {
                rounds += 1;
                if rounds % 5 == 1 {
                    defmt::error!("codec init failed ({} rounds): {}; freeing the bus and retrying", rounds, defmt::Debug2Format(&e));
                }
                codec.bus_mut().recover();
                Timer::after_millis(1000).await;
            }
        }
    }
    Timer::after_millis(50).await;
    if let Err(e) = codec.unmute(cfg.hp_volume, cfg.line_out).await {
        defmt::warn!("codec unmute: {}", defmt::Debug2Format(&e));
    }
    cfg
}

async fn configure_or_halt<P: Phy>(phy: &mut P, cfg: &P::Config) {
    if let Err(e) = phy.configure(cfg).await {
        defmt::error!("radio configure failed: {}", defmt::Debug2Format(&e));
        loop {
            Timer::after_millis(1000).await;
        }
    }
}

/// The pack's DAC clock follows the air: every two seconds the playout's lead error (blocks
/// above the depth) trims the codec PLL a little.  The two crystals differ by tens of ppm,
/// which walked the lead up ~1 block per 15 s and cost a 12-block skip (an audible tick)
/// every couple of minutes.  PI in ppm, then the PLL fraction's 31 ppm steps are dithered
/// with a sigma-delta so the average lands within a ppm.
/// As [`dac_trim_task`] for a pack that is the I2S master itself (`OSRF_PACK_I2S_MASTER=1`):
/// the same loop on the post-header lead, steering the PIO divider (≈ 120 ppm steps, dithered
/// every half second) instead of the codec's PLL.
#[embassy_executor::task]
async fn pio_trim_task(base_ppm: i32) {
    const KP: f32 = 80.0;
    const KI: f32 = 2.0;
    const DT: f32 = 0.5;
    let mut integ = 0f32;
    let mut last_resyncs = osrf_app_audio_link::PACK_PLAYOUT_RESYNCS.load(core::sync::atomic::Ordering::Relaxed);
    let mut margins = [0i32; 20];
    let mut margin_k = 0usize;
    let mut ticker = embassy_time::Ticker::every(Duration::from_millis((DT * 1000.0) as u64));
    loop {
        ticker.next().await;
        // the sink's worst margin over the last 10 s, held at a block (see `dac_trim_task`)
        let m = osrf_audio_runtime::DAC_MARGIN_MIN.swap(i32::MAX, core::sync::atomic::Ordering::Relaxed);
        if m != i32::MAX {
            margins[margin_k % 20] = m;
            margin_k += 1;
        }
        let em = match margins[..margin_k.min(20)].iter().copied().min() {
            Some(w) if margin_k >= 2 => w - PACK_MARGIN_TARGET,
            _ => i32::MIN,
        };
        MARGIN_WORST.store(em.saturating_add(1), core::sync::atomic::Ordering::Relaxed);
        let resyncs = osrf_app_audio_link::PACK_PLAYOUT_RESYNCS.load(core::sync::atomic::Ordering::Relaxed);
        if resyncs != last_resyncs {
            last_resyncs = resyncs;
            integ = 0.0;
        }
        if em == i32::MIN || em.abs() > 3 {
            integ = 0.0;
            continue;
        }
        let e = em as f32;
        integ = (integ + KI * e * DT).clamp(-300.0, 300.0);
        let want = KP * e + integ;
        board::audio::set_master_rate_ppm(base_ppm + want as i32);
        TRIM_WRITES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        DAC_TRIM_PPM.store(want as i32, core::sync::atomic::Ordering::Relaxed);
    }
}

/// Bench: the DAC trim's first 240 looks (sample and worst slack, us; demand and written,
/// ppm; lead error), printed once with the port stats after they are in.
static mut TRIM_TRACE: [(i16, i16, i16, i16, i8); 240] = [(0, 0, 0, 0, 0); 240];
static TRIM_TRACE_N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
#[embassy_executor::task]
async fn dac_trim_task(mut codec: Sgtl5000<board::CodecI2c>, cfg: Config) {
    // The loop's arithmetic is `osrf_audio_runtime::DacTrim` (moved there so the host
    // simulation runs it too, D49, 2026-10-01).  Its history: the lead error e (blocks)
    // integrates the rate difference: de/dt = -0.003 ppm/s, so with ppm = KP e + KI int(e)
    // the lead loop's P time constant is 1 / (0.003 KP) = 4 s and it is over-damped (zeta
    // 1.5); the old 4 / 0.05 every 2 s took ~80 s per block of error and let the lead wander
    // +-3 blocks (2026-09-28); +-160 ppm of trim is 0.3 cents.  The worst slack over the last
    // 10 s (20 looks), in microseconds: from a block's decode reaching the sink side to the
    // sink side taking it, held at PACK_SLACK_TARGET_US at the worst moment wherever it falls
    // (a header, a beacon, a slow decode).  It replaced a margin of whole blocks at arrival
    // (newest arrival minus the period taken, held at 1): that saw neither the decode's time
    // nor anything finer than a block, so the take's age wandered over a block and an earlier
    // take missed (2026-09-30).  A timing miss (arrived, not decoded in time) counts as a
    // block short.  The window is 10 s so the labels cycle's header, once every 10 s, is
    // always in it: holding the post-header low point instead ran that one dry every 10 s
    // (4-12 periods concealed, heard as ticks, 2026-09-30).  The slack loop is slow (P time
    // constant ~33 s): the 10 s worst-of window reacts at once to less slack and 10 s late to
    // more, and at the lead loop's gains it swung +-150 ppm between a millisecond of slack and
    // misses (2026-09-30).  A +-50 us dead band keeps it from hunting on the jitter.  A resync
    // or restart moves the lead as a step, not a rate: whatever the integral had learned from
    // the lead before it is not the clock difference.  Likewise a lead error of more than a
    // few blocks (acquisition, a burst of losses): the old loop integrated errors up to 100
    // blocks, pinned the integral at the +300 ppm clamp in a few seconds of acquisition and,
    // with the error then dithering 0/1, never drained it -- 700-1100 concealed periods per
    // 20 s until a power cycle (2026-09-29).  The lead fallback, before the slack has two
    // looks, has half a block of bias, since the integer lead error dithers between 0 and -1,
    // and at a lead of 1 the split sink side missed 120-280 periods per 20 s (2026-09-29).
    let mut trim = osrf_audio_runtime::DacTrim::new(PACK_SLACK_TARGET_US);
    trim.set_air_setpoint((PACK_AIR_TAKE_US > 0).then_some(PACK_AIR_TAKE_US));
    // silent until the trim has settled: its start step is a jump in the audio, so it is taken
    // before anything is heard, and the audio then fades in (a tone across pack restarts found
    // a glitch at each step, ~3.2 s after boot, and an abrupt onset, bench 2026-10-02)
    osrf_audio_runtime::OUTPUT_HOLD.store(true, core::sync::atomic::Ordering::Relaxed);
    let mut stream_looks = 0u32;
    // the codec's init set the PLL for no extra trim: the first write is the first change (a
    // write of the same value at ~1.4 s after boot lined up with a glitch in 2 of 3 boots,
    // bench tone test 2026-10-02)
    let mut last_written: Option<i32> = Some(0);
    let mut last_resyncs: Option<u32> = None;
    let mut last_rejoins: Option<u32> = None;
    let mut margins = [0i32; 20];
    let mut margin_k = 0usize;
    let mut ticker = embassy_time::Ticker::every(Duration::from_millis((osrf_audio_runtime::DacTrim::DT * 1000.0) as u64));
    loop {
        ticker.next().await;
        // the cycle counter every time below is taken on (and the bit-banged codec bus's timing)
        // stopped: a debugger's disconnect clears DEMCR (`keep_cycle_counter`).  Started again;
        // this look's times are not times, so it is skipped and the rate written stays
        if osrf_audio_runtime::keep_cycle_counter() {
            let _ = osrf_audio_runtime::take_air_to_take_mean();
            osrf_audio_runtime::DAC_SLACK_MIN_CYC.store(i32::MAX, core::sync::atomic::Ordering::Relaxed);
            osrf_audio_runtime::DAC_SLACK_MISSED.store(false, core::sync::atomic::Ordering::Relaxed);
            board::audio::GROUP_MARGIN_MIN_US.store(i32::MAX, core::sync::atomic::Ordering::Relaxed);
            trim.timebase_lost();
            defmt::warn!("pack: the cycle counter had stopped (a debugger's disconnect?): started again, trim look skipped");
            continue;
        }
        if board::audio::CODEC_REINIT.swap(false, core::sync::atomic::Ordering::Relaxed) {
            // the sink found the codec's I2S clock gone (see `I2sOut::recover`): bring it back
            let pll = codec.read(osrf_driver_audio_sgtl5000::reg::CHIP_PLL_CTRL).await.ok();
            let clk = codec.read(osrf_driver_audio_sgtl5000::reg::CHIP_CLK_CTRL).await.ok();
            defmt::warn!("codec: I2S clock stalled (recovery {}); PLL_CTRL {:?} CLK_CTRL {:?} before re-init; last trim written {:?} ppm",
                board::audio::OUT_RECOVERIES.load(core::sync::atomic::Ordering::Relaxed), pll, clk, last_written);
            match codec.init(&cfg).await {
                Ok(v) => defmt::info!("codec re-initialised: CLK_CTRL {=u16:#06x} I2S_CTRL {=u16:#06x} PLL {=u16:#06x}", v.clk_ctrl, v.i2s_ctrl, v.pll_ctrl),
                Err(e) => defmt::error!("codec re-init failed: {}", defmt::Debug2Format(&e)),
            }
            if let Err(e) = codec.unmute(cfg.hp_volume, cfg.line_out).await {
                defmt::warn!("codec unmute after re-init: {}", defmt::Debug2Format(&e));
            }
            if let Some(ppm) = last_written {
                let _ = codec.set_fs_trim(&cfg, ppm).await;
            }
            trim.reset_integral();
            continue;
        }
        let m = osrf_audio_runtime::DAC_MARGIN_MIN.swap(i32::MAX, core::sync::atomic::Ordering::Relaxed);
        if m != i32::MAX {
            margins[margin_k % 20] = m;
            margin_k += 1;
        }
        MARGIN_WORST.store(margins[..margin_k.min(20)].iter().copied().min().unwrap_or(i32::MIN), core::sync::atomic::Ordering::Relaxed);
        const BLOCK_US: f32 = 1_000_000.0 / 3000.0;
        trim.set_air_to_take(osrf_audio_runtime::take_air_to_take_mean());
        let cyc = osrf_audio_runtime::DAC_SLACK_MIN_CYC.swap(i32::MAX, core::sync::atomic::Ordering::Relaxed);
        let missed = osrf_audio_runtime::DAC_SLACK_MISSED.swap(false, core::sync::atomic::Ordering::Relaxed);
        let sample = if missed {
            Some(-(BLOCK_US as i32))
        } else if cyc != i32::MAX {
            Some(cyc / (board::SYS_HZ / 1_000_000) as i32)
        } else {
            None
        };
        // a streamed group written into the ring after (or just before) the DMA read it counts
        // as that little slack: the take's slack alone let the DAC run so early that groups
        // after the take missed their place (heard as ticking, bench tone test 2026-10-02)
        let group = board::audio::GROUP_MARGIN_MIN_US.swap(i32::MAX, core::sync::atomic::Ordering::Relaxed);
        let sample = match (sample, group) {
            (s, i32::MAX) => s,
            (Some(s), g) => Some(s.min(g.max(-(BLOCK_US as i32) + 1))),
            (None, g) => Some(g.max(-(BLOCK_US as i32) + 1)),
        };
        // a playout resync (the stream back after an outage, or a rack that restarted): the
        // timeline is wherever the new arrivals fall, so hold the output as at the start while
        // the trim steps it to the target (it can only step unheard), then fade back in
        let resyncs = osrf_app_audio_link::PACK_PLAYOUT_RESYNCS.load(core::sync::atomic::Ordering::Relaxed);
        if last_resyncs.is_some_and(|r| r != resyncs) {
            osrf_audio_runtime::OUTPUT_HOLD.store(true, core::sync::atomic::Ordering::Relaxed);
            stream_looks = 0;
            defmt::info!("pack: playout resync: output held while the trim steps");
        }
        last_resyncs = Some(resyncs);
        // back on the same stream after a gap (`Playout::REJOIN_LEAD`): heard at once, no steps
        let rejoins = osrf_app_audio_link::PACK_PLAYOUT_REJOINS.load(core::sync::atomic::Ordering::Relaxed);
        if last_rejoins.is_some_and(|r| r != rejoins) {
            defmt::info!("pack: back on the same stream after a gap: output not held");
        }
        last_rejoins = Some(rejoins);
        trim.set_rejoins(rejoins);
        let held = osrf_audio_runtime::OUTPUT_HOLD.load(core::sync::atomic::Ordering::Relaxed);
        trim.set_audible(!held);
        let (worst, demand) = trim.look(
            sample,
            osrf_app_audio_link::PACK_LEAD_ERROR.load(core::sync::atomic::Ordering::Relaxed),
            osrf_app_audio_link::PACK_PLAYOUT_RESYNCS.load(core::sync::atomic::Ordering::Relaxed),
            last_written.unwrap_or(0) as f32,
        );
        SLACK_WORST_US.store(worst.unwrap_or(i32::MIN), core::sync::atomic::Ordering::Relaxed);
        // heard once the trim has stepped; after 5 s of stream without that, unless a resync's
        // steps are still running (they end within a few rounds), and after 20 s regardless
        if sample.is_some() {
            stream_looks += 1;
        }
        let stepping = trim.stepping();
        if held && ((trim.settled() && !stepping) || (stream_looks >= 10 && !stepping) || stream_looks >= 40) {
            osrf_audio_runtime::OUTPUT_HOLD.store(false, core::sync::atomic::Ordering::Relaxed);
            defmt::info!("pack: output on ({}), {} frames stepped, air to take ref {} us", if trim.settled() && !stepping { "trim settled" } else { "stream time" },
                STEP_FRAMES.load(core::sync::atomic::Ordering::Relaxed), trim.air_ref().map_or(-1, |r| r as i32));
        }
        // the start step: the ring leaves these frames out of its next blocks' heads
        let drop = trim.take_drop_frames();
        if drop > 0 {
            board::audio::OUT_DROP_FRAMES.fetch_add(drop, core::sync::atomic::Ordering::Relaxed);
            STEP_FRAMES.fetch_add(drop, core::sync::atomic::Ordering::Relaxed);
        }
        // the start step under the target: a silent block first, then the drop above
        let insert = trim.take_insert_blocks();
        if insert > 0 {
            osrf_audio_runtime::OUT_INSERT_BLOCKS.fetch_add(insert, core::sync::atomic::Ordering::Relaxed);
            defmt::info!("pack: start step inserts {} block(s): slack was under the target", insert);
        }
        // bench: the first two minutes, look by look (start-up settling, 2026-10-02)
        {
            let k = TRIM_TRACE_N.load(core::sync::atomic::Ordering::Relaxed) as usize;
            if k < 240 {
                let lead = osrf_app_audio_link::PACK_LEAD_ERROR.load(core::sync::atomic::Ordering::Relaxed);
                let w = |v: Option<i32>| v.map_or(-32768, |v| v.clamp(-32767, 32767)) as i16;
                // SAFETY: only this task writes it, and only below TRIM_TRACE_N
                unsafe { (*core::ptr::addr_of_mut!(TRIM_TRACE))[k] = (w(sample), w(worst), demand.map_or(i16::MIN, |d| d.0 as i16), last_written.unwrap_or(0) as i16, lead.clamp(-127, 127) as i8) };
                TRIM_TRACE_N.store(k as u32 + 1, core::sync::atomic::Ordering::Relaxed);
            }
        }
        let Some((want, ppm)) = demand else { continue };
        // the master clock trim (the default; OSRF_PACK_MCLK_TRIM=0 for the PLL): the demand
        // straight to the master clock's fractional divider (~0.95 ppm a count, an on-chip
        // register) every look: no codec PLL writes over I2C, no 31 ppm grid to dither on (one
        // write every ~3.5 s, ~5 ms of bus each, 2026-10-06)
        if MCLK_TRIM {
            board::set_mclk_trim_ppm(want);
            let w = want as i32;
            if last_written != Some(w) {
                TRIM_WRITES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            }
            last_written = Some(w);
            TRIM_PPM_NOW.store(w, core::sync::atomic::Ordering::Relaxed);
            DAC_TRIM_PPM.store(w, core::sync::atomic::Ordering::Relaxed);
            continue;
        }
        // at most one PLL write a second: each is ~8 bytes of bit-banged bus time, and the
        // sigma-delta on the 31 ppm grid would otherwise toggle it three times a second
        let now_ms = embassy_time::Instant::now().as_millis() as u32;
        if last_written != Some(ppm) && now_ms.wrapping_sub(TRIM_LAST_WRITE_MS.load(core::sync::atomic::Ordering::Relaxed)) >= 1000 {
            osrf_audio_runtime::CODEC_BUS_BUSY.store(true, core::sync::atomic::Ordering::Relaxed);
            osrf_audio_runtime::bench_ev(12, 0);
            let bus_start = dwt_cycles();
            let written = codec.set_fs_trim(&cfg, ppm).await;
            osrf_audio_runtime::CODEC_BUS_BUSY.store(false, core::sync::atomic::Ordering::Relaxed);
            osrf_audio_runtime::bench_ev(13, 0);
            let bus_end = dwt_cycles();
            osrf_audio_runtime::CODEC_BUS_DONE_CYC.store(bus_end, core::sync::atomic::Ordering::Relaxed);
            {
                // bench: the last eight trim writes' bus time, for the correction records (C)
                use core::sync::atomic::Ordering::Relaxed;
                let k = BUS_WRITES_N.fetch_add(1, Relaxed) as usize % BUS_WRITES.len();
                BUS_WRITES[k][0].store(bus_start, Relaxed);
                BUS_WRITES[k][1].store(bus_end, Relaxed);
            }
            if let Ok(wrote) = written {
                last_written = Some(ppm);
                TRIM_WRITES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                TRIM_PPM_NOW.store(ppm, core::sync::atomic::Ordering::Relaxed);
                TRIM_LAST_WRITE_MS.store(embassy_time::Instant::now().as_millis() as u32, core::sync::atomic::Ordering::Relaxed);
                // the bit-banged bus runs beside the radio: check the PLL took what was sent
                match codec.read(osrf_driver_audio_sgtl5000::reg::CHIP_PLL_CTRL).await {
                    Ok(v) if v == wrote => {}
                    Ok(v) => {
                        TRIM_MISMATCHES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                        defmt::warn!("codec: PLL_CTRL read back {=u16:#06x} after writing {=u16:#06x} ({} ppm)", v, wrote, ppm);
                    }
                    Err(e) => defmt::warn!("codec: PLL_CTRL read-back failed: {}", defmt::Debug2Format(&e)),
                }
            }
        }
        DAC_TRIM_PPM.store(want as i32, core::sync::atomic::Ordering::Relaxed);
    }
}
/// Bench: the trim loop's demand in ppm.
static DAC_TRIM_PPM: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
/// The DAC trim steers the master clock's fractional divider (`board::set_mclk_trim_ppm`)
/// instead of writing the codec's PLL; `OSRF_PACK_MCLK_TRIM=0` at build for the PLL trim.
/// Bench 2026-10-06: the same tones' THD+N and noise floor both ways; air to first sample
/// 466..470 us (1-99 %, quiet bench) against 467..495; stray corrected bits about the same
/// either way (~9 in 90 min outside fades against 10 in 88), so the PLL writes were not them.
const MCLK_TRIM: bool = match option_env!("OSRF_PACK_MCLK_TRIM") {
    Some(v) => !(v.len() == 1 && v.as_bytes()[0] == b'0'),
    None => true,
};
/// Bench: PLL register writes so far, and the uptime (ms) of the last one.
static TRIM_WRITES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static TRIM_LAST_WRITE_MS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: uptime (ms) at which the last 20 s port-stats burst started.
static PORT_STATS_LAST_MS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
