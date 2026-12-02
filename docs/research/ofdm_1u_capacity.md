# Wideband 1U: OFDM TDD capacity design for 32 IEM + 32 mic links (2026-10-11)

Scope: the future wideband 1U (PLATFORM_PLAN D21, D23, D25, D38, D60, D61). It runs one or two
6 MHz WMAS carriers in 470-608 MHz, with OFDM TDD and bidirectional bodypacks, under the
design in `docs/disclosures/01_ofdm_two_way_packs_without_beacon.md`. The
targets are up to 32 IEM outputs plus 32 mic/instrument inputs (Spectera publishes "up to 64 audio
links (32 inputs and 32 outputs)"; that is the figure as given in the brief, not re-read here), and
about 2 ms end to end on performers' links.

**Nothing in this document is measured.** Every figure carries one of these tags:

- **[calc]**: arithmetic or a numerical model run for this document (numpy; formulas and inputs
  are given beside the number). The scripts are in `tools/ofdm_capacity/` (numpy; run each with
  python3).
- **[src: ...]**: taken from a standard, a regulation or a vendor document. Where the source was
  read today, it says so.
- **[repo]**: taken from this repository's own documents or notes, which are themselves estimates
  or lab numbers unless they say otherwise.
- **[est]**: an engineering estimate or rule of thumb, with no source checked today.

## 0. Summary

**Finding 1: one carrier cannot carry 32 stereo IEM mixes plus 32 mono mics at the target codec
rates. Two carriers can.** The required payload is 32 × 384 kb/s + 32 × 192 kb/s = 18.4 Mb/s
[calc]. One 6 MHz carrier carries 17.8 Mb/s net in a 1 ms frame at 64-QAM r3/4 if every symbol
period is data [calc, §3]. That is before uplink burst overhead, and before the uplink's lower
modulation, which the pack's lower transmit power forces.

**Finding 2: the uplink's TDMA granularity, not the total Mb/s, limits the number of mics.** Each
uplink burst spans the whole band (no per-device sub-carrier allocation) and has at least 2 OFDM
symbols (§2.3). With the disclosure's N = 256 numerology, each mic therefore
costs ≥ 90 µs of airtime per burst, even when the burst only needs to carry 240 bits [calc]. The
fix proposed here is a **shorter uplink symbol (N = 128, 25 µs)** together with a mic burst that
recurs every 2nd frame. That gives each mic about 1.8× less airtime [calc, §2.3].

**Finding 3: the binding emission limit is the PA, not the guard sub-carriers.** Digital shaping
(216 used sub-carriers in 5.425 MHz, a 1.25 µs WOLA taper and a ~60-100-tap FIR) meets the ETSI
WMAS mask with about 40 dB to spare [calc]. The −60 dB floor at ±6 to ±15 MHz then needs a PA run
about 10 dB below saturation, with crest-factor reduction (and, realistically, DPD) [calc, model].
For 250 mW mean output, that is a PA with roughly 2-2.5 W saturated output in the rack [calc/est].

**Key table: recommended modes** (per carrier; two carriers double every count) [calc from §2-§5,
latency components partly est]

| Mode | Frame | Downlink | Uplink | Per carrier | Two carriers | Latency DL / UL, analog to analog, `sb` codec | same, `fb` (0 ms) codec | Range (n = 2.5; n = 3) |
|---|---|---|---|---|---|---|---|---|
| **Performance** | 0.5 ms | 5 sym 64-QAM 3/4 | 4 slots × 50 µs, 16-QAM 1/2, every 2nd frame | 18 stereo + 8 mics | 36 + 16 | 1.75 / 2.02 ms | 1.21 / 1.48 ms | ~420 m / 150 m DL; 550 m / 190 m UL |
| Performance-1 | 0.5 ms | same | 4 slots × 50 µs, QPSK 1/2, every frame | 18 stereo + 4 mics | 36 + 8 | 1.75 / ~1.5 ms | 1.21 / ~0.98 ms | as above; UL longer |
| **Density** | 1 ms | 12 sym 64-QAM 3/4 | 8 slots × 50 µs, 16-QAM 3/4, every 2nd frame | 24 stereo + 16 mics | **48 + 32** | 2.56 / 3.02 ms | 2.02 / 2.48 ms | ~420 m / 150 m both ways |
| Density, 32 + 32 robust | 1 ms | 12 sym 16-QAM 3/4 | as Density | 16 stereo + 16 mics | **32 + 32** | 2.56 / 3.02 ms | 2.02 / 2.48 ms | DL ~700 m / 230 m |
| Single-carrier density | 1 ms | 7 sym 64-QAM 3/4 | 8 slots × 75 µs, 16-QAM 3/4, every 4th frame | 14 stereo + 32 mics | (28 + 64) | 2.33 / 5.04 ms | 1.79 / 4.50 ms | as Density |
| **Range** | 1 ms, CP 10 µs | 9 sym 16-QAM 1/2 | 4 slots × 120 µs, QPSK 3/4, every 2nd frame | 7 stereo + 8 mics | 14 + 16 | 2.47 / 3.09 ms | 1.93 / 2.55 ms | ~960 m / 300 m DL; 730 m / 240 m UL |

Ranges assume Part 74 (250 mW conducted downlink), a 50 mW pack, 2-branch receive diversity at
both ends, a 10 dB fade margin and the rule-of-thumb SNRs of §4. With the more conservative SNRs
derived from IEEE 802.11, divide the distances by about 2. All of these are estimates.

So: the **32 + 32 target is met on two carriers in the Density mode**, at about 2.5-3 ms (or
2-2.5 ms with the zero-delay `fb` codec). **Performance mode meets the ~2 ms target** with fewer
mics: 8 per carrier, 16 on two. Every mode passes the WMAS density test of ≥ 3 audio channels per
MHz [calc; §6].

## 1. Numerology and the emission mask

### 1.1 Options for a 6 MHz channel

The complex sample rate is 6.4 MS/s throughout. That gives 25 kHz bins at N = 256 and makes 1 ms
an exact number of samples (as in the disclosure). Sub-carrier counts are chosen so that the
occupied band is about 5.4 MHz, which §1.3 shows is what the mask allows. [calc]

| N | Δf | Tu | CP | Symbol Ts | CP overhead | Used sub-carriers (occupied) | Data sub-carriers per DL symbol (§2.2) |
|---|---|---|---|---|---|---|---|
| 128 | 50 kHz | 20 µs | 2.5 µs (1/8) | 22.5 µs | 11.1 % | 108 (5.45 MHz) | 96 |
| 128 | 50 kHz | 20 µs | **5 µs (1/4)** | **25 µs** | 20 % | 108 | 96 |
| 128 | 50 kHz | 20 µs | 10 µs (1/2) | 30 µs | 33 % | 108 | 96 |
| 256 | 25 kHz | 40 µs | **5 µs (1/8)** | **45 µs** | 11.1 % | **216 (5.425 MHz)** | **192** |
| 256 | 25 kHz | 40 µs | 10 µs (1/4) | 50 µs | 20 % | 216 | 192 |
| 512 | 12.5 kHz | 80 µs | 5 µs (1/16) | 85 µs | 5.9 % | 432 (5.41 MHz) | 384 |
| 512 | 12.5 kHz | 80 µs | 10 µs (1/8) | 90 µs | 11.1 % | 432 | 384 |
| 1024 | 6.25 kHz | 160 µs | 10 µs (1/16) | 170 µs | 5.9 % | 864 | 768 |

**How long the CP must be.** The CP has to hold the channel's excess delay plus, on the uplink
only, the round-trip spread. There is no timing advance; the disclosure relies on the CP for
this.

- Round trip 2d/c: 0.67 µs at 100 m, 2 µs at 300 m, 6.7 µs at 1 km [calc].
- Indoor delay spread: the IEEE 802.11 TGn channel models run up to about 150 ns rms in their
  largest-space model (model F), with excess delays around 1 µs [est; from memory of the TGn
  model set (Erceg et al., 2004); not re-read].
- Uplink CP budget with CP = 5 µs: 1.5 µs excess delay + 2 µs round trip (300 m) + 0.5 µs pack
  timing error + 0.5 µs filter transients = 4.5 µs [calc from est]. **A 5 µs CP covers a stage of
  up to ~300 m. A 10 µs CP covers ~1 km**, which matches the disclosure's "about 1 km".
- The downlink CP needs no round-trip allowance, because each pack times its FFT window from its
  own received signal. 5 µs is ample for the downlink in every mode except Range.

**The trade.** A longer CP costs overhead: 11 % at N = 256/CP 5 µs versus 20 % at CP 10 µs. A
larger N lowers that overhead for the same CP, but it lengthens the symbol. Two things suffer
from long symbols:

- **Uplink granularity.** Every uplink burst has at least 2 symbols and spans the whole band, so
  the shortest possible burst is 2·Ts: 50 µs at N = 128, 90 µs at N = 256, 170 µs at N = 512
  [calc]. One mono mic at 192 kb/s needs only 240 bits per 1 ms. With a long symbol, most of
  each burst is wasted.
- **Latency.** Symbols are the unit of the TDD layout and of the guards.

Larger N also tightens the tolerance to residual CFO and phase noise (ICI scales with offset/Δf).
That is minor here, because the pack corrects CFO digitally (D61, disclosure).

**Proposed numerology:**

- **Downlink: N = 256, CP 5 µs (Ts = 45 µs)**, with 216 used sub-carriers. Range mode uses CP
  10 µs (Ts = 50 µs).
- **Uplink: N = 128, CP 5 µs (Ts = 25 µs)**, with 108 used sub-carriers. Range mode uses CP 10 µs
  (Ts = 30 µs).

The two directions share the sample rate and the RF channel. The disclosure already allows the
two directions different CP fractions. **A different FFT size per direction is not in the
disclosure.** It is a mode constant, the same for every pack, so
it keeps one modulation per burst and no per-device allocation.

The simpler alternative is N = 128 in both directions. It costs about 10 % of downlink capacity
(80 % versus 89 % symbol efficiency) [calc]. Keeping N = 256 in both directions costs about 45 %
of uplink capacity (§2.3).

### 1.2 What the rules say (read today from eCFR and ETSI)

- **47 CFR 74.861(e)** (licensed LPAS, TV bands; eCFR version 2026-10-01, read today):
  - 470-608 MHz: **250 mW conducted** ((e)(1)(ii)).
  - Frequency tolerance 0.005 % ((e)(4)).
  - A WMAS may use **≤ 6 MHz**, which must "fall entirely within a single TV channel (2-36) that is
    available for Part 74 LPAS use under § 74.802(b)". It must have a mode with **≥ 3 audio channels
    per MHz** ((e)(5)).
  - Mean-power attenuation of **≥ 25 dB** from 50 % to 100 % of the authorized bandwidth away from
    the operating frequency, **≥ 35 dB** from 100 % to 250 %, and **≥ 43 + 10 log₁₀(P) dB** beyond
    ((e)(6); that last figure is 37 dB at 0.25 W [calc]).
  - Inside ±2.5 B, the **ETSI EN 300 422-1 V2.2.1 Figure 3 WMAS mask** applies ((e)(7)(iii)).
    Outside it, the spurious limits of clause 4.2.4.1.2 apply ((e)(7)(iv)).
- **47 CFR 15.236** (unlicensed; read today):
  - A WMAS wider than 1 MHz may radiate **100 mW EIRP** ((d)(1)(iii)), with the same ≤ 6 MHz,
    3-per-MHz and Figure 3 rules ((f)(2), (g)(3)).
  - Operation must be at least **4 km outside** the protected contour of a co-channel TV station
    (41 dBu F(50,90) for UHF, (e)).
- **ETSI EN 300 422-1 V2.2.1** (2021-11; PDF read today from etsi.org):
  - **Figure 3**, checked against the rendered figure: 0 dB inside ±B/2; −40 dB at ±B/2, falling
    linearly to −60 dB at ±B; −60 dB out to ±2.5 B. RBW is 100 kHz for 5 ≤ B ≤ 20 MHz (Table 6).
  - The limits are "relative to transmitter RF output power according to clauses 4.2.1 and 5.4.1".
    Clause 5.4.1.2.1 measures that power with **RBW ≥ 2.5 × B and an RMS detector**, so **the
    reference is total output power**, not the in-band density.
  - Emissions are measured with a **peak detector, max hold, ≥ 60 s** (5.4.3.2.1.3).
  - The occupied (99 %) bandwidth of a WMAS must be **70-100 % of B**, which is 4.2-6 MHz here
    (4.2.3.2).
  - Non-continuous (TDD) transmitters are tested in a mode with **≥ 98 % duty cycle** occupying
    every resource (5.3.2.5). **So both the rack and the pack need a continuous-transmit test
    mode, and the pack's PA has to survive it thermally at full power.**

`docs/regulatory/wmas_mask_check.md` used the highest in-band 100 kHz bin as its reference. It
chose that as the conservative reading, because the plan's transcription was ambiguous. The ETSI
text settles it: the reference is total power. For a 5.4 MHz OFDM carrier, an in-band 100 kHz bin
holds about −17.4 dB of the total power [calc: 10 log₁₀(0.1/5.425)], so the total-power reading is
about 17 dB easier than the bin reading. **The Si4463 mask check should be re-read in this light.
It is a separate item and has not been done here.**

### 1.3 What the mask implies: guard sub-carriers, shaping and the PA

The model is simulated OFDM: N = 256 at 6.4 MS/s, 8× oversampled, 64-QAM, CP 5 µs. The emulated
analyser takes the mean power in 100 kHz relative to total power and adds **+10 dB for the peak
detector with max hold** [est: for a noise-like emission, the 60 s max hold of the 100 kHz
envelope sits roughly 10-12 dB above its mean]. Levels are in dB relative to total power; the
mask is −40 at ±3 MHz, −50 at ±4.5 MHz and −60 from ±6 MHz on. Margin is the worst point
between ±3 and ±15 MHz [calc, model].

| Transmitter model | ±3.0 MHz | ±4.5 MHz | ±6 MHz | ±9 MHz | Margin |
|---|---|---|---|---|---|
| 216 used (±108), rectangular symbols, linear PA | −31 | −40 | −43 | −47 | **fails, −17 dB** |
| 216 used, WOLA 1.25 µs + TX FIR (~60 taps at 12.8 MS/s), linear PA | −74 | −120 | −133 | −147 | +40 dB |
| 216 used, WOLA + FIR (~100 taps at 12.8 MS/s), linear PA | −79 | −128 | −141 | −155 | +48 dB |
| 232 used (±116, 5.825 MHz), WOLA + FIR, linear PA | −34 | −113 | −122 | −127 | **fails at the band edge (−34 vs −40)** |
| 216, WOLA + FIR, Rapp p = 2 PA, 10 dB backoff | −46 | −48 | −53 | −70 | −7 dB |
| 216, WOLA + FIR, Rapp p = 2, 12 dB backoff | −53 | −55 | −60 | −75 | −0.5 dB |
| 216, WOLA + FIR, Rapp p = 3, 10 dB backoff | −52 | −55 | −59 | −70 | −1.4 dB |
| 216, + clip-and-filter CFR to 7 dB PAPR, Rapp p = 3, 10 dB backoff | −57 | −59 | −62 | −73 | **+1.8 dB** |
| 216, + CFR 8 dB, ideal limiter at 8 dB backoff (stands in for a perfect DPD) | −62 | −62 | −63 | −65 | +3.1 dB |

The PAPR of the shaped signal is 8.4 dB at 10⁻³ and 9.7 dB at 10⁻⁴ [calc].

What this means:

1. **Guard sub-carriers.** In the 6 MHz channel, ±108 used sub-carriers (5.425 MHz) leaves
   287.5 kHz, or 11.5 bins, from the last used sub-carrier to each channel edge. Another 8 bins
   per side lie outside the channel but below Nyquist. In all, 39 of the 256 bins are null,
   counting DC [calc]. That is enough for a short FIR to reach more than −70 dB at the edge. At
   ±116 (5.825 MHz) the filter transition is too narrow and the edge fails. The disclosure's
   ±110 (5.5 MHz) sits in between and is untested; ±108 is proposed. The 99 % bandwidth is about
   5.4 MHz, inside ETSI's 70-100 % of B [calc].
2. **Shaping is cheap and mandatory.** Bare OFDM sidelobes fail by about 17 dB, but a WOLA taper
   plus a ~60-100-tap FIR passes with about 40 dB to spare [calc].
3. **The PA sets the margin, and the binding region is the −60 dB floor at ±6 to ±15 MHz**, where
   third- and fifth-order regrowth lands. The band edge is not the problem. With a Rapp-model PA,
   the mask needs **about 10-12 dB of output backoff, plus CFR to 7-8 dB PAPR**, or about 8 dB of
   backoff with a well-linearised (DPD) PA [calc, model; a real PA's AM/PM and memory effects
   are not modelled].
4. **Rack PA size.**
   - Part 74 at 250 mW (24 dBm) mean, with 8-10 dB backoff, needs a saturated output of about
     32-34 dBm (1.6-2.5 W) [calc], plus DPD/CFR in the FPGA (§7).
   - Under 15.236 at 100 mW EIRP the same PA has about 4 dB more headroom with a 0 dBi antenna
     [calc].
   - The TX bandpass filter cannot help: the regrowth is within ±15 MHz of a carrier that has to
     tune over 138 MHz.
5. **Pack PA.** A 50 mW (17 dBm) uplink needs a saturated output of about 27 dBm under the same
   rule [calc]. For a linear class-AB stage at that backoff, efficiency is about 10-15 % [est].
6. **The 74.861(e)(6) schedule** (mean power −25/−35/−37 dB in the bands above) is far looser than
   Figure 3 for this design. **Figure 3 binds** [calc from the levels above].
7. **The ETSI spurious limit** beyond ±2.5 B is −36 dBm (30 MHz-1 GHz, Table 4). At 24 dBm that is
   −60 dBc [calc]. It is met by the same PA linearity plus the harmonic filter [est].

## 2. TDD frame for low latency

### 2.1 Structure (all within the disclosure's general form)

```
|<------------------------------------ one frame Tf ------------------------------------>|
| DL sym | DL sym | ... | DL sym | G1 | UL slot 0 | UL slot 1 | ... | UL slot U-1 | G2 |
|<------ one broadcast burst ---->|    |K x 25 us  |           |     |             |    |
  N=256, CP 5 us, 45 us each,           N=128, CP 5 us, 25 us symbols, K >= 2 per burst
  continual + scattered pilots          pack in slot n sends at  end_of_DL + G1 + n*K*25 us
```

- **Guards** G1 (DL→UL) and G2 (UL→DL) are about 25 µs each [est]. Each covers the RX/TX
  turnaround of a transceiver plus PA ramp (~10-15 µs, est), the round trip (2 µs at 300 m) and
  the TX/RX FIR group delays (~5 µs) [calc/est]. Symbol slack left over after the layout is added
  to the guards. The disclosure's one-symbol guards (50 µs) are conservative. A real turnaround
  figure for the chosen transceiver is owed.
- There are **no gaps between uplink slots.** A far pack's late tail falls in the next burst's
  CP, which §1.1 sizes for it.
- **Mic cycle R.** A pack's slot recurs every R frames (disclosure: "every second or fourth
  frame"). There are N_pos = U·R positions per carrier for D60's listen-claim-keep. Each burst
  carries R·Tf of audio. R exists to fill the burst: it sets the uplink latency (§5), not the
  downlink latency.
- The frames of both carriers are **aligned**, with the same DL/UL boundary (disclosure, §4.3).
  The two carriers' modes must therefore share their TDD timing.

### 2.2 Downlink burst (unchanged from the disclosure, sized)

- 216 used sub-carriers per symbol.
- Scattered pilots on every 12th sub-carrier, shifted by 3 each symbol: 18 per symbol. After time
  interpolation the pilot spacing is 3 bins, which resolves delays up to Tu/3 = 13 µs [calc].
- 6 continual pilots per symbol [est; the disclosure allows 4-45].
- That leaves **192 data sub-carriers** (11 % pilot overhead) [calc].
- One MCS per burst. Pilots are points of the same constellation. There is one burst-wide bit
  interleaver and no preamble.
- Payload: own QC-LDPC codewords (§7) with a CRC, then a fixed multiplex.
  - Overhead assumed in the capacity numbers: 2 % for CRC and padding, 18 bytes of control and
    sequence per burst, and 24 bits per stream per burst (8-bit descriptor + 16-bit keyed tag)
    [est].
  - A stereo mix therefore costs 384 kb/s + 24 bits per frame.

### 2.3 Uplink burst: in-symbol pilots instead of a training symbol

The disclosure's uplink burst is one known training symbol plus data symbols. The training symbol
is the largest single overhead on a short burst. The proposal here keeps K ≥ 2 symbols and puts
the channel-estimation pilots *inside* the first symbol:

| Symbol | Content (N = 128, 108 used sub-carriers) |
|---|---|
| 0 | Pilots on every 3rd used sub-carrier (36), data on the other 72. Pilot spacing of 150 kHz resolves delays up to Tu/3 = 6.7 µs, which exceeds the 5 µs CP [calc]. |
| 1 .. K−1 | data only, 108 (no pilots: see below) |

The rules this burst keeps:

- **No pilots of any kind after symbol 0** (2026-10-11): the later symbols of the burst carry
  data only.

- Pilot values are fixed points of the uplink data constellation, so the burst has one
  modulation, as the disclosure's variants already say.
- The pilot pattern's time waveform is complex-valued, and no symbol is the conjugate of another.
- Every burst has **K ≥ 2 symbols** (no slot of a single OFDM symbol).

The receiver side:

- The channel is static over a 50-120 µs burst: at 600 MHz and walking speed (2 m/s) the Doppler
  is about 4 Hz [calc].
- So the base estimates each antenna's channel once, from the symbol-0 pilots. It interpolates in
  frequency and DFT-denoises to the CP length.
- It tracks the residual phase decision-directed on the data (no pilots after symbol 0; about 0.45°
  per 25 µs symbol at 50 Hz residual CFO, to be simulated for K = 3). The pack has already
  pre-corrected its CFO digitally (disclosure).

**Data sub-carriers in a 2-symbol uplink burst** [calc]:

| Burst design | Data sub-carriers in 2 symbols |
|---|---|
| Training symbol + data symbol (disclosure, N = 128) | 104 |
| Comb pilots (every 4th sub-carrier) in every symbol | 162 |
| **Pilot-rich symbol 0 + data-only symbol 1 (proposed)** | **180** (+73 % over the training symbol) |

**Why N = 128 on the uplink.** A mono mic at 192 kb/s plus 48 bits of per-burst overhead
(CRC-16, 16-bit tag, a 16-bit slice of status and pack ID) [est] needs 240 bits per 1 ms burst
or 432 bits per 2 ms burst [calc]. Airtime per burst [calc]:

| Burst | N = 256, K = 2 (90 µs) | N = 128, K = 2 (50 µs) |
|---|---|---|
| 1 ms of audio (240 bits) | QPSK 3/4: 520 bits, 46 % used | QPSK 3/4: 259 bits, 93 % used; 16-QAM 1/2: 345 bits |
| 2 ms of audio (432 bits) | 16-QAM 3/4: 1041 bits, 41 % used | 16-QAM 3/4: 517 bits, 84 % used |
| Airtime per mic, 2 ms bursts | 45 µs per ms | **25 µs per ms** |

### 2.4 Slots per frame

The slot count follows from the frame length and the downlink share. It is laid out per mode in
§6. The quick rule [calc]:

- Usable time per frame is Tf − 50 µs.
- Each mic costs 50 µs per burst (N = 128, K = 2), or 75 µs at K = 3.
- Each downlink symbol is 45 µs.

At 1 ms that is 21 downlink-symbol equivalents. Eight 2-symbol uplink slots use 400 µs and leave
12 downlink symbols.

**Headroom for listen-claim-keep.** `slot_assignment.md` §3.7 recommends N_pos ≥ 1.25 × the
number of packs, so that a cold start of all packs seats quickly. Density mode at exactly 16
positions per carrier for 16 mics has no headroom: the first power-on is slower (a few seconds,
per that note), and later power-ons use remembered positions. A "Density-20" layout (U = 10,
20 positions) costs 4 stereo mixes per carrier (24 → 20) [calc].

## 3. Capacity

### 3.1 Net rate per MCS (one carrier, N = 256 CP 5 µs downlink format)

"Full air" means every symbol period is data. The "1 ms frame" column allows for the two 25 µs
guards (21 symbols per ms). Splits ignore uplink burst granularity, so the uplink link counts are
**upper bounds**; §3.3 has the real counts. Link costs: stereo 408 kb/s and mono IEM 216 kb/s
(downlink, including stream overhead); mic 240 kb/s (1 ms bursts, including overhead); talkback
112 kb/s (64 kb/s codec plus overhead at 1 ms bursts). [calc]

| MCS | Full air, Mb/s | 1 ms frame, Mb/s | 50/50 split: DL Mb/s (stereo / mono) · UL Mb/s (mic / talkback) | 60/40 | 70/30 |
|---|---|---|---|---|---|
| QPSK 1/2 | 4.18 | 3.95 | 1.98 (4 / 9) · 1.98 (8 / 17) | 2.37 (5 / 10) · 1.58 (6 / 14) | 2.77 (6 / 12) · 1.19 (4 / 10) |
| QPSK 3/4 | 6.27 | 5.93 | 2.96 (7 / 13) · 2.96 (12 / 26) | 3.56 (8 / 16) · 2.37 (9 / 21) | 4.15 (10 / 19) · 1.78 (7 / 15) |
| 16-QAM 1/2 | 8.36 | 7.90 | 3.95 (9 / 18) · 3.95 (16 / 35) | 4.74 (11 / 21) · 3.16 (13 / 28) | 5.53 (13 / 25) · 2.37 (9 / 21) |
| 16-QAM 3/4 | 12.54 | 11.85 | 5.93 (14 / 27) · 5.93 (24 / 52) | 7.11 (17 / 32) · 4.74 (19 / 42) | 8.30 (20 / 38) · 3.56 (14 / 31) |
| 64-QAM 2/3 | 16.73 | 15.81 | 7.90 (19 / 36) · 7.90 (32 / 70) | 9.48 (23 / 43) · 6.32 (26 / 56) | 11.06 (27 / 51) · 4.74 (19 / 42) |
| 64-QAM 3/4 | 18.82 | 17.78 | 8.89 (21 / 41) · 8.89 (37 / 79) | 10.67 (26 / 49) · 7.11 (29 / 63) | 12.45 (30 / 57) · 5.33 (22 / 47) |
| 64-QAM 5/6 | 20.91 | 19.76 | 9.88 (24 / 45) · 9.88 (41 / 88) | 11.85 (29 / 54) · 7.90 (32 / 70) | 13.83 (33 / 64) · 5.93 (24 / 52) |
| 256-QAM 3/4 | 25.09 | 23.71 | 11.85 (29 / 54) · 11.85 (49 / 105) | 14.22 (34 / 65) · 9.48 (39 / 84) | 16.60 (40 / 76) · 7.11 (29 / 63) |

Two carriers double every figure. The uplink of a real mode runs a lower MCS than its downlink,
because the pack transmits about 7 dB less than the rack and has body loss (§4). The split rows
with the same MCS both ways therefore overstate the uplink.

**Talkback tier.** A 64 kb/s mono talkback pack (a 7 kHz voice codec of the G.722 class; **not
built**, est) with R = 4 needs 304 bits per 4 ms burst. That fits one 50 µs N = 128 burst at
16-QAM 1/2 (345 bits) [calc], or about 12.5 µs of airtime per ms: **two talkback packs cost the
same airtime as one mic at R = 2.** IEM-only packs cost no uplink airtime at all.

Codec rates are from the repository: `sb384as` stereo 384 kb/s; `sb192m` mono 192 kb/s, which is
"the mono floor" after Jacob's blind test; narrower mono presets are lab-only and judged worse
[repo: PLATFORM_PLAN §4.6, codec lab notes].

### 3.2 What one carrier can and cannot do [calc]

- 32 stereo + 32 mono = 12.3 + 6.1 = 18.4 Mb/s of audio. Overheads (stream tags, uplink burst
  overhead) bring this to about 20.7 Mb/s on the air.
- One carrier at 256-QAM 3/4 in both directions has 23.7 Mb/s in a 1 ms frame, ignoring uplink
  granularity. Even then, 256-QAM on a battery pack's uplink (24 dB SNR, §4) is not realistic.
- **Not feasible on one carrier.** With the brief's "32 outputs" read as 32 audio channels (16
  stereo IEM mixes), it is still about 12.3 Mb/s + overhead, which one carrier reaches only in the
  Single-carrier density layout (14 stereo + 32 mics) with 5 ms of uplink latency.

### 3.3 Real layouts, with uplink granularity (per carrier) [calc]

Downlink N = 256 CP 5 µs; uplink N = 128 CP 5 µs, K = 2 unless noted. "R" is the mic cycle.

| Tf | DL symbols, MCS | UL slots × burst, MCS, R | Guards total | DL net Mb/s | Stereo (or mono) mixes | Mics | Two carriers |
|---|---|---|---|---|---|---|---|
| 0.5 ms | 7, 64-QAM 3/4 | 2 × 50 µs, 16-QAM 1/2, R2 | 85 µs | 11.85 | 26 (48) | 4 | 52 + 8 |
| 0.5 ms | 6, 64-QAM 3/4 | 3 × 50 µs, 16-QAM 1/2, R2 | 80 µs | 10.16 | 22 (41) | 6 | 44 + 12 |
| 0.5 ms | 5, 64-QAM 3/4 | 4 × 50 µs, 16-QAM 1/2, R2 | 75 µs | 8.47 | 18 (34) | 8 | 36 + 16 |
| 0.5 ms | 5, 64-QAM 2/3 | same | 75 µs | 7.53 | 16 (30) | 8 | 32 + 16 |
| 0.5 ms | 5, 16-QAM 3/4 | same | 75 µs | 5.64 | 12 (22) | 8 | 24 + 16 |
| 1 ms | 14, 64-QAM 3/4 | 6 × 50 µs, 16-QAM 3/4, R2 | 70 µs | 11.85 | 28 (54) | 12 | 56 + 24 |
| 1 ms | 12, 64-QAM 3/4 | 8 × 50 µs, 16-QAM 3/4, R2 | 60 µs | 10.16 | **24 (46)** | **16** | **48 + 32** |
| 1 ms | 12, 64-QAM 2/3 | same | 60 µs | 9.03 | 21 (41) | 16 | 42 + 32 |
| 1 ms | 12, 16-QAM 3/4 | same | 60 µs | 6.77 | 16 (30) | 16 | **32 + 32** |
| 1 ms | 12, 256-QAM 3/4 | same | 60 µs | 13.55 | 32 (62) | 16 | 64 + 32 |
| 1 ms | 7, 64-QAM 3/4 | 8 × 75 µs (K = 3), 16-QAM 3/4, R4 | 85 µs | 5.93 | 14 (26) | 32 | (28 + 64) |
| 1 ms, CP 10 µs | 9 (Ts 50), 16-QAM 1/2 | 4 × 120 µs (K = 4, Ts 30), QPSK 3/4, R2 | 70 µs | 3.39 | 7 (15) | 8 | 14 + 16 |
| 1 ms, CP 10 µs | 9, QPSK 3/4 | same | 70 µs | 2.54 | 5 (11) | 8 | 10 + 16 |

For comparison, with N = 256 on the uplink as well (the disclosure's numerology), the best 1 ms
layout at 64-QAM 3/4 / 16-QAM (R = 2) gives 10 stereo + 16 mics per carrier, against 24 + 16 above
[calc]. **The shorter uplink symbol is worth 14 stereo mixes per carrier at 16 mics.**

## 4. Link budget and range

### 4.1 Required SNR per MCS

Two columns are given, and neither is measured:

- **Design (rule of thumb)** [est]. BICM capacity at that spectral efficiency, plus about 1.5 dB
  for a short (≤ 2 kbit) LDPC codeword at FER ~10⁻³, plus 1-2.5 dB of implementation loss
  (channel estimation, phase noise, quantisation; more at high order). For example, Shannon gives
  0 dB for 1 bit/s/Hz and 13.2 dB for 4.5 bit/s/Hz [calc].
- **Derived from IEEE 802.11** (conservative). These are the minimum-sensitivity requirements for
  HT 20 MHz (−79, −77, −74, −70, −66, −65, −64 dBm for MCS 1-7) and VHT (−59 dBm for 256-QAM 3/4)
  [src: IEEE 802.11-2016 HT/VHT receiver minimum sensitivity tables, values from memory, not
  re-read today]. They are converted with the standard's stated basis of 10 dB noise figure and
  5 dB implementation margin, noise −101 dBm in 20 MHz, so SNR = S + 91 dB [calc]. They include
  the 5 dB margin, refer to 10 % PER on long packets with BCC, and real receivers beat them
  comfortably.

| MCS | Design SNR | 802.11-derived SNR |
|---|---|---|
| QPSK 1/2 | 3.0 dB | 12 dB |
| QPSK 3/4 | 6.0 | 14 |
| 16-QAM 1/2 | 9.0 | 17 |
| 16-QAM 3/4 | 12.5 | 21 |
| 64-QAM 2/3 | 16.5 | 25 |
| 64-QAM 3/4 | 18.0 | 26 |
| 64-QAM 5/6 | 20.0 | 27 |
| 256-QAM 3/4 | 24.0 | 32 |

### 4.2 Assumptions

| Item | Downlink (rack → pack) | Uplink (pack → rack) |
|---|---|---|
| TX power | 24 dBm conducted (74.861 limit) or 20 dBm EIRP (15.236) [src] | 17 dBm (50 mW) or 13 dBm (20 mW) [est; pro mic packs commonly run 10-50 mW, from memory, unverified] |
| TX antenna, cable | +5 dBi paddle, 2 dB cable [est] | −2 dBi body-worn whip, 6 dB body loss [est] |
| RX antenna, cable | −2 dBi, 6 dB body loss [est] | +5 dBi, 2 dB cable [est] |
| Noise | −174 + 10 log₁₀(5.425 MHz) = −106.7 dBm [calc]; pack NF 5 dB [est] → −101.7 dBm | rack NF 4 dB [est] → −102.7 dBm |
| Diversity | 2 receivers in the pack (D51) | ≥ 2 rack antennas, MRC |
| Fade margin | 10 dB (below) | 10 dB |
| Path loss | PL(d) = 27.1 dB + 10 n log₁₀(d / 1 m), at 540 MHz [calc]. n = 2.0 is open line of sight, 2.5 a cluttered venue, 3.0 obstructed or crowd [est] | same |

**Fade margin** [calc]. Flat Rayleigh fading with L-branch MRC:

| Branches | 1 % outage | 0.1 % outage |
|---|---|---|
| 1 | 20.0 dB | 30.0 dB |
| 2 | 8.3 dB | 13.4 dB |
| 4 | 0.8 dB | 3.7 dB |

The design uses **10 dB with two branches**. It is conservative where the venue's delay spread
gives frequency diversity across 5.4 MHz (the burst-wide interleaver spreads every codeword over
the whole band), and optimistic in deep body shadowing [est].

### 4.3 Range per MCS (design SNR; in brackets, the 802.11-derived SNR) [calc from est inputs]

Maximum path loss and distance at n = 2.0 / 2.5 / 3.0:

| MCS | DL, Part 74 250 mW | DL, 15.236 100 mW EIRP | UL, pack 50 mW | UL, pack 20 mW |
|---|---|---|---|---|
| QPSK 1/2 | 107.7 dB: 10.7 km / 1670 m / 485 m [729 m @2.5] | 100.7 dB: 4.8 km / 876 / 283 m | 101.7 dB: 5.4 km / 961 / 306 m [419 @2.5] | 97.7 dB: 3.4 km / 665 / 225 m |
| QPSK 3/4 | 104.7: 7.6 km / 1267 / 385 [606] | 97.7: 3.4 km / 665 / 225 | 98.7: 3.8 km / 729 / 243 [349] | 94.7: 2.4 km / 504 / 179 |
| 16-QAM 1/2 | 101.7: 5.4 km / 961 / 306 [460] | 94.7: 2.4 km / 504 / 179 | 95.7: 2.7 km / 553 / 193 [265] | 91.7: 1.7 km / 383 / 142 |
| 16-QAM 3/4 | 98.2: 3.6 km / 696 / 234 [318] | 91.2: 1.6 km / 365 / 137 | 92.2: 1.8 km / 401 / 148 [183] | 88.2: 1.1 km / 277 / 109 |
| 64-QAM 2/3 | 94.2: 2.3 km / 482 / 172 [220] | 87.2: 1.0 km / 253 / 101 | 88.2: 1.1 km / 277 / 109 [127] | 84.2: 713 / 192 / 80 m |
| 64-QAM 3/4 | 92.7: 1.9 km / 419 / 153 [201] | 85.7: 848 / 220 / 90 m | 86.7: 951 / 241 / 97 [116] | 82.7: 600 / 167 / 71 |
| 64-QAM 5/6 | 90.7: 1.5 km / 349 / 131 [183] | 83.7: 673 / 183 / 77 | 84.7: 756 / 201 / 83 [105] | 80.7: 477 / 139 / 61 |
| 256-QAM 3/4 | 86.7: 951 / 241 / 97 m [116] | 79.7: 425 / 127 / 57 | 80.7: 477 / 139 / 61 [66] | 76.7: 301 / 96 / 45 |

Reading it:

- **The links balance when the uplink runs about two MCS steps below the downlink.** A 50 mW pack
  at 16-QAM 3/4 reaches about as far as the rack's 250 mW at 64-QAM 3/4: about 400 m at n = 2.5,
  150 m at n = 3. The Density mode is built on that pairing.
- Above about 300 m, the uplink CP (5 µs) runs out before the link budget does (§1.1). Range mode
  moves to CP 10 µs.
- Unlicensed (15.236) operation loses 7 dB on the downlink against Part 74 with a +5 dBi antenna
  [calc], which is about one MCS step.
- These distances are optimistic in absolute terms: the inputs are generic, and there is no
  measured body-loss or venue data. Use them to compare MCS against each other, not to promise
  range.

### 4.4 Two carriers in one rack: realistic?

**Regulatory.** Each carrier needs its own 6 MHz TV channel:

- Part 74: a channel "available for Part 74 LPAS use under § 74.802(b)" [src].
- Unlicensed: at least 4 km outside every co-channel TV station's protected contour [src: 15.236(e)].
- 470-608 MHz holds 23 TV channels (14-36) [calc: 138 MHz / 6]. How many are free at a given
  venue varies with the market. **No market data was checked here** [unverified]. The tools are
  the FCC's TV station data, a white-space database, or a site scan. The
  rack's own scan is only shown to the operator.
- Spectera itself covers 470-608 MHz (PLATFORM_PLAN D52) and the plan notes it runs two carriers
  (D60) [repo]. That suggests two free channels are normal where such systems are used, but it is
  not evidence for any particular city.

**Technical, inside one rack** [calc from the §1.3 model]:

- With aligned frames, the rack never transmits on one carrier while it receives on the other, and
  packs never receive while other packs transmit, apart from sensing. Self-desense is avoided by
  design.
- The remaining problem is **uplink near-far between carriers.** A pack on carrier B close to the
  rack transmits while a far pack on carrier A does. B's emissions that fall into A's occupied
  band are:

  | Channel spacing | B's emissions in A, at the mask limit | B's emissions in A, simulated PA (p = 3, 10 dB backoff, CFR 7 dB) |
  |---|---|---|
  | Adjacent channels | −43.6 dBc | −53.7 dBc |
  | One channel between | −52.6 dBc | −73.4 dBc |

- An uplink at 16-QAM 3/4 needs C/I ≥ ~15.5 dB. The tolerable power difference between the near B
  pack and the far A pack is therefore:
  - adjacent channels: about 28 dB at the mask limit, 38 dB with the simulated PA;
  - one channel between: about 37 dB at the mask limit, 58 dB with the simulated PA.
- On a stage, a pack at 2 m against one at 100 m differs by about 42 dB at n = 2.5 [calc].
- **Recommendation: put the two carriers at least one TV channel apart.** Add per-slot AGC at the
  rack (the rack knows every slot's timing, so it presets the gain from that slot's previous
  burst; nothing is transmitted). Open-loop uplink power control (the pack sets its TX power from
  the downlink level it receives) would help further, but it is **not in the disclosure**.
- **Combining.** The plan is two PAs, each into its own antenna or through a low-loss combiner.
  One PA carrying both carriers would multiply the intermodulation problem of §1.3.

**Verdict:** two carriers per 1U is technically realistic and is what the 32 + 32 target needs.
Whether two separated vacant channels exist at a venue is the operator's question, and the 1U
must stay useful on one carrier (the Single-carrier density and Performance modes).

## 5. Latency

**Model** [calc; component values est]:

- Downlink = Tf (accumulating one frame of audio) + 30 µs (LDPC encode and IFFT start) + T_DL
  (the burst-wide interleaver means the pack needs the whole burst) + 100 µs (FFT of the last
  symbol, de-interleave, decode of the pack's codewords) + 50 µs playout margin.
- Uplink = R·Tf + 30 µs + K·Ts (its own burst) + 50 µs decode at the rack + 50 µs margin.
- **The uplink latency does not depend on the slot position.** Each pack lines its capture block
  up with its own slot, so every mic sees the same delay and the rack outputs each channel as it
  arrives. There is no alignment penalty between mics.
- Codec: `sb` (16+8 mixed QMF tree) 0.54 ms algorithmic; `fb` 0 ms [repo: codec lab, 2026-09-30].
- Converters (rack ADC + pack DAC, low-latency filter modes): 0.3 ms [est].

| Mode | Accumulate | Interleave (DL burst) / UL burst | Processing + margin | Radio total | + codec `sb` + converters | + converters only (`fb`) |
|---|---|---|---|---|---|---|
| Performance, DL | 0.50 | 0.225 | 0.18 | 0.91 ms | **1.75 ms** | 1.21 ms |
| Performance, UL (R2) | 1.00 | 0.05 | 0.13 | 1.18 ms | 2.02 ms | 1.48 ms |
| Performance-1, UL (R1) | 0.50 | 0.05 | 0.13 | 0.68 ms | ~1.52 ms | ~0.98 ms |
| Density, DL | 1.00 | 0.54 | 0.18 | 1.72 ms | 2.56 ms | **2.02 ms** |
| Density, UL (R2) | 2.00 | 0.05 | 0.13 | 2.18 ms | 3.02 ms | 2.48 ms |
| Single-carrier density, DL | 1.00 | 0.315 | 0.18 | 1.50 ms | 2.33 ms | 1.79 ms |
| Single-carrier density, UL (R4) | 4.00 | 0.075 | 0.13 | 4.20 ms | 5.04 ms | 4.50 ms |
| Range, DL | 1.00 | 0.45 | 0.18 | 1.63 ms | 2.47 ms | 1.93 ms |
| Range, UL (R2) | 2.00 | 0.12 | 0.13 | 2.25 ms | 3.09 ms | 2.55 ms |

Against the ~2 ms target:

- The narrowband product's measured 1.89 ms rack-to-pack [repo: PLATFORM_PLAN / link latency
  notes, 2026-10-05] is the bar.
- **Performance mode meets it in both directions with the `sb` codec.** Density meets it on the
  downlink only with `fb`.
- The **burst-wide interleaver costs T_DL**, 0.2-0.6 ms depending on the mode [calc]. That is the
  latency price of the design: the mix number may go over the air (D60) and no mix has its
  own resource blocks, but only because every codeword is spread over the whole burst.
- Spectera's published SeDAC latencies scale the same way with link count: 1.0 ms at 8 channels,
  1.6 ms at 16, 2.7 ms at 32 [src: Sennheiser Spectera spec sheet v1.2, as recorded in this
  project's codec notes 2026-09; not re-read today]. So "fewer links, lower latency" is the
  expected shape of this class of system.

## 6. Recommended operating modes

These are mode constants held in both rack and pack. The operator chooses at the rack; packs find
the mode by blind detection (the burst length differs per mode). Nothing about the mode goes over
the air. Downlink and uplink each use one MCS for every pack. Both carriers of a two-carrier rack
must use modes with the same TDD timing.

| Mode | Use | Per carrier | Two carriers | Latency DL / UL (`sb`; `fb`) | Range (design SNR, n = 2.5 / 3.0) | Audio channels per MHz |
|---|---|---|---|---|---|---|
| **Performance** (0.5 ms, DL 64-QAM 3/4, UL 16-QAM 1/2, R2) | drummers, singers, the band's own mics | 18 stereo + 8 mics (or 26 + 4) | 36 + 16 | 1.75 / 2.02 ms; 1.21 / 1.48 ms | DL 420 / 150 m, UL 550 / 190 m | 7.3 |
| Performance-1 (UL QPSK 1/2, R1) | lowest-latency mics | 18 stereo + 4 mics | 36 + 8 | 1.75 / ~1.5 ms; 1.21 / ~1.0 ms | UL longer than Performance | 6.7 |
| **Density** (1 ms, DL 64-QAM 3/4, UL 16-QAM 3/4, R2) | full production, **the 32 + 32 target** | 24 stereo + 16 mics | **48 + 32** | 2.56 / 3.02 ms; 2.02 / 2.48 ms | DL 420 / 150 m, UL 400 / 150 m | 10.7 |
| Density-robust (DL 16-QAM 3/4) | 32 + 32 with more downlink range | 16 stereo + 16 mics | 32 + 32 | same | DL 700 / 230 m, UL 400 / 150 m | 8.0 |
| Density-20 (U = 10) | Density with listen-claim-keep headroom | 20 stereo + 20 positions | 40 + 40 positions | same | same | ~10 |
| Single-carrier density (R4, K3) | only one channel available | 14 stereo + 32 mics | n/a | 2.33 / 5.04 ms; 1.79 / 4.50 ms | as Density | 10.0 |
| **Range** (1 ms, CP 10 µs, DL 16-QAM 1/2, UL QPSK 3/4, R2) | big outdoor sites, arenas | 7 stereo + 8 mics | 14 + 16 | 2.47 / 3.09 ms; 1.93 / 2.55 ms | DL 960 / 300 m, UL 730 / 240 m; CP good to ~1 km | 3.7 |
| Talkback add-on (any mode with spare slots) | crew, MD talkback at 64 kb/s | 2 talkback packs per mic slot | | ~5-6 ms UL (R4) | | |

Notes:

- **The WMAS qualifying mode.** All modes carry ≥ 3.7 audio channels per MHz, counting a stereo
  mix as 2 audio channels (ETSI's definition; PLATFORM_PLAN §3.7) [calc]. The 74.861(e)(5) test
  is met many times over.
- Mono IEM mixes cost about half a stereo mix. In Density, 46 mono mixes per carrier is the
  all-mono figure.
- These are proposals, not decisions. The numbers move with the overhead estimates (control bytes,
  tags, CRC) by about ±1 link.

## 7. FPGA and compute (brief; consistent with D23 and D25)

**Rates** [calc]:

- Downlink FFT: 256 points at 6.4 MS/s, about 25,000 FFTs/s per antenna branch.
- Uplink FFT: 128 points at 6.4 MS/s.
- Both are trivial for an FPGA. A single radix-2² pipelined core at ≥ 100 MHz handles several
  streams by time-sharing (a few DSP blocks, est).
- The rack also needs one uplink FFT per receive antenna (2-4) per carrier.

**FEC: LDPC, not convolutional.**

- K = 7 Viterbi is small (~2-5K LUT at 20 Mb/s, est) and has short traceback latency. But it is
  about 2-3 dB behind LDPC at r3/4 [est]. That is one MCS step, or 25-40 % of range at a given
  mode.
- Use a **project-designed QC-LDPC (Gallager-type)**. `ofdm_bidirectional.md` §4 says not to copy
  post-2006 standard matrices (802.11n/ac).
- Decode with layered min-sum, 8-10 iterations.

**Latency drives the decoder size, not the throughput.** The burst-wide interleaver means no
codeword is complete before the last symbol.

- The **pack** only needs the codewords that hold the control fields and its own mix: 2-3
  codewords of 1-2 kbit. It can skip the rest. Decoding them in under ~100 µs is a small,
  partially parallel decoder [est].
  - This departs from the disclosure's wording ("every pack decodes the whole burst"), but it
    changes nothing on the air. FFT, channel estimation and de-interleaving still run over the
    whole burst.
- The **rack** decodes 16 short uplink codewords per frame per carrier (8 per frame at R2) of about
  500 bits each, and encodes the downlink: about 10-14 Mb/s of payload per carrier [calc].

**Rough resources per carrier** [est]:

| Block | LUT | DSP | RAM |
|---|---|---|---|
| FFT + sync | 5-8K | 10-20 | |
| Channel estimation, equaliser, demapper | 3-5K | 10-20 | |
| LDPC encoder + decoder | 10-20K | | BRAM |
| Interleaver (≤ 22 kbit per downlink burst) | | | BRAM |
| TX FIR + WOLA | | 5-10 | |
| CFR + DPD forward path (rack only) | | 10-20 | |

DPD adaptation runs on a CPU. Two carriers with 2-4 rack receive antennas, plus the 32-channel
codec (8-16 DSP, D25), comes to roughly **60-90K LUT and 80-150 DSP**. That sits inside D23's
"50-100K LC, 50-150 DSP" class (ECP5-85, Artix-7 A100T, Zynq-7020) [est].

**Pack: one carrier, receive plus a short uplink burst, partial decode.** Roughly 15-25K LUT and
20-40 DSP: an ECP5-25/45, a Lattice Certus-NX or an Efinix Titanium class part (D25) [est]. The
codec stays on the pack MCU (D50).

**Clocks.** The rack uses an external synthesizer (no FPGA delay-line clock). The pack's TCXO runs
free, with all CFO and SCO correction digital (disclosure; D61).

## 8. Pack power against the battery target

**Targets in the plan** [repo]:

- 2×AA (mostly NiMH) through a boost converter. The requirement is equal or better runtime than
  Shure P3RA ("up to 7 h") and Sennheiser EK IEM G4 ("approx. 4-6 h"), both checked on maker pages
  2026-10-06.
- The narrowband pack is estimated at ~0.35 W and 9.5-17 h (unmeasured).
- D25 estimated a wideband pack at **1-2 W** (FPGA 0.5-1 W + transceiver 0.5-1 W).

**Energy available** [calc]: 2 × 1.2 V × 1.9-2.0 Ah ≈ 4.6-4.8 Wh, or about 4.0-4.2 Wh at 88 %
boost efficiency (est). Seven hours therefore allows **≤ 0.58 W average**.

**Estimate for the wideband two-way pack** [est, every line]:

| Load | Average |
|---|---|
| RX RF: LNA, I/Q demodulator, synthesizer, baseband filters; synthesizer stays on (same-frequency TDD), LNA and ADC gated off outside the downlink burst (45-55 % of the frame) | 0.20-0.40 W |
| Dual I/Q ADC, ~13 MS/s | 0.02-0.04 W |
| Low-power FPGA: FFT + sync + equaliser every symbol, partial LDPC decode, clock-gated between bursts | 0.10-0.25 W |
| Pack MCU (RT1062 at reduced clock: codec, control) | 0.05-0.10 W |
| Audio: DAC + headphone amp + mic ADC | 0.06-0.08 W |
| TX: PA at 17 dBm mean, ~10-15 % efficient (~0.4-0.5 W while keyed) + upconverter, at 2.5-5 % duty (one 50 µs burst per 1-2 ms) | 0.02-0.04 W |
| Display, regulators | ~10-15 % |
| **Total** | **≈ 0.6-1.0 W** |

That is **about 4-7 h on 2×AA NiMH** [calc from est]. It is below D25's 1-2 W only if three things
all hold:

- TDD duty-cycling of the receive front end;
- decoding only the pack's own codewords;
- a low-power FPGA and synthesizer, not an SDR transceiver chip. AD9361-class parts draw too much
  for this budget [est, from memory].

Even then, the 7 h target is met only at the low end. Options, in order:

1. Measure the receive chain early. It is the largest and least certain line.
2. Offer a Li-ion pack variant: one 2,500-3,000 mAh cell is about 9-11 Wh, or 8-17 h at the same draw and 90 % conversion
   efficiency [calc].
3. Accept a shorter runtime for the two-way pack than for the IEM-only pack, as D25 already
   anticipates.

The uplink transmitter is not the problem: under 0.05 W average [est]. An IEM-only wideband pack
skips the TX line and the mic ADC.

## 9. Design-constraint check

| Constraint | How this design keeps it |
|---|---|
| No beacon or preamble from the base | The downlink burst is data symbols only, with DVB-T-style continual and scattered pilots inside every symbol. The pilot-rich first symbol exists **only on the uplink**, sent by the pack, never by the base. |
| No per-device sub-carrier allocation; one modulation per burst, mode-wide | Every uplink burst spans all 108 sub-carriers. One downlink MCS and one uplink MCS per mode, for every pack, chosen by the operator. Pilots are points of the burst's constellation. The burst-wide downlink interleaver is kept. |
| No slot assignment over the air | Slots are D60's listen-claim-keep. R and U are mode constants. Positions = U·R. |
| No separate control-channel modulation | Control fields sit in the downlink codewords; status sits in the pack's own uplink codeword. |
| No oscillator tuned from pilots | Pack CFO and SCO are corrected digitally and pre-corrected on the uplink. Per-slot rack AGC is a receiver setting, not an oscillator. |
| No slot of a single OFDM symbol | K ≥ 2 in every mode. |
| No sequence + conjugate | Uplink pilots are complex-valued and never conjugate-paired. |

**New items not covered by the disclosure:**

- different FFT sizes for downlink and uplink;
- the pilot-rich first uplink symbol replacing the training symbol (the disclosure's variants
  cover "known values that are points of the uplink data constellation", but not this layout
  explicitly);
- per-slot AGC presets at the rack;
- optional open-loop uplink power control;
- partial codeword decoding at the pack (a receiver-internal choice).

Each could go into a follow-up disclosure; the first two are the ones that matter for capacity.

## 10. Open items

1. **PA linearity** is the cost driver. Get a real PA's AM/AM-AM/PM data, add DPD to the model, and
   confirm the −60 dB floor at ±6 MHz. Also confirm the continuous-transmit test mode is thermally
   safe at full power in both units.
2. **Transceiver TX/RX turnaround time.** It sets G1 and G2 (assumed 25 µs).
3. **Required SNRs** for the actual LDPC code and the actual receiver (the design column is a rule
   of thumb). Also the short-codeword penalty of 500-bit uplink codewords.
4. **Venue data**: delay spread, body loss and path-loss exponent. The range table is a comparison
   tool only.
5. **Vacant-channel counts** in target US markets for two separated channels.
6. **The Si4463 mask check** used the in-band-bin reference, and ETSI's total-power reference is
   ~17 dB easier for wide carriers. Re-read that note (separate task).
7. The overhead estimates (control bytes, tags, per-burst uplink overhead) move the link counts by
   about ±1 per carrier. Fix them when the stream frame for the wideband PHY is written
   (PLATFORM_PLAN §4.4).
