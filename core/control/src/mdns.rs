// SPDX-License-Identifier: AGPL-3.0-or-later
//! The rack's mDNS responder (RFC 6762) with its DNS-SD records (RFC 6763): responder only, no
//! browsing, no allocation.  The transport (the M4's smoltcp UDP socket on 224.0.0.251:5353,
//! `rt1176_rack_m4/src/net`) hands [`Responder`] each datagram and sends what it writes.
//!
//! Records, for host name `<host>` ([`crate::settings::hostname`]) and rack name `<rack>`:
//! - `<host>.local` A (TTL 120 s, unique),
//! - `_http._tcp.local` PTR `<rack>._http._tcp.local` (TTL 4500 s, shared),
//! - `<rack>._http._tcp.local` SRV 0 0 80 `<host>.local` (120 s, unique) and TXT `path=/`
//!   (4500 s, unique),
//! - `_services._dns-sd._udp.local` PTR `_http._tcp.local` (4500 s, shared; RFC 6763 §9),
//! - `<host>.local` NSEC listing only A (120 s, unique; RFC 6762 §6.1): the answer to any other
//!   type for the host name (AAAA: without it a querier waits out its timeout), and in the
//!   additional section beside every A.
//!
//! On an address (link up, a lease) or a rename: three probes 250 ms apart (§8.1, after a
//! 0-250 ms start delay), then two announcements 1 s apart (§8.3).  A response that holds
//! another device's data for our host name (A) or service instance (SRV) is a conflict, while
//! probing or after: that name gets `-2`, `-3`, .. (up to `-99`) and probing starts over.  A
//! rename first sends a goodbye (TTL 0) for the old PTR (§10.1).
//!
//! Not done (kept small): simultaneous-probe tie-breaking (§8.2), the 20-120 ms delay for shared
//! answers and the once-a-second limit per record (§6), NSEC for the service instance,
//! truncated (TC) known-answer lists.  QU questions are answered by multicast (allowed, §5.4);
//! a query from a port other than 5353 gets a legacy unicast reply (§6.7: its ID, its
//! questions, TTL at most 10 s, no cache-flush bit).

/// The mDNS group and port.
pub const GROUP: [u8; 4] = [224, 0, 0, 251];
pub const PORT: u16 = 5353;
/// The port the SRV record names (the control API's server).
pub const HTTP_PORT: u16 = 80;
/// Room for a 16-byte name and a `-NN` suffix.
const LABEL: usize = 24;
const MAX_SUFFIX: u8 = 99;

const TTL_UNIQUE: u32 = 120;
const TTL_SHARED: u32 = 4500;
const TTL_LEGACY: u32 = 10;
const PROBE_MS: u64 = 250;
const ANNOUNCE_MS: u64 = 1000;

const T_A: u16 = 1;
const T_PTR: u16 = 12;
const T_TXT: u16 = 16;
const T_SRV: u16 = 33;
const T_NSEC: u16 = 47;
const T_ANY: u16 = 255;
const CLASS_IN: u16 = 1;
/// The class's top bit: cache-flush in a record, unicast-response (QU) in a question.
const TOP: u16 = 0x8000;
const TXT: &[u8] = b"\x06path=/";

/// One DNS label of up to [`LABEL`] bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Label {
    b: [u8; LABEL],
    n: u8,
}

impl Label {
    const EMPTY: Label = Label { b: [0; LABEL], n: 0 };

    /// `base` (cut to leave room for the suffix), then `-<suffix>` when `suffix` > 1.
    fn new(base: &[u8], suffix: u8) -> Label {
        let mut l = Label::EMPTY;
        let n = base.len().min(LABEL - 3);
        l.b[..n].copy_from_slice(&base[..n]);
        let mut n = n;
        if suffix > 1 {
            l.b[n] = b'-';
            n += 1;
            if suffix >= 10 {
                l.b[n] = b'0' + suffix / 10;
                n += 1;
            }
            l.b[n] = b'0' + suffix % 10;
            n += 1;
        }
        l.n = n as u8;
        l
    }

    fn bytes(&self) -> &[u8] {
        &self.b[..self.n as usize]
    }
}

/// The names the records use.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Name {
    Local,
    Service,
    Services,
    Host,
    Instance,
}

/// The records, as bits.
mod rec {
    pub const A: u8 = 1;
    pub const PTR: u8 = 2;
    pub const SRV: u8 = 4;
    pub const TXT: u8 = 8;
    pub const SVCS: u8 = 16;
    /// The announcements' set (not NSEC).
    pub const ALL: u8 = 31;
    pub const NSEC: u8 = 32;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum How {
    Normal,
    /// Legacy unicast: TTL capped, no cache-flush bit.
    Legacy,
    /// A probe's authority section: no cache-flush bit.
    Probe,
    Goodbye,
}

#[derive(Clone, Copy)]
struct Names {
    host: Label,
    inst: Label,
}

impl Names {
    /// The name's own labels and the name it continues with.
    fn split(&self, n: Name) -> ([&[u8]; 3], usize, Option<Name>) {
        match n {
            Name::Local => ([b"local", b"", b""], 1, None),
            Name::Service => ([b"_http", b"_tcp", b""], 2, Some(Name::Local)),
            Name::Services => ([b"_services", b"_dns-sd", b"_udp"], 3, Some(Name::Local)),
            Name::Host => ([self.host.bytes(), b"", b""], 1, Some(Name::Local)),
            Name::Instance => ([self.inst.bytes(), b"", b""], 1, Some(Name::Service)),
        }
    }

    /// Whether the (possibly compressed) name at `at` in `msg` is `want`; and the offset after
    /// it.  Labels compare ASCII case-insensitively.
    fn is(&self, msg: &[u8], at: usize, want: Name) -> Option<(usize, bool)> {
        let mut want = Some(want);
        let mut k = 0;
        let mut ok = true;
        let end = walk(msg, at, |l| {
            let Some(w) = want else {
                ok = false;
                return;
            };
            let (own, n, next) = self.split(w);
            ok &= l.eq_ignore_ascii_case(own[k]);
            k += 1;
            if k == n {
                k = 0;
                want = next;
            }
        })?;
        Some((end, ok && want.is_none()))
    }
}

/// Walks the name at `at`, following compression pointers, calling `f` for each label.  The
/// offset after the name where it starts (past its first pointer), or None if malformed.
fn walk(msg: &[u8], mut at: usize, mut f: impl FnMut(&[u8])) -> Option<usize> {
    let mut end = None;
    let mut hops = 0;
    loop {
        let len = *msg.get(at)? as usize;
        match len & 0xC0 {
            0 if len == 0 => return Some(end.unwrap_or(at + 1)),
            0 => {
                f(msg.get(at + 1..at + 1 + len)?);
                at += 1 + len;
            }
            0xC0 => {
                let p = (len & 0x3F) << 8 | *msg.get(at + 1)? as usize;
                end.get_or_insert(at + 2);
                hops += 1;
                if hops > 32 {
                    return None;
                }
                at = p;
            }
            _ => return None,
        }
    }
}

fn be16(msg: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*msg.get(at)?, *msg.get(at + 1)?]))
}

/// A message being written, with the offsets of the names written so far (compression).
struct W<'a> {
    b: &'a mut [u8],
    n: usize,
    at: [u16; 5],
    ok: bool,
}

impl<'a> W<'a> {
    fn new(b: &'a mut [u8]) -> W<'a> {
        let mut w = W { b, n: 0, at: [0; 5], ok: true };
        w.bytes(&[0; 12]);
        w
    }

    fn bytes(&mut self, s: &[u8]) {
        match self.b.get_mut(self.n..self.n + s.len()) {
            Some(d) if self.ok => {
                d.copy_from_slice(s);
                self.n += s.len();
            }
            _ => self.ok = false,
        }
    }

    fn u16(&mut self, v: u16) {
        self.bytes(&v.to_be_bytes());
    }

    /// Only while `ok` (the bytes at `at` were written).
    fn set16(&mut self, at: usize, v: u16) {
        self.b[at..at + 2].copy_from_slice(&v.to_be_bytes());
    }

    fn name(&mut self, names: &Names, n: Name) {
        let i = n as usize;
        if self.at[i] != 0 {
            self.u16(0xC000 | self.at[i]);
            return;
        }
        if self.n < 0x3FFF {
            self.at[i] = self.n as u16;
        }
        let (own, k, next) = names.split(n);
        for l in &own[..k] {
            self.bytes(&[l.len() as u8]);
            self.bytes(l);
        }
        match next {
            Some(p) => self.name(names, p),
            None => self.bytes(&[0]),
        }
    }

    /// One record (`r` a single [`rec`] bit).
    fn record(&mut self, names: &Names, ip: [u8; 4], r: u8, how: How) {
        let (name, ty, unique) = match r {
            rec::A => (Name::Host, T_A, true),
            rec::PTR => (Name::Service, T_PTR, false),
            rec::SRV => (Name::Instance, T_SRV, true),
            rec::TXT => (Name::Instance, T_TXT, true),
            rec::NSEC => (Name::Host, T_NSEC, true),
            _ => (Name::Services, T_PTR, false),
        };
        let ttl = match how {
            How::Goodbye => 0,
            How::Legacy => TTL_LEGACY,
            _ if r == rec::A || r == rec::SRV || r == rec::NSEC => TTL_UNIQUE,
            _ => TTL_SHARED,
        };
        self.name(names, name);
        self.u16(ty);
        self.u16(CLASS_IN | if unique && how == How::Normal { TOP } else { 0 });
        self.bytes(&ttl.to_be_bytes());
        let len_at = self.n;
        self.u16(0);
        match r {
            rec::A => self.bytes(&ip),
            rec::PTR => self.name(names, Name::Instance),
            rec::SRV => {
                self.bytes(&[0, 0, 0, 0]);
                self.u16(HTTP_PORT);
                self.name(names, Name::Host);
            }
            rec::TXT => self.bytes(TXT),
            rec::NSEC => {
                // next domain name: the record's own (§6.1); bitmap window 0, 1 byte, A (type 1)
                self.name(names, Name::Host);
                self.bytes(&[0, 1, 0x40]);
            }
            _ => self.name(names, Name::Service),
        }
        if self.ok {
            self.set16(len_at, (self.n - len_at - 2) as u16);
        }
    }

    /// The records in `set`, in bit order; their count.
    fn records(&mut self, names: &Names, ip: [u8; 4], set: u8, how: How) -> u16 {
        let mut count = 0;
        for k in 0..6 {
            if set & 1 << k != 0 {
                self.record(names, ip, 1 << k, how);
                count += 1;
            }
        }
        count
    }

    /// Header: ID, flags, the four counts.  The length, or None if `b` was too small.
    fn finish(self, id: u16, flags: u16, counts: [u16; 4]) -> Option<usize> {
        if !self.ok {
            return None;
        }
        self.b[0..2].copy_from_slice(&id.to_be_bytes());
        self.b[2..4].copy_from_slice(&flags.to_be_bytes());
        for (k, c) in counts.iter().enumerate() {
            self.b[4 + 2 * k..6 + 2 * k].copy_from_slice(&c.to_be_bytes());
        }
        Some(self.n)
    }
}

const RESPONSE: u16 = 0x8400;

/// Where a reply goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum To {
    /// The group (224.0.0.251:5353).
    Group,
    /// Back to the querier's address and port (legacy unicast).
    Sender,
}

/// The responder: names, address, and where it is in probing and announcing.
pub struct Responder {
    host_base: Label,
    inst_base: Label,
    host_n: u8,
    inst_n: u8,
    names: Names,
    ip: Option<[u8; 4]>,
    /// 0-2: probes sent; 3: the third's wait; 4: first announcement sent; 5: done.
    step: u8,
    next_ms: u64,
    seed: u32,
    /// Conflicts seen (renames), for the status block.
    pub conflicts: u32,
}

impl Responder {
    /// For host name `host` and rack name `rack` (both cut to 21 bytes); `seed` spreads the
    /// first probe over 0-250 ms.  Silent until it has an address ([`Responder::set_ip`]).
    pub fn new(host: &str, rack: &str, seed: u32) -> Responder {
        let host_base = Label::new(host.as_bytes(), 1);
        let inst_base = Label::new(rack.as_bytes(), 1);
        Responder {
            host_base,
            inst_base,
            host_n: 1,
            inst_n: 1,
            names: Names { host: host_base, inst: inst_base },
            ip: None,
            step: 0,
            next_ms: 0,
            seed,
            conflicts: 0,
        }
    }

    /// The host label in use (with any conflict suffix).
    pub fn host(&self) -> &[u8] {
        self.names.host.bytes()
    }

    /// The service instance label in use.
    pub fn instance(&self) -> &[u8] {
        self.names.inst.bytes()
    }

    /// Probing and announcing are done.
    pub fn settled(&self) -> bool {
        self.step >= 5
    }

    fn restart(&mut self, now_ms: u64) {
        self.names = Names { host: Label::new(self.host_base.bytes(), self.host_n), inst: Label::new(self.inst_base.bytes(), self.inst_n) };
        self.step = 0;
        self.seed = self.seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        self.next_ms = now_ms + (self.seed >> 16) as u64 % PROBE_MS;
    }

    /// The interface's address (None: no address, silent).  A new address probes and announces
    /// again; the same one changes nothing.
    pub fn set_ip(&mut self, ip: Option<[u8; 4]>, now_ms: u64) {
        if ip == self.ip {
            return;
        }
        self.ip = ip;
        if ip.is_some() {
            self.restart(now_ms);
        }
    }

    /// New names (a rename).  Unchanged names change nothing; else the suffixes start over and
    /// probing starts again.  Returns a goodbye for the old service PTR, written to `out`, to
    /// send to the group when the old names had been announced.
    pub fn set_names(&mut self, host: &str, rack: &str, now_ms: u64, out: &mut [u8]) -> Option<usize> {
        let host_base = Label::new(host.as_bytes(), 1);
        let inst_base = Label::new(rack.as_bytes(), 1);
        if host_base == self.host_base && inst_base == self.inst_base {
            return None;
        }
        let bye = match self.ip {
            Some(ip) if self.step >= 4 => {
                let mut w = W::new(out);
                let n = w.records(&self.names, ip, rec::PTR, How::Goodbye);
                w.finish(0, RESPONSE, [0, n, 0, 0])
            }
            _ => None,
        };
        self.host_base = host_base;
        self.inst_base = inst_base;
        self.host_n = 1;
        self.inst_n = 1;
        if self.ip.is_some() {
            self.restart(now_ms);
        } else {
            self.names = Names { host: host_base, inst: inst_base };
        }
        bye
    }

    /// A probe or announcement that is due, written to `out`, for the group.
    pub fn poll(&mut self, now_ms: u64, out: &mut [u8]) -> Option<usize> {
        let ip = self.ip?;
        if self.step >= 5 || now_ms < self.next_ms {
            return None;
        }
        let names = self.names;
        let mut w = W::new(out);
        let len = if self.step < 3 {
            // questions: ANY for both unique names, QU; our records in the authority section
            w.name(&names, Name::Host);
            w.u16(T_ANY);
            w.u16(CLASS_IN | TOP);
            w.name(&names, Name::Instance);
            w.u16(T_ANY);
            w.u16(CLASS_IN | TOP);
            let n = w.records(&names, ip, rec::A | rec::SRV | rec::TXT, How::Probe);
            w.finish(0, 0, [2, 0, n, 0])
        } else {
            let n = w.records(&names, ip, rec::ALL, How::Normal);
            w.finish(0, RESPONSE, [0, n, 0, 0])
        };
        self.step += 1;
        // after the third probe its 250 ms, then the first announcement
        self.next_ms = now_ms + if self.step <= 3 { PROBE_MS } else { ANNOUNCE_MS };
        len
    }

    /// A received datagram (`from_5353`: its source port is 5353).  A response with another
    /// device's data for our names renames and probes again; a query, once announced, may get
    /// a reply, written to `out`.
    pub fn receive(&mut self, msg: &[u8], from_5353: bool, now_ms: u64, out: &mut [u8]) -> Option<(usize, To)> {
        let ip = self.ip?;
        let id = be16(msg, 0)?;
        let flags = be16(msg, 2)?;
        if flags & 0x7800 != 0 {
            return None; // not a standard query or response
        }
        let count = |k: usize| be16(msg, 4 + 2 * k).map(|c| c as usize);
        let (qd, an, ns, ar) = (count(0)?, count(1)?, count(2)?, count(3)?);
        let names = self.names;
        let mut at = 12;
        let mut want = 0u8;
        for _ in 0..qd {
            let (end, host) = names.is(msg, at, Name::Host)?;
            let ty = be16(msg, end)?;
            be16(msg, end + 2)?;
            let any = ty == T_ANY;
            if host && (ty == T_A || any) {
                want |= rec::A;
            } else if host {
                want |= rec::NSEC;
            }
            if names.is(msg, at, Name::Service)?.1 && (ty == T_PTR || any) {
                want |= rec::PTR;
            }
            if names.is(msg, at, Name::Services)?.1 && (ty == T_PTR || any) {
                want |= rec::SVCS;
            }
            if names.is(msg, at, Name::Instance)?.1 {
                if ty == T_SRV || any {
                    want |= rec::SRV;
                }
                if ty == T_TXT || any {
                    want |= rec::TXT;
                }
            }
            at = end + 4;
        }
        let questions_end = at;
        let response = flags & 0x8000 != 0;
        let mut conflict = (false, false);
        // the records: a response's for conflicts, a query's answers as known answers
        for k in 0..an + ns + ar {
            let (end, host) = names.is(msg, at, Name::Host)?;
            let ty = be16(msg, end)?;
            let ttl = u32::from_be_bytes(msg.get(end + 4..end + 8)?.try_into().ok()?);
            let len = be16(msg, end + 8)? as usize;
            let data = end + 10;
            let rdata = msg.get(data..data + len)?;
            if response {
                if host && ty == T_A && rdata != ip {
                    conflict.0 = true;
                }
                if ty == T_SRV && names.is(msg, at, Name::Instance)?.1 {
                    let ours = len >= 6 && be16(msg, data + 4)? == HTTP_PORT && names.is(msg, data + 6, Name::Host)?.1;
                    conflict.1 |= !ours;
                }
            } else if k < an && ty == T_PTR && ttl >= TTL_SHARED / 2 {
                if names.is(msg, at, Name::Service)?.1 && names.is(msg, data, Name::Instance)?.1 {
                    want &= !rec::PTR;
                }
                if names.is(msg, at, Name::Services)?.1 && names.is(msg, data, Name::Service)?.1 {
                    want &= !rec::SVCS;
                }
            }
            at = data + len;
        }
        if conflict.0 || conflict.1 {
            if conflict.0 && self.host_n < MAX_SUFFIX {
                self.host_n += 1;
            }
            if conflict.1 && self.inst_n < MAX_SUFFIX {
                self.inst_n += 1;
            }
            self.conflicts = self.conflicts.wrapping_add(1);
            self.restart(now_ms);
            return None;
        }
        if response || self.step < 4 || want == 0 {
            return None;
        }
        let mut extra = 0;
        if want & rec::PTR != 0 {
            extra |= rec::SRV | rec::TXT | rec::A;
        }
        if want & rec::SRV != 0 {
            extra |= rec::A;
        }
        if (want | extra) & rec::A != 0 {
            extra |= rec::NSEC;
        }
        extra &= !want;
        let legacy = !from_5353;
        let mut w = W::new(out);
        let (how, id, qn) = if legacy {
            // the questions as they came: at the same offset, so their pointers still hold
            w.bytes(&msg[12..questions_end]);
            (How::Legacy, id, qd as u16)
        } else {
            (How::Normal, 0, 0)
        };
        let n = w.records(&names, ip, want, how);
        let x = w.records(&names, ip, extra, how);
        let len = w.finish(id, RESPONSE, [qn, n, 0, x])?;
        Some((len, if legacy { To::Sender } else { To::Group }))
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    const IP: [u8; 4] = [192, 168, 1, 50];

    /// A responder past probing and announcing.
    fn settled() -> Responder {
        let mut r = Responder::new("foh-rack", "FOH Rack", 7);
        r.set_ip(Some(IP), 0);
        let mut out = [0u8; 512];
        let mut t = 0;
        while !r.settled() {
            r.poll(t, &mut out);
            t += 10;
        }
        r
    }

    /// A query: the questions as (labels, type, class), compressed when `ptr` names an offset
    /// of an earlier name's suffix.
    fn query(id: u16, qs: &[(&[&[u8]], u16)]) -> std::vec::Vec<u8> {
        let mut m = std::vec::Vec::new();
        m.extend_from_slice(&id.to_be_bytes());
        m.extend_from_slice(&[0, 0]);
        m.extend_from_slice(&(qs.len() as u16).to_be_bytes());
        m.extend_from_slice(&[0; 6]);
        for (labels, ty) in qs {
            name_into(&mut m, labels);
            m.extend_from_slice(&ty.to_be_bytes());
            m.extend_from_slice(&1u16.to_be_bytes());
        }
        m
    }

    fn name_into(m: &mut std::vec::Vec<u8>, labels: &[&[u8]]) {
        for l in labels {
            m.push(l.len() as u8);
            m.extend_from_slice(l);
        }
        m.push(0);
    }

    fn set_count(m: &mut [u8], k: usize, c: u16) {
        m[4 + 2 * k..6 + 2 * k].copy_from_slice(&c.to_be_bytes());
    }

    /// A parsed record: (name labels, type, class, ttl, rdata offset, rdata length).
    type Rec = (std::vec::Vec<std::vec::Vec<u8>>, u16, u16, u32, usize, usize);

    fn labels_at(m: &[u8], at: usize) -> (std::vec::Vec<std::vec::Vec<u8>>, usize) {
        let mut v = std::vec::Vec::new();
        let end = walk(m, at, |l| v.push(l.to_vec())).unwrap();
        (v, end)
    }

    fn parse(m: &[u8]) -> (u16, u16, std::vec::Vec<Rec>, usize) {
        let c = |k: usize| u16::from_be_bytes([m[4 + 2 * k], m[5 + 2 * k]]) as usize;
        let mut at = 12;
        for _ in 0..c(0) {
            at = labels_at(m, at).1 + 4;
        }
        let mut recs = std::vec::Vec::new();
        for _ in 0..c(1) + c(2) + c(3) {
            let (name, end) = labels_at(m, at);
            let ty = be16(m, end).unwrap();
            let class = be16(m, end + 2).unwrap();
            let ttl = u32::from_be_bytes(m[end + 4..end + 8].try_into().unwrap());
            let len = be16(m, end + 8).unwrap() as usize;
            recs.push((name, ty, class, ttl, end + 10, len));
            at = end + 10 + len;
        }
        assert_eq!(at, m.len(), "no bytes after the records");
        (u16::from_be_bytes([m[0], m[1]]), u16::from_be_bytes([m[2], m[3]]), recs, c(1))
    }

    fn joined(v: &[std::vec::Vec<u8>]) -> std::string::String {
        v.iter().map(|l| std::string::String::from_utf8_lossy(l).into_owned()).collect::<std::vec::Vec<_>>().join(".")
    }

    #[test]
    fn labels_take_a_suffix() {
        assert_eq!(Label::new(b"foh-rack", 1).bytes(), b"foh-rack");
        assert_eq!(Label::new(b"foh-rack", 2).bytes(), b"foh-rack-2");
        assert_eq!(Label::new(b"foh-rack", 13).bytes(), b"foh-rack-13");
        assert_eq!(Label::new(b"0123456789abcdefghijklmn", 99).bytes(), b"0123456789abcdefghijk-99");
    }

    #[test]
    fn probes_then_announces() {
        let mut r = Responder::new("foh-rack", "FOH Rack", 7);
        let mut out = [0u8; 512];
        assert_eq!(r.poll(0, &mut out), None, "silent without an address");
        r.set_ip(Some(IP), 1000);
        let mut sent = std::vec::Vec::new();
        for t in 1000..5000 {
            if let Some(n) = r.poll(t, &mut out) {
                sent.push((t, out[..n].to_vec()));
            }
        }
        assert_eq!(sent.len(), 5);
        let times: std::vec::Vec<u64> = sent.iter().map(|s| s.0).collect();
        assert!(times[0] < 1250);
        assert_eq!(times[1] - times[0], 250);
        assert_eq!(times[2] - times[1], 250);
        assert_eq!(times[3] - times[2], 250);
        assert_eq!(times[4] - times[3], 1000);
        for (_, p) in &sent[..3] {
            let (id, flags, recs, _) = parse(p);
            assert_eq!((id, flags), (0, 0));
            assert_eq!(u16::from_be_bytes([p[4], p[5]]), 2, "two questions");
            let (q1, e1) = labels_at(p, 12);
            assert_eq!(joined(&q1), "foh-rack.local");
            assert_eq!(be16(p, e1), Some(T_ANY));
            assert_eq!(be16(p, e1 + 2), Some(CLASS_IN | TOP), "QU");
            assert_eq!(joined(&labels_at(p, e1 + 4).0), "FOH Rack._http._tcp.local");
            assert_eq!(recs.len(), 3);
            assert!(recs.iter().all(|r| r.2 == CLASS_IN), "no cache-flush bit in a probe");
        }
        for (_, p) in &sent[3..] {
            let (id, flags, recs, an) = parse(p);
            assert_eq!((id, flags, an), (0, 0x8400, 5));
            let a = recs.iter().find(|r| r.1 == T_A).unwrap();
            assert_eq!(joined(&a.0), "foh-rack.local");
            assert_eq!((a.2, a.3), (CLASS_IN | TOP, 120));
            assert_eq!(&p[a.4..a.4 + a.5], &IP);
            let ptr = recs.iter().find(|r| r.1 == T_PTR && joined(&r.0) == "_http._tcp.local").unwrap();
            assert_eq!((ptr.2, ptr.3), (CLASS_IN, 4500));
            assert_eq!(joined(&labels_at(p, ptr.4).0), "FOH Rack._http._tcp.local");
            let srv = recs.iter().find(|r| r.1 == T_SRV).unwrap();
            assert_eq!(joined(&srv.0), "FOH Rack._http._tcp.local");
            assert_eq!((srv.2, srv.3), (CLASS_IN | TOP, 120));
            assert_eq!(be16(p, srv.4 + 4), Some(80));
            assert_eq!(joined(&labels_at(p, srv.4 + 6).0), "foh-rack.local");
            let txt = recs.iter().find(|r| r.1 == T_TXT).unwrap();
            assert_eq!(&p[txt.4..txt.4 + txt.5], b"\x06path=/");
            let svcs = recs.iter().find(|r| joined(&r.0) == "_services._dns-sd._udp.local").unwrap();
            assert_eq!(joined(&labels_at(p, svcs.4).0), "_http._tcp.local");
        }
        assert!(r.settled());
        assert_eq!(r.poll(10_000, &mut out), None);
        // compression: "local" written once
        let p = &sent[3].1;
        assert_eq!(p.windows(6).filter(|w| w == b"\x05local").count(), 1);
    }

    #[test]
    fn answers_a_query_for_the_host() {
        let mut r = settled();
        let q = query(0, &[(&[b"FOH-Rack", b"LOCAL"], T_A)]);
        let mut out = [0u8; 512];
        let (n, to) = r.receive(&q, true, 9000, &mut out).unwrap();
        assert_eq!(to, To::Group);
        let (id, flags, recs, an) = parse(&out[..n]);
        assert_eq!((id, flags, an, recs.len()), (0, 0x8400, 1, 2));
        assert_eq!(recs[0].1, T_A);
        assert_eq!(&out[recs[0].4..recs[0].4 + 4], &IP);
        assert_eq!(recs[1].1, T_NSEC, "NSEC in the additional section");
    }

    #[test]
    fn aaaa_gets_nsec_listing_only_a() {
        let mut r = settled();
        let mut out = [0u8; 512];
        for ty in [28u16, 16, 33] {
            let q = query(0, &[(&[b"foh-rack", b"local"], ty)]);
            let (n, to) = r.receive(&q, true, 9000, &mut out).unwrap();
            assert_eq!(to, To::Group);
            let p = &out[..n];
            let (_, _, recs, an) = parse(p);
            assert_eq!((an, recs.len()), (1, 1));
            let (name, t, class, ttl, at, len) = recs[0].clone();
            assert_eq!(joined(&name), "foh-rack.local");
            assert_eq!((t, class, ttl), (T_NSEC, CLASS_IN | TOP, 120));
            let (next, end) = labels_at(p, at);
            assert_eq!(joined(&next), "foh-rack.local");
            assert_eq!(&p[end..at + len], &[0, 1, 0x40]);
        }
        // ANY gets A (and NSEC beside it), no other name gets NSEC
        let q = query(0, &[(&[b"foh-rack", b"local"], T_ANY)]);
        let (n, _) = r.receive(&q, true, 9000, &mut out).unwrap();
        let (_, _, recs, an) = parse(&out[..n]);
        assert_eq!((an, recs[0].1, recs[1].1), (1, T_A, T_NSEC));
        let q = query(0, &[(&[b"FOH Rack", b"_http", b"_tcp", b"local"], 28)]);
        assert_eq!(r.receive(&q, true, 9000, &mut out), None);
    }

    #[test]
    fn ignores_other_names_and_unknown_types() {
        let mut r = settled();
        let mut out = [0u8; 512];
        for q in [
            query(0, &[(&[b"other", b"local"], T_A)]),
            query(0, &[(&[b"_ipp", b"_tcp", b"local"], T_PTR)]),
            query(0, &[(&[b"foh-rack", b"local", b"x"], T_A)]),
        ] {
            assert_eq!(r.receive(&q, true, 9000, &mut out), None);
        }
    }

    #[test]
    fn browse_gets_ptr_with_srv_txt_a_additional() {
        let mut r = settled();
        let q = query(0, &[(&[b"_http", b"_tcp", b"local"], T_PTR)]);
        let mut out = [0u8; 512];
        let (n, _) = r.receive(&q, true, 9000, &mut out).unwrap();
        let (_, _, recs, an) = parse(&out[..n]);
        assert_eq!(an, 1);
        assert_eq!(recs[0].1, T_PTR);
        let types: std::vec::Vec<u16> = recs[1..].iter().map(|r| r.1).collect();
        assert_eq!(types, [T_A, T_SRV, T_TXT, T_NSEC]);
    }

    #[test]
    fn compressed_questions_match() {
        let mut r = settled();
        // q1 _http._tcp.local PTR; q2 "FOH Rack" + pointer to q1's name (offset 12): SRV
        let mut q = query(0, &[(&[b"_http", b"_tcp", b"local"], T_PTR)]);
        q.push(8);
        q.extend_from_slice(b"FOH Rack");
        q.extend_from_slice(&[0xC0, 12]);
        q.extend_from_slice(&T_SRV.to_be_bytes());
        q.extend_from_slice(&1u16.to_be_bytes());
        // q3 foh-rack + pointer to "local" inside q1 (12 + 1+5 + 1+4 = 23): A
        q.push(8);
        q.extend_from_slice(b"foh-rack");
        q.extend_from_slice(&[0xC0, 23]);
        q.extend_from_slice(&T_A.to_be_bytes());
        q.extend_from_slice(&(1u16 | TOP).to_be_bytes());
        set_count(&mut q, 0, 3);
        let mut out = [0u8; 512];
        let (n, _) = r.receive(&q, true, 9000, &mut out).unwrap();
        let (_, _, recs, an) = parse(&out[..n]);
        let types: std::vec::Vec<u16> = recs[..an].iter().map(|r| r.1).collect();
        assert_eq!(types, [T_A, T_PTR, T_SRV]);
        assert_eq!(recs[an..].iter().map(|r| r.1).collect::<std::vec::Vec<_>>(), [T_TXT, T_NSEC]);
    }

    #[test]
    fn malformed_names_are_dropped() {
        let mut r = settled();
        let mut out = [0u8; 512];
        // a pointer to itself
        let mut q = query(0, &[]);
        q.extend_from_slice(&[0xC0, 12, 0, 1, 0, 1]);
        set_count(&mut q, 0, 1);
        assert_eq!(r.receive(&q, true, 9000, &mut out), None);
        // a label running past the end
        let mut q = query(0, &[]);
        q.extend_from_slice(&[9, b'a']);
        set_count(&mut q, 0, 1);
        assert_eq!(r.receive(&q, true, 9000, &mut out), None);
        assert_eq!(r.receive(&[0; 5], true, 9000, &mut out), None);
    }

    #[test]
    fn known_answer_suppresses_ptr() {
        let mut r = settled();
        let mut q = query(0, &[(&[b"_http", b"_tcp", b"local"], T_PTR)]);
        // answer: pointer to the question's name, PTR, TTL 4000, rdata "FOH Rack" + pointer
        q.extend_from_slice(&[0xC0, 12]);
        q.extend_from_slice(&T_PTR.to_be_bytes());
        q.extend_from_slice(&1u16.to_be_bytes());
        q.extend_from_slice(&4000u32.to_be_bytes());
        q.extend_from_slice(&11u16.to_be_bytes());
        q.push(8);
        q.extend_from_slice(b"foh rack");
        q.extend_from_slice(&[0xC0, 12]);
        set_count(&mut q, 1, 1);
        let mut out = [0u8; 512];
        assert_eq!(r.receive(&q, true, 9000, &mut out), None);
        // a known answer at under half the TTL does not
        let at = q.len() - 17;
        q[at..at + 4].copy_from_slice(&100u32.to_be_bytes());
        assert!(r.receive(&q, true, 9000, &mut out).is_some());
    }

    #[test]
    fn legacy_unicast_echoes_id_and_question() {
        let mut r = settled();
        let q = query(0x1234, &[(&[b"foh-rack", b"local"], T_A)]);
        let mut out = [0u8; 512];
        let (n, to) = r.receive(&q, false, 9000, &mut out).unwrap();
        assert_eq!(to, To::Sender);
        let p = &out[..n];
        assert_eq!(&p[..2], &[0x12, 0x34]);
        assert_eq!(&p[12..q.len()], &q[12..]);
        let (_, _, recs, _) = parse(p);
        assert_eq!((recs[0].2, recs[0].3), (CLASS_IN, 10));
    }

    #[test]
    fn silent_while_probing() {
        let mut r = Responder::new("foh-rack", "FOH Rack", 7);
        r.set_ip(Some(IP), 0);
        let mut out = [0u8; 512];
        r.poll(300, &mut out).unwrap();
        let q = query(0, &[(&[b"foh-rack", b"local"], T_A)]);
        assert_eq!(r.receive(&q, true, 310, &mut out), None);
    }

    /// A response with one A record for `host`.local at `ip`.
    fn a_response(host: &[u8], ip: [u8; 4]) -> std::vec::Vec<u8> {
        let mut m = std::vec::Vec::from([0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
        name_into(&mut m, &[host, b"local"]);
        m.extend_from_slice(&T_A.to_be_bytes());
        m.extend_from_slice(&(1 | TOP).to_be_bytes());
        m.extend_from_slice(&120u32.to_be_bytes());
        m.extend_from_slice(&4u16.to_be_bytes());
        m.extend_from_slice(&ip);
        m
    }

    #[test]
    fn host_conflict_while_probing_renames() {
        let mut r = Responder::new("foh-rack", "FOH Rack", 7);
        r.set_ip(Some(IP), 0);
        let mut out = [0u8; 512];
        r.poll(300, &mut out).unwrap();
        // our own address is no conflict
        assert_eq!(r.receive(&a_response(b"foh-rack", IP), true, 310, &mut out), None);
        assert_eq!(r.host(), b"foh-rack");
        assert_eq!(r.receive(&a_response(b"FOH-RACK", [10, 0, 0, 9]), true, 320, &mut out), None);
        assert_eq!(r.host(), b"foh-rack-2");
        assert_eq!(r.instance(), b"FOH Rack");
        assert_eq!(r.conflicts, 1);
        // probing again from the start, with the new name
        let mut probes = 0;
        for t in 320..2000 {
            if let Some(n) = r.poll(t, &mut out) {
                if out[2] == 0 {
                    probes += 1;
                    assert_eq!(joined(&labels_at(&out[..n], 12).0), "foh-rack-2.local");
                }
            }
        }
        assert_eq!(probes, 3);
        r.receive(&a_response(b"foh-rack-2", [10, 0, 0, 9]), true, 3000, &mut out);
        assert_eq!(r.host(), b"foh-rack-3");
    }

    #[test]
    fn instance_conflict_renames_instance_only() {
        let mut r = settled();
        // another device's SRV for "FOH Rack._http._tcp.local" pointing at its own host
        let mut m = std::vec::Vec::from([0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
        name_into(&mut m, &[b"FOH Rack", b"_http", b"_tcp", b"local"]);
        m.extend_from_slice(&T_SRV.to_be_bytes());
        m.extend_from_slice(&(1 | TOP).to_be_bytes());
        m.extend_from_slice(&120u32.to_be_bytes());
        m.extend_from_slice(&(6 + 1 + 5 + 2u16).to_be_bytes());
        m.extend_from_slice(&[0, 0, 0, 0, 0, 80]);
        m.push(5);
        m.extend_from_slice(b"other");
        m.extend_from_slice(&[0xC0, 12 + 9 + 6 + 5]);
        let mut out = [0u8; 512];
        assert_eq!(r.receive(&m, true, 9000, &mut out), None);
        assert_eq!(r.instance(), b"FOH Rack-2");
        assert_eq!(r.host(), b"foh-rack");
        assert!(!r.settled());
    }

    #[test]
    fn rename_says_goodbye_and_probes_again() {
        let mut r = settled();
        let mut out = [0u8; 512];
        assert_eq!(r.set_names("foh-rack", "FOH Rack", 9000, &mut out), None, "same names");
        let n = r.set_names("mon-rack", "MON Rack", 9000, &mut out).unwrap();
        let (_, flags, recs, _) = parse(&out[..n]);
        assert_eq!(flags, 0x8400);
        assert_eq!(recs.len(), 1);
        assert_eq!((recs[0].1, recs[0].3), (T_PTR, 0));
        assert_eq!(joined(&labels_at(&out[..n], recs[0].4).0), "FOH Rack._http._tcp.local");
        assert!(!r.settled());
        let mut t = 9000;
        while !r.settled() {
            r.poll(t, &mut out);
            t += 10;
        }
        let q = query(0, &[(&[b"mon-rack", b"local"], T_A)]);
        assert!(r.receive(&q, true, t, &mut out).is_some());
    }

    #[test]
    fn address_change_announces_again() {
        let mut r = settled();
        r.set_ip(Some(IP), 9000);
        assert!(r.settled(), "same address");
        r.set_ip(Some([10, 0, 0, 2]), 9000);
        assert!(!r.settled());
        r.set_ip(None, 9100);
        let mut out = [0u8; 512];
        assert_eq!(r.poll(20_000, &mut out), None);
    }

    #[test]
    fn truncated_and_mangled_messages_do_not_panic() {
        let mut r = settled();
        let mut out = [0u8; 512];
        let mut q = query(0x55, &[(&[b"_http", b"_tcp", b"local"], T_PTR), (&[b"foh-rack", b"local"], T_ANY)]);
        q.extend_from_slice(&a_response(b"foh-rack", IP)[12..]);
        set_count(&mut q, 3, 1);
        for n in 0..q.len() {
            r.receive(&q[..n], false, 9000, &mut out);
        }
        let mut x = 1u32;
        for _ in 0..20_000 {
            let mut m = q.clone();
            for _ in 0..3 {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = (x >> 8) as usize % m.len();
                m[at] = (x >> 24) as u8;
            }
            r.receive(&m, x & 1 == 0, 9000, &mut out);
            r.receive(&m, true, 9000, &mut out[..64]);
        }
    }

    #[test]
    fn small_buffer_gives_nothing() {
        let mut r = Responder::new("foh-rack", "FOH Rack", 7);
        r.set_ip(Some(IP), 0);
        let mut out = [0u8; 40];
        assert_eq!(r.poll(300, &mut out), None);
    }
}
