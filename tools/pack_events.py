#!/usr/bin/env python3
"""Timestamped event log of a running pack: what changed, second by second, on the wall clock.

Reads the pack's defmt log live (serial port -> `defmt-print -e ELF`) and prints one line per
second in which anything that can be heard changed: BCH corrections (each `C` record, and the
S record's cumulative fixed-bits count), concealed / lost blocks, bad tags, playout skips and
resyncs, DAC-queue misses, start-step frames, output-PLC loss onsets and DAC stalls (S v7
fields, docs/pack_stats.md).  Trim writes are counted but not printed (several a minute, by
design).  Note the wall-clock time of each tick you hear and match it against this log: a
tick with a correction near it is most likely a bit error in the unprotected bits; a tick with
a resync, skip, stall or PLC onset is the pack's timing; a tick with nothing is neither (the
rack's input, or an unprotected-bit error with no protected-bit error beside it).

    tools/pack_events.py /dev/cu.usbmodem11401 pack.elf --out ticks       # ticks.log + ticks.raw

The raw bytes go to <out>.raw (decode again with `defmt-print -e ELF < out.raw`), the event
lines to <out>.log, both appended as they come.  Read-only on the pack: it only listens.
"""
import argparse
import datetime
import re
import struct
import subprocess
import sys
import threading
import time

import serial

RECORD = re.compile(r"\bS\[([0-9, ]+)\]")
CORR = re.compile(r"\bC\[([0-9, ]+)\]")
FRAME = re.compile(r"\bF\[([0-9, ]+)\]")
# F v1 (pack.rs framing_record): per radio, cumulative
F_NAMES = ("fresh locks", "grid relocks", "unlocks", "sync-failed blocks", "slips", "false locks",
           "blocks without period", "overruns")
# S v7 word indexes (pack.rs stats_task)
W = dict(uptime=1, misses=5, decoded=9, concealed=10, lost=11, bad_tag=12, fixed=13,
         skips_resyncs=14, cost_trims=15, late_groups=16, part_takes=17, plc_onsets=18,
         plc_blocks=19, ks_stalls=20, trim=8)


def now():
    return datetime.datetime.now().strftime("%H:%M:%S")


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("port")
    ap.add_argument("elf")
    ap.add_argument("--out", default="pack_events")
    ap.add_argument("--hours", type=float, default=24.0)
    a = ap.parse_args()

    dp = subprocess.Popen(["defmt-print", "-e", a.elf], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT, bufsize=0)
    raw = open(a.out + ".raw", "ab")
    log = open(a.out + ".log", "a", buffering=1)
    end = time.monotonic() + a.hours * 3600

    def pump():
        while time.monotonic() < end:
            try:
                with serial.Serial(a.port, 115200, timeout=0.1, exclusive=True) as s:
                    while time.monotonic() < end:
                        b = s.read(4096)
                        if b:
                            raw.write(b)
                            raw.flush()
                            dp.stdin.write(b)
            except (serial.SerialException, OSError):
                time.sleep(0.2)
        dp.stdin.close()

    threading.Thread(target=pump, daemon=True).start()

    def out(line):
        line = f"{now()} {line}"
        print(line, flush=True)
        log.write(line + "\n")

    out(f"listening on {a.port} ({a.elf}); one line per second with an audible-class change")
    prev = None
    fprev = None
    seen, last_beat = 0, time.monotonic()
    for line in iter(dp.stdout.readline, b""):
        text = line.decode("utf-8", "replace")
        m = CORR.search(text)
        if m:
            b = bytes(int(x) for x in m.group(1).split(","))
            if len(b) == 20:
                ms, w0, w1 = struct.unpack("<III", b[:12])
                out(f"  BCH correction at pack uptime {ms / 1000:.1f} s (record {w0:#010x} {w1:#010x})")
            continue
        m = FRAME.search(text)
        if m:
            b = bytes(int(x) for x in m.group(1).split(","))
            if len(b) == 72:
                w = struct.unpack("<18I", b)
                if w[0] == 0x4652_0001:
                    radios = (w[2:10], w[10:18])
                    if fprev is not None and w[1] >= fprev[0]:
                        ev = []
                        for r, (now_r, was_r) in enumerate(zip(radios, fprev[1])):
                            for k, label in enumerate(F_NAMES):
                                if now_r[k] < was_r[k]:
                                    continue
                                d = now_r[k] - was_r[k]
                                if d:
                                    ev.append(f"radio {'AB'[r]} +{d} {label}")
                        if ev:
                            out(f"pack {w[1] / 1000:.0f} s framing: " + ", ".join(ev))
                    elif fprev is None:
                        out(f"pack {w[1] / 1000:.0f} s framing totals: " + "; ".join(
                            f"radio {'AB'[r]}: " + ", ".join(f"{v} {n}" for v, n in zip(radios[r], F_NAMES))
                            for r in range(2)))
                    fprev = (w[1], radios)
            continue
        m = RECORD.search(text)
        if not m:
            if "panicked" in text or "ERROR" in text or "reboot" in text.lower():
                out("  pack: " + text.strip()[:200])
            continue
        b = bytes(int(x) for x in m.group(1).split(","))
        if len(b) != 84:
            continue
        w = struct.unpack("<21I", b)
        if w[0] != 0x5354_0007:
            continue
        r = {k: w[i] for k, i in W.items()}
        # the pack's first 3 s (ten records a second while it starts) can carry words it has not
        # set yet (a 2026-10-25 capture: 39416 DAC stalls at 1.8 s, 0 after): the baseline is the
        # first record from 3 s on
        if r["uptime"] < 3000:
            continue
        r["skips"], r["resyncs"] = r["skips_resyncs"] >> 16, r["skips_resyncs"] & 0xFFFF
        r["step_frames"] = r["trim"] >> 16
        r["dac_stalls"] = r["ks_stalls"] & 0xFFFF
        if prev is not None and r["uptime"] < prev["uptime"]:
            out(f"  pack restarted (uptime {r['uptime'] / 1000:.1f} s)")
            prev = None
        ev = []
        if r["misses"]:
            ev.append(f"{r['misses']} DAC-queue misses")
        if prev is not None:
            for k, label in (("fixed", "BCH-corrected bits"), ("concealed", "concealed blocks"),
                             ("lost", "lost blocks"), ("bad_tag", "bad tags"), ("skips", "playout skips"),
                             ("resyncs", "playout resyncs"), ("step_frames", "start-step frames"),
                             ("plc_onsets", "output-PLC loss onsets"), ("dac_stalls", "DAC stalls")):
                # cumulative counters: one that went back is a value the pack had not set yet
                # (the first records after boot carry such words), not a wrap
                if r[k] < prev[k]:
                    ev.append(f"{label} back from {prev[k]} to {r[k]} (not counted)")
                    continue
                d = r[k] - prev[k]
                if d:
                    ev.append(f"+{d} {label}")
        if ev:
            out(f"pack {r['uptime'] / 1000:.0f} s: " + ", ".join(ev))
        if prev is None:
            out(f"pack {r['uptime'] / 1000:.0f} s: totals so far: {r['fixed']} BCH-corrected bits, "
                f"{r['concealed']} concealed, {r['lost']} lost, {r['bad_tag']} bad tags, {r['skips']} skips, "
                f"{r['resyncs']} resyncs, {r['plc_onsets']} PLC onsets, {r['dac_stalls']} DAC stalls")
        seen += 1
        if time.monotonic() - last_beat >= 600:
            out(f"  (alive: {seen} records in the last {time.monotonic() - last_beat:.0f} s)")
            seen, last_beat = 0, time.monotonic()
        prev = r


if __name__ == "__main__":
    sys.exit(main())
