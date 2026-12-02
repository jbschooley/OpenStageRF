# Si4463 modem tables

The Si4463's receive chain (IF, decimation, bit-clock recovery, AFC, AGC,
channel filter coefficients) is configured by a few hundred property bytes
that Silicon Labs' **Wireless Development Suite (WDS)** computes for a given
modulation, symbol rate, deviation and crystal.  The driver does not compute
them; it loads a WDS-generated table verbatim (`Si446x::load_table`) and then
overrides the parts it owns: frequency, deviation, data rate, PA level, GPIO
functions, packet handler lengths, interrupts.

## Generating a table

1. Install WDS 3 (Windows; it is not known to run under Wine).
2. Start Simulation → chip **Si4463**, revision **C2A** (the AS10-M4463D-SMA
   and the Ebyte E30-400M20S both carry rev C2 silicon; check `PART_INFO`).
3. Radio Configuration Application → **Standard Packet TX/RX**.
4. Frequency and power: crystal **30 MHz**, base frequency in the module's
   band (470.000 MHz for the 470 modules), channel step 0.
5. RF parameters: modulation, symbol rate, deviation and RX bandwidth for
   the mode you want (`PLATFORM_PLAN.md` §3.7 / §4.6: 4-GFSK at 500 ksym/s
   is the primary target; 2-GFSK at 100 kb/s is a sane first bench).
6. Packet: preamble 5 bytes (4-GFSK needs 40–48 symbols), sync word 2 bytes,
   field 1 = payload, CRC on.
7. Generate Source → save `radio_config.h`.

Convert the header with the script in this directory:

```bash
python3 drivers/radio/si446x/tables/wds2rs.py table radio_config.h \
    --out drivers/radio/si446x/src/tables/gfsk2_100k_50k_30m.rs
```

and list the module in `src/tables/mod.rs`.  The file name says what the
table is (`<mod>_<symbolrate>_<deviation>_<xo>`); the WDS input-data block is
kept in the module doc.  The output is what `load_table` expects: `len, cmd,
args…` records ending in a zero length, `POWER_UP` first, and the loader
checks its crystal against the driver's.

## The ROM patch

WDS 3.2.x generates C2 configurations for a **ROM patch**: the array starts
with `SI446X_PATCH_CMDS` from `si446x_patch.h` and `POWER_UP` carries boot
option 0x81 (bit 7 = patch loaded).  WDS does not write that file next to the
custom header; it ships in the WDS install directory (every copy in the 3.2.11
install is identical: `SI446X_PATCH_ROMID 03`, `SI446X_PATCH_ID 27`, 265
eight-byte lines) and in a full project export.

The patch is the one piece of Silicon Labs code here, so it lives in its own
module with its own license (`src/tables/patch_c2.rs`, from
`wds2rs.py patch si446x_patch.h`), and the tables are written **without** it,
boot option 0x01.  `Si446x::load_table_with(Some(&patch_c2::PATCH), table)`
sends the patch lines first and sets the bit again, which is what WDS
intended; `load_table(table)` boots the plain ROM.  The packet adapter does
the former for every bench config and refuses a chip whose
`PART_INFO.rom_id` is not the patch's (the bench profiles log it).  What the
patch changes is not documented.

## What the driver sets on top of a standard-packet table

WDS's "Standard packet" projects leave the packet handler's field lengths and
CRC to the host.  `osrf-phy-si446x-packet` writes them after loading: one
field of `payload_max` bytes, whitening on, CRC-16 CCITT seeded with ones,
checked on receive.  It also re-writes the frequency, deviation, data rate and
PA level from its config, so those must match what the table was generated
for (`Si446xConfig::BENCH_470` matches `gfsk2_100k_50k_30m`, including WDS's
choice of TXOSR 20).

## Tables

| module | modulation | rate | deviation | notes |
|---|---|---|---|---|
| `gfsk2_100k_50k_30m` | 2-GFSK | 100 kb/s | 50 kHz (index 1) | bring-up; TXOSR 20; `Si446xConfig::BENCH_470` |
| `gfsk2_500k_125k_30m` | 2-GFSK | 500 kb/s | 125 kHz (index 0.5) | bench only (cannot meet the WMAS mask), RX filter 741 kHz; `BENCH_470_500K` |
| `gfsk4_330k_124k_30m` | 4-GFSK | 330 ksym/s = 660 kb/s | inner 41.25 kHz, outer 123.75 kHz (index 0.25) | **`narrow` carrier** at a declared ~0.9 MHz, RX filter 594 kHz; `NARROW_470` |
| `gfsk4_500k_250k_30m` | 4-GFSK | 500 ksym/s = 1 Mb/s | inner 83.3 kHz, outer 250 kHz (index 0.33) | first `dual` table, RX filter 916 kHz; `DUAL_470_H33`; 10 dB short of the WMAS mask at 1.2 MHz in simulation |
| `gfsk4_498k_187k_30m` | 4-GFSK | 498 ksym/s = 996 kb/s | inner 62.5 kHz, outer 187.5 kHz (index 0.25) | **`dual` carrier** at a declared 1.3 MHz, RX filter 916 kHz; `DUAL_470_H25` = `DUAL_470` |
| `gfsk4_498k_150k_30m` | 4-GFSK | 498 ksym/s | inner 50 kHz, outer 150 kHz (index 0.20) | mask alternative at 1.2 MHz, RX filter 825 kHz; `DUAL_470_H20` |

All of them: 470 MHz, 30 MHz crystal at 10 ppm, AFC on, high-sensitivity
filter, RSSI latched at sync, generated for the C2 patch.  The symbol rate the
stream framing needs is 498 ksym/s (`core/stream`, 332 bits per block); see
`docs/regulatory/wmas_mask_check.md` for why the deviation came down.  The WDS project files
(`.xml`, reloadable in WDS) and the headers they produced are kept in `wds/`
so any table can be regenerated or tweaked; `si446x_patch.h` there is the
patch every copy in the WDS 3.2.11 install matches.

Licensing: the WDS files in `wds/` and the patch module are Silicon Labs
materials outside the OpenStageRF licenses (`wds/LICENSE-NOTICE.md`;
`patch_c2.rs` carries `LicenseRef-SiliconLabs-MSLA`).  The tables are chip
settings under the project licenses.

What the headers taught the driver (pinned by host tests): `MODEM_DATA_RATE`
is the **symbol** rate × TXOSR (so 4-GFSK at 1 Mb/s writes 500 k × 10), and
`MODEM_FREQ_DEV` holds the **outer** deviation for 4-level FSK, rounded to
nearest.
