---
title: "Play-before-verify streaming decode of protected audio blocks: group-major block layout, gated speculative group decoding with decoder-state snapshots and redo on check"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Digital wireless audio links with millisecond latency, such as in-ear monitor systems, in which
audio is carried in short fixed blocks each protected by a block error-correcting code and/or a
keyed authentication tag. More specifically: a receiver method that decodes and plays the audio
groups of a block while the block is still arriving, before the block-level check, and repairs
its decoder state afterwards if the check changes anything.

## Background and problem

A block that is protected as a whole (a BCH or other block code over the block, a keyed tag over
the block, or both) can only be checked when its last bit has arrived. A receiver that decodes only
checked blocks adds, for every sample, the time from that sample's bits landing until the block's
end, plus the check's computing time. In the embodiment a block lasts 333 µs on air and holds four
codec groups of 4 samples each, so the first group waits about a quarter of a millisecond for the
rest of the block. On the transmitter side the same holds for collecting a block's samples before
encoding.

Speculative use of unchecked data raises two problems: (1) security and robustness (a forged,
foreign or corrupted block must not reach the listener as more than a brief event), and (2) decoder
state (an adaptive decoder such as ADPCM carries state from group to group; if a group decoded from
uncorrected bits differs from the corrected group, the state diverges and every later group is
wrong).

## Summary

- The block is laid out **group-major**: the descriptor, then every mix's group 0, then every mix's
  group 1, and so on; the error-correction parity and the keyed tag come last. A group is therefore
  complete as soon as its own bits have landed.
- As a block arrives, the receiver hands the bits up after each read; groups of its mix that are
  whole are decrypted (the block's keystream is known from its period), checked by their own
  per-group parity in detect-only modes, decoded and written to the output, **before** the block's
  code and tag are checked.
- Speculation is permitted only when the **previous block passed** its check under the **current
  key**, and not while the receiver is re-arming after any failure. A lost block (nothing received)
  does not stop it.
- Before the first group of a streamed block, the decoder's state is saved into one of
  `STATE_SLOTS` (= 4) slots indexed by the block's period. When the whole block is checked, the
  calls the checked block would make on the decoder are compared with those already made (side
  info and each group's bits). Equal: the remaining groups are decoded and nothing else happens.
  Different: the state is restored from the slot and the whole block is decoded again for state
  (a **redo**); later blocks already streamed from the old state are decoded again too.
- Several blocks may be streamed ahead of their checks (up to `STATE_SLOTS - 1`), the checks may
  run on another core, the next period's keystream is made in advance, and with two radios only the
  preferred radio's partial blocks are streamed.

## General form of the method

1. Lay out each protected block so that the bits of each audio group (a few samples of one mix)
   are contiguous and in playback order, with the block-level error-correction parity and the
   authentication tag after all groups.
2. While a block is arriving, determine after each read which of the receiver's groups are
   complete.
3. If a gate permits it (the previous block passed its check under the current key, and the
   receiver is not recovering from a failure), unmask the complete groups (the keystream depends
   only on the block's number), optionally check each group's own parity, decode them and send
   them to the output before the block-level check.
4. Before decoding a streamed block's first group, save the decoder's adaptive state in a slot
   indexed by the block number.
5. When the block is complete, run the block-level check (correction, tag).
6. Compare the decoder inputs implied by the checked block with those already used. If they are
   the same, decode the remaining groups. If they differ, restore the saved state and decode the
   block again so the decoder's state matches the checked block, and decode again any later blocks
   already streamed from the old state.
7. If the check fails, restore the saved state, treat the block as lost and close the gate until
   the receiver's normal re-arm rule is met again.

**Each of the following is also disclosed on its own and in any combination:**

- A group-major block layout with check data last, so each group is usable as soon as its own bits
  arrive.
- Decoding and playing groups of an error-protected or authenticated block before the block is
  checked.
- Gating that speculation on the previous block having passed under the current key, with a lost
  block not closing the gate, so a forged or foreign block can play at most for its own duration.
- Snapshotting only the decoder's adaptive state (not the codec object) before a speculative
  block, in a ring of slots indexed by block number.
- Recording the decoder calls a block makes (side info, each group or a concealment) and comparing
  the recorded calls of the speculative and the checked block to decide between finishing and
  redoing.
- Redoing for state only (already-played samples stay played) and cascading the redo to later
  speculative blocks.
- Streaming several blocks ahead of their checks, each with its own state slot, with the checks on
  another core or deferred.
- Computing the next block's keystream while the current block lands.
- With several receiving radios, streaming only one preferred radio's partial blocks.
- Writing streamed groups into the output buffer of the block already being played, each before
  the output DMA reaches its frames, timed from the DMA's start.
- Encoding and transmitting per group on the transmitter with the same layout.

## Detailed description (one embodiment)

### Block layout (group-major, tag last)

A block carries every mix on the carrier. Two stereo mixes per carrier, 333 µs blocks, 16 samples
per channel per block, groups of 4 samples:

```
desc(8) | g0: mix0 mix1 | g1: mix0 mix1 | g2: mix0 mix1 | g3: mix0 mix1 | resync fields | parity mix0 | parity mix1 | tag(8)
```

- `desc` = link mode id (2 bits) | layout id (2) | codec side info of mix 0 (2) | of mix 1 (2).
- Within a group, a mix's bits are: its protected bits (the bits the code and the tag cover, e.g.
  the low-band codes of each channel), then the rest, then, in detect-only modes, two parity bits
  for that group.
- Everything except the tag byte is XORed with a keystream indexed by the block's period (SHA-256
  in counter mode, AES-128 CTR or ChaCha20); the tag is a one-byte keyed MAC under a separate derived
  key.

Payload bit offsets in the embodiment, from the code's block plans (mix 0 / mix 1 of a two-stereo
carrier; "end" is the payload bit count at which that group is whole, as the receiver computes it):

| Link mode | Bits per group | Protection | Mix 0 group ends | Mix 1 group ends | Payload |
|---|---:|---|---|---|---:|
| `low_latency` (detect only) | 32 + 2 parity | 2 parity bits per group; tag over desc + parity | 42, 110, 178, 246 | 76, 144, 212, 280 | 288 bits |
| `standard` | 31 | BCH t=2 over GF(2^7), 14 parity bits per mix, over desc + tag + 14 protected bits per group | 39, 101, 163, 225 | 70, 132, 194, 256 | 302 bits |
| `direct` | 32 | one-error BCH over every bit, 8 parity bits per mix | 40, 104, 168, 232 | 72, 136, 200, 264 | 288 bits |
| `range` | 27 | BCH t=3 over GF(2^8), 24 parity bits per mix | 35, 89, 143, 197 | 62, 116, 170, 224 | 248 bits |

The PHY adds a 16-bit sync word and an 8-bit period header before the payload (see the companion
disclosure on the continuous stream). In `standard`, each mix also has a 5-bit step-size resync
field after the groups.

Before the group-major layout, the protected bits of all four groups came first and the rest
after, so no group was complete until most of the block had landed. The group-major change alone
did not change decoding (blocks still decoded whole); the transmitter's packing cost about 2 µs per
block more.

### Checks, tag and re-arm (the baseline the gate builds on)

- In the BCH modes the tag byte sits inside every mix's codeword: the receiver corrects first and
  verifies second.
- In detect-only modes the tag covers the descriptor and every mix's parity bits; a data hit costs
  only its group (the group's parity fails and it is concealed).
- After any failure (uncorrectable, bad tag, a block naming another plan that does not
  authenticate), the receiver **re-arms**: the next passing block is still concealed and only the
  one after it plays. Reaching the decoder from an unknown state therefore takes two passes in a
  row (1 in 65 536 for an 8-bit tag).

### The gate: when a block may be streamed

```
can_speculate():  last_ok.is_some() && !armed
  last_ok  = period of the last block that passed its check and was decoded under the current key
  armed    = set by any failed check, by a key change, by a change of mix; cleared by a pass
  set_key(): clears last_ok, sets armed, drops cached keystreams
```

So a block streams only right after a block that passed under the current key, and never while
re-arming. A block that is simply missing (lost) does not close the gate: the receiver has one
output timeline and a block that is not streamed arrives late, so every block must stream when it
can. At start-up, partial blocks are not handed up at all until the receiver can speculate, so
whole blocks can complete the key acquisition.

Consequence: a forged or foreign block can play at most for its own duration (≤ 333 µs) before its
check fails, and only if the block before it was genuine; after that failure the re-arm (two
passes) applies as before.

### Speculation step

The PHY hands up a block still arriving as `(period, prefix bytes, bit count)` after each port read
that added bits to it (in the embodiment the reader is woken every 4 words, ~130 µs; partial blocks
are handed up only at group boundaries, after an early version that handed one up after every read
cost ~2.7 kcycles each).

```
speculate(period, prefix, bits, from, job) -> Option<end>:
    if !can_speculate(): return None
    buf = prefix XOR keystream(period)            # cached per period, see below
    if buf.desc's mode/layout != our plan: return None
    end = from
    while end < 4 and group_end_bits[end] <= bits: end += 1
    job = new DecodeJob(listen mode)
    if from == 0 and mix < 2: job.side_info = side info of our mix from desc
    for g in from..end:
        v = protected bits of g ++ rest bits of g
        if detect-only mode and parity(v) != the group's 2 parity bits:
            job.groups[g] = None                   # conceal this group
        else:
            job.groups[g] = Some(v)
    job.first = from; job.end = end
    job.snapshot = (from == 0)                     # save decoder state before group 0
    job.slot = period % STATE_SLOTS
    return end
```

The caller submits the job to the decoder (on the decoder core in the embodiment) and pushes the
decoded groups to the output side as soon as they are decoded, without holding up the processing of
newer arrivals. `from` advances to `end`; the job's groups are also recorded in a per-period
**streaming record** `{period, spec (the calls made so far), from, valid}`.

### DecodeJob: recorded decoder calls

A `DecodeJob` records what a receiver would do to the decoder for one block instead of doing it:
the side info (applied only with group 0), each group's bits or a concealment, the listen mode
(stereo, left, right, sum), the group range `first..end`, `snapshot` and `restore` flags and the
state `slot`. The decoder owner replays it:

```
replay(job, decoder):
    if job.restore:  decoder.state = slots[job.slot]
    if job.snapshot: slots[job.slot] = decoder.state
    if job.first == 0 and job.side_info: decoder.apply_side_info(job.side_info)
    for g in job.first..job.end:
        job.groups[g] ? decoder.decode(bits) : decoder.conceal()
    apply listen mode
```

`same_as(other, end)` is true when the side info and groups `0..end` are identical (same bits, same
length, or both concealed).

The saved state is the decoder's state alone, not a copy of the codec object: about 500-700 CPU
cycles on the receiver against about 90 µs for copying the whole codec. For the full-band codec it
is both band coders and the de-emphasis; for the sub-band codec, per channel the synthesis filter
tree's history, the band coders and the de-emphasis, plus the stereo mode and the pending resync
bands. The synthesis filters keep their history rings mirrored, so only one half of each ring is
saved (copying both made the snapshot ~4.3 kcycles); 21 µs per block was measured for the sub-band
snapshot in `standard` on the receiver's decoder core.

### The take: check, compare, finish or redo

When the whole block is in, the receiver takes it as before (BCH correction, tag), producing a
`DecodeJob` for the checked block. Then:

```
after_take(period c, checked job):
    job.slot = c % STATE_SLOTS
    st = streaming record for c
    if st is None:                      # not streamed: decode whole
        submit(job)
    elif !st.valid:                     # streamed from a state a redo has since replaced
        job.snapshot = true; submit whole job   # "cascade"
    elif job.same_as(st.spec, st.from): # nothing changed
        job.first = st.from; submit(job)        # only the remaining groups
    else:                               # the check changed a group, the side info or a concealment
        job.restore = true; submit whole job    # "redo": state back to block start, decode again
        for each streaming record x with 1 <= x.period - c < STATE_SLOTS: x.valid = false
```

- Already played samples stay as played; the redo is for the decoder's state, so the next block
  starts in step. At most one block is played slightly wrong.
- On an uncorrectable block or a bad tag the receiver restores the state copy and treats the block
  as lost (concealed); the gate closes and the re-arm applies.
- With `standard`'s per-block step-size resync field, which arrives after the groups it refers to,
  the receiver is arranged to apply a pending resync after a loss by restoring the state and
  decoding again with the field.

A host test runs 400 blocks through a transmitter and two receivers, one decoding whole blocks and
one streaming the prefix at 72, 136, 200, 264 and 304 bits, with one bit flipped in an early
protected group of every seventh block. Every block ends bit-exact (same output samples and same
decoder state) in both the full-band (`direct`) and sub-band (`standard`) modes; more than 390
blocks streamed, at least 50 redone with flips and none without.

### Pipelining: more than one unchecked block

A block's check (BCH + tag, about 100 µs on the receiver's main core in the embodiment) would hold
back the first groups of the next block. So the next block may stream before the previous one's
take, under this rule:

```
block b may stream if
    b.period == decode_next                          # the block taken next, or
    or ( 0 < b.period - decode_next < STATE_SLOTS
         and b is not a control / dropped period
         and every block from decode_next to b.period - 1 is wholly streamed (from == 4) and valid )
```

When a whole block arrives, its remaining groups are streamed immediately (unchecked) so the block
after it can stream before its take. Up to `STATE_SLOTS - 1` = 3 blocks are thus streamed but
unchecked while a fourth is being checked; each has its own state slot. A redo of one invalidates
every later streamed block within the window (they decoded from the old state) and those are decoded
whole again from the state the redo leaves, keeping that state as their own snapshot (a
"cascade").

### Keystream cache and prefetch

Each block is unmasked by every speculation and again by its take. The receiver keeps one block's
worth of keystream per period in `STATE_SLOTS` cache entries (by `period % STATE_SLOTS`). As a
block lands, the receiver computes the **next** period's keystream (`prefetch_keystream(period +
1)`), so the next block's first group is never unmasked behind a keystream generation (about
10 µs with ChaCha20, the bench configuration, on the receiver). Measured: keystream generations on demand fell from 3000 per second
to 0. A key change clears the cache.

### The check on another core, or deferred

The take is split into `take_begin` (pop the block, unmask), `check_block` (correction and tag, the
costly middle) and `take_finish`. The checks of wholly streamed blocks are submitted to the decoder
core with the receiver's check context (key, plan, mix, a generation number so a new context
travels with its first check), and finished in period order (up to 4 begun and unfinished). A block
that must be decoded whole (not streamed, or invalidated) is taken locally after the begun ones, so
it does not wait behind its own remote check. Measured in the embodiment: 41 µs per check on the
decoder core; decoder core load about 47 % in `direct`, about 60 % in `standard` (decode 141 µs +
check 39 µs + sub-band snapshot 21 µs per block).

### Two radios

With two receiving radios (diversity), only the **preferred** radio's partial blocks are streamed;
the other radio's partials of a period are dropped, and of one radio's partials only the period's
first-arriving radio streams. A partial from the non-preferred radio could be the damaged copy and
would stream bad groups and force a redo when the better copy is taken; streaming both radios'
partials cost about 500 blocks per minute in the host simulation. Whole blocks from both radios are
still offered to the take, which combines them by its own (separate) method. A period that the
preferred radio lost still streams from the other. The preferred radio moves to the other one on
evidence against it (its copy failed, or two takes in a row without its copy).

### Output side

The output (DAC) side takes a period's slot with group 0 written and writes groups 1-3 into the
same buffer as they are decoded, each before the DMA reaches its frames (groups land about every
73 µs on air; the DAC plays one every 83 µs). A group that is not there in time is concealed in
place. The time at which a streamed group may still be written is measured from the start of the
DMA, not from the take (writing after the DMA had read the frames produced audible ticks:
2354 to 9 glitches in 300 s once fixed). A lost-block marker for a period must not overtake streamed
groups of the same period still queued (it once made the output write never-copied, zero groups).

### Transmitter side

The same layout lets the transmitter encode and send per group: it is arranged to take 4 frames
from the audio input, encode one group, XOR that group's keystream slice and write the bits to the
radio port at once; parity (a systematic LFSR encoder, which can be fed group by group) and tag
follow the last group. The transmitter does not depend on the receiver's play-before-verify; the
two halves combine.

### Measured latency effects (bench, as stated in the sources)

| Measurement | Result |
|---|---|
| How early our mix's group 0 is whole before the block's last bit | 187-258 µs (group 3: 53-75 µs), with the reader woken every ~130 µs |
| Block's last bit on air to first output sample, 200 MHz receiver, before checks moved off the main core | default 705-786 µs, streaming 726-795 µs: no gain (the output timing loop held the worst slack over 10 s, set by rare late partials) |
| Same at 250 MHz (headroom experiment, not the product clock) | default 560-607 µs, streaming 255-348 µs (0-7 output misses per 20 s at the tighter setting) |
| Checks of streamed blocks on the decoder core, `direct`, back-to-back A/B | streaming ~100-150 µs earlier than default |
| Transmitter streaming per group, 3 alternating rounds × 15 | 0.02-0.60 ms (mean ~0.33 ms) earlier, round trip |
| Encryption on the latency path | ~2.3 µs transmitter keystream, ~10 µs receiver keystream; tag off the path |

The plan's estimate for the whole method was 0.4-0.9 ms per sample (unverified as a total).

## Variants and alternative embodiments

- **Gate.** In other embodiments speculation requires the last N blocks (N = 1-8) to have passed,
  or a pass within the last T ms, or a minimum fraction of recent passes; it is closed for M blocks
  (M = 1-16) after any failure; a lost block may close it or not; the gate may also be closed while
  the received signal strength is below a threshold or during a key or plan change.
- **Granularity.** Groups of 1-32 samples; 2-16 groups per block; blocks of 0.1-4 ms; streaming at
  any sub-block boundary (bit, byte, word, group, half-block).
- **Layout.** Group-major with the code parity and tag at the end; or with parity interleaved per
  group (per-group CRC or parity, 1-16 bits); one or more mixes, mono or stereo; tag of 8-64 bits
  (HMAC, CMAC, Poly1305, GMAC, truncated); keystream from AES-CTR, ChaCha20 or any stream cipher;
  codes BCH, Reed-Solomon, LDPC, convolutional with tail, or none.
- **State handling.** `STATE_SLOTS` of 2-16; the snapshot of the full codec, of the decoder's
  state alone, or of only the state that adapts (step sizes, predictors); compare the recorded
  calls, or compare the corrected and uncorrected bits directly, or compare a hash; redo by
  re-decoding from the snapshot, or by applying a correction delta for linear decoders.
- **Pipelining depth.** 0 to `STATE_SLOTS - 1` unchecked blocks; checks on the same core, a second
  core, a coprocessor, DMA-driven CRC/crypto hardware, or deferred to idle time.
- **Codecs.** Sub-band ADPCM, full-band ADPCM, NLMS-predictive codecs, low-delay transform codecs
  with small frames, PCM.
- **Hand-up and timing.** Partial blocks handed up after every port read, every 1-64 words, at
  group boundaries only, or on a timer; reader wake-up every 10-500 µs; keystream prefetched 1-4
  blocks ahead or generated on demand; check times of 10-500 µs on any processor.
- **Failure handling.** On a failed check the saved state is restored and the block concealed, or
  the speculatively decoded output of the failed block is also faded or muted where it has not yet
  played.
- **Diversity.** With two or more radios, stream only the preferred radio's partials, or the first
  to arrive, or the one with the best sync quality; switching the preferred radio on failure or
  absence of its copies.
- **Output side.** The output buffer filled per group, per sample or per block; concealment of a
  late group in place, or a short cross-fade.
- **Transmitter side.** Encode and transmit per group, per sample pair or per block; parity
  computed incrementally.
- **Applications.** In-ear monitors, wireless microphones (reverse direction), instrument links,
  intercom, hearing assistance, low-latency game audio, and any streaming of authenticated or
  error-protected blocks where play-out latency matters more than full verification of the first
  few hundred microseconds.

## Keywords

play before verify; speculative decoding; streaming decode; group-major layout; partial block;
decoder state snapshot; redo; replay; ADPCM; sub-band codec; BCH; keyed tag; MAC; keystream
prefetch; re-arm; pipelining; multi-core receiver; diversity receiver; preferred branch;
low-latency wireless audio; in-ear monitor
