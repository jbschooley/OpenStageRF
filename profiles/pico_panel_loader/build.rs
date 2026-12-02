// SPDX-License-Identifier: AGPL-3.0-or-later
use std::{env, fs, path::PathBuf};
fn main() {
    let chip = if env::var_os("CARGO_FEATURE_RP2350").is_some() {
        "rp2350"
    } else {
        "rp2040"
    };
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::copy(format!("{chip}.x"), out.join("memory.x")).unwrap();
    println!("cargo:rustc-link-search={}", out.display());
    if chip == "rp2040" {
        println!("cargo:rustc-link-arg=-Tlink.x");
    }
    println!("cargo:rerun-if-changed={chip}.x");
}
