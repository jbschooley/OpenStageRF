# Moving `standard`'s 18-24 kHz bits down, 2026-10-15 (lab, then shipped: `standard` = `sb372hf_a`)

`standard` until 2026-10-15 (`sb372rs_m168`: A [8,5,2,2], B [6,4,2,2], 31 bits a group, 372 kb/s plus the 5-bit
resync field) spends 4 bits a group, 48 kb/s, on 18-24 kHz. The question: do those bits do more
below 18 kHz, at the same bits per group, resync field and block layout?

Answer: **measured yes** on everything below 18 kHz, mostly in 12-18 kHz, and **heard as good**
(decision below). Three lab presets drop 18-24 kHz (0 bits in both channels) and move the four
bits down.

## Decision (2026-10-15, Jacob, after the blind listen)

- **`standard`'s stereo codec is now `sb372hf_a`** (A [8,6,3,0] B [6,5,3,0]), branch
  `codec-hf-ship`. **`sb372hf_c`** (A [8,5,4,0] B [7,4,3,0]) is a new link mode, **`clear`**,
  for where the signal is good. `sb372rs_m168` stays as a lab / legacy preset (`presets::LAB`,
  still `sb372rs_m168` and `_fx` in codec-lab); `sb372hf_b` and `_1b` stay lab presets.
- **What was heard** (the blind set below): all four (`standard`, `_a`, `_b`, `_c`) sounded good;
  `_c` slightly better; `_a` and `_b` hard to tell apart. `_a` is the default for robustness:
  it keeps `standard`'s 14 BCH-protected bits a group, where `_c`'s 15 make its codeword fail a
  little more often (5504 against 4916 concealed groups at BER 3e-3, about 12 % more, table
  below), so `_c` goes where the signal is good. The pops in the synth excerpt from 0:46 are
  abrupt test-tone onsets that are in the reference too, not the codec.
- **On air:** the block layout is unchanged (978 kb/s on two stereo mixes, same BCH groups,
  same resync field), but rack and pack must run the same codec: old and new `standard` build
  the same plan, so a pack of the other image would pass every block and decode garbage. So
  `standard` has a new link-profile family (5, profiles `0x0500`-`0x0503`; family 0 retired)
  and `clear` has family 4 (`0x0400`-`0x0403`): an old pack mutes on the new rack ("Unsupported
  0500") and a new pack on an old rack. `docs/link/mode_profile_id.md` MP10, PLATFORM_PLAN D63.
- `clear` is chosen by the operator (rack menu, control API, config `link_modes`); with no
  pack-to-rack link nothing switches it automatically (MP10).
- The mono codec (`sb192m_m168`) is unchanged in both modes.

Link check of the shipped modes (codec-lab `link --pack`, measured on the host, `codec-hf-ship`;
"old" = `--mode standard --stereo sb372rs_m168`), segSNR FF / CoE, concealed groups FF:

| condition | `standard` (`_a`) | `clear` (`_c`) | old `standard` |
|---|---|---|---|
| clean | 36.4 / 37.5 | 36.9 / 38.3 | 35.8 / 37.6 |
| BER 1e-3 | 35.1 / 36.4, 208 | 35.6 / 37.0, 216 | 34.6 / 36.4, 208 |
| BER 3e-3 | 26.6 / 26.8, 4916 | 26.0 / 26.2, 5504 | 26.3 / 26.7, 4916 |
| 20 ms fades (`--loss 0.000167 --burst 60`) | 35.2 / 36.2, 6720 | 35.7 / 37.0, 6720 | 34.6 / 36.3, 6720 |

All at 978 kb/s. Four mono mixes are identical in both modes (same mono codec): 28.9 dB, 3060
concealed at BER 1e-3. A board run of the same is the bench plan in
`~/osrf_soak/bench_20261015_hfship/README.txt`.

Tags: **measured** = codec-lab on the host, this branch; **calc** = arithmetic only.
No board was run.

## Drop-in (measured)

The block layout depends on the codec only through its bits per group (31), its resync field (5)
and the BCH-protected band-0 bits (`LinkMode::bch`, `Codec::protected_ranges`). Every candidate
keeps 31 bits and 5 resync bits. `sb372hf_a`/`_b` keep band 0 at A 8 + B 6 = 14 protected bits;
`sb372hf_c` protects 15 (B band 0 is 7 bits): the BCH data grows 77 -> 81 bits, same (7, 2) code,
same parity, same block (calc: 81 + 14 <= 127). `codec-lab link --mode standard --pack --stereo
<preset>` (new lab option) runs each through the real transmitter, BlockPlan, receiver and pack
path: air rate 978 kb/s for all four, same as `standard`.

Bit errors through that path (segSNR, Final Frontier / Creation of Earth, measured):

| stereo codec | BER 1e-3 | BER 3e-3 | concealed groups at 3e-3 (FF) |
|---|---|---|---|
| standard | 34.6 / 36.4 | 26.3 / 26.7 | 4916 |
| sb372hf_a | 35.1 / 36.4 | 26.6 / 26.8 | 4916 |
| sb372hf_b | 35.1 / 36.4 | 26.6 / 26.7 | 4916 |
| sb372hf_c | 35.6 / 37.0 | 26.0 / 26.2 | 5504 (the longer codeword fails a little more often) |

## Candidates

All `standard` otherwise (mixed 16+8 tree, 0.54 ms, floor -18, adaptive stereo, resync field).

| preset | A (0-6/6-12/12-18/18-24 kHz) | B | where the 4 bits went |
|---|---|---|---|
| `standard` | 8,5,2,2 | 6,4,2,2 | - |
| `sb372hf_a` | 8,6,3,0 | 6,5,3,0 | one to each 6-12 and 12-18 kHz band |
| `sb372hf_b` | 8,6,4,0 | 6,4,3,0 | three to 12-18 kHz, one to A 6-12 kHz (keeps the 8 kHz gain) |
| `sb372hf_c` | 8,5,4,0 | 7,4,3,0 | three to 12-18 kHz, one to B 0-6 kHz |
| `sb372hf_1b` | 8,5,3,1 | 6,4,3,1 | 1-bit top bands (reference; worse, see below) |

The brief's examples A [8,6,2,1] / B [6,4,2,1] and A [8,6,3,0] / B [6,5,2,0] are 30 bits, not 31:
freeing one bit a channel frees two, and dropping the band frees four. `sb372hf_a` is the second
with the fourth bit in B's 12-18 kHz band.

How they were picked (measured, fixed point): a sweep of all 147 allocations with 0 or 1 bit in
each top band and the freed bits anywhere in A 6-12, A 12-18, B 0-6, B 6-12, B 12-18 kHz (A's
band 0 is already 8 bits, the fixed-point codec's limit), on the four tracks below, scored on
segSNR and band NMR (`codec-lab report`, `LAB_BANDS=1`). Findings:

- **Bits in 12-18 kHz move the needle most.** `standard`'s 12-18 kHz band is its worst band
  everywhere (2 bits: noise only ~6 dB under the signal there on dense music). Every allocation
  that gives that band 3-4 bits gains 2-9 dB of worst-band NMR on FF, CoE and the synth;
  allocations that put all four bits into 0-12 kHz (e.g. A [8,7,2,0] B [6,6,2,0]) gain ~0 on
  FF, WC and CoE.
- **1-bit top bands are worse than none.** On the synth all 15 allocations with 1-bit top bands
  had a worse worst-band NMR than `standard` (+2..+4 dB), where 0-bit ones with bits in 12-18 kHz
  gained 5.8-7.8 dB (`sb372hf_1b`'s 12-18 kHz NMR -13.5 dB against -23.4..-24.3 for `_a/_b/_c`), and
  they keep little of 18-24 kHz (its band NMR +4..+7 dB over `standard`, dropped +5..+10). A 1-bit coder's noise leaks into 12-18 kHz through the 8-tap split, and
  it cannot code 18-24 kHz well enough to cancel the tree's aliasing (tones below).
- 0-6 kHz: only B can grow (to 8 bits). One bit there (`_c`) buys ~2 dB of A-weighted NMR
  on the dense tracks, nothing at 8 kHz.

## Measurements (fixed point `_fx`, measured)

Tracks: FF = Final Frontier, WC = Winter Circle, CoE = Creation of Earth (45 s each,
`~/Documents/codec_listen/*_ref.wav`), syn = the 97 s synth reference (pads, electric piano,
sines, supersaws, sub bass; `codec_listen/mono_blind/synth_parts.txt`). Metrics from
`tools/codec_lab/spectral_metrics.py` on `codec-lab run` outputs: 20 ms frames, both channels;
band NMR = noise / signal in a 6 kHz band (FFT bands, not the codec's tree), active frames;
"12-18 bright" = 12-18 kHz NMR over the 10 % of frames with the most 12-18 kHz energy share
(cymbals, sibilance, bright synths); A-weighted over 20 Hz-20 kHz. FF / WC / CoE / syn:

| codec | segSNR | segSNR <18 kHz | worst band 0-18k | NMR 6-12 | NMR 12-18 | 12-18 bright | A-wtd seg NMR | A-wtd, quietest fifth |
|---|---|---|---|---|---|---|---|---|
| standard | 36.0 / 43.2 / 38.0 / 42.4 | 36.2 / 44.0 / 38.0 / 43.0 | -6.5 / -2.1 / -5.8 / -15.0 | -17.6 / -18.8 / -15.2 / -22.5 | -6.5 / -2.1 / -6.3 / -16.2 | -6.6 / -4.6 / -7.3 / -16.1 | -33.0 / -43.7 / -35.9 / -42.5 | -38.4 / -41.7 / -37.5 / -45.0 |
| sb372hf_a | 36.7 / 41.7 / 37.9 / 41.2 | 37.3 / 43.9 / 38.4 / 43.7 | -11.4 / -3.7 / -11.2 / -18.8 | -20.8 / -22.5 / -17.4 / -24.4 | -11.6 / -3.7 / -12.7 / -23.4 | -10.8 / -3.7 / -12.4 / -22.2 | -33.8 / -43.5 / -36.1 / -43.2 | -38.6 / -41.0 / -37.6 / -45.3 |
| sb372hf_b | 36.6 / 41.7 / 37.8 / 41.3 | 37.3 / 43.9 / 38.3 / 43.9 | -12.4 / -4.1 / -11.2 / -19.2 | -19.1 / -21.2 / -15.9 / -24.3 | -12.7 / -4.1 / -12.7 / -24.3 | -12.4 / -4.1 / -13.1 / -24.2 | -33.6 / -43.4 / -36.0 / -43.3 | -38.6 / -41.0 / -37.6 / -45.4 |
| sb372hf_c | 37.3 / 41.8 / 38.7 / 41.3 | 38.0 / 44.1 / 39.4 / 43.8 | -12.5 / -4.1 / -11.2 / -18.6 | -19.2 / -21.2 / -16.4 / -23.4 | -12.6 / -4.1 / -12.5 / -23.7 | -12.4 / -4.1 / -12.9 / -24.2 | -35.2 / -44.2 / -37.7 / -43.3 | -40.2 / -41.5 / -39.3 / -45.6 |
| sb372hf_1b | 36.5 / 42.1 / 37.9 / 41.6 | 37.0 / 43.9 / 38.2 / 43.4 | -10.9 / -4.0 / -9.9 / -12.3 | -18.4 / -20.1 / -15.5 / -23.0 | -10.9 / -4.0 / -10.3 / -13.5 | -10.7 / -3.8 / -11.9 / -22.1 | -33.4 / -43.5 / -36.0 / -42.7 | -38.5 / -40.9 / -37.5 / -44.0 |

0-6 kHz band NMR is unchanged (within 0.3 dB) except `_c` (-1.2 / -0.1 / -1.3 / 0.0 dB, better).
The full-band segSNR drop on WC and syn (1.1-1.5 dB) is above 18 kHz: below 18 kHz it is
unchanged or better (second column). On WC, which has almost nothing above 18 kHz, what is lost
is the tree's own alias images there (next section), not music.

Synth parts, A-weighted noise (dBFS):

| part | standard | _a | _b | _c |
|---|---|---|---|---|
| 8 kHz sine, -30 dBFS | -80.6 | -84.1 | -84.1 | -80.6 |
| 12 kHz sine, -36 dBFS | -83.0 | -93.5 | -95.5 | -95.5 |
| supersaw stabs, then soft chord | -56.5 | -57.2 | -57.4 | -57.3 |
| bright pad (-28 dBFS) | -63.5 | -63.7 | -63.6 | -63.7 |
| soft dark pad / very soft pad | -80.7 / -86.3 | -81.0 / -86.4 | -81.0 / -86.4 | -81.4 / -86.7 |
| soft electric piano | -96.5 | -96.3 | -96.3 | -96.6 |
| 1 kHz sine, -30 dBFS | -97.4 | -92.7 | -92.7 | -92.7 |

The 1 kHz line is not noise: the error is at 1 kHz itself, ~-60 dB under the tone, i.e. a
0.01 dB gain/phase deviation. With band 3 gone the first 16-tap split's power complement is not
exact at 1 kHz (measured on the error spectrum).

### Under loss (codec-lab `report`, measured, segSNR FF / WC / CoE)

| codec | 5 ms fades (`--loss 0.000167 --burst 60`) | 1 % random groups |
|---|---|---|
| standard | 33.3 / 40.0 / 35.0 | 18.0 / 19.4 / 17.4 |
| sb372hf_a | 33.8 / 38.6 / 34.9 | 18.2 / 19.5 / 17.6 |
| sb372hf_b | 33.8 / 38.6 / 34.8 | 18.2 / 19.5 / 17.6 |
| sb372hf_c | 34.4 / 38.7 / 35.6 | 18.3 / 19.5 / 17.6 |

(WC under fades: about its clean difference, 1.5 dB, which is above 18 kHz.) The resync field now cycles over the coded
bands only (6 for these presets), so each band's step comes back every 6 blocks instead of 8.

## What is lost above 18 kHz, and the low-pass

**Energy there in the reference tracks (measured):** >18 kHz is -55.8 / -78.9 / -66.5 / -66.3
dBFS (FF / WC / CoE / syn), 44 / 56 / 55 / 38 dB under the whole signal (A-weighted to 20 kHz:
47 / 63 / 59 / 46 dB under).

**The low-pass is the filter tree itself** (tones at -12 dBFS, measured, `_a`; a 1-bit top
band, A [8,6,2,1] B [6,5,2,1], measured the same to 0.2 dB up to 21 kHz):

| tone | 15 k | 16 k | 17 k | 17.5 k | 18.5 k | 19 k | 19.5 k | 20 k | 21 k | 22 k |
|---|---|---|---|---|---|---|---|---|---|---|
| gain, dB | -0.1 | -0.8 | -2.6 | -4.1 | -8.5 | -11.7 | -15.8 | -21.2 | -37.5 | -59.6 |
| strongest other component, dB rel. tone | -20 @21k | -12 @20k | -8 @19k | -7 @18.5k | -6 @17.5k | -7 @17k | -8 @16.5k | -10 @16k | -18 @15k | -19 @2k |

So -3 dB at about 17.2 kHz, a gentle roll-off by itself: the 8-tap second stage's transition
band. A tone above 18 kHz also leaves an **alias mirrored about 18 kHz** (and about 12 kHz for
22 kHz -> 2 kHz): with band 3 silent, the tree's alias cancellation is gone. `standard` keeps every
such component under -31 dB. A low tone also leaves an image at 24 kHz - f (1 kHz -> 23 kHz at
-43 dB rel.), above hearing.

On music (`codec-lab qmf --taps 168 --zero 3`, the tree alone, linear; the response to the
content above 17 kHz, measured below 16.5 kHz): FF -73 dBFS (-80 A-weighted), CoE -83, syn -84,
WC -94 dBFS. FF's A-weighted codec noise is -46 dBFS, so the alias sits ~34 dB under it
(both A-weighted). A fixed
encoder-side pre-filter (6th-order elliptic, 18 kHz, 60 dB stop band; scipy, not in the codec)
took FF's alias to -99 dBFS in the same test. **Not implemented**: the reference tracks don't
need it. Material with strong
content above 19 kHz (test tones, some synths, hot cymbals) would show the alias; if the ear
finds it, that pre-filter (encoder only, no bitstream change) is the fix.

## CPU (host ratio, measured; boards not run)

`codec-lab time` (new: host ns per group, best of 9), FF and WC:

| codec | encoder vs standard | decoder vs standard |
|---|---|---|
| sb372hf_a | 0.89 / 0.90 | 0.82 / 0.83 |
| sb372hf_b | 0.89 / 0.88 | 0.83 / 0.83 |
| sb372hf_c | 0.89 / 0.88 | 0.83 / 0.83 |

A 0-bit band skips its band coder (2 of 8 coders gone; their predictors are the short ones), so
both ends get cheaper. Host ratios are an estimate for the RP2350 / RT1062, not a measurement.
`standard`'s own cost: one compare per band per group (`n == 0`) and the resync band mapping
once per block; host timing of `standard` repeated within 1.2 % run to run. Not measured on a board.

## Code (this branch)

- 0-bit bands in both codecs: the band codes nothing and decodes as silence; its coder never
  moves (`BandCoder::encode/decode` in float, the band loops in `fx`), and after a stereo-domain
  switch it is put back to its power-on state (in `fx` its difference-ring position follows the
  coded partner first, or the pair's histories would be mixed out of line).
- The resync field cycles over coded bands (`Config::resync_bands`, `Config::resync_band`). With
  every band coded, as in every shipping preset, it is the old `period % 4|8`.
- Lab presets `sb372hf_a/_b/_c/_1b` (`presets::LAB`). No link mode, no shipping preset changed.
  **[Superseded 2026-10-15, `codec-hf-ship`: `_a` and `_c` are shipping presets (`presets::ALL`)
  for `standard` and `clear`; `sb372rs_m168` moved to `presets::LAB`.]**
- Shipping presets are **bit-identical** to d49-offline 34d9d142: `codec-lab run` outputs of
  `sb372rs_m168` (float and fx), `sb192m_m168_fx`, `sb324as_fx`, `sb384as_t8_fx`, `sb192m_t8_fx`,
  `sb168m_fx` on FF and the synth, clean and at 0.2 % loss, compared byte for byte (measured).
- Tests: `cargo test --target aarch64-apple-darwin -p osrf-codec` (41 pass) incl. new
  `zero_bit_bands_stay_silent_and_the_pair_bit_exact` (fx pair bit-exact through resync, side
  info and L/R -> M/S -> R/L switches, the 0-bit coders never move, four allocations incl. mixed
  0/1-bit), `a_zero_bit_top_band_is_a_low_pass`, `hf_lab_presets_match_the_float_codec_within_a_db`,
  `resync_cycles_over_the_coded_bands`, `zero_bit_band_float_pair_stays_in_step`;
  `-p osrf-audio -p osrf-link-mode -p osrf-audio-runtime` pass.
- codec-lab: `LAB_ONLY` takes any name (overrides included), `time`, `qmf --zero`, `link --stereo`.
- Not done: the C port (`codec-c-port`) has no 0-bit bands; the mono codec (`sb192m_m168`,
  [7,5,2,2]) was not tried; no board build or bench.  **[2026-10-15: the C port has 0-bit
  bands on branch `codec-c-port-hf` (bit-exact against the Rust vectors on the host, xcore
  not run); board images built, not run: see the Decision section.]**

## Constraints kept

Fixed allocations stay fixed, the tree stays a 2-band QMF tree, words fixed width, nothing in
the loss path changed (the resync field is still sent and applied in every block, only the band
order changed). Dropping band 3 is a fixed allocation, not an input filter; the pre-filter above
was not built.

## Blind set

`~/Documents/codec_listen/hf_realloc/`: frontier, wintercircle, creation (45 s), synth (97 s,
`synth_parts.txt`), each `<excerpt>_A..E.wav` shuffled per excerpt + `<excerpt>_REF.wav` +
`<excerpt>_ratings.txt`, README.txt. Lettered: `standard`, `_a`, `_b`, `_c` (all fx) and the
untouched excerpt as a hidden control. Keys: `~/Documents/codec_listen/hf_realloc_key/`. Not rated.

## Recommendation (before the listen; see "Decision" at the top for what was chosen)

On the numbers, **`sb372hf_b`**: the best (or tied) 12-18 kHz band on every track (6-8 dB less
noise there on FF, CoE and the synth), keeps the 8 kHz gain (-3.5 dB) and gives the 12 kHz sine
-12.5 dB, costs nothing measurable below 18 kHz, and both ends get cheaper. `_c` trades the 8 kHz
gain for ~2 dB A-weighted on dense material. Ship nothing until the ear agrees: the cost is a
~17 kHz bandwidth and the alias on hot >19 kHz content.

## Reproduce

```
cargo codec-lab list | grep sb372hf
LAB_BANDS=1 LAB_ONLY=sb372rs_m168_fx,sb372hf_b_fx,'sb372rs_m168~A8.6.3.0~B6.5.3.0_fx' cargo codec-lab report in.wav
cargo codec-lab run in.wav --codec sb372hf_b_fx --out out.wav
tools/codec_lab/spectral_metrics.py in.wav std=std.wav hfb=out.wav [--parts synth_parts.txt]
cargo codec-lab qmf in.wav --taps 168 --zero 3 --out tree.wav
cargo codec-lab time in.wav --codecs sb372rs_m168_fx,sb372hf_b_fx --reps 9
cargo codec-lab link in.wav --mode standard --pack --ber 0.001 --stereo sb372hf_b
```
