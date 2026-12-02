#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Decode the pack's BCH correction records (`C[...]`, 12 or 20 bytes; osrf_audio::CORRECTIONS) from a
probe-rs log written with host timestamps (perl TS prefix), one line per corrected codeword.

    tools/pack_corrections.py pack.log [--blocks-per-s 3000]

Codeword positions are `gather`'s order: 0-7 descriptor, 8-15 tag, then the mix's protected
bits group by group (14 per group in standard stereo), then its parity.
"""
import argparse
import re
import struct
import time

REC = re.compile(r"C\[([0-9, ]+)\]")


def region(pos, prot=14, groups=4):
    if pos == 0xFFF:
        return "-"
    if pos < 8:
        return f"desc bit {pos}"
    if pos < 16:
        return f"tag bit {pos - 8}"
    p = pos - 16
    if p < prot * groups:
        return f"group {p // prot} prot bit {p % prot}"
    return f"parity bit {p - prot * groups}"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("log")
    ap.add_argument("--prot", type=int, default=14)
    a = ap.parse_args()
    for line in open(a.log, errors="ignore"):
        m = REC.search(line)
        if not m:
            continue
        b = bytes(int(x) for x in m.group(1).split(","))
        if len(b) not in (12, 20):
            continue
        up, period, w = struct.unpack_from("<III", b)
        bus = ""
        if len(b) == 20:
            d, ln = struct.unpack_from("<iI", b, 12)
            bus = f"  nearest trim write: {d:+d} us from its start ({ln} us long)" if d != 0x7FFFFFFF else "  no trim write yet"
        try:
            host = time.strftime("%H:%M:%S", time.localtime(float(line.split()[0])))
        except ValueError:
            host = "?"
        mix, k, p1, p2 = w >> 28, (w >> 24) & 0xF, (w >> 12) & 0xFFF, w & 0xFFF
        print(f"{host} up {up / 1000:9.1f} s  period {period:10d} (mod 3000 {period % 3000:4d}, mod 750 {period % 750:3d})  mix {mix}  {k} bit(s): {region(p1, a.prot)}; {region(p2, a.prot)}{bus}")


if __name__ == "__main__":
    main()
