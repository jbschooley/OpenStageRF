---
title: "Host-generated channel plans for wideband wireless audio carriers: spread groups across the band and compact groups in four-TV-channel windows, intermodulation products as width sums, a band floor held at the -40 dB skirt plus a margin, and firmware tables with precomputed two-radio pair advice that the operator picks from"
author: "Anonymous"
date: "2026-10-16"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Frequency planning for wireless audio transmitters whose carriers are wide (about 1 to 3 MHz, for
example multichannel in-ear-monitor carriers or wireless multichannel audio systems) in shared
spectrum such as the UHF television band. The methods concern how sets of mutually compatible
channels ("groups") are computed for each radio mode, how they are carried into transmitter and
receiver firmware as fixed tables, how a lower band edge is respected with margin, and how the
compatibility of the two carriers of a two-radio transmitter is shown to the operator as advice.

## Background and problem

Narrowband wireless microphone and in-ear systems are planned from group tables: each group is a
list of frequencies that can all run at once without third-order intermodulation products landing
on one another. Those tables treat a carrier and its products as points (a frequency plus a
guard), which is adequate for carriers of 200 kHz or less.

Wide carriers break that model. The intermodulation product of carriers that each occupy 1.3 MHz
is not a point: as each source can be anywhere in its own band, a third-order product `2f1 - f2`
occupies `2 * W1 + W2`, 3.9 MHz, and a fifth-order product 6.5 MHz. Groups of wide carriers are
therefore small, and their size depends strongly on the mode's width and on how the products are
modelled. Each radio mode needs its own tables. A product that only grazes a channel edge must
still count.

The lower band edge needs care too. The US TV band for these devices starts at 470 MHz. A carrier
whose declared occupied bandwidth ends at 470.000 MHz may still have its -40 dB skirt below it,
and the declared widths of new modes are often simulations or coarse bench sweeps rather than
analyser measurements.

Finally, a transmitter in the field should not compute any of this. Intermodulation searches are
costly, and a transmitter that picks or changes its own frequencies, or changes how it drives its
radios because of their spacing, takes over a choice that belongs to the operator.

## Summary

- A host program, never the transmitter or the receiver, computes group tables per radio mode
  ("profile") and per regulatory region, and writes them as text tables that a build step compiles
  into firmware constants. The firmware contains no planning code and does no intermodulation
  arithmetic.
- Carriers have a centre and a width (declared occupied, -30 dB and -40 dB). An intermodulation
  product `sum(k_i f_i)` (with `sum(k_i) = 1`) occupies `sum(|k_i| W_i)` centred on
  `sum(k_i f_i)`. A set of carriers is compatible when every term (every carrier pair, and every
  product against every carrier that is not one of its sources) has an edge-to-edge gap at least
  its guard.
- Two kinds of group per profile: **spread groups** `G1..Gn`, each the largest compatible set found
  over the whole planning span (470-663 MHz cut to the region), among candidates at least half an
  occupied width from every channel of earlier spread groups, at most 12 groups of at least 4
  channels, numbered by size; and **compact groups** `C1..Cn`, one per window of four consecutive
  TV channels (24 MHz), each holding as many channels as the window can, packed as closely as the
  guards allow, for venues where only part of the band is clear.
- A floor: a centre is refused unless its widest known edge (the largest of the occupied, -30 dB
  and -40 dB widths) is at least 100 kHz above 470.000 MHz. The tables record the lowest centre this
  allows for each profile.
- Each firmware table lists every channel its groups use, the groups, and the sparse list of channel
  pairs that two radios of one transmitter should not run together, with the worst margin. A lookup
  returns, for two radios' channels, "same channel", "compatible", "incompatible (margin)" or "not
  in the table". This is advice shown to the operator; the transmitter runs whatever the operator
  picks.
- The operator picks the group, the channel and the radio mode. Nothing in the transmitter or
  receiver picks, ranks or changes a frequency from the tables, and no group or channel number is
  ever transmitted.

## General form of the method

1. Describe each radio mode as data: tuning ranges, channel raster, declared occupied width, -30 dB
   and -40 dB widths, a lowest permitted edge, an edge margin, and guards for each kind of
   interaction (carrier to carrier, third-order two- and three-transmitter products, fifth-order
   two- and three-transmitter products, seventh order, forbidden spans).
2. Describe each region as data: band segments, TV channel numbers and edges, which device classes
   may operate where, the rule that a wideband carrier stays inside one TV channel, power limits.
3. Generate candidate centres on the raster in each placement region (a TV channel, or a segment
   without TV channels) at a chosen step, keeping only centres that the region and the device
   allow and whose widest known edge clears the lowest permitted edge by the margin.
4. Find, by a deterministic search, the largest set of candidates in which every term has a
   non-negative margin, breaking ties by the largest worst margin.
5. Build spread groups by repeating step 4 over the whole span, each time excluding candidates near
   channels of the groups already found, until a group count or a minimum group size is reached;
   number them by size.
6. Build compact groups by tiling the span with windows of a few TV channels and, in each, finding
   the largest set and then the shortest run of candidates from the window's bottom that still
   holds a set that large.
7. For every two channels that the profile's groups use, run the same compatibility check and
   record the pairs that fail with their worst margin.
8. Write per profile and region a table of: the channel list, the incompatible-pair list, the
   groups with the TV channels they use, and the lowest permitted centre. Compile the tables into
   the firmware of transmitters and receivers.
9. On the transmitter, let the operator choose, per radio, a group and a channel of the table for
   the radio's mode. Show the pair advice for the two radios' channels as a warning only. On the
   receiver, use the tables only to name the frequency it is on.

Each of the following is also disclosed on its own and in any combination:

- Modelling an intermodulation product of wide carriers as a band whose width is the weighted sum
  of its sources' widths, with the guard applied edge to edge beyond it, the guard being the
  victim's.
- Group tables per radio mode for wide carriers, of two kinds: groups spread across the whole band
  and groups packed into a window of a few TV channels.
- Making later spread groups keep a distance from earlier groups' channels so that the groups are
  disjoint and differ.
- Packing a compact group toward the bottom of its window by searching for the shortest run of
  candidates that still holds the largest set.
- A lower band floor applied to the widest known skirt (the -40 dB width) plus a fixed margin, not to
  the declared occupied width, with the lowest legal centre stored in each table.
- Firmware tables that carry only the incompatible pairs (sparse) with their margins, looked up by
  binary search with no frequency arithmetic in the firmware.
- Pair advice of four kinds (same channel, compatible, incompatible with margin, not in the table)
  for the two radios of one transmitter, shown as advice only.
- Storing a radio's pick as a hash of region, profile and group plus the channel frequency, so that
  a regenerated table either still contains that channel or the pick is dropped and the radio uses
  its configured frequency; it is never moved to another channel.
- Tables generated with no venue input, and venue plans (TV channels the operator excludes,
  forbidden spans, other systems' carriers) handled in the host tool.
- A planning engine that is device-agnostic and deterministic (integer hertz, no randomness), so
  that reimplementations can be checked byte for byte against the generated tables.

## Detailed description of one embodiment

The following is one example of the general form.

### Carriers, products and terms

A carrier `i` has centre `f_i` and width `W_i`. Which width stands for a carrier in product spans
is an option: the declared occupied width (the default), the -30 dB width, or zero (point products,
the narrowband convention, in which a centre-to-centre margin `m` on a victim of width `B` becomes
the guard `m - B/2`).

| Kind | Product | Span |
|---|---|---|
| 3rd order, 2 transmitters | `2f1 - f2` | `2 W1 + W2` |
| 3rd order, 3 transmitters | `f1 + f2 - f3` | `W1 + W2 + W3` |
| 5th order, 2 transmitters | `3f1 - 2f2` | `3 W1 + 2 W2` |
| 5th order, 3 transmitters | `3f1 - f2 - f3`, `2f1 + f2 - 2f3` | `3W1+W2+W3`, `2W1+W2+2W3` |
| 7th order, 2 transmitters | `4f1 - 3f2` | `4 W1 + 3 W2` |

Products of four or more transmitters and of the ninth order and above are not modelled.

A set is checked as a list of terms, each with a margin (edge-to-edge gap minus guard); the set is
compatible when every margin is at least 0:

- **Carrier to carrier:** every pair; the gap is between the two occupied spans; the guard is the
  larger of the two devices' carrier-to-carrier guard.
- **Product on victim:** every product of the enabled kinds against every carrier that is not one of
  its sources; the gap is between the product span and the victim's occupied span; the guard is the
  victim's guard for that kind (susceptibility belongs to the receiver). A product is never checked
  against its own sources: a product of `f1` and `f2` reaches `f1` only when the carriers are closer
  than about twice their width, which the carrier-to-carrier guard covers.

Terms made only of other systems' fixed carriers are skipped. The worst margin of a set is its
smallest term margin, reported with the limiting term.

Default guards (edge to edge, beyond the full product spans):

| Guard | Default |
|---|---|
| carrier to carrier | 300 kHz |
| 3rd order, 2 and 3 transmitters | 100 kHz |
| 5th order, 2 transmitters | 0 (the span alone) |
| 5th order, 3 transmitters; 7th order | not checked |
| forbidden spans (for example harmonics of the device's own clocks) | 100 kHz |

These are design values, not bench results.

### Region rules (US)

The region tables encode, from 47 CFR 15.236, 74.802, 74.861 and 73.603: TV channels 14-36
(470-608 MHz) in 6 MHz channels; channel 37 (608-614) excluded; 614-616 MHz open to microphones
but not to wideband multichannel systems; 657-663 MHz; a wideband carrier of up to 6 MHz must sit
entirely inside one TV channel; power limits (50 mW EIRP up to 1 MHz, 100 mW above, 20 mW in the
guard band and duplex gap; 250 mW conducted for a Part 74 licensee in 470-608 MHz, who also has
653-657 MHz). A second region adds the licensee's bands. A 25 kHz raster is used for every profile.

### Device profiles and the floor

| Profile (example modes) | Occupied | -30 dB | -40 dB | Lowest centre |
|---|---|---|---|---|
| 4-GFSK, 1 Mb/s, narrow PHY | 1.3 MHz | 1.075 | 1.35 | 470.775 MHz |
| 4-GFSK, 1 Mb/s, wide PHY | 2.05 | 1.425 | 2.025 | 471.125 |
| 4-GFSK, 2 Mb/s | 2.45 | 2.15 | 2.525 | 471.375 |
| 2-GFSK, 1 Mb/s | 2.3 | 2.025 | 2.4 | 471.300 |
| 4-GFSK direct-mode stream on a sub-GHz transceiver | 1.3 | 1.3 | 1.3 | 470.750 |
| narrower stream mode on the same transceiver | 0.9 | 0.9 | 0.9 | 470.550 |

The widths are declared widths from mask simulations and coarse RSSI sweeps, not analyser
measurements. The floor therefore sits on the widest known edge with a margin:

```
widest(d)       = max(occupied, w30, w40)
place(d, f)     refuses f if f - widest(d)/2 < min_edge + edge_margin      # min_edge = 470.000 MHz, margin 100 kHz
lowest_centre(d) = ceil_to_kHz(min_edge + edge_margin + widest(d)/2), then up to the raster
```

So the 1.3 MHz narrow PHY, whose -40 dB width is 1.35 MHz, starts at 470.775 MHz (lowest -40 dB
edge 470.100), and the 2.05 MHz wide PHY at 471.125 MHz. The same
check guards a hand-typed frequency in the control interface and the configured frequency in the
firmware build. Nothing is planned below 470 MHz even where the rules would allow it.

### Candidates and the search

Candidates: inside each placement region (a TV channel for a wideband carrier,
otherwise a band segment), the lowest legal centre, then every `step`, then the highest legal
centre; each on the raster and passing the placement check (tuning range, floor, band, device class, width,
channel fit, excluded channels, forbidden spans). A candidate that conflicts with a fixed carrier
is dropped.

Best set: depth-first branch and bound in frequency order. It maximises the number of
carriers, then the worst margin. Forward checking keeps, at each level, only the candidates that
still fit, with their incremental margins. The count bound is the smaller of that list's length and
an exact spacing bound (the most candidates that fit at `occupied + carrier_guard` apart). Margins
only fall as carriers are added, which prunes ties. The first descent is the greedy lowest-first
fill, so a search stopped by its budget still returns a compatible set. Integer hertz throughout,
no hashing, no randomness and no floating point: the same inputs give the same tables. On a
15-candidate window the result equals brute-force enumeration of all subsets. A result is marked
`best` when the search finished and `budget` when it hit its budget.

### Spread groups G1..Gn

```
G := []
loop:
    cands := candidates(span = 470-663 MHz cut to region, step = 250 kHz)
             minus those within 0.5 * occupied (centre to centre) of any channel in G
    s := best_set(cands, budget = 400 000 checks)
    if |s| < 4 or |G| = 12: stop
    G.append(s)
sort G by size, largest first (stable); name G1, G2, ...
```

Every group is a set of channels that can all run at once, so any two channels of a group are
compatible for a two-radio transmitter, and one group serves several transmitters. No channel is in
two spread groups. The largest group of each profile reaches both ends of the span (a channel
within 10 % of the span from each end); later groups are found among what earlier ones left.

### Compact groups C1..Cn

```
for each window of 4 consecutive TV channels (24 MHz), tiled from the lowest usable channel,
        and each segment without TV channels as its own window:
    cands := candidates(window, step = 100 kHz)
    n := |best_set(cands)|
    find, by binary search, the shortest prefix cands[0..j] whose best set still has n channels
    if n >= 2: group := best_set(cands[0..j])
name in frequency order C1, C2, ...
```

No channel is in two compact groups; a channel may be in one spread and one compact group. Channels
of a group are numbered `ch1..` by frequency. Each group lists the TV channels it uses.

### Generated groups (US, unlicensed region)

| Mode (occupied) | Spread groups (channels each) | Compact groups (channels each) | Channel range (MHz) |
|---|---|---|---|
| 1.3 MHz stream mode | 10: 6, 6, 5, 5, 5, 5, 4, 4, 4, 4 | 3: 4, 4, 2 | 470.750-524.900 |
| 0.9 MHz stream mode | 12: 7, 6 (x8), 5, 5, 5 | 3: 5, 5, 3 | 470.550-524.750 |
| 4-GFSK 1 Mb/s wide (2.05) | 12: 7, 7, 7, 7, 6 (x5), 5, 4, 4 | 7: 3 (x6), 2 | 471.125-661.775 |
| 4-GFSK 1 Mb/s narrow (1.3) | 12: 9, 9, 9, 8 (x6), 7, 7, 7 | 7: 4 (x5), 3, 2 | 470.775-662.350 |
| 4-GFSK 2 Mb/s (2.45) | 12: 7, 6 (x6), 5, 5, 5, 4, 4 | 7: 3 (x5), 2, 2 | 471.375-661.475 |
| 2-GFSK 1 Mb/s (2.3) | 12: 7, 7, 7, 6 (x5), 5, 5, 4, 4 | 7: 3 (x6), 2 | 471.300-661.150 |

(The two stream modes are on a transceiver that cannot tune above 525 MHz.) Example, 1.3 MHz narrow
PHY: `G1` = 470.775, 472.525, 480.150, 502.900, 521.150, 578.650, 593.150, 657.650, 662.350 MHz
(TV channels 14, 15, 19, 22, 32, 34 and the duplex gap); `C1` = 470.775, 472.375, 484.950,
489.250 MHz (channels 14, 16, 17, about 18 MHz). On an earlier set of widths, twenty times the search
budget gave the same largest-group sizes for all but one mode (one more channel), so group size is
limited by the mutual compatibility of wide carriers rather than by the search. A two-radio transmitter needs two
channels, so one group covers two to four transmitters.

Generating all tables of seven profiles in two regions took about 60 s of CPU time on a desktop
computer (measured).

### Firmware tables

One text file per profile and region, integer kHz only (so the build step parses no decimals):

```
region = "us_part15"
profile = "<mode name>"
radio_profile = "<radio configuration name>"
occupied_khz = 1300
lowest_khz = 470775            # the floor's lowest centre
provisional = true
channels_khz = [470775, 471525, 472375, ...]      # every channel the groups use, ascending
incompatible = [[0, 1, -850], [1, 2, -750], ...]   # [a, b, margin_khz], indices a < b, sorted
[[group]]
name = "G1"
kind = "band"                 # band (spread) | compact
tv_channels = [14, 15, 19, 22, 32, 34]
channels_khz = [470775, 472525, 480150, 502900, 521150, 578650, 593150, 657650, 662350]
```

The incompatible list is made by running the full compatibility check on every pair of the table's
channels. With two carriers no product falls on a third carrier, so under the default guards a
pair fails only on the carrier-to-carrier term (centres closer than `occupied + 300 kHz`, 1.6 MHz
for 1.3 MHz modes) and the margin is the shortfall; running the full check keeps the table right if
the guards or model change. Within a group every pair is compatible by construction, so only pairs
across groups can be listed. Storing only the incompatible pairs (4 bytes each with margin) is
smaller than a full bit matrix and carries the margin: 132 pairs (528 bytes) against 819 bytes for
a bit matrix over 115 channels.

| Mode | Channels | Groups | Pairs checked | Incompatible | Flash (estimate) |
|---|---|---|---|---|---|
| 1.3 MHz stream mode | 56 | 13 | 1 540 | 73 | 1 288 bytes |
| 0.9 MHz stream mode | 79 | 15 | 3 081 | 101 | 1 654 |
| 4-GFSK 1 Mb/s wide | 87 | 19 | 3 741 | 90 | 1 807 |
| 4-GFSK 1 Mb/s narrow | 115 | 19 | 6 555 | 132 | 2 241 |
| 4-GFSK 2 Mb/s | 80 | 19 | 3 160 | 87 | 1 742 |
| 2-GFSK 1 Mb/s | 83 | 19 | 3 403 | 89 | 1 769 |

All fourteen tables (two regions) are about 23 kB. They are generated with no venue input.

### Pair advice

```
pair(table, a_khz, b_khz):
    if a_khz = b_khz:                                     return SameChannel            # allowed, warn
    i := binary_search(table.channels_khz, a_khz); j := binary_search(..., b_khz)
    if either is missing:                                 return NotInTable             # hand-entered: not checked
    (i, j) := (min, max)
    if (i, j) found by binary search in table.incompatible: return Incompatible{margin_khz}   # warn
    return Compatible
```

No arithmetic on frequencies. The two radios of a transmitter use the same profile's table (the
channel plan does not offer different modes on the two radios), so pairs never cross tables.

### How the tables are used

- **Operator picks.** The operator picks, per radio, the group and the channel (and the radio mode)
  from the control application, the web interface or the front panel. Nothing picks, suggests or
  ranks a group or channel automatically.
- **Advice only.** The pair advice and the compatibility of hand-entered frequencies are shown as
  warnings in the control application and web client. The transmitter does not change how it runs
  its radios because of their spacing; it runs what the operator entered, and each carrier follows
  its own retunes independently.
- **Stored pick.** A radio's pick is stored as a hash of `region/profile/group` plus the channel
  frequency. After a firmware update with regenerated tables, either the channel is still in that
  group or the pick is dropped and the radio uses its configured frequency; it never moves to
  another channel.
- **Scan.** A scan on the transmitter sweeps the channels of the group shown and plots each
  channel's own reading for the operator; it decides nothing.
- **Receivers.** A receiver holds the same tables only to name the frequency it is on ("G5 ch2") on
  its status screen. It does not use them as a recovery or backup list: its recovery order is its own
  (stored, last, its own history, a full sweep).
- **Nothing on air.** Group and channel numbers, tables and profile names are never transmitted. A
  retune carries only the new frequency and the key fingerprint.
- **Venues.** For a particular venue the host tool takes the TV channels the operator ticks to
  exclude, forbidden spans and other systems' carriers (as fixed carriers that are both sources and
  victims) and plans with them; the firmware tables stay venue-independent.

### Ports and checks

The engine is a library with no allocation and no operating-system dependency, so it can be built
for a web page as well as the host; ports in other languages are checked against shared test
vectors (generated plan and table data) rather than against the library's API. A port is correct
when it regenerates the committed tables byte for byte. Tests check, among other things: every
group compatible and legal; no planned edge below the floor; spread groups ordered by size, at
least 4 channels, disjoint, the largest reaching both band ends; compact groups inside one window,
at least 2 channels, disjoint; the compiled firmware tables' pair advice equal to the engine's
verdict on every pair of every profile's channels; determinism.

## Variants and alternative embodiments

- **Product model.** In other embodiments the product span uses the -30 dB or -40 dB widths, a
  fraction of the width-sum, or point products with centre margins; fifth-order three-transmitter and
  seventh-order products are enabled; products of four transmitters are added.
- **Guards.** In other embodiments the carrier-to-carrier guard is 0-1.5 MHz, third-order guards 0-500
  kHz, fifth-order 0-300 kHz, set per device, per victim or from bench measurements.
- **Groups.** In other embodiments there are 4-32 spread groups with a minimum size of 2-8 channels,
  the exclusion distance between spread groups is 0.25-2 occupied widths, the spread-group step is
  25-500 kHz, compact windows are 2-8 TV channels (12-48 MHz) or fixed spans of 8-40 MHz, and compact
  groups are packed toward the top or centre of the window instead of the bottom.
- **Search.** In other embodiments the search is an integer linear program, a SAT/constraint solver,
  simulated annealing or a greedy fill with local improvement, run until proven optimal or to a budget
  of 10^4 to 10^8 checks; ties are broken by the sum of margins or by spectral spread.
- **Floor.** In other embodiments the margin is 0-500 kHz, the floor uses the -30 dB, -40 dB or
  -60 dB width or a measured mask, and an upper floor (for example below 608 MHz or 663 MHz) is held
  the same way.
- **Regions and bands.** In other embodiments the tables cover EU, UK, Australian or Japanese UHF
  bands (to 694-698 MHz), 941-960 MHz, 1.4 GHz, 1.8 GHz or 2.4 GHz, with 6, 7 or 8 MHz TV channels.
- **Tables.** In other embodiments the tables are JSON, CBOR or binary; the pair list is a bit matrix,
  a hashed set or ranges; the advice also covers three or four radios of one transmitter, or radios
  of several transmitters in one system.
- **Modes.** Any carrier width from 200 kHz to 8 MHz, any modulation (2-GFSK, 4-GFSK, 8-FSK, OQPSK,
  OFDM), any radio (for example a Si4463, an EFR32FG23 or an FPGA modem).
- **Uses.** In-ear monitors, wireless microphones, wireless multichannel audio systems, intercom,
  assistive listening.

Alternatives not used in this design: running the planning engine or any intermodulation arithmetic
in the transmitter or receiver; a transmitter that picks, suggests or ranks a channel or group, or
changes its radios' behaviour because of their spacing; assigning frequencies on purpose to
intermodulation products; deciding occupancy from a scan or thresholding scan levels into exclusions;
estimating band-wide occupancy from a subset of measurements; TV exclusion by a distance ring or a
computed protection radius; automatic deployment of computed frequencies to transmitters or
receivers; a shared server that takes and records coordination requests; transmitting group or
channel tables, or a backup channel list, to receivers.

## Keywords

frequency coordination; channel plan; group table; intermodulation; IMD; third-order product;
wideband carrier; wireless multichannel audio system; WMAS; in-ear monitor; UHF TV band; 470 MHz;
band edge; spectral mask; -40 dB skirt; compatible set; branch and bound; firmware table; pair advice;
two-radio transmitter; 47 CFR 15.236
