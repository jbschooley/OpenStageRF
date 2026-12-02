// SPDX-License-Identifier: AGPL-3.0-or-later
//! L1, plan (a): the configuration channel on **LPUART6** while `imxrt-log`
//! keeps USB1 for the `defmt` log -- the shipped shape if a host is unhappy
//! with `usb_config`'s two-port composite.
//!
//! Wiring: Teensy 4.1 **pin 0 = RX1** (GPIO_AD_B0_03, LPUART6_RX) and
//! **pin 1 = TX1** (GPIO_AD_B0_02, LPUART6_TX), 3.3 V logic, **115200 8N1**
//! (bsp `board::lpuart` from the 24 MHz UART root).  A USB-serial adapter's TX
//! goes to pin 0, its RX to pin 1, GND to GND.  Received characters are echoed
//! so a plain terminal works.  Protocol: `boards/teensy41/src/config_protocol.rs`
//! (`help`, `version`, `uptime`, `echo`, `log`, `stats`).
//!
//! The UART is polled from the main loop next to the USB logger (no
//! interrupts): the receive FIFO is drained whenever `RECEIVE_FULL` is set,
//! transmit bytes go out one at a time on `TRANSMIT_EMPTY`.
//!
//! Status: builds for `thumbv7em-none-eabihf`; NOT flashed or run on hardware.
//! Unverified: `board::lpuart`'s pin pairing (pin 1 as TX, pin 0 as RX -- from
//! the `teensy4-pins` table: GPIO_AD_B0_02 ALT2 = LPUART6_TX, GPIO_AD_B0_03
//! ALT2 = LPUART6_RX) and the 115200 divider the bsp computes.

#![no_std]
#![no_main]

use teensy4_bsp as bsp;
use teensy4_panic as _;

use bsp::board;
use bsp::hal;
use bsp::hal::lpuart::Status;
use bsp::hal::pit::Channel;

#[path = "../config_protocol.rs"]
mod config_protocol;
use config_protocol::{greeting, handle_line, LineBuf, Reply, Stats};

const BAUD: u32 = 115_200;

// --- a microsecond clock (GPT1 on PERCLK = 1 MHz) ---------------------------------------------------

const _: () = assert!(board::PERCLK_FREQUENCY == 1_000_000);

struct Clock {
    gpt: hal::gpt::Gpt,
    last: u32,
    high: u64,
}

impl Clock {
    fn new(mut gpt: hal::gpt::Gpt) -> Self {
        gpt.set_clock_source(hal::gpt::ClockSource::PeripheralClock);
        gpt.set_divider(1);
        gpt.set_mode(hal::gpt::Mode::FreeRunning);
        gpt.set_reset_on_enable(true);
        gpt.enable();
        Clock { gpt, last: 0, high: 0 }
    }
    fn now_us(&mut self) -> u64 {
        let c = self.gpt.count();
        if c < self.last {
            self.high += 1 << 32;
        }
        self.last = c;
        self.high | c as u64
    }
}

fn log_flush(poller: &mut imxrt_log::Poller) {
    for _ in 0..40_000u32 {
        poller.poll();
    }
}

fn wait_for_host_ms(pit: &mut hal::pit::Pit, poller: &mut imxrt_log::Poller, ms: u32) {
    pit.set_load_timer_value(Channel::Chan1, board::PERCLK_FREQUENCY / 1_000 * ms);
    pit.enable(Channel::Chan1);
    while !pit.is_elapsed(Channel::Chan1) {
        poller.poll();
    }
    pit.clear_elapsed(Channel::Chan1);
    pit.disable(Channel::Chan1);
}

#[bsp::rt::entry]
fn main() -> ! {
    let board::Resources {
        pins,
        mut gpio2,
        mut pit,
        gpt1,
        usb,
        lpuart6,
        ..
    } = board::t41(board::instances());
    let led = board::led(&mut gpio2, pins.p13);
    let mut poller = imxrt_log::defmt::usbd(usb, imxrt_log::Interrupts::Disabled)
        .ok()
        .expect("USB logger initialised once");
    pit.set_interrupt_enable(Channel::Chan1, false);
    wait_for_host_ms(&mut pit, &mut poller, 2000);
    let mut clock = Clock::new(gpt1);

    // LPUART6: TX on pin 1, RX on pin 0.
    let uart = board::lpuart(lpuart6, pins.p1, pins.p0, BAUD);

    defmt::info!(
        "OpenStageRF uart_config -- Teensy 4.1: defmt log on USB (imxrt-log), config line protocol on LPUART6 pins 0 (RX1) / 1 (TX1) at {=u32} 8N1 (UART root {=u32} Hz)",
        BAUD,
        board::UART_FREQUENCY
    );
    log_flush(&mut poller);

    let mut line = LineBuf::new();
    let mut stats = Stats::default();
    let mut pending: Option<(Reply, usize)> = Some((greeting(b"LPUART6 115200 8N1"), 0));
    let mut last_beat = clock.now_us();
    let mut beats: u32 = 0;

    loop {
        poller.poll();

        // Transmit: one byte per free slot.
        if let Some((reply, sent)) = pending.as_mut() {
            if uart.status().contains(Status::TRANSMIT_EMPTY) {
                uart.write_byte(reply.as_bytes()[*sent]);
                *sent += 1;
                stats.tx_bytes = stats.tx_bytes.wrapping_add(1);
                if *sent >= reply.len {
                    pending = None;
                }
            }
        }

        // Receive: drain what arrived; echo while idle.
        if uart.status().contains(Status::RECEIVE_FULL) {
            let b = uart.read_data().raw() as u8;
            stats.rx_bytes = stats.rx_bytes.wrapping_add(1);
            if pending.is_none() && uart.status().contains(Status::TRANSMIT_EMPTY) {
                match b {
                    b'\r' | b'\n' => {}
                    0x08 | 0x7F => uart.write_byte(0x08),
                    _ => uart.write_byte(b),
                }
            }
            if let Some(l) = line.push(b) {
                if pending.is_none() {
                    let reply = handle_line(l, clock.now_us(), &mut stats, b"LPUART6 115200 8N1", b"usb-log via imxrt-log");
                    let mut r = Reply::new();
                    r.push(b"\r\n");
                    r.push(reply.as_bytes());
                    pending = Some((r, 0));
                }
            }
        }

        let now = clock.now_us();
        if now - last_beat >= 1_000_000 {
            last_beat = now;
            beats += 1;
            led.toggle();
            if beats % 5 == 0 {
                defmt::info!(
                    "uptime {=u64} s, uart rx={=u32} tx={=u32} lines={=u32} unknown={=u32}",
                    now / 1_000_000,
                    stats.rx_bytes,
                    stats.tx_bytes,
                    stats.lines,
                    stats.unknown
                );
            }
        }
    }
}
