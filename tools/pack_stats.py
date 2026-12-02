#!/usr/bin/env python3
"""Decode the Pico 2 / Teensy pack's binary bench stats records from a probe-rs log.

The pack sends fixed-size records as `S[b0, b1, ...]` (defmt `{=[u8]}`), normally once
a second. Versions 1/2 use sixteen little-endian u32 words (64 bytes), laid out in
`profiles/pico2_audio_app/src/main.rs` (Teensy: profiles/teensy41_audio_app/src/pack.rs).
Version 3
sends ten a second for the first 3 s; version 4 adds two words (72 bytes): late groups and part
takes since the last record; version 5 two more (80 bytes): the on-chip read-back of the I2S
data line (OSRF_PACK_OUT_CHECK), spikes per channel, framing slips and words checked.
Version 6 adds word 20 (84 bytes): keystreams-on-demand and DAC stalls. Teensy version 7
reuses words 18/19 for cumulative output-PLC loss onsets and wholly/partly concealed blocks;
Pico version 6 retains I2S read-back. See docs/pack_stats.md.

    tools/pack_stats.py /tmp/pack.log            one row per record
    tools/pack_stats.py /tmp/pack.log --every 20 sums / extremes per 20 records
"""
import argparse
import re
import struct
import sys

FIELDS = [
    "magic", "uptime_ms", "air_mean_us", "air_min_us", "air_max_us", "misses",
    "worst_slack_us", "late_started", "trim_ppm", "decoded", "concealed", "lost",
    "bad_tag", "fixed_bits", "skips_resyncs", "cost_trims",
]
SIGNED = {"worst_slack_us"}
MAGICS = (0x5354_0001, 0x5354_0002, 0x5354_0003, 0x5354_0004, 0x5354_0005, 0x5354_0006, 0x5354_0007)
RECORD = re.compile(r"S\[([0-9, ]+)\]")


def records(lines):
    for line in lines:
        m = RECORD.search(line)
        if not m:
            continue
        b = bytes(int(x) for x in m.group(1).split(","))
        if len(b) not in (64, 72, 80, 84):
            continue
        words = struct.unpack(f"<{len(b) // 4}I", b)
        if words[0] == 0x5354_0007 and len(words) != 21:
            continue
        r = dict(zip(FIELDS, words))
        r["late_groups"], r["part_takes"] = (words[16], words[17]) if len(words) > 16 else (0, 0)
        # v7 Teensy replaces the older Pico I2S read-back words. Missing PLC telemetry
        # is None, not zero: older records cannot establish that output PLC never ran.
        plc = r["magic"] == 0x5354_0007
        r["plc_loss_onsets"], r["plc_lost_blocks"] = (words[18], words[19]) if plc else (None, None)
        r["out_spikes_l"], r["out_spikes_r"] = (words[18] >> 16, words[18] & 0xFFFF) if not plc and len(words) > 18 else (0, 0)
        r["out_slips"], r["out_words"] = (words[19] >> 16, (words[19] & 0xFFFF) * 100) if not plc and len(words) > 19 else (0, 0)
        # version 6: keystreams made on demand; the DAC's PIO TX stalls so far
        r["ks_on_demand"], r["dac_stalls"] = (words[20] >> 16, words[20] & 0xFFFF) if len(words) > 20 else (0, 0)
        if r["magic"] not in MAGICS:
            continue
        r["step_frames"] = 0
        if r["magic"] >= 0x5354_0003:
            # version 3: the start steps' frames so far share the trim's word (i16 below)
            r["step_frames"], r["trim_ppm"] = r["trim_ppm"] >> 16, r["trim_ppm"] & 0xFFFF
            if r["trim_ppm"] >= 1 << 15:
                r["trim_ppm"] -= 1 << 16
        elif r["trim_ppm"] >= 1 << 31:
            r["trim_ppm"] -= 1 << 32
        for k in SIGNED:
            if r[k] >= 1 << 31:
                r[k] -= 1 << 32
        r["skips"], r["resyncs"] = r["skips_resyncs"] >> 16, r["skips_resyncs"] & 0xFFFF
        if r["magic"] == 0x5354_0001:
            r["last_cost_us"], r["trim_writes"] = r["cost_trims"], 0
        else:
            # version 2: the record's cost (us) and the PLL trim writes so far share a word
            r["last_cost_us"], r["trim_writes"] = r["cost_trims"] >> 16, r["cost_trims"] & 0xFFFF
        yield r


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("log")
    ap.add_argument("--every", type=int, default=1, help="records per output row")
    a = ap.parse_args()
    rs = list(records(open(a.log, errors="ignore")))
    if not rs:
        sys.exit("no stats records in the log")
    print("   t s  air mean  min..max   misses  worst slack  late  late-grp  part  trim  cost us  (cumulative: concealed lost bad tag fixed skips resyncs trim-writes step-frames); PLC totals: loss-onsets concealed-blocks (when available)")
    # rows of `every` seconds (a version 3 start sends ten records a second for 3 s)
    rows, cur = [], []
    for r in rs:
        if cur and (r["uptime_ms"] - 1) // (1000 * a.every) != (cur[0]["uptime_ms"] - 1) // (1000 * a.every) and r["uptime_ms"] > 3000:
            rows.append(cur)
            cur = []
        cur.append(r)
        if r["uptime_ms"] <= 3000:
            rows.append(cur)
            cur = []
    if cur:
        rows.append(cur)
    for w in rows:
        last = w[-1]
        air = [r for r in w if r["air_mean_us"]]
        mean = sum(r["air_mean_us"] for r in air) // len(air) if air else 0
        lo = min((r["air_min_us"] for r in air), default=0)
        hi = max((r["air_max_us"] for r in air), default=0)
        plc = f"; PLC totals: {last['plc_loss_onsets']} {last['plc_lost_blocks']}" if last['plc_loss_onsets'] is not None else ""
        print(f"{last['uptime_ms'] / 1000:6.1f}  {mean:8d}  {lo:4d}..{hi:<5d} {sum(r['misses'] for r in w):6d}  "
              f"{min(r['worst_slack_us'] for r in w):11d}  {sum(r['late_started'] for r in w):4d}  {sum(r['late_groups'] for r in w):8d}  {sum(r['part_takes'] for r in w):4d}  {last['trim_ppm']:+4d}  "
              f"{max(r['last_cost_us'] for r in w):7d}  ({last['concealed']} {last['lost']} {last['bad_tag']} {last['fixed_bits']} {last['skips']} {last['resyncs']} {last['trim_writes']} {last['step_frames']}){plc}")


if __name__ == "__main__":
    main()
