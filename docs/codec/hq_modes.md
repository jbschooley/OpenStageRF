# High-quality link modes: three stereo per ~2 Mb/s, a mono member, and 804 vs 768 (2026-10-16)

Branch `hq-modes` (from `private/layouts-any` 4036abd1).  Jacob: "would like to add a higher
quality 3 mix per 2mbps mode though, that one i will use with my band (3 on 1 radio, 2 on the
other ...)", "yes we probably want a mono hq codec", and "max quality good question, what would
downsides be of picking 804?".

Tags: **[measured]** = codec-lab / a host test on this branch; **[emulated]** = instruction counts
in unicorn with the in-order M7/M33 cost model (`codec_m7count`, `tools/link_m7count`), not a
board; **[estimate]** = derived from those and the measured rack loads of `docs/codec/carrier_fit.md`;
**[computed]** = arithmetic from the format.  **Nothing here ran on a radio or a board**, and the
~2 Mb/s block is PROVISIONAL (`docs/link/layouts_any.md` §2).

## 0. Summary

- **New link mode `high_quality`, family 11** (local id 6; the next free family and id: 0-10 are
  taken or retired).  Stereo `sb528hq` (528 kb/s, A [10,8,5,0] B [10,6,5,0]), mono `sb264hqm`
  (264 kb/s, [10,7,5,0] and a 5-bit resync field).  Three stereo mixes fill the ~2 Mb/s block's
  631 bits exactly (`[S, S, S]`, profile **0x0B13**), under one BCH(m 9, t 7) + 7 detection bits
  over both channels' 0-12 kHz bands.  32 rows in all: every row of at most 6 slot units at
  ~2 Mb/s, and `[S]`, `[M]`, `[M, M]` at 1 Mb/s (0x0B00-0x0B1F) [measured: host test].
- **Quality** [measured, masked NMR, five tracks, mean]: `sb528hq` -24.2 dB against `standard`'s
  -14.2, `sb540rs_m168`'s -20.0 (the earlier 3-mix lab preset) and `sb804rs_m168`'s -25.1; the mono
  `sb264hqm` -24.0 against `standard`'s mono (`sb192m_m168`) -12.6.  The gain comes from band 0
  (0-6 kHz) at 10 bits, which needs the 10-bit fixed-point build (`osrf_codec::hq::fx`) at both
  ends; the best allocation that stays within the shipping 8-bit codec scores -18.1.
- **Errors** [measured, sim]: at BER 1e-3 the three-stereo carrier conceals nothing; at 3e-3 it
  keeps 0.2-4 % disturbed frames where `standard`'s four stereo on the same block has 2-24 %; it
  fails more blocks than `standard` at 3e-3 (0.3-0.4/s against 0.0-0.1/s) and many more at 1e-2,
  where every mode is broken anyway.
- **CPU** [emulated / estimate]: the `sb528hq` encoder costs 6.8 % more than `standard`'s, the
  decoder 4 % more; the block's FEC 28.7k model cycles at the rack.  Jacob's band setup (3 HQ on
  one radio, 2 `standard` on the other) is **~85 % of the RT1176 M7 at 798 MHz** (estimate), and
  does not fit a single 600 MHz RT1062 core (~113 %).  At the pack the BCH(9, 7) over 441 data
  bits is the costliest check yet: worst diversity pair 136k model cycles at 3e-3, 211k at 1e-2.
- **804 vs 768: pick 768** (§4).  804 fills the 1 Mb/s block to the last bit (0 spare: no room for
  detection bits beside the control bit), its 67-bit groups do not fit the transport's 64-bit group
  packing (it decodes as garbage through `osrf_audio` today [measured]), and its band-0-only code
  conceals 4x the groups at 1e-3; it buys 0.04 dB of masked NMR and 0.7 % less encoder work.
- **Listening set**: `~/Documents/codec_listen/hq_modes/` (keys in `hq_modes_key/`), not rated.

## 1. Budgets [computed]

The ~2 Mb/s block: sync 16 + header 8 + 632 payload + guard 4 = 660 bits, 3000 a second; a plan
may use 631 bits (the control bit the last of 632).  Less descriptor 8 and tag 8: 615 for mixes.

| row | per stereo mix | side fields | parity | plan |
|---|---|---|---|---:|
| `[S, S, S]` | 4 x 44 + resync 5 = 181 | 2 (mix 2) | BCH(9, 7) 63 + 7 detect | 16 + 543 + 2 + 70 = **631** |

A 45-bit preset (`sb540rs_m168`'s budget) leaves 58 parity bits (t 6); 44 bits is the most that
keeps t 7, the table code `range` already runs (`one::W9_7`).  The data the code covers: 16 + 3 x
(4 x 34 + 5) + 2 = **441**, so the codeword (511) just fits m 9: the 0-12 kHz bands are 34 bits a
group (A 10+8, B 10+6), the most m 9 allows at t 7.

## 2. The 3-mix stereo preset `sb528hq`

### How it was chosen [measured]

Masked NMR (`tools/codec_lab/masked_nmr.py` from `codec-quality` f46a2f5b: a simplified PEAQ
noise-to-mask ratio, 80 Hz-18 kHz, lower is better; `docs/codec/quality1.md`) on the five
references of `quality1`/`ns_cheap` (FF, WC, CoE 45 s; notes 17 s; syn 97 s), fixed point, codec
only.  Sweeps at 44 bits a group, all `sb540rs_m168` otherwise (16+8 tree, loading thresholds
0.375, floor -18, adaptive stereo, resync field):

| sweep | allocations | best mean NMRtot |
|---|---:|---:|
| every band <= 8 bits (the shipping `osrf_codec::fx`) | 184 | -18.14 (A [8,8,6,0] B [8,8,6,0]) |
| band 0 at 9 bits | 143 | -21.44 (A [9,8,6,0] B [9,7,5,0]) |
| band 0 at 10 bits (A 10, B 8-10) | 109 | -24.43 (A [10,9,4,0] B [10,7,4,0]) |

- **Band 0 is where it is heard.**  quality1 found `standard`'s worst noise is band 0's flat noise
  over quiet 3-6 kHz (the step follows the bass); each band-0 bit takes ~3 dB off the mean.  12-18
  kHz moves the mean by tenths at these rates.
- **18-24 kHz**: masked NMR does not score above 18 kHz; 3 bits a channel there cost ~1.4 dB below
  18 kHz (A [10,7,3,3] B [9,6,3,3]: -22.97).  `sb528hq` drops the band, as `standard` does since
  `sb372hf_a`; the listening set has the 3-bit version as its own letter, for the ear to decide.
- **Pick**: A [10,8,5,0] B [10,6,5,0], -24.22, 0.2 dB under the sweep's best, because the best's
  0-12 kHz bands are 36 bits a group and their codeword (465 + 70 bits) needs m 10, a BCH without
  tables.
- Loading thresholds, on A [9,8,6,0] B [9,7,5,0] (-21.44 at 0.375): 0.3 -22.09 (better on FF,
  CoE, notes and syn, 0.9 dB worse on WC), 0.4375 -20.22, 0.5 -18.05.  Kept at 0.375, the HQ
  presets' value.

### Clean, codec only [measured]

| codec | kb/s | masked NMRtot FF / WC / CoE / notes / syn (mean) | ADF % | quiet NMRtot | segSNR |
|---|---:|---|---|---|---|
| `standard` (`sb372hf_a`) | 372 | -21.2 / -15.0 / -12.0 / -9.8 / -13.1 (-14.23) | 0.0 / 3.0 / 5.8 / 19.5 / 6.7 | -19.1 / -21.0 / -7.0 / -18.8 / -14.6 | 36.4 / 41.7 / 37.5 / 43.0 / 40.7 |
| `sb540rs_m168` | 540 | -27.0 / -22.6 / -14.2 / -16.5 / -19.6 (-19.98) | 0.0 / 0.0 / 3.9 / 6.4 / 2.4 | -25.4 / -29.0 / -8.9 / -20.9 / -21.9 | 42.0 / 44.9 / 43.3 / 46.1 / 45.1 |
| `sb516rs_m168` | 516 | -26.8 / -22.6 / -14.2 / -16.5 / -19.6 (-19.94) | 0.0 / 0.0 / 3.9 / 6.4 / 2.4 | -25.4 / -28.9 / -8.9 / -20.9 / -21.9 | 41.9 / 44.7 / 43.3 / 46.0 / 44.8 |
| best <= 8 bits (A [8,8,6,0] B [8,8,6,0]) | 528 | -28.6 / -19.2 / -14.0 / -13.2 / -15.7 (-18.14) | 0.0 / 0.0 / 3.9 / 11.8 / 6.2 | -25.2 / -24.9 / -8.5 / -19.6 / -19.5 | 40.1 / 41.9 / 41.6 / 43.2 / 41.6 |
| **`sb528hq`** | 528 | **-29.9 / -29.3 / -14.5 / -20.3 / -27.1 (-24.22)** | 0.0 / 0.0 / 3.7 / 2.1 / 0.4 | -28.9 / -31.2 / -9.1 / -23.7 / -33.0 | 40.5 / 42.0 / 42.4 / 43.4 / 41.8 |
| A [10,7,3,3] B [9,6,3,3] (18-24 kHz kept) | 528 | -26.3 / -28.4 / -14.3 / -19.7 / -26.1 (-22.97) | 0.0 / 0.0 / 3.7 / 2.4 / 0.4 | -27.4 / -34.0 / -9.0 / -23.7 / -33.4 | 41.3 / 44.7 / 43.8 / 46.2 / 44.5 |
| `sb768rs_m168` | 768 | -31.5 / -31.0 / -14.3 / -20.9 / -27.6 (-25.08) | 0.0 / 0.0 / 3.6 / 1.8 / 0.3 | -29.9 / -36.9 / -8.9 / -23.9 / -33.5 | 43.4 / 45.1 / 44.4 / 46.4 / 45.9 |
| `sb804rs_m168` | 804 | -31.6 / -31.1 / -14.3 / -20.9 / -27.6 (-25.12) | 0.0 / 0.0 / 3.6 / 1.8 / 0.3 | -30.0 / -36.9 / -8.9 / -23.9 / -33.5 | 43.5 / 45.1 / 44.4 / 46.4 / 45.9 |

- segSNR (full band) is lower for the presets without 18-24 kHz: on WC what is lost there is the
  tree's own alias images (`docs/codec/hf_realloc.md`), so it is not read as a loss here.
- **CoE's floor.**  CoE stays at -14.2..-14.6 for every preset up to 804: its last 10 s (a quiet
  tail) has the 6-12 kHz region as the worst band in 94-96 % of disturbed frames whatever the bits.
  quality1 traced it to channel A band 0's noise leaking past 6 kHz through the 8-tap second split
  (a 16-tap tree took 2-7 dB off there, +0.34 ms).  Not addressed here.

### The FEC: two low bands, one codeword [measured, sim]

`Fec::LowBands2` (new): both channels' bands 0 and 1 (0-12 kHz) under the block's one codeword;
`OneCodeword::Fill` (`range`'s and `direct`'s rule): every bit the block leaves, up to t 7.
Against band 0 only (`standard`'s `Block45LowBand`, the same `sb528hq` bits, its codeword 273 +
70: BCH(9, 7) + 7) and `standard`'s four stereo mixes on the same block, through `codec-lab link
--pack` (sim PHY, fixed point, the pack's decode job and PLC, last mix, one seed), masked NMR of
the output and ADF (% of 46 ms frames whose worst band is audible):

| BER | `standard` [S; 4] (9, 6)+2 | HQ, band 0 only | **HQ, bands 0-1 (`high_quality`)** | `sb540rs_m168`, bands 0-1, (9, 6)+4 [computed code] |
|---|---|---|---|---|
| 0 | -13.8 | -24.3 | **-24.3** | -20.0 |
| 1e-3 | -9.0; ADF 0.2 / 7.1 / 9.0 / 20.5 / 10.5 | -11.5; ADF 0.8 / 4.4 / 8.8 / 5.7 / 5.9 | **-23.7; ADF 0.0 / 0.0 / 3.7 / 1.7 / 0.2** | -19.6; ADF 0.0 / 0.0 / 3.9 / 6.4 / 2.4 |
| 3e-3 | -6.9; ADF 2.1 / 19.8 / 20.6 / 23.5 / 12.2; 32 blocks failed | -7.3; ADF 4.9 / 18.8 / 26.5 / 12.4 / 7.9; 6 failed | **-13.2; ADF 0.2 / 0.7 / 4.0 / 4.0 / 1.2; 154 failed** | -11.2; ADF 0.5 / 1.4 / 4.5 / 8.9 / 4.3; 277 failed |
| 1e-2 | +5.4; ADF 50-98 | +4.5; ADF 59-90 | +6.8; ADF 82-100; 107 672 failed | +7.2 |

(Mean masked NMRtot over the five tracks; failed = uncorrectable blocks summed over the tracks.)
Bare 7-8-bit 6-12 kHz codes are what a hit swells: with band 0 only, a 1e-3 channel already sounds
like `standard` at 1e-3.  The price of the longer codeword (441 data bits against 273) is more
failed blocks at 3e-3 and, at 1e-2, a collapse a little worse than `standard`'s (all are broken
there).  Chosen: bands 0-1.

Through the runtime (`sim_quad::high_quality_under_bit_errors`, `--ignored`: the rack's `TxPump`
with the in-band beacon on the stream PHY, one pack per mix, 10.5 s, one seed; failed =
uncorrectable + bad tag a second, first / last mix) [measured, sim]:

| row | code | 1e-3 | 3e-3 | 1e-2 |
|---|---|---:|---:|---:|
| `high_quality` `[S, S, S]` | (9, 7)+7 | 0.0 / 0.0 | 0.3 / 0.4 | 384 / 432 |
| `standard` `[S; 4]` (~2 Mb/s) | (9, 6)+2 | 0.0 / 0.0 | 0.1 / 0.0 | 117 / 129 |
| `standard` `[S, S]` (1 Mb/s) | (8, 3)+4 | 0.0 / 0.0 | 4.1 / 4.1 | 255 / 238 |

## 3. The mono member `sb264hqm`

[10,7,5,0] mono (22 bits a group, 264 kb/s), floor -18 (the stereo presets'; `sb192m_m168` has
-14), loading 0.375, and a 5-bit resync field (the mono presets before had none; kept for the
same recovery mechanism as the stereo one: its effect on mono was not separated, a random-loss run
without PLC showed no difference).  Mono sweep at 22 bits (21 allocations, band 0 at 8-10 bits)
[measured, codec only, mono-summed references]:

| codec | kb/s | masked NMRtot FF / WC / CoE / notes / syn (mean) | ADF % | segSNR |
|---|---:|---|---|---|
| `sb192m_m168` (`standard`'s mono) | 192 | -19.7 / -14.3 / -11.7 / -6.9 / -10.7 (-12.64) | 0.0 / 8.7 / 6.8 / 30.9 / 12.6 | 37.5 / 43.1 / 39.8 / 44.5 / 38.9 |
| [8,8,6,0] (best <= 8 bits) | 264 | (-18.13) | | |
| **`sb264hqm`** [10,7,5,0] | 264 | **-29.3 / -30.1 / -14.2 / -19.7 / -26.7 (-24.00)** | 0.0 / 0.0 / 4.0 / 2.1 / 0.3 | 40.6 / 42.0 / 42.5 / 43.3 / 42.0 |
| [10,8,4,0] | 264 | (-24.28) | | |
| [10,8,5,0], no resync field | 276 | (-24.61) | | |

[10,8,4,0] is 0.3 dB better, but its 0-12 kHz bits (18 a group) make `[M; 6]`'s codeword 478 + 57
bits, over m 9's 511: a table-less m 10 code.  `sb264hqm`'s is 454 + 57 (BCH(9, 6) + 3).

**Where it fits** [measured: host test `high_quality_rows_and_codes`]: a mono slot is 4 x 22 + 5 =
93 bits (a stereo one 181), so every row of at most 6 slot units fits the ~2 Mb/s block and a 7th
unit does not (`[M; 7]` is 16 + 651 > 631).  At 1 Mb/s: `[M]` (117 bits, BCH(7, 1) + 1), `[M, M]`
(266, BCH(8, 7) + 8) and `[S]` (213, BCH(8, 2)); `[S, M]` and `[M, M, M]` do not fit.  The codes
of every row (plan bits, code, data bits):

| ids | rows | plan | code |
|---|---|---|---|
| 0x0B02 | S | 213 (1 Mb/s) | (8, 2) |
| 0x0B03 | M | 117 (1 Mb/s) | (7, 1)+1 |
| 0x0B04 | MM | 266 (1 Mb/s) | (8, 7)+8 |
| 0x0B00, 0x0B01, 0x0B05-0x0B12 | SS, MMMM, SM .. MMMMM | 361-552 | (9, 7)+8 |
| 0x0B13 | **SSS** | 631 | (9, 7)+7, data 441 |
| 0x0B14-0x0B19 | SSMM .. MMSS | 631 | (9, 7)+0..4 |
| 0x0B1A-0x0B1F | SMMMM .. MMMMMM | 631 | (9, 6)+3..8 |

Mono through the link (`codec-lab link --pack`, last mix, as §2) [measured, sim]: at 1e-3 `[M; 6]`
-23.6 dB (ADF 0.0-3.7 %) against `standard`'s `[M; 8]` -5.0 (ADF 8.5-36.9 %); at 3e-3 -8.5 (ADF
0.5-11.1 %, 763 blocks failed) against +1.3 (ADF 30-61 %, 44 failed); at 1e-2 both broken.  `[M,
M]` at 1 Mb/s, whose BCH(8, 7) has the block's spare bits: -22.3 at 3e-3 (4 failed), -6.2 at 1e-2.

## 4. 804 vs 768 (max quality, one stereo mix a 1 Mb/s carrier)

| | `sb804rs_m168` | `sb768rs_m168` |
|---|---|---|
| bits a group / codec bits a block | 67 / 268 | 64 / 256 |
| protection | (7, 2) over band 0 (20 bits a group) | (8, 3) over bands 0-1 (37) |
| bits for the mix (of 287 the 1 Mb/s block leaves after descriptor, tag, control bit) | 268 + 5 + 14 = **287, 0 spare** | 256 + 5 + 24 = 285, 2 spare |
| one codeword per block | yes (one mix: its code is the block's) but no room for detection bits | yes; the 2 spare bits could be detection bits |
| through the transport today | **no**: 67-bit groups; `osrf_audio`'s `split_group` packs a group in a u64 (deliberately, for Cortex-M speed); measured garbage, SNR -11.7 dB with no errors | yes: 975 kb/s, bit-exact path [measured] |
| two per ~2 Mb/s block | 16 + 2 x 273 + (8, 7)+8 = 626 bits [computed; the transport limit above applies] | 16 + 2 x 261 + (9, 7)+8 = 609 [measured: 0 failed at 1e-3, 18 at 3e-3 over five tracks] |
| masked NMR (mean, clean) | -25.12 | -25.08 |
| Jacob's blind ratings (`hq_blind`) | "best" | "better" |
| BER model (`hq_presets.md`, codec-lab `report --ber`), segSNR FF / WC / CoE, concealed groups | 1e-3: 38.7 / 43.2 / 40.5, 240; 3e-3: 25.8 / 27.4 / 26.5, 5768 | 1e-3: 42.2 / 44.6 / 43.9, 56; 3e-3: 33.2 / 34.2 / 34.3, 2936 |
| through the link, 1 Mb/s `[S]` (this branch, (8, 3)) | not runnable (above) | masked NMR -19.1 at 1e-3 (ADF 0.1-3.6 %), -4.4 at 3e-3 |
| encoder / decoder, M7 model cycles a block [emulated] | 25,481 / 21,761 | 25,313 / 21,765 |

**Recommendation: 768.**  The two are the same codec to 0.04 dB of masked NMR and 0.1 dB of segSNR;
Jacob's earlier blind ratings ("best" / "better") are a difference the metrics do not show.  804's downsides: no bit left in the block (no detection parity, no room
for any future field), 67-bit groups that need the transport's group packing widened (u128 or a
two-word split on every mode's hot path), and band 0 alone under the code, which at 1e-3 conceals
4x the groups and at 3e-3 is worse than `standard`.  Neither is a link profile yet: a 1 Mb/s
single-stereo family on `sb768rs_m168` would be `high_quality`'s `Fec::LowBands2` with a (8, 3)
budget (`--cw plus8` in codec-lab) and needs its own family id.

## 5. CPU

Model cycles a block, mean over 1200 blocks of Final Frontier [emulated; `codec_m7count` from
`direct-fast` built against this branch's codec with the `hq` feature, a scratch copy]:

| codec | build | M7 encode / decode | M33 encode / decode |
|---|---|---:|---:|
| `sb372hf_a` (`standard`) | shipping `fx` | 19,580 / 17,857 | 19,559 / 17,771 |
| `sb372hf_a` | 10-bit `hq::fx` | 20,183 / 18,567 (+3.1 % / +4.0 %) | |
| **`sb528hq`** | `hq::fx` | **20,908 / 18,564** (+6.8 % / +4.0 %) | 20,835 / 18,454 |
| `sb192m_m168` | shipping | 11,102 / 9,928 | 11,088 / 9,882 |
| **`sb264hqm`** | `hq::fx` | **10,133 / 8,815** (no 18-24 kHz band to code) | 10,096 / 8,761 |
| `sb540rs_m168` | `hq::fx` | 24,250 / 21,766 | |
| `sb768rs_m168` / `sb804rs_m168` | `hq::fx` | 25,313 / 21,765 ; 25,481 / 21,761 | 25,216 / 21,639 ; 25,384 / 21,635 |

The block's FEC (`tools/link_m7count`, 300 blocks, M7 model; mean (worst)) [emulated]:

| mode, row | rack `pack_block` | pack check clean | 3e-3 | 1e-2 | diversity pair 3e-3 | 1e-2 |
|---|---:|---:|---:|---:|---:|---:|
| `high_quality` `[S, S, S]`, (9, 7) | 28,680 | 13,798 | 25,084 (55,573) | 55,104 (101,371) | 72,805 (136,213) | 132,683 (210,881) |
| `high_quality` `[M; 6]`, (9, 6) | 32,771 | 14,714 | 26,321 (57,563) | 55,606 (86,102) | 76,600 (133,462) | 129,015 (181,125) |
| `standard` `[S; 4]`, (9, 6) | 26,463 | 10,477 | 15,261 (46,772) | 28,034 (59,289) | 48,132 (77,103) | 73,464 (113,670) |
| `standard` `[S, S]`, (8, 3) | 15,569 | 7,269 | 8,218 (11,325) | 9,246 (12,272) | 24,584 (34,409) | 26,685 (35,116) |
| `range` `[S, S]`, (9, 7) | 15,478 | 7,852 | 11,924 (34,401) | 22,616 (62,400) | 34,880 (61,895) | 59,310 (103,847) |

(The M33 model, run for `[S, S, S]` and the three references: within 1 % of these.)  `[M; 6]`'s (9, 6) has tables only in the
`one-codeword` lab build (`one::lab_tables`); the shipping build would run it table-less, not
counted here.

**Jacob's band rack: 3 `high_quality` on one radio, 2 `standard` on the other** [estimate, the
method of `carrier_fit.md`: measured RT1176 rack at 798 MHz = 5.8 % fixed + 15.0 % a `standard`
stereo mix, of which 9.1 % is the encoder's worst block and 6.0 % the rest]: an HQ mix = encoder
9.1 x 20,908 / 19,580 = 9.7 % + rest 6.0 % + 0.7 % for its larger share of the block's FEC (28,680
/ 3 against 15,569 / 2 model cycles) = ~16.4 %.  3 x 16.4 + 2 x 15.0 + 5.8 = **~85 % of the M7 at
798 MHz** (`standard` x 5 is 86 % measured, x 6 96 %).  At 600 MHz the same cycles are ~113 %: not
on a single RT1062 core.  The rack also carries the 10-bit codec build next to the shipping one
(tables 512 levels a sign: a codec's state 55.8 KB against 18.9 KB on the host; target sizes not
measured).

**Pack**: one HQ mix decodes in ~18.6k model cycles, +4 % on `standard`; the block's check is the
cost: worst diversity pair 136k at 3e-3 and 211k at 1e-2, against a block of 200k cycles at
600 MHz (Teensy 4.x) and 50k at 150 MHz (RP2350).  An RP2350 pack cannot run this carrier; a
Teensy pack is tight at 3e-3 and over a block at 1e-2 in the worst case [estimate from emulated
counts, not run].

## 6. What was changed

- `osrf_codec::sbadpcm::presets`: `SB528HQ`, `SB264HQM`, first in `HQ` (bands over 8 bits:
  `hq::fx`).  `hq::fx::tests::hq_presets_pair_is_bit_exact` covers them (mono: no domain switch
  asked).  No change to the shipping `fx` code.
- `osrf_link_mode`: `Fec::LowBands2` (protected = bands 0-1 a channel; per-mix budget (8, 2)
  stereo, (8, 1) mono), `Codec::low_bands2_ranges` / `_bits_per_group` / `max_band_bits`,
  `HIGH_QUALITY` (id 6, family 11) in `REGISTRY`, `WIDE_MODES`; profiles generated after PCM on
  every row it fits (so no earlier profile moves).  Not in `ALL`: no menu, control API or encoder
  core offers it (as `pcm`).
- `osrf_audio`: plans of a codec with a band over 8 bits are refused without the new `hq` feature
  (every board), so a pack mutes on 0x0Bxx (MP6) instead of building a codec that cannot code
  it; `BlockPlan` places `LowBands2`'s ranges.
- Tests, `codec-lab link --mono/--fec/--cw`, the `R` (resync bits) override, the 10-bit codec in
  the link's pack path; `tools/link_m7count` counts `high_quality` (layouts 4, 5).
- Teensy 4.1 rack and pack release images (`teensy41_rack_si4463_i2s`, `teensy41_pack_si4463_div`)
  build [built]; sizes not compared.

## 7. Tests [measured, `--release --target aarch64-apple-darwin`]

| crate | result |
|---|---|
| `osrf-codec` | 61 passed, 2 ignored |
| `osrf-link-mode` | 20 passed (also with `--features lab`); new `high_quality_rows_and_codes` |
| `osrf-audio` | lib 101 passed, 4 ignored (`every_row_plans_every_bit_once`, `every_row_round_trips_on_every_mix`, `every_row_corrects_t_errors_in_its_one_codeword` now include the 32 `high_quality` profiles); `air_golden` 4 (also with `air-2m,hq`: 32 HQ digests; `hq` alone: 3; without `hq`: every HQ plan refused), `sim_link` 4, `air_2m_off` 1 |
| `osrf-audio-runtime` | 53 passed, 11 ignored; new `high_quality_rows_play_bit_exact_through_the_runtime` (`[S, S, S]`, `[M; 6]`, `[S, S, M, M]`, every mix 3500 of 3500 blocks bit-exact) and `high_quality_under_bit_errors` (ignored; passed when run) |
| `osrf-control` 33, `osrf-ui` 80, `osrf-fec` 18 (3 ignored), `osrf-stream` 16 (1 ignored) | passed |

`air_golden::pcm_only_with_the_feature` asserted 64-byte blocks whenever `pcm` was off, so it
failed under `--features air-2m` (which the HQ goldens need); it now expects 80 with either
feature (the base was not run with that feature).

## 8. Design constraints, as applied

- `high_quality` is one more profile family the operator picks per carrier as a whole;
  nothing chooses or suggests it (it is not offered anywhere yet).  Different profiles on the two
  radios of Jacob's rack: allowed when the operator selects each.
- One codeword per block on every row; the rows are fixed table rows.  As for `standard`, the
  parity budget behind a mixed row still counts its widths (16 a stereo mix, 8 a mono): the
  open point of `layouts_any.md` §8 (2) applies unchanged.
- Fixed-width codes and fixed allocations.  The step tables (loading 0.375) are
  fixed for the family, which is new for them.  No noise shaping in these presets.

## 9. Open

1. Jacob's ears: the listening set (§10).  Does `sb528hq` beat `standard` clearly; does dropping
   18-24 kHz matter at this rate; is the mono member worth a profile?
2. The 10-bit codec on a board: code and table size, real cycles; the rack menu, control API and
   encoder cores for a mode off `ALL`; an FG23 2 Mb/s PHY (the block is PROVISIONAL).
3. Pack cost of the (9, 7)/(9, 6) codeword over ~450 bits at high BER (§5): bound it (a lower
   `FILL_T_MAX` for this family, a shorter protected range) before a pack runs it.
4. A 1 Mb/s single-stereo max-quality family on `sb768rs_m168` (§4), if wanted.
5. CoE's 6-12 kHz floor (§2): the tree, not the bits.

## 10. Listening set

`~/Documents/codec_listen/hq_modes/` (README.txt; keys in `~/Documents/codec_listen/hq_modes_key/`):
five excerpts (frontier, wintercircle, creation, notes, synth).  Stereo `<excerpt>_A..F.wav` +
`_REF.wav`: hidden reference, `standard`, `sb540rs_m168`, `sb804rs_m168`, `sb528hq`, and the
18-24 kHz variant.  Mono `<excerpt>_mono_A..C.wav` + `_mono_REF.wav`: hidden reference,
`sb192m_m168`, `sb264hqm`.  Fixed point, clean, codec only.  Not rated.

## 11. Reproducing

```sh
cargo test --release --target aarch64-apple-darwin -p osrf-link-mode high_quality -- --nocapture
cargo test --release --target aarch64-apple-darwin -p osrf-audio --features air-2m,hq --test air_golden
cargo test --release --target aarch64-apple-darwin -p osrf-audio-runtime high_quality -- --include-ignored --nocapture
cargo codec-lab link in.wav --pack --mode high_quality --layout stereo,stereo,stereo --mix 2 --ber 3e-3 --out out.wav
cargo codec-lab link in.wav --pack --mode high_quality --layout stereo,stereo,stereo --mix 2 --fec low --ber 3e-3
cargo codec-lab link in.wav --pack --mode standard --layout stereo --stereo sb768rs_m168 --fec low2 --cw plus8
cargo codec-lab run in.wav --codec 'sb540rs_m168~A10.8.5.0~B10.6.5.0_fx' --out o.wav   # = sb528hq_fx
python3 masked_nmr.py in.wav name=o.wav        # tools/codec_lab/masked_nmr.py on codec-quality
sh tools/link_m7count/build.sh m7 && python3 tools/link_m7count/linkcount.py <elf> --modes high_quality --layouts 4,5
```

## Max quality mono extension (2026-10-22)

Jacob requires a mono version of Max quality as well as the existing High quality
mono. The October 17 stereo selection is unchanged: `sb768rs_m168`, 768 kb/s.
The new `sb384maxm` candidate is 384 kb/s, mono `[10,8,8,6]` (32 bits/group),
with the same mixed 16/8-tap tree, floor −18, loading 0.375 and five-bit step
resync as the selected HQ family. This is a fixed allocation, not automatic
signal-dependent coding. Its audio quality has not been listened to or measured
on the bench yet; earlier HQ listening scores do not apply to it.

`max_quality` has stable local id **7**, profile family **12**; `high_quality`
remains id 6/family 11 and all existing profile IDs retain their meaning. All
mixes share one codeword per block, protecting both lowest bands plus metadata.
The Max stereo baseline is BCH(8,3); mono baseline BCH(8,1), with the existing
Fill rule for multi-mix rows. No radio format, frequency or automatic mode
selection changes.

Computed and host-tested budgets (payload plan excludes the outer block header):

| Carrier | Permitted capacity | Registered rows |
|---|---|---:|
| 1 Mb/s | One stereo or two mono | 3 |
| Provisional 2 Mb/s | Two stereo or four mono, including mixed orderings | 11 |

On 1 Mb/s, one stereo uses **301 of 303** available plan bits: 256 codec + 5
resync + 16 descriptor/tag + 24 BCH. Two mono use **303 of 303**: 256 codec + 10
resync + 16 descriptor/tag + 16 BCH + 5 detection. The in-band control bit remains
outside that plan. Slot units describe admission; actual complete rows are
checked against the radio budget.

Host tests cover every Max row/mix through the ten-bit codec, authenticated
beacon, transport and runtime playback against a direct decode, plus capacity,
unique IDs, shared-codeword coverage/correction and unsupported-build rejection.
This does not establish RF performance, listening quality or real-time board load.

**Integration source complete, bench qualification pending (2026-10-22):** the
opt-in `hq` app/profile feature now uses the ten-bit plain/shaped engines and
snapshot types. The experimental rack configuration offers seven modes; normal
configurations remain unchanged. Rack codec state and both pack codec slots are
placed in cached OCRAM, and the pack task uses caller-owned fallback storage.
Rack/pack and both Pico panel targets compile; the native map audit verifies
cached storage/control code and hot codec/audio paths in ITCM. The rack has
4,724 bytes of ITCM remaining in the checked candidate. This demonstrates fit,
not real-time safety or audio quality.

The new [native HQ previews](../ui/previews/hq/index.html) use actual 1 Mb/s
admission rows and complete request/readback flow. Approval, coordinated bench
installation, timing/cache/stack checks, resync/format-transition acceptance and
listening remain pending. The installed rack/pack still use the eight-bit engine.
The provisional 2 Mb/s capacities are simulations, not current bench radio
support. See [native integration](../ui/NATIVE_MIX_LAYOUT.md#ten-bit-hq-integration-candidate-2026-10-22).
