// SPDX-License-Identifier: AGPL-3.0-or-later
//! The RP2350's SHA-256 accelerator, driven from the CPU (no DMA): a
//! message of any length in, its digest out.  One 512-bit block takes the
//! 16 word writes plus ~57 cycles of core time (data sheet), so a short
//! message is a few hundred cycles -- against ~1 200 for one software AES
//! block on this core.  The block is one peripheral: one user at a time.

use rp_pac::sha256::vals::DmaSize;

/// The digest of `msg` (padded here, as SHA-256 specifies).
#[cfg_attr(target_os = "none", link_section = ".data.osrf_pico2_sha")]
pub fn digest(msg: &[u8]) -> [u8; 32] {
    let sha = rp_pac::SHA256;
    sha.csr().write(|w| {
        w.set_start(true);
        w.set_bswap(true);
        w.set_dma_size(DmaSize::_32BIT);
    });
    let mut block = [0u8; 64];
    let mut fed = 0usize;
    while msg.len() - fed >= 64 {
        feed(&msg[fed..fed + 64]);
        fed += 64;
    }
    let rest = msg.len() - fed;
    block[..rest].copy_from_slice(&msg[fed..]);
    block[rest] = 0x80;
    if rest + 1 > 56 {
        feed(&block);
        block = [0u8; 64];
    }
    block[56..].copy_from_slice(&((msg.len() as u64) * 8).to_be_bytes());
    feed(&block);
    while !sha.csr().read().sum_vld() {}
    let mut out = [0u8; 32];
    for (i, w) in [sha.sum0(), sha.sum1(), sha.sum2(), sha.sum3(), sha.sum4(), sha.sum5(), sha.sum6(), sha.sum7()].into_iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&w.read().to_be_bytes());
    }
    out
}

/// One 64-byte block into the core; waits for it to be ready first.
#[cfg_attr(target_os = "none", link_section = ".data.osrf_pico2_sha")]
fn feed(block: &[u8]) {
    let sha = rp_pac::SHA256;
    while !sha.csr().read().wdata_rdy() {}
    for w in block.chunks_exact(4) {
        // little-endian word in, byte-swapped by the block (BSWAP): the first byte ends up
        // most significant, as SHA wants
        sha.wdata().write_value(u32::from_le_bytes([w[0], w[1], w[2], w[3]]));
    }
}

/// Take the block out of reset (once, at start-up).
pub fn enable() {
    rp_pac::RESETS.reset().modify(|r| r.set_sha256(false));
    while !rp_pac::RESETS.reset_done().read().sha256() {}
}
