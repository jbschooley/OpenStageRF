---
title: "Receiver loss handling for a low-latency digital audio link: per-block loss decided only by the receiver's own block check, a sub-band decoder that freezes on loss, convergence through a protected per-block state field, and an output mute with a fixed linear slide to zero and a fixed ramp-in"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Digital wireless audio receivers with millisecond latency, in particular battery-powered in-ear
monitor bodypacks that receive a continuous stream of short fixed-length blocks (here 333 µs, 16
samples per channel at 48 kHz) protected by a block error-correcting code and a keyed
authentication tag, decode them with a backward-adaptive (ADPCM-family) decoder, and may have two
receive chains and may decode a block's groups before the block is checked. The method concerns
everything the receiver does when a block cannot be played: how that is decided, what the decoder
does, how the decoder gets back in step, and what the listener hears.

## Background and problem

In a wireless monitor link, fades of a few milliseconds happen when a performer moves; at the edge
of coverage scattered bit errors make some blocks uncorrectable; and interference or a foreign
transmitter can produce blocks that are not ours. A receiver has to (a) decide, for every block,
whether it is playable, quickly and without adding latency; (b) keep a backward-adaptive decoder
from producing loud garbage after a loss, when its state no longer matches the encoder's; (c) get
the decoder back into step without sending its whole state; and (d) make the gap itself
inoffensive, without a click at its start or its end, and without sounds that were not in the
programme.

Approaches that synthesise replacement audio inside the codec, or that adapt the length and shape
of a fade to the audio around the loss, are complex and tie the loss behaviour to the codec. A
receiver that mutes on an error-rate estimate needs thresholds and hold times that trade late
muting against needless muting. The method here keeps each part simple and fixed: the decision is
the pass or fail of each block's own check; the decoder does nothing at all for a missing group;
a protected field applied in every block brings the decoder's step sizes back regardless of losses;
and the output does one fixed thing per loss.

## Summary

- **Decision.** For each block period the receiver decides "playable" or "not playable" from its
  own check of that block only: no block received, a block shorter than the plan, an
  error-correcting codeword it cannot correct, a keyed tag that fails after correction, the first
  passing block after any failure (the re-arm rule), a block naming another configuration, or, in
  detect-only modes, a group whose own parity fails. No error rate, threshold, hold time, signal
  strength or soft-decision value enters the decision.
- **Frozen decoder.** For every group that is not decoded, the sub-band ADPCM decoder outputs
  zeros and changes no state: band predictors, histories and step sizes, the synthesis filter
  bank, emphasis memories and stereo statistics all stay as they were.
- **Convergence.** Every block carries, inside the error-correcting codeword and under the tag, a
  5-bit field holding one band's quantised step size (band = block number mod 8); both ends apply
  it in every block, the encoder snapping its own step to the value it sends. With the stereo side
  information carried in every block's protected descriptor and leaky adaptation of every state
  variable, a decoder that resumes from its frozen state is pulled back onto the encoder's without
  any after-loss mode.
- **Output mute (default).** On the first unplayable block the output slides linearly from the
  last sample actually played to zero over exactly 96 samples (2 ms at 48 kHz), each channel from
  its own last sample, then stays at zero while the loss lasts. When a playable block returns, its
  audio is ramped in linearly from zero over exactly 96 samples (6 blocks, 2 ms), after a loss of
  any length. Nothing is repeated, synthesised or derived from the audio.
- **Two receivers.** With two receive chains, both copies of a period are decoded and checked and
  one whole copy is played; the mute runs only for periods in which no copy is playable.
- **Streaming.** A block whose groups are decoded and played before its check, and which then
  fails, gets the same treatment for its remaining groups: the slide starts from the last sample of
  the last group that was played.
- **Variants** include fixed-length pitch repetition with a fixed fade and a fixed cross-fade back
  (built: 32 ms fade-out with a 1-block or a 12-block cross-fade), other fixed ramp lengths and
  shapes, mono or stereo, other codecs and other block sizes.

## General form of the method

1. A receiver receives a stream of fixed-length blocks, each carrying one or more groups of coded
   audio samples, protected by an error-correcting or error-detecting code and by a keyed tag over
   the corrected bits.
2. For each block period the receiver classifies the period as playable or not playable using only
   the result of its own check of that period's block: absence, truncation, an uncorrectable
   codeword, a failed tag, a re-arm rule that withholds the first passing block after a failure,
   a descriptor naming another configuration, or a failed per-group parity. In a detect-only
   configuration a block with a failed group is decoded up to that group and counts as not
   playable from that group on.
3. For each group that is not decoded, the backward-adaptive decoder produces silence and leaves
   all of its state unchanged.
4. In every block the encoder transmits one quantised piece of its adaptive state (one band's step
   size, cycling over the bands with the block number), sets its own state to the dequantised
   value, and places the field inside the block's error-correcting codeword and authentication tag.
   The decoder applies the same dequantised value in every playable block before decoding its
   first group, with no regard to whether a loss preceded it.
5. The receiver's output stage, independent of the codec, handles each run of unplayable periods
   with one fixed technique: in the default form a linear slide from the last played sample of each
   channel to zero over a fixed number of samples, silence for the rest of the run, and a linear
   ramp from zero to full gain over a fixed number of samples on the first playable audio after
   the run.
6. Where two or more receive chains supply copies of each period, the copies are decoded and
   checked and one whole copy is played; a period is unplayable only if no copy is playable.
7. Where groups of a block are decoded and played before the block is checked, a block that fails
   its check, or has a group that fails, is unplayable from the first group not yet played; the
   output stage continues from the last sample played.

Each of the following is also disclosed on its own and in any combination:

- A per-block loss decision taken only from the receiver's own block check results, with no error
  rate, threshold, hold time, signal strength or soft value.
- A sub-band ADPCM decoder that, for a missing group, outputs zeros and moves no state at all.
- A codec state field inside the block's error-correcting codeword and tag, applied in every block
  at both ends, as the means by which a frozen decoder converges after a loss.
- An output mute consisting of a fixed linear slide from the last played sample to zero and a fixed
  linear ramp-in from zero, both 2 ms, with no repetition or synthesis.
- Applying the ramp-in after every loss, of any length.
- Muting only periods in which no copy from any receive chain is playable.
- Continuing the slide from the last sample of a partly played block when the block fails after
  play-before-verify streaming.
- Counting a block that passed its check but had a group fail its own parity as lost for the
  output, while the decoder decodes its good groups and freezes for the failed one.

## Detailed description (one embodiment)

What follows is one embodiment; the numbers in it are examples of the general form above.

### 1. The stream

- 48 kHz audio; a **group** is 4 samples per channel (83.3 µs); a **block** is 4 groups (16
  samples per channel, 333 µs); 3000 blocks per second, each with a 32-bit period number the
  receiver reconstructs from a short header.
- The block carries one to four mixes. Each mix is coded by a frameless sub-band ADPCM codec
  (four bands from a two-stage QMF tree, fixed bits per band, backward-adaptive step sizes and
  pole-zero predictors with leaks, backward-adaptive mid/side, left/right or right/left stereo), or
  in the zero-delay mode by the same coder on the full-band signal. A companion disclosure describes
  the codec; another the block format.
- Block layout (two stereo mixes, default mode): `descriptor (8) | resync field mix 0 (5) | resync
  field mix 1 (5) | groups 0-3 of both mixes | BCH parity per mix | tag (8)`, 302 of 304 payload
  bits. The descriptor carries each mix's 2-bit stereo side info. Each mix's shortened BCH code
  (GF(2^7), t = 2, 14 parity bits) covers the descriptor, the tag, the mix's low-band codes and its
  resync field (77 data bits); the one-byte keyed tag covers the descriptor, every mix's low-band
  codes and every mix's resync field. The whole payload is XORed with a keystream indexed by the
  period. A detect-only mode instead carries two parity bits per group per mix and tags the
  descriptor and those parity bits.

### 2. The per-period decision

The receiver takes each period at a fixed time after the block's arrival (it does not wait longer
when a block is bad). It removes the keystream, corrects every mix's codeword, then checks the tag.

| Condition for the period | Decoder | Output stage | Arms re-arm |
|---|---|---|---|
| no block from any receive chain | every group concealed | unplayable | no |
| block shorter than the plan (truncated) | every group concealed | unplayable | no |
| a mix's codeword uncorrectable | every group concealed | unplayable | yes |
| tag fails after correction | every group concealed | unplayable | yes |
| tag passes, but the receiver is armed (first pass after a failure) | every group concealed; disarms | unplayable | no |
| block naming another configuration (fails our code or tag) | every group concealed | unplayable | yes; after 2 consecutive such blocks that authenticate under the configuration they name, the receiver rebuilds for it |
| passes; detect-only mode; a group's 2 parity bits fail | good groups decoded, failed group concealed | unplayable (from the failed group, or whole block if none played yet) | no |
| passes | side info, resync field, 4 groups decoded | played | no |

"Concealed" for the decoder means the frozen behaviour of section 3. "Unplayable" for the output
stage means the mute of section 5 (or a variant's fill) replaces every sample of the period that
has not already been played. Nothing else feeds the decision: no bit error count, no rate over a
window, no pair of thresholds, no hold time, no RSSI, no soft bits. The rule is fully described by
the pass or fail of the current block and, through the re-arm, of the block before it.

Consequences: a block missing from the air costs exactly that block; a corrupted or foreign block
costs that block and the next passing block (0.67 ms) because of the re-arm; random data reaches
the decoder only by passing the one-byte tag twice in a row (about 1 in 65 536).

### 3. The frozen decoder

For a group that is not decoded, the sub-band decoder's concealment entry point does exactly this:

```
conceal(left, right):
    left  = [0, 0, 0, 0]
    right = [0, 0, 0, 0]
    # nothing else: no state is read or written
```

State that therefore stays exactly as it was before the missing group:

| State | Per | Stays frozen |
|---|---|---|
| step size (log2), Jayant 1-bit sign memory, attack counter | band, channel | yes |
| 2 pole coefficients, up to 24 zero coefficients | band, channel | yes |
| reconstructed-sample history, reconstructed-difference history | band, channel | yes |
| QMF synthesis tree delay lines (3 two-band stages) | channel | yes |
| de-emphasis memory; band-0 emphasis memory (variant) | channel | yes |
| stereo domain, its smoothed energies, its dwell counter | codec | yes |

No replacement signal is formed in any band and nothing is run through the synthesis bank. The
zeros the decoder returns are never heard as such: the output stage replaces every unplayable
period. In the zero-delay full-band mode the decoder's own output for a missing group is likewise
never played; the output stage replaces it.

Reasons for freezing: the decoder's behaviour on a loss becomes trivially identical everywhere it
runs (on a second core, replayed from a recorded job, or redone from a snapshot); a decoder whose
state is restored to a block's start and then given a fully concealed block ends exactly at that
start state; and what the listener hears on a loss is decided in one codec-independent place.

### 4. Convergence after a loss

When playable blocks return, the decoder resumes from the state it had before the loss, while the
encoder has kept running. Three mechanisms, each active in every block whether or not a loss
happened, bring the decoder back onto the encoder:

1. **Stereo side info.** Each block's descriptor carries the encoder's stereo domain as the block
   starts (2 bits per mix), inside every BCH codeword and the tag. The decoder applies it before
   the block's first group; if its domain differs, it switches, transforming every linear state
   exactly into the new domain. A decoder in step finds it a no-op.
2. **Step-size field.** In the default mode each stereo mix's block carries a 5-bit field:

   ```
   k     = period mod 8          # bands 0-3 channel A, 4-7 channel B
   field = clamp(round((log2 step_k − floor) / 0.5), 0, 31)       # floor = −18
   value = floor + 0.5·field
   encoder, before the block's groups: log2 step_k ← value; send field
   decoder, before the block's first group, every playable block: log2 step_k ← value
   ```

   All eight bands' steps are restored within 8 blocks (2.7 ms) of the return. The decoder holds no
   "pending" or "after-loss" state and applies the field identically in every block, so on a clean
   link encoder and decoder stay bit-exact; snapping the encoder's step costs 0.00 to 0.03 dB of
   segmental SNR on four reference excerpts (fixed point, measured). The field sits right after the
   descriptor, so a receiver that decodes groups as they arrive applies it with group 0.
3. **Leaks.** Every adaptive quantity decays toward a fixed value: the log step by 1/128 per sample
   toward the floor, pole coefficients by 0.99 per sample, zero coefficients by 0.996 per sample.
   Any remaining mismatch therefore decays.

The field must be protected because it is applied in every block: a wrong field would move a band's
step in a decoder that was in step, for 2.7 ms until that band's next field. Measured through the
receiver's full path (45 s excerpt, default mode) with the field outside the code and the tag: SNR
fell from 29.2 to 3.5 dB at a raw bit error rate of 10^-3 and from 43.8 to 9.8 dB at 10^-4. With
the field inside the codeword and the tag, a hit on it is corrected like a hit on a low-band code,
or the block fails its check and is unplayable.

The output ramp-in (section 5) lasts 96 samples; the default filter tree's analysis + synthesis
delay is 26 samples, so the samples in which the synthesis bank still holds band samples from
before the loss fall inside the ramp.

### 5. The output mute (default)

The output stage works on the decoded block of the receiver's mix, after the listen mapping
(stereo, left, right or sum), per channel, in integer arithmetic, just before the DAC. Its state:
`lost` (consecutive unplayable periods, 0 = playing), `mute_from[2]` (the sample each channel
slides from), `mute_n` (samples of the slide done), `fade_in` (ramp-in blocks still to apply) and a
history of what was played.

```
MUTE_RAMP = 96          # samples, 2 ms at 48 kHz
FADE_IN   = 6           # blocks of 16 samples = 96 samples, 2 ms

unplayable period (the whole block):
    if lost == 0:
        mute_from[ch] = last sample played on ch     # each channel its own
        mute_n = 0
    for each of the block's 16 sample times:
        out[ch] = trunc(mute_from[ch] · max(96 − mute_n, 0) / 96)
        mute_n += 1
    lost += 1
    remember out as played

playable period:
    if lost > 0:
        fade_in = 6 ; lost = 0                       # after a loss of any length
    if fade_in > 0:
        j = 6 − fade_in                              # 0..5
        for i in 0..15: out[ch][i] = trunc(out[ch][i] · (16·j + i) / 96)
        fade_in -= 1
    if mute_n < 96:                                  # the loss ended before the slide did
        for i in 0..15:
            out[ch][i] += trunc(mute_from[ch] · max(96 − (mute_n + i), 0) / 96)
        mute_n += 16                                 # the slide runs on under the ramp-in
    remember out as played
```

So the slide's first sample equals the last played sample, it falls in equal steps of 1/96 of that
value, its last non-zero sample is 1/96 of it, and from the 97th sample of the loss the output is
exactly zero. The ramp-in's gains are 0/96, 1/96, ..., 95/96 over the first 96 samples of the first
playable audio, then 1. Both lengths are fixed constants: nothing about the slide or the ramp is
derived from the audio before or after the loss, from the loss length (beyond whether it is
ongoing), or from reception quality.

Properties of the arithmetic as built:

- A loss shorter than the slide (fewer than 6 blocks) does not cut the slide short: the slide's
  remaining samples, on the same fixed schedule, are added to the returning audio while that audio
  is ramped in from zero. The output therefore never drops from the slide's value to zero; the
  played signal is the sum of the fixed slide running out and the fixed ramp-in, both the same
  length and shape as after a long loss. (In an earlier build the slide stopped where it was and
  the ramp-in started at zero, which dropped the output by up to about 83 % of the last sample
  after a one-block loss; that arrangement is listed among the variants.)
- A loss that starts during a ramp-in slides from the last (partly ramped) sample played; the next
  return ramps in again from zero over the full 96 samples.
- In stereo the two channels slide from their own last samples with the same gain schedule; a mono
  mix plays the same signal on both channels and slides identically.
- A change of style takes effect only when the output stage is idle (not inside a loss, a slide,
  a ramp or a cross-fade).

Typical consequences: a single missing block (0.33 ms) plays 16 samples of slide, then the
returning audio ramps in over 2 ms while the remaining 80 samples of the slide run out under it; a single corrupted block plus its re-arm block plays 32 samples of slide; a 5 ms run
of missing blocks plays the full 2 ms slide, 3 ms of silence and a 2 ms ramp-in.

### 6. Two receive chains (pairing)

With two radios on the same frequency, each delivers its copy of each period. At the period's
fixed take time:

- Only one copy, or two identical copies: that copy is checked as in section 2.
- Two copies that differ: both copies are BCH-decoded and both are tag-checked, every time, each
  independently of the other's result. One whole copy is chosen by fixed rules: a copy that
  decodes beats one that does not; then one whose tag passes beats one that fails; then the lower
  score (in the BCH modes the sum of the Hamming distances from the copy's corrected codewords to
  both received copies; in detect-only modes the number of groups whose parity fails); ties go to
  the preferred radio. No bit is moved from one copy into the other.
- The chosen copy's outcome is the period's outcome in section 2, so the period is unplayable only
  if no copy decodes and passes the tag, or none arrived, or the re-arm withholds it.

The mute therefore runs only for periods in which neither radio delivered a playable block. Its
lengths do not change with diversity, and the take time does not move when a copy is bad, so a
period's playability never shifts the output timeline. (Pairing is the subject of a companion
disclosure.)

### 7. Play-before-verify streaming

A receiver may decode and play a block's groups while the block is still arriving, before its code
and tag are checked, provided the previous block passed under the current key and the receiver is
not re-arming (a companion disclosure). In that case:

- In detect-only modes, groups are streamed only up to the first group whose own parity fails; the
  take later decodes the block's good groups and marks the block unplayable.
- If the whole block's check fails, or any group was concealed, the period is unplayable. The
  decoder's state is restored from the copy taken at the block's start, and the checked block's
  calls (every group concealed) are replayed, which leaves the state exactly at the block's start.
- The output stage keeps the groups already played as played and treats the remaining groups as
  the start (or continuation) of a loss:

```
unplayable after groups 0..k−1 were played:
    if lost == 0:
        mute_from[ch] = last sample of group k−1 as played on ch   (k > 0)
                      = last sample played before the block         (k = 0)
        mute_n = 0
    groups k..3 continue the slide exactly as in section 5
    lost += 1 ; remember the block as played
```

The listener therefore hears the same thing for a block that failed after streaming as for one
that was never received, shifted to start where playback actually stopped.

### 8. Results from the sources

- Through the receiver's full path in simulation (rack encoder, block transmitter, a simulated
  link with 5 ms fades about once a second, the pack's receiver, the fixed-point decoder and the
  output stage in its pitch-repetition variant), default mode, segmental SNR before and after the
  change to the frozen decoder and the every-block field: 32.5 to 32.5, 33.7 to 33.6, 41.4 to 41.3
  and 37.8 to 37.8 dB on four excerpts. The codec alone, with 1 % random group loss and no output
  stage, drops 2-6 dB, because the frozen decoder's silence replaces what the codec used to
  produce; the output stage is what is heard.
- With the field inside the codeword and the tag, at a raw bit error rate of 10^-3, segmental SNR
  on four excerpts 32.8, 34.1, 42.1 and 38.0 dB (previous receiver, which did not apply a field in
  this path: 32.0, 33.5, 41.6, 38.0); at 10^-4 unchanged within 0.1 dB.
- Host tests: a fixed-point decoder that conceals 37 groups outputs zeros for them and then
  decodes the following groups exactly as a decoder that never saw the loss (its state did not
  move), for the default stereo, low-latency stereo and default mono codecs; with the field in
  every block, encoder and decoder keep identical step sizes after every one of 12 000 groups; the
  mute starts at the last played sample, is exactly zero after 96 samples and ramps back in from
  near zero; after losses of 1, 2 and 5 blocks in a 330 Hz tone near its peak, no sample-to-sample
  step in the output exceeds 8 % of the tone's amplitude (the test fails with the slide cut short);
  in the repetition variant, a block lost after two of its groups were played gets, for its last
  two groups, exactly the fill a whole lost block would get.
- A blind listening comparison was made of four handlings of the same 5 ms dropouts about once a
  second on four excerpts: the mute described here, pitch repetition with a 1-block cross-fade,
  pitch repetition with a 4 ms cross-fade, and two radios fading independently with pitch
  repetition. The mute was preferred on music.
- A 14-hour bench run of the receiver recorded 4 fade events; the 5 ms-per-second fade rate above is
  a stress rate.

## Variants and alternative embodiments

- **Repetition styles (built).** In other embodiments the output stage, for each run of unplayable
  periods, plays one fixed-length pitch repetition instead of the slide: on the run's first block
  it finds a pitch lag by autocorrelation of the mono sum over the last 256 output samples (lags
  32-400 samples, 120 Hz to 1.5 kHz; a coarse pass at a quarter rate, then ±3 samples at full
  rate), then continues the last good audio one lag back, copying the period as it is, with a gain
  that falls by 1/96 per block to zero over 96 blocks (32 ms). On return after fewer than 30
  unplayable blocks (10 ms) the decoded audio is cross-faded in from the fill's continuation with
  weight (t/T)^2 on the decoded side, T = 1 block (0.33 ms), or in a second built variant T = 12
  blocks (4 ms); after 30 or more blocks the return is ramped in linearly over 6 blocks (2 ms). The
  fill is never fed back into the codec.
- **Ramp lengths.** Slide lengths of 8 to 960 samples (0.17-20 ms at 48 kHz), for example 48, 96,
  192 or 480; ramp-in lengths of 8 to 1 920 samples, equal to or different from the slide; lengths
  in blocks or in samples; scaled to the sample rate (for example 192 samples at 96 kHz for 2 ms).
- **Ramp shapes.** Linear (as described), raised-cosine, quarter-sine, squared or cubic,
  exponential with a fixed time constant; after a loss shorter than the slide, the slide running
  on under the ramp-in (as described), the ramp-in starting at zero with the slide cut short (an
  earlier build), or the ramp-in starting at the gain the slide had reached; all fixed in advance
  and the same for every loss.
- **Mute level.** Exactly zero (as described), or the converter's mid-code; a hard mute with no
  slide and no ramp (the decoder's frozen silence passed straight to the output).
- **Channels.** Mono, stereo (as described), or multichannel, each channel sliding from its own
  last sample or all channels on one schedule; applied before or after the listen mapping and the
  volume control.
- **Codecs.** The frozen decoder applied to sub-band ADPCM with two to sixteen bands, to full-band
  ADPCM, to G.722-style codecs, or to any backward-adaptive decoder; the output mute applied to
  PCM, µ-law or low-delay transform codecs as well. The per-block state field: 2-16 bits carrying
  a step size, a stereo domain or another adaptive quantity, cycling over bands in any fixed order,
  always protected by the block's code and tag and applied in every block.
- **Blocks and checks.** Blocks of 0.1-10 ms with 1-32 groups of 1-32 samples; any sample rate from
  16 to 192 kHz; BCH, Reed-Solomon, LDPC, Golay, Hamming or convolutional codes, or detection-only
  parity per group kept as bits separate from the codec words; tags of 4-32 bits from any MAC;
  with or without the fixed one-block re-arm.
- **Receive chains.** One, two, or more receive chains; pairing by decode-and-check of every copy
  as described; streaming of one preferred chain's partial blocks.
- **Applications.** In-ear monitors, wireless microphones and instrument links (reverse
  direction), intercom, hearing assistance, low-latency game and conference audio.
### Carrying more data

The loss handling does not depend on how much the link carries. Whatever is changed to fit more
audio or control into the link, the same six parts apply unchanged: (1) each period is playable or
not from the receiver's own check of that period's block alone; (2) the decoder freezes for every
group it does not decode; (3) one or more protected state fields in every block, applied at both
ends in every block, bring a frozen decoder back; (4) the output stage runs one fixed slide to zero
and one fixed ramp-in per loss; (5) with several receive chains only a period with no playable copy
is unplayable; (6) a block that fails after some of its groups were played gets the same treatment
for the rest. In other embodiments:

- **Faster or denser modulation.** 2-, 4-, 8- or 16-level FSK or GFSK, π/4-DQPSK, 8-PSK, 16- to
  256-QAM on one carrier, or OFDM with any FFT size (64 to 4 096 points) in which the blocks ride in
  the audio's own data symbols with one constellation for every data sub-carrier and one interleaver
  over the whole burst; symbol rates from about 50 ksym/s to 10 Msym/s; one modulation and code
  profile per carrier, chosen by the operator for the carrier.
- **More mixes or channels per carrier.** 1 to 16 mixes per block, mono, stereo or multichannel,
  each with its own codeword, its own state fields and its own place in the block; the receiver
  checks every mix's codeword and the tag covering all of them, as described, and decodes its own.
- **More carriers or radios.** Several carriers from one transmitter, each an independent stream
  with its own blocks, mixes, state fields, beacon and receivers; a receiver tuned to one of them
  handles its losses exactly as described.
- **Block and group sizes.** Groups of 1 to 32 samples; 1 to 32 groups per block; blocks from about
  50 µs to 10 ms and payloads of 8 to 1 024 bytes; the loss decision stays per block, the freeze per
  group, and the slide and ramp lengths stay fixed in samples or in time whatever the block length.
- **More bits per group, higher sample rates and bit depths.** Any fixed number of bits per group
  per mix (for example 32 to 128 per stereo group); 44.1, 48, 88.2, 96 or 192 kHz with the slide and
  ramp lengths scaled to keep 2 ms (or any fixed length); 16- to 32-bit input and output.
- **Allocation chosen at link set-up.** A set of fixed per-band allocations, one per link mode or
  per carrier layout, chosen by the operator when the link is set up and fixed for the session (never
  switched from block to block); the receiver learns it from the authenticated configuration
  announcement, and freezing and the state fields work per band as described.
- **More state fields per block.** Beside one band's step size per block (as described): the step
  sizes of several bands, or of every band, in every block; the stereo domain (as described, in the
  descriptor) or quantised stereo energies; a band-0 emphasis or other filter memory quantised; any
  other backward-adaptive quantity except predictor coefficients or histories. Each field in the
  block's protected codeword and under its tag, applied in every block at both ends with the encoder
  snapping its own state to the sent value.
- **Several fields cycling at different rates.** For example one band's step in every block (8-block
  cycle) and the stereo energies every 16th block, each field's schedule a fixed function of the
  period number so neither end needs addressing bits.
- **Budget trades.** The block's bits divided among audio, protection, state fields and control
  bits by fixed per-mode plans: more audio bits with fewer protected bits, more protection with a
  lower codec rate (as the `range` mode does), more field bits paid for by one bit per group of a top
  band (as described), more control bits per block; each plan fixed for the session.

### Correcting more errors

Stronger protection changes how often a block is playable, not how the receiver decides: a period is
playable when the block decodes and its tag passes (and the re-arm is satisfied), and otherwise it is
not. In other embodiments:

- **Stronger or different codes.** Shortened binary BCH over GF(2^6) to GF(2^10) with t = 1 to 8;
  Reed-Solomon over GF(2^4) to GF(2^8); Golay (23,12) or (24,12) per group; extended Hamming per
  group; LDPC codes of the designer's own construction; polar codes with a fixed frozen set;
  convolutional codes terminated per block; turbo codes; concatenated codes (an outer BCH or
  Reed-Solomon over an inner convolutional or LDPC code), decoded by one fixed decoder per code;
  every parity bit always sent.
- **Protecting more of each mix.** The lowest band (as described), the two or three lowest bands,
  the top 1-3 bits of every code, or every bit; the descriptor, the tag and the state fields always
  inside every protected codeword, whatever else it covers; several protection classes in one block
  with different t.
- **Stronger codes per link mode.** Each link mode with its own fixed code and protected set, the
  mode chosen by the operator at set-up and announced in the beacon (as the `standard`, `range` and
  `direct` modes are); never changed from block to block.
- **Interleaving.** Codeword bits interleaved across the block's groups (each mix's codeword
  already spans all four groups, as described) or across a fixed number of consecutive blocks
  (2 to 8), adding that many blocks of latency at the receiver; a block is then playable when every
  codeword covering it decodes and its tag passes.
- **Erasures from missed periods.** With interleaving or a code spanning several blocks, the
  positions of bits from periods the receiver knows it did not receive (no block, or a truncated
  one) are given to the decoder as erasures; the erasures come only from the receiver's own record
  of missing periods.
- **Soft-decision decoding.** The receiver's own code decoded from soft demodulator values of one
  received copy (soft BCH or Chase decoding, belief propagation for LDPC, a soft-input Viterbi or
  turbo decoder) with one fixed decoder; whether the period plays is still decided only by whether
  the decoder's output is a codeword whose keyed tag passes.
- **Longer or finer tags.** Keyed tags of 8 to 64 bits per block, or a keyed tag per group (for
  example 4 to 8 bits each, every one always checked), or one tag per mix; a failed group tag makes
  that group and the rest of the block unplayable for the output; no CRC anywhere.
- **Re-arm.** The fixed one-block re-arm after each failed check (as described), or none.
- **The uplink.** The same receiver loss handling in the reverse direction: a rack receiving audio
  from packs (wireless microphones or instruments) decides each period from its own check of that
  pack's block, freezes that pack's decoder, applies the pack's every-block state field, and mutes
  with the same fixed slide and ramp; several rack receivers per pack paired as described.

### Alternatives not used

These are named here as alternatives that the method does not use.

- Muting decided from an error rate with two thresholds and a hold time, or from counts of
  consecutive blocks of a kind; deciding whether to decode or mute from soft bits, log-likelihood
  ratios, noise power or per-symbol quality values; a fade applied to the audio before the loss; an
  overlap-add of correlated and uncorrelated components on the return; comfort noise or a second
  fill started on a timer after the slide; parity taken from the codec's own bits or mute codes fed
  into the decoder; making replacement band signals from stored band signals and combining them in
  the synthesis bank; extrapolating the waveform inside the codec; applying the step-size field only
  on blocks that follow a loss, or only when it differs from the decoder's step by a threshold;
  chaining several concealment techniques on a timer within one loss; fade or cross-fade lengths or
  gains computed from the audio around the loss; noise mixed into a fill; feeding a fill back into
  the codec's state.
- For carrying more data: switching the bit allocation from block to block or by an adaptive
  controller; a refinement layer that re-quantises a residual's quantisation error; variable-length
  or escape codes; hierarchical modulation; different modulations for different mixes on one carrier;
  link profiles assigned per device or mix class by software; one mix's content split across, or
  diversity-coded over, two carriers or radios; sending predictor coefficients or histories in a
  state field.
- For correcting more errors: sending a block more than once, or the same block on two frequencies,
  repetition with frequency hopping; receiver-requested retransmission (ARQ) in either direction;
  puncturing parity bits; a per-block CRC; changing the bits two received copies disagree on,
  splicing parts of copies, or checking one copy and reading the other only if it fails; soft
  values combined across receive chains; trial bit flips against the prediction error; a cheap
  decode tried first and an expensive one only on failure; erasures taken from signal strength or
  other reliability values; per-group checks run only when the whole-block check fails; substituting
  expected descriptor values before a re-check; resetting the decoder's state (steps, predictors)
  after a long loss, which would change its scale factors only after losses.

## Keywords

packet loss handling; output mute; linear slide to zero; fixed ramp-in; 2 ms fade; frozen decoder;
decoder freeze on loss; sub-band ADPCM; backward-adaptive decoder convergence; step-size field
every block; field inside error-correcting codeword; keyed tag; block check; re-arm; no error-rate
muting; two-receiver pairing; diversity; play before verify; streaming decode; partial block loss;
wireless in-ear monitor; low-latency wireless audio
