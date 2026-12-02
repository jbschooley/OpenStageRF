# Closer to AAC/Opus 320 at the same delay and bit rate, 2026-10-15 (lab)

Question (Jacob, 2026-10-15): AAC and Opus at 320 kb/s sound perfect to him. Can `standard`
(`sb372hf_a`: 372 kb/s, 4 QMF bands, 16+8 tree, 0.54 ms) get closer without adding delay and
without changing the air format or bit rate?

Answer so far: **partly, measured; not yet heard.** In-band noise feedback in the encoder
(band 0 only) improves a masked noise-to-mask ratio by 1.4-5.5 dB on every reference track
with today's decoder; with a step-size setting change in both ends, by 2.9-5.2 dB. That all but
closes the gap to Opus 320 on the dense rock track (0.3 dB short) and roughly halves it on the
piano (11.2 -> 5.7-6.6 dB), but leaves 9.4-13.7 dB on the orchestral, synth-notes and synth
tracks. Trellis encoding and a backward-LPC
predictor were tried and are not recommended as they stand. A blind set is waiting for the ear.

Tags: **measured** = codec-lab on the host, this branch (`codec-quality`, from `codec-hf-ship`);
**estimate** = derived, not run on a board; **calc** = arithmetic only. No board was run.

## Status

- Nothing shipping changed. The `codec-lab run` output of every shipping preset (float and
  fixed point) plus four lab ones (26 codecs; Final Frontier and the synth, clean and 0.2 % loss:
  104 files) is byte-identical to `codec-hf-ship` 29b80aac (measured). `SubbandAdpcmFx::encode` now runs through
  `encode_with`; its host time is unchanged (401 vs 401-403 ns/group, measured).
- Lab presets: `sb372hf_a_ns`, `sb372hf_c_ns` (noise feedback, encoder only: today's packs
  decode them) and `sb372hf_a_nsl`, `sb372hf_c_nsl` (plus loading thresholds 0.375: a decoder
  change, would need a new link-profile family as in MP10). Fixed point only (`_fx` names);
  the float codec ignores the shaping.
- Blind set: `~/Documents/codec_listen/quality1/` (keys `quality1_key/`), not rated.

## The metric

segSNR scores every noise alike wherever it sits, so it marks noise shaping down by
construction, and it ranks our codec *above* Opus 320 (36.7 vs 26.3 dB on Final Frontier),
which is not what Jacob hears. `tools/codec_lab/masked_nmr.py` scores the error against a
masking threshold computed from the reference: a simplified ITU-R BS.1387 (PEAQ) FFT model
(2048-sample Hann, outer/middle-ear weighting, 1/4-Bark bands 80 Hz-18 kHz, fixed-slope
spreading, masking offset, threshold in quiet, full scale = 92 dB SPL). Reported: NMRtot
(10 log of the mean noise/mask ratio, BS.1387 "Total NMR"), ADF (% of frames whose worst band
is over 1.5 dB, "relative disturbed frames"), the quietest fifth, and per-region breakdowns.
It is a proxy: no temporal masking, no tonality, no level-dependent model. Calibration
(measured): Opus 320 and AAC 320 (`codec_listen/hq_compare` decodes; the 97 s synth encoded
here with ffmpeg libopus / aac at 320k) score -20.5 to -28.7 dB with 0-0.3 % disturbed frames;
`standard` scores -9.8 to -21.2 dB with up to 19.5 % disturbed frames.

Tracks: FF = Final Frontier, WC = Winter Circle, CoE = Creation of Earth (45 s each), notes =
the 17 s synth-notes excerpt (`hq_blind/synth_REF.wav`, the excerpt Jacob heard scratching on),
syn = the 97 s synth reference (`hf_realloc/synth_parts.txt`).

### Where `standard`'s noise is (measured)

- **Not the filter tree.** The 16+8 tree alone (band 3 zeroed, as `standard`) scores -42 to
  -49 dB masked NMR on every track.
- **Mostly 3-6 kHz and 6-9 kHz.** Disturbed frames' worst band: WC 100 % in 3-6 kHz, notes
  54 % 3-6 / 41 % 6-12, syn 86 % 3-6, CoE 83 % 6-12 kHz. 12-18 kHz is never the worst band.
- **3-6 kHz:** band 0 (0-6 kHz) codes with a step set by its loudest content (bass), so its flat
  noise sits over the quiet 3-6 kHz region. The same at note onsets (the step jumps; the noise
  across the whole band follows).
- **6-9 kHz on CoE's quiet tail and synth notes:** not band 1's own noise. Giving band 1 eight
  bits (`~A8.8.3.0~B6.8.3.0`) changes nothing (within 0.6 dB); channel B's band 0 at 8 bits
  changes nothing; the all-16-tap tree (0.875 ms, diagnostic only) takes 2-7 dB off the worst
  band in CoE's last 8 s. It is channel A band 0's
  noise leaking past 6 kHz through the 8-tap split (-9 dB past 0.65 π).

## What was tried

All fixed point (`_fx`) unless marked float. Masked NMRtot (lower is better) FF / WC / CoE /
notes / syn; ADF %; segSNR. Measured.

### Summary

| technique | delay | decoder | result |
|---|---|---|---|
| (1) in-band noise feedback, band 0, γ 0.7 (`_ns`) | 0 | unchanged | **+1.4..+5.5 dB** masked NMR, segSNR -0.8..-2.4 |
| (4) loading thresholds 0.375 (alone) | 0 | changed | +0.6..+2.9 dB, WC -0.9 dB |
| (1)+(4) (`_nsl`) | 0 | changed | **+2.9..+5.2 dB**, segSNR -0.2..-2.3 |
| (1) shaping in bands 1-2 as well | 0 | unchanged | no gain over band 0 alone |
| (1) fixed tilt away from 6 kHz | 0 | unchanged | WC +1.3, notes -0.9; segSNR -3 dB: not worth it |
| (2) backward-adaptive LPC predictor (float) | 0 | changed | tones +12..+20 dB, onsets/pads/sub-bass much worse; net loss |
| (3) trellis, 4 paths, d = 1 / 2 band samples (float) | +83 / +167 µs | unchanged | +0.0..+0.3 dB: not worth the delay |
| (4) Jayant adapt 0.5 / 1.0, µ 4 / 16, step leak 1/64 / 1/256 | 0 | changed | µ 16 mixed (+0.6 / -0.8 / +0.8 / +2.2 / +0.3); the rest ≤ +0.8 dB, several worse |

### Main table (measured)

| codec | masked NMRtot FF / WC / CoE / notes / syn | ADF % | quiet-fifth NMRtot | segSNR |
|---|---|---|---|---|
| Opus 320 | -24.4 / -26.2 / -25.8 / -28.7 / -28.6 | 0.0 / 0.0 / 0.0 / 0.0 / 0.3 | -25.7 / -26.5 / -26.2 / -26.5 / -26.1 | 26.3 / 31.9 / 29.2 / 40.5 / 35.9 |
| AAC 320 | -20.5 / -22.6 / -24.3 / -25.7 / -25.8 | 0.0 / 0.0 / 0.0 / 0.0 / 0.2 | -21.8 / -22.7 / -23.7 / -23.5 / -30.2 | 33.5 / 35.9 / 38.6 / 55.9 / 43.6 |
| `standard` (`sb372hf_a_fx`) | -21.2 / -15.0 / -12.0 / -9.8 / -13.1 | 0.0 / 3.0 / 5.8 / 19.5 / 6.7 | -19.1 / -21.0 / -7.0 / -18.8 / -14.6 | 36.7 / 41.7 / 37.9 / 43.1 / 41.2 |
| `sb372hf_a_ns_fx` | -22.6 / -20.5 / -15.1 / -12.5 / -15.2 | 0.0 / 0.0 / 3.7 / 14.3 / 3.9 | -22.7 / -24.2 / -10.4 / -19.4 / -14.5 | 34.6 / 39.7 / 35.5 / 42.3 / 40.4 |
| `sb372hf_a_nsl_fx` | -24.1 / -19.6 / -16.4 / -15.0 / -16.2 | 0.0 / 0.0 / 2.9 / 9.5 / 4.6 | -23.4 / -23.2 / -11.2 / -20.4 / -20.5 | 36.2 / 39.4 / 37.3 / 42.7 / 41.0 |
| `clear` (`sb372hf_c_fx`) | -21.2 / -17.3 / -12.0 / -9.6 / -13.5 | 0.0 / 0.3 / 5.3 / 20.2 / 8.5 | -20.2 / -23.5 / -7.3 / -18.8 / -14.6 | 37.3 / 41.8 / 38.7 / 43.0 / 41.3 |
| `sb372hf_c_ns_fx` | -21.9 / -21.1 / -14.7 / -12.1 / -15.3 | 0.0 / 0.0 / 3.8 / 14.8 / 6.1 | -22.0 / -25.7 / -10.4 / -19.4 / -14.5 | 35.8 / 40.8 / 37.0 / 42.3 / 40.7 |
| `sb372hf_c_nsl_fx` | -22.8 / -20.2 / -15.8 / -14.7 / -16.6 | 0.0 / 0.0 / 2.9 / 10.4 / 6.6 | -22.5 / -25.0 / -11.4 / -20.4 / -20.5 | 37.8 / 40.6 / 39.3 / 42.7 / 41.3 |

A-weighted segmental NMR moves the other way (`_ns` 1.1-3.0 dB worse, `_nsl` within 1.0 dB
except WC 3.7 worse): A-weighting has no masking, and the shaping puts more noise under the
bass. On that measure both stay 3.3-8.2 dB better than Opus 320 on every track.

Synth parts (masked NMRtot dB, measured; Opus / `standard` / `_ns` / `_nsl`): soft dark pad
-28.1 / -23.8 / -27.8 / -30.7; very soft pad -29.9 / -24.3 / -27.3 / -32.2; electric piano hard
then soft -39.7 / -6.5 / -9.7 / -9.5; soft electric piano -41.0 / -23.4 / -25.2 / -25.8; 440 Hz
sine -30 dBFS -49.3 / -19.7 / -21.9 / -20.6; 8 kHz sine -47.6 / -14.1 / -13.4 / -12.2; supersaw
stabs -24.3 / -22.6 / -22.6 / -26.2; sub-bass drop -14.1 / +0.1 / -0.3 / -5.8.

### (1) In-band noise feedback (encoder only)

`fx::SubbandAdpcmNsFx` / `fx::BandShaper`: each band sample `x` is coded as
`x + Σ c_k·e[n−k]`, `e = recon − x`, with `1 − Σ c_k z^−k = A(z/γ)·(1 − β z^−1)`, so the coding
error becomes `Q(z) / (A(z/γ)(1 − β z^−1))`: the quantiser's white noise coloured by the band
signal's own envelope. `A` is an LPC of the band's own input (running autocorrelation,
λ = 1 − 2^−7 ≈ 10.7 ms, refit every 16 band samples). Past samples only: no look-ahead, no
delay, no bits, and the decoder never sees it (the stream is an ordinary `standard` stream; a
test keeps the shipping decoder in step with the encoder's band coders through resync fields
and stereo switches). The feedback is clamped to the quantiser's range.

A fix found on the way: the running sums `Σ λ^(n−m) x[m] x[m−k]` are not a valid
autocorrelation; on a pure tone Levinson met |k| ≥ 1 at order 2 and stopped at order 1. The
exact autocorrelation of the exponentially windowed signal is `λ^(k/2)` times them (positive
definite); it is in the lag window now (a test fits a tone at order 2).

Sweep (measured, masked NMRtot FF / WC / CoE / notes / syn; segSNR FF):

| shaping | masked NMRtot | ADF % | segSNR FF |
|---|---|---|---|
| none (`standard`) | -21.2 / -15.0 / -12.0 / -9.8 / -13.1 | 0.0 / 3.0 / 5.8 / 19.5 / 6.7 | 36.7 |
| every band γ 0.5 / 0.7 / 0.85 / 0.94 (order 8) | FF -22.1 / -22.0 / -21.8 / -21.5; WC -19.2 / -20.6 / -21.6 / -22.1; notes -11.9 / -12.5 / -12.4 / -12.1; syn -14.5 / -15.0 / -14.7 / -12.5 | notes 13.1 / 11.4 / 12.7 / 14.1 | 35.5 / 34.6 / 33.3 / 32.1 |
| band 0 only, γ 0.6 / **0.7** / 0.8 (order 4) | -22.6 / -19.9 / -15.0 / -12.2 / -14.9; **-22.6 / -20.5 / -15.1 / -12.5 / -15.2**; -22.7 / -21.2 / -15.1 / -12.4 / -15.7 | notes 14.1 / 14.3 / 13.4 | 35.2 / 34.6 / 33.9 |
| band 0 γ 0.7, order 8 / 12 | -22.7 / -20.6 / -15.1 / -12.5 / -15.4; -22.6 / -20.5 / -15.1 / -12.6 / -15.4 | | 34.7 / 34.6 |
| band 0 0.7, bands 1-2 0.85 | -21.8 / -20.6 / -14.8 / -12.4 / -14.2 | | 34.5 |
| band 0 0.7 + tilt β 0.5 | -22.2 / -21.8 / -15.2 / -11.6 / -15.3 | notes 17.3 | 31.6 |
| tilt β 0.8 alone | -22.3 / -18.7 / -14.7 / -11.1 / -14.9 | | 33.4 |

Band 0 does nearly all the work (its flat noise over a bass-heavy band is the main problem);
order 4 is as good as 8 or 12; γ above 0.8 or shaping in every band piles noise under the bass
(the notes excerpt's 163 Hz band went +14 dB at γ 0.7 in every band before the lag fix) and
costs SNR. Extreme settings break down: every band γ 0.94 with tilt 0.9 took the synthetic
`gen` signal's peak error to +3.5 dBFS (`standard` -4.1); `_ns` stays at -4.1, `_nsl` -3.9.

### (2) Better prediction: backward-adaptive LPC (float, decoder change)

`BandCoder::with_blpc`: the two sign-sign poles replaced by an LPC of the reconstructed signal
(same running autocorrelation and lag window, refit every 16 samples, same at both ends; the
zero section kept). Float codec only, measured against float `sb372hf_a`:

| | masked NMRtot | ADF % |
|---|---|---|
| float `sb372hf_a` | -21.0 / -13.8 / -12.3 / -10.5 / -12.9 | 0.1 / 7.3 / 7.0 / 19.2 / 7.5 |
| LPC order 8 / 16 | -21.4 / -20.3 / -10.2 / +2.2 / -9.1; -21.5 / -20.1 / -10.1 / -0.6 / -9.2 | notes 28.6 / 29.7 |
| order 16, faster forgetting (2^−6) | -21.3 / -16.2 / -8.2 / +1.9 / -3.4 | |
| order 16, bandwidth expansion 0.97 | -21.4 / -19.7 / -9.0 / +1.0 / -5.3 | |

Steady tones gain 12-20 dB (sines 110 Hz-8 kHz, sustained piano), but onsets, soft pads and the
sub-bass drop get much worse: a high-gain predictor trained on the last note keeps "ringing"
into the next. Faster tracking and bandwidth expansion make it worse, not better. A blend of
the two predictors by their recent errors was tried and removed (as written, the poles adapted
on the blended residual, not their own, so it measured nothing). To be useful it would need a
proper switched/parallel design, a bit-exact fixed-point Levinson for both ends, ~2x the pack's
predictor work (estimate). Parked.

### (3) Trellis / delayed decision (float, encoder only, adds delay)

The existing `adpcm::Trellis` (MSE cost) does not run with adaptive stereo, so measured on fixed
M/S with `standard`'s allocation (`sb372ms_m168~A8.6.3.0~B6.5.3.0`): 4 paths, d = 1 band sample
(+4 samples, **83 µs**): +0.1 / 0.0 / 0.0 / -0.2 / +0.1 dB masked NMR, segSNR +0.1 / 0 / +0.2 /
0 / +0.1; d = 2 (+167 µs): +0.3 / +0.2 / +0.1 / -0.1 / +0.1. Not worth the delay (or a fixed-point
port). A perceptually weighted trellis cost was not tried.

### (4) Step-size adaptation (decoder change)

| | masked NMRtot | ADF % | segSNR |
|---|---|---|---|
| `standard` | -21.2 / -15.0 / -12.0 / -9.8 / -13.1 | 0.0 / 3.0 / 5.8 / 19.5 / 6.7 | 36.7 / 41.7 / 37.9 / 43.1 / 41.2 |
| loading 0.375 (`~s0.375~g0.375`) | -22.4 / -14.1 / -13.3 / -12.7 / -13.7 | 0.1 / 5.9 / 4.9 / 13.4 / 7.4 | 38.0 / 41.6 / 39.4 / 43.2 / 41.7 |
| loading 0.4375 | -22.1 / -14.7 / -12.7 / -12.0 / -13.5 | 0.0 / 3.6 / 5.4 / 15.3 / 6.8 | 37.6 / 41.6 / 39.0 / 43.2 / 41.5 |
| Jayant adapt 0.5 / 1.0 (0.7 today) | -20.7 / -15.0 / -12.0 / -3.8 / -13.4; -21.1 / -14.8 / -11.7 / -7.2 / -12.2 | notes 20.1 / 18.9 | |
| µ 4 / 16 (8 today) | -19.5 / -15.1 / -11.2 / -2.5 / -11.9; -21.8 / -14.2 / -12.8 / -12.0 / -13.4 | | |
| step leak 1/64 / 1/256 (1/128 today) | -18.9 / -14.8 / -11.3 / -4.2 / -12.1; -22.0 / -15.0 / -12.4 / -9.6 / -13.1 | | |

Loading 0.375 (the step sits ~4 dB higher, fewer attack overloads; the same setting the
high-rate presets use, `hq_presets.md`) is the only clear gain, and it combines with (1): `_nsl`.
The step leak 1/128 was set for loss recovery (2026-09-10), so 1/256 was not pursued.

## Under loss and bit errors (measured)

`codec-lab report`, segSNR FF / WC / CoE: 5 ms fades (`--loss 0.000167 --burst 60`):
`standard` 33.8 / 38.6 / 34.9, `_ns` 32.0 / 37.0 / 32.7, `_nsl` 33.7 / 36.7 / 34.6; 1 % random
groups: 18.2 / 19.5 / 17.6, 18.1 / 19.4 / 17.5, 18.3 / 19.4 / 17.6. The differences are the clean
ones; recovery is unchanged.

`codec-lab link --mode standard --pack --stereo <preset>` (the real block plan, BCH, receiver and
pack path; the shaped encoder on the rack side), segSNR FF / CoE and concealed groups FF:

| | clean | BER 1e-3 | BER 3e-3 | 20 ms fades |
|---|---|---|---|---|
| `standard` | 36.4 / 37.5 | 35.1 / 36.4, 208 | 26.6 / 26.8, 4916 | 35.2 / 36.2, 6720 |
| `_ns` | 34.2 / 35.1 | 33.2 / 34.3, 208 | 25.8 / 25.9, 4916 | 33.1 / 33.9, 6720 |
| `_nsl` | 36.2 / 37.1 | 34.6 / 35.9, 208 | 26.2 / 26.5, 4908 | 35.0 / 35.9, 6720 |

Hard pan (`wc_panL_ref`): the silent ear stays at -82.1 dBFS with `_ns`, as with `standard`.

## CPU (host ratio measured, boards not run)

`codec-lab time` (best of 9, FF and the synth): `_ns` / `_nsl` encoder ×1.042-1.051 of
`standard`, decoder ×0.99-1.013 (noise: the decoder is the same code). Order 8 was ×1.08-1.09,
every band ×1.28. **Estimate** for the rack: the RT1176's measured `standard` encode of ~17.4k
cycles a block at 798 MHz would become ~18.1-18.3k (+0.7-0.9k a stereo mix a block); RT1062 and
RP2350 the same ratio. Counting operations instead (calc): 2 shapers × 4 band-0 samples a block
× ~35 cycles plus a 4th-order Levinson every 4 blocks, ~0.35k cycles a block, about 2 %. The
shaper is f32 (the rack's M7s and the M33 have single-precision FPUs). Packs never encode: no
pack cost. `_nsl`'s threshold change costs nothing.

## Structure notes

- **Noise feedback (`_ns`, `_nsl`): lab only.** The feedback is recon − original band sample,
  never recon − quantiser input (the error history is the only thing fed back); no
  reflection-coefficient threshold switches it off or ramps it back (a failed Levinson step
  keeps the lower-order fit; nothing else gates it); no cross-quantiser feedback (each band's
  own quantiser only; bands 1-3 are not shaped in the presets). The shaping filter comes from
  an LPC of the *encoder's input*; it is not a pre-filter and not from the predictor.
- **Loading thresholds 0.375:** a fixed parameter; a decoder change, so a new
  link-profile family (MP10).
- **Backward-LPC prediction:** decoding stays normal after loss, no signal-dependent resets.
- **Trellis:** not recommended.
- No change to allocation (fixed allocation), filter bank, word widths, emphasis or the loss
  path.

## Blind set

`~/Documents/codec_listen/quality1/`: frontier, wintercircle, creation (45 s), notes (17 s),
synth (97 s), each `<excerpt>_A..E.wav` shuffled per excerpt + `<excerpt>_REF.wav` +
`<excerpt>_ratings.txt`, README.txt. Lettered: `standard`, `_ns`, `_nsl` (all fixed point), the
untouched excerpt (hidden control) and Opus 320 (hidden target). Keys:
`~/Documents/codec_listen/quality1_key/`. Every file is time-aligned and within 0.07 dB of REF's
level (measured). Not rated.

## Recommendation (before the listen)

1. **Listen first.** The proxy says `_ns` and `_nsl` are better everywhere; the ear decides.
2. If `_ns` is heard as better: it is the cheapest win there is here. Rack encoder only, no pack
   or link-profile change, ~4-5 % more rack encoder CPU (estimate).
3. `_nsl` adds 1-2.5 dB more on four tracks (WC 0.9 dB less) but changes the decoder: a new link
   profile and a pack update. Only if the ear prefers it to `_ns`.
4. Do not pursue trellis. Park the backward-LPC predictor (tones yes, onsets no).
5. Even `_nsl` leaves 6.6-13.7 dB of masked NMR to Opus 320 on four tracks. With fixed allocation
   and no added delay, the next levers are band 0's leak across the 8-tap split (a better
   second-stage pair at the same delay, not tried) and the step after onsets.

## Code (this branch)

- `core/codec/src/fx.rs`: `BandShaper`, `SubbandAdpcmNsFx`, `BandCoderFx::range`,
  `SubbandAdpcmFx::encode_with`; tests `ns_tests::*` (5).
- `core/codec/src/sbadpcm.rs`: `Config::ns_gamma/ns_order/ns_tilt`, `blpc/blpc_shift/blpc_bw`;
  lab presets `SB372HF_{A,C}_NS`, `SB372HF_{A,C}_NSL`.
- `core/codec/src/adpcm.rs`: `BandCoder::with_blpc`, `with_blpc_params`; test
  `blpc_tests::backward_lpc_predicts_a_tone`.
- `tools/codec_lab`: `masked_nmr.py`; overrides `~N` `~O` `~T` (shaping), `~L` `~F` `~W` (backward
  LPC), `~m` (µ), `~K` `~D` (trellis); `_fx` names and `link --stereo` build the shaped encoder.
- Tests: `cargo test --target aarch64-apple-darwin -p osrf-codec` (47 pass, 1 ignored);
  `-p osrf-audio -p osrf-link-mode -p osrf-audio-runtime` pass; `osrf-codec` builds for
  thumbv7em-none-eabihf and thumbv8m.main-none-eabihf (`arm-dsp,ram-code`).

## Reproduce

```
cargo codec-lab run in.wav --codec sb372hf_a_ns_fx --out ns.wav
cargo codec-lab run in.wav --codec 'sb372hf_a~N0.7:0:0:0~O4_fx' --out ns.wav     # the same, by override
tools/codec_lab/masked_nmr.py in.wav std=std.wav ns=ns.wav [--parts synth_parts.txt] [--align]
cargo codec-lab time in.wav --codecs sb372hf_a_fx,sb372hf_a_ns_fx,sb372hf_a_nsl_fx --reps 9
cargo codec-lab link in.wav --mode standard --pack --ber 0.001 --stereo sb372hf_a_ns
cargo codec-lab run in.wav --codec 'sb372hf_a~L16' --out blpc.wav                 # float, backward LPC
cargo codec-lab run in.wav --codec 'sb372ms_m168~A8.6.3.0~B6.5.3.0~K4~D1' --out tr.wav
```

## Current three-mode comparison and Low latency mono revision (2026-10-22)

Host renders using the current fixed-point encoders and the five existing
quality1 reference excerpts; clean transport, no RF and no listening verdict.
`tools/codec_lab/masked_nmr.py` scores the 80 Hz–18 kHz audible-band proxy
(lower is better). Reproduction artifacts are in ignored
`target/three-mode-quality`, rendered by `codec-lab`.

| Reference | Standard shaped | Low latency | Direct |
|---|---:|---:|---:|
| frontier | -22.64 | -17.28 | -18.88 |
| wintercircle | -20.83 | -13.78 | -11.33 |
| creation | -15.06 | -11.72 | -14.52 |
| notes | -12.47 | -8.97 | -10.14 |
| synth | -15.43 | -11.64 | -5.70 |

Standard scored best on all five; Low latency beat Direct on two and Direct
beat Low latency on three. This does not establish listening preference,
loss robustness, or quality above18 kHz. Standard rolls off near17 kHz.
Jacob chose to retain both Low latency and Direct.

For the Low latency mono capacity fix, sum each reference's L/R channels
with equal weighting and duplicate the result to both channels; compare
`sb192m_t8_fx` with `sb180m_t8_fx`. Only the 18–24 kHz subband allocation
changes (three bits to two); filters/delay/predictor/detection are unchanged.
New-minus-old NMR proxy changes in dB: frontier+0.007, wintercircle+0.047,
creation+0.004, notes+0.002, synth+0.012. The largest change is below0.05 dB
on these five excerpts in the measured band. This is not proof of inaudibility
and does not characterize the reduced highest-band precision. Stereo is unchanged.
The revised pair uses new air family13; four mono now fit with control at1Mb/s.
