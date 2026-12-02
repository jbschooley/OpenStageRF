// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared tokens. Screens should not invent their own palette or spacing.
use embedded_graphics::pixelcolor::Rgb565;
pub const BACKGROUND: Rgb565 = Rgb565::new(0, 0, 0);
pub const TEXT: Rgb565 = Rgb565::new(31, 63, 31);
pub const SECONDARY: Rgb565 = Rgb565::new(19, 39, 21);
pub const SURFACE: Rgb565 = Rgb565::new(3, 6, 4);
pub const LINE: Rgb565 = Rgb565::new(9, 18, 10);
pub const ACCENT: Rgb565 = Rgb565::new(8, 48, 31);
pub const CHANGED: Rgb565 = Rgb565::new(31, 15, 10);
pub const GREEN: Rgb565 = Rgb565::new(6, 50, 12);
pub const YELLOW: Rgb565 = Rgb565::new(31, 51, 0);
pub const RED: Rgb565 = Rgb565::new(31, 8, 4);
pub const MARGIN: i32 = 6;
pub const TILE_MARGIN: i32 = 2;
pub const GAP: u32 = 2;
pub const HEADER: i32 = 38;
pub const FOOTER: i32 = 218;
pub const ROW_HEIGHT: i32 = 31;
pub const LIST_TOP: i32 = 43;
pub const LIST_ROWS: usize = 5;
