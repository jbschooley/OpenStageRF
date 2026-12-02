#!/usr/bin/env python3
"""Network abuse suite for the rack's control API: while each attack runs, an operator (logged
in with the session cookie, plus a logged-in WebSocket that answers pings) keeps using the API,
and the suite reports per case pass/fail and the operator's worst response time.

Cases: connection flood (more idle connections than the rack has sockets), slowloris (heads
sent a line a second), slow body, answers never read, wrong-password loop, unauthenticated
WebSocket flood, oversized bodies/heads/frames, malformed input (the batch-1 fuzz cases:
lengths around u32::MAX and u64::MAX, mutated requests and frames).

Without --host it starts the rack's own server on host TCP (tools/control_mock rack-net-mock,
the code the M4 runs, with the M4's socket count and sizes) with a password.  Against a rack,
the password comes from OSRF_API_PASSWORD (the rack's must be set: the operator is the
logged-in client).  Audio is not checked here: log the pack while this runs.  Standard
library only.

    cargo build --release --target aarch64-apple-darwin -p osrf-control-mock
    python3 tools/control_mock/abuse.py [--bin PATH] [--seconds 15]
    OSRF_API_PASSWORD=... python3 tools/control_mock/abuse.py --host 192.168.0.113 [--port 80]
"""
import argparse
import base64
import json
import os
import random
import socket
import struct
import subprocess
import sys
import threading
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
# the rack server's limits (core/control/src/rack_server.rs)
SOCKETS = 7
IDLE_S, SEND_S, CLOSE_S = 10, 10, 2
# an operator request slower than this, or failing, fails the case
OPERATOR_LIMIT_S = 2.0

ap = argparse.ArgumentParser()
ap.add_argument("--host")
ap.add_argument("--port", type=int)
ap.add_argument("--bin", default=None)
ap.add_argument("--seconds", type=float, default=15.0, help="length of each timed attack")
ap.add_argument("--only", default=None, help="comma-separated case names")
args = ap.parse_args()

HOST = args.host or "127.0.0.1"
PW = os.environ.get("OSRF_API_PASSWORD") or (None if args.host else "abuse-test")
if not PW:
    sys.exit("set OSRF_API_PASSWORD to the rack's API password")


def conn(timeout=5, rcvbuf=None):
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    if rcvbuf:
        # before connecting, so the window offered stays small
        s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, rcvbuf)
    s.settimeout(timeout)
    s.connect((HOST, PORT))
    s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    return s


def read_response(s, deadline):
    """(status, headers dict, body) of one response, or raises."""
    buf = b""
    while b"\r\n\r\n" not in buf:
        s.settimeout(max(0.01, deadline - time.time()))
        c = s.recv(4096)
        if not c:
            raise EOFError("closed before a response")
        buf += c
    head, rest = buf.split(b"\r\n\r\n", 1)
    lines = head.decode("latin-1").split("\r\n")
    status = int(lines[0].split()[1])
    hdrs = {}
    for l in lines[1:]:
        k, _, v = l.partition(":")
        hdrs[k.strip().lower()] = v.strip()
    if "content-length" in hdrs:
        n = int(hdrs["content-length"])
        while len(rest) < n:
            s.settimeout(max(0.01, deadline - time.time()))
            c = s.recv(4096)
            if not c:
                break
            rest += c
        return status, hdrs, rest[:n]
    if hdrs.get("transfer-encoding") == "chunked":
        while not rest.endswith(b"0\r\n\r\n"):
            s.settimeout(max(0.01, deadline - time.time()))
            c = s.recv(4096)
            if not c:
                break
            rest += c
        return status, hdrs, rest
    return status, hdrs, rest


def request(method, path, headers="", body=b"", timeout=5):
    """(status, headers, body, seconds) on a new connection."""
    t0 = time.time()
    s = conn(timeout)
    try:
        s.sendall(f"{method} {path} HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\n{headers}Content-Length: {len(body)}\r\n\r\n".encode() + body)
        st, h, b = read_response(s, t0 + timeout)
        return st, h, b, time.time() - t0
    finally:
        s.close()


class WS:
    def __init__(self, extra=""):
        self.s = conn()
        key = base64.b64encode(os.urandom(16)).decode()
        self.s.sendall((f"GET /api/v1/ws HTTP/1.1\r\nHost: {HOST}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                        f"{extra}Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
        head = b""
        while b"\r\n\r\n" not in head:
            c = self.s.recv(1)
            if not c:
                raise EOFError("closed in the upgrade")
            head += c
        self.ok = head.startswith(b"HTTP/1.1 101")

    def _exact(self, n):
        b = b""
        while len(b) < n:
            c = self.s.recv(n - len(b))
            if not c:
                raise EOFError
            b += c
        return b

    def frame(self, op, p):
        mask = os.urandom(4)
        n = len(p)
        hdr = bytes([0x80 | op]) + (bytes([0x80 | n]) if n < 126 else bytes([0x80 | 126]) + struct.pack(">H", n))
        self.s.sendall(hdr + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(p)))

    def send(self, obj):
        self.frame(1, json.dumps(obj).encode())

    def recv(self):
        """(opcode, payload); pings are answered here."""
        while True:
            h = self._exact(2)
            op, n = h[0] & 0x0F, h[1] & 0x7F
            if n == 126:
                n = struct.unpack(">H", self._exact(2))[0]
            elif n == 127:
                n = struct.unpack(">Q", self._exact(8))[0]
            p = self._exact(n)
            if op == 9:
                self.frame(0xA, p)
                self.pings = getattr(self, "pings", 0) + 1
                continue
            return op, p

    def call(self, obj, timeout=3):
        self.send(obj)
        end = time.time() + timeout
        while time.time() < end:
            self.s.settimeout(max(0.01, end - time.time()))
            op, p = self.recv()
            if op == 1:
                m = json.loads(p)
                if m.get("op") == "result" and m.get("id") == obj.get("id"):
                    return m
        return None


class Operator:
    """A logged-in operator: a REST read every 200 ms on a new connection (the cookie), and a
    logged-in WebSocket answering pings and asked for the revision every second."""

    def __init__(self):
        st, h, _, _ = request("POST", "/api/v1/login", body=json.dumps({"password": PW}).encode())
        if st != 200:
            sys.exit(f"login failed: {st}")
        self.cookie = h["set-cookie"].split(";")[0]
        self.ws = WS(f"Cookie: {self.cookie}\r\n")
        if not self.ws.ok:
            sys.exit("operator WebSocket refused")
        self.ws.recv()  # hello
        self.lock = threading.Lock()
        self.reset()
        self.stop = False
        self.ws_alive = True
        self.threads = [threading.Thread(target=self.rest, daemon=True), threading.Thread(target=self.wsloop, daemon=True)]
        for t in self.threads:
            t.start()

    def reset(self):
        with self.lock:
            self.times, self.fails = [], []

    def note(self, dt, err):
        with self.lock:
            self.times.append(dt)
            if err:
                self.fails.append(err)

    def rest(self):
        while not self.stop:
            t0 = time.time()
            try:
                st, _, _, dt = request("GET", "/api/v1/state/rev", f"Cookie: {self.cookie}\r\n", timeout=5)
                self.note(dt, None if st == 200 else f"REST {st}")
            except Exception as e:
                self.note(time.time() - t0, f"REST {type(e).__name__}")
            time.sleep(0.2)

    def wsloop(self):
        k = 1000
        while not self.stop:
            k += 1
            t0 = time.time()
            try:
                m = self.ws.call({"op": "get", "id": k, "path": "/rev"}, timeout=5)
                self.note(time.time() - t0, None if m and m.get("ok") else "WS no result")
            except Exception as e:
                self.ws_alive = False
                self.note(time.time() - t0, f"WS {type(e).__name__}")
                return
            time.sleep(1.0)

    def summary(self):
        with self.lock:
            t = sorted(self.times)
            return (t[-1] if t else None, t[len(t) // 2] if t else None, len(t), list(self.fails))


results = []


def case(name, attack, check=None):
    """Runs `attack(stop_event)` in threads while the operator works; `check()` -> (ok, note)."""
    if args.only and name not in args.only.split(","):
        return
    op.reset()
    stop = threading.Event()
    info = {}
    t = threading.Thread(target=attack, args=(stop, info), daemon=True)
    t0 = time.time()
    t.start()
    t.join(args.seconds + 60)
    stop.set()
    # (the operator's numbers need a few seconds of the attack's aftermath at least)
    time.sleep(max(0, 3 - (time.time() - t0)))
    worst, median, n, fails = op.summary()
    ok, note = (check(info) if check else (True, ""))
    ok_op = not fails and worst is not None and worst <= OPERATOR_LIMIT_S and op.ws_alive
    passed = ok and ok_op
    results.append((name, passed, worst))
    w = f"{worst * 1000:.0f} ms" if worst is not None else "-"
    m = f"{median * 1000:.0f} ms" if median is not None else "-"
    print(f"{'PASS' if passed else 'FAIL'}  {name:22s} operator worst {w:>8s} median {m:>6s} ({n} requests"
          f"{', fails: ' + ', '.join(sorted(set(fails))) if fails else ''}{'' if op.ws_alive else ', WebSocket lost'})  {note}", flush=True)
    time.sleep(CLOSE_S + 1)


def flood(stop, info):
    """More idle connections than sockets, reopened as they are reset."""
    socks, opened, reset = [], 0, 0
    end = time.time() + args.seconds
    while time.time() < end and not stop.is_set():
        try:
            socks.append(conn(2))
            opened += 1
        except OSError:
            reset += 1
        alive = []
        for s in socks:
            s.setblocking(False)
            try:
                if s.recv(1) == b"":
                    reset += 1
                    s.close()
                    continue
            except BlockingIOError:
                pass
            except OSError:
                reset += 1
                s.close()
                continue
            alive.append(s)
        socks = alive[-3 * SOCKETS:]
        time.sleep(0.05)
    info.update(opened=opened, reset=reset)
    for s in socks:
        s.close()


def slowloris(stop, info, body=False, n=2):
    """`n` connections (fewer than one address may hold, so that the deadline cuts them, not
    the eviction of the connection flood), each sending a line a second, reopened when cut;
    how long each one was kept: (cut off?, seconds)."""
    held = []

    def one():
        t0 = time.time()
        try:
            s = conn(5)
            if body:
                s.sendall(b"PATCH /api/v1/state HTTP/1.1\r\nHost: x\r\nContent-Length: 1000\r\n\r\n{")
            else:
                s.sendall(b"GET /api/v1/info HTTP/1.1\r\n")
            while not stop.is_set() and time.time() - t0 < IDLE_S + 15:
                time.sleep(1)
                s.sendall(b" " if body else b"X-a: b\r\n")
                s.setblocking(False)
                try:
                    if s.recv(4096) == b"":
                        raise ConnectionResetError
                except BlockingIOError:
                    pass
                s.setblocking(True)
            s.close()
            held.append((False, time.time() - t0))
        except OSError:
            held.append((True, time.time() - t0))

    end = time.time() + max(args.seconds, 2 * IDLE_S + 5)
    ts = []
    while time.time() < end:
        ts = [t for t in ts if t.is_alive()]
        while len(ts) < n:
            t = threading.Thread(target=one, daemon=True)
            t.start()
            ts.append(t)
        time.sleep(0.5)
    stop.set()
    for t in ts:
        t.join(20)
    info["held"] = held


def slow_check(info):
    cut = [t for c, t in info["held"] if c]
    longest = max((t for _, t in info["held"]), default=0)
    ok = bool(cut) and longest <= IDLE_S + 3
    return ok, f"{len(cut)} cut off after {min(cut, default=0):.1f}-{max(cut, default=0):.1f} s, longest held {longest:.1f} s"


def unread(stop, info):
    """Requests pipelined on connections that never read the answers."""
    socks, closed, sent = [], 0, 0
    t0 = time.time()
    # (logged in, so the answers are whole state documents: the host's own socket buffers,
    # far larger than the rack's, fill sooner)
    req = f"GET /api/v1/state HTTP/1.1\r\nHost: x\r\nCookie: {op.cookie}\r\n\r\n".encode()
    for _ in range(2):
        s = conn(5, rcvbuf=4096)
        s.setblocking(False)
        socks.append(s)
    limit = IDLE_S + SEND_S + CLOSE_S + 30
    cut = {}
    while time.time() - t0 < limit and len(cut) < len(socks):
        for k, s in enumerate(socks):
            if k in cut:
                continue
            try:
                for _ in range(20):
                    s.send(req)
                    sent += 1
            except BlockingIOError:
                pass
            except OSError:
                cut[k] = time.time() - t0
        time.sleep(0.02)
    info.update(cut=cut, n=len(socks), sent=sent)
    for s in socks:
        s.close()


def unread_check(info):
    cut = info["cut"]
    ok = len(cut) == info["n"]
    return ok, f"{len(cut)}/{info['n']} reset after {max(cut.values()) if cut else 0:.1f} s ({info['sent']} requests sent)"


def wrong_password(stop, info):
    codes = {}
    end = time.time() + args.seconds
    n = 0
    while time.time() < end and not stop.is_set():
        try:
            st, _, _, _ = request("GET", "/api/v1/state/rev", "Authorization: Bearer not-the-password\r\n", timeout=3)
        except OSError as e:
            st = type(e).__name__
        codes[st] = codes.get(st, 0) + 1
        n += 1
    info["codes"] = codes


def wrong_check(info):
    c = info["codes"]
    return set(c) == {401}, f"{sum(c.values())} tries: {c}"


def ws_flood(stop, info):
    """Unauthenticated WebSockets, more than the rack serves, reopened."""
    ups, refused, socks = 0, 0, []
    end = time.time() + args.seconds
    while time.time() < end and not stop.is_set():
        try:
            w = WS()
            if w.ok:
                ups += 1
                socks.append(w)
            else:
                refused += 1
                w.s.close()
        except (OSError, EOFError):
            refused += 1
        socks = socks[-8:]
        time.sleep(0.2)
    info.update(ups=ups, refused=refused)
    for w in socks:
        w.s.close()


def raw_status(data, timeout=5):
    """What the server makes of `data`: its status, 'closed' or 'timeout'."""
    try:
        s = conn(timeout)
        s.sendall(data)
        st, _, _ = read_response(s, time.time() + timeout)
        s.close()
        return st
    except EOFError:
        return "closed"
    except (socket.timeout, TimeoutError):
        return "timeout"
    except OSError:
        return "reset"


def oversize(stop, info):
    out = {}
    out["body 1 GB"] = raw_status(b"PATCH /api/v1/state HTTP/1.1\r\nHost: x\r\nContent-Length: 1000000000\r\n\r\n{")
    out["body 4 KB"] = raw_status(b"PATCH /api/v1/state HTTP/1.1\r\nHost: x\r\nContent-Length: 4096\r\n\r\n" + b"{" * 4096)
    out["head 4 KB"] = raw_status(b"GET /api/v1/info HTTP/1.1\r\nX-big: " + b"a" * 4096 + b"\r\n\r\n")
    try:
        w = WS(f"Cookie: {op.cookie}\r\n")
        w.recv()
        w.frame(1, b"[" * 2000)
        w.s.settimeout(3)
        try:
            while True:
                w.recv()
        except EOFError:
            out["ws frame 2 KB"] = "closed"
        except (socket.timeout, TimeoutError):
            out["ws frame 2 KB"] = "kept open"
        w.s.close()
    except (OSError, EOFError) as e:
        out["ws frame 2 KB"] = type(e).__name__
    info["out"] = out


def oversize_check(info):
    o = info["out"]
    ok = o["body 1 GB"] == 413 and o["body 4 KB"] == 413 and o["head 4 KB"] in (431, "reset") and o["ws frame 2 KB"] == "closed"
    return ok, json.dumps(o)


def fuzz(stop, info):
    """The batch-1 fuzz cases on the wire: lengths around u32::MAX / u64::MAX, mutated
    requests and WebSocket frames; then the server must still answer."""
    rnd = random.Random(1)
    seeds = [
        b"GET /api/v1/info HTTP/1.1\r\nHost: x\r\n\r\n",
        b"PATCH /api/v1/state HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\n{}",
        b"PUT /api/v1/state/mixes/0/master/gain_db HTTP/1.1\r\nContent-Length: 2\r\n\r\n-3",
    ]
    lengths = [b"4294967295", b"4294967296", b"18446744073709551615", b"18446744073709551616", b"-1", b"1e9", b"0x10"]
    statuses = {}
    for L in lengths:
        st = raw_status(b"PATCH /api/v1/state HTTP/1.1\r\nHost: x\r\nContent-Length: " + L + b"\r\n\r\n{}", timeout=IDLE_S + 3)
        statuses[st] = statuses.get(st, 0) + 1
    for _ in range(150):
        b = bytearray(rnd.choice(seeds))
        for _ in range(rnd.randint(1, 4)):
            k = rnd.randrange(len(b))
            m = rnd.randrange(4)
            if m == 0:
                b[k] ^= 1 << rnd.randrange(8)
            elif m == 1:
                b.insert(k, rnd.randrange(256))
            elif m == 2:
                del b[k]
            else:
                b[k:k] = rnd.choice([b"\r\n", b"\x00", b"%", b"Content-Length: 99999999999\r\n", b"\xff\xfe"])
        st = raw_status(bytes(b) + b"\r\n\r\n", timeout=IDLE_S + 3)
        statuses[st] = statuses.get(st, 0) + 1
    # WebSocket frames with lengths that overflow, and garbage after a good login
    for frame in [bytes([0x81, 0xFF]) + struct.pack(">Q", 2**64 - 1) + b"\0" * 4, bytes([0x81, 0xFF]) + struct.pack(">Q", 2**32 - 1) + b"\0" * 4,
                  bytes([0x81, 0xFE, 0xFF, 0xFF]) + b"\0" * 4, bytes([0x01, 0x85]) + b"\0" * 9, bytes(rnd.randrange(256) for _ in range(64))]:
        try:
            w = WS(f"Cookie: {op.cookie}\r\n")
            w.recv()
            w.s.sendall(frame)
            w.s.settimeout(2)
            try:
                while True:
                    w.recv()
            except (EOFError, OSError):
                pass
            w.s.close()
        except (OSError, EOFError):
            pass
    st, _, _, _ = request("GET", "/api/v1/info")
    info.update(statuses=statuses, after=st)


def fuzz_check(info):
    return info["after"] == 200, f"server answers after: {info['after']}; {sum(info['statuses'].values())} inputs: {info['statuses']}"


proc = None
if args.host:
    PORT = args.port or 80
else:
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    PORT = s.getsockname()[1]
    s.close()
    target = os.environ.get("CARGO_TARGET_DIR", os.path.join(ROOT, "target"))
    binp = args.bin or os.path.join(target, "aarch64-apple-darwin", "release", "rack-net-mock")
    proc = subprocess.Popen([binp, "--port", str(PORT)], env=dict(os.environ, OSRF_API_PASSWORD=PW), stdout=subprocess.DEVNULL)
    for _ in range(100):
        try:
            socket.create_connection((HOST, PORT), timeout=0.2).close()
            break
        except OSError:
            time.sleep(0.05)

try:
    print(f"target {HOST}:{PORT} ({'rack' if args.host else 'rack-net-mock'}), {args.seconds:.0f} s per timed case", flush=True)
    op = Operator()
    case("baseline", lambda stop, info: time.sleep(min(5, args.seconds)))
    case("connection flood", flood, lambda i: (i["opened"] > SOCKETS, f"{i['opened']} opened, {i['reset']} reset"))
    case("slowloris head", slowloris, slow_check)
    case("slowloris body", lambda st, i: slowloris(st, i, body=True), slow_check)
    case("answers never read", unread, unread_check)
    case("wrong password loop", wrong_password, wrong_check)
    case("websocket flood", ws_flood, lambda i: (True, f"{i['ups']} upgraded, {i['refused']} refused"))
    case("oversized", oversize, oversize_check)
    case("fuzz", fuzz, fuzz_check)
    op.stop = True
    worst = max((w for _, _, w in results if w is not None), default=None)
    failed = [n for n, p, _ in results if not p]
    print(f"{len(results) - len(failed)}/{len(results)} passed; operator worst {worst * 1000:.0f} ms" + (f"; failed: {', '.join(failed)}" if failed else ""), flush=True)
    sys.exit(1 if failed else 0)
finally:
    if proc:
        proc.terminate()
