#!/usr/bin/env python3
"""Count what the BCH link modes' block paths execute per 333 us block, per-mix codewords
against the one-codeword lab variants (`docs/link/one_codeword.md`), without a board.

Runs `linkcount` (src/main.rs, built by build.sh for the M7 or the M33 with the bench image's
profile) in unicorn, call by call, and counts every executed instruction, with m7count.py's
in-order M7 model cycles (no dual issue, no branch costs; calibrated on the codec encoder only:
an estimate, not a measurement).  Mean and worst over the blocks.

Rack: `pack_block` (descriptor, groups, tag, BCH parity, keystream) on random group bits.
Pack: `check_block` on the unmasked block (every codeword, then the tag), clean and with random
bit errors over the whole block at each BER; `check_pair` (diversity) on two copies with
independent errors at each BER.

usage: linkcount.py ELF [--cpu m7|m33] [--blocks N] [--modes a,b,..] [--layouts 0,1] [--top N]
"""
import argparse, collections, os, random, sys

import numpy as np
from unicorn import UC_HOOK_CODE
from unicorn.arm_const import UC_CPU_ARM_CORTEX_M7, UC_CPU_ARM_CORTEX_M33

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from m7count import Emu, cost, demangle, BUF  # noqa: E402

MODES = ["standard", "standard_1cw", "standard_1cw_s", "standard_1cw_t4", "clear", "clear_1cw", "clear_1cw_s",
         "range", "range_1cw", "range_1cw_s", "direct", "direct_1cw", "direct_1cw_s", "direct_1cw_f", "range_1cw_f",
         "standard_1cw_p36", "high_quality", "standard_all", "standard_all_s", "max_quality", "standard_all_t2"]
LAYOUTS = ["2 stereo", "4 mono", "4 stereo", "8 mono", "3 stereo", "6 mono", "1 stereo", "1 mono", "2 mono"]
BLK = BUF + 0x200
BLK2 = BUF + 0x300  # blocks up to 80 bytes


class Counter:
    def __init__(self, elf, cpu):
        self.e = Emu(elf, cpu)
        try:  # DWT CYCCNT (osrf-audio's cyc() probes) and the SCS
            self.e.uc.mem_map(0xE000_0000, 0xE000)
        except Exception:
            pass
        self.outside = 0
        self.e.uc.hook_add(UC_HOOK_CODE, self._out, begin=0x2000_0000, end=0x2080_0000)

    def _out(self, uc, addr, size, _):
        self.outside += 1

    def call(self, name, *args):
        self.e.counts.clear()
        r = self.e.call(name, *args)
        if self.outside:
            sys.exit(f"{name}: {self.outside} instructions ran from RAM, outside the counted code map")
        ins = sum(self.e.counts.values())
        cyc = sum(c * cost(self.e.insn[a]) for a, c in self.e.counts.items() if a in self.e.insn)
        return r, ins, cyc, collections.Counter(self.e.counts)

    def by_func(self, counts):
        out = collections.Counter()
        for a, c in counts.items():
            out[self.e.func_of(a)] += c * cost(self.e.insn[a]) if a in self.e.insn else c
        return out


class Stat:
    def __init__(self):
        self.cyc = []
        self.funcs = collections.Counter()

    def add(self, cyc, funcs=None):
        self.cyc.append(cyc)
        if funcs:
            self.funcs.update(funcs)

    def mean(self):
        return float(np.mean(self.cyc))

    def max(self):
        return float(np.max(self.cyc))


def flip(buf, bits):
    for b in bits:
        buf[b >> 3] ^= 1 << (7 - (b & 7))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("elf")
    ap.add_argument("--cpu", default="m7", choices=["m7", "m33"])
    ap.add_argument("--blocks", type=int, default=300)
    ap.add_argument("--modes", default=",".join(MODES))
    ap.add_argument("--layouts", default="0,1")
    ap.add_argument("--bers", default="1e-3,3e-3,1e-2")
    ap.add_argument("--top", type=int, default=0)
    args = ap.parse_args()
    cpu = UC_CPU_ARM_CORTEX_M7 if args.cpu == "m7" else UC_CPU_ARM_CORTEX_M33
    bers = [float(b) for b in args.bers.split(",") if b]
    print(f"{args.cpu}: model cycles a block, mean (max) over {args.blocks} blocks")
    hdr = f"{'mode':16s} {'layout':9s} {'bytes':>5s} {'pack_block':>14s} {'check clean':>14s}"
    for b in bers:
        hdr += f" {'check ' + format(b, '.0e'):>14s}"
    for b in bers:
        hdr += f" {'pair ' + format(b, '.0e'):>14s}"
    print(hdr)
    for mode in args.modes.split(","):
        mi = MODES.index(mode)
        for li in [int(x) for x in args.layouts.split(",")]:
            rng = random.Random(1)
            c = Counter(args.elf, cpu)
            n = c.call("lc_init", mi, li)[0]
            if not n:
                print(f"{mode:16s} {LAYOUTS[li]:9s}  (no plan)")
                continue
            st_pack = Stat()
            blocks = []
            for b in range(args.blocks):
                c.call("lc_encode", b)
                r, i, y, cn = c.call("lc_pack", b, BLK)
                st_pack.add(y, c.by_func(cn) if args.top else None)
                blocks.append(bytes(c.e.uc.mem_read(BLK, n)))
            # unmasked blocks: the check takes them so
            plain = []
            for b in range(args.blocks):
                c.e.uc.mem_write(BLK, blocks[b])
                c.call("lc_unmask", b, BLK, n)
                plain.append(bytes(c.e.uc.mem_read(BLK, n)))
            row = f"{mode:16s} {LAYOUTS[li]:9s} {n:5d} {st_pack.mean():7.0f} ({st_pack.max():5.0f})"
            checks = []
            for ber in [0.0] + bers:
                st = Stat()
                outc = collections.Counter()
                for b in range(args.blocks):
                    buf = bytearray(plain[b])
                    flip(buf, [k for k in range(n * 8) if rng.random() < ber])
                    c.e.uc.mem_write(BLK, bytes(buf))
                    r, i, y, cn = c.call("lc_check", b, BLK, n)
                    st.add(y, c.by_func(cn) if args.top else None)
                    outc["ok" if r & 1 else ("unc" if r & 2 else "tag")] += 1
                row += f" {st.mean():7.0f} ({st.max():5.0f})"
                checks.append((ber, st, outc))
            pairs = []
            for ber in bers:
                st = Stat()
                for b in range(args.blocks):
                    a, bb = bytearray(plain[b]), bytearray(plain[b])
                    flip(a, [k for k in range(n * 8) if rng.random() < ber])
                    flip(bb, [k for k in range(n * 8) if rng.random() < ber])
                    if a == bb:
                        flip(bb, [rng.randrange(n * 8)])
                    c.e.uc.mem_write(BLK, bytes(a))
                    c.e.uc.mem_write(BLK2, bytes(bb))
                    r, i, y, cn = c.call("lc_pair", b, BLK, BLK2, n)
                    st.add(y, c.by_func(cn) if args.top else None)
                row += f" {st.mean():7.0f} ({st.max():5.0f})"
                pairs.append((ber, st))
            print(row, flush=True)
            if args.top:
                dm = demangle(list(st_pack.funcs))
                print("    pack_block:")
                for f, y in st_pack.funcs.most_common(args.top):
                    print(f"      {y / args.blocks:8.0f} cyc  {dm[f][:100]}")
                for ber, st, outc in checks:
                    dm = demangle(list(st.funcs))
                    print(f"    check_block at BER {ber:g} ({dict(outc)}):")
                    for f, y in st.funcs.most_common(args.top):
                        print(f"      {y / args.blocks:8.0f} cyc  {dm[f][:100]}")
                for ber, st in pairs:
                    dm = demangle(list(st.funcs))
                    print(f"    check_pair at BER {ber:g}:")
                    for f, y in st.funcs.most_common(args.top):
                        print(f"      {y / args.blocks:8.0f} cyc  {dm[f][:100]}")


if __name__ == "__main__":
    main()
