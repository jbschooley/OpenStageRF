// SPDX-License-Identifier: AGPL-3.0-or-later
//! The fixed-point sub-band encoder built for the Cortex-M7 (thumbv7em-none-eabihf, the RT1176
//! bench image's target and profile), with C entry points for `m7count.py`, which runs it in an
//! emulator and counts the instructions it executes per block (no board needed).
//!
//! * `m7_init(name, len, shaped, ov)`: build the preset `name` (shipping or lab table) as the
//!   plain encoder (`shaped` 0) or the noise-shaped one (`shaped` 1).  Returns 0 if not found.
//!   `ov` points at 7 words of shaping overrides, `u32::MAX` = keep the preset's: order, refit
//!   hop, autocorrelation batches, channel A only, band 0's γ and tilt (f32 bits), integer
//!   feedback.
//! * `m7_block(period, pcm, out)`: one 333 us block as the bench times it (side info, the
//!   resync field, four groups through `&mut dyn Encoder`); `pcm` is 16 left then 16 right
//!   samples (24-bit scale), `out` gets per group the bits' low and high words and the length.
#![no_std]
#![no_main]

use core::mem::MaybeUninit;
use osrf_codec::fx::{FullbandAdpcmFx, SubbandAdpcmFx, SubbandAdpcmNsFx};
use osrf_codec::sbadpcm::presets;
use osrf_codec::{fullband, Decoder, Encoder, Group, GroupBits};

static mut PLAIN: MaybeUninit<SubbandAdpcmFx> = MaybeUninit::uninit();
static mut SHAPED: MaybeUninit<SubbandAdpcmNsFx> = MaybeUninit::uninit();
static mut ENC: Option<&'static mut dyn Encoder> = None;
static mut DEC_PLAIN: MaybeUninit<SubbandAdpcmFx> = MaybeUninit::uninit();
static mut FB_ENC: MaybeUninit<FullbandAdpcmFx> = MaybeUninit::uninit();
static mut FB_DEC: MaybeUninit<FullbandAdpcmFx> = MaybeUninit::uninit();
static mut DEC: Option<&'static mut dyn Decoder> = None;

#[no_mangle]
pub unsafe extern "C" fn m7_init(name: *const u8, len: usize, shaped: u32, ov: *const u32) -> u32 {
    let name = core::slice::from_raw_parts(name, len);
    let cfg = presets::ALL.iter().chain(presets::LAB.iter()).find(|(n, _)| n.as_bytes() == name).map(|(_, c)| *c);
    if let Some((_, fc)) = fullband::presets::ALL.iter().chain(fullband::presets::LAB.iter()).find(|(n, _)| n.as_bytes() == name) {
        // the full-band (`direct`) codec: encoder and decoder
        #[allow(static_mut_refs)]
        {
            ENC = Some(FullbandAdpcmFx::new_in(&mut FB_ENC, *fc));
            DEC = Some(FullbandAdpcmFx::new_in(&mut FB_DEC, *fc));
        }
        return 2;
    }
    let Some(mut cfg) = cfg else { return 0 };
    let ov = core::slice::from_raw_parts(ov, 7);
    let set = |i: usize| if ov[i] == u32::MAX { None } else { Some(ov[i]) };
    if let Some(v) = set(0) {
        cfg.ns_order = v as u8;
    }
    if let Some(v) = set(1) {
        cfg.ns_hop = v as u8;
    }
    if let Some(v) = set(2) {
        cfg.ns_dec = v as u8;
    }
    if let Some(v) = set(3) {
        cfg.ns_a_only = v != 0;
    }
    if let Some(v) = set(4) {
        cfg.ns_gamma[0] = f32::from_bits(v);
    }
    if let Some(v) = set(5) {
        cfg.ns_tilt[0] = f32::from_bits(v);
    }
    if let Some(v) = set(6) {
        cfg.ns_int = v != 0;
    }
    #[allow(static_mut_refs)]
    {
        ENC = Some(if shaped != 0 {
            SHAPED.write(SubbandAdpcmNsFx::new(cfg))
        } else {
            SubbandAdpcmFx::new_in(&mut PLAIN, cfg)
        });
        DEC = Some(SubbandAdpcmFx::new_in(&mut DEC_PLAIN, cfg));
    }
    1
}

/// One block's decode as a pack runs it: the block's side info and resync field (as
/// `m7_block` returned them), then its four groups (`bits` as `m7_block` wrote them); `pcm`
/// gets 16 left then 16 right samples.
#[no_mangle]
#[inline(never)]
pub unsafe extern "C" fn m7_decode(period: u32, side_rs: u32, bits: *const u32, pcm: *mut i32) -> u32 {
    #[allow(static_mut_refs)]
    let dec: &mut dyn Decoder = match DEC.as_deref_mut() {
        Some(d) => d,
        None => return 0,
    };
    dec.apply_resync(period, side_rs >> 8);
    for g in 0..4 {
        if g == 0 {
            dec.apply_side_info(side_rs as u8);
        }
        let b = GroupBits { bits: (*bits.add(g * 3) as u128) | ((*bits.add(g * 3 + 1) as u128) << 32), len: *bits.add(g * 3 + 2) as u8 };
        let mut l: Group = [0; 4];
        let mut r: Group = [0; 4];
        dec.decode(b, &mut l, &mut r);
        for i in 0..4 {
            *pcm.add(g * 4 + i) = l[i];
            *pcm.add(16 + g * 4 + i) = r[i];
        }
    }
    1
}

#[no_mangle]
#[inline(never)]
pub unsafe extern "C" fn m7_block(period: u32, pcm: *const i32, out: *mut u32) -> u32 {
    #[allow(static_mut_refs)]
    let enc: &mut dyn Encoder = match ENC.as_deref_mut() {
        Some(e) => e,
        None => return 0,
    };
    let side = enc.side_info() as u32;
    let rs = enc.resync_field(period);
    for g in 0..4 {
        let mut l: Group = [0; 4];
        let mut r: Group = [0; 4];
        for i in 0..4 {
            l[i] = *pcm.add(g * 4 + i);
            r[i] = *pcm.add(16 + g * 4 + i);
        }
        let b = enc.encode(&l, &r);
        *out.add(g * 3) = b.bits as u32;
        *out.add(g * 3 + 1) = (b.bits >> 32) as u32;
        *out.add(g * 3 + 2) = b.len as u32;
    }
    side | (rs << 8)
}

/// The codec's DSP self-test (assembly against the portable twins): 1 pass, 0 fail, 2 not built
/// with `arm-dsp`.
#[no_mangle]
#[inline(never)]
pub extern "C" fn m7_selftest() -> u32 {
    match osrf_codec::fx::dsp_self_test() {
        Some(true) => 1,
        Some(false) => 0,
        None => 2,
    }
}

/// Keeps the entry points through LTO (a binary exports nothing).
#[used]
#[no_mangle]
static M7_ENTRIES: (
    unsafe extern "C" fn(*const u8, usize, u32, *const u32) -> u32,
    unsafe extern "C" fn(u32, *const i32, *mut u32) -> u32,
    unsafe extern "C" fn(u32, u32, *const u32, *mut i32) -> u32,
) = (m7_init, m7_block, m7_decode);
#[used]
static M7_SELFTEST: extern "C" fn() -> u32 = m7_selftest;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {
        unsafe { core::arch::asm!("bkpt #1") };
    }
}
