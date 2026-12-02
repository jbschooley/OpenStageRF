---
title: "A frameless sub-band ADPCM codec shaped for a block radio link: a zero-bit top band, a step-size field over the coded bands only, encoder-only in-band noise feedback through a bandwidth-expanded LPC of the band's own input (floating point, batched, and a bit-exact integer form with an FPGA unit), fixed loading thresholds per link profile, and 10-bit lowest-band allocations (second version)"
author: "Anonymous"
date: "2026-10-16"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

**Revision note.** This is the second version of a disclosure whose first version was published
on 2026-10-11 under the title "A frameless sub-band ADPCM codec shaped for a block radio link:
fixed bits per 4-sample group, a mixed 16/8-tap QMF tree, stereo side information in the
protected block descriptor, a step-size field inside the block's error-correcting codeword
applied in every block at both ends, and a decoder that freezes on loss". Both versions are
disclosed; the first remains prior art for everything it describes, and all of it still applies
here unless this version says otherwise. New in this version:

1. The highest band (18-24 kHz) of both channels gets **zero bits**; its bits go to lower bands.
2. The per-block step-size field **cycles over the coded bands only**.
3. An **encoder-only, in-band noise feedback** on the lowest band of each channel, through the
   bandwidth-expanded inverse of a short LPC of the band's own input. Nothing is sent; the decoder
   is unchanged. The first version's entry "noise-feedback coding, tried, not used" is superseded
   as a description of the method; the measurements it reports stand.
4. A **cheaper form** of that feedback and a **fully integer form** specified bit for bit, with a
   programmable-logic unit.
5. Fixed step-table **loading thresholds** of 0.375 instead of 0.5, as a separate link profile.
6. **Higher-rate allocations** with a 10-bit lowest band.
7. A **link-profile identity** per codec table, and measured costs.

## Field

Low-delay audio coding for wireless in-ear monitors and similar links, where each stereo mix gets
a fixed few hundred kb/s of a shared radio carrier, the whole chain stays near two milliseconds,
and the receiver is a battery-powered microcontroller. This version concerns how the fixed bits
are spent across the frequency bands, how the per-block state field is cycled when some bands
carry no bits, and how the transmitter alone can move the coding noise under the signal's
spectrum without changing the bitstream or adding delay.

## Background and problem

The codec of the first version spends fixed bits on every band of a four-band QMF tree, for
example 8, 5, 2, 2 bits per band sample on channel A and 6, 4, 2, 2 on channel B (31 bits per
group of four samples, 372 kb/s). Measurements since showed 48 kb/s going to 18-24 kHz, 38 to
56 dB under the whole signal, while the 2-bit 12-18 kHz band is the worst band on most tracks. The lowest band (0-6 kHz) codes with one
step, set by its loudest content, usually the bass; its flat noise sits over the quiet 3-6 kHz
part, where it is heard. Segmental SNR scores every placement of noise alike, so a masked
noise-to-mask ratio is used to rank changes that move noise. The constraints remain: constant
bits per group, no frames, no lookahead, no added delay, no new side information.

## Summary

The top band of both channels is given zero bits. A zero-bit band codes nothing, decodes as
silence, and its band coder never moves; after a stereo-domain switch it is put back to its
power-on state. The filter tree then acts as the codec's low-pass (−3 dB at about 17.2 kHz). The
four freed bits go to the middle bands: A [8,6,3,0] / B [6,5,3,0] as the default, and
A [8,5,4,0] / B [7,4,3,0] as an operator-selected mode for good signal conditions. Below 18 kHz
every track measured the same (within 0.1 dB) or better. The step-size field now cycles over the
coded bands only.

The encoder may additionally feed the lowest band's coding error back into that band's own
quantiser input: the coder is given u = x + Σ c~k~·e[n−k], with `e = recon − x` the
reconstruction minus the original band sample, and 1 − Σ c~k~ z^−k^ = A(z/γ), where `A` is a
4th-order LPC of the band's own input and γ is fixed. The coding error becomes the quantiser's
white noise coloured by the band's own spectral envelope. Nothing is sent and no delay is added.
On a masked noise-to-mask measure it improved every reference track by 1.4 to 5.5 dB. A form that
fits the LPC every 64 band samples from a batched autocorrelation scores the same within 0.06 dB
at +1.8k instead of the first build's +5.0k cycles per stereo mix-block, and a fully integer form,
specified here bit for bit, scores the same within 0.10 dB and runs without a floating-point unit
and in an FPGA beside an 8-mix encoder. Loading thresholds of 0.375 (a separate link profile) gave
2.9 to 5.2 dB with the feedback. A 528 kb/s allocation with a 10-bit lowest band, three per
~2 Mb/s carrier, scores 10 dB better on the masked mean than the 372 kb/s default.

## General form of the method

1. The codec of the first version is used (fixed bits per group of a few samples, a QMF tree,
   backward-adaptive band coders with fixed bit depths and leaky log-domain steps, adaptive
   stereo, a per-block step-size field).
2. A fixed allocation table, chosen per link profile, gives **zero bits** to one or more bands
   (here the top band of each channel) and spends those bits on other bands, keeping the bits per
   group constant.
3. A zero-bit band emits no bits. Its decoder output is zero, its coder state never changes, and
   after a stereo-domain switch both ends set it to its power-on state.
4. The per-block step-size field cycles in a fixed order over the **coded** bands only: block
   number modulo the number of coded bands selects the n-th coded band.
5. Optionally, in the encoder only, one or more bands (here the lowest band of each channel) get
   a noise-feedback stage of their own:
   1. an autocorrelation of that band's own input samples is kept, exponentially decayed, either
      updated every sample or accumulated over a batch of samples and then decayed and added;
   2. every fixed number of band samples, a lag window and a small white floor are applied and an
      LPC of a fixed order is fitted by Levinson-Durbin; if a reflection coefficient reaches a
      magnitude of 1, the recursion stops and the lower-order fit is kept;
   3. the feedback taps are the LPC coefficients scaled by γ^k, with γ fixed per preset;
   4. before each band sample `x` is coded, the coder is given `x` plus the taps applied to the
      past coding errors, with the feedback bounded to the quantiser's current range;
   5. after coding, the new coding error is the coder's reconstruction minus the original band
      sample `x`, and it enters only that band's own error history.
6. The arithmetic of step 5 may be floating point, or integer throughout with fixed widths and
   roundings, so that every implementation codes the same bits.
7. Nothing about the feedback is sent; the ordinary decoder decodes the stream unchanged.
8. Optionally, the step adaptation's fixed multiplier table is built with different loading
   thresholds; a changed table is a new link profile, which the operator chooses for a carrier.
9. Every allocation or step table that changes what the decoder must do has its own announced
   link-profile identity, so a receiver that does not run the same codec mutes.

Each of the following is also disclosed on its own and in any combination:

- A band given zero bits and not coded in a fixed-bits-per-group sub-band ADPCM codec, its bits
  moved to other bands, with the QMF tree's own transition band as the low-pass.
- A zero-bit band coder that never moves and is reset to its power-on state at a stereo-domain
  switch, keeping encoder and decoder bit-exact.
- A per-block state field that cycles over the coded bands only.
- Encoder-only noise feedback in a backward-adaptive sub-band ADPCM loop: the reconstruction
  minus the original band sample, filtered by A(z/γ) from an LPC of the band's own input, into
  that band's own quantiser only, bounded to the quantiser's range.
- A lag window including λ^(k/2), making exponentially weighted running sums an exact
  autocorrelation; a Levinson-Durbin recursion that stops at the last stable order.
- A batched autocorrelation (16 samples' lag products added to sums decayed by λ^16).
- An integer shaper: 18-bit Q14 taps, 24-bit errors, an 18-bit autocorrelation input, a decay
  by two shifts, a block-floating Q27 Levinson-Durbin with truncating division whose stop test
  is the division's own overflow test.
- A time-shared, microcoded unit in programmable logic running that integer shaper for many
  channels, bit-exact with the software.
- Fixed step-table loading thresholds at 0.375 of the level count, as a link profile.
- A 10-bit lowest band in a stereo or mono allocation with a zero-bit top band, the lowest two
  bands of every mix under one codeword per block.

## Detailed description (one embodiment)

What follows is one embodiment; the numbers in it are examples of the general form above.
Section references "v1 §n" point to the detailed description of the first version.

### 1. The base codec, briefly

As in the first version: 48 kHz, 24-bit samples, groups of 4 samples per channel (83.3 µs);
pre-emphasis `x[n] − 0.6·x[n−1]`; a QMF tree with a 16-tap prototype at the 12 kHz split and
8-tap prototypes at the 6 and 18 kHz splits (0.54 ms), four 6 kHz bands, one sample per band per
group (v1 §2); per band a µ-law (µ = 8) companded quantiser, a pole-zero predictor adapted by
leaky sign-sign LMS on the reconstruction, and leaky log-domain step adaptation (v1 §3); adaptive
mid/side, left/right or right/left stereo with 2-bit side information in the protected block
descriptor (v1 §5); a 5-bit step-size field per block, inside the mix's BCH codeword and keyed
tag, applied in every block at both ends with the encoder snapping its own step to the sent value
(v1 §6); and a decoder that outputs zeros and moves no state for a group that never arrived
(v1 §8). The link sends a 333 µs block every 333 µs, four groups per mix, and protects each
group's lowest-band bits, the descriptor, a tag and the step field with a shortened
two-error-correcting BCH code over GF(2^7) (v1 §7).

### 2. Allocations with a zero-bit top band

Bits per band sample, bands 0-6 / 6-12 / 12-18 / 18-24 kHz:

| Allocation | Channel A | Channel B | Bits per group | Protected bits per group | Use |
|---|---|---|---:|---:|---|
| first version's default | 8,5,2,2 | 6,4,2,2 | 31 | 14 | replaced |
| zero-top, default | 8,6,3,0 | 6,5,3,0 | 31 | 14 | default mode |
| zero-top, clear | 8,5,4,0 | 7,4,3,0 | 31 | 15 | operator-selected mode for good signal |

Rate 372 kb/s plus the 15 kb/s step field in every row. The allocations were picked from a sweep
of all 147 allocations with 0 or 1 bit in each top band (measured, fixed point, four
recordings): bits in 12-18 kHz help most (2-9 dB of worst-band noise-to-signal on three of four
tracks; putting all four bits into 0-12 kHz gained about 0); a 1-bit top band is worse than none,
because its noise leaks into 12-18 kHz through the 8-tap split and it does not code 18-24 kHz well
enough to cancel the tree's aliasing; one more bit in channel B's band 0 buys about 2 dB of
A-weighted noise-to-mask on dense material.

### 3. The zero-bit band in encoder and decoder

```
encoder, per group, per channel, band k = 0..3:
    if bits[k] == 0: emit nothing; do not call the band coder      (its state never moves)
    else: code the band sample, emit bits[k] bits
decoder, per group:
    if bits[k] == 0: band sample = 0; do not call the band coder
    else: decode bits[k] bits
both ends, at a stereo-domain switch:
    transform every coded band's linear state as in v1 section 5
    put every zero-bit band coder back to its power-on state
```

The zero-bit band still passes zeros through the synthesis bank and the stereo statistics. In the
fixed-point build, where each band coder keeps its difference history in a ring buffer, the
zero-bit band's ring position follows its coded partner before the reset, so that the pair's
histories stay aligned in the transform. A host test runs an encoder and a decoder through step
fields, side information and L/R to M/S to R/L switches for four allocations and checks that the
pair stays bit-exact and that the zero-bit coders never move. On loss the frozen decoder of v1 §8
freezes the zero-bit band as every other band.

Both ends get cheaper: two of eight band coders are skipped. On a 798 MHz Cortex-M7 (for example
an i.MX RT1176) one stereo mix per 333 µs block measured, mean, 17 389 encode and 15 727 decode
cycles for the default zero-top allocation against 20 191 / 18 491 for the first version's
default.

### 4. The step-size field over the coded bands

The field's content and application are as in v1 §6 (5 bits, `value(f) = floor + 0.5·f`, applied
in every block at both ends before the block's first group). Only the choice of band changes:

```
coded      = [k for k in 0..8 if bits[k] != 0]   # A's bands 0-3 are 0..3, B's are 4..7
band(p)    = coded[p mod length(coded)]           # p = the block's 32-bit period number
```

For both zero-top allocations `coded = [0, 1, 2, 4, 5, 6]`, so a decoder that is out of step gets
every coded band's step back within 6 blocks (2.0 ms) instead of 8. With every band coded the
rule reduces to the first version's `p mod 8`. The field is applied in every block, never only
after a loss, and carries a step only; the order depends only on the allocation table.

### 5. Fit on the link and profile identity

The block layout depends on the codec only through its bits per group, its field bits and its
protected bits, so the air plan is unchanged: 4 × 31 + 5 = 129 codec bits plus 14 BCH parity
bits, 143 bits per block per stereo mix; two stereo mixes per block on a carrier of about 1 Mb/s.
In the default allocation the mix's BCH data is descriptor 8 + tag 8 + 4 × 14 protected + field 5
= 77 bits; in the clear allocation 81, still one shortened codeword of the same code. The clear
allocation's longer codeword fails slightly more often at high bit error rates (about 12 % more
concealed groups at 3·10^-3), hence a separate mode for good conditions.

Two allocations with the same bit counts build the same block plan: a receiver running the other
allocation would pass every block check and decode garbage. Each allocation (and each step table,
section 11) is therefore its own link-profile family; the link's announcement carries the profile
identifier in force, and a receiver that does not support it mutes. The operator chooses the mode
for each carrier; nothing selects it automatically from device type, mix type or signal measures.

### 6. The filter tree as the low-pass; measured quality of the zero-top allocations

With the top band silent, the tree's 8-tap second split sets the band edge: measured on tones at
−12 dBFS, −0.8 dB at 16 kHz, −2.6 dB at 17 kHz, −8.5 dB at 18.5 kHz, −21.2 dB at 20 kHz, −59.6 dB
at 22 kHz. A tone above 18 kHz leaves an image mirrored about 18 kHz (−6 to −10 dB relative to the
tone between 18.5 and 20 kHz); on music the response to content above 17 kHz, measured below
16.5 kHz, was −73 to −94 dBFS, about 34 dB under the codec's own noise on the loudest track.

Reference recordings (48 kHz): R, a dense rock track; P, a piano track; O, an orchestral track;
S, a synthesiser recording; N (section 10), a synthesiser-notes excerpt. Fixed point, measured;
band NMR is noise over signal in 6 kHz FFT bands over active 20 ms frames.

| Codec | segSNR R / P / O / S | segSNR below 18 kHz | Worst band 0-18 kHz (dB) |
|---|---|---|---|
| first version's default | 36.0 / 43.2 / 38.0 / 42.4 | 36.2 / 44.0 / 38.0 / 43.0 | −6.5 / −2.1 / −5.8 / −15.0 |
| zero-top default | 36.7 / 41.7 / 37.9 / 41.2 | 37.3 / 43.9 / 38.4 / 43.7 | −11.4 / −3.7 / −11.2 / −18.8 |
| zero-top clear | 37.3 / 41.8 / 38.7 / 41.3 | 38.0 / 44.1 / 39.4 / 43.8 | −12.5 / −4.1 / −11.2 / −18.6 |

In a blind listen all allocations sounded good, the clear one slightly better.

### 7. Encoder-only in-band noise feedback

**Structure.** For each coded band sample `x` of a shaped band (24-bit integer scale), the band
coder is given a target `u` instead of `x`, and the coding error is fed back:

```
u      = clamp( x + clamp(fb * 2^23, -range, +range), -2^24, +2^24 )
         fb    = c[0]*e[0] + c[1]*e[1] + c[2]*e[2] + c[3]*e[3]   # e[0] newest, summed in this order
         range = levels * step                                    # the quantiser's current range
(code, recon) = band_coder.encode(u)                              # the ordinary ADPCM band coder
e_new  = clamp( (recon - x) / 2^23, -1, +1 )                      # reconstruction minus ORIGINAL x
push e_new into e[]                                               # this band's own history only
```

With 1 − Σ c~k~ z^−k^ = A(z/γ), `recon − u = q` (the quantiser's own error, roughly white) and
`e = recon − x`, the coding error is E(z) = Q(z) / A(z/γ): white noise coloured by the band's
own envelope 1/A, flattened by γ. The ADPCM predictor is untouched: it runs on the
reconstruction, and the shaping filter is a separate filter that never serves as the predictor
and is never derived from it. The error fed back is the total coding error against the original
band sample, and the same single filter acts on it; the input and the reconstruction are never
filtered separately.

**The shaping filter, first form** (single-precision floating point):

```
lambda = 1 - 2^-7                            # forgetting factor, ~10.7 ms at the 12 kHz band rate
on each band sample x (after it was coded):
    xf    = x / 2^23
    r[k]  = lambda*r[k] + xf*xp[k]           # k = 0..p; xp[0] = xf, xp[k] = past inputs
    every 16 band samples (1.33 ms): refit()
refit():
    rw[k] = r[k] * lag[k]                    # k = 0..p
    rw[0] = rw[0]*1.0001 + 1.28e-8           # white floor: a band under about -100 dBFS fits flat
    Levinson-Durbin on rw to order p:
        at step i: k_i = (rw[i] - sum_j a[j]*rw[i-j]) / err
        if not (|k_i| < 1): stop, keep the order i-1 fit
        update a[], err = err*(1 - k_i^2)
    c[k-1] = a[k] * gamma^k                  # k = 1..p, gamma = 0.7
```

lag[k] = λ^(k/2)^ · exp(−(w·k)²/2) with `w = 2π·60 Hz / 12 kHz`. The λ^(k/2) factor makes the
running sums the exact autocorrelation of the exponentially windowed signal, which is positive
definite; without it the fit of a pure tone met |k| ≥ 1 at order 2. The Gaussian factor widens
the envelope's peaks. In the embodiment `p = 4` and only band 0 (0-6 kHz) of each channel is
shaped, each channel with its own shaper; no band's or channel's error feeds another's quantiser.
Until the first refit the taps are zero.

**What does not happen.** A reflection coefficient of magnitude 1 or more only stops the
recursion at the order before it; no threshold on a reflection coefficient turns the feedback
off, and nothing ramps it. γ and the order are fixed for the preset, not set by signal level or a
classifier. Nothing is sent, the bits per group are unchanged, and only past samples are used.
The feedback drives nothing but its band's own quantiser input: no transient or pre-echo
detection, no second coder of the error.

**Bound, switch, reset.** The feedback term is clamped to the quantiser's current range and the
stored error to ±1 of full scale. At a stereo-domain switch each shaper's error history is
cleared; its autocorrelation and taps are kept. A codec reset sets every shaper to its initial
state. A host test keeps the unmodified decoder in step with the shaped encoder; no new link
profile is needed.

### 8. The cheaper shaper (batched autocorrelation, refit every 64)

On the processor most of the first form's cost was per-sample work (the running autocorrelation
and float-integer conversions) and call overhead, not the fit. The cheaper form changes how the
same filter is computed, not what it is derived from:

- **Batched autocorrelation.** The last p + 16 band inputs are kept; every 16 band samples the
  lag products of the 16 new samples are summed at once, and each sum r[k] is decayed by λ^16 and
  the batch sum added. This equals the running window to within the measure's noise.
- **Refit every 64 band samples** (5.3 ms) instead of 16: refit rates from 16 to 128 band
  samples scored within 0.1 dB of each other.
- **Integer feedback.** Taps in Q28, errors in sample units, a 64-bit sum; 18-bit Q14 taps
  measured no loss (worst +0.02 dB).
- **γ = 0.75** (0.7 in the first form): slightly better on two tracks, free on a processor because
  γ^k is applied once per fit.
- The shaped band is coded out of line so that unshaped bands cost one test; the range bound is
  computed in 32-bit arithmetic, only when the feedback passes a power-of-two floor of it (the
  same bound).

Masked NMR total (dB, lower is better; measure of section 10), R / P / O / N / S, measured:

| Encoder | Masked NMR total | worst difference to the first form |
|---|---|---|
| no feedback | −21.2 / −15.0 / −12.0 / −9.8 / −13.1 | +5.5 |
| first form (order 4, γ 0.7, refit 16, float) | −22.6 / −20.5 / −15.1 / −12.5 / −15.2 | 0 |
| cheaper form (order 4, γ 0.75, batch 16, refit 64, integer feedback) | −22.6 / −20.8 / −15.1 / −12.5 / −15.4 | +0.06 |
| cheaper form at order 2 | −22.6 / −20.6 / −15.2 / −12.2 / −15.1 | +0.30 |
| fully integer form (section 9), order 4 | −22.6 / −20.8 / −15.0 / −12.4 / −15.6 | +0.16 |

The measure moves by ±0.3-0.4 dB on N and S between arithmetically equivalent builds, so these
differences are not findings. Order 3 scored like order 4; order 1 was 2.4 dB short of the first
form but still better than no feedback; shaping channel A only lost 4.5 dB on the piano track.
Under bit errors concealment and correction were identical to the unshaped encoder (at 10^-3, 208
concealed groups for each), and the segmental SNR differences were the clean ones.

### 9. The fully integer shaper (bit-exact specification)

After construction this shaper uses no floating point. `>>` is an arithmetic shift right (floor);
`sat(v, n)` = clamp(v, −(2^n − 1), 2^n − 1); all arithmetic is exact within the widths given.

**Constants.** P = order (4; 2 in a cheaper variant); HOP = 64; batch B = 16; G~k~ = γ^k^ in Q15:
for γ 0.75, G = 24576, 18432, 13824, 10368 (in general G~1~ = round(γ·2^15^),
G~k+1~ = (G~k~·G~1~ + 2^14^) >> 15); LAG~1..4~ = 32624, 32448, 32241, 32004 (Q15); FLOOR = 220.

**State** per shaper, reset to zero: errors e~1..P~ (24 bits, e~1~ newest); taps c~1..P~
(18 bits, Q14); autocorrelation inputs xb[0..P+16) (18 bits); `pos` (initially P); sums r~0..P~
(43 bits: |r| < 2^41.1^); refit counter `cnt` (6 bits). About 760 bits at order 4.

**Target**, before band sample x is coded (K = the band coder's current range, levels · step):

```
F      = (c_1*e_1 + ... + c_P*e_P) >> 14            products 41 bits, sum 43 bits
target = clamp(x + clamp(F, -K, K), -2^24, 2^24)
```

**Update**, after it is coded to `recon`, in this order:

```
e_P..e_2 <- e_(P-1)..e_1;   e_1 = clamp(recon - x, -2^23, 2^23 - 1)
xb[pos] = clamp(x, -2^23, 2^23 - 1) >> 6;   pos += 1
if pos == P + 16:                                       (every 16 samples)
    for k = 0..P:  s_k = sum over i = P..P+15 of xb[i]*xb[i-k]       18 x 18 products
                   r_k = r_k - (r_k >> 3) + (r_k >> 7) + s_k         (x 0.8828, about lambda^16)
    xb[0..P) = xb[16..16+P);   pos = P
cnt += 1;  if cnt == 64: cnt = 0; refit                 (after the batch of the same sample)
```

**Refit** (the taps are used from the next sample on):

```
W0 = r_0 + (r_0 >> 13) + 220
n  = bitlength(W0) - 31                                 puts W0 in [2^30, 2^31)
norm(v) = n >= 0 ? sat(v >> n, 31) : clamp(v, -L, L) << -n,  L = (2^31 - 1) >> -n
R_0 = norm(W0);  R_k = (norm(r_k) * LAG_k) >> 15,  k = 1..P
a_1..a_P = 0 (Q27);  E = R_0
for i = 1..P:
    acc = R_i * 2^27 - sum over j = 1..i-1 of a_j * R_(i-j)          64 bits
    if |acc| >= E * 2^27: stop (|k| >= 1, or E = 0); keep a as it is
    k   = acc / E, truncated toward zero                              28-bit quotient
    a_j = a_j - ((k * a_(i-j) + 2^26) >> 27),  j = 1..i-1   (all from the old a)
    a_i = k
    E   = E - ((E * ((k*k + 2^26) >> 27) + 2^26) >> 27)
c_k = sat((a_k * G_k + 2^27) >> 28, 17),  k = 1..P                    Q27 x Q15 -> Q14
```

At a stereo-domain switch e~1..P~ = 0 and nothing else. The stop test is the comparison the
division would overflow on, so a restoring divider needs no separate overflow check, and it is
exactly |k| ≥ 1: it only stops the recursion. The tap and normalisation saturations bound values
and never depend on a reflection coefficient. Measured: a Python model written from this text
reproduces the software target for target and tap for tap on 480 000 band samples of 16
interleaved channels (tones, filtered noise, full-scale squares, clicks, chirps, DC, fades,
silence) at orders 4 and 2; the host, an emulated Cortex-M7, an emulated Cortex-M33 and an
emulated Cortex-M3 (no FPU) build of the encoder wrote identical bits over 3 100 blocks of each of
three recordings; the per-block path contains no floating-point instruction.

### 10. Measured quality of the noise feedback

**The measure.** The coding error is scored against a masking threshold computed from the
reference: a simplified ITU-R BS.1387 FFT model (2048-sample Hann window, ear weighting,
quarter-Bark bands 80 Hz-18 kHz, fixed-slope spreading, threshold in quiet). Reported: total NMR (10 log of the mean noise-to-mask ratio) and
the share of frames whose worst band exceeds 1.5 dB ("disturbed frames"). Two 320 kb/s perceptual
transform codecs score −20.5 to −28.7 dB with 0-0.3 % disturbed frames.

| Encoder | Masked NMR total (dB) R / P / O / N / S | Disturbed frames % | segSNR (dB) |
|---|---|---|---|
| 320 kb/s transform codec (reference) | −24.4 / −26.2 / −25.8 / −28.7 / −28.6 | 0.0 / 0.0 / 0.0 / 0.0 / 0.3 | 26.3 / 31.9 / 29.2 / 40.5 / 35.9 |
| zero-top default | −21.2 / −15.0 / −12.0 / −9.8 / −13.1 | 0.0 / 3.0 / 5.8 / 19.5 / 6.7 | 36.7 / 41.7 / 37.9 / 43.1 / 41.2 |
| + feedback | −22.6 / −20.5 / −15.1 / −12.5 / −15.2 | 0.0 / 0.0 / 3.7 / 14.3 / 3.9 | 34.6 / 39.7 / 35.5 / 42.3 / 40.4 |
| + feedback + loading 0.375 | −24.1 / −19.6 / −16.4 / −15.0 / −16.2 | 0.0 / 0.0 / 2.9 / 9.5 / 4.6 | 36.2 / 39.4 / 37.3 / 42.7 / 41.0 |

Segmental SNR falls with the feedback, as it must for any noise shaping. The parameter sweep
(measured): band 0 does nearly all the work; order 4 is as good as 8 or 12; γ 0.6 to 0.8 lie
within 0.7 dB; γ above 0.8 or shaping every band piles noise under the bass. Loading 0.375 alone gave −22.4 / −14.1 / −13.3 / −12.7 / −13.7. Under
5 ms fades, 1 % random group loss and bit error rates up to 3·10^-3 the differences were the clean
ones, and recovery and concealment counts were unchanged. In a listening check both shaped
encoders were judged good, the one with loading slightly better.

### 11. Fixed step loading thresholds (a decoder change)

The step update of v1 §3 is `log2(step) ← clamp((1 − λ_s)·log2(step) + λ_s·floor + a·M(|q|), floor,
max)` with a fixed multiplier table M over the code magnitude m (0 ≤ m < L, L = 2^(n−1) levels):

```
M(m) = log2(0.9)                                   if m <  s*L        (shrink)
     = log2(1 + 1.5*(m - g*L + 1)/max(L - g*L, 1)) if m >= g*L        (grow)
     = 0                                           otherwise
a = 0.7; 2-bit and 1-bit bands use their own fixed rules (v1 section 3), which ignore s and g
```

The first version used s = g = 0.5. This variant uses **s = g = 0.375**: for band 0 at 8 bits the
turn from shrink to grow moves from code 64 to code 48, and the step settles about 4 dB higher,
with fewer overloads at attacks. The multiplier depends only on the current code's magnitude, not
on the current step, and no gain is applied to the reconstructed error. The table is built once,
is identical at both ends and is used in every block; it is never changed after a loss, by a
received field, by a signal measure or to hold a bit rate (codes stay fixed width). Because the
decoder runs it too, the changed table is a new link profile, chosen by the operator.

### 12. Cost on a processor

On the 798 MHz Cortex-M7 (a block is about 266 000 cycles; measured on the target, 30 000
blocks), one stereo mix's encoder took 17 289 cycles per block mean without feedback and 22 292
with the first form: +5 000 cycles (+29 %). Rewritten with the same arithmetic (bit-exact, the
board's output checksums equal) and with the band coder's update inlined, the added cost per
stereo mix-block measured +2 574 for the first form, +1 827 for the cheaper form and +1 820 at
order 2, over 17 064 for the unshaped encoder. The decoder is unchanged.

Whole transmitter on that one core (codec, link coding, keyed tag, BCH, framing; the worst of
20 000 1 ms halves): with the first form five shaped stereo mixes fit and six missed; with the
cheaper form and a synthetic input feed six reached 97.6 % with 3 misses; with the real input
path (I2S capture, rate matcher, router, about 11 500 cycles a block) coding silence, 70.8 % and
no misses; with programme material about 84 % (calculated, not measured). The integer shaper costs about the same on a core with an FPU (estimated +1.57k
cycles at order 4, +1.17k at order 2, emulated) and adds about 1 300 instructions per stereo
mix-block on a Cortex-M33 or a Cortex-M3 without an FPU (emulated).

### 13. The noise feedback in programmable logic

**Floating-point unit (first form).** One time-shared unit, per channel 17 single-precision words
in block RAM, a 91-instruction microcode program with a scoreboard, one 8-stage binary32 pipeline
(round to nearest even, subnormals, no fused multiply-add, the software's operation order) and a
radix-2 divider: bit-exact with the software on 480 000 targets, about 4 100 LUT4-equivalents; it
did not place beside an 8-mix encoder on a 24 k-LUT FPGA.

**Integer unit (section 9).** One unit time-shared over every shaped channel (16 for 8 stereo
mixes), bit-exact with the integer specification:

- **A microcoded integer pipeline**, one instruction a clock, in order, statically scheduled by an
  assembler (each instruction carries its least issue distance; branch targets wait for an empty
  pipeline); a 183-word program at order 4 and a 116-word one at order 2 in one block RAM, the
  order chosen per command.
- **Channel state in the register file**: a 32-word window of 48-bit words per channel in block
  RAM (two copies for two read ports); error and input histories rotated by a 2-bit pointer;
  batch position, refit counter, pointer and F per channel in LUT RAM.
- **Per-sample accumulation** of the batch sums (S~k~ += x~n~·x~n−k~), decayed and added every
  16th update: the same integer sums without the input buffer.
- **One 33 × 33 signed multiplier** from four 18 × 18 hardware multipliers, a product stage with
  the specification's shifts and roundings, a 64-bit accumulator and a store stage with its clamps.
- **Normalisation through the multiplier**, no barrel shifter (for n ≥ 0,
  v >> n = (v >> 15)·2^(15−n)^ + ((v mod 2^15^)·2^(15−n)^) >> 15); a barrel-shifter version cost
  about 1 400 LUT4 more and ran at 63 MHz.
- **Levinson-Durbin in microcode**, the predictor in two register sets used alternately per step,
  and a divider of 2 bits a clock whose setup borrow is the stop test.
- In the codec's band unit, a shaped band-0 step takes two more states (F clamped to ±K, then
  x + it clamped to ±2^24^); each shaped result queues `update` in a 32-entry command queue, a
  stereo switch queues `clear` for the mix's two channels, and a per-channel count holds a shaped
  step until its channel's F is current.

Measured (simulation and place and route, no hardware): an update takes 46 clocks, 75 with the
batch, 275 with a refit; 16 channels refitting in one group need 4 400 of its 6 144 clocks at
73.7 MHz. The whole codec with the unit
wired in codes bit-exact with the software (600 to 1 500 blocks per preset) and the 8- and 4-mix
transmitters are bit-exact on air; the shaper adds 0.8 % to the codec's clocks. On a 24 k-LUT
FPGA (for example a Lattice ECP5-25) the 8-mix transmitter with the shaper placed and routed at
22 860 LUT4 (94.1 %) and 80.8 MHz against the 73.7 MHz real time needs; the shaper added 2 992
LUT4, 4 hardware multipliers and 4 block RAMs.

### 14. Higher-rate allocations with a 10-bit lowest band

The same structure at higher rates, as further link-profile families (each chosen by the
operator per carrier; no noise feedback in them; loading 0.375, step floor −18 log2):

| Allocation | Bits A / B (0-6, 6-12, 12-18, 18-24 kHz) | Rate | Masked NMR total R / P / O / N / S (mean) |
|---|---|---|---|
| zero-top default (372 kb/s) | 8,6,3,0 / 6,5,3,0 | 372 kb/s | −21.2 / −15.0 / −12.0 / −9.8 / −13.1 (−14.2) |
| best with every band ≤ 8 bits (184 tried) | 8,8,6,0 / 8,8,6,0 | 528 kb/s | (−18.1) |
| **stereo, 10-bit band 0** | **10,8,5,0 / 10,6,5,0** | **528 kb/s** | **−29.9 / −29.3 / −14.5 / −20.3 / −27.1 (−24.2)** |
| stereo, 18-24 kHz kept | 10,7,3,3 / 9,6,3,3 | 528 kb/s | (−23.0) |
| **mono member** | **10,7,5,0**, with a 5-bit step field | **264 kb/s** | **−29.3 / −30.1 / −14.2 / −19.7 / −26.7 (−24.0)** |

Each band-0 bit takes about 3 dB off the mean, so the gain needs a 10-bit band coder at both
ends. The best of 109 allocations with a 10-bit band 0 (−24.4) needed 36 bits a group in 0-12 kHz,
too many for the code below.

Three such stereo mixes fill the payload of a ~2 Mb/s block (632 bits, 3 000 blocks a second):
descriptor 8 + tag 8 + 3 × (4 × 44 + 5) codec bits + 2 bits of side information + 63 parity bits
of one BCH(m 9, t 7) + 7 detection parity bits = 631, the control bit the last. The one codeword
covers the descriptor, the tag, both channels' 0-12 kHz bands of all three mixes (34 bits a group)
and the step fields: 441 data bits. Rows of up to six slot units (a stereo mix two, a mono one,
93 bits) fit the same block; at 1 Mb/s one stereo or one or two mono mixes. Simulated through the
link: at a bit error rate of 10^-3 the three-stereo carrier concealed nothing (−23.7 dB masked
NMR); with only band 0 protected the bare 7-8-bit 6-12 kHz codes made it −11.5 dB. On an
emulated Cortex-M7 the 10-bit encoder costs 6.8 % more and the decoder 4 % more than the 372 kb/s
codec's (not run on a board).

## Variants and alternative embodiments

The following are disclosed as further embodiments of the general form, whether or not they were
built.

- **Zero-bit bands.** Any band may get zero bits: the top band of both channels (as described) or
  of the weaker channel only, the top two bands at lower rates, or an upper band of a deeper tree.
  The 1 to 8 freed bits per group may go to any other bands.
- **Rates and channels.** 32, 44.1, 88.2 or 96 kHz; groups of 1 to 32 samples; 3 to 64 bits per
  group per channel; one to eight channels; band 0 at 8 to 12 bits; a mono codec with a zero-bit
  top band at 192 to 300 kb/s.
- **Field cycling.** Any fixed order over the coded bands, the lowest bands twice per cycle; 1 to
  16 bits per field.
- **Feedback parameters**, each fixed per preset: γ from 0.3 to 0.95 (0.5 to 0.94 measured); LPC
  order 1 to 16 (2, 3, 4, 8, 12 measured); refit every 4 to 256 band samples or once per block
  (16 to 128 measured); batches of 1 to 64 samples; forgetting factor 1 − 2^−5 to 1 − 2^−10, or a
  decay by shifts approximating λ^B; lag-window widths of 20 to 200 Hz; white floors from −80 to
  −130 dBFS; a fixed first-order tilt factor multiplied into the same single LPC-derived error
  filter, never applied to the input or the reconstruction alone; the feedback bounded to the
  quantiser's range (as built), a fixed fraction or multiple of it, or a fixed level.
- **Shaped bands.** Band 0 of each channel (as built), bands 0 and 1, or every coded band, each
  with its own shaper; one shaper per band in a mono codec; the same shaper on each channel of the
  zero-delay full-band codec of v1 §9, or on any band of a two- or eight-band tree.
- **Arithmetic.** Single or double precision; integer as specified, or with other widths (taps 14
  to 32 bits, errors 16 to 32, autocorrelation inputs 12 to 24 bits, sums 40 to 64 bits, the
  Levinson in Q23 to Q31); a non-restoring, SRT or reciprocal-table divider with the same
  truncation.
- **Processors.** Cortex-M7 at 600 to 1000 MHz, Cortex-M33, M55, M3 or M0+, a DSP, a RISC-V or
  application processor; the batch and refit on a companion or soft core, the feedback in logic.
- **Programmable logic.** The time-shared microcoded unit as described; one unit per mix; a
  dedicated (non-microcoded) datapath; refit phases staggered so that no two channels refit in the
  same group; a divider of 1 to 4 bits a clock; any FPGA or ASIC family.
- **Loading thresholds.** Shrink and grow thresholds each fixed per link profile from 0.25 to 0.5
  of the level count (0.3, 0.375 and 0.4375 measured), equal or different.
- **Higher-rate families.** Other allocations of 40 to 64 bits a stereo group with band 0 at 9 to
  12 bits; two to four stereo mixes per 2 Mb/s block; the lowest one, two or three bands of every
  mix under one or more codewords of any BCH or other code; detection parity of 0 to 16 bits.

## Also tried in the lab, not used

Recorded as history, not as the method or as recommended variants.

- **1-bit top bands** (section 2): worse than zero bits.
- **A backward-adaptive LPC predictor** (order 8 or 16, of the reconstruction, at both ends) in
  place of the two sign-sign poles: steady tones gained 12-20 dB, but onsets, soft pads and
  sub-bass became much worse.
- **Delayed-decision (trellis) encoding**, 4 paths, 1 or 2 band samples late: +0.0 to +0.3 dB.
- **A power-of-two feedback bound**: 0.35-0.4 dB worse on the orchestral track.
- **Not used at all:** adaptive or signal-dependent bit allocation; switching the feedback, or γ,
  by signal level, a classifier or a reflection-coefficient threshold, or ramping it back;
  separate filters on the input and on the reconstruction; feeding back the error against the
  quantiser's input; a shaping filter derived from the ADPCM predictor; sending shaping
  coefficients or flags; per-band gains or scale factors derived from the spectrum; step tables
  chosen per block, after a loss or by a signal measure; choosing a link mode automatically.

## Keywords

sub-band ADPCM; zero-bit band; fixed bit allocation; QMF tree as low-pass; step-size field over
coded bands; noise feedback coding; encoder-only noise shaping; LPC of the band input; bandwidth
expansion γ; A(z/γ); Levinson-Durbin with order truncation; lag window; batched autocorrelation;
integer Levinson-Durbin; bit-exact specification; microcoded FPGA unit; loading threshold; link
profile; masked noise-to-mask ratio
