// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared geometry for drawing and spatial navigation. Every active mix is visible.
use crate::rack::View;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub radio: usize,
}
pub fn radios(v: &View) -> usize {
    v.radios.len().max(1)
}
pub fn range(v: &View, r: usize) -> core::ops::Range<usize> {
    if let Some(r) = v.radios.get(r) {
        r.first as usize..(r.first + r.count) as usize
    } else {
        0..v.mixes.len()
    }
}
pub fn cell(v: &View, i: usize) -> Cell {
    let radio = v
        .radios
        .iter()
        .position(|r| i >= r.first as usize && i < (r.first + r.count) as usize)
        .unwrap_or(0);
    let range = range(v, radio);
    let n = range.len().max(1);
    let k = i.saturating_sub(range.start);
    // one column per radio, the mixes stacked top to bottom as on the web page (Jacob,
    // 2026-10-25); two only past 8 mixes (no radio list: up to 16), to keep the tiles readable
    let cols = if n <= 8 { 1 } else { 2 };
    let rows = n.div_ceil(cols);
    let gap = 4;
    let width = if radios(v) == 2 { 114 } else { 232 };
    let x = 4 + radio as i32 * 118;
    let col = k % cols;
    let row = k / cols;
    let row_cols = (n - row * cols).min(cols);
    let x0 = col * (width + gap) / row_cols;
    let x1 = ((col + 1) * (width + gap) / row_cols).saturating_sub(gap);
    let y0 = row * 170 / rows;
    let y1 = ((row + 1) * 170 / rows).saturating_sub(gap);
    Cell {
        x: x + x0 as i32,
        y: 50 + y0 as i32,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
        radio,
    }
}
pub fn edge(v: &View, radio: usize, bottom: bool, x: i32) -> usize {
    range(v, radio)
        .min_by_key(|&i| {
            let c = cell(v, i);
            (
                if bottom { -c.y } else { c.y },
                (c.x + c.w as i32 / 2 - x).abs(),
            )
        })
        .unwrap_or(0)
}
/// Up from the top row returns None: focus that radio's frequency header.
pub fn neighbor(v: &View, i: usize, key: u8) -> Option<usize> {
    let here = cell(v, i);
    let cx = here.x + here.w as i32 / 2;
    let cy = here.y + here.h as i32 / 2;
    let vertical = key <= 2;
    let candidate = (0..v.mixes.len())
        .filter(|&j| j != i)
        .filter_map(|j| {
            let c = cell(v, j);
            let x = c.x + c.w as i32 / 2;
            let y = c.y + c.h as i32 / 2;
            let valid = match key {
                1 => c.radio == here.radio && c.y < here.y,
                2 => c.radio == here.radio && c.y > here.y,
                3 => x < cx,
                4 => x > cx,
                _ => false,
            };
            valid.then_some((j, (y - cy).abs() * 512 + (x - cx).abs()))
        })
        .min_by_key(|(_, score)| *score)
        .map(|(j, _)| j);
    if candidate.is_some() || vertical {
        candidate
    } else {
        // Wrap across the visual row; never send horizontal navigation to a header.
        (0..v.mixes.len()).min_by_key(|&j| {
            let c = cell(v, j);
            (
                (c.y + c.h as i32 / 2 - cy).abs(),
                if key == 3 { -c.x } else { c.x },
            )
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::rack::{Radio, Width};
    #[test]
    fn all_counts_fill_grid_without_overlap_or_paging() {
        for count in 1..=16 {
            let mut v = View::empty();
            for _ in 0..count {
                v.mixes.push(Width::Stereo).unwrap();
            }
            for i in 0..count {
                let c = cell(&v, i);
                assert!(
                    c.x >= 4 && c.x + c.w as i32 <= 236 && c.y >= 50 && c.y + c.h as i32 <= 216
                );
                for j in 0..i {
                    let d = cell(&v, j);
                    assert!(
                        c.x + c.w as i32 <= d.x
                            || d.x + d.w as i32 <= c.x
                            || c.y + c.h as i32 <= d.y
                            || d.y + d.h as i32 <= c.y
                    );
                }
            }
            assert_eq!(
                (0..count)
                    .map(|i| {
                        let c = cell(&v, i);
                        c.y + c.h as i32
                    })
                    .max(),
                Some(216)
            );
        }
    }
    #[test]
    fn three_spans_bottom_and_two_radios_keep_own_columns() {
        let mut v = View::empty();
        for _ in 0..3 {
            v.mixes.push(Width::Stereo).unwrap();
        }
        // one radio: one column, top to bottom
        for i in 0..3 {
            assert_eq!((cell(&v, i).x, cell(&v, i).w), (4, 232));
        }
        assert!(cell(&v, 0).y < cell(&v, 1).y && cell(&v, 1).y < cell(&v, 2).y);
        assert_eq!(neighbor(&v, 0, 1), None);
        assert_eq!(neighbor(&v, 0, 2), Some(1));
        assert_eq!(neighbor(&v, 1, 2), Some(2));
        for _ in 3..16 {
            v.mixes.push(Width::Mono).unwrap();
        }
        v.radios.push(Radio::new(0, 8, 471552)).unwrap();
        v.radios.push(Radio::new(8, 8, 486912)).unwrap();
        for i in 0..16 {
            assert_eq!(cell(&v, i).radio, i / 8);
        }
        assert_eq!(neighbor(&v, 0, 4), Some(8));
        assert_eq!(neighbor(&v, 8, 3), Some(0));
        assert_eq!(neighbor(&v, 8, 1), None);
    }
}
