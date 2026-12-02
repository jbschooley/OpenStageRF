// SPDX-License-Identifier: AGPL-3.0-or-later
// Loads the shared vectors (core/chanplan/vectors/*.json, written by `cargo chanplan vectors`)
// and converts between their JSON shapes and the port's types.

import { existsSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import {
  type Carrier,
  type Device,
  type DeviceClass,
  type Env,
  type Guards,
  type Hz,
  type PlaceResult,
  type Problem,
  type Region,
  type Segment,
  type Span,
  type Spur,
  type Basis,
  type Policy,
  type Clock,
  type Platform,
  type Term,
  type WidthBasis,
  HZ_MAX,
  HZ_MIN,
  carrier,
  regionByName,
  span,
} from "../src/index.js";

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export type Json = any;

/** The vectors directory: $CHANPLAN_VECTORS, else found walking up from this file. */
export function vectorsDir(): string {
  const env = process.env["CHANPLAN_VECTORS"];
  if (env !== undefined && env !== "") return resolve(env);
  let d = dirname(fileURLToPath(import.meta.url));
  for (;;) {
    const c = join(d, "core", "chanplan", "vectors");
    if (existsSync(join(c, "data.json"))) return c;
    const up = dirname(d);
    if (up === d) throw new Error("core/chanplan/vectors not found; set CHANPLAN_VECTORS");
    d = up;
  }
}

export function load(name: string): Json {
  return JSON.parse(readFileSync(join(vectorsDir(), name), "utf8"));
}

export const spanOf = (a: [number, number]): Span => span(a[0], a[1]);
export const spanJ = (s: Span): [number, number] => [s.lo, s.hi];

export function guardsOf(g: Json): Guards {
  return {
    txTx: g.tx_tx,
    im3x2: g.im3_2tx,
    im3x3: g.im3_3tx,
    im5x2: g.im5_2tx,
    im5x3: g.im5_3tx,
    im7x2: g.im7_2tx,
    forbidden: g.forbidden,
  };
}

export function guardsJ(g: Guards): Json {
  return {
    tx_tx: g.txTx,
    im3_2tx: g.im3x2,
    im3_3tx: g.im3x3,
    im5_2tx: g.im5x2,
    im5_3tx: g.im5x3,
    im7_2tx: g.im7x2,
    forbidden: g.forbidden,
  };
}

export function deviceOf(d: Json): Device {
  return {
    name: d.name,
    radioProfile: d.radio_profile,
    summary: d.summary,
    class: d.class as DeviceClass,
    spectrum: { occupied: d.occupied, skirt: d.skirt, mask40: d.mask40 },
    tuning: (d.tuning as [number, number][]).map(spanOf),
    minEdge: d.min_edge,
    edgeMargin: d.edge_margin,
    raster: d.raster,
    guards: guardsOf(d.guards),
    provisional: d.provisional,
    source: d.source,
  };
}

/** A device in the vectors' JSON shape (without the derived `min_spacing`, `widest`,
 * `lowest_centre`). */
export function deviceJ(d: Device): Json {
  return {
    name: d.name,
    radio_profile: d.radioProfile,
    summary: d.summary,
    class: d.class,
    occupied: d.spectrum.occupied,
    skirt: d.spectrum.skirt,
    mask40: d.spectrum.mask40,
    tuning: d.tuning.map(spanJ),
    min_edge: d.minEdge,
    edge_margin: d.edgeMargin,
    raster: d.raster,
    guards: guardsJ(d.guards),
    provisional: d.provisional,
    source: d.source,
  };
}

export function segmentJ(s: Segment): Json {
  return {
    lo: s.span.lo,
    hi: s.span.hi,
    label: s.label,
    channel_width: s.channelWidth,
    first_channel: s.firstChannel,
    wmas:
      s.wmas === null
        ? null
        : {
            max_bw: s.wmas.maxBw,
            single_channel: s.wmas.singleChannel,
            power_le_1mhz_mw: s.wmas.powerLe1MhzMw,
            power_gt_1mhz_mw: s.wmas.powerGt1MhzMw,
          },
    mic:
      s.mic === null
        ? null
        : { max_bw: s.mic.maxBw, offset_step: s.mic.offsetStep, power_mw: s.mic.powerMw },
    power_ref: s.powerRef,
    cite: s.cite,
  };
}

export function regionJ(r: Region): Json {
  return { name: r.name, summary: r.summary, segments: r.segments.map(segmentJ) };
}

export type Devices = Map<string, Device>;

export function devicesOf(file: Json): Devices {
  const m = new Map<string, Device>();
  for (const [k, v] of Object.entries(file.devices)) m.set(k, deviceOf(v));
  return m;
}

export function dev(devs: Devices, name: string): Device {
  const d = devs.get(name);
  if (d === undefined) throw new Error(`device ${name} not in the vectors`);
  return d;
}

export function carriersOf(devs: Devices, v: [number, string][]): Carrier[] {
  return v.map(([c, n]) => carrier(c, dev(devs, n)));
}

export function envOfJ(e: Json): Env {
  const region = regionByName(e.region);
  if (region === undefined) throw new Error(`unknown region ${e.region}`);
  return {
    region,
    excludedTv: e.excluded_tv,
    forbidden: (e.forbidden as [number, number][]).map(spanOf),
    spurs: (e.spurs as Json[]).map(spurOf),
  };
}

/** A spur from `[lo, hi, policy, basis, platform, source, n]`. */
export function spurOf(a: Json): Spur {
  return {
    span: span(a[0], a[1]),
    policy: a[2] as Policy,
    basis: a[3] as Basis,
    platform: a[4],
    source: a[5],
    n: a[6],
  };
}

export function spurJ(s: Spur): Json {
  return [s.span.lo, s.span.hi, s.policy, s.basis, s.platform, s.source, s.n];
}

export function clockJ(c: Clock): Json {
  return [c.name, c.hz, c.tolPpm, c.policy, c.basis, c.source];
}

export function platformJ(p: Platform): Json {
  return {
    name: p.name,
    summary: p.summary,
    clocks: p.clocks.map(clockJ),
    lines: p.lines.map((l) => [l.hz, l.spread, l.levelDb, l.policy, l.source]),
  };
}

export function platformOf(p: Json): Platform {
  return {
    name: p.name,
    summary: p.summary,
    clocks: (p.clocks as Json[]).map((c) => ({
      name: c[0],
      hz: c[1],
      tolPpm: c[2],
      policy: c[3] as Policy,
      basis: c[4] as Basis,
      source: c[5],
    })),
    lines: (p.lines as Json[]).map((l) => ({
      hz: l[0],
      spread: l[1],
      levelDb: l[2],
      policy: l[3] as Policy,
      source: l[4],
    })),
  };
}

export function problemOf(devs: Devices, p: Json): Problem {
  return {
    dev: dev(devs, p.device),
    env: envOfJ(p.env),
    fixed: carriersOf(devs, p.fixed),
    opts: { basis: p.basis as WidthBasis },
  };
}

/** A term in the vectors' array layout. */
export function termJ(t: Term | null): Json {
  if (t === null) return null;
  return [
    t.kind,
    [...t.coeffs],
    [...t.sources],
    t.nSources,
    t.victim,
    t.product.lo,
    t.product.hi,
    t.gap,
    t.guard,
    t.margin,
  ];
}

/** `HZ_MAX` as null, as the vectors write it. */
export function marginJ(m: Hz): number | null {
  return m === HZ_MAX ? null : m;
}

/** A margin floor: null is `Hz::MIN`. */
export function floorOf(f: number | null): Hz {
  return f === null ? HZ_MIN : f;
}

export function placeJ(centre: Hz, r: PlaceResult): Json {
  if (r.ok) {
    const p = r.placement;
    return [centre, "ok", p.segment, p.channel, p.powerMw, p.powerRef];
  }
  const e = r.refusal;
  if (e.kind === "ExcludedTvChannel") return [centre, e.kind, e.channel];
  if (e.kind === "Forbidden" || e.kind === "Spur") return [centre, e.kind, e.index];
  return [centre, e.kind];
}
