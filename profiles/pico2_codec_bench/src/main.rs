// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![no_main]

//! Codec cost on the RP2350 (150 MHz, one core): runs every shipping
//! preset through a second of synthetic audio and logs microseconds per
//! block for encode and decode.  A stereo mix on the rack costs the
//! encode figure per block; the 1U rack's four mixes must fit with the
//! transport in 333 µs, or spread over the second core.

use embassy_executor::Spawner;
use embassy_time::Timer;
use osrf_board_pico2 as board;

use defmt_rtt as _;
use panic_probe as _;

#[embassy_executor::main]
async fn main(_spawner: Spawner) {
    let _r = board::resources();
    defmt::info!("codec bench — Pico 2");
    osrf_app_codec_bench::run(embassy_rp::clocks::clk_sys_freq());
    defmt::info!("codec bench done");
    loop {
        Timer::after_secs(60).await;
    }
}
