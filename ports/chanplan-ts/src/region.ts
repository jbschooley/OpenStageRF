// SPDX-License-Identifier: AGPL-3.0-or-later
// Band segments per region, and whether one carrier may sit at a frequency
// (core/chanplan/src/region.rs).  The US tables are the reference's rows, checked against the
// shared vectors (data.json).

import type { Device, DeviceClass } from "./device.js";
import { widest } from "./device.js";
import { type Spur, spurMargin } from "./spur.js";
import {
  type Hz,
  type Span,
  KHZ,
  MHZ,
  centred,
  contains,
  containsPoint,
  div,
  gap,
  remEuclid,
  span,
  spanWidth,
} from "./span.js";

/** What a power limit is measured as (Rust `PowerRef::label()`). */
export type PowerRef = "EIRP" | "conducted";

/** Rules for wireless multichannel audio systems (WMAS) in a segment. */
export interface WmasRule {
  readonly maxBw: Hz;
  /** In a channelised segment, the carrier must lie inside one channel. */
  readonly singleChannel: boolean;
  readonly powerLe1MhzMw: number;
  readonly powerGt1MhzMw: number;
}

/** Rules for single-channel wireless microphones (and IEMs) in a segment. */
export interface MicRule {
  readonly maxBw: Hz;
  /** The centre must be offset from the segment's band limits by a multiple of this. */
  readonly offsetStep: Hz;
  readonly powerMw: number;
}

export interface Segment {
  readonly span: Span;
  readonly label: string;
  /** Width of the TV channels the segment is cut into, from `span.lo`; 0 when it is not. */
  readonly channelWidth: Hz;
  /** Number of the channel that starts at `span.lo` (when channelised). */
  readonly firstChannel: number;
  readonly wmas: WmasRule | null;
  readonly mic: MicRule | null;
  readonly powerRef: PowerRef;
  readonly cite: string;
}

export function channelised(seg: Segment): boolean {
  return seg.channelWidth > 0;
}

/**
 * The channel number containing `f` (a frequency on a channel's upper edge belongs to that
 * channel, so pass `hi - 1` for the top of a span).  Channel numbers are Rust `u8`s; segments are
 * assumed to have fewer than 256 channels.
 */
export function channelOf(seg: Segment, f: Hz): number | null {
  if (!channelised(seg) || !containsPoint(seg.span, f)) return null;
  const idx = div(f - seg.span.lo, seg.channelWidth);
  const last = div(spanWidth(seg.span) - 1, seg.channelWidth);
  return seg.firstChannel + Math.min(idx, last);
}

export function channelSpan(seg: Segment, ch: number): Span | null {
  if (!channelised(seg) || ch < seg.firstChannel) return null;
  const lo = seg.span.lo + (ch - seg.firstChannel) * seg.channelWidth;
  const s = span(lo, lo + seg.channelWidth);
  return contains(seg.span, s) ? s : null;
}

export function lastChannel(seg: Segment): number | null {
  if (!channelised(seg)) return null;
  return seg.firstChannel + div(spanWidth(seg.span), seg.channelWidth) - 1;
}

export function allows(seg: Segment, cls: DeviceClass): boolean {
  return cls === "wmas" ? seg.wmas !== null : seg.mic !== null;
}

export interface Region {
  readonly name: string;
  readonly summary: string;
  /** Sorted by frequency, not overlapping. */
  readonly segments: readonly Segment[];
}

export function regionSpan(r: Region): Span | null {
  const first = r.segments[0];
  const last = r.segments[r.segments.length - 1];
  if (first === undefined || last === undefined) return null;
  return span(first.span.lo, last.span.hi);
}

/** The local environment a plan is made for. */
export interface Env {
  readonly region: Region;
  /** TV channels in use locally: no carrier may overlap them. */
  readonly excludedTv: readonly number[];
  /** Spans to keep clear by the device's `guards.forbidden`. */
  readonly forbidden: readonly Span[];
  /** Our own hardware's lines (spur.ts): a carrier's widest known span keeps
   * `guards.forbidden` from every `exclude` line. */
  readonly spurs: readonly Spur[];
}

export function envOf(region: Region): Env {
  return { region, excludedTv: [], forbidden: [], spurs: [] };
}

/** Where a carrier sits and what it may radiate there. */
export interface Placement {
  readonly segment: number;
  /** The TV channel it lies in (WMAS in a channelised segment), or the lowest it overlaps. */
  readonly channel: number | null;
  readonly powerMw: number;
  readonly powerRef: PowerRef;
}

/** Why a carrier may not sit at a frequency (Rust `Refusal` variant names). */
export type Refusal =
  | { readonly kind: "NotTunable" }
  | { readonly kind: "BelowMinEdge" }
  | { readonly kind: "OffRaster" }
  | { readonly kind: "OutsideBand" }
  | { readonly kind: "ClassNotAllowed" }
  | { readonly kind: "TooWide" }
  | { readonly kind: "StraddlesTvChannel" }
  | { readonly kind: "ExcludedTvChannel"; readonly channel: number }
  | { readonly kind: "Forbidden"; readonly index: number }
  | { readonly kind: "Spur"; readonly index: number };

export type PlaceResult =
  | { readonly ok: true; readonly placement: Placement }
  | { readonly ok: false; readonly refusal: Refusal };

function refuse(refusal: Refusal): PlaceResult {
  return { ok: false, refusal };
}

/**
 * Can `dev` transmit a carrier centred on `centre` in `env`?  Checks, in order: tuning range,
 * the device's lowest edge, raster, segment, class, width, TV channel fit, excluded channels,
 * forbidden spans, our own hardware's lines.
 */
export function place(dev: Device, env: Env, centre: Hz): PlaceResult {
  if (!dev.tuning.some((t) => containsPoint(t, centre))) return refuse({ kind: "NotTunable" });
  if (centred(centre, widest(dev.spectrum)).lo - dev.edgeMargin < dev.minEdge) {
    return refuse({ kind: "BelowMinEdge" });
  }
  if (dev.raster > 0 && remEuclid(centre, dev.raster) !== 0) return refuse({ kind: "OffRaster" });
  const b = dev.spectrum.occupied;
  const occ = centred(centre, b);
  const si = env.region.segments.findIndex((s) => contains(s.span, occ));
  const seg = env.region.segments[si];
  if (seg === undefined) return refuse({ kind: "OutsideBand" });
  let channel: number | null = null;
  let powerMw: number;
  if (dev.class === "wmas") {
    const w = seg.wmas;
    if (w === null) return refuse({ kind: "ClassNotAllowed" });
    if (b > w.maxBw) return refuse({ kind: "TooWide" });
    if (channelised(seg) && w.singleChannel) {
      const lo = channelOf(seg, occ.lo);
      const hi = channelOf(seg, occ.hi - 1);
      if (lo !== hi) return refuse({ kind: "StraddlesTvChannel" });
      channel = lo;
    }
    powerMw = b > MHZ ? w.powerGt1MhzMw : w.powerLe1MhzMw;
  } else {
    const m = seg.mic;
    if (m === null) return refuse({ kind: "ClassNotAllowed" });
    if (b > m.maxBw) return refuse({ kind: "TooWide" });
    if (m.offsetStep > 0 && remEuclid(centre - seg.span.lo, m.offsetStep) !== 0) {
      return refuse({ kind: "OffRaster" });
    }
    powerMw = m.powerMw;
  }
  if (channelised(seg)) {
    const lo = channelOf(seg, occ.lo) ?? 0;
    const hi = channelOf(seg, occ.hi - 1) ?? 0;
    if (channel === null) channel = lo;
    for (let ch = lo; ch <= hi; ch++) {
      if (env.excludedTv.includes(ch)) return refuse({ kind: "ExcludedTvChannel", channel: ch });
    }
  }
  for (let i = 0; i < env.forbidden.length; i++) {
    if (gap(occ, env.forbidden[i]!) < dev.guards.forbidden) {
      return refuse({ kind: "Forbidden", index: i });
    }
  }
  for (let i = 0; i < env.spurs.length; i++) {
    const s = env.spurs[i]!;
    if (s.policy === "exclude" && spurMargin(dev, centre, s) < 0) {
      return refuse({ kind: "Spur", index: i });
    }
  }
  return { ok: true, placement: { segment: si, channel, powerMw, powerRef: seg.powerRef } };
}

// ---------------------------------------------------------------------------------------------
// United States (47 CFR 15.236, 74.802, 74.861, 73.603; docs/rf/channel_plan.md §3)
// ---------------------------------------------------------------------------------------------

const US15_TV_WMAS: WmasRule = {
  maxBw: 6 * MHZ,
  singleChannel: true,
  powerLe1MhzMw: 50,
  powerGt1MhzMw: 100,
};
const US15_TV_MIC: MicRule = { maxBw: 200 * KHZ, offsetStep: 25 * KHZ, powerMw: 50 };
const US15_GAP_MIC: MicRule = { maxBw: 200 * KHZ, offsetStep: 25 * KHZ, powerMw: 20 };
const US15_GAP_WMAS: WmasRule = {
  maxBw: 6 * MHZ,
  singleChannel: true,
  powerLe1MhzMw: 20,
  powerGt1MhzMw: 20,
};

const CITE_15_TV = "47 CFR 15.236(c)(1), (d)(1), (e), (f); channel numbers 73.603(a)";

function us15Tv(lo: Hz, hi: Hz, first: number, label: string): Segment {
  return {
    span: span(lo, hi),
    label,
    channelWidth: 6 * MHZ,
    firstChannel: first,
    wmas: US15_TV_WMAS,
    mic: US15_TV_MIC,
    powerRef: "EIRP",
    cite: CITE_15_TV,
  };
}

const US15_GUARD_BAND: Segment = {
  span: span(614 * MHZ, 616 * MHZ),
  label: "600 MHz guard band (mics only)",
  channelWidth: 0,
  firstChannel: 0,
  wmas: null,
  mic: US15_GAP_MIC,
  powerRef: "EIRP",
  cite: "47 CFR 15.236(c)(3) (WMAS only in (c)(1)-(2)), (d)(2)",
};

const US15_DUPLEX_GAP: Segment = {
  span: span(657 * MHZ, 663 * MHZ),
  label: "600 MHz duplex gap 657-663",
  channelWidth: 0,
  firstChannel: 0,
  wmas: US15_GAP_WMAS,
  mic: US15_GAP_MIC,
  powerRef: "EIRP",
  cite: "47 CFR 15.236(c)(2), (d)(2), (f)(2)",
};

/** US, Part 15 unlicensed.  608-614 (channel 37) is absent. */
export const US_PART15: Region = {
  name: "us_part15",
  summary:
    "US, Part 15 unlicensed: TV channels 2-36 (WMAS inside one channel, 50 mW EIRP up to 1 MHz, 100 mW above), 614-616 mics only and 657-663 at 20 mW EIRP",
  segments: [
    us15Tv(54 * MHZ, 72 * MHZ, 2, "TV 2-4"),
    us15Tv(76 * MHZ, 88 * MHZ, 5, "TV 5-6"),
    us15Tv(174 * MHZ, 216 * MHZ, 7, "TV 7-13"),
    us15Tv(470 * MHZ, 608 * MHZ, 14, "TV 14-36"),
    US15_GUARD_BAND,
    US15_DUPLEX_GAP,
  ],
};

/** Hawaii: channel 17 (488-494 MHz) is not a broadcast TV channel there (73.603(d)). */
export const US_PART15_HAWAII: Region = {
  name: "us_part15_hawaii",
  summary: "US Part 15 as us_part15, without channel 17 (488-494 MHz, 73.603(d))",
  segments: [
    us15Tv(54 * MHZ, 72 * MHZ, 2, "TV 2-4"),
    us15Tv(76 * MHZ, 88 * MHZ, 5, "TV 5-6"),
    us15Tv(174 * MHZ, 216 * MHZ, 7, "TV 7-13"),
    us15Tv(470 * MHZ, 488 * MHZ, 14, "TV 14-16"),
    us15Tv(494 * MHZ, 608 * MHZ, 18, "TV 18-36"),
    US15_GUARD_BAND,
    US15_DUPLEX_GAP,
  ],
};

const CITE_74_TV = "47 CFR 74.802(a)-(c), 74.861(e)(1), (e)(5); channel numbers 73.603(a)";
const US74_VHF_WMAS: WmasRule = {
  maxBw: 6 * MHZ,
  singleChannel: true,
  powerLe1MhzMw: 50,
  powerGt1MhzMw: 50,
};
const US74_VHF_MIC: MicRule = { maxBw: 200 * KHZ, offsetStep: 25 * KHZ, powerMw: 50 };
const US74_UHF_WMAS: WmasRule = {
  maxBw: 6 * MHZ,
  singleChannel: true,
  powerLe1MhzMw: 250,
  powerGt1MhzMw: 250,
};
const US74_UHF_MIC: MicRule = { maxBw: 200 * KHZ, offsetStep: 25 * KHZ, powerMw: 250 };

function us74(
  lo: Hz,
  hi: Hz,
  first: number,
  label: string,
  wmas: WmasRule,
  mic: MicRule,
  powerRef: PowerRef,
): Segment {
  return {
    span: span(lo, hi),
    label,
    channelWidth: 6 * MHZ,
    firstChannel: first,
    wmas,
    mic,
    powerRef,
    cite: CITE_74_TV,
  };
}

const US74_653: Segment = {
  span: span(653 * MHZ, 657 * MHZ),
  label: "600 MHz duplex gap 653-657 (licensed)",
  channelWidth: 0,
  firstChannel: 0,
  wmas: { maxBw: 4 * MHZ, singleChannel: true, powerLe1MhzMw: 20, powerGt1MhzMw: 20 },
  mic: { maxBw: 200 * KHZ, offsetStep: 25 * KHZ, powerMw: 20 },
  powerRef: "EIRP",
  cite: "47 CFR 74.802(a), (c); 74.861(e)(1)(iii), (e)(5)",
};

/** US, Part 74 licensed low-power auxiliary.  608-614 is absent. */
export const US_PART74: Region = {
  name: "us_part74",
  summary:
    "US, Part 74 licensed LPAS: TV channels 2-36 (250 mW conducted in 470-608, WMAS inside one channel) and 653-657 (20 mW EIRP, WMAS up to 4 MHz)",
  segments: [
    us74(54 * MHZ, 72 * MHZ, 2, "TV 2-4", US74_VHF_WMAS, US74_VHF_MIC, "EIRP"),
    us74(76 * MHZ, 88 * MHZ, 5, "TV 5-6", US74_VHF_WMAS, US74_VHF_MIC, "EIRP"),
    us74(174 * MHZ, 216 * MHZ, 7, "TV 7-13", US74_VHF_WMAS, US74_VHF_MIC, "EIRP"),
    us74(470 * MHZ, 488 * MHZ, 14, "TV 14-16", US74_UHF_WMAS, US74_UHF_MIC, "conducted"),
    us74(488 * MHZ, 494 * MHZ, 17, "TV 17", US74_UHF_WMAS, US74_UHF_MIC, "conducted"),
    us74(494 * MHZ, 608 * MHZ, 18, "TV 18-36", US74_UHF_WMAS, US74_UHF_MIC, "conducted"),
    US74_653,
  ],
};

/**
 * US, a Part 74 licensee: the Part 74 bands, plus the Part 15 bands outside them that need no
 * licence (614-616 MHz mics only, 657-663 MHz).
 */
export const US_PART74_PART15: Region = {
  name: "us_part74_part15",
  summary:
    "US, a Part 74 licensee: us_part74 (TV channels 2-36, 653-657 MHz) plus the Part 15 614-616 (mics only) and 657-663 MHz bands",
  segments: [...US_PART74.segments.slice(0, 6), US15_GUARD_BAND, US74_653, US15_DUPLEX_GAP],
};

export const REGIONS: readonly Region[] = [US_PART15, US_PART15_HAWAII, US_PART74, US_PART74_PART15];

export function regionByName(name: string): Region | undefined {
  return REGIONS.find((r) => r.name === name);
}
