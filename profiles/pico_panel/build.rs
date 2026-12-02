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
    // the build number (system INFO, the package's panel version): `OSRF_PANEL_BUILD` when set,
    // else the git commit count of the checkout (as the rack image's, rt1176_rack_app build.rs)
    println!("cargo:rerun-if-env-changed=OSRF_PANEL_BUILD");
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    let git = |args: &[&str]| -> Option<String> {
        let o = std::process::Command::new("git").current_dir(&root).args(args).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    if let Some(d) = git(&["rev-parse", "--absolute-git-dir"]) {
        println!("cargo:rerun-if-changed={d}/logs/HEAD");
        println!("cargo:rerun-if-changed={d}/HEAD");
    }
    let n: u32 = match env::var("OSRF_PANEL_BUILD") {
        Ok(v) => v.parse().expect("OSRF_PANEL_BUILD is a number"),
        Err(_) => git(&["rev-list", "--count", "HEAD"]).and_then(|c| c.parse().ok()).unwrap_or(0),
    };
    println!("cargo:rustc-env=OSRF_PANEL_BUILD_NUM={n}");
}
