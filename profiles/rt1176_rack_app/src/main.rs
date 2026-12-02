// SPDX-License-Identifier: AGPL-3.0-or-later
//! i.MX RT1176 audio RACK from the VisionCB carrier's expansion headers (SoMLabs
//! VisionCB-RT1176-STD v1.2 with a VisionSOM-RT1176): a HiFiBerry Studio ADC (TI PCM1863) as the
//! stereo input and one Si4463 in direct mode, the rack encoder on the M7 at 798 MHz.  The
//! Teensy 4.1 studio-ADC rack (`profiles/teensy41_audio_app`, `configs/teensy41_rack_si4463_studioadc.toml`)
//! on this board; the wiring with header pin numbers is `docs/hardware_guides/visioncb_rack_wiring.md`.
//!
//! * Input: FlexIO2 is the I2S master (BCK 3.07175 MHz = 64 fs from SYS_PLL2 PFD3, LRCK 47.996 kHz, no MCLK: the
//!   PCM1863's PLL runs from BCK), its receive shifter's words land in an OCRAM ring by eDMA
//!   (`flexio2`, `i2s_in`).  Two PCM1863s on the same BCK and LRCK: ADC 1 (DOUT J801-2, control
//!   on LPI2C4, J802-1/3) is inputs 0/1, ADC 2 (DOUT J801-3, control on LPI2C1 with the panel,
//!   the rack's first single-ADC wiring) inputs 2/3; an ADC the M4 does not find running is
//!   silence (`studio_adc`, `i2s_in`).  FlexIO2's clock
//!   cannot come from the audio PLL, so unlike the Teensy rack the input clock is not steered
//!   to the radio: the capture runs at its own rate (+1603 ppm) and the rate matcher
//!   (`osrf_audio::input::Matched`, the profile's `rate_match`, required here) follows the air.
//! * Radio: LPSPI2 for its commands (nSEL on GPIO9 and SDN on GPIO11), its TX data clock into a
//!   FlexIO2 bit port on the same instance (`flexio2::FlexIoTx`); `osrf_phy_si446x_stream` on
//!   top, the link from the profile (`LINK`, `KEYS`, `ROUTES`, `STREAM_CONFIG`) through
//!   `osrf_app_audio_link::run_rack_with`, as on the Teensy.
//! * Safety as on the Teensy rack (`radio_off`): the radio off at boot, on a panic or fault and
//!   from the watchdog; it is configured last, after the input is up.
//! * Log and firmware updates over USB1 CDC as in the bring-up app (`update.rs`,
//!   `tools/rt1176_update.py`), except that a staged update waits, audio running, until someone
//!   confirms it on the front panel or through the control API (`staged.rs`; not with
//!   `unattended-update`).  Opening the port at 134 baud still leaves for the boot ROM's serial
//!   downloader at once (the recovery path; it stops the audio).
//!
//! Status: builds; not yet run on the board.

#![no_std]
#![no_main]

include!(concat!(env!("OUT_DIR"), "/config.rs"));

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

mod flexio2;
mod i2s_in;
mod radio_off;
mod reset_note;
mod sdram;
mod slots;
// the Teensy rack's settings store and its FlexSPI1 driver (the same FlexSPI block and plain
// SPI commands on the VisionSOM's W25Q128FW), shared as they are
#[path = "../../teensy41_audio_app/src/nor_flash.rs"]
mod nor_flash;
mod ocram_code;
#[path = "../../teensy41_audio_app/src/rack_names.rs"]
mod rack_names;
// the event log in the NOR (ADC health events, a counters row every 10 s), replayed at boot
mod rack_log;
mod studio_adc;
// the ADCs' set-up (the M4's), for a boot without the M4 (`studio_adc::bring_up_without_m4`)
#[path = "../../common/rack_adc_config.rs"]
mod adc_config;
mod panel_host;
mod control_line;
mod chanplan;
mod control_core;
#[cfg(feature = "http-api")]
mod enet_prep;
#[path="../../rt1176_audio_app/src/m4.rs"]
mod m4;
mod m4_restart;
mod time;
// the bring-up app's modules, shared as they are (the LPSR bus constructor goes unused here)
#[allow(dead_code)]
#[path = "../../rt1176_audio_app/src/i2c_guard.rs"]
mod i2c_guard;
// (`idle` is the bring-up app's USB window; this app serves updates from its USB task)
#[allow(dead_code)]
#[path = "../../rt1176_audio_app/src/update.rs"]
mod update;
// the image the updater may write ends below the settings store in the NOR
const _: () = assert!(update::MAX_IMAGE_BYTES as u32 <= osrf_persist::mix_names::REGION);
// the Pico panel's firmware over the same USB port, sent on by the M4 (`fw-update`)
#[cfg(feature = "fw-update")]
mod pico_update;
// the signed one-file firmware package, OSRFPKG1 (docs/FIRMWARE_UPDATE_PACKAGES.md, phase A)
#[cfg(feature = "fw-update")]
mod pkg;
// a staged update waits for its confirmation (FU16)
mod staged;

use core::cell::RefCell;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use critical_section::Mutex;
use embassy_executor::Spawner;
use embassy_futures::yield_now;
use embassy_time::{Instant, Timer};
use osrf_app_audio_link::CoreEncoder;
use osrf_audio::input::{Matched, Router};
use osrf_audio_runtime::{capture_loop, CaptureChannel, CaptureQueue};
use osrf_board_rt1176 as board;
use osrf_phy_api::Phy;
use osrf_phy_si446x_stream::Si446xStreamPhy;

use board::clocks::{self, lpcg, mux, root};
use board::hal;
use board::pads::{self, ctl};
use board::pinmap::visioncb as map;
use board::ral;

/// The VisionSOM's boot block (Winbond W25Q128FW), at 0x3000_0400 through imxrt-rt's `.fcb`.
#[no_mangle]
#[link_section = ".fcb"]
pub static FLEXSPI_CONFIGURATION_BLOCK: imxrt_boot_gen::serial_flash::nor::ConfigurationBlock =
    board::fcb::VISIONSOM_QSPI;

/// The input's clock is not the air's (module doc): only the rate matcher bridges them.
const _: () = assert!(
    INPUT_TONE || LINK.rate_match,
    "the rt1176 rack's ADC clock is not steered to the radio: keep rate_match = true"
);

/// One clock (on by default since 2026-10-26; `OSRF_RACK_ONE_CLOCK=0` at build for the rate
/// matcher): the air follows the ADCs'
/// clock instead of a rate matcher following the air (D61).  The feed takes
/// blocks straight off the I2S ring (no capture queue, no matcher, as the Teensy rack's I2S
/// master), and [`one_clock_task`] trims the radio's symbol rate (`MODEM_DATA_RATE`, ~0.2 ppm a
/// count; the carrier frequency is not touched) so that the ring's backlog right after each
/// block take holds a fixed margin.  Only when the FlexIO2 clock is within
/// [`ONE_CLOCK_MAX_PPM`] of the air's nominal rate (SYS_PLL2 PFD3, -81 ppm): the packs' DAC
/// trim follows tens of ppm, not the SYS_PLL3 fallback's +1602 ppm, which keeps the matcher.
const ONE_CLOCK: bool = match option_env!("OSRF_RACK_ONE_CLOCK") {
    Some(v) => !(v.len() == 1 && v.as_bytes()[0] == b'0'),
    None => true,
};
const ONE_CLOCK_MAX_PPM: f32 = 150.0;
/// Bench fault injection (off unless set at build): `OSRF_FAULT_RADIO=freq:<s>` writes a wrong
/// frequency into the radio, `reset:<s>` pulses its SDN, that many seconds after the stream
/// starts, to watch the read-back recover it (`osrf_phy_si446x_stream::arm_fault`).
const RADIO_FAULT: (u32, u32) = match option_env!("OSRF_FAULT_RADIO") {
    Some(v) => osrf_phy_si446x_stream::parse_fault(v),
    None => (0, 0),
};
/// Words left in the ring after a block take that the trim holds (16 = one group, 83 us);
/// `OSRF_RACK_ONE_CLOCK_TARGET=<words>`.
const ONE_CLOCK_TARGET: u32 = match option_env!("OSRF_RACK_ONE_CLOCK_TARGET") {
    Some(v) => flexio2::parse_u32(v.as_bytes()),
    None => 16,
};
/// Bench: the trim loop's last look (backlog low point in words, error integral in ppm x 10).
static ONE_CLOCK_LAST_MIN: AtomicU32 = AtomicU32::new(u32::MAX);
static ONE_CLOCK_INTEG_DPPM: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
static ONE_CLOCK_ACQ_DPPM: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
static ONE_CLOCK_ON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The one-clock loop.  First the base trim (the counts that put the nominal air on the ADCs'
/// nominal rate), then a 4 s acquisition: a line fitted to the difference of the two hardware
/// counters (the I2S DMA's words, the radio port's words at the radio's data clock) gives the
/// clocks' remaining difference, applied at once, and the ring's boot backlog is skipped down to
/// the target ([`i2s_in::SKIP_TO`]).  Then every 0.5 s a PI on the ring's least
/// backlog after a take against [`ONE_CLOCK_TARGET`] (above it the ADCs run ahead and the air
/// speeds up): KP 0.8 ppm a word, KI 0.05, at most 10 counts (~2 ppm) a look, the integral held
/// while a step is limited.  (Host-simulated only: +-60 ppm of crystal offset settles within
/// ~1 min, the backlog at worst ~40 words under the target, inside the radio TX ring's 12 words
/// = ~74 I2S words.)  The setpoint is a constant: nothing here depends on reception.
#[embassy_executor::task]
async fn one_clock_task(base: i32, ppm_per_count: f32, i2s_per_port_word: f32, i2s_words_per_s: f32) {
    use osrf_app_audio_link::{RATE_TRIM_NOW, RATE_TRIM_REQUEST};
    const KP: f32 = 0.8;
    const KI: f32 = 0.05;
    const DT: f32 = 0.5;
    const I_MAX: f32 = 200.0;
    const MAX_STEP: i32 = 10;
    // The proportional term's reach (ppm): the trim stays within ~5 s of slewing (MAX_STEP) of
    // the integral, so the loop cannot overshoot into an empty ring.
    const P_MAX: f32 = 20.0;
    const JUMP: usize = 32;
    let target = ONE_CLOCK_TARGET as f32;
    let counts = |ppm: f32| {
        let c = ppm / ppm_per_count;
        if c >= 0.0 { (c + 0.5) as i32 } else { (c - 0.5) as i32 }
    };
    RATE_TRIM_REQUEST.fetch_add(base, Relaxed);
    // the stream running on the base trim, blocks being taken
    loop {
        Timer::after_millis(50).await;
        if RATE_TRIM_NOW.load(Relaxed) == base && i2s_in::BACKLOG_MIN.load(Relaxed) != usize::MAX {
            break;
        }
    }
    let snap = || (i2s_in::DMA_WORDS.load(Relaxed), flexio2::FlexIoTx::stats().0);
    // An acquisition that a capture discontinuity (a resynchronisation or restart, which moves
    // the I2S word count by a slot or more) fell in, or that fits beyond I_MAX, is taken again
    // (up to ACQ_TRIES; the last is clamped as before).
    const ACQ_TRIES: u32 = 4;
    let mut tries = 0;
    let mut integ = loop {
        tries += 1;
        let disc = i2s_in::DISCONTINUITIES.load(Relaxed);
        let (i0, p0) = snap();
        let t0 = time::now_us();
        let (mut n, mut st, mut sd, mut stt, mut std) = (0f32, 0f32, 0f32, 0f32, 0f32);
        while n < 80.0 {
            Timer::after_millis(50).await;
            let (i, p) = snap();
            let t = time::now_us().wrapping_sub(t0) as f32 * 1e-6;
            let d = i.wrapping_sub(i0) as f32 - p.wrapping_sub(p0) as f32 * i2s_per_port_word;
            n += 1.0;
            st += t;
            sd += d;
            stt += t * t;
            std += t * d;
        }
        // I2S words a second the ADCs run ahead of the air
        let slope = (n * std - st * sd) / (n * stt - st * st);
        let ppm = slope / i2s_words_per_s * 1e6;
        let stepped = i2s_in::DISCONTINUITIES.load(Relaxed) != disc;
        if tries < ACQ_TRIES && (stepped || !(ppm.abs() <= I_MAX)) {
            defmt::warn!("one clock: acquisition {} dropped ({} ppm, capture discontinuity {}): again", tries, ppm, stepped);
            continue;
        }
        break if ppm.is_finite() { ppm.clamp(-I_MAX, I_MAX) } else { 0.0 };
    };
    ONE_CLOCK_ACQ_DPPM.store((integ * 10.0) as i32, Relaxed);
    let mut applied = base + counts(integ);
    RATE_TRIM_REQUEST.fetch_add(applied - base, Relaxed);
    defmt::info!("one clock: acquired {} ppm (ADCs ahead of the air), trim {} counts", integ, applied);
    // The boot backlog (hundreds of words) is not a clock error: drop it once, here, instead of
    // the slew-limited loop draining it (which ran the ring dry on the bench, 38 underruns).
    i2s_in::SKIP_TO.store(ONE_CLOCK_TARGET as usize, Relaxed);
    while i2s_in::SKIP_TO.load(Relaxed) != usize::MAX {
        Timer::after_millis(5).await;
    }
    defmt::info!("one clock: skipped {} words of boot backlog", i2s_in::SKIPPED.load(Relaxed));
    i2s_in::BACKLOG_MIN.store(usize::MAX, Relaxed);
    let mut ticker = embassy_time::Ticker::every(embassy_time::Duration::from_millis(500));
    let mut last = ONE_CLOCK_TARGET as usize;
    let mut disc = i2s_in::DISCONTINUITIES.load(Relaxed);
    loop {
        ticker.next().await;
        let m = i2s_in::BACKLOG_MIN.swap(usize::MAX, Relaxed);
        if m == usize::MAX || m > flexio2::RING_WORDS {
            continue; // no block taken in the look
        }
        // A capture discontinuity in the look (a resynchronisation after a lost slot, a
        // restart: i2s_in) is a known step, not the clocks: as a jump below.
        let d = i2s_in::DISCONTINUITIES.load(Relaxed);
        let stepped = d != disc;
        disc = d;
        // A rise of more than JUMP words in one look is the stream restarting (a mode switch
        // leaves 430-830 words on the bench), not the clocks: 100 ppm moves the backlog ~10 words
        // a look.  Skip it as the boot backlog, leaving the trim and integral alone.
        if stepped || m > last + JUMP {
            let before = i2s_in::SKIPPED.load(Relaxed);
            i2s_in::SKIP_TO.store(ONE_CLOCK_TARGET as usize, Relaxed);
            while i2s_in::SKIP_TO.load(Relaxed) != usize::MAX {
                Timer::after_millis(5).await;
            }
            defmt::info!("one clock: backlog jumped to {} words (capture discontinuity {}): skipped {} words", m, stepped, i2s_in::SKIPPED.load(Relaxed).wrapping_sub(before));
            disc = i2s_in::DISCONTINUITIES.load(Relaxed);
            i2s_in::BACKLOG_MIN.store(usize::MAX, Relaxed);
            last = ONE_CLOCK_TARGET as usize;
            continue;
        }
        last = m;
        let e = m as f32 - target;
        let ni = (integ + KI * e * DT).clamp(-I_MAX, I_MAX);
        let want = base + counts((KP * e).clamp(-P_MAX, P_MAX) + ni);
        let step = (want - applied).clamp(-MAX_STEP, MAX_STEP);
        if step == want - applied {
            integ = ni;
        }
        if step != 0 {
            RATE_TRIM_REQUEST.fetch_add(step, Relaxed);
            applied += step;
        }
        ONE_CLOCK_LAST_MIN.store(m as u32, Relaxed);
        ONE_CLOCK_INTEG_DPPM.store((integ * 10.0) as i32, Relaxed);
    }
}

/// The ADCs' capture is every input channel the profile names.
const _: () = assert!(INPUT_TONE || INPUT_CHANNELS == i2s_in::CHANNELS);

/// 30 MHz crystal on the Ashining Si4463 modules (the Teensy rack's).
const SI4463_XO_HZ: u32 = 30_000_000;
/// The radio's SPI clock (the Teensy rack's), from LPSPI2's 24 MHz root.
const SPI_HZ: u32 = 4_000_000;

/// How long the boot waits for the host to open the USB log port (ms; `OSRF_USB_WAIT_MS`):
/// 2000, as the Teensy rack.
const USB_WAIT_MS: u32 = match option_env!("OSRF_USB_WAIT_MS") {
    Some(v) => flexio2::parse_u32(v.as_bytes()),
    None => 2000,
};

// --- the logger and the USB requests --------------------------------------------------------

/// The logger's poller, polled by the USB task and the panic handler.
static LOG: Mutex<RefCell<Option<imxrt_log::Poller>>> = Mutex::new(RefCell::new(None));

fn poll_log() {
    // out of the static for the poll and back after, so the poll runs with interrupts on (the
    // bit port's interrupt has a word, 32 us, to answer in); as the Teensy's
    let p = critical_section::with(|cs| {
        LOG.borrow(cs)
            .try_borrow_mut()
            .ok()
            .and_then(|mut p| p.take())
    });
    if let Some(mut p) = p {
        p.poll();
        critical_section::with(|cs| *LOG.borrow(cs).borrow_mut() = Some(p));
    }
    // the rack updater's replies that found the logger's one raw slot taken
    update::flush_replies();
}

/// Poll the logger for `us` microseconds.
fn flush_log(us: u32) {
    let start = time::now_us();
    while time::now_us().wrapping_sub(start) < us {
        poll_log();
    }
}

/// defmt over USB1 CDC (the bring-up app's `start_log`): the USB clock gate on and the PHY's
/// PLL started; imxrt-usbd does the controller.
fn start_log(ccm: &ral::ccm::CCM) -> imxrt_log::Poller {
    clocks::set_gate(ccm, lpcg::USB, true);
    // SAFETY: the USB1 controller, its non-core registers and its PHY, used only by the logger
    let (usb, usbnc, mut usbphy) = unsafe {
        (
            ral::usb::USB1::instance(),
            ral::usbnc::USBNC1::instance(),
            ral::usbphy::USBPHY1::instance(),
        )
    };
    hal::usbphy::restart_pll(&mut usbphy);
    match imxrt_log::defmt::usbd(
        imxrt_usbd::Instances { usb, usbnc, usbphy },
        imxrt_log::Interrupts::Disabled,
    ) {
        Ok(p) => p,
        Err(_) => panic!("the logger starts once"),
    }
}

/// Requests from the host on the log port: a confirmed firmware update to run (`staged.rs`: a
/// rack image to write, update.rs, or a panel package for the M4, pico_update.rs), or the port
/// opened at 134 baud: the boot ROM's serial downloader (the documented recovery path; it does
/// not wait for a confirmation).  The radio off and the watchdog disarmed first either way (the
/// NOR write masks interrupts for seconds; the ROM's serial downloader neither drives the radio
/// nor feeds the watchdog).
fn usb_requests() {
    #[cfg(feature = "fw-update")]
    {
        pico_update::poll();
        if let Some(staged::Go::Panel { len, crc }) = staged::confirmed() {
            panel_job(len, crc);
        }
    }
    if let Some(got) = update::poll_timeout() {
        defmt::warn!("update: the host stopped sending ({=usize} bytes taken); dropped, waiting for a new header", got);
    }
    #[cfg(feature = "fw-update")]
    {
        if let Some(got) = pkg::poll_timeout() {
            defmt::warn!("package: the host stopped sending ({=usize} bytes taken); dropped", got);
        }
        if let Some(staged::Go::Package { len, crc }) = staged::confirmed() {
            package_job(len, crc);
        }
    }
    if let Some(staged::Go::Rack { len, crc }) = staged::confirmed() {
        // the radio first (flexio2::stop: SDN high, FlexIO2 and the I2S DMA stopped)
        flexio2::stop();
        radio_off::disarm();
        defmt::warn!(
            "update: {=usize} bytes received, CRC {=u32:#010x}; radio off, writing the NOR",
            len,
            crc
        );
        flush_log(200_000);
        {
            // the NOR is written by the boot ROM's driver and read back over AHB: no data cache
            // in the way (disable_dcache cleans and invalidates it first)
            // SAFETY: main's core peripherals; nothing else runs now
            let mut cp = unsafe { cortex_m::Peripherals::steal() };
            cp.SCB.disable_dcache(&mut cp.CPUID);
        }
        // the M4 off the NOR for good (its UI files are read in place; nor_flash::lock)
        #[cfg(osrf_m4_nor)]
        nor_flash::gate_for_good(time::now_us);
        write_staged(len, crc);
        // failed: no reset (after an erase the NOR holds no bootable image); the radio stays
        // off, the watchdog disarmed and interrupts masked, and this loop serves the log and
        // takes the update again, with no confirmation (the audio is already stopped)
        loop {
            poll_log();
            let _ = update::check_step(u32::MAX);
            if let Some(got) = update::poll_timeout() {
                defmt::warn!("update: the host stopped sending ({=usize} bytes taken); dropped", got);
            }
            if let Some((len, crc)) = update::pending() {
                write_staged(len, crc);
            }
            if imxrt_log::HOST_DATA_RATE.load(Relaxed) == 134 {
                radio_off::radio_off();
                defmt::warn!("134 baud: radio off, leaving for the boot ROM's serial downloader (USB SDP)");
                flush_log(200_000);
                update::serial_downloader();
            }
        }
    }
    if imxrt_log::HOST_DATA_RATE.load(Relaxed) == 134 {
        flexio2::stop();
        radio_off::disarm();
        defmt::warn!("134 baud: radio off, leaving for the boot ROM's serial downloader (USB SDP)");
        flush_log(200_000);
        update::serial_downloader();
    }
}

/// A staged Pico panel package (pico_update): audio stops (the radio and capture, as for a rack
/// image), the job goes to the M4, then only the log and the job are served until its verdict,
/// and the rack resets, so audio comes back from a clean boot with the saved settings
/// (docs/VISIONCB_FIRMWARE_UPDATER.md FU2).  The other tasks never run again in this boot.
#[cfg(feature = "fw-update")]
fn panel_job(len: u32, crc: u32) -> ! {
    flexio2::stop();
    radio_off::disarm();
    defmt::warn!(
        "panel update: {=u32} bytes staged; radio and capture off for the update",
        len
    );
    // the panel's Updating screen ("UI"): the M4 shows it before it takes the bus for the job
    staged::installing(osrf_rt1176_ipc::confirm::kind::PANEL, len);
    // "Sending to panel" from the start: the panel's last frame before its loader takes over
    staged::sending(0, 0);
    if pico_update::post(len, crc) {
        while !pico_update::poll() {
            poll_log();
        }
    }
    // the outcome for the panel (seen only when the old panel app still runs: a job that failed
    // before the Pico entered its loader) and the API, a moment before the reset
    let (ok, code) = pico_update::outcome();
    staged::finished(ok, osrf_rt1176_ipc::confirm::step::SEND, code as i32);
    flush_log(2_000_000);
    pico_update::resetting();
    let start = time::now_us();
    while !pico_update::poll() && time::now_us().wrapping_sub(start) < 2_000_000 {
        poll_log();
    }
    defmt::warn!("panel update: finished; resetting the rack");
    flush_log(500_000);
    update::reset()
}

/// A confirmed firmware package (pkg.rs): audio off as for a rack image, the NOR staging and the
/// main image written, and the reset into the new main (which applies the parts).  On a failure
/// before the main image is touched the rack resets onto its own image; after, it stays up and
/// takes a package (or a rack image, in a development build) again.
#[cfg(feature = "fw-update")]
fn package_job(len: u32, crc: u32) -> ! {
    flexio2::stop();
    radio_off::disarm();
    defmt::warn!("package: {=u32} bytes confirmed; radio off, writing the NOR", len);
    staged::installing(osrf_rt1176_ipc::confirm::kind::RACK, len);
    update::reply(b"PKG APPLY");
    flush_log(200_000);
    {
        // SAFETY: main's core peripherals; nothing else runs now
        let mut cp = unsafe { cortex_m::Peripherals::steal() };
        cp.SCB.disable_dcache(&mut cp.CPUID);
    }
    #[cfg(osrf_m4_nor)]
    nor_flash::gate_for_good(time::now_us);
    let mut r = pkg::apply(len, crc);
    loop {
        use osrf_rt1176_ipc::confirm::step;
        match &r {
            Ok(parts) => {
                staged::finished(true, step::VERIFY, 0);
                defmt::warn!("package: written and verified ({=str}); resetting", if *parts { "the parts follow after the reset" } else { "no parts" });
                update::reply(b"PKG RESET");
                flush_log(1_500_000);
                update::reset();
            }
            Err(f) => {
                staged::finished(false, if f.0 >= 15 { step::WRITE } else { step::CHECK }, f.1);
                let mut t = *b"PKG ERR ss";
                t[8] = b'0' + (f.0 / 10 % 10) as u8;
                t[9] = b'0' + (f.0 % 10) as u8;
                update::reply_hex(&t, f.1 as u32);
                if !f.no_image() {
                    defmt::error!("package: failed at step {=u32}, status {=i32}, before the main image was touched; resetting onto the running image", f.0, f.1);
                    flush_log(1_500_000);
                    update::reset();
                }
                defmt::error!("package: failed at step {=u32}, status {=i32}; the NOR holds no bootable image: NOT resetting; send the package again", f.0, f.1);
            }
        }
        // the main image is gone: serve the log and take a package again (no confirmation:
        // the audio is already stopped), or the serial downloader
        loop {
            poll_log();
            let _ = pkg::check_step(u32::MAX);
            let _ = pkg::poll_timeout();
            if let Some((l, c, _)) = pkg::checked() {
                if pkg::lock_waiting(l, c) {
                    r = pkg::apply(l, c);
                    break;
                }
            }
            if imxrt_log::HOST_DATA_RATE.load(Relaxed) == 134 {
                radio_off::radio_off();
                defmt::warn!("134 baud: radio off, leaving for the boot ROM's serial downloader (USB SDP)");
                flush_log(200_000);
                update::serial_downloader();
            }
        }
    }
}

/// Write a staged image (`update::apply`, the radio already off): verified, reset the chip;
/// failed, report it and return with the updater waiting for a new header (the bring-up app's).
fn write_staged(len: usize, crc: u32) {
    // the panel's Updating screen ("Main"), kept current by apply's progress (staged.rs)
    staged::installing(osrf_rt1176_ipc::confirm::kind::RACK, len as u32);
    // into the slot not running, as a trial (slots.rs); refused when no slot may be written
    let r = if slots::legacy_before_write() {
        update::apply(len, crc).and_then(|c| if slots::legacy_after_write() { Ok(c) } else { Err(update::Failed(8, -1)) })
    } else {
        Err(update::Failed(8, -2))
    };
    slots::reassert();
    {
        use osrf_rt1176_ipc::confirm::step;
        match &r {
            Ok(_) => staged::finished(true, step::VERIFY, 0),
            Err(update::Failed(s, status)) => {
                let at = match s {
                    3..=5 => step::ERASE,
                    6 => step::WRITE,
                    7 => step::VERIFY,
                    _ => step::CHECK,
                };
                staged::finished(false, at, *status);
            }
        }
    }
    match &r {
        Ok(_) => defmt::warn!("update: written and verified, resetting"),
        Err(update::Failed(step, status)) => {
            defmt::error!(
                "update: failed at step {=u32}, status {=i32}; NOT resetting (steps 5-7: the NOR holds no bootable image, do not reset or power off); send the update again",
                step,
                status
            )
        }
    }
    update::report(&r);
    // long enough for the M4 to show the outcome on the panel before the reset
    flush_log(if r.is_ok() { 1_500_000 } else { 500_000 });
    if r.is_ok() {
        update::reset();
    }
    update::restart();
}

/// Set once the settings store was quiesced for a confirmed update (`rack_names::quiesce`).
static SETTINGS_QUIESCED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[embassy_executor::task]
async fn usb_poll(poller: imxrt_log::Poller) {
    critical_section::with(|cs| *LOG.borrow(cs).borrow_mut() = Some(poller));
    loop {
        poll_log();
        // the staged image's checks, a few steps a pass, and its confirmation (staged.rs)
        let confirmed = staged::poll().is_some();
        if confirmed && !SETTINGS_QUIESCED.swap(true, Relaxed) {
            // an image or a panel package is confirmed: settings saved and the flash left alone
            // before the audio stops and the job runs (the log keeps being served meanwhile)
            let saved = embassy_futures::select::select(
                rack_names::quiesce(embassy_time::Duration::from_secs(3)),
                async {
                    loop {
                        poll_log();
                        yield_now().await;
                    }
                },
            )
            .await;
            match saved {
                embassy_futures::select::Either::First(true) => {
                    defmt::info!("update: settings saved, flash quiet")
                }
                _ => defmt::warn!(
                    "update: the settings save did not finish within 3 s; the newest change may be lost"
                ),
            }
        }
        usb_requests();
        #[cfg(feature = "fw-update")]
        pkg::watch_panel();
        i2s_in::track();
        yield_now().await;
    }
}

// --- glue ------------------------------------------------------------------------------------

/// The radio's SPI: imxrt-hal's LPSPI is blocking; the radio driver wants the async bus.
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
// the blocking side too, for the radio's state read-back between blocks (`with_health`): an
// ExclusiveDevice over it is then a blocking SpiDevice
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

// --- the input -------------------------------------------------------------------------------

/// The capture, drained by its own task into the queue the rate matcher reads.
static CAPTURE: CaptureChannel<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    { i2s_in::CHANNELS },
> = CaptureChannel::new();

#[embassy_executor::task]
async fn capture_task(input: i2s_in::I2sIn) -> ! {
    capture_loop(input, CAPTURE.sender()).await
}

/// Bench input (`[audio] input = "tone"`): four generated tones, 440 / 660 Hz on channels 0/1,
/// 1000 / 1500 Hz on 2/3, about -12 dBFS, paced a little faster than the air so the port's
/// back-pressure sets the rate (the Teensy rack's `ToneSource`).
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
    const BLOCK: embassy_time::Duration = embassy_time::Duration::from_micros(320);
    const AMPLITUDE: i32 = 2_000_000;

    fn new() -> Self {
        ToneSource {
            phase: [0; 4],
            next: Instant::now(),
        }
    }

    fn sine(phase: u32) -> i32 {
        const Q: [i32; 65] = {
            let mut t = [0i32; 65];
            let mut i = 0;
            while i < 65 {
                let x = i as f32 * core::f32::consts::PI / 128.0;
                let x2 = x * x;
                let sn = x
                    * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0))));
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
    async fn read_channels(
        &mut self,
        out: &mut [osrf_audio::input::ChannelBlock],
    ) -> Result<(), Self::Error> {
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

// --- stats and the heartbeat -----------------------------------------------------------------

/// Where main got to (the stats line reports it): 1 FlexIO2 up, 2 radio built, 3 ADC up,
/// 4 radio configured, 5 streaming.
static PROGRESS: AtomicU32 = AtomicU32::new(0);

/// This boot follows a fault while streaming (`reset_note::early`): no USB wait, no log-only
/// clock measurements, and the stream starts without waiting for the M4.
static FAST_BOOT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The boot's timeline (GPT1 microseconds since `time::init`, early in main; the boot ROM and
/// the image's load before main are not counted): the stats task logs it once the first block
/// went to the radio (`flexio2::FIRST_PRIME_US`).
mod boot_mark {
    use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
    pub const USB_WAIT_DONE: usize = 0;
    pub const SETTINGS: usize = 1;
    pub const FLEXIO: usize = 2;
    pub const SDRAM: usize = 3;
    pub const M4_STARTED: usize = 4;
    pub const RADIO_CONFIGURED: usize = 5;
    pub const M4_READY: usize = 6;
    pub const STREAM: usize = 7;
    pub static AT: [AtomicU32; 8] = [const { AtomicU32::new(0) }; 8];
    pub fn set(k: usize) {
        AT[k].store(crate::time::now_us().max(1), Relaxed);
    }
    pub fn get(k: usize) -> u32 {
        AT[k].load(Relaxed)
    }
}

/// Every 5 s: the bit port and the I2S input (the frame rate measured from the DMA's word count
/// against GPT1, the input's peaks, alignment and error counters).
#[embassy_executor::task]
async fn stats_task() {
    let (mut last_words, mut last_i2s, mut last_us) = (0u32, 0usize, time::now_us());
    let mut timeline = false;
    loop {
        Timer::after_secs(5).await;
        let first = flexio2::FIRST_PRIME_US.load(Relaxed);
        if !timeline && first != 0 {
            timeline = true;
            use boot_mark::*;
            defmt::info!(
                "boot timeline (ms after time::init in main; boot ROM + image load before it not counted): fast boot {}, USB wait done {}, settings {}, FlexIO2 {}, SDRAM {}, M4 started {}, radio configured {}, stream {}, FIRST BLOCK TO THE RADIO {}, M4 ready {} (0: not reached)",
                FAST_BOOT.load(Relaxed),
                get(USB_WAIT_DONE) / 1000,
                get(SETTINGS) / 1000,
                get(FLEXIO) / 1000,
                get(SDRAM) / 1000,
                get(M4_STARTED) / 1000,
                get(RADIO_CONFIGURED) / 1000,
                get(STREAM) / 1000,
                first / 1000,
                get(M4_READY) / 1000
            );
        }
        let now = time::now_us();
        let dt = now.wrapping_sub(last_us).max(1) as u64;
        last_us = now;
        let (words, underruns, level, stray) = flexio2::FlexIoTx::stats();
        defmt::info!(
            "port: {} words ({} b/s), {} underruns, ring {} words, {} stray interrupts; main at {}",
            words,
            (words.wrapping_sub(last_words) as u64 * 32 * 1_000_000 / dt) as u32,
            underruns,
            level,
            stray,
            PROGRESS.load(Relaxed)
        );
        let shifter_errors=flexio2::FlexIoTx::shift_errors();
        let control=&osrf_rt1176_ipc::shared().control;
        let panel=control.connected.load(Relaxed);
        let adc1=control.adc1.load(Relaxed);
        let adc2=control.adc2.load(Relaxed);
        let reinits=control.adc_reinits.load(Relaxed);
        let gates=control.adc_gates.load(Relaxed);
        defmt::warn!("rack health: shifter={} empty={} panel={} adc1={} adc2={} adc_gates={}/{} adc_setups_after_boot={}/{} m4_restarts={} event_log={}/{} (written/failed)",shifter_errors,underruns,panel,adc1,adc2,gates&0xFFFF,gates>>16,reinits&0xFFFF,reinits>>16,m4_restart::count(),rack_log::WRITTEN.load(Relaxed),rack_log::FAILED.load(Relaxed));
        let [rounds, bad, recoveries, failed, fault] = osrf_phy_si446x_stream::HEALTH[0].load();
        defmt::info!("radio read-back: {} rounds, {} bad, {} recoveries ({} re-applies failed), last fault {=u32:#06x} (state | groups << 8 | no answer << 12 | stalled << 13), {} port stalls, {} words dropped while down, longest re-apply step {} us, {} bench faults; RF {=str} ({} switches, last {} us, {} words dropped while off)", rounds, bad, recoveries, failed, fault, flexio2::TX_STALLS.load(Relaxed), flexio2::TX_DISCARDED.load(Relaxed), osrf_phy_si446x_stream::REAPPLY_LONGEST_US.load(Relaxed), osrf_phy_si446x_stream::FAULTS_INJECTED.load(Relaxed), if osrf_phy_si446x_stream::RF_HELD_ON[0].load(Relaxed) { "on" } else { "OFF" }, osrf_phy_si446x_stream::RF_SWITCHES.load(Relaxed), osrf_phy_si446x_stream::RF_SWITCH_LAST_US.load(Relaxed), flexio2::TX_SILENCED.load(Relaxed));
        last_words = words;
        let i2s = i2s_in::DMA_WORDS.load(Relaxed);
        // four words a frame (two ADCs)
        let mfs = (i2s.wrapping_sub(last_i2s) as u64 * 1_000_000 * 1000 / 4 / dt) as u32;
        last_i2s = i2s;
        defmt::info!(
            "i2s: {=u32} mHz frame rate ({=u64} expected), {} blocks ({} waited, {} ready), {} restarts, {} overruns, {} DMA errors (ES {=u32:#x}), {} resyncs, {} phase found moved, {} phase looks failed (ref {=u8}), {} groups concealed ({} lapped); ADC1 {=str}: peak L {} R {} of 8388607, {} misaligned, last L0 {=u32:#010x} R0 {=u32:#010x}; ADC2 {=str}: peak L {} R {}, {} misaligned, last L0 {=u32:#010x} R0 {=u32:#010x} (raw lines)",
            mfs,
            flexio2::source().fs_millihz(),
            i2s_in::BLOCKS.swap(0, Relaxed),
            i2s_in::WAITED.swap(0, Relaxed),
            i2s_in::READY.swap(0, Relaxed),
            i2s_in::RESTARTS.load(Relaxed),
            i2s_in::OVERRUNS.load(Relaxed),
            i2s_in::DMA_ERRORS.load(Relaxed),
            i2s_in::LAST_ES.load(Relaxed),
            i2s_in::RESYNCS.load(Relaxed),
            i2s_in::MISALIGNED.load(Relaxed),
            i2s_in::PHASE_FAILS.load(Relaxed),
            flexio2::PHASE_REF.load(Relaxed),
            i2s_in::CONCEALED.load(Relaxed),
            i2s_in::LAPPED.load(Relaxed),
            if i2s_in::adc_on(1) { "on" } else { "off (inputs 0/1 silent)" },
            i2s_in::PEAK[0].swap(0, Relaxed),
            i2s_in::PEAK[1].swap(0, Relaxed),
            i2s_in::PAD_NONZERO.swap(0, Relaxed),
            i2s_in::LAST_WORDS[0].load(Relaxed),
            i2s_in::LAST_WORDS[1].load(Relaxed),
            if i2s_in::adc_on(2) { "on" } else { "off (inputs 2/3 silent)" },
            i2s_in::PEAK[2].swap(0, Relaxed),
            i2s_in::PEAK[3].swap(0, Relaxed),
            i2s_in::PAD_NONZERO2.swap(0, Relaxed),
            i2s_in::LAST_WORDS[2].load(Relaxed),
            i2s_in::LAST_WORDS[3].load(Relaxed)
        );
        if ONE_CLOCK_ON.load(Relaxed) {
            defmt::info!(
                "one clock: symbol rate trim {} counts, acquired {} dppm, ring backlog low {} words (target {}), integral {} dppm",
                osrf_app_audio_link::RATE_TRIM_NOW.load(Relaxed),
                ONE_CLOCK_ACQ_DPPM.load(Relaxed),
                ONE_CLOCK_LAST_MIN.load(Relaxed),
                ONE_CLOCK_TARGET,
                ONE_CLOCK_INTEG_DPPM.load(Relaxed)
            );
        }
    }
}

/// Bench fault injection (`i2s-miss-test`, off by default): the I2S DMA request dropped for
/// `OSRF_RACK_I2S_MISS_SLOTS` slots (default 1: an odd count would swap left and right without
/// the resynchronisation) `OSRF_RACK_I2S_MISS_AFTER_S` seconds after boot (default 30) and every
/// `OSRF_RACK_I2S_MISS_EVERY_S` (default 10) after.  Expect on the bench: left and right right
/// after each, one short concealment (`groups concealed` in the stats line, a resync when the
/// count is odd), the one-clock trim steady.
#[cfg(feature = "i2s-miss-test")]
#[embassy_executor::task]
async fn i2s_miss_task() {
    const fn env_or(v: Option<&str>, d: u32) -> u32 {
        match v {
            Some(v) => flexio2::parse_u32(v.as_bytes()),
            None => d,
        }
    }
    const AFTER_S: u32 = env_or(option_env!("OSRF_RACK_I2S_MISS_AFTER_S"), 30);
    const EVERY_S: u32 = env_or(option_env!("OSRF_RACK_I2S_MISS_EVERY_S"), 10);
    const SLOTS: u32 = env_or(option_env!("OSRF_RACK_I2S_MISS_SLOTS"), 1);
    Timer::at(Instant::from_secs(AFTER_S as u64)).await;
    loop {
        let before = i2s_in::OVERRUNS.load(Relaxed);
        flexio2::inject_slot_loss(SLOTS);
        Timer::after_millis(20).await;
        defmt::warn!(
            "i2s fault test: DMA request dropped for {} slots: overruns +{}, resyncs {}, groups concealed {}, discontinuities {}",
            SLOTS,
            i2s_in::OVERRUNS.load(Relaxed).wrapping_sub(before),
            i2s_in::RESYNCS.load(Relaxed),
            i2s_in::CONCEALED.load(Relaxed),
            i2s_in::DISCONTINUITIES.load(Relaxed)
        );
        Timer::after_secs(EVERY_S.max(1) as u64).await;
    }
}

/// Bench fault injection (`wdog-reset-test`, off by default): `OSRF_RACK_WDOG_TEST_AFTER_S`
/// seconds after boot (default 30) the rack stops: `OSRF_RACK_WDOG_TEST=hang` (default) spins
/// in this task, so the executor stops, the bit port is no longer fed and RTWDOG3 resets the
/// chip after its run-phase timeout; `panic` panics.  Every boot does it again, so the boot
/// timeline line (stats task, `fast boot 1`) gives the time to air of each fault reset; the
/// time from the fault to the reset is the watchdog's timeout (or the panic's 50 ms flush).
#[cfg(feature = "wdog-reset-test")]
#[embassy_executor::task]
async fn wdog_reset_task() {
    const AFTER_S: u64 = match option_env!("OSRF_RACK_WDOG_TEST_AFTER_S") {
        Some(v) => flexio2::parse_u32(v.as_bytes()) as u64,
        None => 30,
    };
    const PANIC: bool = matches!(option_env!("OSRF_RACK_WDOG_TEST"), Some(v) if v.len() == 5 && v.as_bytes()[0] == b'p');
    Timer::at(Instant::from_secs(AFTER_S)).await;
    defmt::warn!("watchdog test: {=str} now ({} ms after time::init)", if PANIC { "panic" } else { "hang" }, time::now_us() / 1000);
    Timer::after_millis(20).await;
    if PANIC {
        panic!("watchdog test");
    }
    loop {
        core::hint::spin_loop();
    }
}

/// USER LED 2 (green) blinks at 1 Hz while the executor runs.
#[embassy_executor::task]
async fn heartbeat(led: hal::gpio::Output) {
    loop {
        led.toggle();
        Timer::after_millis(500).await;
    }
}

/// A map pad on its GPIO port: the map's `checks()` proved the port at compile time.
fn on_port<T, E>(r: Result<T, E>) -> T {
    match r {
        Ok(t) => t,
        Err(_) => panic!("pin map GPIO port"),
    }
}

static RACK_LINK: osrf_app_audio_link::RackLink = osrf_app_audio_link::RackLink::new();

// The M4 owns blocking control work. Keep M7's proven cooperative audio
// executor; IRQ handlers service the radio and timer, not an extra executor.
#[embassy_executor::main(entry = "imxrt_rt::entry")]
async fn main(spawner: Spawner) {
    // the A/B first stage's hand-off, before anything changes the clock (slots.rs)
    slots::handoff();
    // SAFETY: main owns every peripheral it takes here, once
    let (ccm, iomuxc, iomuxc_lpsr, analog) = unsafe {
        (
            ral::ccm::CCM::instance(),
            ral::iomuxc::IOMUXC::instance(),
            ral::iomuxc_lpsr::IOMUXC_LPSR::instance(),
            clocks::Analog {
                misc: ral::anadig_misc::ANADIG_MISC::instance(),
                pll: ral::anadig_pll::ANADIG_PLL::instance(),
                pmu: ral::anadig_pmu::ANADIG_PMU::instance(),
            },
        )
    };
    for g in [lpcg::IOMUXC, lpcg::IOMUXC_LPSR, lpcg::GPIO, lpcg::EDMA] {
        clocks::set_gate(&ccm, g, true);
    }
    let mut pins = map::take(hal::iomuxc::into_pads(iomuxc, iomuxc_lpsr));
    let mut gpio9 = hal::gpio::Port::new(unsafe { ral::gpio::GPIO9::instance() });
    let mut gpio11 = hal::gpio::Port::new(unsafe { ral::gpio::GPIO11::instance() });
    // Prepare the inactive FlexIO pads before moving the power pad out of Pins.
    flexio2::pins(&mut pins);
    // Power the peripheral regulator before driving any radio/ADC signal.
    let _usb_host_power = on_port(map::enable_usb_host_power(pins.usb_host_power, &mut gpio9));
    // a reset in the middle of a transmission can leave SDN low: the radio off before anything
    // else, its pad's pull-up on from here
    radio_off::radio_off();
    time::init(&ccm);
    slots::clock_mark(0);
    // the boot-phase watchdog: a boot that stops resets instead of sitting there
    radio_off::boot_arm();
    // the cold code into OCRAM before anything can call it (ocram_code.rs; nothing above calls
    // it).  After the timer and the boot watchdog: a failed copy's panic then waits on a running
    // GPT1 and the watchdog resets the chip, where before them the panic spun forever
    ocram_code::load();
    radio_off::boot_step();

    // the M7 to 798 MHz (board::core_clock), before anything depends on its speed
    slots::clock_mark(1);
    let m7_raise = board::core_clock::raise_m7(&analog, &ccm, time::now_us);
    radio_off::boot_step();

    // caches on, the I2S DMA ring an uncached MPU region first (the bring-up app's order)
    {
        // SAFETY: main owns the core peripherals
        let mut cp = unsafe { cortex_m::Peripherals::steal() };
        if cortex_m::peripheral::SCB::dcache_enabled() {
            cp.SCB.disable_dcache(&mut cp.CPUID);
        }
        flexio2::mpu_uncached(&mut cp.MPU);
        flexio2::tx_mpu(&mut cp.MPU);
        reset_note::mpu(&mut cp.MPU);
        m4::mpu_regions(&mut cp.MPU);
        m4_restart::UNCACHED.store(m4::rack_m4_uncached(&mut cp.MPU), Relaxed);
        // NXP's strict map (no-access background, HFNMIENA): replaces the default map behind
        // the regions above, so no unpopulated window is Normal memory (312a6de8)
        m4::strict_map(&mut cp.MPU);
        cp.SCB.enable_icache();
        cp.SCB.enable_dcache(&mut cp.CPUID);
        cp.DCB.enable_trace();
        cp.DWT.enable_cycle_counter();
    }

    // LEDs: pad high = on (the carrier's 74LVC14 inverters); red until the stream starts
    // SAFETY: GPIO12 (the LEDs) and GPIO9 (the radio's nSEL and SDN), only main's
    let mut gpio12 = hal::gpio::Port::new(unsafe { ral::gpio::GPIO12::instance() });

    const LP: u8 = map::LED_PORT;
    let led_beat = on_port(gpio12.output::<_, LP>(pins.led2));
    let led_err = on_port(gpio12.output::<_, LP>(pins.led3));
    led_err.set();

    RACK_LINK.channel_khz.store(FREQUENCY_HZ / 1000, Relaxed);
    let gpr28 = m4::usb_tcm_errata();
    let poller = start_log(&ccm);
    // the boot FCB and image tag, copied before anything can write the NOR (the updater checks
    // a new image's tag against this one's)
    update::capture_boot_header();
    // the A/B slot this image runs from and the boot records (before anything writes the NOR)
    slots::boot();
    // product builds take signed packages only; the unsigned formats are a development bench's
    // (docs/FIRMWARE_UPDATE_PACKAGES.md Q8, decided 2026-10-27)
    if !cfg!(feature = "unattended-update") || slots::trial() {
        update::refuse_legacy();
    }
    #[cfg(not(feature = "fw-update"))]
    imxrt_log::set_host_rx(update::on_host_bytes);
    #[cfg(feature = "fw-update")]
    imxrt_log::set_host_rx(pico_update::on_host_bytes);
    spawner.spawn(usb_poll(poller).unwrap());
    spawner.spawn(heartbeat(led_beat).unwrap());
    // after a fault while streaming, back on air first: no wait for a host (reset_note::early;
    // a power-on, an update's reset or a boot that faults before it streams keeps the wait)
    let (_, fast) = reset_note::early();
    // a package's parts waiting (pkg.rs) are applied on the normal path only: never a fast boot
    // then, whatever ended the last boot
    #[cfg(feature = "fw-update")]
    let fast = fast && !pkg::parts_waiting();
    FAST_BOOT.store(fast, Relaxed);
    // the time for the host to open the port, in steps of at most 1 s with a boot step after each
    let mut wait_ms = if fast { 0 } else { USB_WAIT_MS };
    while wait_ms > 0 {
        let ms = wait_ms.min(1000);
        Timer::after_millis(ms as u64).await;
        radio_off::boot_step();
        wait_ms -= ms;
    }
    boot_mark::set(boot_mark::USB_WAIT_DONE);
    defmt::info!(
        "OpenStageRF {=str}: i.MX RT1176 rack on the VisionCB headers, Si4463 direct mode at {} kHz, {} mixes, input {=str}",
        env!("OSRF_PROFILE_NAME"),
        FREQUENCY_HZ / 1000,
        LINK.layout.len(),
        if INPUT_TONE { "tone (bench)" } else { "Studio ADC (PCM1863) x2, the second optional" }
    );
    let srsr = reset_note::report();
    slots::log();
    if fast {
        defmt::warn!("fast boot: the last boot was streaming and ended by a fault: no USB wait, the stream starts before the M4 is ready");
    }
    sdram::boot_check(srsr);
    let (difprog, cpuid) = m4::chip_ids();
    defmt::info!(
        "chip: MISC_DIFPROG {=u32:#010x} (0x001170b0 RT1170A, 0x001170c0 RT1170B), CPUID {=u32:#010x} (0x411fc272 r1p2); IOMUXC_GPR28 at boot {=u32:#010x}, CACHE_USB (bit 13) cleared (ERR050396)",
        difprog,
        cpuid,
        gpr28
    );
    radio_off::log_state();
    defmt::info!(
        "radio off at boot: SDN pad read {} (1 = high = shutdown); it stays off until it is configured, the last step before the stream",
        radio_off::sdn_read_high() as u8
    );
    log_core_clock(&m7_raise);

    // saved settings (names, mixes, layout, frequency) into RACK_LINK before anything reads it;
    // the NOR is only reached by IP commands from here (nothing runs from it)
    rack_names::boot().await;
    radio_off::boot_step();
    boot_mark::set(boot_mark::SETTINGS);
    // read-only settings evidence (`OSRF_SETTINGS_AUDIT=1`, as the Teensy rack)
    if option_env!("OSRF_SETTINGS_AUDIT") == Some("1") {
        rack_names::audit().await;
    }
    spawner.spawn(rack_names::task().unwrap());
    spawner.spawn(rack_log::task().unwrap());
    spawner.spawn(rack_log::replay_task().unwrap());
    let stream_config = {
        let mut c = STREAM_CONFIG;
        c.setup.frequency_hz = rack_names::boot_frequency(FREQUENCY_HZ / 1000) * 1000;
        c
    };
    // the channel pick: a fresh rack (nothing stored) starts on its configured frequency, G1's
    // first channel, shown as that pick; a stored frequency keeps its stored pick, or none
    // (Custom).  Nothing here moves the frequency.
    let boot_khz = stream_config.setup.frequency_hz / 1000;
    if rack_names::fresh() {
        if let Some(s) = chanplan::default_pick(boot_khz) {
            rack_names::request_pick(Some(s.to_words()));
        }
    }
    match rack_names::current_pick().and_then(chanplan::resolve).filter(|s| s.khz() == boot_khz) {
        Some(s) => defmt::info!(
            "channel plan {=str} {=str} {=str}: radio at {} kHz, pick {=str} ch {} (fresh rack: {})",
            osrf_chanplan_tables::HW_SET, chanplan::REGION, chanplan::PROFILE, boot_khz, s.group().name, s.channel_index() + 1, rack_names::fresh()
        ),
        None => defmt::info!(
            "channel plan {=str} {=str} {=str} ({} tables): radio at {} kHz, no pick (Custom)",
            osrf_chanplan_tables::HW_SET, chanplan::REGION, chanplan::PROFILE, osrf_chanplan_tables::TABLES.len(), boot_khz
        ),
    }
    RACK_LINK.channel_khz.store(stream_config.setup.frequency_hz / 1000, Relaxed);

    // FlexIO2: the I2S clocks run from here (the ADC wants BCK before its set-up), the radio's
    // bit port waits for its data clock
    let fx = flexio2::clocks(&ccm, &analog);
    assert!(fx.sys_pll3_locked, "SYS_PLL3 required for FlexIO2's root");
    // The BUS root is left as the boot ROM set it (0x201, ~198 MHz measured). Moving it to
    // SYS_PLL3 / 4 = 120 MHz (2026-10-22) made the I2S DMA's misses worse, not better; the
    // misses were GPT1 reads (time.rs). Logged with the observed clock for the record.
    let bus_hz = if fast { 0 } else { clocks::observe_hz((130, 2), time::now_us, poll_log) };
    defmt::info!(
        "bus: root {=u32:#x} (the boot ROM's), observed {} Hz",
        clocks::root_control(&ccm, root::BUS),
        bus_hz
    );
    flexio2::start();
    PROGRESS.store(1, Relaxed);
    boot_mark::set(boot_mark::FLEXIO);
    let fx_hz = if fast { 0 } else { clocks::observe_hz(clocks::obs::FLEXIO2_CLK_ROOT, time::now_us, poll_log) };
    let src = flexio2::source();
    defmt::info!(
        "flexio2: SYS_PLL3_CTRL {=u32:#010x} -> {=u32:#010x} (locked {}); SYS_PLL2_CTRL {=u32:#010x} SS {=u32:#010x} PFD {=u32:#010x} -> {=u32:#010x}, PFD3 {} (Err: the root on it); FlexIO2 root {=u32:#x} measured {=u32} Hz ({=u32} wanted); BCK {=u32} Hz, fs {=u64} mHz ({} ppm from 48 kHz, the rate matcher's)",
        fx.sys_pll3_before,
        fx.sys_pll3_after,
        fx.sys_pll3_locked,
        fx.sys_pll2_ctrl,
        fx.sys_pll2_ss,
        fx.pfd_before,
        fx.pfd_after,
        fx.pfd3,
        fx.flexio2_root,
        fx_hz,
        src.flexio_hz(),
        src.bck_hz(),
        src.fs_millihz(),
        src.fs_ppm()
    );
    spawner.spawn(stats_task().unwrap());
    radio_off::boot_step();

    // the radio's SPI (LPSPI2 from the 24 MHz crystal), nSEL and SDN; it stays in shutdown
    // until `configure`, below
    {
        use pads::sig::{SpiSck, SpiSdi, SpiSdo};
        clocks::set_gate(&ccm, lpcg::LPSPI2, false);
        clocks::set_root(&ccm, root::LPSPI2, mux::OSC_24M, 1);
        clocks::set_gate(&ccm, lpcg::LPSPI2, true);
        pads::set_ctl(&mut pins.rack_radio_sck, ctl::DSE_HIGH);
        pads::set_ctl(&mut pins.rack_radio_mosi, ctl::DSE_HIGH);
        pads::set_ctl(&mut pins.rack_radio_miso, ctl::PUE | ctl::PUS_UP);
        pads::mux::<SpiSck<{ map::RACK_LPSPI }>, _>(&mut pins.rack_radio_sck);
        pads::mux::<SpiSdo<{ map::RACK_LPSPI }>, _>(&mut pins.rack_radio_mosi);
        pads::mux::<SpiSdi<{ map::RACK_LPSPI }>, _>(&mut pins.rack_radio_miso);
    }
    // SAFETY: LPSPI2, the radio's, only main's
    let mut spi = hal::lpspi::Lpspi::without_pins(unsafe { ral::lpspi::LPSPI2::instance() });
    spi.disabled(|spi| spi.set_clock_hz(clocks::OSC_HZ, SPI_HZ));
    const RP: u8 = map::RACK_RADIO_GPIO_PORT;
    let cs = on_port(gpio9.output::<_, RP>(pins.rack_radio_nsel));
    cs.set();
    let sdn = on_port(gpio11.output::<_, { map::RACK_RADIO_SDN_GPIO_PORT }>(pins.rack_radio_sdn));
    sdn.set();
    let dev =
        embedded_hal_bus::spi::ExclusiveDevice::new(BlockingAsyncSpi(spi), cs, embassy_time::Delay)
            .ok()
            .expect("CS idle high");
    // nIRQ is not wired: direct-mode transmit never waits on it
    let mut radio = osrf_radio_si446x::Si446x::new(
        dev,
        sdn,
        osrf_radio_si446x::NoIrq,
        embassy_time::Delay,
        SI4463_XO_HZ,
    );
    let port = flexio2::FlexIoTx::new();
    // the chip's state read back once a second while it transmits, the configuration re-applied
    // if it reset or lost a setting (`osrf_radio_si446x::health`)
    let mut phy = Si446xStreamPhy::new(&mut radio, port, stream_config)
        .with_health(|r, c, o| r.command_nowait(c, o).map_err(|_| ()));
    PROGRESS.store(2, Relaxed);

    // the SDRAM before the M4 (sdram.rs): the M4 is started only on a pass
    let sdram = sdram::early().await;
    radio_off::boot_step();
    boot_mark::set(boot_mark::SDRAM);
    // rack image updates stage in the SDRAM from now on (update.rs `use_sdram`); without it, in
    // OCRAM2 as before
    // packages stage in the SDRAM too; the running image hashed for their `same` check
    #[cfg(feature = "fw-update")]
    {
        // the NOR read in place: not while the settings task writes it
        let _nor = nor_flash::FLASH_LOCK.lock().await;
        pkg::boot(sdram.passed(), fast);
    }
    if sdram.passed() {
        update::use_sdram(osrf_rt1176_ipc::RACK_UPDATE_SDRAM_ADDR, osrf_rt1176_ipc::RACK_UPDATE_SDRAM_BYTES);
        defmt::info!(
            "update: rack images stage in the SDRAM at {=u32:#010x} (up to {=usize} bytes, plain or compressed)",
            osrf_rt1176_ipc::RACK_UPDATE_SDRAM_ADDR as u32,
            update::MAX_IMAGE_BYTES
        );
    } else {
        defmt::warn!(
            "update: no SDRAM, rack images stage in OCRAM2 (up to {=usize} bytes plain, {=usize} compressed)",
            update::STAGE_BYTES,
            update::STAGE_Z_BYTES
        );
    }

    // the M4 started this boot (a trial waits for it to be ready before it confirms, slots.rs)
    let mut m4_up = false;
    // the input first (tone: nothing to bring up), the radio last
    if !INPUT_TONE && !sdram.passed() {
        // the M7 alone: the shared block cleared (the NOR gate and the ADC flags are read
        // without the M4), the M4 held in reset
        m4::hold(0);
        defmt::error!(
            "M4 not started: the SDRAM did not pass ({}); no panel, no network this boot; the ADCs set up by the M7 (no health check); USB log, rack image updates, settings and the radio run on the M7",
            sdram
        );
        studio_adc::bring_up_without_m4(
            &ccm,
            (&mut pins.rack_adc1_scl, &mut pins.rack_adc1_sda),
            (&mut pins.rack_adc2_scl, &mut pins.rack_adc2_sda),
        )
        .await;
        log_adcs();
    }
    if !INPUT_TONE && sdram.passed() {
        // Set clocks/pins once on M7; only M4 owns LPI2C1/LPI2C4 transactions after release.
        studio_adc::prepare_adc1_pins(&ccm, &mut pins.rack_adc1_scl, &mut pins.rack_adc1_sda);
        studio_adc::prepare_adc2_pins(&ccm, &mut pins.rack_adc2_scl, &mut pins.rack_adc2_sda);
        // the M4's Ethernet: clocks, pads and the PHY's reset are the M7's, before the M4 runs
        #[cfg(feature = "http-api")]
        {
            let prepared = enet_prep::prepare(&ccm, &analog, &mut time::delay_us);
            enet_prep::phy_reset().await;
            let enet_hz = if fast { 0 } else { clocks::observe_hz(clocks::obs::ENET2_CLK_ROOT, time::now_us, poll_log) };
            defmt::info!("enet: {} (ENET2 root observed {=u32} Hz, 125000000 wanted); PHY reset released", prepared, enet_hz);
            radio_off::boot_step();
        }
        // the M4's image is copied from the NOR (AHB reads): not while the settings task erases or
        // programs it (a fresh rack saves its pick at the first pass)
        let started = {
            let _nor = nor_flash::FLASH_LOCK.lock().await;
            m4::start(0)
        };
        // the stored system settings and network setting before the M4 brings up Ethernet (it
        // waits for the network setting, and reads the system record with it: host name, password)
        #[cfg(feature = "http-api")]
        {
            osrf_rt1176_ipc::shared().system.publish(&rack_names::published_system());
            control_core::publish_network(rack_names::saved_network());
        }
        defmt::info!("M4 rack control start: {}",started);
        m4_up = started.sdram_crc_ok;
        if !started.sdram_crc_ok {
            // the M4 is held: its ADCs set up here instead (pins already prepared above)
            defmt::error!("M4 not started: a copy to the SDRAM did not match its CRC; the ADCs set up by the M7 (no health check)");
            studio_adc::bring_up_without_m4(
                &ccm,
                (&mut pins.rack_adc1_scl, &mut pins.rack_adc1_sda),
                (&mut pins.rack_adc2_scl, &mut pins.rack_adc2_sda),
            )
            .await;
        } else if started.ui_bytes > 0 {
            defmt::info!("M4 web UI files: {=u32} bytes copied from the NOR to the SDRAM at {=u32:#010x} and CRC-checked in {=u32} us", started.ui_bytes, osrf_rt1176_ipc::RACK_M4_UI_SDRAM_ADDR as u32, started.ui_copy_us);
        }
        boot_mark::set(boot_mark::M4_STARTED);
        // after a fault: the radio and the stream first, the M4 (ADC set-up, panel, network)
        // comes up meanwhile; its ADCs' channels are zeros until it reports them running
        if fast {
            spawner.spawn(m4_ready_task(spawner).unwrap());
        } else {
            m4_ready(spawner).await;
            // a package's parts after its main's reset (pkg.rs): the radio stays off, the panel
            // is updated through the M4, and the rack resets once more.  Not on a trial boot: it
            // goes on air to confirm itself, then resets for them (slots.rs)
            #[cfg(feature = "fw-update")]
            if !slots::trial() {
                let job = {
                    let _nor = nor_flash::FLASH_LOCK.lock().await;
                    pkg::pending_parts()
                };
                if let Some(job) = job {
                    match pkg::run_parts(job).await {}
                }
            }
        }
    }
    // the boot records' upkeep and a trial's confirmation
    spawner.spawn(slots::task(m4_up).unwrap());
    radio_off::boot_step();
    // configure, retrying every 2 s with the error repeated (a one-shot line at boot is lost
    // before the host opens the port) and whether SPI itself still answers
    loop {
        match phy.configure(&stream_config).await {
            Ok(()) => break,
            Err(e) => {
                let pi = phy.radio().part_info().await.map(|p| p.part);
                defmt::error!(
                    "radio configure failed: {} (part_info now: {}): SPI on J802-12/13/14/11, SDN J802-2",
                    defmt::Debug2Format(&e),
                    defmt::Debug2Format(&pi)
                );
                radio_off::boot_step();
                Timer::after_secs(2).await;
                radio_off::boot_step();
            }
        }
    }
    PROGRESS.store(4, Relaxed);
    boot_mark::set(boot_mark::RADIO_CONFIGURED);
    if let Some(level) = TX_POWER_LEVEL {
        match phy.radio().set_tx_power(level).await {
            Ok(()) => defmt::info!(
                "radio: PA_PWR_LVL {=u8:#04x} (config tx_power_level; the setup's is {=u8:#04x})",
                level,
                STREAM_CONFIG.setup.tx_power_level
            ),
            Err(e) => defmt::error!(
                "radio: PA_PWR_LVL write failed: {}",
                defmt::Debug2Format(&e)
            ),
        }
    }
    defmt::info!(
        "radio configured: {} Hz, direct mode; rack encoder starting",
        stream_config.setup.frequency_hz
    );
    if RADIO_FAULT.0 != 0 {
        osrf_phy_si446x_stream::arm_fault(RADIO_FAULT.0, RADIO_FAULT.1 * 1000);
        defmt::warn!("bench: radio fault {=str} armed for {} s from now (OSRF_FAULT_RADIO)", option_env!("OSRF_FAULT_RADIO").unwrap_or(""), RADIO_FAULT.1);
    }
    radio_off::run_phase();
    led_err.clear();
    // each audio block to the radio a group at a time as its frames come in (D49 S3), the
    // Teensy rack's default; OSRF_RACK_STREAM=0 at build sends a block once all 16 frames are in
    if !matches!(option_env!("OSRF_RACK_STREAM"), Some("0")) {
        osrf_app_audio_link::RACK_STREAM.store(true, Relaxed);
    }
    PROGRESS.store(5, Relaxed);
    boot_mark::set(boot_mark::STREAM);
    reset_note::mark_streaming();
    #[cfg(feature = "wdog-reset-test")]
    spawner.spawn(wdog_reset_task().unwrap());
    #[cfg(feature = "i2s-miss-test")]
    spawner.spawn(i2s_miss_task().unwrap());

    // Codec slots are initialized by run_rack_with before use. Keep the larger
    // current-core pool in cached OCRAM, preserving the full 64KiB DTCM stack.
    // Firmware updates stop audio permanently before the ROM uses low OCRAM.
    #[link_section = ".uninit.osrf_rack_codecs"]
    static mut RACK_CODECS: osrf_app_audio_link::RackCodecs =
        osrf_app_audio_link::RACK_CODECS_UNINIT;
    // SAFETY: main runs once; the storage is handed out exactly once
    let codecs = unsafe { &mut *core::ptr::addr_of_mut!(RACK_CODECS) };
    if INPUT_TONE {
        let mut feed = Router::new(ToneSource::new(), ROUTES);
        osrf_app_audio_link::run_rack_with(
            &mut phy,
            &mut feed,
            &LINK,
            &KEYS,
            INPUT_SLOTS,
            &RACK_LINK,
            None::<&mut CoreEncoder>,
            codecs,
        )
        .await
    }
    // One clock (`ONE_CLOCK`) when asked for and the clocks allow it: no capture queue, no matcher.
    let one_clock = ONE_CLOCK && LINK.in_band_control && {
        let s = &STREAM_CONFIG.setup;
        let air_hz = s.symbol_rate as f64 * 2.0 / STREAM_CONFIG.shape.format.block_bits() as f64
            * (osrf_audio::GROUPS_PER_BLOCK * osrf_codec::GROUP) as f64;
        let ppm = (flexio2::source().fs_millihz() as f64 / (air_hz * 1000.0) - 1.0) * 1e6;
        let reg = (s.symbol_rate * s.tx_osr.factor()) as f64;
        let ppm_per_count = (1e6 / reg) as f32;
        if (ppm as f32).abs() <= ONE_CLOCK_MAX_PPM {
            let c = ppm / 1e6 * reg;
            let base = if c >= 0.0 { (c + 0.5) as i32 } else { (c - 0.5) as i32 };
            defmt::info!(
                "one clock: the air follows the ADCs' clock (no rate matcher): ADC fs {} ppm from the nominal air, symbol rate trim from {} counts ({} ppm a count), ring backlog target {} words",
                ppm as f32, base, ppm_per_count, ONE_CLOCK_TARGET
            );
            ONE_CLOCK_ON.store(true, Relaxed);
            let i2s_per_port_word =
                (32 * osrf_audio::GROUPS_PER_BLOCK * osrf_codec::GROUP * 4) as f32 / STREAM_CONFIG.shape.format.block_bits() as f32;
            let i2s_words_per_s = flexio2::source().fs_millihz() as f32 * 4.0 / 1000.0;
            spawner.spawn(one_clock_task(base, ppm_per_count, i2s_per_port_word, i2s_words_per_s).unwrap());
            true
        } else {
            defmt::warn!(
                "one clock refused: the ADC clock is {} ppm from the nominal air (over {}: the FlexIO2 root is not on PFD3); the rate matcher follows the air",
                ppm as f32, ONE_CLOCK_MAX_PPM
            );
            false
        }
    };
    let capture = if one_clock {
        Capture::Direct(i2s_in::I2sIn::new())
    } else {
        // Capture and pump share the cooperative M7 executor; both wire engines use DMA.
        spawner.spawn(capture_task(i2s_in::I2sIn::new()).unwrap());
        let queue = CaptureQueue::new(CAPTURE.receiver(), i2s_in::CHANNELS);
        let matched = Matched::<_, { i2s_in::CHANNELS }>::new(queue);
        // GAPLESS has one 16-frame audio block per RF period. Derive clock ratio from
        // the two hardware configurations, not from pump progress: UI startup stalls
        // or inserted underrun words are not a change of either physical oscillator.
        let matched = if LINK.in_band_control {
            let air_hz = STREAM_CONFIG.setup.symbol_rate as f32 * 2.0
                / STREAM_CONFIG.shape.format.block_bits() as f32
                * (osrf_audio::GROUPS_PER_BLOCK * osrf_codec::GROUP) as f32;
            matched.with_clock_ratio(flexio2::source().fs_millihz() as f32 / (air_hz * 1000.0))
        } else { matched };
        Capture::Matched(matched)
    };
    let mut feed = Router::new(capture, boot_routes());
    osrf_app_audio_link::run_rack_with(
        &mut phy,
        &mut feed,
        &LINK,
        &KEYS,
        INPUT_SLOTS,
        &RACK_LINK,
        None::<&mut CoreEncoder>,
        codecs,
    )
    .await
}

/// The rack's capture: through the rate matcher, or (one clock) straight off the I2S ring.  One
/// type for both, so the pump is built once: each feed type is its own copy of `run_rack_with`
/// (~13 KB of the full ITCM).
enum Capture<M> {
    Matched(M),
    Direct(i2s_in::I2sIn),
}

impl<M: osrf_audio::input::ChannelSource> osrf_audio::input::ChannelSource for Capture<M> {
    type Error = M::Error;
    fn channels(&self) -> usize {
        match self {
            Capture::Matched(m) => m.channels(),
            Capture::Direct(d) => d.channels(),
        }
    }
    async fn read_channels(&mut self, out: &mut [osrf_audio::input::ChannelBlock]) -> Result<(), M::Error> {
        match self {
            Capture::Matched(m) => m.read_channels(out).await,
            Capture::Direct(d) => match d.read_channels(out).await {
                Ok(()) => Ok(()),
                Err(e) => match e {},
            },
        }
    }
    async fn read_channels_group(&mut self, g: usize, out: &mut [osrf_audio::input::ChannelBlock]) -> Result<(), M::Error> {
        match self {
            Capture::Matched(m) => m.read_channels_group(g, out).await,
            Capture::Direct(d) => match d.read_channels_group(g, out).await {
                Ok(()) => Ok(()),
                Err(e) => match e {},
            },
        }
    }
    fn sequence(&self) -> Option<u32> {
        match self {
            Capture::Matched(m) => m.sequence(),
            Capture::Direct(d) => d.sequence(),
        }
    }
}

/// The routes the router starts with: [`ROUTES`], except that the default walk (ADC 1's 0/1)
/// moves to ADC 2's 2/3 when only ADC 2 runs (a rack wired for one ADC on LPI2C1 / J801-3, the
/// first single-ADC wiring).  Saved per-mix routes still replace these (`run_rack_with`).
///
/// A fast boot builds the routes before the M4 has reported the ADCs: it takes the last boot's
/// report (`reset_note::remember_adcs`) until the M4 is ready.
fn boot_routes() -> osrf_audio::input::Routes {
    use osrf_rt1176_ipc::control::adc::RUNNING;
    let ready = osrf_rt1176_ipc::shared().control.ready.load(core::sync::atomic::Ordering::Acquire) != 0;
    let (adc1, adc2) = match reset_note::remembered_adcs() {
        Some((a1, a2)) if FAST_BOOT.load(Relaxed) && !ready => (a1 == RUNNING, a2 == RUNNING),
        _ => (i2s_in::adc_on(1), i2s_in::adc_on(2)),
    };
    if !ROUTES_DEFAULT || adc1 || !adc2 {
        return ROUTES;
    }
    let mut routes = ROUTES;
    for r in routes.iter_mut() {
        for ch in [&mut r.left, &mut r.right] {
            if *ch < 2 {
                *ch += 2;
            }
        }
    }
    defmt::info!("input: only ADC2 runs: the default routes take inputs 2/3");
    routes
}

/// Wait (up to 5 s) for the M4's `ready`, then log the ADCs it found, keep them for a fast
/// boot's routes (`reset_note::remember_adcs`), and start the M7's control and M4 supervisor
/// tasks.
async fn m4_ready(spawner: Spawner) {
    let start = Instant::now();
    while osrf_rt1176_ipc::shared().control.ready.load(core::sync::atomic::Ordering::Acquire) == 0 && start.elapsed().as_secs() < 5 {
        radio_off::boot_step();
        Timer::after_millis(20).await;
    }
    boot_mark::set(boot_mark::M4_READY);
    defmt::info!("M4 ready {} at {} Hz (its DWT over 10 ms of GPT1)", osrf_rt1176_ipc::shared().control.ready.load(core::sync::atomic::Ordering::Acquire), osrf_rt1176_ipc::shared().m4_hz.load(core::sync::atomic::Ordering::Acquire));
    log_adcs();
    let c = &osrf_rt1176_ipc::shared().control;
    reset_note::remember_adcs(c.adc1.load(Relaxed), c.adc2.load(Relaxed));
    spawner.spawn(control_core::task().unwrap());
    spawner.spawn(m4_restart::task().unwrap());
    PROGRESS.store(3, Relaxed);
}

/// [`m4_ready`] beside the stream (a fast boot).
#[embassy_executor::task]
async fn m4_ready_task(spawner: Spawner) {
    m4_ready(spawner).await
}

/// What the M4 found of the two ADCs (`control.adc1` / `control.adc2`), once at boot.
fn log_adcs() {
    let c = &osrf_rt1176_ipc::shared().control;
    log_adc("ADC1 (LPI2C4 J802-1/3, 0x4A, DOUT J801-2)", "0/1", c.adc1.load(Relaxed));
    log_adc("ADC2 (LPI2C1 J802-5/6, 0x4A, DOUT J801-3)", "2/3", c.adc2.load(Relaxed));
}

fn log_adc(which: &str, inputs: &str, state: u32) {
    use osrf_rt1176_ipc::control::adc;
    match state {
        adc::RUNNING => defmt::info!("{=str}: ACK, configured, running: inputs {=str} live", which, inputs),
        adc::NOT_RUNNING => defmt::warn!("{=str}: ACK and configured but NOT running (no BCK/LRCK lock?): inputs {=str} silent", which, inputs),
        adc::NO_ACK => defmt::warn!("{=str}: NO ACK (absent, or no pull-ups on its bus): inputs {=str} silent", which, inputs),
        adc::BUS_ERROR => defmt::warn!("{=str}: bus error (a line held low, or a timeout): inputs {=str} silent", which, inputs),
        a => defmt::warn!("{=str}: no report from the M4 ({}): inputs {=str} silent", which, a, inputs),
    }
}

/// The M7 clock raise's findings (board::core_clock), and the core clock counted: DWT cycles
/// over 200 ms of GPT1, independent of the CCM's observer (the bring-up app's).
fn log_core_clock(r: &Result<board::core_clock::Report, board::core_clock::Report>) {
    match r {
        Ok(r) => defmt::info!(
            "M7 raised to {=u32} Hz (ARM PLL /2 x 133): {}",
            board::core_clock::M7_HZ,
            r
        ),
        Err(r) => defmt::error!(
            "M7 NOT raised ({=str}): {}",
            match r.timed_out {
                0 => "the DCDC is setpoint-controlled, CTRL0 bit 31",
                1 => "the DCDC's DC_OK never came",
                2 => "the M7's body bias never reported OK",
                _ => "the ARM PLL never locked; back on the ROM's root",
            },
            r
        ),
    }
    let t0 = time::now_us();
    while time::now_us() == t0 {}
    let t1 = t0.wrapping_add(1);
    let c1 = cortex_m::peripheral::DWT::cycle_count();
    let span = if FAST_BOOT.load(Relaxed) { 20_000 } else { 200_000 };
    while time::now_us().wrapping_sub(t1) < span {}
    let c2 = cortex_m::peripheral::DWT::cycle_count();
    let t2 = time::now_us();
    let hz = (c2.wrapping_sub(c1) as u64 * 1_000_000 / t2.wrapping_sub(t1) as u64) as u32;
    defmt::info!(
        "core clock counted: {=u32} Hz (DWT cycles over {=u32} ms of GPT1)",
        hz,
        span / 1000
    );
    i2s_in::set_core_hz(hz);
}

/// The radio off, the panic logged and the logger polled 50 ms so it gets out (to a host that
/// has the port open), a note for the next boot (`reset_note::KIND_PANIC`, its line and
/// column), then a reset (the radio stays off through the boot; a panic while streaming comes
/// back as a fast boot, any other with the USB update window).
const PANIC_FLUSH_US: u32 = 50_000;

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    cortex_m::interrupt::disable();
    let sdn = radio_off::radio_off();
    defmt::error!(
        "radio off: SDN pad reads {} (1 = high = shutdown)",
        sdn as u8
    );
    defmt::error!("PANIC: {}", defmt::Display2Format(info));
    // USER LED 3 (red): GPIO12 bit 4 (GPIO_LPSR_04)
    // SAFETY: the panic path owns the machine
    let gpio12 = unsafe { &*ral::gpio::GPIO12 };
    gpio12.GDIR.write(gpio12.GDIR.read() | (1 << 4));
    gpio12.DR_SET.write(1 << 4);
    let (line, col) = info.location().map_or((0, 0), |l| (l.line(), l.column()));
    reset_note::leave(reset_note::KIND_PANIC, line, col);
    let start = time::now_us();
    while time::now_us().wrapping_sub(start) < PANIC_FLUSH_US {
        poll_log();
        radio_off::refresh();
    }
    update::reset()
}
