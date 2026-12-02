// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded observed-state adapter only. The panel host itself runs on M4.
use crate::RACK_LINK;
use core::sync::atomic::Ordering;
use osrf_panel::rack::{Radio, Slot, View as RackView, Width};
fn carrier_khz() -> u32 {
    osrf_link_mode::CARRIER_KHZ
}
/// The pick the rack holds (`rack_names`), when the radio is on its channel.
fn radio_selection(khz: u32) -> Option<(heapless::String<8>, u16)> {
    crate::chanplan::resolve(crate::rack_names::current_pick()?)
        .filter(|s| s.khz() == khz)
        .map(crate::chanplan::label)
}
include!("../../common/rack_panel_view.rs");
