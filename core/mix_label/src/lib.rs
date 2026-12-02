// SPDX-License-Identifier: AGPL-3.0-or-later
//! Mix names: the one rule a mix's name follows wherever it is set or carried (2026-10-15).
//!
//! A mix's name is what a pack shows for it, so the control API's `/mixes/{m}/name`, the
//! profile's `[audio] labels` and the labels block on air (`osrf_audio::control::Labels`) all
//! take the same names:
//!
//! * spaces around the name are not part of it ([`check`] trims them);
//! * 1 to [`LABEL_LEN`] characters, each one of the 64 of [`ALPHABET`]: `A`-`Z`, `a`-`z`
//!   (upper and lower case are different characters and both kept), `0`-`9`, space and `-`.
//!   Nothing else, not `_`, `.` or any other punctuation, and no accented letters.  Every one of
//!   them is a glyph of the packs' and the rack's font (`embedded_graphics`' `mono_font::ascii`);
//! * in memory a name is [`LABEL_LEN`] ASCII bytes padded with spaces ([`pad`]); a receiver trims
//!   them off ([`unpad`]), and an all-space name means "no name" (the UI shows `Mix N`);
//! * on air a name is [`LABEL_BYTES`] bytes: each character's 6-bit code ([`code`], its index in
//!   [`ALPHABET`]), first character in the top bits, packed big-endian ([`to_air`],
//!   [`from_air`]).  Space is code 0, so padding and no name are zero bits.  8 × 6 = 48 bits, the
//!   same as the six ASCII bytes of before (2026-10-15, labels format 3): the labels block and
//!   its timing kept their size.  The set may change later; it changes with the labels format.
//!
//! The API refuses a name that breaks the rule (`range`, [`LabelError::message`]), the
//! profile build stops on one, and the labels encoder sends a broken name as no name.

#![no_std]

/// Characters of a mix's name.
pub const LABEL_LEN: usize = 8;
/// Bits of one character on air: an index into [`ALPHABET`].
pub const CHAR_BITS: usize = 6;
/// Bytes of one name on air (48 bits).
pub const LABEL_BYTES: usize = LABEL_LEN * CHAR_BITS / 8;
const _: () = assert!(LABEL_BYTES * 8 == LABEL_LEN * CHAR_BITS);

/// The characters a name may have, by their code on air: space 0, `A`-`Z` 1..=26, `a`-`z`
/// 27..=52, `0`-`9` 53..=62, `-` 63.
pub const ALPHABET: &[u8; 64] = b" ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-";
const _: () = assert!(ALPHABET.len() == 1 << CHAR_BITS);

/// Why a name breaks the rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelError {
    /// Nothing left once the spaces around it are trimmed.
    Empty,
    /// More than [`LABEL_LEN`] characters.
    TooLong,
    /// A character outside [`ALPHABET`].
    BadChar,
}

impl LabelError {
    /// The API's error message for it.
    pub const fn message(self) -> &'static str {
        match self {
            LabelError::Empty => "a mix name needs 1 to 8 characters",
            LabelError::TooLong => "a mix name has at most 8 characters",
            LabelError::BadChar => "a mix name takes only letters A-Z and a-z, digits 0-9, space and -",
        }
    }
}

/// The 6-bit code of `c` on air, if a name may have it.
pub const fn code(c: char) -> Option<u8> {
    match c {
        ' ' => Some(0),
        'A'..='Z' => Some(c as u8 - b'A' + 1),
        'a'..='z' => Some(c as u8 - b'a' + 27),
        '0'..='9' => Some(c as u8 - b'0' + 53),
        '-' => Some(63),
        _ => None,
    }
}

/// Whether `c` may appear in a name.
pub const fn allowed(c: char) -> bool {
    code(c).is_some()
}

/// The character of 6-bit code `v` (its low six bits).
pub const fn glyph(v: u8) -> u8 {
    ALPHABET[(v & 0x3F) as usize]
}

/// The name `s` stands for (`s` without the spaces around it), or why it breaks the rule.
pub fn check(s: &str) -> Result<&str, LabelError> {
    let t = s.trim_matches(' ');
    if t.is_empty() {
        return Err(LabelError::Empty);
    }
    if t.chars().count() > LABEL_LEN {
        return Err(LabelError::TooLong);
    }
    if !t.chars().all(allowed) {
        return Err(LabelError::BadChar);
    }
    Ok(t)
}

/// `s` as a receiver keeps it: [`check`]ed and padded with spaces.  A blank `s` is no name (all
/// spaces) and is not an error here: a carrier position without a mix has none.
pub fn pad(s: &str) -> Result<[u8; LABEL_LEN], LabelError> {
    let mut out = [b' '; LABEL_LEN];
    if s.trim_matches(' ').is_empty() {
        return Ok(out);
    }
    let t = check(s)?;
    // every character of the set is one byte
    out[..t.len()].copy_from_slice(t.as_bytes());
    Ok(out)
}

/// The name a padded label holds, trimmed; `""` for no name or for bytes the rule does not
/// allow (a receiver shows its generic name then).
pub fn unpad(l: &[u8; LABEL_LEN]) -> &str {
    if !l.iter().all(|&b| allowed(b as char)) {
        return "";
    }
    // the set is ASCII, so UTF-8
    core::str::from_utf8(l).unwrap_or("").trim_matches(' ')
}

/// A padded label on air: [`LABEL_LEN`] codes of [`CHAR_BITS`], first character in the top bits.
/// A byte outside the set goes as space (callers [`pad`] first, so there is none).
pub fn to_air(l: &[u8; LABEL_LEN]) -> [u8; LABEL_BYTES] {
    let mut bits: u64 = 0;
    for &b in l {
        bits = (bits << CHAR_BITS) | code(b as char).unwrap_or(0) as u64;
    }
    let be = bits.to_be_bytes();
    let mut out = [0u8; LABEL_BYTES];
    out.copy_from_slice(&be[8 - LABEL_BYTES..]);
    out
}

/// A label as it came off the air, padded ([`to_air`]'s inverse).  Every 6-bit code is a
/// character of the set, so any bytes read as some name.
pub fn from_air(a: &[u8; LABEL_BYTES]) -> [u8; LABEL_LEN] {
    let mut be = [0u8; 8];
    be[8 - LABEL_BYTES..].copy_from_slice(a);
    let bits = u64::from_be_bytes(be);
    let mut out = [b' '; LABEL_LEN];
    for (i, o) in out.iter_mut().enumerate() {
        *o = glyph((bits >> (CHAR_BITS * (LABEL_LEN - 1 - i))) as u8);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rule() {
        for (s, want) in [
            ("Vox", Ok("Vox")),
            ("Keys L", Ok("Keys L")),
            ("  Bass ", Ok("Bass")),
            ("In-ear 2", Ok("In-ear 2")),
            ("12345678", Ok("12345678")),
            ("vOX", Ok("vOX")),
            ("--------", Ok("--------")),
            ("", Err(LabelError::Empty)),
            ("        ", Err(LabelError::Empty)),
            ("Drummer12", Err(LabelError::TooLong)),
            ("a very long name", Err(LabelError::TooLong)),
            ("Keys_L", Err(LabelError::BadChar)),
            ("Gtr.", Err(LabelError::BadChar)),
            ("a~ !{}", Err(LabelError::BadChar)),
            ("Gitarr\u{e9}", Err(LabelError::BadChar)),
            ("\u{e9}", Err(LabelError::BadChar)),
            ("Vox\t", Err(LabelError::BadChar)),
            ("a\nb", Err(LabelError::BadChar)),
            ("\u{7f}", Err(LabelError::BadChar)),
            // eight characters of which one is two bytes in UTF-8: refused for the character
            ("Gitarr\u{e9}s", Err(LabelError::BadChar)),
            // nine characters: too long whatever they are
            ("Gitarr\u{e9}ss", Err(LabelError::TooLong)),
        ] {
            assert_eq!(check(s), want, "{s:?}");
        }
    }

    #[test]
    fn alphabet_round_trip() {
        // the 64 characters, each its own code, in the documented order
        assert_eq!((code(' '), code('A'), code('Z'), code('a'), code('z')), (Some(0), Some(1), Some(26), Some(27), Some(52)));
        assert_eq!((code('0'), code('9'), code('-'), code('_')), (Some(53), Some(62), Some(63), None));
        for v in 0..64u8 {
            let c = glyph(v);
            assert_eq!(code(c as char), Some(v), "{:?}", c as char);
        }
        let mut seen = 0u128;
        for c in 0..=0x7Fu8 {
            if let Some(v) = code(c as char) {
                assert_eq!(glyph(v), c);
                seen |= 1 << c;
            }
        }
        assert_eq!(seen.count_ones(), 64, "exactly 64 ASCII characters allowed");
        assert_eq!(ALPHABET.iter().filter(|c| c.is_ascii_graphic() || **c == b' ').count(), 64);
        // every character alone and in every position, through the air form
        for v in 1..64u8 {
            for pos in 0..LABEL_LEN {
                let mut l = [b'A'; LABEL_LEN];
                l[pos] = glyph(v);
                assert_eq!(from_air(&to_air(&l)), l);
            }
        }
    }

    #[test]
    fn air_form() {
        assert_eq!(to_air(&pad("").unwrap()), [0; LABEL_BYTES], "no name is zero bits");
        assert_eq!(from_air(&[0; LABEL_BYTES]), [b' '; LABEL_LEN]);
        assert_eq!(from_air(&[0xFF; LABEL_BYTES]), *b"--------");
        // "A" = code 1 in the top six bits, then seven spaces
        assert_eq!(to_air(&pad("A").unwrap()), [0x04, 0, 0, 0, 0, 0]);
        // "-" last: code 63 in the low six bits
        assert_eq!(to_air(b"       -"), [0, 0, 0, 0, 0, 0x3F]);
        for s in ["Vox", "Keys L", "In-ear 2", "zZ09 -aA", "x"] {
            let l = pad(s).unwrap();
            assert_eq!(unpad(&from_air(&to_air(&l))), s);
        }
    }

    #[test]
    fn pad_and_unpad() {
        assert_eq!(&pad("Vox").unwrap(), b"Vox     ");
        assert_eq!(&pad(" Keys L ").unwrap(), b"Keys L  ");
        assert_eq!(&pad("Drummer1").unwrap(), b"Drummer1");
        assert_eq!(&pad("").unwrap(), b"        ", "no name");
        assert_eq!(pad("Drummer12"), Err(LabelError::TooLong));
        assert_eq!(pad("\u{e9}"), Err(LabelError::BadChar));
        assert_eq!(pad("Keys_L"), Err(LabelError::BadChar));
        assert_eq!(unpad(b"Vox     "), "Vox");
        assert_eq!(unpad(b"        "), "");
        assert_eq!(unpad(&[b'V', 0xC3, 0xA9, b' ', b' ', b' ', b' ', b' ']), "", "outside the rule: no name");
        assert_eq!(unpad(b"Keys_L  "), "", "outside the rule: no name");
        assert_eq!(unpad(&[b'V', 0, b' ', b' ', b' ', b' ', b' ', b' ']), "");
        for s in ["Vox", "Keys L", "- x"] {
            assert_eq!(unpad(&pad(s).unwrap()), check(s).unwrap());
        }
    }
}
