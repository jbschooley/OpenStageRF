// SPDX-License-Identifier: AGPL-3.0-or-later
//! The VisionCB rack's channel plan: which table it uses, and the operator's pick in it.  The M7
//! keeps the pick (with the frequency, in `rack_names`); the M4 shares this file for the panel's
//! group/channel lists and to check a panel pick before it goes to the M7.
//!
//! The tables are the `visioncb_bench` hardware set (`osrf-chanplan-tables`, feature
//! `hw-visioncb-bench`; `docs/rf/channel_plan.md` §6.3): this rack's own clocks (the
//! `visioncb_rack` platform: FlexIO2 BCK 3.07175 MHz, the KSZ9031RN's 25 MHz, ...), the
//! Si4463 module's 30 MHz crystal and the Teensy 4.x packs.  The rack's carrier is
//! `carrier_mode = "dual_gapless"` (`configs/rt1176_visioncb_rack.toml`), so its profile is
//! `si4463_dual_gapless`; the region is US Part 15 (the API's carrier region 0, the same table).
//!
//! The operator picks; nothing here picks a
//! channel for them, derives a pick from a frequency or retunes on its own.  The one default is
//! the fresh rack's (no stored frequency): its configured frequency is G1's first channel, and
//! it starts with that pick shown (Jacob, 2026-10-24).
// shared by the M7 and the M4; each uses part of it
#![allow(dead_code)]
use osrf_chanplan_tables::{ProfileTable, Selection};

pub const REGION: &str = "us_part15";
pub const PROFILE: &str = "si4463_dual_gapless";

pub fn table() -> Option<&'static ProfileTable> {
    osrf_chanplan_tables::table(REGION, PROFILE)
}

/// A stored or sent pick, if it is a channel of this rack's table.
pub fn resolve(words: [u32; 2]) -> Option<Selection> {
    let s = Selection::from_words(words)?;
    (Some(s.table_index()) == osrf_chanplan_tables::select::table_index(REGION, PROFILE)).then_some(s)
}

/// Channel `channel` (0-based) of group `group` (an index into the table's groups).
pub fn select(group: u8, channel: u8) -> Option<Selection> {
    Selection::new(osrf_chanplan_tables::select::table_index(REGION, PROFILE)?, group, channel)
}

/// What the panel shows for a pick: the group's name and the 1-based channel number.
pub fn label(s: Selection) -> (heapless::String<8>, u16) {
    (s.group().name.try_into().unwrap_or_default(), s.channel_index() as u16 + 1)
}

/// The fresh rack's pick: G1's first channel, when that is the configured frequency.
pub fn default_pick(khz: u32) -> Option<Selection> {
    Selection::by_name(REGION, PROFILE, "G1", 0).filter(|s| s.khz() == khz)
}

/// The table as the panel's plan (`osrf_panel::chanplan`), for radio 0.  `None` without a
/// table, or if it does not fit the panel's bounds (then the panel offers no picker).
pub fn panel_plan() -> Option<osrf_panel::chanplan::Plan> {
    let t = table()?;
    let mut p = osrf_panel::chanplan::Plan::new(0);
    for g in t.groups {
        p.push(g.name, g.channels_khz).ok()?;
    }
    Some(p)
}

