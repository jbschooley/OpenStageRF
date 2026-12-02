---
title: "A 38-byte audio block with unequal BCH protection, a codec state field inside the error-correcting codeword, period-indexed keystream, a one-byte keyed tag checked after correction, re-arm gating, and in-band control bits (second version)"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

**Revision note.** This is the second version of a disclosure whose first version was published
on 2026-10-11 under the title "A 38-byte audio block with unequal BCH protection,
period-indexed keystream, a one-byte keyed tag checked after correction, re-arm gating, and
control blocks sent in place of audio". Both versions are disclosed; the first remains prior art
for what it describes. Changes in this version: (1) each mix's 5-bit codec resync field (one
band's quantised step size) moves from after the audio groups to right after the block
descriptor, before group 0; (2) the field becomes part of the data bits of that mix's BCH codeword
and of the keyed tag's input (in the default mode the stereo codeword's data grows from 72 to 77
bits, parity unchanged); (3) the decoder applies the field in every block that passes, and a
receiver that decodes a block group by group records the field with group 0 and stops streaming at
a group that fails its parity; (4) what plays for a rejected block is the receiver's output loss
handling, by default a fixed slide to silence; (5) control rides in band, one bit per block, as the
embodiment, and whole control blocks sent in place of audio blocks are listed only as an
alternative not used. Everything else is unchanged.

## Field

Digital wireless audio links with millisecond latency, in particular wireless in-ear monitors in
which one transmitter sends a fixed-length block every 333 µs carrying several audio mixes, and
battery-powered receivers each decode one mix. The method concerns the block's bit layout, its
error protection, its confidentiality and authentication, how a receiver decides whether to play
a block, and how control information shares the stream.

## Background and problem

A link that sends 3000 blocks per second on a carrier of about 1 Mb/s has roughly 330 bits per
block. A conventional 16-byte AEAD tag would take 128 of them (384 kb/s). A rate-1/2 code over
every bit would leave too little room for audio. Yet the receiver still needs to:

- correct the few bit errors that matter most at the edge of coverage, without paying FEC on bits
  whose errors are inaudible;
- reject blocks that are not from its own transmitter: interference that happens to match the
  sync word, a neighbouring system on the same frequency, or a forgery; such blocks must never be
  played as a burst of noise;
- keep a small piece of codec state that both ends apply in every block safe from bit errors,
  since a wrong value would move a decoder that was in step;
- follow the transmitter when it changes mode or layout, without being fooled by noise;
- learn the key, salt and mode of a transmitter within about a second of power-up.

All of this has to cost no added latency beyond one block, and run on a small microcontroller.

## Summary

Each block is a fixed bit layout derived from (link mode, layout). It holds an 8-bit descriptor,
then each mix's codec resync field (5 bits for a stereo mix in the default mode, none otherwise),
then every mix's codec bits for four 4-sample groups, then per-mix parity, then an 8-bit keyed
tag. Protection is unequal: in the default mode a shortened binary BCH code per mix covers only the
descriptor, the tag, the lowest-frequency sub-band codes of both channels and the mix's resync
field; the other bands go unprotected. The tag is computed over the descriptor, the protected bits
and the resync fields, then the BCH code is computed over the descriptor, the tag, the protected
bits and the field, then everything is XORed with a keystream indexed by the block's period number
and the transmitter's salt. The receiver removes the keystream, corrects every mix's codeword, and
only then checks the tag, so a hit the FEC repairs does not fail it. After any failed block the
receiver **re-arms**: the next block that passes is still not played and only the one after it
plays. A random block therefore reaches the decoder only by passing a 1-in-256 test twice in a row.
Modes without correction carry two parity bits per group per mix and tag the descriptor and those
parity bits. A block whose descriptor names another plan is re-checked under that plan's layout
and reported as a plan change only after two consecutive authenticated foreign blocks. Control
messages (a beacon every 100 ms, labels every ten seconds) ride in band, one bit at the end of
every audio block, so no audio block is ever replaced.

## General form of the method

1. A transmitter sends one fixed-length block per period. The block's bit layout is a fixed
   function of the configuration (codec, protection, which streams it carries) and holds a short
   descriptor of that configuration, then any per-stream codec state fields, then the coded audio
   of one or more streams with each stream's most important bits placed first in each group, then
   the fields computed over the whole block after the audio.
2. The source coder names which of its bits matter most (for example the codes of the lowest
   frequency band). Those bits, the descriptor, the tag and the stream's codec state field are
   covered by an error-correcting codeword per stream; the remaining bits are sent without
   correction. A more robust configuration covers every bit.
3. A short keyed tag, much shorter than a conventional authentication tag (for example one byte),
   is computed from a secret key, the period number and the transmitter's salt over the plaintext
   descriptor, protected bits and codec state fields.
4. The error-correcting parity is computed over the descriptor, the tag, the protected bits and
   the stream's codec state field, so the tag and the field are themselves corrected.
5. The whole payload, parity and tag included, is XORed with a keystream derived from the key,
   the salt and the period number; the frame's synchronisation pattern and period header stay in
   the clear.
6. The receiver removes the keystream, corrects every codeword, and only then checks the tag.
7. The receiver decodes a block only if it passed and the block before it also passed: any failure
   arms the receiver; the next passing block is not played and disarms it; the block after that
   plays. No error rate, threshold or timer enters the decision. What plays for a block that is not
   decoded is decided by the receiver's output loss handling.
8. A block whose descriptor names a different configuration is re-checked under the layout it
   names; after a fixed number of consecutive blocks that authenticate that way the receiver
   reports a configuration change and rebuilds.
9. Control messages (key fingerprint, salt, mode and layout announcements, labels) are carried one
   bit per block in a spare bit of every audio block, outside the keystream, in consecutive
   periods of a fixed schedule; each message carries its own tag.

Each of the following is also disclosed on its own and in any combination:

- Unequal protection in which only the bits a source coder names as most important, plus the
  descriptor, the tag and a per-stream codec state field, are inside a short error-correcting code.
- Placing a per-stream codec state field (one quantised piece of the decoder's adaptive state)
  right after the block descriptor and before the first audio group, inside that stream's
  error-correcting codeword and the block's keyed tag.
- One systematic code per stream, so each receiver corrects the codewords it needs and a
  receiver can still check a tag that spans all streams.
- A truncated keyed tag of 4 to 16 bits per block, made acceptable by requiring two consecutive
  passes before audio plays.
- Placing the tag inside the error-correcting codeword and checking it after correction, so a
  corrected bit error never fails authentication.
- The re-arm rule: after any failure, one passing block is not played before decoding resumes.
- A keystream indexed by a per-transmitter salt and a period number reconstructed from a short
  header, giving confidentiality at no bit cost and leaving bit errors in place for the decoder.
- Precomputing the next period's keystream while the current block is arriving.
- Re-checking a foreign-descriptor block's tag under the layout it names, and accepting a
  configuration change only after consecutive authenticated foreign blocks.
- A single in-band control bit per audio block, placed outside the keystream so it can be read
  before a key is known, carrying a beacon and labels on a fixed bit schedule.
- Parity bits per group for detection only, so a hit is caught at the group it lands in.

## Detailed description (one embodiment)

What follows is one embodiment; the numbers in it are examples of the general form above.

### 1. Framing around the block

The radio adapter frames every block as `sync word 0x2DD4 (16) | header (8) | payload (38 bytes) |
guard (2)`, 330 bits, 3000 per second. The header carries the period number (a 4-bit phase plus
one rotating nibble of the 8-block base), from which the receiver reconstructs the absolute
32-bit **period** `p`. Everything below is the 38-byte payload. The sync word and header are not
encrypted.

### 2. Block layout

Fields in transmission order (group-major):

| Field | Bits | In a BCH codeword | Covered by the tag | Keystream |
|---|---:|---|---|---|
| descriptor | 8 | yes, in every mix's codeword | yes | yes |
| resync field of each mix, mix 0 first | 0 or 5 per mix | yes, in that mix's codeword | yes | yes |
| group 0..3 of every mix: protected bits, then other bits | per codec | protected bits only | protected bits only (BCH modes) | yes |
| detection parity (detect-only modes), after each mix's group | 2 per group per mix | n/a | yes (detect-only modes) | yes |
| BCH parity per mix | m·t | is the parity | no | yes |
| tag | 8 | yes, in every mix's codeword | is the tag | yes |
| spare bits to 38 bytes | 0-24 | no | no | no |

Descriptor byte:

| Bits | 7-6 | 5-4 | 3-2 | 1-0 |
|---|---|---|---|---|
| Field | link-mode id (low 2 bits) | layout id | codec side info, mix 0 | codec side info, mix 1 |

Mode ids: 0 `standard`, 1 `low_latency`, 2 `direct`, 3 `range`. Layout ids: 0 two stereo, 1 four
mono, 2 one stereo, 3 one mono. The side info is the stereo domain of an adaptive-stereo codec
(0 mid/side, 1 left/right, 2 right/left) as the block starts; mono codecs and the full-band codec
send 0. The descriptor's mode field is a 2-bit hint; the beacon carries the full mode id (4 bits)
and is authoritative.

**Resync field.** In the default `standard` mode each stereo mix's codec emits, once per block and
before the block's groups are encoded, a 5-bit field holding one of its eight sub-band step sizes
(band `p mod 8`) quantised in half-log2 steps above the step floor; the encoder sets its own step
for that band to the dequantised value it sends, and the decoder sets the same value in every block
that passes, before decoding the block's first group (the codec is the subject of a companion
disclosure). The other modes' codecs, and the mono codecs, emit no field (0 bits). The fields sit
right after the descriptor so that a receiver decoding a block group by group as it arrives has
the field with group 0.

Within a group, the codec emits channel A's four band codes then channel B's, MSB first. The
link splits them into the **protected** run (channel A's lowest band, then channel B's lowest
band, concatenated) and the **rest** (the remaining bands in order), and places the protected
run first. For the default stereo codec (allocation A [8,5,2,2], B [6,4,2,2], 31 bits) the
protected ranges are bits (0, len 8) and (17, len 6): 14 protected bits and 17 others per group.

Two stereo mixes in `standard`: descriptor bits 0-7, mix 0's field bits 8-12, mix 1's field bits
13-17, then group 0 of mix 0 from bit 18 and of mix 1 from bit 49, each group 31 bits, so mix 0's
groups start at 18, 80, 142, 204 and mix 1's at 49, 111, 173, 235; the BCH parity of mix 0 at
266-279 and of mix 1 at 280-293; the tag at 294-301; 302 bits in all.

Sizes per mode and layout (payload bits, out of 304):

| Mode | 2 stereo | 4 mono | 1 stereo | 1 mono |
|---|---:|---:|---:|---:|
| `standard` | 302 | 300 | 159 | 87 |
| `low_latency` | 288 | 304 | 152 | 88 |
| `direct` | 288 | 300 | 152 | 87 |
| `range` | 280 | 296 | 148 | 86 |

Moving the field and putting it inside the codeword changed no block length.

### 3. Unequal error protection with shortened BCH codes

Each mix has its own systematic binary BCH codeword. Its data bits, in this order, are: the
descriptor (8), the tag (8), the mix's protected bits of groups 0, 1, 2 and 3, and the mix's resync
field. Its parity (m·t bits) follows. A shortened code keeps its parent's parity count, which is
why adding the field costs no parity, and why mono mixes, which must fit four to a block, take one
fewer correctable error.

| Mode | Mix | Protected per group | Field | Data bits k | Field GF | t | Parity | Codeword n | Parent code |
|---|---|---:|---:|---:|---|---:|---:|---:|---|
| `standard` | stereo | 14 (lowest band of A and B) | 5 | 77 | GF(2^7) | 2 | 14 | 91 | BCH(127,113) |
| `standard` | mono | 7 (lowest band) | 0 | 44 | GF(2^7) | 1 | 7 | 51 | BCH(127,120) |
| `range` | stereo | 27 (every bit) | 0 | 124 | GF(2^8) | 3 | 24 | 148 | BCH(255,231) |
| `range` | mono | 14 (every bit) | 0 | 72 | GF(2^7) | 2 | 14 | 86 | BCH(127,113) |
| `direct` | stereo | 32 (every bit) | 0 | 144 | GF(2^8) | 1 | 8 | 152 | BCH(255,247) |
| `direct` | mono | 16 (every bit) | 0 | 80 | GF(2^7) | 1 | 7 | 87 | BCH(127,120) |
| `low_latency` | any | none | 0 | | | | 2 per group | | detection only |

- Fields: GF(2^7) with primitive polynomial x^7 + x^3 + 1; GF(2^8) with x^8 + x^4 + x^3 + x^2 + 1.
  The generator is the product of the minimal polynomials of α^1, α^3, ..., α^(2t-1).
- Encoding is the systematic bit-serial LFSR division (remainder of d(x)·x^r mod g(x)), data MSB
  first, parity appended with the x^(r-1) coefficient first. Because it is an LFSR, the
  transmitter can feed it group by group as groups are produced.
- Decoding: the remainder of the received word mod g(x) (byte-wise with a 256-entry table when
  r ≥ 8, bit-serial otherwise), the odd syndromes read off it through precomputed α powers, then
  Berlekamp-Massey, then a Chien search over the shortened positions; no allocation, fixed
  arrays, two field log tables. All-zero syndromes skip the rest.
- After a correction the receiver writes the corrected data bits (descriptor, tag, protected bits,
  field) back to their places in the block.

Why unequal: in a sub-band ADPCM codec an error in an 8-bit low-band code is a large, audible
"thud" and also misleads the band's step-size adaptation, while an error in a 2-bit high-band
code is a brief hiss. Protecting both channels' low-band codes at rate about 4/5 costs about
1.75 bits per channel per group, so two stereo mixes fit about 98 % of the 1 Mb/s carrier
(978 kb/s) instead of needing a lower codec rate for full protection (the `range` mode, 324 kb/s,
does that). In the full-band `direct` mode every bit is covered: a single uncorrected low-order
bit was measured to swell the decoder's step size into a ~6 ms burst up to +5 dB on a test tone,
so a t = 1 code over all bits (8 parity bits per stereo mix) corrects any single error and lets
the tag reject anything worse.

Why the resync field is inside the code: the decoder applies the field in every block, so a wrong
field moves a band's step in a decoder that was in step, until that band's next field eight blocks
(2.7 ms) later. With the field outside the code and the tag, a 45 s excerpt through the receiver's
full path at a raw bit error rate of 10^-3 fell from 29.2 to 3.5 dB SNR (segmental SNR 41.6 to
38.0), and at 10^-4 from 43.8 to 9.8 dB SNR. Inside the codeword, a hit on the field is corrected
like a hit on a low-band code, or the block fails and is not decoded.

**Detect-only modes.** Each mix's group is followed by two parity bits: even parity over the
group's even bit positions and over its odd bit positions. A group whose parity fails is not
decoded; the groups before it are.

### 4. Keystream (confidentiality at zero bit cost)

The whole plan-length payload is XORed with a keystream that depends on the 32-byte link key, a
32-bit **salt** and the 32-bit period. The salt is chosen by each transmitter (its device id) and
must differ between carriers and sessions; the period must not repeat within a session (2^32
periods at 3000/s is 16 days). Three constructions are selectable and named in the beacon:

| Kind (id) | Keystream for period p | Notes |
|---|---|---|
| AES-128 (0) | AES-128 under the key's lower 16 bytes of the block `salt(4) || p(4) || 0x53 || 0^6 || ctr(1)`, ctr = 0, 1, 2 ... per 16 bytes | counter mode |
| SHA-256 (1) | SHA-256(`key(32) || salt(4) || p(4) || 0x53 || j(1)`) for j = 0, 1 ... per 32 bytes | for parts with a hash engine |
| ChaCha20 (2, default) | ChaCha20, 32-byte key, nonce `salt(4) || p(4) || 0x53 || 0^3`, block counter from 1 | one call covers 64 bytes |

Integers are big-endian; 0x53 ('S') separates the keystream domain from the tag domain (0x54,
'T'). Because XOR does not move bit errors, the receiver removes the keystream first and the FEC
then sees the channel's errors in place. A receiver may compute period p+1's keystream as block p
lands, so the next block's first group is not delayed by it. The keystream does not depend on the
link mode or the FEC.

Without a paired key the link runs on an "open" key (all zero, salt 0): the tag still acts as a
garbage gate, though not as protection against someone who knows the open key.

### 5. The one-byte keyed tag

The tag is computed on the **plaintext** over:

- BCH modes: the descriptor, then for each mix (mix 0 first) its protected bits of groups 0-3 and
  then its resync field; 17 bytes for two stereo mixes in `standard` (8 + 2 × (56 + 5) = 130
  bits), 28 in `range`, 33 in `direct`;
- detect-only modes: the descriptor, then every mix's 2 parity bits of each group (and its resync
  field, where a codec has one; none does in these modes): 3 bytes for two stereo mixes.

The bit string is zero-padded to whole bytes. MAC constructions (one per keystream kind, each with
a key separate from the keystream's):

| Kind | MAC |
|---|---|
| AES-128 | CBC-MAC under K_mac = AES_k(0x4D repeated 16 times); first block `salt(4) || p(4) || 0x54 || len(4) || 0^3`, then the data in 16-byte blocks |
| SHA-256 | HMAC-SHA256 under K_mac = SHA-256(0x4D || key) over the same 16-byte header and the data |
| ChaCha20 | Poly1305 under a one-time key = the first 32 bytes of ChaCha20 block 0 with nonce `salt || p || 0x54 || 0^3`, over the header and the data zero-padded to 16-byte multiples |

The tag byte is the first byte of the MAC output; the beacon keeps four bytes and the labels two
of the same output. The data length is fixed per (mode, layout) and also enters the header. The
per-period part (the encrypted header block, or the one-time Poly1305 key) can be made once and
reused for a second received copy of the same period.

### 6. Transmit order

```
fields = for each mix: m.resync_field(p)        # before the mix's groups; the encoder snaps
                                                 # its own step to the value it sends
plain  = descriptor | fields | groups (protected bits first) | detection parity
tag    = MAC_k(p, descriptor || for each mix: protected bits || field)   # or parity bits, detect-only
for each mix with a code:
    parity[m] = BCH_encode(descriptor || tag || protected bits of mix m, groups 0..3 || field of m)
plain.tag = tag ; plain.parity = parity
air = plain XOR keystream(key, salt, p)          # descriptor, fields, tag and parity too
(spare last bit: in-band control bit, written after the XOR)     # see section 9
```

A transmitter that sends each group as soon as it is encoded writes the descriptor and the fields
first, so they leave with group 0.

### 7. Receive order and the re-arm rule

```
take(p):
    if no block arrived for p:            not decoded; outcome Lost              (state unchanged)
    if fewer bytes than the plan:         not decoded; outcome Uncorrectable
    b = payload XOR keystream(p)
    foreign = (b.descriptor & 0xF0) != our descriptor base       # read before any correction
    for every mix m with a code:                                 # all mixes: the tag covers all
        if BCH_decode(codeword m) fails:
            if foreign and authenticated_under_its_own_plan(b): count toward a plan change
            armed = true; not decoded; outcome Uncorrectable
        else write the corrected bits back
    if MAC_k(p, tag input of b) != b.tag:
            if foreign and authenticated_under_its_own_plan(b): count toward a plan change
            armed = true; not decoded; outcome BadTag
    mismatch_run = 0
    if armed: armed = false; not decoded; outcome Rearmed           # passed, but not played
    apply my mix's side info from the descriptor
    apply my mix's resync field                                      # every block that gets here
    for each of my 4 groups: detect-only modes: decode if its 2 parity bits match, else not
                             BCH modes: decode
    outcome Decoded
```

| Event | Decoded? | Sets `armed` |
|---|---|---|
| no block for the period | no | no |
| block truncated by the PHY | no | no |
| a codeword uncorrectable | no | yes |
| tag fails after correction | no | yes |
| tag passes while `armed` | no (Rearmed), clears `armed` | no |
| tag passes, not `armed` | yes | no |
| a new key is adopted | n/a | yes |

For a group that is not decoded, the sub-band decoder outputs silence and changes no state. The
receiver's output stage treats every period that is not decoded, and every decoded block with a
group that failed its parity, as lost, and replaces what has not yet been played with its loss
handling: in the default embodiment a fixed 2 ms linear slide from the last played sample to zero,
silence, and a fixed 2 ms ramp back in (a companion disclosure on receiver loss handling).

Properties:

- A stranger's block, or noise that matched the sync word, passes the tag with probability 1/256;
  because any failure arms the receiver, garbage reaches the decoder only by passing twice in a
  row, about 1 in 65 536. What does not reach the decoder is never played as noise.
- A genuine fade costs one extra unplayed block (333 µs) on the way back.
- A bit error the FEC corrects, in the data, in the resync field or in the tag itself, does not
  fail the tag, because the tag sits inside every codeword and is checked after correction.
- In detect-only modes a hit in a data bit fails its group's parity (the tag still passes); a hit
  in a parity bit fails the tag and costs the block plus the re-arm block.
- The decision uses no error rate, threshold pair or hold time: it is the pass/fail of the block
  just received and of the one before it.

**Play before verify (streamed decoding).** A receiver that decodes groups while the block is
still arriving is arranged to do so only when it is not armed and a block has passed since the
last failure. It records the side info and the resync field with group 0, and in detect-only
modes it stops at the first group whose parity fails. A forged or foreign block can then play for
at most one block before its tag fails; the failure arms the receiver and stops streaming until a
block passes again. At the block's end the decoder state is restored from a copy taken at the
block's start if the check fails or anything the decoder was given differs from the checked block
(side info, resync field, a group's bits); a block that fails after some groups have played gets,
for its remaining groups, the same output handling as a whole lost block.

### 8. Foreign plans and plan changes

The descriptor is inside the keystream and the tag, so a block from another transmitter with a
different key decrypts to a random descriptor and fails as a bad tag. A block from our own
transmitter after it changed mode or layout fails our codes or our tag but names its new plan. The
receiver then rebuilds that plan's layout from the descriptor, gathers the tag input as that plan
places it, and checks the tag (without that plan's FEC, on the uncorrected bits). If it
authenticates, a counter increments; if not, the counter resets. When 2
consecutive blocks authenticate under the foreign plan, the receiver reports a plan mismatch with
the observed descriptor and the runtime rebuilds the receiver and decoder. A single foreign block
is treated as a hit. The beacon (section 9) independently reports the plan change.

### 9. Control in band

Every block carries one control bit outside its audio plan: the last bit of the 38-byte payload,
written after the keystream so a receiver can read it before it has a key. A control message's
bits ride in consecutive periods, MSB first. No period is given to control: every period carries
audio, in the audio's own modulation, framing and period numbering.

**Beacon** (format version 2), 14 bytes = 112 bits, in periods 0-111 of every 300 (a beacon every
100 ms, so a pack keys within about 0.1 s):

| Byte | Field |
|---|---|
| 0 | magic 0xC7 |
| 1 | format version (2) |
| 2-4 | 24-bit key fingerprint: first 3 bytes of SHA-256(cipher id || key) |
| 5-8 | salt |
| 9 | stream construction (bits 7-6), layout id (bits 5-4), link-mode id (bits 3-0) |
| 10-13 | 4-byte tag under (key, salt) for the period of the message's first bit |

**Labels**, 28 bytes = 224 bits: magic 0xC8, version 1, four 6-character ASCII mix names, 2-byte
tag; carried in the 188 periods between beacon windows of each 300-period cycle, starting at period
1500 of each ten seconds (period 1500 + 112 onwards). Labels are verified under the key the beacon
established.

A receiver needs every bit of a window; any lost period drops that copy of the message until the
next window. A plan with no spare bit (four mono mixes in `low_latency`, exactly 304 bits) cannot
use it.

**Receiver handling.** A pack starts on the open key, assembles each beacon from its bits, parses
it, looks its fingerprint up in its key store (or its one manually chosen key), builds the stream
key for (key, salt, construction), verifies the beacon's tag, and adopts the key (which arms the
re-arm gate). A beacon naming a mode or layout the receiver was not built for causes a rebuild; an
unknown fingerprint is reported; a known beacon is re-verified with the key in use. A beacon of
another format version is reported rather than failing silently. A beacon describes only its own
carrier.

### 10. Alternative not used in this embodiment

The first version of this disclosure described control messages sent as whole control periods in
place of audio blocks (a 14-byte beacon cut into 11-byte chunks once a second, labels in chunks
of the plan's block size every ten seconds), concealed by receivers without counting as loss. That
arrangement is not used in this embodiment; control rides in band as in section 9.

### 11. Measured and simulated results (from the sources)

- Host simulation with a simulated PHY (2026-09-10, codec and FEC definitions of that date, before
  the resync field existed), segmental SNR in dB on a reference track: at a raw bit error rate of
  10^-3 the BCH modes kept 38.2 (`standard`) and 36.6 (`range`) against 8.1 for detection only; at
  3·10^-3, 27.9 and 32.0 against 3.4. A pack holding the wrong key produced digital silence in
  every mode.
- The receiver's full path (fixed-point decoder, block receiver, output loss handling in its
  pitch-repetition variant), `standard`, with the resync field inside the codeword and applied in
  every block, against the previous receiver (field after the groups, outside the code and the
  tag, not applied in that path), segmental SNR in dB on four excerpts (45 s; one 17 s): at 10^-3,
  32.0 to 32.8, 33.5 to 34.1, 41.6 to 42.1, 38.0 to 38.0; at 10^-4, 33.6 to 33.6, 34.8 to 34.8,
  43.1 to 43.2, 39.1 to 39.1. Bad tags at 10^-3 on the 45 s excerpts: 4 to 9 blocks.
- A test injecting hits into parity bits in a detect-only mode: every hit cost the block and one
  re-arm block, as designed. A host test flipping one bit of a resync field in each of 38
  consecutive `standard` blocks: every block decoded, and every field reached the decoder as sent.
- Pack cost, 200 MHz Cortex-M33: keystream + tag for one 38-byte block, ChaCha20/Poly1305
  2 300 + 3 900 cycles, software AES-128 2 700 + 3 600, SHA-256 with the hash engine
  1 800 + 2 200. The full check (every mix's code, then the tag) is about 12 000 cycles.

## Variants and alternative embodiments

- **Codes.** In other embodiments the per-mix code is a shortened BCH over GF(2^5) to GF(2^10)
  with t = 1 to 6; a Reed-Solomon code over GF(2^4) or GF(2^8); a Hamming, extended Hamming or
  Golay code per group; a short LDPC or polar code; or a convolutional code terminated per block.
  The protected set may be the lowest band of each channel, the two lowest bands, the top 1-3 bits
  of every code, or every bit; several protection classes with different t may coexist in one
  block. One codeword may span all mixes instead of one per mix, or one per channel. Every parity
  bit is sent.
- **Codec state field.** 2 to 16 bits per mix per block, carrying a quantised step size, a stereo
  domain or another piece of backward-adaptive state; for one mix, for every mix, or only for
  stereo mixes; placed right after the descriptor (as described) or at the start of the mix's
  first group; inside the mix's own codeword (as described), inside a codeword of its own, or
  repeated; always under the tag; applied in every block that passes.
- **Detection.** 1 to 4 parity bits per group, or interleaved parity, in place of the two
  even/odd parity bits, always as bits separate from the codec words.
- **Tag.** 4 to 32 bits per block; computed by CMAC, GMAC, SipHash, HMAC-SHA256, KMAC, Poly1305,
  BLAKE2s or Ascon; over the protected bits and state fields, over all bits, or over the descriptor
  and parity; placed first or last; sent masked or unmasked. The re-arm withholds one block after
  each failed check (as described).
- **Keystream.** AES-CTR with 128 or 256-bit keys, ChaCha8/12/20, Salsa20, SHA-256 or SHA-3 in
  counter mode, Ascon, or a hardware crypto engine; the nonce may combine salt, period, carrier id
  and direction; the salt may be a device id, a random value per session or a value per carrier.
- **Order of operations.** Tag before FEC (as described); or FEC over the ciphertext and tag over
  the ciphertext. The keystream may exclude the descriptor so that a receiver can read the plan
  before it has the key.
- **Plan changes.** A required run of 1 to 8 consecutive authenticated foreign blocks; plan
  announced only by the beacon; a descriptor of 4 or 8 bits with a version field; a descriptor
  carrying side info for 1 to 8 mixes.
- **Control.** Beacon intervals of 0.05 to 5 s; beacon tags of 2 to 16 bytes; fingerprints of 16
  to 64 bits; control bits per block of 1 to 8; labels of 4 to 16 characters for 1 to 16 mixes;
  further control messages (frequency announcements, firmware version, pack configuration)
  carried the same way, always in band and in the audio's own modulation.
- **Block size and rate.** Blocks of 8 to 1 024 bytes (for example 16, 24, 38, 64 or 128), 1 to
  32 groups, carrying 1 to 64 mixes; block periods from about 50 µs to 20 ms (for example
  166 µs, 333 µs, 500 µs, 1 ms, 2 ms); any carrier, modulation and bit rate, single-carrier or
  multicarrier.
- **Descriptor.** 4 to 32 bits; a mode field of 1 to 8 bits, a layout field of 1 to 8 bits, and 0
  to 4 bits of codec side information for each of 0 to 8 mixes; covered by every stream's
  codeword (as described), by a codeword of its own, or by repetition.
- **Period and salt.** A period number of 16 to 64 bits, sent in full or reconstructed from a
  short phase field and a rotating piece of the base; a salt of 16 to 128 bits; keys of 128 to
  256 bits; separation constants of any value between the keystream and tag domains.
- **Re-arm.** Arming on any failure (as described), only on tag or codeword failures, or also on
  truncated blocks; the disarming block not played (as described), faded in, or played at reduced
  gain.
- **Payload.** The same block protection, tag gating and re-arm rule applied to non-audio
  isochronous streams (talkback, telemetry, control, video), or to one mix per block instead of
  several.
- **Fitting more data.** Higher symbol rates and denser modulations (2- to 16-level FSK or GFSK,
  π/4-DQPSK, 8-PSK, 16- to 256-QAM, or OFDM of any FFT size carrying the blocks in its own data
  symbols with one constellation for every data sub-carrier), one profile per carrier chosen by the
  operator; longer blocks holding more mixes, more groups or more bits per group; several
  independent carriers each with its own blocks, descriptor, tag and control bits. In each case
  the same layout rules hold: descriptor first, then the state fields, then the groups group-major
  with each mix's protected bits first, then parity, then the tag, then the spare control bits.
- **More state fields.** Several fields per mix per block (for example the step sizes of two, four
  or all eight bands in every block, or quantised stereo statistics), placed together after the
  descriptor in mix order, each inside its mix's codeword and under the tag; fields cycling at
  different rates on fixed period-number schedules, so no addressing bits are sent.
- **Budget trades.** Fixed per-mode plans that divide the block's bits among audio, parity, state
  fields, tag and control bits (for example fewer audio bits and t = 3 over every bit in a
  long-range mode, as `range` does, or more audio bits and protection of the low band only); the
  plan fixed for the session and named in the beacon.
- **Correcting more errors.** Shortened BCH up to t = 8 per codeword, or several shorter codewords
  per mix (one per group or per two groups); Reed-Solomon, LDPC of the designer's own construction,
  polar, terminated convolutional, turbo or concatenated codes (an outer BCH or Reed-Solomon over an
  inner code), each decoded by one fixed decoder; how much each code covers chosen per mode: the
  lowest band, the two lowest bands, the top bits of every code, or every bit, and always the
  descriptor, the tag and the mix's state fields; every parity bit sent.
- **Interleaving.** The bits of each codeword spread over the block's groups (as the per-mix
  codeword already is), or over a fixed number of consecutive blocks (2 to 8) at that many blocks of
  added receive latency; with interleaving over blocks, the bits of periods the receiver did not
  receive are given to the decoder as erasures, taken only from its own record of missing periods.
- **Soft decoding.** The receiver's own code decoded from the soft values of one received copy
  (Chase or soft BCH, belief propagation, soft-input Viterbi) with one fixed decoder; the block is
  still played only if the result decodes and its tag passes.
- **Tag lengths and placement.** 4 to 64 bits per block; one tag per mix; or a keyed tag per group
  (4 to 8 bits each, always checked), so a hit costs only the groups from the failed one on; every
  tag checked after correction and placed inside the codewords it is computed over.
- **Uplink.** The same block format, protection, tag and re-arm in the reverse direction, one block
  per pack per period or per uplink burst.
- **Alternatives not used.** Whole control blocks in place of audio blocks (section 10); a
  per-block CRC (also in OFDM bursts); muting decided from an error rate with thresholds and a hold
  time, or from counts of consecutive blocks of a kind; parity taken from the codec's own bits;
  puncturing parity bits; sending a block more than once, the same block on two frequencies, or
  repetition with frequency hopping; receiver-requested retransmission; bit allocation switched from
  block to block; hierarchical modulation or different modulations for different mixes on one
  carrier; profiles assigned per device or mix class in software; per-block signalling of
  allocation or modulation; deciding whether to decode or mute from soft bits; soft values or bits
  combined across receive chains; erasures from signal strength; trial bit flips; a cheap decode
  first and an expensive one only on failure; per-group checks run only after a whole-block check
  fails; substituting expected descriptor values before a re-check; keystreams that depend on the
  link mode or FEC mode; predictor state in a state field.

## Keywords

unequal error protection; UEP; shortened BCH code; GF(2^7); GF(2^8); Berlekamp-Massey; Chien
search; sub-band ADPCM low band protection; codec state field inside codeword; step-size resync
field; truncated MAC; one-byte tag; keyed tag after FEC correction; keystream; AES-CTR; ChaCha20;
Poly1305; HMAC-SHA256; period-indexed nonce; salt; re-arm; concealment gating; forged block
rejection; plan mismatch; block descriptor; beacon; key fingerprint; mix labels; in-band control
bit; wireless in-ear monitor; low-latency audio link; two consecutive passes; truncated tag; FEC
before MAC check
