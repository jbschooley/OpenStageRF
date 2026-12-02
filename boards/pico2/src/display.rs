// SPDX-License-Identifier: AGPL-3.0-or-later
//! The 2.0″ 240×320 ST7789V module (AITRIP, SPI, no touch) on the Pico 2
//! pack, and the 5-way joystick next to it.  Both take the GPIOs the
//! SX1262 uses on the bench board, so a unit is built either with
//! [`crate::resources`] (SX1262 + Si4463, no display) or with
//! [`crate::resources_pack`] (Si4463 + display + joystick).
//!
//! | function | GPIO | module pin |
//! |----------|-----:|------------|
//! | display SCK | 18 | SCL |
//! | display MOSI | 19 | SDA |
//! | display CS | 17 | CS |
//! | display DC | 20 | DC |
//! | display reset | 26 | RES |
//! | display backlight | 22 | BLK (high = on) |
//! | joystick up / down / left / right / centre | 16, 27, 2, 3, 28 | to ground when pressed, pull-ups on |
//!
//! **Diversity pack** ([`crate::resources_diversity_pack`]): two Si4463s
//! and the display share SPI1 (MISO 12, SCK 14, MOSI 15) with chip
//! selects 13 (radio A), 16 (radio B) and 17 (display); one shutdown line
//! (6) resets both radios and neither nIRQ is connected (direct mode
//! needs no packet interrupts); radio A's direct-mode data / clock on
//! GPIO 0 / 1, radio B's on 2 / 3; DC 20, backlight 22, reset 26; the
//! joystick on **7, 18, 19, 27, 28** (up, down, left, right, centre).
//! That is all 26 header GPIOs.
//!
//! The module runs from 3.3 V and has no panel power gate
//! ([`osrf_driver_display_st7789::NoPin`]).  GPIO 27 is also the loopback
//! bench's clock output and 2/3 are the Si4463's GPIO2/3, so a module that
//! needs its RF switch driven moves the joystick; nothing in the pack
//! uses them otherwise.  Untested on hardware as of 2026-09-10.

use embassy_embedded_hal::shared_bus::asynch::spi::SpiDeviceWithConfig;
use embassy_rp::gpio::{Input, Output};
use embassy_rp::peripherals::SPI0;
use embassy_rp::spi::{Async, Spi};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::Delay;
use osrf_driver_display_st7789::{Geometry, NoPin, St7789};
use osrf_driver_input_joystick5way::Joystick5Way;

/// The panel as drawn: 320 × 240 landscape.
pub const GEOMETRY: Geometry = Geometry::LANDSCAPE_320X240;

pub type Display = St7789<
    embedded_hal_bus::spi::ExclusiveDevice<Spi<'static, SPI0, Async>, Output<'static>, Delay>,
    Output<'static>,
    Output<'static>,
    NoPin,
    Delay,
>;

/// Shared SPI1 (radios and display) on the diversity pack.
pub type SharedBus =
    Mutex<CriticalSectionRawMutex, Spi<'static, embassy_rp::peripherals::SPI1, Async>>;
pub type SharedDevice = SpiDeviceWithConfig<
    'static,
    CriticalSectionRawMutex,
    Spi<'static, embassy_rp::peripherals::SPI1, Async>,
    Output<'static>,
>;
/// The display as a device on the shared bus (no bus of its own).
pub type SharedDisplay = St7789<SharedDevice, Output<'static>, Output<'static>, NoPin, Delay>;
/// The panel backlight pin, high = on.
pub type Backlight = Output<'static>;

pub type Joystick =
    Joystick5Way<Input<'static>, Input<'static>, Input<'static>, Input<'static>, Input<'static>>;
