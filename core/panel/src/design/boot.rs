// SPDX-License-Identifier: AGPL-3.0-or-later
//! The boot screen, shown until the rack answers.
use super::{components as c, font, theme as t};
use embedded_graphics::{pixelcolor::Rgb565, prelude::*};

/// The product name on the boot screen: a placeholder until the name is decided (one line to
/// change).
pub const PRODUCT_NAME: &str = "OpenStageRF";

/// Until the rack answers: the product name, and a hint for a rack that never does.
pub fn paint<D: DrawTarget<Color = Rgb565>>(d: &mut D) -> Result<(), D::Error> {
    d.clear(t::BACKGROUND)?;
    c::centered(d, PRODUCT_NAME, c::rect(0, 96, 240, 26), font::LARGE, t::TEXT, t::BACKGROUND)?;
    c::fill(d, c::rect(80, 126, 80, 2), t::ACCENT)?;
    c::centered(d, "Starting", c::rect(0, 136, 240, 14), font::SMALL, t::SECONDARY, t::BACKGROUND)
}
