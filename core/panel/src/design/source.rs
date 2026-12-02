// SPDX-License-Identifier: AGPL-3.0-or-later
//! Original module-grouped, four-column source picker with the shared type/theme.
//! Reuses the existing picker layout and navigation model for paired and split input.
use super::{components as c, font, theme as t};
use crate::{
    picker::{Picker, Step},
    rack::{View, Width},
};
use core::fmt::Write;
use embedded_graphics::{pixelcolor::Rgb565, prelude::*};
use heapless::String;

pub fn paint<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    view: &View,
    picker: Picker,
    width: Width,
    name: &str,
) -> Result<(), D::Error> {
    c::header(
        d,
        match picker.step {
            Step::Pair => "Select input",
            Step::Left => "Left input",
            Step::Right => "Right input",
        },
        name,
    )?;
    grid(d, view, picker, width, false)?;
    c::text(
        d,
        "Center: select   B: Save   X: Cancel",
        c::rect(4, 201, 232, 14),
        font::SMALL,
        t::SECONDARY,
        t::BACKGROUND,
    )?;
    c::fill(d, c::rect(0, t::FOOTER - 1, 240, 1), t::LINE)?;
    let n = picker.layout(view, width).cells.len();
    for (i, x, label) in [
        (0, 4, "Off"),
        (
            1,
            80,
            if width == Width::Stereo {
                if picker.step == Step::Pair {
                    "Split"
                } else {
                    "Pairs"
                }
            } else {
                if picker.summed { "Single" } else { "Sum" }
            },
        ),
        (2, 184, "Back"),
    ] {
        c::button(
            d,
            c::rect(x, 223, 52, 15),
            label,
            font::BODY,
            picker.cursor == n + i,
            t::BACKGROUND,
        )?;
    }
    Ok(())
}
/// Same old grid geometry and meter footprints: headings occupy a row, followed
/// by four source cells per row. Only the five visible rows are drawn.
pub fn grid<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    view: &View,
    picker: Picker,
    width: Width,
    meters_only: bool,
) -> Result<(), D::Error> {
    let paired = picker.paired(width);
    let layout = picker.layout(view, width);
    if !meters_only {
        c::fill(d, c::rect(0, 48, 240, 148), t::BACKGROUND)?;
        for &(slot, row) in &layout.headings {
            if row >= picker.scroll && row < picker.scroll + 5 {
                c::text(
                    d,
                    &view.slots[slot].name,
                    c::rect(4, 49 + (row - picker.scroll) as i32 * 26, 232, 18),
                    font::BODY,
                    t::SECONDARY,
                    t::BACKGROUND,
                )?;
            }
        }
    }
    for (i, cell) in layout.cells.iter().enumerate() {
        if cell.row < picker.scroll || cell.row >= picker.scroll + 5 {
            continue;
        }
        let x = 4 + cell.col as i32 * 59;
        let y = 49 + (cell.row - picker.scroll) as i32 * 26;
        if !meters_only {
            let first = view.slots[cell.slot].first;
            let mut label = String::<12>::new();
            if cell.ch != cell.other {
                let _ = write!(label, "{}{}{}", cell.ch - first + 1, if width == Width::Mono { "+" } else { "/" }, cell.other - first + 1);
            } else {
                let _ = write!(label, "{}", cell.ch - first + 1);
            }
            c::button(
                d,
                c::rect(x, y, 55, 14),
                &label,
                font::BODY,
                i == picker.cursor,
                t::BACKGROUND,
            )?;
        }
        c::meter(d, c::rect(x, y + 15, 55, 3), view.level(cell.ch))?;
        if paired || cell.ch != cell.other {
            c::meter(d, c::rect(x, y + 20, 55, 3), view.level(cell.other))?;
        }
    }
    Ok(())
}
