// SPDX-License-Identifier: AGPL-3.0-or-later
//! Rack-wide settings: sparse stable IDs, versioned length-delimited fields.
//! Active format/count are independent: inactive mix definitions are never truncated.
use crate::mix_names as legacy;
use osrf_link_mode::{label, MAX_RACK_MIXES};

pub use legacy::Mix;
pub type Names = [Option<[u8; 8]>; MAX_RACK_MIXES];
pub type Mixes = [Option<Mix>; MAX_RACK_MIXES];
pub const BYTES: usize = 512;
pub const SECTOR: u32 = 4096;
// Separate sectors permit migration without erasing the previous schema's copy.
pub const REGION: u32 = 0x007C_2000;
pub const SLOTS_PER_SECTOR: u32 = SECTOR / BYTES as u32;
pub const SLOTS: u32 = 2 * SLOTS_PER_SECTOR;
const MAGIC: [u8; 4] = *b"RMC3";
const END: usize = BYTES - 4;
const NAME: u8 = 1;
const MIX: u8 = 2;

/// Unknown fields are retained verbatim through read/modify/write. If a record
/// exceeds this bound, it is preserved read-only rather than partially rewritten.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extras { bytes: [u8; 128], len: u8 }
impl Extras {
    pub const EMPTY: Self = Self { bytes: [0;128], len:0 };
    pub fn as_bytes(&self) -> &[u8] { &self.bytes[..self.len as usize] }
    pub fn push(&mut self, kind: u8, value: &[u8]) -> bool {
        let at = self.len as usize;
        if kind == 0 || kind == NAME || kind == MIX || value.len() > 255 || at+2+value.len() > self.bytes.len() { return false; }
        self.bytes[at] = kind; self.bytes[at+1] = value.len() as u8;
        self.bytes[at+2..at+2+value.len()].copy_from_slice(value);
        self.len = (at+2+value.len()) as u8; true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record { pub seq: u32, pub names: Names, pub mixes: Mixes, pub extras: Extras }
impl Record {
    pub const fn empty(seq: u32) -> Self {
        Self { seq, names:[None;MAX_RACK_MIXES], mixes:[None;MAX_RACK_MIXES], extras:Extras::EMPTY }
    }
    pub fn from_legacy(r: legacy::Record) -> Self {
        let mut out = Self::empty(r.seq);
        out.names[..8].copy_from_slice(&r.names); out.mixes[..8].copy_from_slice(&r.mixes); out
    }
    #[cfg_attr(feature="cold-ocram", link_section=".osrf_cold.rack_encode")]
    #[inline(never)]
    pub fn encode(self) -> Option<[u8; BYTES]> {
        let mut b = [0;BYTES]; let mut at = 16;
        b[..4].copy_from_slice(&MAGIC); b[4..8].copy_from_slice(&3u32.to_le_bytes());
        b[8..12].copy_from_slice(&self.seq.to_le_bytes());
        for id in 0..MAX_RACK_MIXES {
            if let Some(name) = self.names[id] {
                if label::pad(core::str::from_utf8(&name).ok()?).ok()? != name { return None; }
                b[at] = NAME; b[at+1] = 9; b[at+2] = id as u8;
                b[at+3..at+11].copy_from_slice(&name); at += 11;
            }
            if let Some(m) = self.mixes[id] {
                if !valid(m) { return None; }
                b[at] = MIX; b[at+1] = 6; b[at+2] = id as u8;
                b[at+3] = m.left; b[at+4] = m.right;
                b[at+5..at+7].copy_from_slice(&m.gain.to_le_bytes()); b[at+7] = m.mute as u8; at += 8;
            }
        }
        let extra = self.extras.as_bytes();
        if at+extra.len() > END { return None; }
        b[at..at+extra.len()].copy_from_slice(extra); at += extra.len();
        b[12..14].copy_from_slice(&((at-16) as u16).to_le_bytes());
        let c = crc32(&b[..END]); b[END..].copy_from_slice(&c.to_le_bytes()); Some(b)
    }
    #[cfg_attr(feature="cold-ocram", link_section=".osrf_cold.rack_decode")]
    #[inline(never)]
    pub fn decode(b: &[u8;BYTES]) -> Option<Self> {
        if !checked(b) || b[4..8] != 3u32.to_le_bytes() || b[14..16] != [0;2] { return None; }
        let end = 16 + u16::from_le_bytes([b[12],b[13]]) as usize;
        if end > END || b[end..END].iter().any(|&v|v!=0) { return None; }
        let mut out = Self::empty(u32::from_le_bytes(b[8..12].try_into().ok()?));
        let mut at = 16;
        while at < end {
            if at+2 > end { return None; }
            let kind = b[at]; let len = b[at+1] as usize; at += 2;
            if at+len > end { return None; }
            let v = &b[at..at+len]; at += len;
            match kind {
                NAME if len == 9 => {
                    let id = v[0] as usize;
                    if id >= MAX_RACK_MIXES || out.names[id].is_some() { return None; }
                    let name: [u8;8] = v[1..].try_into().ok()?;
                    if label::pad(core::str::from_utf8(&name).ok()?).ok()? != name { return None; }
                    out.names[id] = Some(name);
                },
                MIX if len == 6 => {
                    let id = v[0] as usize;
                    if id >= MAX_RACK_MIXES || out.mixes[id].is_some() || v[5]>1 { return None; }
                    let m = Mix {left:v[1], right:v[2], gain:i16::from_le_bytes([v[3],v[4]]), mute:v[5]!=0};
                    if !valid(m) { return None; } out.mixes[id] = Some(m);
                },
                NAME | MIX => return None,
                _ => if !out.extras.push(kind,v) { return None; },
            }
        }
        Some(out)
    }
}
fn valid(m: Mix) -> bool {
    (m.left<32 || m.left==255) && (m.right<32 || m.right==255) && (-900..=100).contains(&m.gain)
}
fn checked(b: &[u8;BYTES]) -> bool { b[..4]==MAGIC && b[END..]==crc32(&b[..END]).to_le_bytes() }
/// Unknown schema, out-of-bound unknown fields or malformed but checksummed data:
/// retain without erasing instead of rewriting an incomplete interpretation.
pub fn unsupported(b: &[u8;BYTES]) -> bool { checked(b) && Record::decode(b).is_none() }
pub fn foreign_data(b: &[u8;BYTES]) -> bool {
    if b == &[255;BYTES] { return false; }
    let mut tail=false;
    for (got, expected) in b[..4].iter().zip(MAGIC) {
        if *got==255 {tail=true;} else if tail || *got!=expected {return true;}
    }
    false
}
pub fn scan(newest: &mut Option<(u32,Record)>, slot:u32, bytes:&[u8;BYTES]) {
    if let Some(r)=Record::decode(bytes) {
        if newest.is_none_or(|(_,n)|legacy::newer(r.seq,n.seq)) {*newest=Some((slot,r));}
    }
}
pub fn may_erase(slot:u32, newest:Option<u32>) -> bool {
    slot % SLOTS_PER_SECTOR==0 && newest.is_none_or(|n|n/SLOTS_PER_SECTOR!=slot/SLOTS_PER_SECTOR)
}
fn crc32(b:&[u8]) -> u32 {
    let mut c=!0u32;
    for &v in b { c^=v as u32; for _ in 0..8 {c=(c>>1)^(0xEDB8_8320 & 0u32.wrapping_sub(c&1));} } !c
}

#[cfg(test)]
mod tests {
    use super::*;
    fn full() -> Record {
        let mut r=Record::empty(u32::MAX);
        for id in 0..MAX_RACK_MIXES {
            r.names[id]=Some(*b"Mix name");
            r.mixes[id]=Some(Mix {left:id as u8,right:255,gain:-(id as i16)*5,mute:id%2==0});
        }
        assert!(r.extras.push(90,&[1,2,3,4])); r
    }
    #[test]
    fn every_count_one_to_sixteen_preserves_inactive_ids_and_unknown_fields() {
        let r=full();
        for count in 1..=MAX_RACK_MIXES {
            let mut loaded=Record::decode(&r.encode().unwrap()).unwrap();
            loaded.mixes[count-1].as_mut().unwrap().gain=-120;
            let round=Record::decode(&loaded.encode().unwrap()).unwrap();
            assert_eq!(round,loaded);
            for id in count..MAX_RACK_MIXES {assert_eq!(round.mixes[id],r.mixes[id]);assert_eq!(round.names[id],r.names[id]);}
            assert_eq!(round.extras,r.extras);
        }
        let mut sparse=Record::empty(1);sparse.names[15]=Some(*b"Mix 16  ");
        assert_eq!(Record::decode(&sparse.encode().unwrap()),Some(sparse));
    }
    #[test]
    fn all_single_bit_errors_and_torn_replacements_keep_prior_snapshot() {
        let old=full(); let mut new=old;new.seq=0;new.mixes[15].as_mut().unwrap().gain=-120;
        let bytes=new.encode().unwrap();
        for bit in 0..BYTES*8 {let mut b=bytes;b[bit/8]^=1<<(bit%8);assert!(Record::decode(&b).is_none());}
        for cut in 0..=BYTES {
            let mut b=[255;BYTES];b[..cut].copy_from_slice(&bytes[..cut]);
            let mut latest=None;scan(&mut latest,0,&b);scan(&mut latest,SLOTS-1,&old.encode().unwrap());
            assert_eq!(latest,if cut==BYTES {Some((0,new))} else {Some((SLOTS-1,old))});
            assert!(!foreign_data(&b));
        }
    }
    #[test]
    fn migrates_old_eight_mix_snapshot_without_changing_values() {
        let mut old=legacy::Record {seq:7,names:[None;8],mixes:[None;8]};
        old.names[0]=Some(*b"Mix 69  ");old.mixes[7]=Some(Mix {left:0,right:1,gain:-120,mute:false});
        let old_bytes=old.encode(); let decoded=legacy::Record::decode(&old_bytes).unwrap();
        let new=Record::from_legacy(decoded);
        assert_eq!(Record::decode(&new.encode().unwrap()),Some(new));
        assert_eq!(&new.names[..8],&old.names);assert_eq!(&new.mixes[..8],&old.mixes);
        assert!(new.mixes[8..].iter().all(Option::is_none));
        // Migration never modifies the source bytes and uses different sectors.
        assert_eq!(old_bytes,old.encode());assert!(REGION>=legacy::REGION+2*SECTOR);
    }
    #[test]
    fn malformed_or_future_fields_are_preserved_readonly() {
        let mut b=full().encode().unwrap();b[4]=4;
        let c=crc32(&b[..END]);b[END..].copy_from_slice(&c.to_le_bytes());
        assert!(unsupported(&b));assert!(Record::decode(&b).is_none());
        let mut r=Record::empty(1);assert!(r.extras.push(42,&[7;126]));assert!(!r.extras.push(43,&[1]));
        assert_eq!(Record::decode(&r.encode().unwrap()),Some(r));
        let mut b=full().encode().unwrap();b[18]=16;
        let c=crc32(&b[..END]);b[END..].copy_from_slice(&c.to_le_bytes());assert!(unsupported(&b));
        assert!(!may_erase(0,Some(1)));assert!(may_erase(SLOTS_PER_SECTOR,Some(1)));
        assert!(REGION+2*SECTOR<=0x7ff000);
    }
}
