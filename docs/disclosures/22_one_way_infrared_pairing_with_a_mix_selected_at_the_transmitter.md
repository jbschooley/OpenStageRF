---
title: "One-way infrared pairing of a wireless audio receiver with a mix selected at the transmitter: a link record of channel, key fingerprint, salt and one stable mix id, sent as IrDA SIR from a pairing window opened on the transmitter's front panel, applied once by the receiver as its user's pick, each pairing replacing the last"
author: "Anonymous"
date: "2026-10-16"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Wireless audio systems in which a rack-mounted transmitter unit ("the rack") with one or more radio
carriers sends continuous digital audio streams, each carrying several mixes, to battery-powered,
receive-only receivers ("packs"), each playing one mix. The methods concern first contact: how a
new pack, or a pack moving to another rack or another mix, is given the carrier, the key, the
transmitter identity and the mix to play, in one short step at the rack, without a network, a
menu on the pack, or any transmission from the pack.

## Background and problem

A pack must know four things before it can play: the carrier frequency, which of its stored keys
the rack uses, the identity (salt) of the transmitter it should hold to, and which mix to play.
Choosing these on the pack by menus is slow with gloves on a dark stage and error-prone when
several racks run side by side. Pairing over the main radio would need the pack to transmit or the
rack to broadcast pairing data to every pack in range. Infrared is short-range and directional, so
a blast reaches only the pack held in front of the rack.

The operator is usually standing at the rack with the rack's own display in front of them, which
already shows every mix of every carrier. That is the natural place to say "this pack plays this
mix". The difficulty is to carry that choice to the pack without turning the infrared message into
a configuration channel (slots, layouts, profiles, lists), without leaving the pack with several
stored systems it could switch between, and without the pack later overriding its user.

## Summary

- The rack's front panel has a pairing (key) button beside an infrared LED. A press opens a pairing
  window (for example 30 s): the rack repeats a blast of about one second, about once a second,
  until the window times out or the button is pressed again. The web interface's and the control
  application's Pair buttons do the same. The rack never blasts outside a window. Because the pack
  sends nothing back, the rack shows "pairing", never "paired".
- The blast carries one link record: `{channel, key fingerprint, salt, mix id}`, about 12 bytes,
  and nothing else. The mix id is the stable 6-bit id of the mix (1-63, 0 = none) used in the
  rack's in-band labels, never a position, a name, a profile or a list.
- Which mix and which carrier: the mix selected on the rack's idle screen when Pair is pressed. The
  blast carries that mix's id and the channel of the one carrier that carries it now. A per-radio
  Pair (pairing a pack to one radio from the web interface) sends that radio's channel with mix id
  0, and the pack then opens its own mix picker.
- The signalling is IrDA SIR at 115.2 kbaud (19.2 or 38.4 kbaud as fallbacks): one pulse of 3/16 of
  a bit time per 0 bit, no carrier, at 850-900 nm. The pack's receiver is receive-only; the pack has
  no infrared transmitter. Range is 10-30 cm by design.
- The pack stores `{channel, key, mix id}` as its one pairing, replacing the previous one
  completely, clearing its channel history and any pending follow. It tunes both radios to the
  channel, keys to the transmitter named by the fingerprint and salt, and plays the position that
  the carrier's verified labels give for the mix id. It applies the mix once, as its user's pick
  made at the rack; its own picker overrides it afterwards. If the labels do not list the mix, it
  shows so and waits for its user.
- The LED is driven either by a front-panel microcontroller that makes the SIR pulses itself (for
  example in a programmable I/O state machine) on a blast command from the rack's main processor,
  or, on a panel without a microcontroller, by the main processor directly.

## General form of the method

A transmitter unit drives one or more carriers, each carrying several mixes and an authenticated
in-band labels message that lists, per position, a stable id of the mix placed there. Receivers
hold a set of keys and are receive-only. The method is:

1. Provide on the transmitter unit a pairing control and a short-range one-way optical
   transmitter, and on each receiver an optical receiver and no optical transmitter.
2. When the operator actuates the pairing control, open a pairing window of fixed length; during
   it, send a blast repeatedly; close it on timeout or a second actuation; never send a blast
   outside a window.
3. Determine the mix to pair from the operator's current selection on the transmitter unit's own
   display of mixes. Determine the carrier as the one carrier that carries that mix now.
4. Send in each blast one record of: that carrier's channel, the fingerprint of the system key,
   that carrier's salt, and the selected mix's stable id; or, when pairing to a carrier without a
   mix, the carrier's channel, fingerprint, salt and the id 0.
5. Send it at a rate above 9600 baud as pulses without a carrier.
6. A receiver that decodes a whole record stores channel, key (found by fingerprint) and mix id as
   its only pairing, replacing any earlier one completely, and forgets learned channels and pending
   follows.
7. It tunes all its radio chains to the channel, accepts only a beacon of the named key and salt,
   and, from that carrier's verified labels, plays the position carrying the mix id; with id 0 it
   opens its mix picker. It treats the paired mix as its user's pick, made once; a later pick on
   the receiver replaces it.
8. If the carrier's labels do not list the mix, the receiver indicates this and waits for its
   user; it neither searches other carriers nor picks another mix by itself.

Each of the following is also disclosed on its own and in any combination:

- Selecting the mix for a pairing on the transmitter's own display, so that one button press pairs
  a receiver to a mix.
- An infrared pairing record that names one mix by a stable id shared with the in-band labels,
  together with the channel of the carrier carrying it.
- Pairing to a carrier with a mix id of 0, which makes the receiver open its own mix picker.
- A receiver applying a mix received at pairing exactly once, as its user's choice, with its own
  picker taking over afterwards.
- A one-pairing receiver whose every pairing (also from the same rack's other carrier or for
  another mix of the same carrier) replaces the previous completely, with no stored alternatives.
- A pairing window opened by a button and closed by timeout or a second press, with the transmitter
  showing "pairing" and never "paired".
- A front-panel controller that makes the infrared pulses itself from an opaque frame supplied by
  the main processor, never starts a blast on its own, stops at the end of each command, and holds
  the key material in RAM only for the blast.
- A capability declared by the front panel at start-up that decides whether the panel or the main
  processor drives the LED, with one LED and only one driver in use.
- Decoding SIR in the receiver's UART hardware, so no timer-capture decoder is needed.

## Detailed description of one embodiment

The following is one example of the general form.

### System

The rack has two radios, each sending one continuous carrier of 333 µs blocks. Each carrier
carries, on a per-block control bit, an authenticated beacon (key fingerprint, the carrier's salt,
the link profile in force) every 100 ms and an authenticated labels message every 0.2-0.6 s that
lists, per position of the carrier's layout, the mix's name and its stable 6-bit id (1-63, unique
in the rack, independent of the mix's position and carrier; 0 = no mix). One stream key serves all
of the rack's carriers; each carrier has its own salt (its transmitter id). A pack has two radios,
always on the same frequency, a display and buttons, and holds a set of keys, each named by its
24-bit fingerprint. How a key gets into a pack is outside this document.

### Rack: button, window and selection

The front panel carries the pairing button and the infrared LED side by side, placed so that a pack
can be held in front of the LED without covering the display; the LED sits flush with or just
behind its hole, with no tinted window in front of it unless the window passes the LED's
wavelength. A visible indicator shows while a pairing window is open.

The rack's idle screen shows one strip per mix of its carriers. The operator moves a selection over
the strips. Pressing Pair (the front-panel button, or Pair on the idle screen):

```
on pair_pressed:
    if window open: close window; return                 # a second press closes it
    m := mix selected on the idle screen
    c := the carrier that carries m now
    record := {channel(c), key_fingerprint, salt(c), id(m)}
    open window (length: a design value, e.g. 30 s); show "pairing"
    while window open: blast(record) about once a second (each blast about 1 s)
    on timeout: close window
```

A mix's Pair in the web interface or the control application does the same for the mix picked
there. A per-radio Pair in the web interface (pair a pack to one radio) blasts that radio's channel,
fingerprint and salt with mix id 0, not the selected mix, because the selected mix may be on the
other radio: a blast never pairs a mix with a carrier that does not carry it. One blast never names
more than one mix or more than one carrier.

### The link record

| Field | Size | Content |
|---|---|---|
| channel | at most 4 bytes | the carrier frequency (or channel) of the carrier that carries the mix |
| key fingerprint | 24 bits | the rack's stream-key fingerprint, as in the beacon |
| salt | 32 bits | that carrier's salt (transmitter id), as in the beacon |
| mix id | 1 byte (6 bits used) | the selected mix's stable id, 1-63; 0 = no mix |

About 12 bytes in all. Nothing else is in the record: no slot, position, layout, role, profile,
modulation and coding scheme, mix name, list of mixes or carriers, or any request for a reply. The
record names a key by fingerprint and a transmitter by salt; it is a key/link record, not a room or
location identifier. The rack's main processor builds the whole infrared frame around the record
(a preamble, the record and a check value); the byte order of the frame is not fixed in this
embodiment, and the frame stays within 64 bytes.

### Signalling

| Parameter | Value |
|---|---|
| format | IrDA SIR: start bit, 8 data bits LSB first, stop bit, no parity |
| rate | 115.2 kbaud target; 38.4 or 19.2 kbaud as fallbacks; always above 9 600 baud |
| pulse | one pulse of 3/16 of a bit time (about 1.63 µs at 115.2 kbaud) for each 0 bit; no pulse for a 1 bit |
| carrier | none (not a 38 kHz remote-control code; a remote-control receiver cannot follow this rate and is not used) |
| emitter | a high-speed infrared LED in the IrDA band, 850-900 nm (for example an 890 nm, 10 ns rise/fall 5 mm LED), not a 940 nm remote-control LED |
| blast | the frame repeated back to back for about 1 s |
| range | the pack held 10-30 cm in front of the LED, within about ±20° (target); long range is not wanted, so a blast does not reach packs across the room |

### Who drives the LED: front-panel controller or main processor

The LED has one drive line on its cathode. Two drivers can sink it, and exactly one is used in a
given rack:

- **Front panel with a microcontroller (preferred).** The panel declares an "IR transmitter"
  capability in what it reports to the main processor at start-up. It then owns the LED and makes
  the SIR pulses itself in a programmable I/O state machine (for example one of the PIO state
  machines of an RP2350, whose UARTs have no IrDA mode), which also keeps the bit timing
  independent of the user interface. The main processor holds its own LED line low for good.
- **Front panel without a microcontroller.** If the panel does not declare the capability, or
  nothing answers at the panel's address, the main processor drives the LED from one of its pins,
  making the pulses with a PWM channel (one pulse per 0 bit, the duty set each bit time), a flexible
  I/O block or a timed GPIO; the panel leaves the line alone.

Both drivers are off unless told otherwise, so the LED is dark while either processor is in reset,
in its bootloader or without firmware.

**Blast command (main processor to panel, over the front-panel I2C link):**

| Item | Content |
|---|---|
| command | "IR blast": rate (115.2, 38.4 or 19.2 kbaud), blast length (at most about 1.2 s), frame bytes (at most 64) |
| panel behaviour | treats the frame as opaque bytes; starts within 10 ms (target); holds the bit time within ±1 % and the pulse width within ±10 % of 3/16 of a bit time (targets); repeats the frame back to back for the blast length, then stops |
| stop | a "stop" command or the panel's reset line ends a blast at once |
| done | the panel reports "blast done" as an event on its interrupt line |
| initiative | the panel never starts a blast by itself, not even on a press of the pairing button (it only reports the press as an input event); it never blasts past one command's length, so a stalled main processor cannot leave the LED on |
| key material | the panel holds the frame in RAM only for the blast, clears it afterwards, and never stores, logs or echoes it |
| load | about 64 bytes a second over I2C during a pairing window |

The main processor keeps the pairing window and repeats the command about once a second.

### Pack: receiver and behaviour

The pack has an infrared SIR receiver behind an infrared-transparent window on the face held toward
the rack, at 3.3 V, its output on a UART receive pin of the pack's processor. In the embodiment the
processor's UART decodes SIR in hardware (for example the LPUART of an i.MX RT1062, which supports
SIR from 2.4 to 115.2 kb/s with a receive-inversion option for the receiver's pulse polarity), so no
timer-capture decoder is needed. The pack has no infrared transmitter (a transceiver part may be
used with its transmitter not fitted or held off in hardware). The receiver may be powered down
when the pack is not listening for a pairing; how the pack enters listening is not fixed in this
embodiment.

```
on infrared record r decoded whole (frame check passes):
    k := stored key with fingerprint r.fingerprint        # none: report an unknown key
    pairing := {channel: r.channel, key: k, mix_id: r.mix_id}   # replaces the old pairing completely
    clear channel history; clear pending follow; release any hold on a transmitter
    tune both radios to r.channel
    key only to a beacon with fingerprint r.fingerprint, salt r.salt, verifying under k
    on that carrier's first verified labels:
        if r.mix_id = 0: open the mix picker
        elif some position carries r.mix_id: play it; picked := {r.mix_id, transmitter}   # applied once
        else: show that the mix is not on this carrier; wait for the user
```

The pack keeps exactly one pairing. A new pairing replaces the previous one completely, also a
pairing from the same rack's other radio or for another mix of the same carrier. No earlier pairing
is kept, not even hidden for a "back to previous" function. The pack has no menu of stored racks or
pairings, no choice among stored systems and no lock that pins a stored frequency.

The mix from the blast is the user's pick made at the rack. The pack applies it once, at pairing;
from then on the pack's own mix picker overrides it, and the pack follows its picked mix by id
through reorders and layout changes as the labels report them. If the mix is not listed on the
carrier, the pack shows that and waits for its user: it does not search the rack's other carrier
for the mix and does not fall back to another mix by itself.

The pack sends nothing back during pairing, by infrared or otherwise. Only the pack's display
confirms a pairing.

### Status

The payload, the selection rule, the rack and pack behaviour and the panel contract are a design.
The LED current and range, the panel's pulse timing and the pack's SIR decoding are not tested; the
infrared frame layout and the panel's I2C protocol are not written yet. The stable mix ids and the
pack's following of its mix by id in the labels are built and tested in host simulation.

## Variants and alternative embodiments

- **Rates and formats.** In other embodiments the blast uses IrDA SIR at any rate from 19.2 to
  115.2 kbaud, IrDA MIR (0.576 or 1.152 Mb/s) or FIR (4 Mb/s), or a Manchester-coded or
  pulse-position-coded optical link of any rate above 9 600 baud, with pulse widths from 1.6 µs to a
  quarter of a bit time.
- **Emitters and receivers.** In other embodiments the emitter is an 830-950 nm LED, a VCSEL or a
  visible LED, one or several in parallel, and the receiver is a photodiode with its own amplifier,
  an integrated SIR receiver, or a transceiver with its transmitter disabled.
- **Range.** In other embodiments the design range is 2 cm to 2 m, set by the LED current, the
  receiver sensitivity or an aperture.
- **Window.** In other embodiments the pairing window is 5 s to 5 min, or open while the button is
  held; the blast lasts 0.2-3 s and repeats every 0.5-5 s; the indicator is a LED, a display banner
  or both.
- **Selection.** In other embodiments the mix is selected on the rack with an encoder, a touch
  screen, a dedicated button per mix, or from a list in the control application; the selection may
  also be made first and the pairing started from the same screen.
- **Ids and fields.** In other embodiments the mix id is 4-16 bits; the channel is in Hz, kHz,
  raster steps or a band-plan channel number; the fingerprint is 16-64 bits of any hash of the key;
  the salt is 16-64 bits.
- **Drivers.** In other embodiments the pulses come from a UART with an IrDA encoder, a timer in
  one-pulse mode, a DMA-fed GPIO, a programmable logic device or a dedicated IrDA encoder chip; the
  panel link is SPI, UART or USB instead of I2C.
- **Receiver processors.** In other embodiments the pack's processor is any MCU, with SIR decoded
  by a UART's IrDA mode, a timer capture, a programmable I/O block or an external encoder/decoder.
- **Other short-range one-way links.** In other embodiments the same record is carried by a visible
  light link or a short-range wired contact on a charging dock.
- **Systems.** In-ear monitors, assistive listening, tour guides, broadcast IFB, wireless speakers;
  carriers in any band and modulation; one to eight carriers per unit.

Alternatives not used in this design: a pairing record that carries a slot, position, layout, role,
profile, modulation and coding scheme, mix name, or a list of mixes or carriers; any reply from the
pack (infrared or radio); pairing at 9 600 baud or below; a receiver that keeps several pairings,
offers a menu of racks or pairings, or locks a stored frequency; a receiver that searches other
carriers for its mix or falls back to another mix by itself; a receiver that chooses a carrier by
matching its own settings against the carriers' profiles.

## Keywords

infrared pairing; IrDA SIR; one-way pairing; pairing button; pairing window; link record; key
fingerprint; salt; mix identifier; stable mix id; in-ear monitor; bodypack; receive-only receiver;
front-panel controller; programmable I/O; UART IrDA decode; one pairing; wireless audio
