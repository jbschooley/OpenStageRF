// SPDX-License-Identifier: AGPL-3.0-or-later
//! Proportional, antialiased ASCII subset of Inter (OFL). Coordinates use top-left.
//! Coverage is blended against a caller-supplied flat background; this permits
//! selected/inverted text without framebuffer reads or heap allocation.
use embedded_graphics::{pixelcolor::Rgb565, prelude::*};
use heapless::String;

#[derive(Clone, Copy)]
pub struct Font {
    pub height: u32,
    cell_width: usize,
    stride: usize,
    data: &'static [u8],
    advances: &'static [u8; 95],
}
pub const SMALL: Font = Font {
    height: 13,
    cell_width: 14,
    stride: 91,
    data: include_bytes!("../font_data/sans10.bin"),
    advances: include_bytes!("../font_data/sans10.adv"),
};
pub const BODY: Font = Font {
    height: 18,
    cell_width: 18,
    stride: 162,
    data: include_bytes!("../font_data/sans14.bin"),
    advances: include_bytes!("../font_data/sans14.adv"),
};
pub const TITLE: Font = Font {
    height: 20,
    cell_width: 20,
    stride: 200,
    data: include_bytes!("../font_data/sans16.bin"),
    advances: include_bytes!("../font_data/sans16.adv"),
};
pub const LARGE: Font = Font {
    height: 25,
    cell_width: 24,
    stride: 300,
    data: include_bytes!("../font_data/sans20.bin"),
    advances: include_bytes!("../font_data/sans20.adv"),
};
fn glyph(c: char) -> usize {
    if (' '..='~').contains(&c) {
        c as usize - 32
    } else {
        b'?' as usize - 32
    }
}
impl Font {
    pub fn width(self, text: &str) -> u32 {
        text.chars().map(|c| self.advances[glyph(c)] as u32).sum()
    }
    /// Width-aware clipping; the return value never exceeds the requested width.
    pub fn fit(self, text: &str, width: u32) -> String<96> {
        let mut out = String::new();
        let mut used = 0;
        let ellipsis = self.width("...");
        let clipped = self.width(text) > width || text.len() > 96;
        let limit = if clipped {
            width.saturating_sub(ellipsis)
        } else {
            width
        };
        for c in text.chars() {
            let n = self.advances[glyph(c)] as u32;
            if used + n > limit || out.len() >= 93 {
                break;
            }
            let _ = out.push(if c.is_ascii() && !c.is_control() {
                c
            } else {
                '?'
            });
            used += n;
        }
        if clipped && ellipsis <= width {
            let _ = out.push_str("...");
        }
        out
    }
    pub fn draw<D: DrawTarget<Color = Rgb565>>(
        self,
        d: &mut D,
        text: &str,
        mut at: Point,
        fg: Rgb565,
        bg: Rgb565,
    ) -> Result<(), D::Error> {
        for c in text.chars() {
            let g = glyph(c);
            let data = &self.data[g * self.stride..(g + 1) * self.stride];
            // Keep the raster within the advance cell. No negative bearings occur
            // in this generated ASCII atlas; clipping also prevents glyph overlap.
            let w = self.advances[g] as usize;
            d.draw_iter((0..self.height as usize).flat_map(|y| {
                (0..w).filter_map(move |x| {
                    let n = y * self.cell_width + x;
                    let coverage = if n % 2 == 0 {
                        data[n / 2] >> 4
                    } else {
                        data[n / 2] & 15
                    };
                    (coverage != 0).then(|| {
                        Pixel(at + Point::new(x as i32, y as i32), blend(fg, bg, coverage))
                    })
                })
            }))?;
            at.x += w as i32;
        }
        Ok(())
    }
}
fn blend(fg: Rgb565, bg: Rgb565, a: u8) -> Rgb565 {
    let channel =
        |f: u8, b: u8| ((f as u16 * a as u16 + b as u16 * (15 - a) as u16 + 7) / 15) as u8;
    Rgb565::new(
        channel(fg.r(), bg.r()),
        channel(fg.g(), bg.g()),
        channel(fg.b(), bg.b()),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proportional_measurement_and_clipping() {
        assert!(BODY.width("WWW") > BODY.width("iii"));
        for f in [SMALL, BODY, TITLE, LARGE] {
            for w in 0..240 {
                assert!(f.width(&f.fit("WWWWW / input 16", w)) <= w);
            }
            assert_eq!(f.fit("Bass", 120).as_str(), "Bass");
        }
    }
}
