// SPDX-License-Identifier: AGPL-3.0-or-later
//! The control API over the rack's USB log port.  The Teensy rack has no network yet, so the
//! one route it serves, `/mixes/{m}/name`, comes in as a line typed into its CDC port, the REST
//! call with method, path and JSON body on one line (`osrf_control::line`):
//!
//! ```text
//! PUT /api/v1/state/mixes/1/name "Vocals"
//! ```
//!
//! The answer is a log line on the same port (`rack: control ...`): accepted, or the API's error
//! code and message.  An accepted name goes to the audio task as [`RackCommand::MixName`], which
//! names the position carrying that mix from the next labels window on. The rack's background
//! name journal persists successfully applied overrides; `rack: names saved` confirms durability.
//! A reset before that confirmation may restore the previous names. Normal firmware updates preserve these settings.
//!
//! Bytes arrive in the logger's poll (the USB task, or the PIT's USB watch when the executor is
//! stuck), so the sink only copies them into [`RX`] under a critical section; the USB task parses
//! them after each poll ([`service`]).  None of it is on the audio or radio paths: its code goes
//! to OCRAM with the other cold code (`.osrf_cold.*`, build.rs), out of the ITCM.

use core::cell::RefCell;
use osrf_app_audio_link::RackCommand;
use osrf_control::line::{self, Line, LineBuf, Request};

/// Bytes held between a poll and the USB task's next [`service`] (a few lines).
const RX_CAP: usize = 256;

struct Rx {
    buf: [u8; RX_CAP],
    len: usize,
    /// Bytes that found the buffer full (dropped; the line they were in is then cut short and
    /// refused as malformed).
    dropped: u32,
}

static RX: critical_section::Mutex<RefCell<Rx>> =
    critical_section::Mutex::new(RefCell::new(Rx { buf: [0; RX_CAP], len: 0, dropped: 0 }));

/// The CDC receive sink (`imxrt_log::set_host_rx`).
#[inline(never)]
#[link_section = ".osrf_cold.control"]
pub fn on_host_bytes(bytes: &[u8]) {
    critical_section::with(|cs| {
        let mut rx = RX.borrow_ref_mut(cs);
        let room = RX_CAP - rx.len;
        let n = bytes.len().min(room);
        let at = rx.len;
        rx.buf[at..at + n].copy_from_slice(&bytes[..n]);
        rx.len += n;
        rx.dropped = rx.dropped.wrapping_add((bytes.len() - n) as u32);
    });
}

/// Parse what the host sent since the last call and act on finished lines.  From the USB task,
/// after each poll; `lines` is that task's own.
#[inline(never)]
#[link_section = ".osrf_cold.control"]
pub fn service(lines: &mut LineBuf) {
    let mut tmp = [0u8; RX_CAP];
    let (n, dropped) = critical_section::with(|cs| {
        let mut rx = RX.borrow_ref_mut(cs);
        let n = rx.len;
        tmp[..n].copy_from_slice(&rx.buf[..n]);
        rx.len = 0;
        (n, core::mem::take(&mut rx.dropped))
    });
    if dropped != 0 {
        defmt::warn!("rack: control: {} bytes from the host dropped (buffer full)", dropped);
    }
    for &b in &tmp[..n] {
        match lines.push(b) {
            None => {}
            Some(Line::Text(s)) => on_line(s),
            Some(Line::NotText) => defmt::warn!("rack: control: refused (bad_json): not UTF-8"),
            Some(Line::TooLong) => {
                defmt::warn!("rack: control: refused (bad_json): a line has at most {} bytes", line::MAX_LINE)
            }
        }
    }
}

#[inline(never)]
#[link_section = ".osrf_cold.control"]
fn on_line(s: &str) {
    match line::parse(s) {
        Ok(Request::MixName { mix, name }) => {
            let shown = core::str::from_utf8(&name).unwrap_or("").trim_end_matches(' ');
            match rename(mix, name) {
                true => defmt::info!("rack: control: PUT /mixes/{}/name '{}' accepted", mix, shown),
                false => defmt::warn!("rack: control: refused (busy): the audio task's command queue is full"),
            }
        }
        Err(e) => defmt::warn!("rack: control: refused ({}): {} [{}]", e.code.as_str(), e.message, s),
    }
}

/// Shared panel/USB rename boundary. The audio task remains the only executor/journal owner.
#[inline(never)]
#[link_section = ".osrf_cold.control"]
pub fn rename(mix: u8, name: [u8; 8]) -> bool {
    if crate::RACK_LINK.layouts.busy() {return false;}
    let Ok(s) = core::str::from_utf8(&name) else {
        return false;
    };
    let Ok(s) = osrf_link_mode::label::check(s) else {
        return false;
    };
    let Ok(name) = osrf_link_mode::label::pad(s) else {
        return false;
    };
    crate::RACK_LINK
        .commands
        .try_send(RackCommand::MixName { id: mix, name })
        .is_ok()
}

/// Explicit operator frequency request, shared by transport adapters. One physical
/// radio on this bench. Queue acknowledgement is not hardware readback or durability.
#[inline(never)]
#[link_section=".osrf_cold.control"]
pub fn frequency_valid(radio:u8,khz:u32)->bool {
    radio==0 && osrf_chanplan_tables::select::above_floor(khz,crate::CARRIER_KHZ) && khz<=608_000-crate::CARRIER_KHZ.div_ceil(2)
}
#[inline(never)]
#[link_section=".osrf_cold.control"]
pub fn retune(radio:u8,khz:u32)->bool {
    if !frequency_valid(radio,khz)||crate::RACK_LINK.layouts.busy() {return false;}
    let accepted=crate::RACK_LINK.commands.try_send(RackCommand::Retune{khz}).is_ok();
    if accepted {crate::rack_names::request_frequency(khz);}
    accepted
}
/// A panel channel pick (`rack_panel_host.rs`): this rack sends its panel no channel plan, so
/// the panel offers no picker and a pick is never taken.
#[allow(dead_code)]
pub fn pick(_radio: u8, _group: u8, _khz: u32) -> bool {
    false
}
