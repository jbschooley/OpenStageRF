#!/usr/bin/env python3
"""Decode a pack's walk trace from its log (Pico 2 probe-rs log, or a Teensy pack's USB log).

The pack keeps, per second for the last 30 minutes, the lowest RSSI the radio sampled, the
periods the DAC concealed (of 3000 a second) and the deframer's lock losses, in RAM a reset
leaves alone (profiles/pico2_audio_app/src/walk.rs).  Every 60 s it dumps the whole trace as
`W[...]` records.  To read a walk back from the Pico: plug the probe in, `probe-rs attach` (no
reset) with the running image's ELF, wait for a dump, then:

    tools/walk_trace.py /tmp/attach.log            the drops, with the signal around each
    tools/walk_trace.py /tmp/attach.log --all      every second

The Teensy pack adds a `WX[...]` record after each `W` one: per second, radio A's and radio B's
lowest RSSI apart and the periods played from radio B's copy (`B per`, of 3000).  It also saves
the trace to its flash and, for the first ten minutes after a boot, prints the last trace saved
before that boot as `WS[...]` / `WSX[...]` records under a "walk (saved)" line
(profiles/teensy41_audio_app/src/walk_flash.rs): a walk on a power bank is read from the pack's
USB log after it is plugged back into the Mac.  By default the saved trace is decoded when the
log has one (`--which saved|live` to choose).

Since 2026-11-06 the Teensy pack keeps 2.5 hours and adds a `WY[...]` / `WSY[...]` record: per
second, the silent blocks (decoded, not lost, peak at most -90 dBFS: digital silence from the
rack), the blocks the output concealment (PLC) filled and the gated takes; the reconfirm mutes
ride in the `W` entry's bits 26..30.  Seconds with any of them, concealment or lock losses are
the "events" shown by default:

    tools/walk_trace.py pack.log                  the events, with the signal around each
    tools/walk_trace.py pack.log --all --csv      every second as CSV rows
"""
import argparse
import re
import struct
import sys

RECORD = re.compile(r"(?<![A-Za-z])(WSX|WSY|WS|WX|WY|W)\[([0-9, ]+)\]")
SAVED_LINE = re.compile(r"walk \(saved\): the last trace saved before this boot.*")


def dumps_of(lines):
    """{kind: {(boots, next): {second: entry}}} for the kinds W, WX, WS, WSX; the saved lines."""
    out = {}
    saved_lines = []
    for line in lines:
        m = SAVED_LINE.search(line)
        if m:
            saved_lines.append(m.group(0))
        for m in RECORD.finditer(line):
            kind = m.group(1)
            b = bytes(int(x) for x in m.group(2).split(","))
            if len(b) < 12 or (len(b) - 12) % 4:
                continue
            boots, nxt, first = struct.unpack("<3I", b[:12])
            es = struct.unpack(f"<{(len(b) - 12) // 4}I", b[12:])
            d = out.setdefault(kind, {}).setdefault((boots, nxt), {})
            for k, e in enumerate(es):
                d[first + k] = e
    return out, saved_lines


def fields(e, has_y=False):
    """A `W` entry; `has_y`: the trace has `WY` words, so bits 26..30 are the reconfirm mutes."""
    if not e >> 31:
        return None
    rssi = e & 0xFF
    return {
        "rssi": rssi - 200 if rssi else None,
        "concealed": (e >> 8) & 0xFFF,
        "unlocks": (e >> 20) & 0x3F,
        "reconfirms": (e >> 26) & 0xF if has_y else 0,
        "boot": bool(e >> 30 & 1),
    }


def ext_fields(x):
    if x is None or not x >> 31:
        return None
    a, b = x & 0xFF, (x >> 8) & 0xFF
    return {"a": a - 200 if a else None, "b": b - 200 if b else None, "from_b": (x >> 16) & 0xFFF}


def y_fields(y):
    """A `WY` word (written whenever its `W` entry is): silent, PLC-filled blocks, gated takes."""
    if y is None:
        return None
    return {"silent": y & 0xFFF, "plc": (y >> 12) & 0xFFF, "gated": y >> 24}


def rssi_summary(name, vals):
    vals = sorted(v for v in vals if v is not None)
    if vals:
        print(f"{name} (each second's lowest sample): min {vals[0]} dBm, median {vals[len(vals) // 2]}, max {vals[-1]}")


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("log")
    ap.add_argument("--all", action="store_true", help="every second, not just the drops")
    ap.add_argument("--context", type=int, default=3, help="seconds shown either side of a drop")
    ap.add_argument("--csv", action="store_true", help="CSV rows (trace second, s ago, every field) instead of the table")
    ap.add_argument("--which", choices=["auto", "saved", "live"], default="auto",
                    help="the Teensy pack's saved (last boot's) trace or the live one; auto = saved if the log has it")
    a = ap.parse_args()
    dumps, saved_lines = dumps_of(open(a.log, errors="ignore"))
    which = a.which
    if which == "auto":
        which = "saved" if "WS" in dumps else "live"
    kind, xkind, ykind = ("WS", "WSX", "WSY") if which == "saved" else ("W", "WX", "WY")
    if kind not in dumps:
        sys.exit(f"no {'saved (WS)' if which == 'saved' else 'live (W)'} walk trace records in the log"
                 + (" (attach and wait up to 60 s for a dump)" if which == "live" else
                    " (the pack prints the saved trace in its first ten minutes after a boot)"))
    (boots, nxt), d = max(dumps[kind].items(), key=lambda kv: kv[0][1])
    xd = dumps.get(xkind, {}).get((boots, nxt), {})
    yd = dumps.get(ykind, {}).get((boots, nxt), {})
    has_y = bool(yd)
    if which == "saved":
        print("the SAVED trace (the last one saved before the pack's boot, from its flash)")
        if saved_lines:
            print("  " + saved_lines[-1])
    else:
        print("the LIVE trace (this boot's)")
    secs = sorted(d)
    missing = (secs[-1] - secs[0] + 1) - len(secs) if secs else 0
    f = {s: fields(d[s], has_y) for s in secs}
    y = {s: y_fields(yd.get(s)) if f[s] else None for s in secs}
    x = {s: ext_fields(xd.get(s)) for s in secs}
    has_ext = any(v is not None for v in x.values())
    rec = [s for s in secs if f[s]]

    def event(s):
        e, ye = f[s], y[s] or {}
        return e["concealed"] or e["unlocks"] or e["reconfirms"] or ye.get("silent") or ye.get("plc") or ye.get("gated")

    drops = [s for s in rec if event(s)]
    print(f"{len(rec)} s recorded ({len(rec) / 60:.1f} min), boot {boots} on this trace, "
          f"{sum(1 for s in rec if f[s]['boot'])} boot mark(s); {missing} seconds missing from the dump")
    rssi_summary("RSSI, lower radio" if has_ext else "RSSI", [f[s]["rssi"] for s in rec])
    if has_ext:
        rssi_summary("RSSI radio A", [x[s]["a"] for s in rec if x[s]])
        rssi_summary("RSSI radio B", [x[s]["b"] for s in rec if x[s]])
        from_b = sum(x[s]["from_b"] for s in rec if x[s])
        print(f"periods played from radio B's copy: {from_b} ({from_b / max(1, 3000 * len(rec)) * 100:.1f} % of the recorded seconds' periods)")
    print(f"{len(drops)} seconds with events; "
          f"{sum(f[s]['concealed'] for s in rec)} periods concealed ({sum(f[s]['concealed'] for s in rec) / 3000:.2f} s of audio)")
    if has_y:
        tot = {k: sum(y[s][k] for s in rec if y[s]) for k in ("silent", "plc", "gated")}
        print(f"silent blocks (decoded, <= -90 dBFS) {tot['silent']} ({tot['silent'] / 3000:.2f} s); "
              f"PLC-filled blocks {tot['plc']}; gated takes {tot['gated']}; "
              f"reconfirm mutes {sum(f[s]['reconfirms'] for s in rec)}")

    def dbm(v):
        return "--" if v is None else f"{v:4d}"

    def row(s):
        e = f[s]
        ago = nxt - 1 - s
        if not e:
            return f"{hms(s)}  {ago:6d}  (no record)"
        ext = ""
        if has_ext:
            xe = x[s]
            ext = f"  {dbm(xe['a']):>5}  {dbm(xe['b']):>5}  {xe['from_b']:5d}" if xe else "     --     --     --"
        ye = y[s]
        more = f"  {ye['silent']:5d}  {ye['plc']:5d}  {ye['gated']:5d}  {e['reconfirms']:3d}" if ye else ""
        mark = (" boot" if e["boot"] else "") + (" <<" if event(s) else "")
        return f"{hms(s)}  {ago:6d}  {dbm(e['rssi']):>5}{ext}  {e['concealed']:5d}  {e['unlocks']:3d}{more}{mark}"

    def hms(s):
        t = s - secs[0]
        return f"{t // 3600}:{t // 60 % 60:02d}:{t % 60:02d}"

    if a.csv:
        print("trace_s,s_ago,rssi,rssi_a,rssi_b,from_b,concealed,unlocks,silent,plc,gated,reconfirms,boot")
        for s in (secs if a.all else [s for s in secs if s in drops]):
            e, xe, ye = f[s], x[s] or {}, y[s] or {}
            if not e:
                continue
            v = [s, nxt - 1 - s, e["rssi"], xe.get("a"), xe.get("b"), xe.get("from_b"), e["concealed"], e["unlocks"],
                 ye.get("silent"), ye.get("plc"), ye.get("gated"), e["reconfirms"] if has_y else None, int(e["boot"])]
            print(",".join("" if c is None else str(c) for c in v))
        return

    print("\n   time   s ago   RSSI" + ("  RSSIA  RSSIB  B per" if has_ext else "") + "  concl  unl"
          + ("  silnt    plc  gated  rcf" if has_y else ""))
    if a.all:
        show = secs
    else:
        want = set()
        for s in drops:
            want.update(range(s - a.context, s + a.context + 1))
        show = [s for s in secs if s in want]
    prev = None
    for s in show:
        if prev is not None and s != prev + 1:
            print("   ...")
        print(row(s))
        prev = s


if __name__ == "__main__":
    main()
