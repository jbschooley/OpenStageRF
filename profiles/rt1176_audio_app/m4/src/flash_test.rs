// SPDX-License-Identifier: AGPL-3.0-or-later
//! The NOR write loop for the M7's determinism test (DUAL_CORE_PLAN DC3, bring-up step 6):
//! while the M7 runs its audio-paced load, this core erases and programs scratch sectors through
//! the boot ROM's driver, as a settings save would, so the M7's per-block cycles can be
//! compared with and without NOR writes going on.
//!
//! The scratch area is [`AREA`]..+[`SECTORS`] x 4 KiB, 15 MiB into the 16 MiB NOR, far above any
//! image this board takes (the update path stages at most 512 KiB).  Before the first write the
//! whole area is read: every sector must be blank (all 0xFF) or already hold this test's pattern
//! (first word [`TAG`]); otherwise the test refuses (`m4_flash_status` = [`REFUSED`]) and writes
//! nothing.  One pass erases one sector, programs it with the pass's pattern and reads it back;
//! the sectors take turns, and the test stops after [`MAX_PASSES`] passes (1000 erases a sector).

use core::sync::atomic::Ordering::*;

use osrf_rt1176_ipc as ipc;

use crate::romapi::Nor;

pub const AREA: u32 = 0x00F0_0000;
pub const SECTORS: u32 = 16;
const SECTOR: u32 = 4096;
pub const TAG: u32 = 0x05F1_7E57;
pub const MAX_PASSES: u32 = SECTORS * 1000;
/// `m4_flash_status` when the area held something else.
pub const REFUSED: u32 = 0xDEAD_0001;
/// `m4_flash_status` once [`MAX_PASSES`] are done.
pub const DONE: u32 = 0x0000_D04E;

enum Phase {
    Unchecked,
    Running(Nor),
    Stopped,
}

/// The update path's canary (`update.rs`): one sector past the test area, erased, programmed
/// with a page and read back through the boot ROM's driver from this core, before the image's
/// sectors are touched (the driver had not run on the M4 before 2026-10-15).  Same rule as the
/// test: the sector must be blank or hold this test's pattern, else `Err(REFUSED)` and nothing
/// is written.
pub const CANARY: u32 = AREA + SECTORS * SECTOR;

pub fn canary(nor: &mut Nor) -> Result<(), i32> {
    let mut buf = [0u32; 64];
    let mut blank = true;
    let mut ours = false;
    for p in 0..SECTOR / 256 {
        nor.read(CANARY + p * 256, &mut buf)?;
        if p == 0 && buf[0] == TAG {
            ours = true;
        }
        blank &= buf.iter().all(|&w| w == 0xFFFF_FFFF);
    }
    if !blank && !ours {
        return Err(REFUSED as i32);
    }
    nor.erase(CANARY, SECTOR)?;
    let seed = crate::now_us();
    for (i, w) in buf.iter_mut().enumerate() {
        *w = word(seed, i as u32);
    }
    nor.program_page(CANARY, &buf)?;
    let mut back = [0u32; 64];
    nor.read(CANARY, &mut back)?;
    if back != buf {
        return Err(-2);
    }
    Ok(())
}

pub struct Test {
    phase: Phase,
    pass: u32,
}

fn word(pass: u32, i: u32) -> u32 {
    if i == 0 {
        TAG
    } else {
        pass.wrapping_mul(0x9E37_79B9) ^ i.wrapping_mul(0x85EB_CA6B)
    }
}

impl Test {
    pub const fn new() -> Test {
        Test { phase: Phase::Unchecked, pass: 0 }
    }

    pub fn step(&mut self) {
        let sh = ipc::shared();
        match &mut self.phase {
            Phase::Stopped => {}
            Phase::Unchecked => {
                let mut nor = match crate::update::open_nor() {
                    Ok(n) => n,
                    Err(crate::update::Failed(step, s)) => {
                        sh.m4_flash_status.store((step << 16) | (s as u32 & 0xFFFF), Relaxed);
                        self.phase = Phase::Stopped;
                        return;
                    }
                };
                let mut buf = [0u32; 64];
                for s in 0..SECTORS {
                    let base = AREA + s * SECTOR;
                    let mut blank = true;
                    let mut ours = false;
                    for p in 0..SECTOR / 256 {
                        if nor.read(base + p * 256, &mut buf).is_err() {
                            sh.m4_flash_status.store(REFUSED, Relaxed);
                            self.phase = Phase::Stopped;
                            return;
                        }
                        if p == 0 && buf[0] == TAG {
                            ours = true;
                        }
                        blank &= buf.iter().all(|&w| w == 0xFFFF_FFFF);
                    }
                    if !blank && !ours {
                        sh.m4_flash_status.store(REFUSED, Relaxed);
                        self.phase = Phase::Stopped;
                        return;
                    }
                }
                self.phase = Phase::Running(nor);
            }
            Phase::Running(nor) => {
                if self.pass >= MAX_PASSES {
                    sh.m4_flash_status.store(DONE, Relaxed);
                    self.phase = Phase::Stopped;
                    return;
                }
                let base = AREA + (self.pass % SECTORS) * SECTOR;
                let t = crate::now_us();
                let r = (|| {
                    nor.erase(base, SECTOR)?;
                    let mut buf = [0u32; 64];
                    for p in 0..SECTOR / 256 {
                        for (i, w) in buf.iter_mut().enumerate() {
                            *w = word(self.pass, p * 64 + i as u32);
                        }
                        nor.program_page(base + p * 256, &buf)?;
                    }
                    for p in 0..SECTOR / 256 {
                        nor.read(base + p * 256, &mut buf)?;
                        for (i, &w) in buf.iter().enumerate() {
                            if w != word(self.pass, p * 64 + i as u32) {
                                return Err(-1);
                            }
                        }
                    }
                    Ok(())
                })();
                let us = crate::now_us().wrapping_sub(t);
                self.pass += 1;
                match r {
                    Ok(()) => {
                        sh.m4_flash_passes.store(sh.m4_flash_passes.load(Relaxed).wrapping_add(1), Relaxed);
                        sh.m4_flash_status.store(0, Relaxed);
                    }
                    Err(s) => {
                        sh.m4_flash_errors.store(sh.m4_flash_errors.load(Relaxed).wrapping_add(1), Relaxed);
                        sh.m4_flash_status.store(s as u32, Relaxed);
                    }
                }
                if us > sh.m4_flash_max_us.load(Relaxed) {
                    sh.m4_flash_max_us.store(us, Relaxed);
                }
            }
        }
    }
}
