// SPDX-License-Identifier: AGPL-3.0-or-later
//! Operator commands enter the shared audio executor. The M7 saves applied settings
//! (rack_names, the Teensy rack's store); the M4 shares this file for its panel host.
use osrf_app_audio_link::RackCommand;
pub fn rename(id: u8, name: [u8; 8]) -> bool {
    if crate::RACK_LINK.layouts.busy() {
        return false;
    }
    let Ok(text) = core::str::from_utf8(&name) else {
        return false;
    };
    let Ok(text) = osrf_link_mode::label::check(text) else {
        return false;
    };
    let Ok(name) = osrf_link_mode::label::pad(text) else {
        return false;
    };
    crate::RACK_LINK
        .commands
        .try_send(RackCommand::MixName { id, name })
        .is_ok()
}
/// A carrier wholly inside 470..608 MHz (no transmission below 470.000 MHz), on radio 0.
pub fn frequency_valid(radio: u8, khz: u32) -> bool {
    let half = osrf_link_mode::CARRIER_KHZ.div_ceil(2);
    radio == 0 && khz >= 470_000 + half && khz <= 608_000 - half
}
pub fn retune(radio: u8, khz: u32) -> bool {
    frequency_valid(radio, khz)
        && !crate::RACK_LINK.layouts.busy()
        && crate::RACK_LINK
            .commands
            .try_send(RackCommand::Retune { khz })
            .is_ok()
}
/// A channel pick waiting for the M7 (the M4's panel host puts it here, the M4's loop sends it
/// as a tune): the channel's kHz and the pick (`Selection::to_words`).  One at a time, like the
/// command queue's retune.
#[allow(dead_code)]
static PICK: critical_section::Mutex<core::cell::Cell<Option<(u32, [u32; 2])>>> =
    critical_section::Mutex::new(core::cell::Cell::new(None));
/// The panel's pick of channel `khz` in group `group` (an index into the table's groups, the
/// order the panel's plan has them), on radio 0: checked against this rack's table and its
/// tuning range, then queued for the M7, which checks it again.  The operator's pick only;
/// nothing here chooses a channel.
#[allow(dead_code)]
pub fn pick(radio: u8, group: u8, khz: u32) -> bool {
    let Some(table) = crate::chanplan::table() else { return false };
    let Some(channel) = table
        .groups
        .get(group as usize)
        .and_then(|g| g.channels_khz.iter().position(|&c| c == khz))
    else {
        return false;
    };
    let Some(s) = crate::chanplan::select(group, channel as u8) else { return false };
    if !frequency_valid(radio, khz) || !table.above_floor(khz) || crate::RACK_LINK.layouts.busy() {
        return false;
    }
    critical_section::with(|cs| {
        let slot = PICK.borrow(cs);
        if slot.get().is_some() {
            return false;
        }
        slot.set(Some((khz, s.to_words())));
        true
    })
}
/// The pick for the M7, once.
#[allow(dead_code)]
pub fn take_pick() -> Option<(u32, [u32; 2])> {
    critical_section::with(|cs| PICK.borrow(cs).take())
}
