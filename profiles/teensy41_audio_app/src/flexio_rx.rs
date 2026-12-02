// SPDX-License-Identifier: AGPL-3.0-or-later
//! The pack's receive bit ports on FlexIO: the Si4463's RX_DATA_CLK (module GPIO1) clocks a
//! receive shifter that samples RX_DATA (module GPIO0): the rack's wires, inputs both.  The
//! pads and each port's FlexIO block are the pin map's (`pinmap.rs`; the bench `breadboard` map
//! puts radio A on FlexIO1, GPIO0 -> pin 2 = FXIO1_D04, GPIO1 -> pin 3 = FXIO1_D05).  The shape
//! is `flexio_loopback`'s receiver (a timer counting both clock edges, a word every 64,
//! bit-exact at 1 Mb/s, 2026-09-17), sampling on the shift clock's RISING edge.  The Pico pack
//! samples on the chip clock's falling edge (its rising edge never carried the sync word,
//! 2026-09-20), but FlexIO's input synchroniser delays the timer's shift clock against the data:
//! the first run with real radios (perfboard pack, 2026-10-12) sampled on the falling edge and
//! corrected ~4,600 bits/s with ~65 failed tags/s; on the rising edge, 0 in 3 min, both radios.
//!
//! The shifter holds one word while the next shifts in, 32 us at 996 kb/s.  An interrupt per
//! word lost one every ~40 s on the first run (2026-10-06, cause not found), so eDMA moves
//! the words, as the Pico's DMA does: a channel on the port's FlexIO request writes each into a
//! ring by destination modulo, its major loop four words long; its interrupt only wakes a
//! waiting reader.  [`FlexIoRx`] reads the ring the way the Pico pack's `BufferedRx` reads its DMA
//! ring (the same load shedding, the same 20 ms stall answer).
//!
//! A diversity pack (`diversity = true`) has a second port for radio B on the other FlexIO
//! block (`breadboard`: FlexIO2, RX_DATA -> pin 8 = FXIO2_D16, RX_DATA_CLK -> pin 6 =
//! FXIO2_D10), its own DMA channel on that block's request.  Not a second shifter of the same
//! block: a block's shifters share one DMAMUX request, so two channels could not tell them
//! apart.  Pin 6 is radio A's nIRQ on the rack's wiring; a diversity pack leaves that
//! unconnected (the stream never waits on it).

use crate::regs::{shiftctl, timcfg, timctl, EDGES_PER_WORD_M1, PIN_INPUT, TIMDEC_PIN_BOTH, TIMDIS_NEVER, TIMENA_ALWAYS, TIMOD_COUNTER16, TIMOUT_ZERO};
use crate::{hal, interrupt, ral};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::*};
use embassy_sync::waitqueue::AtomicWaker;
use crate::pinmap::{RxBData, RxBDclk, RxData, RxDclk, RX_BLOCK, RX_B_BLOCK};
use hal::iomuxc::{self, flexio as fxio_pin};
use ral::flexio::TIMCMP;

/// One port's wiring: its FlexIO block, the block's data and clock lines (the pin map's pads),
/// the eDMA channel and the block's DMAMUX source (RT1060 RM, table 4-3: FlexIO1 requests 0/1
/// are source 0, FlexIO2's source 1).
struct Wiring {
    block: u8,
    data_line: u32,
    clk_line: u32,
    dma_ch: usize,
    dma_source: u32,
}
const WIRING: [Wiring; 2] = [
    Wiring {
        block: RX_BLOCK,
        data_line: <RxData as fxio_pin::Pin<{ RX_BLOCK }>>::OFFSET as u32,
        clk_line: <RxDclk as fxio_pin::Pin<{ RX_BLOCK }>>::OFFSET as u32,
        dma_ch: 0,
        dma_source: RX_BLOCK as u32 - 1,
    },
    Wiring {
        block: RX_B_BLOCK,
        data_line: <RxBData as fxio_pin::Pin<{ RX_B_BLOCK }>>::OFFSET as u32,
        clk_line: <RxBDclk as fxio_pin::Pin<{ RX_B_BLOCK }>>::OFFSET as u32,
        dma_ch: 1,
        dma_source: RX_B_BLOCK as u32 - 1,
    },
];
// FlexIO1 and FlexIO2 (FlexIO3 has no DMA request), one block per port
const _: () = assert!(RX_BLOCK != RX_B_BLOCK && RX_BLOCK >= 1 && RX_BLOCK <= 2 && RX_B_BLOCK >= 1 && RX_B_BLOCK <= 2);
/// Ports in this image: radio B's only on a diversity pack (its ring is 8 KB of the DTCM).
pub const PORTS: usize = if crate::DIVERSITY { 2 } else { 1 };
const RX_SHIFTER: usize = 0;
const RX_TIMER: usize = 0;
const SMOD_RECEIVE: u32 = 1;
/// Sample on the rising edge of the shift clock (TIMPOL = 0; see the module notes).  Bench:
/// OSRF_PACK_RX_FALL (set at build) samples on the falling edge instead.
const SAMPLE_FALLING: u32 = if option_env!("OSRF_PACK_RX_FALL").is_some() { 1 } else { 0 };
const fn rx_shiftctl(data_line: u32) -> u32 {
    shiftctl(RX_TIMER as u32, SAMPLE_FALLING, PIN_INPUT, data_line, 0, SMOD_RECEIVE)
}
const RX_SHIFTCFG: u32 = 0;
const fn rx_timctl(clk_line: u32) -> u32 {
    timctl(0, 0, 0, PIN_INPUT, clk_line, 0, TIMOD_COUNTER16)
}
const RX_TIMCFG: u32 = timcfg(TIMOUT_ZERO, TIMDEC_PIN_BOTH, 0, TIMDIS_NEVER, TIMENA_ALWAYS, 0, 0);
const RX_TIMCMP: u32 = EDGES_PER_WORD_M1 << TIMCMP::CMP::offset;

/// Words in a ring: 2048 = 8 KB = 66 ms at 996 kb/s, above the reader's 1350-word shed
/// point (the Pico's ring is 4096; aligned to its size, as the DMA's destination modulo needs,
/// that did not fit the DTCM).  A power of two.
pub const RING_WORDS: usize = 2048;
#[repr(C, align(8192))]
struct Ring(core::cell::UnsafeCell<[u32; RING_WORDS]>);
const _: () = assert!(core::mem::align_of::<Ring>() == RING_WORDS * 4);
/// DTCM on the i.MX RT1062: from 0x2000_0000, at most all 16 FlexRAM banks (512 KB).
const DTCM_START: usize = 0x2000_0000;
const DTCM_MAX_BYTES: usize = 512 * 1024;
// SAFETY: the DMA writes ahead of its destination address, the reader reads behind it.  In
// DTCM, which the M7 does not cache (checked at the port's start).
unsafe impl Sync for Ring {}
static RINGS: [Ring; PORTS] = [const { Ring(core::cell::UnsafeCell::new([0; RING_WORDS])) }; PORTS];
/// Per port: the DMA's and the reader's free-running word positions (`osrf_stream::rx_ring`:
/// a ring index alone cannot tell a reader a lap behind from one a few words behind), words
/// skipped and not yet told to the phy, the reader's wake, whether it is waiting, and the stall
/// watch's verdict that nothing came for 20 ms.  `WR` is kept up by the DMA's major-loop
/// interrupt (every four words, far more often than the 2048-word lap) and by the reader.
static WR: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static RD: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static SKIPPED: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static WAKER: [AtomicWaker; 2] = [const { AtomicWaker::new() }; 2];
static WAITING: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
static STALLED: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
/// Bench, per port: words (counted four at a time), shifter overruns (a word lost: the DMA did
/// not read it in time), interrupts that found no major loop done, reader wakes, stall-watch
/// fires, zero-word reads handed to the phy, times the reader was jumped forward, and the
/// uptime (ms) of the last overrun.
pub static WORDS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
pub static OVERRUNS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
pub static IDLE_IRQS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
pub static WAKES: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
pub static STALL_FIRES: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
pub static READ_ZERO: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
pub static SHED: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
/// Bench, per port: sheds where the reader was a lap or more behind (its oldest words were
/// overwritten; skipped, never read).
pub static LAPS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
pub static OVERRUN_LAST_MS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
/// The reader's shed point and where a shed (or a lap) leaves it, in words behind the DMA:
/// ~130 blocks (45 ms) and ~30.
const SHED_ABOVE_WORDS: usize = 1350;
const SHED_TO_WORDS: usize = 310;
const _: () = assert!(SHED_TO_WORDS + osrf_stream::rx_ring::LAP_GUARD_WORDS < RING_WORDS && SHED_ABOVE_WORDS < RING_WORDS);
/// A waiting reader is woken every this many words (128 us): the DMA's major loop, as the
/// Pico's PIO raises its interrupt per four words (a wake per word ran the radio executor
/// 31 000 times a second).
const WAKE_EVERY: u16 = 4;

fn flexio(port: usize) -> &'static ral::flexio::RegisterBlock {
    // SAFETY: the port's FlexIO block's registers (FlexIO1 or FlexIO2); on the pack this module
    // is their only user
    unsafe {
        if WIRING[port].block == 1 {
            &*ral::flexio::FLEXIO1
        } else {
            &*ral::flexio::FLEXIO2
        }
    }
}

/// Bench (OSRF_PACK_PINPROBE=1): edges seen on port `port`'s data and clock lines by reading the
/// block's PIN register `reads` times in a row (~10 MHz on the peripheral bus), so a radio whose
/// pins toggle but whose words never arrive is told apart from one whose pins are quiet.
pub fn pin_edges(port: usize, reads: u32) -> (u32, u32) {
    let f = flexio(port);
    let (d, c) = (WIRING[port].data_line, WIRING[port].clk_line);
    let mut last = ral::read_reg!(ral::flexio, f, PIN);
    let (mut de, mut ce) = (0, 0);
    for _ in 0..reads {
        let now = ral::read_reg!(ral::flexio, f, PIN);
        let x = now ^ last;
        de += (x >> d) & 1;
        ce += (x >> c) & 1;
        last = now;
    }
    (de, ce)
}

/// The ring index port `port`'s DMA writes next: its channel's live destination address
/// (TCD n DADDR at 0x400E_9010 + 32 n; the HAL has no getter).
fn write_index(port: usize) -> usize {
    let tcd_daddr = (0x400E_9010 + 32 * WIRING[port].dma_ch) as *const u32;
    // SAFETY: a read of the channel's live destination address
    let daddr = unsafe { core::ptr::read_volatile(tcd_daddr) };
    (daddr.wrapping_sub(RINGS[port].0.get() as u32) / 4) as usize % RING_WORDS
}

/// Port `port`'s DMA's free-running write position, brought up to its live index.  With
/// interrupts off: the major-loop interrupt updates it too.
fn write_pos(port: usize) -> u32 {
    cortex_m::interrupt::free(|_| {
        let p = osrf_stream::rx_ring::extend(WR[port].load(Relaxed), write_index(port), RING_WORDS);
        WR[port].store(p, Relaxed);
        p
    })
}

fn note_overrun(port: usize) {
    let f = flexio(port);
    let err = ral::read_reg!(ral::flexio, f, SHIFTERR);
    if err != 0 {
        ral::write_reg!(ral::flexio, f, SHIFTERR, err);
        OVERRUNS[port].fetch_add(1, Relaxed);
        OVERRUN_LAST_MS[port].store(embassy_time::Instant::now().as_millis() as u32, Relaxed);
    }
}

/// FLEXIO1's interrupt: unused on the pack (the DMA takes the words); counts and clears an
/// error on the port on FlexIO1 if it ever runs.
#[inline(always)]
pub fn on_irq() {
    for port in 0..PORTS {
        if WIRING[port].block == 1 {
            note_overrun(port);
            IDLE_IRQS[port].fetch_add(1, Relaxed);
        }
    }
}

/// A port's DMA major-loop interrupt: four more words in its ring.
fn on_dma(port: usize) {
    // SAFETY: this handler only clears the channel's interrupt flag
    let ch = unsafe { hal::dma::DMA.channel(WIRING[port].dma_ch) };
    if !ch.is_interrupt() {
        IDLE_IRQS[port].fetch_add(1, Relaxed);
        return;
    }
    ch.clear_interrupt();
    write_pos(port);
    WORDS[port].fetch_add(WAKE_EVERY as u32, Relaxed);
    note_overrun(port);
    if WAITING[port].load(Relaxed) {
        WAKES[port].fetch_add(1, Relaxed);
        WAKER[port].wake();
    }
}
#[imxrt_rt::interrupt]
fn DMA0_DMA16() {
    on_dma(0);
}
#[imxrt_rt::interrupt]
fn DMA1_DMA17() {
    if PORTS > 1 {
        on_dma(1);
    }
}

/// Words port `port`'s DMA has written that its reader has not taken (at most a ring's worth:
/// beyond that they were overwritten).
pub fn fill(port: usize) -> usize {
    (write_pos(port).wrapping_sub(RD[port].load(Relaxed)) as usize).min(RING_WORDS)
}

/// The stall watch: a 20 ms tick that wakes a waiting reader with "no words" when nothing
/// came since the last tick (the radio's data clock stops without a signal, and the phy
/// re-arms the chip on a zero-word read; the Pico's `rx_stall_watch`).
#[embassy_executor::task]
pub async fn stall_watch() {
    let mut last = [0usize; 2];
    for (port, l) in last.iter_mut().enumerate().take(PORTS) {
        *l = write_index(port);
    }
    loop {
        embassy_time::Timer::after_millis(20).await;
        for port in 0..PORTS {
            let now = write_index(port);
            if now == last[port] && WAITING[port].load(Relaxed) {
                STALLED[port].store(true, Release);
                STALL_FIRES[port].fetch_add(1, Relaxed);
                WAKER[port].wake();
            }
            last[port] = now;
        }
    }
}

/// A FlexIO block's clock: PLL3 through the block's own dividers.
fn clock(block: u8, ccm: &mut ral::ccm::CCM, ccm_analog: &mut ral::ccm_analog::CCM_ANALOG) {
    use hal::ccm::{clock_gate, flexio1_clk, flexio2_clk};
    hal::ccm::analog::pll3::restart(ccm_analog);
    if block == 1 {
        clock_gate::flexio::<1>().set(ccm, clock_gate::OFF);
        flexio1_clk::set_selection(ccm, flexio1_clk::Selection::Pll3SwClk);
        flexio1_clk::set_predivider(ccm, crate::FLEXIO_PRED);
        flexio1_clk::set_divider(ccm, crate::FLEXIO_PODF);
        clock_gate::flexio::<1>().set(ccm, clock_gate::ON);
    } else {
        clock_gate::flexio::<2>().set(ccm, clock_gate::OFF);
        flexio2_clk::set_selection(ccm, flexio2_clk::Selection::Pll3SwClk);
        flexio2_clk::set_predivider(ccm, crate::FLEXIO_PRED);
        flexio2_clk::set_divider(ccm, crate::FLEXIO_PODF);
        clock_gate::flexio::<2>().set(ccm, clock_gate::ON);
    }
}

/// The receive side of a direct-mode bit port.
pub struct FlexIoRx {
    port: usize,
}

const IN: iomuxc::Config = iomuxc::Config::zero()
    .set_pull_keeper(Some(iomuxc::PullKeeper::Pulldown100k))
    .set_hysteresis(iomuxc::Hysteresis::Enabled);

impl FlexIoRx {
    /// Radio A's port: the pin map's `rx_data` / `rx_dclk` on FlexIO block [`RX_BLOCK`].
    pub fn new(
        rx_data: &mut RxData,
        rx_dclk: &mut RxDclk,
        ccm: &mut ral::ccm::CCM,
        ccm_analog: &mut ral::ccm_analog::CCM_ANALOG,
    ) -> Self {
        iomuxc::configure(rx_data, IN);
        iomuxc::configure(rx_dclk, IN);
        fxio_pin::prepare::<{ RX_BLOCK }, _>(rx_data);
        fxio_pin::prepare::<{ RX_BLOCK }, _>(rx_dclk);
        clock(RX_BLOCK, ccm, ccm_analog);
        Self::start(0, interrupt::DMA0_DMA16)
    }

    /// Radio B's port (a diversity pack): `rx_b_data` / `rx_b_dclk` on FlexIO block
    /// [`RX_B_BLOCK`].
    pub fn new_b(
        rx_data: &mut RxBData,
        rx_dclk: &mut RxBDclk,
        ccm: &mut ral::ccm::CCM,
        ccm_analog: &mut ral::ccm_analog::CCM_ANALOG,
    ) -> Self {
        assert!(PORTS > 1, "radio B's port needs a diversity image");
        iomuxc::configure(rx_data, IN);
        iomuxc::configure(rx_dclk, IN);
        fxio_pin::prepare::<{ RX_B_BLOCK }, _>(rx_data);
        fxio_pin::prepare::<{ RX_B_BLOCK }, _>(rx_dclk);
        clock(RX_B_BLOCK, ccm, ccm_analog);
        Self::start(1, interrupt::DMA1_DMA17)
    }

    /// The shifter, its timer, and the DMA channel into the ring; then the wake interrupt.
    fn start(port: usize, irq: interrupt) -> Self {
        // the DMA writes the ring behind the data cache's back: it must be in DTCM (uncached),
        // never in OCRAM behind the cache (the build's FlexRAM split puts .bss there today)
        let ring = RINGS[port].0.get() as usize;
        assert!(
            (DTCM_START..DTCM_START + DTCM_MAX_BYTES).contains(&ring) && (DTCM_START..=DTCM_START + DTCM_MAX_BYTES).contains(&(ring + RING_WORDS * 4)),
            "flexio_rx: the receive ring is not in DTCM"
        );
        let w = &WIRING[port];
        let f = flexio(port);
        ral::write_reg!(ral::flexio, f, CTRL, SWRST: 1);
        ral::write_reg!(ral::flexio, f, CTRL, 0);
        ral::write_reg!(ral::flexio, f, CTRL, FLEXEN: 1);
        ral::write_reg!(ral::flexio, f, SHIFTCFG[RX_SHIFTER], RX_SHIFTCFG);
        ral::write_reg!(ral::flexio, f, SHIFTCTL[RX_SHIFTER], rx_shiftctl(w.data_line));
        ral::write_reg!(ral::flexio, f, TIMCMP[RX_TIMER], RX_TIMCMP);
        ral::write_reg!(ral::flexio, f, TIMCFG[RX_TIMER], RX_TIMCFG);
        ral::write_reg!(ral::flexio, f, TIMCTL[RX_TIMER], rx_timctl(w.clk_line));
        ral::write_reg!(ral::flexio, f, SHIFTERR, 0xF);
        // the shifter's status flag requests the DMA, not an interrupt
        ral::write_reg!(ral::flexio, f, SHIFTSIEN, 0);
        ral::write_reg!(ral::flexio, f, SHIFTEIEN, 0);
        {
            use hal::dma::channel::{self, Configuration};
            // SAFETY: the channel is this port's alone; the source is its FlexIO's receive
            // buffer register, the destination its ring, both static
            unsafe {
                let mut ch = hal::dma::DMA.channel(w.dma_ch);
                ch.disable();
                ch.reset();
                channel::set_source_hardware(&mut ch, core::ptr::addr_of!(f.SHIFTBUFBIS[RX_SHIFTER]) as *const u32);
                channel::set_destination_circular_buffer(&mut ch, &mut *RINGS[port].0.get());
                ch.set_minor_loop_bytes(4);
                ch.set_transfer_iterations(WAKE_EVERY);
                ch.set_disable_on_completion(false);
                ch.set_interrupt_on_completion(true);
                ch.set_channel_configuration(Configuration::enable(w.dma_source));
                let at = write_index(port) as u32;
                WR[port].store(at, Relaxed);
                RD[port].store(at, Relaxed);
                ch.enable();
            }
        }
        ral::write_reg!(ral::flexio, f, SHIFTSDEN, 1 << RX_SHIFTER);
        // the wake only: level with the DAC's refill, above every executor
        // SAFETY: priority of an interrupt only this module's handler serves; then unmasked
        unsafe {
            let mut cp = cortex_m::Peripherals::steal();
            cp.NVIC.set_priority(irq, crate::pack::PRIO_PORT_WAKE);
            cortex_m::peripheral::NVIC::unmask(irq);
        }
        FlexIoRx { port }
    }
}

impl osrf_stream::phy::BitPort for FlexIoRx {
    type Error = core::convert::Infallible;
    async fn write(&mut self, _words: &[u32]) -> Result<(), Self::Error> {
        core::future::pending().await // receive-only port
    }
    fn lag_words(&self) -> usize {
        fill(self.port)
    }
    fn take_skipped(&mut self) -> u32 {
        SKIPPED[self.port].swap(0, Relaxed)
    }
    async fn read(&mut self, words: &mut [u32]) -> Result<usize, Self::Error> {
        if words.is_empty() {
            return Ok(0);
        }
        let port = self.port;
        core::future::poll_fn(|cx| {
            let wr = write_pos(port);
            let rd = RD[port].load(Relaxed);
            // Load shedding (the Pico's): a reader more than ~130 blocks (45 ms) behind the air
            // is starving on bad blocks; drop to ~30 blocks so its playout anchor and the
            // packet-handler re-arm stay near the air.  A reader a lap or more behind (its
            // oldest words overwritten) is moved on the same way, never handed the overwritten
            // words; the words skipped go to the phy (`take_skipped`), whose deframer drops
            // the block they cut.
            let plan = osrf_stream::rx_ring::plan(wr, rd, words.len(), RING_WORDS, SHED_ABOVE_WORDS, SHED_TO_WORDS);
            if plan.skipped > 0 {
                SHED[port].fetch_add(1, Relaxed);
                if plan.lapped {
                    LAPS[port].fetch_add(1, Relaxed);
                }
                SKIPPED[port].fetch_add(plan.skipped, Relaxed);
                RD[port].store(plan.start, Relaxed);
            }
            let head = plan.start as usize % RING_WORDS;
            let fill = wr.wrapping_sub(plan.start) as usize;
            if port == 0 {
                osrf_audio_runtime::PORT_LAG_MAX_WORDS.fetch_max(fill as u32, Relaxed);
                if fill > 100 {
                    let st = osrf_audio_runtime::AD_STATE.load(Relaxed) as usize;
                    osrf_audio_runtime::AD_LAG_BY_STATE[st.min(5)].fetch_add(1, Relaxed);
                }
            }
            let n = plan.n;
            let ring = RINGS[port].0.get();
            for (k, wd) in words[..n].iter_mut().enumerate() {
                // SAFETY: below the DMA's write index, within the ring's last lap
                *wd = unsafe { core::ptr::read_volatile((*ring).as_ptr().add(head.wrapping_add(k) % RING_WORDS)) };
            }
            if n > 0 {
                RD[port].store(plan.start.wrapping_add(n as u32), Relaxed);
                WAITING[port].store(false, Relaxed);
                core::task::Poll::Ready(Ok(n))
            } else if STALLED[port].swap(false, AcqRel) {
                WAITING[port].store(false, Relaxed);
                READ_ZERO[port].fetch_add(1, Relaxed);
                core::task::Poll::Ready(Ok(0))
            } else {
                WAKER[port].register(cx.waker());
                WAITING[port].store(true, Relaxed);
                // a word may have landed between the check and the arming; the interrupt
                // wakes on a 4-word boundary, so look again rather than sleep past one
                if write_index(port) != head {
                    cx.waker().wake_by_ref();
                }
                core::task::Poll::Pending
            }
        })
        .await
    }
}
