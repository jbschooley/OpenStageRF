import math, itertools
MCS = {  # name: (bits/subcarrier, rate)
 "QPSK 1/2": (2, 1/2), "QPSK 3/4": (2, 3/4), "16QAM 1/2": (4, 1/2), "16QAM 3/4": (4, 3/4),
 "64QAM 2/3": (6, 2/3), "64QAM 3/4": (6, 3/4), "64QAM 5/6": (6, 5/6), "256QAM 3/4": (8, 3/4)}
CRC_OH = 0.02          # CRC + padding per codeword, fraction (estimate)
CTRL_BITS = 18 * 8     # control fields + burst seq per DL burst (estimate)
STREAM_OH = 24         # per stream per burst: descriptor 8 + tag 16 (estimate)
UL_OH = 48             # per UL burst: CRC16 + tag16 + status/ID slice 16 (estimate)
G = 25e-6              # each TDD guard (estimate)

NUM = {  # name: (Ts, DL data sc, UL sym0 data sc, UL later data sc)
 "N256 CP5":  (45e-6, 192, 144, 210),
 "N256 CP10": (50e-6, 192, 144, 210),
 "N128 CP5":  (25e-6, 96, 72, 104),
}

def dl_bits(num, mcs, D):
    Ts, dsc, _, _ = NUM[num]; b, r = MCS[mcs]
    return D * dsc * b * r * (1 - CRC_OH)

def ul_bits(num, mcs, K):
    Ts, _, s0, s1 = NUM[num]; b, r = MCS[mcs]
    return (s0 + s1 * (K - 1)) * b * r * (1 - CRC_OH)

def min_K(num, mcs, need):
    for K in range(2, 12):
        if ul_bits(num, mcs, K) >= need: return K
    return None

def frame_syms(num, Tf):
    Ts = NUM[num][0]
    return int((Tf - 2 * G) / Ts + 1e-9)

if __name__ == "__main__":
    # A: full-airtime net rate per MCS (DL format), no guards
    print("A. net Mb/s if every symbol were DL data")
    for num in NUM:
        Ts = NUM[num][0]
        print(" ", num, {m: round(dl_bits(num, m, 1) / Ts / 1e6, 2) for m in MCS})
    # B: frame efficiency
    for num in NUM:
        for Tf in (0.5e-3, 2/3*1e-3, 1e-3, 4/3*1e-3, 2e-3):
            n = frame_syms(num, Tf); print(f"B. {num} Tf {Tf*1e3:.3f} ms: {n} symbols, airtime {n*NUM[num][0]/Tf*100:.1f} %")
