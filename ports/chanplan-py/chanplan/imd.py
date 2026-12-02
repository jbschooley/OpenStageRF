# SPDX-License-Identifier: AGPL-3.0-or-later
"""Intermodulation of wide carriers, and the margin of a set of carriers
(core/chanplan/src/imd.rs).

A product ``sum(k_i * f_i)`` (``sum(k_i) = 1``) of carriers with widths ``W_i`` occupies
``sum(|k_i| * W_i)`` centred on ``sum(k_i * f_i)``.  A term is one thing that can go wrong: two
carriers too close (``TxTx``), or one product too close to a victim carrier that is not one of
its own sources.  Its margin is the edge gap minus the victim's guard for that kind; a set is
compatible when every margin is at least zero.  Terms are visited in the reference's order, so
the first worst term and the early-stop value of ``margin_floor`` match it exactly.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Callable, Optional, Sequence

from .device import Device, Guards
from .span import HZ_MAX, Hz, Span, div

TX_TX = "TxTx"
IM3X2 = "Im3x2"
IM3X3 = "Im3x3"
IM5X2 = "Im5x2"
IM5X3 = "Im5x3"
IM7X2 = "Im7x2"
KINDS = (TX_TX, IM3X2, IM3X3, IM5X2, IM5X3, IM7X2)
"""What a term checks (Rust ``Kind`` variant names), in the reference's order."""

KIND_LABEL = {
    TX_TX: "tx-tx",
    IM3X2: "3rd order 2-tx",
    IM3X3: "3rd order 3-tx",
    IM5X2: "5th order 2-tx",
    IM5X3: "5th order 3-tx",
    IM7X2: "7th order 2-tx",
}

_GUARD_FIELD = {
    IM3X2: "im3_2tx",
    IM3X3: "im3_3tx",
    IM5X2: "im5_2tx",
    IM5X3: "im5_3tx",
    IM7X2: "im7_2tx",
}


def guard_for(kind: str, g: Guards) -> Optional[Hz]:
    """The victim-side guard for a kind, or ``None`` when that order is not checked."""
    if kind == TX_TX:
        return g.tx_tx
    return getattr(g, _GUARD_FIELD[kind])


OCCUPIED = "occupied"
SKIRT = "skirt"
POINT = "point"
"""Which width of each source sets a product's span."""


@dataclass(frozen=True, slots=True)
class Options:
    basis: str = OCCUPIED


DEFAULT_OPTIONS = Options()


@dataclass(frozen=True, slots=True)
class Carrier:
    centre: Hz
    dev: Device

    def occupied(self) -> Span:
        return Span.centred(self.centre, self.dev.spectrum.occupied)

    def width(self, basis: str) -> Hz:
        if basis == OCCUPIED:
            return self.dev.spectrum.occupied
        if basis == SKIRT:
            return self.dev.spectrum.skirt_or_occupied()
        if basis == POINT:
            return 0
        raise ValueError(f"unknown width basis {basis!r}")


@dataclass(frozen=True, slots=True)
class Term:
    """One checked term.  Indices count the chosen carriers first, then the fixed ones."""

    kind: str
    coeffs: tuple[int, int, int]
    """Coefficients of the sources (``(2, -1, 0)`` for 2f1 - f2); for TxTx, ``(1, 0, 0)``."""
    sources: tuple[int, int, int]
    n_sources: int
    victim: int
    product: Span
    """The product's span (for TxTx, the first carrier's occupied span)."""
    gap: Hz
    """Edge gap between ``product`` and the victim's occupied span."""
    guard: Hz
    margin: Hz
    """``gap - guard``; negative means a conflict."""


@dataclass(frozen=True, slots=True)
class View:
    """A set being checked: carriers being placed, plus fixed carriers already on air.  Terms
    made only of fixed carriers are skipped."""

    chosen: Sequence[Carrier]
    fixed: Sequence[Carrier] = ()


# (kind, coefficients, number of sources, symmetric positions or None)
_PATTERNS = (
    (IM3X2, (2, -1, 0), 2, None),
    (IM3X3, (1, 1, -1), 3, (0, 1)),
    (IM5X2, (3, -2, 0), 2, None),
    (IM5X3, (3, -1, -1), 3, (1, 2)),
    (IM5X3, (2, 1, -2), 3, None),
    (IM7X2, (4, -3, 0), 2, None),
)


def walk(
    view: View, involve: Optional[int], opts: Options, f: Callable[[Term], bool]
) -> None:
    """Calls ``f`` with every term of ``view``, or only the terms involving carrier ``involve``
    (as a source or the victim) when it is given.  Stops when ``f`` returns ``False``.  Kinds
    that no carrier in the view has a guard for are skipped whole."""
    carriers = list(view.chosen) + list(view.fixed)
    nc = len(view.chosen)
    n = len(carriers)
    occ = [c.occupied() for c in carriers]
    lo = [s.lo for s in occ]
    hi = [s.hi for s in occ]

    # Tx-Tx.
    for i in range(n):
        for j in range(i + 1, n):
            if involve is not None and involve != i and involve != j:
                continue
            if not (i < nc or j < nc):
                continue
            guard = max(carriers[i].dev.guards.tx_tx, carriers[j].dev.guards.tx_tx)
            g = occ[i].gap(occ[j])
            t = Term(TX_TX, (1, 0, 0), (i, 0, 0), 1, j, occ[i], g, guard, g - guard)
            if not f(t):
                return

    centres = [c.centre for c in carriers]
    widths = [c.width(opts.basis) for c in carriers]
    for kind, k, np_, sym in _PATTERNS:
        guards = [guard_for(kind, c.dev.guards) for c in carriers]
        if all(g is None for g in guards) or n < np_ + 1:
            continue
        k0, k1, k2 = k
        a0, a1, a2 = abs(k0), abs(k1), abs(k2)
        total = n * n if np_ == 2 else n * n * n
        for code in range(total):
            s0 = code % n
            s1 = (code // n) % n
            s2 = code // (n * n) if np_ == 3 else 0
            if s0 == s1:
                continue
            if np_ == 3:
                if s2 == s0 or s2 == s1:
                    continue
                src: tuple[int, ...] = (s0, s1, s2)
            else:
                src = (s0, s1)
            if sym is not None and src[sym[0]] > src[sym[1]]:
                continue
            if np_ == 3:
                centre = k0 * centres[s0] + k1 * centres[s1] + k2 * centres[s2]
                width = a0 * widths[s0] + a1 * widths[s1] + a2 * widths[s2]
            else:
                centre = k0 * centres[s0] + k1 * centres[s1]
                width = a0 * widths[s0] + a1 * widths[s1]
            half = div(width, 2)
            p_lo = centre - half
            p_hi = centre + (width - half)
            src_ours = s0 < nc or s1 < nc or (np_ == 3 and s2 < nc)
            if involve is not None and involve not in src:
                victims: Sequence[int] = (involve,)
            else:
                victims = range(n)
            product: Optional[Span] = None
            for v in victims:
                if v in src:
                    continue
                if not src_ours and v >= nc:
                    continue
                guard = guards[v]
                if guard is None:
                    continue
                above = lo[v] - p_hi
                below = p_lo - hi[v]
                g = above if above > below else below
                if product is None:
                    product = Span(p_lo, p_hi)
                t = Term(kind, k, (s0, s1, s2), np_, v, product, g, guard, g - guard)
                if not f(t):
                    return


@dataclass(frozen=True, slots=True)
class Worst:
    """The worst term overall and the worst product term (TxTx left out)."""

    any: Optional[Term] = None
    imd: Optional[Term] = None

    def margin(self) -> Hz:
        """The smallest margin, or ``HZ_MAX`` when there is no term."""
        return HZ_MAX if self.any is None else self.any.margin


def assess(view: View, involve: Optional[int], opts: Options) -> Worst:
    """The worst terms of ``view`` (or of those involving ``involve``)."""
    worst_any: list[Optional[Term]] = [None]
    worst_imd: list[Optional[Term]] = [None]

    def visit(t: Term) -> bool:
        a = worst_any[0]
        if a is None or t.margin < a.margin:
            worst_any[0] = t
        if t.kind != TX_TX:
            m = worst_imd[0]
            if m is None or t.margin < m.margin:
                worst_imd[0] = t
        return True

    walk(view, involve, opts, visit)
    return Worst(worst_any[0], worst_imd[0])


def margin_floor(view: View, involve: Optional[int], opts: Options, floor: Hz) -> Hz:
    """The smallest margin of the terms involving ``involve``, stopping early (and returning a
    value below ``floor``) as soon as one falls below ``floor``.  ``HZ_MAX`` when there is no
    term."""
    m = [HZ_MAX]

    def visit(t: Term) -> bool:
        if t.margin < m[0]:
            m[0] = t.margin
        return m[0] >= floor

    walk(view, involve, opts, visit)
    return m[0]
