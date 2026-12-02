// SPDX-License-Identifier: AGPL-3.0-or-later
//! L0 of `BRINGUP_PLAN.md`: blink the Teensy 4.1's LED (pin 13) at 1 Hz and
//! stream `defmt` over the USB CDC port.
//!
//! The Teensy 4.1 brings out no SWD/JTAG pads, so `defmt-rtt` + probe-rs are not
//! an option on this board; `imxrt-log`'s USB CDC backend is the replacement.
//! This is a blocking `main` with USB interrupts left disabled: the logger's
//! `Poller` is driven from the loop, the same shape as imxrt-hal's
//! `hal_logging.rs` example.  PIT channel 0 paces the blink.
//!
//! Read the log on the host with `defmt-print` (see README.md).
//!
//! Status: builds for `thumbv7em-none-eabihf`; NOT yet flashed or run on hardware.

#![no_std]
#![no_main]

use teensy4_bsp as bsp;
use teensy4_panic as _;

use bsp::board;
use bsp::hal::pit::Channel;

/// PIT channel that paces the blink.
const BLINK: Channel = Channel::Chan0;
/// Half a period at 1 Hz, in PERCLK ticks (the PIT's clock).
const HALF_PERIOD_TICKS: u32 = board::PERCLK_FREQUENCY / 1_000 * 500;

#[bsp::rt::entry]
fn main() -> ! {
    let board::Resources {
        pins,
        mut gpio2,
        mut pit,
        usb,
        ..
    } = board::t41(board::instances());

    let led = board::led(&mut gpio2, pins.p13);

    // defmt -> circular buffer -> USB CDC.  Interrupts disabled: we poll below.
    let mut poller = imxrt_log::defmt::usbd(usb, imxrt_log::Interrupts::Disabled)
        .ok()
        .expect("USB logger initialised once");

    pit.set_load_timer_value(BLINK, HALF_PERIOD_TICKS);
    pit.set_interrupt_enable(BLINK, false);
    pit.enable(BLINK);

    defmt::info!(
        "OpenStageRF blink_usb_log -- Teensy 4.1 / i.MX RT1062, ARM {} Hz, PERCLK {} Hz",
        board::ARM_FREQUENCY,
        board::PERCLK_FREQUENCY
    );

    let mut tick: u32 = 0;
    loop {
        poller.poll();
        if pit.is_elapsed(BLINK) {
            while pit.is_elapsed(BLINK) {
                pit.clear_elapsed(BLINK);
            }
            led.toggle();
            tick = tick.wrapping_add(1);
            if tick % 4 == 0 {
                defmt::info!("tick {=u32}", tick);
            }
        }
    }
}
