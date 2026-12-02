# SPDX-License-Identifier: AGPL-3.0-or-later
"""Group tables and the firmware pair table for one radio profile (tools/chanplan
``plan_profile`` and ``firmware_table``, the host side of docs/rf/channel_plan.md section 5.1).

The host computes the groups and the pair advice; the firmware only carries them as tables
(Jacob, 2026-10-15).  These are operator-facing lists: the operator picks a group and a channel
for each radio, and the pair advice is a warning to show, never a reason to pick or change a
channel automatically.  ``excluded_tv`` and ``forbidden``
are what the operator entered or ticked; nothing here reads scan levels.
"""

from __future__ import annotations

from dataclasses import dataclass, replace
from typing import Optional, Sequence

from .device import Device
from .imd import Carrier, Options, Term
from .region import Env, Placement, Region, place
from .search import MAX_SET, Limits, Problem, assess_set, best_set, candidates, tv_windows
from .span import HZ_MAX, KHZ, MHZ, Hz, Span
from .spur import Spur


@dataclass(frozen=True, slots=True)
class Settings:
    """Search settings for a table (tools/chanplan ``Settings``)."""

    step: Hz
    """Candidate step for the groups and the per-N table."""
    budget: int
    """Candidate checks per group (and per row of the per-N table)."""
    max_groups: int
    """Most groups in a table."""
    min_channels: int
    """A group with fewer channels than this ends the list (it is not kept)."""
    separation_pct: int
    """Centre-to-centre distance a group's channels keep from every channel of the groups found
    before it, in percent of the device's occupied width."""
    compact_channels: int
    """TV channels per compact group's window."""
    compact_step: Hz
    """Candidate step inside a compact group's window."""
    compact_min: int
    """A window whose best set has fewer channels than this gets no compact group."""
    max_n_table: int
    """Largest N in the per-N table."""
    limit: Span
    """Only plan inside this span."""


SETTINGS = Settings(
    step=250 * KHZ,
    budget=400_000,
    max_groups=12,
    min_channels=4,
    separation_pct=50,
    compact_channels=4,
    compact_step=100 * KHZ,
    compact_min=2,
    max_n_table=12,
    limit=Span(470 * MHZ, 663 * MHZ),
)
"""The settings of the committed tables (tools/chanplan ``SETTINGS``)."""


@dataclass(frozen=True, slots=True)
class Group:
    """One group: channels that can all run at once."""

    name: str
    """``G1``, ``G2``, ... (spread, by size, largest first), then ``C1``, ``C2``, ... (compact,
    in frequency order)."""
    kind: str
    """``band``: spread over the whole planning span; ``compact``: packed into a few TV
    channels."""
    window: Span
    channels: list[Hz]
    placement: list[tuple[int, int, str]]
    """Per channel: TV channel (0 for a non-channelised segment), power limit, reference."""
    worst: Optional[Term]
    worst_imd: Optional[Term]
    exhaustive: bool
    checks: int

    def tv_channels(self) -> list[int]:
        """TV channels the carriers sit in, consecutive duplicates removed (Rust ``dedup``)."""
        out: list[int] = []
        for ch, _, _ in self.placement:
            if ch != 0 and (not out or out[-1] != ch):
                out.append(ch)
        return out


@dataclass(frozen=True, slots=True)
class PerN:
    """Best set for N carriers anywhere in the band."""

    n: int
    channels: list[Hz]
    margin: Optional[Hz]
    """``None`` when no term applies."""
    exhaustive: bool


@dataclass(frozen=True, slots=True)
class ProfilePlan:
    problem: Problem
    groups: list[Group]
    per_n: list[PerN]
    candidates_band: int


# Buffer sizes the host tool gives the engine (they change answers when they run out).
_CAND_CAP = 20_000
_WINDOW_CAP = 256


def _make_group(
    p: Problem, name: str, kind: str, window: Span, cands: Sequence[Hz], budget: int, max_n: int
) -> Group:
    f = best_set(p, cands, Limits(max_n, budget))
    channels = list(f.centres)
    w = assess_set(p, channels)
    placement = []
    for c in channels:
        r = place(p.dev, p.env, c)
        if not isinstance(r, Placement):
            raise AssertionError("search returned an illegal centre")
        placement.append((r.channel if r.channel is not None else 0, r.power_mw, r.power_ref))
    return Group(name, kind, window, channels, placement, w.any, w.imd, f.exhaustive, f.checks)


def plan_profile(
    dev: Device,
    region: Region,
    excluded_tv: Sequence[int] = (),
    forbidden: Sequence[Span] = (),
    fixed: Sequence[Carrier] = (),
    opts: Options = Options(),
    s: Settings = SETTINGS,
    spurs: Sequence[Spur] = (),
) -> ProfilePlan:
    """The groups of one profile, as Shure and Sennheiser lay them out: each the largest
    compatible set the search finds over the whole band, among the candidates at least
    ``s.separation_pct`` of the occupied width from every channel of the groups found before it;
    then numbered ``G1``, ``G2``, ... by size, largest first (a stable sort).  Also the best set
    per N band-wide."""
    env = Env(region, tuple(excluded_tv), tuple(forbidden), tuple(spurs))
    p = Problem(dev, env, list(fixed), opts)
    r = region.span()
    if r is None:
        raise ValueError(f"region {region.name} has no segments")
    band = Span(max(r.lo, s.limit.lo), min(r.hi, s.limit.hi))
    all_cands = candidates(p, band, s.step, _CAND_CAP)

    sep = dev.spectrum.occupied * s.separation_pct // 100
    found: list[Group] = []
    used: list[Hz] = []
    for _ in range(s.max_groups):
        cands = [c for c in all_cands if all(abs(c - u) >= sep for u in used)]
        if not cands:
            break
        g = _make_group(p, "", "band", band, cands, s.budget, MAX_SET)
        if len(g.channels) < max(s.min_channels, 1):
            break
        used.extend(g.channels)
        found.append(g)
    found.sort(key=lambda g: -len(g.channels))  # stable, as Rust's sort_by_key
    groups = [replace(g, name=f"G{i + 1}") for i, g in enumerate(found)]

    # Compact groups C1, C2, ...: one per window of ``compact_channels`` TV channels (a segment
    # without TV channels is a window of its own), as many channels as the window holds, packed:
    # the shortest run of the window's candidates from the bottom whose best set is still that
    # large (a binary search).
    k = 0
    for w in tv_windows(p, s.compact_channels, _CAND_CAP, _WINDOW_CAP):
        if not band.contains(w.span):
            continue
        wc = candidates(p, w.span, s.compact_step, _CAND_CAP)
        n = len(wc)
        if n == 0:
            continue

        def most(m: int) -> int:
            return best_set(p, wc[:m], Limits(MAX_SET, s.budget)).n

        full = most(n)
        lo, hi = max(full, 1), n
        while lo < hi:
            mid = lo + (hi - lo) // 2
            if most(mid) >= full:
                hi = mid
            else:
                lo = mid + 1
        g = _make_group(p, "", "compact", w.span, wc[:hi], s.budget, MAX_SET)
        if len(g.channels) < max(s.compact_min, 1):
            continue
        k += 1
        groups.append(replace(g, name=f"C{k}"))

    per_n: list[PerN] = []
    top = next((len(g.channels) for g in groups if g.kind == "band"), 0)
    for n in range(1, min(top, s.max_n_table) + 1):
        f = best_set(p, all_cands, Limits(n, s.budget))
        if f.n < n:
            break
        per_n.append(
            PerN(n, list(f.centres), None if f.margin == HZ_MAX else f.margin, f.exhaustive)
        )
    return ProfilePlan(p, groups, per_n, len(all_cands))


@dataclass(frozen=True, slots=True)
class FwTable:
    """The firmware's view of one profile (tools/chanplan ``FwTable``)."""

    channels: list[Hz]
    """Every channel the groups use, ascending."""
    incompatible: list[tuple[int, int, Hz]]
    """``(a, b, margin)``: indices into ``channels``, ``a < b``, sorted; the pair's worst margin
    (negative).  Every other pair of two different channels is compatible."""


def firmware_table(problem: Problem, groups: Sequence[Sequence[Hz]]) -> FwTable:
    """Checks every pair of the groups' channels with the engine, under the plan's own
    environment and options.  ``firmware_table(plan.problem, [g.channels for g in plan.groups])``
    is the reference's ``firmware_table(&plan)``."""
    channels = sorted({c for g in groups for c in g})
    incompatible: list[tuple[int, int, Hz]] = []
    for a in range(len(channels)):
        for b in range(a + 1, len(channels)):
            m = assess_set(problem, [channels[a], channels[b]]).margin()
            if m < 0:
                incompatible.append((a, b, m))
    return FwTable(channels, incompatible)


def plan_firmware_table(plan: ProfilePlan) -> FwTable:
    """``firmware_table`` of a plan."""
    return firmware_table(plan.problem, [g.channels for g in plan.groups])
