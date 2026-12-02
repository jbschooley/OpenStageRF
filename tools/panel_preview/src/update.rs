// SPDX-License-Identifier: AGPL-3.0-or-later
//! The firmware-update screens and the boot screen, rendered through the live controller (the
//! Pico's code path) from sample rack reports.  Never opens hardware.
//!
//!     cargo run --offline --target aarch64-apple-darwin -p osrf-panel-preview --bin panel-update-preview -- docs/ui/previews/update
use embedded_graphics::{pixelcolor::Rgb565, prelude::*};
use osrf_driver_display_st7789::FramebufferN;
use osrf_panel::{
    design::live,
    rack,
    system::{self, component, place, stage, step, Progress, Status, Update, UpdateKind},
};
use std::{
    fs::File,
    io::BufWriter,
    path::{Path, PathBuf},
};
#[allow(dead_code)]
mod gallery;
type Fb = FramebufferN<57600>;

struct Checked<'a>(&'a mut Fb);
impl OriginDimensions for Checked<'_> {
    fn size(&self) -> Size {
        Size::new(240, 240)
    }
}
impl DrawTarget for Checked<'_> {
    type Color = Rgb565;
    type Error = core::convert::Infallible;
    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb565>>>(&mut self, pixels: I) -> Result<(), Self::Error> {
        self.0.draw_iter(pixels.into_iter().inspect(|Pixel(p, _)| {
            assert!((0..240).contains(&p.x) && (0..240).contains(&p.y), "pixel outside screen: {p:?}");
        }))
    }
}

fn write_png(out: &Path, name: &str, fb: &Fb) {
    let mut png = png::Encoder::new(BufWriter::new(File::create(out.join(format!("{name}.png"))).unwrap()), 240, 240);
    png.set_color(png::ColorType::Rgb);
    png.set_depth(png::BitDepth::Eight);
    let bytes: Vec<u8> = fb
        .pixels()
        .iter()
        .flat_map(|&p| {
            let (r, g, b) = (((p >> 11) & 31) as u8, ((p >> 5) & 63) as u8, (p & 31) as u8);
            [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]
        })
        .collect();
    png.write_header().unwrap().write_image_data(&bytes).unwrap();
}

fn controller() -> live::Controller {
    let mut v = rack::View::empty();
    v.master_supported = true;
    v.name_supported = true;
    v.slots.push(rack::Slot { name: "Analog 1".try_into().unwrap(), first: 0, channels: 2, lock: Some(true) }).unwrap();
    for i in 0..2 {
        v.mixes.push(rack::Width::Stereo).unwrap();
        v.routes[i] = (0, 1);
        v.mix_ids[i] = i as u8 + 1;
    }
    v.labels[0] = *b"Mix A   ";
    v.labels[1] = *b"Mix B   ";
    v.radios.push(rack::Radio::new(0, 2, 471552)).unwrap();
    let mut c = live::Controller::new();
    c.observe(v);
    c
}

fn status() -> Status {
    let mut s = Status::empty();
    s.name = system::text("OSRF Rack");
    s.firmware = system::text("0.1.0");
    s.stored = Some(system::Net::DHCP);
    s
}

fn render(out: &Path, name: &str, c: &live::Controller, fresh: bool) {
    let mut fb = Fb::with_size(240, 240);
    live::paint(&c.graphics(fresh, 471552, 1), live::Update::Full, &mut Checked(&mut fb)).unwrap();
    write_png(out, name, &fb);
}

fn progress(component: u8, stage: u8, step: u8, done: u32, total: u32, reason: u8) -> Progress {
    let installing = !matches!(stage, system::stage::UPLOADING | system::stage::CHECKING);
    let (index, count) = place(component, installing, step);
    Progress { component, stage, step, reason, index, count, done, total }
}

fn main() {
    let out = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "docs/ui/previews/update".into()));
    std::fs::create_dir_all(&out).unwrap();
    // the boot screen: no rack yet
    render(&out, "boot", &live::Controller::new(), false);
    // the prompt (schema 8) between the upload and the install
    let mut c = controller();
    let mut st = status();
    c.observe_system(Some(st.clone()));
    st.update = Some(Update { id: 3, kind: UpdateKind::Rack, installing: false, left_s: 287 });
    c.observe_system(Some(st.clone()));
    render(&out, "prompt_1", &c, true);
    let _ = c.input(4, true);
    let _ = c.input(5, true);
    render(&out, "prompt_2", &c, true);
    let scenes: &[(&str, u8, u8, u8, u32, u32, u8)] = &[
        ("main_receiving", component::MAIN, stage::UPLOADING, step::RECEIVE, 196_608, 453_445, 0),
        ("main_checking", component::MAIN, stage::CHECKING, step::CHECK, 700_000, 906_890, 0),
        ("main_stopping", component::MAIN, stage::INSTALLING, step::STOP_AUDIO, 0, 0, 0),
        ("main_check_again", component::MAIN, stage::INSTALLING, step::CHECK, 0, 0, 0),
        ("main_erasing", component::MAIN, stage::INSTALLING, step::ERASE, 0, 0, 0),
        ("main_writing", component::MAIN, stage::INSTALLING, step::WRITE, 311_296, 696_816, 0),
        ("main_verifying", component::MAIN, stage::INSTALLING, step::VERIFY, 589_824, 696_816, 0),
        ("main_done", component::MAIN, stage::DONE, step::RESTART, 696_816, 696_816, 0),
        ("main_failed", component::MAIN, stage::FAILED, step::WRITE, 0, 0, 0x2a),
        ("ui_receiving", component::UI, stage::UPLOADING, step::RECEIVE, 98_304, 238_580, 0),
        ("ui_sending", component::UI, stage::INSTALLING, step::SEND, 0, 0, 0),
        ("ui_failed", component::UI, stage::FAILED, step::SEND, 0, 0, 5),
        ("radio_reserved", component::RADIO, stage::INSTALLING, 40, 0, 0, 0),
        ("io_reserved", component::IO, stage::INSTALLING, 41, 0, 0, 0),
    ];
    for &(name, comp, stg, stp, done, total, reason) in scenes {
        let mut c = controller();
        let mut st = status();
        st.progress = Some(progress(comp, stg, stp, done, total, reason));
        c.observe_system(Some(st));
        render(&out, name, &c, true);
    }
    gallery::write_catalog(
        &out,
        "Rack panel — firmware update and boot screens",
        "Rendered through the live controller from sample rack reports (configuration schema 9), 240 × 240. Not installed; nothing here has run on the panel. The Main install steps keep updating while the M7 writes the NOR (the M4 serves the panel). The UI update's last frame is the one before the Pico enters its loader (the M4 holds the panel session 0.8 s for it); the loader does not drive the display, so the LCD then goes dark until the new app starts.",
        &[
            ("Boot and confirmation", "confirm.png", &[
                ("boot", "Boot", "Until the rack answers; product name is a placeholder constant"),
                ("prompt_1", "Staged update", "Two-step prompt, Cancel focused"),
                ("prompt_2", "Second step", "Cancel focused again"),
            ]),
            ("Main (rack image)", "main.png", &[
                ("main_receiving", "Receiving over USB", "Audio running; B hides it"),
                ("main_checking", "Checking image", "Receive-time check, audio running"),
                ("main_stopping", "Stopping audio", "After the confirmation; no byte count"),
                ("main_check_again", "Checking image", "Re-check before the write (interrupts masked: no count)"),
                ("main_erasing", "Erasing flash", "One call to the ROM: full quiet bar"),
                ("main_writing", "Writing flash", "Bytes written"),
                ("main_verifying", "Verifying", "Bytes read back"),
                ("main_done", "Done", "Shown 1.5 s before the reset"),
                ("main_failed", "Failed", "Step and the status's low byte; rack stays up"),
            ]),
            ("UI (panel app) and reserved parts", "parts.png", &[
                ("ui_receiving", "Panel app arriving", "Audio running"),
                ("ui_sending", "Updating UI", "Last frame before the panel reflashes itself"),
                ("ui_failed", "UI failed", "Only seen if the job failed before the loader"),
                ("radio_reserved", "Radio (reserved)", "Not updatable yet; shown without steps"),
                ("io_reserved", "I/O module (reserved)", "Not updatable yet"),
            ]),
        ],
    );
}
