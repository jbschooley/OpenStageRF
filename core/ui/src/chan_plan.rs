// SPDX-License-Identifier: AGPL-3.0-or-later
//! The front panel's channel-plan menus (`docs/rf/channel_plan.md` §7).
//!
//! A build that hands the UI its radio profile's table ([`UiState::with_chan_table`]) gets, on a
//! rack, Channel → group list → that group's channels (`G1 ch1 470.750`), and a Scan that sweeps
//! the picked group's channels.  The operator picks; nothing here picks for them,
//! and a Scan reading never moves the pick (the scan points are the selectable
//! channels of the group shown).  The panel shows no pair warnings: the warnings live
//! in the control API's clients (`docs/control/API.md` C13).  On a pack the table only names the
//! frequency on screen (never a recovery or scan list).
//!
//! Band-plan builds (the narrowband MIDI units, the pack's own channel menu) are untouched.

use crate::*;
use osrf_chanplan_tables::{label_of, ProfileTable};

/// The rack's top menu with channel-plan menus: no Band Plan (the table is the build's), and
/// Channel opens the group list.
#[rustfmt::skip] // Table-driven config; one-line rows read clearer than the default break.
pub static MAIN_MENU_RACK_PLAN: MenuNode = MenuNode {
    title: "Menu",
    items: &[
        MenuItem { label: "Sources", action: ItemAction::Custom(ScreenId::SourceSelect) },
        MenuItem { label: "Link mode", action: ItemAction::List(ListKind::LinkMode) },
        MenuItem { label: "Channel", action: ItemAction::List(ListKind::Group) },
        MenuItem { label: "Scan", action: ItemAction::Custom(ScreenId::Scan) },
        MenuItem { label: "TX Power", action: ItemAction::Value(ValueKind::TxPower) },
        MenuItem { label: "Key", action: ItemAction::List(ListKind::Key) },
        MenuItem { label: "Audio Stats", action: ItemAction::Custom(ScreenId::AudioStats) },
        MenuItem { label: "About", action: ItemAction::Custom(ScreenId::About) },
        MenuItem { label: "Force panic", action: ItemAction::Trigger(Command::ForcePanic) },
        MenuItem { label: "Force WDT", action: ItemAction::Trigger(Command::ForceWdtHang) },
    ],
};

/// Channels in group `g` of `t` (0 for a group the table does not have).
pub fn group_len(t: &ProfileTable, g: u8) -> u8 {
    t.groups
        .get(g as usize)
        .map(|g| g.channels_khz.len() as u8)
        .unwrap_or(0)
}

/// Channel `c` of group `g`, kHz.
pub fn channel_khz(t: &ProfileTable, g: u8, c: u8) -> Option<u32> {
    t.groups
        .get(g as usize)?
        .channels_khz
        .get(c as usize)
        .copied()
}

impl UiState {
    /// The operator picked channel `channel` of the group on screen.
    pub(crate) fn pick_plan_channel(
        &mut self,
        settings: &mut Settings,
        channel: u8,
    ) -> Option<Command> {
        let t = self.plan_menus()?;
        channel_khz(t, self.chan_group, channel)?;
        let pick = (self.chan_group, channel);
        let changed = settings.chan_pick != Some(pick);
        settings.chan_pick = Some(pick);
        changed.then_some(Command::ApplyPlanChannel {
            group: pick.0,
            channel: pick.1,
        })
    }

    /// The frequency the rack's radio should be on: the pick's, else the configured one.
    pub fn plan_frequency_khz(&self, settings: &Settings) -> u32 {
        self.chan_table
            .zip(settings.chan_pick)
            .and_then(|(t, (g, c))| channel_khz(t, g, c))
            .unwrap_or(self.chan_fallback_khz)
    }
}

fn khz_text(khz: u32) -> String<16> {
    let mut v: String<16> = String::new();
    let _ = write!(&mut v, "{}.{:03}", khz / 1000, khz % 1000);
    v
}

/// One line naming a frequency with the table: `G1 ch1 470.750 MHz`, or `hand 471.552 MHz` for a
/// frequency the table does not have.  Display only.
pub fn frequency_line(t: &ProfileTable, khz: u32, out: &mut String<24>) {
    match label_of(t, khz) {
        Some(l) => {
            let _ = write!(out, "{} {} MHz", l, khz_text(khz));
        }
        None => {
            let _ = write!(out, "hand {} MHz", khz_text(khz));
        }
    }
}

pub fn build_group_select(state: &UiState, settings: &Settings, out: &mut WidgetList) {
    out.push(Widget::Title(s("Group"))).ok();
    let Some(t) = state.plan_menus() else {
        out.push(Widget::Footer(s("L=back"))).ok();
        return;
    };
    let total = t.groups.len() as u8;
    let start = state.scroll_offset;
    let end = (start + VISIBLE_LIST_ROWS).min(total);
    for (visible_idx, gi) in (start..end).enumerate() {
        let g = &t.groups[gi as usize];
        let mut label: String<16> = String::new();
        let _ = label.push_str(g.name);
        // Every group spans the band (GroupKind::Band): the row says how many channels it has.
        let mut value: String<16> = String::new();
        let _ = write!(&mut value, "{} ch", g.channels_khz.len());
        out.push(Widget::Selector {
            row: 1 + visible_idx as u8,
            label,
            value,
            selected: state.cursor == gi,
            active: settings.chan_pick.map(|p| p.0) == Some(gi),
            editing: false,
        })
        .ok();
    }
    out.push(Widget::Footer(s("Cen=open  L=back"))).ok();
}

pub fn build_channel_select(state: &UiState, settings: &Settings, out: &mut WidgetList) {
    let Some(t) = state.plan_menus() else {
        return;
    };
    let g = state.chan_group;
    let mut title: String<24> = String::new();
    let _ = write!(
        &mut title,
        "Channel {}",
        t.groups.get(g as usize).map(|g| g.name).unwrap_or("?")
    );
    out.push(Widget::Title(title)).ok();
    let total = group_len(t, g);
    let start = state.scroll_offset;
    let end = (start + VISIBLE_LIST_ROWS).min(total);
    for (visible_idx, ci) in (start..end).enumerate() {
        let mut label: String<16> = String::new();
        let _ = write!(&mut label, "ch{}", ci + 1);
        let value = khz_text(channel_khz(t, g, ci).unwrap_or(0));
        out.push(Widget::Selector {
            row: 1 + visible_idx as u8,
            label,
            value,
            selected: state.cursor == ci,
            active: settings.chan_pick == Some((g, ci)),
            editing: false,
        })
        .ok();
    }
    out.push(Widget::Footer(s("Cen=apply  L=back"))).ok();
}

/// The Scan graph over the shown group's channels (the profile sweeps the same list).
pub fn build_scan(state: &UiState, settings: &Settings, out: &mut WidgetList) {
    let Some(t) = state.plan_menus() else {
        return;
    };
    let g = state.chan_group;
    let n = group_len(t, g).max(1);
    let cursor = state.cursor.min(n - 1);
    let rssi = state.scan.current_dbm[cursor as usize];
    let peak = state.scan.peak_dbm[cursor as usize];
    let mut title: String<32> = String::new();
    let _ = write!(
        &mut title,
        "{} ch{} {} ",
        t.groups.get(g as usize).map(|g| g.name).unwrap_or("?"),
        cursor + 1,
        khz_text(channel_khz(t, g, cursor).unwrap_or(0))
    );
    for (k, v) in [rssi, peak].iter().enumerate() {
        if k > 0 {
            let _ = title.push('/');
        }
        if *v == SCAN_NO_DATA {
            let _ = title.push_str("--");
        } else {
            let _ = write!(&mut title, "{}", v);
        }
    }
    let active = match settings.chan_pick {
        Some((pg, pc)) if pg == g => pc,
        _ => u8::MAX,
    };
    out.push(Widget::ScanGraph {
        channel_count: state.scan.channel_count,
        cursor: state.cursor,
        active,
        title,
    })
    .ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use osrf_chanplan_tables::table;

    fn press(d: Direction) -> JoystickEvent {
        JoystickEvent::Press(d)
    }
    fn si() -> &'static ProfileTable {
        table("us_part15", "si4463_dual_gapless").unwrap()
    }
    fn rack() -> UiState {
        UiState::with_role_bands(Role::Rack, BAND_PLANS, "Rack").with_chan_table(
            si(),
            true,
            471_552,
        )
    }
    fn menu_row(state: &UiState, label: &str) -> u8 {
        state
            .main_menu()
            .items
            .iter()
            .position(|i| i.label == label)
            .unwrap() as u8
    }
    /// Idle -> Menu -> the row labelled `label`.
    fn open(state: &mut UiState, settings: &mut Settings, label: &str) {
        let keys = KeyStore::new();
        state.handle_event(settings, &keys, press(Direction::Center));
        for _ in 0..menu_row(state, label) {
            state.handle_event(settings, &keys, press(Direction::Down));
        }
        state.handle_event(settings, &keys, press(Direction::Center));
    }

    #[test]
    fn the_rack_menu_has_groups_instead_of_band_plans() {
        let state = rack();
        let labels: heapless::Vec<&str, 16> =
            state.main_menu().items.iter().map(|i| i.label).collect();
        assert!(labels.contains(&"Channel") && !labels.contains(&"Band Plan"));
        // A pack with the table keeps its own menus: the table is for display there.
        let pack = UiState::with_role_bands(Role::Pack, BAND_PLANS, "").with_chan_table(
            si(),
            true,
            471_552,
        );
        assert!(pack.plan_menus().is_none());
        assert!(core::ptr::eq(pack.main_menu(), &MAIN_MENU_PACK));
    }

    #[test]
    fn picking_a_channel_goes_through_its_group() {
        let keys = KeyStore::new();
        let mut state = rack();
        let mut settings = Settings::default();
        assert_eq!(state.plan_frequency_khz(&settings), 471_552);
        open(&mut state, &mut settings, "Channel");
        assert_eq!(state.screen, ScreenId::GroupSelect);
        // Down to the third group (G3), open it, second channel.
        state.handle_event(&mut settings, &keys, press(Direction::Down));
        state.handle_event(&mut settings, &keys, press(Direction::Down));
        assert_eq!(
            state.handle_event(&mut settings, &keys, press(Direction::Center)),
            None
        );
        assert_eq!(state.screen, ScreenId::ChannelSelect);
        let mut w = WidgetList::new();
        build_screen(
            &mut state,
            &settings,
            &keys,
            &LinkStatus::default(),
            &AboutData::EMPTY,
            &mut w,
        );
        assert_eq!(w[0], Widget::Title(s("Channel G3")));
        state.handle_event(&mut settings, &keys, press(Direction::Down));
        let cmd = state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(
            cmd,
            Some(Command::ApplyPlanChannel {
                group: 2,
                channel: 1
            })
        );
        assert_eq!(settings.chan_pick, Some((2, 1)));
        assert_eq!(state.plan_frequency_khz(&settings), 486_650);
        // Back on the menu, past the group list.
        assert_eq!(state.screen, ScreenId::Menu);
        // The same pick again sends nothing.
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(state.screen, ScreenId::GroupSelect);
        assert_eq!(state.cursor, 2, "the group list opens on the picked group");
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(
            state.cursor, 1,
            "the channel list opens on the picked channel"
        );
        assert_eq!(
            state.handle_event(&mut settings, &keys, press(Direction::Center)),
            None
        );
        // Left from a channel list goes back to the groups without a pick.
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        state.handle_event(&mut settings, &keys, press(Direction::Center));
        state.handle_event(&mut settings, &keys, press(Direction::Left));
        assert_eq!(state.screen, ScreenId::GroupSelect);
    }

    #[test]
    fn scan_sweeps_the_picked_group_and_center_picks_from_it() {
        let keys = KeyStore::new();
        let mut state = rack();
        let mut settings = Settings {
            chan_pick: Some((4, 0)), // C1, four channels
            ..Settings::default()
        };
        open(&mut state, &mut settings, "Scan");
        assert_eq!(state.screen, ScreenId::Scan);
        assert_eq!(state.chan_group, 4);
        assert_eq!(state.scan.channel_count, 4);
        state.handle_event(&mut settings, &keys, press(Direction::Right));
        state.handle_event(&mut settings, &keys, press(Direction::Right));
        let cmd = state.handle_event(&mut settings, &keys, press(Direction::Center));
        assert_eq!(
            cmd,
            Some(Command::ApplyPlanChannel {
                group: 4,
                channel: 2
            })
        );
        assert_eq!(state.plan_frequency_khz(&settings), 490_650);
    }

    #[test]
    fn frequency_lines_name_table_channels_only() {
        let mut l: String<24> = String::new();
        frequency_line(si(), 472_000, &mut l);
        assert_eq!(l.as_str(), "G1 ch1 472.000 MHz");
        let mut l: String<24> = String::new();
        frequency_line(si(), 471_552, &mut l);
        assert_eq!(l.as_str(), "hand 471.552 MHz");
    }

    #[test]
    fn band_plan_builds_are_unchanged() {
        let keys = KeyStore::new();
        let mut state = UiState::with_role_bands(Role::Rack, BAND_PLANS, "Rack");
        let mut settings = Settings::default();
        assert!(core::ptr::eq(state.main_menu(), &MAIN_MENU_RACK));
        open(&mut state, &mut settings, "Channel");
        assert_eq!(state.screen, ScreenId::ChannelSelect);
        state.handle_event(&mut settings, &keys, press(Direction::Down));
        assert_eq!(
            state.handle_event(&mut settings, &keys, press(Direction::Center)),
            Some(Command::ApplyChannel(1))
        );
        assert_eq!(settings.chan_pick, None);
    }
}
