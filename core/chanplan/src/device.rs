// SPDX-License-Identifier: AGPL-3.0-or-later
//! Device profiles: what a transmitter occupies, where its synthesizer can go, and how much
//! clearance its receivers need.  Everything is data so other vendors' gear can be described the
//! same way.

use crate::{Hz, Span, KHZ, MHZ};

/// The regulatory class a device's carriers fall in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Single-channel wireless microphone or IEM (US: at most 200 kHz).
    WirelessMic,
    /// Wireless multichannel audio system (wideband digital).
    Wmas,
}

impl Class {
    pub const fn label(self) -> &'static str {
        match self {
            Class::WirelessMic => "wireless_mic",
            Class::Wmas => "wmas",
        }
    }
}

/// What one carrier occupies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spectrum {
    /// Declared (occupied) bandwidth B: the width the rules place, and the victim's channel when
    /// another product lands near it.
    pub occupied: Hz,
    /// Width at -30 dB below the peak, 0 when not known (the occupied width is used).  Used for
    /// product spans when `imd::WidthBasis::Skirt` is chosen.
    pub skirt: Hz,
    /// Width at -40 dB, 0 when not known.  Reported only: the ETSI EN 300 422-1 Figure 3 mask
    /// wants -40 dB at +-B/2, so a declared B under this width is a mask question.
    pub mask40: Hz,
}

impl Spectrum {
    /// The widest width known: occupied, -30 dB or -40 dB.  The 470 MHz floor applies to the
    /// edges of this width (Jacob, 2026-10-16: the -40 dB skirt, not only the declared B).
    pub const fn widest(&self) -> Hz {
        let a = if self.skirt > self.occupied {
            self.skirt
        } else {
            self.occupied
        };
        if self.mask40 > a {
            self.mask40
        } else {
            a
        }
    }
    pub const fn skirt_or_occupied(&self) -> Hz {
        if self.skirt > 0 {
            self.skirt
        } else {
            self.occupied
        }
    }
}

/// Clearances, edge to edge, that this device's receiver needs (victim side).  `None` leaves that
/// product order out for victims of this device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guards {
    /// Between this carrier's occupied span and any other carrier's.
    pub tx_tx: Hz,
    /// Between a product's span and this carrier's occupied span, per product kind.
    pub im3_2tx: Option<Hz>,
    pub im3_3tx: Option<Hz>,
    pub im5_2tx: Option<Hz>,
    pub im5_3tx: Option<Hz>,
    pub im7_2tx: Option<Hz>,
    /// Between this carrier's occupied span and a forbidden span (`region::Env::forbidden`).
    pub forbidden: Hz,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Device<'a> {
    pub name: &'a str,
    /// Name of the matching `osrf_link_mode::radio` profile, or "" when it has none.
    pub radio_profile: &'a str,
    pub summary: &'a str,
    pub class: Class,
    pub spectrum: Spectrum,
    /// Centre frequencies the synthesizer can reach, sorted, not overlapping.
    pub tuning: &'a [Span],
    /// Lowest frequency any part of the carrier may reach, at the edge of its widest known width
    /// ([`Spectrum::widest`], the -40 dB skirt where it is known), less `edge_margin` (a product
    /// policy, not a band rule; 0 for none).  OpenStageRF: 470.000 MHz, nothing below the UHF TV
    /// band, skirts included.
    pub min_edge: Hz,
    /// Extra clearance between `min_edge` and the widest edge, for widths that come from a
    /// simulation or an RSSI sweep rather than an analyser (0 for none).
    pub edge_margin: Hz,
    /// Centres are multiples of this.
    pub raster: Hz,
    pub guards: Guards,
    /// The spectrum numbers are not measured on the product radio.
    pub provisional: bool,
    /// Where the spectrum and tuning numbers come from.
    pub source: &'a str,
}

impl Device<'_> {
    /// Smallest centre-to-centre spacing between two carriers of this device.
    pub const fn min_spacing(&self) -> Hz {
        self.spectrum.occupied + self.guards.tx_tx
    }
    /// The lowest centre the floor allows: `min_edge + edge_margin + widest / 2`.
    pub const fn lowest_centre(&self) -> Hz {
        self.min_edge + self.edge_margin + self.spectrum.widest() / 2
    }
}

// ---------------------------------------------------------------------------------------------
// Guard defaults.  Sources and reasoning: docs/rf/channel_plan.md §2.
// ---------------------------------------------------------------------------------------------

/// Default guards for OpenStageRF's own wideband digital carriers.  Product spans already carry
/// the constituents' full widths (`imd`), so these are extra clearances beyond the spans.
/// **[design values]**, anchored to published figures for narrowband gear (design note §2):
/// Shure quotes 300 kHz to 1.5 MHz carrier-to-carrier depending on receiver selectivity and
/// 250 kHz from a 3rd-order product to a carrier, both centre to centre; for 200 kHz carriers
/// the full-span model here is already stricter than 250 kHz with no guard at all.
pub const OSRF_GUARDS: Guards = Guards {
    tx_tx: 300 * KHZ,
    im3_2tx: Some(100 * KHZ),
    im3_3tx: Some(100 * KHZ),
    im5_2tx: Some(0),
    im5_3tx: None,
    im7_2tx: None,
    forbidden: 100 * KHZ,
};

/// Raster for OpenStageRF centres: 25 kHz, the 15.236(f)(1)(i) / 74.802(c)(1) step for
/// single-channel devices (it does not bind WMAS; it keeps our centres on the grid every other
/// device and coordination tool uses).  **[design value]**
pub const OSRF_RASTER: Hz = 25 * KHZ;

/// Nothing OpenStageRF transmits goes below 470.000 MHz, edges included (Jacob, 2026-10-14), at
/// the -40 dB skirt (2026-10-16).
pub const OSRF_MIN_EDGE: Hz = 470 * MHZ;
/// Margin below the -40 dB edge: none of the built-in widths is an analyser measurement (the
/// Si4463 ones are simulated, the FG23 ones RSSI sweeps in 25-50 kHz steps whose TX paths differ
/// by up to 0.1 MHz, zg28_bench.md §18).  **[design value]**
pub const OSRF_EDGE_MARGIN: Hz = 100 * KHZ;

/// Si4463 `band()` in `drivers/radio/si446x`: 420-525 MHz with outdiv 8 (the data sheet's
/// 350-525 MHz band; nothing between 525 and 850 MHz, memory note si4463_band_gap).
pub const SI4463_TUNING: [Span; 1] = [Span::new(420 * MHZ, 525 * MHZ)];
/// EFR32FG23/xG28 synthesizer: 110-727 and 742-970 MHz (FG23 data sheet Rev 1.4 Table 4.30, via
/// OpenStageRF-Hardware `docs/radio_chip_comparison.md`).
pub const FG23_TUNING: [Span; 2] = [
    Span::new(110 * MHZ, 727 * MHZ),
    Span::new(742 * MHZ, 970 * MHZ),
];
/// 2-GFSK 2 Mb/s needs +-450 kHz deviation; the data sheet caps deviation at 308 kHz below
/// 557 MHz and 463 kHz in 557-727 MHz.  The xG28 bench ran it below 557 on two boards, which the
/// bench note calls "works, not supported", so the profile stays above 557.
pub const FG23_2G2M_TUNING: [Span; 1] = [Span::new(557 * MHZ, 727 * MHZ)];

/// `dual_gapless`: the Si4463 carrier every bench rack and pack runs (4-GFSK 495 ksym/s, inner
/// deviation ~62 kHz, h 0.25, BT 0.5; two stereo mixes).
pub const SI4463_DUAL_GAPLESS: Device<'static> = Device {
    name: "si4463_dual_gapless",
    radio_profile: "si4463_dual_1m",
    summary: "Si4463 dual_gapless: 4-GFSK 495 ksym/s, 2 stereo mixes, 1.3 MHz declared",
    class: Class::Wmas,
    spectrum: Spectrum {
        occupied: 1_300 * KHZ,
        skirt: 1_300 * KHZ,
        mask40: 1_300 * KHZ,
    },
    tuning: &SI4463_TUNING,
    min_edge: OSRF_MIN_EDGE,
    edge_margin: OSRF_EDGE_MARGIN,
    raster: OSRF_RASTER,
    guards: OSRF_GUARDS,
    provisional: false,
    source: "declared B 1.3 MHz: PLATFORM_PLAN D11 / docs/regulatory/wmas_mask_check.md \
             (simulated mask pass at h 0.25 BT 0.5, so -40 dB at +-B/2; 99 % OBW 626 kHz \
             simulated); -30 and -40 dB widths taken as B; not measured on an analyser",
};

/// `narrow`: one stereo mix, 4-GFSK 330 ksym/s, inner deviation 41.25 kHz (h 0.25).
pub const SI4463_NARROW: Device<'static> = Device {
    name: "si4463_narrow",
    radio_profile: "",
    summary: "Si4463 narrow: 4-GFSK 330 ksym/s, 1 stereo mix, 0.9 MHz declared",
    class: Class::Wmas,
    spectrum: Spectrum {
        occupied: 900 * KHZ,
        skirt: 900 * KHZ,
        mask40: 900 * KHZ,
    },
    tuning: &SI4463_TUNING,
    min_edge: OSRF_MIN_EDGE,
    edge_margin: OSRF_EDGE_MARGIN,
    raster: OSRF_RASTER,
    guards: OSRF_GUARDS,
    provisional: false,
    source: "declared B 0.9 MHz: PLATFORM_PLAN D11 A2 / wmas_mask_check.md (simulated pass at \
             0.9 MHz, 99 % OBW 426 kHz simulated); -30 and -40 dB widths taken as B; not \
             measured",
};

/// FG23 4G1M, the High quality PHY `4G1Mg5` (4-GFSK 1 Mb/s, h 0.33, BT 1.0): the bench's best
/// knee, but wider than the WMAS budget (4 audio channels in 2.05 MHz is under 3 per MHz).
pub const FG23_4G1M: Device<'static> = Device {
    name: "fg23_4g1m",
    radio_profile: "fg23_4gfsk_1m",
    summary: "EFR32FG23 4-GFSK 1 Mb/s High quality (4G1Mg5, h 0.33): 2 stereo mixes, 2.05 MHz \
              declared, not a qualifying WMAS mode",
    class: Class::Wmas,
    spectrum: Spectrum {
        occupied: 2_050 * KHZ,
        skirt: 1_425 * KHZ,
        mask40: 2_025 * KHZ,
    },
    tuning: &FG23_TUNING,
    min_edge: OSRF_MIN_EDGE,
    edge_margin: OSRF_EDGE_MARGIN,
    raster: OSRF_RASTER,
    guards: OSRF_GUARDS,
    provisional: true,
    source: "declared B 2.05 MHz: the mask model with the chip's own taps (zg28_bench.md §18, \
             `xg28_mask.py`; the ideal model gives 2.10, the measured curve 1.80 down to ~-53 \
             dB); xG28 bench 2026-10-16 (§18): -30 dB 1.40-1.425 MHz, -40 dB 1.85 (packet) / \
             2.025 (per-symbol) / 1.925 (MFM) MHz (RSSI sweep, not an analyser; the widest \
             taken)",
};

/// FG23 4G1N, the narrow 4-GFSK 1 Mb/s PHY `4G1Mh25b5bw12` (h 0.25, BT 0.5, RX filter 1.2 MHz,
/// as D11): the WMAS-qualifying mode, declared at 1.3 MHz.
pub const FG23_4G1N: Device<'static> = Device {
    name: "fg23_4g1n",
    radio_profile: "fg23_4gfsk_1m_narrow",
    summary: "EFR32FG23 4-GFSK 1 Mb/s (h 0.25 BT 0.5): 2 stereo mixes, 1.3 MHz declared",
    class: Class::Wmas,
    spectrum: Spectrum {
        occupied: 1_300 * KHZ,
        skirt: 1_075 * KHZ,
        mask40: 1_350 * KHZ,
    },
    tuning: &FG23_TUNING,
    min_edge: OSRF_MIN_EDGE,
    edge_margin: OSRF_EDGE_MARGIN,
    raster: OSRF_RASTER,
    guards: OSRF_GUARDS,
    provisional: true,
    source: "declared B 1.3 MHz: OpenStageRF-Hardware docs/radio_modes_ship_plan.md §1 and §2.2 \
             (the qualifying mode must pass the WMAS mask at B <= 1.33 MHz; the fix is D11's h \
             0.25 BT 0.5, B 1.30 MHz in the mask model); xG28 bench 2026-10-16 (zg28_bench.md \
             §18) on that PHY: minimum B 1.30 MHz measured, -30 dB 1.05-1.075 MHz, -40 dB \
             1.30-1.35 MHz over the TX paths (RSSI sweep, not an analyser; the widest taken)",
};

/// FG23 4G2M as recommended by the bench (h 0.215, BT 0.7): 4 stereo mixes, declared at the mask
/// model's minimum B of 2.45 MHz.
pub const FG23_4G2M: Device<'static> = Device {
    name: "fg23_4g2m",
    radio_profile: "fg23_4gfsk_2m",
    summary: "EFR32FG23/xG28 4-GFSK 2 Mb/s (h 0.215 BT 0.7): 2.45 MHz declared",
    class: Class::Wmas,
    spectrum: Spectrum {
        occupied: 2_450 * KHZ,
        skirt: 2_150 * KHZ,
        mask40: 2_525 * KHZ,
    },
    tuning: &FG23_TUNING,
    min_edge: OSRF_MIN_EDGE,
    edge_margin: OSRF_EDGE_MARGIN,
    raster: OSRF_RASTER,
    guards: OSRF_GUARDS,
    provisional: true,
    source: "declared B 2.45 MHz: radio_modes_ship_plan.md §2.2 (mask model minimum B for 4G2Mt, \
             0.2 MHz under the 2.67 MHz budget, simulated); xG28 bench 2026-10-16 (zg28_bench.md \
             §18): minimum B 2.45 MHz measured, -30 dB 2.10-2.15 MHz, -40 dB 2.425-2.525 MHz \
             over the TX paths (RSSI sweep, not an analyser; the widest taken; §8 had 2.525-2.55, \
             flagged unreliable)",
};

/// FG23 2G1M: 2-GFSK 1 Mb/s on the stock 2G1M PHY (h 0.5, inside the 308 kHz deviation cap
/// below 557 MHz), declared at the mask model's minimum B of 2.3 MHz.
pub const FG23_2G1M: Device<'static> = Device {
    name: "fg23_2g1m",
    radio_profile: "",
    summary: "EFR32FG23 2-GFSK 1 Mb/s (h 0.5): 2.3 MHz declared, not a qualifying WMAS mode",
    class: Class::Wmas,
    spectrum: Spectrum {
        occupied: 2_300 * KHZ,
        skirt: 2_025 * KHZ,
        mask40: 2_400 * KHZ,
    },
    tuning: &FG23_TUNING,
    min_edge: OSRF_MIN_EDGE,
    edge_margin: OSRF_EDGE_MARGIN,
    raster: OSRF_RASTER,
    guards: OSRF_GUARDS,
    provisional: true,
    source: "declared B 2.3 MHz: radio_modes_ship_plan.md §1 (2G1M row: model minimum B 2.3 MHz, \
             1.7 audio channels per MHz, a rider mode) and §2.2, simulated; xG28 bench 2026-10-16 \
             (zg28_bench.md §18, 2G1Mdm): -30 dB 1.925-2.025 MHz, -40 dB 2.375-2.40 MHz over the \
             TX paths (RSSI sweep, not an analyser; the widest taken)",
};

/// FG23 2G2M: 2-GFSK 2 Mb/s, +-450 kHz.
pub const FG23_2G2M: Device<'static> = Device {
    name: "fg23_2g2m",
    radio_profile: "",
    summary: "EFR32FG23/xG28 2-GFSK 2 Mb/s (+-450 kHz): ~2.1 MHz, above 557 MHz only",
    class: Class::Wmas,
    spectrum: Spectrum {
        occupied: 2_100 * KHZ,
        skirt: 3_200 * KHZ,
        mask40: 0,
    },
    tuning: &FG23_2G2M_TUNING,
    min_edge: OSRF_MIN_EDGE,
    edge_margin: OSRF_EDGE_MARGIN,
    raster: OSRF_RASTER,
    guards: OSRF_GUARDS,
    provisional: true,
    source: "xG28 bench 2026-10-14 (zg28_bench.md §4): 99 % 2.05-2.10 MHz, -30 dB 3.05-3.20 MHz \
             on an RSSI sweep; tuning above 557 MHz from the data sheet's deviation cap",
};

pub const BUILTIN: [&Device<'static>; 7] = [
    &SI4463_DUAL_GAPLESS,
    &SI4463_NARROW,
    &FG23_4G1M,
    &FG23_4G1N,
    &FG23_4G2M,
    &FG23_2G1M,
    &FG23_2G2M,
];

pub fn builtin_by_name(name: &str) -> Option<&'static Device<'static>> {
    BUILTIN.iter().copied().find(|d| d.name == name)
}
