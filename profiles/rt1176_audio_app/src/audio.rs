// SPDX-License-Identifier: AGPL-3.0-or-later
//! SAI1 as the I2S master at 48 kHz for the carrier's NAU88C22, both directions by DMA.
//!
//! Clocks: the audio PLL at 393.216 MHz, SAI1's root from it divided by 32 = 12.288 MHz =
//! 256 fs; IOMUXC_GPR GPR0 routes that root to the MCLK pad as an output (SAI1_MCLK1_SEL = 0,
//! SAI1_MCLK_DIR = 1, as NXP's EVK SAI example does with `BOARD_EnableSaiMclkOutput`).
//!
//! Frame: the Teensy pack's set-up (`profiles/teensy41_audio_app/src/sai_out.rs`), unchanged:
//! the transmitter is the master (BCLK = MCLK / 4 = 64 fs, frame sync out, two 32-bit words a
//! frame, MSB first, I2S's one-bit delay), the receiver synchronous to it with its clock pins as
//! outputs, so BCLK and FS leave on the RX_BCLK / RX_SYNC pads the carrier wires to the codec.
//! A sample is a 32-bit word with the 24-bit value in its top bits.
//!
//! DMA: eDMA channel [`TX_CH`] feeds TDR0 from [`TX`], channel [`RX_CH`] empties RDR0 into
//! [`RX`]; each buffer is two halves of [`FRAMES`] frames, the channels loop over them forever
//! (no DREQ, last-address adjustments back to the start).  RX interrupts at its half and at its
//! end; the handler fills the TX half with the same index from the RX half just completed (or
//! from the tone), which the transmitter plays one period later: 2 ms of buffering, mic to
//! headphones.  On the board (2026-10-15): the tone and the loopback heard, 1000 halves a second
//! (48 kHz; README, "Clock checks").

use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use crate::board::clocks::{self, lpcg, mux, root, Analog, AudioPll};
use crate::board::pads::{self, ctl};
use crate::map;
use crate::ral;
use crate::ral::interrupt;

/// Frames per half buffer: 1 ms at 48 kHz.
pub const FRAMES: usize = 48;
/// The sample rate SAI1 runs at (MCLK 12.288 MHz / 256).
pub const RATE_HZ: u32 = 48_000;
/// Half buffers a second: the RX channel interrupts at each half and at the end of its buffer,
/// once per [`FRAMES`] frames, so 1000 a second (the bring-up's log said 2000: one per 0.5 ms,
/// which these 1 ms halves never were).
pub const HALVES_PER_S: u32 = RATE_HZ / FRAMES as u32;
const HALF_WORDS: usize = FRAMES * 2;
const WORDS: usize = HALF_WORDS * 2;
pub const TX_CH: usize = 0;
pub const RX_CH: usize = 1;
/// DMAMUX request sources (NXP SDK `kDmaRequestMuxSai1Rx/Tx`, imxrt-hal's 1170 mapping).
const DMAMUX_SAI1_RX: u32 = 54;
const DMAMUX_SAI1_TX: u32 = 55;
/// Transmit FIFO watermark: a DMA request while the FIFO holds this many words or fewer.
const TX_WATERMARK: u32 = 16;

/// A DMA buffer in `.uninit` (OCRAM): not loaded at boot, zeroed by [`start`].
#[repr(C, align(32))]
pub struct DmaBuf(UnsafeCell<MaybeUninit<[u32; WORDS]>>);
// SAFETY: one half is the DMA's while the handler works on the other (module comment)
unsafe impl Sync for DmaBuf {}
impl DmaBuf {
    const fn new() -> Self {
        Self(UnsafeCell::new(MaybeUninit::uninit()))
    }
    fn ptr(&self) -> *mut u32 {
        self.0.get().cast()
    }
    fn zero(&self) {
        for i in 0..WORDS {
            // SAFETY: in bounds; called before the DMA owns the buffer
            unsafe { core::ptr::write_volatile(self.ptr().add(i), 0) };
        }
    }
}

/// Both DMA buffers in one 4 KiB-aligned block of OCRAM, which [`mpu_uncached`] makes an MPU
/// region of its own: normal memory, not cacheable, so the M7's data cache (on since the
/// capacity work) never holds a stale copy of what the DMA wrote or is about to read.
#[repr(C, align(4096))]
pub struct DmaArea {
    tx: DmaBuf,
    rx: DmaBuf,
}
/// The size of the MPU region [`mpu_uncached`] puts over [`DMA_AREA`] (a power of two, the
/// area's alignment).
const DMA_AREA_BYTES: usize = 4096;
const _: () = assert!(core::mem::size_of::<DmaArea>() <= DMA_AREA_BYTES);
const _: () = assert!(core::mem::align_of::<DmaArea>() == DMA_AREA_BYTES);

#[link_section = ".uninit.osrf_audio_dma"]
pub static DMA_AREA: DmaArea = DmaArea { tx: DmaBuf::new(), rx: DmaBuf::new() };
static TX: &DmaBuf = &DMA_AREA.tx;
static RX: &DmaBuf = &DMA_AREA.rx;

/// MPU region 0 over [`DMA_AREA`]: normal memory, non-cacheable (TEX 001, C 0, B 0), shareable,
/// read/write, never executed; the rest of the map is the default one (PRIVDEFENA), so OCRAM
/// elsewhere stays write-back cacheable.  Call before the data cache is turned on.
pub fn mpu_uncached(mpu: &mut cortex_m::peripheral::MPU) {
    let base = core::ptr::addr_of!(DMA_AREA) as u32;
    // SAFETY: the MPU off while region 0 is written, then on with the default map behind it;
    // nothing else uses the MPU
    unsafe {
        mpu.ctrl.write(0);
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
        mpu.rnr.write(0);
        mpu.rbar.write(base & !0x1F);
        const XN: u32 = 1 << 28;
        const AP_RW: u32 = 0b011 << 24;
        const TEX1: u32 = 0b001 << 19;
        const S: u32 = 1 << 18;
        const SIZE: u32 = (DMA_AREA_BYTES.trailing_zeros() - 1) << 1;
        mpu.rasr.write(XN | AP_RW | TEX1 | S | SIZE | 1);
        mpu.ctrl.write(0b101); // PRIVDEFENA | ENABLE
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    }
}

/// `true`: microphone to headphones; `false`: the test tone.
pub static LOOPBACK: AtomicBool = AtomicBool::new(false);
/// Half buffers handled ([`HALVES_PER_S`] a second when running).
pub static HALVES: AtomicU32 = AtomicU32::new(0);
/// The largest |sample| of the microphone (left, 24-bit) since the last read.
pub static MIC_PEAK: AtomicU32 = AtomicU32::new(0);
/// eDMA error status (ES) seen by the handler, 0 if none.
pub static DMA_ERROR: AtomicU32 = AtomicU32::new(0);

/// One period of 1 kHz at 48 kHz (exactly 48 samples), -20 dBFS, as 32-bit words.
static TONE: [AtomicU32; FRAMES] = [const { AtomicU32::new(0) }; FRAMES];

fn sai1() -> ral::sai::SAI1 {
    // SAFETY: SAI1's registers; this module and its interrupt are the only users
    unsafe { ral::sai::SAI1::instance() }
}

/// The audio PLL, SAI1's root and the MCLK pad.  MCLK runs from here on, before the codec is
/// set up (the NAU88C22 driver wants its clock first).
pub fn clocks(ccm: &ral::ccm::CCM, analog: &Analog) {
    analog.init_audio_pll(&AudioPll::MHZ_393_216, &mut crate::time::delay_us);
    clocks::set_gate(ccm, lpcg::SAI1, false);
    clocks::set_root(ccm, root::SAI1, mux::SAI1_AUDIO_PLL, 32);
    clocks::set_gate(ccm, lpcg::SAI1, true);
    // SAFETY: IOMUXC_GPR, the SAI1 MCLK fields of GPR0
    let gpr = unsafe { ral::iomuxc_gpr::IOMUXC_GPR::instance() };
    ral::modify_reg!(ral::iomuxc_gpr, gpr, GPR0, SAI1_MCLK1_SEL: 0, SAI1_MCLK_DIR: 1);
}

/// SAI1's pads: MCLK, BCLK and FS out, TX data out, RX data in.
pub fn pins(p: &mut map::Pins) {
    use pads::sig::*;
    const OUT: u32 = ctl::SRE_FAST | ctl::DSE_HIGH;
    pads::set_ctl(&mut p.mclk, OUT);
    pads::set_ctl(&mut p.bclk, OUT);
    pads::set_ctl(&mut p.sync, OUT);
    pads::set_ctl(&mut p.tx_data, OUT);
    pads::set_ctl(&mut p.rx_data, 0);
    pads::mux::<SaiMclk<{ map::SAI }>, _>(&mut p.mclk);
    pads::mux::<SaiRxBclk<{ map::SAI }>, _>(&mut p.bclk);
    pads::mux::<SaiRxSync<{ map::SAI }>, _>(&mut p.sync);
    pads::mux::<SaiTxData<{ map::SAI }, { map::SAI_TX_LINE }>, _>(&mut p.tx_data);
    pads::mux::<SaiRxData<{ map::SAI }, { map::SAI_RX_LINE }>, _>(&mut p.rx_data);
}

/// The tone table (a rotation in f32: no sin() in core; cos/sin of 2 pi / 48 below).
fn make_tone() {
    const C: f32 = 0.991_444_9; // cos(2 pi / 48)
    const S: f32 = 0.130_526_19; // sin(2 pi / 48)
    const AMPLITUDE: f32 = 0.1 * 8_388_607.0; // -20 dBFS of 24 bits
    let (mut x, mut y) = (1.0f32, 0.0f32);
    for t in TONE.iter() {
        let v = (y * AMPLITUDE) as i32;
        t.store((v << 8) as u32, Relaxed);
        (x, y) = (x * C - y * S, x * S + y * C);
    }
}

/// SAI1 configured and both DMA channels looping, then the receiver and transmitter enabled.
pub fn start() {
    make_tone();
    TX.zero();
    RX.zero();
    fill(0, false);
    fill(1, false);
    // SAFETY: the eDMA and DMAMUX registers of channels TX_CH and RX_CH, which only this module
    // uses (the UART logger takes channel 7)
    let dma = unsafe { ral::dma::DMA::instance() };
    let dmamux = unsafe { ral::dmamux::DMAMUX::instance() };
    let s = sai1();
    // SAI reset and frame set-up (module comment)
    ral::write_reg!(ral::sai, s, TCSR, SR: 1);
    ral::write_reg!(ral::sai, s, TCSR, 0);
    ral::write_reg!(ral::sai, s, RCSR, SR: 1);
    ral::write_reg!(ral::sai, s, RCSR, 0);
    ral::write_reg!(ral::sai, s, TMR, 0);
    ral::write_reg!(ral::sai, s, TCR1, TFW: TX_WATERMARK);
    ral::write_reg!(ral::sai, s, TCR2, SYNC: 0, BCP: 1, MSEL: 1, BCD: 1, DIV: 1);
    ral::write_reg!(ral::sai, s, TCR3, TCE: 1);
    ral::write_reg!(ral::sai, s, TCR4, FRSZ: 1, SYWD: 31, MF: 1, FSE: 1, FSP: 1, FSD: 1);
    ral::write_reg!(ral::sai, s, TCR5, WNW: 31, W0W: 31, FBT: 31);
    ral::write_reg!(ral::sai, s, RMR, 0);
    ral::write_reg!(ral::sai, s, RCR1, RFW: 1);
    ral::write_reg!(ral::sai, s, RCR2, SYNC: 1, BCP: 1, MSEL: 1, BCD: 1, DIV: 1);
    ral::write_reg!(ral::sai, s, RCR3, RCE: 1);
    ral::write_reg!(ral::sai, s, RCR4, FRSZ: 1, SYWD: 31, MF: 1, FSE: 1, FSP: 1, FSD: 1);
    ral::write_reg!(ral::sai, s, RCR5, WNW: 31, W0W: 31, FBT: 31);

    let bytes = (WORDS * 4) as u32;
    // TX: buffer -> TDR0, 4 bytes a request, WORDS requests a major loop, then back to the start
    let t = &dma.TCD[TX_CH];
    t.TCD_CSR.write(0);
    t.TCD_SADDR.write(TX.ptr() as u32);
    t.TCD_SOFF.write(4);
    t.TCD_ATTR.write((2 << 8) | 2); // SSIZE = DSIZE = 32 bits
    t.TCD_NBYTES_MLNO.write(4);
    t.TCD_SLAST.write(bytes.wrapping_neg());
    t.TCD_DADDR.write(core::ptr::addr_of!(s.TDR[0]) as u32);
    t.TCD_DOFF.write(0);
    t.TCD_CITER_ELINKNO.write(WORDS as u16);
    t.TCD_BITER_ELINKNO.write(WORDS as u16);
    t.TCD_DLASTSGA.write(0);
    // RX: RDR0 -> buffer, interrupts at half and end
    let r = &dma.TCD[RX_CH];
    r.TCD_CSR.write(0);
    r.TCD_SADDR.write(core::ptr::addr_of!(s.RDR[0]) as u32);
    r.TCD_SOFF.write(0);
    r.TCD_ATTR.write((2 << 8) | 2);
    r.TCD_NBYTES_MLNO.write(4);
    r.TCD_SLAST.write(0);
    r.TCD_DADDR.write(RX.ptr() as u32);
    r.TCD_DOFF.write(4);
    r.TCD_CITER_ELINKNO.write(WORDS as u16);
    r.TCD_BITER_ELINKNO.write(WORDS as u16);
    r.TCD_DLASTSGA.write(bytes.wrapping_neg());
    r.TCD_CSR.write((1 << 2) | (1 << 1)); // INTHALF | INTMAJOR
    dmamux.CHCFG[TX_CH].write((1 << 31) | DMAMUX_SAI1_TX);
    dmamux.CHCFG[RX_CH].write((1 << 31) | DMAMUX_SAI1_RX);
    dma.SERQ.write(TX_CH as u8);
    dma.SERQ.write(RX_CH as u8);

    // SAFETY: the DMA interrupt of channel RX_CH (DMA1_DMA17 serves channels 1 and 17), only this
    // module's handler
    unsafe { cortex_m::peripheral::NVIC::unmask(interrupt::DMA1_DMA17) };
    ral::write_reg!(ral::sai, s, RCSR, RE: 1, BCE: 1, FRDE: 1);
    ral::write_reg!(ral::sai, s, TCSR, TE: 1, BCE: 1, FRDE: 1);
}

/// Stop the audio: the DMA interrupt masked, SAI1's transmitter and receiver off, both channels'
/// requests off (before a firmware update writes the NOR).
#[cfg_attr(not(osrf_log = "usb"), allow(dead_code))]
pub fn stop() {
    cortex_m::peripheral::NVIC::mask(interrupt::DMA1_DMA17);
    let s = sai1();
    ral::write_reg!(ral::sai, s, TCSR, 0);
    ral::write_reg!(ral::sai, s, RCSR, 0);
    // SAFETY: the eDMA registers of this module's channels (see `start`)
    let dma = unsafe { ral::dma::DMA::instance() };
    dma.CERQ.write(TX_CH as u8);
    dma.CERQ.write(RX_CH as u8);
}

/// Fill TX half `h` from RX half `h` (loopback) or the tone.
fn fill(h: usize, loopback: bool) {
    let tx = TX.ptr();
    let rx = RX.ptr();
    let mut peak = 0u32;
    for (i, tone) in TONE.iter().enumerate() {
        let w = h * HALF_WORDS + 2 * i;
        // SAFETY: half `h` of both buffers is not the DMA's now (module comment); in bounds
        unsafe {
            let (l, r) = (
                core::ptr::read_volatile(rx.add(w)),
                core::ptr::read_volatile(rx.add(w + 1)),
            );
            peak = peak.max(((l as i32) >> 8).unsigned_abs());
            let (ol, or) = if loopback {
                (l, r)
            } else {
                let t = tone.load(Relaxed);
                (t, t)
            };
            core::ptr::write_volatile(tx.add(w), ol);
            core::ptr::write_volatile(tx.add(w + 1), or);
        }
    }
    MIC_PEAK.fetch_max(peak, Relaxed);
}

#[imxrt_rt::interrupt]
fn DMA1_DMA17() {
    // SAFETY: eDMA status of channel RX_CH (see `start`)
    let dma = unsafe { ral::dma::DMA::instance() };
    let es = dma.ES.read();
    if es != 0 {
        DMA_ERROR.store(es, Relaxed);
        dma.CERR.write(RX_CH as u8);
    }
    dma.CINT.write(RX_CH as u8);
    // at the half interrupt CITER has counted down to half; at the end it is reloaded
    let citer = dma.TCD[RX_CH].TCD_CITER_ELINKNO.read() as usize & 0x7FFF;
    let done = if citer > HALF_WORDS { 1 } else { 0 };
    fill(done, LOOPBACK.load(Relaxed));
    HALVES.fetch_add(1, Relaxed);
}

/// SAI1's transmit and receive status (TCSR, RCSR), for the log: FEF (bit 18) is an underrun /
/// overrun.
pub fn status() -> (u32, u32) {
    let s = sai1();
    (
        ral::read_reg!(ral::sai, s, TCSR),
        ral::read_reg!(ral::sai, s, RCSR),
    )
}
