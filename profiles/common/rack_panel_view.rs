// SPDX-License-Identifier: AGPL-3.0-or-later
#[inline(never)]
#[cfg_attr(feature = "panel-cold-ocram", link_section = ".osrf_cold")]
pub(crate) fn from_status(status: osrf_ui::rack::RackView) -> RackView {
    let mut view = RackView::empty();
    view.levels = status.levels;
    view.routes[..status.routes.len()].copy_from_slice(&status.routes);
    view.labels[..status.labels.len()].copy_from_slice(&status.labels);
    view.mix_ids[..status.mix_ids.len()].copy_from_slice(&status.mix_ids);
    if status.mix_metered {
        for (l, p) in view.mix_levels.iter_mut().zip(status.mix_peaks.iter()) {
            *l = (osrf_app_audio_link::meter_level(p.0 as i32), osrf_app_audio_link::meter_level(p.1 as i32));
        }
        view.mix_metered = true;
    }
    view.master_supported = true;
    view.name_supported = true;
    for (i, master) in view.masters.iter_mut().enumerate() {
        if let Some(value) = osrf_audio::gain::MASTER.get(i) {
            *master = value;
        }
    }
    for width in status.mixes {
        let _ = view.mixes.push(match width {
            osrf_link_mode::Width::Mono => Width::Mono,
            osrf_link_mode::Width::Stereo => Width::Stereo,
        });
    }
    let mut radio = Radio::new(
        0,
        view.mixes.len() as u8,
        RACK_LINK.channel_khz.load(Ordering::Relaxed),
    );
    radio.frequency_editable = true;
    radio.step_khz = 25;
    radio.min_khz = 470_000 + carrier_khz().div_ceil(2);
    radio.max_khz = 608_000 - carrier_khz().div_ceil(2);
    #[cfg(feature = "native-layout")]
    if let Some(state) = RACK_LINK.layouts.snapshot() {
        if let Some(mode) = osrf_link_mode::MENU.get(state.layout.mode as usize) {
            let _ = radio.profile.push_str(mode.name);
        }
    }
    // The operator's channel-plan pick, as the rack holds it for the frequency the radio is on
    // (`radio_selection`, the including module's); never inferred from the frequency.
    if let Some((group, channel)) = radio_selection(radio.khz) {
        radio.group = group;
        radio.channel = Some(channel);
    }
    let _ = view.radios.push(radio);
    for slot in status.slots {
        let _ = view.slots.push(Slot {
            name: slot.name,
            first: slot.first,
            channels: slot.channels,
            lock: slot.lock,
        });
    }
    view
}

