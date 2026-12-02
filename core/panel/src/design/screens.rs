// SPDX-License-Identifier: AGPL-3.0-or-later
//! Screen composition only. Screen models describe what to draw, never mutate a
//! host state or choose a radio profile. Keep validation/transactions in control.
use super::{
    components::{self as c, ListState, Row},
    font, theme as t,
};
use core::fmt::Write;
use embedded_graphics::{pixelcolor::Rgb565, prelude::*};
use heapless::String;

#[derive(Clone, Copy)]
pub struct Mix<'a> {
    pub name: &'a str,
    pub source: &'a str,
    pub stereo: bool,
    pub levels: (u8, u8),
}
pub struct Radio<'a> {
    pub khz: u32,
    pub group_channel: Option<&'a str>,
    pub mixes: &'a [Mix<'a>],
}
pub enum Screen<'a> {
    Sources {
        view: &'a crate::rack::View,
        picker: crate::picker::Picker,
        width: crate::rack::Width,
        name: &'a str,
    },
    Home {
        radios: &'a [Radio<'a>],
        selected: usize,
        header: Option<usize>,
    },
    List {
        title: &'a str,
        context: &'a str,
        rows: &'a [Row<'a>],
        list: ListState,
        note: &'a str,
        footer: (&'a str, &'a str),
    },
    Frequency {
        khz: u32,
        changed: bool,
        status: &'a str,
    },
    Mixes {
        radio: u8,
        rows: &'a [Row<'a>],
        list: ListState,
        used_units: u16,
        total_units: u16,
        moving: bool,
        inactive: u8,
        can_add: bool,
    },
    Channels {
        groups: &'a [Row<'a>],
        channels: &'a [Row<'a>],
        group: ListState,
        channel: ListState,
        channel_focus: bool,
        /// The header's right-hand text: the radio, or the save status.
        context: &'a str,
    },
    MixFormat {
        name: &'a str,
        stereo: bool,
        can_mono: bool,
        can_stereo: bool,
        list: ListState,
    },
    Confirm {
        mode: &'a str,
        inactive: &'a [&'a str],
        first: usize,
        confirm_selected: bool,
    },
    Name {
        name: &'a str,
        key: usize,
        changed: bool,
    },
    Message {
        title: &'a str,
        line1: &'a str,
        line2: &'a str,
        error: bool,
    },
}
pub fn paint<D: DrawTarget<Color = Rgb565>>(
    screen: &Screen<'_>,
    d: &mut D,
) -> Result<(), D::Error> {
    d.clear(t::BACKGROUND)?;
    match screen {
        Screen::Sources {
            view,
            picker,
            width,
            name,
        } => super::source::paint(d, view, *picker, *width, name),
        Screen::Home {
            radios,
            selected,
            header,
        } => home(d, radios, *selected, *header),
        Screen::List {
            title,
            context,
            rows,
            list,
            note,
            footer,
        } => {
            c::header(d, title, context)?;
            c::list(
                d,
                rows,
                *list,
                c::rect(
                    2,
                    t::LIST_TOP,
                    236,
                    t::ROW_HEIGHT as u32 * t::LIST_ROWS as u32,
                ),
                t::ROW_HEIGHT,
            )?;
            c::text(
                d,
                note,
                c::rect(t::MARGIN, 201, 228, 14),
                font::SMALL,
                t::SECONDARY,
                t::BACKGROUND,
            )?;
            c::footer(d, footer.0, footer.1)
        }
        Screen::Frequency {
            khz,
            changed,
            status,
        } => {
            c::header(d, "Frequency", "Radio 1")?;
            let value = frequency(*khz);
            c::centered(
                d,
                &value,
                c::rect(8, 76, 224, 30),
                font::LARGE,
                if *changed { t::CHANGED } else { t::TEXT },
                t::BACKGROUND,
            )?;
            c::centered(
                d,
                "MHz",
                c::rect(8, 106, 224, 18),
                font::BODY,
                t::SECONDARY,
                t::BACKGROUND,
            )?;
            c::centered(
                d,
                "<     25 kHz steps     >",
                c::rect(8, 145, 224, 18),
                font::BODY,
                t::TEXT,
                t::BACKGROUND,
            )?;
            c::centered(
                d,
                status,
                c::rect(8, 185, 224, 17),
                font::BODY,
                t::SECONDARY,
                t::BACKGROUND,
            )?;
            c::footer(d, "X: Cancel", "B: Save")
        }
        Screen::Mixes {
            radio,
            rows,
            list,
            used_units,
            total_units,
            moving,
            inactive,
            can_add,
        } => {
            let mut entries = heapless::Vec::<Row<'_>, 17>::new();
            for row in rows.iter().take(16) {
                let _ = entries.push(*row);
            }
            if *can_add {
                let _ = entries.push(Row::new("+ Add mix", ""));
            }

            let mut context = String::<48>::new();
            let _ = write!(
                context,
                "{} / {} units  |  {} inactive",
                used_units,
                total_units,
                inactive
            );
            let mut title = String::<24>::new();
            if *moving {
                let _ = title.push_str("Move mix");
            } else {
                let _ = write!(title, "Radio {} mixes", *radio as u16 + 1);
            }
            c::header(d, &title, &context)?;
            c::capacity_units(d, c::rect(6, 44, 228, 8), *used_units, *total_units)?;
            c::list(d, &entries, *list, c::rect(2, 56, 236, 140), 28)?;
            c::text(
                d,
                if *moving {
                    "Up / Down: move   Press: finish"
                } else {
                    "Mono 1 / Stereo 2; hold to move"
                },
                c::rect(6, 201, 228, 14),
                font::SMALL,
                t::SECONDARY,
                t::BACKGROUND,
            )?;
            c::footer(
                d,
                "X: Cancel",
                if *moving { "Place mix" } else { "B: Save" },
            )
        }
        Screen::Channels {
            groups,
            channels,
            group,
            channel,
            channel_focus,
            context,
        } => {
            c::header(d, "Group / Channel", context)?;
            c::text(
                d,
                "Group",
                c::rect(7, 45, 67, 18),
                font::BODY,
                t::SECONDARY,
                t::BACKGROUND,
            )?;
            c::text(
                d,
                "Channel / MHz",
                c::rect(85, 45, 150, 18),
                font::BODY,
                t::SECONDARY,
                t::BACKGROUND,
            )?;
            c::fill(d, c::rect(79, 43, 1, 168), t::LINE)?;
            c::list_with_focus(
                d,
                groups,
                *group,
                c::rect(2, 67, 75, 140),
                28,
                !channel_focus,
            )?;
            c::list_with_focus(
                d,
                channels,
                *channel,
                c::rect(82, 67, 156, 140),
                28,
                *channel_focus,
            )?;
            c::footer(d, "X: Cancel", "B: Save")
        }
        Screen::MixFormat {
            name,
            stereo,
            can_mono,
            can_stereo,
            list,
        } => {
            c::header(d, name, "Mix format")?;
            let rows = [
                Row {
                    label: "Mono",
                    value: if !stereo {
                        "Current"
                    } else if !can_mono {
                        "Unavailable"
                    } else {
                        ""
                    },
                    enabled: *can_mono || !*stereo,
                    changed: false,
                },
                Row {
                    label: "Stereo",
                    value: if *stereo {
                        "Current"
                    } else if !can_stereo {
                        "Unavailable"
                    } else {
                        ""
                    },
                    enabled: *can_stereo || *stereo,
                    changed: false,
                },
            ];
            c::list(d, &rows, *list, c::rect(2, t::LIST_TOP, 236, 155), 31)?;
            c::footer(
                d,
                "B: Back",
                if (list.selected == 1 && !stereo && !can_stereo)
                    || (list.selected == 0 && *stereo && !can_mono)
                {
                    "Unavailable"
                } else {
                    "Select"
                },
            )
        }
        Screen::Confirm {
            mode,
            inactive,
            first,
            confirm_selected,
        } => {
            c::header(d, "Keep mixes inactive?", mode)?;
            c::text(
                d,
                "These mixes will stop transmitting:",
                c::rect(6, 49, 228, 18),
                font::BODY,
                t::TEXT,
                t::BACKGROUND,
            )?;
            let first = (*first).min(inactive.len().saturating_sub(1)) / 4 * 4;
            for (i, name) in inactive.iter().skip(first).take(4).enumerate() {
                c::text(
                    d,
                    name,
                    c::rect(12, 77 + i as i32 * 24, 216, 20),
                    font::TITLE,
                    t::CHANGED,
                    t::BACKGROUND,
                )?;
            }
            let mut message = heapless::String::<48>::new();
            if inactive.len() > 4 {
                let _ = write!(message, "Settings kept. {}-{}/{}", first + 1, (first + 4).min(inactive.len()), inactive.len());
            } else {
                let _ = message.push_str("Their settings will be kept.");
            }
            c::text(
                d,
                &message,
                c::rect(6, 180, 228, 17),
                font::BODY,
                t::SECONDARY,
                t::BACKGROUND,
            )?;
            let rows = [Row::new("Cancel", ""), Row::new("Change mode", "")];
            for (i, row) in rows.iter().enumerate() {
                let x = if i == 0 { 2 } else { 121 };
                let selected = (*confirm_selected) == (i == 1);
                c::button(
                    d,
                    c::rect(x, 211, 117, 27),
                    row.label,
                    font::BODY,
                    selected,
                    t::SURFACE,
                )?;
            }
            Ok(())
        }
        Screen::Name { name, key, changed } => {
            c::header(d, "Mix name", "Rename")?;
            c::centered(
                d,
                name,
                c::rect(6, 47, 228, 26),
                font::LARGE,
                if *changed { t::CHANGED } else { t::TEXT },
                t::BACKGROUND,
            )?;
            // Reuse the API's exact alphabet: both cases, digits, space and '-'.
            // Do not offer punctuation the host would reject.
            const KEYS: &[u8] = osrf_mix_label::ALPHABET;
            for (i, &key_char) in KEYS.iter().enumerate() {
                let x = 6 + (i % 8) as i32 * 29;
                let y = 78 + (i / 8) as i32 * 15;
                let b = [if key_char == b' ' { b'_' } else { key_char }];
                let s = core::str::from_utf8(&b).unwrap_or("?");
                c::button(
                    d,
                    c::rect(x, y, 25, 15),
                    s,
                    font::BODY,
                    i == *key,
                    t::BACKGROUND,
                )?;
            }
            c::text(
                d,
                "A: Add   Y: Delete   X: Cancel",
                c::rect(6, 201, 228, 14),
                font::SMALL,
                t::SECONDARY,
                t::BACKGROUND,
            )?;
            c::footer(d, "X: Cancel", "B: Save")
        }
        Screen::Message {
            title,
            line1,
            line2,
            error,
        } => {
            c::header(d, title, "")?;
            c::centered(
                d,
                line1,
                c::rect(6, 86, 228, 25),
                font::TITLE,
                if *error { t::CHANGED } else { t::TEXT },
                t::BACKGROUND,
            )?;
            c::centered(
                d,
                line2,
                c::rect(6, 121, 228, 20),
                font::BODY,
                t::SECONDARY,
                t::BACKGROUND,
            )?;
            c::footer(d, "X: Cancel", if *error { "Retry" } else { "" })
        }
    }
}
fn frequency(khz: u32) -> String<16> {
    let mut s = String::new();
    let _ = write!(s, "{}.{:03}", khz / 1000, khz % 1000);
    s
}
fn home<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    radios: &[Radio<'_>],
    selected: usize,
    header: Option<usize>,
) -> Result<(), D::Error> {
    let n = radios.len().clamp(1, 2);
    let width = if n == 1 { 236 } else { 117 };
    let mut mix_index = 0;
    for (r, radio) in radios.iter().take(2).enumerate() {
        let x = t::TILE_MARGIN + r as i32 * 119;
        let bg = if header == Some(r) {
            t::TEXT
        } else {
            t::BACKGROUND
        };
        let color = if header == Some(r) {
            t::BACKGROUND
        } else {
            t::TEXT
        };
        if header == Some(r) {
            c::fill(d, c::rect(x, 1, width, 39), bg)?;
        }
        c::centered(
            d,
            &frequency(radio.khz),
            c::rect(x, 1, width, 26),
            font::LARGE,
            color,
            bg,
        )?;
        c::centered(
            d,
            radio.group_channel.unwrap_or("MHz"),
            c::rect(x, 27, width, 13),
            font::SMALL,
            if header == Some(r) {
                t::BACKGROUND
            } else {
                t::SECONDARY
            },
            bg,
        )?;
        let area = c::rect(x, 43, width, 172);
        for (i, mix) in radio.mixes.iter().enumerate() {
            let cell = c::grid_cell(area, radio.mixes.len(), i, n == 2);
            c::tile(
                d,
                cell,
                c::Tile {
                    name: mix.name,
                    source: mix.source,
                    stereo: mix.stereo,
                    levels: mix.levels,
                    selected: header.is_none() && selected == mix_index,
                },
            )?;
            mix_index += 1;
        }
    }
    c::footer(
        d,
        "",
        if header.is_some() {
            "Radio settings"
        } else {
            "Mix settings"
        },
    )
}
