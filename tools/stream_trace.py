#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Decode the pack's frozen streaming trace (OSRF_PACK_TRACE_AT=slack) from a probe-rs log.

    tools/stream_trace.py pack.log [--mhz 200]

Each capture is 16 `T[...]` records of 8 events (see trace_print_task in
profiles/pico2_audio_app): times are printed in us from the capture's oldest event, with the
event kind's name (runtime/audio stream_ev call sites; 12/13 codec bus write, 20 RSSI probe,
21 stats record, 22 walk dump).
"""
import argparse
import re
import struct
from collections import defaultdict

KINDS = {
    1: "arrive part", 2: "arrive whole", 3: "on_block part", 4: "on_block", 5: "stream groups",
    6: "take", 7: "FREEZE", 8: "slot replaced", 9: "take begun", 10: "yield radio",
    11: "yield back", 12: "bus write", 13: "bus done", 14: "stream held", 15: "push",
    16: "push queued", 17: "dac due", 18: "TIMING MISS", 20: "rssi probe", 21: "stats record",
    22: "walk dump",
}
RECORD = re.compile(r"T\[([0-9, ]+)\]")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("log")
    ap.add_argument("--mhz", type=int, default=200)
    a = ap.parse_args()
    caps = defaultdict(dict)
    for line in open(a.log, errors="ignore"):
        m = RECORD.search(line)
        if not m:
            continue
        b = bytes(int(x) for x in m.group(1).split(","))
        if len(b) != 4 + 8 * 16:
            continue
        caps[b[0]][b[1]] = [struct.unpack_from("<4I", b, 4 + k * 16) for k in range(8)]
    for c in sorted(caps):
        recs = caps[c]
        ev = [e for r in sorted(recs) for e in recs[r]]
        print(f"capture {c}: {len(recs)} of 16 records")
        if not ev:
            continue
        c0 = ev[0][0]
        for cyc, kd, period, cs in ev:
            if kd == 0 and period == 0:
                continue
            kind, detail = kd >> 24, kd & 0xFFFFFF
            print(f"  {((cyc - c0) & 0xFFFFFFFF) / a.mhz:9.1f} us  {KINDS.get(kind, kind):>13}  period {period % 3000:4}  detail {detail}  cursor {cs >> 16} stream {cs & 0xFFFF}")


if __name__ == "__main__":
    main()
