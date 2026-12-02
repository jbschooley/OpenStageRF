// SPDX-License-Identifier: AGPL-3.0-or-later
//! Revised design review. Uses no_std product widgets, never opens hardware.
use embedded_graphics::{pixelcolor::Rgb565, prelude::*};
use osrf_driver_display_st7789::FramebufferN;
use osrf_panel::design::{
    components::{ListState, Row},
    screens::{self, Mix, Radio, Screen},
};
use std::{
    fs::File,
    io::BufWriter,
    path::{Path, PathBuf},
};
#[allow(dead_code)]
mod gallery;
type Fb = FramebufferN<57600>;
/// Preview validation must catch out-of-screen drawing instead of letting the
/// hardware framebuffer quietly clip an overflowing title or dense tile.
struct Checked<'a>(&'a mut Fb);
impl OriginDimensions for Checked<'_> {
    fn size(&self) -> Size {
        Size::new(240, 240)
    }
}
impl DrawTarget for Checked<'_> {
    type Color = Rgb565;
    type Error = core::convert::Infallible;
    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb565>>>(
        &mut self,
        pixels: I,
    ) -> Result<(), Self::Error> {
        self.0.draw_iter(pixels.into_iter().inspect(|Pixel(p, _)| {
            assert!(
                (0..240).contains(&p.x) && (0..240).contains(&p.y),
                "pixel outside screen: {p:?}"
            );
        }))
    }
}
fn save(out: &Path, name: &str, screen: Screen<'_>) {
    let mut fb = Fb::with_size(240, 240);
    screens::paint(&screen, &mut Checked(&mut fb)).unwrap();
    write_png(out, name, &fb);
}
fn write_png(out: &Path, name: &str, fb: &Fb) {
    let mut png = png::Encoder::new(
        BufWriter::new(File::create(out.join(format!("{name}.png"))).unwrap()),
        240,
        240,
    );
    png.set_color(png::ColorType::Rgb);
    png.set_depth(png::BitDepth::Eight);
    let bytes: Vec<u8> = fb
        .pixels()
        .iter()
        .flat_map(|&p| {
            let r = ((p >> 11) & 31) as u8;
            let g = ((p >> 5) & 63) as u8;
            let b = (p & 31) as u8;
            [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]
        })
        .collect();
    png.write_header()
        .unwrap()
        .write_image_data(&bytes)
        .unwrap();
}
fn verify_meter_repaints() {
    use osrf_panel::design::components as c;
    for (w, h) in [(236, 172), (117, 85), (58, 41), (117, 19)] {
        for stereo in [false, true] {
            for selected in [false, true] {
                let area = c::rect(2, 43, w, h);
                let a = c::Tile {
                    name: "Vocals",
                    source: "Analog 1 / 1-2",
                    stereo,
                    selected,
                    levels: (98, 90),
                };
                let b = c::Tile {
                    levels: (21, 6),
                    ..a
                };
                let mut incremental = Fb::with_size(240, 240);
                c::tile(&mut Checked(&mut incremental), area, a).unwrap();
                c::tile_meters(&mut Checked(&mut incremental), area, b).unwrap();
                let mut full = Fb::with_size(240, 240);
                c::tile(&mut Checked(&mut full), area, b).unwrap();
                assert_eq!(
                    incremental.pixels(),
                    full.pixels(),
                    "meter repaint: {w}x{h}, stereo={stereo}, selected={selected}"
                );
            }
        }
    }
}
fn live_previews(out: &Path) {
    use osrf_panel::{design::live, picker, rack};
    let mut v = rack::View::empty();
    v.master_supported = true;
    v.name_supported = true;
    v.slots
        .push(rack::Slot {
            name: "Analog 1".try_into().unwrap(),
            first: 0,
            channels: 2,
            lock: Some(true),
        })
        .unwrap();
    for i in 0..2 {
        v.mixes.push(rack::Width::Stereo).unwrap();
        v.routes[i] = (0, 1);
        v.mix_ids[i] = i as u8 + 1;
    }
    v.labels[0] = *b"Mix 69  ";
    v.labels[1] = *b"Mix B   ";
    v.levels[0] = 74;
    v.levels[1] = 65;
    let mut r = rack::Radio::new(0, 2, 471552);
    r.frequency_editable = true;
    r.min_khz = 470750;
    r.max_khz = 607000;
    r.step_khz = 25;
    v.radios.push(r).unwrap();
    let mut ui = live::Controller::new();
    ui.observe(v);
    let mut renderer = live::Renderer::new();
    let mut fb = Fb::with_size(240, 240);
    for (name, keys) in [
        ("live_home", &[][..]),
        ("live_mix_settings", &[5][..]),
        ("live_pairs", &[2, 5][..]),
        ("live_split_left", &[2, 4, 5][..]),
        ("live_split_right", &[5][..]),
        ("live_name", &[7, 1, 5][..]),
        ("live_radio", &[8, 0x85, 1, 5][..]),
        ("live_frequency", &[5, 4][..]),
    ] {
        for &key in keys {
            let _ = ui.input(key, true);
        }
        let f = ui.graphics(true, 471552, 1);
        let update = renderer.plan(&f);
        live::paint(&f, update, &mut Checked(&mut fb)).unwrap();
        let mut full = Fb::with_size(240, 240);
        live::paint(&f, live::Update::Full, &mut Checked(&mut full)).unwrap();
        assert_eq!(fb.pixels(), full.pixels(), "live repaint {name}");
        write_png(out, name, &fb);
    }
    let _ = picker::Step::Pair; // the same picker model is compiled into both paths
}
const MIXES: [Mix<'static>; 16] = [
    Mix {
        name: "Vocals",
        source: "Analog 1 / 1-2",
        stereo: true,
        levels: (74, 62),
    },
    Mix {
        name: "Guitar",
        source: "AES50 B / 3-4",
        stereo: true,
        levels: (92, 84),
    },
    Mix {
        name: "Bass",
        source: "Analog 1 / 1",
        stereo: false,
        levels: (90, 0),
    },
    Mix {
        name: "Drums",
        source: "AES50 B / 5-6",
        stereo: true,
        levels: (98, 87),
    },
    Mix {
        name: "Keys",
        source: "AES50 B / 7-8",
        stereo: true,
        levels: (51, 62),
    },
    Mix {
        name: "Click",
        source: "AES50 B / 9",
        stereo: false,
        levels: (70, 0),
    },
    Mix {
        name: "Band",
        source: "AES50 B / 1-2",
        stereo: true,
        levels: (86, 79),
    },
    Mix {
        name: "Spare",
        source: "Off",
        stereo: false,
        levels: (0, 0),
    },
    Mix {
        name: "Vox 2",
        source: "Analog 1 / 1-2",
        stereo: true,
        levels: (74, 62),
    },
    Mix {
        name: "Gtr 2",
        source: "AES50 B / 3-4",
        stereo: true,
        levels: (92, 84),
    },
    Mix {
        name: "Bass 2",
        source: "Analog 1 / 1",
        stereo: false,
        levels: (90, 0),
    },
    Mix {
        name: "Drums 2",
        source: "AES50 B / 5-6",
        stereo: true,
        levels: (98, 87),
    },
    Mix {
        name: "Keys 2",
        source: "AES50 B / 7-8",
        stereo: true,
        levels: (51, 62),
    },
    Mix {
        name: "Click 2",
        source: "AES50 B / 9",
        stereo: false,
        levels: (70, 0),
    },
    Mix {
        name: "Band 2",
        source: "AES50 B / 1-2",
        stereo: true,
        levels: (86, 79),
    },
    Mix {
        name: "Spare 2",
        source: "Off",
        stereo: false,
        levels: (0, 0),
    },
];
fn main() {
    verify_meter_repaints();
    use osrf_link_mode::{radio, Width, LOW_LATENCY, STANDARD};
    // Budgets come from the real fixed registry. The Pico only receives ratios;
    // codec/profile libraries remain host-only, never dependencies of its UI.
    assert!(STANDARD.fits_profile(&[Width::Mono; 4], &radio::SI4463_DUAL_1M));
    assert!(LOW_LATENCY.fits_profile(&[Width::Mono; 4], &radio::SI4463_DUAL_1M));
    assert!(LOW_LATENCY.fits_profile(&[Width::Mono; 3], &radio::SI4463_DUAL_1M));
    let out = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/panel-revised-preview"));
    std::fs::create_dir_all(&out).unwrap();
    live_previews(&out);
    mix_editor_previews(&out);
    native_layout_previews(&out);
    mode_controller_previews(&out);
    native_mode_previews(&out);
    for n in [1, 2, 3, 4, 5, 8, 16] {
        save(
            &out,
            &format!("mixes_{n}"),
            Screen::Home {
                radios: &[Radio {
                    khz: 471550,
                    group_channel: None,
                    mixes: &MIXES[..n],
                }],
                selected: 0,
                header: None,
            },
        );
    }
    for (a, b) in [(2, 2), (3, 2), (8, 8)] {
        let radios = [
            Radio {
                khz: 495400,
                group_channel: Some("G1 / Ch 3"),
                mixes: &MIXES[..a],
            },
            Radio {
                khz: 486900,
                group_channel: None,
                mixes: &MIXES[a..a + b],
            },
        ];
        save(
            &out,
            &format!("two_radios_{a}_{b}"),
            Screen::Home {
                radios: &radios,
                selected: 0,
                header: None,
            },
        );
        if a == 2 {
            save(
                &out,
                "header_selected",
                Screen::Home {
                    radios: &radios,
                    selected: 0,
                    header: Some(0),
                },
            );
        }
    }
    let rows = [
        Row::new("Name", "Vocals"),
        Row::new("Input", "Analog 1 / 1-2"),
        Row::new("Level", "-3.0 dB"),
        Row::new("Mute", "Off"),
        Row::new("Format", "Stereo"),
        Row::new("Back", ""),
    ];
    save(
        &out,
        "mix_settings",
        Screen::List {
            title: "Vocals",
            context: "Mix settings",
            rows: &rows,
            list: ListState::default(),
            note: "",
            footer: ("B: Back", "Select"),
        },
    );
    save(
        &out,
        "mix_settings_scrolled",
        Screen::List {
            title: "Vocals",
            context: "Mix settings",
            rows: &rows,
            list: ListState::new(5, rows.len(), 5),
            note: "",
            footer: ("B: Back", "Select"),
        },
    );
    let mut changed = rows;
    changed[2] = Row::new("Level", "-12.0 dB").changed();
    save(
        &out,
        "level_saving",
        Screen::List {
            title: "Vocals",
            context: "Saving...",
            rows: &changed,
            list: ListState::new(2, rows.len(), 5),
            note: "",
            footer: ("B: Back", "L/R: Adjust"),
        },
    );
    // The original picker model supplies both paired and split source geometry.
    let mut sources = osrf_panel::rack::View::empty();
    for (name, first, channels) in [("Analog 1", 0, 2), ("AES50 B", 2, 16)] {
        sources
            .slots
            .push(osrf_panel::rack::Slot {
                name: name.try_into().unwrap(),
                first,
                channels,
                lock: None,
            })
            .unwrap();
    }
    for (i, v) in sources.levels.iter_mut().enumerate() {
        *v = [72, 61, 94, 82, 40, 32, 98, 65][i % 8];
    }
    let mono = osrf_panel::rack::Width::Mono;
    let mut mono_picker = osrf_panel::picker::Picker::new(&sources, mono, (0, 1));
    save(&out, "mono_single", Screen::Sources { view: &sources, picker: mono_picker, width: mono, name: "Vocals / Mono" });
    mono_picker.cursor = mono_picker.layout(&sources, mono).cells.len() + 1;
    mono_picker.input(5, &sources, mono);
    save(&out, "mono_sum", Screen::Sources { view: &sources, picker: mono_picker, width: mono, name: "Vocals / Mono" });
    let width = osrf_panel::rack::Width::Stereo;
    let mut picker = osrf_panel::picker::Picker::new(&sources, width, (0, 1));
    save(
        &out,
        "input_pairs",
        Screen::Sources {
            view: &sources,
            picker,
            width,
            name: "Vocals / Stereo",
        },
    );
    picker.cursor = osrf_panel::picker::Layout::new(&sources, true).cells.len() + 1;
    picker.input(5, &sources, width);
    save(
        &out,
        "input_split",
        Screen::Sources {
            view: &sources,
            picker,
            width,
            name: "Vocals / Stereo",
        },
    );
    save(
        &out,
        "split_left",
        Screen::Sources {
            view: &sources,
            picker,
            width,
            name: "Vocals / Stereo",
        },
    );
    picker.cursor = 2;
    picker.input(5, &sources, width);
    picker.input(4, &sources, width);
    save(
        &out,
        "split_right",
        Screen::Sources {
            view: &sources,
            picker,
            width,
            name: "Vocals / Stereo",
        },
    );
    save(
        &out,
        "mix_name",
        Screen::Name {
            name: "Mix 69",
            key: 12,
            changed: false,
        },
    );
    save(
        &out,
        "mix_name_edited",
        Screen::Name {
            name: "Vocals 2",
            key: 27,
            changed: true,
        },
    );
    let radio = [
        Row::new("Frequency", "471.550 MHz"),
        Row::new("Mode", "Standard"),
        Row::new("Group / Ch", "Custom"),
        Row::new("Mixes", "2 stereo"),
        Row::new("RF output", "On"),
        Row::new("RF power", "10 mW"),
        Row::new("Back", ""),
    ];
    save(
        &out,
        "radio_settings",
        Screen::List {
            title: "Radio 1",
            context: "Settings",
            rows: &radio,
            list: ListState::default(),
            note: "",
            footer: ("B: Back", "Select"),
        },
    );
    save(
        &out,
        "radio_settings_scrolled",
        Screen::List {
            title: "Radio 1",
            context: "Settings",
            rows: &radio,
            list: ListState::new(5, radio.len(), 5),
            note: "",
            footer: ("B: Back", "Select"),
        },
    );
    save(
        &out,
        "frequency",
        Screen::Frequency {
            khz: 471550,
            changed: false,
            status: "",
        },
    );
    save(
        &out,
        "frequency_changed",
        Screen::Frequency {
            khz: osrf_panel::design::interaction::frequency_step(471552, 1, 470750, 500000, 25)
                .unwrap(),
            changed: true,
            status: "",
        },
    );
    let modes = [
        Row::new("Standard", "Current"),
        Row::new("Low latency", ""),
        Row::new("Fastest", ""),
        Row::new("Protected", ""),
        Row::new("Clear", ""),
    ];
    save(
        &out,
        "mode_picker",
        Screen::List {
            title: "Mode",
            context: "Radio 1",
            rows: &modes,
            list: ListState::new(1, 5, 5),
            note: "",
            footer: ("X: Cancel", "B: Save"),
        },
    );
    let groups = [
        Row::new("Custom frequency", ""),
        Row::new("G1", ""),
        Row::new("G2", ""),
        Row::new("G3", ""),
        Row::new("G4", ""),
        Row::new("C1", ""),
    ];
    save(
        &out,
        "group_picker",
        Screen::List {
            title: "Group",
            context: "Radio 1",
            rows: &groups,
            list: ListState::new(1, 6, 5),
            note: "",
            footer: ("B: Back", "Select"),
        },
    );
    let channels = [
        Row::new("Channel 1", "472.000 MHz"),
        Row::new("Channel 2", "475.250 MHz"),
        Row::new("Channel 3", "495.400 MHz"),
        Row::new("Channel 4", "511.350 MHz"),
        Row::new("Channel 5", "523.150 MHz"),
    ];
    save(
        &out,
        "channel_picker",
        Screen::List {
            title: "Channel",
            context: "Radio 1 / G1",
            rows: &channels,
            list: ListState::new(2, 6, 5),
            note: "",
            footer: ("X: Cancel", "B: Save"),
        },
    );
    let column_groups = [
        Row::new("G1", ""),
        Row::new("G2", ""),
        Row::new("G3", ""),
        Row::new("G4", ""),
        Row::new("C1", ""),
        Row::new("C2", ""),
    ];
    let column_channels = [
        Row::new("1", "472.000"),
        Row::new("2", "475.250"),
        Row::new("3", "495.400"),
        Row::new("4", "511.350"),
        Row::new("5", "523.150"),
    ];
    for (name, focus) in [("group_columns", false), ("channel_columns", true)] {
        save(
            &out,
            name,
            Screen::Channels {
                groups: &column_groups,
                channels: &column_channels,
                group: ListState::default(),
                channel: ListState::new(2, 5, 5),
                channel_focus: focus,
                context: "Radio 1",
            },
        );
    }
    let can_stereo = STANDARD.fits_profile(
        &[Width::Stereo, Width::Mono, Width::Mono, Width::Mono],
        &radio::SI4463_DUAL_1M,
    );
    assert!(!can_stereo);
    save(
        &out,
        "stereo_unavailable",
        Screen::MixFormat {
            name: "Bass",
            stereo: false,
            can_mono:true,
            can_stereo,
            list: ListState::new(1, 2, 5),
        },
    );
    let mixes = [Row::new("Vocals", "Stereo"), Row::new("Guitar", "Stereo")];
    save(
        &out,
        "mix_layout",
        Screen::Mixes {
            radio:0,
            rows: &mixes,
            list: ListState::default(),
            used_units: 4,
            total_units: 4,
            moving: false,
            inactive: 2,
            can_add: false,
        },
    );
    let reordered = [
        Row::new("Guitar", "Stereo").changed(),
        Row::new("Vocals", "Stereo").changed(),
    ];
    save(
        &out,
        "mix_moving",
        Screen::Mixes {
            radio:0,
            rows: &reordered,
            list: ListState::new(1, 3, 5),
            used_units: 4,
            total_units: 4,
            moving: true,
            inactive: 2,
            can_add: false,
        },
    );
    let actions = [
        Row::new("Format", "Mono"),
        Row::new("Remove from radio", ">"),
    ];
    save(
        &out,
        "mix_actions",
        Screen::List {
            title: "Guitar",
            context: "Radio 1 / Mix layout",
            rows: &actions,
            list: ListState::default(),
            note: "",
            footer: ("B: Back", "Select"),
        },
    );
    let more = [
        Row::new("Vocals", "Mono"),
        Row::new("Guitar", "Mono"),
        Row::new("Bass", "Mono"),
        Row::new("Drums", "Mono"),
        Row::new("Keys", "Mono"),
        Row::new("Click", "Mono"),
    ];
    save(
        &out,
        "mix_layout_scrolled",
        Screen::Mixes {
            radio:0,
            rows: &more,
            list: ListState::new(6, 7, 5),
            used_units: 6,
            total_units: 8,
            moving: false,
            inactive: 2,
            can_add: true,
        },
    );
    let inactive = [
        Row::new("Bass", "Mono"),
        Row::new("Drums", "Stereo"),
        Row::new("+ New mix", ""),
    ];
    save(
        &out,
        "add_mix",
        Screen::List {
            title: "Add mix",
            context: "Radio 1 / 2 units available",
            rows: &inactive,
            list: ListState::default(),
            note: "",
            footer: ("B: Back", "Select"),
        },
    );
    save(
        &out,
        "overflow_confirm",
        Screen::Confirm {
            first: 0,
            mode: "Low latency / 3 mono mixes fit",
            inactive: &["Drums"],
            confirm_selected: false,
        },
    );
    save(
        &out,
        "save_error",
        Screen::Message {
            title: "Could not save",
            line1: "Connection unavailable",
            line2: "Your changes are still here.",
            error: true,
        },
    );
    save(
        &out,
        "conflict",
        Screen::Message {
            title: "Setting changed elsewhere",
            line1: "Frequency changed",
            line2: "Review before saving your edit.",
            error: true,
        },
    );
    save(
        &out,
        "saving",
        Screen::Message {
            title: "Saving...",
            line1: "Checking the new settings",
            line2: "",
            error: false,
        },
    );
    // Keep the old renderer available alongside the proposed type treatment.
    let mut u = osrf_panel::rack::Ui::new();
    let mut v = osrf_panel::rack::View::empty();
    v.master_supported = true;
    v.name_supported = true;
    v.mixes.push(osrf_panel::rack::Width::Stereo).unwrap();
    v.labels[0][..6].copy_from_slice(b"Vocals");
    u.observe(v);
    u.input(5, true);
    let mut fb = Fb::with_size(240, 240);
    osrf_panel::graphics::paint(
        &u.graphics(true, 471550, 1),
        osrf_panel::graphics::Region::Full,
        &mut fb,
    )
    .unwrap();
    let mut png = png::Encoder::new(
        BufWriter::new(File::create(out.join("old_font.png")).unwrap()),
        240,
        240,
    );
    png.set_color(png::ColorType::Rgb);
    png.set_depth(png::BitDepth::Eight);
    let bytes: Vec<u8> = fb
        .pixels()
        .iter()
        .flat_map(|&p| {
            let r = ((p >> 11) & 31) as u8;
            let g = ((p >> 5) & 63) as u8;
            let b = (p & 31) as u8;
            [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]
        })
        .collect();
    png.write_header()
        .unwrap()
        .write_image_data(&bytes)
        .unwrap();
    gallery::write_catalog(&out,"Rack panel — revised design preview","Actual Rust presentation components rendered at 240 × 240. The current live rack subset is installed; other screens illustrate future capabilities. Example radio modes, channel tables and capacities illustrate the UI; they do not claim that the current bench supports every shown layout. The live rack screens show current supported controls. The native Mixes input-conversion candidate is installed for bench acceptance. It admits shared-codeword mono layouts, preserves both input selections, and sums or splits them with the selected format. Full transition acceptance remains pending. Native mode selection is connected in source and awaits preview approval and hardware qualification. Group/channel editing remains a future capability example.",&[
        ("Current live rack","live.png",&[("live_home","Live overview","Observed rack data; no example modes"),("live_mix_settings","Live mix settings","Input, name, level and mute"),("live_pairs","Live input pairs","Original source-grid layout"),("live_split_left","Live split: left","Choose each side independently"),("live_split_right","Live split: right","Same navigation and meters"),("live_name","Live name editor","Character cursor and Save / Cancel"),("live_radio","Live radio capabilities","Unsupported controls stay disabled"),("live_frequency","Live frequency editor","Directional 25kHz grid; Back saves")]),
        ("Native Mixes path: input conversion","native-mixes.png",&[
            ("native_radio","Native radio menu","Mixes enabled by host metadata"),
            ("native_full","Two stereo mixes","Exact native radio budget; Add hidden"),
            ("native_reorder","Reordering","Hold Center, move, Center to place"),
            ("native_saving","Saving on exit","Wait for complete applied readback"),
            ("native_inactive","Inactive definition retained","Settings stay attached to its ID"),
            ("native_room","Room on a stereo profile","Add remains available for stereo"),
            ("native_add_format","Choose new mix format","Both widths admitted by the shared-codeword profile"),
            ("native_mix_controls","Edit an active mix","Name, Input, Level, Mute and Format; active settings apply immediately"),("native_mix_controls_scrolled","Mix actions","Shared scrolling list; deactivate, remove and return"),("native_new_mix_settings","New mix settings","Changes stay red and stage until the layout is saved"),("native_mono_format","Change an existing mix","Mono is available alongside Stereo"),
            ("native_mono","Mono + stereo draft","Registered shared-codeword profile; Back saves"),
            ("native_mono_inputs","Mono input sum","Same inputs 1+2; level-safe sum"),
            ("native_stereo_inputs","Back to stereo","Inputs 1-2 restored as independent L/R"),
            ("native_added","New definition pending","ID keeps its saved setup; Back saves"),
        ]),
        ("Mix editor controller: software integration, not installed","mix-editor.png",&[
            ("editor_full_stereo","Current full radio","Exact host profile budget; no Add"),
            ("editor_options","Mix options","Format, deactivate and remove"),
            ("editor_can_add","Room for another mix","Mono edit makes capacity available"),
            ("editor_full_mono","Four mono mixes","Capacity filled; Add hidden"),
            ("editor_format_full","Stereo expansion unavailable","Host catalog refuses oversized layout"),
            ("editor_moving","Hold to reorder","Stable IDs keep their settings"),
            ("editor_saving","Save on exit","Wait for authoritative readback"),
            ("editor_inactive","Inactive definition retained","Inactive mix keeps its format and ID"),
            ("editor_stale","Another client changed settings","Draft retained; no automatic retry")]),
        ("Typography and editing","editing.png",&[
            ("old_font","Existing bitmap font","Installed design for comparison"),("mix_settings","New proportional font","Inter-derived type; borderless list"),("mix_settings_scrolled","Settings scrolled","Selection stays visible; list wraps"),("level_saving","Level changes immediately","No extra Apply step"),("mono_single","Mono: individual inputs","Single inputs by default; Sum opens adjacent pairs"),("mono_sum","Mono: summed pairs","1+2 sums adjacent inputs; Single returns"),("input_pairs","Choose an input pair","Original module groups and four columns"),("split_left","Split: choose left input","Original single-channel source grid"),("split_right","Split: choose right input","Same grid; independent right source"),("mix_name","Rename a mix","Larger proportional keyboard"),("mix_name_edited","Edited name","Red draft; Back to save"),("save_error","Save failed","Keep draft; allow retry or cancel"),("conflict","Changed by another client","Review conflict before saving"),("saving","Saving feedback","Only the affected editor waits")]),
        ("Mix overview layouts","layouts.png",&[
            ("mixes_1","One mix","Full available area"),("mixes_2","Two mixes","Side by side; 2px gap"),("mixes_3","Three mixes","Wide bottom tile"),("mixes_4","Four mixes","Compact two by two grid"),("mixes_5","Five mixes","Last row fills width"),("mixes_8","Eight mixes","All active mixes visible"),("mixes_16","Sixteen mixes","Compact density stress test"),("two_radios_2_2","Two radios: 2 + 2","Separate frequency columns"),("two_radios_3_2","Two radios: 3 + 2","Each column fills its height"),("two_radios_8_8","Two radios: 8 + 8","Sixteen visible mixes"),("header_selected","Radio header selected","Up from top mix; press to edit")]),
        ("Native mode selection — not installed","native-modes.png",&[
            ("native_mode_radio","Native radio menu","Mode enabled only by negotiated metadata"),
            ("native_mode_list","Configured modes","Operator selects; exact native admission"),
            ("native_mode_clear","Clear selected","Two stereo mixes retained; no overflow popup"),
            ("native_mode_saving","Saving Clear","Same validated layout request path"),
            ("native_mode_applied","Clear observed","Complete newer layout readback"),
            ("native_mode_overflow","Low latency selected","All four mono mixes fit without confirmation"),
            ("native_mode_inactive","Four mono retained","Back saves the complete draft once"),
            ("native_mode_retained","Four Low latency mono","Four of four units; Add hidden")]),
        ("Mode editor controller","mode-controller.png",&[
            ("mode_controller_list","Registered modes","Native budgets; explicit operator selection"),
            ("mode_controller_confirm","Overflow confirmation","Cancel selected by default"),
            ("mode_controller_confirm_yes","Keep overflow inactive","Existing settings and IDs retained"),
            ("mode_controller_changed","Mode selected","Back saves; X discards the draft"),
            ("mode_controller_saving","Saving on exit","One request; waits for matching readback"),
            ("mode_controller_uncertain","Unverified result","No automatic replay"),
            ("mode_controller_stale","Concurrent edit","Discard and reopen against fresh state"),
            ("mode_controller_overflow_page","Long overflow list","Up/Down pages through every affected mix")]),
        ("Radio and mix editors","radios.png",&[
            ("radio_settings","Radio settings","Mode, Group / Ch, Mixes editable"),("radio_settings_scrolled","More radio settings","Same scrolling list component"),("frequency","Frequency editor","25 kHz direct-edit grid"),("frequency_changed","Frequency changed","Back saves; X cancels"),("mode_picker","Mode picker","Operator chooses the mode"),("group_columns","Groups on the left","Left / Right switches columns"),("channel_columns","Channels on the right","Frequency shown for each channel"),("mix_layout","Full radio","No Add Mix action when full"),("stereo_unavailable","No room to expand a mono mix","Stereo is disabled with a reason"),("mix_moving","Move a mix","Hold to move; press to place"),("mix_actions","Edit a mix in the layout","Mono / stereo or remove"),("mix_layout_scrolled","Long mix list","Add remains reachable by scrolling"),("add_mix","Add a mix","Reuse inactive or add new"),("overflow_confirm","Mode overflow confirmation","Keep overflow inactive with settings")])]);
    let review=out.join("mix-settings");std::fs::create_dir_all(&review).unwrap();
    for name in ["native_mix_controls","native_mix_controls_scrolled","native_new_mix_settings","native_mono_format","mono_single","mono_sum","input_pairs","split_left","split_right"] {
        std::fs::copy(out.join(format!("{name}.png")),review.join(format!("{name}.png"))).unwrap();
    }
    gallery::write_catalog(&review,"Mix settings and source selection — review candidate",
        "Rendered by the real 240 × 240 Rust widgets. Source-only candidate, not installed. Active mix name/input/level/mute use the existing immediate command/readback path; new/inactive settings stage with the layout. Format changes use the layout editor. Source selection defaults to pairs for stereo and singles for mono; Split and Sum change the choices without applying a route until a source is selected.", &[
        ("Shared mix settings","mix-controls.png",&[("native_mix_controls","Active mix","Name, Input, Level, Mute and Format"),("native_mix_controls_scrolled","Mix actions","Scrolling list; deactivate, remove or return"),("native_new_mix_settings","New mix draft","Red edits stay pending until layout save"),("native_mono_format","Format selector","Same capacity-checked selector from either entry point")]),
        ("Mono inputs","mono.png",&[("mono_single","Single inputs by default","Pick 1 or 2; Sum opens adjacent pairs"),("mono_sum","Adjacent input sums","Pick 1+2; Single returns to individual inputs")]),
        ("Stereo inputs","stereo.png",&[("input_pairs","L/R pairs by default","Pick 1/2; Split chooses sides independently"),("split_left","Split: left input","Original source-grid layout"),("split_right","Split: right input","Original source-grid layout")])]);
    #[cfg(feature="hq")]
    {
        let index=out.join("index.html");let html=std::fs::read_to_string(&index).unwrap();
        std::fs::write(index,html.replace("<nav>","<p><a href='hq/index.html'>Review High / Max quality native mode previews</a></p><nav>")).unwrap();
    }
}

fn mix_editor_previews(out:&Path){
    use osrf_panel::design::mixes::{Controller,Key,Event};
    let mut state=osrf_control::State::new();
    let names=["Vocals","Guitar","Bass","Drums","Keys","Click","Mix 7","Mix 8","Mix 9","Mix 10","Mix 11","Mix 12","Mix 13","Mix 14","Mix 15","Mix 16"];
    let catalog=osrf_control::mix_editor::catalog(&state,0,0).unwrap();
    let paint=|ui:&Controller,name:&str,catalog:&osrf_mix_layout::Catalog|{
        let mut fb=Fb::with_size(240,240);ui.paint(&mut Checked(&mut fb),&names,catalog).unwrap();write_png(out,name,&fb);
    };
    let mut ui=Controller::new(osrf_control::mix_editor::begin(&state,0).unwrap());
    paint(&ui,"editor_full_stereo",&catalog);
    ui.input(Key::Center,&catalog).unwrap();paint(&ui,"editor_options",&catalog);
    ui.input(Key::Center,&catalog).unwrap();ui.input(Key::Up,&catalog).unwrap();ui.input(Key::Center,&catalog).unwrap();ui.input(Key::Back,&catalog).unwrap();paint(&ui,"editor_can_add",&catalog);
    ui.input(Key::Down,&catalog).unwrap();ui.input(Key::Center,&catalog).unwrap();ui.input(Key::Center,&catalog).unwrap();ui.input(Key::Up,&catalog).unwrap();ui.input(Key::Center,&catalog).unwrap();ui.input(Key::Back,&catalog).unwrap();
    ui.input(Key::Down,&catalog).unwrap();ui.input(Key::Center,&catalog).unwrap();ui.input(Key::Center,&catalog).unwrap();
    ui.input(Key::Down,&catalog).unwrap();ui.input(Key::Center,&catalog).unwrap();ui.input(Key::Center,&catalog).unwrap();paint(&ui,"editor_full_mono",&catalog);
    ui.input(Key::Center,&catalog).unwrap();ui.input(Key::Center,&catalog).unwrap();ui.input(Key::Down,&catalog).unwrap();paint(&ui,"editor_format_full",&catalog);
    ui.input(Key::Back,&catalog).unwrap();ui.input(Key::Back,&catalog).unwrap();ui.input(Key::HoldCenter,&catalog).unwrap();ui.input(Key::Up,&catalog).unwrap();paint(&ui,"editor_moving",&catalog);ui.input(Key::Center,&catalog).unwrap();
    let Some(Event::Save(request))=ui.input(Key::Back,&catalog).unwrap() else{panic!("expected save")};paint(&ui,"editor_saving",&catalog);
    osrf_control::mix_editor::commit(&mut state,&request).unwrap();assert_eq!(ui.observe(state.rev,&osrf_control::mix_editor::snapshot(&state,0).unwrap()),Some(Event::Closed));
    let mut draft=osrf_control::mix_editor::begin(&state,0).unwrap();
    draft.activate(3,false,&osrf_control::mix_editor::Host{state:&state,radio:0}).unwrap();
    let catalog_low=osrf_control::mix_editor::catalog(&state,0,0).unwrap();
    let mut ui=Controller::new(draft);paint(&ui,"editor_inactive",&catalog_low);
    ui.observe(state.rev.wrapping_add(1),&osrf_control::mix_editor::snapshot(&state,0).unwrap());paint(&ui,"editor_stale",&catalog_low);
}

fn native_layout_previews(out:&Path){
    use osrf_app_audio_link::layout::Caps;
    use osrf_mix_layout::{Layout,Mix as Entry,Width as EditWidth};
    use osrf_panel::{design::live,rack::{View,Width as PanelWidth,Radio as PanelRadio},layouts::Metadata};
    let caps=Caps{modes:&[&osrf_link_mode::STANDARD],payload_bytes:38,in_band:true,fixed:None,mixed_width:false};
    let make=|count:usize|{
        let mut view=View::empty();view.master_supported=true;view.name_supported=true;
        view.slots.push(osrf_panel::rack::Slot{name:"Analog".try_into().unwrap(),first:0,channels:2,lock:None}).unwrap();view.levels[0]=74;view.levels[1]=61;
        let mut layout=Layout{mode:0,entries:Default::default()};
        let mut names=[[b' ';8];16];names[0]=*b"Mix 69  ";names[1]=*b"Mix B   ";
        for i in 0..count{view.mixes.push(PanelWidth::Stereo).unwrap();view.mix_ids[i]=i as u8+1;view.labels[i]=names[i];view.routes[i]=(0,1);layout.entries.push(Entry{id:i as u8,width:EditWidth::Stereo,active:true}).unwrap();}
        let mut radio=PanelRadio::new(0,count as u8,471552);radio.frequency_editable=true;radio.min_khz=470750;radio.max_khz=607000;radio.step_khz=25;radio.profile.push_str("standard").unwrap();view.radios.push(radio).unwrap();
        let mut settings=[osrf_mix_layout::Settings::SILENT;16]; for v in settings.iter_mut().take(count){v.left=0;v.right=1;}
        let meta=Metadata{session:7,generation:4,revision:1,radio:0,available:u16::MAX,layout,catalog:caps.catalog(0).unwrap(),modes:None,names,settings};
        let mut ui=live::Controller::new();ui.observe(view);ui.observe_layout(Some(meta));
        for key in [1,5,2,2,2]{ui.input(key,true);}
        ui
    };
    let mut renderer=live::Renderer::new();let mut fb=Fb::with_size(240,240);
    let mut paint=|ui:&live::Controller,name:&str|{
        let frame=ui.graphics(true,471552,1);let update=renderer.plan(&frame);live::paint(&frame,update,&mut Checked(&mut fb)).unwrap();
        let mut full=Fb::with_size(240,240);live::paint(&frame,live::Update::Full,&mut Checked(&mut full)).unwrap();assert_eq!(fb.pixels(),full.pixels(),"native repaint {name}");write_png(out,name,&fb);
    };
    let mut ui=make(2);for key in [5,5]{ui.input(key,true);}paint(&ui,"native_mix_controls");
    for key in [2,2,2,2,2,2,2]{ui.input(key,true);}paint(&ui,"native_mix_controls_scrolled");
    let mut ui=make(1);for key in [5,2,5,2,5,5]{ui.input(key,true);}
    assert!(ui.graphics(true,0,0).child.is_some_and(|c|c.staged));
    for key in [2,2,4]{assert!(ui.input(key,true).is_none());}paint(&ui,"native_new_mix_settings");
    ui.input(7,true);ui.input(7,true);let request=ui.take_layout_request().unwrap();
    assert_eq!(request.definitions.len(),1);assert_eq!(request.definitions[0].after.settings.gain,5);
    let mut ui=make(2);paint(&ui,"native_radio");ui.input(5,true);assert!(ui.graphics(true,0,0).mixes.is_some());paint(&ui,"native_full");
    for key in [0x85,2]{ui.input(key,true);}paint(&ui,"native_reorder");ui.input(5,true);ui.input(7,true);
    let request=ui.take_layout_request().unwrap();caps.profile(&request.layout).unwrap();paint(&ui,"native_saving");
    let mut ui=make(2);for key in [5,5,2,2,2,2,2,5]{ui.input(key,true);}paint(&ui,"native_inactive");
    let mut ui=make(2);for key in [5,5,2,2,2,2,5]{ui.input(key,true);}paint(&ui,"native_mono_format");for key in [1,5,7]{ui.input(key,true);}paint(&ui,"native_mono");
    assert_eq!(ui.graphics(true,0,0).mixes.as_ref().unwrap().draft().layout().entries[0].width,EditWidth::Mono);
    let base=make(2).graphics(true,471552,1).observed.view;
    for (width,name) in [(PanelWidth::Mono,"native_mono_inputs"),(PanelWidth::Stereo,"native_stereo_inputs")] {
        let mut v=base.clone();v.mixes[0]=width;v.slots.push(osrf_panel::rack::Slot{name:"Analog".try_into().unwrap(),first:0,channels:2,lock:None}).unwrap();
        let mut ui=live::Controller::new();ui.observe(v);ui.input(5,true);paint(&ui,name);
    }
    let mut ui=make(1);ui.input(5,true);paint(&ui,"native_room");for key in [2,5]{ui.input(key,true);}paint(&ui,"native_add_format");for key in [2,5]{ui.input(key,true);}paint(&ui,"native_added");
    assert_eq!(ui.graphics(true,0,0).mixes.as_ref().unwrap().draft().layout().entries.len(),2);
}


fn mode_controller_previews(out: &Path) {
    use osrf_mix_layout::{Admission,Draft,Layout,Mix as Entry,Width as EditWidth};
    use osrf_panel::design::modes::{Choice,Controller,Event};
    // Controller-only previews use exact registered radio budgets; they do not
    // require the host firmware's ten-bit engine to be enabled in this tool.
    let mut caps=osrf_panel::mode_catalog::Catalog::new(303).unwrap();
    for (id,mode) in [(0,&osrf_link_mode::STANDARD),(5,&osrf_link_mode::HIGH_QUALITY)] {
        caps.add_choice(id,mode.label).unwrap();
        for (_,widths) in osrf_link_mode::layouts::offered(mode,&osrf_link_mode::radio::SI4463_DUAL_1M) {
            caps.insert(id,osrf_mix_layout::Row{count:widths.len() as u8,stereo_mask:widths.iter().enumerate().fold(0,|mask,(i,w)|mask|if *w==osrf_link_mode::Width::Stereo{1<<i}else{0}),used:mode.bits_per_block(widths)-osrf_link_mode::BLOCK_HEADER_BITS}).unwrap();
        }
    }
    let choices=vec![Choice{id:0,name:"Standard"},Choice{id:5,name:"High quality"}];
    let layout=Layout {mode:0,entries:(0..4).map(|id|Entry{id,width:EditWidth::Mono,active:true}).collect()};
    let make=||Controller::new(Draft::new(0,7,layout.clone(),u16::MAX,&caps).unwrap(),&choices).unwrap();
    let mut names=[[b' ';8];16];
    for (i,name) in names.iter_mut().enumerate() {*name=osrf_link_mode::label::pad(&format!("Mix {}",i+1)).unwrap();}
    let paint=|ui:&Controller,name:&str|{
        let mut fb=Fb::with_size(240,240);ui.paint(&mut Checked(&mut fb),&choices,&names,&caps).unwrap();write_png(out,name,&fb);
    };
    let mut ui=make();paint(&ui,"mode_controller_list");
    for k in [2,5] {ui.input(k,&choices,&caps).unwrap();}paint(&ui,"mode_controller_confirm");
    ui.input(4,&choices,&caps).unwrap();paint(&ui,"mode_controller_confirm_yes");
    ui.input(5,&choices,&caps).unwrap();paint(&ui,"mode_controller_changed");
    let Some(Event::Save(request))=ui.input(7,&choices,&caps).unwrap() else {panic!("mode save missing")};
    caps.usage(request.layout.mode,&request.layout.entries).unwrap();assert!(request.confirm_deactivation);
    assert!(request.layout.entries.iter().any(|m|!m.active));paint(&ui,"mode_controller_saving");
    ui.failed(osrf_mix_layout::Error::Unverified);paint(&ui,"mode_controller_uncertain");
    assert_eq!(ui.input(7,&choices,&caps).unwrap(),None);
    assert_eq!(ui.observe(8,&request.layout),Some(Event::Closed));
    let mut ui=make();ui.observe(8,&layout);paint(&ui,"mode_controller_stale");
    save(out,"mode_controller_overflow_page",Screen::Confirm {mode:"Example: many mixes",inactive:&["Mix 1","Mix 2","Mix 3","Mix 4","Mix 5","Mix 6","Mix 7","Mix 8","Mix 9"],first:4,confirm_selected:false});
}


fn native_mode_previews(out:&Path) {
    use osrf_app_audio_link::layout::Caps;
    use osrf_mix_layout::{Layout,Mix as Entry,Width as EditWidth};
    use osrf_panel::{design::live,rack::{View,Width as PanelWidth,Radio as PanelRadio},layouts::Metadata};
    #[cfg(not(feature="hq"))]
    let configured=&[&osrf_link_mode::STANDARD,&osrf_link_mode::CLEAR,&osrf_link_mode::DIRECT,&osrf_link_mode::LOW_LATENCY,&osrf_link_mode::RANGE][..];
    #[cfg(feature="hq")]
    let configured=&[&osrf_link_mode::STANDARD,&osrf_link_mode::CLEAR,&osrf_link_mode::DIRECT,&osrf_link_mode::LOW_LATENCY,&osrf_link_mode::RANGE,&osrf_link_mode::HIGH_QUALITY,&osrf_link_mode::MAX_QUALITY][..];
    let caps=Caps {modes:configured,payload_bytes:38,in_band:true,fixed:None,mixed_width:false};
    let modes=|current| {
        let mut modes=osrf_panel::mode_catalog::Catalog::new(303).unwrap();
        for m in caps.modes {modes.add_choice(osrf_link_mode::menu_index(m).unwrap(),m.label).unwrap();}
        for m in caps.modes {
            let id=osrf_link_mode::menu_index(m).unwrap();
            if id!=current {for row in caps.catalog(id).unwrap().rows(){modes.insert(id,*row).unwrap();}}
        }
        modes
    };
    let make=|count,stereo| {
        let mut view=View::empty();view.master_supported=true;view.name_supported=true;
        let mut layout=Layout{mode:0,entries:Default::default()};let mut names=[[b' ';8];16];
        for i in 0..count {
            names[i]=osrf_link_mode::label::pad(if i==0{"Mix 69"}else{["","Mix B","Mix C","Mix D"][i]}).unwrap();
            view.mixes.push(if stereo{PanelWidth::Stereo}else{PanelWidth::Mono}).unwrap();view.mix_ids[i]=i as u8+1;view.labels[i]=names[i];view.routes[i]=(0,1);
            layout.entries.push(Entry{id:i as u8,width:if stereo{EditWidth::Stereo}else{EditWidth::Mono},active:true}).unwrap();
        }
        let mut radio=PanelRadio::new(0,count as u8,471552);radio.profile.push_str("standard").unwrap();radio.frequency_editable=true;view.radios.push(radio).unwrap();
        let meta=Metadata{session:7,generation:4,revision:1,radio:0,available:u16::MAX,catalog:caps.catalog(0).unwrap(),modes:Some(modes(0)),layout,names,settings:[osrf_mix_layout::Settings::SILENT;16]};
        let mut ui=live::Controller::new();ui.observe(view);ui.observe_layout(Some(meta));
        for key in [1,5,2]{ui.input(key,true);}ui
    };
    let mut renderer=live::Renderer::new();let mut fb=Fb::with_size(240,240);
    let mut paint=|ui:&live::Controller,name:&str|{
        let frame=ui.graphics(true,471552,1);let update=renderer.plan(&frame);live::paint(&frame,update,&mut Checked(&mut fb)).unwrap();
        let mut full=Fb::with_size(240,240);live::paint(&frame,live::Update::Full,&mut Checked(&mut full)).unwrap();assert_eq!(fb.pixels(),full.pixels(),"mode repaint {name}");write_png(out,name,&fb);
    };
    let apply=|ui:&mut live::Controller,request:osrf_mix_layout::Request| {
        caps.profile(&request.layout).unwrap();
        let frame=ui.graphics(true,471552,1);let mut meta=frame.layout.unwrap();
        let mut target=osrf_panel::layouts::Target::new();target.metadata=Some(meta.clone());
        target.queue(request.clone(),7,4,5).unwrap();
        meta.layout=request.layout;meta.revision+=1;meta.generation+=1;
        meta.catalog=caps.catalog(meta.layout.mode).unwrap();meta.modes=Some(modes(meta.layout.mode));
        let meta=Metadata::decode(&meta.encode().unwrap()).unwrap();
        let mut view=frame.observed.view;view.mixes.clear();view.radios[0].count=0;
        view.radios[0].profile.clear();view.radios[0].profile.push_str(osrf_link_mode::MENU[meta.layout.mode as usize].name).unwrap();
        for m in meta.layout.entries.iter().filter(|m|m.active) {
            let pos=view.mixes.len();view.mixes.push(if m.width==EditWidth::Stereo{PanelWidth::Stereo}else{PanelWidth::Mono}).unwrap();view.mix_ids[pos]=m.id+1;view.labels[pos]=meta.names[m.id as usize];view.radios[0].count+=1;
        }
        ui.observe(view);ui.observe_layout(Some(meta));assert!(!ui.layout_awaiting());
    };
    let mut ui=make(2,true);paint(&ui,"native_mode_radio");ui.input(5,true);paint(&ui,"native_mode_list");
    for key in [2,5]{ui.input(key,true);}paint(&ui,"native_mode_clear");
    ui.input(7,true);let request=ui.take_layout_request().unwrap();assert_eq!(request.layout.mode,4);assert!(!request.confirm_deactivation);paint(&ui,"native_mode_saving");apply(&mut ui,request);paint(&ui,"native_mode_applied");
    // Low latency now retains all four mono mixes; no overflow popup.
    let mut ui=make(4,false);for key in [5,2,2,2,5]{ui.input(key,true);}paint(&ui,"native_mode_overflow");
    paint(&ui,"native_mode_inactive");ui.input(7,true);let request=ui.take_layout_request().unwrap();assert!(!request.confirm_deactivation);assert_eq!(request.layout.entries.iter().filter(|m|m.active).count(),4);apply(&mut ui,request);
    for key in [2,2,5]{ui.input(key,true);}assert!(ui.graphics(true,471552,1).mixes.is_some());paint(&ui,"native_mode_retained");
    #[cfg(feature="hq")]
    {
        let hq_out=out.join("hq");std::fs::create_dir_all(&hq_out).unwrap();
        let mut ui=make(2,true);
        for key in [2,2,5,5,2,2,2,2,5,1,5,7]{ui.input(key,true);}
        assert_eq!(osrf_mix_layout::capacity_units(&ui.graphics(true,471552,1).mixes.as_ref().unwrap().draft().layout().entries),3);
        paint(&ui,"hq/standard_three_units");
        let mut ui=make(4,false);for key in [5,2,2,2,5,7]{ui.input(key,true);}
        let request=ui.take_layout_request().unwrap();assert_eq!(request.layout.mode,1);assert!(!request.confirm_deactivation);
        assert_eq!(request.layout.entries.iter().filter(|m|m.active).count(),4);
        apply(&mut ui,request);for key in [2,2,5]{ui.input(key,true);}paint(&ui,"hq/low_four_mono");

        let mut ui=make(2,true);ui.input(5,true);
        for _ in 0..5 {ui.input(2,true);}
        paint(&ui,"hq/hq_choices");ui.input(5,true);paint(&ui,"hq/hq_overflow");
        for key in [4,5]{ui.input(key,true);}paint(&ui,"hq/hq_selected");
        ui.input(7,true);let request=ui.take_layout_request().unwrap();
        assert_eq!(request.layout.mode,5);assert!(request.confirm_deactivation);
        apply(&mut ui,request);paint(&ui,"hq/hq_applied");
        for key in [2,2,5]{ui.input(key,true);}paint(&ui,"hq/hq_retained");
        let mut ui=make(2,false);ui.input(5,true);
        for _ in 0..6 {ui.input(2,true);}
        paint(&ui,"hq/max_choices");ui.input(5,true);paint(&ui,"hq/max_mono_selected");
        ui.input(7,true);let request=ui.take_layout_request().unwrap();
        assert_eq!(request.layout.mode,6);assert!(!request.confirm_deactivation);
        let p=caps.profile(&request.layout).unwrap();assert_eq!(p.mode.id,7);
        assert_eq!(p.mode.bits_per_block(p.layout)-osrf_link_mode::BLOCK_HEADER_BITS,303);
        apply(&mut ui,request);for key in [2,2,5]{ui.input(key,true);}paint(&ui,"hq/max_two_mono");
        let mut ui=make(1,true);ui.input(5,true);
        for _ in 0..6 {ui.input(2,true);}ui.input(5,true);ui.input(7,true);
        let request=ui.take_layout_request().unwrap();assert!(!request.confirm_deactivation);
        apply(&mut ui,request);for key in [2,2,5]{ui.input(key,true);}paint(&ui,"hq/max_one_stereo");
        gallery::write_catalog(&hq_out,"High and Max quality — native UI candidate",
            "Actual live controller, seven negotiated choices and native 1 Mb/s admission. High quality: 528 kb/s stereo / 264 kb/s mono. Max quality: 768 kb/s stereo / new 384 kb/s mono candidate. Readback is simulated through the real metadata/request boundary. Segmented bars count mono as one unit and stereo as two; inactive definitions consume none. Low latency now fits four mono. Software previews only: no flash, listening or real-time board qualification yet.",&[
            ("Operator-selected modes","hq-modes.png",&[
                ("standard_three_units","One mono plus one stereo","3 of 4 units; one free"),
                ("low_four_mono","Low latency: four mono","4 of 4 units; no overflow confirmation"),
                ("hq_choices","High quality selected","Scrollable list; previous menu indices preserved"),
                ("hq_overflow","Confirm overflow","Two stereo mixes exceed 1 Mb/s; Cancel is default"),
                ("hq_selected","Keep overflow inactive","Back saves the complete change"),
                ("hq_applied","High quality observed","Waits for newer authoritative readback"),
                ("hq_retained","Inactive mix retained","Same stable ID; settings stay saved"),
                ("max_choices","Max quality selected","Stereo and mono supported"),
                ("max_mono_selected","Two mono: no overflow","No unnecessary confirmation"),
                ("max_two_mono","Two Max quality mono","2 of 2 units; Add hidden"),
                ("max_one_stereo","One Max quality stereo","2 of 2 units; full stereo capacity")])]);
    }
}
