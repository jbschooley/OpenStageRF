import math
from scipy.optimize import brentq
MCS = {"QPSK 1/2": (2, .5), "QPSK 3/4": (2, .75), "16QAM 1/2": (4, .5), "16QAM 3/4": (4, .75),
       "64QAM 2/3": (6, 2/3), "64QAM 3/4": (6, .75), "64QAM 5/6": (6, 5/6), "256QAM 3/4": (8, .75)}
# required SNR, dB: (802.11-derived conservative incl. 5 dB impl. margin, design rule of thumb)
SENS11 = {"QPSK 1/2": -79, "QPSK 3/4": -77, "16QAM 1/2": -74, "16QAM 3/4": -70, "64QAM 2/3": -66,
          "64QAM 3/4": -65, "64QAM 5/6": -64, "256QAM 3/4": -59}
RULE = {"QPSK 1/2": 3.0, "QPSK 3/4": 6.0, "16QAM 1/2": 9.0, "16QAM 3/4": 12.5, "64QAM 2/3": 16.5,
        "64QAM 3/4": 18.0, "64QAM 5/6": 20.0, "256QAM 3/4": 24.0}
CRC = 0.02; CTRL = 144; SOH = 24; ULOH = 48; G = 25e-6
DLN = {"CP5": (45e-6, 192), "CP10": (50e-6, 192)}            # N=256
ULN = {"CP5": (25e-6, 72, 104), "CP10": (30e-6, 72, 104)}     # N=128

def ulbits(cp, mcs, K):
    _, s0, s1 = ULN[cp]; b, r = MCS[mcs]; return (s0 + s1*(K-1))*b*r*(1-CRC)

def mode(name, Tf, dlcp, dlm, ulcp, ulm, R, U, mic_rate=192e3, codec_ms=0.54):
    Tsd, dsc = DLN[dlcp]; Tsu = ULN[ulcp][0]
    need = mic_rate*Tf*R + ULOH
    K = next(k for k in range(2, 10) if ulbits(ulcp, ulm, k) >= need)
    ul_t = U*K*Tsu
    D = int((Tf - 2*G - ul_t)/Tsd + 1e-9)
    guard = Tf - D*Tsd - ul_t
    b, r = MCS[dlm]
    dlb = D*dsc*b*r*(1-CRC)
    st = int((dlb - CTRL)//(384e3*Tf + SOH))
    mono = int((dlb - CTRL)//(192e3*Tf + SOH))
    mics = U*R
    dl_net = dlb/Tf/1e6; ul_net = mics*mic_rate/1e6
    TDL = D*Tsd
    lat_dl = Tf + 30e-6 + TDL + 100e-6 + 50e-6
    lat_ul = R*Tf + 30e-6 + K*Tsu + 50e-6 + 50e-6
    conv = 0.3e-3
    ch_per_mhz = (2*st + mics)/6
    print(f"{name:12s} Tf {Tf*1e3:.2f} | DL {D:2d}x{Tsd*1e6:.0f}us {dlm:10s} {TDL*1e6:4.0f}us | UL {U:2d} slots x K{K} x {Tsu*1e6:.0f}us {ulm:9s} R{R} {ul_t*1e6:4.0f}us | guard {guard*1e6:3.0f}us "
          f"| DL net {dl_net:5.2f} Mb/s -> {st:2d} stereo or {mono:2d} mono | {mics:2d} mics | 2 car: {2*st} st + {2*mics} mic | ch/MHz {ch_per_mhz:4.1f} "
          f"| radio DL {lat_dl*1e3:.2f} UL {lat_ul*1e3:.2f} ms | a-a sb DL {(lat_dl+conv)*1e3+codec_ms:.2f} UL {(lat_ul+conv)*1e3+codec_ms:.2f} / fb DL {(lat_dl+conv)*1e3:.2f} UL {(lat_ul+conv)*1e3:.2f}")
    return st, mics

if __name__ == "__main__":
    print("== candidate modes, per carrier ==")
    for U in (2, 3, 4):
        mode("Perf-A", 0.5e-3, "CP5", "64QAM 3/4", "CP5", "16QAM 1/2", 2, U)
    mode("Perf-A 2/3", 0.5e-3, "CP5", "64QAM 2/3", "CP5", "16QAM 1/2", 2, 4)
    mode("Perf-A 16Q", 0.5e-3, "CP5", "16QAM 3/4", "CP5", "16QAM 1/2", 2, 4)
    for U in (6, 8):
        mode("Dens", 1e-3, "CP5", "64QAM 3/4", "CP5", "16QAM 3/4", 2, U)
        mode("Dens 2/3", 1e-3, "CP5", "64QAM 2/3", "CP5", "16QAM 3/4", 2, U)
        mode("Dens 16Q", 1e-3, "CP5", "16QAM 3/4", "CP5", "16QAM 3/4", 2, U)
        mode("Dens 256", 1e-3, "CP5", "256QAM 3/4", "CP5", "16QAM 3/4", 2, U)
    mode("Dens-1car", 1e-3, "CP5", "64QAM 3/4", "CP5", "16QAM 3/4", 4, 8)
    mode("Dens-1car256", 1e-3, "CP5", "256QAM 3/4", "CP5", "16QAM 3/4", 4, 8)
    for U in (2, 4):
        mode("Range", 1e-3, "CP10", "16QAM 1/2", "CP10", "QPSK 3/4", 2, U)
        mode("Range Q", 1e-3, "CP10", "QPSK 3/4", "CP10", "QPSK 3/4", 2, U)
    mode("Range 2ms", 2e-3, "CP10", "16QAM 1/2", "CP10", "QPSK 3/4", 1, 4)
    # talkback: 64 kb/s at R=4, 1 ms frame
    need = 64e3*1e-3*4 + ULOH
    print("talkback 64k R4 need", need, "bits; N128 K2 16QAM1/2 carries", round(ulbits("CP5", "16QAM 1/2", 2)), "QPSK3/4 K2", round(ulbits("CP5", "QPSK 3/4", 2)))

    print("\n== MCS table, N=256 CP5 DL format ==")
    for m in MCS:
        b, r = MCS[m]
        full = 192*b*r*(1-CRC)/45e-6/1e6
        print(f"{m:10s} full-air {full:5.2f} Mb/s; 1 ms frame w/ guards (21 sym) {21*192*b*r*(1-CRC)/1e-3/1e6:5.2f}; SNR 802.11-derived {SENS11[m]+91:3d} dB, rule {RULE[m]} dB")
    # splits
    print("\n== split table (1 ms frame, 21 symbol-periods of 45 us usable; UL in N256 terms for simplicity) ==")
    for m in MCS:
        b, r = MCS[m]; tot = 21*192*b*r*(1-CRC)/1e-3/1e6
        row = []
        for f in (0.5, 0.6, 0.7):
            dl = tot*f; ul = tot*(1-f)
            row.append(f"{int(f*100)}/{int(round((1-f)*100))}: DL {dl:5.2f} ({int(dl*1e6//408e3)} st/{int(dl*1e6//216e3)} mono) UL {ul:5.2f} ({int(ul*1e6//240e3)} mic/{int(ul*1e6//112e3)} tb)")
        print(f"{m:10s} tot {tot:5.2f} | " + " | ".join(row))

    print("\n== fade margin, Rayleigh, L-branch MRC ==")
    for L in (1, 2, 4):
        for p in (0.01, 0.001):
            f = lambda x: 1 - math.exp(-x)*sum(x**k/math.factorial(k) for k in range(L)) - p
            x = brentq(f, 1e-9, 50)
            print(f"L={L} outage {p}: margin {-10*math.log10(x):5.1f} dB")

    print("\n== link budget ==")
    B = 5.425e6
    N0 = -174 + 10*math.log10(B)
    print("noise in 5.425 MHz:", round(N0, 1))
    PL0 = 20*math.log10(4*math.pi*540e6/3e8)
    print("FSPL 1 m @540 MHz:", round(PL0, 1))
    cases = {
      "DL Part74 250mW": dict(ptx=24, gtx=5, cab=2, grx=-2, body=6, nf=5, fm=10),
      "DL 15.236 100mW EIRP": dict(ptx=None, eirp=20, cab=0, gtx=0, grx=-2, body=6, nf=5, fm=10),
      "UL pack 50mW": dict(ptx=17, gtx=-2, body=6, cab=2, grx=5, nf=4, fm=10),
      "UL pack 20mW": dict(ptx=13, gtx=-2, body=6, cab=2, grx=5, nf=4, fm=10),
    }
    for name, c in cases.items():
        eirp = c["eirp"] if c.get("ptx") is None else c["ptx"] - (c["cab"] if name.startswith("DL") else 0) + c["gtx"] - (c["body"] if name.startswith("UL") else 0)
        rx_gain = c["grx"] - (c["body"] if name.startswith("DL") else 0) - (c["cab"] if name.startswith("UL") else 0)
        noise = N0 + c["nf"]
        print(f"{name}: EIRP {eirp} dBm, rx gain-loss {rx_gain} dB, noise {noise:.1f} dBm, FM {c['fm']}")
        for m in MCS:
            for col, snr in (("rule", RULE[m]), ("11", SENS11[m] + 91)):
                maxpl = eirp + rx_gain - noise - snr - c["fm"]
                ds = [10**((maxpl - PL0)/(10*n)) for n in (2.0, 2.5, 3.0)]
                if col == "rule": s1 = f"PLmax {maxpl:5.1f} d(n=2/2.5/3) {ds[0]:6.0f}/{ds[1]:5.0f}/{ds[2]:4.0f} m"
                else: s2 = f"[802.11-SNR: PLmax {maxpl:5.1f}, d {ds[0]:5.0f}/{ds[1]:4.0f}/{ds[2]:4.0f} m]"
            print(f"   {m:10s} {s1}  {s2}")
