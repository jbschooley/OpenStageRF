// SPDX-License-Identifier: AGPL-3.0-or-later
//! Render the unit UI with made-up status into PNGs.
//!
//!     cargo run -p osrf-ui-preview -- out_dir [--size 320x240]
//!
//! Every scene is a real `osrf_ui::build_screen` + `Renderer::render_with`
//! pass into the ST7789 driver's framebuffer, so what comes out is what
//! the panel shows (white on black; the panel's colours are the
//! profile's business).

use heapless::String;
use osrf_driver_display_st7789::FramebufferN;
use osrf_driver_input_joystick5way::{Direction, JoystickEvent};
use osrf_ui::rack::{RackView, SlotView, MAX_MIXES, NO_INPUT};
use osrf_ui::render::{MeterTheme, Renderer};
use osrf_ui::{
    AboutData, AudioStatus, KeyStore, LinkStatus, Role, ScreenId, Settings, UiState, WidgetList,
};
use std::path::{Path, PathBuf};

const W: usize = 320;
const H: usize = 240;
type Fb = FramebufferN<{ W * H }>;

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

fn rack(slots: &[SlotView]) -> RackView {
    let mut v = RackView::empty();
    for s in slots {
        let _ = v.slots.push(s.clone());
    }
    // Believable levels: a decaying pattern across the channels.
    for (i, l) in v.levels.iter_mut().enumerate() {
        *l = [
            72, 61, 40, 0, 85, 66, 30, 12, 55, 48, 0, 0, 77, 70, 20, 5, 64, 58,
        ][i % 18];
    }
    v
}

/// The first mixes' routes, silence for the rest.
fn routes(first: &[(u8, u8)]) -> [(u8, u8); MAX_MIXES] {
    let mut r = [(NO_INPUT, NO_INPUT); MAX_MIXES];
    r[..first.len()].copy_from_slice(first);
    r
}

fn audio(layout: &'static [osrf_link_mode::Width], labels: &[&str]) -> AudioStatus {
    let mut a = AudioStatus {
        keyed: true,
        rack_fp: Some(0x00AB_CDEF),
        mode: osrf_link_mode::id(&osrf_link_mode::STANDARD),
        layout: osrf_link_mode::layouts::id(layout).unwrap_or(0),
        latency_us: osrf_link_mode::STANDARD.latency_us(),
        rssi_dbm: [Some(-61), Some(-67)],
        ..AudioStatus::default()
    };
    for (i, l) in labels.iter().enumerate() {
        let b = l.as_bytes();
        let n = b.len().min(a.labels[i].len());
        a.labels[i][..n].copy_from_slice(&b[..n]);
    }
    a
}

struct Scene {
    name: &'static str,
    state: UiState,
    settings: Settings,
}

fn scenes() -> Vec<Scene> {
    use osrf_link_mode::{DUAL_STEREO, QUAD_MONO};
    let analog1 = slot("Analog 1", 2, 0, None);
    let mut out = Vec::new();
    let base = |role: Role, name: &'static str, cols: u8, rows: u8| {
        UiState::with_role_bands(role, &[], name).with_panel(cols, rows)
    };
    let (cols, rows) = ((W / 9) as u8, (H / 19) as u8);

    // Pack idle.
    let mut s = base(Role::Pack, "Pack 3", cols, rows);
    s.audio = audio(&DUAL_STEREO, &["Vox A", "Band"]);
    s.audio.concealed_per_s = 2;
    out.push(Scene {
        name: "pack_idle",
        state: s,
        settings: Settings::default(),
    });

    // Rack idle, two analog modules.
    let mut s = base(Role::Rack, "Rack 1", cols, rows);
    s.audio = audio(&DUAL_STEREO, &["Vox A", "Band"]);
    s.rack = rack(&[analog1.clone(), slot("Analog 2", 2, 2, None)]);
    s.rack.routes = routes(&[(0, 1), (2, 3)]);
    out.push(Scene {
        name: "rack_idle_2analog",
        state: s,
        settings: Settings::default(),
    });

    // Rack idle, analog + Ultranet, four mono mixes.
    let mut s = base(Role::Rack, "Rack 1", cols, rows);
    s.audio = audio(&QUAD_MONO, &["Vox", "Gtr", "Keys", "Drums"]);
    s.rack = rack(&[analog1.clone(), slot("Ultranet A", 16, 2, Some(true))]);
    s.rack.routes = routes(&[(0, 0), (1, 1), (8, 8), (13, 13)]);
    out.push(Scene {
        name: "rack_idle_quad_ultranet",
        state: s,
        settings: Settings::default(),
    });

    // Rack idle, eight mono mixes as the audio task publishes them (the ~2 Mb/s `[Mono; 8]`
    // layout): one strip per enabled mix, all on the 320x240 panel.
    let mut s = base(Role::Rack, "Rack 1", cols, rows);
    s.audio = audio(&QUAD_MONO, &[]);
    s.rack = rack(&[analog1.clone(), slot("Ultranet A", 16, 2, Some(true))]);
    s.rack.routes = routes(&[(0, 0), (1, 1), (2, 2), (3, 3), (6, 6), (8, 8), (13, 13), (17, 17)]);
    for (m, name) in ["Vox", "Gtr", "Keys L", "Keys R", "Drums", "Bass", "Click", ""].iter().enumerate() {
        let _ = s.rack.mixes.push(osrf_link_mode::Width::Mono);
        s.rack.labels[m] = osrf_link_mode::label::pad(name).unwrap();
    }
    out.push(Scene {
        name: "rack_idle_8mono",
        state: s,
        settings: Settings::default(),
    });

    // Sources list.
    let mut s = base(Role::Rack, "Rack 1", cols, rows);
    s.audio = audio(&DUAL_STEREO, &["Vox A", "Band"]);
    s.rack = rack(&[analog1.clone(), slot("Ultranet A", 16, 2, Some(true))]);
    s.rack.routes = routes(&[(0, 1), (6, 7)]);
    s.screen = ScreenId::SourceSelect;
    s.cursor = 1;
    out.push(Scene {
        name: "rack_sources",
        state: s,
        settings: Settings::default(),
    });

    // The pickers.
    let picker = |name: &'static str,
                  layout: &'static [osrf_link_mode::Width],
                  slots: &[SlotView],
                  routes: [(u8, u8); MAX_MIXES],
                  mix: u8,
                  moves: &[JoystickEvent]| {
        let mut s = base(Role::Rack, "Rack 1", cols, rows);
        s.audio = audio(layout, &["Vox A", "Band", "Keys", "Drums"]);
        s.rack = rack(slots);
        s.rack.routes = routes;
        s.screen = ScreenId::SourceSelect;
        s.cursor = mix;
        let settings = Settings::default();
        let keys = KeyStore::new();
        let mut st = settings;
        s.handle_event(&mut st, &keys, JoystickEvent::Press(Direction::Center));
        for m in moves {
            s.handle_event(&mut st, &keys, *m);
        }
        Scene {
            name,
            state: s,
            settings,
        }
    };
    let dn = JoystickEvent::Press(Direction::Down);
    let rt = JoystickEvent::Press(Direction::Right);
    let split = JoystickEvent::LongPress(Direction::Right);
    out.push(picker(
        "pick_stereo_analog_ultranet",
        &DUAL_STEREO,
        &[analog1.clone(), slot("Ultranet A", 16, 2, Some(true))],
        routes(&[(0, 1), (6, 7)]),
        1,
        &[],
    ));
    out.push(picker(
        "pick_stereo_2analog",
        &DUAL_STEREO,
        &[analog1.clone(), slot("Analog 2", 2, 2, None)],
        routes(&[(0, 1), (2, 3)]),
        0,
        &[],
    ));
    out.push(picker(
        "pick_stereo_4analog",
        &DUAL_STEREO,
        &[
            analog1.clone(),
            slot("Analog 2", 2, 2, None),
            slot("Analog 3", 2, 4, None),
            slot("Analog 4", 2, 6, None),
        ],
        routes(&[(0, 1), (4, 5)]),
        1,
        &[],
    ));
    out.push(picker(
        "pick_stereo_3analog_ultranet",
        &DUAL_STEREO,
        &[
            analog1.clone(),
            slot("Analog 2", 2, 2, None),
            slot("Analog 3", 2, 4, None),
            slot("Ultranet A", 16, 6, Some(true)),
        ],
        routes(&[(0, 1), (16, 17)]),
        1,
        &[],
    ));
    out.push(picker(
        "pick_mono_2analog",
        &QUAD_MONO,
        &[analog1.clone(), slot("Analog 2", 2, 2, None)],
        routes(&[(0, 0), (1, 1), (2, 2), (3, 3)]),
        1,
        &[],
    ));
    out.push(picker(
        "pick_mono_analog_ultranet",
        &QUAD_MONO,
        &[analog1.clone(), slot("Ultranet A", 16, 2, Some(true))],
        routes(&[(0, 0), (1, 1), (8, 8), (13, 13)]),
        2,
        &[],
    ));
    out.push(picker(
        "pick_stereo_split_right",
        &DUAL_STEREO,
        &[analog1.clone(), slot("Ultranet A", 16, 2, Some(true))],
        routes(&[(0, 1), (6, 7)]),
        1,
        &[split, JoystickEvent::Press(Direction::Center), dn, rt],
    ));
    out
}

fn write_png(path: &Path, fb: &Fb) {
    let file = std::fs::File::create(path).expect("create png");
    let mut enc = png::Encoder::new(
        std::io::BufWriter::new(file),
        fb.width() as u32,
        fb.height() as u32,
    );
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().expect("png header");
    let mut data = Vec::with_capacity(fb.pixels().len() * 3);
    for p in fb.pixels() {
        // The framebuffer holds plain RGB565; the driver splits bytes on the way out.
        let r = ((p >> 11) & 0x1f) as u8;
        let g = ((p >> 5) & 0x3f) as u8;
        let b = (p & 0x1f) as u8;
        data.extend_from_slice(&[r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]);
    }
    w.write_image_data(&data).expect("png data");
}

fn main() {
    let out_dir = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ui_preview"));
    std::fs::create_dir_all(&out_dir).expect("out dir");
    let keys = KeyStore::new();
    let status = LinkStatus::default();
    let about = AboutData {
        firmware_version: "v0.1",
        git_hash: "",
        session_id: 0x5EED,
        last_panic: None,
    };
    for mut scene in scenes() {
        let mut fb = Fb::with_size(W as u16, H as u16);
        let mut renderer = Renderer::new().with_meters(MeterTheme::DEFAULT);
        let mut widgets: WidgetList = WidgetList::new();
        osrf_ui::build_screen(
            &mut scene.state,
            &scene.settings,
            &keys,
            &status,
            &about,
            &mut widgets,
        );
        let rack = scene.state.rack.clone();
        renderer
            .render_with(&widgets, &scene.state.scan, &rack, &mut fb)
            .expect("render");
        let path = out_dir.join(format!("{}.png", scene.name));
        write_png(&path, &fb);
        println!("{}", path.display());
    }
}
