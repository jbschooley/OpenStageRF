// SPDX-License-Identifier: AGPL-3.0-or-later
//! `control-mock`: the rack's control API on the host, with a simulated rack
//! behind it, so the web UI (`web/control`) and third-party clients can be
//! developed without hardware.  See `docs/control/README.md`.
//!
//! ```text
//! cargo control-mock -- [--port 8080] [--osc-port 10030] [--ui web/rack-ui] [--preset launch|big] [--bind 127.0.0.1] [--rack-sim] [--password PW]
//! ```
//!
//! `--password` starts it with the API password set (C10, `auth.rs`): the whole API but
//! `GET /api/v1/info`, login and logout then needs it, reads included.
//!
//! `--rack-sim` serves the VisionCB rack's control path instead of the full model
//! (`docs/control/VISIONCB_HTTP_API.md`): a simulated M7 owns what is applied, writes are
//! requests to it, `POST /mock/panel` is the front panel's command and `GET /mock/panel` what
//! the panel shows; `tools/control_mock/check_fanout.py` checks the fan-out against it.
//!
//! Threads: one per HTTP connection (a WebSocket connection adds a writer
//! thread), one 30 Hz tick, one OSC receiver.  All state is behind one mutex.

mod auth;
mod hub;
mod net;
mod sim;

use hub::{json_of, Hub, Out};
use net::{Frame, Request};
use osrf_control::apply::Error;
use osrf_control::{air, tree};
use osrf_control::*;
use std::io::{BufReader, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

type Shared = Arc<Mutex<Hub>>;

struct Config {
    bind: String,
    port: u16,
    osc_port: u16,
    ui: PathBuf,
    preset: sim::Preset,
    rack_sim: bool,
    password: Option<String>,
}

fn parse_args() -> Config {
    let mut c = Config {
        bind: "127.0.0.1".into(),
        port: 8080,
        osc_port: 10030,
        ui: PathBuf::from("web/rack-ui"),
        preset: sim::Preset::Launch,
        rack_sim: false,
        password: None,
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let v = args.get(i + 1).cloned().unwrap_or_default();
        match args[i].as_str() {
            "--port" => c.port = v.parse().expect("--port N"),
            "--osc-port" => c.osc_port = v.parse().expect("--osc-port N (0 = off)"),
            "--ui" => c.ui = PathBuf::from(v),
            "--bind" => c.bind = v,
            "--password" => c.password = Some(v),
            "--preset" => {
                c.preset = match v.as_str() {
                    "launch" => sim::Preset::Launch,
                    "big" => sim::Preset::Big,
                    _ => panic!("--preset launch|big"),
                }
            }
            "--rack-sim" => {
                c.rack_sim = true;
                i += 1;
                continue;
            }
            "-h" | "--help" => {
                println!("control-mock [--port 8080] [--osc-port 10030] [--ui web/rack-ui] [--preset launch|big] [--bind 127.0.0.1] [--rack-sim] [--password PW]");
                std::process::exit(0);
            }
            other => panic!("unknown argument {other}"),
        }
        i += 2;
    }
    c
}

fn main() {
    let cfg = parse_args();
    let hub: Shared = Arc::new(Mutex::new(Hub::new(cfg.preset)));
    if cfg.rack_sim {
        hub.lock().unwrap().rack_sim();
    }
    if let Some(p) = cfg.password.as_deref() {
        let mut h = hub.lock().unwrap();
        let secret = auth::Auth::new(Some(p)).secret;
        h.set_password(secret);
    }

    if cfg.osc_port != 0 {
        let sock = UdpSocket::bind((cfg.bind.as_str(), cfg.osc_port)).expect("bind OSC port");
        hub.lock().unwrap().osc = Some(sock.try_clone().unwrap());
        let h = hub.clone();
        std::thread::spawn(move || osc_loop(sock, h));
    }
    {
        let h = hub.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(33));
            h.lock().unwrap().tick();
        });
    }
    let listener = TcpListener::bind((cfg.bind.as_str(), cfg.port)).expect("bind HTTP port");
    eprintln!(
        "control-mock: http://{}:{}/  (OSC udp {}, UI from {}, {})",
        cfg.bind,
        cfg.port,
        cfg.osc_port,
        cfg.ui.display(),
        if cfg.rack_sim {
            "rack-sim".to_string()
        } else {
            format!("preset {:?}", cfg.preset)
        }
    );
    let ui = Arc::new(cfg.ui);
    for stream in listener.incoming().flatten() {
        let (h, ui) = (hub.clone(), ui.clone());
        std::thread::spawn(move || {
            let _ = stream.set_nodelay(true);
            if let Err(e) = connection(stream, h, &ui) {
                if e.kind() != std::io::ErrorKind::UnexpectedEof
                    && e.kind() != std::io::ErrorKind::ConnectionReset
                {
                    eprintln!("connection: {e}");
                }
            }
        });
    }
}

fn err_body(e: &Error) -> String {
    json_of(|w| proto::write_error_body(e, w))
}

fn connection(stream: TcpStream, hub: Shared, ui: &Path) -> std::io::Result<()> {
    let peer = stream.peer_addr()?.ip();
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut w = stream;
    while let Some(req) = net::read_request(&mut reader)? {
        // the password (C10): refused here, or login / logout / config/auth answered here
        let gated = auth::gate(&mut hub.lock().unwrap(), &req, peer);
        if let Err(e) = gated {
            net::json(&mut w, e.code.http(), &err_body(&e))?;
        } else if req.path == "/api/v1/ws" && req.method == "GET" {
            if net::handshake(&mut w, &req)? {
                let authed = auth::ws_logged_in(&hub.lock().unwrap(), &req);
                return websocket(reader, w, hub, authed, peer);
            }
            continue;
        } else if !auth::route(&req, &mut w, &mut hub.lock().unwrap(), peer)? {
            route(&req, &mut w, &hub, ui)?;
        }
        if req
            .header("connection")
            .map(|v| v.eq_ignore_ascii_case("close"))
            .unwrap_or(false)
        {
            break;
        }
    }
    Ok(())
}

fn route(req: &Request, w: &mut TcpStream, hub: &Shared, ui: &Path) -> std::io::Result<()> {
    let p = req.path.as_str();
    let m = req.method.as_str();
    if hub.lock().unwrap().rack.is_some() && rack_route(req, w, hub)? {
        return Ok(());
    }
    if let Some(rest) = p.strip_prefix("/api/v1/state") {
        let mut h = hub.lock().unwrap();
        return match (m, rest) {
            ("GET", _) => match tree::parse(&h.st, rest) {
                Some(t) => {
                    let body = match t {
                        // without the send matrices (the rack UI's read)
                        tree::Target::Node(n) if req.query.get("sends").map(|s| s.as_str()) == Some("0") => {
                            json_of(|o| osrf_control::stream::write_compact(&h.st, n, o))
                        }
                        _ => json_of(|o| tree::write_target(&h.st, t, o)),
                    };
                    let etag = format!("\"{}\"", h.st.rev);
                    net::respond(
                        w,
                        200,
                        "application/json",
                        &[("ETag", &etag)],
                        body.as_bytes(),
                    )
                }
                None => net::json(
                    w,
                    404,
                    r#"{"error":{"code":"bad_path","message":"no such path"}}"#,
                ),
            },
            ("PATCH", "" | "/") => {
                let body = String::from_utf8_lossy(&req.body).into_owned();
                let res = proto::parse_envelope(&body).and_then(|e| {
                    let changes = proto::span(&body, e.changes);
                    h.apply_changes(changes, e.confirm || req.flag("confirm"), e.if_rev, 0)
                });
                match res {
                    Ok(a) => net::json(
                        w,
                        200,
                        &json_of(|o| proto::write_ok(&h.st, None, Some(&a), o)),
                    ),
                    Err(e) => net::json(w, e.code.http(), &err_body(&e)),
                }
            }
            ("PUT", path) => {
                let body = String::from_utf8_lossy(&req.body).into_owned();
                match h.apply_one(path, &body, req.flag("confirm"), 0) {
                    Ok(a) => net::json(
                        w,
                        200,
                        &json_of(|o| proto::write_ok(&h.st, None, Some(&a), o)),
                    ),
                    Err(e) => net::json(w, e.code.http(), &err_body(&e)),
                }
            }
            _ => net::json(
                w,
                405,
                r#"{"error":{"code":"bad_path","message":"method not allowed"}}"#,
            ),
        };
    }
    match (m, p) {
        ("GET", "/api/v1/info") => {
            let h = hub.lock().unwrap();
            net::json(w, 200, &json_of(|o| proto::write_info(&h.st, o)))
        }
        ("GET", "/api/v1/meta") => net::json(w, 200, &json_of(|o| meta::write_meta(o))),
        // the API as OpenAPI 3 (core/control openapi.rs) and Swagger UI over it
        ("GET", "/api/v1/openapi.json") => net::json(w, 200, &json_of(|o| osrf_control::openapi::write_openapi(o))),
        ("GET", "/docs" | "/docs/") => net::respond(w, 200, "text/html; charset=utf-8", &[], include_str!("../../../docs/control/swagger.html").as_bytes()),
        // the link modes with the layouts each carrier's radio takes (API.md §2.6)
        ("GET", "/api/v1/link_modes") => match req.query.get("carrier").map_or(Ok(0), |c| c.parse::<usize>()) {
            Ok(c) if c < MAX_CARRIERS => {
                let h = hub.lock().unwrap();
                net::json(w, 200, &json_of(|o| air::write_link_modes(&h.st, c, o)))
            }
            _ => net::json(w, 400, r#"{"error":{"code":"range","message":"carrier=0|1"}}"#),
        },
        // The channel-plan tables (API.md §2.5); `?carrier=c` adds that carrier's pick and the
        // advice for each of its channels against the other carriers.
        ("GET", "/api/v1/chanplan") => match req.query.get("carrier") {
            None => net::json(w, 200, &json_of(|o| chanplan::write_tables(o))),
            Some(c) => match c.parse::<usize>() {
                Ok(c) if c < MAX_CARRIERS => {
                    let h = hub.lock().unwrap();
                    net::json(
                        w,
                        200,
                        &json_of(|o| chanplan::write_carrier_plan(&h.st, c, o)),
                    )
                }
                _ => net::json(
                    w,
                    400,
                    r#"{"error":{"code":"range","message":"carrier=0|1"}}"#,
                ),
            },
        },
        ("GET", "/api/v1/config") => {
            let h = hub.lock().unwrap();
            net::json(w, 200, &json_of(|o| proto::write_config(&h.st, o)))
        }
        ("PUT", "/api/v1/config") => {
            let body = String::from_utf8_lossy(&req.body).into_owned();
            let mut h = hub.lock().unwrap();
            match h.apply_changes(&body, req.flag("confirm"), None, 0) {
                Ok(_) => net::json(w, 200, &format!(r#"{{"ok":true,"rev":{}}}"#, h.st.rev)),
                Err(e) => net::json(w, e.code.http(), &err_body(&e)),
            }
        }
        ("GET", "/api/v1/meters") => {
            let h = hub.lock().unwrap();
            let codes = |v: &[[u8; 2]]| {
                v.iter()
                    .map(|c| format!("[{},{}]", c[0], c[1]))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let ids: Vec<String> = h.st.present_inputs().map(|i| i.to_string()).collect();
            let body = format!(
                r#"{{"topo":{},"inputs":[{}],"input_ids":[{}],"mixes":[{}],"code":"round(2*(dBFS+127.5)), 0 = silence"}}"#,
                h.st.topo,
                codes(&h.last_meters.0),
                ids.join(","),
                codes(&h.last_meters.1)
            );
            net::json(w, 200, &body)
        }
        ("POST", "/api/v1/firmware") => {
            let mut h = hub.lock().unwrap();
            let body = h.stage_firmware(req.body.len());
            net::json(w, 200, &body)
        }
        ("POST", _) if p.starts_with("/api/v1/actions/") => {
            let name = &p["/api/v1/actions/".len()..];
            let args = String::from_utf8_lossy(&req.body).into_owned();
            let mut h = hub.lock().unwrap();
            match h.action(name, &args, req.flag("confirm"), 0) {
                Ok(body) => net::json(w, 200, &body),
                Err(e) => net::json(w, e.code.http(), &err_body(&e)),
            }
        }
        // Mock-only: simulate plugging and unplugging modules.
        ("POST", "/mock/plug") | ("POST", "/mock/unplug") => {
            let slot: usize = req
                .query
                .get("slot")
                .and_then(|s| s.parse().ok())
                .unwrap_or(9);
            if slot >= MAX_SLOTS {
                return net::json(w, 400, r#"{"error":{"code":"range","message":"slot=0|1"}}"#);
            }
            let module = if p == "/mock/unplug" {
                None
            } else {
                match req
                    .query
                    .get("type")
                    .map(|s| s.as_str())
                    .unwrap_or("analog")
                {
                    "ultranet" => Some(sim::ultranet_module("UN-0002")),
                    _ => Some(analog_module("AN-0003")),
                }
            };
            hub.lock().unwrap().set_module(slot, module);
            net::json(w, 200, r#"{"ok":true}"#)
        }
        ("GET", _) if !p.starts_with("/api/") => static_file(req, w, ui),
        _ => net::json(
            w,
            404,
            r#"{"error":{"code":"bad_path","message":"no such endpoint"}}"#,
        ),
    }
}

/// `--rack-sim`: the writes, which go to the simulated M7 and answer once it applied them (or
/// refused, or the deadline passed), and the mock panel.  `false`: not handled here (reads).
fn rack_route(req: &Request, w: &mut TcpStream, hub: &Shared) -> std::io::Result<bool> {
    let p = req.path.as_str();
    let m = req.method.as_str();
    let body = String::from_utf8_lossy(&req.body).into_owned();
    let submitted = match (m, p) {
        ("PATCH", "/api/v1/state" | "/api/v1/state/") => {
            let mut h = hub.lock().unwrap();
            proto::parse_envelope(&body).and_then(|e| {
                let changes = proto::span(&body, e.changes);
                h.rack_submit(0, None, Some(changes), None, e.confirm || req.flag("confirm"), e.if_rev)
            })
        }
        ("PUT", _) if p.starts_with("/api/v1/state/") => {
            let path = &p["/api/v1/state".len()..];
            hub.lock()
                .unwrap()
                .rack_submit(0, None, None, Some((path, &body)), req.flag("confirm"), None)
        }
        ("PUT", "/api/v1/config") | ("POST", "/api/v1/firmware") | ("POST", "/mock/plug") | ("POST", "/mock/unplug") => {
            Err(Error::new(apply::Code::Unsupported, None, "not in --rack-sim"))
        }
        ("POST", _) if p.starts_with("/api/v1/actions/") => {
            let name = &p["/api/v1/actions/".len()..];
            let mut h = hub.lock().unwrap();
            match h.preset_action(name, &body, 0) {
                Some(r) => r.map(|a| (0, rack_sync::Submitted::Done(a))),
                None => h.rack_action(0, None, name, req.flag("confirm")),
            }
        }
        ("POST", "/mock/panel") => {
            let r = panel_request(&body);
            let ok = r.as_ref().is_some_and(|r| hub.lock().unwrap().panel_command(r));
            net::json(w, if r.is_some() { 200 } else { 400 }, &format!(r#"{{"ok":{ok}}}"#))?;
            return Ok(true);
        }
        ("GET", "/mock/panel") => {
            let body = panel_view(&hub.lock().unwrap().rack.as_ref().unwrap().m7.snap);
            net::json(w, 200, &body)?;
            return Ok(true);
        }
        _ => return Ok(false),
    };
    match submitted {
        Err(e) => net::json(w, e.code.http(), &err_body(&e))?,
        Ok((_, rack_sync::Submitted::Done(a))) => {
            let h = hub.lock().unwrap();
            net::json(w, 200, &json_of(|o| proto::write_ok(&h.st, None, Some(&a), o)))?
        }
        Ok((client, rack_sync::Submitted::Pending)) => {
            // the REST answer waits for the rack (the deadline settles it at the latest)
            let mut answer = None;
            for _ in 0..1000 {
                std::thread::sleep(Duration::from_millis(10));
                if let Some(r) = hub.lock().unwrap().rest_result(client) {
                    answer = Some(r);
                    break;
                }
            }
            match answer {
                Some((code, body)) => net::json(w, code, &body)?,
                None => net::json(w, 504, r#"{"error":{"code":"not_applied","message":"no answer"}}"#)?,
            }
        }
    }
    Ok(true)
}

/// `POST /mock/panel` bodies, the panel's three commands:
/// `{"op":"settings","position":0,"left":0,"right":1,"gain_db":-6,"mute":false}`,
/// `{"op":"name","id":0,"name":"Vox"}`, `{"op":"retune","khz":486912}`.
fn panel_request(body: &str) -> Option<rack_sync::RackRequest> {
    let (mut op, mut position, mut left, mut right, mut gain, mut mute, mut id, mut name, mut khz) =
        (String::new(), 0u8, 255u8, 255u8, 0f32, false, 0u8, String::new(), 0u32);
    let mut r = osrf_control::json::Reader::new(body);
    r.object::<16>(|k, r| {
        match k {
            "op" => op = r.string::<16>()?.as_str().into(),
            "name" => name = r.string::<16>()?.as_str().into(),
            "position" => position = r.number()? as u8,
            "left" => left = r.number()? as u8,
            "right" => right = r.number()? as u8,
            "gain_db" => gain = r.number()?,
            "id" => id = r.number()? as u8,
            "khz" => khz = r.number()? as u32,
            "mute" => mute = r.value()? == osrf_control::json::Value::Bool(true),
            _ => {
                r.skip()?;
            }
        }
        Ok(())
    })
    .ok()?;
    Some(match op.as_str() {
        "settings" => rack_sync::RackRequest::MixSettings {
            position,
            left,
            right,
            gain: (gain * 10.0).round() as i16,
            mute,
        },
        "name" => rack_sync::RackRequest::MixName {
            id,
            // space padded as the panel sends it; the M7 checks the mix-name rule
            name: {
                let mut n = [b' '; 8];
                let t = name.trim().as_bytes();
                n.get_mut(..t.len())?.copy_from_slice(t);
                n
            },
        },
        "retune" => rack_sync::RackRequest::Retune { radio: 0, khz, pick: None },
        _ => return None,
    })
}

/// What the panel shows: the simulated M7's applied state, as the M4 mirrors it.
fn panel_view(s: &rack_sync::Snapshot) -> String {
    let mut out = format!(
        r#"{{"khz":{},"mode":{},"revision":{},"positions":["#,
        s.khz, s.mode, s.revision
    );
    for (p, e) in s.entries.iter().filter(|e| e.active).enumerate() {
        let d = s.definitions[e.id as usize].unwrap();
        if p > 0 {
            out.push(',');
        }
        out += &format!(
            r#"{{"id":{},"name":{:?},"left":{},"right":{},"gain_db":{:.1},"mute":{}}}"#,
            e.id,
            String::from_utf8_lossy(&d.name).trim_end(),
            d.left,
            d.right,
            d.gain as f32 / 10.0,
            d.mute
        );
    }
    out + "]}"
}

/// Serves `web/control`.  A `<file>.gz` next to the file is preferred when
/// the client takes gzip: what the rack will do with assets stored compressed.
fn static_file(req: &Request, w: &mut TcpStream, ui: &Path) -> std::io::Result<()> {
    let rel = if req.path == "/" {
        "index.html"
    } else {
        req.path.trim_start_matches('/')
    };
    if rel.split('/').any(|s| s == ".." || s.is_empty()) {
        return net::json(
            w,
            404,
            r#"{"error":{"code":"bad_path","message":"not found"}}"#,
        );
    }
    let file = ui.join(rel);
    let ctype = match file.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("json") | Some("webmanifest") => "application/json",
        Some("png") => "image/png",
        _ => "application/octet-stream",
    };
    let gz = PathBuf::from(format!("{}.gz", file.display()));
    let takes_gzip = req
        .header("accept-encoding")
        .map(|v| v.contains("gzip"))
        .unwrap_or(false);
    if takes_gzip && gz.is_file() {
        let body = std::fs::read(&gz)?;
        return net::respond(w, 200, ctype, &[("Content-Encoding", "gzip")], &body);
    }
    match std::fs::read(&file) {
        Ok(body) => net::respond(w, 200, ctype, &[], &body),
        Err(_) => net::respond(w, 404, "text/plain", &[], b"not found"),
    }
}

fn websocket(mut reader: BufReader<TcpStream>, w: TcpStream, hub: Shared, authed: bool, peer: std::net::IpAddr) -> std::io::Result<()> {
    let (tx, rx) = mpsc::sync_channel::<Out>(256);
    let id = {
        let mut h = hub.lock().unwrap();
        let id = h.add_client(tx.clone());
        h.ws_login(id, authed, w.try_clone().ok());
        id
    };
    // not logged in: closed after auth::WAIT unless it sends `auth`
    if !authed {
        let (h, s) = (hub.clone(), w.try_clone()?);
        std::thread::spawn(move || {
            std::thread::sleep(auth::WAIT);
            if !h.lock().unwrap().ws_authed(id) {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
        });
    }
    let mut writer = w.try_clone()?;
    let wt = std::thread::spawn(move || {
        for out in rx {
            let f = match out {
                Out::Text(s) => net::frame(0x1, s.as_bytes()),
                Out::Bin(b) => net::frame(0x2, &b),
                Out::Pong(b) => net::frame(0xA, &b),
            };
            if writer.write_all(&f).is_err() {
                break;
            }
        }
        let _ = writer.write_all(&net::frame(0x8, &[]));
        let _ = writer.shutdown(std::net::Shutdown::Both);
    });
    let result = loop {
        match net::read_frame(&mut reader) {
            Ok(Frame::Text(msg)) => {
                // `None`: the answer comes later (`--rack-sim`: when the rack applied it)
                if let Some(reply) = ws_message(&hub, id, &msg, peer) {
                    if tx.try_send(Out::Text(reply)).is_err() {
                        break Ok(());
                    }
                }
            }
            Ok(Frame::Ping(p)) => {
                let _ = tx.try_send(Out::Pong(p));
            }
            Ok(Frame::Binary) => {}
            Ok(Frame::Close) => break Ok(()),
            Err(e) => break Err(e),
        }
    };
    hub.lock().unwrap().remove_client(id);
    drop(tx);
    let _ = w.shutdown(std::net::Shutdown::Both);
    let _ = wt.join();
    match result {
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(()),
        r => r,
    }
}

fn ws_message(hub: &Shared, client: u32, msg: &str, peer: std::net::IpAddr) -> Option<String> {
    let env = match proto::parse_envelope(msg) {
        Ok(e) => e,
        Err(e) => return Some(json_of(|w| proto::write_result_err(None, &e, w))),
    };
    let mut h = hub.lock().unwrap();
    // the password (C10): `auth` first; nothing else before it
    if env.op.as_str() == "auth" {
        let given = osrf_control::json::Reader::new(proto::span(msg, env.value)).string::<{ osrf_control::settings::MAX_PASSWORD }>().ok();
        return Some(match h.auth.authorize(given.as_deref(), peer) {
            Ok(()) => {
                h.ws_login(client, true, None);
                json_of(|w| proto::write_ok(&h.st, env.id, None, w))
            }
            Err(e) => json_of(|w| proto::write_result_err(env.id, &e, w)),
        });
    }
    if !h.ws_authed(client) {
        if let Err(e) = h.auth.authorize(None, peer) {
            return Some(json_of(|w| proto::write_result_err(env.id, &e, w)));
        }
        h.ws_login(client, true, None);
    }
    if h.rack.is_some() && matches!(env.op.as_str(), "set" | "patch" | "action") {
        let r = match env.op.as_str() {
            "set" => {
                let path = env.path.as_deref().unwrap_or("");
                h.rack_submit(client, env.id, None, Some((path, proto::span(msg, env.value))), env.confirm, None)
            }
            "patch" => h.rack_submit(client, env.id, Some(proto::span(msg, env.changes)), None, env.confirm, env.if_rev),
            _ => {
                let name = env.name.as_deref().unwrap_or("");
                match h.preset_action(name, proto::span(msg, env.args), client) {
                    Some(r) => r.map(|a| (client, rack_sync::Submitted::Done(a))),
                    None => h.rack_action(client, env.id, name, env.confirm),
                }
            }
        };
        return match r {
            Ok((_, rack_sync::Submitted::Pending)) => None,
            Ok((_, rack_sync::Submitted::Done(a))) => Some(json_of(|w| proto::write_ok(&h.st, env.id, Some(&a), w))),
            Err(e) => Some(json_of(|w| proto::write_result_err(env.id, &e, w))),
        };
    }
    let res = match env.op.as_str() {
        "set" => {
            let path = env.path.as_deref().unwrap_or("");
            h.apply_one(path, proto::span(msg, env.value), env.confirm, client)
                .map(|a| json_of(|w| proto::write_ok(&h.st, env.id, Some(&a), w)))
        }
        "patch" => h
            .apply_changes(
                proto::span(msg, env.changes),
                env.confirm,
                env.if_rev,
                client,
            )
            .map(|a| json_of(|w| proto::write_ok(&h.st, env.id, Some(&a), w))),
        "get" => {
            let path = env.path.as_deref().unwrap_or("");
            match tree::parse(&h.st, path) {
                Some(t) => {
                    let v = json_of(|w| tree::write_target(&h.st, t, w));
                    let id = env.id.map(|i| format!(",\"id\":{i}")).unwrap_or_default();
                    Ok(format!(
                        r#"{{"op":"result"{id},"ok":true,"rev":{},"value":{v}}}"#,
                        h.st.rev
                    ))
                }
                None => Err(Error::new(apply::Code::BadPath, None, "no such path")),
            }
        }
        "action" => {
            let name = env.name.as_deref().unwrap_or("");
            h.action(name, proto::span(msg, env.args), env.confirm, client)
                .map(|body| {
                    let id = env.id.map(|i| format!(",\"id\":{i}")).unwrap_or_default();
                    format!(
                        r#"{{"op":"result"{id},"ok":true,"rev":{},"value":{body}}}"#,
                        h.st.rev
                    )
                })
        }
        "meters" => {
            h.ws_client_meters(client, env.rate_hz.unwrap_or(0));
            Ok(json_of(|w| proto::write_ok(&h.st, env.id, None, w)))
        }
        _ => Err(Error::new(apply::Code::BadPath, None, "unknown op")),
    };
    Some(match res {
        Ok(s) => s,
        Err(e) => json_of(|w| proto::write_result_err(env.id, &e, w)),
    })
}

fn osc_loop(sock: UdpSocket, hub: Shared) {
    let mut buf = [0u8; 2048];
    let mut out = [0u8; 512];
    loop {
        let Ok((n, from)) = sock.recv_from(&mut buf) else {
            continue;
        };
        let Some(msg) = osc::parse(&buf[..n]) else {
            continue;
        };
        let mut h = hub.lock().unwrap();
        match osc::request(&h.st, &msg) {
            Ok(osc::Request::Get { leaf, normalized }) => {
                if let Some(len) = osc::encode_leaf(&h.st, leaf, normalized, &mut out) {
                    let _ = sock.send_to(&out[..len], from);
                }
            }
            Ok(osc::Request::Set { .. }) if h.rack.is_some() => {
                eprintln!("osc {}: OSC writes are not in --rack-sim", msg.addr)
            }
            Ok(osc::Request::Set { leaf, value }) => {
                match osc::apply_set(&mut h.st, leaf, &value) {
                    Ok(a) => {
                        if !a.is_empty() {
                            h.broadcast_changed(&a, 0);
                        }
                    }
                    Err(e) => eprintln!("osc {}: {}", msg.addr, e.message),
                }
            }
            Ok(osc::Request::Subscribe { seconds }) => h.osc_subscribe(from, seconds),
            Ok(osc::Request::Meters { rate_hz }) => h.osc_meters(from, rate_hz),
            Ok(osc::Request::Action { name, args }) => {
                // No confirm over OSC: disruptive actions are refused by `run`.
                if let Err(e) = h.action(name, args, false, 0) {
                    eprintln!("osc action {name}: {}", e.message);
                }
            }
            Err(e) => eprintln!("osc {}: {}", msg.addr, e.message),
        }
    }
}
