# SPDX-License-Identifier: AGPL-3.0-or-later
"""Our own hardware's spurs against the vectors (spurs.json; data.json for the built-ins)."""

from __future__ import annotations

import unittest
from typing import Any

import chanplan as cp
from test_vectors import (
    add_cases,
    devices_of,
    load,
    place_j,
    platform_j,
    platform_of,
    span_j,
    span_of,
    spur_j,
    spur_of,
)


class Hardware(unittest.TestCase):
    data = load("data.json")

    def test_platforms(self) -> None:
        self.assertEqual([platform_j(p) for p in cp.PLATFORMS], self.data["platforms"])
        for p in cp.PLATFORMS:
            self.assertIs(cp.platform_by_name(p.name), p)

    def test_sets(self) -> None:
        self.assertEqual(
            [
                {
                    "name": s.name,
                    "summary": s.summary,
                    "platforms": [p.name for p in s.platforms],
                    "profiles": list(s.profiles),
                }
                for s in cp.SETS
            ],
            self.data["sets"],
        )
        for s in cp.SETS:
            self.assertIs(cp.set_by_name(s.name), s)


class Spurs(unittest.TestCase):
    v = load("spurs.json")
    devs = devices_of(v)
    test_platform = platform_of(v["test_platform"])

    def test_parse(self) -> None:
        for text, want in self.v["parse"]:
            got = cp.parse_lines(text)
            self.assertEqual(None if got is None else [list(r) for r in got], want, repr(text))


def plat(name: str) -> cp.Platform:
    if name == Spurs.test_platform.name:
        return Spurs.test_platform
    p = cp.platform_by_name(name)
    assert p is not None
    return p


def _harmonics(self: unittest.TestCase, h: dict) -> None:
    c = next(c for c in plat(h["platform"]).clocks if c.name == h["clock"][0])
    for n, lo, hi in h["harmonic"]:
        self.assertEqual(span_j(c.harmonic(n)), [lo, hi], f"{c.name} x{n}")
    for row in h["harmonics_in"]:
        r = c.harmonics_in(span_of(row[0]))
        self.assertEqual(None if r is None else list(r), None if row[1] is None else row[1:])


def _list(self: unittest.TestCase, case: dict) -> None:
    got = cp.spurs([plat(n) for n in case["platforms"]], span_of(case["window"]), case["cap"])
    self.assertEqual([spur_j(x) for x in got], case["spurs"])


def _rule(self: unittest.TestCase, r: Any) -> None:
    d = Spurs.devs[r["device"]]
    lines = tuple(spur_of(x) for x in r["spurs"])
    region = cp.region_by_name(r["region"])
    assert region is not None
    env = cp.Env(region, (), (), lines)
    for p, m, f in r["results"]:
        c = p[0]
        self.assertEqual(place_j(c, cp.place(d, env, c)), p, f"{c}")
        if m is not None:
            self.assertEqual([cp.spur_margin(d, c, x) for x in lines], m, f"{c}")
        self.assertEqual(cp.flagged(d, lines, c), f, f"{c}")


add_cases(Spurs, "harmonics", Spurs.v["harmonics"], _harmonics)
add_cases(Spurs, "list", Spurs.v["lists"], _list)
add_cases(Spurs, "rule", Spurs.v["rule"], _rule)


if __name__ == "__main__":
    unittest.main()
