---
title: "A frameless sub-band ADPCM codec shaped for a block radio link: fixed bits per 4-sample group, a mixed 16/8-tap QMF tree, stereo side information in the protected block descriptor, a step-size field inside the block's error-correcting codeword applied in every block at both ends, and a decoder that freezes on loss"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Low-delay audio coding for wireless in-ear monitors and similar links, where each stereo mix gets
roughly 170-390 kb/s of a shared radio carrier, the whole chain must stay near two
milliseconds, and the receiver is a battery-powered microcontroller. The method concerns a codec
whose structure is matched to the radio block format: what the codec emits per group, which state
it exposes to the link and how the link protects it, how encoder and decoder keep their adaptive
state in step in every block, and what the decoder does for a group that never arrived.

## Background and problem

Perceptual transform codecs work in frames of 2.5 ms or more plus lookahead, which alone exceeds
the latency budget. Plain ADPCM (for example IMA ADPCM at 4 bits per sample, 384 kb/s stereo) has
no delay, but its backward-adaptive state (step size, predictor) never re-converges after lost
data, so a single lost packet can leave the output wrong indefinitely. Sub-band ADPCM codecs with
a QMF filter bank give better quality per bit, but commonly use adaptive bit allocation, which
needs per-frame side information and therefore frames.

On a radio link that sends a fixed 333 µs block every 333 µs with several mixes interleaved in it,
the codec additionally has to (a) emit exactly the same number of bits every 83 µs so every mix's
bits sit at fixed offsets, (b) say which of its bits matter most so the link can protect only
those, (c) keep a decoder that lost blocks from staying out of step with the encoder, without
sending the whole state, and (d) behave predictably for a group that never arrived, so that what
the listener hears on a loss is decided in one place, outside the codec.

## Summary

The codec works on a **group** of 4 samples per channel (83.3 µs at 48 kHz) and emits a fixed
number of bits for every group. There is no frame, no bit reservoir, no lookahead, and no
adaptation that spans groups other than backward-adaptive state the decoder tracks from the
bitstream alone. A two-stage QMF tree splits each channel into four 6 kHz bands; the default tree
uses a 16-tap filter at the 12 kHz split and 8-tap filters at the two lower splits (26 samples,
0.54 ms of filter delay). Each band is coded by its own ADPCM coder with a **fixed** bit depth, a
µ-law companded quantiser, a pole-zero predictor adapted by leaky sign-sign LMS, and a **leaky
log-domain** step-size adaptation, so any mismatch between encoder and decoder decays. A stereo
codec chooses between mid/side, left/right and right/left coding **backward-adaptively** from the
decoded signal, at no bit cost; its choice as each block starts (2 bits) is carried by the link
in the block descriptor, which is inside the block's error-correcting codewords and its keyed tag.

Every block also carries, for each stereo mix, a 5-bit **step-size field** holding one band's
quantised log step, the band chosen by the block number. The field sits right after the block
descriptor, before the first audio group, and is part of the mix's error-correcting codeword and
of the keyed tag's input. It is applied **in every block at both ends**: the encoder, when it
emits the field, sets its own step for that band to the same dequantised value the decoder will
set, so a clean link stays bit-exact and a decoder that missed blocks is pulled back onto the
encoder's step sizes within one cycle of bands (8 blocks, 2.7 ms). Nothing about the field depends
on whether a loss happened.

For a group that never arrived, the sub-band decoder **freezes**: it outputs zeros and changes no
state at all (band coders, filter banks, emphasis memories, stereo statistics). What the listener
hears for that group is decided by the receiver's output loss handling, which is codec-independent
and described in a companion disclosure. The codec tells the link which bits per group to protect
(the lowest band of each channel). For the lowest-latency mode the same band coder runs on the
full-band signal with no filter bank (zero algorithmic delay). A fixed first-order emphasis on the
lowest band only is a variant that was built and measured.

## General form of the method

1. The encoder takes audio in **groups** of a small fixed number of samples per channel and emits
   a fixed number of bits for every group, with no frame, bit reservoir or lookahead.
2. Each channel is split by a filter bank into frequency bands (or, in a zero-delay form, left as
   one full band); each band is coded by a backward-adaptive differential coder with a fixed bit
   depth, so the per-group bit count never changes.
3. Every adaptive quantity the decoder tracks (step size, predictor coefficients) is updated with
   a leak toward a fixed value, so a decoder whose state differs from the encoder's converges back
   onto it.
4. For two channels the coder chooses its stereo domain (for example mid/side or left/right)
   backward-adaptively from the reconstructed signal, at no bit cost.
5. The codec reports its small piece of hard-to-recover state (here the stereo domain as the
   block starts) to the link as side information; the link carries it in the block descriptor,
   which is inside the error-correcting code and the authentication tag, and the decoder applies
   it before the block's first group.
6. Once per block, before the block's first group is encoded, the encoder quantises one piece of
   its adaptive state (here one band's log step size, the band chosen by the block number so all
   bands are covered in a fixed cycle), **sets its own state to the dequantised value**, and hands
   the quantised field to the link.
7. The link places the field before the block's first audio group and includes it in the data
   bits of the mix's error-correcting codeword and in the authentication tag's input.
8. The decoder, in every block whose check passes, sets the same piece of state to the same
   dequantised value before decoding the block's first group, whatever happened before.
9. The codec tells the link which of its bits per group matter most (here the lowest band of each
   channel) so the link can protect only those.
10. For a group that never arrived or was rejected, the decoder outputs silence and leaves every
   piece of its state as it was; the receiver's output stage, not the codec, decides what is
   played.

Each of the following is also disclosed on its own and in any combination:

- A sub-band or full-band ADPCM codec with a constant bit count per group of a few samples, used
  so a radio block can hold several mixes at fixed offsets.
- A leaky step-size adaptation in the log domain, toward the step floor, so encoder-decoder
  mismatch decays.
- A pole-zero predictor adapted by leaky sign-sign LMS, in which a zero value counts as sign 0 in
  the fixed-point build.
- A µ-law companded quantiser of the prediction residual.
- A mixed filter tree with a longer filter at the first split and shorter filters below.
- Backward-adaptive stereo domain selection with exact transformation of every linear state at a
  switch.
- Carrying a codec's side information in a link's protected block descriptor, taken as the block
  starts.
- A per-block field carrying one quantised piece of adaptive state, cycling by block number,
  placed before the block's first group, protected by the block's error-correcting code and tag,
  and applied in every block at both ends, the encoder snapping its own state to the sent value.
- A decoder that, for a missing group, outputs silence and moves no state at all.
- A codec interface that exports a constant bits-per-group figure, the protected bit ranges, side
  information and a per-block state field.
- A zero-delay full-band mode whose group sends the most significant bit planes first.
- A fixed first-order emphasis on the lowest sub-band only.

## Detailed description (one embodiment)

What follows is one embodiment; the numbers in it are examples of the general form above.

### 1. Groups, bit order and the link contract

- Input: 24-bit integer samples at 48 kHz (16-bit input is shifted left by 8).
- Per group the encoder returns `(bits, len)` with `len` constant for the life of the encoder.
- Bit order in a group: channel A's band codes for bands 0, 1, 2, 3, then channel B's, each code
  MSB first.
- The codec exposes to the transport:
  1. `bits_per_group()`, constant;
  2. `protected_ranges()`: the bit ranges within a group the link should protect, here
     (offset 0, length = channel A's band-0 bits) and (offset = channel A's total bits,
     length = channel B's band-0 bits);
  3. `side_info()` (2 bits, the stereo domain), read once per block before the block's groups;
  4. `resync_bits()` (0 or 5) and `resync_field(period)`, called once per block before the
     block's groups are encoded; the call returns the field and also sets the encoder's own step
     for the field's band (section 6).
- The decoder takes `decode(group bits)`, `conceal()` for a group that never arrived,
  `apply_side_info(2 bits)` and `apply_resync(period, field)`, the last two before a block's first
  group.

Per block the transmitter, for each mix, calls `resync_field(period)`, then reads `side_info()`,
then encodes the block's four groups. The receiver, for a block that passed its check, calls
`apply_side_info`, then `apply_resync`, then decodes the four groups.

### 2. Filter bank

Each channel passes through a first-order pre-emphasis `y[n] = x[n] − 0.6·x[n−1]` (inverse after
decoding), then a two-stage tree of two-band QMF pairs: the first split at 12 kHz at the full
rate, then each half split again at the half rate, giving four critically sampled bands (0-6,
6-12, 12-18, 18-24 kHz), one sample per band per group.

- Analysis low-pass `h0` is an even-length linear-phase filter with cutoff fs/4; `h1[n] =
  (−1)^n·h0[n]`; synthesis uses `f0 = h0`, `f1 = −h1`, which cancels aliasing exactly; the
  amplitude distortion is the ripple of `|H0(w)|^2 + |H0(w+π)|^2`. With the phase convention used
  (the pair `x[2m], x[2m+1]` in, the pair `y[2m], y[2m+1]` out) one stage's analysis + synthesis
  delay is N − 2 samples at that stage's rate.
- Prototypes were designed numerically (Kaiser-windowed sinc refined by coordinate descent on
  reconstruction ripple and stop-band level):

| Taps | Reconstruction ripple | Stop band (> 0.65π) | Delay per stage |
|---:|---:|---:|---:|
| 8 | 0.046 dB | −9.5 dB | 6 samples |
| 16 | 0.027 dB | −27 dB | 14 samples |
| 24 | 0.015 dB | −33 dB | 22 samples |
| 32 | 0.026 dB | −33 dB | 30 samples |

The two prototypes the default tree uses (symmetric; the first half is listed, the second half
mirrors it):

```
h0, 8 taps : 0.00960133, -0.06928474, 0.06795458, 0.49039746, (mirror)
h0, 16 taps: 0.00656125, -0.01874518, 0.00267303, 0.04087364, -0.02090197,
             -0.09966721, 0.11516801, 0.47366372, (mirror)
```

- Total analysis + synthesis delay of the tree = stage-1 delay + 2 × stage-2 delay:

| Tree | Delay | At 48 kHz |
|---|---:|---:|
| 16-tap both stages | 14 + 2·14 = 42 samples | 0.875 ms |
| 8-tap both stages | 6 + 2·6 = 18 samples | 0.375 ms |
| mixed: 16-tap first split, 8-tap second splits (default) | 14 + 2·6 = 26 samples | 0.54 ms |

The mixed tree keeps the 16-tap filter at the 12 kHz split, which in listening and in per-band
noise-to-mask measurements was the split that matters; it was heard as equal to the all-16-tap
tree in a blind test and saves 0.34 ms. The all-8-tap tree separates the bands poorly (−9 dB past
0.65π), measured at about 1.5 dB less SNR and about 5 dB more noise in quiet passages on the
reference tracks; it is used where the lowest sub-band delay matters more.

### 3. The band coder (per band, per channel)

**Quantiser.** An `n`-bit mid-rise quantiser of the prediction residual in a µ-law companded
domain, `n` = 1..8, `L = 2^(n−1)` magnitude levels per sign, µ = 8:

```
e      = target − prediction
y      = sign(e/step) · log2(1 + µ·min(|e/step|/L, 1)) / log2(1 + µ)
q      = clamp(round(y·L − 0.5), −L, L−1)            # code = q mod 2^n
recon  = prediction + step · L · sign(c)·(2^(|c|·log2(1+µ)) − 1)/µ,  c = (q + 0.5)/L
```

**Step adaptation: leaky Jayant in the log domain.** After every sample, encoder and decoder alike:

```
log2(step) ← clamp( (1 − λ)·log2(step) + λ·floor + a·M(|q|),  floor, max )
```

- λ = 1/128 per sample (the leak), `a` = 0.7 (scale on the multipliers), `max` = −2 (a quarter
  of full scale; −3 for 1-bit bands).
- `floor` = −14 (about −84 dBFS) in most presets, −18 (about −108 dBFS) in the default stereo
  codec. The floor is also the leak's target.
- M(m) for magnitude index m: below 0.5·L, log2(0.9); at or above 0.5·L,
  log2(1 + 1.5·(m − 0.5L + 1)/max(L − 0.5L, 1)); 2-bit bands: log2(0.9) for m = 0, +1 otherwise;
  1-bit bands adapt on sign runs (×1.2 on the same sign, ×0.8 on a change).
- The leak is what makes a decoder that differs from the encoder converge back onto it: a purely
  multiplicative update carries any step-ratio error forever.

**Predictor.** Two poles on the reconstructed signal plus up to 24 zeros on the reconstructed
differences (pole-zero structure), both adapted by leaky sign-sign LMS:

```
a_i ← clamp(0.99·a_i + 0.004·sign(residual)·sign(x[n−i])),  i = 1, 2
      |a2| ≤ 0.75,  |a1| ≤ 1 − a2 − 1/16
b_j ← clamp(0.996·b_j + 0.0035·sign(dq)·sign(d[n−j]), −2, 2),  j = 1..Z
```

Predictor orders per band (bands 0..3): 2 poles + 24, 24, 12, 12 zeros.

All arithmetic is deterministic and identical at both ends. A fixed-point build of the same
structure runs on Cortex-M33/M7: samples and predictions in the 24-bit scale with 64-bit
accumulation; predictor coefficients in Q13 halfword pairs with 16-bit histories, one dual 16-bit
multiply-accumulate per two taps; the log step in Q16 with 2^x from a 257-entry Q30 table and
linear interpolation; the µ-law cell boundaries and centres as per-band Q30 tables built at
start-up, so quantising is a binary search of `n − 1` comparisons and reconstruction one multiply;
the pole leak as 1 − 2^−7 + 2^−9 = 0.9902. It is a separate bitstream from the floating-point build,
so both ends run the same build. In the fixed-point build a zero history value or zero difference
counts as sign 0 (not +1) in the LMS; counting it as +1 drifted the predictor in quiet passages
and made a soft onset come out as a −12 to −17 dBFS burst.

### 4. Fixed per-band allocation and presets

There is no adaptive allocation. Presets (bits per band 0-6 / 6-12 / 12-18 / 18-24 kHz):

| Used by link mode | Channel A | Channel B | Bits per group | kb/s | Filter tree | Codec delay |
|---|---|---|---:|---:|---|---:|
| `standard`, stereo | 8,5,2,2 | 6,4,2,2 | 31 (+5 field bits per block) | 372 (+15) | mixed 16/8 | 0.54 ms |
| `standard`, mono | 7,5,2,2 | - | 16 | 192 | mixed 16/8 | 0.54 ms |
| `low_latency`, stereo | 8,4,2,3 | 6,4,2,3 | 32 | 384 | 8-tap | 0.375 ms |
| `low_latency`, mono | 7,4,2,3 | - | 16 | 192 | 8-tap | 0.375 ms |
| `range`, stereo | 7,4,2,3 | 5,3,1,2 | 27 | 324 | 16-tap | 0.875 ms |
| `range`, mono | 6,4,2,2 | - | 14 | 168 | 16-tap | 0.875 ms |
| `direct`, stereo | 4 bits per sample, L and R | | 32 | 384 | none | 0 |
| `direct`, mono | 4 bits per sample | | 16 | 192 | none | 0 |

kb/s = bits per group × 12 000 groups per second. Each mode's mono codec has half the stereo
codec's bits (±1) and the same delay, so four mono mixes fit where two stereo mixes do. Channel
A carries the better-provisioned signal (mid, or the louder side). The `standard` stereo codec
uses step floor −18; the others −14. Only the `standard` stereo codec carries the step-size field.

The `standard` stereo allocation moved one bit of channel A from 18-24 kHz to 6-12 kHz (A
[8,4,2,3] to [8,5,2,2], same rate): an 8 kHz sine had 5.7 dB less noise and bright pads 1.4 dB
less (fixed point, A-weighted), 18-24 kHz noise rose 3-4 dB, and it was heard as better on the
8 kHz note in a blind test. Lowering the floor from −14 to −18 gave a soft electric piano 7.5 dB
less noise and a −50 dBFS sine 18 dB less. −18 is as low as the floor goes with a 5-bit field,
which spans 16 log2 steps above the floor up to the −2 ceiling.

Blind listening set 192 kb/s as the floor for the mono codec: every narrower mono allocation
tried (168 down to 120 kb/s) showed artefacts in quiet passages. 384 kb/s was rated clearly above
324 kb/s, which is why the default spends its budget on bits plus partial protection rather than
full protection at a lower rate.

### 5. Adaptive stereo and the 2-bit side info

Channels A and B carry one of three domains, chosen by both ends from the **reconstructed** band
samples, so the choice costs no bits and no delay:

| Side info | Domain | A | B |
|---:|---|---|---|
| 0 | mid/side | (L+R)/2 | (L−R)/2 |
| 1 | left/right | L | R |
| 2 | right/left | R | L |

Decision, run after every group at both ends:

- From the four reconstructed band samples of A and B, compute L, R and S = (L−R)/2 and their
  energies summed over the bands; smooth each with a one-pole filter of coefficient 1/256 per
  group (about 21 ms).
- The candidate domains leave S, R or L respectively as the weaker channel. After at least 96
  groups (8 ms) in the current domain, switch to the candidate whose weaker-channel energy is
  below 0.25 (−6 dB) of the current one's.
- At a switch, every piece of linear state (both QMF trees' delay lines, the band coders'
  reconstruction and difference histories, pre- and de-emphasis memories) is transformed exactly
  into the new domain with the 2×2 matrix forward(new)·inverse(old); predictor coefficients come
  from the dominant contributor and the step size becomes |wa|·step_A + |wb|·step_B, clamped.

This keeps mid/side coding for normal mixes and moves to left/right or right/left for hard-panned
material, where fixed mid/side leaked the codec's noise (about −75 dBFS) into the silent ear.

**Side info on the link.** After lost blocks the decoder's domain can differ from the encoder's.
The encoder therefore reports its domain **as the block starts** (read before the block's first
group is encoded); the link writes it into the block descriptor (2 bits per mix, for the first
two mixes); the descriptor is inside every mix's BCH codeword and inside the keyed tag, so the
side info is as well protected as the low band. The decoder applies it before decoding the block's
first group; a decoder in step finds it a no-op. Taking the side info after the block's groups
instead was measured to give errors of up to −3 dB relative to the peak, and about −20 dB for a
few ms after, at every switch, because a tracking decoder switched early.

### 6. The step-size field

**Why the step sizes.** After a loss the decoder's step sizes are the state that matters most: in
a lab experiment, restoring them alone took 11-16 dB off the error in the first 11 ms after the
return.

**Content.**

```
bands      = 8 (channel A bands 0-3 = 0..3, channel B bands 0-3 = 4..7; a mono codec: 4)
k          = period mod bands                       # the block's band
field      = clamp(round((log2 step_k − floor) / 0.5), 0, 31)       # 5 bits
value(f)   = floor + 0.5·f                          # log2 step, dequantised
```

- Resolution half a log2 step; 32 values span 16 log2 units above the floor (−18 to −2.5 in the
  default codec). In the fixed-point build the log step is Q16: `field = clamp((s − floor_q16 +
  2^14) / 2^15, 0, 31)`, `value = floor_q16 + field·2^15`.
- `period` is the block's 32-bit period number, which both ends know (the link reconstructs it
  from the block header).

**Applied in every block, at both ends.**

```
encoder, per block p, before encoding the block's groups:
    k = p mod bands
    f = quantise(log2 step_k)
    log2 step_k ← value(f)            # the encoder moves to what the decoder will have
    send f
decoder, per block p that passed its check, before decoding its first group:
    k = p mod bands
    log2 step_k ← value(f)            # every block, whatever happened before
```

There is no "after a loss" state, no pending flag, and no comparison of the field with the
decoder's own step: a decoder in step is moved to exactly the value the encoder moved to, so the
pair stays bit-exact on a clean link (a host test runs encoder and decoder for 6 000 groups and
checks every band's step for equality after every group), and a decoder that is out of step after
a loss gets each band's step back within one cycle of 8 blocks (2.7 ms). The field carries only the
step; no predictor state is sent with it. The cost of snapping the encoder's step to half-log2
resolution once per band every 2.7 ms on a clean link was measured on four reference excerpts at
0.00 to −0.03 dB of segmental SNR (fixed point).

**Placement and protection.** The field is placed in the block right after the 8-bit block
descriptor and before the first audio group (one 5-bit field per stereo mix that has one). It is
part of the data bits of that mix's error-correcting codeword and of the keyed tag's input. In the
`standard` mode the stereo mix's shortened BCH code over GF(2^7) with t = 2 has data bits
descriptor (8) + tag (8) + protected low-band bits (4 groups × 14 = 56) + field (5) = 77 of a
possible 113, with 14 parity bits, so the codeword is 91 bits and neither the parity count nor the
block length changes. A hit on the field is corrected like a hit on a low-band code; a block whose
codeword cannot be corrected, or whose tag fails, is not decoded, and its field is not applied.

Why inside the code: once the field is applied in every block, a wrong field moves a band's step in
a decoder that was in step, until that band's next field 2.7 ms later. Measured through the
receiver's full path with the field still outside the code and tag (45 s excerpt, standard mode):
at a raw bit error rate of 10^-3 SNR fell from 29.2 to 3.5 dB (segmental SNR 41.6 to 38.0), at
10^-4 SNR from 43.8 to 9.8 dB. With the field inside the codeword and the tag, segmental SNR at 10^-3 on four excerpts was
32.8, 34.1, 42.1 and 38.0 dB, against 32.0, 33.5, 41.6 and 38.0 dB for the previous codec and
receiver (which applied no field in that path); at 10^-4 unchanged within 0.1 dB.

**Placement before the groups** lets a receiver that decodes a block group by group as it arrives
(a companion disclosure) apply the field before the first group with the side info, exactly as a
receiver decoding the whole block does.

**Rate.** The field is paid for by one bit per group of channel B's 18-24 kHz band (3 bits to 2),
i.e. 12 kb/s of audio for 15 kb/s of field; measured 0.0 dB change in segmental SNR.

### 7. Telling the link what to protect

The codec's protected ranges are the lowest band of each channel (14 bits per stereo group in the
default codec, 7 per mono group). The link puts them first in each group, covers them (with the
descriptor, the tag and the step-size field) with a shortened BCH code and the keyed tag, and
leaves the higher bands unprotected: a hit on a 2-bit high band is a brief hiss, while a hit on the
8-bit low band is a thud and also misleads that band's step adaptation. In the `range` mode the
link protects every bit instead.

### 8. A group that never arrived: the decoder freezes

For a group that never arrived (a lost or rejected block, or a group whose detection parity
failed) the sub-band decoder's `conceal()` writes zeros to both output channels and returns.
Nothing else happens:

- band coders: predictor coefficients, reconstruction and difference histories, step sizes,
  unchanged;
- synthesis filter bank delay lines, pre-emphasis and de-emphasis memories, band-0 emphasis
  memory, unchanged;
- stereo statistics (smoothed energies, dwell counter, current domain), unchanged.

No replacement signal is made in the bands and nothing is run through the synthesis bank. The
zeros are never what the listener hears: the receiver's output stage treats every block that
contains a concealed group as lost and replaces what has not yet been played with its own loss
handling (in the default embodiment a fixed 2 ms slide to silence and a fixed 2 ms ramp back in;
see the companion disclosure on receiver loss handling).

When blocks return, the decoder resumes from its frozen state. Its state now lags the encoder's,
which kept running; three mechanisms bring it back, none of which depends on whether a loss
happened: the side info in every block's descriptor fixes the stereo domain before the first
group; the step-size field fixes one band's step per block (all eight within 2.7 ms); and the leaks
pull the remaining step and predictor differences toward the encoder's (step leak 1/128 per
sample, pole leak 0.99 and zero leak 0.996 per sample).

Measured through the receiver's full path (fixed-point decoder, block receiver, output loss
handling in its pitch-repetition variant), standard mode, 5 ms fades about once a second, segmental
SNR before and after the change to the frozen decoder (together with applying the step-size field
in every block): 32.5 to 32.5, 33.7 to 33.6,
41.4 to 41.3 and 37.8 to 37.8 dB on four excerpts. The codec alone with 1 % random group loss and
no output stage drops 2-6 dB, because silence replaces what used to be played; the output stage is
what is heard.

### 9. Full-band ADPCM for the zero-delay mode

The full-band stereo codec runs the same band coder (companded quantiser, 2 poles + 24 zeros,
leaky step, µ = 8, floor −14, pre-emphasis 0.6) on the full-band 48 kHz signal of each channel (L
and R), 4 bits per sample, with no filter bank: zero algorithmic delay. It needs no side info and
no step-size field. Its group packs the top 2 bits of all eight codes first (16 bits), then the low
2 bits of all eight, so the important bit planes are contiguous; in the link's `direct` mode every
bit is under a one-error-correcting BCH code and the tag, because a single uncorrected low-order
bit was seen to swell the step size into a ~6 ms, +5 dB burst on a test tone. At equal rate it
matches the sub-band codec's SNR, but its noise floor is flat instead of band-confined, heard as a
fuzz on notes over quiet backgrounds; it is the mode for users who prefer 0.5-0.9 ms less delay.
Unlike IMA ADPCM, which never re-converges after lost data, it recovers because of the leaks. As
in the sub-band modes, the decoder's output for a missing group is never what is played: the
receiver's output stage replaces it.

### 10. Variant built and measured: band-0 emphasis

The encoder codes `x0[n] − β·x0[n−1]` in band 0 only and the decoder adds `β·y0[n−1]` back (a
fixed first-order filter, the same β at both ends), which shapes band 0's noise toward 6 kHz and
away from under a bass note. With β = 0.7 it cut a sub-bass note's band-0 buzz, but it moved band
0's noise up toward 3-6 kHz: whole-file SNR on a synth-notes excerpt fell from 37.9 to 17.0 dB
(fixed point), two music excerpts lost about 3 dB (32.6 to 29.9, 34.3 to 30.6), a third was
unchanged, and in a blind listen the codec without it was preferred. The default codec therefore
has no band-0 emphasis (β = 0); the variant keeps the emphasis memory in the decoder state and in
the frozen set of section 8.

### 11. Cost

On a 150 MHz Cortex-M33 the fixed-point 384 kb/s adaptive-stereo sub-band codec (16-tap tree)
encodes in about 1 574 cycles and decodes in about 1 500 cycles per stereo sample (about half a
core each), measured; the mono codec about half that. A 600 MHz Cortex-M7 encodes four stereo
mixes in about 63 % of the core.

## Variants built and measured in the lab

Every variant below was built in the same code base as the embodiment (a floating-point reference
codec, a fixed-point build of the same structure, and a host tool that runs 48 kHz recordings
through any preset, reports SNR, segmental SNR (20 ms segments), the segmental SNR of the quietest
fifth of segments ("quiet"), per-band noise-to-signal ratios, and SNR under random group loss or
burst "fade" loss, and builds blind listening sets). Unless stated otherwise the reference
material is three 45 s music excerpts: a loud, dense orchestral track (here "dense"), a solo piano
track ("piano") and a track with 0 dBFS peaks over a −12 dB RMS body ("peaky"); a 17 s synthesiser
excerpt ("synth") was added later. Each of these variants is part of this disclosure as an
embodiment of the general form; numbers are measured unless marked otherwise.

### A. Filter banks

All are trees of two-band QMF pairs (`h1[n] = (−1)^n·h0[n]`, synthesis `f0 = h0`, `f1 = −h1`),
which are alias-free for any `h0`.

| Prototype | Design | Stop band | Ripple | Stage delay | Four-band tree delay |
|---|---|---:|---:|---:|---:|
| 8-tap linear phase | Kaiser-sinc + coordinate descent (lands on the classic published 8-tap QMF coefficients) | −9.5 dB | 0.046 dB | 6 | 18 samples, 0.375 ms |
| 16-tap linear phase | same | −27 dB | 0.027 dB | 14 | 42 samples, 0.875 ms |
| 24-tap linear phase | same | −33 dB | 0.015 dB | 22 | 66 samples, 1.375 ms |
| 32-tap linear phase | same | −33 dB | 0.026 dB | 30 | 90 samples, 1.875 ms |
| 32-tap low delay, D = 9 | least squares on (H0(z)^2 − H0(−z)^2)/2 = z^−D / 2 plus stop-band energy above 0.65π; non-symmetric | −37.7 dB | 0.11 dB | 8 | 24 samples |
| 32-tap low delay, D = 7 | same | −28.1 dB | 0.09 dB | 6 | 18 samples |
| 32-tap low delay, D = 5 | same | −28.8 dB | 0.19 dB | 4 | 12 samples |
| mixed 16 + 8 | 16-tap at the 12 kHz split, 8-tap at both 6/18 kHz splits | | | | 26 samples, 0.54 ms |
| mixed 16 + D9 | 16-tap first split, low-delay D = 9 below | | | | 30 samples, 0.62 ms |
| one stage (two bands) | one split at 12 kHz with the 8-tap, low-delay D = 5 or 16-tap prototype | | | 6 / 4 / 14 | (two bands only) |

Measured:

- **16 vs 24 vs 32 taps.** 24 taps gave +1 dB segmental SNR on dense material and +2.4 dB on piano
  over 16 taps in an early cut, and later +0.6 to +1.7 dB on all three tracks, for +0.5 ms; nobody
  could tell it from 16 taps in blind listening on three tracks. 32 taps gave no gain over 16 in
  the first sweep.
- **8 taps.** Against the 16-tap tree, the adaptive-stereo 384 kb/s codec lost 1.1-1.7 dB of SNR,
  about 4 dB of segmental SNR and 5-7 dB in quiet passages (peaky track: 36.8 -> 35.3 SNR, 40.6 ->
  36.8 segmental, 42.5 -> 37.5 quiet); the fixed-point build within 0.1 dB of the float one. Used
  by the `low_latency` mode.
- **Low-delay prototypes** (372 kb/s codec, segmental SNR piano / dense / peaky): 16-tap 47.6 /
  37.7 / 40.5; 8-tap 40.0 / 34.7 / 36.8; D = 9 41.1 / 33.0 / 36.7; D = 7 42.5 / 31.1 / 36.2; D = 5
  35.5 / 29.1 / 33.1. At the 8-tap tree's delay they were no better than it despite their stop
  bands. By ear: D = 7 sounded bad; D = 9 was "definitely better than the full-band codec, not as
  good as the 16-tap tree".
- **Mixed trees.** Quiet-passage noise-to-signal of the 372 kb/s fixed-point codec (piano / dense
  / peaky), 6-12 kHz band: 16-tap −21.6 / −24.5 / −24.7 dB, 16 + 8 −21.6 / −23.5 / −23.0, D = 9
  throughout −12.5 / −17.8 / −18.2; 12-18 kHz band: −6.4 / −7.0 / −8.2, −5.4 / −6.9 / −7.9,
  −2.2 / −4.2 / −5.4. Segmental SNR of the mixed trees 1.4-4.4 dB under the 16-tap tree, yet in a
  blind test the 16-tap, 16 + 8, 16 + D9 and all-D9 trees were all heard as about the same as the
  16-tap tree; a little noise on synthesiser keys was common to all of them (the quantiser's, not
  the filter bank's). The 16 + 8 tree became the default (−0.33 ms).
- **Two-band codec** (one split at 12 kHz, 384 kb/s stereo, low/high band 5/3 or 6/2 bits per
  sample, float): with 5/3 on the 16-tap prototype (0.29 ms) it reached the four-band codec's 12-18
  kHz quiet-passage noise (−8.8 / −8.0 / −7.6 dB against −6.4 / −7.0 / −8.2 on piano / dense /
  peaky; the full-band codec −10.2 / −3.4 / −1.0) but not its 6-12 kHz (−19.6 / −17.5 / −16.5
  against −21.6 / −24.2 / −24.2). Its decoder freezes on loss like the four-band one.

### B. Bit allocations

All fixed per preset; bits per band 0-6 / 6-12 / 12-18 / 18-24 kHz; kb/s = bits per group × 12.

| Preset | Domain | Channel A | Channel B | kb/s | Notes |
|---|---|---|---|---:|---|
| 576 L/R | L/R | 9,6,4,5 | 9,6,4,5 | 576 | |
| 480 L/R | L/R | 8,5,3,4 | 8,5,3,4 | 480 | |
| 384 L/R | L/R | 7,4,2,3 | 7,4,2,3 | 384 | 7/4/2/3 beat 6/4/3/3 by 1 dB |
| 384 M/S | fixed M/S | 8,4,2,3 | 6,4,2,3 | 384 | default for a time |
| 384 adaptive | adaptive | 8,4,2,3 | 6,4,2,3 | 384 | default before the resync field |
| 384 adaptive, short predictors | adaptive | 8,4,2,3 | 6,4,2,3 | 384 | orders 14,14,8,8 |
| 372 + field | adaptive | 8,4,2,3 | 6,4,2,2 | 372 + 15 | 16-tap tree |
| 372 + field, mixed tree, earlier | adaptive | 8,4,2,3 | 6,4,2,2 | 372 + 15 | 16 + 8 tree, floor −14 |
| 372 + field, mixed tree (default) | adaptive | 8,5,2,2 | 6,4,2,2 | 372 + 15 | 16 + 8 tree, floor −18 |
| 372 fixed M/S | fixed M/S | 8,4,2,3 | 6,4,2,2 | 372 | trellis baselines |
| 324 M/S, 324 adaptive | M/S / adaptive | 7,4,2,3 | 5,3,1,2 | 324 | `range`; the third-mix and extra-protection rate |
| 252 M/S | fixed M/S | 6,3,2,2 | 4,2,1,1 | 252 | audibly short |
| 192 mono | mono | 7,4,2,3 | | 192 | |
| 192 mono, mixed tree (default) | mono | 7,5,2,2 | | 192 | |
| 168 mono | mono | 6,4,2,2 | | 168 | `range` |
| 144 / 132 / 120 mono | mono | 5,3,2,2 / 5,3,1,2 / 5,2,1,2 | | 144 / 132 / 120 | narrow mono for a single-channel link |
| 96 mono | mono | 2,2,2,2 | | 96 | link bring-up only |

Measured: at 384 kb/s, segmental SNR dense / piano of the L/R preset went 30.8 / 40.4 (first cut)
-> 38.2 / 47.0 -> 39.4 / 50.9 (24-tap) as the quantiser, predictor, floor and filter changed; M/S
at 384 measured 38.9 / 51.2 in that cut and was preferred by ear on normal mixes ("good" against
"slightly less good" on piano; the L/R preset was "fuzzy on loud parts" on dense material); 576 /
480 / 324 / 252 kb/s measured 47.4 / 44.0 / 35.2 / 30.2 (dense) and 57.6 / 55.3 / 47.3 / 41.7
(piano), on the 24-tap tree of that cut. Clean segmental SNR (dense / piano / peaky) for the 16-tap M/S presets: 384 kb/s 37.7 /
47.9 / 40.6, 324 kb/s 34.1 / 44.3 / 36.6. The mono codecs at half the stereo rate match the stereo
codec per channel: 192 kb/s 38.9 / 47.6 / 41.8, 168 kb/s 36.6 / 43.3 / 38.2. The 144 kb/s mono
preset measured about 38 / 33 / 32 dB (piano / peaky / dense), about 9 dB under 192 kb/s; in blind
listening 192 kb/s mono "sounds good" and every narrower mono preset (168, 144, 132, 120) showed
artefacts in quiet passages. The short-predictor preset (orders 14,14,8,8) measured 0.0-0.5 dB
segmental SNR under the default for about half the predictor work. Taking one bit per group from
channel B's 18-24 kHz band cost 0.0 dB segmental SNR; taking it from band 1 cost 0.5 dB. Moving
channel A's 18-24 kHz bit to 6-12 kHz (A 8,4,2,3 -> 8,5,2,2): an 8 kHz sine 5.7-6 dB less noise,
soft electric piano 7 dB less, piano +0.3 dB, 18-24 kHz noise +3-4 dB, 0.3-1.7 dB slower recovery
under heavy random loss. The 96 kb/s mono preset needed predictor orders 4,4,2,2 (the default order
let the 2-bit quantiser's reconstruction run away to full scale on near-silent input) and strong
leaks (pole 0.90, zero 0.95, step 1/32) to re-converge after loss on a detection-only link; a
1-bit band faulted the fixed-point coder on the target and was avoided.

### C. Stereo

- **Fixed L/R**, **fixed M/S** (M = (L+R)/2, S = (L−R)/2, channel A = M with more bits), and
  **backward-adaptive M/S, L/R, R/L** with the 2-bit side info (section 5).
- Hard-panned piano (signal −24 dBFS RMS), bleed into the silent ear: fixed M/S 384 kb/s −75 dBFS
  RMS (peak −51), fixed M/S 324 kb/s −69 (peak −39), L/R 384 −93, full-band L/R −99, adaptive 384
  −92 dBFS; segmental SNR on that material 45.5 (M/S) -> 48.5 dB (adaptive). On the three normal
  tracks the adaptive codec never left M/S and measured identical to fixed M/S. Under 5 ms fades
  and 1 % random loss it measured equal or better than fixed M/S on every seed tried, with or
  without side info. Blind: both adaptive presets "clean" on the panned piano.
- Exact transformation of every linear state at a switch (filter-bank delay lines, predictor
  reconstruction and difference histories, emphasis memories), coefficients from the dominant
  contributor, step as the weighted sum: switching away and back leaves the linear state unchanged
  to 1e-6 in a host test.
- Side info taken as the block starts versus after the block's groups: with the latter, 1 238 of
  3 000 blocks of hard-panned material that flipped sides three times differed from a decoder fed
  the groups alone (up to −2.8 dB of the peak, about −20 dB for a few ms after each switch); taken
  as the block starts, all 3 000 bit-exact.
- The host tool can withhold the side info, modelling a transport that does not carry it.

### D. Quantisers and step adaptation

- **Uniform vs µ-law companded.** The companded quantiser (µ = 8) gave +7 dB on dense material and
  moved peak errors from −5 to −10 dBFS: with 7 bits and a uniform quantiser, transients after
  quiet passages overloaded it for several samples.
- **Fixed-point quantiser.** Per-band tables of the cell boundaries and centres in the
  residual-over-step domain (Q30), a binary search of `n − 1` comparisons and one multiply; the
  comparison uses the high word of a 32×32 product.
- **Jayant multipliers.** The scale `a` on the log multipliers (0.7), the shrink and grow loading
  thresholds (0.5 / 0.5 of the level count), an extra attack term per consecutive top code (0 in
  every preset), all swept: no gain from changing adaptation speed, loading thresholds or attack
  escalation.
- **Floor.** First cut about −48 dBFS: heard as "fuzzy in quiet sections". −14 log2 (−84 dBFS),
  with the leak aimed at it, fixed that. −18 (−108 dBFS) on the default stereo codec: soft
  electric piano 7-7.5 dB less noise, −50 / −62 dBFS sines 18-21 dB less. In the fixed-point build
  −18 first produced −12 to −17 dBFS bursts at soft onsets, traced to the zero-sign bias (E below);
  after that fix no ticks in a blind listen. The 5-bit field caps the floor at −18.
- **Ceiling.** −2 log2 (a quarter of full scale), −3 for 1-bit bands; raising it to full scale
  changed nothing on 0 dBFS material. The peaky track's −6.7 dBFS peak error at large attacks is the
  same for every backward-adaptive codec tried, did not move with input level, ceiling,
  companding, attack escalation, loading or adaptation speed: it is the first samples of an
  attack, which a backward-adaptive quantiser cannot anticipate.

### E. Predictors and leaks

- **Structure.** Two poles alone (first cut); two poles on the reconstructed signal plus zeros on
  the reconstructed differences: +3 dB on piano with 6 zeros; 24 zeros in the low bands and 12 in
  the high bands gave a further small gain; orders above 8 gave nothing in the first sweep. Short
  predictors 14 / 8: 0.0-0.5 dB below for about 14 % less work in the fixed-point build (encoder
  1 357 against 1 574 cycles per stereo sample).
- **Leaks.** Swept against clean SNR and 1 % random group loss. Pole 0.99, zero 0.996 (zero
  step 0.0035), step 1/128, against the earlier 0.998 / 0.996 / 1/256: 0.5-1 dB lower clean, 3-4
  dB higher under 1 % random loss (dense track 15.6 -> 18.8 dB); the step and pole leaks decide
  recovery, the zero leak barely matters.
- **Per-band pole leak** (lab): a slower pole leak in the upper bands took 4.5 dB of noise off an
  8 kHz tone (7.8 dB at 0.999 in every band) but was 9 dB worse on another passage; not used.
- **|a2| limit per band** (lab): 0.75 by default; closer to 1 lets the pole pair sit near the unit
  circle for a sub-bass tone; a separate band-0 pole leak was also made adjustable. Not used.
- **Fixed point.** First build: Q28 coefficients with 64-bit accumulation. Lab "narrow" build:
  coefficients rounded to Q13 in 16 bits and histories to 16 bits after each update: at most 0.1
  dB against the 32-bit build, so the packed form was adopted: Q13 halfword pairs, 16-bit
  histories, one dual multiply-accumulate per two taps, coefficient leaks as shifts (0.9902 /
  0.9961), 0.0 to +0.4 dB against float and identical under loss. Sign-sign LMS that counts a zero
  history value as positive drifted every coefficient one way in quiet passages (history at about
  −90 dBFS resolution) and burst at soft onsets; counting zero as sign 0 (pole: signum; zero:
  positive, negative or nothing) fixed it for about 52 cycles per band sample.

### F. Emphasis

- **Pre-emphasis** `x[n] − 0.6·x[n−1]` before the filter bank, inverse after: +0.4 dB dense, +1 dB
  piano.
- **Band-0 emphasis** (section 10): β = 0.5 and 0.7 tried. On a synthesiser sub-bass drop band 0's
  step swells and shrinks twice per bass cycle and its noise (0.8-6 kHz) is not under the note;
  β = 0.7 cut the error above 1 kHz there by 11.5 dB, and both values sounded better on bass notes
  in a blind listen (0.7 more so). Costs measured: band 0's noise moves up toward 3-6 kHz
  (A-weighted error +2-8 dB on pads), 0.6-0.8 dB lower SNR under random loss, synth whole-file SNR
  37.9 -> 17.0 dB, dense 32.6 -> 29.9, peaky 34.3 -> 30.6, piano unchanged; heard as noise and
  scratching in later sets and not preferred in a blind check. CPU cost on the target: none
  measurable (±3 cycles per block). Kept as a lab preset; the default has β = 0.

### G. Full-band (zero-delay) codecs

| Preset | Bits per sample | kb/s | Clean (dense / piano / peaky) | 1 % random groups | 5 ms fades |
|---|---|---:|---|---|---|
| full-band 384 L/R | 4 + 4 | 384 | 38.0 / 46.4 / 41.2 | 17.7 / 19.4 / 17.3 | 36.1 / 44.1 / 39.1 |
| full-band 480 L/R | 5 + 5 | 480 | 43.9 / 52.7 / 47.3 | 18.3 / 20.4 / 17.8 | 41.6 / 49.9 / 44.7 |
| full-band 384 M/S | 5 + 3 | 384 | | | |
| full-band 192 mono | 4 | 192 | 39.0 / 46.5 / 41.7 | | 44.2 (piano) |
| (sub-band 384 M/S, 16-tap) | | 384 | 37.7 / 47.9 / 40.6 | 18.8 / 22.8 / 19.0 | 34.9 / 43.9 / 37.5 |

- Same band coder as the sub-band codec (µ = 8, 2 poles + 24 zeros, floor −14, pre-emphasis 0.6,
  same leaks) on the whole 48 kHz signal.
- Fixed-point build: the float decoder took 315 µs of every 333 µs block on the receiver's decoder
  core; the fixed-point one 100 µs, decoding every block; within about 1 dB of float on every
  full-band preset, clean and with lost groups. End to end it measured 1.26 ± 0.26 ms faster than
  the 16-tap sub-band mode (20 runs each, detection-only protection), about 0.9 ms faster with BCH
  protection, and 0.38 ms faster (2.05 against 2.43 ms, 40 runs each) once the sub-band mode used
  the mixed tree.
- Protection history: detection only (every bit error audible as a pop), then a BCH code over the
  top two bits of every sample code (packed first in the group) with the descriptor and tag, then
  a one-error BCH over every bit (current).
- By ear: a "fuzz" or "scratch" on notes over quiet backgrounds, the full-band noise raised by the
  note; measured on quiet piano about 13 dB under the 6-12 kHz signal in the quietest fifth of
  segments, about 3 dB worse than the sub-band codec there and about 5 dB better at 12-18 kHz.

### H. Other zero-delay references

- **IMA ADPCM**, 4 bits per sample, 384 kb/s stereo: clean 38.2 / 45.2 / 40.1 but −5.9 / −20 /
  −6.2 dB under 1 % random group loss and −3.4 / −16 / −5.2 under 5 ms fades: standard IMA never
  recovers from a lost group. A leaky IMA (predictor leak 1 − 256/65536 per sample, about a 30 Hz
  high-pass) measured 37.4 / 43.4 / 38.5 clean, −2.9 / −9 / −2.2 and 1.7 / 6.5 / −1.8 under loss: its
  step index diverges too. Used only for bring-up.
- **G.711 µ-law**, 8 bits per sample, 768 kb/s: noise about 38 dB under the signal, "fuzzy" in
  quiet passages.
- **16-bit PCM**, 1 536 kb/s: reference only.

### I. Behaviour after a loss

- **Which state matters.** In a lab experiment that copied parts of the encoder's state into the
  decoder at the first group after a gap (peaky track, error in the first 11 ms after the return,
  1 / 4 / 20-block losses): nothing copied −24.5 / −18.2 / −20.7 dBFS; step sizes copied exactly
  −35.8 / −34.3 / −31.3; poles, zeros and histories alone within 0.5 dB of nothing; everything
  copied exact. This is why the per-block field carries step sizes.
- **Return after a long gap.** After a 6 s gap the codec was within −9 dBFS of the clean decode in
  the first 20 ms and under −30 dB after 30 ms.
- **Frozen decoder** (section 8): the codec alone at 1 % random group loss drops 2-6 dB against
  the previous behaviour, because its silence is no longer filled; through the receiver's full
  path, with the output stage, no change beyond 0.1 dB under 5 ms fades.

### J. The step-size field

- Sizes and resolution: 5 bits at half a log2 step over 16 log2 units above the floor (built); the
  field is paid for by one bit per group of channel B's top band (0.0 dB).
- Placements built: after the block's groups and outside the code and tag (first build); after the
  groups, applied in every block (a hit moved a decoder in step: SNR 29.2 -> 3.5 dB at a 10^-3 raw
  bit error rate); right after the descriptor, inside the mix's codeword and the tag (current;
  segmental SNR at 10^-3 0 to 0.8 dB above the earlier receiver's on four excerpts).
- Applied in every block at both ends with the encoder snapping its step: clean segmental SNR
  changes 0.00 to −0.03 dB in fixed point and −0.03 to +0.02 dB in float on four excerpts.

### K. Cost of the fixed-point build (target measurements)

150 MHz Cortex-M33, cycles per stereo sample, encode / decode: first measured fixed-point build
(mirrored ring buffers, shift leaks, code run from RAM: code fetched through the flash cache had
cost the encoder 30 % and the per-group stereo decision a factor of 4) 2 400 / 2 700; after the
packed 16-bit pass 1 574 / 1 500 (about half a core each); short predictors 1 357 /
1 283; mono 765 / 717; the float codec 3 607 / 3 276. The zero-sign fix added about 52 cycles per
band sample (37 -> 39 % of a 200 MHz core encoding).

## Further variants and alternative embodiments

The following are disclosed as further embodiments of the general form, whether or not they were
built.

- **Groups and rates.** In other embodiments a group is 1 to 32 samples (for example 2, 8 or 16);
  sample rates of 16, 32, 44.1, 48, 88.2, 96, 176.4 or 192 kHz, with the band edges scaling with
  the rate (four bands of fs/8 each) or with a deeper tree keeping 6 kHz bands at higher rates;
  16- to 32-bit input; any constant bit count per group from about 4 to 128 bits per channel;
  total rates from about 64 to 1 536 kb/s per stereo mix (half for mono).
- **Channels.** One to eight channels per codec instance, coded as independent channels, as one
  or more adaptive pairs (each pair with its own 2-bit side info), or as a mid channel plus
  adaptive pairs; a mono codec whose decoder feeds both ears (as built).
- **Adaptation.** Leaks applied in the log or the linear domain, toward a fixed floor or a fixed
  mid value; the same leak applied to predictor coefficients, stereo energies or any other
  backward-adaptive state; leak rates chosen per band.
- **Bands.** Two to sixteen bands from a tree of two-band QMF pairs, uniform or non-uniform (for
  example splitting only the lower half again, giving 0-6, 6-12 and 12-24 kHz), with linear-phase
  FIR prototypes of 4 to 64 taps, non-symmetric low-delay FIR prototypes with system delays of 3
  to 15, or two-band IIR (polyphase all-pass) half-band pairs; mixed trees with a longer filter at
  the first split and shorter or low-delay ones below (16/8 and 16/D9 as built, 24/8, 32/16,
  16/12).
- **Allocation.** Any fixed allocation per band (for example 9/6/4/5 at 576 kb/s, 8/5/3/4 at
  480 kb/s, 7/4/2/3 at 384 kb/s, 5/3/2/2 at 144 kb/s mono); a set of allocation tables, one per
  link mode or per carrier layout, chosen when the link is set up and named in the link's
  configuration announcement, fixed for the session.
- **Band coder.** Uniform or companded quantisers: µ-law with µ = 2-32, A-law with A = 10-100, a
  piecewise-linear segment law, a power law (cube root or square root), or per-band companding
  constants; tables per band; step leaks 1/16-1/1024 per sample; pole leaks 0.9-0.999, possibly
  slower in upper bands; 0-24 zeros; sign-sign or sign-data LMS; normalised LMS; step floors from
  −12 to −20 log2 and ceilings from −4 to 0 log2.
- **Stereo.** Fixed L/R or M/S; adaptive among two to four domains of the coded pair (L/R, R/L,
  M/S); dwell 2-50 ms, hysteresis 3-12 dB, smoothing 5-50 ms; side info of 1-3 bits per mix
  carried in the block descriptor, in a protected per-mix field, or repeated every N blocks.
- **Step-size field.** 2-16 bits per block at quantisation steps of 0.25-2 log2 units; one, two
  or all bands per block, cycling in any fixed order (by period modulo the band count as
  described, or a permuted order); carried for one mix or every mix of a block; placed right after
  the descriptor (as described), at the start of a mix's first group, or anywhere before the first
  group; protected by the mix's own codeword (as described), by a codeword of its own, by
  repetition or by a codeword shared by all mixes, and always applied in every block whose check
  passes, at both ends, the encoder setting its own state to the dequantised value it sends. The
  same every-block field may carry, in place of or beside a step size, the stereo domain or a
  quantised stereo energy, cycling with the bands.
- **Freezing.** The decoder freezes on any missing or rejected group (as described); it outputs
  zeros (as described) or produces no output at all and lets the output stage supply every sample;
  the same freeze applied to the full-band decoder, to a two-band or eight-band sub-band decoder, or
  to any backward-adaptive decoder with a separate output-side loss handler.
- **Full-band mode.** 3-6 bits per sample; L/R, fixed M/S (5/3 as built) or adaptive stereo; top
  1-3 bit planes first for protection.
- **Emphasis.** Pre-emphasis 0.4-0.9 or none; a fixed band-0 emphasis β of 0.3-0.9 or none
  (default none); a fixed emphasis on any single band.
- **Blocks.** Four groups per block (as described) or 1-32; blocks of 0.1-10 ms; fixed bits per
  group in every mode.
- **Link contract.** The protected set may be the lowest band, the two lowest bands, the top 1-3
  bits of every code, or every bit; side information and the step-size field may be carried by
  any transport with fixed-size blocks (single-carrier or multicarrier radio, wire, optical). The
  codec is unchanged whatever code, code strength, interleaving depth or tag length the transport
  uses, and in either direction (rack to packs, or packs to rack).
- **Implementation.** Floating or fixed point (Q13 to Q30 coefficients, 16- or 32-bit histories);
  MCU, DSP, FPGA or ASIC; encoder and decoder on separate cores with a per-block decoder-state
  snapshot for streamed decoding; several mixes' encoders on one processor or one per processor.

## Also tried in the lab, not used

These were tried and set aside, or are alternatives the embodiment does not use. They are recorded
here as history, not as the method or as recommended variants.

- **Dynamic bit allocation.** Moving bits between bands per block to equalise the bands'
  noise-to-signal was tried in the float codec and reverted: it took the low band from −48 to −26
  dB noise-to-signal in quiet passages; anchored to the fixed split it matched fixed allocation.
- **Noise-feedback coding.** An encoder-side noise feedback (γ = 0.5) in the sub-band codec cost
  0.3 dB SNR and could not be told apart by ear. In the full-band codec an encoder-side shaping
  through a 16th-order LPC of the recent input gained 1-2 dB at 6-12 kHz and 2-3 dB at 12-18 kHz
  for 8-12 dB more noise under 6 kHz on a piano excerpt and more than doubled the encoder's CPU
  time; not used.
- **Delayed-decision (trellis) encoding.** Four paths deciding 2 band samples (sub-band) or 4
  samples (full-band) late: +0.4-0.7 dB segmental SNR and 1.3-1.8 dB better quiet 12-18 kHz noise
  (sub-band, fixed M/S), +0.6-1.1 dB SNR (full-band), for added delay; not used.
- **Subtractive dither** from the code history: heard as fuzz at these bit depths; not used.
- **Per-band replacement on loss.** Earlier builds, for a missing group, made each band's
  replacement from its own prediction and ran it through the synthesis bank; replaced by the
  frozen decoder.
- **Step-size field applied only after a loss.** An earlier build applied each band's field only at
  its first arrival after a concealment and ignored it otherwise; replaced by application in every
  block at both ends. A version that snapped only the decoder's step in every block (the encoder
  not following) measured worse.
- **Not used at all:** cosine-modulated or pseudo-QMF filter banks; stereo by weighted rotations or
  by a downmix plus parametric stereo; encoder-only perceptual scale factors or learned allocation;
  a second-stage quantiser of the residual's quantisation error; variable-length or escape codes;
  sending predictor coefficients or histories in the per-block field, or applying the field on a
  threshold.

## Keywords

sub-band ADPCM; QMF tree; mixed filter tree; frameless codec; constant bits per group; fixed bit
allocation; leaky Jayant step adaptation; log-domain step size; pole-zero predictor; sign-sign LMS;
µ-law companding; adaptive mid/side stereo; backward-adaptive stereo decision; codec side
information in block descriptor; step-size field applied every block; encoder state snapped to the
transmitted value; field inside the error-correcting codeword; decoder freeze on loss; full-band
ADPCM; zero-delay codec; band-0 emphasis; low-delay QMF prototype; two-band ADPCM; narrow mono
codec; fixed-point sub-band codec; leaky IMA ADPCM; unequal error protection; wireless in-ear monitor;
low-latency audio
