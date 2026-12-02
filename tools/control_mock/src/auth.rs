// SPDX-License-Identifier: AGPL-3.0-or-later
//! The API password (C10) as the rack's server applies it (`osrf_control::rack_server`): with
//! one set (`--password`, or `PUT /api/v1/config/auth`), every `/api/v1` request but `GET info`,
//! `POST login` and `logout` needs it (Bearer or Basic, the web UI's session cookie, or the
//! WebSocket's `auth` before anything else); a cookie's writes come from the rack's own page
//! only; a wrong password holds that client address off for a second.

use crate::hub::{json_of, Hub};
use crate::net::{self, Request};
use osrf_control::apply::{Code, Error};
use osrf_control::settings::{self as s, Secret};
use osrf_control::proto;
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, TcpStream};
use std::time::{Duration, Instant};

/// `rack_server::AUTH_HOLD_MS`, `AUTH_WAIT_MS`.
const HOLD: Duration = Duration::from_millis(1000);
pub const WAIT: Duration = Duration::from_millis(5000);
const SESSION_AGE_S: u32 = 30 * 24 * 3600;

#[derive(Default)]
pub struct Auth {
    pub secret: Option<Secret>,
    holds: HashMap<IpAddr, Instant>,
    salts: u32,
}

/// What a request carries toward the password.
pub struct Creds {
    pub password: Option<String>,
    /// The session cookie of the password set now.
    pub session: bool,
    /// An `Origin` that is not this `Host` (another site's page).
    pub foreign: bool,
}

impl Auth {
    pub fn new(password: Option<&str>) -> Auth {
        let mut a = Auth::default();
        if let Some(p) = password {
            s::password_valid(p).expect("--password: 4 to 64 printable ASCII characters");
            a.secret = Some(a.new_secret(p));
        }
        a
    }

    fn new_secret(&mut self, p: &str) -> Secret {
        self.salts += 1;
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        Secret::new(s::salt(&[&t.to_le_bytes(), &self.salts.to_le_bytes()]), p)
    }

    /// `rack_server::Server::authorize`.
    pub fn authorize(&mut self, given: Option<&str>, peer: IpAddr) -> Result<(), Error> {
        let Some(secret) = self.secret else { return Ok(()) };
        let Some(p) = given else {
            return Err(Error::new(Code::Unauthorized, None, "this rack's API needs its password"));
        };
        let now = Instant::now();
        if self.holds.get(&peer).is_some_and(|until| now < *until) {
            return Err(Error::new(Code::Unauthorized, None, "wrong password; wait a second before the next try"));
        }
        if secret.matches(p) {
            Ok(())
        } else {
            self.holds.retain(|_, until| *until > now);
            self.holds.insert(peer, now + HOLD);
            Err(Error::new(Code::Unauthorized, None, "wrong password"))
        }
    }

    pub fn creds(&self, req: &Request) -> Creds {
        let mut buf = [0u8; 96];
        let password = req.header("authorization").and_then(|v| s::header_password(v, &mut buf)).map(String::from);
        let session = match (req.header("cookie"), &self.secret) {
            (Some(c), Some(k)) => s::cookie_session(c, k),
            _ => false,
        };
        let foreign = req.header("origin").is_some_and(|o| {
            let o = o.rsplit('/').next().unwrap_or(o);
            !req.header("host").is_some_and(|h| h.eq_ignore_ascii_case(o))
        });
        Creds { password, session, foreign }
    }
}

/// Paths that stay open with a password set (and everything outside `/api/`).
fn open(req: &Request) -> bool {
    let p = req.path.as_str();
    !p.starts_with("/api/") || matches!((req.method.as_str(), p), ("GET", "/api/v1/info") | ("POST", "/api/v1/login" | "/api/v1/logout") | ("PUT", "/api/v1/config/auth"))
}

fn write(req: &Request) -> bool {
    req.method != "GET"
}

/// The REST gate: `Err` = answer this instead.  A WebSocket upgrade without a password in its
/// head goes through (it logs in with the cookie or `auth`).
pub fn gate(hub: &mut Hub, req: &Request, peer: IpAddr) -> Result<(), Error> {
    if open(req) {
        return Ok(());
    }
    let c = hub.auth.creds(req);
    let ws = req.path == "/api/v1/ws";
    match c.password {
        None if ws => Ok(()),
        None if c.session && write(req) && c.foreign => Err(Error::new(Code::Unauthorized, None, "a change from another site's page is refused")),
        None if c.session => Ok(()),
        p => hub.auth.authorize(p.as_deref(), peer),
    }
}

/// Whether a WebSocket upgrade is logged in: no password, one in its head (checked by
/// [`gate`]), or the cookie from the rack's own page.
pub fn ws_logged_in(hub: &Hub, req: &Request) -> bool {
    let c = hub.auth.creds(req);
    hub.auth.secret.is_none() || c.password.is_some() || (c.session && !c.foreign)
}

/// `POST /api/v1/login`, `/logout` and `PUT /api/v1/config/auth`; `false`: not one of them.
pub fn route(req: &Request, w: &mut TcpStream, hub: &mut Hub, peer: IpAddr) -> io::Result<bool> {
    let body = String::from_utf8_lossy(&req.body).into_owned();
    match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/api/v1/login") | ("POST", "/api/v1/logout") => {
            let res = match (req.path.ends_with("logout"), s::parse_auth(&body)) {
                (true, _) => Ok(None),
                (false, Ok((Some(p), _))) => hub.auth.authorize(Some(&p), peer).map(|()| hub.auth.secret),
                _ => Err(Error::new(Code::BadType, None, "{\"password\": \"..\"}")),
            };
            match res {
                Ok(secret) => {
                    let t = secret.map(|k| s::session_token(&k));
                    let tok = t.as_ref().map(|t| String::from_utf8_lossy(t).into_owned()).unwrap_or_default();
                    let age = if t.is_some() { SESSION_AGE_S } else { 0 };
                    let cookie = format!("{}={tok}; Path=/api; Max-Age={age}; HttpOnly; SameSite=Strict", s::session_cookie());
                    let b = format!(r#"{{"ok":true,"auth":{}}}"#, t.is_some());
                    net::respond(w, 200, "application/json", &[("Set-Cookie", &cookie)], b.as_bytes())?;
                }
                Err(e) => net::json(w, e.code.http(), &json_of(|o| proto::write_error_body(&e, o)))?,
            }
            Ok(true)
        }
        ("PUT", "/api/v1/config/auth") => {
            // `rack_server::Server::auth_change`
            let res = s::parse_auth(&body).map_err(|m| Error::new(Code::BadType, None, m)).and_then(|(new, current)| {
                if hub.auth.secret.is_some() {
                    if current.is_none() {
                        return Err(Error::new(Code::Unauthorized, None, "changing or clearing the password needs the current one (\"current\")"));
                    }
                    hub.auth.authorize(current.as_deref(), peer)?;
                }
                match new {
                    None => Ok(None),
                    Some(p) => {
                        s::password_valid(&p).map_err(|m| Error::new(Code::Range, None, m))?;
                        Ok(Some(hub.auth.new_secret(&p)))
                    }
                }
            });
            match res {
                Ok(secret) => {
                    hub.set_password(secret);
                    net::json(w, 200, &format!(r#"{{"ok":true,"system":{{"auth":{}}}}}"#, secret.is_some()))?;
                }
                Err(e) => net::json(w, e.code.http(), &json_of(|o| proto::write_error_body(&e, o)))?,
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}
