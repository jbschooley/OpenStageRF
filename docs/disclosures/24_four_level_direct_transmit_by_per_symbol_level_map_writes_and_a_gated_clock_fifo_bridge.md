---
title: "Four-level FSK direct transmit on a transceiver that has none, by rewriting its symbol-map register once per symbol on a timer started by the radio's own bit clock; continuous shaped transmit from a sample table; a gated-clock FIFO bridge; a narrow four-level PHY; and a watchdog transmit stop, for a continuous low-latency audio stream"
author: "Anonymous"
date: "2026-10-16"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

**Relation to other disclosures.** This document continues the disclosure "Continuous low-latency
audio stream through a transceiver's direct mode or an infinite-length FIFO stream" (first version
2026-10-11, second version published with this one). That disclosure describes the stream itself:
fixed in-band framed blocks (330 bits, 3000 a second) sent back to back with no packet headers or
gaps, a host bit port clocked by the radio, and a deframer. This one adds the radio interfaces found
on the bench afterwards (2026-10-15 and 2026-10-16), on two EFR32ZG28 radios (the same sub-GHz radio
as the EFR32FG23). The bench streams were PN9 sequences in place of audio blocks. Everything here
works with the block stream of that disclosure, or with any other continuous bit stream.

## Field

Digital wireless audio links (in-ear monitors and similar links with a latency of a few
milliseconds), and any continuous low-latency bit stream through an integrated transceiver:
continuous multi-level FSK on radios whose direct mode carries one bit per symbol, a clock and data
pair from a radio's FIFOs, a narrow occupied bandwidth, and a transmitter that a stalled controller
cannot leave on.

## Background and problem

A continuous audio stream wants a radio path with no per-packet preamble, sync word, length counter
or transmit ramp, because each of those adds latency or a gap. Many transceivers have a synchronous
direct mode for this: the radio clocks bits in from a data pin in transmit and puts its decisions and
a recovered clock on pins in receive. On the EFR32 Series 2 sub-GHz radio the vendor documents direct
mode for 2-level modulation only. Set up for 4-GFSK, its direct transmit clocks one bit per symbol on
its data input; the other bit of the symbol is fixed, so only two of the four levels appear, and
which two depends on the modulator's symbol-map setting. Its receive side gives one bit per symbol
and no clock. The documented alternatives were an infinite-length packet streamed through the
FIFOs, which measured 89-134 µs host to host, and back-to-back packets, which measured 1.15-1.97 ms.

Three further problems: a FIFO path gives the host data in processor-timed bursts, not a bit clock;
the vendor tool's 1 Mb/s four-level PHY (h 0.33, BT 1.0) is too wide for three audio channels per
megahertz; and a stalled radio processor can leave the carrier on (on the bench one transmitted for
up to 147 s, because its transmit time limit ran in the code that had stalled).

## Summary

1. **Four-level direct transmit by per-symbol map writes.** With the direct data input held at 0,
   the four settings of the modulator's symbol-map field put the symbol `00` on -1, +1, -3 and +3.
   The modulator's control word is rewritten once per symbol from a RAM ring by DMA, each write
   placed by a hardware timer that every edge of the radio's bit clock (DCLK) restarts. Bit-exact at
   1 and 2 Mb/s on two parts (0 errors in 120 Mbit at 2 Mb/s, clean window 0.59 µs of the 1 µs
   symbol on both); 21-23 µs (1 Mb/s) and 11.3 µs (2 Mb/s) from register to receiver output,
   against 48-106 µs for FIFO transmit into the same receiver.
2. **Host-fed version.** The host shifts two bits per symbol, clocked by DCLK, into a serial port of
   the radio's processor, which writes the control words a few symbols ahead of the DMA: 42.8 µs and
   33.5 µs host pin to host pin, 0-2 errors in 60-120 Mbit.
3. **Shaped sample-table transmit.** The radio's sample-stream mode is fed from a 64-entry table of
   Gaussian-shaped samples built from the PHY's own taps, with the deviation exponent raised by one.
4. **Gated-clock FIFO bridge.** A serial clock phase-locked to the radio crystal 300 ppm above the air
   rate, paused at byte boundaries (no padding or dropping), gives the host a clock and data pair from
   the FIFOs: bit-exact for 595 s in four modes, 107-136 µs, no sensitivity cost.
5. **Hardware receive output**: the packet-trace interface routed to general pins, for every mode.
6. **Shaping verified** on every transmit path by an RSSI sweep with an unshaped control.
7. **A narrow four-level PHY** (h 0.25, BT 0.5, receive filter 1.2 MHz): 1.30 MHz declared
   bandwidth, 3 audio channels per MHz, about 3.5 dB of sensitivity.
8. **Watchdog transmit stop** armed per transmission: 7.95-7.98 ms from the last feed to carrier off.

## General form of the method

1. Configure the transceiver's modulator for multi-level FSK (M levels, k = log2 M bits per symbol)
   in a synchronous direct transmit mode, in which the radio outputs a symbol clock and reads its
   data input on that clock.
2. Hold the direct data input at a constant value, by an internal signal route with no source or by
   a pin held at that level.
3. Determine, for that constant input, which level each setting of the modulator's symbol-map
   register field produces. Choose a set of map settings that covers all M levels.
4. Keep a ring of control-register words in RAM, one per symbol: the modulator's control word as
   the PHY configured it, with only the map field set to give that symbol's level.
5. On each edge of the radio's symbol clock, restart a hardware timer from that edge; when the timer
   reaches a set delay, issue a DMA request that writes the next ring word into the control
   register. Choose the delay inside the window in which the write takes effect for the intended
   symbol (found by sweeping the delay and scoring a known sequence at the receiver), and use its
   centre.
6. Fill the ring ahead of the DMA, either from a sequence the radio's processor generates (for
   example a preamble and sync word at the outer levels, then data) or from data the host clocks in,
   k bits per symbol, on a serial port clocked by the radio's symbol clock; a small table maps each
   k-bit group to its control word, and the words are written a fixed number of symbols (the lead)
   ahead of the DMA read position.
7. Receive with the radio's packet handler set to infinite length, and take the received bytes out
   either through the radio's packet-trace output routed to general pins, or by the processor
   draining the receive FIFO onto a serial clock and data pair.
8. Where the radio has a sample-stream transmit mode, an alternative to steps 1-6 is to feed it with
   samples from a table of shaped symbol transitions indexed by the last few symbols, with the
   modulator's deviation scale raised so that full-scale samples reach the outer level.
9. Where the stream goes through the radio's FIFOs, give the host a clock and data pair from a serial
   port on the radio's processor, clocked slightly faster than the air rate from the radio's own
   crystal, and pause the clock at byte boundaries whenever the FIFO level calls for it.
10. Arm a hardware watchdog at the start of every transmission, fed only by code that runs while the
    processor is healthy, so that a stall resets the processor and ends the transmission within a
    set time.

**Each of the following is also disclosed on its own and in any combination:**

- M-level FSK from a radio whose direct input carries fewer than log2 M bits per symbol, by
  rewriting its symbol-map register once per symbol.
- A register write to a radio placed by a hardware timer restarted by each edge of the radio's own
  symbol clock, its compare event the DMA request, found by a delay sweep against a known sequence.
- A host interface in which the host shifts k bits per symbol, clocked by the radio's symbol clock,
  into the radio processor's serial port, which writes the register words a few symbols ahead.
- A sample-stream transmit fed from a table of shaped samples indexed by the last symbols, built
  from the PHY's own filter registers, with the modulation-index exponent raised.
- A FIFO bridge clock phase-locked to the radio crystal at a small fixed excess and paused at byte
  boundaries, with credit bounded by a target, so nothing is padded or dropped.
- A packet-trace output routed to general pins as the receive output of a multi-level stream.
- A shaping check per transmit path by RSSI sweep against the packet modulator and an unshaped
  control.
- A narrow four-level PHY (h 0.25, BT 0.5) whose inter-symbol-interference floor is removed by a
  wider receive filter.
- A per-transmission hardware watchdog with a period under the required off time, plus an overrun
  stop in the interrupt that feeds the transmitter.

## Detailed description (one embodiment)

### Bench and conventions

Two EFR32ZG28 development boards (matched for 868/915 MHz), about 15 cm apart, at 497 MHz, at most
0 dBm. One transmits, the other receives; a host microcontroller with programmable I/O (an RP2350)
sources a PN9 sequence, checks it at the receiver, and samples both radios' clock and data pins for
latency. BER is PN9 check failures / 3 per bit (one bit error fails three checks of the recurrence
`b[i] = b[i-9] ^ b[i-5]`). Levels are on the receiving board's own RSSI scale, calibrated with a CW
carrier (relative; absolute unknown); a knee is the level at which the BER crosses 1e-5 / 1e-4 /
1e-3, each path interleaved with a reference path at every step. The two directions between the
boards have different path loss (4 dB), so knees are compared only within one direction. That the
results hold on other parts, over temperature and on the FG23 is unverified.

Two 4-GFSK PHYs are used: 1 Mb/s (500 ksym/s, h 0.33, BT 1.0) and 2 Mb/s (1 Msym/s, h 0.215,
BT 0.7), each with a 40-bit preamble and the 16-bit sync word 0xF68D (MSB first) at the outer
levels; and 2-GFSK at 500 kb/s, 1 Mb/s and 2 Mb/s for comparison.

### 1. Four-level direct transmit by per-symbol map writes

**The map.** The modulator's control word (`MODEM.CTRL0`, at 0xB801404C on this radio) holds a 3-bit
symbol-map field (`MAPFSK`, bits 3:1). Its first four settings are the 4-FSK maps "11, 10, 00, 01 in
decreasing frequency" (map 0), "01, 00, 10, 11" (1), "10, 11, 01, 00" (2), "00, 01, 11, 10" (3), as the
vendor's configuration tool documents them. In direct transmit the data input supplies one bit of the
symbol and the other is 0. With the data input also held at 0, the symbol is always `00`, and:

| Map setting | Level of symbol `00` |
|---|---|
| 2 | -3 |
| 0 | -1 |
| 1 | +1 |
| 3 | +3 |

Measured: holding each setting for 1.5 s gave one peak each in the receiver's soft demodulator output,
at -84, -30, +35 and +93 counts (packet reference: about ±84 and ±28).

**Holding the input at 0.** The modulator's data input is taken from the signal-routing system
(`MODEM.CTRL3.PRSDINEN`) on a channel with no source and a software level of 0; the pin is then free.
A control with the same routing and no data gave a CW line, which shows that the route, not the pin,
drives the input.

**Writes.** A RAM ring of 32-bit words, one per symbol, holds the PHY's own control word with only the
map field changed; the rest of the word (modulation format, shaping, the other fields) is never altered.
Writes are whole 32-bit words, since the radio treats every peripheral access as 32 bits. The DMA
channel reads the ring through two linked descriptors of N/2 symbols each (N = 512 on the bench),
looping, one word per request. The processor refills the half the DMA is not reading, determined from
the DMA's current source and link addresses. (A version that toggled a half index on each "done"
flag went out of step when a 30 ms serial reply merged two flags; every refill then overwrote the
half being played, and the errors repeated at the PN9 period. Determining the half from the DMA's
own position removed it.)

**Write timing.** The modulator takes the map value shortly after each DCLK edge. Every error seen
from a misplaced write was a symbol carrying its neighbour's level (100 % of error symbols), whatever
the level step. In order of development:

| Write engine | 1 Mb/s | 2 Mb/s |
|---|---|---|
| Polled processor loop on the clock | no sync: DCLK pulses are narrow and were missed | - |
| DMA descriptor chain (wait on a synchronisation trigger set by the clock edge, then write) | about 1 % of symbols late (the chain lands about 60 processor cycles after the edge) | - |
| One DMA block per clock edge (clock routed as a DMA request), delay by repeated writes | 0-1 errors in 60 Mbit (two windows: 1-3 transfers and 6-8 transfers after the edge, the second one symbol late) | 4e-4 to 1e-3; one radio write (about 0.13 µs at 78 MHz) is wider than the safe window |
| Same, delay by a dummy RAM block on a higher-priority DMA channel | - | bit-exact on one part (dummy 0 or 8 words), 3e-6 on the other; slips when the request level was gone before the chained channel ran |
| **Hardware timer restarted by each clock edge, compare = DMA request** | **0 in 60 Mbit, both parts** | **0 in 120 Mbit, both parts** |

**The timer.** A timer in one-shot mode is reloaded and started by each rising DCLK edge, which
reaches its capture input through the signal-routing system. Its second compare channel matches N
cycles later, counting the 39 MHz crystal clock (25.6 ns steps), and that match is the DMA request
for the next control-word write (one transfer per match; the request clears itself). The top value
is N + 4. Because the delay counts the crystal from the edge itself, it does not depend on the
processor clock, the DCLK duty cycle (narrow pulses at 1 Mb/s, 50 % at 2 Mb/s) or a routed level
still being high. Sweep at 2 Mb/s, 3 s per point, trace-output receive:

| Delay (25.6 ns steps) | 2 | 3 | 4 | 5-28 | 29 | 30 | 31 | 32-34 |
|---|---|---|---|---|---|---|---|---|
| Part 1 | 5e-2 | 1e-2 | 9e-5 | 0 (7 points) | 1e-4 | 2e-3 | 6e-3 | 0.17 |
| Part 2 | 5e-2 | - | 1e-4 | 0 (8 points) | - | 3e-3 | - | 6e-3 |

The clean window is 5-28 steps, 0.13-0.72 µs after the edge (0.59 µs of the 1 µs symbol), the same on
both parts; the operating point 16 leaves ±11 steps (±0.28 µs). At 1 Mb/s the clean ranges are 2-4
and 20-70 steps with errors at 6-14 (where the modulator takes the symbol); the operating point is
40 (about ±0.5 µs). The window is set by the modulator's pipeline relative to its own DCLK; its
spread over other parts and temperature is unmeasured. The transmitting processor ran at 78 MHz for
the 2 Mb/s work.

**Header.** The transmitting processor generates the 2-level header itself, by the same writes: the
40 preamble bits and the 16-bit sync word on the outer levels, with the PHY's own map 0 coding (b0
first on air), then the data. The receiver's packet handler, set to infinite length with no CRC,
synced on it in every run, then delivered the stream (step 7 of the general form). The receiving radio detects the header as it does the header of its own packet transmitter; no separate step of the method converts the receiver's symbol decisions between level counts.

**Results (data generated on the transmitting processor).**

| Rate | Long runs | Latency, symbol word in the register to receiver output | Knee 1e-5 / 1e-4 / 1e-3 (dBm, relative), same-run FIFO transmit reference |
|---|---|---|---|
| 1 Mb/s | 0 / 60 Mbit on both parts, trace and FIFO receive | trace 21.4-23.2 µs; FIFO 39-60 µs | -85.6 / -89.8 / -93.1 vs -87.7 / -90.6 / -93.3 (one direction); -90.8 / -93.2 / -96.0 vs -90.0 / -93.0 / -95.8 (other direction) |
| 2 Mb/s | 0 / 120 Mbit (trace) and 1 / 120 Mbit (FIFO) on part 1; 0 / 120 Mbit both on part 2 | trace 11.3 µs (10.0-12.4); FIFO 36.7 µs | -86.6 / -88.7 / -91.9 vs -85.0 / -87.8 / -90.8 |

The latency was taken with a marker: the transmitter sends the level -1 for some symbols, then the
PN9 sequence; when the DMA passes the first PN9 word, the processor takes the DCLK pin off its route
and holds it high (less than about 0.2 µs after the write). Latency is the first 1 at the receiver's
output minus that edge. So it runs from the moment a symbol is in the register; a host-fed version
adds its serial path and ring depth (below). At 1e-4 and 1e-3 the per-symbol path is within 0.2-0.8 dB
of FIFO transmit into the same receiver, or better; at 1e-5 it was 2.1 dB behind in one direction
(few errors per point) and ahead in the other.

### 2. Host-fed per-symbol transmit

The host shifts two bits per symbol, on each falling DCLK edge (the radio's DCLK clocks the host),
onto a data line, and makes two clock pulses on a second line, into the radio processor's
synchronous serial port (EUSART) as a secondary with no chip-select pin (bits 270 ns apart, clock
high 130 ns). On this part the port received only with the chip-select inversion bit set (with it
clear it saw nothing, although the reference manual's sentence on the internal chip select reads
the other way). A DMA channel moves each received byte into a 1 KB ring. The main loop turns each
byte into four control words through a four-entry table (dibit to word) and writes them lead
symbols ahead of the transmit DMA's read position, which it reads from the DMA's source address; a
write found fewer than 2 symbols ahead is counted as late. The feed is rate-locked to the radio,
since the host is clocked by DCLK, so there is no slip handling. At start-up the backlog that piles
up while the processor sends its start reply is dropped; otherwise it stays in the path as latency
(the first try measured 517-534 µs).

| Rate | Lead | Errors | Host pin to host pin, trace / FIFO receive | Knee 1e-5 / 1e-4 / 1e-3 vs FIFO transmit |
|---|---|---|---|---|
| 1 Mb/s | 4 symbols (8: 52.0 / 64.3 µs) | 0 / 60 Mbit, both receivers | 42.8 / 64.0 µs | -88.8 / -92.3 / -95.3 vs -90.1 / -92.8 / -95.5 |
| 2 Mb/s | 12 symbols (8 failed over 60 s) | 2 / 120 Mbit trace, 1 / 120 Mbit FIFO | 33.5 / 53.3 µs | -81.9 / -85.7 / -88.6 vs -84.2 / -86.4 / -89.1 |

The latency is the lead, plus four symbols of byte assembly, plus the receiver. The lead at 2 Mb/s is
set by the main loop's byte handling, which lags in bursts. At 1e-5 at 2 Mb/s the feed's own rare
errors set the knee.

A simpler two-pin host interface was also run: the host drives the data input with one bit of each
symbol and a second pin with the other, and a polled processor loop copies the second bit into the
map field before the next edge (map 0 and map 1 with the data input reproduce the PHY's own coding).
It gave 26.2 µs host pin to host pin at 1 Mb/s but a 1e-3 error floor, and did not work at 2 Mb/s
(0.1-0.17 errors): a processor loop cannot place a write inside a microsecond reliably.

### 3. Continuous shaped transmit from a sample table

The radio has a sample-stream transmit mode in which each value from a pair of RAM buffers replaces
one output sample of the modulator's shaping filter: 8 values per symbol at every rate (4 Msps at
1 Mb/s 4-GFSK, 8 Msps at 2 Mb/s). The vendor states that this mode applies no frame handling, coding
or shaping, so the samples must carry the shaping.

- **Table.** The processor reads the PHY's shaping-filter taps from the modulator's registers and
  rebuilds the filter: 17 taps (c0..c8..c0), 16 taps (c0..c7, c7..c0), or, for an asymmetric filter,
  every listed tap (22 at BT 0.4, up to 24). The filter runs on a zero-stuffed symbol train, so each
  output sample depends on the current and the two previous symbols. The table holds, for each of the
  64 combinations of three symbols, the 8 samples
  `round(amp * (a0 h[p] + a1 h[p+8] + a2 h[p+16]) / (3 G))`, p = 0..7, clipped to ±127, where a is the
  level (-3, -1, +1, +3) and G the largest polyphase sum of the taps (85 for both 4-GFSK PHYs here;
  127 for the asymmetric BT 0.4 filter). The refill copies 8 bytes per symbol from the table.
- **Scale.** An MFM value v gives a deviation of v / G inner-level steps (measured 0.353 soft counts
  per unit), so with the PHY's own scale the outer level (3 G = 255) is out of the 8-bit range. The
  modulation index is `MODINDEXM * 2^MODINDEXE`, and raising the exponent by 1 for the run (restored
  afterwards) doubles the deviation per unit; amplitude 127 then puts the levels at the packet
  transmitter's places (measured ±83 / ±25 against ±84 / ±28). For the BT 0.4 filter (G = 127) the
  scale is amplitude 95 with the exponent raised by 2; with the BT 1.0 scale its spectrum was narrower
  than the packet modulator's (99 % width 0.525 against 0.625 MHz).
- **Header.** The same 2-level header as in section 1, then the data.

| Rate | Buffer (words of 4 samples) | Errors | Buffer written to receiver output (trace / FIFO) | Knee 1e-5 / 1e-4 / 1e-3 vs FIFO transmit (128 words) |
|---|---|---|---|---|
| 1 Mb/s | 512 / 128 / 64 | 0 / 60 Mbit; 0 / 10 Mbit; 0 / 10 Mbit | 354 / 93 / 52 µs; 379 / 118 / 77 µs | -92.9 / -95.4 / -98.4 vs -92.1 / -95.2 / -98.4 |
| 2 Mb/s | 512 / 128 / 64 | 1 / 120 Mbit; 0 / 20 Mbit; 2 / 20 Mbit, 0 / 8 Mbit and 7e-3 in three runs | 87 / 19 / at least 8.5 µs (lower bounds: the refill ran close to playout) | -85.9 / -88.9 / -91.5 vs -85.2 / -87.9 / -90.9 |

At 1 Mb/s 32-word buffers also worked with the refill in the buffer-done interrupt. At 2 Mb/s the refill
takes 31-37 µs (2.4-2.9 thousand cycles at 78 MHz) against a 32 µs buffer at 64 words, so 64 words is
not reliable on this processor, and 32 or fewer failed; interrupt refills at 2 Mb/s tripped the overrun
stop or the watchdog (section 8) at every size. The true playout latency was not obtained: the
radio reports a buffer done after the next has started playing, and its read position could not be
observed, so the figures above are "buffer written to output", which includes the buffer depth.

### 4. Gated-clock FIFO bridge

For any modulation, the radio runs one infinite-length frame in FIFO mode (no CRC). The radio's
processor gives the host a clock line and a data line, which in direct mode would carry DCLK and
DIN/DOUT, so the host's edge-counting bit port serves every path unchanged.

- **Clock.** The processor's serial port (EUSART) runs as SPI master, mode 0, LSB first. Its clock is
  `f_ref / (SDIV + 1)`, and f_ref comes from the processor's DPLL locked to the radio's 39 MHz crystal
  in phase-lock mode, `f_ref = 39 MHz * (N + 1) / (M + 1)` (N/M = 3333/3332 at 1 Mb/s, giving
  1 000 300.03 Hz with SDIV 38; 768/788 at 2 Mb/s, giving 2 000 600.36 Hz with SDIV 18): **300 ppm
  above the air rate**. The radio's symbol clock comes from the same crystal, so the ratio is fixed.
  The clock is never slower than the air; the excess is taken out by pausing the clock at byte
  boundaries. Alternative: the crystal divided directly, 2.63 % above the air rate.
- **Transmit.** Each clocked byte is one dummy byte the processor writes into the port's transmit
  FIFO ("clock credit"). A DMA channel moves each byte the host shifted in into a RAM ring and
  interrupts every chunk bytes. The interrupt copies the ring into the radio's transmit FIFO and
  grants credit in chunks while (credit not yet in the radio FIFO + radio FIFO fill) + chunk <=
  target. So the bytes in flight never exceed the target, and the credit rate follows the radio's
  consumption exactly: the long-term clock rate equals the air rate. Defaults: chunk 2 / target 8
  bytes at 1 Mb/s, chunk 4 / target 16 at 2 Mb/s, both 64 µs of backlog.
- **Receive.** The radio's receive-FIFO threshold event (chunk bytes: 4 at 1 Mb/s, 8 at 2 Mb/s)
  copies the FIFO into a ring and the ring into the serial port's transmit FIFO; the host gets the
  bits on clock edges, in bursts. Because the clock is faster than the far transmitter, the ring
  drains after every burst and no slip rule is needed.

**Results** (bit-exact runs at -67 dBm relative; latency host pin to host pin):

| Mode | 595 s run | Latency, bridge both ends: mean (range); crystal-divided clock | Bridge transmit + trace receive | Knee at 1e-4, bridge / polled FIFO stream |
|---|---|---|---|---|
| 4-GFSK 1 Mb/s | 1 error / 595 Mbit | 136.1 µs (131.1-140.4); 120.9 | 74.9 µs | -90.3 / -90.5 dBm |
| 4-GFSK 2 Mb/s | 1 error / 1.19 Gbit | 107.2 µs (102.0-116.8); 104.3 | 48.2 µs | -82.7 / -82.8 dBm |
| 2-GFSK 1 Mb/s | 0 / 595 Mbit | 127.7 µs (124.4-130.6); 115.0 | 68.6 µs | -94.9 / -94.9 dBm |
| 2-GFSK 2 Mb/s | 0 / 1.19 Gbit | 115.3 µs (110.3-120.4); 101.3 | 40.2 µs | -89.6 / -89.8 dBm |

In every run there was no underflow, no idle byte inserted, no restart, no receive overflow and no
drop; the receive ring peaked at 6 bytes (1 Mb/s) and 13 bytes (2 Mb/s). The isolated 4-GFSK errors
match the floor the same channel showed in every path. The bridge costs no sensitivity (within
0.3 dB at every BER).

**Clock measured** (host oversampling): inside bursts the period was 999.70 ns at 1 Mb/s and
499.85 ns at 2 Mb/s, as calculated; every pause fell on a byte boundary. Transmit pauses were rare
and chunk-sized (12.5-14.1 µs); receive pauses were 1.3-2.2 µs, 143-200 a second (267-309 ppm of the
time). The DPLL held phase lock for four 595 s runs with no lock-failure flag, and the
host's received and sent counts agreed within one 32-bit word over each run.

**Latency and limits.** The bridge's transmit FIFO costs about 50 µs at 1 Mb/s and 30 µs at 2 Mb/s
(against direct transmit into the same trace receiver). On the receive side the last byte of a chunk
waits a chunk time because the output runs at the air rate; a faster output clock or smaller chunks
trade processor time for latency (1 Mb/s 4-GFSK: 136.1 µs at chunk 4 and 55-60 % of the processor;
103.3 µs at chunk 2 with an output clock at twice the air rate and 88 %; at 2 Mb/s, 83.2 µs with
chunk 4 and a doubled clock). At 39 MHz the default chunk and target are the smallest stable ones
(target 6 at 1 Mb/s underflowed within 3 s): the radio FIFO drops by one chunk between services, so
the interrupt rate is the limit (about 305 cycles per transmit service and 500-540 per receive
event; 58-66 % of the processor). A clock-credit DMA channel started per grant took 97 %, so credit
is written by the processor; and a guard doubles the receive threshold when the main loop has not
run for 200 ms.

**Fault behaviour.** With the host's transmit feed stopped for 2 s, the bridge kept clocking at the
air rate, the receiver output the line's held level, and the check was clean again after the feed
resumed. A forced underflow (target 2) restarted the frame 12 501 times in 5.3 s; the receiver,
still in its first frame, output the restarts' preamble and sync bytes spliced in (16 % check
failures) until it was re-armed, so a real underflow needs a receiver re-arm or the host's in-band
framing to recover. A direction line from the host (high = host drives the data line) is watched by an
interrupt above the radio's priority: a rising edge during receive releases the data line at once
and stops the bridge, and receive is refused while it is high.

### 5. Hardware receive output (packet trace)

The radio's packet-trace interface, in SPI mode at 6.5 MHz (1.6 and 3.2 MHz also clean), outputs the
received bytes of the infinite frame with its own clock. Its clock and data (frame-controller signals
DCLK and DOUT) are routed by the chip's signal-routing system to the two port-A pins that carry the
direct-mode clock and data; the trace's own pins exist only on other ports. The processor drains the
receive FIFO and discards it. This receive output adds about 20 µs and is the lowest-latency receive
path for 4-GFSK on this radio; it is within 0.8 dB of the FIFO receive path.

### 6. Shaping verified on every transmit path

Method: the receiving radio sweeps across the transmitter's channel (25 kHz steps, a 40-52 kHz
receive filter, peak hold over 16 RSSI reads per step, 50-64 dB of range), once for each transmit
path and once for the packet modulator sending a PN9 stream in the same PHY. The control is the same
stream with the modulator's shaping field cleared during transmit. The transmitter's shaping and
modulation-index registers are also read while it transmits.

| Transmit path | PHY | Width at -20 / -30 / -40 dB (MHz) | Shaped? |
|---|---|---|---|
| packet modulator (reference) | 2-GFSK 500 kb/s | 0.625 / 1.025 / 1.175 (mean) | yes |
| shaping field cleared (control) | 2-GFSK 500 kb/s | 1.075 / 1.325 / 2.225 | no |
| synchronous direct, data from the pin | 2-GFSK 500 kb/s | 0.625 / 1.05 / 1.225 | yes |
| synchronous direct, data through the signal-routing system | 2-GFSK 500 kb/s | 0.625 / 1.025 / 1.2 | yes |
| packet / direct pin / direct routed | 2-GFSK 1 Mb/s | 1.225 / 2.025 / 2.375; 1.25 / 2.025 / 2.4; 1.225 / 1.925 / 2.375 | yes |
| shaping field cleared | 2-GFSK 1 Mb/s | 2.1 / 2.575 / 4.4 | no |
| packet / per-symbol map writes / sample table | 4-GFSK 1 Mb/s | 1.1 / 1.4 / 1.85; 1.125 / 1.425 / 2.025; 1.125 / 1.4 / 1.925 | yes |
| shaping field cleared | 4-GFSK 1 Mb/s | 1.625 / 2.2 / 3.85 | no |
| packet / per-symbol / sample table | 4-GFSK 2 Mb/s | 1.375 / 2.15 / 2.525; 1.375 / 2.125 / 2.5; 1.35 / 2.1 / 2.425 | yes |
| packet / per-symbol / sample table | 4-GFSK 1 Mb/s, h 0.25 BT 0.5 | 0.725 / 1.075 / 1.3; 0.725 / 1.075 / 1.35; 0.725 / 1.05 / 1.3 | yes |

Every path in use is within one sweep step of the packet modulator. Unshaped, the -40 dB width
roughly doubles (an upper bound of the shaping's effect, since clearing the field also changes the
deviation scale). The registers read during transmit hold the PHY's values in every mode; the
per-symbol writes carry the PHY's shaping field unchanged. The sample-table path is shaped by its
table, as the vendor states the mode applies none. A published claim that routing the data input
through the signal-routing system bypasses the Gaussian filter did not hold for transmit on this
radio. Asynchronous direct transmit (not used) was not measured.

### 7. A narrow four-level PHY for three audio channels per megahertz

Two stereo mixes (4 audio channels) per carrier in a 1.33 MHz budget is 3 channels per MHz. Against
the ETSI EN 300 422-1 mask (-40 dB at ±B/2, -60 dB at ±B), modelled with an ideal Gaussian M-FSK
modulator, 100 kHz bins and peak hold, the 1 Mb/s PHY at h 0.33 BT 1.0 needs a declared B of
2.10 MHz; h 0.25 BT 0.5 needs 1.30 MHz, h 0.25 BT 0.4 and h 0.20 BT 0.5 1.20 MHz.

Generated by the vendor tool, h 0.25 BT 0.5 has a deviation of 62.5 kHz (63.7 kHz actual), a 16-tap
filter, a demodulator frequency gain of 8 and an 894 kHz receive (acquisition) bandwidth; BT 0.4 switches to an
asymmetric 22-tap filter. As generated they had an error floor (1.3e-6 for h 0.25 BT 0.5, 1.1e-5 for
BT 0.4, 7.7e-7 for h 0.20, at -66 dBm). The soft output showed inter-symbol interference: with PN9 the
outer levels collapsed (outer to inner ratio 2.1-2.5 instead of 3) while held levels sat in place.
Other frequency gains (6, 7) and inter-symbol-interference compensation settings (8-15) changed
nothing beyond the spread. A wider receive filter did: at 1.2 MHz, h 0.25 BT 0.5 ran 0 errors in
30 Mbit at -66 dBm, and 60 s runs on every transmit path left 0.5-2.5e-7. With channels 1.33 MHz
apart, 1.2-1.3 MHz is taken as the widest usable filter (adjacent-channel rejection unmeasured).

Knees at 1e-5 / 1e-4 / 1e-3 (dBm, relative; FIFO transmit, trace receive) against receive filter:

| PHY | 1.0 MHz | 1.1 MHz | 1.2 MHz | 1.3 MHz |
|---|---|---|---|---|
| h 0.25 BT 0.5 | - / -88.5 / -91.9 | -85.0 / -88.8 / -92.0 | -85.9 / -88.8 / -91.8 | -85.7 / -89.3 / -92.1 |
| h 0.25 BT 0.4 | - | - / -86.5 / -90.4 | - / -85.9 / -90.7 | - / -87.4 / -90.9 |
| h 0.20 BT 0.5 | - / -85.6 / -89.4 | - | - / -86.1 / -89.4 | - |

The same session's h 0.33 BT 1.0 PHY: -90.0 / -92.5 / -95.6. The narrow mask costs about 3.5 dB at
1e-4 for h 0.25 BT 0.5 and about 6 dB for BT 0.4 and h 0.20, which also keep a floor near 1e-5 at
-83 dBm. With per-symbol transmit: -86.8 / -89.9 / -92.7 against FIFO transmit -85.8 / -89.6 / -92.4.
The per-symbol writes work unchanged on the narrow PHYs (same error rates as FIFO transmit at every
delay tried, except BT 0.4 at the shortest delay); the sample table works on BT 0.5 as is and on
BT 0.4 with all taps and the scale above.

Occupied bandwidth measured with the receiver sweep (peak hold, 50 kHz steps, 100 kHz receive
filter, 52-55 dB of range), as the smallest B whose mask the curve meets where the mask lies above
the sweep floor: h 0.25 BT 0.5 1.30 MHz (model 1.30), BT 0.4 1.20 (1.20), h 0.20 1.10 (1.20), the
2 Mb/s PHY at h 0.215 BT 0.7 2.45 (2.45, against a 2.67 MHz budget for 8 channels), and the
h 0.33 BT 1.0 PHY 1.80 (2.05-2.10). The model built from the chip's quantized taps gives the same B
as the ideal Gaussian. The -60 dB part of the mask is below the sweep's floor and still needs a
spectrum analyser; h 0.25 BT 0.5 has no margin against 1.33 MHz.

### 8. Watchdog transmit stop

Every transmit start arms the processor's hardware watchdog with a period of 257 cycles of its
32.768 kHz low-frequency oscillator (about 7.8 ms). The main loop, the serial wait loop and long
loops feed it; it is disarmed 200 ms after transmission ends. Inside the interrupt that feeds the
transmitter run the window's time limit and an overrun stop (a refill that takes longer than 80 % of
the buffer interval ends the transmission). Long set-up steps (building the sample table and
prefilling, which took longer than 7.8 ms at 78 MHz) feed the watchdog themselves.

Measured: the transmitter sends CW; the receiving radio raises a pin while its RSSI is above
-80 dBm; the transmitter feeds the watchdog, raises a marker pin about 1 µs later and spins with
interrupts off. From marker to carrier gone: **7.95-7.98 ms (n = 8)**. The first version, on the
1 kHz oscillator with 9 cycles, measured 9.79-12.48 ms (n = 5, four of five over a 10 ms
requirement), which is why the faster oscillator is used. During sample-table tests the watchdog
reset the processor whenever an interrupt refill could not keep up, about 0.2 s into the window, and
no transmission outlived its window afterwards.

Observed and not covered: twice a debugger read of an unclocked peripheral's registers during
transmit stopped the processor without a watchdog reset. The carrier was off when checked 15-19 s
later, most likely because the radio ran out of samples (inference). A stalled bus access may not
trip a watchdog the way a stalled loop does, and is to be tested before relying on it. The
requirement is arranged as: carrier off within 10 ms of the firmware stalling or the host stopping;
the host-stop half needs a keep-alive from the host (the direction line or the clock pausing), not
built. A transmit-frequency floor that no build setting lowers is also checked at every transmit
start (measured: a carrier below a raised floor was refused) and is arranged to be checked at every
restart (not exercised).

### 9. Latency and sensitivity of every path (summary, measured)

| Path (transmit + receive) | 1 Mb/s | 2 Mb/s | Notes |
|---|---|---|---|
| 2-GFSK synchronous direct, both ends | 9.0-9.1 µs | 6.7 µs | host pin to host pin; receiver outside the vendor tool's range |
| 2-GFSK direct transmit, asynchronous receive + host PLL | - | 5.3 µs | |
| 2-GFSK direct transmit (one header) + trace | 18.9 µs | 10.5 µs | |
| 4-GFSK per-symbol map writes + trace | 21.4-23.2 µs | 11.3 µs | from the word in the register |
| 4-GFSK per-symbol + FIFO receive | 39-60 µs | 36.7 µs | from the word in the register |
| 4-GFSK host-fed per-symbol + trace / FIFO | 42.8 / 64.0 µs | 33.5 / 53.3 µs | host pin to host pin |
| 4-GFSK sample table (64 words) + trace | 52 µs | at least 8.5 µs | buffer written to output |
| Bridge transmit + trace, 4-GFSK / 2-GFSK | 74.9 / 68.6 µs | 48.2 / 40.2 µs | host pin to host pin |
| Polled FIFO transmit + trace, 4-GFSK | 106.3 µs | 88.5 µs | |
| Bridge both ends, 4-GFSK / 2-GFSK | 136.1 / 127.7 µs | 107.2 / 115.3 µs | |
| Back-to-back packets with CRC, 4-GFSK (reference only) | 1291-1967 µs | 1153-1837 µs | step method |

Knees (dBm, relative, one receiver): every continuous 4-GFSK transmit path (per-symbol, host-fed,
sample table, bridge, polled FIFO) is within about 1 dB of FIFO transmit into the same receiver at
1e-4 and 1e-3; trace and FIFO receive are within 0.8 dB of each other; and the FIFO
stream is 2.7-3.3 dB more sensitive than packet mode on the same receiver. Against a 333 µs audio
block, the per-symbol 4-GFSK paths add about 0.01-0.06 ms of radio latency, where back-to-back packets
add 1.15-1.97 ms. The packet rows are a latency reference; a per-block CRC is not part of this method.

## Variants and alternative embodiments

- **Radios.** In other embodiments any transceiver whose modulator applies a programmable symbol
  map or level table to a direct or raw input: EFR32 Series 1 and 2 (FG23, FG28, ZG28, FG25 and
  others), TI CC1xxx/CC13xx, Semtech, Analog Devices, Nordic or other parts; sub-GHz or 2.4 GHz.
- **Levels.** 4-FSK, 4-GFSK, 8-FSK or 16-FSK (a map field rewritten per symbol where the direct input
  gives fewer bits than a symbol needs; with one direct bit and a map field, the map supplies the
  other bits, as in the two-pin variant); any map permutation set that covers every level; writes of
  a whole control word, of the map field through set/clear register aliases, or of a deviation or
  frequency-offset register; the data input held at 0 or 1, or carrying one bit while the map
  carries the rest.
- **Write timing.** A timer restarted by the clock's rising or falling edge; a delay of 0.05-1 symbol
  in 1-100 timer steps of 5-50 ns; a compare event triggering DMA, a peripheral-to-peripheral event
  write, or a hardware sequencer; the delay found at start-up by a sweep against a known pattern
  (with a loop-back receiver or the far receiver's report), stored per part, or fixed; a delay by
  repeated writes or dummy DMA transfers where the window is wider than one transfer.
- **Feeding the ring.** Sequences generated on the radio's processor; host data on SPI, I2S/TDM,
  UART, quad-SPI or a parallel bus, k bits per symbol, clocked by the radio's symbol clock, by a
  clock locked to it, or by the host with flow control; the host sending one ready-made register
  word per symbol so that DMA alone moves data (16 times the link rate at 2 bits per symbol); a lead
  of 2-64 symbols; rings of 16-4096 symbols.
- **Sample table.** Tables indexed by 2-5 symbols (4^n entries for 4-level), 4-16 samples per symbol,
  computed from the PHY's taps or from an ideal Gaussian of any BT 0.3-1.0; the deviation scale raised
  by the exponent, by the mantissa, or by a separate gain; buffers of 16-1024 words refilled by an
  interrupt, the main loop or DMA from the table.
- **Bridge.** A clock excess of 50 ppm to 100 % over the air rate, from a DPLL, a fractional divider,
  or the crystal divided; pauses at byte, word or chunk boundaries; chunks of 1-64 bytes and targets
  of 2-256 bytes; DMA-only transfer where the radio FIFO is a DMA target; the radio side as clock
  master (as measured) or a host clock with flow control; idle-byte insertion before an imminent
  underflow as a last resort, counted.
- **Receive output.** Trace or debug output on any pins at 1-20 MHz, or the FIFO over SPI, with
  about one byte of playout buffer at the host for a fixed latency.
- **Narrow PHY.** h 0.18-0.30 and BT 0.3-0.6 for 4-level at 0.5-2 Mb/s; receive filters from the
  generated value up to the channel spacing; other masks and budgets (2-4 audio channels per MHz,
  other carrier widths).
- **Shaping check.** An RSSI sweep, a spectrum analyser or a loop-back capture, per PHY and path.
- **Watchdog.** Periods of 1-50 ms from any independent oscillator; a window watchdog; a hardware
  timer that keys the power amplifier off; a host keep-alive (a toggling line, the clock pausing,
  or the direction line) as a second stop; armed per transmission or always while a transmit path is
  enabled.
- **Alternatives not used.** Back-to-back packets with a per-packet CRC (measured only as a latency
  reference); a polled processor loop for per-symbol writes (measured: misses the clock or leaves an
  error floor).

## Keywords

4-GFSK; multi-level FSK; direct mode; synchronous direct transmit; symbol map; MAPFSK; per-symbol
register write; hardware timer; DMA request; bit clock; DCLK; signal routing; PRS; MFM; sample-stream
transmit; Gaussian shaping table; modulation index exponent; infinite-length packet; FIFO bridge;
gated clock; DPLL; phase lock; EUSART; packet trace interface; PTI; occupied bandwidth; EN 300 422-1
mask; three channels per MHz; receive filter bandwidth; inter-symbol interference; watchdog; transmit
stop; EFR32ZG28; EFR32FG23; per-bit latency; PN9; wireless in-ear monitor; low-latency audio link
