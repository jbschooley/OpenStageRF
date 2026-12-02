# Four stereo or eight mono mixes on the ~2 Mb/s carrier (EXPERIMENTAL)

Branch `air-2m-quad`, 2026-10-15.  **Lab branch, not a product decision**: launch is two stereo
mixes a carrier on two radios; more mixes a carrier stays experimental until the FG23 radios are
on the bench.  Tags: **[verified: host sim]** = a host test on this branch shows it;
**[computed]** = arithmetic from the format; **[unverified]** = nothing on hardware.  **No 2 Mb/s
radio exists on the bench: nothing here has run on a radio, and the 2 Mb/s block itself is
PROVISIONAL.**

**Since `layouts-any` (2026-10-16, `docs/link/layouts_any.md`):** these two layouts are rows 53
and 86 of the layout table (profiles 0x0735 and 0x0756 in `standard`, and one in every menu
mode), not ids 4 and 5 / 0x0504 and 0x0505; the side-info field below is kept as is and now
also serves `[Mono, Mono, Stereo]` on 1 Mb/s; one BCH codeword per block replaces the per-mix
codes described here.  The rest of this file is the `air-2m-quad` record.

The branch starts from `d49-offline` with `codec-hf-ship` merged in (that is where `sb372hf_a`,
`standard`'s codec since 2026-10-15, and `standard`'s family 5 live).

## 0. Summary

- **Layouts:** `QUAD_STEREO` = `[Stereo; 4]` (layout id 4) and `OCT_MONO` = `[Mono; 8]`
  (layout id 5), `osrf_link_mode::layouts::WIDE`.  Only `standard` has profiles for them:
  **0x0504** (four stereo `sb372hf_a`) and **0x0505** (eight mono `sb192m_m168`).  The 1 Mb/s
  layouts, their ids and every existing profile are unchanged.
- **Same protection as `standard` on 1 Mb/s:** a stereo mix has the 5-bit step-size resync
  field and BCH (m 7, t 2) over the descriptor, the tag, its low-band codes and the resync field;
  a mono mix (no resync field) BCH (7, 1); one keyed tag over every mix; the one-block re-arm; in-band control in the
  payload's last bit.
- **One new field:** a stereo mix after the second sends its 2-bit adaptive-stereo side info in
  a field of its own, right before its resync field and inside its codeword and the tag.  The
  descriptor has room for two mixes' side info only (air format 3: generation 2, reserved 2,
  side info 2 + 2).  No layout of the 1 Mb/s carrier has such a field.
- **Fits:** 592 plan bits (4 stereo) or 584 (8 mono) plus the control bit in the PROVISIONAL
  79-byte block, 39 / 47 bits spare [computed].  1.848 / 1.824 Mb/s with the 24-bit header
  [computed].
- **Behind a feature:** `osrf-audio`'s `air-2m` raises `MAX_MIXES` to 8 and `MAX_BLOCK_BYTES` to
  80; without it (every board image) the plans are refused and a pack mutes on 0x0504 / 0x0505
  as on any profile it cannot build (MP6) [refusal verified: host test `air_2m_off`; the mute
  follows from `RxAudio::decodable` and MP6, not run with these ids].  Every 1 Mb/s
  profile's blocks and decoded output are bit-identical to the base (`d49-offline` +
  `codec-hf-ship`, 84c763bc) with the feature off and on [verified: a host digest of all 20
  profiles, 400 blocks each with a bit error every 37th, run on both trees; not committed].
- **Runtime simulation:** `TxPump` with the in-band beacon on a simulated 79-byte stream PHY,
  one pack (`RxRadio` + `RxAudio`, fixed-point codec) per mix: every mix of both layouts keys
  and plays **bit-exact** with the mix encoded and decoded directly (4500 blocks of music each)
  [verified: host sim].
- **The cost of more mixes in a block:** the tag covers every mix and a pack corrects every
  mix's codeword, so one failed codeword anywhere loses the block for every pack.  At BER 3e-3
  four stereo mixes lose ~1.6x the blocks two do; eight mono ~1.7x what four mono lose, and
  ~6x what four stereo lose (section 4) [verified: host sim, one seed].

## 1. Bit budget [computed; `osrf_link_mode` test `standard_fits_four_stereo_or_eight_mono_mixes_on_the_2m_carrier`]

The 2 Mb/s block is `pcm-link`'s (`osrf_stream::DUAL_2M_PROVISIONAL` there): sync 16 + header 8
+ **632 payload** (79 bytes) + guard 4 = 660 bits, 3000 blocks/s = 1.98 Mb/s.
`radio::FG23_4GFSK_2M` says 80 payload bytes; both layouts fit either.

| item | 4 x `sb372hf_a` stereo | 8 x `sb192m_m168` mono |
|---|---:|---:|
| block descriptor | 8 | 8 |
| side-info fields (mixes 2 and 3) | 2 x 2 = 4 | 0 |
| resync fields | 4 x 5 = 20 | 0 |
| codec bits, BCH-protected (low band) | 4 x 56 = 224 | 8 x 28 = 224 |
| codec bits, bare | 4 x 68 = 272 | 8 x 36 = 288 |
| BCH parity | 4 x 14 = 56 | 8 x 7 = 56 |
| keyed tag | 8 | 8 |
| **plan** | **592** (74 bytes) | **584** (73 bytes) |
| in-band control bit (bit 631) | 1 | 1 |
| **spare** | **39** | **47** |
| on air with the 24-bit header | 616 bits = 1.848 Mb/s | 608 bits = 1.824 Mb/s |

Per mix: 143 bits a stereo mix (as on 1 Mb/s) + 2 for the side field of mixes 2 and 3; 71 a mono
mix.  Five stereo mixes would need 737 plan bits: no [computed].

Codewords: stereo data = descriptor 8 + tag 8 + 4 x 14 protected + resync 5 = 77 bits (79 with the
side field), 14 parity, shortened from BCH(127, 113); mono data 8 + 8 + 4 x 7 = 44, 7 parity
[verified: host test `wide_layouts_plan_every_bit_once_and_leave_the_1m_plans_alone`].

Other modes on these layouts (not built, no profiles) [computed from the per-mix bits in
`docs/codec/carrier_fit.md`]: `low_latency` and `direct` 4 x 136 + 20 = 564 plan bits, `range`
4 x 132 + 20 = 548, `clear` 592: all fit.

## 2. Block plan (`osrf_audio::BlockPlan`)

Group-major as every plan since D49 S1; the descriptor and the per-mix fields first, then each
group of every mix, the BCH parity, the tag last.

```text
4 x stereo (0x0504), 592 bits:
desc │ rs0 │ rs1 │ sd2 rs2 │ sd3 rs3 │ g0: m0 m1 m2 m3 │ g1 … │ g2 … │ g3 … │ par0 par1 par2 par3 │ tag │ … │ ctl
0      8     13    18  20    25  27    32 (31 a mix:      156    280    404    528  542  556  570    584   592   631
                                          14 protected,
                                          17 bare)

8 x mono (0x0505), 584 bits:
desc │ g0: m0 … m7 │ g1 … │ g2 … │ g3 … │ par0 … par7 │ tag │ … │ ctl
0      8 (16 a mix:  136    264    392    520 (7 each)   576   584   631
          7 protected, 9 bare)
```

`sdN` = mix N's side info (2 bits), `rsN` its resync field (5 bits); `MixPlan::side_start /
side_bits`, and `MixPlan::field_start / field_bits` for the side + resync run the codeword and
the tag take.  The receiver takes mix 0 and 1's side info from the descriptor as before and the
others' from their field, in `Receiver::take` and in `speculate` (D49 streaming).  Bits 592-630
(584-630) are idle: the frame carries them as the payload's padding.

## 3. Code changes

- `core/link_mode`: `QUAD_STEREO`, `OCT_MONO`, `layouts::WIDE`, layout ids 4 and 5, profiles
  0x0504 and 0x0505, `SIDE_INFO_BITS`, `DESC_SIDE_MIXES`, `LinkMode::side_bits`, the side field
  in `bits_per_block`.  `layouts::ALL` (the 1 Mb/s layouts every mode offers, and the boards'
  `build.rs` tables) is unchanged.
- `core/audio`: feature `air-2m` (`MAX_MIXES` 8, `MAX_BLOCK_BYTES` 80, the tag scratch sized to
  the block); `BlockPlan::new` refuses a plan longer than `MAX_BLOCK_BYTES`; the side field in
  the plan, the transmitter, the codeword gather/scatter, the tag input and the receiver.  Two
  tests that hard-coded four mix slots now use `MAX_MIXES`.
- `core/phy_api` (`sim`): `shapes::STREAM_2M`, a 79-byte stream slot (the same shape as
  `pcm-link`'s).
- `runtime/audio`: `sim_quad` (tests only); the dev-dependency turns `air-2m` on.

Not changed: the beacon (format 3; the profile id is the only thing on air that names the
layout), the labels (four names), the control API (`MAX_MIXES_PER_CARRIER` 4), the stream framer
(`osrf-stream`, `MAX_PAYLOAD` 48), any board or profile.

## 4. Tests and results

`cargo test --release --target aarch64-apple-darwin -p osrf-link-mode -p osrf-audio
-p osrf-audio-runtime` (host).

Run 2026-10-15 on this branch: `osrf-link-mode` 11 passed; `osrf-audio` 81 passed (3 ignored)
plus `sim_link` 4 and `air_2m_off` 1 (the latter with the feature off, `-p osrf-audio` alone);
`osrf-audio-runtime` 43 passed (6 ignored); `osrf-phy-api` 7, `osrf-control` 30 passed.
`osrf-ui` has one failure, `rack_idle_and_link_mode_select`, which fails the same way on the base
commit (its latency strings).  The Teensy 4.1 audio app, the Pico 2 audio app and the Pico 2 pack
UI build for their targets (feature off; not flashed).

**Transport** (`osrf-audio`, `SubbandAdpcm` float codec, open key) [verified: host test]:

- `wide_layouts_plan_every_bit_once_and_leave_the_1m_plans_alone`: every bit of both plans
  belongs to exactly one field; the offsets above; every 1 Mb/s plan has no side field.
- `wide_layouts_round_trip_on_every_mix`: 300 blocks, every mix of both layouts, no loss or
  correction, 22-30 dB SNR (the codec on the test tone, as on 1 Mb/s).
- `wide_layouts_correct_hits_in_the_protected_bits_and_the_side_field`: t errors in the
  codeword every block, on odd blocks one in the side field: mix 2 and 3 (stereo) 392 of ~400
  corrected (two flips can cancel), mix 7 (mono) 200 of 200; nothing uncorrectable.
- `an_uncorrectable_side_field_is_never_played`: 3 errors in mix 2's side + resync field (t 2):
  90 of 90 hit blocks fail the code (none decoded).
- `wide_side_fields_keep_a_tracking_decoder_bit_exact`: mix 2 and 3 through 3000 blocks with 3
  adaptive-stereo domain switches each: the pack's decoder bit-exact with a directly fed one.
- `streamed_decode_matches_whole_block_decode`: now also mix 3 of four stereo and mix 7 of eight
  mono, streamed a prefix at a time (D49), with and without a corrected bit: same output as
  the whole block.
- `bch_modes_correct_bit_errors_in_the_protected_bits`, `group_writer_bytes_are_final_when_handed_out`:
  extended to the new layouts.
- `tests/air_2m_off.rs`: without the feature, `MAX_MIXES` 4, `MAX_BLOCK_BYTES` 64, both plans
  refused, every 1 Mb/s plan builds.

**Runtime** (`osrf-audio-runtime` `sim_quad`: `TxPump` → simulated stream PHY → `RxRadio` →
`RxAudio::step`, in-band beacon, ChaCha20-Poly1305 key, `SubbandAdpcmFx` as on the boards; 0.5 s
of silence for the packs to key, then a different chord on each mix whose stereo image swaps
sides every 0.10-0.16 s)
[verified: host sim]:

- `every_mix_of_the_2m_layouts_plays_bit_exact_through_the_runtime`: all 4 + 8 packs keyed at
  block 143 and played 4500 of 4500 blocks of music bit-exact with the direct decode.
- `the_2m_layouts_under_bit_errors_and_loss`: 10.5 s (31 500 blocks) a case, independent errors
  on each pack's branch, one seed; two stereo and four mono on the 1 Mb/s block as baselines.
  Failed blocks a second = (uncorrectable + bad tag) / 10.5 s, each pack (first mix / last mix);
  every failed block also costs the next one (re-arm).

| case | layout | corrected bits/s | failed blocks/s | lost blocks | dB against the direct decode |
|---|---|---:|---:|---:|---:|
| BER 1e-4 | 2 stereo (1 Mb/s) | 49 / 50 | 0.0 / 0.0 | 0 / 0 | 75.4 / 73.8 |
| BER 1e-4 | 4 stereo (2 Mb/s) | 91 / 94 | 0.0 / 0.0 | 0 / 0 | 47.7 / 52.8 |
| BER 1e-4 | 4 mono (1 Mb/s) | 47 / 46 | 0.3 / 0.0 | 0 / 0 | 31.3 / 53.7 |
| BER 1e-4 | 8 mono (2 Mb/s) | 85 / 89 | 0.1 / 0.2 | 0 / 0 | 35.2 / 33.4 |
| BER 1e-3 | 2 stereo (1 Mb/s) | 492 / 490 | 0.9 / 0.1 | 0 / 0 | 24.7 / 43.7 |
| BER 1e-3 | 4 stereo (2 Mb/s) | 931 / 953 | 1.4 / 0.6 | 0 / 0 | 22.9 / 26.2 |
| BER 1e-3 | 4 mono (1 Mb/s) | 456 / 445 | 8.6 / 8.5 | 0 / 0 | 15.4 / 15.3 |
| BER 1e-3 | 8 mono (2 Mb/s) | 847 / 873 | 14.3 / 16.4 | 0 / 0 | 13.8 / 13.7 |
| BER 3e-3 | 2 stereo (1 Mb/s) | 1434 / 1429 | 12.5 / 13.1 | 0 / 0 | 14.0 / 13.1 |
| BER 3e-3 | 4 stereo (2 Mb/s) | 2715 / 2789 | 21.2 / 20.8 | 0 / 0 | 11.9 / 11.9 |
| BER 3e-3 | 4 mono (1 Mb/s) | 1272 / 1251 | 72.3 / 74.6 | 0 / 0 | 6.6 / 6.7 |
| BER 3e-3 | 8 mono (2 Mb/s) | 2337 / 2445 | 124.8 / 131.0 | 0 / 0 | 4.4 / 5.3 |
| BER 1e-2 | 2 stereo (1 Mb/s) | 3932 / 3870 | 297.6 / 281.1 | 0 / 0 | 2.7 / 2.4 |
| BER 1e-2 | 4 stereo (2 Mb/s) | 6781 / 7578 | 464.2 / 521.8 | 0 / 0 | 1.3 / 1.3 |
| BER 1e-2 | 4 mono (1 Mb/s) | 3263 / 3273 | 626.1 / 641.0 | 0 / 0 | 0.5 / 0.6 |
| BER 1e-2 | 8 mono (2 Mb/s) | 5394 / 5890 | 947.1 / 1047.7 | 0 / 0 | -0.5 / 0.2 |
| loss 1 % | 2 stereo (1 Mb/s) | 0 / 0 | 0.0 / 0.0 | 279 / 271 | 12.5 / 11.9 |
| loss 1 % | 4 stereo (2 Mb/s) | 0 / 0 | 0.0 / 0.0 | 279 / 321 | 12.5 / 11.1 |
| loss 1 % | 4 mono (1 Mb/s) | 0 / 0 | 0.0 / 0.0 | 279 / 321 | 12.0 / 11.0 |
| loss 1 % | 8 mono (2 Mb/s) | 0 / 0 | 0.0 / 0.0 | 279 / 321 | 12.0 / 10.5 |
| loss 1 %, bursts of 4 | 2 stereo (1 Mb/s) | 0 / 0 | 0.0 / 0.0 | 1080 / 1056 | 10.1 / 10.4 |
| loss 1 %, bursts of 4 | 4 stereo (2 Mb/s) | 0 / 0 | 0.0 / 0.0 | 1080 / 1236 | 10.1 / 9.9 |
| loss 1 %, bursts of 4 | 4 mono (1 Mb/s) | 0 / 0 | 0.0 / 0.0 | 1080 / 1236 | 9.3 / 9.7 |
| loss 1 %, bursts of 4 | 8 mono (2 Mb/s) | 0 / 0 | 0.0 / 0.0 | 1080 / 1240 | 9.3 / 9.8 |

"dB against the direct decode" is the pack's output against the same mix encoded and decoded
with no link: it mixes the bare bits' errors, the concealed blocks and the decoder's slow
re-convergence afterwards, varies by several dB between mixes and seeds, and is no listening
measure.  The failed-block rate is the number to compare.  1 % loss costs the same on every
layout (each pack's branch is seeded by its mix index, so mix 0's lost periods are the same on
every layout).

**Reading it.**  Every codeword is checked on every pack and the tag covers every mix, so a
block fails for all packs when any mix's codeword fails.  Four stereo mixes have twice the
codewords of two and lose 1.6-1.7x the blocks at 3e-3 and 1e-2; at 1e-3 both lose about one a
second or less.  The mono layouts were already the weak ones on 1 Mb/s (t = 1 a codeword): eight
mono mixes at 1e-3 lose ~15 blocks a second.  Whether this matters depends on the FG23's BER
at the range that counts, unknown until the bench.

## 5. FPGA plan program (`fpga-port` `docs/fpga/PLAN.md` F16, section 9e) [computed; not built]

| parameter | today (2 stereo, 1 Mb/s) | 4 stereo, ~2 Mb/s | 8 mono, ~2 Mb/s |
|---|---:|---:|---:|
| `MPC_W` (log2 mixes a carrier) | 1 | 2 | 3 (`block_unit`'s `g_j` / `r_j` are 2 bits: needs widening) |
| `PB` (payload bits) | 304 | 632 | 632 |
| `FWORDS` (16-bit frame words: 16 + 8 + PB + 4 guard) | 21 (330 bits) | 42 (660 bits) | 42 |
| `FRAME_BITS` (`air_tx`) | 330 | 660 | 660 |
| block memory rows (16 bits) | 32 (512 bits) | 64 (632 bits needs 40) | 64 |
| ChaCha20 blocks a carrier a period (keystream + one-time key) | 2 (38 bytes) | 3 (74 bytes) | 3 (73 bytes) |
| Poly1305 blocks (tag input) | 2 (17 bytes) | 2 (32 bytes) | 2 (29 bytes) |
| BCH codewords / generator | 2 x (7, 2), r 14 | 4 x (7, 2), r 14 | 8 x (7, 1), r 7 |
| plan program ops (streaming, with SYNC) | 71 | 135 | 169 |
| NCAR x mixes for an 8-mix rack | 4 x 2 | 2 x 4 | 1 x 8 |

Op counts from a Python mirror of `tools/fpga_vectors` `plan_program_opt` with one more MOVE and
the side bits in the field's gather / BCH run (`standard` dual stereo gives 67 / 71, in the range
section 9e quotes); all fit the 256-word program memory.  **The current op format cannot express
these plans:**

- `SRC_PLAIN` (0x600 + bit, 9 bits) reaches block bit 511; the BCH parity and the tag sit at
  528-591 (4 stereo) and 520-583 (8 mono).
- `SRC_GROUP` (mix << 8 | g << 6 | bit) has 2 mix bits: 4 mixes a carrier; 8 mono need 3.
- There is no source for a mix's side info outside the descriptor (`SRC_DESC` is the 8
  descriptor bits).

A proposal (unverified, for the RTL pass): a 12-bit `src` (37-bit words): `SRC_GROUP` mix << 8
(3 mix bits) 0x000-0x7FF, `SRC_RESYNC` 0x800 | mix << 5, `SRC_SIDE` 0x900 | mix << 1 (new),
`SRC_DESC` 0x980, `SRC_PLAIN` 0xC00 | bit (1024 bits).  `dst` (10 bits) already covers 632.  The
codec's packer already hands the block unit each mix's side info and resync field (PLAN §9);
only the bit mover lacks a source for side info outside the descriptor.

## 6. Design constraints

- The layout is the operator's choice of link profile for the carrier,
  as every layout is; nothing picks it from the packs or the mix classes.  Nothing here sets up
  this profile on one carrier and a 1 Mb/s profile on the other.
- One modulation for every mix on the carrier.
- Nothing new on air about the layout: the beacon's existing profile id
  (air format 3) names it; no offsets, no mix map, nothing about the other carrier.
- The 2 Mb/s radio profile is local configuration, never named on air (MP4).
- The side field is its own field, outside the codec words; checks stay separate.
- No CRC, every parity bit sent, keystream from key, salt and
  period only, control in band.

## 7. Open questions

1. **Block failures grow with mixes a block.**  Spend the spare bits?  Four stereo: BCH (7, 3)
   on every mix is +28 bits (11 spare left) [computed; not simulated].  Eight mono: BCH (m 6,
   t 2) on every mix is +40 bits (7 spare), but `osrf_fec::Bch` has m 7 and 8 only (`pcm-link`'s
   `WideBch` starts at 7 too).  Or a tag per mix (an air-format change, and what it does to the
   re-arm needs a look).  Or accept it.
2. **Labels:** the in-band labels carry four names; mixes 4-7 of eight mono have none.
3. **Control API / rack:** `MAX_MIXES_PER_CARRIER` is 4 (eight mono cannot be chosen), and no
   rack config or menu offers the 2 Mb/s layouts (no radio for them).
4. **Pack CPU:** a pack corrects every mix's codeword: 4 or 8 decodes a block instead of 2 or 4,
   and a 32-byte tag input instead of 17.  Not measured (`check_block`'s doc gives ~12 kcycles
   a take on the pack with two mixes).
5. **79 or 80 payload bytes**, and the FG23 frame (sync, header, guard), are still to be fixed
   by the bench.
6. **Other modes** (`low_latency`, `direct`, `range`, `clear`) on these layouts fit (section 1);
   profiles for them were not added.
