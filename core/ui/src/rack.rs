// SPDX-License-Identifier: AGPL-3.0-or-later
//! The rack's live view and its source picker.
//!
//! [`RackView`] is the snapshot the rack's audio task publishes: the
//! input slots (name, channel count, lock), a level per input channel,
//! the mixes it runs with their names, and the route of every mix.  The
//! Idle screen draws one [`Widget::MixStrip`] per enabled mix from it (up
//! to [`MAX_MIXES`]; a panel too short for them all pages, Up / Down,
//! [`UiState::rack_strips_per_view`]); the **source picker**
//! ([`ScreenId::RouteSelect`]) draws a grid of cells, one per channel
//! (mono mix) or channel pair (stereo mix), grouped under their slot's
//! heading, with a live meter under every cell.
//!
//! The grid is laid out in cells, not pixels: [`GridLayout::build`]
//! takes the number of cell columns the panel has and produces a list
//! of lines — a heading line or a line of cells — that the renderer
//! walks top to bottom and the handler walks with the joystick.  Small
//! slots share a line (two analog modules sit side by side under their
//! own headings); a slot wider than the remaining columns starts its
//! own group.  Anything taller than the panel scrolls by line, cursor
//! kept in view.

use crate::{Command, ScreenId, UiState, Widget, WidgetList};
use core::fmt::Write as _;
use heapless::{String, Vec};
use osrf_driver_input_joystick5way::{Direction, JoystickEvent};
use osrf_link_mode::label::LABEL_LEN;
use osrf_link_mode::Width;

pub const MAX_SLOTS: usize = 8;
pub const MAX_INPUTS: usize = 32;
/// Mix strips the rack can show: the most mixes a carrier layout has (`[Mono; 8]` on the
/// ~2 Mb/s carrier) and the control API's eight mix definitions, as [`crate::audio::MAX_MIXES`].
pub const MAX_MIXES: usize = crate::audio::MAX_MIXES;
/// Route entry meaning silence (mirrors `osrf_audio::input::NO_INPUT`).
pub const NO_INPUT: u8 = 0xFF;
/// Cell width in glyphs: a label like `13/14` or a slot name like
/// `Analog 1`, plus [`CELL_GAP_PX`] between cells.
pub const CELL_COLS: u8 = 8;
/// Pixels between cells, so two headings on one line do not touch.
pub const CELL_GAP_PX: u8 = 4;
/// Glyph width of the UI font.
pub const GLYPH_PX: u8 = 9;
/// Pixel pitch of one cell column.
pub const CELL_PITCH_PX: u16 = CELL_COLS as u16 * GLYPH_PX as u16 + CELL_GAP_PX as u16;

/// One input module as the UI sees it.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SlotView {
    pub name: String<12>,
    pub channels: u8,
    /// Flat index of this slot's first channel.
    pub first: u8,
    /// `None` for inputs without a lock concept (analog); `Some(true)`
    /// locked and synchronous; `Some(false)` no signal or off-clock.
    pub lock: Option<bool>,
}

/// What the rack's audio task publishes for the UI.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RackView {
    pub slots: Vec<SlotView, MAX_SLOTS>,
    /// Per input channel, 0 = −60 dBFS or below … 100 = 0 dBFS.
    pub levels: [u8; MAX_INPUTS],
    /// Per input channel, the peak magnitude (24-bit full scale) the level came from: the
    /// control API's dBFS meters are computed from it off the audio path
    /// (`docs/control/VISIONCB_HTTP_API.md` Q10).
    pub peaks: [u32; MAX_INPUTS],
    /// Per mix: (left, right) flat channel numbers, [`NO_INPUT`] = silence.
    pub routes: [(u8, u8); MAX_MIXES],
    /// The mixes the rack runs (enabled), in carrier order, by width: one strip each.  Empty
    /// until the audio task first publishes; the screens use the profile's layout until then.
    pub mixes: Vec<Width, MAX_MIXES>,
    /// Their names as the labels block carries them (`osrf_link_mode::label`: space padded,
    /// all spaces = no name, shown as `Mix N`).  Read only when [`Self::mixes`] is set.
    pub labels: [[u8; LABEL_LEN]; MAX_MIXES],
    /// Stable on-air IDs for these carrier positions (zero means no mix).
    pub mix_ids: [u8; MAX_MIXES],
    /// Per mix strip: (left, right) peak magnitude after its master gain (24-bit full scale; a
    /// clipped sample reads 0x7F_FFFF), held since the last publish.  Read only when
    /// [`Self::mix_metered`].
    pub mix_peaks: [(u32, u32); MAX_MIXES],
    /// Whether the feed measured [`Self::mix_peaks`] (else a meter falls back to the inputs).
    pub mix_metered: bool,
}

impl RackView {
    pub const fn empty() -> Self {
        RackView {
            slots: Vec::new(),
            levels: [0; MAX_INPUTS],
            peaks: [0; MAX_INPUTS],
            routes: [(NO_INPUT, NO_INPUT); MAX_MIXES],
            mixes: Vec::new(),
            labels: [[b' '; LABEL_LEN]; MAX_MIXES],
            mix_ids: [0; MAX_MIXES],
            mix_peaks: [(0, 0); MAX_MIXES],
            mix_metered: false,
        }
    }
    pub fn channels(&self) -> u8 {
        self.slots.iter().map(|s| s.channels).sum()
    }
    /// Which slot holds flat channel `ch`.
    pub fn slot_of(&self, ch: u8) -> Option<(usize, &SlotView)> {
        self.slots
            .iter()
            .enumerate()
            .find(|(_, s)| ch >= s.first && ch < s.first + s.channels)
    }
    /// The level of flat channel `ch`.
    pub fn level(&self, ch: u8) -> u8 {
        if ch == NO_INPUT {
            0
        } else {
            self.levels[(ch as usize).min(MAX_INPUTS - 1)]
        }
    }
    /// A route in words: `Ultranet A 5/6`, `Analog 1 ch 2`,
    /// `L Analog 1 ch 1 / R Ultranet A 7`, or `silence`.
    pub fn route_text(&self, route: (u8, u8), out: &mut String<48>) {
        let (l, r) = route;
        if l == NO_INPUT && r == NO_INPUT {
            let _ = out.push_str("silence");
            return;
        }
        let same_slot =
            matches!((self.slot_of(l), self.slot_of(r)), (Some((a, _)), Some((b, _))) if a == b);
        if l == r {
            self.channel_text(l, out);
        } else if same_slot && r == l.wrapping_add(1) {
            // A natural pair within one slot (odd/even relative to it).
            if let Some((_, s)) = self.slot_of(l) {
                if (l - s.first) % 2 == 0 {
                    let _ = write!(out, "{} {}/{}", s.name, l - s.first + 1, r - s.first + 1);
                    return;
                }
            }
            let _ = out.push_str("L ");
            self.channel_text(l, out);
            let _ = out.push_str(" / R ");
            self.channel_text(r, out);
        } else {
            let _ = out.push_str("L ");
            self.channel_text(l, out);
            let _ = out.push_str(" / R ");
            self.channel_text(r, out);
        }
    }
    pub fn channel_text(&self, ch: u8, out: &mut String<48>) {
        match self.slot_of(ch) {
            Some((_, s)) => {
                let _ = write!(out, "{} ch {}", s.name, ch - s.first + 1);
            }
            None if ch == NO_INPUT => {
                let _ = out.push_str("silence");
            }
            None => {
                let _ = write!(out, "ch {}", ch + 1);
            }
        }
    }
}

/// Where the picker is in choosing a route.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Step {
    /// One cell per channel pair (a stereo mix) or per channel (mono).
    #[default]
    Whole,
    /// A split stereo route: choosing the left channel.
    Left,
    /// … then the right channel.
    Right,
}

/// The picker's state, on [`UiState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct RouteSel {
    pub mix: u8,
    pub step: Step,
    /// Index into [`GridLayout::cells`].
    pub cursor: u8,
    /// First grid line shown.
    pub scroll: u8,
    /// The left channel chosen so far in a split route.
    pub pending_left: u8,
}

/// One selectable cell of the grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub slot: u8,
    /// Flat index of the cell's first channel.
    pub ch: u8,
    /// 1 (mono) or 2 (a pair).
    pub span: u8,
    pub col: u8,
    /// Index of the [`GridLine::Cells`] line holding this cell.
    pub line: u8,
}

pub const MAX_CELLS: usize = MAX_INPUTS;
pub const MAX_LINES: usize = MAX_SLOTS * 2 + MAX_INPUTS / 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridLine {
    /// Slot headings, each above its first cell: (slot, column).
    Heading {
        entries: [(u8, u8); MAX_SLOTS],
        n: u8,
    },
    /// A line of cells: `cells[first..first + n]`.
    Cells { first: u8, n: u8, span: u8 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridLayout {
    pub cols: u8,
    pub cells: Vec<Cell, MAX_CELLS>,
    pub lines: Vec<GridLine, MAX_LINES>,
}

impl GridLayout {
    /// Lay the slots out for a mix of width `width` on a panel `cols`
    /// cells wide.
    pub fn build(view: &RackView, width: Width, cols: u8) -> Self {
        let cols = cols.max(1);
        let span = match width {
            Width::Stereo => 2,
            Width::Mono => 1,
        };
        let mut g = GridLayout {
            cols,
            cells: Vec::new(),
            lines: Vec::new(),
        };
        // The group being filled: its heading line and its single cell
        // line, while it is still a one-line group other slots may join.
        let mut open: Option<(usize, usize, u8)> = None; // (heading idx, cells idx, next col)
        for (si, s) in view.slots.iter().enumerate() {
            let n_cells = s.channels.div_ceil(span);
            if n_cells == 0 {
                continue;
            }
            let joins = match open {
                Some((_, _, next)) => next + n_cells <= cols,
                None => false,
            };
            if !joins {
                let _ = g.lines.push(GridLine::Heading {
                    entries: [(0, 0); MAX_SLOTS],
                    n: 0,
                });
                let h = g.lines.len() - 1;
                let _ = g.lines.push(GridLine::Cells {
                    first: g.cells.len() as u8,
                    n: 0,
                    span,
                });
                open = Some((h, h + 1, 0));
            }
            let (h, mut c, mut col) = open.unwrap();
            if let GridLine::Heading { entries, n } = &mut g.lines[h] {
                entries[*n as usize] = (si as u8, col);
                *n += 1;
            }
            for k in 0..n_cells {
                if col >= cols {
                    // A big slot wraps onto its own further lines; no
                    // other slot joins a multi-line group.
                    let _ = g.lines.push(GridLine::Cells {
                        first: g.cells.len() as u8,
                        n: 0,
                        span,
                    });
                    c = g.lines.len() - 1;
                    col = 0;
                }
                let _ = g.cells.push(Cell {
                    slot: si as u8,
                    ch: s.first + k * span,
                    span,
                    col,
                    line: c as u8,
                });
                if let GridLine::Cells { n, .. } = &mut g.lines[c] {
                    *n += 1;
                }
                col += 1;
            }
            open = if g.lines.len() == h + 2 {
                Some((h, c, col))
            } else {
                None
            };
        }
        g
    }
    /// The cell whose first channel is `ch`, if any.
    pub fn cell_for(&self, ch: u8) -> Option<u8> {
        self.cells
            .iter()
            .position(|c| ch >= c.ch && ch < c.ch + c.span)
            .map(|i| i as u8)
    }
    /// Move the cursor one cell up or down: the nearest column on the
    /// previous or next cell line.
    fn vertical(&self, cursor: u8, down: bool) -> u8 {
        let Some(cur) = self.cells.get(cursor as usize) else {
            return cursor;
        };
        let mut best: Option<(u8, u8)> = None; // (index, column distance)
        for (i, c) in self.cells.iter().enumerate() {
            let ok = if down {
                c.line > cur.line
            } else {
                c.line < cur.line
            };
            if !ok {
                continue;
            }
            let line_dist = c.line.abs_diff(cur.line);
            let col_dist = c.col.abs_diff(cur.col);
            let key = line_dist as u16 * 64 + col_dist as u16;
            match best {
                Some((_, k)) if k as u16 <= key => {}
                _ => best = Some((i as u8, key as u8)),
            }
        }
        best.map(|(i, _)| i).unwrap_or(cursor)
    }
}

/// Grid line heights in pixels, for the renderer and the scroll logic.
pub const HEADING_PX: u8 = 20;
pub const LABEL_PX: u8 = 18;
pub const METER_STEREO_PX: u8 = 18;
pub const METER_MONO_PX: u8 = 9;
/// Vertical gap under a cell line.
pub const LINE_GAP_PX: u8 = 4;

pub fn line_height_px(line: &GridLine) -> u8 {
    match line {
        GridLine::Heading { .. } => HEADING_PX,
        GridLine::Cells { span: 2, .. } => LABEL_PX + METER_STEREO_PX + LINE_GAP_PX,
        GridLine::Cells { .. } => LABEL_PX + METER_MONO_PX + LINE_GAP_PX,
    }
}

impl UiState {
    /// Columns of picker cells the panel fits.
    pub fn grid_cols(&self) -> u8 {
        let px = self.panel_cols as u16 * GLYPH_PX as u16;
        ((px.saturating_sub(2)) / CELL_PITCH_PX).max(1) as u8
    }
    pub(crate) fn route_width(&self, mix: u8) -> Width {
        if self.rack.mixes.is_empty() {
            self.audio.width(mix).unwrap_or(Width::Stereo)
        } else {
            self.rack.mixes.get(mix as usize).copied().unwrap_or(Width::Stereo)
        }
    }
    /// Mixes the rack has enabled, one strip each: what its audio task runs
    /// ([`RackView::mixes`]), or the profile's layout before the first snapshot.
    pub fn rack_mix_count(&self) -> u8 {
        if self.rack.mixes.is_empty() {
            self.audio.n_mixes().min(MAX_MIXES as u8)
        } else {
            self.rack.mixes.len() as u8
        }
    }
    /// Mix `mix`'s name on the rack: the one its labels block carries (`Mix N` when it has
    /// none), or the profile's before the first snapshot.
    pub fn rack_label(&self, mix: u8, out: &mut String<16>) {
        if self.rack.mixes.is_empty() {
            return self.audio.label(mix, out);
        }
        let t = self.rack.labels.get(mix as usize).map_or("", osrf_link_mode::label::unpad);
        if t.is_empty() {
            let _ = write!(out, "Mix {}", mix + 1);
        } else {
            let _ = out.push_str(t);
        }
    }
    /// Mix strips the Idle screen shows at once: the panel's rows less the title, the footer,
    /// the mode line and (when a slot has a lock) the lock line.  Eight on the 320x240 rack panel
    /// (12 rows), so all of a carrier's mixes show at once there; three or four on the 240x135
    /// one, which pages.
    pub fn rack_strips_per_view(&self) -> u8 {
        let locks = self.rack.slots.iter().any(|s| s.lock.is_some()) as u8;
        self.panel_rows.saturating_sub(3 + locks).max(1)
    }
    /// The first strip of the Idle page shown: [`UiState::scroll_offset`] rounded to a page
    /// and kept within the mixes enabled now (fewer after a layout change pull it back).
    pub fn rack_first_strip(&self) -> u8 {
        let (n, per) = (self.rack_mix_count(), self.rack_strips_per_view());
        if n <= per {
            return 0;
        }
        let last = (n - 1) / per * per;
        (self.scroll_offset / per * per).min(last)
    }
    /// Idle, Up / Down: the previous / next page of strips.
    pub(crate) fn rack_page(&mut self, down: bool) {
        let (n, per, first) = (self.rack_mix_count(), self.rack_strips_per_view(), self.rack_first_strip());
        self.scroll_offset = if down {
            if first + per < n { first + per } else { first }
        } else {
            first.saturating_sub(per)
        };
    }
    /// The picker's layout for its current mix and step.
    pub fn route_layout(&self) -> GridLayout {
        let width = match self.route_sel.step {
            Step::Whole => self.route_width(self.route_sel.mix),
            _ => Width::Mono,
        };
        GridLayout::build(&self.rack, width, self.grid_cols())
    }
    /// Enter the picker for `mix`, cursor on its current source.
    pub(crate) fn open_route_select(&mut self, mix: u8) {
        self.route_sel = RouteSel {
            mix,
            ..RouteSel::default()
        };
        let (l, _) = self.rack.routes[(mix as usize).min(MAX_MIXES - 1)];
        let layout = self.route_layout();
        self.route_sel.cursor = layout.cell_for(l).unwrap_or(0);
        self.keep_cursor_visible(&layout);
    }
    fn keep_cursor_visible(&mut self, layout: &GridLayout) {
        let Some(cell) = layout.cells.get(self.route_sel.cursor as usize) else {
            return;
        };
        // The heading above the cursor's line should show too.
        let want_top = cell.line.saturating_sub(1);
        if self.route_sel.scroll > want_top {
            self.route_sel.scroll = want_top;
        }
        let avail = (self.panel_rows as u16 * 19).saturating_sub(2 * 19);
        loop {
            let mut y: u16 = 0;
            let mut fits = false;
            for (i, line) in layout
                .lines
                .iter()
                .enumerate()
                .skip(self.route_sel.scroll as usize)
            {
                y += line_height_px(line) as u16;
                if i as u8 == cell.line {
                    fits = y <= avail;
                    break;
                }
            }
            if fits || self.route_sel.scroll >= cell.line {
                break;
            }
            self.route_sel.scroll += 1;
        }
    }
    pub(crate) fn handle_route_select(&mut self, event: JoystickEvent) -> Option<Command> {
        let layout = self.route_layout();
        let n = layout.cells.len() as u8;
        if n == 0 {
            if matches!(event, JoystickEvent::Press(_) | JoystickEvent::LongPress(_)) {
                self.pop_nav();
            }
            return None;
        }
        let sel = self.route_sel;
        match event {
            JoystickEvent::Press(Direction::Left) => {
                self.route_sel.cursor = sel.cursor.saturating_sub(1);
            }
            JoystickEvent::Press(Direction::Right) => {
                self.route_sel.cursor = (sel.cursor + 1).min(n - 1);
            }
            JoystickEvent::Press(Direction::Up) => {
                self.route_sel.cursor = layout.vertical(sel.cursor, false);
            }
            JoystickEvent::Press(Direction::Down) => {
                self.route_sel.cursor = layout.vertical(sel.cursor, true);
            }
            JoystickEvent::Press(Direction::Center) => {
                let cell = layout.cells[sel.cursor as usize];
                let mix = sel.mix;
                let route = match sel.step {
                    Step::Whole => {
                        if cell.span == 2 {
                            (cell.ch, cell.ch + 1)
                        } else {
                            (cell.ch, cell.ch)
                        }
                    }
                    Step::Left => {
                        self.route_sel.pending_left = cell.ch;
                        self.route_sel.step = Step::Right;
                        let layout = self.route_layout();
                        self.route_sel.cursor = layout.cell_for(cell.ch).unwrap_or(0);
                        return None;
                    }
                    Step::Right => (sel.pending_left, cell.ch),
                };
                self.rack.routes[(mix as usize).min(MAX_MIXES - 1)] = route;
                self.pop_nav();
                return Some(Command::ApplyRoute {
                    mix,
                    left: route.0,
                    right: route.1,
                });
            }
            JoystickEvent::LongPress(Direction::Right)
                if self.route_width(sel.mix) == Width::Stereo =>
            {
                // Split a stereo route into separate left and right
                // picks (or go back to whole pairs).
                self.route_sel.step = match sel.step {
                    Step::Whole => Step::Left,
                    _ => Step::Whole,
                };
                let (l, _) = self.rack.routes[(sel.mix as usize).min(MAX_MIXES - 1)];
                let layout = self.route_layout();
                self.route_sel.cursor = layout.cell_for(l).unwrap_or(0);
                self.route_sel.scroll = 0;
            }
            JoystickEvent::LongPress(Direction::Left) => {
                self.pop_nav();
                return None;
            }
            _ => {}
        }
        let layout = self.route_layout();
        self.keep_cursor_visible(&layout);
        None
    }
}

/// The picker screen: one full-panel widget carrying the selection;
/// the renderer reads the cells and levels from the rack view.
pub fn build_route_select(state: &UiState, out: &mut WidgetList) {
    let sel = state.route_sel;
    let mut title: String<48> = String::new();
    let _ = write!(&mut title, "Mix {} <- ", sel.mix + 1);
    let mut words: String<48> = String::new();
    match sel.step {
        Step::Whole => state.rack.route_text(
            state.rack.routes[(sel.mix as usize).min(MAX_MIXES - 1)],
            &mut words,
        ),
        Step::Left => {
            let _ = words.push_str("left?");
        }
        Step::Right => {
            let _ = words.push_str("L ");
            state.rack.channel_text(sel.pending_left, &mut words);
            let _ = words.push_str(" / R?");
        }
    }
    for c in words.chars() {
        let _ = title.push(c);
    }
    let span = match (sel.step, state.route_width(sel.mix)) {
        (Step::Whole, Width::Stereo) => 2,
        _ => 1,
    };
    out.push(Widget::RouteGrid {
        title,
        step: sel.step,
        span,
        cols: state.grid_cols(),
        cursor: sel.cursor,
        scroll: sel.scroll,
    })
    .ok();
}

/// Rack Idle rows: mode line, one strip per mix, the slots' lock line.
pub fn build_idle_rack(state: &UiState, out: &mut WidgetList) {
    let a = &state.audio;
    let mut row1: String<24> = String::new();
    let us = a.latency_us;
    let _ = write!(
        &mut row1,
        "{} {}.{} ms",
        a.mode_name(),
        us / 1000,
        (us % 1000) / 100
    );
    let n = state.rack_mix_count();
    let per = state.rack_strips_per_view();
    let first = state.rack_first_strip();
    let shown = n.saturating_sub(first).min(per);
    if n > per {
        // paged: which strips these are
        let _ = write!(&mut row1, " {}-{}/{}", first + 1, first + shown, n);
    }
    out.push(Widget::Text { row: 1, text: row1 }).ok();
    for (k, m) in (first..first + shown).enumerate() {
        let mut label: String<16> = String::new();
        state.rack_label(m, &mut label);
        let route = state.rack.routes[m as usize];
        let mut source: String<48> = String::new();
        state.rack.route_text(route, &mut source);
        let stereo = state.route_width(m) == Width::Stereo;
        out.push(Widget::MixStrip {
            row: 2 + k as u8,
            label,
            source,
            left: state.rack.level(route.0),
            right: if stereo {
                Some(state.rack.level(route.1))
            } else {
                None
            },
        })
        .ok();
    }
    // Locks: one word per slot with a lock concept.
    let mut locks: String<24> = String::new();
    for s in state.rack.slots.iter() {
        if let Some(l) = s.lock {
            let _ = write!(&mut locks, "{} {} ", s.name, if l { "ok" } else { "--" });
        }
    }
    if !locks.is_empty() {
        out.push(Widget::Text {
            row: 2 + shown,
            text: locks,
        })
        .ok();
    }
}

/// Rows of the source menu on one screen: the panel's rows less the title and the footer.
fn source_rows(state: &UiState) -> u8 {
    state.panel_rows.saturating_sub(2).max(1)
}

/// The source menu: one row per enabled mix showing its current source, scrolling when the
/// panel is shorter than the list.
pub fn build_source_select(state: &UiState, out: &mut WidgetList) {
    out.push(Widget::Title(crate::s("Sources"))).ok();
    let n = state.rack_mix_count();
    let start = state.scroll_offset.min(n.saturating_sub(1));
    let end = (start + source_rows(state)).min(n);
    for m in start..end {
        let mut label: String<16> = String::new();
        state.rack_label(m, &mut label);
        let mut value: String<16> = String::new();
        let mut full: String<48> = String::new();
        state
            .rack
            .route_text(state.rack.routes[m as usize], &mut full);
        for c in full.chars().take(16) {
            let _ = value.push(c);
        }
        out.push(Widget::Selector {
            row: 1 + m - start,
            label,
            value,
            selected: state.cursor == m,
            active: false,
            editing: false,
        })
        .ok();
    }
    out.push(Widget::Footer(crate::s("Cen=pick  L=back"))).ok();
}

impl UiState {
    pub(crate) fn handle_source_select(&mut self, event: JoystickEvent) -> Option<Command> {
        let n = self.rack_mix_count().max(1);
        let rows = source_rows(self);
        match event {
            JoystickEvent::Press(Direction::Up) => {
                self.cursor = self.cursor.saturating_sub(1);
                self.scroll_offset = self.scroll_offset.min(self.cursor);
            }
            JoystickEvent::Press(Direction::Down) => {
                self.cursor = (self.cursor + 1).min(n - 1);
                if self.cursor >= self.scroll_offset + rows {
                    self.scroll_offset = self.cursor + 1 - rows;
                }
            }
            JoystickEvent::Press(Direction::Center) | JoystickEvent::Press(Direction::Right) => {
                let mix = self.cursor;
                self.enter_plain(ScreenId::RouteSelect);
                self.open_route_select(mix);
            }
            JoystickEvent::Press(Direction::Left) => self.pop_nav(),
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(name: &str, channels: u8, first: u8, lock: Option<bool>) -> SlotView {
        let mut n = String::new();
        let _ = n.push_str(name);
        SlotView {
            name: n,
            channels,
            first,
            lock,
        }
    }
    fn view(slots: &[SlotView]) -> RackView {
        let mut v = RackView::empty();
        for s in slots {
            let _ = v.slots.push(s.clone());
        }
        v
    }

    #[test]
    fn small_slots_share_a_line_big_ones_wrap() {
        // Analog + Ultranet, stereo, 4 columns: analog gets its own
        // group (the Ultranet does not fit beside it), Ultranet wraps
        // onto two cell lines.
        let v = view(&[
            slot("Analog 1", 2, 0, None),
            slot("Ultranet A", 16, 2, Some(true)),
        ]);
        let g = GridLayout::build(&v, Width::Stereo, 4);
        assert_eq!(g.cells.len(), 1 + 8);
        assert_eq!(g.lines.len(), 2 + 3, "{:?}", g.lines);
        assert!(matches!(g.lines[0], GridLine::Heading { n: 1, .. }));
        assert!(matches!(g.lines[1], GridLine::Cells { n: 1, span: 2, .. }));
        assert!(matches!(g.lines[2], GridLine::Heading { n: 1, .. }));
        assert!(matches!(g.lines[3], GridLine::Cells { n: 4, .. }));
        assert!(matches!(g.lines[4], GridLine::Cells { n: 4, .. }));
        assert_eq!(g.cells[3].ch, 6, "Ultranet 5/6 is flat channel 6");
        assert_eq!(g.cell_for(7), Some(3));
        // Four analog slots share one heading line.
        let v = view(&[
            slot("Analog 1", 2, 0, None),
            slot("Analog 2", 2, 2, None),
            slot("Analog 3", 2, 4, None),
            slot("Analog 4", 2, 6, None),
        ]);
        let g = GridLayout::build(&v, Width::Stereo, 4);
        assert_eq!(g.lines.len(), 2);
        assert!(matches!(g.lines[0], GridLine::Heading { n: 4, .. }));
        assert_eq!(
            g.cells.iter().map(|c| c.col).collect::<Vec<_, 8>>(),
            [0, 1, 2, 3]
        );
        // Mono on the same four: eight cells over two lines, all one group.
        let g = GridLayout::build(&v, Width::Mono, 4);
        assert_eq!(g.cells.len(), 8);
        assert_eq!(g.lines.len(), 2 + 2, "{:?}", g.lines);
    }

    #[test]
    fn vertical_moves_keep_the_column() {
        let v = view(&[slot("Ultranet A", 16, 0, Some(true))]);
        let g = GridLayout::build(&v, Width::Stereo, 4);
        assert_eq!(g.vertical(1, true), 5);
        assert_eq!(g.vertical(5, false), 1);
        assert_eq!(g.vertical(0, false), 0, "top stays");
        assert_eq!(g.vertical(7, true), 7, "bottom stays");
    }

    #[test]
    fn route_words() {
        let v = view(&[
            slot("Analog 1", 2, 0, None),
            slot("Ultranet A", 16, 2, Some(true)),
        ]);
        let mut t: String<48> = String::new();
        v.route_text((6, 7), &mut t);
        assert_eq!(t.as_str(), "Ultranet A 5/6");
        t.clear();
        v.route_text((7, 8), &mut t);
        assert_eq!(t.as_str(), "L Ultranet A ch 6 / R Ultranet A ch 7");
        t.clear();
        v.route_text((0, 1), &mut t);
        assert_eq!(t.as_str(), "Analog 1 1/2");
        t.clear();
        v.route_text((3, 3), &mut t);
        assert_eq!(t.as_str(), "Ultranet A ch 2");
        t.clear();
        v.route_text((0, 9), &mut t);
        assert_eq!(t.as_str(), "L Analog 1 ch 1 / R Ultranet A ch 8");
        t.clear();
        v.route_text((NO_INPUT, NO_INPUT), &mut t);
        assert_eq!(t.as_str(), "silence");
    }

    /// A rack state on a `rows`-row panel running `n` mixes (alternately stereo and mono).
    fn rack_with(n: usize, rows: u8, locks: bool) -> UiState {
        let mut state = UiState::with_role(crate::Role::Rack);
        state.panel_cols = 35;
        state.panel_rows = rows;
        state.rack = view(&[slot("Analog 1", 2, 0, None), slot("Ultranet A", 16, 2, locks.then_some(true))]);
        for m in 0..n {
            let w = if m % 2 == 0 { Width::Stereo } else { Width::Mono };
            state.rack.mixes.push(w).unwrap();
            state.rack.labels[m] = osrf_link_mode::label::pad(["Vox", "Gtr", "Keys L", "Keys R", "Drums", "Bass", "Click", ""][m]).unwrap();
            state.rack.routes[m] = (2 + m as u8, 2 + m as u8);
        }
        state
    }
    fn strips(state: &UiState) -> std::vec::Vec<(u8, std::string::String, bool)> {
        let mut out = WidgetList::new();
        build_idle_rack(state, &mut out);
        out.iter()
            .filter_map(|w| match w {
                Widget::MixStrip { row, label, right, .. } => Some((*row, label.as_str().into(), right.is_some())),
                _ => None,
            })
            .collect()
    }
    fn texts(state: &UiState) -> std::vec::Vec<(u8, std::string::String)> {
        let mut out = WidgetList::new();
        build_idle_rack(state, &mut out);
        out.iter()
            .filter_map(|w| match w {
                Widget::Text { row, text } => Some((*row, text.as_str().into())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn rack_idle_shows_one_strip_per_enabled_mix() {
        extern crate std;
        let names = ["Vox", "Gtr", "Keys L", "Keys R", "Drums", "Bass", "Click", "Mix 8"];
        // the 320x240 rack panel (12 rows): every enabled mix, 1 to 8, on one view, lock line
        // under them and above the footer (row 11)
        for n in 1..=MAX_MIXES {
            let state = rack_with(n, 12, true);
            assert_eq!(state.rack_strips_per_view(), 8);
            let got = strips(&state);
            assert_eq!(got.len(), n, "{n} mixes");
            for (m, (row, label, stereo)) in got.iter().enumerate() {
                assert_eq!((*row, label.as_str(), *stereo), (2 + m as u8, names[m], m % 2 == 0), "{n} mixes, strip {m}");
            }
            let t = texts(&state);
            assert_eq!(t.last().unwrap().0, 2 + n as u8, "lock line under the strips");
            assert!(t.iter().all(|(r, _)| *r <= 10), "above the footer: {t:?}");
            assert!(!t[0].1.contains('/'), "not paged: {:?}", t[0].1);
            let mut out = WidgetList::new();
            crate::build_screen(&mut state.clone(), &crate::Settings::default(), &crate::KeyStore::new(), &crate::LinkStatus::default(), &crate::AboutData { firmware_version: "", git_hash: "", session_id: 0, last_panic: None }, &mut out);
            assert!(out.iter().any(|w| matches!(w, Widget::Footer(f) if f.as_str() == "Center: menu")));
        }
        // without a lock line the panel still shows eight (a ninth row stays free)
        assert_eq!(rack_with(8, 12, false).rack_strips_per_view(), 9);
    }

    #[test]
    fn rack_idle_pages_on_a_short_panel_and_follows_the_layout() {
        extern crate std;
        let settings = crate::Settings::default();
        let keys = crate::KeyStore::new();
        // the 240x135 panel (7 rows) with a lock line: three strips a page
        for n in 1..=MAX_MIXES {
            let mut state = rack_with(n, 7, true);
            let per = state.rack_strips_per_view();
            assert_eq!(per, 3);
            let mut seen = std::vec::Vec::new();
            for _ in 0..4 {
                let page = strips(&state);
                assert!(!page.is_empty() && page.len() <= per as usize);
                assert!(page.iter().enumerate().all(|(k, s)| s.0 == 2 + k as u8));
                if n > per as usize {
                    assert!(texts(&state)[0].1.ends_with(&std::format!("/{n}")), "{:?}", texts(&state));
                }
                for s in page {
                    if !seen.contains(&s.1) {
                        seen.push(s.1);
                    }
                }
                state.handle_event(&mut settings.clone(), &keys, JoystickEvent::Press(Direction::Down));
            }
            assert_eq!(seen.len(), n, "every mix on some page: {seen:?}");
            // Up goes back to the first page
            for _ in 0..4 {
                state.handle_event(&mut settings.clone(), &keys, JoystickEvent::Press(Direction::Up));
            }
            assert_eq!(strips(&state)[0].1, "Vox");
            assert_eq!(state.screen, ScreenId::Idle);
        }
        // on the last page of eight, the rack drops to three mixes: back to the one page
        let mut state = rack_with(8, 7, true);
        for _ in 0..3 {
            state.handle_event(&mut settings.clone(), &keys, JoystickEvent::Press(Direction::Down));
        }
        assert_eq!(strips(&state).iter().map(|s| s.1.as_str()).collect::<std::vec::Vec<_>>(), ["Click", "Mix 8"]);
        state.rack.mixes.truncate(3);
        assert_eq!(strips(&state).len(), 3);
        assert_eq!(strips(&state)[0].1, "Vox");
        // and up to five: two pages
        let five = rack_with(5, 7, true);
        state.rack = five.rack.clone();
        assert_eq!(strips(&state).len(), 2, "kept on the last page (4-5)");
    }

    #[test]
    fn rack_names_come_from_the_rack_once_it_publishes() {
        let mut state = UiState::with_role(crate::Role::Rack);
        state.audio.layout = osrf_link_mode::layouts::id(&osrf_link_mode::DUAL_STEREO).unwrap();
        state.audio.labels[0] = *b"Boot    ";
        let mut l: String<16> = String::new();
        state.rack_label(0, &mut l);
        assert_eq!((l.as_str(), state.rack_mix_count()), ("Boot", 2), "the profile's before the first snapshot");
        state.rack.mixes.push(Width::Mono).unwrap();
        state.rack.labels[0] = *b"Vox     ";
        l.clear();
        state.rack_label(0, &mut l);
        assert_eq!((l.as_str(), state.rack_mix_count()), ("Vox", 1));
        state.rack.labels[0] = [b' '; LABEL_LEN];
        l.clear();
        state.rack_label(0, &mut l);
        assert_eq!(l.as_str(), "Mix 1", "no name");
    }

    #[test]
    fn sources_list_scrolls_through_eight_mixes() {
        extern crate std;
        let settings = crate::Settings::default();
        let keys = crate::KeyStore::new();
        let mut state = rack_with(8, 7, false);
        state.screen = ScreenId::SourceSelect;
        let rows = |state: &UiState| {
            let mut out = WidgetList::new();
            build_source_select(state, &mut out);
            out.iter()
                .filter_map(|w| match w {
                    Widget::Selector { row, label, selected, .. } => Some((*row, std::string::String::from(label.as_str()), *selected)),
                    _ => None,
                })
                .collect::<std::vec::Vec<_>>()
        };
        assert_eq!(rows(&state).len(), 5);
        for _ in 0..7 {
            state.handle_event(&mut settings.clone(), &keys, JoystickEvent::Press(Direction::Down));
        }
        let r = rows(&state);
        assert_eq!(r.len(), 5);
        assert_eq!(r.last().unwrap(), &(5, "Mix 8".into(), true));
        assert_eq!(state.cursor, 7);
        // on the rack panel all eight fit
        let mut big = rack_with(8, 12, false);
        big.screen = ScreenId::SourceSelect;
        assert_eq!(rows(&big).len(), 8);
    }

    #[test]
    fn picker_picks_pairs_and_splits() {
        let mut state = UiState::with_role(crate::Role::Rack);
        state.panel_cols = 35;
        state.panel_rows = 12;
        state.audio.layout = osrf_link_mode::layouts::id(&osrf_link_mode::DUAL_STEREO).unwrap();
        state.rack = view(&[
            slot("Analog 1", 2, 0, None),
            slot("Ultranet A", 16, 2, Some(true)),
        ]);
        state.rack.routes[1] = (0, 1);
        let settings = crate::Settings::default();
        let keys = crate::KeyStore::new();
        state.cursor = 1;
        state.screen = ScreenId::SourceSelect;
        assert!(state
            .handle_event(
                &mut settings.clone(),
                &keys,
                JoystickEvent::Press(Direction::Center)
            )
            .is_none());
        assert_eq!(state.screen, ScreenId::RouteSelect);
        assert_eq!(state.route_sel.mix, 1);
        assert_eq!(state.route_sel.cursor, 0, "cursor on the current source");
        // Down to the Ultranet line, right twice: 5/6.
        let mut s = settings;
        for ev in [
            JoystickEvent::Press(Direction::Down),
            JoystickEvent::Press(Direction::Right),
            JoystickEvent::Press(Direction::Right),
        ] {
            assert!(state.handle_event(&mut s, &keys, ev).is_none());
        }
        let cmd = state.handle_event(&mut s, &keys, JoystickEvent::Press(Direction::Center));
        assert_eq!(
            cmd,
            Some(Command::ApplyRoute {
                mix: 1,
                left: 6,
                right: 7
            })
        );
        assert_eq!(state.rack.routes[1], (6, 7));
        assert_eq!(state.screen, ScreenId::SourceSelect, "back to the list");
        // Split: L = Analog ch 1, R = Ultranet ch 8.
        state.handle_event(&mut s, &keys, JoystickEvent::Press(Direction::Center));
        state.handle_event(&mut s, &keys, JoystickEvent::LongPress(Direction::Right));
        assert_eq!(state.route_sel.step, Step::Left);
        let layout = state.route_layout();
        assert_eq!(layout.cells[0].span, 1);
        state.route_sel.cursor = 0;
        assert!(state
            .handle_event(&mut s, &keys, JoystickEvent::Press(Direction::Center))
            .is_none());
        assert_eq!(state.route_sel.step, Step::Right);
        state.route_sel.cursor = layout.cell_for(9).unwrap();
        let cmd = state.handle_event(&mut s, &keys, JoystickEvent::Press(Direction::Center));
        assert_eq!(
            cmd,
            Some(Command::ApplyRoute {
                mix: 1,
                left: 0,
                right: 9
            })
        );
    }
}
