# `standard` and the other sub-band codecs at ~70 % of their CPU, bit for bit, 2026-10-16 (lab)

Ask (Jacob, 2026-10-16): do `direct-fast`'s optimisation to `standard`'s band coder if it needs no
listening (bit-identical), and add it to the hardware test list.

Answer: **done, bit for bit (emulated).** Every sub-band codec runs the new code (`standard`,
`clear`, `low_latency`, `range`, mono and stereo, the HQ presets, the noise-shaped `_ns*` encoders,
every lab preset); the ones counted below encode at 70-74 % and decode at 72-77 % of their former
cost on the emulated M7 (cycle model) and M33 (instructions). Same bits, same samples: no
listening needed. Branch
`standard-fast` (on `direct-fast`, so it includes the inline fix and the shared kernel). Not run
on a board: it is on the hardware test list.

Tags: **measured** = on the host or in the emulator, this branch; **emulated** = `codec_m7count`
(unicorn running the thumbv7em / thumbv8m.main build, an in-order M7 cost model calibrated on
the RT1176 bench, ±15 %); **estimate** = derived; **calc** = arithmetic only. No board was run.

## CPU

### Before / after (emulated)

`codec_m7count`, Final Frontier from 5 s, 1200 blocks (one block = 333 µs = four groups),
per stereo (or mono) mix-block, mean, as in `direct_fast.md`. Before = `direct-fast` (ffb76c77,
which has the `update` inline fix); after = `standard-fast`. M7 = model cycles; M33 =
instructions of the thumbv8m.main build.

| codec (link mode) | M7 encode | M7 decode | M33 encode, instructions | M33 decode |
|---|---|---|---|---|
| sb372hf_a (`standard`) | 19,316 → **13,501** (69.9 %) | 17,581 → **12,793** (72.8 %) | 17,318 → 12,231 (70.6 %) | 15,810 → 11,954 (75.6 %) |
| sb372hf_c (`clear`) | 19,315 → **13,500** (69.9 %) | 17,580 → **12,792** (72.8 %) | 17,317 → 12,230 | 15,809 → 11,953 |
| sb192m_m168 (`standard`, mono) | 10,926 → **7,988** (73.1 %) | 9,744 → **7,268** (74.6 %) | 9,871 → 7,249 | 8,816 → 6,760 (76.7 %) |
| sb384as_t8 (`low_latency`) | 21,889 → **15,342** (70.1 %) | 19,924 → **14,368** (72.1 %) | 19,770 → 14,019 | 17,940 → 13,448 |
| sb192m_t8 (`low_latency`, mono) | 10,697 → **7,793** (72.9 %) | 9,451 → **7,007** (74.1 %) | 9,674 → 7,086 | 8,523 → 6,499 |
| sb324as (`range`) | 22,496 → **16,003** (71.1 %) | 21,103 → **15,419** (73.1 %) | 20,293 → 14,592 | 19,123 → 14,499 |
| sb168m (`range`, mono) | 11,038 → **8,120** (73.6 %) | 10,032 → **7,524** (75.0 %) | 9,967 → 7,365 | 9,104 → 7,016 (77.1 %) |
| sb372hf_a_nsc (lab, shaped encoder) | 20,736 → **15,103** (72.8 %) | as `standard` | 18,565 → 13,668 | as `standard` |
| sb372hf_a_nsc2 / _ns (lab) | 20,586 → 14,890 / 21,206 → 15,517 | as `standard` | 18,430 → 13,494 / 18,823 → 13,911 | as `standard` |
| sb540rs_m168 (HQ, 10-bit build) * | 24,250 → **17,140** (70.7 %) | 21,766 → **15,886** (73.0 %) | 21,506 → 15,524 | 19,367 → 14,932 |
| sb804rs_m168 (HQ, 10-bit build) * | 25,481 → **18,380** (72.1 %) | 21,761 → **15,872** (72.9 %) | 22,561 → 16,572 | 19,362 → 14,919 |
| fb384 (`direct`) | 12,855 → 12,407 (96.5 %) | 11,638 (same) | 12,099 → 11,779 | 11,011 (same) |
| fb192m (`direct`, mono) | 6,840 → 6,616 (96.7 %) | 6,248 (same) | 6,384 → 6,224 | 5,857 (same) |

\* The HQ presets live on `next` (`codec-hq-presets`, the `hq` 10-bit build), not on this branch:
counted on `next` (263b74ce) before and on a local merge of `standard-fast` into it after (see
Tests). `next` has no inline fix, so their "before" includes its ~1.4 % (sb372hf_a on the same
`next` build: 19,580 / 17,857).

Output hashes (every group's bits, every decoded sample) are equal before and after for every row
(measured, M7 and M33 builds). On the synth reference from 30 s the ratios are the same within
0.1 % (sb372hf_a 19,307 → 13,494 / 17,572 → 12,792). Board: the RT1176 bench measured sb372hf_a
at 17,389 / 15,727 cycles (`carrier_fit.md`); with the model's ratios expect roughly **12.2k /
11.4k** (estimate). Not run on a board.

**A block with a stereo-domain switch** (a synthetic hard-pan file, 3000 blocks, `--worst`, M7
model, sb372hf_a): 29,667 → **25,540** encode, 27,932 → 24,844 decode (86 % / 89 %, not 70 %).
The switch itself got ~1.6k cycles dearer (the running coder's derived state is rebuilt for each
coded band, `FastBandFx::refresh`); the switch's other ~10k (mixing the filter-bank and coder
histories, 8 × `combined_log_step`) is unchanged. Switches come at most every 96 groups and in
practice rarely; whether the bench's worst blocks were switch blocks is not known (see the
mixes-per-core estimate).

### What changed (`core/codec/src/fx.rs`)

Before (emulated, sb372hf_a encode, 19.3k): the band coder 12.2k (24 samples a block, each an
out-of-line `encode_recon`: the zeros' sign-sign update with its per-pair sign selection, then a
second pass for the next prediction), the analysis tree 3.6k, the wrapper 1.8k, the adaptive
stereo's update 1.3k (64-bit multiplies). The same `direct-fast` steps, plus the sub-band
codec's own:

- **Band coder**: `ChannelFx` runs `FastBandFx` (direct-fast's `FbBandFx`, renamed and shared):
  the per-history-value step ring and `dsp::update_predict_pairs` (the zeros updated and the next
  prediction's zero sum in one pass), 32-bit 2^x, max/min clamps, unchecked ring indexing. The
  quantiser's bisection is unrolled for each level count (2 to 128). The residual's magnitude is
  taken in 32 bits **for any i32 sample** (|prediction| < 2^29, so the difference fits a u32);
  `direct-fast` needed |sample| ≤ 2^30. `direct` keeps a 4-bit path without the level-count
  dispatch (its encode 3.5 % cheaper than at `direct-fast`).
- **Derived state** (the step ring and the cached zero sum) is rebuilt wherever histories or
  coefficients change in bulk: reset, `restore_decoder` (D49), and the **stereo-domain switch**
  (after the in-place mix, each coded band's `refresh`; a 0-bit band is reset as before).
  `SubbandDecState` (the pack's per-block snapshot) is unchanged, so saving costs the same;
  restoring a snapshot now also rebuilds 8 coders' derived state (~270 cycles each, model).
- **QMF**: each stage inlined into the tree with unchecked rings and windows (`Taps::len` ≤ 32
  by construction); the FIR and synthesis kernels do two pairs (taps) an iteration (assembly,
  portable twins unchanged; the DSP self-test now covers even, odd and single counts).
- **Adaptive stereo**: the band energies from the 16-bit history values: each square a 32 × 32
  → 64-bit product of values below 2^17, shifted once; the same sums (the old code multiplied the
  ×256 values in 64 bits).
- **Packing**: groups of ≤ 32 bits (every `standard`, `clear`, `range` and mono preset) are packed
  and unpacked in a u32; wider groups (`low_latency`'s 47 bits, HQ) keep the u64. A received group
  shorter than the codec's keeps the u64 path, whose wrapping field arithmetic it must reproduce.
- The encoder's band call goes through a small trait (`CodeBand`: `Plain` one out-of-line coder
  for every band, `Shaped` for the `_ns*` encoders) instead of a closure.
- `fx::profile` (the on-chip piece profile in `apps/codec_bench`) measures `FastBandFx`, what the
  codecs run.

No library calls (`__aeabi_*`) in the per-block paths (emulated profile; `__aeabi_memclr8` appears
only at a stereo switch, as before). Code size (M7 `codec_m7count` image, every codec linked):
`osrf_codec` text 41.3 → 54.9 KB. The decoder's `decode` 1.3 → 4.8 KB (the coder inlined in the
u32 and u64 unpacking paths), the shaped encoder's `BandShaper::code` 3.7 → 10.8 KB (lab only),
`Plain::code` 1.3 KB replaces `encode_recon` 1.0 KB.

Not done (small or not bit-exact-safe): storing the synthesis rings as l − h / l + h (the switch
mixes the l / h histories with rounding, so it would need a second, derived ring); a cheaper
switch (its 10k is the filter-bank and history mixing, untouched here). The C port and the FPGA
port implement the same arithmetic and are untouched (the bitstream did not change).

## Tests (measured)

- `fx_subband_ref` (test only): the sub-band codec as it was at `direct-fast` ffb76c77, verbatim
  (band coder, QMF banks, stereo switch, noise shaper, decoder snapshot; the portable DSP twins as
  kernels), compared with the new one every resync field, side info, group and decoded sample:
  every shipping and lab preset with bands up to 8 bits (41 presets; `sb576`'s 9-bit band panics in
  either build), plain and, where they shape, through `SubbandAdpcmNsFx`; on a programme with
  hostile parts and hard pans either way and anti-phase (the stereo switches), random full scale
  (L = R, L = −R, independent; five seeds); decoder side: garbage groups (and garbage above the
  group), short and empty groups (release builds only: the reference's field arithmetic panics on
  them in debug, as it always did), wrong or invalid side info, garbage resync fields,
  concealment, snapshots saved / saved in place / restored, resets on either side, rebuilds in
  place; `--ignored`: the five reference tracks whole (FF, WC, CoE, notes, synth), clean and
  hostile. All bit-exact. The test catches a missing refresh after a switch or after a restore
  (checked by breaking each on purpose).
- `fx_direct_ref` (`direct-fast`'s) still bit-exact, its reference tracks included.
- The existing switch tests compare `ChannelFx::switch_pair` with the copy-and-combine reference
  on random and coded states, now including the derived state.
- DSP self-test passes on the emulated M7 and M33 builds (`m7count.py --selftest`).
- `cargo test -p osrf-codec`: debug 55 passed / 3 ignored, release 55 / 3; with `--include-ignored`
  (release) 58 passed. `-p osrf-audio` 76 + 4 (`sim_link`) passed, `-p osrf-link-mode` 10,
  `-p osrf-audio-runtime` 41 passed (debug). `osrf-codec` builds for thumbv8m.main (`arm-dsp`,
  `arm-dsp,ram-code`) and thumbv7em (`arm-dsp`, `arm-dsp,ram-code`), dev and release, with the same
  warning counts as the base (25 thumbv7em, 26 thumbv8m.main; compared on one feature set each).
- **HQ presets and `air_golden`** (not on this branch): `standard-fast` merged into `next`
  (263b74ce) on a local branch (`standard-fast-next-check`, not pushed): every `osrf-codec` test
  in both builds (82 passed, debug and release), `osrf-audio` incl. `tests/air_golden.rs` (2
  passed: all sixteen 2026 profiles' air bytes and decoded output) and `osrf-link-mode` pass; a
  hash of every field, group and decoded sample over a hostile programme (decoder hostility,
  snapshots, side info, resync) for every preset in the 8-bit build and every preset plus
  sb540/516/768/804rs_m168 in the 10-bit build is identical before and after (all 71; the merge
  adds 16 for the noise-shaped lab presets `next` does not have).
  The merge needed **two semantic fixes** in the 10-bit build's wide-group encoder
  (`WIDE_GROUPS`): channel A's codes come from the u32 when the group is ≤ 32 bits, and channel
  B's band loop must call the band hook (`code.code`), not the coder (else channel B goes
  unshaped once the noise shaper and the `hq` build meet). Whoever merges `standard-fast` into
  `next` needs both.
- **`_nscx`** (not on this branch): `standard-fast` merged into `codec-nsc-fx` (0aec7326, the
  integer shaper) locally (`standard-fast-nscx-check`, not pushed; `BandShaperFx::code` and
  `NsShaper::code` take `FastBandFx`): its tests pass (59, debug and release, `NSCX_PINNED`
  included), and the same hash over every preset through the plain, the float/int-shaped and the
  integer-shaped encoder (135 hashes, `_nscx` and `_nscx2` among them) is identical before and
  after.

## Mixes per RT1176 core (estimate)

`carrier_fit.md`'s method: per stereo mix ~6.0 % of a 798 MHz block besides the encoder (half for
a mono mix), ~5.8 % fixed, plus the encoder's worst block; each codec's old worst block derived
from its row (or the measured load named), scaled by its model ratio above (as `direct-fast-fit`
did). 600 MHz = the same cycles on a 200k-cycle block.

| codec | worst encode block, old → new (estimate) | RT1176 @798 MHz | RT1176 / RT1062 @600 MHz |
|---|---|---|---|
| sb372hf_a / _c (`standard` / `clear`; from 6 = 95 % M) | 23.6k → 16.5k | 6 (95 %) → **7 (91 %)** | 4 (87 %) → **5 (89 %)** |
| sb384as_t8 (`low_latency`) | 26.7k → 18.7k | 5 (86 %) → **7 (97 %)** | 4 (93 %) → **5 (94 %)** |
| sb324as (`range`) | 26.7k → 19.0k | 5 (86 %) → **7 (98 %)** | 4 (93 %) → **5 (95 %)** |
| sb192m_m168 (`standard` mono) | 12.5k → 9.1k | 12 (98 %) → **14 (96 %)** | 9 → **10 (93 %)** |
| sb192m_t8 / sb168m (mono) | 12.2k / 12.7k → 8.9k / 9.3k | 12 → **14 (95 / 97 %)** | 9 / 8 → **10 (92 / 94 %)** |
| sb540rs_m168 (HQ) | 29.4k → 20.8k | 5 (91 %) → **6 (89 %)** | 4 (98 %) → 5 (99.5 %, no margin; 4 = 81 %) |
| sb804rs_m168 (HQ) | 30.4k → 22.0k | 5 (93 %) → **6 (91 %)** | 3 (77 %) → **4 (84 %)** |
| sb372hf_a_nsc (from 5 = 93 % M; from 6 = 102 % M in brackets) | 30.4k → 22.2k (26.7k → 19.4k) | 5 (93 % M) → **6 (92 %)** (7 = 99 % on the 6-mix basis: no margin) | **4 (84 %)** (5 = 96 % on the 6-mix basis) |

Caveats: the bench's means were taken before the inline fix while the model's "before" has it,
so the ratios flatter the board by ~1 %; a stereo-domain switch block improves only ~14 % (above),
so if the bench's worst blocks were switch blocks the counts are optimistic (sb372hf_a scaled by
the switch block's 0.86 instead: 6 mixes at 798 MHz (88 %), 5 at 600 (98 %)). Not run on a board.

## Reproduce

```
# CPU (emulated)
tools/codec_m7count/build.sh <target-dir> m7     # and m33
python3 tools/codec_m7count/m7count.py <elf> frontier_REF.wav sb372hf_a sb372hf_c sb192m_m168 \
    sb384as_t8 sb192m_t8 sb324as sb168m sb372hf_a_nsc:1 --blocks 1200 --decode [--cpu m33] \
    [--selftest] [--worst]
# bit-exactness
cargo test --target aarch64-apple-darwin -p osrf-codec --release fx_subband_ref -- --include-ignored
```
