// SPDX-License-Identifier: AGPL-3.0-or-later
//! The rack's signed one-file firmware package, `OSRFPKG1` (docs/FIRMWARE_UPDATE_PACKAGES.md):
//! [`format`] (the container: parse, fail closed; encode), [`check`] (signature and payload
//! hashes in bounded steps) and [`keys`] (the trusted signing keys).
#![no_std]

pub mod check;
pub mod format;
pub mod keys;

#[cfg(test)]
mod tests;
