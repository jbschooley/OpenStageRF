// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
//! Settings persistence for every unit (MIDI and audio, T114 and Pico 2).
//!
//! Each [`Settings`] field gets its own `sequential-storage` key in the
//! board's settings flash region.  Per-field keys mean an `Apply*`
//! command only rewrites the changed field.  Boards supply the region
//! (`SETTINGS_RANGE`) and a flash implementing
//! `embedded_storage_async::nor_flash::MultiwriteNorFlash`.

use core::ops::Range;

use osrf_ui::{band_plan_from_storage_id, band_plan_storage_id, BandPlan, Settings};
use sequential_storage::cache::NoCache;
use sequential_storage::map;

// Wear: at our write cadence the cost is negligible.
//
// Schema (key → value type):
//   KEY_CHANNEL         → u32     channel index in the active band plan
//   KEY_BAND_PLAN       → u32     band_plan_storage_id (hash of plan id)
//   KEY_TX_POWER        → i32     dBm, range MIN_TX_POWER_DBM..=MAX_TX_POWER_DBM
//   KEY_ACTIVE_KEY_FP   → u32     fingerprint, 0 = "no key" (== `None`)
//   KEY_SOFT_OFF_INTENT → u32     1 if last run entered soft-off; 0 otherwise.
//                                 Survives brown-out + battery-pull (unlike the
//                                 RAM-based wakeflag in the board crate),
//                                 which is what makes the brief-charging-frame
//                                 work when USB plug causes a brown-out reset.
//   KEY_MIX             → u32     audio pack: mix index in the rack's layout
//   KEY_LISTEN          → u32     audio pack: index into `osrf_ui::audio::LISTEN_MODES`
//   KEY_VOLUME          → u32     audio pack: headphone volume, 0..=100
//   KEY_LINK_MODE       → u32     audio rack: link mode id (`osrf_link_mode::id`)
//   KEY_ROUTES_A/B      → u32     audio rack: mixes 0–1 / 2–3 as (left, right) bytes
//                                 per mix, `osrf_ui::rack::NO_INPUT` for silence
//   KEY_MIX_REF         → u32     audio pack: the picked mix as the rack names it,
//                                 `osrf_ui::audio::mix_ref` (fingerprint << 8 | mix id), 0 = none
//   KEY_CHAN_PICK + 2c  → u32     audio rack, radio c (0, 1): the channel-plan pick's group key
//   KEY_CHAN_PICK + 2c+1→ u32     ... and its channel frequency, kHz
//                                 (`osrf_chanplan_tables::Selection::to_words`; 0, 0 = no pick)

pub const KEY_CHANNEL: u8 = 0;
pub const KEY_BAND_PLAN: u8 = 1;
pub const KEY_TX_POWER: u8 = 2;
pub const KEY_ACTIVE_KEY_FP: u8 = 3;
pub const KEY_SOFT_OFF_INTENT: u8 = 4;
pub const KEY_MIX: u8 = 5;
pub const KEY_LISTEN: u8 = 6;
pub const KEY_VOLUME: u8 = 7;
pub const KEY_LINK_MODE: u8 = 8;
pub const KEY_ROUTES_A: u8 = 9;
pub const KEY_ROUTES_B: u8 = 10;
pub const KEY_MIX_REF: u8 = 11;
/// First of the channel-plan pick keys: two per radio (12, 13 for radio 0; 14, 15 for radio 1).
pub const KEY_CHAN_PICK: u8 = 12;
/// Radios a unit stores a channel-plan pick for.
pub const CHAN_PICK_RADIOS: u8 = 2;

/// Scratch buffer size for sequential-storage's record assembly.
/// 64 B is comfortable for any of our values (max payload is u32 ≈
/// 4 B plus overhead).
pub const PERSIST_BUF_LEN: usize = 64;

/// Read all `Settings` fields from flash and apply to `settings`.
/// Fields not present in flash stay at whatever default the caller
/// seeded `settings` with.  Errors logged but not propagated —
/// persistence failures fall back to defaults, not fatal.
pub async fn load_settings<F>(flash: &mut F, range: Range<u32>, settings: &mut Settings)
where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    let mut buf = [0u8; PERSIST_BUF_LEN];
    let mut cache = NoCache::new();

    match map::fetch_item::<u8, u32, _>(flash, range.clone(), &mut cache, &mut buf, &KEY_CHANNEL)
        .await
    {
        Ok(Some(v)) => settings.channel = v as u8,
        Ok(None) => defmt::info!("persist: no stored channel, using default"),
        Err(e) => defmt::warn!(
            "persist: load channel failed: {:?}",
            defmt::Debug2Format(&e)
        ),
    }
    match map::fetch_item::<u8, u32, _>(flash, range.clone(), &mut cache, &mut buf, &KEY_BAND_PLAN)
        .await
    {
        Ok(Some(v)) => match band_plan_from_storage_id(v) {
            Some(p) => settings.band_plan = p,
            None => defmt::warn!(
                "persist: stored band_plan id {} not in this build, using default",
                v
            ),
        },
        Ok(None) => defmt::info!("persist: no stored band_plan, using default"),
        Err(e) => defmt::warn!(
            "persist: load band_plan failed: {:?}",
            defmt::Debug2Format(&e)
        ),
    }
    match map::fetch_item::<u8, i32, _>(flash, range.clone(), &mut cache, &mut buf, &KEY_TX_POWER)
        .await
    {
        Ok(Some(v)) => settings.tx_power_dbm = v as i8,
        Ok(None) => defmt::info!("persist: no stored tx_power, using default"),
        Err(e) => defmt::warn!(
            "persist: load tx_power failed: {:?}",
            defmt::Debug2Format(&e)
        ),
    }
    match map::fetch_item::<u8, u32, _>(
        flash,
        range.clone(),
        &mut cache,
        &mut buf,
        &KEY_ACTIVE_KEY_FP,
    )
    .await
    {
        Ok(Some(0)) => settings.active_key_fp = None,
        Ok(Some(v)) => settings.active_key_fp = Some(v),
        Ok(None) => defmt::info!("persist: no stored active_key_fp, using default"),
        Err(e) => defmt::warn!("persist: load key_fp failed: {:?}", defmt::Debug2Format(&e)),
    }
    // Audio settings: absent on a MIDI unit, present once a pack or rack
    // has changed one.  Out-of-range stored values fall back to defaults.
    for (key, what) in [
        (KEY_MIX, "mix"),
        (KEY_LISTEN, "listen"),
        (KEY_VOLUME, "volume"),
        (KEY_LINK_MODE, "link_mode"),
        (KEY_MIX_REF, "mix_ref"),
    ] {
        match map::fetch_item::<u8, u32, _>(flash, range.clone(), &mut cache, &mut buf, &key).await
        {
            Ok(Some(v)) => match key {
                KEY_MIX if (v as usize) < osrf_link_mode::QUAD_MONO.len() => settings.mix = v as u8,
                KEY_LISTEN if (v as usize) < osrf_ui::audio::LISTEN_MODES.len() => {
                    settings.listen = osrf_ui::audio::LISTEN_MODES[v as usize]
                }
                KEY_VOLUME if v <= 100 => settings.volume = v as u8,
                KEY_LINK_MODE if osrf_link_mode::by_id(v as u8).is_some() => {
                    settings.link_mode = v as u8
                }
                KEY_MIX_REF => settings.mix_ref = v,
                _ => defmt::warn!(
                    "persist: stored {} = {} out of range, using default",
                    what,
                    v
                ),
            },
            Ok(None) => {}
            Err(e) => defmt::warn!(
                "persist: load {} failed: {:?}",
                what,
                defmt::Debug2Format(&e)
            ),
        }
    }

    // Rack routes: two words of four channel bytes each; only applied
    // when both are present.
    let mut routes = [0u32; 2];
    let mut have = 0;
    for (i, key) in [KEY_ROUTES_A, KEY_ROUTES_B].iter().enumerate() {
        match map::fetch_item::<u8, u32, _>(flash, range.clone(), &mut cache, &mut buf, key).await {
            Ok(Some(v)) => {
                routes[i] = v;
                have += 1;
            }
            Ok(None) => {}
            Err(e) => defmt::warn!("persist: load routes failed: {:?}", defmt::Debug2Format(&e)),
        }
    }
    if have == 2 {
        settings.routes[..ROUTES_KEPT].copy_from_slice(&unpack_routes(routes));
    }

    defmt::info!(
        "persist: loaded ch={} plan_id={=u32:08x} pwr={} key_fp={:?}",
        settings.channel,
        band_plan_storage_id(settings.band_plan),
        settings.tx_power_dbm,
        settings.active_key_fp,
    );
}

async fn save_u32<F>(flash: &mut F, range: Range<u32>, key: u8, value: u32, what: &str)
where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    let mut buf = [0u8; PERSIST_BUF_LEN];
    let mut cache = NoCache::new();
    if let Err(e) =
        map::store_item::<u8, u32, _>(flash, range, &mut cache, &mut buf, &key, &value).await
    {
        defmt::warn!(
            "persist: save {} failed: {:?}",
            what,
            defmt::Debug2Format(&e)
        );
    }
}

async fn save_i32<F>(flash: &mut F, range: Range<u32>, key: u8, value: i32, what: &str)
where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    let mut buf = [0u8; PERSIST_BUF_LEN];
    let mut cache = NoCache::new();
    if let Err(e) =
        map::store_item::<u8, i32, _>(flash, range, &mut cache, &mut buf, &key, &value).await
    {
        defmt::warn!(
            "persist: save {} failed: {:?}",
            what,
            defmt::Debug2Format(&e)
        );
    }
}

pub async fn save_channel<F>(flash: &mut F, range: Range<u32>, ch: u8)
where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    save_u32(flash, range, KEY_CHANNEL, ch as u32, "channel").await;
}

pub async fn save_band_plan<F>(flash: &mut F, range: Range<u32>, plan: BandPlan)
where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    save_u32(
        flash,
        range,
        KEY_BAND_PLAN,
        band_plan_storage_id(plan),
        "band_plan",
    )
    .await;
}

pub async fn save_tx_power<F>(flash: &mut F, range: Range<u32>, dbm: i8)
where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    save_i32(flash, range, KEY_TX_POWER, dbm as i32, "tx_power").await;
}

pub async fn save_active_key<F>(flash: &mut F, range: Range<u32>, fp: Option<u32>)
where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    save_u32(flash, range, KEY_ACTIVE_KEY_FP, fp.unwrap_or(0), "key_fp").await;
}

pub async fn save_mix<F>(flash: &mut F, range: Range<u32>, mix: u8)
where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    save_u32(flash, range, KEY_MIX, mix as u32, "mix").await;
}

/// Audio pack: the picked mix's reference (`osrf_ui::audio::mix_ref`), kept with the position
/// ([`save_mix`]) so the pack finds its mix again after a power cycle.
pub async fn save_mix_ref<F>(flash: &mut F, range: Range<u32>, mix_ref: u32)
where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    save_u32(flash, range, KEY_MIX_REF, mix_ref, "mix_ref").await;
}

pub async fn save_listen<F>(flash: &mut F, range: Range<u32>, listen: osrf_link_mode::Listen)
where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    save_u32(
        flash,
        range,
        KEY_LISTEN,
        osrf_ui::audio::listen_index(listen) as u32,
        "listen",
    )
    .await;
}

pub async fn save_volume<F>(flash: &mut F, range: Range<u32>, volume: u8)
where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    save_u32(flash, range, KEY_VOLUME, volume as u32, "volume").await;
}

pub async fn save_link_mode<F>(flash: &mut F, range: Range<u32>, mode: u8)
where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    save_u32(flash, range, KEY_LINK_MODE, mode as u32, "link_mode").await;
}

/// Routes kept in flash: the first four mixes' (the rack's input router feeds four,
/// `osrf_audio::MAX_MIXES`; the UI holds up to eight).
const ROUTES_KEPT: usize = 4;

fn pack_routes(routes: &[(u8, u8)]) -> [u32; 2] {
    let w = |a: (u8, u8), b: (u8, u8)| {
        (a.0 as u32) | ((a.1 as u32) << 8) | ((b.0 as u32) << 16) | ((b.1 as u32) << 24)
    };
    let r = |i: usize| routes.get(i).copied().unwrap_or((0xFF, 0xFF));
    [w(r(0), r(1)), w(r(2), r(3))]
}

fn unpack_routes(words: [u32; 2]) -> [(u8, u8); ROUTES_KEPT] {
    let r = |w: u32, s: u32| ((w >> s) as u8, (w >> (s + 8)) as u8);
    [
        r(words[0], 0),
        r(words[0], 16),
        r(words[1], 0),
        r(words[1], 16),
    ]
}

/// Audio rack: which input channels feed each mix (the first four are kept).
pub async fn save_routes<F>(flash: &mut F, range: Range<u32>, routes: &[(u8, u8)])
where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    let words = pack_routes(routes);
    save_u32(flash, range.clone(), KEY_ROUTES_A, words[0], "routes").await;
    save_u32(flash, range, KEY_ROUTES_B, words[1], "routes").await;
}

/// Audio rack: radio `radio`'s channel-plan pick, `None` for none (the configured frequency).
pub async fn save_chan_pick<F>(
    flash: &mut F,
    range: Range<u32>,
    radio: u8,
    pick: Option<osrf_chanplan_tables::Selection>,
) where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    let words = chan_pick_words(pick);
    let key = KEY_CHAN_PICK + 2 * radio.min(CHAN_PICK_RADIOS - 1);
    save_u32(flash, range.clone(), key, words[0], "chan_pick").await;
    save_u32(flash, range, key + 1, words[1], "chan_pick").await;
}

/// Audio rack: radio `radio`'s stored channel-plan pick, if there is one and this build's tables
/// still have that channel.  A pick the tables lost is dropped, never moved to another channel
/// (the caller falls back to the configured frequency).
pub async fn load_chan_pick<F>(
    flash: &mut F,
    range: Range<u32>,
    radio: u8,
) -> Option<osrf_chanplan_tables::Selection>
where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    let mut buf = [0u8; PERSIST_BUF_LEN];
    let mut cache = NoCache::new();
    let key = KEY_CHAN_PICK + 2 * radio.min(CHAN_PICK_RADIOS - 1);
    let mut words = [0u32; 2];
    for (i, k) in [key, key + 1].iter().enumerate() {
        match map::fetch_item::<u8, u32, _>(flash, range.clone(), &mut cache, &mut buf, k).await {
            Ok(Some(v)) => words[i] = v,
            Ok(None) => return None,
            Err(e) => {
                defmt::warn!(
                    "persist: load chan_pick failed: {:?}",
                    defmt::Debug2Format(&e)
                );
                return None;
            }
        }
    }
    let pick = chan_pick_from_words(words);
    if pick.is_none() && words != [0, 0] {
        defmt::warn!("persist: stored channel pick not in this build's tables, dropped");
    }
    pick
}

/// The two stored words of a pick; `[0, 0]` for none.
pub fn chan_pick_words(pick: Option<osrf_chanplan_tables::Selection>) -> [u32; 2] {
    pick.map(|s| s.to_words()).unwrap_or([0, 0])
}

/// The pick two stored words name, if this build's tables have it.
pub fn chan_pick_from_words(words: [u32; 2]) -> Option<osrf_chanplan_tables::Selection> {
    if words == [0, 0] {
        return None;
    }
    osrf_chanplan_tables::Selection::from_words(words)
}

/// Persist the soft-off intent flag.  Set from [`enter_soft_off`]
/// just before the system-off SVC.  Flash-backed because USB-plug
/// events sometimes brown-out the chip on the T114 (TP4054 mode-
/// switch transient or ESD on the cable shield) — RAM wakeflag is
/// wiped, but flash survives, so the next boot still recognises
/// "we meant to be off."
pub async fn save_soft_off_intent<F>(flash: &mut F, range: Range<u32>, intent: bool)
where
    F: embedded_storage_async::nor_flash::MultiwriteNorFlash,
{
    save_u32(
        flash,
        range,
        KEY_SOFT_OFF_INTENT,
        if intent { 1 } else { 0 },
        "soft_off_intent",
    )
    .await;
}

#[cfg(test)]
mod tests;

/// Versioned CRC journal record for the Teensy rack's stable-id name overrides.
pub mod mix_names;
pub mod rack_settings;
/// The VisionCB rack's event log records and ring (rack_rt1176 `rack_log`).
pub mod rack_log;

pub mod keyed;
