// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Si4463 stream carriers a profile's `[audio] carrier_mode` names (`configs/README.md`),
//! one table for both audio apps' build scripts.
//!
//! * `dual_gapless` (the default): the 996 kb/s dual carrier received raw at exactly 3000
//!   periods a second, control in band on one bit of every block (`osrf_audio::control`
//!   `BitSchedule`): no period carries anything but audio.
//! * `narrow`: one stereo mix at 660 kb/s on ~0.9 MHz, bench only (radio-profile bench B1).  It
//!   still gives periods to the beacon and labels: not a shipping carrier.
//!
//! `dual` (packet-handler headers, control blocks in place of audio blocks) and `dual_raw` (the
//! same without headers) were retired on 2026-10-16: a profile
//! that names either is refused with a message naming `dual_gapless`, not mapped to it, since
//! the air format differs (symbol rate and control) and a silent mapping would hide that.

/// A carrier a profile can name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CarrierMode {
    DualGapless,
    Narrow,
}

/// The carrier a profile gets when it names none.
pub const DEFAULT: CarrierMode = CarrierMode::DualGapless;

/// Names no longer accepted, each with the reason a refusal gives.
pub const RETIRED: &[&str] = &["dual", "dual_raw"];

/// Why a `carrier_mode` name is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CarrierModeError<'a> {
    /// A retired carrier (`dual`, `dual_raw`).
    Retired(&'a str),
    /// Not a carrier this build has ever had.
    Unknown(&'a str),
}

impl core::fmt::Display for CarrierModeError<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            CarrierModeError::Retired(n) => write!(
                f,
                "audio.carrier_mode = {n:?} was retired on 2026-10-16: it sent the beacon and labels \
                 in place of audio blocks; use \"dual_gapless\", which \
                 carries control in band"
            ),
            CarrierModeError::Unknown(n) => {
                write!(f, "audio.carrier_mode = {n:?}; expected \"dual_gapless\" or \"narrow\"")
            }
        }
    }
}

impl CarrierMode {
    /// The carrier `name` names, or why it is refused.
    pub fn parse(name: &str) -> Result<CarrierMode, CarrierModeError<'_>> {
        match name {
            "dual_gapless" => Ok(CarrierMode::DualGapless),
            "narrow" => Ok(CarrierMode::Narrow),
            n if RETIRED.contains(&n) => Err(CarrierModeError::Retired(n)),
            n => Err(CarrierModeError::Unknown(n)),
        }
    }
    /// The config name.
    pub const fn name(self) -> &'static str {
        match self {
            CarrierMode::DualGapless => "dual_gapless",
            CarrierMode::Narrow => "narrow",
        }
    }
    /// The `osrf_phy_si446x_stream::StreamConfig` (and `osrf_radio_si446x::Setup`) constant.
    pub const fn stream_config(self) -> &'static str {
        match self {
            CarrierMode::DualGapless => "DUAL_470_GAPLESS",
            CarrierMode::Narrow => "NARROW_470",
        }
    }
    /// Control rides in band (one bit of every block), no period given to it.
    pub const fn in_band_control(self) -> bool {
        matches!(self, CarrierMode::DualGapless)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_carriers_are_refused_by_name() {
        for n in ["dual", "dual_raw"] {
            let e = CarrierMode::parse(n).unwrap_err();
            assert_eq!(e, CarrierModeError::Retired(n));
            let mut s = Buf { b: [0; 512], n: 0 };
            core::fmt::write(&mut s, format_args!("{e}")).unwrap();
            let msg = s.as_str();
            assert!(msg.contains("retired") && msg.contains("dual_gapless"), "{msg}");
        }
        assert_eq!(CarrierMode::parse("dual_fast"), Err(CarrierModeError::Unknown("dual_fast")));
    }

    #[test]
    fn kept_carriers_parse() {
        for m in [CarrierMode::DualGapless, CarrierMode::Narrow] {
            assert_eq!(CarrierMode::parse(m.name()), Ok(m));
        }
        assert_eq!(DEFAULT, CarrierMode::DualGapless);
        assert!(CarrierMode::DualGapless.in_band_control());
        assert!(!CarrierMode::Narrow.in_band_control());
        assert_eq!(CarrierMode::DualGapless.stream_config(), "DUAL_470_GAPLESS");
        assert_eq!(CarrierMode::Narrow.stream_config(), "NARROW_470");
    }

    /// A fixed buffer to format into (the crate is `no_std`).
    struct Buf {
        b: [u8; 512],
        n: usize,
    }
    impl Buf {
        fn as_str(&self) -> &str {
            core::str::from_utf8(&self.b[..self.n]).unwrap()
        }
    }
    impl core::fmt::Write for Buf {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let end = self.n + s.len();
            if end > self.b.len() {
                return Err(core::fmt::Error);
            }
            self.b[self.n..end].copy_from_slice(s.as_bytes());
            self.n = end;
            Ok(())
        }
    }
}
