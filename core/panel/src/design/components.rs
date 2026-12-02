// SPDX-License-Identifier: AGPL-3.0-or-later
//! Small reusable widgets. Geometry and input helpers are shared by every screen.
use super::{
    font::{self, Font},
    theme as t,
};
use embedded_graphics::{
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{PrimitiveStyle, Rectangle},
};

pub fn rect(x: i32, y: i32, w: u32, h: u32) -> Rectangle {
    Rectangle::new(Point::new(x, y), Size::new(w, h))
}
pub fn fill<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    r: Rectangle,
    c: Rgb565,
) -> Result<(), D::Error> {
    r.into_styled(PrimitiveStyle::with_fill(c)).draw(d)
}
pub fn text<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    s: &str,
    r: Rectangle,
    f: Font,
    c: Rgb565,
    bg: Rgb565,
) -> Result<(), D::Error> {
    let fitted = f.fit(s, r.size.width);
    f.draw(&mut d.clipped(&r), &fitted, r.top_left, c, bg)
}
pub fn centered<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    s: &str,
    r: Rectangle,
    f: Font,
    c: Rgb565,
    bg: Rgb565,
) -> Result<(), D::Error> {
    let fitted = f.fit(s, r.size.width);
    let x = r.top_left.x + (r.size.width - f.width(&fitted)) as i32 / 2;
    f.draw(
        &mut d.clipped(&r),
        &fitted,
        Point::new(x, r.top_left.y),
        c,
        bg,
    )
}
/// Shared keycap/action treatment, including selected text contrast.
pub fn button<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    area: Rectangle,
    caption: &str,
    font: Font,
    selected: bool,
    unselected: Rgb565,
) -> Result<(), D::Error> {
    let bg = if selected { t::TEXT } else { unselected };
    fill(d, area, bg)?;
    let value = font.fit(caption, area.size.width);
    let x = area.top_left.x + (area.size.width - font.width(&value)) as i32 / 2;
    let y = area.top_left.y + (area.size.height as i32 - font.height as i32).div_euclid(2);
    font.draw(
        &mut d.clipped(&area),
        &value,
        Point::new(x, y),
        if selected { t::BACKGROUND } else { t::TEXT },
        bg,
    )
}
pub fn header<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    title: &str,
    context: &str,
) -> Result<(), D::Error> {
    text(
        d,
        title,
        rect(t::MARGIN, 3, 228, 23),
        font::TITLE,
        t::TEXT,
        t::BACKGROUND,
    )?;
    text(
        d,
        context,
        rect(t::MARGIN, 25, 228, 13),
        font::SMALL,
        t::SECONDARY,
        t::BACKGROUND,
    )?;
    fill(d, rect(0, t::HEADER + 2, 240, 1), t::LINE)
}
pub fn footer<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    left: &str,
    right: &str,
) -> Result<(), D::Error> {
    // A footer can replace another screen's defaults. Clear empty/shorter labels too.
    fill(
        d,
        rect(0, t::FOOTER, 240, 240 - t::FOOTER as u32),
        t::BACKGROUND,
    )?;
    fill(d, rect(0, t::FOOTER - 1, 240, 1), t::LINE)?;
    text(
        d,
        left,
        rect(t::MARGIN, t::FOOTER + 5, 112, 16),
        font::BODY,
        t::SECONDARY,
        t::BACKGROUND,
    )?;
    let s = font::BODY.fit(right, 112);
    font::BODY.draw(
        d,
        &s,
        Point::new(234 - font::BODY.width(&s) as i32, t::FOOTER + 5),
        t::TEXT,
        t::BACKGROUND,
    )
}

/// Wrap-aware list state, independent of rendering and the size of the backing list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListState {
    pub selected: usize,
    pub first: usize,
}
impl ListState {
    pub fn new(selected: usize, len: usize, visible: usize) -> Self {
        let mut s = Self {
            selected: selected.min(len.saturating_sub(1)),
            first: 0,
        };
        s.reveal(len, visible);
        s
    }
    pub fn step(&mut self, delta: i32, len: usize, visible: usize) {
        if len == 0 {
            *self = Self::default();
            return;
        }
        self.selected = (self.selected as i32 + delta).rem_euclid(len as i32) as usize;
        self.reveal(len, visible);
    }
    pub fn reveal(&mut self, len: usize, visible: usize) {
        if len == 0 || visible == 0 {
            *self = Self::default();
            return;
        }
        self.selected = self.selected.min(len - 1);
        self.first = self.first.min(len.saturating_sub(visible));
        if self.selected < self.first {
            self.first = self.selected;
        }
        if self.selected >= self.first + visible {
            self.first = self.selected + 1 - visible;
        }
    }
}
#[derive(Clone, Copy)]
pub struct Row<'a> {
    pub label: &'a str,
    pub value: &'a str,
    pub changed: bool,
    pub enabled: bool,
}
impl<'a> Row<'a> {
    pub const fn new(label: &'a str, value: &'a str) -> Self {
        Self {
            label,
            value,
            changed: false,
            enabled: true,
        }
    }
    pub const fn changed(mut self) -> Self {
        self.changed = true;
        self
    }
}
pub fn list<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    rows: &[Row<'_>],
    state: ListState,
    area: Rectangle,
    row_height: i32,
) -> Result<(), D::Error> {
    list_with_focus(d, rows, state, area, row_height, true)
}
pub fn list_with_focus<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    rows: &[Row<'_>],
    state: ListState,
    area: Rectangle,
    row_height: i32,
    focused: bool,
) -> Result<(), D::Error> {
    let visible = (area.size.height as i32 / row_height).max(1) as usize;
    let mut state = state;
    state.reveal(rows.len(), visible);
    for (i, row) in rows.iter().enumerate().skip(state.first).take(visible) {
        let y = area.top_left.y + (i - state.first) as i32 * row_height;
        let selected = i == state.selected;
        let bg = if selected { t::SURFACE } else { t::BACKGROUND };
        let c = if !row.enabled {
            t::SECONDARY
        } else if row.changed {
            t::CHANGED
        } else {
            t::TEXT
        };
        fill(
            d,
            rect(
                area.top_left.x,
                y,
                area.size.width.saturating_sub(4),
                row_height as u32,
            ),
            bg,
        )?;
        if selected {
            fill(
                d,
                rect(area.top_left.x, y + 3, 2, (row_height - 6) as u32),
                if focused { t::ACCENT } else { t::LINE },
            )?;
        }
        let value = font::BODY.fit(row.value, 118);
        let value_width = font::BODY.width(&value);
        let available = area.size.width.saturating_sub(value_width + 20);
        text(
            d,
            row.label,
            rect(area.top_left.x + 7, y + 7, available, 18),
            font::BODY,
            c,
            bg,
        )?;
        font::BODY.draw(
            d,
            &value,
            Point::new(
                area.top_left.x + area.size.width as i32 - 10 - value_width as i32,
                y + 7,
            ),
            c,
            bg,
        )?;
    }
    scrollbar(d, area, rows.len(), state.first, visible)
}
pub fn scrollbar<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    area: Rectangle,
    len: usize,
    first: usize,
    visible: usize,
) -> Result<(), D::Error> {
    if len <= visible {
        return Ok(());
    }
    let x = area.top_left.x + area.size.width as i32 - 2;
    fill(d, rect(x, area.top_left.y, 2, area.size.height), t::LINE)?;
    let h = (area.size.height * visible as u32 / len as u32).max(5);
    let y =
        area.top_left.y + ((area.size.height - h) * first as u32 / (len - visible) as u32) as i32;
    fill(d, rect(x, y, 2, h), t::SECONDARY)
}
/// Contiguous meter zones: there are no blank pixels between green/yellow/red.
pub fn meter<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    area: Rectangle,
    level: u8,
) -> Result<(), D::Error> {
    fill(d, area, t::SURFACE)?;
    let active = area.size.width * (level.min(100) as u32) / 100;
    for (start, end, c) in [(0, 70, t::GREEN), (70, 90, t::YELLOW), (90, 100, t::RED)] {
        let a = area.size.width * start / 100;
        let b = (area.size.width * end / 100).min(active);
        if b > a {
            fill(
                d,
                rect(
                    area.top_left.x + a as i32,
                    area.top_left.y,
                    b - a,
                    area.size.height,
                ),
                c,
            )?;
        }
    }
    Ok(())
}
/// Discrete audio capacity units: mono one, stereo two. Wire-bit usage is not
/// proportional to the number of mixes, so it must never drive this widget.
pub fn capacity_units<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    area: Rectangle,
    used: u16,
    total: u16,
) -> Result<(), D::Error> {
    fill(d, area, t::BACKGROUND)?;
    let count = total.min(32) as u32;
    if count == 0 { return Ok(()); }
    let gap = 2u32;
    let width = area.size.width.saturating_sub(gap * (count - 1));
    for i in 0..count {
        let left = width * i / count + gap * i;
        let right = width * (i + 1) / count + gap * i;
        fill(d, rect(area.top_left.x + left as i32, area.top_left.y, right - left, area.size.height),
            if i < used as u32 { if used > total { t::RED } else { t::ACCENT } } else { t::SURFACE })?;
    }
    Ok(())
}
#[derive(Clone, Copy)]
pub struct Tile<'a> {
    pub name: &'a str,
    pub source: &'a str,
    pub stereo: bool,
    pub levels: (u8, u8),
    pub selected: bool,
}
pub fn tile<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    area: Rectangle,
    v: Tile<'_>,
) -> Result<(), D::Error> {
    area.into_styled(PrimitiveStyle::with_stroke(
        if v.selected { t::TEXT } else { t::LINE },
        1,
    ))
    .draw(d)?;
    // Eight mixes in one radio column have only 19-20px each. Keep the name
    // and meters side by side instead of drawing meters over the glyphs.
    if area.size.height < 30 {
        let bg = if v.selected { t::TEXT } else { t::BACKGROUND };
        if v.selected {
            fill(
                d,
                rect(
                    area.top_left.x + 1,
                    area.top_left.y + 1,
                    area.size.width - 2,
                    area.size.height - 2,
                ),
                bg,
            )?;
        }
        let name_w = area.size.width * 3 / 5;
        text(
            d,
            v.name,
            rect(area.top_left.x + 3, area.top_left.y + 3, name_w - 5, 13),
            font::SMALL,
            if v.selected { t::BACKGROUND } else { t::TEXT },
            bg,
        )?;
        return tile_meters(d, area, v);
    }
    let small = area.size.height < 44;
    let font = if small {
        font::SMALL
    } else if area.size.width < 76 {
        font::BODY
    } else {
        font::TITLE
    };
    let title_h = font.height + 2;
    let bg = if v.selected { t::TEXT } else { t::BACKGROUND };
    if v.selected {
        fill(
            d,
            rect(
                area.top_left.x + 1,
                area.top_left.y + 1,
                area.size.width - 2,
                title_h.min(area.size.height - 2),
            ),
            bg,
        )?;
    }
    text(
        d,
        v.name,
        rect(
            area.top_left.x + 4,
            area.top_left.y + 2,
            area.size.width - 8,
            font.height,
        ),
        font,
        if v.selected { t::BACKGROUND } else { t::TEXT },
        bg,
    )?;
    if area.size.height > 62 {
        text(
            d,
            v.source,
            rect(
                area.top_left.x + 4,
                area.top_left.y + title_h as i32 + 5,
                area.size.width - 8,
                17,
            ),
            font::BODY,
            t::SECONDARY,
            t::BACKGROUND,
        )?;
    }
    if area.size.height > 94 {
        text(
            d,
            if v.stereo { "Stereo" } else { "Mono" },
            rect(
                area.top_left.x + 4,
                area.top_left.y + title_h as i32 + 26,
                area.size.width - 8,
                13,
            ),
            font::SMALL,
            t::SECONDARY,
            t::BACKGROUND,
        )?;
    }
    tile_meters(d, area, v)
}
/// Repaint only a tile's meter footprints. Names and focus are untouched.
pub fn tile_meters<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    area: Rectangle,
    v: Tile<'_>,
) -> Result<(), D::Error> {
    if area.size.height < 30 {
        let name_w = area.size.width * 3 / 5;
        let x = area.top_left.x + name_w as i32;
        let w = area.size.width - name_w - 3;
        let y = area.top_left.y + (area.size.height as i32 - if v.stereo { 7 } else { 3 }) / 2;
        meter(d, rect(x, y, w, 3), v.levels.0)?;
        if v.stereo {
            meter(d, rect(x, y + 4, w, 3), v.levels.1)?;
        }
        return Ok(());
    }
    let h = if area.size.height < 44 {
        2
    } else if area.size.height < 62 {
        3
    } else {
        5
    };
    let y = area.top_left.y + area.size.height as i32
        - 3
        - h * if v.stereo { 2 } else { 1 }
        - if v.stereo { 1 } else { 0 };
    meter(
        d,
        rect(area.top_left.x + 3, y, area.size.width - 6, h as u32),
        v.levels.0,
    )?;
    if v.stereo {
        meter(
            d,
            rect(
                area.top_left.x + 3,
                y + h + 1,
                area.size.width - 6,
                h as u32,
            ),
            v.levels.1,
        )?;
    }
    Ok(())
}
/// Grid fills the available rectangle; an incomplete last row spans its width.
pub fn grid_cell(area: Rectangle, count: usize, index: usize, one_column: bool) -> Rectangle {
    let count = count.max(1);
    let index = index.min(count - 1);
    // one column per radio, the mixes stacked top to bottom as on the web page (Jacob,
    // 2026-10-25; for this display, maybe a grid again on a larger one); two only past 8 mixes
    let cols = if one_column || count <= 8 { 1 } else { 2 };
    let rows = count.div_ceil(cols);
    let row = index / cols;
    let col = index % cols;
    let row_cols = (count - row * cols).min(cols);
    let x0 = (col as u32 * (area.size.width + t::GAP)) / row_cols as u32;
    let x1 = (((col + 1) as u32 * (area.size.width + t::GAP)) / row_cols as u32) - t::GAP;
    let y0 = row as u32 * (area.size.height + t::GAP) / rows as u32;
    let y1 = (row + 1) as u32 * (area.size.height + t::GAP) / rows as u32 - t::GAP;
    rect(
        area.top_left.x + x0 as i32,
        area.top_left.y + y0 as i32,
        x1 - x0,
        y1 - y0,
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lists_wrap_and_keep_selected_row_visible() {
        for n in 1..40 {
            let mut s = ListState::default();
            s.step(-1, n, 5);
            assert_eq!(s.selected, n - 1);
            assert!(s.selected < s.first + 5);
            s.step(1, n, 5);
            assert_eq!(s, ListState::default());
        }
    }
    #[test]
    fn grids_fill_available_area_without_overlap() {
        let a = rect(2, 43, 236, 172);
        for n in 1..=16 {
            for i in 0..n {
                let r = grid_cell(a, n, i, false);
                assert!(r.size.width > 0 && r.size.height > 0);
                assert!(r.top_left.x >= 2 && r.top_left.y >= 43);
                assert!(r.top_left.x + r.size.width as i32 <= 238);
                assert!(r.top_left.y + r.size.height as i32 <= 215);
                for j in 0..i {
                    let p = grid_cell(a, n, j, false);
                    assert!(r.intersection(&p).size == Size::zero());
                }
            }
        }
        assert_eq!(grid_cell(a, 3, 2, false).size.width, 236);
    }
}
