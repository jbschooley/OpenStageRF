from cap import *

def plan(num, Tf, R, dl, ul, mix_rate=384e3, mic_rate=192e3, mics_target=None):
    """Return list of (U slots/frame, mics, K, D, stereo mixes) for every U."""
    S = frame_syms(num, Tf)
    need = mic_rate * Tf * R + UL_OH
    K = min_K(num, ul, need)
    out = []
    mixbits = mix_rate * Tf + STREAM_OH
    for U in range(0, S // K + 1):
        D = S - U * K
        if D < 2: break
        mixes = int((dl_bits(num, dl, D) - CTRL_BITS) // mixbits)
        out.append((U, U * R, K, D, max(mixes, 0)))
    return out

def mixes_for(num, Tf, R, dl, ul, mics, **kw):
    for U, m, K, D, x in plan(num, Tf, R, dl, ul, **kw):
        if m >= mics: return x, U, K, D
    return None

if __name__ == "__main__":
    import sys
    for num in ("N256 CP5", "N256 CP10", "N128 CP5"):
      for Tf, R in ((0.5e-3, 1), (0.5e-3, 2), (1e-3, 1), (1e-3, 2), (2e-3, 1)):
        for dl, ul in (("16QAM 1/2", "QPSK 1/2"), ("64QAM 2/3", "16QAM 1/2"), ("64QAM 3/4", "16QAM 1/2"), ("64QAM 3/4", "16QAM 3/4"), ("256QAM 3/4", "64QAM 2/3")):
            row = []
            for mics in (0, 4, 8, 12, 16, 24, 32):
                r = mixes_for(num, Tf, R, dl, ul, mics)
                row.append("-" if r is None else str(r[0]))
            K = plan(num, Tf, R, dl, ul)[0][2]
            print(f"{num:9s} Tf {Tf*1e3:.1f} R{R} DL {dl:10s} UL {ul:9s} K={K}: stereo mixes at mics 0/4/8/12/16/24/32 = {' / '.join(row)}")
