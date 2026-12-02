// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![no_main]

//! Unmodulated carrier from the SX1262 on the Pico 2, 471 MHz at 10 dBm,
//! for as long as the board runs.  Pair with `pico2_pack`, whose start-up
//! RSSI monitor should jump from the noise floor (about −100 dBm) to
//! −30…−60 dBm a metre away if RF leaves this module and enters that one.

use embassy_executor::Spawner;
use embassy_time::Timer;
use osrf_board_pico2 as board;

use defmt_rtt as _;
use panic_probe as _;

const HZ: u32 = 471_000_000;

#[embassy_executor::main]
async fn main(_spawner: Spawner) {
    let mut r = board::resources();
    defmt::info!("SX1262 carrier test — Pico 2; {} Hz", HZ);
    let radio = &mut r.radio0;
    if let Err(e) = radio.init().await {
        defmt::error!("radio init failed: {}", defmt::Debug2Format(&e));
    }
    if let Err(e) = radio.set_frequency(HZ).await {
        defmt::error!("set_frequency failed: {}", defmt::Debug2Format(&e));
    }
    if let Err(e) = radio.set_tx_power(10).await {
        defmt::error!("set_tx_power failed: {}", defmt::Debug2Format(&e));
    }
    match radio.dbg_tx_cw().await {
        Ok(()) => defmt::info!("carrier on"),
        Err(e) => defmt::error!("SetTxContinuousWave failed: {}", defmt::Debug2Format(&e)),
    }
    loop {
        Timer::after_secs(1).await;
        match radio.get_status_raw().await {
            // chip mode bits 6:4 (6 = TX), command status bits 3:1
            Ok((mode, cmd)) => defmt::info!("chip mode {} (6 = TX), command status {}", mode, cmd),
            Err(e) => defmt::warn!("status read failed: {}", defmt::Debug2Format(&e)),
        }
    }
}
