// SPDX-License-Identifier: AGPL-3.0-or-later
//! The audio product's screens: the pack (IEM receiver) and the rack
//! (transmitter).  Same state machine, menus and widgets as the MIDI
//! screens; only the content differs.
//!
//! What the pack shows and sets (`PLATFORM_PLAN.md` A8, §4.3a):
//!
//! * Idle: whether it is keyed to a rack, the mix it plays and how it
//!   listens, link mode and latency, RSSI per diversity branch, and how
//!   many blocks per second were concealed or gated.
//! * Mix: which mix of the rack's layout to play, by label.
//! * Listen: stereo / left / right / sum; hidden on a mono mix.
//! * Volume: headphone level, 0–100 %.
//! * Audio Stats: the numbers behind the idle rows.
//!
//! The rack shows its mode, layout and labels, and sets the link mode.
//!
//! Everything the runtime knows arrives as an [`AudioStatus`] snapshot
//! stored on [`UiState`] each frame; nothing here touches the transport.

use crate::{
    s, Command, ItemAction, ListKind, MenuItem, MenuNode, ScreenId, Settings, UiState, ValueKind,
    Widget, WidgetList, VISIBLE_LIST_ROWS,
};
use core::fmt::Write as _;
use heapless::String;
pub use osrf_link_mode::Listen;
use osrf_link_mode::{layouts, Width};

pub use osrf_link_mode::label::LABEL_LEN;
/// Mixes the pack can show a name for: the most any layout has (`[Mono; 8]` on the ~2 Mb/s
/// carrier), as `osrf_audio::control::MAX_LABELS`.
pub const MAX_MIXES: usize = 8;

/// Snapshot of the audio link for the UI, written by the runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct AudioStatus {
    /// A verified beacon named a key we hold and we are decoding with it.
    pub keyed: bool,
    /// Fingerprint of the rack's key from the last beacon, if any.
    pub rack_fp: Option<u32>,
    /// The last beacon named a key this unit does not hold.
    pub unknown_key: bool,
    /// The rack runs a link profile (16-bit id, `osrf_link_mode::profiles`) this firmware does
    /// not have: the pack is muted (`docs/link/mode_profile_id.md` MP6).
    pub unsupported_profile: Option<u16>,
    /// Link mode id and layout id from the beacon (or, on a rack, its own).
    pub mode: u8,
    pub layout: u8,
    /// Mix labels from the labels block (space padded; all spaces = unknown).
    pub labels: [[u8; LABEL_LEN]; MAX_MIXES],
    /// Last RSSI per diversity branch.
    pub rssi_dbm: [Option<i8>; 2],
    /// Blocks concealed (lost or hit) in the last second.
    pub concealed_per_s: u16,
    /// Blocks gated by the tag in the last second.
    pub gated_per_s: u16,
    /// Estimated analog-to-analog latency for the mode, microseconds.
    pub latency_us: u32,
    /// Pack: the position the audio task plays (`None` where nothing reports it: a rack).
    pub mix: Option<u8>,
    /// Pack: the mix it follows, as the rack names it ([`mix_ref`]: the rack's mix id and key
    /// fingerprint, labels format 4); 0 until learned.  What a pack keeps in flash to find its
    /// mix again after a power cycle.
    pub mix_ref: u32,
    /// Pack: the followed mix is on none of the carrier's positions (removed, or moved to the
    /// other carrier): it plays on at its position and the idle screen says so.
    pub mix_gone: bool,
    /// Pack: how many times the audio task followed the mix's id to another position
    /// (wrapping): a change means [`Self::mix`] moved on its own, not by the user's pick.
    pub mix_follows: u8,
}

/// A mix reference as a pack keeps it: the rack's 24-bit key fingerprint and its 6-bit mix id in
/// one word (`fingerprint << 8 | id`); 0 is none (id 0 is no mix).
pub const fn mix_ref(id: u8, fingerprint: u32) -> u32 {
    if id == 0 {
        0
    } else {
        (fingerprint & 0x00FF_FFFF) << 8 | id as u32
    }
}
/// [`mix_ref`]'s parts: (id, fingerprint); id 0 for none.
pub const fn mix_ref_parts(r: u32) -> (u8, u32) {
    (r as u8, r >> 8)
}

impl Default for AudioStatus {
    fn default() -> Self {
        AudioStatus {
            keyed: false,
            rack_fp: None,
            unknown_key: false,
            unsupported_profile: None,
            mode: 0,
            layout: 0,
            labels: [[b' '; LABEL_LEN]; MAX_MIXES],
            rssi_dbm: [None, None],
            concealed_per_s: 0,
            gated_per_s: 0,
            latency_us: 0,
            mix: None,
            mix_ref: 0,
            mix_gone: false,
            mix_follows: 0,
        }
    }
}

impl AudioStatus {
    /// Mixes in the layout.
    pub fn n_mixes(&self) -> u8 {
        layouts::by_id(self.layout)
            .map(|l| l.len() as u8)
            .unwrap_or(1)
    }
    /// Width of mix `mix`, if the layout has it.
    pub fn width(&self, mix: u8) -> Option<Width> {
        layouts::by_id(self.layout).and_then(|l| l.get(mix as usize).copied())
    }
    /// Label of mix `mix`, or a generic name when the labels block has not arrived.
    pub fn label(&self, mix: u8, out: &mut String<16>) {
        let text = self
            .labels
            .get(mix as usize)
            .map_or("", osrf_link_mode::label::unpad);
        if text.is_empty() {
            let _ = write!(out, "Mix {}", mix + 1);
        } else {
            let _ = out.push_str(text);
        }
    }
    pub fn mode_name(&self) -> &'static str {
        osrf_link_mode::by_id(self.mode)
            .map(|m| m.label)
            .unwrap_or("?")
    }
}

/// The pack's idle hint when the mix its user picked is on none of the carrier's positions.
pub const MIX_GONE: &str = "Mix moved or removed";

/// Listen modes in menu order.
pub const LISTEN_MODES: [Listen; 4] = [Listen::Stereo, Listen::Left, Listen::Right, Listen::Sum];

pub fn listen_label(l: Listen) -> &'static str {
    match l {
        Listen::Stereo => "Stereo",
        Listen::Left => "Left",
        Listen::Right => "Right",
        Listen::Sum => "Sum (mono)",
        Listen::Mono => "Mono",
    }
}

pub fn listen_index(l: Listen) -> u8 {
    LISTEN_MODES.iter().position(|m| *m == l).unwrap_or(0) as u8
}

#[rustfmt::skip] // Table-driven config; one-line rows read clearer than the default break.
pub static MAIN_MENU_PACK: MenuNode = MenuNode {
    title: "Menu",
    items: &[
        MenuItem { label: "Mix", action: ItemAction::List(ListKind::Mix) },
        MenuItem { label: "Listen", action: ItemAction::List(ListKind::Listen) },
        MenuItem { label: "Volume", action: ItemAction::Value(ValueKind::Volume) },
        MenuItem { label: "Channel", action: ItemAction::List(ListKind::Channel) },
        MenuItem { label: "Scan", action: ItemAction::Custom(ScreenId::Scan) },
        MenuItem { label: "Band Plan", action: ItemAction::List(ListKind::BandPlan) },
        MenuItem { label: "Key", action: ItemAction::List(ListKind::Key) },
        MenuItem { label: "Audio Stats", action: ItemAction::Custom(ScreenId::AudioStats) },
        MenuItem { label: "About", action: ItemAction::Custom(ScreenId::About) },
        MenuItem { label: "Force panic", action: ItemAction::Trigger(Command::ForcePanic) },
        MenuItem { label: "Force WDT", action: ItemAction::Trigger(Command::ForceWdtHang) },
    ],
};

#[rustfmt::skip] // Table-driven config; one-line rows read clearer than the default break.
pub static MAIN_MENU_RACK: MenuNode = MenuNode {
    title: "Menu",
    items: &[
        MenuItem { label: "Sources", action: ItemAction::Custom(ScreenId::SourceSelect) },
        MenuItem { label: "Link mode", action: ItemAction::List(ListKind::LinkMode) },
        MenuItem { label: "Channel", action: ItemAction::List(ListKind::Channel) },
        MenuItem { label: "Scan", action: ItemAction::Custom(ScreenId::Scan) },
        MenuItem { label: "Band Plan", action: ItemAction::List(ListKind::BandPlan) },
        MenuItem { label: "TX Power", action: ItemAction::Value(ValueKind::TxPower) },
        MenuItem { label: "Key", action: ItemAction::List(ListKind::Key) },
        MenuItem { label: "Audio Stats", action: ItemAction::Custom(ScreenId::AudioStats) },
        MenuItem { label: "About", action: ItemAction::Custom(ScreenId::About) },
        MenuItem { label: "Force panic", action: ItemAction::Trigger(Command::ForcePanic) },
        MenuItem { label: "Force WDT", action: ItemAction::Trigger(Command::ForceWdtHang) },
    ],
};

fn latency_text(us: u32, out: &mut String<24>) {
    if us == 0 {
        let _ = out.push_str("-- ms");
    } else {
        let _ = write!(out, "{}.{} ms", us / 1000, (us % 1000) / 100);
    }
}

/// Pack idle rows 1–5 (the title and footer are the caller's).
pub fn build_idle_pack(state: &UiState, settings: &Settings, out: &mut WidgetList) {
    let a = &state.audio;
    // Row 1: keyed to a rack, or not.
    let (up, text) = if let Some(p) = a.unsupported_profile {
        // keyed to the rack, muted: it runs a profile this firmware lacks (update the pack)
        let mut t: String<24> = String::new();
        let _ = write!(&mut t, "Unsupported {:04x}", p);
        (false, t)
    } else if a.keyed {
        let mut t: String<24> = String::new();
        let _ = write!(&mut t, "Rack {:06x}", a.rack_fp.unwrap_or(0) & 0x00FF_FFFF);
        (true, t)
    } else if a.unknown_key {
        let mut t: String<24> = String::new();
        let _ = write!(
            &mut t,
            "Key ??? {:06x}",
            a.rack_fp.unwrap_or(0) & 0x00FF_FFFF
        );
        (false, t)
    } else {
        (false, s("No rack"))
    };
    out.push(Widget::LinkStatus { row: 1, up, text }).ok();
    // Row 2: mix and listen mode, or that the mix the user picked is no longer on this carrier
    // (the pack plays on at its position until the user picks another).
    let mut row2: String<24> = String::new();
    let mut label: String<16> = String::new();
    a.label(settings.mix, &mut label);
    let listen = match a.width(settings.mix) {
        Some(Width::Mono) => "mono",
        _ => match settings.listen {
            Listen::Stereo => "stereo",
            Listen::Left => "left",
            Listen::Right => "right",
            Listen::Sum => "sum",
            Listen::Mono => "mono",
        },
    };
    if a.mix_gone {
        let _ = row2.push_str(MIX_GONE);
    } else {
        let _ = write!(&mut row2, "{} {}", label, listen);
    }
    out.push(Widget::Text { row: 2, text: row2 }).ok();
    // Row 3: mode and latency.
    let mut row3: String<24> = String::new();
    let mut lat: String<24> = String::new();
    latency_text(a.latency_us, &mut lat);
    let _ = write!(&mut row3, "{} {}", a.mode_name(), lat);
    out.push(Widget::Text { row: 3, text: row3 }).ok();
    // Row 4: RSSI per branch.
    let mut row4: String<24> = String::new();
    let _ = write!(&mut row4, "RSSI ");
    for (i, r) in a.rssi_dbm.iter().enumerate() {
        if i > 0 {
            let _ = write!(&mut row4, " / ");
        }
        match r {
            Some(v) => {
                let _ = write!(&mut row4, "{}", v);
            }
            None => {
                let _ = write!(&mut row4, "--");
            }
        }
    }
    out.push(Widget::Text { row: 4, text: row4 }).ok();
    // Row 5: concealment and gating per second, plus volume.
    let mut row5: String<24> = String::new();
    let _ = write!(
        &mut row5,
        "lost {}/s gate {} vol {}%",
        a.concealed_per_s, a.gated_per_s, settings.volume
    );
    out.push(Widget::Text { row: 5, text: row5 }).ok();
}

/// Rack idle rows: see [`crate::rack::build_idle_rack`].
pub fn build_idle_rack(state: &UiState, _settings: &Settings, out: &mut WidgetList) {
    crate::rack::build_idle_rack(state, out);
}

pub fn build_mix_select(state: &UiState, settings: &Settings, out: &mut WidgetList) {
    out.push(Widget::Title(s("Mix"))).ok();
    let a = &state.audio;
    let total = a.n_mixes();
    let start = state.scroll_offset;
    let end = (start + VISIBLE_LIST_ROWS).min(total);
    for (visible_idx, list_idx) in (start..end).enumerate() {
        let mut label: String<16> = String::new();
        a.label(list_idx, &mut label);
        let mut value: String<16> = String::new();
        let _ = value.push_str(match a.width(list_idx) {
            Some(Width::Stereo) => "stereo",
            Some(Width::Mono) => "mono",
            None => "",
        });
        out.push(Widget::Selector {
            row: 1 + visible_idx as u8,
            label,
            value,
            selected: state.cursor == list_idx,
            active: settings.mix == list_idx,
            editing: false,
        })
        .ok();
    }
    out.push(Widget::Footer(s("Cen=apply  L=back"))).ok();
}

pub fn build_listen_select(state: &UiState, settings: &Settings, out: &mut WidgetList) {
    out.push(Widget::Title(s("Listen"))).ok();
    if state.audio.width(settings.mix) == Some(Width::Mono) {
        out.push(Widget::Text {
            row: 2,
            text: s("Mono mix: both ears"),
        })
        .ok();
        out.push(Widget::Footer(s("L=back"))).ok();
        return;
    }
    for (i, l) in LISTEN_MODES.iter().enumerate() {
        let mut label: String<16> = String::new();
        let _ = label.push_str(listen_label(*l));
        out.push(Widget::Selector {
            row: 1 + i as u8,
            label,
            value: String::new(),
            selected: state.cursor == i as u8,
            active: settings.listen == *l,
            editing: false,
        })
        .ok();
    }
    out.push(Widget::Footer(s("Cen=apply  L=back"))).ok();
}

pub fn build_link_mode_select(state: &UiState, settings: &Settings, out: &mut WidgetList) {
    out.push(Widget::Title(s("Link mode"))).ok();
    for (i, m) in osrf_link_mode::MENU.iter().enumerate() {
        let mut label: String<16> = String::new();
        let _ = label.push_str(m.label);
        let mut value: String<16> = String::new();
        let us = m.latency_us();
        let _ = write!(&mut value, "{}.{} ms", us / 1000, (us % 1000) / 100);
        out.push(Widget::Selector {
            row: 1 + i as u8,
            label,
            value,
            selected: state.cursor == i as u8,
            active: settings.link_mode == i as u8,
            editing: false,
        })
        .ok();
    }
    out.push(Widget::Footer(s("Cen=apply  L=back"))).ok();
}

pub fn build_audio_stats(state: &UiState, settings: &Settings, out: &mut WidgetList) {
    out.push(Widget::Title(s("Audio Stats"))).ok();
    let a = &state.audio;
    let mut row: u8 = 1;
    let mut push = |out: &mut WidgetList, t: String<24>| {
        out.push(Widget::Text { row, text: t }).ok();
        row += 1;
    };
    let mut t: String<24> = String::new();
    let _ = write!(
        &mut t,
        "{} / layout {}",
        a.mode_name(),
        match layouts::by_id(a.layout) {
            Some(l) => l.len(),
            None => 0,
        }
    );
    push(out, t);
    let mut t: String<24> = String::new();
    let mut lat: String<24> = String::new();
    latency_text(a.latency_us, &mut lat);
    let _ = write!(&mut t, "latency {}", lat);
    push(out, t);
    let mut t: String<24> = String::new();
    let _ = write!(
        &mut t,
        "RSSI {} / {} dBm",
        a.rssi_dbm[0].unwrap_or(0),
        a.rssi_dbm[1].unwrap_or(0)
    );
    push(out, t);
    let mut t: String<24> = String::new();
    let _ = write!(
        &mut t,
        "concealed {}/s gated {}/s",
        a.concealed_per_s, a.gated_per_s
    );
    push(out, t);
    let mut t: String<24> = String::new();
    match a.rack_fp {
        Some(fp) => {
            let _ = write!(
                &mut t,
                "rack {:06x} {}",
                fp & 0x00FF_FFFF,
                if a.keyed { "keyed" } else { "no key" }
            );
        }
        None => {
            let _ = write!(&mut t, "no beacon");
        }
    }
    push(out, t);
    let mut t: String<24> = String::new();
    match (state.chan_table, state.plan_menus()) {
        // A rack picking from the table: its pick, or the configured frequency.
        (Some(table), Some(_)) => {
            crate::chan_plan::frequency_line(table, state.plan_frequency_khz(settings), &mut t)
        }
        // A pack: its band-plan channel, named from the table when the table has it
        // (display only).
        (Some(table), None)
            if osrf_chanplan_tables::label_of(table, settings.current_channel().frequency_khz)
                .is_some() =>
        {
            crate::chan_plan::frequency_line(
                table,
                settings.current_channel().frequency_khz,
                &mut t,
            )
        }
        _ => {
            let _ = write!(
                &mut t,
                "{} {}",
                settings.band_plan.info().label,
                settings.current_channel().format_frequency()
            );
        }
    }
    push(out, t);
    out.push(Widget::Footer(s("Left: back"))).ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        build_screen, AboutData, Direction, JoystickEvent, KeyStore, LinkStatus, Role, UiState,
    };

    fn press(d: Direction) -> JoystickEvent {
        JoystickEvent::Press(d)
    }

    fn status_keyed() -> AudioStatus {
        let mut a = AudioStatus {
            keyed: true,
            rack_fp: Some(0xABCDEF),
            mode: 0,
            layout: 0, // two stereo mixes
            rssi_dbm: [Some(-61), Some(-70)],
            concealed_per_s: 2,
            gated_per_s: 0,
            latency_us: 1940,
            ..AudioStatus::default()
        };
        a.labels[0][..6].copy_from_slice(b"Vocals");
        a.labels[1][..5].copy_from_slice(b"Keys ");
        a
    }

    fn widgets(state: &mut UiState, settings: &Settings) -> WidgetList {
        let mut out = WidgetList::new();
        build_screen(
            state,
            settings,
            &KeyStore::new(),
            &LinkStatus::default(),
            &AboutData::EMPTY,
            &mut out,
        );
        out
    }

    fn texts(w: &WidgetList) -> std::vec::Vec<std::string::String> {
        w.iter()
            .filter_map(|w| match w {
                Widget::Text { text, .. } => Some(text.as_str().to_string()),
                Widget::LinkStatus { text, .. } => Some(text.as_str().to_string()),
                Widget::Title(t) => Some(t.as_str().to_string()),
                Widget::Footer(t) => Some(t.as_str().to_string()),
                Widget::Selector { label, value, .. } => Some(format!("{}|{}", label, value)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn pack_idle_shows_rack_mix_mode_rssi_and_loss() {
        let mut state = UiState::with_role(Role::Pack);
        state.audio = status_keyed();
        let settings = Settings {
            mix: 1,
            listen: Listen::Left,
            volume: 70,
            ..Settings::default()
        };
        let w = widgets(&mut state, &settings);
        let t = texts(&w);
        assert_eq!(t[0], "OpenStageRF PACK");
        assert!(w
            .iter()
            .any(|w| matches!(w, Widget::LinkStatus { up: true, .. })));
        assert!(t.iter().any(|x| x == "Rack abcdef"), "{t:?}");
        assert!(t.iter().any(|x| x == "Keys left"), "{t:?}");
        assert!(t.iter().any(|x| x == "Standard 1.9 ms"), "{t:?}");
        assert!(t.iter().any(|x| x == "RSSI -61 / -70"), "{t:?}");
        assert!(t.iter().any(|x| x == "lost 2/s gate 0 vol 70%"), "{t:?}");
        // Unkeyed: no rack.
        state.audio = AudioStatus::default();
        let w = widgets(&mut state, &settings);
        assert!(w
            .iter()
            .any(|w| matches!(w, Widget::LinkStatus { up: false, .. })));
        assert!(texts(&w).iter().any(|x| x == "No rack"));
        // A beacon naming a key we do not hold.
        state.audio = AudioStatus {
            unknown_key: true,
            rack_fp: Some(0x123456),
            ..AudioStatus::default()
        };
        let w = widgets(&mut state, &settings);
        assert!(texts(&w).iter().any(|x| x == "Key ??? 123456"));
        // Keyed, but the rack runs a link profile this firmware lacks: muted, and says so.
        state.audio = AudioStatus {
            unsupported_profile: Some(0x7F01),
            ..status_keyed()
        };
        let w = widgets(&mut state, &settings);
        assert!(w
            .iter()
            .any(|w| matches!(w, Widget::LinkStatus { up: false, .. })));
        assert!(
            texts(&w).iter().any(|x| x == "Unsupported 7f01"),
            "{:?}",
            texts(&w)
        );
    }

    #[test]
    fn pack_mix_select_lists_labels_and_applies() {
        let mut state = UiState::with_role(Role::Pack);
        state.audio = status_keyed();
        let mut settings = Settings::default();
        let keys = KeyStore::new();
        // Idle → menu; first item is Mix.
        assert!(state
            .handle_event(&mut settings, &keys, press(Direction::Center))
            .is_none());
        assert_eq!(state.screen, ScreenId::Menu);
        assert!(state
            .handle_event(&mut settings, &keys, press(Direction::Center))
            .is_none());
        assert_eq!(state.screen, ScreenId::MixSelect);
        let w = widgets(&mut state, &settings);
        let t = texts(&w);
        assert!(t.iter().any(|x| x == "Vocals|stereo"), "{t:?}");
        assert!(t.iter().any(|x| x == "Keys|stereo"), "{t:?}");
        // Down to mix 1, apply.
        state.handle_event(&mut settings, &keys, press(Direction::Down));
        assert_eq!(state.cursor, 1);
        // Cannot go past the layout's mixes.
        state.handle_event(&mut settings, &keys, press(Direction::Down));
        assert_eq!(state.cursor, 1);
        let cmd = state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(cmd, Some(Command::ApplyMix(1)));
        assert_eq!(settings.mix, 1);
        assert_eq!(
            state.screen,
            ScreenId::Menu,
            "back to the menu after applying"
        );
    }

    #[test]
    fn pack_follows_its_mix_and_says_when_it_is_gone() {
        let mut state = UiState::with_role(Role::Pack);
        let mut settings = Settings::default();
        let keys = KeyStore::new();
        let fp = 0xABCDEF;
        // keyed on position 0; the audio task learned the mix id there (id 1)
        let mut s = AudioStatus { mix: Some(0), mix_ref: mix_ref(1, fp), ..status_keyed() };
        assert!(state.apply_audio_status(&mut settings, s), "the reference is kept");
        assert_eq!((settings.mix, settings.mix_ref), (0, mix_ref(1, fp)));
        assert_eq!(mix_ref_parts(settings.mix_ref), (1, fp));
        assert!(!state.apply_audio_status(&mut settings, s), "nothing new");
        // the operator swapped the two mixes: the audio task followed id 1 to position 1
        s.mix = Some(1);
        s.mix_follows = 1;
        s.labels.swap(0, 1);
        assert!(state.apply_audio_status(&mut settings, s));
        assert_eq!((settings.mix, settings.mix_ref), (1, mix_ref(1, fp)));
        let w = widgets(&mut state, &settings);
        assert!(texts(&w).iter().any(|x| x == "Vocals stereo"), "{:?}", texts(&w));
        // the user picks position 0 (Keys); a status from before the pick does not undo it
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(state.screen, ScreenId::MixSelect);
        assert_eq!(state.cursor, 1, "the cursor starts on the followed position");
        state.handle_event(&mut settings, &keys, press(Direction::Up));
        let cmd = state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(cmd, Some(Command::ApplyMix(0)));
        assert_eq!((settings.mix, settings.mix_ref), (0, 0), "the new pick's id comes from the audio task");
        assert!(!state.apply_audio_status(&mut settings, s), "stale: still position 1, no new follow");
        assert_eq!(settings.mix, 0);
        s.mix = Some(0);
        s.mix_ref = mix_ref(2, fp);
        assert!(state.apply_audio_status(&mut settings, s));
        assert_eq!((settings.mix, settings.mix_ref), (0, mix_ref(2, fp)));
        // the mix left the carrier: the pack plays on at position 0 and says so
        s.mix_gone = true;
        assert!(!state.apply_audio_status(&mut settings, s));
        state.screen = ScreenId::Idle;
        let w = widgets(&mut state, &settings);
        assert!(texts(&w).iter().any(|x| x == MIX_GONE), "{:?}", texts(&w));
        // picking the same position again takes the mix now there
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(state.screen, ScreenId::MixSelect);
        let cmd = state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(cmd, Some(Command::ApplyMix(0)));
        // a rack shows no hint and keeps no reference
        let mut rack = UiState::with_role(Role::Rack);
        let mut rs = Settings::default();
        assert!(!rack.apply_audio_status(&mut rs, AudioStatus { mix: Some(1), mix_follows: 3, mix_ref: 5, ..status_keyed() }));
        assert_eq!((rs.mix, rs.mix_ref), (0, 0));
        assert_eq!(mix_ref(0, fp), 0, "no id: no reference");
    }

    #[test]
    fn pack_names_every_mix_of_the_longest_layout() {
        // the pack holds a name for every mix of any layout (eight mono on the ~2 Mb/s carrier)
        let (id, layout) = layouts::REGISTRY.iter().copied().max_by_key(|(_, l)| l.len()).unwrap();
        assert!(layout.len() <= MAX_MIXES);
        let mut a = AudioStatus { keyed: true, layout: id, ..AudioStatus::default() };
        for m in 0..layout.len() {
            a.labels[m][..2].copy_from_slice(&[b'M', b'0' + m as u8]);
        }
        assert_eq!(a.n_mixes() as usize, layout.len());
        for m in 0..layout.len() as u8 {
            let mut l: String<16> = String::new();
            a.label(m, &mut l);
            assert_eq!(l.as_bytes(), &[b'M', b'0' + m]);
        }
        // a name not (yet) heard, and a mix past any layout: the generic name
        a.labels[0] = [b' '; LABEL_LEN];
        for (m, want) in [(0u8, "Mix 1"), (MAX_MIXES as u8, "Mix 9")] {
            let mut l: String<16> = String::new();
            a.label(m, &mut l);
            assert_eq!(l.as_str(), want);
        }
    }

    #[test]
    fn names_of_the_whole_set_show_whole() {
        // every character a name may have is a glyph of the panels' font, not its `?`
        use embedded_graphics::mono_font::ascii::FONT_9X18;
        let q = FONT_9X18.glyph_mapping.index('?');
        for &c in osrf_link_mode::label::ALPHABET.iter() {
            assert_ne!(FONT_9X18.glyph_mapping.index(c as char), q, "{:?}", c as char);
        }
        // eight characters, both cases and `-`: the pack's mix row and mix menu show them whole
        let mut state = UiState::with_role(Role::Pack);
        state.audio = status_keyed();
        state.audio.labels[0] = osrf_link_mode::label::pad("In-ear 2").unwrap();
        let mut l: String<16> = String::new();
        state.audio.label(0, &mut l);
        assert_eq!(l.as_str(), "In-ear 2");
        let settings = Settings::default();
        let mut out = WidgetList::new();
        build_idle_pack(&state, &settings, &mut out);
        assert!(
            out.iter().any(|w| matches!(w, Widget::Text { row: 2, text } if text.starts_with("In-ear 2 "))),
            "{out:?}"
        );
        out.clear();
        build_mix_select(&state, &settings, &mut out);
        assert!(out.iter().any(|w| matches!(w, Widget::Selector { label, .. } if label.as_str() == "In-ear 2")));
    }

    #[test]
    fn pack_listen_applies_and_is_moot_on_a_mono_mix() {
        let mut state = UiState::with_role(Role::Pack);
        state.audio = status_keyed();
        let mut settings = Settings::default();
        let keys = KeyStore::new();
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        state.handle_event(&mut settings, &keys, press(Direction::Down)); // Listen
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(state.screen, ScreenId::ListenSelect);
        assert_eq!(state.cursor, 0, "cursor starts on the active mode");
        state.handle_event(&mut settings, &keys, press(Direction::Down));
        let cmd = state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(cmd, Some(Command::ApplyListen(Listen::Left)));
        assert_eq!(settings.listen, Listen::Left);
        // Re-entering puts the cursor on Left.
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(state.screen, ScreenId::ListenSelect);
        assert_eq!(state.cursor, 1);
        // On a mono mix the screen says so and offers nothing.
        state.audio.layout = 1; // four mono mixes
        let w = widgets(&mut state, &settings);
        assert!(!w.iter().any(|w| matches!(w, Widget::Selector { .. })));
        assert!(texts(&w).iter().any(|x| x == "Mono mix: both ears"));
    }

    #[test]
    fn pack_volume_edits_in_steps_of_five() {
        let mut state = UiState::with_role(Role::Pack);
        state.audio = status_keyed();
        let mut settings = Settings::default();
        let keys = KeyStore::new();
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        state.handle_event(&mut settings, &keys, press(Direction::Down));
        state.handle_event(&mut settings, &keys, press(Direction::Down)); // Volume
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(state.screen, ScreenId::VolumeSelect);
        state.handle_event(&mut settings, &keys, press(Direction::Center)); // edit
        assert!(state.edit_mode);
        state.handle_event(&mut settings, &keys, press(Direction::Up));
        state.handle_event(&mut settings, &keys, press(Direction::Up));
        let w = widgets(&mut state, &settings);
        assert!(
            texts(&w).iter().any(|x| x == "Volume|70%"),
            "{:?}",
            texts(&w)
        );
        let cmd = state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(cmd, Some(Command::ApplyVolume(70)));
        assert_eq!(settings.volume, 70);
        // Clamped at 100.
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        for _ in 0..20 {
            state.handle_event(&mut settings, &keys, press(Direction::Up));
        }
        assert_eq!(state.edit_buffer, 100);
    }

    #[test]
    fn rack_idle_and_link_mode_select() {
        let mut state = UiState::with_role(Role::Rack);
        state.audio = AudioStatus {
            mode: 0,
            layout: 0,
            latency_us: 1940,
            ..status_keyed()
        };
        let mut settings = Settings::default();
        let w = widgets(&mut state, &settings);
        let t = texts(&w);
        assert_eq!(t[0], "OpenStageRF RACK");
        assert!(t.iter().any(|x| x == "Standard 1.9 ms"), "{t:?}");
        // One strip per mix, with its source in words (none routed here).
        assert!(
            w.iter()
                .any(|x| matches!(x, Widget::MixStrip { label, source, right: Some(_), .. } if label == "Vocals" && source == "silence")),
            "{t:?}"
        );
        let keys = KeyStore::new();
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        state.handle_event(&mut settings, &keys, press(Direction::Down)); // past Sources
        state.handle_event(&mut settings, &keys, press(Direction::Center)); // Link mode
        assert_eq!(state.screen, ScreenId::LinkModeSelect);
        let w = widgets(&mut state, &settings);
        let t = texts(&w);
        assert!(t.iter().any(|x| x == "Standard|1.6 ms"), "{t:?}");
        assert!(t.iter().any(|x| x == "Direct|1.0 ms"), "{t:?}");
        for _ in 0..3 {
            state.handle_event(&mut settings, &keys, press(Direction::Down));
        }
        let cmd = state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(cmd, Some(Command::ApplyLinkMode(3)));
        assert_eq!(settings.link_mode, 3);
    }

    #[test]
    fn audio_stats_screen_renders() {
        let mut state = UiState::with_role(Role::Pack);
        state.audio = status_keyed();
        let mut settings = Settings::default();
        let keys = KeyStore::new();
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        for _ in 0..7 {
            state.handle_event(&mut settings, &keys, press(Direction::Down));
        }
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(state.screen, ScreenId::AudioStats);
        let w = widgets(&mut state, &settings);
        let t = texts(&w);
        assert_eq!(t[0], "Audio Stats");
        assert!(t.iter().any(|x| x == "latency 1.9 ms"), "{t:?}");
        assert!(t.iter().any(|x| x == "rack abcdef keyed"), "{t:?}");
        assert!(t.iter().any(|x| x == "RSSI -61 / -70 dBm"), "{t:?}");
        // Left goes back.
        state.handle_event(&mut settings, &keys, press(Direction::Left));
        assert_eq!(state.screen, ScreenId::Menu);
    }
}
