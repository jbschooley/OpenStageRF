// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local 240x240 rendering adapted from ui-demo-panel's mix grid: framed tiles,
//! inverted selection, source names and stereo meter zones. Nothing here travels
//! over I2C. The hardware task flushes each dirty region separately.
use crate::rack::{View, Width, NO_INPUT};
use core::fmt::Write;
use embedded_graphics::{
    mono_font::{
        ascii::{FONT_6X10, FONT_7X13, FONT_8X13, FONT_9X18},
        MonoTextStyle,
    },
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{Line, PrimitiveStyle, Rectangle},
    text::{Baseline, Text},
};
use heapless::{String, Vec};
const WHITE: Rgb565 = Rgb565::WHITE;
const BLACK: Rgb565 = Rgb565::BLACK;
const DIM: Rgb565 = Rgb565::new(15, 30, 15);
const GREEN: Rgb565 = Rgb565::new(6, 50, 6);
const YELLOW: Rgb565 = Rgb565::new(31, 56, 0);
const RED: Rgb565 = Rgb565::new(31, 8, 4);
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub view: View,
    pub show_lock: bool,
    pub locked: bool,
    pub selected: usize,
    pub radio_focus: Option<usize>,
    pub radio_screen: Option<usize>,
    pub radio_draft: u32,
    pub editing: bool,
    pub field: usize,
    pub draft: (u8, u8),
    pub master: (i16, bool),
    pub picker: Option<crate::picker::Picker>,
    pub name_editor: Option<crate::name::Editor>,
    pub awaiting: bool,
    pub message: &'static str,
    pub fresh: bool,
    pub khz: u32,
    pub adc: u8,
}
impl Frame {
    fn kind(&self) -> u8 {
        if !self.fresh || self.view.mixes.is_empty() {
            0
        } else if self.radio_screen.is_some() {
            5
        } else if self.name_editor.is_some() {
            4
        } else if self.picker.is_some() {
            3
        } else if self.editing {
            2
        } else {
            1
        }
    }
    fn first(&self) -> usize {
        0
    }
    fn visible(&self) -> usize {
        self.view.mixes.len()
    }
    fn pending(&self) -> bool {
        if let Some(r) = self.radio_screen.and_then(|i| self.view.radios.get(i)) {
            return self.radio_draft != r.khz;
        }
        if let Some(editor) = self.name_editor {
            return editor.text != self.view.labels[self.selected];
        }
        self.editing
            && (self
                .view
                .routes
                .get(self.selected)
                .is_some_and(|r| *r != self.draft)
                || (self.view.master_supported && self.view.masters[self.selected] != self.master))
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    Full,
    Header,
    Card(usize),
    Meters(usize),
    Field(usize),
    FieldMeter(usize),
    Status,
    Footer,
    Settings,
    PickerMeters,
}
pub struct Renderer {
    previous: Option<Frame>,
}
impl Renderer {
    pub const fn new() -> Self {
        Self { previous: None }
    }
    /// Plan only actual visual changes; steady meter traffic never clears the page.
    pub fn plan(&mut self, frame: &Frame) -> Vec<Region, 40> {
        let mut out = Vec::new();
        let full = self.previous.as_ref().is_none_or(|old| {
            old.kind() != frame.kind()
                || old.view.radios.iter().map(|r| (r.first, r.count)).ne(frame
                    .view
                    .radios
                    .iter()
                    .map(|r| (r.first, r.count)))
                || old.show_lock != frame.show_lock
                || old.picker != frame.picker
                || (frame.kind() == 3 && old.view.slots != frame.view.slots)
                || old.first() != frame.first()
                || old.visible() != frame.visible()
                || (frame.editing
                    && (old.selected != frame.selected || old.view.mixes != frame.view.mixes))
        });
        if full {
            let _ = out.push(Region::Full);
        } else {
            let old = self.previous.as_ref().unwrap();
            if (frame.editing
                && (old.view.labels[old.selected] != frame.view.labels[frame.selected]
                    || old.field != frame.field
                    || old.view.routes != frame.view.routes
                    || old.view.masters != frame.view.masters))
                || old.radio_focus != frame.radio_focus
                || old.view.radios != frame.view.radios
                || old.locked != frame.locked
                || old.khz != frame.khz
                || old.adc != frame.adc
                || (old.selected == old.view.mixes.len())
                    != (frame.selected == frame.view.mixes.len())
            {
                let _ = out.push(Region::Header);
            }
            if frame.kind() == 1 {
                for i in frame.first()..frame.first() + frame.visible() {
                    if old.view.labels[i] != frame.view.labels[i]
                        || old.view.mixes[i] != frame.view.mixes[i]
                        || old.view.masters[i] != frame.view.masters[i]
                        || old.view.routes[i] != frame.view.routes[i]
                        || old.view.slots != frame.view.slots
                        || (old.selected == i && old.radio_focus.is_none())
                            != (frame.selected == i && frame.radio_focus.is_none())
                    {
                        let _ = out.push(Region::Card(i));
                    } else if levels(old, i) != levels(frame, i) {
                        let _ = out.push(Region::Meters(i));
                    }
                }
            } else if frame.kind() == 5 {
                if old.field != frame.field
                    || old.radio_screen != frame.radio_screen
                    || old.radio_draft != frame.radio_draft
                    || old.view.radios != frame.view.radios
                {
                    let _ = out.push(Region::Settings);
                    let _ = out.push(Region::Status);
                    let _ = out.push(Region::Footer);
                }
            } else if frame.kind() == 2 {
                if old.radio_focus != frame.radio_focus
                    || old.radio_screen != frame.radio_screen
                    || old.field != frame.field
                    || old.draft != frame.draft
                    || old.master != frame.master
                    || old.view.masters != frame.view.masters
                    || old.view.master_supported != frame.view.master_supported
                    || old.view.name_supported != frame.view.name_supported
                    || old.view.labels != frame.view.labels
                    || old.view.routes != frame.view.routes
                    || old.view.slots != frame.view.slots
                    || old.locked != frame.locked
                {
                    let _ = out.push(Region::Settings);
                }
            } else if frame.kind() == 4 {
                if old.name_editor != frame.name_editor || old.view.labels != frame.view.labels {
                    let _ = out.push(Region::Settings);
                    let _ = out.push(Region::Footer);
                }
            } else if frame.kind() == 3 && (old.view.levels != frame.view.levels || old.view.mix_levels != frame.view.mix_levels) {
                let _ = out.push(Region::PickerMeters);
            }

            if old.message != frame.message
                || old.awaiting != frame.awaiting
                || old.pending() != frame.pending()
                || old.draft != frame.draft
                || old.master != frame.master
                || old.name_editor != frame.name_editor
                || old.view.routes != frame.view.routes
                || old.view.masters != frame.view.masters
                || old.adc != frame.adc
            {
                let _ = out.push(Region::Status);
            }
            if old.field != frame.field
                || (old.selected == old.view.mixes.len())
                    != (frame.selected == frame.view.mixes.len())
                || old.locked != frame.locked
                || old.awaiting != frame.awaiting
                || old.pending() != frame.pending()
            {
                let _ = out.push(Region::Footer);
            }
        }
        self.previous = Some(frame.clone());
        out
    }
}
fn levels(f: &Frame, i: usize) -> (u8, u8) {
    f.view.mix_level(i)
}
fn rect(x: i32, y: i32, w: u32, h: u32) -> Rectangle {
    Rectangle::new(Point::new(x, y), Size::new(w, h))
}
fn card(f: &Frame, i: usize) -> Rectangle {
    let c = crate::grid::cell(&f.view, i);
    rect(c.x, c.y, c.w, c.h)
}
fn field(i: usize) -> Rectangle {
    rect(4, 50 + i as i32 * 70, 232, 64)
}
fn meter_box(r: Rectangle) -> Rectangle {
    let inset = if r.size.width < 80 { 3 } else { 6 };
    let h = if r.size.height < 30 {
        3
    } else if r.size.height < 45 {
        8
    } else {
        14
    };
    rect(
        r.top_left.x + inset,
        r.top_left.y + r.size.height as i32 - h as i32 - 3,
        r.size.width - 2 * inset as u32,
        h,
    )
}
pub fn bounds(f: &Frame, r: Region) -> Rectangle {
    match r {
        Region::Full => rect(0, 0, 240, 240),
        Region::Header => rect(0, 0, 240, 46),
        Region::Card(i) => card(f, i),
        Region::Meters(i) => meter_box(card(f, i)),
        Region::Field(i) => field(i),
        Region::FieldMeter(i) => {
            let r = field(i);
            rect(10, r.top_left.y + 54, 220, 5)
        }
        Region::Status => rect(0, 198, 240, 18),
        Region::Footer => rect(0, 219, 240, 21),
        Region::Settings => rect(0, 48, 240, 148),
        Region::PickerMeters => rect(0, 48, 240, 130),
    }
}
fn fill<D: DrawTarget<Color = Rgb565>>(d: &mut D, r: Rectangle, c: Rgb565) -> Result<(), D::Error> {
    r.into_styled(PrimitiveStyle::with_fill(c)).draw(d)
}
fn text<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    t: &str,
    x: i32,
    y: i32,
    size: u8,
    c: Rgb565,
) -> Result<(), D::Error> {
    let font = match size {
        0 => &FONT_7X13,
        1 => &FONT_8X13,
        2 => &FONT_9X18,
        _ => &FONT_6X10,
    };
    Text::with_baseline(
        t,
        Point::new(x, y),
        MonoTextStyle::new(font, c),
        Baseline::Top,
    )
    .draw(d)
    .map(|_| ())
}
fn fit(s: &str, max: usize) -> String<48> {
    s.chars()
        .take(max.min(48))
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '?'
            }
        })
        .collect()
}
fn label(f: &Frame, i: usize) -> String<48> {
    let mut s = String::new();
    for &b in &f.view.labels[i] {
        let _ = s.push(if (32..=126).contains(&b) {
            b as char
        } else {
            '?'
        });
    }
    if s.trim().is_empty() {
        s.clear();
        let _ = write!(s, "Mix {}", i + 1);
    }
    s
}
fn source(f: &Frame, ch: u8) -> String<48> {
    let mut s = String::new();
    if ch == NO_INPUT {
        let _ = s.push_str("Off");
    } else if let Some(slot) = f.view.slot_of(ch) {
        let _ = write!(s, "{} / {}", slot.name, ch - slot.first + 1);
    } else {
        let _ = write!(s, "Input {} unavailable", ch as u16 + 1);
    }
    s
}
fn route(f: &Frame, i: usize) -> String<48> {
    let (l, r) = f.view.routes[i];
    let mut s = String::new();
    if f.view.mixes[i] == Width::Mono {
        if let Some(slot) = f.view.slot_of(l) {
            let _ = write!(s, "{} {}", fit(&slot.name, 8), l - slot.first + 1);
            return s;
        }
        return source(f, l);
    }
    if l != NO_INPUT && l.checked_add(1) == Some(r) && f.view.slot_of(l) == f.view.slot_of(r) {
        if let Some(slot) = f.view.slot_of(l) {
            let _ = write!(
                s,
                "{} {}/{}",
                fit(&slot.name, 8),
                l - slot.first + 1,
                r - slot.first + 1
            );
            return s;
        }
    }
    if l == NO_INPUT && r == NO_INPUT {
        let _ = s.push_str("Off");
    } else {
        let _ = write!(s, "L{}  R{}", channel(l), channel(r));
    }
    s
}
fn channel(ch: u8) -> String<8> {
    let mut s = String::new();
    if ch == NO_INPUT {
        let _ = s.push_str("off");
    } else {
        let _ = write!(s, "{}", ch as u16 + 1);
    }
    s
}
fn border<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    r: Rectangle,
    selected: bool,
) -> Result<(), D::Error> {
    // Paint entirely inside the nominal region: a centered 2px stroke leaves
    // stale outer pixels when selection moves and breaks incremental repainting.
    let n = if selected { 2 } else { 1 };
    let c = if selected { WHITE } else { DIM };
    let (x, y, w, h) = (r.top_left.x, r.top_left.y, r.size.width, r.size.height);
    fill(d, rect(x, y, w, n), c)?;
    fill(d, rect(x, y + h as i32 - n as i32, w, n), c)?;
    fill(d, rect(x, y, n, h), c)?;
    fill(d, rect(x + w as i32 - n as i32, y, n, h), c)
}
fn bar<D: DrawTarget<Color = Rgb565>>(d: &mut D, r: Rectangle, level: u8) -> Result<(), D::Error> {
    fill(d, r, BLACK)?;
    let filled = r.size.width * level.min(100) as u32 / 100;
    for (from, to, color) in [(0, 80, GREEN), (80, 95, YELLOW), (95, 100, RED)] {
        let a = r.size.width * from / 100;
        let b = filled.min(r.size.width * to / 100);
        if b > a {
            fill(
                d,
                rect(r.top_left.x + a as i32, r.top_left.y, b - a, r.size.height),
                color,
            )?;
        }
    }
    Ok(())
}
fn header<D: DrawTarget<Color = Rgb565>>(f: &Frame, d: &mut D) -> Result<(), D::Error> {
    fill(d, bounds(f, Region::Header), BLACK)?;
    if f.kind() == 1 {
        return radio_headers(f, d);
    }
    if f.kind() == 5 {
        let mut title = String::<48>::new();
        let _ = write!(title, "Radio {}", f.radio_screen.unwrap() + 1);
        text(d, &title, 4, 3, 2, WHITE)?;
        let mut observed = String::<48>::new();
        let khz = f
            .view
            .radios
            .get(f.radio_screen.unwrap())
            .map_or(f.khz, |r| if r.khz == 0 { f.khz } else { r.khz });
        let _ = write!(observed, "Rack: {}.{:03} MHz", khz / 1000, khz % 1000);
        return text(d, &observed, 4, 28, 0, WHITE);
    }
    let title = if f.kind() == 4 {
        fit("Mix name", 17)
    } else if f.kind() == 3 {
        fit(
            match f.picker.unwrap().step {
                crate::picker::Step::Pair => "Select input",
                crate::picker::Step::Left => "Left input",
                crate::picker::Step::Right => "Right input",
            },
            17,
        )
    } else if f.kind() == 2 {
        label(f, f.selected)
    } else {
        fit("Mixes", 8)
    };
    text(d, &title, 4, 3, 2, WHITE)?;
    // Same monochrome inverted selection vocabulary as the demo; lock remains explicit.
    if f.show_lock {
        let badge = rect(166, 3, 70, 19);
        let focused = f.kind() == 1 && f.selected == f.view.mixes.len();
        fill(d, badge, if focused { WHITE } else { BLACK })?;
        border(d, badge, focused)?;
        text(
            d,
            if f.locked { "LOCKED" } else { "UNLOCKED" },
            174,
            6,
            0,
            if focused {
                BLACK
            } else if f.locked {
                WHITE
            } else {
                YELLOW
            },
        )?;
    }
    let mut freq = String::<48>::new();
    if let Some(p) = f.picker {
        let grid = p.layout(&f.view, f.view.mixes[f.selected]);
        if let Some(cell) = grid.cells.get(p.cursor) {
            let _ = write!(
                freq,
                "{} / {}",
                fit(&label(f, f.selected), 8),
                f.view.slots[cell.slot].name
            );
        } else {
            let _ = write!(freq, "{}", label(f, f.selected));
        }
    } else if f.editing {
        let _ = freq.push_str("Rack: ");
        if f.name_editor.is_some() || f.field == 0 {
            let _ = freq.push_str(label(f, f.selected).trim());
        } else if f.field == 1 {
            let _ = freq.push_str(&fit(&route(f, f.selected), 20));
        } else if f.field == 2 {
            let g = f.view.masters[f.selected].0;
            if f.view.master_supported {
                let _ = write!(
                    freq,
                    "{}{}.{:01} dB",
                    if g < 0 { "-" } else { "" },
                    g.abs() / 10,
                    g.abs() % 10
                );
            } else {
                let _ = freq.push_str("Unavailable");
            }
        } else if f.field == 3 {
            let _ = freq.push_str(if f.view.masters[f.selected].1 {
                "Mute On"
            } else {
                "Mute Off"
            });
        } else {
            let _ = freq.push_str(if f.view.mixes[f.selected] == Width::Stereo {
                "Stereo"
            } else {
                "Mono"
            });
        }
    } else if f.khz > 0 {
        let _ = write!(freq, "{}.{:03} MHz", f.khz / 1000, f.khz % 1000);
    } else {
        let _ = freq.push_str("Rack");
    }
    text(d, &freq, 4, 28, 0, if f.fresh { WHITE } else { DIM })?;
    if f.adc == 2 {
        text(d, "!", 191, 30, 0, YELLOW)?;
    }
    if f.fresh {
        text(d, "LIVE", 209, 30, 0, GREEN)?;
    }
    Line::new(Point::new(4, 45), Point::new(235, 45))
        .into_styled(PrimitiveStyle::with_stroke(DIM, 1))
        .draw(d)
}
fn radio_headers<D: DrawTarget<Color = Rgb565>>(f: &Frame, d: &mut D) -> Result<(), D::Error> {
    let n = crate::grid::radios(&f.view);
    for i in 0..n {
        let w = if n == 2 { 114 } else { 232 };
        let x = 4 + i as i32 * 118;
        let active = f.radio_focus == Some(i);
        let fg = if active { BLACK } else { WHITE };
        let r = rect(x, 0, w, 46);
        if active {
            fill(d, r, WHITE)?;
        }
        let radio = f.view.radios.get(i);
        let khz = radio.map_or(f.khz, |r| if r.khz == 0 { f.khz } else { r.khz });
        let mut title = String::<48>::new();
        let _ = write!(title, "Radio {}", i + 1);
        text(
            d,
            &title,
            x + (w as i32 - title.len() as i32 * 6) / 2,
            1,
            3,
            fg,
        )?;
        let mut freq = String::<48>::new();
        let _ = write!(freq, "{}.{:03}", khz / 1000, khz % 1000);
        text(
            d,
            &freq,
            x + (w as i32 - freq.len() as i32 * 9) / 2,
            12,
            2,
            fg,
        )?;
        let mut sub = String::<48>::new();
        if let Some(r) = radio.filter(|r| !r.group.is_empty() && r.channel.is_some()) {
            let _ = write!(sub, "{} / CH {}", r.group, r.channel.unwrap());
        } else {
            let _ = sub.push_str("MHz");
        }
        let sub = fit(&sub, (w / 6) as usize);
        text(
            d,
            &sub,
            x + (w as i32 - sub.len() as i32 * 6) / 2,
            34,
            3,
            fg,
        )?;
    }
    if f.show_lock {
        text(d, if f.locked { "L" } else { "U" }, 228, 1, 3, YELLOW)?;
    }
    Ok(())
}
fn meters<D: DrawTarget<Color = Rgb565>>(f: &Frame, i: usize, d: &mut D) -> Result<(), D::Error> {
    let r = bounds(f, Region::Meters(i));
    fill(d, r, BLACK)?;
    let (l, v) = levels(f, i);
    let h = r.size.height;
    if f.view.mixes[i] == Width::Stereo {
        let bh = (h - 1) / 2;
        bar(d, rect(r.top_left.x, r.top_left.y, r.size.width, bh), l)?;
        bar(
            d,
            rect(
                r.top_left.x,
                r.top_left.y + h as i32 - bh as i32,
                r.size.width,
                bh,
            ),
            v,
        )
    } else {
        bar(d, r, l)
    }
}
fn tile<D: DrawTarget<Color = Rgb565>>(f: &Frame, i: usize, d: &mut D) -> Result<(), D::Error> {
    let r = card(f, i);
    fill(d, r, BLACK)?;
    let selected = i == f.selected && f.radio_focus.is_none();
    border(d, r, selected)?;
    let compact = r.size.height < 45 || r.size.width < 100;
    let tiny = r.size.height < 30;
    let inset = if compact { 3 } else { 6 };
    let title_h = if compact { 10 } else { 21 };
    if selected {
        fill(
            d,
            rect(
                r.top_left.x + 2,
                r.top_left.y + 2,
                r.size.width - 4,
                title_h,
            ),
            WHITE,
        )?;
    }
    let cols = ((r.size.width - 2 * inset as u32) / if compact { 6 } else { 9 }) as usize;
    text(
        d,
        &fit(&label(f, i), cols),
        r.top_left.x + inset,
        r.top_left.y + if tiny { 1 } else { 3 },
        if compact { 3 } else { 2 },
        if selected { BLACK } else { WHITE },
    )?;
    if r.size.height >= 60 {
        text(
            d,
            &fit(&route(f, i), ((r.size.width - 12) / 8) as usize),
            r.top_left.x + 6,
            r.top_left.y + 29,
            1,
            WHITE,
        )?;
        text(
            d,
            if f.view.master_supported && f.view.masters[i].1 {
                "Mute"
            } else if f.view.mixes[i] == Width::Stereo {
                "Stereo"
            } else {
                "Mono"
            },
            r.top_left.x + 6,
            r.top_left.y + 46,
            0,
            DIM,
        )?;
    }
    meters(f, i, d)
}
fn radio_settings<D: DrawTarget<Color = Rgb565>>(f: &Frame, d: &mut D) -> Result<(), D::Error> {
    fill(d, bounds(f, Region::Settings), BLACK)?;
    let r = f.radio_screen.and_then(|i| f.view.radios.get(i));
    for i in 0..4 {
        let y = 50 + i as i32 * 35;
        border(d, rect(4, y, 232, 32), f.field == i)?;
        text(
            d,
            ["Frequency", "Mode", "Group / Ch", "Mixes"][i],
            10,
            y + 8,
            0,
            DIM,
        )?;
        let mut value = String::<48>::new();
        match i {
            0 => {
                let khz = if f.radio_draft > 0 {
                    f.radio_draft
                } else {
                    f.khz
                };
                let _ = write!(value, "{}.{:03}", khz / 1000, khz % 1000);
            }
            1 => {
                let _ = value.push_str(r.map_or("Fixed", |r| {
                    if r.profile.is_empty() {
                        "Fixed"
                    } else {
                        &r.profile
                    }
                }));
            }
            2 => {
                if let Some(r) = r.filter(|r| r.channel.is_some() && !f.pending()) {
                    let _ = write!(value, "{} / {}", r.group, r.channel.unwrap());
                } else {
                    let _ = value.push_str("Manual");
                }
            }
            _ => {
                let _ = write!(
                    value,
                    "{}",
                    r.map_or(f.view.mixes.len(), |r| r.count as usize)
                );
            }
        }
        text(
            d,
            &fit(&value, 17),
            if i == 0 { 108 } else { 100 },
            y + 8,
            if i == 0 { 1 } else { 3 },
            if i == 0 && f.pending() {
                RED
            } else if i == 0 && r.is_some_and(|r| r.frequency_editable) {
                WHITE
            } else {
                DIM
            },
        )?;
    }
    Ok(())
}
fn settings<D: DrawTarget<Color = Rgb565>>(f: &Frame, d: &mut D) -> Result<(), D::Error> {
    if f.kind() == 5 {
        return radio_settings(f, d);
    }
    fill(d, bounds(f, Region::Settings), BLACK)?;
    if f.name_editor.is_some() {
        return name_editor(f, d);
    }
    for i in 0..5 {
        let (y, h) = (49 + i as i32 * 29, 27);
        let r = rect(4, y, 232, h);
        border(d, r, f.field == i)?;
        let changed = match i {
            1 => f.draft != f.view.routes[f.selected],
            2 => f.master.0 != f.view.masters[f.selected].0,
            3 => f.master.1 != f.view.masters[f.selected].1,
            _ => false,
        };
        let color = if changed {
            RED
        } else if i == 4
            || (matches!(i, 2 | 3) && !f.view.master_supported)
            || (i == 0 && !f.view.name_supported)
        {
            DIM
        } else {
            WHITE
        };
        text(
            d,
            ["Edit name", "Input >", "Level", "Mute", "Format"][i],
            10,
            y + 5,
            1,
            if f.field == i { WHITE } else { DIM },
        )?;
        let mut value = String::<48>::new();
        match i {
            0 => value = label(f, f.selected),
            1 => {
                let mut copy = f.clone();
                copy.view.routes[f.selected] = f.draft;
                value = route(&copy, f.selected);
                let (l, r) = f.draft;
                if f.view.mixes[f.selected] == Width::Stereo
                    && l != r
                    && (l.checked_add(1) != Some(r) || f.view.slot_of(l) != f.view.slot_of(r))
                {
                    value.clear();
                    for (side, ch) in [("L", l), ("R", r)] {
                        if let Some(slot) = f.view.slot_of(ch) {
                            let _ = write!(
                                value,
                                "{} {} {} ",
                                side,
                                fit(&slot.name, 7),
                                ch - slot.first + 1
                            );
                        } else {
                            let _ = write!(value, "{} Off ", side);
                        }
                    }
                }
            }
            2 if !f.view.master_supported => {
                let _ = value.push_str("Unavailable");
            }
            2 => {
                let g = f.master.0;
                let _ = write!(
                    value,
                    "{}{}.{:01} dB",
                    if g < 0 { "-" } else { "" },
                    g.abs() / 10,
                    g.abs() % 10
                );
            }
            3 if !f.view.master_supported => {
                let _ = value.push_str("Unavailable");
            }
            3 => {
                let _ = value.push_str(if f.master.1 { "On" } else { "Off" });
            }
            _ => {
                let _ = value.push_str(if f.view.mixes[f.selected] == Width::Stereo {
                    "Stereo (fixed)"
                } else {
                    "Mono (fixed)"
                });
            }
        }
        text(d, &fit(&value, 17), 96, y + 6, 1, color)?;
    }
    Ok(())
}
fn name_editor<D: DrawTarget<Color = Rgb565>>(f: &Frame, d: &mut D) -> Result<(), D::Error> {
    let e = f.name_editor.unwrap();
    for i in 0..8 {
        let x = 5 + i as i32 * 29;
        border(d, rect(x, 50, 27, 24), e.focus == i)?;
        let color = if e.text[i] != f.view.labels[f.selected][i] {
            RED
        } else {
            WHITE
        };
        text(
            d,
            core::str::from_utf8(&e.text[i..i + 1]).unwrap_or("?"),
            x + 9,
            54,
            1,
            color,
        )?;
        if e.position == i {
            fill(d, rect(x + 5, 76, 17, 2), WHITE)?;
        }
    }
    for (i, &ch) in osrf_mix_label::ALPHABET.iter().enumerate() {
        let x = 5 + (i % 8) as i32 * 29;
        let y = 82 + (i / 8) as i32 * 14;
        let selected = e.focus == i + 8;
        fill(d, rect(x, y, 27, 14), if selected { WHITE } else { BLACK })?;
        let glyph = [if ch == b' ' { b'_' } else { ch }];
        text(
            d,
            core::str::from_utf8(&glyph).unwrap(),
            x + 10,
            y + 1,
            0,
            if selected { BLACK } else { WHITE },
        )?;
    }
    Ok(())
}
fn picker<D: DrawTarget<Color = Rgb565>>(
    f: &Frame,
    d: &mut D,
    meters_only: bool,
) -> Result<(), D::Error> {
    let p = f.picker.unwrap();
    let layout = p.layout(&f.view, f.view.mixes[f.selected]);
    if !meters_only {
        fill(d, rect(0, 48, 240, 148), BLACK)?;
        for &(slot, row) in &layout.headings {
            if row >= p.scroll && row < p.scroll + 5 {
                text(
                    d,
                    &f.view.slots[slot].name,
                    4,
                    49 + (row - p.scroll) as i32 * 26,
                    1,
                    DIM,
                )?;
            }
        }
    }
    for (i, c) in layout.cells.iter().enumerate() {
        if c.row < p.scroll || c.row >= p.scroll + 5 {
            continue;
        }
        let x = 4 + c.col as i32 * 59;
        let y = 49 + (c.row - p.scroll) as i32 * 26;
        if !meters_only {
            let active = i == p.cursor;
            fill(d, rect(x, y, 55, 14), if active { WHITE } else { BLACK })?;
            let mut name = String::<48>::new();
            let first = f.view.slots[c.slot].first;
            if c.ch != c.other {
                let _ = write!(name, "{}{}{}", c.ch - first + 1, if f.view.mixes[f.selected] == Width::Mono { "+" } else { "/" }, c.other - first + 1);
            } else {
                let _ = write!(name, "{}", c.ch - first + 1);
            }
            text(
                d,
                &name,
                x + 2,
                y + 1,
                0,
                if active { BLACK } else { WHITE },
            )?;
        }
        bar(d, rect(x, y + 15, 55, 3), f.view.level(c.ch))?;
        if p.paired(f.view.mixes[f.selected]) || c.ch != c.other {
            bar(d, rect(x, y + 20, 55, 3), f.view.level(c.other))?;
        }
    }
    Ok(())
}
fn status<D: DrawTarget<Color = Rgb565>>(f: &Frame, d: &mut D) -> Result<(), D::Error> {
    if f.kind() == 1 {
        return Ok(());
    }
    fill(d, bounds(f, Region::Status), BLACK)?;
    if f.kind() == 5 {
        return text(
            d,
            if !f.message.is_empty() {
                f.message
            } else if f.pending() {
                "Pending frequency"
            } else if f
                .view
                .radios
                .get(f.radio_screen.unwrap())
                .is_some_and(|r| r.frequency_editable)
            {
                "Left/Right: frequency"
            } else {
                "Radio settings are read-only"
            },
            4,
            201,
            0,
            if f.pending() { RED } else { DIM },
        );
    }
    if f.picker.is_some() {
        return text(
            d,
            if f.adc == 2 {
                "! Analog input controls offline"
            } else {
                "Center: select  B: cancel"
            },
            4,
            201,
            0,
            if f.adc == 2 { YELLOW } else { DIM },
        );
    }
    if f.editing {
        if f.message.is_empty() && f.pending() {
            let mut s = String::<48>::new();
            let _ = s.push_str("Pending:");
            if f.name_editor.is_some() {
                let _ = s.push_str(" name");
            } else {
                for (changed, name) in [
                    (f.draft != f.view.routes[f.selected], " input"),
                    (
                        f.view.master_supported && f.master.0 != f.view.masters[f.selected].0,
                        " level",
                    ),
                    (
                        f.view.master_supported && f.master.1 != f.view.masters[f.selected].1,
                        " mute",
                    ),
                ] {
                    if changed {
                        let _ = s.push_str(name);
                    }
                }
            }
            return text(d, &s, 4, 201, 0, RED);
        }
        let (t, c) = if !f.message.is_empty() {
            (
                if f.message == "Applied / read back" {
                    "Applied"
                } else {
                    f.message
                },
                if f.awaiting {
                    YELLOW
                } else if f.pending() {
                    RED
                } else {
                    if f.message == "Applied / read back" {
                        GREEN
                    } else {
                        YELLOW
                    }
                },
            )
        } else if f.pending() {
            ("Pending; Apply to send / Undo to reset", RED)
        } else {
            if f.name_editor.is_some() {
                ("Center: type   _ = space", DIM)
            } else {
                ("Matches rack", GREEN)
            }
        };
        text(d, &fit(t, 33), 4, 201, 0, c)
    } else {
        if f.view.mixes.len() > 4 {
            let mut s = String::<48>::new();
            let _ = write!(
                s,
                "Mixes {}-{} / {}",
                f.first() + 1,
                f.first() + f.visible(),
                f.view.mixes.len()
            );
            text(d, &s, 4, 201, 0, DIM)
        } else {
            Ok(())
        }
    }
}
fn footer<D: DrawTarget<Color = Rgb565>>(f: &Frame, d: &mut D) -> Result<(), D::Error> {
    fill(d, bounds(f, Region::Footer), BLACK)?;
    Line::new(Point::new(4, 219), Point::new(235, 219))
        .into_styled(PrimitiveStyle::with_stroke(DIM, 1))
        .draw(d)?;
    if f.kind() == 5 {
        for (index, x, label) in [(4, 4, "Apply"), (5, 80, "Undo"), (6, 184, "Back")] {
            let active = f.field == index;
            fill(d, rect(x, 223, 52, 15), if active { WHITE } else { BLACK })?;
            let enabled = if index == 4 {
                f.pending() && !f.locked && !f.awaiting
            } else {
                !f.awaiting
            };
            text(
                d,
                label,
                x + 6,
                225,
                0,
                if active {
                    BLACK
                } else if enabled {
                    WHITE
                } else {
                    DIM
                },
            )?;
        }
        return Ok(());
    }
    if let Some(editor) = f.name_editor {
        for (index, x, label) in [(72, 4, "Apply"), (73, 80, "Undo"), (74, 184, "Back")] {
            let active = editor.focus == index;
            fill(d, rect(x, 223, 52, 15), if active { WHITE } else { BLACK })?;
            let enabled = if index == 72 {
                f.pending() && !f.locked && !f.awaiting && editor.valid().is_some()
            } else {
                !f.awaiting
            };
            text(
                d,
                label,
                x + 6,
                225,
                0,
                if active {
                    BLACK
                } else if enabled {
                    WHITE
                } else {
                    DIM
                },
            )?;
        }
        Ok(())
    } else if let Some(p) = f.picker {
        let n = p.layout(&f.view, f.view.mixes[f.selected])
            .cells
            .len();
        let stereo = f.view.mixes[f.selected] == Width::Stereo;
        for (i, x, label) in [
            (0, 4, "Off"),
            (
                1,
                80,
                if stereo {
                    if p.step == crate::picker::Step::Pair {
                        "Split"
                    } else {
                        "Pairs"
                    }
                } else {
                    if p.summed { "Single" } else { "Sum" }
                },
            ),
            (2, 184, "Back"),
        ] {
            let active = p.cursor == n + i;
            fill(d, rect(x, 223, 52, 15), if active { WHITE } else { BLACK })?;
            text(d, label, x + 6, 225, 0, if active { BLACK } else { WHITE })?;
        }
        Ok(())
    } else if f.kind() == 2 {
        let enabled = f.pending() && !f.locked && !f.awaiting;
        for (index, x, w, label, available) in [
            (5, 4, 58, "Apply", enabled),
            (6, 80, 52, "Undo", f.pending() && !f.awaiting),
            (7, 184, 52, "Back", !f.awaiting),
        ] {
            let active = f.field == index;
            fill(d, rect(x, 223, w, 15), if active { WHITE } else { BLACK })?;
            text(
                d,
                label,
                x + 6,
                225,
                0,
                if active {
                    BLACK
                } else if available {
                    WHITE
                } else {
                    DIM
                },
            )?;
        }
        Ok(())
    } else {
        text(
            d,
            if f.show_lock && f.selected == f.view.mixes.len() {
                if f.locked {
                    "C Unlock"
                } else {
                    "C Lock"
                }
            } else {
                "C Open"
            },
            4,
            225,
            0,
            WHITE,
        )?;
        text(d, "Hold C Home", 154, 225, 0, DIM)
    }
}
/// Draw a single planned region. All pixels are panel-local; meter-only redraws
/// paint just the meter footprint and leave text/selection untouched.
pub fn paint<D: DrawTarget<Color = Rgb565>>(
    f: &Frame,
    r: Region,
    d: &mut D,
) -> Result<(), D::Error> {
    match r {
        Region::Full => {
            d.clear(BLACK)?;
            header(f, d)?;
            match f.kind() {
                0 => {
                    text(d, "Waiting for rack", 40, 99, 2, WHITE)?;
                    text(d, "Reconnecting automatically", 45, 129, 0, DIM)?;
                }
                1 => {
                    for i in f.first()..f.first() + f.visible() {
                        tile(f, i, d)?;
                    }
                }
                2 | 4 | 5 => settings(f, d)?,
                _ => picker(f, d, false)?,
            }
            status(f, d)?;
            footer(f, d)
        }
        Region::Header => header(f, d),
        Region::Card(i) => tile(f, i, d),
        Region::Meters(i) => meters(f, i, d),
        Region::Field(_) | Region::Settings => settings(f, d),
        Region::FieldMeter(_) => settings(f, d),
        Region::PickerMeters => picker(f, d, true),
        Region::Status => status(f, d),
        Region::Footer => footer(f, d),
    }
}
