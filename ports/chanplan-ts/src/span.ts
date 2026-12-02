// SPDX-License-Identifier: AGPL-3.0-or-later
// Frequencies, closed intervals and the integer arithmetic of `core/chanplan` (lib.rs).
//
// All frequencies and widths are integer hertz held in a JS number: exact up to 2^53, far above
// any value the engine forms (products reach a few times 10^9).  Rust's `Hz::MAX` / `Hz::MIN`
// sentinels are `HZ_MAX` / `HZ_MIN` (the infinities), which compare the same way.

/** A frequency or a width, in hertz (an integer). */
export type Hz = number;
export const KHZ: Hz = 1_000;
export const MHZ: Hz = 1_000_000;
/** Rust `Hz::MAX`: "no term". */
export const HZ_MAX: Hz = Number.POSITIVE_INFINITY;
/** Rust `Hz::MIN`. */
export const HZ_MIN: Hz = Number.NEGATIVE_INFINITY;

/** Integer division truncating toward zero (Rust `/` on integers). */
export function div(a: number, b: number): number {
  let q = Math.trunc(a / b);
  // The float quotient can be one off near an integer: correct it so the remainder has the
  // dividend's sign and is smaller than the divisor.
  const dir = Math.sign(a) * Math.sign(b);
  const r = a - q * b;
  if (r !== 0 && Math.sign(r) !== Math.sign(a)) q -= dir;
  else if (Math.abs(r) >= Math.abs(b)) q += dir;
  return q;
}

/** Rust `rem_euclid`: the remainder in `[0, |b|)`. */
export function remEuclid(a: number, b: number): number {
  const r = a % b;
  return r < 0 ? r + Math.abs(b) : r;
}

/** Rust `div_euclid`. */
export function divEuclid(a: number, b: number): number {
  return (a - remEuclid(a, b)) / b;
}

/** A closed frequency interval `[lo, hi]`. */
export interface Span {
  readonly lo: Hz;
  readonly hi: Hz;
}

export function span(lo: Hz, hi: Hz): Span {
  return { lo, hi };
}

/** The interval of `width` centred on `centre` (an odd width puts the extra hertz on top). */
export function centred(centre: Hz, width: Hz): Span {
  const half = div(width, 2);
  return { lo: centre - half, hi: centre + (width - half) };
}

export function spanWidth(s: Span): Hz {
  return s.hi - s.lo;
}

export function spanCentre(s: Span): Hz {
  return s.lo + div(s.hi - s.lo, 2);
}

export function contains(s: Span, other: Span): boolean {
  return other.lo >= s.lo && other.hi <= s.hi;
}

export function containsPoint(s: Span, f: Hz): boolean {
  return f >= s.lo && f <= s.hi;
}

/**
 * Edge-to-edge distance to `other`: positive when apart, zero when touching, minus the overlap
 * when they overlap.
 */
export function gap(s: Span, other: Span): Hz {
  const above = other.lo - s.hi;
  const below = s.lo - other.hi;
  return above > below ? above : below;
}

export function spanEquals(a: Span, b: Span): boolean {
  return a.lo === b.lo && a.hi === b.hi;
}
