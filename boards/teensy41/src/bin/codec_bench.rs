// SPDX-License-Identifier: AGPL-3.0-or-later
//! Codec throughput benchmark on the Teensy 4.1 (i.MX RT1062, Cortex-M7 @600 MHz).
//! Runs `osrf-app-codec-bench::run` -- every shipping preset, DWT-timed -- and
//! reports cycles per mix + percent of one core over **defmt on the USB CDC port**
//! (`imxrt-log`; a stock Teensy 4.1 has no SWD pads, so no RTT).  RADIO-FREE:
//! this is the number the D40 4-stereo-mix budget rests on, and it needs no radio
//! in hand.
//!
//! The logger is polled from `main` (the shape L0 proved on this board; the
//! interrupt-driven modes never transmitted here): the bench takes a hook that
//! polls for ~20 ms after every result it logs, so nothing runs inside a timed
//! interval and nothing overflows the buffer.
//!
//! Flash + read: see README.md (`teensy_loader_cli`, then `defmt-print` on the
//! CDC port).  Plug the reader in BEFORE pressing the button if you want the first
//! lines: the bench starts ~1 s after boot.
#![no_std]
#![no_main]

use teensy4_bsp as bsp;
use teensy4_panic as _;

use bsp::board;
use bsp::hal::pit::Channel;

defmt::timestamp!("{=u32}", cortex_m::peripheral::DWT::cycle_count());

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

    // Interrupts::Disabled is the mode L0 proved on this board; the PIT ISR below does the polling
    // the logger is polled from this thread only, exactly as the L0 image that works on this board
    let mut poller = imxrt_log::defmt::usbd(usb, imxrt_log::Interrupts::Disabled)
        .ok()
        .expect("USB logger initialised once");
    // flush: a burst of polls (tens of ms) so every frame the bench just logged goes out before
    // it computes again; count-based so it needs no timer of its own
    let flush = |poller: &mut imxrt_log::Poller| {
        for _ in 0..40_000u32 {
            poller.poll();
        }
    };

    // give the host ~1 s to enumerate the CDC port and attach a reader before the first lines
    const ONE_S: u32 = board::PERCLK_FREQUENCY;
    pit.set_load_timer_value(Channel::Chan0, ONE_S);
    pit.set_interrupt_enable(Channel::Chan0, false);
    pit.enable(Channel::Chan0);
    while !pit.is_elapsed(Channel::Chan0) {
        poller.poll();
    }
    pit.clear_elapsed(Channel::Chan0);
    pit.disable(Channel::Chan0);

    // run the bench again and again (LED on while measuring) so a host reader that attaches
    // late still sees a complete pass; 5 s of heartbeat between passes
    let mut pass: u32 = 0;
    loop {
        pass += 1;
        led.set();
        defmt::info!(
            "Teensy 4.1 / i.MX RT1062 -- codec bench pass {}, ARM {} Hz (M7)",
            pass,
            board::ARM_FREQUENCY
        );
        flush(&mut poller);
        osrf_app_codec_bench::run_with(board::ARM_FREQUENCY, &mut || flush(&mut poller));
        defmt::info!("codec bench pass {} complete", pass);
        flush(&mut poller);
        led.clear();
        for i in 0..5 {
            pit.set_load_timer_value(Channel::Chan0, ONE_S);
            pit.enable(Channel::Chan0);
            while !pit.is_elapsed(Channel::Chan0) {
                poller.poll();
            }
            pit.clear_elapsed(Channel::Chan0);
            pit.disable(Channel::Chan0);
            defmt::info!("idle {}/5", i + 1);
        }
    }
}
