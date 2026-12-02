# Arbitrary ordered stereo / mono layouts per carrier, as a fixed table

Branch `layouts-any` (from `private/one-codeword-ship-next` 318a1cf1, with `private/one-codeword-2m`
merged for `air-2m-quad`'s side-info field and `air-2m` feature), 2026-10-16.  Jacob: "i would
like to have arbitrary layouts if possible (like 1s+2m, 2m+1s on 1mbps, or on 2mbps,
1s+2m+2s)".  Tags: **[verified: host test]** / **[verified: host sim]** = a host run on this
branch shows it; **[computed]** = arithmetic from the format; **[built]** = compiled and linked
for the target, not flashed; **[unverified]** = not run.  **Nothing here ran on a radio or a
board.**

## 0. Summary

- **A table, not packing.**  Every carrier layout is a row of a fixed table generated at compile
  time (`osrf_link_mode::layouts`): an ordered sequence of stereo (S) and mono (M) mixes, position
  *p* = the packs' mix *p*, so `[S, M]` and `[M, S]` are different rows.  A row has a stable id;
  the link profile id is `family << 8 | row id` as before; the operator picks the profile.
  Nothing places, moves or resizes mixes at run time.
- **113 rows** [verified: host test `layout_table`]: ids 0-10 fit the 1 Mb/s block (11 rows),
  ids 11-86 every sequence of up to 8 slot units (a stereo mix 2, a mono 1) on the ~2 Mb/s
  block, ids 87-112 the 26 sequences of 9 units that only `range` fits there.
- **What each mode offers** [verified: host test]: at 1 Mb/s 11 rows in `standard`, `clear`,
  `direct` and `range`, 10 in `low_latency` (not four mono: its 304-bit plan fills the 38-byte
  block and leaves no room for the in-band control bit); at ~2 Mb/s 87 rows in every mode but `range` (113).
- **462 link profiles** (4 x 87 + 113 + PCM's 0x0602).  The 2026 profiles keep their ids and
  their bits on air: `air_golden`'s recorded digests are unchanged and the 20 current 2026
  profiles (families 1 and 7-10, layouts 0-3) match them; the 35 new 1 Mb/s profiles (layouts 4-10, every mode) have digests of their own now
  [verified: host test].
- **One codeword per block on every row** (`one-codeword-ship`): `standard` / `clear` one BCH
  code with the per-mix codes' parity total ("same"), `range` / `direct` one code in the block's
  free bits ("fill"), `low_latency` per-group detection as before.  No code depends on a mix's
  width; a stereo and a mono mix differ only in codec bits.
- **Two rule changes in the link-mode crate**: `range` / `direct`'s fill code is capped at
  t 7 (`FILL_T_MAX`, their costliest 2026 code; the 2026 rows' codes are unchanged), and a row
  that does not fit the 1 Mb/s block fills the ~2 Mb/s one.  The ~2 Mb/s radio profile's block
  is 79 bytes, not 80 (§2).
- **Control API**: a carrier takes exactly the rows its link mode has a profile for whose plan
  and control bit fit its radio's block (`fits_profile`, not `fits`), which also fixes
  `low_latency` four mono being accepted on the Si4463 [verified: host test].
- **Rack / pack**: unchanged in structure (encoders and decoders per position by width, the pack
  picks its mix by position, labels per position); a board config may now name any 1 Mb/s row.
  Teensy 4.1 rack and pack release images build [built], also with `[M, M, S]`.

## 1. The table and its ids

**Numbering** (`layouts::number`, a function of the sequence alone): the four 2026 layouts keep
0-3 (`[S, S]` 0, `[M; 4]` 1, `[S]` 2, `[M]` 3).  Every other sequence of 1-8 mixes and at most
10 slot units is numbered from 4 in a fixed order: by slot units, then by mix count, then
position by position with stereo before mono.  That numbers 220 sequences (ids 0-219); 36 of the
256 variant ids stay free.  An id never depends on what fits, so a codec change that lets more
sequences fit adds rows without renumbering any; a future denser carrier extends the order past
10 units.  The first new ids: `[M, M]` 4, `[S, M]` 5, `[M, S]` 6, `[M, M, M]` 7, `[S, M, M]` 8,
`[M, S, M]` 9, `[M, M, S]` 10, `[S, S, M]` 11 [verified: host test].

**Rows** (`layouts::REGISTRY`): the numbered sequences whose block plan fits some radio profile
(`radio::REGISTRY`) in at least one menu mode (`ALL`).  They happen to be ids 0-112 exactly
(every sequence of up to 8 units fits every mode at ~2 Mb/s, and the first 26 of the 9-unit
ones fit `range`).  `air-2m-quad`'s `[S; 4]` and `[M; 8]` (its ids 4 and 5, never shipped) are
rows 53 and 86 (`standard` 0x0735 and 0x0756).

**Profiles** (`profiles::REGISTRY`, a `static` generated at compile time): every menu mode on
every row it fits on some radio, then PCM.  `profiles::by_id` / `find` work as before.
`layouts::valid(mode, layout, radio)` is "has a profile and `fits_profile`"; `layouts::offered`
lists the valid rows in id order.  Nothing ranks, filters or suggests a row from what a mix is
for: the list is in id order and only says what fits.

**Size**: 256 ids per family suffice (220 numbered, 113 rows).  The table costs the Teensy 4.1
images ~8.5 KB of `.rodata` (rack 87 496 -> 95 948 bytes, pack 86 588 -> 95 052) and < 1 KB of
`.text` (rack 203 500 -> 204 188, pack 225 908 -> 226 692), against the base tree, same configs
[built, release, `teensy41_rack_si4463_i2s` / `teensy41_pack_si4463_div`].  `profiles::find`
and `by_id` are linear scans over 462 entries (at a beacon, ~10 a second) [unverified on a
board: cost not measured].

### 1.1 The 1 Mb/s rows

Each cell: plan bits (without the 24-bit header; the 38-byte block holds 303 and the control bit),
the radio profiles it fits (1 = Si4463 ~1 Mb/s, 2 = the PROVISIONAL ~2 Mb/s), and the block's one
code `(m, t) + detection bits` [verified: host test `layout_table` prints it].

| id | row | `standard` | `low_latency` | `direct` | `range` | `clear` |
|---:|---|---|---|---|---|---|
|   0 | SS       | 302 1+2 (8,3)+4 | 288 1+2 | 303 1+2 (9,3)+4 | 303 1+2 (9,7)+8 | 302 1+2 (8,3)+4 |
|   1 | MMMM     | 300 1+2 (8,3)+4 | 304 2 | 303 1+2 (9,3)+4 | 303 1+2 (9,7)+0 | 300 1+2 (8,3)+4 |
|   2 | S        | 159 1+2 (7,2)+0 | 152 1+2 | 152 1+2 (8,1)+0 | 148 1+2 (8,3)+0 | 159 1+2 (7,2)+0 |
|   3 | M        | 87 1+2 (7,1)+0 | 88 1+2 | 87 1+2 (7,1)+0 | 86 1+2 (7,2)+0 | 87 1+2 (7,1)+0 |
|   4 | MM       | 158 1+2 (7,2)+0 | 160 1+2 | 208 1+2 (8,7)+8 | 192 1+2 (8,7)+8 | 158 1+2 (7,2)+0 |
|   5 | SM       | 230 1+2 (7,3)+0 | 224 1+2 | 279 1+2 (9,7)+8 | 244 1+2 (8,7)+8 | 230 1+2 (8,2)+5 |
|   6 | MS       | 230 1+2 (7,3)+0 | 224 1+2 | 279 1+2 (9,7)+8 | 244 1+2 (8,7)+8 | 230 1+2 (8,2)+5 |
|   7 | MMM      | 229 1+2 (7,3)+0 | 232 1+2 | 279 1+2 (9,7)+8 | 248 1+2 (8,7)+8 | 229 1+2 (7,3)+0 |
|   8 | SMM      | 301 1+2 (8,3)+4 | 296 1+2 | 303 1+2 (9,3)+4 | 303 1+2 (9,7)+4 | 301 1+2 (8,3)+4 |
|   9 | MSM      | 301 1+2 (8,3)+4 | 296 1+2 | 303 1+2 (9,3)+4 | 303 1+2 (9,7)+4 | 301 1+2 (8,3)+4 |
|  10 | MMS      | 303 1+2 (8,3)+4 | 298 1+2 | 303 1+2 (9,3)+2 | 303 1+2 (9,7)+2 | 303 1+2 (8,3)+4 |

- Same mix count, other order, other cost: `[M, M, S]` is 2 bits longer than `[S, M, M]`
  because the descriptor holds side info for positions 0 and 1 only, whatever their width, and a
  stereo mix at a later position sends its 2 bits in a field of its own (`air-2m-quad`'s rule,
  kept so the 2026 rows stay bit-identical).  `[M, M, S]` in `standard` uses all 303 bits.
  `direct`'s full-band codec has no side info, but its field is sent too (as zeros), as the
  descriptor's is.
- `clear`'s `[S, M]` / `[M, S]` get BCH(8, 2) + 5 detection bits where `standard`'s get (7, 3):
  `clear`'s stereo mix protects one more bit a group, the (7, 3) codeword gets too long for
  m 7, and the same 21-bit budget at m 8 is t 2 (the "same" rule as shipped, applied).
- `direct` and `range` on the half-empty rows (`[M, M]`, `[S, M]`, `[M, S]`, `[M, M, M]`) would
  fill up to t 12 without the cap; with `FILL_T_MAX` = 7 they get (8, 7) or (9, 7) and the rest
  of the block idles (§3).

### 1.2 The ~2 Mb/s rows (EXPERIMENTAL, PROVISIONAL block)

All 113 rows with every mode's numbers are in the appendix.  Per mode: `standard` / `clear`
(8, 4) to (9, 6) with the per-mix parity total (7 bits a slot unit, 2-4 detection bits);
`low_latency` detection only; `direct` (9, 7) up to 6 units and (10, 7) from 7 units, 8
detection bits; `range` (9, 7) or (10, 7), 8 detection bits.  Plans run 359 to 612 bits;
`range`'s 9-unit rows 586-592 [verified: host test].

## 2. 615 or 623 bits at ~2 Mb/s: 615

`radio::FG23_4GFSK_2M` said 80 payload bytes (2 Mb/s x 333 us less the 24-bit header, which
leaves out the guard bits); the framed block every 2 Mb/s simulation and `pcm-link` use
(`osrf_stream::DUAL_2M_PROVISIONAL`) is sync 16 + header 8 + 632 payload + guard 4 = 660 bits,
3000 a second: **79 bytes**.  The radio profile now says 79 (`PCM` already used 631 of its 632
bits; `MAX_BLOCK_BYTES` stays 80).  So a plan may use 631 bits with the control bit the last:
615 bits for the mixes after the descriptor and the tag.  At 623, `low_latency` and `direct`
would also fit some 9-unit rows (`[S, S, S, S, M]` in `direct` needs 619 bits for its mixes)
and `range` more; the
test pins `[S, S, S, S, M]` out of `direct` and in `range` [verified: host test].  Both numbers
stay PROVISIONAL until an FG23 2 Mb/s PHY exists.

## 3. Block plans

`BlockPlan::new` was already built mix by mix; it takes any row now (it checks `layouts::id`).
For every (mode, row) pair with a profile, 461 plans [verified: host test
`every_row_plans_every_bit_once`]:

- every bit of the block belongs to exactly one field (descriptor, side and resync fields,
  groups, detection parity in `low_latency`, the codeword's detection and BCH parity, tag);
- a side-info field exactly on the stereo mixes at position 2 or later, right before the mix's
  resync field, inside the codeword and the tag;
- one codeword over the descriptor, the tag and every mix's protected bits and side / resync
  fields, no per-mix code, in every BCH mode; `range` / `direct` within t 7;
- plan length = `LinkMode::bits_per_block` less the header; the plan and the control bit fit
  the 1 Mb/s block exactly when `fits_profile` says so, the 79-byte block always.

`OneCodeword::Fill` (`range`, `direct`) was "every bit the 1 Mb/s block leaves".  For a row the
1 Mb/s block does not hold it is now the smallest radio profile's block that holds it with the
per-mix codes' parity (so the ~2 Mb/s block); every row the 1 Mb/s block holds keeps its 1 Mb/s
fill, so its plan does not depend on the radio.  The cap `FILL_T_MAX` = 7 is new: without it
`direct`'s `[M, M]` would be BCH(8, 12) and the ~2 Mb/s rows t 12.  It changes none of the 2026
rows (their fills are t 3 and t 7).

The one-codeword scratch (`one::CW_BYTES`) is the block size (80) with `air-2m`, for the m 10
codes; 64 as before without it.

## 4. Rack and pack

Already generic in the runtime: the rack keeps one codec per position in the mode's preset for
that position's width (`codecs_for(mode, layout)`), the encoder core rebuilds them per position on
a mode switch, the pack decodes the position it is set to with that width's codec, `Listen`
resolves per width, the labels block carries one name per position (length = mix count;
`control::labels_bits(n)`).  What changed:

- `profiles/{teensy41,pico2}_audio_app/build.rs`: `[audio] mixes` may be any row (the 2026
  ones by their constants as before, others as a literal of their widths); a mode must have a
  profile for it (and fit 1 Mb/s, as before).  `[M, M, S]` rack and pack configs build for the
  Teensy 4.1 [built, scratch configs, not committed].
- `tools/codec_lab`: `--layout` takes any row.
- `runtime/audio/src/sim_labels.rs`: one row per mix count (the labels depend on the count
  only), so the suite does not run 113 rows.

## 5. Control API

`apply::check` now refuses a carrier layout unless it is a row with a link profile for the
carrier's mode ("no link profile for this layout in this link mode") and the plan and control bit
fit the block of the carrier's radio ("layout does not fit this radio in this link mode";
`Carrier::radio_profile`: Si4463 -> `SI4463_DUAL_1M`, EFR32FG23 -> `FG23_4GFSK_2M`, no radio ->
the Si4463's).  It used `half_slots <= 2 x max_stereo` and the 1 Mb/s bit rate (`fits`); the
latter accepted `low_latency` four mono (984 kb/s < 1 Mb/s, but its 304-bit plan + the control bit > 304).
`max_stereo` and `experimental` are still reported, no longer checked.  A link-mode change that
leaves the layout without a profile is refused as before.  `docs/control/API.md` §1.7 updated.

Not done: a read-only list of the valid rows per carrier for clients (`layouts::offered` is
there; the tree field is not) (§8).

## 6. Tests [verified: host test, `--release --target aarch64-apple-darwin`]

| crate | result |
|---|---|
| `osrf-link-mode` | 19 passed (also with `--features lab`) |
| `osrf-audio` | lib 101 passed, 4 ignored; `air_2m_off` 1, `air_golden` 3, `sim_link` 4 passed (also with `one-codeword` + `lab`) |
| `osrf-fec` | 18 passed, 3 ignored |
| `osrf-control` | 33 passed |
| `osrf-audio-runtime` | 52 passed, 10 ignored; plus `mixed_rows_under_bit_errors` (ignored by default) passed when run |
| `osrf-ui` 80, `osrf-stream` 16 (1 ignored), `osrf-phy-api` 1 | passed |

New or rewritten:

- `osrf-link-mode` `layout_table`: the numbering is a bijection onto 0-219 in the stated order;
  rows, `id` / `by_id` / `number` agree; a numbered sequence is a row exactly when some mode fits
  it; what each mode offers at 1 and ~2 Mb/s (the counts above); the `fits` bug; 615; the
  profile table (ids unique, family / variant, the 2026 ids and layouts); the codes.
- `osrf-audio`: `every_row_plans_every_bit_once` (461 plans); `every_row_round_trips_on_every_mix`
  (every mix of every (mode, row): 300 blocks, nothing lost, corrected or concealed, SNR > 20 dB;
  worst 20.9 dB, `standard` `[M, M, M, M, M, S]` mix 5); `every_row_corrects_t_errors_in_its_one_codeword`
  (every BCH mode and row, first and last mix: t errors anywhere in the codeword on every other
  block all corrected and the output identical to the clean run; t + 1 errors on every 4th block:
  14 800 of 14 800 caught); `an_uncorrectable_side_field_is_never_played` (t + 1 errors from a
  side field on `[M, M, S]` in three modes, `[S; 4]` and `[S, M, M, S, S]`); 
  `side_fields_keep_a_tracking_decoder_bit_exact` (adaptive-stereo switches through the side
  field: `[S; 4]` mixes 2 and 3, `[M, M, S]` mix 2, `[S, M, M, S, S]` mixes 3 and 4, 3000 blocks,
  0 blocks off); `streamed_decode_matches_whole_block_decode` now also on `[M, M, S]` mix 2 and
  `[S, M, M, S, S]` mixes 1 and 4 with each position on its own width's codec;
  `air_golden::new_1m_rows_are_byte_identical` (35 profiles).
- `osrf-control` `a_carrier_takes_exactly_the_valid_rows_of_the_layout_table` (5 modes x 113
  rows x both radios: accepted exactly when `layouts::valid`; 54 (mode, row) pairs on the Si4463,
  461 on the EFR32FG23), and `layout_and_mix_placement` (three stereo refused on the Si4463, taken on the
  EFR32FG23).
- `osrf-audio-runtime` `sim_quad::mixed_rows_play_bit_exact_through_the_runtime`: the rack's
  `TxPump` with the in-band beacon, one pack per mix (`RxRadio` + `RxAudio`, fixed-point codec)
  on the stream PHY: `[S, M, M]` (0x0708), `[M, S, M]` (0x0709), `[M, M, S]` (0x070A) on the
  38-byte block and `[S, M, M, S, S]` (0x073B) on the 79-byte block, in `standard` and `range`:
  every pack keys at block 143 and plays its mix bit-exact with the mix encoded and decoded
  directly, 3500 blocks of music, except `range`'s stereo mixes, which are off on the first 4
  blocks of music, exactly as on `range`'s own 2026 `[S]` row (blocks 1500-1503; also on `[S,
  S]`; found while writing this test, cause not looked into; `standard` and `range`'s mono mixes
  are exact from the first block) [verified: host sim].

## 7. Errors on mixed rows [verified: host sim, one seed]

`sim_quad::mixed_rows_under_bit_errors` (`--ignored`): the runtime as above, 10.5 s a case,
first and last mix, random bit errors on each pack's branch; failed = uncorrectable + bad tag a
second (max of the two mixes).

| `standard`, 1 Mb/s | code | BER 1e-3 | 3e-3 | 1e-2 |
|---|---|---:|---:|---:|
| `[S, S]` (2026) | (8, 3) + 4 | 0.0 | 4.1 | 255 |
| `[M, M, M, M]` (2026) | (8, 3) + 4 | 0.1 | 3.6 | 223 |
| `[S, M, M]` | (8, 3) + 4 | 0.0 | 5.3 | 244 |
| `[M, M, S]` | (8, 3) + 4 | 0.1 | 5.0 | 254 |

| `standard`, ~2 Mb/s | code | BER 1e-3 | 3e-3 | 1e-2 |
|---|---|---:|---:|---:|
| `[S, S, S, S]` | (9, 6) + 2 | 0.0 | 0.1 | 129 |
| `[S, M, M, S, S]` | (9, 6) + 2 | 0.0 | 0.4 | 127 |

| `range` | code | BER 1e-3 | 3e-3 | 1e-2 |
|---|---|---:|---:|---:|
| `[S]` (2026) | (8, 3) | 0.1 | 3.8 | 185 |
| `[S, M]` | (8, 7) + 8 (fill) | 0.0 | 0.0 | 10.4 |

The mixed rows lose about what the single-width rows with the same slot units lose (one
codeword, the same parity per unit); at 3e-3 `[S, M, M]` 5.3/s against `[S, S]` 4.1/s (one seed,
~55 failures in 10.5 s: within what one seed separates, not a finding).  `range`'s `[S, M]`
shows what the fill buys on a half-empty block, and what it costs is the decoder (§8).

## 8. Open questions

1. **Decoder cost of the new codes on the boards** [unverified].  Codes with lookup tables
   (`WideBch`): (8, 3), (9, 3), (9, 7); `Bch` (m 7 / 8, t <= 4): (7, 1)-(7, 3), (8, 1), (8, 2),
   (8, 4).  Without tables (bit-serial remainder and syndromes, ~5-8x slower per `osrf_fec`'s
   note): (8, 7) on the 1 Mb/s rows `[M, M]`, `[S, M]`, `[M, S]`, `[M, M, M]` in `direct` /
   `range`, and on ~2 Mb/s (8, 5), (9, 5), (9, 6), (10, 7).  Measure with `tools/link_m7count`
   (or a board) before offering those rows; tables for (8, 7) are ~10 KB (in RAM on the Pico 2).
   `FILL_T_MAX` = 7 is a choice to bound the worst case at today's `range` two-stereo code; it
   could be lower for the half-empty rows, or the idle bits could stay idle in a cheaper code.
2. **Jacob's decision**: the coding no longer depends on a mix's
   width (one codeword per block, one code per row), but the code does depend on the row in
   `range` / `direct` (fill) and on the parity total in `standard` / `clear`.  That is one
   error-protection code for every mix of a block; whether a mixed row may
   ship is still Jacob's call.
3. **Side info on positions 0 and 1 whatever their width**: kept for bit-identity, it costs a
   stereo mix at position 2+ two bits when positions 0 / 1 are mono.  Giving the descriptor's two
   slots to the first two *stereo* mixes would save them; it would change no 2026 row only if a
   mono encoder's side info is always 0 (not checked).  `direct`'s fields carry zeros.
4. **A client list of valid rows**: the API validates; `layouts::offered(mode, radio)` exists but
   is not a tree field (the web UI's layout editor would need it or the same table in JS).
5. **`range`'s stereo codec off the direct decode for 4 blocks after silence** (§6): on the 2026
   rows too; worth a look on its own.
6. **Pre-existing build failures, unchanged here**: the Teensy 4.1 pack's *dev* image overflows
   ITCM by 10 636 bytes and the Pico 2 rack / pack images overflow RAM (`.bss` by 5 468 / 81 036
   bytes), identically on 318a1cf1 [built on both trees].  The Teensy 4.1 release images link.
7. **`profiles::find` cost**: a linear scan over 462 entries per lookup; an index by (family,
   row) would make it constant if it shows up on the pack's audio task.
8. The ~2 Mb/s block and radio are PROVISIONAL; nothing at 2 Mb/s has run on a radio.

## 9. Design constraints, as applied

- Every layout is a fixed table row with a stable id, chosen by the operator as part of the
  carrier's link profile; no run-time slot packing.
- One codeword per block on every row of every BCH mode; no code chosen per mix width; one
  modulation per carrier.
- Software never chooses or suggests a row from what mixes are for:
  the API refuses only what cannot go on air; `layouts::offered` lists in id order.

## 10. Reproducing

```sh
cargo test --release --target aarch64-apple-darwin -p osrf-link-mode layout_table -- --nocapture
cargo test --release --target aarch64-apple-darwin -p osrf-audio every_row -- --nocapture
cargo test --release --target aarch64-apple-darwin -p osrf-audio-runtime mixed_rows -- --include-ignored --nocapture
OSRF_PROFILE=$PWD/configs/teensy41_pack_si4463_div.toml cargo build --release --target thumbv7em-none-eabihf -p osrf-profile-teensy41-audio-app
```

## Appendix: every row

| id | row | `standard` | `low_latency` | `direct` | `range` | `clear` |
|---:|---|---|---|---|---|---|
|   0 | SS       | 302 1+2 (8,3)+4 | 288 1+2 | 303 1+2 (9,3)+4 | 303 1+2 (9,7)+8 | 302 1+2 (8,3)+4 |
|   1 | MMMM     | 300 1+2 (8,3)+4 | 304 2 | 303 1+2 (9,3)+4 | 303 1+2 (9,7)+0 | 300 1+2 (8,3)+4 |
|   2 | S        | 159 1+2 (7,2)+0 | 152 1+2 | 152 1+2 (8,1)+0 | 148 1+2 (8,3)+0 | 159 1+2 (7,2)+0 |
|   3 | M        | 87 1+2 (7,1)+0 | 88 1+2 | 87 1+2 (7,1)+0 | 86 1+2 (7,2)+0 | 87 1+2 (7,1)+0 |
|   4 | MM       | 158 1+2 (7,2)+0 | 160 1+2 | 208 1+2 (8,7)+8 | 192 1+2 (8,7)+8 | 158 1+2 (7,2)+0 |
|   5 | SM       | 230 1+2 (7,3)+0 | 224 1+2 | 279 1+2 (9,7)+8 | 244 1+2 (8,7)+8 | 230 1+2 (8,2)+5 |
|   6 | MS       | 230 1+2 (7,3)+0 | 224 1+2 | 279 1+2 (9,7)+8 | 244 1+2 (8,7)+8 | 230 1+2 (8,2)+5 |
|   7 | MMM      | 229 1+2 (7,3)+0 | 232 1+2 | 279 1+2 (9,7)+8 | 248 1+2 (8,7)+8 | 229 1+2 (7,3)+0 |
|   8 | SMM      | 301 1+2 (8,3)+4 | 296 1+2 | 303 1+2 (9,3)+4 | 303 1+2 (9,7)+4 | 301 1+2 (8,3)+4 |
|   9 | MSM      | 301 1+2 (8,3)+4 | 296 1+2 | 303 1+2 (9,3)+4 | 303 1+2 (9,7)+4 | 301 1+2 (8,3)+4 |
|  10 | MMS      | 303 1+2 (8,3)+4 | 298 1+2 | 303 1+2 (9,3)+2 | 303 1+2 (9,7)+2 | 303 1+2 (8,3)+4 |
|  11 | SSM      | 373 2 (8,4)+3 | 360 2 | 407 2 (9,7)+8 | 359 2 (9,7)+8 | 373 2 (8,4)+3 |
|  12 | SMS      | 375 2 (8,4)+3 | 362 2 | 409 2 (9,7)+8 | 361 2 (9,7)+8 | 375 2 (8,4)+3 |
|  13 | MSS      | 375 2 (8,4)+3 | 362 2 | 409 2 (9,7)+8 | 361 2 (9,7)+8 | 375 2 (8,4)+3 |
|  14 | SMMM     | 372 2 (8,4)+3 | 368 2 | 407 2 (9,7)+8 | 363 2 (9,7)+8 | 372 2 (8,4)+3 |
|  15 | MSMM     | 372 2 (8,4)+3 | 368 2 | 407 2 (9,7)+8 | 363 2 (9,7)+8 | 372 2 (8,4)+3 |
|  16 | MMSM     | 374 2 (8,4)+3 | 370 2 | 409 2 (9,7)+8 | 365 2 (9,7)+8 | 374 2 (8,4)+3 |
|  17 | MMMS     | 374 2 (8,4)+3 | 370 2 | 409 2 (9,7)+8 | 365 2 (9,7)+8 | 374 2 (8,4)+3 |
|  18 | MMMMM    | 371 2 (8,4)+3 | 376 2 | 407 2 (9,7)+8 | 367 2 (9,7)+8 | 371 2 (8,4)+3 |
|  19 | SSS      | 447 2 (8,5)+2 | 426 2 | 473 2 (9,7)+8 | 413 2 (9,7)+8 | 447 2 (8,5)+2 |
|  20 | SSMM     | 444 2 (8,5)+2 | 432 2 | 471 2 (9,7)+8 | 415 2 (9,7)+8 | 444 2 (8,5)+2 |
|  21 | SMSM     | 446 2 (8,5)+2 | 434 2 | 473 2 (9,7)+8 | 417 2 (9,7)+8 | 446 2 (8,5)+2 |
|  22 | SMMS     | 446 2 (8,5)+2 | 434 2 | 473 2 (9,7)+8 | 417 2 (9,7)+8 | 446 2 (8,5)+2 |
|  23 | MSSM     | 446 2 (8,5)+2 | 434 2 | 473 2 (9,7)+8 | 417 2 (9,7)+8 | 446 2 (8,5)+2 |
|  24 | MSMS     | 446 2 (8,5)+2 | 434 2 | 473 2 (9,7)+8 | 417 2 (9,7)+8 | 446 2 (8,5)+2 |
|  25 | MMSS     | 448 2 (8,5)+2 | 436 2 | 475 2 (9,7)+8 | 419 2 (9,7)+8 | 448 2 (8,5)+2 |
|  26 | SMMMM    | 443 2 (8,5)+2 | 440 2 | 471 2 (9,7)+8 | 419 2 (9,7)+8 | 443 2 (8,5)+2 |
|  27 | MSMMM    | 443 2 (8,5)+2 | 440 2 | 471 2 (9,7)+8 | 419 2 (9,7)+8 | 443 2 (8,5)+2 |
|  28 | MMSMM    | 445 2 (8,5)+2 | 442 2 | 473 2 (9,7)+8 | 421 2 (9,7)+8 | 445 2 (8,5)+2 |
|  29 | MMMSM    | 445 2 (8,5)+2 | 442 2 | 473 2 (9,7)+8 | 421 2 (9,7)+8 | 445 2 (8,5)+2 |
|  30 | MMMMS    | 445 2 (8,5)+2 | 442 2 | 473 2 (9,7)+8 | 421 2 (9,7)+8 | 445 2 (8,5)+2 |
|  31 | MMMMMM   | 442 2 (8,5)+2 | 448 2 | 471 2 (9,7)+8 | 423 2 (9,7)+8 | 442 2 (8,5)+2 |
|  32 | SSSM     | 518 2 (9,5)+4 | 498 2 | 544 2 (10,7)+8 | 469 2 (9,7)+8 | 518 2 (9,5)+4 |
|  33 | SSMS     | 518 2 (9,5)+4 | 498 2 | 544 2 (10,7)+8 | 469 2 (9,7)+8 | 518 2 (9,5)+4 |
|  34 | SMSS     | 520 2 (9,5)+4 | 500 2 | 546 2 (10,7)+8 | 471 2 (9,7)+8 | 520 2 (9,5)+4 |
|  35 | MSSS     | 520 2 (9,5)+4 | 500 2 | 546 2 (10,7)+8 | 471 2 (9,7)+8 | 520 2 (9,5)+4 |
|  36 | SSMMM    | 515 2 (9,5)+4 | 504 2 | 542 2 (10,7)+8 | 471 2 (9,7)+8 | 515 2 (9,5)+4 |
|  37 | SMSMM    | 517 2 (9,5)+4 | 506 2 | 544 2 (10,7)+8 | 473 2 (9,7)+8 | 517 2 (9,5)+4 |
|  38 | SMMSM    | 517 2 (9,5)+4 | 506 2 | 544 2 (10,7)+8 | 473 2 (9,7)+8 | 517 2 (9,5)+4 |
|  39 | SMMMS    | 517 2 (9,5)+4 | 506 2 | 544 2 (10,7)+8 | 473 2 (9,7)+8 | 517 2 (9,5)+4 |
|  40 | MSSMM    | 517 2 (9,5)+4 | 506 2 | 544 2 (10,7)+8 | 473 2 (9,7)+8 | 517 2 (9,5)+4 |
|  41 | MSMSM    | 517 2 (9,5)+4 | 506 2 | 544 2 (10,7)+8 | 473 2 (9,7)+8 | 517 2 (9,5)+4 |
|  42 | MSMMS    | 517 2 (9,5)+4 | 506 2 | 544 2 (10,7)+8 | 473 2 (9,7)+8 | 517 2 (9,5)+4 |
|  43 | MMSSM    | 519 2 (9,5)+4 | 508 2 | 546 2 (10,7)+8 | 475 2 (9,7)+8 | 519 2 (9,5)+4 |
|  44 | MMSMS    | 519 2 (9,5)+4 | 508 2 | 546 2 (10,7)+8 | 475 2 (9,7)+8 | 519 2 (9,5)+4 |
|  45 | MMMSS    | 519 2 (9,5)+4 | 508 2 | 546 2 (10,7)+8 | 475 2 (9,7)+8 | 519 2 (9,5)+4 |
|  46 | SMMMMM   | 514 2 (9,5)+4 | 512 2 | 542 2 (10,7)+8 | 475 2 (9,7)+8 | 514 2 (9,5)+4 |
|  47 | MSMMMM   | 514 2 (9,5)+4 | 512 2 | 542 2 (10,7)+8 | 475 2 (9,7)+8 | 514 2 (9,5)+4 |
|  48 | MMSMMM   | 516 2 (9,5)+4 | 514 2 | 544 2 (10,7)+8 | 477 2 (9,7)+8 | 516 2 (9,5)+4 |
|  49 | MMMSMM   | 516 2 (9,5)+4 | 514 2 | 544 2 (10,7)+8 | 477 2 (9,7)+8 | 516 2 (9,5)+4 |
|  50 | MMMMSM   | 516 2 (9,5)+4 | 514 2 | 544 2 (10,7)+8 | 477 2 (9,7)+8 | 516 2 (9,5)+4 |
|  51 | MMMMMS   | 516 2 (9,5)+4 | 514 2 | 544 2 (10,7)+8 | 477 2 (9,7)+8 | 516 2 (9,5)+4 |
|  52 | MMMMMMM  | 513 2 (9,5)+4 | 520 2 | 542 2 (10,7)+8 | 479 2 (9,7)+8 | 513 2 (9,5)+4 |
|  53 | SSSS     | 592 2 (9,6)+2 | 564 2 | 610 2 (10,7)+8 | 530 2 (10,7)+8 | 592 2 (9,6)+2 |
|  54 | SSSMM    | 589 2 (9,6)+2 | 570 2 | 608 2 (10,7)+8 | 532 2 (10,7)+8 | 589 2 (9,6)+2 |
|  55 | SSMSM    | 589 2 (9,6)+2 | 570 2 | 608 2 (10,7)+8 | 532 2 (10,7)+8 | 589 2 (9,6)+2 |
|  56 | SSMMS    | 589 2 (9,6)+2 | 570 2 | 608 2 (10,7)+8 | 532 2 (10,7)+8 | 589 2 (9,6)+2 |
|  57 | SMSSM    | 591 2 (9,6)+2 | 572 2 | 610 2 (10,7)+8 | 534 2 (10,7)+8 | 591 2 (9,6)+2 |
|  58 | SMSMS    | 591 2 (9,6)+2 | 572 2 | 610 2 (10,7)+8 | 534 2 (10,7)+8 | 591 2 (9,6)+2 |
|  59 | SMMSS    | 591 2 (9,6)+2 | 572 2 | 610 2 (10,7)+8 | 534 2 (10,7)+8 | 591 2 (9,6)+2 |
|  60 | MSSSM    | 591 2 (9,6)+2 | 572 2 | 610 2 (10,7)+8 | 534 2 (10,7)+8 | 591 2 (9,6)+2 |
|  61 | MSSMS    | 591 2 (9,6)+2 | 572 2 | 610 2 (10,7)+8 | 534 2 (10,7)+8 | 591 2 (9,6)+2 |
|  62 | MSMSS    | 591 2 (9,6)+2 | 572 2 | 610 2 (10,7)+8 | 534 2 (10,7)+8 | 591 2 (9,6)+2 |
|  63 | MMSSS    | 593 2 (9,6)+2 | 574 2 | 612 2 (10,7)+8 | 536 2 (10,7)+8 | 593 2 (9,6)+2 |
|  64 | SSMMMM   | 586 2 (9,6)+2 | 576 2 | 606 2 (10,7)+8 | 534 2 (10,7)+8 | 586 2 (9,6)+2 |
|  65 | SMSMMM   | 588 2 (9,6)+2 | 578 2 | 608 2 (10,7)+8 | 536 2 (10,7)+8 | 588 2 (9,6)+2 |
|  66 | SMMSMM   | 588 2 (9,6)+2 | 578 2 | 608 2 (10,7)+8 | 536 2 (10,7)+8 | 588 2 (9,6)+2 |
|  67 | SMMMSM   | 588 2 (9,6)+2 | 578 2 | 608 2 (10,7)+8 | 536 2 (10,7)+8 | 588 2 (9,6)+2 |
|  68 | SMMMMS   | 588 2 (9,6)+2 | 578 2 | 608 2 (10,7)+8 | 536 2 (10,7)+8 | 588 2 (9,6)+2 |
|  69 | MSSMMM   | 588 2 (9,6)+2 | 578 2 | 608 2 (10,7)+8 | 536 2 (10,7)+8 | 588 2 (9,6)+2 |
|  70 | MSMSMM   | 588 2 (9,6)+2 | 578 2 | 608 2 (10,7)+8 | 536 2 (10,7)+8 | 588 2 (9,6)+2 |
|  71 | MSMMSM   | 588 2 (9,6)+2 | 578 2 | 608 2 (10,7)+8 | 536 2 (10,7)+8 | 588 2 (9,6)+2 |
|  72 | MSMMMS   | 588 2 (9,6)+2 | 578 2 | 608 2 (10,7)+8 | 536 2 (10,7)+8 | 588 2 (9,6)+2 |
|  73 | MMSSMM   | 590 2 (9,6)+2 | 580 2 | 610 2 (10,7)+8 | 538 2 (10,7)+8 | 590 2 (9,6)+2 |
|  74 | MMSMSM   | 590 2 (9,6)+2 | 580 2 | 610 2 (10,7)+8 | 538 2 (10,7)+8 | 590 2 (9,6)+2 |
|  75 | MMSMMS   | 590 2 (9,6)+2 | 580 2 | 610 2 (10,7)+8 | 538 2 (10,7)+8 | 590 2 (9,6)+2 |
|  76 | MMMSSM   | 590 2 (9,6)+2 | 580 2 | 610 2 (10,7)+8 | 538 2 (10,7)+8 | 590 2 (9,6)+2 |
|  77 | MMMSMS   | 590 2 (9,6)+2 | 580 2 | 610 2 (10,7)+8 | 538 2 (10,7)+8 | 590 2 (9,6)+2 |
|  78 | MMMMSS   | 590 2 (9,6)+2 | 580 2 | 610 2 (10,7)+8 | 538 2 (10,7)+8 | 590 2 (9,6)+2 |
|  79 | SMMMMMM  | 585 2 (9,6)+2 | 584 2 | 606 2 (10,7)+8 | 538 2 (10,7)+8 | 585 2 (9,6)+2 |
|  80 | MSMMMMM  | 585 2 (9,6)+2 | 584 2 | 606 2 (10,7)+8 | 538 2 (10,7)+8 | 585 2 (9,6)+2 |
|  81 | MMSMMMM  | 587 2 (9,6)+2 | 586 2 | 608 2 (10,7)+8 | 540 2 (10,7)+8 | 587 2 (9,6)+2 |
|  82 | MMMSMMM  | 587 2 (9,6)+2 | 586 2 | 608 2 (10,7)+8 | 540 2 (10,7)+8 | 587 2 (9,6)+2 |
|  83 | MMMMSMM  | 587 2 (9,6)+2 | 586 2 | 608 2 (10,7)+8 | 540 2 (10,7)+8 | 587 2 (9,6)+2 |
|  84 | MMMMMSM  | 587 2 (9,6)+2 | 586 2 | 608 2 (10,7)+8 | 540 2 (10,7)+8 | 587 2 (9,6)+2 |
|  85 | MMMMMMS  | 587 2 (9,6)+2 | 586 2 | 608 2 (10,7)+8 | 540 2 (10,7)+8 | 587 2 (9,6)+2 |
|  86 | MMMMMMMM | 584 2 (9,6)+2 | 592 2 | 606 2 (10,7)+8 | 542 2 (10,7)+8 | 584 2 (9,6)+2 |
|  87 | SSSSM    | - | - | - | 586 2 (10,7)+8 | - |
|  88 | SSSMS    | - | - | - | 586 2 (10,7)+8 | - |
|  89 | SSMSS    | - | - | - | 586 2 (10,7)+8 | - |
|  90 | SMSSS    | - | - | - | 588 2 (10,7)+8 | - |
|  91 | MSSSS    | - | - | - | 588 2 (10,7)+8 | - |
|  92 | SSSMMM   | - | - | - | 588 2 (10,7)+8 | - |
|  93 | SSMSMM   | - | - | - | 588 2 (10,7)+8 | - |
|  94 | SSMMSM   | - | - | - | 588 2 (10,7)+8 | - |
|  95 | SSMMMS   | - | - | - | 588 2 (10,7)+8 | - |
|  96 | SMSSMM   | - | - | - | 590 2 (10,7)+8 | - |
|  97 | SMSMSM   | - | - | - | 590 2 (10,7)+8 | - |
|  98 | SMSMMS   | - | - | - | 590 2 (10,7)+8 | - |
|  99 | SMMSSM   | - | - | - | 590 2 (10,7)+8 | - |
| 100 | SMMSMS   | - | - | - | 590 2 (10,7)+8 | - |
| 101 | SMMMSS   | - | - | - | 590 2 (10,7)+8 | - |
| 102 | MSSSMM   | - | - | - | 590 2 (10,7)+8 | - |
| 103 | MSSMSM   | - | - | - | 590 2 (10,7)+8 | - |
| 104 | MSSMMS   | - | - | - | 590 2 (10,7)+8 | - |
| 105 | MSMSSM   | - | - | - | 590 2 (10,7)+8 | - |
| 106 | MSMSMS   | - | - | - | 590 2 (10,7)+8 | - |
| 107 | MSMMSS   | - | - | - | 590 2 (10,7)+8 | - |
| 108 | MMSSSM   | - | - | - | 592 2 (10,7)+8 | - |
| 109 | MMSSMS   | - | - | - | 592 2 (10,7)+8 | - |
| 110 | MMSMSS   | - | - | - | 592 2 (10,7)+8 | - |
| 111 | MMMSSS   | - | - | - | 592 2 (10,7)+8 | - |
| 112 | SSMMMMM  | - | - | - | 590 2 (10,7)+8 | - |
