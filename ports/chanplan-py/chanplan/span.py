# SPDX-License-Identifier: AGPL-3.0-or-later
"""Frequencies, closed intervals and the integer arithmetic of ``core/chanplan`` (lib.rs).

All frequencies and widths are integer hertz.  ``HZ_MAX`` and ``HZ_MIN`` are Rust's ``i64::MAX``
and ``i64::MIN``, the reference's sentinels ("no term", "no floor").
"""

from __future__ import annotations

from dataclasses import dataclass

Hz = int
KHZ: Hz = 1_000
MHZ: Hz = 1_000_000
HZ_MAX: Hz = 2**63 - 1
HZ_MIN: Hz = -(2**63)


def div(a: int, b: int) -> int:
    """Integer division truncating toward zero (Rust ``/``)."""
    q = abs(a) // abs(b)
    return q if (a >= 0) == (b >= 0) else -q


def rem_euclid(a: int, b: int) -> int:
    """Rust ``rem_euclid``: the remainder in ``[0, |b|)``."""
    return a % abs(b)


def div_euclid(a: int, b: int) -> int:
    """Rust ``div_euclid``."""
    return (a - rem_euclid(a, b)) // b


@dataclass(frozen=True, slots=True)
class Span:
    """A closed frequency interval ``[lo, hi]``."""

    lo: Hz
    hi: Hz

    @staticmethod
    def centred(centre: Hz, width: Hz) -> Span:
        """The interval of ``width`` centred on ``centre`` (an odd width puts the extra hertz on
        top)."""
        half = div(width, 2)
        return Span(centre - half, centre + (width - half))

    def width(self) -> Hz:
        return self.hi - self.lo

    def centre(self) -> Hz:
        return self.lo + div(self.hi - self.lo, 2)

    def contains(self, other: Span) -> bool:
        return other.lo >= self.lo and other.hi <= self.hi

    def contains_point(self, f: Hz) -> bool:
        return self.lo <= f <= self.hi

    def gap(self, other: Span) -> Hz:
        """Edge-to-edge distance: positive when apart, zero when touching, minus the overlap."""
        above = other.lo - self.hi
        below = self.lo - other.hi
        return above if above > below else below
