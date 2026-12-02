// SPDX-License-Identifier: AGPL-3.0-or-later
//! The API as an OpenAPI 3.0 document (`docs/control/openapi.json`, `GET /api/v1/openapi.json`
//! on the host mock; the rack does not carry it), written from the crate's own tables so it
//! cannot drift: the endpoints ([`ENDPOINTS`]), the actions ([`ACTIONS`]) and every leaf of the
//! state document with its type, range and flags ([`crate::meta::each_pattern`]).  Each
//! operation says what a rack that applies settings itself does with it (`x-rack`: `applied`,
//! `held` by its API server, `read`, or `unsupported`), from [`crate::rack_sync`]'s own rules.
//!
//! The tests check the tables against the code (every endpoint routes on the rack server, every
//! action parses) and that the committed `docs/control/openapi.json` is this output
//! (`OSRF_WRITE_OPENAPI=1 cargo test -p osrf-control openapi` rewrites it).

use crate::json::write_str;
use crate::meta::{each_pattern, kind_str, Desc, Kind};
use crate::tree::{Leaf, Node};
use core::fmt::{self, Write};

/// What a rack (`rack_sync`) does with an endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rack {
    /// Answered from the applied state, or sent to the rack and answered once applied.
    Yes,
    /// Answered `unsupported` (501).
    No,
}

/// One REST endpoint: method, path (below `/api/v1`), summary, a query parameter it takes
/// (name, description) if any, and what the rack does.
pub struct Endpoint {
    pub method: &'static str,
    pub path: &'static str,
    pub summary: &'static str,
    pub query: Option<(&'static str, &'static str)>,
    pub rack: Rack,
}

const fn ep(method: &'static str, path: &'static str, summary: &'static str, query: Option<(&'static str, &'static str)>, rack: Rack) -> Endpoint {
    Endpoint { method, path, summary, query, rack }
}

/// The endpoints besides the state document's leaves (API.md §2.1).
pub const ENDPOINTS: &[Endpoint] = &[
    ep("get", "/info", "API version, model, name, firmware, and whether a password is set (auth): open for discovery even with one (C10)", None, Rack::Yes),
    ep("get", "/state", "The whole state document (API.md §1); ETag is its revision", None, Rack::Yes),
    ep("patch", "/state", "Changes, atomically: {\"changes\": {path: value}, \"confirm\": bool, \"if_rev\": n}", Some(("confirm", "1: confirm disruptive changes (C7)")), Rack::Yes),
    ep("get", "/meta", "The parameter table: every leaf pattern with type, range and flags", None, Rack::Yes),
    ep("get", "/chanplan", "The channel-plan tables; with carrier=c that carrier's groups and channels with advice", Some(("carrier", "0 or 1")), Rack::Yes),
    ep("get", "/link_modes", "The link modes in their fixed order with the layouts carrier c's radio takes", Some(("carrier", "0 or 1 (default 0)")), Rack::Yes),
    ep("get", "/meters", "One meter snapshot as JSON (inputs' and mixes' [peak, rms] level codes)", None, Rack::Yes),
    ep("get", "/config", "Every writable leaf and value as a changes map (a show file)", None, Rack::Yes),
    ep("put", "/config", "Imports a show file atomically (disruptive: confirm)", Some(("confirm", "1")), Rack::No),
    ep("get", "/config/network", "The stored network setting, the one in use, the host name and any trial waiting for its confirmation", None, Rack::Yes),
    ep("put", "/config/network", "A network setting: {\"mode\": \"dhcp\" | \"static\" | \"off\", \"address\", \"gateway\", \"dns\"} (confirm). One that moves the rack's address is a trial, put back in 60 s unless confirmed", Some(("confirm", "1")), Rack::Yes),
    ep("post", "/config/network/confirm", "Confirms the trial network setting; only from a connection to the new address", None, Rack::Yes),
    ep("get", "/config/system", "The rack name, its host name, whether a password is set, the front panel's display settings", None, Rack::Yes),
    ep("put", "/config/system", "{\"name\": .., \"panel\": {\"brightness\", \"timeout_s\", \"lock\"}}, any part", None, Rack::Yes),
    ep("put", "/config/auth", "Sets or clears the password: {\"password\": \"..\" | null, \"current\": \"..\"} (current needed when one is set)", None, Rack::Yes),
    ep("post", "/login", "The web UI's login: {\"password\": \"..\"}; sets the session cookie (HttpOnly, SameSite=Strict, 30 days) that stands for the password until it is changed or cleared", None, Rack::Yes),
    ep("post", "/logout", "Clears the session cookie", None, Rack::Yes),
    ep("get", "/firmware", "The rack's parts, their firmware versions and how each is updated", None, Rack::Yes),
    ep("post", "/firmware", "Stages a signed firmware bundle (the VisionCB rack updates over USB)", None, Rack::No),
    ep("get", "/update", "A firmware update staged over the rack's USB port, checked and waiting for its confirmation (audio runs until then), or null", None, Rack::Yes),
    ep("post", "/update/confirm", "Confirms the staged update: the audio stops, the update runs, the rack restarts (confirm; id: the update's, optional)", Some(("confirm", "1")), Rack::Yes),
    ep("post", "/update/cancel", "Drops the staged update; audio untouched (id: the update's, optional)", None, Rack::Yes),
    ep("get", "/scan", "RF scan of carrier c: per-channel RSSI on the selectable raster, display only (/features/scan)", Some(("carrier", "0 or 1")), Rack::No),
    ep("get", "/ws", "WebSocket upgrade: hello, changed, result, topology, meters (API.md §3, §4)", None, Rack::Yes),
];

/// One action (`POST /api/v1/actions/<name>`, WebSocket `{"op":"action","name":..}`): its name,
/// its args, whether it needs `confirm`, and whether a rack runs it.
pub struct Action {
    pub name: &'static str,
    pub args: &'static str,
    pub summary: &'static str,
    pub confirm: bool,
    pub rack: Rack,
}

const fn act(name: &'static str, args: &'static str, summary: &'static str, confirm: bool, rack: Rack) -> Action {
    Action { name, args, summary, confirm, rack }
}

/// The actions (API.md §2.4), as `actions::parse` and `rack_sync::Sync::action` know them.
pub const ACTIONS: &[Action] = &[
    act("apply", "{\"follow\": [mix ids]}", "Puts the staged air settings (/air) on air: layouts, then frequencies, then on/off", true, Rack::Yes),
    act("discard", "{}", "Drops the staged air settings", false, Rack::Yes),
    act("undo", "{}", "Stages what was on air before the last apply (apply puts it back)", false, Rack::Yes),
    act("preset_store", "{\"name\": \"..\"}", "Keeps the applied setup (air settings and every mix's name, route, level, mute) as a new preset (/features/presets)", false, Rack::Yes),
    act("preset_recall", "{\"id\": k, \"frequencies\": bool}", "Stages preset k under /air (its frequencies only with frequencies: true); apply puts it on air", false, Rack::Yes),
    act("preset_delete", "{\"id\": k}", "Deletes preset k", false, Rack::Yes),
    act("pair", "{\"mix\": m, \"seconds\": s}", "IR pairing (/features/pairing)", false, Rack::No),
    act("forget_pack", "{\"id\": \"hex\"}", "Forgets a pack (/features/packs)", false, Rack::No),
    act("identify", "{\"pack\": \"hex\"} or {\"slot\": s}", "Blinks a pack or a module", false, Rack::No),
    act("rekey", "{}", "A new rack stream key for every carrier", true, Rack::No),
    act("scene_store", "{\"id\": k, \"name\": \"..\"}", "Stores mix content and input names (never RF) as scene k", false, Rack::No),
    act("scene_recall", "{\"id\": k}", "Recalls scene k", false, Rack::No),
    act("scene_rename", "{\"id\": k, \"name\": \"..\"}", "Renames scene k", false, Rack::No),
    act("scene_delete", "{\"id\": k}", "Deletes scene k", false, Rack::No),
    act("mix_copy", "{\"from\": m, \"to\": m}", "Copies a mix's level and sends", false, Rack::No),
    act("mix_reset", "{\"mix\": m}", "Resets a mix's level and sends", false, Rack::No),
    act("move_mix", "{\"mix\": m, \"carrier\": c, \"position\": p, \"follow\": bool}", "Moves a mix to a free position of the other carrier", true, Rack::No),
    act("edit_mixes", "{\"carrier\", \"revision\", \"mode\", \"layout\", \"mixes\", \"inactive_layout\", \"inactive_mixes\"}", "A radio's whole layout, revision checked (API.md §8)", false, Rack::No),
    act("firmware_apply", "{}", "Applies the staged firmware", true, Rack::No),
    act("reboot", "{}", "Reboots the rack", true, Rack::No),
    act("factory_reset", "{}", "Factory defaults", true, Rack::No),
];

/// What a rack does with a leaf: `read` (read-only), `applied` (the rack applies it),
/// `held` (the API server holds it: /air, how clients pick inputs), `unsupported`.
pub fn rack_leaf(leaf: Leaf, d: &Desc) -> &'static str {
    if !d.rw {
        "read"
    } else if crate::rack_sync::local(leaf) {
        "held"
    } else if crate::rack_sync::owned(leaf, 0) {
        "applied"
    } else {
        "unsupported"
    }
}

fn schema<W: Write>(w: &mut W, d: &Desc) -> fmt::Result {
    match d.kind {
        Kind::Bool => w.write_str("{\"type\":\"boolean\"")?,
        Kind::Int => w.write_str("{\"type\":\"integer\"")?,
        Kind::Num => w.write_str("{\"type\":\"number\"")?,
        Kind::Str => w.write_str("{\"type\":\"string\"")?,
        Kind::Ip => w.write_str("{\"type\":\"string\",\"format\":\"ipv4\"")?,
        Kind::List => w.write_str("{\"type\":\"array\",\"items\":{}")?,
        Kind::Enum => w.write_str("{\"type\":\"string\"")?,
        Kind::Other => w.write_str("{\"description\":\"any JSON value\"")?,
    }
    if !d.options.is_empty() && d.kind == Kind::Enum {
        w.write_str(",\"enum\":[")?;
        for (k, o) in d.options.iter().enumerate() {
            if k > 0 {
                w.write_char(',')?;
            }
            write_str(w, o)?;
        }
        w.write_char(']')?;
    }
    if d.step > 0.0 && matches!(d.kind, Kind::Int | Kind::Num) {
        write!(w, ",\"minimum\":{},\"maximum\":{}", d.min, d.max)?;
    }
    if d.kind == Kind::Other {
        return w.write_char('}');
    }
    w.write_char('}')
}

fn params<W: Write>(w: &mut W, path: &str) -> fmt::Result {
    w.write_str("\"parameters\":[")?;
    let mut first = true;
    let mut rest = path;
    while let Some(a) = rest.find('{') {
        let b = rest[a..].find('}').map_or(rest.len(), |b| a + b);
        let name = &rest[a + 1..b];
        if !first {
            w.write_char(',')?;
        }
        first = false;
        w.write_str("{\"name\":")?;
        write_str(w, name)?;
        let ty = if name == "id" { "{\"type\":\"string\",\"description\":\"a pack's id, hex\"}" } else { "{\"type\":\"integer\",\"minimum\":0}" };
        write!(w, ",\"in\":\"path\",\"required\":true,\"schema\":{ty}}}")?;
        rest = &rest[(b + 1).min(rest.len())..];
    }
    w.write_char(']')
}

const OK: &str = "\"responses\":{\"200\":{\"description\":\"the value, or the result\",\"content\":{\"application/json\":{}}},\"default\":{\"description\":\"an error\",\"content\":{\"application/json\":{\"schema\":{\"$ref\":\"#/components/schemas/Error\"}}}}}";

/// The OpenAPI 3.0 document.
pub fn write_openapi<W: Write>(w: &mut W) -> fmt::Result {
    w.write_str("{\"openapi\":\"3.0.3\",\"info\":{\"title\":\"Rack control API\",\"version\":\"")?;
    write!(w, "{}", crate::proto::API_VERSION)?;
    w.write_str("\",\"description\":")?;
    write_str(
        w,
        "The rack's control API (docs/control/API.md), generated from core/control (openapi.rs). Every value has a path; GET reads it, PATCH /state (or the WebSocket `patch`) changes several atomically, PUT one. Air settings (mode, mixes on radios, widths, Deactivated, frequency, on/off) are staged under /air/carriers/{c} and go on air with the `apply` action. `x-rack` says what a rack that applies settings itself does: applied, held (by its API server), read, unsupported. WebSocket /api/v1/ws: hello, changed {rev, by, changes, reload}, result {id, ok, applied | error}, topology, binary meter frames (API.md §3, §4).",
    )?;
    w.write_str("},\"servers\":[{\"url\":\"http://{rack}/api/v1\",\"variables\":{\"rack\":{\"default\":\"192.168.1.50\",\"description\":\"the rack's address\"}}},{\"url\":\"/api/v1\",\"description\":\"the host this page came from (the control mock)\"}],\"paths\":{")?;
    let mut first = true;
    let mut sep = |w: &mut W| -> fmt::Result {
        if !first {
            w.write_char(',')?;
        }
        first = false;
        Ok(())
    };
    // the endpoints, merged by path
    let mut k = 0;
    while k < ENDPOINTS.len() {
        let path = ENDPOINTS[k].path;
        sep(w)?;
        write_str(w, path)?;
        w.write_str(":{")?;
        let mut j = k;
        while j < ENDPOINTS.len() && ENDPOINTS[j].path == path {
            let e = &ENDPOINTS[j];
            if j > k {
                w.write_char(',')?;
            }
            write!(w, "\"{}\":{{\"tags\":[\"endpoints\"],\"summary\":", e.method)?;
            write_str(w, e.summary)?;
            write!(w, ",\"x-rack\":\"{}\",\"parameters\":[", if e.rack == Rack::Yes { "applied" } else { "unsupported" })?;
            if let Some((q, d)) = e.query {
                w.write_str("{\"name\":")?;
                write_str(w, q)?;
                w.write_str(",\"in\":\"query\",\"required\":false,\"description\":")?;
                write_str(w, d)?;
                w.write_str(",\"schema\":{\"type\":\"string\"}}")?;
            }
            w.write_char(']')?;
            if matches!(e.method, "patch" | "put" | "post") {
                w.write_str(",\"requestBody\":{\"content\":{\"application/json\":{\"schema\":{\"type\":\"object\"}}}}")?;
            }
            write!(w, ",{OK}}}")?;
            j += 1;
        }
        w.write_char('}')?;
        k = j;
    }
    // the actions
    for a in ACTIONS {
        sep(w)?;
        write!(w, "\"/actions/{}\":{{\"post\":{{\"tags\":[\"actions\"],\"summary\":", a.name)?;
        write_str(w, a.summary)?;
        w.write_str(",\"description\":")?;
        let mut d: heapless::String<160> = heapless::String::new();
        let _ = write!(d, "args: {}{}", a.args, if a.confirm { "; needs confirm" } else { "" });
        write_str(w, &d)?;
        write!(w, ",\"x-rack\":\"{}\",\"parameters\":[", if a.rack == Rack::Yes { "applied" } else { "unsupported" })?;
        if a.confirm {
            w.write_str("{\"name\":\"confirm\",\"in\":\"query\",\"required\":true,\"schema\":{\"type\":\"string\",\"enum\":[\"1\"]}}")?;
        }
        write!(w, "],\"requestBody\":{{\"content\":{{\"application/json\":{{\"schema\":{{\"type\":\"object\"}}}}}}}},{OK}}}}}")?;
    }
    // every leaf of the state document
    let mut res = Ok(());
    each_pattern(&mut |leaf, d| {
        if res.is_err() {
            return;
        }
        res = (|| {
            sep(w)?;
            let mut p: heapless::String<96> = heapless::String::new();
            let _ = p.push_str("/state");
            let _ = crate::meta::write_pattern(leaf, &mut p);
            write_str(w, &p)?;
            let tag = if matches!(leaf.node, Node::Air | Node::AirCarriers | Node::AirCarrier(_)) { "air (staged)" } else { "state" };
            write!(w, ":{{\"get\":{{\"tags\":[\"{tag}\"],\"summary\":")?;
            let mut s: heapless::String<96> = heapless::String::new();
            let _ = write!(s, "{} ({})", kind_str(d.kind), if d.unit.is_empty() { "-" } else { d.unit });
            write_str(w, &s)?;
            w.write_char(',')?;
            params(w, &p)?;
            write!(w, ",{OK}}}")?;
            if d.rw {
                let rack = rack_leaf(leaf, &d);
                write!(w, ",\"put\":{{\"tags\":[\"{tag}\"],\"summary\":\"set\",\"x-rack\":\"{rack}\"")?;
                if d.disruptive || matches!(leaf.node, Node::AirCarrier(_)) {
                    w.write_str(",\"description\":")?;
                    write_str(w, if d.disruptive { "disruptive: needs confirm (?confirm=1)" } else { "staged: goes on air with the apply action; refused while /air/lock is on" })?;
                }
                w.write_char(',')?;
                params(w, &p)?;
                w.write_str(",\"requestBody\":{\"required\":true,\"content\":{\"application/json\":{\"schema\":")?;
                schema(w, &d)?;
                write!(w, "}}}}}},{OK}}}")?;
            }
            w.write_char('}')
        })();
    });
    res?;
    w.write_str("},\"components\":{\"schemas\":{\"Error\":{\"type\":\"object\",\"properties\":{\"error\":{\"type\":\"object\",\"properties\":{\"code\":{\"type\":\"string\",\"enum\":[")?;
    for (k, c) in ERROR_CODES.iter().enumerate() {
        if k > 0 {
            w.write_char(',')?;
        }
        write_str(w, c.as_str())?;
    }
    w.write_str("]},\"path\":{\"type\":\"string\"},\"message\":{\"type\":\"string\"}}}}}}}}")
}

use crate::apply::Code;
/// Every error code (API.md §2).
pub const ERROR_CODES: [Code; 12] = [
    Code::BadPath,
    Code::BadType,
    Code::Range,
    Code::ReadOnly,
    Code::NeedsConfirm,
    Code::Conflict,
    Code::RevMismatch,
    Code::Busy,
    Code::BadJson,
    Code::Unsupported,
    Code::NotApplied,
    Code::Locked,
];

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::string::String;

    fn doc() -> String {
        let mut s = String::new();
        write_openapi(&mut s).unwrap();
        s
    }

    #[test]
    fn openapi_is_well_formed_and_committed() {
        let s = doc();
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/control/openapi.json");
        if std::env::var_os("OSRF_WRITE_OPENAPI").is_some() {
            std::fs::write(path, &s).unwrap();
        }
        let mut r = crate::json::Reader::new(&s);
        r.skip().unwrap();
        assert!(r.done());
        assert!(s.contains("\"/state/air/carriers/{c}/freq_khz\""), "staged leaves listed");
        assert!(s.contains("\"/actions/apply\""));
        let committed = std::fs::read_to_string(path).unwrap_or_default();
        assert!(committed == s, "docs/control/openapi.json is stale: OSRF_WRITE_OPENAPI=1 cargo test -p osrf-control openapi");
    }

    #[test]
    fn every_action_in_the_table_is_one_the_code_knows() {
        for a in ACTIONS {
            let mut st = crate::State::new();
            if crate::preset::action(&mut st, a.name, "{}", &mut |_| None).is_some() {
                continue;
            }
            let r = crate::actions::parse(a.name, "{}");
            assert!(!matches!(&r, Err(e) if e.message == "no such action"), "{}", a.name);
        }
    }
}
