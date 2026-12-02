// SPDX-License-Identifier: AGPL-3.0-or-later
// Intermodulation of wide carriers, and the margin of a set of carriers
// (core/chanplan/src/imd.rs).
//
// A product sum(k_i * f_i) (sum(k_i) = 1) of carriers with widths W_i occupies sum(|k_i| * W_i)
// centred on sum(k_i * f_i).  A term is one thing that can go wrong: two carriers too close
// (TxTx), or one product too close to a victim carrier that is not one of its own sources.  Its
// margin is the edge gap minus the victim's guard for that kind; a set is compatible when every
// margin is at least zero.  Terms are visited in the reference's order, so the first worst term
// and the early-stop value of `marginFloor` match it exactly.

import type { Device, Guards } from "./device.js";
import { skirtOrOccupied } from "./device.js";
import { type Hz, type Span, HZ_MAX, centred, gap } from "./span.js";

/** What a term checks (Rust `Kind` variant names). */
export type Kind = "TxTx" | "Im3x2" | "Im3x3" | "Im5x2" | "Im5x3" | "Im7x2";

export const KINDS: readonly Kind[] = ["TxTx", "Im3x2", "Im3x3", "Im5x2", "Im5x3", "Im7x2"];

export const KIND_LABEL: Readonly<Record<Kind, string>> = {
  TxTx: "tx-tx",
  Im3x2: "3rd order 2-tx",
  Im3x3: "3rd order 3-tx",
  Im5x2: "5th order 2-tx",
  Im5x3: "5th order 3-tx",
  Im7x2: "7th order 2-tx",
};

/** The victim-side guard for a kind, or `null` when that order is not checked. */
export function guardFor(kind: Kind, g: Guards): Hz | null {
  switch (kind) {
    case "TxTx":
      return g.txTx;
    case "Im3x2":
      return g.im3x2;
    case "Im3x3":
      return g.im3x3;
    case "Im5x2":
      return g.im5x2;
    case "Im5x3":
      return g.im5x3;
    case "Im7x2":
      return g.im7x2;
  }
}

/** Which width of each source sets a product's span. */
export type WidthBasis = "occupied" | "skirt" | "point";

export interface Options {
  readonly basis: WidthBasis;
}

export const DEFAULT_OPTIONS: Options = { basis: "occupied" };

export interface Carrier {
  readonly centre: Hz;
  readonly dev: Device;
}

export function carrier(centre: Hz, dev: Device): Carrier {
  return { centre, dev };
}

export function occupiedSpan(c: Carrier): Span {
  return centred(c.centre, c.dev.spectrum.occupied);
}

function basisWidth(c: Carrier, basis: WidthBasis): Hz {
  switch (basis) {
    case "occupied":
      return c.dev.spectrum.occupied;
    case "skirt":
      return skirtOrOccupied(c.dev.spectrum);
    case "point":
      return 0;
  }
}

/** One checked term.  Indices count the chosen carriers first, then the fixed ones. */
export interface Term {
  readonly kind: Kind;
  /** Coefficients of the sources (`[2, -1, 0]` for 2f1 - f2); for TxTx, `[1, 0, 0]`. */
  readonly coeffs: readonly [number, number, number];
  readonly sources: readonly [number, number, number];
  readonly nSources: number;
  readonly victim: number;
  /** The product's span (for TxTx, the first carrier's occupied span). */
  readonly product: Span;
  /** Edge gap between `product` and the victim's occupied span. */
  readonly gap: Hz;
  readonly guard: Hz;
  /** `gap - guard`; negative means a conflict. */
  readonly margin: Hz;
}

/**
 * A set being checked: carriers being placed, plus fixed carriers already on air.  Terms made
 * only of fixed carriers are skipped.
 */
export interface View {
  readonly chosen: readonly Carrier[];
  readonly fixed: readonly Carrier[];
}

export function view(chosen: readonly Carrier[], fixed: readonly Carrier[] = []): View {
  return { chosen, fixed };
}

interface Pattern {
  readonly kind: Kind;
  readonly k: readonly [number, number, number];
  readonly n: 2 | 3;
  /** Two equal coefficients at these positions: enumerate them in index order only. */
  readonly sym: readonly [number, number] | null;
}

const PATTERNS: readonly Pattern[] = [
  { kind: "Im3x2", k: [2, -1, 0], n: 2, sym: null },
  { kind: "Im3x3", k: [1, 1, -1], n: 3, sym: [0, 1] },
  { kind: "Im5x2", k: [3, -2, 0], n: 2, sym: null },
  { kind: "Im5x3", k: [3, -1, -1], n: 3, sym: [1, 2] },
  { kind: "Im5x3", k: [2, 1, -2], n: 3, sym: null },
  { kind: "Im7x2", k: [4, -3, 0], n: 2, sym: null },
];

/**
 * Calls `f` with every term of `v`, or only the terms involving carrier `involve` (as a source
 * or the victim) when it is given.  Stops when `f` returns `false`.  Kinds that no carrier in
 * the view has a guard for are skipped whole.
 */
export function walk(
  v: View,
  involve: number | null,
  opts: Options,
  f: (t: Term) => boolean,
): void {
  const nc = v.chosen.length;
  const n = nc + v.fixed.length;
  const all: Carrier[] = [...v.chosen, ...v.fixed];
  const occ: Span[] = all.map(occupiedSpan);

  // Tx-Tx.
  for (let i = 0; i < n; i++) {
    for (let j = i + 1; j < n; j++) {
      if (involve !== null && involve !== i && involve !== j) continue;
      if (!(i < nc || j < nc)) continue;
      const a = all[i]!;
      const b = all[j]!;
      const guard = Math.max(a.dev.guards.txTx, b.dev.guards.txTx);
      const g = gap(occ[i]!, occ[j]!);
      const t: Term = {
        kind: "TxTx",
        coeffs: [1, 0, 0],
        sources: [i, 0, 0],
        nSources: 1,
        victim: j,
        product: occ[i]!,
        gap: g,
        guard,
        margin: g - guard,
      };
      if (!f(t)) return;
    }
  }

  const widths: Hz[] = all.map((c) => basisWidth(c, opts.basis));
  for (const p of PATTERNS) {
    const anyGuard = all.some((c) => guardFor(p.kind, c.dev.guards) !== null);
    if (!anyGuard || n < p.n + 1) continue;
    const total = p.n === 2 ? n * n : n * n * n;
    for (let code = 0; code < total; code++) {
      const s0 = code % n;
      const s1 = Math.floor(code / n) % n;
      const s2 = p.n === 3 ? Math.floor(code / (n * n)) : 0;
      if (s0 === s1 || (p.n === 3 && (s2 === s0 || s2 === s1))) continue;
      const src = p.n === 3 ? [s0, s1, s2] : [s0, s1];
      if (p.sym !== null && src[p.sym[0]]! > src[p.sym[1]]!) continue;
      const srcHasX = involve === null ? null : src.includes(involve);
      let centre = 0;
      let width = 0;
      for (let q = 0; q < p.n; q++) {
        const k = p.k[q]!;
        centre += k * all[src[q]!]!.centre;
        width += Math.abs(k) * widths[src[q]!]!;
      }
      const product = centred(centre, width);
      const srcOurs = src.some((x) => x < nc);
      const check = (vi: number): boolean => {
        if (src.includes(vi)) return true;
        if (!srcOurs && vi >= nc) return true;
        const guard = guardFor(p.kind, all[vi]!.dev.guards);
        if (guard === null) return true;
        const g = gap(product, occ[vi]!);
        return f({
          kind: p.kind,
          coeffs: p.k,
          sources: [s0, s1, s2],
          nSources: p.n,
          victim: vi,
          product,
          gap: g,
          guard,
          margin: g - guard,
        });
      };
      if (srcHasX === false) {
        if (!check(involve!)) return;
      } else {
        for (let vi = 0; vi < n; vi++) {
          if (!check(vi)) return;
        }
      }
    }
  }
}

/** The worst term overall and the worst product term (TxTx left out). */
export interface Worst {
  readonly any: Term | null;
  readonly imd: Term | null;
}

/** The smallest margin, or `HZ_MAX` when there is no term. */
export function worstMargin(w: Worst): Hz {
  return w.any === null ? HZ_MAX : w.any.margin;
}

/** The worst terms of `v` (or of those involving `involve`). */
export function assess(v: View, involve: number | null, opts: Options): Worst {
  let any: Term | null = null;
  let imd: Term | null = null;
  walk(v, involve, opts, (t) => {
    if (any === null || t.margin < any.margin) any = t;
    if (t.kind !== "TxTx" && (imd === null || t.margin < imd.margin)) imd = t;
    return true;
  });
  return { any, imd };
}

/**
 * The smallest margin of the terms involving `involve`, stopping early (and returning a value
 * below `floor`) as soon as one falls below `floor`.  `HZ_MAX` when there is no term.
 */
export function marginFloor(v: View, involve: number | null, opts: Options, floor: Hz): Hz {
  let m = HZ_MAX;
  walk(v, involve, opts, (t) => {
    m = Math.min(m, t.margin);
    return m >= floor;
  });
  return m;
}
