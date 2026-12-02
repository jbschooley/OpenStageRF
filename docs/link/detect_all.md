# Every bit corrected or detected (`standard`'s tick, 2026-10-24)

Branch `standard-detect-all` (from `visioncb-bck-pfd3` c5e9a3fd), host only.  Jacob: "Ideally
even if we can't fix every error, we can detect and conceal/mute anytime something is wrong."
He runs `standard` and hears a tick roughly every 15 minutes.  Then (through the coordinator):
"Do 1" (one codeword over every bit, no codec bit spent); "I don't want to hear ticks there
either" for `high_quality` and `max_quality`; for `max_quality` the zero-cost form (t 2 on its
1 Mb/s `[S]` row, codec unchanged); and a table-driven m 10 decoder so the ~2 Mb/s rows fit the
pack's per-block budget.

Tags: **[verified: host sim]** = a `codec-lab link` run on this branch shows it; **[verified: host
test]** = a host test passes; **[emulated]** = `tools/link_m7count` (an in-order M7 / M33 cost
model in unicorn, single-cycle memory, not a board); **[computed]** = arithmetic from the format;
**[unverified]** = not run.  **Nothing here ran on a radio or a board.**

## 0. Answer

- **Why `standard` can tick.** Family 7 put one BCH(m 8, t 3) + 4 detection bits over the 138
  low-band data bits of a two-stereo block; the other **136 codec bits (6-18 kHz) were bare**.
  A bit error there is decoded as a wrong ADPCM code (and moves the band's step until the next
  resync).  At BER 1e-4 that is ~1,250 played blocks a minute with a wrong bit, ~39 a minute
  whose output is off by more than -30 dBFS (worst -17 dBFS) **[verified: host sim]**.  A tick
  every ~15 minutes is a far lower error rate than any row here (or another cause, §7): the sim
  shows the mechanism, not that it is Jacob's tick.
- **Built, on this branch: every bit under the one codeword (`OneCodeword::FillAll`), no codec bit
  spent**, for `standard`, `clear`, `high_quality` and `max_quality` (families 14-17; 7, 8, 11, 12
  retired).  `standard` / `clear` two stereo: one BCH(m 9, t 3) + 2 detection bits over all 274
  data bits (the 29 bits the 38-byte slot leaves; family 7 used 28).  The keyed tag covers what
  the codeword covers, so now every bit.  Same codecs, same codec bits: the clean output is
  bit-identical to family 7's on every track and seed **[verified: host sim, 288 runs compared
  sample by sample]**.  Every layout row fits exactly the radio profiles it fitted before,
  `max_quality` `[S, S]` and `high_quality` `[S, S, S]` on the ~2 Mb/s carrier included
  **[verified: host test]**.
- **What it buys:** no played block with a wrong bit at 1e-5 and 1e-4, and at most a few a minute
  (the 1-in-256 miscorrections the tag lets through) up to 3e-3 and on bursts, against ~120 /
  1,250 / 11,800 / 33,000 a minute today at 1e-5 / 1e-4 / 1e-3 / 3e-3.  Every mono row of the
  four modes plays none at 1e-4 and 1e-3, and the review's injection (1 to t + 2 flips in the
  formerly bare bits, 13,640 blocks over 43 rows) plays none either (§5).  At 1e-4 and below
  nothing is concealed either: every error is corrected **[verified: host sim, host test]**.
- **Mono rows (Jacob's 2x rule: `[M; 2k]` fits wherever `[S; k]` does, every radio profile and
  `narrow`):** the rows whose per-mix plan fits the `narrow` carrier's 192-bit block (one stereo
  mix, one or two mono) fill that block, so `[M]` is BCH(m 8, t 7) + 8 in `standard`, `clear` and
  `high_quality` (was t 1), (8, 5) + 3 in `max_quality` (was (7, 1) + 1), and `[M, M]` (8, 6) in
  `standard` / `clear` (was (7, 2)), and still fits `narrow` (test
  `two_mono_mixes_fit_wherever_one_stereo_does`; the first `FillAll` broke this for `[M, M]`).
  Rows whose block is full cannot reach the retired family's t or detection without a codec bit:
  `max_quality` `[M, M]` (t 2 + 3 detection, 21.6 concealed/s at 1e-3), `high_quality`'s full
  2 Mb/s rows (`[M; 6]` t 5, `[S, S, M, M]` t 6), and `standard` / `clear` `[S, M, M]`, `[M, M,
  S]` (t 3, fewer detection bits).  They play no wrong block; the options and their costs are in
  §5, for Jacob.
- **What it costs `standard` / `clear`:** the same t = 3 now spreads over 303 bits instead of 166,
  so above ~1e-3 more blocks fail and are concealed: 1.6 a second against 0.29 at 1e-3, 80 against
  10 at 3e-3, and 19 against 11 on 8-bit bursts at 1e-4.  Today's blocks at those rates are not
  clean either (~440 / ~850 a minute over -30 dBFS at 1e-3 / 3e-3); which sounds better there needs
  a listen, not done.  CPU (Teensy M7 model): the worst check ~1.6-1.8x family 7's, the worst
  paired check at 1e-2 46.6k against 35.1k model cycles (78 against 59 us at 600 MHz)
  **[emulated]**.
- **`high_quality`: a clear win.** `[S]` (1 Mb/s): BCH(m 9, t 7) + 8 over 197 bits in the slot's
  spare bits (was (8, 2) over 157, 40 bare): 0 concealed and 0 wrong at 1e-3 (was 4.2/s and
  7,000 a minute), 0.07/s at 3e-3 (was 93/s).  `[S, S, S]` (2 Mb/s): (10, 7) over 561 (was (9, 7)
  + 7 over 441, 120 bare): equal to 1e-3, 4.5 against 1.2 concealed/s at 3e-3, 0 wrong.
- **`max_quality`** (Jacob's choice: zero cost): `[S]` (1 Mb/s) has 26 parity bits for 277 data
  bits: BCH(m 9, t 2) + 8 instead of (8, 3) over 169: 21.6 concealed/s at 1e-3 (was 0.31, with
  18,500 wrong a minute), none at 1e-4.  `[S, S]` (2 Mb/s): (10, 7) + 8, 0 at 1e-3.
- **The m 10 decoder, built:** (10, 7) tables (as `bch-fast` gave m 8 / 9) and a branch-free,
  per-degree-unrolled Chien search for GF(2^9) and GF(2^10).  Bit-exact against the reference
  decoder (every one- and two-error word, 20,000-30,000 random words a code with up to t and
  beyond-t errors and garbage) **[verified: host test]**.  Teensy (M7 model) worst paired check
  at 1e-2: `high_quality` `[S, S, S]` 147k model cycles (~245 us of a 333 us block; 211k on
  family 11, 307k with neither tables nor the new search); `max_quality` `[S, S]` 141k (~235 us,
  140k on family 12) **[emulated]**.  The Teensy (RT1062) is the only pack target; the Pico 2
  pack is deprecated (Jacob, 2026-10-24) and its figures in §6 are informational only.  **The
  decoder speed-up of 2026-10-25 (`detect-all-fast`, §6.1)** halves those: the worst paired
  check at 1e-2 147k -> 65k (`high_quality` `[S, S, S]`, ~109 us) and 141k -> 69k (`max_quality`
  `[S, S]`, ~114 us); `standard` `[S, S]` 46.6k -> 29.5k; the clean checks 16-51 % less; every
  decision and corrected word the same, and the paired check scores each copy on its own, never
  forming the copies' difference **[verified: host test]**.
- **Structure:** the shipped form (every bit in one codeword, nothing bare) is the structure
  `range` and `direct` already ship (§4).  Detection parity over the bare bits (a) and a block
  CRC or tag over all bits beside a low-band codeword (c) were **not built**; on paper they
  are also worse (§3).
- **Shipping needs:** rack and every pack updated together; the C port's and the FPGA's BCH (not
  on this branch); a bench soak with the per-block cycle counters on the Teensy pack.

## 1. What was built

Commits on `standard-detect-all` (local, not pushed):

| commit | what |
|---|---|
| 268a2dd5 | `osrf_fec`: the m 10, t 7 code against the reference decoder, with and without tables |
| 7745e458 | Receiver: a block whose tag passes with **another generation's** descriptor is concealed and checked under its own plan, never decoded with our codec; group split/join safe for a 64-bit protected run |
| fd4bdee9 | `osrf_fec`: the GF(2^9) / GF(2^10) Chien search without the zero-term branch and bounds checks, unrolled by degree outside ram-code builds |
| 9079c55c | `OneCodeword::FillAll` for `standard`, `clear`, `high_quality`, `max_quality`; families 14-17; tables; tests; lab `OneCodeword::Budget` and `lab::STANDARD_ALL[_S, _T2]` |
| f94f9236 | `codec-lab link` counters and options; `link_m7count` modes |
| (this doc) | `docs/link/detect_all.md`, `mode_profile_id.md` MP14 |

- **`FillAll`:** the codeword covers the descriptor, the tag, every mix's resync / side-info field
  and all its codec bits, and takes every bit the block leaves as parity (up to t 7 and 8
  detection bits, as `Fill`).  The block is the one the mode's per-mix plan fits.  A one-mix row
  whose per-mix plan fits the `narrow` carrier's block (`NARROW_PLAN_BITS`, 192: one stereo mix,
  two mono or one mono) fills that block instead of the 1 Mb/s slot, so it still runs on
  `narrow` and, by Jacob's rule, two mono mixes fit wherever one stereo does.  (The SX1262
  carries no audio, only MIDI, so its packet PHY's blocks per packet are not a constraint on any
  code choice; the constraints are the Si4463 / FG23 audio carriers and `narrow`.)  Longer
  one-mix rows (`high_quality` and `max_quality` `[S]`) fill the 1 Mb/s slot.
- **The receiver fix** is needed by `FillAll`: `standard` and `clear` now share a block layout, so
  after a switch the other generation's blocks verified under the old plan's tag (the tag covers
  the descriptor as received) and were decoded with the old codec (taken for a 1-in-256 tag
  collision).  `sim_switch::codec_switch_waits_for_verified_mix_mapping` (`standard -> clear`)
  failed on it until the fix.
- **Lab:** `OneCodeword::Budget(n, t_max)`; `lab::STANDARD_ALL` (0x8D, budget 28: (9, 3) + 1),
  `STANDARD_ALL_S` (0x8E, 29: (9, 3) + 2, which is what `standard` ships now), `STANDARD_ALL_T2`
  (0x8F, (9, 2) + 11), in `lab::DETECT_ALL` and the `lab` feature's registry.  `codec-lab link`:
  `--cw budgetN[_tK]` / `fillall`, the `played … with a wrong bit` count, `--clicks` (§2).
- Two tests that need unprotected bits (`pairing_ties_go_to_the_preferred_radio`,
  `sim_pack::pack_runtime_ties_go_to_the_preferred_radio`) run on `lab::STANDARD_1CW_S`, family
  7's bits; the pairing code is unchanged.  `air_golden` rows for the new families were taken on
  this branch (a regression baseline, not an independent check).

The codes per row (`LinkMode::one_code`) **[computed; asserted in `osrf-link-mode` tests]**:

| mode, layout | before (family) | now (family) | data bits before / now | bits a block before / now |
|---|---|---|---:|---:|
| `standard` `[S, S]` | (8, 3) + 4 (7) | (9, 3) + 2 (14) | 138 / 274 | 326 / 327 |
| `standard` `[M; 4]` | (8, 3) + 4 | (9, 3) + 4 | 128 / 272 | 324 / 327 |
| `standard` `[S]` | (7, 2) | (8, 5) + 7 | 81 / 145 | 183 / 216 |
| `standard` `[M]` | (7, 1) | (8, 7) + 8 | 44 / 80 | 111 / 168 |
| `standard` `[M, M]` | (7, 2) | (8, 6) | 72 / 144 | 182 / 216 |
| `standard` `[S; 4]` (2 Mb/s) | (9, 6) + 2 | (10, 7) + 8 | 280 / 536 | 616 / 638 |
| `clear` `[S, S]` | (8, 3) + 4 (8) | (9, 3) + 2 (15) | 146 / 274 | 326 / 327 |
| `high_quality` `[S]` | (8, 2) (11) | (9, 7) + 8 (16) | 157 / 197 | 237 / 292 |
| `high_quality` `[M]` | (7, 1) + 1 | (8, 7) + 8 | 89 / 109 | 141 / 197 |
| `high_quality` `[M, M]` | (8, 7) + 8 | (9, 7) + 8 | 162 / 202 | 290 / 297 |
| `high_quality` `[M; 6]` (2 Mb/s) | (9, 6) + 3 | (10, 5) + 7 | 454 / 574 | 655 / 655 |
| `high_quality` `[S, S, S]` (2 Mb/s) | (9, 7) + 7 | (10, 7) + 0 | 441 / 561 | 655 / 655 |
| `max_quality` `[S]` | (8, 3) (12) | (9, 2) + 8 (17) | 169 / 277 | 325 / 327 |
| `max_quality` `[M]` | (7, 1) + 1 | (8, 5) + 3 | 93 / 149 | 181 / 216 |
| `max_quality` `[M, M]` | (8, 2) + 5 | (9, 2) + 3 | 170 / 282 | 327 / 327 |
| `max_quality` `[S, S]` (2 Mb/s) | (9, 7) + 8 | (10, 7) + 8 | 322 / 538 | 633 / 640 |

Bits a block include the 24-bit header.  The 1 Mb/s slot (327 bits with the control bit) and the
2 Mb/s one (655) are sent whole whatever the plan's length, so the longer plans cost no air time;
the nominal rate the UI shows moves (`standard` two stereo 978 -> 981 kb/s).  Every row's fit is
the same as before for every radio profile, `high_quality` and `max_quality` included (test
`budget_matches_the_plan` and the two modes' row tests).

## 2. How it was measured

`codec-lab link <track>_ref.wav --mode M --layout L --pack --seed S --clicks` with `--ber B`
(independent errors) or `--ber B --ge L` (Gilbert-Elliott bursts of mean L bits, half flipped):
the pack path (fixed-point codecs, decode job, the shipping mute PLC), the sim PHY, **one
branch**, 67.5 s a run.  Four reference tracks (frontier, winter circle, creation, bowspirit) x
seeds 1, 2 (8 runs a cell); four mono: frontier and winter circle x 2.  The two-stereo and HQ /
Max matrices ran before the family switch, as the lab variants and `--cw fillall` against the
then-shipping modes; the one-mix rows were rerun with the final code (§5).

- **failed/s**: uncorrectable + bad tag; **concealed/s**: blocks the output concealed (failed,
  the re-arm after each, lost).
- **wrong/min**: played blocks whose descriptor, resync field or **any** codec bit of the decoded
  mix differs from what was sent (the tick proxy; exact on one branch).
- **clicks/min**: played blocks more than 300 blocks (100 ms) after any concealed one whose peak
  difference from the same mode's clean run is over -30 dBFS; **worst peak**: the largest such
  difference.  It catches wrong-bit bursts; the hold keeps most loss recovery out but not all (the
  -14.7 dBFS cell in every variant on 32-bit bursts, with no wrong bit played, and `max_quality`
  `[S]`'s 13/min at 1e-3 are recovery after a concealment).  A proxy, not a listening test.
- **segSNR** against the input (four-mono runs score a mono mix against the stereo input and read
  ~6 dB everywhere; compare them only with each other).

Clean codec quality (`codec-lab report`, `LAB_BANDS=1`, fixed point; bandNMR dB, lower is better)
**[verified: host sim]**.  The shipped form changes no codec; these are the alternatives that
spend codec bits:

| codec | bowspirit | creation | frontier |
|---|---:|---:|---:|
| `sb372hf_a` (standard) | -9.4 | -14.4 | -12.8 |
| `~A8.5.3.0` (360 kb/s: a bit off A's 6-12 kHz) | -9.4 | -14.2 | -12.7 |
| `~B6.4.3.0` (360) | -9.4 | -13.8 | -12.6 |
| `~B6.5.2.0` (360) | -7.9 | -10.3 | -9.8 |
| `~A8.6.2.0` (360) | -5.6 | -11.3 | -8.6 |
| `sb324as` (range) | -4.5 | -4.7 | -4.4 |
| `sb768rs_m168` (max_quality) | -37.7 | -36.3 | -35.3 |
| `~A10.9.8.5` (756) | -35.5 | -35.5 | -34.7 |
| `~A10.9.8.5~B10.8.8.4` (744) | -34.1 | -34.1 | -33.8 |

## 3. Results: `standard`, two stereo [verified: host sim]

Means of 8 runs (full table in §8).  "today" is family 7; "all bits" is `standard_all_s`, the
bits `standard` ships now:

| channel | today: concealed/s · wrong/min · clicks/min | **all bits** | `sb360_all_t4` (a codec bit a group off, (9, 4)) | `range` |
|---|---|---|---|---|
| BER 1e-5 | 0.00 · 123 · 4.3 | **0.00 · 0 · 0** | 0.00 · 0 · 0 | 0.00 · 0 · 0 |
| BER 1e-4 | 0.00 · 1,248 · 39 | **0.00 · 0 · 0** | 0.00 · 0 · 0 | 0.00 · 0 · 0 |
| BER 1e-3 | 0.29 · 11,804 · 443 | **1.60 · 0 · 0** | 0.11 · 0 · 0 | 0.00 · 0 · 0 |
| BER 3e-3 | 10.1 · 33,094 · 855 | **81.2 · 0 · 0** | 13.3 · 0 · 0 | 0.02 · 0 · 0 |
| BER 1e-2 | 500 · 74,097 | **1,770 · 1.5** | 1,029 · 0.3 | 71 · 0 |
| bursts 8, 1e-4 | 11.3 · 249 · 12 | **19.2 · 0.2 · 0** | 14.9 · 0 · 0 | 7.1 · 0 · 0 |
| bursts 8, 1e-3 | 107 · 2,640 | **187 · 0.3** | 146 · 0 | 71 · 0 |
| bursts 32, 1e-3 | 77 · 384 | **94 · 0.2** | 88 · 0 | 72 · 0 |

Four mono the same way (1e-4: 655 wrong a minute -> 0, nothing concealed; 1e-3: 0.15 -> 1.54
concealed/s, 6,351 -> 0 wrong; 3e-3: 8.1 -> 79/s).  `standard_all` (1 detection bit) and `_s` (2)
are equal within noise; `_t2` (t 2, 11 detection bits) conceals far more (21.6/s at 1e-3).

The variants not built (§4), on paper **[computed, independent errors]**:

- **(c) a block CRC, or the tag, over all bits, the low-band codeword as today:** a bare hit is
  detected, not corrected, so every block with one is concealed: 1 - (1 - p)^136 of blocks, ~41 a
  second at 1e-4 and ~380 at 1e-3, against 0 and 1.6 for the shipped form.  With two radios rule
  1.1(b) checks it only on the copy pairing chose (by the low-band score), so a copy bad only in
  its bare bits is concealed even when the other radio's is clean.
- **(a) detection parity over the bare bits** (as `low_latency`'s, 2 bits a group a mix over the
  group's 17 bare bits): the same concealment as (c), weaker detection (an even number of hits in
  a check passes), and 16 bits a two-stereo block, which `standard`'s full block does not have
  (codec bits would go).

## 4. Structure of the variants

| variant | status | structure |
|---|---|---|
| **Every bit in one codeword (built, families 14-17)** | **Built.** | The structure `range` (family 9) and `direct` (family 10) ship: one BCH codeword per block over every bit, detection bits inside it, the keyed tag over the codeword's data, whole-block concealment on failure.  One codeword and nothing bare.  Every parity bit sent.  The codeword decoded every block.  Parity in its own field, no codec bits taken, every band alike.  One code for every mix.  Pairing (D3-S) decodes and scores each copy's one codeword on its own and plays one whole copy; now no unprotected bits ride along.  Concealment per block from the block's own check (the new generation guard is one more such check), the same mute.  New profile ids, chosen by the operator.  `standard` (4), `range` (8) and `direct` (4) already ship detection bits inside a codeword covering the whole block; the shipped form keeps 2 on two stereo; a lean form (none) has ~9x more passed miscorrections (`one_codeword.md` §7) |
| (a) detection-only parity over the bare bits, concealing the group, band or block | **Not built.** | The bare bits would become checked codewords beside the BCH codeword; concealing only the hit band would handle bands differently.  Worse on paper (§3) |
| (c) a block CRC, or the tag extended over the bare bits, beside the low-band codeword | **Not built.** | A whole-block check beside one protected codeword.  Worse on paper (§3) |

## 5. `high_quality`, `max_quality` and the one-mix rows [verified: host sim]

| row | channel | before: concealed/s · wrong/min | now: concealed/s · wrong/min |
|---|---|---|---|
| `standard` `[S]` (1 Mb/s) | 1e-4 | 0.00 · 1,230 | 0.00 · 0 |
| | 1e-3 | 0.71 · 11,737 | 0.00 · 0 |
| | 3e-3 | 15.9 · 33,004 | 0.17 · 0 |
| | bursts 8, 1e-4 | 8.24 · 258 | 7.48 · 0 |
| HQ `[S]` (1 Mb/s) | 1e-4 | 0.02 · 731 | 0 · 0 |
| | 1e-3 | 4.24 · 6,972 | **0 · 0** |
| | 3e-3 | 93 · 19,610 | **0.07 · 0** |
| | bursts 8, 1e-3 | 147 · 1,354 | 63 · 0 |
| HQ `[S, S, S]` (2 Mb/s) | 1e-4 | 0 · 715 | 0 · 0 |
| | 1e-3 | 0 · 7,024 | 0 · 0 |
| | 3e-3 | 1.16 · 20,239 | 4.47 · 0 |
| | bursts 8, 1e-3 | 112 · 2,025 | 152 · 0 |
| Max `[S]` (1 Mb/s) | 1e-4 | 0 · 1,950 | 0.02 · 0 |
| | 1e-3 | 0.31 · 18,461 | 21.6 · 0.3 |
| | 3e-3 | 17.3 · 49,372 | 369 · 0.2 |
| | bursts 8, 1e-4 | 12.2 · 460 | 24.1 · 0 |
| Max `[S, S]` (2 Mb/s) | 1e-3 | 0 · 18,267 | 0 · 0 |
| | 3e-3 | 0.17 · 49,669 | 3.48 · 0 |

`max_quality` `[S]`: Jacob chose the zero-cost form (built).  For the record, one bit a group off
channel A's 18-24 kHz band (756 kb/s, bandNMR -34.7..-35.5 dB instead of -35.3..-37.7) would give
t 3 and 1.6 concealed/s at 1e-3; two bits off buys only detection bits.  `standard`'s `[S]` fills
the `narrow` block ((8, 5) + 7 over 145 data bits, 192 plan bits).

**Every mono row** of the four modes (2 tracks x 2 seeds a cell, frontier and winter circle;
the decoded mix is the first mono one; "was" = the retired family 7 / 8 / 11 / 12 form:
`standard_1cw_s`, `clear_1cw_s`, `--cw fill`; concealed/s · wrong/min):

| mode, row | kb/s was → now | 1e-4 was → now | 1e-3 was → now | 3e-3 was → now |
|---|---|---|---|---|
| `standard` `[M]` | 333 → 504 | 0.04 · 645 → 0.00 · 0.0 | 7.57 · 6334 → 0.00 · 0.0 | 63.00 · 18062 → 0.00 · 0.0 |
| `standard` `[M, M]` | 546 → 648 | 0.00 · 638 → 0.00 · 0.0 | 0.76 · 6249 → 0.00 · 0.0 | 13.73 · 18337 → 0.00 · 0.0 |
| `standard` `[S, M]` | 762 → 912 | 0.00 · 654 → 0.00 · 0.0 | 0.04 · 6191 → 0.00 · 0.0 | 4.06 · 18260 → 0.04 · 0.0 |
| `standard` `[M, M, S]` | 981 → 981 | 0.00 · 663 → 0.00 · 0.0 | 0.27 · 6271 → 1.60 · 0.0 | 9.29 · 18279 → 81.17 · 0.7 |
| `standard` `[S, M, M]` | 975 → 981 | 0.00 · 680 → 0.00 · 0.0 | 0.15 · 6420 → 1.60 · 0.0 | 9.70 · 18307 → 81.19 · 0.0 |
| `standard` `[M, M, M, M]` | 972 → 981 | 0.00 · 655 → 0.00 · 0.0 | 0.15 · 6351 → 1.60 · 0.0 | 8.07 · 18407 → 81.19 · 0.0 |
| `standard` `[M, M, M, M, M, M, M, M]` | 1824 → 1890 | 0.00 · 666 → 0.00 · 0.0 | 0.00 · 6357 → 0.00 · 0.0 | 0.27 · 18501 → 3.69 · 0.0 |
| `clear` `[M]` | 333 → 504 | 0.04 · 645 → 0.00 · 0.0 | 7.57 · 6334 → 0.00 · 0.0 | 63.00 · 18062 → 0.00 · 0.0 |
| `clear` `[S, M, M]` | 975 → 981 | 0.00 · 680 → 0.00 · 0.0 | 0.20 · 6420 → 1.60 · 0.0 | 10.65 · 18299 → 81.19 · 0.0 |
| `high_quality` `[M]` | 423 → 591 | 0.38 · 342 → 0.00 · 0.0 | 26.86 · 3527 → 0.00 · 0.0 | 203.31 · 9746 → 0.00 · 0.0 |
| `high_quality` `[M, M]` | 870 → 891 | 0.00 · 351 → 0.00 · 0.0 | 0.00 · 3499 → 0.00 · 0.0 | 0.04 · 10279 → 0.04 · 0.0 |
| `high_quality` `[S, M]` | 1155 → 1155 | 0.00 · 353 → 0.00 · 0.0 | 0.00 · 3531 → 0.00 · 0.0 | 0.07 · 10539 → 0.09 · 0.0 |
| `high_quality` `[M, M, M, M]` | 1449 → 1449 | 0.00 · 352 → 0.00 · 0.0 | 0.00 · 3595 → 0.00 · 0.0 | 0.15 · 10496 → 0.51 · 0.0 |
| `high_quality` `[S, S, M, M]` | 1965 → 1965 | 0.00 · 353 → 0.00 · 0.0 | 0.00 · 3517 → 0.04 · 0.0 | 1.33 · 10466 → 19.70 · 0.0 |
| `high_quality` `[M, M, M, M, M, M]` | 1965 → 1965 | 0.00 · 377 → 0.00 · 0.0 | 0.00 · 3536 → 0.32 · 0.0 | 6.04 · 10511 → 74.86 · 0.0 |
| `max_quality` `[M]` | 543 → 648 | 0.22 · 1005 → 0.00 · 0.0 | 28.52 · 9578 → 0.00 · 0.0 | 220.23 · 25793 → 0.17 · 0.0 |
| `max_quality` `[M, M]` | 981 → 981 | 0.00 · 1029 → 0.02 · 0.0 | 6.06 · 9666 → 21.61 · 0.0 | 120.11 · 26721 → 368.83 · 0.3 |
| `max_quality` `[S, M]` | 1515 → 1515 | 0.00 · 1043 → 0.00 · 0.0 | 0.00 · 9804 → 0.00 · 0.0 | 0.09 · 28023 → 0.80 · 0.0 |
| `max_quality` `[M, M, M, M]` | 1929 → 1950 | 0.00 · 995 → 0.00 · 0.0 | 0.00 · 9791 → 0.00 · 0.0 | 0.27 · 27870 → 4.26 · 0.0 |

The injection (`osrf-audio` test `mono_rows_pass_no_wrong_block_on_formerly_bare_hits`, the
review's): on every mono row above of the four modes and `[S]`, 1 to t + 2 bit flips among the bits
the retired families sent bare, checked as the pack checks a copy (`check_block`): 43 rows,
13,640 blocks, 0 passed with a wrong bit (no block with more than t errors passed at all).  The
same injection on families 7 and 12's forms: 4,682 of 4,880 blocks passed wrong **[verified: host
test]**.

**Rows that cannot reach the retired family's t (or detection) without losing their fit.**  Their
block is full (303 of the 1 Mb/s slot's bits, 631 of the 2 Mb/s block's), and every bit now in
the codeword needs a longer field; they play no wrong block, but conceal more at 1e-3..3e-3.  The
option that keeps the fit is a codec bit a group taken from the mono codec (a new profile family,
both ends):

| row | now | retired family | with one mono codec bit a group off | its codec cost (bandNMR, mono tracks creation / winter circle) |
|---|---|---|---|---|
| `max_quality` `[M, M]` (1 Mb/s) | (9, 2) + 3; 21.6 concealed/s at 1e-3, 369 at 3e-3 | (8, 2) + 5; 6.1, 120 | `sb384maxm~A10.8.7.6`: (9, 3) + 2; 0.80, 40.6 | -35.2 / -35.6 dB -> -33.6 / -34.0 (372 kb/s) |
| `high_quality` `[M; 6]` (2 Mb/s) | (10, 5) + 7; 0.32, 74.9 | (9, 6) + 3; 0, 6.0 | `sb264hqm~A10.7.4.0`: (10, 7) + 8; 0, 2.2 | -21.9 / -10.5 dB -> -18.9 / -10.0 (252 kb/s; `~A10.6.5.0` -20.9 / -10.5) |
| `high_quality` `[S, S, M, M]` (2 Mb/s) | (10, 6) + 7; 0.04, 19.7 | (9, 7) + 4; 0, 1.3 | the same codec: (10, 7) + 5; 0, 2.2 | as above |
| `standard` / `clear` `[S, M, M]`, `[M, M, S]` (1 Mb/s) | (9, 3) + 3 / + 1; 1.60, 81 | (8, 3) + 4; 0.15-0.27, 9.3-10.7 | not run (`standard`'s mono codec is 64 bits a mix-block; a bit off would be a new `standard` mono codec) | not measured |

(Lab runs of the options: 2 tracks x 2 seeds, `--mono` with the preset; the other `high_quality`
2 Mb/s full rows, `[S, S, M, M]`'s orderings and `[S, M; 4]`'s, are as `[S, S, M, M]` / `[M; 6]`
by their codes, not run.)  The `standard` / `clear` rows are the two-stereo row's trade (same t 3
over twice the bits) and match it.

### Codec bits or mutes on the full rows (2026-10-25) [verified: host sim]

Jacob asked which is better for these rows: take codec bits for parity, or accept the extra mutes.
Each option was built as a lab variant (`osrf_link_mode::lab::MONO_BITS`, presets
`sb384maxm_b1` / `_b2`, `sb264hqm_b1`, `sb192m_m168_b1`, `sb372hf_a_b1`; not shipping) and run
on the 4 reference tracks x 2 seeds.  The code depends only on how many bits are taken, not which.
The bits taken are the ones that cost least on these metrics among the bands tried.

**What the codec loses** (each option against today's codec, per track frontier / winter circle /
creation / bowspirit; `codec-lab report` SNR and worst-band NMR, fixed point; masked NMR,
`masked_nmr.py`, on the pack path's clean output, mono outputs level-corrected (x2, see §7);
positive = worse):

| option | rows it serves | SNR | worst-band NMR | masked NMR |
|---|---|---|---|---|
| `max_quality` mono -1 (`_b1`, [10,8,8,5]) | `[M, M]` -> (9, 3) + 2 | +0.0 / +0.0 / +0.0 / +0.0 | +0.8 / +4.4 / +1.3 / +2.8 | +0.00 / +0.00 / +0.00 / +0.02 |
| `max_quality` mono -2 (`_b2`, [10,8,7,5]) | `[M, M]` -> (9, 4) + 1 | -0.1 / +0.0 / +0.0 / +0.0 | +3.4 / +5.1 / +2.6 / +5.0 | +0.08 / +0.00 / +0.00 / +0.09 |
| `high_quality` mono -1 (`_b1`, [10,6,5,0]) | `[M; 6]` -> (10, 7) + 8, `[S, S, M, M]` -> (10, 7) + 5 | -0.1 / +0.0 / +0.0 / -0.1 | +0.2 / +0.0 / +1.0 / +0.1 | +1.15 / +1.34 / +0.05 / +1.59 |
| (`high_quality` mono -1 from band 0, [9,7,5,0]) | the same | -0.3 / -0.1 / -0.5 / +0.0 | +0.0 / +0.0 / +0.0 / +0.0 | +0.58 / +4.84 / +0.07 / +0.67 |
| `standard` mono -1 (`sb192m_m168_b1`, [7,4,2,2]) | `[S, M, M]` -> (9, 4) + 2, `[M, M, S]` -> (9, 4) + 0 | -0.4 / -0.1 / -0.2 / -0.2 | +0.1 / +0.1 / +0.5 / +0.0 | +1.45 / +0.52 / +0.23 / +1.37 |
| `standard` stereo -1 (`sb372hf_a_b1`, A [8,5,3,0]) | `[S, M, M]` -> (9, 3) + 7, `[M, M, S]` -> (9, 3) + 5 | -0.1 / +0.0 / +0.0 / -0.1 | +0.1 / +0.1 / +0.2 / +0.0 | +0.37 / +0.17 / +0.09 / +0.76 |
| both (`standard_b1`) | (9, 4) + 6, (9, 4) + 4 | as the two above | | |
| `clear` stereo -1 (B [6,4,3,0]) | `clear`'s rows, the same codes as `standard`'s | -0.4 / -0.2 / -0.6 / +0.0 | +0.0 / +0.0 / +0.0 / +0.0 | +0.80 / +2.75 / +0.24 / +0.85 |
| (`clear` stereo -1, A [8,4,4,0]) | the same | -0.2 / +0.0 / -0.1 / -0.2 | +0.4 / +0.3 / +0.9 / +0.2 | +1.21 / +1.02 / +0.23 / +2.30 |

(Other bands tried, worse on these metrics: `max_quality` [10,8,7,6], [10,7,8,6], [10,8,6,6],
[10,7,7,6]; `high_quality` [10,7,4,0]; `standard` mono [7,5,2,1], [6,5,2,2]; `standard` stereo
B [6,4,3,0].)

**What it buys** (concealed/s · played wrong/min, means of 8 runs; "was" = the retired family):

| row, option | code | 1e-4 | 1e-3 | 3e-3 | bursts 8, 1e-3 |
|---|---|---|---|---|---|
| `max_quality` `[M, M]` was | (8, 2) + 5 | 0.00 · 1029.3 | 6.06 · 9666.0 | 120.11 · 26720.7 | 166.95 · 1957.5 |
| `max_quality` `[M, M]` now (FillAll) | (9, 2) + 3 | 0.02 · 0.0 | 21.61 · 0.0 | 368.82 · 0.7 | 238.45 · 1.2 |
| `max_quality` `[M, M]` -1 bit (mono) | (9, 3) + 2 | 0.00 · 0.0 | 1.60 · 0.0 | 81.19 · 0.2 | 187.31 · 0.2 |
| `max_quality` `[M, M]` -2 bits (mono) | (9, 4) + 1 | 0.00 · 0.0 | 0.11 · 0.0 | 13.25 · 0.0 | 146.31 · 0.0 |
| `high_quality` `[M; 6]` was | (9, 6) + 3 | 0.00 · 376.7 | 0.00 · 3536.0 | 6.04 · 10511.3 | 143.09 · 1160.7 |
| `high_quality` `[M; 6]` now (FillAll) | (10, 5) + 7 | 0.00 · 0.0 | 0.32 · 0.0 | 74.86 · 0.0 | 241.38 · 0.0 |
| `high_quality` `[M; 6]` -1 bit (mono) | (10, 7) + 8 | 0.00 · 0.0 | 0.00 · 0.0 | 4.38 · 0.0 | 151.61 · 0.0 |
| `high_quality` `[S, S, M, M]` was | (9, 7) + 4 | 0.00 · 352.7 | 0.00 · 3517.3 | 1.33 · 10466.0 | 109.80 · 1297.3 |
| `high_quality` `[S, S, M, M]` now (FillAll) | (10, 6) + 7 | 0.00 · 0.0 | 0.04 · 0.0 | 19.70 · 0.0 | 191.25 · 0.0 |
| `high_quality` `[S, S, M, M]` -1 bit (mono) | (10, 7) + 5 | 0.00 · 0.0 | 0.00 · 0.0 | 4.47 · 0.0 | 152.44 · 0.0 |
| `standard` `[S, M, M]` was | (8, 3) + 4 | 0.00 · 680.0 | 0.15 · 6420.0 | 9.70 · 18306.7 | 101.08 · 1678.7 |
| `standard` `[S, M, M]` now (FillAll) | (9, 3) + 3 | 0.00 · 0.0 | 1.60 · 0.0 | 81.18 · 0.2 | 187.32 · 0.0 |
| `standard` `[S, M, M]` -1 bit (mono) | (9, 4) + 2 | 0.00 · 0.0 | 0.11 · 0.0 | 13.25 · 0.0 | 146.31 · 0.0 |
| `standard` `[S, M, M]` -1 bit (stereo) | (9, 3) + 7 | 0.00 · 0.0 | 1.60 · 0.0 | 81.19 · 0.0 | 187.32 · 0.0 |
| `standard` `[S, M, M]` mono + stereo -1 | (9, 4) + 6 | 0.00 · 0.0 | 0.11 · 0.0 | 13.25 · 0.0 | 146.31 · 0.0 |
| `standard` `[M, M, S]` was | (8, 3) + 4 | 0.00 · 662.7 | 0.27 · 6270.7 | 9.29 · 18279.3 | 101.93 · 1558.0 |
| `standard` `[M, M, S]` now (FillAll) | (9, 3) + 1 | 0.00 · 0.0 | 1.60 · 0.0 | 81.18 · 0.3 | 187.31 · 0.3 |
| `standard` `[M, M, S]` -1 bit (mono) | (9, 4) + 0 | 0.00 · 0.0 | 0.11 · 0.0 | 13.24 · 0.2 | 146.31 · 0.2 |
| `standard` `[M, M, S]` -1 bit (stereo) | (9, 3) + 5 | 0.00 · 0.0 | 1.60 · 0.0 | 81.19 · 0.0 | 187.32 · 0.0 |
| `standard` `[M, M, S]` mono + stereo -1 | (9, 4) + 4 | 0.00 · 0.0 | 0.11 · 0.0 | 13.25 · 0.0 | 146.31 · 0.0 |

**Recommendation per row** (Jacob's order: never a wrong block first, then fewer mutes, then no
avoidable quality loss):

- **`max_quality` `[M, M]`: take two bits** (`sb384maxm_b2`: one bit a group off each of 12-18 and
  18-24 kHz).  Masked NMR changes by at most 0.09 dB (not measurable on this proxy); the
  worst-band NMR is 2.6-5.1 dB worse, still -30.5 dB or lower, far under the masking threshold.
  It removes the only wrong blocks this row plays (0.7 a minute at 3e-3 -> 0), cuts the mutes at
  1e-3 from 21.6 to 0.11 a second (better than family 12's 6.1), and from 369 to 13 at 3e-3.  One
  bit (`_b1`) is nearly as free (masked NMR <= 0.02 dB) but leaves 1.6 mutes a second at 1e-3 and
  0.2 wrong a minute at 3e-3.  This changes `max_quality`'s mono codec everywhere, so it is a new
  family (rack and packs together); the other `max_quality` mono rows only gain room from it.
- **`high_quality` `[M; 6]`, `[S, S, M, M]`: do not take the bit now.**  Neither row plays a wrong
  block today at any rate run.  The gain is only at 1e-3 and above (0.32 -> 0 mutes a second at
  1e-3 on `[M; 6]`, 74.9 -> 4.4 at 3e-3).  These rows need the ~2 Mb/s block, which no deployed
  build offers (no `air-2m`).  But the bit would come out of every `high_quality` mono row,
  including the deployed 1 Mb/s `[M]` and `[M, M]`, at a measurable 1.2-1.6 dB masked NMR on 3
  of 4 tracks.  Revisit when the ~2 Mb/s carrier ships.
- **`standard` / `clear` `[S, M, M]`, `[M, M, S]`: keep as they are.**  They have family 7's t 3
  over twice the bits, which is the shipped two-stereo row's trade: 1.6 mutes a second at 1e-3,
  the same as `[S, S]`.  They play no wrong block at 1e-4 or 1e-3, and 0.2-0.3 a minute at 3e-3.
  A mono bit (+0.2..+1.45 dB masked NMR) cuts the mutes to 0.11 a second at 1e-3.  A stereo bit
  (+0.09..+0.76 dB) does not cut them, but gives detection bits that make 3e-3 wrong-free.  Both
  bits do both.  Either bit would be taken from every `standard` row, the two-stereo default
  included, and it is measurable there.  **If Jacob wants these rows wrong-free at 3e-3 too, the
  cheapest way is the stereo bit (`standard_sb1`)**; at the rates a working link runs, they are
  already.

### Built: `max_quality` mono -2 bits, family 18 (branch `bench-candidate`, 2026-10-25)

Jacob took the `max_quality` `[M, M]` recommendation (two bits); `standard`, `clear` and
`high_quality` keep their codec bits.  `max_quality`'s mono is `sb360maxm` (`sb384maxm_b2`'s
allocation) on family 18 (`mode_profile_id.md` MP15).  The codes **[verified: host test]**:

| row | family 17 | family 18 |
|---|---|---|
| `[M, M]` (1 Mb/s) | (9, 2) + 3 over 282 | **(9, 4) + 1 over 266** |
| `[M]` (narrow block) | (8, 5) + 3 over 149 | (8, 6) + 3 over 141 |
| `[S]`, `[S, S]`, every ~2 Mb/s mono row | unchanged | unchanged (the 2 Mb/s mono rows were at t 7) |

Two radios (`codec-lab link --branches 2 --pack`, 4 tracks x 2 seeds, 67.5 s each; the installed
format as the lab's equivalents: `standard_1cw_s` for family 7, `max_quality --mono sb384maxm
--cw fill` for family 12, whose codes match theirs).  `wrong/min` counts a period only if the
copy pairing plays is wrong: the lab scores the two copies with `check_pair_tie`, as the
receiver does (before this branch it flagged a period when either copy alone verified wrong,
an upper bound) **[verified: host sim]**:

| row | channel | installed (7 / 12): concealed/s · wrong/min | candidate (14 / 18) |
|---|---|---|---|
| `standard` `[S, S]` | 1e-3 | 0.00 · 11,804 | 0.00 · 0 |
| | 3e-3 | 0.00 · 33,196 | 1.02 · 0 |
| `max_quality` `[M, M]` | 1e-3 | 0.02 · 9,687 | 0.00 · 0 |
| | 3e-3 | 2.72 · 27,785 | 0.07 · 0 |

(On one branch, §5 above: `[M, M]` (9, 4) + 1 at 1e-3 0.11 concealed/s, 3e-3 13.3.)  The mono
half-level question (§7) was not traced on this branch: still open.

**Pack image** (`tickfix-pack`, gig VisionCB pack, `hq,hw-visioncb-bench`, release): the decoder
work of §6.1 had filled ITCM, so the `hq` gig image overflowed it by 648 B on `detect-all-fast`
(1,144 B with this branch's counters).  `poll_log` (the USB logger's poll) and the 20 s
`bring_up_line` now sit in `.osrf_cold.*` (OCRAM, cached, as the frequency follow's cold paths):
.text 258,060 of 262,144 B, **4,084 B ITCM free** **[verified: link]**.  The board counters for the
check's cost: the 20 s line `teensy pack: block check cycles: N checks mean M worst W; P paired
checks mean M worst W; decode a block over B blocks: keystream / fec / tag (gathering) / unpack`
(CPU cycles, 600 a microsecond; new on this branch: the paired check had no counter and the
decoder core's check cycles were summed but never printed on the Teensy), and `core per mille:
... audio A, decoder D` beside it (the paired check runs on the audio executor, single-copy
checks on the decoder's).  Sums are over 20 s and wrap past ~70k cycles a block on average.

### Built: the 8-bit sync word (branch `bench-candidate`, 2026-10-25)

The air-overhead study's 8-bit sync (`air_overhead.md` §2.3 on `air-overhead`) as the shipping
1 Mb/s format: `osrf_stream::DUAL_994K_S8` (0xC2, tolerance 1, three-sync fresh-lock confirm, an
unconfirmed lock keeps the remembered grid), 39-byte blocks, families 19-23
(`mode_profile_id.md` MP16).  The codes on the 1 Mb/s rows **[verified: host test]**:

| row | before (T: families 14 / 16 / 18) | now (19 / 16 / 21) |
|---|---|---|
| `standard` / `clear` `[S, S]` | (9, 3) + 2 | **(9, 4) + 1** |
| `standard` / `clear` `[M; 4]`, `direct` `[S, S]` / `[M; 4]` | (9, 3) + 4 | (9, 4) + 3 |
| `high_quality` `[S]` | (9, 7) + 8 | (9, 7) + 8 (at `Fill`'s cap: no gain) |
| `max_quality` `[S]` | (9, 2) + 8 | **(9, 3) + 7** |
| `max_quality` `[M, M]` | (9, 4) + 1 | **(9, 5)** |
| `range` mono rows | (9, 7) + 0..4 | (9, 7) + 8 |

The bits go to t, not detection, as the study found best (FillAll's rule).  Every row fits the
radio profiles it fitted before; the 2 Mb/s carrier is unchanged (still 16-bit sync, provisional).
BCH tables: (9, 4) hot, (9, 5) added, (9, 2) moved to the lab; (9, 4), (9, 5) and (9, 3) at k 284
match the reference decoder **[verified: host test]**.

**Through the stream deframer** (`codec-lab link --phy stream --pack`, sync errors, fades and
slips on the bits; 4 tracks x 2 seeds, one branch; before = `--sync-bits 16` with the T codes,
`standard_all_s` / `--fec all --cw budgetN`) **[verified: host sim]**.  concealed/s · wrong/min:

| row | channel | before (16-bit sync) | now (8-bit) | now + keep failed-sync blocks (lab, not adopted) |
|---|---|---|---|---|
| `standard` `[S, S]` | 1e-3 | 1.80 · 0 | **0.18 · 0** | 0.13 · 0 |
| | 3e-3 | 81.1 · 0.17 | **16.6 · 0** | 15.9 · 0 |
| | 100 ms fades (0.1 %/block), 1e-3 | 712 · 0 | 712 · 0 | 713 · 0 |
| | 100 ms fades, 3e-3 | 774 · 0 | 726 · 0 | 726 · 0 |
| | 4-block fades (1 %), 1e-3 | 160 · 0 | 157 · 0 | 167 · 0 |
| | 1 slip/s, 1e-3 | 3.33 · 0 | 1.77 · 0 | 1.72 · 0 |
| | 10 slips/s, 1e-3 | 20.9 · 0 | 19.5 · 0 | 19.6 · 0 |
| `high_quality` `[S]` | 1e-3 | 0.00 · 0 | 0.04 · 0 | 0.00 · 0 |
| | 3e-3 | 0.07 · 0 | **0.74 · 0** | 0.02 · 0 |
| | 100 ms fades, 1e-3 | 708 · 0 | 710 · 0 | 711 · 0 |
| `max_quality` `[S]` | 1e-3 | 22.1 · 0 | **2.06 · 0** | 2.02 · 0 |
| | 3e-3 | 368 · 0 | **89.3 · 0.17** | 88.6 · 0.17 |
| | 100 ms fades, 1e-3 | 728 · 0 | 714 · 0 | 714 · 0 |
| `max_quality` `[M, M]` | 1e-3 | 0.09 · 0 | 0.07 · 0 | 0.02 · 0 |
| | 3e-3 | 14.1 · 0 | **3.30 · 0** | 2.58 · 0 |
| | 100 ms fades, 1e-3 | 710 · 0 | 712 · 0 | 712 · 0 |

- **Wrong blocks:** none played anywhere but `max_quality` `[S]` at 3e-3, 0.17 a minute: one
  block in the 8 runs (with and without keep; before 0, but `standard`'s 16-bit row had one too).
  One event either way: not separable from chance on this many runs.
- **`high_quality` `[S]` loses**: its code was already at `Fill`'s cap (t 7 + 8), so it gets
  nothing for the blocks the 8-bit sync word drops (0.07 -> 0.74 concealed/s at 3e-3).  For Jacob:
  accept, or raise `FILL_T_MAX` / the detection cap for that row (a (9, 8) table and a new
  `high_quality` family).
- **Framing in 100 ms fades** (means a run, 8-bit against 16-bit): fresh locks 5.0 against 1.5,
  grid relocks 104 against 106, blocks without a period 106-110 against 24, slips 2.5-2.8 against
  0 (the slip search on an 8-bit word moves the grid in fade noise).  No wrong block from any of it.
- **Don't drop a locked block whose sync failed: evaluated, not adopted.**  Built only in the lab
  (`--keep-failed-sync`).  It wins back the dropped blocks (`high_quality` `[S]` 3e-3 0.74 ->
  0.02; `max_quality` `[M, M]` 3.30 -> 2.58) and played no wrong block in any cell, ~67,000 fade
  noise blocks judged by BCH and the tag.  But it hands **every** fade-noise block to them
  (~3,200 a run in 100 ms fades, 5,200 in 4-block fades), where today only the ~3.5 % whose
  8-bit sync passes by chance get there: ~28x the noise exposure, at ~1e-5 a noise block for
  (9, 4) + 1 and the tag **[computed]**, so the expected wrong rate rises though none was seen;
  and it conceals more in short fades (157 -> 167 a second: a failed check also conceals the
  re-arm, a dropped block does not).  Open: keep only a block whose sync failed right after a
  good one (the first miss in a run, nearly always a bit error, not a fade); needs the deframer
  to hand up its miss count.
- **CPU (Teensy M7 model, `link_m7count`, 300 blocks; mean (worst))** **[emulated]**:

| row | | check clean | check 1e-2 | pair 1e-3 | pair 3e-3 | pair 1e-2 |
|---|---|---:|---:|---:|---:|---:|
| `standard` `[S, S]` | (9, 3) + 2 (§6.1) | 6,948 | 9,032 (12,981) | 20,460 (24,318) | 21,241 (27,360) | 19,834 (29,483) |
| | **(9, 4) + 1** | 6,956 | 10,820 (15,626) | 20,851 (24,050) | 21,966 (29,150) | **23,963 (32,759)** |
| `high_quality` `[S]` | unchanged | 5,883 | 11,007 (16,959) | 18,358 (22,954) | 19,437 (25,391) | 25,415 (35,342) |

  The worst paired check at 1e-2 is 32.8k model cycles, ~55 us of the 333 us block at 600 MHz.

**Images** (`wpf-pico-ui/target/visioncb-rack-install/`, sha256 in `sync8.sha256`): `sync8-rack.bin`
/ `.elf` (VisionCB rack, `http-api,fw-update`, 620,840 B), `sync8-pack.hex` / `.elf` (gig
VisionCB pack, `hq,hw-visioncb-bench`; .text 258,028 B, 4,116 B ITCM free).  Rack and pack must
be updated together: neither locks to the other generation's carrier.

**`high_quality` (and `low_latency`) keep the 16-bit sync word** (Jacob, 2026-10-25): simulated,
`high_quality` `[S]` went from 0.07 to 0.74 mutes/s at BER 3e-3 on the 8-bit sync word, since its
codeword is at the fill's cap already (t 7 + 8) and the 39th byte gives it nothing while the
shorter sync word loses blocks.  `LinkMode::dual_sync16` / `dual_frame_bytes` put the modes whose
every 1 Mb/s plan fits 38 bytes and the control bit (`high_quality`, at most 273 bits;
`low_latency`, at most 290) on `DUAL_994K` (0x2DD4, 38 bytes); the rest stay on `DUAL_994K_S8`.
Both are one grid (330 bits), so `phy::DUAL_RAW` carries both (`Shape::alt_format`): the rack
frames each block in its mode's format (`Phy::set_frame_bytes`, the in-band control bit the last
bit of that block, moved with the plan at a switch), and the pack's deframer hunts for either
sync word and, once locked, takes the other format at the expected period's header without a
miss, so a mode switch between the two loses no block (osrf-stream host test).  Plans and
families are unchanged.  Images `sync8hq-rack.bin` / `.elf`, `sync8hq-pack.hex` / `.elf`
(`sync8hq.sha256`), built as `sync8b`; not yet run on the bench.

**Bench tests still needed** (the F record, `docs/pack_stats.md`, counts each per radio):
1. Whether the Si4463's raw RX keeps the bit grid through a fade: grid relocks against fresh
   locks after real fades (walk, hand over the antenna).
2. The slip rate on the raw carrier (F: slips).
3. False locks with real receivers and noise (F: false locks, fresh locks; pack start, rack
   restart, long fades), 8-bit against the 16-bit numbers of today's images.
4. Sync-failed blocks a second at the bench distance (F: sync-failed blocks), and the t 4
   decoder's cost on the board (the 20 s `block check cycles` line).
5. Whether the unmerged frequency tracker (`pack-freq-track*`) still tracks with 4 known sync
   symbols a block instead of 8: not on this branch, not tested.

## 6. CPU [emulated]

`tools/link_m7count`, 300 blocks, model cycles a block, mean (worst).  1,000 cycles are 1.7 us on
the Teensy pack's RT1062 at 600 MHz (6.7 us on the deprecated Pico 2's RP2350 at 150 MHz); a
block is 333 us.  The check runs on the decoder core.  "pair" is `check_pair` on two copies with independent errors (both
radios hit at the same BER: the worst case).

**Teensy (M7 model; the build without ram-code, unrolled Chien search; before the speed-up of §6.1):**

| mode, layout | | check clean | check 1e-3 | check 3e-3 | check 1e-2 | pair 1e-3 | pair 3e-3 | pair 1e-2 |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| `standard` `[S, S]` | family 7 | 7,269 | 7,648 (10,820) | 8,218 (11,325) | 9,246 (12,272) | 23,300 (30,659) | 24,584 (34,409) | 26,685 (35,116) |
| | family 14 | 8,314 | 9,174 (16,726) | 10,738 (19,979) | 13,916 (20,702) | 27,858 (38,124) | 30,330 (47,209) | 33,823 (46,560) |
| `standard` `[M; 4]` | family 7 | 8,516 | 8,976 (12,737) | 9,680 (12,821) | 11,201 (13,773) | 30,692 (42,207) | 32,102 (42,614) | 34,885 (44,738) |
| | family 14 | 9,624 | 10,620 (18,294) | 12,377 (21,083) | 15,469 (22,963) | 34,346 (46,327) | 37,173 (53,807) | 38,713 (56,870) |
| HQ `[S]` | family 11 | 6,708 | 7,057 (9,240) | 7,510 (9,253) | 7,750 (9,263) | 21,493 (29,548) | 21,716 (29,572) | 20,455 (30,464) |
| | family 16 | 7,568 | 8,753 (20,586) | 10,781 (21,118) | 16,447 (33,099) | 29,249 (43,257) | 31,580 (47,399) | 46,432 (67,810) |
| HQ `[S, S, S]` | family 11 | 13,798 | 17,318 (50,353) | 25,084 (55,573) | 55,104 (101,371) | 56,935 (94,568) | 72,805 (136,213) | 132,683 (210,881) |
| | 16, no tables | 29,866 | 38,966 (82,781) | 53,647 (102,969) | 103,328 (149,484) | 104,025 (166,743) | 131,935 (205,430) | 222,774 (307,146) |
| | 16, tables only | 13,946 | 18,910 (57,823) | 29,822 (77,465) | 77,987 (123,634) | 60,708 (116,303) | 83,820 (154,485) | 172,129 (255,651) |
| | **family 16** | 13,945 | 18,137 (40,016) | 25,397 (51,594) | 50,304 (69,357) | 59,159 (96,533) | 74,300 (112,892) | **117,442 (147,097)** |
| Max `[S]` | family 12 | 6,499 | 6,868 (9,922) | 7,531 (11,044) | 8,612 (11,519) | 21,265 (30,062) | 22,410 (32,356) | 23,466 (32,304) |
| | family 17 | 13,488 | 14,360 (21,683) | 15,581 (23,653) | 17,014 (23,544) | 36,804 (45,738) | 38,277 (50,552) | 36,935 (51,712) |
| Max `[S, S]` | family 12 | 10,625 | 13,245 (37,362) | 17,570 (55,504) | 36,497 (79,327) | 41,897 (83,084) | 51,899 (101,115) | 88,732 (139,921) |
| | **family 17** | 12,813 | 16,412 (35,396) | 22,705 (62,332) | 47,989 (66,878) | 50,702 (88,633) | 64,167 (109,912) | **106,165 (140,731)** |
| `standard` `[S; 4]` | family 7 | 10,477 | 12,097 (24,183) | 15,261 (46,772) | 28,034 (59,289) | 40,781 (62,359) | 48,132 (77,103) | 73,464 (113,670) |
| | family 14 | 13,804 | 17,476 (36,429) | 24,055 (64,935) | 48,412 (67,272) | 55,079 (96,669) | 68,445 (113,570) | 110,119 (142,312) |
| `standard` `[M; 8]` | family 7 | 13,506 | 15,262 (30,673) | 19,287 (47,354) | 29,604 (54,269) | 56,641 (77,299) | 63,331 (99,237) | 89,134 (129,061) |
| | family 14 | 16,336 | 20,353 (38,588) | 27,247 (52,712) | 50,181 (71,966) | 67,650 (112,004) | 82,177 (132,894) | 121,455 (152,441) |

The ~2 Mb/s rows' worst case, the paired check of two copies at BER 1e-2: ~235-255 us on the
Teensy, inside a 333 us block: below family 11's for `high_quality` (147k against 211k), equal
to family 12's for `max_quality` (141k against 140k), and 18-25 % over family 7's for `standard`'s
wide rows.  At 1e-3 the worst paired check is ~160 us
(HQ) **[emulated]**.  How much of the block the rest of the pack's work leaves the decoder core on
the Teensy is not measured here: compare with the pack's per-block cycle counters on the bench.

The one- and two-mono rows' codes since they fill the `narrow` block (Teensy M7 model, worst
paired check at 1e-2): `standard` `[M]` 50.5k, `[M, M]` 56.0k, `[S]` 47.9k; `high_quality` `[M]`
54.3k, `[M, M]` 69.2k; `max_quality` `[M]` 47.4k, `[M, M]` 52.6k model cycles (79-115 us)
**[emulated]**.

**Pico 2 (deprecated target, informational; M33 model, the ram-code build's single Chien loop):**

| mode, layout | | check clean | check 1e-3 | check 3e-3 | check 1e-2 | pair 1e-2 |
|---|---|---:|---:|---:|---:|---:|
| `standard` `[S, S]` | family 7 | 7,167 | 7,546 (10,718) | 8,116 (11,223) | 9,151 (12,170) | 26,583 (35,014) |
| | family 14 | 8,180 | 9,148 (22,874) | 11,347 (28,879) | 19,111 (30,675) | 45,183 (60,630) |
| `standard` `[M; 4]` | family 7 | 8,448 | 8,908 (12,669) | 9,612 (12,753) | 11,137 (13,705) | 34,817 (44,670) |
| | family 14 | 9,490 | 10,588 (24,007) | 13,004 (29,161) | 20,810 (33,190) | 50,033 (68,819) |
| HQ `[S, S, S]` | family 16 | 13,777 | 18,961 (59,990) | 30,443 (72,813) | 72,343 (106,122) | 160,891 (220,627) |
| Max `[S, S]` | family 17 | 12,645 | 17,181 (52,494) | 27,063 (88,365) | 69,800 (102,639) | 146,962 (211,519) |

(Deprecated target, informational.)  On the RP2350 at 150 MHz `standard`'s worst check at 1e-3
would be ~150 us (was ~70) and the worst paired check at 1e-2 ~400 us (was ~235); the model
counts single-cycle memory, not the Pico 2's XIP flash or SRAM contention.  No tradeoff was made
for it.

**Memory** (pack images built, not flashed: `teensy41_pack_si4463_div_tlv_proto_visioncb`, and
`pico2_pack_si4463` for information (deprecated target); base c5e9a3fd -> this branch):

| | Pico 2 (deprecated, informational) | Teensy 4.1 |
|---|---|---|
| image | .text 204,680 -> 204,968; .rodata 102,920 -> 102,992; .data 109,868 -> 110,436 | .text 244,092 -> 247,980; .rodata 103,224 -> 103,312; .data unchanged |
| (9, 3) tables, 10 KB | RAM (`.data.osrf_audio_hot`), in place of (8, 3)'s, which moved to flash | `.rodata` in OCRAM (0x2020_83b8), as every BCH table before; not DTCM |
| (10, 7) tables, 10 KB | only with `air-2m` (not built for boards); then RAM | only with `air-2m`; then `.rodata` (OCRAM) |
| `EXP9` / `LOG9` (3 KB) | flash (no room in RAM) | OCRAM |
| Chien search | `scan_fixed` in RAM, 490 B | `scan_unrolled` x 6 in `.text` (ITCM), ~1.8 KB |
| core-0 stack above the 64 KB floor | 1,604 -> 612 B | n/a |

On the Teensy every BCH table already lives in OCRAM `.rodata` (`teensy4-bsp`'s layout), behind
the D-cache once the caches are on (`imxrt_ocram_uncached`); moving the hot ones to DTCM would
need a `.data`-style placement the Teensy build does not use today **[not done; the M7 model
assumes single-cycle memory, so the counts above do not show the difference]**.

### 6.1 The decoder speed-up (branch `detect-all-fast`, 2026-10-25) [emulated]

Ten commits on `detect-all-fast` (off this branch), host only, every one bit-exact against the
previous code: the same corrected words, error counts, refusals and pairing choices, proven by
the reference decoder kept in `osrf_fec`'s tests (every one-error word of the shipping (10, 7)
and (9, 3) lengths and every two-error word of their first ones, k 561 and 276; every remainder
of (9, 2) and (10, 2) at k 40 / 50, their shipping lengths by the random tests; 20,000-30,000
random words a code up to and beyond t, garbage, the long ignored tests), `bm_skips_nothing`, `copy_bits_matches_the_peek_poke_loop`,
`gathers_match_copy_bits`, `correct_flips_what_scatter_writes` and `one_codeword_pairing_as_before`
(the previous `check_pair_tie` kept verbatim as the oracle), plus `osrf-audio`'s suites (default
and `air-2m,hq` all pass; `hq` all pass except `air_golden`'s
`max_quality_requires_the_ten_bit_engine`, the pre-existing failure of §7, which fails the same
on the base) and `air_golden`.  An independent review compared ~60 M decodes and 16.6 M pair
checks against 89c3a90b, the air bits and the exhaustive degree-2 locators: no difference.
Nothing on the air changed.  What changed, in the order of
the gain on `high_quality` `[S, S, S]`'s paired check at 1e-2 (mean, worst):

| change | pair 1e-2 after it |
|---|---:|
| `osrf_fec`: the GF(2^9) / GF(2^10) Chien search steps each term by table (`STEP9` / `STEP10`: x · α^(−i), as m 8's `STEP8`), and `QUAD9` / `QUAD10` give the last two roots in closed form | 82.3k (105.8k) |
| `osrf_fec`: `Gf9` / `Gf10` concrete fields (masked static tables, no bounds checks), the stages out of line | 78.6k (102.4k) |
| `osrf_fec`: Berlekamp–Massey skips the even-syndrome steps (zero discrepancy for S_2i = S_i²) | 76.9k (100.7k) |
| `osrf_fec`: `WideTables<T>` sized by t; `(9, 2)` tables for `max_quality` `[S]` and `[M, M]` (whose decoder ran bit-serially: clean check 13.5k -> 6.7k) | (max_quality rows) |
| `osrf_audio`: `copy_bits` a destination byte at a time from a sliding source window | 66.4k (85.3k) |
| `osrf_audio`: a one-codeword correction flips the data bits that changed (no scatter); the paired check first gathered the two copies' difference once and scored from it | 59.9k (73.4k) |
| `osrf_audio`: the codeword and tag-input gathers through a bit sink (whole bytes as they fill) | 53.4k (68.6k) |
| `osrf_fec`: the remainder pass over the whole bytes as a slice, the u128 register as two words | 52.6k (67.8k) |
| `osrf_fec`: the GF(2^10) fast path behind the `gf10` feature (`air-2m` turns it on): the boards' images do not carry `STEP10`, `QUAD10` or the `Gf10` decoder.  They do still carry `EXP10` / `LOG10` (6 KB) and `locate<Field>` through the `field()` fallback (`wide.rs`), as they did before this branch | (same count) |
| `osrf_audio`: **the paired check scores each copy on its own** (§4): each copy is decoded by itself and scored d(C, A) + d(C, B) from its own corrected codeword C against the two received words, through four gathers, as before this branch.  The copies' difference is never formed: no XOR of the two received copies, not as an intermediate either, and no mask of where they differ (`tests::pairing_forms_no_copy_difference` reads `check_pair_tie`'s source: every XOR has a corrected codeword as an operand, never two received words).  Replaces the row above's scoring; costs ~3k a pair at 1e-3 and 3e-3 on the ~2 Mb/s rows (both copies scored) and ~1k on the 1 Mb/s rows; at 1e-2, where most pairs have a copy that does not decode and is not scored, the means are within 0.3k and the worsts within 3k either way (HQ `[S, S, S]` 67.7k -> 65.4k, Max `[S, S]` 65.8k -> 68.6k, `standard` `[S, S]` 28.4k -> 29.5k) | 52.8k (65.4k) |

**Teensy (M7 model), `tools/link_m7count`, 300 blocks, the settings of the table above; "before" is
this branch at 3cb95924 (the table above), "after" `detect-all-fast`:**

| mode, layout | | check clean | check 1e-3 | check 3e-3 | check 1e-2 | pair 1e-3 | pair 3e-3 | pair 1e-2 |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| `standard` `[S, S]` | before | 8,314 | 9,174 (16,726) | 10,738 (19,979) | 13,916 (20,702) | 27,858 (38,124) | 30,330 (47,209) | 33,823 (46,560) |
|  | **after** | 6,948 | 7,525 (10,251) | 8,409 (13,442) | 9,032 (12,981) | 20,460 (24,318) | 21,241 (27,360) | 19,834 (29,483) |
| `standard` `[M; 4]` | before | 9,624 | 10,620 (18,294) | 12,377 (21,083) | 15,469 (22,963) | 34,346 (46,327) | 37,173 (53,807) | 38,713 (56,870) |
|  | **after** | 7,057 | 7,639 (10,386) | 8,524 (12,932) | 9,197 (13,900) | 20,795 (23,632) | 21,586 (27,134) | 19,923 (28,267) |
| HQ `[S]` | before | 7,568 | 8,753 (20,586) | 10,781 (21,118) | 16,447 (33,099) | 29,249 (43,257) | 31,580 (47,399) | 46,432 (67,810) |
|  | **after** | 5,883 | 6,708 (13,709) | 8,030 (13,821) | 11,007 (16,959) | 18,358 (22,954) | 19,437 (25,391) | 25,415 (35,342) |
| HQ `[S, S, S]` | before | 13,945 | 18,137 (40,016) | 25,397 (51,594) | 50,304 (69,357) | 59,159 (96,533) | 74,300 (112,892) | 117,442 (147,097) |
|  | **after** | 9,261 | 11,148 (21,844) | 14,014 (26,988) | 24,740 (33,285) | 31,041 (41,833) | 35,940 (50,454) | 52,823 (65,440) |
| Max `[S]` | before | 13,488 | 14,360 (21,683) | 15,581 (23,653) | 17,014 (23,544) | 36,804 (45,738) | 38,277 (50,552) | 36,935 (51,712) |
|  | **after** | 6,661 | 7,151 (9,049) | 7,498 (9,051) | 5,970 (9,051) | 18,598 (21,086) | 18,408 (21,154) | 11,640 (21,333) |
| Max `[S, S]` | before | 12,813 | 16,412 (35,396) | 22,705 (62,332) | 47,989 (66,878) | 50,702 (88,633) | 64,167 (109,912) | 106,165 (140,731) |
|  | **after** | 10,025 | 11,829 (21,206) | 14,564 (31,679) | 25,044 (33,935) | 32,129 (51,121) | 36,521 (54,379) | 52,395 (68,606) |
| `standard` `[S; 4]` | before | 13,804 | 17,476 (36,429) | 24,055 (64,935) | 48,412 (67,272) | 55,079 (96,669) | 68,445 (113,570) | 110,119 (142,312) |
|  | **after** | 10,919 | 12,711 (22,336) | 15,517 (33,249) | 25,545 (34,247) | 35,620 (56,587) | 40,080 (57,635) | 55,049 (69,922) |
| `standard` `[M; 8]` | before | 16,336 | 20,353 (38,588) | 27,247 (52,712) | 50,181 (71,966) | 67,650 (112,004) | 82,177 (132,894) | 121,455 (152,441) |
|  | **after** | 11,062 | 12,800 (21,313) | 15,589 (27,534) | 25,388 (35,864) | 36,144 (57,197) | 40,644 (61,452) | 55,256 (71,744) |

**Memory (Teensy):** the release VisionCB diversity pack
(`teensy41_pack_si4463_div_tlv_proto_visioncb`, `cargo build --release`; the `xtask build`
debug image did not fit ITCM before either): .text 247,980 -> 250,396 (ITCM 11.7 KB free), .rodata
103,312 -> 105,016, .data 34,848 -> 34,872, .bss unchanged (3cb95924 -> `detect-all-fast` on
89c3a90b).  In .rodata (OCRAM, behind the
D-cache): `STEP9` 7 KB, `QUAD9` 1 KB and `W9_2` 5 KB in; the BCH tables now sized by t ((8, 3)
5.5 KB, (9, 2) 5 KB, (9, 3) 5.5 KB, (9, 7) 7.5 KB = 23.5 KB, were 3 x 10 KB).  With `air-2m`
(no board) `STEP10` 14 KB, `QUAD10` 2 KB and (10, 7)'s 7.5 KB come too.  **The Pico 2 ram-code
pack image (`pico2_pack_si4463`) does not link on this branch:** its core-0 stack is 484 B under
the 64 KB floor (612 B over at 89c3a90b), from the three `syndromes`, two `berlekamp_massey` and
two `locate` monomorphizations in `.data.osrf_fec_hot` and `copy_bits` in `.data.osrf_audio_hot`.
The Pico 2 pack is deprecated (Jacob, 2026-10-24) and this was not fixed.

**Tried and not kept:** a split pretest before a Chien search at degree >= 3 (whether the
locator divides z^(2^m) − z, by m squarings modulo it: a locator that does not has fewer than l
roots, so the search would refuse anyway).  Decision-identical, and it cut the mean at 1e-2
(HQ `[S, S, S]` pair 52.6k -> 48.3k) but cost ~4k a decoded word at degree 7, so every worst case
rose (pair 1e-2 67.8k -> 71.0k) and the realistic rates lost (pair 3e-3 33.0k (50.5k) -> 34.5k
(56.5k); standard `[S, S]` likewise).  Not built: a cubic closed form (after the quad table a
degree-3 search stops at its first root; a 2 KB table more per field for a small gain).

## 7. Not done, open

- **Not run:** anything on a board or radio; a listening test (the trade at 1e-3..3e-3 for
  `standard`); two-branch (diversity) `codec-lab` / `sim_pack` runs of these variants (the
  pairing code is unchanged and its host tests pass); the C port and FPGA BCH (not on this
  branch); the Teensy debug image's ITCM fit.
- **`codec-lab link`'s mono output is at half the reference's level** (a least-squares gain of
  2.01 brings `max_quality` `[M]`'s clean output to 44.3 dB SNR against the mono sum): that is why
  every mono row reads ~6 dB segSNR in its tables, before and after this branch.  Whether it is
  the lab's reference or the pack path's mono output was not traced; the masked-NMR comparisons
  above scale the mono outputs by 2.  `osrf-audio`'s own round-trip test compares mono against
  (L + R) / 2 at > 20 dB, so the codec path itself is at the right level there.  `clear`'s full
  rows have `standard`'s codes (same data bits) and were not run separately.
- **Whether Jacob's tick is this.** The sim shows played wrong bits at every BER tried, but a tick
  every ~15 minutes is ~1 bare-bit error in 4·10^8 bits.  Other candidates the sim does not model:
  a miscorrection the tag passes (1 in 256 of the blocks that fail BCH, family 7 as well),
  play-before-verify streaming (D49: `STREAM_ON` is off by default and no app on this branch turns
  it on; a pack that streams groups before its check plays any wrong bit, protected or not,
  before the check can conceal it), and non-link causes (DAC deadline, trim).  After this change
  any bit error the BCH cannot fix shows up in the pack's counters as a concealed block instead of
  a silent wrong play, which is the bench test.
- **The deployed builds carry these paths [verified: built, not flashed]:** the VisionCB rack
  (`osrf-profile-rt1176-rack-app`, default features `native-layout`, `crypto-text`, `hq`;
  `configs/rt1176_visioncb_rack.toml`) and the gig pack (`osrf-profile-teensy41-audio-app
  --features hq,hw-visioncb-bench`, `configs/teensy41_pack_si4463_div_tlv_proto_visioncb.toml`)
  both link with the ten-bit engine (`osrf_codec::hq` symbols present) and `osrf-audio`'s `hq`
  plans; the codes the 1 Mb/s mono rows need run on `Bch` / `WideBch` without lab tables (the
  pack has the (8, 3), (9, 3), (9, 7) tables).  Neither builds `air-2m`, so the ~2 Mb/s rows are
  refused there as before.  The 1 Mb/s rows' plans under exactly those features are checked by
  `air_golden` (`--features hq`: `high_quality_rows_are_byte_identical`; `max_quality`'s by
  `max_quality_requires_the_ten_bit_engine`, which fails only on the pre-existing 0x1105 below).
- **Host tests**, release, aarch64-apple-darwin, this branch against c5e9a3fd in a clean worktree:
  `osrf-link-mode` (with and without `lab`), `osrf-audio` (default, `hq`, `air-2m,hq`),
  `osrf-audio-runtime` (89 passed, 17 ignored), `osrf-control`, `osrf-ui`,
  `osrf-app-audio-link`, `osrf-fec` (22 + the 3 ignored long ones) pass **[verified: host test]**.
  One failure in both trees, not from this change: `osrf-audio --features hq --test air_golden
  max_quality_requires_the_ten_bit_engine` (`[S, M]`'s 61-byte plan builds without `air-2m`:
  0x0c05 on the base, 0x1105 here).  `osrf-app-ui-runtime` printed no test result in either tree.
- **Streaming only in `direct` (2026-10-25).** Under one codeword a block (`FillAll`) a streamed
  group is played from bits nothing has checked yet: the block's BCH codeword spans the whole
  block, so a correction or redo can only fix the groups the sink side has not output. On the
  bench (Teensy pack, random bit errors injected on both radios' raw words at 3e-3) Jacob heard
  near-constant ticks with D49 streaming on and barely any with whole checked blocks; concealment
  alone and CPU load alone did not tick (that cause is inference, not traced block by block).
  Jacob's decision: whole-block playback in every mode but `direct`, which keeps streaming for its
  latency. The Teensy pack takes it from the mode (`LinkMode::streams_play`) at start and at each
  mode switch it follows (`osrf_app_audio_link::stream_follow_mode` after the receiver's replan,
  `osrf_audio_runtime::set_streaming`); `OSRF_PACK_STREAM=0` / `=1` at build fixes whole blocks /
  streaming for every mode. The rack's own group-at-a-time sending (`OSRF_RACK_STREAM`, D49 S3)
  is transmit timing only and is unchanged. Host sim (`sim_pack::
  pack_runtime_streaming_follows_the_mode_at_run_time`, direct blocks, streaming switched at run
  time) **[verified: host sim]**: no extra concealment or resync outside the 2 s after a switch,
  but the switch itself costs while the trim moves the DAC between the two regimes' places
  (air to take ~245 us streamed, ~304 us whole at the 250 us setpoint): into streaming 0 blocks
  clean, 19-24 at 3e-3; out of streaming 181 clean, 0 at 3e-3. Not on a board yet.

## 8. Full tables [verified: host sim]

`standard` two stereo (8 runs a cell; `standard_all_s` is what ships):

| channel | mode | failed/s | concealed/s | played with a wrong bit /min | clicks/min | worst peak (dBFS) | segSNR |
|---|---|---:|---:|---:|---:|---:|---:|
| r1e-5 | standard | 0.00 | 0.00 | 122.7 | 4.33 | -18.1 | 38.0 |
| r1e-5 | standard_all | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 38.0 |
| r1e-5 | standard_all_s | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 38.0 |
| r1e-5 | standard_all_t2 | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 38.0 |
| r1e-5 | sb360_all_t4 | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 38.0 |
| r1e-5 | range | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 38.8 |
| r1e-4 | standard | 0.00 | 0.00 | 1248.0 | 39.00 | -16.9 | 37.9 |
| r1e-4 | standard_all | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 38.0 |
| r1e-4 | standard_all_s | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 38.0 |
| r1e-4 | standard_all_t2 | 0.01 | 0.02 | 0.0 | 0.00 | -63.1 | 38.0 |
| r1e-4 | sb360_all_t4 | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 38.0 |
| r1e-4 | range | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 38.8 |
| r1e-3 | standard | 0.10 | 0.29 | 11804.0 | 442.67 | -10.5 | 37.4 |
| r1e-3 | standard_all | 0.53 | 1.60 | 0.0 | 0.00 | -34.6 | 37.2 |
| r1e-3 | standard_all_s | 0.53 | 1.60 | 0.0 | 0.00 | -34.6 | 37.2 |
| r1e-3 | standard_all_t2 | 7.21 | 21.61 | 0.0 | 0.00 | -33.2 | 29.8 |
| r1e-3 | sb360_all_t4 | 0.04 | 0.11 | 0.0 | 0.00 | -42.4 | 37.9 |
| r1e-3 | range | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 38.8 |
| r3e-3 | standard | 3.37 | 10.11 | 33094.0 | 854.67 | -10.5 | 32.8 |
| r3e-3 | standard_all | 26.99 | 80.45 | 0.2 | 0.00 | -41.8 | 18.7 |
| r3e-3 | standard_all_s | 27.24 | 81.19 | 0.0 | 0.00 | -41.8 | 18.6 |
| r3e-3 | standard_all_t2 | 126.84 | 368.84 | 0.2 | 0.00 | -180.0 | 7.0 |
| r3e-3 | sb360_all_t4 | 4.43 | 13.25 | 0.0 | 0.00 | -32.5 | 32.5 |
| r3e-3 | range | 0.01 | 0.02 | 0.0 | 0.00 | -55.6 | 38.8 |
| r1e-2 | standard | 174.45 | 500.47 | 74096.8 | 1.17 | -10.5 | 5.5 |
| r1e-2 | standard_all | 714.21 | 1760.98 | 2.5 | 0.00 | -44.4 | 0.9 |
| r1e-2 | standard_all_s | 718.84 | 1769.60 | 1.5 | 0.00 | -44.4 | 0.9 |
| r1e-2 | standard_all_t2 | 1166.28 | 2478.46 | 0.3 | 0.33 | -25.2 | 0.2 |
| r1e-2 | sb360_all_t4 | 378.62 | 1028.98 | 0.3 | 0.00 | -44.0 | 2.5 |
| r1e-2 | range | 23.93 | 71.39 | 0.0 | 0.00 | -34.5 | 17.9 |
| g8_1e-4 | standard | 3.79 | 11.31 | 248.7 | 12.17 | -17.1 | 33.2 |
| g8_1e-4 | standard_all | 6.43 | 19.19 | 0.2 | 0.00 | -30.7 | 30.4 |
| g8_1e-4 | standard_all_s | 6.43 | 19.19 | 0.2 | 0.00 | -30.7 | 30.4 |
| g8_1e-4 | standard_all_t2 | 8.07 | 24.08 | 0.0 | 0.00 | -30.7 | 28.9 |
| g8_1e-4 | sb360_all_t4 | 4.99 | 14.90 | 0.0 | 0.00 | -30.7 | 31.9 |
| g8_1e-4 | range | 2.38 | 7.11 | 0.0 | 0.00 | -33.3 | 35.0 |
| g8_1e-3 | standard | 36.31 | 107.11 | 2639.5 | 0.67 | -26.9 | 16.0 |
| g8_1e-3 | standard_all | 63.66 | 186.75 | 0.3 | 0.00 | -180.0 | 11.3 |
| g8_1e-3 | standard_all_s | 63.89 | 187.31 | 0.3 | 0.00 | -180.0 | 11.3 |
| g8_1e-3 | standard_all_t2 | 81.75 | 238.49 | 0.0 | 0.00 | -180.0 | 9.6 |
| g8_1e-3 | sb360_all_t4 | 49.64 | 146.31 | 0.0 | 0.00 | -46.9 | 13.3 |
| g8_1e-3 | range | 23.82 | 70.94 | 0.0 | 0.00 | -35.3 | 17.9 |
| g32_1e-3 | standard | 27.07 | 77.18 | 384.0 | 2.67 | -14.7 | 19.4 |
| g32_1e-3 | standard_all | 32.70 | 93.75 | 0.2 | 1.50 | -14.7 | 17.6 |
| g32_1e-3 | standard_all_s | 32.86 | 94.04 | 0.2 | 1.50 | -14.7 | 17.6 |
| g32_1e-3 | standard_all_t2 | 35.09 | 100.08 | 0.0 | 1.50 | -14.7 | 17.0 |
| g32_1e-3 | sb360_all_t4 | 30.47 | 87.56 | 0.0 | 1.50 | -14.7 | 18.1 |
| g32_1e-3 | range | 25.04 | 72.31 | 0.0 | 0.83 | -13.5 | 18.0 |
| g8_3e-3 | standard | 109.12 | 316.08 | 7258.8 | 1.50 | -14.7 | 8.0 |
| g8_3e-3 | standard_all | 188.48 | 536.32 | 1.3 | 1.50 | -14.7 | 5.2 |
| g8_3e-3 | standard_all_s | 189.12 | 537.84 | 0.8 | 1.50 | -14.7 | 5.2 |
| g8_3e-3 | standard_all_t2 | 238.51 | 668.76 | 0.0 | 1.50 | -14.7 | 4.2 |
| g8_3e-3 | sb360_all_t4 | 150.30 | 432.05 | 0.0 | 1.50 | -14.7 | 6.3 |
| g8_3e-3 | range | 74.99 | 219.94 | 0.0 | 0.00 | -110.2 | 8.3 |

`standard` four mono (4 runs a cell; `standard_all` is the (9, 3) + 1 form, within noise of the
(9, 3) + 4 that ships on four mono):

| channel | mode | failed/s | concealed/s | played with a wrong bit /min | clicks/min | worst peak (dBFS) | segSNR |
|---|---|---:|---:|---:|---:|---:|---:|
| r1e-5 | standard | 0.00 | 0.00 | 63.3 | 2.67 | -23.1 | 6.0 |
| r1e-5 | standard_all | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 6.0 |
| r1e-4 | standard | 0.00 | 0.00 | 654.7 | 10.00 | -22.4 | 6.0 |
| r1e-4 | standard_all | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 6.0 |
| r1e-3 | standard | 0.05 | 0.15 | 6350.7 | 200.33 | -9.6 | 6.0 |
| r1e-3 | standard_all | 0.51 | 1.54 | 0.0 | 0.00 | -45.8 | 6.0 |
| r3e-3 | standard | 2.70 | 8.07 | 18406.7 | 1060.00 | -12.1 | 5.9 |
| r3e-3 | standard_all | 26.48 | 78.95 | 0.0 | 0.00 | -42.8 | 5.5 |
| r1e-2 | standard | 145.63 | 420.49 | 47085.3 | 0.00 | -42.9 | 3.5 |
| r1e-2 | standard_all | 705.29 | 1743.54 | 1.3 | 0.00 | -45.8 | 0.4 |
| g8_1e-4 | standard | 3.41 | 10.16 | 163.3 | 5.66 | -22.6 | 5.9 |
| g8_1e-4 | standard_all | 6.43 | 19.19 | 0.0 | 0.00 | -40.8 | 5.8 |
| g8_1e-3 | standard | 32.49 | 95.96 | 1560.0 | 0.67 | -26.4 | 5.3 |
| g8_1e-3 | standard_all | 63.27 | 185.78 | 0.3 | 0.00 | -180.0 | 4.7 |
| g32_1e-3 | standard | 26.31 | 75.09 | 263.3 | 0.67 | -22.4 | 5.4 |
| g32_1e-3 | standard_all | 32.54 | 93.42 | 0.0 | 0.00 | -30.1 | 5.3 |
| g8_3e-3 | standard | 99.36 | 288.73 | 4458.7 | 0.00 | -30.1 | 4.2 |
| g8_3e-3 | standard_all | 187.29 | 533.53 | 0.7 | 0.00 | -30.1 | 3.0 |

`high_quality` / `max_quality` (8 runs a cell; `_today` = families 11 / 12; `_all` = `--cw
fillall`, the code that ships on these rows; `MX1_all_m1` / `_m2` = `--stereo
sb768rs_m168~A10.9.8.5` / `~A10.9.8.5~B10.8.8.4`, not built):

| channel | mode | failed/s | concealed/s | played with a wrong bit /min | clicks/min | worst peak (dBFS) | segSNR |
|---|---|---:|---:|---:|---:|---:|---:|
| r1e-5 | HQ1_today | 0.00 | 0.00 | 62.7 | 0.33 | -28.3 | 40.5 |
| r1e-5 | HQ1_all | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 40.5 |
| r1e-5 | HQ3_today | 0.00 | 0.00 | 76.0 | 0.33 | -26.4 | 40.5 |
| r1e-5 | HQ3_all | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 40.5 |
| r1e-5 | MX1_today | 0.00 | 0.00 | 194.7 | 0.00 | -32.7 | 44.1 |
| r1e-5 | MX1_all | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 44.1 |
| r1e-5 | MX1_all_m1 | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 44.1 |
| r1e-5 | MX1_all_m2 | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 44.0 |
| r1e-5 | MX2_today | 0.00 | 0.00 | 198.7 | 0.17 | -28.3 | 44.1 |
| r1e-5 | MX2_all | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 44.1 |
| r1e-4 | HQ1_today | 0.01 | 0.02 | 731.3 | 4.33 | -19.0 | 40.5 |
| r1e-4 | HQ1_all | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 40.5 |
| r1e-4 | HQ3_today | 0.00 | 0.00 | 714.7 | 4.33 | -23.2 | 40.5 |
| r1e-4 | HQ3_all | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 40.5 |
| r1e-4 | MX1_today | 0.00 | 0.00 | 1950.0 | 3.83 | -17.0 | 44.0 |
| r1e-4 | MX1_all | 0.01 | 0.02 | 0.0 | 0.00 | -49.8 | 44.1 |
| r1e-4 | MX1_all_m1 | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 44.1 |
| r1e-4 | MX1_all_m2 | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 44.0 |
| r1e-4 | MX2_today | 0.00 | 0.00 | 1959.3 | 4.67 | -22.2 | 44.0 |
| r1e-4 | MX2_all | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 44.1 |
| r1e-3 | HQ1_today | 1.42 | 4.24 | 6972.2 | 40.00 | -10.4 | 38.2 |
| r1e-3 | HQ1_all | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 40.5 |
| r1e-3 | HQ3_today | 0.00 | 0.00 | 7024.0 | 53.00 | -11.7 | 40.4 |
| r1e-3 | HQ3_all | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 40.5 |
| r1e-3 | MX1_today | 0.10 | 0.31 | 18460.7 | 43.67 | -15.7 | 43.1 |
| r1e-3 | MX1_all | 7.20 | 21.60 | 0.3 | 13.17 | -0.7 | 33.0 |
| r1e-3 | MX1_all_m1 | 0.53 | 1.60 | 0.0 | 0.00 | -36.0 | 43.0 |
| r1e-3 | MX1_all_m2 | 0.53 | 1.60 | 0.0 | 0.00 | -36.0 | 43.0 |
| r1e-3 | MX2_today | 0.00 | 0.00 | 18267.3 | 50.50 | -17.8 | 43.3 |
| r1e-3 | MX2_all | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 44.1 |
| r3e-3 | HQ1_today | 31.33 | 93.22 | 19609.7 | 3.17 | -20.6 | 17.4 |
| r3e-3 | HQ1_all | 0.02 | 0.07 | 0.0 | 0.00 | -46.5 | 40.5 |
| r3e-3 | HQ3_today | 0.39 | 1.16 | 20238.7 | 155.50 | -3.5 | 39.5 |
| r3e-3 | HQ3_all | 1.49 | 4.47 | 0.0 | 0.00 | -34.8 | 38.2 |
| r3e-3 | MX1_today | 5.78 | 17.31 | 49372.0 | 77.50 | -13.3 | 33.6 |
| r3e-3 | MX1_all | 126.84 | 368.84 | 0.2 | 0.00 | -180.0 | 7.0 |
| r3e-3 | MX1_all_m1 | 27.24 | 81.19 | 0.0 | 0.00 | -33.7 | 19.3 |
| r3e-3 | MX1_all_m2 | 27.24 | 81.19 | 0.0 | 0.00 | -33.7 | 19.3 |
| r3e-3 | MX2_today | 0.06 | 0.17 | 49669.3 | 181.17 | -9.9 | 42.1 |
| r3e-3 | MX2_all | 1.16 | 3.48 | 0.0 | 0.00 | -33.4 | 41.9 |
| r1e-2 | HQ1_today | 501.95 | 1315.39 | 33355.0 | 0.00 | -180.0 | 1.7 |
| r1e-2 | HQ1_all | 12.24 | 36.58 | 0.0 | 0.00 | -36.3 | 26.7 |
| r1e-2 | HQ3_today | 289.24 | 805.30 | 43650.0 | 1.50 | -11.6 | 3.5 |
| r1e-2 | HQ3_all | 600.70 | 1533.84 | 0.0 | 1.00 | -11.5 | 1.3 |
| r1e-2 | MX1_today | 258.98 | 725.99 | 90228.0 | 0.17 | -30.0 | 3.9 |
| r1e-2 | MX1_all | 1166.27 | 2478.46 | 0.3 | 0.33 | -19.1 | 0.2 |
| r1e-2 | MX1_all_m1 | 718.85 | 1769.61 | 1.0 | 0.00 | -32.6 | 0.8 |
| r1e-2 | MX1_all_m2 | 718.86 | 1769.64 | 0.2 | 0.00 | -32.6 | 0.8 |
| r1e-2 | MX2_today | 93.04 | 272.67 | 108160.0 | 0.67 | -15.2 | 8.7 |
| r1e-2 | MX2_all | 557.36 | 1440.32 | 0.0 | 0.00 | -180.0 | 1.4 |
| g8_1e-4 | HQ1_today | 4.92 | 14.65 | 144.2 | 2.83 | -5.1 | 33.6 |
| g8_1e-4 | HQ1_all | 2.13 | 6.37 | 0.0 | 0.67 | -27.6 | 37.2 |
| g8_1e-4 | HQ3_today | 3.50 | 10.49 | 220.7 | 3.17 | -18.2 | 35.3 |
| g8_1e-4 | HQ3_all | 4.95 | 14.82 | 0.0 | 1.67 | -27.1 | 33.5 |
| g8_1e-4 | MX1_today | 4.07 | 12.16 | 459.5 | 3.00 | -24.4 | 37.1 |
| g8_1e-4 | MX1_all | 8.07 | 24.08 | 0.0 | 0.00 | -33.3 | 31.9 |
| g8_1e-4 | MX1_all_m1 | 6.43 | 19.20 | 0.0 | 0.00 | -33.3 | 33.8 |
| g8_1e-4 | MX1_all_m2 | 6.43 | 19.20 | 0.0 | 0.00 | -33.3 | 33.8 |
| g8_1e-4 | MX2_today | 2.61 | 7.85 | 476.0 | 2.33 | -20.6 | 39.4 |
| g8_1e-4 | MX2_all | 4.83 | 14.49 | 0.0 | 0.00 | -31.4 | 36.0 |
| g8_1e-3 | HQ1_today | 49.79 | 146.51 | 1354.3 | 0.00 | -39.7 | 13.4 |
| g8_1e-3 | HQ1_all | 21.02 | 62.66 | 0.0 | 0.00 | -37.4 | 21.6 |
| g8_1e-3 | HQ3_today | 37.89 | 112.39 | 2025.3 | 0.00 | -34.6 | 15.6 |
| g8_1e-3 | HQ3_all | 51.52 | 152.44 | 0.0 | 0.00 | -34.5 | 13.0 |
| g8_1e-3 | MX1_today | 41.21 | 121.43 | 4228.2 | 0.00 | -37.4 | 15.2 |
| g8_1e-3 | MX1_all | 81.75 | 238.49 | 0.0 | 0.00 | -180.0 | 9.7 |
| g8_1e-3 | MX1_all_m1 | 63.89 | 187.31 | 0.3 | 0.00 | -180.0 | 11.4 |
| g8_1e-3 | MX1_all_m2 | 63.89 | 187.32 | 0.0 | 0.00 | -180.0 | 11.4 |
| g8_1e-3 | MX2_today | 27.84 | 82.85 | 4724.7 | 0.83 | -15.2 | 19.1 |
| g8_1e-3 | MX2_all | 50.21 | 148.50 | 0.0 | 0.67 | -20.5 | 13.3 |
| g32_1e-3 | HQ1_today | 24.84 | 69.66 | 166.7 | 0.50 | -20.9 | 21.1 |
| g32_1e-3 | HQ1_all | 22.41 | 64.66 | 0.0 | 0.00 | -32.9 | 21.5 |
| g32_1e-3 | HQ3_today | 45.42 | 132.50 | 388.7 | 0.00 | -42.8 | 14.3 |
| g32_1e-3 | HQ3_all | 50.28 | 146.64 | 0.0 | 0.00 | -42.8 | 13.4 |
| g32_1e-3 | MX1_today | 27.42 | 78.23 | 655.8 | 1.67 | -11.6 | 20.2 |
| g32_1e-3 | MX1_all | 35.09 | 100.08 | 0.0 | 1.50 | -11.6 | 17.5 |
| g32_1e-3 | MX1_all_m1 | 32.87 | 94.05 | 0.0 | 1.50 | -11.6 | 18.1 |
| g32_1e-3 | MX1_all_m2 | 32.87 | 94.05 | 0.0 | 1.50 | -11.6 | 18.1 |
| g32_1e-3 | MX2_today | 37.86 | 110.69 | 927.3 | 0.17 | -30.0 | 16.1 |
| g32_1e-3 | MX2_all | 48.92 | 142.71 | 0.0 | 0.00 | -52.9 | 13.7 |

One-mix rows with the final code (`STD1_fam7` = `standard_1cw_s --layout stereo`, family 7's bits;
`MX1_ship` equals `MX1_all` above):

| channel | mode | failed/s | concealed/s | played with a wrong bit /min | clicks/min | worst peak (dBFS) | segSNR |
|---|---|---:|---:|---:|---:|---:|---:|
| r1e-5 | STD1_fam7 | 0.00 | 0.00 | 118.7 | 2.33 | -25.1 | 38.0 |
| r1e-5 | MX1_ship | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 44.1 |
| r1e-4 | STD1_fam7 | 0.00 | 0.00 | 1230.0 | 39.67 | -16.3 | 37.9 |
| r1e-4 | MX1_ship | 0.01 | 0.02 | 0.0 | 0.00 | -49.8 | 44.1 |
| r1e-3 | STD1_fam7 | 0.24 | 0.71 | 11736.7 | 428.00 | -8.0 | 37.2 |
| r1e-3 | MX1_ship | 7.20 | 21.60 | 0.3 | 13.17 | -0.7 | 33.0 |
| r3e-3 | STD1_fam7 | 5.30 | 15.90 | 33003.5 | 628.83 | -6.9 | 30.8 |
| r3e-3 | MX1_ship | 126.84 | 368.84 | 0.2 | 0.00 | -180.0 | 7.0 |
| r1e-2 | STD1_fam7 | 124.89 | 363.28 | 78360.8 | 0.00 | -46.6 | 7.1 |
| r1e-2 | MX1_ship | 1166.28 | 2478.46 | 0.2 | 0.33 | -19.1 | 0.2 |
| g8_1e-4 | STD1_fam7 | 2.80 | 8.24 | 258.3 | 14.00 | -16.2 | 34.4 |
| g8_1e-4 | MX1_ship | 8.07 | 24.08 | 0.0 | 0.00 | -33.3 | 31.9 |
| g8_1e-3 | STD1_fam7 | 27.27 | 80.20 | 2440.0 | 3.50 | -17.8 | 18.8 |
| g8_1e-3 | MX1_ship | 81.75 | 238.49 | 0.0 | 0.00 | -180.0 | 9.7 |
| g32_1e-3 | STD1_fam7 | 16.92 | 46.53 | 345.7 | 4.33 | -21.4 | 24.5 |
| g32_1e-3 | MX1_ship | 35.09 | 100.08 | 0.0 | 1.50 | -11.6 | 17.5 |
| r1e-5 | STD1_ship | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 38.0 |
| r1e-5 | HQ1_ship | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 40.5 |
| r1e-4 | STD1_ship | 0.01 | 0.02 | 0.0 | 0.00 | -63.3 | 38.0 |
| r1e-4 | HQ1_ship | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 40.5 |
| r1e-3 | STD1_ship | 1.20 | 3.60 | 0.2 | 0.00 | -36.4 | 36.4 |
| r1e-3 | HQ1_ship | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 40.5 |
| r3e-3 | STD1_ship | 25.45 | 75.86 | 1.3 | 0.17 | -26.3 | 19.1 |
| r3e-3 | HQ1_ship | 0.02 | 0.07 | 0.0 | 0.00 | -46.5 | 40.5 |
| r1e-2 | STD1_ship | 437.33 | 1167.33 | 21.5 | 0.17 | -26.3 | 2.1 |
| r1e-2 | HQ1_ship | 12.24 | 36.58 | 0.0 | 0.00 | -36.3 | 26.7 |
| g8_1e-4 | STD1_ship | 4.29 | 12.78 | 0.7 | 0.00 | -30.8 | 32.6 |
| g8_1e-4 | HQ1_ship | 2.13 | 6.37 | 0.0 | 0.67 | -27.6 | 37.2 |
| g8_1e-3 | STD1_ship | 43.57 | 128.87 | 2.3 | 0.00 | -40.4 | 14.4 |
| g8_1e-3 | HQ1_ship | 21.02 | 62.66 | 0.0 | 0.00 | -37.4 | 21.6 |
| g32_1e-3 | STD1_ship | 19.87 | 55.92 | 0.7 | 0.00 | -35.8 | 22.7 |
| g32_1e-3 | HQ1_ship | 22.41 | 64.66 | 0.0 | 0.00 | -32.9 | 21.5 |

`standard` `[S]` with the final code ((8, 5) + 7 in the `narrow` block; the `STD1_ship` rows
above were its earlier (8, 2) form):

| channel | mode | failed/s | concealed/s | played with a wrong bit /min | clicks/min | worst peak (dBFS) | segSNR |
|---|---|---:|---:|---:|---:|---:|---:|
| r1e-4 | STD1_ship2 | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 38.0 |
| r1e-3 | STD1_ship2 | 0.00 | 0.00 | 0.0 | 0.00 | -180.0 | 38.0 |
| r3e-3 | STD1_ship2 | 0.06 | 0.17 | 0.0 | 0.00 | -40.1 | 37.9 |
| r1e-2 | STD1_ship2 | 26.19 | 78.09 | 0.0 | 0.00 | -39.3 | 18.9 |
| g8_1e-4 | STD1_ship2 | 2.53 | 7.48 | 0.0 | 0.00 | -34.7 | 34.6 |
| g8_1e-3 | STD1_ship2 | 24.53 | 72.70 | 0.0 | 0.00 | -34.6 | 19.6 |

## 9. Reproducing

```sh
cargo build --release -p osrf-codec-lab --target aarch64-apple-darwin
B=target/aarch64-apple-darwin/release/codec-lab
# family 7's bits (lab) against what ships now
$B link ~/Documents/codec_listen/frontier_ref.wav --mode standard_1cw_s --pack --ber 1e-4 --seed 1 --clicks
$B link ~/Documents/codec_listen/frontier_ref.wav --mode standard --pack --ber 1e-4 --seed 1 --clicks
# the lab variants
$B link … --mode standard_all | standard_all_s | standard_all_t2
$B link … --mode standard_all --stereo 'sb372hf_a~A8.5.3.0' --cw budget37
# clean codec quality
LAB_BANDS=1 LAB_ONLY=sb372hf_a_fx,sb372hf_a~A8.5.3.0_fx $B report ~/Documents/codec_listen/frontier_ref.wav
# codes and fits
cargo test -p osrf-link-mode --features lab --target aarch64-apple-darwin -- --nocapture detect_all_codes
# the decoders against the reference
cargo test --release -p osrf-fec --target aarch64-apple-darwin -- code_matches_reference chien_loops_agree
# CPU: needs unicorn, capstone, pyelftools, numpy
sh tools/link_m7count/build.sh m7 /tmp/lc && python3 tools/link_m7count/linkcount.py /tmp/lc/thumbv7em-none-eabihf/release/linkcount --modes high_quality --layouts 4
```

The matrix driver and table parser were scratch scripts; each row is the `codec-lab link` line
above with its mode, layout, channel, track and seed.
