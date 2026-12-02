---
title: "Receiver audio clock trimmed to hold a fixed, locally measured time from a block's arrival on air to its take by the output, with silent output during start and resync steps"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Digital wireless audio receivers that play a continuous stream of fixed-length audio blocks from
a transmitter whose sample clock is independent of the receiver's, and that must play at a low,
fixed latency without a sample-rate converter and without any return channel. The embodiment is
the receiver bodypack ("pack") of a wireless in-ear-monitor system whose transmitter ("rack")
sends 3000 audio blocks a second.

## Background and problem

The rack's audio clock and the pack's DAC clock come from different crystals. Unless the pack's
DAC runs at exactly the stream's rate, its buffer drifts until it overflows or runs dry. The
pack must therefore follow the rack's rate. Three properties are wanted:

1. **Low latency.** The whole rack-to-pack chain is about 2 ms. Every microsecond the pack holds
   a block before playing it is latency.
2. **Determinism.** The time from a block's arrival to its first sample playing should be the
   same at every power-on, after every loss and recovery of the stream, and after every restart
   of the transmitter. A loop that only keeps "some" margin lets the latency settle anywhere in
   a band and move at every disturbance.
3. **No audible artefacts.** Clock corrections must not click, and the steps that put the
   timeline in place must not be heard.

Earlier loops on the same pack showed the problems. A loop holding the playout lead (whole blocks
of backlog) did not see anything finer than a block. A loop holding the worst "slack" (the time
from a block's decode being ready to the output taking it) over a 10 s window let the latency
wander in a 100 µs band, moved it at each rare processing dip, and after a transmitter restart
could leave the pack with too little slack for minutes. A setpoint learned at each boot differed
by 70 µs between boots (290 µs one boot, 336 µs the next).

## Summary

- The pack measures, with its own cycle counter, the time from a block's last bit coming off its
  own radio ("air") to the moment the output stage takes that block for the DAC ("take"). It
  averages this air-to-take time over each 0.5 s look.
- A slow loop trims the pack's own DAC master clock so that the mean air-to-take time stays at a
  fixed setpoint configured at build time (315 µs on the bench pack; plus 100 µs on a
  two-radio pack), with a ±10 µs dead band, a feed-forward of the clock difference fitted from
  the drift, and a guard that slows the clock when the slack before a take gets close to zero.
- The actuator is a fractional divider on the DAC master clock (by default), or the codec's PLL,
  or the RT1062 audio PLL's numerator: a frequency trim, not a resampler.
- At start-up and after every resync the output is held silent. The pack measures the air-to-take
  time, inserts whole silent blocks if it is short and drops DAC frames if it is long, up to four
  rounds, then releases the output with a fade-in. Steps are taken only while nothing is heard.
- No transmitter timestamp, no clock phase sent over the air and no feedback to the transmitter
  are used. The only reference is when the pack's own radio delivered each block.

## General form of the method

1. For each received audio block, record on the receiver's own time base the moment the block
   arrived from the receiver's radio ("air"), derived from the radio interface's own timing.
2. Record on the same time base the moment the receiver's output stage takes that block for
   playback ("take").
3. Over each observation interval, form a statistic (for example the mean) of the air-to-take
   times.
4. Compare it with a fixed setpoint and adjust the frequency of the receiver's audio output clock
   (a frequency trim of the converter's clock, not a sample-rate conversion) in the direction that
   brings the air-to-take time back to the setpoint, ignoring errors inside a small dead band.
5. Add to that adjustment an estimate of the transmitter-receiver clock difference, fitted from
   how the air-to-take time drifts against the adjustments written.
6. Limit the adjustment so that the output slows down whenever the remaining margin before a take
   approaches zero.
7. At start-up and after every resynchronisation of the playout, hold the output silent, measure
   the air-to-take time, and step the timeline (insert whole silent blocks if it is short, drop
   output frames if it is long) until it lies within a tolerance of the setpoint; then release the
   output with a fade-in.
8. Use no timestamp or clock information from the transmitter and send nothing back to it.

**Each of the following is also disclosed on its own and in any combination:**

- Controlling a receiver's output clock to hold a locally measured arrival-to-output-take time at
  a fixed setpoint, rather than a buffer fill level or a worst-case margin.
- Configuring that setpoint per device or per build instead of learning it at each start, so the
  latency is the same at every power-on, signal loss and transmitter restart.
- Fitting the clock difference from the air-to-take time (which moves smoothly) rather than from a
  margin measured at read events (which moves in steps), and shifting the fit's stored samples by
  any timeline step instead of discarding them.
- A slack guard that only ever slows the output clock when the margin before a take nears zero,
  with a missed take counted once, for its own interval only.
- Taking all timeline steps (block inserts, frame drops) only while the output is held silent, at
  start-up and after each resync, and releasing with a fade.
- Using a fractional divider on the converter's master clock, or an audio PLL numerator written
  without relock, as the trim actuator, so no bus traffic is needed during playback.
- Quantising a demand for a coarse actuator with error feedback that accounts for the actuator's
  limited write rate.
- Adding a fixed offset to the setpoint on a multi-radio receiver so the later radio's copy of each
  block arrives before the take.

## Detailed description (one embodiment)

### Stream and timing references

The stream is a continuous 4-GFSK bit stream of 330-bit blocks, 16 samples per channel at exactly
48 kHz per audio block (333.3 µs). On the current carrier the symbol rate is 495.000 ksym/s, giving
exactly 3000 periods a second, all carrying audio; on an earlier carrier with non-audio header
periods it was 497.171 ksym/s (994.342 kb/s), 3013.16 periods a second of which 3000 carry audio. The rack owns the audio clock and
steers it to its radio's rate. The pack's
audio output (an I2S DAC or codec) runs from the pack's own clock.

The pack's receive path stamps each block once:

- **Air time.** The radio driver reports, when it hands up a block, how many cycles ago the
  block's last bit came off the radio, computed from the radio's own word timing. The receive task records `air_cyc[period] = now − age` on the pack's
  cycle counter (DWT at 200 MHz on the RP2350). The value is the pack's local observation; the
  block carries no timestamp.
- **Take time.** The output side takes a decoded block for the DAC when only the tail of the
  playing block is left in the DAC ring. The ring has two block slots; each block is a head and
  an 8-frame tail (167 µs), and a block is written once only the playing block's tail remains.
  At the take, the pack records `air_to_take = now − air_cyc[period]` and adds it to a sum and a
  count.
- **Slack.** Also at the take, the pack records the time from the decoded block being pushed to
  the output side to its take. The least slack in each look, and whether any block missed its
  take, feed the guard below.

The trim task runs every `DT` = 0.5 s ("a look"). It swaps the air-to-take sum and count to get
this look's mean, and swaps the least slack.

The first sample of a block plays about one tail after its take, so air to first sample is about
the air-to-take setpoint plus 150-180 µs (the bench measured 466-495 µs at a 315 µs setpoint).

### Steady-state loop

Constants:

| Constant | Value | Meaning |
|---|---|---|
| `DT` | 0.5 s | look interval |
| `AIR_BAND_US` | 10 µs | dead band either side of the setpoint |
| `KP_AIR` | 60 ppm per block of error | proportional gain past the dead band |
| error clamp | ±3 blocks | largest error acted on |
| `FLOOR_US` | 25 µs | slack under which the guard acts |
| `KP_SLACK_LOW` | 60 ppm per block | guard gain |
| `FIT_LOOKS` / `FIT_MIN` | 40 / 8 looks | window (20 s) and minimum (4 s) of the clock-difference fit |
| fit clamp, smoothing | ±150 ppm, 0.2 per look | |

Each look:

```
m      := mean air_to_take this look (µs)
e      := m - setpoint
d      := 0                 if |e| <= 10
          e - 10            if e > 10
          e + 10            if e < -10
want   := 60 * clamp(d / 333.3, -3, 3) - offset          # ppm; positive = faster DAC
s      := least slack this look
if s < 25:                                               # guard: close to late
    want := min(want, 60 * (max(s, -333) - 25) / 333.3 - offset)
write want to the actuator
```

A positive error (the take is later than the setpoint, so the pack holds blocks too long) speeds
the DAC up; a negative error slows it. One ppm of clock difference moves the air-to-take time by
one microsecond a second.

**Clock-difference fit (`offset`).** The pack keeps the last 40 looks' pairs (mean air-to-take,
ppm written). A least-squares line through the air-to-take means against time gives a slope in
µs/s; the clock difference is `-slope - mean(written)`, clamped to ±150 ppm and smoothed as
`offset += 0.2 * (f - offset)`. It needs at least 8 looks. The air-to-take mean is used for the
fit rather than the slack because the slack is measured from the reads that hand blocks up, which
sit at a fixed phase to the air, so the slack moves in steps as the DAC's phase slides; the air
time comes from the radio's word timing and moves smoothly (about 0.7 µs per 100 ms at the
bench's clocks). Fitting the slack had the trim write −31 ppm three times and raise latency by
about 80 µs for over a minute.

A step in the timeline (a resync, an insert or a drop) does not change the clocks' difference:
the fit's stored samples are shifted by the step instead of being discarded.

**Missed takes.** A block that arrived but was not decoded in time enters the guard as a slack of
one block short for its own look only. In the slack fallback below it counts as zero slack, not a
block short: held at a block short in a 10 s worst-of window, one miss once drove −62 ppm and
about 570 µs of extra latency for two minutes.

### Actuators

The loop's output is a demand in ppm. Three actuators are used:

| Pack | Actuator | Resolution | Writes |
|---|---|---|---|
| RP2350 (default) | the clock-output fractional divider that makes the codec MCLK: PLL_SYS 200 MHz / 16 = 12.5 MHz, divider in 16.16 format | one count = 1/(16·65 536) ≈ 0.95 ppm | every look, one on-chip register |
| RP2350 (build option) | the codec's (SGTL5000) PLL over I2C | 31 ppm grid | at most once a second, about one write every 3.5 s, read back |
| RT1062 | the audio PLL (PLL4): 24 MHz × (28 + NUM/10^6) = 688.128 MHz, SAI root ÷56 = 12.288 MHz = 256 × 48 kHz; NUM written live without relock | 24 Hz per count ≈ 0.035 ppm | every look, one register |

The divider update is `div = MCLK_DIV · (1 − ppm·10^-6)` in 1/65 536 counts, in integer
arithmetic.

For the coarse codec-PLL grid the demand is quantised with error feedback: the trim keeps the
accumulated difference between demanded and written ppm over time (clamped to ±2 grid steps) and
writes the grid value above or below the demand so as to pay that difference back. A plain
sigma-delta that assumed a new value every look ran about 2 ppm past the demand, because the PLL
takes at most one write a second. Every PLL write is read back to detect a corrupted bus write,
and a stalled codec clock is detected by a 20 ms timeout on the output, followed by a codec
re-initialisation and a reset of the loop's integral.

The master-clock divider is the default because it needs no bus traffic during playback. With the
codec trim, a bit-banged I2C write took up to 1.4 ms on a slow bus, longer than the 0.67 ms
playout lead, and the output concealed blocks at every write. With the divider, the bench
measured air to first sample 466-470 µs (1st-99th percentile, quiet bench) against 467-495 µs
with the PLL trim, and the same tones' THD+N, noise floor and spurs either way.

### Start-up: silent stepping to the setpoint

The output is held (`OUTPUT_HOLD`) from boot: blocks are taken and the timeline runs, but the
DAC is fed silence. The first two looks (1 s) are not sampled. Then, with a configured setpoint:

```
air_step(setpoint):
    rounds := 0; inserted := 0
    wait 3 looks (1.5 s)
    loop:
        average air_to_take over 4 looks (2 s)  -> m
        d := m - setpoint; rounds += 1
        if rounds >= 4: done
        if d < -30 and inserted < 2:
            n := min(ceil(-d / 333.3), 2 - inserted)
            insert n silent blocks before the next period      # every later take one block later
            inserted += n; shift fit samples by +n*333 µs; wait 3 looks
        else if d > 30:
            frames := d * 48 / 1000                              # 48 kHz frames
            drop `frames` DAC frames from the next blocks' heads (at most 6 per block)
            shift fit samples by -frames*1000/48 µs; wait 3 looks
        else: done
    release: steps over, loop runs on the steady-state rule
```

An insert moves the timeline later by whole blocks; a drop moves it earlier by whole frames
(20.8 µs each). A short timeline is first moved later by a block and then trimmed back by drops,
so it lands at the setpoint whatever the phase at which the rack's stream started. A step is a
jump in the audio however it is made (a splice cross-faded over a block was still audible on a
tone), so steps are taken only while the output is held.

The output is released when the trim has settled and is not stepping, or after 10 looks (5 s)
of stream if it is not stepping, or after 40 looks (20 s) regardless. It then fades in over 240
frames (5 ms).

### Resyncs

The playout decides which period to play next and keeps a lead of a few blocks (4 on the pack)
behind the newest arrival. It resyncs when:

- arrivals keep landing behind the playout for more than the depth (the stream restarted, or the
  playout anchored on a bad period): it falls back onto the latest arrival;
- the playout has run dry for more than three times the depth with arrivals near: it re-anchors
  on the newest;
- three consecutive arrivals in sequence lie more than 1 500 periods from the newest (a new
  numbering, e.g. a rack restart): it restarts on them.

It skips forward if the newest arrival runs too far ahead; for the first 10 s of a start it skips
on one block over the depth, so the start's lead error is removed by one skip during the
silent start rather than walked off by the trim.

Each resync increments a counter. When the trim task sees it change, it holds the output again
and the trim:

- clears its slack window and integral and sets a 4-look (2 s) settle;
- keeps the fitted clock difference (a step does not change a rate);
- runs the same insert/drop/check rounds as at start-up, back to the same setpoint;
- releases the output with the same fade-in.

The result is that a restart of the rack, a loss and return of the signal, or a power-on all end
with the same air-to-take time.

### Choice of setpoint

The setpoint is a build-time setting, not learned. On the RP2350 bench
pack, 290 µs gave 18 late starts in 30 min, 361 µs gave none at 70 µs more latency; 315 µs was
chosen between them. A two-radio pack adds a fixed 100 µs (415 µs on the RT1062 pack by default)
so that the later radio's copy of a block arrives before the take whichever radio is later; that
pack's own figure is still to be measured.

With no configured setpoint the trim can learn one: after 20 looks heard and healthy (worst slack
not under the target minus 50 µs over a full 10 s window) it averages 20 looks of air-to-take and
sets the setpoint 25 µs above the mean. This was found less deterministic than a configured value.

### Fallbacks before the air time exists

Before any air-to-take sample exists, the trim holds the worst slack over a 10 s window inside a
band from 25 µs to the slack target plus 50 µs (target 150 µs), at gain 20 ppm per block above
the band and 60 ppm per block below it, plus the fitted clock difference. Before two looks of
slack exist it holds only the fitted difference (or the integral of the lead loop). With no
slack at all, a lead loop holds the playout lead with a gain of 80 ppm per block and an integral
of 2 ppm per block-second; the integral accumulates only within one block of the target, and
beyond three blocks the loop resets it and writes nothing.

### Measured results (RP2350 pack, bench)

- Boot and four rack restarts with the configured 315 µs setpoint: every one landed at
  483-495 µs from air to first sample, worst slack median 144-222 µs, 0 lost blocks and 0 output
  stalls (2026-10-03).
- 30-minute soak (2026-10-06): 0 concealed blocks, 0 late groups, 0 lost, 0 stalls; air to first
  sample 481 µs (467-495); worst slack minimum 133 µs, median 247 µs.
- With the master-clock divider: 466-470 µs air to first sample (1st-99th percentile, quiet
  bench).
- End to end, rack input to pack output without converters, with the rack as I2S clock master:
  1.89 ± 0.11 ms over 10 paired runs (2026-10-05).

The RT1062 pack runs the same loop on PLL4; its timing has not been measured on hardware.

## Variants and alternative embodiments

- **Reference point.** In other embodiments "air" is the block's first bit, its sync word, the
  radio's sync-detect or packet-received interrupt, or the DMA completion of the block's last
  word; "take" is the DAC DMA reading the block's first sample, the first sample leaving the I2S
  port, or the decoder finishing the block. Any pair of local events, both timed on the
  receiver's own clock, that bracket the receiver's buffering can be held at a setpoint.
- **Averaging and look.** In other embodiments the look is 50 ms to 5 s, the statistic is the
  mean, the median, a trimmed mean or a percentile of the air-to-take times, and the dead band is
  0-50 µs.
- **Loop form.** In other embodiments the loop is P, PI or PID, with or without a feed-forward of
  the fitted clock difference, with the fit taken over 2-120 s by least squares, by a Kalman
  filter or by a phase-locked loop; gains 5-500 ppm per block; trim range ±50 to ±2 000 ppm.
- **Setpoint.** In other embodiments the setpoint is 50-2 000 µs, chosen per link mode, per codec
  or per number of receivers, set by the user as a latency/robustness choice, stored per device
  after a factory measurement, or learned once and then fixed. A multi-receiver pack adds
  20-500 µs.
- **Actuators.** In other embodiments the actuator is a fractional-N audio PLL (any
  microcontroller audio PLL numerator or denominator), a programmable clock generator (e.g. an
  Si5351-class part) over I2C or SPI, a VCXO or VCTCXO tuned by a DAC or PWM, a numerically
  controlled oscillator, a fractional clock divider on any MCU, or a codec's internal PLL; a
  coarse actuator is dithered with error feedback.
- **Guard and fit.** In other embodiments the guard acts below a slack of 0-200 µs with a gain of
  5-500 ppm per block, the error clamp is 1-10 blocks, the fit needs 2-60 looks and is smoothed by
  a factor of 0.01-1 per look and clamped to ±20 to ±2 000 ppm; a missed take counts as zero slack,
  a block short, or any fraction between, for 1-20 looks.
- **Steps.** In other embodiments start-up and resync steps insert 1-8 silent blocks or any
  number of silent frames, drop frames from block heads, tails or the middle, or move the DAC
  DMA pointer; the number of rounds is 1-10, the tolerance 5-100 µs; the hold is released by a
  fade of 1-50 ms, when the trim settles, or after a time-out of 1-60 s; the output is held silent
  or muted at a reduced level during the steps.
- **Streams.** In other embodiments blocks are 0.1-10 ms, the sample rate 16-192 kHz, the PHY a
  bit-stream or packet radio (GFSK, 4-GFSK, MSK, OQPSK), Wi-Fi, Bluetooth LE Audio,
  UWB or optical, with one or several mixes per carrier.
- **Devices.** The method also applies to wireless headphones, speakers, hearing assistance
  receivers, a rack that receives a wireless microphone stream and trims its own output clock to
  it, and digital audio over cable without a shared word clock.
- **Processors.** RP2350, i.MX RT1062, i.MX RT1176, any Cortex-M, RISC-V or DSP, with the cycle
  counter or a hardware timer capture as the time base.

Alternatives not used in this design: timestamps or clock phase carried in the stream; any
adjustment of the transmitter's clock from the receiver; any return channel; a sample-rate
converter or resampler between the decoder and the DAC (a rate matcher exists in the firmware for
other paths and is not used on the pack); muting decisions based on error-rate thresholds.

## Keywords

clock recovery; DAC clock trim; audio clock synchronisation; sample clock drift; adaptive clock;
fractional divider; audio PLL; MCLK; I2S; jitter buffer; playout; fixed latency; deterministic
latency; air-to-take; wireless audio receiver; in-ear monitor; bodypack; resynchronisation;
silent start; frame drop; block insert; RP2350; i.MX RT1062; SGTL5000
