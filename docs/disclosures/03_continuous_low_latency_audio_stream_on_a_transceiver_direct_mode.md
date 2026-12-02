---
title: "Continuous low-latency audio stream through a transceiver's synchronous direct mode: in-band framed fixed blocks, no packet headers or gaps, and a host deframer clocked by the transceiver"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Digital wireless audio links, in particular in-ear monitor and similar one-way links in which a
transmitter sends one or more audio mixes to body-worn receivers with a latency of a few
milliseconds. More specifically: carrying a never-ending, fixed-rate bit stream through an
integrated transceiver's synchronous direct (transparent) data mode, with all framing in band, and
moving that stream between the transceiver and a host processor at the transceiver's own bit
clock.

## Background and problem

Integrated sub-GHz transceivers are built around packets: a preamble, a sync word and a
length-counted payload through a small FIFO. Packets are a poor fit for low-latency audio. Every
packet costs a preamble and a sync word (4-GFSK on one such chip needs a 40-48 symbol preamble), a
turnaround and a FIFO refill by the host, and the receiver must buffer at least a packet. Packet
length counters are also bounded: on the Si4463 a packet is at most five chained fields of
8191 bytes (about 330 ms at 996 kb/s), and setting its "infinite length" bit did not stop the
receiver dropping the stream about 330 ms after each header.

Many transceivers also offer a **synchronous direct mode**: in transmit the chip outputs a bit
clock and samples the host's data pin; in receive it puts its bit decisions and a recovered bit
clock on pins. A continuous stream of small fixed blocks through that mode avoids every per-packet
cost, but needs (1) a receive path that delivers correct bits indefinitely, without the packet
preamble that normally trains the demodulator, and (2) a host that finds block boundaries and
stays in step with a clock it does not own.

On the Si4463 with the vendor-generated 4-GFSK modem tables, raw direct-mode receive first looked
unusable: the chip's own PN9 sequence, sent and received in direct mode, matched its recurrence
only 67-78 % of the time (50 % is noise), flat over ±30 kHz of carrier offset, at -20 and -54 dBm,
on either clock edge and under every 4-level symbol mapping, while 2-GFSK on the same table scored
93-98 % and the same 4-GFSK signal through the packet handler was error-free. The cause was later
found to be the automatic frequency control (AFC) feeding its estimate back to the synthesiser
(below).

## Summary

The transmitter clocks a never-ending bit stream into its transceiver's synchronous direct mode.
The stream is a back-to-back sequence of fixed blocks (330 bits, 3000 a second, 4-GFSK at about
1 Mb/s in the embodiment), each carrying its own sync word and a sequence ("period") field in band,
then its payload and a few guard bits. There are no packet headers and no gaps: every period
carries audio, and control messages ride inside the blocks.

The receiver's transceiver runs in synchronous direct receive with its data and recovered clock on
pins. A host-side bit port (a programmable I/O state machine or a FlexIO shifter, with DMA) counts
the transceiver's clock edges and moves 32-bit words into a RAM ring; a software deframer finds
block boundaries by correlating the sync word, confirms them one block later, tolerates bit errors
in the sync word, corrects small bit slips, remembers its grid across short losses, and recovers the
absolute period from the per-block field.

On the Si4463 the raw 4-GFSK receive became bit-exact once the AFC's feedback to the PLL was
disabled (`MODEM_AFC_GAIN` bit 15 cleared, 0x8FFF to 0x0FFF). On the Silicon Labs EFR32FG23 the
same method is arranged on its radio library's synchronous direct mode (data in, data out and data
clock on pins, TX and RX), in which the demodulator drives the pins without the CPU in the path.
For transceivers whose raw receive path cannot be made usable, an alternative embodiment uses the
packet handler as a self-arming bit slicer: one header per long span, re-armed in hardware.

## General form of the method

1. Choose a fixed block length in bits and a symbol rate such that the number of blocks per second
   that carry audio equals the audio sample rate divided by the samples per block.
2. Format each block as: a sync word, a short field identifying the block's position in an
   absolute block count (the period), the payload, and optional guard bits that give the receiver's
   clock recovery a transition before the next sync word.
3. Put the transmitting transceiver in a continuous transparent/direct transmit mode in which it
   supplies the bit clock and samples a data input; on each clock edge the host presents the next
   bit of the block stream, back to back, without packet headers, preambles or idle gaps between
   blocks.
4. Pace the transmitter's block production by the transceiver's clock (back-pressure on a short
   transmit buffer), so the audio source and the air run at one rate.
5. Put the receiving transceiver in continuous transparent/direct receive, with any of its
   adaptive loops whose feedback corrupts raw symbol decisions (for example frequency-correction
   feedback to the synthesiser) disabled or decoupled, so its demodulated bits are correct without
   a packet preamble.
6. Capture the receiver's demodulated bits with a host interface clocked by the transceiver's
   recovered bit clock (or by an equivalent streaming FIFO), into a memory ring by DMA.
7. Find block boundaries in software by searching for the sync word, confirm a candidate by a
   second sync word exactly one block later, then read blocks at the known spacing, accepting a sync
   word with a small number of bit errors, re-aligning within a small bit window when the sync word
   moves, and remembering the grid across a short loss.
8. Recover the absolute period from the per-block field over several blocks, then predict it and
   re-verify it, and deliver each block with its period to the audio transport.

**Each of the following is also disclosed on its own and in any combination:**

- Carrying a continuous audio stream with no packet headers or gaps through a transceiver's
  synchronous direct mode, with all block framing (sync word and period) in band.
- Choosing the symbol rate so that blocks arrive at exactly the audio block rate, with control
  carried inside the blocks rather than in separate periods.
- Disabling a transceiver's AFC feedback to its synthesiser (keeping or discarding the estimate) to
  make raw multi-level direct-mode receive bit-exact.
- Spreading an absolute block counter over several blocks' short header fields (for example one
  nibble per block plus a phase nibble), predicting it afterwards, and accepting a changed value
  only after several agreeing cycles.
- A host bit port that never generates its own bit clock but counts the transceiver's clock edges,
  for transmit and receive, so word boundaries cannot drift.
- A software deframer with sync confirmation one block later, a sync error tolerance, a slip
  search window and grid memory across short losses.
- Keeping the transmit buffer between the encoder and the transceiver a few words long, because
  every word in it is latency, and deriving the transmitter's audio clock and the transceiver's
  reference from one oscillator.
- A radio module that runs its own firmware for set-up and control and passes the direct-mode data
  and clock through to the host on dedicated lines, with control on a separate serial link.
- Scoring a direct-mode receive path with the transceiver's own pseudo-random (PN9) source against
  the sequence's recurrence, with no host data path.
- Using a packet handler only as a symbol slicer: one header per span whose length ends just
  before the next header, re-entering receive in hardware, for transceivers whose raw receive path
  is unusable.

## Detailed description (one embodiment)

### Overview

| Item | Si4463 embodiment (built, measured) | EFR32FG23 embodiment (designed, not yet run) |
|---|---|---|
| Transceiver | Si4463 rev C2, module without PA or RF switch, 470 MHz band | EFR32FG23 on a radio module with its own firmware on the vendor's radio library |
| Direct mode | synchronous direct mode: TX_DATA in / TX_DATA_CLK out; RX_DATA / RX_DATA_CLK out | synchronous direct mode: data in, data out, data clock on pins, TX and RX |
| Modulation | 4-GFSK, 2 bits per symbol | 4-GFSK 1 Mb/s (h 0.25-0.33) default; 2-GFSK 1 Mb/s; 4-GFSK 2 Mb/s |
| Symbol rate | 495.000 ksym/s (990 kb/s) | per link mode |
| Block | 330 bits = 16 sync + 8 header + 304 payload + 2 guard | same |
| Audio | 3000 blocks/s = 48 kHz at 16 samples per channel per block (333 µs) | same |
| Host | i.MX RT (FlexIO) or RP2350 (PIO) transmitter; RP2350 (PIO + DMA) receiver | same host bit ports |

On the Si4463 a unit is either transmitter or receiver, so both roles share two chip GPIOs:
GPIO0 = data (TX_DATA in or RX_DATA out), GPIO1 = bit clock (TX_DATA_CLK or RX_DATA_CLK, an
output in both roles).

### In-band block framing

```
| sync word 16 | header 8 | payload 38 bytes (304 bits) | guard 2 |   = 330 bits
```

- **Sync word** 0x2DD4, MSB first.
- **Header byte** carries the block's absolute 32-bit period without spending 32 bits: high nibble
  = `period & 0xF` (the phase), low nibble = nibble number `period & 7` of the period's 8-block
  base `period & !7`:

  ```
  header_byte(p) = ((p & 0xF) << 4) | (((p & !7) >> (4 * (p & 7))) & 0xF)
  ```

  Over eight consecutive blocks the receiver collects all eight nibbles of the base (2.7 ms) and
  knows the absolute period.
- **Guard**: an alternating 1010... pattern, a transition for the receiver's clock recovery before
  every sync word. An even bit count keeps every block a whole number of 4-GFSK symbols. (An
  earlier format used 4 guard bits, 332-bit blocks.)
- The payload is the audio transport's block; everything in it is scrambled by the transport, so it
  looks random to the modem. Its content is not part of this disclosure.

**Rate.** With no non-audio periods, `symbol_rate = block_bits * 3000 / bits_per_symbol = 330 *
3000 / 2 = 495 000 sym/s`, exactly 3000 periods a second, all carrying audio.

### Transmitter

The transmitter loads the modem table, switches the transceiver to synchronous direct transmit and
never leaves it. For each period it emits `sync | header_byte(p) | payload | guard`. Its bit port
(below) is clocked by the transceiver's TX clock; the port's back-pressure paces block production.
The transmit ring is kept short (8 words ahead of the air; 4 tested clean with per-group encoding):
an uncapped ring once ran to 1022 words (32.8 ms) of latency. The source must never run slower
than the air: an empty ring makes the port send a zero word inside a block. In the product the
transmitter's audio master clock and the transceiver's reference come from one oscillator.

### Receiver set-up on the Si4463: AFC feedback off

The 4-GFSK error in raw direct receive was traced, by comparing the vendor tool's 2-GFSK "direct
RX with BER mode" configurations against those without, to **AFC feedback to the synthesiser**:
`MODEM_AFC_GAIN` (property 0x202E), bit 15 "ENFBPLL"; the 4-GFSK table has 0x8FFF. The receiver
reads the property after loading the table and writes it back with bit 15 cleared (0x0FFF): the
AFC estimate is formed but not applied to the PLL. Measured with the PN9 method below: 100 % in 27
of 27 captures (about 72 % with the table's value), 100 % over ±15 kHz of carrier offset, 98-99 %
at ±30 kHz. The other "BER mode" properties (`BCR_MISC1` 0xC0, `AFC_MISC` 0xA0) made it worse.

The receiver then configures raw direct receive (RX_DATA, RX_DATA_CLK on the GPIOs, no packet
handler) and issues one start-receive command. Bits sampled on the **falling** edge of RX_DATA_CLK
are correct on this chip; rising-edge samples came at the right rate but never contained the sync
word.

### Receiver and transmitter set-up on the EFR32FG23

The FG23 is the provisional product radio, because the Si4463's synthesiser cannot tune
525-850 MHz while the FG23's covers 110-970 MHz except 727-742 MHz (datasheet). The vendor's radio
library offers synchronous direct mode (data in, data out and data clock on pins, TX and RX) on the
device configurations that include the FG23 and FG28. In that mode the demodulator drives the pins
without the on-chip CPU in the path, so the CPU adds no buffering. The method is arranged as
follows:

- The FG23 sits on a radio module with a small firmware on the vendor library: radio set-up,
  entering direct mode, and channel, power and RSSI commands, received over a control SPI from the
  host.
- The direct-mode data in, data out and data clock pass through a direction buffer to three host
  lines (data, direction, data clock), the same three lines a Si4463 module would use, so the
  host's bit ports and deframer are unchanged. A shutdown line holds the FG23 in reset until the
  host speaks; there is an interrupt line, and an ID memory tells the host which radio it is.
- Link modes run through the vendor's radio calculator (39 MHz crystal, 500 and 600 MHz) calculate
  clean: 4-GFSK 1 Mb/s (h 0.25-0.33, Carson bandwidth 0.875-1.0 MHz), 2-GFSK 1 Mb/s at ±250 kHz,
  4-GFSK 2 Mb/s (inner deviation ±100-125 kHz, Carson 1.6-1.75 MHz); 2-GFSK 2 Mb/s is refused
  below ±400 kHz deviation.

**Still to be measured on the FG23:** that synchronous direct receive streams bit-exact into the
host's bit port at 1 and 2 Mb/s (by the PN9 method below); the demodulator's own delay from air to
data pin (a few symbols, possibly more with its Viterbi demodulator; unmeasured); whether any of
its receive loops needs the treatment the Si4463's AFC needed; and its errors against distance.
Over-the-air compatibility with a Si4463 transmitter needs every modem setting to match and is
unverified.

### Bit ports clocked by the transceiver

The transceiver generates the bit clock in both directions; the host counts its edges.

**RP2350 PIO, transmit** (IN base = clock pin, OUT = data pin; autopull at 32, MSB first):

```
.wrap_target
    wait 0 pin 0      ; clock low
    out pins, 1       ; change TX_DATA after the falling edge
    wait 1 pin 0      ; chip samples on the rising edge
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
    wait 0 pin 1      ; sample on the FALLING edge of RX_DATA_CLK
    in pins, 1
    wait 1 pin 1
    jmp x-- bit
    jmp y-- word
    irq nowait 0      ; every 4 words (~128 µs): wake the reader
.wrap
```

A DMA channel moves words into a **4096-word (16 KB, 131 ms) ring** in endless mode (address wrap,
so the ring is 16 KB aligned); the reader reads the ring in place by comparing the DMA write
address with its own index (a separate copy task had cost about 12 µs per 8 words). The ring fill
tells the host how far it is behind the air.

**i.MX RT FlexIO**: transmit is a shifter driven by a timer counting the **pin edges** of the
chip's clock (64 edges per 32-bit word), data changing on the falling edge; receive is an SPI-slave
arrangement counting the same edges. Verified bit-exact at 1.000 Mb/s in loopback (16 Mbit, 0
errors). A FlexIO transmitter with a free-running baud timer slipped about 1.4 % of bits and must
not be used here.

### Receiver deframer and period recovery

From a 64-word ring of port words:

1. **Hunt**: search bit by bit for the sync word.
2. **Candidate**: confirmed only if a second sync word with 0 bit errors appears exactly one block
   (330 bits) later; then **locked**.
3. **Locked**: read blocks at the known spacing. A sync word with up to 2 bit errors counts as
   present. A block whose sync word failed is still delivered, flagged, with its period advanced by
   prediction. After 20 consecutive missed sync words the deframer unlocks.
4. **Slip correction**: when the sync word is missing at the expected place, look within ±32 bits
   for a position with two perfect sync words one block apart and move the grid there (never behind
   the end of the last delivered block).
5. **Grid memory**: after an unlock the last grid (bit position and period) is kept for up to 3000
   blocks (1 s). A sync word reappearing a whole number of blocks from it, within ±2 bits, re-locks
   at once and the period continues from the count of elapsed blocks.
6. **Period tracker**: a period is first reported only after two consecutive eight-header cycles
   agree (one bad nibble in a first cycle once put a receiver a quarter-billion periods off).
   Afterwards a disagreeing cycle replaces the prediction only if three consecutive cycles disagree
   by the same offset. Blocks of unknown period are counted and dropped.

The transport's keyed tag rejects any block delivered with a wrong period.

### Robustness of the receive path

Port reads time out (20 ms) so the receiver never waits forever on a stopped clock (the
transceiver's clock stops without signal). If the port is silent or delivers words that never form
a period, the host re-issues start-receive about every 100 ms; a transmitter power cycle recovered
in about 1 s. Nothing in the receive path waits on the transceiver's command interface (an RSSI
read once took 26 ms waiting for clear-to-send): RSSI is requested in one block and read in the
next.

### Measured results (Si4463, bench)

- Raw 4-GFSK direct receive with AFC feedback off: PN9 100 % in 27/27 captures (above).
- Against the alternative (packet-handler) embodiment below, removing its two audio-less periods
  per header interval removed about 0.67 ms of receiver buffering (mean take age had been about
  1.02 ms against a least of about 0.3 ms), and the receiver's arrival-to-output delay fell from
  about 1.2-1.45 ms to about 0.87 ms.
- Full link, transmitter capture to receiver output without converters: 1.89 ± 0.11 ms over 10
  paired runs.

### Bench method: PN9 scoring of a direct-mode path

The transmitter selects the transceiver's internal PN9 generator as modulation source and starts
direct transmit; the receiver captures 64 words per test point from its bit port. Each received bit
is scored against the recurrence (x^9 + x^5 + 1): `bits[i] == bits[i-9] ^ bits[i-5]` (or
`^ bits[i-4]` for the reversed convention). Clean scores 100 %, noise 50 %, an inverted stream 0 %.
This separates RF, clocking and symbol-mapping faults from demodulator faults with no host data
path.

### Related transmitter register fix (Si4463 packet mode)

The vendor tool writes `MODEM_TX_RAMP_DELAY` (0x2018) = 0x05 into its 4-GFSK tables (0x01 into
2-GFSK ones). With 0x05 a Si4463 C2 in packet mode sent the first packet after boot whole and cut
every later one after 8 bytes, still raising PACKET_SENT (START_TX to PACKET_SENT ~230 µs instead of
~930 µs). The driver writes 0x01 after loading every table; 4-GFSK packet mode then delivered
500/500 60-byte frames, 0 CRC errors, at 996 kb/s. The diagnostic is the transmitter's
START_TX to PACKET_SENT time and TX FIFO fill, though the symptom shows on the receiver.

## Alternative embodiment for transceivers whose raw receive path is unusable

Before the AFC cause was found, the Si4463's packet handler was used as the 4-level slicer
("FIFO direct mode"). After the handler finds a preamble and sync word, it puts every following bit,
as its own correct 4-level decision, on the direct-mode pins with a continuous recovered clock
(measured: 0 errors in 480 bits against the FIFO, clock continuous at 996 kHz). Its packet length
is bounded (five fields of at most 8191 bytes), so the stream carries one **header block every 750
periods** (250 ms; 375 also ran; the cap allows up to about 985), and the packet ends just before
the next header.

**Receiver.** Direct-mode pins as above; fields shared between TX and RX; CRC off; whitening off;
the table's preamble threshold and sync word (0xB42B) kept; the span (bytes after the sync word)
spread over fields 1-5, each field's config 0x10 for 4-level; start-receive with both end-of-packet
states = RX, so the handler returns to searching at each packet end without a host command.

**Header on the transmitter's pins.** The transmitter stays in direct mode and emits the header
bits itself, as the receiver's handler sees them in 4-level mode (each 2-level symbol as a bit pair,
`10` = +3, `00` = -3): preamble `1000 1000 ...` (0x88888888), sync 0xB42B as 0x08A2A220 (32
bits). Because the receiving chip groups bits into symbols on a phase the host cannot choose, the
header block carries **two copies** offset by one bit:

```
header block (330 bits) = filler(1) | preamble A (168) | sync (32) | pad(1) | preamble B (96) | sync (32)
copy B's sync ends at the block's end; a lock on copy A starts 1 + 96 + 32 = 129 bits earlier
```

**Schedule.** The header sits at phase interval/2 so it never replaces the transport's beacon
(period 0 mod 3000); at phase 0 the receiver never obtained its key. The period before it is a
**settle block**: the sync word's complement, then a fixed LFSR fill (seed 0xACE1, taps
`b0 ^ b2 ^ b3 ^ b5`, shift right), so the garbage on the pins during the settle can never pass as a
block. Header and settle periods carry no audio; in a "gapless timeline" form the transmitter reads
no input for them and the receiver passes over them, its output clock set correspondingly lower.

**Self-arming span**, sized for a lock on the earlier copy:

```
span_bytes = ((interval - 1 - settle_blocks) * block_bits + 129 + 7) / 8
interval 750, 1 settle block:  (748 * 330 + 136) / 8 = 30 872 bytes
```

Measured reasons: sized for copy B, a copy-A run cut the last 16 bytes before the settle every cycle
(4 dropped blocks/s); sized for copy A, 100 % decoded. Ending the packet at the header with no
settle held the next lock 1 cycle in 7. Issuing start-receive before every header cost 6-8 blocks
per header. A second header block lost headers (the sync search window after a preamble detect is
about 60 bits). A re-lock shifts the pin stream by about 4 bits, at times more than 8, which the
±32-bit slip window absorbs. **Fallback:** after 40 periods without a block the host estimates the
current period from the last delivered one plus the ring fill and issues one start-receive at least
8 blocks before the next header (and at least 40 after the previous one).

Result: 99.7 % of blocks decoded on two stereo mixes, 0 skips; the residual was the two audio-less
periods per 750, which the raw direct-mode embodiment removes. The symbol rate rises to about
496.5-497.2 ksym/s to keep 3000 audio periods a second.

## Variants and alternative embodiments

- **Transceivers.** In other embodiments any transceiver with a synchronous, transparent, direct,
  serial or raw-bit data mode (data plus clock on pins, data alone with host clock recovery, or an
  equivalent streaming FIFO or infinite-length mode drained continuously): Si446x, Si4464 and other
  Si44xx; EFR32 Series 2 (FG23, FG28, FG25 and others); Texas Instruments CC1xxx/CC13xx; Semtech
  SX126x/SX127x/LR11xx; Analog Devices, Nordic, NXP and other sub-GHz or 2.4 GHz parts; FPGA,
  ASIC or SDR modems.
- **Radio on a separate module.** The transceiver's own processor or a module processor runs the
  radio library and relays the stream to the host over dedicated data/clock lines, SPI, a
  synchronous serial port, I2S/TDM, a parallel bus, USB or any other serial link, in either
  direction, with control on the same or a separate link; or the host runs the radio library
  itself.
- **Loop handling.** AFC feedback disabled, frozen after acquisition, run open-loop with its
  estimate only reported, range-limited, or replaced by host frequency tracking; equally any other
  loop (AGC, symbol timing, DC offset, slicer thresholds) whose feedback disturbs raw decisions is
  frozen, decoupled or preset.
- **Modulation and rate.** 2-FSK, 2-GFSK, 4-FSK, 4-GFSK, 8-FSK, MSK, GMSK, OQPSK, or any modem with
  a raw bit interface; modulation index 0.2-1.0; 50 kb/s to 10 Mb/s; any band (VHF, 470-608 MHz TV
  band, 902-928 MHz, 2.4 GHz); one to eight mixes per carrier, mono or stereo.
- **Block format.** Blocks of 64-4000 bits and 0.05-5 ms; sync words of 8-64 bits (any
  low-autocorrelation pattern), one or several per block; period fields of 4-32 bits per block
  carrying the period whole, in nibbles, in bytes, with a check, or only its low bits; 0-16 guard
  bits of any transition-rich pattern; any audio rate (8-192 kHz) and samples per block; control
  in band or in dedicated periods with the symbol rate raised to match.
- **Deframer.** Sync tolerance 0-6 bits; confirmation by 0-3 further sync words; miss limit 1-200
  blocks; slip window 1-128 bits; grid memory 0-10 s and ±0-8 bits; period confirmation by 1-8
  agreeing cycles; matched-filter or soft correlation in place of bit-by-bit search.
- **Bit ports.** RP2040/RP2350 PIO, i.MX RT FlexIO, SPI/SAI/SSC peripherals in slave mode clocked
  by the transceiver's clock, timer capture plus DMA, or programmable logic; words of 8-64 bits; DMA
  rings of 256 words to 1 MB; reader wake-up every 1-64 words; sampling on whichever clock edge the
  transceiver requires; port read time-outs of 1-500 ms; silent-port re-arm every 10-1000 ms.
- **Transmit buffer.** 1-64 words ahead of the air; common reference oscillator, or a rate matcher
  where the audio source cannot share it.
- **Packet-handler alternative.** Headers every 10 blocks up to the length counter's limit; one
  copy of preamble and sync where the transmitter controls the receiver's symbol phase, two to four
  copies offset by 1-3 bits where it does not; preambles of 16-200 symbols; 0-4 settle blocks or a
  fraction of a block of any sync-free content; the header placed at any phase that avoids control
  periods; with an unbounded length counter, a single header at the start of the stream and again
  only after loss.

## Keywords

continuous bit stream; synchronous direct mode; transparent mode; raw receive; no packet header;
gapless; in-band framing; sync word correlation; period counter; deframer; grid memory; slip
correction; AFC feedback; MODEM_AFC_GAIN; Si4463; EFR32FG23; RAIL direct mode; radio module; PIO;
FlexIO; DMA ring; bit clock; RX_DATA_CLK; packet handler; self-arming receive span; settle block;
MODEM_TX_RAMP_DELAY; PN9; wireless in-ear monitor; low-latency digital audio link
