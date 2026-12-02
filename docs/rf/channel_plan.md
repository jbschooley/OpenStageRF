# Channel plans: groups per radio profile

Branch `chanplan`, 2026-10-14 (firmware tables 2026-10-15; band-wide groups and the declared
mode widths, branch `chanplan-bandgroups`, 2026-10-16; our own hardware's spurs and hardware
sets, branch `chanplan-spurs`, 2026-10-18).  Code: `core/chanplan` (`osrf-chanplan`, the
engine), `tools/chanplan` (host tool, `cargo chanplan`) and `core/chanplan_tables`
(`osrf-chanplan-tables`, the firmware's consts).  Tables: `docs/rf/channel_plans/<set>/<region>/`
(documentation) and `channel_plans/<set>/<region>/` (firmware), per hardware set (§6) for
`us_part15` and `us_part74_part15`.

Tags: **[V]** checked against the named source text in this branch's session; **[design value]** a
number chosen here, not taken from a source; **[computed]** arithmetic from the model; **[U]**
unverified.  Nothing here has run on a radio, and no transmitter was switched on for it.

## 0. What this is

An engine that answers three questions for carriers of any width:

1. **May one carrier sit here?** Region rules (band segments, TV channels, power, which device
   classes), the device's own limits (synthesizer ranges, raster, a lowest edge) and the lines
   our own hardware's clocks put in the band (§6).
2. **Do these carriers get on?** Carrier-to-carrier spacing and intermodulation (IMD) products of
   wide carriers, with a margin per term.
3. **What should the operator pick from?** Deterministic searches for the largest compatible sets,
   and group tables laid out like Shure's and Sennheiser's: groups `G1`..`Gn` per profile, each a
   set of frequencies spread across the whole band that can all run at once (IMD-free inside),
   each tagged with the TV channels it uses.

It does not know OpenStageRF's air format.  A carrier is a centre plus an occupied width (and
optionally its -30 dB and -40 dB widths).  A device is data: tuning ranges, raster, spectrum,
lowest edge, guards.  **This engine is meant to be the core of a future open-source multi-vendor
coordination tool (planned separately)**, so it stays device-agnostic.  Carriers can have
arbitrary widths.  Tuning ranges, steps and IMD susceptibility (the guards) are per-device data.
Other systems' carriers enter as fixed carriers that are both sources and victims.  Regions are
tables, so adding one is adding data.

**Where it runs (Jacob, 2026-10-15).** Groups and channels are calculated on the host computer
and passed into the firmware as hard-coded tables.  The firmware never runs the engine: the rack
and pack carry only the generated tables (§5.1), which include the precomputed advice for any two
channels a rack's two radios could pick, so the firmware does no intermodulation math.

- The engine stays device-agnostic so the coordination software can reuse its logic.  That
  software does not have to be Rust or C: it may wrap this crate (for example compiled to
  WebAssembly) or reimplement it in another language (for example TypeScript).  **The contract
  is the generated tables and their tests**, not the Rust API: `channel_plans/<set>/<region>/*.toml`
  in the format of §5.1, checked by `committed_tables_are_current`,
  `compiled_firmware_tables_match_the_engine` and the `osrf-chanplan-tables` tests.  A
  reimplementation is correct when it regenerates those files byte for byte, or, if it changes
  the model on purpose, when the regenerated files still pass those tests.
- `core/chanplan` stays `no_std` with no allocation.  Nothing needs that any more, but it costs
  nothing, keeps the crate buildable for WebAssembly without `std`, and keeps the search's
  memory explicit.  Relaxing it would gain nothing.

## 1. Model

### 1.1 Carriers and products

A carrier `i` has centre `f_i` and width `W_i`.  An IMD product is `sum(k_i * f_i)` with
`sum(k_i) = 1`.  Each source ranges over its own span, so the product's extremes are the sum of
the sources' extremes.  The product therefore **occupies `sum(|k_i| * W_i)`, centred on
`sum(k_i * f_i)`** [computed]:

| Kind | Product | Span |
|---|---|---|
| 3rd order, 2 transmitters | `2f1 - f2` | `2*W1 + W2` |
| 3rd order, 3 transmitters | `f1 + f2 - f3` | `W1 + W2 + W3` |
| 5th order, 2 transmitters | `3f1 - 2f2` | `3*W1 + 2*W2` |
| 5th order, 3 transmitters | `3f1 - f2 - f3`, `2f1 + f2 - 2f3` | `3W1+W2+W3`, `2W1+W2+2W3` |
| 7th order, 2 transmitters | `4f1 - 3f2` | `4*W1 + 3*W2` |

Products of four or more transmitters, and 9th order and above, are not modelled.

Which width `W` stands for is an option (`imd::WidthBasis`):

- `Occupied`: the declared bandwidth.  This is the default.
- `Skirt`: the -30 dB width.
- `Point`: zero width.  This is how narrowband coordination tools treat products: the product is a
  frequency, and the guard carries all of the clearance.  A centre-to-centre margin `m` against a
  victim of width `B` is a guard of `m - B/2`.

The sum-of-widths rule is the only sound bound when every source can sit anywhere in its span.
No authoritative source for it was found.  The nearest is a hobby intermod checker that widens
an order-n match window to n times the deviation, which is the same rule **[U as a citation;
the rule itself is computed]**.  Shure describes WMAS intermodulation energy as "concentrated
under and around the transmitted signal, rather than being spread over the entire spectrum"
(Guillaume Mascot, Shure, interviewed by SoundLightUp: en.soundlightup.com/archives-3/training/
shure-wireless-and-wmas-the-challenge-of-frequencies-for-pmse.html) **[V]**.  That is
consistent with a product that spans its sources' widths.  How much power sits at a product
span's edges, where the convolution thins out, is not modelled: the whole span counts.

### 1.2 Terms and margin

A set is checked as a list of **terms**.  Each term has a margin, which is an edge-to-edge gap
minus a guard.  The set is compatible when every margin is >= 0.

- **Tx-Tx:** every pair.  The gap is between the two occupied spans; the guard is the larger of
  the two devices' `tx_tx`.
- **Product on victim:** every product of the enabled kinds against every carrier that is not one
  of its own sources.  The gap is between the product span and the victim's occupied span.  The
  guard is the **victim's** guard for that kind, because susceptibility belongs to the receiver.
  `None` leaves that kind out for that victim.

A product is never checked against its own sources.  A product of `f1` and `f2` reaches `f1` only
when the two carriers are closer than about twice their width, and the Tx-Tx guard is there for
that case.  Terms made only of fixed carriers (other systems) are skipped: their mutual problems
are not ours to plan.

The **worst margin** of a set is its smallest term margin.  The tables report it together with
the limiting term (for example `3rd order 2-tx 2f3 - f1 on 4`: channels numbered within the
group, `x1`... for fixed carriers), and separately the worst product term.

### 1.3 Guards: what the published tools say, and the defaults

Coordination tools publish their structure, but their default numbers did not turn up in any
public text **[V for what was found; the search had no working search engine, see §8]**:

- **Shure Wireless Workbench 7** ("Adjust Compatibility Settings",
  content-files.shure.com/Pubs/WWB/en-US/en-US/adjust-compatibility-settings.html) **[V]**:
  "Channel spacing - Define how close a carrier frequency is allowed to get to another carrier
  frequency. Intermod spacing - Define channel spacing values for intermodulation products in both
  two and three-transmitter scenarios".  The profiles are "Standard", "Robust - ... more
  conservative spacing" and "More frequencies".  "Custom Equipment Profiles" (same site) has an
  "intermod source" flag per device: "Most fixed-carrier wireless systems should be treated as
  'Intermod Sources'".  **The default kHz values were not found** [U].
- **Shure, "What is intermodulation"** (Wayback 2016 of shure.com/americas/support/find-an-answer/
  what-is-intermodulation) **[V]**: "The recommended minimum frequency difference ranges from
  300kHz to 1.5 MHz, depending on receiver selectivity", and "most manufacturers recommend a
  minimum margin of 250 kHz (0.25 MHz) between any 3rd order IM product and any operating
  frequency".  Also "The strongest IM products are the two so-called 3rd order products produced
  by two adjacent transmitters".
- **Shure, "All About Wireless: Intermodulation Distortion"** (shure.com/en-US/insights/
  all-about-wireless-intermodulation-distortion) **[V]**: three transmitters "may generate six
  in-band 3rd order and three in-band 5th order IM products".  Products beyond the 5th order "are
  typically low enough so as not to cause IMD ... so they too are usually ignored".
- **Shure Axient Digital AD4Q user guide** (pubs.shure.com/view/guide/AD4Q/en-US.pdf), spec table
  **[V]**: "Channel-to-Channel Spacing: Standard Mode 350 kHz, High Density Mode 125 kHz".  The
  **ULX-D guide** (pubs.shure.com/view/guide/ULXD/en-US.pdf) **[V]** says High Density narrows the
  modulation bandwidth at 1 mW, "allowing for the channel spacing to be reduced from 350 kHz to
  125 kHz. Transmitters can be positioned on adjacent channels with unsubstantial intermodulation
  distortion".
- **Sennheiser, "The birth of WMAS"** (sennheiser.com/en-us/learn/wmaspages/the-birth-of-wmas-...)
  **[V]**: "intermodulation-free placement is a must for the non-linear power amplifiers that are
  typically used in analogue devices. Digital narrowband technology allows for an equidistant
  placement of frequencies if linear power amplifiers are utilized".  Digital 6000 and EW-D
  advertise "intermodulation-free operation with an equidistant frequency grid" **[V]**.
- **Shure, "Exploring WMAS"** (Wayback 2025 of shure.com/en-US/insights/exploring-wmas) **[V]**:
  WMAS works by "strategically locating the resulting intermodulation products (IMDs) within
  their own radio channel, situated on the left and right edges".  A Sennheiser-interviewed
  coordinator keeps WMAS blocks out of his "overall block intermod calculation" by putting them
  in blocks he does not use for anything else on that stage **[V]**
  (sennheiser.com/en-us/learn/wmaspages/wmas-interview-frequency-coordinators).
- **Not found:** PWS IAS defaults, Sennheiser WSM guard values, an AES paper on wideband product
  spans [U].  The claim that 3-transmitter 3rd-order products are about 6 dB above 2-transmitter
  ones follows from the cubic term's coefficients (6 against 3).  No source states it, and Shure's
  "strongest ... two adjacent transmitters" wording contradicts it, so it is **not encoded** [U].

**What digital and wideband change.**  Digital receivers with linear transmitters tolerate
equidistant grids (Sennheiser), and Shure's high-density modes shrink the spacing.  So a device
profile for such gear sets small or `None` IMD guards; the engine takes that as data.  Our own
carriers are constant-envelope GFSK.  Two of them leave one rack through two PAs and two antennas
(PLATFORM_PLAN R5), and both arrive strong at packs near the rack.  So the default keeps the 3rd
and 2-transmitter 5th orders on.

**OpenStageRF defaults (`device::OSRF_GUARDS`), edge to edge, beyond the full product spans:**

| Guard | Default | Why |
|---|---|---|
| `tx_tx` | 300 kHz | **[design value]**.  Shure's 300 kHz-1.5 MHz is centre to centre for narrow carriers.  Our receivers' channel filters are about the carrier width; the FG23's measured -30 dB skirt reaches about 225 kHz past its occupied edge on each side (zg28_bench §8), and 300 kHz keeps a neighbour's skirt off the victim's band. |
| `im3_2tx`, `im3_3tx` | 100 kHz | **[design value]**.  For 200 kHz carriers, the full-span model with no guard at all is already stricter than Shure's 250 kHz centre margin (touching needs 400 kHz centre to centre).  The 100 kHz covers the skirt beyond the declared width. |
| `im5_2tx` | 0 | **[design value]**.  Shure's group matrices count in-band 5th-order products; the span alone is the guard. |
| `im5_3tx`, `im7_2tx` | off | **[design value]**.  Products beyond the 5th order are "usually ignored" (Shure).  3-transmitter 5th-order products of 1.3 MHz carriers span 6.5 MHz, and their power is spread that wide.  Turn it on per device if a bench shows it matters. |
| `forbidden` | 100 kHz | **[design value]**, the same clearance `osrf-clock-plan`'s `Band` uses (§6). |

To model a narrowband device the way WWB does, use `WidthBasis::Point` and centre margins
converted to edge guards (`m - B/2`): 250 kHz on a 200 kHz carrier is a 150 kHz guard (test
`point_products_take_a_centre_margin_as_guard`).

## 2. Rules encoded (US), with citations

Read on 2026-10-14 from the eCFR full-text API: 47 CFR 15.236, 74.802, 74.861 and 73.603 **[V]**.
The Figure 3 mask was read from ETSI EN 300 422-1 V2.2.1 (2021-11), page 20 **[V, from the plotted
figure]**.

| Rule | Text (abridged) | Where in the engine |
|---|---|---|
| TV channel numbers | 73.603(a): channel 14 = 470-476 ... 36 = 602-608, 37 = 608-614; VHF 2-4 = 54-72, 5-6 = 76-88, 7-13 = 174-216 | `region::US_*` segments, `channel_width` 6 MHz from `first_channel` |
| Channel 37 | 73.603(c): "reserved exclusively for the radio astronomy service"; 15.236's heading and 74.802(a) stop at 608 | no segment covers 608-614 (`channel_37_is_outside_every_us_band`) |
| Where WMAS may run (Part 15) | 15.236(c): mics in (1) TV channels, (2) 657-663, (3) 614-616; "Wireless multichannel audio systems may operate only in the bands listed in paragraphs (c)(1) and (2)" | 614-616 segment has `wmas: None` (`guard_band_614_616_takes_microphones_but_not_wmas`) |
| Power (Part 15) | 15.236(d)(1): mics 50 mW EIRP; WMAS up to 1 MHz 50 mW, above 1 MHz 100 mW EIRP; (d)(2) guard band and duplex gap 20 mW EIRP | `WmasRule::power_*`, `MicRule::power_mw` (`wmas_power_steps_at_1_mhz`) |
| WMAS width and channel fit | 15.236(f)(2): bandwidth up to 6 MHz, a mode with >= 3 audio channels per MHz; "in the TV bands (channels 2-36), the 6 megahertz (or less) channel must fall entirely within a single TV channel" | `WmasRule::single_channel`; `Refusal::StraddlesTvChannel` (`wmas_stays_inside_one_tv_channel`).  The 3-per-MHz capability is a device property, not a placement rule, and is not checked here |
| Microphones | 15.236(f)(1)(i)-(ii): centre offset from the band limits by a multiple of 25 kHz; bandwidth up to 200 kHz | `MicRule` (`offset_step`, `max_bw`) |
| Location | 15.236(e) and 74.802(b)(1): at least 4 km outside co-channel TV protected contours | input: `Env::excluded_tv` (from a scan or a list) |
| Part 74 bands | 74.802(a): 470-488, 488-494 (except Hawaii), 494-608, 653-657 (plus the VHF bands and others) | `US_PART74` |
| Part 74 power | 74.861(e)(1): 470-608 250 mW conducted; 653-657 20 mW EIRP; VHF TV 50 mW EIRP | `US74_*` rules, `PowerRef::Conducted` |
| Part 74 WMAS | 74.861(e)(5): up to 6 MHz in the TV bands inside one TV channel, up to 4 MHz in 653-657; "The provisions of § 74.802(c) regarding frequency of operation within TV channels do not apply to wireless multichannel audio systems" | `US74_653` `max_bw` 4 MHz |
| Hawaii | 73.603(d): 488-494 not assigned to TV broadcast in Hawaii | `US_PART15_HAWAII` (`hawaii_has_no_channel_17`) |
| Raster | Not a WMAS rule (15.236(f)(1) is for microphones; 74.861(e)(5) exempts WMAS from 74.802(c)) | `OSRF_RASTER` = 25 kHz **[design value]**, so our centres sit on the grid other gear and tools use |
| Mask | 15.236(g)(3), 74.861(e)(7)(iii): ETSI EN 300 422-1 V2.2.1 Figure 3 from -2.5B to +2.5B.  The figure: 0 dB inside +-B/2, a step to -40 dB at +-B/2, a straight line to -60 dB at +-B, then -60 dB out to +-2.5B; 100 kHz RBW, peak detector, relative to the RF output power | not a placement rule; the spectrum's `mask40` width is reported (§4) |

Not encoded, flagged:

- **ETSI's occupied-bandwidth clause** 4.2.3.2: for digital equipment including WMAS, the 99 %
  bandwidth "shall be between 70 % and 100 % of the Declared Channel Bandwidth".  The FCC rules
  incorporate only the mask figures (4.2.4.2.2) and the spurious limits (4.2.4.1.2), so this does
  not bind in the US **[V for which clauses 15.236 cites]**.  It would bind in an ETSI region:
  `dual_gapless` (simulated 99 % 626 kHz in 1.3 MHz, 48 %) and `narrow` (426 kHz in 0.9 MHz, 47 %)
  would fail it [computed from `wmas_mask_check.md`'s simulation].
- 74.802(b)(2): Part 74 operation closer to TV stations after coordination, or indoors below
  -84 dBm across the whole channel.  This is an operator procedure, not a table.

**Below 470 MHz, for the record (the plan never goes there).**  15.236 also opens VHF TV channels
2-13 (54-72, 76-88, 174-216 MHz) to microphones and WMAS ((c)(1), (f)(2) "channels 2-36").  74.802(a)
lists further Part 74 LPAS bands below 470: 26.100-26.480, 161.625-161.775 (not Puerto Rico or
the Virgin Islands), 450-451 and 455-456 MHz.  In those Part 74 bands 74.861(d) applies: 1 W, and
for 450-451/455-456 an occupied bandwidth "not greater than that necessary".  The WMAS provision
(74.861(d)(4)(iii)) covers only the 941.5 MHz-and-up bands of (d)(4), so it does not cover them.
451-455 and 456-470 MHz are in neither 15.236 nor 74.802(a) **[V for what the two sections
list]**; what those frequencies are allocated to (Part 90 land mobile in the 2.106 table) was not
read here [U].  The region tables keep the VHF segments because the rules allow them.  OpenStageRF's
devices cannot use them: every built-in profile has `min_edge = 470.000 MHz` (Jacob, 2026-10-14:
nothing below 470, edges included).  `place` refuses any centre whose occupied span reaches below
it (`Refusal::BelowMinEdge`; tests `nothing_of_ours_below_470_even_where_the_rules_allow_it`,
`no_planned_edge_below_470`).

## 3. Device profiles

| Profile | Radio profile (`osrf_link_mode::radio`) | Occupied | -30 dB | -40 dB | Tuning (centres) | Source |
|---|---|---|---|---|---|---|
| `si4463_dual_gapless` | `si4463_dual_1m` | 1.3 MHz | 1.3 | 1.3 | 420-525 MHz | declared B from D11 / `docs/regulatory/wmas_mask_check.md` (simulated mask pass, so -40 dB at +-B/2); skirts taken as B; **not measured** |
| `si4463_narrow` | (none in the registry) | 0.9 MHz | 0.9 | 0.9 | 420-525 MHz | D11 A2 / same simulation; **not measured** |
| `fg23_4g1m` (provisional) | `fg23_4gfsk_1m` | 2.05 MHz | 1.425 | 2.025 | 110-727, 742-970 | the High quality PHY `4G1Mg5` (h 0.33 BT 1.0): declared B from the mask model with the chip's taps, -30/-40 dB the widest over the TX paths, `zg28_bench.md` §18 (RSSI sweep) [M/S].  Not a qualifying WMAS mode (4 audio channels in 2.05 MHz) |
| `fg23_4g1n` (provisional) | `fg23_4gfsk_1m_narrow` | 1.3 MHz | 1.075 | 1.35 | 110-727, 742-970 | the narrow PHY `4G1Mh25b5bw12` (h 0.25 BT 0.5, RX 1.2 MHz, as D11), the WMAS-qualifying 1 Mb/s mode: declared B from ship plan §1, §2.2 [S], measured minimum B 1.30 and the widths from `zg28_bench.md` §18 [M, RSSI sweep] |
| `fg23_4g2m` (provisional) | `fg23_4gfsk_2m` | 2.45 MHz | 2.15 | 2.525 | 110-727, 742-970 | 4G2Mt (h 0.215 BT 0.7): declared B = the mask model's minimum (ship plan §2.2), measured 2.45; -30/-40 dB the widest over the TX paths, `zg28_bench.md` §18 [M, RSSI sweep] |
| `fg23_2g1m` (provisional) | (none) | 2.3 MHz | 2.025 | 2.4 | 110-727, 742-970 | stock 2G1M PHY, h 0.5: declared B = the mask model's minimum (ship plan §1, §2.2) [S]; -30/-40 dB from `zg28_bench.md` §18 (2G1Mdm) [M, RSSI sweep]; not a qualifying WMAS mode (1.7 audio channels per MHz) |
| `fg23_2g2m` (provisional) | (none) | 2.1 MHz | 3.2 | unknown | 557-727 | same bench §4.  It needs +-450 kHz deviation, and the data sheet caps deviation at 308 kHz below 557 MHz.  The ship plan's model puts its minimum B at 4.4 MHz (450 kHz) or 3.7 MHz (300 kHz); not changed here, it is no UI mode |

- The Si4463 range is the driver's `band()` (420-525 MHz, outdiv 8), from the data sheet's
  350-525 MHz band.  The chip has nothing from 525 to 850 MHz (memory note si4463_band_gap, plan
  R26).  The FG23 ranges are the data sheet's Table 4.30 as quoted in
  `radio_chip_comparison.md`.
- **Raster:** 25 kHz for all of them [design value].  Both synthesizers resolve far finer: the
  Si4463 steps 2 x 30 MHz / 8 / 2^19 = 14.3 Hz at 470 MHz [computed from the driver's
  `freq_control`].
- **Declared widths (2026-10-16).**  The tables use each mode's declared occupied width, the B
  the WMAS mask is passed at (Figure 3: -40 dB at +-B/2), as the UI's modes do (ui-demo
  `core/control/src/air.rs`: 4-level 1 Mb/s 1.3 MHz, 4-level 2 Mb/s 2.45 MHz, 2-level 1 Mb/s
  2.3 MHz).  The 4-level 1 Mb/s mode has two PHYs, so two profiles: `fg23_4g1n` (narrow, 1.3
  MHz, the qualifying one) and `fg23_4g1m` (High quality `4G1Mg5`, 2.05 MHz).  Until 2026-10-16
  `fg23_4g1m` used the old bench PHY's 99 % width (1.0 MHz), so its first channel 470.500 MHz
  put the lower edge of a 1.3 MHz carrier at 469.850.
- **The floor holds at the -40 dB skirt (Jacob, 2026-10-16).**  `place` refuses a centre whose
  widest known edge (`Spectrum::widest`: the largest of occupied, -30 dB and -40 dB) is less
  than `edge_margin` above `min_edge`.  `edge_margin` is 100 kHz for every built-in profile
  (`OSRF_EDGE_MARGIN`) **[design value]**: no width here is an analyser measurement (the Si4463
  ones are simulated; the FG23 ones are RSSI sweeps in 25-50 kHz steps whose TX paths differ by
  up to 0.1 MHz, and §8's 4G2Mt -40 dB of 2.55 was flagged unreliable).  The first channels move
  up accordingly (`the_40db_skirt_stays_above_470_with_its_margin`,
  `first_channels_keep_the_40db_skirt_above_470`):

  | Profile | Widest width | First channel (was) | Lowest -40 dB edge |
  |---|--:|--:|--:|
  | `si4463_dual_gapless` | 1.3 MHz | 470.750 (470.650) | 470.100 |
  | `si4463_narrow` | 0.9 | 470.550 (470.450) | 470.100 |
  | `fg23_4g1n` | 1.35 (-40 dB) | 470.775 (new; 470.650 as `fg23_4g1m` at 1.3) | 470.100 |
  | `fg23_4g1m` | 2.05 (occupied) | 471.125 | 470.112 |
  | `fg23_4g2m` | 2.525 (-40 dB) | 471.375 (471.225) | 470.112 |
  | `fg23_2g1m` | 2.4 (-40 dB) | 471.300 (471.150) | 470.100 |
  | `fg23_2g2m` | 3.2 (-30 dB; -40 unknown) | 557.000 (tuning) | - |

  The control API's check of a hand-entered frequency and the Pico/Teensy build check of
  `frequency_khz` still use the occupied width (`select::above_floor`); they are not changed
  here.

## 4. Search

- **Candidates** (`search::candidates`): inside each placement region (a TV channel for a WMAS,
  otherwise a segment), the lowest legal centre, then every `step`, then the highest legal centre.
  All are on the raster and pass `place` (tuning, floor, band, class, width, channel fit, excluded
  channels, forbidden spans).  A candidate already in conflict with a fixed carrier is dropped.
- **Best set** (`search::best_set`): depth-first branch and bound in frequency order.  It
  maximises the number of carriers, then the worst margin.  Forward checking keeps, at each
  level, only the candidates that still fit, with their incremental margins.  The count bound is
  the smaller of that list's length and an exact spacing bound (the most candidates at
  `occupied + tx_tx` apart).  Margins only fall as carriers are added, which prunes ties.  The
  first descent is the greedy lowest-first fill, so a search stopped by its budget still returns
  a compatible set.
- **Deterministic:** integer hertz throughout, no hashing, no randomness, no floating point in the
  core.  The tests run the same search twice and regenerate the committed tables
  (`search_is_deterministic`, `generation_is_deterministic`, `committed_tables_are_current`).
- **Optimal where it finishes:** on a 15-candidate window the result equals a brute-force
  enumeration of all subsets (`search_is_optimal_against_brute_force`).  A table row says `best`
  when its search finished and `budget` when it hit the budget.  A `budget` row is still
  compatible, but a larger or wider-margin set may exist.
- **Groups** (tools/chanplan `plan_profile`, 2026-10-16).  Every group is a set of channels
  that can all run at once, so any two channels of one group are compatible for a two-radio
  rack, and the whole group serves several racks.  Two kinds (Jacob, 2026-10-16: "some where
  they're closer together and others where they're more spread out"); within a kind no channel
  is in two groups, and a channel can be in one `G` and one `C` group:
  - **Spread, `G1`..`Gn` (kind `band`)**, laid out as Shure and Sennheiser lay theirs out: each
    is the largest compatible set `best_set` finds over the whole planning span (250 kHz
    candidate step, 400,000 checks), among the candidates at least 50 % of the occupied width
    (centre to centre) from every channel of the `G` groups found before it.  The list stops at
    12 groups or at the first group under 4 channels; then the groups are numbered by size,
    largest first (a stable sort).
  - **Compact, `C1`..`Cn` (kind `compact`)**: one per window of 4 consecutive TV channels (24
    MHz, tiled from the lowest usable channel; a segment without TV channels, such as 657-663,
    is a window of its own; `search::tv_windows`), each holding as many channels as its window
    can (100 kHz step), packed as close together as the guards allow: the shortest run of the
    window's candidates from the bottom whose best set is still that large (a binary search).
    Numbered in frequency order; a window with fewer than 2 channels gets none.  For a venue
    where only part of the band is clear.
  Channels of a group are numbered `ch1`.. by frequency.  `G` groups come first in the table.
  The planning span is 470-663 MHz (`SETTINGS.limit`: the D52 radio card's 470-608, plus the
  duplex gap, which the FG23 can tune but the D52 filters do not pass) cut to the region.  Each
  group lists the TV channels it uses.  Until 2026-10-16 the groups were one per TV channel
  (`T<n>`, two channels each), per 4 TV channels (`W<k>`) and one band-wide `B`.
- **Best N** table: the widest worst margin found for N = 1, 2, ... carriers band-wide.
- **Cost:** host, Apple silicon: the seven profiles' tables in both regions take about 60 s of CPU
  (`cargo chanplan generate`, 2026-10-16) **[V, measured]**; a group's search is 400,000 checks.  Memory is 8 bytes
  per candidate plus 2 bytes for the bound, a slab of 10 bytes per list entry
  (`candidates * (depth + 1)` worst case; a slab that runs out counts as out of budget), and 32
  carriers on the stack.  A check is O(n^3) in the set size n.  The search runs only on the host
  (§0, Jacob 2026-10-15), so no device run time is estimated.

## 5. Generated groups (default guards, occupied-width products)

Full tables: `docs/rf/channel_plans/<set>/<region>/<profile>.{md,toml,json}`, a `README.md` per
region and a `spurs.md` per hardware set.  Since 2026-10-18 every table is made for one hardware
set (§6) and keeps that set's clock lines out, so the groups differ per set.  Channels per group,
`us_part15` (470-608 and 657-663 MHz) **[computed]**:

| Set | Profile | Occupied | `G` groups (channels) | `C` groups (channels) | Channels from-to |
|---|---|--:|---|---|---|
| `teensy_bench` | `si4463_dual_gapless` | 1.3 MHz | 4: 5, 5, 5, 5 | 3: 4, 4, 2 | 470.850-523.150 |
| `teensy_bench` | `si4463_narrow` | 0.9 MHz | 9: 6 (x5), 5, 5, 5, 4 | 3: 4, 4, 2 | 470.650-524.700 |
| `pico2_bench` | `si4463_dual_gapless` | 1.3 MHz | 4: 6, 5, 4, 4 | 2: 4, 4 | 471.000-523.350 |
| `pico2_bench` | `si4463_narrow` | 0.9 MHz | 8: 6 (x4), 5, 5, 5, 4 | 2: 4, 5 | 470.800-523.450 |
| `product` | `fg23_4g1m` | 2.05 MHz | 5: 7, 6, 6, 5, 4 | 4: 3, 3, 3, 2 | 471.375-661.775 |
| `product` | `fg23_4g1n` | 1.3 MHz | 10: 8 (x5), 7, 7, 6, 6, 4 | 6: 4, 3, 3, 3, 3, 2 | 471.025-662.150 |
| `product` | `fg23_4g2m` | 2.45 MHz | 3: 6, 6, 4 | 1: 2 | 471.625-658.975 |
| `product` | `fg23_2g1m` | 2.3 MHz | 4: 6, 6, 5, 4 | 3: 3, 3, 2 | 471.550-658.900 |
| `product` | `fg23_2g2m` | 2.1 MHz | none | none | - |
| `visioncb_bench` | `si4463_dual_gapless` | 1.3 MHz | 1: 5 | 1: 3 | 471.750-520.900 |
| `visioncb_bench` | `si4463_narrow` | 0.9 MHz | 5: 5, 5, 5, 5, 4 | 2: 4, 4 | 471.550-521.450 |

Before the spur model (one table per profile, no hardware lines): `si4463_dual_gapless` 10 `G`
(6, 6, 5, 5, 5, 5, 4, 4, 4, 4) and 3 `C` (4, 4, 2), 470.750-524.900; `si4463_narrow` 12 `G` (7,
6 x8, 5, 5, 5); `fg23_4g1m` 12 `G` (7, 7, 7, 7, 6 x5, 5, 4, 4); `fg23_4g1n` 12 `G` (9, 9, 9,
8 x6, 7, 7, 7); `fg23_4g2m` 12 `G` (7, 6 x6, 5, 5, 5, 4, 4); `fg23_2g1m` 12 `G`; `fg23_2g2m` 4
`G` (6, 5, 5, 4).  The 3.072 MHz BCLK lines (70 in 460-673 MHz per platform that runs one, §6.4)
take the most: a 1.3 MHz carrier needs its 1.3 MHz plus two 100 kHz guards plus the lines' drift
clear of each, about half of every 3.072 MHz step.

- **`fg23_2g2m` has no table in the product set.**  Its widest known width is the 3.2 MHz -30 dB
  skirt; with the 100 kHz guard on each side it needs 3.4 MHz between two lines, and the BCLK
  lines are 3.072 MHz apart.  It is no UI mode (§3) and its -40 dB width is unknown.  If the
  product rack's BCLK does not reach the radio card (a bench sweep, §6.6), setting that clock's
  policy to `flag` brings its table back.
- `us_part74_part15` (a Part 74 licensee: 470-608 at 250 mW conducted, 653-657 under Part 74 and
  657-663 under Part 15) adds the 653-657 channels and, because channel 17 (488-494) is its own
  segment there, an extra compact window: each set's `us_part74_part15/README.md`.

- Every channel is legal where it sits: inside one TV channel of 470-608 (WMAS rule), or inside
  657-663 (or 653-657 for the licensee), never in 608-614 or 614-616, and its widest edge is at
  least 100 kHz above 470.000 MHz.
- The largest `G` group of each profile reaches both ends: a channel within 10 % of the span
  from 470 MHz (557 for 2G2M) and from 663 MHz (`groups_span_the_band`).  Later groups are found
  among what the earlier ones left, so some of them stop between 570 and 607 MHz: the duplex gap
  fits only three or four carriers.
- **Why so few channels per group.**  Mutual compatibility of wide carriers is what limits a
  group: a 3rd-order product of 1.3 MHz carriers spans 3.9 MHz and a 5th-order one 6.5 MHz, so
  products keep frequencies apart about as a Sidon set does.  Larger searches do not find bigger
  groups: 20 times the budget (8,000,000 checks) gave the same G1 sizes except `fg23_4g2m`
  (6 to 7), and `fg23_2g2m`'s G1 of 6 is proven best **[V, measured 2026-10-16, on the first
  set of widths: 1.3 MHz `fg23_4g1m`, floor at the occupied edge, no hardware lines; not re-run
  with the lines]**.
- **Against commercial groups.**  The repository's narrowband band plans (`band_plans/`,
  200 kHz-class analog carriers, source not checked against the makers' documents **[U]**): Shure
  G58 (470-514 MHz) has 20 groups of 4-31 channels (6 of 29-31, 7 of 9-10, 6 of 14-18, one of 4); Sennheiser
  A1 (470-516) has 20 banks of 15-16.  From memory **[U]**: Shure UHF-R and ULX-D groups list
  roughly 10-60 channels per band depending on band width and receiver.  Wideband carriers 6-12x
  wider give 4-9 per spread group over 55-190 MHz and 2-5 per compact group in 24 MHz.  A two-radio rack needs 2, so one group covers 2-4
  racks.

### 5.1 Firmware tables

`cargo chanplan generate` also writes `channel_plans/<set>/<region>/<profile>.toml`, one file
per hardware set (§6.3) and radio profile, next to `band_plans/`.  `core/chanplan_tables/build.rs`
compiles one set's files into `osrf_chanplan_tables::TABLES` (no_std consts; the set is the
build's `hw-<set>` feature, §6.3) and every set's into `all::SETS` (the `all-sets` feature, host
only); the crate contains no planning code.  A profile with no group in a set (no channel clear
of the set's lines) gets no file.  Format (integer kHz only, so the build script parses no
decimals):

```toml
region = "us_part15"
hw_set = "teensy_bench"               # the hardware set = the directory above the region
platforms = ["teensy41_rack", "teensy41_pack", "si4463_module"]  # whose lines the channels avoid
profile = "si4463_dual_gapless"       # core/chanplan device name = file stem
radio_profile = "si4463_dual_1m"      # osrf_link_mode::radio name, "" when none
occupied_khz = 1300
provisional = false
channels_khz = [470750, 471500, ...]  # every channel the groups use, ascending
incompatible = [[0, 1, -850], ...]    # [a, b, margin_khz]: indices a < b into channels_khz, sorted
[[group]]
name = "G1"                           # G1, G2, ... by size, largest first, then C1, C2, ... (§4)
kind = "band"                         # band (spread over the band) | compact (a few TV channels)
tv_channels = [14, 18, 20, 22]        # TV channels its carriers sit in (0-free, consecutive repeats dropped)
channels_khz = [472000, 475250, 495400, 511350, 523150]  # ch1.. ascending
```

**Pair advice.**  For two radios of one rack on channels `a` and `b` of the same profile,
`ProfileTable::pair(a_khz, b_khz)` returns `SameChannel` (a == b: allowed, warn),
`Compatible`, `Incompatible { margin_khz }` (warn, with the worst margin), or `NotInTable` (a
hand-entered frequency: not checked).  It is a binary search over `channels_khz` and the
`incompatible` list; no arithmetic on frequencies.  The pair set covers every two channels the
profile's groups use, within one group and across groups.  Within a group every pair is
compatible by construction (the whole group is), so only cross-group pairs can appear in
`incompatible`.

The tool fills `incompatible` by running `search::assess_set` on every pair.  With two carriers
no product lands on a third carrier of ours, and a product is never checked against its own
sources (§1.2), so under the built-in guards a pair's only term is Tx-Tx: a pair is incompatible
when its centres are closer than `occupied + tx_tx` (1.6 MHz for the 1.3 MHz profiles) and the
margin is the shortfall.  Going through the engine rather than that formula keeps the table
right if a device's guards or the model add terms.  Different radio profiles on the two radios
are not offered (§7), so pairs never cross profiles.

The list stores only the incompatible pairs because they are sparse (a channel conflicts only
with its neighbours).  A full bitset over `n` channels would take `n(n-1)/16` bytes (819 bytes
for `fg23_4g1n`'s 115 channels) against 4 bytes per listed pair (528 bytes for its 132), and
would not carry the margin.

Sizes, `us_part15` [computed by `render::firmware_bytes`, an estimate on a 32-bit target: the
struct sizes 60/28/4 bytes are asserted at compile time for 32-bit targets, string deduplication
and padding of the pointed-at data are not counted]:

| Set | Profile | Channels | Groups | Pairs checked | Incompatible | Flash (bytes) |
|---|---|--:|--:|--:|--:|--:|
| `teensy_bench` | `si4463_dual_gapless` | 29 | 7 | 406 | 15 | 630 |
| `teensy_bench` | `si4463_narrow` | 57 | 12 | 1596 | 55 | 1177 |
| `pico2_bench` | `si4463_dual_gapless` | 27 | 6 | 351 | 15 | 581 |
| `pico2_bench` | `si4463_narrow` | 51 | 10 | 1275 | 46 | 1021 |
| `product` | `fg23_4g1m` | 36 | 9 | 630 | 7 | 721 |
| `product` | `fg23_4g1n` | 85 | 16 | 3570 | 45 | 1525 |
| `product` | `fg23_4g2m` | 18 | 4 | 153 | 2 | 379 |
| `product` | `fg23_2g1m` | 27 | 7 | 351 | 5 | 557 |
| `visioncb_bench` | `si4463_dual_gapless` | 8 | 2 | 28 | 0 | 234 |
| `visioncb_bench` | `si4463_narrow` | 32 | 7 | 496 | 23 | 665 |

`us_part74_part15`: each set's `us_part74_part15/README.md`.  A build carries one set in both
regions (the four tables of a bench set, about 3.7 kB (Teensy) or 3.3 kB (Pico 2) by this
estimate; the product set's eight, about 6.4 kB), where every image carried all fourteen tables
(about 23 kB) before.  The tables are generated with no venue input (no excluded TV channels,
forbidden spans or other systems); venue plans stay in the host tool.

**Wired (branch `chanplan-ui`, 2026-10-15; host-tested, not run on hardware).**

- *Pick:* `osrf_chanplan_tables::Selection` is one radio's pick (group + channel).  It is stored
  as a hash of `region/profile/group` plus the channel frequency, so a regenerated table either
  still has that channel or the stored pick is dropped and the radio falls back to the
  configured `frequency_khz`; it never moves to another channel.  `core/persist`
  `save_chan_pick` / `load_chan_pick` (keys 12-15, two radios).
- *Control API* (`docs/control/API.md` C13, §2.5): `/carriers/{c}/region|profile|group|channel|
  channel_label|warnings`, `GET /api/v1/chanplan[?carrier=c]`; the mock and the web UI's RF page
  use it.  The old refusal of two carriers closer than the carrier width is gone; spacing is a
  warning.
- *Pico rack front panel* (`ui = "rack"`): Channel → group list → channels of the carrier's
  table (`si4463_dual_gapless`, or `si4463_narrow` for `carrier_mode = "narrow"`), Scan over
  the shown group's channels; no Band Plan item.  No pair warnings on the panel (the 4.7
  question below).  With no pick the rack uses the profile's `frequency_khz`.
- *Packs:* keep their band-plan Channel / Scan menus; the table only names the frequency on the
  Audio Stats screen (`G1 ch1 470.650 MHz`).  Display only.
- *Floor:* `frequency_khz` in a `si446x_stream` profile must keep the carrier's edges at or above
  470.000 MHz (build error otherwise, Pico 2 and Teensy apps).
- The narrowband `band_plans/` registry and the T114/MIDI menus are unchanged.

The tables are a separate crate rather than more `band_plans/` files because a group belongs to a
radio profile (a `BandPlan` does not), the pair advice has no place in `BandPlanInfo`, the
FG23 groups reach 663 MHz, past `core/ui`'s 470-516 MHz check, and new plans would shift the
registry that every build's menus index.  The later UI step can present a group through the
same `label + frequency_khz` shape as a `ChannelInfo`.

## 6. Our own hardware's spurs and hardware sets

Jacob, 2026-10-18: the group engine must account for our own hardware's spurs, and the
coordination software must use the same engine.  The finding behind it: `us_part15`
`si4463_dual_gapless` G1 was 470.750, 472.500, 482.900, 499.350, 518.650, 523.350 MHz, and on
the bench Teensy the 3.072 MHz audio bit-clock harmonics land inside the carrier at 472.500,
482.900 and 518.650; 470.750 has one 84 kHz outside its edge, inside the 100 kHz guard; 499.350
and 523.350 are clear.  The engine now reproduces exactly that (§6.7).

### 6.1 Model (`core/chanplan/src/spur.rs`, `hardware.rs`)

- A **platform** is one piece of hardware (a rack or pack board, a radio module or card): a list
  of **clocks** (name, frequency, tolerance in ppm, policy, basis, source) and a list of
  **measured lines** (centre, spread, level over the floor, policy, source).
- A **hardware set** is one rig: every platform whose lines can reach one of its receivers, and
  the carrier profiles its radios run.
- The n-th harmonic of a clock at `f` with tolerance `tol` covers `n·f ± n·f·tol/10^6` (rounded
  down; the same arithmetic as `osrf-clock-plan`, test `platforms_agree_with_the_clock_plan`).
  `spur::spurs` lists every line of a set's platforms in a window; the host tool uses the
  planning span plus 10 MHz on each side.
- Each clock and line says where it comes from: **computed** (the frequency is read from the
  clock setup in the code or the hardware documents, the series is arithmetic) or **measured**
  (seen on a bench sweep).  Every built-in clock is computed.  Measured lines are data
  (`channel_plans/spurs/<platform>.csv`, §6.5).

### 6.2 The rule

`region::place` refuses a centre (`Refusal::Spur(i)`) when the carrier's **widest known span**
(`Spectrum::widest`: the -40 dB width where it is known, else the -30 dB or occupied width,
whichever is widest, as for the 470 MHz floor) **plus `Guards::forbidden` (100 kHz)** holds a
line whose policy is `exclude`.  Candidates come from `place`, so the groups, the per-N table and
the compact windows never use such a centre.  The check runs after every other rule, so a
channel refused for another reason keeps that reason.

**Exclusion, not demotion, by default.**  A group table is a promise that its channels can be
used; a channel with our own BCLK line inside its receiver bandwidth is a channel every pack on
that rig hears the line on, at every venue, and the operator cannot see why.  The cost is
moderate: the bench Teensy set keeps 4 `G` groups of 5 channels for the 1.3 MHz carrier (a
two-radio rack needs 2).  So every clock that reaches a pin or a board trace and runs in the
rig's images is `exclude`.  **Flag** (the channel stays and the documentation tables mark it,
`[[flagged]]` in the TOML/JSON and "Flagged channels" in the Markdown) is for clocks with no
evidence that they radiate: those that stay inside a chip (core, bus and PLL clocks) or reach a
pin only in some builds (the Pico 2's display SPI).  **Off** is for lines a plan cannot avoid
(closer together than any carrier: LRCLK 48 kHz, the radios' ~1 MHz data clock) and clocks that
only toggle in bursts (SPI to the radio, I2C, UART) or only in bench binaries; they stay in the
data with the reason, so the omission is visible.

Configurable: each clock's policy (`hardware.rs`), each measured line's (its CSV row), and for a
what-if the venue file's `spur_policy = "data" | "exclude" | "flag"` (`cargo chanplan plan`).  The
firmware tables carry no flags: the flagged channels are listed in the documentation tables
only (an open item if the rack UI should show them).

### 6.3 Hardware sets, and which firmware carries which

| Set | Platforms | Profiles | Carried by |
|---|---|---|---|
| `teensy_bench` | `teensy41_rack`, `teensy41_pack`, `si4463_module` | `si4463_dual_gapless`, `si4463_narrow` | `profiles/teensy41_audio_app` (rack and pack images; feature `hw-teensy-bench`); host builds and tests with no `hw-*` feature (core/control, core/ui, the control mock) |
| `pico2_bench` | `pico2_rack`, `pico2_pack`, `si4463_module` | the same | `profiles/pico2_audio_app` (feature `hw-pico2-bench`, on both the dependency and the build dependency, so the build script's table index is the image's) |
| `product` | `rt1176_rack`, `fg23_card`, `teensy41_pack` | `fg23_2g1m`, `fg23_2g2m`, `fg23_4g1m`, `fg23_4g1n`, `fg23_4g2m` | no image yet (`profiles/rt1176_audio_app` does not use the tables); feature `hw-product` |
| `visioncb_bench` | `visioncb_rack`, `teensy41_pack`, `si4463_module` | `si4463_dual_gapless`, `si4463_narrow` | `profiles/rt1176_rack_app` and its M4 (`profiles/rt1176_rack_m4`), feature `hw-visioncb-bench` on both (Jacob, 2026-10-24): the panel's Group / Ch picker and the control API use `us_part15` `si4463_dual_gapless` (the rack's `dual_gapless` carrier) |

- A firmware image carries **one** set: its rack's platform plus the pack platforms that rig runs,
  and only the profiles its radios run.  Two `hw-*` features in one build is a build error.  That
  keeps the image's tables at about 3-6 kB (§5.1), down from about 23 kB for all fourteen tables.  Measured on the release builds of every `configs/*.toml` against 666547d7 (2026-10-18,
  `arm-none-eabi-size`): the Pico 2 images' text is 18.1 kB smaller; the Teensy images change by
  -8 to +16 bytes (they link little of the tables); the RT1176 and T114 images are unchanged;
  `pico2_pack_div` and `pico2_rack_ui` overflow RAM by the same amounts before and after.
- `osrf_chanplan_tables::HW_SET` and `HW_PLATFORMS` name what the image's tables were made for.
  The stored pick (`Selection`) is unchanged: it is a hash of `region/profile/group` plus the
  frequency, so a pick made under another set's tables, or before this change, no longer
  resolves unless that group still has that frequency, and is dropped, never moved.
- **Mixed rigs** (a Teensy rack with a Pico 2 pack, the product rack with a bench pack) are not
  baked into any image.  The coordinator plans them from a list of platforms:
  `cargo chanplan spurs teensy41_rack,pico2_pack,si4463_module` lists the lines, and a venue
  file with `hardware = "teensy41_rack,pico2_pack,si4463_module"` plans groups that avoid them.
  A Teensy rack's own tables do not avoid a Pico pack's 12.5 MHz MCLK lines.
- The `product` set's pack is the RT1062 pack (memory note: pack CPU RT1062) with the Teensy
  4.x clock table; its own audio clocks are an assumption until that pack exists.

The tables are the contract as before (§0): `committed_tables_are_current` covers every set's
files, `compiled_firmware_tables_match_the_engine` checks every set through `all::SETS` with the
set's lines in the environment, and the `osrf-chanplan-tables` tests read every set back.

### 6.4 The platforms (all **computed**; full lists with sources in each set's `spurs.md`)

Clocks marked `exclude` unless noted.  "Lines" = harmonics in 460-673 MHz.

- **Teensy 4.1, rack and pack** (`profiles/teensy41_audio_app`): SAI1 BCLK 3.072 MHz (64 fs,
  `sai_in.rs` RCR2 / `sai_out.rs` TCR2 DIV 1; 100 ppm; x150..x219), SAI1 MCLK 12.288 MHz
  (PLL4 688.128 / 56, pin 23; 100 ppm), the 24 MHz crystal (50 ppm assumed), USB HS 480 Mb/s
  (500 ppm).  `flag`: core 600 MHz, IPG 150 MHz, FlexIO1 root 60 MHz (PLL3 480 / 2 / 4).  `off`:
  LRCLK 48 kHz, the radio's DCLK (~990 kHz into FlexIO), LPSPI 4 MHz, LPI2C, LPUART, the ENET
  50 MHz reference (only the `enet_linkdown` bench binary) and the 24.576 MHz MCLK of the
  `sai_loopback` bench binary (its lines are a subset of 12.288 MHz's).  No production image
  runs fs other than 48 kHz or MCLK 24.576 MHz.  A `tone` rack starts no SAI1; the table keeps the
  lines (a rig has packs, which run SAI1).
- **Si4463 module** (Ashining AS10-M4463D): 30 MHz crystal (`main.rs`, `boards/pico2`, every WDS
  table `RADIO_XO_FREQ 30000000`), 20 ppm (the module data sheet gives none; the bench budget,
  FREQ_TRACK 2026-10-18; `osrf-clock-plan` assumes 50).  The product Si4463 card uses a 30 MHz
  TCXO (Epson TG2520SMN); no set has it yet.
- **Pico 2** (`profiles/pico2_audio_app`): 12 MHz crystal, codec MCLK 12.5 MHz (PLL_SYS 200 /
  16, GPIO 21; 100 ppm), I2S BCLK 3.072 MHz (the SGTL5000 master), QSPI SCK 100 MHz.  `flag`:
  display SPI 32 MHz, sys 200 MHz, PLL_USB 48 MHz.  `off`: LRCLK, the radio's DCLK into PIO1,
  radio SPI 8 MHz.
- **VisionSOM-RT1176 rack on our mainboard** (`boards/rt1176`, `profiles/rt1176_audio_app`):
  24 MHz crystal, SAI1 MCLK 12.288 MHz (audio PLL 393.216 / 32; measured 12.2888-12.2890 MHz
  on the SAI clock, not a line), SAI1 BCLK 3.072 MHz, FlexSPI 100 MHz, USB HS, the mainboard's
  RMII reference 50 MHz and its PHY crystal 25 MHz, the MCLK generator's 50 MHz crystal (ZL30252,
  not configured by any firmware yet).  `flag`: M7 798 MHz, audio PLL 393.216 MHz (no lines in
  the span).  `off`: LRCLK, LPI2C.  No SEMC/SDRAM clock is set by our firmware.
- **FG23 radio card**: 39 MHz TCXO (ECS-TXO-20CSMV4-390, ±1.5 ppm; OpenStageRF-Hardware
  `radio_card_brief_2026-10.md` §4.4 and §4.6: x13..x17 = 507, 546, 585, 624, 663 MHz in the
  band; x12 = 468 is under 470).  `flag`: the 78 MHz DPLL SYSCLK (xG28 bench).  `off`: the
  ~1-2 Mb/s stream clock to the host, the control SPI.

- **VisionSOM-RT1176 rack on SoMLabs' VisionCB carrier** (`visioncb_rack`, `profiles/rt1176_rack_app`,
  the bench rack on the expansion headers; 2026-10-24): 24 MHz crystal, FlexIO2 I2S BCK
  3.07175 MHz (SYS_PLL2 528 x 18 / PFD3 17 / 7 = 79.866 MHz / 26, -81 ppm from 3.072, untrimmed,
  so 50 ppm; 3.0769 MHz from SYS_PLL3 until 2026-10-24; not the mainboard's 3.072 MHz SAI1
  BCLK, and no MCLK), FlexSPI 100 MHz, USB HS, the carrier's KSZ9031RN Ethernet
  PHY reference 25 MHz (the KSZ9031RN data sheet requires 25 MHz; RGMII RX_CLK / TX_CLK are 25 MHz
  at 100 Mb/s; **the board's part and its tolerance are unverified**, no VisionCB schematic, 50 ppm
  assumed) and the ENET2 root 125 MHz (`http-api`; its lines are a subset of 25 MHz's).  `flag`:
  M7 798 MHz, the FlexIO2 root 79.866 MHz, the BUS root (~198 MHz as the boot ROM leaves it).  `off`:
  LRCK 47.996 kHz, the radio's DCLK, LPSPI2 4 MHz, LPI2C.  The `visioncb_bench` set adds the
  Si4463 module and the Teensy 4.x pack (the bench pack, 2026-10-24).  With the rack's BCK at
  3.0769 MHz, 1.6 kHz/harmonic off the pack's 3.072 MHz (about 0.75 MHz apart at 470 MHz), the
  two combs left the 1.3 MHz carrier one `G` group of five channels [computed].  With the BCK
  at 3.07175 MHz (~38 kHz from the pack's lines in the band) it gets four `G` groups (6, 5, 4
  and 4 channels) and two compact groups [computed, 2026-10-24].

Lines per set in the span (exclude / flag): `teensy_bench` 204 / 14, `pico2_bench` 221 / 26,
`product` 218 / 9, `visioncb_bench` 195 / 10 [computed].

### 6.5 Measured lines: the input format

`channel_plans/spurs/<platform>.csv`, one per platform, read by the host tool and added to that
platform's built-in clocks; the ports parse the same format (`parseLines` / `parse_lines`):

```text
# comment lines start with '#'
freq_hz,spread_hz,level_db,policy,source
470016000,50000,7,exclude,SAI1 BCLK x153, inferred; xG28 sweep 2026-10-14 ...
```

`spread_hz` is the half-width counted around the line (the sweep's bin and the line's drift),
`level_db` dB over the sweep's floor (0 when not recorded), `policy` `exclude`, `flag` or `off`,
and `source` the rest of the row (commas allowed).  Integers only.  The planned xG28 receiver
sweep of each platform adds rows here; regenerating the tables (`cargo chanplan generate`) then
fails `committed_tables_are_current` until the tables are committed with the file.

`teensy41_rack.csv` holds what has been measured so far **[measured, attribution inferred]**:
466.944, 470.016 and 479.232 MHz (xG28 board A in RSSI-sweep mode, 100 kHz bins, about 5-10 dB
over the floor, 2026-10-14; present while SAI1 ran, gone at reset and in HalfKay; BCLK x152,
x153, x156, of which 152 and 156 are also MCLK x38, x39; the pad-drive A/B images that would test
the attribution were built but never run), as `exclude`; and 480.9 MHz (present before the audio
clocks started, about 1900 ppm off 480 MHz, unexplained) and 485.6 MHz (a blip 0.4-1.9 s after
each watchdog reset, unexplained), as `flag`.  Not entered, because no single line was isolated:
the 474-486 MHz comb on board B and the sporadic bursts with everything unplugged
(`zg28_bench.md`).  The three SAI lines coincide with computed BCLK lines, so they change no
table; they are there as the evidence.

**Measured lines.**  A measured file lists lines an engineer marked on a bench sweep of our own
hardware (a property of the device, like WWB's receiver spur rules, coordination PLAN FC7), not
venue occupancy.  Nothing in the tool, and nothing that writes these files, thresholds a scan
into lines on its own.  The tool
reads the file as an imported file.  The rest is unchanged by
this: the operator still picks from the tables, the rack runs no spur math, and a rack scan still
sweeps the shown group's channels (fewer channels, each still measured on its own).

### 6.6 Owed

- A bench sweep of each platform with the planned xG28 receiver, entered in its CSV: the Teensy
  pack, both Pico 2 boards, the RT1176 rack (does its BCLK reach a radio card in the same case?
  If not, its policy can drop to `flag` and `fg23_2g2m` gets a table back) and the FG23 card's
  TCXO lines.
- The pad-drive A/B test of the BCLK attribution (`clk_pad.rs`, images built, not run).
- Tolerances: every crystal's 50 ppm is assumed; the Si4463 module's 20 ppm is a budget.
- Whether the rack UI or the control API should show flagged channels (firmware tables carry no
  flags today).
- The FG23 card's control SPI rate (brief §6.2 placeholder) and the product pack's audio clocks.

### 6.7 The bench Teensy result, and the gig image

`us_part15` `si4463_dual_gapless`, set `teensy_bench` **[computed]**:

| Old G1 channel | Line inside the -40 dB span plus 100 kHz | Verdict |
|---|---|---|
| 470.750 | BCLK x153 470.016 ± 0.047 MHz (and the measured 470.016 line): 37 kHz under the edge with its drift, inside the guard | excluded |
| 472.500 | BCLK x154 473.088 ± 0.047, inside the carrier | excluded |
| 482.900 | BCLK x157 482.304 ± 0.048, inside | excluded |
| 499.350 | none (nearest BCLK x163 500.736, 686 kHz past the edge) | clear |
| 518.650 | BCLK x169 519.168 ± 0.052, inside | excluded |
| 523.350 | none (nearest BCLK x170 522.240, 408 kHz past the edge) | clear |

New G1: **472.000, 475.250, 495.400, 511.350, 523.150 MHz** (TV channels 14, 18, 20, 22); G2
471.000, 474.000, 493.350, 508.650, 520.150; G3 477.650, 486.650, 499.150, 515.150, 517.350; G4
478.400, 481.150, 504.900, 514.400, 521.150.  Clearance from each new G1 channel's 1.3 MHz edge
to the nearest line of the set: 391, 212, 109, 690 and 208 kHz; **511.350 MHz has the most** (the
nearest line is the Si4463 crystal's x17 at 510.000), then 472.000.

The gig pack on branch `teensy-gig-pack` sweeps `osrf_audio::follow::gig::GROUP1_KHZ`, a copy of
the old G1 (`core/audio/src/follow.rs`).  To follow the new table it needs `GROUP1_KHZ =
[472_000, 475_250, 495_400, 511_350, 523_150]` (five entries, the array length changes from 6),
its host tests updated (they use 470 750, 482 900, 499 350, 518 650 and 523 350 as rack
channels), and the rack's `frequency_khz` on one of those channels (511 350 suggested).  Not
changed here.

### 6.8 Forbidden spans and `osrf-clock-plan`

`Env::forbidden` stays: a venue's own interferers (`forbidden_mhz` in the venue file), kept
`Guards::forbidden` clear of the occupied span.  `osrf-clock-plan` (`core/clock_plan`) stays too:
the Teensy boot log and the xtask config check use it for one configured frequency; its Teensy
and Pico 2 clocks must match the engine's (`platforms_agree_with_the_clock_plan`, except the
Si4463 crystal's tolerance, 50 ppm there and 20 here).

### 6.9 The ports and the coordination software

The coordination software must give the same answers as the firmware tables.  Two ways were
open: call the Rust engine compiled to WebAssembly (identical by construction), or keep the
TypeScript and Python ports in step under the shared vectors.  **Chosen: the ports stay, extended
with the spur model, the hardware data and the measured-line parser, and checked by vectors**,
because:

- the model added here is integer arithmetic over short lists (harmonic spans, a gap test), so
  the vectors can cover it at its edges to the hertz: every built-in clock's harmonic arithmetic
  and harmonic ranges, every platform's and set's line list, the rule at ±1 and ±2 Hz around
  every line edge for a raster-free test device whose -40 dB width is wider than its occupied
  width, the built-in profiles on their raster against each set, flags, the file parser with
  malformed inputs, and group plans with each set's lines (`spurs.json`, `plan.json`,
  `place.json`, `data.json`);
- the built-in platforms and sets are checked field by field against `data.json`, so the data
  cannot drift from the Rust consts;
- the existing contract stays one contract: a port is right when it matches the vectors, and the
  committed tables and their tests are what the firmware carries.

The WebAssembly route remains available (`docs/coordination/rfutils/chanplan-wasm-ws` is a
prototype) and would remove the porting work.  **Decided (Jacob, 2026-10-18, PLATFORM_PLAN D66):**
the ports and vectors now; the coordination app moves to the Rust engine compiled to
WebAssembly when it is built.
`ports/check.sh` runs the vectors check and both ports.

## 7. How the rack and pack would use it

These rules decide what the engine may do in the product:

- **Channels and groups (Jacob, 2026-10-14).** A channel is one centre frequency for one radio's
  carrier; a group is a set of channels that are compatible with each other.  Each radio on a rack
  picks its own channel.  Picking the same channel for both radios is allowed but shows a warning;
  so does a pair of channels from different groups that fails the intermod check below.
- **The operator picks** the group, channel and radio profile.  The rack's
  UI, web page or the control app shows the group tables, and the operator chooses.  Automatic
  choice by the rack, for example a scan picking a group, is **not built**.  The rack does not run the engine (§0, Jacob 2026-10-15), so
  it ranks nothing: a rack scan can show its readings next to the tables' channels.  Any
  ranking of groups on a scan happens in the host coordination software, for display, and is
  never wired to retune on its own.
- **Spacing and intermod checks are advice in host software** and never change how the rack runs
  its radios.  The compatibility of two carriers the operator entered by hand is shown
  as a warning; the rack still runs what was entered.  The rack does no spacing or intermod
  math: its UI can only look up the precomputed pair advice (§5.1).  The
  looked-up advice is shown in the control app / web client.
- **Scans** measure every candidate channel on the selectable raster and rank candidates on their
  own measurement, with no band-wide estimate from a subset.  A scan that judges groups
  measures each group's channel frequencies, not one reading per TV channel.
- **Nothing on air beyond format 3:** group and channel numbers, tables and profile names never go
  on air.  A retune carries only `{new_frequency, key_fingerprint}`, and radio profiles are
  never named (`docs/link/mode_profile_id.md` MP4).
- **The pack holds the same tables locally, for display only:** it can show "G5 ch2" for the
  frequency it is on.  It must not use the tables as a recovery or backup list.  Its recovery
  order is fixed (stored new frequency, last channel, its own learned history, full
  sweep), and packs get no pre-stored backup frequencies, so a sweep ordered by group
  tables is not a feature.  No pack menu of stored systems.
- **Both carriers of a two-radio rack** on different radio profiles: not offered.
  The engine can plan mixed widths, but the product does not offer it.
- **Never assign intermod frequencies on purpose**: the engine does the opposite by
  construction.
- **Our own hardware's spurs** (§6.5): measured lines are marked by an engineer on a bench
  sweep, never thresholded by the tool; the rack does no spur math and the operator
  still picks.

## 8. Verified and unverified

**Verified [V]:** the CFR text (15.236, 74.802, 74.861, 73.603, eCFR 2026-10-14) and the Figure 3
shape (ETSI PDF page 20).  The quoted Shure/Sennheiser statements were fetched as pages; WebSearch
was out of quota, so they were found through manufacturer sites and the Wayback Machine.  Also
verified: every unit and integration test listed below, determinism, and the generation time.

**Unverified [U]:**

- every spectrum width in §3: the Si4463 numbers and the FG23 declared widths come from mask
  simulations, and the FG23 skirts from an RSSI sweep on kits matched for 868/915 MHz;
- the Shure and Sennheiser group sizes in §5 (the repository's `band_plans/`, not checked against
  the makers' documents; the UHF-R and ULX-D figures are from memory);
- the guard defaults (design values, not tuned against a bench);
- every clock line in §6 is computed; the measured lines' attribution to BCLK is inferred, and
  every crystal tolerance is assumed (§6.6);
- WWB, IAS and WSM default numbers (not found);
- the 3-transmitter +6 dB claim (not encoded);
- whether the FG23 declared B must grow to its -40 dB width (§3);
- the allocations of 451-455 and 456-470 MHz.

**Owed:**

- an intermod bench (R27 item 4) to set `im3_*`/`im5_*` from measurement;
- the mask measurement on an analyser for every profile;
- a Part 74 Hawaii variant if anyone needs it (the data is one row);
- tables for other regions (EU, UK, AU, JP reach about 694-698 MHz; the FG23 tunes to 727): one
  region of data each, then `TABLE_REGIONS` in tools/chanplan.

## 9. Repo items that break the 470.000 MHz floor today

Checked on 2026-10-14 against the `dual` (1.3 MHz) and `narrow` (0.9 MHz) carriers [computed]:

- **19 configs at `frequency_khz = 470000`**: every `configs/*si4463*`, `pico2_pack_div`,
  `pico2_rack_quad`, `pico2_rack_ui` and the Teensy rack/pack configs.  This puts the lower edge
  at 469.35 MHz (dual) or 469.55 MHz (narrow).  `configs/README.md` also says "the 470 MHz modules
  want `470000`".  The lowest legal centres are 470.650 (dual) and 470.450 (narrow).
  `pico2_pack.toml` and `pico2_rack.toml` sit at 471.000, which is fine.
- **Imported vendor band plans** in `band_plans/`.  These are narrowband plans used as menus for
  wide carriers: `shure_g58_g1/g2/g3/g5/g7/g15` and 15 of the 20 `senn_a1_b*` have first channels
  at 470.100-470.625 MHz, edges below 470 for the dual carrier.  Most of them also have 1-8
  centres whose dual-carrier span crosses a TV channel edge (15.236(f)(2)).  `band470.toml` (471-509
  in 1 MHz steps) has 6 centres that straddle a channel edge (476, 482, ... 506), though none below
  470.
- Nothing was changed: these are bench settings, and fixing them is a separate change.

## 10. Commands and tests

```
cargo chanplan generate            # writes docs/rf/channel_plans/<set>/<region>/ and channel_plans/<set>/<region>/
cargo chanplan check               # the committed tables are what generate makes
cargo chanplan plan VENUE.toml     # excluded TV channels, forbidden spans, other systems (tools/chanplan/src/venue.rs)
cargo chanplan vectors             # writes the ports' shared test vectors, core/chanplan/vectors/ (ports/README.md)
cargo chanplan spurs teensy_bench  # a set's (or a comma list of platforms') lines in the planning span
cargo test --target aarch64-apple-darwin -p osrf-chanplan          # 33 unit tests
cargo test --target aarch64-apple-darwin -p osrf-chanplan-tool     # 12 table + 2 vector tests (about 100 s with --release)
ports/check.sh                     # vectors current, then the TypeScript and Python ports against them
cargo test --target aarch64-apple-darwin -p osrf-chanplan-tables   # 16 firmware-table tests
```

Unit tests (`core/chanplan/src/tests.rs`):

- IMD: equal spacing fails on `2f2 - f1`; unequal spacing passes; the 3-transmitter product is
  found; product spans are the weighted width sums (all three bases); wide products hit where
  narrow centres miss; Tx-Tx is edge to edge; a source is never its own victim; the incremental
  margin equals the full assessment.
- Rules: channel 37 is outside every US band; 614-616 takes mics but not WMAS; 657-663 is WMAS at
  20 mW, and 653-657 is Part 74 only; power steps at 1 MHz and is 250 mW conducted under Part 74;
  the Si4463 gap and band bottom (525.0 fits channel 23, 470.0 is refused); WMAS stays in one TV
  channel; excluded channels and forbidden spans; Hawaii has no channel 17; off-raster centres;
  nothing of ours below 470 even where the rules allow it; a Part 74 licensee has 653-657 under
  Part 74 and 657-663 under Part 15, never across 657; the floor holds at the widest known
  edge plus the margin.
- Spurs: harmonic spans are n times the tolerance (as `osrf-clock-plan`); `off` clocks are not
  listed and the list keeps platform, clock and harmonic order; a line inside the widest span
  plus the guard refuses to the hertz and a `flag` line does not; the old G1 against the bench
  Teensy set; sets name known platforms and profiles.
- Search: candidates respect the window, channels and raster; the spacing bound and the search
  match brute force; the search is deterministic; a fixed carrier is kept clear; TV windows tile
  the tunable channels.

Table tests (`tools/chanplan`): the tables (documentation and firmware) and the ports' shared
vectors are current and deterministic; every group is compatible and legal; no planned edge is
below 470; every channel sits inside 470-608 or 657-663 (653-657 only for the licensee), the
Si4463 stays at or below 525 MHz, and both 4G1 profiles reach 600-608, 657-663 and (licensee)
653-657; spread groups are `G1`..`Gn`, largest first, at least 4 channels, ascending, every two
channels of a group compatible, no channel in two of them, and G1 within 10 % of both ends of the
band the radio can tune (`groups_span_the_band`); compact groups are `C1`..`Cn` after them, each
inside one window, at least 2 channels, compatible, disjoint (`compact_groups_sit_in_one_window`);
the lowest channel is at or above the lowest centre the -40 dB floor allows, and the first
channels per set are pinned (`the_40db_skirt_stays_above_470_with_its_margin`); no planned
channel holds an `exclude` line of its set (`no_channel_holds_an_excluded_line`); the old bench G1
meets exactly the BCLK lines of Jacob's finding (`the_old_bench_g1_meets_the_teensy_lines`); the
Teensy and Pico 2 platforms agree with `osrf-clock-plan` (`platforms_agree_with_the_clock_plan`); the compiled firmware consts carry the plans'
groups, and their pair advice equals the engine's verdict on every pair of every profile's
channels, for every hardware set (`compiled_firmware_tables_match_the_engine`).

Firmware-table tests (`core/chanplan_tables`, no planning code): every set carries its profiles
once per region, and a build without a `hw-*` feature carries `teensy_bench`; the declared widths (1.3, 2.05, 2.45, 2.3 MHz); the first channels and the -40 dB
floor; a known group reads back; groups are numbered `G` then `C`, at least 4 / 2 channels,
disjoint within a kind, a compact group inside 24 MHz, G1 near both band ends; group channels are table channels,
ascending; no edge below 470 MHz and every channel inside the band;
every pair inside a group is compatible; the advice is symmetric and matches the
`occupied + 300 kHz` spacing; the same channel and a hand-entered frequency.
