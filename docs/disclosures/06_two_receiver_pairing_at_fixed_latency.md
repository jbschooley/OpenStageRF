---
title: "Two-receiver bodypack that decodes and tag-checks both copies of every differing block and plays one whole copy, at a fixed playback time"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Digital wireless audio receivers with two or more complete receive chains (space diversity), in
particular battery-powered in-ear-monitor bodypacks receiving a continuous, block-structured,
encrypted and authenticated audio stream with forward error correction, where end-to-end latency
of about 2 ms must not change with the radio conditions.

## Background and problem

A bodypack worn by a moving performer sees deep, fast fades. Two receivers on two antennas a few
centimetres apart fade mostly independently, so a second receiver can supply a block the first
one lost or damaged. Three practical problems arise in a low-latency digital link:

1. Deciding which copy of a block to play. Each copy can be corrected by the FEC, can be
   miscorrected, or can fail. A copy's keyed tag passes or fails only after correction.
2. Cost. The tag check and the FEC decode are the most expensive per-block operations on a small
   processor, and the pack has 333 µs per block for everything.
3. Timing. If playback waits for the later of two copies only when the earlier is bad, the
   output timing moves with the fading. If it follows whichever copy arrives first, the timeline
   jumps as the radios trade places.

## Summary

- Two radios on one frequency, each a complete receiver delivering whole blocks (and partial
  blocks as they arrive) tagged with its branch number.
- When both copies of a period are present and differ, both are FEC-decoded and both are
  tag-checked, every time, independently of each other's result. One whole copy plays, chosen
  by fixed rules: a copy that decodes beats one that does not; then a copy whose tag passes beats
  one whose tag fails; then the lower score, d(c,A)+d(c,B) in the BCH modes or the number of
  failed parity groups in the detect-only modes; ties go to the preferred branch. No bit is ever
  moved from one copy into the other.
- The data-independent part of the period's tag (the one-time MAC key, or the encrypted header
  block) is computed once and reused for both copies.
- Shortcuts that give the same decision at lower cost: identical copies are one copy; a copy
  whose codewords equal the other's takes the other's correction; corrected copies that agree on
  every tagged bit share the tag verdict; scores are counted only where the corrected copies
  differ.
- Playback holds a fixed time from a block's arrival to its take by the output, equal to the
  single-radio setpoint plus a fixed 0.1 ms margin, so diversity never moves the timing.
- Only the preferred radio's partial blocks are streamed into the decoder ahead of the whole
  block. The preferred radio changes only on evidence: when the pair decision picks the other
  copy or no copy passes, or after two takes in a row without the preferred copy.

## General form of the method

A receiver has two or more complete receive chains tuned to the same carrier, each delivering
whole blocks of a block-structured stream protected by an error-correcting or error-detecting code
and by a keyed authentication tag over the corrected bits. Each block has a period number. The
method is:

1. Each receive chain hands up its copy of each block, labelled with the period number and the
   chain it came from.
2. The receiver keeps the first copy of each period in a playout buffer and a later copy of the
   same period in a second-copy store.
3. When the output takes a period and two whole copies are held that differ, the receiver
   error-corrects both copies and checks the keyed tag of both copies, every time, each
   independently of the other's result.
4. It plays exactly one whole copy, chosen by fixed rules in order: a copy that decodes beats one
   that does not; a copy whose tag verifies beats one whose tag fails; between copies that tie on
   both, the copy with the lower disagreement score wins (for example the sum of the Hamming
   distances from its corrected codeword to every received copy, or the number of failed detection
   parity groups); remaining ties go to the preferred chain. No bit is moved from one copy into the
   other.
5. The part of the keyed tag computation that depends only on the period and the length (for
   example a one-time MAC key or an encrypted header block) is computed once per period and reused
   for every copy.
6. Shortcuts that give the same decision at lower cost are applied: identical copies are treated
   as one; a copy whose codeword bits equal the other's takes the other's correction result;
   corrected copies that agree on every tagged bit share one tag verdict; scores are counted only
   where the corrected copies differ.
7. The output takes each period at a fixed time after the block's arrival on air, equal to the
   single-chain setpoint plus a fixed margin that covers the skew between the chains, so the
   playback time does not depend on which copy plays or on radio conditions. A copy arriving after
   its period's take is not used.
8. One chain is preferred. Only its partial blocks are decoded ahead of the whole block, and its
   copy is normally offered first. The preference moves to the other chain when the pair decision
   chooses the second copy or no copy passes, or after a set number of takes in a row without the
   preferred chain's copy.

Each of the following is also disclosed on its own and in any combination:

- Decoding and tag-checking both of two differing copies of a block unconditionally, and playing
  one whole copy chosen by a fixed ordering (decodes, then tag verdict, then score, then preferred
  chain).
- Ranking copies whose codes decoded and whose tag verdicts agree by the sum of distances from each
  copy's corrected codeword to every received copy, so that a miscorrection that departs from the
  other received copy loses.
- Ranking copies protected by a detect-only code by the number of groups whose detection parity
  fails.
- Computing the data-independent part of a keyed tag once per period and reusing it for every
  received copy of that period.
- Skipping the second decode when the two copies' codeword bits are identical, and the second tag
  computation when the corrected tagged bits are identical.
- Accumulating the copy scores only over codewords or groups in which the corrected copies differ.
- Holding a fixed arrival-to-playback time for a diversity receiver, equal to the single-chain
  setpoint plus a fixed margin, so that diversity never moves the output timing.
- Streaming partial blocks into the decoder from one preferred chain only and dropping the other
  chain's partial blocks.
- Holding back the non-preferred chain's whole copy while the preferred chain's copy of the same
  period is still arriving, so the preferred copy is normally examined first.
- Moving the preference on decision evidence (the second copy chosen, or no copy passes) or after a
  count of consecutive missing preferred copies, rather than on every single miss.

## Detailed description of one embodiment

### Block format

Air time is divided into blocks of 333 µs (16 samples per channel at 48 kHz, four codec groups of
four samples). A block carries every mix on the carrier. The PHY adds a sync word and a sequence
byte (24 bits) outside the payload; the sequence becomes the block's period number.

```
desc(8) | g0: mix0 mix1 ... | g1: mix0 mix1 ... | g2 ... | g3 ... | resync fields | mix0 parity | mix1 parity | ... | tag(8)
```

| Field | Bits | Content |
|---|---|---|
| desc | 8 | link-mode id (2), layout id (2), codec side info of mix 0 (2) and mix 1 (2) |
| groups | per mode | group-major: every mix's group 0, then every mix's group 1, ...; within a group the protected (low-band) bits first |
| parity | per mode | BCH parity per mix (BCH modes) or 2 detection parity bits per group per mix (detect-only modes) |
| tag | 8 | one-byte keyed tag |

Every bit except the tag is XORed with a keystream indexed by the period (ChaCha20 by default;
AES-128 CTR or SHA-256 counter mode as alternatives). Error protection depends on the link mode:

| Mode | FEC | BCH (m, t) stereo / mono |
|---|---|---|
| standard | rate-4/5 BCH over the low band | (7, 2) / (7, 1) |
| range | rate-4/5 BCH over every codec bit | (8, 3) / (7, 2) |
| direct | one-error BCH over every codec bit | (8, 1) / (7, 1) |
| low_latency | detect only: 2 parity bits per group | none |

In the BCH modes each mix's codeword covers the descriptor, the tag byte and that mix's protected
bits, and the tag is computed over the descriptor and every mix's protected bits. The receiver
therefore corrects first and verifies second, so a bit error the FEC fixes, in data or in the
tag, does not fail the tag. In the detect-only modes the tag covers the descriptor and every
mix's parity bits; a damaged group fails its own parity and is concealed alone.

### Receivers and branches

The pack has two radios, A and B, tuned to the same frequency and fed by separate antennas. Each
radio is a complete receiver: demodulator, sync detection and block framing. Each hands up
blocks tagged `{period, branch, bytes, partial_bits}`. A partial block (`partial_bits > 0`)
carries the first bits of a block still arriving; a whole block carries all of it. There is no
antenna switch, no RF combining and no maximal-ratio combining.

The receiver keeps a jitter buffer of 64 blocks indexed by `period mod 64`, and a second-copy
store of 8 slots indexed by `period mod 8`. The first copy offered for a period goes into the
buffer. A copy offered for a period already in the buffer, or for a period whose take has begun
(up to eight periods back), goes into the second-copy store if that slot does not already hold a
copy of the period.

### The take: both copies decoded and checked

When the output takes a period, the receiver pops the first copy (A) and runs its block check:
every mix's code is decoded, the corrected bits are scattered back, and the tag is computed over
the corrected bits. If a second copy (B) of the period is held, is whole, and differs from A in
any payload bit, the pair procedure below runs. It runs whatever A's check said. If B equals A
bit for bit, or B is truncated, A's check stands and nothing more is done.

```
check_pair(A, B, A_chk):
    if B truncated or A == B:                 return A_chk          # one copy's worth
    if A truncated:                           return check_block(B)
    cA := A_chk.correction  (or correct(A))
    cB := correct_beside(B, A, cA)            # shortcut 1
    tA := A_chk.tag_ok      (or tag(cA) if cA decoded)
    if cA decoded and cB decoded and tag_input(cA) == tag_input(cB):
        tB := tA                              # shortcut 2: same bits, same verdict
    else if cB decoded:
        tB := tag(cB, prefix)                 # prefix reused, see below
    else:
        tB := fail
    choose:
        cA decoded, cB not      -> A
        cB decoded, cA not      -> B
        neither decoded         -> A (concealed downstream)
        both decoded, tA != tB  -> the one that passed
        both decoded, tA == tB  -> lower score(.), tie -> A
    play the chosen copy whole (it is concealed if its tag failed)
```

A is the preferred branch's copy, because the preferred branch's copy is offered first (see
below), so ties go to the preferred branch.

### The score

The score is computed only when both copies decoded and their tag verdicts agree.

**BCH modes.** For each mix with a code, let `c` be the codeword a copy decoded to, and `A`, `B`
the received codeword bits of the two copies (descriptor, tag, protected bits and parity,
gathered in codeword order). The copy's score is the sum over mixes of `d(c, A) + d(c, B)`, where
`d` is the Hamming distance. A decoding that both received copies support scores low; a
miscorrection that strays from the other copy scores high. Mixes on which both copies decoded to
the same codeword add the same amount to both scores and are skipped.

**Detect-only modes.** The copy's score is the number of groups, over all mixes, whose two
detection parity bits do not match the group's data. Groups whose bits are the same in both
copies are skipped.

The lower score plays. Bits are never exchanged between copies, no copy is spliced from parts of
both, and the bits the copies disagree on are never changed.

### The tag prefix, computed once per period

The tag of a period is a keyed MAC over `(salt, period, 'T', length)` and the tagged bits. Part
of it depends only on the period and the length, not on the data:

| Construction | Data-independent part (the prefix) |
|---|---|
| ChaCha20-Poly1305 | the Poly1305 one-time key: the first 32 bytes of ChaCha20 block 0 under the system key, nonce `(salt, period, 0x54)` |
| AES-128 CBC-MAC | the header block `(salt, period, 'T', length)` encrypted under the MAC key |
| HMAC-SHA-256 | none (the tag is computed whole) |

The first check of a period makes the prefix and returns it with its result. Every further tag
of the same period and length (the other copy) reuses it, which removes one ChaCha20 block or one
AES block from each second tag. A tag from the prefix is bit-identical to a tag made whole; a
test checks this for all three constructions.

### Shortcuts that do not change the decision

1. **Identical copies.** Two copies with the same payload are one copy: one decode, one tag.
2. **Identical codewords.** If every mix's codeword bits (descriptor, tag, protected bits and
   parity) are the same in both copies, the decoder's output is the same too. B then takes A's
   correction (or A's failure) instead of running the decoder again. Copies that differ only in
   unprotected bits fall in this case.
3. **Identical tagged bits.** If both corrected copies agree on every bit the tag covers and on
   the tag byte, their verdicts are equal and the second is not computed.
4. **Scores only where copies differ.** The score is accumulated only over mixes (BCH) or
   groups (detect-only) where the corrected copies differ; elsewhere both scores grow equally
   and the ranking does not change. The score is not computed at all when the tag verdicts
   already decide.

A host test runs the shortcut implementation against a reference that decodes, tags and scores
both copies in full, on more than 2 000 differing pairs per link mode, and requires the same
decision every time.

### Preferred branch, offer order and partial streaming

One branch is preferred. Its role:

- **Offer order.** A whole block from the other branch is held back while the preferred branch's
  copy of the same period is on the way (the preferred branch has handed up a partial block of
  that period). It is offered after the preferred copy, or when any later whole block arrives.
  A period the preferred branch has not started is offered at once. The take therefore normally
  finds the preferred copy as A and the other as B.
- **Partial streaming.** To cut latency, groups of a block are decoded while the block is still
  arriving and checked when it is whole; a check that changes anything redoes the decode. Only
  the preferred branch's partial blocks, and only its whole blocks for early decoding, are
  streamed. The other branch's partials are dropped. In host simulation, streaming both
  branches' partials of each period cost about 500 blocks a minute.
- **Switching.** After each take the preferred branch moves on evidence:
  - at once, when the pair decision chose the second copy or no copy passed: the preferred
    branch becomes the branch other than the one whose copy came first;
  - after two takes in a row in which the first copy came from the other branch (the preferred
    copy was missing): the preferred branch becomes that other branch;
  - otherwise the miss count resets.

  Switching on one missing copy made the preference flip back and forth in simulation and lost
  the streamed partials at every switch, hence the count of two.

### Fixed playback time

The pack trims its own DAC clock so that the mean time from a block's last bit on air to the
output taking it ("air to take") stays at a configured setpoint (described in a separate
disclosure). A two-radio pack uses the single-radio setpoint plus a fixed margin:

| Pack | Air-to-take setpoint |
|---|---|
| one radio (bench pack, 200 MHz Cortex-M33 microcontroller) | 315 µs |
| two radios (600 MHz Cortex-M7 microcontroller pack, default) | 315 + 100 = 415 µs |

The 100 µs margin gives the later radio's copy time to arrive before the take, whichever radio
is later. The playback time does not depend on which copy plays, on whether a second copy
arrives, or on the radio conditions. A second copy that arrives after its period's take is not
used.

### Results

All results below are from the host simulation of the pack runtime, not from
hardware; the two-radio pack has not been measured on the bench.

- **Timing margin** (2026-10-07; this run predates the pairing rule and does not charge the
  second copy's processing): branch B 40 µs behind A, setpoint 400 µs. Every asserted two-radio
  case (both clean; A fading 300 periods once a second; A fading for 1 s twice; A handing up
  damaged copies every 7th period or 300 in a row once a second, B behind or level) played
  551-571 µs from air to play (1st-99th percentile) and concealed 59-77 blocks a minute, against
  one radio's 59 (those 59 are the end of the run, not losses). With no margin (two radios at
  300 µs) 78 blocks a minute were concealed clean and 119 in the fade run; at 350 µs, 60 and 76.
  The case in which only the preferred radio loses one period in seven (printed, not asserted)
  played at 823 µs and concealed 3 508, against one radio's 6 765.
- **Pairing cost** (2026-10-11, tag prefix reused, shortcuts on), with each paired take and each
  extra tag charged at costs estimated from cycle counts measured on the 200 MHz microcontroller: a
  300-period burst of damaged copies on one radio cost that microcontroller 101 output concealments against one radio's 59
  (225 when each tag was charged as a whole 63 µs check). For the 600 MHz microcontroller, with
  the 200 MHz part's costs scaled by clock alone (an estimate), it was 59 against 59, with the 99th
  percentile of air to play within one radio's plus the margin.
- Measured costs on the 200 MHz microcontroller for one 38-byte block: ChaCha20 keystream about
  2 300 cycles, Poly1305 tag about 3 900 cycles; a full block check about 12 000 cycles.

## Variants and alternative embodiments

- **Number of branches.** In other embodiments the pack has three or more receivers on the same
  frequency. All copies of a period that differ are each decoded and tag-checked; the same
  ordering (decodes, then tag, then the sum of distances to every received copy) picks one whole
  copy, ties going to the highest-ranked preferred branch.
- **Scores.** In other embodiments the BCH score is a weighted Hamming distance, the distance to
  each received copy weighted by that branch's RSSI or by its recent error count, or the number
  of corrected bits; the detect-only score counts failed parity bits rather than groups, or
  weights groups by band. Ties go to the branch with higher RSSI, to the branch whose copy
  arrived first, or to a fixed branch.
- **Codes.** In other embodiments the FEC is any BCH, Reed-Solomon, Hamming, Golay, LDPC or
  convolutional code with hard-decision decoding, over all or part of the block, or a CRC or
  parity used for detection only; field sizes m = 5-10, t = 1-8.
- **Tags.** In other embodiments the tag is 4-64 bits; the MAC is Poly1305, AES-CMAC,
  AES-CBC-MAC, GMAC, SipHash or truncated HMAC, with a per-period one-time key, or a per-period
  encrypted header, computed once and reused for every copy of the period.
- **Blocks.** In other embodiments blocks are 0.1-5 ms long, carry 1-16 mixes, use any codec
  (sub-band ADPCM, full-band ADPCM, PCM, MDCT codecs) and sample rates of 16-96 kHz.
- **Margin.** In other embodiments the diversity margin is 20-500 µs, a fixed number of audio
  frames, or a fraction of a block, chosen from the measured skew between the radios' block
  deliveries; the single-radio setpoint is 100-2 000 µs.
- **Buffers.** In other embodiments the playout buffer holds 4-256 blocks and the second-copy
  store 1-64 slots, indexed by period number modulo the store size; a second copy is accepted for
  a period whose take began up to 1-64 periods earlier, or only before the take.
- **Tag prefix reuse.** In other embodiments the reused data-independent part is a per-period
  subkey, a block-cipher output over a nonce, a hash state after absorbing the key and nonce, or a
  precomputed keystream block; it is cached for one period or for several periods at once.
- **Preference.** In other embodiments the preferred branch changes after 1-8 consecutive
  missing preferred copies, after the pair decision chose the other copy N times in M takes, or
  on RSSI; or partials of both branches are streamed when the processor has the headroom.
- **Radios.** In other embodiments the radios are Si4463, EFR32FG23, SX1262 or any narrowband or
  wideband receivers or FPGA demodulators, at any frequency band, modulation (2-GFSK, 4-GFSK,
  MSK, OQPSK, QAM) and symbol rate (50 ksym/s to 10 Msym/s), with the two receivers sharing a
  processor or each with its own.
- **Processors.** In other embodiments the pair check runs on the decoding core, on a second core
  or in an interrupt, on Cortex-M33, Cortex-M7, RISC-V or DSP processors.
- **Applications.** The method also applies to wireless microphones received by a two-antenna
  rack receiver, to wireless intercom, assistive listening and multi-room audio receivers.

Alternatives not used in this design: decoding with the bits the copies disagree on treated as
erasures or changed; splicing parts of the two copies; checking one copy and examining the other
only if the first fails; a per-block CRC; soft-decision or soft-output decisions on whether to
play or mute.

## Keywords

space diversity; receive diversity; dual receiver; bodypack; in-ear monitor; wireless audio;
packet selection; copy selection; BCH; Hamming distance; code combining distance; keyed tag;
message authentication code; Poly1305 one-time key; ChaCha20; AES CBC-MAC; tag reuse; FEC;
error detection; fixed latency; playout; jitter buffer; preferred branch; partial block
decoding; low latency
