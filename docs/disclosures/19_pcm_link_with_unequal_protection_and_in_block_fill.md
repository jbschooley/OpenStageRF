---
title: "Uncompressed 16-bit stereo PCM over a ~2 Mb/s audio radio block: the top bits of every sample under two symmetric, sample-interleaved BCH codewords with detection parity inside them, bare low bits, one keyed tag over everything, partial play with a straight-line fill of the samples a failed codeword carried, and a BCH decoder with a root-dividing byte-stepped Chien search"
author: "Anonymous"
date: "2026-10-16"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Digital wireless audio links for in-ear monitoring and similar uses, where a transmitter sends a
continuous stream of short fixed-length blocks on one carrier and a battery-powered receiver must
play them within a couple of milliseconds. This disclosure concerns a link mode that carries one
stereo mix as uncompressed 16-bit PCM (no codec, no codec delay) on a carrier of about 2 Mb/s, how
the few bits left over in each block are spent on error protection, what the receiver plays when
part of a block cannot be corrected, and how the error-correcting decoder is made fast enough for
a microcontroller receiver.

## Background and problem

A stereo mix of 16-bit samples at 48 kHz is 1 536 kb/s. A sub-GHz transceiver running a
four-level FSK at about 2 Mb/s carries 632 payload bits in a 333 µs block, 3 000 blocks a second,
so after the PCM (512 bits per block) and the block's own fields only about a hundred bits per
block are left for protection. That is not enough to correct every bit of every sample, and
codecs at lower rates add delay, cost CPU and cap the quality near 45 dB SNR.

Not all bits of a PCM sample matter alike: an error in the top bits is a loud click, an error in
the lowest bits is noise far below the signal. A receiver also has, inside each block, sixteen
consecutive samples per channel, so a sample that is known to be wrong can be replaced from its
neighbours. Whole-block concealment (muting) on every uncorrectable block turns each failure into
an audible dropout. The problem is to spend about 100 bits so that dropouts are rare at high bit
error rates and on short bursts, wrong top bits are almost never played, the samples still go on
air in time order (so the transmitter can stream the block a group at a time), and the receiver's
worst-case decode fits a fraction of a block on a microcontroller.

## Summary

Every sample's 16 bits go on air in time order, MSB first. The top 10 bits of every sample are
protected; the low 6 bits are bare: in no codeword, not checked, not gathered anywhere. The
protected bits are split between **two shortened BCH(255, 207) codewords (m = 8, t = 6)**:
codeword 0 covers the even-numbered samples of the block, codeword 1 the odd ones, both channels.
Each codeword also covers the block descriptor and the keyed tag, and carries **detection parity
bits inside its data** (4 and 3 bits: interleaved parity checks), so that every one of the 103
spare bits is used. One **keyed tag** covers the descriptor and the top bits of all samples.

The receiver decodes both codewords every time. If both decode and pass their detection parity,
the tag is checked and the block plays or is concealed whole. If exactly one fails, the block
plays (unless the receiver is re-arming after a failure) with the failed codeword's samples,
every other sample of the block, each **filled by the straight line between its two neighbours
of the same block** (a hold at the block's edge). If both fail, the block is concealed whole.

In a simulation over three recordings this kept 70.8 dB segmental SNR at a bit error rate of
10^-3 and turned the 10 whole-block dropouts a second of one long BCH code at 10^-2 into 0.9 plus
about 670 filled samples a second, with no wrong top bits played. A BCH decoder whose Chien search
divides each root out of the error locator as it finds it, steps each term with one byte-table
read and solves the last two roots in closed form makes the worst correctable block 2.6 times
cheaper, about 44 000 cycles on an emulated Cortex-M7.

## General form of the method

1. A block carries N consecutive samples of each of C channels as b-bit PCM, in time order, each
   sample's bits contiguous and most significant first, plus a short descriptor and a keyed tag.
2. The top k bits of every sample are the protected bits; the low b − k bits are bare and are
   never placed in a codeword, gathered into a region of their own, or checked.
3. The protected bits are divided among W ≥ 2 codewords of a binary BCH code so that each codeword
   carries an equal share of the samples, interleaved in time (codeword j carries the samples s
   with s mod W = j, all channels). Each codeword also covers the descriptor and the tag.
4. Bits the block has left that cannot buy another corrected error become detection parity bits
   inside the codewords' data: check c of codeword j is the parity of the codeword's data bits i
   with i mod n~j~ = c.
5. The transmitter computes the keyed tag over the descriptor and every protected bit of every
   codeword, then each codeword's detection parity and BCH parity, and sends every parity bit.
6. The receiver decodes every codeword of every block, each in turn, writing the corrected shared
   fields back before the next is decoded. A codeword that does not decode, or decodes but fails
   its detection parity, has failed.
7. If no codeword failed, the tag is checked: on a pass the block plays; on a fail the block is
   concealed whole and the receiver re-arms (the next passing block is not played).
8. If some but not all codewords failed, the tag cannot be checked. If the receiver is not
   re-arming and the corrected descriptor names the plan in force, the block plays with the
   failed codewords' samples filled; otherwise it is concealed whole. Such a block neither ends
   nor starts a re-arm.
9. If every codeword failed, the block is concealed whole and the receiver re-arms.
10. The fill acts on decoded samples: a flagged sample between two good samples of the same block
    becomes the straight line between them; flagged samples at the block's edge hold the nearest
    good sample. Nothing outside the block is used. All channels are filled alike.
11. Errors in the bare bits pass through to the output.
12. With two receivers, both copies are checked whole and one whole copy is played, chosen by a
    symmetric rank.

Each of the following is also disclosed on its own and in any combination:

- Unequal protection of uncompressed PCM in a fixed audio radio block: the top bits of every
  sample under BCH, the low bits bare, the samples in time order on air.
- Two or more symmetric codewords, each over every W-th sample of both channels, so that a failed
  codeword costs only isolated samples with good neighbours.
- Detection parity bits placed inside the BCH codewords' data, corrected with them, used to
  reject miscorrections where the tag cannot be checked.
- Partial play of a block whose keyed tag cannot be checked because one codeword failed, gated by
  the receiver's re-arm state and the corrected descriptor.
- A same-block straight-line fill of the samples carried by a failed codeword.
- A BCH decoder whose Chien search divides out each root as found, steps a byte per term with one
  table read, solves the last two roots by a half-trace table, and checks the found positions
  against the received syndromes before flipping any bit.

## Detailed description (one embodiment)

What follows is one embodiment; the numbers in it are examples of the general form above. The
~2 Mb/s block is a provisional design; nothing here has run on a radio. Results marked simulated
come from host simulations of the transmitter, a channel model and the receiver; cycle counts
marked emulated are instruction counts of the target build run in an emulator with an in-order
cycle model.

### 1. The block and its budget

The radio sends a 660-bit block every 333 µs (3 000 blocks a second, 1.98 Mb/s): sync word 16,
header 8, payload 632, guard 4. A four-level FSK sub-GHz transceiver (for example a Silicon Labs
EFR32FG23-class part) is one example. Payload budget:

| Item | Bits |
|---|---:|
| block descriptor (format generation, reserved bits, 4 bits of side information unused here) | 8 |
| keyed tag | 8 |
| in-band control bit (the payload's last bit) | 1 |
| PCM: 16 samples × 2 channels × 16 bits | 512 |
| **spare for protection** | **103** |
| two BCH(m 8, t 6) codewords, 48 parity bits each | 96 |
| detection parity (4 in codeword 0, 3 in codeword 1) | 7 |
| left | 0 |

The seven bits left after the two codewords cannot buy another corrected error (t = 7 on one
codeword needs 8 more parity bits), so they became detection parity. If the payload is 640 bits
instead, the 8 extra bits give t = 7 on one codeword.

Codeword data: descriptor 8 + tag 8 + 8 samples × 2 channels × 10 bits + detection parity (4 or
3) = 180 / 179 bits; with parity 228 / 227 bits, shortened from BCH(255, 207).

### 2. Layout on air

```
desc(8) | g0 | g1 | g2 | g3 | det0(4) par0(48) | det1(3) par1(48) | tag(8) | control bit
          each group 128 bits: sample i of the group (i = 0..3), left 16 bits then right 16, MSB first
offset:   8  136  264  392    520      524       572      575         623      631
```

Codeword j covers samples s with s mod 2 = j: on air the two codewords alternate every 32 bits
(one sample's two channels). Within a codeword's data the order is: descriptor, tag, then for
s = j, j + 2, …, 14 + j the top 10 bits of the left and of the right sample, then its detection
parity. The samples go out in time order a group of four at a time, so the transmitter sends each
group to the radio as soon as it is ready; only the parity and the tag wait for the block's end.
The whole payload is XORed with a keystream that depends on the link key, a per-transmitter salt
and the block's period number, the same in every link mode.

### 3. Transmitter

```
for each block:
    write descriptor and the 16 x 2 samples (as captured, no codec) into their places
    tag = keyed_tag(key, period, descriptor || top 10 bits of all 32 sample codes in block order)
    for j in 0, 1:
        data_j = descriptor || tag || top 10 bits of samples j, j+2, ... (left, right)
        det_j  = for c in 0..n_j-1: parity of data_j bits i with i mod n_j = c   (n_0 = 4, n_1 = 3)
        par_j  = BCH parity of (data_j || det_j)
        write det_j, par_j at their offsets
    XOR the payload with the period's keystream; set the control bit
```

The keyed tag is one byte of a message authentication code, for example a Poly1305 tag under a
one-time key from a ChaCha20 block indexed by the salt and the period number, truncated to 8
bits. It never covers the bare bits.

### 4. Receiver

```
remove the keystream
failed = {}
for j in 0, 1:                                   # always both, whatever the other's result
    gather codeword j (descriptor, tag, its samples' top bits, det_j, par_j)
    if BCH decode fails or detection parity of the corrected data != det_j: failed += j
    else: write the corrected bits back into the block (descriptor and tag included)
if failed == {}:
    if tag ok: play; end any re-arm
    else:      conceal whole block; re-arm
elif failed == {0, 1}:
    conceal whole block; re-arm
else:                                            # exactly one codeword failed
    if not re-arming and descriptor names our plan:
        decode samples; fill the failed codeword's 8 samples per channel; play
        (re-arm state unchanged)
    else: conceal whole block
```

"Re-arm" is the link's fixed one-block rule: after a failed check, the next block that passes
is not played; the one after it is. Whole-block concealment is the link's ordinary output
concealment: the last played sample slides linearly to zero over 96 samples, then silence until
good audio returns, which ramps in. A partially played block is a received block, not a lost one.

### 5. The per-sample fill

```
conceal_samples(block, mask):            # mask bit s = sample s is to be filled; both channels alike
    if mask is empty or every sample: return
    for each channel, for each maximal run [s, e) of flagged samples:
        a = s - 1 (good sample before), b = e (good sample after)
        if both exist: v[x] = v[a] + (v[b] - v[a]) * (x - a) / (b - a)   for x in [s, e)
        elif only a:   v[x] = v[a]
        elif only b:   v[x] = v[b]
```

A lost codeword leaves isolated samples, each between two good ones, so each becomes their mean;
at the block's ends the nearest good sample is held (sample 0 when codeword 0 is lost, sample 15
when codeword 1 is). The fill uses only samples of the same block, acts on decoded samples after
the bits are turned into samples, and runs only when a codeword of that block failed. A receiver
that decodes ahead in a pipeline records the mask, and its replay fills the same samples.

### 6. Why a tag-less block may play, and how often that is wrong

A block reaches the partial-play branch only if one codeword decodes and passes its detection
parity while the other fails. For random bits, a codeword decodes by chance with probability about
V(228, 6) / 2^48 ≈ 6·10^-4 and then passes its detection parity 1 time in 16 (or 8), and a garbage
block that fails both codewords re-arms the receiver, so a stranger's or a corrupted block rarely
gets there (calculated). A real block whose surviving codeword was miscorrected plays wrong top
bits: in the study (section 7) that happened 0 times in 3 × 45 s at every random bit error rate up
to 10^-2 and at most 0.44 samples a second on 32-bit bursts at 10^-2 (simulated). Without the
detection parity the same two codewords played 0.15 wrong samples a second averaged over the
burst and random conditions at ≥ 10^-3; with it, 0.

### 7. The protection study

Three 45 s recordings (R, dense rock; P, piano; O, orchestral), as 16-bit PCM blocks, through a
model of the transport: each scheme's codewords placed on air per scheme, decoded in turn with
shared bits written back, the keyed tag modelled (a wrong protected bit passes it 1 time in 256),
the re-arm, whole-block loss through the output concealment and per-sample fill through the
function above. Channels: independent bit errors ("random"), and two-state bursts of mean 8 or
32 bits in which half the bits flip, at the same mean bit error rate. Every scheme spends at most
the 103 spare bits; a first sweep ran 71 schemes at 15 conditions (1 065 runs).

Cells: segmental SNR, mean of the three recordings (dB, 20 ms segments capped at 80 dB) / whole
blocks concealed per second / samples filled per second [/ wrong protected samples played per
second] (simulated):

| Scheme | random 10^-3 | random 10^-2 | burst8 10^-3 | burst8 3·10^-3 | burst32 10^-3 |
|---|---:|---:|---:|---:|---:|
| one BCH(m 9, t 11), top 10 bits | 70.8 / 0 / 0 | 56.1 / 10 / 0 | 60.7 / 19 / 0 | 35.5 / 77 / 0 | 37.0 / 83 / 0 |
| one BCH(m 10, t 10), all 16 bits | 77.4 / 0 / 0 | 10.2 / 315 / 0 | 41.0 / 76 / 0 | 12.6 / 264 / 0 | 28.6 / 123 / 0 |
| 2 × BCH(8, 6), top 10, block concealed on any failure | 70.7 / 0 / 0 | 31.5 / 80 / 0 | 57.5 / 25 / 0 | 31.0 / 96 / 0 | 36.2 / 87 / 0 |
| **2 × BCH(8, 6), top 10, samples in time order (chosen)** | **70.8 / 0 / 0** | **53.2 / 0.91 / 668** | **58.3 / 3.2 / 614** | **41.9 / 17 / 2048** | **43.3 / 45 / 583** |
| 2 × BCH(8, 6), each codeword's samples in one half of the block | 70.8 / 0 / 0 | 53.0 / 0.89 / 684 | 57.5 / 1.2 / 770 | 43.7 / 8.2 / 2454 | 53.9 / 6.7 / 1012 |
| 2 × BCH(8, 6), codeword = 8 consecutive samples | 70.8 / 0 / 0 | 42.9 / 0.89 / 684 | 46.1 / 1.2 / 770 | 26.9 / 8.2 / 2454 | 41.3 / 6.7 / 1012 |
| 3 × BCH(8, 4), interleaved | 70.8 / 0 / 0 | 45.4 / 1.3 / 1724 / 0.09 | 60.1 / 9.7 / 231 | 40.4 / 35 / 854 / 0.2 | 41.9 / 53 / 392 / 0.82 |
| 7 × BCH(7, 2), interleaved | 70.4 / 0.27 / 4 | 19.8 / 108 / 2730 / 39 | 53.8 / 15 / 245 / 13 | 32.4 / 43 / 892 / 42 | 45.8 / 17 / 686 / 35 |

How many top bits to protect (chosen layout; the second column is the noise of bit errors in the
bare bits at 10^-3 on R):

| Protected top bits | bare-bit noise at 10^-3 | random 10^-3 | random 10^-2 | burst8 10^-3 | burst32 10^-3 |
|---:|---:|---:|---:|---:|---:|
| 6 | −64.9 dBFS | 48.1 / 0 / 0 | 37.1 / 0 / 103 | 47.2 / 1.2 / 317 | 45.2 / 23 / 410 |
| 8 | −76.9 dBFS | 59.9 / 0 / 0 | 47.6 / 0.04 / 298 | 55.0 / 1.8 / 433 | 45.4 / 34 / 511 |
| **10** | **−88.9 dBFS** | **70.8 / 0 / 0** | **53.2 / 0.91 / 668** | **58.3 / 3.2 / 614** | **43.3 / 45 / 583** |
| 11 | −94.9 dBFS | 74.5 / 0 / 0 | 53.2 / 1.5 / 957 | 57.9 / 4.0 / 722 | 41.9 / 49 / 614 |

Reading it:

- Up to 3·10^-3 random, one long code over the top 10 bits and the two codewords are the same (no
  failures; the bare bits' noise sets the score). At 10^-2 the long code loses 10 blocks a second,
  each an audible dropout, where the two codewords lose 0.9 and fill about 670 samples. More,
  shorter codewords fail too often and start passing wrong top bits.
- Partial play is what makes two codewords pay: the same codewords concealing the whole block on
  any failure lose 80 blocks a second at 10^-2.
- On bursts the layout decides. Each codeword's samples in one half of the block keeps a burst
  inside one codeword (6.7 dropouts a second on 32-bit bursts against 45), but it needs the whole
  block before the first bit goes on air (about 0.2 ms more latency). The time-order layout was
  chosen to keep streaming; the half layout is the alternative if a channel shows long bursts.
  A codeword of 8 consecutive samples conceals badly (8-sample runs become lines).
- Ten protected bits put the bare-bit noise at −89 dBFS at 10^-3 and still hold at 10^-2; eleven
  buy −95 dBFS for 70 % more dropouts at 10^-2. All 16 bits under one code is perfect to 3·10^-3
  and collapses at 10^-2.
- Detection parity costs about 2 % more dropouts and removes the wrong played top bits.

Through the full transmitter and receiver code on simulated air (random errors) the figures match
the model: segmental SNR R / P / O 75.4 / 61.0 / 75.9 dB at 10^-3, 70.9 / 56.6 / 71.4 at 3·10^-3,
54.3 / 49.0 / 55.8 at 10^-2 (1.04 lost blocks a second). A runtime simulation keyed by the link's
in-band beacon on a simulated 2 Mb/s air played every block bit-exact.

### 8. Against sub-band codecs at the same bit error rates

Segmental SNR R / P / O (dB) and blocks concealed per second (simulated; the codec rows use a model
in which a failed block and the next are concealed):

| BER | PCM link (this mode) | 804 kb/s sub-band codec | 768 kb/s sub-band codec | 372 kb/s sub-band codec |
|---|---|---|---|---|
| 10^-5 | 81.9 / 67.5 / 82.4 (0) | 43.4 / 45.1 / 44.4 (0) | 43.4 / 45.1 / 44.4 (0) | 35.8 / 43.2 / 37.6 (0) |
| 10^-3 | 75.4 / 61.0 / 75.9 (0) | 38.7 / 43.2 / 40.5 (1.3) | 42.2 / 44.6 / 43.9 (0.31) | 34.8 / 42.5 / 36.7 (0.62) |
| 3·10^-3 | 70.9 / 56.6 / 71.4 (0) | 25.8 / 27.4 / 26.5 (32) | 33.2 / 34.2 / 34.3 (16) | 28.6 / 33.4 / 29.9 (16) |
| 10^-2 | 54.3 / 49.0 / 55.8 (1.04) | 4.1 / 3.0 / 3.7 (622) | 3.5 / 2.4 / 3.1 (726) | 6.4 / 5.0 / 5.9 (369) |

The PCM mode spends a whole ~2 Mb/s carrier on one stereo mix, where the sub-band codecs fit two
(804, 768 kb/s) or four (372 kb/s). The codecs cap near 45 dB (their filter tree); PCM's cap is
16-bit quantisation. P's 67.5 dB at 10^-5 is the 16-bit quantisation of its quiet passages.

### 9. Two receivers

Both copies of a block are corrected and checked whole, every time, in the common receiver code.
One whole copy plays, ranked by: both codewords and the tag pass; then fewer failed codewords;
then the smaller sum, over the codewords, of the Hamming distances from that copy's corrected
codeword to both received copies; then the first receiver's copy. The chosen copy plays with its
own bare bits and its own fill. Nothing is moved between copies.

### 10. The fast BCH decoder

The receiver's worst case is a block with t errors in each codeword. A plain decoder (remainder,
syndromes, Berlekamp-Massey, a Chien search over all positions with a multiply per term, flip,
a second remainder pass, undo on failure) spent about 60 % of that case in the Chien search's
inner loop. The decoder below makes the same decisions and the same corrected words.

**Remainder.** The received word is divided by the generator g(x) a byte at a time through a
256-entry table, the register kept shifted up to the top of a 64-bit integer when the parity is
at most 64 bits (48 here), so a byte step is a fixed shift of two 32-bit words.

**Syndromes from the remainder.** With R = c·x^r mod g and g(α^j) = 0,
S~j~ = c(α^j^) = R(α^j^)·α^(−j·r)^. For each odd j < 2t, R(α^j^) is evaluated by Horner over the
remainder's bytes with a per-j table of byte values: S = S·α^(8j)^ + table~j~[byte]; the
exponents 8j and j·r are stepped from one odd j to the next instead of being divided. Even
syndromes are squares: S~2i~ = S~i~².

**Berlekamp-Massey** gives the locator Λ of degree l (unchanged algorithm); l = 0, l > t or a zero
leading coefficient refuses the word.

**Root search with division.** w holds the part of the locator still to search, with its variable
scaled to the next position j: w~i~ is the coefficient of y^i of Λ'(α^(−j)^·y), w~0~ = 1.

```
w = Λ;  d = l;  j = 0;  found = []
loop:
    if d == 1: found += [j + log(w1)]; done
    if d == 2:                                     # closed form
        if w1 == 0: refuse                          # double root
        c = w2 / w1^2;  u = HALF_TRACE[c]          # u^2 + u = c, or none
        if none or u == 0: refuse
        z1 = u * w1;  z2 = z1 + w1
        found += [j + log(z1), j + log(z2)]; done
    if n - j < d: refuse
    scan: while j < n and 1 + w1 + ... + wd != 0:
              for i in 1..d: wi = STEP[i][wi]        # wi * alpha^(-i): one byte-table read
              j += 1
    if j == n: refuse
    found += [j]
    divide out the root (1 + y): q_(d-1) = w_d; q_(i-1) = w_i + q_i (no multiplies); w = q; d -= 1
    if d == 0: done
    for i in 1..d: wi = wi * alpha^(-i)            # move to position j + 1
    j += 1
any position >= n: refuse
```

In GF(2^8) the terms are bytes and `STEP[i][x] = x·α^(−i)` is a table of t × 256 bytes (3 KB for
t ≤ 12); the half-trace table gives a solution of u² + u = c for each c, or none. A root found is
divided out, so the search runs on a locator one degree lower from there and stops two roots
early; a repeated root is found once and leaves too few, which refuses the word.

**Check before flipping.** The found positions x~k~ are accepted only if Σ~k~ α^(j·x~k~)^ = S~j~ for
every odd j < 2t, which is exactly "the corrected word is a codeword"; only then are the bits
flipped. This replaces the flip, the second remainder pass and the undo.

**Equivalence (measured on the host).** The old decoders are kept as references and compared on
result and on every bit: every remainder (so every input) of the small codes, with and without
tables; every one-, two- and three-error pattern of both 228/227-bit codewords; millions of random
words with 3 to 60 errors and garbage; long codes with m 7 to 10 and t 1 to 12. The emulated
Cortex-M7 and Cortex-M33 builds give the same digest of every result and buffer as the old build.

### 11. Processor budgets (emulated, not run on a board)

One codeword (228 bits), Cortex-M7 model cycles, mean (max):

| Errors | Plain decoder | Fast decoder |
|---|---:|---:|
| 0 | 1 857 | 696 |
| 1 | 6 989 | 3 102 |
| 3 | 27 310 (33 590) | 4 946 (6 733) |
| 6 (t) | 46 137 (53 046) | 8 084 (10 203) |
| 7, 9, 20 (refused) | ~50 900 | ~9 200 |

At 6 errors the fast decoder spends about 2.2k cycles in the root search, 1.9k in
Berlekamp-Massey, 0.6k on syndromes, 0.6k on the remainder and 0.5k on the position check.

A whole block, per 333 µs (receiver: remove keystream, check, decode samples, fill; transmitter:
detection and BCH parity, tag, keystream). Cortex-M7 model cycles mean (max), and the share of a
block at 600 / 798 MHz:

| Path | Plain | Fast | Share at 600 / 798 MHz (fast) |
|---|---:|---:|---|
| receiver, clean | 26 763 | 24 471 | 12.2 / 9.2 % |
| receiver, 3 + 3 errors | 79 436 | 37 579 (40 462) | 18.8 / 14.1 % |
| receiver, 6 + 6 (worst correctable) | 116 033 (127 091) | 44 292 (47 214) | 22.1 / 16.7 % |
| receiver, one codeword lost (partial play and fill) | 115 013 | 37 582 (39 342) | 18.8 / 14.1 % |
| receiver, both lost | 109 890 | 30 171 | 15.1 / 11.3 % |
| receiver, random 10^-2 | 63 521 (105 775) | 34 903 (42 751) | 17.5 / 13.1 % |
| transmitter, block coding | 27 915 | 26 029 | 13.0 / 9.8 % |
| transmitter, PCM "encode" (4 groups) | 971 | 971 | 0.5 / 0.4 % |
| fill of one codeword's 8 samples per channel | 2 505 | 2 505 | 1.3 / 0.9 % |

The model is calibrated against measured encoder cycles to about ±15 % (read the receiver figures
as −15 % / +25 %: taken branches and cache misses are not modelled). On a Cortex-M33 at 150-200
MHz (instructions × 1.2-1.8 cycles) the clean receive alone is 40-80 % of a block, so this mode
is arranged for a receiver of the 600 MHz Cortex-M7 class. Tables: about 10 KB for the
codewords' remainder and syndrome tables, 3 KB for the step table, 1.5 KB for GF(2^8) logs and
exponents.

### 12. Latency

No codec delay. In the link's latency model the mode equals the link's zero-codec-delay mode at
1.06 ms end to end: the transmitter streams groups as they are captured, and the receiver waits for the
block's end, because the top bits are right only after both codewords are corrected
(calculated). Against a mode that plays groups before its block check, the PCM mode plays its
first group up to three groups (250 µs) later, plus the check (estimated).

## Variants and alternative embodiments

The following are disclosed as further embodiments, whether or not they were built. Each keeps the
structure above: an error-correcting BCH code with detection parity inside the codewords over the
top bits, bare unchecked low bits interleaved with them, symmetric codewords, one tag over all,
and a same-block straight-line fill decided only by codeword failures.

- **Samples and rates.** 16, 20 or 24-bit PCM; 44.1, 48, 88.2 or 96 kHz; mono (one channel per
  codeword share) or 2 to 8 channels; 4 to 64 samples per channel per block; block periods of
  100 µs to 2 ms; carriers of 1.5 to 10 Mb/s; two such mixes per carrier at twice the rate.
- **Protected bits.** 6 to 12 top bits per sample (6, 8, 9, 10, 11 measured); the same number for
  every sample of the block.
- **Codewords.** 2 to 8 symmetric codewords over every W-th sample (2, 3, 4, 7 measured); each
  codeword's samples in one half (or one W-th) of the block, for burst channels, at the cost of
  holding the block before sending; binary BCH over GF(2^7) to GF(2^10) with t from 2 to 12,
  shortened to fit; the descriptor and tag in every codeword or in one.
- **Detection parity.** 0 to 16 bits per codeword, interleaved parity checks with any moduli, or
  any other linear check computed over the codeword's data and placed inside it.
- **Tag.** 4 to 32 bits of any keyed MAC (Poly1305, a block-cipher MAC, a keyed hash), always over
  the descriptor and every protected bit of every codeword.
- **Spare bits.** If the block grows by one parity width, a larger t on one or every codeword.
- **Fill.** The straight line or edge hold as described, with integer or fixed-point
  interpolation and any rounding; the same mask replayed by a pipelined decoder.
- **Diversity.** One to four receivers, one whole copy chosen by the symmetric rank above.
- **Decoder.** The root-dividing search in any field with log-domain terms where no byte table
  fits; closed forms for degree 3 and 4 as well; tables in tightly coupled memory or flash; the
  search in hardware (one term update per clock per term) in an FPGA receiver; the position check
  in place of a second remainder pass in any binary BCH decoder.
- **Processors.** Cortex-M7 at 400 to 1000 MHz, Cortex-M55/M85, RISC-V or DSP cores, an FPGA.

## Alternatives not used

None of the following is part of the method: sending a copy of the most significant bits and
comparing it with the received samples; one parity bit per sample with trial bit inversions;
putting the bare low bits in a codeword, a codeword raster or a region of their own, or checking
them; a codeword whose failure alone forces whole-block concealment while another's allows
partial play, or handling that depends on the kind of bits in error; a tag, hash or check value
per codeword or per subset; choosing the samples to fill from analysis of the decoded samples
(prediction error, outliers, distortion detection), from carrier-signal measures or from a CRC;
rewriting received bits before they are turned into samples; pitch, LPC prediction, overlap-add,
polynomial fits, filter-based candidate searches, voicing decisions or later blocks in the fill;
alternating samples between two frequencies or sending a redundant copy; a per-block CRC;
combining or splicing parts of two received copies.

## Keywords

uncompressed PCM radio link; unequal error protection; most significant bits; BCH code;
interleaved codewords; detection parity; keyed tag; partial play; sample interpolation;
concealment; wireless in-ear monitor; Chien search; Berlekamp-Massey; half-trace; GF(2^8);
low-latency audio
