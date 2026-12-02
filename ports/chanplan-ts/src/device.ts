// SPDX-License-Identifier: AGPL-3.0-or-later
// Device profiles (core/chanplan/src/device.rs): what a transmitter occupies, where its
// synthesizer can go, and how much clearance its receivers need.

import { type Hz, type Span, KHZ, MHZ, span } from "./span.js";

/** The regulatory class a device's carriers fall in (Rust `Class::label()`). */
export type DeviceClass = "wireless_mic" | "wmas";

/** What one carrier occupies. */
export interface Spectrum {
  /** Declared (occupied) bandwidth B. */
  readonly occupied: Hz;
  /** Width at -30 dB, 0 when not known (the occupied width is used). */
  readonly skirt: Hz;
  /** Width at -40 dB, 0 when not known.  With the others it sets the floor (`widest`). */
  readonly mask40: Hz;
}

/** The widest width known (occupied, -30 dB, -40 dB): the 470 MHz floor applies to its edges. */
export function widest(s: Spectrum): Hz {
  return Math.max(s.occupied, s.skirt, s.mask40);
}

export function skirtOrOccupied(s: Spectrum): Hz {
  return s.skirt > 0 ? s.skirt : s.occupied;
}

/**
 * Edge-to-edge clearances this device's receiver needs (victim side).  `null` leaves that
 * product order out for victims of this device.  The keys of the product guards are the
 * `Kind` names: `im3x2` is the 2-transmitter 3rd order (Rust `im3_2tx`), and so on.
 */
export interface Guards {
  readonly txTx: Hz;
  readonly im3x2: Hz | null;
  readonly im3x3: Hz | null;
  readonly im5x2: Hz | null;
  readonly im5x3: Hz | null;
  readonly im7x2: Hz | null;
  /** Between this carrier's occupied span and a forbidden span. */
  readonly forbidden: Hz;
}

export interface Device {
  readonly name: string;
  readonly radioProfile: string;
  readonly summary: string;
  readonly class: DeviceClass;
  readonly spectrum: Spectrum;
  /** Centre frequencies the synthesizer can reach, sorted, not overlapping. */
  readonly tuning: readonly Span[];
  /** Lowest frequency the carrier's widest edge (`widest`, the -40 dB skirt where known) may
   * reach, less `edgeMargin` (0 for none). */
  readonly minEdge: Hz;
  /** Extra clearance between `minEdge` and the widest edge (0 for none). */
  readonly edgeMargin: Hz;
  /** Centres are multiples of this. */
  readonly raster: Hz;
  readonly guards: Guards;
  readonly provisional: boolean;
  readonly source: string;
}

/** Smallest centre-to-centre spacing between two carriers of this device. */
export function minSpacing(d: Device): Hz {
  return d.spectrum.occupied + d.guards.txTx;
}

/** The lowest centre the floor allows: `minEdge + edgeMargin + widest / 2`. */
export function lowestCentre(d: Device): Hz {
  return d.minEdge + d.edgeMargin + Math.floor(widest(d.spectrum) / 2);
}

/** Default guards for the wideband digital carriers (design values, channel_plan.md §2). */
export const OSRF_GUARDS: Guards = {
  txTx: 300 * KHZ,
  im3x2: 100 * KHZ,
  im3x3: 100 * KHZ,
  im5x2: 0,
  im5x3: null,
  im7x2: null,
  forbidden: 100 * KHZ,
};

/** 25 kHz centre raster (design value). */
export const OSRF_RASTER: Hz = 25 * KHZ;
/** Nothing transmitted goes below 470.000 MHz, edges included, at the -40 dB skirt. */
export const OSRF_MIN_EDGE: Hz = 470 * MHZ;
/** Margin below the -40 dB edge: none of the built-in widths is an analyser measurement. */
export const OSRF_EDGE_MARGIN: Hz = 100 * KHZ;

export const SI4463_TUNING: readonly Span[] = [span(420 * MHZ, 525 * MHZ)];
export const FG23_TUNING: readonly Span[] = [span(110 * MHZ, 727 * MHZ), span(742 * MHZ, 970 * MHZ)];
export const FG23_2G2M_TUNING: readonly Span[] = [span(557 * MHZ, 727 * MHZ)];

export const SI4463_DUAL_GAPLESS: Device = {
  name: "si4463_dual_gapless",
  radioProfile: "si4463_dual_1m",
  summary: "Si4463 dual_gapless: 4-GFSK 495 ksym/s, 2 stereo mixes, 1.3 MHz declared",
  class: "wmas",
  spectrum: { occupied: 1_300 * KHZ, skirt: 1_300 * KHZ, mask40: 1_300 * KHZ },
  tuning: SI4463_TUNING,
  minEdge: OSRF_MIN_EDGE,
  edgeMargin: OSRF_EDGE_MARGIN,
  raster: OSRF_RASTER,
  guards: OSRF_GUARDS,
  provisional: false,
  source:
    "declared B 1.3 MHz: PLATFORM_PLAN D11 / docs/regulatory/wmas_mask_check.md (simulated mask pass at h 0.25 BT 0.5, so -40 dB at +-B/2; 99 % OBW 626 kHz simulated); -30 and -40 dB widths taken as B; not measured on an analyser",
};

export const SI4463_NARROW: Device = {
  name: "si4463_narrow",
  radioProfile: "",
  summary: "Si4463 narrow: 4-GFSK 330 ksym/s, 1 stereo mix, 0.9 MHz declared",
  class: "wmas",
  spectrum: { occupied: 900 * KHZ, skirt: 900 * KHZ, mask40: 900 * KHZ },
  tuning: SI4463_TUNING,
  minEdge: OSRF_MIN_EDGE,
  edgeMargin: OSRF_EDGE_MARGIN,
  raster: OSRF_RASTER,
  guards: OSRF_GUARDS,
  provisional: false,
  source:
    "declared B 0.9 MHz: PLATFORM_PLAN D11 A2 / wmas_mask_check.md (simulated pass at 0.9 MHz, 99 % OBW 426 kHz simulated); -30 and -40 dB widths taken as B; not measured",
};

export const FG23_4G1M: Device = {
  name: "fg23_4g1m",
  radioProfile: "fg23_4gfsk_1m",
  summary: "EFR32FG23 4-GFSK 1 Mb/s High quality (4G1Mg5, h 0.33): 2 stereo mixes, 2.05 MHz declared, not a qualifying WMAS mode",
  class: "wmas",
  spectrum: { occupied: 2_050 * KHZ, skirt: 1_425 * KHZ, mask40: 2_025 * KHZ },
  tuning: FG23_TUNING,
  minEdge: OSRF_MIN_EDGE,
  edgeMargin: OSRF_EDGE_MARGIN,
  raster: OSRF_RASTER,
  guards: OSRF_GUARDS,
  provisional: true,
  source:
    "declared B 2.05 MHz: the mask model with the chip's own taps (zg28_bench.md §18, `xg28_mask.py`; the ideal model gives 2.10, the measured curve 1.80 down to ~-53 dB); xG28 bench 2026-10-16 (§18): -30 dB 1.40-1.425 MHz, -40 dB 1.85 (packet) / 2.025 (per-symbol) / 1.925 (MFM) MHz (RSSI sweep, not an analyser; the widest taken)",
};

export const FG23_4G1N: Device = {
  name: "fg23_4g1n",
  radioProfile: "fg23_4gfsk_1m_narrow",
  summary: "EFR32FG23 4-GFSK 1 Mb/s (h 0.25 BT 0.5): 2 stereo mixes, 1.3 MHz declared",
  class: "wmas",
  spectrum: { occupied: 1_300 * KHZ, skirt: 1_075 * KHZ, mask40: 1_350 * KHZ },
  tuning: FG23_TUNING,
  minEdge: OSRF_MIN_EDGE,
  edgeMargin: OSRF_EDGE_MARGIN,
  raster: OSRF_RASTER,
  guards: OSRF_GUARDS,
  provisional: true,
  source:
    "declared B 1.3 MHz: OpenStageRF-Hardware docs/radio_modes_ship_plan.md §1 and §2.2 (the qualifying mode must pass the WMAS mask at B <= 1.33 MHz; the fix is D11's h 0.25 BT 0.5, B 1.30 MHz in the mask model); xG28 bench 2026-10-16 (zg28_bench.md §18) on that PHY: minimum B 1.30 MHz measured, -30 dB 1.05-1.075 MHz, -40 dB 1.30-1.35 MHz over the TX paths (RSSI sweep, not an analyser; the widest taken)",
};

export const FG23_4G2M: Device = {
  name: "fg23_4g2m",
  radioProfile: "fg23_4gfsk_2m",
  summary: "EFR32FG23/xG28 4-GFSK 2 Mb/s (h 0.215 BT 0.7): 2.45 MHz declared",
  class: "wmas",
  spectrum: { occupied: 2_450 * KHZ, skirt: 2_150 * KHZ, mask40: 2_525 * KHZ },
  tuning: FG23_TUNING,
  minEdge: OSRF_MIN_EDGE,
  edgeMargin: OSRF_EDGE_MARGIN,
  raster: OSRF_RASTER,
  guards: OSRF_GUARDS,
  provisional: true,
  source:
    "declared B 2.45 MHz: radio_modes_ship_plan.md §2.2 (mask model minimum B for 4G2Mt, 0.2 MHz under the 2.67 MHz budget, simulated); xG28 bench 2026-10-16 (zg28_bench.md §18): minimum B 2.45 MHz measured, -30 dB 2.10-2.15 MHz, -40 dB 2.425-2.525 MHz over the TX paths (RSSI sweep, not an analyser; the widest taken; §8 had 2.525-2.55, flagged unreliable)",
};

export const FG23_2G1M: Device = {
  name: "fg23_2g1m",
  radioProfile: "",
  summary: "EFR32FG23 2-GFSK 1 Mb/s (h 0.5): 2.3 MHz declared, not a qualifying WMAS mode",
  class: "wmas",
  spectrum: { occupied: 2_300 * KHZ, skirt: 2_025 * KHZ, mask40: 2_400 * KHZ },
  tuning: FG23_TUNING,
  minEdge: OSRF_MIN_EDGE,
  edgeMargin: OSRF_EDGE_MARGIN,
  raster: OSRF_RASTER,
  guards: OSRF_GUARDS,
  provisional: true,
  source:
    "declared B 2.3 MHz: radio_modes_ship_plan.md §1 (2G1M row: model minimum B 2.3 MHz, 1.7 audio channels per MHz, a rider mode) and §2.2, simulated; xG28 bench 2026-10-16 (zg28_bench.md §18, 2G1Mdm): -30 dB 1.925-2.025 MHz, -40 dB 2.375-2.40 MHz over the TX paths (RSSI sweep, not an analyser; the widest taken)",
};

export const FG23_2G2M: Device = {
  name: "fg23_2g2m",
  radioProfile: "",
  summary: "EFR32FG23/xG28 2-GFSK 2 Mb/s (+-450 kHz): ~2.1 MHz, above 557 MHz only",
  class: "wmas",
  spectrum: { occupied: 2_100 * KHZ, skirt: 3_200 * KHZ, mask40: 0 },
  tuning: FG23_2G2M_TUNING,
  minEdge: OSRF_MIN_EDGE,
  edgeMargin: OSRF_EDGE_MARGIN,
  raster: OSRF_RASTER,
  guards: OSRF_GUARDS,
  provisional: true,
  source:
    "xG28 bench 2026-10-14 (zg28_bench.md §4): 99 % 2.05-2.10 MHz, -30 dB 3.05-3.20 MHz on an RSSI sweep; tuning above 557 MHz from the data sheet's deviation cap",
};

export const BUILTIN: readonly Device[] = [
  SI4463_DUAL_GAPLESS,
  SI4463_NARROW,
  FG23_4G1M,
  FG23_4G1N,
  FG23_4G2M,
  FG23_2G1M,
  FG23_2G2M,
];

export function builtinByName(name: string): Device | undefined {
  return BUILTIN.find((d) => d.name === name);
}
