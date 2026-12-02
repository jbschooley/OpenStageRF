---
title: "Control data carried one bit per audio block in a continuous gapless audio stream: an unencrypted spare bit read before the key is known, fixed bit schedules for an authenticated beacon and mix labels, whole-window reassembly, and no period ever taken from the audio"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Digital wireless audio links that send a continuous, back-to-back stream of fixed-length audio
blocks with millisecond latency, in particular in-ear monitor systems in which one transmitter
(the "rack") sends a block every 333 µs carrying one to four audio mixes and battery-powered
receivers ("packs") each play one mix. The method concerns how the control information a receiver
needs (which key, salt, link mode and layout the transmitter uses, mix names, and similar
announcements) shares such a stream without ever taking a block away from the audio.

## Background and problem

A receiver must learn, before it can decode anything, which key and salt the transmitter uses,
which stream construction (cipher and MAC), and which link mode and block layout. It should also
learn mix names and, in a system with frequency follow, announcements such as a new frequency. The
usual ways to carry this have costs in a low-latency continuous stream:

- **Control blocks in place of audio blocks.** Every period that carries control instead of audio
  is a hole in the audio. Measured on a continuous stream that gave one period a second to the
  beacon and one in ten seconds to labels: the audio blocks came 3 001.1 a second with a one-block
  hole each second; the pack's take age (block arrival to its take by the output) climbed by a
  block, 520 / 615 / 675 / 765 µs across the four quarters of each second, and both ends had to keep
  a block buffered to cover the hole. The audio rate also stopped being an exact multiple of the
  period rate, which forces a clock trim or a rate converter.
- **A separate control channel or modulation** costs radio resources, a second receiver path, or
  time-sharing that again interrupts the audio.
- **Control inside the encrypted, authenticated audio payload** cannot be read until the receiver
  already has the key, which is exactly what the control data has to tell it.

A link carrying audio at about 1 Mb/s has 330 bits per 333 µs block. The block's audio plan rarely
uses every payload bit; a spare bit costs nothing.

## Summary

Every block of the continuous stream carries audio. One fixed bit of every block, outside the
audio plan, is the **control bit**: in the embodiment the last bit of the 38-byte payload. It is
written after the payload is XORed with the stream keystream, so it is sent in the clear and a
receiver can read it before it knows any key. A control message's bits are carried MSB first in
consecutive periods on a fixed schedule derived from the absolute period number: the 14-byte (112
bit) beacon in periods 0-111 of every 300 (one beacon every 100 ms), and the 28-byte (224 bit)
labels message in the periods between beacon windows from period 1500 of every 30 000 (ten
seconds). The receiver reassembles a message only from a whole window received in order; a single
lost or skipped period drops that copy, and the next copy follows within 100 ms (beacon) or ten
seconds (labels). Each message carries its own keyed tag computed for the period of its first bit,
so the beacon authenticates itself independently of the audio's encryption and tag. No period is
ever given to control: the air rate is set so exactly 3 000 audio blocks arrive per second, the
audio has no holes, and neither end buffers a block to cover one. A pack holds its audio output
until a beacon has keyed it, and keyed in about 0.12 s with the 100 ms in-band beacon against
about 0.94 s with a one-second beacon.

## General form of the method

1. A transmitter sends a continuous stream of fixed-length blocks at a fixed period, every block
   carrying audio according to a fixed audio plan (the bit layout of the codec data, its
   protection and its tag) that leaves at least k bits of the block's payload unused (k ≥ 1).
2. The transmitter assigns those k bits of every block, at fixed positions, as control bits.
   They are outside the audio plan: not part of any audio codeword, not covered by the audio tag,
   and not XORed with the audio keystream (written after it), so a receiver can read them before it
   has any key.
3. Each control message is serialised to a bit string with its own authentication tag computed
   under the system key for the period of the message's first bit. Each message type has a fixed
   bit schedule: a function of the absolute period number that says, for each period, whether its
   control bit(s) carry a bit of that message and which one. Schedules of different messages never
   claim the same period.
4. In each period the transmitter writes the scheduled bit(s) of the scheduled message, or zero
   if none is scheduled.
5. The receiver reads the control bit(s) of every whole block it receives, and for each message
   type collects bits in schedule order; it accepts a message only when every bit of one window
   has arrived in order, and discards the window at the first missing or out-of-order period.
6. The receiver verifies the assembled message's tag for its window's first period: for the
   beacon by looking up the key fingerprint it names, deriving the stream key with the salt it
   names, and checking the tag; it then adopts the key, mode and layout the beacon names.
7. No period is ever given to control: the audio timeline has no holes, the air rate is chosen so
   that exactly one block per audio period arrives, and neither end buffers to cover a hole.

Each of the following is also disclosed on its own and in any combination:

- Carrying a control channel as one (or k) spare bits of every block of a continuous audio
  stream, outside the audio's encryption, error protection and tag.
- Writing the control bit after the keystream so control can be read before the key is known,
  with the control message's own keyed tag as its authentication.
- A fixed per-message bit schedule from the absolute period number, with a short beacon repeated
  often (every 100 ms) and longer, less urgent messages placed in the periods between beacon
  windows on a slower cycle.
- Tagging each control message for the period of its first bit, so a recorded message does not
  verify at another period.
- Whole-window reassembly with no partial reuse: a lost period drops that copy and the receiver
  waits for the next window.
- Holding the receiver's audio output until a beacon has keyed it.
- Choosing the air symbol rate so that the block rate equals the audio block rate exactly, with no
  control or header periods to subtract.

## Detailed description (one embodiment)

What follows is one embodiment; the numbers in it are examples of the general form above.

### 1. The continuous stream

The transmitter's radio runs a synchronous direct (bit-stream) mode with no packet headers, as in
a companion disclosure on the continuous stream. Every 333 µs it sends one block:

```
| sync word 0x2DD4 (16) | header (8) | payload (38 bytes = 304 bits) | guard (2) |   = 330 bits
```

The header byte carries the low four bits of the 32-bit period and a rotating nibble of its upper
bits, from which the receiver reconstructs the absolute period. With 4-GFSK (2 bits per symbol)
the symbol rate is 330 × 3000 / 2 = 495.000 ksym/s, so exactly 3 000 blocks arrive per second
and every one is an audio block. (On an earlier carrier that gave periods to control, the rate had
to be 497.171 ksym/s for 3 000 audio periods out of 3 013.16 air periods, and the receiver's
output clock was trimmed to the control schedule.)

### 2. The control bit

The audio plan (descriptor, codec state fields, the mixes' coded groups, per-mix parity, the
one-byte tag; a companion disclosure) fills the payload from bit 0. Payload bits used by the plan,
for each link mode and layout:

| Mode | 2 stereo | 4 mono | 1 stereo | 1 mono |
|---|---:|---:|---:|---:|
| `standard` | 302 | 300 | 159 | 87 |
| `low_latency` | 288 | 304 | 152 | 88 |
| `direct` | 288 | 300 | 152 | 87 |
| `range` | 280 | 296 | 148 | 86 |

The control bit is payload bit 303, the last bit of the 38-byte payload (MSB-first bit numbering).
Every plan except four mono mixes in `low_latency` (exactly 304 bits) leaves it free. Transmitter
rules:

- The payload is built and XORed with the period's keystream (plan length), then bit 303 is set or
  cleared. Nothing in the audio's keystream, codewords or tag covers it.
- Every block is sent as the whole 38-byte payload even when the plan is shorter (for example a
  36-byte plan), so the control bit is always at the same place on air.
- A plan whose bits reach bit 303 refuses in-band control at set-up (the transmitter reports a
  warning).

Receiver rule: the control bit is read from each whole received block (a block handed up while
still arriving is not used for control). It needs no key and no FEC decode.

### 3. The bit schedules

A schedule is `{len_bits, interval, phase, cycle, skip}`:

```
bit(period):
    o   = (period − phase) mod interval
    c   = o div cycle ; pos = o mod cycle
    if pos < skip: none
    i   = c · (cycle − skip) + pos − skip
    return i if i < len_bits else none
base(period) = period − ((period − phase) mod interval)       # the period the message is tagged for
```

| Message | len_bits | interval | phase | cycle | skip | Periods used |
|---|---:|---:|---:|---:|---:|---|
| beacon | 112 | 300 | 0 | 300 | 0 | 0-111 of every 300 (every 100 ms) |
| labels | 224 | 30 000 | 1 500 | 300 | 112 | from period 1500 of every 30 000: periods 1612-1799 (bits 0-187) and 1912-1947 (bits 188-223) |

The beacon's schedule is checked first; the labels' never meets a beacon window (the labels skip
the first 112 periods of each 300-period cycle, and their phase and interval are multiples of
300). Any period not claimed by either schedule carries a zero control bit.

```
transmitter, period p:
    if beacon.bit(p) = i:  if i = 0: serialise the beacon tagged for p
                           bit = bit i of the beacon (MSB first)
    elif labels.bit(p) = i: if i = 0: serialise the labels tagged for p
                           bit = bit i of the labels
    else: bit = 0
    write bit at payload bit 303, after the keystream
```

### 4. The messages

**Beacon** (format version 2, 14 bytes):

| Byte | Field |
|---|---|
| 0 | magic 0xC7 |
| 1 | format version (2) |
| 2-4 | 24-bit key fingerprint: first 3 bytes of SHA-256(cipher id || key) |
| 5-8 | salt (32 bits, the transmitter's) |
| 9 | stream construction (bits 7-6), layout id (bits 5-4), link-mode id (bits 3-0) |
| 10-13 | 4-byte tag over bytes 0-9 under the stream key (system key + salt), for the period of bit 0 |

The tag is the first four bytes of the same MAC the audio's one-byte tag comes from (Poly1305 under
a one-time ChaCha20 key, CBC-MAC under AES-128, or HMAC-SHA256, by the stream construction), with
the period and the message length in its header, so a recorded beacon does not verify at another
period. The beacon carries the full 4-bit mode id and is authoritative; each audio block's
descriptor carries only a 2-bit hint.

**Labels** (version 1, 28 bytes): magic 0xC8, version, four 6-character ASCII mix names (space
padded), 2-byte tag under the key the beacon established, for the period of bit 0.

### 5. Reassembly

One assembler per message type:

```
push(period, bit):
    i = schedule.bit(period); if none: return
    base = schedule.base(period)
    if i = 0: start a new window at base; next = 0; clear the buffer
    if i ≠ next or base ≠ window base: next = none; return         # gap or out of order: drop
    set bit i ; next = i + 1
    if next = len_bits: next = none; return (base, message)
```

A window is accepted only whole and in order. A lost period, a block that was not received, or any
other gap in a window loses that copy of the message; the receiver waits for the next window (100
ms for the beacon). There is no FEC on the control bits: a bit error makes the message fail its
tag, and the next copy follows.

### 6. Acquisition: the key before the audio

```
pack start-up:
    receiver on the open key (all-zero key, salt 0); audio output held
    for every whole block: read the control bit into the assemblers
    on an assembled beacon (base period b):
        if magic or version unknown: report "beacon of another version" (once) and ignore
        if (fingerprint, salt, construction) as in use: verify the tag with the key in use; done
        key = key store lookup(fingerprint); if none: report "unknown key"
        stream key = derive(key, salt, construction)
        if tag(stream key, b, bytes 0-9) ≠ bytes 10-13: ignore
        receiver.set_key(stream key)          # arms the receiver's one-block re-arm
        if mode or layout ≠ the receiver's plan: rebuild receiver and decoder for them
        start the audio output with the next block
    on assembled labels: verify under the key in use; show the names
```

The playout starts on the first block after a key is in use, so the blocks before it are not
counted as output misses. Measured on the bench (gapless carrier, `direct` mode): the pack keyed
after 371 blocks that could not yet be decoded (about 0.12 s), where with the beacon once per second
it had taken 2 827 (about 0.94 s), with no lost blocks or bad tags.

### 7. No audio hole

Because no period carries control instead of audio:

- the transmitter reads its audio input every period and the receiver plays every period; there is
  no control or header period to leave out of the audio timeline;
- neither end keeps a block buffered to cover a hole; the receiver's take age stays flat across
  the second;
- the audio sample clock is exactly 16 samples per period, with no control periods to correct
  for.

Measured on the bench (`direct` mode, before and after moving control in band): the take age by
quarter of the beacon second went from 520 / 615 / 675 / 765 µs to flat at about 522 µs; pack
arrival to DAC from about 0.80-0.87 ms to 0.72-0.77 ms (with the output clock trim still
converging); rack capture to air from 0.36-0.52 ms (two pacing states) to 352-362 µs. Six minutes
without a lost block, bad tag or DAC stall; the pack re-locked by itself after the transmitter
was unplugged and reconnected.

### 8. Interplay with the audio path

- **Encryption and tag.** The audio payload is encrypted and tagged exactly as without control;
  the control bit is outside both, so it neither changes the audio's tag input nor its keystream
  length. The beacon's own 32-bit tag gives it authentication independent of the audio's 8-bit tag.
- **Re-arm.** Adopting a key from a beacon arms the receiver's one-block re-arm, so the first audio
  block that passes under the new key is not played and the second is.
- **Play-before-verify streaming.** A receiver that decodes a block's groups while the block is
  still arriving (a companion disclosure) is unaffected: the control bit is the block's last bit,
  after every audio group, the parity and the tag; it is read when the whole block has arrived.
- **Two receive chains.** Both chains receive the same blocks, so each period's control bit is in
  both copies. The audio take decodes and checks both differing copies and plays one whole copy
  (a companion disclosure). The control reassembly takes one bit per period in schedule order:
  the first whole copy of a period to arrive supplies its bit, and any later copy of the same
  period is ignored, so the window goes on (no copy is checked first or preferred).
- **Plan changes.** A beacon naming another mode or layout makes the receiver rebuild for it; the
  control bit's position does not depend on the plan, so control continues across the change.
- **Retune announcements.** In a system with frequency follow (a companion disclosure), the beacon
  is arranged to carry a retune field `{new frequency, key fingerprint}` before its tag, under a
  new beacon version, and nothing else (no switch time or countdown). A 20-byte beacon is 160 bits;
  in the same 300-period cycle it takes periods 0-159 and the labels the remaining 140 periods of
  each cycle (`skip` = 160), and the labels then span two cycles.

### 9. A plan with no spare bit

Four mono mixes in `low_latency` use all 304 payload bits. That combination cannot carry control
in band: the transmitter refuses it at set-up. In other embodiments the block is lengthened by one
byte for such a plan, or a plan with a spare bit is chosen.

## Variants and alternative embodiments

- **Bits per block.** k = 1 (as described) to 8 control bits per block, giving 3-24 kb/s of control
  at 3 000 blocks per second; k chosen per plan from the spare bits it leaves (2-24 in the
  embodiment's dual-stereo plans); different messages on different control-bit positions in
  parallel.
- **Position.** The last payload bit (as described), the first payload bit or the bit right after
  the header, a bit in the guard field, a bit of the header byte, or bits interleaved through the
  payload at fixed positions; the position fixed for all plans so the receiver needs no plan to
  find it.
- **Encryption of the control bit.** In the clear (as described), so the beacon can be read before
  any key is known; or XORed with a keystream derived only from public data or from a per-system
  identifier, with the message's own tag still authenticating it.
- **Schedules.** Beacon intervals of 50 ms to 5 s (150 to 15 000 periods at 3 000 blocks per
  second); labels and other messages every 1 to 60 s; windows of consecutive periods (as described)
  or periods spread at a fixed stride; the beacon at a phase other than 0; several message types in
  a fixed rotation; a priority order in which a beacon window always wins over other messages and
  lower-priority messages take only periods outside beacon windows (as described).
- **Repetition and protection.** Each window independent (as described); several copies combined
  bit by bit across windows (majority over three copies, or keeping each bit's most recent value
  and checking the tag); a short error-correcting code (Hamming, BCH or repetition) over the
  control message.
- **Message contents.** Key fingerprint, salt, stream construction, link mode, layout (as
  described); mix labels; a retune field with only the new frequency and fingerprint; firmware
  version; pack configuration addressed by pack identifier; a carrier identifier; the number of
  mixes; time of day; each message with its own tag of 2 to 16 bytes, verified for the period of its
  first bit.
- **Reassembly with diversity.** With two or more receive chains, each period's control bit taken
  from the copy the audio take chose, or by majority across three or more chains, instead of from
  the first whole copy to arrive.
- **Carriers.** The continuous synchronous stream of the embodiment (single carrier, 4-GFSK,
  about 1 Mb/s); 2-FSK, GFSK, 4-FSK, π/4-DQPSK, O-QPSK or QAM single-carrier streams; packet-mode
  carriers in which each packet carries one or more audio blocks and each block keeps its control
  bit; multicarrier (OFDM) symbols in which each audio block, wherever it sits, keeps its
  control bit, always in the audio's own modulation.
- **Layouts and codecs.** One to sixteen mixes per block, mono or stereo, any codec with a fixed
  number of bits per block; block periods from about 100 µs to 10 ms; payloads of 8 to 1 024
  bytes.
- **Radios.** Sub-GHz transceivers in a direct or bit-stream mode, transceivers driven by a host
  with their own firmware, software-defined radios, FPGA modems; any band.
- **Directions.** The same method in the reverse direction (packs to rack) or in both.
- **Alternatives not used.** Sending control blocks or control periods in place of audio blocks
  (described in an earlier disclosure of the block format as an earlier arrangement); a separate
  control carrier, pilot channel or time slot; a control channel in a different modulation from
  the audio, or one whose modulation is chosen by a broadcast field; a countdown, switch time or
  remaining-beacon count in a retune announcement.

## Keywords

in-band control; one control bit per block; spare bit; continuous audio stream; gapless carrier;
direct mode; beacon; mix labels; key fingerprint; salt; bit schedule; whole-window reassembly;
control before key; unencrypted control bit; keyed beacon tag; period-indexed tag; no audio hole;
wireless in-ear monitor; low-latency audio link; frequency follow announcement
