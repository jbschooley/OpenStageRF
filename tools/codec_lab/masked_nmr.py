#!/usr/bin/env python3
"""Masked noise-to-mask ratio, a simplified PEAQ-style (ITU-R BS.1387 FFT model) proxy
(codec-quality study, 2026-10-15).

masked_nmr.py ref.wav name=out.wav [name=out.wav ...] [--align] [--parts parts.txt] [--json f]

segSNR scores every noise the same wherever it sits, so it marks noise shaping down by
construction. This scores the noise against a masking threshold computed from the reference:
  - 2048-sample Hann frames, 50 % overlap, each channel separately (then averaged)
  - outer/middle-ear weighting (BS.1387 eq. for W(f)), full scale sine = 92 dB SPL
  - 1/4-Bark bands 80 Hz-18 kHz; excitation = band energies spread with fixed slopes
    (27 dB/Bark downward, 24 - 0.2 L dB/Bark upward, L the band level in dB SPL)
  - mask = spread excitation lowered by 3 dB (below 12 Bark) or 0.25 z dB (above), plus the
    threshold in quiet
  - noise = ref - out, ear-weighted, not spread
Reported (frames whose reference is above -70 dBFS):
  - NMRtot: 10 log10 of the mean over frames and bands of noise/mask (BS.1387 "Total NMR")
  - NMRmax: mean over frames of the worst band's NMR (dB)
  - ADF: % of frames whose worst band is above 1.5 dB (BS.1387 "relative disturbed frames")
  - quiet NMRtot: the same over the quietest fifth of active frames
--align: find each output's lag against ref by cross-correlation (for ffmpeg decodes).
This is a proxy, not PEAQ: no level-dependent spreading, no temporal masking, no tonality.
"""
import sys, json
import numpy as np
from scipy.io import wavfile

FS = 48000
N = 2048
HOP = N // 2
SPL_FS = 92.0  # dB SPL of a full-scale sine


def read(p):
    sr, x = wavfile.read(p)
    assert sr == FS, p
    if x.dtype == np.int32:
        x = x.astype(np.float64) / 2**31
    elif x.dtype == np.int16:
        x = x.astype(np.float64) / 2**15
    else:
        x = x.astype(np.float64)
    if x.ndim == 1:
        x = np.stack([x, x], 1)
    return x


def find_lag(ref, out, max_lag=8192):
    a = ref[: FS * 10, 0]
    b = out[: FS * 10 + max_lag, 0]
    n = 1 << int(np.ceil(np.log2(len(a) + len(b))))
    c = np.fft.irfft(np.fft.rfft(b, n) * np.conj(np.fft.rfft(a, n)), n)
    lags = np.concatenate([np.arange(0, max_lag), np.arange(-max_lag, 0)])
    vals = np.concatenate([c[:max_lag], c[-max_lag:]])
    return int(lags[np.argmax(vals)])


def bark(f):
    return 7.0 * np.arcsinh(f / 650.0)


f = np.fft.rfftfreq(N, 1 / FS)
fk = np.maximum(f, 1.0) / 1000.0
W_DB = -0.6 * 3.64 * fk**-0.8 + 6.5 * np.exp(-0.6 * (fk - 3.3) ** 2) - 1e-3 * fk**3.6
W = 10 ** (W_DB / 10)
Z_LO, Z_HI = bark(80.0), bark(18000.0)
NB = int((Z_HI - Z_LO) / 0.25)
z_edges = Z_LO + 0.25 * np.arange(NB + 1)
zb = bark(np.maximum(f, 1.0))
band_of = np.floor((zb - Z_LO) / 0.25).astype(int)
valid = (band_of >= 0) & (band_of < NB)
zc = Z_LO + 0.25 * (np.arange(NB) + 0.5)
fc = 650.0 * np.sinh(zc / 7.0) / 1000.0
# threshold in quiet (Terhardt), dB SPL
TQ_DB = 3.64 * fc**-0.8 - 6.5 * np.exp(-0.6 * (fc - 3.3) ** 2) + 1e-3 * fc**4
TQ = 10 ** (TQ_DB / 10)
OFFSET_DB = np.where(zc <= 12.0, 3.0, 0.25 * zc)
OFFSET = 10 ** (-OFFSET_DB / 10)
dz = zc[:, None] - zc[None, :]  # masker j at zc[j], maskee i at zc[i]: dz[i, j] = zi - zj
REGIONS = [(0, 3000), (3000, 6000), (6000, 12000), (12000, 16000), (16000, 18000)]


def band_power(P):
    """P: (frames, bins) -> (frames, NB), dB SPL scale (power)"""
    out = np.zeros((P.shape[0], NB))
    for b in range(NB):
        m = valid & (band_of == b)
        if m.any():
            out[:, b] = P[:, m].sum(1)
    return out


def spectra(x):
    nf = (len(x) - N) // HOP + 1
    w = np.hanning(N)
    idx = np.arange(N)[None, :] + HOP * np.arange(nf)[:, None]
    X = np.fft.rfft(x[idx] * w[None, :], axis=1)
    # scale so a full-scale sine's peak bin power sums to SPL_FS over its main lobe
    P = np.abs(X) ** 2 / ((w.sum() / 2) ** 2) * 10 ** (SPL_FS / 10)
    return P


def spread(E):
    """E: (frames, NB) band powers -> spread excitation"""
    L = 10 * np.log10(np.maximum(E, 1e-12))
    out = np.zeros_like(E)
    for j in range(NB):
        up = 24.0 - 0.2 * L[:, j]  # dB/Bark upward slope, level dependent (masker j)
        d = dz[:, j]  # maskee - masker
        att = np.where(d >= 0, -np.maximum(up[:, None], 5.0) * d[None, :], 27.0 * d[None, :])
        out += E[:, j : j + 1] * 10 ** (att / 10)
    return out


def metrics(ref, out, parts=None):
    n = min(len(ref), len(out))
    res = []
    for ch in range(2):
        r = ref[:n, ch]
        e = ref[:n, ch] - out[:n, ch]
        Pr = spectra(r) * W[None, :]
        Pe = spectra(e) * W[None, :]
        Er = band_power(Pr)
        En = band_power(Pe)
        M = spread(Er) * OFFSET[None, :] + TQ[None, :]
        nmr = En / M
        lvl = 10 * np.log10(np.maximum(Er.sum(1), 1e-12)) - SPL_FS
        res.append((nmr, lvl))
    nmr = (res[0][0] + res[1][0]) / 2
    lvl = np.maximum(res[0][1], res[1][1])
    act = lvl > -70
    nf = nmr.shape[0]
    t = (np.arange(nf) * HOP + N / 2) / FS

    def summary(mask):
        if mask.sum() == 0:
            return dict(nmr_tot=float("nan"), nmr_max=float("nan"), adf=float("nan"))
        x = nmr[mask]
        return dict(
            nmr_tot=float(10 * np.log10(x.mean())),
            nmr_max=float(np.mean(10 * np.log10(x.max(1)))),
            adf=float(100 * np.mean(10 * np.log10(x.max(1)) > 1.5)),
        )

    out_d = summary(act)
    # where the noise is: NMRtot over the 1/4-Bark bands of each region, and the share of
    # disturbed frames whose worst band lies in it
    reg = {}
    worst = np.argmax(nmr, 1)
    dist = act & (10 * np.log10(nmr.max(1)) > 1.5)
    for lo, hi in REGIONS:
        m = (fc * 1000 >= lo) & (fc * 1000 < hi)
        x = nmr[act][:, m]
        reg[f"{lo // 1000}-{hi // 1000}k"] = dict(
            nmr_tot=float(10 * np.log10(x.mean())) if x.size else float("nan"),
            worst_share=float(100 * np.mean(m[worst[dist]])) if dist.any() else 0.0,
        )
    out_d["regions"] = reg
    q = act & (lvl <= np.quantile(lvl[act], 0.2)) if act.any() else act
    out_d["quiet_nmr_tot"] = summary(q)["nmr_tot"]
    out_d["quiet_adf"] = summary(q)["adf"]
    if parts:
        pp = {}
        for (s, e_, lab) in parts:
            m = act & (t >= s) & (t < e_)
            pp[lab] = summary(m)
        out_d["parts"] = pp
    return out_d


def main():
    args = sys.argv[1:]
    parts = None
    jpath = None
    align = False
    if "--align" in args:
        args.remove("--align")
        align = True
    if "--parts" in args:
        i = args.index("--parts")
        parts = []
        for line in open(args[i + 1]):
            s = line.split(None, 2)
            if len(s) == 3:
                parts.append((float(s[0]), float(s[1]), s[2].strip()))
        del args[i : i + 2]
    if "--json" in args:
        i = args.index("--json")
        jpath = args[i + 1]
        del args[i : i + 2]
    ref = read(args[0])
    allm = {}
    for spec_ in args[1:]:
        name, path = spec_.split("=", 1)
        out = read(path)
        if align:
            lag = find_lag(ref, out)
            if lag > 0:
                out = out[lag:]
            elif lag < 0:
                out = np.concatenate([np.zeros((-lag, 2)), out])
            name_l = f"{name}"
            print(f"# {name}: lag {lag}", file=sys.stderr)
        m = metrics(ref, out, parts)
        allm[name] = m
        print(
            f"{name:28s} NMRtot {m['nmr_tot']:7.2f}  NMRmax {m['nmr_max']:7.2f}  ADF {m['adf']:5.1f}%  "
            f"quiet NMRtot {m['quiet_nmr_tot']:7.2f}  quiet ADF {m['quiet_adf']:5.1f}%"
        )
        print("    regions (NMRtot / % of disturbed frames' worst band): " + "  ".join(
            f"{k} {v['nmr_tot']:.1f}/{v['worst_share']:.0f}%" for k, v in m["regions"].items()))
        if parts:
            for lab, p in m["parts"].items():
                print(f"    {lab[:40]:40s} NMRtot {p['nmr_tot']:7.2f}  NMRmax {p['nmr_max']:7.2f}  ADF {p['adf']:5.1f}%")
    if jpath:
        json.dump(allm, open(jpath, "w"), indent=1)


if __name__ == "__main__":
    main()
