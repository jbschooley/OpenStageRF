// SPDX-License-Identifier: AGPL-3.0-or-later
//! Flash-persistent storage regions on the Pico 2's 4 MB QSPI flash.
//!
//! The program lives at the bottom; the top 64 KB is reserved for
//! settings and the panic ring, each 8 KB = two 4 KB erase sectors, the
//! minimum `sequential-storage` wants.  Offsets are from the flash
//! base, which is what `embassy_rp::flash` takes.
//!
//! | Region     | Offset               | Size | Purpose                              |
//! |------------|----------------------|-----:|--------------------------------------|
//! | Settings   | `0x3F0000..0x3F2000` | 8 KB | mix, listen, volume, link mode, routes, channel |
//! | Panic ring | `0x3F2000..0x3F4000` | 8 KB | panic records (not wired yet)        |
//!
//! `memory.x` gives the program the full 4 MB; a build that grew past
//! 0x3F0000 would collide, which the linker will not notice — keep the
//! image small or move these down.

use core::ops::Range;

use embassy_rp::flash::{Async, Flash as RpFlash};
use embassy_rp::peripherals::FLASH;

pub const FLASH_SIZE: usize = 4 * 1024 * 1024;
pub type Flash = RpFlash<'static, FLASH, Async, FLASH_SIZE>;

pub const SETTINGS_RANGE: Range<u32> = 0x3F_0000..0x3F_2000;
pub const PANIC_RING_RANGE: Range<u32> = 0x3F_2000..0x3F_4000;
