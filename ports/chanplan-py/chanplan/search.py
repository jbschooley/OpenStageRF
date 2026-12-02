# SPDX-License-Identifier: AGPL-3.0-or-later
"""Candidate frequencies, the compatible-set search, and TV-channel windows for groups
(core/chanplan/src/search.rs).

The search is the reference's depth-first branch and bound over candidates in frequency order:
most carriers, then the largest worst margin.  Same inputs, same result, same number of
candidate checks.  The reference works in caller buffers whose sizes change its answer when
they run out (fewer candidates, or "out of budget"), so ``best_set`` takes the same sizes as
optional arguments and defaults them to what the host tool allocates.
"""

from __future__ import annotations

import math
from dataclasses import dataclass, field
from typing import Optional, Sequence

from .device import WMAS, Device
from .imd import Carrier, Options, View, Worst, assess, margin_floor
from .region import Env, Placement, Segment, place
from .span import HZ_MAX, HZ_MIN, Hz, Span, div, div_euclid, rem_euclid

MAX_SET = 32
"""Most carriers in one set (chosen, not counting fixed ones)."""


@dataclass(frozen=True, slots=True)
class Problem:
    """What to place, where, among what."""

    dev: Device
    env: Env
    fixed: Sequence[Carrier] = ()
    """Carriers already on air: sources and victims, never moved."""
    opts: Options = field(default_factory=Options)


def _region_per_channel(seg: Segment, dev: Device) -> bool:
    if dev.cls == WMAS:
        return seg.wmas.single_channel if seg.wmas is not None else False
    return False


def candidates(p: Problem, window: Span, step: Hz, cap: float = math.inf) -> list[Hz]:
    """The centres where one carrier of ``p.dev`` may sit with its occupied span inside
    ``window``, ascending.  Within each placement region (a TV channel for a WMAS, else a
    segment) it takes the lowest legal centre, then every ``step`` above it, then the highest
    legal centre.  Candidates already in conflict with a fixed carrier are dropped.  At most
    ``cap`` of them (the reference's output buffer length)."""
    dev = p.dev
    raster = max(dev.raster, 1)
    st = div(max(step, raster) + raster - 1, raster) * raster
    b = dev.spectrum.occupied
    out: list[Hz] = []
    last = [HZ_MIN]

    def try_push(f: Hz) -> None:
        if len(out) >= cap or f <= last[0]:
            return
        if not isinstance(place(p.dev, p.env, f), Placement):
            return
        if p.fixed:
            if margin_floor(View([Carrier(f, p.dev)], p.fixed), 0, p.opts, 0) < 0:
                return
        out.append(f)
        last[0] = f

    def push_region(reg: Span) -> None:
        r = Span(max(reg.lo, window.lo), min(reg.hi, window.hi))
        # The floor (``place``'s BelowMinEdge) as a lower bound: the first candidate is the
        # lowest centre it allows.
        lo = max(r.lo + div(b, 2), dev.lowest_centre())
        hi = r.hi - (b - div(b, 2))
        if hi < lo:
            return
        for t in dev.tuning:
            a = max(lo, t.lo)
            z = min(hi, t.hi)
            if z < a:
                continue
            a = div_euclid(a, raster) * raster + (raster if rem_euclid(a, raster) != 0 else 0)
            z = div_euclid(z, raster) * raster
            f = a
            while True:
                if f > z:
                    break
                try_push(f)
                if f == z:
                    break
                f = min(f + st, z)

    for seg in p.env.region.segments:
        if not seg.allows(dev.cls):
            continue
        if seg.channelised() and _region_per_channel(seg, dev):
            first = seg.first_channel
            last_ch = seg.last_channel()
            if last_ch is None:
                last_ch = first
            for ch in range(first, last_ch + 1):
                s = seg.channel_span(ch)
                if s is not None:
                    push_region(s)
        else:
            push_region(seg.span)
    return out


@dataclass(frozen=True, slots=True)
class Limits:
    max_n: int
    """Stop growing a set at this many carriers (at most ``MAX_SET``)."""
    budget: int
    """Candidate checks before giving up on proving the result best."""


@dataclass(frozen=True, slots=True)
class Found:
    """The best set found."""

    centres: list[Hz]
    margin: Hz
    """Worst margin, ``HZ_MAX`` when no term applies."""
    exhaustive: bool
    """The search finished inside its budget, so no better set exists among the candidates."""
    checks: int
    """Candidate checks used."""

    @property
    def n(self) -> int:
        return len(self.centres)


def spacing_bound(cands: Sequence[Hz], spacing: Hz) -> list[int]:
    """``ub[i]``: the most candidates from ``cands[i:]`` that are pairwise at least ``spacing``
    apart.  Length ``len(cands) + 1``."""
    n = len(cands)
    ub = [0] * (n + 1)
    j = n
    for i in range(n - 1, -1, -1):
        while j > i + 1 and cands[j - 1] - cands[i] >= spacing:
            j -= 1
        ub[i] = max(1 + ub[j], ub[i + 1])
    return ub


def best_set(
    p: Problem,
    cands: Sequence[Hz],
    lim: Limits,
    ub_len: Optional[int] = None,
    slab: Optional[int] = None,
) -> Found:
    """The best compatible set among ``cands`` (ascending, at most 65535 of them): most carriers,
    then the largest worst margin.

    ``ub_len`` and ``slab`` are the reference's working-memory sizes (``ub`` entries, one more
    than the candidates it may use, and entries for the per-level candidate lists; running out
    of ``slab`` counts as running out of budget).  Defaults: ``len(cands) + 1`` and
    ``len(cands) * (MAX_SET + 1)``, enough always."""
    max_n = min(lim.max_n, MAX_SET)
    budget = lim.budget
    if ub_len is None:
        ub_len = len(cands) + 1
    nc = min(len(cands), 65535, max(ub_len - 1, 0))
    cs = list(cands[:nc])
    ub = spacing_bound(cs, p.dev.min_spacing())
    if slab is None:
        slab = nc * (MAX_SET + 1)
    idx = [0] * slab
    mg = [0] * slab
    dev, fixed, opts = p.dev, p.fixed, p.opts
    st = _State()

    def run(start: int, length: int, margin: Hz) -> None:
        n = len(st.set)
        if n > st.best_n or (n == st.best_n and margin > st.best_margin):
            st.best_n = n
            st.best_centres = [c.centre for c in st.set]
            st.best_margin = margin
        if st.out_of_budget or n >= max_n:
            return
        for pos in range(length):
            ci = idx[start + pos]
            mi = mg[start + pos]
            bound = min(n + min(ub[ci], length - pos), max_n)
            if bound < st.best_n or (bound == st.best_n and margin <= st.best_margin):
                break
            new_margin = min(margin, mi)
            if bound == st.best_n and new_margin <= st.best_margin:
                continue
            st.set.append(Carrier(cs[ci], dev))
            # The candidates above ci that still fit, with their margins against the new set.
            child = start + length
            clen = 0
            k = len(st.set)
            if k < max_n:
                for q in range(pos + 1, length):
                    if st.checks >= budget or child + clen >= slab:
                        st.out_of_budget = True
                        break
                    st.checks += 1
                    cj = idx[start + q]
                    trial = st.set + [Carrier(cs[cj], dev)]
                    m = margin_floor(View(trial, fixed), k, opts, 0)
                    if m >= 0:
                        idx[child + clen] = cj
                        mg[child + clen] = m
                        clen += 1
            run(child, clen, new_margin)
            st.set.pop()
            if st.out_of_budget:
                return

    # The root list: every candidate, with its margin against the fixed carriers.
    length = 0
    for i, c in enumerate(cs):
        if length >= slab:
            st.out_of_budget = True
            break
        if not fixed:
            m = HZ_MAX
        else:
            m = margin_floor(View([Carrier(c, dev)], fixed), 0, opts, 0)
        if m >= 0:
            idx[length] = i
            mg[length] = m
            length += 1
    run(0, length, HZ_MAX)
    return Found(st.best_centres, st.best_margin, not st.out_of_budget, st.checks)


class _State:
    __slots__ = ("set", "best_n", "best_centres", "best_margin", "checks", "out_of_budget")

    def __init__(self) -> None:
        self.set: list[Carrier] = []
        self.best_n = 0
        self.best_centres: list[Hz] = []
        self.best_margin = HZ_MIN
        self.checks = 0
        self.out_of_budget = False


def assess_set(p: Problem, centres: Sequence[Hz]) -> Worst:
    """The worst terms of a set of ``p.dev`` carriers against the fixed carriers."""
    chosen = [Carrier(c, p.dev) for c in list(centres)[:MAX_SET]]
    return assess(View(chosen, p.fixed), None, p.opts)


@dataclass(frozen=True, slots=True)
class Window:
    """A window a group lives in."""

    span: Span
    first_channel: int
    """TV channels it covers (0, 0 for a segment that is not channelised)."""
    last_channel: int


def tv_windows(
    p: Problem, per_group: int, probe: float = math.inf, cap: float = math.inf
) -> list[Window]:
    """Windows of ``per_group`` consecutive TV channels (by number, within one segment), tiled
    from the lowest channel the device can use, plus one window per non-channelised segment that
    allows the device's class.  Windows with no candidate are left out.  ``probe`` is the
    reference's candidate buffer length (0 finds no candidate anywhere); ``cap`` its output
    length."""
    per = max(per_group, 1)
    out: list[Window] = []

    def any_candidate(s: Span) -> bool:
        return len(candidates(p, s, s.width(), probe)) > 0

    for seg in p.env.region.segments:
        if not seg.allows(p.dev.cls):
            continue
        if not seg.channelised():
            if any_candidate(seg.span) and len(out) < cap:
                out.append(Window(seg.span, 0, 0))
            continue
        first = seg.first_channel
        last = seg.last_channel()
        if last is None:
            last = first
        start = None
        for ch in range(first, last + 1):
            s = seg.channel_span(ch)
            assert s is not None
            if any_candidate(s):
                start = ch
                break
        if start is None:
            continue
        ch = start
        while ch <= last:
            # u8 arithmetic: saturating add, then the segment's last channel.
            hi_ch = min(min(ch + per - 1, 255), last)
            lo_s = seg.channel_span(ch)
            hi_s = seg.channel_span(hi_ch)
            assert lo_s is not None and hi_s is not None
            s = Span(lo_s.lo, hi_s.hi)
            if any_candidate(s) and len(out) < cap:
                out.append(Window(s, ch, hi_ch))
            if hi_ch >= 255:
                break
            ch = hi_ch + 1
    return out
