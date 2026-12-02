#!/usr/bin/env python3
"""Fan-out acceptance check (C14, docs/control/VISIONCB_HTTP_API.md §8) against the mock's
--rack-sim mode: a simulated M7 owns what is applied, /mock/panel stands for the front
panel.  Every change, from the panel, REST or a WebSocket client, must reach every client
(the sender included) and the panel, and only once applied.  Standard library only; host
only (localhost sockets, no hardware).

    cargo build --release --target aarch64-apple-darwin -p osrf-control-mock
    python3 tools/control_mock/check_fanout.py [--bin target/aarch64-apple-darwin/release/control-mock]
"""
import json
import os
import socket
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import check  # noqa: E402  the HTTP / WebSocket helpers; its ports are picked at import

from check import WS, http, jhttp, ok  # noqa: E402

PATH_GAIN0 = "/mixes/0/master/gain_db"


def panel():
    return jhttp("GET", "/mock/panel")[1]


def panel_cmd(body):
    code, r = jhttp("POST", "/mock/panel", body)
    return code == 200 and r["ok"]


def changes_until(ws, path, timeout=3.0):
    """Reads `changed` messages until one carries `path`; returns (message, value)."""
    end = time.time() + timeout
    while time.time() < end:
        m = ws.recv_json("changed", timeout=end - time.time())
        if path in m["changes"]:
            return m, m["changes"][path]
    raise TimeoutError(path)


def quiet(ws, seconds=0.6):
    """True when no `changed` arrives for a while."""
    ws.s.settimeout(seconds)
    try:
        while True:
            op, p = ws.recv()
            if op == 1 and json.loads(p).get("op") == "changed":
                return False
    except (socket.timeout, TimeoutError):
        return True
    finally:
        ws.s.settimeout(5)


def run():
    code, st = jhttp("GET", "/api/v1/state")
    ok(code == 200 and st["carriers"][0]["freq_khz"] == 471552, "state is the simulated M7's (471.552 MHz)")
    ok(st["carriers"][0]["mixes"] == [0, 1] and st["carriers"][1]["mixes"] == [None, None],
       "one radio, two stereo mixes; carrier 1 has no radio and no mixes")
    a, b = WS(), WS()
    ok(a.hello["client"] != b.hello["client"], "two WebSocket clients")

    # REST -> everyone
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {PATH_GAIN0: -6}})
    ok(code == 200 and r["ok"] and r["applied"][PATH_GAIN0] == -6.0,
       f"REST PATCH answers once the rack applied it ({code} {r})")
    for name, ws in (("A", a), ("B", b)):
        m, v = changes_until(ws, PATH_GAIN0)
        ok(v == -6.0, f"REST change reaches WebSocket client {name}")
    ok(panel()["positions"][0]["gain_db"] == -6.0, "REST change reaches the panel")

    # WebSocket A -> everyone, A included
    a.send({"op": "set", "path": "/mixes/1/name", "value": "Vox", "id": 5})
    got_changed = got_result = False
    end = time.time() + 3
    while time.time() < end and not (got_changed and got_result):
        m = a.recv_json()
        if m["op"] == "changed" and m["changes"].get("/mixes/1/name") == "Vox":
            got_changed = True
        if m["op"] == "result" and m.get("id") == 5:
            got_result = m["ok"]
    ok(got_changed and got_result, "the sender gets its own changed and its result")
    m, v = changes_until(b, "/mixes/1/name")
    ok(v == "Vox" and m["by"] == a.hello["client"], "the other client gets it, by the sender")
    ok(panel()["positions"][1]["name"] == "Vox", "WebSocket change reaches the panel")

    # panel -> every network client
    ok(panel_cmd({"op": "settings", "position": 1, "left": 0, "right": 1, "gain_db": -12, "mute": True}),
       "panel level and mute applied by the rack")
    for name, ws in (("A", a), ("B", b)):
        m, v = changes_until(ws, "/mixes/1/master/gain_db")
        ok(v == -12.0 and m["changes"].get("/mixes/1/master/mute") is True and m["by"] == 0,
           f"panel change reaches WebSocket client {name}, by 0")
    code, v = jhttp("GET", "/api/v1/state/mixes/1/master/mute")
    ok(code == 200 and v is True, "panel change is in GET")
    ok(panel_cmd({"op": "retune", "khz": 486912}), "panel retune applied")
    for name, ws in (("A", a), ("B", b)):
        m, v = changes_until(ws, "/carriers/0/freq_khz")
        ok(v == 486912, f"panel retune reaches client {name}")

    # refused: nothing is broadcast, only the sender hears
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {"/mixes/0/color": 3}})
    ok(code == 501 and r["error"]["code"] == "unsupported", "a path the rack does not apply: 501 unsupported")
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {"/mixes/0/sends/0/gain_db": -6}})
    ok(code == 501, "a matrix send level: 501 unsupported")
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {"/carriers/0/freq_khz": 500000}})
    ok(code == 409 and r["error"]["code"] == "needs_confirm", "retune without confirm: needs_confirm")
    ok(quiet(a) and quiet(b, 0.1), "refusals broadcast nothing")

    # the panel and a client on the same fader: everyone ends on what the rack applied
    a.send({"op": "set", "path": PATH_GAIN0, "value": -3, "id": 7})
    panel_cmd({"op": "settings", "position": 0, "left": 0, "right": 1, "gain_db": -20, "mute": False})
    time.sleep(2.0)
    final = panel()["positions"][0]["gain_db"]
    code, v = jhttp("GET", "/api/v1/state" + PATH_GAIN0)
    ok(v == final, f"GET agrees with the panel ({v} / {final})")
    last = {}
    for name, ws in (("A", a), ("B", b)):
        ws.s.settimeout(0.3)
        try:
            while True:
                m = ws.recv_json()
                if m["op"] == "changed" and PATH_GAIN0 in m["changes"]:
                    last[name] = m["changes"][PATH_GAIN0]
                if m["op"] == "result" and m.get("id") == 7:
                    last["result"] = m["ok"] or m["error"]["code"]
        except (socket.timeout, TimeoutError):
            pass
        ws.s.settimeout(5)
    ok(last.get("A") == final and last.get("B") == final, f"both clients end on the applied value ({last})")
    ok("result" in last, f"the overtaken request was answered ({last.get('result')})")

    # a dragged fader: 20 sets in a row, one value at the end everywhere
    for k in range(20):
        a.send({"op": "set", "path": PATH_GAIN0, "value": -k, "id": 100 + k})
    results = {}
    end = time.time() + 4
    while time.time() < end and 119 not in results:
        m = a.recv_json()
        if m["op"] == "result" and 100 <= m.get("id", 0) < 120:
            results[m["id"]] = m
    ok(len(results) == 20, f"every set answered ({len(results)} of 20)")
    ok(all(m["ok"] for m in results.values()), "superseded sets answer ok (superseded), none fails")
    ok(sum(1 for m in results.values() if m.get("superseded")) >= 1, "earlier sets were superseded")
    time.sleep(0.5)
    ok(panel()["positions"][0]["gain_db"] == -19.0 and jhttp("GET", "/api/v1/state" + PATH_GAIN0)[1] == -19.0,
       "the last value is on the panel and in GET")


def main():
    proc = subprocess.Popen([check.BIN, "--port", str(check.HTTP), "--osc-port", "0", "--rack-sim"],
                            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    try:
        for _ in range(50):
            try:
                socket.create_connection(("127.0.0.1", check.HTTP), timeout=0.2).close()
                break
            except OSError:
                time.sleep(0.1)
        run()
    finally:
        proc.terminate()
        proc.wait(5)
    print(f"\nall {check.passed} fan-out checks passed")


if __name__ == "__main__":
    main()
