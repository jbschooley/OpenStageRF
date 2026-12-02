---
title: "Receive-only frequency follow for a wireless audio link: an untimed authenticated retune field, carrier-loss-triggered retune of all receivers together, own-history re-acquisition and a keyed sweep"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Wireless audio links in which one fixed transmitter (here a rack-mounted in-ear-monitor
transmitter, "the rack") sends a continuous digital audio stream on one carrier to any number of
battery-powered, receive-only bodypacks ("packs"), and the operator may move the carrier to a
different frequency during use. The methods concern how the packs follow such a move, how a pack
that missed it finds its transmitter again, and how a pack is introduced to its transmitter in
the first place, all without any radio transmission from the pack.

## Background and problem

A wireless in-ear-monitor system works in shared spectrum (in the United States, the 470-608 MHz
television band). Interference appears during a show and the operator must move the carrier. In
a receive-only system the packs cannot be told individually and cannot acknowledge, so each pack
must work out for itself that the carrier is moving, where it is going, and when to go. A pack
that was switched off or out of range during the move must later find the carrier on its own,
and must not lock onto a neighbouring system's transmitter, which uses the same modulation and
frame format on another channel.

Simple approaches have drawbacks. Announcing the switch instant or a countdown in the
announcement ties the receivers to a timer that the transmitter must honour exactly. Moving the
pack as soon as it hears the announcement leaves it in silence until the transmitter moves.
Sweeping the whole band with no priority order takes minutes. Accepting the first carrier that
decodes may lock the pack to the wrong system.

## Summary

1. The operator chooses the new frequency. The rack keeps transmitting the full audio stream on
   the old carrier for a hold time that is a rack-local setting and is never transmitted.
2. During the hold, the rack's normal periodic beacon, at its normal rate and authenticated with
   its normal keyed tag, carries a retune field containing only the new frequency and the
   system's key fingerprint. It carries no switch time, delay, countdown, remaining-beacon count
   or list of channels.
3. A pack acts only on a beacon whose tag verifies under its stored key and whose fingerprint is
   its own. It stores the new frequency as pending (in RAM and in non-volatile memory), keeps
   playing the old carrier, and moves only when the old carrier is lost. It then retunes all of
   its radios together to the pending frequency. It never transmits.
4. Re-acquisition after power-on, loss of signal or a missed retune tries, in order: the pending
   frequency, the last channel, the pack's own history of channels on which it has itself
   received a verified beacon (cleared on re-pairing), and finally a full sweep of the tuning
   range in carrier-width steps.
5. At every step a sweeping pack accepts only a beacon whose authenticated 24-bit key
   fingerprint is its own, so neighbouring systems are skipped.
6. First contact is made over an infrared link from rack to pack carrying the channel, the key
   fingerprint and the pairing salt, at a rate above 9600 baud. The pack holds exactly one
   pairing and overwrites it at the next pairing.

## General form of the method

A transmitter sends a continuous digital stream on one carrier to one or more receivers that do
not transmit. The transmitter periodically sends an identification message carrying a short
fingerprint of its system key and a keyed authentication tag that depends on a non-repeating
counter (for example the block or period number). The method is:

1. When the carrier is to move, the transmitter keeps sending the full stream on the old frequency
   for a hold time that is set at the transmitter and is never transmitted.
2. During the hold time, the identification messages, at their normal rate and covered by their
   normal keyed tag, carry a retune field that contains the new frequency (and optionally the key
   fingerprint of the system that is to follow) and nothing about when the switch happens.
3. At the end of the hold time the transmitter moves to the new frequency.
4. A receiver accepts a retune field only from a message whose fingerprint is its own and whose
   tag verifies under its key. It stores the new frequency as pending, in memory that survives
   power-off, and keeps receiving the old carrier.
5. The receiver moves only when it observes for itself that the old carrier is lost. It then tunes
   every one of its receive chains together to the pending frequency and waits for a verified
   identification message there.
6. When the receiver has no lock (at power-on, after a loss with no pending frequency, or when the
   pending frequency yields nothing), it tries candidate frequencies in a fixed order: the pending
   frequency; the last frequency it used; the frequencies on which it has itself previously
   received a verified message of its own system (its own history, learned locally, cleared on
   re-pairing); and finally a sweep of its tuning range in steps of about one carrier width.
7. At every candidate the receiver first applies a cheap gate (signal strength and/or demodulator
   sync) and only then listens for one message interval; it accepts a carrier only if a message
   with its own fingerprint and a verifying tag is received.
8. First contact uses a short-range out-of-band link (for example infrared) from transmitter to
   receiver that carries the channel, the key fingerprint and the salt; the receiver holds one
   pairing and overwrites it at the next pairing.

Each of the following is also disclosed on its own and in any combination:

- A retune announcement that carries the new frequency and no switch time, delay, countdown or
  remaining-message count, with the hold time known only to the transmitter.
- Sending the retune announcement inside the normal periodic, authenticated identification
  message, at the normal rate and in the carrier's own modulation.
- Keeping the full audio stream on the old carrier for the whole hold time, so that receivers that
  have heard the announcement keep playing.
- Triggering the receiver's move by its own detection of carrier loss rather than by a timer or a
  count carried in the message.
- Retuning all receive chains of a diversity receiver together to the same new frequency.
- Storing a pending new frequency in non-volatile memory, so that a receiver switched off during
  the hold goes to the new frequency first when switched on.
- A receive-only follow: the receiver never acknowledges, relays or reports a retune.
- A re-acquisition order of pending frequency, last frequency, own locally learned history, then a
  full sweep.
- A history of frequencies made only of channels on which the receiver itself received a verified
  message of its own system, cleared on re-pairing, never received from the transmitter.
- A keyed sweep: accepting a carrier only when its identification message carries the receiver's
  own key fingerprint and its keyed tag verifies, so that neighbouring systems with the same
  modulation and format are skipped without decoding their audio.
- Gating each sweep position on signal strength and/or sync before listening for a full message
  interval.
- A one-pairing receiver: one stored pairing, overwritten by the next pairing, which also clears
  the history.
- First contact over a one-way short-range optical link carrying channel, key fingerprint and salt.

## Detailed description of one embodiment

### System and existing frame structure

The rack transmits one carrier. In the embodiment, the carrier is a continuous 4-GFSK bit stream
of about 1.3 MHz declared bandwidth that carries up to four mixes. Air time is divided into fixed
blocks of 333 µs (16 audio samples at 48 kHz); a period counter numbers the blocks. Every block
carries a one-byte keyed tag. A pack has two complete receivers on the same frequency (receive
diversity) and an audio output. It has no transmitter.

All rack-to-pack signalling uses the audio carrier itself. There is no second control radio, no
pilot tone and no control channel in a different modulation.

### The beacon (existing)

The beacon is how a pack identifies its rack, selects the key and learns the stream parameters.
Its current format (version 2) is 14 bytes:

| Byte(s) | Field | Content |
|---|---|---|
| 0 | magic | `0xC7` |
| 1 | version | `2` |
| 2-4 | fingerprint | 24-bit key fingerprint, big-endian |
| 5-8 | salt | 32-bit transmitter salt (device id), big-endian |
| 9 | mode/layout/crypto | bits 0-3 link-mode id, bits 4-5 layout id, bits 6-7 stream construction |
| 10-13 | tag | 4-byte keyed tag over bytes 0-9 for the beacon's period |

The key fingerprint is the low 24 bits of SHA-256 over a cipher identifier byte followed by the
32-byte system key. The tag is the first four bytes of the stream's MAC block for the beacon's
period, under a MAC key derived from the system key and the transmitter salt. The default
construction is ChaCha20 with a Poly1305 tag under a per-period one-time key; AES-128 (CTR and
CBC-MAC) and SHA-256 (counter mode and HMAC) constructions are alternatives. The period number
enters the tag input, so a recorded beacon does not verify at another period.

The beacon is sent at a fixed rate. In one embodiment it occupies control periods in place of
audio, once per second (every 3000 blocks), cut into 11-byte chunks in consecutive periods. In
the gapless-carrier embodiment, every block carries one control bit outside its audio, and the
beacon's 112 bits occupy periods 0-111 of every 300 (one beacon every 100 ms). The rate is the
same in normal operation and during a retune hold.

A pack verifies a beacon by looking up the fingerprint among the key or keys it holds, building
the stream key from that key and the beacon's salt, and checking the 4-byte tag for the beacon's
period. Only then does it adopt the salt, mode and layout.

### Rack: operator-initiated retune

1. The operator sets the new frequency on the rack (front panel, or the host configuration
   software over Ethernet or USB). The rack does not pick the frequency itself.
2. The rack keeps transmitting the full audio stream on the old frequency for a hold period
   `H`. `H` is a rack-local constant or setting (3 s in the design) and is never transmitted.
3. Every beacon sent during `H` carries a retune field: `{new_frequency, key_fingerprint}`. The
   field lies inside the bytes covered by the beacon's tag. The field carries nothing else.
4. At the end of `H` the rack stops on the old frequency and starts the stream on the new one.
   Beacons on the new carrier have no retune field. Nothing more is sent on the old frequency.
5. The moment of the switch is not chosen from the audio content (the rack does not wait for a
   pause in the programme).
6. A rack with two carriers treats each one independently: a retune of one carrier does not
   change how the other is driven.

The beacon format above has no retune field yet; the following is one arrangement that fits it.
A retune beacon uses a new version number and appends the field before the tag:

| Byte(s) | Field | Content |
|---|---|---|
| 0-9 | as above | magic, version, fingerprint, salt, mode/layout/crypto |
| 10-12 | new frequency | e.g. carrier centre in units of the channel raster, or kHz |
| 13-15 | retune fingerprint | the 24-bit key fingerprint of the system that is to follow |
| last 4 | tag | 4-byte keyed tag over all preceding bytes |

A pack built for the plain beacon reports a beacon of an unknown version and ignores it, rather
than failing its tag silently.

```
rack, on operator retune(f_new):
    retune_field := {f_new, fingerprint(system_key)}
    t_end := now + H                 # H stays inside the rack
    while now < t_end:
        transmit audio on f_old; beacons at the normal rate carry retune_field
    tune radio to f_new
    retune_field := none
    transmit audio on f_new; beacons without retune_field
```

### Pack: acting on a retune beacon

```
on beacon b (on the current carrier):
    if b.fingerprint != my_fingerprint: ignore
    if !verify_tag(b, my_key, b.period): ignore
    if b has retune_field and b.retune_fingerprint == my_fingerprint:
        pending_frequency := b.new_frequency
        store pending_frequency in RAM and in flash
    # keep playing the current carrier

on loss of the current carrier:
    # both radios have lost block sync for longer than the concealment window
    if pending_frequency is set:
        tune radio A and radio B to pending_frequency      # together
        wait for a verified beacon with my fingerprint, up to a timeout
        if found:
            last_known := pending_frequency
            push last_known onto own_history (newest first)
            clear pending_frequency
            resume playback
            return
    enter re-acquisition
```

The trigger to move is the loss of the old carrier, which the pack observes itself. It is not a
timer or a count carried in the message. Because the rack keeps the full audio stream on the old
carrier during `H`, the pack plays without a gap until the carrier ends. The gap it hears is
only the time from the end of the old carrier to its first verified beacon on the new one (one
beacon interval plus the tuning and settling time of the radios).

The pending frequency is kept in non-volatile memory, so a pack that is switched off during the
hold still goes to the new frequency first when it is switched on.

Both radios of a two-radio pack always tune to the same frequency at the same time. The pack
never transmits anything: no acknowledgement, no relay of the retune, no report.

### Re-acquisition order

Re-acquisition runs at power-on, after the old carrier is lost with no pending frequency, and
when a pending frequency yields no verified beacon within its timeout.

| Step | Candidates | Time spent per candidate |
|---|---|---|
| 1 | `pending_frequency`, if set | one beacon interval plus margin |
| 2 | `last_known` | one beacon interval plus margin |
| 3 | `own_history`, newest first (a few entries) | gate, then up to one beacon interval plus margin |
| 4 | full sweep of the tuning range, on the rack's channel raster in carrier-width steps | gate, then up to one beacon interval plus margin |

`own_history` holds channels on which this pack itself received a verified beacon of its own
system. It is learned locally and is never received from the rack. It is cleared when the pack
is paired again.

The full sweep covers the radio's tuning range in steps of one carrier width. With a 1.3 MHz
carrier over 470-663 MHz this is about 150 positions. At each position both radios are tuned to
the same frequency. A position is first gated on received signal strength and on the
demodulator finding the stream's sync; only a position that passes is held for up to one beacon
interval plus margin, about 1.1 s for a once-per-second beacon. The plan estimates 1-2 s per
position that passes the gate (untimed). A position with no energy costs only the gate time;
the unit's existing scan takes three RSSI readings per channel after a 400 µs settling time,
about 1 ms per channel.

### Keyed acceptance

At every step of re-acquisition, and during the follow itself, a beacon is accepted only if:

1. its magic and version are those of a beacon;
2. its 24-bit fingerprint equals the fingerprint of the pack's paired key;
3. its 4-byte tag verifies under that key, the beacon's salt and the beacon's period.

A neighbouring system's beacon fails test 2 and the pack moves on without decoding audio from
it. A forged beacon carrying the right fingerprint fails test 3 except with probability 2^-32.
Because the rack's beacon already identifies its system, the keyed sweep needs nothing new from
the rack.

On acceptance the pack adopts the salt, mode and layout, commits the channel as `last_known`
and pushes it onto `own_history`.

```
reacquire():
    for f in [pending_frequency, last_known] (if set):
        if listen(f, T_beacon + margin) yields accepted beacon: commit(f); return
    for f in own_history (newest first):
        if gate(f) and listen(f, T_beacon + margin) yields accepted beacon: commit(f); return
    loop:
        for f in raster(f_low, f_high, step = carrier_width):
            if gate(f) and listen(f, T_beacon + margin) yields accepted beacon: commit(f); return

gate(f):     tune both radios to f; settle; RSSI above floor and sync found
accepted(b): magic/version ok and b.fingerprint == mine and tag verifies
commit(f):   last_known := f; push f to own_history; clear pending_frequency
```

### First contact over infrared

Pairing a new pack, or moving a pack to another rack, uses an infrared link from rack to pack.
The rack has an IR LED on its front panel; the pack has an IR receiver behind a window in its
case. The rack sends one blast of about one second carrying:

| Item | Content |
|---|---|
| channel | the rack's current carrier frequency |
| key fingerprint | the 24-bit fingerprint of the system key |
| pairing salt | the salt the stream key is built with |

The IR link runs at a rate above 9600 baud, for example IrDA SIR at 115.2 kbaud. The pack holds
exactly one pairing. A new pairing overwrites the old one and clears `own_history`. The pack has
no list of several racks, no menu for choosing among stored systems and no lock mode. After
pairing, the pack tunes both radios to the received channel and waits for an accepted beacon.

The sources do not say how the 32-byte system key reaches the pack. The key store and
fingerprint scheme are those of the existing system: the fingerprint names a key the pack
holds.

### Status

The beacon, the keyed tag, the fingerprint and the manual channel and scan functions are built.
The retune field, the pack's follow behaviour, the re-acquisition order, the keyed sweep and the
IR link are a design and have not been built or measured.

## Variants and alternative embodiments

- **Hold time.** In other embodiments `H` is any rack-local value, for example 1-10 s, chosen to
  cover at least two or three beacon intervals. It may be a fixed constant or an operator
  setting. It is never transmitted.
- **Retune field encoding.** In other embodiments the new frequency is sent as a channel number
  on a band plan, as an offset from the current frequency, or in Hz, kHz or raster units of any
  width. The fingerprint in the field may be omitted when the beacon's own fingerprint is taken
  to apply, or may be a longer or shorter hash (16-64 bits) of the key. The field may sit in a
  separate authenticated control block on the same carrier instead of the beacon, provided it
  is sent at the beacon's normal rate and in the carrier's own modulation.
- **Tag constructions.** In other embodiments the beacon tag is HMAC-SHA-256, AES-CMAC, Poly1305,
  GMAC, a truncated AEAD tag or any keyed MAC, truncated to 2-16 bytes, with the period number
  or another non-repeating counter in its input.
- **Beacon rate.** In other embodiments the beacon is sent every 10 ms to 5 s, in control
  periods or as in-band bits spread over audio blocks; whatever the rate, it is the same during a
  hold as at other times.
- **Carrier-loss detection.** In other embodiments the old carrier is judged lost when no block
  passes its tag for a time between a few blocks and a few seconds, when RSSI falls below a
  floor, when the demodulator loses sync, or on a combination of these, applied to every radio
  of the pack together.
- **Timeouts.** In other embodiments the listen time per candidate is one to three beacon
  intervals plus a margin of 5-50 %; the gate settling time is 50 µs to 5 ms with 1 to 16
  signal-strength readings per position; the wait on the pending frequency after a carrier loss
  is one to ten beacon intervals before re-acquisition starts.
- **Simpler pack behaviour.** In another embodiment the pack retunes as soon as it has verified
  a retune beacon and waits on the new frequency. This is simpler but adds up to `H` of silence.
- **Pending frequency storage.** In other embodiments the pending frequency is held in RAM only,
  in battery-backed RAM, EEPROM or flash, and expires after a pack-local time.
- **History.** In other embodiments `own_history` holds 1-32 entries, ordered by recency, by
  count of verified beacons, or by both, and survives power-off in non-volatile memory. It is
  always learned by the pack and cleared on re-pairing.
- **Sweep.** In other embodiments the sweep runs over 470-608 MHz, 470-663 MHz, 518-608 MHz, any
  UHF or VHF band or any band the radio can tune, in steps of the carrier width, of a fixed
  raster (25 kHz to 8 MHz) or of the band plan's channels. It may start at either band edge or
  at the last channel and work outward. The gate may use RSSI only, sync only, a preamble
  detector, or a correlation against the sync word. A pack with one radio tunes that radio; a
  pack with more radios tunes all of them to the same frequency at each step. The sweep repeats
  until a beacon is accepted, or stops after a number of passes and shows "no signal".
- **Carriers and modulation.** In other embodiments the carrier is 2-GFSK, 4-GFSK, 8-FSK, MSK,
  OQPSK or single-carrier QAM, with control and audio in the same modulation, of any bandwidth from 25 kHz to 8 MHz, carrying 1-16 mixes; the radio is any
  transceiver or receiver chip (for example a Si4463, an EFR32FG23 or an FPGA modem).
- **Packs.** In other embodiments the pack has one, two or more receivers, all tuned to the same
  frequency, and is an in-ear monitor, a camera-mounted receiver, an assistive-listening
  receiver or a wireless speaker.
- **First contact.** In other embodiments the IR link runs at 19.2 kbaud to 16 Mbaud (IrDA SIR,
  MIR or FIR, or a modulated-carrier link), is a short-range wired contact, a USB connection, an
  NFC field or an optical link of any wavelength. The payload may also carry the key itself, the
  key encrypted under a factory key, a key-agreement message, the link mode and layout, or a
  band plan identifier. In every case the pack holds one pairing.
- **Key store.** In other embodiments the fingerprint is computed with any hash (SHA-256,
  SHA-3, BLAKE2, a CMAC of a constant) truncated to 16-64 bits.

Alternatives not used in this design: a switch time, delay, gap length, countdown or
remaining-beacon count in the retune announcement; a list of alternate channels broadcast by the
rack; a faster beacon rate during the hold; beacons on the old channel after the switch pointing
to the new one; acknowledgements, relays or reports from the pack; any command from the pack to
the rack; a separate control radio or control channel; pack radios on different frequencies;
switching timed to pauses in the audio; automatic choice of the new frequency by the rack.

## Keywords

frequency follow; channel change; retune announcement; beacon; authenticated beacon; keyed tag;
key fingerprint; receive-only receiver; bodypack; in-ear monitor; wireless audio; carrier loss;
re-acquisition; channel history; band sweep; channel scan; keyed scan; infrared pairing; IrDA;
UHF; 470-608 MHz; diversity receiver; ChaCha20; Poly1305; SHA-256
