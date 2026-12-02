---
title: "One castellated radio module mounted either flat on a body-worn receiver or on a cross-insertion-safe M.2 key-B carrier, with debug on ground-edge castellations, a forced-bootloader line and first flash by the host CPU"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Radio modules for wireless audio equipment, in particular sub-GHz transceiver modules used both in
a rack-mounted transmitter (where the radio must be field-replaceable) and in a battery-powered
body-worn receiver (where the radio must be small and soldered down); the electrical and
mechanical host interface of such modules, their programming and recovery paths, and a card-edge
carrier that lets the same module plug into a socket.

## Background and problem

A wireless in-ear monitor system has a rack transmitter and body-worn receivers ("packs"). Both
contain the same radio. Regulatory certification is costly, so one radio design, certified once
as a module, should serve every product. The two products pull in opposite directions: the rack
wants the radio in a socket so it can be replaced, added later (a second radio doubles the number
of mixes) or swapped for a different radio; the pack has no room for a connector and wants the
radio soldered flat.

A radio chip with its own processor (such as a sub-GHz system-on-chip running a vendor radio
library) also needs firmware. A blank chip of that kind may have no ROM serial bootloader, so its
first image must go in over the debug port; afterwards, a broken firmware must still be
recoverable in the field without a debug probe. A small module has no room for a debug connector,
and a module soldered inside a sealed pack cannot be reached by a probe.

A socket that is mechanically a standard card connector invites someone to insert a standard card
(an SSD, a cellular modem), and invites someone to insert the radio card into a laptop. Either
must not cause damage.

## Summary

- One radio module, about 22 x 34 mm, with a single row of 16 host castellations on one short
  edge and 7 castellations on the opposite edge (mostly ground, two carrying the SWD debug port).
  It contains the radio chip (an EFR32FG23 sub-GHz SoC in the product, or an Si4463 transceiver
  in the prototype), its RF front end and PA, a metal shield can, its own antenna connector
  (u.FL), its own regulator fed from the host's 3.3 V, buffers on every host line, and an ID
  EEPROM. RF never crosses the host edge.
- The module is either reflowed flat onto the pack's board, or reflowed flat onto a passive M.2
  2242 key-B carrier card that plugs into an M.2 key-B socket on the rack's mainboard.
- The carrier's finger map is safe against cross-insertion in both directions: +3.3 V only on the
  five M.2-standard 3.3 V fingers, ground on the standard ground and CONFIG fingers, signals only on
  fingers where a standard card or host meets at worst another logic signal, and every other
  finger unconnected.
- Castellation 9, nBOOT (active low, pulled up and buffered on the module), lets any host force
  the radio's bootloader by holding it low while SDN releases the radio from reset; one host line
  can serve several modules.
- SWCLK and SWDIO are on ground-edge castellations 19 and 20, with 100 ohm series resistors at the
  chip. The pack wires each soldered module's SWD to its own CPU, which bit-bangs SWD to
  first-flash blank radios and recover broken ones without a fixture. Rack radios are first
  flashed on their carriers in a bench breakout board that exposes the slot on a header.
- Audio rides a synchronous direct-mode bit stream: a data line whose direction is set by a host
  line RD_DIR, and a data clock from the radio.

## General form of the arrangement

In general form, the arrangement is:

1. One radio module (a small board carrying a radio chip, its RF front end, its own regulator,
   buffers on every host line and an identification memory, with RF leaving only through its own
   antenna connector or RF pad) has a row of castellated host pads on one edge and a second set of
   castellations, mostly ground, on another edge.
2. The same module is used in two ways: soldered flat onto a host board (a body-worn or otherwise
   space-limited product), or soldered flat onto a passive carrier card that plugs into a standard
   card-edge socket on another host (a rack or otherwise field-serviceable product). The carrier
   wires each castellation to one finger and has no active parts.
3. The carrier's finger map is chosen against the standard pinout of that card-edge socket and
   key: supply only on the standard's supply fingers, ground on its ground and configuration
   fingers, signals only on fingers where a standard card or standard host meets at worst another
   logic signal, every other finger unconnected. Neither the carrier in a standard host nor a
   standard card in the host's socket can short supply to ground.
4. The radio chip's debug and programming lines are on castellations in the ground edge, with
   series resistance at the chip, so the host edge stays unchanged and no programming connector is
   needed on the module.
5. A boot-select line on the host edge, pulled to its inactive level and buffered on the module,
   is read only as the module leaves reset; any host can force the module's bootloader with it,
   one host line can serve several modules, and a host that leaves it open boots normally.
6. A host that solders the module down wires the module's debug lines to its own CPU, which acts
   as the debug-port programmer (bit-banged or by a programmable I/O block) to first-flash a blank
   radio and recover one whose bootloader is damaged, with no fixture or probe. Socketed modules
   are first-flashed on their carrier in a breakout board with the same socket.
7. Data to and from the radio is a synchronous raw bit stream: one data line whose direction a
   host line selects, and a bit clock from the radio.

Each of the following is also disclosed on its own and in any combination with any other:

- One certified radio module that is either soldered flat onto a host board or soldered flat onto
  a passive carrier that plugs into a card-edge socket, with the host detecting at boot how many
  carriers are present and scaling the service it offers to match.
- Debug or programming lines of a module's processor placed on castellations in an otherwise
  ground edge of the module, away from the host signal edge.
- A boot-select line that the host can always drive, read only when the module leaves reset, so
  one shared host line forces the bootloader of exactly the module the host releases from reset,
  while running firmware ignores it.
- A carrier finger map that is safe when crossed with a standard card or a standard socket of the
  same card-edge standard, in both directions.
- A host CPU that programs its soldered-down radio modules through their debug ports, with no
  fixture, both for first flash and for recovery, and otherwise updates them over the control bus
  through the module's bootloader.
- A breakout board carrying the same socket and finger map as the host, bringing every carrier
  line to a breadboard-compatible header with a ground opposite each fast line, used both as a
  bench host interface and as the programming fixture for socketed modules.
- One host contract presented by modules with different radio chips, the host choosing the driver
  from the module's identification memory.
- A single bidirectional raw-data line with a host-controlled direction line and a radio-driven
  bit clock, the host capturing and sending the bit stream with a shift register clocked from the
  radio's clock pin rather than from its own timer.

The rest of this document describes one embodiment in detail; every part, size, pin number and
protocol in it is one choice among those listed under "Variants and alternative embodiments".

## Detailed description

### 1. The module and its two mountings

```
                ground edge (castellations 17..23; 17,18,19,20 left, 21,22,23 right)
          +-----------------------------------------------+
          | 17 18 19 20                         21 22 23  |
          |    SWCLK SWDIO                     [u.FL]     |
          |   +----------------------------+              |
          |   |  shield can: radio chip,   |              |
          |   |  RF front end, PA, TCXO    |              |
          |   +----------------------------+              |
          |   buffers, regulator, ID EEPROM               |
          |  1  2  3  4  5  6  7  8  9 10 11 12 13 14 15 16|
          +-----------------------------------------------+
                host edge (castellations 1..16), 1.27 mm pitch
```

| Item | Value |
|---|---|
| Module size | 22 x 34 mm; the bottom is plain and soldered flat to the host |
| Castellations | 23 plated half-holes at 1.27 mm pitch: 16 on the host edge, 7 on the ground edge |
| Ground edge layout | four castellations in one corner, three in the other, leaving the middle of that edge clear for the carrier's stand-off screw |
| Extra ground | six 1 mm bottom-side ground pads (land-grid style) under the module, soldered to matching host pads for mechanical hold and ground continuity |
| Supply | 3.3 V from the host on castellations 1 and 16; the module makes its own 3.0 V |
| RF | the module's own u.FL; a pigtail goes to the host's antenna jack (the rack's rear BNC, the pack's SMA whip) |
| Host lines | every host line is buffered on the module |

**Flat on the pack.** The pack carries two modules soldered directly to its board for receive
diversity, with a land pattern matching the castellations and the bottom ground pads. The pack is
receive-only, so it uses the receive setting of RD_DIR (section 6).

**On a carrier in the rack.** The module is reflowed flat onto an M.2 2242 (22 x 42 mm) key-B
card. The module is 22 mm wide, so a 22 mm card fits it exactly; the 42 mm length holds the
34 mm module plus the finger tab and the stand-off. The carrier has no active parts and no RF: it
wires each castellation to one finger, in an order that fans straight from the castellation row
down to the fingers without crossings. The rack mainboard has two M.2 key-B sockets (top-mount,
4.2 mm height class) with a stand-off at 42 mm. The rack reads at boot how many radio sockets are
populated (by the ID EEPROM answering on I2C) and scales the number of carriers and mixes it
serves to match; one firmware serves one- and two-radio units, and plugging in a second radio
later doubles capacity with no reflash.

The castellated edge and the carrier's finger map are frozen product interfaces: once units ship,
a later radio, CPU or modem implementation must fit them, never the reverse.

### 2. Host castellations

Directions are the host's view.

| Cast. | Net | Dir. | Rule |
|---:|---|---|---|
| 1 | +3V3 | | supply in |
| 2 | GND | | |
| 3 | nIRQ | in | radio interrupt (on the FG23: also the bootloader's host-interrupt handshake), buffered, pulled up on the module |
| 4 | SCL | out | I2C to the ID EEPROM (and any other I2C device on the module); pull-ups on the host |
| 5 | SDA | inout | |
| 6 | SPI_nCS0 | out | chip select for the radio |
| 7 | SPI_MISO | in | high-impedance unless nCS0 is low, so modules can share the host's MISO |
| 8 | SDN | out | radio shutdown/reset, active high, pulled up on the module, so the radio stays off until the host speaks |
| 9 | nBOOT | out | boot select, active low, pulled up and buffered on the module; not connected on the Si4463 module |
| 10 | RD_DIR | out | high: the host drives RD_DATA (transmit); low: the module drives it (receive) |
| 11 | RD_DCLK | in | direct-mode data clock from the radio |
| 12 | RD_DATA | inout | direct-mode data |
| 13 | SPI_MOSI | out | |
| 14 | SPI_SCK | out | control SPI, buffered on the module |
| 15 | GND | | |
| 16 | +3V3 | | supply in |

### 3. Ground edge and the debug port

| Cast. | Net | Rule |
|---:|---|---|
| 17 | GND | |
| 18 | GND | |
| 19 | SWCLK | SWD clock, 100 ohm in series at the chip; idle in operation |
| 20 | SWDIO | SWD data, 100 ohm in series at the chip; idle in operation |
| 21 | GND | |
| 22 | GND | |
| 23 | GND | |

SWD takes the inner pair of the four-castellation corner group. The host edge had no room for two more pads (18 pads at 1.27 mm need
22.5 mm). The module has no programming connector of its own: a tag-connect style pad array was
too large for it. Reset for debug access is SDN (it holds the radio chip in reset); SWO is not
brought out. The radio firmware must leave the two SWD pins configured as the debug port. The
series resistors limit the current if a host or a standard M.2 host drives these pins. A 3.3 V
probe or host on these 3.0 V pins is at the chip's absolute maximum rating; a probe reference at
the module's 3.0 V or a level shifter is the safer choice (an open design question). The Si4463
module leaves 19 and 20 unconnected.

### 4. Forcing the bootloader: nBOOT

The FG23 module runs its own firmware: radio configuration, synchronous direct mode, and channel,
power and RSSI commands over the control SPI. Field updates use the chip vendor's production SPI
bootloader of the "NCP EZSP SPI" type (Silicon Labs AN711), which uses:

| Bootloader signal | Module pin |
|---|---|
| 4-wire SPI | SPI_SCK, SPI_MOSI, SPI_MISO, SPI_nCS0 |
| nHOST_INT (radio to host) | nIRQ |
| nWAKE (host to radio); also the bootloader's activation pin, read at reset, active low | nBOOT |

The image is sent as a GBL file in XMODEM blocks inside EZSP-SPI frames. The bootloader stays
resident and refuses to start an invalid image.

```
force_bootloader(module):           # sketch of the intended host side
    drive SDN high                  # hold the radio in reset
    drive nBOOT low                 # shared line is fine: see below
    drive SDN low                   # release this module only; it reads nBOOT low
    release nBOOT                   # module pull-up returns it high
    talk EZSP-SPI on the control SPI, nIRQ = nHOST_INT, nBOOT = nWAKE
    send the GBL image as XMODEM blocks inside EZSP-SPI frames
    reset the module through SDN with nBOOT high

normal_boot(module):
    leave nBOOT high (or open); drive SDN low
```

Because only a module coming out of reset reads nBOOT, one host line can drive every module's
nBOOT: the rack uses one CPU pin for both radio sockets; the pack uses one for both soldered
radios. The other module sees nBOOT toggle during a handshake, so the radio firmware ignores that
pin while running. An open nBOOT boots normally because of the module's pull-up, so a host that
does not implement nBOOT still works. The bootloader itself is loaded over SWD at the first flash.
(The bootloader build, the radio firmware and the host side of the protocol are designs, not yet
built or run.)

### 5. First flash and recovery by the host CPU

A blank FG23 has no ROM serial bootloader, so every module needs SWD once.

- **Pack.** Each soldered module's SWCLK and SWDIO go to two GPIOs of the pack's CPU (four GPIOs
  for two modules, plus one shared nBOOT). The pack's firmware is arranged to act as an SWD
  programmer by bit-banging the SWD protocol on those GPIOs (or with a programmable I/O block),
  using SDN as the target reset, and so loads the bootloader and radio firmware into blank
  modules at the factory and re-flashes a module whose bootloader itself is damaged. No
  programming fixture or probe touches the pack. Test pads on the same lines are the fallback.

```
pack_radio_bringup(radio):          # sketch of the intended pack firmware
    if not ezsp_bootloader_answers(radio):        # force_bootloader() fails
        swd_bitbang_attach(radio.swclk, radio.swdio, reset=radio.sdn)
        swd_flash(radio, bootloader_image + radio_firmware_image)
    elif radio_firmware_version(radio) < bundled_version:
        force_bootloader(radio); send image
```

- **Rack.** The carrier brings SWD to fingers 68 (SWCLK) and 66 (SWDIO). The rack mainboard leaves
  those fingers unconnected; rack radios are first-flashed on their carriers in the bench breakout
  board (section 8), which serves as the programming fixture. Field updates in the rack go over
  SPI with nBOOT.

### 6. Direct-mode data and RD_DIR

The radio runs in synchronous direct mode: the modem's data in, data out and data clock are on
pins, and the host streams already-framed, already-encrypted bits rather than packets. The modem
lives on the module, so the host never handles I/Q.

- RD_DCLK is always driven by the radio, at the symbol bit rate (1 Mb/s for 4-GFSK at 500
  ksym/s; up to 2 Mb/s in other link modes).
- RD_DATA is a single host line for both directions. RD_DIR selects which end drives it: high, the
  host drives RD_DATA and the radio samples it on RD_DCLK (transmit); low, the radio drives RD_DATA
  with the demodulated bits (receive). On the rack the mainboard holds RD_DIR high through a
  pull-up (a transmit-only unit); a bench host may drive it low to receive.
- On the FG23 the radio's direct-mode data-out and data-in share the one line; on the Si4463 the
  direct-mode pins are its GPIO0 (data) and GPIO1 (clock).
- On the host the bit stream is a shift register clocked by the radio's RD_DCLK pin (edge-counted).
  Measured on a microcontroller host: a pin-clocked shifter ran bit-exact at 1 Mb/s, while a transmit
  shifter clocked from the host's own timer slipped bits.
- Each radio gets its own control SPI on the rack host, so two radio drivers share no bus.

### 7. The carrier's cross-insertion-safe finger map

M.2 2242 key B; the key notch removes fingers 12-19. Odd fingers are on the card's top side, even
on its bottom.

| Finger | Net | What a standard key-B part has there |
|---:|---|---|
| 2, 4, 70, 72, 74 | +3V3 | 3.3 V (all five standard 3.3 V positions) |
| 3, 5, 11, 27, 33, 39, 45, 51, 57, 71, 73 | GND | ground |
| 1, 21, 69, 75 | GND | CONFIG_0..3 (a standard card grounds them or leaves them open) |
| 9 | SPI_SCK | USB D- (specified to survive a short to 5 V VBUS) |
| 20 | SPI_MOSI | logic signal |
| 23 | RD_DATA | logic signal |
| 28 | RD_DCLK | logic signal |
| 35 | RD_DIR | PETn1 / USB 3 TX- |
| 37 | nBOOT | PETp1 |
| 38 | SDN | logic signal |
| 43 | SPI_MISO | logic signal |
| 48 | SPI_nCS0 | logic signal |
| 53 | SDA | REFCLK- (a host clock output) |
| 58 | SCL | logic signal |
| 63 | nIRQ | logic signal |
| 66 | SWDIO | SIM-detect line (a host may drive it) |
| 68 | SWCLK | SUSCLK (a host clock output) |
| all others (33 fingers) | not connected on carrier and socket | |

Properties:

1. No signal is on any standard power or ground finger, and +3.3 V is on no finger a standard part
   grounds. So neither our carrier in a standard key-B socket nor a standard key-B card in our
   socket can put 3.3 V against ground or drive a host output into ground.
2. The worst case is one logic signal meeting another. RD_DIR, which the rack holds high, is held
   through a 10 kohm pull-up per socket, not tied to the rail, so a card that drives that finger
   sees only 0.33 mA.
3. SWD sits on fingers a standard host may drive; the module's series resistors limit that current.
4. Remaining, non-damaging cases: a real key-B card (a cellular modem) in our socket can draw over
   1 A at 3.3 V against a budget of about 0.1 A per radio socket, which may brown out the rail;
   finger 53 is a standard host's REFCLK- output, so our carrier in a standard host disturbs that
   clock, and a standard card in our socket loads the rack's shared I2C.
5. An earlier revision had ground on fingers 4, 70 and 72 and RD_DIR (tied to 3.3 V) on standard
   ground finger 33; either standard part would then have shorted 3.3 V. The map above removes
   that.

### 8. Bench breakout board for the radio slot

A small board carries one radio socket (the same M.2 key-B socket and stand-off as the rack, wired
from the same finger map, so it is cross-insertion safe in the same way) and brings every carrier
line to two 1 x 12, 2.54 mm rows 7.62 mm apart under the board, so the board straddles a
solderless breadboard's centre channel. Every fast line has a ground directly across the channel.
Numbered as one 2 x 12 connector (odd on row 1, even on row 2):

| Pin | Net | Pin | Net |
|---:|---|---:|---|
| 1 | +5V in | 2 | GND |
| 3 | +3V3 (slot; VTref for a probe) | 4 | GND |
| 5 | SDA | 6 | SCL |
| 7 | nIRQ | 8 | SDN |
| 9 | SPI_nCS0 | 10 | GND |
| 11 | SPI_SCK | 12 | GND |
| 13 | SPI_MOSI | 14 | GND |
| 15 | SPI_MISO | 16 | GND |
| 17 | RD_DCLK | 18 | GND |
| 19 | RD_DATA | 20 | GND |
| 21 | RD_DIR | 22 | SWCLK |
| 23 | nBOOT | 24 | SWDIO |

The board provides what the rack mainboard provides at the socket: I2C pull-ups, RD_DIR pulled
high (a bench host may drive it low to receive), series source termination on the SPI and
direct-mode lines for jumper leads, a BOOT button that pulls nBOOT low, the slot's 3.3 V from
the 5 V input with a removable link for measuring the radio's current (or feeding the slot from a
bench supply). A debug probe on pins 22 and 24 with GND and pin 3 as its target-voltage reference
programs a module on its carrier, so this board is the programming fixture for rack radios. A
microcontroller development board on the breadboard drives the slot as a bench host.

### 9. One contract for two radio chips

The FG23 module and the Si4463 module present the same castellations. On the FG23 the control SPI
carries a command protocol of the module's own firmware, nIRQ is a firmware GPIO, SDN holds the
SoC in reset, RD_DATA/RD_DIR/RD_DCLK reach the SoC's direct-mode pins through the direction
buffer, and the ID EEPROM tells the host which radio is fitted. On the Si4463, SPI carries the
chip's own command set, and nBOOT, SWCLK and SWDIO are unconnected. The host is arranged to
select the radio driver from the ID EEPROM.

## Variants and alternative embodiments

**Card formats.** In other embodiments the carrier is an M.2 card of another size (2230, 2242,
2260, 2280, 3042, 3030, 1216 solder-down) and key (A, B, E, M, or A+E / B+M), with power on that
key's standard power positions, ground on its standard ground positions and signals on its
no-connect, reserved or low-risk signal positions by the same rule; a full-size or half-size
mini-PCIe card; an SO-DIMM, DDR or other memory-module edge; an MXM, SMARC, Qseven or other
module edge; a custom card edge; or a board-to-board connector instead of a card edge. In one such
embodiment the card itself is the module: an M.2 2230 key-E card whose bottom-side fingers
double as solder pads, with everything a host needs on the even (bottom) side and only grounds,
reserved high-speed pairs and spares on the odd side, so the same card is either socketed or
reflowed flat with a bare ground pad under it. The carrier may hold one, two or more modules, may
carry the antenna connector or an RF trace to a card-edge RF pad, or may carry an ID EEPROM
instead of the module.

**Module packages.** In other embodiments the module is a land-grid-array (LGA) module, a
ball-grid-array (BGA) or system-in-package module, a module with castellations on two, three or
four edges, a module with half-hole castellations plus bottom pads, a module with pin headers, or a
module with an RF pad (and flanking grounds) on its edge instead of, or in addition to, its own
coaxial connector. Pitch 0.5 to 2.54 mm; any number of host pads from about 8 to 100. The host and
ground edges may be adjacent rather than opposite.

**Debug and boot.** In other embodiments the debug port is JTAG (TCK, TMS, TDI, TDO, optional
nTRST), compact JTAG (cJTAG, two-wire), SWD with SWO and nRESET, a UART or USB ROM bootloader, an
SPI or I2C ROM bootloader, or a single-wire debug interface; the debug pads may be on the host edge,
on any edge, or on bottom pads; series resistance 0 to 1 kohm, or level shifters, or a 3.0 V
probe reference. The boot-select line may be active high, may be read through a strap rather than a
buffer, may be multiplexed with another host line (such as the interrupt line or chip select) and
read only at reset, or may be replaced by a host command, a magic value in retained memory, a
watchdog-triggered fallback, or a timeout in which the bootloader waits for the host. The
bootloader protocol may be EZSP-SPI with XMODEM, another framed SPI protocol, UART XMODEM/YMODEM,
DFU, or a vendor protocol; the image format GBL, a signed raw image, or an encrypted image. A
host CPU may first-flash the radio by bit-banged SWD or JTAG, by a hardware SWD/JTAG master,
by a programmable I/O block, or by a UART bootloader, in the pack, the rack, a handheld
microphone transmitter or any other host that solders the module down.

**Radios.** In other embodiments the module carries any sub-GHz or microwave transceiver or
system-on-chip with a synchronous direct (raw bit) mode or a packet mode: other Silicon Labs EFR32
or Si446x parts, Semtech SX126x/SX128x/LR11xx, Texas Instruments CC1xxx/CC2xxx, Nordic nRF, Analog
Devices ADF70xx, Microchip AT86RF215, an RF transceiver with I/Q plus an FPGA modem (a wideband
OFDM or TDMA module); one, two or more radios per module (with a second chip select and interrupt);
with or without an external PA, LNA, T/R switch or switched filters; bands from 150 MHz to 6 GHz.

**Bus widths and signals.** In other embodiments the direct-mode path is two separate
unidirectional data lines instead of one bidirectional line with RD_DIR; two or four data lines
(dibit or multi-bit symbols per clock); a host-supplied bit clock; I2S or TDM audio to a module
with its own codec processor; a quad-SPI or SDIO data path; high-speed differential pairs (LVDS,
SerDes) for I/Q or a faster framed-bit link; a reference-clock input so the module locks to the
host; and a separate reset line for a module processor. The control bus may be SPI, I2C, UART or
SDIO. The supply may be 1.8 V, 3.0 V, 3.3 V or 5 V, regulated on the module or on the host.

**Host CPUs.** In other embodiments the host processor that drives the module, and that
programs soldered modules through their debug port, is any microcontroller, application
processor, DSP or FPGA (with a soft or hard processor), with the bit stream captured by a
programmable I/O block, a serial audio interface, a synchronous serial port, a timer-capture
peripheral, a flexible I/O peripheral, or FPGA logic; the debug master may be bit-banged GPIO, a
programmable I/O state machine, a dedicated SWD/JTAG controller or a USB debug bridge on the host.

**Products and mountings.** In other embodiments the same module serves, soldered or on a carrier,
a wireless in-ear monitor transmitter or receiver, a wireless microphone transmitter (handheld or
bodypack) or receiver, an intercom base station or beltpack, a wireless instrument system, a
stage box or mixing console with a wireless option, a telemetry or control link, or any other
product family that must share one certified radio between a space-limited and a serviceable
product. The carrier may hold the module on one side or both, may be a different card standard
on different hosts, and the module may also be mounted on a flex or rigid-flex tail or in a
socket of its own.

## Keywords

radio module; castellated module; one module soldered or socketed; module carrier card; M.2 key B; M.2 2242; card edge carrier; cross-insertion safe
pinout; solder-down or socketed module; SWD on castellations; serial wire debug; boot select pin;
nBOOT; nWAKE; EZSP SPI bootloader; XMODEM; GBL; in-system programming by host CPU; bit-banged SWD;
first flash without fixture; direct mode; synchronous data clock; RD_DIR; EFR32FG23; Si4463;
sub-GHz; wireless in-ear monitor; body-worn receiver; diversity; shield can; u.FL; ID EEPROM;
breadboard breakout
