// SPDX-License-Identifier: AGPL-3.0-or-later
//! `cargo chanplan plan VENUE.toml`: one plan for a venue.
//!
//! ```toml
//! region = "us_part15"                 # us_part15, us_part15_hawaii, us_part74
//! profile = "fg23_4g1m"                # a built-in profile, or describe one in [device]
//! excluded_tv = [15, 22]               # TV channels on air locally (operator-entered)
//! forbidden_mhz = [[479.95, 480.05]]   # clock harmonics, known interferers
//! product_width = "occupied"           # or "skirt" (-30 dB widths) or "point"
//! limit_mhz = [470.0, 608.0]           # optional: plan only inside this span
//! hardware = "teensy_bench"            # optional: a hardware set, or platforms separated by
//!                                      # commas ("teensy41_rack,pico2_pack,si4463_module");
//!                                      # its spurs are kept out (docs/rf/channel_plan.md §6)
//! spur_policy = "data"                 # optional: data (each line's own), exclude or flag
//!
//! [device]                             # optional: a device that is not built in
//! name = "my_iem"
//! class = "wmas"                       # or "wireless_mic"
//! occupied_khz = 1000
//! skirt_khz = 1400
//! tuning_mhz = [[470.0, 608.0]]
//! raster_khz = 25
//! min_edge_mhz = 470.0                 # default 470.0: nothing below 470 MHz, edges included
//! guards_khz = { tx_tx = 300, im3_2tx = 100, im3_3tx = 100, im5_2tx = 0, forbidden = 100 }
//!
//! [[fixed]]                            # other systems' carriers already on air
//! name = "ULX-D 1"
//! centre_mhz = 482.125
//! occupied_khz = 200
//! guards_khz = { tx_tx = 100, im3_2tx = 25, im3_3tx = 25 }
//! ```

use serde::Deserialize;

use osrf_chanplan::device::{
    builtin_by_name, Class, Device, Guards, Spectrum, OSRF_EDGE_MARGIN, OSRF_GUARDS, OSRF_MIN_EDGE,
};
use osrf_chanplan::imd::{Carrier, Options, WidthBasis};
use osrf_chanplan::region::region_by_name;
use osrf_chanplan::{Hz, Span, KHZ, MHZ};

use crate::rig::{self, Rig};
use crate::{plan_profile, render, Settings, SETTINGS};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Venue {
    region: String,
    profile: Option<String>,
    #[serde(default)]
    excluded_tv: Vec<u8>,
    #[serde(default)]
    forbidden_mhz: Vec<[f64; 2]>,
    product_width: Option<String>,
    limit_mhz: Option<[f64; 2]>,
    hardware: Option<String>,
    spur_policy: Option<String>,
    device: Option<DeviceIn>,
    #[serde(default)]
    fixed: Vec<FixedIn>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct GuardsIn {
    tx_tx: Option<f64>,
    im3_2tx: Option<f64>,
    im3_3tx: Option<f64>,
    im5_2tx: Option<f64>,
    im5_3tx: Option<f64>,
    im7_2tx: Option<f64>,
    forbidden: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceIn {
    name: String,
    class: String,
    occupied_khz: f64,
    #[serde(default)]
    skirt_khz: f64,
    tuning_mhz: Vec<[f64; 2]>,
    #[serde(default = "default_raster")]
    raster_khz: f64,
    min_edge_mhz: Option<f64>,
    #[serde(default)]
    guards_khz: GuardsIn,
}

fn default_raster() -> f64 {
    25.0
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixedIn {
    name: String,
    centre_mhz: f64,
    occupied_khz: f64,
    #[serde(default)]
    skirt_khz: f64,
    #[serde(default)]
    guards_khz: GuardsIn,
}

fn hz_mhz(x: f64) -> Hz {
    (x * MHZ as f64).round() as Hz
}
fn hz_khz(x: f64) -> Hz {
    (x * KHZ as f64).round() as Hz
}

/// Unset guards: the OpenStageRF defaults for our own device; for other systems' carriers only
/// what is given (a missing order is not checked against them).
fn guards(g: &GuardsIn, base: Option<Guards>) -> Guards {
    let b = base.unwrap_or(Guards {
        tx_tx: 0,
        im3_2tx: None,
        im3_3tx: None,
        im5_2tx: None,
        im5_3tx: None,
        im7_2tx: None,
        forbidden: 0,
    });
    let opt = |v: Option<f64>, d: Option<Hz>| v.map(hz_khz).or(d);
    Guards {
        tx_tx: g.tx_tx.map(hz_khz).unwrap_or(b.tx_tx),
        im3_2tx: opt(g.im3_2tx, b.im3_2tx),
        im3_3tx: opt(g.im3_3tx, b.im3_3tx),
        im5_2tx: opt(g.im5_2tx, b.im5_2tx),
        im5_3tx: opt(g.im5_3tx, b.im5_3tx),
        im7_2tx: opt(g.im7_2tx, b.im7_2tx),
        forbidden: g.forbidden.map(hz_khz).unwrap_or(b.forbidden),
    }
}

fn leak<T>(t: T) -> &'static T {
    Box::leak(Box::new(t))
}

pub fn run(path: &str) -> Result<String, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let v: Venue = toml::from_str(&text).map_err(|e| format!("{path}: {e}"))?;
    let region =
        region_by_name(&v.region).ok_or_else(|| format!("unknown region `{}`", v.region))?;
    let dev: &'static Device<'static> = match (&v.profile, &v.device) {
        (Some(name), None) => {
            builtin_by_name(name).ok_or_else(|| format!("unknown profile `{name}`"))?
        }
        (None, Some(d)) => {
            let class = match d.class.as_str() {
                "wmas" => Class::Wmas,
                "wireless_mic" => Class::WirelessMic,
                c => return Err(format!("unknown class `{c}`")),
            };
            let tuning: Vec<Span> = d
                .tuning_mhz
                .iter()
                .map(|r| Span::new(hz_mhz(r[0]), hz_mhz(r[1])))
                .collect();
            leak(Device {
                name: leak(d.name.clone()).as_str(),
                radio_profile: "",
                summary: "venue file device",
                class,
                spectrum: Spectrum {
                    occupied: hz_khz(d.occupied_khz),
                    skirt: hz_khz(d.skirt_khz),
                    mask40: 0,
                },
                tuning: Box::leak(tuning.into_boxed_slice()),
                min_edge: d.min_edge_mhz.map(hz_mhz).unwrap_or(OSRF_MIN_EDGE),
                edge_margin: OSRF_EDGE_MARGIN,
                raster: hz_khz(d.raster_khz),
                guards: guards(&d.guards_khz, Some(OSRF_GUARDS)),
                provisional: true,
                source: "venue file",
            })
        }
        _ => return Err("give exactly one of `profile` or `[device]`".into()),
    };
    let fixed: Vec<Carrier<'static>> = v
        .fixed
        .iter()
        .map(|f| {
            let d = leak(Device {
                name: leak(f.name.clone()).as_str(),
                radio_profile: "",
                summary: "other system",
                class: Class::WirelessMic,
                spectrum: Spectrum {
                    occupied: hz_khz(f.occupied_khz),
                    skirt: hz_khz(f.skirt_khz),
                    mask40: 0,
                },
                tuning: &[],
                min_edge: 0,
                edge_margin: 0,
                raster: 0,
                guards: guards(&f.guards_khz, None),
                provisional: true,
                source: "venue file",
            });
            Carrier::new(hz_mhz(f.centre_mhz), d)
        })
        .collect();
    let basis = match v.product_width.as_deref() {
        None | Some("occupied") => WidthBasis::Occupied,
        Some("skirt") => WidthBasis::Skirt,
        Some("point") => WidthBasis::Point,
        Some(o) => return Err(format!("product_width `{o}`: occupied, skirt or point")),
    };
    let forbidden: Vec<Span> = v
        .forbidden_mhz
        .iter()
        .map(|r| Span::new(hz_mhz(r[0]), hz_mhz(r[1])))
        .collect();
    let limit = v
        .limit_mhz
        .map(|r| Span::new(hz_mhz(r[0]), hz_mhz(r[1])))
        .unwrap_or(SETTINGS.limit);
    let s = Settings { limit, ..SETTINGS };
    let rig = match &v.hardware {
        Some(h) => rig::by_name(h, &rig::default_spur_dir())?,
        None => Rig::none(),
    };
    let rule = rig::SpurRule::parse(v.spur_policy.as_deref().unwrap_or("data"))?;
    let spurs = rig::spurs_of(&rig, limit, rule);
    let p = plan_profile(
        dev,
        region,
        rig,
        spurs,
        v.excluded_tv,
        forbidden,
        fixed,
        Options { basis },
        &s,
    );
    Ok(render::markdown(&p))
}
