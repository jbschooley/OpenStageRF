// SPDX-License-Identifier: AGPL-3.0-or-later
// Candidate frequencies, the compatible-set search, and TV-channel windows for groups
// (core/chanplan/src/search.rs).
//
// The search is the reference's depth-first branch and bound over candidates in frequency order:
// most carriers, then the largest worst margin.  Same inputs, same result, same number of
// candidate checks.  The reference works in caller buffers; their sizes change its answer when
// they run out (fewer candidates, or "out of budget"), so `bestSet` takes the same sizes as
// optional arguments and defaults them to what the host tool allocates.

import type { Device } from "./device.js";
import { lowestCentre, minSpacing } from "./device.js";
import {
  type Carrier,
  type Options,
  type Worst,
  assess,
  carrier,
  marginFloor,
  view,
} from "./imd.js";
import { type Env, type Segment, allows, channelSpan, channelised, lastChannel, place } from "./region.js";
import { type Hz, type Span, HZ_MAX, HZ_MIN, div, divEuclid, remEuclid, span, spanWidth } from "./span.js";

/** Most carriers in one set (chosen, not counting fixed ones). */
export const MAX_SET = 32;

/** What to place, where, among what. */
export interface Problem {
  readonly dev: Device;
  readonly env: Env;
  /** Carriers already on air: sources and victims, never moved. */
  readonly fixed: readonly Carrier[];
  readonly opts: Options;
}

function regionPerChannel(seg: Segment, dev: Device): boolean {
  return dev.class === "wmas" ? (seg.wmas?.singleChannel ?? false) : false;
}

/**
 * The centres where one carrier of `p.dev` may sit with its occupied span inside `window`,
 * ascending.  Within each placement region (a TV channel for a WMAS, else a segment) it takes
 * the lowest legal centre, then every `step` above it, then the highest legal centre.
 * Candidates already in conflict with a fixed carrier are dropped.  At most `cap` of them (the
 * reference's output buffer length).
 */
export function candidates(p: Problem, window: Span, step: Hz, cap: number = Infinity): Hz[] {
  const dev = p.dev;
  const raster = Math.max(dev.raster, 1);
  const st = div(Math.max(step, raster) + raster - 1, raster) * raster;
  const b = dev.spectrum.occupied;
  const out: Hz[] = [];
  let last = HZ_MIN;
  const tryPush = (f: Hz): void => {
    if (out.length >= cap || f <= last) return;
    if (!place(p.dev, p.env, f).ok) return;
    if (p.fixed.length > 0) {
      if (marginFloor(view([carrier(f, p.dev)], p.fixed), 0, p.opts, 0) < 0) return;
    }
    out.push(f);
    last = f;
  };
  const pushRegion = (reg: Span): void => {
    const r = span(Math.max(reg.lo, window.lo), Math.min(reg.hi, window.hi));
    // The floor (`place`'s BelowMinEdge) as a lower bound: the first candidate is the lowest
    // centre it allows.
    const lo = Math.max(r.lo + div(b, 2), lowestCentre(dev));
    const hi = r.hi - (b - div(b, 2));
    if (hi < lo) return;
    for (const t of dev.tuning) {
      let a = Math.max(lo, t.lo);
      let z = Math.min(hi, t.hi);
      if (z < a) continue;
      a = divEuclid(a, raster) * raster + (remEuclid(a, raster) !== 0 ? raster : 0);
      z = divEuclid(z, raster) * raster;
      let f = a;
      for (;;) {
        if (f > z) break;
        tryPush(f);
        if (f === z) break;
        f = Math.min(f + st, z);
      }
    }
  };
  for (const seg of p.env.region.segments) {
    if (!allows(seg, dev.class)) continue;
    if (channelised(seg) && regionPerChannel(seg, dev)) {
      const first = seg.firstChannel;
      const lastCh = lastChannel(seg) ?? first;
      for (let ch = first; ch <= lastCh; ch++) {
        const s = channelSpan(seg, ch);
        if (s !== null) pushRegion(s);
      }
    } else {
      pushRegion(seg.span);
    }
  }
  return out;
}

export interface Limits {
  /** Stop growing a set at this many carriers (at most `MAX_SET`). */
  readonly maxN: number;
  /** Candidate checks before giving up on proving the result best. */
  readonly budget: number;
}

/** The best set found. */
export interface Found {
  readonly centres: Hz[];
  /** Worst margin, `HZ_MAX` when no term applies. */
  readonly margin: Hz;
  /** The search finished inside its budget, so no better set exists among the candidates. */
  readonly exhaustive: boolean;
  /** Candidate checks used. */
  readonly checks: number;
}

/**
 * The reference's working-memory sizes: `ub` entries (one more than the candidates it may use)
 * and `slab` entries for the per-level candidate lists.  Running out of `slab` counts as running
 * out of budget.  Defaults: `candidates + 1` and `candidates * (MAX_SET + 1)`, enough always.
 */
export interface ScratchSize {
  readonly ub?: number;
  readonly slab?: number;
}

/**
 * `ub[i]`: the most candidates from `cands[i..]` that are pairwise at least `spacing` apart.
 * Length `cands.length + 1`.  Values are Rust `u16`s.
 */
export function spacingBound(cands: readonly Hz[], spacing: Hz): number[] {
  const n = cands.length;
  const ub = new Array<number>(n + 1).fill(0);
  let j = n;
  for (let i = n - 1; i >= 0; i--) {
    while (j > i + 1 && cands[j - 1]! - cands[i]! >= spacing) j--;
    ub[i] = Math.max(1 + ub[j]!, ub[i + 1]!);
  }
  return ub;
}

/**
 * The best compatible set among `cands` (ascending, at most 65535 of them): most carriers, then
 * the largest worst margin.
 */
export function bestSet(
  p: Problem,
  cands: readonly Hz[],
  lim: Limits,
  scratch: ScratchSize = {},
): Found {
  const maxN = Math.min(lim.maxN, MAX_SET);
  const budget = lim.budget;
  const ubLen = scratch.ub ?? cands.length + 1;
  const nc = Math.min(cands.length, 65535, Math.max(ubLen - 1, 0));
  const cs = cands.slice(0, nc);
  const ub = spacingBound(cs, minSpacing(p.dev));
  const slab = scratch.slab ?? nc * (MAX_SET + 1);
  const idx = new Uint16Array(slab);
  const mg = new Float64Array(slab);
  const set: Carrier[] = [];
  let bestN = 0;
  let bestCentres: Hz[] = [];
  let bestMargin = HZ_MIN;
  let checks = 0;
  let outOfBudget = false;

  const run = (start: number, len: number, margin: Hz): void => {
    const n = set.length;
    if (n > bestN || (n === bestN && margin > bestMargin)) {
      bestN = n;
      bestCentres = set.map((c) => c.centre);
      bestMargin = margin;
    }
    if (outOfBudget || n >= maxN) return;
    for (let pos = 0; pos < len; pos++) {
      const ci = idx[start + pos]!;
      const mi = mg[start + pos]!;
      const bound = Math.min(n + Math.min(ub[ci]!, len - pos), maxN);
      if (bound < bestN || (bound === bestN && margin <= bestMargin)) break;
      const newMargin = Math.min(margin, mi);
      if (bound === bestN && newMargin <= bestMargin) continue;
      set.push(carrier(cs[ci]!, p.dev));
      // The candidates above ci that still fit, with their margins against the new set.
      const child = start + len;
      let clen = 0;
      if (set.length < maxN) {
        for (let q = pos + 1; q < len; q++) {
          if (checks >= budget || child + clen >= slab) {
            outOfBudget = true;
            break;
          }
          checks++;
          const cj = idx[start + q]!;
          const trial = [...set, carrier(cs[cj]!, p.dev)];
          const m = marginFloor(view(trial, p.fixed), set.length, p.opts, 0);
          if (m >= 0) {
            idx[child + clen] = cj;
            mg[child + clen] = m;
            clen++;
          }
        }
      }
      run(child, clen, newMargin);
      set.pop();
      if (outOfBudget) return;
    }
  };

  // The root list: every candidate, with its margin against the fixed carriers.
  let len = 0;
  for (let i = 0; i < nc; i++) {
    if (len >= slab) {
      outOfBudget = true;
      break;
    }
    const m =
      p.fixed.length === 0
        ? HZ_MAX
        : marginFloor(view([carrier(cs[i]!, p.dev)], p.fixed), 0, p.opts, 0);
    if (m >= 0) {
      idx[len] = i;
      mg[len] = m;
      len++;
    }
  }
  run(0, len, HZ_MAX);
  return { centres: bestCentres, margin: bestMargin, exhaustive: !outOfBudget, checks };
}

/** The worst terms of a set of `p.dev` carriers against the fixed carriers. */
export function assessSet(p: Problem, centres: readonly Hz[]): Worst {
  const set = centres.slice(0, MAX_SET).map((c) => carrier(c, p.dev));
  return assess(view(set, p.fixed), null, p.opts);
}

/** A window a group lives in. */
export interface Window {
  readonly span: Span;
  /** TV channels it covers (0, 0 for a segment that is not channelised). */
  readonly firstChannel: number;
  readonly lastChannel: number;
}

/**
 * Windows of `perGroup` consecutive TV channels (by number, within one segment), tiled from the
 * lowest channel the device can use, plus one window per non-channelised segment that allows
 * the device's class.  Windows with no candidate are left out.  `probe` is the reference's
 * candidate buffer length (0 finds no candidate anywhere); `cap` its output length.
 */
export function tvWindows(
  p: Problem,
  perGroup: number,
  probe: number = Infinity,
  cap: number = Infinity,
): Window[] {
  const per = Math.max(perGroup, 1);
  const out: Window[] = [];
  const any = (s: Span): boolean => candidates(p, s, spanWidth(s), probe).length > 0;
  for (const seg of p.env.region.segments) {
    if (!allows(seg, p.dev.class)) continue;
    if (!channelised(seg)) {
      if (any(seg.span) && out.length < cap) {
        out.push({ span: seg.span, firstChannel: 0, lastChannel: 0 });
      }
      continue;
    }
    const first = seg.firstChannel;
    const last = lastChannel(seg) ?? first;
    let start: number | null = null;
    for (let ch = first; ch <= last; ch++) {
      if (any(channelSpan(seg, ch)!)) {
        start = ch;
        break;
      }
    }
    if (start === null) continue;
    let ch = start;
    while (ch <= last) {
      // u8 arithmetic: saturating add, then the segment's last channel.
      const hiCh = Math.min(Math.min(ch + per - 1, 255), last);
      const s = span(channelSpan(seg, ch)!.lo, channelSpan(seg, hiCh)!.hi);
      if (any(s) && out.length < cap) {
        out.push({ span: s, firstChannel: ch, lastChannel: hiCh });
      }
      if (hiCh >= 255) break;
      ch = hiCh + 1;
    }
  }
  return out;
}
