// SPDX-License-Identifier: AGPL-3.0-or-later
//! The BCH link modes' block paths, per-mix codewords against the one-codeword lab variants
//! (`docs/link/one_codeword.md`), built for the Cortex-M7 or M33 with the bench image's profile,
//! with C entry points for `linkcount.py`, which runs them in an emulator and counts the
//! instructions each call executes (no board).
//!
//! * `lc_init(mode, layout)`: mode = an index of [`MODES`], layout 0 = two stereo, 1 = four
//!   mono, 2 = four stereo, 3 = eight mono, 4 = three stereo, 5 = six mono (the ~2 Mb/s layouts).  ChaCha20 key (the bench configuration).  Returns the block's byte length, 0 on
//!   failure.
//! * `lc_encode(period)`: random bits of each group's length for every mix (the codec is not
//!   counted here: it is the same for both groupings).
//! * `lc_pack(period, out)`: the block from them (`Transmitter::pack_block`: descriptor,
//!   groups, the tag, the BCH parity, keystream): the rack's FEC side.
//! * `lc_unmask(period, buf, len)`: the keystream off a received block.
//! * `lc_check(period, buf, len)`: `check_block` on an unmasked block (every codeword, the
//!   tag): the pack's FEC side.  Returns tag_ok | uncorrectable << 1 | corrected << 16.
//! * `lc_pair(period, a, b, len)`: `check_pair` on two unmasked copies (diversity).  Returns
//!   tag_ok | second << 1 | tags << 8.
#![no_std]
#![no_main]

use core::mem::MaybeUninit;
use osrf_audio::{
    check_block, check_pair, BlockPlan, CheckIn, EncodedBlock, Transmitter, GROUPS_PER_BLOCK,
    MAX_BLOCK_BYTES,
};
use osrf_codec::GroupBits;
use osrf_crypto::stream::{StreamKey, StreamKind};
use osrf_link_mode::{lab, LinkMode, Width, DUAL_STEREO, OCT_MONO, QUAD_MONO, QUAD_STEREO};

/// The modes `lc_init` takes, by index (`linkcount.py` has the same list).
static MODES: [&LinkMode; 21] = [
    &osrf_link_mode::STANDARD,
    &lab::STANDARD_1CW,
    &lab::STANDARD_1CW_S,
    &lab::STANDARD_1CW_T4,
    &osrf_link_mode::CLEAR,
    &lab::CLEAR_1CW,
    &lab::CLEAR_1CW_S,
    &osrf_link_mode::RANGE,
    &lab::RANGE_1CW,
    &lab::RANGE_1CW_S,
    &osrf_link_mode::DIRECT,
    &lab::DIRECT_1CW,
    &lab::DIRECT_1CW_S,
    &lab::DIRECT_1CW_F,
    &lab::RANGE_1CW_F,
    &lab::STANDARD_1CW_P36,
    // `high_quality` (family 11, `docs/codec/hq_modes.md`)
    &osrf_link_mode::HIGH_QUALITY,
    // every bit under the one codeword (`docs/link/detect_all.md`)
    &lab::STANDARD_ALL,
    &lab::STANDARD_ALL_S,
    &osrf_link_mode::MAX_QUALITY,
    &lab::STANDARD_ALL_T2,
];
/// `high_quality`'s three stereo and six mono mixes (the ~2 Mb/s block).
static TRIPLE_STEREO: [Width; 3] = [Width::Stereo; 3];
static HEX_MONO: [Width; 6] = [Width::Mono; 6];
/// One stereo mix (`high_quality` / `max_quality` on the 1 Mb/s block) and two (`max_quality`'s
/// ~2 Mb/s row).
static ONE_STEREO: [Width; 1] = [Width::Stereo];
/// One and two mono mixes (the rows that fill the `narrow` block, `docs/link/detect_all.md`).
static ONE_MONO: [Width; 1] = [Width::Mono];
static TWO_MONO: [Width; 2] = [Width::Mono; 2];

static mut PLAN: MaybeUninit<BlockPlan> = MaybeUninit::uninit();
static mut TX: MaybeUninit<Transmitter> = MaybeUninit::uninit();
static mut KEY: MaybeUninit<StreamKey> = MaybeUninit::uninit();
static mut ENCODED: EncodedBlock = EncodedBlock::EMPTY;
static mut RNG: u32 = 0x1234_5678;

#[no_mangle]
pub unsafe extern "C" fn lc_init(mode: u32, layout: u32) -> u32 {
    let Some(lm) = MODES.get(mode as usize) else {
        return 0;
    };
    let layout = match layout {
        0 => &DUAL_STEREO[..],
        1 => &QUAD_MONO[..],
        // the EXPERIMENTAL ~2 Mb/s layouts (`air-2m-quad`)
        2 => &QUAD_STEREO[..],
        3 => &OCT_MONO[..],
        4 => &TRIPLE_STEREO[..],
        5 => &HEX_MONO[..],
        6 => &ONE_STEREO[..],
        7 => &ONE_MONO[..],
        8 => &TWO_MONO[..],
        _ => return 0,
    };
    let Ok(plan) = BlockPlan::new(lm, layout) else {
        return 0;
    };
    let key = StreamKey::with_kind(
        StreamKind::ChaCha20Poly1305,
        &[0x37; osrf_crypto::KEY_LEN],
        0x55,
    );
    #[allow(static_mut_refs)]
    {
        PLAN.write(plan);
        TX.write(Transmitter::new(plan, key.clone()));
        KEY.write(key);
    }
    plan.bytes() as u32
}

#[no_mangle]
#[inline(never)]
pub unsafe extern "C" fn lc_encode(_period: u32) {
    #[allow(static_mut_refs)]
    let plan = PLAN.assume_init_ref();
    let mut e = EncodedBlock::EMPTY;
    for m in 0..plan.n_mixes {
        let len = plan.mixes[m].bits_per_group;
        for g in 0..GROUPS_PER_BLOCK {
            let mut b = 0u128;
            for _ in 0..4 {
                RNG ^= RNG << 13;
                RNG ^= RNG >> 17;
                RNG ^= RNG << 5;
                b = (b << 32) | RNG as u128;
            }
            e.groups[m][g] = GroupBits {
                bits: b & ((1u128 << len) - 1),
                len: len as u8,
            };
        }
        RNG ^= RNG << 13;
        RNG ^= RNG >> 17;
        RNG ^= RNG << 5;
        e.side[m] = (RNG & 3) as u8;
        e.resync[m] = RNG >> 8 & ((1 << plan.mixes[m].resync_bits) - 1);
    }
    ENCODED = e;
}

#[no_mangle]
#[inline(never)]
pub unsafe extern "C" fn lc_pack(period: u32, out: *mut u8) -> u32 {
    #[allow(static_mut_refs)]
    let tx = TX.assume_init_mut();
    let out = core::slice::from_raw_parts_mut(out, MAX_BLOCK_BYTES);
    #[allow(static_mut_refs)]
    let n = tx.pack_block(period, &ENCODED, out);
    n as u32
}

#[no_mangle]
#[inline(never)]
pub unsafe extern "C" fn lc_unmask(period: u32, buf: *mut u8, len: u32) {
    #[allow(static_mut_refs)]
    KEY.assume_init_ref()
        .xor_keystream(period, core::slice::from_raw_parts_mut(buf, len as usize));
}

fn check_in(period: u32, buf: *const u8, len: u32) -> CheckIn {
    let mut input = CheckIn {
        period,
        len: len as u16,
        block: [0; MAX_BLOCK_BYTES],
    };
    input.block[..len as usize]
        .copy_from_slice(unsafe { core::slice::from_raw_parts(buf, len as usize) });
    input
}

#[no_mangle]
#[inline(never)]
pub unsafe extern "C" fn lc_check(period: u32, buf: *const u8, len: u32) -> u32 {
    let input = check_in(period, buf, len);
    #[allow(static_mut_refs)]
    let c = check_block(PLAN.assume_init_ref(), 0, KEY.assume_init_ref(), &input);
    c.tag_ok as u32 | (c.uncorrectable.is_some() as u32) << 1 | (c.corrected_all.min(255)) << 16
}

#[no_mangle]
#[inline(never)]
pub unsafe extern "C" fn lc_pair(period: u32, a: *const u8, b: *const u8, len: u32) -> u32 {
    let (ia, ib) = (check_in(period, a, len), check_in(period, b, len));
    #[allow(static_mut_refs)]
    let p = check_pair(PLAN.assume_init_ref(), 0, KEY.assume_init_ref(), &ia, &ib);
    p.out.tag_ok as u32 | (p.second as u32) << 1 | (p.tags as u32) << 8
}

/// Keeps the entry points through LTO (a binary exports nothing).
#[used]
#[no_mangle]
static LC_ENTRIES: (
    unsafe extern "C" fn(u32, u32) -> u32,
    unsafe extern "C" fn(u32),
    unsafe extern "C" fn(u32, *mut u8) -> u32,
    unsafe extern "C" fn(u32, *mut u8, u32),
    unsafe extern "C" fn(u32, *const u8, u32) -> u32,
    unsafe extern "C" fn(u32, *const u8, *const u8, u32) -> u32,
) = (lc_init, lc_encode, lc_pack, lc_unmask, lc_check, lc_pair);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {
        unsafe { core::arch::asm!("bkpt #1") };
    }
}
