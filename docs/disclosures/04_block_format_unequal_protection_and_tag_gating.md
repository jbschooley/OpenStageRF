---
title: "A 38-byte audio block with unequal BCH protection, period-indexed keystream, a one-byte keyed tag checked after correction, re-arm gating, and control blocks sent in place of audio"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Digital wireless audio links with millisecond latency, in particular wireless in-ear monitors in
which one transmitter sends a fixed-length block every 333 µs carrying several audio mixes, and
battery-powered receivers each decode one mix. The method concerns the block's bit layout, its
error protection, its confidentiality and authentication, how a receiver decides whether to play
a block, and how control information shares the stream.

## Background and problem

A link that sends 3000 blocks per second on a carrier of about 1 Mb/s has roughly 330 bits per
block. A conventional 16-byte AEAD tag would take 128 of them (384 kb/s). A per-block CRC plus a
rate-1/2 code would leave too little room for audio. Yet the receiver still needs to:

- correct the few bit errors that matter most at the edge of coverage, without paying FEC on bits
  whose errors are inaudible;
- reject blocks that are not from its own transmitter: interference that happens to match the
  sync word, a neighbouring system on the same frequency, or a forgery; such blocks must become a
  short concealment, never a burst of noise;
- follow the transmitter when it changes mode or layout, without being fooled by noise;
- learn the key, salt and mode of a transmitter within about a second of power-up.

All of this has to cost no added latency beyond one block, and run on a small microcontroller.

## Summary

Each block is a fixed bit layout derived from (link mode, layout). It holds an 8-bit
descriptor, every mix's codec bits for four 4-sample groups, per-mix codec resync fields, per-mix
parity, and an 8-bit keyed tag. Protection is unequal: in the default mode a shortened binary BCH
code per mix covers only the descriptor, the tag and the lowest-frequency sub-band codes of both
channels; the other bands go unprotected. The tag is computed over the descriptor and the
protected bits, then the BCH code is computed over the descriptor, the tag and the protected bits,
then everything is XORed with a keystream indexed by the block's period number and the
transmitter's salt. The receiver removes the keystream, corrects every mix's codeword, and only
then checks the tag, so a hit the FEC repairs does not fail it. After any failed block the
receiver **re-arms**: the next block that passes is still concealed and only the one after it
plays. A random block therefore reaches the decoder only by passing a 1-in-256 test twice in a
row. Modes without correction carry two parity bits per group per mix and tag the descriptor and
those parity bits. A block whose descriptor names another plan is re-checked under that plan's
layout and reported as a plan change only after two consecutive authenticated foreign blocks.
Control blocks (a beacon each second, labels every ten seconds) are sent in the same modulation
and framing, in place of an audio block; receivers conceal those periods without counting them as
loss.

## General form of the method

1. A transmitter sends one fixed-length block per period. The block's bit layout is a fixed
   function of the configuration (codec, protection, which streams it carries) and holds a short
   descriptor of that configuration, the coded audio of one or more streams with each stream's
   most important bits placed first in each group, and the fields computed over the whole block
   after the audio.
2. The source coder names which of its bits matter most (for example the codes of the lowest
   frequency band). Those bits, the descriptor and the tag are covered by an error-correcting
   codeword per stream; the remaining bits are sent without correction. A more robust
   configuration covers every bit.
3. A short keyed tag, much shorter than a conventional authentication tag (for example one byte),
   is computed from a secret key, the period number and the transmitter's salt over the plaintext
   descriptor and protected bits.
4. The error-correcting parity is computed over the descriptor, the tag and the protected bits,
   so the tag is itself corrected.
5. The whole payload, parity and tag included, is XORed with a keystream derived from the key,
   the salt and the period number; the frame's synchronisation pattern and period header stay in
   the clear.
6. The receiver removes the keystream, corrects every codeword, and only then checks the tag.
7. The receiver plays a block only if it passed and the block before it also passed: any failure
   arms the receiver; the next passing block is concealed and disarms it; the block after that
   plays. No error rate, threshold or timer enters the decision.
8. A block whose descriptor names a different configuration is re-checked under the layout it
   names; after a fixed number of consecutive blocks that authenticate that way the receiver
   reports a configuration change and rebuilds.
9. Control messages (key fingerprint, salt, mode and layout announcements, labels) take whole
   periods in place of audio, in the same modulation and framing and with their own tag; the
   receiver conceals those periods without counting them as loss. Alternatively one spare bit of
   every block, outside the keystream, carries the control messages a bit at a time.

Each of the following is also disclosed on its own and in any combination:

- Unequal protection in which only the bits a source coder names as most important, plus the
  descriptor and the tag, are inside a short error-correcting code.
- One systematic code per stream, so each receiver corrects the codewords it needs and a
  receiver can still check a tag that spans all streams.
- A truncated keyed tag of 4 to 16 bits per block, made acceptable by requiring two consecutive
  passes before audio plays.
- Placing the tag inside the error-correcting codeword and checking it after correction, so a
  corrected bit error never fails authentication.
- The re-arm rule: after any failure, one passing block is concealed before decoding resumes.
- A keystream indexed by a per-transmitter salt and a period number reconstructed from a short
  header, giving confidentiality at no bit cost and leaving bit errors in place for the decoder.
- Precomputing the next period's keystream while the current block is arriving.
- Re-checking a foreign-descriptor block's tag under the layout it names, and accepting a
  configuration change only after consecutive authenticated foreign blocks.
- Control messages sent in place of audio periods in the audio's own modulation, cut into chunks
  no larger than the smallest block of any configuration, and concealed without counting as
  loss.
- A single in-band control bit per block, placed outside the keystream so it can be read before
  a key is known.
- Parity bits per group for detection only, so a hit costs one group and the neighbours play.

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
| group 0..3 of every mix: protected bits, then other bits | per codec | protected bits only | protected bits only (BCH modes) | yes |
| detection parity (detect-only modes), after each mix's group | 2 per group per mix | n/a | yes (detect-only modes) | yes |
| resync field per mix | 0 or 5 | no | no | yes |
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

Within a group, the codec emits channel A's four band codes then channel B's, MSB first. The
link splits them into the **protected** run (channel A's lowest band, then channel B's lowest
band, concatenated) and the **rest** (the remaining bands in order), and places the protected
run first. For the default stereo codec (allocation A [8,5,2,2], B [6,4,2,2], 31 bits) the
protected ranges are bits (0, len 8) and (17, len 6): 14 protected bits and 17 others per group.

Sizes per mode and layout (payload bits, out of 304):

| Mode | 2 stereo | 4 mono | 1 stereo | 1 mono |
|---|---:|---:|---:|---:|
| `standard` | 302 | 300 | 159 | 87 |
| `low_latency` | 288 | 304 | 152 | 88 |
| `direct` | 288 | 300 | 152 | 87 |
| `range` | 280 | 296 | 148 | 86 |

### 3. Unequal error protection with shortened BCH codes

Each mix has its own systematic binary BCH codeword. Its data bits, in this order, are: the
descriptor (8), the tag (8), and the mix's protected bits of groups 0, 1, 2 and 3. Its parity
(m·t bits) follows. A shortened code keeps its parent's parity count, which is why mono mixes,
which must fit four to a block, take one fewer correctable error.

| Mode | Mix | Protected per group | Data bits k | Field | t | Parity | Codeword n | Parent code |
|---|---|---:|---:|---|---:|---:|---:|---|
| `standard` | stereo | 14 (lowest band of A and B) | 72 | GF(2^7) | 2 | 14 | 86 | BCH(127,113) |
| `standard` | mono | 7 (lowest band) | 44 | GF(2^7) | 1 | 7 | 51 | BCH(127,120) |
| `range` | stereo | 27 (every bit) | 124 | GF(2^8) | 3 | 24 | 148 | BCH(255,231) |
| `range` | mono | 14 (every bit) | 72 | GF(2^7) | 2 | 14 | 86 | BCH(127,113) |
| `direct` | stereo | 32 (every bit) | 144 | GF(2^8) | 1 | 8 | 152 | BCH(255,247) |
| `direct` | mono | 16 (every bit) | 80 | GF(2^7) | 1 | 7 | 87 | BCH(127,120) |
| `low_latency` | any | none | | | | 2 per group | | detection only |

- Fields: GF(2^7) with primitive polynomial x^7 + x^3 + 1; GF(2^8) with x^8 + x^4 + x^3 + x^2 + 1.
  The generator is the product of the minimal polynomials of α^1, α^3, ..., α^(2t-1).
- Encoding is the systematic bit-serial LFSR division (remainder of d(x)·x^r mod g(x)), data MSB
  first, parity appended with the x^(r-1) coefficient first. Because it is an LFSR, the
  transmitter can feed it group by group as groups are produced.
- Decoding: the remainder of the received word mod g(x) (byte-wise with a 256-entry table when
  r ≥ 8, bit-serial otherwise), the odd syndromes read off it through precomputed α powers, then
  Berlekamp-Massey, then a Chien search over the shortened positions; no allocation, fixed
  arrays, two field log tables. All-zero syndromes skip the rest.

Why unequal: in a sub-band ADPCM codec an error in an 8-bit low-band code is a large, audible
"thud" and also misleads the band's step-size adaptation, while an error in a 2-bit high-band
code is a brief hiss. Protecting both channels' low-band codes at rate about 4/5 costs about
1.75 bits per channel per group, so two stereo mixes fit about 98 % of the 1 Mb/s carrier
(978 kb/s) instead of needing a lower codec rate for full protection (the `range` mode, 324 kb/s,
does that). In the full-band `direct` mode every bit is covered: a single uncorrected low-order
bit was measured to swell the decoder's step size into a ~6 ms burst up to +5 dB on a test tone,
so a t = 1 code over all bits (8 parity bits per stereo mix) corrects any single error and lets
the tag reject anything worse.

**Detect-only modes.** Each mix's group is followed by two parity bits: even parity over the
group's even bit positions and over its odd bit positions. A group whose parity fails is concealed
on its own and its neighbours play.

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
lands, so the next block's first group is not delayed by it.

Without a paired key the link runs on an "open" key (all zero, salt 0): the tag still acts as a
garbage gate, though not as protection against someone who knows the open key.

### 5. The one-byte keyed tag

The tag is computed on the **plaintext** over:

- BCH modes: the descriptor, then every mix's protected bits of groups 0-3 (mix 0 first); 15 bytes
  for two stereo mixes in `standard`, 28 in `range`, 33 in `direct`;
- detect-only modes: the descriptor, then every mix's 2 parity bits of each group (3 bytes for two
  stereo mixes).

The bit string is zero-padded to whole bytes. MAC constructions (one per keystream kind, each with
a key separate from the keystream's):

| Kind | MAC |
|---|---|
| AES-128 | CBC-MAC under K_mac = AES_k(0x4D repeated 16 times); first block `salt(4) || p(4) || 0x54 || len(4) || 0^3`, then the data in 16-byte blocks |
| SHA-256 | HMAC-SHA256 under K_mac = SHA-256(0x4D || key) over the same 16-byte header and the data |
| ChaCha20 | Poly1305 under a one-time key = the first 32 bytes of ChaCha20 block 0 with nonce `salt || p || 0x54 || 0^3`, over the header and the data zero-padded to 16-byte multiples |

The tag byte is the first byte of the MAC output; control blocks keep two (labels) or four
(beacon) bytes of the same output. The data length is fixed per (mode, layout) and also enters
the header. The per-period part (the encrypted header block, or the one-time Poly1305 key) can be
made once and reused for a second received copy of the same period.

### 6. Transmit order

```
plain = descriptor | groups (protected bits first) | detection parity | resync fields
tag   = MAC_k(p, descriptor || protected bits of every mix)        # or || parity bits, detect-only
for each mix with a code:
    parity[m] = BCH_encode(descriptor || tag || protected bits of mix m, groups 0..3)
plain.tag = tag ; plain.parity = parity
air = plain XOR keystream(key, salt, p)                          # descriptor, tag and parity too
(spare last bit: in-band control bit, written after the XOR)     # see section 10
```

### 7. Receive order and the re-arm rule

```
take(p):
    if no block arrived for p:            conceal 4 groups; outcome Lost           (state unchanged)
    if fewer bytes than the plan:         conceal; outcome Uncorrectable
    b = payload XOR keystream(p)
    foreign = (b.descriptor & 0xF0) != our descriptor base       # read before any correction
    for every mix m with a code:                                 # all mixes: the tag covers all
        if BCH_decode(codeword m) fails:
            if foreign and authenticated_under_its_own_plan(b): count toward a plan change
            armed = true; conceal; outcome Uncorrectable
        else write the corrected bits back
    if MAC_k(p, tag input of b) != b.tag:
            if foreign and authenticated_under_its_own_plan(b): count toward a plan change
            armed = true; conceal; outcome BadTag
    mismatch_run = 0
    if armed: armed = false; conceal; outcome Rearmed               # passed, but not played
    apply my mix's side info from the descriptor; apply my resync field
    for each of my 4 groups: detect-only modes: decode if its 2 parity bits match, else conceal
                             BCH modes: decode
    outcome Decoded
```

| Event | Played? | Sets `armed` |
|---|---|---|
| no block for the period | concealed | no |
| block truncated by the PHY | concealed | no |
| a codeword uncorrectable | concealed | yes |
| tag fails after correction | concealed | yes |
| tag passes while `armed` | concealed (Rearmed), clears `armed` | no |
| tag passes, not `armed` | decoded | no |
| a new key is adopted | n/a | yes |

Properties:

- A stranger's block, or noise that matched the sync word, passes the tag with probability 1/256;
  because any failure arms the receiver, garbage reaches the decoder only by passing twice in a
  row, about 1 in 65 536. What does not reach the decoder is concealed (decaying fill), never
  played as noise.
- A genuine fade costs one extra concealed block (333 µs) on the way back.
- A bit error the FEC corrects, in the data or in the tag itself, does not fail the tag, because
  the tag sits inside every codeword and is checked after correction.
- In detect-only modes a hit in a data bit costs one group (its parity fails, the tag still
  passes); a hit in a parity bit fails the tag and costs the block plus the re-arm block.
- The decision uses no error rate, threshold pair or hold time: it is the pass/fail of the block
  just received and of the one before it.

**Play before verify (streamed decoding).** A receiver that decodes groups while the block is
still arriving is arranged to do so only when it is not armed and a block has passed since the
last failure. A forged or foreign block can then play for at most one block before its tag fails;
the failure arms the receiver and stops streaming until a block passes again. At the block's end
the decoder state is restored from a copy taken at the block's start if the check fails or a bit
of this mix was corrected.

### 8. Foreign plans and plan changes

The descriptor is inside the keystream and the tag, so a block from another transmitter with a
different key decrypts to a random descriptor and fails as a bad tag. A block from our own
transmitter after it changed mode or layout fails our codes or our tag but names its new plan. The
receiver then rebuilds that plan's layout from the descriptor, gathers the tag input as that plan
places it, and checks the tag (without that plan's FEC, on the uncorrected bits). If it
authenticates, a counter increments; if not, the counter resets. When 2
consecutive blocks authenticate under the foreign plan, the receiver reports a plan mismatch with
the observed descriptor and the runtime rebuilds the receiver and decoder. A single foreign block
is treated as a hit. The beacon (section 9) independently reports the plan change within a second.

### 9. Control blocks in place of audio

Control uses the same modulation, symbol rate, sync word, header and period numbering as audio:
a control period's payload is a chunk of a control message instead of an audio block, padded to
the plan's length and not keystreamed (each message carries its own tag).

**Beacon** (format version 2), once per second at periods = 0 (mod 3000):

| Byte | Field |
|---|---|
| 0 | magic 0xC7 |
| 1 | format version (2) |
| 2-4 | 24-bit key fingerprint: first 3 bytes of SHA-256(cipher id || key) |
| 5-8 | salt |
| 9 | stream construction (bits 7-6), layout id (bits 5-4), link-mode id (bits 3-0) |
| 10-13 | 4-byte tag under (key, salt) for the period of the first chunk |

The 14-byte beacon is cut into 11-byte chunks (the smallest block of any plan, one mono mix) sent
in consecutive periods, so a receiver that does not yet know the transmitter's plan cuts it the
same way. Version 1 was an 11-byte beacon with a 2-byte tag that fitted any block whole; a pack
that sees another version reports it rather than failing silently.

**Labels**, every 10 s (30 000 periods) at phase 1500: magic 0xC8, version 1, four 6-character
ASCII mix names, 2-byte tag; 28 bytes, cut into chunks of the plan's block size and spread evenly
over the ten seconds. Labels are verified under the key the beacon established.

**Receiver handling.** A control period is concealed without being counted as a lost block. On
the "gapless" timeline control periods are not audio at all: the transmitter reads no input for
them, the receiver skips them in its playout timeline, and the receiver's output clock is
trimmed by the known control schedule. A pack starts on the open
key, parses each assembled beacon, looks its fingerprint up in its key store (or its one manually
chosen key), builds the stream key for (key, salt, construction), verifies the beacon's tag, and
adopts the key (which arms the re-arm gate). A beacon naming a mode or layout the receiver was not
built for causes a rebuild; an unknown fingerprint is reported; a known beacon is re-verified with
the key in use. A beacon describes only its own carrier.

### 10. Variant built: control in band

On a carrier where no period may be given to control, every block carries one control bit outside
its audio plan: the last bit of the 38-byte payload, written after the keystream so a receiver can
read it before it has a key. A message's bits ride in consecutive periods, MSB first. The beacon's
112 bits take periods 0-111 of every 300 (a beacon each 100 ms); the labels' 224 bits take the
188 periods after each beacon window, starting at period 1500 of each ten seconds. Any lost period
drops that copy until the next window. A plan with no spare bit (four mono mixes in
`low_latency`, exactly 304 bits) cannot use it.

### 11. Measured and simulated results (from the sources)

- Host simulation with a simulated PHY (2026-09-10, codec and FEC definitions of that date),
  segmental SNR in dB on a reference track: at a raw bit error rate of 10^-3 the BCH modes kept
  38.2 (`standard`) and 36.6 (`range`) against 8.1 for detection only; at 3·10^-3, 27.9 and 32.0
  against 3.4. A pack holding the wrong key produced digital silence in every mode.
- A test injecting hits into parity bits in a detect-only mode: every hit cost the block and one
  re-arm block, as designed.
- Pack cost, 200 MHz Cortex-M33: keystream + tag for one 38-byte block, ChaCha20/Poly1305
  2 300 + 3 900 cycles, software AES-128 2 700 + 3 600, SHA-256 with the hash engine
  1 800 + 2 200. The full check (every mix's code, then the tag) is about 12 000 cycles.

## Variants and alternative embodiments

- **Codes.** In other embodiments the per-mix code is a shortened BCH over GF(2^5) to GF(2^10)
  with t = 1 to 6; a Reed-Solomon code over GF(2^4) or GF(2^8); a Hamming, extended Hamming or
  Golay code per group; a short LDPC or polar code; or a convolutional code terminated per block.
  The protected set may be the lowest band of each channel, the two lowest bands, the top 1-3 bits
  of every code, or every bit; several protection classes with different t may coexist in one
  block. One codeword may span all mixes instead of one per mix, or one per channel.
- **Detection.** 1 to 4 parity bits per group, interleaved parity, or a parity per band, in place
  of the two even/odd parity bits.
- **Tag.** 4 to 32 bits per block; computed by CMAC, GMAC, SipHash, HMAC-SHA256, KMAC, Poly1305,
  BLAKE2s or Ascon; over the protected bits only, over all bits, or over the descriptor and
  parity; placed first or last; sent masked or unmasked. The re-arm depth may be 1 (as described),
  2 or more consecutive passes, or may depend on the kind of failure.
- **Keystream.** AES-CTR with 128 or 256-bit keys, ChaCha8/12/20, Salsa20, SHA-256 or SHA-3 in
  counter mode, Ascon, or a hardware crypto engine; the nonce may combine salt, period, carrier id
  and direction; the salt may be a device id, a random value per session or a value per carrier.
- **Order of operations.** Tag before FEC (as described); or FEC over the ciphertext and tag over
  the ciphertext. The keystream may exclude the descriptor so that a receiver can read the plan
  before it has the key.
- **Plan changes.** A required run of 1 to 8 consecutive authenticated foreign blocks; plan announced only by the beacon; a descriptor of
  4 or 8 bits with a version field; a descriptor carrying side info for 1 to 8 mixes.
- **Control.** Beacon intervals of 0.1 to 5 s; beacon tags of 2 to 16 bytes; fingerprints of 16
  to 64 bits; chunk size equal to the smallest block or to the current block; control bits per
  block of 1 to 8; labels of 4 to 16 characters for 1 to 16 mixes; further control messages
  (frequency announcements, firmware version, pack configuration) carried the same way, always in
  the audio's own modulation.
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
  truncated blocks; a disarming block concealed (as described), faded in, or played at reduced
  gain.
- **Payload.** The same block protection, tag gating and re-arm rule applied to non-audio
  isochronous streams (talkback, telemetry, control, video), or to one mix per block instead of
  several.

## Keywords

unequal error protection; UEP; shortened BCH code; GF(2^7); GF(2^8); Berlekamp-Massey; Chien
search; sub-band ADPCM low band protection; truncated MAC; one-byte tag; keyed tag after FEC
correction; keystream; AES-CTR; ChaCha20; Poly1305; HMAC-SHA256; period-indexed nonce; salt;
re-arm; concealment gating; forged block rejection; plan mismatch; block descriptor; beacon; key
fingerprint; mix labels; control block in place of audio; in-band control bit; wireless in-ear
monitor; low-latency audio link; two consecutive passes; truncated tag; FEC before MAC check
