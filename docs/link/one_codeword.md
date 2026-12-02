# One BCH codeword per block ("option 1")

Branch `one-codeword` (from `private/next` 388627fa), 2026-10-15.  Jacob: "Might as well test
option 1 though.  We can use it if performance is better or indistinguishable."  Option 1 is
one BCH codeword over every mix's protected bits instead of one per mix.

Tags: **[verified: host sim]** = a host run on these branches shows it; **[emulated]** = the
emulated-M7 instruction counter (`tools/link_m7count`), an in-order cost model, not a board;
**[computed]** = arithmetic from the format; **[unverified]** = not run.  **Nothing here ran on
a radio or a board.**

## 0. Answer

**Adopt it for `standard` and `clear`, in the "same parity" form (one BCH(m 8, t 3) and 4
detection bits, 28 parity bits as today), once `bch-fast` is merged.**  It is better on every
loss measure in every channel tried (for these two modes), never worse, and with `bch-fast`'s decoder it is cheaper on
the CPU than today on both ends, mean and worst case.  `range` and `direct` gain a lot more from
one codeword *in the bits the 1 Mb/s block already leaves free* ("fill"), which goes beyond
option 1 (more parity, not only regrouped); that is prepared as a separate commit.

| `standard`, two stereo mixes, BER 3e-3 | today (2 x BCH(7, 2)) | one codeword, same parity | change |
|---|---:|---:|---|
| failed blocks a second (codec-lab, 4 tracks x 2 seeds) | 13.2 | 5.1 | -61 % |
| blocks passed with a wrong protected bit (a minute) | 0.33 | 0.00 | |
| segSNR through the loss (dB) | 27.8 | 32.8 | +5.0 |
| pack check, emulated M7 model cycles, mean (worst) | 8 623 (14 317) | 8 047 (11 162) with `bch-fast` | cheaper |
| bits on air | 978 kb/s | 978 kb/s | same |

- **Loss:** one codeword fails fewer blocks than today on random errors (1e-3: 0.6 -> 0.1/s,
  3e-3: 13.2 -> 5.1, 1e-2: 303 -> 262 on two stereo; four mono 9.0 -> 0.1, 74.5 -> 4.0,
  647 -> 218) and on Gilbert-Elliott bursts (8-bit bursts at 1e-3: 72.5 -> 54.5; 32-bit:
  44.2 -> 40.6), and the same on whole-block fades **[verified: host sim]**.  The four-mono
  layout gains most (four BCH(7, 1) today).  The runtime simulation (`sim_pack`, Teensy pack
  costs) agrees: 481 -> 210 failed blocks at 3e-3 on one branch, 361 -> 123 on two
  **[verified: host sim]**.
- **Wrong blocks:** today's short (7, 2) / (7, 1) codes miscorrect often; the tag catches 255
  of 256, and the rest play as good audio (a full-scale click was seen in one such run).  At
  1e-2 today lets ~16 a minute through on two stereo and ~56 on four mono; one codeword with 4
  detection bits ~0.2 **[verified: host sim; counted at the check, before the re-arm]**.
- **Audio:** masked NMR (PEAQ-style proxy) through the loss is as good or better wherever
  blocks are lost (two stereo, 3e-3: -12.2 / -8.0 dB -> -13.7 / -10.0, frontier / winter
  circle); identical on fades **[verified: host sim]**.  Nothing changes when no block is lost:
  same codecs, same bits.
- **CPU:** with `osrf_fec::Bch` as it is on `next`, the one BCH(m 8, t 3) is cheaper on clean
  and lightly hit blocks but its worst case is ~2.3x today's (33k against 14k model cycles at
  1e-2): `Bch`'s general t = 3 path.  On `bch-fast`'s `WideBch` (with tables) it is cheaper than
  today everywhere: check worst 12.1k against 14.7k, `pack_block` 14.9k against 18.9k
  **[emulated]**.  So: adopt **after** `bch-fast`.
- **Cost of adopting:** a new link-profile family for each mode (`standard` 5 -> 7, `clear` 4 ->
  8; air format unchanged, no beacon bump); **rack and every pack update together**: an old
  pack mutes ("Unsupported 0700") on the new rack and a new pack on the old one (MP6).  Plus the
  C port's and the FPGA's BCH (section 7).

## 1. What was built

| branch | what | pushed |
|---|---|---|
| `one-codeword` | the lab variants (no shipping id or bit changes), the tools, the tests, this file | `private` |
| `one-codeword-2m` | `air-2m-quad` with `one-codeword` merged: the variants on four stereo / eight mono | `private` |
| `one-codeword-ship` | PROPOSED, not merged: the shipping form, on `one-codeword` + `bch-fast` | `private` |

On `one-codeword`:

- `osrf_link_mode`: `LinkMode::one_codeword: Option<OneCodeword>` (`None` for every shipping
  mode) with `Lean` (the most t whose m·t fits the per-mix codes' parity total; the rest unsent),
  `Same` (that code and the rest as detection parity: the same total), `Plus(n)` (n more bits)
  and `Fill` (every bit the 1 Mb/s block leaves free, never less than the per-mix total).  The
  field is the smallest m (7..=10) whose code is long enough.  `lab::ALL`: `standard_1cw`,
  `_1cw_s`, `_1cw_t4`, `clear_1cw`, `_s`, `range_1cw`, `_s`, `_f`, `direct_1cw`, `_s`, `_f`,
  families and local ids 0x81-0x8C, profiles `profiles::LAB_REGISTRY`, seen by `by_name_any`,
  `profiles::by_id` / `find` only with the new `lab` feature.
- `osrf_audio` (`one.rs`, feature `one-codeword`): the plan (detection and BCH parity where the
  mixes' parity was), `check_block`, `correct_block[_beside]`, the pairing score (Chase distance
  over the one codeword), the transmitter.  Without the feature a one-codeword plan is refused
  and `BlockPlan` does not carry the field: the Teensy 4.1 audio image against `next`: .text 16
  bytes smaller, .rodata +24, .data equal; Pico 2: .text equal, .rodata +24, .data -16
  **[verified: built, not flashed]**.
- Tests (`cargo test -p osrf-audio -p osrf-link-mode`): every bit of every lab plan placed once;
  t errors anywhere in the codeword corrected for every mix of every layout; t + 1 caught (by
  the code, the detection bits or the tag); a one-mix layout's blocks bit-identical to the base
  mode's; pairing plays a good copy whenever one exists **[verified: host test]**.  The
  shipping profiles' air digests (`air_golden`) are unchanged.
- `codec-lab link`: `--ge L` (Gilbert-Elliott bit bursts of mean length L, half the bits in a
  burst flipped, at the mean `--ber`) and a `wrong` column (copies whose check passed with a
  descriptor, resync or protected bit not the one sent).
- `runtime/audio` `sim_pack::pack_runtime_one_codeword` (ignored by default).
- `tools/link_m7count`: `pack_block`, `check_block` and `check_pair` counted on an emulated M7 /
  M33 (`m7count.py` vendored from `pcm-cost`).

The codeword's bit order: descriptor (8), tag (8), then mix by mix its protected bits group by
group and its resync field (the tag input's order), then the detection parity, then the BCH
parity.  Block: `desc │ resync fields │ g0 … g3 (group-major, as today) │ detect │ BCH │ tag`.
`CheckOut::corrected_mine` is the whole codeword's count in these plans (there is no per-mix
split), and the bench ring `CORRECTIONS` is not filled for them.

## 2. The codes [computed: `osrf_link_mode` test `one_codeword_codes`]

| mode | layout | data bits | today's parity | one codeword | block bits (today) | Si4463 block |
|---|---|---:|---:|---|---:|---|
| `standard` | 2 stereo | 138 | 2 x 14 = 28 | lean BCH(8, 3) = 24; same + 4 detect = 28; t4 = 32 | 322 / 326 / 330 (326) | fits / fits / **no** |
| `standard` | 4 mono | 128 | 4 x 7 = 28 | the same three | 320 / 324 / 328 (324) | fits / fits / **no** |
| `clear` | 2 stereo | 146 | 28 | BCH(8, 3); same + 4 | 322 / 326 (326) | fits |
| `clear` | 4 mono | 128 | 28 | as `standard` (same mono codec) | | |
| `range` | 2 stereo | 232 | 2 x 24 = 48 | lean BCH(9, 5) = 45; same + 3; **fill BCH(9, 7) + 8 = 71** | 301 / 304 / 327 (304) | fits |
| `range` | 4 mono | 240 | 4 x 14 = 56 | lean BCH(9, 6) = 54; same + 2; **fill BCH(9, 7) = 63** | 318 / 320 / 327 (320) | fits |
| `direct` | 2 stereo | 272 | 2 x 8 = 16 | lean BCH(9, 1) = 9; same + 7; **fill BCH(9, 3) + 4 = 31** | 305 / 312 / 327 (312) | fits |
| `direct` | 4 mono | 272 | 4 x 7 = 28 | lean BCH(9, 3) = 27; same + 1; **fill BCH(9, 3) + 4 = 31** | 323 / 324 / 327 (324) | fits |
| all | 1 stereo / 1 mono | | | the per-mix code (one codeword either way) | unchanged | |

Block bits include the 24-bit header; the 38-byte Si4463 payload holds 303 plan bits plus the
in-band control bit (327 with the header).  `standard`'s t4 (4 more bits)
needs 330 / 328: **it does not fit the Si4463 block** with the control bit; it is in the
comparison only.  On the ~2 Mb/s layouts (`one-codeword-2m`): four stereo 264 data bits, eight
mono 240; one BCH(9, 6) = 54 (lean) or + 2 detect = 56 (same) against 4 x 14 or 8 x 7 = 56;
`standard_1cw_p36` spends 36 of the 39 / 47 spare bits as well: BCH(9, 10) = 90.

## 3. Loss: `codec-lab link` [verified: host sim]

`codec-lab link <track>_ref.wav --mode M --layout L --pack --seed S` with `--ber`, `--ber --ge
L` or `--loss 0.01 --burst 4`: the pack path (fixed-point codec, decode job, the shipping mute
concealment), 45 s a run, mix 0, the sim PHY, one branch.  `standard`: four reference tracks
(frontier, winter circle, creation, bowspirit) x seeds 1, 2; the others: frontier and winter
circle x 1, 2; means.  failed = (uncorrectable + bad tag) a second; lost = failed + re-armed +
lost a second (every failure also conceals the next block); wrong = copies whose check passed
with a wrong protected bit, a minute; seg = segSNR (dB) of the output through it all.

**`standard`, two stereo** (failed / lost / wrong / seg):

| channel | today | `_1cw` (lean, 24) | `_1cw_s` (same, 28) | `_1cw_t4` (32, does not fit) |
|---|---|---|---|---|
| BER 1e-3 | 0.6 / 1.2 / 0.00 / 37.0 | 0.1 / 0.2 / 0.00 / 37.4 | 0.1 / 0.3 / 0.00 / 37.4 | 0.0 / 0.0 / 0.00 / 37.5 |
| BER 3e-3 | 13.2 / 26.3 / 0.33 / 27.8 | 4.7 / 9.3 / 0.00 / 33.0 | 5.1 / 10.1 / 0.00 / 32.8 | 0.5 / 1.1 / 0.00 / 36.3 |
| BER 1e-2 | 303 / 576 / 15.7 / 4.9 | 244 / 467 / 1.50 / 5.8 | 262 / 501 / 0.17 / 5.5 | 86 / 170 / 0.17 / 11.9 |
| bursts ~8 bits, 1e-3 | 72.5 / 142 / 3.17 / 13.6 | 53.3 / 105 / 0.83 / 16.1 | 54.5 / 107 / 0.17 / 16.0 | 40.4 / 80.0 / 0.00 / 18.8 |
| bursts ~32 bits, 1e-3 | 44.2 / 83.9 / 1.00 / 18.7 | 40.1 / 76.6 / 0.50 / 19.5 | 40.6 / 77.2 / 0.00 / 19.4 | 37.3 / 71.4 / 0.00 / 20.0 |
| bursts ~8 bits, 3e-3 | 215 / 411 / 9.00 / 6.5 | 160 / 310 / 1.33 / 8.0 | 164 / 316 / 0.17 / 8.0 | 124 / 242 / 0.00 / 9.6 |
| bursts ~32 bits, 3e-3 | 130 / 244 / 3.33 / 9.8 | 119 / 224 / 0.67 / 10.3 | 121 / 227 / 0.00 / 10.2 | 110 / 209 / 0.00 / 10.8 |
| fades 1 %, 4 blocks | 0 / 115.6 / 0 / 19.9 | the same | the same | the same |

**`standard`, four mono:**

| channel | today | `_1cw` | `_1cw_s` | `_1cw_t4` |
|---|---|---|---|---|
| BER 1e-3 | 9.0 / 18.1 / 1.00 / 30.2 | 0.0 / 0.0 / 0.00 / 37.9 | 0.1 / 0.2 / 0.00 / 37.9 | 0.0 / 0.0 / 0.00 / 37.9 |
| BER 3e-3 | 74.5 / 147 / 7.50 / 11.7 | 3.7 / 7.4 / 0.00 / 31.9 | 4.0 / 8.1 / 0.00 / 31.6 | 0.4 / 0.7 / 0.00 / 34.7 |
| BER 1e-2 | 647 / 1154 / 56.0 / 1.3 | 201 / 389 / 2.50 / 5.3 | 218 / 421 / 0.17 / 4.9 | 69 / 137 / 0.00 / 11.0 |
| bursts ~8 bits, 1e-3 | 105 / 205 / 8.00 / 9.5 | 48.2 / 94.6 / 0.83 / 16.0 | 48.7 / 96.0 / 0.00 / 15.9 | 31.7 / 62.6 / 0.00 / 20.1 |
| bursts ~32 bits, 1e-3 | 49.4 / 93.8 / 1.50 / 16.4 | 39.3 / 74.1 / 0.33 / 18.8 | 39.5 / 75.2 / 0.00 / 18.6 | 35.3 / 67.1 / 0.00 / 19.8 |
| bursts ~8 bits, 3e-3 | 303 / 572 / 21.7 / 3.9 | 146 / 282 / 2.00 / 7.4 | 149 / 289 / 0.00 / 7.2 | 100 / 195 / 0.17 / 9.7 |
| bursts ~32 bits, 3e-3 | 146 / 273 / 6.33 / 7.8 | 116 / 216 / 0.33 / 9.3 | 117 / 221 / 0.17 / 9.1 | 105 / 197 / 0.00 / 10.0 |
| fades 1 %, 4 blocks | 0 / 115.6 / 0 / 19.1 | the same | the same | the same |

**`clear`** behaves as `standard` (two stereo failed/s today -> `_1cw_s`: 0.6 -> 0.1, 14.9 ->
6.0, 338 -> 297; bursts ~8 bits at 1e-3 75.9 -> 57.0; wrong at 1e-2 16.3 -> 0.33 a minute); its
four-mono layout is `standard`'s bits under another id.

**`range`** (failed/s; wrong/min in brackets where not 0):

| channel | two stereo: today / `_1cw` / `_1cw_s` / `_1cw_f` | four mono: today / `_1cw` / `_1cw_s` / `_1cw_f` |
|---|---|---|
| BER 3e-3 | 5.5 / 0.7 / 0.7 / 0.0 | 17.6 (2.0) / 0.1 / 0.1 / 0.0 |
| BER 1e-2 | 311 (2.0) / 186 / 194 / 35.9 | 439 (23.7) / 90.6 / 93.4 / 35.9 |
| bursts ~8, 1e-3 | 81.6 / 53.5 / 54.1 / 35.7 | 110 (4.3) / 44.3 / 44.7 / 35.7 |
| bursts ~32, 3e-3 | 131 (0.3) / 116 / 117 / 111 | 148 (3.0) / 115 / 116 / 111 |

**`direct`** (failed/s; wrong/min in brackets):

| channel | two stereo: today / `_1cw` / `_1cw_s` / `_1cw_f` | four mono: today / `_1cw` / `_1cw_s` / `_1cw_f` |
|---|---|---|
| BER 1e-3 | 55.3 (6.7) / **97.1 (9.3)** / **102 (0.3)** / 0.8 | 30.9 (5.3) / 0.8 / 0.8 / 0.8 |
| BER 3e-3 | 404 (64) / **617 (76)** / **642 (1.7)** / 40.9 | 248 (40) / 39.2 / 39.7 / 40.9 |
| BER 1e-2 | 1996 (252) / 2311 (290) / 2351 (6.3) / 1078 (1.3) | 1597 (231) / 1051 (10) / 1058 (5.3) / 1078 (1.0) |
| bursts ~8, 1e-3 | 147 (20) / 145 (16) / 149 / 95.8 | 151 (19) / 94.6 (1.0) / 94.9 (0.3) / 95.8 |

- `direct` on two stereo is the one case where option 1 proper is **worse**: its per-mix code is
  t = 1 per mix, and one t = 1 code over both mixes corrects half as much.  The fill variant
  (BCH(9, 3) in the 15 bits `direct`'s block leaves free) fixes that and more: 55 -> 0.8 failed
  blocks a second at 1e-3.
- Today's `direct` passes a wrong block ~7 times a minute at 1e-3 (one-error codes miscorrect a
  two-error pattern more often than not, and 1 in 256 of those pass the tag).  Independent of
  option 1, this is worth knowing.
- Fades (whole blocks lost) cost every variant of every mode exactly the same (identical
  outputs) **[verified: host sim]**.

**~2 Mb/s layouts** (`one-codeword-2m`, `standard` codecs; failed / lost / wrong / seg):

| channel | four stereo: today | `_1cw` (54) | `_1cw_s` (56) | `_1cw_p36` (90) |
|---|---|---|---|---|
| BER 1e-3 | 1.0 / 2.0 / 0.17 / 36.6 | 0.0 / 0.0 / 0 / 37.5 | 0.0 / 0.0 / 0 / 37.5 | 0.0 / 0.0 / 0 / 37.5 |
| BER 3e-3 | 22.4 / 44.7 / 1.17 / 23.7 | 0.1 / 0.2 / 0 / 36.6 | 0.1 / 0.3 / 0 / 36.6 | 0.0 / 0.0 / 0 / 36.8 |
| BER 1e-2 | 527 / 960 / 24.0 / 2.8 | 129 / 252 / 0 / 9.2 | 133 / 259 / 0 / 9.0 | 3.1 / 6.2 / 0 / 32.5 |
| bursts ~8, 1e-3 | 138 / 269 / 8.33 / 8.9 | 37.7 / 74.7 / 0 / 19.3 | 37.9 / 75.2 / 0 / 19.3 | 10.6 / 21.1 / 0 / 29.9 |
| bursts ~32, 3e-3 | 237 / 445 / 6.50 / 6.2 | 159 / 302 / 0 / 8.2 | 159 / 303 / 0 / 8.2 | 110 / 211 / 0 / 10.6 |

| channel | eight mono: today | `_1cw` | `_1cw_s` | `_1cw_p36` |
|---|---|---|---|---|
| BER 1e-3 | 16.1 / 32.1 / 1.67 / 26.1 | 0.0 / 0.0 / 0 / 37.9 | 0.0 / 0.0 / 0 / 37.9 | 0.0 / 0.0 / 0 / 37.9 |
| BER 3e-3 | 132 / 258 / 14.0 / 7.8 | 0.1 / 0.3 / 0 / 34.8 | 0.1 / 0.3 / 0 / 34.8 | 0.0 / 0.0 / 0 / 35.0 |
| BER 1e-2 | 1065 / 1752 / 86.7 / 0.4 | 88.4 / 174 / 0 / 9.5 | 91.1 / 179 / 0 / 9.3 | 1.9 / 3.8 / 0 / 25.6 |
| bursts ~8, 1e-3 | 193 / 371 / 12.5 / 6.0 | 25.3 / 50.2 / 0 / 22.3 | 25.6 / 50.8 / 0 / 22.2 | 7.5 / 15.0 / 0 / 31.9 |

On the ~2 Mb/s layouts the gain is large: the per-mix codes stay (7, 2) / (7, 1) while the one
codeword is m 9, t 6.  `air_2m_quad.md` §7's open question 1 ("block failures grow with mixes
a block") goes away with one codeword at no extra bits; `_p36` shows what 36 of the spare bits
add.

## 4. Audio quality through the loss [verified: host sim]

Masked NMR (`masked_nmr.py` from branch `codec-quality`: PEAQ-style FFT model, NMRtot in dB,
lower is better; ADF = % of frames whose worst band is over 1.5 dB) of the `standard` runs
above, seed 1, frontier / winter circle, against the input (mono sum for four mono):

| channel | two stereo: today | `_1cw` | `_1cw_s` | `_1cw_t4` |
|---|---|---|---|---|
| BER 1e-3 | -17.8 / -13.3 (0/8 %) | -18.0 / -13.6 (0/7) | -18.0 / -13.6 (0/7) | -18.0 / -13.7 (0/7) |
| BER 3e-3 | -12.2 / -8.0 (4/35) | -13.7 / -10.1 (3/24) | -13.7 / -10.0 (3/25) | -14.8 / -11.5 (2/20) |
| BER 1e-2 | -2.9 / 1.7 (79/99) | -3.4 / 0.9 (71/98) | -3.2 / **11.4** (74/99) | -5.9 / -1.7 (42/87) |
| bursts ~8, 1e-3 | -8.3 / -3.2 (13/72) | -9.4 / -4.3 (8/61) | -9.4 / -4.2 (9/61) | -10.2 / -5.2 (7/52) |
| bursts ~8, 3e-3 | -4.5 / 0.2 (47/97) | -5.3 / -0.6 (35/93) | -5.3 / -0.6 (35/93) | -6.3 / -1.4 (23/89) |
| fades | -10.3 / -5.8 (8/44) | the same | the same | the same |

| channel | four mono: today | `_1cw` | `_1cw_s` | `_1cw_t4` |
|---|---|---|---|---|
| BER 1e-3 | -11.9 / -9.1 (10/31) | -13.9 / -11.9 (8/21) | -14.0 / -12.1 (7/21) | -14.0 / -12.2 (7/21) |
| BER 3e-3 | -4.5 / -1.5 (62/81) | -7.4 / -6.9 (41/46) | -8.0 / -7.0 (41/46) | -8.3 / -7.6 (39/43) |
| bursts ~8, 1e-3 | -5.3 / -0.9 (42/84) | -8.0 / -3.8 (22/63) | -8.0 / -4.0 (20/62) | -9.4 / -5.6 (13/50) |

The one bad cell (two stereo, 1e-2, winter circle, `_1cw_s`: +11.4 dB) is one block that passed
its check with wrong protected bits (the run's `wrong` count is 1) and decoded to a full-scale
burst at 30.9 s; NMRtot is a mean of ratios, so one burst dominates it.  The same run today
passed 15 such blocks.  At 1e-2 every variant is unlistenable (segSNR ~5 dB).  ~2 Mb/s layouts
(four stereo, BER 3e-3: -11.0 / -6.6 today -> -14.7 / -11.7 one codeword; eight mono -2.8 / 0.4
-> -7.9 / -7.3) are in the run logs.

## 5. The runtime simulations [verified: host sim]

`sim_pack::pack_runtime_one_codeword` (`cargo test --release -p osrf-audio-runtime
pack_runtime_one_codeword -- --ignored --nocapture`): the Teensy pack's estimated costs
(`rt1062_core0_estimate(600)`), checks on the decoder core, two-stereo blocks, 40 s with bit
errors from 21 s, and the bench's fades on both radios.  The check is charged the same for every
variant.  "failed" = the receiver's gated blocks; "DAC" = blocks the output concealed.

| scenario | `standard` failed / DAC | `_1cw` | `_1cw_s` | `direct` | `direct_1cw` | `direct_1cw_f` |
|---|---|---|---|---|---|---|
| one branch, 1e-3 | 15 / 62 | 3 / 61 | 3 / 61 | 2079 / 73 | 3599 / 74 | 31 / 62 |
| one branch, 3e-3 | 481 / 70 | 180 / 68 | 210 / 70 | 14324 / 147 | 20940 / 240 | 1582 / 80 |
| one branch, 1e-2 | 11209 / 154 | 8868 / 142 | 9591 / 147 | 50601 / 2061 | 53950 / 2812 | 33782 / 616 |
| two branches, 1e-3 | 15 / 61 | 3 / 60 | 3 / 60 | 1331 / 68 | 2218 / 66 | 23 / 64 |
| two branches, 3e-3 | 361 / 64 | 97 / 65 | 123 / 65 | 9908 / 100 | 14662 / 116 | 1043 / 69 |
| two branches, 1e-2 | 8359 / 98 | 6684 / 94 | 7157 / 96 | 44934 / 439 | 50357 / 617 | 25566 / 198 |
| fades on both radios | 1 / 37262 | 1 / 37262 | 1 / 37262 | 1 / 57997 | 1 / 57997 | 1 / 57997 |

Air to play (1st-99th percentile) is within ~20 us of the per-mix mode's in every row, or
earlier (`direct_1cw_f` under errors); no resyncs or skips anywhere.  Diversity pairing (two branches) works on one codeword as on several.

`sim_quad::the_2m_layouts_one_codeword` on `one-codeword-2m` (the whole runtime: `TxPump`,
in-band beacon, stream PHY, `RxRadio`, `RxAudio`; 10.5 s, first and last mix): four stereo at
3e-3 21.2 / 20.8 failed blocks a second today -> 0.1 / 0.0 (`_1cw`), 1e-2 464 / 522 -> 115 / 124
(`_1cw`), 2.9 / 4.2 (`_p36`); eight mono 3e-3 125 / 131 -> 0.0 / 0.0, 1e-2 947 / 1048 -> 84 / 85
(`_1cw`), 1.1 / 1.0 (`_p36`); the 1 Mb/s baselines rerun at the same numbers as
`air_2m_quad.md` §4 (two stereo 3e-3 12.5 / 13.1 -> 3.6 / 4.0).

## 6. CPU [emulated]

`tools/link_m7count` (`linkcount.py`): the block paths built for the M7 with the bench image's
profile and run in unicorn; model cycles from `m7count.py`'s in-order M7 model (calibrated on the
codec encoder only, no dual issue, single-cycle memory: an estimate, not a board).  Random group
bits, ChaCha20-Poly1305 key, 300 blocks, mean (worst).  `pack_block` = the rack's descriptor,
groups, tag, BCH parity and keystream; `check` = `check_block` on the unmasked block (every
codeword, then the tag) at each BER over the whole block; `pair` = `check_pair` on two copies
with independent errors.  "today" = `next`'s `osrf_fec`; "ship" = `one-codeword-ship`
(`bch-fast` merged, BCH(8, 3) and the m 9 codes on `WideBch` with tables).

**`standard`, two stereo** (model cycles a block):

| | `pack_block` | check clean | check 1e-3 | check 3e-3 | check 1e-2 | pair 1e-2 |
|---|---:|---:|---:|---:|---:|---:|
| today, 2 x (7, 2) | 18 880 | 7 366 | 7 849 (14 162) | 8 623 (14 317) | 10 278 (14 690) | 25 481 (34 341) |
| today + `bch-fast`, 2 x (7, 2) | 18 927 | 7 393 | 7 813 (13 400) | 8 487 (13 543) | 9 908 (13 975) | 24 735 (32 991) |
| `_1cw_s` on today's `Bch` | 18 432 | 7 409 | 7 978 (32 089) | 8 861 (32 110) | 14 230 (32 146) | 37 249 (75 989) |
| **ship: `_1cw_s` on `WideBch`** | **14 911** | **7 094** | **7 475 (10 657)** | **8 047 (11 162)** | **9 080 (12 109)** | **25 854 (33 645)** |
| ship, lean (`_1cw`) | 14 382 | 6 574 | 6 946 (10 089) | 7 482 (10 597) | 8 552 (11 540) | 24 759 (32 511) |

**`standard`, four mono:**

| | `pack_block` | check clean | check 1e-3 | check 3e-3 | check 1e-2 | pair 1e-2 |
|---|---:|---:|---:|---:|---:|---:|
| today, 4 x (7, 1) | 24 112 | 12 012 | 12 404 (17 877) | 13 079 (20 768) | 14 432 (23 705) | 37 606 (57 723) |
| `_1cw_s` on today's `Bch` | 22 011 | 8 613 | 9 254 (32 657) | 10 313 (32 754) | 15 543 (32 785) | 41 796 (82 481) |
| **ship: `_1cw_s` on `WideBch`** | **18 685** | **8 285** | **8 748 (12 522)** | **9 454 (12 606)** | **10 983 (13 558)** | **33 686 (42 867)** |

`clear` is within ~1 % of `standard` in every cell (ship two stereo: 14 945; 7 128; 1e-2 9 135
(12 248)).  At the RT1062's 600 MHz 1 000 model cycles are ~1.7 us; the ship form's worst check
at 1e-2 is ~20 us against ~24 us today.  On today's `Bch` the one t = 3 codeword's worst case
(~32k) is `Bch`'s general Berlekamp-Massey + Chien path, ~2.2x today's (7, 2) worst; that is why
the shipping form waits for `bch-fast`.  The detection bits cost ~500 cycles a block on each end
(`_1cw_s` against lean).  The M33 build counted within ~1.5 % of the M7 on the rows run there
(`standard` today and `_1cw`/`_s` on `Bch`), with the same (M7) cost model.

**`range` and `direct` with `Fill` (commit 3):**

| | `pack_block` | check clean | check 1e-3 | check 3e-3 | check 1e-2 | pair 1e-2 |
|---|---:|---:|---:|---:|---:|---:|
| `range` two stereo today, 2 x (8, 3) | 20 150 | 7 695 | 8 697 (16 781) | 10 599 (24 035) | 18 101 (54 249) | 42 541 (91 337) |
| `range` two stereo ship, (9, 7) + 8 | 14 844 | 7 701 | 9 056 (22 112) | 11 778 (34 258) | 22 473 (62 232) | 58 155 (103 465) |
| `range` four mono today, 4 x (7, 2) | 27 045 | 10 700 | 11 469 (19 834) | 13 019 (20 122) | 15 760 (23 764) | 39 024 (53 894) |
| `range` four mono ship, (9, 7) | 18 616 | 8 801 | 10 394 (26 126) | 13 474 (33 114) | 24 384 (63 024) | 66 934 (110 455) |
| `direct` two stereo today, 2 x (8, 1) | 20 006 | 7 305 | 8 082 (13 566) | 9 029 (13 584) | 9 341 (13 571) | 19 822 (33 745) |
| `direct` two stereo ship, (9, 3) + 4 | 13 749 | 7 660 | 8 536 (21 262) | 10 552 (24 812) | 17 530 (28 523) | 41 024 (55 054) |
| `direct` four mono today, 4 x (7, 1) | 26 666 | 14 694 | 15 629 (22 061) | 17 018 (25 718) | 19 123 (29 445) | 41 711 (71 727) |
| `direct` four mono ship, (9, 3) + 4 | 18 248 | 9 402 | 10 476 (22 477) | 12 756 (27 952) | 19 790 (31 848) | 47 518 (65 219) |

The rack is cheaper in every case (one encode).  The pack pays more for these two where errors
are many: `direct` two stereo's worst check at 1e-2 is 2.1x today's (28.5k against 13.6k, ~48
against ~23 us at 600 MHz), `range` four mono's 2.7x (63k against 24k); at 1e-3, where they
matter, +2-57 % on the worst block.  More parity costs more decoding; that is the price of
commit 3's loss figures, and the reason it is a separate commit.

**~2 Mb/s layouts** (`one-codeword-2m` + `bch-fast`, scratch merge; `standard` codecs): four
stereo `pack_block` 35 008 today -> 25 705 (`_1cw`); check clean 11 752 -> 9 882, 1e-3 12 569
(17 562) -> 11 489 (22 548), 1e-2 16 630 (24 358) -> 27 847 (56 022); `_p36` 1e-2 34 638
(79 633).  Eight mono: clean 21 663 -> 12 864, 1e-3 22 219 (27 748) -> 15 016 (29 927), 1e-2
22 546 (33 816) -> 29 904 (57 577).  One m 9, t 6 decoder against four or eight t <= 2 ones:
cheaper when clean or lightly hit, up to ~2.3x worst at 1e-2.

## 7. The shipping form and what it costs (branch `one-codeword-ship`, PROPOSED)

`one-codeword-ship` = `one-codeword` + `private/bch-fast` (54c597ad; merges cleanly) + three
commits, **not merged anywhere**:

1. `osrf-audio`: the one-codeword block always built; a code with tables (`standard` / `clear`'s
   BCH(8, 3); `range` / `direct`'s (9, 7), (9, 3)) runs on `WideBch`, the tables in RAM with
   `ram-code`.  The `one-codeword` feature now only adds the lab variants.
2. `standard` and `clear`: one BCH(8, 3) + 4 detection bits (`Same`), families 7 and 8
   (`0x0700`-`0x0703`, `0x0800`-`0x0803`), families 5 and 4 retired; golden digests; MP11 in
   `mode_profile_id.md`.  Same 978 / 972 kb/s, same 38-byte block.
3. Separate, take it or leave it: `range` and `direct` with `Fill`, families 9 and 10, families
   3 and 2 retired: 981 kb/s (327 bits with the header) on every multi-mix layout.

Tests on that branch: `osrf-link-mode`, `osrf-audio` (with `air_golden`), `osrf-audio-runtime`
(46 passed, 8 ignored), `osrf-control`, `osrf-ui`, `osrf-stream`, `osrf-phy-api` pass
**[verified: host test]**; the Teensy 4.1 and Pico 2 audio images build **[verified: built, not
flashed]**.

**What it costs:**

- **Compatibility:** every pack and the rack must be updated together.  The profile ids change
  (air format 3 is unchanged, no beacon version bump); an old pack sees `0x0700` (or `0x0800`,
  `0x0900`, `0x0A00`), lacks it, mutes and shows "Unsupported" (MP6); a new pack meets an old
  rack's `0x0500` the same way.  Neither plays the other's audio **[computed from the
  tables]**.  Local mode ids (stored settings, menu indices) do not change.
- **Image size:** Teensy 4.1 audio image .text +17.4 KB, .rodata +47 KB (three `WideBch` code
  tables of ~10 KB, decoder code); Pico 2 .text +3.5 KB, .rodata +16.5 KB, .data (RAM) +31 KB
  (the tables in RAM).  Both link **[verified: built]**.  The Teensy pack's *debug* image's
  ITCM was already tight (`pcm` overflowed it); not checked.
- **CPU on the boards:** the counts in section 6 assume single-cycle memory for the tables.
  On the Teensy, `teensy4-bsp` puts `.rodata` in OCRAM with the caches off
  (`imxrt_ocram_uncached`), so the table reads may cost more there; on the Pico 2 the tables
  are in RAM but `WideBch`'s decode functions are not marked `ram-code` (they are `bch-fast`'s,
  in `wide.rs`), so they run from XIP flash **[unverified on boards: measure with the bench
  images before shipping]**.  A merge point for `bch-fast`: the `ram-code` attributes on
  `WideBch::decode` and its helpers.
- **Other implementations:** the C port's link kernels (`codec-c-port`,
  `c/codec/bench/link_kernels.c`) and the FPGA's BCH (`fpga-port`, `fpga/rtl/core/bch_lfsr.v`,
  generator r 14 per mix) carry one (7, 2) / (7, 1) code per mix; both need the one (8, 3)
  generator over 166 bits (and the detection bits) **[not done]**.
- **Bench:** none of this has run on a radio.  The soak would be the usual one (rack + both
  packs, 6 min or more), plus the per-block cycle counters on the Teensy and the Pico 2.

**`_s` or lean?**  Lean saves 4 bits nobody uses (the slot is sent whole) and fails ~7 % fewer
blocks at 1e-2 (244 against 262; equal within noise at 3e-3 and below), but passes ~9x more
wrong blocks at 1e-2 (1.5 against 0.17 a minute; both far below today's 15.7).  A passed wrong
block is a full-scale click; a failed one is a soft mute.  `_s` keeps the block exactly as
long as today.  Recommendation: `_s`.

## 8. Design constraints

- One codeword per block for every mode that takes it.  Modes left with one codeword per mix
  (`range` and `direct` if commit 3 is not taken; the lab references) keep their per-mix
  codewords.
- The 4 detection bits are parity over the codeword's data,
  inside the BCH codeword, and a codeword that decodes but fails them counts as uncorrectable,
  exactly as the `pcm` mode's.  Here the one codeword covers
  the whole block, so its detection bits are close to a 4-bit block check: in the pairing
  a copy that fails them loses to one that passes.
- Every parity bit is sent.  The codeword is decoded on every block, and the
  tag checked whenever it decodes, whatever else.  Nothing is substituted before a
  re-check.  Codes stay fixed width.  Detection and BCH parity are
  their own fields, outside the codec words; a failure is handled alike in every band and mix.
  Concealment is per block from the block's own check, the fixed one-block
  re-arm, the same mute envelope; nothing about the decoder changes.
  Each change takes a new link profile (new family), chosen by the operator.
  Pairing decodes and tag-checks each copy on its own, plays one whole copy, nothing moves
  between copies.  `pcm` is not touched.

## 9. Not done, open, merge points

- Not done: anything on hardware (no boards, no radios, no probes); the M33 counts were taken
  for the per-mix and lean / same `standard` rows only (within ~1.5 % of the M7 model, which is
  not calibrated for the M33); a listening test; `range`/`direct` masked NMR (only segSNR).
- `CheckOut::corrected_mine` counts the whole codeword's corrections in a one-codeword plan; the
  `CORRECTIONS` bench ring is not filled for them.  Whatever reads `Outcome::Decoded`'s
  `corrected` gets the block's count.
- Merge points: `one-codeword` and `bch-fast` merge without conflicts (scratch merge and
  `one-codeword-ship`); `one-codeword-2m` carries a merge of `air-2m-quad` with `next`
  (conflicts resolved there: `MAX_BLOCK_BYTES` with `air-2m` or `pcm`, the `pcm` plan's side
  field, `air_golden` skips the ~2 Mb/s profiles).  `tools/link_m7count/m7count.py` is a copy
  of `pcm-cost`'s; take the original when that branch merges.
- The rack menu, control API and web UI are unchanged (local ids unchanged); docs that quote
  `0x0500`-style ids (`hf_realloc.md`, `mode_profile_id.md` before MP11) describe history.

## 10. Reproducing

```sh
# codes (section 2)
cargo test -p osrf-link-mode --features lab --target aarch64-apple-darwin -- --nocapture one_codeword_codes
# loss (section 3): one run
cargo build --release -p osrf-codec-lab --target aarch64-apple-darwin
target/aarch64-apple-darwin/release/codec-lab link ~/Documents/codec_listen/frontier_ref.wav \
  --mode standard_1cw_s --layout stereo,stereo --pack --ber 1e-3 --ge 8 --seed 1
# runtime (section 5)
cargo test --release -p osrf-audio-runtime --target aarch64-apple-darwin pack_runtime_one_codeword -- --ignored --nocapture
# CPU (section 6): needs unicorn, capstone, pyelftools, numpy
sh tools/link_m7count/build.sh m7 /tmp/lc && python3 tools/link_m7count/linkcount.py /tmp/lc/thumbv7em-none-eabihf/release/linkcount --blocks 300
```

The matrix driver (the runs above, in parallel) and the masked-NMR batch were scratch scripts,
not committed; each row is the `codec-lab link` line above with the mode, layout, channel,
track and seed of its table.
