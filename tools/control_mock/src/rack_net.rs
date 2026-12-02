// SPDX-License-Identifier: AGPL-3.0-or-later
//! The rack's own API server (`osrf_control::rack_server`, the code the VisionCB's M4 runs) on
//! host TCP, with `rack_sync::sim::SimRack` as the M7: for black-box tests of its connection
//! limits (tools/control_mock/abuse.py) without a rack.  The sockets copy the M4's
//! (`profiles/rt1176_rack_m4/src/net`): 7 of them with smoltcp's buffer sizes (1536 received,
//! 3584 to send), a connection over them reset at once (smoltcp answers a SYN with no listening
//! socket with a reset), a server pass about every millisecond, the state published ten times a
//! second.  The host's own socket buffers sit behind them (the send buffer is set small), so
//! a client that stops reading is seen later than on the rack.
//!
//! ```text
//! cargo run --release -p osrf-control-mock --bin rack-net-mock -- [--port 8090] [--bind 127.0.0.1] [--password PW]
//! ```
//! `--password` (or the environment's `OSRF_API_PASSWORD`) sets the API password.

use osrf_control::rack_server::{self, Asset, Bufs, Server};
use osrf_control::rack_sync::{self, sim::SimRack};
use osrf_control::settings::{Secret, Settings};
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

const SOCKETS: usize = 7;
const RX: usize = 1536;
const TX: usize = 3584;
const PASS_BYTES: usize = 6 * 1024;

#[cfg(target_os = "macos")]
const SOCKOPT: (i32, i32, i32) = (0xffff, 0x0080, 0x1001); // SOL_SOCKET, SO_LINGER, SO_SNDBUF
#[cfg(not(target_os = "macos"))]
const SOCKOPT: (i32, i32, i32) = (1, 13, 7);

extern "C" {
    fn setsockopt(fd: i32, level: i32, name: i32, value: *const core::ffi::c_void, len: u32) -> i32;
}

fn set_opt<T>(s: &TcpStream, name: i32, v: &T) {
    use std::os::fd::AsRawFd;
    // SAFETY: a valid descriptor and a value of the size given
    unsafe {
        setsockopt(s.as_raw_fd(), SOCKOPT.0, name, v as *const T as *const _, core::mem::size_of::<T>() as u32);
    }
}

/// Closes with a reset (SO_LINGER 0), as smoltcp's `abort`.
fn reset(s: TcpStream) {
    set_opt(&s, SOCKOPT.1, &[1i32, 0i32]);
    drop(s);
}

#[derive(Default)]
struct Slot {
    stream: Option<TcpStream>,
    rx: Vec<u8>,
    tx: Vec<u8>,
    peer: Option<[u8; 4]>,
    peer_closed: bool,
    closing: bool,
    aborted: bool,
}

impl rack_server::Socket for Slot {
    fn peek(&mut self, buf: &mut [u8]) -> usize {
        let n = self.rx.len().min(buf.len());
        buf[..n].copy_from_slice(&self.rx[..n]);
        n
    }
    fn consume(&mut self, n: usize) {
        self.rx.drain(..n.min(self.rx.len()));
    }
    fn room(&self) -> usize {
        if self.stream.is_some() && !self.closing {
            TX - self.tx.len()
        } else {
            0
        }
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
        self.closing = true;
    }
    fn abort(&mut self) {
        self.aborted = true;
    }
    fn peer(&self) -> Option<[u8; 4]> {
        self.peer
    }
}

struct Pool(Vec<Slot>);

impl rack_server::Pool for Pool {
    fn socket(&mut self, i: usize) -> Option<&mut dyn rack_server::Socket> {
        self.0.get_mut(i).filter(|s| s.stream.is_some()).map(|s| s as &mut dyn rack_server::Socket)
    }
}

impl Slot {
    /// Reads what fits, writes what the host takes; false when the connection is gone.
    fn io(&mut self) -> bool {
        let Some(s) = self.stream.as_mut() else { return false };
        let mut buf = [0u8; RX];
        while !self.peer_closed && self.rx.len() < RX {
            let want = RX - self.rx.len();
            match s.read(&mut buf[..want]) {
                Ok(0) => self.peer_closed = true,
                Ok(n) => self.rx.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        while !self.tx.is_empty() {
            match s.write(&self.tx) {
                Ok(0) => return false,
                Ok(n) => {
                    self.tx.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        if self.closing && self.tx.is_empty() {
            let _ = s.shutdown(Shutdown::Write);
            // both sides closed: gone (smoltcp's TIME-WAIT, cut short by the M4)
            if self.peer_closed {
                return false;
            }
        }
        true
    }
}

fn assets() -> &'static [Asset] {
    Box::leak(Box::new([
        Asset { path: osrf_web_ui::INDEX_HTML_PATH, content_type: osrf_web_ui::INDEX_HTML_TYPE, gz: osrf_web_ui::INDEX_HTML },
        Asset { path: osrf_web_ui::APP_CSS_PATH, content_type: osrf_web_ui::APP_CSS_TYPE, gz: osrf_web_ui::APP_CSS },
        Asset { path: osrf_web_ui::APP_JS_PATH, content_type: osrf_web_ui::APP_JS_TYPE, gz: osrf_web_ui::APP_JS },
    ]))
}

fn main() {
    let mut port = 8090u16;
    let mut bind = "127.0.0.1".to_string();
    let mut password = std::env::var("OSRF_API_PASSWORD").ok().filter(|p| !p.is_empty());
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" => port = args.next().and_then(|v| v.parse().ok()).expect("--port N"),
            "--bind" => bind = args.next().expect("--bind ADDR"),
            "--password" => password = args.next(),
            _ => {
                eprintln!("rack-net-mock [--port 8090] [--bind 127.0.0.1] [--password PW]");
                std::process::exit(2);
            }
        }
    }
    let listener = TcpListener::bind((bind.as_str(), port)).expect("bind");
    listener.set_nonblocking(true).unwrap();
    let mut server = Server::new(rack_sync::rack_state(0));
    server.set_ui(assets(), osrf_web_ui::ETAG);
    let mut m7 = SimRack::launch();
    let mut pool = Pool((0..SOCKETS).map(|_| Slot::default()).collect());
    let (mut rx, mut tx) = (vec![0u8; RX], vec![0u8; 3072]);
    let start = Instant::now();
    let now = || start.elapsed().as_millis() as u64 + 1000;
    {
        let mut bufs = Bufs { rx: &mut rx, tx: &mut tx };
        let snap = m7.snapshot();
        server.observe(snap, None, &mut pool, &mut bufs);
        let mut s = Settings::default();
        s.auth = password.as_deref().map(|p| Secret::new(osrf_control::settings::salt(&[p.as_bytes()]), p));
        server.set_settings(s, &mut pool, &mut bufs);
    }
    println!("rack-net-mock on http://{bind}:{port} ({SOCKETS} sockets, password {})", if password.is_some() { "set" } else { "none" });
    let mut next_publish = 0;
    loop {
        let t = now();
        // the free sockets listen; a connection with none free is reset
        loop {
            match listener.accept() {
                Ok((s, addr)) => match pool.0.iter().position(|x| x.stream.is_none()) {
                    Some(i) => {
                        s.set_nonblocking(true).unwrap();
                        let _ = s.set_nodelay(true);
                        set_opt(&s, SOCKOPT.2, &8192i32);
                        let peer = match addr {
                            SocketAddr::V4(a) => Some(a.ip().octets()),
                            _ => None,
                        };
                        pool.0[i] = Slot { stream: Some(s), peer, ..Slot::default() };
                        server.opened(i, t);
                    }
                    None => reset(s),
                },
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        for i in 0..SOCKETS {
            let slot = &mut pool.0[i];
            if slot.stream.is_none() {
                continue;
            }
            let gone = slot.aborted || !slot.io();
            if gone {
                if let Some(s) = slot.stream.take() {
                    if slot.aborted {
                        reset(s);
                    }
                }
                *slot = Slot::default();
                if server.in_use(i) {
                    server.closed(i);
                }
            }
        }
        {
            let mut bufs = Bufs { rx: &mut rx, tx: &mut tx };
            server.tick(t, &mut pool, &mut bufs);
            server.poll(t, &mut pool, &mut bufs, PASS_BYTES);
            while let Some(r) = server.sync.next_request() {
                m7.apply(&r);
            }
            if let Some(r) = server.take_settings_request() {
                if let Some(s) = Settings::decode(&r) {
                    server.set_settings(s, &mut pool, &mut bufs);
                }
            }
            if t >= next_publish {
                next_publish = t + 100;
                let snap = m7.snapshot();
                server.observe(snap, None, &mut pool, &mut bufs);
            }
        }
        for slot in pool.0.iter_mut() {
            if slot.stream.is_some() && !slot.aborted {
                let _ = slot.io();
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}
