# Rack settings storage

D70: normal reboot and firmware updates preserve applied device settings.
Unapplied panel drafts do not become device settings.

## Mix identities and capacity

`osrf_link_mode::MAX_RACK_MIXES` is16 and is shared by the API and storage.
The record contains sparse entries keyed by stable rack mix ID0..15, not a
fixed count copied from the current carrier layout. All active counts1..16 are
representable. Reducing the active count retains inactive definitions; adding
mixes does not shift the IDs or overwrite other mixes' configuration.

Mono/stereo layout and each radio's admitted capacity remain independent. This
does not make the current two-mix Teensy bench process16 mixes or expand the
on-air layout registry. Stored fields currently cover the implemented controls:
mix name, input pair, master gain and mute. The future full send matrix and
editable layout need their own fields/runtime implementation; they are not
silently represented by the input-pair shortcut.

## Keyed bank format (current)

`core/persist/src/keyed.rs` stores arbitrary ASCII keys (1–63 bytes) and
variable-length opaque values. Each entry has its own `u16` value-schema version;
firmware decodes only the settings it understands. Examples:

```text
system/network
radio/00/frequency
input/03/configuration
mix/00/name
mix/00/configuration
mix/00/sends
preset/rehearsal
```

These are namespaces, not a preallocated struct. Adding a key, changing an entry's
length, or storing another mix ID does not change the store format. Application
code still validates supported settings and keeps bounded typed state in RAM;
unknown keys are not exposed as executable behavior. The current runtime/API
supports 1–16 mix IDs, independently of what keys the store can represent.

Entries are sorted by key and encoded as `key_len:u8, reserved:u8, version:u16,
value_len:u32, key[key_len], value[value_len]`, all integer fields little endian.
Values may contain another versioned structure (e.g. a send list, CBOR document or
TLV object); no particular inner encoding is required by this store. Existing
names use eight padded bytes, and mix configuration v1 is left/right input IDs,
signed little-endian gain in 0.1 dB, and mute 0/1 (five bytes).

Two 32 KiB banks contain complete snapshots. A 256-byte header identifies the
format/generation; a separately checksummed 256-byte commit footer records the
used length, entry count and payload CRC32. The footer is programmed **last**.
Only a complete, CRC-checked snapshot is selected at boot. Generation comparison
supports wrapping. The current bank remains intact while its replacement is
written into the other bank. A multi-key patch (including deletions) commits
atomically; there is no intermediate state with half the patch applied.

Unknown keys, value versions and values are streamed directly from the current
bank into the replacement using page-sized buffers. They are not constrained by
the old 128-byte RAM retention buffer. A source CRC is checked before copying;
unsupported store formats and invalid known value versions disable automatic
writes. Capacity/invalid-patch errors leave the previous snapshot intact.

This is flexible **shape**, with bounded capacity: one snapshot has 32,256 bytes
for all encoded entries, including key/header overhead. Growing beyond that
requires a larger reserved region or another backend; it does not require changing
how settings are addressed. RAM use does not scale with unknown value sizes.
Two-bank copying trades extra erase/write work for simple transaction recovery;
manual configuration saves are coalesced at one-second checks. It is not intended
for telemetry recording or continuously changing meter data.

## Teensy4.1 allocation and migration

| Range | Use |
| --- | --- |
| `0x7C0000..0x7C2000` | Read-only schema1/2 journal (128-byte records) |
| `0x7C2000..0x7C4000` | Read-only schema3 journal (512-byte TLV records) |
| `0x7C4000..0x7CC000` | Keyed bank A (32 KiB) |
| `0x7CC000..0x7D4000` | Keyed bank B (32 KiB) |
| `0x7FF000..0x800000` | Factory recovery — never touched |

The allocation lies within HalfKay's update-preserved EEPROM area. It is
exclusively OSRF-owned: do not use Arduino EEPROM emulation in the same region.
Normal uploads preserve it; factory restore/full external erase is a separate
operation. Serialization/flash maintenance runs from RAM and yields during flash
BUSY waits, leaving audio/radio interrupts enabled.

With no keyed bank, boot reads the latest schema3 record, falling back to schema2
or names-only schema1. Known fields become stable keyed entries; opaque schema3
extensions are retained under `legacy/schema3/extensions` with value version3.
The first background transaction writes into the new banks, leaving all legacy
source sectors untouched. An interrupted migration can retry from those sources.
After migration, keyed banks take precedence and legacy records are not reapplied.

The implemented controls persisted today are names, input pairs, master gain/mute,
and explicit panel radio-frequency Apply requests **after** the PHY accepts the
retune. Diagnostic/scan frequency changes do not request a persistent setting.
Boot validates a saved frequency against the same band/whole-carrier floor checks
before using it. An absent saved frequency uses the compiled profile. Other radio
controls, editable mono/stereo layouts and full send matrices still need their
runtime implementations; the store has namespaces/capacity for them, not fake
values standing in for unsupported features.

A save log confirms durability. Panel “Applied” means observed running state;
a power cut before the background save can still lose the latest change while
retaining the previous committed transaction. Unapplied drafts are never saved.

Sources: [PJRC loader behavior](https://www.pjrc.com/teensy/td_code_security.html),
[PJRC EEPROM allocation](https://github.com/PaulStoffregen/cores/blob/master/teensy4/eeprom.c).

## Validation

Host tests cover variable-length values above 512 bytes (including an opaque
12 KB value), per-entry versions, stable/inactive mix IDs, multi-key update/delete,
CRC fallback, unknown formats, capacity rejection, legacy records and interrupted
replacement. The RAM flash tests interrupt each erase/program operation at every
page-prefix length, reopen the store, and require an entirely old or entirely new
transaction before checking a retry.

Hardware evidence and exact installed artifact hashes are recorded separately in
`docs/ui/PICO_RACK_IMPLEMENTATION.md` and the referenced `target/` run manifests.
The current physical rack has two active mixes; simulation of sixteen metadata
entries does not qualify sixteen simultaneous audio mixes.

Measured 2026-10-22: the untouched latest legacy record4 and keyed generation1
matched at Mix69/input0/1/0dB/MuteOff. Migration, multiple changed firmware uploads
and a final maintenance/restore cycle retained that state without settings commands.
The earlier−12dB test snapshot was record3, not the latest legacy value. Exact
hashes, raw logs, the initial fixture-assertion failure and read-only audit evidence
are documented in `docs/ui/PICO_RACK_IMPLEMENTATION.md` (D71 section).
