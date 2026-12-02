// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![no_main]

//! Pico 2 pack UI without a link: brings the 2.0″ panel up, draws the
//! pack's Idle screen with a made-up status (keyed to a rack, two
//! labelled mixes, RSSI on both branches), and lets the joystick walk
//! the menus.  Every command the UI emits is logged.  What to check on
//! the bench: the panel shows the screen the right way up and edge to
//! edge (else `display::GEOMETRY`), every joystick direction registers,
//! and a redraw takes a few ms (the flush is one DMA burst per row).

use embassy_executor::Spawner;
use embassy_futures::select::{select, Either};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Ticker};
use osrf_board_pico2 as board;
use osrf_driver_display_st7789::Framebuffer320x240;
use osrf_driver_input_joystick5way::JoystickEvent;
use osrf_ui::render::Renderer;
use osrf_ui::{AboutData, KeyStore, LinkStatus, Role, Settings, UiState, WidgetList};

use defmt_rtt as _;
use panic_probe as _;

/// 150 KB: lives in BSS, not on the task stack.
static mut FRAMEBUFFER: Framebuffer320x240 = Framebuffer320x240::new_320x240();
static EVENTS: Channel<CriticalSectionRawMutex, JoystickEvent, 8> = Channel::new();

#[embassy_executor::task]
async fn joystick_task(mut js: board::display::Joystick) {
    loop {
        let ev = js.next_event().await;
        EVENTS.send(ev).await;
    }
}

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let r = board::resources_pack();
    defmt::info!("pack UI — Pico 2, 2.0\" ST7789 320x240");
    let board::PackResources {
        mut display,
        mut backlight,
        joystick,
        ..
    } = r;
    display.init().await;

    // SAFETY: the only borrow of FRAMEBUFFER.
    let fb: &'static mut Framebuffer320x240 = unsafe { &mut *core::ptr::addr_of_mut!(FRAMEBUFFER) };
    let mut renderer = Renderer::new();
    let mut widgets: WidgetList = WidgetList::new();
    let mut state = UiState::with_role_bands(Role::Pack, &[], "Pack UI test");
    let mut settings = Settings::default();
    let keys = KeyStore::new();
    let status = LinkStatus::default();
    let about = AboutData {
        firmware_version: concat!("v", env!("CARGO_PKG_VERSION")),
        git_hash: "",
        session_id: 0x5EED,
        last_panic: None,
    };
    // A believable pack status so the screens have something to show.
    state.audio.keyed = true;
    state.audio.rack_fp = Some(0x00AB_CDEF);
    state.audio.mode = osrf_link_mode::id(&osrf_link_mode::STANDARD);
    state.audio.layout = osrf_link_mode::layouts::id(&osrf_link_mode::DUAL_STEREO).unwrap_or(0);
    state.audio.labels[0][..5].copy_from_slice(b"Vox A");
    state.audio.labels[1][..4].copy_from_slice(b"Band");
    state.audio.rssi_dbm = [Some(-61), Some(-67)];
    state.audio.latency_us = osrf_link_mode::STANDARD.latency_us();

    osrf_ui::build_screen(&mut state, &settings, &keys, &status, &about, &mut widgets);
    let _ = renderer.render(&widgets, &state.scan, fb);
    display.flush(fb).await;
    backlight.set_high();
    defmt::info!("pack UI ready; joystick: up 16, down 27, left 2, right 3, centre 28");

    spawner.spawn(joystick_task(joystick).unwrap());
    let mut tick = Ticker::every(Duration::from_secs(1));
    let mut secs = 0u32;
    loop {
        match select(EVENTS.receive(), tick.next()).await {
            Either::First(ev) => {
                defmt::info!("joystick: {:?}", ev);
                if let Some(cmd) = state.handle_event(&mut settings, &keys, ev) {
                    defmt::info!("ui command: {:?}", cmd);
                }
            }
            Either::Second(()) => {
                // Wiggle the status so the idle screen visibly updates.
                secs = secs.wrapping_add(1);
                state.audio.concealed_per_s = (secs % 5) as u16;
                state.audio.rssi_dbm[0] = Some(-61 - (secs % 4) as i8);
            }
        }
        osrf_ui::build_screen(&mut state, &settings, &keys, &status, &about, &mut widgets);
        let _ = renderer.render(&widgets, &state.scan, fb);
        display.flush(fb).await;
    }
}
