// SPDX-License-Identifier: AGPL-3.0-or-later
// Built-in data, span arithmetic, segment helpers and placement rules against the vectors.

import assert from "node:assert/strict";
import { describe, it } from "node:test";

import {
  BUILTIN,
  KHZ,
  KIND_LABEL,
  KINDS,
  MAX_SET,
  MHZ,
  OSRF_GUARDS,
  OSRF_EDGE_MARGIN,
  OSRF_MIN_EDGE,
  OSRF_RASTER,
  REGIONS,
  allows,
  centred,
  channelOf,
  channelSpan,
  channelised,
  contains,
  containsPoint,
  gap,
  lastChannel,
  lowestCentre,
  minSpacing,
  widest,
  place,
  regionByName,
  regionSpan,
  spanCentre,
  spanWidth,
} from "../src/index.js";
import {
  type Json,
  dev,
  deviceJ,
  devicesOf,
  envOfJ,
  guardsJ,
  load,
  placeJ,
  regionJ,
  spanJ,
  spanOf,
} from "./vectors.js";

describe("data.json", () => {
  const data = load("data.json");
  it("constants", () => {
    const c = data.constants;
    assert.equal(KHZ, c.KHZ);
    assert.equal(MHZ, c.MHZ);
    assert.equal(MAX_SET, c.MAX_SET);
    assert.equal(OSRF_RASTER, c.OSRF_RASTER);
    assert.equal(OSRF_MIN_EDGE, c.OSRF_MIN_EDGE);
    assert.equal(OSRF_EDGE_MARGIN, c.OSRF_EDGE_MARGIN);
    assert.deepEqual(guardsJ(OSRF_GUARDS), c.OSRF_GUARDS);
  });
  it("kinds", () => {
    assert.deepEqual(
      KINDS.map((k) => [k, KIND_LABEL[k]]),
      data.kinds,
    );
  });
  it("built-in devices", () => {
    assert.equal(BUILTIN.length, data.builtin.length);
    BUILTIN.forEach((d, k) => {
      const { min_spacing, widest: w, lowest_centre, ...want } = data.builtin[k];
      assert.deepEqual(deviceJ(d), want);
      assert.equal(minSpacing(d), min_spacing);
      assert.equal(widest(d.spectrum), w);
      assert.equal(lowestCentre(d), lowest_centre);
    });
  });
  it("regions", () => {
    assert.deepEqual(REGIONS.map(regionJ), data.regions);
  });
});

describe("spans.json", () => {
  const v = load("spans.json");
  it("centred, width, centre", () => {
    for (const [c, w, lo, hi, width, centre] of v.centred) {
      const s = centred(c, w);
      assert.deepEqual([s.lo, s.hi, spanWidth(s), spanCentre(s)], [lo, hi, width, centre]);
    }
  });
  it("gap, contains", () => {
    for (const [a, b, g, cont, contPt] of v.gap) {
      const sa = spanOf(a);
      const sb = spanOf(b);
      assert.deepEqual([gap(sa, sb), contains(sa, sb), containsPoint(sa, sb.lo)], [g, cont, contPt]);
    }
  });
  it("region spans", () => {
    for (const [name, sp] of v.region_span) {
      const r = regionByName(name)!;
      const s = regionSpan(r);
      assert.deepEqual(s === null ? null : spanJ(s), sp);
    }
  });
  for (const sv of v.segments as Json[]) {
    it(`segment ${sv.region}/${sv.segment}`, () => {
      const seg = regionByName(sv.region)!.segments[sv.segment]!;
      assert.equal(channelised(seg), sv.channelised);
      assert.equal(lastChannel(seg), sv.last_channel);
      assert.equal(allows(seg, "wmas"), sv.allows_wmas);
      assert.equal(allows(seg, "wireless_mic"), sv.allows_mic);
      for (const [f, ch] of sv.channel_of) assert.equal(channelOf(seg, f), ch, `channel_of ${f}`);
      for (const [ch, sp] of sv.channel_span) {
        const s = channelSpan(seg, ch);
        assert.deepEqual(s === null ? null : spanJ(s), sp, `channel_span ${ch}`);
      }
    });
  }
});

describe("place.json", () => {
  const v = load("place.json");
  const devs = devicesOf(v);
  for (const c of v.cases as Json[]) {
    const env = envOfJ(c.env);
    const tag = `${c.device} in ${c.env.region} excl [${c.env.excluded_tv}] forbidden ${c.env.forbidden.length}`;
    it(tag, () => {
      const d = dev(devs, c.device);
      for (const want of c.results as Json[]) {
        const centre = want[0];
        assert.deepEqual(placeJ(centre, place(d, env, centre)), want);
      }
    });
  }
});
