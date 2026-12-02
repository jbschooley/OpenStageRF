// SPDX-License-Identifier: AGPL-3.0-or-later
//! L1 of `BRINGUP_PLAN.md`: USB CDC-ACM as the configuration channel.
//!
//! One USB device, two CDC-ACM functions (composite with IADs):
//!
//! - **port 0 "osrf log"**: `defmt` frames, exactly what `imxrt-log` sends,
//!   so `defmt-print -e <elf>` on it keeps working;
//! - **port 1 "osrf config"**: a line-oriented text protocol (`help`,
//!   `version`, `uptime`, `echo ...`, `log ...`, `stats`), CR/LF terminated,
//!   `> ` prompt.
//!
//! # Why a composite device and not imxrt-log plus something
//!
//! `imxrt-log`'s USB backend builds the whole `UsbDevice` itself with one
//! `CdcAcmClass` and hands back only a `Poller`; there is no way to add a
//! second function to the device it owns, and USB1 is the Teensy's only USB
//! device port.  The choices were therefore: (a) keep imxrt-log on USB and
//! put the command channel on LPUART6 (Teensy pins 0 = RX1 / 1 = TX1), or
//! (b) build the device here from the same stack imxrt-log uses (`imxrt-usbd`
//! 0.4 bus, `usb-device` 0.3, `usbd-serial` 0.2) with two CDC ports and feed
//! the log port from a hand-rolled `defmt` global logger over a `bbqueue`
//! ring (`defmt-bbq` would do this but pins defmt 0.3; the workspace is on
//! defmt 1.0).  (b) keeps everything on the one cable and is what this binary
//! does; (a) stays the fallback if a host is unhappy with the composite.
//!
//! The device is polled from the main loop with USB interrupts off, the mode
//! this board has proven for imxrt-log; `bus.configure()` is called once the
//! host has configured the device (imxrt-usbd requires it).  Full speed
//! (`Speed::LowFull`), as the bsp's own USB logging example chooses for host
//! compatibility.
//!
//! # Descriptor tree this binary emits (usb-device 0.3 + usbd-serial 0.2)
//!
//! ```text
//! Device: bcdUSB 2.10, class EF / sub 02 / proto 01 (IAD composite), bMaxPacketSize0 64,
//!         VID 5824 PID 27dd, strings: manufacturer/product/serial
//! Configuration 1 (bus powered, 500 mA):
//!   IAD: first 0, count 2, class 02 sub 02 proto 00
//!   Interface 0 (alt 0): class 02 sub 02 proto 00, iInterface "osrf log (defmt)"
//!     CS Header (bcdCDC 1.10), CS ACM (caps 0x00), CS Union (0 -> 1), CS Call Mgmt (caps 0, data 1)
//!     EP interrupt IN, 8 bytes
//!   Interface 1 (alt 0): class 0A, EP bulk IN 64, EP bulk OUT 64
//!   IAD: first 2, count 2, class 02 sub 02 proto 00
//!   Interface 2: as interface 0, iInterface "osrf config"
//!   Interface 3: as interface 1
//! ```
//!
//! Against PJRC's Teensyduino "Dual Serial" (`usb_desc.c`, known to give two
//! ports on macOS) the only differences are bFunctionProtocol/
//! bInterfaceProtocol 00 vs 01, ACM capabilities 00 vs 06, Call Management
//! capabilities 00 vs 01, and the functional-descriptor order; usbd-serial
//! hard-codes those, and its protocol-00 layout is what the picoprobe-style
//! composites that macOS does accept use.
//!
//! # Why the first two revisions enumerated but got no port (root cause)
//!
//! usb-device's control-transfer buffer is **128 bytes** unless its
//! `control-buffer-256` feature is enabled; the two-CDC configuration
//! descriptor is **141 bytes** (reconstructed byte-for-byte from usb-device
//! 0.3.2 `descriptor.rs` + usbd-serial 0.2.2 `cdc_acm.rs`; every `bLength`
//! walks to `wTotalLength` = 0x008d), so `GET_DESCRIPTOR(CONFIGURATION)`
//! overflowed the writer and was STALLed.  Device descriptor and strings are
//! short and came through -- exactly what `ioreg` showed: a device node with
//! class EF/02/01 and strings, and no `IOUSBHostInterface` at all.  imxrt-log's
//! single-function descriptor is 67 bytes and fits, which is why that device
//! gets a port.  The Cargo.toml of this crate now enables the feature.  The
//! descriptor bytes (offset: bytes):
//!
//! ```text
//!   0: 09 02 8d 00 04 01 00 80 fa          configuration: 141 bytes, 4 interfaces, bus powered, 500 mA
//!   9: 08 0b 00 02 02 02 00 00             IAD: interfaces 0-1, class 02/02/00
//!  17: 09 04 00 00 01 02 02 00 04          interface 0, 1 endpoint, CDC/ACM/00, iInterface 4
//!  26: 05 24 00 10 01                      CS header, bcdCDC 1.10
//!  31: 04 24 02 00                         CS ACM, capabilities 0
//!  35: 05 24 06 00 01                      CS union 0 -> 1
//!  40: 05 24 01 00 01                      CS call management, data interface 1
//!  45: 07 05 81 03 08 00 ff                EP1 IN interrupt, 8 bytes
//!  52: 09 04 01 00 02 0a 00 00 00          interface 1, 2 endpoints, CDC data
//!  61: 07 05 82 02 40 00 00                EP2 IN bulk 64
//!  68: 07 05 02 02 40 00 00                EP2 OUT bulk 64
//!  75: 08 0b 02 02 02 02 00 00             IAD: interfaces 2-3
//!  83: 09 04 02 00 01 02 02 00 05          interface 2 (iInterface 5) ... same shape ...
//! 111: 07 05 83 03 08 00 ff                EP3 IN interrupt
//! 118: 09 04 03 00 02 0a 00 00 00          interface 3
//! 127: 07 05 84 02 40 00 00                EP4 IN bulk 64
//! 134: 07 05 04 02 40 00 00                EP4 OUT bulk 64
//! ```
//!
//! `SECOND_PORT = false` builds the single-function variant (67 bytes, the
//! imxrt-log shape plus IAD) for bisecting on the host if ever needed.
//!
//! Status: builds for `thumbv7em-none-eabihf`.  Revisions 1 and 2 enumerated
//! on macOS 15 with no port (see above); this revision has NOT yet run.  The
//! LPUART6 fallback is `uart_config`.

#![no_std]
#![no_main]

use core::cell::{Cell, RefCell};
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use teensy4_bsp as bsp;
use teensy4_panic as _;

use bsp::board;
use bsp::hal;
use bsp::usbd::{BusAdapter, EndpointMemory, EndpointState, Speed};

use usb_device::bus::UsbBusAllocator;
use usb_device::device::{StringDescriptors, UsbDevice, UsbDeviceBuilder, UsbDeviceState, UsbVidPid};
use usb_device::LangID;
use usbd_serial::SerialPort;

// --- defmt over a bbqueue ring (the imxrt-log frontend, inlined) ---------------------------------

const LOG_RING: usize = 4096;
static LOG_QUEUE: bbqueue::BBBuffer<LOG_RING> = bbqueue::BBBuffer::new();
type Producer = bbqueue::Producer<'static, LOG_RING>;
type Consumer = bbqueue::Consumer<'static, LOG_RING>;
/// Bytes dropped because the ring was full (the host was not draining).
static LOG_DROPPED: AtomicU32 = AtomicU32::new(0);

struct Frontend {
    init: AtomicBool,
    producer: RefCell<MaybeUninit<Producer>>,
    restore: Cell<critical_section::RestoreState>,
    encoder: RefCell<defmt::Encoder>,
}

// SAFETY: every access happens inside the critical section `acquire` opens
// (single core; `critical-section-single-core` from the bsp).
unsafe impl Sync for Frontend {}

static FRONTEND: Frontend = Frontend {
    init: AtomicBool::new(false),
    producer: RefCell::new(MaybeUninit::uninit()),
    restore: Cell::new(critical_section::RestoreState::invalid()),
    encoder: RefCell::new(defmt::Encoder::new()),
};

impl Frontend {
    fn init(&self, producer: Producer) {
        *self.producer.borrow_mut() = MaybeUninit::new(producer);
        self.init.store(true, Ordering::Release);
    }
    /// SAFETY: only inside the logger's critical section, after `init`.
    unsafe fn with(&self, f: impl FnOnce(&mut Producer, &mut defmt::Encoder)) {
        let mut producer = self.producer.borrow_mut();
        let producer = unsafe { producer.assume_init_mut() };
        let mut encoder = self.encoder.borrow_mut();
        f(producer, &mut encoder);
    }
}

fn ring_write(bytes: &[u8], producer: &mut Producer) {
    let mut rest = bytes;
    while !rest.is_empty() {
        match producer.grant_max_remaining(rest.len()) {
            Ok(mut grant) => {
                let n = grant.len();
                grant.copy_from_slice(&rest[..n]);
                grant.commit(n);
                rest = &rest[n..];
            }
            Err(_) => {
                LOG_DROPPED.fetch_add(rest.len() as u32, Ordering::Relaxed);
                return;
            }
        }
    }
}

#[defmt::global_logger]
struct Logger;

unsafe impl defmt::Logger for Logger {
    fn acquire() {
        if !FRONTEND.init.load(Ordering::Acquire) {
            return;
        }
        // SAFETY: paired with the release in `release`.
        unsafe { FRONTEND.restore.set(critical_section::acquire()) };
        // SAFETY: inside the critical section just opened.
        unsafe { FRONTEND.with(|p, e| e.start_frame(|b| ring_write(b, p))) };
    }
    unsafe fn release() {
        if !FRONTEND.init.load(Ordering::Acquire) {
            return;
        }
        unsafe {
            FRONTEND.with(|p, e| e.end_frame(|b| ring_write(b, p)));
            critical_section::release(FRONTEND.restore.replace(critical_section::RestoreState::invalid()));
        }
    }
    unsafe fn write(bytes: &[u8]) {
        if !FRONTEND.init.load(Ordering::Acquire) {
            return;
        }
        unsafe { FRONTEND.with(|p, e| e.write(bytes, |b| ring_write(b, p))) };
    }
    unsafe fn flush() {}
}

// --- USB -------------------------------------------------------------------------------------------

/// pid.codes test VID/PID, the pair imxrt-log uses, so host udev rules carry over.
const VID_PID: UsbVidPid = UsbVidPid(0x5824, 0x27dd);
const SPEED: Speed = Speed::LowFull;
/// Two CDC functions: 2 x (bulk in 64 + bulk out 64 + interrupt in 8) + control; generous.
static EP_MEMORY: EndpointMemory<2048> = EndpointMemory::new();
static EP_STATE: EndpointState = EndpointState::max_endpoints();
static USB_BUS: static_cell::StaticCell<UsbBusAllocator<BusAdapter>> = static_cell::StaticCell::new();

// --- a microsecond clock (GPT1 on PERCLK = 1 MHz) ---------------------------------------------------

const _: () = assert!(board::PERCLK_FREQUENCY == 1_000_000);

struct Clock {
    gpt: hal::gpt::Gpt,
    last: u32,
    high: u64,
}

impl Clock {
    fn new(mut gpt: hal::gpt::Gpt) -> Self {
        gpt.set_clock_source(hal::gpt::ClockSource::PeripheralClock);
        gpt.set_divider(1);
        gpt.set_mode(hal::gpt::Mode::FreeRunning);
        gpt.set_reset_on_enable(true);
        gpt.enable();
        Clock { gpt, last: 0, high: 0 }
    }
    fn now_us(&mut self) -> u64 {
        let c = self.gpt.count();
        if c < self.last {
            self.high += 1 << 32;
        }
        self.last = c;
        self.high | c as u64
    }
}

// --- the command channel (shared with uart_config) --------------------------------------------------

#[path = "../config_protocol.rs"]
mod config_protocol;
use config_protocol::{greeting, handle_line, LineBuf, Reply, Stats};

/// Build with the second (config) CDC function, or log-only for bisecting.
const SECOND_PORT: bool = true;

/// Poll the device with whichever classes exist.
fn poll_device(
    device: &mut UsbDevice<'static, BusAdapter>,
    log_port: &mut SerialPort<'static, BusAdapter>,
    cfg_port: Option<&mut SerialPort<'static, BusAdapter>>,
) -> bool {
    match cfg_port {
        Some(cfg) => device.poll(&mut [log_port, cfg]),
        None => device.poll(&mut [log_port]),
    }
}

#[bsp::rt::entry]
fn main() -> ! {
    let board::Resources {
        pins,
        mut gpio2,
        gpt1,
        usb,
        ..
    } = board::t41(board::instances());
    let led = board::led(&mut gpio2, pins.p13);
    let mut clock = Clock::new(gpt1);

    // Logger first, so everything below is captured once the host attaches.
    let (producer, mut consumer): (Producer, Consumer) = LOG_QUEUE.try_split().ok().expect("log ring split once");
    critical_section::with(|_| FRONTEND.init(producer));

    let bus = BusAdapter::with_speed(usb, &EP_MEMORY, &EP_STATE, SPEED);
    bus.set_interrupts(false);
    let bus = USB_BUS.init(UsbBusAllocator::new(bus));
    let mut log_port: SerialPort<'static, BusAdapter> =
        SerialPort::new_with_interface_names(bus, Some("osrf log (defmt)"), None);
    let mut cfg_port: Option<SerialPort<'static, BusAdapter>> = SECOND_PORT
        .then(|| SerialPort::new_with_interface_names(bus, Some("osrf config"), None));
    let mut device: UsbDevice<'static, BusAdapter> = UsbDeviceBuilder::new(bus, VID_PID)
        .composite_with_iads()
        .strings(&[StringDescriptors::new(LangID::EN_US)
            .manufacturer("OpenStageRF")
            .product("osrf-teensy41 log+config")
            .serial_number("0001")])
        .expect("string descriptors")
        // imxrt-usbd's control endpoint moves 64-byte packets; usb-device's
        // default of 8 in the device descriptor let the first run enumerate
        // (short string descriptors fit) but macOS bound no driver -- the
        // long configuration descriptor is the read that would fail.  imxrt-log
        // (which does get a port on this host) sets 64.
        .max_packet_size_0(64)
        .expect("EP0 size")
        .build();
    // CDC needs zero-length packets to terminate full-size transfers; let the
    // hardware send them on every endpoint (imxrt-log does the same).
    for idx in 1..8 {
        for dir in [usb_device::UsbDirection::In, usb_device::UsbDirection::Out] {
            device.bus().enable_zlt(usb_device::endpoint::EndpointAddress::from_parts(idx, dir));
        }
    }

    // Give the host 2 s to enumerate and open the ports before the first line
    // (the device must be polled meanwhile so enumeration can happen).
    let mut configured = false;
    let t0 = clock.now_us();
    while clock.now_us() - t0 < 2_000_000 {
        poll_device(&mut device, &mut log_port, cfg_port.as_mut());
        if device.state() == UsbDeviceState::Configured && !configured {
            device.bus().configure();
            configured = true;
        }
    }
    defmt::info!("OpenStageRF usb_config -- Teensy 4.1: CDC port 0 = this defmt log, CDC port 1 = line commands (type help); second port built={=bool}, config descriptor 141 bytes", SECOND_PORT);

    let mut line = LineBuf::new();
    let mut stats = Stats::default();
    let mut pending: Option<(Reply, usize)> = None;
    let mut last_beat = clock.now_us();
    let mut beats: u32 = 0;
    let mut greeted = false;

    loop {
        poll_device(&mut device, &mut log_port, cfg_port.as_mut());
        let state = device.state();
        if state != UsbDeviceState::Configured {
            configured = false;
            greeted = false;
        } else if !configured {
            device.bus().configure();
            configured = true;
            defmt::info!("USB configured by the host");
        }

        // Log port: drain defmt frames.
        if configured {
            if let Ok(grant) = consumer.read() {
                let n = match log_port.write(grant.buf()) {
                    Ok(n) => n,
                    Err(_) => 0,
                };
                grant.release(n);
            }
        }

        // Config port: greet once, then collect lines and answer them.
        if let (true, Some(cfg)) = (configured, cfg_port.as_mut()) {
            if !greeted && cfg.dtr() {
                pending = Some((greeting(b"USB CDC port 1"), 0));
                greeted = true;
            }
            if let Some((reply, sent)) = pending.as_mut() {
                if let Ok(n) = cfg.write(&reply.as_bytes()[*sent..]) {
                    *sent += n;
                    stats.tx_bytes = stats.tx_bytes.wrapping_add(n as u32);
                }
                if *sent >= reply.len {
                    pending = None;
                }
            }
            if pending.is_none() {
                let mut chunk = [0u8; 64];
                if let Ok(n) = cfg.read(&mut chunk) {
                    stats.rx_bytes = stats.rx_bytes.wrapping_add(n as u32);
                    for &b in &chunk[..n] {
                        if let Some(l) = line.push(b) {
                            let mut extra = Reply::new();
                            extra.push(b"log_dropped ");
                            extra.push_u64(LOG_DROPPED.load(Ordering::Relaxed) as u64);
                            extra.push(b" usb ");
                            extra.push(match state {
                                UsbDeviceState::Default => b"default" as &[u8],
                                UsbDeviceState::Addressed => b"addressed",
                                UsbDeviceState::Configured => b"configured",
                                UsbDeviceState::Suspend => b"suspend",
                            });
                            let reply = handle_line(l, clock.now_us(), &mut stats, b"USB CDC port 1", extra.as_bytes());
                            pending = Some((reply, 0));
                            break;
                        }
                    }
                }
            }
        }

        let now = clock.now_us();
        if now - last_beat >= 1_000_000 {
            last_beat = now;
            beats += 1;
            led.toggle();
            if beats % 5 == 0 {
                defmt::info!(
                    "uptime {=u64} s, usb configured={=bool}, cfg rx={=u32} tx={=u32} lines={=u32}, log bytes dropped={=u32}",
                    now / 1_000_000,
                    configured,
                    stats.rx_bytes,
                    stats.tx_bytes,
                    stats.lines,
                    LOG_DROPPED.load(Ordering::Relaxed)
                );
            }
        }
    }
}
