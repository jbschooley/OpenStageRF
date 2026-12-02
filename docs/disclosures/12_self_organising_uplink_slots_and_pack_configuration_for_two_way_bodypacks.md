---
title: "Self-organising uplink time slots and configuration for two-way wireless bodypacks on one shared time-division-duplex channel, with no slot information ever transmitted by the base station"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Wireless audio for live performance. A base station (a rack unit) sends in-ear monitor (IEM) mixes
to bodypacks worn by performers and, on the same radio channel, receives microphone, instrument or
talkback audio from those bodypacks. Downlink and uplink share one carrier in time (time-division
duplex, TDD). The uplink is divided into time slots, one per transmitting pack. This document covers
how up to 64 such two-way packs obtain and keep their uplink slots, how they are paired and
configured, and the operator workflow that results.

## Background and problem

A two-way bodypack (IEM receiver plus microphone or instrument transmitter) on one shared TDD
channel needs an uplink time slot of its own. The usual ways to give it one are:

- the base station decides and transmits a slot assignment (a grant, as in cellular random access
  followed by an assignment message);
- the base station broadcasts a roster or table of slots and devices, or a map of which slots are
  busy and which are free;
- the base station acknowledges each slot that it received correctly;
- the frame contains a shared join or contention slot in which new devices announce themselves.

Each of these adds downlink signalling, adds frame structure, and makes every pack depend on
messages from the base station before it can transmit. The problem solved here is to let up to 64
packs find, keep and give up uplink slots by themselves, with a cast powered on together seated in a
few seconds, while the base station transmits nothing from which any pack could read which slot is
its own or anyone else's. A second problem is to configure such packs (names, gains, mixes, roles,
console routing) with a simple operator workflow and without a second control radio in the packs.

## Summary

- **Listen, claim, keep.** A pack first locks to the downlink. It then listens to every uplink
  position for about 0.5 s without transmitting. It takes its preferred position (the one it held
  last time, one set on the pack, or one written by a wired dock) if that position is free, and
  otherwise a uniformly random free position. It waits a random number of cycles, checks the
  position once more, and starts transmitting, with its own pack ID inside the burst.
- **Keeping is implicit.** A pack keeps its position by transmitting in it every cycle, including
  when its audio is muted. It releases the position by going silent. A pack that loses the downlink
  briefly can resume its position, because a joining pack needs a longer stretch of silence before
  it treats a position as free than the outage a holding pack is protected for.
- **Collisions are found by the pack itself.** During its first cycles in a position, a pack now
  and then skips its own burst and listens in its own position instead. If it hears energy there,
  another pack has the same position, and it leaves and re-joins. Of two colliding packs, exactly
  one leaves.
- **The base station transmits no slot information:** no assignment, no roster of slots, no
  per-slot receipt or acknowledgement, and no busy/free map. It shows collisions to the operator on
  its own screen.
- **Configuration is split.** Over the radio, addressed by pack ID in fixed fields of the downlink
  codeword: name, input gain, limiter, EQ, headphone volume limit and the mix number, and the role
  only in the form "uplink off". On the pack, or by a wired dock: "uplink on" and the slot
  preference. Microphone routing to console inputs lives in the rack only, keyed by the pack ID that
  arrives in each uplink burst; nothing about it is sent to the pack.
- **Pairing** opens a fixed-length window on the base station from software; the operator presses
  and holds the pack's pair button, and the pairing exchange over the main radio carries only the
  system key and the channel. A one-way infrared blast or a wired dock are alternatives.
- **Control** is through a web page served by the rack and a desktop application, both clients of
  one control API on the rack over Ethernet or USB. The packs are never on the network.

The figures for join time and collision rate below are first-order arithmetic from the design. They
have not been simulated or measured.

## General form of the method

A base station transmits a periodic downlink on a shared radio channel. One or more portable devices
("packs") receive the downlink and, when their uplink is enabled, each transmits uplink bursts in
time positions that follow the downlink in a fixed pattern. The method is:

1. **Positions.** The uplink is divided into N positions that repeat every cycle. A position is one
   uplink slot in one frame of a group of R frames, so N = U × R, where U is the number of uplink
   slots per frame and a pack transmits once every R frames. The position boundaries are a fixed
   function of the received downlink timing; they are constants of the operating mode and are not
   transmitted.
2. **Lock first.** A pack transmits nothing until it has acquired the downlink timing. A pack that
   loses downlink lock stops transmitting.
3. **Listen.** A joining pack measures the received energy in every position over a listening
   window of L_join cycles without transmitting. A position is free only if its energy stays below
   a threshold in every cycle of the window.
4. **Choose.** If the pack has a preferred position (remembered from the last time it held a
   position under the same system key, set on the pack, or written by a wired dock) and that
   position is free, the pack chooses it. Otherwise it chooses a free position uniformly at random.
   If no position is free, the pack stays silent, shows that no slot is available, and keeps
   listening.
5. **Random start.** The pack waits a number of cycles drawn uniformly from 0 to W - 1, where W is
   large for a cold start and small when the pack has a preferred position.
6. **Sense, then transmit.** If the chosen position was still free in the cycle before the start,
   the pack starts transmitting in it. Otherwise it returns to step 4. Each burst carries the pack's
   identifier inside its data codeword. No burst carries a slot or position number, a reservation
   or a schedule.
7. **Keep.** The pack transmits in its position in every cycle for as long as its uplink is enabled,
   including when its audio is muted (it then sends its status and silence), so the position always
   measures as occupied.
8. **Release.** The pack releases its position by stopping transmission (power off, uplink disabled,
   a move to another carrier, or losing a collision). Nothing is announced.
9. **Outage protection.** A pack that loses the downlink for less than T_hold, where
   T_hold < L_join, re-checks its own position and resumes in it if it is free. Because a joining
   pack needs L_join of continuous silence before it treats a position as free, it cannot take a
   position whose holder is in a protected outage.
10. **Collision detection by skip-listening.** For its first P cycles in a position, the pack, in
    each cycle with probability q, does not transmit in its own position and instead measures the
    energy there. If it measures energy, another transmitter is present: the pack stops transmitting
    in that position at once and re-joins from step 4 with a short random start. Two colliding packs
    cannot both detect each other in the same cycle, so exactly one of them leaves. After probation,
    the pack skip-listens at a much lower rate.
11. **Base station silence on slots.** The base station transmits no slot assignment, no grant, no
    roster of slots, no table linking positions to devices, no per-slot acknowledgement or receipt,
    and no busy/free map. It identifies each received burst by the pack identifier inside it, detects
    collisions from what it receives, and shows them to the operator on its own display only.
12. **Configuration split.** Settings that name no time or frequency resource (name, gain, limiter,
    EQ, headphone volume limit, mix number while every mix is spread over the whole downlink burst,
    and "uplink off") may be sent over the radio as fixed fields of the downlink codeword addressed
    by pack identifier. Enabling the uplink and the slot preference are set on the pack or by wire.
    The mapping from pack identifier to console input is held only in the base station.

Each of the following is also disclosed on its own and in any combination:

- A pack that chooses its own uplink slot by listening to every slot for a fixed window after
  locking to the downlink, and that takes a remembered, pack-set or dock-written preferred slot if
  it is free and otherwise a random free slot.
- A random start delay, drawn once per join attempt, followed by a re-check of the chosen slot
  immediately before the first transmission.
- Keeping an uplink slot only by transmitting in it every cycle, including a status-and-silence
  burst while muted, and releasing it only by going silent.
- Outage protection by making the silence a joiner must observe longer than the outage a holder is
  allowed before it loses its claim.
- Collision detection by a pack skipping its own burst at random during its first cycles and
  listening in its own slot, so that of two colliding packs exactly one leaves.
- A low-rate random skip-listen in steady state to catch late conflicts.
- A base station that transmits no slot, roster, receipt or busy/free information, identifies
  senders by an identifier inside each uplink burst, and shows collisions only on its own display.
- A probation flag in the uplink status during which the base station shows the channel as joining
  and does not route it live.
- Remote settings (name, gain, limiter, EQ, headphone volume limit, mix number, uplink off) carried
  as fixed fields addressed by pack identifier inside the same downlink codewords as the audio.
- Enabling a pack's uplink only on the pack itself (a button or menu) or by a wired dock, with the
  control software asking the operator to confirm on the pack.
- Routing each pack's uplink audio to a console input by drag-and-drop in the base station's
  software, keyed by the pack identifier received in the uplink, with nothing about the routing sent
  to the pack.
- A pairing window opened from the base station's software for a fixed time, completed by holding
  the pack's pair button, over the main radio, carrying only the system key and the channel.
- A safe default for a new pack: listen only, never transmitting audio until its uplink is enabled
  on the pack.
- Replacing a pack by copying the rack-held profile of the old pack identifier to the new one.
- One control API on the base station, reached over Ethernet and over USB, used by both a web page
  served by the base station and a desktop application.

## Detailed description (one embodiment)

The embodiment below is one example of the general form. It runs on the wideband OFDM TDD link of a
two-way IEM and microphone system: one carrier of about 6 MHz in the UHF television band; a
downlink made of one broadcast burst per frame in which every mix is spread over every symbol and
data sub-carrier by one burst-wide interleaver; and uplink bursts after the downlink, each made of a
training symbol followed by one or more data symbols, starting a fixed time after the end of the
received downlink burst. The method itself does not depend on OFDM (see Variants).

### Positions, cycle and the energy test

| Term | Value in the embodiment |
|---|---|
| Frame length | 2 ms |
| Uplink slots per frame, U | 12 |
| Frames per cycle, R (a pack transmits once every R frames) | 8 |
| Positions per cycle, N = U × R | 96 (the case N = 64 is also worked below) |
| Cycle length, C = R × frame length | 16 ms |
| Energy threshold | noise floor + 8 dB (configurable, 6 to 10 dB) |
| Energy measured on | the training symbol of the position |

The energy test is made by the pack's own receiver in every position other than the one it is
transmitting in. Because the uplink bursts of other packs arrive at the pack while it is not
transmitting, a pack hears every other position continuously, every cycle, at no extra cost.

**Capacity note (arithmetic, unverified).** The example layout above, a conservative one (16-QAM
rate 1/2 and a training symbol in every short burst), carries about 12 slots × 500 frames/s × ~400
bits = 2.4 Mb/s of uplink in total. A 6 MHz carrier carries roughly 8 Mb/s in total at 16-QAM rate
1/2 and roughly 18 Mb/s at 64-QAM rate 3/4, shared between downlink and uplink; with pilots inside
the data symbols instead of a training symbol per burst, longer frames where latency allows, and
several carriers, the number of microphone-grade uplinks scales accordingly (on the order of 32
low-latency links per 6 MHz carrier at 64-QAM). The slot method itself is the same at any capacity.
Listen-only packs take no position.

### Join

```
join(preferred):                          # preferred = remembered / pack-set / dock-written, or none
    wait until downlink locked             # transmit nothing before lock
    E = energy record; listen L_join = 32 cycles (about 0.5 s) in every position
    loop:
        free = positions whose energy failed the test in every listened cycle
        if free is empty:
            show "NO SLOT"; stay silent; keep listening; continue
        if preferred exists and preferred in free:
            k = preferred; W = 2
        else:
            k = uniform random element of free;  W = 64     # not lowest-numbered: joiners spread out
        wait uniform random 0 .. W-1 cycles (energy record keeps updating)
        if position k failed the energy test in the cycle before the start:
            transmit in k from this cycle on; enter probation; return k
        # otherwise someone took k meanwhile: choose again
```

1. **Lock first.** The pack acquires the downlink (an estimate of tens of milliseconds at power-on;
   about 0.1 s is assumed in the arithmetic below). It transmits nothing until it is locked.
2. **Listen.** It records the energy in every position for L_join = 32 cycles, about 0.5 s.
3. **Choose.** Preferred positions come from, in order: a pack number set on the pack (the
   position equals the pack number or follows from it by a fixed rule), a position written by a
   wired dock, or the position the pack held last time under the same key fingerprint, stored in
   non-volatile memory. If the preferred position is free, the pack takes it. Otherwise it takes a
   uniformly random free position. A per-pack setting chooses what happens when a pack-set number is
   busy: the pack shows "SLOT n BUSY" and either stays silent (strict numbering) or falls back to a
   random free position.
4. **Random start.** A wait drawn uniformly from 0 to W - 1 cycles, with W = 64 for a cold start and
   W = 2 with a preferred position.
5. **Sense, then transmit.** Because the pack hears every other position every cycle, the re-check
   in the cycle before the start costs no time.

When none of the preferred sources exists, the start position may instead be derived from a hash of
the pack ID and the key fingerprint, H(pack ID || key fingerprint) mod N, with further probes
H(pack ID || key fingerprint || i) mod N where i counts the positions found busy, each probe gated by
the energy test. This makes first-day starts repeatable but does not reduce first-start collisions
compared with a random choice; the remembered position is the better accelerator.

### Keeping, release and short outages

- **Keep.** A pack holding a position transmits in it every cycle. A muted performer's pack still
  sends its burst (training symbol plus a codeword with status and silence), so the position always
  measures as occupied. Nothing else reserves it.
- **Release.** The pack stops transmitting: power off, uplink disabled (on the pack or by the "uplink
  off" command), a move to another carrier, or losing a collision.
- **Short outage.** A pack that loses downlink lock goes silent. If it re-locks within
  T_hold = 0.3 s, it checks its own position for 2 cycles and resumes if the position is free.
  Joiners need 0.5 s of silence (L_join > T_hold), so they cannot take the position during the
  outage. After a longer outage the pack re-joins with its old position as the preferred one.
- **Base station display.** A position silent for more than 1 s is shown as vacant on the rack.
  Nothing is transmitted about it.

### Collision detection and resolution

**Probation.** For its first P = 32 cycles in a position, the pack skip-listens in each cycle with
probability q = 1/4: it does not transmit in its own position and runs the energy test there
instead. Energy means a second transmitter. The pack then stops transmitting in that position at
once and re-joins immediately: its energy record for the other positions is current (it hears them
every cycle), it uses W = 8, and it goes through probation again.

```
each cycle while holding position k:
    if in_probation (first P = 32 cycles):  skip = random() < 1/4
    else:                                    skip = (this is the randomly chosen cycle of the ~10 s period)
    if skip:
        do not transmit in k; measure energy in k
        if energy test passes:               # someone else is in k
            release k; join(preferred = none) with W = 8
    else:
        transmit burst in k
```

Detection needs one pack to skip while the other transmits. Two colliding packs can therefore never
detect each other in the same cycle. The first one to detect leaves; the other no longer hears
anyone in its position when it next skips and keeps it. **Exactly one of two colliding packs
leaves.**

During probation the pack sets a probation bit in its uplink status. The rack shows the channel as
joining and does not route it live.

**Steady state.** After probation the pack skip-listens once in about every 10 s, in a randomly
chosen cycle. This costs one concealed uplink burst per 10 s (its audibility is unverified, and the
operator can turn it off). It catches late conflicts, such as a pack from another system or a pack
that was out of range of this one.

**Base station side (display only).** The rack flags a position as a collision when it shows energy
with repeated codeword integrity failures, when the pack ID received in it alternates between two
values, or when its training symbols show two clusters of timing or carrier offset. Nothing about
this is transmitted.

**Hidden packs.** If pack A cannot hear pack B, A's skip-listening cannot hear B either; only the
rack sees the collision. The operator then sets a number on one of the packs, docks it, or
power-cycles it so that it re-joins at a random position.

### What the uplink burst carries

The training symbol is followed by the data codeword. Its status fields carry:

| Field | Content |
|---|---|
| Pack ID | 32 bits, a hash of the pack's serial number |
| Probation bit | set during the first P cycles in a position |
| Battery, mute, levels | pack status for the rack display |
| Keyed tag (optional) | an authentication tag over the payload |

followed by the coded uplink audio. The burst carries no slot or position number and no
reservation or schedule field.

### What the base station transmits and does not transmit

The base station transmits the downlink burst: the mixes at fixed offsets of a fixed multiplex, and
fixed control fields inside the same codewords, constellation and interleaver as the audio (key
fingerprint, salt, mix labels, retune information, and pack settings addressed by pack ID, as listed
below). None of these carries a slot, position or allocation.

It does **not** transmit:

- a slot or position number, a grant, an offer, or "use slot k";
- a roster of slots, or any table from positions to pack IDs, including a list of heard packs in
  slot order;
- a per-slot receipt, acknowledgement or detection bitmap;
- a busy/free map;
- "collision in slot k" or any other collision message;
- the operating mode or the multiplex layout.

The frame has no shared join slot, contention slot or administration slot.

### Start-up of 64 packs powered on together (first-order arithmetic)

Assumptions: all packs lock within about 0.1 s; start cycles are uniform over W; every pack hears
every claim made before its own start cycle (no hidden packs). A pack collides on its first try only
if another pack starts in the same cycle and picks the same free position.

- Expected other starters in the same cycle: (n - 1)/W = 63/64 ≈ 0.98.
- With F free positions when the j-th pack picks, P(same pick) ≈ 1/F. Averaged over the fill order
  (F = N, N - 1, ..., N - 63), using harmonic numbers H_n:
  - N = 96: (H_96 - H_32)/64 ≈ 1.088/64 ≈ 0.017;
  - N = 64: H_64/64 ≈ 4.744/64 ≈ 0.074.

| Quantity | N = 96 | N = 64 |
|---|---|---|
| First-try collision probability per pack | ≈ 0.98 × 0.017 ≈ 1.7 % | ≈ 7.3 % |
| Packs in a first-try collision, of 64 | about 1 (one pair) | about 4.7 (two or three pairs) |
| Without the random start (all pick in one cycle): 1 - (1 - 1/N)^63 | 48 % | 63 % |

The random start window is what makes a cold start work.

**Detecting a collision in probation.** Per cycle, P(either pack detects) =
1 - (1 - q(1 - q))^2 = 1 - 0.8125^2 ≈ 0.34. The mean time to detection is about 3 cycles (about
50 ms). The chance of no detection within P = 32 cycles is 0.66^32 ≈ 2 × 10^-6.

**Join time** (C = 16 ms):

| Step | Time |
|---|---|
| Lock | about 0.1 s |
| Listen | 0.5 s |
| Random start (W = 64 cycles) | 0 to 1.0 s, mean 0.5 s |
| Probation | 0.5 s |
| Typical pack live at | about 1.1 to 2.1 s (mean about 1.6 s) |
| A colliding pack: detection + re-join (W = 8 cycles = 0.13 s) + probation | adds about 0.7 s |

At N = 96 the whole cast is seated in about 2 to 3 s. At N = 64 (no headroom) the last packs to
lose a collision have only one or two free positions left, so a third round may be needed, taking a
few seconds. N ≥ 1.25 × the number of transmitting packs is recommended.

**Second and later power-ons.** Each pack has a distinct remembered position and uses W = 2, so the
expected number of collisions is about zero; only new or moved packs contend. All packs are live in
about 0.1 + 0.5 + 0.03 + 0.5 ≈ 1.1 s.

**Steady state.** No collisions by construction, except between packs joining at the same time
(above) and hidden packs.

### Moving between base stations

Each carrier has its own independent set of positions. A pack is set to one carrier at a time. To
move, it stops transmitting on the old carrier (which releases its position implicitly), locks to
the new carrier, and runs the join with that carrier's remembered position, stored per key
fingerprint, as the preferred one. There is no handover signalling and no exchange of slot state
between base stations.

### Configuration split

| Item | Where it is set | Over the radio? |
|---|---|---|
| Name (shown on the pack) | Rack software or pack menu | Yes, addressed by pack ID |
| Input gain | Rack software or pack menu | Yes, addressed by pack ID |
| Limiter | Rack software or pack menu | Yes, addressed by pack ID |
| EQ | Rack software or pack menu | Yes, addressed by pack ID |
| Headphone volume limit | Rack software or pack menu | Yes, within a local maximum the pack enforces and the rack cannot raise |
| Mix number | Pack (default) or rack software | Yes, addressed by pack ID, while every mix is spread over the whole downlink burst |
| Mute | Pack or rack software | Yes, addressed by pack ID (the pack keeps sending status and silence) |
| Role: uplink off | Pack or rack software | Yes, as "uplink off" only |
| Role: uplink on | Pack button or menu, or wired dock | No |
| Slot preference (pack number) | Pack menu, or wired dock | No |
| Microphone routing to console input | Rack software only (drag-and-drop) | No; held in the rack, keyed by pack ID |
| System key and channel | Pairing (main radio), IR blast, or wired dock | Only in the pairing exchange |

**Over-the-air settings.** The settings sent over the radio are fixed fields of the downlink
codeword: the same codewords, constellation, code rate and interleaver as the audio, with no
separate control channel. Each setting record names its target pack by the 32-bit pack ID and
carries one setting and its value; a pack applies only records carrying its own ID. No record names
a time slot, a position, a sub-carrier or any other resource.

**Mix number condition.** A mix number sent over the radio maps a pack to a mix, not to a time or
frequency resource, because every mix is spread over every symbol and data sub-carrier of the
downlink burst. If an operating mode ever gave a mix its own symbols or sub-carriers, the mix number
would stop going over the air in that mode and would be set on the pack only. As a lower-signalling
alternative, only the mix labels are sent and the performer picks the mix on the pack.

**Role.** A pack has one of three roles: listen only (decodes and plays a mix, never transmits
audio), talk only (locks to the downlink for timing and transmits an uplink, with no mix played),
and both. The rack can turn a pack's uplink off over the radio; the pack then stops transmitting and
so releases its position. Turning the uplink on is done on the pack (a Talk-enable button or a menu
item) or by a wired dock. When the operator selects "talk" or "both" for a pack in the rack
software, the software records the wanted role in the pack's profile and shows "press Talk-enable
on the pack to confirm". Nothing is sent to the pack; the pack starts its join when the button is
pressed.

**Microphone routing.** Every uplink burst carries its pack ID, so the rack always knows which
pack's audio arrived in which position. The rack software shows each live pack (by its name) and the
console inputs (the rack's audio outputs, or channels of a digital output) and the operator patches
one to the other by drag-and-drop. The mapping from pack ID to console input lives in the rack. The
pack is told nothing about it: no console channel label and no routing information is sent. When a
pack moves to a different position after a collision or a power cycle, the routing follows its ID
without any action.

**Wired dock (optional).** A dock is a separate charger with a wired or contact connection to each
bay. It writes to the pack itself any of the pack-side items (uplink on, pack number or preferred
position, mix number) and the key and channel. What it writes is chosen by the bay or by the
operator, not computed from information the pack reports back. The pack may report its ID for
display. No step depends on the dock.

### Pairing

1. The operator opens the base station for pairing from the software (web page, desktop application
   or front panel). The base station accepts pairing for a fixed window, then closes it on its own.
2. The operator presses and holds the pack's pair button.
3. The pairing exchange runs over the main radio, the same radio that carries the audio. It carries
   only the system key (key material and key fingerprint) and the channel. It carries no slot,
   position, role or routing.
4. The pack stores the key and channel, locks to the downlink, and then behaves as any other pack:
   listen only until its uplink is enabled on the pack, and when enabled, it joins by listen, claim,
   keep.

Alternatives: a one-way infrared blast from the base station to the pack, about one second long,
carrying the channel, the key fingerprint and the pairing salt; or a wired dock. Both carry no slot.

### Operator workflow

**A mixed cast of 12 packs: 3 listen only, 6 talk only, 3 both.**

1. The operator opens pairing in the software and holds the pair button on each of the 12 packs in
   turn (or docks them). Every pack arrives as listen only.
2. In the software, the operator names each pack and sets its mix (for the 6 packs that play a mix),
   gain, limiter, EQ and headphone volume limit. These go out over the radio, addressed by pack ID.
3. For the 9 packs that transmit, the operator sets the role in the software, which shows "press
   Talk-enable on the pack to confirm", and presses Talk-enable on each of those 9 packs. Each one
   joins (about 1 to 2 s).
4. As each transmitting pack appears in the rack's table with its name, the operator drags it onto
   a console input. The 3 listen-only packs take no position and appear only with their downlink
   status.

**Adding a new pack.** A new pack is listen only by default and never transmits audio until its
uplink is enabled on the pack. Pairing a stray or wrong pack therefore cannot put an unexpected
transmitter on the channel or take a position.

**Replacing a pack.** The rack keeps a profile per pack ID: name, gain, limiter, EQ, headphone volume
limit, mix, wanted role and console-input routing. To swap a failed pack, the operator pairs the
replacement and copies the old pack's profile onto the new pack ID. The over-the-air settings go to
the new pack, the routing now points at the new pack ID, and if the profile's role transmits, the
software asks for Talk-enable to be pressed on the new pack. The old pack's position became free
when it went silent; the new pack joins by listening like any other.

**Whole cast powered on together.** Every pack locks, listens and joins on its own, as worked out
above: about 2 to 3 s for 64 packs on the first day (N = 96), and about 1.1 s on later days, when
every pack has a remembered position.

### Operator's view

The rack shows a table: position, pack ID, name (from the rack's own database, keyed by ID), state
(joining / live / collision / vacant), uplink signal-to-noise ratio and carrier offset, last heard,
and the source of the preferred position (number / dock / remembered / random). It can show a count
of free positions and raise an alarm when fewer than 10 % are free. Every operator action that
concerns positions is done on the pack, by dock, or by power-cycling a pack. Nothing goes out over
the radio as a slot indication.

### Control through one API

The rack carries one control API, reached over Ethernet and over USB (the USB port presents a
network device, so the same IP service answers on both). Discovery is by mDNS; the protocol is
request/response plus events. The rack serves its own web page from its flash memory for use
without an application, and a desktop application on the venue network or on a USB cable uses the
same API. The rack's front panel is one more client of it, so there is one settings model.
Everything in the configuration table, the pairing window, the routing and the operator's view is a
call or event on this API. Per-pack status (battery, levels, lock, signal quality) arrives in the
uplink status fields and is republished as events. The packs are never on the network and carry no
second radio for control.

## Variants and alternative embodiments

In every variant below, the base station still transmits no slot or position information of any
kind, and each pack still chooses, keeps and releases its own position.

### Numbers

- **Frame and cycle.** In other embodiments the frame is 0.5, 1, 2, 4, 5 or 10 ms, R is 1, 2, 4, 8,
  16 or 32, and the cycle C = R × frame length is from 1 ms to about 100 ms.
- **Positions.** In other embodiments U is 1 to 64 uplink slots per frame and N = U × R is from 2 to
  256 or more. N is preferably at least 1.25 times the largest number of transmitting packs.
- **Number of packs.** From 1 to 64 transmitting packs per carrier, or more on several carriers,
  each carrier with its own position space.
- **Listening window.** L_join from 4 to 256 cycles (about 50 ms to several seconds), always longer
  than T_hold.
- **Outage hold.** T_hold from 50 ms to 2 s; the resume check from 1 to 8 cycles.
- **Random start.** W from 16 to 256 cycles for a cold start, 1 to 4 with a preferred position, and
  2 to 32 after a lost collision. The start may be drawn in frames or slots rather than cycles.
- **Probation.** P from 8 to 256 cycles; skip probability q from 1/16 to 1/2; or a fixed
  pseudo-random skip pattern derived from the pack ID, in place of independent draws.
- **Steady-state skip-listen.** Once per 1 s to 60 s, or turned off.
- **Energy threshold.** 3 to 15 dB above the measured noise floor, or an absolute level; measured on
  the training symbol, the whole burst, or a correlation against the known training sequence; or a
  position counted as busy when a valid pack ID other than the pack's own is decoded in it.
- **Pack ID.** 16, 24, 32, 48 or 64 bits; a hash of the serial number, the serial number itself, or
  a random value drawn at first power-on and stored.
- **Base station vacant display.** Silence from 0.2 s to 10 s.

### Radios and links

- In other embodiments the uplink is single-carrier (GFSK, 4-GFSK, FSK, MSK, PSK or QAM bursts
  with a preamble and sync word) instead of OFDM, and the downlink is single-carrier or OFDM; the
  position timing is still derived from the received downlink.
- Bands: UHF television band (470 to 698 MHz), 900 MHz, 1.4 GHz, 1.8 GHz, 2.4 GHz or 5 GHz bands,
  with channel widths from 200 kHz to 20 MHz.
- Radio chips: any transceiver or software-defined radio that can measure the received energy in a
  time window, for example sub-GHz transceivers, OFDM modems in programmable logic, or integrated
  RF front ends with a digital baseband.

### Products

The same method serves intercom beltpacks (talk and listen to a base station), wireless
microphones with a return monitor feed, in-ear monitors with a talkback microphone, instrument
transmitters, stage-manager and camera talkback, tour-guide and interpretation systems with a
question microphone, and assistive listening systems with a response channel.

### Alternatives for each choice

- **Preferred position source.** Pack-set number, dock-written position, remembered position per
  key, or a hash of pack ID and key, in any order of precedence, or none (random only).
- **Busy pack-set number.** Strict (stay silent and show the conflict) or fallback (take a random
  free position).
- **Keeping while muted.** A status-and-silence burst, or a burst at reduced payload with the same
  training symbol, so the position measures as occupied.
- **Collision resolution.** The detecting pack leaves; in other embodiments the pack that detects a
  collision also waits a random number of cycles before re-joining, or takes the next free position
  in a pack-specific order.
- **Over-the-air settings.** Any subset of name, gain, limiter, EQ, headphone volume limit, mix
  number, mute and uplink off; or none, with all settings on the pack.
- **Mix selection.** Mix number sent over the radio, mix number set on the pack, or mix labels sent
  and chosen on the pack.
- **Uplink enable.** A dedicated Talk-enable button, a menu item, a switch, detection of a
  plugged-in microphone or instrument, or a wired dock.
- **Pairing.** Over the main radio with a held pair button, a one-way infrared blast, or a wired
  dock; the window lasts from 10 s to several minutes.
- **Control.** Web page only, desktop application only, both, or a control surface on the front
  panel, all on one API; transport Ethernet, USB network device, or both.
- **Routing.** Drag-and-drop, a list or matrix view, or automatic routing of new packs to the next
  free console input, always held in the base station and keyed by pack ID.

### Alternatives not used

The following are known ways to do parts of this job. They are not part of the method described
here: the base station assigning, granting or announcing slots; a roster of slots, or any table
from slots to devices, sent to the packs; a per-slot acknowledgement, receipt or detection bitmap;
a busy/free map; a shared join, contention or administration slot in the frame; a slot or
reservation number inside the uplink burst; a second control radio (2.4 GHz or Bluetooth Low
Energy) in the packs; a dock that computes the configuration from information the pack reports; and
an infrared link that carries a slot.

## Keywords

two-way bodypack; in-ear monitor; wireless microphone; talkback; intercom beltpack; time-division
duplex; TDMA uplink; self-organising slot selection; dynamic channel selection; listen before
transmit; random start delay; implicit reservation; reservation ALOHA; slot keeping; collision
detection by skip-listening; no slot assignment; no acknowledgement; pack identifier; outage
protection; configuration addressed by device identifier; uplink enable on device; pairing window;
pair button; infrared pairing; wired dock; console routing by device identifier; drag-and-drop
patching; control API; web interface; desktop application; Ethernet; USB network device; OFDM;
UHF television band
