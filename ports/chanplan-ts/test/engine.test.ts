// SPDX-License-Identifier: AGPL-3.0-or-later
// Intermodulation terms, set verdicts and the search against the vectors.

import assert from "node:assert/strict";
import { describe, it } from "node:test";

import {
  type Term,
  type WidthBasis,
  assess,
  assessSet,
  bestSet,
  candidates,
  marginFloor,
  spacingBound,
  tvWindows,
  view,
  walk,
  worstMargin,
} from "../src/index.js";
import {
  type Json,
  carriersOf,
  devicesOf,
  floorOf,
  load,
  marginJ,
  problemOf,
  spanOf,
  termJ,
} from "./vectors.js";

describe("imd.json", () => {
  const v = load("imd.json");
  const devs = devicesOf(v);
  const floors: (number | null)[] = v.floors;
  (v.walk as Json[]).forEach((c, k) => {
    it(`walk ${k}: ${c.chosen.length}+${c.fixed.length} carriers, involve ${c.involve}, ${c.basis}`, () => {
      const vw = view(carriersOf(devs, c.chosen), carriersOf(devs, c.fixed));
      const got: Json[] = [];
      walk(vw, c.involve, { basis: c.basis as WidthBasis }, (t: Term) => {
        got.push(termJ(t));
        return true;
      });
      assert.deepEqual(got, c.terms);
    });
  });
  (v.assess as Json[]).forEach((c, k) => {
    it(`assess ${k}: ${c.chosen.length}+${c.fixed.length} carriers, ${c.basis}`, () => {
      const vw = view(carriersOf(devs, c.chosen), carriersOf(devs, c.fixed));
      const opts = { basis: c.basis as WidthBasis };
      for (const r of c.results as Json[]) {
        const w = assess(vw, r.involve, opts);
        assert.deepEqual(termJ(w.any), r.any, `any, involve ${r.involve}`);
        assert.deepEqual(termJ(w.imd), r.imd, `imd, involve ${r.involve}`);
        assert.equal(marginJ(worstMargin(w)), r.margin);
        const fl = floors.map((f) => marginJ(marginFloor(vw, r.involve, opts, floorOf(f))));
        assert.deepEqual(fl, r.floors, `floors, involve ${r.involve}`);
      }
    });
  });
});

describe("sets.json", () => {
  const v = load("sets.json");
  const devs = devicesOf(v);
  (v.cases as Json[]).forEach((c, k) => {
    it(`sets ${k}: ${c.problem.device} ${c.problem.basis}, ${c.problem.fixed.length} fixed`, () => {
      const p = problemOf(devs, c.problem);
      for (const [centres, margin, ok, any, imd] of c.sets as Json[]) {
        const w = assessSet(p, centres);
        assert.deepEqual(
          [marginJ(worstMargin(w)), worstMargin(w) >= 0, termJ(w.any), termJ(w.imd)],
          [margin, ok, any, imd],
          `set ${centres}`,
        );
      }
    });
  });
});

describe("search.json", () => {
  const v = load("search.json");
  const devs = devicesOf(v);
  it("spacing bound", () => {
    for (const [cands, spacing, ub] of v.spacing_bound as Json[]) {
      assert.deepEqual(spacingBound(cands, spacing), ub);
    }
  });
  (v.candidates as Json[]).forEach((c, k) => {
    it(`candidates ${k}: ${c.problem.device} [${c.window}] step ${c.step} cap ${c.cap}`, () => {
      const p = problemOf(devs, c.problem);
      assert.deepEqual(candidates(p, spanOf(c.window), c.step, c.cap), c.out);
    });
  });
  (v.best_set as Json[]).forEach((c, k) => {
    it(`best_set ${k}: ${c.problem.device} [${c.window}] max ${c.max_n} budget ${c.budget}`, () => {
      const p = problemOf(devs, c.problem);
      assert.deepEqual(candidates(p, spanOf(c.window), c.step, 20_000), c.candidates);
      const f = bestSet(p, c.candidates, { maxN: c.max_n, budget: c.budget }, { ub: c.ub_len, slab: c.slab });
      assert.deepEqual(
        {
          n: f.centres.length,
          centres: f.centres,
          margin: marginJ(f.margin),
          exhaustive: f.exhaustive,
          checks: f.checks,
        },
        c.found,
      );
      const w = assessSet(p, f.centres);
      assert.deepEqual(termJ(w.any), c.assess_any);
      assert.deepEqual(termJ(w.imd), c.assess_imd);
    });
  });
  (v.tv_windows as Json[]).forEach((c, k) => {
    it(`tv_windows ${k}: ${c.problem.device} ${c.problem.env.region} per ${c.per_group}`, () => {
      const p = problemOf(devs, c.problem);
      const ws = tvWindows(p, c.per_group, c.probe, c.cap);
      assert.deepEqual(
        ws.map((w) => [w.span.lo, w.span.hi, w.firstChannel, w.lastChannel]),
        c.out,
      );
    });
  });
});
