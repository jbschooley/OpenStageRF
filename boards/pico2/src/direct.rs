// SPDX-License-Identifier: AGPL-3.0-or-later
//! PIO bit port for the Si4463's direct mode: the chip clocks the bits,
//! one state machine on PIO1 shifts them in or out, DMA moves 32-bit
//! words.  Implements [`osrf_stream::phy::BitPort`] for the stream
//! adapter.
//!
//! Wiring: chip GPIO0 = data on Pico GPIO 0, chip GPIO1 = clock on Pico
//! GPIO 1 (consecutive, as the PIO `wait pin` addressing needs).  A unit
//! is a transmitter or a receiver, so [`DirectParts`] is turned into one
//! [`DirectTx`] or one [`DirectRx`] at start-up.
//!
//! Untested on hardware as of 2026-09-10.  Edges assumed: the chip
//! samples `TX_DATA` on the rising edge of `TX_DATA_CLK` (the port
//! changes the pin after the falling edge), and `RX_DATA` is valid on the
//! rising edge of `RX_DATA_CLK`.  Both are the first thing to check with
//! a scope; each is one `wait` swap in the program if wrong.

use embassy_rp::dma::{AnyChannel, Channel};
use embassy_rp::gpio::Pull;
use embassy_rp::peripherals::{PIN_0, PIN_1, PIN_2, PIN_27, PIN_3, PIO1};
use embassy_rp::pio::{
    Common, Config, Direction, FifoJoin, Pin, ShiftConfig, ShiftDirection, StateMachine,
};
use embassy_rp::Peri;
use fixed::traits::ToFixed;
use osrf_stream::phy::BitPort;

/// Bit rate the loopback clock runs at: the `dual` carrier's.
pub const LOOP_BIT_RATE: u32 = osrf_stream::DUAL_994K.air_bits_per_second();

/// Words a receive read pulls at a time: 4 × 32 bits = 128 µs at 1 Mb/s.
const RX_CHUNK: usize = 4;

pub struct DirectParts {
    common: Common<'static, PIO1>,
    sm: StateMachine<'static, PIO1, 0>,
    dma: Peri<'static, AnyChannel>,
    data: Peri<'static, PIN_0>,
    clk: Peri<'static, PIN_1>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum DirectError {
    /// `read` on a transmit port or `write` on a receive port.
    WrongDirection,
}

impl DirectParts {
    pub fn new(
        common: Common<'static, PIO1>,
        sm: StateMachine<'static, PIO1, 0>,
        dma: Peri<'static, impl Channel>,
        data: Peri<'static, PIN_0>,
        clk: Peri<'static, PIN_1>,
    ) -> Self {
        DirectParts {
            common,
            sm,
            dma: dma.into(),
            data,
            clk,
        }
    }

    /// Transmitter: data out on the chip's clock.
    pub fn into_tx(mut self) -> DirectTx {
        let data = self.common.make_pio_pin(self.data);
        let clk = self.common.make_pio_pin(self.clk);
        let sm = tx_program(&mut self.common, self.sm, &data, &clk);
        DirectTx {
            sm,
            dma: self.dma,
            _keep: Keep::new(Some(self.common), [Some(data), Some(clk), None]),
            _clk_sm: None,
        }
    }

    /// Receiver: data in on the chip's recovered clock.
    pub fn into_rx(mut self) -> DirectRx {
        let mut data = self.common.make_pio_pin(self.data);
        let clk = self.common.make_pio_pin(self.clk);
        let sm = rx_program(&mut self.common, self.sm, &mut data, &clk);
        DirectRx {
            sm,
            dma: self.dma,
            _keep: Keep::new(Some(self.common), [Some(data), Some(clk), None]),
        }
    }

    /// Bench capture: both pins sampled at a fixed 16 MHz (16 samples per
    /// 1 Mb/s bit), two bits per sample (bit 1 = clock, bit 0 = data),
    /// 16 samples per word, oldest in the top bits.  For looking at the
    /// chip's RX_DATA / RX_DATA_CLK timing on the host.
    pub fn into_oversample(mut self) -> Oversampler {
        let mut data = self.common.make_pio_pin(self.data);
        let clk = self.common.make_pio_pin(self.clk);
        data.set_pull(Pull::Down);
        let prg = pio::pio_asm!(
            ".wrap_target",
            "    in pins, 2",
            ".wrap",
        );
        let loaded = self.common.load_program(&prg.program);
        let mut cfg = Config::default();
        cfg.use_program(&loaded, &[]);
        cfg.set_in_pins(&[&data, &clk]);
        cfg.shift_in = ShiftConfig {
            threshold: 32,
            direction: ShiftDirection::Left,
            auto_fill: true,
        };
        cfg.fifo_join = FifoJoin::RxOnly;
        // system clock / divider = 16 MHz
        cfg.clock_divider = (embassy_rp::clocks::clk_sys_freq() as f32 / 16_000_000.0).to_fixed();
        self.sm.set_config(&cfg);
        self.sm.set_pin_dirs(Direction::In, &[&data, &clk]);
        self.sm.set_enable(true);
        Oversampler {
            sm: self.sm,
            dma: self.dma,
            _keep: Keep::new(Some(self.common), [Some(data), Some(clk), None]),
        }
    }

    /// Bench without a radio: this state machine transmits on GPIO 0/1,
    /// a second one receives on GPIO 2/3, and a third generates the bit
    /// clock on GPIO 27.  Jumper **27 → 1**, **27 → 3** and **0 → 2**.
    pub fn into_loopback(mut self, extra: LoopParts) -> (DirectTx, DirectRx<1>) {
        let data = self.common.make_pio_pin(self.data);
        let clk = self.common.make_pio_pin(self.clk);
        let tx_sm = tx_program(&mut self.common, self.sm, &data, &clk);
        let mut rx_data = self.common.make_pio_pin(extra.rx_data);
        let rx_clk = self.common.make_pio_pin(extra.rx_clk);
        let rx_sm = rx_program(&mut self.common, extra.rx_sm, &mut rx_data, &rx_clk);
        // Clock: toggle a pin, two instructions per period, divider set
        // for the bit rate.
        let clk_out = self.common.make_pio_pin(extra.clk_out);
        let prg = pio::pio_asm!(
            ".wrap_target",
            "    set pins, 1",
            "    set pins, 0",
            ".wrap",
        );
        let loaded = self.common.load_program(&prg.program);
        let mut cfg = Config::default();
        cfg.use_program(&loaded, &[]);
        cfg.set_set_pins(&[&clk_out]);
        cfg.clock_divider =
            (embassy_rp::clocks::clk_sys_freq() as f32 / (2.0 * LOOP_BIT_RATE as f32)).to_fixed();
        let mut clk_sm = extra.clk_sm;
        clk_sm.set_config(&cfg);
        clk_sm.set_pin_dirs(Direction::Out, &[&clk_out]);
        clk_sm.set_enable(true);
        (
            DirectTx {
                sm: tx_sm,
                dma: self.dma,
                _keep: Keep::new(Some(self.common), [Some(data), Some(clk), Some(clk_out)]),
                _clk_sm: Some(clk_sm),
            },
            DirectRx {
                sm: rx_sm,
                dma: extra.dma.into(),
                _keep: Keep::new(None, [Some(rx_data), Some(rx_clk), None]),
            },
        )
    }
}

/// The second receive port for a diversity pack: state machine 1 on
/// GPIO 2 (data) and 3 (clock), the second radio's direct-mode pins.
pub struct DiversityParts {
    pub rx_sm: StateMachine<'static, PIO1, 1>,
    pub dma: Peri<'static, AnyChannel>,
    pub rx_data: Peri<'static, PIN_2>,
    pub rx_clk: Peri<'static, PIN_3>,
}

impl DirectParts {
    /// Two receive ports: branch A on GPIO 0/1, branch B on GPIO 2/3.
    pub fn into_rx_pair(mut self, extra: DiversityParts) -> (DirectRx<0>, DirectRx<1>) {
        let mut data = self.common.make_pio_pin(self.data);
        let clk = self.common.make_pio_pin(self.clk);
        let sm_a = rx_program(&mut self.common, self.sm, &mut data, &clk);
        let mut data_b = self.common.make_pio_pin(extra.rx_data);
        let clk_b = self.common.make_pio_pin(extra.rx_clk);
        let sm_b = rx_program(&mut self.common, extra.rx_sm, &mut data_b, &clk_b);
        (
            DirectRx {
                sm: sm_a,
                dma: self.dma,
                _keep: Keep::new(Some(self.common), [Some(data), Some(clk), None]),
            },
            DirectRx {
                sm: sm_b,
                dma: extra.dma,
                _keep: Keep::new(None, [Some(data_b), Some(clk_b), None]),
            },
        )
    }
}

/// The second port and the clock generator for [`DirectParts::into_loopback`].
pub struct LoopParts {
    pub rx_sm: StateMachine<'static, PIO1, 1>,
    pub clk_sm: StateMachine<'static, PIO1, 2>,
    pub dma: Peri<'static, AnyChannel>,
    pub rx_data: Peri<'static, PIN_2>,
    pub rx_clk: Peri<'static, PIN_3>,
    pub clk_out: Peri<'static, PIN_27>,
}

/// IN base = clock; OUT base = data.  Change the data after the falling
/// edge so it is stable at the rising edge the chip samples.
fn tx_program<const SM: usize>(
    common: &mut Common<'static, PIO1>,
    mut sm: StateMachine<'static, PIO1, SM>,
    data: &Pin<'static, PIO1>,
    clk: &Pin<'static, PIO1>,
) -> StateMachine<'static, PIO1, SM> {
    let prg = pio::pio_asm!(
        ".wrap_target",
        "    wait 0 pin 0",
        "    out pins, 1",
        "    wait 1 pin 0",
        ".wrap",
    );
    let loaded = common.load_program(&prg.program);
    let mut cfg = Config::default();
    cfg.use_program(&loaded, &[]);
    cfg.set_in_pins(&[clk]);
    cfg.set_out_pins(&[data]);
    cfg.shift_out = ShiftConfig {
        threshold: 32,
        direction: ShiftDirection::Left,
        auto_fill: true,
    };
    cfg.fifo_join = FifoJoin::TxOnly;
    sm.set_config(&cfg);
    sm.set_pin_dirs(Direction::In, &[clk]);
    sm.set_pin_dirs(Direction::Out, &[data]);
    sm.set_enable(true);
    sm
}

/// IN base = data; the clock is the next GPIO up.  Sample on the falling edge.
/// Both pins go in the IN group: the HAL sets the RP2350's IN_COUNT to the
/// group's size, and any pin past it reads as 0 (so `wait 1 pin 1` on the
/// clock never returned with only the data pin in the group).
fn rx_program<const SM: usize>(
    common: &mut Common<'static, PIO1>,
    mut sm: StateMachine<'static, PIO1, SM>,
    data: &mut Pin<'static, PIO1>,
    clk: &Pin<'static, PIO1>,
) -> StateMachine<'static, PIO1, SM> {
    data.set_pull(Pull::Down);
    // Sample on the FALLING edge of RX_DATA_CLK: with the rising edge (2026-09-10's assumption) the
    // bits came in at the right rate but never carried the sync word (2026-09-20 bench, Teensy rack).
    // Every 4 words (128 us at 996 kb/s) the machine raises its IRQ flag 0: a reader asleep
    // on the DMA ring is woken per chunk, not per word (2026-09-28).  The counters run
    // between clock edges; at 1 Mb/s the machine has ~190 cycles per bit for them.
    let prg = pio::pio_asm!(
        ".wrap_target",
        "    set y, 3",
        "word:",
        "    set x, 31",
        "bit:",
        "    wait 0 pin 1",
        "    in pins, 1",
        "    wait 1 pin 1",
        "    jmp x-- bit",
        "    jmp y-- word",
        "    irq nowait 0",
        ".wrap",
    );
    let loaded = common.load_program(&prg.program);
    let mut cfg = Config::default();
    cfg.use_program(&loaded, &[]);
    cfg.set_in_pins(&[data, clk]);
    cfg.shift_in = ShiftConfig {
        threshold: 32,
        direction: ShiftDirection::Left,
        auto_fill: true,
    };
    cfg.fifo_join = FifoJoin::RxOnly;
    sm.set_config(&cfg);
    sm.set_pin_dirs(Direction::In, &[data, clk]);
    sm.set_enable(true);
    sm
}

/// The PIO block handle and the pin handles a port was built from.  The HAL
/// returns a pin to the null function once its `Common` and every `Pin`
/// for it are dropped, so a port that let them go at the end of its
/// constructor ran on unassigned pins (found on the loopback bench,
/// 2026-09-13: every direct-mode pin read back as function 31).
pub struct Keep {
    _common: Option<Common<'static, PIO1>>,
    _pins: [Option<Pin<'static, PIO1>>; 3],
}

impl Keep {
    fn new(common: Option<Common<'static, PIO1>>, pins: [Option<Pin<'static, PIO1>>; 3]) -> Self {
        Keep {
            _common: common,
            _pins: pins,
        }
    }
}

pub struct DirectTx {
    sm: StateMachine<'static, PIO1, 0>,
    dma: Peri<'static, AnyChannel>,
    _keep: Keep,
    /// The loopback bench's clock generator: dropping a state machine
    /// disables it, so the transmitter owns it.
    _clk_sm: Option<StateMachine<'static, PIO1, 2>>,
}

/// See [`DirectParts::into_oversample`].
pub struct Oversampler {
    sm: StateMachine<'static, PIO1, 0>,
    dma: Peri<'static, AnyChannel>,
    _keep: Keep,
}

impl Oversampler {
    /// Fill `words` with consecutive samples (the FIFO is drained first so
    /// the capture is contiguous from the first word).
    pub async fn capture(&mut self, words: &mut [u32]) {
        self.sm.set_enable(false);
        self.sm.clear_fifos();
        self.sm.restart();
        self.sm.set_enable(true);
        self.sm.rx().dma_pull(self.dma.reborrow(), words, false).await;
    }
}

/// State machine 0 on a pack; 1 in the loopback bench.
pub struct DirectRx<const SM: usize = 0> {
    sm: StateMachine<'static, PIO1, SM>,
    dma: Peri<'static, AnyChannel>,
    _keep: Keep,
}

/// Words in a [`RxRing`]: 4096 = 16 KB = 131 ms at 996 kb/s.
pub const RX_RING_WORDS: usize = 4096;

/// A receive ring the DMA fills on its own -- endless mode, the write address
/// wrapping at the buffer -- so the reader takes words straight from it: no
/// task, no wake and no copy per chunk (the pump task that did this cost
/// ~12 us per 8-word chunk, 9 % of the pack's core, 2026-09-28).  16 KB
/// aligned: the DMA's ring wrap is an address mask.
#[repr(C, align(16384))]
pub struct RxRing(core::cell::UnsafeCell<[u32; RX_RING_WORDS]>);

// SAFETY: the DMA is the only writer and the reader only reads (volatile); an immutable
// static of plain data would land in flash, where the DMA's writes go nowhere (2026-09-28).
unsafe impl Sync for RxRing {}

impl RxRing {
    pub const fn new() -> Self {
        RxRing(core::cell::UnsafeCell::new([0; RX_RING_WORDS]))
    }
    /// The ring's first word, for the DMA and index arithmetic.
    pub fn base(&self) -> *const u32 {
        self.0.get() as *const u32
    }
    /// The word at `i` as the DMA left it (the core has no data cache; a
    /// volatile read keeps the compiler from hoisting it).
    #[inline(always)]
    pub fn word(&self, i: usize) -> u32 {
        unsafe { core::ptr::read_volatile(self.base().add(i % RX_RING_WORDS)) }
    }
}

/// Where the DMA channel `ch` will write next, as a word index into `ring`.
pub fn ring_write_index(ch: u8, ring: &RxRing) -> usize {
    let w = rp_pac::DMA.ch(ch as usize).write_addr().read();
    ((w.wrapping_sub(ring.base() as u32)) / 4) as usize % RX_RING_WORDS
}

/// Bench: the ring DMA channel's control, read and write addresses and count, and PIO1's
/// FSTAT and FDEBUG, raw.
pub fn ring_dma_regs(ch: u8) -> [u32; 6] {
    let c = rp_pac::DMA.ch(ch as usize);
    [
        c.ctrl_trig().read().0,
        c.read_addr().read(),
        c.write_addr().read(),
        c.trans_count().read().0,
        rp_pac::PIO1.fstat().read().0,
        rp_pac::PIO1.fdebug().read().0,
    ]
}

/// Disarm the chunk interrupt (the machine's IRQ flag 0) on PIO1's second
/// line and clear the flag: the handler does this first thing; the reader
/// re-arms before it sleeps.
pub fn rx_irq_disarm() {
    rp_pac::PIO1.irqs(1).inte().modify(|w| w.set_sm0(false));
    rp_pac::PIO1.irq().write(|w| w.0 = 1); // clears flag 0
}

impl<const SM: usize> DirectRx<SM> {
    /// Start the endless DMA from the state machine's RX FIFO into `ring`.
    /// The DMA's write index ([`ring_write_index`]) is the reader's tail.
    pub fn start_ring(&mut self, ring: &'static RxRing) {
        // zeroed here, not at boot: the board's memory.x puts a ring in `.osrf_rxring`
        // (NOLOAD) to keep its alignment out of .bss
        for i in 0..RX_RING_WORDS {
            unsafe { core::ptr::write_volatile((ring.base() as *mut u32).add(i), 0) };
        }
        let ch = rp_pac::DMA.ch(self.dma.number() as usize);
        ch.read_addr().write_value(rp_pac::PIO1.rxf(SM).as_ptr() as u32);
        ch.write_addr().write_value(ring.base() as u32);
        ch.trans_count().write(|w| {
            w.set_mode(rp_pac::dma::vals::TransCountMode::ENDLESS);
            w.set_count(0x0FFF_FFFF);
        });
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
        let mut ctrl = rp_pac::dma::regs::CtrlTrig(0);
        ctrl.set_treq_sel(rp_pac::dma::vals::TreqSel::from(rp_pac::dma::vals::TreqSel::PIO1_RX0 as u8 + SM as u8));
        ctrl.set_data_size(rp_pac::dma::vals::DataSize::SIZE_WORD);
        ctrl.set_incr_read(false);
        ctrl.set_incr_write(true);
        ctrl.set_ring_sel(true); // the wrap applies to the write address
        ctrl.set_ring_size(14); // 2^14 bytes = the ring
        ctrl.set_chain_to(self.dma.number());
        ctrl.set_en(true);
        ch.ctrl_trig().write_value(ctrl);
    }
    /// The DMA channel feeding the ring (for [`ring_write_index`]).
    pub fn dma_channel(&self) -> u8 {
        self.dma.number()
    }
    /// Arm the chunk interrupt on PIO1's second line: the machine's next IRQ
    /// flag 0 (every 4 words) raises `PIO1_IRQ_1` once (the handler disarms it).
    pub fn arm_rx_irq(&self) {
        rp_pac::PIO1.irq().write(|w| w.0 = 1); // a flag already up would fire at once
        rp_pac::PIO1.irqs(1).inte().modify(|w| w.set_sm0(true));
    }
}

impl BitPort for DirectTx {
    type Error = DirectError;
    /// Returns once the words are queued (the FIFO is 8 words deep), so
    /// the state machine's drain rate is the back-pressure.
    async fn write(&mut self, words: &[u32]) -> Result<(), DirectError> {
        self.sm
            .tx()
            .dma_push(self.dma.reborrow(), words, false)
            .await;
        Ok(())
    }
    async fn read(&mut self, _words: &mut [u32]) -> Result<usize, DirectError> {
        Err(DirectError::WrongDirection)
    }
}

impl<const SM: usize> DirectRx<SM> {
    /// Bench: empty the FIFO and restart the state machine so a capture
    /// starts from now (a port left unread stalls with a full FIFO).
    pub fn restart(&mut self) {
        self.sm.set_enable(false);
        self.sm.clear_fifos();
        self.sm.restart();
        self.sm.set_enable(true);
    }
    /// Bench: one DMA transfer of the whole slice (no chunking).
    pub async fn read_all(&mut self, words: &mut [u32]) {
        self.sm.rx().dma_pull(self.dma.reborrow(), words, false).await;
    }
    /// Whether the state machine stalled on a full receive FIFO since the
    /// last call (bits were lost); clears the flag.
    pub fn stalled(&mut self) -> bool {
        self.sm.rx().stalled()
    }
}

/// Bench: the longest gap between two receive-port reads and how many gaps
/// exceeded the PIO FIFO's depth (8 words = 256 us at 1 Mb/s: a longer gap
/// stalls the state machine and loses bits).
pub static RX_READ_GAP_MAX_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static RX_READ_GAPS_OVER_FIFO: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static RX_LAST_READ: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

impl<const SM: usize> BitPort for DirectRx<SM> {
    type Error = DirectError;
    async fn write(&mut self, _words: &[u32]) -> Result<(), DirectError> {
        Err(DirectError::WrongDirection)
    }
    /// Reads up to [`RX_CHUNK`] words, waiting for them to arrive.
    async fn read(&mut self, words: &mut [u32]) -> Result<usize, DirectError> {
        let n = words.len().min(RX_CHUNK);
        if n == 0 {
            return Ok(0);
        }
        {
            use core::sync::atomic::Ordering::Relaxed;
            let now = embassy_time::Instant::now().as_micros() as u32;
            let last = RX_LAST_READ.swap(now, Relaxed);
            if last != 0 {
                let gap = now.wrapping_sub(last);
                RX_READ_GAP_MAX_US.fetch_max(gap, Relaxed);
                if gap > 256 {
                    RX_READ_GAPS_OVER_FIFO.fetch_add(1, Relaxed);
                }
            }
        }
        self.sm
            .rx()
            .dma_pull(self.dma.reborrow(), &mut words[..n], false)
            .await;
        Ok(n)
    }
}
