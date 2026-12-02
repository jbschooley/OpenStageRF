// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit maintenance image. The USB host installs this image, it relays the embedded
//! .osp package over the existing I2C wires, then the host restores the normal rack image.
use crate::{board, bsp, i2c_guard, radio_off, ral};
use embassy_time::{Duration, Timer};
struct MaintenanceDelay;
impl embedded_hal_async::delay::DelayNs for MaintenanceDelay {
    async fn delay_ns(&mut self, ns: u32) {
        radio_off::boot_step();
        Timer::after(Duration::from_nanos(ns as u64)).await;
        radio_off::boot_step();
    }
}
use osrf_panel::update::{self, UploadError};
static PACKAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/panel.osp"));
pub async fn run(
    instance: ral::lpi2c::LPI2C3,
    scl: bsp::pins::t41::P16,
    sda: bsp::pins::t41::P17,
) -> ! {
    radio_off::radio_off();
    let mut timed = i2c_guard::timed(instance, scl, sda, board::Lpi2cClockSpeed::KHz100);
    timed.panel_internal_pullups_25khz();
    let idle = timed.wait_idle(Duration::from_millis(5));
    let mut bus = i2c_guard::YieldingLpi2c::new(timed);
    defmt::info!("panel updater: maintenance image; RF/audio not initialized; 25kHz/internal22k");
    defmt::info!("panel updater: initial idle={}", idle.is_ok());
    let result = update::upload(&mut bus, &mut MaintenanceDelay, PACKAGE, |done, total| {
        defmt::info!("panel updater: staged {} / {} bytes", done, total);
    })
    .await;
    match result {
        Ok(()) => defmt::info!("panel updater: VERIFIED; app running; restore normal rack image"),
        Err(UploadError::Bus(e)) => {
            defmt::error!("panel updater: FAILED bus {}", defmt::Debug2Format(&e))
        }
        Err(UploadError::Package) => {
            defmt::error!("panel updater: FAILED package/board/SHA/vector check")
        }
        Err(UploadError::Protocol) => defmt::error!(
            "panel updater: FAILED status response validation; current loader/app state unverified"
        ),
        Err(UploadError::Refused(code)) => {
            defmt::error!("panel updater: FAILED loader refused code={}", code)
        }
        Err(UploadError::Readback) => defmt::error!("panel updater: FAILED readback"),
    }
    // No automatic retries, route/RF changes, or audio startup after either result.
    loop {
        Timer::after_secs(1).await;
        radio_off::boot_step();
    }
}
