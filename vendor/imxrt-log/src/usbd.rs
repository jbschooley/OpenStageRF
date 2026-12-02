//! USB serial (CDC) backend using imxrt-usbd.

use static_cell::StaticCell;
use usb_device::device::UsbDeviceState;

const VID_PID: usb_device::device::UsbVidPid = usb_device::device::UsbVidPid(0x5824, 0x27dd);
const PRODUCT: &str = "imxrt-log";

/// Provide some extra overhead for the interrupt endpoint.
///
/// If you start noticing panics, check to make sure that this buffer
/// is large enough for all the max packet sizes for all the endpoints.
const ENDPOINT_BYTES: usize = MAX_PACKET_SIZE * 2 + EP0_CONTROL_PACKET_SIZE * 2 + 128;
static ENDPOINT_MEMORY: imxrt_usbd::EndpointMemory<ENDPOINT_BYTES> =
    imxrt_usbd::EndpointMemory::new();
static ENDPOINT_STATE: imxrt_usbd::EndpointState<6> = imxrt_usbd::EndpointState::new();

type Bus = imxrt_usbd::BusAdapter;
type BusAllocator = usb_device::bus::UsbBusAllocator<Bus>;
type Class<'a> = usbd_serial::CdcAcmClass<'a, Bus>;
type Device<'a> = usb_device::device::UsbDevice<'a, Bus>;

/// High-speed bulk endpoint limit.
const MAX_PACKET_SIZE: usize = crate::config::USB_BULK_MPS;
/// Size for control transfers on endpoint 0.
const EP0_CONTROL_PACKET_SIZE: usize = 64;
/// The USB GPT timer we use to (infrequently) check for data.
const GPT_INSTANCE: imxrt_usbd::gpt::Instance = imxrt_usbd::gpt::Instance::Gpt0;

/// The baud rate the host last set on the CDC port (0 until it sets one).
pub static HOST_DATA_RATE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// OpenStageRF: where bytes the host sends on the CDC port go (a `fn(&[u8])` as usize, 0 = dropped,
/// as upstream does).  Called from `poll`, in the poller's context.
static HOST_RX: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Hand every packet the host sends on the CDC port to `sink` (from `poll`, in the poller's
/// context), instead of dropping it.  For a firmware that takes commands on its log port (the
/// RT1176 image updater).
pub fn set_host_rx(sink: fn(&[u8])) {
    HOST_RX.store(sink as usize, core::sync::atomic::Ordering::Release);
}

/// One raw packet for the host, sent ahead of the log data (0 length = none queued).  Single
/// producer ([`send_raw`], the poller's context) and single consumer (`poll`).
static REPLY_LEN: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
struct ReplyBuf(core::cell::UnsafeCell<[u8; 64]>);
// SAFETY: written only while REPLY_LEN is 0 (by `send_raw`), read only while it is not (by `poll`)
unsafe impl Sync for ReplyBuf {}
static REPLY: ReplyBuf = ReplyBuf(core::cell::UnsafeCell::new([0; 64]));

/// Queue `bytes` (at most 64) to go to the host as one packet ahead of the log data, raw (not
/// defmt-framed; a host tool reading the port finds it, a defmt decoder reports a bad frame).
/// `false` if a packet is still queued or `bytes` is too long.  Call from the poller's context.
pub fn send_raw(bytes: &[u8]) -> bool {
    use core::sync::atomic::Ordering;
    if bytes.len() > 64 || bytes.is_empty() || REPLY_LEN.load(Ordering::Acquire) != 0 {
        return false;
    }
    // SAFETY: REPLY_LEN is 0, so `poll` does not read the buffer
    unsafe { (&mut (*REPLY.0.get()))[..bytes.len()].copy_from_slice(bytes) };
    REPLY_LEN.store(bytes.len(), Ordering::Release);
    true
}

/// OpenStageRF: one packet from the host read and handed to the sink `set_host_rx` stored
/// (`sink`, not 0).  Out of line so its packet buffer is not in `poll`'s frame.
#[inline(never)]
fn read_to_sink(class: &mut Class<'static>, sink: usize) {
    let mut rx = [0u8; MAX_PACKET_SIZE];
    if let Ok(n) = class.read_packet(&mut rx) {
        if n > 0 {
            // SAFETY: stored from a `fn(&[u8])` by `set_host_rx`
            let sink: fn(&[u8]) = unsafe { core::mem::transmute(sink) };
            sink(&rx[..n]);
        }
    }
}

pub(crate) struct Backend {
    class: Class<'static>,
    device: Device<'static>,
    consumer: crate::Consumer,
    configured: bool,
}

impl Backend {
    /// OpenStageRF: the next run of queued bytes to `sink` (`Poller::drain`), the USB untouched.
    pub(crate) fn drain(&mut self, sink: impl FnOnce(&[u8]) -> usize) {
        if let Ok(grant) = self.consumer.read() {
            let n = sink(grant.buf()).min(grant.buf().len());
            grant.release(n);
        }
    }

    pub(crate) fn poll(&mut self) {
        // Is there a CDC class event, like a completed transfer? If so, check
        // the consumer immediately, even if a timer hasn't expired.
        //
        // Checking the consumer on class traffic lets the driver burst out data.
        // Suppose the user wants to use the USB GPT timer, and they configure a very
        // long interval. That interval expires, and we see tons of data in the consumer.
        // We should write that out as fast as possible, even if the timer hasn't elapsed.
        // That's the behavior provided by the class_event flag.
        let class_event = self.device.poll(&mut [&mut self.class]);
        let timer_event = self.device.bus().gpt_mut(GPT_INSTANCE, |gpt| {
            let mut elapsed = false;
            while gpt.is_elapsed() {
                gpt.clear_elapsed();
                elapsed = true;
            }
            // Simulate a timer event if the timer is not running.
            //
            // If the timer is not running, its because the user disabled interrupts,
            // and they're using their own timer / polling loop. There might not always
            // be a class traffic (transfer complete) event when the user polls, so
            // signaling true allows the poll to check the consumer for new data and
            // send it.
            //
            // If the timer is running, checking the consumer depends on the elapsed
            // timer.
            elapsed || !gpt.is_running()
        });
        let check_consumer = class_event || timer_event;

        if self.device.state() != UsbDeviceState::Configured {
            if self.configured {
                // Turn off the timer, but only if we were previously configured.
                self.device.bus().gpt_mut(GPT_INSTANCE, |gpt| gpt.stop());
            }
            self.configured = false;
            // We can't use the class if we're not configured,
            // so bail out here.
            return;
        }

        // We're now configured. Are we newly configured?
        if !self.configured {
            // Must call this when we transition into configured.
            self.device.bus().configure();
            self.device.bus().gpt_mut(GPT_INSTANCE, |gpt| {
                // There's no need for a timer if interrupts are disabled.
                // If the user disabled USB interrupts and decided to poll this
                // from another timer, this USB timer could unnecessarily block
                // that timer from checking the consumer queue.
                if gpt.is_interrupt_enabled() {
                    gpt.run()
                }
            });
            self.configured = true;
        }

        // The host's requested baud rate (CDC SET_LINE_CODING), for a firmware that reboots
        // into its bootloader on a magic rate (OpenStageRF: 134, as Teensyduino).
        HOST_DATA_RATE.store(self.class.line_coding().data_rate(), core::sync::atomic::Ordering::Relaxed);

        // If the host sends us data, pretend to read it.
        // This prevents us from continuously NAKing the host,
        // which the host might not appreciate.
        // OpenStageRF: with a sink set (`set_host_rx`), read it and hand it over instead.  The
        // packet buffer (MAX_PACKET_SIZE, 512 at high speed) is in `read_to_sink`'s frame, so a
        // firmware that sets no sink keeps upstream's path and stack use here.
        let sink = HOST_RX.load(core::sync::atomic::Ordering::Acquire);
        if sink == 0 {
            self.class.read_packet(&mut []).ok();
        } else {
            read_to_sink(&mut self.class, sink);
        }

        // A raw reply for the host goes first.
        let reply = REPLY_LEN.load(core::sync::atomic::Ordering::Acquire);
        if reply != 0 {
            // SAFETY: REPLY_LEN is not 0, so `send_raw` does not write the buffer
            let bytes = unsafe { &(&(*REPLY.0.get()))[..reply] };
            if self.class.write_packet(bytes).is_ok() {
                REPLY_LEN.store(0, core::sync::atomic::Ordering::Release);
            }
            return;
        }

        // There's no need to wait if we were are newly configured.
        if check_consumer && let Ok(grant) = self.consumer.read() {
            let buf = grant.buf();
            // Don't try to write more than we can fit in a single packet!
            // See the usbd-serial documentation for this caveat. We didn't
            // statically allocate enough space for anything larger.
            if let Ok(written) = self
                .class
                .write_packet(&buf[..MAX_PACKET_SIZE.min(buf.len())])
            {
                grant.release(written);
                // Log data is in the intermediate buffer, so it's OK to release the grant.
                //
                // If the I/O fails here, we'll try again on the next poll. There's no guarantee
                // we'll see a improvement though...
            }
        } // else, no data, or some error. Let those logs accumulate!
    }
}

/// Initialize the USB logger.
///
/// # Panics
///
/// Panics if called more than once.
pub(crate) fn init<const N: u8>(
    peripherals: imxrt_usbd::Instances<N>,
    interrupts: crate::Interrupts,
    consumer: super::Consumer,
    config: &UsbdConfig,
) -> &'static mut Backend {
    static BACKEND: StaticCell<Backend> = StaticCell::new();
    BACKEND.init_with(|| {
        static BUS: StaticCell<BusAllocator> = StaticCell::new();
        let bus = BUS.init_with(|| {
            // Safety: we ensure that the bus, class, and all other related USB objects
            // are accessed in poll(). poll() is not reentrant, so there's no racing
            // occuring across executing contexts.
            let bus = unsafe {
                imxrt_usbd::BusAdapter::without_critical_sections(
                    peripherals,
                    &ENDPOINT_MEMORY,
                    &ENDPOINT_STATE,
                    crate::config::USB_SPEED,
                )
            };
            bus.set_interrupts(interrupts == crate::Interrupts::Enabled);
            bus.gpt_mut(GPT_INSTANCE, |gpt| {
                gpt.stop();
                gpt.clear_elapsed();
                gpt.set_interrupt_enabled(interrupts == crate::Interrupts::Enabled);
                gpt.set_mode(imxrt_usbd::gpt::Mode::Repeat);
                gpt.set_load(config.poll_interval_us);
                gpt.reset();
            });
            usb_device::bus::UsbBusAllocator::new(bus)
        });
        let class = usbd_serial::CdcAcmClass::new(bus, MAX_PACKET_SIZE as u16);

        let device = usb_device::device::UsbDeviceBuilder::new(bus, VID_PID)
            .strings(&[usb_device::device::StringDescriptors::default().product(PRODUCT)])
            .unwrap()
            .device_class(usbd_serial::USB_CLASS_CDC)
            .max_packet_size_0(EP0_CONTROL_PACKET_SIZE as u8)
            .unwrap()
            .build();

        // Not sure which endpoints the CDC ACM class will pick,
        // so enable the setting for all non-zero endpoints.
        for idx in 1..8 {
            for dir in &[usb_device::UsbDirection::In, usb_device::UsbDirection::Out] {
                let ep_addr = usb_device::endpoint::EndpointAddress::from_parts(idx, *dir);
                // CDC class requires that we send the ZLP.
                // Let the hardware do that for us.
                device.bus().enable_zlt(ep_addr);
            }
        }

        Backend {
            class,
            device,
            consumer,
            configured: false,
        }
    })
}

/// USB device configuration builder.
///
/// Use this to construct a [`UsbdConfig`], which provides settings
/// to the USB device. For additional configurations that can only
/// be safely expressed statically, see the package configuration
/// documentation.
///
/// # Default values
///
/// The snippet below demonstrates the default values.
///
/// ```
/// use imxrt_log::{UsbdConfigBuilder, UsbdConfig};
///
/// const DEFAULT_VALUES: UsbdConfig =
///     UsbdConfigBuilder::new()
///         .poll_interval_us(4_000)
///         .build();
///
/// assert_eq!(DEFAULT_VALUES, UsbdConfigBuilder::new().build());
/// ```
#[derive(PartialEq, Eq, Debug)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct UsbdConfigBuilder {
    cfg: UsbdConfig,
}

impl Default for UsbdConfigBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl UsbdConfigBuilder {
    /// Create a new builder with the default values.
    pub const fn new() -> Self {
        Self {
            cfg: UsbdConfig::default(),
        }
    }

    /// Build the USB device configuration.
    pub const fn build(self) -> UsbdConfig {
        self.cfg
    }

    /// Set the USB timer polling interval, in microseconds.
    ///
    /// This value has no effect if interrupts are disabled. See the USB device
    /// backend documentation for more information.
    ///
    /// Note that the USB device driver internally clamps this value to 2^24.
    pub const fn poll_interval_us(mut self, poll_interval_us: u32) -> Self {
        self.cfg.poll_interval_us = poll_interval_us;
        self
    }
}

/// A USB device configuration.
///
/// Use [`UsbdConfigBuilder`] to build a configuration.
#[derive(PartialEq, Eq, Debug)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct UsbdConfig {
    poll_interval_us: u32,
}

impl UsbdConfig {
    /// Returns a configuration with the default values.
    const fn default() -> Self {
        Self {
            poll_interval_us: 4_000,
        }
    }
}
