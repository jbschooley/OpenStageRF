// SPDX-License-Identifier: AGPL-3.0-or-later
//! smoltcp TCP sockets as the API server's sockets (`osrf_control::rack_server::Socket`), and
//! their life cycle: every socket listens on port 80; a connection is handed to the server
//! when it is established and taken back when it is gone; a socket the server closed is reused
//! at once (TIME-WAIT is cut short: the peer has closed too).

use super::Service;
use osrf_control::rack_server;
use smoltcp::iface::{SocketHandle, SocketSet};
use smoltcp::socket::tcp::{self, State};
use smoltcp::time::Duration;
use smoltcp::wire::IpAddress;

pub const PORT: u16 = 80;

pub fn configure(s: &mut tcp::Socket<'static>) {
    // a dead peer (cable out, laptop asleep) frees its socket
    s.set_timeout(Some(Duration::from_secs(30)));
    s.set_keep_alive(Some(Duration::from_secs(10)));
    // small JSON messages: no Nagle delay
    s.set_nagle_enabled(false);
}

/// A smoltcp socket seen as the server's.
#[repr(transparent)]
pub struct Tcp(tcp::Socket<'static>);

impl rack_server::Socket for Tcp {
    fn peek(&mut self, buf: &mut [u8]) -> usize {
        self.0.peek_slice(buf).unwrap_or(0)
    }
    fn consume(&mut self, mut n: usize) {
        while n > 0 {
            let k = self.0.recv(|b| {
                let k = n.min(b.len());
                (k, k)
            });
            match k {
                Ok(k) if k > 0 => n -= k,
                _ => break,
            }
        }
    }
    fn room(&self) -> usize {
        if self.0.may_send() {
            self.0.send_capacity() - self.0.send_queue()
        } else {
            0
        }
    }
    fn send(&mut self, data: &[u8]) -> usize {
        self.0.send_slice(data).unwrap_or(0)
    }
    fn peer_closed(&self) -> bool {
        matches!(self.0.state(), State::CloseWait | State::LastAck | State::Closing | State::TimeWait | State::Closed)
    }
    fn close(&mut self) {
        self.0.close();
    }
    fn abort(&mut self) {
        // Closed at once (a reset goes out): `lifecycle` sets it listening on the next pass
        self.0.abort();
    }
    fn peer(&self) -> Option<[u8; 4]> {
        match self.0.remote_endpoint()?.addr {
            IpAddress::Ipv4(a) => Some(a.octets()),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }
}

/// The API's sockets, by index.
pub struct Pool<'a> {
    pub sockets: &'a mut SocketSet<'static>,
    pub handles: &'a [SocketHandle],
}

impl rack_server::Pool for Pool<'_> {
    fn socket(&mut self, i: usize) -> Option<&mut dyn rack_server::Socket> {
        let h = *self.handles.get(i)?;
        let s = self.sockets.get_mut::<tcp::Socket<'static>>(h);
        // SAFETY: `Tcp` is a transparent wrapper of the socket
        Some(unsafe { &mut *(s as *mut tcp::Socket<'static> as *mut Tcp) })
    }
}

/// Listening sockets for the free ones, connections to and from the server (module comment).
pub fn lifecycle(sockets: &mut SocketSet<'static>, handles: &[SocketHandle], svc: &mut dyn Service, now_ms: u64) {
    for (i, h) in handles.iter().enumerate() {
        let s = sockets.get_mut::<tcp::Socket<'static>>(*h);
        match s.state() {
            State::Closed => {
                if svc.in_use(i) {
                    svc.closed(i);
                }
                let _ = s.listen(PORT);
            }
            State::TimeWait => {
                if svc.in_use(i) {
                    svc.closed(i);
                }
                s.abort();
            }
            State::Listen | State::SynReceived | State::SynSent => {
                if svc.in_use(i) {
                    svc.closed(i);
                }
            }
            _ => {
                if !svc.in_use(i) {
                    svc.opened(i, now_ms);
                }
            }
        }
    }
}
