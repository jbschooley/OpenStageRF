// SPDX-License-Identifier: AGPL-3.0-or-later
//! The flasher's own linker script (everything in ITCM from 0x0); the workspace's thumbv7em
//! rustflags add only `-Tdefmt.x`.
fn main() {
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::copy("ramflasher.x", out.join("ramflasher.x")).unwrap();
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rustc-link-arg-bins=-Tramflasher.x");
    println!("cargo:rerun-if-changed=ramflasher.x");
    println!("cargo:rerun-if-changed=build.rs");
}
