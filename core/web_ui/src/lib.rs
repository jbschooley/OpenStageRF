// SPDX-License-Identifier: AGPL-3.0-or-later
//! The rack UI (`web/rack-ui`: `index.html`, `app.css`, `app.js`), packed and gzipped at build
//! time by `web/rack-ui/pack.py` (build.rs), as consts.  A rack serves these bytes as they are, with
//! `Content-Encoding: gzip` (`osrf_control::rack_server::Asset`); the VisionCB rack's M4 keeps
//! them in the NOR and reads them in place between the M7's NOR writes
//! (`osrf_control::rack_server::FileGate`, `docs/control/VISIONCB_HTTP_API.md` §5).
#![no_std]

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::io::Read;
    use std::vec::Vec;

    fn gunzip(gz: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(gz).read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn the_gzipped_files_are_the_packed_sources() {
        for (gz, src, packed) in [
            (&INDEX_HTML[..], INDEX_HTML_SOURCE, INDEX_HTML_PACKED),
            (&APP_CSS[..], APP_CSS_SOURCE, APP_CSS_PACKED),
            (&APP_JS[..], APP_JS_SOURCE, APP_JS_PACKED),
        ] {
            let out = gunzip(gz);
            assert_eq!(out, std::fs::read(packed).unwrap(), "{packed}");
            // gzip magic, deflate, no mtime (pack.py: reproducible)
            assert_eq!(&gz[..4], &[0x1f, 0x8b, 8, 0]);
            assert_eq!(&gz[4..8], &[0, 0, 0, 0]);
            // packing drops only white space and comments: the same text without them
            let squash = |b: &[u8]| -> Vec<u8> { b.iter().copied().filter(|c| !c.is_ascii_whitespace()).collect() };
            let mut text = std::string::String::from_utf8(std::fs::read(src).unwrap()).unwrap();
            if src.ends_with(".js") {
                text = text.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
            }
            if src.ends_with(".css") {
                while let (Some(a), Some(b)) = (text.find("/*"), text.find("*/")) {
                    text.replace_range(a..b + 2, "");
                }
            }
            assert_eq!(squash(&out), squash(text.as_bytes()), "{src}");
        }
        // the packed app.js still parses (when node is here to say)
        if let Ok(o) = std::process::Command::new("node").arg("--check").arg(APP_JS_PACKED).output() {
            assert!(o.status.success(), "{}", std::string::String::from_utf8_lossy(&o.stderr));
        }
    }

    #[test]
    fn the_size_stays_in_the_m4_budget() {
        // the M4 keeps these in its OCRAM slice (VISIONCB_HTTP_API.md §5; profiles/rt1176_rack_m4):
        // 26.6 KB with the System settings and Firmware pages (2026-10-25), linked with ~5.6 KB of
        // the slice to spare (the M4's osrf-control at opt-level z)
        let total = INDEX_HTML.len() + APP_CSS.len() + APP_JS.len();
        assert!(total <= 27 * 1024, "web UI {total} bytes gzipped");
        assert_eq!(ETAG.len(), 8);
    }
}
