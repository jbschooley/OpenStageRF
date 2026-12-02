---
title: "Mix names and stable mix identities carried in band on a continuous wireless audio stream: a labels payload sized by the link profile's mix count, a 64-symbol 6-bit name alphabet, 6-bit mix ids per position so receivers follow their mix through reorders, and one name rule shared by the control interface, the configuration and the air"
author: "Anonymous"
date: "2026-10-16"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Digital wireless audio links in which one transmitter (here a rack-mounted in-ear-monitor
transmitter, "the rack") sends a continuous stream of fixed-length audio blocks on one carrier,
each block carrying one or more audio mixes, to any number of receive-only receivers ("packs"),
each of which plays one mix. The methods concern how the rack tells the packs the name of each
mix and a stable identity for each mix, so that a pack shows readable names and keeps playing the
mix its user picked when the operator reorders the mixes or changes the carrier's layout, without
taking any block away from the audio.

## Background and problem

A carrier of this kind carries several mixes, for example two stereo mixes or eight mono mixes,
each at a fixed position in the audio block. The user of a pack picks a mix. Two things are then
wanted:

1. **Names.** The pack should show "Vox" or "Drummer1" rather than "Mix 3". The names are set by
   the operator at the rack (from a control application, a web page or the rack's front panel)
   and must reach every pack, including a pack switched on in the middle of a show, within a
   fraction of a second.
2. **Identity.** A pack that remembers only "position 3" plays the wrong mix as soon as the
   operator reorders the mixes on the carrier, or changes the layout (for example from four mono
   mixes to two stereo mixes plus two mono). The pack needs a name for the mix that does not
   change when its position changes.

The constraints are tight. The stream is continuous, with a block every 333 µs and no idle time.
Any block given to control data is a hole in the audio. The only room for control data in the
embodiment is one spare bit per block (the "control bit"), already shared with a periodic
authenticated beacon that the pack needs before it can decode anything. A plain ASCII name of 8
characters costs 64 bits per mix, so eight names cost 512 bits before any framing or tag, and a
labels message that grows with the number of mixes takes longer to repeat. A name that is
accepted at one interface (for example a UTF-8 string in a web form) but cannot be carried on air,
or cannot be drawn by the pack's font, arrives truncated or garbled.

## Summary

- The labels payload is variable in length: one name and one mix id per mix position of the
  carrier's layout, `4 + 6N + ceil(6N/8)` bytes for `N` positions (magic, format, `N` names of 6
  bytes, `N` ids of 6 bits padded to a byte, a 2-byte keyed tag). The pack learns `N` from the link
  profile named in the authenticated beacon, so the payload carries no length or count field.
- A name is 1 to 8 characters from a fixed 64-symbol alphabet: space, `A`-`Z`, `a`-`z`, `0`-`9`
  and `-`. On air each character is its 6-bit index in that alphabet, so 8 characters take 48
  bits (6 bytes), the size a 6-character ASCII name took before. Space is code 0, so padding and
  "no name" are zero bits.
- One name rule applies everywhere a name is set or carried: the control interface refuses a name
  that breaks it with a fixed message, the configuration build stops on one, the encoder sends a
  broken name as "no name", and the receiver shows a generic "Mix N" for a blank name. Nothing is
  truncated or substituted.
- Each position also carries the 6-bit id (1-63, 0 = no mix) of the mix placed there. The id is
  the rack's own name for the mix: it does not change when the mix moves to another position,
  is renamed or changes width. A pack stores the id of the mix its user picked (with the rack's
  key fingerprint, in non-volatile memory) and, after every verified labels message, plays the
  position that carries that id.
- The labels payload rides only on the control bit, in the periods the beacon leaves free, in
  windows of one, two or three beacon cycles depending on `N`, repeated every 0.2 s (one or two
  mixes), 0.4 s (three to five) or 0.6 s (six to eight). It takes at most half of the free
  control-bit periods; the rest stay free for other control payloads. The 6-bit ids fit in the
  spare periods of the windows the names alone needed, so adding them changed no interval.

## General form of the method

A transmitter sends a continuous stream of fixed-length blocks on one carrier. Each block carries
audio for `N` mix positions, where `N` is fixed by the carrier's link profile (the operator's
choice of codec, error protection and layout as a whole), and one control bit outside the audio.
A periodic authenticated identification message (the beacon) occupies a fixed set of control-bit
periods and names, among other things, the link profile in force. The method is:

1. Define one name rule: a name is 1 to `L` characters from a fixed alphabet of `2^b` symbols,
   after leading and trailing spaces are removed, with space at code 0.
2. At every interface where a name can enter (a network control interface, a stored
   configuration, a front-panel editor), apply the rule: refuse a name that breaks it with a
   message naming the rule, without truncating or replacing characters. In the encoder, send a
   name that breaks the rule as no name.
3. Give every mix a small integer id, unique within the transmitter and independent of the
   position and carrier the mix rides on; reserve 0 for "no mix".
4. Build a labels message for the carrier: a magic byte, a format byte, then for each of the `N`
   positions its name as `L` codes of `b` bits packed most significant first, then each
   position's id in `k` bits packed most significant first and zero-padded to a byte boundary,
   then a keyed authentication tag over all the preceding bytes for the message's period.
5. Send the labels message bit by bit on the control bit, most significant bit first, only in
   control-bit periods the beacon does not use, in windows placed by a fixed schedule derived
   from the absolute period number; size the windows from `N` so that the labels repeat as often
   as possible while leaving at least half of the free periods unused.
6. A receiver that has verified a beacon knows the key and the link profile, and hence `N` and the
   labels schedule. It reassembles a labels message from one whole window, verifies its tag, and
   reads `N` names and `N` ids.
7. The receiver stores the id of the mix its user picked (and the identity of the transmitter it
   was picked from). After every verified labels message it finds the position whose id equals
   the stored id and plays that position. If no position carries that id, it keeps its position,
   indicates that the mix moved or was removed, and does nothing else on its own.

Each of the following is also disclosed on its own and in any combination:

- A labels payload whose length follows the number of mix positions of the layout, with the count
  taken by the receiver from the link profile named in an authenticated beacon rather than from a
  field of the payload.
- Encoding mix names in a 64-symbol alphabet of space, upper-case and lower-case letters, digits
  and hyphen, 6 bits per character, 8 characters in 48 bits, space as code 0.
- A name alphabet chosen so that every symbol is a glyph of the receivers' display font.
- One name rule enforced identically by the control interface, the configuration build, the air
  encoder and the receiver, with no truncation or substitution at any of them.
- A stable per-mix id carried next to each position's name, independent of position, name and
  width, so that receivers follow a mix through reorders and layout changes.
- Choosing the id width so that the ids fit in the spare control periods of the windows the names
  alone need, so the labels repeat interval does not grow.
- A receiver that, when its picked mix is on no position, stays where it is, says so on its
  display, and neither retunes nor searches other carriers for the mix.
- Sending names and ids only on a per-block control bit, never in place of audio, in the periods
  between beacon windows, repeated at an interval chosen from the mix count.
- Leaving a fixed share of the free control periods unused by the labels, so that further control
  payloads can be scheduled at fixed places without changing the beacon's or the labels' rate.
- Persisting the picked mix's id together with the transmitter's key fingerprint, so that the pack
  returns to the same mix after a power cycle even if the rack reordered its mixes meanwhile.

## Detailed description of one embodiment

The following is one example of the general form.

### Link and control bit

The rack sends a continuous stream of 333 µs blocks (16 audio samples at 48 kHz), 3 000 blocks a
second, numbered by a period counter. Each block carries the audio of every mix of the carrier's
layout. The layouts in the embodiment are one to eight mix positions (for example two stereo
mixes, four mono mixes, or eight mono mixes on a faster carrier). Each block also carries one
control bit at a fixed place outside its audio plan; in one embodiment it is the last bit of the
block payload, written after the payload is encrypted, so that a receiver can read it before it
has a key.

Control payloads are sent on the control bit, most significant bit first, one bit per period. The
schedule is a pure function of the period number:

| Payload | Bits | Periods |
|---|---|---|
| beacon | 144 (18 bytes) | periods 0-143 of every 300 (one beacon every 100 ms) |
| labels | `8 * labels_len(N)` | periods 144-299 of the first `k` cycles of every `2k` cycles (below) |
| other payloads | up to 156 per cycle | periods 144-299 of cycles the labels leave free |

A "cycle" is 300 periods (100 ms), from one beacon window to the next. Each cycle has 156 periods
after the beacon window that the beacon does not use.

### The beacon (context)

The beacon (18 bytes) carries a magic byte, a format byte, the rack's 24-bit key fingerprint, the
carrier's 32-bit salt, a byte with the stream construction and the link profile's generation, the
16-bit id of the link profile in force, the 16-bit id of an announced next profile, and a 4-byte
keyed tag. A pack keys to the rack from a beacon whose fingerprint names a key the pack holds and
whose tag verifies. The profile id tells the pack the carrier's layout, and hence `N`, the number
of mix positions. The labels payload therefore needs no count field.

### Name rule and alphabet

A mix name is, after spaces before and after it are removed, 1 to 8 characters, each one of
these 64, whose index is the character's code on air:

| Code | Characters |
|---|---|
| 0 | space |
| 1-26 | `A`-`Z` |
| 27-52 | `a`-`z` |
| 53-62 | `0`-`9` |
| 63 | `-` |

Upper and lower case are different characters and both are kept. Nothing else is allowed: no
underscore, full stop, slash or other punctuation, no accented letters, no control characters.
Every one of the 64 characters is a glyph of the fixed-width ASCII font of both the rack's and
the packs' displays, so any name that passes the rule can be drawn.

In memory a name is 8 ASCII bytes padded with spaces; all spaces means "no name". On air it is 6
bytes: the 8 codes concatenated, first character in the top 6 bits, big-endian.

```
to_air(name[0..8]):                      from_air(b[0..6]):
    bits := 0                                bits := big-endian integer of b (48 bits)
    for c in name:                           for i in 0..8:
        bits := (bits << 6) | code(c)            name[i] := ALPHABET[(bits >> 6*(7-i)) & 63]
    return low 48 bits of bits as 6 bytes    return name
```

Examples: `"A"` (padded) is `04 00 00 00 00 00`; `"Vox"` is `5A 9C 80 00 00 00` (codes 22, 41,
50, then five zeros); no name is six zero bytes; six `FF` bytes read as `"--------"`. Because
every 6-bit value is a character of the set, any received bytes decode to some name; the tag
guarantees they are the rack's.

The 6-bit set fits 8 characters in the same 6 bytes that a 6-character ASCII name took in the
previous format, so the labels message and its timing did not change size when names grew from 6
to 8 characters.

### The same rule at every interface

The rule is implemented once and used by every component that handles a mix name:

| Where | What happens to a name that breaks the rule |
|---|---|
| Control API (`/mixes/{m}/name`, a JSON string) | refused with a `range` error and one of three messages: "a mix name needs 1 to 8 characters", "a mix name has at most 8 characters", "a mix name takes only letters A-Z and a-z, digits 0-9, space and -". Nothing is truncated or substituted. The API's published limits give the mix-name length (8), separate from the 16-byte limit on other names. |
| Stored configuration (the boot names of a firmware profile) | the configuration build stops with the same message |
| Labels encoder | sends it as no name (all zero bits) |
| Receiver | a blank name shows as `Mix N`, `N` = position + 1 |
| Rack and pack user interfaces | draw names unchanged; every allowed character is a glyph |

A name belongs to its mix, not to a position: moving a mix to another position takes its name
along. Renaming a mix while the rack runs takes effect from the next labels window.

### Mix ids

Each mix definition at the rack has an index `m` (0 to 7 in the embodiment). On air its id is
`m + 1`, so ids are 1 to 63 (6 bits) and 0 means "no mix at this position". The id never changes
when the mix moves to another position or carrier, is renamed or changes from stereo to mono. Two
carriers of one rack share one numbering of ids, and a mix is placed at most once, so an id
appears at most once on the rack's air.

### The labels message (format 4)

| Field | Size | Content |
|---|---|---|
| magic | 1 byte | `0xC8` |
| format | 1 byte | `4` |
| names | `6N` bytes | position 0's name, then position 1's, ... (6-bit codes as above) |
| ids | `ceil(6N/8)` bytes | position 0's id in the top 6 bits, then position 1's, ...; the last byte is padded with zero bits |
| tag | 2 bytes | keyed tag over all preceding bytes, for the period of the message's first bit |

Length: `labels_len(N) = 4 + 6N + ceil(6N/8)` bytes.

| N | Bytes | Bits | Beacon cycles per window `k` | Repeat interval |
|---|---|---|---|---|
| 1 | 11 | 88 | 1 | 600 periods (0.2 s) |
| 2 | 18 | 144 | 1 | 0.2 s |
| 3 | 25 | 200 | 2 | 1 200 periods (0.4 s) |
| 4 | 31 | 248 | 2 | 0.4 s |
| 5 | 38 | 304 | 2 | 0.4 s |
| 6 | 45 | 360 | 3 | 1 800 periods (0.6 s) |
| 7 | 52 | 416 | 3 | 0.6 s |
| 8 | 58 | 464 | 3 | 0.6 s |

The tag is the first two bytes of the stream's keyed MAC for the message's period, under the
stream key built from the rack's key and the carrier's salt; the period number is in the MAC
input, so a recorded labels message does not verify at another period.

**Why 6 bits per id.** With names alone (`4 + 6N` bytes) eight positions need 416 bits, three
cycles of 156 free periods (468). Eight 6-bit ids add 48 bits (464 in all) and still fit in three
cycles. One byte per id would have made 480 bits, four cycles, and moved the eight-mix interval
from 0.6 s to 0.8 s. For every `N` from 1 to 8 the window with ids spans the same number of cycles
as without them; the build checks this.

### Labels schedule

```
labels window for N positions:
    k        := ceil(8 * labels_len(N) / 156)      # cycles per window: 1, 2 or 3
    interval := 2 * k * 300 periods                # 0.2, 0.4 or 0.6 s
    bit i of the payload sits in the i-th period, in order, among
        periods 144..299 of cycles 0..k-1 of each interval   (period 0 = rack's count origin)
    cycles k..2k-1 of each interval carry no labels
```

The window starts right after a beacon window (period 144 of its first cycle), so a pack keyed by that beacon has
the names within one labels window. The labels never occupy a beacon period. They take at most
half of the free control-bit periods for every `N`: 1 560 free periods a second remain after the
beacon, of which the labels leave at least 780 for other payloads. One such payload, a follow
announcement, uses a fixed window in cycle 3 of every 12, which the labels leave free for every
`N` (cycle 3 is in the unused half of every labels interval of 2, 4 or 6 cycles), so neither the
beacon nor the labels change rate or place when it is sent.

### Receiver

```
on verified beacon:
    if profile changed: N := positions(profile); labels_assembler := new(labels_schedule(N))

each period p, control bit c:
    if p is a labels period:
        if a whole window is now assembled, in order, with no gap:
            if magic = 0xC8 and format = 4 and tag verifies for the window's first period:
                names[0..N], ids[0..N] := decode(window)
                on_labels()
    # any lost period drops that window's copy; the next copy comes 0.2-0.6 s later

on_labels():
    show names (blank name -> "Mix <position+1>")
    if picked.id != 0:
        pos := first position with ids[pos] = picked.id
        if pos exists: play position pos ("following" the mix if pos changed)
        else:          keep the current position; show "Mix moved or removed"
```

A two-radio pack hands both radios' copies of a period to the same assembler; the second copy of
a period already fed is ignored, so the window goes on.

A pack ignores a labels message of another format (rack and packs are updated together): it shows
`Mix N` and plays the position it has, rather than misreading names or ids.

**The picked mix.** When the user picks a mix on the pack (or a pairing at the rack applies one), the
pack stores `{id, key fingerprint}` of that mix and, on one pack model, writes it to flash. After
a power cycle, a relock or a labels change, the pack plays the position carrying that id. Until
the first labels message after a reorder arrives, the pack plays whatever the rack now has at the
old position; in the host simulation that lasted 95-378 ms, at most two labels intervals.

**A mix gone from the carrier.** If no position carries the stored id (the operator removed the
mix, or moved it to the rack's other carrier without asking packs to follow), the pack keeps its
position, shows "Mix moved or removed" on its idle screen, and waits for its user. It does not
retune, does not scan the rack's other carrier for the id, and does not pick another mix by
itself. The labels message lists only the carrier's own positions; it never lists the mixes of
another carrier.

The pack's display shows the names only while the pack is on; it is not a display that keeps its
image without power.

### Rack

The rack's audio task publishes, per carrier, the list of names by position (the placed mix's
name, or none for an empty position) and the list of ids by position. The front panel shows one
strip per enabled mix, up to eight; a 320 x 240 panel shows all eight, a shorter panel pages.
The control API exposes `/mixes/{m}/name` (read-write, the name rule) and `/mixes/{m}/id`
(read-only, `m`); changing `/carriers/{c}/mixes` (the order of mixes on a carrier) changes the ids
by position in the next labels message, and the names go with their mixes.

### Results (host simulation)

Tests and host simulations in the embodiment cover: round trips of the name codec for every
character in every position; the rule's accept and reject cases; the labels message for 1-8
positions and against a wrong count or format; that each labels bit index appears once per
window, in order, never in a beacon period, and that the labels take at most half the free
periods; a simulated pack that shows names set through the control API (API change, then labels
window, then the pack's screen); reorders, layout changes, a mix removed, a kept reference across
a restart, and the old format. Nothing in this document has been measured on a radio.

Simulated time from a pack keying (its first verified beacon) to its showing every name, for packs
switched on at times spread over two labels intervals:

| Positions | Labels bytes, interval | Clean: mean / max | One lost block in the first window: mean / max | 0.2 % random block loss: mean / max |
|---|---|---|---|---|
| 1 | 11, 0.2 s | 84 / 129 ms | 284 / 329 ms | 116 / 329 ms |
| 2 | 18, 0.2 s | 103 / 148 ms | 303 / 348 ms | 154 / 548 ms |
| 4 | 31, 0.4 s | 241 / 431 ms | 606 / 831 ms | 446 / 1 731 ms |

Other simulated times: a name changed through the control API reached the pack's screen 95 ms
(two positions) and 378 ms (four positions) after the change; after a reorder of the positions a
pack played its picked mix again 95 ms (two positions) and 378 ms (four positions) later, playing
the other mix at its old position until then; after a layout change, 278 ms.

## Variants and alternative embodiments

- **Alphabet.** In other embodiments the alphabet has 32 symbols (5 bits: upper-case letters,
  digits subset, space, hyphen), 64 symbols in another order or with another punctuation mark in
  place of hyphen (for example `+`, `/` or `.`), or 128 or 256 symbols (7 or 8 bits). The code of
  space may be any fixed value; making it 0 keeps padding and absence as zero bits. Lower case
  may be folded to upper case on entry instead of kept.
- **Name length.** In other embodiments a name is 4 to 16 characters (for example 6 characters in
  36 bits, 10 in 60, 12 in 72, 16 in 96), with the alphabet width chosen so that a name fills a
  whole number of bytes, or packed across byte boundaries with the message padded once at its end.
- **Ids.** In other embodiments the id is 4 to 16 bits; it may be a hash of the mix's definition,
  a counter assigned at creation, or the definition's index; 0 or the all-ones value may mean "no
  mix". The ids may precede the names, be interleaved with them, or be sent in a separate keyed
  message on its own schedule.
- **Count of positions.** In other embodiments `N` is 1 to 32, taken from the profile, the layout
  field of the beacon, or a count field; the labels may be split into several messages of a fixed
  number of positions each, each with its own tag and window.
- **Tag.** In other embodiments the tag is 1 to 16 bytes of any keyed MAC (Poly1305, HMAC-SHA-256,
  AES-CMAC, GMAC, a truncated AEAD tag), with the period number or another non-repeating counter
  in its input; the labels may be encrypted as well as authenticated.
- **Schedule.** In other embodiments the beacon interval is 10 ms to 1 s, the labels take a
  different share of the free periods (from a quarter to all of them), or the labels interval is
  any fixed multiple of the beacon interval; the windows may be spread over non-consecutive free
  periods; the control bit may be two or more bits per block; the block period may be 100 µs to
  10 ms.
- **Reassembly.** In other embodiments the receiver merges a labels message from several partial
  windows, bit by bit, accepting it once its tag verifies, or keeps the last verified names until a
  new message verifies.
- **Display.** In other embodiments the receiver shows the name with the position number, shows
  only names and hides blank positions, or reads the name out through its audio output.
- **Interfaces.** In other embodiments names are entered through OSC, MIDI SysEx, a mobile
  application, a USB configuration tool or a front-panel character editor whose wheel steps only
  through the allowed alphabet.
- **Systems.** In other embodiments the transmitter is an assistive-listening transmitter, a tour-guide transmitter or a multi-channel
  wireless speaker system; the carrier is 2-GFSK, 4-GFSK, 8-FSK, MSK or OQPSK at 0.2 to 4 Mb/s, in
  any band; the radio is any transceiver or modem (for example a Si4463, an EFR32FG23 or an FPGA
  modem).

Alternatives not used in this design: sending the labels (or any control payload) in blocks that
replace audio blocks; a separate control carrier, pilot or a control channel in a different
modulation; listing on one carrier the mixes of another carrier; a receiver that retunes or
searches other carriers by itself when its mix is gone; choosing or suggesting a link profile from
mix names or counts; keeping names on a display that holds its image with power off.

## Keywords

mix names; channel labels; mix identifier; stable identifier; in-ear monitor; wireless audio;
bodypack; control bit; in-band signalling; beacon; 6-bit character set; base-64 alphabet; name
validation; keyed tag; continuous stream; labels repeat interval; mix reorder; layout change
