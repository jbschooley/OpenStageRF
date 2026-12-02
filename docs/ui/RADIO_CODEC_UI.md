# Mixes, radios and air settings: rack UI spec (draft 2)

Status: **proposal, 2026-10-16.** Full-product proposal; the implemented Pico bench subset is described in the D71 refinement below. Draft 2
replaces draft 1 (c604df9f) and is built around Jacob's own flow (§0). Tags:

- **[J]**: Jacob's decision or design, as relayed on 2026-10-16. Followed as given.
- **[code]**: read from `private/next` (8e5541da) or computed by calling it
  (`osrf_link_mode::LinkMode::bits_per_block`, `fits_profile`, `latency_us`).
- **[M]**: measured on a bench, source named. **[S]**: simulated (WMAS mask model).
- **[calc]**: arithmetic from the formats. **[U]**: unverified estimate or design figure.
- **[P]**: a detail proposed here, for Jacob to accept or change.

**Codec decision update, 2026-10-22 (D73):** the older naming/capacity proposals
in §1 are historical where they conflict with this table. The October 17
listening decision chose High quality at 528/264 kb/s; Max quality now has a mono
member too. These modes are source/simulation work, not installed bench controls.

| Mode | Stereo codec/rate | Mono codec/rate | Maximum on 1 Mb/s | Maximum on provisional 2 Mb/s |
|---|---|---|---|---|
| High quality | `sb528hq`, 528 kb/s | `sb264hqm`, 264 kb/s | 1 stereo or 2 mono | 3 stereo or 6 mono |
| Max quality | `sb768rs_m168`, 768 kb/s | `sb384maxm`, 384 kb/s | 1 stereo or 2 mono | 2 stereo or 4 mono |

Max mono's fixed allocation `[10,8,8,6]` is a new candidate, not a previously
listened-to codec. Both modes require the ten-bit engine at both ends. Capacity
is validated against complete registered rows, including shared error protection,
resync and control bits; processor limits can reduce it. See
[HQ implementation and qualification](../codec/hq_modes.md#max-quality-mono-extension-2026-10-22).

**Naming.** No product or brand name in a user-facing string; `<Product>` stands for one. The web
UI's `<title>` ("OpenStageRF Rack") becomes `<Product>`.

**Bench refinement, 2026-10-22 (D71, Jacob):** the Pico home overview uses all
available grid height, with one frequency header per physical radio. Two mixes
are side by side; three use two above one full-width tile; four use 2×2. Two radios
have independent left/right columns. Up from a top mix focuses its radio header;
Center opens per-radio settings. An explicit group/channel may appear as a small
secondary line below the frequency (refining the earlier picker-only restriction).
The current bench permits explicit frequency edits with Apply/readback; fixed
mode/layout controls remain read-only. D69 keeps Show Lock disabled by default.
See `PICO_RACK_IMPLEMENTATION.md` for implementation evidence and limits.

**Revised physical UI policy, 2026-10-22 (D72, Jacob):** modular presentation
components, cleaner proportional type, tighter grids and borderless scrolling
lists. Back commits a completed physical editor; level/mute submit immediately.
Only capacity-loss mode changes need confirmation, and overflow mixes remain
inactive with settings. The web Apply flow stays. Generated previews must be
reviewed before flashing. This is a preview/integration checkpoint, not an
installed firmware claim; see [PANEL_DESIGN_SYSTEM.md](PANEL_DESIGN_SYSTEM.md).
This partially refines §0 step10 / §4 and the D71 bench Apply wording; host
validation/readback, manual operator choices and RF rules still apply.

**Terminology [J].** **Mix**: what a pack hears. **Input**: a source. **Frequency**: the RF
setting. **Group/Ch**: in the frequency picker and, under D71, secondary header text when an explicit selection is available. **Slots**: capacity on a radio (a mono
mix takes 1, a stereo mix 2). The UI does not say "link mode", "profile", "carrier" or "layout";
those are API and code words.

**Operator-choice constraints.** §9 cross-references every
screen; §9.2 lists what needs Jacob's decision. Where Jacob's flow meets a constraint, both
the flow and a conservative variant are designed and the point is flagged, not silently changed.

Sources: draft 1's sources (`core/link_mode`, `air-2m-quad`, `one-codeword`, `carrier_fit.md`,
`hq_presets.md`, `mode_profile_id.md`, `docs/control/API.md`, `core/control`, `core/ui`,
`web/control`, `chanplan-ui` C13 and `docs/rf/channel_plan.md`, `PLATFORM_PLAN.md`,
`OpenStageRF-Hardware/docs/radio_modes_ship_plan.md`, memory notes). Branch `layouts-any` and the stable-mix-id work are being built elsewhere;
neither was read, so what this spec assumes of them is listed in §8 (`layouts-any`'s bullet
updated 2026-10-16 from what that branch built).

---

## 0. Jacob's flow, in short [J]

1. **One modulation and one codec for all radios and all mixes, for now.** No per-radio
   profiles in the UI.
2. **Mixes tab.** *Simple*: one dropdown of descriptive quality / latency / range modes ("Max
   quality", "High quality", ...); at least one meets WMAS ≥ 3 audio channels per MHz; named by
   trade-off only. *Advanced*: separate modulation and codec choices. The radio boxes then accept
   as many slots as fit.
3. **A box per radio** (side by side; stacked on a phone): RF power and the carrier's occupied
   edges at the top, Frequency (or the Group/Ch picker), an on/off switch. Below, the slots: add a
   mono (1 slot) or stereo (2 slots) mix, drag to reorder within a box and between radios. Each
   mix: name (8 characters, A-Z a-z 0-9 space -), input dropdown, level, mute, meters,
   headphone cue.
4. **Stable mix ids** in the labels block: a pack follows its mix, not the slot, through
   reorders.
5. **Moving a mix to the other radio** loses packs on the old radio unless retuned: warning on
   drag now; an optional "packs follow" mode (flag F3).
6. **Deactivated** section at the bottom: mixes that don't fit a new mode go there (not
   deleted); also a parking area. Input-module changes keep assignments by stable references.
7. **Presets**: save and restore layouts; on recall, "apply on current frequencies" (default) or
   "also restore frequencies".
8. **Two-radio warnings**: too close / intermod is a warning until fixed; conflicting channels
   are red in the Group/Ch picker; advice only.
9. **Matrix tab**: inputs down the side, sends across the top, two columns per stereo send,
   linked by default; several inputs per send sum.
10. **Apply** for anything that changes the air format, with a summary; routing, names and
    levels are live; **Undo** of the last Apply.
11. **Show lock**, on by default.
12. **Pairing** button starts IR pairing; **spectrum scan** view where the operator may click a
    frequency to pick it.
13. **Mixed radio cards**: only modes every installed card supports; a card that can't do the
    chosen mode is greyed with the reason.

---

## 1. Modes (modulation + codec)

### 1.1 What a mode is

A mode is one modulation (a radio profile, never named on air) plus one codec family
(codec pair and error protection). Every enabled radio runs the same mode [J]. The **layout** of
each radio (which slots hold mono or stereo mixes, in which order) follows from the mixes in its
box. On air, mode + layout is one link profile per radio (`family << 8 | layout`; the beacon
names it, MP2).

Slots per radio and what fits [code/calc; 287 bits for mixes per block at ~1 Mb/s, 615 at the
provisional ~2 Mb/s of `air-2m-quad`]:

| Codec (advanced name) | Bits per mix, stereo / mono | 1 Mb/s: slots; most stereo / mono | 2 Mb/s: slots; most stereo / mono | Latency, design | Note |
|---|---|---|---|---|---|
| Standard (`standard`) | 143 / 71 | 4; 2 / 4 | 8; 4 / 8 | 1.61 ms | Blind-tested choice, 2026-10-15 |
| Clear (`clear`) | 143 / 71 | 4; 2 / 4 | 8; 4 / 8 | 1.61 ms | Standard with one more protected bit; for good signal |
| Low latency (`low_latency`) | 136 / 72 | 4; 2 / **3** | 8; 4 / 8 | 1.11 ms | Detection only; 4 mono = 288 of 287 bits, refused by the transmitter |
| Fastest (`direct`) | 136 / 71 | 4; 2 / 4 | 8; 4 / 8 | 1.07 ms | Fade issue open (carrier_fit) |
| Protected (`range`) | 132 / 70 | 4; 2 / 4 | 8; 4 / 8 | 1.94 ms | Every bit protected |
| High rate (`sb768rs_m168`, lab) | 285 / 71 | 2; 1 / — [U: no mono high-rate codec] | 4; 2 / — | ~1.6 ms [U] | Rated "better" by ear; needs a family |
| Uncompressed (`pcm`, lab) | 615 / none | none | 2; 1 / 0 | 1.07 ms | Simulation only |

A box fills by **bits, not by a slot count**: it accepts a mix when the resulting row of the
layout table exists and fits (`fits_profile`). The slot meter displays that. For every codec but
Low latency and High rate, "4 slots" and "fits" agree at 1 Mb/s (1 stereo + 2 mono: Standard 285,
Low latency 280, Fastest 278, Protected 272 of 287 [calc; Standard also checked in code]). Where
they differ the box says why ("4 mono do not fit in Low latency: 288 of 287 bits").

Modulations [ship plan; draft 1 §1.1]:

| Modulation (advanced name) | Radio profile | Width | Knee at BER 1e-4 | Status |
|---|---|---|---|---|
| 4-level, 1 Mb/s | `si4463_dual_1m` (Si4463) / FG23 compliant PHY (planned) | 1.3 MHz (1.2 at BT 0.4 on FG23) [S] | Si4463 -75 dBm [M]; FG23 ~-86..-88 [U] | Ships (Si4463 bench today) |
| 4-level, 2 Mb/s | `fg23_4gfsk_2m` (provisional) | 2.45 MHz [S] | -82.7 [M, xG28] | Experimental |
| 2-level, 1 Mb/s | planned | 2.3 MHz [S] | -94.4 [M, xG28] | Planned |
| 2-level, 2 Mb/s | planned | 3.7-4.4 MHz [S]; 557 MHz and up unless the deviation drops | -89.5 [M, xG28] | Planned |

### 1.2 Simple modes [J shape; P names and contents]

One dropdown on the Mixes tab. Each entry is a fixed (modulation, codec). Names say the trade and
nothing else: no performer, instrument, device or use ("vocals", "IFB", "talkback", "hi-fi",
"voice") in a mode name or description.

| Mode | Modulation | Codec | Slots per radio | Latency (design) | Range vs High quality [U] | Width | WMAS capability [calc] | Status |
|---|---|---|---|---|---|---|---|---|
| **Max quality** | 4-level 1 Mb/s | High rate | 2 (one stereo) | ~1.6 ms | same radio | 1.3 MHz | 1.54 ch/MHz: **no** | Lab |
| **High quality** (default) | 4-level 1 Mb/s | Standard | 4 | 1.6 ms | reference | 1.3 MHz | 3.08: **yes** | Ships |
| **Lowest latency** | 4-level 1 Mb/s | Fastest | 4 | 1.1 ms | same radio; 2 bit errors in a block conceal it | 1.3 MHz | 3.08: yes | Current; open bench issue |
| **Most robust** | 4-level 1 Mb/s | Protected | 4 | 1.9 ms | same radio; codec takes ~4x the raw BER of Standard [calc] | 1.3 MHz | 3.08: yes | Current |
| **Extra reach** | 2-level 1 Mb/s | Protected | 4 | 1.9 ms | ~6-8 dB better radio knee than FG23 4-level [U] | 2.3 MHz | 1.74: no | Needs the FG23 radio profile |
| **Most mixes** | 4-level 2 Mb/s | Standard | 8 | 1.6 ms | ~3-5 dB worse radio knee than FG23 4-level [U] | 2.45 MHz | 3.27: yes | Experimental |

"WMAS capability" is the mode's best case: all slots full, a stereo mix counted as 2 audio
channels (ETSI EN 300 422-1). With stereo counted as 1, only all-mono fills reach 3 per MHz.
The device needs one mode capable of ≥ 3 per MHz (FCC 24-22 ¶28/¶58, plan R14); High quality,
Lowest latency, Most robust and Most mixes are. The dropdown shows the capability of every mode
and the totals bar the current fill's density; nothing is hidden or blocked for it (§12 Q3).

The dropdown lists **every mode the installed radios can run, always in the table's fixed
order**. It is never filtered, re-ordered, pre-selected or marked "recommended" from the mixes
present, their widths, count or names. Each entry shows its consequences:

```
High quality      4 slots/radio  1.6 ms  1.3 MHz  >=3 ch/MHz
  now: R1 fits, R2 fits
Most mixes *      8 slots/radio  1.6 ms  2.45 MHz >=3 ch/MHz
Max quality *     2 slots/radio  1.6 ms  1.3 MHz
  now: R1 2 mixes do not fit, R2 1 mix does not fit
```

"now: ..." is a consequence (allowed), not a ranking. Experimental and lab modes (`*`) show only
with System > "Show experimental modes". "High quality" is the factory default for a new rack
(a fixed default, not chosen from the mixes) [P].

Advanced replaces the dropdown with two, **Modulation** and **Codec**, both in fixed order. A
codec with no profile for the chosen modulation is disabled with the reason (the hardware or
firmware cannot run it).

### 1.3 Mixed radio cards [J]

Only modes every installed and enabled card supports are offered; a radio that is off does not
narrow the list. If a card can't run the chosen mode (a card was swapped, or a radio is turned
back on), its box is greyed: "This card (Si4463) cannot run 4-level 2 Mb/s. Choose a mode both
radios support, or turn this radio off." Its mixes stay listed but are off air. Whether the
Si4463 and the FG23 count as the same modulation at 4-level 1 Mb/s is [U] (no interop test in
the sources); until shown, the catalog lists them as different radio profiles, so a rack with one
of each can run one radio at a time.

---

## 2. Mixes tab: radio boxes

### 2.1 Radio box [J; details P]

Top of the box:

- **On/off** switch: off = no carrier; mixes stay in the box but are off air; its packs lose
  audio. Separate from **RF mute** (the existing quick `rf_on`) [P].
- **RF power**: the list from certification (above 1 MHz declared width the unlicensed limit is
  100 mW EIRP [memory us_wireless_audio_rules]).
- **Edges**: the carrier's occupied low/high edge, `frequency ± width/2`, e.g.
  "470.000-471.300 MHz" for 470.650 at 1.3 MHz. Red when the low edge is under 470.000 MHz (that
  is refused, C13).
- **Frequency**: typed MHz, or the **Group/Ch** picker (§5). The group/channel shows only as a
  small note under the frequency.
- **Pair** (IR) button (§6).

Slots below: one row per mix; a stereo row is twice as tall (2 slots). "+ Mono" and "+ Stereo"
append to the end of the box when it fits; otherwise the button is disabled with "needs 2 slots,
1 free". Slot meter: "3 of 4 slots · 285/287 bits".

**How arbitrary layouts appear** (`layouts-any`, 2026-10-16; `docs/link/layouts_any.md` there).
The box *is* the layout editor: an ordered list of St / Mo rows, top to bottom = the packs' mix
1, 2, 3... Every edit (+ Mono, + Stereo, a drag to reorder, "Make mono / stereo", a move in or
out) gives a candidate sequence, and the slot meter is its fit panel: the bits the plan needs
against the block, in the current mode on this radio's block (`osrf_link_mode::layouts::valid`:
a row of the fixed table with a profile for the mode, and `fits_profile` for the radio's block).
An edit that gives no valid row is disabled with the meter's reason ("needs 290 of 287 bits",
"4 mono do not fit in Low latency"), never re-ordered or completed for the operator. Order can
change the bits: a stereo mix in slot 3 or later sends its 2 bits of side info itself (positions
1 and 2 ride in the block header), so `Mo Mo St` takes 287 of 287 in Standard where `St Mo Mo`
takes 285; the meter shows it. What exists at 1 Mb/s: any order of up to four mono, of one
stereo and up to two mono, or two stereo (11 rows; 10 in Low latency, which has no four mono);
at the provisional 2 Mb/s up to 8 slots in every mode (87 rows), 9 in Protected (113). The Apply
summary (§4.2) names the resulting row by its sequence ("St Mo Mo"), and that row, with the mode,
is the profile the operator confirms (F1). Advanced view only: the row id and profile id
(`0x0708`).

### 2.2 A mix row [J; details P]

| Control | Behaviour |
|---|---|
| Drag handle | Reorder in the box, drag to the other box or to Deactivated. Staged until Apply (§4) |
| Name | 8 characters, A-Z a-z 0-9 space -; anything else refused with the API's message (mix-name rule). Live (labels block, 0.2-0.6 s) |
| Input | Multi-level dropdown: Module A (Analog) → XLR 1..2; Module B (AES50) → 1..48; Dante → device → named channel. Stereo defaults to a pair (1/2, 3/4, ...); "Split" shows L and R dropdowns for any two inputs. A shortcut over the matrix (one send at 0 dB, the others off); with several sends it reads "3 inputs (matrix)". Live |
| Level | Mix master, fader law of API §2.3. Live |
| Mute | Mix master mute. Live |
| Meter | Post-master, L/R for stereo |
| Cue | Headphone cue: the rack's headphone output plays this mix; one at a time [P] |
| Width tag | "St" / "Mo", chosen when the mix is added. "Make mono / stereo" in the row menu is staged like a reorder [P] |

### 2.3 Deactivated (parking) [J]

Below both boxes. Mixes there keep name, inputs, levels and stable id; they are off air and cost
no CPU. Drag in and out like a box; "+ Mono"/"+ Stereo" can add here too.

**When a new mode doesn't fit the current mixes.** Jacob: they "go there (not deleted)". Two
designs:

- **A, Jacob's [J]**: on Apply of the new mode, mixes that no longer fit move to Deactivated,
  taken from the end of each box; the summary names them first. **Flag F2**: software displacing
  mixes because of their bit share; needs Jacob's decision.
- **B, conservative [P]**: the mode can be chosen; an overflowing box turns red ("2 slots over:
  move mixes to Deactivated") and Apply stays disabled until the operator drags them out. Nothing
  moves by itself.

The sketches draw B; A is the option Jacob may choose.

### 2.4 Moving a mix between radios [J]

By drag. A mix is on one radio only: no copy, no "both radios". On drop, a
warning in the box and in the Apply summary: "Packs listening to *Vocals* on Radio 1 will lose
it. Re-pair them to Radio 2." Stable ids don't help across radios: each radio is its own carrier
with its own key and frequency.

**Optional "packs follow"** (not built, flag F3): the rack would tell the old
radio's packs where the mix went. Constraints: a beacon never describes how mixes are
spread across both radios; a retune carries only `{new_frequency, key_fingerprint}`;
a pack accepts only its own key's fingerprint, and the other radio's key differs; a pack
plays the carrier and mix its user picked (no automatic carrier choice). A possible
shape: an ordinary retune of the old radio's packs (the other radio's frequency and key
fingerprint), sent only when the operator ticks "packs follow" in the Apply summary. Until then:
warning only.

### 2.5 Totals bar

Under the boxes, e.g. on Most mixes: "On air 6 mixes, 10 slots (R1 6/8, R2 4/8) · 2 deactivated ·
rack CPU ~81 % (4 stereo + 2 mono) · R1 2.4 ch/MHz, R2 1.6 ch/MHz". Rack CPU comes from the measured table (RT1176 @798 MHz: ~5.8 %
fixed + ~15 % per Standard stereo mix; 4 stereo measured 66.9 %, 6 stereo 95.9 %, 8 do not fit
[M, CAPACITY.md §5]). Above 90 % "no headroom"; above 100 % Apply refuses ("the rack cannot
encode this many mixes": refusing what the hardware cannot run). Most mixes on both radios holds
16 slots, more than the rack encodes (~12 slots of Standard stereo) and more than
`limits.mixes` = 8 (§12 Q6).

### 2.6 Input module changes [J]

Each send stores a stable input reference: `{slot, module type id, channel id}` for module
inputs; `{dante device name, dante channel name}` for Dante.

| Event | Result |
|---|---|
| Module removed, or Dante device/channel gone | Input shown **missing** ("Module B AES50 ch 3: missing"); that send muted; warning on the mix and in the header |
| The same module type returns to the slot | References resolve again; the sends play again [P] |
| A different module type in the slot | Not remapped: the send shows **unassigned** ("was: Module B AES50 ch 3"); the stored reference is kept, so the old module returning restores it [P] |
| Dante channel renamed | Missing (it is matched by name); the operator re-picks [P] |

Nothing is auto-assigned.

---

## 3. Matrix tab [J]

Inputs down the left (rows), sends across the top (columns). A stereo mix has two columns (L, R),
**linked** by default: one gain cell and a pan per input; the link icon in the column header
unlinks them into independent L and R gains. A mono mix has one column. Linked input pairs
(`/inputs/{i}/stereo`) are one row with a link icon to unlink. Several inputs in one column sum;
that needs the firmware summing engine (API C4: not built). Until it exists the rack refuses a
second send in a column ("summing needs firmware x"); the mock simulates it [P]. Cells: gain
(-90 = off), mute; click to edit, drag vertically. Live. Columns follow the boxes' order, then
Deactivated (greyed).

---

## 4. Apply, undo and the show lock

### 4.1 Staged vs live [J]

| Live (no Apply) | Staged (needs Apply) |
|---|---|
| Mix names, inputs, matrix, levels, mutes, cue, RF power, RF mute | Mode (modulation, codec), adding or removing a mix on a radio, order in a box, moving between radios or to/from Deactivated, width, a radio on/off, Frequency [P: frequency is disruptive per C7] |

Staged edits show as a bar: "3 changes not applied · Review and apply · Discard".

### 4.2 Apply summary [J; details P]

```
Apply to the air?
 Mode         High quality -> Most mixes (both radios)
 Radio 1      Vocals St, Keys St  ->  Vocals St, Keys St, Gtr Mo, Bass Mo
              runs: Standard, 4-level 2 Mb/s, St St Mo Mo (profile 0x05..)
 Radio 2      Drums St moved here from Radio 1
 Frequencies  R1 unchanged; R2 width 1.3 -> 2.45 MHz, still a table channel
 Packs        relock briefly; names and mix ids kept;
              packs on Radio 1 listening to Drums lose it
 Packs need firmware >= x.y for this mode
 CPU          ~66 %
                                [ Cancel ]   [ Apply ]
```

Each radio's line names the resulting profile as a whole (codec, modulation, the row of the
layout table), so the operator confirms the profile itself (flag F1). What packs see, from
`mode_profile_id.md`: a codec or layout change is announced in the beacon, held ~0.5 s
(`SWITCH_HOLD`, rack-local, never sent) and switched with a ~1 ms gap for packs that heard it,
~250 ms for those that missed it [M: host sim]; a modulation change is not announced, and
packs find it from their own list in ~0.26-0.33 s [M: host sim, modelled radio]; a pack without
the profile mutes and shows "Unsupported xxxx" (MP6). The rack has no uplink, so it cannot say
which packs need an update; the line is about firmware versions.

### 4.3 Undo [J]

"Undo last Apply" restores the air configuration from before the last Apply (mode, boxes, order,
widths, radio on/off, frequencies). It is itself an Apply, with its own summary. One level [P].
Live edits are not affected.

### 4.4 Show lock [J]

On by default (stored). While locked, staged settings (§4.1) are read-only and the Apply bar is
hidden; live controls work. Click the lock, confirm "Unlock air settings?"; it stays unlocked
until locked again, and relocks on reboot [P]. With the optional admin password (C10), unlocking
asks for it [P]. Rack-side; it does not pin any pack's frequency.

---

## 5. Frequencies: picker, warnings, scan

### 5.1 Group/Ch picker [J; C13]

Opened from a box's Frequency. Lists the groups and channels of the host-generated table for the
current modulation (tables are per width, `channel_plan.md` §3). Channels that **conflict with
the other radio** (same channel, too close, or a failing intermod pair in the precomputed table)
are **red**, with the reason. Red is advice: the operator may still pick it; the rack never
changes a frequency on its own.

After a pick, a warning stays on both boxes until fixed ("Radio 1 and Radio 2: intermod"). It
never blocks Apply and never retunes.

**On the rack's own front panel**, C13 shows no pair advice yet. The web page (a client) shows red channels now; the
front panel shows them after a decision [P, flag F5].

A mode change changes the width and so the table: the Apply summary says per radio whether its
frequency is still a table channel, now a hand entry, or now crosses 470.000 MHz (then Apply is
refused until the operator picks again). Nothing picks a new frequency.

### 5.2 Spectrum scan [J]

A view per radio: per-channel RSSI on the selectable raster (the Group/Ch raster of the current
modulation), with both radios' carriers drawn as shaded bands. The operator may click a frequency
to pick it: the picker opens with it selected, and Apply as usual. No ranking, no "best channel"
mark, no threshold colouring, nothing applied from the scan.

---

## 6. Pairing [J]

"Pair" on a box (and on the front panel) starts IR pairing for **that radio**: "Hold a pack next
to the IR window". The IR blaster is on the rack and on the smart front panel. The blast is
one-way and carries channel, key fingerprint and salt only, above 9600 baud; a pack
keeps one pairing and a new one replaces it. The pack's user then picks the mix on the
pack. Since IR cannot carry a mix or slot, pairing is per radio, not per mix [P];
the API's `pair {mix}` becomes `pair {carrier}`. Pair is disabled while a radio is off.

---

## 7. Presets [J]

Save the whole setup under a name (e.g. per band): mode, boxes (mixes, order, widths, which
radio, Deactivated), names, inputs, matrix, levels, RF power and frequencies. Recall:

```
Recall "Band A"?
 (o) Apply on current frequencies   (default)
 ( ) Also restore frequencies (R1 470.650, R2 476.300)
 -> then the Apply summary, as for any change
```

A recall is staged and goes through Apply. It restores only frequencies the operator stored. Presets are rack-side; a pack never chooses among stored racks. API scenes (C11,
mix content only) stay; a preset is a superset with the air settings, and the show lock blocks
recalling a preset but not a scene [P, §12 Q9].

---

## 8. Assumptions about work in progress

- **`layouts-any`** [built 2026-10-16, host tests only; branch `layouts-any`,
  `docs/link/layouts_any.md`]: a fixed table generated at compile time of every order of mono and
  stereo mixes (1-8 mixes) that fits some block in some mode, 113 rows with stable ids (the four
  2026 layouts keep 0-3); each (mode, row) that fits is a link profile (462). One codeword per
  block on every row, so the coding does not depend on a mix's width. Order is *not* always free
  in bits: a stereo mix at position 3 or later (counting from 1) sends its 2 bits of side info
  in a field of its own, at 1 Mb/s too (`Mo Mo St` 287 of 287 bits in Standard, `St Mo Mo`
  285). The API refuses a layout that is no row for the mode, or whose plan does not fit the
  radio's block (`fits_profile`); it has no list of valid rows yet (`layouts::offered` exists in
  code).
- **Stable mix ids** [J: being implemented]: each mix's id travels in its own carrier's labels
  block; a pack follows its mix id through reorders on that carrier, with "Mix n" as the
  fallback. That is the pack playing the mix its user picked.
- **Width-independent coding** (`one-codeword`, proposed for `standard`/`clear`): see F4.

---

## 9. Operator-choice constraints per screen

### 9.1 Cross-reference

| Screen / behaviour | How |
|---|---|
| Mode dropdown (simple), Modulation/Codec (advanced) | Operator picks; fixed order; never filtered, pre-selected, ranked or suggested from mix widths, counts, names or use; consequences shown; hardware limits may refuse. Never changes by itself for capacity or latency |
| Mode names | Trade-off words only |
| One mode for all radios | Different modes per radio are allowed; Jacob chose one |
| Radio boxes, add mono/stereo | One modulation per carrier. Mixed widths on air need width-independent coding or Jacob's decision (F4) |
| Box accepts what fits | The operator places every mix; the box refuses, never re-packs |
| New mode overflow → Deactivated | F2 (design B by default) |
| Drag between radios | One radio per mix, moved by the operator; no copies, splits or rotation |
| Packs follow (optional) | Not built; F3 |
| Labels with stable ids | Own carrier only; pack follows the mix its user picked |
| Group/Ch picker, red channels, two-radio warnings | Advice (C13); never retunes or refuses; front panel F5 |
| Spectrum scan, click to pick | Display only on the selectable raster; the click is the operator's pick |
| Apply summary | Explicit (C7, MP5); never timed to audio pauses; hold rack-local; no countdown on air |
| Show lock | Rack-side |
| Presets with frequencies | Operator-stored frequencies only |
| IR pairing | One-way; channel, fingerprint, salt; one pairing per pack; the mix is picked on the pack |
| Mixed radio cards | Refusing what the hardware cannot run is allowed |
| Matrix, inputs, module changes | The operator sets gains; nothing auto-assigned |

### 9.2 Needs Jacob's decision

| Flag | Item | Design until decided |
|---|---|---|
| **F1** | The profile is composed by placing mixes, not picked as one row from a list | The Apply summary names each radio's resulting profile in full and the operator confirms it. Fallback if literal selection is wanted: a "Layout" list of table rows per box, which the operator picks first and then fills |
| **F2** | Software moving mixes that don't fit a new mode to Deactivated | Design B (§2.3): the operator moves them |
| **F3** | "Packs follow" a mix moved to the other radio | Warning only |
| **F4** | Mono and stereo mixes on one carrier, or on two carriers at once, while coding depends on width (today BCH (7,2) stereo vs (7,1) mono in `standard`) | Recommend shipping free mono/stereo boxes with width-independent coding (`one-codeword`, or the same `(m, t)` for every codeword). Until then: Jacob decides, or each rack runs all-mono or all-stereo |
| **F5** | Pair advice (red channels, too-close warning) on the rack's own front panel | Web client now; front panel after the decision |
| **F6** | Never build "apply at the next pause in the audio" | Not designed |

---

## 10. Screens

### 10.1 Web, desktop (Mixes tab)

```
+----------------------------------------------------------------------------------------------+
| <Product>   Mixes | Matrix | Scan | Inputs | System                  [lock] Locked   [Undo]   |
+----------------------------------------------------------------------------------------------+
| Mode [ High quality                          v]   Simple | Advanced        Presets [Band A v]  |
|       4 slots/radio · 1.6 ms · 1.3 MHz · >=3 ch/MHz                                          |
+---------------------------------------------+------------------------------------------------+
| RADIO 1                         [on (o)]    | RADIO 2                          [on (o)]      |
| Power [50 mW v]   Edges 470.000-471.300 MHz | Power [50 mW v]   Edges 475.650-476.950 MHz    |
| Frequency [470.650] [Group/Ch...]  T14 ch1  | Frequency [476.300] [Group/Ch...]  W1 ch2      |
|                                    [Pair]   | ! intermod with Radio 1              [Pair]    |
| 4 of 4 slots · 285/287 bits                 | 2 of 4 slots · 143/287 bits                    |
| +-----------------------------------------+ | +--------------------------------------------+ |
| |:: St [Vocals  ] [A XLR 1/2  v] ===|== M C| | |:: St [Drums   ] [Dante Stg1 7/8 v] ==|= M C| |
| |   ||||||||||||||||||                    | | |   |||||||||||||||                          | |
| |:: Mo [Gtr     ] [B AES50 3  v] ==|=== M C| | |   (free)                                   | |
| |:: Mo [Bass    ] [B AES50 4  v] =|==== M C| | |   (free)                                   | |
| +-----------------------------------------+ | +--------------------------------------------+ |
| [+ Mono] [+ Stereo] (full)                  | [+ Mono] [+ Stereo]                            |
+---------------------------------------------+------------------------------------------------+
| DEACTIVATED (not on air)                                                                     |
| :: St [Keys    ] [A XLR 3/4 v]     :: Mo [Click   ] [Dante PB 1 v]      [+ Mono] [+ Stereo] |
+----------------------------------------------------------------------------------------------+
| On air 4 mixes, 6 slots · 2 deactivated · CPU ~51 % · R1 3.1 ch/MHz, R2 1.5 ch/MHz           |
+----------------------------------------------------------------------------------------------+
```

`::` drag handle, `St`/`Mo` width, `M` mute, `C` cue, `===|==` level. While locked, the handles,
the + buttons, Mode, on/off and Frequency are greyed. After a staged edit:

```
| 2 changes not applied: Vocals moved to Radio 2; Mode -> Most mixes  [Discard] [Review and apply] |
```

Advanced replaces the Mode dropdown:

```
| Modulation [4-level, 1 Mb/s  v]   Codec [Standard  v]   = 4 slots/radio · 1.6 ms · 1.3 MHz  |
```

Group/Ch picker (dialog):

```
+--------------------------------------------------+
| Radio 2 frequency            4-level 1 Mb/s table |
| Group [W1 v]                                      |
|  ch1  471.950                                     |
|  ch2  476.300  * current                          |
|  ch3  470.650  RED  same as Radio 1               |
|  ch4  472.400  RED  intermod with Radio 1         |
| Or type MHz [______]                              |
| Red = advice. You can still choose it.            |
|                              [Cancel] [Choose]    |
+--------------------------------------------------+
```

Matrix tab:

```
+---------------------------------------------------------------------------+
|              | Vocals (R1)  | Gtr | Bass | Drums (R2)  | Keys (off) |     |
|              |  L  [8]  R   |  M  |  M   |  L  [8]  R  |  L [8] R   |     |
| A XLR 1/2 [8]|   0.0 dB  <> |  -  |  -   |      -      |     -      |     |
| B AES50 3    |   -6.0 C     | 0.0 |  -   |    -10 R    |     -      |     |
| B AES50 4    |      -       |  -  | 0.0  |      -      |     -      |     |
| Dante Stg1 7 |      -       |  -  |  -   |   0.0 L     |     -      |     |
+---------------------------------------------------------------------------+
 [8] link icon: click to unlink. "<>" pan. Two inputs in one column = summing.
```

Scan tab:

```
+---------------------------------------------------------------------------+
| Scan  Radio 1 raster (4-level 1 Mb/s)                      [Scan again]   |
| -40|                                                                      |
| -60|        #                         ##                                  |
| -80|  ##   ###   [==R1==]     #      ####   [==R2==]                      |
|-100|##########################################################            |
|     470        472        474        476        478 MHz                   |
| Click a frequency to open the picker with it selected.                    |
+---------------------------------------------------------------------------+
```

### 10.2 Web, phone

```
+------------------------------+
| <Product>  [lock] Locked  =  |
| Mixes  Matrix  Scan  More    |
| Mode [High quality       v]  |
| 4 slots/radio 1.6ms 1.3MHz   |
+------------------------------+
| RADIO 1               [on]   |
| 50 mW  470.000-471.300       |
| 470.650 T14 ch1   [Ch] [Pair]|
| 4/4 slots                    |
| :: St Vocals    A XLR 1/2  > |
|    ===|== M C  ||||||||      |
| :: Mo Gtr       B AES50 3  > |
| :: Mo Bass      B AES50 4  > |
| [+ Mono] [+ Stereo]          |
+------------------------------+
| RADIO 2               [on]   |
| ! intermod with Radio 1      |
| ...                          |
+------------------------------+
| DEACTIVATED                  |
| :: St Keys   :: Mo Click     |
+------------------------------+
| 4 on air · CPU 51 %          |
+------------------------------+
```

On a phone, drag starts with a long press; a row's menu has "Move to..." (Radio 1, Radio 2,
Deactivated, up, down) for the same moves.

### 10.3 Rack front panel

Joystick: Up/Down move, Left/Right change or back, Center opens/applies, long Center to Idle.
Encoder: rotate = Up/Down, push = Center. No drag: a mix's page has "Move up / down / to
Radio 2 / Deactivate". Staged edits ask to unlock first. 320x240 (35 x 12 cells):

```
+-----------------------------------+    +-----------------------------------+
|Mixes  High quality      [locked]  |    |Radio 1                        on  |
|R1 470.650  4/4    R2 476.300 2/4  |    |> On          yes                  |
|> R1 St Vocals   A1/2   ||||||     |    |  Frequency   470.650  T14 ch1   > |
|  R1 Mo Gtr      B3     ||||       |    |  Edges       470.000-471.300      |
|  R1 Mo Bass     B4     |||||      |    |  Power       50 mW              > |
|  R2 St Drums    Dante  ||||||||   |    |  Pair (IR)                      > |
|  -- St Keys     off               |    |  Scan                           > |
|  -- Mo Click    off               |    |                                   |
|  Mode   High quality           >  |    |  Slots 4 of 4  285/287 bits       |
|  Undo last Apply               >  |    |                                   |
|Cen=open L=back                    |    |Cen=edit L=back                    |
+-----------------------------------+    +-----------------------------------+

+-----------------------------------+    +-----------------------------------+
|Vocals  (R1, stereo)               |    |Apply to the air?                  |
|> Name     Vocals                  |    | Mode -> Most mixes (both radios)  |
|  Input    A XLR 1/2             > |    | R1 St St Mo Mo  2.45 MHz          |
|  Level    -3.0 dB                 |    | Drums moved R1 -> R2: its packs   |
|  Mute     off                     |    |  on R1 lose it                    |
|  Cue      off                     |    | Packs relock briefly; names kept  |
|  Move up / down                 > |    | CPU ~66 %                         |
|  Move to Radio 2                > |    |> Cancel           Apply           |
|  Deactivate                     > |    |                                   |
|Cen=edit L=back                    |    |L/R=choose Cen=ok                  |
+-----------------------------------+    +-----------------------------------+
```

240x135 (26 x 7): the Mixes list drops meters and shows 5 rows; the radio page shows On,
Frequency, Power, Pair, Scan. 128x64 OLED (16 x 8): the Mixes list, Mode, and per radio On and
Frequency; other edits on the web page [P].

---

## 11. Control API (proposal)

Replaces draft 1's §9 in `docs/control/API.md` (proposal, not implemented):

- `/air/mode` (rw, staged): `{modulation, codec}` for every radio; `/air/modes` (ro): the catalog
  in fixed order with consequences, and which modes every enabled card supports.
- `/carriers/{c}/enabled` (rw, staged), `/carriers/{c}/edges_khz` (ro), `/carriers/{c}/profile_id`
  (ro). `/carriers/{c}/mixes` holds mix ids in slot order; `layout` follows from the mixes' widths
  and must be a row of the layout table (`conflict` otherwise).
- `/mixes/{m}/id` (ro, stable, the id on air), `/mixes/{m}/width` (rw, staged), `/mixes/{m}/active`
  (ro: on a radio or deactivated).
- Sends reference inputs by stable reference (`{slot, type, channel}` / `{dante_device,
  dante_channel}`), with `/inputs/{i}/state` = `ok | missing | unassigned`.
- `POST /api/v1/air/stage` (a patch of staged paths; returns the §4.2 summary without applying),
  `POST /api/v1/air/apply`, `/air/discard`, `/air/undo`.
- `/system/air_lock` (rw, default true): staged paths and apply refused with `locked` while true.
- Presets: actions `preset_store {id, name}`, `preset_recall {id, frequencies: bool}` (stages;
  Apply as usual), `preset_delete`.
- `pair {carrier}` replaces `pair {mix}` (IR cannot carry a mix).
- `GET /api/v1/scan?carrier=c`: per-channel RSSI on the raster, display only.
- Carried over from draft 1: validate with `fits_profile`, not `fits` (today the API accepts Low
  latency with four mono mixes, which the transmitter refuses; done on `layouts-any`, against the
  carrier's radio's block); `wmas_ok` must use the mode's
  width, not a fixed 1300 kHz; store stable ids, not `osrf_link_mode::ALL` indices.

---

## 12. Open questions for Jacob

1. **F4**: ship free mono + stereo mixing only with width-independent coding
   (`one-codeword`), ship it without, or keep each rack all-mono or all-stereo until
   then?
2. **F2**: overflow to Deactivated automatically (your design) or moved by the operator (B)?
3. **WMAS**: allow a setup whose current fill is under 3 ch/MHz (Max quality, or two stereo
   mixes on Most mixes)? On the capability reading, yes; the UI shows the density and does not
   block.
4. **Mode names and contents**: Max quality, High quality, Lowest latency, Most robust, Extra
   reach, Most mixes. Max quality's codec: **`sb768rs_m168`** (decided 2026-10-17; 804 does not fit
   the 64-bit group packing). Max mono: `sb384maxm` at 384 kb/s (D73, candidate). High quality: `sb528hq` stereo and `sb264hqm` mono (listening
   2026-10-17).
5. **Frequency changes** staged with Apply (proposed) or live with their own confirm (C7 today)?
6. **More than 8 mixes**: Most mixes gives 16 slots; raise `limits.mixes`? The rack CPU limit
   (~12 Standard stereo slots on the RT1176) shows as a refusal at Apply.
7. **Front-panel red channels** (F5): now, or later as C13 did?
8. **Pairing per radio** (IR cannot carry the mix): the performer picks the mix on the pack. OK?
9. **Presets vs scenes**: one concept (presets with an air part) or both?
10. **Si4463 + FG23 in one rack**: treat 4-level 1 Mb/s on both as one mode after an interop
    test, or one radio at a time?

### D74 capacity refinement (2026-10-22)

The current offered catalog uses mono1/stereo2 units, with twice as many mono
mixes as stereo in every mode; inactive definitions consume no units. Exact
wire-budget checks still apply. Low latency keeps its stereo codec and now uses
180 kb/s mono (`sb180m_t8`, air family13), admitting four mono at 1 Mb/s.
Legacy Range nine-unit rows remain decodable but are not offered for new edits.
Updated source previews are in `docs/ui/previews/hq`; hardware is unchanged.
