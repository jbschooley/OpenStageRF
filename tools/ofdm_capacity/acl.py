import numpy as np
from mask2 import psd_rel_total, rapp, clip_filter, txfilter, ofdm, mask, PF
def integ(lo, hi, fn):
    f = np.arange(lo, hi, 100e3) + 50e3
    return 10*np.log10(sum(10**(fn(x)/10) for x in f))
for sep, lab in ((6e6, "adjacent"), (12e6, "one channel gap")):
    lo, hi = sep - 2.7125e6, sep + 2.7125e6
    m = integ(lo, hi, lambda x: mask(x) - PF)
    print(f"{lab}: mask-level emissions into neighbour's occupied band (mean, rel total): {m:.1f} dBc")
base = txfilter(ofdm(108, 32, 600, wola=8), 108.5*25e3, 2.95e6)
y = rapp(clip_filter(base.copy(), 7.0, 108), 10, 3)
f, d = psd_rel_total(y)
for sep, lab in ((6e6, "adjacent"), (12e6, "one channel gap")):
    sel = (np.abs(f) >= sep - 2.7125e6) & (np.abs(f) <= sep + 2.7125e6) & (f > 0)
    # d is per-100kHz sliding sum on 25 kHz grid: integrate every 4th bin
    v = 10*np.log10(np.sum(10**(d[sel][::4]/10)))
    print(f"{lab}: simulated PA (Rapp p3, OBO10, CFR7) into neighbour band: {v:.1f} dBc")
