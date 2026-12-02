// SPDX-License-Identifier: AGPL-3.0-or-later
//! Review artifacts built from actual renderer PNGs; no hardware access.
use embedded_graphics::{
    mono_font::{
        ascii::{FONT_8X13, FONT_9X18},
        MonoTextStyle,
    },
    pixelcolor::Rgb888,
    prelude::*,
    text::{Baseline, Text},
};
use std::{
    fs::File,
    io::{BufReader, BufWriter},
    path::Path,
};
pub(crate) type Scene = (&'static str, &'static str, &'static str);
const LAYOUTS: &[Scene] = &[
    ("mixes_1", "One mix", "Full available area"),
    ("mixes_2", "Two mixes", "Side by side"),
    ("mixes_3", "Three mixes", "Two above one wide tile"),
    ("mixes_4", "Four mixes", "Two by two"),
    ("mixes_5", "Five mixes", "Last row fills the width"),
    ("mixes_8", "Eight mixes", "All mixes visible"),
    ("mixes_16", "Sixteen mixes", "Compact overview; no paging"),
    (
        "two_radios_2_2",
        "Two radios: 2 + 2",
        "One column per radio",
    ),
    (
        "two_radios_3_2",
        "Two radios: 3 + 2",
        "Each column fills its height",
    ),
    (
        "two_radios_8_8",
        "Two radios: 8 + 8",
        "Sixteen visible mixes",
    ),
    (
        "radio_header_2_2",
        "Frequency header selected",
        "Up from the top mix",
    ),
    (
        "optional_show_lock",
        "Optional show lock",
        "Disabled in the normal app",
    ),
];
const EDITING: &[Scene] = &[
    (
        "mix_settings",
        "Mix settings",
        "Name, input, level, mute, format",
    ),
    (
        "source_pairs",
        "Select an input pair",
        "Sources grouped by input module",
    ),
    (
        "split_left",
        "Split stereo: left input",
        "Choose left and right separately",
    ),
    (
        "split_right",
        "Split stereo: right input",
        "Independent source selection",
    ),
    (
        "mono_settings",
        "Mono mix settings",
        "The same editor for mono mixes",
    ),
    (
        "mono_sources",
        "Mono input picker",
        "Single-channel choices",
    ),
    (
        "mix_settings_pending",
        "Edits pending",
        "Changed values turn red",
    ),
    (
        "mix_settings_waiting",
        "Apply in progress",
        "Waiting for observed readback",
    ),
    (
        "mix_settings_applied",
        "Applied",
        "Observed settings match the draft",
    ),
    (
        "mix_settings_unverified",
        "Apply not verified",
        "Draft retained for review",
    ),
    (
        "mix_name",
        "Mix name editor",
        "Eight-character on-screen keyboard",
    ),
    (
        "mix_name_pending",
        "Name edited",
        "Red characters have changed",
    ),
    (
        "mix_name_applying",
        "Name Apply in progress",
        "Queued is not yet applied",
    ),
    ("mix_name_applied", "Name applied", "Confirmed by the rack"),
    (
        "source_controls_offline",
        "Input controls offline",
        "Audio and control status differ",
    ),
    (
        "waiting_for_rack",
        "Rack unavailable",
        "Reconnects automatically",
    ),
];
const RADIOS: &[Scene] = &[
    (
        "radio_header_2_2",
        "Radio 1 header selected",
        "Frequency and explicit Group / Ch",
    ),
    (
        "radio_observed_2_2",
        "Radio 2 settings",
        "Current observed frequency",
    ),
    (
        "radio_settings_2_2",
        "New frequency staged",
        "Manual frequency clears draft Group / Ch",
    ),
    (
        "radio_applying_2_2",
        "Frequency Apply in progress",
        "Host validates; readback follows",
    ),
    (
        "radio_applied_2_2",
        "Frequency applied",
        "Observed frequency matches",
    ),
    (
        "radio_header_3_2",
        "Uneven mix counts",
        "Headers remain aligned",
    ),
];
struct Canvas {
    w: u32,
    h: u32,
    bytes: Vec<u8>,
}
impl OriginDimensions for Canvas {
    fn size(&self) -> Size {
        Size::new(self.w, self.h)
    }
}
impl DrawTarget for Canvas {
    type Color = Rgb888;
    type Error = core::convert::Infallible;
    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb888>>>(
        &mut self,
        pixels: I,
    ) -> Result<(), Self::Error> {
        for Pixel(p, c) in pixels {
            if p.x >= 0 && p.y >= 0 && p.x < self.w as i32 && p.y < self.h as i32 {
                let at = (p.y as usize * self.w as usize + p.x as usize) * 3;
                self.bytes[at..at + 3].copy_from_slice(&[c.r(), c.g(), c.b()]);
            }
        }
        Ok(())
    }
}
fn text(c: &mut Canvas, t: &str, x: i32, y: i32, title: bool) {
    let font = if title { &FONT_9X18 } else { &FONT_8X13 };
    Text::with_baseline(
        t,
        Point::new(x, y),
        MonoTextStyle::new(font, Rgb888::WHITE),
        Baseline::Top,
    )
    .draw(c)
    .unwrap();
}
fn sheet(out: &Path, name: &str, title: &str, scenes: &[Scene]) {
    let cols = 3;
    let margin = 16;
    let cell_w = 496;
    let cell_h = 540;
    let w = margin + cols * cell_w;
    let h = 64 + scenes.len().div_ceil(cols) * cell_h;
    let mut c = Canvas {
        w: w as u32,
        h: h as u32,
        bytes: vec![24; w * h * 3],
    };
    text(&mut c, title, 16, 12, true);
    text(
        &mut c,
        "Panel renderer / sample data / 240 x 240 at 2x",
        16,
        38,
        false,
    );
    for (i, (file, title, description)) in scenes.iter().enumerate() {
        let x = margin + (i % cols) * cell_w;
        let y = 64 + (i / cols) * cell_h;
        text(&mut c, title, x as i32, y as i32, true);
        text(&mut c, description, x as i32, y as i32 + 23, false);
        let mut reader = png::Decoder::new(BufReader::new(
            File::open(out.join(format!("{file}.png"))).unwrap(),
        ))
        .read_info()
        .unwrap();
        let mut bytes = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut bytes).unwrap();
        assert_eq!(
            (info.width, info.height, info.color_type),
            (240, 240, png::ColorType::Rgb)
        );
        for py in 0..480 {
            for px in 0..480 {
                let src = ((py / 2) * 240 + px / 2) * 3;
                let dst = ((y + 48 + py) * w + x + px) * 3;
                c.bytes[dst..dst + 3].copy_from_slice(&bytes[src..src + 3]);
            }
        }
    }
    let mut png = png::Encoder::new(
        BufWriter::new(File::create(out.join(name)).unwrap()),
        c.w,
        c.h,
    );
    png.set_color(png::ColorType::Rgb);
    png.set_depth(png::BitDepth::Eight);
    png.write_header()
        .unwrap()
        .write_image_data(&c.bytes)
        .unwrap();
}
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
pub fn write(out: &Path) {
    let groups = [
        ("Mix layouts", "layouts.png", LAYOUTS),
        ("Editing and status", "editing.png", EDITING),
        ("Radio settings", "radios.png", RADIOS),
    ];
    write_catalog(
        out,
        "Rack panel — current UI",
        "Rendered from the same UI code as the Pico, using sample data.",
        &groups,
    );
}
pub(crate) fn write_catalog(
    out: &Path,
    title: &str,
    description: &str,
    groups: &[(&str, &str, &[Scene])],
) {
    let mut html=format!("<!doctype html><html lang='en'><meta charset='utf-8'><meta name='viewport' content='width=device-width'><title>{}</title><style>body{{margin:24px;background:#15181c;color:#edf1f5;font:16px system-ui}}h1{{font-size:26px}}p{{color:#aeb9c4;max-width:960px;line-height:1.5}}nav a{{margin-right:20px}}a{{color:#b9d8ff}}section{{margin-top:40px}}.grid{{display:grid;grid-template-columns:repeat(auto-fit,minmax(270px,1fr));gap:28px;max-width:1536px}}figure{{margin:0}}img{{display:block;width:min(100%,480px);height:auto;image-rendering:pixelated;border:1px solid #3c444e}}figcaption{{max-width:480px;margin-bottom:10px}}small{{display:block;color:#aeb9c4;margin-top:4px}}</style><h1>{}</h1><p>{} Click a screen for its original 240 × 240 image.</p><nav>",escape(title),escape(title),escape(description));
    for (title, file, _) in groups {
        html.push_str(&format!("<a href='{}'>{}</a>", escape(file), escape(title)));
    }
    html.push_str("</nav>");
    for (title, file, scenes) in groups {
        sheet(out, file, title, scenes);
        html.push_str(&format!("<section><h2>{title}</h2><div class='grid'>"));
        for (png, title, description) in *scenes {
            html.push_str(&format!("<figure><figcaption><strong>{}</strong><small>{}</small></figcaption><a href='{png}.png'><img src='{png}.png' alt='{}' loading='lazy'></a></figure>",escape(title),escape(description),escape(title)));
        }
        html.push_str("</div></section>");
    }
    html.push_str("</html>");
    std::fs::write(out.join("index.html"), html).unwrap();
    println!("Gallery: {}", out.join("index.html").display());
}
