#!/usr/bin/env python3
"""Black-box check of the control mock: starts it on free ports, exercises
REST, WebSocket (two clients), meters, OSC and a module hot-plug, and exits
non-zero on the first failure.  Standard library only.

    cargo build --release --target aarch64-apple-darwin -p osrf-control-mock
    python3 web/control/pack.py            # so the gzip path is checked too
    python3 tools/control_mock/check.py [--bin target/aarch64-apple-darwin/release/control-mock]
"""
import base64
import json
import os
import socket
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.request

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
BIN = os.path.join(ROOT, "target", "aarch64-apple-darwin", "release", "control-mock")
if "--bin" in sys.argv:
    BIN = sys.argv[sys.argv.index("--bin") + 1]

passed = 0


def ok(cond, what):
    global passed
    if not cond:
        print(f"FAIL: {what}")
        sys.exit(1)
    passed += 1
    print(f"ok   {what}")


def free_port(kind=socket.SOCK_STREAM):
    s = socket.socket(socket.AF_INET, kind)
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


HTTP, OSC = free_port(), free_port(socket.SOCK_DGRAM)
BASE = f"http://127.0.0.1:{HTTP}"


def http(method, path, body=None, headers=None):
    data = body if isinstance(body, (bytes, type(None))) else json.dumps(body).encode()
    req = urllib.request.Request(BASE + path, data=data, method=method, headers=headers or {})
    try:
        with urllib.request.urlopen(req, timeout=5) as r:
            return r.status, r.read(), dict(r.headers)
    except urllib.error.HTTPError as e:
        return e.code, e.read(), dict(e.headers)


def jhttp(method, path, body=None):
    code, raw, _ = http(method, path, body)
    return code, json.loads(raw)


class WS:
    """Minimal RFC 6455 client: masked frames out, unmasked in."""

    def __init__(self):
        self.s = socket.create_connection(("127.0.0.1", HTTP), timeout=5)
        key = base64.b64encode(os.urandom(16)).decode()
        self.s.sendall(
            (f"GET /api/v1/ws HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
             f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
        head = b""
        while b"\r\n\r\n" not in head:
            head += self.s.recv(1)
        assert head.startswith(b"HTTP/1.1 101"), head
        self.hello = self.recv_json()

    def _exact(self, n):
        b = b""
        while len(b) < n:
            c = self.s.recv(n - len(b))
            if not c:
                raise EOFError
            b += c
        return b

    def recv(self):
        h = self._exact(2)
        op, n = h[0] & 0x0F, h[1] & 0x7F
        if n == 126:
            n = struct.unpack(">H", self._exact(2))[0]
        elif n == 127:
            n = struct.unpack(">Q", self._exact(8))[0]
        return op, self._exact(n)

    def recv_json(self, want=None, timeout=3.0):
        end = time.time() + timeout
        while time.time() < end:
            op, p = self.recv()
            if op == 1:
                m = json.loads(p)
                if want is None or m.get("op") == want:
                    return m
        raise TimeoutError(want)

    def recv_bin(self, timeout=3.0):
        end = time.time() + timeout
        while time.time() < end:
            op, p = self.recv()
            if op == 2:
                return p
        raise TimeoutError("binary")

    def send(self, obj):
        p = json.dumps(obj).encode()
        mask = os.urandom(4)
        hdr = bytes([0x81])
        hdr += bytes([0x80 | len(p)]) if len(p) < 126 else bytes([0x80 | 126]) + struct.pack(">H", len(p))
        self.s.sendall(hdr + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(p)))

    def call(self, obj):
        self.send(obj)
        while True:
            m = self.recv_json()
            if m.get("op") == "result" and m.get("id") == obj.get("id"):
                return m


def osc_msg(addr, *args):
    def pad(b):
        return b + b"\0" * (4 - len(b) % 4)
    tags, data = ",", b""
    for a in args:
        if isinstance(a, float):
            tags, data = tags + "f", data + struct.pack(">f", a)
        elif isinstance(a, int):
            tags, data = tags + "i", data + struct.pack(">i", a)
        else:
            tags, data = tags + "s", data + pad(a.encode())
    return pad(addr.encode()) + pad(tags.encode()) + data


def osc_parse(b):
    end = b.index(b"\0")
    addr = b[:end].decode()
    i = (end + 4) & ~3
    tend = b.index(b"\0", i)
    tags = b[i + 1:tend].decode()
    i = (tend + 4) & ~3
    args = []
    for t in tags:
        if t == "f":
            args.append(struct.unpack(">f", b[i:i + 4])[0]); i += 4
        elif t == "i":
            args.append(struct.unpack(">i", b[i:i + 4])[0]); i += 4
        elif t == "s":
            e = b.index(b"\0", i); args.append(b[i:e].decode()); i = (e + 4) & ~3
        elif t == "b":
            n = struct.unpack(">i", b[i:i + 4])[0]; args.append(b[i + 4:i + 4 + n]); i += 4 + ((n + 3) & ~3)
    return addr, args


def main():
    ui = os.path.join(ROOT, "target", "control-ui")
    if not os.path.isdir(ui):
        ui = os.path.join(ROOT, "web", "control")
    proc = subprocess.Popen([BIN, "--port", str(HTTP), "--osc-port", str(OSC), "--ui", ui],
                            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    try:
        for _ in range(50):
            try:
                socket.create_connection(("127.0.0.1", HTTP), timeout=0.2).close()
                break
            except OSError:
                time.sleep(0.1)
        run()
    finally:
        proc.terminate()
        proc.wait(5)
    print(f"\nall {passed} checks passed")


def run():
    # --- static UI
    code, body, hdr = http("GET", "/")
    ok(code == 200 and b"app.js" in body, "GET / serves the UI")
    code, body, hdr = http("GET", "/app.js", headers={"Accept-Encoding": "gzip"})
    gz = hdr.get("Content-Encoding") == "gzip"
    ok(code == 200, f"GET /app.js ({'gzip' if gz else 'plain'}, {len(body)} bytes on the wire)")
    ok(http("GET", "/../Cargo.toml")[0] == 404, "no path traversal")

    # --- REST reads
    code, info = jhttp("GET", "/api/v1/info")
    ok(code == 200 and info["api"] == 1, "GET /api/v1/info")
    code, st = jhttp("GET", "/api/v1/state")
    ok(code == 200 and st["limits"]["inputs_per_slot"] == 32, "GET /api/v1/state has limits")
    ok([i["id"] for i in st["inputs"]] == [0, 1, 32, 33], "launch inputs: two analog modules, ids by slot base (C5)")
    ok(len(st["carriers"]) == 2 and all(c["layout"] == ["stereo", "stereo"] for c in st["carriers"]),
       "two carriers x two stereo mixes")
    ok(len(st["mixes"]) == 16 and len(st["mixes"][0]["sends"]) == 64, "16 stable mix definitions, sends over the whole id space")
    ok(st["system"]["osc"]["write"] is False, "OSC is read-only by default (C10)")
    code, m0 = jhttp("GET", "/api/v1/state/mixes/0/master")
    ok(code == 200 and set(m0) == {"gain_db", "mute"}, "GET a subtree")
    ok(jhttp("GET", "/api/v1/state/inputs/40/name")[0] == 404, "absent input is 404")
    code, meta = jhttp("GET", "/api/v1/meta")
    paths = {p["path"]: p for p in meta}
    ok(paths["/mixes/{m}/sends/{i}/gain_db"]["fader"] and paths["/carriers/{c}/freq_khz"]["disruptive"],
       f"GET /api/v1/meta ({len(meta)} parameters)")

    # --- REST writes
    rev = st["rev"]
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {"/mixes/0/sends/1/gain_db": -6.04, "/mixes/0/sends/1/pan": -250}})
    ok(code == 200 and r["applied"]["/mixes/0/sends/1/gain_db"] == -6.0 and r["applied"]["/mixes/0/sends/1/pan"] == -100,
       "PATCH clamps and quantizes (C12)")
    ok(r["rev"] == rev + 1, "one PATCH = one rev")
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {"/carriers/0/freq_khz": 500000}})
    ok(code == 409 and r["error"]["code"] == "needs_confirm", "disruptive change needs confirm (C7)")
    # --- channel plan (API.md §1.7, §2.5)
    code, cp = jhttp("GET", "/api/v1/chanplan")
    si = [t for t in cp["tables"] if t["profile"] == "si4463_dual_gapless" and t["region"] == "us_part15"]
    ok(code == 200 and cp["floor_khz"] == 470000 and len(si) == 1
       and cp["regions"] == ["us_part15", "us_part74_part15"]
       and {"name": "G1", "kind": "band", "tv_channels": [14, 18, 20, 22],
            "channels_khz": [472000, 475250, 495400, 511350, 523150]} in si[0]["groups"],
       f"GET /api/v1/chanplan ({len(cp['tables'])} tables)")
    ok(st["carriers"][0]["profile"] == "si4463_dual_gapless" and st["carriers"][0]["region"] == "us_part15"
       and st["carriers"][0]["group"] is None, "carriers carry region, profile, no pick at launch")
    ok({"code": "not_in_table"} in st["carriers"][0]["warnings"], "a hand-entered frequency warns not_in_table")
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {"/carriers/0/group": "G1", "/carriers/0/channel": 0}})
    ok(code == 409 and r["error"]["code"] == "needs_confirm", "a channel pick needs confirm (it retunes)")
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {
        "/carriers/0/group": "G1", "/carriers/0/channel": 0,
        "/carriers/1/group": "G1", "/carriers/1/channel": 0}, "confirm": True})
    ok(code == 200 and r["applied"]["/carriers/0/freq_khz"] == 472000 and r["applied"]["/carriers/0/channel_label"] == "G1 ch1",
       "pick G1 ch1 on both carriers: frequency follows the table")
    ok(r["applied"]["/carriers/1/warnings"] == [{"code": "same_channel", "carrier": 0}],
       "same channel on both radios is allowed, with a warning")
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {
        "/carriers/0/group": "G1", "/carriers/0/channel": 1,
        "/carriers/1/group": "G2", "/carriers/1/channel": 1}, "confirm": True})
    ok(code == 200 and r["applied"]["/carriers/0/warnings"] == [{"code": "incompatible", "carrier": 1, "margin_khz": -350}],
       "channels of different groups that fail the check: allowed, warned with the margin")
    code, adv = jhttp("GET", "/api/v1/chanplan?carrier=1")
    g1 = next(g for g in adv["groups"] if g["name"] == "G1")
    ok(code == 200 and adv["group"] == "G2" and adv["channel"] == 1
       and g1["channels"][0] == {"khz": 472000, "notes": []}, "GET /api/v1/chanplan?carrier=1: the pick and per-channel advice")
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {"/carriers/1/group": "G3"}, "confirm": True})
    ok(code == 409 and r["error"]["code"] == "conflict", "a group without a channel is refused")
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {"/carriers/1/freq_khz": 470000}, "confirm": True})
    ok(code == 400 and r["error"]["code"] == "range", "nothing below 470.000 MHz, edges included")
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {"/carriers/1/freq_khz": 470650}, "confirm": True})
    ok(code == 400 and r["error"]["code"] == "range",
       "typed 470.650 refused: the table's floor (widest edge plus 100 kHz) makes 470.750 the lowest centre")
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {"/carriers/1/freq_khz": 518500}, "confirm": True})
    ok(code == 200 and r["applied"]["/carriers/1/group"] is None
       and {"code": "not_in_table"} in r["applied"]["/carriers/1/warnings"], "a hand-entered frequency clears the pick")
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {"/mixes/0/master/gain_db": -1, "/mixes/0/master/mute": "yes"}})
    ok(code == 400 and r["error"]["code"] == "bad_type", "type error refuses the whole patch")
    ok(jhttp("GET", "/api/v1/state/mixes/0/master/gain_db")[1] == 0.0, "...and nothing of it was applied")
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {"/nope": 1}})
    ok(code == 404 and r["error"]["code"] == "bad_path", "bad path is 404")
    code, r = jhttp("PATCH", "/api/v1/state", {"changes": {"/mixes/0/name": "x"}, "if_rev": 0})
    ok(code == 412, "if_rev mismatch is 412")
    code, r = jhttp("PUT", "/api/v1/state/mixes/2/name", " Bass ")
    ok(code == 200 and r["applied"]["/mixes/2/name"] == "Bass", "PUT one value (a mix name, trimmed)")
    code, r = jhttp("PUT", "/api/v1/state/mixes/2/name", "Bass player")
    ok(code == 400 and r["error"]["code"] == "range"
       and r["error"]["message"] == "a mix name has at most 8 characters", "a mix name past 8 characters is refused")
    code, r = jhttp("PUT", "/api/v1/state/mixes/2/name", "Keys_L")
    ok(code == 400 and r["error"]["code"] == "range"
       and r["error"]["message"] == "a mix name takes only letters A-Z and a-z, digits 0-9, space and -",
       "a mix name with _ is refused")
    ok(jhttp("GET", "/api/v1/state/limits/mix_name_len")[1] == 8, "limits.mix_name_len")
    code, r = jhttp("PUT", "/api/v1/state/system/uptime_s", 5)
    ok(code == 403, "read-only is 403")

    # --- actions
    ok(jhttp("POST", "/api/v1/actions/scene_store", {"id": 0, "name": "Song 1"})[0] == 200, "scene_store")
    jhttp("PUT", "/api/v1/state/mixes/0/sends/1/gain_db", 0)
    ok(jhttp("POST", "/api/v1/actions/scene_recall", {"id": 0})[0] == 200
       and jhttp("GET", "/api/v1/state/mixes/0/sends/1/gain_db")[1] == -6.0, "scene_recall restores sends")
    ok(jhttp("POST", "/api/v1/actions/rekey", {})[0] == 409, "rekey needs confirm")
    code, r = jhttp("POST", "/api/v1/actions/rekey?confirm=1", {})
    ok(code == 200 and jhttp("GET", "/api/v1/state/system/key_fp")[1] == r["key_fp"], "rekey with confirm")
    ok(jhttp("POST", "/api/v1/actions/nope", {})[0] == 404, "unknown action is 404")
    code, cfg = jhttp("GET", "/api/v1/config")
    ok(code == 200 and "/mixes/15/sends/63/mute" in cfg, f"GET /api/v1/config ({len(cfg)} values)")
    ok(http("PUT", "/api/v1/config?confirm=1", cfg)[0] == 200, "PUT /api/v1/config round trip")

    # --- WebSocket
    a, b = WS(), WS()
    ok(a.hello["op"] == "hello" and b.hello["client"] != a.hello["client"], "two WebSocket clients get hello")
    r = a.call({"op": "set", "path": "/mixes/1/master/gain_db", "value": -3, "id": 1})
    ok(r["ok"] and r["applied"]["/mixes/1/master/gain_db"] == -3.0, "WS set -> result")
    ch = b.recv_json("changed")
    ok(ch["changes"] == {"/mixes/1/master/gain_db": -3.0} and ch["by"] == a.hello["client"], "other client gets changed with by")
    r = a.call({"op": "set", "path": "/clock/source", "value": "slot0", "id": 2, "confirm": True})
    ok(not r["ok"] and r["error"]["code"] == "conflict", "clock source needs a clock-capable module")
    r = a.call({"op": "get", "path": "/carriers/0/link_mode", "id": 3})
    ok(r["ok"] and r["value"] == "standard", "WS get")
    st2 = jhttp("GET", "/api/v1/state")[1]
    n_in = len(st2["inputs"])
    n_mix = sum(2 if m["width"] == "stereo" else 1 for m in st2["mixes"] if m["carrier"] is not None)
    a.call({"op": "meters", "rate_hz": 30, "id": 4})
    t0 = time.time()
    frames = [a.recv_bin() for _ in range(15)]
    dt = time.time() - t0
    f = frames[-1]
    magic, ver, seq, topo, ni, nm, na, _ = struct.unpack("<BBHHBBBB", f[:10])
    ok(magic == 0x4D and ver == 1 and ni == n_in and nm == n_mix and len(f) == 10 + 2 * (ni + nm),
       f"meter frame: {n_in} inputs + {n_mix} mix channels = {len(f)} bytes (API.md §4)")
    ok(0.3 < dt < 1.0, f"15 frames in {dt:.2f} s (~30 Hz)")
    s = a.recv_json("status", timeout=2)
    ok(any(k.startswith("/packs/") for k in s["changes"]), "status messages carry pack telemetry")

    # --- OSC
    u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    u.settimeout(2)
    u.sendto(osc_msg("/osrf/mixes/3/master/mute", 1), ("127.0.0.1", OSC))
    time.sleep(0.2)
    ok(jhttp("GET", "/api/v1/state/mixes/3/master/mute")[1] is False, "OSC set refused while OSC is read-only")
    jhttp("PUT", "/api/v1/state/system/osc/write", True)
    u.sendto(osc_msg("/osrf/subscribe", 10), ("127.0.0.1", OSC))
    u.sendto(osc_msg("/osrf/n/mixes/3/master/gain_db", 0.5), ("127.0.0.1", OSC))
    got = None
    for _ in range(50):
        addr, args = osc_parse(u.recv(2048))
        if addr == "/osrf/mixes/3/master/gain_db":
            got = args[0]
            break
    ok(got is not None and abs(got + 10.0) < 1e-3, "OSC normalized set 0.5 -> -10 dB, echoed to the subscriber")
    ch = a.recv_json("changed")
    while "/mixes/3/master/gain_db" not in ch["changes"]:  # skip the osc/write change before it
        ch = a.recv_json("changed")
    ok(ch["changes"]["/mixes/3/master/gain_db"] == -10.0, "OSC change reaches WebSocket clients")
    before = jhttp("GET", "/api/v1/state/carriers/0/freq_khz")[1]
    u.sendto(osc_msg("/osrf/carriers/0/freq_khz", 500000), ("127.0.0.1", OSC))
    u.sendto(osc_msg("/osrf/carriers/0/freq_khz"), ("127.0.0.1", OSC))
    val = None
    for _ in range(50):
        addr, args = osc_parse(u.recv(2048))
        if addr == "/osrf/carriers/0/freq_khz":
            val = args[0]
            break
    ok(val == float(before), "OSC get works; disruptive OSC set was refused")
    u.sendto(osc_msg("/osrf/meters", 30), ("127.0.0.1", OSC))
    blob = None
    for _ in range(100):
        addr, args = osc_parse(u.recv(4096))
        if addr == "/osrf/meters":
            blob = args[0]
            break
    ok(blob is not None and blob[0] == 0x4D, "OSC meter blob")

    # --- hot-plug
    ok(http("POST", "/mock/plug?slot=1&type=ultranet")[0] == 200, "mock: plug an Ultranet module in slot B")
    t = a.recv_json("topology")
    st3 = jhttp("GET", "/api/v1/state")[1]
    ok(t["topo"] == st3["topo"] and len(st3["inputs"]) == 18, "topology message; 2 + 16 inputs after the plug")
    r = a.call({"op": "set", "path": "/clock/source", "value": "slot1", "id": 5, "confirm": True})
    ok(r["ok"], "Ultranet slot can be the clock source")

    # --- revisioned mix-list transaction shared with the physical UI controller
    state = jhttp("GET", "/api/v1/state")[1]
    args = {"carrier": 0, "revision": str(state["rev"]), "mode": 0,
            "layout": ["mono"] * 4, "mixes": [0, 1, 4, 5]}
    code, result = jhttp("POST", "/api/v1/actions/edit_mixes", args)
    ok(code == 200, "mix editor commits a validated four-mono layout")
    ok(jhttp("POST", "/api/v1/actions/edit_mixes", args)[0] == 412,
       "stale mix editor cannot overwrite a newer revision")
    for client in [a, b]:
        changed = client.recv_json("changed")
        while "/carriers/0/inactive_mixes" not in changed.get("changes", {}):
            changed = client.recv_json("changed")
        ok(changed.get("reload") is True and changed["changes"]["/carriers/0/mixes"] == [0, 1, 4, 5],
           "mix editor transaction broadcasts authoritative placement to a subscribed client")
    state = jhttp("GET", "/api/v1/state")[1]
    low = state["limits"]["link_modes"].index("low_latency")
    args = {"carrier": 0, "revision": str(state["rev"]), "mode": low,
            "layout": ["mono"] * 3, "mixes": [0, 1, 4],
            "inactive_layout": ["mono"], "inactive_mixes": [5]}
    ok(jhttp("POST", "/api/v1/actions/edit_mixes", args)[0] == 409,
       "mode overflow requires explicit confirmation")
    ok(jhttp("POST", "/api/v1/actions/edit_mixes?confirm=1", args)[0] == 200,
       "confirmed overflow retains the fourth mono mix inactive")
    state = jhttp("GET", "/api/v1/state")[1]
    ok(state["carriers"][0]["inactive_mixes"] == [5]
       and state["carriers"][0]["inactive_layout"] == ["mono"],
       "readback includes inactive identity and width")
    cfg = jhttp("GET", "/api/v1/config")[1]
    ok(cfg["/carriers/0/inactive_layout"] == ["mono"], "config export preserves inactive format")
    code, body, _ = http("PUT", "/api/v1/config?confirm=1", cfg)
    ok(code == 200, f"config import round-trips an inactive mix ({code}: {body[:250]!r})")


if __name__ == "__main__":
    main()
