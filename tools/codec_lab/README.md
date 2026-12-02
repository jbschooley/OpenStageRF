# codec-lab

Host tool for listening tests and measurements of the wireless-audio codecs in
`core/codec` (step B of `PLATFORM_PLAN.md`). No hardware involved.

```bash
cargo codec-lab list                                   # codecs, bit rates, delays
cargo codec-lab gen synth.wav --seconds 12             # synthetic reference (sweep, decays, noise, quiet, pans, clicks)
cargo codec-lab gen tone.wav --tone 1000               # a single tone
cargo codec-lab report song.wav                        # every codec: kb/s, delay, SNR, segSNR, peak error
cargo codec-lab report song.wav --chunk 5 --loss 0.01  # SNR per 5 s chunk, with 1 % random group loss
cargo codec-lab run song.wav --codec sb324ms --out song_sb324.wav --diff song_sb324_diff.wav
cargo codec-lab blind song.wav --out-dir listen/       # song_A.wav … song_I.wav, key + rating sheet

# Reference points from commercial codecs via ffmpeg (aptX, aptX HD, SBC, Opus), aligned automatically:
EXTRA=$(tools/codec_lab/extern.sh song.wav song_ext)
cargo codec-lab report song.wav ${=EXTRA}            # zsh; bash: $EXTRA
cargo codec-lab blind  song.wav --out-dir listen/ ${=EXTRA}
```

Input: 48 kHz WAV, 16/24/32-bit integer or 32-bit float, mono or stereo.
Convert anything else first, e.g.

```bash
ffmpeg -i song.flac -ar 48000 -ac 2 -c:a pcm_s24le song.wav
```

Outputs are 24-bit WAV, time-aligned to the input (the codec's algorithmic
delay is trimmed off the front), so files can be A/B'd sample for sample in
any player or DAW. The `--diff` file is `input − output` boosted by 20 dB:
the artefacts on their own.

## Fixed-point build

`core/codec/src/fx.rs` is the integer implementation of the sub-band codec
for the RP2350 (same presets, same stream format, its own bit-exact
encoder/decoder pair; not bit-compatible with the float codec).  Every
shipping preset is also available as `<name>_fx` (`sb384as_fx`,
`sb324as_fx`, `sb192m_fx`, `sb168m_fx`), and `--only` / `--codec` accept
`_fx` on any lab preset too (`sb384as_o14_fx`).  Measured 2026-09-12 on the
three reference tracks the `_fx` presets sit within 0.1 dB of the float
ones on SNR, segSNR and quietSNR, and behave the same under loss.

## Blind rating

`blind` writes one file per codec (plus the untouched reference) under
shuffled letters and two text files: `<stem>_ratings.txt` to fill in and
`<stem>_key.txt` that says which letter is which. Rate before opening the
key. `--seed` changes the shuffle.

## Lab helpers (2026-10-15)

```bash
LAB_ONLY='sb372rs_m168_fx,sb372rs_m168~A8.6.4.0~B6.4.3.0_fx' cargo codec-lab report in.wav  # any name, overrides too
cargo codec-lab time in.wav --codecs sb372rs_m168_fx,sb372hf_b_fx      # host ns per group, ratios to the first
cargo codec-lab qmf in.wav --taps 168 --zero 3 --out tree.wav          # the tree alone, band 3 zeroed
cargo codec-lab link in.wav --mode standard --pack --stereo sb372hf_b   # a lab preset in standard's blocks
tools/codec_lab/spectral_metrics.py in.wav std=a.wav new=b.wav         # band NMR, A-weighted noise, >18 kHz
```

See `docs/codec/hf_realloc.md` for the 0-bit-band presets these were added for.

## Quality study helpers (2026-10-15)

```bash
tools/codec_lab/masked_nmr.py in.wav std=a.wav new=b.wav [--align] [--parts p.txt]  # masked NMR (PEAQ-style proxy)
cargo codec-lab run in.wav --codec sb372hf_a_ns_fx --out ns.wav       # band-0 noise feedback (encoder only)
cargo codec-lab run in.wav --codec 'sb372hf_a~N0.7:0:0:0~O4~T0.5:0:0:0_fx' --out x.wav  # γ by band, LPC order, tilt
cargo codec-lab run in.wav --codec 'sb372hf_a~L16~F7~W0.98' --out x.wav   # float: backward-LPC predictor
cargo codec-lab run in.wav --codec 'sb372ms_m168~K4~D1' --out x.wav       # float: trellis, 4 paths, 1 band sample
cargo codec-lab run in.wav --codec 'sb372hf_a~m16_fx' --out x.wav         # companding µ
```

See `docs/codec/quality1.md`.

## Codecs (2026-09-09 first cut, untuned)

| name | kb/s | delay | what |
|------|-----:|------:|------|
| pcm16 | 1536 | 0 | reference; does not fit the radio |
| mulaw | 768 | 0 | G.711-style 8-bit log |
| ima | 384 | 0 | IMA ADPCM, the bring-up codec |
| sb576 / sb480 / sb384 | 576 / 480 / 384 | 0.88 ms | 4-band sub-band ADPCM, L/R, fixed allocation |
| sb384ms / sb324ms / sb252ms | 384 / 324 / 252 | 0.88 ms | same, mid/side with fewer side bits |

Delay is QMF analysis + synthesis only (16-tap prototype; `--taps 8` gives
0.38 ms at lower stop-band rejection). Radio, converters and buffering are
not included; see `PLATFORM_PLAN.md` §4.6 for the whole budget.

First numbers on the synthetic reference (whole-file SNR / segmental SNR):

| codec | no loss | 1 % group loss |
|-------|--------:|---------------:|
| mulaw | 36.8 / 36.4 | 22.8 / 28.2 |
| ima | 25.4 / 43.2 | −8.8 / −14.3 |
| sb576 | 32.4 / 46.6 | 17.1 / 18.5 |
| sb384 | 27.7 / 39.4 | 16.3 / 17.5 |
| sb324ms | 23.9 / 35.8 | 15.5 / 17.1 |
| sb252ms | 16.2 / 30.9 | 13.1 / 16.1 |

Whole-file SNR is dominated by the −6 dBFS sweep to 20 kHz, which no
sub-band ADPCM likes; segmental SNR is closer to what you hear. IMA has no
leak in its state, so one lost group leaves a permanent error until the
signal goes quiet: fine for bring-up without loss, not for the product.

## Real music (45 s excerpts, segmental SNR in dB)

Third cut, 2026-09-10. `quiet` = segmental SNR over the quietest fifth of
segments. Sub-band presets now use the 24-tap QMF (1.38 ms round trip)
except `sb384ms_t16` (0.88 ms), which is there to answer whether the extra
0.5 ms is audible.

| codec | kb/s | latency | Final Frontier (loud, dense) | quiet | Winter Circle (piano) | quiet |
|-------|-----:|--------:|-----:|-----:|-----:|-----:|
| aptX HD (ffmpeg) | 576 | 1.9 ms round trip | 54.0 | 62.7 | 64.4 | 54.7 |
| **sb576** | 576 | 1.38 ms | 47.4 | 52.9 | 57.6 | 53.5 |
| **sb480** | 480 | 1.38 ms | 44.0 | 50.8 | 55.3 | 50.7 |
| aptX (ffmpeg) | 384 | 1.9 ms | 42.0 | 51.1 | 53.5 | 44.8 |
| **sb384** | 384 | 1.38 ms | 39.4 | 47.4 | 50.9 | 45.7 |
| **sb384ms** (M/S) | 384 | 1.38 ms | 38.9 | 47.0 | 51.2 | 45.4 |
| **sb384_nfc / sb384ms_nfc** | 384 | 1.38 ms | 39.1 / 38.6 | 46.9 / 46.5 | 50.5 / 50.8 | 45.6 / 45.2 |
| **sb384ms_t16** | 384 | 0.88 ms | 38.2 | 45.0 | 48.8 | 44.4 |
| ima | 384 | 0 | 38.2 | 44.8 | 45.2 | 43.2 |
| **sb324ms** | 324 | 1.38 ms | 35.2 | 43.0 | 47.3 | 43.2 |
| SBC, 1 ms config (ffmpeg) | 384 | 0.8 ms | 31.9 | 39.0 | 39.0 | 34.8 |
| **sb252ms** | 252 | 1.38 ms | 30.2 | 37.6 | 41.7 | 38.8 |
| mulaw | 768 | 0 | 37.4 | 37.3 | 36.5 | 34.6 |
| Opus CELT 2.5 ms (ffmpeg) | 384 | (aligned; ~5 ms live) | 28.8 | 29.0 | 36.3 | 34.4 |

History at 384 kb/s L/R: first cut 30.8 / 40.4; second cut 38.2 / 47.0;
third cut 39.4 / 50.9. Gap to aptX: 2.6 dB dense, 2.6 dB piano.

### What changed, cut by cut

Second cut (measured with `codec-lab sweep`):

1. Allocation 7/4/2/3 instead of 6/4/3/3 (+1 dB), the aptX split.
2. Companded (µ-law-style, µ = 8) quantiser instead of uniform: +7 dB on the
   dense track, peak errors from −5 dBFS to −10. With 7 bits and a uniform
   quantiser the range is a few dozen steps, and transients after quiet
   passages overloaded it for several samples.
3. Two poles on reconstructed samples plus zeros on reconstructed
   differences (the G.726 / aptX predictor structure): +3 dB on piano.
4. Step floor at −84 dBFS with the log-domain leak aimed at it (the first cut
   floored quiet passages at about −48 dBFS, which was "fuzzy in quiet
   sections").

Third cut:

5. 24-tap QMF prototype (−33 dB stop band, 0.015 dB ripple): +1 dB dense,
   +2.4 dB piano, for +0.5 ms.
6. Predictor 2 poles + 24 zeros in the two low bands, + 12 zeros in the high
   bands (aptX's lengths): small gain.
7. Pre-emphasis 0.6 before the filter bank, de-emphasis after: +0.4 / +1 dB.
8. Noise-feedback shaping (γ = 0.5) as `_nfc` variants: SNR −0.3 dB by
   construction; only the ear can rate it.
9. Mid/side split 8/4/2/3 over 6/4/2/3.

Measured as no gain and left alone: adaptation speed, Jayant loading
thresholds, transient attack escalation, dither (audible as fuzz).

Concealment after loss still needs its own pass (the zero predictor made it
worse: ~15 dB segSNR at 1 % loss).

## Blind listening notes, 2026-09-09 (Jacob, IEMs)

Final Frontier, second cut: pcm16 "good"; sb384ms "pretty good"; sb324ms "a
little fuzzy"; sb384 "fuzzy on loud parts"; sb384d (dither) "fuzzy"; SBC 1 ms
"still fuzzy". Winter Circle: sb384ms "good", sb384 "slightly less good".
First cut (before the step-floor and quantiser changes): every sb preset was
"fuzzy in quiet sections"; IMA and aptX HD "pretty good".

Takeaways: mid/side wins by ear at equal bit rate even where SNR says
otherwise (the side channel's noise is spatial and masked; the mid channel gets
8 bits in the low band). Dither is audible as fuzz at these bit depths and
should stay off. The remaining complaint on L/R at 384 kb/s is high-band noise
during loud passages.

Note on the `lag` column for Opus: ffmpeg's Opus decoder reads the stream's
pre-skip (120 samples here) and trims the encoder delay, so a file round trip
measures 0 ms. The codec's real latency in a live system is the 2.5 ms frame
plus CELT's lookahead, about 5 ms. aptX and SBC carry no such metadata, so
their measured lag is their true algorithmic delay.

Third cut, Winter Circle: sb384ms, sb384ms_nfc, sb384_nfc, sb384ms_t16 all
"good"; sb384 "pretty good"; sb324ms "good"; sb252ms "fuzzy"; IMA "slight
fuzziness"; µ-law "fuzzy". Final Frontier: sb384 and sb384ms_t16 "good";
"hard to tell the difference between all the sb384s"; µ-law fuzzy in quiet
parts; the Final Frontier master itself is heavily compressed on the loudest
section, so Creation of Earth was added as a third reference.

Takeaways: at 384 kb/s the noise-feedback and 24-tap variants are not
distinguishable by ear from the plain 16-tap version on this material, so the
0.88 ms bank is the candidate to ship; 324 kb/s crossed into "good" on piano
after the third cut; 252 kb/s is still audibly short.

## Creation of Earth (2026-09-10, 90–135 s, peaks at 0 dBFS over a −12 dB RMS)

segSNR at 384 kb/s: sb384 42.7, sb384ms 42.3, aptX 47.2, aptX HD 58.5,
SBC 35.8, IMA 40.1. Every ADPCM-family codec including IMA shows the same
−6.7 dBFS peak error here; aptX −9.1. Attenuating the input 6 dB moved the
peak error by exactly 6 dB and left SNR unchanged, and raising the step
ceiling changed nothing, so it is not clipping or a range limit: it is the
first samples of a large attack, which a backward-adaptive quantiser cannot
know about. Companding, attack escalation, loading and adaptation speed did
not move it. The remaining 4.5 dB to aptX on this track is mostly that.
Whether it is audible is a listening question; the attack itself masks it.

## Fourth cut, 2026-09-10: defaults, concealment, loss testing, full-band

**Defaults.** `sb384ms` is now the default: mid/side 8/4/2/3 + 6/4/2/3, 16-tap
QMF (0.875 ms), no dither, no shaping. `sb384ms_t24` is the 24-tap "quality"
variant (+0.5 ms, +1–2 dB). Chosen because three tracks of blind listening
could not separate the 16-tap, 24-tap and noise-shaped variants.

**Concealment and state forgetting.** The decoder's concealment now keeps its
difference history consistent with what it played and holds the step where
it was instead of leaking it toward the floor. The leak rates became
parameters (`--leaks pole/zero/zero_mu/step`) and were swept against clean
SNR and 1 % random group loss; the step leak and pole leak decide recovery,
the zero-coefficient leak barely matters. New defaults: pole 0.99, zero
0.996, step 1/128 (was 0.998 / 0.996 / 1/256). Cost ~0.5–1 dB clean, gain
3–4 dB under 1 % random loss.

**Loss testing.** `report --loss p --burst n` now models loss *events* that
drop `n` consecutive groups; `--loss 0.000167 --burst 60` is a 5 ms fade
about every half second, which is closer to a stage than 1 % random groups
(a hit every 8 ms, which never lets any backward-adaptive codec converge).

| codec | delay | clean segSNR (FF / WC / CoE) | 1 % random groups | 5 ms fades |
|-------|------:|------------------------------|-------------------|------------|
| sb384ms (default) | 0.88 ms | 37.7 / 47.9 / 40.6 | 18.8 / 22.8 / 19.0 | 34.9 / 43.9 / 37.5 |
| sb384ms_t24 | 1.38 ms | 38.3 / 49.6 / 41.6 | | |
| sb324ms | 0.88 ms | 34.1 / 44.3 / 36.6 | 18.3 / 21.5 / 18.5 | 31.8 / 40.8 / 34.0 |
| **fb384** (full-band, new) | **0** | 38.0 / 46.4 / 41.2 | 17.7 / 19.4 / 17.3 | 36.1 / 44.1 / 39.1 |
| fb480 | 0 | 43.9 / 52.7 / 47.3 | 18.3 / 20.4 / 17.8 | 41.6 / 49.9 / 44.7 |
| ima | 0 | 38.2 / 45.2 / 40.1 | −5.9 / −20 / −6.2 | −3.4 / −16 / −5.2 |
| ima_leaky (30 Hz predictor leak) | 0 | 37.4 / 43.4 / 38.5 | −2.9 / −9 / −2.2 | 1.7 / 6.5 / −1.8 |

**Full-band ADPCM (`fb384`, `fb384ms`, `fb480`).** The same band coder
(companded quantiser, 2 poles + 24 zeros, leaky state, pre-emphasis) applied
to the whole signal with no filter bank: zero codec delay. At 384 kb/s it
matches the sub-band default on SNR on all three tracks and recovers from
loss properly, which IMA cannot even with a leak added. Its noise is flat
across the spectrum where the sub-band codec's stays inside each band; only
listening says which is worse. It is the candidate for a lowest-latency mode
(about 0.75 ms analog-in to analog-out on the planned link instead of 1.6).

**IMA** is out as a product mode: standard IMA never recovers from a lost
group, and a leaky variant still collapses under realistic fades because its
step index diverges too.

Blind sets v4 (compact: reference, sb384ms, sb384ms_t24, fb384, fb480,
sb324ms, aptX, aptX HD): `*_v4_blind/` for all three tracks.

## Frozen menu, 2026-09-10

After three tracks of blind listening (Final Frontier, Winter Circle,
Creation of Earth; all 384 kb/s variants "hard to tell apart", fb384 and
sb324ms "maybe slightly more artifacts"), the shipping presets are frozen to
three. `codec-lab list` marks them `ship`; everything else is `lab` and stays
available for `run`, `report`, `blind` and `sweep` but is not a product mode.

| preset | kb/s | codec delay | role |
|--------|-----:|------------:|------|
| **sb384as** | 384 | 0.875 ms | default: adaptive stereo (M/S normally) 8/4/2/3 + 6/4/2/3, 16-tap QMF |
| **fb384** | 384 | 0 | lowest latency: full-band 4+4 bits, no filter bank |
| **sb324as** | 324 | 0.875 ms | extra FEC / third mix on the carrier: adaptive stereo 7/4/2/3 + 5/3/1/2 |

Updated the same evening: the fixed-M/S `sb384ms`/`sb324ms` were the frozen
choice until the hard-pan bleed below was heard; the adaptive-stereo versions
replaced them (identical on normal material, see "Adaptive stereo") after a
blind listen on the panned piano rated both "clean".

`sb384ms_t24` (24-tap QMF) measures +0.6 to +1.7 dB segSNR over the default
for +0.5 ms codec delay (1.375 vs 0.875 ms round trip; about 2.1 vs 1.6 ms
analog-to-analog on the planned link). It stays a lab preset: nobody could
separate it blind, and 0.5 ms is a third of the whole latency budget.

**Hard panning and M/S.** With mid/side coding a hard-panned source sits at
half amplitude in both M and S; the "silent" channel is reconstructed as
M − S, so the two coders' quantisation noise lands in the silent ear at the
codec's noise level rather than at digital silence. Measured on 15 s of
Winter Circle mono-summed and panned hard left (signal RMS −24 dBFS, peak
−7.5 dBFS; files `wc_panL_*.wav` in `~/Documents/codec_listen/`):

| codec | bleed into silent channel, RMS | peak |
|-------|-------------------------------:|-----:|
| sb384ms | −75 dBFS (51 dB below the source) | −51 dBFS |
| sb384ms_t24 | −75 dBFS | −51 dBFS |
| sb324ms | −69 dBFS (44 dB below) | −39 dBFS |
| sb384 (L/R) | −93 dBFS | −84 dBFS |
| fb384 (L/R) | −99 dBFS | −93 dBFS |

Same-ear masking does not apply across ears, and on headphones the bleed was
"barely audible but there". The fix is a per-group L/R vs M/S decision (the
way MP3, AAC and Opus switch stereo modes per frame; aptX is fixed L/R)
rather than dropping M/S, since M/S is what the ear preferred on normal mixes.

## Adaptive stereo (`sb384as`, `sb324as`), 2026-09-10

`Config::adaptive_stereo` lets the A/B domain follow the music: M/S for
normal mixes, L/R or R/L (channel A, the better-provisioned one, on the loud
side) for hard-panned material. The decision is **backward adaptive**: both
ends compute smoothed energies of the reconstructed S, R and L band samples
(~21 ms window) and switch to the domain whose weaker channel has 6 dB less
energy than the current one, at most once per 8 ms. No side bits, no added
latency. At a switch every linear piece of state (QMF delay lines, predictor
histories, emphasis) is transformed exactly into the new domain; predictor
coefficients come from the dominant contributor and the step is the weighted
sum of the two steps, so the switch is inaudible and both ends stay in step.

Results (`sb384as` vs `sb384ms`): identical on all three reference tracks
(the mode never left M/S); on the hard-panned piano the silent ear drops
from −75 to −92 dBFS RMS (pure L/R: −93) and segSNR rises 45.5 → 48.5 dB.
Under 5 ms fades and 1 % random loss the adaptive codec measured equal or
better on every seed tried, with or without side info.

**Resynchronisation.** A decoder that concealed groups can in principle make
a different mode decision from the encoder, and once the two disagree the
statistics they compute are self-consistent, so they would not re-converge
on their own. The codec therefore exposes the current domain as
`Encoder::side_info()` (2 bits) for the transport to carry in the stream
frame header and hand to `Decoder::apply_side_info()` with every frame; the
tool does this by default and `--no-side-info` models a transport that does
not. It never mattered in the runs above, but the frame flag is the product
design.

Blind set for the panned piano (reference, sb384ms, sb384as, sb384, sb324ms,
sb324as): `~/Documents/codec_listen/panL_blind/`.

## `quad_mono` through the link (2026-09-11)

Four mono mixes on the dual carrier (`--layout mono,mono,mono,mono`, the
WMAS insurance shape of plan R14) against two stereo mixes, Winter Circle
45 s, `--phy stream`, segmental SNR of the pack's output:

| condition | stereo,stereo (sb384as) | mono ×4, mix 1 or 3 (sb192m) |
|---|---:|---:|
| clean, sim PHY | 48.2 | 47.8 |
| BER 1e-3, `standard` | 45.1 (212 concealed) | 35.8 (3080 concealed) |
| BER 1e-3, `range` | 44.4 (68 concealed) | 42.4 (284 concealed) |
| 5 ms fades, 2 branches, `standard` | 47.3 (248 concealed) | 46.9 (264 concealed) |

Clean and under fades the mono mixes match the stereo ones.  Under bit
errors `standard` is weaker for mono: its low-band BCH is (7, 1) for a
mono mix against (7, 2) for stereo, because four mono mixes with t = 2
would need 20 more bits per block than the 1 Mb/s carrier has
(`LinkMode::bch`).  `range` gives the mono mixes t = 2 and closes most of
the gap; a quad-mono rack in a noisy room should run `range`.

## Mono codecs (`sb192m`, `sb168m`, `fb192m`), 2026-09-10

Each shipping stereo preset has a mono twin at half the bits: the same band
coder on one channel (`Config::mono`), decoder output to both ears. The tool
feeds a mono codec the mono sum of the input and scores against that.
Segmental SNR, clean / 5 ms fades (Winter Circle):

| codec | kb/s | Final Frontier | Winter Circle | Creation | fades |
|-------|-----:|-----:|-----:|-----:|-----:|
| sb384as (stereo) | 384 | 37.7 | 47.9 | 40.6 | 43.9 |
| sb192m | 192 | 38.9 | 47.6 | 41.8 | 43.7 |
| sb168m (`range`) | 168 | 36.6 | 43.3 | 38.2 | 40.0 |
| fb192m (`direct`) | 192 | 39.0 | 46.5 | 41.7 | 44.2 |

Mono at half the rate matches the stereo codec per channel, as it should.
Listening pair: `wintercircle_mono_ref.wav` vs `wintercircle_sb192m.wav`.

## The whole link: `codec-lab link`, 2026-09-10

`link` runs a WAV through every mix's encoder, `osrf-audio`'s block
transmitter, the simulator PHY (one transmitter, `--branches` receivers with
independent fades and bit errors), the receiver's dedup / FEC / concealment
and the pack's decoder for `--mix`, then scores the pack's output against
what it should have heard (through `--listen`, mono-summed for a mono mix).

```
cargo codec-lab link in.wav [--mode standard] [--layout stereo,stereo|mono,mono,mono,mono|stereo,mono,mono|stereo]
                     [--mix 0] [--listen stereo|left|right|sum] [--branches 2]
                     [--loss 0.00033 --burst 15] [--ber 0.001] [--out pack.wav] [--pack]
```

`--pack` (2026-10-11) runs the pack's receive path instead of the float codec on `take`: the
fixed-point codecs at both ends, each block's take recorded as an `osrf_audio::DecodeJob` and
replayed on the decoder (the pipelined pack), and the output concealment (`osrf_audio::plc`)
on what is played. Not modelled: D49 streaming (groups played before the block's check) and
the runtime's timing.

`--loss` is the probability a fade starts at a 333 µs block; `--burst 15` is a
5 ms fade. Results (segmental SNR, Creation of Earth):

| condition | standard | low_latency | direct | range |
|-----------|---------:|------------:|-------:|------:|
| clean (Winter Circle) | 47.9 | 47.9 | 46.4 | 44.3 |
| BER 1e-4 | 40.4 | 26.4 | 26.9 | 36.6 |
| BER 1e-3 | 38.5 | 12.9 | 10.1 | 36.6 |
| BER 3e-3 | 32.0 | 7.8 | 5.4 | 34.5 |
| 5 ms fades every ~1 s, one branch | 38.9 | 38.9 | 40.1 | 35.2 |
| same fades, two branches (WC) | 47.9 (0 lost) | | | |
| fades + BER 3e-4, two branches (WC) | 47.1 | 22.6 | 19.0 | 44.3 |

The clean numbers equal the codec-only numbers, as they must.

**Keyed, 2026-09-10.** Blocks are now AES-CTR encrypted with a one-byte keyed
tag (plan R16). In the BCH modes the tag byte is inside every mix's codeword
and covers the descriptor and the protected bits, so bit hits the FEC fixes
never fail it; in the detect-only modes it covers the parity bits, so a data
hit still costs only its group. After any failure the receiver re-arms (the
next passing block is concealed too), so garbage has to pass twice in a row
to be heard. Re-measured:

| condition | standard | low_latency | direct | range |
|-----------|---------:|------------:|-------:|------:|
| BER 1e-4 | 40.4 | 22.5 | 24.0 | 36.6 |
| BER 1e-3 | 38.2 | 8.1 | 7.2 | 36.6 |
| BER 3e-3 | 27.9 | 3.4 | 2.9 | 32.0 |
| fades, one branch | 38.9 | 38.9 | 40.1 | 35.2 |
| `--wrong-key` | digital silence, 0 of 135 000 garbage blocks decoded | | | |

The BCH modes lost nothing to the tag; the detect-only modes pay for parity-bit
hits (16 bits per block) with a concealed block plus the re-arm block. Before
the tag byte was folded into the codewords, a hit on it concealed a block and
cost `standard` 2 dB at 1e-4 and 14 dB at 1e-3.

**Mono verdict.** Blind: `sb192m` good; 168 and below show artifacts in quiet
passages. The 200 kHz mic link needs codec work (see the plan, §4.6).

## Through the direct-mode framing: `link --phy stream`, 2026-09-10

`--phy stream` replaces the frame-level simulator with `core/stream`: every
block is framed into the 332-bit air format (16-bit sync word, 8-bit period
header, 38 payload bytes, 4 guard bits), the impairments hit *bits* on each
branch (fades replace whole blocks with noise, `--ber` flips bits in sync
words and headers too, `--slips N` adds N one-bit clock slips per second),
and each branch's deframer has to hunt, lock, and recover the absolute
period before the transport sees anything. The pack plays two blocks behind
and the stream starts with 32 blocks of silence so the output lines up with
the sim path. The extra output line per branch is the deframer's account.

Creation of Earth, segmental SNR (`standard` / `range`), stream vs sim:

| condition | stream | sim | framing cost |
|-----------|-------:|----:|--------------|
| clean | 40.6 / 36.6 | 40.6 / 36.6 | 7 blocks to acquire the period after lock, once |
| BER 1e-4 | 40.4 / 36.6 | 40.4 / 36.6 | none |
| BER 1e-3 | 38.1 / 36.5 | 38.2 / 36.6 | none: headers are predicted, sync words tolerate 2 errors |
| BER 3e-3 | 28.0 / 31.3 | 27.9 / 32.0 | 1 sync miss in 135 000 blocks |
| 5 ms fades, one branch | 39.1 / 35.4 | 38.9 / 35.2 | 637 blocks lost for 42 fades: 15 faded + 2 missed syncs + 1 per fade; the re-lock is instant on the remembered bit grid |
| fades, two branches | 39.9 / 36.6 | 40.6 / 36.6 | 18 lost: fades on both branches overlapping |
| fades + BER 3e-4, two branches | 39.5 / 36.6 | 40.0 / 36.6 | |
| 2 clock slips per second, one branch | 38.1 / 34.6 | n/a | 222 blocks lost for 86 slips: ~2.6 blocks per slip (the misses, then a re-lock one bit off the old grid) |
| slips, two branches | 38.5 / 35.1 | n/a | 9 lost |

What the run changed in `core/stream`: **grid memory** (after an unlock the
first clean sync word on the old bit grid, within two bits, re-locks at
once with the period continuing, so a fade costs its own length plus the
two missed sync words instead of another 12 blocks of re-acquisition, and a
slip costs ~3 blocks instead of ~14), `MAX_MISSES` 3 → 2, and a period jump
now needs **three** consecutive header cycles disagreeing alike: with two,
a pair of identically corrupted cycles moved the period once in 135 000
blocks at BER 1e-3 and cost 16 blocks.

One codec observation fell out of the sample-level comparison (both paths
now start with the same 32 silent blocks, so the encodings are identical
and only the receiver differs): the 7 blocks concealed while the deframer
acquires the period are silence, yet `sb384as`'s decoder then differs from
the no-loss decoder by −20 dB for the first 50 ms of audio, −44 dB at
100 ms, and has converged by 0.4 s; `sb324as` and `fb384` show no
difference at all. So a concealed block in `sb384as` leaves a short tail
(the 8-bit low band's predictor and step state re-converging) rather than
a clean cut; the SNR figures above hide it (0.3 dB) but it is the thing
to look at if hits ever sound smeared rather than clicked.

## High-rate lab presets and new tools, 2026-10-14

`sb540rs_m168` / `sb516rs_m168` (three stereo mixes on a ~2 Mb/s carrier) and `sb804rs_m168` /
`sb768rs_m168` (one stereo mix on the 1 Mb/s carrier); their `_fx` builds run on
`osrf_codec::hq::fx` (10-bit tables). Results, overhead assumptions and the blind set:
`docs/codec/hq_presets.md`. Tools added for them:

- `LAB_ONLY` takes any name `make` knows, overrides included (`sb372rs_m168~A9.6.5.4_fx`).
- `LAB_VS_TREE=1 report`: score a sub-band codec against its own filter tree's unquantised
  output (the 16+8 tree alone caps SNR vs the input at ~45 dB).
- `report --ber P [--desc-bits 16] [--prot-bands N --bch-m M --bch-t T]`: bit errors under a
  model of the low-band BCH at the codec (any group width); matches `link --mode standard
  --ber` within 0.4 dB segSNR to 1e-3, optimistic at 3e-3.
- `time in.wav --codecs a,b,...`: host ns per group for encoder and decoder, ratios to the
  first codec, codec state size.

## The `pcm` link mode: `pcm-fec` and `link --mode pcm`, 2026-10-15

`pcm-fec` is the protection study behind the `pcm` link mode (16-bit stereo PCM on the
PROVISIONAL ~2 Mb/s block): candidate BCH schemes over the top bits of every sample, random and
Gilbert-Elliott burst errors, whole-block against per-sample concealment, and `--timing` for the
decoders' host cost. `link --mode pcm --layout stereo` runs the mode through the transport on the
provisional 2 Mb/s carrier (`--phy sim` or `stream`). Design, results and what is unverified:
`docs/link/pcm_mode.md`.

```
cargo codec-lab pcm-fec --list
cargo codec-lab pcm-fec in.wav [--schemes 2x8t6grp_k10,1x9t11_k10] [--bers 1e-3,1e-2] [--channels random,burst8] [--conceal mute|silence]
cargo codec-lab pcm-fec --timing in.wav
cargo codec-lab link in.wav --mode pcm --layout stereo --ber 1e-3 [--pack] [--phy stream]
```
