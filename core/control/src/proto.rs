// SPDX-License-Identifier: AGPL-3.0-or-later
//! The JSON envelope shared by WebSocket messages and REST bodies (API.md
//! §2-3): parse a client message, apply a `changes` map, and write the
//! `hello` / `result` / `changed` / `status` messages and error bodies.

use crate::apply::{Applied, Code, Error, Txn};
use crate::json::{write_str, JsonError, Reader, Value};
use crate::tree::{write_leaf, Leaf};
use crate::*;
use core::fmt::{self, Write};
use heapless::String;

pub const API_VERSION: u32 = 1;

/// A client message or request body, with the spans of its nested parts
/// (they are read in a second pass, once `confirm` is known).
#[derive(Debug, Default, PartialEq)]
pub struct Envelope {
    pub op: String<16>,
    pub id: Option<u32>,
    pub path: Option<String<64>>,
    pub name: Option<String<24>>,
    pub value: Option<(usize, usize)>,
    pub changes: Option<(usize, usize)>,
    pub args: Option<(usize, usize)>,
    pub confirm: bool,
    pub if_rev: Option<u32>,
    pub rate_hz: Option<u32>,
    /// `meters`: `"json"` (the default) or `"binary"` (API.md §4 frames).
    pub format: Option<String<8>>,
}

fn bad_json(_: JsonError) -> Error {
    Error::new(Code::BadJson, None, "malformed JSON")
}

pub fn parse_envelope(msg: &str) -> Result<Envelope, Error> {
    let mut e = Envelope::default();
    let mut r = Reader::new(msg);
    r.object::<16>(|k, r| {
        match k {
            "op" => e.op = r.string()?,
            "path" => e.path = Some(r.string()?),
            "name" => e.name = Some(r.string()?),
            "value" => e.value = Some(r.skip()?),
            "changes" => e.changes = Some(r.skip()?),
            "args" => e.args = Some(r.skip()?),
            "confirm" => e.confirm = r.value()? == Value::Bool(true),
            "id" => e.id = Some(r.number()? as u32),
            "if_rev" => e.if_rev = Some(r.number()? as u32),
            "rate_hz" => e.rate_hz = Some(r.number()?.clamp(0.0, 1000.0) as u32),
            "format" => e.format = Some(r.string()?),
            _ => {
                r.skip()?;
            }
        }
        Ok(())
    })
    .map_err(bad_json)?;
    if !r.done() {
        return Err(Error::new(Code::BadJson, None, "trailing data"));
    }
    Ok(e)
}

pub fn span<'a>(msg: &'a str, s: Option<(usize, usize)>) -> &'a str {
    s.map(|(a, b)| &msg[a..b]).unwrap_or("")
}

/// Applies a `{path: value, ...}` object atomically.  Out of line: its copy of the state stays
/// out of the callers' frames.
#[inline(never)]
pub fn apply_changes(
    st: &mut State,
    changes: &str,
    confirm: bool,
    if_rev: Option<u32>,
) -> Result<Applied, Error> {
    if let Some(r) = if_rev {
        if r != st.rev {
            return Err(Error::new(
                Code::RevMismatch,
                None,
                "state changed since that revision",
            ));
        }
    }
    let mut txn = Txn::new(st, confirm);
    let mut err: Option<Error> = None;
    let mut r = Reader::new(changes);
    r.object::<64>(|path, r| {
        let v = r.value()?;
        if err.is_none() {
            if let Err(e) = txn.set_path(path, &v) {
                err = Some(e);
            }
        }
        Ok(())
    })
    .map_err(bad_json)?;
    if let Some(mut e) = err {
        if e.leaf.is_none() {
            e.message = "no such path";
        }
        return Err(e);
    }
    txn.commit(st)
}

/// Applies one `set`.
pub fn apply_one(st: &mut State, path: &str, value: &str, confirm: bool) -> Result<Applied, Error> {
    let v = Reader::new(value).value().map_err(bad_json)?;
    let mut txn = Txn::new(st, confirm);
    txn.set_path(path, &v)?;
    txn.commit(st)
}

/// `{"path": value, ...}` for the leaves in `applied`, read from `st`.
pub fn write_changes<W: Write>(st: &State, applied: &Applied, w: &mut W) -> fmt::Result {
    w.write_char('{')?;
    for (k, l) in applied.leaves.iter().enumerate() {
        if k > 0 {
            w.write_char(',')?;
        }
        write_leaf_entry(st, *l, w)?;
    }
    w.write_char('}')
}

pub fn write_leaf_entry<W: Write>(st: &State, l: Leaf, w: &mut W) -> fmt::Result {
    w.write_char('"')?;
    l.write_path(w)?;
    w.write_str("\":")?;
    write_leaf(st, l, w)
}

pub fn write_hello<W: Write>(st: &State, client: u32, w: &mut W) -> fmt::Result {
    write!(
        w,
        "{{\"op\":\"hello\",\"api\":{API_VERSION},\"rev\":{},\"topo\":{},\"client\":{client}}}",
        st.rev, st.topo
    )
}

/// The broadcast after a commit.  `by` is the client that made it (0 = the rack itself).
pub fn write_changed<W: Write>(st: &State, applied: &Applied, by: u32, w: &mut W) -> fmt::Result {
    write!(
        w,
        "{{\"op\":\"changed\",\"rev\":{},\"by\":{by},\"changes\":",
        st.rev
    )?;
    write_changes(st, applied, w)?;
    if applied.reload {
        w.write_str(",\"reload\":true")?;
    }
    w.write_char('}')
}

pub fn write_ok<W: Write>(
    st: &State,
    id: Option<u32>,
    applied: Option<&Applied>,
    w: &mut W,
) -> fmt::Result {
    w.write_str("{\"op\":\"result\"")?;
    if let Some(id) = id {
        write!(w, ",\"id\":{id}")?;
    }
    write!(w, ",\"ok\":true,\"rev\":{}", st.rev)?;
    if let Some(a) = applied {
        w.write_str(",\"applied\":")?;
        write_changes(st, a, w)?;
    }
    w.write_char('}')
}

/// `{"code":..,"path":..,"message":..}`
pub fn write_error_obj<W: Write>(e: &Error, w: &mut W) -> fmt::Result {
    write!(w, "{{\"code\":\"{}\"", e.code.as_str())?;
    if let Some(l) = e.leaf {
        w.write_str(",\"path\":\"")?;
        l.write_path(w)?;
        w.write_char('"')?;
    }
    w.write_str(",\"message\":")?;
    write_str(w, e.message)?;
    w.write_char('}')
}

pub fn write_result_err<W: Write>(id: Option<u32>, e: &Error, w: &mut W) -> fmt::Result {
    w.write_str("{\"op\":\"result\"")?;
    if let Some(id) = id {
        write!(w, ",\"id\":{id}")?;
    }
    w.write_str(",\"ok\":false,\"error\":")?;
    write_error_obj(e, w)?;
    w.write_char('}')
}

/// REST error body: `{"error": {...}}`.
pub fn write_error_body<W: Write>(e: &Error, w: &mut W) -> fmt::Result {
    w.write_str("{\"error\":")?;
    write_error_obj(e, w)?;
    w.write_char('}')
}

pub fn write_info<W: Write>(st: &State, w: &mut W) -> fmt::Result {
    write!(w, "{{\"api\":{API_VERSION},\"model\":")?;
    write_str(w, &st.system.model)?;
    w.write_str(",\"name\":")?;
    write_str(w, &st.system.name)?;
    w.write_str(",\"firmware\":")?;
    write_str(w, &st.system.fw_version)?;
    // open for discovery (C10): no serial here (`/system/serial`, behind the password)
    write!(w, ",\"auth\":{}}}", st.system.auth)
}

/// Every currently writable leaf as a `changes` map: the "show file" of `GET /api/v1/config`.
pub fn write_config<W: Write>(st: &State, w: &mut W) -> fmt::Result {
    w.write_char('{')?;
    let mut first = true;
    let mut res = Ok(());
    crate::tree::for_each_leaf(st, crate::tree::Node::Root, &mut |l| {
        // the leaves `stream::config_leaf` keeps (a show file never holds a value its own import
        // would refuse, nor the staged air settings)
        if res.is_err() || !crate::stream::config_leaf(st, l) {
            return;
        }
        res = (|| {
            if !first {
                w.write_char(',')?;
            }
            first = false;
            write_leaf_entry(st, l, w)
        })();
    });
    res?;
    w.write_char('}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::BufWriter;

    #[test]
    fn set_message_round_trip() {
        let mut st = State::new();
        st.slots[0].module = Some(analog_module("A"));
        let msg = r#"{"op":"set","path":"/mixes/1/sends/0/gain_db","value":-12.25,"id":7}"#;
        let e = parse_envelope(msg).unwrap();
        assert_eq!(e.op.as_str(), "set");
        assert_eq!(e.id, Some(7));
        let a = apply_one(
            &mut st,
            e.path.as_deref().unwrap(),
            span(msg, e.value),
            e.confirm,
        )
        .unwrap();
        let mut b = [0u8; 256];
        let mut w = BufWriter::new(&mut b);
        write_changed(&st, &a, 3, &mut w).unwrap();
        assert_eq!(
            w.as_str(),
            r#"{"op":"changed","rev":1,"by":3,"changes":{"/mixes/1/sends/0/gain_db":-12.3}}"#
        );
    }

    #[test]
    fn patch_with_confirm_after_changes() {
        let mut st = State::new();
        let msg = r#"{"op":"patch","changes":{"/carriers/0/link_mode":"direct","/mixes/0/name":"Drums"},"confirm":true}"#;
        let e = parse_envelope(msg).unwrap();
        let a = apply_changes(&mut st, span(msg, e.changes), e.confirm, e.if_rev).unwrap();
        assert_eq!(st.mixes[0].name.as_str(), "Drums");
        assert_eq!(a.leaves.len(), 3); // link_mode, latency_us, name
        let e2 = apply_changes(&mut st, r#"{"/nope":1}"#, false, None).unwrap_err();
        assert_eq!(e2.code, Code::BadPath);
        let e3 = apply_changes(&mut st, r#"{"/mixes/0/name":"x"}"#, false, Some(0)).unwrap_err();
        assert_eq!(e3.code, Code::RevMismatch);
        assert!(parse_envelope("{\"op\":").is_err());
    }

    #[test]
    fn config_export_imports_cleanly() {
        let mut st = State::new();
        st.carriers[0].radio = Some(si4463_radio());
        st.mixes[3].sends[5].gain = -35;
        let mut b = [0u8; 131072];
        let mut w = BufWriter::new(&mut b);
        write_config(&st, &mut w).unwrap();
        let cfg = w.as_str();
        let mut fresh = State::new();
        fresh.carriers[0].radio = Some(si4463_radio());
        let a = apply_changes(&mut fresh, cfg, true, None).unwrap();
        assert!(a.reload);
        assert_eq!(fresh.mixes[3].sends[5].gain, -35);
    }

    #[test]
    fn config_export_keeps_the_channel_pick_and_hand_frequencies() {
        let mut st = State::new();
        st.carriers[0].radio = Some(si4463_radio());
        st.carriers[1].radio = Some(si4463_radio());
        apply_changes(
            &mut st,
            r#"{"/carriers/0/group":"G4","/carriers/0/channel":1,"/carriers/1/freq_khz":471552}"#,
            true,
            None,
        )
        .unwrap();
        let mut b = [0u8; 131072];
        let mut w = BufWriter::new(&mut b);
        write_config(&st, &mut w).unwrap();
        let cfg = w.as_str();
        assert!(cfg.contains(r#""/carriers/0/freq_khz":481150,"/carriers/0/region":"us_part15","/carriers/0/group":"G4","/carriers/0/channel":1"#), "{cfg}");
        // Into a rack with picks of its own: the export wins, both ways round.
        let mut fresh = State::new();
        fresh.carriers[0].radio = Some(si4463_radio());
        fresh.carriers[1].radio = Some(si4463_radio());
        apply_changes(
            &mut fresh,
            r#"{"/carriers/0/freq_khz":500000,"/carriers/1/group":"G1","/carriers/1/channel":0}"#,
            true,
            None,
        )
        .unwrap();
        apply_changes(&mut fresh, cfg, true, None).unwrap();
        for c in 0..2 {
            assert_eq!(fresh.carriers[c].freq_khz, st.carriers[c].freq_khz);
            assert_eq!(fresh.carriers[c].selection(), st.carriers[c].selection());
        }
        assert!(fresh.carriers[1].selection().is_none());
    }
}
