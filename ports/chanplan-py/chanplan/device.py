# SPDX-License-Identifier: AGPL-3.0-or-later
"""Device profiles (core/chanplan/src/device.rs): what a transmitter occupies, where its
synthesizer can go, and how much clearance its receivers need."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Optional

from .span import KHZ, MHZ, Hz, Span

WIRELESS_MIC = "wireless_mic"
WMAS = "wmas"


@dataclass(frozen=True, slots=True)
class Spectrum:
    """What one carrier occupies."""

    occupied: Hz
    """Declared (occupied) bandwidth B."""
    skirt: Hz = 0
    """Width at -30 dB, 0 when not known (the occupied width is used)."""
    mask40: Hz = 0
    """Width at -40 dB, 0 when not known.  With the others it sets the floor (``widest``)."""

    def widest(self) -> Hz:
        """The widest width known: the 470 MHz floor applies to its edges."""
        return max(self.occupied, self.skirt, self.mask40)

    def skirt_or_occupied(self) -> Hz:
        return self.skirt if self.skirt > 0 else self.occupied


@dataclass(frozen=True, slots=True)
class Guards:
    """Edge-to-edge clearances this device's receiver needs (victim side).  ``None`` leaves that
    product order out for victims of this device."""

    tx_tx: Hz = 0
    im3_2tx: Optional[Hz] = None
    im3_3tx: Optional[Hz] = None
    im5_2tx: Optional[Hz] = None
    im5_3tx: Optional[Hz] = None
    im7_2tx: Optional[Hz] = None
    forbidden: Hz = 0
    """Between this carrier's occupied span and a forbidden span."""


@dataclass(frozen=True, slots=True)
class Device:
    name: str
    radio_profile: str
    summary: str
    cls: str
    """``WIRELESS_MIC`` or ``WMAS`` (Rust ``Class::label()``)."""
    spectrum: Spectrum
    tuning: tuple[Span, ...]
    """Centre frequencies the synthesizer can reach, sorted, not overlapping."""
    min_edge: Hz
    """Lowest frequency the carrier's widest edge (``Spectrum.widest``, the -40 dB skirt where
    known) may reach, less ``edge_margin`` (0 for none)."""
    edge_margin: Hz
    """Extra clearance between ``min_edge`` and the widest edge (0 for none)."""
    raster: Hz
    """Centres are multiples of this."""
    guards: Guards
    provisional: bool
    source: str

    def min_spacing(self) -> Hz:
        """Smallest centre-to-centre spacing between two carriers of this device."""
        return self.spectrum.occupied + self.guards.tx_tx

    def lowest_centre(self) -> Hz:
        """The lowest centre the floor allows: ``min_edge + edge_margin + widest // 2``."""
        return self.min_edge + self.edge_margin + self.spectrum.widest() // 2


OSRF_GUARDS = Guards(
    tx_tx=300 * KHZ,
    im3_2tx=100 * KHZ,
    im3_3tx=100 * KHZ,
    im5_2tx=0,
    im5_3tx=None,
    im7_2tx=None,
    forbidden=100 * KHZ,
)
"""Default guards for the wideband digital carriers (design values, channel_plan.md §2)."""

OSRF_RASTER: Hz = 25 * KHZ
OSRF_MIN_EDGE: Hz = 470 * MHZ
"""Nothing transmitted goes below 470.000 MHz, edges included, at the -40 dB skirt."""
OSRF_EDGE_MARGIN: Hz = 100 * KHZ
"""Margin below the -40 dB edge: none of the built-in widths is an analyser measurement."""

SI4463_TUNING = (Span(420 * MHZ, 525 * MHZ),)
FG23_TUNING = (Span(110 * MHZ, 727 * MHZ), Span(742 * MHZ, 970 * MHZ))
FG23_2G2M_TUNING = (Span(557 * MHZ, 727 * MHZ),)

SI4463_DUAL_GAPLESS = Device(
    name="si4463_dual_gapless",
    radio_profile="si4463_dual_1m",
    summary="Si4463 dual_gapless: 4-GFSK 495 ksym/s, 2 stereo mixes, 1.3 MHz declared",
    cls=WMAS,
    spectrum=Spectrum(1_300 * KHZ, 1_300 * KHZ, 1_300 * KHZ),
    tuning=SI4463_TUNING,
    min_edge=OSRF_MIN_EDGE,
    edge_margin=OSRF_EDGE_MARGIN,
    raster=OSRF_RASTER,
    guards=OSRF_GUARDS,
    provisional=False,
    source="declared B 1.3 MHz: PLATFORM_PLAN D11 / docs/regulatory/wmas_mask_check.md "
    "(simulated mask pass at h 0.25 BT 0.5, so -40 dB at +-B/2; 99 % OBW 626 kHz "
    "simulated); -30 and -40 dB widths taken as B; not measured on an analyser",
)

SI4463_NARROW = Device(
    name="si4463_narrow",
    radio_profile="",
    summary="Si4463 narrow: 4-GFSK 330 ksym/s, 1 stereo mix, 0.9 MHz declared",
    cls=WMAS,
    spectrum=Spectrum(900 * KHZ, 900 * KHZ, 900 * KHZ),
    tuning=SI4463_TUNING,
    min_edge=OSRF_MIN_EDGE,
    edge_margin=OSRF_EDGE_MARGIN,
    raster=OSRF_RASTER,
    guards=OSRF_GUARDS,
    provisional=False,
    source="declared B 0.9 MHz: PLATFORM_PLAN D11 A2 / wmas_mask_check.md (simulated pass at "
    "0.9 MHz, 99 % OBW 426 kHz simulated); -30 and -40 dB widths taken as B; not "
    "measured",
)

FG23_4G1M = Device(
    name="fg23_4g1m",
    radio_profile="fg23_4gfsk_1m",
    summary="EFR32FG23 4-GFSK 1 Mb/s High quality (4G1Mg5, h 0.33): 2 stereo mixes, 2.05 MHz "
    "declared, not a qualifying WMAS mode",
    cls=WMAS,
    spectrum=Spectrum(2_050 * KHZ, 1_425 * KHZ, 2_025 * KHZ),
    tuning=FG23_TUNING,
    min_edge=OSRF_MIN_EDGE,
    edge_margin=OSRF_EDGE_MARGIN,
    raster=OSRF_RASTER,
    guards=OSRF_GUARDS,
    provisional=True,
    source="declared B 2.05 MHz: the mask model with the chip's own taps (zg28_bench.md §18, "
    "`xg28_mask.py`; the ideal model gives 2.10, the measured curve 1.80 down to ~-53 "
    "dB); xG28 bench 2026-10-16 (§18): -30 dB 1.40-1.425 MHz, -40 dB 1.85 (packet) / "
    "2.025 (per-symbol) / 1.925 (MFM) MHz (RSSI sweep, not an analyser; the widest taken)",
)

FG23_4G1N = Device(
    name="fg23_4g1n",
    radio_profile="fg23_4gfsk_1m_narrow",
    summary="EFR32FG23 4-GFSK 1 Mb/s (h 0.25 BT 0.5): 2 stereo mixes, 1.3 MHz declared",
    cls=WMAS,
    spectrum=Spectrum(1_300 * KHZ, 1_075 * KHZ, 1_350 * KHZ),
    tuning=FG23_TUNING,
    min_edge=OSRF_MIN_EDGE,
    edge_margin=OSRF_EDGE_MARGIN,
    raster=OSRF_RASTER,
    guards=OSRF_GUARDS,
    provisional=True,
    source="declared B 1.3 MHz: OpenStageRF-Hardware docs/radio_modes_ship_plan.md §1 and §2.2 "
    "(the qualifying mode must pass the WMAS mask at B <= 1.33 MHz; the fix is D11's h "
    "0.25 BT 0.5, B 1.30 MHz in the mask model); xG28 bench 2026-10-16 (zg28_bench.md "
    "§18) on that PHY: minimum B 1.30 MHz measured, -30 dB 1.05-1.075 MHz, -40 dB "
    "1.30-1.35 MHz over the TX paths (RSSI sweep, not an analyser; the widest taken)",
)

FG23_4G2M = Device(
    name="fg23_4g2m",
    radio_profile="fg23_4gfsk_2m",
    summary="EFR32FG23/xG28 4-GFSK 2 Mb/s (h 0.215 BT 0.7): 2.45 MHz declared",
    cls=WMAS,
    spectrum=Spectrum(2_450 * KHZ, 2_150 * KHZ, 2_525 * KHZ),
    tuning=FG23_TUNING,
    min_edge=OSRF_MIN_EDGE,
    edge_margin=OSRF_EDGE_MARGIN,
    raster=OSRF_RASTER,
    guards=OSRF_GUARDS,
    provisional=True,
    source="declared B 2.45 MHz: radio_modes_ship_plan.md §2.2 (mask model minimum B for 4G2Mt, "
    "0.2 MHz under the 2.67 MHz budget, simulated); xG28 bench 2026-10-16 (zg28_bench.md "
    "§18): minimum B 2.45 MHz measured, -30 dB 2.10-2.15 MHz, -40 dB 2.425-2.525 MHz over "
    "the TX paths (RSSI sweep, not an analyser; the widest taken; §8 had 2.525-2.55, "
    "flagged unreliable)",
)

FG23_2G1M = Device(
    name="fg23_2g1m",
    radio_profile="",
    summary="EFR32FG23 2-GFSK 1 Mb/s (h 0.5): 2.3 MHz declared, not a qualifying WMAS mode",
    cls=WMAS,
    spectrum=Spectrum(2_300 * KHZ, 2_025 * KHZ, 2_400 * KHZ),
    tuning=FG23_TUNING,
    min_edge=OSRF_MIN_EDGE,
    edge_margin=OSRF_EDGE_MARGIN,
    raster=OSRF_RASTER,
    guards=OSRF_GUARDS,
    provisional=True,
    source="declared B 2.3 MHz: radio_modes_ship_plan.md §1 (2G1M row: model minimum B 2.3 MHz, "
    "1.7 audio channels per MHz, a rider mode) and §2.2, simulated; xG28 bench 2026-10-16 "
    "(zg28_bench.md §18, 2G1Mdm): -30 dB 1.925-2.025 MHz, -40 dB 2.375-2.40 MHz over the "
    "TX paths (RSSI sweep, not an analyser; the widest taken)",
)

FG23_2G2M = Device(
    name="fg23_2g2m",
    radio_profile="",
    summary="EFR32FG23/xG28 2-GFSK 2 Mb/s (+-450 kHz): ~2.1 MHz, above 557 MHz only",
    cls=WMAS,
    spectrum=Spectrum(2_100 * KHZ, 3_200 * KHZ, 0),
    tuning=FG23_2G2M_TUNING,
    min_edge=OSRF_MIN_EDGE,
    edge_margin=OSRF_EDGE_MARGIN,
    raster=OSRF_RASTER,
    guards=OSRF_GUARDS,
    provisional=True,
    source="xG28 bench 2026-10-14 (zg28_bench.md §4): 99 % 2.05-2.10 MHz, -30 dB 3.05-3.20 MHz "
    "on an RSSI sweep; tuning above 557 MHz from the data sheet's deviation cap",
)

BUILTIN: tuple[Device, ...] = (
    SI4463_DUAL_GAPLESS,
    SI4463_NARROW,
    FG23_4G1M,
    FG23_4G1N,
    FG23_4G2M,
    FG23_2G1M,
    FG23_2G2M,
)


def builtin_by_name(name: str) -> Optional[Device]:
    return next((d for d in BUILTIN if d.name == name), None)
