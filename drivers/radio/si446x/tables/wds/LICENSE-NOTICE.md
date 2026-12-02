# Silicon Labs materials in this directory

The files in this directory and the ROM patch module generated from
`si446x_patch.h` (`drivers/radio/si446x/src/tables/patch_c2.rs`) are **not**
covered by the OpenStageRF AGPL-3.0 or commercial licenses.  The register
tables generated from the headers (`src/tables/gfsk*.rs`) contain chip
settings only, no Silicon Labs code, and are under the project licenses.

- `si446x_patch.h` is a Silicon Labs ROM patch for the Si446x C2 silicon,
  copied from a Wireless Development Suite (WDS) 3.2.11 installation.
- `radio_config_*.h` are WDS-generated radio configuration headers.
- `*.xml` are the WDS project files (our settings) that produced them.

The patch and the headers are Silicon Labs materials, provided under the
[Silicon Labs Master Software License Agreement](https://www.silabs.com/about-us/legal/master-software-license-agreement)
and redistributed here solely for use with Silicon Labs Si446x devices, as
that agreement requires.  Copyright in them, to the extent it exists, remains
with Silicon Laboratories Inc.  They are included so the modem tables can be
regenerated and reviewed; nothing in OpenStageRF's licensing grants any right
to them beyond what Silicon Labs grants, and they must be removed from any
redistribution that cannot accept those terms.  The patch module carries
`SPDX-License-Identifier: LicenseRef-SiliconLabs-MSLA` for the same reason.

`wds2rs.py` (the converter) and `mod.rs` are OpenStageRF code under the
repository licenses.
