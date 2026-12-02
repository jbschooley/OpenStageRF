// SPDX-License-Identifier: AGPL-3.0-or-later
//! The control blocks (`PLATFORM_PLAN.md` §4.3a).
//!
//! Two kinds, both sent in place of audio and concealed by packs without
//! counting as loss:
//!
//! * a [`Beacon`] once a second (every 100 ms in band): magic, the beacon
//!   format version, the 24-bit key fingerprint, the salt, the stream
//!   construction, the generation of the link profile in force, the
//!   profile's 16-bit id and (while a switch is announced) the next
//!   profile's, and a four-byte tag under the system key.  18 bytes.
//!   This is how a pack finds a rack, picks the key, adopts the salt and
//!   learns what each block's 2-bit generation means
//!   (`docs/link/mode_profile_id.md`).
//! * a [`Labels`] block: one name and one mix id per mix of the carrier's layout with a
//!   tag, `4 + 6 N + ⌈6 N / 8⌉` bytes for `N` mixes: each name 8 characters of 6 bits
//!   (`osrf_link_mode::label`), then the `N` mix ids of [`MIX_ID_BITS`] each (labels format
//!   4, 2026-10-16; format 3 had the names alone, `4 + 6 N`; format 2 was six ASCII bytes
//!   a name; format 1 was always four names, 28 bytes).  A mix id is the rack's own name
//!   for a mix, independent of the position and the carrier it rides on: a pack keeps the
//!   id of the mix its user picked and follows it when the operator reorders the mixes or
//!   changes the layout ([`Labels::position_of`]).  The pack knows `N` from the link
//!   profile the beacon names.  In band it repeats as often as half of the control bit's free
//!   periods allow ([`labels_bits`]: every 0.2 s for one or two mixes, 0.4 s for three
//!   to five, 0.6 s for six to eight), so a pack shows every name well within a
//!   second of keying.  Where control takes periods (the bench-only `narrow` carrier and the
//!   SX1262 packet bench; the `dual` / `dual_raw` carriers, which sent control in place of audio
//!   blocks, were retired 2026-10-16) it is the four-name block every ten seconds, chunked where the block is
//!   smaller.
//!   Cosmetic, verified under the key the beacon established.
//! * an [`Announcement`] in band only, in a window of its own every 1.2 s ([`FOLLOW_BITS`]),
//!   while the rack holds something that is leaving the carrier (2026-10-16): the whole carrier
//!   moving to a new frequency (frequency follow) or one mix moving to the
//!   rack's other carrier.  Only what moves and where to, under a four-byte tag.
//!
//! ```text
//! beacon: magic(1) │ version(1) │ fingerprint(3) │ salt(4) │ crypto:2 next:1 0:1 gen:2 0:2 (1)
//!         │ profile(2) │ next profile(2) │ tag(4) = 18
//! labels: magic(1) │ version(1) │ N × 8 × 6 bits (6) │ N × 6-bit id, zero padded to a byte
//!         │ tag(2)                                                    = 4 + 6 N + ⌈6 N / 8⌉
//! retune:   magic(1) │ version(1) │ kHz(3) │ fingerprint(3) │ tag(4) │ 0(1)    = 13 (window)
//! mix move: magic(1) │ version(1) │ id:6 0:2 (1) │ kHz(3) │ fingerprint(3) │ tag(4) = 13
//! ```

use crate::StreamKey;
use osrf_link_mode::profiles::ProfileId;
use osrf_crypto::stream::{key_fingerprint, StreamKind};
use osrf_crypto::KEY_LEN;

/// Blocks between beacons (3000 × 333 µs = 1 s).
pub const BEACON_INTERVAL: u32 = 3000;
/// Blocks between label blocks where control takes periods (10 s), and their phase within it.
pub const LABELS_INTERVAL: u32 = 30_000;
pub const LABELS_PHASE: u32 = 1500;
pub const BEACON_MAGIC: u8 = 0xC7;
pub const LABELS_MAGIC: u8 = 0xC8;
/// The labels format: 1 was four names whatever the layout (28 bytes, every ten seconds in band
/// too, until 2026-10-15); 2 has one name per mix of the layout, six ASCII bytes each; 3
/// (2026-10-15) packs each name as eight 6-bit characters in the same six bytes
/// (`osrf_link_mode::label::to_air`); 4 (2026-10-16) adds each position's mix id after the
/// names ([`MIX_ID_BITS`] each).  A pack ignores labels of another format (no names, no ids: it
/// shows `Mix N` and plays the position it has) rather than misread them: rack and packs update
/// together.
pub const LABELS_VERSION: u8 = 4;
/// Bits of one mix id on air.  The ids sit after the names, first position in the top bits,
/// and the last byte is padded with zero bits.  Six bits fit every layout's labels window in
/// the beacon cycles the names alone took (one cycle for one or two mixes, two for three to
/// five, three for six to eight): the labels interval is unchanged by the ids (a byte each
/// would have pushed eight mixes from three cycles to four, 0.6 s to 0.8 s).
pub const MIX_ID_BITS: usize = 6;
/// The id of no mix: a position the rack leaves empty, or an id a pack has not learned yet.
pub const NO_MIX_ID: u8 = 0;
/// The largest mix id: ids are 1..=63, unique within a rack.
pub const MAX_MIX_ID: u8 = (1 << MIX_ID_BITS) as u8 - 1;
/// Bytes the ids of `n` mixes take on air.
pub const fn mix_id_bytes(n: usize) -> usize {
    (n * MIX_ID_BITS).div_ceil(8)
}
/// Characters of one name: the mix-name rule's length (`osrf_link_mode::label`).
pub const LABEL_LEN: usize = osrf_link_mode::label::LABEL_LEN;
/// Bytes of one name on air (eight 6-bit characters).
pub const NAME_BYTES: usize = osrf_link_mode::label::LABEL_BYTES;
/// Names a labels block can carry: the most mixes any layout has (`[Mono; 8]`).
pub const MAX_LABELS: usize = 8;
/// Names the labels block carries where control takes periods (the bench-only `narrow` carrier
/// and the SX1262 packet bench, four mixes at most): always four, so its chunks and the periods
/// they take do not depend on the layout.
pub const CHUNKED_LABELS: usize = 4;
/// Names (and mix ids) a labels block of `n` mixes carries: `n` clamped to 1..=[`MAX_LABELS`].
const fn label_count(n: usize) -> usize {
    if n == 0 {
        1
    } else if n > MAX_LABELS {
        MAX_LABELS
    } else {
        n
    }
}
/// Bytes of a labels block with `n` names and ids (1..[`MAX_LABELS`]).
pub const fn labels_len(n: usize) -> usize {
    let n = label_count(n);
    1 + 1 + NAME_BYTES * n + mix_id_bytes(n) + 2
}
/// The beacon's format, which is the air format's: 1 was the unversioned 11-byte beacon with a
/// two-byte tag (until 2026-10-01); 2 added this byte and the four-byte tag; 3 (2026-10-14,
/// `docs/link/mode_profile_id.md`) names the link profile in force and the next one by 16-bit
/// ids, the block descriptor's top bits became the profile generation, and each in-band
/// window turns the beacon's bit order ([`beacon_bit`]).  A pack
/// ignores (and reports) a beacon of another version rather than failing its tag silently:
/// rack and packs update together.
pub const BEACON_VERSION: u8 = 3;
pub const BEACON_LEN: usize = 1 + 1 + 3 + 4 + 1 + 2 + 2 + 4;
/// Bytes of the beacon per control period where control takes periods: the smallest block of
/// any plan (one mono mix), so a rack and a pack on different plans cut it alike.
pub const BEACON_CHUNK_BYTES: usize = 11;
/// The labels block where control takes periods ([`CHUNKED_LABELS`] names).
pub const LABELS_LEN: usize = labels_len(CHUNKED_LABELS);
/// Largest control payload: labels for eight mixes (58 bytes).
pub const MAX_LEN: usize = labels_len(MAX_LABELS);
const _: () = assert!(MAX_LEN >= BEACON_LEN);

/// What a rack advertises every second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Beacon {
    pub fingerprint: u32,
    pub salt: u32,
    /// The link profile in force (`osrf_link_mode::profiles` id).  Raw: whether this build has
    /// it is the pack's business; one it lacks is "unsupported" (MP6).
    pub profile: ProfileId,
    /// Its generation, 0..4: the blocks' descriptor carries it (MP3).
    pub generation: u8,
    /// The profile the rack will switch to, as generation `generation + 1` (announced ahead of
    /// the switch, MP5).  No switch time is sent: the blocks' own generation says when.
    pub next: Option<ProfileId>,
    /// The stream's keystream and tag construction.
    pub kind: StreamKind,
}

impl Beacon {
    pub fn new(key: &[u8; KEY_LEN], salt: u32, profile: ProfileId, generation: u8, kind: StreamKind) -> Self {
        Beacon {
            fingerprint: key_fingerprint(key),
            salt,
            profile,
            generation: generation & 3,
            next: None,
            kind,
        }
    }
    /// Serialise with the tag for `period` under `key` (built with this
    /// beacon's salt).  Returns [`BEACON_LEN`].
    pub fn encode(&self, key: &StreamKey, period: u32, out: &mut [u8]) -> usize {
        let o = &mut out[..BEACON_LEN];
        o[0] = BEACON_MAGIC;
        o[1] = BEACON_VERSION;
        o[2..5].copy_from_slice(&self.fingerprint.to_be_bytes()[1..4]);
        o[5..9].copy_from_slice(&self.salt.to_be_bytes());
        // crypto bits 6-7, "next present" bit 5, bit 4 zero, generation 2-3, bits 0-1 zero
        o[9] = ((self.kind as u8) << 6) | ((self.next.is_some() as u8) << 5) | ((self.generation & 3) << 2);
        o[10..12].copy_from_slice(&self.profile.to_be_bytes());
        o[12..14].copy_from_slice(&self.next.unwrap_or(0).to_be_bytes());
        let tag = key.tag32(period, &o[..BEACON_LEN - 4]);
        o[BEACON_LEN - 4..].copy_from_slice(&tag);
        BEACON_LEN
    }
    /// Parse without verifying: enough to look the fingerprint up, read the
    /// salt and build the key.  `None` if this is not a beacon (or names a
    /// stream construction this build does not have).
    pub fn parse(bytes: &[u8]) -> Option<Beacon> {
        if bytes.len() < BEACON_LEN || bytes[0] != BEACON_MAGIC || bytes[1] != BEACON_VERSION {
            return None;
        }
        Some(Beacon {
            fingerprint: u32::from_be_bytes([0, bytes[2], bytes[3], bytes[4]]),
            salt: u32::from_be_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]),
            profile: u16::from_be_bytes([bytes[10], bytes[11]]),
            generation: (bytes[9] >> 2) & 3,
            next: (bytes[9] & 0x20 != 0).then(|| u16::from_be_bytes([bytes[12], bytes[13]])),
            kind: StreamKind::from_u8(bytes[9] >> 6)?,
        })
    }
    /// The format version a beacon-looking payload claims (its second byte), whatever it is.
    pub fn version(bytes: &[u8]) -> Option<u8> {
        (bytes.len() >= 2 && bytes[0] == BEACON_MAGIC).then(|| bytes[1])
    }
    pub fn verify(bytes: &[u8], key: &StreamKey, period: u32) -> bool {
        bytes.len() >= BEACON_LEN && key.tag32(period, &bytes[..BEACON_LEN - 4])[..] == bytes[BEACON_LEN - 4..BEACON_LEN]
    }
}

/// Mix names and mix ids, one each per mix of the layout.  Names follow the mix-name rule
/// (`osrf_link_mode::label`): [`LABEL_LEN`] characters of its set, space padded (all spaces:
/// no name, the pack shows `Mix N`); [`NAME_BYTES`] each on air.  Ids are 1..=[`MAX_MIX_ID`],
/// unique within the rack, [`NO_MIX_ID`] where the position holds no mix; [`MIX_ID_BITS`] each
/// on air.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Labels {
    pub labels: [[u8; LABEL_LEN]; MAX_LABELS],
    /// Position `p`'s mix id.
    pub ids: [u8; MAX_LABELS],
}

impl Labels {
    /// Names for mixes 0, 1, ...; a name the rule refuses goes out as no name (callers that
    /// take names from people check them first: the API and the profile build refuse them).
    /// Each named position's mix id is its position + 1 (a rack started from a profile's
    /// `[audio] labels` numbers its mixes in order; the control API sets its own,
    /// [`Self::set_id`]); the positions past `labels` have none.
    pub fn new(labels: &[&str]) -> Self {
        let mut l = Labels { labels: [[b' '; LABEL_LEN]; MAX_LABELS], ids: [NO_MIX_ID; MAX_LABELS] };
        for (i, name) in labels.iter().take(MAX_LABELS).enumerate() {
            let _ = l.set(i, name);
            l.ids[i] = i as u8 + 1;
        }
        l
    }
    /// Position `mix` now carries the mix whose id is `id` ([`NO_MIX_ID`]: no mix).  An id past
    /// [`MAX_MIX_ID`] is refused (false) and the position keeps its id; a position past
    /// [`MAX_LABELS`] is ignored.
    pub fn set_id(&mut self, mix: usize, id: u8) -> bool {
        if id > MAX_MIX_ID {
            return false;
        }
        if let Some(slot) = self.ids.get_mut(mix) {
            *slot = id;
        }
        true
    }
    /// Position `mix`'s mix id ([`NO_MIX_ID`] for none, or past [`MAX_LABELS`]).
    pub fn id(&self, mix: usize) -> u8 {
        self.ids.get(mix).copied().unwrap_or(NO_MIX_ID)
    }
    /// The position among the first `n` that carries mix `id`, if one does ([`NO_MIX_ID`] is
    /// never found).  The rack places a mix at most once, so the first match is the one.
    pub fn position_of(&self, id: u8, n: usize) -> Option<usize> {
        if id == NO_MIX_ID {
            return None;
        }
        self.ids[..label_count(n)].iter().position(|&x| x == id)
    }
    /// Mix `mix` is now called `name` (blank: no name).  A name the rule refuses leaves mix
    /// `mix` with no name and says why; a mix past [`MAX_LABELS`] is ignored.
    pub fn set(&mut self, mix: usize, name: &str) -> Result<(), osrf_link_mode::label::LabelError> {
        let Some(slot) = self.labels.get_mut(mix) else { return Ok(()) };
        let r = osrf_link_mode::label::pad(name);
        *slot = r.unwrap_or([b' '; LABEL_LEN]);
        r.map(|_| ())
    }
    /// Mix `mix`'s name, trimmed; empty past [`MAX_LABELS`], when it was blank, or when its
    /// bytes break the rule.
    pub fn label(&self, mix: usize) -> &str {
        self.labels.get(mix).map_or("", osrf_link_mode::label::unpad)
    }
    /// Serialise the first `n` names and ids with the tag for `period` under `key`.  Returns
    /// [`labels_len`]`(n)`.
    pub fn encode(&self, n: usize, key: &StreamKey, period: u32, out: &mut [u8]) -> usize {
        let len = labels_len(n);
        let n = label_count(n);
        let o = &mut out[..len];
        o[0] = LABELS_MAGIC;
        o[1] = LABELS_VERSION;
        for (i, l) in self.labels[..n].iter().enumerate() {
            o[2 + i * NAME_BYTES..2 + (i + 1) * NAME_BYTES].copy_from_slice(&osrf_link_mode::label::to_air(l));
        }
        let ids = &mut o[2 + n * NAME_BYTES..2 + n * NAME_BYTES + mix_id_bytes(n)];
        ids.fill(0);
        for (i, &id) in self.ids[..n].iter().enumerate() {
            // (an id past MAX_MIX_ID never gets in: `set_id` refuses it)
            let v = (id & MAX_MIX_ID) as u16;
            let bit = i * MIX_ID_BITS;
            // big-endian over two bytes; the second may be the last byte's padding or absent
            let w = v << (16 - MIX_ID_BITS - bit % 8);
            ids[bit / 8] |= (w >> 8) as u8;
            if let Some(b) = ids.get_mut(bit / 8 + 1) {
                *b |= w as u8;
            }
        }
        let tag = key.tag16(period, &o[..len - 2]);
        o[len - 2..].copy_from_slice(&tag);
        len
    }
    /// Parse and verify a block of `n` names and ids under `key` for `period`; the names past
    /// `n` are blank and their ids [`NO_MIX_ID`].
    pub fn decode(n: usize, bytes: &[u8], key: &StreamKey, period: u32) -> Option<Labels> {
        let len = labels_len(n);
        let n = label_count(n);
        if bytes.len() < len || bytes[0] != LABELS_MAGIC || bytes[1] != LABELS_VERSION {
            return None;
        }
        if key.tag16(period, &bytes[..len - 2]) != [bytes[len - 2], bytes[len - 1]] {
            return None;
        }
        Some(Self::from_body(n, bytes))
    }
    /// The names and ids of a block of `n` (1..=[`MAX_LABELS`]) whose format and tag have been
    /// checked ([`Self::decode`], [`LabelsBits::verify`]).
    fn from_body(n: usize, bytes: &[u8]) -> Labels {
        let n = label_count(n);
        let mut labels = [[b' '; LABEL_LEN]; MAX_LABELS];
        for (i, l) in labels[..n].iter_mut().enumerate() {
            let mut a = [0u8; NAME_BYTES];
            a.copy_from_slice(&bytes[2 + i * NAME_BYTES..2 + (i + 1) * NAME_BYTES]);
            *l = osrf_link_mode::label::from_air(&a);
        }
        let mut ids = [NO_MIX_ID; MAX_LABELS];
        let at = &bytes[2 + n * NAME_BYTES..2 + n * NAME_BYTES + mix_id_bytes(n)];
        for (i, id) in ids[..n].iter_mut().enumerate() {
            let bit = i * MIX_ID_BITS;
            let w = ((at[bit / 8] as u16) << 8) | at.get(bit / 8 + 1).copied().unwrap_or(0) as u16;
            *id = (w >> (16 - MIX_ID_BITS - bit % 8)) as u8 & MAX_MIX_ID;
        }
        Labels { labels, ids }
    }
}

/// How a control payload of `len` bytes rides on a carrier whose blocks
/// are `block_bytes` long: split into chunks spread evenly over its
/// interval, one chunk per period, starting at `phase`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schedule {
    pub block_bytes: usize,
    pub len: usize,
    pub interval: u32,
    pub phase: u32,
    pub chunks: u32,
    pub spacing: u32,
}

impl Schedule {
    pub const fn new(block_bytes: usize, len: usize, interval: u32, phase: u32) -> Self {
        let bb = if block_bytes == 0 { 1 } else { block_bytes };
        let chunks = len.div_ceil(bb) as u32;
        Schedule {
            block_bytes: bb,
            len,
            interval,
            phase,
            chunks,
            spacing: interval / chunks,
        }
    }
    /// Chunks in consecutive periods instead of spread over the interval: the beacon's, so a
    /// beacon split over small blocks (14 bytes in 11-byte mono blocks) never lands on a
    /// labels period.
    pub const fn packed(self) -> Self {
        Schedule { spacing: 1, ..self }
    }
    /// Which chunk (if any) of the payload `period` carries.
    pub const fn chunk(&self, period: u32) -> Option<u32> {
        let o = period.wrapping_sub(self.phase) % self.interval;
        if o.is_multiple_of(self.spacing) && o / self.spacing < self.chunks {
            Some(o / self.spacing)
        } else {
            None
        }
    }
    /// The period the payload is tagged for: the first chunk's.
    pub const fn base(&self, period: u32) -> u32 {
        period.wrapping_sub(period.wrapping_sub(self.phase) % self.interval)
    }
    /// Periods in `0..period` that carry a chunk.
    pub const fn count_up_to(&self, period: u32) -> u32 {
        let n = self.interval as u64;
        // shift so the chunks sit at offsets 0, spacing, .. of each interval
        let s0 = (n - self.phase as u64 % n) % n;
        (self.before(s0 + period as u64) - self.before(s0)) as u32
    }
    /// Shifted offsets in `0..x` that are chunk positions.
    const fn before(&self, x: u64) -> u64 {
        let n = self.interval as u64;
        let (chunks, spacing) = (self.chunks as u64, self.spacing as u64);
        let r = x % n;
        let k = (r + spacing - 1) / spacing;
        (x / n) * chunks + if k < chunks { k } else { chunks }
    }
    /// Bytes of the encoded payload that chunk `i` carries.
    pub fn slice(&self, i: u32) -> core::ops::Range<usize> {
        let start = (i as usize * self.block_bytes).min(self.len);
        start..((i as usize + 1) * self.block_bytes).min(self.len)
    }
}

/// How a control payload rides **in band** (2026-10-01): on a carrier that gives no period to
/// control, every block carries one control bit outside its audio plan, and a payload's bits
/// sit in its window's periods in order, MSB first.  The beacon's 144 bits take periods
/// 0..144 of every 300 (a beacon each 100 ms, so a pack keys within ~0.1 s); the labels'
/// `32 + 48 N + 8 ⌈6 N / 8⌉` bits take the periods between beacon windows (`cycle` 300, `skip` 144) in
/// windows of their own ([`labels_bits`]).  A receiver needs every bit of a window; a lost
/// block loses that copy until the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitSchedule {
    pub len_bits: u32,
    pub interval: u32,
    pub phase: u32,
    /// Periods are taken in cycles of `cycle`, leaving out the first `skip` of each.
    pub cycle: u32,
    pub skip: u32,
}

impl BitSchedule {
    /// Which bit of the payload (if any) `period` carries.
    pub const fn bit(&self, period: u32) -> Option<u32> {
        let o = period.wrapping_sub(self.phase) % self.interval;
        let (c, pos) = (o / self.cycle, o % self.cycle);
        if pos < self.skip {
            return None;
        }
        let i = c * (self.cycle - self.skip) + pos - self.skip;
        if i < self.len_bits {
            Some(i)
        } else {
            None
        }
    }
    /// The period the payload is tagged for: its first bit's.
    pub const fn base(&self, period: u32) -> u32 {
        period.wrapping_sub(period.wrapping_sub(self.phase) % self.interval)
    }
}

/// Periods between in-band beacons (100 ms).
pub const BEACON_IN_BAND_INTERVAL: u32 = 300;
pub const BEACON_BITS: BitSchedule = BitSchedule {
    len_bits: BEACON_LEN as u32 * 8,
    interval: BEACON_IN_BAND_INTERVAL,
    phase: 0,
    cycle: BEACON_IN_BAND_INTERVAL,
    skip: 0,
};
/// Periods of each in-band cycle the beacon leaves free (156 with the 144-bit beacon).
pub const FREE_BITS_PER_CYCLE: u32 = BEACON_IN_BAND_INTERVAL - BEACON_LEN as u32 * 8;
/// Beacon cycles a labels window of `n` names spans (one for one or two names, two for three to
/// five, three for six to eight).
pub const fn labels_cycles(n: usize) -> u32 {
    (labels_len(n) as u32 * 8).div_ceil(FREE_BITS_PER_CYCLE)
}
/// The in-band labels schedule for a carrier of `n_mixes` mixes (2026-10-15): a window of
/// [`labels_len`]`(n_mixes)` bytes in the free periods of [`labels_cycles`] beacon cycles, then
/// as many cycles left alone, and again.  The labels take at most half of the control bit's
/// free periods, whatever the layout: every other window of cycles stays free for later control
/// payloads (780 free bit-periods a second with today's beacon).  Windows start at period 0 of
/// the rack's count, right after a beacon window (a pack keyed by that beacon window has the
/// names within one labels window).  The beacon's own periods are never taken (`skip`); were
/// the beacon to grow, the labels windows would stretch and the interval with them.
pub const fn labels_bits(n_mixes: usize) -> BitSchedule {
    let cycles = labels_cycles(n_mixes);
    BitSchedule {
        len_bits: labels_len(n_mixes) as u32 * 8,
        interval: 2 * cycles * BEACON_IN_BAND_INTERVAL,
        phase: 0,
        cycle: BEACON_IN_BAND_INTERVAL,
        skip: BEACON_LEN as u32 * 8,
    }
}
const _: () = assert!(
    labels_len(MAX_LABELS) as u32 * 8 <= labels_cycles(MAX_LABELS) * FREE_BITS_PER_CYCLE
        && FREE_BITS_PER_CYCLE > 0,
    "a labels window fits its cycles"
);
const _: () = assert!(BEACON_LEN * 8 < BEACON_IN_BAND_INTERVAL as usize, "in-band beacon longer than its interval");
/// The mix ids cost no labels interval: every layout's window spans the beacon cycles the names
/// alone did (labels format 3, `4 + 6 N` bytes).
const _: () = {
    let mut n = 1;
    while n <= MAX_LABELS {
        assert!(
            labels_cycles(n) == ((4 + NAME_BYTES * n) as u32 * 8).div_ceil(FREE_BITS_PER_CYCLE),
            "the mix ids lengthen a labels window"
        );
        n += 1;
    }
};

/// The follow payloads' magic: a whole-carrier retune ([`Announcement::Retune`]) and one mix
/// moving to the rack's other carrier ([`Announcement::MixMove`]).
pub const RETUNE_MAGIC: u8 = 0xC9;
pub const MIX_MOVE_MAGIC: u8 = 0xCA;
/// The follow payloads' format (2026-10-16): 1.
pub const FOLLOW_VERSION: u8 = 1;
/// Bytes of a retune payload: magic, version, new frequency (kHz, 24 bits), key fingerprint (24
/// bits), tag (4).
pub const RETUNE_LEN: usize = 1 + 1 + 3 + 3 + 4;
/// Bytes of a mix-move payload: magic, version, mix id (6 bits, two zero bits), new frequency,
/// key fingerprint, tag.
pub const MIX_MOVE_LEN: usize = 1 + 1 + 1 + 3 + 3 + 4;
/// Bits of the follow window: the longer payload; a retune leaves its last byte zero.
pub const FOLLOW_WINDOW_BITS: u32 = MIX_MOVE_LEN as u32 * 8;
/// The in-band follow window (2026-10-16): 104 periods right
/// after the beacon window of cycle 3 of every twelve (one window every 1.2 s, the same rate for
/// every layout and whether or not a payload is being sent).  Cycle 3 of 12 is one the labels
/// leave free for every layout ([`labels_bits`] takes cycles `0..k` of every `2k`, `k` 1 to 3), so
/// the follow window never meets the beacon's or the labels' periods: neither changes rate or
/// place when a follow is announced.  The rack fills it only while it holds a carrier (or a mix)
/// that is leaving; otherwise the periods carry zero bits, which no payload's magic matches.
pub const FOLLOW_BITS: BitSchedule = BitSchedule {
    len_bits: FOLLOW_WINDOW_BITS,
    interval: 12 * BEACON_IN_BAND_INTERVAL,
    phase: 3 * BEACON_IN_BAND_INTERVAL,
    cycle: BEACON_IN_BAND_INTERVAL,
    skip: BEACON_LEN as u32 * 8,
};
const _: () = assert!(FOLLOW_WINDOW_BITS <= FREE_BITS_PER_CYCLE, "a follow payload fits one cycle's free periods");
/// The follow window's cycle is free of labels for every layout.
const _: () = {
    let mut n = 1;
    while n <= MAX_LABELS {
        let k = labels_cycles(n);
        assert!(3 % (2 * k) >= k, "the follow window's cycle carries labels");
        assert!((12 * BEACON_IN_BAND_INTERVAL).is_multiple_of(2 * k * BEACON_IN_BAND_INTERVAL), "the follow interval is a multiple of every labels interval");
        n += 1;
    }
};
/// The largest frequency a follow payload can name (24 bits of kHz, ~16.7 GHz).
pub const FOLLOW_MAX_KHZ: u32 = (1 << 24) - 1;

/// What the rack announces in the follow window while something leaves the carrier (2026-10-16).
/// Only what moves and where to: no switch time, delay, countdown, count, position, profile,
/// salt or list, and never anything of the other carrier's beacon or
/// labels.  The tag (32 bits under the carrier's stream key, for the window's period) covers it
/// all; a pack acts on it only under the key it is keyed with and with its own fingerprint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Announcement {
    /// The whole carrier is moving to `khz` (frequency follow):
    /// `{new_frequency, key_fingerprint}` only.
    Retune { khz: u32, fingerprint: u32 },
    /// The mix with rack-wide id `id` (labels format 4) is moving to the rack's carrier on `khz`
    /// (`mix_move_check.md` §1, C2): `{mix id, new_frequency, key_fingerprint}` only.
    MixMove { id: u8, khz: u32, fingerprint: u32 },
}

impl Announcement {
    pub const fn khz(&self) -> u32 {
        match *self {
            Announcement::Retune { khz, .. } | Announcement::MixMove { khz, .. } => khz,
        }
    }
    pub const fn fingerprint(&self) -> u32 {
        match *self {
            Announcement::Retune { fingerprint, .. } | Announcement::MixMove { fingerprint, .. } => fingerprint,
        }
    }
    /// Whether it can go on air: a frequency in 24 bits (not 0) and, for a move, a mix id.
    pub const fn valid(&self) -> bool {
        let f = self.khz();
        f != 0
            && f <= FOLLOW_MAX_KHZ
            && match *self {
                Announcement::MixMove { id, .. } => id != NO_MIX_ID && id <= MAX_MIX_ID,
                Announcement::Retune { .. } => true,
            }
    }
    /// Serialise into the follow window's [`FOLLOW_WINDOW_BITS`] with the tag for `period` under
    /// `key` (a retune leaves the window's last byte zero).  Returns the payload's own length.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    pub fn encode(&self, key: &StreamKey, period: u32, out: &mut [u8]) -> usize {
        let o = &mut out[..MIX_MOVE_LEN];
        o.fill(0);
        let (magic, head) = match *self {
            Announcement::Retune { .. } => (RETUNE_MAGIC, 2),
            Announcement::MixMove { id, .. } => {
                o[2] = (id & MAX_MIX_ID) << 2;
                (MIX_MOVE_MAGIC, 3)
            }
        };
        o[0] = magic;
        o[1] = FOLLOW_VERSION;
        o[head..head + 3].copy_from_slice(&(self.khz() & FOLLOW_MAX_KHZ).to_be_bytes()[1..4]);
        o[head + 3..head + 6].copy_from_slice(&(self.fingerprint() & 0xFF_FFFF).to_be_bytes()[1..4]);
        let len = head + 6 + 4;
        let tag = key.tag32(period, &o[..len - 4]);
        o[len - 4..len].copy_from_slice(&tag);
        len
    }
    /// Parse and verify a follow window under `key` for `period`.  `None` for anything else:
    /// zero bits (no payload this window), another format, a bad tag, a window cut short.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    pub fn decode(bytes: &[u8], key: &StreamKey, period: u32) -> Option<Announcement> {
        let head = Self::head(bytes)?;
        let len = head + 6 + 4;
        if key.tag32(period, &bytes[..len - 4])[..] != bytes[len - 4..len] {
            return None;
        }
        Self::from_body(bytes)
    }
    /// The payload's head length (2 a retune, 3 a move) from its magic, if `bytes` is a follow
    /// window of this format.
    const fn head(bytes: &[u8]) -> Option<usize> {
        if bytes.len() < MIX_MOVE_LEN || bytes[1] != FOLLOW_VERSION {
            return None;
        }
        match bytes[0] {
            RETUNE_MAGIC => Some(2),
            MIX_MOVE_MAGIC => Some(3),
            _ => None,
        }
    }
    /// The payload of a window whose tag has been checked ([`Self::decode`], [`FollowBits`]).
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    pub fn from_body(bytes: &[u8]) -> Option<Announcement> {
        let head = Self::head(bytes)?;
        let len = head + 6 + 4;
        let u24 = |b: &[u8]| u32::from_be_bytes([0, b[0], b[1], b[2]]);
        let khz = u24(&bytes[head..head + 3]);
        let fingerprint = u24(&bytes[head + 3..head + 6]);
        let a = if head == 2 {
            if bytes[len..MIX_MOVE_LEN].iter().any(|&b| b != 0) {
                return None;
            }
            Announcement::Retune { khz, fingerprint }
        } else {
            if bytes[2] & 3 != 0 {
                return None;
            }
            Announcement::MixMove { id: bytes[2] >> 2, khz, fingerprint }
        };
        a.valid().then_some(a)
    }
}

/// How far each in-band beacon window turns the beacon's bit order (air format 3).  The magic
/// and version (bits 0-15) always go first, in order; window `w` (periods `300 w ..`) sends the
/// rest turned: payload bit `16 + (o - 16 + 37 w) mod 128` at offset `o >= 16`.  A loss locked to
/// the rack's clock (the bench's `OSRF_PACK_DROP_EVERY`, any period dividing 300) took the same
/// payload bits from every window, and once format 3's body grew past bit 100 a drop every 100th
/// period took a body bit from every window and the pack would never key (format 2 lost a tag
/// bit there, which a later window makes up).  Turned, such a loss takes other bits each window
/// and [`BeaconBits`] still merges a whole body.  The magic and version stay put: a loss on them
/// costs nothing ([`BeaconBits`] fills them from the format), and a pack switched on in the
/// first 16 periods of a window still keys at its end (turning them too cost ~5 ms of mean
/// keying time in the host simulation).
pub const BEACON_ROTATE: u32 = 37;
/// The beacon's leading bits that never turn: magic and version.
pub const BEACON_FIXED_BITS: u32 = 16;

/// The in-band beacon's payload bit `period` carries, and its offset in the window: `(offset,
/// bit)`.  Offset 0 opens a window, offset `len - 1` closes it.
pub const fn beacon_bit(period: u32) -> Option<(u32, u32)> {
    match BEACON_BITS.bit(period) {
        None => None,
        Some(o) if o < BEACON_FIXED_BITS => Some((o, o)),
        Some(o) => {
            let n = BEACON_BITS.len_bits - BEACON_FIXED_BITS;
            let w = (period.wrapping_sub(BEACON_BITS.phase) / BEACON_IN_BAND_INTERVAL) % n;
            Some((o, BEACON_FIXED_BITS + (o - BEACON_FIXED_BITS + w * BEACON_ROTATE) % n))
        }
    }
}

/// Both schedules for a carrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Control {
    pub beacon: Schedule,
    pub labels: Schedule,
    /// Control rides in band ([`BitSchedule`]): no period is a control period.
    pub in_band: bool,
    /// Names the labels block carries: the layout's mixes in band ([`Self::with_mixes`]),
    /// [`CHUNKED_LABELS`] where control takes periods.
    pub label_names: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Beacon,
    Labels,
}

impl Control {
    pub const fn new(block_bytes: usize) -> Self {
        Control {
            // chunked by the smallest block of any plan, not this plan's: a pack hears the
            // beacon before it knows the rack's plan, and both ends must cut it alike (the
            // 11-byte beacon fit any block whole; the 14-byte one does not, 2026-10-01)
            beacon: Schedule::new(BEACON_CHUNK_BYTES, BEACON_LEN, BEACON_INTERVAL, 0).packed(),
            labels: Schedule::new(block_bytes, LABELS_LEN, LABELS_INTERVAL, LABELS_PHASE),
            in_band: false,
            label_names: CHUNKED_LABELS,
        }
    }
    /// The carrier has `n_mixes` mixes: in band, the labels carry that many names (and their
    /// window and interval follow, [`labels_bits`]).  Where control takes periods the labels
    /// stay the four-name block.
    pub const fn with_mixes(self, n_mixes: usize) -> Self {
        if self.in_band {
            Control { label_names: n_mixes, ..self }
        } else {
            self
        }
    }
    /// The in-band labels schedule.
    pub const fn labels_bits(&self) -> BitSchedule {
        labels_bits(self.label_names)
    }
    /// The gapless carrier's control: every period carries audio and one control bit.
    pub const fn in_band(block_bytes: usize) -> Self {
        Control { in_band: true, ..Self::new(block_bytes) }
    }
    /// Which control payload's bit (if any) `period`'s control bit carries, in band (for the
    /// beacon, the payload bit in the window's turned order, [`beacon_bit`]).
    pub const fn bit(&self, period: u32) -> Option<(Kind, u32)> {
        if !self.in_band {
            None
        } else if let Some((_, i)) = beacon_bit(period) {
            Some((Kind::Beacon, i))
        } else if let Some(i) = labels_bits(self.label_names).bit(period) {
            Some((Kind::Labels, i))
        } else {
            None
        }
    }
    /// Which bit of the follow window ([`FOLLOW_BITS`]) `period`'s control bit carries, in band
    /// (never a beacon's or a labels' period).
    pub const fn follow_bit(&self, period: u32) -> Option<u32> {
        if !self.in_band || self.bit(period).is_some() {
            None
        } else {
            FOLLOW_BITS.bit(period)
        }
    }
    /// What `period` carries instead of audio, if anything.
    pub const fn chunk(&self, period: u32) -> Option<(Kind, u32)> {
        if self.in_band {
            None
        } else if let Some(i) = self.beacon.chunk(period) {
            Some((Kind::Beacon, i))
        } else if let Some(i) = self.labels.chunk(period) {
            Some((Kind::Labels, i))
        } else {
            None
        }
    }
    pub const fn is_control(&self, period: u32) -> bool {
        self.chunk(period).is_some()
    }
    /// Control periods in `0..period` (the two schedules never coincide).
    pub const fn count_up_to(&self, period: u32) -> u32 {
        if self.in_band {
            return 0;
        }
        self.beacon.count_up_to(period) + self.labels.count_up_to(period)
    }
}

#[cfg(test)]
mod in_band_tests {
    extern crate std;
    use super::*;

    #[test]
    fn in_band_payloads_round_trip_and_a_gap_drops_the_window() {
        let c = Control::in_band(38);
        assert!(!c.is_control(0) && c.count_up_to(90_000) == 0);
        let beacon: [u8; MAX_LEN] = core::array::from_fn(|i| (i as u8).wrapping_mul(37) ^ 0x5A);
        // (the schedule's positions, by offset: the window's turned bit order is `beacon_bit`'s,
        // tested with `BeaconBits`)
        let off = |p: u32| beacon_bit(p).map(|(o, _)| o);
        let mut asm = BitAssembler::new(BEACON_BITS);
        let mut got = None;
        for p in 6000u32..6200 {
            if let (Some((Kind::Beacon, _)), Some(i)) = (c.bit(p), off(p)) {
                if let Some(r) = asm.push(p, payload_bit(&beacon, i)) {
                    got = Some(r);
                }
            }
        }
        let (base, bytes) = got.expect("a whole beacon window");
        assert_eq!(base, 6000);
        assert_eq!(&bytes[..BEACON_LEN], &beacon[..BEACON_LEN]);
        // one lost period in the next window: no payload from it
        let mut got = None;
        for p in 9000u32..9200 {
            if p == 9040 {
                continue;
            }
            if let Some(i) = off(p) {
                got = got.or(asm.push(p, payload_bit(&beacon, i)));
            }
        }
        assert!(got.is_none());
        // two radios: every period's copy arrives twice (the second with its bit flipped); the
        // first copy's bit stands and the window still assembles
        let mut got = None;
        for p in 12_000u32..12_200 {
            if let Some(i) = off(p) {
                let bit = payload_bit(&beacon, i);
                got = got.or(asm.push(p, bit));
                got = got.or(asm.push(p, !bit));
            }
        }
        let (base, bytes) = got.expect("a whole beacon window from two copies of each period");
        assert_eq!(base, 12_000);
        assert_eq!(&bytes[..BEACON_LEN], &beacon[..BEACON_LEN]);
        // the labels window lies inside a beacon second and never meets the beacon's
        for p in 0..60_000u32 {
            if let Some((Kind::Labels, _)) = c.bit(p) {
                assert!(BEACON_BITS.bit(p).is_none());
            }
        }
        // labels (four names and ids, 248 bits, `Control::in_band` without `with_mixes`): the
        // 156 periods after the beacon window of cycle 0 and 92 of cycle 1, every four cycles; the
        // beacon's own bits after the magic and version turn by 37 a window
        assert_eq!(c.bit(1500), Some((Kind::Beacon, 0)));
        assert_eq!(c.bit(1516), Some((Kind::Beacon, 16 + 5 * 37 % 128)));
        assert_eq!(c.bit(31_200), Some((Kind::Beacon, 0)));
        assert_eq!(c.bit(31_344), Some((Kind::Labels, 0)));
        assert_eq!(c.bit(31_499), Some((Kind::Labels, 155)));
        assert_eq!(c.bit(31_500), Some((Kind::Beacon, 0)));
        assert_eq!(c.bit(31_644), Some((Kind::Labels, 156)));
        assert_eq!(c.bit(31_735), Some((Kind::Labels, 247)));
        assert_eq!(c.bit(31_736), None);
        assert_eq!(c.bit(31_944), None, "cycles 2 and 3 of the four stay free");
        assert_eq!(c.bit(32_544), Some((Kind::Labels, 0)));
        // every payload bit once a window, whatever the turn
        for w in [0u32, 1, 20, 127, 128, 1000] {
            let mut seen = std::vec![false; BEACON_LEN * 8];
            for p in w * 300..w * 300 + 300 {
                if let Some((_, i)) = beacon_bit(p) {
                    assert!(!seen[i as usize]);
                    seen[i as usize] = true;
                }
            }
            assert!(seen.iter().all(|&x| x), "window {w}");
        }
        // every layout: each labels bit index once a window, in period order, never in a beacon
        // window, and at most half the free periods taken
        for n in 1..=MAX_LABELS {
            let c = Control::in_band(38).with_mixes(n);
            let s = c.labels_bits();
            let at: std::vec::Vec<(u32, u32)> = (0..s.interval)
                .filter_map(|p| match c.bit(p) {
                    Some((Kind::Labels, i)) => Some((p, i)),
                    _ => None,
                })
                .collect();
            let idx: std::vec::Vec<u32> = at.iter().map(|&(_, i)| i).collect();
            assert_eq!(idx, (0..labels_len(n) as u32 * 8).collect::<std::vec::Vec<_>>(), "{n} names");
            assert!(at.iter().all(|&(p, _)| BEACON_BITS.bit(p).is_none()));
            let free = (0..s.interval).filter(|&p| BEACON_BITS.bit(p).is_none()).count();
            assert!(2 * at.len() <= free, "{n} names take {} of {free} free periods", at.len());
            assert_eq!(s.interval, [600, 600, 1200, 1200, 1200, 1800, 1800, 1800][n - 1], "{n} names");
            // the same intervals as with the names alone (labels formats 2 and 3, 8 × 6 bits a
            // name): the ids' 6 bits each fit the windows' spare periods
            assert_eq!(s.len_bits, (4 + 6 * n as u32 + (6 * n as u32).div_ceil(8)) * 8, "{n} names");
        }
        // where control takes periods the labels stay four names, whatever the layout
        assert_eq!(Control::new(38).with_mixes(8).label_names, CHUNKED_LABELS);
    }
}

#[cfg(test)]
mod count_tests {
    use super::*;

    #[test]
    fn control_periods_are_counted_as_the_schedules_place_them() {
        let c = Control::new(38);
        for p in (0..70_000u32).step_by(97) {
            let brute = (0..p).filter(|&q| c.is_control(q)).count() as u32;
            assert_eq!(c.count_up_to(p), brute, "count_up_to({p})");
        }
    }
}

/// Reassembles one in-band control payload from its periods' control bits.
#[derive(Clone, Copy, Debug)]
pub struct BitAssembler {
    schedule: BitSchedule,
    base: u32,
    /// The bit index expected next; `u32::MAX` waits for a window's first bit.
    next: u32,
    bytes: [u8; MAX_LEN],
    /// The period last fed: a second copy of it is ignored, so the first copy's bit stands and
    /// the window goes on.  (A two-radio pack keeps one assembler per radio, each fed only that
    /// radio's bits, so it never takes a window's bits from both: `RxAudio`, 2026-10-18.)
    last: u32,
}

impl BitAssembler {
    pub const fn new(schedule: BitSchedule) -> Self {
        BitAssembler { schedule, base: 0, next: u32::MAX, bytes: [0; MAX_LEN], last: u32::MAX }
    }
    /// Feed `period`'s control bit.  Returns the payload and its tag period once a whole
    /// window has arrived in order; any gap drops the window.  Another copy of the period just
    /// fed is ignored (until 2026-10-11 it dropped the window, so a two-radio pack on the
    /// gapless carrier never assembled an in-band beacon).
    pub fn push(&mut self, period: u32, bit: bool) -> Option<(u32, [u8; MAX_LEN])> {
        let i = self.schedule.bit(period)?;
        if period == self.last {
            return None;
        }
        self.last = period;
        let base = self.schedule.base(period);
        if i == 0 {
            self.base = base;
            self.next = 0;
            self.bytes = [0; MAX_LEN];
        }
        if i != self.next || base != self.base {
            self.next = u32::MAX;
            return None;
        }
        if bit {
            self.bytes[(i / 8) as usize] |= 0x80 >> (i % 8);
        }
        self.next = i + 1;
        if self.next == self.schedule.len_bits {
            self.next = u32::MAX;
            Some((base, self.bytes))
        } else {
            None
        }
    }
}

/// Tag bits a beacon assembled across windows must have verified before it stands: as many as
/// one whole window's tag.
pub const BEACON_TAG_BITS: u32 = 32;
const BEACON_BODY_BITS: u32 = (BEACON_LEN as u32 - 4) * 8;

/// One window's worth of the in-band beacon from [`BeaconBits`]: the body (merged over the
/// windows since it last changed) and this window's tag bits that arrived (`tag_mask`, MSB
/// first like the tag).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeaconCandidate {
    /// The period the window is tagged for.
    pub base: u32,
    pub bytes: [u8; BEACON_LEN],
    pub tag_mask: u32,
}

/// Reassembles the in-band beacon across windows (2026-10-13).  A [`BitAssembler`] needs all
/// 144 periods of one window, so a pack that loses a period in every window (any loss more
/// often than one in ~140 periods, or a regular one that hits the same place of each window)
/// never keys.  The body (magic to mode) is the same in every window of a rack's run and only
/// the tag depends on the window's period, so the body is merged from every window's bits (a
/// bit that disagrees with the one held means the rack changed: the merge starts over from the
/// window's own bits), the magic and version bits fill in from the format where no window
/// brought them, and each window's arrived tag bits are checked against the tag for its own
/// period.  The beacon stands once [`BEACON_TAG_BITS`] tag bits have verified for this body, so
/// a forgery is still a 2^-32 guess; a window whole and clean keys at its last bit as before.
/// A loss whose period divides the 300-period cycle and lands on the same body bits past the
/// version in every window still never keys (a real interferer is not locked to the rack's
/// clock and walks off them; the bench's `OSRF_PACK_DROP_EVERY` is).
#[derive(Clone, Copy, Debug)]
pub struct BeaconBits {
    body: [u8; BEACON_LEN - 4],
    body_known: [u8; BEACON_LEN - 4],
    /// The body bits the window being received brought.
    win_known: [u8; BEACON_LEN - 4],
    /// The window being received, its tag bits and which arrived.
    base: u32,
    tag: u32,
    tag_mask: u32,
    /// The window's tag bits have been handed out (its last bit came, or a later window began).
    done: bool,
    /// Tag bits verified for this body.
    credit: u32,
    /// The period last fed (another copy of it is ignored, as in [`BitAssembler`]; a two-radio
    /// pack keeps one per radio).
    last: u32,
}

impl BeaconBits {
    pub const fn new() -> Self {
        BeaconBits {
            body: [0; BEACON_LEN - 4],
            body_known: [0; BEACON_LEN - 4],
            win_known: [0; BEACON_LEN - 4],
            base: u32::MAX,
            tag: 0,
            tag_mask: 0,
            done: true,
            credit: 0,
            last: u32::MAX,
        }
    }
    /// Feed `period`'s control bit.  Returns a window to verify ([`Self::verify`]) when its
    /// last bit arrives, or when a later window's first bit shows it is over, once the body is
    /// whole and some of the window's tag bits came.
    pub fn push(&mut self, period: u32, bit: bool) -> Option<BeaconCandidate> {
        let (o, i) = beacon_bit(period)?;
        if period == self.last {
            return None;
        }
        self.last = period;
        let base = BEACON_BITS.base(period);
        let mut out = None;
        if base != self.base {
            if !self.done {
                out = self.candidate();
            }
            self.base = base;
            self.tag = 0;
            self.tag_mask = 0;
            self.win_known = [0; BEACON_LEN - 4];
            self.done = false;
        }
        if i < BEACON_BODY_BITS {
            let (byte, m) = ((i / 8) as usize, 0x80u8 >> (i % 8));
            if self.body_known[byte] & m != 0 && (self.body[byte] & m != 0) != bit {
                // another body: keep only what this window brought
                self.body_known = self.win_known;
                self.credit = 0;
            }
            self.body_known[byte] |= m;
            self.win_known[byte] |= m;
            if bit {
                self.body[byte] |= m;
            } else {
                self.body[byte] &= !m;
            }
        } else {
            let m = 0x8000_0000u32 >> (i - BEACON_BODY_BITS);
            self.tag_mask |= m;
            if bit {
                self.tag |= m;
            }
        }
        if o + 1 == BEACON_BITS.len_bits && !self.done {
            self.done = true;
            out = self.candidate();
        }
        out
    }
    fn candidate(&self) -> Option<BeaconCandidate> {
        if self.tag_mask == 0 {
            return None;
        }
        let mut bytes = [0u8; BEACON_LEN];
        let fixed = [BEACON_MAGIC, BEACON_VERSION];
        for k in 0..BEACON_LEN - 4 {
            let known = self.body_known[k];
            if known != 0xFF {
                // only the format's own bytes may fill in
                if k >= fixed.len() {
                    return None;
                }
                bytes[k] = (self.body[k] & known) | (fixed[k] & !known);
            } else {
                bytes[k] = self.body[k];
            }
        }
        bytes[BEACON_LEN - 4..].copy_from_slice(&self.tag.to_be_bytes());
        Some(BeaconCandidate { base: self.base, bytes, tag_mask: self.tag_mask })
    }
    /// The merged body and the verified tag bits start over.
    fn forget(&mut self) {
        self.body_known = [0; BEACON_LEN - 4];
        self.credit = 0;
    }
    /// Check a window's arrived tag bits against the tag `key` makes for its body and period.
    /// True once [`BEACON_TAG_BITS`] have verified for this body; a wrong bit (a corrupted
    /// control bit, or a body merged wrong) starts the merge over.
    pub fn verify(&mut self, c: &BeaconCandidate, key: &StreamKey) -> bool {
        let want = u32::from_be_bytes(key.tag32(c.base, &c.bytes[..BEACON_LEN - 4]));
        let t = BEACON_LEN - 4;
        let got = u32::from_be_bytes([c.bytes[t], c.bytes[t + 1], c.bytes[t + 2], c.bytes[t + 3]]);
        if (want ^ got) & c.tag_mask != 0 {
            self.forget();
            return false;
        }
        self.credit = self.credit.saturating_add(c.tag_mask.count_ones());
        self.credit >= BEACON_TAG_BITS
    }
}

impl Default for BeaconBits {
    fn default() -> Self {
        Self::new()
    }
}

/// Tag bits a labels block assembled across windows must have verified before it stands: as
/// many as one whole window's tag (a labels window carries a 16-bit tag).
pub const LABELS_TAG_BITS: u32 = 16;
const LABELS_BODY_MAX: usize = MAX_LEN - 2;

/// One window's worth of the in-band labels from [`LabelsBits`]: as [`BeaconCandidate`], the
/// body merged over the windows since it last changed and this window's tag bits that arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LabelsCandidate {
    /// The period the window is tagged for.
    pub base: u32,
    /// The block, [`labels_len`] of the names bytes (the tag bits that did not arrive are zero).
    pub bytes: [u8; MAX_LEN],
    pub tag_mask: u16,
}

/// Reassembles the in-band labels across windows (2026-10-18), as [`BeaconBits`] does the
/// beacon.  A [`BitAssembler`] needs every period of one window (a 2-mix window is 160 bits, an
/// 8-mix one 464), and since each radio's windows hold only its own bits a
/// pack losing 1 % of each radio's periods at random came whole on one radio in 4 of 14 windows.
/// The body (magic to the last id) is the same in every window until the rack changes a name or
/// a placement, and only the tag depends on the window's period, so the body is merged from the
/// windows' received bits: a bit that disagrees with the one held means the labels changed, and
/// the merge starts over from the window's own bits (never resolved, never voted); the magic and
/// version fill in from the format where no window brought them; no received bit is ever
/// overwritten by an earlier one.  Each window's arrived tag bits are checked once against the
/// tag for its own period, and a wrong bit discards the merge.  The
/// labels stand once [`LABELS_TAG_BITS`] tag bits have verified for this body, so a forgery is
/// still a 2^-16 guess, as a whole window's; a whole clean window stands at its last bit as
/// before.  One per radio, fed only that radio's bits: never a bit from the other radio.
#[derive(Clone, Copy, Debug)]
pub struct LabelsBits {
    schedule: BitSchedule,
    /// Names the block carries ([`Control::label_names`]): from the layout, never from a labels
    /// window.
    names: usize,
    body: [u8; LABELS_BODY_MAX],
    body_known: [u8; LABELS_BODY_MAX],
    /// The body bits the window being received brought.
    win_known: [u8; LABELS_BODY_MAX],
    /// The window being received, its tag bits and which arrived.
    base: u32,
    tag: u16,
    tag_mask: u16,
    /// The window's tag bits have been handed out (its last bit came, or a later window began).
    done: bool,
    /// Tag bits verified for this body (under the key in use, [`Self::rekeyed`]).
    credit: u32,
    /// The period last fed (another copy of it is ignored, as in [`BitAssembler`]).
    last: u32,
}

impl LabelsBits {
    /// The assembler for the labels of `names` mixes ([`Control::labels_bits`]).
    pub const fn new(names: usize) -> Self {
        LabelsBits {
            schedule: labels_bits(names),
            names,
            body: [0; LABELS_BODY_MAX],
            body_known: [0; LABELS_BODY_MAX],
            win_known: [0; LABELS_BODY_MAX],
            base: u32::MAX,
            tag: 0,
            tag_mask: 0,
            done: true,
            credit: 0,
            last: u32::MAX,
        }
    }
    const fn body_bits(&self) -> u32 {
        self.schedule.len_bits - 16
    }
    /// Feed `period`'s control bit.  Returns a window to verify ([`Self::verify`]) when its last
    /// bit arrives, or when a later window's first bit shows it is over, once the body is whole
    /// and some of the window's tag bits came.
    pub fn push(&mut self, period: u32, bit: bool) -> Option<LabelsCandidate> {
        let i = self.schedule.bit(period)?;
        if period == self.last {
            return None;
        }
        self.last = period;
        let base = self.schedule.base(period);
        let mut out = None;
        if base != self.base {
            if !self.done {
                out = self.candidate();
            }
            self.base = base;
            self.tag = 0;
            self.tag_mask = 0;
            self.win_known = [0; LABELS_BODY_MAX];
            self.done = false;
        }
        if i < self.body_bits() {
            let (byte, m) = ((i / 8) as usize, 0x80u8 >> (i % 8));
            if self.body_known[byte] & m != 0 && (self.body[byte] & m != 0) != bit {
                // other labels: keep only what this window brought
                self.body_known = self.win_known;
                self.credit = 0;
            }
            self.body_known[byte] |= m;
            self.win_known[byte] |= m;
            if bit {
                self.body[byte] |= m;
            } else {
                self.body[byte] &= !m;
            }
        } else {
            let m = 0x8000u16 >> (i - self.body_bits());
            self.tag_mask |= m;
            if bit {
                self.tag |= m;
            }
        }
        if i + 1 == self.schedule.len_bits && !self.done {
            self.done = true;
            out = self.candidate();
        }
        out
    }
    fn candidate(&self) -> Option<LabelsCandidate> {
        if self.tag_mask == 0 {
            return None;
        }
        let blen = labels_len(self.names) - 2;
        let mut bytes = [0u8; MAX_LEN];
        let fixed = [LABELS_MAGIC, LABELS_VERSION];
        for k in 0..blen {
            let known = self.body_known[k];
            if known != 0xFF {
                // only the format's own bytes may fill in
                if k >= fixed.len() {
                    return None;
                }
                bytes[k] = (self.body[k] & known) | (fixed[k] & !known);
            } else {
                bytes[k] = self.body[k];
            }
        }
        bytes[blen..blen + 2].copy_from_slice(&self.tag.to_be_bytes());
        Some(LabelsCandidate { base: self.base, bytes, tag_mask: self.tag_mask })
    }
    /// The merged body and the verified tag bits start over.
    fn forget(&mut self) {
        self.body_known = [0; LABELS_BODY_MAX];
        self.credit = 0;
    }
    /// Another key is in use: the tag bits verified under the old one no longer count (the body
    /// bits, as received, stay).
    pub fn rekeyed(&mut self) {
        self.credit = 0;
    }
    /// Check a window's arrived tag bits against the tag `key` makes for its body and period.
    /// The labels once [`LABELS_TAG_BITS`] have verified for this body; a wrong bit (a
    /// corrupted control bit, or a body merged wrong) discards the merge.  A body of another
    /// format is not checked (as [`Labels::decode`]).
    pub fn verify(&mut self, c: &LabelsCandidate, key: &StreamKey) -> Option<Labels> {
        let len = labels_len(self.names);
        if c.bytes[0] != LABELS_MAGIC || c.bytes[1] != LABELS_VERSION {
            return None;
        }
        let want = u16::from_be_bytes(key.tag16(c.base, &c.bytes[..len - 2]));
        let got = u16::from_be_bytes([c.bytes[len - 2], c.bytes[len - 1]]);
        if (want ^ got) & c.tag_mask != 0 {
            self.forget();
            return None;
        }
        self.credit = self.credit.saturating_add(c.tag_mask.count_ones());
        (self.credit >= LABELS_TAG_BITS).then(|| Labels::from_body(self.names, &c.bytes))
    }
}

/// Tag bits a follow payload assembled across windows must have verified before it stands: as
/// many as one whole window's tag.
pub const FOLLOW_TAG_BITS: u32 = 32;

/// One follow window's worth from [`FollowBits`]: the body merged over the windows since it last
/// changed, and this window's tag bits that arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FollowCandidate {
    /// The period the window is tagged for.
    pub base: u32,
    /// The window ([`FOLLOW_WINDOW_BITS`]; the tag bits that did not arrive are zero).
    pub bytes: [u8; MIX_MOVE_LEN],
    pub tag_mask: u32,
}

/// Reassembles the in-band follow window across windows (2026-10-18), as [`LabelsBits`] does the
/// labels.  A [`BitAssembler`] needs all 104 periods of one window on one radio, and the rack
/// sends three or four windows in its hold (`FOLLOW_HOLD`), so a pack losing 1 % of each radio's
/// periods at random missed every copy of a move about one time in 13 (`sim_follow`, seed 2 of
/// the sweep), and at 3 % about three times in four.  The body (magic to fingerprint, and a
/// retune's zero last byte) is the same in every window of one hold and only the tag depends on
/// the window's period, so the body is merged from the windows' received bits: a bit that
/// disagrees with the one held, or a window of the other kind, means another payload and the
/// merge starts over from that window's own bits (never resolved, never voted); a window of
/// neither kind (the zero bits outside a hold) discards it; no received bit is ever overwritten
/// by an earlier one.  Where the tag sits (a retune's head is a byte shorter than a move's) comes
/// from the window's own received magic bits only, never from an earlier window;
/// a window whose received magic bits fit both kinds adds nothing.  The magic and
/// version fill in from the format where no window brought them.  Each window's arrived tag bits
/// are checked once against the tag for its own period, and a wrong bit discards the merge.
/// The payload stands once [`FOLLOW_TAG_BITS`] tag bits have verified for this body,
/// so a forgery is still a 2^-32 guess, as a whole window's; a whole clean window stands at its
/// last bit as before.  One per radio, fed only that radio's bits: never a bit from the other
/// radio.
#[derive(Clone, Copy, Debug)]
pub struct FollowBits {
    /// The merged body (the tag's bytes unused) and which of its bits are known.
    body: [u8; MIX_MOVE_LEN],
    body_known: [u8; MIX_MOVE_LEN],
    /// The held body's head length (2 a retune, 3 a move; 0 nothing held).
    head: usize,
    /// The window being received and which of its bits arrived.
    base: u32,
    win: [u8; MIX_MOVE_LEN],
    win_mask: [u8; MIX_MOVE_LEN],
    /// The window has been handed out (its last bit came, or a later window began).
    done: bool,
    /// Tag bits verified for this body (under the key in use, [`Self::rekeyed`]).
    credit: u32,
    /// The period last fed (another copy of it is ignored, as in [`BitAssembler`]).
    last: u32,
}

impl FollowBits {
    pub const fn new() -> Self {
        FollowBits {
            body: [0; MIX_MOVE_LEN],
            body_known: [0; MIX_MOVE_LEN],
            head: 0,
            base: u32::MAX,
            win: [0; MIX_MOVE_LEN],
            win_mask: [0; MIX_MOVE_LEN],
            done: true,
            credit: 0,
            last: u32::MAX,
        }
    }
    /// Feed `period`'s control bit.  Returns a window to verify ([`Self::verify`]) when its last
    /// bit arrives, or when a later window's first bit shows it is over, once the body is whole
    /// and some of the window's tag bits came.
    pub fn push(&mut self, period: u32, bit: bool) -> Option<FollowCandidate> {
        let i = FOLLOW_BITS.bit(period)?;
        if period == self.last {
            return None;
        }
        self.last = period;
        let base = FOLLOW_BITS.base(period);
        let mut out = None;
        if base != self.base {
            if !self.done {
                out = self.close();
            }
            self.base = base;
            self.win = [0; MIX_MOVE_LEN];
            self.win_mask = [0; MIX_MOVE_LEN];
            self.done = false;
        }
        let (byte, m) = ((i / 8) as usize, 0x80u8 >> (i % 8));
        self.win_mask[byte] |= m;
        if bit {
            self.win[byte] |= m;
        }
        if i + 1 == FOLLOW_BITS.len_bits && !self.done {
            out = self.close();
        }
        out
    }
    /// The window is over: merge its body bits and hand it out with its tag bits.
    fn close(&mut self) -> Option<FollowCandidate> {
        self.done = true;
        // the kind from this window's own magic bits (the two magics differ in their last two)
        let fits = |magic: u8| (magic ^ self.win[0]) & self.win_mask[0] == 0;
        let head = match (fits(RETUNE_MAGIC), fits(MIX_MOVE_MAGIC)) {
            (true, false) => 2,
            (false, true) => 3,
            // too few magic bits to tell: nothing of this window is used
            (true, true) => return None,
            // not a follow payload (zero bits outside a hold)
            (false, false) => {
                self.forget();
                return None;
            }
        };
        let tag = head + 6;
        let is_body = |k: usize| k < tag || k >= tag + 4;
        let differs = head != self.head
            || (0..MIX_MOVE_LEN).any(|k| is_body(k) && self.body_known[k] & self.win_mask[k] & (self.body[k] ^ self.win[k]) != 0);
        if differs {
            // another payload: keep only what this window brought
            self.body_known = [0; MIX_MOVE_LEN];
            self.credit = 0;
            self.head = head;
        }
        let mut bytes = [0u8; MIX_MOVE_LEN];
        let fixed = [if head == 2 { RETUNE_MAGIC } else { MIX_MOVE_MAGIC }, FOLLOW_VERSION];
        let mut whole = true;
        for k in (0..MIX_MOVE_LEN).filter(|&k| is_body(k)) {
            let m = self.win_mask[k];
            self.body[k] = (self.body[k] & !m) | (self.win[k] & m);
            self.body_known[k] |= m;
            let known = self.body_known[k];
            if known == 0xFF {
                bytes[k] = self.body[k];
            } else if k < fixed.len() {
                // only the format's own bytes may fill in
                bytes[k] = (self.body[k] & known) | (fixed[k] & !known);
            } else {
                whole = false;
            }
        }
        let tag_mask = u32::from_be_bytes([self.win_mask[tag], self.win_mask[tag + 1], self.win_mask[tag + 2], self.win_mask[tag + 3]]);
        if !whole || tag_mask == 0 {
            return None;
        }
        bytes[tag..tag + 4].copy_from_slice(&self.win[tag..tag + 4]);
        Some(FollowCandidate { base: self.base, bytes, tag_mask })
    }
    /// The merged body and the verified tag bits start over.
    fn forget(&mut self) {
        self.body_known = [0; MIX_MOVE_LEN];
        self.head = 0;
        self.credit = 0;
    }
    /// Another key is in use: the tag bits verified under the old one no longer count (the body
    /// bits, as received, stay).
    pub fn rekeyed(&mut self) {
        self.credit = 0;
    }
    /// Check a window's arrived tag bits against the tag `key` makes for its body and period.
    /// The payload once [`FOLLOW_TAG_BITS`] have verified for this body; a wrong bit (a
    /// corrupted control bit, or a body merged wrong) discards the merge.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
    pub fn verify(&mut self, c: &FollowCandidate, key: &StreamKey) -> Option<Announcement> {
        let len = Announcement::head(&c.bytes)? + 6 + 4;
        let want = u32::from_be_bytes(key.tag32(c.base, &c.bytes[..len - 4]));
        let got = u32::from_be_bytes([c.bytes[len - 4], c.bytes[len - 3], c.bytes[len - 2], c.bytes[len - 1]]);
        if (want ^ got) & c.tag_mask != 0 {
            self.forget();
            return None;
        }
        self.credit = self.credit.saturating_add(c.tag_mask.count_ones());
        if self.credit < FOLLOW_TAG_BITS {
            return None;
        }
        Announcement::from_body(&c.bytes)
    }
}

impl Default for FollowBits {
    fn default() -> Self {
        Self::new()
    }
}

/// The bit `i` (MSB first) of a payload.
pub const fn payload_bit(bytes: &[u8], i: u32) -> bool {
    (bytes[(i / 8) as usize] >> (7 - i % 8)) & 1 != 0
}

/// Reassembles the chunks of one control payload.
#[derive(Clone, Copy, Debug)]
pub struct Assembler {
    schedule: Schedule,
    base: u32,
    have: u32,
    bytes: [u8; MAX_LEN],
}

impl Assembler {
    pub const fn new(schedule: Schedule) -> Self {
        Assembler {
            schedule,
            base: 0,
            have: 0,
            bytes: [0; MAX_LEN],
        }
    }
    /// Feed the block received for `period`.  Returns the complete payload
    /// and its tag period once every chunk has arrived.
    pub fn push(&mut self, period: u32, bytes: &[u8]) -> Option<(u32, [u8; MAX_LEN])> {
        let i = self.schedule.chunk(period)?;
        let base = self.schedule.base(period);
        if base != self.base {
            self.base = base;
            self.have = 0;
        }
        let r = self.schedule.slice(i);
        let n = r.len().min(bytes.len());
        self.bytes[r.start..r.start + n].copy_from_slice(&bytes[..n]);
        self.have |= 1 << i;
        if self.have == (1u32 << self.schedule.chunks) - 1 {
            self.have = 0;
            Some((base, self.bytes))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(seed: u8) -> [u8; KEY_LEN] {
        let mut k = [0u8; KEY_LEN];
        for (i, b) in k.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(13).wrapping_add(seed);
        }
        k
    }

    #[test]
    fn beacon_round_trip_and_verify() {
        let k = key(1);
        let mut b = Beacon::new(&k, 0xDEAD_BEEF, 0x0D03, 2, StreamKind::Aes128);
        let sk = StreamKey::new(&k, b.salt);
        let mut buf = [0u8; 64];
        assert_eq!(b.encode(&sk, 3000, &mut buf), BEACON_LEN);
        assert_eq!(BEACON_LEN, 18);
        assert_eq!(Beacon::parse(&buf).unwrap(), b);
        // the next profile rides too, under the same tag
        b.next = Some(0xA5C3);
        let mut buf3 = [0u8; 64];
        b.encode(&sk, 3000, &mut buf3);
        assert_eq!(Beacon::parse(&buf3).unwrap(), b);
        assert!(Beacon::verify(&buf3, &sk, 3000));
        buf3[13] ^= 1;
        assert!(!Beacon::verify(&buf3, &sk, 3000), "the next profile is under the tag");
        b.next = None;
        // a format-2 beacon is not read as this format
        let mut v2 = buf;
        v2[1] = 2;
        assert!(Beacon::parse(&v2).is_none());
        assert_eq!(Beacon::version(&v2), Some(2));
        {
            // the kind rides in the top two bits and the tag covers it
            let b2 = Beacon::new(&k, 0xDEAD_BEEF, 0x0D03, 2, StreamKind::Sha256);
            let sk2 = StreamKey::with_kind(StreamKind::Sha256, &k, b2.salt);
            let mut buf2 = [0u8; 64];
            b2.encode(&sk2, 3000, &mut buf2);
            assert_eq!(Beacon::parse(&buf2).unwrap().kind, StreamKind::Sha256);
            assert!(Beacon::verify(&buf2, &sk2, 3000));
            assert!(!Beacon::verify(&buf2, &sk, 3000), "wrong kind's key");
            buf2[9] |= 0xC0;
            assert!(Beacon::parse(&buf2).is_none(), "unknown kind");
        }
        assert!(Beacon::verify(&buf, &sk, 3000));
        assert!(!Beacon::verify(&buf, &sk, 6000), "replay");
        assert!(
            !Beacon::verify(&buf, &StreamKey::new(&key(2), b.salt), 3000),
            "wrong key"
        );
        assert!(
            !Beacon::verify(&buf, &StreamKey::new(&k, b.salt + 1), 3000),
            "wrong salt"
        );
        buf[5] ^= 1;
        assert!(!Beacon::verify(&buf, &sk, 3000), "bit hit");
        assert!(Beacon::parse(&[0u8; 11]).is_none());
    }

    #[test]
    fn labels_round_trip() {
        let k = key(4);
        let sk = StreamKey::new(&k, 1);
        let l = Labels::new(&["Vocals", "In-ear 2", "a very long name", "x"]);
        let mut buf = [0u8; 64];
        assert_eq!(l.encode(4, &sk, 1500, &mut buf), LABELS_LEN);
        assert_eq!(LABELS_LEN, 31);
        let d = Labels::decode(4, &buf, &sk, 1500).unwrap();
        assert_eq!(
            (d.label(0), d.label(1), d.label(2), d.label(3)),
            ("Vocals", "In-ear 2", "", "x"),
            "a name the rule refuses goes out as no name"
        );
        // the encoder takes names by the same rule as the API and the profile build
        let mut l = Labels::new(&[" Bass ", "Gitarr\u{e9}", "Drummer12", "Keys_L"]);
        assert_eq!((l.label(0), l.label(1), l.label(2), l.label(3)), ("Bass", "", "", ""));
        use osrf_link_mode::label::LabelError;
        assert_eq!(l.set(1, "Gtr"), Ok(()));
        assert_eq!(l.set(2, "Drummer12"), Err(LabelError::TooLong));
        assert_eq!(l.set(3, "\u{e9}"), Err(LabelError::BadChar));
        assert_eq!(l.set(3, "Keys_L"), Err(LabelError::BadChar));
        assert_eq!(l.set(0, ""), Ok(()), "blank: no name");
        assert_eq!((l.label(0), l.label(1), l.label(2), l.label(3)), ("", "Gtr", "", ""));
        // bytes outside the rule on air read as no name
        let mut raw = l;
        raw.labels[1] = [b'G', 0xC3, 0xA9, b' ', b' ', b' ', b' ', b' '];
        assert_eq!(raw.label(1), "");
        // on air each name is its six bytes of 6-bit codes: "Vocals" = V o c a l s ␣ ␣
        let v = osrf_link_mode::label::to_air(b"Vocals  ");
        assert_eq!(&buf[2..8], &v);
        assert_eq!(buf[1], 4, "labels format 4");
        // the ids after the names: 1, 2, 3, 4 by position (a profile's names), 6 bits each
        assert_eq!((d.id(0), d.id(1), d.id(2), d.id(3)), (1, 2, 3, 4));
        assert_eq!(&buf[26..29], &[0b000001_00, 0b0010_0000, 0b11_000100]);
        assert!(Labels::decode(4, &buf, &sk, 31500).is_none(), "replay");
        assert!(
            Labels::decode(4, &buf, &StreamKey::new(&key(5), 1), 1500).is_none(),
            "wrong key"
        );
        // formats 1 to 3 (no ids) are not read: an old rack's names (the pack shows `Mix N` and
        // plays the position it has)
        for old in [1, 2, 3] {
            let mut v = buf;
            v[1] = old;
            assert!(Labels::decode(4, &v, &sk, 1500).is_none());
        }
    }

    #[test]
    fn labels_round_trip_for_one_to_eight_mixes() {
        let k = key(6);
        let sk = StreamKey::new(&k, 3);
        let names = ["Vox", "Gtr", "Keys L", "Keys R", "Drummer1", "bass-DI", "Click", "Talk 078"];
        for n in 1..=MAX_LABELS {
            let rack = Labels::new(&names[..n]);
            let mut rack = rack;
            // ids in any order, the largest included, one position without a mix
            for p in 0..n {
                assert!(rack.set_id(p, [63, 5, 1, 40, 2, 17, 33, 9][p]));
            }
            if n > 2 {
                assert!(rack.set_id(2, NO_MIX_ID));
            }
            assert!(!rack.set_id(0, 64), "past MAX_MIX_ID");
            assert_eq!(rack.id(0), 63, "a refused id leaves the position's");
            let mut buf = [0u8; MAX_LEN];
            assert_eq!(rack.encode(n, &sk, 600, &mut buf), 4 + 6 * n + (6 * n).div_ceil(8));
            assert_eq!(labels_len(n), 4 + 6 * n + (6 * n).div_ceil(8));
            let got = Labels::decode(n, &buf, &sk, 600).unwrap();
            for m in 0..MAX_LABELS {
                assert_eq!(got.label(m), if m < n { names[m] } else { "" }, "{n} mixes, mix {m}");
                assert_eq!(got.id(m), if m < n { rack.id(m) } else { NO_MIX_ID }, "{n} mixes, mix {m}");
            }
            assert_eq!(got.position_of(63, n), Some(0));
            assert_eq!(got.position_of(NO_MIX_ID, n), None);
            assert_eq!(got.position_of(62, n), None);
            if n > 3 {
                assert_eq!(got.position_of(40, n), Some(3));
                assert_eq!(got.position_of(40, 3), None, "only the first n positions");
            }
            assert!(Labels::decode(n, &buf, &sk, 1200).is_none(), "replay");
            // read for another count (a pack still on the old layout): the tag fails
            if n > 1 {
                assert!(Labels::decode(n - 1, &buf, &sk, 600).is_none());
            }
            if n < MAX_LABELS {
                assert!(Labels::decode(n + 1, &buf, &sk, 600).is_none());
            }
        }
        assert_eq!(MAX_LEN, 58);
    }

    #[test]
    fn schedules_fit_every_block_size() {
        for bb in [11usize, 16, 38] {
            let c = Control::new(bb);
            // The beacon once a second in two consecutive periods, cut at the smallest block
            // whatever this plan's block is (rack and pack agree before the pack knows the plan).
            assert_eq!(c.beacon.chunks as usize, BEACON_LEN.div_ceil(BEACON_CHUNK_BYTES));
            assert_eq!(c.chunk(0), Some((Kind::Beacon, 0)));
            assert_eq!(c.chunk(3000), Some((Kind::Beacon, 0)));
            assert_eq!(c.chunk(1), Some((Kind::Beacon, 1)));
            assert_eq!(c.chunk(2), None);
            // Labels: 31 bytes → 3 chunks at 11, 2 at 16, 1 at 38, spread over 10 s from period 1500.
            assert_eq!(c.labels.chunks as usize, LABELS_LEN.div_ceil(bb));
            let k = key(9);
            let sk = StreamKey::new(&k, 2);
            let l = Labels::new(&["A", "B"]);
            let mut full = [0u8; 64];
            l.encode(CHUNKED_LABELS, &sk, 1500, &mut full);
            let mut asm = Assembler::new(c.labels);
            let mut got = None;
            for i in 0..c.labels.chunks {
                let p = 1500 + i * c.labels.spacing;
                assert_eq!(c.chunk(p), Some((Kind::Labels, i)));
                assert_eq!(c.chunk(p + 1), None);
                let r = c.labels.slice(i);
                let mut chunk = [0u8; 64];
                chunk[..r.len()].copy_from_slice(&full[r]);
                got = asm.push(p, &chunk[..bb]);
            }
            let (base, bytes) = got.expect("assembled");
            assert_eq!(base, 1500);
            assert_eq!(Labels::decode(CHUNKED_LABELS, &bytes, &sk, base).unwrap(), l);
            // Control periods per 10 s: 10 beacons (each in its chunks) + the label chunks.
            let n = (0..LABELS_INTERVAL).filter(|&p| c.is_control(p)).count() as u32;
            assert_eq!(n, 10 * c.beacon.chunks + c.labels.chunks);
        }
    }
}

#[cfg(test)]
mod beacon_bits_tests {
    extern crate std;
    use super::*;

    fn key() -> [u8; KEY_LEN] {
        core::array::from_fn(|i| (i as u8).wrapping_mul(29).wrapping_add(7))
    }

    /// Feed periods `from..to` of a rack's in-band beacon to `asm`, dropping the periods
    /// `lost` says; returns the period whose window first verified to a whole tag's worth.
    fn run(
        asm: &mut BeaconBits,
        b: &Beacon,
        sk: &StreamKey,
        from: u32,
        to: u32,
        lost: impl Fn(u32) -> bool,
    ) -> Option<u32> {
        let mut enc = [0u8; MAX_LEN];
        for p in from..to {
            if lost(p) {
                continue;
            }
            let Some((_, i)) = beacon_bit(p) else { continue };
            b.encode(sk, BEACON_BITS.base(p), &mut enc);
            if let Some(c) = asm.push(p, payload_bit(&enc, i)) {
                if Beacon::parse(&c.bytes) == Some(*b) && asm.verify(&c, sk) {
                    return Some(p);
                }
            }
        }
        None
    }

    #[test]
    fn a_whole_window_keys_at_its_last_bit() {
        let b = Beacon::new(&key(), 0x1234_5678, 0x0201, 0, StreamKind::Aes128);
        let sk = StreamKey::new(&key(), b.salt);
        let mut asm = BeaconBits::new();
        let last = BEACON_BITS.len_bits - 1;
        assert_eq!(run(&mut asm, &b, &sk, 6000, 9000, |_| false), Some(6000 + last));
        // started mid-window: the next window keys
        let mut asm = BeaconBits::new();
        assert_eq!(run(&mut asm, &b, &sk, 6050, 9000, |_| false), Some(6300 + last));
    }

    #[test]
    fn a_loss_in_every_window_still_keys() {
        let b = Beacon::new(&key(), 0x1234_5678, 0x0201, 0, StreamKind::Aes128);
        let sk = StreamKey::new(&key(), b.salt);
        // every 100th period: offsets 0 and 100 of every window.  Format 3's 112 body bits put
        // offset 100 in the body; without the turned bit order the same body bit would go
        // missing in every window and the pack would never key (format 2 lost a tag bit there).
        // Turned, window 20 (period 6000) loses payload bits 0 (the magic's, filled in) and 72,
        // window 21 bits 0 and 109: together they bring the whole body.
        let mut asm = BeaconBits::new();
        let got = run(&mut asm, &b, &sk, 6000, 12_000, |p| p % 100 == 0);
        assert!(got.is_some_and(|p| p < 6000 + 3 * 300), "{got:?}");
        // every 97th
        let mut asm = BeaconBits::new();
        assert!(run(&mut asm, &b, &sk, 6000, 6900, |p| p % 97 == 0).is_some());
        // 10 % of periods lost at random: ~11 a window (a whole window one time in 130 000)
        let mut asm = BeaconBits::new();
        let got = run(&mut asm, &b, &sk, 6000, 12_000, |p| (p.wrapping_mul(2_654_435_761) >> 24) % 10 == 0);
        assert!(got.is_some_and(|p| p < 6000 + 4 * 300), "{got:?}");
        // a loss whose period divides the window's 300 (every 10th, here: 15 bits a window)
        // took the same body bits from every window and never keyed until the bit order turned
        // (format 3); now each window loses other bits
        let mut asm = BeaconBits::new();
        let got = run(&mut asm, &b, &sk, 6000, 12_000, |p| p % 10 == 3);
        assert!(got.is_some_and(|p| p < 6000 + 6 * 300), "{got:?}");
    }

    #[test]
    fn a_wrong_bit_or_another_rack_starts_over() {
        let b = Beacon::new(&key(), 0x1234_5678, 0x0201, 0, StreamKind::Aes128);
        let sk = StreamKey::new(&key(), b.salt);
        // a flipped tag bit: that window fails and the merge starts over
        let mut asm = BeaconBits::new();
        let mut enc = [0u8; MAX_LEN];
        let mut verdicts = std::vec::Vec::new();
        for p in 6000..6900u32 {
            let Some((_, i)) = beacon_bit(p) else { continue };
            b.encode(&sk, BEACON_BITS.base(p), &mut enc);
            let bit = payload_bit(&enc, i) ^ (p == 6090);
            if let Some(c) = asm.push(p, bit) {
                verdicts.push(asm.verify(&c, &sk));
            }
        }
        assert_eq!(verdicts, [false, true, true]);
        // half of each window's tag lost: two windows' halves make a whole tag's worth
        let mut asm = BeaconBits::new();
        let half = |p: u32| beacon_bit(p).is_some_and(|(_, i)| i >= BEACON_BITS.len_bits - 16);
        let got = run(&mut asm, &b, &sk, 6000, 9000, half);
        // (a window that misses its last bit is handed out at the next window's first)
        assert!(got.is_some_and(|p| p >= 6300 && p < 6900), "16 tag bits a window: the second window keys ({got:?})");
        // the rack restarts with another salt: the old body's tag bits do not count for it
        let b2 = Beacon::new(&key(), 0x0BAD_F00D, 0x0201, 0, StreamKind::Aes128);
        let sk2 = StreamKey::new(&key(), b2.salt);
        let mut asm = BeaconBits::new();
        assert_eq!(run(&mut asm, &b, &sk, 6000, 6300, half), None);
        // 16 bits of the old rack's verified; they do not count for the new rack's body: it takes
        // two half windows of its own
        let got = run(&mut asm, &b2, &sk2, 6300, 9000, half);
        assert!(got.is_some_and(|p| p >= 6600), "{got:?}");
        // a forged tag never stands, however many windows
        let mut asm = BeaconBits::new();
        for p in 6000..36_000u32 {
            let Some((_, i)) = beacon_bit(p) else { continue };
            b.encode(&sk, BEACON_BITS.base(p), &mut enc);
            enc[BEACON_LEN - 1] ^= 1;
            if let Some(c) = asm.push(p, payload_bit(&enc, i)) {
                assert!(!asm.verify(&c, &sk));
            }
        }
        // two radios: the second copy of a period is ignored, as in BitAssembler
        let mut asm = BeaconBits::new();
        let mut got = None;
        for p in 6000..6300u32 {
            let Some((_, i)) = beacon_bit(p) else { continue };
            b.encode(&sk, BEACON_BITS.base(p), &mut enc);
            let bit = payload_bit(&enc, i);
            for copy in [bit, !bit] {
                if let Some(c) = asm.push(p, copy) {
                    got = got.or(asm.verify(&c, &sk).then_some(p));
                }
            }
        }
        assert_eq!(got, Some(6000 + BEACON_BITS.len_bits - 1));
    }
}

#[cfg(test)]
mod follow_tests {
    extern crate std;
    use super::*;

    fn key() -> [u8; KEY_LEN] {
        core::array::from_fn(|i| (i as u8).wrapping_mul(17).wrapping_add(3))
    }

    #[test]
    fn announcements_round_trip_and_carry_nothing_else() {
        let k = key();
        let sk = StreamKey::new(&k, 0x5151);
        let fp = key_fingerprint(&k);
        for a in [
            Announcement::Retune { khz: 471_552, fingerprint: fp },
            Announcement::MixMove { id: 1, khz: 518_000, fingerprint: fp },
            Announcement::MixMove { id: MAX_MIX_ID, khz: FOLLOW_MAX_KHZ, fingerprint: fp },
        ] {
            let mut buf = [0xEEu8; MAX_LEN];
            let len = a.encode(&sk, 3600 + 900, &mut buf);
            assert_eq!(len, if matches!(a, Announcement::Retune { .. }) { RETUNE_LEN } else { MIX_MOVE_LEN });
            // the window is always 13 bytes: a retune's last byte is zero, nothing else
            assert!(buf[len..MIX_MOVE_LEN].iter().all(|&b| b == 0));
            assert_eq!(Announcement::decode(&buf, &sk, 4500), Some(a));
            assert_eq!(Announcement::decode(&buf, &sk, 4500 + 3600), None, "replay in a later window");
            assert_eq!(Announcement::decode(&buf, &StreamKey::new(&k, 0x5152), 4500), None, "another transmitter's salt");
            for bit in 0..len * 8 {
                let mut b = buf;
                b[bit / 8] ^= 0x80 >> (bit % 8);
                assert_eq!(Announcement::decode(&b, &sk, 4500), None, "bit {bit} is under the tag");
            }
        }
        // a window of zero bits (nothing announced) is no payload
        assert_eq!(Announcement::decode(&[0u8; MAX_LEN], &sk, 4500), None);
        assert!(!Announcement::MixMove { id: NO_MIX_ID, khz: 518_000, fingerprint: fp }.valid());
        assert!(!Announcement::Retune { khz: 0, fingerprint: fp }.valid());
        assert!(!Announcement::Retune { khz: FOLLOW_MAX_KHZ + 1, fingerprint: fp }.valid());
        // byte layout: magic, version, (id << 2), kHz, fingerprint, tag
        let mut buf = [0u8; MAX_LEN];
        Announcement::MixMove { id: 5, khz: 0x07_E9F0, fingerprint: 0xABCDEF }.encode(&sk, 0, &mut buf);
        assert_eq!(&buf[..9], &[MIX_MOVE_MAGIC, 1, 5 << 2, 0x07, 0xE9, 0xF0, 0xAB, 0xCD, 0xEF]);
        Announcement::Retune { khz: 0x07_E9F0, fingerprint: 0xABCDEF }.encode(&sk, 0, &mut buf);
        assert_eq!(&buf[..8], &[RETUNE_MAGIC, 1, 0x07, 0xE9, 0xF0, 0xAB, 0xCD, 0xEF]);
    }

    #[test]
    fn the_follow_window_leaves_beacon_and_labels_alone() {
        for n in 1..=MAX_LABELS {
            let c = Control::in_band(38).with_mixes(n);
            let mut seen = std::vec::Vec::new();
            for p in 0..2 * 3600u32 {
                if let Some(i) = c.follow_bit(p) {
                    assert!(c.bit(p).is_none() && BEACON_BITS.bit(p).is_none() && c.labels_bits().bit(p).is_none());
                    seen.push((p, i));
                }
            }
            // one whole window every 1.2 s, in order, right after cycle 3's beacon window
            let want: std::vec::Vec<(u32, u32)> =
                (0..2u32).flat_map(|w| (0..FOLLOW_WINDOW_BITS).map(move |i| (w * 3600 + 900 + 144 + i, i))).collect();
            assert_eq!(seen, want, "{n} mixes");
        }
        assert_eq!(Control::new(38).follow_bit(900 + 144), None, "in band only");
    }
}

#[cfg(test)]
mod labels_bits_tests {
    extern crate std;
    use super::*;

    fn key() -> [u8; KEY_LEN] {
        core::array::from_fn(|i| (i as u8).wrapping_mul(31).wrapping_add(3))
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f64 {
            // SplitMix64
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    /// The rack's labels bit for `period` (`l` encoded for the period's window), if it carries one.
    fn air_bit(l: &Labels, n: usize, sk: &StreamKey, period: u32) -> Option<bool> {
        let s = labels_bits(n);
        let i = s.bit(period)?;
        let mut enc = [0u8; MAX_LEN];
        l.encode(n, sk, s.base(period), &mut enc);
        Some(payload_bit(&enc, i))
    }

    /// Feed `from..to`; `fate(p)` is `None` for a lost period, `Some(flip)` otherwise.  Returns
    /// every period at which labels stood, with them.
    fn run(
        asm: &mut LabelsBits,
        l: &Labels,
        n: usize,
        sk: &StreamKey,
        from: u32,
        to: u32,
        mut fate: impl FnMut(u32) -> Option<bool>,
    ) -> std::vec::Vec<(u32, Labels)> {
        let mut got = std::vec::Vec::new();
        for p in from..to {
            let Some(bit) = air_bit(l, n, sk, p) else { continue };
            let Some(flip) = fate(p) else { continue };
            if let Some(c) = asm.push(p, bit ^ flip) {
                if let Some(x) = asm.verify(&c, sk) {
                    got.push((p, x));
                }
            }
        }
        got
    }

    #[test]
    fn a_whole_window_stands_at_its_last_bit_and_matches_decode() {
        for n in 1..=MAX_LABELS {
            let l = Labels::new(&["VOX", "KEYS", "BASS", "DRUMS", "GTR", "SAX", "TPT", "CLICK"][..n]);
            let sk = StreamKey::new(&key(), 7);
            let s = labels_bits(n);
            let mut asm = LabelsBits::new(n);
            let got = run(&mut asm, &l, n, &sk, 0, s.interval, |_| Some(false));
            let mut enc = [0u8; MAX_LEN];
            l.encode(n, &sk, 0, &mut enc);
            let want = Labels::decode(n, &enc, &sk, 0).unwrap();
            let last = (0..s.interval).filter(|&p| s.bit(p) == Some(s.len_bits - 1)).next().unwrap();
            assert_eq!(got, std::vec![(last, want)], "{n} names");
        }
    }

    #[test]
    fn a_loss_in_every_window_still_stands() {
        // 2 mixes (one cycle a window): lose a different body bit in each of two windows and a
        // tag bit in a third; no window is whole, the merge stands
        let n = 2;
        let l = Labels::new(&["VOX", "KEYS"]);
        let sk = StreamKey::new(&key(), 9);
        let s = labels_bits(n);
        let at = |w: u32, i: u32| (w * s.interval..(w + 1) * s.interval).find(|&p| s.bit(p) == Some(i)).unwrap();
        let lost = [at(0, 20), at(1, 70), at(2, s.len_bits - 3)];
        let mut asm = LabelsBits::new(n);
        let got = run(&mut asm, &l, n, &sk, 0, 3 * s.interval, |p| (!lost.contains(&p)).then_some(false));
        // window 0 lacks bit 20 (no candidate); window 1 lacks bit 70 but window 0 brought it,
        // and its whole tag verifies: stands at window 1's last bit; window 2 lacks a tag bit
        // and stands on the credit already verified for this body
        assert_eq!(got.iter().map(|g| g.0).collect::<std::vec::Vec<_>>(), std::vec![at(1, s.len_bits - 1), at(2, s.len_bits - 1)]);
        assert!(got.iter().all(|g| g.1.label(1) == "KEYS"));
        // a BitAssembler (no merge) gets none of the three
        let mut b = BitAssembler::new(s);
        let mut whole = 0;
        for p in 0..3 * s.interval {
            if let (Some(bit), false) = (air_bit(&l, n, &sk, p), lost.contains(&p)) {
                whole += b.push(p, bit).is_some() as u32;
            }
        }
        assert_eq!(whole, 0);
    }

    #[test]
    fn a_wrong_bit_discards_the_merge_and_a_change_starts_over() {
        let n = 2;
        let s = labels_bits(n);
        let a = Labels::new(&["VOX", "KEYS"]);
        let mut b = a;
        b.set(1, "PIANO").unwrap();
        let sk = StreamKey::new(&key(), 11);
        let mut asm = LabelsBits::new(n);
        let first_tag = |w: u32| (w * s.interval..(w + 1) * s.interval).find(|&p| s.bit(p) == Some(s.len_bits - 16)).unwrap();
        // window 0: a flipped tag bit -> nothing, the merge gone
        let got = run(&mut asm, &a, n, &sk, 0, s.interval, |p| Some(p == first_tag(0)));
        assert!(got.is_empty());
        // window 1 clean: stands on its own bits
        let got = run(&mut asm, &a, n, &sk, s.interval, 2 * s.interval, |_| Some(false));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1, Labels::decode(n, &{ let mut e = [0u8; MAX_LEN]; a.encode(n, &sk, s.interval, &mut e); e }, &sk, s.interval).unwrap());
        // the rack renames: the next window's own bits disagree and the merge starts over; that
        // window is whole and the new names stand, never the old
        let got = run(&mut asm, &b, n, &sk, 2 * s.interval, 4 * s.interval, |_| Some(false));
        assert_eq!(got.len(), 2);
        assert!(got.iter().all(|g| g.1.label(1) == "PIANO"));
        // another key in use: the credit starts over (here a whole window earns it back)
        asm.rekeyed();
        let sk2 = StreamKey::new(&key(), 12);
        let w = 4 * s.interval;
        let got = run(&mut asm, &b, n, &sk2, w, w + s.interval, |p| (p != first_tag(4)).then_some(false));
        assert!(got.is_empty(), "15 tag bits under the new key are not enough");
    }

    /// Random loss and bit errors on one radio, the rack renaming every 40 windows: how many
    /// windows stand, how many labels stand that the rack never sent (must be none), and how
    /// many stand with the rack's previous labels after a rename (genuine, but stale).
    fn soak(n: usize, loss: f64, ber: f64, windows: u32, seed: u64) -> (u32, u32, u32, u32) {
        let s = labels_bits(n);
        let sk = StreamKey::new(&key(), 21);
        let mut rng = Rng(seed);
        let mut asm = LabelsBits::new(n);
        let names = ["VOX", "KEYS", "BASS", "DRUMS", "GTR", "SAX", "TPT", "CLICK"];
        let make = |v: u32| {
            let mut l = Labels::new(&names[..n]);
            l.set((v as usize) % n, &std::format!("V{v}")).unwrap();
            l
        };
        let (mut stood, mut forged, mut stale, mut whole) = (0, 0, 0, 0);
        let mut b = BitAssembler::new(s);
        for w in 0..windows {
            let cur = make(w / 40);
            for p in w * s.interval..(w + 1) * s.interval {
                let Some(bit) = air_bit(&cur, n, &sk, p) else { continue };
                if rng.next() < loss {
                    continue;
                }
                let bit = bit ^ (rng.next() < ber);
                if let Some((base, full)) = b.push(p, bit) {
                    whole += Labels::decode(n, &full, &sk, base).is_some() as u32;
                }
                if let Some(c) = asm.push(p, bit) {
                    if let Some(x) = asm.verify(&c, &sk) {
                        stood += 1;
                        // judged by the window the candidate is tagged for (a window whose last
                        // bit was lost is handed out at the next window's first bit)
                        let v = c.base / s.interval / 40;
                        let (cur, prev) = (make(v), make(v.saturating_sub(1)));
                        let strip = |l: Labels| (0..n).all(|m| l.label(m) == x.label(m) && l.id(m) == x.id(m));
                        if strip(cur) {
                        } else if v > 0 && strip(prev) {
                            stale += 1;
                        } else {
                            forged += 1;
                        }
                    }
                }
            }
        }
        (stood, forged, stale, whole)
    }

    #[test]
    fn random_loss_and_bit_errors_never_stand_as_labels_the_rack_did_not_send() {
        for &(n, loss, ber) in &[(2, 0.01, 0.0), (2, 0.03, 0.0), (8, 0.01, 0.0), (2, 0.01, 1e-2), (2, 0.0, 3e-2), (4, 0.02, 2e-2), (8, 0.0, 5e-2)] {
            let windows = 4000;
            let (stood, forged, stale, whole) = soak(n, loss, ber, windows, 0x1234 + n as u64);
            std::eprintln!(
                "labels merge: {n} names, loss {loss}, ber {ber}: {stood} of {windows} windows stand (whole windows alone: {whole}), {stale} stale, {forged} never sent"
            );
            assert_eq!(forged, 0);
            // (fixed seeds: none of these runs stands with the old names after a rename)
            assert_eq!(stale, 0);
            assert!(stood >= whole, "the merge stands at least where a whole window does");
        }
    }
}

#[cfg(test)]
mod follow_bits_tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn key() -> [u8; KEY_LEN] {
        core::array::from_fn(|i| (i as u8).wrapping_mul(17).wrapping_add(3))
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f64 {
            // SplitMix64
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    /// The rack's follow bit for `period` (`a` encoded for the period's window, or zero bits
    /// with nothing announced), if the period carries one.
    fn air_bit(a: Option<Announcement>, sk: &StreamKey, period: u32) -> Option<bool> {
        let i = FOLLOW_BITS.bit(period)?;
        let mut enc = [0u8; MAX_LEN];
        if let Some(a) = a {
            a.encode(sk, FOLLOW_BITS.base(period), &mut enc);
        }
        Some(payload_bit(&enc, i))
    }

    /// The period carrying bit `i` of window `w`.
    fn at(w: u32, i: u32) -> u32 {
        (w * FOLLOW_BITS.interval..(w + 1) * FOLLOW_BITS.interval).find(|&p| FOLLOW_BITS.bit(p) == Some(i)).unwrap()
    }

    /// Feed windows `from..to`; `fate(p)` is `None` for a lost period, `Some(flip)` otherwise.
    /// Returns every period at which a payload stood, with it.
    fn run(asm: &mut FollowBits, a: Option<Announcement>, sk: &StreamKey, from: u32, to: u32, mut fate: impl FnMut(u32) -> Option<bool>) -> Vec<(u32, Announcement)> {
        let mut got = Vec::new();
        for p in from * FOLLOW_BITS.interval..to * FOLLOW_BITS.interval {
            let Some(bit) = air_bit(a, sk, p) else { continue };
            let Some(flip) = fate(p) else { continue };
            if let Some(c) = asm.push(p, bit ^ flip) {
                if let Some(x) = asm.verify(&c, sk) {
                    got.push((p, x));
                }
            }
        }
        got
    }

    fn payloads() -> [Announcement; 2] {
        let fp = key_fingerprint(&key());
        [Announcement::Retune { khz: 471_552, fingerprint: fp }, Announcement::MixMove { id: 2, khz: 520_000, fingerprint: fp }]
    }

    #[test]
    fn a_whole_window_stands_at_its_last_bit_and_matches_decode() {
        let sk = StreamKey::new(&key(), 7);
        for a in payloads() {
            let mut asm = FollowBits::new();
            let got = run(&mut asm, Some(a), &sk, 0, 1, |_| Some(false));
            assert_eq!(got, std::vec![(at(0, FOLLOW_WINDOW_BITS - 1), a)]);
            let mut enc = [0u8; MAX_LEN];
            a.encode(&sk, FOLLOW_BITS.base(at(0, 0)), &mut enc);
            assert_eq!(Announcement::decode(&enc, &sk, FOLLOW_BITS.base(at(0, 0))), Some(a));
            // zero bits (nothing announced) never stand
            let mut asm = FollowBits::new();
            assert!(run(&mut asm, None, &sk, 0, 3, |_| Some(false)).is_empty());
        }
    }

    #[test]
    fn a_loss_in_every_window_still_stands() {
        let sk = StreamKey::new(&key(), 9);
        for a in payloads() {
            // a body bit lost in window 0, another in window 1, a tag bit in window 2: no window
            // whole, the merge stands at window 1's end and again at window 2's
            let tag = if matches!(a, Announcement::Retune { .. }) { 64 } else { 72 };
            let lost = [at(0, 20), at(1, 50), at(2, tag + 3)];
            let mut asm = FollowBits::new();
            let got = run(&mut asm, Some(a), &sk, 0, 3, |p| (!lost.contains(&p)).then_some(false));
            assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), std::vec![at(1, FOLLOW_WINDOW_BITS - 1), at(2, FOLLOW_WINDOW_BITS - 1)], "{a:?}");
            assert!(got.iter().all(|g| g.1 == a));
            // a BitAssembler (no merge) gets none of the three
            let mut b = BitAssembler::new(FOLLOW_BITS);
            let mut whole = 0;
            for p in 0..3 * FOLLOW_BITS.interval {
                if let (Some(bit), false) = (air_bit(Some(a), &sk, p), lost.contains(&p)) {
                    whole += b.push(p, bit).is_some_and(|(base, f)| Announcement::decode(&f, &sk, base).is_some()) as u32;
                }
            }
            assert_eq!(whole, 0);
            // the magic's last two bits lost in one window: its kind is unknown and nothing of
            // it is used (never the kind of an earlier window)
            let mut asm = FollowBits::new();
            let got = run(&mut asm, Some(a), &sk, 0, 1, |p| (p != at(0, 6) && p != at(0, 7)).then_some(false));
            assert!(got.is_empty());
        }
    }

    #[test]
    fn a_wrong_bit_discards_the_merge_and_another_payload_starts_over() {
        let sk = StreamKey::new(&key(), 11);
        let [r, m] = payloads();
        let mut asm = FollowBits::new();
        // window 0: a flipped tag bit -> nothing, the merge gone
        assert!(run(&mut asm, Some(m), &sk, 0, 1, |p| Some(p == at(0, 80))).is_empty());
        // window 1 lacks a body bit: nothing to merge it with, nothing stands
        assert!(run(&mut asm, Some(m), &sk, 1, 2, |p| (p != at(1, 30)).then_some(false)).is_empty());
        // window 2 clean: stands on its own bits
        assert_eq!(run(&mut asm, Some(m), &sk, 2, 3, |_| Some(false)).len(), 1);
        // a retune follows: its own bits fit the other kind, the merge starts over, it stands whole
        let got = run(&mut asm, Some(r), &sk, 3, 4, |_| Some(false));
        assert_eq!(got.iter().map(|g| g.1).collect::<Vec<_>>(), std::vec![r]);
        // another frequency for the same kind: the first disagreeing bit starts it over; with a
        // body bit of the new payload lost, never the old frequency
        let r2 = Announcement::Retune { khz: 486_912, fingerprint: key_fingerprint(&key()) };
        let got = run(&mut asm, Some(r2), &sk, 4, 5, |p| (p != at(4, 40)).then_some(false));
        assert!(got.is_empty(), "{got:?}");
        assert_eq!(run(&mut asm, Some(r2), &sk, 5, 6, |p| (p != at(5, 41)).then_some(false)).iter().map(|g| g.1).collect::<Vec<_>>(), std::vec![r2]);
        // zero bits between holds discard it
        assert!(run(&mut asm, None, &sk, 6, 7, |_| Some(false)).is_empty());
        assert!(run(&mut asm, Some(r2), &sk, 7, 8, |p| (p != at(7, 64)).then_some(false)).is_empty(), "31 tag bits, no credit held");
        // another key in use: the credit starts over
        let mut asm = FollowBits::new();
        assert_eq!(run(&mut asm, Some(m), &sk, 0, 1, |_| Some(false)).len(), 1);
        asm.rekeyed();
        assert!(run(&mut asm, Some(m), &sk, 1, 2, |p| (p != at(1, 72)).then_some(false)).is_empty(), "31 tag bits after a re-key are not enough");
    }

    /// Random loss and bit errors on one radio, the rack's payload changing every 12 windows
    /// (a hold of three windows, then nine of zero bits; retunes and moves to other frequencies
    /// in turn): how many payload windows stand, how many stand that the rack never sent in that
    /// window (must be none), and how many a whole window alone would give.
    fn soak(loss: f64, ber: f64, windows: u32, seed: u64) -> (u32, u32, u32, u32) {
        let sk = StreamKey::new(&key(), 21);
        let fp = key_fingerprint(&key());
        let mut rng = Rng(seed);
        let mut asm = FollowBits::new();
        let sent = |w: u32| -> Option<Announcement> {
            let v = w / 12;
            (w % 12 < 3).then(|| {
                let khz = 470_000 + 25 * (v % 1000);
                if v % 2 == 0 {
                    Announcement::Retune { khz, fingerprint: fp }
                } else {
                    Announcement::MixMove { id: 1 + (v % MAX_MIX_ID as u32) as u8, khz, fingerprint: fp }
                }
            })
        };
        let (mut stood, mut forged, mut whole, mut held) = (0, 0, 0, 0);
        let mut b = BitAssembler::new(FOLLOW_BITS);
        for w in 0..windows {
            held += sent(w).is_some() as u32;
            for p in w * FOLLOW_BITS.interval..(w + 1) * FOLLOW_BITS.interval {
                let Some(bit) = air_bit(sent(w), &sk, p) else { continue };
                if rng.next() < loss {
                    continue;
                }
                let bit = bit ^ (rng.next() < ber);
                if let Some((base, full)) = b.push(p, bit) {
                    whole += Announcement::decode(&full, &sk, base).is_some() as u32;
                }
                if let Some(c) = asm.push(p, bit) {
                    if let Some(x) = asm.verify(&c, &sk) {
                        stood += 1;
                        // judged by the window the candidate is tagged for
                        if sent(c.base / FOLLOW_BITS.interval) != Some(x) {
                            forged += 1;
                        }
                    }
                }
            }
        }
        (stood, forged, whole, held)
    }

    #[test]
    fn random_loss_and_bit_errors_never_stand_as_a_payload_the_rack_did_not_send() {
        for &(loss, ber) in &[(0.01, 0.0), (0.03, 0.0), (0.05, 0.0), (0.01, 1e-2), (0.0, 3e-2), (0.02, 2e-2), (0.0, 5e-2)] {
            let (stood, forged, whole, held) = soak(loss, ber, 12_000, 0x4321);
            std::eprintln!("follow merge: loss {loss}, ber {ber}: {stood} of {held} payload windows stand (whole windows alone: {whole}), {forged} not sent in that window");
            assert_eq!(forged, 0);
            assert!(stood >= whole, "the merge stands at least where a whole window does");
        }
    }
}
