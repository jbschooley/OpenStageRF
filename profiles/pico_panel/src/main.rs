// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![no_main]
use core::cell::RefCell;
use embassy_executor::Spawner;
use embassy_sync::{
    blocking_mutex::{raw::CriticalSectionRawMutex, Mutex},
    channel::Channel,
    signal::Signal,
};
use embassy_time::{with_timeout, Duration, Instant, Ticker};
use embedded_graphics::{
    mono_font::{ascii::FONT_9X18, MonoTextStyle},
    pixelcolor::{raw::RawU16, Rgb565},
    prelude::*,
    primitives::{PrimitiveStyle, Rectangle},
    text::{Baseline, Text},
};
use osrf_board_pico_panel::{self as board, BusCommand};
use osrf_driver_display_st7789::FramebufferN;
use osrf_panel::{
    design::live::Controller as Ui,
    state::{Target, ACCEPTED, BUSY, STALE},
    Page, ROWS,
};
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {
        cortex_m::asm::wfi();
    }
}

enum DisplayFrame {
    Legacy(Page),
    Native(osrf_panel::design::live::Frame),
}
/// This app's build number: `OSRF_PANEL_BUILD`, else the git commit count (build.rs).
const BUILD: u32 = parse_num(env!("OSRF_PANEL_BUILD_NUM"));

const fn parse_num(s: &str) -> u32 {
    let b = s.as_bytes();
    let mut v = 0u32;
    let mut i = 0;
    while i < b.len() {
        assert!(b[i].is_ascii_digit(), "a version field is not a number");
        v = v * 10 + (b[i] - b'0') as u32;
        i += 1;
    }
    v
}

/// The version where the package tool finds it in the app (`tools/osrf_pkg.py` reads the panel
/// entry's version from here, as the rack image's `pkg.rs` `VERSION_RECORD`): `OSRFVER1`,
/// major, minor, patch (u16 LE), 0 (u16), build (u32 LE).
#[used]
#[link_section = ".rodata.osrf_version"]
static VERSION_RECORD: [u8; 20] = {
    let f = [
        parse_num(env!("CARGO_PKG_VERSION_MAJOR")) as u16,
        parse_num(env!("CARGO_PKG_VERSION_MINOR")) as u16,
        parse_num(env!("CARGO_PKG_VERSION_PATCH")) as u16,
        0,
    ];
    let m = *b"OSRFVER1";
    let b = BUILD.to_le_bytes();
    let mut r = [0u8; 20];
    let mut i = 0;
    while i < 8 {
        r[i] = m[i];
        i += 1;
    }
    let mut k = 0;
    while k < 4 {
        let x = f[k].to_le_bytes();
        r[8 + 2 * k] = x[0];
        r[9 + 2 * k] = x[1];
        k += 1;
    }
    let mut k = 0;
    while k < 4 {
        r[16 + k] = b[k];
        k += 1;
    }
    r
};

static FRAMES: Signal<CriticalSectionRawMutex, DisplayFrame> = Signal::new();
static INPUTS: Channel<CriticalSectionRawMutex, (u8, u32), 16> = Channel::new();
static MODEL: Mutex<CriticalSectionRawMutex, RefCell<Target>> =
    Mutex::new(RefCell::new(Target::new()));
static mut FRAMEBUFFER: FramebufferN<57600> = FramebufferN::with_size(0, 0);
fn now() -> u32 {
    Instant::now().as_millis() as u32
}

#[embassy_executor::task]
async fn render(mut display: board::Display, mut backlight: board::Backlight) {
    display.init().await;
    // SAFETY: only the render task borrows the static framebuffer, once.
    let fb = unsafe { &mut *core::ptr::addr_of_mut!(FRAMEBUFFER) };
    fb.set_size(240, 240);
    let mut previous: Option<Page> = None;
    let mut renderer = osrf_panel::design::live::Renderer::new();
    let mut native = false;
    loop {
        let frame = FRAMES.wait().await;
        let page = match frame {
            DisplayFrame::Native(frame) => {
                if !native {
                    renderer = osrf_panel::design::live::Renderer::new();
                    previous = None;
                }
                native = true;
                let update = renderer.plan(&frame);
                if update != osrf_panel::design::live::Update::None {
                    let _ = osrf_panel::design::live::paint(&frame, update, fb);
                    display.flush(fb).await;
                }
                backlight.turn_on();
                continue;
            }
            DisplayFrame::Legacy(page) => {
                if native {
                    previous = None;
                }
                native = false;
                page
            }
        };
        let first = previous.is_none();
        if first {
            let _ = fb.clear(Rgb565::BLACK);
        }
        for row in 0..ROWS {
            if previous
                .as_ref()
                .is_some_and(|old| old.row(row) == page.row(row))
            {
                continue;
            }
            if !first {
                let _ = Rectangle::new(Point::new(0, row as i32 * 19 + 4), Size::new(240, 19))
                    .into_styled(PrimitiveStyle::with_fill(Rgb565::BLACK))
                    .draw(fb);
            }
            let (color, text) = page.row(row);
            let style = MonoTextStyle::new(&FONT_9X18, Rgb565::from(RawU16::new(color)));
            let _ = Text::with_baseline(
                text,
                Point::new(4, row as i32 * 19 + 4),
                style,
                Baseline::Top,
            )
            .draw(fb);
            // Separate dirty rows keep a change at the top and bottom from forcing
            // a full-screen SPI transfer. Local input continues during DMA waits.
            if !first {
                display.flush(fb).await;
            }
        }
        if first {
            display.flush(fb).await;
        }
        backlight.turn_on();
        previous = Some(page);
    }
}

#[embassy_executor::task]
async fn input(keys: board::Keys) {
    let mut tick = Ticker::every(Duration::from_millis(10));
    let mut stable = [false; 9];
    let mut samples = [0u8; 9];
    let mut held = [0u32; 9];
    let mut long = [false; 9];
    // X held for the system RF switch (osrf_panel::system::RF_HOLD_MS), once a hold
    let mut rf_hold = false;
    loop {
        tick.next().await;
        for i in 0..9 {
            let down = keys[i].is_low();
            if down != stable[i] {
                samples[i] += 1;
                if samples[i] >= 3 {
                    stable[i] = down;
                    samples[i] = 0;
                    if down {
                        held[i] = now();
                        long[i] = false;
                        if i == 7 {
                            rf_hold = false;
                        }
                        if i != 4 {
                            let _ = INPUTS.try_send((i as u8 + 1, now()));
                        }
                    } else if i == 4 && !long[i] {
                        let _ = INPUTS.try_send((5, now()));
                    }
                }
            } else {
                samples[i] = 0;
            }
            if down
                && stable[i]
                && !long[i]
                && now().wrapping_sub(held[i]) >= if i == 4 { 1000 } else { 700 }
            {
                long[i] = true;
                let _ = INPUTS.try_send(((i as u8 + 1) | 0x80, now()));
            }
            if i == 7
                && down
                && stable[i]
                && !rf_hold
                && now().wrapping_sub(held[i]) >= osrf_panel::system::RF_HOLD_MS
            {
                rf_hold = true;
                let _ = INPUTS.try_send((osrf_panel::design::live::RF_HOLD_KEY, now()));
            }
        }
    }
}

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    // Resident loader masks/clears all IRQs before the checked vector handoff.
    unsafe {
        cortex_m::interrupt::enable();
    }
    let board::PanelBoard {
        bus,
        mut flash,
        watchdog,
        display,
        backlight,
        interrupt,
        keys,
        boot_request: _,
    } = board::resources();
    // this firmware's identity for the rack (system INFO, configuration schema 11): the crate
    // version, OSRF_PANEL_BUILD at build (0 without it), and the app's SHA-256 prefix and board
    // from the loader's ACTIVE record (the .osp header this app was installed from)
    {
        let mut sha = [0u8; osrf_panel::system::Ident::SHA_BYTES];
        if let Some(h) = osrf_panel::update::header(&mut flash, osrf_panel::update::ACTIVE, board::BOARD) {
            sha.copy_from_slice(&h.bytes[20..20 + osrf_panel::system::Ident::SHA_BYTES]);
        }
        let v = |s: &str| s.parse::<u8>().unwrap_or(0);
        osrf_panel::system::set_own_ident(&osrf_panel::system::Ident {
            major: v(env!("CARGO_PKG_VERSION_MAJOR")),
            minor: v(env!("CARGO_PKG_VERSION_MINOR")),
            patch: v(env!("CARGO_PKG_VERSION_PATCH")),
            build: BUILD,
            board: board::BOARD,
            sha,
        });
    }
    board::bus_spawner().spawn(serve_bus(bus, flash, watchdog).unwrap());
    spawner.spawn(render(display, backlight).unwrap());
    spawner.spawn(input(keys).unwrap());
    spawner.spawn(housekeeping(interrupt).unwrap());
}

#[embassy_executor::task]
async fn serve_bus(
    mut bus: board::Bus,
    mut flash: board::PanelFlash,
    mut watchdog: board::Watchdog,
) {
    let mut packet = [0u8; 32];
    let mut update_info = false;
    loop {
        // listen() keeps a local received-byte count and is not cancellation-safe.
        // Timer/input housekeeping runs independently; never race this future with a ticker.
        match bus.listen(&mut packet).await {
            Ok(command) => {
                match command {
                    BusCommand::Write(n) | BusCommand::WriteRead(n) => {
                        let bytes = &packet[..n];
                        if osrf_panel::update::enter(bytes)
                            && matches!(command, BusCommand::Write(_))
                        {
                            watchdog.set_scratch(0, osrf_panel::update::SCRATCH);
                            // Reset only after a STOP-completed write. Loader, not the UI, writes flash.
                            board::reboot(&mut watchdog);
                        }
                        update_info = bytes == [osrf_panel::update::INFO];
                        let frame = if update_info {
                            None
                        } else {
                            MODEL.lock(|m| {
                                let mut panel = m.borrow_mut();
                                (panel.write(&packet[..n], now()) == Ok(true) && !panel.semantic())
                                    .then_some(panel.wire.page)
                            })
                        };
                        if let Some(frame) = frame {
                            FRAMES.signal(DisplayFrame::Legacy(frame));
                        }
                    }
                    _ => {}
                }
                if matches!(command, BusCommand::Read | BusCommand::WriteRead(_)) {
                    let update_reply;
                    let (reply, len) = MODEL.lock(|m| m.borrow_mut().read(now()));
                    let bytes = if update_info {
                        update_reply =
                            osrf_panel::update::info(&mut flash, board::BOARD, false, 0, 0, 0);
                        &update_reply[..]
                    } else {
                        &reply[..len]
                    };
                    // A cancelled read can hold SDA: always reset the peripheral on timeout/error.
                    if !matches!(
                        with_timeout(Duration::from_millis(25), board::respond(&mut bus, bytes))
                            .await,
                        Ok(Ok(_))
                    ) {
                        bus.reset();
                    }
                }
            }
            Err(_) => {
                bus.reset();
            }
        }
    }
}

fn queue_command(command: osrf_panel::rack::Command, session: u32, generation: u32) -> Option<u16> {
    MODEL.lock(|m| {
        let mut model = m.borrow_mut();
        match command {
            osrf_panel::rack::Command::Frequency { radio, khz } => {
                model.queue_frequency(radio, khz, session, generation, now())
            }
            osrf_panel::rack::Command::Settings { route, master } => {
                model.queue_patch(route, master, session, generation, now())
            }
            osrf_panel::rack::Command::Rename { mix, name } => {
                model.queue_name(mix, name, session, generation, now())
            }
            osrf_panel::rack::Command::Pick { radio, group, khz } => {
                model.queue_pick(radio, group, khz, session, generation, now())
            }
        }
        .ok()
    })
}

#[embassy_executor::task]
async fn housekeeping(mut interrupt: board::Interrupt) {
    FRAMES.signal(DisplayFrame::Native(Ui::new().graphics(false, 0, 0)));
    let mut was_fresh = false;
    let mut ui = Ui::new();
    let mut session = 0u32;
    let mut generation = 0u32;
    let mut revision = 0u32;
    let mut session_started = 0u32;
    let mut y_press_seen = false;
    let mut submitted: Option<(u16, u32)> = None;
    let mut layout_submitted: Option<(u16,u32)> = None;
    // a settings request sent (its sequence) and when; the rack's report closes it
    let mut system_submitted: Option<(u16, u32)> = None;
    let mut tick = Ticker::every(Duration::from_millis(10));
    loop {
        tick.next().await;
        let snapshot = MODEL.lock(|m| {
            let mut model = m.borrow_mut();
            model.expire(now());
            model.snapshot(now())
        });
        let semantic = snapshot.is_some();
        let mut redraw = false;
        let mut fresh = false;
        let mut khz = 0;
        let mut adc = 0;
        if let Some(state) = snapshot {
            fresh = state.fresh;
            khz = state.khz;
            adc = state.adc;
            if session != state.session {
                session = state.session;
                session_started = now();
                y_press_seen = false;
                ui.disconnect();
                submitted = None;
                layout_submitted = None;
                system_submitted = None;
                redraw = true;
            }
            generation = state.generation;
            if revision != state.revision {
                revision = state.revision;
                ui.observe_plan(state.plan);
                ui.observe(state.view);
                ui.observe_layout(state.layout);
                ui.observe_system(state.system);
                if let (Some((seq, _)), Some(ack)) = (system_submitted, state.system_ack) {
                    if ack.sequence == seq && ack.result != osrf_panel::system::ACCEPTED {
                        ui.system_result(ack.result);
                    }
                }
                if !ui.system_waiting() {
                    system_submitted = None;
                }
                if !ui.layout_awaiting(){layout_submitted=None;}
                if let (Some((sequence,_)),Some(ack))=(layout_submitted,state.layout_ack){
                    if ack.sequence==sequence&&ack.result!=ACCEPTED{ui.layout_failed(if ack.result==STALE {osrf_mix_layout::Error::Stale}else{osrf_mix_layout::Error::Unavailable});layout_submitted=None;}
                }
                if !ui.awaiting() {
                    submitted = None;
                }
                if let (Some((seq, _)), Some(ack)) = (submitted, state.ack) {
                    if seq == ack.sequence && ack.result != ACCEPTED {
                        ui.rejected(match ack.result {
                            BUSY => "Rack busy; press A again",
                            STALE => "State changed; edit again",
                            _ => "Host refused change",
                        });
                        submitted = None;
                    }
                }
                redraw = true;
            }
            if was_fresh && !fresh {
                ui.disconnect();
                submitted = None;
                system_submitted = None;
                y_press_seen = false;
                redraw = true;
            }
            if fresh != was_fresh {
                redraw = true;
            }
        }
        if let Some(command) = ui.poll(fresh) {
            match queue_command(command, session, generation) {
                Some(seq) => {
                    ui.submitted(true);
                    submitted = Some((seq, now()));
                }
                None => ui.rejected("State changed; edit again"),
            }
            redraw = true;
        }
        while let Ok((key, at)) = INPUTS.try_receive() {
            if now().wrapping_sub(at) < osrf_panel::EVENT_TTL_MS {
                if semantic {
                    // A hold begun before a new host session cannot unlock it.
                    if at.wrapping_sub(session_started) >= 0x8000_0000 {
                        continue;
                    }
                    if key == 9 && fresh {
                        y_press_seen = true;
                    }
                    if key == 0x89 && (!fresh || !core::mem::take(&mut y_press_seen)) {
                        continue;
                    }
                    if let Some(command) = ui.input(key, fresh) {
                        let seq = queue_command(command, session, generation);
                        match seq {
                            Some(seq) => {
                                ui.submitted(true);
                                submitted = Some((seq, now()));
                            }
                            None => ui.rejected("State changed; edit again"),
                        }
                    }
                    redraw = true;
                } else {
                    MODEL.lock(|m| m.borrow_mut().wire.input(key, now()));
                }
            }
        }
        if let Some(request) = ui.take_system_request() {
            match MODEL.lock(|m| m.borrow_mut().system.queue(request, now()).ok()) {
                Some(seq) => system_submitted = Some((seq, now())),
                None => ui.system_result(osrf_panel::system::BUSY),
            }
            redraw = true;
        }
        // the rack's report of the change, not only its answer, ends the wait
        if system_submitted.is_some_and(|(_, at)| now().wrapping_sub(at) >= 6000) {
            ui.system_timed_out();
            system_submitted = None;
            redraw = true;
        }
        if let Some(request)=ui.take_layout_request(){
            let seq=MODEL.lock(|m|m.borrow_mut().queue_layout(request,session,generation,now()).ok());
            match seq{Some(seq)=>layout_submitted=Some((seq,now())),None=>ui.layout_failed(osrf_mix_layout::Error::Stale)}
            redraw=true;
        }
        if layout_submitted.is_some_and(|(_,at)|now().wrapping_sub(at)>=2500){ui.layout_failed(osrf_mix_layout::Error::Unverified);layout_submitted=None;redraw=true;}
        if submitted.is_some_and(|(_, at)| now().wrapping_sub(at) >= 2000) {
            ui.timed_out();
            submitted = None;
            redraw = true;
        }
        let (pending, legacy_fresh) = MODEL.lock(|m| {
            let mut panel = m.borrow_mut();
            panel.expire(now());
            if semantic {
                (panel.has_request(), false)
            } else {
                (panel.wire.interrupt(), panel.wire.fresh(now()))
            }
        });
        if pending {
            interrupt.set_low();
            interrupt.set_as_output();
        } else {
            interrupt.set_as_input();
        }
        if semantic {
            if redraw {
                FRAMES.signal(DisplayFrame::Native(ui.graphics(fresh, khz, adc)));
            }
        } else {
            if session != 0 {
                session = 0;
                revision = 0;
                ui.disconnect();
                submitted = None;
            }
            if was_fresh && !legacy_fresh {
                FRAMES.signal(DisplayFrame::Native(ui.graphics(false, 0, 0)));
            }
            fresh = legacy_fresh;
        }
        was_fresh = fresh;
    }
}
