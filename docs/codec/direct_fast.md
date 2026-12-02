# `direct`: a cheaper codec, and what dropping 18-24 kHz would cost, 2026-10-16 (lab)

Ask (Jacob, 2026-10-16): "fix direct so it drops the top band and optimize it". `direct` is the
full-band coder (`fb384` stereo, `fb192m` mono): one ADPCM coder per channel on the whole 48 kHz
signal, no filter bank, zero algorithmic delay, chosen for latency (~0.4 ms lower end to end
than `standard`).

Answer:

- **CPU, done (bit for bit, emulated):** encode and decode at 62-68 % of their former cost on
  the emulated M7 and M33. `direct` was the most expensive shipping codec per block; it is now
  the cheapest stereo one on this model. Branch `direct-fast`.
- **Dropping 18-24 kHz: not without delay, and not done.** `direct` has no bands to drop. Every
  way to stop spending bits above ~18 kHz either frees nothing (an encoder low-pass) or adds
  delay (a band split, or coding at a lower rate behind resamplers). The only option with a real
  gain at a delay that keeps `direct` well ahead of `standard` is coding at **36 kHz with
  minimum-phase resamplers** (+0.06 ms at low frequencies, more toward 16 kHz): masked NMR 1.1 to
  3.8 dB better on four reference tracks at 360 kb/s, **2.8 dB worse on `notes`** (the excerpt
  with the scratch on synth notes). A blind set is out; nothing was built into the codec. If the
  ear wants it, it is a new codec at both ends and a new link-profile family.

Tags: **measured** = on the host or in the emulator, this branch; **emulated** = `codec_m7count`
(unicorn running the thumbv7em / thumbv8m.main build, an in-order M7 cost model calibrated on
the RT1176 bench, ±15 %); **estimate** = derived; **calc** = arithmetic only. No board was run.

## Base

`private/codec-update-inline` (ca41d3d0, `BandCoderFx::update` always inlined), not
`private/next`: that branch is not merged into `next` (2026-10-16), and merging it into `next`
conflicts in `sbadpcm.rs` and `codec_lab/src/main.rs`. The inline fix itself does nothing for
`direct` now: `direct` no longer calls `BandCoderFx::update` (see below); `standard` still does.

## CPU

### Before / after (emulated)

`codec_m7count`, Final Frontier from 5 s, 1200 blocks (one block = 333 µs = four groups of four
samples), per stereo (or mono) mix-block, mean. Encode = what the rack runs per block (side info,
resync field, four `encode` calls through `&mut dyn Encoder`); decode = what a pack runs
(resync field, side info, four `decode` calls through `&mut dyn Decoder`). Model cycles are the
M7 model; M33 is the instruction count of the thumbv8m.main build (the cycle model is the M7's
and is not given for the M33).

| codec | M7 encode, model cycles | M7 decode | M33 encode, instructions | M33 decode |
|---|---|---|---|---|
| fb384 (`direct`) before | 20,722 | 17,892 | 18,510 | 16,573 |
| **fb384 after** | **12,855** (-38 %) | **11,638** (-35 %) | **12,099** | **11,011** |
| fb192m (`direct`, mono) before | 10,525 | 9,155 | 9,361 | 8,424 |
| **fb192m after** | **6,840** (-35 %) | **6,248** (-32 %) | **6,384** | **5,857** |
| sb372hf_a (`standard`), unchanged | 19,316 | 17,581 | 17,318 | 15,810 |
| sb192m_m168 (`standard`, mono), unchanged | 10,926 | 9,744 | 9,871 | 8,816 |

On the synth reference (from 30 s) the same within 0.2 % (fb384 12,871 / 11,645 after). The
counts include the harness's per-block call (~200 / ~240 cycles). Board: the RT1176 bench
measured fb384 at 20,037 / 16,504 cycles (`carrier_fit.md`), 3 % / 8 % under this model, so on
the board expect roughly **12.4k / 10.7k** (estimate, model ratio applied). Not run on a board.

Output hashes (every group's bits, every decoded sample) are equal before and after (measured:
the M7 build on FF and the synth reference, the M33 build on FF).

### What changed (`core/codec/src/fx.rs`)

Where the cycles went before (emulated, fb384 encode): 32 out-of-line `encode_recon` calls of
~500 instructions each; per sample, the 24 zeros' sign-sign update (14 instructions a pair:
5 of them choosing ±zero_mu by the sign of each history value) and then a second pass over the
same coefficients for the next prediction (5 a pair), ~230 scalar instructions, plus the noise
shapers called (and returning at once) when shaping is off (~1.7k cycles a block), and on the
decode side most of the decode wrapper's ~1.9k cycles in the plane unpacking's 64-bit shifts.

- `FbBandFx`: `BandCoderFx` as the full-band codec runs it, the same arithmetic, carrying two
  derived things between samples: the step each zero coefficient takes for each history value
  (sign(d)·zero_mu, in a mirrored ring beside `d`, set once when the value is pushed), and the
  next prediction's zero sum. `dsp::update_predict_pairs` updates b and sums the new b · the new
  history in one pass: 9 instructions a pair, two pairs an iteration with LDRD/STRD (assembly
  with a portable twin, in the DSP self-test). The prediction is the cached zero sum plus the
  two poles: the same i64 sum in another order, exact (no term overflows).
- Scalar: the residual in i32 (|prediction| < 2^29, so exact for any input within ±2^30: every
  24-bit input and its pre-emphasis), 2^x in 32-bit arithmetic (exhaustively equal to the
  64-bit one), the 8-level quantiser search unrolled, clamps as max/min (no panic branch; each
  lower bound is provably ≤ its upper), ring and table indexing unchecked where the index is in
  range by construction, the residual product as one SMULL.
- `FullbandAdpcmFx`: each channel's four samples in one call (`encode_run` / `decode_run`, the
  coder inlined), the shapers not called when `shape` is 0, plane (un)packing in 32-bit words
  for the 32-bit layouts (fb384, fb192m, fb384ms; others keep `fullband::pack_planes`).
- Derived state is rebuilt where histories change in bulk: `restore_decoder` (D49), `reset`,
  concealment. `FullbandDecState` is unchanged, so the pack's snapshot copy costs the same.
- The sub-band codec (`standard`, `low_latency`, `range`, `clear`) still uses `BandCoderFx`
  unchanged: its stereo switch mixes coder histories, which would have to rebuild the derived
  state too. Doing the same there is the obvious next step (not done).
- No library calls (`__aeabi_*`) are in either path (emulated profile). Code size (M7 build):
  `encode_run` 1.2 KB and `decode_run` 1.1 KB replace the shared `encode_recon`/`decode`
  (1.0 / 0.9 KB, still linked for the sub-band codec).

### Tests (measured)

- `fx_direct_ref` (test only): the codec as it was at ca41d3d0, verbatim (band coder, noise
  shaper, plane packing; the portable DSP twins as kernels), compared group by group with the new
  one: every fullband preset (shipping and lab, shaped ones too), on a synthetic programme with
  hostile parts (full-scale squares, Nyquist at full scale, clipped noise, impulses, DC at the
  rail, silence, random rails, a 20 Hz-24 kHz sweep), random full-scale input from five seeds,
  garbage / short / empty groups into the decoder, concealment, decoder snapshots saved and
  restored, resets and rebuilds in place; `--ignored`: the five reference tracks whole (FF, WC,
  CoE, notes, synth), clean and hostile. All bit-exact.
- `exp2_in_32_bits_is_exact` (every input in [-32, 1/16)·2^16).
- The DSP self-test covers the new kernel (each sign of dq, 12, 11 and 1 pairs) and passes on the
  emulated M7 and M33 builds (`m7count.py --selftest`; it fails on a deliberately broken kernel).
- `cargo test -p osrf-codec` (debug and release: 52 pass, 2 ignored), the ignored track test,
  `-p osrf-audio -p osrf-link-mode -p osrf-audio-runtime` pass; `osrf-codec` builds for
  thumbv8m.main (`arm-dsp,ram-code`) and thumbv7em (`arm-dsp`).
- Not done: the C port and the FPGA port implement the same arithmetic and are untouched (the
  bitstream did not change, so they stay compatible); no board image was built or run.

## Dropping 18-24 kHz

### Why it is not like `standard`

`sb372hf_a` dropped band 3 of its QMF tree: a 0-bit band, its 4 bits a group moved to 6-18 kHz,
no delay change (the tree was already there). `direct` has one coder on the whole spectrum;
every sample costs 4 bits whatever it holds. To spend fewer bits on 18-24 kHz there has to be
either a band to give 0 bits to (a filter bank: delay) or fewer samples (a lower internal rate:
resamplers, delay). An encoder-side low-pass changes what the coder sees but frees no bits.

### Method

`tools/codec_lab/direct_band_drop.py` (new): every option on the five reference tracks of
`quality1.md` (FF, WC, CoE 45 s; notes 17 s; synth 97 s), scored with `masked_nmr.py` (masked
NMRtot, lower is better; ADF; quiet fifth). Options with a filter in the path are also scored
against the filtered signal ("codec noise": what the coder adds), because a fixed low-pass or a
minimum-phase chain differs from the reference by its own response, which the proxy counts as
noise (it has no notion of inaudible phase, and its bands stop at 18 kHz, so it does not see
lost bandwidth either: the filter responses are given separately). Coders: the fixed-point
`fb384_fx` (and `fb384~b5_fx` / `~b6_fx` / `~e<α>_fx`, new codec-lab overrides: bits per sample,
pre-emphasis); the two-band codec exists only in float (`tb384_*`), so (b) is compared with
float `fb384`. Filters: scipy, float. Delay = added algorithmic delay over today's `direct`
(0), group delay at 1 kHz.

### Results (measured, masked NMRtot dB, FF / WC / CoE / notes / synth)

| option | added delay | bandwidth (-3 dB) | masked NMRtot (codec noise for filtered options) | vs `direct` |
|---|---|---|---|---|
| `direct` today (fb384_fx) | 0 | 24 kHz | -18.9 / -11.3 / -14.5 / -10.1 / -5.7 | |
| `standard` (sb372hf_a_fx) | 540 µs | 17.2 kHz | -21.2 / -15.0 / -12.0 / -9.8 / -13.1 | +2.3 / +3.7 / -2.5 / -0.3 / +7.4 |
| (a) 6th-order elliptic 18 kHz in front, decoder unchanged | 16 µs (27 @10k, 95 @16k) | 18.3 kHz | -19.0 / -12.4 / -14.7 / -10.1 / -5.8 | +0.1 / +1.1 / +0.2 / 0.0 / +0.1 |
| (a) 4th-order Butterworth 18 kHz | 11 µs (61 @16k) | 18 kHz | -19.0 / -12.4 / -14.6 / -9.9 / -5.4 | +0.1 / +1.1 / +0.1 / -0.2 / -0.3 |
| (a) 15-tap linear-phase FIR | 146 µs | 17.6 kHz | -19.0 / -12.3 / -14.5 / -10.1 / -5.7 | +0.1 / +1.0 / 0 / 0 / 0 |
| (a') pre-emphasis 0.8 instead of 0.6 (both ends) | 0 | 24 kHz | -20.5 / -12.8 / -17.2 / -8.7 / -4.8 | +1.6 / +1.5 / +2.7 / -1.4 / -0.9 |
| (a') pre-emphasis 0.3 / 0 | 0 | 24 kHz | -16.6 / -10.4 / -11.5 / -8.3 / -6.1; -15.1 / -10.0 / -9.7 / -7.3 / -5.2 | worse |
| (b) float `fb384` (the reference for (b)) | 0 | 24 kHz | -17.2 / -9.0 / -12.0 / -6.6 / -3.1 | |
| (b) one 12 kHz split, 6/2 bits, 8-tap (`tb384_62_t8`, float) | 125 µs | 24 kHz | -19.3 / -13.4 / -12.8 / -9.0 / -9.7 | vs float fb384: +2.1 / +4.4 / +0.8 / +2.4 / +6.6 |
| (b) the same, 32-tap low-delay (`_ld5`) | 83 µs | 24 kHz | -13.4 / -13.2 / -10.6 / -8.9 / -9.6 | vs float: -3.8 / +4.2 / -1.4 / +2.3 / +6.5 |
| (b) 5/3 bits (`tb384_53_*`) | 83-292 µs | 24 kHz | -12.5..-15.7 / -7.3..-7.6 / -7.3..-9.5 / -3.0..-3.1 / -3.7..-3.9 | worse than float fb384 except synth (+0.6..+0.8) |
| (b) + the 18 kHz elliptic in front | +16 µs | 18.3 kHz | within 0.5 dB of the same split without it (codec noise) | no gain: the high band is 12-24 kHz either way, nothing to move |
| (c) 36 kHz, linear-phase resamplers, 25 / 49 / 97 taps, 5 bits (360 kb/s) | 167 / 333 / 667 µs | 12.1 / 14.6 / 15.9 kHz | -21.8..-21.7 / -15.8..-15.7 / -15.3..-15.2 / -9.6..-7.9 / -9.5..-9.2 | +2.8 / +4.4 / +0.7 / -0.5..-2.2 / +3.5..+3.8 |
| (c) **36 kHz, minimum-phase resamplers (193 taps), 5 bits (360 kb/s)** | **61 µs** (87 @10k, 284 @16k) | **16.8 kHz** | **-21.6 / -15.1 / -15.6 / -7.3 / -8.7** | **+2.7 / +3.8 / +1.1 / -2.8 / +3.0** |
| (c) the same, 6 bits (432 kb/s: over the budget, the upper bracket) | 61 µs | 16.8 kHz | -26.5 / -21.1 / -18.9 / -10.0 / -14.6 | +7.6 / +9.8 / +4.4 / -0.1 / +8.9 |
| (c) 40 kHz, minimum-phase (161 taps), 4 / 5 bits (320 / 400 kb/s, bracketing 384) | 51 µs | 18.3 kHz | -17.3 / -8.8 / -11.6 / -4.2 / -2.7; -23.1 / -15.1 / -17.7 / -10.4 / -8.9 | -1.6..-5.9; +4.2 / +3.8 / +3.2 / +0.3 / +3.2 |

Notes on the table:

- (a) frees no bits, so the coder's noise does not move (within 0.2 dB except WC, +1 dB; WC's
  quiet fifth +2.4 to +2.8 dB, notes' quiet fifth +1.0 to +4.2 dB, the others within 0.4). Against the
  untouched reference the IIR filters score *worse* (FF -16.6 / -10.9 against -18.9): their
  phase and droop near 18 kHz count as noise. Not worth a filter or
  the IIR's group delay near 16 kHz.
- (a') changes `direct`'s fixed pre-emphasis (a decoder change, no band drop): 0.8 is better on
  FF, WC and CoE (and on ADF everywhere: 15.5 against 24.8 % on notes), worse on notes and synth.
  Mixed; not a band-drop answer; listed because the brief asked about pre-emphasis.
- (b) is a filter bank: the high band is 12-24 kHz, so dropping 18-24 kHz inside it frees no bits
  either; what helps is the split itself (each half its own step: the 2026-09-30 finding) and
  6/2 bits, at 83-125 µs. The float codec is 1.7-3.5 dB behind the fixed-point one on these
  tracks (float fb384 against fb384_fx), so a fixed-point two-band would likely land
  above these numbers; not built. Compared with `direct` as it ships (fx) the float 6/2 split is
  +0.4 / +2.1 / -1.7 / -1.1 / +4.0. This is `standard`'s structure with one stage instead of two;
  `standard` already exists at 540 µs.
- (c) is the only option that moves bits off 18-24 kHz: 3 samples a group instead of 4, so 5.33
  bits a sample at 384 kb/s (5 bits measured: 360 kb/s; 6 bits: 432 kb/s; the 384 kb/s point
  lies between, roughly a third of the way from 5 toward 6 bits, **estimate**). Linear-phase
  resamplers good enough to keep 16 kHz cost 0.67 ms, more than `standard`; the cheap ones are
  dull (the 25-tap chain is -3 dB at 12 kHz and -5.5 dB at 14 kHz, and masked NMR hardly
  penalises that: it is not a bandwidth measure). Minimum-phase resamplers keep it flat to 16 kHz (-0.3 dB, -5 dB at
  17 kHz, -23 dB at 18 kHz both ends) at 61 µs at low frequencies; their group delay rises to
  284 µs at 16 kHz (both ends): a ~0.2 ms difference between 1 and 16 kHz, believed inaudible
  (not verified). Their "codec noise" scores above are against the resamplers alone (the chain
  itself scores badly against the reference only through its phase).
- (c) at 40 kHz needs 4.8 bits a sample at 384 kb/s, a fractional allocation over three groups.
  36 kHz fits a group exactly: 3 samples × 5 bits × 2 channels = 30 bits (2 of today's 32 unused;
  they stay unused: parity has its own field), or a 6/5/5 allocation for 32 bits (not built:
  the band coder has one bit width).
- CPU of (c), **estimate**: 25 % fewer coder samples, plus two polyphase FIRs per channel
  (~25-32 multiply-adds per 36 kHz sample at the encoder, ~24 per 48 kHz sample at the decoder):
  roughly even with today's `direct` after this branch's savings.

### Recommendation

Given `direct`'s purpose (the lowest latency): **keep `fb384` as it is** and take the CPU savings.
None of the options drops 18-24 kHz at zero delay; the options that do something cost 51-125 µs
(and (b)/(c)-linear far more). The 36 kHz minimum-phase coder is the one worth a **listen**:
+1.1..+3.8 dB masked NMR on four tracks and close to `standard` on FF/WC/CoE for ~0.06 ms, but
2.8 dB worse on `notes`, and a bandwidth of ~17 kHz like `standard`'s. If the ear prefers it, it
needs fixed-point resamplers at both ends (their state in the D49 snapshots, concealment at 36 kHz) and is
a new codec on the air: a **new link-profile family** (no id assigned here), like MP10.

Blind set: `~/Documents/codec_listen/direct_banddrop/` (frontier, wintercircle, creation, notes,
synth; A-D shuffled per excerpt: the untouched excerpt, `direct`, `standard`, `direct` at 36 kHz;
`<excerpt>_REF.wav`, ratings sheets, README). Key: `~/Documents/codec_listen/direct_banddrop_key/`.
Not rated. The candidate's files are the fixed-point coder at 36 kHz with float resamplers.

## Reproduce

```
# CPU (emulated)
tools/codec_m7count/build.sh <target-dir> m7     # and m33
python3 tools/codec_m7count/m7count.py <elf> frontier_REF.wav fb384 fb192m sb372hf_a sb192m_m168 \
    --blocks 1200 --decode [--cpu m33] [--selftest] [--dump decode_run]
# bit-exactness
cargo test --target aarch64-apple-darwin -p osrf-codec --release fx_direct_ref -- --include-ignored
# band-drop options (writes OUT/results.json, decoded files, a table)
cargo build --release --target aarch64-apple-darwin -p osrf-codec-lab
python3 tools/codec_lab/direct_band_drop.py OUT ~/Documents/codec_listen/quality1/{frontier,wintercircle,creation,notes,synth}_REF.wav
cargo codec-lab run in.wav --codec 'fb384~b5~e0.6_fx' --out out.wav       # new fullband overrides
```
