// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Updating screen: a firmware update in progress (`crate::system::Progress`).
use super::{components as c, font, theme as t};
use crate::system::{component, stage, step, Progress};
use core::fmt::Write;
use embedded_graphics::{pixelcolor::Rgb565, prelude::*};
use heapless::String;

/// What is updated, as the screen names it.
pub fn component_name(p: &Progress) -> &'static str {
    match p.component {
        component::MAIN => "Main",
        component::UI => "UI",
        component::RADIO => "Radio",
        component::IO => "I/O module",
        _ => "Firmware",
    }
}

/// Uploading and checking happen with audio running: the screen can be put away (Back).
pub fn dismissable(p: &Progress) -> bool {
    matches!(p.stage, stage::UPLOADING | stage::CHECKING)
}

/// What happens now, as the screen says it (a step this panel does not know: "Working").
pub fn step_name(s: u8) -> &'static str {
    match s {
        step::RECEIVE => "Receiving over USB",
        step::CHECK => "Checking image",
        step::WAIT_CONFIRM => "Waiting for confirm",
        step::STOP_AUDIO => "Stopping audio",
        step::ERASE => "Erasing flash",
        step::WRITE => "Writing flash",
        step::VERIFY => "Verifying",
        step::SEND => "Sending to panel",
        step::RESTART => "Restarting",
        _ => "Working",
    }
}

fn kib(s: &mut String<40>, n: u32) {
    let _ = write!(s, "{}", n.div_ceil(1024));
}

pub fn paint<D: DrawTarget<Color = Rgb565>>(d: &mut D, p: &Progress) -> Result<(), D::Error> {
    d.clear(t::BACKGROUND)?;
    let upload = dismissable(p);
    c::header(d, if upload { "Uploading" } else { "Updating" }, if upload { "Audio keeps running" } else { "Audio stopped" })?;
    let colour = match p.stage {
        stage::DONE => t::GREEN,
        stage::FAILED => t::RED,
        _ => t::TEXT,
    };
    c::centered(d, component_name(p), c::rect(0, 54, 240, 26), font::LARGE, colour, t::BACKGROUND)?;
    // what happens now
    let mut line = String::<40>::new();
    match p.stage {
        stage::FAILED => {
            let _ = write!(line, "Failed: {}", step_name(p.step));
            if p.reason != 0 {
                let _ = write!(line, " ({})", p.reason);
            }
        }
        _ => {
            let _ = line.push_str(step_name(p.step));
        }
    }
    c::centered(d, &line, c::rect(0, 88, 240, 20), font::BODY, if p.stage == stage::FAILED { t::RED } else { t::TEXT }, t::BACKGROUND)?;
    // the step's place among the update's steps: one segment each, done ones filled
    if p.count > 0 {
        let mut place = String::<40>::new();
        let _ = write!(place, "Step {} of {}", p.index, p.count);
        c::centered(d, &place, c::rect(0, 112, 240, 14), font::SMALL, t::SECONDARY, t::BACKGROUND)?;
        let n = p.count as i32;
        let gap = 3;
        let w = (200 - gap * (n - 1)) / n;
        for k in 0..n {
            let x = 20 + k * (w + gap);
            let colour = if k + 1 < p.index as i32 || (k + 1 == p.index as i32 && p.stage == stage::DONE) {
                t::ACCENT
            } else if k + 1 == p.index as i32 {
                if p.stage == stage::FAILED { t::RED } else { t::TEXT }
            } else {
                t::SURFACE
            };
            c::fill(d, c::rect(x, 130, w as u32, 4), colour)?;
        }
    }
    // the step's own progress: bytes where known, else a full bar in a quiet colour (it runs,
    // nothing to count)
    c::fill(d, c::rect(20, 144, 200, 12), t::SURFACE)?;
    if p.total > 0 && p.stage != stage::FAILED {
        let done = p.done.min(p.total);
        let w = (200u64 * done as u64 / p.total as u64) as u32;
        c::fill(d, c::rect(20, 144, w, 12), if p.stage == stage::DONE { t::GREEN } else { t::ACCENT })?;
        let mut fig = String::<40>::new();
        let _ = write!(fig, "{} %   ", 100u64 * done as u64 / p.total as u64);
        kib(&mut fig, done);
        let _ = fig.push_str(" of ");
        kib(&mut fig, p.total);
        let _ = fig.push_str(" KiB");
        c::centered(d, &fig, c::rect(0, 162, 240, 14), font::SMALL, t::SECONDARY, t::BACKGROUND)?;
    } else {
        c::fill(d, c::rect(20, 144, 200, 12), if p.stage == stage::FAILED { t::RED } else { t::LINE })?;
    }
    let hint = match p.stage {
        stage::UPLOADING | stage::CHECKING => "Confirm it here when asked. B: hide",
        stage::DONE | stage::FAILED => "",
        _ if p.component == component::UI => "The panel restarts itself; it may go dark",
        _ => "Do not power off the rack",
    };
    c::centered(d, hint, c::rect(0, 200, 240, 14), font::SMALL, t::SECONDARY, t::BACKGROUND)
}
