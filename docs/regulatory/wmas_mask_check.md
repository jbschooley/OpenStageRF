# WMAS emission mask: simulated check of the Si4463 carriers

**Status: simulation, 2026-09-10.  Not a measurement.**  Risk R15 in
`PLATFORM_PLAN.md` stays open until a spectrum analyser sees the real
modules; this exists so the bench measurement is not the first time the
numbers are seen.  Tool: `tools/wmas_mask/mask.py` (numpy).

## What was checked

The mask, as transcribed in the plan §3.7 from ETSI EN 300 422-1 V2.2.1
Figure 3: 0 dB inside ±B/2 of the carrier, −40 dB at ±B/2 falling linearly
to −60 dB at ±B, −60 dB out to ±2.5 B, measured in 100 kHz bandwidth with a
peak detector; B is the declared channel bandwidth.  The 0 dB reference is
taken as the highest in-band 100 kHz bin measured the same way (with a
total-power reference the in-band bins themselves would exceed the mask,
so that reading cannot be what the figure means).

The transmitter model is an ideal M-level GFSK modulator: random symbols,
Gaussian frequency pulse of the given BT, phase integration, constant
envelope.  The analyser is emulated as 40 µs Blackman-windowed FFTs (25 kHz
bins summed into 100 kHz), averaged for the "avg" column and max-held over
64 sweeps for the "peak" column.  Not modelled: the Si4463's actual TX
filter shape, its PLL phase noise (−125 dBc/Hz at 1 MHz offset on the data
sheet, which is −75 dBc in 100 kHz, well under −60), PA harmonics, and
frequency error.  Expect the real numbers to be within a few dB of the
"peak" column and to be worse, not better.

## Results

`h` is the modulation index (2 × inner deviation ÷ symbol rate).  "min B"
is the smallest declared bandwidth that passes; "margin" is at the plan's
declared bandwidth.  BT = 0.5 is what WDS generates for the Si4463 (the RF
parameters tab offers no other value; whether the chip's TX filter can be
narrower is unverified).

| Carrier | Setting | 99 % OBW | Level at ±B/2 (peak) | Margin at declared B | Min B (peak / avg) |
|---|---|---:|---:|---:|---:|
| `dual`, declared 1.2 MHz | 4-GFSK 498 ksym/s, inner Δf 83.3 kHz (h 0.33, the committed table) | 752 kHz | −30 dB at ±600 kHz | **−10 dB, fails** | 1.50 / 1.50 MHz |
| `dual` | inner Δf 62.5 kHz (h 0.25) | 626 kHz | −37 dB | −3 dB, fails | 1.30 / 1.30 MHz |
| `dual` | inner Δf 50 kHz (h 0.20) | 551 kHz | −42 dB | passes, 2 dB | 1.20 / 1.20 MHz |
| `single_narrow`, declared 0.6 MHz | 2-GFSK 498 kb/s, Δf 125 kHz (h 0.5, the committed table) | 526 kHz | −16 dB at ±300 kHz | **−24 dB, fails** | 1.20 / 1.20 MHz |
| `single_narrow` | 2-GFSK, Δf 62.5 kHz (h 0.25) | 426 kHz | −23 dB | −17 dB, fails | 0.85 / 0.85 MHz |
| `single_narrow` | 4-GFSK 249 ksym/s, inner 41.7 kHz (h 0.33) | 426 kHz | −24 dB | −16 dB, fails | 0.80 / 0.80 MHz |
| `single_narrow` | 4-GFSK 249 ksym/s, inner 31.2 kHz (h 0.25) | 326 kHz | −30 dB | −10 dB, fails | 0.75 / 0.70 MHz |
| bench, declared 0.4 MHz | 2-GFSK 100 kb/s, Δf 50 kHz (h 1.0) | 225 kHz | −39 dB at ±200 kHz | −1 dB | 0.45 / 0.45 MHz |

### With the chip's own filter kernels

The Si4463's TX filter *is* programmable: Silicon Labs' knowledge base
("EZRadioPro Gaussian Tx filter BT factor adjustment") lists the nine
unique taps of its 17-tap kernel for BT 0.25 to 1.0 (`MODEM_TX_FILTER_COEFF_8..0`;
the BT 0.5 row is the power-on default, and it decodes to a Gaussian of
σ = 0.265 T on a 10× stream, exactly BT 0.5, which is also the check that the
model above is right).  WDS never shows it.  `mask.py --sweep` runs the `dual`
carrier through those kernels (`--chip`; at BT 0.5 the result equals the
ideal Gaussian to 0.1 dB):

| inner Δf (h) | BT 0.5 | 0.45 | 0.40 | 0.35 | 0.30 | 0.25 |
|---|---|---|---|---|---|---|
| 83.3 kHz (0.33): margin at 1.2 MHz / min B | −10 dB / 1.50 | −9 / 1.50 | −7 / 1.40 | −6 / 1.35 | −4 / 1.30 | −2 / 1.25 |
| 62.5 kHz (0.25) | −3 dB / 1.30 | −1 / 1.25 | **pass / 1.20** | pass / 1.20 | pass / 1.15 | pass / 1.15 |
| 50 kHz (0.20) | pass / 1.20 | pass / 1.20 | pass / 1.15 | pass / 1.15 | pass / 1.10 | pass / 1.05 |

Silicon Labs' companion article ("Sensitivity vs. Gaussian Tx filter BT
factor") warns that lowering BT costs receiver sensitivity and frequency-
offset tolerance, says never to go below BT 0.25 at modulation index ≤ 2,
and that if narrower emissions are needed one should lower the modulation
index instead.  So BT alone cannot rescue the datasheet's h 0.33 at 1.2 MHz
(even 0.25 needs 1.25 MHz), and the two candidates are:

- **h 0.25, BT 0.5, declared 1.3 MHz** (`DUAL_470_H25`): no filter change,
  3.08 audio channels per MHz;
- **h 0.25, BT 0.4, declared 1.2 MHz** (`DUAL_470_H25_BT04`): 3.33 per MHz,
  a mild filter change whose sensitivity cost is a bench number.

The driver's `set_tx_filter_bt` writes the rows and doubles the deviation
register for the BT ≥ 0.65 rows as the article requires.

### A narrow mode that does fit

Since a stereo block with the 24-bit stream header needs more than the 166
bits a 498 kb/s carrier gives per period, the narrow mode is redefined as
4-GFSK at **330 ksym/s (660 kb/s)**, 220 bits per block, one stereo mix.  With
the chip's kernels at inner deviation 41.25 kHz (index 0.25): passes at
**0.9 MHz** declared at BT 0.5 (0.85 at BT 0.4), 99 % OBW 426 kHz.  Two audio
channels in 0.9 MHz is 2.2 per MHz, so this mode is not itself a WMAS and
ships only on the capability of the `dual` mode (plan D11, R14).

## What it means

1. **The `dual` carrier as committed does not fit 1.2 MHz.**  The −40 dB
   point of 4-GFSK at h 0.33 sits near ±700 kHz, not ±600 kHz.  The
   options, in order of preference:
   - declare **1.3 MHz** and drop the inner deviation to **62.5 kHz** (h 0.25):
     passes with ~0 dB margin, 4 audio channels ÷ 1.3 MHz = 3.08 per MHz,
     still ≥ 3.  Costs some sensitivity (the data sheet characterises 4-GFSK
     at h 0.33; h 0.25 is inside the chip's range but the penalty is a bench
     number);
   - declare 1.2 MHz at h 0.20: 2 dB margin but a poor modulation index for
     a 4-level receiver; measure before believing it;
   - the TX filter is programmable (see above) but even BT 0.25 leaves
     h 0.33 at 1.25 MHz, and Silicon Labs advises lowering h before BT; BT 0.4
     together with h 0.25 is the way to 1.2 MHz if the bench wants it.
   Declaring 1.5 MHz is not an option: 4 ÷ 1.5 = 2.67 audio channels per MHz
   fails the WMAS density rule.
2. **`single_narrow` at 0.6 MHz is not achievable with GFSK at 498 kb/s.**
   Even 4-GFSK at h 0.25 needs 0.75 MHz, and 2 audio channels ÷ 0.75 MHz =
   2.67 per MHz fails the density rule, so a single stereo carrier cannot be
   a WMAS with this modulation family (which R14 already suspected).  The
   narrow mode survives only as a **two-mono-mix** carrier at ~0.75–0.8 MHz
   (2 ÷ 0.75 = 2.67, still short) or as a non-WMAS 200 kHz device (route
   B/C).  Its WDS table should be regenerated at 4-GFSK 249 ksym/s, inner
   31.2 kHz, when the mode is next touched; the committed 2-GFSK 500 kb/s
   table is a bench setting only.
3. The **bench** 100 kb/s table is fine for what it is.

## What to measure in step C

At each of the three tables: occupied bandwidth (99 %) and the level at
±B/2, ±0.75 B and ±B in 100 kHz RBW with a peak detector, on the TinySA or
an SDR with the module into an attenuator.  Compare with the peak column
above; the difference is the chip's filter and PA.  Then sweep the inner
deviation down (`MODEM_FREQ_DEV` is the driver's `set_deviation`) and record
the packet error rate at each step to find the h that both passes the mask
and keeps the link.
