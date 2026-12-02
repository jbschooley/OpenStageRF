// SPDX-License-Identifier: AGPL-3.0-or-later
//! The RT1176 pin maps.  Both boards take the same CPU module pinout (SO-DIMM-200, the SoMLabs
//! VisionSOM-RT1176's), so every SO-DIMM pin reaches the same i.MX pad on either board; what
//! differs is what the board wires to it.  Several pads change job between the two (CONTRACTS.md
//! section 1, "the mismatched pairs"): SoMLabs' I2C5 (pins 149/151) is our slot A's SAI4 data and
//! frame clock, their console UART2 (pins 16/18) our slot B's nRST on 18 (16 was slot B's LOCK,
//! unassigned since slot contract rev I, D78), their user LEDs on UART12 (pins 139-145) our slot
//! A MCLK, radio nBOOT, I2C switch reset and slot A MCLK gate.  So firmware built for one map must
//! not run on the other board.
//!
//! An application chooses the map at build time (`pinmap = "..."` in its profile, as the
//! Teensy pack does); both modules are always compiled, so both maps' `checks()` run in every
//! build of this crate.
//!
//! A role is a pad type alias.  `checks()` proves at compile time that each pad can carry its
//! role: a peripheral signal through [`crate::pads::PadFn`] (NXP's mux table), a GPIO through
//! imxrt-iomuxc's `gpio::Pin<PORT>` (the port the firmware drives it on), a FlexIO line through
//! `flexio::Pin<2>`.

pub mod osrf_mainboard;
pub mod visioncb;

use crate::pads::PadFn;

/// Compile-time helpers for the maps' `checks()`.
#[allow(dead_code)]
pub(crate) fn signal<S, P: PadFn<S>>() {}
#[allow(dead_code)]
pub(crate) fn gpio<P: crate::iomuxc::gpio::Pin<PORT>, const PORT: u8>() {}
#[allow(dead_code)]
pub(crate) fn flexio<P: crate::iomuxc::flexio::Pin<N>, const N: u8>() {}
