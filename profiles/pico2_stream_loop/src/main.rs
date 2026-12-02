// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![no_main]

//! Direct-mode loopback on one Pico 2, no radio: the stream framing at
//! 996 kb/s through the PIO transmit and receive programs, clocked by a
//! third state machine.  Jumper GPIO 27 → 1, 27 → 3 and 0 → 2.  Expect
//! ~3000 blocks per second, all with the right payload, one lock, no
//! misses; anything else is a PIO edge or a deframer speed problem.

use embassy_executor::Spawner;
use osrf_board_pico2 as board;

use defmt_rtt as _;
use panic_probe as _;

#[embassy_executor::main]
async fn main(_spawner: Spawner) {
    let r = board::resources();
    defmt::info!(
        "stream loopback — Pico 2; {} b/s on GPIO 27, TX GPIO 0/1, RX GPIO 2/3",
        board::direct::LOOP_BIT_RATE
    );
    let board::Resources {
        direct,
        direct_loop,
        ..
    } = r;
    let (mut tx, mut rx) = direct.into_loopback(direct_loop);
    // the clock state machine runs from here on: the jumpers should carry it to 1 and 3
    let e = board::audio::pin_edges(10, &[27, 1, 3]);
    defmt::info!(
        "jumper check, edges in 10 ms: GPIO27 (clock out) {}, GPIO1 {}, GPIO3 {} (both should match 27)",
        e[0], e[1], e[2]
    );
    osrf_app_stream_bench::run(osrf_stream::DUAL_994K, &mut tx, &mut rx).await
}
