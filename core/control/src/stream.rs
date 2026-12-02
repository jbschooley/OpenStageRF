// SPDX-License-Identifier: AGPL-3.0-or-later
//! Large JSON documents a piece at a time, for a server whose socket buffers are smaller than
//! the document (the rack's `GET /api/v1/state` is ~44 KB, `/config` ~96 KB, the M4's transmit
//! buffers a few KB).  [`Cursor`] walks the tree ([`tree::children`]) and writes one small unit
//! per step (a leaf, or a small node whole), so a pass of the server writes what fits and the
//! next pass resumes: the whole document costs one serialization, however small the window.
//! [`Window`] does the same for any writer function by re-running it and skipping what was sent
//! (for the small static documents: `/meta`, `/chanplan`).
//!
//! The bytes are exactly those of [`tree::write_node`] / [`proto::write_config`]; the tests
//! compare them at every window size.

use crate::json::{write_str, BufWriter};
use crate::tree::{self, Child, Key, Leaf, Node};
use crate::*;
use core::fmt::{self, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The node's JSON as [`tree::write_node`] writes it.
    Doc,
    /// Every writable leaf under the node as a flat `{path: value}` map
    /// ([`proto::write_config`]).
    Config,
    /// As [`Mode::Doc`] without the mixes' send matrices (`GET /api/v1/state?sends=0`: two
    /// thirds of the document; `/mixes/{m}/route` stands for a route).
    Compact,
}

#[derive(Clone, Copy, Debug)]
struct Frame {
    node: Node,
    next: u16,
}

/// Where a document's writer is.
#[derive(Clone, Debug)]
pub struct Cursor {
    mode: Mode,
    root: Node,
    started: bool,
    /// Config: whether an entry was written (the next needs a comma).
    emitted: bool,
    stack: heapless::Vec<Frame, 8>,
}

/// Nodes the cursor descends into; the others are written whole (the largest, a carrier, is
/// ~0.6 KB).
fn big(node: Node) -> bool {
    matches!(
        node,
        Node::Root | Node::Mixes | Node::Mix(_) | Node::Sends(_) | Node::Carriers | Node::Inputs | Node::Slots | Node::Packs | Node::Scenes
    )
}

/// What [`proto::write_config`] writes for a leaf.
pub fn config_leaf(st: &State, l: Leaf) -> bool {
    if !crate::meta::desc(l).rw {
        return false;
    }
    // not configuration: the staged air settings and the show lock (held by the server for
    // this boot), a mix's route (a view of its sends, which are exported), and the system RF
    // switch (an operating state, at once: a show file loaded must not take the rack off air)
    if matches!(l.node, Node::Air | Node::AirCarrier(_))
        || l.field == tree::Field::Route
        || (l.node, l.field) == (Node::System, tree::Field::RfOn)
    {
        return false;
    }
    if let (Node::Input(i), tree::Field::GainDb) = (l.node, l.field) {
        if st.input_module(i as usize).and_then(|m| m.gain_range).is_none() {
            return false;
        }
    }
    true
}

impl Cursor {
    pub fn new(root: Node, mode: Mode) -> Self {
        Cursor { mode, root, started: false, emitted: false, stack: heapless::Vec::new() }
    }

    pub fn done(&self) -> bool {
        self.started && self.stack.is_empty()
    }

    /// Writes whole units into `w` until the next one does not fit; `true` once the document is
    /// complete.  A unit that does not fit is not written and the cursor stays before it.
    pub fn fill(&mut self, st: &State, w: &mut BufWriter<'_>) -> bool {
        loop {
            if self.done() {
                return true;
            }
            let mark = w.len;
            let saved = self.clone();
            match self.step(st, w) {
                Ok(()) => {}
                Err(_) => {
                    w.len = mark;
                    *self = saved;
                    return false;
                }
            }
        }
    }

    fn open(&mut self, node: Node, w: &mut BufWriter<'_>) -> fmt::Result {
        if self.mode != Mode::Config {
            w.write_char(if node.is_array() { '[' } else { '{' })?;
        }
        self.stack.push(Frame { node, next: 0 }).map_err(|_| fmt::Error)
    }

    fn step(&mut self, st: &State, w: &mut BufWriter<'_>) -> fmt::Result {
        if !self.started {
            self.started = true;
            if self.mode == Mode::Config {
                w.write_char('{')?;
            }
            return self.open(self.root, w);
        }
        let Some(top) = self.stack.last_mut() else { return Ok(()) };
        let (node, want) = (top.node, top.next);
        let mut k = 0u16;
        let mut found = None;
        tree::children(st, node, &mut |c| {
            if k == want {
                found = Some(c);
                return false;
            }
            k += 1;
            true
        });
        let Some(c) = found else {
            if self.mode != Mode::Config {
                w.write_char(if node.is_array() { ']' } else { '}' })?;
            }
            self.stack.pop();
            if self.mode == Mode::Config && self.stack.is_empty() {
                w.write_char('}')?;
            }
            return Ok(());
        };
        top.next += 1;
        if self.mode == Mode::Compact && matches!(c, Child::Node(_, Node::Sends(_))) {
            // the last child of a mix: nothing written, no comma
            return Ok(());
        }
        match self.mode {
            Mode::Doc | Mode::Compact => {
                if want > 0 {
                    w.write_char(',')?;
                }
                match c {
                    Child::Field(field) => {
                        write_str(w, field.key())?;
                        w.write_char(':')?;
                        tree::write_leaf(st, Leaf { node, field }, w)
                    }
                    Child::Node(key, n) => {
                        if !node.is_array() {
                            if let Key::Name(k) = key {
                                write_str(w, k)?;
                                w.write_char(':')?;
                            }
                        }
                        if big(n) {
                            self.open(n, w)
                        } else {
                            tree::write_node(st, n, w)
                        }
                    }
                }
            }
            Mode::Config => match c {
                Child::Field(field) => {
                    let l = Leaf { node, field };
                    if config_leaf(st, l) {
                        if self.emitted {
                            w.write_char(',')?;
                        }
                        proto::write_leaf_entry(st, l, w)?;
                        self.emitted = true;
                    }
                    Ok(())
                }
                Child::Node(_, n) => self.open(n, w),
            },
        }
    }
}

/// `node` in [`Mode::Compact`] into any writer (the host mock's `?sends=0`).
pub fn write_compact<W: Write>(st: &State, node: Node, w: &mut W) -> fmt::Result {
    let mut c = Cursor::new(node, Mode::Compact);
    let mut buf = [0u8; 2048];
    loop {
        let mut b = BufWriter::new(&mut buf);
        let done = c.fill(st, &mut b);
        w.write_str(b.as_str())?;
        if done {
            return Ok(());
        }
        if b.len == 0 {
            return Err(fmt::Error);
        }
    }
}

/// Forwards to `out` from byte `skip` of what is written, until `out` is full (then `Err`,
/// which stops the writer function).
struct Skip<'a, 'b> {
    skip: usize,
    seen: usize,
    out: &'a mut BufWriter<'b>,
}

impl Write for Skip<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let b = s.as_bytes();
        let from = self.skip.saturating_sub(self.seen).min(b.len());
        self.seen += b.len();
        let rest = &b[from..];
        let room = self.out.buf.len() - self.out.len;
        let n = rest.len().min(room);
        self.out.buf[self.out.len..self.out.len + n].copy_from_slice(&rest[..n]);
        self.out.len += n;
        if n < rest.len() {
            Err(fmt::Error)
        } else {
            Ok(())
        }
    }
}

/// A document from a writer function, sent in windows ([`Window::fill`] re-runs it).
#[derive(Clone, Copy, Debug, Default)]
pub struct Window {
    pub sent: usize,
    pub done: bool,
}

impl Window {
    /// Appends the next bytes of `f`'s output to `w` (as many as fit); `true` once all are out.
    pub fn fill(&mut self, w: &mut BufWriter<'_>, f: &mut dyn FnMut(&mut dyn Write) -> fmt::Result) -> bool {
        if self.done {
            return true;
        }
        let start = w.len;
        let mut s = Skip { skip: self.sent, seen: 0, out: w };
        let complete = f(&mut s).is_ok();
        self.sent += s.out.len - start;
        self.done = complete;
        complete
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::string::String;
    use std::vec::Vec;

    fn whole(f: impl Fn(&mut String) -> fmt::Result) -> String {
        let mut s = String::new();
        f(&mut s).unwrap();
        s
    }

    fn streamed(mut c: Cursor, st: &State, window: usize) -> String {
        let mut out = Vec::new();
        let mut buf = std::vec![0u8; window];
        for _ in 0..100_000 {
            let mut w = BufWriter::new(&mut buf);
            let done = c.fill(st, &mut w);
            let n = w.len;
            out.extend_from_slice(&buf[..n]);
            if done {
                return String::from_utf8(out).unwrap();
            }
            assert!(n > 0, "no progress at window {window}");
        }
        panic!("did not finish");
    }

    #[test]
    fn the_state_streams_byte_for_byte() {
        let st = rack_sync::rack_state(0);
        let want = whole(|s| tree::write_node(&st, Node::Root, s));
        for window in [1024, 1500, 4096, 65536] {
            assert_eq!(streamed(Cursor::new(Node::Root, Mode::Doc), &st, window), want, "window {window}");
        }
        for node in [Node::Mixes, Node::Mix(3), Node::Carriers, Node::Carrier(0), Node::Limits] {
            let want = whole(|s| tree::write_node(&st, node, s));
            assert_eq!(streamed(Cursor::new(node, Mode::Doc), &st, 1024), want);
        }
        // without the send matrices: the document less every mix's "sends", still JSON
        let compact = streamed(Cursor::new(Node::Root, Mode::Compact), &st, 700);
        assert!(!compact.contains("\"sends\"") && compact.contains("\"master\":{"));
        let mut r = crate::json::Reader::new(&compact);
        r.skip().unwrap();
        assert!(r.done());
        let full = streamed(Cursor::new(Node::Root, Mode::Doc), &st, 700);
        assert!(compact.len() * 2 < full.len(), "{} of {}", compact.len(), full.len());
    }

    #[test]
    fn the_config_streams_byte_for_byte() {
        let st = rack_sync::rack_state(0);
        let want = whole(|s| proto::write_config(&st, s));
        for window in [1024, 3000] {
            assert_eq!(streamed(Cursor::new(Node::Root, Mode::Config), &st, window), want);
        }
    }

    #[test]
    fn a_window_resumes_any_writer() {
        let want = whole(|s| meta::write_meta(s));
        for window in [700, 3000, 100_000] {
            let mut w = Window::default();
            let mut out = Vec::new();
            let mut buf = std::vec![0u8; window];
            loop {
                let mut b = BufWriter::new(&mut buf);
                let done = w.fill(&mut b, &mut |mut o| meta::write_meta(&mut o));
                let n = b.len;
                out.extend_from_slice(&buf[..n]);
                if done {
                    break;
                }
            }
            assert_eq!(String::from_utf8(out).unwrap(), want);
        }
    }
}
