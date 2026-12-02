// SPDX-License-Identifier: AGPL-3.0-or-later
//! The API's HTTP/1.1 + WebSocket server for a rack that applies settings itself (C14), over
//! any TCP stack: the VisionCB rack's M4 drives it with smoltcp sockets
//! (`profiles/rt1176_rack_m4/src/net`), the host tests with in-memory ones.  The port of the
//! host mock's `--rack-sim` server (`tools/control_mock`), without threads, allocation or
//! unbounded work: each [`Server::poll`] handles at most one request or one WebSocket message
//! per connection and writes at most what the socket can take, and every document is written
//! in pieces ([`crate::stream`]).
//!
//! - Reads (`GET /api/v1/info`, `/state[/path]`, `/meta`, `/chanplan`, `/config`, `/meters`,
//!   `/config/network`) answer from [`Sync::st`], the applied state.
//! - Writes (`PATCH /api/v1/state`, `PUT /api/v1/state/<path>`, WebSocket `set` / `patch`) go
//!   through [`Sync::request`]: the REST answer waits until the request settles (the rack shows
//!   it, refuses it, or its deadline passes); the WebSocket gets a `result`.
//! - Every applied change goes to every WebSocket client as `changed` ([`Clients`]), the panel's
//!   included (they reach [`Server::observe`] from the rack's state packet); `topology` when the
//!   inputs change; meters at the client's rate (at most [`MAX_METER_HZ`]).
//! - Connections are capped: at most [`MAX_WS`] WebSockets and [`MAX_ACTIVE`] connections in
//!   all (one socket more than that is kept listening), [`MAX_PER_ADDR`] not logged in from one
//!   address.  A connection over a cap takes the place of one that can go ([`Server::admit`]):
//!   never a logged-in one (with a password set: one that gave the password or the session
//!   cookie on any request, or a logged-in WebSocket; closing or not) nor a write waiting for
//!   the rack; closing ones first, then from the address holding the most, an idle HTTP
//!   connection before a response being sent before a WebSocket before the new one, the oldest
//!   first.  It is reset (no answer); a new connection that is itself the one to go is answered
//!   `503` and closed.
//! - Every phase of a connection is bounded: a request (head and body) within [`IDLE_MS`] of
//!   the connection's last answer (or its opening), an answer the client does not take within
//!   [`SEND_MS`] of the last progress, a close within [`CLOSE_MS`] (then reset); a logged-in
//!   WebSocket is pinged after [`WS_PING_MS`] without a frame from it and closed after
//!   [`WS_IDLE_MS`].
//! - `PUT /api/v1/config/network`: a change that keeps the client's address is stored
//!   ([`Server::take_net_request`]) and applied at once ([`Server::take_net_apply`]); one that
//!   moves it (a new address, DHCP, networking off) is a trial: applied after the answer has gone
//!   out, and put back after [`TRIAL_MS`] unless `POST /api/v1/config/network/confirm` arrives on a
//!   connection opened since (so from the new address), or the front panel confirms
//!   ([`Server::confirm_net_trial`]).  Only a confirmed setting is stored.
//! - `GET`/`PUT /api/v1/config/system` (rack name, front panel) and `PUT /api/v1/config/auth`
//!   (the password) go to the platform as one record ([`crate::settings`],
//!   [`Server::take_settings_request`]); [`Server::set_settings`] reports what the rack keeps.
//! - With a password set, every `/api/v1` request but `GET /api/v1/info`, `POST /login` and
//!   `/logout` needs it (C10), reads included: `Authorization: Bearer <password>` (or `Basic`),
//!   the web UI's session cookie (`POST /api/v1/login`, [`crate::settings::session_token`];
//!   its writes only from the rack's own page: an `Origin` that is not the `Host` is refused),
//!   or on a WebSocket `{"op":"auth","value":"<password>"}` before anything else (nothing but
//!   `hello` goes out until then; closed after [`AUTH_WAIT_MS`] without it).  The web UI's
//!   files stay open.  A wrong password holds further attempts from that client address off
//!   for [`AUTH_HOLD_MS`].  Changing or clearing the password needs the current one in the body.
//!   Requests are refused (`busy`) until the rack has reported its settings, and (`unauthorized`)
//!   while it keeps a record this firmware cannot read ([`Server::set_settings_unreadable`]).
//! - `GET /api/v1/firmware`: the rack's parts and how each is updated; everything else the API
//!   has answers `unsupported` (501).
//! - The web UI ([`Server::set_ui`]): `GET /` (= `/index.html`) and the other files, stored
//!   gzipped in RAM the platform chose, sent as they are (`Content-Encoding: gzip`) a socket's
//!   room at a time, and `304` to a client that has them (ETag).  Files in memory another
//!   party sometimes writes are read only inside a [`FileGate`] ([`Server::set_ui_gate`]).

use crate::apply::{Applied, Code, Error};
use crate::http::{self, op};
use crate::json::{write_ip, BufWriter, Reader};
use crate::rack_sync::{self, Clients, Settled, Submitted, Sync};
use crate::stream::{Cursor, Mode, Window};
use crate::tree::{self, Leaf, Node, Target};
use crate::*;
use core::fmt::{self, Write};

/// Connections the server can track (the platform may run fewer sockets).
pub const MAX_CONNS: usize = 8;
/// Concurrent WebSocket clients.
pub const MAX_WS: usize = 4;
/// Connections served at once; one more takes the place of one that can go, or is answered
/// `503` and closed (module comment).  One less than the platform's sockets, so that one always
/// listens.
pub const MAX_ACTIVE: usize = 6;
/// Connections from one client address at once (a browser tab takes up to four while loading
/// the UI: its files and the WebSocket).
pub const MAX_PER_ADDR: usize = 4;
/// The fastest meter stream: the rack's state packet (the meters' source) comes ~10 times a
/// second, so a faster stream would repeat values.
pub const MAX_METER_HZ: u32 = 10;
/// Largest WebSocket message taken from a client.
pub const MAX_WS_MESSAGE: usize = 1024;
/// An HTTP connection with no complete request (head and body) for this long after its last
/// answer, or its opening, is closed: an idle keep-alive, a request sent slowly, an answer the
/// client is not reading so the next cannot go out.
pub const IDLE_MS: u64 = 10_000;
/// An answer the client takes nothing of for this long is given up (the connection closed).
pub const SEND_MS: u64 = 10_000;
/// A connection still closing this long after the server closed it (the client neither reads
/// what is queued nor closes) is reset.
pub const CLOSE_MS: u64 = 2_000;
/// A request or WebSocket frame not complete in the receive buffer with no more than this left
/// free there is stuck once nothing more has arrived for [`RX_STALL_MS`]: the client's TCP
/// sends no segment smaller than its MSS (or half the window) into the last few hundred bytes,
/// so the buffer never fills to the end (silly-window avoidance; seen on the rack 2026-10-28:
/// a 4 KB head held at 1460 of 1536 bytes until [`IDLE_MS`]).  536 is TCP's smallest MSS.
pub const RX_MARGIN: usize = 536;
pub const RX_STALL_MS: u64 = 500;
/// A logged-in WebSocket that has sent nothing for this long is pinged (again every as long);
/// browsers answer pings themselves.
pub const WS_PING_MS: u64 = 15_000;
/// A logged-in WebSocket that has sent nothing, not even a pong, for this long is closed.
pub const WS_IDLE_MS: u64 = 45_000;
/// A REST write still unanswered after this long gets `504` (the request's own deadline,
/// 1.5 s or 6 s, settles it well before).
pub const WAIT_MS: u64 = 10_000;
/// How long a `PUT /config/network` waits for the rack to store the setting (its settings task
/// saves within about a second, and a NOR sector erase can take a few hundred ms more).
pub const NET_WAIT_MS: u64 = 5_000;
/// Space a streamed document needs before a pass writes more of it (its largest unit is a
/// carrier, ~0.6 KB).
const STREAM_ROOM: usize = 1024 + http::CHUNK_OVERHEAD;
/// Reserved in the transmit scratch for a response head.
const HEAD: usize = 256;
/// REST requests get client ids from here up (WebSocket clients count from 1, as the mock).
pub const REST_BASE: u32 = 0x8000_0000;
/// A trial network setting is applied this long after its answer (so the answer goes out
/// from the old address first).
pub const TRIAL_DELAY_MS: u64 = 1_000;
/// A trial network setting not confirmed in this long is put back.
pub const TRIAL_MS: u64 = 60_000;
/// After a wrong password, every password from the same client address is refused for this
/// long (others are not: one client's wrong tries never lock out the operator).
pub const AUTH_HOLD_MS: u64 = 1_000;
/// Client addresses held at once.  A wrong password from a new address with the table full of
/// running holds takes the slot of the hold that ends first: that frees an address an attacker
/// held, but an attacker with that many addresses has unheld ones anyway (one try per second
/// per address either way).
pub const AUTH_HOLDS: usize = 16;
/// A WebSocket not logged in this long after its upgrade is closed (one whose login a new
/// password ended is closed at once).
pub const AUTH_WAIT_MS: u64 = 5_000;
/// The session cookie's lifetime (`Max-Age`, 30 days).
const SESSION_AGE_S: u32 = 30 * 24 * 3600;

/// The login's and the session's texts (a named static, not string literals: the M4 keeps
/// `osrf_control`'s named rodata in its OCRAM with the code, `profiles/rt1176_rack_m4/memory.x`;
/// literals stay in its code TCM, which is full).
static AUTH_TEXT: [u8; 136] = *b"a change from another site's page is refused{\"password\": \"..\"}{\"ok\":true,\"auth\":false}{\"ok\":true,\"auth\":true}/api/v1/login/api/v1/logout";
const FOREIGN: (usize, usize) = (0, 44);
const PW_SHAPE: (usize, usize) = (44, 62);
const OK_FALSE: (usize, usize) = (62, 86);
const OK_TRUE: (usize, usize) = (86, 109);
const LOGIN: (usize, usize) = (109, 122);
const LOGOUT: (usize, usize) = (122, 136);
/// A stuck body's message (named, as `AUTH_TEXT`).
static TOO_LARGE: [u8; 30] = *b"request too large for the rack";
/// An empty ping and an empty close frame (named, as `AUTH_TEXT`).
static WS_CONTROL: [u8; 4] = [0x89, 0x00, 0x88, 0x00];
fn auth_text(r: (usize, usize)) -> &'static str {
    core::str::from_utf8(&AUTH_TEXT[r.0..r.1]).unwrap_or("")
}

/// One TCP connection's socket, as the server uses it.
pub trait Socket {
    /// Copies the bytes waiting (up to `buf.len()`) without taking them.
    fn peek(&mut self, buf: &mut [u8]) -> usize;
    /// Takes `n` bytes of what [`Socket::peek`] showed.
    fn consume(&mut self, n: usize);
    /// Free space in the transmit buffer.
    fn room(&self) -> usize;
    /// Queues `data` (callers check [`Socket::room`] first); returns how much was taken.
    fn send(&mut self, data: &[u8]) -> usize;
    /// The peer has closed its side (nothing more will arrive).
    fn peer_closed(&self) -> bool;
    /// Close after what is queued is sent.
    fn close(&mut self);
    /// Reset the connection now: the socket is free (listening again) by the platform's next
    /// pass, with nothing more sent.
    fn abort(&mut self);
    /// The client's IPv4 address (`None`: unknown; such clients share one wrong-password
    /// hold, [`AUTH_HOLDS`]).
    fn peer(&self) -> Option<[u8; 4]> {
        None
    }
}

/// A web UI file, stored gzipped (`osrf-web-ui`).
#[derive(Clone, Copy, Debug)]
pub struct Asset {
    /// Its path (`/index.html`, `/app.js`, ...); `/` is `/index.html`.
    pub path: &'static str,
    pub content_type: &'static str,
    pub gz: &'static [u8],
}

/// Where the web UI's files may be read only now and then (the VisionCB's NOR, which the M7
/// erases and programs): each piece of a file is read between `begin`, when it returns true, and
/// `end`; when it returns false the piece waits for a later pass.
#[derive(Clone, Copy, Debug)]
pub struct FileGate {
    pub begin: fn() -> bool,
    pub end: fn(),
}

/// The platform's sockets, by connection index.
pub trait Pool {
    fn socket(&mut self, i: usize) -> Option<&mut dyn Socket>;
}

/// The buffers a pass works in (the platform's, so they sit where it wants them).
pub struct Bufs<'a> {
    /// A request or a WebSocket message as received: at least the socket's receive buffer.
    pub rx: &'a mut [u8],
    /// What is formatted for sending.
    pub tx: &'a mut [u8],
}

/// A network setting (`/config/network`): DHCP, a static address, or networking off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetConfig {
    pub dhcp: bool,
    pub ip: [u8; 4],
    pub prefix: u8,
    /// 0.0.0.0 = none.
    pub gateway: [u8; 4],
    /// A static address's name server; 0.0.0.0 = none (DHCP: the lease's).
    pub dns: [u8; 4],
    /// Networking off (`dhcp` true and no address with it): only the front panel turns it on.
    pub off: bool,
}

impl NetConfig {
    pub const DHCP: NetConfig = NetConfig { dhcp: true, ip: [0; 4], prefix: 0, gateway: [0; 4], dns: [0; 4], off: false };
    pub const OFF: NetConfig = NetConfig { off: true, ..NetConfig::DHCP };

    /// A static address that can be used: unicast, a prefix of 1..=30 (so it has a host part),
    /// not the network or broadcast address of its subnet, the gateway (if any) inside it, a
    /// unicast name server (if any).
    pub fn valid(&self) -> Result<(), &'static str> {
        if self.dhcp {
            return Ok(());
        }
        let d = self.dns;
        if d != [0; 4] && (d[0] == 0 || d[0] == 127 || d[0] >= 224) {
            return Err("the name server must be a unicast address");
        }
        let ip = u32::from_be_bytes(self.ip);
        if !(1..=30).contains(&self.prefix) {
            return Err("a static address needs a prefix length of 1 to 30 (a.b.c.d/len)");
        }
        let mask = u32::MAX << (32 - self.prefix);
        if ip == 0 || self.ip[0] >= 224 || self.ip[0] == 127 || ip & !mask == 0 || ip & !mask == !mask {
            return Err("not a usable unicast host address");
        }
        let gw = u32::from_be_bytes(self.gateway);
        if gw != 0 && (gw & mask != ip & mask || gw == ip) {
            return Err("the gateway must be another address inside the static address's subnet");
        }
        Ok(())
    }
}

/// The network as the platform reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetInfo {
    /// What the rack stored for its next boot (`None` until the platform knows).
    pub stored: Option<NetConfig>,
    /// What this boot uses: DHCP or static, and the address (0 = none yet).
    pub dhcp_now: bool,
    pub ip_now: [u8; 4],
    pub prefix_now: u8,
    pub gateway_now: [u8; 4],
    pub dns_now: [u8; 4],
    /// Networking is off this boot (the front panel's setting).
    pub off_now: bool,
    pub mac: [u8; 6],
    pub mbps: u16,
    pub full_duplex: bool,
}

/// A trial network setting ([`Server::take_net_apply`]): what it is, what to put back, and its
/// times (`applied` once the platform has it, then `deadline`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetTrial {
    pub want: NetConfig,
    pub back: NetConfig,
    pub apply_at: u64,
    pub applied: Option<u64>,
    pub deadline: u64,
}

/// A part of the rack whose firmware `GET /api/v1/firmware` lists after the rack's own image
/// ([`Server::set_parts`]).
#[derive(Clone, Copy, Debug)]
pub struct Part {
    pub id: &'static str,
    pub name: &'static str,
    /// `None`: the part does not report one (yet).
    pub version: Option<&'static str>,
    /// How it is updated; `None`: no update path yet.
    pub update: Option<&'static str>,
    pub note: &'static str,
}

/// How the rack's own image (the M7's, with the M4's inside it) is updated.
pub const RACK_UPDATE: &str = "usb";
pub const RACK_UPDATE_NOTE: &str = "the M7 and M4 firmware are one image, in a signed package over the rack's USB port (tools/osrf_pkg.py); audio stops when it is applied and the rack restarts";

fn write_opt<W: Write>(w: &mut W, s: Option<&str>) -> fmt::Result {
    match s {
        Some(s) => crate::json::write_str(w, s),
        None => w.write_str("null"),
    }
}

/// A part's firmware version as it reports it at run time ([`Server::set_part_version`]):
/// version and build.
pub type PartVersion = (heapless::String<16>, heapless::String<12>);

/// Parts whose reported version [`Server::set_part_version`] keeps.
pub const PART_VERSIONS: usize = 4;

fn write_firmware<W: Write>(w: &mut W, st: &State, parts: &[Part], reported: &[Option<PartVersion>; PART_VERSIONS]) -> fmt::Result {
    let s = &st.system;
    w.write_str("{\"parts\":[{\"id\":\"rack\",\"name\":\"Rack (M7 + M4)\",\"version\":")?;
    crate::json::write_str(w, &s.fw_version)?;
    w.write_str(",\"build\":")?;
    crate::json::write_str(w, &s.fw_build)?;
    w.write_str(",\"update\":")?;
    crate::json::write_str(w, RACK_UPDATE)?;
    w.write_str(",\"note\":")?;
    crate::json::write_str(w, RACK_UPDATE_NOTE)?;
    w.write_char('}')?;
    for (i, p) in parts.iter().enumerate() {
        w.write_str(",{\"id\":")?;
        crate::json::write_str(w, p.id)?;
        w.write_str(",\"name\":")?;
        crate::json::write_str(w, p.name)?;
        match reported.get(i).and_then(|r| r.as_ref()) {
            Some((v, b)) => {
                w.write_str(",\"version\":")?;
                crate::json::write_str(w, v)?;
                w.write_str(",\"build\":")?;
                crate::json::write_str(w, b)?;
            }
            None => {
                w.write_str(",\"version\":")?;
                write_opt(w, p.version)?;
                w.write_str(",\"build\":null")?;
            }
        }
        w.write_str(",\"update\":")?;
        write_opt(w, p.update)?;
        w.write_str(",\"note\":")?;
        crate::json::write_str(w, p.note)?;
        w.write_char('}')?;
    }
    w.write_str("]}")
}

/// What a staged firmware update is ([`StagedUpdate::component`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateComponent {
    /// The rack's own image (`main`).
    Rack,
    /// The front panel's app (`panel`).
    Panel,
    /// A signed firmware package (`OSRFPKG1`, docs/FIRMWARE_UPDATE_PACKAGES.md): its contents
    /// in [`StagedUpdate::package`].
    Package,
}

/// A version as a package carries it: major, minor, patch, build.
pub type PkgVersion = (u16, u16, u16, u32);

/// One component of a staged package (docs §9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackageComponent {
    /// `main`, `panel`, `radio`, `io_module`, `pack`.
    pub kind: &'static str,
    /// `update`, `same` (already running: skipped) or `skip` (carried, not applied by this
    /// firmware).
    pub action: &'static str,
    pub to: PkgVersion,
    pub from: Option<PkgVersion>,
}

/// What a staged package holds ([`StagedUpdate::package`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackageView {
    pub version: PkgVersion,
    /// The signer's key id: its fingerprint is `XXXX-XXXX-XXXX-XXXX` of these bytes.
    pub signer: [u8; 8],
    pub components: [Option<PackageComponent>; 6],
}

fn write_pkg_version<W: Write>(w: &mut W, v: PkgVersion) -> fmt::Result {
    write!(w, "\"{}.{}.{}+{}\"", v.0, v.1, v.2, v.3)
}

fn write_package<W: Write>(w: &mut W, p: &PackageView) -> fmt::Result {
    w.write_str(",\"package\":{\"version\":")?;
    write_pkg_version(w, p.version)?;
    w.write_str(",\"signer\":\"")?;
    for (i, b) in p.signer.iter().enumerate() {
        if i > 0 && i % 2 == 0 {
            w.write_char('-')?;
        }
        write!(w, "{b:02X}")?;
    }
    w.write_str("\",\"components\":[")?;
    for (i, c) in p.components.iter().flatten().enumerate() {
        if i > 0 {
            w.write_char(',')?;
        }
        write!(w, "{{\"kind\":\"{}\",\"from\":", c.kind)?;
        match c.from {
            Some(v) => write_pkg_version(w, v)?,
            None => w.write_str("null")?,
        }
        w.write_str(",\"to\":")?;
        write_pkg_version(w, c.to)?;
        write!(w, ",\"action\":\"{}\"}}", c.action)?;
    }
    w.write_str("]}")
}

/// A firmware update staged over the rack's USB port and checked, waiting for a person to
/// confirm it (the VisionCB rack: `osrf_rt1176_ipc::confirm`, docs/VISIONCB_FIRMWARE_UPDATER.md
/// FU16); the platform reports it ([`Server::set_staged_update`]).  Audio runs until it is
/// confirmed (`POST /api/v1/update/confirm` or the front panel); a cancel or no decision in time
/// drops it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StagedUpdate {
    /// Names this offer; a new staged image gets a new one.
    pub id: u32,
    pub component: UpdateComponent,
    /// Confirmed: the audio is stopping and the update runs (the rack restarts after).
    pub installing: bool,
    pub bytes: u32,
    pub crc: u32,
    /// Seconds until it is dropped unconfirmed.
    pub expires_in_s: u32,
    /// A package's contents ([`UpdateComponent::Package`]).
    pub package: Option<PackageView>,
}

fn write_update<W: Write>(w: &mut W, u: &Option<StagedUpdate>) -> fmt::Result {
    let Some(u) = u else {
        return w.write_str("{\"staged\":null}");
    };
    let component = match u.component {
        UpdateComponent::Rack => "main",
        UpdateComponent::Panel => "panel",
        UpdateComponent::Package => "package",
    };
    let state = if u.installing { "installing" } else { "waiting" };
    write!(
        w,
        "{{\"staged\":{{\"id\":{},\"component\":\"{component}\",\"state\":\"{state}\",\"bytes\":{},\"crc\":\"{:08x}\",\"expires_in_s\":{}",
        u.id, u.bytes, u.crc, u.expires_in_s
    )?;
    if let Some(p) = &u.package {
        write_package(w, p)?;
    }
    write!(w, "}},\"note\":\"{UPDATE_NOTE}\"}}")
}

// short: on the VisionCB rack this text sits in the M4's nearly full code TCM
const UPDATE_NOTE: &str = "audio runs until confirmed (here or on the panel); confirming stops it and installs";

fn write_system<W: Write>(w: &mut W, st: &State) -> fmt::Result {
    let s = &st.system;
    w.write_str("{\"name\":")?;
    crate::json::write_str(w, &s.name)?;
    w.write_str(",\"hostname\":")?;
    crate::json::write_str(w, &s.hostname)?;
    write!(
        w,
        ",\"auth\":{},\"panel\":{{\"brightness\":{},\"timeout_s\":{},\"lock\":{}}}}}",
        s.auth, s.panel.brightness, s.panel.timeout_s, s.panel.lock
    )
}

/// A `PUT /api/v1/config/system` body over `cur`: `{"name": "...", "panel": {"brightness",
/// "timeout_s", "lock"}}`, any part of it.
pub fn parse_system(body: &str, cur: &crate::settings::Settings) -> Result<crate::settings::Settings, Error> {
    use crate::json::{JsonError, Value};
    let mut s = cur.clone();
    let mut bad: Option<Error> = None;
    let range = |m| Error::new(Code::Range, None, m);
    Reader::new(body)
        .object::<16>(|k, r| {
            match k {
                "name" => {
                    let v: heapless::String<64> = r.string().map_err(|_| JsonError::TooLong)?;
                    match crate::settings::name_valid(&v) {
                        Ok(()) => s.name = crate::name(&v),
                        Err(m) => bad = Some(range(m)),
                    }
                }
                "panel" => {
                    r.object::<16>(|k, r| {
                        let v = r.value()?;
                        match (k, v) {
                            ("brightness", Value::Num(n)) if crate::whole(n) && (0.0..=255.0).contains(&n) => s.panel.brightness = n as u8,
                            ("timeout_s", Value::Num(n)) if crate::whole(n) && (0.0..=65535.0).contains(&n) => s.panel.timeout_s = n as u16,
                            ("lock", Value::Bool(b)) => s.panel.lock = b,
                            ("brightness" | "timeout_s" | "lock", _) => bad = Some(Error::new(Code::BadType, None, "panel: brightness and timeout_s are whole numbers, lock true or false")),
                            _ => {}
                        }
                        Ok(())
                    })?;
                }
                _ => {
                    r.skip()?;
                }
            }
            Ok(())
        })
        .map_err(|_| Error::new(Code::BadJson, None, "malformed JSON (a name is at most 16 characters)"))?;
    if let Some(e) = bad {
        return Err(e);
    }
    s.panel.valid().map_err(range)?;
    Ok(s)
}

/// Counters for the platform's log.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub requests: u32,
    pub ws_opened: u32,
    pub ws_messages: u32,
    pub changed_sent: u32,
    pub meter_frames: u32,
    pub refused_503: u32,
    pub dropped_clients: u32,
    /// Connections reset to make room for a new one ([`Server::admit`]).
    pub evicted: u32,
    /// Connections closed or reset by a deadline (module comment).
    pub timed_out: u32,
}

#[derive(Clone, Debug)]
enum Answer {
    Applied(Applied),
    Superseded,
    Failed(Error),
}

impl Answer {
    fn of(o: Settled<'_>) -> Answer {
        match o {
            Settled::Applied(a) => Answer::Applied(a.clone()),
            Settled::Superseded => Answer::Superseded,
            Settled::Failed(e) => Answer::Failed(e.clone()),
        }
    }
    fn settled(&self) -> Settled<'_> {
        match self {
            Answer::Applied(a) => Settled::Applied(a),
            Answer::Superseded => Settled::Superseded,
            Answer::Failed(e) => Settled::Failed(e),
        }
    }
}

#[derive(Clone, Debug)]
enum Body {
    Doc(Cursor),
    Meta(Window),
    Chanplan(Window),
    LinkModes(Window, u8),
}

#[derive(Clone, Debug)]
struct Ws {
    client: u32,
    /// 0 = no meters.
    meter_ms: u32,
    next_meter: u64,
    binary: bool,
    /// May read and write: no password is set, or it gave the password (`auth`, or the session
    /// cookie at its upgrade).  Nothing but `hello` goes to a client without it.
    authed: bool,
    /// When the client last sent a frame, and when it is pinged next ([`WS_PING_MS`]).
    last_rx: u64,
    next_ping: u64,
}

#[derive(Clone, Debug)]
enum Phase {
    Free,
    /// Waiting for a request.
    Head,
    /// A REST write waiting for the rack (`client` is its id in [`Sync`]).
    Wait { client: u32 },
    /// A `PUT /config/network` waiting for the rack to store it.
    Net { want: NetConfig },
    /// A `PUT /config/system` or `/config/auth` waiting for the rack to keep the record.
    System { want: [u8; crate::settings::RECORD_BYTES] },
    /// A settled REST write's answer, to send.
    Reply(Answer),
    /// A chunked document, head already sent.
    Stream(Body),
    /// A web UI file ([`Server::set_ui`]), head already sent: `off` bytes of it sent too.
    File { file: u8, off: u32 },
    Ws(Ws),
    /// Closing; nothing more is read or written.
    Closing,
}

#[derive(Clone, Debug)]
struct Conn {
    phase: Phase,
    since: u64,
    /// When the connection was opened (a trial network setting is confirmed only from a
    /// connection opened after it was applied).
    opened: u64,
    close_after: bool,
    /// Over the connection cap: answer 503 and close.
    reject: bool,
    /// Not yet through [`Server::admit`].
    fresh: bool,
    /// A request on it gave the password (or the session cookie), with one set.
    authed: bool,
    /// The client's address (0.0.0.0: unknown), from [`Server::admit`].
    peer: [u8; 4],
    /// When the server first saw it closing (0: not yet), for [`CLOSE_MS`].
    closing_from: u64,
    /// Bytes waiting in the receive buffer at the last look, and since when ([`Server::stuck`]).
    rx_seen: u16,
    rx_at: u64,
}

const FREE: Conn = Conn { phase: Phase::Free, since: 0, opened: 0, close_after: false, reject: false, fresh: false, authed: false, peer: [0; 4], closing_from: 0, rx_seen: 0, rx_at: 0 };

/// A `preset_store` / `preset_delete` waiting for the rack to keep it: who asked (a REST
/// connection is in [`Phase::Wait`] with `client`), the slot, store or delete, since when.
#[derive(Clone, Copy, Debug)]
struct PresetWait {
    client: u32,
    id: Option<u32>,
    slot: u8,
    store: bool,
    since: u64,
}

/// Rack channel meters from the state packet (API level codes, [`crate::meters`]).
#[derive(Clone, Copy, Debug)]
pub struct RackMeters {
    pub codes: [u8; 32],
}

pub struct Server {
    pub sync: Sync,
    conns: [Conn; MAX_CONNS],
    next_ws: u32,
    next_rest: u32,
    meters: [u8; 32],
    /// Per mix strip of carrier 0 (its layout positions): (left, right) level codes after the
    /// master gain, when the rack measures mixes ([`Server::observe_mix_meters`]).
    mix_meters: Option<[(u8, u8); MIX_STRIPS]>,
    meter_seq: u16,
    last_topo: u16,
    pub net: NetInfo,
    net_request: Option<NetConfig>,
    /// A setting for the platform to apply now (not to store: [`Server::net_request`]).
    net_apply: Option<NetConfig>,
    net_trial: Option<NetTrial>,
    /// The system settings as the rack keeps them (`None` until the platform reports them), a
    /// record for it to keep, refused passwords' hold, salts made.
    settings: Option<crate::settings::Settings>,
    settings_request: Option<[u8; crate::settings::RECORD_BYTES]>,
    /// The rack keeps a record this firmware cannot read ([`Server::set_settings_unreadable`]).
    settings_unreadable: bool,
    /// Wrong-password holds: (client address, held until), [`AUTH_HOLDS`] of them.
    auth_holds: [([u8; 4], u64); AUTH_HOLDS],
    salts: u32,
    /// Presets (`crate::preset`, `/features/presets`): how the platform reads a kept one, the
    /// store or delete waiting for it, and the action waiting for the rack to keep it.
    preset_read: Option<fn(u8, &mut [u8; crate::preset::RECORD_BYTES]) -> bool>,
    preset_request: Option<(u8, Option<[u8; crate::preset::RECORD_BYTES]>)>,
    preset_wait: Option<PresetWait>,
    pub stats: Stats,
    /// Where the next pass starts (round robin).
    start: usize,
    /// The web UI's files and their ETag ([`Server::set_ui`]).
    ui: &'static [Asset],
    ui_etag: &'static str,
    /// Bracket for reading those files ([`Server::set_ui_gate`]); none: read freely.
    ui_gate: Option<FileGate>,
    /// What `GET /api/v1/firmware` lists after the rack ([`Server::set_parts`]).
    parts: &'static [Part],
    /// Their versions as they report them, by index ([`Server::set_part_version`]).
    part_versions: [Option<PartVersion>; PART_VERSIONS],
    /// A staged update waiting for its confirmation ([`Server::set_staged_update`]), and the
    /// decision taken here for the platform: (its id, confirm).
    staged_update: Option<StagedUpdate>,
    update_decision: Option<(u32, bool)>,
}

/// Delivers [`Sync`]'s messages: `changed` to every WebSocket, a settled request to the
/// connection that sent it.
struct Fan<'a> {
    conns: &'a mut [Conn],
    pool: &'a mut dyn Pool,
    tx: &'a mut [u8],
    stats: &'a mut Stats,
}

/// Formats a WebSocket text message into `tx` and queues it on `sock`; `false` if it did not fit
/// (the client is too far behind, or the message is too long).
fn ws_text(sock: &mut dyn Socket, tx: &mut [u8], f: &mut dyn FnMut(&mut BufWriter<'_>) -> fmt::Result) -> bool {
    let (head, body) = tx.split_at_mut(4);
    let mut w = BufWriter::new(body);
    if f(&mut w).is_err() {
        return false;
    }
    let n = w.len;
    let mut h = [0u8; 4];
    let Some(k) = http::frame_header(op::TEXT, n, &mut h) else { return false };
    if sock.room() < k + n {
        return false;
    }
    head[4 - k..].copy_from_slice(&h[..k]);
    sock.send(&tx[4 - k..4 + n]) == k + n
}

fn ws_binary(sock: &mut dyn Socket, data: &[u8]) -> bool {
    let mut h = [0u8; 4];
    let Some(k) = http::frame_header(op::BINARY, data.len(), &mut h) else { return false };
    if sock.room() < k + data.len() {
        return false;
    }
    sock.send(&h[..k]);
    sock.send(data);
    true
}

/// A complete response with a body of known length: the body is formatted first, then the
/// head; `false` (nothing sent) if it does not fit the socket now.
fn respond(
    sock: &mut dyn Socket,
    tx: &mut [u8],
    code: u16,
    etag: Option<u32>,
    close: bool,
    f: &mut dyn FnMut(&mut BufWriter<'_>) -> fmt::Result,
) -> bool {
    respond_with(sock, tx, code, etag, close, "", f)
}

/// [`respond`] with `extra` header lines (a `Set-Cookie`).
fn respond_with(
    sock: &mut dyn Socket,
    tx: &mut [u8],
    code: u16,
    etag: Option<u32>,
    close: bool,
    extra: &str,
    f: &mut dyn FnMut(&mut BufWriter<'_>) -> fmt::Result,
) -> bool {
    let (head, body) = tx.split_at_mut(HEAD);
    let mut b = BufWriter::new(body);
    let mut body_ok = f(&mut b).is_ok();
    if !body_ok {
        b.len = 0;
        body_ok = b.write_str(r#"{"error":{"code":"busy","message":"answer too long for the rack's buffer"}}"#).is_ok();
    }
    let n = b.len;
    let mut h = BufWriter::new(head);
    if !body_ok || http::write_head_with(&mut h, code, Some(n), etag, close, extra).is_err() {
        return false;
    }
    let k = h.len;
    if sock.room() < k + n {
        return false;
    }
    sock.send(&tx[..k]);
    sock.send(&tx[HEAD..HEAD + n]);
    true
}

fn error_response(sock: &mut dyn Socket, tx: &mut [u8], e: &Error, close: bool) -> bool {
    respond(sock, tx, e.code.http(), None, close, &mut |w| proto::write_error_body(e, w))
}

impl Clients for Fan<'_> {
    fn changed(&mut self, st: &State, applied: &Applied, by: u32) {
        for (i, c) in self.conns.iter_mut().enumerate() {
            if !matches!(&c.phase, Phase::Ws(ws) if ws.authed) {
                continue;
            }
            let Some(sock) = self.pool.socket(i) else { continue };
            if ws_text(sock, self.tx, &mut |w| proto::write_changed(st, applied, by, w)) {
                self.stats.changed_sent = self.stats.changed_sent.wrapping_add(1);
            } else {
                // it would miss a change: it must reconnect and refetch (API.md §3.2)
                sock.close();
                c.phase = Phase::Closing;
                self.stats.dropped_clients = self.stats.dropped_clients.wrapping_add(1);
            }
        }
    }

    fn settled(&mut self, st: &State, client: u32, id: Option<u32>, outcome: Settled<'_>) {
        for (i, c) in self.conns.iter_mut().enumerate() {
            match &c.phase {
                Phase::Wait { client: k } if *k == client => {
                    c.phase = Phase::Reply(Answer::of(outcome));
                    return;
                }
                Phase::Ws(ws) if ws.client == client => {
                    let Some(sock) = self.pool.socket(i) else { return };
                    if !ws_text(sock, self.tx, &mut |w| rack_sync::write_settled(st, id, outcome, w)) {
                        sock.close();
                        c.phase = Phase::Closing;
                        self.stats.dropped_clients = self.stats.dropped_clients.wrapping_add(1);
                    }
                    return;
                }
                _ => {}
            }
        }
    }
}

fn write_cidr<W: Write>(w: &mut W, ip: &[u8; 4], prefix: u8) -> fmt::Result {
    write!(w, "\"{}.{}.{}.{}/{}\"", ip[0], ip[1], ip[2], ip[3], prefix)
}

fn write_opt_ip<W: Write>(w: &mut W, ip: &[u8; 4]) -> fmt::Result {
    if *ip == [0; 4] {
        w.write_str("null")
    } else {
        write_ip(w, ip)
    }
}

fn write_net_config<W: Write>(w: &mut W, c: &NetConfig) -> fmt::Result {
    if c.off {
        return w.write_str("{\"mode\":\"off\",\"address\":null,\"gateway\":null,\"dns\":null}");
    }
    if c.dhcp {
        return w.write_str("{\"mode\":\"dhcp\",\"address\":null,\"gateway\":null,\"dns\":null}");
    }
    w.write_str("{\"mode\":\"static\",\"address\":")?;
    write_cidr(w, &c.ip, c.prefix)?;
    w.write_str(",\"gateway\":")?;
    write_opt_ip(w, &c.gateway)?;
    w.write_str(",\"dns\":")?;
    write_opt_ip(w, &c.dns)?;
    w.write_char('}')
}

/// The note a stored `/config/network` answer carries.
pub const NET_APPLIES: &str = "stored by the rack and in use";
/// The note a trial's answer carries.
pub const NET_TRIAL: &str = "applied in 1 s and put back in 60 s unless confirmed: POST /api/v1/config/network/confirm from the new address, or Confirm on the front panel";

fn write_trial<W: Write>(w: &mut W, t: &Option<NetTrial>, now_ms: u64) -> fmt::Result {
    match t {
        None => w.write_str("null"),
        Some(t) => {
            w.write_str("{\"setting\":")?;
            write_net_config(w, &t.want)?;
            let left = match t.applied {
                Some(_) => t.deadline.saturating_sub(now_ms),
                None => TRIAL_MS + t.apply_at.saturating_sub(now_ms),
            };
            write!(w, ",\"applied\":{},\"revert_in_s\":{}}}", t.applied.is_some(), left.div_ceil(1000))
        }
    }
}

fn write_net_info<W: Write>(w: &mut W, n: &NetInfo, hostname: &str, trial: &Option<NetTrial>, now_ms: u64) -> fmt::Result {
    w.write_str("{\"stored\":")?;
    match &n.stored {
        Some(c) => write_net_config(w, c)?,
        None => w.write_str("null")?,
    }
    w.write_str(",\"hostname\":")?;
    crate::json::write_str(w, hostname)?;
    w.write_str(",\"trial\":")?;
    write_trial(w, trial, now_ms)?;
    w.write_str(",\"in_use\":{\"mode\":")?;
    w.write_str(if n.off_now {
        "\"off\""
    } else if n.dhcp_now {
        "\"dhcp\""
    } else {
        "\"static\""
    })?;
    w.write_str(",\"address\":")?;
    if n.ip_now == [0; 4] {
        w.write_str("null")?;
    } else {
        write_cidr(w, &n.ip_now, n.prefix_now)?;
    }
    w.write_str(",\"gateway\":")?;
    write_opt_ip(w, &n.gateway_now)?;
    w.write_str(",\"dns\":")?;
    write_opt_ip(w, &n.dns_now)?;
    let m = n.mac;
    write!(
        w,
        ",\"mac\":\"{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}\",\"link_mbps\":{},\"full_duplex\":{}}}}}",
        m[0], m[1], m[2], m[3], m[4], m[5], n.mbps, n.full_duplex
    )
}

fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut b = [0u8; 4];
    let mut parts = s.split('.');
    for x in b.iter_mut() {
        let p = parts.next()?;
        if p.is_empty() || p.len() > 3 || !p.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        *x = p.parse().ok()?;
    }
    parts.next().is_none().then_some(b)
}

/// A `PUT /api/v1/config/network` body: `{"mode":"dhcp"}` or
/// `{"mode":"static","address":"a.b.c.d/len","gateway":"a.b.c.d"}` (gateway optional), with
/// `"confirm":true` (or `?confirm=1`): network settings are disruptive (C7).
pub fn parse_net_config(body: &str, confirm_query: bool) -> Result<NetConfig, Error> {
    let bad = |m| Error::new(Code::BadType, None, m);
    let mut mode: Option<heapless::String<8>> = None;
    let mut address: Option<heapless::String<24>> = None;
    let mut gateway: Option<heapless::String<16>> = None;
    let mut dns: Option<heapless::String<16>> = None;
    let mut confirm = confirm_query;
    Reader::new(body)
        .object::<8>(|k, r| {
            match k {
                "mode" => mode = Some(r.string()?),
                "address" => {
                    address = match r.value()? {
                        crate::json::Value::Str(s) => Some(heapless::String::try_from(s.as_str()).map_err(|_| crate::json::JsonError::TooLong)?),
                        _ => None,
                    }
                }
                "gateway" => {
                    gateway = match r.value()? {
                        crate::json::Value::Str(s) => Some(heapless::String::try_from(s.as_str()).map_err(|_| crate::json::JsonError::TooLong)?),
                        _ => None,
                    }
                }
                "dns" => {
                    dns = match r.value()? {
                        crate::json::Value::Str(s) => Some(heapless::String::try_from(s.as_str()).map_err(|_| crate::json::JsonError::TooLong)?),
                        _ => None,
                    }
                }
                "confirm" => confirm |= r.value()? == crate::json::Value::Bool(true),
                _ => {
                    r.skip()?;
                }
            }
            Ok(())
        })
        .map_err(|_| Error::new(Code::BadJson, None, "malformed JSON"))?;
    let c = match mode.as_deref() {
        Some("dhcp") => NetConfig::DHCP,
        Some("off") => NetConfig::OFF,
        Some("static") => {
            let a = address.ok_or(bad("a static address needs \"address\": \"a.b.c.d/len\""))?;
            let (ip, len) = a.split_once('/').ok_or(bad("\"address\" is a.b.c.d/len"))?;
            let ip = parse_ipv4(ip).ok_or(bad("\"address\" is a.b.c.d/len"))?;
            let prefix: u8 = len.parse().map_err(|_| bad("\"address\" is a.b.c.d/len"))?;
            let gateway = match gateway {
                Some(g) => parse_ipv4(&g).ok_or(bad("\"gateway\" is a.b.c.d"))?,
                None => [0; 4],
            };
            let dns = match dns {
                Some(g) if !g.is_empty() => parse_ipv4(&g).ok_or(bad("\"dns\" is a.b.c.d"))?,
                _ => [0; 4],
            };
            NetConfig { dhcp: false, ip, prefix, gateway, dns, off: false }
        }
        _ => return Err(bad("\"mode\" is \"dhcp\", \"static\" or \"off\"")),
    };
    c.valid().map_err(|m| Error::new(Code::Range, None, m))?;
    if !confirm {
        return Err(Error::new(Code::NeedsConfirm, None, "a network change can move the rack off this address: confirm"));
    }
    Ok(c)
}

fn unsupported(m: &'static str) -> Error {
    Error::new(Code::Unsupported, None, m)
}

/// Mix strips a state packet's mix meters cover (the rack's layout positions on carrier 0).
pub const MIX_STRIPS: usize = 8;

/// The mix channel meters in API order (API.md §4: per mix on air in id order, L and R or
/// mono; post-master): from the rack's per-strip codes, the strip being the mix's position on
/// carrier 0.  Empty when the rack sent none or a mix on air has no strip here (all or none:
/// a client reads them in order).
fn mix_meter_codes(st: &State, strips: Option<&[(u8, u8); MIX_STRIPS]>) -> heapless::Vec<[u8; 2], { 2 * MAX_MIXES }> {
    let mut out = heapless::Vec::new();
    let Some(strips) = strips else { return out };
    for (m, n) in meters::mix_channels(st) {
        match st.mix_placement(m) {
            Some((0, p, _)) if p < MIX_STRIPS => {
                let _ = out.push([strips[p].0, 0]);
                if n == 2 {
                    let _ = out.push([strips[p].1, 0]);
                }
            }
            _ => return heapless::Vec::new(),
        }
    }
    out
}

/// The JSON meter message / `GET /api/v1/meters` body: per input `[peak, rms]` in the level
/// code (API.md §4), and per mix channel after its master gain when the rack measures them;
/// this rack measures peaks only (`"rms":false`, rms 0).
fn write_meters_json<W: Write>(st: &State, snap: Option<&rack_sync::Snapshot>, codes: &[u8; 32], mixes: &[[u8; 2]], seq: Option<u16>, w: &mut W) -> fmt::Result {
    w.write_char('{')?;
    if let Some(s) = seq {
        write!(w, "\"op\":\"meters\",\"seq\":{s},")?;
    }
    write!(w, "\"topo\":{},\"inputs\":[", st.topo)?;
    let mut ids: heapless::Vec<u8, MAX_INPUTS> = heapless::Vec::new();
    for (k, i) in st.present_inputs().enumerate() {
        let code = snap
            .and_then(|s| rack_sync::rack_channel(&s.slots, i))
            .and_then(|ch| codes.get(ch as usize).copied())
            .unwrap_or(0);
        if k > 0 {
            w.write_char(',')?;
        }
        write!(w, "[{code},0]")?;
        let _ = ids.push(i as u8);
    }
    w.write_str("],\"input_ids\":[")?;
    for (k, i) in ids.iter().enumerate() {
        if k > 0 {
            w.write_char(',')?;
        }
        write!(w, "{i}")?;
    }
    w.write_str("],\"mixes\":[")?;
    for (k, [p, r]) in mixes.iter().enumerate() {
        if k > 0 {
            w.write_char(',')?;
        }
        write!(w, "[{p},{r}]")?;
    }
    w.write_str("],\"rms\":false,\"code\":\"round(2*(dBFS+127.5)), 0 = silence\"}")
}

/// What a request asks for, decided from its head and body.
enum Route<'a> {
    Info,
    State(&'a str),
    Meta,
    Chanplan(Option<&'a str>),
    LinkModes(Option<&'a str>),
    /// `POST /api/v1/actions/<name>`: the air actions (`apply`, `discard`, `undo`).
    Action(&'a str),
    Config,
    Meters,
    NetGet,
    NetPut,
    NetConfirm,
    SystemGet,
    SystemPut,
    AuthPut,
    Login,
    Logout,
    Firmware,
    UpdateGet,
    /// `POST /api/v1/update/confirm` (`true`) or `/cancel`.
    UpdateDecide(bool),
    Patch,
    Put(&'a str),
    Ws,
    /// A web UI file, by index; `true` = the client has it (`304`).
    File(usize, bool),
    Error(Error),
}

fn route<'a>(h: &http::Head<'a>, ui: &[Asset], etag: &str) -> Route<'a> {
    let (m, p) = (h.method, h.path);
    if let Some(rest) = p.strip_prefix("/api/v1/state") {
        if rest.is_empty() || rest.starts_with('/') {
            return match m {
                "GET" => Route::State(rest),
                "PATCH" if rest.is_empty() || rest == "/" => Route::Patch,
                "PUT" if rest.len() > 1 => Route::Put(rest),
                _ => Route::Error(Error::new(Code::BadPath, None, "method not allowed")),
            };
        }
    }
    match (m, p) {
        ("GET", "/api/v1/info") => Route::Info,
        ("GET", "/api/v1/meta") => Route::Meta,
        ("GET", "/api/v1/chanplan") => Route::Chanplan(http::query_get(h.query, "carrier")),
        ("GET", "/api/v1/link_modes") => Route::LinkModes(http::query_get(h.query, "carrier")),
        ("GET", "/api/v1/config") => Route::Config,
        ("GET", "/api/v1/meters") => Route::Meters,
        ("GET", "/api/v1/config/network") => Route::NetGet,
        ("PUT", "/api/v1/config/network") => Route::NetPut,
        ("POST", "/api/v1/config/network/confirm") => Route::NetConfirm,
        ("GET", "/api/v1/config/system") => Route::SystemGet,
        ("PUT", "/api/v1/config/system") => Route::SystemPut,
        ("PUT", "/api/v1/config/auth") => Route::AuthPut,
        ("GET", "/api/v1/firmware") => Route::Firmware,
        ("GET", "/api/v1/update") => Route::UpdateGet,
        ("POST", "/api/v1/update/confirm") => Route::UpdateDecide(true),
        ("POST", "/api/v1/update/cancel") => Route::UpdateDecide(false),
        ("GET", "/api/v1/ws") => Route::Ws,
        ("PUT", "/api/v1/config") => Route::Error(unsupported("this rack does not import a whole configuration yet")),
        ("POST", "/api/v1/firmware") => Route::Error(unsupported("firmware is updated over the rack's USB port")),
        ("GET", "/api/v1/scan") => Route::Error(unsupported("this rack's radio has no RF scan yet (/features/scan)")),
        ("POST", _) if p == auth_text(LOGIN) => Route::Login,
        ("POST", _) if p == auth_text(LOGOUT) => Route::Logout,
        ("POST", _) if p.starts_with("/api/v1/actions/") => Route::Action(&p["/api/v1/actions/".len()..]),
        (_, _) if p.starts_with("/api/") => Route::Error(Error::new(Code::BadPath, None, "no such endpoint")),
        _ if ui.is_empty() => Route::Error(Error::new(Code::BadPath, None, "this rack serves only the API (/api/v1/...); no web UI yet")),
        ("GET", _) => {
            let want = if p == "/" { "/index.html" } else { p };
            match ui.iter().position(|a| a.path == want) {
                Some(k) => {
                    let cached = h.if_none_match.is_some_and(|v| v.trim_matches('"') == etag);
                    Route::File(k, cached)
                }
                None => Route::Error(Error::new(Code::BadPath, None, "no such file")),
            }
        }
        _ => Route::Error(Error::new(Code::BadPath, None, "method not allowed")),
    }
}

impl Server {
    pub fn new(st: State) -> Self {
        Server {
            sync: Sync::new(st),
            conns: [FREE; MAX_CONNS],
            next_ws: 1,
            next_rest: REST_BASE,
            meters: [0; 32],
            mix_meters: None,
            meter_seq: 0,
            last_topo: 0,
            net: NetInfo::default(),
            net_request: None,
            net_apply: None,
            net_trial: None,
            settings: None,
            settings_request: None,
            settings_unreadable: false,
            auth_holds: [([0; 4], 0); AUTH_HOLDS],
            salts: 0,
            preset_read: None,
            preset_request: None,
            preset_wait: None,
            stats: Stats::default(),
            start: 0,
            ui: &[],
            ui_etag: "",
            ui_gate: None,
            parts: &[],
            part_versions: [const { None }; PART_VERSIONS],
            staged_update: None,
            update_decision: None,
        }
    }

    /// Serves `files` (gzipped, in RAM the platform reads freely) with `etag`; without them
    /// the server answers only the API.
    pub fn set_ui(&mut self, files: &'static [Asset], etag: &'static str) {
        self.ui = files;
        self.ui_etag = etag;
    }

    /// The files of [`Server::set_ui`] are read only inside `gate` (their heads, from the
    /// lengths, are not).
    pub fn set_ui_gate(&mut self, gate: FileGate) {
        self.ui_gate = Some(gate);
    }

    /// WebSocket clients connected now.
    pub fn ws_clients(&self) -> usize {
        self.conns.iter().filter(|c| matches!(c.phase, Phase::Ws(_))).count()
    }

    /// Connections in use now.
    pub fn active(&self) -> usize {
        self.conns.iter().filter(|c| !matches!(c.phase, Phase::Free)).count()
    }

    /// The platform accepted a connection on socket `i`.
    pub fn opened(&mut self, i: usize, now_ms: u64) {
        if i >= MAX_CONNS {
            return;
        }
        self.conns[i] = Conn { phase: Phase::Head, since: now_ms, opened: now_ms, fresh: true, ..FREE };
    }

    /// A new connection over a cap ([`MAX_PER_ADDR`], then [`MAX_ACTIVE`]) takes the place of
    /// the one that can go first ([`Server::victim`]; module comment): that one is reset, or,
    /// when it is the new one itself, the new one is answered `503`.
    fn admit(&mut self, i: usize, pool: &mut dyn Pool) {
        self.conns[i].fresh = false;
        let peer = self.conns[i].peer;
        for per_addr in [true, false] {
            let n = if per_addr { self.from(peer) } else { self.active() };
            if n <= if per_addr { MAX_PER_ADDR } else { MAX_ACTIVE } {
                continue;
            }
            let v = self.victim(per_addr.then_some(peer), i).unwrap_or(i);
            if v == i {
                self.conns[i].reject = true;
                return;
            }
            self.evict(v, pool);
        }
    }

    /// Connections in use from `peer` that are not logged in ([`Server::logged_in`]): what
    /// [`MAX_PER_ADDR`] counts (a machine running the operator's clients is not held to it).
    fn from(&self, peer: [u8; 4]) -> usize {
        // (plain loops here and in `victim`: core's iterator code instantiated for them would
        // land in the M4's code TCM, which is full; this crate's own code is in its OCRAM)
        let mut n = 0;
        for c in self.conns.iter() {
            n += (!matches!(c.phase, Phase::Free) && c.peer == peer && !self.logged_in(c)) as usize;
        }
        n
    }

    /// With a password set: the connection gave it, or the session cookie, on a request (or
    /// logged in as a WebSocket).  Such a connection is never evicted.  Without a password none
    /// is.
    fn logged_in(&self, c: &Conn) -> bool {
        let locked = self.settings.as_ref().is_some_and(|s| s.auth.is_some());
        locked && (c.authed || matches!(&c.phase, Phase::Ws(ws) if ws.authed))
    }

    /// The connection to reset for a new one (among those from `peer`, if given): never a
    /// logged-in one ([`Server::logged_in`], closing or not) nor a write waiting for the rack.
    /// Closing ones first, then from the address holding the most, an idle HTTP connection before an answer
    /// being sent before a WebSocket before the new connection `new` itself, the oldest first.
    fn victim(&self, peer: Option<[u8; 4]>, new: usize) -> Option<usize> {
        // (class: closing 0, else 1; kind: idle HTTP 0, an answer 1, a WebSocket 2)
        let rank = |c: &Conn| -> Option<(u8, u8)> {
            Some(match &c.phase {
                Phase::Free | Phase::Wait { .. } | Phase::Net { .. } | Phase::System { .. } => return None,
                _ if peer.is_some_and(|p| p != c.peer) => return None,
                // (a logged-in one's answer may still be on its way while it closes)
                _ if self.logged_in(c) => return None,
                Phase::Closing => (0, 0),
                Phase::Head => (1, 0),
                Phase::Ws(_) => (1, 2),
                _ => (1, 1),
            })
        };
        // "holding the most" counts only what could go: a logged-in operator's connections do
        // not count against its own new one
        let mut ranks = [None; MAX_CONNS];
        for k in 0..MAX_CONNS {
            ranks[k] = rank(&self.conns[k]);
        }
        let mut best: Option<(u8, usize, u8, u64, usize)> = None;
        for k in 0..MAX_CONNS {
            let Some((class, mut kind)) = ranks[k] else { continue };
            if k == new || self.conns[k].fresh {
                // (not idle: it has not had the time to send its request yet)
                kind = 3;
            }
            let mut held = 0;
            for j in 0..MAX_CONNS {
                held += (ranks[j].is_some() && self.conns[j].peer == self.conns[k].peer) as usize;
            }
            let key = (class, usize::MAX - held, kind, self.conns[k].since, k);
            if best.is_none_or(|b| key < b) {
                best = Some(key);
            }
        }
        best.map(|b| b.4)
    }

    /// Resets connection `k` and frees it.
    fn evict(&mut self, k: usize, pool: &mut dyn Pool) {
        self.reset(k, pool);
        self.stats.evicted = self.stats.evicted.wrapping_add(1);
    }

    fn reset(&mut self, k: usize, pool: &mut dyn Pool) {
        if let Some(s) = pool.socket(k) {
            s.abort();
        }
        self.closed(k);
    }

    /// Connection `i`'s receive buffer (`cap` bytes) holds `n` of an incomplete request or
    /// frame that cannot complete: the buffer is full, or nearly full with nothing more for
    /// [`RX_STALL_MS`] ([`RX_MARGIN`]).
    fn stuck(&mut self, i: usize, n: usize, now_ms: u64, cap: usize) -> bool {
        let c = &mut self.conns[i];
        if n as u16 != c.rx_seen {
            c.rx_seen = n as u16;
            c.rx_at = now_ms;
        }
        n >= cap || (n + RX_MARGIN >= cap && now_ms.saturating_sub(c.rx_at) >= RX_STALL_MS)
    }

    /// Answers `code` with `e` and closes; reset when even the answer does not fit.
    fn refuse(&mut self, i: usize, code: u16, e: &Error, pool: &mut dyn Pool, tx: &mut [u8]) {
        let fits = pool.socket(i).is_some_and(|s| respond(s, tx, code, None, true, &mut |w| proto::write_error_body(e, w)));
        if fits {
            self.close_now(i, pool);
        } else {
            self.reset(i, pool);
        }
    }

    /// A deadline passed on connection `i`: closed (reset if it was closing already).
    fn expire(&mut self, i: usize, now_ms: u64, pool: &mut dyn Pool) {
        self.stats.timed_out = self.stats.timed_out.wrapping_add(1);
        if matches!(self.conns[i].phase, Phase::Closing) {
            if let Some(s) = pool.socket(i) {
                s.abort();
            }
            self.closed(i);
        } else {
            self.close_now(i, pool);
            self.conns[i].closing_from = now_ms.max(1);
        }
    }

    /// Socket `i`'s connection is gone (closed, reset, timed out).
    pub fn closed(&mut self, i: usize) {
        let Some(c) = self.conns.get_mut(i) else { return };
        match &c.phase {
            Phase::Ws(ws) => self.sync.forget_client(ws.client),
            Phase::Wait { client } => self.sync.forget_client(*client),
            _ => {}
        }
        *c = FREE;
    }

    /// Whether socket `i` has a connection the server is using.
    pub fn in_use(&self, i: usize) -> bool {
        self.conns.get(i).is_some_and(|c| !matches!(c.phase, Phase::Free))
    }

    /// The rack's mix meters (per strip, level codes after the master gain), or `None` when
    /// it does not measure mixes; read with the next [`Server::observe`].
    pub fn observe_mix_meters(&mut self, strips: Option<[(u8, u8); MIX_STRIPS]>) {
        self.mix_meters = strips;
    }

    /// The rack published: the applied state and the input meters.
    pub fn observe(&mut self, snap: rack_sync::Snapshot, meters: Option<&[u8; 32]>, pool: &mut dyn Pool, bufs: &mut Bufs<'_>) {
        if let Some(m) = meters {
            self.meters = *m;
        }
        let mut fan = Fan { conns: &mut self.conns, pool: &mut *pool, tx: &mut *bufs.tx, stats: &mut self.stats };
        self.sync.observe(snap, &mut fan);
        if self.sync.st.topo != self.last_topo {
            self.last_topo = self.sync.st.topo;
            let topo = self.sync.st.topo;
            for (i, c) in self.conns.iter_mut().enumerate() {
                if let (Phase::Ws(Ws { authed: true, .. }), Some(sock)) = (&c.phase, pool.socket(i)) {
                    if !ws_text(sock, bufs.tx, &mut |w| write!(w, "{{\"op\":\"topology\",\"topo\":{topo}}}")) {
                        sock.close();
                        c.phase = Phase::Closing;
                    }
                }
            }
        }
    }

    /// Deadlines (a trial network setting's too).
    pub fn tick(&mut self, now_ms: u64, pool: &mut dyn Pool, bufs: &mut Bufs<'_>) {
        let mut fan = Fan { conns: &mut self.conns, pool, tx: &mut *bufs.tx, stats: &mut self.stats };
        self.sync.tick(now_ms, &mut fan);
        if let Some(mut t) = self.net_trial {
            match t.applied {
                None if now_ms >= t.apply_at => {
                    self.net_apply = Some(t.want);
                    t.applied = Some(now_ms);
                    t.deadline = now_ms + TRIAL_MS;
                    self.net_trial = Some(t);
                }
                Some(_) if now_ms >= t.deadline => {
                    self.net_apply = Some(t.back);
                    self.net_trial = None;
                }
                _ => {}
            }
        }
        if self.preset_wait.is_some_and(|w| now_ms.saturating_sub(w.since) > NET_WAIT_MS) {
            let e = Error::new(Code::NotApplied, None, "the rack did not keep the preset in time");
            self.preset_refused(&e, pool, bufs);
        }
    }

    /// The transport refused `r` outright (the rack's checks): settles what sent it.
    pub fn refused(&mut self, r: &rack_sync::RackRequest, e: &Error, pool: &mut dyn Pool, bufs: &mut Bufs<'_>) {
        let mut fan = Fan { conns: &mut self.conns, pool, tx: bufs.tx, stats: &mut self.stats };
        self.sync.refused(r, e, &mut fan);
    }

    /// The network as the platform has it now.  A stored setting that changed reaches every
    /// client as a `changed` of `/system/network/*` (and the waiting `PUT`s are answered).
    pub fn set_net(&mut self, n: NetInfo, pool: &mut dyn Pool, bufs: &mut Bufs<'_>) {
        let st = &mut self.sync.st.system;
        st.ip_now = n.ip_now;
        st.mac = n.mac;
        st.link = match (n.mbps, n.full_duplex) {
            (100, true) => LinkSpeed::Full100,
            (100, false) => LinkSpeed::Half100,
            (10, true) => LinkSpeed::Full10,
            (10, false) => LinkSpeed::Half10,
            _ => LinkSpeed::Down,
        };
        let mut a = Applied::default();
        if let Some(c) = n.stored {
            let mask = if c.dhcp || c.prefix == 0 { [0; 4] } else { (u32::MAX << (32 - c.prefix as u32)).to_be_bytes() };
            let leaf = |f| Leaf { node: Node::Network, field: f };
            if st.net_enabled == c.off {
                st.net_enabled = !c.off;
                a.push(leaf(tree::Field::Enabled));
            }
            if st.dhcp != c.dhcp {
                st.dhcp = c.dhcp;
                a.push(leaf(tree::Field::Dhcp));
            }
            if st.dns != c.dns {
                st.dns = c.dns;
                a.push(leaf(tree::Field::Dns));
            }
            if !c.dhcp {
                if st.ip != c.ip {
                    st.ip = c.ip;
                    a.push(leaf(tree::Field::Ip));
                }
                if st.netmask != mask {
                    st.netmask = mask;
                    a.push(leaf(tree::Field::Netmask));
                }
                if st.gateway != c.gateway {
                    st.gateway = c.gateway;
                    a.push(leaf(tree::Field::Gateway));
                }
            }
        }
        self.net = n;
        if !a.is_empty() && self.sync.ready() {
            self.sync.st.rev = self.sync.st.rev.wrapping_add(1);
            let mut fan = Fan { conns: &mut self.conns, pool, tx: bufs.tx, stats: &mut self.stats };
            fan.changed(&self.sync.st, &a, rack_sync::RACK);
        }
    }

    /// The rack refused to store the network setting: the waiting `PUT`s get `e`.
    pub fn net_refused(&mut self, e: &Error) {
        for c in self.conns.iter_mut() {
            if matches!(c.phase, Phase::Net { .. }) {
                c.phase = Phase::Reply(Answer::Failed(e.clone()));
            }
        }
    }

    /// Presets on this rack: `read` fills a kept preset's record (false: none there).  The
    /// platform then passes [`Server::take_preset_request`]s to its store and reports what it
    /// keeps through [`Server::set_preset`] (at boot too) and [`Server::preset_refused`].
    pub fn set_preset_reader(&mut self, read: fn(u8, &mut [u8; crate::preset::RECORD_BYTES]) -> bool) {
        self.preset_read = Some(read);
        self.sync.st.features.presets = true;
    }

    /// A preset to keep (`Some(record)`) or delete, for the platform's store (once).
    pub fn take_preset_request(&mut self) -> Option<(u8, Option<[u8; crate::preset::RECORD_BYTES]>)> {
        self.preset_request.take()
    }

    /// Preset `slot` as the rack keeps it now (`None`: none): `/presets` follows, every client
    /// hears it, and a store or delete waiting for it settles.
    #[cfg_attr(target_os = "none", link_section = ".text.osrf_tcm.preset_set")]
    pub fn set_preset(&mut self, slot: u8, p: Option<&crate::preset::Preset>, pool: &mut dyn Pool, bufs: &mut Bufs<'_>) {
        let have = self.sync.st.presets.iter().find(|x| x.id == slot).cloned();
        let want = p.map(|p| p.info(slot));
        if have != want {
            let a = crate::preset::set_info(&mut self.sync.st, slot, p);
            let mut fan = Fan { conns: &mut self.conns, pool, tx: bufs.tx, stats: &mut self.stats };
            fan.changed(&self.sync.st, &a, rack_sync::RACK);
        }
        if let Some(w) = self.preset_wait.filter(|w| w.slot == slot && w.store == p.is_some()) {
            self.preset_wait = None;
            let mut fan = Fan { conns: &mut self.conns, pool, tx: bufs.tx, stats: &mut self.stats };
            fan.settled(&self.sync.st, w.client, w.id, Settled::Applied(&Applied::default()));
        }
    }

    /// The rack refused the preset request (or did not keep it in time).
    pub fn preset_refused(&mut self, e: &Error, pool: &mut dyn Pool, bufs: &mut Bufs<'_>) {
        if let Some(w) = self.preset_wait.take() {
            let mut fan = Fan { conns: &mut self.conns, pool, tx: bufs.tx, stats: &mut self.stats };
            fan.settled(&self.sync.st, w.client, w.id, Settled::Failed(e));
        }
    }

    /// A preset action (`crate::preset::action`); `None` for another action.  In the M4's code
    /// TCM, as `crate::preset`'s functions.
    #[cfg_attr(target_os = "none", link_section = ".text.osrf_tcm.preset_server")]
    fn preset_action(&mut self, client: u32, id: Option<u32>, name: &str, args: &str, now_ms: u64, pool: &mut dyn Pool, bufs: &mut Bufs<'_>) -> Option<Result<Submitted, Error>> {
        let read = self.preset_read?;
        let mut load = |slot: u8| {
            let mut b = [0u8; crate::preset::RECORD_BYTES];
            read(slot, &mut b).then(|| crate::preset::Preset::decode(&b)).flatten()
        };
        let op = match crate::preset::action(&mut self.sync.st, name, args, &mut load)? {
            Ok(op) => op,
            Err(e) => return Some(Err(e)),
        };
        if self.sync.applying() && matches!(op, crate::preset::Op::Staged(_)) {
            return Some(Err(Error::new(Code::Busy, None, "an apply is under way")));
        }
        Some(match op {
            crate::preset::Op::Staged(a) => {
                let mut fan = Fan { conns: &mut self.conns, pool, tx: bufs.tx, stats: &mut self.stats };
                fan.changed(&self.sync.st, &a, client);
                Ok(Submitted::Done(a))
            }
            _ if self.preset_wait.is_some() || self.preset_request.is_some() => Err(Error::new(Code::Busy, None, "another preset is being stored; retry")),
            crate::preset::Op::Store { slot, preset } => {
                self.preset_request = Some((slot, Some(preset.encode())));
                self.preset_wait = Some(PresetWait { client, id, slot, store: true, since: now_ms });
                Ok(Submitted::Pending)
            }
            crate::preset::Op::Delete { slot } => {
                self.preset_request = Some((slot, None));
                self.preset_wait = Some(PresetWait { client, id, slot, store: false, since: now_ms });
                Ok(Submitted::Pending)
            }
        })
    }

    /// A network setting a client asked for, for the platform to store (once).
    pub fn take_net_request(&mut self) -> Option<NetConfig> {
        self.net_request.take()
    }

    /// A network setting for the platform to use now, without storing it (once): a change that
    /// keeps the clients' address, a trial, a trial put back.
    pub fn take_net_apply(&mut self) -> Option<NetConfig> {
        self.net_apply.take()
    }

    /// The trial network setting waiting for its confirmation (the front panel shows it).
    pub fn net_trial(&self) -> Option<NetTrial> {
        self.net_trial
    }

    /// The front panel confirms the trial setting in use: it is stored.  `false`: no trial in use.
    pub fn confirm_net_trial(&mut self) -> bool {
        match self.net_trial {
            Some(t) if t.applied.is_some() => {
                self.net_trial = None;
                self.net_request = Some(t.want);
                true
            }
            _ => false,
        }
    }

    /// A network setting from the front panel, under the rule a client's `PUT` has: one that
    /// keeps the clients' address is stored and used at once (`Ok(false)`); one that moves it
    /// (another address, DHCP from static, off, on again from off) is a trial (`Ok(true)`), put
    /// back after [`TRIAL_MS`] unless the panel confirms it ([`Server::confirm_net_trial`]) or a
    /// client does from the new address.  Refused while another trial waits.
    pub fn panel_net(&mut self, c: NetConfig, now_ms: u64) -> Result<bool, Error> {
        if self.net_trial.is_some() {
            return Err(Error::new(Code::Conflict, None, "a network change is waiting for its confirmation"));
        }
        c.valid().map_err(|m| Error::new(Code::Range, None, m))?;
        if self.keeps_address(&c) {
            self.net_request = Some(c);
            self.net_apply = Some(c);
            return Ok(false);
        }
        let back = self.net.stored.unwrap_or(NetConfig::DHCP);
        self.net_trial = Some(NetTrial { want: c, back, apply_at: now_ms + TRIAL_DELAY_MS, applied: None, deadline: 0 });
        Ok(true)
    }

    /// The front panel puts the trial setting back now.  `false`: no trial waits.
    pub fn revert_net_trial(&mut self) -> bool {
        match self.net_trial.take() {
            Some(t) => {
                if t.applied.is_some() {
                    self.net_apply = Some(t.back);
                }
                true
            }
            None => false,
        }
    }

    /// Whether `c` keeps the address clients reach the rack on now.
    fn keeps_address(&self, c: &NetConfig) -> bool {
        let n = &self.net;
        !c.off && !n.off_now && ((c.dhcp && n.dhcp_now) || (!c.dhcp && c.ip == n.ip_now && c.prefix == n.prefix_now))
    }

    /// The system settings as the rack keeps them (at boot too): `/system/name`, `hostname`,
    /// `auth` and `panel` follow, every client hears them, and a `PUT` waiting for them is
    /// answered.  A new password ends every WebSocket client's login.
    pub fn set_settings(&mut self, s: crate::settings::Settings, pool: &mut dyn Pool, bufs: &mut Bufs<'_>) {
        use tree::Field as F;
        let st = &mut self.sync.st.system;
        let mut a = Applied::default();
        let leaf = |node, field| Leaf { node, field };
        if st.name != s.name {
            st.name = s.name.clone();
            a.push(leaf(Node::System, F::Name));
        }
        let host = crate::short(&s.hostname());
        if st.hostname != host {
            st.hostname = host;
            a.push(leaf(Node::Network, F::Hostname));
        }
        if st.auth != s.auth.is_some() {
            st.auth = s.auth.is_some();
            a.push(leaf(Node::Auth, F::Enabled));
        }
        for (f, moved) in [
            (F::Brightness, st.panel.brightness != s.panel.brightness),
            (F::TimeoutS, st.panel.timeout_s != s.panel.timeout_s),
            (F::Lock, st.panel.lock != s.panel.lock),
        ] {
            if moved {
                a.push(leaf(Node::Panel, f));
            }
        }
        st.panel = s.panel;
        let ended = self.settings.as_ref().map(|o| o.auth) != Some(s.auth);
        let open = s.auth.is_none();
        self.settings = Some(s);
        self.settings_unreadable = false;
        if !a.is_empty() && self.sync.ready() {
            self.sync.st.rev = self.sync.st.rev.wrapping_add(1);
            let mut fan = Fan { conns: &mut self.conns, pool, tx: bufs.tx, stats: &mut self.stats };
            fan.changed(&self.sync.st, &a, rack_sync::RACK);
        }
        // (after the change went out to the clients that were logged in) a new password ends
        // every WebSocket login: closed (they reconnect and log in again); none opens them all
        if ended {
            for (i, c) in self.conns.iter_mut().enumerate() {
                c.authed = false;
                if let Phase::Ws(ws) = &mut c.phase {
                    ws.authed = open;
                    if !open {
                        if let Some(sock) = pool.socket(i) {
                            sock.close();
                        }
                        c.phase = Phase::Closing;
                    }
                }
            }
        }
    }

    /// The rack keeps a system record this firmware cannot read (another version's, or damaged;
    /// [`crate::settings::Settings::decode_stored`]): whether it holds a password is unknown,
    /// so every request is refused ([`Server::authorize`]) until a readable one is reported
    /// ([`Server::set_settings`]), and every WebSocket client's login ends.
    pub fn set_settings_unreadable(&mut self) {
        self.settings = None;
        self.settings_unreadable = true;
        // shown as password-protected (writes are refused); the panel's reset ends it
        self.sync.st.system.auth = true;
        for c in self.conns.iter_mut() {
            if let Phase::Ws(ws) = &mut c.phase {
                // (closed AUTH_WAIT_MS after its upgrade unless it logs in)
                ws.authed = false;
            }
        }
    }

    /// Whether the rack keeps a system record this firmware cannot read.
    pub fn settings_unreadable(&self) -> bool {
        self.settings_unreadable
    }

    /// The front panel's "reset system settings" (physical access, asked twice there): the
    /// default system record (no password, the default name, panel defaults) for the platform to
    /// keep, and DHCP stored and used now.  Works while the settings are unreadable (what it is
    /// for) or known; a network trial waiting is dropped (DHCP replaces it, not its put-back).
    /// The audio settings are not touched.  `false` before the rack has reported its settings
    /// at all (booting).
    pub fn panel_reset_system(&mut self) -> bool {
        if self.settings.is_none() && !self.settings_unreadable {
            return false;
        }
        self.settings_request = Some(crate::settings::Settings::default().encode());
        self.net_trial = None;
        self.net_request = Some(NetConfig::DHCP);
        self.net_apply = Some(NetConfig::DHCP);
        true
    }

    /// Why a write cannot go ahead while the settings are not known.
    fn settings_unknown(&self) -> Error {
        if self.settings_unreadable {
            Error::new(
                Code::Unauthorized,
                None,
                "the rack's stored system settings could not be read (written by other firmware?), so its password is unknown: changes are refused",
            )
        } else {
            Error::new(Code::Busy, None, "the rack has not reported its settings yet; retry")
        }
    }

    /// The system settings as the rack keeps them (`None` until the platform reports them).
    pub fn settings(&self) -> Option<&crate::settings::Settings> {
        self.settings.as_ref()
    }

    /// A settings record for the platform to keep (once).
    pub fn take_settings_request(&mut self) -> Option<[u8; crate::settings::RECORD_BYTES]> {
        self.settings_request.take()
    }

    /// Settings from the front panel (no password needed there): kept like a client's.
    pub fn request_settings(&mut self, s: &crate::settings::Settings) {
        self.settings_request = Some(s.encode());
    }

    /// The rack refused to keep the settings record: the waiting `PUT`s get `e`.
    pub fn settings_refused(&mut self, e: &Error) {
        for c in self.conns.iter_mut() {
            if matches!(c.phase, Phase::System { .. }) {
                c.phase = Phase::Reply(Answer::Failed(e.clone()));
            }
        }
    }

    /// The parts `GET /api/v1/firmware` lists after the rack's own image.
    pub fn set_parts(&mut self, parts: &'static [Part]) {
        self.parts = parts;
    }

    /// Part `i` (of [`Server::set_parts`]'s) reports `version` and `build` now (`None`: it
    /// reports none; the part's static `version` is shown).
    pub fn set_part_version(&mut self, i: usize, v: Option<(&str, &str)>) {
        if let Some(slot) = self.part_versions.get_mut(i) {
            *slot = v.map(|(v, b)| (heapless::String::try_from(v).unwrap_or_default(), heapless::String::try_from(b).unwrap_or_default()));
        }
    }

    /// The staged update the platform has waiting for its confirmation, if any (each pass; a
    /// decision for an offer that is gone is dropped).
    pub fn set_staged_update(&mut self, u: Option<StagedUpdate>) {
        if self.update_decision.is_some_and(|(id, _)| u.is_none_or(|u| u.id != id)) {
            self.update_decision = None;
        }
        self.staged_update = u;
    }

    /// What `GET /api/v1/update` shows.
    pub fn staged_update(&self) -> Option<StagedUpdate> {
        self.staged_update
    }

    /// A client's decision on the staged update, for the platform: (its id, `true` confirm).
    pub fn take_update_decision(&mut self) -> Option<(u32, bool)> {
        self.update_decision.take()
    }

    /// A `POST /api/v1/update/confirm|cancel` (already authorized): `id` (a query) must name the
    /// update waiting when given.
    fn decide_update(&mut self, confirm: bool, id: Option<&str>, confirmed: bool) -> Result<StagedUpdate, Error> {
        let Some(u) = self.staged_update else {
            return Err(Error::new(Code::Conflict, None, "no update waiting"));
        };
        if u.installing {
            return Err(Error::new(Code::Conflict, None, "update already confirmed"));
        }
        if let Some(want) = id {
            if want.parse::<u32>().ok() != Some(u.id) {
                return Err(Error::new(Code::Conflict, None, "another update is waiting (id)"));
            }
        }
        if confirm && !confirmed {
            return Err(Error::new(Code::NeedsConfirm, None, "stops the audio: add ?confirm=1"));
        }
        self.update_decision = Some((u.id, confirm));
        Ok(u)
    }

    /// Whether a request may go ahead: the settings are known, and no password is set or `given`
    /// is it.  A wrong password holds every password from `peer` off for [`AUTH_HOLD_MS`].
    fn authorize(&mut self, given: Option<&str>, now_ms: u64, peer: Option<[u8; 4]>) -> Result<(), Error> {
        // fail closed: from boot until the rack reports its settings, or when it cannot read them
        let Some(settings) = self.settings.as_ref() else { return Err(self.settings_unknown()) };
        let Some(secret) = settings.auth else { return Ok(()) };
        let Some(p) = given else {
            return Err(Error::new(Code::Unauthorized, None, "this rack's API needs its password"));
        };
        // unknown addresses share 0.0.0.0's hold
        let peer = peer.unwrap_or([0; 4]);
        if self.auth_holds.iter().any(|(ip, until)| *ip == peer && now_ms < *until) {
            return Err(Error::new(Code::Unauthorized, None, "wrong password; wait a second before the next try"));
        }
        if secret.matches(p) {
            Ok(())
        } else {
            // this address's slot, else a free (ended) one, else the hold that ends first
            let k = self
                .auth_holds
                .iter()
                .position(|(ip, until)| *ip == peer && *until != 0)
                .or_else(|| self.auth_holds.iter().position(|(_, until)| *until <= now_ms))
                .unwrap_or_else(|| (0..AUTH_HOLDS).min_by_key(|k| self.auth_holds[*k].1).unwrap_or(0));
            self.auth_holds[k] = (peer, now_ms + AUTH_HOLD_MS);
            Err(Error::new(Code::Unauthorized, None, "wrong password"))
        }
    }

    /// A `PUT /api/v1/config/auth`: the settings with the new password (or none), when the
    /// current one (if any) is given.
    fn auth_change(&mut self, body: &str, now_ms: u64, peer: Option<[u8; 4]>) -> Result<crate::settings::Settings, Error> {
        use crate::settings as s;
        let (new, current) = s::parse_auth(body).map_err(|m| Error::new(Code::BadType, None, m))?;
        let cur = self.settings.clone().ok_or_else(|| self.settings_unknown())?;
        if cur.auth.is_some() {
            if current.is_none() {
                return Err(Error::new(Code::Unauthorized, None, "changing or clearing the password needs the current one (\"current\")"));
            }
            self.authorize(current.as_deref(), now_ms, peer)?;
        }
        let mut next = cur;
        next.auth = match new {
            None => None,
            Some(p) => {
                s::password_valid(&p).map_err(|m| Error::new(Code::Range, None, m))?;
                self.salts = self.salts.wrapping_add(1);
                let salt = s::salt(&[&self.net.mac, &now_ms.to_le_bytes(), &self.salts.to_le_bytes(), &self.stats.requests.to_le_bytes()]);
                Some(s::Secret::new(salt, &p))
            }
        };
        Ok(next)
    }

    /// One pass over every connection (module comment): `budget` bytes of output in all, at
    /// most; returns what was written.
    pub fn poll(&mut self, now_ms: u64, pool: &mut dyn Pool, bufs: &mut Bufs<'_>, budget: usize) -> usize {
        let mut written = 0;
        let n = MAX_CONNS;
        // the new connections' addresses first, so that each admission counts them all
        for i in 0..n {
            if self.conns[i].fresh {
                self.conns[i].peer = pool.socket(i).and_then(|s| s.peer()).unwrap_or([0; 4]);
            }
        }
        for i in 0..n {
            if self.conns[i].fresh {
                self.admit(i, pool);
            }
        }
        for k in 0..n {
            let i = (self.start + k) % n;
            if written >= budget {
                break;
            }
            written += self.poll_conn(i, now_ms, pool, bufs);
        }
        self.start = (self.start + 1) % n;
        written += self.meters_due(now_ms, pool, bufs);
        written
    }

    fn meters_due(&mut self, now_ms: u64, pool: &mut dyn Pool, bufs: &mut Bufs<'_>) -> usize {
        let mut written = 0;
        let mut frame: Option<(usize, [u8; meters::MAX_FRAME])> = None;
        let mut seq = self.meter_seq;
        for i in 0..MAX_CONNS {
            let Phase::Ws(ws) = &mut self.conns[i].phase else { continue };
            if !ws.authed || ws.meter_ms == 0 || now_ms < ws.next_meter {
                continue;
            }
            ws.next_meter = now_ms + ws.meter_ms as u64;
            let binary = ws.binary;
            let Some(sock) = pool.socket(i) else { continue };
            let st = &self.sync.st;
            let snap = self.sync.snapshot();
            if frame.is_none() {
                seq = seq.wrapping_add(1);
                let mut ins: heapless::Vec<[u8; 2], MAX_INPUTS> = heapless::Vec::new();
                for id in st.present_inputs() {
                    let code = snap
                        .and_then(|s| rack_sync::rack_channel(&s.slots, id))
                        .and_then(|ch| self.meters.get(ch as usize).copied())
                        .unwrap_or(0);
                    let _ = ins.push([code, 0]);
                }
                let mixes = mix_meter_codes(st, self.mix_meters.as_ref());
                let mut f = [0u8; meters::MAX_FRAME];
                let len = meters::encode(seq, st.topo, &ins, &mixes, &mut f).unwrap_or(0);
                // flags bit 0: RMS not measured by this rack (the rms bytes are 0)
                if len > meters::HEADER {
                    f[9] = 1;
                }
                frame = Some((len, f));
            }
            // meters are droppable: a client with no room skips a frame
            let sent = if binary {
                let (len, f) = frame.as_ref().map(|(l, f)| (*l, f)).unwrap();
                ws_binary(sock, &f[..len]).then_some(len)
            } else {
                let codes = self.meters;
                let mixes = mix_meter_codes(st, self.mix_meters.as_ref());
                let mut n = 0;
                ws_text(sock, bufs.tx, &mut |w| {
                    let r = write_meters_json(st, snap, &codes, &mixes, Some(seq), w);
                    n = w.len;
                    r
                })
                .then_some(n)
            };
            if let Some(n) = sent {
                written += n;
                self.stats.meter_frames = self.stats.meter_frames.wrapping_add(1);
            }
        }
        self.meter_seq = seq;
        written
    }

    fn poll_conn(&mut self, i: usize, now_ms: u64, pool: &mut dyn Pool, bufs: &mut Bufs<'_>) -> usize {
        let phase = self.conns[i].phase.clone();
        match phase {
            Phase::Free => 0,
            Phase::Closing => {
                let c = &mut self.conns[i];
                if c.closing_from == 0 {
                    c.closing_from = now_ms.max(1);
                } else if now_ms.saturating_sub(c.closing_from) > CLOSE_MS {
                    self.expire(i, now_ms, pool);
                }
                0
            }
            Phase::Head => self.poll_head(i, now_ms, pool, bufs),
            Phase::Wait { .. } => {
                let c = &mut self.conns[i];
                if now_ms.saturating_sub(c.since) > WAIT_MS {
                    if let Phase::Wait { client } = c.phase {
                        self.sync.forget_client(client);
                    }
                    c.phase = Phase::Reply(Answer::Failed(Error::new(Code::NotApplied, None, "no answer from the rack")));
                }
                0
            }
            Phase::Net { want } => {
                let stored = self.net.stored == Some(want);
                let late = now_ms.saturating_sub(self.conns[i].since) > NET_WAIT_MS;
                if !stored && !late {
                    return 0;
                }
                let Some(sock) = pool.socket(i) else { return 0 };
                let close = self.conns[i].close_after;
                let ok = if stored {
                    respond(sock, bufs.tx, 200, None, close, &mut |w| {
                        w.write_str("{\"ok\":true,\"stored\":")?;
                        write_net_config(w, &want)?;
                        write!(w, ",\"trial\":null,\"note\":\"{NET_APPLIES}\"}}")
                    })
                } else {
                    error_response(sock, bufs.tx, &Error::new(Code::NotApplied, None, "the rack did not store the network setting in time"), close)
                };
                if ok {
                    self.finish(i, now_ms, pool);
                } else if now_ms.saturating_sub(self.conns[i].since) > NET_WAIT_MS + SEND_MS {
                    self.expire(i, now_ms, pool);
                }
                0
            }
            Phase::System { want } => {
                let kept = self.settings.as_ref().is_some_and(|s| s.encode() == want);
                let late = now_ms.saturating_sub(self.conns[i].since) > NET_WAIT_MS;
                if !kept && !late {
                    return 0;
                }
                let st = &self.sync.st;
                let Some(sock) = pool.socket(i) else { return 0 };
                let close = self.conns[i].close_after;
                let ok = if kept {
                    respond(sock, bufs.tx, 200, None, close, &mut |w| {
                        w.write_str("{\"ok\":true,\"system\":")?;
                        write_system(w, st)?;
                        w.write_char('}')
                    })
                } else {
                    error_response(sock, bufs.tx, &Error::new(Code::NotApplied, None, "the rack did not keep the settings in time"), close)
                };
                if ok {
                    self.finish(i, now_ms, pool);
                } else if now_ms.saturating_sub(self.conns[i].since) > NET_WAIT_MS + SEND_MS {
                    self.expire(i, now_ms, pool);
                }
                0
            }
            Phase::Reply(answer) => {
                let st = &self.sync.st;
                let Some(sock) = pool.socket(i) else { return 0 };
                let close = self.conns[i].close_after;
                let ok = match &answer {
                    Answer::Failed(e) => error_response(sock, bufs.tx, e, close),
                    a => respond(sock, bufs.tx, 200, None, close, &mut |w| rack_sync::write_settled(st, None, a.settled(), w)),
                };
                if ok {
                    self.finish(i, now_ms, pool);
                } else if now_ms.saturating_sub(self.conns[i].since) > WAIT_MS + SEND_MS {
                    self.expire(i, now_ms, pool);
                }
                0
            }
            Phase::Stream(body) => self.poll_stream(i, body, now_ms, pool, bufs),
            Phase::File { file, off } => self.poll_file(i, file, off, now_ms, pool, bufs.tx.len()),
            Phase::Ws(ws) => self.poll_ws(i, ws, now_ms, pool, bufs),
        }
    }

    /// A response is out: the next request, or close.
    fn finish(&mut self, i: usize, now_ms: u64, pool: &mut dyn Pool) {
        let c = &mut self.conns[i];
        if c.close_after {
            if let Some(s) = pool.socket(i) {
                s.close();
            }
            c.phase = Phase::Closing;
        } else {
            c.phase = Phase::Head;
            c.since = now_ms;
        }
    }

    fn close_now(&mut self, i: usize, pool: &mut dyn Pool) {
        if let Some(s) = pool.socket(i) {
            s.close();
        }
        if let Phase::Wait { client } = self.conns[i].phase {
            self.sync.forget_client(client);
        }
        self.conns[i].phase = Phase::Closing;
    }

    fn poll_head(&mut self, i: usize, now_ms: u64, pool: &mut dyn Pool, bufs: &mut Bufs<'_>) -> usize {
        let Some(sock) = pool.socket(i) else { return 0 };
        if self.conns[i].reject {
            self.stats.refused_503 = self.stats.refused_503.wrapping_add(1);
            let e = Error::new(Code::Busy, None, "too many connections to the rack; retry later");
            if error_response(sock, bufs.tx, &e, true) {
                self.close_now(i, pool);
            }
            return 0;
        }
        // the whole request within IDLE_MS of the last answer (an answer not taken holds the
        // next one back: the same limit)
        let late = now_ms.saturating_sub(self.conns[i].since) > IDLE_MS;
        // answers need room: wait for it before taking the request
        if sock.room() < STREAM_ROOM {
            if late {
                self.expire(i, now_ms, pool);
            }
            return 0;
        }
        let n = sock.peek(bufs.rx);
        let peer = sock.peer();
        let parsed = http::parse_head(&bufs.rx[..n]);
        let head = match parsed {
            Ok(Some(h)) => h,
            Ok(None) => {
                if self.stuck(i, n, now_ms, bufs.rx.len()) {
                    let e = Error::new(Code::BadJson, None, "request head too long");
                    self.refuse(i, 431, &e, pool, bufs.tx);
                } else if late {
                    self.expire(i, now_ms, pool);
                } else if sock.peer_closed() {
                    self.close_now(i, pool);
                }
                return 0;
            }
            Err(http::HeadError::TooLarge) => {
                let _ = respond(sock, bufs.tx, 413, None, true, &mut |w| {
                    w.write_str(r#"{"error":{"code":"bad_json","message":"request too large for the rack"}}"#)
                });
                self.close_now(i, pool);
                return 0;
            }
            Err(_) => {
                let e = Error::new(Code::BadJson, None, "malformed HTTP request");
                let _ = error_response(sock, bufs.tx, &e, true);
                self.close_now(i, pool);
                return 0;
            }
        };
        // checked: a client's Content-Length (http::parse_head bounds it too)
        let total = head.len.checked_add(head.content_length).filter(|t| *t <= bufs.rx.len());
        let Some(total) = total else {
            let _ = respond(sock, bufs.tx, 413, None, true, &mut |w| {
                w.write_str(r#"{"error":{"code":"bad_json","message":"request too large for the rack"}}"#)
            });
            self.close_now(i, pool);
            return 0;
        };
        if n < total {
            if self.stuck(i, n, now_ms, bufs.rx.len()) {
                let e = Error::new(Code::BadJson, None, core::str::from_utf8(&TOO_LARGE).unwrap_or(""));
                self.refuse(i, 413, &e, pool, bufs.tx);
            } else if late {
                self.expire(i, now_ms, pool);
            } else if sock.peer_closed() {
                self.close_now(i, pool);
            }
            return 0;
        }
        sock.consume(total);
        self.conns[i].rx_seen = 0;
        self.stats.requests = self.stats.requests.wrapping_add(1);
        self.conns[i].close_after = head.close;
        // copy what is needed out of rx before the request is acted on
        let close = head.close;
        let query_confirm = http::query_flag(head.query, "confirm");
        // (an id too long to be one is kept as one that matches nothing)
        let query_id: Option<heapless::String<12>> =
            http::query_get(head.query, "id").map(|v| heapless::String::try_from(v).unwrap_or_else(|_| heapless::String::try_from("?").unwrap()));
        let query_id = query_id.as_deref();
        let no_sends = http::query_get(head.query, "sends") == Some("0");
        let ws_key: Option<heapless::String<64>> = head.ws_key.and_then(|k| heapless::String::try_from(k).ok());
        let upgrade = head.upgrade;
        let hlen = head.len;
        let mut pw_buf = [0u8; 96];
        let mut pw_copy = [0u8; 96];
        let pw_len = head.authorization.and_then(|v| crate::settings::header_password(v, &mut pw_buf)).map(|p| {
            pw_copy[..p.len()].copy_from_slice(p.as_bytes());
            p.len()
        });
        let given = pw_len.and_then(|n| core::str::from_utf8(&pw_copy[..n]).ok());
        let r = route(&head, self.ui, self.ui_etag);
        // the session cookie, and whether the request comes from another site's page (an
        // `Origin` that is not this `Host`): a cookie's writes come from the rack's own page only
        let secret = self.settings.as_ref().and_then(|s| s.auth);
        let session = matches!((head.cookie, &secret), (Some(c), Some(k)) if crate::settings::cookie_session(c, k));
        let foreign = head.origin.is_some_and(|o| {
            // (after the scheme's "//"; a byte search, no string-pattern code in the M4's TCM)
            let o = o.as_bytes().iter().rposition(|c| *c == b'/').map_or(o, |k| &o[k + 1..]);
            !head.host.is_some_and(|h| h.eq_ignore_ascii_case(o))
        });
        let write = matches!(r, Route::NetPut | Route::NetConfirm | Route::SystemPut | Route::UpdateDecide(_) | Route::Action(_) | Route::Patch | Route::Put(_));
        // with a password set, everything under /api but info, login and logout needs it (C10;
        // `/config/auth` checks its own body); the web UI's files stay open
        let open = matches!(r, Route::Info | Route::Login | Route::Logout | Route::AuthPut | Route::File(..)) || !head.path.starts_with("/api/");
        // a WebSocket with the cookie from another site's page must log in itself
        let ws_session = session && !foreign;
        if !open && !(matches!(r, Route::Ws) && given.is_none()) {
            let res = match given {
                None if session && write && foreign => Err(Error::new(Code::Unauthorized, None, auth_text(FOREIGN))),
                None if session => Ok(()),
                g => self.authorize(g, now_ms, peer),
            };
            if let Err(e) = res {
                if error_response(pool.socket(i).unwrap(), bufs.tx, &e, close) {
                    self.finish(i, now_ms, pool);
                }
                return 0;
            }
            // (a password set and given, or the session cookie: this connection is logged in)
            self.conns[i].authed = secret.is_some();
        }
        // the route borrows rx (paths); bodies are read from rx below
        match r {
            Route::Error(e) => {
                let ok = error_response(pool.socket(i).unwrap(), bufs.tx, &e, close);
                if ok {
                    self.finish(i, now_ms, pool);
                }
                0
            }
            Route::File(k, cached) => {
                let a = self.ui[k];
                let mut w = BufWriter::new(bufs.tx);
                if http::write_file_head(&mut w, a.content_type, (!cached).then_some(a.gz.len()), self.ui_etag, close).is_err() {
                    self.close_now(i, pool);
                    return 0;
                }
                // fits: the pass waited for STREAM_ROOM before taking the request
                let n = w.len;
                pool.socket(i).unwrap().send(&bufs.tx[..n]);
                if cached {
                    self.finish(i, now_ms, pool);
                } else {
                    self.conns[i].phase = Phase::File { file: k as u8, off: 0 };
                }
                n
            }
            Route::Info => {
                let st = &self.sync.st;
                if respond(pool.socket(i).unwrap(), bufs.tx, 200, None, close, &mut |w| proto::write_info(st, w)) {
                    self.finish(i, now_ms, pool);
                }
                0
            }
            Route::Meters => {
                let (st, snap, codes) = (&self.sync.st, self.sync.snapshot(), self.meters);
                let mixes = mix_meter_codes(st, self.mix_meters.as_ref());
                if respond(pool.socket(i).unwrap(), bufs.tx, 200, None, close, &mut |w| write_meters_json(st, snap, &codes, &mixes, None, w)) {
                    self.finish(i, now_ms, pool);
                }
                0
            }
            Route::NetGet => {
                let (net, trial) = (self.net, self.net_trial);
                let host = &self.sync.st.system.hostname;
                if respond(pool.socket(i).unwrap(), bufs.tx, 200, None, close, &mut |w| write_net_info(w, &net, host, &trial, now_ms)) {
                    self.finish(i, now_ms, pool);
                }
                0
            }
            Route::NetPut => {
                let body = core::str::from_utf8(&bufs.rx[hlen..total]).unwrap_or("");
                let res = parse_net_config(body, query_confirm).and_then(|c| match self.net_trial {
                    Some(_) => Err(Error::new(Code::Conflict, None, "a network change is waiting for its confirmation")),
                    None => Ok(c),
                });
                match res {
                    Ok(c) if self.keeps_address(&c) => {
                        // the clients keep their address: stored and used at once
                        self.net_request = Some(c);
                        self.net_apply = Some(c);
                        self.conns[i].phase = Phase::Net { want: c };
                        self.conns[i].since = now_ms;
                    }
                    Ok(c) => {
                        let back = self.net.stored.unwrap_or(NetConfig::DHCP);
                        let trial = Some(NetTrial { want: c, back, apply_at: now_ms + TRIAL_DELAY_MS, applied: None, deadline: 0 });
                        let host = &self.sync.st.system.hostname;
                        if respond(pool.socket(i).unwrap(), bufs.tx, 202, None, close, &mut |w| {
                            w.write_str("{\"ok\":true,\"stored\":null,\"hostname\":")?;
                            crate::json::write_str(w, host)?;
                            w.write_str(",\"trial\":")?;
                            write_trial(w, &trial, now_ms)?;
                            write!(w, ",\"note\":\"{NET_TRIAL}\"}}")
                        }) {
                            self.net_trial = trial;
                            self.finish(i, now_ms, pool);
                        }
                    }
                    Err(e) => {
                        if error_response(pool.socket(i).unwrap(), bufs.tx, &e, close) {
                            self.finish(i, now_ms, pool);
                        }
                    }
                }
                0
            }
            Route::NetConfirm => {
                let opened = self.conns[i].opened;
                let res = match self.net_trial {
                    Some(NetTrial { want, applied: Some(at), .. }) if opened >= at => Ok(want),
                    Some(NetTrial { applied: Some(_), .. }) => Err(Error::new(Code::Conflict, None, "confirm from the rack's new address (this connection is to the old one)")),
                    Some(_) => Err(Error::new(Code::Conflict, None, "the network change is not in use yet; retry in a second")),
                    None => Err(Error::new(Code::Conflict, None, "no network change is waiting for its confirmation")),
                };
                match res {
                    Ok(want) => {
                        self.net_trial = None;
                        self.net_request = Some(want);
                        self.conns[i].phase = Phase::Net { want };
                        self.conns[i].since = now_ms;
                    }
                    Err(e) => {
                        if error_response(pool.socket(i).unwrap(), bufs.tx, &e, close) {
                            self.finish(i, now_ms, pool);
                        }
                    }
                }
                0
            }
            Route::SystemGet => {
                let st = &self.sync.st;
                if respond(pool.socket(i).unwrap(), bufs.tx, 200, None, close, &mut |w| write_system(w, st)) {
                    self.finish(i, now_ms, pool);
                }
                0
            }
            Route::SystemPut | Route::AuthPut => {
                let body = core::str::from_utf8(&bufs.rx[hlen..total]).unwrap_or("");
                let res = if matches!(r, Route::AuthPut) {
                    self.auth_change(body, now_ms, peer)
                } else {
                    match &self.settings {
                        Some(cur) => parse_system(body, cur),
                        None => Err(self.settings_unknown()),
                    }
                };
                match res {
                    Ok(s) => {
                        let want = s.encode();
                        self.settings_request = Some(want);
                        self.conns[i].phase = Phase::System { want };
                        self.conns[i].since = now_ms;
                    }
                    Err(e) => {
                        if error_response(pool.socket(i).unwrap(), bufs.tx, &e, close) {
                            self.finish(i, now_ms, pool);
                        }
                    }
                }
                0
            }
            Route::Login | Route::Logout => {
                // the session cookie: a hash of the stored password's (never the password)
                let body = core::str::from_utf8(&bufs.rx[hlen..total]).unwrap_or("");
                let res = match (&r, crate::settings::parse_auth(body)) {
                    (Route::Logout, _) => Ok(None),
                    (_, Ok((Some(p), _))) => self.authorize(Some(&p), now_ms, peer).map(|()| self.settings.as_ref().and_then(|s| s.auth)),
                    _ => Err(Error::new(Code::BadType, None, auth_text(PW_SHAPE))),
                };
                let ok = match res {
                    Ok(secret) => {
                        self.conns[i].authed = secret.is_some();
                        let t = secret.map(|k| crate::settings::session_token(&k));
                        let tok = t.as_ref().and_then(|t| core::str::from_utf8(t).ok()).unwrap_or("");
                        let age = if t.is_some() { SESSION_AGE_S } else { 0 };
                        let [a, b, z] = crate::settings::set_cookie_parts();
                        let mut line = [0u8; 128];
                        let mut c = BufWriter::new(&mut line);
                        let _ = (c.write_str(a), c.write_str(tok), c.write_str(b), write!(c, "{age}"), c.write_str(z));
                        let n = c.len;
                        let line = core::str::from_utf8(&line[..n]).unwrap_or("");
                        let body = auth_text(if t.is_some() { OK_TRUE } else { OK_FALSE });
                        respond_with(pool.socket(i).unwrap(), bufs.tx, 200, None, close, line, &mut |w| w.write_str(body))
                    }
                    Err(e) => error_response(pool.socket(i).unwrap(), bufs.tx, &e, close),
                };
                if ok {
                    self.finish(i, now_ms, pool);
                }
                0
            }
            Route::Firmware => {
                let (st, parts, part_versions) = (&self.sync.st, self.parts, &self.part_versions);
                if respond(pool.socket(i).unwrap(), bufs.tx, 200, None, close, &mut |w| write_firmware(w, st, parts, part_versions)) {
                    self.finish(i, now_ms, pool);
                }
                0
            }
            Route::UpdateGet => {
                let u = self.staged_update;
                if respond(pool.socket(i).unwrap(), bufs.tx, 200, None, close, &mut |w| write_update(w, &u)) {
                    self.finish(i, now_ms, pool);
                }
                0
            }
            Route::UpdateDecide(confirm) => {
                let res = self.decide_update(confirm, query_id, query_confirm);
                let ok = match res {
                    Ok(u) => respond(pool.socket(i).unwrap(), bufs.tx, if confirm { 202 } else { 200 }, None, close, &mut |w| {
                        write!(w, "{{\"ok\":true,\"id\":{},\"decision\":\"{}\"}}", u.id, if confirm { "confirm" } else { "cancel" })
                    }),
                    Err(e) => error_response(pool.socket(i).unwrap(), bufs.tx, &e, close),
                };
                if ok {
                    self.finish(i, now_ms, pool);
                }
                0
            }
            Route::State(path) => {
                let st = &self.sync.st;
                match tree::parse(st, path) {
                    None => {
                        let e = Error::new(Code::BadPath, None, "no such path");
                        if error_response(pool.socket(i).unwrap(), bufs.tx, &e, close) {
                            self.finish(i, now_ms, pool);
                        }
                    }
                    Some(Target::Leaf(l)) => {
                        let rev = st.rev;
                        if respond(pool.socket(i).unwrap(), bufs.tx, 200, Some(rev), close, &mut |w| tree::write_leaf(st, l, w)) {
                            self.finish(i, now_ms, pool);
                        }
                    }
                    Some(Target::Node(node)) => {
                        let rev = st.rev;
                        let mode = if no_sends { Mode::Compact } else { Mode::Doc };
                        self.start_stream(i, Some(rev), Body::Doc(Cursor::new(node, mode)), pool, bufs);
                    }
                }
                0
            }
            Route::Config => {
                self.start_stream(i, None, Body::Doc(Cursor::new(Node::Root, Mode::Config)), pool, bufs);
                0
            }
            Route::Meta => {
                self.start_stream(i, None, Body::Meta(Window::default()), pool, bufs);
                0
            }
            Route::Chanplan(carrier) => {
                match carrier {
                    None => self.start_stream(i, None, Body::Chanplan(Window::default()), pool, bufs),
                    Some(c) => match c.parse::<usize>() {
                        Ok(c) if c < MAX_CARRIERS => {
                            let st = &self.sync.st;
                            if respond(pool.socket(i).unwrap(), bufs.tx, 200, None, close, &mut |w| chanplan::write_carrier_plan(st, c, w)) {
                                self.finish(i, now_ms, pool);
                            }
                        }
                        _ => {
                            let e = Error::new(Code::Range, None, "carrier=0|1");
                            if error_response(pool.socket(i).unwrap(), bufs.tx, &e, close) {
                                self.finish(i, now_ms, pool);
                            }
                        }
                    },
                }
                0
            }
            Route::LinkModes(carrier) => {
                match carrier.unwrap_or("0").parse::<usize>() {
                    Ok(c) if c < MAX_CARRIERS => self.start_stream(i, None, Body::LinkModes(Window::default(), c as u8), pool, bufs),
                    _ => {
                        let e = Error::new(Code::Range, None, "carrier=0|1");
                        if error_response(pool.socket(i).unwrap(), bufs.tx, &e, close) {
                            self.finish(i, now_ms, pool);
                        }
                    }
                }
                0
            }
            Route::Action(name) => {
                self.next_rest = self.next_rest.wrapping_add(1).max(REST_BASE);
                let client = self.next_rest;
                let mut name_buf: heapless::String<24> = heapless::String::new();
                let _ = name_buf.push_str(name);
                let mut args = [0u8; 256];
                let n = (total - hlen).min(args.len());
                args[..n].copy_from_slice(&bufs.rx[hlen..hlen + n]);
                let args = core::str::from_utf8(&args[..n]).unwrap_or("");
                if let Some(r) = self.preset_action(client, None, &name_buf, args, now_ms, pool, bufs) {
                    self.conns[i].since = now_ms;
                    self.conns[i].phase = match r {
                        Ok(Submitted::Pending) => Phase::Wait { client },
                        Ok(Submitted::Done(a)) => Phase::Reply(Answer::Applied(a)),
                        Err(e) => Phase::Reply(Answer::Failed(e)),
                    };
                    return 0;
                }
                let name = name_buf.as_str();
                let mut fan = Fan { conns: &mut self.conns, pool, tx: bufs.tx, stats: &mut self.stats };
                // (the body is the action's args: `apply`'s `follow` changes nothing on one radio)
                self.conns[i].phase = match self.sync.action(client, None, name, query_confirm, now_ms, &mut fan) {
                    Ok(Submitted::Pending) => {
                        self.conns[i].since = now_ms;
                        Phase::Wait { client }
                    }
                    Ok(Submitted::Done(a)) => Phase::Reply(Answer::Applied(a)),
                    Err(e) => Phase::Reply(Answer::Failed(e)),
                };
                0
            }
            Route::Patch | Route::Put(_) => {
                let one_path: Option<heapless::String<96>> = match r {
                    Route::Put(p) => Some(heapless::String::try_from(p).unwrap_or_default()),
                    _ => None,
                };
                let body = core::str::from_utf8(&bufs.rx[hlen..total]).unwrap_or("\u{0}");
                self.next_rest = self.next_rest.wrapping_add(1).max(REST_BASE);
                let client = self.next_rest;
                let mut fan = Fan { conns: &mut self.conns, pool, tx: bufs.tx, stats: &mut self.stats };
                let res = match &one_path {
                    Some(p) => self.sync.request_one(client, None, p, body, query_confirm, now_ms, &mut fan),
                    None => proto::parse_envelope(body).and_then(|e| {
                        let changes = proto::span(body, e.changes);
                        self.sync.request(client, None, changes, e.confirm || query_confirm, e.if_rev, now_ms, &mut fan)
                    }),
                };
                match res {
                    Ok(Submitted::Pending) => {
                        self.conns[i].phase = Phase::Wait { client };
                        self.conns[i].since = now_ms;
                    }
                    Ok(Submitted::Done(a)) => self.conns[i].phase = Phase::Reply(Answer::Applied(a)),
                    Err(e) => self.conns[i].phase = Phase::Reply(Answer::Failed(e)),
                }
                0
            }
            Route::Ws => {
                let sock = pool.socket(i).unwrap();
                let Some(key) = ws_key.filter(|_| upgrade) else {
                    let e = Error::new(Code::BadJson, None, "expected a WebSocket upgrade");
                    if error_response(sock, bufs.tx, &e, close) {
                        self.finish(i, now_ms, pool);
                    }
                    return 0;
                };
                // full: a WebSocket not logged in (with a password set) makes room, the oldest
                let locked = self.settings.as_ref().is_some_and(|s| s.auth.is_some());
                let mut spare: Option<usize> = None;
                for k in 0..MAX_CONNS {
                    if matches!(&self.conns[k].phase, Phase::Ws(ws) if locked && !ws.authed) && spare.is_none_or(|j| self.conns[k].since < self.conns[j].since) {
                        spare = Some(k);
                    }
                }
                if let Some(k) = spare.filter(|_| self.ws_clients() >= MAX_WS) {
                    self.evict(k, pool);
                }
                let sock = pool.socket(i).unwrap();
                if self.ws_clients() >= MAX_WS {
                    self.stats.refused_503 = self.stats.refused_503.wrapping_add(1);
                    let e = Error::new(Code::Busy, None, "the rack serves at most four WebSocket clients");
                    if error_response(sock, bufs.tx, &e, true) {
                        self.close_now(i, pool);
                    }
                    return 0;
                }
                let mut w = BufWriter::new(bufs.tx);
                if http::write_upgrade(&mut w, &key).is_err() {
                    self.close_now(i, pool);
                    return 0;
                }
                let n = w.len;
                sock.send(&bufs.tx[..n]);
                let client = self.next_ws;
                self.next_ws = self.next_ws.wrapping_add(1).clamp(1, REST_BASE - 1);
                let st = &self.sync.st;
                if !ws_text(sock, bufs.tx, &mut |w| proto::write_hello(st, client, w)) {
                    self.close_now(i, pool);
                    return 0;
                }
                self.stats.ws_opened = self.stats.ws_opened.wrapping_add(1);
                // logged in: no password, the password in its head, or the cookie from this page
                let authed = given.is_some() || ws_session || self.settings.as_ref().is_some_and(|s| s.auth.is_none());
                self.conns[i].since = now_ms;
                self.conns[i].phase = Phase::Ws(Ws { client, meter_ms: 0, next_meter: 0, binary: false, authed, last_rx: now_ms, next_ping: now_ms + WS_PING_MS });
                n
            }
        }
    }

    fn start_stream(&mut self, i: usize, etag: Option<u32>, body: Body, pool: &mut dyn Pool, bufs: &mut Bufs<'_>) {
        let close = self.conns[i].close_after;
        let Some(sock) = pool.socket(i) else { return };
        let mut w = BufWriter::new(bufs.tx);
        if http::write_head(&mut w, 200, None, etag, close).is_err() {
            return;
        }
        let n = w.len;
        sock.send(&bufs.tx[..n]);
        self.conns[i].phase = Phase::Stream(body);
    }

    fn poll_stream(&mut self, i: usize, mut body: Body, now_ms: u64, pool: &mut dyn Pool, bufs: &mut Bufs<'_>) -> usize {
        let Some(sock) = pool.socket(i) else { return 0 };
        let room = sock.room();
        if room < STREAM_ROOM {
            if now_ms.saturating_sub(self.conns[i].since) > SEND_MS {
                self.expire(i, now_ms, pool);
            }
            return 0;
        }
        self.conns[i].since = now_ms;
        let window = (room - http::CHUNK_OVERHEAD).min(bufs.tx.len() - 8).min(0xFFFF);
        let st = &self.sync.st;
        let (done, n) = {
            let mut w = BufWriter::new(&mut bufs.tx[8..8 + window]);
            let done = match &mut body {
                Body::Doc(c) => c.fill(st, &mut w),
                Body::Meta(win) => win.fill(&mut w, &mut |mut o| meta::write_meta(&mut o)),
                Body::Chanplan(win) => win.fill(&mut w, &mut |mut o| chanplan::write_tables(&mut o)),
                Body::LinkModes(win, c) => win.fill(&mut w, &mut |mut o| crate::air::write_link_modes(st, *c as usize, &mut o)),
            };
            (done, w.len)
        };
        if n == 0 && !done {
            // a unit larger than the whole window: cannot be sent
            self.close_now(i, pool);
            return 0;
        }
        let mut sz = [0u8; 6];
        if n > 0 {
            let k = http::chunk_size_line(n, &mut sz);
            sock.send(&sz[..k]);
            sock.send(&bufs.tx[8..8 + n]);
            sock.send(b"\r\n");
        }
        if done {
            sock.send(http::LAST_CHUNK);
            self.finish(i, now_ms, pool);
        } else {
            self.conns[i].phase = Phase::Stream(body);
        }
        n
    }

    /// The next piece of a web UI file: what the socket takes, at most `max` (a pass's share,
    /// like a streamed document's), straight from the stored bytes.
    fn poll_file(&mut self, i: usize, file: u8, off: u32, now_ms: u64, pool: &mut dyn Pool, max: usize) -> usize {
        let Some(sock) = pool.socket(i) else { return 0 };
        let gz = self.ui.get(file as usize).map_or(&[][..], |a| a.gz);
        let off = off as usize;
        let n = sock.room().min(max).min(gz.len().saturating_sub(off));
        let gate = self.ui_gate.filter(|_| n > 0);
        if gate.is_some_and(|g| !(g.begin)()) {
            // not readable now: the same piece on a later pass
            return 0;
        }
        let n = if n > 0 { sock.send(&gz[off..off + n]) } else { 0 };
        if let Some(g) = gate {
            (g.end)();
        }
        if n > 0 {
            self.conns[i].since = now_ms;
        } else if now_ms.saturating_sub(self.conns[i].since) > SEND_MS {
            self.expire(i, now_ms, pool);
            return 0;
        }
        if off + n >= gz.len() {
            self.finish(i, now_ms, pool);
        } else {
            self.conns[i].phase = Phase::File { file, off: (off + n) as u32 };
        }
        n
    }

    fn poll_ws(&mut self, i: usize, ws: Ws, now_ms: u64, pool: &mut dyn Pool, bufs: &mut Bufs<'_>) -> usize {
        let Some(sock) = pool.socket(i) else { return 0 };
        if sock.peer_closed() || (!ws.authed && now_ms.saturating_sub(self.conns[i].since) > AUTH_WAIT_MS) {
            self.close_now(i, pool);
            return 0;
        }
        if ws.authed && now_ms.saturating_sub(ws.last_rx) > WS_IDLE_MS {
            let _ = sock.send(&WS_CONTROL[2..]);
            self.expire(i, now_ms, pool);
            return 0;
        }
        if ws.authed && now_ms >= ws.next_ping && sock.room() >= 2 {
            sock.send(&WS_CONTROL[..2]);
            if let Phase::Ws(w) = &mut self.conns[i].phase {
                w.next_ping = now_ms + WS_PING_MS;
            }
        }
        // results need room: leave the message in the socket until there is
        if sock.room() < 512 {
            return 0;
        }
        let n = sock.peek(bufs.rx);
        let frame = match http::parse_frame(&bufs.rx[..n], MAX_WS_MESSAGE) {
            Ok(Some(f)) => f,
            Ok(None) => {
                if self.stuck(i, n, now_ms, bufs.rx.len()) {
                    let _ = sock.send(&WS_CONTROL[2..]);
                    self.close_now(i, pool);
                }
                return 0;
            }
            Err(_) => {
                self.close_now(i, pool);
                return 0;
            }
        };
        sock.consume(frame.start + frame.len);
        self.conns[i].rx_seen = 0;
        if let Phase::Ws(w) = &mut self.conns[i].phase {
            w.last_rx = now_ms;
            w.next_ping = now_ms + WS_PING_MS;
        }
        let payload = &mut bufs.rx[frame.start..frame.start + frame.len];
        http::unmask(payload, frame.mask);
        match frame.opcode {
            op::TEXT if frame.fin => {}
            op::PING => {
                let mut h = [0u8; 4];
                if let Some(k) = http::frame_header(op::PONG, payload.len(), &mut h) {
                    if sock.room() >= k + payload.len() {
                        sock.send(&h[..k]);
                        sock.send(payload);
                    }
                }
                return 0;
            }
            op::PONG | op::BINARY => return 0,
            _ => {
                // close, or a fragmented message (not used by the API's clients)
                let _ = sock.send(&[0x88, 0x00]);
                self.close_now(i, pool);
                return 0;
            }
        }
        self.stats.ws_messages = self.stats.ws_messages.wrapping_add(1);
        let Ok(msg) = core::str::from_utf8(payload) else {
            self.close_now(i, pool);
            return 0;
        };
        let client = ws.client;
        let env = match proto::parse_envelope(msg) {
            Ok(e) => e,
            Err(e) => {
                let _ = ws_text(sock, bufs.tx, &mut |w| proto::write_result_err(None, &e, w));
                return 0;
            }
        };
        // with a password set, nothing but `auth` before this client's `auth` (C10)
        let peer = pool.socket(i).and_then(|s| s.peer());
        if env.op.as_str() != "auth" && !ws.authed {
            if let Err(e) = self.authorize(None, now_ms, peer) {
                if let Some(sock) = pool.socket(i) {
                    let _ = ws_text(sock, bufs.tx, &mut |w| proto::write_result_err(env.id, &e, w));
                }
                return 0;
            }
            // (no password after all)
            if let Phase::Ws(w) = &mut self.conns[i].phase {
                w.authed = true;
            }
        }
        let reply: Option<Result<(), Error>> = match env.op.as_str() {
            "auth" => {
                let given = Reader::new(proto::span(msg, env.value)).string::<{ crate::settings::MAX_PASSWORD }>().ok();
                match self.authorize(given.as_deref(), now_ms, peer) {
                    Ok(()) => {
                        if let Phase::Ws(w) = &mut self.conns[i].phase {
                            w.authed = true;
                        }
                        let st = &self.sync.st;
                        let Some(sock) = pool.socket(i) else { return 0 };
                        let _ = ws_text(sock, bufs.tx, &mut |w| proto::write_ok(st, env.id, None, w));
                        None
                    }
                    Err(e) => Some(Err(e)),
                }
            }
            "set" | "patch" => {
                let mut fan = Fan { conns: &mut self.conns, pool, tx: bufs.tx, stats: &mut self.stats };
                let res = if env.op.as_str() == "set" {
                    let path = env.path.as_deref().unwrap_or("");
                    self.sync.request_one(client, env.id, path, proto::span(msg, env.value), env.confirm, now_ms, &mut fan)
                } else {
                    self.sync.request(client, env.id, proto::span(msg, env.changes), env.confirm, env.if_rev, now_ms, &mut fan)
                };
                match res {
                    Ok(Submitted::Pending) => None,
                    Ok(Submitted::Done(a)) => {
                        let st = &self.sync.st;
                        let Some(sock) = pool.socket(i) else { return 0 };
                        if !ws_text(sock, bufs.tx, &mut |w| proto::write_ok(st, env.id, Some(&a), w)) {
                            self.close_now(i, pool);
                        }
                        None
                    }
                    Err(e) => Some(Err(e)),
                }
            }
            "get" => {
                let st = &self.sync.st;
                let path = env.path.as_deref().unwrap_or("");
                match tree::parse(st, path) {
                    None => Some(Err(Error::new(Code::BadPath, None, "no such path"))),
                    Some(t) => {
                        let Some(sock) = pool.socket(i) else { return 0 };
                        let id = env.id;
                        let ok = ws_text(sock, bufs.tx, &mut |w| {
                            w.write_str("{\"op\":\"result\"")?;
                            if let Some(id) = id {
                                write!(w, ",\"id\":{id}")?;
                            }
                            write!(w, ",\"ok\":true,\"rev\":{},\"value\":", st.rev)?;
                            tree::write_target(st, t, w)?;
                            w.write_char('}')
                        });
                        if ok {
                            None
                        } else {
                            Some(Err(Error::new(Code::Busy, None, "value too large for a WebSocket result; use GET /api/v1/state/<path>")))
                        }
                    }
                }
            }
            "meters" => {
                let hz = env.rate_hz.unwrap_or(0).min(MAX_METER_HZ);
                let binary = env.format.as_deref() == Some("binary");
                if let Phase::Ws(w) = &mut self.conns[i].phase {
                    w.meter_ms = if hz == 0 { 0 } else { 1000 / hz };
                    w.next_meter = now_ms;
                    w.binary = binary;
                }
                let st = &self.sync.st;
                let Some(sock) = pool.socket(i) else { return 0 };
                let id = env.id;
                let _ = ws_text(sock, bufs.tx, &mut |w| {
                    w.write_str("{\"op\":\"result\"")?;
                    if let Some(id) = id {
                        write!(w, ",\"id\":{id}")?;
                    }
                    write!(w, ",\"ok\":true,\"rev\":{},\"meters\":{{\"rate_hz\":{hz},\"format\":\"{}\"}}}}", st.rev, if binary { "binary" } else { "json" })
                });
                None
            }
            "action" => {
                let name = env.name.as_deref().unwrap_or("");
                let mut args = [0u8; 256];
                let span = proto::span(msg, env.args);
                let n = span.len().min(args.len());
                args[..n].copy_from_slice(&span.as_bytes()[..n]);
                let args = core::str::from_utf8(&args[..n]).unwrap_or("");
                let preset = self.preset_action(client, env.id, name, args, now_ms, pool, bufs);
                let mut fan = Fan { conns: &mut self.conns, pool, tx: bufs.tx, stats: &mut self.stats };
                let res = match preset {
                    Some(r) => r,
                    None => self.sync.action(client, env.id, name, env.confirm, now_ms, &mut fan),
                };
                match res {
                    Ok(Submitted::Pending) => None,
                    Ok(Submitted::Done(a)) => {
                        let st = &self.sync.st;
                        let Some(sock) = pool.socket(i) else { return 0 };
                        if !ws_text(sock, bufs.tx, &mut |w| proto::write_ok(st, env.id, Some(&a), w)) {
                            self.close_now(i, pool);
                        }
                        None
                    }
                    Err(e) => Some(Err(e)),
                }
            }
            _ => Some(Err(Error::new(Code::BadJson, None, "unknown op"))),
        };
        if let Some(Err(e)) = reply {
            if let Some(sock) = pool.socket(i) {
                let _ = ws_text(sock, bufs.tx, &mut |w| proto::write_result_err(env.id, &e, w));
            }
        }
        0
    }
}


#[cfg(test)]
mod tests;
