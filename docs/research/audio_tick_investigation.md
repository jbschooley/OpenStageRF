# Teensy → Pico 2 occasional audio tick: read-only investigation

Date: 2026-09-27. Handoff for Claude; investigation only, not an implemented fix.

## Scope and leading finding

Jacob reports mostly working Teensy transmitter → Pico 2 receiver audio with occasional ticks/pops. He requested no firmware changes while Claude was working. This investigation changed no source, ran no builds/tests, attached no probes, and did not interrupt the running bench. Evidence came from source/dependency inspection and read-only analysis of the existing receiver capture.

**Leading hypothesis: periodic receiver diagnostics cause short I2S playback starvation.** The capture shows recurring output scheduling gaps associated with the large 20-second statistics burst, without corresponding new audio losses or playout skips. This is stronger evidence than the alternative RF/PLC/clock-drift explanations for these particular events. It does not establish that every audible tick has this cause: no audio recording or user-marked tick timestamps were available.

Sources and firmware are changing concurrently. Line numbers below describe the inspected snapshot; verify symbols and the actual flashed ELF before acting.

## Runtime evidence

The running command observed was `probe-rs run ... /tmp/pack_steps_mixA.elf`; the capture was `/tmp/pack_steps_mixA.log`. No second probe connection was opened.

A parsed snapshot contained 876 lines and 20 stream-statistics bursts, approximately 400 seconds of operation. Excluding the startup playback report:

- 102 playback reporting windows were present.
- 12 windows reported one `starved arrivals` event each.
- Their longest block-arrival intervals were 707–792 µs.
- Every nonzero report immediately followed the final line of a large stream-statistics burst (`stream port: packet handler arms ...`). No intervening playback report showed a nonzero count.
- This is reporting-window/log-order correlation, not a timestamped measurement of the exact instruction causing each delay.

Non-startup events in that snapshot:

| Log line | Completed statistics bursts | Longest arrival interval (µs) |
|---:|---:|---:|
| 95 | 2 | 760 |
| 181 | 4 | 732 |
| 224 | 5 | 741 |
| 310 | 7 | 760 |
| 353 | 8 | 739 |
| 482 | 11 | 768 |
| 568 | 13 | 707 |
| 654 | 15 | 756 |
| 697 | 16 | 792 |
| 740 | 17 | 762 |
| 826 | 19 | 759 |
| 869 | 20 | 759 |

From the first pack snapshot at line 55 to the last at line 872, block count increased from 58,229 to 1,194,756. These cumulative counters stayed identical across every pack snapshot:

| Counter | Unchanged value |
|---|---:|
| concealed | 312 |
| gated | 665 |
| bad tag | 45 |
| playout skips | 29 |
| playout resyncs | 1 |
| stale | 1207 |
| channel dropped | 403 |
| concealed groups | 3908 |

The first playback report had 640 starvation events and a 9829 µs maximum; it was excluded as startup. Do not treat the pre-existing loss/skip totals as ongoing events.

The nominal header schedule deliberately replaces two ordinary stream periods per 750-period cycle. Increasing header-related sync/CRC counters alone are not proof of new lost audio; compare `bad sync at header periods` with `elsewhere` and actual decode/concealment deltas.

## Why the observed gaps matter

Relevant implementation:

- `boards/pico2/src/audio.rs`, `I2sOut::write_block` (around lines 198–213): converts one 16-stereo-frame block and awaits one DMA transfer into the PIO FIFO. There is no independently chained next-buffer transfer.
- Same file, output PIO setup (around lines 126–154): external codec clocks, autopull, joined eight-word TX FIFO. Empty output data can stall the PIO while the codec clocks continue; there is no explicit underrun recovery/zero-fill path here.
- `runtime/audio/src/lib.rs`, `PLAYBACK_DEPTH` (around line 146): four blocks of software queuing. These blocks cannot reach the output until the playback task services them.
- `profiles/pico2_audio_app/src/main.rs`, `playback_task` (around lines 64–104): receive one block, timestamp it, await its write, then receive the next.

Startup logged a nominal sample-rate adjustment of -3034 ppm. That gives approximately 47,854.368 frames/s, 334.35 µs per block, and 83.59 µs for the eight-word FIFO. Even allowing the full previous block plus a full pre-existing FIFO and another shifter word gives only about 430 µs of coverage between playback receives.

**[INFERENCE] At the configured clocks, 707–792 µs between playback receives exceeds the available hardware audio buffering.** The four queued software blocks do not extend this bound unless the task runs and submits them. The resulting output discontinuity is a credible audible tick mechanism. Exact I2S waveform and audible amplitude were not measured.

## How diagnostics can cause it despite nonblocking RTT

- `profiles/pico2_audio_app/src/main.rs`, `stream_port_stats` (around lines 346–487), runs on the thread executor and emits a large synchronous burst every 20 seconds, including five minutes of array history.
- The stream receiver's audio production also runs on that thread executor (`main`, around lines 1103–1110; `apps/audio_link/src/lib.rs`, `run_pack_with`). The statistics task does not yield between its log calls.
- The four-block software playback queue provides only about 1.34 ms of queued audio.
- `profiles/pico2_audio_app/Cargo.toml` already enables `defmt-rtt`'s `disable-blocking-mode`. **Do not propose this existing setting as the missing fix.** It prevents waiting for RTT buffer space; it does not eliminate synchronous encoding/copying or interrupt masking.
- `Cargo.lock` pins `defmt-rtt` 1.1.0. Its `src/lib.rs` acquires a critical section at lines 143–165, encodes/writes under it, and releases at lines 201–218.
- `embassy-rp` 0.9.0's critical-section implementation disables local interrupts and uses the cross-core spinlock. P0/P1 tasks cannot preempt an individual logging critical section on that core.

**[INFERENCE] The burst can starve the thread-level audio producer and/or delay playback DMA servicing.** Existing evidence does not separate these contributors or measure individual log-call latency. Blocking indefinitely for the host to drain RTT is not the supported explanation with the current dependency feature enabled.

## Diagnostic traps to address during investigation

1. **Quiet mode is not fully quiet.** `OSRF_PACK_QUIET=1` gates `stream_port_stats` and the shared periodic pack statistics. `playback_task` still logs unconditionally every four seconds, and mix-label logging remains in `apps/audio_link/src/lib.rs`. The existing `/tmp/pack_quiet_mixA.log` visibly contains both. It does not constitute a complete no-periodic-logging comparison.
2. **Playback's gap counter can miss its own logging delay.** The check is `gap > 700 && n > 0`. Each four-second playback report resets `n` to zero, suppressing the very next interval check. The 700 µs threshold also misses shorter genuine output underruns.
3. **The reported radio PIO-stall counter is not the DAC's TX-stall counter.** The pinned PIO HAL exposes a read-and-clear TX `stalled()` accessor; `I2sOut` does not currently sample it. Define startup/reset semantics before using it as a runtime underrun counter.
4. **The running ELF apparently predates the new PCM-step diagnostics, despite its filename.** The captured log has no `sample steps in the played audio` records, and its PLC log reports source line 1480 whereas inspected source places PLC logging after the newly inserted step diagnostics at line 1487. Check binary provenance rather than assuming `pack_steps_mixA.elf` includes them.
5. **PCM-step diagnostics cannot see downstream I2S timing glitches.** They inspect samples before queuing/output. Also, the inspected pipelined path passes the current receiver period/loss flag while examining the previous decoded job's output; metadata can be one audio job ahead. A clean step counter or `lost=0` attribution is not sufficient to clear the output path.

## Suggested investigation sequence — not executed here

1. Establish the actual flashed ELF/config and preserve the current capture. Confirm which diagnostic switches and mode that binary contains.
2. Correlate audible tick timestamps with playback intervals and the 20-second diagnostic windows. Where possible, capture analog output or I2S alongside counters.
3. Perform a controlled comparison with **all periodic logging removed from the audio-critical execution path**, including the playback task's own report and repeated label messages. Keep audio/radio configuration otherwise identical. Merely setting the current quiet flag is incomplete.
4. Accumulate actual audio PIO TX-stall/deadline evidence without logging in the critical path. Record it in bounded memory for later retrieval, accounting for startup and read-clear behavior. Distinguish queue depletion from delayed DMA rearming.
5. If this confirms logging-induced starvation, choose a solution that preserves output continuity and diagnostics rather than only suppressing the symptom: evaluate bounded/deferred logging and the current single-transfer DMA scheduling. No architectural change is prescribed without timing measurements.

Success would be disappearance of steady-state audio TX stalls/output gaps and audible ticks under the same conditions, with diagnostic activity restored safely. Flat radio-loss counters or host tests alone would not prove this.

## Secondary hypotheses if ticks remain without output stalls

These are source-level risks, not established causes of the observed steady-state events:

- **Unprotected payload bits in standard mode:** only protected codec bits receive the corresponding BCH/tag coverage. High-band corruption can evade whole-block loss/tag counters. The inspected current Teensy tone config selected `range`, but the receiver capture's startup banner said `standard`; neither source config nor the initial pack banner alone establishes the transmitter's currently negotiated mode. Verify actual mode before concluding all clean counters exclude RF corruption.
- **Teensy FlexIO hardware starvation:** `FLEXIO1` needs a 32-bit refill roughly every 32.1 µs at 996 kb/s. TX logging masks interrupts; the ISR clears `SHIFTERR` without counting it. Software ring `underruns=0` does not exclude missed hardware refills. This requires direct timing/error evidence, not speculation from log presence.
- **Clock correction / playout jumps:** the Pico's two-second PLL trim loop is already implemented. Ordinary accumulated clock drift should move lead and eventually skip/resync counters; those did not move in the analyzed steady interval. Audible PLL-register-update transients remain an unmeasured hardware hypothesis.
- **PLC transitions:** unsmoothed playout skips and some concealment return boundaries can create discontinuities, but new PLC/skip events did not accompany the recurring starvation windows here.

Prioritize the measured output gaps before changing RF settings, PLC, or clock control.
