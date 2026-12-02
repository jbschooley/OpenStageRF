#!/usr/bin/env python3
"""Black-box check of the API password (C10) on the control mock: with one set the whole API
is locked, reads included (info, login, logout and the web UI's files stay open), the
WebSocket hears nothing but hello until it logs in, wrong passwords hold the address off, and
the web UI's session cookie works as the password (its writes only from the rack's own page).
Without one, nothing changes.  Runs the mock as it is and with --rack-sim.  Standard library
only.

    cargo build --release --target aarch64-apple-darwin -p osrf-control-mock
    python3 tools/control_mock/check_auth.py [--bin target/aarch64-apple-darwin/release/control-mock]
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
PW = "s3cret"
passed = 0


def ok(cond, what):
    global passed
    if not cond:
        print(f"FAIL: {what}")
        sys.exit(1)
    passed += 1
    print(f"ok   {what}")


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def http(port, method, path, body=None, headers=None):
    data = body if isinstance(body, (bytes, type(None))) else json.dumps(body).encode()
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", data=data, method=method, headers=headers or {})
    try:
        with urllib.request.urlopen(req, timeout=5) as r:
            return r.status, r.read(), r.headers
    except urllib.error.HTTPError as e:
        return e.code, e.read(), e.headers


def bearer(p=PW):
    return {"Authorization": "Bearer " + p}


class WS:
    def __init__(self, port, extra=""):
        self.s = socket.create_connection(("127.0.0.1", port), timeout=5)
        key = base64.b64encode(os.urandom(16)).decode()
        self.s.sendall((f"GET /api/v1/ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                        f"{extra}Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
        head = b""
        while b"\r\n\r\n" not in head:
            head += self.s.recv(1)
        self.head = head
        if head.startswith(b"HTTP/1.1 101"):
            self.hello = self.recv()

    def _exact(self, n):
        b = b""
        while len(b) < n:
            c = self.s.recv(n - len(b))
            if not c:
                raise EOFError
            b += c
        return b

    def recv(self):
        """The next frame: a dict for text, ("bin", n) for binary, None for close."""
        h = self._exact(2)
        op, n = h[0] & 0x0F, h[1] & 0x7F
        if n == 126:
            n = struct.unpack(">H", self._exact(2))[0]
        p = self._exact(n)
        return json.loads(p) if op == 1 else ("bin", n) if op == 2 else None

    def frames(self, seconds):
        """Everything that arrives in `seconds`."""
        out, end = [], time.time() + seconds
        while time.time() < end:
            self.s.settimeout(max(0.01, end - time.time()))
            try:
                out.append(self.recv())
            except (socket.timeout, TimeoutError):
                break
            except EOFError:
                out.append("eof")
                break
        self.s.settimeout(5)
        return out

    def send(self, obj):
        p = json.dumps(obj).encode()
        mask = os.urandom(4)
        hdr = bytes([0x81]) + (bytes([0x80 | len(p)]) if len(p) < 126 else bytes([0x80 | 126]) + struct.pack(">H", len(p)))
        self.s.sendall(hdr + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(p)))

    def call(self, obj):
        self.send(obj)
        end = time.time() + 3
        while time.time() < end:
            m = self.recv()
            if isinstance(m, dict) and m.get("op") == "result" and m.get("id") == obj.get("id"):
                return m
        raise TimeoutError(obj)


def start(args):
    port = free_port()
    p = subprocess.Popen([BIN, "--port", str(port), "--osc-port", "0", "--ui", os.path.join(ROOT, "web", "rack-ui")] + args,
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(100):
        try:
            socket.create_connection(("127.0.0.1", port), timeout=0.2).close()
            return p, port
        except OSError:
            time.sleep(0.05)
    raise SystemExit("the mock did not start")


def gain_patch(v):
    return {"changes": {"/mixes/0/master/gain_db": v}}


def locked(port, tag):
    # info: open, says so, no serial
    code, raw, _ = http(port, "GET", "/api/v1/info")
    info = json.loads(raw)
    ok(code == 200 and info.get("auth") is True and "serial" not in info and "model" in info, f"{tag}: info open, auth true, no serial")
    code, _, _ = http(port, "GET", "/")
    ok(code == 200, f"{tag}: the web UI's page loads")
    for m, p in [("GET", "/api/v1/state"), ("GET", "/api/v1/state/system/serial"), ("GET", "/api/v1/meters"), ("GET", "/api/v1/meta"),
                 ("GET", "/api/v1/config"), ("GET", "/api/v1/chanplan"), ("GET", "/api/v1/openapi.json"), ("PATCH", "/api/v1/state")]:
        code, raw, _ = http(port, m, p, gain_patch(-3) if m == "PATCH" else None)
        ok(code == 401 and json.loads(raw)["error"]["code"] == "unauthorized", f"{tag}: {m} {p} without it is 401")
    code, raw, _ = http(port, "GET", "/api/v1/state/system/serial", headers=bearer())
    ok(code == 200 and json.loads(raw), f"{tag}: with it the serial is in the state")
    # a wrong one holds the address, reads too
    code, _, _ = http(port, "GET", "/api/v1/state", headers=bearer("nope"))
    ok(code == 401, f"{tag}: a wrong password is 401")
    code, raw, _ = http(port, "GET", "/api/v1/meters", headers=bearer())
    ok(code == 401 and b"wait" in raw, f"{tag}: right after it, even the right one waits (lockout counts)")
    time.sleep(1.1)
    code, _, _ = http(port, "GET", "/api/v1/meters", headers=bearer())
    ok(code == 200, f"{tag}: after the hold it answers")

    # WebSocket: hello only until auth; anything else refused; closed without auth
    a, b, idle = WS(port), WS(port), WS(port)
    ok(a.hello.get("op") == "hello", f"{tag}: ws hello goes out")
    r = a.call({"op": "meters", "id": 1, "rate_hz": 10, "format": "binary"})
    ok(not r["ok"] and r["error"]["code"] == "unauthorized", f"{tag}: ws meters before auth refused")
    r = a.call({"op": "get", "id": 2, "path": "/system/serial"})
    ok(not r["ok"] and r["error"]["code"] == "unauthorized", f"{tag}: ws get before auth refused")
    code, _, _ = http(port, "PATCH", "/api/v1/state", gain_patch(-4), bearer())
    ok(code == 200, f"{tag}: a change from REST with the password")
    got = a.frames(0.6)
    ok(not any(isinstance(m, dict) and m.get("op") in ("changed", "status", "topology") for m in got) and not any(isinstance(m, tuple) for m in got),
       f"{tag}: no changed/status/meter frame before auth ({len(got)} frames)")
    r = b.call({"op": "auth", "id": 3, "value": "nope"})
    ok(not r["ok"], f"{tag}: ws auth with a wrong one refused")
    time.sleep(1.1)
    r = b.call({"op": "auth", "id": 4, "value": PW})
    ok(r["ok"], f"{tag}: ws auth")
    r = b.call({"op": "meters", "id": 5, "rate_hz": 10, "format": "binary"})
    ok(r["ok"], f"{tag}: ws meters after auth")
    code, _, _ = http(port, "PATCH", "/api/v1/state", gain_patch(-5), bearer())
    got = b.frames(1.0)
    ok(any(isinstance(m, dict) and m.get("op") == "changed" for m in got) and any(isinstance(m, tuple) for m in got), f"{tag}: changed and meters after auth")
    got = idle.frames(6.0)
    ok("eof" in got, f"{tag}: a ws that never logs in is closed after the wait")
    hb = WS(port, "Authorization: Bearer " + PW + "\r\n")
    r = hb.call({"op": "get", "id": 6, "path": "/system/name"})
    ok(r["ok"], f"{tag}: a password in the upgrade's head logs the ws in")

    # the web UI's session cookie
    code, _, h = http(port, "POST", "/api/v1/login", {"password": "nope"})
    ok(code == 401 and not h.get("Set-Cookie"), f"{tag}: login with a wrong one: 401, no cookie")
    code, raw, _ = http(port, "POST", "/api/v1/login", {"password": PW})
    ok(code == 401 and b"wait" in raw, f"{tag}: a wrong login holds the address")
    time.sleep(1.1)
    code, raw, h = http(port, "POST", "/api/v1/login", {"password": PW})
    sc = h.get("Set-Cookie") or ""
    ok(code == 200 and json.loads(raw) == {"ok": True, "auth": True}, f"{tag}: login")
    ok("HttpOnly" in sc and "SameSite=Strict" in sc and "Path=/api" in sc and "Max-Age=2592000" in sc and PW not in sc, f"{tag}: cookie flags, no password in it: {sc}")
    cookie = {"Cookie": sc.split(";")[0]}
    code, _, _ = http(port, "GET", "/api/v1/state", headers=cookie)
    ok(code == 200, f"{tag}: the cookie reads")
    own = dict(cookie, Origin=f"http://127.0.0.1:{port}")
    code, _, _ = http(port, "PATCH", "/api/v1/state", gain_patch(-6), own)
    ok(code == 200, f"{tag}: the cookie writes from the rack's own page")
    code, raw, _ = http(port, "PATCH", "/api/v1/state", gain_patch(-7), dict(cookie, Origin="http://evil.example"))
    ok(code == 401 and b"another site" in raw, f"{tag}: a cookie write from another site is refused")
    c = WS(port, f"Cookie: {cookie['Cookie']}\r\nOrigin: http://127.0.0.1:{port}\r\n")
    r = c.call({"op": "get", "id": 7, "path": "/system/name"})
    ok(r["ok"], f"{tag}: the cookie logs the ws in")
    x = WS(port, f"Cookie: {cookie['Cookie']}\r\nOrigin: http://evil.example\r\n")
    r = x.call({"op": "get", "id": 8, "path": "/system/name"})
    ok(not r["ok"], f"{tag}: not from another site's page")
    code, _, h = http(port, "POST", "/api/v1/logout")
    ok(code == 200 and "Max-Age=0" in (h.get("Set-Cookie") or ""), f"{tag}: logout clears the cookie")
    # a changed password ends the session and the ws logins
    code, raw, _ = http(port, "PUT", "/api/v1/config/auth", {"password": "n3w-one", "current": PW}, cookie)
    ok(code == 200, f"{tag}: password changed ({raw})")
    code, _, _ = http(port, "GET", "/api/v1/state", headers=cookie)
    ok(code == 401, f"{tag}: the old cookie is refused after the change")
    ok("eof" in c.frames(1.0), f"{tag}: the change closed the logged-in ws")
    code, _, h = http(port, "POST", "/api/v1/login", {"password": "n3w-one"})
    cookie2 = {"Cookie": (h.get("Set-Cookie") or "").split(";")[0]}
    code, _, _ = http(port, "GET", "/api/v1/state", headers=cookie2)
    ok(code == 200 and cookie2 != cookie, f"{tag}: the new password's cookie reads")
    # cleared: everything open, as without one
    code, _, _ = http(port, "PUT", "/api/v1/config/auth", {"password": None, "current": "n3w-one"})
    ok(code == 200, f"{tag}: password cleared")
    code, raw, _ = http(port, "GET", "/api/v1/info")
    ok(json.loads(raw).get("auth") is False, f"{tag}: info says auth false")
    open_(port, tag + " (cleared)")


def open_(port, tag):
    code, raw, _ = http(port, "GET", "/api/v1/info")
    ok(code == 200 and json.loads(raw).get("auth") is False and "serial" not in json.loads(raw), f"{tag}: info auth false, no serial")
    code, _, _ = http(port, "GET", "/api/v1/state")
    ok(code == 200, f"{tag}: state open")
    code, _, _ = http(port, "PATCH", "/api/v1/state", gain_patch(-2))
    ok(code == 200, f"{tag}: writes open")
    w = WS(port)
    r = w.call({"op": "meters", "id": 1, "rate_hz": 10, "format": "binary"})
    ok(r["ok"], f"{tag}: ws needs no auth")
    http(port, "PATCH", "/api/v1/state", gain_patch(-1))
    got = w.frames(1.0)
    ok(any(isinstance(m, dict) and m.get("op") == "changed" for m in got), f"{tag}: ws hears changes")
    code, raw, h = http(port, "POST", "/api/v1/login", {"password": "whatever"})
    ok(code == 200 and json.loads(raw) == {"ok": True, "auth": False}, f"{tag}: login with no password: auth false")


for extra in ([], ["--rack-sim"]):
    tag = "rack-sim" if extra else "mock"
    p, port = start(extra)
    try:
        open_(port, tag + " no password")
    finally:
        p.kill()
    p, port = start(extra + ["--password", PW])
    try:
        locked(port, tag + " password")
    finally:
        p.kill()
print(f"\nall {passed} auth checks passed")
