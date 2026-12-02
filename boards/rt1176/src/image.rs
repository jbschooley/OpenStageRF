// SPDX-License-Identifier: AGPL-3.0-or-later
//! Checks on a flat RT1176 boot image before anything writes it to the boot NOR (the USB update
//! paths, `profiles/rt1176_audio_app/src/update.rs` on the M7 and `.../m4/src/update.rs` on the
//! M4; `tools/rt1176_update.py` does the same checks on the host before sending).
//!
//! A flat image starts at 0x3000_0000 (as `rust-objcopy -O binary` writes the ELF):
//!
//! * +0x400: the FlexSPI NOR configuration block (FCB, 512 bytes) the boot ROM reads first.
//!   [`check_fcb`]: tag "FCFB", version "V" 1.x, serial NOR (deviceType 1), 16 MiB on A1 and
//!   nothing on A2/B1/B2, pageSize 256 and sectorSize 4 KiB, the W25Q128FW's.  A block with
//!   another sectorSize is refused rather than worked around: the ROM's erase steps by
//!   sectorSize with the LUT's 4 KiB erase command, so SoMLabs' factory block (64 KiB) skips 15
//!   sectors of every 16 [measured 2026-10-15, README].  The same check runs on the block the
//!   chip booted with (0x3000_0400) before the updater erases through it.
//! * +0x600: our image tag ([`TAG_BYTES`] bytes, written by the audio app's `build.rs` into
//!   the boot header's otherwise empty space after the FCB): [`TAG_MAGIC`], the board name
//!   (16 bytes, NUL padded, e.g. "rt1176-visioncb"), the image length and its complement.  An
//!   image is taken only with the same board name as the image running now, and only at the
//!   exact length its tag gives.
//! * +0x1000: the image vector table (IVT): header tag 0xD1, length 0x0020, version 4.x; self
//!   pointer 0x3000_1000; entry (the ARM vector table) and boot data inside the image; DCD and
//!   CSF absent or inside the image.  The vector table's reset vector must be a Thumb address in
//!   the image and its initial SP in the DTCM/OCRAM range.
//! * the boot data: start 0x3000_0000, size covering at least the 8 KiB boot header and at most
//!   the image, plugin flag 0.
//!
//! A Teensy 4.x (RT1062) image fails here: its FCB is at offset 0 (0x6000_0000 boot NOR) and its
//! IVT's pointers are 0x6000_xxxx.
//!
//! Pure `core` code (no registers), so it is also tested on the host:
//! `rustc --edition 2021 --test boards/rt1176/src/image.rs -o /tmp/image_test && /tmp/image_test`.

/// The boot NOR's AHB address (FlexSPI1).
pub const FLASH_BASE: u32 = 0x3000_0000;
/// The VisionSOM's QSPI NOR (W25Q128FW).
pub const FLASH_BYTES: u32 = 16 * 1024 * 1024;
pub const FCB_OFFSET: usize = 0x400;
pub const FCB_BYTES: usize = 512;
pub const TAG_OFFSET: usize = 0x600;
pub const TAG_BYTES: usize = 32;
pub const IVT_OFFSET: usize = 0x1000;
/// The boot header imxrt-rt reserves (FCB, IVT, boot data, reset code).
pub const HEADER_BYTES: usize = 0x2000;
/// The erase unit and program page the updater assumes (and [`check_fcb`] requires).
pub const SECTOR_BYTES: u32 = 4096;
pub const PAGE_BYTES: u32 = 256;

pub const TAG_MAGIC: [u8; 8] = *b"OSRFIMG1";
/// The board field's size in the tag.
pub const BOARD_BYTES: usize = 16;

/// Why an image (or FCB) was refused.  [`Reject::code`] goes to the host in the replies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    /// Shorter than the 8 KiB boot header.
    Short,
    FcbTag,
    FcbVersion,
    /// deviceType not 1 (serial NOR).
    FcbDeviceType,
    /// sflashA1Size not 16 MiB, or something on A2/B1/B2.
    FcbFlashSize,
    FcbPageSize,
    FcbSectorSize,
    IvtHeader,
    IvtSelf,
    IvtEntry,
    IvtBootData,
    IvtDcd,
    IvtCsf,
    /// The vector table's initial SP or reset vector.
    VectorTable,
    BootDataStart,
    BootDataSize,
    BootDataPlugin,
    /// No [`TAG_MAGIC`] at +0x600, or its length and complement disagree.
    NoTag,
    /// The tag's length is not the image's.
    TagLength,
    /// Another board's image.
    WrongBoard,
    /// The running image has no valid tag to compare the board with.
    RunningTag,
}

impl Reject {
    pub const fn code(self) -> u32 {
        match self {
            Reject::Short => 1,
            Reject::FcbTag => 2,
            Reject::FcbVersion => 3,
            Reject::FcbDeviceType => 4,
            Reject::FcbFlashSize => 5,
            Reject::FcbPageSize => 6,
            Reject::FcbSectorSize => 7,
            Reject::IvtHeader => 10,
            Reject::IvtSelf => 11,
            Reject::IvtEntry => 12,
            Reject::IvtBootData => 13,
            Reject::IvtDcd => 14,
            Reject::IvtCsf => 15,
            Reject::VectorTable => 16,
            Reject::BootDataStart => 20,
            Reject::BootDataSize => 21,
            Reject::BootDataPlugin => 22,
            Reject::NoTag => 30,
            Reject::TagLength => 31,
            Reject::WrongBoard => 32,
            Reject::RunningTag => 33,
        }
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// A FlexSPI NOR configuration block (512 bytes, `flexspi_nor_config_t`) this updater may
/// erase and program through, and the boot ROM boots from (module comment).
pub fn check_fcb(fcb: &[u8]) -> Result<(), Reject> {
    if fcb.len() < FCB_BYTES {
        return Err(Reject::Short);
    }
    if &fcb[0..4] != b"FCFB" {
        return Err(Reject::FcbTag);
    }
    // version: 'V' in the top byte, major 1 (ours 0x5601_0000, SoMLabs' 0x5601_0400)
    if u32_at(fcb, 4) >> 16 != 0x5601 {
        return Err(Reject::FcbVersion);
    }
    if fcb[0x44] != 1 {
        return Err(Reject::FcbDeviceType);
    }
    if u32_at(fcb, 0x50) != FLASH_BYTES || u32_at(fcb, 0x54) != 0 || u32_at(fcb, 0x58) != 0 || u32_at(fcb, 0x5C) != 0 {
        return Err(Reject::FcbFlashSize);
    }
    if u32_at(fcb, 0x1C0) != PAGE_BYTES {
        return Err(Reject::FcbPageSize);
    }
    if u32_at(fcb, 0x1C4) != SECTOR_BYTES {
        return Err(Reject::FcbSectorSize);
    }
    Ok(())
}

/// The tag's fields, if `tag` (at least [`TAG_BYTES`]) is one: (board, image length).
pub fn parse_tag(tag: &[u8]) -> Option<(&[u8], u32)> {
    if tag.len() < TAG_BYTES || tag[..8] != TAG_MAGIC {
        return None;
    }
    let len = u32_at(tag, 24);
    if u32_at(tag, 28) != !len {
        return None;
    }
    Some((&tag[8..8 + BOARD_BYTES], len))
}

/// A tag for `board` (at most 16 bytes) and an image of `len` bytes (tests; `build.rs` writes
/// the same bytes as linker-script words).
pub fn make_tag(board: &[u8], len: u32) -> [u8; TAG_BYTES] {
    let mut t = [0u8; TAG_BYTES];
    t[..8].copy_from_slice(&TAG_MAGIC);
    let n = board.len().min(BOARD_BYTES);
    t[8..8 + n].copy_from_slice(&board[..n]);
    t[24..28].copy_from_slice(&len.to_le_bytes());
    t[28..32].copy_from_slice(&(!len).to_le_bytes());
    t
}

/// `img` (a flat image from 0x3000_0000) may be written to the boot NOR of a board running an
/// image whose tag is `running_tag` (module comment).
pub fn check_image(img: &[u8], running_tag: &[u8]) -> Result<(), Reject> {
    check_image_at(img, running_tag, FLASH_BASE)
}

/// [`check_image`] for an image linked to run from `base` (an A/B slot's link address,
/// `crate::slots::LINK_BASE`, instead of the NOR's start): the IVT's self pointer, its entry,
/// boot data, DCD and CSF, the reset vector and the boot data's start are taken relative to it.
pub fn check_image_at(img: &[u8], running_tag: &[u8], base: u32) -> Result<(), Reject> {
    if img.len() < HEADER_BYTES {
        return Err(Reject::Short);
    }
    check_image_head_at(&img[..HEADER_BYTES], img.len() as u32, |at| u32_at(img, at), running_tag, base)
}

/// [`check_image`] on an image seen only in parts (the compressed update path, `zimage`, which
/// never holds the whole image): `head` its first [`HEADER_BYTES`], `len` its length, and
/// `word_at` its word at an offset.  `word_at` is asked only for the vector table's first two
/// words and the boot data's three, and only after the IVT's pointers to them were found inside
/// the image.
pub fn check_image_head(head: &[u8], len: u32, word_at: impl Fn(usize) -> u32, running_tag: &[u8]) -> Result<(), Reject> {
    check_image_head_at(head, len, word_at, running_tag, FLASH_BASE)
}

/// [`check_image_head`] for an image linked at `base` ([`check_image_at`]).
pub fn check_image_head_at(head: &[u8], len: u32, word_at: impl Fn(usize) -> u32, running_tag: &[u8], base: u32) -> Result<(), Reject> {
    if head.len() < HEADER_BYTES || (len as usize) < HEADER_BYTES {
        return Err(Reject::Short);
    }
    let img = head;
    check_fcb(&img[FCB_OFFSET..FCB_OFFSET + FCB_BYTES])?;

    let end = base + len;
    let inside = |addr: u32, size: u32| addr >= base && addr.checked_add(size).is_some_and(|e| e <= end);

    let ivt = &img[IVT_OFFSET..IVT_OFFSET + 32];
    // tag 0xD1, length 0x0020 big-endian, version 0x4x (HAB 4)
    if ivt[0] != 0xD1 || ivt[1] != 0x00 || ivt[2] != 0x20 || ivt[3] & 0xF0 != 0x40 {
        return Err(Reject::IvtHeader);
    }
    let (entry, dcd, boot_data, self_ptr, csf) = (u32_at(ivt, 4), u32_at(ivt, 12), u32_at(ivt, 16), u32_at(ivt, 20), u32_at(ivt, 24));
    if self_ptr != base + IVT_OFFSET as u32 {
        return Err(Reject::IvtSelf);
    }
    if !inside(entry, 8) || entry & 3 != 0 {
        return Err(Reject::IvtEntry);
    }
    if !inside(boot_data, 12) || boot_data & 3 != 0 {
        return Err(Reject::IvtBootData);
    }
    if dcd != 0 && !inside(dcd, 4) {
        return Err(Reject::IvtDcd);
    }
    if csf != 0 && !inside(csf, 4) {
        return Err(Reject::IvtCsf);
    }
    let vt = (entry - base) as usize;
    let (sp, reset) = (word_at(vt), word_at(vt + 4));
    // initial SP: DTCM (0x2000_0000..) up to the end of OCRAM2 (0x2034_0000)
    if !(0x2000_0000..=0x2034_0000).contains(&sp) || sp & 3 != 0 || reset & 1 == 0 || !inside(reset & !1, 2) {
        return Err(Reject::VectorTable);
    }
    let bd = (boot_data - base) as usize;
    let (bd_start, bd_size, bd_plugin) = (word_at(bd), word_at(bd + 4), word_at(bd + 8));
    if bd_start != base {
        return Err(Reject::BootDataStart);
    }
    if bd_size < HEADER_BYTES as u32 || bd_size > len {
        return Err(Reject::BootDataSize);
    }
    if bd_plugin != 0 {
        return Err(Reject::BootDataPlugin);
    }

    let (board, tag_len) = parse_tag(&img[TAG_OFFSET..TAG_OFFSET + TAG_BYTES]).ok_or(Reject::NoTag)?;
    if tag_len != len {
        return Err(Reject::TagLength);
    }
    let (running_board, _) = parse_tag(running_tag).ok_or(Reject::RunningTag)?;
    if board != running_board {
        return Err(Reject::WrongBoard);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec;
    use std::vec;
    use super::*;

    const BOARD: &[u8] = b"rt1176-visioncb";

    fn put(img: &mut [u8], at: usize, v: u32) {
        img[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// A minimal image laid out as imxrt-rt lays ours out (FCB fields as `fcb.rs` makes them).
    fn good(len: usize) -> Vec<u8> {
        let mut img = vec![0xFFu8; len];
        let f = FCB_OFFSET;
        img[f..f + 4].copy_from_slice(b"FCFB");
        put(&mut img, f + 4, 0x5601_0000);
        img[f + 0x44] = 1;
        put(&mut img, f + 0x50, FLASH_BYTES);
        for o in [0x54, 0x58, 0x5C] {
            put(&mut img, f + o, 0);
        }
        put(&mut img, f + 0x1C0, 256);
        put(&mut img, f + 0x1C4, 4096);
        img[TAG_OFFSET..TAG_OFFSET + TAG_BYTES].copy_from_slice(&make_tag(BOARD, len as u32));
        let i = IVT_OFFSET;
        for (k, w) in [0x4020_00D1, 0x3000_2000, 0, 0, 0x3000_1020, 0x3000_1000, 0, 0].iter().enumerate() {
            put(&mut img, i + 4 * k, *w);
        }
        put(&mut img, 0x1020, FLASH_BASE);
        put(&mut img, 0x1024, len as u32 - 0x30);
        put(&mut img, 0x1028, 0);
        put(&mut img, 0x2000, 0x2000_8000);
        put(&mut img, 0x2004, 0x3000_1031);
        img
    }

    fn running() -> [u8; TAG_BYTES] {
        make_tag(BOARD, 0x1_0000)
    }

    #[test]
    fn good_image_passes() {
        assert_eq!(check_image(&good(0x8000), &running()), Ok(()));
    }

    #[test]
    fn slot_linked_image_checked_at_its_base() {
        // the same image linked for A/B slot A (0x3002_0000)
        let mut img = good(0x8000);
        for at in [IVT_OFFSET + 4, IVT_OFFSET + 16, IVT_OFFSET + 20, 0x1020, 0x2004] {
            let v = u32_at(&img, at) + 0x2_0000;
            put(&mut img, at, v);
        }
        assert_eq!(check_image_at(&img, &running(), FLASH_BASE + 0x2_0000), Ok(()));
        assert_eq!(check_image(&img, &running()), Err(Reject::IvtSelf));
        assert_eq!(check_image_at(&good(0x8000), &running(), FLASH_BASE + 0x2_0000), Err(Reject::IvtSelf));
    }

    #[test]
    fn teensy_layout_refused() {
        // RT1062: FCB at offset 0, IVT at 0x1000 pointing into 0x6000_0000
        let mut img = vec![0xD4u8; 0x8000];
        img[0..4].copy_from_slice(b"FCFB");
        for (k, w) in [0x4020_00D1u32, 0x6000_2000, 0, 0, 0x6000_1020, 0x6000_1000, 0, 0].iter().enumerate() {
            put(&mut img, IVT_OFFSET + 4 * k, *w);
        }
        assert_eq!(check_image(&img, &running()), Err(Reject::FcbTag));
        // the same with a well-formed FCB at 0x400 (the case the old check let through)
        let g = good(0x8000);
        img[FCB_OFFSET..FCB_OFFSET + FCB_BYTES].copy_from_slice(&g[FCB_OFFSET..FCB_OFFSET + FCB_BYTES]);
        assert_eq!(check_image(&img, &running()), Err(Reject::IvtSelf));
    }

    #[test]
    fn truncated_refused() {
        let img = good(0x8000);
        assert_eq!(check_image(&img[..0x1800], &running()), Err(Reject::Short));
        // cut below the boot data's size
        assert_eq!(check_image(&img[..0x4000], &running()), Err(Reject::BootDataSize));
        // cut only the last bytes (.data): the tag's length catches it
        assert_eq!(check_image(&img[..0x8000 - 0x10], &running()), Err(Reject::TagLength));
    }

    #[test]
    fn fcb_fields_refused() {
        let cases: [(usize, u32, Reject); 5] = [
            (0x1C4, 0x1_0000, Reject::FcbSectorSize),
            (0x1C0, 512, Reject::FcbPageSize),
            (0x50, 8 * 1024 * 1024, Reject::FcbFlashSize),
            (0x58, 0x100_0000, Reject::FcbFlashSize),
            (4, 0x5602_0000, Reject::FcbVersion),
        ];
        for (off, v, want) in cases {
            let mut img = good(0x8000);
            put(&mut img, FCB_OFFSET + off, v);
            assert_eq!(check_image(&img, &running()), Err(want), "FCB +{off:#x} = {v:#x}");
        }
        let mut img = good(0x8000);
        img[FCB_OFFSET + 0x44] = 2;
        assert_eq!(check_image(&img, &running()), Err(Reject::FcbDeviceType));
    }

    #[test]
    fn running_fcb_check() {
        let g = good(0x8000);
        assert_eq!(check_fcb(&g[FCB_OFFSET..FCB_OFFSET + FCB_BYTES]), Ok(()));
        let mut factory = g[FCB_OFFSET..FCB_OFFSET + FCB_BYTES].to_vec();
        put(&mut factory, 4, 0x5601_0400);
        put(&mut factory, 0x1C4, 0x1_0000);
        assert_eq!(check_fcb(&factory), Err(Reject::FcbSectorSize));
    }

    #[test]
    fn ivt_refused() {
        let cases: [(usize, u32, Reject); 9] = [
            (0x1000, 0x4120_00D2, Reject::IvtHeader),
            (0x1000, 0x5020_00D1, Reject::IvtHeader),
            (0x1014, 0x3000_1004, Reject::IvtSelf),
            (0x1004, 0x6000_2000, Reject::IvtEntry),
            (0x1004, 0x3000_8000, Reject::IvtEntry),
            (0x1010, 0x2000_0000, Reject::IvtBootData),
            (0x100C, 0x6000_1030, Reject::IvtDcd),
            (0x1018, 0x0000_0040, Reject::IvtCsf),
            (0x2004, 0x6000_1031, Reject::VectorTable),
        ];
        for (off, v, want) in cases {
            let mut img = good(0x8000);
            put(&mut img, off, v);
            assert_eq!(check_image(&img, &running()), Err(want), "+{off:#x} = {v:#x}");
        }
        let bd: [(usize, u32, Reject); 4] = [
            (0x1020, 0x6000_0000, Reject::BootDataStart),
            (0x1024, 0x1000, Reject::BootDataSize),
            (0x1024, 0x9000, Reject::BootDataSize),
            (0x1028, 1, Reject::BootDataPlugin),
        ];
        for (off, v, want) in bd {
            let mut img = good(0x8000);
            put(&mut img, off, v);
            assert_eq!(check_image(&img, &running()), Err(want), "+{off:#x} = {v:#x}");
        }
        let mut img = good(0x8000);
        put(&mut img, 0x2000, 0x6000_0000);
        assert_eq!(check_image(&img, &running()), Err(Reject::VectorTable));
    }

    #[test]
    fn tag_refused() {
        let mut img = good(0x8000);
        img[TAG_OFFSET] = b'X';
        assert_eq!(check_image(&img, &running()), Err(Reject::NoTag));
        let mut img = good(0x8000);
        img[TAG_OFFSET + 28] ^= 1;
        assert_eq!(check_image(&img, &running()), Err(Reject::NoTag));
        let img = good(0x8000);
        assert_eq!(check_image(&img, &make_tag(b"rt1176-mainboard", 0x8000)), Err(Reject::WrongBoard));
        assert_eq!(check_image(&img, &[0xFF; TAG_BYTES]), Err(Reject::RunningTag));
    }
}
