# The `pcm` link mode: one stereo mix of 16-bit PCM per ~2 Mb/s carrier

Branch `pcm-link`, 2026-10-15 (Jacob's request).  Tags: **[verified: host sim]** = a host test or
codec-lab run on this branch shows it; **[computed]** = arithmetic from the format;
**[estimate]** = scaled from host timing, not run on a board; **[unverified]** = nothing on
hardware.  **No FG23 or other 2 Mb/s radio exists on the bench: nothing here has run on a
radio, and the 2 Mb/s block itself is PROVISIONAL.**

**Renumbered when merged into `next` (2026-10-15):** branch `pcm-link` had `pcm` at local id 4,
family 4, profile 0x0402.  `codec-hf-ship` gave id and
family 4 to `clear` and family 5 to `standard` (`mode_profile_id.md` MP10),
so `pcm` is id 5, family 6, profile 0x0602.  Nothing else about the mode changed.

## 0. Summary

- **What:** link mode `pcm` (local id 5, family 6, link profile **0x0602** = `pcm` on `SINGLE_STEREO`): one
  stereo mix, 16 bits × 48 kHz × 2 = 1536 kb/s, no codec and no codec delay, on the PROVISIONAL
  ~2 Mb/s radio profile `fg23_4gfsk_2m`.  Not in the 1 Mb/s menu (`osrf_link_mode::ALL`).
- **Protection:** the top 10 bits of every sample under **two BCH(m 8, t 6) codewords**:
  codeword 0 over the even samples of the block, codeword 1 over the odd ones, both channels,
  each also covering the descriptor and the tag; **7 detection parity bits** inside the
  codewords (4 + 3) take the rest of the spare bits.  The low 6 bits are bare.  Every one of
  the 103 spare bits is used [computed].
- **Concealment:** a codeword that cannot be corrected costs only its 8 samples per channel,
  each filled from its two neighbours in the block (which the other codeword carried); both
  codewords lost, or the tag failing, is a lost block as in every other mode (the output
  concealment, the one-block re-arm).
- **Why this scheme:** on random errors it matches one long BCH(m 9, t 11) at every BER up to
  3e-3 and turns that code's whole-block dropouts at 1e-2 (10 a second) into 0.9 dropouts plus
  ~670 filled samples a second; on burst errors it has 1.8-6× fewer dropouts than the long
  code; its worst correctable block decodes in ~2/3 of the long code's time (2.9 vs 4.6 µs on
  the host), and its samples go on air in time order, so the rack still streams the block a
  group at a time (§3).
- **Against the high-rate codecs at the same BER** (random errors): PCM 75 / 61 / 76 dB segSNR
  (FF / WC / CoE) at 1e-3 vs sb804's 39 / 43 / 41 and sb768's 42 / 45 / 44; at 3e-3 71 / 57 / 71
  vs 26-34; at 1e-2 54 / 49 / 56 vs 2-4 (§4).
- **Runs where:** host only.  osrf-audio's PCM block (behind the `pcm` cargo feature),
  codec-lab (`pcm-fec`, `link --mode pcm`), and a runtime simulation (`TxPump` → simulated
  2 Mb/s air → `RxRadio`/`RxAudio`, keyed by the in-band beacon).  The board images build
  without the feature: a pack that sees profile 0x0602 mutes and reports it unsupported (MP6),
  as for any profile it cannot build (§8).
- **Latency:** the link-mode model gives the same 1.06 ms as `direct` (no codec delay, one
  block of FEC wait) [computed]; against `direct` on the real pipeline it should be ~0.25 ms
  more, because a PCM block is not played before its check (§6) [estimate].

## 1. Budget [computed]

The provisional 2 Mb/s block (`docs/codec/hq_presets.md` on `codec-hq-presets`; here
`osrf_stream::DUAL_2M_PROVISIONAL`): sync 16 + header 8 + **632 payload** + guard 4 = 660 bits,
3000 blocks/s = 1.98 Mb/s.

| item | bits |
|---|---:|
| payload | 632 |
| block descriptor (air format 3: generation, 2 reserved, 4 bits of side info, unused here) | 8 |
| keyed tag | 8 |
| in-band control bit (the payload's last bit) | 1 |
| PCM: 16 samples × 2 channels × 16 bits | 512 |
| **spare for protection** | **103** |
| two BCH(m 8, t 6) codewords, 48 parity bits each | 96 |
| detection parity (4 in codeword 0, 3 in codeword 1) | 7 |
| left | 0 |

The task brief's "≈95" assumed a 16-bit descriptor (`fr_plan_provisional` on `codec-c-port`).
Air format 3's descriptor is 8 bits and a one-mix block uses none of its side-info bits, so the
spare is 103.  Seven bits cannot buy another corrected error: t = 7 on one codeword needs 8
more parity bits (104 > 103), and no binary BCH symbol is narrower than m.  So they became
detection parity, which cuts the undetected wrong corrections in a block whose tag cannot be
checked (§2.3).  The radio profile in code (`radio::FG23_4GFSK_2M`) says 80 payload bytes; the
PCM block is 631 bits and its control bit goes at the end of whatever payload the profile has
(bit 631 on 79 bytes, 639 on 80).  If the FG23 profile lands at 80 bytes, 8 bits more are idle:
enough for t = 7 on one of the codewords.

Codewords: data = descriptor 8 + tag 8 + 8 samples × 2 channels × 10 bits + detection parity
(4 or 3) = 180 / 179 bits; with parity 228 / 227 bits, shortened from BCH(255, 207).

## 2. The design (`core/audio/src/pcm.rs`, `osrf_link_mode::Fec::PcmUep`)

### 2.1 Layout

```text
desc(8) │ g0 │ g1 │ g2 │ g3 │ det0(4) par0(48) │ det1(3) par1(48) │ tag(8) │ control bit
          each group 128 bits: sample i of the group (i = 0..3), left 16 bits then right 16, MSB first
offsets:   8  136  264  392    520      524       572      575         623      631
```

Samples go out in time order a group at a time, exactly as `osrf_codec::pcm::PcmLink` (the
mode's codec, same bits as the bench `Pcm16`) makes them, so the rack's group streaming (D49 S3:
each group to the PHY as soon as it is encoded) is unchanged.  Codeword j covers the samples s
with s mod 2 = j: on air the two codewords alternate every 32 bits (a sample's two codes).  The
codewords share the descriptor and the tag as the mixes of the BCH modes do: each is corrected
in turn and written back, so the second sees the descriptor and tag the first corrected.

### 2.2 Receiving a block

1. Both codewords are decoded, every time, whatever the other's result.  A
   codeword that decodes but fails its detection parity counts as failed.
2. Both decode: the keyed tag (descriptor + the top 10 bits of all 32 codes) is checked, as in
   every mode.  Pass: play.  Fail: concealed, re-arm (the one-block re-arm).
3. One decodes, one fails: the tag cannot be checked (it covers the lost samples).  If the
   receiver is not re-arming and the corrected descriptor names our plan, the block plays
   (`Outcome::Decoded { concealed: 0 }`) with the failed codeword's 8 samples per channel
   filled (`osrf_audio::conceal_samples`); otherwise it is concealed whole.  Such a block neither
   passes nor fails the tag: it does not re-arm and does not end a re-arm.  `RxStats::erased_samples`
   counts the filled samples.
4. Both fail: `Uncorrectable`, concealed whole by the existing output concealment, re-arm.
5. Low-bit errors pass through (the codec has no state for them to disturb).

`conceal_samples` fills a sample between two good ones with their mean (for longer runs, the
straight line), and holds the nearest good sample at the block's ends (sample 0 when the even
codeword is lost, sample 15 when the odd one is).  It uses nothing outside the block: no
earlier output, no later block.  Both channels are filled alike.  A `DecodeJob` (the pipelined
pack) records the mask (`Decoder::erase_samples`) and its replay fills the same samples.

Diversity (`check_pair`): both copies are checked whole, and one whole copy plays: a copy with
both codewords and its tag passing, else the copy that loses fewer codewords, a tie going to
the Chase distance and then to the first copy.  Nothing is moved between copies.
Play-before-verify (D49 S2b, `Receiver::speculate`) is off for PCM: its top bits are only right
once the codewords are corrected at the block's end (§6).

### 2.3 Why a tag-less block may play, and how often that is wrong

Garbage or a stranger's block reaches step 3 only when one codeword decodes by chance
(≈ V(228, 6) / 2^48 ≈ 6·10^-4 per codeword of random bits) and passes its detection parity
(1/16 or 1/8) [computed], and then only right after a passing block (a garbage block that fails
both codewords re-arms the receiver).  A real block whose surviving codeword was miscorrected
plays wrong top bits: in the study that happened 0 times in 3 × 45 s at every random BER up to
1e-2, and at most 0.44 samples/s in the burst channels (32-bit bursts at 1e-2) [verified: host
sim].  Without the detection parity the same two codewords (spread layout, three excerpts)
played 0.15 wrong samples/s averaged over the burst and random conditions at BER ≥ 1e-3; with
it, 0.

## 3. The protection study (`codec-lab pcm-fec`)

**Method.** Three 45 s excerpts (Final Frontier, Winter Circle, Creation of Earth: the
`hq_blind` reference set), 16-bit PCM blocks through a model of the transport: every scheme's
codewords built with `osrf_fec::WideBch` (the same decoder the mode uses), placed on air per
scheme, a channel, decoding in turn with shared bits written back, the keyed tag modelled (a
wrong protected bit passes it 1 in 256), the one-block re-arm, whole-block loss through the
shipping output concealment (`plc::Style::Mute`), per-sample fill through the transport's own
`conceal_samples`.  Channels: independent bit errors ("random"), and Gilbert-Elliott bursts of
mean 8 or 32 bits in which half the bits flip, at the same mean BER.  Metrics: segSNR as
`codec-lab report` (20 ms segments, each capped at 80 dB), whole blocks concealed per second
(each a mute envelope: the audible dropout), samples filled per second (both channels), and
played samples with a wrong protected bit per second (bold where not 0).  Every scheme spends at
most the 103 spare bits.  A first sweep ran 71 schemes (k = 4-8, 10, 12 for ten code and layout
families, and all 16 bits under one BCH(10, 10)) on one excerpt at 15 conditions (1 065 runs);
later sweeps added the detection parity and the fixed layouts; the table is the finalists on
all three excerpts.

Cells: **segSNR mean of the three excerpts (dB) / whole blocks concealed per s / samples filled
per s [/ wrong protected samples per s]** [verified: host sim]:

| scheme (all spend ≤ 103 bits) | random 1e-3 | random 3e-3 | random 1e-2 | burst8 1e-3 | burst8 3e-3 | burst32 1e-4 | burst32 1e-3 |
|---|---:|---:|---:|---:|---:|---:|---:|
| one BCH(m 9, t 11), top 8 bits | 59.9 / 0 / 0 | 54.6 / 0 / 0 | 48.4 / 2.3 / 0 | 55.8 / 11 / 0 | 38.4 / 46 / 0 | 72.2 / 6.3 / 0 | 38.7 / 69 / 0 |
| one BCH(m 9, t 11), top 10 bits | 70.8 / 0 / 0 | 66.3 / 0 / 0 | 56.1 / 10 / 0 | 60.7 / 19 / 0 | 35.5 / 77 / 0 | 72.3 / 7.4 / 0 | 37.0 / 83 / 0 |
| one BCH(m 10, t 10), all 16 bits | 77.4 / 0 / 0 | 77.4 / 0.04 / 0 | 10.2 / 315 / 0 | 41.0 / 76 / 0 | 12.6 / 264 / 0 | 70.0 / 12 / 0 | 28.6 / 123 / 0 |
| 2 × BCH(8, 6), top 10, any failure conceals the block | 70.7 / 0 / 0 | 66.3 / 0.09 / 0 | 31.5 / 80 / 0 | 57.5 / 25 / 0 | 31.0 / 96 / 0 | 72.0 / 7.9 / 0 | 36.2 / 87 / 0 |
| 2 × BCH(8, 6), top 10, bit-interleaved, spread among the low bits | 70.8 / 0 / 0 | 66.3 / 0 / 1 | 53.0 / 0.84 / 689 | 62.7 / 9.8 / 129 | 42.8 / 39 / 489 | 72.8 / 5.9 / 17 | 40.7 / 64 / 202 |
| **2 × BCH(8, 6), top 10, samples in time order (chosen)** | **70.8 / 0 / 0** | **66.3 / 0 / 1** | **53.2 / 0.91 / 668** | **58.3 / 3.2 / 614** | **41.9 / 17 / 2048** | **72.8 / 4.0 / 57** | **43.3 / 45 / 583** |
| 2 × BCH(8, 6), top 10, each codeword's samples in one half | 70.8 / 0 / 0 | 66.3 / 0 / 0 | 53.0 / 0.89 / 684 | 57.5 / 1.2 / 770 | 43.7 / 8.2 / 2454 | 74.0 / 0.58 / 95 | 53.9 / 6.7 / 1012 |
| 2 × BCH(8, 6), top 10, codeword = 8 consecutive samples | 70.8 / 0 / 0 | 66.3 / 0 / 0 | 42.9 / 0.89 / 684 | 46.1 / 1.2 / 770 | 26.9 / 8.2 / 2454 | 72.0 / 0.58 / 95 | 41.3 / 6.7 / 1012 |
| 3 × BCH(8, 4), top 10, interleaved | 70.8 / 0 / 0 | 66.1 / 0 / 10 | 45.4 / 1.3 / 1724 / **0.09** | 60.1 / 9.7 / 231 | 40.4 / 35 / 854 / **0.2** | 73.1 / 4.4 / 39 | 41.9 / 53 / 392 / **0.82** |
| 4 × BCH(8, 3), top 10, interleaved | 70.8 / 0 / 1 | 65.2 / 0 / 36 | 42.7 / 4.9 / 2428 / **0.84** | 58.9 / 12 / 206 / **0.31** | 39.1 / 38 / 839 / **1.6** | 73.1 / 4.1 / 43 / **0.07** | 43.0 / 46 / 463 / **2.2** |
| 7 × BCH(7, 2), top 10, interleaved | 70.4 / 0.27 / 4 | 59.6 / 4.8 / 103 / **0.51** | 19.8 / 108 / 2730 / **39** | 53.8 / 15 / 245 / **13** | 32.4 / 43 / 892 / **42** | 73.5 / 1.1 / 66 / **3.1** | 45.8 / 17 / 686 / **35** |

At 1e-5 and 1e-4 random every top-10 scheme is within 0.1 dB of the others (81.9 / 67.6 /
82.4 and 80.9 / 66.5 / 81.4 for the chosen one).  Winter Circle's 67.6 dB at 1e-5, where errors
are negligible, is the 16-bit quantisation of its quiet piano passages (the excerpts are 24-bit).

How many bits to protect (the chosen layout); the bit-error noise of the bare bits at 1e-3 is
the second column [verified: host sim]:

| top bits protected | low-bit noise at 1e-3 (dBFS, FF) | random 1e-3 | random 1e-2 | burst8 1e-3 | burst32 1e-3 |
|---:|---:|---:|---:|---:|---:|
| 6 | -64.9 | 48.1 / 0 / 0 | 37.1 / 0 / 103 | 47.2 / 1.2 / 317 | 45.2 / 23 / 410 |
| 8 | -76.9 | 59.9 / 0 / 0 | 47.6 / 0.04 / 298 | 55.0 / 1.8 / 433 | 45.4 / 34 / 511 |
| 9 | -83.0 | 65.8 / 0 / 0 | 51.3 / 0.27 / 461 | 57.4 / 2.3 / 520 | 44.5 / 39 / 557 |
| **10** | **-88.9** | **70.8 / 0 / 0** | **53.2 / 0.91 / 668** | **58.3 / 3.2 / 614** | **43.3 / 45 / 583** |
| 11 | -94.9 | 74.5 / 0 / 0 | 53.2 / 1.5 / 957 | 57.9 / 4.0 / 722 | 41.9 / 49 / 614 |

**Reading it.**

1. *One long code vs several short ones, random errors.*  Up to 3e-3 one BCH(9, 11) over the
   top 10 bits and two BCH(8, 6) are the same (no failures; the low bits' noise sets the
   score).  At 1e-2 the long code loses 10 blocks a second, each a mute envelope (an audible
   dropout), where the two codewords lose 0.9 and fill ~670 samples a second.  segSNR rates the
   long code 3 dB higher there (a few 2 ms mutes spoil fewer 20 ms segments than scattered
   fills), but the dropout count is the audible event, so the two codewords win.  More, shorter
   codes (3, 4, 7) fail too often and start passing wrong top bits.
2. *Partial play is what makes two codewords pay*: the same two codewords concealing the whole
   block on any failure lose 80 blocks a second at 1e-2.
3. *Bursts.*  The layout decides: each codeword's samples in one half of the block keeps a burst
   inside one codeword, and loses 6.7 blocks/s on 32-bit bursts at 1e-3 against 45 for the time
   order and 83 for the long code.  The time-order layout was chosen anyway, because it keeps
   the block's samples in time order: the half layout must hold the whole block (all 16 samples)
   before the first bit goes on air, ~0.2 ms more latency [estimate: (333 µs × (1 - 239/632))],
   and the rack's streamed step would need a different schedule.  On random errors and 8-bit
   bursts the two are within ~2 dB.  If the FG23 bench shows long bursts within blocks, the half
   layout is a change to `PcmPlan::new` and `sample_at` only.  A codeword of 8 consecutive
   samples conceals badly (8-sample runs are lines, not single samples).
4. *Protected bits.*  Ten: the low-bit noise at 1e-3 is -89 dBFS against -77 for eight, and the
   codewords still hold at 1e-2 (0.9 dropouts/s).  Eleven buys -95 dBFS at 1e-3 for 70 % more
   dropouts at 1e-2.  All 16 under one BCH(10, 10) is perfect to 3e-3 and collapses at 1e-2
   (315 dropouts/s).
5. *Detection parity* on the 7 bits left: wrong played top bits 0.15/s → 0 (three excerpts,
   spread layout, averaged over BER ≥ 1e-3), for 2 % more dropouts.  It is parity, not a CRC.

**Through the real transport** (`codec-lab link --mode pcm --layout stereo --ber X`: the
`osrf_audio` Transmitter and Receiver over the simulated air, random errors on delivered blocks)
the figures match the model [verified: host sim]: segSNR FF / WC / CoE 81.9 / 67.5 / 82.4 at 1e-5,
80.9 / 66.6 / 81.4 at 1e-4, 75.4 / 61.0 / 75.9 at 1e-3, 70.9 / 56.6 / 71.4 at 3e-3, 54.3 / 49.0 /
55.8 at 1e-2 (23 uncorrectable blocks and 24 re-armed in 45 s, 1.04 lost blocks/s, against the
model's 0.91).  With `--pack` (fixed-point path, decode job, output concealment) segSNR is the
same and whole-file SNR at 1e-2 is up to 5 dB lower (the mute envelopes).

## 4. Against the high-rate codec presets at the same BERs

sb804 / sb768: `codec-hq-presets`'s `codec-lab report --ber` model (random errors on one mix's
bits, the BCH failing → that block and the next concealed as silence, every other hit to the
decoder), run here on the same excerpts at the same BERs.  sb804 is one stereo mix per 1 Mb/s
(two per 2 Mb/s), sb768 the same with (8, 3) over two bands; `standard` for reference.  PCM: this
branch's model with the same silence on a lost block, and the real transport.  segSNR FF / WC /
CoE (dB), and blocks concealed per second (mean of the three) [verified: host sim; the sb rows
are the other branch's model, which its doc calls trustworthy to ~1e-3 and 3-5 dB optimistic at
3e-3]:

| BER | PCM (model) | PCM (transport) | sb804 | sb768 | standard |
|---|---|---|---|---|---|
| 1e-5 | 81.9 / 67.6 / 82.4 (0) | 81.9 / 67.5 / 82.4 (0) | 43.4 / 45.1 / 44.4 (0) | 43.4 / 45.1 / 44.4 (0) | 35.8 / 43.2 / 37.6 (0) |
| 1e-4 | 80.9 / 66.5 / 81.4 (0) | 80.9 / 66.6 / 81.4 (0) | 42.9 / 45.0 / 44.0 (0) | 43.3 / 45.1 / 44.4 (0) | 35.7 / 43.2 / 37.5 (0) |
| 1e-3 | 75.4 / 61.0 / 75.9 (0) | 75.4 / 61.0 / 75.9 (0) | 38.7 / 43.2 / 40.5 (1.3) | 42.2 / 44.6 / 43.9 (0.31) | 34.8 / 42.5 / 36.7 (0.62) |
| 3e-3 | 70.9 / 56.6 / 71.4 (0) | 70.9 / 56.6 / 71.4 (0) | 25.8 / 27.4 / 26.5 (32) | 33.2 / 34.2 / 34.3 (16) | 28.6 / 33.4 / 29.9 (16) |
| 1e-2 | 54.5 / 49.2 / 56.0 (0.91, +668 filled samples) | 54.3 / 49.0 / 55.8 (1.04) | 4.1 / 3.0 / 3.7 (622) | 3.5 / 2.4 / 3.1 (726) | 6.4 / 5.0 / 5.9 (369) |

PCM spends 1.98 Mb/s on one stereo mix; sb804 and sb768 fit one mix per 1 Mb/s, two per
2 Mb/s.  The sub-band presets cap near 45 dB against the input (their 16+8 filter tree); PCM's
cap is 16-bit quantisation and the metric's 80 dB per segment.  Fades (whole blocks lost) cost
every mode the same blocks and are not in these tables.

## 5. CPU [host measured; boards estimated]

Host (Apple, release), `osrf_audio::check_block` on a PCM block (both codewords, detection
parity, the tag), `pcm::tests::host_cost_of_a_block_check`:

| block | host ns | RT1062 M7 (estimate) |
|---|---:|---:|
| clean | 1 140-1 200 (codewords ~400, tag ~830) | ~13k cycles, ~22 µs |
| 1 + 1 errors | 1 670 | ~18k, ~30 µs |
| 3 + 3 | 2 800-2 970 | ~31k, ~52 µs |
| 6 + 6 (t in each) | 3 750-3 800 | ~41k, ~69 µs |
| one codeword lost | 3 520-3 580 | ~38k, ~64 µs |
| `standard`, two mixes, clean (scale) | 730-770 | ~8k |
| rack: `pack_block` (parity, tag, keystream) | 1 324 (standard's: 895) | ~14k; PCM has no encoder, the sub-band one is ~19.2k cycles a mix-block |

One codeword's decode alone (`codec-lab pcm-fec --timing`, n = 228): 93 ns clean, 281 one
error, 674 two, 1 453 six, ~1 400 refused.  The long BCH(9, 11) over the same top 10 bits
(n = 435) would be 181 clean and ~4 570 at 11 errors.

M7 figures scale host ns by 10.4-11.0 M7 cycles per host ns, the ratio of the fixed-point
`standard` encoder's measured M7 cost (19.2k cycles a mix-block, m7-bench c9afe5c3, as quoted in
`docs/codec/hq_presets.md`) to its host time here.  A table-heavy decoder may scale differently
[estimate].  At 1e-3 a block has 0.44 bit errors on average on its 439 codeword bits, so the
typical check is the clean figure; the worst correctable block is ~20 % of a 333 µs block on
the checking core.  **RP2350 (estimate, not recommended):** the only RP2350 check figure
in the tree (`standard` ~12k cycles a block, `core/audio` docs) is ~16 cycles per host ns, which
puts a PCM check at ~19k cycles clean and ~60k at 6 + 6 errors: 400 µs at 150 MHz, longer than a
block.  A PCM pack wants the RT1062 (or a faster decoder: the Chien search is the bulk at 6
errors).  Memory: the codewords' tables are a 10 KB static (`WideTables`, const-built), plus
the GF(2^7)-GF(2^10) log and antilog tables `WideBch` matches on (~11 KB; only GF(2^8)'s,
1.5 KB, are used).

### 5.2 BCH decode speed-up (branch `bch-fast`, 2026-10-15) [estimate: emulated, not on a board]

§5.1 (branch `pcm-cost`) found the M7 take at 116k model cycles mean, 127k max at 6 + 6 errors,
about 60 % of it the Chien search's inner loop.  `osrf_fec::WideBch::decode` now:

- keeps the remainder register shifted up to the top of a `u64` when r ≤ 64 (the pcm code's 48),
  so a byte step is a fixed shift of two words instead of a variable shift of four (the byte
  table is stored shifted up to match);
- reads the remainder's bytes once for the syndromes and steps the exponents 8j and j·r instead
  of dividing;
- runs the decoder on GF(2^8) through a table type whose reads need no bounds checks (byte
  cast, 9-bit mask: no index changes);
- finds the error positions (`locate`) by a Chien search that divides each root out of the
  locator as it finds it (no multiplies), runs on GF(2^8) with the terms in bytes and one table
  read per term and position (`STEP8`: x·α^(−i), 3 KB), and solves the last two roots in closed
  form with the shipping code's half-trace table (`crate::GF`; a locator of degree 1 or 2
  needs no search at all);
- checks the found positions against the received syndromes (Σ α^(j·x) = S_j for odd j < 2t,
  exactly "the corrected word is a codeword") instead of flipping, a second remainder pass and
  an undo, and flips only what passes.

`Bch::decode` (`standard`, `range`) takes only the last change; its clean path is untouched.

**Same results.**  The old decoders are kept verbatim in the tests as references
(`wide::tests::reference`, `tests::reference`; the only edit: the old remainder reads the byte
table shifted back down).  Compared on result and on every bit after decode:

- every remainder a received word can have (so every input the decoder can see) for:
  `standard` stereo (7, 2, 56) and mono (7, 1, 28), `range` mono (7, 2, 56) and stereo
  (8, 3, 108, `--ignored`), Bch (7, 2, 77 / 113), (8, 1, 247 / 100), (8, 2, 120), (7, 3, 60),
  (8, 3, 30); WideBch (7, 2, 56 / 113), (8, 2, 100), (9, 2, 40), (10, 2, 50), (7, 1, 20),
  (8, 1, 247), (7, 3, 60 / 20), (8, 3, 108 / 20, `--ignored`): 2^r words each, with and without
  tables;
- the pcm codewords (8, 6, 180 and 179), with and without tables, two alignments: every
  one- and two-error pattern, and (`--ignored`) every three-error pattern (1.92-1.95 M a
  codeword); 30 k (2 M `--ignored`) random words a setting, a third with 3-12 errors, a third
  13-60, a third garbage;
- other long codes (m 7-10, t 1-12), 3 000 random words each, 0 to 2t + 5 errors; Bch t = 4
  (7, 4, 70), (8, 4, 200), 200 k random words each.

And on the target: the emulated M7 and M33 builds give the same digest of every result and
output buffer as the old build over 300 words per error count (pcm codeword 0, 0-7, 9, 20
errors; `standard`'s first-mix code, 0-3, 5), and the same take outcomes in every `pcmcount`
condition.

**Cost, one pcm codeword** (n = 228, M7 model cycles mean (max), 300 words; the M33 build runs
the same instruction counts):

| errors | before | after | |
|---|---:|---:|---:|
| 0 | 1 857 | 696 | 2.7× |
| 1 | 6 989 | 3 102 | 2.3× |
| 3 | 27 310 (33 590) | 4 946 (6 733) | 5.5× |
| 6 (t) | 46 137 (53 046) | 8 084 (10 203) | 5.7× |
| 7, 9, 20 (refused) | ~50 900 (51 144) | ~9 200 (9 625) | 5.5× |

After, at 6 errors (by source line): the Chien search ~2.2k (~4.5k on a refused word, which
scans to the end), Berlekamp–Massey ~1.9k (same algorithm), the syndromes ~0.6k, the remainder
~0.6k, the position check ~0.5k, and ~1.3k of inlined field-table reads not split by stage.

**The block** (`pcmcount.py`, 200 blocks as §5.1; M7 model cycles mean (max); % of a 333 µs
block at 600 / 798 MHz; RP2350 = M33 instructions × CPI 1.2-1.8, % at 150 / 200 MHz):

| per 333 µs block | M7 before | M7 after | | % @600 / @798, after | M33 instructions before → after | RP2350 % @150 / @200, after |
|---|---:|---:|---:|---:|---:|---:|
| take, clean | 26,763 | 24,471 | 1.1× | 12.2 / 9.2 | 24,655 → 22,324 | 54-80 / 40-60 |
| take, 1 + 1 | 41,800 | 33,711 | 1.2× | 16.9 / 12.7 | 38,184 → 30,870 | 74-111 / 56-83 |
| take, 3 + 3 | 79,436 (90,716) | 37,579 (40,462) | 2.1× | 18.8 / 14.1 (20.2 / 15.2) | 73,694 → 34,384 | 83-124 / 62-93 |
| take, 6 + 6 (worst correctable) | 116,033 (127,091) | 44,292 (47,214) | 2.6× | 22.1 / 16.7 (23.6 / 17.7) | 108,306 → 40,542 | 97-146 / 73-109 |
| take, 6 + 9 (one codeword lost) | 115,013 (123,372) | 37,582 (39,342) | 3.1× | 18.8 / 14.1 (19.7 / 14.8) | 107,432 → 34,416 | 83-124 / 62-93 |
| take, 9 + 9 (both lost) | 109,890 (110,662) | 30,171 (30,796) | 3.6× | 15.1 / 11.3 (15.4 / 11.6) | 102,850 → 27,841 | 67-100 / 50-75 |
| take, BER 1e-3 | 30,831 (58,866) | 26,496 (34,374) | 1.2× | 13.2 / 10.0 (17.2 / 12.9) | 28,353 → 24,291 | 58-87 / 44-66 |
| take, BER 1e-2 | 63,521 (105,775) | 34,903 (42,751) | 1.8× | 17.5 / 13.1 (21.4 / 16.1) | 58,759 → 32,026 | 77-115 / 58-86 |
| `check_block`, 6 + 6 | 107,786 (118,709) | 36,045 (38,832) | 3.0× | 18.0 / 13.6 | 100,773 → 33,105 | |
| rack `pack_block` | 27,915 | 26,029 | 1.07× | 13.0 / 9.8 | 25,687 → 23,770 | 57-86 / 43-64 |

The worst correctable take is now ~1.8× the clean one, not ~4.7×; what is left of a
6 + 6 take is ~16k of BCH and ~28k of the rest (tag, unmask, gathering, the PcmLink decode).
The RP2350 verdict of §5.1 stands: the clean take and the rack alone are still 40-80 % of a block.

**`standard`** (Bch (7, 2, 77), the first mix of `DUAL_STEREO`, M7 model, per codeword): clean
566 → 556 (its path is unchanged; layout), one error 1 822 → 1 417, two 2 163 → 1 832; the
clean two-mix `check_block` 7 277 → 7 237 (M33 6 584 → 6 570 instructions).  Only corrected
codewords got cheaper.

Not done: a closed form for degree 3 and 4 (the search then stops at degree 4; would save
~0.6k on a 3-6 error codeword, mean only); Berlekamp–Massey's binary shortcut (skipping the
even-step discrepancies), left out because the general form's decisions on beyond-t words
would have to be proved identical; `range`'s t = 3 Chien search in `Bch` (still the old
per-term divide; `range` is not on the pcm path).

Reproduce: the counter is `pcm-cost`'s `tools/codec_m7count` (not on this branch), pointed at
this tree; the per-codeword counts come from a `bchcount` entry-point build and `bchcount.py`
beside it in the session's scratch copy (not committed).
```
cargo test --release --target aarch64-apple-darwin -p osrf-fec -- --include-ignored
```

## 6. Latency

- **Model** (`LinkMode::latency_us`, `PLATFORM_PLAN.md` §4.6 stages): `pcm` = `direct` =
  1.06 ms: no codec delay, and the block's FEC wait (333 µs) as in every correcting mode
  [computed; asserted in `osrf-link-mode`'s tests].
- **Against `direct` on the real pipeline** [estimate]: the rack is the same (group streaming;
  PCM's encoder is a copy).  The pack differs: `direct` plays a block's groups as they land and
  checks after (D49 S2b); PCM waits for the block's end and its check, so its first group plays
  up to three groups (250 µs) later, plus the check (~22 µs on the M7, clean).  So **PCM ≈
  `direct` + ~0.25 ms**.  Turning play-before-verify on for PCM (a 128-bit-group branch in
  `Receiver::speculate`; the take's redo already replaces groups the check changed or filled)
  would remove it, at the risk the other modes take today (uncorrected top bits played if the
  redo is late).  Not done: the streaming pack simulation (`sim_pack`) is built on 38-byte
  blocks and could not test it.
- The half-block layout (§3, reading 3) would add ~0.2 ms at the rack.

## 7. Design constraints

| constraint | how the mode keeps it |
|---|---|
| no per-block CRC | Integrity is BCH, parity (the detection bits are 4 and 3 interleaved parity checks) and the keyed tag. No CRC. |
| every BCH parity bit sent | Both codewords' 48 parity bits go on air; nothing punctured. |
| per-codeword checks never conditional on a whole-block check | Both codewords are always decoded, before and whatever the tag. |
| no substituted header values | Nothing is substituted; the descriptor is used as corrected. |
| keystream independent of the mode | The keystream covers the block as in every mode (period-indexed). |
| concealment from our own block check, per block, no rates or counts | A codeword's samples are filled only on that block's own uncorrectable codeword (or failed detection parity); a whole block only on its own failures or the fixed one-block re-arm. Nothing counted, averaged, or timed. The detect-only modes already conceal per group within a block on their own check; this is the same at sample level. |
| one fixed mute per loss, plain repetition, no look-ahead into later blocks | Whole-block loss uses the existing output concealment unchanged. The per-sample fill is a different case: samples erased inside a block that arrived. It fills each from its neighbours in the same block (mean, or hold at the edge), never from a later block, never chained on a timer. |
| detection bits separate from codec words; a failed check handled alike in every channel | Parity is outside the 16-bit codes (no LSB stolen); each codeword covers the same samples of both channels, filled alike. |
| decoder resets and post-loss behaviour | PCM has no decoder state. |
| pairing | Both copies checked whole; one whole copy plays by a symmetric rank (what it would play, then Chase distance, then the first copy); no bits moved between copies. |

## 8. What runs where

| part | state |
|---|---|
| `osrf_fec::WideBch` (m 7-10, t ≤ 12, ≤ 120 parity bits) | done, host-tested; the shipping `Bch` untouched |
| `osrf_codec::pcm::PcmLink`, presets `pcm16` / `pcm16m` | done; `Decoder::erase_samples` hook (default no-op) |
| `osrf_link_mode`: `PCM` (id 5, family 6), `Fec::PcmUep`, `pcm_uep` numbers, profile 0x0602, `by_name_any` | done; not in `ALL` (the 1 Mb/s menu, UI, control API) |
| `osrf_audio` PCM block: plan, transmit, check, partial play, fill, pairing, decode jobs | done behind the **`pcm` cargo feature** (and in its own tests); without it `BlockPlan::new` refuses PCM and the paths are not linked |
| `MAX_BLOCK_BYTES` | 80 with `pcm`, 64 without (boards unchanged) |
| `osrf_stream::DUAL_2M_PROVISIONAL` (79 bytes), `MAX_PAYLOAD` 80 | behind `osrf-stream/pcm` (codec-lab); 48 without |
| `osrf_phy_api::sim::shapes::STREAM_2M` (79-byte slot) | done (host simulator) |
| codec-lab `pcm-fec` (the study), `link --mode pcm --layout stereo` | done |
| runtime: `TxPump` → 2 Mb/s simulated air → `RxRadio` / `RxAudio`, in-band beacon, PCM decode | host simulation (`runtime/audio/src/sim_pcm.rs`) |
| rack/pack apps (`apps/audio_link`) | `MixCodec::Pcm` builds the codec (and keeps no snapshot state); the board images build without `pcm`, so a PCM plan is refused: a pack reports profile 0x0602 unsupported and mutes (MP6), a rack cannot schedule it (the Si4463's 38-byte block cannot carry it anyway) |
| radio-profile switch into PCM (1 Mb/s `standard` → 2 Mb/s `pcm`) | not done: the runtime's frame layout does not follow a retune yet (`docs/link/mode_profile_id.md` §4, "What the FG23 PHY will need") |
| FG23 PHY, any 2 Mb/s radio | none |

Board images (dev builds, this worktree vs 34d9d142) [verified: build]:
`teensy41_pack_si4463_div_tlv_proto` .text 253 124 vs 251 396 bytes (+1.7 KB of 256 KB ITCM),
.data +184 B, .bss unchanged; `teensy41_rack_si4463_studioadc` .text +164 B, .data and .bss
unchanged.  With the PCM paths linked into the pack (the first attempt, no feature) the debug
pack overflowed ITCM by 1 228 bytes, hence the feature.  `pico2_*` images do not link in this
worktree (duplicate `memory.x`) nor at 34d9d142 in a clean export (`.bss` over RAM by 48 KB in
the dev build): not checked.

## 9. Unverified / open

- **Everything on a radio**: no 2 Mb/s radio, so no real BER, burst statistics or fades at
  2 Mb/s.  The burst model is a guess; if blocks see long bursts, the half layout (§3) is better.
- The 2 Mb/s block size: 79 bytes (here, the hq doc's 660-bit block) or 80 (`FG23_4GFSK_2M`).
- Audibility: the choice weighs dropouts above filled samples by judgment; no listening test.
  A blind set (chosen scheme vs the long code at 1e-2 and burst8 1e-3) is the next check.
- CPU on the M7 and the RP2350: estimates from host ratios (§5).
- Latency: the +0.25 ms against `direct` is reasoning, not a measurement (§6).
- Stack and RAM of a board build *with* `pcm` (the buffers grow 64 → 80 bytes a block): not built.

## 10. Tests

- `osrf-fec`: `wide::tests` (same codes as `Bch`, parity counts, every error count up to t at
  three alignments with and without tables, beyond t refused or a codeword); since `bch-fast` the
  new decoders against the old ones kept as references, §5.2).
- `osrf-codec`: `pcm::tests::pcm_link_round_trip_and_silent_conceal`.
- `osrf-link-mode`: `pcm_fits_the_2m_block_and_uses_every_spare_bit` (budget 631 + control = 632,
  fits FG23 not Si4463, latency = `direct`, profile 0x0602, not in the 1 Mb/s menu).
- `osrf-audio` `pcm::tests`: plan layout; round trip bit-exact (500 blocks); up to t errors in
  each codeword corrected exactly (400 blocks, 0-6 + 0-6); a lost codeword costs only its samples
  (filled, no re-arm); both lost = `Uncorrectable` then `Rearmed`; low bits pass through; a
  stranger's key never plays; a decode job replays the same filled audio; diversity plays the
  copy that plays more; host cost.
- `osrf-audio` `tests/air_golden.rs`: all sixteen 2026 profiles' air bytes and decoded output
  (with bit errors) byte-identical to 34d9d142.
- `osrf-audio-runtime` `sim_pcm`: keyed by the in-band beacon on the 2 Mb/s simulated air, then
  every block bit-exact (2 850 blocks); at 3e-3 SNR 79.7 dB on the test tones, no lost block in 3 s.
- Ran: `cargo test --release --target aarch64-apple-darwin -p osrf-fec -p osrf-link-mode
  -p osrf-audio -p osrf-audio-runtime -p osrf-codec -p osrf-stream`: all pass.

## 11. Reproduce

```
D=~/Documents/codec_listen/hq_blind
cargo codec-lab pcm-fec --list
cargo codec-lab pcm-fec $D/frontier_REF.wav                      # every scheme, one excerpt (~2 min)
cargo codec-lab pcm-fec $D/{frontier,wintercircle,creation}_REF.wav \
  --schemes 1x9t11_k10,2x8t6grp_k10,2x8t6half_k10              # finalists, random + bursts
cargo codec-lab pcm-fec --timing $D/frontier_REF.wav             # decode cost, M7 calibration
cargo codec-lab link $D/frontier_REF.wav --mode pcm --layout stereo --ber 1e-3 [--pack]
# sb804 / sb768 rows: on codec-hq-presets,
LAB_ONLY=sb804rs_m168_fx cargo codec-lab report $D/frontier_REF.wav --ber 1e-3
LAB_ONLY=sb768rs_m168_fx cargo codec-lab report $D/frontier_REF.wav --ber 1e-3 --prot-bands 2 --bch-m 8 --bch-t 3
```
