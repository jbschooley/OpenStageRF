#!/usr/bin/env python3
"""Count what the fixed-point encoder executes per block on a Cortex-M7, without a board.

Runs the thumbv7em build of `m7count` (src/main.rs: the codec as the RT1176 bench image builds
it) in unicorn over a WAV excerpt, block by block as the bench times it (side info, resync
field, four groups through `&mut dyn Encoder`), and counts every executed instruction by
address.  Reported per block: instructions, and "model cycles" from an in-order M7 cost model
(below), split by function (and by source line ranges or per instruction on request).  The
encoder's output bits are hashed, to compare builds (the f32 shaping is the same IEEE
arithmetic on the host and the M7: no fused multiply-adds).

The model: an issue cost by instruction (1; multi-register transfers by count; divides 6/14)
plus the stall of an operand produced by one of the three instructions before it in the
straight-line code (result latencies: loads 2, multiplies 2, FP add/multiply/convert 3, FP
multiply-accumulate 6, FPSCR flags to VMRS 2; back-to-back SMLALs on one accumulator 0).  No
dual issue, no branch costs.  Calibrated against the board (CAPACITY.md §6, the first `_ns`
build and `standard` on the RT1176 bench): an estimate, not a measurement.

usage: m7count.py ELF WAV PRESET[:shaped[:overrides]] [PRESET...] [--blocks N] [--skip S] [--lines]
  PRESET:1 builds the noise-shaped encoder (SubbandAdpcmNsFx), PRESET or PRESET:0 the plain one;
  overrides (comma-separated, codec-lab's letters): O<order> U<hop> C<batch stride> Y (channel
  A only) N<band 0 γ> T<band 0 tilt> I (integer feedback), e.g. sb372hf_a_ns:1:O2,U64,C2,I
"""
import argparse, bisect, collections, hashlib, struct, sys, wave

import numpy as np
from capstone import Cs, CS_ARCH_ARM, CS_MODE_THUMB, CS_MODE_MCLASS
from elftools.elf.elffile import ELFFile
from unicorn import Uc, UC_ARCH_ARM, UC_MODE_THUMB, UC_MODE_MCLASS, UC_HOOK_CODE
from unicorn.arm_const import *

STACK_TOP = 0x2080_0000
BUF = 0x2070_0000          # pcm (32 words) then out (12 words)
RET = 0x000F_FF00           # a halt address in the code map

# --- the cost model: cycles by mnemonic (Cortex-M7 TRM issue costs, single-issue, no stalls
# except the long FP and divide ops); push/pop/ldm/stm by register count
FP_LONG = {"vdiv.f32": 14, "vsqrt.f32": 14}
INT_DIV = {"sdiv": 6, "udiv": 6}


def issue(insn):
    m = insn.mnemonic.split(".")[0] if not insn.mnemonic.startswith("v") else insn.mnemonic
    if insn.mnemonic in FP_LONG:
        return FP_LONG[insn.mnemonic]
    if m in INT_DIV:
        return INT_DIV[m]
    if m in ("push", "pop", "ldm", "stm", "ldmia", "stmdb", "stmia", "ldmdb", "vpush", "vpop"):
        n = insn.op_str.count(",") + 1
        if "-" in insn.op_str:  # {d8-d10}
            n = 3
        return 1 + (n + 1) // 2
    return 1


def latency(insn):
    m = insn.mnemonic
    b = m.split(".")[0]
    if b.startswith(("ldr", "ldm", "pop")) or b in ("vldr", "vldm", "vpop", "vldmia"):
        return 2
    if b in ("mul", "muls", "mla", "mls", "smull", "umull", "smlal", "umlal", "smmul", "smmla", "smlad",
             "smlald", "smulbb", "smulbt", "smultb", "smultt", "smlabb", "smulwb", "smulwt", "smlawb"):
        return 2
    if m.startswith(("vmla", "vmls", "vnmla", "vnmls")):
        return 6
    if b in ("vadd", "vsub", "vmul", "vnmul", "vcvt", "vcvtr"):
        return 3
    if b == "vcmp" or b == "vcmpe":
        return 2
    if b == "vmov" and insn.op_str.split(",")[0].strip().startswith("r"):
        return 2  # FP register to core register
    return 1


def regs(insn):
    """(read, written) register names, D registers as their two S halves."""
    try:
        r, w = insn.regs_access()
    except Exception:
        return set(), set()

    def norm(ids):
        out = set()
        for i in ids:
            n = insn.reg_name(i)
            if n is None:
                continue
            if n.startswith("d") and n[1:].isdigit():
                k = int(n[1:])
                out |= {f"s{2 * k}", f"s{2 * k + 1}"}
            else:
                out.add(n)
        return out
    return norm(r), norm(w)


def costs(insns):
    """Model cycles of each instruction in address order within one function: issue cost plus
    the stall waiting for an operand from the three before it (no branch in between)."""
    out = {}
    info = [(i, regs(i)) for i in insns]
    for idx, (i, (rd, _)) in enumerate(info):
        stall = 0
        for back in (1, 2, 3):
            j = idx - back
            if j < 0:
                break
            pj, (prd, pwr) = info[j]
            if pj.mnemonic.startswith(("b", "cb", "tb", "pop", "ldm")) and "pc" in pj.op_str + pj.mnemonic or pj.mnemonic in ("b", "bl", "blx", "bx", "b.w", "cbz", "cbnz", "tbb", "tbh") or pj.mnemonic.startswith("b") and pj.mnemonic not in ("bic", "bics", "bfi", "bfc"):
                break
            dep = rd & (pwr - {"pc", "sp"})
            if not dep:
                continue
            lat = latency(pj)
            if pj.mnemonic.startswith(("smlal", "umlal")) and i.mnemonic.startswith(("smlal", "umlal")) and dep <= (prd & pwr):
                lat = 1  # accumulator forwarding
            stall = max(stall, lat - back)
        out[i.address] = issue(i) + stall
    return out


def cost(insn):
    return COST.get(insn.address, issue(insn))


COST = {}


def read_wav(path):
    with wave.open(path) as w:
        ch, sw, n = w.getnchannels(), w.getsampwidth(), w.getnframes()
        raw = w.readframes(n)
    if sw == 2:
        a = np.frombuffer(raw, "<i2").astype(np.int32) << 8
    elif sw == 3:
        b = np.frombuffer(raw, np.uint8).reshape(-1, 3).astype(np.int32)
        a = (b[:, 0] | (b[:, 1] << 8) | (b[:, 2] << 16))
        a = np.where(a >= 1 << 23, a - (1 << 24), a)
    elif sw == 4:
        a = np.frombuffer(raw, "<i4") >> 8
    else:
        sys.exit("unsupported sample width")
    a = a.reshape(-1, ch)
    return a[:, 0], a[:, ch - 1]


class Emu:
    def __init__(self, elf, cpu=UC_CPU_ARM_CORTEX_M7):
        self.uc = Uc(UC_ARCH_ARM, UC_MODE_THUMB | UC_MODE_MCLASS)
        try:
            self.uc.ctl_set_cpu_model(cpu)
        except Exception:
            pass
        self.uc.mem_map(0, 0x10_0000)
        self.uc.mem_map(0x2000_0000, 0x80_0000)
        self.syms = {}
        funcs = []
        with open(elf, "rb") as f:
            e = ELFFile(f)
            for seg in e.iter_segments():
                if seg["p_type"] == "PT_LOAD" and seg["p_filesz"]:
                    self.uc.mem_write(seg["p_paddr"], seg.data())
            for s in e.get_section_by_name(".symtab").iter_symbols():
                if s["st_info"]["type"] == "STT_FUNC" and s["st_size"]:
                    a = s["st_value"] & ~1
                    funcs.append((a, a + s["st_size"], s.name))
                if s.name:
                    self.syms[s.name] = s["st_value"]
            self.lines = self._lines(e)
            text = e.get_section_by_name(".text")
            self.text_addr, self.text = text["sh_addr"], text.data()
        funcs.sort()
        self.funcs = funcs
        self.fstarts = [f[0] for f in funcs]
        self.uc.mem_write(RET, b"\x00\xbe" * 4)  # bkpt
        # FPU on (CPACR CP10/CP11 full access)
        try:
            self.uc.reg_write(UC_ARM_REG_C1_C0_2, 0xF << 20)
        except Exception:
            pass
        try:
            self.uc.mem_map(0xE000_E000, 0x1000)
        except Exception:
            pass
        self.uc.reg_write(UC_ARM_REG_FPSCR, 0) if hasattr(sys.modules[__name__], "UC_ARM_REG_FPSCR") else None
        self.counts = collections.Counter()
        self.uc.hook_add(UC_HOOK_CODE, self._hook, begin=0, end=0x10_0000)
        cs = Cs(CS_ARCH_ARM, CS_MODE_THUMB | CS_MODE_MCLASS)
        cs.skipdata = True
        cs.detail = True
        self.insn = {}
        for a0, a1, _ in funcs:  # function by function: literal pools between them
            o = a0 - self.text_addr
            fi = list(cs.disasm(self.text[o:o + (a1 - a0)], a0))
            for i in fi:
                self.insn[i.address] = i
            COST.update(costs(fi))

    def _lines(self, e):
        """address -> (file basename, line) from DWARF, for the shaper's breakdown."""
        out = []
        if not e.has_dwarf_info():
            return out
        d = e.get_dwarf_info()
        for cu in d.iter_CUs():
            lp = d.line_program_for_CU(cu)
            if lp is None:
                continue
            fe = lp["file_entry"]
            ver = lp.header["version"]
            prev = None
            for ent in lp.get_entries():
                st = ent.state
                if st is None:
                    continue
                if prev is not None and not prev.end_sequence:
                    idx = prev.file - (0 if ver >= 5 else 1)
                    name = fe[idx].name.decode() if 0 <= idx < len(fe) else "?"
                    out.append((prev.address, st.address, name, prev.line))
                prev = st
        out.sort()
        return out

    def _hook(self, uc, addr, size, _):
        self.counts[addr] += 1

    def func_of(self, a):
        i = bisect.bisect_right(self.fstarts, a) - 1
        if i >= 0 and self.funcs[i][0] <= a < self.funcs[i][1]:
            return self.funcs[i][2]
        return "?"

    def call(self, name, *args):
        uc = self.uc
        for r, v in zip((UC_ARM_REG_R0, UC_ARM_REG_R1, UC_ARM_REG_R2, UC_ARM_REG_R3), args):
            uc.reg_write(r, v & 0xFFFF_FFFF)
        uc.reg_write(UC_ARM_REG_SP, STACK_TOP)
        uc.reg_write(UC_ARM_REG_LR, RET | 1)
        uc.emu_start(self.syms[name] | 1, RET)
        return uc.reg_read(UC_ARM_REG_R0)


def demangle(names):
    """Legacy Rust symbols through c++filt (hash suffix dropped); unchanged if it is missing."""
    import shutil, subprocess
    tool = shutil.which("arm-none-eabi-c++filt") or shutil.which("c++filt")
    if not tool:
        return {n: n for n in names}
    out = subprocess.run([tool], input="\n".join(names), capture_output=True, text=True).stdout.split("\n")
    return {n: (o.rsplit("::h", 1)[0] if o else n) for n, o in zip(names, out)}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("elf")
    ap.add_argument("wav")
    ap.add_argument("presets", nargs="+")
    ap.add_argument("--blocks", type=int, default=1500)
    ap.add_argument("--skip", type=float, default=5.0, help="seconds into the excerpt to start")
    ap.add_argument("--warm", type=int, default=100, help="blocks run before counting")
    ap.add_argument("--lines", action="store_true", help="cycles by source line")
    ap.add_argument("--dump", default="", help="disassembly of the functions whose (mangled) name contains this, with executions per block")
    ap.add_argument("--top", type=int, default=12)
    ap.add_argument("--cpu", choices=("m7", "m33"), default="m7",
                    help="the emulated core (m33: build for thumbv8m.main; the cycle model is the M7's, use the instruction count)")
    ap.add_argument("--selftest", action="store_true", help="run the codec's DSP self-test (assembly against portable) first")
    ap.add_argument("--decode", action="store_true",
                    help="also decode each block (m7_decode, the pack's path) and count it separately")
    ap.add_argument("--worst", action="store_true",
                    help="also report the worst block's model cycles (and which block) for encode and decode")
    ap.add_argument("--in", dest="infn", default="SubbandAdpcmNsFx", help="--buckets only in functions whose name contains this")
    ap.add_argument("--buckets", default="",
                    help="name=FILE:a-b[+c-d],... : cycles by source line ranges, in functions matching --in (a core-library or "
                         "line-0 instruction counts to the nearest FILE line before it in its function)")
    args = ap.parse_args()
    l, r = read_wav(args.wav)
    s0 = int(args.skip * 48000) // 16 * 16
    for p in args.presets:
        name, _, rest = p.partition(":")
        shaped, _, ovs = rest.partition(":")
        ov = [0xFFFF_FFFF] * 7
        for o in filter(None, ovs.split(",")):
            k, v = o[0], o[1:]
            if k in "OUC":
                ov["OUC".index(k)] = int(v)
            elif k == "Y":
                ov[3] = 1
            elif k == "I":
                ov[6] = 1
            elif k in "NT":
                ov[4 if k == "N" else 5] = struct.unpack("<I", struct.pack("<f", float(v)))[0]
            else:
                sys.exit(f"{p}: override {o}? (O order, U hop, C batches, Y channel A only, N γ, T tilt, I integer feedback)")
        from unicorn.arm_const import UC_CPU_ARM_CORTEX_M33
        emu = Emu(args.elf, UC_CPU_ARM_CORTEX_M33 if args.cpu == "m33" else UC_CPU_ARM_CORTEX_M7)
        nb = name.encode()
        emu.uc.mem_write(BUF + 0x1000, nb)
        emu.uc.mem_write(BUF + 0x1100, struct.pack("<7I", *ov))
        if args.selftest:
            st = emu.call("m7_selftest")
            print(f"== dsp self-test ({args.cpu}): {['FAIL', 'pass', 'not built'][st] if st < 3 else st}")
        kind = emu.call("m7_init", BUF + 0x1000, len(nb), int(shaped or 0), BUF + 0x1100)
        if not kind:
            sys.exit(f"{name}: no such preset")
        h = hashlib.sha1()
        hd = hashlib.sha1()
        enc_counts = emu.counts
        dec_counts = collections.Counter()
        total = args.warm + args.blocks
        worst = {"encode": (0, -1), "decode": (0, -1)}

        def run(phase, counts, b, *call):
            # with --worst: the block's own counts, costed, then added to the phase's
            if not args.worst:
                emu.counts = counts
                return emu.call(*call)
            emu.counts = collections.Counter()
            ret = emu.call(*call)
            if b >= args.warm:
                cyc = sum(c * cost(emu.insn[a]) for a, c in emu.counts.items() if a in emu.insn)
                if cyc > worst[phase][0]:
                    worst[phase] = (cyc, b - args.warm)
                counts.update(emu.counts)
            return ret

        for b in range(total):
            if b == args.warm:
                enc_counts.clear()
                dec_counts.clear()
            i = s0 + b * 16
            pcm = np.concatenate([l[i:i + 16], r[i:i + 16]]).astype("<i4")
            if len(pcm) < 32:
                break
            emu.uc.mem_write(BUF, pcm.tobytes())
            side_rs = run("encode", enc_counts, b, "m7_block", b, BUF, BUF + 128)
            h.update(emu.uc.mem_read(BUF + 128, 48))
            if args.decode:
                run("decode", dec_counts, b, "m7_decode", b, side_rs, BUF + 128, BUF + 256)
                hd.update(emu.uc.mem_read(BUF + 256, 128))
        if args.worst:
            for phase in ("encode", "decode") if args.decode else ("encode",):
                c, wb = worst[phase]
                print(f"== {p} {phase} ({args.cpu}): worst block {c:8.0f} model cycles (block {wb} of {args.blocks})")
        n = args.blocks
        phases = [("encode", enc_counts, h)] + ([("decode", dec_counts, hd)] if args.decode else [])
        for phase, counts, hh in phases:
            emu.counts = counts
            report(emu, args, p, phase, n, hh)


def report(emu, args, p, phase, n, h):
    if True:
        ins = sum(emu.counts.values())
        cyc = sum(c * cost(emu.insn[a]) for a, c in emu.counts.items() if a in emu.insn)
        byf = collections.Counter()
        byf_c = collections.Counter()
        for a, c in emu.counts.items():
            f = emu.func_of(a)
            byf[f] += c
            byf_c[f] += c * cost(emu.insn[a]) if a in emu.insn else c
        print(f"== {p} {phase} ({args.cpu}): {ins / n:8.0f} instructions, {cyc / n:8.0f} model cycles a block "
              f"({n} blocks from {args.skip:.1f} s; bits {h.hexdigest()[:12]})")
        dm = demangle(list(byf_c))
        for f, c in byf_c.most_common(args.top):
            print(f"   {c / n:8.0f} cyc {byf[f] / n:8.0f} ins  {dm[f][:110]}")
        if args.buckets:
            spec = []
            for item in args.buckets.split(","):
                bn, _, rng = item.partition("=")
                fn, _, rr = rng.partition(":")
                for part in rr.split("+"):
                    a, _, b = part.partition("-")
                    spec.append((bn, fn, int(a), int(b or a)))
            starts = [x[0] for x in emu.lines]
            src = {}
            for a in sorted(emu.insn):
                j = bisect.bisect_right(starts, a) - 1
                if j >= 0 and emu.lines[j][0] <= a < emu.lines[j][1]:
                    src[a] = (emu.lines[j][2].rsplit("/", 1)[-1], emu.lines[j][3])
            byb = collections.Counter()
            last = {}
            for a in sorted(emu.insn):
                f = emu.func_of(a)
                fl = src.get(a)
                files = {x[1] for x in spec}
                if fl and fl[0] in files and fl[1] != 0:
                    last[f] = fl
                else:
                    fl = last.get(f)
                c = emu.counts.get(a, 0)
                if not c:
                    continue
                key = "(rest)"
                if fl and args.infn in f:
                    for bn, fn, lo, hi in spec:
                        if fl[0] == fn and lo <= fl[1] <= hi:
                            key = bn
                            break
                if key == "(rest)" and f.startswith("__aeabi"):
                    key = f
                byb[key] += c * cost(emu.insn[a])
            for k, c in sorted(byb.items(), key=lambda kv: -kv[1]):
                print(f"   {c / n:8.1f} cyc  {k}")
        if args.dump:
            for a0, a1, fname in emu.funcs:
                if args.dump not in fname:
                    continue
                print(f"   -- {fname}")
                for a in sorted(x for x in emu.insn if a0 <= x < a1):
                    i = emu.insn[a]
                    c = emu.counts.get(a, 0) / n
                    print(f"   {c:7.2f}  {a:6x}  {i.mnemonic} {i.op_str}")
        if args.lines:
            starts = [x[0] for x in emu.lines]
            byl = collections.Counter()
            for a, c in emu.counts.items():
                j = bisect.bisect_right(starts, a) - 1
                key = "?"
                if j >= 0 and emu.lines[j][0] <= a < emu.lines[j][1]:
                    key = f"{emu.lines[j][2]}:{emu.lines[j][3]}"
                byl[key] += c * cost(emu.insn[a]) if a in emu.insn else c
            for k, c in byl.most_common(40):
                print(f"   {c / n:8.1f} cyc  {k}")


if __name__ == "__main__":
    main()
