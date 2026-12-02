// SPDX-License-Identifier: AGPL-3.0-or-later
//! Four-wire rack panel electrical test. Inputs only echo; no radio or audio control.
use crate::{board, bsp, i2c_guard, radio_off, ral};
use core::fmt::Write;
use embassy_time::{Duration, Instant, Timer};
use osrf_panel::host::{Host, HostError};

pub async fn run(
    instance: ral::lpi2c::LPI2C3,
    scl: bsp::pins::t41::P16,
    sda: bsp::pins::t41::P17,
) -> ! {
    radio_off::radio_off();
    Timer::after_millis(1).await;
    let mut timed = i2c_guard::timed(instance, scl, sda, board::Lpi2cClockSpeed::KHz100);
    timed.panel_internal_pullups_25khz();
    let idle = timed.wait_idle(Duration::from_millis(5));
    defmt::info!("panel bench: LPI2C3 SDA17 SCL16; nominal 25kHz, internal 22k pulls; idle_ok={} SDN_high={}",
        idle.is_ok(), shutdown_pad_high());
    let mut bus = i2c_guard::YieldingLpi2c::new(timed);
    let mut session = (Instant::now().as_ticks() as u32).max(1);
    let mut host = Host::new(session);
    let mut sequence = 0u32;
    let mut next_page = Instant::now();
    let mut last_key = 0u8;
    let mut events = 0u32;
    let mut errors = 0u32;
    loop {
        let result = async {
            if Instant::now() >= next_page {
                sequence = sequence.wrapping_add(1).max(1);
                let mut page = host.page(sequence);
                page.set_row(0, 0xffff, "OpenStageRF rack test").unwrap();
                page.set_row(1, 0x07e0, "Host connected / I2C").unwrap();
                page.set_row(2, 0xffff, "25 kHz / internal 22k").unwrap();
                page.set_row(
                    3,
                    0xffe0,
                    if shutdown_pad_high() {
                        "Radio disabled"
                    } else {
                        "RF not initialized"
                    },
                )
                .unwrap();
                page.set_row(5, 0xffff, "Press any panel button").unwrap();
                let mut text = heapless::String::<25>::new();
                write!(
                    &mut text,
                    "Key: {}{}",
                    key_name(last_key),
                    if last_key & 0x80 != 0 { " (held)" } else { "" }
                )
                .unwrap();
                page.set_row(6, 0x07ff, &text).unwrap();
                text.clear();
                write!(&mut text, "Events: {}", events).unwrap();
                page.set_row(7, 0xffff, &text).unwrap();
                text.clear();
                write!(&mut text, "Bus errors: {}", errors).unwrap();
                page.set_row(8, 0xffff, &text).unwrap();
                host.publish(&mut bus, &page).await?;
                if sequence == 1 || sequence % 20 == 0 {
                    defmt::info!(
                        "panel bench: page={} readback_ok events={} errors={} SDN_high={}",
                        sequence,
                        events,
                        errors,
                        shutdown_pad_high()
                    );
                }
                next_page = Instant::now() + Duration::from_millis(500);
            }
            if let Some(event) = host.poll(&mut bus).await? {
                last_key = event.code;
                events = events.saturating_add(1);
                defmt::info!(
                    "panel bench: key={} held={} sequence={} age_ms={}",
                    key_name(last_key),
                    last_key & 0x80 != 0,
                    event.sequence,
                    event.age_ms
                );
                // No physical action: acknowledge only after storing the display echo.
                host.ack(&mut bus, event.sequence).await?;
                next_page = Instant::now();
            }
            Ok::<(), HostError<i2c_guard::Error>>(())
        }
        .await;
        if let Err(error) = result {
            errors = errors.saturating_add(1);
            match error {
                HostError::Bus(error) => {
                    defmt::warn!("panel bench: I2C error {}", defmt::Debug2Format(&error))
                }
                HostError::Protocol => defmt::warn!("panel bench: invalid identity/event/CRC"),
                HostError::Readback => defmt::warn!("panel bench: page readback mismatch"),
            }
            let recovery = bus.recover().await;
            i2c_guard::log_recovery("panel bench", &recovery);
            session = session.wrapping_add(1).max(1);
            host = Host::new(session);
            sequence = 0;
            next_page = Instant::now();
            Timer::after_secs(2).await;
        } else {
            Timer::after_millis(50).await;
        }
    }
}

// The existing radio_off::sdn_read_high reports a cached sample from the early
// boot write, not the current pad level. Read after the pad has had time to settle.
fn shutdown_pad_high() -> bool {
    // SAFETY: read-only status of the GPIO bank owned by this radio-disabled test.
    let gpio = unsafe { ral::gpio::GPIO2::instance() };
    ral::read_reg!(ral::gpio, gpio, PSR) & (1 << 11) != 0
}

fn key_name(code: u8) -> &'static str {
    match code & 0x7f {
        1 => "Up",
        2 => "Down",
        3 => "Left",
        4 => "Right",
        5 => "Center",
        6 => "A",
        7 => "B",
        8 => "X",
        9 => "Y",
        _ => "none",
    }
}
