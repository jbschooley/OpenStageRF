# SPDX-License-Identifier: AGPL-3.0-or-later
"""Band segments per region, and whether one carrier may sit at a frequency
(core/chanplan/src/region.rs).  The US tables are the reference's rows, checked against the
shared vectors (data.json)."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Optional, Union

from .device import WMAS, Device
from .span import KHZ, MHZ, Hz, Span, div, rem_euclid
from .spur import EXCLUDE, Spur
from .spur import margin as spur_margin

EIRP = "EIRP"
CONDUCTED = "conducted"


@dataclass(frozen=True, slots=True)
class WmasRule:
    """Rules for wireless multichannel audio systems (WMAS) in a segment."""

    max_bw: Hz
    single_channel: bool
    """In a channelised segment, the carrier must lie inside one channel."""
    power_le_1mhz_mw: int
    power_gt_1mhz_mw: int


@dataclass(frozen=True, slots=True)
class MicRule:
    """Rules for single-channel wireless microphones (and IEMs) in a segment."""

    max_bw: Hz
    offset_step: Hz
    """The centre must be offset from the segment's band limits by a multiple of this."""
    power_mw: int


@dataclass(frozen=True, slots=True)
class Segment:
    span: Span
    label: str
    channel_width: Hz
    """Width of the TV channels the segment is cut into, from ``span.lo``; 0 when it is not."""
    first_channel: int
    """Number of the channel that starts at ``span.lo`` (when channelised)."""
    wmas: Optional[WmasRule]
    mic: Optional[MicRule]
    power_ref: str
    """``EIRP`` or ``CONDUCTED``."""
    cite: str

    def channelised(self) -> bool:
        return self.channel_width > 0

    def channel_of(self, f: Hz) -> Optional[int]:
        """The channel number containing ``f`` (a frequency on a channel's upper edge belongs to
        that channel, so pass ``hi - 1`` for the top of a span).  Channel numbers are Rust
        ``u8``s; segments are assumed to have fewer than 256 channels."""
        if not self.channelised() or not self.span.contains_point(f):
            return None
        idx = div(f - self.span.lo, self.channel_width)
        last = div(self.span.width() - 1, self.channel_width)
        return self.first_channel + min(idx, last)

    def channel_span(self, ch: int) -> Optional[Span]:
        if not self.channelised() or ch < self.first_channel:
            return None
        lo = self.span.lo + (ch - self.first_channel) * self.channel_width
        s = Span(lo, lo + self.channel_width)
        return s if self.span.contains(s) else None

    def last_channel(self) -> Optional[int]:
        if not self.channelised():
            return None
        return self.first_channel + div(self.span.width(), self.channel_width) - 1

    def allows(self, cls: str) -> bool:
        return self.wmas is not None if cls == WMAS else self.mic is not None


@dataclass(frozen=True, slots=True)
class Region:
    name: str
    summary: str
    segments: tuple[Segment, ...]
    """Sorted by frequency, not overlapping."""

    def span(self) -> Optional[Span]:
        if not self.segments:
            return None
        return Span(self.segments[0].span.lo, self.segments[-1].span.hi)


@dataclass(frozen=True, slots=True)
class Env:
    """The local environment a plan is made for."""

    region: Region
    excluded_tv: tuple[int, ...] = field(default=())
    """TV channels in use locally: no carrier may overlap them."""
    forbidden: tuple[Span, ...] = field(default=())
    """Spans to keep clear by the device's ``guards.forbidden``."""
    spurs: tuple[Spur, ...] = field(default=())
    """Our own hardware's lines (spur.py): a carrier's widest known span keeps
    ``guards.forbidden`` from every ``exclude`` line."""


@dataclass(frozen=True, slots=True)
class Placement:
    """Where a carrier sits and what it may radiate there."""

    segment: int
    channel: Optional[int]
    """The TV channel it lies in (WMAS in a channelised segment), or the lowest it overlaps."""
    power_mw: int
    power_ref: str


@dataclass(frozen=True, slots=True)
class Refusal:
    """Why a carrier may not sit at a frequency: ``kind`` is the Rust ``Refusal`` variant name;
    ``arg`` the channel (``ExcludedTvChannel``), forbidden-span index (``Forbidden``) or line
    index (``Spur``)."""

    kind: str
    arg: Optional[int] = None


def place(dev: Device, env: Env, centre: Hz) -> Union[Placement, Refusal]:
    """Can ``dev`` transmit a carrier centred on ``centre`` in ``env``?  Checks, in order: tuning
    range, the device's lowest edge, raster, segment, class, width, TV channel fit, excluded
    channels, forbidden spans, our own hardware's lines.  Returns a ``Placement`` or a ``Refusal``."""
    if not any(t.contains_point(centre) for t in dev.tuning):
        return Refusal("NotTunable")
    if Span.centred(centre, dev.spectrum.widest()).lo - dev.edge_margin < dev.min_edge:
        return Refusal("BelowMinEdge")
    if dev.raster > 0 and rem_euclid(centre, dev.raster) != 0:
        return Refusal("OffRaster")
    b = dev.spectrum.occupied
    occ = Span.centred(centre, b)
    si, seg = next(
        ((k, s) for k, s in enumerate(env.region.segments) if s.span.contains(occ)),
        (-1, None),
    )
    if seg is None:
        return Refusal("OutsideBand")
    channel: Optional[int] = None
    if dev.cls == WMAS:
        w = seg.wmas
        if w is None:
            return Refusal("ClassNotAllowed")
        if b > w.max_bw:
            return Refusal("TooWide")
        if seg.channelised() and w.single_channel:
            lo = seg.channel_of(occ.lo)
            hi = seg.channel_of(occ.hi - 1)
            if lo != hi:
                return Refusal("StraddlesTvChannel")
            channel = lo
        power_mw = w.power_gt_1mhz_mw if b > MHZ else w.power_le_1mhz_mw
    else:
        m = seg.mic
        if m is None:
            return Refusal("ClassNotAllowed")
        if b > m.max_bw:
            return Refusal("TooWide")
        if m.offset_step > 0 and rem_euclid(centre - seg.span.lo, m.offset_step) != 0:
            return Refusal("OffRaster")
        power_mw = m.power_mw
    if seg.channelised():
        lo = seg.channel_of(occ.lo) or 0
        hi = seg.channel_of(occ.hi - 1) or 0
        if channel is None:
            channel = lo
        for ch in range(lo, hi + 1):
            if ch in env.excluded_tv:
                return Refusal("ExcludedTvChannel", ch)
    for i, f in enumerate(env.forbidden):
        if occ.gap(f) < dev.guards.forbidden:
            return Refusal("Forbidden", i)
    for i, s in enumerate(env.spurs):
        if s.policy == EXCLUDE and spur_margin(dev, centre, s) < 0:
            return Refusal("Spur", i)
    return Placement(si, channel, power_mw, seg.power_ref)


# ---------------------------------------------------------------------------------------------
# United States (47 CFR 15.236, 74.802, 74.861, 73.603; docs/rf/channel_plan.md §3)
# ---------------------------------------------------------------------------------------------

_US15_TV_WMAS = WmasRule(6 * MHZ, True, 50, 100)
_US15_TV_MIC = MicRule(200 * KHZ, 25 * KHZ, 50)
_US15_GAP_MIC = MicRule(200 * KHZ, 25 * KHZ, 20)
_US15_GAP_WMAS = WmasRule(6 * MHZ, True, 20, 20)

_CITE_15_TV = "47 CFR 15.236(c)(1), (d)(1), (e), (f); channel numbers 73.603(a)"


def _us15_tv(lo: Hz, hi: Hz, first: int, label: str) -> Segment:
    return Segment(
        Span(lo, hi), label, 6 * MHZ, first, _US15_TV_WMAS, _US15_TV_MIC, EIRP, _CITE_15_TV
    )


_US15_GUARD_BAND = Segment(
    Span(614 * MHZ, 616 * MHZ),
    "600 MHz guard band (mics only)",
    0,
    0,
    None,
    _US15_GAP_MIC,
    EIRP,
    "47 CFR 15.236(c)(3) (WMAS only in (c)(1)-(2)), (d)(2)",
)

_US15_DUPLEX_GAP = Segment(
    Span(657 * MHZ, 663 * MHZ),
    "600 MHz duplex gap 657-663",
    0,
    0,
    _US15_GAP_WMAS,
    _US15_GAP_MIC,
    EIRP,
    "47 CFR 15.236(c)(2), (d)(2), (f)(2)",
)

US_PART15 = Region(
    "us_part15",
    "US, Part 15 unlicensed: TV channels 2-36 (WMAS inside one channel, 50 mW EIRP up to "
    "1 MHz, 100 mW above), 614-616 mics only and 657-663 at 20 mW EIRP",
    (
        _us15_tv(54 * MHZ, 72 * MHZ, 2, "TV 2-4"),
        _us15_tv(76 * MHZ, 88 * MHZ, 5, "TV 5-6"),
        _us15_tv(174 * MHZ, 216 * MHZ, 7, "TV 7-13"),
        _us15_tv(470 * MHZ, 608 * MHZ, 14, "TV 14-36"),
        _US15_GUARD_BAND,
        _US15_DUPLEX_GAP,
    ),
)
"""US, Part 15 unlicensed.  608-614 (channel 37) is absent."""

US_PART15_HAWAII = Region(
    "us_part15_hawaii",
    "US Part 15 as us_part15, without channel 17 (488-494 MHz, 73.603(d))",
    (
        _us15_tv(54 * MHZ, 72 * MHZ, 2, "TV 2-4"),
        _us15_tv(76 * MHZ, 88 * MHZ, 5, "TV 5-6"),
        _us15_tv(174 * MHZ, 216 * MHZ, 7, "TV 7-13"),
        _us15_tv(470 * MHZ, 488 * MHZ, 14, "TV 14-16"),
        _us15_tv(494 * MHZ, 608 * MHZ, 18, "TV 18-36"),
        _US15_GUARD_BAND,
        _US15_DUPLEX_GAP,
    ),
)

_CITE_74_TV = "47 CFR 74.802(a)-(c), 74.861(e)(1), (e)(5); channel numbers 73.603(a)"
_US74_VHF_WMAS = WmasRule(6 * MHZ, True, 50, 50)
_US74_VHF_MIC = MicRule(200 * KHZ, 25 * KHZ, 50)
_US74_UHF_WMAS = WmasRule(6 * MHZ, True, 250, 250)
_US74_UHF_MIC = MicRule(200 * KHZ, 25 * KHZ, 250)


def _us74(
    lo: Hz, hi: Hz, first: int, label: str, wmas: WmasRule, mic: MicRule, power_ref: str
) -> Segment:
    return Segment(Span(lo, hi), label, 6 * MHZ, first, wmas, mic, power_ref, _CITE_74_TV)


_US74_653 = Segment(
    Span(653 * MHZ, 657 * MHZ),
    "600 MHz duplex gap 653-657 (licensed)",
    0,
    0,
    WmasRule(4 * MHZ, True, 20, 20),
    MicRule(200 * KHZ, 25 * KHZ, 20),
    EIRP,
    "47 CFR 74.802(a), (c); 74.861(e)(1)(iii), (e)(5)",
)

US_PART74 = Region(
    "us_part74",
    "US, Part 74 licensed LPAS: TV channels 2-36 (250 mW conducted in 470-608, WMAS "
    "inside one channel) and 653-657 (20 mW EIRP, WMAS up to 4 MHz)",
    (
        _us74(54 * MHZ, 72 * MHZ, 2, "TV 2-4", _US74_VHF_WMAS, _US74_VHF_MIC, EIRP),
        _us74(76 * MHZ, 88 * MHZ, 5, "TV 5-6", _US74_VHF_WMAS, _US74_VHF_MIC, EIRP),
        _us74(174 * MHZ, 216 * MHZ, 7, "TV 7-13", _US74_VHF_WMAS, _US74_VHF_MIC, EIRP),
        _us74(470 * MHZ, 488 * MHZ, 14, "TV 14-16", _US74_UHF_WMAS, _US74_UHF_MIC, CONDUCTED),
        _us74(488 * MHZ, 494 * MHZ, 17, "TV 17", _US74_UHF_WMAS, _US74_UHF_MIC, CONDUCTED),
        _us74(494 * MHZ, 608 * MHZ, 18, "TV 18-36", _US74_UHF_WMAS, _US74_UHF_MIC, CONDUCTED),
        _US74_653,
    ),
)
"""US, Part 74 licensed low-power auxiliary.  608-614 is absent."""

US_PART74_PART15 = Region(
    "us_part74_part15",
    "US, a Part 74 licensee: us_part74 (TV channels 2-36, 653-657 MHz) plus the Part 15 "
    "614-616 (mics only) and 657-663 MHz bands",
    US_PART74.segments[:6] + (_US15_GUARD_BAND, _US74_653, _US15_DUPLEX_GAP),
)
"""US, a Part 74 licensee: the Part 74 bands, plus the Part 15 bands outside them that need no
licence (614-616 MHz mics only, 657-663 MHz)."""

REGIONS: tuple[Region, ...] = (US_PART15, US_PART15_HAWAII, US_PART74, US_PART74_PART15)


def region_by_name(name: str) -> Optional[Region]:
    return next((r for r in REGIONS if r.name == name), None)
