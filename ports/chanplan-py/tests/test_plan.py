# SPDX-License-Identifier: AGPL-3.0-or-later
"""Group tables, the firmware pair table and the table lookups against the vectors
(plan.json, tables.json).

    python3 -m unittest discover -s tests      # from ports/chanplan-py
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import chanplan as cp  # noqa: E402
from test_vectors import add_cases, devices_of, load, problem_of, span_j, span_of, term_j  # noqa: E402


def settings_of(s: dict) -> cp.Settings:
    return cp.Settings(
        s["step"],
        s["budget"],
        s["max_groups"],
        s["min_channels"],
        s["separation_pct"],
        s["compact_channels"],
        s["compact_step"],
        s["compact_min"],
        s["max_n_table"],
        span_of(s["limit"]),
    )


class Plan(unittest.TestCase):
    v = load("plan.json")
    devs = devices_of(v)


def _plan(self: unittest.TestCase, c: dict) -> None:
    p = problem_of(Plan.devs, c["problem"])
    plan = cp.plan_profile(
        p.dev,
        p.env.region,
        p.env.excluded_tv,
        p.env.forbidden,
        p.fixed,
        p.opts,
        settings_of(c["settings"]),
        p.env.spurs,
    )
    groups = [
        {
            "name": g.name,
            "kind": g.kind,
            "window": span_j(g.window),
            "channels": g.channels,
            "placement": [list(x) for x in g.placement],
            "tv_channels": g.tv_channels(),
            "worst": term_j(g.worst),
            "worst_imd": term_j(g.worst_imd),
            "exhaustive": g.exhaustive,
            "checks": g.checks,
        }
        for g in plan.groups
    ]
    self.assertEqual(len(groups), len(c["groups"]), "group count")
    for got, want in zip(groups, c["groups"]):
        self.assertEqual(got, want, f"group {want['name']}")
    self.assertEqual(
        [
            {"n": r.n, "channels": r.channels, "margin": r.margin, "exhaustive": r.exhaustive}
            for r in plan.per_n
        ],
        c["per_n"],
    )
    self.assertEqual(plan.candidates_band, c["candidates_band"])
    fw = cp.plan_firmware_table(plan)
    self.assertEqual(
        {"channels": fw.channels, "incompatible": [list(x) for x in fw.incompatible]},
        c["firmware"],
    )
    self.assertEqual([cp.flagged(p.dev, p.env.spurs, ch) for ch in fw.channels], c["flagged"])


add_cases(Plan, "plan", Plan.v["cases"], _plan)


def table_of(t: dict) -> cp.ProfileTable:
    return cp.ProfileTable(
        region=t["region"],
        profile=t["profile"],
        radio_profile=t["radio_profile"],
        occupied_khz=t["occupied_khz"],
        provisional=t["provisional"],
        channels_khz=tuple(t["channels_khz"]),
        groups=tuple(
            cp.TableGroup(g["name"], g["kind"], tuple(g["tv_channels"]), tuple(g["channels_khz"]))
            for g in t["groups"]
        ),
        incompatible=tuple(cp.Conflict(a, b, m) for a, b, m in t["incompatible"]),
    )


def advice_j(a: cp.PairAdvice) -> list:
    return [a.kind] if a.margin_khz is None else [a.kind, a.margin_khz]


class Tables(unittest.TestCase):
    v = load("tables.json")
    tables = [table_of(t) for t in v["tables"]]

    def test_sets(self) -> None:
        names = [h["name"] for h in self.v["sets"]]
        seen: list[str] = []
        for t in self.v["tables"]:
            if t["hw_set"] not in seen:
                seen.append(t["hw_set"])
        self.assertEqual(names, seen)

    def test_floor(self) -> None:
        self.assertEqual(cp.FLOOR_KHZ, self.v["FLOOR_KHZ"])
        for c, occ, edge, above in self.v["floor"]:
            self.assertEqual(
                [cp.low_edge_khz(c, occ), cp.above_floor(c, occ)], [edge, above], f"{c} {occ}"
            )


def _table(self: unittest.TestCase, k: int) -> None:
    tj: Any = Tables.v["tables"][k]
    t = Tables.tables[k]
    # A build carries one set's tables: a stored pick resolves within its set.
    in_set = [i for i, x in enumerate(Tables.v["tables"]) if x["hw_set"] == tj["hw_set"]]
    set_tables = [Tables.tables[i] for i in in_set]
    k_in_set = in_set.index(k)
    for a, b, want in tj["pairs"]:
        self.assertEqual(advice_j(t.pair(a, b)), want, f"pair {a} {b}")
    for f, group, number, text in tj["labels"]:
        lab = cp.label_of(t, f)
        got = [f, None, None, None] if lab is None else [f, lab.group, lab.number, str(lab)]
        self.assertEqual(got, [f, group, number, text])
    for f, idx in tj["channel_index"]:
        self.assertEqual(t.channel_index(f), idx, f"index {f}")
    for gi, g in enumerate(tj["groups"]):
        self.assertEqual(cp.key_hash(t.region, t.profile, g["name"]), g["key"], g["name"])
        w = cp.selection_words(t, g["name"], 0)
        self.assertEqual(w, (g["key"], g["channels_khz"][0]))
        self.assertEqual(cp.selection_from_words(set_tables, w), (k_in_set, gi, 0))
        self.assertIsNone(
            cp.selection_from_words(set_tables, (g["key"], g["channels_khz"][0] + 1))
        )
    # The committed firmware table is what the engine says about every pair of its channels.
    dev = cp.builtin_by_name(t.profile)
    region = cp.region_by_name(t.region)
    assert dev is not None and region is not None
    self.assertEqual(dev.spectrum.occupied, t.occupied_khz * cp.KHZ)
    fw = cp.firmware_table(
        cp.Problem(dev, cp.Env(region)),
        [[c * cp.KHZ for c in g.channels_khz] for g in t.groups],
    )
    self.assertEqual([c // cp.KHZ for c in fw.channels], list(t.channels_khz))
    self.assertEqual(
        [[a, b, int(m / cp.KHZ)] for a, b, m in fw.incompatible], tj["incompatible"]
    )


add_cases(Tables, "table", list(range(len(Tables.v["tables"]))), _table)


if __name__ == "__main__":
    unittest.main()
