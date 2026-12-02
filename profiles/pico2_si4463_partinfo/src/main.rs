// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pico 2 + Si4463 module (AS10-M4463D on SPI1, see `boards/pico2`): `reset`, `POWER_UP`
//! with the 30 MHz crystal, then `PART_INFO` every 2 s on the RTT log.  The Pico-side
//! twin of `boards/teensy41`'s `radio_partinfo`.

#![no_std]
#![no_main]

use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use osrf_board_pico2 as board;
use osrf_radio_si446x::Xtal;

use defmt_rtt as _;
use panic_probe as _;

#[embassy_executor::main]
async fn main(_spawner: Spawner) {
    let mut r = board::resources();
    defmt::info!("OpenStageRF si4463_partinfo -- Pico 2 SPI1 -> AS10-M4463D: reset, POWER_UP, PART_INFO");
    match r.si4463.reset().await {
        Ok(()) => defmt::info!("reset: SDN pulsed, CTS seen"),
        Err(e) => defmt::error!("reset: {}", defmt::Debug2Format(&e)),
    }
    let mut pass = 0u32;
    loop {
        let res = if pass == 0 { r.si4463.power_up(Xtal::Crystal).await } else { r.si4463.part_info().await };
        match res {
            Ok(pi) => defmt::info!(
                "PART_INFO #{}: part 0x{:04x} rev {:#04x} build {} id {:#06x} customer {} rom {} -> {}",
                pass, pi.part, pi.chip_rev, pi.part_build, pi.id, pi.customer, pi.rom_id,
                if pi.part == 0x4463 { "Si4463 OK" } else { "unexpected part" }
            ),
            Err(e) => defmt::error!("PART_INFO #{}: {}", pass, defmt::Debug2Format(&e)),
        }
        pass += 1;
        let _ = r.status_led.toggle();
        Timer::after(Duration::from_secs(2)).await;
    }
}
