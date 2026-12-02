// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exact Pico renderer with simulated state. No hardware/network access.
use osrf_driver_display_st7789::FramebufferN;
use osrf_panel::{
    graphics::{self, Frame, Region},
    rack::{Radio, Slot, Ui, View, Width},
};
use std::path::{Path, PathBuf};
mod gallery;
type Fb = FramebufferN<57600>;
fn view(n: usize) -> View {
    let mut v = View::empty();
    v.master_supported = true;
    v.name_supported = true;
    for (name, first, channels) in [("Analog 1", 0, 2), ("AES50 B", 2, 16)] {
        v.slots
            .push(Slot {
                name: name.try_into().unwrap(),
                first,
                channels,
                lock: None,
            })
            .unwrap();
    }
    for i in 0..n {
        v.mixes
            .push(if i % 3 == 2 {
                Width::Mono
            } else {
                Width::Stereo
            })
            .unwrap();
        let name = [
            "Vocals", "Gtr", "Bass", "Drums", "Keys", "Click", "Band", "Spare",
        ][i % 8];
        v.mix_ids[i] = i as u8 + 1;
        v.labels[i][..name.len()].copy_from_slice(name.as_bytes());
        v.routes[i] = (i as u8 * 2, i as u8 * 2 + 1);
    }
    for (i, v) in v.levels.iter_mut().enumerate() {
        *v = [72, 61, 94, 82, 40, 32, 98, 65][i % 8];
    }
    v
}
fn png(path: &Path, fb: &Fb) {
    let f = std::fs::File::create(path).unwrap();
    let mut p = png::Encoder::new(std::io::BufWriter::new(f), 240, 240);
    p.set_color(png::ColorType::Rgb);
    p.set_depth(png::BitDepth::Eight);
    let mut writer = p.write_header().unwrap();
    let mut data = Vec::with_capacity(240 * 240 * 3);
    for &p in fb.pixels() {
        let (r, g, b) = (
            ((p >> 11) & 31) as u8,
            ((p >> 5) & 63) as u8,
            (p & 31) as u8,
        );
        data.extend_from_slice(&[r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]);
    }
    writer.write_image_data(&data).unwrap();
}
fn save(out: &Path, name: &str, frame: Frame) {
    let mut fb = Fb::with_size(240, 240);
    graphics::paint(&frame, Region::Full, &mut fb).unwrap();
    let path = out.join(format!("{name}.png"));
    png(&path, &fb);
    println!("{}", path.display());
}
fn verify_frames(frames: Vec<Frame>) {
    let mut renderer = graphics::Renderer::new();
    let mut fb = Fb::with_size(240, 240);
    for (index, frame) in frames.into_iter().enumerate() {
        for part in renderer.plan(&frame) {
            graphics::paint(&frame, part, &mut fb).unwrap();
        }
        let mut full = Fb::with_size(240, 240);
        graphics::paint(&frame, Region::Full, &mut full).unwrap();
        if fb.pixels() != full.pixels() {
            let pixel = fb
                .pixels()
                .iter()
                .zip(full.pixels())
                .position(|(a, b)| a != b)
                .unwrap();
            panic!(
                "incremental mismatch frame {index} pixel {},{}",
                pixel % 240,
                pixel / 240
            );
        }
    }
}
fn main() {
    let out = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/panel-preview"));
    std::fs::create_dir_all(&out).unwrap();
    let mut u = Ui::new();
    u.observe(view(8));
    let mut frames = vec![u.graphics(true, 471552, 1)];
    for key in [0x89, 5] {
        u.input(key, true);
        frames.push(u.graphics(true, 471552, 1));
    }
    save(&out, "mix_settings", u.graphics(true, 471552, 1));
    u.input(1, true);
    frames.push(u.graphics(true, 471552, 1));
    save(&out, "settings_wrap_bottom", u.graphics(true, 471552, 1));
    u.input(2, true);
    frames.push(u.graphics(true, 471552, 1));
    u.input(5, true);
    frames.push(u.graphics(true, 471552, 1));
    save(&out, "mix_name", u.graphics(true, 471552, 1));
    for key in [
        4, 4, 4, 4, 4, 4, 5, 4, 4, 4, 4, 4, 4, 4, 2, 2, 2, 2, 2, 2, 5,
    ] {
        u.input(key, true);
        frames.push(u.graphics(true, 471552, 1));
    }
    save(&out, "mix_name_pending", u.graphics(true, 471552, 1));
    let osrf_panel::rack::Command::Rename { mix, name } = u.input(6, true).unwrap() else {
        panic!("rename");
    };
    u.submitted(true);
    frames.push(u.graphics(true, 471552, 1));
    save(&out, "mix_name_applying", u.graphics(true, 471552, 1));
    let mut renamed = u.view.clone();
    renamed.labels[mix as usize] = name;
    u.observe(renamed);
    frames.push(u.graphics(true, 471552, 1));
    save(&out, "mix_name_applied", u.graphics(true, 471552, 1));
    for key in [7, 2, 5] {
        u.input(key, true);
        frames.push(u.graphics(true, 471552, 1));
    }
    save(&out, "source_pairs", u.graphics(true, 471552, 1));
    save(&out, "source_controls_offline", u.graphics(true, 471552, 2));
    for key in [2, 2, 2, 4, 5] {
        u.input(key, true);
        frames.push(u.graphics(true, 471552, 1));
    }
    save(&out, "split_left", u.graphics(true, 471552, 1));
    for key in [4, 5] {
        u.input(key, true);
        frames.push(u.graphics(true, 471552, 1));
    }
    save(&out, "split_right", u.graphics(true, 471552, 1));
    // Meter-only updates leave the picker labels/cursor untouched.
    let mut renderer = graphics::Renderer::new();
    let a = u.graphics(true, 471552, 1);
    renderer.plan(&a);
    let mut b = a.clone();
    b.view.levels[0] = 100;
    assert_eq!(renderer.plan(&b).as_slice(), &[Region::PickerMeters]);
    assert!(renderer.plan(&b).is_empty());
    frames.push(b);
    for key in [7, 2, 3, 2, 4, 2, 2] {
        u.input(key, true);
        frames.push(u.graphics(true, 471552, 1));
    }
    save(&out, "mix_settings_pending", u.graphics(true, 471552, 1));
    assert!(u.input(5, true).is_some());
    u.submitted(true);
    frames.push(u.graphics(true, 471552, 1));
    save(&out, "mix_settings_waiting", u.graphics(true, 471552, 1));
    u.timed_out();
    frames.push(u.graphics(true, 471552, 1));
    save(&out, "mix_settings_unverified", u.graphics(true, 471552, 1));
    u.submitted(true);
    let frame = u.graphics(true, 471552, 1);
    let mut applied = u.view.clone();
    applied.routes[0] = frame.draft;
    applied.masters[0] = frame.master;
    u.observe(applied);
    frames.push(u.graphics(true, 471552, 1));
    save(&out, "mix_settings_applied", u.graphics(true, 471552, 1));
    for key in [4, 4, 1, 2, 3, 1, 0x85] {
        u.input(key, true);
        frames.push(u.graphics(true, 471552, 1));
    }
    frames.push(u.graphics(false, 471552, 2));
    u.disconnect();
    frames.push(u.graphics(true, 471552, 1));
    verify_frames(frames);
    // Continuous zones and truly black empty tracks/page.
    let mut f = u.graphics(true, 471552, 1);
    f.view.routes[0] = (0, 1);
    f.view.levels[0] = 100;
    let mut fb = Fb::with_size(240, 240);
    graphics::paint(&f, Region::Full, &mut fb).unwrap();
    let r = graphics::bounds(&f, Region::Meters(0));
    let row = r.top_left.y as usize * 240 + r.top_left.x as usize;
    assert!(fb.pixels()[row..row + r.size.width as usize]
        .iter()
        .all(|&p| p != 0));
    f.view.levels[0] = 0;
    graphics::paint(&f, Region::Full, &mut fb).unwrap();
    assert!(fb.pixels()[row..row + r.size.width as usize]
        .iter()
        .all(|&p| p == 0));
    assert_eq!(fb.pixels()[190 * 240], 0);
    save(&out, "mixes_live", u.graphics(true, 471552, 1));
    for n in [1, 2, 3, 4, 5, 8, 16] {
        let mut u = Ui::new();
        u.observe(view(n));
        save(&out, &format!("mixes_{n}"), u.graphics(true, 471552, 1));
        u.input(1, true);
        save(&out, &format!("home_wrap_{n}"), u.graphics(true, 471552, 1));
    }
    for (a, b) in [(2, 2), (3, 2), (8, 8)] {
        let mut v = view(a + b);
        for (first, count, khz) in [(0, a, 471552), (a, b, 486912)] {
            let mut r = Radio::new(first as u8, count as u8, khz);
            r.frequency_editable = true;
            r.min_khz = 471000;
            r.max_khz = 607000;
            r.step_khz = 25;
            r.group.push_str("G1").unwrap();
            r.channel = Some(if first == 0 { 1 } else { 2 });
            r.profile.push_str("Standard").unwrap();
            v.radios.push(r).unwrap();
        }
        let mut ui = Ui::with_show_lock(false);
        ui.observe(v);
        let mut frames = vec![ui.graphics(true, 471552, 1)];
        save(&out, &format!("two_radios_{a}_{b}"), frames[0].clone());
        ui.input(1, true);
        frames.push(ui.graphics(true, 471552, 1));
        save(
            &out,
            &format!("radio_header_{a}_{b}"),
            frames.last().unwrap().clone(),
        );
        for key in [4, 5] {
            ui.input(key, true);
            frames.push(ui.graphics(true, 471552, 1));
        }
        save(
            &out,
            &format!("radio_observed_{a}_{b}"),
            ui.graphics(true, 471552, 1),
        );
        ui.input(4, true);
        frames.push(ui.graphics(true, 471552, 1));
        save(
            &out,
            &format!("radio_settings_{a}_{b}"),
            frames.last().unwrap().clone(),
        );
        let command = ui.input(6, true).unwrap();
        assert!(matches!(
            command,
            osrf_panel::rack::Command::Frequency { radio: 1, .. }
        ));
        ui.submitted(true);
        frames.push(ui.graphics(true, 471552, 1));
        save(
            &out,
            &format!("radio_applying_{a}_{b}"),
            ui.graphics(true, 471552, 1),
        );
        let mut readback = ui.view.clone();
        readback.radios[1].khz += 25;
        readback.radios[1].group.clear();
        readback.radios[1].channel = None;
        ui.observe(readback);
        frames.push(ui.graphics(true, 471552, 1));
        save(
            &out,
            &format!("radio_applied_{a}_{b}"),
            ui.graphics(true, 471552, 1),
        );
        for key in [7, 2, 4, 2, 3, 1, 1, 4, 5, 7, 0x85] {
            ui.input(key, true);
            frames.push(ui.graphics(true, 471552, 1));
        }
        // Every meter changes at once, including the last mix; planner must not drop dirty regions.
        let mut f = ui.graphics(true, 471552, 1);
        f.view.levels.fill(100);
        frames.push(f);
        verify_frames(frames);
    }
    let mut locked = Ui::with_show_lock(true);
    locked.observe(view(4));
    save(&out, "optional_show_lock", locked.graphics(true, 471552, 1));
    let mut mono = Ui::new();
    mono.observe(view(4));
    mono.input(2, true);
    mono.input(5, true);
    save(&out, "mono_settings", mono.graphics(true, 471552, 1));
    mono.input(2, true);
    mono.input(5, true);
    save(&out, "mono_sources", mono.graphics(true, 471552, 1));
    save(&out, "waiting_for_rack", u.graphics(false, 471552, 1));
    gallery::write(&out);
    println!("Incremental/full pixels, picker meter-only updates and continuous/black meter checks passed");
}
