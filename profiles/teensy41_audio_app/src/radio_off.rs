// SPDX-License-Identifier: AGPL-3.0-or-later
//! The rack's radio off whenever the firmware stops driving it, and the watchdog that catches a
//! hung transmit path.
//!
//! 2026-10-14: rebooted into the bootloader (134 baud, `bkpt #251`) the rack's Si4463 kept
//! sending an unmodulated carrier one deviation below 470 MHz (measured with the xG28): nothing
//! took SDN high, so the chip stayed in TX with its data line still.  The bootloader chip takes
//! over by halting the core over JTAG (PJRC's MKL02 page), which leaves the GPIO driving SDN low;
//! the bench module has no pull-up on it.  A watchdog or software reset would have left it low
//! too: those "cold" resets clear the GPIO (SDN becomes an input) but not the pad settings
//! (i.MX RT1060 reference manual rev 3, SRC, table 21-3), and the pad's reset setting is the
//! keeper (SW_PAD_CTL_PAD_GPIO_B0_11 = 0x10B0), which holds the last level.
//!
//! [`radio_off`] drives SDN (pin 9, GPIO_B0_11 = GPIO2_IO11, active high) high, gives its pad a
//! 47k pull-up in place of the keeper, so a cold reset afterwards leaves it pulled high, and stops
//! the FlexIO1 transmitter, with plain register writes: no allocation, no lock, no executor, so
//! it is safe from the panic handler, the fault handlers and an interrupt.  Called
//! * at boot, right after the board's resources are taken: a reset that left SDN low does not
//!   keep the carrier up through the 2 s USB wait, and the pull-up is on the pad from here;
//! * before the reboot into the bootloader (`usb_poll`);
//! * first thing in the panic handler;
//! * in `HardFault` (nothing here enables the configurable faults, so they escalate to it) and in
//!   `DefaultHandler` (an interrupt with no handler), which then spin until the watchdog resets
//!   the chip (or forever when it is not armed);
//! * from the watchdog's own interrupt, 128 bus clocks before its reset.
//!
//! It also stops the SAI1 clocks (BCLK on 21, MCLK on 23).  2026-10-14 bench (xG28, RX only):
//! after a panic or a fault the carrier stopped at once, but a weak line stayed on 470.0 MHz
//! (~41 dB under the carrier) until the watchdog's reset.  Most likely not the Si4463
//! (inference from the measured sweeps, unverified): the line came and went with two others at
//! 466.9 and 479.2 MHz (receiver A: all three ~5 dB over the floor, ~-120 dBm): off through each
//! boot's 2 s USB wait, on from the boot's radio and SAI set-up (20 ms apart then, too close for
//! the 0.21 s readings to tell apart), on through the stream and after the panic, off at the
//! reset and in HalfKay.  The SAI as I2S master runs BCLK at 3.072 MHz: 152 x = 466.944, 153 x
//! = 470.016, 156 x = 479.232 MHz (152 and 156 are also MCLK's 38th and 39th).  The SDN write
//! is the same on every path (this function) and took the carrier down on all of them, and a
//! running synthesizer needs SDN low.  The bench test: the post-panic air with the SAI stopped.
//!
//! The watchdog is the RTWDOG (WDOG3; i.MX RT1060 reference manual, RTWDOG chapter): unlike
//! WDOG1/2 it can be turned off again (CS[UPDATE]), which the reboot into the bootloader needs
//! (nothing says HalfKay feeds or resets it).  Two phases:
//! * boot ([`boot_arm`], first thing in main): [`BOOT_TIMEOUT_MS`], refreshed by
//!   [`boot_step`] at main's step boundaries and in its retry loops, so a boot that stops
//!   (2026-10-14: the studio ADC's I2C, with the radio configured) resets instead of sitting
//!   there with USB dead;
//! * run ([`run_phase`], once the radio is configured, the last step before the stream):
//!   [`TIMEOUT_MS`], fed by the bit port's `write` ([`feed`]): a feed proves the pump is
//!   producing frames and the port's interrupt is draining them to the radio.

use crate::{bsp, hal, interrupt, ral};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

/// SDN's bit in GPIO2 (Teensy pin 9 = GPIO_B0_11 = GPIO2_IO11), as main takes it.
const SDN_BIT: u32 = 11;
const _: () = assert!(<bsp::pins::t41::P9 as hal::iomuxc::gpio::Pin<2>>::OFFSET == SDN_BIT);
/// GPIO_B0_11's GPIO function (ALT5).
const SDN_GPIO_ALT: u32 = <bsp::pins::t41::P9 as hal::iomuxc::gpio::Pin<2>>::ALT;

/// The last [`radio_off`] read SDN's pad back high.
static SDN_READ_HIGH: AtomicBool = AtomicBool::new(false);

/// Shut the radio down: SDN high (as a GPIO output, whatever the pad was; a 47k pull-up on the
/// pad for when the GPIO lets go), then the FlexIO1 transmitter and its interrupt off, then the
/// SAI1 clocks (see the module doc).  Register writes only; safe from any context, any number
/// of times, before or after the board's set-up (a peripheral is only written with its clock
/// gate on: an access to a gated one faults).  The Si4463 loses its configuration in shutdown:
/// only a reset and a fresh `configure` (a reboot) bring it back.  Returns whether SDN's pad
/// reads back high (GPIO2 PSR), also kept for [`sdn_read_high`].
///
/// Nothing here talks to the chip over SPI (a SLEEP or READY command as a second way down):
/// from a fault or the watchdog's interrupt the LPSPI may be mid-transfer for the code that was
/// stopped (its FIFO and the chip's CTS state unknown), a command needs the chip awake (SDN
/// low) to be heard at all, and SDN high is already the chip's lowest state (shutdown: every
/// block off, the configuration lost): there is no state below it to reach.
pub fn radio_off() -> bool {
    use hal::ccm::clock_gate;
    // SAFETY: single-register writes to the SDN pad's GPIO and mux, to the GPIO2/GPIO7 pad
    // select, to clock gates, to FlexIO1's and SAI1's control and to the MCLK direction;
    // whoever owned them is not coming back (a reboot, a panic, a fault) or not yet started
    // (boot)
    unsafe {
        let mut ccm = ral::ccm::CCM::instance();
        // SDN first: the carrier stops here
        if clock_gate::gpio::<2>().get(&ccm) == clock_gate::OFF {
            clock_gate::gpio::<2>().set(&mut ccm, clock_gate::ON);
        }
        let gpio2 = ral::gpio::GPIO2::instance();
        ral::write_reg!(ral::gpio, gpio2, DR_SET, 1 << SDN_BIT);
        ral::modify_reg!(ral::gpio, gpio2, GDIR, |g| g | (1 << SDN_BIT));
        // the pad to GPIO2, not its fast twin GPIO7 (IOMUXC_GPR GPR27, one bit per pad; it
        // resets to 0 = GPIO2 and nothing in these images sets it: this only makes sure)
        let gpr = ral::iomuxc_gpr::IOMUXC_GPR::instance();
        ral::modify_reg!(ral::iomuxc_gpr, gpr, GPR27, |r| r & !(1 << SDN_BIT));
        let iomuxc = ral::iomuxc::IOMUXC::instance();
        ral::write_reg!(ral::iomuxc, iomuxc, SW_MUX_CTL_PAD_GPIO_B0_11, SDN_GPIO_ALT);
        // the reset setting (0x10B0) with the keeper swapped for the 47k pull-up (PUE 1, PUS
        // 01): ~70 uA while the radio runs (SDN driven low), against the Si4463's +-10 uA input
        ral::write_reg!(ral::iomuxc, iomuxc, SW_PAD_CTL_PAD_GPIO_B0_11,
            SRE: 0, DSE: 0b110, SPEED: 0b10, ODE: 0, PKE: 1, PUE: 1, PUS: 0b01, HYS: 0);
        // the bit port: without its interrupt first, a disabled shifter's stale status flag
        // would hold the level-sensitive interrupt and starve the reboot path's log drain
        cortex_m::peripheral::NVIC::mask(interrupt::FLEXIO1);
        if clock_gate::flexio::<1>().get(&ccm) != clock_gate::OFF {
            let flexio1 = ral::flexio::FLEXIO1::instance();
            ral::write_reg!(ral::flexio, flexio1, SHIFTSIEN, 0);
            ral::write_reg!(ral::flexio, flexio1, CTRL, 0);
        }
        // the audio clocks: receiver and transmitter off (as I2S master the receiver drives
        // BCLK and LRCLK), their interrupt first for the same reason as FlexIO's, MCLK's pad
        // back to an input
        cortex_m::peripheral::NVIC::mask(interrupt::SAI1);
        if clock_gate::sai::<1>().get(&ccm) != clock_gate::OFF {
            let sai1 = ral::sai::SAI1::instance();
            ral::write_reg!(ral::sai, sai1, RCSR, 0);
            ral::write_reg!(ral::sai, sai1, TCSR, 0);
        }
        ral::modify_reg!(ral::iomuxc_gpr, gpr, GPR1, SAI1_MCLK_DIR: 0);
    }
    // the pad's level (PSR reads the pad in its GPIO function), long after the writes above
    // SAFETY: a read of GPIO2's pad status
    let high = ral::read_reg!(ral::gpio, unsafe { ral::gpio::GPIO2::instance() }, PSR) & (1 << SDN_BIT) != 0;
    SDN_READ_HIGH.store(high, Ordering::Relaxed);
    high
}

/// What the last [`radio_off`] read back from SDN's pad.
pub fn sdn_read_high() -> bool {
    SDN_READ_HIGH.load(Ordering::Relaxed)
}

// --- the watchdog ----------------------------------------------------------------------------

/// The RTWDOG's run-phase timeout.  The pump writes the port at least once per block (333 us of
/// air) and its longest step was ~350 us (main.rs, `TX_FILL_WORDS`, 2026-09-28); [`feed`]
/// reaches the counter every `FEED_EVERY` writes, ~21 ms at one write per block.  One second
/// is ~50x that, and short enough that a hung rack is off the air (its pre-reset interrupt
/// runs [`radio_off`]; the pad's pull-up should then hold SDN high through the reset, if the
/// RTWDOG's is a cold one that keeps IOMUXC: not checked) and back up in about the time of a
/// boot.  [`run_phase`] starts it when the radio is configured; the first bit-port write came
/// 40 ms after the rack's start-up began on every boot of the 2026-10-14 bench (13 boots, `rack
/// '...'` to `watchdog: ... armed`: 2.4734 -> 2.5137 s and 2.5758 -> 2.6161 s).  A link-mode
/// switch rebuilds the codecs inside the pump's loop and the 5 s stats lines format on the
/// same executor: neither has been timed against this (unverified).
pub const TIMEOUT_MS: u32 = 1000;
/// The boot-phase timeout.  The boot of the 2026-10-14 bench (13 boots, defmt uptime, which
/// starts just before the USB wait): the 2 s USB wait; then (that order) radio configured
/// +67.6 ms, SAI set-up +30.5 ms, the studio ADC's I2C set-up and init +65.5 ms, its wait to
/// run 307 or 409 ms (100 ms polls, up to 3 s by design), the rack's start-up to the first
/// write 40.3 ms.  [`boot_step`] now runs between those steps, in that wait's polls and in the
/// retry loops, and the USB wait is two 1 s halves with a step between, so the longest normal
/// gap is ~1.0 s (a USB half, or the first half and what runs before it: the bsp set-up and
/// the USB controller reset, ~25 ms, not measured).  3 s is ~3x that gap, more than the whole
/// boot after the USB wait (0.5-0.6 s), and a boot that stops is reset within 3 s of its last
/// step.
pub const BOOT_TIMEOUT_MS: u32 = 3000;
/// The RTWDOG's clock: the LPO (CS[CLK] = 1), the 32 kHz crystal's clock on the i.MX RT1060
/// (reference manual rev 3, 58.1; the RC oscillator if the crystal fails).  The run phase's
/// 1 s came out as 1.05-1.3 s from a fault to the USB drop on the 2026-10-14 bench.
const LPO_HZ: u32 = 32_768;
const TOVAL: u32 = (LPO_HZ as u64 * TIMEOUT_MS as u64 / 1000) as u32;
const _: () = assert!(TOVAL <= 0xFFFF, "TOVAL is 16 bits: a longer timeout needs CS[PRES]");
/// The boot phase counts with CS[PRES] = 1: the LPO / 256, 128 Hz.
const BOOT_TOVAL: u32 = (LPO_HZ as u64 / 256 * BOOT_TIMEOUT_MS as u64 / 1000) as u32;
const _: () = assert!(BOOT_TOVAL <= 0xFFFF && BOOT_TOVAL as u64 * 256 * 1000 / LPO_HZ as u64 == BOOT_TIMEOUT_MS as u64);
/// Writes between counter refreshes (see [`TIMEOUT_MS`]).
const FEED_EVERY: u32 = 64;

/// RTWDOG CNT words (32-bit command mode, CS[CMD32EN]).
const UNLOCK: u32 = 0xD928_C520;
const REFRESH: u32 = 0xB480_A602;

/// The watchdog's phase: off, boot or run.
static PHASE: AtomicU8 = AtomicU8::new(PHASE_OFF);
const PHASE_OFF: u8 = 0;
const PHASE_BOOT: u8 = 1;
const PHASE_RUN: u8 = 2;
/// It runs (CS[EN] read back after the last configuration).
static RUNNING: AtomicBool = AtomicBool::new(false);
static WRITES: AtomicU32 = AtomicU32::new(0);
/// CS as the last configuration left it, and whether the watchdog confirmed it (for
/// [`log_state`]: the boot's arming runs before the USB port is up).
static LAST_CS: AtomicU32 = AtomicU32::new(0);
static LAST_OK: AtomicBool = AtomicBool::new(false);

fn rtwdog() -> ral::rtwdog::RTWDOG {
    // SAFETY: the RTWDOG's registers; this module is their only user after the runtime's
    // start-up code turned the watchdog off
    unsafe { ral::rtwdog::RTWDOG::instance() }
}

/// Unlock, then `f` writes the new configuration: interrupts off for that, as the window after
/// the unlock is short (128 bus clocks, reference manual rev 3, 58.3.2.2); `false` if the watchdog never
/// confirmed it (CS[RCS], a few watchdog clocks later: waited for with interrupts on, as the
/// bit port's interrupt has a word, 32 us, to answer in).
fn reconfigure(f: impl FnOnce(&ral::rtwdog::RTWDOG)) -> bool {
    let w = rtwdog();
    let unlocked = cortex_m::interrupt::free(|_| {
        ral::write_reg!(ral::rtwdog, w, CNT, UNLOCK);
        let mut spins = 0u32;
        while ral::read_reg!(ral::rtwdog, w, CS, ULK == 0) {
            spins += 1;
            if spins > 10_000 {
                return false;
            }
        }
        f(&w);
        true
    });
    if !unlocked {
        return false;
    }
    let mut spins = 0u32;
    while ral::read_reg!(ral::rtwdog, w, CS, RCS == 0) {
        spins += 1;
        if spins > 1_000_000 {
            return false;
        }
    }
    true
}

/// (Re)configure and start the watchdog: LPO clock, `toval` counts of it (of LPO / 256 with
/// `prescale`), no window, 32-bit commands, its interrupt on (128 bus clocks before the reset:
/// [`radio_off`]), off while a debugger halts the core, on in the low-power wait mode (an idle
/// core that never wakes is hung too); updatable, so the next phase and the reboot into the
/// bootloader can change it.  `false`, and left as it was, when CS[UPDATE] is 0: the runtime's
/// start-up code turned it off keeping CS[UPDATE] as it found it (CS resets with UPDATE 0;
/// whoever ran before, the boot ROM or the bootloader, decides), and without it the
/// configuration is locked until the next reset.
fn start(toval: u32, prescale: bool, phase: u8) -> bool {
    if ral::read_reg!(ral::rtwdog, rtwdog(), CS, UPDATE == 0) {
        LAST_CS.store(ral::read_reg!(ral::rtwdog, rtwdog(), CS), Ordering::Relaxed);
        LAST_OK.store(false, Ordering::Relaxed);
        return false;
    }
    let ok = reconfigure(|w| {
        ral::write_reg!(ral::rtwdog, w, WIN, 0);
        ral::write_reg!(ral::rtwdog, w, TOVAL, toval);
        ral::write_reg!(ral::rtwdog, w, CS,
            CMD32EN: 1, CLK: 1, EN: 1, INT: 1, UPDATE: 1, WAIT: 1, DBG: 0, STOP: 0, PRES: prescale as u32, WIN: 0, FLG: 1);
    });
    let running = ral::read_reg!(ral::rtwdog, rtwdog(), CS, EN == 1);
    if running {
        // a fresh count in the new phase, whatever the reconfiguration did to the counter
        ral::write_reg!(ral::rtwdog, rtwdog(), CNT, REFRESH);
    }
    RUNNING.store(running, Ordering::Relaxed);
    LAST_CS.store(ral::read_reg!(ral::rtwdog, rtwdog(), CS), Ordering::Relaxed);
    LAST_OK.store(ok && running, Ordering::Relaxed);
    if running {
        PHASE.store(phase, Ordering::Relaxed);
        // SAFETY: the handler below only runs `radio_off`
        unsafe { cortex_m::peripheral::NVIC::unmask(interrupt::RTWDOG) };
    }
    ok && running
}

/// The boot phase, first thing in main (before the USB logger: [`log_state`] reports it once
/// the port is up).
pub fn boot_arm() {
    start(BOOT_TOVAL, true, PHASE_BOOT);
}

/// A boot step done: refresh the boot phase's count.
pub fn boot_step() {
    if PHASE.load(Ordering::Relaxed) == PHASE_BOOT {
        refresh();
    }
}

/// The run phase: the radio is configured and the stream is about to start; from here the bit
/// port's writes feed it ([`feed`]).
pub fn run_phase() {
    WRITES.store(0, Ordering::Relaxed);
    if start(TOVAL, false, PHASE_RUN) {
        defmt::info!("watchdog: RTWDOG run phase, {} ms, fed by the bit port", TIMEOUT_MS);
    } else {
        log_state();
    }
}

/// Say what the watchdog is doing (the boot's arming happens before the port is up).
pub fn log_state() {
    let cs = LAST_CS.load(Ordering::Relaxed);
    let running = RUNNING.load(Ordering::Relaxed);
    let ok = LAST_OK.load(Ordering::Relaxed);
    match PHASE.load(Ordering::Relaxed) {
        PHASE_BOOT if running && ok => {
            defmt::info!("watchdog: RTWDOG boot phase, {} ms, refreshed at each boot step (CS {=u32:#010x})", BOOT_TIMEOUT_MS, cs)
        }
        PHASE_RUN if running && ok => defmt::info!("watchdog: RTWDOG run phase, {} ms (CS {=u32:#010x})", TIMEOUT_MS, cs),
        _ if !running && cs & ral::rtwdog::CS::UPDATE::mask == 0 => {
            defmt::error!("watchdog: RTWDOG not updatable (CS {=u32:#010x}): running without it", cs)
        }
        _ if !running => defmt::error!("watchdog: RTWDOG off (CS {=u32:#010x})", cs),
        _ => defmt::error!("watchdog: RTWDOG did not confirm its configuration (CS {=u32:#010x})", cs),
    }
}

/// From the bit port's `write`: refreshes the run phase every [`FEED_EVERY`] calls.  Thread
/// mode only (the pump's task).  The rack reaches [`run_phase`] before its first write; should
/// a path not, its first write starts the run phase here (as the first write armed it before
/// the boot phase existed).
pub fn feed() {
    if PHASE.load(Ordering::Relaxed) != PHASE_RUN {
        if PHASE.load(Ordering::Relaxed) == PHASE_BOOT {
            run_phase();
        }
        return;
    }
    if !RUNNING.load(Ordering::Relaxed) {
        return;
    }
    let n = WRITES.load(Ordering::Relaxed).wrapping_add(1);
    WRITES.store(n, Ordering::Relaxed);
    if n % FEED_EVERY == 0 {
        ral::write_reg!(ral::rtwdog, rtwdog(), CNT, REFRESH);
    }
}

/// Refresh now if it runs (the panic handler's log drain).
pub fn refresh() {
    if RUNNING.load(Ordering::Relaxed) {
        ral::write_reg!(ral::rtwdog, rtwdog(), CNT, REFRESH);
    }
}

/// Turn the watchdog off (before the reboot into the bootloader, which would not feed it).
pub fn disarm() {
    PHASE.store(PHASE_OFF, Ordering::Relaxed);
    if !RUNNING.swap(false, Ordering::Relaxed) {
        return;
    }
    let ok = reconfigure(|w| {
        ral::modify_reg!(ral::rtwdog, w, CS, EN: 0, INT: 0);
    });
    cortex_m::peripheral::NVIC::mask(interrupt::RTWDOG);
    if !ok {
        defmt::error!("watchdog: RTWDOG did not take the disable");
    }
}

/// The watchdog ran out: the reset follows 128 bus clocks (~0.85 us at 150 MHz) after this
/// handler's vector fetch.  SDN first with one store (GPIO2's clock is on: the boot's
/// [`radio_off`] made sure before the watchdog was armed), then the rest if there is time.
#[imxrt_rt::interrupt]
fn RTWDOG() {
    // SAFETY: a write-1-to-set of SDN's bit
    let gpio2 = unsafe { ral::gpio::GPIO2::instance() };
    ral::write_reg!(ral::gpio, gpio2, DR_SET, 1 << SDN_BIT);
    radio_off();
}

// --- faults ----------------------------------------------------------------------------------

/// A fault (the configurable ones escalate here: nothing sets their SHCSR enables): the radio off,
/// then wait for the watchdog's reset (or forever, as the runtime's own handler would, when it
/// is not armed).
#[imxrt_rt::exception]
unsafe fn HardFault(_frame: &imxrt_rt::ExceptionFrame) -> ! {
    radio_off();
    loop {
        cortex_m::asm::nop();
    }
}

/// An interrupt or exception with no handler of its own (the runtime's default spins): the
/// radio off, then the same.
#[imxrt_rt::exception]
unsafe fn DefaultHandler(_irqn: i16) {
    radio_off();
    loop {
        cortex_m::asm::nop();
    }
}

// --- bench -----------------------------------------------------------------------------------

/// Bench: `OSRF_RACK_SAFETY_TEST=<what>` at build stops the firmware on purpose
/// `OSRF_RACK_SAFETY_TEST_S` seconds (default 20) after the radio is configured, to watch the
/// air: `panic` (a `panic!`), `fault` (a HardFault, `udf`), `hang` (the executor spins:
/// interrupts still run, the watchdog's included) or `hang_irqoff` (spins with interrupts off:
/// the watchdog's interrupt cannot run, so the radio goes off at its reset, by the pad's pull-up
/// if that reset keeps IOMUXC, else by the boot-time [`radio_off`]).  `bootstall` instead stops
/// the boot itself, every boot, where the 2026-10-14 bench's boot stopped (just before the input
/// codec's or ADC's I2C bring-up; the radio is not configured yet), spinning with interrupts
/// on: the boot-phase watchdog resets it [`BOOT_TIMEOUT_MS`] after the last boot step, and the
/// USB watch (main.rs, `usb_watch_start`) keeps the port and the 134-baud reboot answering
/// meanwhile.
pub const SAFETY_TEST: Option<&str> = option_env!("OSRF_RACK_SAFETY_TEST");
pub const SAFETY_TEST_S: u32 = match option_env!("OSRF_RACK_SAFETY_TEST_S") {
    Some(v) => crate::parse_u32(v.as_bytes()),
    None => 20,
};

#[embassy_executor::task]
pub async fn safety_test(what: &'static str, after_s: u32) {
    defmt::warn!("OSRF_RACK_SAFETY_TEST: {} in {} s", what, after_s);
    embassy_time::Timer::after_secs(after_s as u64).await;
    defmt::warn!("OSRF_RACK_SAFETY_TEST: {} now", what);
    embassy_time::Timer::after_millis(100).await; // the line out first
    match what {
        "panic" => panic!("OSRF_RACK_SAFETY_TEST=panic"),
        "fault" => cortex_m::asm::udf(),
        "hang" => loop {
            cortex_m::asm::nop();
        },
        "hang_irqoff" => {
            cortex_m::interrupt::disable();
            loop {
                cortex_m::asm::nop();
            }
        }
        _ => defmt::error!("OSRF_RACK_SAFETY_TEST: {} is none of panic, fault, hang, hang_irqoff, bootstall", what),
    }
}

/// `OSRF_RACK_SAFETY_TEST=bootstall`: stop the boot here (see [`SAFETY_TEST`]).
pub async fn boot_stall() {
    if !matches!(SAFETY_TEST, Some("bootstall")) {
        return;
    }
    defmt::warn!("OSRF_RACK_SAFETY_TEST: bootstall now: the boot spins here (radio not configured); the boot-phase watchdog should reset it in {} ms", BOOT_TIMEOUT_MS);
    embassy_time::Timer::after_millis(100).await; // the line out first
    loop {
        cortex_m::asm::nop();
    }
}
