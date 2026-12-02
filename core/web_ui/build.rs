// SPDX-License-Identifier: AGPL-3.0-or-later
//! Packs and gzips the rack UI with web/rack-ui/pack.py (compact, then level 9, mtime 0: the
//! bytes the mock serves from target/rack-ui) into OUT_DIR, and writes the consts (src/lib.rs)
//! and a build hash of the gzipped files for the ETag.
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// (published path, file in web/rack-ui, Content-Type, const name)
const FILES: [(&str, &str, &str, &str); 3] = [
    ("/index.html", "index.html", "text/html; charset=utf-8", "INDEX_HTML"),
    ("/app.css", "app.css", "text/css; charset=utf-8", "APP_CSS"),
    ("/app.js", "app.js", "text/javascript; charset=utf-8", "APP_JS"),
];

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let web = manifest.join("../../web/rack-ui").canonicalize().expect("web/rack-ui");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("ui");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", web.join("pack.py").display());
    for (_, file, _, _) in FILES {
        println!("cargo:rerun-if-changed={}", web.join(file).display());
    }
    let python = env::var_os("PYTHON3").unwrap_or_else(|| "python3".into());
    println!("cargo:rerun-if-env-changed=PYTHON3");
    let o = Command::new(&python)
        .arg(web.join("pack.py"))
        .arg("--out")
        .arg(&out)
        .output()
        .unwrap_or_else(|e| panic!("python3 for web/rack-ui/pack.py (set PYTHON3 to another interpreter): {e}"));
    assert!(o.status.success(), "web/rack-ui/pack.py failed: {}", String::from_utf8_lossy(&o.stderr));

    let mut rs = String::new();
    // FNV-1a over the gzipped files in order: changes whenever a served byte does
    let mut hash: u32 = 0x811c_9dc5;
    for (path, file, ctype, name) in FILES {
        let gz = out.join(format!("{file}.gz"));
        let bytes = fs::read(&gz).unwrap();
        for b in &bytes {
            hash = (hash ^ *b as u32).wrapping_mul(0x0100_0193);
        }
        let src = web.join(file);
        writeln!(rs, "/// `{path}` packed and gzipped ({} bytes; {} raw).", bytes.len(), fs::metadata(&src).unwrap().len()).unwrap();
        writeln!(rs, "pub const {name}: &[u8; {}] = include_bytes!({:?});", bytes.len(), gz.display().to_string()).unwrap();
        writeln!(rs, "/// The source of [`{name}`] and what pack.py made of it, for the host tests.").unwrap();
        writeln!(rs, "pub const {name}_SOURCE: &str = {:?};", src.display().to_string()).unwrap();
        writeln!(rs, "pub const {name}_PACKED: &str = {:?};", out.join(file).display().to_string()).unwrap();
        writeln!(rs, "pub const {name}_TYPE: &str = {ctype:?};").unwrap();
        writeln!(rs, "pub const {name}_PATH: &str = {path:?};").unwrap();
    }
    writeln!(rs, "/// FNV-1a of the gzipped files: the ETag every file is served with.").unwrap();
    writeln!(rs, "pub const ETAG: &str = \"{hash:08x}\";").unwrap();
    fs::write(PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("assets.rs"), rs).unwrap();
}
