// SPDX-License-Identifier: AGPL-3.0-or-later
// Our own hardware's spurs against the vectors (spurs.json; data.json for the built-ins).

import assert from "node:assert/strict";
import { describe, it } from "node:test";

import {
  PLATFORMS,
  SETS,
  flagged,
  harmonic,
  harmonicsIn,
  parseLines,
  place,
  platformByName,
  regionByName,
  setByName,
  spurMargin,
  spurs,
} from "../src/index.js";
import {
  type Json,
  dev,
  devicesOf,
  load,
  placeJ,
  platformJ,
  platformOf,
  spanJ,
  spanOf,
  spurJ,
  spurOf,
} from "./vectors.js";

describe("data.json: hardware", () => {
  const data = load("data.json");
  it("platforms", () => {
    assert.deepEqual(PLATFORMS.map(platformJ), data.platforms);
  });
  it("sets", () => {
    assert.deepEqual(
      SETS.map((s) => ({
        name: s.name,
        summary: s.summary,
        platforms: s.platforms.map((p) => p.name),
        profiles: [...s.profiles],
      })),
      data.sets,
    );
    for (const s of SETS) assert.equal(setByName(s.name), s);
    for (const p of PLATFORMS) assert.equal(platformByName(p.name), p);
  });
});

describe("spurs.json", () => {
  const v = load("spurs.json");
  const devs = devicesOf(v);
  const test = platformOf(v.test_platform);
  const plat = (name: string) => (name === test.name ? test : platformByName(name)!);

  it("harmonics", () => {
    for (const h of v.harmonics as Json[]) {
      const c = plat(h.platform).clocks.find((c) => c.name === h.clock[0])!;
      for (const [n, lo, hi] of h.harmonic as number[][]) {
        assert.deepEqual(spanJ(harmonic(c, n!)), [lo, hi], `${c.name} x${n}`);
      }
      for (const [w, a, b] of h.harmonics_in as Json[]) {
        const r = harmonicsIn(c, spanOf(w));
        assert.deepEqual(r, a === null ? null : [a, b], `${c.name} ${w}`);
      }
    }
  });

  (v.lists as Json[]).forEach((l, k) => {
    it(`list ${k}: ${l.platforms.join(",")} cap ${l.cap}`, () => {
      const got = spurs(
        (l.platforms as string[]).map(plat),
        spanOf(l.window),
        l.cap,
      );
      assert.deepEqual(got.map(spurJ), l.spurs);
    });
  });

  (v.rule as Json[]).forEach((r, k) => {
    it(`rule ${k}: ${r.device} with ${r.spurs.length} lines`, () => {
      const d = dev(devs, r.device);
      const list = (r.spurs as Json[]).map(spurOf);
      const env = { region: regionByName(r.region)!, excludedTv: [], forbidden: [], spurs: list };
      for (const [p, m, f] of r.results as Json[]) {
        const c = p[0];
        assert.deepEqual(placeJ(c, place(d, env, c)), p, `${c}`);
        if (m !== null) {
          assert.deepEqual(
            list.map((s) => spurMargin(d, c, s)),
            m,
            `${c}`,
          );
        }
        assert.deepEqual(flagged(d, list, c), f, `${c}`);
      }
    });
  });

  it("measured-line files", () => {
    for (const [text, want] of v.parse as Json[]) {
      assert.deepEqual(parseLines(text), want, JSON.stringify(text));
    }
  });
});
