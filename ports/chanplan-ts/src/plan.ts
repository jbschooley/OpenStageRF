// SPDX-License-Identifier: AGPL-3.0-or-later
// Group tables and the firmware pair table for one radio profile (tools/chanplan `plan_profile`
// and `firmware_table`, the host side of docs/rf/channel_plan.md section 5.1).
//
// The host computes the groups and the pair advice; the firmware only carries them as tables
// (Jacob, 2026-10-15).  These are operator-facing lists: the operator picks a group and a
// channel for each radio, and the pair advice is a warning to show, never a reason to pick or
// change a channel automatically.  `excludedTv` and
// `forbidden` are what the operator entered or ticked; nothing here reads scan levels.

import type { Device } from "./device.js";
import { type Carrier, type Options, type Term, worstMargin } from "./imd.js";
import { type Env, type PowerRef, type Region, place, regionSpan } from "./region.js";
import { type Problem, MAX_SET, assessSet, bestSet, candidates, tvWindows } from "./search.js";
import { type Hz, type Span, HZ_MAX, KHZ, MHZ, contains, div, span } from "./span.js";
import type { Spur } from "./spur.js";

/** Search settings for a table (tools/chanplan `Settings`). */
export interface Settings {
  /** Candidate step for the groups and the per-N table. */
  readonly step: Hz;
  /** Candidate checks per group (and per row of the per-N table). */
  readonly budget: number;
  /** Most groups in a table. */
  readonly maxGroups: number;
  /** A group with fewer channels than this ends the list (it is not kept). */
  readonly minChannels: number;
  /** Centre-to-centre distance a group's channels keep from every channel of the groups found
   * before it, in percent of the device's occupied width. */
  readonly separationPct: number;
  /** TV channels per compact group's window. */
  readonly compactChannels: number;
  /** Candidate step inside a compact group's window. */
  readonly compactStep: Hz;
  /** A window whose best set has fewer channels than this gets no compact group. */
  readonly compactMin: number;
  /** Largest N in the per-N table. */
  readonly maxNTable: number;
  /** Only plan inside this span. */
  readonly limit: Span;
}

/** The settings of the committed tables (tools/chanplan `SETTINGS`). */
export const SETTINGS: Settings = {
  step: 250 * KHZ,
  budget: 400_000,
  maxGroups: 12,
  minChannels: 4,
  separationPct: 50,
  compactChannels: 4,
  compactStep: 100 * KHZ,
  compactMin: 2,
  maxNTable: 12,
  limit: span(470 * MHZ, 663 * MHZ),
};

/** `band`: spread over the whole planning span; `compact`: packed into a few TV channels. */
export type GroupKind = "band" | "compact";

/** One group: channels that can all run at once. */
export interface Group {
  /** `G1`, `G2`, ... (spread, by size, largest first), then `C1`, `C2`, ... (compact, in
   * frequency order). */
  readonly name: string;
  readonly kind: GroupKind;
  readonly window: Span;
  readonly channels: Hz[];
  /** Per channel: TV channel (0 for a non-channelised segment), power limit, reference. */
  readonly placement: [number, number, PowerRef][];
  readonly worst: Term | null;
  readonly worstImd: Term | null;
  readonly exhaustive: boolean;
  readonly checks: number;
}

/** TV channels a group's carriers sit in, consecutive duplicates removed (Rust `dedup`). */
export function groupTvChannels(g: Group): number[] {
  const out: number[] = [];
  for (const [ch] of g.placement) {
    if (ch !== 0 && out[out.length - 1] !== ch) out.push(ch);
  }
  return out;
}

/** Best set for N carriers anywhere in the band. */
export interface PerN {
  readonly n: number;
  readonly channels: Hz[];
  /** `null` when no term applies. */
  readonly margin: Hz | null;
  readonly exhaustive: boolean;
}

export interface ProfilePlan {
  readonly problem: Problem;
  readonly groups: Group[];
  readonly perN: PerN[];
  readonly candidatesBand: number;
}

/** Buffer sizes the host tool gives the engine (they change answers when they run out). */
const CAND_CAP = 20_000;
const WINDOW_CAP = 256;

function makeGroup(
  p: Problem,
  name: string,
  kind: GroupKind,
  window: Span,
  cands: readonly Hz[],
  budget: number,
  maxN: number,
): Group {
  const f = bestSet(p, cands, { maxN, budget });
  const channels = f.centres.slice();
  const w = assessSet(p, channels);
  const placement = channels.map((c): [number, number, PowerRef] => {
    const r = place(p.dev, p.env, c);
    if (!r.ok) throw new Error("search returned an illegal centre");
    return [r.placement.channel ?? 0, r.placement.powerMw, r.placement.powerRef];
  });
  return {
    name,
    kind,
    window,
    channels,
    placement,
    worst: w.any,
    worstImd: w.imd,
    exhaustive: f.exhaustive,
    checks: f.checks,
  };
}

/**
 * The groups of one profile, as Shure and Sennheiser lay them out: each the largest compatible
 * set the search finds over the whole band, among the candidates at least `separationPct` of the
 * occupied width from every channel of the groups found before it; then numbered `G1`, `G2`, ...
 * by size, largest first (a stable sort).  Also the best set per N band-wide.
 */
export function planProfile(
  dev: Device,
  region: Region,
  excludedTv: readonly number[],
  forbidden: readonly Span[],
  fixed: readonly Carrier[],
  opts: Options,
  s: Settings = SETTINGS,
  spurs: readonly Spur[] = [],
): ProfilePlan {
  const env: Env = { region, excludedTv, forbidden, spurs };
  const p: Problem = { dev, env, fixed, opts };
  const r = regionSpan(region);
  if (r === null) throw new Error(`region ${region.name} has no segments`);
  const band = span(Math.max(r.lo, s.limit.lo), Math.min(r.hi, s.limit.hi));
  const all = candidates(p, band, s.step, CAND_CAP);

  const sep = div(dev.spectrum.occupied * s.separationPct, 100);
  const found: Group[] = [];
  const used: Hz[] = [];
  for (let k = 0; k < s.maxGroups; k++) {
    const cands = all.filter((c) => used.every((u) => Math.abs(c - u) >= sep));
    if (cands.length === 0) break;
    const g = makeGroup(p, "", "band", band, cands, s.budget, MAX_SET);
    if (g.channels.length < Math.max(s.minChannels, 1)) break;
    used.push(...g.channels);
    found.push(g);
  }
  // Array.prototype.sort is stable (ES2019), as Rust's sort_by_key.
  const groups = found
    .slice()
    .sort((a, b) => b.channels.length - a.channels.length)
    .map((g, i) => ({ ...g, name: `G${i + 1}` }));

  // Compact groups C1, C2, ...: one per window of `compactChannels` TV channels (a segment
  // without TV channels is a window of its own), as many channels as the window holds, packed:
  // the shortest run of the window's candidates from the bottom whose best set is still that
  // large (a binary search).
  let k = 0;
  for (const w of tvWindows(p, s.compactChannels, CAND_CAP, WINDOW_CAP)) {
    if (!contains(band, w.span)) continue;
    const cands = candidates(p, w.span, s.compactStep, CAND_CAP);
    const n = cands.length;
    if (n === 0) continue;
    const most = (m: number): number =>
      bestSet(p, cands.slice(0, m), { maxN: MAX_SET, budget: s.budget }).centres.length;
    const full = most(n);
    let lo = Math.max(full, 1);
    let hi = n;
    while (lo < hi) {
      const mid = lo + Math.floor((hi - lo) / 2);
      if (most(mid) >= full) hi = mid;
      else lo = mid + 1;
    }
    const g = makeGroup(p, "", "compact", w.span, cands.slice(0, hi), s.budget, MAX_SET);
    if (g.channels.length < Math.max(s.compactMin, 1)) continue;
    k++;
    groups.push({ ...g, name: `C${k}` });
  }

  const perN: PerN[] = [];
  const top = groups.find((g) => g.kind === "band")?.channels.length ?? 0;
  for (let n = 1; n <= Math.min(top, s.maxNTable); n++) {
    const f = bestSet(p, all, { maxN: n, budget: s.budget });
    if (f.centres.length < n) break;
    perN.push({
      n,
      channels: f.centres.slice(),
      margin: f.margin === HZ_MAX ? null : f.margin,
      exhaustive: f.exhaustive,
    });
  }
  return { problem: p, groups, perN, candidatesBand: all.length };
}

/** The firmware's view of one profile (tools/chanplan `FwTable`). */
export interface FwTable {
  /** Every channel the groups use, ascending. */
  readonly channels: Hz[];
  /** `[a, b, margin]`: indices into `channels`, `a < b`, sorted; the pair's worst margin
   * (negative).  Every other pair of two different channels is compatible. */
  readonly incompatible: [number, number, Hz][];
}

/**
 * Checks every pair of the plan's channels with the engine, under the plan's own environment
 * and options.
 */
export function firmwareTable(plan: {
  readonly problem: Problem;
  readonly groups: readonly { readonly channels: readonly Hz[] }[];
}): FwTable {
  const all = plan.groups.flatMap((g) => g.channels);
  const channels = [...new Set(all)].sort((a, b) => a - b);
  const incompatible: [number, number, Hz][] = [];
  for (let a = 0; a < channels.length; a++) {
    for (let b = a + 1; b < channels.length; b++) {
      const m = worstMargin(assessSet(plan.problem, [channels[a]!, channels[b]!]));
      if (m < 0) incompatible.push([a, b, m]);
    }
  }
  return { channels, incompatible };
}

