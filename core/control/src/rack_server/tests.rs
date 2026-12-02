// SPDX-License-Identifier: AGPL-3.0-or-later
//! The server on in-memory sockets, with `rack_sync::sim::SimRack` as the M7.
extern crate std;
use super::*;
use crate::rack_sync::sim::SimRack;
use std::string::String;
use std::vec::Vec;

struct Mem {
    /// Bytes from the client, not yet taken.
    rx: Vec<u8>,
    /// Bytes to the client, not yet read by the test.
    tx: Vec<u8>,
    cap: usize,
    peer_closed: bool,
    closed: bool,
    /// Reset by the server (`Socket::abort`).
    aborted: bool,
    /// The client's address (`Socket::peer`).
    peer: Option<[u8; 4]>,
}

impl Socket for Mem {
    fn peek(&mut self, buf: &mut [u8]) -> usize {
        let n = self.rx.len().min(buf.len());
        buf[..n].copy_from_slice(&self.rx[..n]);
        n
    }
    fn consume(&mut self, n: usize) {
        self.rx.drain(..n);
    }
    fn room(&self) -> usize {
        self.cap.saturating_sub(self.tx.len())
    }
    fn send(&mut self, data: &[u8]) -> usize {
        let n = data.len().min(self.room());
        self.tx.extend_from_slice(&data[..n]);
        n
    }
    fn peer_closed(&self) -> bool {
        self.peer_closed
    }
    fn close(&mut self) {
        self.closed = true;
    }
    fn abort(&mut self) {
        self.closed = true;
        self.aborted = true;
    }
    fn peer(&self) -> Option<[u8; 4]> {
        self.peer
    }
}

struct Net {
    socks: Vec<Mem>,
}

impl Pool for Net {
    fn socket(&mut self, i: usize) -> Option<&mut dyn Socket> {
        self.socks.get_mut(i).map(|s| s as &mut dyn Socket)
    }
}

struct Bench {
    server: Server,
    net: Net,
    m7: SimRack,
    rx: Vec<u8>,
    tx: Vec<u8>,
    now: u64,
}

impl Bench {
    fn new() -> Self {
        let mut b = Bench {
            server: Server::new(rack_sync::rack_state(0)),
            net: Net { socks: (0..7u8).map(|i| Mem { rx: Vec::new(), tx: Vec::new(), cap: 3584, peer_closed: false, closed: false, aborted: false, peer: Some([192, 168, 0, 10 + i]) }).collect() },
            m7: SimRack::launch(),
            rx: std::vec![0; 1536],
            tx: std::vec![0; 3072],
            now: 1000,
        };
        b.publish();
        // the M4 reports the system record before it serves (a version-0 record: the defaults)
        b.with_settings(crate::settings::Settings::default());
        b
    }
    /// A server that has not heard the system record yet (the M4 from boot until the first one).
    fn without_settings() -> Self {
        let mut b = Bench::new();
        b.server.settings = None;
        b
    }
    fn publish(&mut self) {
        let snap = self.m7.snapshot();
        let mut codes = [0u8; 32];
        codes[0] = 200;
        codes[1] = 150;
        let (s, n) = (&mut self.server, &mut self.net);
        let mut bufs = Bufs { rx: &mut self.rx, tx: &mut self.tx };
        s.observe(snap, Some(&codes), n, &mut bufs);
    }
    /// One pass: the server, then the simulated M7 takes what was sent and publishes.
    fn pass(&mut self) {
        self.now += 20;
        let (s, n) = (&mut self.server, &mut self.net);
        let mut bufs = Bufs { rx: &mut self.rx, tx: &mut self.tx };
        s.tick(self.now, n, &mut bufs);
        s.poll(self.now, n, &mut bufs, 16 * 1024);
        while let Some(r) = self.server.sync.next_request() {
            self.m7.apply(&r);
        }
        self.publish();
    }
    fn connect(&mut self, i: usize) {
        let s = &mut self.net.socks[i];
        s.rx.clear();
        s.tx.clear();
        s.closed = false;
        s.aborted = false;
        s.peer_closed = false;
        self.server.opened(i, self.now);
    }
    fn send(&mut self, i: usize, bytes: &[u8]) {
        self.net.socks[i].rx.extend_from_slice(bytes);
    }
    fn take(&mut self, i: usize) -> Vec<u8> {
        core::mem::take(&mut self.net.socks[i].tx)
    }
    /// Runs passes until socket `i` has a complete response; returns (status, body).
    fn response(&mut self, i: usize) -> (u16, String) {
        let mut got = Vec::new();
        for _ in 0..500 {
            self.pass();
            got.extend(self.take(i));
            if let Some(r) = parse_response(&got) {
                return r;
            }
        }
        panic!("no response: {:?}", String::from_utf8_lossy(&got));
    }
    fn request(&mut self, i: usize, method: &str, path: &str, body: &str) -> (u16, String) {
        let req = std::format!("{method} {path} HTTP/1.1\r\nHost: rack\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        self.send(i, req.as_bytes());
        self.response(i)
    }
    fn ws_open(&mut self, i: usize) -> String {
        self.connect(i);
        self.send(i, b"GET /api/v1/ws HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n");
        self.pass();
        let out = self.take(i);
        let text = String::from_utf8_lossy(&out).into_owned();
        assert!(text.starts_with("HTTP/1.1 101"), "{text}");
        assert!(text.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
        let at = text.find("\r\n\r\n").unwrap() + 4;
        let msgs = ws_messages(&out[at..]);
        assert_eq!(msgs.len(), 1);
        msgs[0].clone()
    }
    fn ws_send(&mut self, i: usize, text: &str) {
        let mask = [1u8, 2, 3, 4];
        let mut f = std::vec![0x81u8];
        if text.len() < 126 {
            f.push(0x80 | text.len() as u8);
        } else {
            f.push(0x80 | 126);
            f.extend_from_slice(&(text.len() as u16).to_be_bytes());
        }
        f.extend_from_slice(&mask);
        f.extend(text.bytes().enumerate().map(|(k, b)| b ^ mask[k % 4]));
        self.send(i, &f);
    }
    fn ws_read(&mut self, i: usize) -> Vec<String> {
        ws_messages(&self.take(i))
    }
}

/// Text frames (binary ones as `<binary n>`).
fn ws_messages(mut b: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    while b.len() >= 2 {
        let opcode = b[0] & 0x0F;
        let (len, at) = match b[1] {
            126 => (u16::from_be_bytes([b[2], b[3]]) as usize, 4),
            n => (n as usize, 2),
        };
        let p = &b[at..at + len];
        out.push(if opcode == 1 { String::from_utf8(p.to_vec()).unwrap() } else { std::format!("<binary {len}>") });
        b = &b[at + len..];
    }
    out
}

fn parse_response(b: &[u8]) -> Option<(u16, String)> {
    let end = b.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = core::str::from_utf8(&b[..end]).unwrap();
    let code: u16 = head[9..12].parse().unwrap();
    let body = &b[end + 4..];
    if let Some(l) = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")) {
        let n: usize = l.parse().unwrap();
        return (body.len() >= n).then(|| (code, String::from_utf8(body[..n].to_vec()).unwrap()));
    }
    // chunked
    let mut out = Vec::new();
    let mut rest = body;
    loop {
        let e = rest.windows(2).position(|w| w == b"\r\n")?;
        let n = usize::from_str_radix(core::str::from_utf8(&rest[..e]).unwrap(), 16).unwrap();
        if n == 0 {
            return Some((code, String::from_utf8(out).unwrap()));
        }
        if rest.len() < e + 2 + n + 2 {
            return None;
        }
        out.extend_from_slice(&rest[e + 2..e + 2 + n]);
        rest = &rest[e + 2 + n + 2..];
    }
}

#[test]
fn reads_answer_from_the_applied_state() {
    let mut b = Bench::new();
    b.connect(0);
    let (code, body) = b.request(0, "GET", "/api/v1/info", "");
    assert_eq!(code, 200);
    assert!(body.starts_with("{\"api\":1,"), "{body}");
    // the whole document streams in chunks through a 4 KB socket, byte for byte
    let (code, body) = b.request(0, "GET", "/api/v1/state", "");
    assert_eq!(code, 200);
    let mut want = String::new();
    tree::write_node(&b.server.sync.st, Node::Root, &mut want).unwrap();
    assert!(want.len() > 40_000);
    assert_eq!(body, want);
    let (code, body) = b.request(0, "GET", "/api/v1/state/mixes/0/name", "");
    assert_eq!((code, body.as_str()), (200, "\"Mix 1\""));
    let (code, body) = b.request(0, "GET", "/api/v1/config", "");
    let mut want = String::new();
    proto::write_config(&b.server.sync.st, &mut want).unwrap();
    assert_eq!((code, body), (200, want));
    let (code, body) = b.request(0, "GET", "/api/v1/meta", "");
    let mut want = String::new();
    meta::write_meta(&mut want).unwrap();
    assert_eq!((code, body), (200, want));
    let (code, body) = b.request(0, "GET", "/api/v1/meters", "");
    assert_eq!(code, 200);
    assert!(body.starts_with("{\"topo\":"), "{body}");
    assert!(body.contains("\"inputs\":[[200,0],[150,0]],\"input_ids\":[0,1]"), "{body}");
    let (code, _) = b.request(0, "GET", "/api/v1/state/nope", "");
    assert_eq!(code, 404);
    let (code, body) = b.request(0, "GET", "/", "");
    assert_eq!(code, 404);
    assert!(body.contains("no web UI"));
}

#[test]
fn a_rest_change_reaches_every_websocket_client_and_answers_once_applied() {
    let mut b = Bench::new();
    let hello = b.ws_open(1);
    assert!(hello.starts_with("{\"op\":\"hello\",\"api\":1,"), "{hello}");
    b.ws_open(2);
    b.connect(0);
    let (code, body) = b.request(0, "PATCH", "/api/v1/state", r#"{"changes":{"/mixes/0/name":"Vox","/mixes/1/master/gain_db":-6}}"#);
    assert_eq!(code, 200, "{body}");
    assert!(body.contains("\"ok\":true") && body.contains("\"/mixes/0/name\":\"Vox\"") && body.contains("\"/mixes/1/master/gain_db\":-6.0"), "{body}");
    for c in [1, 2] {
        let msgs = b.ws_read(c);
        let changed: Vec<_> = msgs.iter().filter(|m| m.contains("\"op\":\"changed\"")).collect();
        assert!(!changed.is_empty(), "{msgs:?}");
        let all = changed.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("");
        assert!(all.contains("\"/mixes/0/name\":\"Vox\"") && all.contains("\"/mixes/1/master/gain_db\":-6.0"), "{all}");
    }
    // PUT one path
    let (code, body) = b.request(0, "PUT", "/api/v1/state/mixes/0/master/mute", "true");
    assert_eq!(code, 200, "{body}");
    assert_eq!(b.m7.snap.definitions[0].unwrap().mute, true);
}

#[test]
fn a_websocket_change_reaches_the_other_client_and_a_result_the_sender() {
    let mut b = Bench::new();
    b.ws_open(1);
    b.ws_open(2);
    b.ws_send(1, r#"{"op":"set","path":"/mixes/1/name","value":"Keys","id":7}"#);
    for _ in 0..5 {
        b.pass();
    }
    let a = b.ws_read(1);
    let c = b.ws_read(2);
    assert!(a.iter().any(|m| m.starts_with("{\"op\":\"result\",\"id\":7,\"ok\":true")), "{a:?}");
    assert!(a.iter().any(|m| m.contains("\"op\":\"changed\"") && m.contains("\"by\":1")), "{a:?}");
    assert!(c.iter().any(|m| m.contains("\"op\":\"changed\"") && m.contains("\"/mixes/1/name\":\"Keys\"") && m.contains("\"by\":1")), "{c:?}");
    assert!(!c.iter().any(|m| m.contains("\"op\":\"result\"")), "{c:?}");
    // a panel change (straight to the M7) reaches both, by 0
    b.m7.apply(&rack_sync::RackRequest::MixName { id: 0, name: *b"Drums   " });
    b.pass();
    for c in [1, 2] {
        let m = b.ws_read(c);
        assert!(m.iter().any(|m| m.contains("\"/mixes/0/name\":\"Drums\"") && m.contains("\"by\":0")), "{m:?}");
    }
}

#[test]
fn refusals_name_their_reason() {
    let mut b = Bench::new();
    b.connect(0);
    // a send matrix that is not a route (Q5)
    let (code, body) = b.request(0, "PATCH", "/api/v1/state", r#"{"changes":{"/mixes/0/sends/0/gain_db":-6}}"#);
    assert_eq!(code, 501, "{body}");
    assert!(body.contains("\"code\":\"unsupported\""), "{body}");
    // below the floor
    let (code, body) = b.request(0, "PATCH", "/api/v1/state", r#"{"changes":{"/carriers/0/freq_khz":469000},"confirm":true}"#);
    assert_eq!(code, 400, "{body}");
    assert!(body.contains("\"code\":\"range\""), "{body}");
    // a retune without confirm
    let (code, body) = b.request(0, "PATCH", "/api/v1/state", r#"{"changes":{"/carriers/0/freq_khz":480000}}"#);
    assert_eq!(code, 409, "{body}");
    assert!(body.contains("needs_confirm"), "{body}");
    // a mix name breaking the rule
    let (code, body) = b.request(0, "PUT", "/api/v1/state/mixes/0/name", "\"Keys_L\"");
    assert_eq!(code, 400, "{body}");
    // not applied by this rack
    let (code, body) = b.request(0, "PUT", "/api/v1/state/system/name", "\"Rack\"");
    assert_eq!(code, 501, "{body}");
    let (code, _) = b.request(0, "POST", "/api/v1/actions/reboot", "{}");
    assert_eq!(code, 501);
    let (code, _) = b.request(0, "PUT", "/api/v1/config", "{}");
    assert_eq!(code, 501);
    // the rack refuses: settles at its deadline as not_applied
    b.m7.refuse = true;
    let (code, body) = b.request(0, "PUT", "/api/v1/state/mixes/0/master/gain_db", "-3");
    assert_eq!(code, 409, "{body}");
    assert!(body.contains("not_applied"), "{body}");
    // or with the rack's own reason, when the transport reports it (wire v2)
    b.m7.refuse = false;
    b.send(0, b"PUT /api/v1/state/mixes/0/master/gain_db HTTP/1.1\r\nContent-Length: 2\r\n\r\n-4");
    b.now += 20;
    {
        let (s, n) = (&mut b.server, &mut b.net);
        let mut bufs = Bufs { rx: &mut b.rx, tx: &mut b.tx };
        s.poll(b.now, n, &mut bufs, 16 * 1024);
        let r = s.sync.next_request().unwrap();
        let e = Error::new(Code::Busy, None, "the rack's command queue is full");
        s.refused(&r, &e, n, &mut bufs);
    }
    let (code, body) = b.response(0);
    assert_eq!(code, 503, "{body}");
    assert!(body.contains("command queue is full"), "{body}");
}

#[test]
fn connections_and_websockets_are_capped() {
    let mut b = Bench::new();
    for i in 0..4 {
        b.ws_open(i);
    }
    // a fifth WebSocket: 503
    b.connect(4);
    b.send(4, b"GET /api/v1/ws HTTP/1.1\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n");
    let (code, body) = b.response(4);
    assert_eq!(code, 503, "{body}");
    assert!(b.net.socks[4].closed);
    b.server.closed(4);
    // six connections are served; the seventh takes the place of the oldest idle one (no
    // password: the WebSockets go only after the HTTP connections)
    b.connect(4);
    b.connect(5);
    b.pass();
    b.connect(6);
    let (code, _) = b.request(5, "GET", "/api/v1/info", "");
    assert_eq!(code, 200);
    assert!(b.net.socks[4].aborted);
    assert!(!b.server.in_use(4));
    let (code, _) = b.request(6, "GET", "/api/v1/info", "");
    assert_eq!(code, 200);
    assert_eq!((b.server.stats.refused_503, b.server.stats.evicted), (1, 1));
}

#[test]
fn meters_stream_at_the_capped_rate() {
    let mut b = Bench::new();
    b.ws_open(0);
    b.ws_open(1);
    b.ws_send(0, r#"{"op":"meters","rate_hz":30,"id":1}"#);
    b.ws_send(1, r#"{"op":"meters","rate_hz":10,"format":"binary"}"#);
    b.pass();
    let r = b.ws_read(0);
    assert!(r.iter().any(|m| m.contains("\"meters\":{\"rate_hz\":10,\"format\":\"json\"}")), "{r:?}");
    b.ws_read(1);
    // 1 s of 20 ms passes: ten frames each
    let (mut json, mut bin) = (0, 0);
    for _ in 0..50 {
        b.pass();
        json += b.ws_read(0).iter().filter(|m| m.starts_with("{\"op\":\"meters\"")).count();
        bin += b.ws_read(1).iter().filter(|m| m.starts_with("<binary 14>")).count();
    }
    assert!((9..=11).contains(&json), "{json}");
    assert!((9..=11).contains(&bin), "{bin}");
}

#[test]
fn mix_meters_are_the_racks_post_master_levels_by_position() {
    let mut b = Bench::new();
    b.connect(0);
    let (_, body) = b.request(0, "GET", "/api/v1/meters", "");
    assert!(body.contains("\"mixes\":[]"), "none until the rack measures them: {body}");
    b.server.observe_mix_meters(Some(core::array::from_fn(|p| (200 + p as u8, 100 + p as u8))));
    b.connect(0);
    let (code, body) = b.request(0, "GET", "/api/v1/meters", "");
    assert_eq!(code, 200);
    // the bench's mixes on air, in id order, from their carrier positions
    let st = &b.server.sync.st;
    let mut want = std::string::String::from("\"mixes\":[");
    let mut first = true;
    for (m, n) in crate::meters::mix_channels(st) {
        let (_, p, _) = st.mix_placement(m).unwrap();
        for side in 0..n {
            if !first {
                want.push(',');
            }
            first = false;
            want.push_str(&std::format!("[{},0]", if side == 0 { 200 + p } else { 100 + p }));
        }
    }
    want.push(']');
    assert!(!first, "the bench has a mix on air");
    assert!(body.contains(&want), "{want} in {body}");
    b.server.observe_mix_meters(None);
    b.connect(0);
    let (_, body) = b.request(0, "GET", "/api/v1/meters", "");
    assert!(body.contains("\"mixes\":[]"), "{body}");
}

#[test]
fn a_network_setting_that_keeps_the_address_is_stored_and_used() {
    let mut b = Bench::new();
    b.server.net = lan();
    b.ws_open(1);
    b.connect(0);
    let (code, body) = b.request(0, "GET", "/api/v1/config/network", "");
    assert_eq!(code, 200);
    assert!(body.starts_with("{\"stored\":{\"mode\":\"dhcp\""), "{body}");
    assert!(body.contains("\"in_use\":{\"mode\":\"dhcp\",\"address\":\"192.168.0.155/24\",\"gateway\":\"192.168.0.2\""), "{body}");
    let (code, body) = b.request(0, "PUT", "/api/v1/config/network", r#"{"mode":"static","address":"192.168.0.155/24","gateway":"192.168.0.2"}"#);
    assert_eq!(code, 409, "{body}");
    let (code, body) = b.request(0, "PUT", "/api/v1/config/network", r#"{"mode":"static","address":"192.168.0.255/24","confirm":true}"#);
    assert_eq!(code, 400, "{body}");
    let (code, body) = b.request(0, "PUT", "/api/v1/config/network", r#"{"mode":"static","address":"192.168.0.155/24","gateway":"10.0.0.1","confirm":true}"#);
    assert_eq!(code, 400, "{body}");
    b.send(0, b"PUT /api/v1/config/network?confirm=1 HTTP/1.1\r\nContent-Length: 70\r\n\r\n{\"mode\":\"static\",\"address\":\"192.168.0.155/24\",\"gateway\":\"192.168.0.2\"}");
    b.pass();
    let want = NetConfig { dhcp: false, ip: [192, 168, 0, 155], prefix: 24, gateway: [192, 168, 0, 2], dns: [0; 4], off: false };
    assert_eq!(b.server.take_net_request(), Some(want));
    assert_eq!(b.server.take_net_apply(), Some(want));
    assert_eq!(b.server.net_trial(), None);
    // the platform stores it
    let mut n = b.server.net;
    n.stored = Some(want);
    {
        let (s, p) = (&mut b.server, &mut b.net);
        let mut bufs = Bufs { rx: &mut b.rx, tx: &mut b.tx };
        s.set_net(n, p, &mut bufs);
    }
    let (code, body) = b.response(0);
    assert_eq!(code, 200, "{body}");
    assert!(body.contains("\"stored\":{\"mode\":\"static\",\"address\":\"192.168.0.155/24\",\"gateway\":\"192.168.0.2\",\"dns\":null}"), "{body}");
    assert!(body.contains("\"trial\":null"));
    let m = b.ws_read(1);
    assert!(m.iter().any(|m| m.contains("\"/system/network/dhcp\":false") && m.contains("\"/system/network/ip\":\"192.168.0.155\"")), "{m:?}");
}

/// The bench LAN: DHCP stored and in use, 192.168.0.155/24.
fn lan() -> NetInfo {
    NetInfo { stored: Some(NetConfig::DHCP), dhcp_now: true, ip_now: [192, 168, 0, 155], prefix_now: 24, gateway_now: [192, 168, 0, 2], dns_now: [192, 168, 0, 2], off_now: false, mac: [2, 1, 2, 3, 4, 5], mbps: 100, full_duplex: true }
}

impl Bench {
    /// The platform: takes a setting to use and one to store, as the M4 and M7 would.
    fn platform_net(&mut self) {
        let mut n = self.server.net;
        if let Some(c) = self.server.take_net_apply() {
            n.off_now = c.off;
            n.dhcp_now = c.dhcp;
            if !c.dhcp {
                (n.ip_now, n.prefix_now, n.gateway_now, n.dns_now) = (c.ip, c.prefix, c.gateway, c.dns);
            } else if !c.off {
                // the bench LAN's DHCP server hands out the same lease again
                let l = lan();
                (n.ip_now, n.prefix_now, n.gateway_now, n.dns_now) = (l.ip_now, l.prefix_now, l.gateway_now, l.dns_now);
            }
        }
        if let Some(c) = self.server.take_net_request() {
            n.stored = Some(c);
        }
        let (s, p) = (&mut self.server, &mut self.net);
        let mut bufs = Bufs { rx: &mut self.rx, tx: &mut self.tx };
        s.set_net(n, p, &mut bufs);
    }
    /// The platform keeps a settings record as asked.
    fn platform_settings(&mut self) {
        let s = match self.server.take_settings_request() {
            Some(r) => crate::settings::Settings::decode(&r).unwrap(),
            None => return,
        };
        let (sv, p) = (&mut self.server, &mut self.net);
        let mut bufs = Bufs { rx: &mut self.rx, tx: &mut self.tx };
        sv.set_settings(s, p, &mut bufs);
    }
    fn with_settings(&mut self, s: crate::settings::Settings) {
        let (sv, p) = (&mut self.server, &mut self.net);
        let mut bufs = Bufs { rx: &mut self.rx, tx: &mut self.tx };
        sv.set_settings(s, p, &mut bufs);
    }
    /// Runs passes (with the platform) until socket `i` has a complete response.
    fn platform_response(&mut self, i: usize) -> (u16, String) {
        let mut got = Vec::new();
        for _ in 0..500 {
            self.pass();
            self.platform_net();
            self.platform_settings();
            got.extend(self.take(i));
            if let Some(r) = parse_response(&got) {
                return r;
            }
        }
        panic!("no response: {:?}", String::from_utf8_lossy(&got));
    }
    fn platform_request(&mut self, i: usize, method: &str, path: &str, headers: &str, body: &str) -> (u16, String) {
        let req = std::format!("{method} {path} HTTP/1.1\r\nHost: rack\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len());
        self.send(i, req.as_bytes());
        self.platform_response(i)
    }
    fn run_ms(&mut self, ms: u64) {
        let end = self.now + ms;
        while self.now < end {
            self.pass();
            self.platform_net();
        }
    }
}

#[test]
fn a_network_change_that_moves_the_address_is_a_trial_put_back_unless_confirmed() {
    let mut b = Bench::new();
    b.server.net = lan();
    b.connect(0);
    let to = r#"{"mode":"static","address":"192.168.0.200/24","gateway":"192.168.0.2","dns":"1.1.1.1","confirm":true}"#;
    let (code, body) = b.platform_request(0, "PUT", "/api/v1/config/network", "", to);
    assert_eq!(code, 202, "{body}");
    assert!(body.contains("\"trial\":{\"setting\":{\"mode\":\"static\",\"address\":\"192.168.0.200/24\",\"gateway\":\"192.168.0.2\",\"dns\":\"1.1.1.1\"}"), "{body}");
    // a second change while one waits is refused
    let (code, _) = b.platform_request(0, "PUT", "/api/v1/config/network", "", r#"{"mode":"dhcp","confirm":true}"#);
    assert_eq!(code, 409);
    // in use after the delay, not stored
    b.run_ms(TRIAL_DELAY_MS + 100);
    assert_eq!(b.server.net.ip_now, [192, 168, 0, 200]);
    assert_eq!(b.server.net.stored, Some(NetConfig::DHCP));
    // the old connection cannot confirm
    let (code, body) = b.platform_request(0, "POST", "/api/v1/config/network/confirm", "", "");
    assert_eq!(code, 409, "{body}");
    assert!(body.contains("new address"));
    // unconfirmed: put back after TRIAL_MS
    b.run_ms(TRIAL_MS + 100);
    assert_eq!(b.server.net_trial(), None);
    assert_eq!(b.server.net.ip_now, [192, 168, 0, 155]);
    assert!(b.server.net.dhcp_now);
    assert_eq!(b.server.net.stored, Some(NetConfig::DHCP));

    // again, confirmed from a connection opened after the switch: stored
    b.connect(0);
    let (code, _) = b.platform_request(0, "PUT", "/api/v1/config/network", "", to);
    assert_eq!(code, 202);
    b.run_ms(TRIAL_DELAY_MS + 100);
    b.connect(1);
    let (code, body) = b.platform_request(1, "GET", "/api/v1/config/network", "", "");
    assert_eq!(code, 200);
    assert!(body.contains("\"applied\":true"), "{body}");
    let (code, body) = b.platform_request(1, "POST", "/api/v1/config/network/confirm", "", "");
    assert_eq!(code, 200, "{body}");
    let want = NetConfig { dhcp: false, ip: [192, 168, 0, 200], prefix: 24, gateway: [192, 168, 0, 2], dns: [1, 1, 1, 1], off: false };
    assert_eq!(b.server.net.stored, Some(want));
    b.run_ms(TRIAL_MS + 100);
    assert_eq!(b.server.net.ip_now, [192, 168, 0, 200]);
}

#[test]
fn networking_off_is_confirmed_only_from_the_panel() {
    let mut b = Bench::new();
    b.server.net = lan();
    b.connect(0);
    let (code, body) = b.platform_request(0, "PUT", "/api/v1/config/network", "", r#"{"mode":"off","confirm":true}"#);
    assert_eq!(code, 202, "{body}");
    b.run_ms(TRIAL_DELAY_MS + 100);
    assert!(b.server.net.off_now);
    assert!(b.server.confirm_net_trial());
    b.platform_net();
    assert_eq!(b.server.net.stored, Some(NetConfig::OFF));
    assert!(!b.server.sync.st.system.net_enabled);
    // the panel turns it back on: a trial (it moves the address), kept from the panel
    assert_eq!(b.server.panel_net(NetConfig::DHCP, b.now), Ok(true));
    b.run_ms(TRIAL_DELAY_MS + 100);
    assert!(!b.server.net.off_now);
    assert_eq!(b.server.net.stored, Some(NetConfig::OFF));
    assert!(b.server.confirm_net_trial());
    b.platform_net();
    assert_eq!(b.server.net.stored, Some(NetConfig::DHCP));
}

#[test]
fn a_panel_network_change_has_the_web_pages_trial() {
    let mut b = Bench::new();
    b.server.net = lan();
    // keeps the address (DHCP in use): stored and used at once
    assert_eq!(b.server.panel_net(NetConfig::DHCP, b.now), Ok(false));
    b.platform_net();
    assert_eq!(b.server.net_trial(), None);
    // an unusable address is refused before anything changes
    let bad = NetConfig { dhcp: false, ip: [192, 168, 0, 255], prefix: 24, gateway: [0; 4], dns: [0; 4], off: false };
    assert_eq!(b.server.panel_net(bad, b.now).map_err(|e| e.code), Err(Code::Range));
    // a static address moves it: a trial, a second change refused while it waits
    let to = NetConfig { dhcp: false, ip: [192, 168, 0, 200], prefix: 24, gateway: [192, 168, 0, 2], dns: [0; 4], off: false };
    assert_eq!(b.server.panel_net(to, b.now), Ok(true));
    assert_eq!(b.server.panel_net(NetConfig::OFF, b.now).map_err(|e| e.code), Err(Code::Conflict));
    b.run_ms(TRIAL_DELAY_MS + 100);
    assert_eq!(b.server.net.ip_now, [192, 168, 0, 200]);
    // put back from the panel at once, nothing stored
    assert!(b.server.revert_net_trial());
    b.platform_net();
    assert_eq!(b.server.net.ip_now, [192, 168, 0, 155]);
    assert_eq!(b.server.net.stored, Some(NetConfig::DHCP));
    assert!(!b.server.revert_net_trial());
    // unconfirmed: put back after TRIAL_MS as a client's
    assert_eq!(b.server.panel_net(to, b.now), Ok(true));
    b.run_ms(TRIAL_DELAY_MS + TRIAL_MS + 200);
    assert_eq!(b.server.net_trial(), None);
    assert_eq!(b.server.net.ip_now, [192, 168, 0, 155]);
}

#[test]
fn the_rack_name_and_panel_settings_are_kept_and_fan_out() {
    let mut b = Bench::new();
    b.with_settings(crate::settings::Settings::default());
    assert_eq!(b.server.sync.st.system.hostname.as_str(), "osrf-rack");
    b.ws_open(1);
    b.connect(0);
    let (code, body) = b.platform_request(0, "PUT", "/api/v1/config/system", "", r#"{"name":"FOH Rack #2","panel":{"brightness":40,"timeout_s":120}}"#);
    assert_eq!(code, 200, "{body}");
    assert!(body.contains("\"hostname\":\"foh-rack-2\""), "{body}");
    assert!(body.contains("\"panel\":{\"brightness\":40,\"timeout_s\":120,\"lock\":false}"), "{body}");
    let m = b.ws_read(1);
    assert!(m.iter().any(|m| m.contains("\"/system/name\":\"FOH Rack #2\"") && m.contains("\"/system/network/hostname\":\"foh-rack-2\"") && m.contains("\"/system/panel/brightness\":40")), "{m:?}");
    for bad in [r#"{"name":""}"#, r#"{"name":" x"}"#, r#"{"panel":{"brightness":1}}"#, r#"{"panel":{"timeout_s":4000}}"#, r#"{"name":"ABCDEFGHIJKLMNOPQ"}"#] {
        let (code, body) = b.platform_request(0, "PUT", "/api/v1/config/system", "", bad);
        assert!(code == 400 || code == 409, "{bad}: {code} {body}");
    }
    let (code, body) = b.platform_request(0, "GET", "/api/v1/state/system/panel", "", "");
    assert_eq!(code, 200);
    assert_eq!(body, "{\"brightness\":40,\"timeout_s\":120,\"lock\":false}");
}

#[test]
fn a_password_guards_writes_and_its_own_change() {
    let mut b = Bench::new();
    b.with_settings(crate::settings::Settings::default());
    b.ws_open(1);
    b.connect(0);
    let (code, body) = b.platform_request(0, "PUT", "/api/v1/config/auth", "", r#"{"password":"123"}"#);
    assert_eq!(code, 400, "{body}");
    let (code, body) = b.platform_request(0, "PUT", "/api/v1/config/auth", "", r#"{"password":"s3cret"}"#);
    assert_eq!(code, 200, "{body}");
    assert!(body.contains("\"auth\":true"));
    assert!(b.ws_read(1).iter().any(|m| m.contains("\"/system/auth/enabled\":true")));
    // that ended the WebSocket's login: it is closed (it reconnects and logs in)
    b.pass();
    assert!(b.net.socks[1].closed);
    b.ws_open(1);
    // reads need it too (`a_set_password_locks_the_whole_api`), and writes
    let (code, _) = b.platform_request(0, "GET", "/api/v1/state/system/name", "", "");
    assert_eq!(code, 401);
    let patch = r#"{"changes":{"/mixes/0/master/gain_db":-3}}"#;
    let (code, body) = b.platform_request(0, "PATCH", "/api/v1/state", "", patch);
    assert_eq!(code, 401, "{body}");
    let (code, _) = b.platform_request(0, "PATCH", "/api/v1/state", "Authorization: Bearer nope\r\n", patch);
    assert_eq!(code, 401);
    // held off for a moment after a wrong one, even the right one
    let (code, body) = b.platform_request(0, "PATCH", "/api/v1/state", "Authorization: Bearer s3cret\r\n", patch);
    assert_eq!(code, 401, "{body}");
    b.run_ms(AUTH_HOLD_MS);
    let (code, body) = b.platform_request(0, "PATCH", "/api/v1/state", "Authorization: Bearer s3cret\r\n", patch);
    assert_eq!(code, 200, "{body}");
    // "x:s3cret"
    let (code, body) = b.platform_request(0, "PATCH", "/api/v1/state", "Authorization: Basic eDpzM2NyZXQ=\r\n", patch);
    assert_eq!(code, 200, "{body}");
    // a WebSocket client logs in once
    b.ws_send(1, r#"{"op":"set","id":1,"path":"/mixes/0/master/gain_db","value":-4}"#);
    b.pass();
    assert!(b.ws_read(1).iter().any(|m| m.contains("\"id\":1") && m.contains("unauthorized")));
    b.ws_send(1, r#"{"op":"auth","id":2,"value":"s3cret"}"#);
    b.pass();
    assert!(b.ws_read(1).iter().any(|m| m.contains("\"id\":2") && m.contains("\"ok\":true")));
    b.ws_send(1, r#"{"op":"set","id":3,"path":"/mixes/0/master/gain_db","value":-4}"#);
    for _ in 0..5 {
        b.pass();
    }
    let m = b.ws_read(1);
    assert!(m.iter().any(|m| m.contains("\"id\":3") && m.contains("\"ok\":true")), "{m:?}");
    // changing or clearing it needs the current one, even with the header
    let (code, _) = b.platform_request(0, "PUT", "/api/v1/config/auth", "Authorization: Bearer s3cret\r\n", r#"{"password":null}"#);
    assert_eq!(code, 401);
    b.run_ms(AUTH_HOLD_MS);
    let (code, body) = b.platform_request(0, "PUT", "/api/v1/config/auth", "", r#"{"password":null,"current":"s3cret"}"#);
    assert_eq!(code, 200, "{body}");
    assert!(body.contains("\"auth\":false"));
    let (code, _) = b.platform_request(0, "PATCH", "/api/v1/state", "", patch);
    assert_eq!(code, 200);
    // the panel sets one without the current one
    let mut s = b.server.settings().unwrap().clone();
    s.auth = Some(crate::settings::Secret::new([7; 8], "4321"));
    b.server.request_settings(&s);
    b.platform_settings();
    assert!(b.server.sync.st.system.auth);
}

#[test]
fn the_firmware_page_lists_the_racks_parts() {
    static PARTS: [Part; 1] = [Part { id: "panel", name: "Front panel", version: None, update: Some("usb"), note: "n" }];
    let mut b = Bench::new();
    b.server.set_parts(&PARTS);
    b.connect(0);
    let (code, body) = b.request(0, "GET", "/api/v1/firmware", "");
    assert_eq!(code, 200);
    assert!(body.starts_with("{\"parts\":[{\"id\":\"rack\""), "{body}");
    assert!(body.contains("{\"id\":\"panel\",\"name\":\"Front panel\",\"version\":null,\"build\":null,\"update\":\"usb\",\"note\":\"n\"}"), "{body}");
    // the panel reports its own firmware (configuration schema 11)
    b.server.set_part_version(0, Some(("0.1.0", "3")));
    let (_, body) = b.request(0, "GET", "/api/v1/firmware", "");
    assert!(body.contains("{\"id\":\"panel\",\"name\":\"Front panel\",\"version\":\"0.1.0\",\"build\":\"3\",\"update\""), "{body}");
    b.server.set_part_version(0, None);
    let (_, body) = b.request(0, "GET", "/api/v1/firmware", "");
    assert!(body.contains("\"version\":null,\"build\":null"), "{body}");
}

#[test]
fn bad_requests_close_cleanly() {
    let mut b = Bench::new();
    b.connect(0);
    b.send(0, b"NONSENSE\r\n\r\n");
    let (code, _) = b.response(0);
    assert_eq!(code, 400);
    assert!(b.net.socks[0].closed);
    b.connect(0);
    let big = std::format!("PATCH /api/v1/state HTTP/1.1\r\nContent-Length: 5000\r\n\r\n");
    b.send(0, big.as_bytes());
    let (code, _) = b.response(0);
    assert_eq!(code, 413);
    // an idle connection is closed
    b.connect(1);
    for _ in 0..600 {
        b.pass();
    }
    assert!(b.net.socks[1].closed);
}

/// The rack UI as the VisionCB rack's M4 serves it (osrf-web-ui).
static UI: [Asset; 3] = [
    Asset { path: osrf_web_ui::INDEX_HTML_PATH, content_type: osrf_web_ui::INDEX_HTML_TYPE, gz: osrf_web_ui::INDEX_HTML },
    Asset { path: osrf_web_ui::APP_CSS_PATH, content_type: osrf_web_ui::APP_CSS_TYPE, gz: osrf_web_ui::APP_CSS },
    Asset { path: osrf_web_ui::APP_JS_PATH, content_type: osrf_web_ui::APP_JS_TYPE, gz: osrf_web_ui::APP_JS },
];

fn gunzip(gz: &[u8]) -> Vec<u8> {
    use std::io::Read;
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(gz).read_to_end(&mut out).unwrap();
    out
}

impl Bench {
    /// A response with a Content-Length body, as bytes: (head, body, passes it took, the most
    /// bytes one pass put in the socket).
    fn file_response(&mut self, i: usize) -> (String, Vec<u8>, usize, usize) {
        let mut got = Vec::new();
        let mut most = 0;
        for pass in 1..500 {
            self.pass();
            let t = self.take(i);
            most = most.max(t.len());
            got.extend(t);
            let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
            let head = String::from_utf8(got[..end].to_vec()).unwrap();
            let n: usize = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")).map_or(0, |l| l.parse().unwrap());
            if got.len() >= end + 4 + n {
                assert_eq!(got.len(), end + 4 + n, "bytes after the body");
                return (head, got[end + 4..].to_vec(), pass, most);
            }
        }
        panic!("no response");
    }
    fn get_file(&mut self, i: usize, path: &str, extra: &str) -> (String, Vec<u8>, usize, usize) {
        let req = std::format!("GET {path} HTTP/1.1\r\nHost: rack\r\nAccept-Encoding: gzip, deflate\r\n{extra}\r\n");
        self.send(i, req.as_bytes());
        self.file_response(i)
    }
}

#[test]
fn the_web_ui_is_served_gzipped_with_its_headers() {
    let mut b = Bench::new();
    b.server.set_ui(&UI, osrf_web_ui::ETAG);
    b.connect(0);
    let files = [
        ("/", osrf_web_ui::INDEX_HTML_PACKED, "text/html; charset=utf-8"),
        ("/index.html", osrf_web_ui::INDEX_HTML_PACKED, "text/html; charset=utf-8"),
        ("/app.css", osrf_web_ui::APP_CSS_PACKED, "text/css; charset=utf-8"),
        ("/app.js", osrf_web_ui::APP_JS_PACKED, "text/javascript; charset=utf-8"),
    ];
    let etag = std::format!("ETag: \"{}\"", osrf_web_ui::ETAG);
    for (path, src, ctype) in files {
        // one keep-alive connection for all of them, as a browser's page load
        let (head, body, passes, most) = b.get_file(0, path, "");
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{path}: {head}");
        let lines: Vec<&str> = head.lines().collect();
        assert!(lines.contains(&std::format!("Content-Type: {ctype}").as_str()), "{path}: {head}");
        assert!(lines.contains(&"Content-Encoding: gzip"), "{path}: {head}");
        assert!(lines.contains(&"Cache-Control: no-cache"), "{path}: {head}");
        assert!(lines.contains(&etag.as_str()), "{path}: {head}");
        assert!(lines.contains(&std::format!("Content-Length: {}", body.len()).as_str()), "{path}: {head}");
        assert_eq!(gunzip(&body), std::fs::read(src).unwrap(), "{path}");
        // bounded: a pass writes at most the server's scratch (3 KB here) plus the head, so
        // app.js (~16 KB gzipped) takes several passes
        assert!(most <= 3072 + 256, "{path}: {most} bytes in one pass");
        if body.len() > 4096 {
            assert!(passes >= body.len() / 4096, "{path}: {passes} passes");
        }
    }
    assert!(!b.net.socks[0].closed);
    // a client with the files gets 304 and no body; a stale ETag gets the file
    let (head, body, _, _) = b.get_file(0, "/app.js", &std::format!("If-None-Match: \"{}\"\r\n", osrf_web_ui::ETAG));
    assert!(head.starts_with("HTTP/1.1 304 Not Modified\r\n") && head.contains(&etag), "{head}");
    assert!(body.is_empty());
    let (head, body, _, _) = b.get_file(0, "/app.js", "If-None-Match: \"00000000\"\r\n");
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
    assert_eq!(body.len(), osrf_web_ui::APP_JS.len());
    // the API still answers on the same connection
    let (code, body) = b.request(0, "GET", "/api/v1/info", "");
    assert_eq!(code, 200, "{body}");
    // no such file; not a GET
    let (code, body) = b.request(0, "GET", "/favicon.ico", "");
    assert_eq!(code, 404);
    assert!(body.contains("no such file"), "{body}");
    let (code, _) = b.request(0, "POST", "/index.html", "");
    assert_eq!(code, 404);
}

#[test]
fn a_page_load_shares_the_passes_with_a_websocket_client() {
    let mut b = Bench::new();
    b.server.set_ui(&UI, osrf_web_ui::ETAG);
    b.ws_open(1);
    b.ws_send(1, r#"{"op":"meters","rate_hz":10,"format":"binary"}"#);
    b.pass();
    b.ws_read(1);
    b.connect(0);
    b.send(0, b"GET /app.js HTTP/1.1\r\nHost: rack\r\n\r\n");
    let (mut got, mut frames) = (Vec::new(), 0);
    for _ in 0..50 {
        b.pass();
        got.extend(b.take(0));
        frames += b.ws_read(1).iter().filter(|m| m.starts_with("<binary")).count();
    }
    assert!(got.ends_with(&osrf_web_ui::APP_JS[osrf_web_ui::APP_JS.len() - 64..]));
    // the meter stream kept its rate while the file went out
    assert!((9..=11).contains(&frames), "{frames}");
}

/// A gated file (the VisionCB's NOR): nothing of it is read while the gate is shut, every read
/// is inside one `begin`/`end`, and it resumes where it stopped once the gate opens.
#[test]
fn a_gated_file_waits_while_the_gate_is_shut() {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
    static OPEN: AtomicBool = AtomicBool::new(true);
    static INSIDE: AtomicU32 = AtomicU32::new(0);
    static BEGUN: AtomicU32 = AtomicU32::new(0);
    fn begin() -> bool {
        if !OPEN.load(SeqCst) {
            return false;
        }
        assert_eq!(INSIDE.fetch_add(1, SeqCst), 0, "begin twice");
        BEGUN.fetch_add(1, SeqCst);
        true
    }
    fn end() {
        assert_eq!(INSIDE.fetch_sub(1, SeqCst), 1, "end without begin");
    }
    let mut b = Bench::new();
    b.server.set_ui(&UI, osrf_web_ui::ETAG);
    b.server.set_ui_gate(FileGate { begin, end });
    b.connect(0);
    b.send(0, b"GET /app.js HTTP/1.1\r\nHost: rack\r\n\r\n");
    let mut got = Vec::new();
    // part of the file, then the gate shut: the head and what was read, nothing more
    while got.len() < 4096 {
        b.pass();
        got.extend(b.take(0));
    }
    OPEN.store(false, SeqCst);
    let (held, begun) = (got.len(), BEGUN.load(SeqCst));
    for _ in 0..20 {
        b.pass();
        got.extend(b.take(0));
    }
    assert_eq!(got.len(), held, "bytes sent with the gate shut");
    assert_eq!(BEGUN.load(SeqCst), begun);
    OPEN.store(true, SeqCst);
    for _ in 0..50 {
        b.pass();
        got.extend(b.take(0));
    }
    assert_eq!(INSIDE.load(SeqCst), 0);
    let end = got.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    assert_eq!(&got[end..], osrf_web_ui::APP_JS);
    assert!(BEGUN.load(SeqCst) > begun);
    // the API needs no gate
    OPEN.store(false, SeqCst);
    let (code, _) = b.request(0, "GET", "/api/v1/info", "");
    assert_eq!(code, 200);
}

/// What the classic web UI (web/control/app.js, served by the mock, no longer by the rack) asks of
/// a rack, against this server: which of its
/// requests the VisionCB rack answers and which it refuses (`unsupported`).
#[test]
fn the_web_uis_requests_on_this_rack() {
    let mut b = Bench::new();
    b.server.set_ui(&UI, osrf_web_ui::ETAG);
    b.connect(0);
    // REST, as app.js calls them
    let (_, plan) = b.request(0, "GET", "/api/v1/chanplan?carrier=0", "");
    let at = plan.find("\"groups\":[{\"name\":\"").expect(&plan) + 19;
    let group = String::from(&plan[at..at + plan[at..].find('"').unwrap()]);
    for (method, path, body, want) in [
        ("GET", "/api/v1/state", "", 200),
        ("GET", "/api/v1/chanplan?carrier=0", "", 200),
        ("GET", "/api/v1/chanplan?carrier=1", "", 200),
        ("GET", "/api/v1/config", "", 200),
        ("PUT", "/api/v1/config?confirm=1", "{}", 501),
        ("POST", "/api/v1/firmware", "x", 501),
    ] {
        let (code, out) = b.request(0, method, path, body);
        assert_eq!(code, want, "{method} {path}: {out}");
    }
    // WebSocket ops, as app.js sends them
    b.ws_open(1);
    let ws = |b: &mut Bench, msg: &str| -> String {
        b.ws_send(1, msg);
        for _ in 0..80 {
            b.pass();
            if let Some(r) = b.ws_read(1).into_iter().find(|m| m.starts_with("{\"op\":\"result\"")) {
                return r;
            }
        }
        panic!("no result for {msg}");
    };
    let ok = |r: &str| r.contains("\"ok\":true");
    let unsupported = |r: &str| r.contains("\"code\":\"unsupported\"");
    // applied by the rack
    for m in [
        r#"{"op":"set","path":"/mixes/0/master/gain_db","value":-3,"confirm":false,"id":1}"#,
        r#"{"op":"set","path":"/mixes/0/master/mute","value":true,"confirm":false,"id":2}"#,
        r#"{"op":"set","path":"/mixes/0/name","value":"Vox","confirm":false,"id":3}"#,
        r#"{"op":"meters","rate_hz":30,"format":"binary","id":4}"#,
        r#"{"op":"set","path":"/carriers/0/link_mode","value":"standard","confirm":true,"id":5}"#,
        // held by the API server (an input pair's link: how clients pick inputs)
        r#"{"op":"set","path":"/inputs/0/stereo","value":true,"confirm":false,"id":12}"#,
    ] {
        let r = ws(&mut b, m);
        assert!(ok(&r), "{m}: {r}");
    }
    // refused as unsupported: the UI's other writes and every action
    // the mix page's quick source (setOnlySource): one input at 0 dB centred, the rest off
    let ids: Vec<usize> = b.server.sync.st.present_inputs().collect();
    assert!(ids.len() >= 2, "{ids:?}");
    let mut changes = String::new();
    for &i in &ids {
        let on = i == ids[1];
        changes += &std::format!("\"/mixes/1/sends/{i}/gain_db\":{},", if on { 0 } else { -90 });
        if on {
            changes += &std::format!("\"/mixes/1/sends/{i}/mute\":false,\"/mixes/1/sends/{i}/pan\":0,");
        }
    }
    changes.pop();
    // the UI sends it as a WebSocket patch; longer than ws_send's one-byte length, so over
    // REST here (the same Sync::request path)
    let quick = std::format!(r#"{{"changes":{{{changes}}},"confirm":false}}"#);
    let (code, out) = b.request(0, "PATCH", "/api/v1/state", &quick);
    assert_eq!(code, 200, "{quick}: {out}");
    // a channel pick from the plan (the RF page's channel buttons): applied since the Group / Ch
    // work (visioncb-group-ch)
    let pick = std::format!(r#"{{"op":"patch","changes":{{"/carriers/0/group":"{group}","/carriers/0/channel":1}},"confirm":true,"id":25}}"#);
    let r = ws(&mut b, &pick);
    assert!(ok(&r), "{pick}: {r}");
    for m in [
        r#"{"op":"set","path":"/inputs/0/name","value":"Kick","confirm":false,"id":10}"#,
        r#"{"op":"set","path":"/inputs/0/trim_db","value":3,"confirm":false,"id":11}"#,
        r#"{"op":"set","path":"/system/name","value":"Rack","confirm":false,"id":13}"#,
        r#"{"op":"set","path":"/system/osc/enabled","value":false,"confirm":false,"id":14}"#,
        r#"{"op":"set","path":"/system/osc/port","value":10031,"confirm":false,"id":15}"#,
        r#"{"op":"set","path":"/clock/source","value":"internal","confirm":true,"id":16}"#,
        r#"{"op":"set","path":"/carriers/0/tx_power_mw","value":10,"confirm":false,"id":18}"#,
        r#"{"op":"set","path":"/carriers/1/freq_khz","value":480000,"confirm":true,"id":19}"#,
        r#"{"op":"set","path":"/clock/reference","value":"auto","confirm":true,"id":24}"#,
        r#"{"op":"patch","changes":{"/system/network/dhcp":true},"confirm":true,"id":26}"#,
        // a send fader that is not a route (Q5)
        r#"{"op":"set","path":"/mixes/0/sends/0/gain_db","value":-6,"confirm":false,"id":27}"#,
        r#"{"op":"action","name":"mix_reset","args":{"mix":0},"confirm":false,"id":20}"#,
        r#"{"op":"action","name":"identify","args":{"slot":0},"confirm":false,"id":21}"#,
        r#"{"op":"action","name":"scene_recall","args":{"id":0},"confirm":false,"id":22}"#,
        r#"{"op":"action","name":"reboot","args":{},"confirm":true,"id":23}"#,
    ] {
        let r = ws(&mut b, m);
        assert!(unsupported(&r), "{m}: {r}");
    }
}


/// The RF switch on this rack (2026-10-26): a radio's own `rf_on` staged and put on air by
/// `apply`, the system switch `/system/rf_on` at once with confirm, refused while the show lock
/// is on and without the password when one is set; the system switch off keeps each radio's own,
/// so turning it back on restores exactly what was on; every client hears both.
#[test]
fn the_rf_switches_on_this_rack() {
    let mut b = Bench::new();
    b.connect(0);
    let (_, doc) = b.request(0, "GET", "/api/v1/state", "");
    assert!(doc.contains(r#""rf_switch":true"#), "{doc}");
    assert!(doc.contains(r#""rf_on":true,"uptime_s""#), "the system switch in /system: {doc}");
    b.ws_open(1);
    b.ws_open(2);
    let other = std::cell::RefCell::new(Vec::<String>::new());
    let ws = |b: &mut Bench, msg: &str| -> String {
        b.ws_send(1, msg);
        for _ in 0..400 {
            b.pass();
            other.borrow_mut().extend(b.ws_read(2));
            if let Some(r) = b.ws_read(1).into_iter().find(|m| m.starts_with("{\"op\":\"result\"")) {
                return r;
            }
        }
        panic!("no result for {msg}");
    };
    let seen = |b: &mut Bench| -> String {
        other.borrow_mut().extend(b.ws_read(2));
        let v: Vec<String> = other.borrow_mut().drain(..).collect();
        v.join("\n")
    };
    // the show lock (on at boot) refuses the system switch, and the staged one
    let r = ws(&mut b, r#"{"op":"set","path":"/system/rf_on","value":false,"confirm":true,"id":1}"#);
    assert!(r.contains(r#""code":"locked""#), "{r}");
    let r = ws(&mut b, r#"{"op":"set","path":"/air/carriers/0/rf_on","value":false,"id":2}"#);
    assert!(r.contains(r#""code":"locked""#), "{r}");
    assert!(b.m7.snap.system_rf_on && b.m7.snap.rf_on);
    ws(&mut b, r#"{"op":"set","path":"/air/lock","value":false,"id":3}"#);
    // the system switch needs confirm (C7)
    let r = ws(&mut b, r#"{"op":"set","path":"/system/rf_on","value":false,"id":4}"#);
    assert!(r.contains(r#""code":"needs_confirm""#), "{r}");
    assert!(b.m7.snap.system_rf_on);
    // a radio's own: staged (nothing on air moves), then apply
    let r = ws(&mut b, r#"{"op":"set","path":"/air/carriers/0/rf_on","value":false,"id":5}"#);
    assert!(r.contains(r#""ok":true"#), "{r}");
    assert!(b.m7.snap.rf_on, "staged only");
    let r = ws(&mut b, r#"{"op":"action","name":"apply","confirm":true,"id":6}"#);
    assert!(r.contains(r#""ok":true"#), "{r}");
    assert!(!b.m7.snap.rf_on && b.m7.snap.system_rf_on);
    let s = seen(&mut b);
    assert!(s.contains(r#""/carriers/0/rf_on":false"#) && s.contains(r#""/carriers/0/state":"off""#), "{s}");
    // the system switch off, at once, with confirm: the radio keeps its own (off)
    let r = ws(&mut b, r#"{"op":"set","path":"/system/rf_on","value":false,"confirm":true,"id":7}"#);
    assert!(r.contains(r#""ok":true"#), "{r}");
    assert!(!b.m7.snap.system_rf_on && !b.m7.snap.rf_on);
    assert!(seen(&mut b).contains(r#""/system/rf_on":false"#));
    // the radio back on (apply) while the system is off: still off air
    ws(&mut b, r#"{"op":"set","path":"/air/carriers/0/rf_on","value":true,"id":8}"#);
    let r = ws(&mut b, r#"{"op":"action","name":"apply","confirm":true,"id":9}"#);
    assert!(r.contains(r#""ok":true"#), "{r}");
    assert!(b.m7.snap.rf_on && !b.m7.snap.system_rf_on);
    let (_, st) = b.request(0, "GET", "/api/v1/state/carriers/0/state", "");
    assert!(st.contains("off"), "{st}");
    // the system back on: exactly what was on before
    let r = ws(&mut b, r#"{"op":"set","path":"/system/rf_on","value":true,"confirm":true,"id":10}"#);
    assert!(r.contains(r#""ok":true"#), "{r}");
    assert!(b.m7.snap.rf_on && b.m7.snap.system_rf_on);
    let (_, st) = b.request(0, "GET", "/api/v1/state/carriers/0/state", "");
    assert!(st.contains("on_air"), "{st}");
    // a show file does not carry the system switch (loading one must not take the rack off air)
    let (_, cfg) = b.request(0, "GET", "/api/v1/config", "");
    assert!(!cfg.contains("/system/rf_on"), "{cfg}");
    // a panel change of the rack (the M4's own path) reaches every client
    b.m7.snap.system_rf_on = false;
    b.pass();
    assert!(seen(&mut b).contains(r#""/system/rf_on":false"#));
    b.m7.snap.system_rf_on = true;
    b.pass();
    // with a password: the switch is a write like any other
    let (code, body) = b.platform_request(0, "PUT", "/api/v1/config/auth", "", r#"{"password":"s3cret"}"#);
    assert_eq!(code, 200, "{body}");
    let patch = r#"{"changes":{"/system/rf_on":false},"confirm":true}"#;
    let (code, body) = b.platform_request(0, "PATCH", "/api/v1/state", "", patch);
    assert_eq!(code, 401, "{body}");
    assert!(b.m7.snap.system_rf_on);
    let (code, body) = b.platform_request(0, "PATCH", "/api/v1/state", "Authorization: Bearer s3cret\r\n", patch);
    assert_eq!(code, 200, "{body}");
    assert!(!b.m7.snap.system_rf_on);
    // reads need it too (a set password locks the whole API, 2026-10-26)
    let (code, _) = b.platform_request(0, "GET", "/api/v1/state/system/rf_on", "", "");
    assert_eq!(code, 401);
    let (code, body) = b.platform_request(0, "GET", "/api/v1/state/system/rf_on", "Authorization: Bearer s3cret\r\n", "");
    assert_eq!(code, 200);
    assert!(body.contains("false"), "{body}");
}

/// The rack UI's (web/rack-ui) request sequence against this rack: the reads it starts from,
/// the show lock, staged air settings (layout and a 1 kHz frequency) put on air by `apply` in
/// its steps, `undo` and `discard`, the live route / level / name, and what the rack refuses;
/// every change reaches a second WebSocket client.
#[test]
fn the_rack_uis_requests_on_this_rack() {
    let mut b = Bench::new();
    b.connect(0);
    let (code, doc) = b.request(0, "GET", "/api/v1/state", "");
    assert_eq!(code, 200);
    assert!(doc.contains(r#""features":{"radios":1,"pairing":false,"packs":false,"scan":false"#), "{doc}");
    assert!(doc.contains(r#""air":{"lock":true,"dirty":false,"undo":false,"preset":null,"carriers":[{"id":0,"rf_on":true,"freq_khz":471552"#), "{doc}");
    assert!(doc.contains(r#""route":[0,1],"linked":true"#), "{doc}");
    let (code, modes) = b.request(0, "GET", "/api/v1/link_modes?carrier=0", "");
    assert_eq!(code, 200, "{modes}");
    assert!(modes.starts_with(r#"{"carrier":0,"radio_profile":"#), "{modes}");
    assert!(modes.contains(r#"{"id":0,"name":"standard","label":"#) && modes.contains(r#""SS""#), "{modes}");
    assert!(modes.contains(r#""latency_us":1607,"measured_us":2754,"measured":"2026-10-26, "#), "{modes}");
    let (code, _) = b.request(0, "GET", "/api/v1/link_modes?carrier=2", "");
    assert_eq!(code, 400);
    let (code, _) = b.request(0, "GET", "/api/v1/chanplan?carrier=0", "");
    assert_eq!(code, 200);

    b.ws_open(1);
    b.ws_open(2);
    // the second client reads what arrives every pass, as a browser does
    let other = std::cell::RefCell::new(Vec::<String>::new());
    let ws = |b: &mut Bench, msg: &str| -> String {
        b.ws_send(1, msg);
        for _ in 0..400 {
            b.pass();
            other.borrow_mut().extend(b.ws_read(2));
            if let Some(r) = b.ws_read(1).into_iter().find(|m| m.starts_with("{\"op\":\"result\"")) {
                return r;
            }
        }
        panic!("no result for {msg}");
    };
    let seen = |b: &mut Bench| -> String {
        other.borrow_mut().extend(b.ws_read(2));
        let v: Vec<String> = other.borrow_mut().drain(..).collect();
        v.join("\n")
    };
    let _ = seen(&mut b);
    // locked at boot: staged edits and apply are refused
    let r = ws(&mut b, r#"{"op":"set","path":"/air/carriers/0/freq_khz","value":480123,"id":1}"#);
    assert!(r.contains(r#""code":"locked""#), "{r}");
    let r = ws(&mut b, r#"{"op":"set","path":"/air/lock","value":false,"id":2}"#);
    assert!(r.contains(r#""ok":true"#), "{r}");
    assert!(seen(&mut b).contains(r#""changes":{"/air/lock":false}"#));
    // staged: a frequency at 1 kHz and one mix to Deactivated; nothing on air moves
    let r = ws(&mut b, r#"{"op":"patch","changes":{"/air/carriers/0/freq_khz":480123},"id":3}"#);
    assert!(r.contains(r#""ok":true"#), "{r}");
    let r = ws(
        &mut b,
        r#"{"op":"patch","changes":{"/air/carriers/0/layout":["stereo"],"/air/carriers/0/mixes":[0],"/air/carriers/0/inactive_mixes":[1],"/air/carriers/0/inactive_layout":["stereo"]},"id":4}"#,
    );
    assert!(r.contains(r#""ok":true"#), "{r}");
    let other = seen(&mut b);
    assert!(other.contains(r#""/air/carriers/0/freq_khz":480123"#) && other.contains(r#""/air/carriers/0/inactive_mixes":[1]"#), "{other}");
    assert_eq!((b.m7.snap.khz, b.m7.snap.active_count()), (471_552, 2));
    assert!(b.server.sync.st.air.dirty);
    // what the staged settings are checked against: the 470 MHz floor, the layout table, and
    // staged and live changes apart
    let r = ws(&mut b, r#"{"op":"set","path":"/air/carriers/0/freq_khz","value":470100,"id":5}"#);
    assert!(r.contains(r#""code":"range""#), "{r}");
    let r = ws(&mut b, r#"{"op":"set","path":"/air/carriers/0/layout","value":["stereo","stereo","stereo","stereo","stereo","stereo","stereo","stereo"],"id":6}"#);
    assert!(r.contains(r#""code":"conflict""#), "{r}");
    let r = ws(&mut b, r#"{"op":"patch","changes":{"/air/carriers/0/freq_khz":480000,"/mixes/0/name":"Vox"},"id":7}"#);
    assert!(r.contains(r#""code":"conflict""#), "{r}");
    // apply: confirm, then the layout step and the frequency step, settled once
    let (code, out) = b.request(0, "POST", "/api/v1/actions/apply", "{}");
    assert_eq!(code, 409, "{out}");
    let (code, out) = b.request(0, "POST", "/api/v1/actions/apply?confirm=1", r#"{"follow":[]}"#);
    assert_eq!(code, 200, "{out}");
    assert_eq!((b.m7.snap.khz, b.m7.snap.active_count()), (480_123, 1));
    let st = &b.server.sync.st;
    assert!(!st.air.dirty && st.air.undo.is_some());
    assert_eq!((st.carriers[0].freq_khz, st.carriers[0].layout.len(), st.carriers[0].inactive.len()), (480_123, 1, 1));
    let other = seen(&mut b);
    assert!(other.contains(r#""/carriers/0/freq_khz":480123"#) && other.contains(r#""/air/dirty":false"#), "{other}");
    // undo stages what was on air before; discard drops it
    let r = ws(&mut b, r#"{"op":"action","name":"undo","confirm":false,"id":8}"#);
    assert!(r.contains(r#""ok":true"#), "{r}");
    assert_eq!((b.server.sync.st.air.dirty, b.server.sync.st.staged(0).freq_khz), (true, 471_552));
    let r = ws(&mut b, r#"{"op":"action","name":"discard","confirm":false,"id":9}"#);
    assert!(r.contains(r#""ok":true"#) && !b.server.sync.st.air.dirty, "{r}");
    // undo again, and apply over the WebSocket: back to two stereo mixes on 471.552
    ws(&mut b, r#"{"op":"action","name":"undo","id":10}"#);
    let r = ws(&mut b, r#"{"op":"action","name":"apply","args":{"follow":[]},"confirm":true,"id":11}"#);
    assert!(r.contains(r#""id":11,"ok":true"#), "{r}");
    assert_eq!((b.m7.snap.khz, b.m7.snap.active_count()), (471_552, 2));
    // live: the matrix route (inputs swapped), a level, a name; seen by the other client
    let r = ws(&mut b, r#"{"op":"set","path":"/mixes/0/route","value":[1,0],"id":12}"#);
    assert!(r.contains(r#""ok":true"#), "{r}");
    let d = b.m7.snap.definitions[0].unwrap();
    assert_eq!((d.left, d.right), (1, 0));
    assert!(seen(&mut b).contains(r#""/mixes/0/route":[1,0]"#));
    let r = ws(&mut b, r#"{"op":"patch","changes":{"/mixes/1/route":[1,1],"/mixes/1/master/gain_db":-6.5},"id":13}"#);
    assert!(r.contains(r#""ok":true"#), "{r}");
    let d = b.m7.snap.definitions[1].unwrap();
    assert_eq!((d.left, d.right, d.gain), (1, 1, -65));
    let r = ws(&mut b, r#"{"op":"set","path":"/mixes/1/name","value":"Drums","id":14}"#);
    assert!(r.contains(r#""ok":true"#), "{r}");
    let r = ws(&mut b, r#"{"op":"set","path":"/mixes/0/linked","value":false,"id":15}"#);
    assert!(r.contains(r#""ok":true"#), "{r}");
    assert!(seen(&mut b).contains(r#""/mixes/0/linked":false"#));
    // refused: what /features says this rack has not
    for m in [
        r#"{"op":"action","name":"pair","args":{"carrier":0},"id":20}"#,
        r#"{"op":"action","name":"preset_store","args":{"name":"A"},"id":21}"#,
        r#"{"op":"set","path":"/carriers/0/tx_power_mw","value":10,"id":22}"#,
        r#"{"op":"set","path":"/mixes/0/route","value":[5,0],"id":23}"#,
    ] {
        let r = ws(&mut b, m);
        assert!(r.contains(r#""ok":false"#), "{m}: {r}");
    }
    // locked again: apply refused
    ws(&mut b, r#"{"op":"set","path":"/air/lock","value":true,"id":30}"#);
    let (code, out) = b.request(0, "POST", "/api/v1/actions/apply?confirm=1", "{}");
    assert_eq!(code, 409, "{out}");
    assert!(out.contains(r#""code":"locked""#), "{out}");
    let r = ws(&mut b, r#"{"op":"action","name":"undo","id":31}"#);
    assert!(r.contains(r#""code":"locked""#), "{r}");
}


/// The OpenAPI document's tables against this server: every endpoint it calls applied routes
/// here (no 404, no 501), every one it calls unsupported answers 501; the same for the actions.
#[test]
fn the_openapi_tables_match_the_rack_server() {
    use crate::openapi::{Rack, ACTIONS, ENDPOINTS};
    let mut b = Bench::new();
    // a platform with a preset store (the VisionCB rack's M4); none kept
    b.server.set_preset_reader(|_, _| false);
    b.connect(0);
    for e in ENDPOINTS {
        if e.path == "/ws" {
            continue;
        }
        let q = if e.query.is_some() && e.method == "get" { "?carrier=0" } else { "" };
        let (code, out) = b.request(0, &e.method.to_uppercase(), &std::format!("/api/v1{}{q}", e.path), "{}");
        match e.rack {
            Rack::Yes => assert!(code != 404 && code != 501, "{} {}: {code} {out}", e.method, e.path),
            Rack::No => assert_eq!(code, 501, "{} {}: {out}", e.method, e.path),
        }
    }
    for a in ACTIONS {
        let (code, out) = b.request(0, "POST", &std::format!("/api/v1/actions/{}", a.name), "{}");
        match a.rack {
            Rack::Yes => assert!(code != 501 && !out.contains("no such action"), "{}: {code} {out}", a.name),
            Rack::No => assert_eq!(code, 501, "{}: {out}", a.name),
        }
    }
}

/// Presets on a rack: stored through the platform (here a map standing in for the M7's
/// settings store and the shared block), listed in /presets for every client, recalled into
/// /air (frequencies on request) and put on air whole by apply, the live part included.
#[test]
fn presets_go_through_the_rack_store_and_apply() {
    use std::sync::Mutex;
    static KEPT: Mutex<[Option<[u8; crate::preset::RECORD_BYTES]>; crate::preset::MAX_PRESETS]> = Mutex::new([None; crate::preset::MAX_PRESETS]);
    fn read(slot: u8, out: &mut [u8; crate::preset::RECORD_BYTES]) -> bool {
        match KEPT.lock().unwrap()[slot as usize] {
            Some(b) => {
                *out = b;
                true
            }
            None => false,
        }
    }
    let mut b = Bench::new();
    b.server.set_preset_reader(read);
    assert!(b.server.sync.st.features.presets);
    b.connect(0);
    b.ws_open(1);
    b.ws_open(2);
    // the platform: what the server asks to keep, kept, and reported back
    let platform = |b: &mut Bench| {
        if let Some((slot, rec)) = b.server.take_preset_request() {
            KEPT.lock().unwrap()[slot as usize] = rec;
            let p = rec.and_then(|r| crate::preset::Preset::decode(&r));
            let (s, n) = (&mut b.server, &mut b.net);
            let mut bufs = Bufs { rx: &mut b.rx, tx: &mut b.tx };
            s.set_preset(slot, p.as_ref(), n, &mut bufs);
        }
    };
    let ws = |b: &mut Bench, msg: &str| -> String {
        b.ws_send(1, msg);
        for _ in 0..400 {
            b.pass();
            platform(b);
            if let Some(r) = b.ws_read(1).into_iter().find(|m| m.starts_with("{\"op\":\"result\"")) {
                return r;
            }
        }
        panic!("no result for {msg}");
    };
    let _ = b.ws_read(2);
    // store the applied setup (no lock needed: nothing goes on air)
    ws(&mut b, r#"{"op":"set","path":"/mixes/0/name","value":"Vox","id":1}"#);
    let r = ws(&mut b, r#"{"op":"action","name":"preset_store","args":{"name":"Band B"},"id":2}"#);
    assert!(r.contains(r#""id":2,"ok":true"#), "{r}");
    assert_eq!(b.server.sync.st.presets.len(), 1);
    assert!(b.ws_read(2).iter().any(|m| m.contains(r#""reload":true"#)), "the other client hears of it");
    let (code, list) = b.request(0, "GET", "/api/v1/state/presets", "");
    assert_eq!(code, 200);
    assert_eq!(list, r#"[{"id":0,"name":"Band B","link_mode":"standard","freq_khz":[471552,520000]}]"#);
    // change the air and a name, then recall with its frequencies: staged, then applied
    ws(&mut b, r#"{"op":"set","path":"/air/lock","value":false,"id":3}"#);
    ws(&mut b, r#"{"op":"set","path":"/air/carriers/0/freq_khz","value":480123,"id":4}"#);
    let r = ws(&mut b, r#"{"op":"action","name":"apply","confirm":true,"id":5}"#);
    assert!(r.contains(r#""ok":true"#), "{r}");
    ws(&mut b, r#"{"op":"set","path":"/mixes/0/name","value":"Gtr","id":6}"#);
    assert_eq!((b.m7.snap.khz, b.server.sync.st.mixes[0].name.as_str()), (480_123, "Gtr"));
    let r = ws(&mut b, r#"{"op":"action","name":"preset_recall","args":{"id":0,"frequencies":true},"id":7}"#);
    assert!(r.contains(r#""ok":true"#), "{r}");
    let st = &b.server.sync.st;
    assert_eq!((st.air.dirty, st.staged(0).freq_khz, st.air.preset.as_ref().map(|p| p.0)), (true, 471_552, Some(0)));
    assert_eq!(b.m7.snap.khz, 480_123, "a recall applies nothing");
    let r = ws(&mut b, r#"{"op":"action","name":"apply","confirm":true,"id":8}"#);
    assert!(r.contains(r#""id":8,"ok":true"#), "{r}");
    assert_eq!((b.m7.snap.khz, b.server.sync.st.mixes[0].name.as_str()), (471_552, "Vox"), "the air settings and the live part");
    assert!(b.server.sync.st.air.preset.is_none() && !b.server.sync.st.air.dirty);
    // recall without frequencies keeps the frequency on air
    ws(&mut b, r#"{"op":"set","path":"/air/carriers/0/freq_khz","value":490000,"id":9}"#);
    ws(&mut b, r#"{"op":"action","name":"apply","confirm":true,"id":10}"#);
    ws(&mut b, r#"{"op":"action","name":"preset_recall","args":{"id":0},"id":11}"#);
    assert_eq!(b.server.sync.st.staged(0).freq_khz, 490_000);
    ws(&mut b, r#"{"op":"action","name":"discard","id":12}"#);
    assert!(b.server.sync.st.air.preset.is_none());
    // a recall that changes nothing (the setup on air is the preset's): apply answers ok at once
    // over REST (bench 2026-10-24: it waited for a step that never came, `not_applied`)
    ws(&mut b, r#"{"op":"action","name":"preset_store","args":{"name":"Now"},"id":16}"#);
    let now = b.server.sync.st.presets.iter().find(|p| p.name.as_str() == "Now").unwrap().id;
    ws(&mut b, &std::format!(r#"{{"op":"action","name":"preset_recall","args":{{"id":{now}}},"id":17}}"#));
    assert!(b.server.sync.st.air.preset.is_some());
    let t = b.now;
    let (code, out) = b.request(0, "POST", "/api/v1/actions/apply?confirm=1", "{}");
    assert_eq!(code, 200, "{out}");
    assert!(b.now - t <= 3 * 20, "answered in {} ms", b.now - t);
    assert!(b.server.sync.st.air.preset.is_none() && !b.server.sync.st.air.dirty);
    ws(&mut b, &std::format!(r#"{{"op":"action","name":"preset_delete","args":{{"id":{now}}},"id":18}}"#));
    // delete; then no such preset
    let r = ws(&mut b, r#"{"op":"action","name":"preset_delete","args":{"id":0},"id":13}"#);
    assert!(r.contains(r#""ok":true"#), "{r}");
    assert!(b.server.sync.st.presets.is_empty() && KEPT.lock().unwrap()[0].is_none());
    let r = ws(&mut b, r#"{"op":"action","name":"preset_recall","args":{"id":0},"id":14}"#);
    assert!(r.contains(r#""code":"bad_path""#), "{r}");
    // a store the rack never confirms times out
    let r = {
        b.ws_send(1, r#"{"op":"action","name":"preset_store","args":{"name":"X"},"id":15}"#);
        let mut got = String::new();
        for _ in 0..400 {
            b.pass();
            let _ = b.server.take_preset_request();
            if let Some(m) = b.ws_read(1).into_iter().find(|m| m.starts_with("{\"op\":\"result\"")) {
                got = m;
                break;
            }
        }
        got
    };
    assert!(r.contains(r#""code":"not_applied""#), "{r}");
}

#[test]
fn content_lengths_that_overflow_are_refused() {
    // head.len + content_length overflowed (a panic on the M4: overflow checks are on)
    let mut b = Bench::new();
    for v in ["18446744073709551615", "18446744073709551600", "4294967295", "4294967290", "99999999999999999999"] {
        b.connect(0);
        let req = std::format!("PATCH /api/v1/state HTTP/1.1\r\nContent-Length: {v}\r\n\r\n{{}}");
        b.send(0, req.as_bytes());
        let (code, body) = b.response(0);
        assert_eq!(code, 413, "{v}: {body}");
        assert!(b.net.socks[0].closed);
    }
}

#[test]
fn writes_are_refused_until_the_rack_reports_its_settings() {
    let mut b = Bench::without_settings();
    b.ws_open(1);
    b.connect(0);
    let patch = r#"{"changes":{"/mixes/0/master/gain_db":-3}}"#;
    let (code, body) = b.request(0, "PATCH", "/api/v1/state", patch);
    assert_eq!(code, 503, "{body}");
    assert!(body.contains("settings"), "{body}");
    // reads too (a password may be set: fail closed), but not info
    let (code, _) = b.request(0, "GET", "/api/v1/state/system/name", "");
    assert_eq!(code, 503);
    let (code, _) = b.request(0, "GET", "/api/v1/info", "");
    assert_eq!(code, 200);
    // a WebSocket write, and a login, are refused too
    b.ws_send(1, r#"{"op":"auth","id":1,"value":"anything"}"#);
    b.ws_send(1, r#"{"op":"set","id":2,"path":"/mixes/0/master/gain_db","value":-4}"#);
    for _ in 0..3 {
        b.pass();
    }
    let m = b.ws_read(1);
    assert!(m.iter().any(|m| m.contains("\"id\":1") && m.contains("busy")), "{m:?}");
    assert!(m.iter().any(|m| m.contains("\"id\":2") && m.contains("busy")), "{m:?}");
    // once known (no password): open
    b.with_settings(crate::settings::Settings::default());
    let (code, body) = b.request(0, "PATCH", "/api/v1/state", patch);
    assert_eq!(code, 200, "{body}");
}

#[test]
fn an_unreadable_settings_record_keeps_writes_closed() {
    let mut b = Bench::new();
    let mut s = crate::settings::Settings::default();
    s.auth = Some(crate::settings::Secret::new([1; 8], "s3cret"));
    b.with_settings(s);
    b.ws_open(1);
    b.ws_send(1, r#"{"op":"auth","id":1,"value":"s3cret"}"#);
    b.pass();
    assert!(b.ws_read(1).iter().any(|m| m.contains("\"id\":1") && m.contains("\"ok\":true")));
    // a record this firmware cannot read (another version's): not "no password"
    let mut rec = b.server.settings().unwrap().encode();
    rec[0] = 2;
    assert_eq!(crate::settings::Settings::decode_stored(&rec), None);
    b.server.set_settings_unreadable();
    assert!(b.server.settings().is_none());
    b.connect(0);
    let patch = r#"{"changes":{"/mixes/0/master/gain_db":-3}}"#;
    for headers in ["", "Authorization: Bearer s3cret\r\n"] {
        let (code, body) = b.platform_request(0, "PATCH", "/api/v1/state", headers, patch);
        assert_eq!(code, 401, "{body}");
        assert!(body.contains("could not be read"), "{body}");
    }
    for (path, body) in [("/api/v1/config/auth", r#"{"password":null}"#), ("/api/v1/config/system", r#"{"name":"X"}"#)] {
        let (code, out) = b.platform_request(0, "PUT", path, "", body);
        assert_eq!(code, 401, "{path}: {out}");
    }
    assert_eq!(b.server.take_settings_request(), None);
    // the WebSocket login it had is gone
    b.ws_send(1, r#"{"op":"set","id":2,"path":"/mixes/0/master/gain_db","value":-4}"#);
    b.pass();
    assert!(b.ws_read(1).iter().any(|m| m.contains("\"id\":2") && m.contains("unauthorized")));
    // a readable record again (firmware that reads it): the password it holds applies
    b.with_settings(s_with_password());
    let (code, _) = b.platform_request(0, "PATCH", "/api/v1/state", "Authorization: Bearer s3cret\r\n", patch);
    assert_eq!(code, 200);
}

fn s_with_password() -> crate::settings::Settings {
    let mut s = crate::settings::Settings::default();
    s.auth = Some(crate::settings::Secret::new([1; 8], "s3cret"));
    s
}

/// Random and mutated requests, WebSocket frames and messages through `Server::poll` on the
/// in-memory sockets (with the simulated M7 and the platform answering): no panic, and the
/// server still answers a plain request afterwards.
#[test]
fn the_server_survives_fuzzed_clients() {
    use crate::fuzz_tests::{corpus, mutate, Rng, NASTY};
    let bodies: &[&str] = &[
        r#"{"changes":{"/mixes/0/master/gain_db":-3,"/mixes/0/name":"Vox"}}"#,
        r#"{"name":"FOH Rack #2","panel":{"brightness":40,"timeout_s":120}}"#,
        r#"{"password":"s3cret","current":"s3cret"}"#,
        r#"{"mode":"static","address":"192.168.0.200/24","gateway":"192.168.0.2","dns":"1.1.1.1","confirm":true}"#,
        r#"{"mix":0,"seconds":30,"follow":[0,1],"id":1e100}"#,
        r#"-6.5"#,
    ];
    let mut reqs: Vec<Vec<u8>> = Vec::new();
    for (m, p, body) in [
        ("GET", "/api/v1/state", ""),
        ("GET", "/api/v1/state/mixes/0?sends=0", ""),
        ("PATCH", "/api/v1/state", bodies[0]),
        ("PUT", "/api/v1/state/mixes/0/master/gain_db", bodies[5]),
        ("PUT", "/api/v1/config/system", bodies[1]),
        ("PUT", "/api/v1/config/auth", bodies[2]),
        ("PUT", "/api/v1/config/network", bodies[3]),
        ("POST", "/api/v1/config/network/confirm", ""),
        ("POST", "/api/v1/actions/solo", bodies[4]),
        ("POST", "/api/v1/actions/preset_store?confirm=1", r#"{"slot":1,"name":"Show"}"#),
        ("GET", "/api/v1/chanplan?carrier=4294967295", ""),
        ("GET", "/api/v1/meters", ""),
        ("GET", "/api/v1/meta", ""),
        ("GET", "/", ""),
    ] {
        reqs.push(std::format!("{m} {p} HTTP/1.1\r\nHost: rack\r\nAuthorization: Bearer s3cret\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_bytes());
    }
    let msgs: &[&str] = &[
        r#"{"op":"get","id":1,"path":"/"}"#,
        r#"{"op":"get","id":1e100,"path":"/mixes/0"}"#,
        r#"{"op":"set","id":2,"path":"/mixes/0/master/gain_db","value":-4}"#,
        r#"{"op":"patch","id":3,"changes":{"/mixes/0/master/gain_db":-3},"if_rev":4294967295}"#,
        r#"{"op":"action","id":4,"name":"solo","args":{"mix":0}}"#,
        r#"{"op":"auth","id":5,"value":"s3cret"}"#,
        r#"{"op":"meters","rate_hz":1e100,"format":"binary"}"#,
        r#"{"op":"subscribe","id":6,"path":"/"}"#,
    ];
    let frame = |text: &[u8], opcode: u8, r: &mut Rng| -> Vec<u8> {
        let mask = [r.next() as u8, r.next() as u8, r.next() as u8, r.next() as u8];
        let mut f = std::vec![0x80 | opcode];
        if text.len() < 126 {
            f.push(0x80 | text.len() as u8);
        } else {
            f.push(0x80 | 126);
            f.extend_from_slice(&(text.len() as u16).to_be_bytes());
        }
        f.extend_from_slice(&mask);
        f.extend(text.iter().enumerate().map(|(k, b)| b ^ mask[k % 4]));
        f
    };
    let mut r = Rng::new(9);
    let req_refs: Vec<&[u8]> = reqs.iter().map(|v| &v[..]).collect();
    let msg_refs: Vec<&[u8]> = msgs.iter().map(|m| m.as_bytes()).collect();
    for round in 0..4 {
        let mut b = Bench::new();
        b.server.set_ui(&UI, osrf_web_ui::ETAG);
        match round {
            // a password set
            1 => b.with_settings(s_with_password()),
            // before the first record
            2 => b.server.settings = None,
            // a record this firmware cannot read
            3 => b.server.set_settings_unreadable(),
            _ => {}
        }
        // HTTP: mutated requests, several at once on a socket, sockets reused
        let mut k = 0;
        corpus(10 + round, &req_refs, 1500, |bytes| {
            let i = k % 4;
            k += 1;
            if k % 3 == 0 || b.net.socks[i].closed {
                // as the platform does: the old connection is gone first
                b.server.closed(i);
                b.connect(i);
            }
            b.send(i, bytes);
            if k % 5 == 0 {
                b.net.socks[i].peer_closed = true;
            }
            b.pass();
            b.platform_net();
            b.platform_settings();
            b.take(i);
        });
        // WebSocket: well-framed mutated messages, and mutated raw frames
        for i in 0..4 {
            b.server.closed(i);
        }
        for n in 0..1500 {
            let i = 4 + n % 3;
            if n % 50 == 0 || b.net.socks[i].closed {
                b.server.closed(i);
                b.ws_open(i);
            }
            let mut text = r.pick(&msg_refs).to_vec();
            for _ in 0..1 + r.below(4) {
                mutate(&mut r, &mut text, &msg_refs);
            }
            let opcode = *r.pick(&[1u8, 1, 1, 1, 2, 9, 10, 0, 8]);
            let mut f = frame(&text, opcode, &mut r);
            if r.below(4) == 0 {
                mutate(&mut r, &mut f, &msg_refs);
            }
            b.send(i, &f);
            b.pass();
            b.take(i);
        }
        // frame lengths around u32::MAX and u64::MAX, and Content-Lengths
        for len in [u32::MAX as u64, u32::MAX as u64 - 3, u32::MAX as u64 + 1, u64::MAX] {
            b.server.closed(4);
            b.ws_open(4);
            let mut f = std::vec![0x81u8, 0xFF];
            f.extend_from_slice(&len.to_be_bytes());
            f.extend_from_slice(&[1, 2, 3, 4, b'{']);
            b.send(4, &f);
            b.pass();
            assert!(b.net.socks[4].closed, "{len}");
        }
        for t in NASTY {
            b.server.closed(0);
            b.connect(0);
            b.send(0, std::format!("PATCH /api/v1/state HTTP/1.1\r\nContent-Length: {t}\r\n\r\n{{}}").as_bytes());
            for _ in 0..3 {
                b.pass();
            }
        }
        // still serving (past any hold a mutated password started)
        b.run_ms(AUTH_HOLD_MS);
        b.server.closed(0);
        b.connect(0);
        let (code, body) = b.platform_request(0, "GET", "/api/v1/info", "", "");
        assert_eq!(code, 200, "{body}");
        // (rounds 2 and 3 know no settings: everything else is refused, fail closed)
        if round < 2 {
            let (code, body) = b.platform_request(0, "GET", "/api/v1/state/system/name", "Authorization: Bearer s3cret\r\n", "");
            assert_eq!(code, 200, "{body}");
        }
    }
}

#[test]
fn a_wrong_password_holds_only_its_own_address() {
    let mut b = Bench::new();
    b.with_settings(s_with_password());
    let patch = r#"{"changes":{"/mixes/0/master/gain_db":-3}}"#;
    let (bad, good) = ("Authorization: Bearer nope\r\n", "Authorization: Bearer s3cret\r\n");
    b.connect(0);
    b.connect(1);
    let (code, _) = b.platform_request(0, "PATCH", "/api/v1/state", bad, patch);
    assert_eq!(code, 401);
    // the same address is held, even with the right one
    let (code, body) = b.platform_request(0, "PATCH", "/api/v1/state", good, patch);
    assert_eq!(code, 401, "{body}");
    assert!(body.contains("wait"), "{body}");
    // the operator on another address is not
    let (code, body) = b.platform_request(1, "PATCH", "/api/v1/state", good, patch);
    assert_eq!(code, 200, "{body}");
    // an attacker rotating through more addresses than the table holds, all wrong, keeps
    // trying: the operator's right password still goes through every time
    for k in 0..(2 * AUTH_HOLDS as u8 + 3) {
        b.net.socks[0].peer = Some([10, 0, 0, k]);
        let (code, _) = b.platform_request(0, "PATCH", "/api/v1/state", bad, patch);
        assert_eq!(code, 401);
        let (code, body) = b.platform_request(1, "PATCH", "/api/v1/state", good, patch);
        assert_eq!(code, 200, "{k}: {body}");
    }
    // the most recent addresses are still held
    let (code, _) = b.platform_request(0, "PATCH", "/api/v1/state", good, patch);
    assert_eq!(code, 401);
    // a WebSocket login on another address is not held either
    b.ws_open(4);
    b.ws_send(4, r#"{"op":"auth","id":1,"value":"s3cret"}"#);
    b.pass();
    assert!(b.ws_read(4).iter().any(|m| m.contains("\"id\":1") && m.contains("\"ok\":true")));
    // and a WebSocket on the held address is
    b.net.socks[5].peer = b.net.socks[0].peer;
    b.ws_open(5);
    b.ws_send(5, r#"{"op":"auth","id":2,"value":"s3cret"}"#);
    b.pass();
    assert!(b.ws_read(5).iter().any(|m| m.contains("\"id\":2") && m.contains("unauthorized")));
    // the hold ends
    b.run_ms(AUTH_HOLD_MS);
    let (code, _) = b.platform_request(0, "PATCH", "/api/v1/state", good, patch);
    assert_eq!(code, 200);
}

#[test]
fn the_panel_resets_an_unreadable_settings_record() {
    let mut b = Bench::new();
    b.server.net = lan();
    b.with_settings(s_with_password());
    b.connect(0);
    // an audio setting and a static address, both kept
    let (code, body) = b.platform_request(0, "PATCH", "/api/v1/state", "Authorization: Bearer s3cret\r\n", r#"{"changes":{"/mixes/0/master/gain_db":-7}}"#);
    assert_eq!(code, 200, "{body}");
    let mixes = b.server.sync.st.mixes.clone();
    let stat = NetConfig { dhcp: false, ip: [192, 168, 0, 200], prefix: 24, gateway: [192, 168, 0, 2], dns: [0; 4], off: false };
    assert_eq!(b.server.panel_net(stat, b.now), Ok(true));
    b.run_ms(TRIAL_DELAY_MS + 100);
    assert!(b.server.confirm_net_trial());
    b.platform_net();
    assert_eq!(b.server.net.stored, Some(stat));
    // a new trial waits when the record becomes unreadable
    assert_eq!(b.server.panel_net(NetConfig::OFF, b.now), Ok(true));
    b.server.set_settings_unreadable();
    assert!(b.server.sync.st.system.auth);
    let patch = r#"{"changes":{"/mixes/0/master/gain_db":-3}}"#;
    b.server.closed(0);
    b.connect(0);
    let (code, _) = b.platform_request(0, "PATCH", "/api/v1/state", "", patch);
    assert_eq!(code, 401);
    // the reset: the default record kept, DHCP stored and used, the trial gone
    assert!(b.server.panel_reset_system());
    assert_eq!(b.server.net_trial(), None);
    b.platform_settings();
    b.platform_net();
    assert_eq!(b.server.settings(), Some(&crate::settings::Settings::default()));
    assert!(!b.server.settings_unreadable());
    assert!(!b.server.sync.st.system.auth);
    assert_eq!(b.server.net.stored, Some(NetConfig::DHCP));
    assert!(b.server.net.dhcp_now);
    // nothing reverts it later
    b.run_ms(TRIAL_MS + 2000);
    assert_eq!(b.server.net.stored, Some(NetConfig::DHCP));
    assert!(b.server.net.dhcp_now);
    // the audio settings as they were, and writes open again
    assert_eq!(b.server.sync.st.mixes, mixes);
    b.server.closed(0);
    b.connect(0);
    let (code, body) = b.platform_request(0, "PATCH", "/api/v1/state", "", patch);
    assert_eq!(code, 200, "{body}");
    // before the rack reported anything: nothing to reset yet
    let mut c = Bench::without_settings();
    assert!(!c.server.panel_reset_system());
    assert_eq!(c.server.take_settings_request(), None);
}

/// A firmware update staged over USB (the platform reports it): shown by `GET /api/v1/update`,
/// confirmed or cancelled only by a client allowed to write (the password when one is set,
/// nothing while the settings are unknown), with `confirm` for the one that stops the audio,
/// and only the update it names.
#[test]
fn a_staged_update_is_decided_only_by_a_client_allowed_to_write() {
    let mut b = Bench::new();
    let ask = |b: &mut Bench, method: &str, path: &str, headers: &str| {
        b.server.closed(0);
        b.connect(0);
        b.platform_request(0, method, path, headers, "")
    };
    let (code, body) = ask(&mut b, "GET", "/api/v1/update", "");
    assert_eq!((code, body.as_str()), (200, r#"{"staged":null}"#));
    let (code, body) = ask(&mut b, "POST", "/api/v1/update/confirm?confirm=1", "");
    assert_eq!(code, 409, "{body}");
    let u = StagedUpdate { id: 7, component: UpdateComponent::Panel, installing: false, bytes: 70_420, crc: 0xab12, expires_in_s: 288, package: None };
    b.server.set_staged_update(Some(u));
    let (code, body) = ask(&mut b, "GET", "/api/v1/update", "");
    assert_eq!(code, 200);
    assert!(body.starts_with(r#"{"staged":{"id":7,"component":"panel","state":"waiting","bytes":70420,"crc":"0000ab12","expires_in_s":288},"note":"#), "{body}");
    // confirming stops the audio: it needs confirm
    let (code, body) = ask(&mut b, "POST", "/api/v1/update/confirm", "");
    assert!(code >= 400 && body.contains("needs_confirm"), "{code} {body}");
    assert_eq!(b.server.take_update_decision(), None);
    // with a password set: refused without it, or with the wrong one
    b.with_settings(s_with_password());
    let (code, _) = ask(&mut b, "POST", "/api/v1/update/confirm?confirm=1", "");
    assert_eq!(code, 401);
    let (code, _) = ask(&mut b, "POST", "/api/v1/update/cancel", "Authorization: Bearer nope\r\n");
    assert_eq!(code, 401);
    assert_eq!(b.server.take_update_decision(), None);
    // the status needs it too
    b.run_ms(1100);
    let (code, _) = ask(&mut b, "GET", "/api/v1/update", "");
    assert_eq!(code, 401);
    let (code, _) = ask(&mut b, "GET", "/api/v1/update", "Authorization: Bearer s3cret\r\n");
    assert_eq!(code, 200);
    let good = "Authorization: Bearer s3cret\r\n";
    // another update's id: refused
    let (code, body) = ask(&mut b, "POST", "/api/v1/update/confirm?confirm=1&id=6", good);
    assert_eq!(code, 409, "{body}");
    assert_eq!(b.server.take_update_decision(), None);
    let (code, body) = ask(&mut b, "POST", "/api/v1/update/confirm?confirm=1&id=7", good);
    assert_eq!(code, 202, "{body}");
    assert!(body.contains(r#""decision":"confirm""#), "{body}");
    assert_eq!(b.server.take_update_decision(), Some((7, true)));
    let (code, body) = ask(&mut b, "POST", "/api/v1/update/cancel", good);
    assert_eq!(code, 200, "{body}");
    assert_eq!(b.server.take_update_decision(), Some((7, false)));
    // a decision for an update that is gone (replaced, expired) never reaches the platform
    let (code, _) = ask(&mut b, "POST", "/api/v1/update/cancel", good);
    assert_eq!(code, 200);
    b.server.set_staged_update(Some(StagedUpdate { id: 8, ..u }));
    assert_eq!(b.server.take_update_decision(), None);
    // once confirmed and running: nothing more to decide
    b.server.set_staged_update(Some(StagedUpdate { id: 8, installing: true, ..u }));
    let (code, body) = ask(&mut b, "POST", "/api/v1/update/cancel", good);
    assert_eq!(code, 409, "{body}");
    let (code, body) = ask(&mut b, "GET", "/api/v1/update", good);
    assert!(code == 200 && body.contains(r#""state":"installing""#), "{body}");
    // a signed package lists its components
    let main = PackageComponent { kind: "main", action: "update", to: (0, 1, 0, 9), from: Some((0, 1, 0, 8)) };
    let panel = PackageComponent { kind: "panel", action: "same", to: (0, 1, 0, 3), from: Some((0, 1, 0, 3)) };
    let radio = PackageComponent { kind: "radio", action: "skip", to: (1, 2, 0, 0), from: None };
    let package = PackageView { version: (0, 1, 0, 9), signer: [0x43, 0x46, 0xFA, 0x3B, 0xA9, 0x11, 0x90, 0x19], components: [Some(main), Some(panel), Some(radio), None, None, None] };
    b.server.set_staged_update(Some(StagedUpdate { id: 9, component: UpdateComponent::Package, package: Some(package), ..u }));
    let (_, body) = ask(&mut b, "GET", "/api/v1/update", good);
    assert!(
        body.starts_with(
            r#"{"staged":{"id":9,"component":"package","state":"waiting","bytes":70420,"crc":"0000ab12","expires_in_s":288,"package":{"version":"0.1.0+9","signer":"4346-FA3B-A911-9019","components":[{"kind":"main","from":"0.1.0+8","to":"0.1.0+9","action":"update"},{"kind":"panel","from":"0.1.0+3","to":"0.1.0+3","action":"same"},{"kind":"radio","from":null,"to":"1.2.0+0","action":"skip"}]}},"note":"#
        ),
        "{body}"
    );
    // fail closed: before the rack reports its settings, and while it cannot read them
    let mut c = Bench::without_settings();
    c.server.set_staged_update(Some(u));
    let (code, body) = ask(&mut c, "POST", "/api/v1/update/confirm?confirm=1", "");
    assert!(code >= 400, "{code} {body}");
    c.server.set_settings_unreadable();
    let (code, _) = ask(&mut c, "POST", "/api/v1/update/confirm?confirm=1", good);
    assert_eq!(code, 401);
    assert_eq!(c.server.take_update_decision(), None);
}

impl Bench {
    /// [`Bench::platform_request`] with the response head too: (status, head, body).
    fn exchange(&mut self, i: usize, method: &str, path: &str, headers: &str, body: &str) -> (u16, String, String) {
        let req = std::format!("{method} {path} HTTP/1.1\r\nHost: rack\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len());
        self.send(i, req.as_bytes());
        let mut got = Vec::new();
        for _ in 0..500 {
            self.pass();
            self.platform_net();
            self.platform_settings();
            got.extend(self.take(i));
            if let Some((code, body)) = parse_response(&got) {
                let end = got.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
                return (code, String::from_utf8_lossy(&got[..end]).into_owned(), body);
            }
        }
        panic!("no response: {:?}", String::from_utf8_lossy(&got));
    }
}

/// C10 (Jacob 2026-10-26): a set password locks the whole API, reads included; info and the web
/// UI's files stay open; a wrong password still holds its address off.
#[test]
fn a_set_password_locks_the_whole_api() {
    let mut b = Bench::new();
    b.server.set_ui(&UI, osrf_web_ui::ETAG);
    b.server.set_parts(&[]);
    b.connect(0);
    // no password: info says so, and everything answers as before
    let (code, body) = b.platform_request(0, "GET", "/api/v1/info", "", "");
    assert_eq!(code, 200);
    assert!(body.contains("\"auth\":false") && !body.contains("serial"), "{body}");
    let (code, _) = b.platform_request(0, "GET", "/api/v1/state/system/name", "", "");
    assert_eq!(code, 200);
    b.with_settings(s_with_password());
    let (code, body) = b.platform_request(0, "GET", "/api/v1/info", "", "");
    assert_eq!(code, 200);
    assert!(body.contains("\"auth\":true") && body.contains("\"model\"") && body.contains("\"firmware\"") && !body.contains("serial"), "{body}");
    // the web UI's files load (the login page)
    let (head, _, _, _) = b.get_file(0, "/", "");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    // every other endpoint: 401 with the error shape
    for (m, p) in [
        ("GET", "/api/v1/state"),
        ("GET", "/api/v1/state/system/serial"),
        ("GET", "/api/v1/meta"),
        ("GET", "/api/v1/chanplan"),
        ("GET", "/api/v1/link_modes"),
        ("GET", "/api/v1/config"),
        ("GET", "/api/v1/meters"),
        ("GET", "/api/v1/config/network"),
        ("GET", "/api/v1/config/system"),
        ("GET", "/api/v1/firmware"),
        ("GET", "/api/v1/update"),
        ("GET", "/api/v1/scan"),
        ("PUT", "/api/v1/config"),
        ("POST", "/api/v1/firmware"),
        ("POST", "/api/v1/actions/discard"),
        ("GET", "/api/v1/nothing"),
    ] {
        let (code, body) = b.platform_request(0, m, p, "", "");
        assert_eq!(code, 401, "{m} {p}: {body}");
        assert!(body.starts_with(r#"{"error":{"code":"unauthorized""#), "{m} {p}: {body}");
    }
    // with it: answered; the serial is in the state
    let good = "Authorization: Bearer s3cret\r\n";
    let (code, body) = b.platform_request(0, "GET", "/api/v1/state/system/serial", good, "");
    assert_eq!(code, 200, "{body}");
    let (code, _) = b.platform_request(0, "GET", "/api/v1/meters", good, "");
    assert_eq!(code, 200);
    // a wrong one counts toward the hold, reads too: the right one waits it out
    let (code, _) = b.platform_request(0, "GET", "/api/v1/state", "Authorization: Bearer nope\r\n", "");
    assert_eq!(code, 401);
    let (code, body) = b.platform_request(0, "GET", "/api/v1/meters", good, "");
    assert!(code == 401 && body.contains("wait"), "{body}");
    b.run_ms(AUTH_HOLD_MS);
    let (code, _) = b.platform_request(0, "GET", "/api/v1/meters", good, "");
    assert_eq!(code, 200);
    // cleared: open again
    b.with_settings(crate::settings::Settings::default());
    let (code, _) = b.platform_request(0, "GET", "/api/v1/state/system/name", "", "");
    assert_eq!(code, 200);
}

/// With a password set a WebSocket hears nothing but `hello` until its `auth`, everything else
/// it sends is refused, and it is closed after AUTH_WAIT_MS without logging in.
#[test]
fn a_websocket_logs_in_before_it_hears_anything() {
    let mut b = Bench::new();
    b.with_settings(s_with_password());
    let hello = b.ws_open(1);
    assert!(hello.contains("\"op\":\"hello\""), "{hello}");
    b.ws_open(2);
    for m in [r#"{"op":"meters","id":1,"rate_hz":10,"format":"binary"}"#, r#"{"op":"get","id":2,"path":"/system/serial"}"#] {
        b.ws_send(1, m);
    }
    b.pass();
    b.pass();
    let m = b.ws_read(1);
    assert_eq!(m.len(), 2, "{m:?}");
    assert!(m.iter().all(|m| m.contains("unauthorized")), "{m:?}");
    // a change from another client: not to this one
    b.connect(0);
    let patch = r#"{"changes":{"/mixes/0/master/gain_db":-3}}"#;
    let (code, _) = b.platform_request(0, "PATCH", "/api/v1/state", "Authorization: Bearer s3cret\r\n", patch);
    assert_eq!(code, 200);
    for _ in 0..5 {
        b.pass();
    }
    let m = b.ws_read(1);
    assert!(m.is_empty(), "{m:?}");
    // logged in: the meters it asks for, and the next change
    b.ws_send(1, r#"{"op":"auth","id":3,"value":"s3cret"}"#);
    b.ws_send(1, r#"{"op":"meters","id":4,"rate_hz":10,"format":"binary"}"#);
    for _ in 0..10 {
        b.pass();
    }
    let m = b.ws_read(1);
    assert!(m.iter().any(|m| m.contains("\"id\":3") && m.contains("\"ok\":true")), "{m:?}");
    assert!(m.iter().any(|m| m.starts_with("<binary")), "{m:?}");
    let patch = r#"{"changes":{"/mixes/0/master/gain_db":-5}}"#;
    let (code, _) = b.platform_request(0, "PATCH", "/api/v1/state", "Authorization: Bearer s3cret\r\n", patch);
    assert_eq!(code, 200);
    b.pass();
    assert!(b.ws_read(1).iter().any(|m| m.contains("\"op\":\"changed\"")));
    // the one that never logged in is closed after AUTH_WAIT_MS
    assert!(!b.net.socks[2].closed);
    b.run_ms(AUTH_WAIT_MS + 100);
    assert!(b.net.socks[2].closed);
    assert!(!b.net.socks[1].closed);
    // a password in the upgrade's head counts as its login
    b.connect(3);
    b.send(3, b"GET /api/v1/ws HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nAuthorization: Bearer s3cret\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n");
    b.pass();
    b.take(3);
    b.ws_send(3, r#"{"op":"get","id":5,"path":"/system/name"}"#);
    b.pass();
    assert!(b.ws_read(3).iter().any(|m| m.contains("\"id\":5") && m.contains("\"ok\":true")));
}

/// The web UI's session: `POST /login` sets a cookie (a hash of the stored one's, never the
/// password) that answers for the password on REST and on the WebSocket's upgrade; its writes
/// only from the rack's own page; a changed or cleared password ends it; `/logout` clears it.
#[test]
fn the_web_uis_session_cookie() {
    let mut b = Bench::new();
    b.with_settings(s_with_password());
    b.connect(0);
    // a wrong password: 401, and it holds the address off
    let (code, head, _) = b.exchange(0, "POST", "/api/v1/login", "", r#"{"password":"nope"}"#);
    assert_eq!(code, 401);
    assert!(!head.contains("Set-Cookie"), "{head}");
    let (code, _, body) = b.exchange(0, "POST", "/api/v1/login", "", r#"{"password":"s3cret"}"#);
    assert!(code == 401 && body.contains("wait"), "{body}");
    b.run_ms(AUTH_HOLD_MS);
    let (code, head, body) = b.exchange(0, "POST", "/api/v1/login", "", r#"{"password":"s3cret"}"#);
    assert_eq!(code, 200, "{body}");
    assert_eq!(body, r#"{"ok":true,"auth":true}"#);
    let line = head.lines().find(|l| l.starts_with("Set-Cookie: ")).expect("a cookie");
    assert!(line.contains("; Path=/api; Max-Age=2592000; HttpOnly; SameSite=Strict"), "{line}");
    assert!(!line.contains("s3cret"));
    let tok = line["Set-Cookie: osrf_session=".len()..].split(';').next().map(String::from).unwrap();
    assert_eq!(tok.len(), 32);
    let cookie = std::format!("Cookie: theme=dark; osrf_session={tok}\r\n");
    // reads and writes with it, from this page or a client that sends no Origin
    let (code, _) = b.platform_request(0, "GET", "/api/v1/state/system/name", &cookie, "");
    assert_eq!(code, 200);
    let patch = r#"{"changes":{"/mixes/0/master/gain_db":-3}}"#;
    let (code, body) = b.platform_request(0, "PATCH", "/api/v1/state", &cookie, patch);
    assert_eq!(code, 200, "{body}");
    let own = std::format!("{cookie}Origin: http://rack\r\n");
    let (code, body) = b.platform_request(0, "PATCH", "/api/v1/state", &own, patch);
    assert_eq!(code, 200, "{body}");
    // another site's page: its write is refused, and a WebSocket from it must log in itself
    let other = std::format!("{cookie}Origin: http://evil.example\r\n");
    let (code, body) = b.platform_request(0, "PATCH", "/api/v1/state", &other, patch);
    assert!(code == 401 && body.contains("another site"), "{body}");
    let (code, _) = b.platform_request(0, "POST", "/api/v1/actions/discard", &other, "{}");
    assert_eq!(code, 401);
    let ws_req = |c: &str| std::format!("GET /api/v1/ws HTTP/1.1\r\nHost: rack\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n{c}Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n");
    for (i, c) in [(4, own.as_str()), (5, other.as_str())] {
        b.connect(i);
        b.send(i, ws_req(c).as_bytes());
        b.pass();
        b.take(i);
        b.ws_send(i, r#"{"op":"get","id":1,"path":"/system/name"}"#);
        b.pass();
        let m = b.ws_read(i);
        let ok = m.iter().any(|m| m.contains("\"ok\":true"));
        assert_eq!(ok, i == 4, "{i}: {m:?}");
    }
    // a made-up token is not one
    let (code, _) = b.platform_request(0, "GET", "/api/v1/state", "Cookie: osrf_session=00000000000000000000000000000000\r\n", "");
    assert_eq!(code, 401);
    // logout clears it (the browser drops it)
    let (code, head, _) = b.exchange(0, "POST", "/api/v1/logout", "", "");
    assert_eq!(code, 200);
    assert!(head.contains("Set-Cookie: osrf_session=; Path=/api; Max-Age=0; HttpOnly; SameSite=Strict"), "{head}");
    // a reboot keeps it (the same stored password, reported again)
    b.with_settings(s_with_password());
    let (code, _) = b.platform_request(0, "GET", "/api/v1/state", &cookie, "");
    assert_eq!(code, 200);
    // a changed password ends it
    let (code, body) = b.platform_request(0, "PUT", "/api/v1/config/auth", &cookie, r#"{"password":"n3w-one","current":"s3cret"}"#);
    assert_eq!(code, 200, "{body}");
    let (code, _) = b.platform_request(0, "GET", "/api/v1/state", &cookie, "");
    assert_eq!(code, 401);
    // the new one's session works; clearing the password opens everything, cookie or not
    let (code, head, _) = b.exchange(0, "POST", "/api/v1/login", "", r#"{"password":"n3w-one"}"#);
    assert_eq!(code, 200);
    let tok2 = head.lines().find_map(|l| l.strip_prefix("Set-Cookie: osrf_session=")).unwrap().split(';').next().map(String::from).unwrap();
    assert_ne!(tok, tok2);
    let (code, body) = b.platform_request(0, "PUT", "/api/v1/config/auth", "", r#"{"password":null,"current":"n3w-one"}"#);
    assert_eq!(code, 200, "{body}");
    let (code, _) = b.platform_request(0, "GET", "/api/v1/state", &std::format!("Cookie: osrf_session={tok2}\r\n"), "");
    assert_eq!(code, 200);
    // with no password a login sets no session
    let (code, head, body) = b.exchange(0, "POST", "/api/v1/login", "", r#"{"password":"anything"}"#);
    assert_eq!((code, body.as_str()), (200, r#"{"ok":true,"auth":false}"#));
    assert!(head.contains("Max-Age=0"), "{head}");
}

// --- connection limits and deadlines (module comment of `rack_server`) ---

impl Bench {
    fn locked() -> Self {
        let mut b = Bench::new();
        b.with_settings(s_with_password());
        b
    }
}

#[test]
fn one_address_holds_at_most_its_share() {
    let mut b = Bench::new();
    for i in 0..7 {
        b.net.socks[i].peer = Some([10, 0, 0, 9]);
    }
    for i in 0..4 {
        b.connect(i);
        b.pass();
    }
    // the fifth from the same address: its oldest idle connection makes room
    b.connect(4);
    let (code, _) = b.request(4, "GET", "/api/v1/info", "");
    assert_eq!(code, 200);
    assert!(b.net.socks[0].aborted);
    assert_eq!(b.server.active(), 4);
    // another address is not affected by it
    b.net.socks[5].peer = Some([10, 0, 0, 7]);
    b.connect(5);
    let (code, _) = b.request(5, "GET", "/api/v1/info", "");
    assert_eq!(code, 200);
    assert!(!b.net.socks[1].aborted);
}

#[test]
fn a_full_rack_evicts_the_address_holding_the_most() {
    let mut b = Bench::new();
    // an attacker's four (its cap), two others' one each
    for i in 0..6 {
        b.net.socks[i].peer = Some(if i < 4 { [10, 0, 0, 66] } else { [10, 0, 0, i as u8] });
        b.connect(i);
        b.pass();
    }
    b.net.socks[6].peer = Some([10, 0, 0, 1]);
    b.connect(6);
    let (code, _) = b.request(6, "GET", "/api/v1/info", "");
    assert_eq!(code, 200);
    // the attacker's oldest, not the older connection of address .4
    assert!(b.net.socks[0].aborted);
    assert!(!b.net.socks[4].aborted && !b.net.socks[5].aborted);
}

#[test]
fn a_logged_in_operator_is_never_evicted() {
    let mut b = Bench::locked();
    b.net.socks[0].peer = Some([10, 0, 0, 1]);
    b.ws_open(0);
    b.ws_send(0, r#"{"op":"auth","id":1,"value":"s3cret"}"#);
    b.pass();
    assert!(b.ws_read(0).iter().any(|m| m.contains("\"ok\":true")));
    // a REST connection that gave the password, kept alive
    b.net.socks[1].peer = Some([10, 0, 0, 1]);
    b.connect(1);
    let (code, _) = b.platform_request(1, "GET", "/api/v1/state/rev", "Authorization: Bearer s3cret\r\n", "");
    assert_eq!(code, 200);
    // a flood from other addresses, each connection newer than the last
    for round in 0..40u8 {
        let i = 2 + (round as usize % 5);
        b.net.socks[i].peer = Some([10, 0, 1, round]);
        b.connect(i);
        b.send(i, b"GET /api/v1/state HTTP/1.1\r\nHost: x\r\n");
        b.pass();
        assert!(b.server.in_use(0) && b.server.in_use(1), "round {round}");
        assert!(!b.net.socks[0].aborted && !b.net.socks[1].aborted);
    }
    // the operator's connections still work
    let (code, _) = b.platform_request(1, "GET", "/api/v1/state/rev", "Authorization: Bearer s3cret\r\n", "");
    assert_eq!(code, 200);
    // a new connection from the operator gets in (it takes the oldest unauthenticated one)
    let k = (2..7).find(|k| !b.server.in_use(*k)).expect("a socket listens");
    b.net.socks[k].peer = Some([10, 0, 0, 1]);
    b.connect(k);
    let (code, _) = b.platform_request(k, "GET", "/api/v1/state/rev", "Authorization: Bearer s3cret\r\n", "");
    assert_eq!(code, 200);
    assert!(b.server.stats.evicted >= 30, "{}", b.server.stats.evicted);
}

#[test]
fn a_logged_in_websocket_takes_the_place_of_one_that_is_not() {
    let mut b = Bench::locked();
    for i in 0..4 {
        b.ws_open(i);
        b.pass();
    }
    // the operator's, with the password in its head: the oldest unauthenticated one goes
    b.connect(4);
    b.send(4, b"GET /api/v1/ws HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nAuthorization: Bearer s3cret\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n");
    b.pass();
    let out = String::from_utf8_lossy(&b.take(4)).into_owned();
    assert!(out.starts_with("HTTP/1.1 101"), "{out}");
    assert!(b.net.socks[0].aborted);
    assert_eq!(b.server.ws_clients(), 4);
}

#[test]
fn a_slow_request_is_cut_off() {
    let mut b = Bench::new();
    // slowloris: a header line every second, never the end of the head
    b.connect(0);
    b.send(0, b"GET /api/v1/info HTTP/1.1\r\n");
    let mut k = 0;
    while !b.net.socks[0].closed && k < 30 {
        b.run_ms(1000);
        b.send(0, b"X-a: b\r\n");
        k += 1;
    }
    assert!(b.net.socks[0].closed, "still open after {k} s");
    assert!((10..=11).contains(&k), "{k}");
    // a body that never completes
    b.server.closed(0);
    b.connect(1);
    b.send(1, b"PATCH /api/v1/state HTTP/1.1\r\nContent-Length: 500\r\n\r\n{");
    b.run_ms(IDLE_MS + 100);
    assert!(b.net.socks[1].closed);
    assert!(b.server.stats.timed_out >= 2);
}

#[test]
fn an_unread_answer_and_a_close_that_never_ends_are_reset() {
    let mut b = Bench::new();
    // a client that never reads: its socket fills, the next answer cannot go out
    b.connect(0);
    b.net.socks[0].cap = 2048;
    b.send(0, b"GET /api/v1/state HTTP/1.1\r\n\r\nGET /api/v1/state HTTP/1.1\r\n\r\n");
    b.run_ms(IDLE_MS + SEND_MS + 200);
    assert!(b.net.socks[0].closed);
    // closing (the server closed it) but the client never takes it: reset after CLOSE_MS
    b.run_ms(CLOSE_MS + 100);
    assert!(b.net.socks[0].aborted);
    assert!(!b.server.in_use(0));
}

#[test]
fn an_idle_websocket_is_pinged_and_then_closed() {
    let mut b = Bench::new();
    b.ws_open(0);
    b.ws_open(1);
    b.run_ms(WS_PING_MS + 100);
    let raw = b.take(0);
    assert!(raw.windows(2).any(|w| w == [0x89, 0x00]), "no ping: {raw:?}");
    b.take(1);
    // 1 answers its pings (a masked pong), 0 does not
    for _ in 0..3 {
        b.send(1, &[0x8A, 0x80, 1, 2, 3, 4]);
        b.run_ms(WS_PING_MS);
    }
    b.run_ms(1000);
    assert!(b.net.socks[0].closed, "a silent WebSocket stays open");
    assert!(!b.net.socks[1].closed, "a WebSocket that answers pings was closed");
}

#[test]
fn a_reload_from_a_logged_in_browser_replaces_its_own_idle_connections() {
    let mut b = Bench::locked();
    for i in 0..5 {
        b.net.socks[i].peer = Some([10, 0, 0, 1]);
    }
    // four keep-alive connections that gave the password
    for i in 0..4 {
        b.connect(i);
        let (code, _) = b.platform_request(i, "GET", "/api/v1/state/rev", "Authorization: Bearer s3cret\r\n", "");
        assert_eq!(code, 200);
    }
    // the reloaded page's next one: logged-in connections do not count against its address
    b.connect(4);
    let (code, _) = b.request(4, "GET", "/api/v1/info", "");
    assert_eq!(code, 200);
    assert!((0..4).all(|k| !b.net.socks[k].aborted));
}

/// One machine runs the operator's REST client (the password, a new connection per request),
/// two logged-in UI WebSockets, and a flood of unauthenticated connections: the operator is never
/// reset, the WebSockets stay, and the flood stays within its address's cap.
#[test]
fn a_machine_with_the_operators_clients_and_a_flood() {
    let mut b = Bench::locked();
    for i in 0..7 {
        b.net.socks[i].peer = Some([10, 0, 0, 1]);
    }
    for i in 0..2 {
        b.ws_open(i);
        b.ws_send(i, r#"{"op":"auth","id":1,"value":"s3cret"}"#);
        b.pass();
        assert!(b.ws_read(i).iter().any(|m| m.contains("\"ok\":true")));
    }
    for round in 0..60usize {
        // the operator: sockets 2 and 3 in turn, the previous one still closing
        let s = 2 + round % 2;
        if b.server.in_use(s) {
            b.server.closed(s);
        }
        b.connect(s);
        let req = "GET /api/v1/state/rev HTTP/1.1\r\nHost: rack\r\nConnection: close\r\nAuthorization: Bearer s3cret\r\n\r\n";
        b.send(s, req.as_bytes());
        let (code, body) = b.response(s);
        assert_eq!(code, 200, "round {round}: {body}");
        // the flood: sockets 4 to 6, each a new connection that sends half a request
        let f = 4 + round % 3;
        b.connect(f);
        b.send(f, b"GET /api/v1/state HTTP/1.1\r\n");
        b.pass();
        for k in 0..4 {
            assert!(!b.net.socks[k].aborted, "round {round}: socket {k} reset");
        }
        assert!(b.server.in_use(0) && b.server.in_use(1), "round {round}");
        assert!(b.server.from([10, 0, 0, 1]) <= MAX_PER_ADDR);
    }
    // the WebSockets still work
    b.ws_send(0, r#"{"op":"get","id":9,"path":"/rev"}"#);
    b.pass();
    assert!(b.ws_read(0).iter().any(|m| m.contains("\"id\":9")));
}

/// Unauthenticated connections from one address stay within its cap with logged-in ones there.
#[test]
fn an_unauthenticated_flood_is_capped_beside_logged_in_clients() {
    let mut b = Bench::locked();
    for i in 0..7 {
        b.net.socks[i].peer = Some([10, 0, 0, 1]);
    }
    b.ws_open(0);
    b.ws_send(0, r#"{"op":"auth","id":1,"value":"s3cret"}"#);
    b.pass();
    for round in 0..30usize {
        let f = 1 + round % 6;
        b.connect(f);
        b.pass();
        assert!(b.server.from([10, 0, 0, 1]) <= MAX_PER_ADDR, "round {round}");
        assert!(!b.net.socks[0].aborted);
    }
    assert!(b.server.stats.evicted > 0);
}

/// A head or body the receive buffer cannot complete (full, or held a few hundred bytes short of
/// full by the client's TCP) is answered at once: 431 / 413, then closed; one that is only slow
/// to arrive is served.
#[test]
fn a_request_that_cannot_fit_is_refused_at_once() {
    let mut b = Bench::new();
    // a head that fills the buffer without its end
    b.connect(0);
    let mut head = b"GET /api/v1/info HTTP/1.1\r\nX-big: ".to_vec();
    head.resize(1536, b'a');
    b.send(0, &head);
    b.pass();
    let out = String::from_utf8_lossy(&b.take(0)).into_owned();
    assert!(out.starts_with("HTTP/1.1 431 Request Header Fields Too Large"), "{out}");
    assert!(b.net.socks[0].closed);
    // held at 1460 of 1536 bytes (the client sends no segment into the last 76): within
    // RX_STALL_MS, not IDLE_MS
    b.server.closed(0);
    b.connect(1);
    head.truncate(1460);
    b.send(1, &head);
    let t0 = b.now;
    while !b.net.socks[1].closed && b.now - t0 < IDLE_MS {
        b.pass();
    }
    let out = String::from_utf8_lossy(&b.take(1)).into_owned();
    assert!(out.starts_with("HTTP/1.1 431"), "{out}");
    assert!(b.now - t0 <= RX_STALL_MS + 100, "{} ms", b.now - t0);
    // a body that would fit but stops short of its length the same way: 413
    b.connect(2);
    let mut req = b"PATCH /api/v1/state HTTP/1.1\r\nContent-Length: 1470\r\n\r\n".to_vec();
    req.resize(1460, b' ');
    b.send(2, &req);
    let t0 = b.now;
    while !b.net.socks[2].closed && b.now - t0 < IDLE_MS {
        b.pass();
    }
    let out = String::from_utf8_lossy(&b.take(2)).into_owned();
    assert!(out.starts_with("HTTP/1.1 413"), "{out}");
    assert!(b.now - t0 <= RX_STALL_MS + 100, "{} ms", b.now - t0);
    // a long head that arrives in two pieces 100 ms apart is served
    b.connect(3);
    let mut big = b"GET /api/v1/info HTTP/1.1\r\nX-big: ".to_vec();
    big.resize(1100, b'a');
    b.send(3, &big);
    b.run_ms(100);
    b.send(3, b"\r\n\r\n");
    let (code, _) = b.response(3);
    assert_eq!(code, 200);
}

/// A WebSocket frame the buffer cannot complete closes the WebSocket at once.
#[test]
fn a_websocket_frame_that_cannot_fit_closes_it() {
    let mut b = Bench::new();
    b.ws_open(0);
    // a 1020-byte message (within MAX_WS_MESSAGE) of which only 1001 bytes ever arrive
    let mut f = std::vec![0x81u8, 0x80 | 126];
    f.extend_from_slice(&1020u16.to_be_bytes());
    f.extend_from_slice(&[0, 0, 0, 0]);
    f.resize(1001, b' ');
    b.send(0, &f);
    b.run_ms(RX_STALL_MS + 100);
    // (1001 + 536 > 1536: stuck)
    assert!(b.net.socks[0].closed);
}
