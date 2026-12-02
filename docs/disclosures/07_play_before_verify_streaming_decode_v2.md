---
title: "Play-before-verify streaming decode of protected audio blocks: group-major block layout with codec state fields ahead of the groups, gated speculative group decoding with decoder-state snapshots and redo on check (second version)"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

**Revision note.** This is the second version of a disclosure whose first version was published
on 2026-10-11 under the title "Play-before-verify streaming decode of protected audio blocks:
group-major block layout, gated speculative group decoding with decoder-state snapshots and redo
on check". Both versions are disclosed; the first remains prior art for what it describes.
Changes in this version: (1) each mix's codec resync field (one band's quantised step size) moves
from after the groups to right after the block descriptor, before group 0, and is inside that
mix's BCH codeword and under the keyed tag; (2) a streamed block's recorded decoder calls include
the resync field, taken with group 0, and the field takes part in the comparison that decides
between finishing and redoing; (3) the decoder applies the field in every block, so the earlier
arrangement in which a pending resync after a loss was applied by restoring and re-decoding is
gone; (4) in detect-only modes, speculation stops before the first group that fails its parity;
(5) when a streamed block's check fails after some of its groups have played, the decoder state is
restored to the block's start (the sub-band decoder does not move its state for a concealed group)
and the block's remaining groups get the same output loss handling as a whole lost block. Everything
else is unchanged.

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

Speculative use of unchecked data raises three problems: (1) security and robustness (a forged,
foreign or corrupted block must not reach the listener as more than a brief event), (2) decoder
state (an adaptive decoder such as ADPCM carries state from group to group; if a group decoded from
uncorrected bits differs from the corrected group, the state diverges and every later group is
wrong), and (3) per-block codec fields that the decoder must apply before the block's first group
(stereo side information, a step-size field): if they arrive after the groups, a streaming
receiver decodes every group before it has them.

## Summary

- The block is laid out **group-major**: the descriptor, then every mix's codec resync field, then
  every mix's group 0, then every mix's group 1, and so on; the error-correction parity and the
  keyed tag come last. A group is therefore complete as soon as its own bits have landed, and the
  per-block codec fields (side info in the descriptor, the resync field) arrive before group 0.
- As a block arrives, the receiver hands the bits up after each read; groups of its mix that are
  whole are decrypted (the block's keystream is known from its period), checked by their own
  per-group parity in detect-only modes, decoded and written to the output, **before** the block's
  code and tag are checked. The side info and the resync field go to the decoder with group 0. In
  detect-only modes streaming stops before the first group whose parity fails.
- Speculation is permitted only when the **previous block passed** its check under the **current
  key**, and not while the receiver is re-arming after any failure. A lost block (nothing received)
  does not stop it.
- Before the first group of a streamed block, the decoder's state is saved into one of
  `STATE_SLOTS` (= 4) slots indexed by the block's period. When the whole block is checked, the
  calls the checked block would make on the decoder are compared with those already made (side
  info, resync field and each group's bits). Equal: the remaining groups are decoded and nothing
  else happens. Different: the state is restored from the slot and the whole block is decoded again
  for state (a **redo**); later blocks already streamed from the old state are decoded again too.
- A streamed block whose check fails is a redo with every group concealed: the decoder's state
  goes back to the block's start (a concealed group moves no state), and the groups that have not
  yet been played get the receiver's output loss handling exactly as a whole lost block would.
- Several blocks may be streamed ahead of their checks (up to `STATE_SLOTS - 1`), the checks may
  run on another core, the next period's keystream is made in advance, and with two radios only the
  preferred radio's partial blocks are streamed.

## General form of the method

1. Lay out each protected block so that any per-block codec fields come first, the bits of each
   audio group (a few samples of one mix) are contiguous and in playback order, and the
   block-level error-correction parity and the authentication tag come after all groups.
2. While a block is arriving, determine after each read which of the receiver's groups are
   complete.
3. If a gate permits it (the previous block passed its check under the current key, and the
   receiver is not recovering from a failure), unmask the complete groups (the keystream depends
   only on the block's number), optionally check each group's own parity and stop before the first
   group that fails it, apply the per-block codec fields with the first group, decode the groups
   and send them to the output before the block-level check.
4. Before decoding a streamed block's first group, save the decoder's adaptive state in a slot
   indexed by the block number.
5. When the block is complete, run the block-level check (correction, tag).
6. Compare the decoder inputs implied by the checked block (per-block fields and groups) with
   those already used. If they are the same, decode the remaining groups. If they differ, restore
   the saved state and decode the block again so the decoder's state matches the checked block,
   and decode again any later blocks already streamed from the old state.
7. If the check fails, restore the saved state, treat the block as lost, give its not-yet-played
   groups the same output treatment as a lost block, and close the gate until the receiver's
   normal re-arm rule is met again.

**Each of the following is also disclosed on its own and in any combination:**

- A group-major block layout with per-block codec fields first and check data last, so each group
  is usable as soon as its own bits arrive, with the fields it depends on.
- Decoding and playing groups of an error-protected or authenticated block before the block is
  checked.
- Gating that speculation on the previous block having passed under the current key, with a lost
  block not closing the gate, so a forged or foreign block can play at most for its own duration.
- Stopping speculation at the first group whose own parity fails.
- Snapshotting only the decoder's adaptive state (not the codec object) before a speculative
  block, in a ring of slots indexed by block number.
- Recording the decoder calls a block makes (side info, resync field, each group or a concealment)
  and comparing the recorded calls of the speculative and the checked block to decide between
  finishing and redoing.
- Redoing for state only (already-played samples stay played) and cascading the redo to later
  speculative blocks.
- Giving the not-yet-played groups of a streamed block that fails its check the same output loss
  handling as a whole lost block, continuing from the last sample that was played.
- Streaming several blocks ahead of their checks, each with its own state slot, with the checks on
  another core or deferred.
- Computing the next block's keystream while the current block lands.
- With several receiving radios, streaming only one preferred radio's partial blocks.
- Writing streamed groups into the output buffer of the block already being played, each before
  the output DMA reaches its frames, timed from the DMA's start.
- Encoding and transmitting per group on the transmitter with the same layout.

## Detailed description (one embodiment)

### Block layout (group-major, fields first, tag last)

A block carries every mix on the carrier. Two stereo mixes per carrier, 333 µs blocks, 16 samples
per channel per block, groups of 4 samples:

```
desc(8) | resync fields | g0: mix0 mix1 | g1: mix0 mix1 | g2: mix0 mix1 | g3: mix0 mix1 | parity mix0 | parity mix1 | tag(8)
```

- `desc` = link mode id (2 bits) | layout id (2) | codec side info of mix 0 (2) | of mix 1 (2).
- `resync fields`: in `standard`, 5 bits per stereo mix (mix 0, then mix 1): one of the codec's
  eight sub-band step sizes, band `period mod 8`, quantised in half-log2 steps. Each field is part
  of its mix's BCH codeword data and of the tag's input. The other modes carry none.
- Within a group, a mix's bits are: its protected bits (the bits the code and the tag cover, e.g.
  the low-band codes of each channel), then the rest, then, in detect-only modes, two parity bits
  for that group.
- The whole payload, tag included, is XORed with a keystream indexed by the block's period
  (ChaCha20, AES-128 CTR or SHA-256 in counter mode); the tag is a one-byte keyed MAC under a
  separate derived key.

Payload bit offsets in the embodiment, from the code's block plans (mix 0 / mix 1 of a two-stereo
carrier; "end" is the payload bit count at which that group is whole, as the receiver computes it):

| Link mode | Bits per group | Protection | Mix 0 group ends | Mix 1 group ends | Payload |
|---|---:|---|---|---|---:|
| `low_latency` (detect only) | 32 + 2 parity | 2 parity bits per group; tag over desc + parity | 42, 110, 178, 246 | 76, 144, 212, 280 | 288 bits |
| `standard` | 31 | BCH t=2 over GF(2^7), 14 parity bits per mix, over desc + tag + 14 protected bits per group + the mix's 5-bit resync field | 49, 111, 173, 235 | 80, 142, 204, 266 | 302 bits |
| `direct` | 32 | one-error BCH over every bit, 8 parity bits per mix | 40, 104, 168, 232 | 72, 136, 200, 264 | 288 bits |
| `range` | 27 | BCH t=3 over GF(2^8), 24 parity bits per mix | 35, 89, 143, 197 | 62, 116, 170, 224 | 248 bits |

The PHY adds a 16-bit sync word and an 8-bit period header before the payload (see the companion
disclosure on the continuous stream). In `standard` the two resync fields occupy payload bits
8-17, so each mix's group 0 ends 10 bits later than it would without them.

Before the group-major layout, the protected bits of all four groups came first and the rest
after, so no group was complete until most of the block had landed. The group-major change alone
did not change decoding (blocks still decoded whole); the transmitter's packing cost about 2 µs per
block more.

Why the fields come first: with the resync fields after the groups (the earlier layout), a
receiver decoding a block group by group decoded every group before the field arrived, so a
streamed block never applied it, and its decoder drifted from one decoding whole blocks. With the
fields after the descriptor they arrive before group 0 and are applied with it, streamed or not.

### Checks, tag and re-arm (the baseline the gate builds on)

- In the BCH modes the tag byte sits inside every mix's codeword: the receiver corrects first and
  verifies second. The resync field is corrected with the codeword it belongs to.
- In detect-only modes the tag covers the descriptor and every mix's parity bits; a data hit fails
  only its own group's parity.
- After any failure (uncorrectable, bad tag, a block naming another plan that does not
  authenticate), the receiver **re-arms**: the next passing block is still not played and only the
  one after it plays. Reaching the decoder from an unknown state therefore takes two passes in a
  row (1 in 65 536 for an 8-bit tag).
- For a group that is not decoded the sub-band decoder outputs silence and changes no state; the
  receiver's output stage decides what is heard (a companion disclosure on receiver loss handling;
  by default a fixed 2 ms slide to silence and a fixed 2 ms ramp back in).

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
    if from == 0 and end > 0 and our mix has a resync field:
        job.resync = (period, our field from buf)      # before group 0, so in whenever a group is
    for g in from..end:
        v = protected bits of g ++ rest bits of g
        if detect-only mode and parity(v) != the group's 2 parity bits:
            end = g; break                         # not handed out; the take marks the block lost
        job.groups[g] = Some(v)
    if from == 0 and end == 0: job.resync = None
    job.first = from; job.end = end
    job.snapshot = (from == 0)                     # save decoder state before group 0
    job.slot = period % STATE_SLOTS
    return end
```

A later call for the same block with `from` at the failing group returns the same `end`, so no
group after a failed one is streamed; the block's take decodes it whole and the output stage treats
it as lost from the failing group on.

The caller submits the job to the decoder (on the decoder core in the embodiment) and pushes the
decoded groups to the output side as soon as they are decoded, without holding up the processing of
newer arrivals. `from` advances to `end`; the job's calls are also recorded in a per-period
**streaming record** `{period, spec (the calls made so far: side info, resync field, groups),
from, valid}`.

### DecodeJob: recorded decoder calls

A `DecodeJob` records what a receiver would do to the decoder for one block instead of doing it:
the side info and the resync field `(period, field)` (both applied only with group 0, side info
first), each group's bits or a concealment, the listen mode (stereo, left, right, sum), the group
range `first..end`, `snapshot` and `restore` flags and the state `slot`. The decoder owner replays
it:

```
replay(job, decoder):
    if job.restore:  decoder.state = slots[job.slot]
    if job.snapshot: slots[job.slot] = decoder.state
    if job.first == 0:
        if job.side_info: decoder.apply_side_info(job.side_info)
        if job.resync:    decoder.apply_resync(period, field)     # every block that carries one
    for g in job.first..job.end:
        job.groups[g] ? decoder.decode(bits) : decoder.conceal()
    apply listen mode
```

`same_as(other, end)` is true when the side info, the resync field and groups `0..end` are
identical (same bits, same length, or both concealed).

A take recorded as a job and replayed must give what the take straight into the decoder gives;
before the job recorded the field, a receiver decoding through jobs never applied it and parted
from a direct take at the first block after a loss (a host test now checks replay against a direct
take through lost blocks).

The saved state is the decoder's state alone, not a copy of the codec object: about 500-700 CPU
cycles on the receiver against about 90 µs for copying the whole codec. For the full-band codec it
is both band coders and the de-emphasis; for the sub-band codec, per channel the synthesis filter
tree's history, the band coders and the de-emphasis (and the band-0 emphasis memory where that
variant is used), plus the stereo mode. There is no pending-resync state to save: the field is
applied in every block. The synthesis filters keep their history rings mirrored, so only one half
of each ring is saved (copying both made the snapshot ~4.3 kcycles); 21 µs per block was measured
for the sub-band snapshot in `standard` on the receiver's decoder core.

### The take: check, compare, finish or redo

When the whole block is in, the receiver takes it as before (BCH correction, tag), producing a
`DecodeJob` for the checked block. Then:

```
after_take(period c, checked job, lost):
    job.slot = c % STATE_SLOTS
    st = streaming record for c
    if st is None:                      # not streamed: decode whole
        submit(job)
    elif !st.valid:                     # streamed from a state a redo has since replaced
        job.snapshot = true; submit whole job   # "cascade"
    elif job.same_as(st.spec, st.from): # nothing changed
        job.first = st.from; submit(job)        # only the remaining groups
    else:                               # the check changed a group, the side info, the
                                        # resync field or a concealment
        job.restore = true; submit whole job    # "redo": state back to block start, decode again
        for each streaming record x with 1 <= x.period - c < STATE_SLOTS: x.valid = false
    tell the output side whether period c is lost
```

- Already played samples stay as played; the redo is for the decoder's state, so the next block
  starts in step. At most one block is played slightly wrong.
- On an uncorrectable block, a bad tag or a re-arm block, the checked job has no side info, no
  resync field and every group concealed, so it differs from the streamed record and is a redo:
  the state is restored to the block's start and the concealed groups move nothing, leaving the
  decoder exactly where it was before the block. The block counts as lost; the gate closes and the
  re-arm applies.
- A block decoded with a group that failed its parity (detect-only modes) also counts as lost for
  the output.
- **Output for a block that turns out lost after some groups played.** The output side keeps the
  groups already written as played and gives the remaining groups the output loss handling a whole
  lost block would get, continuing from the last played sample (for the default slide to silence:
  the slide starts from the last sample of the last played group). The block as played enters the
  output history.

Host tests: (1) 400 blocks through a transmitter and two receivers, one decoding whole blocks and
one streaming the prefix at 72, 136, 200, 264 and 304 bits, with one bit flipped in an early
protected group of every seventh block and one block lost in every 80 (the blocks after it carry
resync fields that must be applied before their first group, streamed or not). Every block ends
bit-exact (same output samples and same decoder state) in both the full-band (`direct`) and
sub-band (`standard`) modes; more than 390 blocks streamed, at least 50 redone with flips and none
without. The lost-block case fails with the field left out of the speculation. (2) In
`low_latency`, a bit flipped in group 2: speculation hands out groups 0-1 and stops, a further call
from group 2 hands out nothing, and the take reports the block decoded with one group concealed.
(3) A block lost after its first two groups went out: the remaining groups equal the fill a whole
lost block gets, also when the loss lands in the recovery from an earlier one.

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
10 µs with ChaCha20, the bench configuration, on the receiver). Measured: keystream generations on
demand fell from 3000 per second to 0. A key change clears the cache.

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
still offered to the take, which decodes and checks both differing copies and plays one whole copy
(a separate method). A period that the preferred radio lost still streams from the other. The
preferred radio moves to the other one on evidence against it (the pair decision picked the other
copy or no copy passed, or two takes in a row without its copy).

### Output side

The output (DAC) side takes a period's slot with group 0 written and writes groups 1-3 into the
same buffer as they are decoded, each before the DMA reaches its frames (groups land about every
73 µs on air; the DAC plays one every 83 µs). A group that is not there in time is played as the
output side filled it and counted late. The time at which a streamed group may still be written is
measured from the start of the DMA, not from the take (writing after the DMA had read the frames
produced audible ticks: 2354 to 9 glitches in 300 s once fixed). A lost-block marker for a period
must not overtake streamed groups of the same period still queued (it once made the output write
never-copied, zero groups). When a period turns out lost after some of its groups were written,
the remaining groups are replaced as described under "The take".

### Transmitter side

The same layout lets the transmitter encode and send per group: it is arranged to compute each
mix's resync field and read its side info, write the descriptor and the fields, then take 4 frames
from the audio input, encode one group, XOR that group's keystream slice and write the bits to the
radio port at once; parity (a systematic LFSR encoder, which can be fed group by group) and tag
follow the last group. The transmitter does not depend on the receiver's play-before-verify; the
two halves combine.

### Measured latency effects (bench, as stated in the sources)

These were measured with the earlier layout (resync field after the groups); moving the 10 bits of
fields ahead of group 0 delays `standard`'s groups by 10 bits on air (about 10 µs at the ~1 Mb/s
carrier) and does not change the other modes.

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
  (M = 1-16) after any failure; a lost block may close it or not; the gate may also be closed
  while the received signal strength is below a threshold or during a key or plan change.
- **Granularity.** Groups of 1-32 samples; 2-16 groups per block; blocks of 0.1-4 ms; streaming at
  any sub-block boundary (bit, byte, word, group, half-block).
- **Layout.** Group-major with the code parity and tag at the end; per-block codec fields (side
  info, step-size fields, other state fields of 1-16 bits per mix) in the descriptor or right after
  it, inside the mix's codeword or a codeword of their own, under the tag; or with parity
  interleaved per group (1-16 parity bits per group); one or more mixes, mono or stereo; tag of
  8-64 bits (HMAC, CMAC, Poly1305, GMAC, truncated); keystream from AES-CTR, ChaCha20 or any stream
  cipher; codes BCH, Reed-Solomon, LDPC, convolutional with tail, or none.
- **State handling.** `STATE_SLOTS` of 2-16; the snapshot of the full codec, of the decoder's
  state alone, or of only the state that adapts (step sizes, predictors); compare the recorded
  calls, or compare the corrected and uncorrected bits directly, or compare a hash; redo by
  re-decoding from the snapshot, or by applying a correction delta for linear decoders.
- **Pipelining depth.** 0 to `STATE_SLOTS - 1` unchecked blocks; checks on the same core, a second
  core, a coprocessor, DMA-driven crypto hardware, or deferred to idle time.
- **Codecs.** Sub-band ADPCM, full-band ADPCM, NLMS-predictive codecs, low-delay transform codecs
  with small frames, PCM.
- **Hand-up and timing.** Partial blocks handed up after every port read, every 1-64 words, at
  group boundaries only, or on a timer; reader wake-up every 10-500 µs; keystream prefetched 1-4
  blocks ahead or generated on demand; check times of 10-500 µs on any processor.
- **Failure handling.** On a failed check the saved state is restored and the block's remaining
  groups get the output loss handling of a lost block (as described: by default a fixed slide from
  the last played sample to silence, or in variants a fixed-length pitch repetition); streaming
  stops at a group failing its own parity, or skips it and continues with later groups.
- **Diversity.** With two or more radios, stream only the preferred radio's partials, or the first
  to arrive; switching the preferred radio on failure or absence of its copies.
- **Output side.** The output buffer filled per group, per sample or per block.
- **Transmitter side.** Encode and transmit per group, per sample pair or per block; parity
  computed incrementally.
- **Applications.** In-ear monitors, wireless microphones (reverse direction), instrument links,
  intercom, hearing assistance, low-latency game audio, and any streaming of authenticated or
  error-protected blocks where play-out latency matters more than full verification of the first
  few hundred microseconds.

## Keywords

play before verify; speculative decoding; streaming decode; group-major layout; partial block;
codec fields before the groups; step-size resync field; decoder state snapshot; redo; replay;
ADPCM; sub-band codec; BCH; keyed tag; MAC; keystream prefetch; re-arm; pipelining; multi-core
receiver; diversity receiver; preferred branch; low-latency wireless audio; in-ear monitor
