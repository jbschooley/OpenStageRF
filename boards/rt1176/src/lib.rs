// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]

//! The i.MX RT1176 board layer: what an RT1176 application needs that the HAL does not give it
//! for this chip, and the two boards' pin maps.
//!
//! * [`pads`]: which pad carries which peripheral signal, in which ALT mode, with which input
//!   (daisy) select -- copied line by line from NXP's MCUXpresso SDK `fsl_iomuxc.h` for the
//!   MIMXRT1176 and cross-checked at compile time against `imxrt-iomuxc`'s pad addresses.
//!   `imxrt-iomuxc` 0.3 implements only a handful of peripheral functions for the 1170 (LPI2C5 on
//!   LPSR_04/05, LPSPI1 on AD_28..31, LPUART1, FlexIO), none of the SAI ones, and its pad-control
//!   `Config` encodes the 1060's register layout, so neither its `prepare()` functions nor its
//!   `configure()` fit here.
//! * [`pinmap`]: `visioncb` (SoMLabs' VisionCB-RT1176-STD v1.2 carrier) and `osrf_mainboard` (our
//!   half-rack mainboard, OpenStageRF-Hardware `design_review_package/CONTRACTS.md` sections 0
//!   and 1 and `tools/imxrt1176_pins.py`).  Both are compiled into every build of this crate, so
//!   both maps' compile-time checks always run; an application picks one.
//! * [`clocks`]: clock roots, LPCG gates and the audio PLL, by register (imxrt-hal's 1170 CCM
//!   support is clock gates and clock outputs only).
//! * [`core_clock`]: the Cortex-M7 at 798 MHz (ARM PLL, core supply in overdrive, forward body
//!   bias), NXP's `BOARD_BootClockRUN_800M` for the M7 alone.
//! * [`fcb`]: the FlexSPI configuration block for the VisionSOM's QSPI NOR (Winbond W25Q128FW).
//! * [`image`]: the checks a flat boot image passes before the USB updaters write it (FCB, IVT,
//!   boot data, our image tag).
//! * [`sdram`]: the VisionSOM's 64 MiB SDRAM on the SEMC (the vendor DCD's set-up with our own
//!   clock and refresh) and a stepwise memory test.
//! * [`zimage`]: the compressed update path (`b"OSRFUPD2"`): a deflated image verified by a
//!   full inflate before anything is erased, then inflated again onto the NOR.
//!
//! Status: builds; nothing here has run on hardware (the boards had not arrived when this was
//! written, 2026-10-13).

pub use imxrt_hal as hal;
pub use imxrt_iomuxc as iomuxc;
pub use imxrt_ral as ral;

pub mod clocks;
pub mod core_clock;
pub mod fcb;
pub mod flexio;
pub mod image;
pub mod pads;
pub mod pinmap;
pub mod romapi;
pub mod sdram;
pub mod slots;
pub mod zimage;
