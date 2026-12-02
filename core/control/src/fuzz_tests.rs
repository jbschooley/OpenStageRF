// SPDX-License-Identifier: AGPL-3.0-or-later
//! Fuzz-style tests: a deterministic pseudo-random fuzzer feeding random and mutated input
//! through every parser the rack's M4 runs on what arrives from the network (HTTP heads,
//! WebSocket frames, JSON, envelopes, actions, OSC, mDNS, the settings and preset records).
//! The only assertion is that nothing panics (out-of-range indexing, overflow: the M4's
//! release build has overflow checks on).  The M4's `usize` is 32 bits, so lengths around
//! `u32::MAX` are also fed explicitly.  `Server::poll` on in-memory sockets is fuzzed in
//! `rack_server::tests`.
extern crate std;

use crate::json::Reader;
use std::format;
use std::string::String;
use std::vec::Vec;

/// xorshift64*: the same sequence every run.
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Rng {
        Rng(seed.max(1))
    }
    pub(crate) fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub(crate) fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
    pub(crate) fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
}

/// Numbers and lengths that break arithmetic: past u64, u32::MAX (the M4's usize::MAX) and
/// its neighbours, f32's range, exponents.
pub(crate) const NASTY: &[&str] = &[
    "0", "-0", "1e100", "-1e100", "1e-100", "1e39", "1e-46", "9e99999", "1e4294967296", "4294967295", "4294967296",
    "4294967294", "2147483647", "2147483648", "-2147483649", "18446744073709551615", "18446744073709551616",
    "99999999999999999999999999999", "0.0000000000000000000000000000000000000000000001", "1.5", "-6.5", "NaN",
    "Infinity", "1e", "--1", ".", "65536", "65535", "1024",
];

/// One mutation of `b`: flip, insert, delete, splice from `others`, a nasty token, truncate,
/// duplicate a run.
pub(crate) fn mutate(r: &mut Rng, b: &mut Vec<u8>, others: &[&[u8]]) {
    let n = b.len();
    match r.below(9) {
        0 if n > 0 => {
            let k = r.below(n);
            b[k] ^= 1 << r.below(8);
        }
        1 => {
            let k = r.below(n + 1);
            b.insert(k, r.next() as u8);
        }
        2 if n > 0 => {
            let k = r.below(n);
            let e = (k + 1 + r.below(8)).min(n);
            b.drain(k..e);
        }
        3 => {
            let o = r.pick(others);
            if !o.is_empty() {
                let a = r.below(o.len());
                let e = (a + 1 + r.below(32)).min(o.len());
                let k = r.below(n + 1);
                b.splice(k..k, o[a..e].iter().copied());
            }
        }
        4 => {
            let t = r.pick(NASTY).as_bytes();
            let k = r.below(n + 1);
            b.splice(k..k, t.iter().copied());
        }
        5 if n > 0 => b.truncate(r.below(n)),
        6 if n > 0 => {
            let k = r.below(n);
            let e = (k + 1 + r.below(16)).min(n);
            let run: Vec<u8> = b[k..e].to_vec();
            for _ in 0..1 + r.below(64) {
                b.splice(k..k, run.iter().copied());
            }
        }
        7 if n > 0 => {
            // a structural byte
            let k = r.below(n);
            b[k] = *r.pick(b"{}[]\":,\\\0\r\n 0123456789-+.eE/?&=");
        }
        _ => {
            let k = r.below(n + 1);
            b.insert(k, *r.pick(&[0x00, 0x7F, 0x80, 0xC0, 0xFF, 0x3F]));
        }
    }
}

/// `seeds`, each mutated a few times, `rounds` times over (times `OSRF_FUZZ_SCALE` when set,
/// for a longer run by hand); and random bytes.
pub(crate) fn corpus(seed: u64, seeds: &[&[u8]], rounds: usize, mut f: impl FnMut(&[u8])) {
    let scale = std::env::var("OSRF_FUZZ_SCALE").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(1);
    let rounds = rounds * scale.max(1);
    let mut r = Rng::new(seed);
    for s in seeds {
        f(s);
        for k in 0..=s.len() {
            f(&s[..k]);
        }
    }
    for _ in 0..rounds {
        let mut b = r.pick(seeds).to_vec();
        for _ in 0..1 + r.below(6) {
            mutate(&mut r, &mut b, seeds);
        }
        f(&b);
        let len = r.below(64);
        let junk: Vec<u8> = (0..len).map(|_| r.next() as u8).collect();
        f(&junk);
    }
}

/// `[[[...]]]` / `{"a":{"a":...}}` `depth` deep, closed or not.
fn deep(depth: usize, object: bool, closed: bool) -> String {
    let mut s = String::new();
    for _ in 0..depth {
        s.push_str(if object { "{\"a\":" } else { "[" });
    }
    s.push('1');
    if closed {
        for _ in 0..depth {
            s.push(if object { '}' } else { ']' });
        }
    }
    s
}

const JSON_SEEDS: &[&str] = &[
    r#"{"op":"get","id":1,"path":"/"}"#,
    r#"{"op":"set","id":2,"path":"/mixes/0/master/gain_db","value":-6.5}"#,
    r#"{"op":"patch","id":3,"changes":{"/mixes/0/master/gain_db":-3,"/mixes/0/name":"Vox"},"if_rev":4,"confirm":true}"#,
    r#"{"op":"action","id":4,"name":"solo","args":{"mix":0,"follow":[0,1],"layout":[null,"mono",2]}}"#,
    r#"{"op":"meters","rate_hz":20,"format":"binary"}"#,
    r#"{"op":"auth","id":5,"value":"s3cret"}"#,
    r#"{"op":"subscribe","id":1e100,"path":"/","x":[1,{"q":"}"}],"y":"é\"\\"}"#,
    r#"{"name":"FOH Rack #2","panel":{"brightness":40,"timeout_s":120,"lock":false}}"#,
    r#"{"mode":"static","address":"192.168.0.200/24","gateway":"192.168.0.2","dns":"1.1.1.1","confirm":true}"#,
    r#"{"password":"s3cret","current":null}"#,
    r#"[1,2,3,null,"mono",-0.5e+3]"#,
    r#"{"mix":0,"seconds":30,"id":"0x1f","pack":"abc","slot":1,"carrier":0,"revision":"7","mode":1,"from":0,"to":1,"position":2,"name":"Stage L","inactive_layout":[1],"inactive_mixes":[0]}"#,
];

#[test]
fn json_reader_survives_anything() {
    let seeds: Vec<&[u8]> = JSON_SEEDS.iter().map(|s| s.as_bytes()).collect();
    let mut deeps = Vec::new();
    for d in [1, 2, 64, 1000, 100_000] {
        for (o, c) in [(true, true), (true, false), (false, true), (false, false)] {
            deeps.push(deep(d, o, c));
        }
    }
    let mut feed = |b: &[u8]| {
        let Ok(s) = core::str::from_utf8(b) else { return };
        let _ = Reader::new(s).value();
        let _ = Reader::new(s).skip();
        let _ = Reader::new(s).string::<64>();
        let _ = Reader::new(s).number();
        let _ = Reader::new(s).object::<16>(|_, r| r.skip().map(|_| ()));
        let _ = Reader::new(s).object::<16>(|_, r| r.value().map(|_| ()));
        let _ = crate::json::parse_f32(s);
        // a reader started anywhere in the input, or at its end
        for at in [0, s.len() / 2, s.len()] {
            if s.is_char_boundary(at) {
                let _ = Reader::at(s, at).value();
                let _ = Reader::at(s, at).skip();
            }
        }
    };
    for d in &deeps {
        feed(d.as_bytes());
    }
    corpus(1, &seeds, 20_000, &mut feed);
    for t in NASTY {
        feed(t.as_bytes());
        feed(format!("[{t},{t}]").as_bytes());
        feed(format!("{{\"id\":{t}}}").as_bytes());
    }
}

#[test]
fn envelopes_changes_and_actions_survive_anything() {
    let seeds: Vec<&[u8]> = JSON_SEEDS.iter().map(|s| s.as_bytes()).collect();
    let base = crate::rack_sync::rack_state(0);
    let names = ["solo", "unsolo", "identify", "preset_store", "preset_recall", "apply", "scan", "move", "follow", "layout_set", "x"];
    let mut r = Rng::new(2);
    let mut parsed = 0;
    let mut feed = |b: &[u8]| {
        let Ok(s) = core::str::from_utf8(b) else { return };
        if let Ok(e) = crate::proto::parse_envelope(s) {
            parsed += 1;
            for span in [e.value, e.changes, e.args] {
                let part = crate::proto::span(s, span);
                let mut st = base.clone();
                let _ = crate::proto::apply_changes(&mut st, part, e.confirm, e.if_rev);
                let mut st = base.clone();
                let _ = crate::proto::apply_one(&mut st, e.path.as_deref().unwrap_or("/mixes/0/master/gain_db"), part, e.confirm);
                let _ = crate::actions::parse(e.name.as_deref().unwrap_or(*r.pick(&names[..])), part);
            }
        }
        let _ = crate::actions::parse(*r.pick(&names[..]), s);
        let _ = crate::tree::parse(&base, s);
        let mut st = base.clone();
        let _ = crate::proto::apply_changes(&mut st, s, true, None);
        let _ = crate::rack_server::parse_system(s, &crate::settings::Settings::default());
        let _ = crate::rack_server::parse_net_config(s, true);
        let _ = crate::settings::parse_auth(s);
    };
    corpus(3, &seeds, 30_000, &mut feed);
    for t in NASTY {
        for f in ["{{\"op\":\"get\",\"id\":{t},\"if_rev\":{t},\"rate_hz\":{t}}}", "{{\"/mixes/0/master/gain_db\":{t},\"/mixes/{t}/name\":\"x\"}}", "{{\"mix\":{t},\"follow\":[{t}],\"slot\":{t},\"id\":{t},\"seconds\":{t}}}"] {
            feed(f.replace("{t}", t).replace("{{", "{").replace("}}", "}").as_bytes());
        }
    }
    // the mutations reach past the envelope
    assert!(parsed > 1000, "{parsed}");
}

#[test]
fn http_heads_and_frames_survive_anything() {
    let seeds: &[&[u8]] = &[
        b"GET /api/v1/state HTTP/1.1\r\nHost: rack\r\n\r\n",
        b"PUT /api/v1/state/mixes/0/name?confirm=1 HTTP/1.1\r\nHost: r\r\nContent-Length: 7\r\nConnection: keep-alive, close\r\nAuthorization: Bearer s3cret\r\n\r\n\"Vox\"xx",
        b"GET /api/v1/ws HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nIf-None-Match: \"0badf00d\"\r\n\r\n",
        b"\x81\x85\x37\xfa\x21\x3d\x7f\x9f\x4d\x51\x58",
        b"\x81\xFE\x00\x10\x01\x02\x03\x04aaaaaaaaaaaaaaaa",
        b"\x82\xFF\x00\x00\x00\x00\xFF\xFF\xFF\xFF\x01\x02\x03\x04",
    ];
    let (mut heads, mut frames) = (0, 0);
    corpus(4, seeds, 20_000, |b| {
        heads += matches!(crate::http::parse_head(b), Ok(Some(_))) as usize;
        frames += matches!(crate::http::parse_frame(b, 1024), Ok(Some(_))) as usize;
        for max in [0, 125, 1024, u32::MAX as usize, usize::MAX] {
            if let Ok(Some(f)) = crate::http::parse_frame(b, max) {
                assert!(f.start <= b.len() && f.len <= b.len() - f.start);
            }
        }
    });
    assert!(heads > 1000 && frames > 1000, "{heads} {frames}");
    // frame lengths around u32::MAX and u64::MAX, complete or not
    for len in [u32::MAX as u64 - 1, u32::MAX as u64, u32::MAX as u64 + 1, u64::MAX, u64::MAX - 13, 1 << 63] {
        let mut f = std::vec![0x81u8, 0xFF];
        f.extend_from_slice(&len.to_be_bytes());
        f.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        for max in [1024, u32::MAX as usize, usize::MAX] {
            match crate::http::parse_frame(&f, max) {
                Ok(Some(fr)) => panic!("{len} {max}: {fr:?}"),
                Ok(None) | Err(_) => {}
            }
        }
    }
}

#[test]
fn osc_survives_anything() {
    let mut seeds: Vec<Vec<u8>> = Vec::new();
    use crate::osc::Arg;
    for (addr, args) in [
        ("/osrf/mixes/0/master/gain_db", std::vec![Arg::Float(-6.0)]),
        ("/osrf/mixes/0/name", std::vec![Arg::Str("Vox")]),
        ("/osrf/subscribe", std::vec![Arg::Int(30)]),
        ("/osrf/action/solo", std::vec![Arg::Blob(b"{\"mix\":0}"), Arg::True, Arg::False]),
        ("/osrf/meters", std::vec![Arg::Int(i32::MAX)]),
    ] {
        let mut b = [0u8; 256];
        let n = crate::osc::encode(addr, &args, &mut b).unwrap();
        seeds.push(b[..n].to_vec());
    }
    for n in [u32::MAX, u32::MAX - 1, u32::MAX - 2, u32::MAX - 3, u32::MAX - 4, 0x8000_0000, 0x7FFF_FFFF] {
        let mut b = Vec::from(&b"/osrf/x\0,bi\0"[..]);
        b.extend_from_slice(&n.to_be_bytes());
        b.extend_from_slice(&[0u8; 8]);
        seeds.push(b);
    }
    let refs: Vec<&[u8]> = seeds.iter().map(|s| &s[..]).collect();
    let st = crate::rack_sync::rack_state(0);
    let mut parsed = 0;
    corpus(5, &refs, 20_000, |b| {
        if let Some(m) = crate::osc::parse(b) {
            parsed += 1;
            if let Ok(crate::osc::Request::Set { leaf, value }) = crate::osc::request(&st, &m) {
                let mut s2 = st.clone();
                let _ = crate::osc::apply_set(&mut s2, leaf, &value);
            }
        }
    });
    assert!(parsed > 1000, "{parsed}");
}

#[test]
fn mdns_survives_anything() {
    use crate::mdns::Responder;
    let mut r = Responder::new("foh-rack", "FOH Rack", 7);
    r.set_ip(Some([192, 168, 1, 50]), 0);
    let mut out = [0u8; 512];
    let mut t = 0;
    while !r.settled() {
        r.poll(t, &mut out);
        t += 10;
    }
    // a query for the host, the service and a compressed pointer loop
    let q: &[u8] = b"\x00\x01\x00\x00\x00\x02\x00\x01\x00\x00\x00\x01\x08foh-rack\x05local\x00\x00\x01\x00\x01\xc0\x0c\x00\xff\x00\x01\
\xc0\x0c\x00\x01\x00\x01\x00\x00\x00\x78\x00\x04\xc0\xa8\x01\x32\x05_http\x04_tcp\xc0\x15\x00\x0c\x00\x01\x00\x00\x11\x94\x00\x02\xc0\x3a";
    let looped: &[u8] = b"\x00\x00\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\xc0\x0c\x00\x01\x00\x01";
    let counts: &[u8] = b"\x00\x00\x84\x00\xff\xff\xff\xff\xff\xff\xff\xff\x08foh-rack\x05local\x00";
    assert!(r.receive(q, false, t, &mut out).is_some());
    let mut answered = 0;
    corpus(6, &[q, looped, counts], 20_000, |b| {
        answered += r.receive(b, true, t, &mut out).is_some() as usize;
        let _ = r.receive(b, false, t, &mut out);
        let _ = r.receive(b, false, t, &mut out[..12]);
    });
    assert!(answered > 100, "{answered}");
}

#[test]
fn records_from_the_m7_survive_anything() {
    use crate::preset::{Preset, RECORD_BYTES as PRESET_BYTES};
    use crate::settings::{Settings, RECORD_BYTES};
    let mut s = Settings::default();
    s.auth = Some(crate::settings::Secret::new([3; 8], "1234"));
    let set = s.encode();
    let pre = Preset::capture(&crate::rack_sync::rack_state(0), crate::name("Show")).encode();
    corpus(7, &[&set[..], &pre[..], &[0; RECORD_BYTES][..]], 20_000, |b| {
        let _ = Settings::decode(b);
        let _ = Settings::decode_stored(b);
        let _ = Preset::decode(b);
        if b.len() >= PRESET_BYTES {
            let _ = Preset::decode(&b[..PRESET_BYTES]);
        }
    });
}
