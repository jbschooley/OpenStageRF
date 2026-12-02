// SPDX-License-Identifier: AGPL-3.0-or-later
//! Version-1 value for a keyed layout record. The enclosing store owns CRC/atomicity.
//! Store a stable profile ID, never a build-dependent menu index. Unknown profile IDs
//! remain decodable so a smaller/older build can preserve the original value.
use crate::{Entries, Error, Layout, Mix, Width, MAX};
pub const VERSION: u16 = 1;
pub const MAX_BYTES: usize = 3 + 2 * MAX;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub profile: u16,
    pub entries: Entries,
}
impl Record {
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub fn encode(&self) -> Result<heapless::Vec<u8, MAX_BYTES>, Error> {
        self.validate()?;
        let mut out = heapless::Vec::new();
        out.extend_from_slice(&self.profile.to_le_bytes())
            .map_err(|_| Error::Invalid)?;
        out.push(self.entries.len() as u8)
            .map_err(|_| Error::Invalid)?;
        for m in &self.entries {
            out.push(m.id).map_err(|_| Error::Invalid)?;
            out.push((m.width == Width::Stereo) as u8 | ((m.active as u8) << 1))
                .map_err(|_| Error::Invalid)?;
        }
        Ok(out)
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() < 3 || bytes[2] as usize > MAX || bytes.len() != 3 + 2 * bytes[2] as usize {
            return Err(Error::Invalid);
        }
        let mut entries = Entries::new();
        for v in bytes[3..].chunks_exact(2) {
            if v[1] > 3 {
                return Err(Error::Invalid);
            }
            entries
                .push(Mix {
                    id: v[0],
                    width: if v[1] & 1 == 0 {
                        Width::Mono
                    } else {
                        Width::Stereo
                    },
                    active: v[1] & 2 != 0,
                })
                .map_err(|_| Error::Invalid)?;
        }
        let out = Self {
            profile: u16::from_le_bytes([bytes[0], bytes[1]]),
            entries,
        };
        out.validate()?;
        Ok(out)
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    fn validate(&self) -> Result<(), Error> {
        let l = Layout {
            mode: 0,
            entries: self.entries.clone(),
        };
        l.validate()?;
        if l.clone().canonical() != l {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn variable_counts_stable_ids_and_unknown_profiles_round_trip() {
        for count in 1..=MAX {
            let mut entries = Entries::new();
            for i in 0..count {
                entries
                    .push(Mix {
                        id: (MAX - 1 - i) as u8,
                        width: if i % 2 == 0 {
                            Width::Stereo
                        } else {
                            Width::Mono
                        },
                        active: i < 1 + count / 2,
                    })
                    .unwrap();
            }
            let record = Record {
                profile: 0xfffe,
                entries,
            };
            let bytes = record.encode().unwrap();
            assert_eq!(bytes.len(), 3 + 2 * count);
            assert_eq!(Record::decode(&bytes), Ok(record));
            for end in 0..bytes.len() {
                assert!(Record::decode(&bytes[..end]).is_err());
            }
        }
    }
    #[test]
    fn malformed_or_noncanonical_values_are_not_silently_rewritten() {
        for bytes in [
            &[0, 7, 1, 0, 0][..],
            &[0, 7, 1, 16, 2],
            &[0, 7, 1, 0, 6],
            &[0, 7, 2, 0, 2, 0, 2],
            &[0, 7, 2, 0, 0, 1, 2],
            &[0, 7, 1, 0, 2, 0],
        ] {
            assert!(Record::decode(bytes).is_err(), "{bytes:?}");
        }
    }
}
