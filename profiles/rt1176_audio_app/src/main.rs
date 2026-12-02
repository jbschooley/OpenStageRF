// SPDX-License-Identifier: AGPL-3.0-or-later
//! First i.MX RT1176 audio bring-up, on SoMLabs' VisionCB-RT1176-STD v1.2 carrier with a
//! VisionSOM-RT1176: SAI1 as the I2S master at 48 kHz (MCLK 12.288 MHz from the audio PLL) into
//! the carrier's NAU88C22, set up over LPI2C5; SAI1 transmit and receive by DMA; a 1 kHz tone
//! at -20 dBFS to the headphone jack J600, or, after a press of any of S801-S804, the microphone
//! (J600's mic contact) looped back to the headphones; defmt logs over USB CDC or LPUART2
//! (`log` in the profile); USER LED 2 (green) blinks at 1 Hz, USER LED 1 (amber) shows
//! loopback, USER LED 3 (red) means the codec did not answer or a DMA error.
//!
//! Status: runs on the board (2026-10-15): the tone and the loopback heard, SAI1 at 48 kHz
//! (README, "Clock checks").
//!
//! The pin map is `osrf_board_rt1176::pinmap::visioncb` (`pinmap = "visioncb"`, build.rs).
//!
//! The M7 runs at 798 MHz (`board::core_clock`, raised at boot) with both caches on; with
//! `--features capacity-bench` the image runs the rack capacity bench (`bench.rs`,
//! CAPACITY.md) after an 8 s USB-update window.
//!
//! Dual core (DUAL_CORE_PLAN, `m4.rs`): the M7 serves USB (log and updates, as before) for a
//! window after boot ([`USB_WINDOW_US`], 8 s in the bench image), then starts the Cortex-M4
//! from the image embedded in this one.  With `usb_core = "m4"` (the default) it first detaches
//! from USB1 and hands it to the M4, which from then on sends this core's log (defmt bytes passed
//! through a ring in shared OCRAM) and takes firmware updates, writing the NOR while the audio
//! keeps running; this core then never touches USB or the NOR again (an MPU region forbids the
//! NOR).  With `usb_core = "m7"` the M7 keeps USB and the M4 only reports.  A host that starts
//! an update inside the window is served by the M7 (the path proven before the M4 existed), so a
//! power cycle always brings back an update path this core runs.

#![no_std]
#![no_main]

mod audio;
#[cfg(feature = "capacity-bench")]
mod bench;
#[cfg(all(feature = "capacity-bench", not(osrf_log = "usb")))]
compile_error!("the capacity bench needs log = \"usb\" (its USB update window keeps the board updatable)");
mod i2c_guard;
mod m4;
mod rate;
mod time;
#[cfg(osrf_log = "usb")]
mod update;

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use critical_section::Mutex;
use osrf_board_rt1176 as board;
use osrf_driver_audio_nau88c22::{Config as CodecConfig, Nau88c22};

use board::clocks::{self, lpcg, mux, root};
use board::hal;
use board::pads::{self, ctl};
/// The pin map `pinmap` names (build.rs; this bring-up takes only `visioncb`).
#[cfg(osrf_pinmap = "visioncb")]
use board::pinmap::visioncb as map;
use board::ral;

/// The VisionSOM's boot block (Winbond W25Q128FW), at 0x3000_0400 through imxrt-rt's `.fcb`.
#[no_mangle]
#[link_section = ".fcb"]
pub static FLEXSPI_CONFIGURATION_BLOCK: imxrt_boot_gen::serial_flash::nor::ConfigurationBlock =
    board::fcb::VISIONSOM_QSPI;

/// The logger's poller, polled from the main loop and the panic handler.
static POLLER: Mutex<RefCell<Option<imxrt_log::Poller>>> = Mutex::new(RefCell::new(None));

/// USB1 is the M4's (`usb_core = "m4"`, after the window): the log goes through the shared ring.
static USB_HANDED: AtomicBool = AtomicBool::new(false);
/// USB goes to the M4 after the window: `usb_core = "m4"`, unless the last boot fell back
/// (`m4::Supervisor`), decided at boot.
static USB_TO_M4: AtomicBool = AtomicBool::new(false);
/// The hand-over's watch (`m4::Supervisor`), once USB is the M4's.
static SUPERVISOR: Mutex<RefCell<Option<m4::Supervisor>>> = Mutex::new(RefCell::new(None));

/// The log out: polled to USB by this core, or (after the hand-over) passed to the M4.
fn poll_log() {
    let handed = USB_HANDED.load(Relaxed);
    critical_section::with(|cs| {
        if let Some(p) = POLLER.borrow(cs).borrow_mut().as_mut() {
            if handed {
                m4::forward_log(p);
            } else {
                p.poll();
                // the updater's replies that found the logger's one raw slot taken
                #[cfg(osrf_log = "usb")]
                update::flush_replies();
            }
        }
    });
}

/// How long after the logger starts the M7 serves USB alone before the M4 is started (and,
/// with `usb_core = "m4"`, given USB).
#[cfg(not(feature = "capacity-bench"))]
const USB_WINDOW_US: u32 = 5_000_000;
#[cfg(feature = "capacity-bench")]
const USB_WINDOW_US: u32 = 8_000_000;

/// Start the M4 (`m4.rs`); with `usb_core = "m4"` hand it USB1 first: this core detaches
/// (USBCMD RS = 0, the host sees the device leave), stops polling the USB backend, and from here
/// on forwards its log through the shared ring; the M4 resets and re-initialises the controller
/// and the PHY (imxrt-usbd's `initialize`).  Then the NOR is forbidden to this core.
fn start_m4() {
    let to_m4 = USB_TO_M4.load(Relaxed);
    #[cfg(osrf_usb_core = "m4")]
    if to_m4 {
        defmt::info!("dual core: handing USB1 to the M4 (the port goes away and comes back, served by the M4)");
        flush_log(100_000);
        // SAFETY: USB1, which the logger owned; it is no longer polled after this
        let usb = unsafe { ral::usb::USB1::instance() };
        ral::modify_reg!(ral::usb, usb, USBCMD, RS: 0);
        USB_HANDED.store(true, Relaxed);
    }
    let cmd = if to_m4 { osrf_rt1176_ipc::cmd::USB } else { 0 };
    let started = m4::start(cmd);
    if started.alive_after_us.is_some() && started.m4_layout == osrf_rt1176_ipc::LAYOUT && started.copy_ok {
        defmt::info!("M4 started: {}", started);
    } else {
        defmt::error!("M4 start: {}", started);
    }
    if to_m4 {
        m4::forbid_nor();
        let now = time::now_us();
        critical_section::with(|cs| *SUPERVISOR.borrow(cs).borrow_mut() = Some(m4::Supervisor::new(now)));
    }
}

/// After the hand-over: the M4's USB must come up and its loop keep running, else note the
/// fallback and reset (`m4::Supervisor`; the next boot keeps USB on the M7).  An update the M4
/// is writing or has just written is not a fallback (`osrf_rt1176_ipc::supervise`).
fn supervise() {
    use osrf_rt1176_ipc::supervise::{StuckWhy, Verdict};
    let now = time::now_us();
    let v = critical_section::with(|cs| SUPERVISOR.borrow(cs).borrow_mut().as_mut().map(|s| s.check(now)));
    match v {
        None | Some(Verdict::Ok) => {}
        Some(Verdict::Fallback(why)) => {
            defmt::error!("dual core: {=str}: resetting, and the next boot keeps USB on the M7", why.text());
            m4::set_fallback(why);
            flush_log(300_000);
            m4::allow_nor();
            hard_reset();
        }
        Some(Verdict::Reset) => {
            defmt::error!("dual core: the M4 wrote and verified an update but did not reset the chip in 3 s: resetting (no fallback)");
            flush_log(300_000);
            m4::allow_nor();
            hard_reset();
        }
        Some(Verdict::Stuck(StuckWhy::WriteTooLong)) => {
            defmt::error!("dual core: the M4 has been writing an update for 60 s; NOT resetting (the NOR may hold no bootable image)")
        }
        Some(Verdict::Stuck(StuckWhy::NorUnsafe)) => {
            defmt::error!("dual core: the M4 stopped after an update write began without FLASH OK; NOT resetting (the NOR may hold no bootable image; do not power off)")
        }
    }
}

/// The boot's hand-over decision, for the repeated status lines (`m4::take_fallback`).
fn log_fallback(fallback: Option<u32>) {
    if let Some(why) = fallback {
        defmt::warn!(
            "dual core: this boot keeps USB on the M7 (the last one reset because: {=str})",
            m4::fallback_text(why)
        );
    }
}

/// No firmware update in progress on this core's USB path (the M4 is not started mid-update).
fn update_idle() -> bool {
    #[cfg(osrf_log = "usb")]
    return update::idle();
    #[cfg(not(osrf_log = "usb"))]
    true
}

/// The M4's requests (`ipc::req`): leave for the boot ROM's serial downloader, or reset.
#[cfg(not(osrf_log = "usb"))]
fn m4_requests() {}

/// The M4's requests (`ipc::req`): leave for the boot ROM's serial downloader, or reset.
#[cfg(osrf_log = "usb")]
fn m4_requests() {
    match m4::take_request() {
        osrf_rt1176_ipc::req::SERIAL_DOWNLOADER => {
            defmt::warn!("134 baud (seen by the M4): leaving for the boot ROM's serial downloader (USB SDP)");
            audio::stop();
            flush_log(200_000);
            m4::allow_nor();
            update::serial_downloader();
        }
        osrf_rt1176_ipc::req::RESET => {
            defmt::warn!("the M4 asks for a reset");
            flush_log(200_000);
            m4::allow_nor();
            update::reset();
        }
        _ => {}
    }
}

/// defmt over USB1 CDC (imxrt-log's backend, as the Teensy's): the USB clock gate on and the
/// PHY's PLL started (imxrt-hal's 1170 `usbphy::restart_pll`); imxrt-usbd does the controller.
#[cfg(osrf_log = "usb")]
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

/// defmt over LPUART2 at 115200 8N1 by DMA channel 7 (imxrt-log's backend): the carrier's
/// console through J903 to its LPC11U35's USB serial port.
#[cfg(osrf_log = "uart")]
fn start_log(
    ccm: &ral::ccm::CCM,
    tx: &mut map::ConsoleTx,
    rx: &mut map::ConsoleRx,
) -> imxrt_log::Poller {
    use pads::sig::{UartRx, UartTx};
    clocks::set_gate(ccm, lpcg::LPUART2, false);
    clocks::set_root(ccm, root::LPUART2, mux::OSC_24M, 1);
    clocks::set_gate(ccm, lpcg::LPUART2, true);
    clocks::set_gate(ccm, lpcg::EDMA, true);
    pads::set_ctl(tx, ctl::DSE_HIGH);
    pads::set_ctl(rx, ctl::PUE | ctl::PUS_UP);
    pads::mux::<UartTx<{ map::LPUART }>, _>(tx);
    pads::mux::<UartRx<{ map::LPUART }>, _>(rx);
    // SAFETY: LPUART2, only the logger's
    let mut uart = hal::lpuart::Lpuart::without_pins(unsafe { ral::lpuart::LPUART2::instance() });
    uart.disable(|u| u.set_baud(&hal::lpuart::Baud::compute(clocks::OSC_HZ, 115_200)));
    // SAFETY: the DMA controller's channels; audio drives channels 0 and 1 by register, the
    // logger gets 7
    let mut channels = hal::dma::channels(unsafe { ral::dma::DMA::instance() }, unsafe {
        ral::dmamux::DMAMUX::instance()
    });
    let ch = channels[7].take().unwrap();
    match imxrt_log::defmt::lpuart(uart, ch, imxrt_log::Interrupts::Disabled) {
        Ok(p) => p,
        Err(_) => panic!("the logger starts once"),
    }
}

/// A pin map pad on its GPIO port: the map's `checks()` already proved the port at compile time.
fn on_port<T, E>(r: Result<T, E>) -> T {
    match r {
        Ok(t) => t,
        Err(_) => panic!("pin map GPIO port"),
    }
}

/// A pad's control register, for the loop over the buttons.
trait PadCtl {
    fn set(&mut self, value: u32);
}

impl<P: board::iomuxc::Iomuxc> PadCtl for P {
    fn set(&mut self, value: u32) {
        pads::set_ctl(self, value);
    }
}

/// Codec set-up attempts before the board carries on without one (red LED on), and the wait
/// between them.  The first attempt waits out the controller's bus-busy window
/// (`i2c_guard::TimedLpi2c::wait_idle`); the retries cover anything else transient.
const CODEC_TRIES: u32 = 10;
const CODEC_RETRY_MS: u32 = 20;

/// The NAU88C22 driver takes an async I2C bus; LPI2C5 is imxrt-hal's blocking one.
struct BlockingI2c<T>(T);

impl<T: embedded_hal::i2c::ErrorType> embedded_hal_async::i2c::ErrorType for BlockingI2c<T> {
    type Error = T::Error;
}

impl<T: embedded_hal::i2c::I2c> embedded_hal_async::i2c::I2c for BlockingI2c<T> {
    async fn transaction(
        &mut self,
        address: u8,
        operations: &mut [embedded_hal::i2c::Operation<'_>],
    ) -> Result<(), Self::Error> {
        self.0.transaction(address, operations)
    }
}

#[imxrt_rt::entry]
// the bench image never leaves bench::run: the main loop below is unreachable there
#[cfg_attr(feature = "capacity-bench", allow(unreachable_code, unused_variables, unused_mut))]
fn main() -> ! {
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
    time::init(&ccm);
    let mut pins = map::take(hal::iomuxc::into_pads(iomuxc, iomuxc_lpsr));
    // pads first, while `pins` is whole
    audio::pins(&mut pins);
    // buttons to GND through 100R, no pull-ups on the carrier: the pads' own (weak) pull-ups
    for pad_ctl in [
        &mut pins.s801 as &mut dyn PadCtl,
        &mut pins.s802,
        &mut pins.s803,
        &mut pins.s804,
    ] {
        pad_ctl.set(ctl::PUE | ctl::PUS_UP);
    }

    // The M7 to 798 MHz (board::core_clock: core supply to 1.125 V, FBB, ARM PLL), before
    // anything else depends on its speed; GPT1 times the waits.  The root the boot ROM left is
    // in the report.
    let m7_raise = board::core_clock::raise_m7(&analog, &ccm, time::now_us);

    // Caches on (the boot ROM leaves the D-cache as it was; it is logged below): code, data and
    // the stack are in the TCMs, which the caches do not cover, so they serve OCRAM (the codec
    // states some benches keep there) and the NOR.  The audio DMA buffers in OCRAM are an MPU
    // region of their own, not cacheable (audio::mpu_uncached), set up before the cache is on.
    // SAFETY: main owns the core peripherals
    let mut cp = unsafe { cortex_m::Peripherals::steal() };
    let dcache_was_on = cortex_m::peripheral::SCB::dcache_enabled();
    let icache_was_on = cortex_m::peripheral::SCB::icache_enabled();
    if dcache_was_on {
        cp.SCB.disable_dcache(&mut cp.CPUID);
    }
    audio::mpu_uncached(&mut cp.MPU);
    m4::mpu_regions(&mut cp.MPU);
    m4::guard_unpopulated(&mut cp.MPU);
    let fallback = m4::take_fallback();
    // the reset's cause (SRC SRSR, write 1 to clear): which core's request, a lockup, a watchdog
    // SAFETY: SRC's reset status register, read and cleared once here
    let srsr = unsafe {
        let r = 0x40C0_4010 as *mut u32;
        let v = core::ptr::read_volatile(r);
        core::ptr::write_volatile(r, v);
        v
    };
    USB_TO_M4.store(cfg!(osrf_usb_core = "m4") && fallback.is_none(), Relaxed);
    cp.SCB.enable_icache();
    cp.SCB.enable_dcache(&mut cp.CPUID);
    // the cycle counter, for the core-clock check below and the benches
    cp.DCB.enable_trace();
    cp.DWT.enable_cycle_counter();

    // LEDs: pad high = LED on (the carrier's 74LVC14 inverters sink the LED current)
    // SAFETY: GPIO12, GPIO9 and GPIO10, only main's
    let mut gpio12 = hal::gpio::Port::new(unsafe { ral::gpio::GPIO12::instance() });
    let mut gpio9 = hal::gpio::Port::new(unsafe { ral::gpio::GPIO9::instance() });
    // Keep the radio/peripheral supply available through USB-A, including after updates.
    let _usb_host_power = on_port(map::enable_usb_host_power(pins.usb_host_power, &mut gpio9));
    let mut gpio10 = hal::gpio::Port::new(unsafe { ral::gpio::GPIO10::instance() });
    const LP: u8 = map::LED_PORT;
    let led_loop = on_port(gpio12.output::<_, LP>(pins.led1));
    let led_beat = on_port(gpio12.output::<_, LP>(pins.led2));
    let led_err = on_port(gpio12.output::<_, LP>(pins.led3));
    let led4 = on_port(gpio12.output::<_, LP>(pins.led4));
    led4.clear();
    led_err.set();
    const P10: u8 = map::S801_S802_PORT;
    const P9: u8 = map::S803_S804_PORT;
    let buttons = [
        on_port(gpio10.input::<_, P10>(pins.s801)),
        on_port(gpio10.input::<_, P10>(pins.s802)),
        on_port(gpio9.input::<_, P9>(pins.s803)),
        on_port(gpio9.input::<_, P9>(pins.s804)),
    ];

    // ERR050396: USB writes to this core's TCM need IOMUXC_GPR28[CACHE_USB] clear (m4.rs)
    let gpr28 = m4::usb_tcm_errata();
    #[cfg(osrf_log = "usb")]
    let poller = start_log(&ccm);
    #[cfg(osrf_log = "uart")]
    let poller = start_log(&ccm, &mut pins.console_tx, &mut pins.console_rx);
    critical_section::with(|cs| *POLLER.borrow(cs).borrow_mut() = Some(poller));
    let (difprog, cpuid) = m4::chip_ids();
    defmt::info!(
        "chip: MISC_DIFPROG {=u32:#010x} (0x001170b0 RT1170A, 0x001170c0 RT1170B), CPUID {=u32:#010x}; IOMUXC_GPR28 at boot {=u32:#010x}, CACHE_USB (bit 13) cleared (ERR050396)",
        difprog,
        cpuid,
        gpr28
    );
    let log_started_us = time::now_us();
    // firmware updates arrive on the log port (update.rs, tools/rt1176_update.py)
    #[cfg(osrf_log = "usb")]
    {
        // the boot FCB and image tag, copied before anything can write the NOR
        update::capture_boot_header();
        imxrt_log::set_host_rx(update::on_host_bytes);
    }
    defmt::info!(
        "OpenStageRF {=str}: i.MX RT1176 on the VisionCB carrier, pin map visioncb",
        env!("OSRF_PROFILE_NAME")
    );
    let rom_m7_root = match &m7_raise {
        Ok(r) | Err(r) => r.m7_root_before,
    };
    defmt::info!(
        "boot ROM left: M7 root {=u32:#x}, bus root {=u32:#x}, D-cache {=bool}, I-cache {=bool} (both on now; audio DMA buffers an uncached MPU region)",
        rom_m7_root,
        clocks::root_control(&ccm, root::BUS),
        dcache_was_on,
        icache_was_on
    );
    log_core_clock(&m7_raise);

    // audio clocks first: the codec wants MCLK running
    audio::clocks(&ccm, &analog);
    let mclk_on_us = time::now_us();
    defmt::info!(
        "audio PLL ctrl {=u32:#x} (bit 29 = locked), SAI1 root {=u32:#x}",
        analog.audio_pll_ctrl(),
        clocks::root_control(&ccm, root::SAI1)
    );

    // LPI2C5 at 100 kHz from the 24 MHz crystal; open-drain pads with their pull-ups as a
    // fallback (the bus's resistors are not on the carrier's codec sheet)
    {
        use pads::sig::{I2cScl, I2cSda};
        clocks::set_gate(&ccm, lpcg::LPI2C5, false);
        clocks::set_root(&ccm, root::LPI2C5, mux::OSC_24M, 1);
        clocks::set_gate(&ccm, lpcg::LPI2C5, true);
        const I2C: u32 = ctl::ODE_LPSR | ctl::PUE | ctl::PUS_UP;
        pads::set_ctl(&mut pins.scl, I2C);
        pads::set_ctl(&mut pins.sda, I2C);
        pads::mux::<I2cScl<{ map::LPI2C }>, _>(&mut pins.scl);
        pads::mux::<I2cSda<{ map::LPI2C }>, _>(&mut pins.sda);
    }
    // the controller, then its first bus-busy window waited out; the bus freed by hand only if
    // it stays busy (a reset in the middle of a transfer can leave the codec holding SDA): a
    // hand recovery on an idle bus made the codec NACK the next START (i2c_guard module doc)
    let bus = i2c_guard::Bus::of(&pins.scl, &pins.sda);
    let timing = hal::lpi2c::Timing::ideal(clocks::OSC_HZ, hal::lpi2c::ClockSpeed::KHz100);
    // SAFETY: LPI2C5, the codec's bus, only main's
    let lpi2c5 =
        hal::lpi2c::Lpi2c::without_pins(unsafe { ral::lpi2c::LPI2C5::instance() }, &timing);
    let mut lpi2c5 = i2c_guard::TimedLpi2c::new(lpi2c5, bus);
    let mut idle_wait = lpi2c5.wait_idle(1_000);
    let mut boot_recovery = None;
    if let Err(s) = idle_wait {
        defmt::warn!(
            "codec i2c: bus still busy 1 ms after the enable ({}): recovering it by hand",
            defmt::Debug2Format(&s)
        );
        let r = lpi2c5.recover();
        i2c_guard::log_recovery("at boot", &r);
        boot_recovery = Some(r);
        idle_wait = lpi2c5.wait_idle(1_000);
    }
    match idle_wait {
        Ok(w) => defmt::info!(
            "codec i2c: bus idle {=u32} us after the controller's enable (BUS_BUSY seen from {=?} to {=?} us)",
            w.idle_at_us,
            w.busy_from_us,
            w.busy_to_us
        ),
        Err(s) => defmt::warn!(
            "codec i2c: bus still busy 1 ms after the enable ({}); trying anyway",
            defmt::Debug2Format(&s)
        ),
    }
    let mut codec = Nau88c22::new(BlockingI2c(lpi2c5));
    let mut codec_attempt = 0u32;
    let mut codec_ok = false;
    let mut first_error = None;
    for attempt in 1..=CODEC_TRIES {
        codec_attempt = attempt;
        match embassy_futures::block_on(codec.init(&CodecConfig::VISIONCB, &mut time::Delay)) {
            Ok(()) => {
                defmt::info!(
                    "NAU88C22 up on attempt {=u32}: I2S slave, 48 kHz from MCLK, headphones and mic",
                    attempt
                );
                codec_ok = true;
                break;
            }
            Err(e) => {
                defmt::error!(
                    "NAU88C22 init failed (attempt {=u32} of {=u32}): {}",
                    attempt,
                    CODEC_TRIES,
                    defmt::Debug2Format(&e)
                );
                first_error.get_or_insert(e);
                time::delay_us(CODEC_RETRY_MS * 1000);
            }
        }
    }
    if !codec_ok {
        defmt::error!("no codec after {=u32} tries: running without it (reboot to try again)", CODEC_TRIES);
    }

    audio::start();
    if codec_ok {
        led_err.clear();
    }
    defmt::info!("SAI1 running: 1 kHz tone at -20 dBFS; any of S801-S804 toggles mic loopback");

    // the clocks as the CCM's observers measure them (rate.rs), after the codec and audio are
    // up (each takes up to 200 ms, the logger polled meanwhile); logged again every 10 s
    let observed = [
        rate::observe_hz(rate::sig::PLL_AUDIO_OUT, poll_log),
        rate::observe_hz(rate::sig::SAI1_CLK_ROOT, poll_log),
        rate::observe_hz(rate::sig::GPT1_CLK_ROOT, poll_log),
        rate::observe_hz(rate::sig::M7_CLK_ROOT, poll_log),
    ];
    let log_observed = || {
        defmt::info!(
            "measured (CCM_OBS): audio PLL {=u32} Hz, SAI1 root {=u32} Hz (MCLK; 12288000 wanted), GPT1 root {=u32} Hz, M7 root {=u32} Hz",
            observed[0],
            observed[1],
            observed[2],
            observed[3]
        )
    };
    log_observed();

    // feature capacity-bench: 8 s of plain running (a USB update can come in), then the M4 is
    // started (and given USB, `usb_core = "m4"`), then the bench for good (src/bench.rs); the
    // audio interrupt keeps playing meanwhile.  Passes 1, 3, 5... run with the M4 serving USB
    // only, passes 2, 4, 6... with the M4 also writing the NOR (m4.rs, DC3)
    #[cfg(feature = "capacity-bench")]
    {
        led_err.clear();
        while time::now_us().wrapping_sub(log_started_us) < USB_WINDOW_US || !update::idle() {
            poll_log();
            usb_requests();
        }
        start_m4();
        log_core_clock(&m7_raise);
        log_observed();
        let hz = observed[3];
        defmt::info!("capacity bench at the CCM observer's M7 root, {=u32} Hz", hz);
        let watch = RefCell::new(m4::Watch::new());
        // the hand-over bench (RT1176_HANDOFF.md): the pass-start lines below go out before a
        // host can open the M4's new port, so the reset cause, the fallback and the M4's USB
        // state are repeated every 10 s as well
        let mut last_status = time::now_us();
        bench::run(
            hz,
            &mut || {
                for _ in 0..64 {
                    poll_log();
                }
                if !USB_HANDED.load(Relaxed) {
                    usb_requests();
                }
                watch.borrow_mut().events();
                m4_requests();
                supervise();
                if time::now_us().wrapping_sub(last_status) >= 10_000_000 {
                    last_status = time::now_us();
                    watch.borrow_mut().report();
                    defmt::info!("boot: SRC SRSR {=u32:#010x} (the reset's cause)", srsr);
                    log_fallback(fallback);
                }
            },
            &mut |pass| {
                watch.borrow_mut().report();
                m4::log_started();
                defmt::info!("boot: SRC SRSR {=u32:#010x} (the reset's cause)", srsr);
                log_fallback(fallback);
                if cfg!(osrf_usb_core = "m4") {
                    let flash = pass % 2 == 0;
                    m4::set_cmd(osrf_rt1176_ipc::cmd::FLASH_TEST, flash);
                    defmt::info!(
                        "cap bench pass {=u32}: the M4 serves USB{=str}",
                        pass,
                        if flash { " and writes the NOR (erase + program + verify, 4 KiB a pass)" } else { " only" }
                    );
                }
            },
        );
    }

    let mut frame_rate = rate::FrameRate::start();
    let mut reports = 0u32;
    let mut last_beat = time::now_us();
    let mut last_report = last_beat;
    let mut last_halves = audio::HALVES.load(Relaxed);
    let mut was_pressed = false;
    let mut pressed_at = 0u32;
    let mut m4_started = false;
    let mut watch = m4::Watch::new();
    loop {
        poll_log();
        #[cfg(osrf_log = "usb")]
        if !USB_HANDED.load(Relaxed) {
            usb_requests();
        }
        let now = time::now_us();
        if m4_started {
            watch.events();
            m4_requests();
            supervise();
        } else if now.wrapping_sub(log_started_us) >= USB_WINDOW_US && update_idle() {
            start_m4();
            m4_started = true;
        }
        // a press (any button low), debounced to one toggle per 50 ms of release
        let pressed = buttons.iter().any(|b| !b.is_set());
        if pressed && !was_pressed && now.wrapping_sub(pressed_at) > 50_000 {
            let lb = !audio::LOOPBACK.load(Relaxed);
            audio::LOOPBACK.store(lb, Relaxed);
            if lb {
                led_loop.set();
            } else {
                led_loop.clear();
            }
            defmt::info!(
                "{=str}",
                if lb {
                    "mic -> headphones"
                } else {
                    "1 kHz tone"
                }
            );
        }
        if pressed != was_pressed {
            pressed_at = now;
        }
        was_pressed = pressed;
        if now.wrapping_sub(last_beat) >= 500_000 {
            last_beat = now;
            led_beat.toggle();
        }
        if now.wrapping_sub(last_report) >= 1_000_000 {
            last_report = now;
            let halves = audio::HALVES.load(Relaxed);
            let (tcsr, rcsr) = audio::status();
            let err = audio::DMA_ERROR.swap(0, Relaxed);
            if err != 0 {
                led_err.set();
            }
            defmt::info!(
                "halves/s {=u32} ({=u32} expected), mic peak {=u32} of 8388607, TCSR {=u32:#x} RCSR {=u32:#x}, DMA ES {=u32:#x}, codec {=str} on attempt {=u32}",
                halves.wrapping_sub(last_halves),
                audio::HALVES_PER_S,
                audio::MIC_PEAK.swap(0, Relaxed),
                tcsr,
                rcsr,
                err,
                if codec_ok { "up" } else { "FAILED" },
                codec_attempt
            );
            last_halves = halves;
            if m4_started {
                watch.report();
            }
            reports += 1;
            // the frame rate every 10 s (the USB comparison is updated every second)
            frame_rate.tick(reports % 10 == 0);
            if reports % 10 == 0 {
                log_observed();
                m4::log_started();
                defmt::info!("boot: SRC SRSR {=u32:#010x} (the reset's cause, reference manual SRC chapter)", srsr);
                log_fallback(fallback);
                // the boot's I2C findings again: the boot lines are often gone before a host
                // opens the port (README)
                defmt::info!(
                    "boot i2c: recovery {}, idle wait {}, codec {=str} on attempt {=u32}, first error {}, first failed transaction {} (MCLK on at {=u32} us)",
                    defmt::Debug2Format(&boot_recovery),
                    defmt::Debug2Format(&idle_wait),
                    if codec_ok { "up" } else { "FAILED" },
                    codec_attempt,
                    defmt::Debug2Format(&first_error),
                    defmt::Debug2Format(&i2c_guard::first_failure()),
                    mclk_on_us
                );
            }
        }
    }
}

/// The M7 clock raise's findings (board::core_clock), and the core clock counted: DWT cycles
/// over 200 ms of GPT1 (the 24 MHz crystal), independent of the CCM's observer.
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
    defmt::info!(
        "fuses: 7 {=u32:#010x} (FBB_DISABLE bit 4), 18 {=u32:#010x} (SI_REV 27:24), 19 {=u32:#010x} (SPEED_GRADING: M7 1:0, M4 3:2)",
        board::core_clock::fuse(7),
        board::core_clock::fuse(18),
        board::core_clock::fuse(19)
    );
    let hz = core_hz_counted(200_000);
    defmt::info!("core clock counted: {=u32} Hz (DWT cycles over 200 ms of GPT1)", hz);
}

/// The core clock in Hz: DWT cycles over `us` microseconds of GPT1, the logger polled meanwhile
/// is not (the count must not be interrupted by long work; interrupts may run).
pub fn core_hz_counted(us: u32) -> u32 {
    let t0 = time::now_us();
    while time::now_us() == t0 {}
    let t1 = t0.wrapping_add(1);
    let c1 = cortex_m::peripheral::DWT::cycle_count();
    while time::now_us().wrapping_sub(t1) < us {}
    let c2 = cortex_m::peripheral::DWT::cycle_count();
    let t2 = time::now_us();
    (c2.wrapping_sub(c1) as u64 * 1_000_000 / t2.wrapping_sub(t1) as u64) as u32
}

/// Poll the logger for `us` microseconds (works with interrupts masked: GPT1 is read, not waited on).
fn flush_log(us: u32) {
    let start = time::now_us();
    while time::now_us().wrapping_sub(start) < us {
        poll_log();
    }
}

/// Requests from the host on the USB log port: a staged firmware image to write (update.rs), or
/// the CDC port opened at 134 baud (as the Teensy apps' reboot request): the boot ROM's serial
/// downloader.
#[cfg(osrf_log = "usb")]
fn usb_requests() {
    check_staged();
    if let Some(got) = update::poll_timeout() {
        defmt::warn!("update: the host stopped sending ({=usize} bytes taken); dropped, waiting for a new header", got);
    }
    if let Some((len, crc)) = update::pending() {
        defmt::warn!("update: {=usize} bytes received, CRC {=u32:#010x}; audio stopped, writing the NOR", len, crc);
        audio::stop();
        flush_log(200_000);
        // the NOR is written by the boot ROM's driver and read back over AHB: no data cache
        // in the way (disable_dcache cleans and invalidates it first)
        {
            // SAFETY: main's core peripherals; nothing else runs now
            let mut cp = unsafe { cortex_m::Peripherals::steal() };
            cp.SCB.disable_dcache(&mut cp.CPUID);
        }
        write_staged(len, crc);
        // failed: no reset (after an erase the NOR holds no bootable image); the audio stays
        // stopped and interrupts masked, and this loop serves the log and takes the update again
        loop {
            poll_log();
            check_staged();
            if let Some(got) = update::poll_timeout() {
                defmt::warn!("update: the host stopped sending ({=usize} bytes taken); dropped", got);
            }
            if let Some((len, crc)) = update::pending() {
                write_staged(len, crc);
            }
            if imxrt_log::HOST_DATA_RATE.load(Relaxed) == 134 {
                defmt::warn!("134 baud: leaving for the boot ROM's serial downloader (USB SDP)");
                flush_log(200_000);
                update::serial_downloader();
            }
        }
    }
    if imxrt_log::HOST_DATA_RATE.load(Relaxed) == 134 {
        defmt::warn!("134 baud: leaving for the boot ROM's serial downloader (USB SDP)");
        audio::stop();
        flush_log(200_000);
        update::serial_downloader();
    }
}

/// The receive-time checks of a fully received image (`update::check_step`), a few steps per
/// call, interrupts on (this app's audio is an interrupt; it keeps playing meanwhile).
#[cfg(osrf_log = "usb")]
fn check_staged() {
    match update::check_step(200) {
        Some(update::Checked::Passed { len, crc, us, longest_us, steps, .. }) => defmt::info!(
            "update: {=usize} bytes (CRC {=u32:#010x}) received and checked in {=u32} us ({=u32} steps, longest {=u32} us)",
            len,
            crc,
            us,
            steps,
            longest_us
        ),
        Some(update::Checked::Refused(update::Failed(step, status))) => {
            defmt::warn!("update: refused at receive, step {=u32} status {=i32}; nothing written", step, status)
        }
        None => {}
    }
}

/// Write a staged image (`update::apply`, the audio already stopped): verified, reset the chip;
/// failed, report it and return with the updater waiting for a new header.
#[cfg(osrf_log = "usb")]
fn write_staged(len: usize, crc: u32) {
    let r = update::apply(len, crc);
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
    flush_log(500_000);
    if r.is_ok() {
        update::reset();
    }
    update::restart();
}

/// Log the panic, keep polling the logger for ~2 s so it gets out, then hold the red LED on.
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    cortex_m::interrupt::disable();
    defmt::error!("PANIC: {}", defmt::Display2Format(info));
    let start = time::now_us();
    while time::now_us().wrapping_sub(start) < 2_000_000 {
        poll_log();
    }
    // the bench image resets instead of holding: its 8 s USB-update window comes back (the
    // on-board debugger may not be connected to recover a board stuck here)
    #[cfg(feature = "capacity-bench")]
    update::reset();
    // SAFETY: the panic path owns the machine; GPIO12 bit 4 is USER LED 3 (GPIO_LPSR_04)
    let gpio12 = unsafe { ral::gpio::GPIO12::instance() };
    ral::modify_reg!(ral::gpio, gpio12, GDIR, |g| g | (1 << 4));
    ral::write_reg!(ral::gpio, gpio12, DR_SET, 1 << 4);
    loop {
        cortex_m::asm::wfi();
    }
}

/// A HardFault (a stack overflow runs off the bottom of DTCM; a read of the NOR after it was
/// forbidden, `m4::forbid_nor`) resets after ~2 s instead of spinning, so the USB-update window
/// comes back (the on-board debugger may not be connected to recover a board stuck here).
#[cortex_m_rt::exception]
unsafe fn HardFault(_ef: &cortex_m_rt::ExceptionFrame) -> ! {
    let start = time::now_us();
    while time::now_us().wrapping_sub(start) < 2_000_000 {}
    hard_reset()
}

/// A system reset, whichever log the image has.
fn hard_reset() -> ! {
    #[cfg(osrf_log = "usb")]
    update::reset();
    #[cfg(not(osrf_log = "usb"))]
    {
        // SAFETY: SRC SRMR, as update::reset: let SYSRESETREQ reset the system
        unsafe {
            let srmr = 0x40C0_4004 as *mut u32;
            core::ptr::write_volatile(srmr, core::ptr::read_volatile(srmr) & !(3 << 12));
        }
        cortex_m::peripheral::SCB::sys_reset()
    }
}
