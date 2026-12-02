#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Does the Si4463 carrier fit the ETSI EN 300 422-1 Figure 3 WMAS mask?

Simulates the transmitter's complex baseband (M-level GFSK: Gaussian
pulse of the given BT, phase integration, constant envelope), estimates
the power spectral density in a 100 kHz measurement bandwidth as the
standard specifies (peak detector emulated as max-hold over many sweeps)
and compares it with the mask for a declared channel bandwidth B:

    0 dB inside ±B/2, −40 dB at ±B/2 falling linearly to −60 dB at ±B,
    −60 dB out to ±2.5 B   (PLATFORM_PLAN.md §3.7, from the rendered figure)

The mask's reference level is ambiguous in the plan's transcription
("relative to total TX power" vs the in-band density), so both are
reported: `total` normalises to the total power, `peak` to the highest
100 kHz bin.  The real test is a spectrum analyser on the bench (R15);
this tells us before the modules arrive whether the numbers are close.

    python3 mask.py                 # the three committed configurations
    python3 mask.py --B 1.0e6 ...   # try a declared bandwidth
"""
import argparse
import numpy as np

RBW = 100e3


# Silicon Labs' TX Gaussian shaping coefficients (MODEM_TX_FILTER_COEFF8..0,
# centre tap first; the 17-tap kernel is symmetric) per BT, from the
# knowledge-base article "EZRadioPro Gaussian Tx filter BT factor
# adjustment".  Applied on the TXOSR = 10 oversampled symbol stream.
SI446X_TX_FILTER = {
    0.25: (0x3A, 0x39, 0x36, 0x31, 0x2B, 0x25, 0x1E, 0x18, 0x12),
    0.27: (0x3C, 0x3B, 0x38, 0x32, 0x2B, 0x24, 0x1D, 0x16, 0x10),
    0.30: (0x3F, 0x3D, 0x39, 0x32, 0x2A, 0x21, 0x19, 0x12, 0x0C),
    0.35: (0x48, 0x46, 0x3F, 0x35, 0x29, 0x1E, 0x15, 0x0D, 0x08),
    0.40: (0x52, 0x4F, 0x45, 0x37, 0x28, 0x1A, 0x10, 0x09, 0x04),
    0.45: (0x5D, 0x57, 0x49, 0x37, 0x25, 0x16, 0x0C, 0x05, 0x02),
    0.50: (0x67, 0x60, 0x4D, 0x36, 0x21, 0x11, 0x08, 0x03, 0x01),
    0.55: (0x71, 0x68, 0x50, 0x34, 0x1C, 0x0D, 0x05, 0x02, 0x00),
    0.60: (0x7B, 0x6F, 0x52, 0x31, 0x18, 0x0A, 0x03, 0x01, 0x00),
}


def gfsk_baseband(levels, sym_rate, bt, inner_dev, fs, n_sym, seed=1, chip_filter=False):
    """Complex baseband of M-level GFSK with random data.  With
    `chip_filter` the shaping is the Si446x's 17-tap kernel for `bt` on a
    10x oversampled stream instead of an ideal Gaussian."""
    rng = np.random.default_rng(seed)
    m = int(np.log2(levels))
    ints = rng.integers(0, levels, n_sym)
    # Symbol values −(M−1)..+(M−1) in steps of 2 (Gray mapping irrelevant
    # for the spectrum).
    sym = (2 * ints - (levels - 1)).astype(float)
    sps = int(round(fs / sym_rate))
    fs = sps * sym_rate
    if chip_filter:
        # The chip's kernel lives on a 10x stream: resample its taps to
        # our oversampling by linear interpolation (the kernel is smooth).
        c = SI446X_TX_FILTER[bt]
        k10 = np.array(list(reversed(c[1:])) + list(c), dtype=float)
        t10 = np.arange(-8, 9) / 10.0
        t = np.arange(-8 * sps // 10 - 1, 8 * sps // 10 + 2) / sps
        g = np.interp(t, t10, k10, left=0.0, right=0.0)
    else:
        # Ideal Gaussian frequency pulse, span ±3 symbols.
        t = np.arange(-3 * sps, 3 * sps + 1) / sps
        sigma = np.sqrt(np.log(2)) / (2 * np.pi * bt)
        g = np.exp(-(t ** 2) / (2 * sigma ** 2))
    g /= g.sum()
    # Frequency held for each symbol, then smoothed by the Gaussian filter.
    freq_train = np.repeat(sym, sps)
    freq = np.convolve(freq_train, g, mode="same") * inner_dev  # Hz
    phase = 2 * np.pi * np.cumsum(freq) / fs
    x = np.exp(1j * phase)
    return x, fs, m


def psd_peak(x, fs, rbw=RBW, sweeps=64):
    """PSD in `rbw` bins: average over sweeps and max-hold over sweeps
    (the peak detector), in dB relative to the total power in the signal."""
    nfft = int(round(fs / rbw)) * 4  # 4 bins per RBW for a smooth curve
    seg = len(x) // sweeps
    win = np.blackman(nfft)
    spectra = []
    for s in range(sweeps):
        chunk = x[s * seg : s * seg + nfft]
        if len(chunk) < nfft:
            break
        X = np.fft.fftshift(np.fft.fft(chunk * win, nfft))
        p = np.abs(X) ** 2
        p /= p.sum()  # fraction of total power per FFT bin
        spectra.append(p)
    spectra = np.array(spectra)
    # Integrate FFT bins into RBW-wide bins around each frequency.
    bins_per_rbw = int(round(rbw / (fs / nfft)))
    kernel = np.ones(bins_per_rbw)
    avg = np.convolve(spectra.mean(axis=0), kernel, mode="same")
    mx = np.convolve(spectra.max(axis=0), kernel, mode="same")
    f = np.fft.fftshift(np.fft.fftfreq(nfft, 1 / fs))
    return f, 10 * np.log10(avg + 1e-30), 10 * np.log10(mx + 1e-30)


def mask_db(f, B):
    a = np.abs(f)
    m = np.full_like(a, -60.0)
    m[a <= B / 2] = 0.0
    slope = (a > B / 2) & (a <= B)
    m[slope] = -40.0 - 20.0 * (a[slope] - B / 2) / (B / 2)
    return m


def occupied_bw(f, psd_db, fraction=0.99):
    p = 10 ** (psd_db / 10)
    p /= p.sum()
    c = np.cumsum(p)
    lo = f[np.searchsorted(c, (1 - fraction) / 2)]
    hi = f[np.searchsorted(c, 1 - (1 - fraction) / 2)]
    return hi - lo


def evaluate(name, levels, sym_rate, bt, inner_dev, B, fs=16e6, n_sym=200_000, chip_filter=False):
    """Print margins against the mask for `B`, and the smallest B that
    passes, with the mask referenced to the peak-held in-band bin (what an
    analyser with a peak detector shows) and to the averaged one."""
    x, fs, _ = gfsk_baseband(levels, sym_rate, bt, inner_dev, fs, n_sym, chip_filter=chip_filter)
    f, avg, mx = psd_peak(x, fs)
    h = 2 * inner_dev / sym_rate
    line = f"{name:34s} h={h:.2f} BT={bt}{'c' if chip_filter else 'i'} B={B/1e6:.2f}"
    for ref_name, psd in (("peak", mx), ("avg", avg)):
        pk = psd - psd.max()
        mask = mask_db(f, B)
        inside = np.abs(f) <= 2.5 * B
        margin = (mask - pk)[inside]
        worst = f[inside][np.argmin(margin)]
        smallest = None
        for b in np.arange(0.3e6, 3.01e6, 0.05e6):
            m = mask_db(f, b) - pk
            if m[np.abs(f) <= 2.5 * b].min() >= 0:
                smallest = b
                break
        line += (
            f" | {ref_name}: {margin.min():+5.1f} dB at {worst/1e3:+5.0f} kHz,"
            f" min B {smallest/1e6 if smallest else float('nan'):.2f}"
        )
    pk = mx - mx.max()
    def at(off):
        return pk[np.argmin(np.abs(f - off))]
    print(line)
    print(
        f"    99% OBW {occupied_bw(f, avg)/1e3:.0f} kHz; peak-held level rel. peak at "
        + ", ".join(f"{o/1e3:+.0f}k: {at(o):.0f}" for o in (B / 2, 0.75 * B, B)) + " dB"
    )


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--B", type=float, help="declared bandwidth in Hz (default: per config)")
    ap.add_argument("--bt", type=float, default=0.5)
    ap.add_argument("--chip", action="store_true", help="use the Si446x kernel for --bt instead of an ideal Gaussian")
    ap.add_argument("--sweep", action="store_true", help="the dual carrier over the chip's BT rows and three deviations")
    args = ap.parse_args()
    if args.sweep:
        for dev in (83.3e3, 62.5e3, 50e3):
            for bt in (0.5, 0.45, 0.4, 0.35, 0.3, 0.25):
                evaluate(f"dual 4-GFSK 498 ksym/s, inner {dev/1e3:.1f}k", 4, 498e3, bt, dev, 1.2e6, chip_filter=True)
        return
    configs = [
        # name, levels, symbol rate, inner deviation, declared B
        ("dual 4-GFSK 498 ksym/s, inner 83.3k", 4, 498e3, 83.3e3, 1.2e6),
        ("dual 4-GFSK 498 ksym/s, inner 62.5k", 4, 498e3, 62.5e3, 1.2e6),
        ("dual 4-GFSK 498 ksym/s, inner 50k", 4, 498e3, 50e3, 1.2e6),
        ("narrow 4-GFSK 330 ksym/s, inner 41.25k", 4, 330e3, 41.25e3, 0.9e6),
        ("narrow 2-GFSK 498 kb/s, dev 125k", 2, 498e3, 125e3, 0.6e6),
        ("narrow 2-GFSK 498 kb/s, dev 62.5k", 2, 498e3, 62.5e3, 0.6e6),
        ("narrow 4-GFSK 249 ksym/s, inner 41.7k", 4, 249e3, 41.7e3, 0.6e6),
        ("narrow 4-GFSK 249 ksym/s, inner 31.2k", 4, 249e3, 31.2e3, 0.6e6),
        ("bench 2-GFSK 100 kb/s, dev 50k", 2, 100e3, 50e3, 0.4e6),
    ]
    for name, levels, sr, dev, B in configs:
        evaluate(name, levels, sr, args.bt, dev, args.B or B, chip_filter=args.chip)


if __name__ == "__main__":
    main()
