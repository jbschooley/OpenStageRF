---
title: "Multiple audio mixes time-multiplexed group by group on one shared carrier: fixed short blocks, a frameless constant-bit-rate codec, per-receiver decoding of one mix, and a multichannel-per-MHz mode"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Wireless in-ear monitoring (IEM) and other low-latency wireless audio links for live performance:
a stationary transmitter ("rack") sends monitor mixes to body-worn receivers ("packs"). The method
concerns how several independent audio mixes share one radio carrier, of any bandwidth, with an
end-to-end delay of about two milliseconds, and how each receiver extracts only its own mix.

## Background and problem

In the US UHF television bands (470-608 MHz) a single-channel wireless audio device may occupy
at most 200 kHz (47 CFR 74.861(e), 15.236). A wider emission is allowed only for a wireless
multichannel audio system (WMAS), which must have a mode that carries at least three audio
channels per MHz of its bandwidth. The incorporated standard (ETSI EN 300 422-1 V2.2.1, clause 3)
defines an audio channel as one monaural signal, so a stereo mix counts as two channels. Under
15.236 a WMAS of 1 MHz or less may radiate 50 mW EIRP and one wider than 1 MHz 100 mW EIRP; the
emission must meet the WMAS mask (0 dB within ±B/2, -40 dB at ±B/2 falling to -60 dB at ±B, -60 dB
out to ±2.5B).

Inexpensive single-chip transceivers with built-in constant-envelope modems (for example
frequency-shift keying at up to about 1 Mb/s) cannot fit a high-quality stereo stream into
200 kHz. A carrier of about 1 MHz that carries only one mix fails the three-channels-per-MHz test.
Packet radios also add delay: a codec that works in frames of several milliseconds, plus
per-packet preambles, puts the end-to-end delay well above the 1.5-2.5 ms that performers expect
from in-ear monitors.

A carrier of about 1.3 MHz that carries several mixes is, under these rules, a WMAS emission,
whatever kind of transceiver produces it.

The problem is to put several mixes on one carrier so that (a) the carrier qualifies as a WMAS
mode, (b) each receiver can pick out its own mix cheaply, and (c) no stage of the chain has to
wait for a codec frame or a long packet.

## Summary

Several audio mixes are time-multiplexed, group by group, into fixed short blocks on one shared
carrier. Bodypack receivers all receive the same carrier and each decodes only its own mix. Every
mix is coded by a frameless constant-bit-rate codec, so each mix's bits sit at fixed offsets and
no stage waits for a codec frame.

In the embodiment described, one transmitter drives one carrier in 4-level Gaussian frequency-shift keying (4-GFSK) at about
498 ksym/s (about 996 kb/s), in the transceiver's synchronous direct mode, so the host streams
bits continuously on the transceiver's data clock and no packet handler is in the path. Time on
the carrier is cut into fixed **blocks** of 333.3 µs, 3000 per second. Each block carries four
**groups** of four audio samples per channel (83.3 µs at 48 kHz) for every mix on the carrier.
Every mix's codec is **frameless**: it emits a constant number of bits for every group and needs
no lookahead. Within a block the mixes are interleaved **group-major**: a block descriptor, then
every mix's bits for group 0, then every mix's bits for group 1, and so on, then per-mix resync
fields, per-mix parity and a keyed tag. Because a group's bits for every mix land together and
each group has a fixed size, a receiver knows the bit offset of its own mix's group before the
block arrives and can decode it as soon as those bits are in.

The carrier carries two stereo mixes, four mono mixes, one stereo and two mono, one stereo or one
mono mix, selected by the transmitter. Two stereo or four mono mixes on a 1.3 MHz carrier are four
audio channels in 1.3 MHz, 3.08 per MHz, which is the qualifying WMAS mode. The transceiver is of
the single-carrier frequency-shift-keying class often used for narrowband links, but the carrier
it produces here is a wideband multichannel emission, and nothing in the method depends on the
carrier's width. A transmitter
chassis holds one or two such radios, each driving its own carrier, so the number of mixes scales
in steps of one carrier.

## General form of the method

1. A transmitter takes two or more audio mixes, each of one or more channels, sampled on one
   common sample clock.
2. It divides time into blocks of fixed length, each made of a fixed whole number of **groups**,
   a group being a fixed small number of consecutive samples of every channel (a fraction of a
   millisecond).
3. It codes each mix with a frameless codec that emits a constant number of bits for every group,
   uses no lookahead beyond the group, and keeps only state that the decoder can track from the
   bits already sent.
4. It builds each block's payload group-major: an optional block descriptor, then group 0 of every
   mix, then group 1 of every mix, and so on, then any fields computed over the whole block
   (resynchronisation fields, error-correction parity, an authentication tag). Every field's bit
   offset is a fixed function of the configuration (which codec and protection, which mixes).
5. It frames each block with a synchronisation pattern and a block counter and transmits the
   blocks back to back as one continuous stream on one shared carrier in a single-carrier
   modulation, with no per-block preamble or packet-handler gap, the host presenting the bits to
   the radio at the radio's bit clock (a transparent or direct data mode).
6. The block rate is locked to the audio sample rate by deriving the radio bit clock and the
   sample clock from one reference.
7. Each receiver tunes to the carrier, recovers block timing and the block counter, computes once
   the offsets of its own mix's groups, and decodes only those groups, each as soon as its bits
   have arrived, ignoring the other mixes.
8. The transmitter chooses the number and kind of mixes on the carrier (the layout) and announces
   it in the block descriptor; where a regulation sets a minimum number of audio channels per unit
   of bandwidth, at least one selectable layout meets it.
9. Capacity grows by adding further carriers of the same kind from the same transmitter, each an
   independent stream.

Each of the following is also disclosed on its own and in any combination:

- Time-multiplexing any number of independent audio mixes, group by group, inside fixed blocks
  of under a few milliseconds on one carrier that every receiver receives.
- Group-major ordering, so that each mix's group *k* is complete at a known time before the end
  of the block, for every mix.
- A receiver that computes its mix's group offsets once per configuration and decodes only its
  own mix's bits.
- A frameless codec with a constant bit count per group, used so that offsets are fixed and each
  group can be sent as soon as it is coded.
- Sending each group to the radio as soon as it is encoded, with the whole-block fields after the
  last group.
- Decoding each group as it is received, with a copy of the decoder state from the block's start
  that is restored if the block later fails its checks or a bit of the mix is corrected.
- Carrying the block stream as a continuous bitstream through a transceiver's direct or
  transparent data mode, with all framing done by the host.
- Locking the block rate to the sample rate through one clock reference at the transmitter, with
  each receiver trimming its own output clock to hold a fixed arrival-to-playout slack, so no
  clock information is sent.
- A compact header that carries a block counter as a short phase field plus a rotating piece of
  a longer base value, from which the receiver rebuilds the full counter.
- Choosing a layout of stereo and mono mixes so that audio channels per declared MHz meets a
  regulatory threshold, and refusing a configuration whose layouts all fail it.
- A mono mix coded at half the stereo rate, taking half a stereo mix's place.
- A receiver-side listen preference (stereo, left, right, or mono sum) so one stereo mix serves
  two listeners who each want a different mono feed, with nothing changed on air.
- Several such carriers side by side from one transmitter, each with its own block counter,
  keystream salt and layout, with the transmitter detecting at start-up how many radios are
  fitted.
- The same group-major multiplex carried as one broadcast burst on a multicarrier (for example
  OFDM) downlink that every receiver decodes, as described in a companion disclosure.

## Detailed description (one embodiment)

What follows is one embodiment; the numbers in it are examples of the general form above.

### 1. Carrier and modulation

| Parameter | Value in the described embodiment |
|---|---|
| Band | 470-608 MHz (UHF TV band); bench carrier at 470.000 MHz |
| Modulation | 4-GFSK, 2 bits per symbol |
| Symbol rate | 498 ksym/s nominal (996 kb/s); bench build 495.000 ksym/s (990 kb/s) |
| Deviation | inner 62.5 kHz, outer 187.5 kHz (modulation index 0.25) |
| Transmit filter | Gaussian, BT = 0.5 (declared bandwidth 1.3 MHz); BT = 0.4 is the alternative (1.2 MHz) |
| Declared bandwidth | 1.3 MHz; passes the WMAS mask in simulation at these settings |
| Transceiver | a single-chip sub-GHz FSK transceiver: the Si4463 (built and measured), or the EFR32FG23 in its synchronous direct mode (designed, not yet run); any transceiver with a transparent or direct data mode serves |
| Transceiver mode | synchronous direct mode: the chip outputs a bit clock, the host presents or reads one data bit per clock edge |
| Host interface | per transceiver, one data line (or separate data-in and data-out lines) and one bit-clock line; SPI for configuration |
| Host bit port | a programmable I/O state machine (or a flexible serial I/O block) shifting 32-bit words with DMA on the transceiver's clock |

Both 4-GFSK bits of a symbol are clocked through the single data pin, two clocks per symbol. On
the Si4463, raw 4-GFSK direct-mode reception was measured bit-exact
(100 % of PN9 captures, carrier offsets up to ±15 kHz) once the receiver's automatic frequency
control was set not to feed back into the synthesiser (AFC gain register written without its
PLL-feedback bit). With feedback enabled the four-level decisions on the data pin were wrong on
about a quarter of symbols.

On the EFR32FG23, synchronous direct mode puts data in, data out and the data clock on pins for
transmit and receive, so the same host bit port and block format apply unchanged. That
embodiment is a design: the vendor's radio configuration tool computes 4-GFSK at 1 Mb/s (modulation index 0.25-0.33, Carson bandwidth
0.875-1.0 MHz) and 4-GFSK at 2 Mb/s (Carson 1.6-1.75 MHz) as valid settings, but neither has been
run in direct mode on hardware. At 2 Mb/s the same group-major format carries four stereo or eight
mono mixes on one carrier, whose Carson bandwidth of 1.6-1.75 MHz is under the 2.67 MHz that
eight audio channels at three per MHz allow (estimate).

**One clock domain at the transmitter.** In synchronous direct mode the radio generates the bit
clock from its reference, so the audio sample clock and the radio reference are derived from one
oscillator (the audio PLL is steered to the radio, or both come from one TCXO). The block rate is
then locked to the sample rate. With 330-bit blocks at 495.000 ksym/s:

```
495 000 sym/s × 2 bit/sym / 330 bit/block = 3000 blocks/s
3000 blocks/s × 16 samples/block       = 48 000 samples/s exactly
```

**The receiver follows the air clock.** Each pack measures, against its own oscillator, how long
before its output deadline each block arrives (the "air-to-take" slack), and trims its own DAC
master clock (a fractional divider, or the codec chip's PLL) to hold that slack at a fixed
setpoint (315 µs in the bench build). Nothing about the clock is sent over the air.

### 2. Time structure

| Unit | Content | Duration |
|---|---|---|
| Sample | 24-bit PCM at 48 kHz | 20.8 µs |
| Group | 4 samples per channel | 83.3 µs |
| Block | 4 groups (16 samples per channel) of every mix | 333.3 µs |
| Blocks per second | | 3000 |

On air every block is one fixed-length frame:

```
| sync word 16 | header 8 | payload 38 bytes (304 bits) | guard 2 |   = 330 bits
```

- The sync word is 0x2DD4. The receiver hunts for it bit by bit, confirms it one block later,
  then reads blocks at the known spacing, tolerating 2 bit errors in a sync word and 20
  consecutive misses before it hunts again.
- The header byte carries the block's 32-bit **period** number without spending 32 bits: the high
  nibble is `period & 0xF`, the low nibble is nibble `period & 7` of the period's 8-block base
  `period & !7`. Eight consecutive blocks give the absolute period (2.7 ms after lock); after that
  the phase nibble tracks it through gaps of up to eight blocks, and every header re-checks one
  nibble of the base. The period indexes the keystream and the tag and drives the control
  schedule, so it must be absolute.
- The two guard bits are an alternating pattern that gives the bit-clock recovery a transition
  before each sync word. 330 bits is an even number, so a block is a whole number of symbols.
- The payload is always sent as 38 bytes; a shorter mode's block is padded.

### 3. Payload layout: group-major interleaving

```
desc(8) | g0: mix0 mix1 ... | g1: mix0 mix1 ... | g2: ... | g3: ... |
        resync mix0 mix1 ... | parity mix0 mix1 ... | tag(8) | (spare, in-band control bit)
```

- `desc` is the block descriptor: link-mode id (2 bits), layout id (2 bits), and 2 bits of codec
  side information for each of the first two mixes.
- Within one mix's group the bits that the forward error correction protects come first, then the
  rest; in the detect-only modes two parity bits for that group follow the group.
- Resync fields, block-code parity and the tag follow the last group, so a group is never held
  back by fields computed over the whole block.
- The tag is the last field because it is computed last.

Concrete offsets for the default mode (`standard`) with two stereo mixes. Each stereo group is
31 bits (14 protected + 17 other):

| Field | Mix 0 bits | Mix 1 bits |
|---|---|---|
| descriptor | 0-7 (shared) | |
| group 0 | 8-38 | 39-69 |
| group 1 | 70-100 | 101-131 |
| group 2 | 132-162 | 163-193 |
| group 3 | 194-224 | 225-255 |
| resync field (5 bits) | 256-260 | 261-265 |
| BCH parity (14 bits) | 266-279 | 280-293 |
| tag (8 bits, shared) | 294-301 | |
| spare | 302-303 | |

Four mono mixes in the same mode use 16-bit groups at offsets 8, 24, 40, 56 for group 0, then 72,
88, 104, 120 for group 1, and so on; their 7-bit parity fields sit at 264, 271, 278 and 285 and
the tag at 292-299.

A receiver interested in mix *m* computes, once per configuration, the start bit of each of its
four groups. In the group-major order its group 0 is complete a fixed number of bit times after
the block starts (in the bench measurement, 187-258 µs before the whole block has arrived), group
1 about 83 µs later, and so on.

### 4. Mixes and layouts

A **mix** is one programme for one or more listeners: stereo (two channels) or mono (one). A mono
mix uses a mono codec at half the stereo codec's bit rate, so a mono mix takes half a stereo slot.
The **layout** is the list of mixes on the carrier.

| Layout id | Layout | Audio channels |
|---|---|---|
| 0 | two stereo (default) | 4 |
| 1 | four mono | 4 |
| 2 | one stereo | 2 |
| 3 | one mono | 1 |

One stereo plus two mono mixes also fits every mode's 304-bit payload (301 bits in `standard`,
288 in `range`, 296 in `low_latency`, 294 in `direct`); it needs its own entry in the layout
table. Three stereo mixes do not fit any of the modes below.

Each pack also has a **listen** preference that changes nothing on air: for a stereo mix it plays
stereo, left only, right only, or (L+R)/2 in both ears. One stereo mix can therefore serve two
performers who each want a mono feed by picking opposite sides. On a mono mix the preference
collapses to mono and is not offered.

### 5. Link modes

A link mode pairs a codec with an error-protection scheme; the operator picks one per carrier.
Every mode fits two stereo or four mono mixes in the 38-byte payload. "On air" counts the 24-bit
sync+header, the descriptor, the tag and every mix's codec bits, resync bits and parity
(3000 blocks/s); the 2 guard bits are extra.

| Mode (id) | Stereo codec | Mono codec | Protection | On air, 2 stereo | On air, 4 mono | Codec delay | Modelled latency |
|---|---|---|---|---:|---:|---:|---:|
| `standard` (0, default) | sub-band ADPCM 372 kb/s + 5-bit resync per block | sub-band 192 kb/s | BCH t=2 over GF(2^7) on descriptor, tag and both channels' lowest-band codes (mono: t=1) | 978 kb/s | 972 kb/s | 0.54 ms | 1.61 ms |
| `low_latency` (1) | sub-band 384 kb/s, 8-tap filter bank | sub-band 192 kb/s, 8-tap | 2 parity bits per group per mix, detect only | 936 kb/s | 984 kb/s | 0.375 ms | 1.11 ms |
| `direct` (2) | full-band ADPCM 384 kb/s | full-band 192 kb/s | BCH t=1 over GF(2^8) on every bit (mono: GF(2^7)) | 936 kb/s | 972 kb/s | 0 | 1.07 ms |
| `range` (3) | sub-band 324 kb/s | sub-band 168 kb/s | BCH t=3 over GF(2^8) on every bit (mono: t=2 over GF(2^7)) | 912 kb/s | 960 kb/s | 0.875 ms | 1.94 ms |

The modelled latency is a design budget, not a measurement: ADC 0.2 ms + one group 0.083 ms +
codec delay + serialisation and air 0.15 ms + FEC wait (one block, 0.333 ms, in the three modes
that correct) + receive jitter 0.1 ms + DAC 0.2 ms.

### 6. Why the codec must be frameless

The codec on this link emits a constant number of bits per 4-sample group: 31 bits for the
`standard` stereo codec, 32 for 384 kb/s, 27 for 324 kb/s, 16 for the 192 kb/s mono codecs and 14
for 168 kb/s. It keeps no frame, bit reservoir or lookahead; all adaptive state (step sizes,
predictors, the stereo domain) is backward-adaptive, derived at both ends from what has already
been coded. This is what allows:

1. **Fixed offsets.** Every group of every mix has a fixed size, so the layout of section 3 is a
   pure function of (mode, layout), computed once.
2. **Send as produced.** The transmitter is arranged to encode one group (estimated at about
   25 µs of CPU time), XOR its keystream slice and write its bits to the radio port immediately;
   the parity and tag follow the last group.
3. **Decode as received.** The receiver is arranged to hand each group of its mix to the decoder
   as soon as its bits are in, keeping a copy of the decoder state from the start of the block. When the whole
   block has been checked: if nothing changed, the copy is dropped; if a bit of its mix was
   corrected, the copy is restored and the groups re-decoded for state; if the block failed, the
   copy is restored and the block concealed for state. (Built and bit-exact in host simulation;
   on the bench it has not yet shortened the measured delay.)

### 7. Transmitter procedure

```
for each period p (3000 per second):
    if p is a control period:                     # see "Control" below
        payload = next control chunk, padded to the plan's length
    else:
        for each mix m: side[m] = encoder[m].side_info()      # stereo domain as the block starts
                        resync[m] = encoder[m].resync_field(p)
        w = begin_block(p, side, resync)          # keystream for p computed once here
        for g in 0..4:
            bits[m] = encoder[m].encode(4 samples of mix m)  # constant length per mix
            put_group(w, g, bits)                 # place at fixed offsets, XOR keystream,
                                                  # bytes up to the next group are final
        finish_block(w)                           # tag over plaintext, BCH parity, keystream rest
    frame = sync | header_byte(p) | payload(38 bytes) | guard
    write frame bits to the radio's direct-mode data port (DMA paced by the radio's bit clock)
```

### 8. Receiver procedure (one mix)

```
deframe: find sync, recover period p, deliver the payload (or partial payload as it arrives)
unmask the payload with keystream(p)
as each of my groups becomes complete: decode it (decoder state copied at block start)
at block end:
    correct every mix's BCH codeword (the tag covers every mix's protected bits)
    check the tag; apply the re-arm rule; on failure restore the state copy and conceal
    apply the descriptor's side info for my mix, the resync field, and decode my groups
```

The keyed tag, the forward error correction and the re-arm rule are described in a separate
disclosure of the block format. A pack never decodes the other mixes' groups.

### 9. The multichannel-per-MHz arithmetic

This section is one regulatory embodiment (US rules for the UHF TV band). The qualifying mode is
the one with the most audio channels per declared MHz:

| Layout on one carrier | Audio channels (ETSI: one per mono signal) | Declared bandwidth | Channels per MHz | Qualifies (≥ 3) |
|---|---:|---:|---:|---|
| two stereo | 4 | 1.3 MHz | 3.08 | yes |
| two stereo, BT 0.4 | 4 | 1.2 MHz | 3.33 | yes |
| four mono | 4 | 1.3 MHz | 3.08 | yes, even if a stereo mix were counted as one channel |
| two stereo, stereo counted as one channel | 2 | 1.3 MHz | 1.54 | no |
| one stereo on a 0.9 MHz reduced-rate carrier | 2 | 0.9 MHz | 2.2 | no (allowed only as a further mode of a system that has a qualifying mode) |
| one stereo on the 1.3 MHz carrier | 2 | 1.3 MHz | 1.54 | no; bench configuration only |

The rule reduces to "no more than 0.67 MHz of declared bandwidth per stereo mix" in the
qualifying mode. Declaring the dual carrier above 1 MHz (1.3 MHz) also doubles the permitted EIRP
from 50 to 100 mW. The build tooling is arranged to refuse a shipping configuration whose mode set lacks a
qualifying layout. Four mono mixes are kept as the layout that qualifies under the strictest
reading of "audio channel".

Occupied bandwidth of 4-GFSK is roughly the symbol rate plus twice the outer deviation; at a
constant modulation index both scale with the symbol rate, so the reduced-rate carrier (one stereo mix,
330 ksym/s = 660 kb/s, 220-bit blocks with 24 payload bytes and 4 guard bits, inner deviation
41.25 kHz) is about 0.9 MHz. In a 6 MHz TV channel the design places three dual carriers at
1.5 MHz spacing or six reduced-rate carriers at 1 MHz spacing (estimates, not measured).

### 10. Several carriers side by side from one transmitter

The transmitter chassis has two radio-module slots. Each radio module is one transceiver driving
one carrier with the format above, so:

| Radios fitted | Carriers | Mixes |
|---:|---:|---|
| 1 | 1 | 2 stereo, or 4 mono, or 1 stereo + 2 mono |
| 2 | 2 | 4 stereo, or 8 mono, or mixtures per carrier |

- The modules carry an identification memory; the host reads which slots are populated at boot
  and scales its mix count to them.
- Each carrier is a self-contained stream: its own frequency, period counter, salt (so the two
  carriers never share keystream), block plan and beacon. A beacon describes only its own
  carrier's mode and layout.
- A pack tunes to one carrier and decodes one mix on it.
- Encoding cost on the transmitter CPU was measured at about 63 % of a 600 MHz Cortex-M7 for four
  stereo encodes, so two carriers of two stereo mixes fit one such CPU.

### 11. Measured results (bench, as stated in the sources)

- Rack-to-pack latency, `standard` mode, two stereo mixes on one carrier, USB-audio bridges at
  both ends and no analog converters: **1.89 ± 0.11 ms** (10 paired chirp runs against a
  straight-wire reference, 2026-10-05). `direct` mode on 2026-10-01 measured 2.25 ms (median of 40
  runs) on an earlier build.
- Per stage on the bench (2026-10-01): transmitter, last sample of a block to its first bit into
  the radio 0.36 ms; block on air 0.33 ms; receiver, last bit off the radio to the audio task
  0.07 ms; audio task to first sample at the DAC 0.73 ms.
- 44-minute soak runs with the transmitter's built-in tone: 0 missed, late or stalled blocks in
  steady state in `standard` and `direct`.

## Variants and alternative embodiments

- **Carrier bandwidth.** In other embodiments the shared carrier has any occupied or declared
  bandwidth from about 200 kHz (for example one or two low-rate mixes under a single-channel
  200 kHz limit, or with a higher-order modulation) through 0.6, 0.9, 1.2, 1.3, 2, 2.67 and 4 MHz
  up to a whole 6 MHz or 8 MHz television channel or more. Nothing in the method requires a
  narrowband carrier; the width sets only how many mixes fit.
- **Modulation.** Any single-carrier modulation: 2-FSK, 4-FSK, 8-FSK, 2-GFSK, 4-GFSK, 8-GFSK,
  MSK or GMSK, BPSK, QPSK, OQPSK, π/4-DQPSK, 8PSK, APSK, or 16- to 256-QAM with a linear modem;
  symbol rates from about 50 ksym/s to several Msym/s (for example 100 ksym/s, 330 ksym/s,
  500 ksym/s, 1 Msym/s, 2.5 Msym/s, 5 Msym/s); modulation index 0.2-1.0; Gaussian or
  root-raised-cosine shaping with BT or roll-off 0.2-1.0.
- **Several carriers side by side.** One transmitter drives 1 to 16 (or more) such carriers at
  once, adjacent or spaced (for example three 1.3 MHz carriers at 1.5 MHz spacing, or six 0.9 MHz
  carriers at 1 MHz spacing, in one 6 MHz channel), each a self-contained stream with its own
  counter, salt and layout; the carriers may come from separate transceivers, or from one
  wideband transmitter that synthesises several single-carrier signals digitally.
- **Multicarrier downlink.** The same group-major payload rides as one broadcast burst on a
  multicarrier (for example OFDM) downlink that every receiver decodes in full, each receiver then
  taking its own mix's groups from the payload, as described in a companion disclosure.
- **Bands.** 470-608, 614-698, 174-216, 902-928 or 941-960 MHz, 1.35-1.53 or 1.8-1.9 GHz,
  2.4 or 5.8 GHz, or any other band.
- **Radio.** The Si4463 and the EFR32FG23 (synchronous direct mode) are examples; in other
  embodiments any transceiver with a transparent or direct data mode, synchronous or asynchronous;
  a packet mode used with an infinite or very long packet; or an I/Q interface with a software,
  DSP or FPGA modem (for example other Si446x, EFR32 or CC1xxx-class parts, AT86RF215-class or
  AD936x-class front ends). The host bit port may be a programmable I/O state machine, a flexible
  serial I/O block, a synchronous serial port, an SPI slave, an I2S/TDM lane, or an FPGA.
- **Block and group sizes.** Groups of 1 to 32 samples (for example 2, 4, 8 or 16); 1 to 32 groups
  per block; block periods from about 50 µs to 5 ms; sample rates from 16 to 192 kHz (for example
  32, 44.1, 48, 88.2 or 96 kHz); 16- to 32-bit samples. Payloads of 8 to 1 024 bytes; guard of 0 to
  32 bits; sync words of 8 to 64 bits with 0 to 6 errors tolerated; hunt, confirm and loss counts
  of 1 to 100 blocks.
- **Number and kind of mixes.** One to 64 mixes per carrier; any mixture of mono, stereo and
  multichannel (for example 5.1 or ambisonic) mixes; talkback, click or cue channels as further
  mixes; mixes of unequal bit rate and unequal protection on the same carrier; a layout table of
  1 to 8 bits, or a layout announced only in a control message.
- **Order within the block.** Group-major as described; mix-major for receivers that decode whole
  blocks; protected bits of every mix first then the rest (an earlier embodiment); parity or tags
  after each group instead of after the last; groups of different mixes interleaved at bit,
  symbol or byte granularity.
- **Codec.** Any codec with a constant number of bits per group: sub-band ADPCM with 2 to 32
  bands, full-band ADPCM, IMA ADPCM, µ-law or A-law PCM, near-instantaneous companding, low-delay
  transform codecs with a fixed bit budget per group, or uncompressed PCM where the air rate
  allows (for example a linear modem in 0.67 MHz carrying 16-bit stereo PCM).
- **Rates.** Codec rates from about 64 to 1 536 kb/s per stereo mix (half for mono); air rates
  from about 100 kb/s to tens of Mb/s.
- **Regulatory embodiments.** The channels-per-MHz test of section 9 is one example; in other
  embodiments any threshold (for example 2, 3 or 4 channels per MHz), any definition of an audio
  channel (one per mono signal, or one per programme), any power class tied to bandwidth, and a
  configuration check that enforces whichever rule applies.
- **Period numbering.** A full sequence number of 8 to 64 bits in each header; a phase counter of
  2 to 8 bits plus a rotating base field of 2 to 16 bits; the period implied by a timeslot counter
  of a superframe.
- **Clocking.** The sample clock derived from the radio's crystal, the radio's reference derived
  from the audio clock, or both from a third oscillator; at the receiver an asynchronous sample
  rate converter, or a trimmed DAC clock with any slack setpoint from about 50 µs to 2 ms.
- **Transmitter build.** One to sixteen radios per chassis, on pluggable modules (M.2,
  castellated, edge-card) or fixed; identification by a memory on each module, by a strap, or by
  probing the radio.
- **Receivers.** One or two receive radios per pack (diversity), a pack that decodes two or more
  mixes (for example its own mix plus talkback), or a fixed receiver feeding a recorder.

## Keywords

wireless in-ear monitor; IEM; WMAS; wireless multichannel audio system; audio channels per MHz;
shared carrier; single-carrier modulation; 4-GFSK; GFSK; MSK; PSK; QAM; multiple carriers;
transparent mode; direct mode; synchronous serial bitstream; time-division multiplexing of audio mixes;
group-major interleaving; frameless codec; constant bits per group; sub-band ADPCM; low latency;
333 microsecond block; 3000 blocks per second; 47 CFR 15.236; 74.861; ETSI EN 300 422-1; UHF TV
band; stereo mix; mono mix; layout descriptor; listen mode; period counter; sync word
