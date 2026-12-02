---
title: "Firmware update of a modular wireless audio unit from one signed bundle: host A/B slots with self-confirmation, rollback on every part, I/O and radio modules updated through their slot interfaces, radio modules forced into their bootloader by a host-driven boot-select line and reflashed over their existing control lines, soldered radios recovered by the host's own debug-port programming, and compatibility decided by a versioned contract in each module's ID memory"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Firmware management of modular audio equipment, in particular a wireless audio transmitter (a
"rack") built from a host board, plug-in audio input/output modules and plug-in or soldered radio
modules, each of which may carry its own processor or FPGA, and its body-worn receivers
("packs"). The subject is how one release reaches every processor in such a system, how each part
recovers from a failed or unwanted update, and how the host decides which module firmware and
interface versions work together.

## Background and problem

A modular unit contains many independently programmable parts: the host processor, input modules
with microcontrollers or FPGAs, network-audio modules with vendor firmware, radio modules whose
radio chip runs its own firmware, and the receivers that work with the transmitter. Each part has
its own programming interface and its own failure modes. Updating them one by one with separate
tools invites mismatched versions; an update cut off by a power failure must not leave any part
unbootable; a module whose firmware is broken must still be recoverable, preferably without a
debug probe; and a module made later than the host, or by someone else, must be handled safely.

Radio modules add two problems. A radio system-on-chip with a corrupted application may no longer
answer the host, so the host needs a way to force its bootloader that does not depend on the
application; and a blank chip of that kind may have no ROM serial bootloader at all, so its first
image must go in over its debug port. When the module is soldered inside a sealed body-worn
receiver, no probe can reach it.

## Summary

- The release unit is **one signed bundle**: a manifest (bundle version, each component's image
  version, the hardware revisions each image accepts, the slot contract revision, and a
  compatibility matrix) plus the host image and every official module image, signed as a whole.
- The **host has A/B application slots**: a new image is written to the inactive slot, booted
  under a watchdog, and must confirm itself after its radio and audio paths are up, or the
  bootloader reverts to the other slot. The active image is never overwritten. A read-only
  factory slot and the processor's ROM recovery paths sit behind it. **Every part with firmware
  has a rollback path.**
- **Input/output modules** are updated through their slot interface (a bootloader on the slot's
  control bus, an FPGA configuration flash written over the slot's SPI, or an audio lane
  repurposed during the update), each confirming from its own A/B store or golden/primary images.
- **Radio modules** are forced into their bootloader by a **boot-select line (nBOOT)** that the
  host holds asserted while it releases the module from reset; the host then reflashes the module
  over the **existing control SPI and interrupt line**. One host line serves several modules,
  because only a module leaving reset reads it.
- **Soldered radio modules** are first-flashed and recovered by the **host processor acting as a
  debug-port programmer** on the module's debug lines (bit-banged SWD), with no fixture or probe.
- **Compatibility is decided by a versioned interface contract** read from each module's ID
  memory (interface version implemented and minimum version still supported), independently of
  the module's firmware version.
- **Storage tiers**: a 64 MB QSPI NOR flash on the host holds code, the host A/B images, the
  official module images, a recovery image and configuration; an optional internal microSD card
  holds every version, logs, web assets and third-party module firmware; a USB-C dual-role port
  brings updates in (device mode, or host mode from a USB drive) and offers the processor's ROM
  serial download for recovery.

## General form of the method

1. Package a release as one bundle: a manifest naming the bundle version, each component's image
   and version, the hardware revisions each image accepts, the interface contract revisions, and
   compatibility constraints between components; plus every image. Sign the bundle as a whole.
2. On the host, verify the signature against the keys the unit trusts and check the manifest
   against the hardware present (host revision, module types, hardware revisions and contract
   versions read from each module's identification memory); refuse a bundle that does not fit.
   Stage the whole bundle before applying any part of it.
3. Update the host by writing its new image into the inactive of two application slots, marking
   it to try, and resetting under a watchdog; the new image confirms itself only after its
   critical paths are running, otherwise the bootloader returns to the previous slot. Never
   overwrite the running image. Keep settings in a versioned store that newer images migrate
   forward without touching unknown fields.
4. For each module, decide from its identification memory whether it is compatible (a common
   interface version exists) and whether its firmware is older than the bundle's; then update it
   through its own slot interface: a bootloader on the slot's existing control bus for a module
   with a microcontroller, a configuration-flash write over the slot's SPI for an FPGA module, or a
   vendor updater for a vendor-managed module. Each module keeps its own two images (or a golden
   and a primary image) and confirms the new one itself.
5. For a radio module with its own processor, drive a boot-select line to its active level while
   releasing that module from reset, so its resident bootloader starts instead of the application;
   send the image over the module's existing control bus and interrupt line in the bootloader's
   protocol; then reset the module with the line inactive. A boot-select line read only at reset
   lets one host line serve several modules.
6. For a radio module soldered to the host, wire its debug port to the host processor, which
   programs it directly (first flash of a blank chip, including its bootloader, and recovery of a
   module whose bootloader is damaged); for a socketed radio module, use a breakout board with the
   same socket as the programming fixture.
7. Update receivers over the air from the host (block by block into an inactive slot, with the
   same confirm-or-revert rule) or over a local port, with the stream format versioned so that a
   receiver on an older firmware keeps working for at least one release.
8. Provide a rollback path for every part: the previous slot, a factory image, a bundle that
   installs an older version, the module's own golden image or resident bootloader, the host's
   stored copy of the previous module image, and finally the processor's ROM bootloader or the
   debug port.

**Each of the following is also disclosed on its own and in any combination:**

- One signed bundle for a modular audio unit holding the host image and every module image with a
  manifest and compatibility matrix, applied atomically by default and per component within the
  manifest's compatibility check on request.
- A host image that must confirm itself only after its radio and audio paths are up, with the
  bootloader reverting on the watchdog reset otherwise.
- A user-held signing key that the unit is told to trust once over a local port, so owners can
  install their own builds, with a read-only factory image restored by holding the power switch at
  boot.
- Deciding module compatibility from a versioned interface contract in the module's ID memory
  (implemented and minimum-supported versions), separately from its firmware version: run as is,
  update, run negotiated down, or refuse with a message.
- A boot-select line on a radio module's host interface, active low with a pull-up on the module,
  read only at reset, driven by the host while it releases that module's reset, so one host line
  forces the bootloader of exactly the module being released.
- Reflashing a radio module's processor over the same SPI and interrupt lines the host uses to
  control it in operation, with no extra pins beyond the boot-select line.
- A host processor that bit-bangs SWD to program the radio modules soldered to it, for first
  flash and recovery, with no fixture.
- Storage tiers for a modular unit: an always-present NOR for code, A/B, official module images,
  recovery and configuration; an optional user-supplied card for bulk history, logs, assets and
  third-party module firmware; a USB dual-role port for updates and ROM recovery.
- Modules that boot from their own on-module storage, so the host need not hold a module's
  firmware to run it and third-party modules are not limited by host flash; a module-type
  identifier registry with an official and a community range; compatibility keyed on the type
  identifier, so a module type that did not exist when the host shipped needs no host change.

## Detailed description (one embodiment)

The embodiment is a rack-mounted wireless IEM transmitter with two rear input-module slots and two
radio sockets, and its two-radio body-worn receivers. The update system described here is a
design; the parts named as measured or checked are marked as such.

### 1. The parts and their update paths

| Part | Firmware | Update path | Rollback path |
|---|---|---|---|
| Host (rack) processor | application in A/B slots, bootloader, persist store | bundle over USB or Ethernet, or from a USB drive or card | other slot; factory slot; ROM serial download; boot from a card |
| Analog input module, console-link input module | none (ID EEPROM only) | none | none needed |
| Module with a microcontroller | own A/B in its own flash | bootloader on the slot's control bus; image over the bus or a repurposed audio lane | its other slot; host's stored image; its debug port |
| FPGA module (for example an AES50 card) | golden and primary bitstreams in its own configuration flash | configuration flash written over the slot's SPI (or JTAG) | golden bitstream; its JTAG port |
| Network-audio module with vendor firmware | vendor-managed | the vendor's own updater, linked from the configurator | the vendor's mechanism |
| Radio module with a radio SoC | resident bootloader plus radio application | nBOOT + bootloader over the control SPI and nIRQ | host's stored previous image through the bootloader; debug port (SWD) |
| Radio module with a plain transceiver | none (the host loads its configuration tables) | none: the RF configuration is a fixed table in the host's signed image | host image rollback |
| Receiver (pack) | A/B application | over the air from the rack, or USB-C from the configurator | other slot; factory copy where flash allows; processor's ROM USB bootloader |

### 2. The bundle and its manifest

One file holds:

| Part | Content |
|---|---|
| Manifest | bundle version; per component: image version, the hardware revisions the image accepts, the interface contract revision it implements; a compatibility matrix (for example "host version X needs FPGA gateware version Y or later") |
| Images | host application; each official module's firmware or gateware; receiver application; radio-SoC application (and its bootloader image, for first flash) |
| Signature | over the whole bundle |

Image sizes that set flash sizing: host application about 1 MB; module microcontroller images
0.1-0.5 MB each; an FPGA bitstream 1-4 MB.

Rules:

- The rack refuses a bundle whose signature or hardware list does not fit.
- **Downgrades are allowed**: a bundle is just a version, so a bad release is undone by installing
  the previous bundle by the same path.
- The whole bundle is staged and verified before any part is applied. (Streaming and applying one
  module image at a time needs less flash but gives up verify-the-whole-bundle-first; staging is
  preferred.)
- The configurator (a web interface served by the rack) shows the rack and each connected
  module's current and available versions and reports progress per component (rack, radio
  modules, receivers as they come into range, modules with firmware). The default action brings
  everything to the bundle's release; an advanced action applies one component (for example new
  gateware without touching the rack), always within the manifest's compatibility check. Nothing
  needs a bootloader button, a drive letter or a particular order.

**Open firmware and owners' keys.** The firmware sources are open; the signing key is kept private. Signing exists
so a unit installs only what its owner chose. An owner who builds their own firmware signs their
own bundle with their own key and tells the rack to trust that key once, over USB (the same step
provisions a rack that has never seen a bundle); their bundles then install like stock ones. A
stock bundle installs over a custom one. A third, read-only **factory slot** holds the last stock
host image the unit shipped or was updated with; holding the power switch at boot restores it, so
no custom build, however broken, needs a debug probe to undo.

### 3. Host A/B with self-confirmation

```
tier-1 flash contents (order is only an example):
    | bootloader | slot A | slot B | factory (read-only) | persist store | module images | recovery |

update host:
    write new image to the inactive slot          # running image untouched; a power cut costs nothing
    verify it against the manifest
    mark inactive slot "try once"; reset
bootloader:
    if a slot is marked "try once": clear the mark, start it, arm the watchdog
    else start the slot marked active
new image:
    bring up the radio and audio paths
    if they run within the time-out: mark own slot active ("confirm")
    else: do not confirm; the watchdog resets; the bootloader starts the previous active slot
power switch held at boot:
    bootloader starts the factory slot
```

Settings live in the persist store with a schema version: an image migrates the store forward and
never touches fields it does not know, so a rollback still reads its own fields.

### 4. Storage tiers

| Tier | Medium | Holds | Notes |
|---|---|---|---|
| 1 | 64 MB QSPI NOR on the host (in a package other than SOIC-8; 4-byte addressing, set in the processor's flash configuration block) | executable code (execute in place), the host A/B slots, the official module images of the current bundle, a recovery image, configuration | always present, fast, tested; enough for the essentials with headroom. A NOR larger than 64 MB is justified only for a build with no removable media at all |
| 2 | optional internal microSD socket on the processor's SD host controller (4-bit) | every firmware version, logs, web-interface assets, community and third-party module firmware | ships empty; nothing required lives here; inside the case, so a touring unit has no exposed card; the processor's boot ROM can boot from this card, so a card is also an unbrick path |
| 3 | one USB-C dual-role port | device mode: configuration from a laptop and the processor's ROM serial-download recovery; host mode: update from a USB flash drive (mass-storage host plus FAT reader) | one connector, with a small role/orientation controller and a VBUS switch that sources 5 V only when hosting; an optional rear microSD offers the same no-network path |

So field updates work with no network: from the configurator over USB or Ethernet, from a USB
drive, or from a card.

### 5. Input/output modules

Every input/output slot carries, besides audio lanes and clocks, an I2C bus with the module's ID
EEPROM, a presence pin, a reset line held asserted by the host's pull-down, an interrupt, an SPI
port and spare GPIO (the slot is described in its own disclosure).

- **Identification and contract.** The ID EEPROM holds: module type identifier, hardware
  revision, firmware version, capabilities, the **interface (contract) version** it implements and
  the **minimum interface version** it still supports.
- **Negotiation** on insertion or at boot: the host takes the highest interface version both
  sides understand. Because the slot interface is stable, the version changes only on a breaking
  change, so most swaps and updates are transparent.

```
on module present:
    read ID: type, hw_rev, fw_ver, if_ver, if_min
    common := min(host_if_ver, if_ver)
    if common < max(host_if_min, if_min): refuse with a message ("module needs a newer host")
    elif if_ver > host_if_ver: run at `common` (negotiated down)
    else: run at `common`
    if bundle holds a signed image for `type` newer than fw_ver and accepting hw_rev:
        offer it, or apply it by policy
```

- **Microcontroller modules** expose a small bootloader on the slot's existing control bus (I2C,
  SPI or UART; no extra pins): the host reads ID and version, holds the module in reset, streams
  the image (over I2C, slowly, minutes for a large image, acceptable once per release, or over one
  audio lane repurposed for the update), and the module writes it to its inactive slot and confirms
  from its own A/B store.
- **FPGA modules** (the wideband radio module and FPGA input cards) are updated by writing their
  SPI configuration flash over the slot's SPI; the FPGA keeps a golden and a primary bitstream, and
  falls back to the golden one if the primary fails to configure.
- **Modules without firmware** (analog, AES3-receiver console links) carry only the ID EEPROM.
- **Vendor-managed modules** (an audio-network module) are updated through the vendor's own
  mechanism, which the configurator links to rather than wraps.
- **Open module ecosystem.** Modules boot from their own on-module storage (an FPGA card's
  configuration flash already does), so the host does not need a module's firmware to run it and
  the ecosystem is not bounded by host flash. A module-type identifier registry, with an official
  range and a community/experimental range (in the manner of USB vendor and product identifiers),
  prevents collisions. Third-party firmware arrives by web-interface upload, USB drive, card, or the
  module's own debug or DFU port, with compatibility keyed on the module type identifier, so a
  module type that did not exist when the host shipped needs no host firmware change.
- **Debug port on every processor board.** Every board with a processor or FPGA (host, input
  modules) carries one standard debug/program connector: the JTAG superset (TCK/SWCLK, TMS/SWDIO,
  TDI, TDO, nRST, GND, VTref) on a 6-7 pin, 1 mm pitch connector, so one probe serves ARM
  microcontrollers over SWD and FPGAs over JTAG. It is the bring-up and factory path; field updates
  use the slot's bus. (Radio modules are the exception: see section 6.)

### 6. Radio modules

The product radio module carries a sub-GHz radio system-on-chip that runs its own small firmware
(radio set-up, synchronous direct mode, channel, power and RSSI commands over the control SPI). Its
host interface (the module's castellations, the same on a body-worn receiver and on the rack's
carrier card; described in its own disclosure) includes the control SPI (SCK, MOSI, MISO, chip
select), nIRQ, SDN (shutdown/reset, active high, pulled up on the module so the chip stays in
reset until the host speaks), nBOOT, I2C to the module's ID EEPROM, and two debug lines (SWCLK,
SWDIO) on castellations in the module's ground edge.

**Bootloader and protocol (checked against the chip vendor's SDK source).** The module uses the
vendor's production SPI bootloader of the "NCP EZSP SPI" type (Silicon Labs AN711) for Series 2
chips:

| Bootloader signal | Module line |
|---|---|
| 4-wire SPI | SPI_SCK, SPI_MOSI, SPI_MISO, SPI_nCS0 |
| nHOST_INT (radio to host) | nIRQ |
| nWAKE (host to radio), also the bootloader's activation pin: read at reset, active low, internal pull-up | nBOOT |

The image is a GBL file sent in XMODEM blocks inside EZSP-SPI frames. The bootloader stays resident
and refuses to start an invalid image.

**nBOOT.** Active low, 100 kohm pull-up on the module, buffered on the module to the chip's
bootloader activation pin. It is read only as the chip leaves reset, so:

```
force_bootloader(module):
    drive module.SDN high               # hold this radio in reset
    drive nBOOT low                     # shared host line
    drive module.SDN low                # release this module only; it reads nBOOT low
    release nBOOT                       # module pull-up returns it high
    EZSP-SPI on the module's control SPI, nIRQ = nHOST_INT, nBOOT = nWAKE
    send the GBL image as XMODEM blocks inside EZSP-SPI frames
    pulse module.SDN with nBOOT high    # restart into the new application

normal_boot(module):
    leave nBOOT high (or open); drive module.SDN low
```

- One host line drives every module's nBOOT: the rack uses one processor pin for both radio
  sockets; the body-worn receiver one pin for both soldered radios. The other module sees nBOOT
  toggle during a handshake, so the radio application ignores that pin while running.
- An open nBOOT boots normally, so a host that does not implement it still works, and a module
  with a plain transceiver leaves it unconnected.
- No pins are added beyond nBOOT: the image travels over the SPI and interrupt line the host uses
  for radio control in operation.
- On the rack's carrier card nBOOT sits on a finger where a standard card of that socket type has
  a high-speed data line, so the carrier stays safe if crossed with a standard card or host.

**Rollback.** The radio module's resident bootloader is not overwritten by an application update.
A module whose new application misbehaves is forced into its bootloader with nBOOT and given the
previous image, which the host keeps among the official module images in tier 1 (or any version
from tier 2). Where the module's flash holds two application images, it keeps A/B like the other
parts.

**First flash and recovery by the host's own debug-port programming.** A blank chip of this kind
has no ROM serial bootloader, so every module needs its debug port once, to load the SPI
bootloader (and an application).

- **Soldered radios (body-worn receiver).** Each module's SWCLK and SWDIO go to two GPIOs of the
  receiver's processor (four GPIOs for two radios, plus the one shared nBOOT). The receiver's
  firmware is arranged to act as an SWD programmer, bit-banging the SWD protocol on those GPIOs (or
  using a programmable I/O block), with SDN as the target reset. It thus loads the bootloader and
  radio application into blank modules at the factory and re-flashes a module whose bootloader
  itself is damaged. No fixture or probe touches the receiver; test pads on the same lines are the
  fallback.

```
receiver_radio_bringup(radio):
    if not ezsp_bootloader_answers(radio):            # force_bootloader() fails
        swd_attach(radio.swclk, radio.swdio, reset = radio.sdn)
        swd_flash(radio, bootloader_image + radio_application_image)
    elif radio_application_version(radio) < bundled_version:
        force_bootloader(radio); send the image
```

- **Socketed radios (rack).** The carrier card brings SWCLK and SWDIO to two of its fingers; the
  rack's host board leaves them unconnected. Rack radios are first-flashed on their carriers in a
  bench breakout board with the same socket, which serves as the programming fixture; field
  updates in the rack go over SPI with nBOOT.
- The module's 100 ohm series resistors at the chip limit the current if a host drives these
  lines; a 3.3 V programmer on these 3.0 V lines is at the chip's absolute maximum, so a 3.0 V
  probe reference or a level shifter is the safer choice.

**Radio module ID memory.** The radio module's ID EEPROM (I2C address 0x50) names the contract
revision the module was built to and identifies the radio, so the host selects the driver (radio
SoC with its own command protocol, or plain transceiver with the chip's command set) and the
image the bundle holds for that module type. The same rules as the input slot apply: the host
drives nothing on a pin it does not implement, a module leaves unimplemented pins open, later
revisions give meaning only to reserved pins. A radio module whose contract the host cannot serve
is refused with a message rather than driven.

### 7. Receivers

- **Over the air.** The rack sends a receiver image block by block; the receiver writes it into
  its inactive slot while audio keeps running (the transfer uses spare block capacity or a
  maintenance mode the operator starts), verifies it, and boots it with the same
  confirm-or-revert rule as the host.
- **Locally.** Over the receiver's USB-C port from the configurator, for a receiver not in range.
- **Format compatibility.** The stream format is versioned in its header and the rack keeps the
  previous format for one release, so a receiver on an older firmware still receives audio.
- **Last resort.** The receiver processor's ROM USB bootloader.
- The receiver also carries the radio-SoC images it needs for its own soldered radios (section 6).

### 8. Other processors in the host

The host processor that runs updates and the web interface needs a programming link to any second
processor on the host board (for example SWD or a UART bootloader), in addition to each module
slot's programming bus and the radio link to the receivers. Its I/O budget is planned for all
three.

## Variants and alternative embodiments

- **Bundle.** In other embodiments the bundle is a tar, zip, CPIO or custom container, or a
  signed manifest pointing to separately hashed images; the signature is Ed25519, ECDSA (P-256,
  P-384), RSA-PSS or a hash-based scheme, over the whole file or over a manifest of image hashes;
  images may also be encrypted; the compatibility matrix may be per image, per pair of
  components, or a set of version ranges; the bundle may be delta-encoded against the installed
  version.
- **Delivery.** In other embodiments the bundle arrives over Ethernet, Wi-Fi, USB device or host
  mode, a memory card, a serial port, a phone app, a cloud service polled by the unit, or from
  another unit of the same system; it may be pushed to several units at once.
- **Host slots.** In other embodiments the host uses A/B slots in internal flash, external NOR,
  NAND, eMMC or a card; a single slot plus a recovery image; three or more slots; confirmation by
  a heartbeat from the application, by a successful audio frame count, by an operator action or by
  a time-out; rollback triggered by a watchdog, a boot counter, a brown-out flag or a failed
  self-test; the factory image restored by a button, a jumper, a USB command or a sequence of power
  cycles.
- **Storage.** In other embodiments tier 1 is 8 MB to 1 GB of NOR or NAND (SPI, QSPI, octal or
  parallel); tier 2 is eMMC, a soldered SD NAND, a removable card, a USB stick left inside, or
  absent; tier 3 is USB-A host, USB-C device only, Ethernet only, or a serial recovery header.
- **Module update transport.** In other embodiments a module image is sent over I2C, SPI, UART,
  CAN, USB, a TDM or I2S lane repurposed during the update, JTAG or SWD forwarded by the host, or
  the network port of a network module; FPGA modules may be configured directly into the FPGA from
  the host at each boot (no module flash), with the golden image in the host; module bootloaders
  may use XMODEM, YMODEM, DFU, a vendor protocol, or a simple block-write protocol with a CRC or
  hash per block.
- **Boot select.** In other embodiments the boot-select line is active high, multiplexed with
  another host line (an interrupt or chip select) and read only at reset, one line per module, a
  strap read through a buffer or a resistor, a host command to the running application, a magic
  value in retained memory, a watchdog-triggered fallback into the bootloader, or a bootloader that
  waits a short time for the host after each reset.
- **Debug-port programming by the host.** In other embodiments the host programs modules by
  bit-banged SWD or JTAG, by a hardware SWD/JTAG controller, by a programmable I/O state machine,
  by cJTAG or a single-wire debug interface, or through a module's ROM UART/USB bootloader; the
  host may be a body-worn receiver, a handheld or bodypack transmitter, a rack, or any unit that
  solders radio modules down.
- **Contract negotiation.** In other embodiments the ID memory holds a capability bitmap instead
  of or beside version numbers; the host picks the highest common version, a version chosen by
  policy, or refuses any mismatch; the ID memory is an EEPROM, OTP, a reserved flash sector, a
  register file inside a module processor, or a strap/resistor code with the version implied by
  the type; records may be signed.
- **Receivers.** In other embodiments receivers are updated by a broadcast carousel that repeats
  the image so a one-way receiver fills any missing blocks on a later pass, over a separate
  configuration radio, over USB or a docking contact, or from a memory card; receivers keep A/B or
  a single slot plus a ROM bootloader.
- **Products.** In other embodiments the method applies to wireless microphone receivers,
  intercom base stations and beltpacks, mixing consoles with option cards, stage boxes, digital
  snakes, amplifiers, audio interfaces and any modular equipment whose modules carry processors or
  FPGAs and whose radios carry their own firmware.

## Keywords

firmware update; signed bundle; manifest; compatibility matrix; A/B slots; rollback; watchdog
confirm; factory image; owner signing key; modular audio equipment; plug-in module update; module
bootloader; FPGA golden image; versioned interface contract; ID EEPROM; module type registry;
radio module bootloader; boot select pin; nBOOT; nWAKE; EZSP SPI bootloader; XMODEM; GBL; SWD
bit-bang; in-system programming by host; QSPI NOR; microSD; USB-C dual role; over-the-air update;
wireless in-ear monitor
