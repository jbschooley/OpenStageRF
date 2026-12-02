// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pico panel firmware update, the M4's half (`fw-update`; osrf-rt1176-ipc `panel`,
//! docs/VISIONCB_FIRMWARE_UPDATER.md).  The M7 staged a `.osp` package in OCRAM2, stopped the
//! audio and posted a job; this checks the transfer CRC, then hands the package to the Teensy
//! rack's uploader (`osrf_panel::update::upload`, which checks it again before `ENTER`) on the
//! panel's bus.  No pacing: nothing shares the bus with audio DMA while a job runs (FU4).  The
//! panel session is not served meanwhile; the M7 resets the rack after the verdict.
use osrf_panel::update::{self, UploadError};
use osrf_rt1176_ipc::{
    self as ipc,
    panel::{phase, Job, Outcome, MAX_PACKAGE, MIN_PACKAGE},
};

use crate::PanelBus;

pub async fn run(bus: &mut PanelBus, job: Job) -> Outcome {
    let mailbox = &ipc::shared().panel;
    let len = job.len as usize;
    if !(MIN_PACKAGE..=MAX_PACKAGE).contains(&len) {
        return Outcome::Length;
    }
    // the M7 wrote the package while this core ran: any lines of it the cache holds (an earlier
    // job's bytes) dropped first (`crate::cache` with `http-api`; nothing without it)
    ipc::invalidate(ipc::STAGE_ADDR, len);
    // SAFETY: OCRAM2, the staging buffer (`ipc::STAGE_ADDR`, `STAGE_BYTES` >= MAX_PACKAGE); the
    // M7 wrote and cleaned it before posting the job (the mailbox's release/acquire) and does not
    // write it again until this job is finished
    let package = unsafe { core::slice::from_raw_parts(ipc::STAGE_ADDR as *const u8, len) };
    mailbox.progress(phase::CHECK, 0, job.len);
    let crc = update::crc32(package);
    if crc != job.crc {
        return Outcome::Crc(crc);
    }
    mailbox.progress(phase::CHECK, job.len, job.len);
    mailbox.progress(phase::SEND, 0, 0);
    let result = update::upload(bus, &mut embassy_time::Delay, package, |done, total| {
        mailbox.progress(phase::SEND, done, total)
    })
    .await;
    match result {
        Ok(()) => Outcome::Installed,
        Err(UploadError::Bus(_)) => {
            let _ = bus.recover().await;
            Outcome::Bus
        }
        Err(UploadError::Package) => Outcome::Package,
        Err(UploadError::Protocol) => Outcome::Protocol,
        Err(UploadError::Refused(code)) => Outcome::Refused(code),
        Err(UploadError::Readback) => Outcome::Readback,
    }
}
