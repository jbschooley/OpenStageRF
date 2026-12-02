---
title: "Continuous low-latency audio stream through a transceiver's direct mode or an infinite-length FIFO stream: in-band framed fixed blocks, no packet headers or gaps, a host deframer clocked by the radio, and host clock recovery for asynchronous demodulator output (second version)"
author: "Anonymous"
date: "2026-10-16"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

**Revision note.** This is the second version of a disclosure whose first version was published
on 2026-10-11 under the title "Continuous low-latency audio stream through a transceiver's
synchronous direct mode: in-band framed fixed blocks, no packet headers or gaps, and a host deframer
clocked by the transceiver". Both versions are disclosed; the first remains prior art for what it
describes. The first version described an EFR32-family embodiment as designed but not yet run.
Changes in this version, all from bench measurements on EFR32ZG28 radios (the same sub-GHz radio as
the EFR32FG23) made on 2026-10-14 and 2026-10-15: (1) 2-GFSK at 1 and 2 Mb/s in synchronous direct
mode, with the receiver settings that made it work (the demodulator's input sample rate held at
6.5 MHz, oversampling ratios of 6.5 and 3.25 below the vendor tool's floor, a lowered clock-recovery
gain, and the demodulator's phase-source select set to 0 instead of the tool's 1); (2) 2-GFSK at
2 Mb/s also carried as the demodulator's asynchronous output with the bit clock recovered in the
host by a small digital phase-locked loop; (3) 4-GFSK at 1 and 2 Mb/s, which has no direct-mode path
on this radio, carried as one never-ending packet (infinite-length frame) streamed through the
radio's FIFOs over the same two host lines, with the frame controller's trace output as a hardware
receive output for every mode; (4) direct-mode transmit with one header into that receiver; (5) a
per-bit latency table and a sensitivity table comparing all paths with packet mode; (6) how the
frequency-correction loop was handled on this radio. The Si4463 results are unchanged; the
packet-handler alternative embodiment, the Si4463 packet-mode transmit-ramp register fix and some
variant ranges are given in full only in the first version. The later radio results (four-level
direct transmit by per-symbol symbol-map writes, shaped sample-table transmit, a gated-clock FIFO
bridge, a narrow four-level PHY, a shaping check per path and a watchdog transmit stop) are in a
companion disclosure published with this one, "Four-level FSK direct transmit on a transceiver that
has none, by rewriting its symbol-map register once per symbol".

## Field

Digital wireless audio links, in particular in-ear monitor and similar one-way links in which a
transmitter sends one or more audio mixes to body-worn receivers with a latency of a few
milliseconds. More specifically: carrying a never-ending, fixed-rate bit stream through an
integrated transceiver, either in its direct (transparent) data mode or as one infinite packet
drained continuously, with all framing in band, and moving that stream between the radio and a host
processor on lines clocked by the radio.

## Background and problem

Integrated sub-GHz transceivers are built around packets: a preamble, a sync word and a
length-counted payload through a small FIFO. Every packet costs a preamble and sync word (4-GFSK on
one such chip needs a 40-48 symbol preamble), a turnaround and a FIFO refill, and the receiver
buffers at least a packet. Length counters are bounded (on the Si4463, five chained fields of 8191
bytes, about 330 ms at 996 kb/s, and its "infinite length" bit did not stop the receiver dropping
the stream after that), and back-to-back packets on the EFR32 family leave a gap for the
power-amplifier ramp (vendor documentation).

Many transceivers also offer a **synchronous direct mode**: in transmit the chip outputs a bit clock
and samples the host's data pin; in receive it puts its bit decisions and a recovered clock on pins.
A continuous stream of fixed blocks through it avoids every per-packet cost, but needs a receive path
that delivers correct bits indefinitely without a training preamble, and a host that finds block
boundaries and stays in step with a clock it does not own. On the Si4463 raw 4-GFSK direct receive
first matched the chip's PN9 sequence only 67-78 % of the time (50 % is noise) while the packet
handler was error-free; the cause was the automatic frequency control (AFC) feeding the synthesiser.
On the EFR32 Series 2 sub-GHz radio the vendor documents direct receive for 2-level modulation only,
its tool generates no direct-mode receiver above about 0.8 Mb/s, its fast 2-GFSK demodulator gives no
receive bit clock, and no usable direct-mode output was found for its 4-GFSK demodulators.

## Summary

The transmitter sends a never-ending bit stream: a back-to-back sequence of fixed blocks (330 bits,
3000 a second in the embodiment), each carrying its own sync word and a sequence ("period") field in
band, then its payload and a few guard bits. There are no packet headers and no gaps: every period
carries audio, and control messages ride inside the blocks.

The stream enters and leaves the radio by one of three paths, chosen per modulation and radio:

1. **Synchronous direct mode.** The radio clocks bits in from, and out to, the host on a data line
   and a clock line. On the Si4463 (4-GFSK, about 1 Mb/s) raw receive became bit-exact once the
   AFC's feedback to the synthesiser was disabled. On the EFR32ZG28 (2-GFSK) it became bit-exact at
   1 Mb/s (0 errors in 65 Mbit) and 2 Mb/s (0 in 80 Mbit) with the demodulator's input rate held at
   6.5 MHz, its oversampling ratio below the vendor tool's floor, a lower clock-recovery gain and one
   undocumented demodulator bit (phase-source select) cleared. Latency, host pin to host pin through
   both radios: 9.1 µs at 1 Mb/s, 6.7 µs at 2 Mb/s.
2. **Asynchronous direct output plus host clock recovery.** Where a demodulator gives bit decisions
   but no clock (EFR32ZG28 fast 2-GFSK demodulator), a bang-bang digital PLL in the host's
   programmable I/O (26 instructions) re-times the data: 0 errors in 120 Mbit at 2 Mb/s; 5.3 µs.
3. **Infinite-length FIFO stream.** Where there is no direct-mode receive path (EFR32ZG28, 4-GFSK
   at 1 and 2 Mb/s), the radio sends one packet with no length limit and no CRC: one preamble and sync word at
   the start, then the stream for as long as the link runs. A small processor beside the radio keeps
   the transmit FIFO a few bytes full and empties the receive FIFO a few bytes at a time over SPI on
   the same two host lines, the radio side clocking; or the frame controller's trace output carries
   the received bytes to those lines with no processor in the path. Bit-exact or nearly (0-6 isolated
   errors in 65-70 Mbit); 89-134 µs; and 2.7-3.3 dB more sensitive than packet mode on the same
   receiver, against 1.15-1.97 ms latency for back-to-back packets. For 2-GFSK the transmitter can
   instead use direct mode, sending one preamble and sync word itself (10.5-18.9 µs).

In every path a host port counts the radio's clock edges, and a software deframer finds, confirms
and tracks block boundaries and recovers the absolute period.

## General form of the method

1. Choose a fixed block length in bits and a bit rate such that the number of blocks per second
   that carry audio equals the audio sample rate divided by the samples per block.
2. Format each block as: a sync word, a short field identifying the block's position in an
   absolute block count (the period), the payload, and optional guard bits that give the receiver's
   clock recovery a transition before the next sync word.
3. Hand the block stream to the transmitting radio back to back, with no packet headers, preambles
   or idle gaps between blocks, by one of: (a) a continuous direct transmit mode in which the radio
   supplies the bit clock and samples a data input; (b) one packet of unbounded length whose transmit
   FIFO is topped up whenever its fill falls below a small target, the radio side clocking the bytes
   in from the host.
4. Pace the transmitter's block production by the radio's clock (back-pressure on a short transmit
   buffer), so the audio source and the air run at one rate.
5. Receive by one of: (a) continuous direct receive with the radio's recovered bit clock on a pin;
   (b) continuous direct receive of bit decisions without a clock, re-timed by a clock-recovery loop
   in the host; (c) one packet of unbounded length, whose receive FIFO is emptied in small chunks to
   the host as soon as each chunk is complete, the radio side clocking the bytes out. In (a) and (b),
   disable, decouple or retune any adaptive loop whose behaviour corrupts raw decisions (for example
   frequency-correction feedback to the synthesiser), and keep the demodulator inside the operating
   region where it decides correctly without a packet preamble (for example its input sample rate,
   oversampling ratio, clock-recovery gain and phase source). In (c), the receive bytes may instead
   leave the radio through its frame controller's trace output, with no processor in the path.
6. Capture the receiver's bits with a host interface that counts the radio's clock edges (or the
   host's recovered clock), into a memory ring by DMA.
7. Find block boundaries in software by searching for the sync word, confirm a candidate by a second
   sync word exactly one block later, then read blocks at the known spacing, accepting a sync word
   with a small number of bit errors, re-aligning within a small bit window when the sync word moves,
   and remembering the grid across a short loss.
8. Recover the absolute period from the per-block field over several blocks, then predict it and
   re-verify it, and deliver each block with its period to the audio transport.

**Each of the following is also disclosed on its own and in any combination:**

- Carrying a continuous audio stream with no packet headers or gaps through a transceiver's
  direct mode, with all block framing (sync word and period) in band.
- Carrying the same stream as one infinite-length packet through the radio's FIFOs, with the
  transmit FIFO held at a few bytes and the receive FIFO emptied in chunks of a few bytes, so that
  the FIFOs add only tens of microseconds, and with no CRC on the infinite packet.
- Moving FIFO bytes between the radio's processor and the host on the same two lines (data and a
  clock driven by the radio side) that carry direct-mode data and clock, so the host's bit port and
  deframer serve both paths unchanged.
- Recovering the bit clock of a demodulator's asynchronous output in the host with a bang-bang
  digital PLL that samples mid-bit and moves the next sample by one fixed step per edge seen early
  or late in a window around the expected bit boundary, ignoring edges outside it.
- Running a demodulator below its vendor tool's minimum oversampling ratio (and at a lower input
  sample rate) so that it gives a synchronous direct-mode bit clock at a higher bit rate than the tool
  generates, with its clock-recovery gain lowered and its clock recovery's phase-source select changed
  from the tool's value.
- Using a radio's packet trace (debug) output, routed to general pins, as the hardware receive data
  path of an infinite-length packet, for any modulation including 4-GFSK.
- Direct-mode transmit with the preamble and sync word sent once by the host, into an infinite-length
  packet receiver.
- Disabling a transceiver's AFC feedback to its synthesiser (keeping or discarding the estimate) to
  make raw multi-level direct-mode receive bit-exact.
- As in the first version: a bit rate giving exactly the audio block rate; an absolute block counter spread over several blocks' short header
  fields and confirmed over agreeing cycles; a host bit port that counts the radio's clock edges; a
  deframer with sync confirmation, error tolerance, slip window and grid memory; a transmit buffer a
  few words long with one oscillator for audio and radio; a radio module with its own firmware that
  passes the stream to the host on dedicated lines.
- Measuring a stream path's latency per bit by aligning transmitted and received PN9 sequences on
  pins.

## Detailed description (one embodiment)

### Overview

| Item | Si4463 (built, measured) | EFR32ZG28 bench (measured); EFR32FG23 module (arranged) |
|---|---|---|
| Radio | Si4463 rev C2, module without PA or RF switch | EFR32ZG28 on two development boards; FG23 on a radio module with its own firmware on the vendor radio library |
| Modes and paths | 4-GFSK about 1 Mb/s, synchronous direct mode | 2-GFSK 1 and 2 Mb/s: synchronous direct (or asynchronous + host PLL at 2 Mb/s); every mode, 4-GFSK 1 and 2 Mb/s included: infinite-length FIFO stream, with SPI or trace-output receive |
| Host lines | data (TX_DATA in or RX_DATA out) and bit clock (an output of the chip) | data and clock: direct-mode DIN/DOUT and DCLK, SPI data and SCLK driven by the radio side, or trace data and clock |
| Block | 330 bits = 16 sync + 8 header + 304 payload + 2 guard | same (arranged; the bench used PN9) |
| Audio | 3000 blocks/s = 48 kHz at 16 samples per channel per block (333 µs) | same |
| Host | i.MX RT (FlexIO) or RP2350 (PIO) transmitter; RP2350 (PIO + DMA) receiver | RP2350 PIO on both ends on the bench |

The ZG28 results are measured on development boards matched for 868/915 MHz, about 15 cm apart, at
486 and 497 MHz, with levels on the receiving board's own RSSI scale (relative only). That they hold
on the FG23 module, over temperature and across parts is unverified. The product band is
470-608 MHz.

### In-band block framing

```
| sync word 16 | header 8 | payload 38 bytes (304 bits) | guard 2 |   = 330 bits
```

- **Sync word** 0x2DD4, MSB first.
- **Header byte** carries the block's absolute 32-bit period without spending 32 bits: high nibble =
  `period & 0xF` (the phase), low nibble = nibble number `period & 7` of the period's 8-block base
  `period & !7`:

  ```
  header_byte(p) = ((p & 0xF) << 4) | (((p & !7) >> (4 * (p & 7))) & 0xF)
  ```

  Over eight consecutive blocks the receiver collects all eight nibbles of the base (2.7 ms) and knows
  the absolute period.
- **Guard**: an alternating 1010... pattern, a transition for the receiver's clock recovery before
  every sync word. An even bit count keeps every block a whole number of 4-GFSK symbols.
- The payload is the audio transport's block; it is scrambled by the transport, so it looks random
  to the modem. Its content is not part of this disclosure.

**Rate.** With no non-audio periods, `bit_rate = 330 * 3000 = 990 000 b/s` (495 000 sym/s in
4-GFSK). At a nominal 1 Mb/s air rate the remaining 10 kb/s is spare; at 2 Mb/s the same arithmetic
allows 660-bit blocks or two interleaved block streams (not built).

### Transmitter

For each period the transmitter emits `sync | header_byte(p) | payload | guard`. Its bit port is
clocked by the radio; the port's back-pressure paces block production. The transmit ring is kept
short (8 words ahead of the air on the Si4463 path; 4 tested clean): an uncapped ring once ran to
1022 words (32.8 ms) of latency. The source must never run slower than the air: an empty ring makes
the port send a zero word inside a block, and on the FIFO path an empty transmit FIFO ends the
packet. The transmitter's audio master clock and the radio's reference come from one oscillator.

### Path 1a: synchronous direct mode on the Si4463 (AFC feedback off)

The 4-GFSK errors in raw direct receive were traced, by comparing the vendor tool's 2-GFSK "direct
RX with BER mode" configurations with the others, to **AFC feedback to the synthesiser**:
`MODEM_AFC_GAIN` (property 0x202E), bit 15 "ENFBPLL"; the 4-GFSK table has 0x8FFF. The receiver
writes it back with bit 15 cleared (0x0FFF) after loading the table: the AFC estimate is formed but
not applied. PN9 score: 100 % in 27 of 27 captures (about 72 % before), 100 % over ±15 kHz of carrier
offset, 98-99 % at ±30 kHz. GPIO0 carries data and GPIO1 the bit clock in both roles; raw direct
receive needs one start-receive command, and bits must be sampled on the **falling** edge of
RX_DATA_CLK (rising-edge samples never contained the sync word).

### Path 1b: synchronous direct mode on the EFR32ZG28 at 1 and 2 Mb/s, 2-GFSK

**Pins.** The data sheet allows DCLK, DIN and DOUT only on ports A and B (bench: DCLK PA04, DIN/DOUT
PA05, 3.3 V). Direct mode is entered with the radio library's direct-mode configuration and enable
calls, then a normal transmit or receive start.

**Which demodulator gives a receive clock.** Only the one the vendor tool uses for direct mode (the
"BCR", in 2-FSK mode). The fast 2-GFSK demodulator the tool picks at 1-2 Mb/s (TRECS) gave none, nor
did any of 13 modem and frame-controller signals routed to a pin; the 4-GFSK demodulators gave none
either (Path 3).

**The limit is the demodulator's input sample rate.** Against a PN9 stream at a strong level:

| Bit rate | Demodulator input rate | Samples per bit | Result |
|---|---|---|---|
| 500 kb/s, 1 MHz filter | 4.875 MHz | 9.75 | 0 errors in 30 Mbit |
| 500 kb/s, 2 MHz filter | 6.5 MHz | 13 | 0 in 2 Mbit |
| 750 kb/s, 1.5 MHz filter | 6.5 MHz | 8.67 | 0 in 45 Mbit |
| 500 kb/s-1 Mb/s, tool solutions with wider filters | 9.75-13 MHz | 9.75-19.5 | broken: irregular DCLK (200 ns to 140 µs periods), 16-20 % errors |
| 1 Mb/s, tool floor lowered | 6.5 MHz | 6.5 | works (below) |
| 1 Mb/s | 4.33 MHz | 4.33 | 7 % errors |

It works at an input rate of 6.5 MHz or less and fails from 9.75 MHz, whatever the bit rate; the
tool's minimum of 8 samples per symbol stops its own direct-mode receivers near 0.81 Mb/s.

**The settings that work.** The tool's minimum oversampling ratio was lowered for these receivers
only, so it built consistent solutions with the demodulator at 6.5 MHz: at 1 Mb/s ADC 312 MHz, first
decimation 3, second decimation 2, oversampling ratio 6.5; at 2 Mb/s oversampling ratio 3.25. Two
changes to the generated registers were then needed:

- **Clock-recovery gain** (`MODEM.BCRCTRL1.CRGAIN`): the tool's 1260 left 3e-6 to 5e-5 errors with
  occasional slips at 1 Mb/s; 315, 630 and 160 each gave 0 errors in 4-10 Mbit, and 315 is used.
- **Phase-source select** (`MODEM.BCRDEMODCTRL.PHSRCSEL`, bit 31 of the demodulator control word at
  0xB8014338): the tool writes 1 for every direct-mode receiver it generates; 0 is used. At 2 Mb/s
  this single bit took the receiver from 12 % errors (with a correct 2.000 MHz clock) to 0 errors in
  80 Mbit; tested alone, neither of two other changes tried with it (a spike-removal bit, and the
  AGC's lock-on-signal mode) fixed anything. It held at deviations of 450, 500 and 600 kHz. At 1 Mb/s
  it removed a burst-error pedestal: BER 1e-5 at -89.2 instead of -84.8 dBm (relative), the 1e-4
  point moving 0.3 dB. The bit is undocumented; from its place among the demodulator's slicer and
  detector selects it most likely chooses the phase source of the clock recovery (unverified).

The receive DCLK then runs at the bit rate on average but in whole demodulator samples (153.8 ns):
920/1080 ns periods at 1 Mb/s (sd 77 ns), 453-467/613-627 ns at 2 Mb/s (sd 67 ns). DOUT changes
0.4-0.6 of a period after the rising edge at 1 Mb/s. The host therefore counts DCLK edges and never
assumes a fixed period. Transmitter deviations used: ±500 kHz (h 1.0) at 1 Mb/s and ±450 kHz
(h 0.44) at 2 Mb/s, above the data sheet's 308 kHz cap; at 1 Mb/s h 0.7 and h 0.5 (inside the cap)
also ran 0 errors in 60 Mbit, about 1.4-2.1 dB less sensitive at 1e-4. The AGC stayed at one gain index from
-89 to -67 dBm in direct receive, and locking or fixing it changed nothing measurable.

### Path 2: asynchronous direct output plus host clock recovery (EFR32ZG28, 2 Mb/s, 2-GFSK)

An alternative at 2 Mb/s uses the fast demodulator, which gives no receive clock. Its
**asynchronous** DOUT (direct receive in asynchronous mode, which the vendor tool does
not generate for this demodulator but which worked) carries the right bits at 1 and 2 Mb/s, but its
edges are not clean bit timing: against the transmitter's DCLK they spread over about half a bit (sd
0.14-0.17 bit, extremes ±0.45 bit). A recovery that snaps to every edge slipped and added 0.1-0.3 %
extra bits. The host instead runs a bang-bang digital PLL on its programmable I/O:

```
state machine clock = 34 cycles per nominal bit
t = 0             sample DOUT (shift into the receive word)
t = 1..8          ignore edges
t = 9..17         early window   (expected bit boundary at t = 17)
t = 18..27        late window
next sample at    t = 33 if an edge was seen in the early window
                  t = 35 if in the late window
                  t = 34 if no edge was seen
```

Edges are detected against the pin's level at the sample; every program path has a fixed length,
so the sample moves by exactly ±1 cycle (±1/34 bit) per edge and free-runs between edges.
Measured: with ±2 cycles per edge, 1.1e-5 errors at 2 Mb/s; with ±1 cycle per edge, **0 errors
in 20 Mbit, then 0 in 120 Mbit (60 s), no slips**, received count equal to sent count. At 1 Mb/s the same loop left 4-5e-6 errors. It is 2.5 dB less sensitive than
Path 1b at 2 Mb/s (table below). The loop adds about half a bit plus the I/O FIFO, because it samples
mid-bit.

### Path 3: infinite-length FIFO stream (EFR32ZG28; every mode, needed for 4-GFSK)

**Why it is needed.** On this radio 4-GFSK has no documented direct-mode path. In transmit, DCLK runs
at the symbol rate and DIN selects only one bit of the symbol, the other held at 0 (two of the four
levels appear, chosen by the symbol-map field; rewriting that field once per symbol gives all four,
see the companion disclosure). In receive the demodulator puts one bit per symbol on DOUT and gives no clock, with every
4-GFSK demodulator, with the direct-mode receiver forced into 4-GFSK mode, and with the demodulator
selection forced past the tool's checks; no other routable signal carries the second bit.

**Arrangement.** Both radios use the packet handler with the frame length set to **0 (infinite)**,
FIFO mode for transmit and receive data, no CRC, and the PHY's preamble (40 bits) and sync word
(16 bits, 0xF68D) once at the start. The radio's processor moves the bytes between its FIFOs and the
host with its synchronous serial unit as **SPI master**, mode 0, LSB first, SCLK on the pin that is
DCLK in direct mode and data on the pin that is DIN/DOUT, so the host's bit port is the same edge-
counting port as in Path 1, fed by bursts of SCLK. The processor polls:

```
transmit (before start: fill the FIFO to TARGET, then start the infinite packet):
  loop: fill = FIFO bytes not yet sent
        if fill < TARGET: clock CHUNK bytes in from the host over SPI; write them to the TX FIFO
receive (start the infinite packet receive):
  loop: n = bytes available in the RX FIFO
        if n >= CHUNK: read the whole chunks available; clock them out to the host over SPI
```

| Mode | SPI clock | TX TARGET / CHUNK | RX CHUNK | TX FIFO fill seen | RX FIFO max seen |
|---|---|---|---|---|---|
| 4-GFSK 1 Mb/s (h 0.33, frequency gain 5) | 6.5 MHz | 8 / 4 bytes | 4 bytes | 6-10 bytes | 4 bytes |
| 4-GFSK 2 Mb/s (h 0.215, BT 0.7) | 9.75 MHz | 16 / 8 bytes | 8 bytes | 14-22 bytes | 8-9 bytes |

Smaller transmit targets (4 or 8 bytes) let the FIFO run empty at once and the stream stopped; at
1 Mb/s TARGET 4 / CHUNK 2 / RX 2 stayed bit-exact but the receive FIFO backed up to 413 bytes and the
latency grew to 0.16-1.78 ms. Most of the FIFO path's latency is the transmit side (about 85 µs at
1 Mb/s, from comparing direct and FIFO transmit into the same receiver); an interrupt- and DMA-driven
feeder built since cut FIFO transmit + trace receive to 74.9 / 48.2 µs (companion disclosure). Starting DMA from the
receive FIFO without the processor is not possible with the public register information; the
hardware receive output below takes its place.

**Hardware receive output (frame-controller trace).** The radio's packet trace interface, in SPI
mode, is enabled at 6.5 MHz and its clock and data (frame-controller signals DCLK and DOUT) are
routed by the chip's signal-routing system (PRS) to the two host lines on port A, while the processor
drains the FIFO and discards it. The trace's own pins exist only on ports C and D, and they need
their GPIO mode set by hand (the library routes them but leaves the mode), which is why a first
attempt saw nothing. The lines then carry the received bytes of the infinite frame, in bursts at the
trace rate, with no headers in the stream; 1.6 and 3.2 MHz also ran clean. It works for every mode,
4-GFSK included, ran 65 s frames without a gap, and its sensitivity is within 0.8 dB of the FIFO
path.

**Hybrid for 2-GFSK.** The transmitter runs synchronous direct mode and the host sends, once, a
header bit pattern (80 alternating preamble bits and the 16-bit sync, preceded by zeros so nothing
earlier looks like a preamble), then the stream; the receiver runs the infinite-length packet receive
and outputs through the trace output or the FIFO. Sync is detected 7.1 µs (1 Mb/s) and 2.9 µs
(2 Mb/s) after the last sync bit enters DIN. Both sync bit orders synced. This removes the transmit
FIFO from the path.

**Fixed latency.** FIFO and trace outputs arrive in byte bursts on a faster clock, so per-bit latency
spreads over about one byte time; a host that wants a fixed latency keeps about one byte of elastic
buffer and plays out at the bit rate.

**Re-acquisition (arranged, not measured).** An infinite packet is acquired once (two weak-signal
runs never synced at all). The transmitter is arranged to embed a preamble-and-sync block in the
stream at a fixed interval, chosen so that its modulated symbols equal the radio's own preamble and
sync symbols, and the receiver's host to restart receive (abort, then start receive) when its
deframer loses lock for a set number of blocks; the restart then completes at the next embedded
header, as in the packet-handler embodiment below. The vendor documents a minimum radio state
transition of about 100 µs, to which preamble and sync detection add.

### Measured streams and sensitivity (EFR32ZG28, 497 MHz)

Bit-exact runs at about -67 dBm (relative) and the receive level at which each path reaches a bit
error rate of 1e-5 / 1e-4 / 1e-3, on one receiving board's RSSI scale calibrated with a CW carrier
(relative levels; absolute unknown). Streams are scored by PN9-check failures / 3; packets by payload
bit errors over frames that synced (optimistic near the knee). Paths were run interleaved at each
step; single points varied up to 20x from interference bursts.

| Mode | Receive path | Long run | 1e-5 / 1e-4 / 1e-3 (dBm, relative) |
|---|---|---|---|
| 2-GFSK 1 Mb/s | synchronous direct (Path 1b) | 0 / 65 Mbit | -89.2 / -90.4 / -92.2 |
| 2-GFSK 1 Mb/s | FIFO stream | 0 / 65 Mbit | -93.8 / -95.0 / about -96.5 |
| 2-GFSK 1 Mb/s | direct TX + trace output | 0 / 65 Mbit | -93.0 / -94.4 / -96.0 |
| 2-GFSK 1 Mb/s | asynchronous + host PLL | 4-5e-6 errors | - / -88.4 / -91.0 |
| 2-GFSK 1 Mb/s | packets (reference) | - | -90.9 / -91.9 / -92.9 |
| 2-GFSK 2 Mb/s | synchronous direct (Path 1b) | 0 / 80 Mbit | -86.6 / -88.2 / -90.1 |
| 2-GFSK 2 Mb/s | FIFO stream | 0 / 70 Mbit | -88.6 / -89.9 / -91.3 |
| 2-GFSK 2 Mb/s | direct TX + trace output | 0 / 70 Mbit | -88.2 / -89.5 / -90.9 |
| 2-GFSK 2 Mb/s | asynchronous + host PLL (Path 2) | 0 / 120 Mbit | -82.5 / -85.7 / -88.3 |
| 2-GFSK 2 Mb/s | packets (reference) | - | -85.6 / -86.6 / -88.8 |
| 4-GFSK 1 Mb/s | FIFO stream | 0 / 65 Mbit | -87.1 / -90.1 / -92.7 |
| 4-GFSK 1 Mb/s | FIFO TX + trace output | 6 errors / 65 Mbit | -86.7 / -89.8 / -92.4 |
| 4-GFSK 1 Mb/s | packets (reference) | - | -84.3 / -87.3 / -90.4 |
| 4-GFSK 2 Mb/s | FIFO stream | 1 error / 70 Mbit | - / -82.9 / -85.4 |
| 4-GFSK 2 Mb/s | FIFO TX + trace output | 4 errors / 70 Mbit | - / -82.1 / -85.0 |
| 4-GFSK 2 Mb/s | packets (reference) | - | - / -80.2 / -83.9 |

At 1e-4 the FIFO stream is 3.1, 3.3, 2.8 and 2.7 dB better than packet mode on the same receiver;
the likely reason is that it acquires once and then tracks (unverified). Synchronous direct mode is
4.6 dB (1 Mb/s) and 1.7 dB (2 Mb/s) behind the FIFO stream. The 4-GFSK 2 Mb/s rows share a floor of
2-4e-5 on this channel in every path; the same receiver was clean at 472-485 MHz.

### Latency of each path (measured)

Per-bit latency from the transmitting host's data pin (the bit the radio takes on its clock edge) to
the receiving host's data pin (the bit on the receiver's DCLK, SPI or trace clock edge), through both
radios and the air, by aligning the PN9 sequences in 4-pin oversamples at 75 MHz over every bit of
three 7 ms captures, 497 MHz. "Step" rows time a 0-to-PN9 step instead, 10 shots.

| Path | Mode | Mean (min-max) µs |
|---|---|---|
| Synchronous direct, both ends | 2-GFSK 1 Mb/s | 9.1 (9.0-9.2) |
| Synchronous direct, both ends | 2-GFSK 2 Mb/s | 6.7 (6.6-6.8) |
| Direct TX, asynchronous RX + host PLL (centre of the agreement plateau) | 2-GFSK 2 Mb/s | 5.3 (5.1-5.5) |
| Direct TX with one header; trace output | 2-GFSK 1 / 2 Mb/s | 18.9 (15.7-22.1) / 10.5 (8.8-13.6) |
| Direct TX with one header; FIFO to SPI in 1-byte chunks | 2-GFSK 1 / 2 Mb/s | 40.4 (30.4-50.8) / 36.8 (26.5-48.7) |
| FIFO TX; trace output | 4-GFSK 1 / 2 Mb/s | 106.3 (94.8-117.8) / 88.5 (76.2-100.6) |
| FIFO stream both ends | 4-GFSK 1 Mb/s | 133.5 (130.5-136.5); 127.8 (109-146) with 1-byte RX chunks |
| FIFO stream both ends | 4-GFSK 2 Mb/s | 120.2 (116.3-123.7) |
| Step: FIFO stream, TX 32/16, RX 16 / TX 16/8, RX 8 / TX 8/4, RX 4 bytes | 4-GFSK 1 Mb/s | 392 / 225 / 125 |
| Step: back-to-back fixed-length packets with CRC, 42 / 84-byte payload | 4-GFSK 1 Mb/s | 1291 / 1967 |
| Step: back-to-back fixed-length packets with CRC, 83 / 166-byte payload | 4-GFSK 2 Mb/s | 1153 / 1837 |

In the packet rows each payload was clocked in while the previous packet was on the air; each packet
carried about 190-220 µs of fixed overhead (preamble, sync, CRC and the radio's transmit start and
ramp), so they carried only 520-1460 kb/s, and they gained no sensitivity over the FIFO stream.
Against a 333 µs audio block, direct mode adds about 0.01 ms, the FIFO stream 0.09-0.13 ms and
packets 1.15-1.97 ms. The packet rows are a reference only: a per-block CRC is not part of this
method.

### Frequency correction (AFC) on each radio

On the Si4463 the AFC's feedback to the synthesiser had to be disabled (Path 1a). On the EFR32ZG28
it made no measurable difference: the 2 Mb/s asynchronous path stayed at 0 errors in 10 Mbit both
with frequency compensation disabled and with the AFC free-running and adjusting the synthesiser, and
its knee moved by less than 0.1 dB. The vendor tool already turns the direct-mode demodulator's own
AFC off (its source cites detector lock-up from LO leakage). The method is therefore to test each
adaptive loop on each radio against a raw PN9 stream and disable, freeze or keep it on that evidence.
Receiver offsets of ±150 and ±400 synthesiser steps changed nothing measurable in 1 Mb/s
synchronous direct receive; the offset tolerance in Hz was not measured.

### FG23 radio module (arranged)

The FG23 is the provisional product radio because the Si4463's synthesiser cannot tune 525-850 MHz,
while the FG23's covers 110-970 MHz except 727-742 MHz (data sheet). A small firmware on the vendor
radio library does set-up, picks the path per link mode, and takes channel, power and RSSI commands
over a control SPI from the host. The two stream lines reach the host through a direction buffer
with a direction line, as in the first version, on port A or B pins, so that they carry DCLK and
DIN/DOUT, the SPI master's SCLK and data, or the trace clock and data. By the bench, the
lowest-latency choices are synchronous direct mode for 2-GFSK, and per-symbol symbol-map transmit
(companion disclosure) with the trace output for 4-GFSK; the FIFO stream gives the best sensitivity
in every mode. Whether the ZG28 results
carry over to the FG23, and over-the-air compatibility with a Si4463 transmitter, are unverified.

### Bit ports clocked by the radio

The radio generates the clock in both directions (DCLK, or SCLK in Path 3); the host counts its
edges.

**RP2350 PIO, transmit** (IN base = clock pin, OUT = data pin; autopull at 32, MSB first):

```
.wrap_target
    wait 0 pin 0      ; clock low
    out pins, 1       ; change data after the falling edge
    wait 1 pin 0      ; the radio samples on the rising edge
.wrap
```

**RP2350 PIO, receive** (IN base = data, clock = next GPIO; both pins must be in the IN group,
because pins beyond the IN count read as 0; autopush at 32, MSB first):

```
.wrap_target
    set y, 3
word:
    set x, 31
bit:
    wait 0 pin 1      ; Si4463: sample on the FALLING edge of RX_DATA_CLK
    in pins, 1        ; (EFR32ZG28 DCLK and SCLK: the rising edge was used; either edge worked on DCLK)
    wait 1 pin 1
    jmp x-- bit
    jmp y-- word
    irq nowait 0      ; every 4 words (~128 µs): wake the reader
.wrap
```

A DMA channel moves words into a **4096-word (16 KB, 131 ms) ring** in endless mode (address wrap,
so the ring is 16 KB aligned); the reader reads the ring in place by comparing the DMA write address
with its own index (a separate copy task had cost about 12 µs per 8 words). The ring fill tells the
host how far it is behind the air. For Path 2 the clock-recovery program above replaces the receive
program and shifts its own samples.

**i.MX RT FlexIO**: a shifter driven by a timer counting the radio clock's **pin edges** (64 per
32-bit word), bit-exact at 1.000 Mb/s in loopback (16 Mbit); a free-running baud timer slipped about
1.4 % of bits and must not be used.

### Receiver deframer and period recovery

From a 64-word ring of port words:

1. **Hunt** bit by bit for the sync word; a **candidate** is confirmed only by a second sync word
   with 0 bit errors exactly one block (330 bits) later; then **locked**.
2. **Locked**: read blocks at the known spacing; a sync word with up to 2 bit errors counts as
   present; a block whose sync failed is still delivered, flagged, with a predicted period; 20
   consecutive misses unlock.
3. **Slip correction**: when the sync word is missing, look within ±32 bits for two perfect sync words
   one block apart and move the grid there (never behind the last delivered block).
4. **Grid memory**: after an unlock the last grid is kept for 3000 blocks (1 s); a sync word a whole
   number of blocks from it (±2 bits) re-locks at once, the period continuing from the elapsed count.
5. **Period tracker**: a period is first reported after two consecutive eight-header cycles agree;
   afterwards a disagreeing cycle replaces the prediction only after three consecutive cycles agree
   on the same offset. Blocks of unknown period are dropped.

The transport's keyed tag rejects any block delivered with a wrong period.

### Robustness of the receive path

Port reads time out (20 ms), because a radio's clock stops without signal (and in Path 3 SCLK runs
only in bursts). If the port is silent or never forms a period, the host re-issues start-receive
about every 100 ms. Nothing in the receive path waits on the radio's command interface: RSSI is
requested in one block and read in the next.

### Measured results (Si4463)

- Raw 4-GFSK direct receive with AFC feedback off: PN9 100 % in 27/27 captures.
- Against the packet-handler embodiment, the receiver's arrival-to-output delay fell from about
  1.2-1.45 ms to about 0.87 ms.
- Full link, transmitter capture to receiver output without converters: 1.89 ± 0.11 ms over 10
  paired runs.

### Bench methods

PN9 scoring: each received bit is checked against the recurrence (x^9 + x^5 + 1),
`bits[i] == bits[i-9] ^ bits[i-5]`; clean scores 100 %, noise 50 %, and one bit error fails 3
checks. Per-bit latency: a logic sampler records both clocks and both data lines; each received bit's
9-bit window identifies a PN9 phase, and its latency is the smallest positive time from the transmit
edge with the same phase (for an asynchronous output, the centre of the lag plateau where the data
agree above 98 %).

## Alternative embodiment for transceivers whose raw receive path is unusable

Given in full in the first version: the Si4463's packet handler used as the 4-level slicer, putting
its own decisions on the direct-mode pins after each header. The transmitter, in direct mode, emits a
header block every 750 periods (preamble and sync as bit pairs, `10` = +3, `00` = -3, in two copies
offset by one bit, after a settle block that can never pass as a block); the receiver's packet span
ends just before the next header and both end-of-packet states return to receive, so the handler
re-arms itself. Result: 99.7 % of blocks decoded, the residual being the two audio-less periods per
750. The EFR32 hybrid of Path 3 is the same idea with one header at the start.

## Variants and alternative embodiments

- **Transceivers.** In other embodiments any transceiver with a direct, transparent or raw-bit mode,
  an infinite-length packet mode or a streaming FIFO: Si44xx; EFR32 Series 1 and 2 (FG23, FG28, ZG28,
  FG25 and others); TI CC1xxx/CC13xx; Semtech SX126x/SX127x/LR11xx; other sub-GHz or 2.4 GHz parts;
  FPGA, ASIC or SDR modems.
- **Path per mode.** Any mix of the three paths per link mode and per direction: for example direct
  transmit with FIFO receive (measured for 2-GFSK), FIFO transmit with direct or trace-output receive,
  or one path for both ends; the path chosen per carrier by the link mode.
- **Direct-mode receiver settings.** Demodulator input sample rates of 2-8 MHz; oversampling ratios
  of 3-8 below a tool's floor; either phase-source setting; clock-recovery gains from an eighth to the full computed value, or a
  slow/fast clock-recovery mode; any frequency deviation (h 0.3-1.2) and channel filter that keep the
  demodulator inside its working region; the receive clock sampled on either edge.
- **Host clock recovery.** A bang-bang or proportional digital PLL, an early-late gate, a
  zero-crossing or oversampled majority recovery, 8-128 clock cycles per bit, a correction of 1-4
  cycles per edge, edge windows of a quarter to the whole bit; in programmable I/O, a timer-capture
  peripheral, programmable logic or software on the radio's own processor (for example from the
  radio's raw asynchronous data captured into memory at its sample rate).
- **FIFO stream parameters.** Transmit FIFO targets of 2-256 bytes and chunks of 1-128 bytes;
  receive chunks of 1-64 bytes; SPI, quad-SPI, I2S/TDM, UART or a parallel bus at 1-50 MHz; the
  radio side as bus master (as measured) or slave; polling, a FIFO-threshold interrupt, or a
  FIFO-threshold signal starting DMA; a frame-controller trace or debug output as the receive data
  path; whitening on or off; the infinite packet restarted on loss or at fixed intervals.
- **Continuous multi-level transmit without a packet handler.** A modulator input fed with shaped
  deviation samples from memory (8 per symbol) or a symbol-map register rewritten once per symbol
  (both measured, companion disclosure), or a direct transmit mode taking two bits per symbol.
- **Loop handling.** AFC feedback disabled, frozen, open-loop, range-limited or replaced by host
  frequency tracking; any other loop (AGC, symbol timing, DC offset, slicer, phase source) frozen,
  locked, decoupled or preset.
- **Modulation and rate.** 2-FSK, 2-GFSK, 4-FSK, 4-GFSK, 8-FSK, MSK, GMSK, OQPSK, or any modem with
  a raw bit or FIFO interface; modulation index 0.2-1.2; 50 kb/s to 10 Mb/s; any band (VHF, the
  470-608 MHz TV band, 902-928 MHz, 2.4 GHz); one to eight mixes per carrier, mono or stereo.
- **Block format.** Blocks of 64-4000 bits and 0.05-5 ms; sync words of 8-64 bits (any
  low-autocorrelation pattern), one or several per block; period fields of 4-32 bits per block
  carrying the period whole, in nibbles, in bytes, with a check, or only its low bits; 0-16 guard
  bits of any transition-rich pattern; any audio rate (8-192 kHz) and samples per block; control in
  band or in dedicated periods with the bit rate raised to match.
- **Deframer.** Sync tolerance 0-6 bits; 0-3 confirming sync words; slip window 1-128 bits; grid
  memory 0-10 s; matched-filter or soft correlation in place of bit-by-bit search.
- **Bit ports and buffers** as in the first version (PIO, FlexIO, slave-mode serial
  peripherals or programmable logic; 8-64 bit words; rings of 256 words to 1 MB; 1-64 words of
  transmit buffer).
- **Packet-handler alternative.** As in the first version: headers every 10 blocks up to the
  length counter's limit, one to four header copies, 0-4 settle blocks; with an unbounded length
  counter, one header at the start and again only after loss (as in the Path 3 hybrid).
- **Alternatives not used.** Back-to-back packets with a per-packet CRC (measured above only as a
  latency reference); separate retransmission or repetition of blocks.

## Keywords

continuous bit stream; synchronous direct mode; asynchronous direct mode; transparent mode; raw
receive; infinite-length packet; FIFO streaming; no packet header; gapless; in-band framing; sync
word correlation; period counter; deframer; grid memory; slip correction; clock recovery; digital
PLL; bang-bang loop; programmable I/O; oversampling ratio; demodulator sample rate; clock-recovery
gain; AFC feedback; MODEM_AFC_GAIN; Si4463; EFR32ZG28; EFR32FG23; RAIL direct mode; packet trace
interface; radio module; PIO; FlexIO; DMA ring; bit clock; SPI; per-bit latency; PN9; wireless
in-ear monitor; low-latency digital audio link
