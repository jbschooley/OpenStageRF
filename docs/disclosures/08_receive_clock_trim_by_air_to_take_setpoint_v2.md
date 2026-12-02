---
title: "Receiver audio clock trimmed to hold a fixed, locally measured time from a block's arrival on air to its take by the output, with fast silent start and resync steps, return to the same stream after a gap without a restart, jitter-buffer slots released by blocks far ahead of the takes, and early takes timed negative (second version)"
author: "Anonymous"
date: "2026-10-15"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

**Revision note.** This is the second version of a disclosure whose first version was published
on 2026-10-11 under the title "Receiver audio clock trimmed to hold a fixed, locally measured time
from a block's arrival on air to its take by the output, with silent output during start and
resync steps". Both versions are disclosed; the first remains prior art for what it describes.
Changes in this version:

1. **Fast start and resync steps.** Each round of the silent start or resync steps now measures
   over one look (0.5 s) once a fit has given the clock difference, and over four looks before;
   the measured air-to-take mean is corrected for the trim's own writes and extrapolated with the
   fitted clock difference to the moment the step is decided; an insert of whole silent blocks and
   the drop of the excess frames happen in the same step; a round waits one look after a step and
   none at the start. A clock difference adopted from a short fit while the output is held is used
   at once. The start-up settle is one look (was two).
2. **Return to the same stream after a gap ("rejoin").** After a gap in which nothing arrived, an
   arrival whose block number is far from the last one before the gap, but within one block of
   where the output's own clock has carried the playout through the gap, is taken as the same
   stream: no restart, no resync, no output hold, no steps. The trim leaves the slack of the next
   two looks out, its low-slack guard included. The newest block number heard again after a gap
   does not end the gap.
3. **Playout guards after a gap.** The first 32 output periods after a gap do not count towards
   falling back onto arrivals behind the playout, and a far run's last block number heard again
   (the other radio's copy) neither extends nor breaks the run that detects a restarted stream.
4. **Jitter-buffer slots released by far-ahead blocks.** A block whose number is further ahead of
   the last taken block than twice the jitter buffer's size gives its slot up to a block near the
   takes, and never displaces one.
5. **Early takes timed negative.** When the output takes a block's period before that block has
   come off the air, the take time is kept and, when the block arrives, the (negative)
   air-to-take time enters the trim's mean.
6. **Clock-difference fit.** The fit restarts on a timeline step, uses each sample's own look
   time with the trim's writes integrated, keeps missed-take looks whose mean is clear of the air,
   replaces a held difference at once when a short fit disagrees by over 20 ppm, is bounded to
   ±60 ppm (was ±150) and gets the actuator's written value at full resolution.
7. **Setpoints.** On the second receiver type (two radios, an audio PLL actuator) the setpoint is
   150 µs plus the 100 µs two-radio margin, chosen by a measured scan.
8. **A stopped cycle counter.** At each look the trim checks that the cycle counter it times on is
   still running, starts it again if not, and skips that look (see "Recovery when the cycle
   counter stops").

Everything else is unchanged from the first version and is repeated here so that this version
stands on its own.

## Field

Digital wireless audio receivers that play a continuous stream of fixed-length audio blocks from
a transmitter whose sample clock is independent of the receiver's, and that must play at a low,
fixed latency without a sample-rate converter and without any return channel. The embodiment is
the receiver bodypack ("pack") of a wireless in-ear-monitor system whose transmitter ("rack")
sends 3000 audio blocks a second, each block numbered with a period number.

## Background and problem

The rack's audio clock and the pack's DAC clock come from different crystals. Unless the pack's
DAC runs at exactly the stream's rate, its buffer drifts until it overflows or runs dry. The pack
must follow the rack's rate, and the first version of this method does so by trimming the DAC
clock to hold a fixed time from a block's arrival on air to its take by the output. Four further
problems appeared in use:

1. **Time to sound.** The silent steps that put the timeline on its setpoint took rounds of 3.5 s
   each (wait three looks, average four), measured where the takes had been about a second
   earlier, and needed up to three rounds (insert a block, drop the excess, check). A pack was
   heard up to about 11 s after keying in four of six boots on the bench, and about 5.5 s after it
   came back from being out of range, because the return was treated as a restarted transmitter.
2. **Stuck states near the edge of range.** On a weak link a radio's deframer can hand blocks up
   under a wrong, far-future period number. Such a block sat in the jitter-buffer slot of its
   period number for good, and every real period mapping to that slot was then turned away as
   stale: a third of all periods, or all of them, were lost until a reboot. Separately, when the
   output side ran a block ahead of the arrivals, every take came before its block's air time,
   so no take had an air-to-take time at all, the trim had nothing to hold, and the pack played
   concealment for tens of seconds.
3. **A fit fooled by steps.** The clock-difference fit read timeline steps, and gaps between
   looks, as drift (details below).
4. **A stopped time base.** A debug probe's disconnect could stop the cycle counter the times are
   taken on, trapping the trim at a limit until a reset.

## Summary

- As in the first version, the pack measures, on its own cycle counter, the time from a block's
  last bit coming off its own radio ("air") to the output taking that block for the DAC ("take"),
  and trims its own DAC clock (a frequency trim, not a resampler) to hold the mean of this time at
  a fixed, configured setpoint, with a feed-forward of the fitted clock difference and a
  low-slack guard. Start-up and every resync hold the output silent and step the timeline (insert
  whole silent blocks, drop frames) onto the setpoint, then fade in.
- **New:** each step round measures over one look once the clock difference is known, and
  extrapolates its measurement to the decision time with that difference; an insert and its
  excess drop are one step. The simulated pack is heard 3-4 s after a cold boot (was 4.5-11.5 s).
- **New:** the playout recognises the same stream returning after a gap by its block number lying
  where the output's own clock has carried the playout, and goes on without a restart or hold;
  the pack is heard at the first look after the air returns (about 1 s in simulation, was 5.5 s).
- **New:** a far-ahead block cannot hold a jitter-buffer slot that a near block needs, and a take
  that comes before its block's air time is timed negative when the block arrives, so the trim
  sees a sink side that runs ahead of the arrivals and pulls it back.
- **New:** the clock-difference fit restarts on a step, is fitted on real look times with the
  trim's own writes integrated, and replaces a plainly wrong held difference at once.
- No transmitter timestamp, no clock phase over the air and no feedback to the transmitter are
  used. The only references are when the pack's own radio delivered each block and the block
  numbers the blocks already carry.

## General form of the method

1. For each received audio block, record on the receiver's own time base the moment the block
   arrived from the receiver's radio ("air"), derived from the radio interface's own timing.
2. Record on the same time base the moment the receiver's output stage takes that block for
   playback ("take"). If the take comes before the block's air time, keep the take time and, when
   the block's air time is recorded, form the (negative) air-to-take time for that block.
3. Over each observation interval ("look"), form the mean of the air-to-take times, negative ones
   included.
4. Adjust the frequency of the receiver's audio output clock in the direction that brings the
   mean back to a fixed setpoint, ignoring errors inside a small dead band, plus a feed-forward of
   the transmitter-receiver clock difference, and slow the clock when the remaining margin before
   a take nears zero.
5. Estimate the clock difference by a least-squares line through samples, each sample being one
   look's mean plus the timeline movement the clock adjustments have made up to the middle of that
   look, against that look's own time. Shift stored samples by any deliberate timeline step;
   discard them and start again when a new sample differs from the previous one by more than the
   clocks could have moved it in the time between.
6. At start-up and after every resynchronisation of the playout, hold the output silent. In each
   round, measure the air-to-take mean over one look (over a few looks until a clock difference
   has been fitted), correct it for the clock adjustments made since and extrapolate it with the
   fitted clock difference to the moment of decision; if it is short of the setpoint by more than
   a tolerance, insert as many whole silent blocks as cover the shortfall and, in the same step,
   drop the excess as output frames; if it is long, drop frames. Wait one look after a step and
   measure again; when a measurement lands within tolerance, release the output with a fade-in.
7. In the playout, when nothing has arrived for more than a set number of periods and an arrival
   then carries a block number far from the last one before the gap but within a small margin of
   the period the output is about to play, continue with it as the same stream: no restart, no
   resync, no hold and no steps; leave the next looks' margin samples out of the clock loop.
8. In the jitter buffer, indexed by block number modulo its size, never let a block whose number
   is further ahead of the last taken block than a bound hold a slot that a block near the takes
   needs: it gives the slot up to such a block, and is refused over one.
9. Use no timestamp or clock information from the transmitter and send nothing back to it.

**Each of the following is also disclosed on its own and in any combination:**

- Extrapolating a measured arrival-to-output time with a fitted clock difference to the moment a
  timeline step is decided, so a step can be decided on a short measurement.
- Inserting whole silent blocks and dropping the remaining excess as output frames in one step,
  while the output is held silent.
- Measuring each silent step round over a single look once a clock difference has been fitted,
  and over several looks before.
- Recognising the same stream after a gap by its block number lying within a margin of the period
  the output's own clock has reached, and continuing without restart or hold.
- Ignoring the newest block number heard again after a gap as an end of the gap.
- Not counting the first periods after a gap towards falling back onto arrivals behind the
  playout.
- Letting a repeated block number in a run of far arrivals neither extend nor break the run.
- Releasing a jitter-buffer slot held by a block far ahead of the takes to a block near them, and
  refusing a far-ahead block over a near one.
- Timing a take that precedes its block's arrival negatively once the block arrives, and
  including it in the loop's mean.
- Restarting a clock-difference fit when a sample jumps by more than drift allows.
- Fitting the clock difference against each sample's own time with the clock adjustments
  integrated into the samples, rather than against the mean adjustment.
- Replacing a held clock difference at once when a short fit disagrees with it by more than a
  bound.
- Leaving the clock loop's margin samples, including its low-margin guard, out for a few looks
  after a return from a gap.
- Configuring the setpoint per receiver type, with a fixed extra margin for each additional radio.
- Checking at each look that the free-running counter the takes are timed on is still enabled,
  re-enabling it if not, and then skipping that look and restarting the margin window and the
  clock-difference fit while keeping the clock rate last written.

## Detailed description (one embodiment)

### Stream and timing references

The stream is a continuous 4-GFSK bit stream of 330-bit blocks, 16 samples per channel at exactly
48 kHz per audio block (333.3 µs), 3000 blocks a second. Each block belongs to a numbered period;
the period number is known to the receiver from the stream's framing (it is not a timestamp and
carries no clock phase). The rack owns the audio clock. The pack's audio output (an I2S DAC or
codec) runs from the pack's own clock.

Two pack types are described. The first has one radio and an RP2350 processor (cycle counter at
200 MHz). The second has two radios and an i.MX RT1062 processor; its audio clock is the
processor's audio PLL.

The pack's receive path stamps each block once:

- **Air time.** The radio driver reports, when it hands up a block, how many cycles ago the
  block's last bit came off the radio, from the radio's own word timing. The receive task stores
  the air time (now minus that age, on the pack's cycle counter) in a 64-entry table indexed by
  the period number modulo 64, with the period number beside it.
- **Take time.** The output side takes a decoded block for the DAC when only the tail of the
  playing block is left in the DAC ring (two block slots; each block is a head and an 8-frame
  tail, 167 µs). At the take, if the table holds that period's air time, the pack adds
  `take - air` (µs) to a sum and a count.
- **Early take.** If the table does not hold that period's air time (the block has not come off
  the air yet), the pack stores the take time and the period number in a second 64-entry table.
  When the block's air time is later recorded, the receive task looks there: if the same period
  was taken early, it computes `air - take`; if that is positive and under 20 ms (a later block is
  not this timeline's: the stream restarted), it adds it to an early sum and count. The look's
  mean is `(sum - early_sum) / (count + early_count)`.
- **Slack.** Also at the take, the time from the decoded block being pushed to the output side to
  its take. The least slack in each look, and whether any block missed its take, feed the guard.

Before the early-take rule, a sink side running a block ahead of the arrivals produced no
air-to-take sample at all, so the trim held the clock difference with every take early. In the
host simulation (the output dropping one block's 16 frames at 20 s with the output heard), the
pack played concealment for 21 s (24 000 periods) until the slack loop walked the DAC past the
arrivals; with it, the pack was clean again in 5.5 s with the fitted difference within 2 ppm of
the simulated crystal.

The trim task runs every `DT` = 0.5 s (a look).

### Steady-state loop (unchanged)

| Constant | Value | Meaning |
|---|---|---|
| `DT` | 0.5 s | look interval |
| dead band | ±10 µs | around the setpoint |
| `KP_AIR` | 60 ppm per block of error | proportional gain past the dead band |
| error clamp | ±3 blocks | |
| guard floor | 25 µs | slack under which the guard acts |
| guard gain | 60 ppm per block | |

```
m      := this look's air-to-take mean (µs), early takes negative
e      := m - setpoint
d      := 0 if |e| <= 10, else e - 10*sign(e)
want   := 60 * clamp(d / 333.3, -3, 3) - offset          # ppm; positive = faster DAC
s      := least slack this look
if s < 25 and the look is not a settle look:             # guard
    want := min(want, 60 * (max(s, -333) - 25) / 333.3 - offset)
write want to the actuator
```

`offset` is the fitted clock difference. One ppm of difference moves the air-to-take time by 1 µs
a second.

### Clock-difference fit

The pack keeps the last 40 looks' samples. Each sample is `(t, y)`: the look's number `t` and
`y = m + W(t)`, where `m` is the look's air-to-take mean and `W(t)` is the timeline movement the
trim's own writes have made up to the middle of that look, `W` being the running integral of the
written ppm (in µs: ppm times seconds). Because the air-to-take time moves by
`-(written + difference)` µs a second, `y` moves by `-difference` µs a second, and a least-squares
line through `y` against `t * DT` gives the difference as minus its slope:

```
x_i = (t_i - t_0) * DT
slope = (n*Σx_i*y_i - Σx_i*Σy_i) / (n*Σx_i^2 - (Σx_i)^2)
f = clamp(-slope, -60, +60)                               # ppm
```

Each sample keeps its own look number, so looks with no sample are gaps in time, not left out of
it. Fitted instead over looks taken as consecutive, against the mean of what was written, the fit
read -103 ppm for a +8 ppm crystal in the host simulation when a look in every few had no sample.
`W` is rebased (all stored samples shifted by the same amount) when it grows past 10 000 µs, to
keep single-precision arithmetic exact enough.

**Which looks give a sample.** A look gives a sample unless it is a settle look. A look with a
missed take still gives one when its air-to-take mean is at least 100 µs (clear of the air, so the
takes with no air time do not bias it); otherwise it gives none. Before the first air-to-take mean
exists, the least slack is the sample; the first air-to-take sample restarts the fit, since the
two measures differ by an offset. The look after a deliberate step is left out (its mean straddles
the step).

**Steps.** A deliberate step (an insert or drop) shifts every stored sample by the step's size. A
step the trim did not make (the output side's takes jumping a block early or late at once) is
detected: if the previous sample is at most 8 looks back and the new one differs from it by more
than `50 + 30 * (looks between - 1)` µs (the clocks move it by at most about 30 µs a look at the
±60 ppm bound), the fit is discarded and starts again from the new sample. Read as drift, one such
step put the fitted difference about 20 ppm off for tens of seconds in simulation.

**Updating `offset`** after each look, from a fit over `n` samples (`n >= 4`):

```
if offset held and |f - offset| > 20:      offset := f          # plainly wrong: replace at once
elif offset held and n >= 8:               offset += 0.2 * (f - offset)
elif no offset and (n >= 8 or (n >= 4 and output not heard)):  offset := f
```

Before this rule a wrong start-up fit (+85 to +140 ppm on the bench) was held through every
resync, because the misses it caused came back sooner than the full fit could be rebuilt. In the
host simulation, with the fit seeded at -140 ppm, the packs went from 3 620-15 188 concealed
periods and 4-5 resyncs (counted over the last 30 s of a 60 s run) to their clean runs' figures. A resync keeps `offset` (a step
does not change a rate) but clears the stored samples.

The ±60 ppm bound (was ±150) covers two commodity crystals of a few tens of ppm each; the packs
measured -10 to -12 ppm against the bench rack. The proportional terms carry anything beyond it.

### Actuators

| Pack | Actuator | Resolution | Writes |
|---|---|---|---|
| single radio (default) | clock-output fractional divider making the codec MCLK (200 MHz / 16 = 12.5 MHz, 16.16 format) | about 0.95 ppm a count | every look, one register |
| single radio (option) | the codec's PLL over I2C | 31 ppm grid, error-feedback quantised | at most once a second, read back |
| two radios | the audio PLL: 24 MHz × (28 + NUM/10^6) = 688.128 MHz, ÷56 = 12.288 MHz = 256 × 48 kHz; NUM written live without relock | about 0.035 ppm a count | when the value changes |

**New:** on the audio PLL the demand is written at the PLL's own resolution and the fit is told
the value written, not a value rounded to whole ppm. Rounded, the clock ran up to 0.5 ppm off the
demand without the fit seeing it, the air-to-take time drifted across the dead band and back, and
the trim wrote about once a second (-11 / -12 ppm in turn). Written exactly, on the bench (5 min,
measured): the fitted difference settled at 11.504 ppm, the air-to-take time stayed at 240 µs
within 1 µs, and the trim wrote 82 times in 326 s, 41 of them while converging.

### Start-up and resync: fast silent steps

The output is held silent from boot: blocks are taken and the timeline runs, but the DAC is fed
silence. The first look of the stream is not sampled (start settle 1 look; after a resync 4 looks).
Then the step rounds run:

```
on start or resync (with a setpoint):
    stepping := true; rounds := 0; inserted := 0; wait := 0
each look while stepping and the output is held, after the settle:
    if wait > 0: wait -= 1; continue
    if no air-to-take mean this look: continue
    S += m + W(mid of this look);  T += t - 0.5;  k += 1
    need := 1 if a fitted offset exists else 4
    if k < need: continue
    diff := offset if a fitted offset exists else (fresh fit over the samples, or 0)
    now  := S/k - diff * (t - T/k) * DT - W(end of this look)  # mean, writes removed, moved on
    d    := now - setpoint;  S, T, k := 0;  rounds += 1
    last := rounds >= 4
    moved := 0
    if not last and d < -30 and inserted < 2:
        b := min(ceil(-d / 333.3), 2 - inserted)
        insert b silent blocks before the next period;  inserted += b;  moved += b * 333.3
    rest := d + moved
    if not last and rest > 30:
        f := round(rest * 48 / 1000)                     # 48 kHz frames
        drop f frames from the next blocks' heads;  moved -= f * 1000 / 48
    if moved != 0:
        shift stored fit samples by moved; skip the next sample; clear the slack window
        wait := 1
    elif a fitted offset exists or last:
        stepping := false                                # on the setpoint: done
    else:
        rounds -= 1                                      # measured again, not a round
```

Three things make this fast:

- **Extrapolation.** The measurement is the mean of the looks it spans, which sits half a span
  back in time. It is moved to the end of the current look with the clock difference: the trim's
  own writes are taken out exactly (the samples include `W`, and `W(end)` is subtracted) and the
  clocks' part is `diff` times the time since the measurement's centre. Not extrapolated, a round
  over four looks sat about 1 s back and was 40 µs off at a 40 ppm difference.
- **One step.** A shortfall is fixed by whole silent blocks (each moves every later take one
  block later) and the excess those blocks overshoot by is dropped as frames (20.8 µs each,
  rounded, not truncated) in the same step, rather than in a following round.
- **Short rounds.** One look a round after a step, and one look of measurement once a fit has
  given the difference. Before any fit, a round takes four looks, and a round that lands on the
  setpoint without a fitted difference does not end the steps (an assumed difference could be
  wrong; in simulation, without this check, a seeded -140 ppm released the output in 2 s with the
  DAC racing the arrivals). While the output is held, a fit over four looks is adopted at once
  (above), so it is available from the first step on.

The output is released when the steps are over and the trim has settled, or after 10 looks of
stream if it is not stepping, or after 40 looks regardless, with a fade-in of 240 frames (5 ms).
Steps are taken only while the output is held.

Host simulation of the two-radio pack (setpoint 250 µs): heard 3-4 s after a cold boot at ±8 ppm
and at -40 ppm, whatever the DAC's starting phase (was 4.5-11.5 s and 4.5-22.5 s), 3 s after a
rack restart (was 5.5 s); nothing concealed and no late group once heard; the last 20 s of each
run at 239-260 µs air-to-take. The single-radio pack: 5-5.5 s after a cold boot (was 8-15 s).

### Playout: which period to play next

The playout keeps a lead of `depth` periods (4 on the pack) behind the newest arrival and returns
the period to play at each output period. Its counters: `dry`, output periods played in a row with
nothing newer having arrived; `behind`, periods played past the newest arrival while arrivals
kept coming; a far run, arrivals more than 1 500 periods from the newest in either direction.

Rules kept from the first version: skip forward when the newest arrival runs too far ahead (for
the first 10 s on one period over the depth); fall back onto the latest arrival when arrivals keep
landing behind the playout for more than `depth` periods; re-anchor on the newest arrival after
`3 * depth` dry periods with arrivals near; restart on a far run of three arrivals each 1-16
periods after the previous (a new numbering, such as a rack restart). Each resync or restart holds
the output and runs the steps above.

**New rules.**

- **Rejoin.** When an arrival is far (more than 1 500 periods) from the newest one, `dry` exceeds
  `2 * depth` (a gap), and the arrival's period is at most `depth + 1` periods past the period the
  output is about to play, it is the same stream that the output's own clock has carried the
  playout through: the playout takes it as the newest, clears the far run and the `behind` and
  skip counters, and counts a rejoin. Nothing else moves: no restart, no resync, no output hold,
  no steps; the timeline is the one the trim held before the gap. The decode cursor jumps to the
  new period as it would on a restart. A rack that restarted numbers from zero, nowhere near, and
  still restarts the playout by the far-run rule.
- **The newest period again after a gap** (the other radio's copy of the last block before the
  gap, or a held-back part of it) is ignored: it does not end the gap (taken, the return read as
  a new numbering).
- **After-gap grace.** After a gap the `behind` count starts afresh and the first 32 output
  periods (about 11 ms) do not count towards it. On the bench, through 200 ms fades on both
  radios, the first periods back arrived up to two behind the period due and caused a fall-back
  every 7-10 s, each one holding the output; with the rule, none in 150 s of fades. A stream
  really landing behind still falls back, about 10 ms later.
- **Repeated far period.** In a far run, the run's last period heard again (a two-radio pack hands
  both copies of each period to the playout) neither extends nor breaks the run. Before this
  rule the second copy reset the run to one, so a two-radio pack never recognised a restarted
  rack and played nothing for minutes (bench); with it, the pack resynced 6 s after the rack came
  back.

**The trim after a rejoin.** The trim learns of each rejoin by its count. Nothing moved, so it
does not step, but the first periods after a gap miss their takes (the radio drops the first
frames after a gap): the next 2 looks are settle looks, giving no slack samples and no guard
action. Taken, the misses of a 2 s fade's return slowed the DAC at -72 ppm for a look and left the
air-to-take time about 30 µs over the setpoint for about 10 s.

Host simulation, the pack out of range (both antennas) for 2 s and 10 s: heard at the first look
after the air returned (1 s), no resync, no hold, the air-to-take time unchanged; at +8 ppm and 2 s
out, 4 periods concealed at the return. Before: 5.5 s.

### Jitter buffer: slots and far-ahead blocks

The receiver keeps received blocks in a 64-slot buffer indexed by period number modulo 64, each
slot holding one block and its period number. Blocks wait there only for the arrival jitter (the
playout lead is a few periods), so a block that a take can still reach is never more than 128
periods (twice the buffer) past the last period taken. Call such a period **near**; before the
first take every period is near.

When a block for period `p` is offered and its slot holds a block for period `q`:

| Case | Action |
|---|---|
| `q == p` | duplicate: handled as a second copy (two-radio pairing, unchanged) |
| `q` is newer than `p`, and `q` is near or `p` is not near | `p` is stale (more than the buffer's depth behind): refused |
| `q` is newer than `p`, `q` is not near, `p` is near | `q` is a far-ahead block: evicted; `p` is stored |
| `q` is older than `p`, `p` is not near, `q` is near | `p` is a far-ahead block: refused; `q` kept for its take |
| `q` is older than `p`, otherwise | `q` is past: replaced by `p` (unchanged) |

A block handed up under a wrong period number (a radio's deframer that slipped its numbering on
a weak link) is the case this covers: no take ever reaches it, and without the rule it held its
slot for good. In the host simulation (one radio handing up blocks ten million periods ahead in bursts for
2 s, the other clean), before the rule 47 674, 58 500 and 58 500 of 60 000 periods were lost in the
last 20 s of three runs; with it, none were lost or concealed and the playout did not resync. On
the bench the same signature (a third or all of the periods lost at strong signal, stale blocks
about twice the lost count) was seen three times before the change; it could not be re-created in
two overnight runs afterwards, so the cure is shown in simulation only.

### Choice of setpoint

The setpoint is a build-time setting per receiver type, not learned (a setpoint learned at each
boot differed by 70 µs between boots). Single-radio pack: 315 µs (290 µs gave 18 late starts in
30 min, 361 µs none). Two-radio pack: 150 µs plus a fixed 100 µs two-radio margin, 250 µs, so the
later radio's copy of a period arrives before the take whichever radio is later. Measured on the
two-radio pack, 2 min per setting, with one radio's copy of every other period corrupted by an
injector: 415, 315, 250, 200 and 150 µs all gave 0 concealed and 0 lost; at 100 µs about 430
blocks a second were taken part-streamed. With two correctable bit errors in every block of both
radios (about 6 000 corrected bits a second): 250 µs had no late block after the start, 200 µs had
2-4 per 30 s. At 250 µs the first sample plays about 415 µs after air (was about 580 µs at 415).
The radios' copies of a period arrived 40-80 µs apart on average, at most about 220 µs. A
single-radio pack at 150 µs has not been measured on its own.

### Fallbacks and the learned setpoint (unchanged)

Before any air-to-take sample exists the trim holds the worst slack over 10 s in a band (25 µs to
the slack target plus 50 µs, target 150 µs), and before two looks of slack a lead loop holds the
playout lead (80 ppm per block, integral 2 ppm per block-second). With no configured setpoint the
trim can learn one after 20 heard, healthy looks (mean of 20 looks plus 25 µs).

### Recovery when the cycle counter stops

Every time here (air, take, slack) is read from the core's free-running cycle counter. On Arm
Cortex-M cores it runs only while the trace enable (TRCENA, bit 24 of DEMCR) and the counter enable
(CYCCNTENA, bit 0 of DWT_CTRL) are set; the pack sets both at boot. A debug probe's session end was
found to write 0 to DEMCR, stopping the counter. Every take then read as its block's word-count age
alone (16-145 µs), the trim drove against its 315 µs setpoint, and the fit read the trim's own
writes as the clock difference (+56 to +60 ppm, at its bound). Measured on the single-radio pack in
a soak: trim pinned at -97 ppm, about 1 100 late block starts a second and a playout skip about
every 33 s, until a reset.

On both pack types, at the start of every look, the trim task (on the core that times the
blocks) runs:

```
stopped := false
if DEMCR.TRCENA = 0:      DEMCR := DEMCR | TRCENA;  stopped := true   # first: DWT needs it
if DWT_CTRL.CYCCNTENA = 0: DWT_CTRL := DWT_CTRL | CYCCNTENA;  stopped := true
if stopped:
    discard this look's air-to-take sum and count
    reset the least-slack value, the missed-take flag and the output-side margin minimum
    clear the slack window and the clock-difference fit's stored samples
    mark the next look a settle look (its takes straddle the restart: its slack is left out)
    keep the fitted clock difference (offset) and the clock rate last written
    log one warning; skip this look (nothing is written to the actuator)
```

The writes are set-only, as at boot. The stop is found within one look, so stopped-counter times
never reach the fit.

Measured on the bench (single-radio pack; the probe session ended, a new one attached 2 s later,
once 5 s): the image without this check trapped within 10 s of one detach (trim -98/-99 ppm, up to
18 734 late starts per 10 s). With it, 7 detaches of 7 recovered with no trap, at uptimes from
6.5 s to about 10 min, two 21 s apart; each logged the warning once and every steady state after
was clean. In simulation (two 20 ms halts that stop the counter) the run without the check
reproduced the trap and the run with it matched the halts alone.

Open (measured, bench only; no probe is attached in use): each session end and re-attach stalls
the pack (28-48 blocks lost). A re-attach steps the air-to-take time by about 2.5 ms; the trim
slews it back at its rate limit (+173 ppm for 9-12 s), 24-26 s from the attach to under 550 µs
(once a playout resync took it instead, back in 3.6 s). Whether the trim should resync on such a
step is not decided.

### Measured and simulated results (as stated in the sources)

- Single-radio pack, first version of the method (bench): boot and four rack restarts all at
  483-495 µs air to first sample; 30-minute soak 0 concealed, 0 lost.
- Two-radio pack, clock fit that unlearns a wrong difference (bench): 65 min, 0 misses, trim
  -10 ppm; single-radio pack 30 min, 0 misses, trim -6 ppm; restarts back in 4-11.5 s (before the
  fast steps).
- Fast steps, rejoin, slot release and early takes (bench, two-radio pack, 105 min): output on
  4.0 s after keying, 3 s after a rack restart, no stuck seconds. The stuck states themselves were
  not re-created on the board after the change.
- The host-simulation figures above are from a model of the pack's processing costs and the radio
  link, not measurements.

## Variants and alternative embodiments

- **Step rounds.** In other embodiments a round measures over 1-10 looks after the clock
  difference is known and 2-20 before; waits 0-5 looks after a step; inserts up to 1-8 blocks;
  the tolerance is 5-100 µs; the rounds are capped at 1-10. The extrapolation uses the fitted
  difference, a difference from a phase-locked loop or Kalman filter, a difference stored from an
  earlier session, or a factory-measured one; the measurement is a mean, median or percentile;
  the correction for the loop's own writes uses the integrated written frequency, or the writes
  are paused during the steps. The insert may be any number of silent frames rather than whole
  blocks, and the excess may be removed by moving the DAC DMA pointer, dropping frames from the
  middle or tail of blocks, or by a temporary large clock offset while the output is held.
- **Rejoin.** In other embodiments the gap is detected after 1-50 periods with nothing arriving,
  or after a time; the margin around the expected period is 0-16 periods either side; the expected
  period is the playout's own counter, a count of output clock periods since the last arrival, or
  a timer; the far threshold is 16-100 000 periods; the loop's samples are left out for 0-10 looks
  after a rejoin, or weighted down instead. The rejoin may also hold the output briefly and fade
  in, or run a single check measurement without a step.
- **Playout guards.** The after-gap grace is 1-200 periods or 1-50 ms; a far run needs 2-8
  arrivals each 1-64 periods after the previous; any repeated period (not only the last) may be
  ignored.
- **Slots.** In other embodiments the buffer has 8-4096 slots; "near" is 1-16 times the buffer
  size past the last taken period, or past the playout's current period, or within a window
  around the newest arrival; a far-ahead block is discarded on arrival without touching the slot,
  kept in a separate overflow list, or allowed to hold a slot only for a timeout.
- **Early takes.** In other embodiments early takes are timed by the arrival of the block's first
  bit or sync word, discarded beyond 1-100 ms, counted with a weight, or replaced by a fixed
  negative value (for example minus one block) when the block never arrives.
- **Fit.** In other embodiments the fit spans 2-120 s; the step threshold is 10-500 µs plus
  0-100 µs per look between, applied over 1-20 looks; the replace bound is 5-100 ppm on a short fit
  of 2-20 looks; the bound on the difference is ±10 to ±2 000 ppm; a look with a miss feeds the fit
  when its mean is over 0-333 µs.
- **Stopped time base.** In other embodiments the time base is any free-running timer that an
  external agent (a debug probe, clock gating, another core) can stop; the stop is detected by its
  enable bits, by no advance between reads or looks, or by a cross-check against a second local
  clock (a system timer, the output's frame count); affected looks are discarded or re-timed.
- **Setpoints.** 50-2 000 µs per receiver type, link profile or codec; 20-500 µs extra per
  additional radio; chosen by a scan with injected errors, stored per device, or set by the user.
- **Reference points, actuators, streams, devices, processors** as in the first version: any pair
  of local events bracketing the receiver's buffering; fractional-N audio PLLs, clock generators,
  VCXOs, NCOs, fractional dividers or codec PLLs (a coarse one dithered with error feedback);
  blocks of 0.1-10 ms at 16-192 kHz over any bit-stream or packet radio, Wi-Fi, Bluetooth LE
  Audio, UWB or optical links; in-ear monitors, wireless headphones and speakers, hearing
  assistance receivers, a rack receiving a wireless microphone stream; RP2350, i.MX RT1062,
  i.MX RT1176, any Cortex-M, RISC-V or DSP.

Alternatives not used in this design: timestamps or clock phase carried in the stream; any
adjustment of the transmitter's clock from the receiver; any return channel; a sample-rate
converter or resampler between the decoder and the DAC; a setpoint that varies with reception
quality; muting decisions based on error-rate thresholds.

## Keywords

clock recovery; DAC clock trim; audio clock synchronisation; sample clock drift; fractional
divider; audio PLL; jitter buffer; playout; resynchronisation; rejoin after signal loss; fast
lock; deterministic latency; air-to-take; early arrival; negative delay; least-squares clock
offset; step detection; far-future packet; sequence number slip; wireless audio receiver; in-ear
monitor; bodypack; silent start; frame drop; block insert; cycle counter; debug probe; time base
integrity; RP2350; i.MX RT1062
