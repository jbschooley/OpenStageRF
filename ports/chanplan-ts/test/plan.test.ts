// SPDX-License-Identifier: AGPL-3.0-or-later
// Group tables, the firmware pair table and the table lookups against the vectors
// (plan.json, tables.json).

import assert from "node:assert/strict";
import { describe, it } from "node:test";

import {
  type PairAdvice,
  type ProfileTable,
  type Settings,
  type TableGroupKind,
  FLOOR_KHZ,
  KHZ,
  aboveFloor,
  builtinByName,
  channelIndex,
  envOf,
  flagged,
  firmwareTable,
  groupTvChannels,
  keyHash,
  labelOf,
  labelText,
  lowEdgeKhz,
  pairAdvice,
  planProfile,
  regionByName,
  selectionFromWords,
  selectionWords,
} from "../src/index.js";
import { type Json, devicesOf, load, problemOf, spanJ, spanOf, termJ } from "./vectors.js";

function settingsOf(s: Json): Settings {
  return {
    step: s.step,
    budget: s.budget,
    maxGroups: s.max_groups,
    minChannels: s.min_channels,
    separationPct: s.separation_pct,
    compactChannels: s.compact_channels,
    compactStep: s.compact_step,
    compactMin: s.compact_min,
    maxNTable: s.max_n_table,
    limit: spanOf(s.limit),
  };
}

describe("plan.json", () => {
  const v = load("plan.json");
  const devs = devicesOf(v);
  (v.cases as Json[]).forEach((c, k) => {
    const pj = c.problem;
    it(`plan ${k}: ${pj.device} in ${pj.env.region}, ${pj.basis}, ${pj.fixed.length} fixed`, () => {
      const p = problemOf(devs, pj);
      const plan = planProfile(
        p.dev,
        p.env.region,
        p.env.excludedTv,
        p.env.forbidden,
        p.fixed,
        p.opts,
        settingsOf(c.settings),
        p.env.spurs,
      );
      const groups = plan.groups.map((g) => ({
        name: g.name,
        kind: g.kind,
        window: spanJ(g.window),
        channels: g.channels,
        placement: g.placement,
        tv_channels: groupTvChannels(g),
        worst: termJ(g.worst),
        worst_imd: termJ(g.worstImd),
        exhaustive: g.exhaustive,
        checks: g.checks,
      }));
      assert.equal(groups.length, c.groups.length, "group count");
      groups.forEach((g, i) => assert.deepEqual(g, c.groups[i], `group ${c.groups[i].name}`));
      assert.deepEqual(
        plan.perN.map((r) => ({
          n: r.n,
          channels: r.channels,
          margin: r.margin,
          exhaustive: r.exhaustive,
        })),
        c.per_n,
      );
      assert.equal(plan.candidatesBand, c.candidates_band);
      const fw = firmwareTable(plan);
      assert.deepEqual({ channels: fw.channels, incompatible: fw.incompatible }, c.firmware);
      assert.deepEqual(
        fw.channels.map((ch) => flagged(p.dev, p.env.spurs, ch)),
        c.flagged,
      );
    });
  });
});

function tableOf(t: Json): ProfileTable {
  return {
    region: t.region,
    profile: t.profile,
    radioProfile: t.radio_profile,
    occupiedKhz: t.occupied_khz,
    provisional: t.provisional,
    channelsKhz: t.channels_khz,
    groups: (t.groups as Json[]).map((g) => ({
      name: g.name,
      kind: g.kind as TableGroupKind,
      tvChannels: g.tv_channels,
      channelsKhz: g.channels_khz,
    })),
    incompatible: (t.incompatible as [number, number, number][]).map(([a, b, m]) => ({
      a,
      b,
      marginKhz: m,
    })),
  };
}

function adviceJ(a: PairAdvice): Json {
  return a.kind === "Incompatible" ? [a.kind, a.marginKhz] : [a.kind];
}

describe("tables.json", () => {
  const v = load("tables.json");
  const tables = (v.tables as Json[]).map(tableOf);

  it("floor", () => {
    assert.equal(FLOOR_KHZ, v.FLOOR_KHZ);
    for (const [c, occ, edge, above] of v.floor as [number, number, number, boolean][]) {
      assert.deepEqual([lowEdgeKhz(c, occ), aboveFloor(c, occ)], [edge, above], `${c} ${occ}`);
    }
  });

  it("sets", () => {
    const names = (v.sets as Json[]).map((h) => h.name);
    assert.deepEqual(names, [...new Set((v.tables as Json[]).map((t) => t.hw_set))]);
  });

  (v.tables as Json[]).forEach((tj, k) => {
    const t = tables[k]!;
    // A build carries one set's tables: a stored pick resolves within its set.
    const inSet = (v.tables as Json[])
      .map((x, i) => [x, i] as [Json, number])
      .filter(([x]) => x.hw_set === tj.hw_set);
    const setTables = inSet.map(([, i]) => tables[i]!);
    const kInSet = inSet.findIndex(([, i]) => i === k);
    it(`${tj.hw_set}/${tj.region}/${tj.profile}: pair advice`, () => {
      for (const [a, b, want] of tj.pairs as [number, number, Json][]) {
        assert.deepEqual(adviceJ(pairAdvice(t, a, b)), want, `${a} ${b}`);
      }
    });
    it(`${tj.hw_set}/${tj.region}/${tj.profile}: labels and indices`, () => {
      for (const [f, group, number, text] of tj.labels as Json[]) {
        const l = labelOf(t, f);
        assert.deepEqual(
          l === null ? [f, null, null, null] : [f, l.group, l.number, labelText(l)],
          [f, group, number, text],
        );
      }
      for (const [f, idx] of tj.channel_index as [number, number | null][]) {
        assert.equal(channelIndex(t, f), idx, `${f}`);
      }
    });
    it(`${tj.hw_set}/${tj.region}/${tj.profile}: stored-pick words`, () => {
      (tj.groups as Json[]).forEach((g, gi) => {
        assert.equal(keyHash(t.region, t.profile, g.name), g.key, g.name);
        const w = selectionWords(t, g.name, 0);
        assert.deepEqual(w, [g.key, g.channels_khz[0]]);
        assert.deepEqual(selectionFromWords(setTables, w!), [kInSet, gi, 0]);
        assert.equal(selectionFromWords(setTables, [g.key, g.channels_khz[0] + 1]), null);
      });
    });
    // The committed firmware table is what the engine says about every pair of its channels.
    it(`${tj.hw_set}/${tj.region}/${tj.profile}: incompatible pairs from the engine`, () => {
      const dev = builtinByName(t.profile);
      const region = regionByName(t.region);
      assert.ok(dev !== undefined && region !== undefined);
      assert.equal(dev.spectrum.occupied, t.occupiedKhz * KHZ);
      const fw = firmwareTable({
        problem: { dev, env: envOf(region), fixed: [], opts: { basis: "occupied" } },
        groups: t.groups.map((g) => ({ channels: g.channelsKhz.map((c) => c * KHZ) })),
      });
      assert.deepEqual(
        fw.channels.map((c) => c / KHZ),
        t.channelsKhz,
      );
      assert.deepEqual(
        fw.incompatible.map(([a, b, m]) => [a, b, Math.trunc(m / KHZ)]),
        tj.incompatible,
      );
    });
  });
});
