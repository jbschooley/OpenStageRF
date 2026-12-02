// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![no_main]

//! Pico 2 + Si4463 bench transmitter (plan step C / A4): brings the module
//! up through the packet-mode Phy adapter, logs `PART_INFO`, then sends
//! one packet per second.  Pair with `pico2_radio_rx`.
//!
//! `CONFIG` is `Si446xConfig::BENCH_470` on the WDS table
//! `gfsk2_100k_50k_30m` (2-GFSK, 100 kb/s; see
//! `drivers/radio/si446x/tables/README.md`).

use embassy_executor::Spawner;
use embassy_time::Timer;
use osrf_board_pico2 as board;
use osrf_phy_api::Phy;
use osrf_phy_si446x_packet::{Si446xConfig, Si446xPhy};

use defmt_rtt as _;
use panic_probe as _;

const CONFIG: Si446xConfig = Si446xConfig::BENCH_470;

#[embassy_executor::main]
async fn main(_spawner: Spawner) {
    let mut r = board::resources();
    defmt::info!("OpenStageRF Si4463 bench TX — Pico 2");
    let mut phy = Si446xPhy::new(&mut r.si4463);
    if let Err(e) = phy.configure(&CONFIG).await {
        defmt::error!("radio configure failed: {}", defmt::Debug2Format(&e));
        loop {
            Timer::after_millis(1000).await;
        }
    }
    let part = *phy.radio().part();
    defmt::info!(
        "Si{=u16:x} rev {=u8:#04x} rom {=u8:#04x}; {} Hz, {} sym/s, PA level {}, table {} bytes",
        part.part,
        part.chip_rev,
        part.rom_id,
        CONFIG.setup.frequency_hz,
        CONFIG.setup.symbol_rate,
        CONFIG.setup.tx_power_level,
        CONFIG.setup.table.len()
    );
    osrf_app_radio_bench::run_tx_phy(&mut phy, &mut r.status_led).await
}
