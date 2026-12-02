# SPDX-License-Identifier: AGPL-3.0-or-later
"""The port against the shared vectors (core/chanplan/vectors/*.json, written by
``cargo chanplan vectors``).  Every case is its own test, so a failure names the case.

    python3 -m unittest discover -s tests      # from ports/chanplan-py
    python3 -m pytest tests                    # the same tests under pytest
"""

from __future__ import annotations

import json
import os
import sys
import unittest
from pathlib import Path
from typing import Any, Callable, Optional

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import chanplan as cp  # noqa: E402


def vectors_dir() -> Path:
    env = os.environ.get("CHANPLAN_VECTORS")
    if env:
        return Path(env).resolve()
    d = Path(__file__).resolve().parent
    for p in [d, *d.parents]:
        c = p / "core" / "chanplan" / "vectors"
        if (c / "data.json").exists():
            return c
    raise RuntimeError("core/chanplan/vectors not found; set CHANPLAN_VECTORS")


def load(name: str) -> Any:
    with open(vectors_dir() / name, encoding="utf-8") as f:
        return json.load(f)


# ---- conversions ------------------------------------------------------------------------------


def span_of(a: list[int]) -> cp.Span:
    return cp.Span(a[0], a[1])


def span_j(s: Optional[cp.Span]) -> Optional[list[int]]:
    return None if s is None else [s.lo, s.hi]


def guards_of(g: dict) -> cp.Guards:
    return cp.Guards(**g)


def guards_j(g: cp.Guards) -> dict:
    return {
        "tx_tx": g.tx_tx,
        "im3_2tx": g.im3_2tx,
        "im3_3tx": g.im3_3tx,
        "im5_2tx": g.im5_2tx,
        "im5_3tx": g.im5_3tx,
        "im7_2tx": g.im7_2tx,
        "forbidden": g.forbidden,
    }


def device_of(d: dict) -> cp.Device:
    return cp.Device(
        name=d["name"],
        radio_profile=d["radio_profile"],
        summary=d["summary"],
        cls=d["class"],
        spectrum=cp.Spectrum(d["occupied"], d["skirt"], d["mask40"]),
        tuning=tuple(span_of(t) for t in d["tuning"]),
        min_edge=d["min_edge"],
        edge_margin=d["edge_margin"],
        raster=d["raster"],
        guards=guards_of(d["guards"]),
        provisional=d["provisional"],
        source=d["source"],
    )


def device_j(d: cp.Device) -> dict:
    return {
        "name": d.name,
        "radio_profile": d.radio_profile,
        "summary": d.summary,
        "class": d.cls,
        "occupied": d.spectrum.occupied,
        "skirt": d.spectrum.skirt,
        "mask40": d.spectrum.mask40,
        "tuning": [span_j(t) for t in d.tuning],
        "min_edge": d.min_edge,
        "edge_margin": d.edge_margin,
        "raster": d.raster,
        "guards": guards_j(d.guards),
        "provisional": d.provisional,
        "source": d.source,
        "min_spacing": d.min_spacing(),
        "widest": d.spectrum.widest(),
        "lowest_centre": d.lowest_centre(),
    }


def segment_j(s: cp.Segment) -> dict:
    return {
        "lo": s.span.lo,
        "hi": s.span.hi,
        "label": s.label,
        "channel_width": s.channel_width,
        "first_channel": s.first_channel,
        "wmas": None
        if s.wmas is None
        else {
            "max_bw": s.wmas.max_bw,
            "single_channel": s.wmas.single_channel,
            "power_le_1mhz_mw": s.wmas.power_le_1mhz_mw,
            "power_gt_1mhz_mw": s.wmas.power_gt_1mhz_mw,
        },
        "mic": None
        if s.mic is None
        else {
            "max_bw": s.mic.max_bw,
            "offset_step": s.mic.offset_step,
            "power_mw": s.mic.power_mw,
        },
        "power_ref": s.power_ref,
        "cite": s.cite,
    }


def region_j(r: cp.Region) -> dict:
    return {"name": r.name, "summary": r.summary, "segments": [segment_j(s) for s in r.segments]}


def devices_of(file: dict) -> dict[str, cp.Device]:
    return {k: device_of(v) for k, v in file["devices"].items()}


def carriers_of(devs: dict[str, cp.Device], v: list) -> list[cp.Carrier]:
    return [cp.Carrier(c, devs[n]) for c, n in v]


def env_of(e: dict) -> cp.Env:
    region = cp.region_by_name(e["region"])
    assert region is not None, e["region"]
    return cp.Env(
        region,
        tuple(e["excluded_tv"]),
        tuple(span_of(f) for f in e["forbidden"]),
        tuple(spur_of(x) for x in e["spurs"]),
    )


def spur_of(a: list) -> cp.Spur:
    """A spur from ``[lo, hi, policy, basis, platform, source, n]``."""
    return cp.Spur(cp.Span(a[0], a[1]), a[2], a[3], a[4], a[5], a[6])


def spur_j(x: cp.Spur) -> list:
    return [x.span.lo, x.span.hi, x.policy, x.basis, x.platform, x.source, x.n]


def platform_j(p: cp.Platform) -> dict:
    return {
        "name": p.name,
        "summary": p.summary,
        "clocks": [[c.name, c.hz, c.tol_ppm, c.policy, c.basis, c.source] for c in p.clocks],
        "lines": [[ln.hz, ln.spread, ln.level_db, ln.policy, ln.source] for ln in p.lines],
    }


def platform_of(p: dict) -> cp.Platform:
    return cp.Platform(
        p["name"],
        p["summary"],
        tuple(cp.Clock(*c) for c in p["clocks"]),
        tuple(cp.Line(*ln) for ln in p["lines"]),
    )


def problem_of(devs: dict[str, cp.Device], p: dict) -> cp.Problem:
    return cp.Problem(
        devs[p["device"]], env_of(p["env"]), carriers_of(devs, p["fixed"]), cp.Options(p["basis"])
    )


def term_j(t: Optional[cp.Term]) -> Optional[list]:
    if t is None:
        return None
    return [
        t.kind,
        list(t.coeffs),
        list(t.sources),
        t.n_sources,
        t.victim,
        t.product.lo,
        t.product.hi,
        t.gap,
        t.guard,
        t.margin,
    ]


def margin_j(m: int) -> Optional[int]:
    return None if m == cp.HZ_MAX else m


def floor_of(f: Optional[int]) -> int:
    return cp.HZ_MIN if f is None else f


def place_j(centre: int, r: Any) -> list:
    if isinstance(r, cp.Placement):
        return [centre, "ok", r.segment, r.channel, r.power_mw, r.power_ref]
    return [centre, r.kind] if r.arg is None else [centre, r.kind, r.arg]


# ---- test generation --------------------------------------------------------------------------


def add_cases(cls: type, prefix: str, cases: list, check: Callable[[unittest.TestCase, Any], None]):
    for k, c in enumerate(cases):

        def test(self: unittest.TestCase, c: Any = c) -> None:
            check(self, c)

        test.__name__ = f"test_{prefix}_{k:03d}"
        setattr(cls, test.__name__, test)


class Data(unittest.TestCase):
    data = load("data.json")

    def test_constants(self) -> None:
        c = self.data["constants"]
        self.assertEqual(
            [cp.KHZ, cp.MHZ, cp.MAX_SET, cp.OSRF_RASTER, cp.OSRF_MIN_EDGE, cp.OSRF_EDGE_MARGIN,
             guards_j(cp.OSRF_GUARDS)],
            [c["KHZ"], c["MHZ"], c["MAX_SET"], c["OSRF_RASTER"], c["OSRF_MIN_EDGE"],
             c["OSRF_EDGE_MARGIN"], c["OSRF_GUARDS"]],
        )

    def test_kinds(self) -> None:
        self.assertEqual([[k, cp.KIND_LABEL[k]] for k in cp.KINDS], self.data["kinds"])

    def test_builtin_devices(self) -> None:
        self.assertEqual([device_j(d) for d in cp.BUILTIN], self.data["builtin"])

    def test_regions(self) -> None:
        self.assertEqual([region_j(r) for r in cp.REGIONS], self.data["regions"])


class Spans(unittest.TestCase):
    v = load("spans.json")

    def test_centred(self) -> None:
        for c, w, lo, hi, width, centre in self.v["centred"]:
            s = cp.Span.centred(c, w)
            self.assertEqual([s.lo, s.hi, s.width(), s.centre()], [lo, hi, width, centre])

    def test_gap(self) -> None:
        for a, b, g, cont, cont_pt in self.v["gap"]:
            sa, sb = span_of(a), span_of(b)
            self.assertEqual(
                [sa.gap(sb), sa.contains(sb), sa.contains_point(sb.lo)], [g, cont, cont_pt]
            )

    def test_region_span(self) -> None:
        for name, sp in self.v["region_span"]:
            r = cp.region_by_name(name)
            assert r is not None
            self.assertEqual(span_j(r.span()), sp)


def _segment(self: unittest.TestCase, sv: dict) -> None:
    region = cp.region_by_name(sv["region"])
    assert region is not None
    seg = region.segments[sv["segment"]]
    self.assertEqual(seg.channelised(), sv["channelised"])
    self.assertEqual(seg.last_channel(), sv["last_channel"])
    self.assertEqual(seg.allows(cp.WMAS), sv["allows_wmas"])
    self.assertEqual(seg.allows(cp.WIRELESS_MIC), sv["allows_mic"])
    for f, ch in sv["channel_of"]:
        self.assertEqual(seg.channel_of(f), ch, f"channel_of {f}")
    for ch, sp in sv["channel_span"]:
        self.assertEqual(span_j(seg.channel_span(ch)), sp, f"channel_span {ch}")


add_cases(Spans, "segment", Spans.v["segments"], _segment)


class Place(unittest.TestCase):
    v = load("place.json")
    devs = devices_of(v)


def _place(self: unittest.TestCase, c: dict) -> None:
    d = Place.devs[c["device"]]
    env = env_of(c["env"])
    for want in c["results"]:
        self.assertEqual(place_j(want[0], cp.place(d, env, want[0])), want)


add_cases(Place, "place", Place.v["cases"], _place)


class Imd(unittest.TestCase):
    v = load("imd.json")
    devs = devices_of(v)


def _walk(self: unittest.TestCase, c: dict) -> None:
    devs = Imd.devs
    view = cp.View(carriers_of(devs, c["chosen"]), carriers_of(devs, c["fixed"]))
    got: list = []

    def visit(t: cp.Term) -> bool:
        got.append(term_j(t))
        return True

    cp.walk(view, c["involve"], cp.Options(c["basis"]), visit)
    self.assertEqual(got, c["terms"])


def _assess(self: unittest.TestCase, c: dict) -> None:
    devs = Imd.devs
    view = cp.View(carriers_of(devs, c["chosen"]), carriers_of(devs, c["fixed"]))
    opts = cp.Options(c["basis"])
    for r in c["results"]:
        inv = r["involve"]
        w = cp.assess(view, inv, opts)
        self.assertEqual(term_j(w.any), r["any"], f"any, involve {inv}")
        self.assertEqual(term_j(w.imd), r["imd"], f"imd, involve {inv}")
        self.assertEqual(margin_j(w.margin()), r["margin"])
        floors = [margin_j(cp.margin_floor(view, inv, opts, floor_of(f))) for f in Imd.v["floors"]]
        self.assertEqual(floors, r["floors"], f"floors, involve {inv}")


add_cases(Imd, "walk", Imd.v["walk"], _walk)
add_cases(Imd, "assess", Imd.v["assess"], _assess)


class Sets(unittest.TestCase):
    v = load("sets.json")
    devs = devices_of(v)


def _sets(self: unittest.TestCase, c: dict) -> None:
    p = problem_of(Sets.devs, c["problem"])
    for centres, margin, ok, any_, imd in c["sets"]:
        w = cp.assess_set(p, centres)
        self.assertEqual(
            [margin_j(w.margin()), w.margin() >= 0, term_j(w.any), term_j(w.imd)],
            [margin, ok, any_, imd],
            f"set {centres}",
        )


add_cases(Sets, "sets", Sets.v["cases"], _sets)


class Search(unittest.TestCase):
    v = load("search.json")
    devs = devices_of(v)

    def test_spacing_bound(self) -> None:
        for cands, spacing, ub in self.v["spacing_bound"]:
            self.assertEqual(cp.spacing_bound(cands, spacing), ub)


def _candidates(self: unittest.TestCase, c: dict) -> None:
    p = problem_of(Search.devs, c["problem"])
    self.assertEqual(cp.candidates(p, span_of(c["window"]), c["step"], c["cap"]), c["out"])


def _best_set(self: unittest.TestCase, c: dict) -> None:
    p = problem_of(Search.devs, c["problem"])
    self.assertEqual(cp.candidates(p, span_of(c["window"]), c["step"], 20_000), c["candidates"])
    f = cp.best_set(
        p, c["candidates"], cp.Limits(c["max_n"], c["budget"]), ub_len=c["ub_len"], slab=c["slab"]
    )
    got = {
        "n": f.n,
        "centres": f.centres,
        "margin": margin_j(f.margin),
        "exhaustive": f.exhaustive,
        "checks": f.checks,
    }
    self.assertEqual(got, c["found"])
    w = cp.assess_set(p, f.centres)
    self.assertEqual(term_j(w.any), c["assess_any"])
    self.assertEqual(term_j(w.imd), c["assess_imd"])


def _tv_windows(self: unittest.TestCase, c: dict) -> None:
    p = problem_of(Search.devs, c["problem"])
    ws = cp.tv_windows(p, c["per_group"], c["probe"], c["cap"])
    self.assertEqual(
        [[w.span.lo, w.span.hi, w.first_channel, w.last_channel] for w in ws], c["out"]
    )


add_cases(Search, "candidates", Search.v["candidates"], _candidates)
add_cases(Search, "best_set", Search.v["best_set"], _best_set)
add_cases(Search, "tv_windows", Search.v["tv_windows"], _tv_windows)


if __name__ == "__main__":
    unittest.main()
