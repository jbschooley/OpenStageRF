# A cheaper noise-shaped encoder (`_ns`), 2026-10-15 (lab; `_nsc` shipped 2026-10-17)

Question (Jacob, 2026-10-15): make `_ns` (in-band noise feedback on band 0, `quality1.md`)
cheaper without making it sound worse, with an eye to the FPGA. On the RT1176's M7 it measured
+5.0k cycles per stereo mix-block on the encoder (17,289 -> 22,292, +29 %; `rt1176-cap-ns`,
CAPACITY.md §6). Target: ≤ +10 % (≤ ~1.7k) with masked NMR within 0.5 dB of `_ns` on every track.

Answer: **met on the proxy; not heard, not run on a board.** `sb372hf_a_nsc` (4th order, the fit
every 64 band samples from a batched autocorrelation, integer per-sample feedback, γ 0.75) is
~1.46k cycles (+8.5 %, estimate) and within 0.06 dB of `_ns` on every reference track (better
on two). The same rewrite with `_ns`'s own arithmetic codes `_ns` bit for bit at ~1.95k.
`_nsc2` (2nd order) is ~1.31k and within 0.30 dB. The cheapest shaping still clearly better
than `standard` is a fixed tilt with no fit at all (`_nst`, ~0.92k): 1.1-3.7 dB better than
`standard`, up to 1.8 dB short of `_ns`.

## Shipped (2026-10-17, branch `ship-nsc` from `next` b9464aca)

Jacob, after the blind listen of `~/Documents/codec_listen/ns_cheap/`: "ns files did sound a
little better, lets ship nsc".  **The rack now encodes `standard` and `clear` stereo mixes with
`sb372hf_a_nsc` / `sb372hf_c_nsc`** (the fixed-point codec with this shaper, as heard; not the
all-integer `_nscx` of `nsc_fixed.md`, which is no cheaper on an M7 with its FPU).  Not run on a
board yet: the bench A/B is to come.

- **What changed.** `LinkMode::stereo_shaped` names a mode's shaped encoder preset
  (`standard`: `SB372HF_A_NSC`, `clear`: `SB372HF_C_NSC`, every other mode `None`);
  `LinkMode::encoder_codec` hands it to the rack.  `osrf-app-audio-link` builds it as
  `MixCodec::SubbandNs` (`SubbandAdpcmNsFx`, built in place by its new `write_at`) wherever the
  rack builds, rebuilds or switches its codecs (`rack_codec`).  The pack's paths still call
  `LinkMode::codec`: packs are untouched.
- **Switch.** Cargo feature `shaped-encoder` of `osrf-app-audio-link` (on in the Teensy profile
  only), and at build time `OSRF_RACK_NS=0` encodes with the plain presets again for an A/B.
  The rack logs which at boot ("rack: noise-shaped encoders (standard, clear stereo) on/off").
  The feature is opt-in because the shapers make every `MixCodec` 4,424 bytes larger (24,080
  against 19,656 on thumbv7em), pack images included: Teensy packs +8 KB bss, Teensy racks
  +16 KB bss and +24 KB text; with it on, the Pico 2 racks `pico2_rack_si4463` and
  `pico2_rack_quad` overflowed RAM by 1,684 bytes (their two codec arrays), so the Pico 2 profile
  stays plain (bench rigs, not the product rack).  The RT1176 rack app (`rt1176_rack_app`, not on
  `next` yet) would turn the feature on when it is merged.
- **Compatibility** (`docs/link/mode_profile_id.md` MP11): the stream, block plan, codec id
  (`stereo_name` stays `sb372hf_a` / `sb372hf_c`), family and profile ids are unchanged, so no
  pairing or pack change.  Tests: `shaped_encoders_code_the_stereo_codecs_stream` (link_mode: the
  shaped preset equals the stereo preset but for `ns_*`), `shaped_encoders_decode_on_a_plain_pack`
  (osrf_audio: 600 of 600 blocks through a plain receiver into the plain fixed-point decoder,
  27.8 / 28.0 dB on a tone, ~98.5 % of groups coded differently from the plain encoder),
  `shaped_in_place_construction_matches_new` (codec); `air_golden` unchanged (it pins the plain
  encoder, which did not change).
- **Which modes.** `standard` and `clear` stereo only.  The listen covered `standard`'s
  `sb372hf_a` (`_c_nsc` shares the code path and scores the same against `_c_ns`, below, but was
  not heard).  Mono mixes (`sb192m_m168`), `low_latency` (`sb384as_t8`, the 8-tap tree), `range`
  (`sb324as`) and HQ keep the plain encoder: no shaped variant was scored or heard on them.
  `direct` is full band (no band 0 to shape).
- **Quality** (masked NMRtot dB, FF / WC / CoE / notes / syn, `masked_nmr.py`, this branch's
  `codec-lab`, measured): `sb372hf_a_nsc_fx` -22.64 / -20.83 / -15.06 / -12.47 / -15.43 and
  `sb372hf_c_nsc_fx` -21.86 / -21.22 / -14.70 / -12.08 / -15.51, the table below to the
  hundredth; the decoded files of all five tracks are byte-identical to `codec-ns-cheap`'s
  (`~N0.75~C1~I~U64`), so standard-fast's codec codes `_nsc` bit for bit.
- **Cost (emulated, `tools/codec_m7count` on this branch, FF from 5 s / synth from 30 s, 1,200
  blocks; estimate).** Model cycles a stereo mix-block, mean (worst block): `sb372hf_a` 13,501 /
  13,494 (13,548 / 13,524), `sb372hf_a_nsc` 15,103 / 15,096 (16,782 / 16,773): +1,602 mean,
  +3.2k on the worst block; `_c` the same to 12 cycles.  M33 build: 12,231 -> 13,668 instructions
  (+1,437).  On the RT1176 board the shaper ran ~1.29x its model (CAPACITY.md §8.2: +1.83k against
  +1.42k), so ~+2.1k a mix-block on the board (estimate).  **Teensy rack** (RT1062 at 600 MHz,
  200k cycles a block; `teensy41_rack_si4463_studioadc`: one carrier, two stereo mixes): ~+4.2k
  mean (2.1 % of a block), ~+8.3k (4.2 %) if both mixes hit a worst block together; with
  `carrier_fit.md`'s method (its 798 MHz fixed 5.8 % and 6.0 % per mix scaled to 7.7 % and 8.0 %
  at 600 MHz, its standard-fast worst encode block ~16.5k plain)
  two mixes go from ~40 % to ~44 % of a block (estimate; that table puts four shaped mixes at
  84 %).  **RT1176** (798 MHz): six shaped mixes ~92 % worst (`carrier_fit.md`, emulated
  encoder); two mixes are far inside.  Nothing here was run on a board.
- **Structure.** `_nsc` keeps the (a)-(h) listed under "Noise-feedback structure" below (the
  shipped code is that code).

Tags: **measured** = codec-lab on the host or the emulated M7 build (below), this branch
(`codec-ns-cheap`, from `codec-quality` d2511a67); **estimate** = cycles from the M7 model;
**calc** = arithmetic only. No board was run, nothing was flashed.

## How the M7 was measured without a board

`tools/codec_m7count`: the fixed-point encoder built for thumbv7em-none-eabihf with the bench
image's profile (opt 3, fat LTO, `arm-dsp`; code at 0, data at 0x2000_0000 like ITCM/DTCM),
run block by block in unicorn over real excerpts (side info, resync field, four groups through
`&mut dyn Encoder`, as `run_codecs` times it). Every executed instruction is counted (measured:
instruction counts are exact for this build). "Model cycles" add an issue cost per instruction
and in-order operand stalls (loads/multiplies 2, FP add/multiply/convert 3, FP multiply-
accumulate 6, `vcmp`->`vmrs` 2). Calibration against the board: the first `_ns` build models at
+4,870 over `standard` against +5,003 measured (x1.03); the absolute totals run ~11 % high
(no dual issue), so **added cycles = model delta x 1.03**, roughly ±15 %. The encoder's output
bits are hashed: the emulated M7 build of the rewritten `_ns` codes what the first build codes
(1,200 blocks of two excerpts, measured), as on the host.

```
tools/codec_m7count/build.sh <target-dir>                     # prints the ELF
python3 tools/codec_m7count/m7count.py ELF in.wav sb372hf_a:0 sb372hf_a_nsc:1 \
    'sb372hf_a_ns:1:O2,C1,I,U64' --blocks 1200 [--buckets ...] [--dump BandShaper4code]
```
(needs `pip install unicorn capstone pyelftools numpy`).

## Where the first build's 5.0k went (measured, model cycles, Final Frontier)

| part | model cycles a block | share |
|---|---|---|
| per-sample autocorrelation update (λ every sample, 5 lags, `..=` loops with bounds checks) | 1,333 | 27 % |
| per-sample feedback filter (4 dependent `vmla`, clamp) + `__aeabi_f2lz` (f32->i64 is a library call) | 896 | 18 % |
| per-sample error update + `__aeabi_l2f` (i64->f32 likewise) | 760 | 16 % |
| per-sample `range()` (the exp2 the quantiser computes again) | 280 | 6 % |
| one closure for all 8 band coders: its full prologue (9 core + 6 FP registers, 224 B of stack) ran for the 6 unshaped bands too | 768 | 16 % |
| encoder loop around it (spills) | 365 | 7 % |
| Levinson refit every 16 band samples, incl. memclr/memcpy of its scratch | 417 | 9 % |
| stereo-switch check | 52 | 1 % |
| **total** | **4,870** (x1.03 = 5.0k) | |

Two shaped band samples a group (band 0 of channels A and B), 8 a block; a refit per channel
every 4 blocks. Per-sample work was 67 %, call overhead 24 %, the Levinson 9 %: updating the LPC
less often could never save more than ~9 %. The host's `codec-lab time` ratio said +5.0 % for
the same code (Apple silicon has the conversions in hardware and a wide core): the host is no
proxy for this (measured: `_ns` 1.050, the variants below 1.014-1.024, noise).

## What changed (the rewrite, bit-exact)

`BandShaper::code` codes a shaped band sample out of line, so the closure stays inline and an
unshaped band costs a test; i32 instead of i64 around the f32 values (the same values); the
range in 32-bit arithmetic (`ns_range`: the table steps x 255 fit 32 bits) and only when the
feedback passes a power-of-two floor of it (the same bound); unrolled loops over constant
orders, exclusive ranges (`0..=p` kept an exhausted flag in every inner loop); no scratch
memclr/memcpy (Levinson's update in place a pair at a time, the same values). `BandCoderFx` is
untouched: a variant of `encode_recon` taking the range made `update` a second call site and
moved the shipping encoder's inlining (+1.5 %, measured); the shipping encoder's instruction
count and bits are unchanged (measured).

Bit-exactness (measured): `codec-lab run` of every shipping preset (float and fixed point, 32)
plus `_ns`, `_c_ns`, `_nsl`, `_c_nsl`, tilt, order 2/8 and every-band overrides on Final
Frontier and the synth: 82 files byte-identical to d2511a67. Test
`rewritten_shaper_codes_what_the_first_build_coded` keeps the first build verbatim and compares
seven configurations group by group through stereo switches.

## Variants (lab overrides, encoder only)

`~U<n>` refit every n band samples (16 = every 4 blocks); `~C1` batched autocorrelation (inputs
kept, every 16 band samples the lag products added at once and the sums decayed by λ^16; `~C2`
every 2nd sample's products); `~I` integer per-sample feedback (taps Q28, errors in sample
units, 64-bit sum); `~Y` channel A only; `~O`, `~N`, `~T` as before (order, γ, tilt).
m7count takes the same letters.

Masked NMRtot dB (lower is better; `masked_nmr.py`, fixed point, measured) FF / WC / CoE /
notes / syn, the worst difference to `_ns` (+ = worse), and added M7 cycles (estimate):

| codec | masked NMRtot | worst vs `_ns` | added cycles |
|---|---|---|---|
| `standard` | -21.21 / -15.01 / -11.98 / -9.83 / -13.11 | +5.52 (WC) | 0 |
| `_ns` (first build) | -22.64 / -20.54 / -15.08 / -12.53 / -15.16 | 0 | 5.0k measured |
| `_ns` rewritten | identical | 0 | **1.95k** |
| `~U32` / `~U64` / `~U128` | within 0.10 of `_ns` on every track | +0.10 / +0.02 / +0.09 | `~U64`: 1.76k |
| `~C1` | -22.65 / -20.49 / -15.05 / -12.66 / -15.59 | +0.05 | |
| `~C1~U64` (f32) | -22.64 / -20.49 / -15.05 / -12.79 / -15.60 | +0.05 | 1.75k |
| `~C1~I~U64` | -22.63 / -20.51 / -15.06 / -12.25 / -15.52 | +0.27 | 1.46k |
| **`_nsc`** = `~N0.75~C1~I~U64` | **-22.64 / -20.83 / -15.06 / -12.47 / -15.43** | **+0.06** | **1.46k** |
| `~N0.8~C1~I~U64` | -22.64 / -21.14 / -15.07 / -12.33 / -15.95 | +0.20 | 1.46k (γ is free) |
| `~O3~C1~I~U64` | -22.63 / -20.40 / -14.95 / -12.60 / -15.37 | +0.13 | 1.40k |
| **`_nsc2`** = `~O2~N0.75~C1~I~U64` | **-22.63 / -20.58 / -15.17 / -12.23 / -15.05** | **+0.30** | **1.31k** |
| `~O2~C1~I~U64` (γ 0.7) | -22.62 / -20.27 / -15.18 / -11.94 / -14.91 | +0.59 | 1.31k |
| `~O1~C1~I~U128` | -22.33 / -18.18 / -14.66 / -11.17 / -14.70 | +2.36 | 1.26k |
| **`_nst`** = `~T0.8~I` (no fit) | **-22.30 / -18.70 / -14.70 / -10.70 / -14.87** | **+1.83** | **0.92k** |
| `~T0.7` / `~T0.9` (f32) | worst +2.28 / +2.82 | | |
| `~C2` | -22.52 / -19.92 / -14.88 / -12.34 / -15.11 | +0.61 | |
| `~Y` (channel A only) | -21.54 / -16.02 / -14.67 / -12.46 / -14.52 | +4.51 | |
| `~N0.5` | worst +1.40 | | |
| a power-of-two feedback bound (tried, removed; testing that floor first and the exact range only past it keeps most of the saving bit-exactly) | CoE +0.35-0.4 in every combination | | |

`clear`: `sb372hf_c_ns` -21.86 / -21.08 / -14.72 / -12.14 / -15.27; `sb372hf_c_nsc` -21.86 /
-21.22 / -14.70 / -12.08 / -15.51 (worst +0.06), 1.46k; `~T0.8~I` on `_c` worst +1.68.

Reading it: **the metric moves ±0.3-0.4 dB on notes and syn between arithmetically equivalent
builds** (`~C1` against `_ns` is the same filter with a different summation order), so
differences that size are not findings. Refit rate does not matter from 16 to 128 band samples;
the batched window equals the running one; integer feedback costs nothing; order 3 is as good
as 4, order 2 close, order 1 and a fixed tilt clearly worse than `_ns` but clearly better than
`standard`; shaping only channel A loses WC (its L/R passages). γ 0.75 is a little better than
0.7 on WC and syn and costs nothing on the M7 (γ^k is applied once per fit); 0.8 more so on
those two and a little worse on notes (quality1.md: higher γ piles noise under the bass), not
chosen.

Synth parts (masked NMRtot, `_ns` / `_nsc` / `_nsc2` / `_nst`): e-piano hard then soft -9.7 /
-9.9 / -9.1 / -8.8; sub-bass drop -0.3 / -0.7 / -0.9 / -1.0; 440 Hz decaying -14.1 / -14.5 /
-14.2 / -13.7; soft dark pad -27.8 / -27.8 / -27.4 / -26.6; sine 3 kHz -37.9 / -35.6 / -37.4 /
-32.8 (all far under the mask). No part worse than `standard`.

Under loss (`codec-lab link --mode standard --pack --stereo`, FF, measured): concealment and
correction identical to `standard` and `_ns` (BER 1e-3: 208 concealed, 22,285 fixed);
segSNR clean / BER 1e-3: `standard` 36.4 / 35.1, `_ns` 34.2 / 33.2, `_nsc` 33.8 / 32.9,
`_nsc2` 33.8 / 32.9, `_nst` 32.9 / 32.2 (the clean differences carried over).

Not done, and why: (d) a cheaper solver or table for Levinson: at `~U64` the whole refit is ~80
cycles a block (estimate), nothing to win on the M7; (e) a tilt chosen from band-energy ratios:
order 1 (a tilt fitted from the band's own r1/r0) scores the same as the fixed tilt, so choosing
a tilt adaptively buys nothing; energy ratios across bands would also leave 1.45(d) (below);
(f) power-of-two γ: no cost difference on the M7 (γ^k once per fit); on an FPGA it is a
constant multiplier either way; (g) sharing multiplies with the quantiser loop: the
quantiser's predictor runs on the reconstruction with its own coefficients, nothing to share;
merging the loops would mean editing the shipping `BandCoderFx` (whose inlining already moved
once, above) for ~10 cycles a sample; inlining the shaper into the band loop was tried and was
worse (the closure stopped inlining).

## FPGA notes (calc unless marked)

Per stereo mix: two shaped band samples per group, 24,000 a second (12 kHz x 2 channels).

| | per shaped sample | per fit (per channel) | state per shaped band |
|---|---|---|---|
| `_nsc` | 4 MACs feedback (Q28 taps x 24-bit error; **18-bit Q14 taps measured no loss**: worst +0.02 dB), 1 store into the batch | every 16 samples: 5 lags x 16 MACs (the batch, can run beside the coder); every 64 samples: Levinson order 4, 4 divides | ~0.3 KB: 5 autocorr sums, 20 inputs, 4 errors, 4 taps (f32/int) |
| `_nsc2` | 2 MACs + store | batch 3 x 16 MACs; Levinson order 2 (2 divides, closed form) | ~0.2 KB |
| `_nst` | 1 constant multiply (β 0.8) | none | 1 error word |

- The feedback is in the coder's serial loop (sample n's input needs sample n-1's
  reconstruction): a 4-tap MAC adds a few clocks per band sample against ~8,000 clocks between
  band samples at 100 MHz. One DSP slice time-shared covers hundreds of mixes (24k x 9 MAC/s a mix).
- The batched autocorrelation is a self-contained job every 16 band samples (1.33 ms); the
  Levinson every 64 (5.3 ms) needs divides: a soft core or the RT1062 companion can do both
  (r[0..4] out, 4 taps back, ~190 fits a second per channel). Applying the taps a block or two
  late is untested but the refit rate made no difference from 16 to 128 samples.
- On the FPGA the batch would be integer (24 x 24-bit products, 52-bit sums), at least as
  precise as the f32 used here; the decay and the Levinson the soft core's (not built or
  scored in integer: unverified).
- Branch `fpga-ns` has the feasibility study; this does not duplicate it.

## Noise-feedback structure

Every variant keeps the same structure: (a) the error fed back is recon - original band sample
(unchanged code path); (b) one filter on that error; (c) no predictor on the input, the shaping
LPC is not the ADPCM predictor, no search; (d) the LPC is the band's own input's, γ and order
fixed per preset; (e) the Levinson |k| ≥ 1 guard only stops the recursion, nothing switches the
feedback off; (f) each band's error into its own quantiser only; (g) nothing driven by the
band codes; (h) nothing sent. Batching the autocorrelation, the refit rate, integer arithmetic
and γ 0.75 change how the same filter is computed, not what it is derived from. **Flag:**
`_nst` has no LPC: a fixed filter on the error, outside (d), the oldest form of noise feedback.
A tilt picked from cross-band energy ratios (not built) would also leave (d).

## Recommendation (before the listen)

1. **Listen** (`~/Documents/codec_listen/ns_cheap/`, keys `ns_cheap_key/`): standard, `_ns`,
   `_nsc`, `_nsc2`, the untouched excerpt and Opus 320 hidden. The proxy cannot tell `_nsc`
   from `_ns`.
2. If `_ns`-style shaping is wanted: **`_nsc`** (+8.5 % encode, estimate). With the first
   `_ns`'s +5.0k six shaped mixes did not fit one M7 (CAPACITY.md §6: mean 89.5 %, 7 % of
   halves missed); at +1.46k a mix that is ~+3.3 % of a block for six (calc), ~82 % mean,
   worst blocks near 99 % against standard's 95.5 %: re-measure on the bench before relying on it.
3. `_nsc2` if the ear cannot tell it from `_nsc` (another -0.15k). `_nst` only as the floor of
   what shaping costs (0.9k is mostly the wrapper, not the filter).
4. The cycle numbers are estimates: run the capacity bench (`rt1176-cap-ns` +
   these presets) before deciding the rack's mix count.

## Code (this branch)

- `core/codec/src/fx.rs`: `BandShaper` rewritten (`code`, `with_update`, `with_int`, batched
  autocorrelation, integer feedback, `ns_range`); `SubbandAdpcmNsFx::shapers`; tests
  `rewritten_shaper_codes_what_the_first_build_coded`, `batched_integer_shaper_fits_a_tone`, the
  new presets in the decode / bound / error-moves tests.
- `core/codec/src/sbadpcm.rs`: `Config::ns_hop/ns_dec/ns_a_only/ns_int`; lab presets
  `SB372HF_{A,C}_NSC`, `SB372HF_A_NSC2`, `SB372HF_A_NST`.
- `tools/codec_lab`: overrides `~U` `~C` `~Y` `~I`.
- `tools/codec_m7count`: the emulated M7 count (above).
- Merging with `rt1176-cap-ns`: its `SubbandAdpcmNsFx::new_in` builds the shapers itself; it
  should take `Self::shapers(&cfg)` so the new fields reach the bench.
- Tests: `cargo test --target aarch64-apple-darwin -p osrf-codec` (49 pass, 1 ignored);
  `-p osrf-audio -p osrf-link-mode -p osrf-audio-runtime` pass; `osrf-codec` builds for
  thumbv7em-none-eabihf and thumbv8m.main-none-eabihf (`arm-dsp,ram-code`).
