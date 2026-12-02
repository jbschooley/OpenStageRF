#!/usr/bin/env python3
"""Spectral metrics for the HF-reallocation study (2026-10-15).

spectral_metrics.py ref.wav name=out.wav [name=out.wav ...] [--parts parts.txt] [--json out.json]

All outputs must be time-aligned with ref (codec-lab run trims the codec delay).
Per 20 ms frame (960 samples, Hann, no overlap), both channels summed:
  - band NMR (noise = ref - out) in 0-6 / 6-12 / 12-18 / 18-24 kHz, averaged over active
    frames (> -60 dBFS) and over the quietest fifth; signal floored at -90 dBFS per band
  - segSNR below 18 kHz (signal and noise both below 18 kHz)
  - A-weighted noise (20 Hz-20 kHz): whole-file RMS (dBFS) and A-weighted segmental NMR
  - 12-18 kHz NMR over the frames with the largest share of 12-18 kHz energy (top 10 %:
    cymbals, sibilance, bright synths)
  - energy above 18 kHz: in the reference, and what the output keeps
With --parts (start end label lines, seconds): A-weighted noise per part.
"""
import sys, json
import numpy as np
from scipy.io import wavfile

FS = 48000
N = 960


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


def aweight(f):
    f2 = f * f
    ra = (12194.0**2 * f2 * f2) / ((f2 + 20.6**2) * np.sqrt((f2 + 107.7**2) * (f2 + 737.9**2)) * (f2 + 12194.0**2))
    a_db = 20 * np.log10(np.maximum(ra, 1e-20)) + 2.0
    return 10 ** (a_db / 10)  # power weight


def spec(x):
    """power spectra per frame, both channels summed: (frames, bins), sum over bins = mean x^2 (per channel, summed)"""
    nf = x.shape[0] // N
    w = np.hanning(N)
    fr = x[: nf * N].reshape(nf, N, 2)
    X = np.fft.rfft(fr * w[None, :, None], axis=1)
    P = (np.abs(X) ** 2).sum(axis=2)
    c = np.full(P.shape[1], 2.0)
    c[0] = 1.0
    c[-1] = 1.0
    return P * c / (N * (w**2).sum())


f = np.fft.rfftfreq(N, 1 / FS)
BANDS = [(0, 6000), (6000, 12000), (12000, 18000), (18000, 24001)]
bmask = [(f >= lo) & (f < hi) for lo, hi in BANDS]
lt18 = f < 18000
A = aweight(np.maximum(f, 1.0))
A[0] = 0
A[f > 20000] = 0  # the usual 20 Hz-20 kHz measurement band


def db(x):
    return 10 * np.log10(np.maximum(x, 1e-30))


def metrics(ref, out, parts=None):
    n = min(len(ref), len(out))
    S = spec(ref[:n])
    E = spec(ref[:n] - out[:n])
    O = spec(out[:n])
    tot = S.sum(1)  # mean square over both channels (sum of two channels)
    active = tot / 2 > 1e-6
    active[0] = False
    floor = 1e-9 * 2
    sb = np.stack([S[:, m].sum(1) for m in bmask], 1)
    nb = np.stack([E[:, m].sum(1) for m in bmask], 1)
    nmr = db(nb / (sb + floor))
    order = np.argsort(tot[active])
    q = max(1, len(order) // 5)
    act_idx = np.where(active)[0]
    quiet = act_idx[order[:q]]
    r = {}
    r['bandNMR'] = [float(nmr[active, b].mean()) for b in range(4)]
    r['qBandNMR'] = [float(nmr[quiet, b].mean()) for b in range(4)]
    r['worst3'] = float(nmr[active, :3].max(1).mean())
    s18 = S[:, lt18].sum(1)
    e18 = E[:, lt18].sum(1)
    r['segSNR'] = float(np.clip(db(tot / np.maximum(E.sum(1), 1e-30)), -20, 80)[active].mean())
    r['segSNR18'] = float(np.clip(db(s18 / np.maximum(e18, 1e-30)), -20, 80)[active].mean())
    ea = (E * A).sum(1)
    sa = (S * A).sum(1)
    r['A_noise_dBFS'] = float(db(ea.mean() / 2))
    r['A_segNMR'] = float(np.clip(db(ea / np.maximum(sa, 1e-30)), -80, 20)[active].mean())
    r['A_qsegNMR'] = float(np.clip(db(ea / np.maximum(sa, 1e-30)), -80, 20)[quiet].mean())
    share = sb[:, 2] / np.maximum(tot, 1e-30)
    hi = act_idx[np.argsort(share[active])[::-1][: max(1, len(act_idx) // 10)]]
    r['nmr1218_bright'] = float(nmr[hi, 2].mean())
    r['bright_share_dB'] = float(db(share[hi].mean()))
    r['ref_gt18_dBFS'] = float(db(sb[:, 3].mean() / 2))
    r['ref_gt18_rel_dB'] = float(db(sb[:, 3].sum() / tot.sum()))
    r['ref_gt18_A_rel_dB'] = float(db((S[:, bmask[3]] * A[bmask[3]]).sum() / sa.sum()))
    r['out_gt18_kept_dB'] = float(db(O[:, bmask[3]].sum() / max(sb[:, 3].sum(), 1e-30)))
    if parts:
        pr = {}
        for (t0, t1, lab) in parts:
            a, b = int(t0 * FS / N), int(t1 * FS / N)
            pr[lab] = {
                'A_noise_dBFS': float(db(ea[a:b].mean() / 2)),
                'A_NMR': float(db(ea[a:b].sum() / sa[a:b].sum())),
                'nmr': [float(db(nb[a:b, k].sum() / (sb[a:b, k].sum() + floor * (b - a)))) for k in range(4)],
            }
        r['parts'] = pr
    return r


def main():
    args = sys.argv[1:]
    parts = None
    js = None
    if '--parts' in args:
        i = args.index('--parts')
        parts = []
        for line in open(args[i + 1]):
            t = line.rstrip('\n').split('\t')
            if len(t) >= 3:
                parts.append((float(t[0]), float(t[1]), t[2]))
        del args[i : i + 2]
    if '--json' in args:
        i = args.index('--json')
        js = args[i + 1]
        del args[i : i + 2]
    ref = read(args[0])
    res = {}
    for spec_ in args[1:]:
        name, p = spec_.split('=', 1)
        res[name] = metrics(ref, read(p), parts)
    if js:
        json.dump(res, open(js, 'w'), indent=1)
    for name, r in res.items():
        print(name)
        for k, v in r.items():
            if k == 'parts':
                for lab, pv in v.items():
                    print('   %-50s A-noise %6.1f dBFS  A-NMR %6.1f  nmr %s' % (lab, pv['A_noise_dBFS'], pv['A_NMR'], ' '.join('%6.1f' % x for x in pv['nmr'])))
            elif isinstance(v, list):
                print('  %-18s %s' % (k, ' '.join('%6.1f' % x for x in v)))
            else:
                print('  %-18s %6.1f' % (k, v))


if __name__ == '__main__':
    main()
