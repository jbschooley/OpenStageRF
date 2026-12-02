// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Studio ADC's (PCM1863's) set-up from the build environment, as the single-core VisionCB
//! rack's `studio_adc.rs` read it (161284dc), for the core that owns the ADC (the M4):
//!
//! * `OSRF_RACK_ADC_INPUT` = `balanced` (default) | `unbalanced` | `unbalanced2`
//! * `OSRF_RACK_ADC_GAIN_DB` = -12..40 (default 0)
//! * `OSRF_RACK_ADC_LED` = 1 | 0 (default on)
//! * `OSRF_RACK_ADC_FIR` = 1 for the FIR decimation filter (default: the low-latency IIR)
//!
//! (`OSRF_RACK_ADC_STATUS_SECS`, the periodic status log, has no M4 equivalent: the M4 does not
//! log.)  The M7's build script reruns the M4's build when any of these change.

use osrf_driver_audio_pcm186x::{Config, Gain, Input};

const fn eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// A signed build-time number.
const fn parse_i32(s: &str) -> i32 {
    let b = s.as_bytes();
    let neg = !b.is_empty() && b[0] == b'-';
    let mut i = neg as usize;
    let mut n = 0i32;
    assert!(i < b.len(), "OSRF_RACK_ADC_GAIN_DB must be a number");
    while i < b.len() {
        assert!(b[i] >= b'0' && b[i] <= b'9', "OSRF_RACK_ADC_GAIN_DB must be a number");
        n = n * 10 + (b[i] - b'0') as i32;
        i += 1;
    }
    if neg {
        -n
    } else {
        n
    }
}

const fn flag(v: Option<&str>) -> Option<bool> {
    match v {
        Some(v) => Some(eq(v, "1")),
        None => None,
    }
}

const INPUT: Input = match option_env!("OSRF_RACK_ADC_INPUT") {
    None => Input::Balanced,
    Some(v) if eq(v, "balanced") => Input::Balanced,
    Some(v) if eq(v, "unbalanced") => Input::Unbalanced1,
    Some(v) if eq(v, "unbalanced2") => Input::Unbalanced2,
    Some(_) => panic!("OSRF_RACK_ADC_INPUT is balanced, unbalanced or unbalanced2"),
};
const GAIN_DB: i32 = match option_env!("OSRF_RACK_ADC_GAIN_DB") {
    Some(v) => parse_i32(v),
    None => 0,
};
const _: () = assert!(GAIN_DB >= -12 && GAIN_DB <= 40, "OSRF_RACK_ADC_GAIN_DB is -12..40");

pub const CONFIG: Config = Config {
    input: INPUT,
    gain: Gain::from_db(GAIN_DB),
    led: match flag(option_env!("OSRF_RACK_ADC_LED")) {
        Some(on) => on,
        None => true,
    },
    low_latency_filter: match flag(option_env!("OSRF_RACK_ADC_FIR")) {
        Some(fir) => !fir,
        None => true,
    },
    ..Config::STUDIO_ADC
};
