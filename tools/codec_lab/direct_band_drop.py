#!/usr/bin/env python3
"""`direct` without 18-24 kHz: the options, scored (lab, 2026-10-16; docs/codec/direct_fast.md).

direct_band_drop.py OUT_DIR TRACK.wav [TRACK.wav ...] [--lab path/to/codec-lab] [--jobs N]

For every track, against today's `direct` (fb384_fx) and `standard` (sb372hf_a_fx):
  (a)  an encoder-only low-pass in front of fb384_fx (decoder unchanged): 4th-order Butterworth
       and 6th-order elliptic (0.1 dB, 60 dB) at 18 kHz, a 15-tap linear-phase FIR; and the
       pre-emphasis of both ends changed (fb384~e<α>_fx, a decoder change)
  (b)  one 12 kHz QMF split (the float two-band lab codec, tb384_{53,62}_{ld5,t8,t16}), plain
       and with the 18 kHz elliptic in front (the high band then codes 12-18 kHz only); fb384
       float alongside, the like-for-like reference
  (c)  coding at 36 or 40 kHz: linear-phase FIR resamplers at each end (several lengths), the
       full-band coder at the lower rate with 5/6 bits (36 kHz: 360/432 kb/s around 384) or
       4/5 bits (40 kHz: 320/400 kb/s)
Scores: masked NMR (masked_nmr.py: NMRtot, ADF, quiet-fifth NMRtot), against the reference
and, for (a), also against the filtered input (the coder's own noise).  Delay: the algorithmic
delay each option adds to today's direct (0 samples), from the filter design (group delay at
1 kHz for the IIR filters) or codec-lab's listing.  Writes OUT_DIR/results.json and a table.
"""
import json, os, subprocess, sys
from concurrent.futures import ProcessPoolExecutor

import numpy as np
from scipy import signal
from scipy.io import wavfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import masked_nmr as mn  # noqa: E402

FS = 48000


def read(p):
    return mn.read(p)  # float, stereo, full scale 1.0


def write(p, x):
    v = np.clip(np.round(x * 2**23), -(2**23), 2**23 - 1).astype(np.int32) << 8
    wavfile.write(p, FS, v)  # 32-bit integer; the rate may be a lie (the coder at 36/40 kHz)


def lab_run(lab, inp, codec, out):
    r = subprocess.run([lab, "run", inp, "--codec", codec, "--out", out], capture_output=True, text=True)
    if r.returncode:
        raise RuntimeError(f"{codec}: {r.stderr}")
    return r.stdout.strip()


def score(ref, out, align=False):
    if align:
        lag = mn.find_lag(ref, out)
        if lag > 0:
            out = out[lag:]
        elif lag < 0:
            out = np.concatenate([np.zeros((-lag, 2)), out])
    m = mn.metrics(ref, out)
    return dict(nmr=m["nmr_tot"], adf=m["adf"], quiet=m["quiet_nmr_tot"])


# --- (a) filters
def lp_filters():
    f = {}
    f["butter4_18k"] = ("sos", signal.butter(4, 18000, fs=FS, output="sos"))
    f["ellip6_18k"] = ("sos", signal.ellip(6, 0.1, 60, 18000, fs=FS, output="sos"))
    f["fir15_19k"] = ("fir", signal.firwin(15, 19000, fs=FS, window=("kaiser", 5.0)))
    return f


def gd_us(kind, h, f=1000.0):
    if kind == "fir":
        return (len(h) - 1) / 2 / FS * 1e6
    w, gd = signal.group_delay(signal.sos2tf(h), w=[f], fs=FS)
    return float(gd[0]) / FS * 1e6


def apply(kind, h, x):
    if kind == "fir":
        d = (len(h) - 1) // 2
        y = signal.lfilter(h, 1.0, x, axis=0)
        return y  # delayed by d samples (aligned when scored)
    return signal.sosfilt(h, x, axis=0)


# --- (c) resampling
def resampler(up, down, ntaps, minphase=False):
    """Linear-phase Kaiser FIR at the common rate (48 kHz * up), cutoff 0.95 x the lower rate's
    Nyquist; `minphase`: its minimum-phase version (homomorphic: (ntaps + 1) / 2 taps, the
    magnitude's square root, so the stop band is half as deep in dB, the delay ~1/10)."""
    cutoff = min(1.0 / up, 1.0 / down) * 0.5 * 0.95
    h = signal.firwin(ntaps, cutoff * 2, window=("kaiser", 7.0))  # normalised to the up rate's Nyquist
    if minphase:
        h = signal.minimum_phase(h, method="homomorphic")
    return h * up


def resampler_delay_us(up, ntaps, minphase, f=1000.0):
    """Group delay of one resampling filter at f (both ends: twice this)."""
    h = resampler(up, up + 1, ntaps, minphase)  # the filter depends on the lower rate only through up + 1 here (36k: 3/4, 40k: 5/6)
    w, gd = signal.group_delay((h, 1), w=[f], fs=FS * up)
    return float(gd[0]) / (FS * up) * 1e6


def resample(x, up, down, h):
    return signal.upfirdn(h, x, up, down, axis=0)


def job(args):
    kind, track, name, spec, odir, lab = args
    ref = read(track)
    stem = os.path.splitext(os.path.basename(track))[0]
    out = os.path.join(odir, f"{stem}__{name}.wav")
    if kind == "codec":  # plain codec-lab codec
        lab_run(lab, track, spec, out)
        return (stem, name, score(ref, read(out)))
    if kind == "pre":  # (a) / (b) with a filter in front
        fk, h, codec = spec
        fin = os.path.join(odir, f"{stem}__{name}_in.wav")
        y = apply(fk, h, ref)
        write(fin, y)
        lab_run(lab, fin, codec, out)
        o = read(out)
        res = score(ref, o, align=True)
        own = score(read(fin), o)
        res["nmr_own"] = own["nmr"]
        res["quiet_own"] = own["quiet"]
        os.remove(fin)
        return (stem, name, res)
    if kind == "rate":  # (c)
        up, down, ntaps, mp, codec = spec  # 48 kHz * up / down
        h = resampler(up, down, ntaps, mp)
        lo = resample(ref, up, down, h)
        fin = os.path.join(odir, f"{stem}__{name}_in.wav")
        write(fin, lo)
        lab_run(lab, fin, codec, out)
        y = resample(read(out), down, up, resampler(down, up, ntaps, mp))  # the same filter at the same high rate
        # the resamplers alone, without the coder: the coder's own noise is y against this (a
        # minimum-phase chain's fractional, frequency-dependent delay cannot be aligned away)
        chain = resample(resample(ref, up, down, h), down, up, resampler(down, up, ntaps, mp))
        os.remove(fin)
        n = min(len(ref), len(y), len(chain))
        # keep the decoded audio at 48 kHz, moved by the chain's whole-sample delay (for listening)
        lag = mn.find_lag(ref, y)
        yy = y[lag:] if lag > 0 else np.concatenate([np.zeros((-lag, 2)), y])
        write(out, np.concatenate([yy, np.zeros((max(0, len(ref) - len(yy)), 2))])[: len(ref)])
        res = score(ref[:n], y[:n], align=True)
        own = score(chain[:n], y[:n])
        res["nmr_own"] = own["nmr"]
        res["quiet_own"] = own["quiet"]
        return (stem, name, res)
    raise ValueError(kind)


def main():
    a = sys.argv[1:]
    lab = "target/aarch64-apple-darwin/release/codec-lab"
    jobs = os.cpu_count()
    if "--lab" in a:
        i = a.index("--lab"); lab = a[i + 1]; del a[i:i + 2]
    if "--jobs" in a:
        i = a.index("--jobs"); jobs = int(a[i + 1]); del a[i:i + 2]
    odir, tracks = a[0], a[1:]
    os.makedirs(odir, exist_ok=True)
    lab = os.path.abspath(lab)
    variants = []  # (kind, name, spec, delay_us added to direct, note)
    variants.append(("codec", "direct", "fb384_fx", 0.0, "today (fx)"))
    variants.append(("codec", "standard", "sb372hf_a_fx", 540.0, "sb372hf_a (fx)"))
    for nm, (fk, h) in lp_filters().items():
        variants.append(("pre", f"a_{nm}", (fk, h, "fb384_fx"), gd_us(fk, h), "encoder low-pass, decoder unchanged"))
    for e in ("0", "0.3", "0.8"):
        variants.append(("codec", f"a_preemph{e}", f"fb384~e{e}_fx", 0.0, "pre/de-emphasis α (decoder change)"))
    variants.append(("codec", "b_fb384_float", "fb384", 0.0, "float reference for (b)"))
    ell = lp_filters()["ellip6_18k"]
    for split in ("53", "62"):
        for t, d in (("ld5", 4), ("t8", 6), ("t16", 14)):
            c = f"tb384_{split}_{t}"
            variants.append(("codec", f"b_{c}", c, d / FS * 1e6, "two-band float"))
            variants.append(("pre", f"b_{c}+lp18", (ell[0], ell[1], c), d / FS * 1e6 + gd_us(*ell), "two-band float, 18 kHz elliptic in front"))
    for (up, down, tag) in ((3, 4, "36k"), (5, 6, "40k")):
        lin = (25, 49, 97) if up == 3 else (41, 81, 161)
        mins = (97, 193, 289) if up == 3 else (161, 321)
        for ntaps, mp in [(n, False) for n in lin] + [(n, True) for n in mins]:
            delay = 2 * resampler_delay_us(up, ntaps, mp)
            bits = (5, 6) if up == 3 else (4, 5)
            for b in bits:
                variants.append(("rate", f"c_{tag}_{'mp' if mp else 'n'}{ntaps}_b{b}", (up, down, ntaps, mp, f"fb384~b{b}_fx"), delay,
                                 f"{tag} internal, {b} bits ({b * FS * up // down * 2 // 1000} kb/s), {'min-phase ' if mp else ''}FIR {ntaps} taps at {FS * up // 1000} kHz"))
    work = [(k, t, n, s, odir, lab) for t in tracks for (k, n, s, _, _) in variants]
    with ProcessPoolExecutor(jobs) as ex:
        res = list(ex.map(job, work))
    table = {}
    for stem, name, r in res:
        table.setdefault(name, {})[stem] = r
    meta = {n: dict(delay_us=d, note=note) for (_, n, _, d, note) in variants}
    json.dump(dict(results=table, meta=meta), open(os.path.join(odir, "results.json"), "w"), indent=1)
    stems = [os.path.splitext(os.path.basename(t))[0] for t in tracks]
    print(f"{'variant':34s} {'+delay us':>9s}  masked NMRtot dB ({' / '.join(stems)})  | ADF %  | quiet NMRtot")
    for (_, n, _, d, note) in variants:
        r = table[n]
        f = lambda k: " / ".join(f"{r[s][k]:6.1f}" for s in stems)
        own = ("  own " + " / ".join(f"{r[s]['nmr_own']:6.1f}" for s in stems)) if "nmr_own" in r[stems[0]] else ""
        print(f"{n:34s} {d:9.0f}  {f('nmr')}  | {f('adf')} | {f('quiet')}{own}")


if __name__ == "__main__":
    main()
