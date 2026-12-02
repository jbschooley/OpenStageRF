#!/usr/bin/env python3
"""End-to-end latency through an audio chain, measured from the Mac.

Plays a train of short chirps to one output device and records another device's input in
the same duplex stream, then finds each chirp in the recording by cross-correlation.  The
Mac's own output and input latencies are in every number, so a chain is measured twice --
once through the path under test, once through a direct reference that differs only by
that path -- and the difference is the path:

    chain:   Mac -> bridge A (USB) -> rack -> radio -> pack -> car board B (USB) -> Mac
    direct:  Mac -> bridge A (USB) ----------------------------> car board B (USB) -> Mac

Both runs must use the same devices and the same teslaux builds on A and B, so the Mac's and
the boards' buffering cancel.  Run each a few times: the spread says how well they cancel.

    tools/latency_measure.py --out "TeslAux Bridge" --in "<car board name>" --label chain
    tools/latency_measure.py --list

Results are appended to tools/latency_results.csv (label, run time, median ms, spread ms,
chirps found).
"""
import argparse
import csv
import datetime
import os
import sys

import numpy as np
import sounddevice as sd

FS = 48_000


def chirp(n: int) -> np.ndarray:
    """A 2 ms linear chirp 300 Hz -> 12 kHz, Hann-windowed: a sharp correlation peak that
    survives the codec (all bands) and the high shelf."""
    t = np.arange(n) / FS
    f0, f1, dur = 300.0, 12_000.0, n / FS
    ph = 2 * np.pi * (f0 * t + (f1 - f0) / (2 * dur) * t * t)
    return (np.sin(ph) * np.hanning(n)).astype(np.float32)


def find_device(name: str, kind: str) -> int:
    """`name` is a substring of the device name, or `name#n` for the n-th match (1-based):
    two boards with the same firmware show up under the same name."""
    nth = 1
    if "#" in name:
        name, n = name.rsplit("#", 1)
        nth = int(n)
    seen = 0
    for i, d in enumerate(sd.query_devices()):
        ch = d["max_output_channels"] if kind == "out" else d["max_input_channels"]
        if name.lower() in d["name"].lower() and ch > 0:
            seen += 1
            if seen == nth:
                return i
    sys.exit(f"no {kind}put device matching {name!r} (#{nth}); try --list")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--out", help="output device name (substring)")
    ap.add_argument("--in", dest="inp", help="input device name (substring)")
    ap.add_argument("--label", default="run", help="what this run measures (chain, direct, ...)")
    ap.add_argument("--chirps", type=int, default=20)
    ap.add_argument("--spacing", type=float, default=0.25, help="seconds between chirps")
    ap.add_argument("--level", type=float, default=0.5, help="chirp peak, of full scale")
    ap.add_argument("--list", action="store_true")
    a = ap.parse_args()
    if a.list:
        print(sd.query_devices())
        return
    if not a.out or not a.inp:
        sys.exit("--out and --in are required (or --list)")
    out_dev, in_dev = find_device(a.out, "out"), find_device(a.inp, "in")
    in_ch = min(2, sd.query_devices(in_dev)["max_input_channels"])

    c = chirp(96)
    spacing = int(a.spacing * FS)
    lead = int(0.5 * FS)  # silence first: devices settle, streams line up
    sig = np.zeros(lead + spacing * (a.chirps + 2), dtype=np.float32)
    starts = [lead + k * spacing for k in range(a.chirps)]
    for s in starts:
        sig[s : s + len(c)] = c * a.level
    stereo = np.stack([sig, sig], axis=1)

    rec = sd.playrec(stereo, samplerate=FS, channels=in_ch, device=(in_dev, out_dev), dtype="float32", blocking=True)
    mono = rec.mean(axis=1)

    # each chirp: correlate the recording from its send time on, over a window short of the
    # next chirp (so a late one cannot be taken for the next)
    delays = []
    for s in starts:
        w = mono[s : s + spacing - 1]
        if len(w) < len(c):
            continue
        corr = np.correlate(w, c, mode="valid")
        k = int(np.argmax(np.abs(corr)))
        peak = abs(corr[k])
        noise = np.median(np.abs(corr)) + 1e-12
        if peak / noise < 8:  # no clear chirp: lost, or nothing connected
            continue
        # sub-sample: parabola through the peak and its neighbours
        if 0 < k < len(corr) - 1:
            y0, y1, y2 = abs(corr[k - 1]), peak, abs(corr[k + 1])
            den = y0 - 2 * y1 + y2
            k = k + (0.5 * (y0 - y2) / den if den != 0 else 0.0)
        delays.append(k / FS * 1000)

    if not delays:
        sys.exit("no chirps found in the recording: check the devices, the wiring and the level")
    d = np.array(delays)
    med, spread = float(np.median(d)), float(np.percentile(d, 90) - np.percentile(d, 10))
    print(f"{a.label}: {len(d)}/{a.chirps} chirps, median {med:.3f} ms, 10-90% spread {spread:.3f} ms, min {d.min():.3f} max {d.max():.3f}")
    path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "latency_results.csv")
    new = not os.path.exists(path)
    with open(path, "a", newline="") as f:
        w = csv.writer(f)
        if new:
            w.writerow(["label", "time", "out", "in", "median_ms", "spread_ms", "found", "sent"])
        w.writerow([a.label, datetime.datetime.now().isoformat(timespec="seconds"), a.out, a.inp, f"{med:.3f}", f"{spread:.3f}", len(d), a.chirps])


if __name__ == "__main__":
    main()
