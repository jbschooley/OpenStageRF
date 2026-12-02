import numpy as np
from mask_ofdm import *

PF = 10.0  # assumed peak-detector/max-hold excess over mean for noise-like emissions (estimate)

def psd_rel_total(x):
    # mean power in 100 kHz bins, relative to total power
    seg = int(40e-6 * FS); win = signal.windows.blackman(seg)
    n = len(x) // seg
    S = np.zeros(seg)
    for k in range(n):
        S += np.abs(np.fft.fftshift(np.fft.fft(x[k*seg:(k+1)*seg] * win))) ** 2
    f = np.fft.fftshift(np.fft.fftfreq(seg, 1 / FS))
    k100 = int(round(RBW / (FS / seg)))
    Sb = np.convolve(S, np.ones(k100), mode="same")
    return f, 10 * np.log10(Sb / S.sum())

def rep(name, x):
    f, d = psd_rel_total(x)
    d = d + PF
    def at(fx):
        return max(d[np.argmin(np.abs(f - fx))], d[np.argmin(np.abs(f + fx))])
    m = min(mask(fi) - di for fi, di in zip(f, d) if B/2 <= abs(fi) <= 2.5*B)
    print(f"{name:52s} inband {at(1e6):6.1f} @3.0 {at(3.0e6):6.1f} @4.5 {at(4.5e6):6.1f} @6 {at(6e6):6.1f} @9 {at(9e6):6.1f} | margin {m:6.1f}")

def limiter(x, obo_db):
    a = np.abs(x); rms = np.sqrt(np.mean(a**2)); lim = rms * 10**(obo_db/20)
    return np.where(a > lim, x * lim / np.maximum(a, 1e-12), x)

ns = 600
print(f"dB rel. total power, mean in 100 kHz + {PF} dB peak-detector allowance; mask -40 @3 MHz .. -60 @6 MHz")
for hu in (108, 112, 116):
    rep(f"+-{hu} used, rect, linear PA", ofdm(hu, 32, ns))
for hu in (108, 112, 116):
    x = txfilter(ofdm(hu, 32, ns, wola=8), (hu+0.5)*25e3, 2.95e6)
    rep(f"+-{hu} used, WOLA+FIR, linear PA", x)
base = txfilter(ofdm(108, 32, ns, wola=8), 108.5*25e3, 2.95e6)
for p in (2, 3):
    for obo in (6, 8, 10, 12):
        rep(f"+-108, Rapp p={p} OBO {obo}", rapp(base, obo, p))
for papr in (7.0, 8.0):
    c = clip_filter(base.copy(), papr, 108)
    for p in (2, 3):
        for obo in (6, 8, 10):
            rep(f"+-108, CFR {papr}, Rapp p={p} OBO {obo}", rapp(c, obo, p))
    for obo in (papr, papr - 1):
        rep(f"+-108, CFR {papr}, ideal limiter (perfect DPD) at {obo}", limiter(c, obo))
