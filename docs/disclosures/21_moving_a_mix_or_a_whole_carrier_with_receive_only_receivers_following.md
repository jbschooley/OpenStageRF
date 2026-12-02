---
title: "Moving one audio mix to another carrier, or a whole carrier to another frequency, with receive-only receivers following: untimed authenticated announcements in a fixed in-band window, a transmitter-local hold, break-before-make, receivers that follow their own mix by a stable id, and one system key with a salt per carrier that holds each receiver to its own transmitter"
author: "Anonymous"
date: "2026-10-16"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Wireless audio systems in which one rack-mounted transmitter unit ("the rack") drives two or more
radio carriers, each a continuous digital stream carrying several audio mixes, to battery-powered,
receive-only receivers ("packs"), each of which plays one mix. The methods concern two operator
actions during use: moving the whole carrier of one radio to a new frequency, and moving one mix
from one of the rack's carriers to another. In both, the packs that should follow do so without
transmitting anything, without a switch time being sent, and without ever being drawn by
themselves onto another of the rack's carriers.

## Background and problem

An in-ear-monitor rack with two radios carries, for example, two stereo mixes on each of two
carriers. During a show the operator may need to move a carrier (interference has appeared on its
frequency) or rebalance the mixes (move the keyboard player's mix from carrier A to carrier B,
for example to free a position on A). Packs cannot
acknowledge anything. A pack on a moved carrier must find out for itself where the carrier has
gone and when to go. A pack whose mix moved to the other carrier must move to that carrier; packs
on the other mixes of the old carrier must stay where they are.

Several obvious designs have problems:

- An announcement that carries the switch instant or a countdown ties every pack to a timer that
  the transmitter must honour exactly, and needs the announcement's rate or content to change as
  the moment approaches.
- Sending the moving mix on both carriers for a while (make-before-break) doubles the mix's air
  time and means two carriers carry the same content.
- A pack that, after losing its carrier, scans the band and takes the first carrier of its own
  rack it can decode may land on the rack's other carrier, where its mix is not, or where a mix
  of the same name is not the user's choice.
- Two carriers of one rack keyed independently need two keys distributed to every pack; two
  carriers sharing a key with the same nonce inputs would reuse keystream.

## Summary

Both moves are announced in band, on the per-block control bit of the continuous stream, in a
fixed window of 104 control-bit periods every 1.2 s that no beacon or labels window ever uses. The
window is there whether or not anything is announced; it carries zero bits when idle. Two payloads
use it, each covered by a 4-byte keyed tag:

- **Whole-carrier retune:** `{new_frequency, key_fingerprint}`.
- **Mix move:** `{mix id, new_frequency, key_fingerprint}`, sent only on the carrier that carries
  the mix, only while the rack holds the move.

Neither carries a switch time, delay, countdown, count, position, profile, salt or list. The
operator chooses the new frequency or the target carrier. The rack holds the change for a time it
never sends (4 s in the embodiment, so a pack hears three or four copies). For a retune the rack
then retunes its radio and sends nothing more on the old frequency. For a mix move the hold ends at
the start of a labels window; in that block period the mix's name and id leave the old carrier's
labels and its audio leaves the old carrier and starts on the new one: break before make, never on
both.

A pack acts only on an announcement whose tag verifies under its key and whose fingerprint is its
own, and, for a mix move, only if the mix id is the mix its user picked. It stores the frequency
and plays on. It moves both its radios together when the old carrier is gone (no block for 50 ms)
or, for a mix move, when the old carrier's verified labels no longer list its mix. If it missed
the announcement it uses a fixed recovery order (stored frequency, last frequency, its own
history, a raster sweep). All carriers of the rack share one stream key; each carrier has its own
salt (its transmitter id). A pack holds to the transmitter `(key fingerprint, salt)` it keyed to
and refuses any other, including the rack's other carrier, until a verified mix-move announcement
or its user's own choice releases it.

## General form of the method

A transmitter unit drives one or more carriers. Each carrier sends a continuous stream of blocks,
one block per period, each block carrying audio for several mix positions and one control bit
outside the audio. Each carrier sends, on the control bit at fixed periods, an authenticated beacon
carrying the system key's fingerprint and the carrier's salt, and an authenticated labels message
listing, for each position, the stable id of the mix placed there. The method is:

1. Reserve on every carrier a fixed follow window of control-bit periods, at a fixed rate, that no
   other control payload uses, so that announcing something changes no other payload's rate or
   place.
2. On an operator request to move a carrier to a frequency the operator chose, place in the follow
   window, for a hold time known only to the transmitter, a payload of the new frequency and the
   key fingerprint, with a keyed tag. Keep the carrier and its full audio on the old frequency for
   the hold. At its end retune the carrier and send nothing more on the old frequency.
3. On an operator request to move one mix to another carrier the operator chose, place in the old
   carrier's follow window, for a hold known only to the transmitter, a payload of the mix's id,
   the target carrier's frequency and the key fingerprint, with a keyed tag. Keep the mix on the
   old carrier only. End the hold at the start of a labels window; in that period remove the mix's
   id and name from the old carrier's labels and move the mix's audio from the old carrier to the
   target carrier, so that no period carries it on both. Send nothing about the mix on the old
   carrier afterwards.
4. A receiver verifies a follow window under its key for the window's period, checks the
   fingerprint, and, for a mix move, checks that the id is the id of the mix its user picked. It
   stores the frequency (one pending frequency; a newer one replaces it) and keeps playing.
5. The receiver moves all its radio chains together to the stored frequency when it observes that
   the old carrier is gone, or, for a mix move, when the old carrier's verified labels no longer
   list its mix. It then plays its mix by id from the new carrier's verified labels.
6. A receiver that lost its carrier without an announcement tries, in order, the stored frequency,
   the last frequency, its own history of frequencies where it verified its transmitter, and a
   sweep; at each it accepts only its own transmitter.
7. All carriers of the unit use one stream key and each its own salt; a receiver keyed to a
   carrier holds to that `(fingerprint, salt)` and accepts another salt only after a verified mix
   move naming its mix, or after its user's explicit choice.

Each of the following is also disclosed on its own and in any combination:

- A follow announcement in its own fixed in-band window, separate from the beacon, at a rate that
  does not change when something is announced.
- A per-mix move payload of exactly `{mix id, new frequency, key fingerprint}`, sent only on the
  carrier that carries the mix, only during a transmitter-local hold.
- Ending a mix move at a labels boundary, so the next labels a receiver reads already show the mix
  gone, with the audio moved off the old carrier in the same block period it starts on the new.
- A receiver trigger for a mix move made of the receiver's own observation: its mix missing from
  the old carrier's verified labels, or the old carrier gone.
- Receivers on other mixes of the same carrier ignoring a mix move by id.
- Muting a following receiver on the new carrier until that carrier's verified labels place its
  mix, then playing the position that carries its mix id.
- One system key for all carriers of a unit, a distinct salt per carrier entering the keystream
  nonce and the tag, so that the carriers are cryptographically distinct transmitters under one
  key.
- Holding a receiver to the transmitter (key fingerprint and salt) it keyed to, so that a search
  after a loss never takes another carrier of the same unit by itself.
- Releasing that hold only by a verified announcement naming the receiver's own mix, or by the
  user's deliberate choice (a channel picked from a menu, a new pairing).
- Cancelling a held move: the announcement stops and nothing else changes; receivers that stored
  the frequency keep playing and lose nothing.

## Detailed description of one embodiment

The following is one example of the general form.

### The carrier and its control bit

Each carrier is a continuous stream of 333 µs blocks (3 000 a second) with one control bit per
block outside the audio. The control bit carries, by a schedule fixed to the period number:

| Payload | Periods |
|---|---|
| beacon (144 bits, 4-byte tag) | 0-143 of every 300 (every 100 ms) |
| labels (names and 6-bit mix ids per position, 2-byte tag) | 144-299 of the first `k` cycles of every `2k`, `k` = 1, 2 or 3 by the number of positions (every 0.2, 0.4 or 0.6 s) |
| follow window (104 bits) | 104 periods from period 144 of cycle 3 of every 12 cycles, i.e. periods `3600 j + 1044` to `3600 j + 1147` (every 1.2 s) |

A cycle is 300 periods. The labels use cycles `0..k-1` of each `2k`, so cycle 3 of every 12 is in
the unused half for `k` = 1, 2 and 3, and the follow window never meets a beacon or labels period.
The follow interval (3 600 periods) is a multiple of every labels interval (600, 1 200, 1 800). The
window carries zero bits when nothing is announced; no payload's magic is zero, so an idle window
is never mistaken for one.

### Keys, salts and transmitters

The rack has one 32-byte stream key for all its carriers; its fingerprint (24 bits) is published in
every beacon. Each carrier has its own 32-bit salt, its transmitter id. The per-period keystream
and tag are computed from `(key, salt, period)`: with the default construction the 12-byte nonce
is the salt, the period and a domain byte, so two carriers on one key never share keystream. A
pack holds a set of keys and finds the rack's by fingerprint. A pack's transmitter is the pair
`(fingerprint, salt)` of the beacon it keyed to.

The control interface reflects this: the key fingerprint is a system property (`/system/key_fp`),
and a rekey takes no carrier argument.

### Follow payloads

| Payload | Bytes | Layout |
|---|---|---|
| retune | 12 (window 13) | magic `0xC9`, format `1`, new frequency in kHz (24 bits), key fingerprint (24 bits), tag (4); the window's last byte is zero |
| mix move | 13 | magic `0xCA`, format `1`, mix id (6 bits) followed by two zero bits, new frequency in kHz (24 bits), key fingerprint (24 bits), tag (4) |

The tag is the first four bytes of the carrier's keyed MAC for the window's first period, over all
preceding bytes. A frequency of 0, a frequency above 24 bits of kHz (about 16.7 GHz), a mix id of 0
or above 63, nonzero padding bits, or a bad tag make the window invalid. Mix ids are those of the
labels (1-63, the rack's own number for a mix, independent of its position and carrier).

Neither payload carries a switch time, delay, countdown, count of remaining windows, position,
profile, salt or channel list, and neither carries anything of the other carrier's beacon or
labels.

### Rack: whole-carrier retune

```
retune(carrier, f_new):                       # f_new chosen by the operator
    require: control in band on this carrier, no follow already held, f_new valid
    held := {Retune{f_new, fingerprint}, end = now + HOLD}     # HOLD = 12 000 periods (4 s)
    every follow window while held: send held.announcement tagged for the window's period
    beacon and labels continue unchanged (same rate, same place)
    at end:
        stop the announcement
        retune the radio to f_new before the next block
        send nothing more on the old frequency
```

`HOLD` is a rack-local constant and is never sent. With a window every 1.2 s, a pack that hears
the carrier throughout the hold receives three or four copies. The end of the hold is set by the
rack's clock, not by the audio (it is never timed to a pause in the programme). Each carrier of a
two-radio rack is retuned independently.

### Rack: moving one mix to the other carrier

The control interface has a `move_mix` action with the mix, the target carrier, the target
position and a `follow` flag. The flag is the operator's "packs follow" tick in the apply summary;
it is never on by default. Without it, the mix moves at once and packs on it stay where they are
(they show that their mix moved, below). The target carrier and position are always the
operator's; the software does not suggest, default, filter or rank targets. It refuses a move to a
taken position, a move of a mix already on the target carrier or on no carrier, and, with
`follow`, a move to a carrier that is off air.

```
move_mix(id, target_carrier, position, follow=true):
    f := target_carrier.frequency
    at := now + HOLD
    advance at to the first period that starts a labels window on the old carrier
    held := {MixMove{id, f, fingerprint}, end = at}
    every follow window of the OLD carrier while held: send held.announcement
    the mix stays on the old carrier only; the target carrier does not carry it
    at end (one block period):
        stop the announcement
        remove the mix's id and name from the old carrier's labels
        stop the mix's audio on the old carrier
        start the mix's audio at `position` on the target carrier (its id and name in that carrier's labels)
    afterwards: nothing about this mix on the old carrier (no pointer, no notice, no directory)
```

Ending at a labels window means that the first labels a pack reads after the move already show the
mix gone. The audio is never on both carriers in the same period. The rack does not repeat the
move for late packs.

**Cancelling.** Before the hold ends the operator may cancel: the announcement stops and nothing
moves. Packs that stored the frequency keep playing: what they wait for (the carrier gone, the mix
gone from the labels) does not happen. A pack that later loses the carrier for another reason tries
the stored frequency first and comes back through the recovery order.

### Pack: one pending frequency, both radios together

The pack keeps a small tuner state: the frequency both radios are on, the last frequency on which
it verified its rack, at most one pending (announced) frequency, and its own history of up to 4
frequencies where it verified its rack, newest first, learned locally and cleared on re-pairing.
The tuner is driven once per block period with two inputs: whether a block arrived from either
radio, and whether a beacon of its own rack verified. Its constants in the embodiment:

| Constant | Value | Meaning |
|---|---|---|
| carrier gone | 150 periods (50 ms) without a block from either radio | longer than the output concealment's fade to silence (32 ms), so a loss the concealment covers never moves the pack |
| try time | 750 periods (250 ms) per candidate | one beacon cycle (100 ms) plus a window and a half of margin |
| gate | 30 periods (10 ms) | on a history or sweep step: no block at all for this long and the pack moves on |
| history | 4 entries | own frequencies, newest first |

```
on follow window assembled (both radios' copies feed one assembler; a second copy of a period is ignored):
    a := decode(window, key, window_period)          # None unless magic, format, padding and tag are right
    if a is None or a.fingerprint != my_fingerprint: ignore
    if a is Retune:   pending := a.khz                          # show "retune pending"
    if a is MixMove:
        if a.id != picked.id or picked's transmitter != this transmitter: ignore   # other mixes ignore it
        pending := {a.khz, a.id}                                 # show "mix leaving"
    (a repeat of the same announcement changes nothing)
    the pack keeps playing where it is; the pending follow is arranged to be kept in non-volatile memory

each period:
    if locked:
        if beacon verified: commit (last := here; push to history; clear pending if it is here)
        if no block for 150 periods: carrier gone -> recovery from the top
    if trying a candidate:
        if beacon verified: locked
        else after try time (or the gate on history/sweep steps with nothing heard): next candidate

on verified labels of the old carrier that no longer list picked.id, with a mix move pending:
    both radios -> pending.khz now
```

Every frequency change is one frequency for both radios. The pack never transmits: no
acknowledgement, no relay, no report.

**Arriving after a mix move.** When the pack puts its radios on the stored frequency of a mix move,
it drops the control windows assembled on the old frequency, releases its hold on the old
transmitter, forgets the old salt for its picked mix (the id is the rack's; the salt is the
transmitter's), and mutes. It keys to the new carrier's beacon (same key fingerprint, the new
carrier's salt) and, when that carrier's verified labels place its mix id, plays that position and
unmutes. If it does not find the mix there, it stays muted, says so on its display and waits for
its user; it does not search another carrier and does not fall back to another mix.

**A whole-carrier retune keeps the salt**, so a pack that follows a retune finds its own
transmitter on the new frequency without any release.

### Recovery order and same-transmitter hold

When the carrier is gone and nothing (or nothing useful) is pending, the pack tries in order:

| Step | Frequency | Time |
|---|---|---|
| 1 | the pending frequency, if any | try time |
| 2 | the last frequency where it verified its rack | try time |
| 3 | its own history, newest first, skipping entries equal to steps 1-2 | gate, then try time |
| 4 | the raster from the bottom, then again from step 1 | gate, then try time |

At every step it accepts only a beacon that verifies under its key and whose `(fingerprint, salt)`
is the transmitter it is held to. A beacon of any other transmitter is turned away and counted,
even if it is the same rack's other carrier under the same key. The hold is released only by:

- a verified mix-move announcement naming the pack's picked mix (as above), or
- the user's own choice: picking another channel from the pack's menu, choosing a scan result, or a
  new pairing (which also clears the history and the pending frequency).

So a pack that missed a retune cannot be drawn onto the rack's other carrier by finding it first
in the sweep, and a pack whose mix moved without "packs follow", or which missed the move, stays
on its carrier, shows "Mix moved or removed", and waits for its user. The rack never sends a list
of channels, and the pack never searches the rack's other carriers for its mix id by itself.

### Results (host simulation)

A host simulation of a two-carrier rack with packs on several mixes (both radios of each pack,
block-accurate timing) gave, with a 4 s hold:

| Case | Result |
|---|---|
| whole-carrier retune, packs heard the announcement | both radios moved 50 ms after the switch (the carrier-gone time); audio back 71 ms and 83 ms after the switch for two packs on different mixes |
| whole-carrier retune, pack missed every announcement | audio back 341 ms after the switch (last channel, then the raster) |
| missed retune, the rack's other carrier also in reach | the other carrier's beacon turned away (2 beacons), own carrier found on its new frequency, audio back 767 ms after the switch |
| mix move with packs follow (two stereo mixes per carrier) | old carrier's labels without the mix, both radios to the new frequency 47.7 ms after the switch, the mix playing again 287 ms after the switch (the new carrier's 0.2 s labels interval dominates) |
| pack switched off during the hold, on 1 s after the switch, pending follow kept across the power cycle (simulated non-volatile store) | playing its mix 487 ms after power-on |
| move without packs follow | packs stay on the old carrier and show that the mix moved |

Also tested: a move made through the control API announces only when `follow` is set; packs on
other mixes of the old carrier never move. None of this has run on a radio; the rack images built
so far drive one carrier, so the two-carrier move exists only in the host simulation.

## Variants and alternative embodiments

- **Hold time.** In other embodiments the hold is any transmitter-local value from about two to
  about ten follow intervals (for example 1-15 s), fixed or set by the operator, never sent. For a
  mix move it may end at the next labels window, at the next beacon window, or at any fixed
  control-schedule boundary at or after the hold.
- **Window.** In other embodiments the follow window is in another fixed cycle, every 0.3-5 s, of
  64-256 bits, or the follow payload is carried in the beacon itself or in any keyed control
  payload on the control bit, at an unchanged rate.
- **Encodings.** The frequency may be in Hz, kHz, raster steps, a channel number of a band plan or
  an offset from the current frequency; the fingerprint 16-64 bits; the mix id 4-16 bits; the tag
  2-16 bytes of any keyed MAC with the period or another non-repeating counter in its input.
- **Receiver triggers.** In other embodiments the carrier is judged gone after 10-500 ms without a
  block, or without demodulator sync, on every radio together; the try time is one to
  five beacon intervals plus margin; the history holds 1-32 entries.
- **Carriers.** In other embodiments the unit has 2-8 carriers, each from its own radio; the target
  of a mix move is any carrier of the unit, chosen by the operator; a move may change the mix's
  position as well as its carrier.
- **Keys.** In other embodiments the salt is a transmitter serial number, a random value chosen at
  start-up, or a carrier index combined with a unit id; the key derivation is HKDF, a CMAC-based
  KDF or a hash of key and salt; the cipher is ChaCha20, AES-CTR or another stream construction.
- **Radios and links.** The carrier may be 2-GFSK, 4-GFSK, 8-FSK, MSK or OQPSK at 0.2-4 Mb/s, in
  any band (UHF TV band, 902-928 MHz, 1.4 GHz, 1.9 GHz, 2.4 GHz), with one to four receivers in a
  pack all tuned together; the radio may be any transceiver or modem chip (for example a Si4463 or
  an EFR32FG23) or an FPGA modem.
- **Uses.** In-ear monitors, assistive listening, tour guides, broadcast IFB, wireless speakers.

Alternatives not used in this design: a switch time, delay, countdown, remaining-window count,
position, profile, salt or channel list in an announcement; a faster announcement or beacon rate
during the hold; a dedicated control radio, pilot or control channel in another modulation;
announcements or pointers on the old frequency after the switch; a directory on one carrier of
another carrier's mixes; the mix on both carriers at once, duplicated on two carriers, or moved
automatically; software choosing or suggesting the new frequency or the target carrier; a move
timed to a pause in the audio; any transmission from the pack; the two radios of a pack on
different frequencies; a pack searching other carriers for its mix by itself or moving to another
carrier carrying its mix because a reception-quality measure crossed a threshold; a stored menu
of racks or a lock on a stored frequency.

## Keywords

frequency follow; channel change; mix move; carrier reassignment; in-ear monitor; wireless audio;
bodypack; receive-only receiver; in-band signalling; control bit; authenticated announcement;
keyed tag; key fingerprint; salt; transmitter identity; break before make; recovery order; band
sweep; mix identifier; labels
