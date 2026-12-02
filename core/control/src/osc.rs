// SPDX-License-Identifier: AGPL-3.0-or-later
//! OSC 1.0 messages (no bundles) and the `/osrf` address space (API.md §7, C9).

use crate::apply::{Applied, Code, Error, Txn};
use crate::fader;
use crate::json::{BufWriter, Reader, Value};
use crate::meta::{desc, Kind};
use crate::tree::{self, Leaf, Target};
use crate::*;
use heapless::{String, Vec};

pub const PREFIX: &str = "/osrf";
pub const MAX_ARGS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Arg<'a> {
    Int(i32),
    Float(f32),
    Str(&'a str),
    Blob(&'a [u8]),
    True,
    False,
}

#[derive(Debug, PartialEq)]
pub struct Message<'a> {
    pub addr: &'a str,
    pub args: Vec<Arg<'a>, MAX_ARGS>,
}

fn padded(n: usize) -> usize {
    (n + 4) & !3
}

fn read_str<'a>(b: &'a [u8], pos: &mut usize) -> Option<&'a str> {
    let rest = b.get(*pos..)?;
    let end = rest.iter().position(|&c| c == 0)?;
    let s = core::str::from_utf8(&rest[..end]).ok()?;
    *pos += padded(end);
    if *pos > b.len() {
        return None;
    }
    Some(s)
}

/// Parses one OSC message.  Bundles (`#bundle`) are refused.
pub fn parse(b: &[u8]) -> Option<Message<'_>> {
    let mut pos = 0;
    let addr = read_str(b, &mut pos)?;
    if !addr.starts_with('/') {
        return None;
    }
    let mut args = Vec::new();
    if pos >= b.len() {
        return Some(Message { addr, args }); // no type tag string: no arguments
    }
    let tags = read_str(b, &mut pos)?;
    let tags = tags.strip_prefix(',')?;
    for t in tags.bytes() {
        let a = match t {
            b'i' => {
                let v = i32::from_be_bytes(b.get(pos..pos + 4)?.try_into().ok()?);
                pos += 4;
                Arg::Int(v)
            }
            b'f' => {
                let v = f32::from_be_bytes(b.get(pos..pos + 4)?.try_into().ok()?);
                pos += 4;
                Arg::Float(v)
            }
            b's' => Arg::Str(read_str(b, &mut pos)?),
            b'b' => {
                let n = u32::from_be_bytes(b.get(pos..pos + 4)?.try_into().ok()?) as usize;
                pos += 4;
                // checked: `n` is the packet's, up to u32::MAX (the M4's usize::MAX)
                let blob = b.get(pos..pos.checked_add(n)?)?;
                pos += n.checked_add(3)? & !3;
                Arg::Blob(blob)
            }
            b'T' => Arg::True,
            b'F' => Arg::False,
            _ => return None,
        };
        args.push(a).ok()?;
    }
    Some(Message { addr, args })
}

/// Encodes a message; returns its length.
pub fn encode(addr: &str, args: &[Arg<'_>], out: &mut [u8]) -> Option<usize> {
    let mut pos = 0;
    let put = |bytes: &[u8], pad_to: usize, out: &mut [u8], pos: &mut usize| -> Option<()> {
        let end = *pos + pad_to;
        let dst = out.get_mut(*pos..end)?;
        dst.fill(0);
        dst[..bytes.len()].copy_from_slice(bytes);
        *pos = end;
        Some(())
    };
    put(addr.as_bytes(), padded(addr.len()), out, &mut pos)?;
    let mut tags: String<8> = String::new();
    tags.push(',').ok()?;
    for a in args {
        tags.push(match a {
            Arg::Int(_) => 'i',
            Arg::Float(_) => 'f',
            Arg::Str(_) => 's',
            Arg::Blob(_) => 'b',
            Arg::True => 'T',
            Arg::False => 'F',
        })
        .ok()?;
    }
    put(tags.as_bytes(), padded(tags.len()), out, &mut pos)?;
    for a in args {
        match a {
            Arg::Int(v) => put(&v.to_be_bytes(), 4, out, &mut pos)?,
            Arg::Float(v) => put(&v.to_be_bytes(), 4, out, &mut pos)?,
            Arg::Str(s) => put(s.as_bytes(), padded(s.len()), out, &mut pos)?,
            Arg::Blob(bl) => {
                put(&(bl.len() as u32).to_be_bytes(), 4, out, &mut pos)?;
                put(bl, (bl.len() + 3) & !3, out, &mut pos)?;
            }
            Arg::True | Arg::False => {}
        }
    }
    Some(pos)
}

/// What an incoming `/osrf...` message asks for.
#[derive(Debug, PartialEq)]
pub enum Request<'a> {
    Set { leaf: Leaf, value: Value },
    Get { leaf: Leaf, normalized: bool },
    Subscribe { seconds: u32 },
    Meters { rate_hz: u32 },
    Action { name: &'a str, args: &'a str },
}

fn arg_num(a: &Arg) -> Option<f32> {
    match a {
        Arg::Int(i) => Some(*i as f32),
        Arg::Float(f) => Some(*f),
        Arg::True => Some(1.0),
        Arg::False => Some(0.0),
        _ => None,
    }
}

/// Maps a message onto a request.  Disruptive and read-only leaves and
/// `system/osc/write = false` are refused here (C7, C10).
pub fn request<'a>(st: &State, m: &Message<'a>) -> Result<Request<'a>, Error> {
    let rest = m
        .addr
        .strip_prefix(PREFIX)
        .ok_or(Error::new(Code::BadPath, None, "not /osrf"))?;
    match rest {
        "/subscribe" => {
            let s = m.args.first().and_then(arg_num).unwrap_or(10.0);
            return Ok(Request::Subscribe {
                seconds: s.clamp(1.0, 60.0) as u32,
            });
        }
        "/meters" => {
            let r = m.args.first().and_then(arg_num).unwrap_or(30.0);
            return Ok(Request::Meters {
                rate_hz: r.clamp(0.0, 30.0) as u32,
            });
        }
        _ => {}
    }
    if let Some(name) = rest.strip_prefix("/action/") {
        if !st.system.osc_write {
            return Err(Error::new(Code::ReadOnly, None, "OSC writes are off"));
        }
        let args = match m.args.first() {
            Some(Arg::Str(s)) => *s,
            _ => "",
        };
        return Ok(Request::Action { name, args });
    }
    let (normalized, path) = match rest.strip_prefix("/n/") {
        Some(_) => (true, &rest[2..]),
        None => (false, rest),
    };
    let leaf = match tree::parse(st, path) {
        Some(Target::Leaf(l)) => l,
        _ => return Err(Error::new(Code::BadPath, None, "no such path")),
    };
    let Some(arg) = m.args.first() else {
        return Ok(Request::Get { leaf, normalized });
    };
    let d = desc(leaf);
    if !st.system.osc_write {
        return Err(Error::new(Code::ReadOnly, Some(leaf), "OSC writes are off"));
    }
    if !d.rw {
        return Err(Error::new(Code::ReadOnly, Some(leaf), "read-only"));
    }
    if d.disruptive {
        return Err(Error::new(
            Code::NeedsConfirm,
            Some(leaf),
            "disruptive settings cannot be changed over OSC",
        ));
    }
    let value = match (d.kind, arg) {
        (Kind::Bool, a) => Value::Bool(
            arg_num(a).ok_or(Error::new(
                Code::BadType,
                Some(leaf),
                "expected a number or T/F",
            ))? >= 0.5,
        ),
        (Kind::Num | Kind::Int, a) => {
            let x = arg_num(a).ok_or(Error::new(Code::BadType, Some(leaf), "expected a number"))?;
            Value::Num(if !normalized {
                x
            } else if d.fader {
                fader::norm_to_db(x)
            } else {
                d.min + x.clamp(0.0, 1.0) * (d.max - d.min)
            })
        }
        (Kind::Str | Kind::Enum | Kind::Ip, Arg::Str(s)) => Value::Str(
            String::try_from(*s)
                .map_err(|_| Error::new(Code::Range, Some(leaf), "string too long"))?,
        ),
        (Kind::Enum, a) if normalized && arg_num(a).is_some() => {
            let k =
                (arg_num(a).unwrap().clamp(0.0, 1.0) * (d.options.len() - 1) as f32 + 0.5) as usize;
            Value::Str(String::try_from(d.options[k]).unwrap_or_default())
        }
        _ => return Err(Error::new(Code::BadType, Some(leaf), "wrong argument type")),
    };
    Ok(Request::Set { leaf, value })
}

/// Applies a `Set` (one leaf, no confirm).
pub fn apply_set(st: &mut State, leaf: Leaf, value: &Value) -> Result<Applied, Error> {
    let mut t = Txn::new(st, false);
    t.set(leaf, value)?;
    t.commit(st)
}

/// Encodes a leaf's current value as `/osrf[/n]<path> <arg>`: numbers as
/// `f`, booleans as `i` 0/1 (what most controllers accept), strings as `s`,
/// arrays and null as their JSON text in an `s`.
pub fn encode_leaf(st: &State, leaf: Leaf, normalized: bool, out: &mut [u8]) -> Option<usize> {
    let mut addr_buf = [0u8; 96];
    let mut aw = BufWriter::new(&mut addr_buf);
    core::fmt::Write::write_str(&mut aw, if normalized { "/osrf/n" } else { PREFIX }).ok()?;
    leaf.write_path(&mut aw).ok()?;
    let alen = aw.len;
    // Room for a carrier's `warnings` array (two pair notes plus its own).
    let mut val_buf = [0u8; 192];
    let mut vw = BufWriter::new(&mut val_buf);
    tree::write_leaf(st, leaf, &mut vw).ok()?;
    let vlen = vw.len;
    let addr = core::str::from_utf8(&addr_buf[..alen]).ok()?;
    let text = core::str::from_utf8(&val_buf[..vlen]).ok()?;
    let d = desc(leaf);
    let strbuf: String<64>;
    let arg = match Reader::new(text).value() {
        Ok(Value::Num(n)) => Arg::Float(if !normalized {
            n
        } else if d.fader {
            fader::db_to_norm(n)
        } else if d.max > d.min {
            ((n - d.min) / (d.max - d.min)).clamp(0.0, 1.0)
        } else {
            n
        }),
        Ok(Value::Bool(b)) => Arg::Int(b as i32),
        Ok(Value::Str(s)) => {
            strbuf = s.as_str().try_into().ok()?;
            Arg::Str(strbuf.as_str())
        }
        _ => Arg::Str(text),
    };
    encode(addr, &[arg], out)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    #[test]
    fn blob_lengths_near_the_top_are_refused() {
        // `/a`, `,b`, then a blob length of u32::MAX and its neighbours: on the M4 (32-bit usize)
        // `pos + n` and the padding would overflow
        for n in [u32::MAX, u32::MAX - 1, u32::MAX - 3, u32::MAX - 15, 0x8000_0000, 13] {
            let mut b = std::vec::Vec::from(&b"/a\0\0,b\0\0"[..]);
            b.extend_from_slice(&n.to_be_bytes());
            b.extend_from_slice(&[0u8; 12]);
            assert_eq!(parse(&b), None, "{n}");
        }
    }

    fn msg(addr: &str, args: &[Arg]) -> ([u8; 128], usize) {
        let mut b = [0u8; 128];
        let n = encode(addr, args, &mut b).unwrap();
        (b, n)
    }

    fn st() -> State {
        let mut s = State::new();
        s.slots[0].module = Some(analog_module("a"));
        s.carriers[0].radio = Some(si4463_radio());
        s.system.osc_write = true;
        s
    }

    #[test]
    fn encode_parse_round_trip() {
        let mut b = [0u8; 128];
        let n = encode("/osrf/mixes/0/master/gain_db", &[Arg::Float(-6.0)], &mut b).unwrap();
        assert_eq!(n % 4, 0);
        let m = parse(&b[..n]).unwrap();
        assert_eq!(m.addr, "/osrf/mixes/0/master/gain_db");
        assert_eq!(m.args[0], Arg::Float(-6.0));
        let (b2, n) = msg(
            "/x",
            &[
                Arg::Str("abcd"),
                Arg::Blob(&[1, 2, 3]),
                Arg::True,
                Arg::Int(-2),
            ],
        );
        let m = parse(&b2[..n]).unwrap();
        assert_eq!(
            &m.args[..],
            &[
                Arg::Str("abcd"),
                Arg::Blob(&[1, 2, 3]),
                Arg::True,
                Arg::Int(-2)
            ]
        );
        assert!(parse(b"#bundle\0").is_none());
    }

    #[test]
    fn set_get_normalized() {
        let mut s = st();
        let (b, n) = msg("/osrf/n/mixes/1/sends/0/gain_db", &[Arg::Float(0.75)]);
        let m = parse(&b[..n]).unwrap();
        let Request::Set { leaf, value } = request(&s, &m).unwrap() else {
            panic!()
        };
        apply_set(&mut s, leaf, &value).unwrap();
        assert_eq!(s.mixes[1].sends[0].gain, 0);
        // Get it back normalized.
        let mut out = [0u8; 128];
        let n = encode_leaf(&s, leaf, true, &mut out).unwrap();
        let m = parse(&out[..n]).unwrap();
        assert_eq!(m.addr, "/osrf/n/mixes/1/sends/0/gain_db");
        assert_eq!(m.args[0], Arg::Float(0.75));
        // Bool via int.
        let (b, n) = msg("/osrf/mixes/1/master/mute", &[Arg::Int(1)]);
        let Request::Set { leaf, value } = request(&s, &parse(&b[..n]).unwrap()).unwrap() else {
            panic!()
        };
        apply_set(&mut s, leaf, &value).unwrap();
        assert!(s.mixes[1].master_mute);
        // A get has no argument.
        let (b, n) = msg("/osrf/mixes/1/name", &[]);
        assert!(matches!(
            request(&s, &parse(&b[..n]).unwrap()).unwrap(),
            Request::Get {
                normalized: false,
                ..
            }
        ));
    }

    #[test]
    fn disruptive_and_write_off_refused() {
        let mut s = st();
        let (b, n) = msg("/osrf/carriers/0/freq_khz", &[Arg::Int(500_000)]);
        assert_eq!(
            request(&s, &parse(&b[..n]).unwrap()).unwrap_err().code,
            Code::NeedsConfirm
        );
        s.system.osc_write = false;
        let (b, n) = msg("/osrf/mixes/0/master/mute", &[Arg::Int(1)]);
        assert_eq!(
            request(&s, &parse(&b[..n]).unwrap()).unwrap_err().code,
            Code::ReadOnly
        );
    }
}
