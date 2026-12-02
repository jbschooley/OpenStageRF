// SPDX-License-Identifier: AGPL-3.0-or-later
//! cortex-m-rt's link.x with the M4's memory map (memory.x); the workspace's thumbv7em rustflags
//! add only `-Tdefmt.x`.
fn main() {
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::copy("memory.x", out.join("memory.x")).unwrap();
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rustc-link-arg-bins=-Tlink.x");
    println!("cargo:rerun-if-changed=memory.x");
    println!("cargo:rerun-if-changed=build.rs");
}
