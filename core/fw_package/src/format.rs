// SPDX-License-Identifier: AGPL-3.0-or-later
//! The `OSRFPKG1` container (docs/FIRMWARE_UPDATE_PACKAGES.md §3): its layout, a parser that
//! refuses anything it cannot account for, and the encoders the host tool's layout is tested
//! against.  All integers little-endian.
//!
//! ```text
//! 0x0000  header, 64 B: magic "OSRFPKG1" | format u16 = 1 | header_len u16 = 64
//!         | manifest_len u32 | sig_len u32 | total_len u32 | 36 B zero | crc32(header[0..60])
//! 0x0040  manifest (manifest_len bytes, the signed bytes):
//!           package, 64 B: version (10) | created u64 | rack_board [16]
//!                    | min_running_main (10) | entry_count u16 | requires_count u16 | 16 B zero
//!           entries, 128 B each: kind u8 | flags u8 | 2 B zero | target [16] | version (10)
//!                    | iface_min u16 | iface_max u16 | offset u32 | stored_len u32
//!                    | stored_sha256 [32] | image_len u32 | image_sha256 [32] | 18 B zero
//!           requires, 32 B each: kind u8 | 3 B zero | target [16] | min version (10) | 2 B zero
//! then    signature block (sig_len = 72): key_id [8] | Ed25519 signature [64] over the manifest
//! then    payloads, each at a 4 KiB-aligned offset from 0x0000, in no particular order, never
//!         overlapping each other or the header, manifest and signature; total_len ends at the
//!         end of the last one.  Gaps are 0xFF (not checked: nothing reads them).
//! ```
//!
//! A version is `major u16 | minor u16 | patch u16 | build u32`.  A target is a board name
//! (ASCII, NUL-padded: main, panel, pack) or, for radio and I/O module entries, the module's ID
//! EEPROM type id u16, hw_rev_min u8, hw_rev_max u8 and 12 zero bytes (D18 / D79).

/// The container's magic (also the USB framing's, docs §9).
pub const MAGIC: [u8; 8] = *b"OSRFPKG1";
pub const FORMAT: u16 = 1;
pub const HEADER_BYTES: usize = 64;
/// The manifest's fixed part (`package`).
pub const PACKAGE_BYTES: usize = 64;
pub const ENTRY_BYTES: usize = 128;
pub const REQUIRE_BYTES: usize = 32;
/// key_id (8) + signature (64).
pub const SIG_BYTES: usize = 72;
pub const KEY_ID_BYTES: usize = 8;
/// Payload alignment: a staging offset is a NOR sector offset.
pub const ALIGN: usize = 4096;
pub const BOARD_BYTES: usize = 16;
pub const MAX_ENTRIES: usize = 16;
pub const MAX_REQUIRES: usize = 16;
pub const VERSION_BYTES: usize = 10;

/// What an entry updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Main = 1,
    Panel = 2,
    Radio = 3,
    IoModule = 4,
    Pack = 5,
}

impl Kind {
    pub fn from_u8(v: u8) -> Option<Kind> {
        Some(match v {
            1 => Kind::Main,
            2 => Kind::Panel,
            3 => Kind::Radio,
            4 => Kind::IoModule,
            5 => Kind::Pack,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Kind::Main => "main",
            Kind::Panel => "panel",
            Kind::Radio => "radio",
            Kind::IoModule => "io_module",
            Kind::Pack => "pack",
        }
    }
    /// Radio and I/O module entries name a module type; the others a board.
    pub fn is_module(self) -> bool {
        matches!(self, Kind::Radio | Kind::IoModule)
    }
}

/// Entry flag bits.
pub mod flag {
    /// The payload is raw deflate (the image is `image_len` bytes once inflated).
    pub const DEFLATE: u8 = 1 << 0;
    /// Only a project key may sign this entry (FU14; radio entries need one whatever this says).
    pub const PROJECT_KEY_ONLY: u8 = 1 << 1;
    pub const KNOWN: u8 = DEFLATE | PROJECT_KEY_ONLY;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Version {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
    pub build: u32,
}

impl Version {
    pub const fn new(major: u16, minor: u16, patch: u16, build: u32) -> Self {
        Version { major, minor, patch, build }
    }
    pub fn decode(b: &[u8]) -> Version {
        Version { major: u16_at(b, 0), minor: u16_at(b, 2), patch: u16_at(b, 4), build: u32_at(b, 6) }
    }
    pub fn encode(&self) -> [u8; VERSION_BYTES] {
        let mut b = [0u8; VERSION_BYTES];
        b[0..2].copy_from_slice(&self.major.to_le_bytes());
        b[2..4].copy_from_slice(&self.minor.to_le_bytes());
        b[4..6].copy_from_slice(&self.patch.to_le_bytes());
        b[6..10].copy_from_slice(&self.build.to_le_bytes());
        b
    }
    /// `major.minor.patch` and the build: the same release as `o` (ordering is field by field).
    pub fn same(&self, o: &Version) -> bool {
        self == o
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A board name, NUL-padded ASCII.
    Board([u8; BOARD_BYTES]),
    /// A module type (ID EEPROM) and the hardware revisions the image is for.
    Module { type_id: u16, hw_rev_min: u8, hw_rev_max: u8 },
}

impl Target {
    pub fn board(name: &str) -> Target {
        let mut b = [0u8; BOARD_BYTES];
        let n = name.len().min(BOARD_BYTES);
        b[..n].copy_from_slice(&name.as_bytes()[..n]);
        Target::Board(b)
    }
    /// The board name without its padding (empty for a module target).
    pub fn board_name(&self) -> &[u8] {
        match self {
            Target::Board(b) => &b[..b.iter().position(|&c| c == 0).unwrap_or(BOARD_BYTES)],
            Target::Module { .. } => &[],
        }
    }
    fn encode(&self) -> [u8; BOARD_BYTES] {
        match self {
            Target::Board(b) => *b,
            Target::Module { type_id, hw_rev_min, hw_rev_max } => {
                let mut b = [0u8; BOARD_BYTES];
                b[0..2].copy_from_slice(&type_id.to_le_bytes());
                b[2] = *hw_rev_min;
                b[3] = *hw_rev_max;
                b
            }
        }
    }
    fn decode(kind: Kind, b: &[u8]) -> Result<Target, ()> {
        if kind.is_module() {
            let (min, max) = (b[2], b[3]);
            if min > max || b[4..BOARD_BYTES].iter().any(|&c| c != 0) {
                return Err(());
            }
            Ok(Target::Module { type_id: u16_at(b, 0), hw_rev_min: min, hw_rev_max: max })
        } else {
            board_ok(b)?;
            let mut t = [0u8; BOARD_BYTES];
            t.copy_from_slice(&b[..BOARD_BYTES]);
            Ok(Target::Board(t))
        }
    }
}

/// A board name: printable ASCII, at least one character, NUL padding to the end and nothing
/// after the first NUL.
fn board_ok(b: &[u8]) -> Result<(), ()> {
    let n = b[..BOARD_BYTES].iter().position(|&c| c == 0).unwrap_or(BOARD_BYTES);
    if n == 0 || !b[..n].iter().all(|c| (0x21..0x7F).contains(c)) || b[n..BOARD_BYTES].iter().any(|&c| c != 0) {
        return Err(());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub kind: Kind,
    pub flags: u8,
    pub target: Target,
    pub version: Version,
    pub iface_min: u16,
    pub iface_max: u16,
    pub offset: u32,
    pub stored_len: u32,
    pub stored_sha256: [u8; 32],
    pub image_len: u32,
    pub image_sha256: [u8; 32],
}

impl Entry {
    pub fn deflated(&self) -> bool {
        self.flags & flag::DEFLATE != 0
    }
    pub fn encode(&self) -> [u8; ENTRY_BYTES] {
        let mut b = [0u8; ENTRY_BYTES];
        b[0] = self.kind as u8;
        b[1] = self.flags;
        b[4..20].copy_from_slice(&self.target.encode());
        b[20..30].copy_from_slice(&self.version.encode());
        b[30..32].copy_from_slice(&self.iface_min.to_le_bytes());
        b[32..34].copy_from_slice(&self.iface_max.to_le_bytes());
        b[34..38].copy_from_slice(&self.offset.to_le_bytes());
        b[38..42].copy_from_slice(&self.stored_len.to_le_bytes());
        b[42..74].copy_from_slice(&self.stored_sha256);
        b[74..78].copy_from_slice(&self.image_len.to_le_bytes());
        b[78..110].copy_from_slice(&self.image_sha256);
        b
    }
    fn decode(b: &[u8]) -> Result<Entry, Error> {
        let kind = Kind::from_u8(b[0]).ok_or(Error::EntryKind)?;
        let flags = b[1];
        if flags & !flag::KNOWN != 0 {
            return Err(Error::EntryFlags);
        }
        if b[2..4] != [0, 0] || b[110..ENTRY_BYTES].iter().any(|&c| c != 0) {
            return Err(Error::Reserved);
        }
        let target = Target::decode(kind, &b[4..20]).map_err(|_| Error::EntryTarget)?;
        let mut stored_sha256 = [0u8; 32];
        stored_sha256.copy_from_slice(&b[42..74]);
        let mut image_sha256 = [0u8; 32];
        image_sha256.copy_from_slice(&b[78..110]);
        let e = Entry {
            kind,
            flags,
            target,
            version: Version::decode(&b[20..30]),
            iface_min: u16_at(b, 30),
            iface_max: u16_at(b, 32),
            offset: u32_at(b, 34),
            stored_len: u32_at(b, 38),
            stored_sha256,
            image_len: u32_at(b, 74),
            image_sha256,
        };
        if e.iface_min > e.iface_max {
            return Err(Error::EntryIface);
        }
        if e.stored_len == 0 || e.image_len == 0 {
            return Err(Error::EntryLength);
        }
        // stored is the image unless it is compressed
        if !e.deflated() && (e.image_len != e.stored_len || e.image_sha256 != e.stored_sha256) {
            return Err(Error::EntryLength);
        }
        Ok(e)
    }
}

/// Something the package needs present and not updated by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Require {
    pub kind: Kind,
    pub target: Target,
    pub min: Version,
}

impl Require {
    pub fn encode(&self) -> [u8; REQUIRE_BYTES] {
        let mut b = [0u8; REQUIRE_BYTES];
        b[0] = self.kind as u8;
        b[4..20].copy_from_slice(&self.target.encode());
        b[20..30].copy_from_slice(&self.min.encode());
        b
    }
    fn decode(b: &[u8]) -> Result<Require, Error> {
        let kind = Kind::from_u8(b[0]).ok_or(Error::RequireKind)?;
        if b[1..4] != [0, 0, 0] || b[30..REQUIRE_BYTES] != [0, 0] {
            return Err(Error::Reserved);
        }
        let target = Target::decode(kind, &b[4..20]).map_err(|_| Error::RequireTarget)?;
        Ok(Require { kind, target, min: Version::decode(&b[20..30]) })
    }
}

/// The manifest's fixed part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackageInfo {
    pub version: Version,
    /// Unix seconds.
    pub created: u64,
    pub rack_board: [u8; BOARD_BYTES],
    pub min_running_main: Version,
}

impl PackageInfo {
    pub fn rack_board_name(&self) -> &[u8] {
        &self.rack_board[..self.rack_board.iter().position(|&c| c == 0).unwrap_or(BOARD_BYTES)]
    }
    /// The 64-byte fixed part with these counts.
    pub fn encode(&self, entries: u16, requires: u16) -> [u8; PACKAGE_BYTES] {
        let mut b = [0u8; PACKAGE_BYTES];
        b[0..10].copy_from_slice(&self.version.encode());
        b[10..18].copy_from_slice(&self.created.to_le_bytes());
        b[18..34].copy_from_slice(&self.rack_board);
        b[34..44].copy_from_slice(&self.min_running_main.encode());
        b[44..46].copy_from_slice(&entries.to_le_bytes());
        b[46..48].copy_from_slice(&requires.to_le_bytes());
        b
    }
}

/// Why a container was refused ([`Error::code`] for a log line or a USB reply).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Fewer bytes than the header says (or than a header).
    Short,
    Magic,
    Format,
    HeaderLen,
    HeaderCrc,
    /// A reserved byte is not zero.
    Reserved,
    /// `manifest_len` is not the fixed part plus the counts' entries and requires.
    ManifestLen,
    SigLen,
    /// `total_len` is not the end of the last payload, or is beyond what the caller allows.
    TotalLen,
    EntryCount,
    RequireCount,
    EntryKind,
    EntryFlags,
    EntryTarget,
    EntryIface,
    EntryLength,
    /// A payload not 4 KiB aligned, overlapping the head or another payload, or past `total_len`.
    EntryPlacement,
    /// Two entries for the same target (two mains, two panels, two entries for one module type
    /// with overlapping hardware revisions).
    Duplicate,
    RequireKind,
    RequireTarget,
    RackBoard,
}

impl Error {
    pub fn code(self) -> u8 {
        self as u8 + 1
    }
}

/// A parsed head (header, manifest and signature block), every field checked.  The payloads
/// are only placed: their hashes are the check's ([`crate::check`]).
#[derive(Clone, Copy, Debug)]
pub struct Head<'a> {
    /// The head's bytes: header, manifest, signature block ([`Head::head_len`]).
    pub bytes: &'a [u8],
    /// The manifest's bytes (the signed message).
    pub manifest: &'a [u8],
    pub info: PackageInfo,
    pub entry_count: usize,
    pub require_count: usize,
    pub key_id: [u8; KEY_ID_BYTES],
    pub signature: [u8; 64],
    pub total_len: u32,
}

impl<'a> Head<'a> {
    pub fn entry(&self, i: usize) -> Entry {
        assert!(i < self.entry_count);
        let at = PACKAGE_BYTES + i * ENTRY_BYTES;
        Entry::decode(&self.manifest[at..at + ENTRY_BYTES]).expect("checked by parse")
    }
    pub fn require(&self, i: usize) -> Require {
        assert!(i < self.require_count);
        let at = PACKAGE_BYTES + self.entry_count * ENTRY_BYTES + i * REQUIRE_BYTES;
        Require::decode(&self.manifest[at..at + REQUIRE_BYTES]).expect("checked by parse")
    }
    pub fn entries(&self) -> impl Iterator<Item = Entry> + '_ {
        (0..self.entry_count).map(|i| self.entry(i))
    }
    /// The first entry of `kind`, with its index.
    pub fn find(&self, kind: Kind) -> Option<(usize, Entry)> {
        self.entries().enumerate().find(|(_, e)| e.kind == kind)
    }
    /// Where the head ends (header + manifest + signature block).
    pub fn head_len(&self) -> usize {
        HEADER_BYTES + self.manifest.len() + SIG_BYTES
    }
}

/// The header's fields: (manifest_len, sig_len, total_len), from its first 64 bytes, checked
/// (magic, format, header_len, reserved bytes, CRC).  `max_total`: the most this caller stages.
pub fn parse_header(b: &[u8], max_total: usize) -> Result<(usize, usize, usize), Error> {
    if b.len() < HEADER_BYTES {
        return Err(Error::Short);
    }
    if b[0..8] != MAGIC {
        return Err(Error::Magic);
    }
    if crc32(&b[..60]) != u32_at(b, 60) {
        return Err(Error::HeaderCrc);
    }
    if u16_at(b, 8) != FORMAT {
        return Err(Error::Format);
    }
    if u16_at(b, 10) as usize != HEADER_BYTES {
        return Err(Error::HeaderLen);
    }
    if b[24..60].iter().any(|&c| c != 0) {
        return Err(Error::Reserved);
    }
    let (m, s, t) = (u32_at(b, 12) as usize, u32_at(b, 16) as usize, u32_at(b, 20) as usize);
    if s != SIG_BYTES {
        return Err(Error::SigLen);
    }
    if m < PACKAGE_BYTES || m > PACKAGE_BYTES + MAX_ENTRIES * ENTRY_BYTES + MAX_REQUIRES * REQUIRE_BYTES {
        return Err(Error::ManifestLen);
    }
    if t > max_total || t < HEADER_BYTES + m + s {
        return Err(Error::TotalLen);
    }
    Ok((m, s, t))
}

/// Parse and check a package's head.  `b` holds at least the head (the payloads need not have
/// arrived); `max_total` as [`parse_header`].  Fails closed on any length, placement or reserved
/// field it cannot account for.
pub fn parse(b: &[u8], max_total: usize) -> Result<Head<'_>, Error> {
    let (m, s, total) = parse_header(b, max_total)?;
    let head_end = HEADER_BYTES + m + s;
    if b.len() < head_end {
        return Err(Error::Short);
    }
    let manifest = &b[HEADER_BYTES..HEADER_BYTES + m];
    let entry_count = u16_at(manifest, 44) as usize;
    let require_count = u16_at(manifest, 46) as usize;
    if entry_count == 0 || entry_count > MAX_ENTRIES {
        return Err(Error::EntryCount);
    }
    if require_count > MAX_REQUIRES {
        return Err(Error::RequireCount);
    }
    if m != PACKAGE_BYTES + entry_count * ENTRY_BYTES + require_count * REQUIRE_BYTES {
        return Err(Error::ManifestLen);
    }
    if manifest[48..PACKAGE_BYTES].iter().any(|&c| c != 0) {
        return Err(Error::Reserved);
    }
    board_ok(&manifest[18..34]).map_err(|_| Error::RackBoard)?;
    let mut rack_board = [0u8; BOARD_BYTES];
    rack_board.copy_from_slice(&manifest[18..34]);
    let info = PackageInfo {
        version: Version::decode(&manifest[0..10]),
        created: u64::from_le_bytes(manifest[10..18].try_into().unwrap()),
        rack_board,
        min_running_main: Version::decode(&manifest[34..44]),
    };
    let mut entries = [None::<Entry>; MAX_ENTRIES];
    let mut end = 0usize;
    for i in 0..entry_count {
        let at = PACKAGE_BYTES + i * ENTRY_BYTES;
        let e = Entry::decode(&manifest[at..at + ENTRY_BYTES])?;
        let (off, len) = (e.offset as usize, e.stored_len as usize);
        let stop = off.checked_add(len).ok_or(Error::EntryPlacement)?;
        if off % ALIGN != 0 || off < head_end || stop > total {
            return Err(Error::EntryPlacement);
        }
        for o in entries.iter().take(i).flatten() {
            let (a, b2) = (o.offset as usize, o.offset as usize + o.stored_len as usize);
            if off < b2 && a < stop {
                return Err(Error::EntryPlacement);
            }
            if same_target(o, &e) {
                return Err(Error::Duplicate);
            }
        }
        end = end.max(stop);
        entries[i] = Some(e);
    }
    if end != total {
        return Err(Error::TotalLen);
    }
    for i in 0..require_count {
        let at = PACKAGE_BYTES + entry_count * ENTRY_BYTES + i * REQUIRE_BYTES;
        Require::decode(&manifest[at..at + REQUIRE_BYTES])?;
    }
    let sig = &b[HEADER_BYTES + m..head_end];
    let mut key_id = [0u8; KEY_ID_BYTES];
    key_id.copy_from_slice(&sig[..KEY_ID_BYTES]);
    let mut signature = [0u8; 64];
    signature.copy_from_slice(&sig[KEY_ID_BYTES..SIG_BYTES]);
    Ok(Head { bytes: &b[..head_end], manifest, info, entry_count, require_count, key_id, signature, total_len: total as u32 })
}

/// Two entries that would update the same thing.
fn same_target(a: &Entry, b: &Entry) -> bool {
    if a.kind != b.kind {
        return false;
    }
    match (a.target, b.target) {
        (Target::Module { type_id: t1, hw_rev_min: l1, hw_rev_max: h1 }, Target::Module { type_id: t2, hw_rev_min: l2, hw_rev_max: h2 }) => {
            t1 == t2 && l1 <= h2 && l2 <= h1
        }
        // one main, one panel, one pack image per package
        _ => true,
    }
}

/// The 64-byte header for these lengths.
pub fn encode_header(manifest_len: u32, sig_len: u32, total_len: u32) -> [u8; HEADER_BYTES] {
    let mut b = [0u8; HEADER_BYTES];
    b[0..8].copy_from_slice(&MAGIC);
    b[8..10].copy_from_slice(&FORMAT.to_le_bytes());
    b[10..12].copy_from_slice(&(HEADER_BYTES as u16).to_le_bytes());
    b[12..16].copy_from_slice(&manifest_len.to_le_bytes());
    b[16..20].copy_from_slice(&sig_len.to_le_bytes());
    b[20..24].copy_from_slice(&total_len.to_le_bytes());
    let c = crc32(&b[..60]);
    b[60..64].copy_from_slice(&c.to_le_bytes());
    b
}

/// CRC-32 (zlib's), bitwise: only the header's 60 bytes go through it.
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &x in data {
        c ^= x as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    !c
}

pub(crate) fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}
pub(crate) fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
