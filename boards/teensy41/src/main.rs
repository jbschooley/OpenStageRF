// SPDX-License-Identifier: AGPL-3.0-or-later
//! Teensy 4.1 (i.MX RT1062) radio bring-up: read the Si4463's `part_info()` over
//! LPSPI and blink the LED to report the result — the first milestone from
//! `docs/build_guides/teensy_imxrt_bringup.md`. No FlexIO, no async runtime: the
//! blocking LPSPI is wrapped as an async `SpiBus` (`BlockingAsyncSpi`) and the
//! async Si446x driver is driven with `osrf_phy_api::block_on`.
//!
//! LED (pin 13): **fast blink** = part 0x4463 read back (radio + SPI good);
//! **slow blink** = the SPI call errored or returned the wrong part.
//!
//! **What is verified vs. what needs the hardware:** the radio/codec stack (this
//! driver included) compiles for the M7 target, and `BlockingAsyncSpi` + the
//! `block_on` bring-up below are the real, reusable glue. The one part to confirm
//! on the bench is `board_init()` — the exact `teensy4-bsp` calls for the LPSPI4
//! pins, the SDN GPIO and the LED — against the crate version you pull and your
//! module's wiring. Everything outside `board_init()` is final.

#![no_std]
#![no_main]

use teensy4_panic as _;

/// Minimal `no_std` `block_on`: poll the future to completion. Our `BlockingAsyncSpi`
/// never actually pends (the transfer runs synchronously), so this resolves in one
/// poll; a real async runtime replaces it for the streaming firmware.
fn block_on<F: core::future::Future>(mut f: F) -> F::Output {
    use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
    fn noop(_: *const ()) {}
    fn clone(_: *const ()) -> RawWaker {
        RawWaker::new(core::ptr::null(), &VT)
    }
    static VT: RawWakerVTable = RawWakerVTable::new(clone, noop, noop, noop);
    let waker = unsafe { Waker::from_raw(RawWaker::new(core::ptr::null(), &VT)) };
    let mut cx = Context::from_waker(&waker);
    let mut f = unsafe { core::pin::Pin::new_unchecked(&mut f) };
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

/// Si4463 module crystal frequency (a plain XO on the DX-LR30-style modules, not
/// a TCXO — see [[dx_lr30_no_tcxo]]).
const SI4463_XO_HZ: u32 = 30_000_000;

// --- reusable glue (final) ------------------------------------------------------------------

/// Wrap a blocking `embedded-hal` SPI bus as an `embedded-hal-async` one: each
/// call runs the blocking transfer and returns `Ready`. Enough to drive the async
/// Si446x driver from `block_on` for bring-up; a DMA-backed async LPSPI replaces
/// it for the streaming firmware.
pub struct BlockingAsyncSpi<S>(pub S);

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

/// Busy-wait delay wrapped as `embedded-hal-async` `DelayNs` (fine for the
/// millisecond settling the driver needs at bring-up; ~600 MHz core).
pub struct BusyDelay;
impl embedded_hal_async::delay::DelayNs for BusyDelay {
    async fn delay_ns(&mut self, ns: u32) {
        cortex_m::asm::delay(ns / 3);
    }
}

// --- board init + the bring-up ---------------------------------------------------------------
//
// LPSPI4 on the Teensy 4.1 header: SCK p13 (shared with the LED, so no status LED here),
// SDO/MOSI p11, SDI/MISO p12.  p10 is a plain GPIO chip select (the Si446x command/response
// protocol keeps nSEL low across the 0x44 + read-back, which the driver does as one
// `transaction`; the LPSPI's hardware PCS would toggle between the operations).  SDN p9, nIRQ p6
// (unused by PART_INFO).  Module: Ashining AS10-M4463D (Si4463, 30 MHz crystal, +20 dBm, no PA).

use teensy4_bsp as bsp;

use bsp::board;
use bsp::hal;
use bsp::hal::pit::Channel;

fn log_flush(poller: &mut imxrt_log::Poller) {
    for _ in 0..40_000u32 {
        poller.poll();
    }
}

/// Wait for the host to enumerate the CDC port, polling the logger.
fn wait_for_host_ms(pit: &mut hal::pit::Pit, poller: &mut imxrt_log::Poller, ms: u32) {
    pit.set_load_timer_value(Channel::Chan1, board::PERCLK_FREQUENCY / 1_000 * ms);
    pit.enable(Channel::Chan1);
    while !pit.is_elapsed(Channel::Chan1) {
        poller.poll();
    }
    pit.clear_elapsed(Channel::Chan1);
    pit.disable(Channel::Chan1);
}

const _: () = assert!(board::PERCLK_FREQUENCY == 1_000_000);
const SPI_HZ: u32 = 1_000_000;

#[bsp::rt::entry]
fn main() -> ! {
    let board::Resources {
        mut pins,
        mut gpio2,
        mut pit,
        lpspi4,
        usb,
        ..
    } = board::t41(board::instances());
    let mut poller = imxrt_log::defmt::usbd(usb, imxrt_log::Interrupts::Disabled)
        .ok()
        .expect("USB logger initialised once");
    pit.set_interrupt_enable(Channel::Chan1, false);
    wait_for_host_ms(&mut pit, &mut poller, 2000);
    defmt::info!("OpenStageRF radio_partinfo -- Teensy 4.1 LPSPI4 -> AS10-M4463D (Si4463): reset, POWER_UP, PART_INFO");
    log_flush(&mut poller);

    // SPI bus: LPSPI4 at 1 MHz, mode 0 (the HAL default), software CS on p10, SDN on p9
    hal::iomuxc::lpspi::prepare(&mut pins.p13);
    hal::iomuxc::lpspi::prepare(&mut pins.p11);
    hal::iomuxc::lpspi::prepare(&mut pins.p12);
    let mut spi = hal::lpspi::Lpspi::without_pins(lpspi4);
    spi.disabled(|spi| spi.set_clock_hz(board::LPSPI_FREQUENCY, SPI_HZ));
    let cs = gpio2.output(pins.p10).ok().expect("p10 is a GPIO2 pin");
    cs.set();
    let sdn = gpio2.output(pins.p9).ok().expect("p9 is a GPIO2 pin");
    sdn.set();
    defmt::info!("LPSPI4 up: {=u32} Hz from a {=u32} Hz root, CS p10 high, SDN p9 high", SPI_HZ, board::LPSPI_FREQUENCY);
    log_flush(&mut poller);

    let dev = embedded_hal_bus::spi::ExclusiveDevice::new(BlockingAsyncSpi(spi), cs, BusyDelay)
        .ok()
        .expect("CS idle high");
    let mut radio =
        osrf_radio_si446x::Si446x::new(dev, sdn, osrf_radio_si446x::NoIrq, BusyDelay, SI4463_XO_HZ);

    match block_on(radio.reset()) {
        Ok(()) => defmt::info!("reset: SDN pulsed, CTS seen"),
        Err(e) => defmt::error!("reset: {}", defmt::Debug2Format(&e)),
    }
    log_flush(&mut poller);
    let mut pass = 0u32;
    loop {
        let r = if pass == 0 {
            block_on(radio.power_up(osrf_radio_si446x::Xtal::Crystal))
        } else {
            block_on(radio.part_info())
        };
        match r {
            Ok(pi) => defmt::info!(
                "PART_INFO #{=u32}: part 0x{=u16:04x} rev {=u8:#04x} build {=u8} id {=u16:#06x} customer {=u8} rom {=u8} -> {=str}",
                pass, pi.part, pi.chip_rev, pi.part_build, pi.id, pi.customer, pi.rom_id,
                if pi.part == 0x4463 { "Si4463 OK" } else { "unexpected part" }
            ),
            Err(e) => defmt::error!("PART_INFO #{=u32}: {}", pass, defmt::Debug2Format(&e)),
        }
        log_flush(&mut poller);
        pass += 1;
        wait_for_host_ms(&mut pit, &mut poller, 2000);
    }
}
