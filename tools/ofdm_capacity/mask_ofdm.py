#!/usr/bin/env python3
"""OFDM (N=256 @ 6.4 MS/s) against the ETSI EN 300 422-1 Fig. 3 WMAS mask, B = 6 MHz.
Mask (plan 3.7 transcription): 0 dB inside +-B/2, -40 dB at +-B/2 falling linearly to -60 dB
at +-B, -60 dB to +-2.5B; 100 kHz RBW, peak detector. Reference = highest in-band 100 kHz bin
(conservative reading, as docs/regulatory/wmas_mask_check.md)."""
import numpy as np
from scipy import signal

FS0 = 6.4e6; N = 256; OS = 8; FS = FS0 * OS; RBW = 100e3; B = 6e6

def qam64(rng, n):
    a = np.array([-7, -5, -3, -1, 1, 3, 5, 7])
    return (rng.choice(a, n) + 1j * rng.choice(a, n)) / np.sqrt(42)

def ofdm(half_used, cp, nsym, wola=0, seed=1):
    rng = np.random.default_rng(seed)
    NN = N * OS; cpn = cp * OS; w = wola * OS
    idx = np.r_[1:half_used + 1, -half_used:0]
    out = np.zeros((nsym) * (NN + cpn) + w + NN, complex)
    if w:
        ramp = 0.5 * (1 - np.cos(np.pi * (np.arange(w) + 0.5) / w))
    for s in range(nsym):
        X = np.zeros(NN, complex); X[idx % NN] = qam64(rng, len(idx))
        x = np.fft.ifft(X) * NN / np.sqrt(len(idx))
        # extended symbol: CP + body + w-sample cyclic suffix, edges tapered (WOLA)
        ext = np.concatenate([x[-cpn - 0:], x, x[:w]]) if w else np.concatenate([x[-cpn:], x])
        if w:
            ext[:w] *= ramp; ext[-w:] *= ramp[::-1]
        p = s * (NN + cpn)
        out[p:p + len(ext)] += ext
    return out[: nsym * (NN + cpn)]

def txfilter(x, pass_hz, stop_hz, ntaps=None):
    # FIR as it would run in the DUC; designed here at the sim rate
    if ntaps is None:
        ntaps = 1201
    h = signal.remez(ntaps, [0, pass_hz, stop_hz, FS / 2], [1, 0], weight=[1, 30], fs=FS)
    return np.convolve(x, h, mode="same")

def rapp(x, obo_db, p=2.0):
    # Rapp SSPA, saturation normalised so that mean output power is obo_db below Psat
    a = np.abs(x); rms = np.sqrt(np.mean(a ** 2))
    asat = rms * 10 ** (obo_db / 20)          # approx (input backoff ~ output backoff when linear)
    g = 1 / (1 + (a / asat) ** (2 * p)) ** (1 / (2 * p))
    return x * g

def clip_filter(x, papr_db, half_used, iters=2):
    for _ in range(iters):
        a = np.abs(x); rms = np.sqrt(np.mean(a ** 2)); lim = rms * 10 ** (papr_db / 20)
        x = np.where(a > lim, x * lim / np.maximum(a, 1e-12), x)
        # filter back to the used band
        X = np.fft.fft(x); f = np.fft.fftfreq(len(x), 1 / FS)
        X[np.abs(f) > (half_used + 0.5) * FS0 / N] = 0
        x = np.fft.ifft(X)
    return x

def psd100k(x, sweeps=None):
    seg = int(40e-6 * FS); win = signal.windows.blackman(seg)
    nseg = len(x) // seg
    S = []
    for k in range(nseg):
        X = np.fft.fftshift(np.fft.fft(x[k * seg:(k + 1) * seg] * win))
        S.append(np.abs(X) ** 2)
    S = np.array(S); f = np.fft.fftshift(np.fft.fftfreq(seg, 1 / FS))
    df = FS / seg; k = int(round(RBW / df))
    ker = np.ones(k)
    Sb = np.array([np.convolve(s, ker, mode="same") for s in S])
    return f, Sb.mean(0), Sb.max(0)

def mask(fo):
    fo = abs(fo)
    if fo < B / 2: return 0.0
    if fo <= B: return -40 - 20 * (fo - B / 2) / (B / 2)
    return -60.0

def report(name, x):
    f, avg, pk = psd100k(x)
    inb = np.abs(f) < 2.0e6
    ref_a = avg[inb].max(); ref_p = pk[inb].max()
    a = 10 * np.log10(avg / ref_a); p = 10 * np.log10(pk / ref_p)
    worst = min(mask(fi) - pi for fi, pi in zip(f, p) if abs(fi) >= B / 2 and abs(fi) <= 2.5 * B)
    def at(fx):
        i = np.argmin(np.abs(f - fx)); j = np.argmin(np.abs(f + fx))
        return max(p[i], p[j])
    print(f"{name:58s} @3.0:{at(3.0e6):6.1f} @3.5:{at(3.5e6):6.1f} @4.5:{at(4.5e6):6.1f} @6:{at(6e6):6.1f} @9:{at(9e6):6.1f}  margin {worst:6.1f} dB")

if __name__ == "__main__":
    ns = 600
    print("levels in dB rel. highest in-band 100 kHz bin (peak-hold); margin = worst (mask - level) over 3..15 MHz")
    for hu in (108, 110, 112, 116):
        x = ofdm(hu, 32, ns)
        report(f"used +-{hu} ({(2*hu+1)*25/1000:.3f} MHz), rect, ideal PA", x)
    for hu in (108, 112):
        x = ofdm(hu, 32, ns, wola=8)
        report(f"used +-{hu}, WOLA 8 samples (1.25 us), ideal PA", x)
        xf = txfilter(x, (hu + 0.5) * 25e3, 2.95e6)
        report(f"used +-{hu}, WOLA 8 + TX FIR (stop 2.95 MHz), ideal PA", xf)
    hu = 108
    base = txfilter(ofdm(hu, 32, ns, wola=8), (hu + 0.5) * 25e3, 2.95e6)
    for obo in (6, 8, 10, 12, 14):
        report(f"used +-108, WOLA+FIR, Rapp p=2 OBO {obo} dB, no CFR", rapp(base, obo))
    for papr in (7.0, 8.0):
        c = clip_filter(base.copy(), papr, hu)
        for obo in (6, 8, 10):
            report(f"used +-108, WOLA+FIR, CFR {papr} dB, Rapp p=2 OBO {obo} dB", rapp(c, obo))
    # PAPR stats
    a = np.abs(base) ** 2; print("PAPR CCDF 1e-3/1e-4 (dB):", [round(10*np.log10(np.quantile(a, q)/a.mean()),1) for q in (1-1e-3, 1-1e-4)])
