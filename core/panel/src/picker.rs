//! Panel-local source grid, following the demo's module groups and paired/split inputs.
use crate::rack::{View, Width, NO_INPUT};
use heapless::Vec;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Pair,
    Left,
    Right,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Picker {
    pub step: Step,
    pub cursor: usize,
    pub scroll: u8,
    left: u8,
    pub summed: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: u8,
    pub other: u8,
    pub slot: usize,
    pub row: u8,
    pub col: u8,
}
pub struct Layout {
    pub cells: Vec<Cell, 32>,
    pub headings: Vec<(usize, u8), 8>,
}
pub enum Action {
    Stay,
    Back,
    Pick((u8, u8)),
}
impl Layout {
    pub fn new(view: &View, paired: bool) -> Self {
        let mut out = Self {
            cells: Vec::new(),
            headings: Vec::new(),
        };
        let mut row = 0;
        for (slot, s) in view.slots.iter().enumerate() {
            let _ = out.headings.push((slot, row));
            row += 1;
            let span = if paired { 2 } else { 1 };
            let count = s.channels.div_ceil(span);
            for k in 0..count {
                let ch = s.first + k * span;
                let _ = out.cells.push(Cell {
                    ch,
                    other: (ch + span - 1).min(s.first + s.channels - 1),
                    slot,
                    row: row + k / 4,
                    col: k % 4,
                });
            }
            row += count.div_ceil(4);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rack::Slot;
    #[test]
    fn top_and_bottom_wrap_without_selecting_an_input() {
        let mut v = View::empty();
        v.slots
            .push(Slot {
                name: "Analog".try_into().unwrap(),
                first: 0,
                channels: 2,
                lock: None,
            })
            .unwrap();
        for width in [Width::Mono, Width::Stereo] {
            let mut p = Picker::new(&v, width, (0, 1));
            assert!(matches!(p.input(1, &v, width), Action::Stay));
            assert_eq!(
                p.cursor,
                p.layout(&v, width).cells.len()
            );
            assert!(matches!(p.input(2, &v, width), Action::Stay));
            assert_eq!(p.cursor, 0);
            assert_eq!(p.scroll, 0);
            assert_eq!(v.routes[0], (NO_INPUT, NO_INPUT));
        }
    }
    #[test]
    fn mono_starts_single_and_sum_toggle_selects_an_adjacent_pair() {
        let mut v = View::empty();
        v.slots.push(crate::rack::Slot { name: "Analog".try_into().unwrap(), first: 0, channels: 2, lock: None }).unwrap();
        let mut p = Picker::new(&v, Width::Mono, (0, 1));
        assert!(!p.summed);
        assert_eq!(p.layout(&v, Width::Mono).cells.len(), 2);
        assert!(matches!(p.input(5, &v, Width::Mono), Action::Pick((0, 0))));
        p.cursor = 3; // Off, then Sum
        assert!(matches!(p.input(5, &v, Width::Mono), Action::Stay));
        assert!(p.summed);
        assert_eq!(p.layout(&v, Width::Mono).cells.len(), 1);
        assert!(matches!(p.input(5, &v, Width::Mono), Action::Pick((0, 1))));
        p.cursor = 2; // Off, then Single
        p.input(5, &v, Width::Mono);
        assert!(!p.summed);
        assert_eq!(v.routes[0], (NO_INPUT, NO_INPUT));
    }
    #[test]
    fn paired_split_scroll_and_cancel_are_local() {
        let mut v = View::empty();
        for (name, first, channels) in [("Analog", 0, 3), ("AES50", 3, 29)] {
            v.slots
                .push(Slot {
                    name: name.try_into().unwrap(),
                    first,
                    channels,
                    lock: None,
                })
                .unwrap();
        }
        let l = Layout::new(&v, true);
        assert_eq!((l.cells[1].ch, l.cells[1].other), (2, 2));
        assert_eq!((l.cells[2].ch, l.cells[2].other), (3, 4)); // never pair across modules
        let mut p = Picker::new(&v, Width::Stereo, (0, 1));
        for _ in 0..32 {
            if p.cursor == l.cells.len() {
                break;
            }
            assert!(matches!(p.input(2, &v, Width::Stereo), Action::Stay));
        }
        assert_eq!(p.cursor, l.cells.len());
        assert!(p.scroll > 0);
        p.input(4, &v, Width::Stereo);
        p.input(5, &v, Width::Stereo);
        assert_eq!(p.step, Step::Left);
        p.input(4, &v, Width::Stereo);
        assert!(matches!(p.input(5, &v, Width::Stereo), Action::Stay));
        assert_eq!(p.step, Step::Right);
        p.input(4, &v, Width::Stereo);
        assert!(matches!(
            p.input(5, &v, Width::Stereo),
            Action::Pick((1, 2))
        ));
        assert!(matches!(p.input(7, &v, Width::Stereo), Action::Back));
        assert_eq!(v.routes[0], (NO_INPUT, NO_INPUT));
    }
}
impl Picker {
    pub fn new(view: &View, width: Width, draft: (u8, u8)) -> Self {
        let layout = Layout::new(view, width == Width::Stereo);
        let cursor = layout
            .cells
            .iter()
            .position(|c| (c.ch, c.other) == draft)
            .or_else(|| layout.cells.iter().position(|c| c.ch == draft.0))
            .unwrap_or(layout.cells.len());
        let mut p = Self {
            step: Step::Pair,
            cursor,
            scroll: 0,
            left: NO_INPUT,
            summed: false,
        };
        p.reveal(&layout);
        p
    }
    pub fn paired(&self, width: Width) -> bool {
        self.step == Step::Pair && (width == Width::Stereo || self.summed)
    }
    pub fn layout(&self, view: &View, width: Width) -> Layout {
        Layout::new(view, self.paired(width))
    }
    fn reveal(&mut self, l: &Layout) {
        if let Some(c) = l.cells.get(self.cursor) {
            if c.row < self.scroll {
                self.scroll = c.row.saturating_sub(1);
            }
            if c.row >= self.scroll + 5 {
                self.scroll = c.row - 4;
            }
        }
    }
    fn pick(&mut self, value: (u8, u8)) -> Action {
        match self.step {
            Step::Pair => Action::Pick(value),
            Step::Left => {
                self.left = value.0;
                self.step = Step::Right;
                Action::Stay
            }
            Step::Right => Action::Pick((self.left, value.0)),
        }
    }
    pub fn input(&mut self, key: u8, view: &View, width: Width) -> Action {
        let l = self.layout(view, width);
        let n = l.cells.len();
        let last = n + 2; // Off, Split/Pairs or Sum/Single, Back.
        self.cursor = self.cursor.min(last);
        if key == 7 {
            return Action::Back;
        }
        if key == 5 {
            if let Some(c) = l.cells.get(self.cursor) {
                return self.pick((c.ch, c.other));
            }
            if self.cursor == n {
                return self.pick((NO_INPUT, NO_INPUT));
            }
            if self.cursor == n + 1 {
                if width == Width::Mono {
                    self.summed = !self.summed;
                } else {
                    self.step = if self.step == Step::Pair { Step::Left } else { Step::Pair };
                }
                self.cursor = 0;
                self.scroll = 0;
                return Action::Stay;
            }
            return Action::Back;
        }
        if self.cursor >= n {
            match key {
                3 => {
                    self.cursor = if self.cursor == n {
                        last
                    } else {
                        self.cursor - 1
                    }
                }
                4 => {
                    self.cursor = if self.cursor == last {
                        n
                    } else {
                        self.cursor + 1
                    }
                }
                1 if n > 0 => {
                    let col = [0, 1, 3][self.cursor - n];
                    let row = l.cells[n - 1].row;
                    self.cursor = l
                        .cells
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| c.row == row)
                        .min_by_key(|(_, c)| c.col.abs_diff(col))
                        .unwrap()
                        .0;
                }
                2 if n > 0 => {
                    let col = [0, 1, 3][self.cursor - n];
                    let row = l.cells[0].row;
                    self.cursor = l
                        .cells
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| c.row == row)
                        .min_by_key(|(_, c)| c.col.abs_diff(col))
                        .unwrap()
                        .0;
                }
                _ => {}
            }
        } else {
            let c = l.cells[self.cursor];
            match key {
                3 if self.cursor > 0 && l.cells[self.cursor - 1].row == c.row => self.cursor -= 1,
                4 if self.cursor + 1 < n && l.cells[self.cursor + 1].row == c.row => {
                    self.cursor += 1
                }
                1 | 2 => {
                    let next = l
                        .cells
                        .iter()
                        .enumerate()
                        .filter(|(_, v)| {
                            if key == 1 {
                                v.row < c.row
                            } else {
                                v.row > c.row
                            }
                        })
                        .min_by_key(|(_, v)| (v.row.abs_diff(c.row), v.col.abs_diff(c.col)))
                        .map(|(i, _)| i);
                    if let Some(next) = next {
                        self.cursor = next;
                    } else {
                        self.cursor = n + (c.col as usize + 1) / 2;
                    }
                }
                _ => {}
            }
        }
        self.reveal(&l);
        Action::Stay
    }
}
