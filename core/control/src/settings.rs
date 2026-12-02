// SPDX-License-Identifier: AGPL-3.0-or-later
//! The rack's system settings (`/system/name`, `/system/auth`, `/system/panel`): one record the
//! M7 keeps in its settings store (`system/settings`, opaque there) and the M4 applies.  The rack
//! name gives the network host name ([`hostname`]: DHCP option 12, mDNS), the password gates the
//! API's writes (C10, [`Secret`]), the panel settings go to the front panel.  Changed through
//! `PUT /api/v1/config/system` and `PUT /api/v1/config/auth` ([`crate::rack_server`]) or the
//! front panel; every client hears the stored result.

use crate::*;
use sha2::{Digest, Sha256};

/// [`Settings::encode`]'s length.
pub const RECORD_BYTES: usize = 64;
const VERSION: u8 = 1;
/// A password (or PIN) is 4 to 64 printable ASCII characters.
pub const MIN_PASSWORD: usize = 4;
pub const MAX_PASSWORD: usize = 64;
/// The host name a rack without a usable name gets (the DHCP name before names were kept).
pub const DEFAULT_HOSTNAME: &str = "osrf-rack";
/// The rack's name until one is set: its host name is [`DEFAULT_HOSTNAME`].
pub const DEFAULT_NAME: &str = "OSRF Rack";
pub type Hostname = String<NAME_LEN>;

/// A stored password: SHA-256 over a per-rack salt and the password.  The rack keeps no
/// plain text; the password itself crosses the network in the clear (no TLS on the rack).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Secret {
    pub salt: [u8; 8],
    pub hash: [u8; 32],
}

impl Secret {
    pub fn new(salt: [u8; 8], password: &str) -> Secret {
        Secret { salt, hash: digest(&salt, password) }
    }
    /// Constant-time in the hash (not the length of what was typed).
    pub fn matches(&self, password: &str) -> bool {
        let h = digest(&self.salt, password);
        h.iter().zip(self.hash.iter()).fold(0u8, |d, (a, b)| d | (a ^ b)) == 0
    }
}

fn digest(salt: &[u8; 8], password: &str) -> [u8; 32] {
    let mut s = Sha256::new();
    s.update(b"osrf-rack-auth\0");
    s.update(salt);
    s.update(password.as_bytes());
    s.finalize().into()
}

/// The session's texts: its hash label, hex digits, and the `Set-Cookie` line, cut at the token
/// ([`SET_COOKIE_AGE`]: the Max-Age).  A named static, not string literals: the M4 keeps
/// `osrf_control`'s named rodata in its OCRAM with the code (`profiles/rt1176_rack_m4/memory.x`),
/// literals in its code TCM, which is full.
static SESSION_TEXT: [u8; 109] = *b"osrf-rack-session\00123456789abcdefSet-Cookie: osrf_session=; Path=/api; Max-Age=; HttpOnly; SameSite=Strict\r\n";
/// The session cookie's name (`osrf_session`).
pub fn session_cookie() -> &'static str {
    text(&SESSION_TEXT[46..58])
}
/// The `Set-Cookie` line in three parts: before the token, between the token and the Max-Age
/// seconds, after them (CRLF included).
pub fn set_cookie_parts() -> [&'static str; 3] {
    [text(&SESSION_TEXT[34..59]), text(&SESSION_TEXT[59..80]), text(&SESSION_TEXT[80..])]
}
fn text(b: &'static [u8]) -> &'static str {
    core::str::from_utf8(b).unwrap_or("")
}

/// The session token for `secret`, 32 hex characters: a hash of a fixed label and the stored
/// salted hash, so the rack keeps nothing more, a session outlives a reboot, and every session
/// ends when the password is changed or cleared.  Never the password.
pub fn session_token(secret: &Secret) -> [u8; 32] {
    let mut s = Sha256::new();
    s.update(&SESSION_TEXT[..18]);
    s.update(secret.salt);
    s.update(secret.hash);
    let h: [u8; 32] = s.finalize().into();
    let hex = &SESSION_TEXT[18..34];
    let mut t = [0u8; 32];
    for (k, b) in h[..16].iter().enumerate() {
        t[2 * k] = hex[(b >> 4) as usize];
        t[2 * k + 1] = hex[(b & 15) as usize];
    }
    t
}

/// Whether a `Cookie` header holds `secret`'s session (constant time in the token).
pub fn cookie_session(cookie: &str, secret: &Secret) -> bool {
    let t = session_token(secret);
    cookie.split(';').filter_map(|kv| kv.trim().split_once('=')).any(|(k, v)| {
        k == session_cookie() && v.len() == t.len() && v.bytes().zip(t.iter()).fold(0u8, |d, (a, b)| d | (a ^ b)) == 0
    })
}

/// A password the rack takes: [`MIN_PASSWORD`]..=[`MAX_PASSWORD`] printable ASCII characters.
pub fn password_valid(p: &str) -> Result<(), &'static str> {
    if p.len() < MIN_PASSWORD || p.len() > MAX_PASSWORD {
        return Err("a password (or PIN) has 4 to 64 characters");
    }
    if !p.bytes().all(|c| (0x20..0x7F).contains(&c)) {
        return Err("a password takes printable ASCII characters only");
    }
    Ok(())
}

/// The front panel's display settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panel {
    /// Backlight, percent ([`Panel::MIN_BRIGHTNESS`]..=100).
    pub brightness: u8,
    /// Seconds without a touch before the display dims; 0 = never.
    pub timeout_s: u16,
    /// Settings changes from the panel are refused while locked (it still shows the state).
    pub lock: bool,
}

impl Panel {
    pub const MIN_BRIGHTNESS: u8 = 5;
    pub const MAX_TIMEOUT_S: u16 = 3600;
    pub const DEFAULT: Panel = Panel { brightness: 80, timeout_s: 0, lock: false };
    pub fn valid(&self) -> Result<(), &'static str> {
        if !(Self::MIN_BRIGHTNESS..=100).contains(&self.brightness) {
            return Err("brightness is 5 to 100 percent");
        }
        if self.timeout_s > Self::MAX_TIMEOUT_S {
            return Err("timeout_s is 0 (never) to 3600");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub name: Name,
    pub auth: Option<Secret>,
    pub panel: Panel,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { name: crate::name(DEFAULT_NAME), auth: None, panel: Panel::DEFAULT }
    }
}

/// A rack name the rack takes: 1 to 16 printable ASCII characters, no spaces around them.
pub fn name_valid(n: &str) -> Result<(), &'static str> {
    if n.is_empty() || n.len() > NAME_LEN {
        return Err("a rack name has 1 to 16 characters");
    }
    if !n.bytes().all(|c| (0x20..0x7F).contains(&c)) {
        return Err("a rack name takes printable ASCII characters only");
    }
    if n.trim() != n {
        return Err("a rack name has no spaces at its start or end");
    }
    Ok(())
}

/// The network host name for rack name `name` (RFC 1123 label): lower case letters and digits,
/// every other run of characters one `-`, none at the ends; a name with no letter gets the
/// `rack-` prefix, an empty result is [`DEFAULT_HOSTNAME`].  "FOH Rack #2" -> "foh-rack-2".
pub fn hostname(name: &str) -> Hostname {
    let mut h = Hostname::new();
    let mut dash = false;
    for c in name.bytes() {
        if c.is_ascii_alphanumeric() {
            if dash && !h.is_empty() {
                let _ = h.push('-');
            }
            dash = false;
            if h.push(c.to_ascii_lowercase() as char).is_err() {
                break;
            }
        } else {
            dash = true;
        }
    }
    while h.ends_with('-') {
        h.pop();
    }
    if h.is_empty() {
        return Hostname::try_from(DEFAULT_HOSTNAME).unwrap_or_default();
    }
    if !h.bytes().any(|c| c.is_ascii_alphabetic()) {
        let mut p = Hostname::try_from("rack-").unwrap_or_default();
        for c in h.chars() {
            if p.push(c).is_err() {
                break;
            }
        }
        return p;
    }
    h
}

impl Settings {
    pub fn hostname(&self) -> Hostname {
        hostname(&self.name)
    }

    /// `[version, name length, name (16), flags (bit 0 a password, bit 1 panel lock),
    /// brightness, timeout_s (LE u16), salt (8), hash (32), 0, 0]`.
    pub fn encode(&self) -> [u8; RECORD_BYTES] {
        let mut b = [0u8; RECORD_BYTES];
        b[0] = VERSION;
        let n = self.name.as_bytes();
        b[1] = n.len() as u8;
        b[2..2 + n.len()].copy_from_slice(n);
        b[18] = self.auth.is_some() as u8 | (self.panel.lock as u8) << 1;
        b[19] = self.panel.brightness;
        b[20..22].copy_from_slice(&self.panel.timeout_s.to_le_bytes());
        if let Some(s) = &self.auth {
            b[22..30].copy_from_slice(&s.salt);
            b[30..62].copy_from_slice(&s.hash);
        }
        b
    }

    /// The record the rack keeps, as the M7 publishes it: all zero (version 0) when none is
    /// kept, the defaults; otherwise [`Settings::decode`].  `None` (a record this firmware cannot
    /// read: another version's, or damaged) must not be taken as the defaults, which would drop
    /// the password ([`crate::rack_server::Server::set_settings_unreadable`]).
    pub fn decode_stored(b: &[u8]) -> Option<Settings> {
        if b.len() == RECORD_BYTES && b.iter().all(|x| *x == 0) {
            return Some(Settings::default());
        }
        Settings::decode(b)
    }

    /// `None` for another version, a bad name or values out of range.
    pub fn decode(b: &[u8]) -> Option<Settings> {
        if b.len() != RECORD_BYTES || b[0] != VERSION || b[1] as usize > NAME_LEN || b[18] > 3 {
            return None;
        }
        let name = core::str::from_utf8(&b[2..2 + b[1] as usize]).ok()?;
        name_valid(name).ok()?;
        let panel = Panel { brightness: b[19], timeout_s: u16::from_le_bytes([b[20], b[21]]), lock: b[18] & 2 != 0 };
        panel.valid().ok()?;
        let auth = (b[18] & 1 != 0).then(|| Secret { salt: b[22..30].try_into().unwrap(), hash: b[30..62].try_into().unwrap() });
        Some(Settings { name: crate::name(name), auth, panel })
    }
}

/// A salt for a new [`Secret`] from what the caller has that changes (the MAC, the time, a
/// count).
pub fn salt(seed: &[&[u8]]) -> [u8; 8] {
    let mut s = Sha256::new();
    for b in seed {
        s.update(b);
    }
    let h: [u8; 32] = s.finalize().into();
    h[..8].try_into().unwrap()
}

/// A `PUT /api/v1/config/auth` body: `{"password": "<new>" | null, "current": "<old>"}`; the
/// new password (`None`: clear it) and the current one if given.
pub fn parse_auth(body: &str) -> Result<(Option<String<MAX_PASSWORD>>, Option<String<MAX_PASSWORD>>), &'static str> {
    use crate::json::{Reader, Value};
    let mut new: Option<Option<String<MAX_PASSWORD>>> = None;
    let mut current = None;
    let mut bad = false;
    Reader::new(body)
        .object::<16>(|k, r| {
            match k {
                "password" => match r.value()? {
                    Value::Null => new = Some(None),
                    Value::Str(s) => match String::try_from(s.as_str()) {
                        Ok(s) => new = Some(Some(s)),
                        Err(_) => bad = true,
                    },
                    _ => bad = true,
                },
                "current" => match r.value()? {
                    Value::Str(s) => current = String::try_from(s.as_str()).ok(),
                    _ => bad = true,
                },
                _ => {
                    r.skip()?;
                }
            }
            Ok(())
        })
        .map_err(|_| "malformed JSON (a password is at most 64 characters)")?;
    if bad {
        return Err("\"password\" is a string (null clears it), \"current\" a string");
    }
    let new = new.ok_or("\"password\": the new password, or null to clear it")?;
    Ok((new, current))
}

/// The password in an `Authorization` header: `Bearer <password>`, or `Basic` with any user
/// name (what a browser's own login prompt sends).
pub fn header_password<'a>(v: &str, buf: &'a mut [u8; 96]) -> Option<&'a str> {
    let v = v.trim();
    if let Some(p) = v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")) {
        let p = p.trim().as_bytes();
        let n = p.len().min(buf.len());
        buf[..n].copy_from_slice(&p[..n]);
        return core::str::from_utf8(&buf[..n]).ok();
    }
    let b64 = v.strip_prefix("Basic ").or_else(|| v.strip_prefix("basic "))?.trim();
    let n = base64_decode(b64, buf)?;
    let s = core::str::from_utf8(&buf[..n]).ok()?;
    s.split_once(':').map(|(_, p)| p)
}

fn base64_decode(s: &str, out: &mut [u8]) -> Option<usize> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let s = s.trim_end_matches('=').as_bytes();
    let (mut acc, mut bits, mut n) = (0u32, 0u32, 0usize);
    for &c in s {
        acc = acc << 6 | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            *out.get_mut(n)? = (acc >> bits) as u8;
            n += 1;
        }
    }
    Some(n)
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_an_empty_record_means_the_defaults() {
        // version 0, all zero: nothing kept
        assert_eq!(Settings::decode_stored(&[0; RECORD_BYTES]), Some(Settings::default()));
        let mut kept = Settings::default();
        kept.auth = Some(Secret::new([3; 8], "1234"));
        assert_eq!(Settings::decode_stored(&kept.encode()), Some(kept.clone()));
        // anything else that does not decode: unreadable, not "no password"
        let mut other = kept.encode();
        other[0] = 2;
        assert_eq!(Settings::decode_stored(&other), None);
        let mut stray = [0u8; RECORD_BYTES];
        stray[40] = 1;
        assert_eq!(Settings::decode_stored(&stray), None);
        assert_eq!(Settings::decode_stored(&[0; 10]), None);
    }

    use super::*;

    #[test]
    fn hostnames_from_rack_names() {
        assert_eq!(hostname("FOH Rack #2").as_str(), "foh-rack-2");
        assert_eq!(hostname("OSRF Rack").as_str(), DEFAULT_HOSTNAME);
        assert_eq!(hostname("  --Mon__L--").as_str(), "mon-l");
        assert_eq!(hostname("!!!").as_str(), DEFAULT_HOSTNAME);
        assert_eq!(hostname("12").as_str(), "rack-12");
        assert_eq!(hostname("ABCDEFGHIJKLMNOP").as_str(), "abcdefghijklmnop");
    }

    #[test]
    fn a_record_round_trips() {
        let mut s = Settings::default();
        assert_eq!(Settings::decode(&s.encode()), Some(s.clone()));
        s.name = crate::name("Stage Left");
        s.auth = Some(Secret::new([1, 2, 3, 4, 5, 6, 7, 8], "1234"));
        s.panel = Panel { brightness: 40, timeout_s: 120, lock: true };
        let b = s.encode();
        assert_eq!(Settings::decode(&b), Some(s.clone()));
        let mut bad = b;
        bad[0] = 2;
        assert_eq!(Settings::decode(&bad), None);
        let mut bad = b;
        bad[19] = 101;
        assert_eq!(Settings::decode(&bad), None);
    }

    #[test]
    fn passwords_are_checked_by_hash() {
        let s = Secret::new([9; 8], "letmein");
        assert!(s.matches("letmein"));
        assert!(!s.matches("letmein "));
        assert!(!s.matches(""));
        assert_ne!(Secret::new([8; 8], "letmein").hash, s.hash);
        assert!(password_valid("123").is_err());
        assert!(password_valid("1234").is_ok());
        assert!(password_valid("caf\u{e9}1").is_err());
    }

    #[test]
    fn authorization_headers() {
        let mut b = [0u8; 96];
        assert_eq!(header_password("Bearer s3cret", &mut b), Some("s3cret"));
        // "admin:s3cret"
        assert_eq!(header_password("Basic YWRtaW46czNjcmV0", &mut b), Some("s3cret"));
        assert_eq!(header_password("Basic !!", &mut b), None);
        assert_eq!(header_password("Digest x", &mut b), None);
    }
}
