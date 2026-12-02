// SPDX-License-Identifier: AGPL-3.0-or-later
// Our own hardware's spurs (core/chanplan/src/spur.rs): clocks and measured lines per platform,
// the lines a rig puts in a window, the spur rule's margin and the flagged lines of a channel,
// and the measured-line file format (tools/chanplan/src/rig.rs).  docs/rf/channel_plan.md §6.

import { type Device, widest } from "./device.js";
import { type Hz, type Span, centred, div, gap, span } from "./span.js";

/** Where a clock's frequency or a line comes from (Rust `Basis`, as its label). */
export type Basis = "computed" | "measured";
/** What a line does to a channel (Rust `Policy`, as its label). */
export type Policy = "exclude" | "flag" | "off";

export interface Clock {
  readonly name: string;
  readonly hz: Hz;
  readonly tolPpm: number;
  readonly policy: Policy;
  readonly basis: Basis;
  readonly source: string;
}

/** A measured line (always `measured`). */
export interface Line {
  readonly hz: Hz;
  readonly spread: Hz;
  readonly levelDb: number;
  readonly policy: Policy;
  readonly source: string;
}

export interface Platform {
  readonly name: string;
  readonly summary: string;
  readonly clocks: readonly Clock[];
  readonly lines: readonly Line[];
}

export interface HwSet {
  readonly name: string;
  readonly summary: string;
  readonly platforms: readonly Platform[];
  readonly profiles: readonly string[];
}

/** One line in the band. */
export interface Spur {
  readonly span: Span;
  readonly policy: Policy;
  readonly basis: Basis;
  /** Index of the platform in the list given to `spurs`. */
  readonly platform: number;
  /** Index into the platform's `clocks` (`n >= 1`) or `lines` (`n == 0`). */
  readonly source: number;
  /** Harmonic number, 0 for a measured line. */
  readonly n: number;
}

/** The span the n-th harmonic may occupy: `n·hz ± n·hz·tolPpm / 10^6` (rounded down). */
export function harmonic(c: Clock, n: number): Span {
  const h = c.hz * n;
  const spread = div(h, 1_000_000) * c.tolPpm + div((h % 1_000_000) * c.tolPpm, 1_000_000);
  return span(h - spread, h + spread);
}

/** The lowest and highest harmonic numbers whose span touches `window`, or null. */
export function harmonicsIn(c: Clock, window: Span): [number, number] | null {
  if (c.hz <= 0 || window.hi < window.lo) return null;
  const top = c.hz + div(c.hz * c.tolPpm, 1_000_000) + 1;
  let n = Math.max(div(window.lo, top), 1);
  while (harmonic(c, n).hi < window.lo) n++;
  const first = n;
  let last = 0;
  while (harmonic(c, n).lo <= window.hi) {
    last = n;
    n++;
  }
  return last >= first ? [first, last] : null;
}

export function lineSpan(l: Line): Span {
  return span(l.hz - l.spread, l.hz + l.spread);
}

/**
 * Every line of `platforms` whose span touches `window`: platform by platform, each platform's
 * clocks in order (harmonics rising, `off` clocks left out), then its measured lines (`off` ones
 * left out).  At most `cap` entries (Rust: the output buffer's length).
 */
export function spurs(platforms: readonly Platform[], window: Span, cap = Infinity): Spur[] {
  const out: Spur[] = [];
  for (let pi = 0; pi < platforms.length; pi++) {
    const p = platforms[pi]!;
    for (let ci = 0; ci < p.clocks.length; ci++) {
      const c = p.clocks[ci]!;
      if (c.policy === "off") continue;
      const r = harmonicsIn(c, window);
      if (r === null) continue;
      for (let n = r[0]; n <= r[1]; n++) {
        if (out.length >= cap) return out;
        out.push({ span: harmonic(c, n), policy: c.policy, basis: c.basis, platform: pi, source: ci, n });
      }
    }
    for (let li = 0; li < p.lines.length; li++) {
      const l = p.lines[li]!;
      if (l.policy === "off" || gap(lineSpan(l), window) > 0) continue;
      if (out.length >= cap) return out;
      out.push({ span: lineSpan(l), policy: l.policy, basis: "measured", platform: pi, source: li, n: 0 });
    }
  }
  return out;
}

/** Gap from a carrier of `dev` on `centre`, at its widest known width, to the line, less the
 * device's `guards.forbidden`: negative when the line is inside the band plus the guard. */
export function spurMargin(dev: Device, centre: Hz, s: Spur): Hz {
  return gap(centred(centre, widest(dev.spectrum)), s.span) - dev.guards.forbidden;
}

/** Indices of the `flag` lines inside the band plus guard of a carrier of `dev` on `centre`. */
export function flagged(dev: Device, list: readonly Spur[], centre: Hz): number[] {
  const out: number[] = [];
  list.forEach((s, i) => {
    if (s.policy === "flag" && spurMargin(dev, centre, s) < 0) out.push(i);
  });
  return out;
}

/** One row of a measured-line file: `[freq_hz, spread_hz, level_db, policy, source]`. */
export type LineRow = [Hz, Hz, number, Policy, string];

const HEADER = "freq_hz,spread_hz,level_db,policy,source";

/**
 * Parses a measured-line file (`channel_plans/spurs/<platform>.csv`, format in
 * tools/chanplan/src/rig.rs).  Returns the rows, or null for a malformed file.
 */
export function parseLines(text: string): LineRow[] | null {
  const rows: LineRow[] = [];
  let header = false;
  const int = (x: string): number | null => {
    const t = x.trim();
    // Rust `str::parse::<i64>`: optional sign, ASCII digits only.
    if (!/^[+-]?[0-9]+$/.test(t)) return null;
    const v = Number(t);
    return Number.isSafeInteger(v) ? v : null;
  };
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (line === "" || line.startsWith("#")) continue;
    if (!header) {
      if (line !== HEADER) return null;
      header = true;
      continue;
    }
    // splitn(5, ','): the source keeps its commas.
    const f: string[] = [];
    let rest = line;
    for (let k = 0; k < 4; k++) {
      const i = rest.indexOf(",");
      if (i < 0) break;
      f.push(rest.slice(0, i));
      rest = rest.slice(i + 1);
    }
    f.push(rest);
    if (f.length !== 5) return null;
    const hz = int(f[0]!);
    const spread = int(f[1]!);
    const level = int(f[2]!);
    if (hz === null || spread === null || level === null) return null;
    if (hz <= 0 || spread < 0 || level < -32768 || level > 32767) return null;
    const p = f[3]!.trim();
    if (p !== "exclude" && p !== "flag" && p !== "off") return null;
    rows.push([hz, spread, level, p, f[4]!.trim()]);
  }
  return rows;
}
