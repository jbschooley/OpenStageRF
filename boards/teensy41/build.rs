// SPDX-License-Identifier: AGPL-3.0-or-later
//! Teensy 4 links with imxrt-rt's `t4link.x`, not cortex-m-rt's `link.x` (which the
//! nRF board uses). Both build for thumbv7em-none-eabihf, so the linker script is
//! selected here per board rather than in the shared `.cargo/config.toml`.
fn main() {
    println!("cargo:rustc-link-arg=-Tt4link.x");
    println!("cargo:rerun-if-changed=build.rs");
}
