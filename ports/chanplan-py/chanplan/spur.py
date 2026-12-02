# SPDX-License-Identifier: AGPL-3.0-or-later
"""Our own hardware's spurs (core/chanplan/src/spur.rs): clocks and measured lines per platform,
the lines a rig puts in a window, the spur rule's margin and the flagged lines of a channel, and
the measured-line file format (tools/chanplan/src/rig.rs).  docs/rf/channel_plan.md §6.

``policy`` is ``"exclude"``, ``"flag"`` or ``"off"`` and ``basis`` ``"computed"`` or
``"measured"`` (the Rust variants' labels)."""

from __future__ import annotations

import math
import re
from dataclasses import dataclass
from typing import Optional, Sequence

from .device import Device
from .span import Hz, Span, div

EXCLUDE = "exclude"
FLAG = "flag"
OFF = "off"
COMPUTED = "computed"
MEASURED = "measured"


@dataclass(frozen=True, slots=True)
class Clock:
    name: str
    hz: Hz
    tol_ppm: int
    policy: str
    basis: str
    source: str

    def harmonic(self, n: int) -> Span:
        """The span the n-th harmonic may occupy: ``n·hz ± n·hz·tol_ppm / 10^6`` (rounded
        down)."""
        h = self.hz * n
        spread = div(h, 1_000_000) * self.tol_ppm + div((h % 1_000_000) * self.tol_ppm, 1_000_000)
        return Span(h - spread, h + spread)

    def harmonics_in(self, window: Span) -> Optional[tuple[int, int]]:
        """The lowest and highest harmonic numbers whose span touches ``window``, or None."""
        if self.hz <= 0 or window.hi < window.lo:
            return None
        top = self.hz + div(self.hz * self.tol_ppm, 1_000_000) + 1
        n = max(div(window.lo, top), 1)
        while self.harmonic(n).hi < window.lo:
            n += 1
        first = n
        last = 0
        while self.harmonic(n).lo <= window.hi:
            last = n
            n += 1
        return (first, last) if last >= first else None


@dataclass(frozen=True, slots=True)
class Line:
    """A measured line (always ``measured``)."""

    hz: Hz
    spread: Hz
    level_db: int
    policy: str
    source: str

    def span(self) -> Span:
        return Span(self.hz - self.spread, self.hz + self.spread)


@dataclass(frozen=True, slots=True)
class Platform:
    name: str
    summary: str
    clocks: tuple[Clock, ...] = ()
    lines: tuple[Line, ...] = ()


@dataclass(frozen=True, slots=True)
class HwSet:
    name: str
    summary: str
    platforms: tuple[Platform, ...]
    profiles: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class Spur:
    span: Span
    policy: str
    basis: str
    platform: int
    """Index of the platform in the list given to ``spurs``."""
    source: int
    """Index into the platform's ``clocks`` (``n >= 1``) or ``lines`` (``n == 0``)."""
    n: int
    """Harmonic number, 0 for a measured line."""


def spurs(platforms: Sequence[Platform], window: Span, cap: float = math.inf) -> list[Spur]:
    """Every line of ``platforms`` whose span touches ``window``: platform by platform, each
    platform's clocks in order (harmonics rising, ``off`` clocks left out), then its measured
    lines (``off`` ones left out).  At most ``cap`` entries (Rust: the buffer's length)."""
    out: list[Spur] = []
    for pi, p in enumerate(platforms):
        for ci, c in enumerate(p.clocks):
            if c.policy == OFF:
                continue
            r = c.harmonics_in(window)
            if r is None:
                continue
            for n in range(r[0], r[1] + 1):
                if len(out) >= cap:
                    return out
                out.append(Spur(c.harmonic(n), c.policy, c.basis, pi, ci, n))
        for li, ln in enumerate(p.lines):
            if ln.policy == OFF or ln.span().gap(window) > 0:
                continue
            if len(out) >= cap:
                return out
            out.append(Spur(ln.span(), ln.policy, MEASURED, pi, li, 0))
    return out


def margin(dev: Device, centre: Hz, s: Spur) -> Hz:
    """Gap from a carrier of ``dev`` on ``centre``, at its widest known width, to the line, less
    the device's ``guards.forbidden``: negative when the line is inside the band plus guard."""
    return Span.centred(centre, dev.spectrum.widest()).gap(s.span) - dev.guards.forbidden


def flagged(dev: Device, lines: Sequence[Spur], centre: Hz) -> list[int]:
    """Indices of the ``flag`` lines inside the band plus guard of a carrier on ``centre``."""
    return [i for i, s in enumerate(lines) if s.policy == FLAG and margin(dev, centre, s) < 0]


HEADER = "freq_hz,spread_hz,level_db,policy,source"
_INT = re.compile(r"[+-]?[0-9]+")


def parse_lines(text: str) -> Optional[list[tuple[int, int, int, str, str]]]:
    """Parses a measured-line file (``channel_plans/spurs/<platform>.csv``, format in
    tools/chanplan/src/rig.rs): rows ``(freq_hz, spread_hz, level_db, policy, source)``, or None
    for a malformed file."""
    rows = []
    header = False
    for raw in text.split("\n"):
        line = raw.strip()
        if line == "" or line.startswith("#"):
            continue
        if not header:
            if line != HEADER:
                return None
            header = True
            continue
        f = line.split(",", 4)
        if len(f) != 5:
            return None
        vals = []
        for x in f[:3]:
            t = x.strip()
            if not _INT.fullmatch(t):
                return None
            v = int(t)
            if not -(2**63) <= v < 2**63:
                return None
            vals.append(v)
        hz, spread, level = vals
        if hz <= 0 or spread < 0 or not -32768 <= level <= 32767:
            return None
        p = f[3].strip()
        if p not in (EXCLUDE, FLAG, OFF):
            return None
        rows.append((hz, spread, level, p, f[4].strip()))
    return rows
