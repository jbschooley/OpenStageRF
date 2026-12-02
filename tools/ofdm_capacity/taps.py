from mask2 import *
x = ofdm(108, 32, 400, wola=8)
for nt in (241, 401, 601, 801):
    rep(f"+-108 WOLA, FIR {nt} taps @51.2 MS/s (= {nt//4} @12.8)", txfilter(x, 108.5*25e3, 2.95e6, nt))
x0 = ofdm(108, 32, 400)
for nt in (401, 801):
    rep(f"+-108 no WOLA, FIR {nt} taps @51.2", txfilter(x0, 108.5*25e3, 2.95e6, nt))
