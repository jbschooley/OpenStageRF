// SPDX-License-Identifier: AGPL-3.0-or-later
//! Applied settings in an update-preserved, atomic keyed store. Legacy journals
//! are read-only migration sources; unknown keys stay on flash, copied verbatim.
use crate::{nor_flash as flash, RACK_LINK};
use core::sync::atomic::{AtomicU32, Ordering};
use embassy_time::Timer;
static MAX_SAVE_POLL_CYCLES: AtomicU32 = AtomicU32::new(0);
static REQUESTED_FREQUENCY: AtomicU32 = AtomicU32::new(0);
/// Maintenance passes started and finished ([`quiesce`]).
static PASSES_STARTED: AtomicU32 = AtomicU32::new(0);
static PASSES_DONE: AtomicU32 = AtomicU32::new(0);
/// A pass now rather than at the next one-second check ([`quiesce`]).
static FLUSH: embassy_sync::signal::Signal<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    (),
> = embassy_sync::signal::Signal::new();
/// The network setting (`rack_control_wire::NetSetting::encode`, 15 bytes), asked for and saved
/// as two keys: `net/ipv4` (version 1: dhcp flag, a.b.c.d, prefix, gateway a.b.c.d, the first
/// 10 bytes) and `net/extra` (version 1: flags, bit 0 networking off; name server a.b.c.d), so a
/// firmware that knows only `net/ipv4` still reads it (and uses DHCP for "off").  Only the
/// VisionCB rack's API sets it (`docs/control/VISIONCB_HTTP_API.md` Q4/Q11); absent = DHCP.
type NetBytes = [u8; 15];
static REQUESTED_NET: embassy_sync::blocking_mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    core::cell::Cell<Option<NetBytes>>,
> = embassy_sync::blocking_mutex::Mutex::new(core::cell::Cell::new(None));
static SAVED_NET: embassy_sync::blocking_mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    core::cell::Cell<Option<NetBytes>>,
> = embassy_sync::blocking_mutex::Mutex::new(core::cell::Cell::new(None));
/// The system settings record (`system/settings`, version 1, `osrf_control::settings`: rack name,
/// API password hash, front panel), opaque here; asked for and saved like the network setting.
/// A record of another version or length is left on flash and reads as none.
pub const SYSTEM_BYTES: usize = 64;
type SystemBytes = [u8; SYSTEM_BYTES];
static REQUESTED_SYSTEM: embassy_sync::blocking_mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    core::cell::Cell<Option<SystemBytes>>,
> = embassy_sync::blocking_mutex::Mutex::new(core::cell::Cell::new(None));
static SAVED_SYSTEM: embassy_sync::blocking_mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    core::cell::Cell<Option<SystemBytes>>,
> = embassy_sync::blocking_mutex::Mutex::new(core::cell::Cell::new(None));
/// Ask for the system settings record to be saved (at the next maintenance pass).
#[allow(dead_code)]
pub fn request_system(r: SystemBytes) {
    REQUESTED_SYSTEM.lock(|c| c.set(Some(r)));
    FLUSH.signal(());
}
/// The system settings record on flash (`None`: none saved).
#[allow(dead_code)]
pub fn saved_system() -> Option<SystemBytes> {
    SAVED_SYSTEM.lock(|c| c.get())
}
/// A system record is on flash that this image cannot use (another version or length, or the
/// store could not be read): it must not read as "none saved", which would drop the API
/// password.  Set by [`boot`]; a record saved since replaces it ([`published_system`]).
static SYSTEM_UNREADABLE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// What the M4 is shown for the system record: the saved one; all zero when none is saved (the
/// defaults); all 0xFF (no version the M4 reads, so its API refuses writes until the front
/// panel's reset saves a new one) when the one on flash cannot be used.
#[allow(dead_code)]
pub fn published_system() -> SystemBytes {
    match saved_system() {
        Some(b) => b,
        None if SYSTEM_UNREADABLE.load(core::sync::atomic::Ordering::Relaxed) => [0xFF; SYSTEM_BYTES],
        None => [0; SYSTEM_BYTES],
    }
}
/// Whether the store can be written this boot (set by [`boot`]).
static WRITABLE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Ask for `net` to be saved (at the next maintenance pass).
#[allow(dead_code)]
pub fn request_network(net: NetBytes) {
    REQUESTED_NET.lock(|c| c.set(Some(net)));
}
/// The network setting on flash (`None`: none saved, i.e. DHCP).
#[allow(dead_code)]
pub fn saved_network() -> Option<NetBytes> {
    SAVED_NET.lock(|c| c.get())
}
/// The operator's channel-plan pick for radio 0 (`radio/00/pick`, version 1: the two words of
/// `osrf_chanplan_tables::Selection::to_words`, the second the channel's kHz).  Only the
/// VisionCB rack sets it.  `None` in the cell: nothing asked this boot (the stored pick holds);
/// `Some(None)`: no pick (a typed frequency).  It is saved with the frequency, and only while
/// the radio is on the pick's channel, so a stored pick always names the stored frequency.
type PickWords = [u32; 2];
static REQUESTED_PICK: embassy_sync::blocking_mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    core::cell::Cell<Option<Option<PickWords>>>,
> = embassy_sync::blocking_mutex::Mutex::new(core::cell::Cell::new(None));
static SAVED_PICK: embassy_sync::blocking_mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    core::cell::Cell<Option<PickWords>>,
> = embassy_sync::blocking_mutex::Mutex::new(core::cell::Cell::new(None));
/// Presets (`preset/NN`, version 1, NN = 00..07): records opaque here, at most
/// [`PRESET_BYTES`] (the VisionCB rack's API, `osrf_control::preset`).  Kept in RAM after the boot
/// load ([`preset`]); one store or delete at a time is asked for ([`request_preset`]) and saved
/// at the next maintenance pass, after which [`presets_generation`] moves.  A record of another
/// version or length is left on flash as it is (the slot reads empty), the store stays writable.
pub const PRESET_SLOTS: usize = 8;
pub const PRESET_BYTES: usize = 400;
type PresetRecord = (u16, [u8; PRESET_BYTES]);
static PRESETS: embassy_sync::blocking_mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    core::cell::RefCell<[Option<PresetRecord>; PRESET_SLOTS]>,
> = embassy_sync::blocking_mutex::Mutex::new(core::cell::RefCell::new([None; PRESET_SLOTS]));
static PRESET_REQUEST: embassy_sync::blocking_mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    core::cell::RefCell<Option<(u8, Option<PresetRecord>)>>,
> = embassy_sync::blocking_mutex::Mutex::new(core::cell::RefCell::new(None));
static PRESETS_GENERATION: AtomicU32 = AtomicU32::new(0);
/// Ask for preset `slot` to be kept as `record` (`None`: deleted) at the next pass; false for a
/// bad slot or length, or while another preset request waits.
#[allow(dead_code)]
pub fn request_preset(slot: u8, record: Option<&[u8]>) -> bool {
    if slot as usize >= PRESET_SLOTS || record.is_some_and(|r| r.is_empty() || r.len() > PRESET_BYTES) {
        return false;
    }
    let rec = record.map(|r| {
        let mut b = [0; PRESET_BYTES];
        b[..r.len()].copy_from_slice(r);
        (r.len() as u16, b)
    });
    let ok = PRESET_REQUEST.lock(|c| {
        let mut c = c.borrow_mut();
        if c.is_some() {
            return false;
        }
        *c = Some((slot, rec));
        true
    });
    if ok {
        FLUSH.signal(());
    }
    ok
}
/// Preset `slot` as kept (`None`: none), to `f`.
#[allow(dead_code)]
pub fn preset(slot: u8, f: &mut dyn FnMut(Option<&[u8]>)) {
    PRESETS.lock(|c| {
        let c = c.borrow();
        match c.get(slot as usize).copied().flatten() {
            Some((len, b)) => f(Some(&b[..len as usize])),
            None => f(None),
        }
    });
}
/// Moves after the boot load (to 1) and after each saved preset change.
#[allow(dead_code)]
pub fn presets_generation() -> u32 {
    PRESETS_GENERATION.load(Ordering::Acquire)
}
fn preset_key(slot: u8) -> heapless::String<24> {
    use core::fmt::Write;
    let mut k = heapless::String::new();
    let _ = write!(k, "preset/{:02}", slot);
    k
}
/// Whether the store held a frequency at boot.
static STORED_FREQUENCY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
#[allow(dead_code)]
pub fn request_pick(pick: Option<PickWords>) {
    REQUESTED_PICK.lock(|c| c.set(Some(pick)));
}
/// The pick as the rack holds it now: asked for this boot, else the stored one (unchecked:
/// the caller resolves it against its table and the radio's frequency).
#[allow(dead_code)]
pub fn current_pick() -> Option<PickWords> {
    REQUESTED_PICK.lock(|c| c.get()).unwrap_or_else(|| SAVED_PICK.lock(|c| c.get()))
}
/// No frequency and no pick were stored: a fresh rack.
#[allow(dead_code)]
pub fn fresh() -> bool {
    !STORED_FREQUENCY.load(Ordering::Relaxed) && SAVED_PICK.lock(|c| c.get()).is_none()
}
#[allow(dead_code)]
pub fn writable() -> bool {
    WRITABLE.load(Ordering::Relaxed)
}
pub fn request_frequency(khz: u32) {
    REQUESTED_FREQUENCY.store(khz, Ordering::Relaxed);
}
pub fn boot_frequency(default: u32) -> u32 {
    let f = REQUESTED_FREQUENCY.load(Ordering::Relaxed);
    if f == 0 {
        default
    } else {
        f
    }
}
use osrf_app_audio_link::AppliedMix;
use osrf_mix_layout::record::{Record as LayoutRecord,VERSION as LAYOUT_VERSION,MAX_BYTES as LAYOUT_BYTES};
use osrf_persist::{
    keyed::{self, Change, Store, Value},
    mix_names as legacy,
    rack_settings::{
        self as journal, Extras, Mix, Mixes, Names, Record, BYTES, REGION, SECTOR, SLOTS,
    },
};
const N: usize = osrf_link_mode::MAX_RACK_MIXES;
const _: () = assert!(keyed::REGION >= REGION + 2 * SECTOR && keyed::END <= 0x007f_f000);
struct Nor;
impl keyed::Flash for Nor {
    type Error = flash::FErr;
    async fn read(&mut self, at: u32, out: &mut [u8]) -> Result<(), Self::Error> {
        Cold(async {
            // The audio producer shares this executor. Bound each synchronous transfer
            // and yield even on reads, including bank validation and unknown-key copies.
            for (i, chunk) in out.chunks_mut(32).enumerate() {
                flash::read(at + (i * 32) as u32, chunk)?;
                Timer::after_micros(10).await;
            }
            Ok(())
        })
        .await
    }
    async fn erase(&mut self, at: u32) -> Result<(), Self::Error> {
        flash::erase_sector(at).await.map(|_| ())
    }
    async fn program(&mut self, at: u32, page: &[u8; 256]) -> Result<(), Self::Error> {
        flash::program_page(at, page).await.map(|_| ())
    }
}
struct Stored {
    store: Store,
    names: Names,
    mixes: Mixes,
    extras: Extras,
    migrate: bool,
    frequency: u32,
    layout: Option<LayoutRecord>,
    net: Option<NetBytes>,
    pick: Option<PickWords>,
    system: Option<SystemBytes>,
}
static mut STORED: Stored = Stored {
    store: Store::empty(),
    names: [None; N],
    mixes: [None; N],
    extras: Extras::EMPTY,
    migrate: false,
    frequency: 0,
    layout: None,
    net: None,
    pick: None,
    system: None,
};
fn addr(slot: u32) -> u32 {
    REGION + slot * BYTES as u32
}
fn key(id: usize, name: bool) -> heapless::String<24> {
    use core::fmt::Write;
    let mut k = heapless::String::new();
    let _ = write!(
        k,
        "mix/{:02}/{}",
        id,
        if name { "name" } else { "configuration" }
    );
    k
}
pub async fn boot() {
    let _g = flash::lock().await;
    flash::widen_to_8mb();
    if flash::wait_ready(1000, 2_000_000).await.is_err() {
        unsafe {
            (*core::ptr::addr_of_mut!(STORED)).store.disable_writes();
        }
        defmt::warn!("rack: keyed boot flash busy; writes disabled");
        return;
    }
    Cold(load()).await;
}
#[inline(never)]
#[link_section = ".osrf_cold.rack_legacy_load"]
fn legacy_load() -> (Record, bool, bool) {
    let mut newest: Option<(u32, Record)> = None;
    let mut errors = 0;
    let mut unsupported = false;
    let mut foreign = false;
    for i in 0..SLOTS {
        let mut b = [0; BYTES];
        match flash::read(addr(i), &mut b) {
            Ok(()) => {
                foreign |= journal::foreign_data(&b);
                unsupported |= journal::unsupported(&b);
                journal::scan(&mut newest, i, &b);
            }
            Err(_) => errors += 1,
        }
    }
    let mut migrate = false;
    let (slot, record) = if let Some((i, r)) = newest {
        (Some(i), r)
    } else {
        // Read-only fallback. Migration writes different sectors, so a power cut
        // cannot destroy the old schema before the new record is verified.
        let mut old = None;
        for i in 0..legacy::SLOTS {
            let mut b = [0; legacy::BYTES];
            match flash::read(legacy::REGION + i * legacy::BYTES as u32, &mut b) {
                Ok(()) => {
                    unsupported |= legacy::newer_schema(&b);
                    legacy::scan(&mut old, i, &b);
                }
                Err(_) => errors += 1,
            }
        }
        let r = old.map_or(Record::empty(0), |(_, r)| {
            migrate = true;
            Record::from_legacy(r)
        });
        (None, r)
    };
    (
        record,
        errors == 0 && !unsupported && !(foreign && slot.is_none()),
        migrate || slot.is_some(),
    )
}
#[inline(never)]
#[link_section = ".osrf_cold.rack_load"]
async fn load() {
    let mut nor = Nor;
    let mut store = match Store::open(&mut nor).await {
        Ok(s) => s,
        Err(_) => {
            let mut s = Store::empty();
            s.disable_writes();
            s
        }
    };
    let mut names = [None; N];
    let mut mixes = [None; N];
    let mut extras = Extras::EMPTY;
    let mut migrate = false;
    let mut frequency = 0;
    if store.is_empty() {
        let (record, writable, have) = legacy_load();
        names = record.names;
        mixes = record.mixes;
        extras = record.extras;
        migrate = have;
        if !writable {
            store.disable_writes();
        }
    } else {
        for id in 0..N {
            for name in [false, true] {
                match store.get(&mut nor, &key(id, name)).await {
                    Ok(Some(entry)) => {
                        let len = if name { 8 } else { 5 };
                        let mut b = [0; 8];
                        if entry.version != 1
                            || entry.len != len
                            || flash::read(entry.address, &mut b[..len as usize]).is_err()
                        {
                            store.disable_writes();
                            continue;
                        }
                        if name {
                            if osrf_link_mode::label::pad(core::str::from_utf8(&b).unwrap_or(""))
                                .ok()
                                != Some(b)
                            {
                                store.disable_writes();
                                continue;
                            }
                            names[id] = Some(b);
                        } else {
                            let gain = i16::from_le_bytes([b[2], b[3]]);
                            if b[4] > 1
                                || !(-900..=100).contains(&gain)
                                || [b[0], b[1]].iter().any(|v| *v >= 32 && *v != 255)
                            {
                                store.disable_writes();
                                continue;
                            }
                            mixes[id] = Some(Mix {
                                left: b[0],
                                right: b[1],
                                gain,
                                mute: b[4] != 0,
                            });
                        }
                    }
                    Ok(None) => {}
                    Err(_) => store.disable_writes(),
                }
            }
        }
    }
    if !store.is_empty() {
        match store.get(&mut nor, "radio/00/frequency").await {
            Ok(Some(entry)) => {
                let mut b = [0; 4];
                if entry.version == 1
                    && entry.len == 4
                    && flash::read(entry.address, &mut b).is_ok()
                    && crate::control_line::frequency_valid(0, u32::from_le_bytes(b))
                {
                    frequency = u32::from_le_bytes(b);
                } else {
                    store.disable_writes();
                }
            }
            Ok(None) => {}
            Err(_) => store.disable_writes(),
        }
    }
    let mut layout = None;
    let mut layout_locked = false;
    match store.get(&mut nor, "radio/00/layout").await {
        Ok(Some(entry)) => {
            let mut b = [0;LAYOUT_BYTES];
            if entry.version == LAYOUT_VERSION && entry.len as usize <= b.len()
                && flash::read(entry.address,&mut b[..entry.len as usize]).is_ok() {
                layout = LayoutRecord::decode(&b[..entry.len as usize]).ok();
                layout_locked = layout.is_none();
            } else {layout_locked=true;}
            if layout_locked {defmt::warn!("rack: layout record unsupported; preserved, layout editing disabled");}
        }
        Ok(None) => {},
        Err(_) => {layout_locked=true;store.disable_writes();},
    }
    let mut net = None;
    if !store.is_empty() {
        match store.get(&mut nor, "net/ipv4").await {
            Ok(Some(entry)) => {
                let mut b = [0; 15];
                if entry.version == 1 && entry.len == 10 && flash::read(entry.address, &mut b[..10]).is_ok() && b[0] <= 1 {
                    net = Some(b);
                } else {
                    // kept on flash as it is (an unknown version), DHCP this boot
                    store.disable_writes();
                }
            }
            Ok(None) => {}
            Err(_) => store.disable_writes(),
        }
    }
    if let (false, Some(b)) = (store.is_empty(), net.as_mut()) {
        match store.get(&mut nor, "net/extra").await {
            Ok(Some(entry)) => {
                let mut x = [0; 5];
                if entry.version == 1 && entry.len == 5 && flash::read(entry.address, &mut x).is_ok() && x[0] <= 1 {
                    b[10..].copy_from_slice(&x);
                } else {
                    store.disable_writes();
                }
            }
            Ok(None) => {}
            Err(_) => store.disable_writes(),
        }
    }
    SAVED_NET.lock(|c| c.set(net));
    let mut system = None;
    if !store.is_empty() {
        match store.get(&mut nor, "system/settings").await {
            Ok(Some(entry)) => {
                let mut b = [0; SYSTEM_BYTES];
                if entry.version == 1 && entry.len == SYSTEM_BYTES as u32 && flash::read(entry.address, &mut b).is_ok() {
                    system = Some(b);
                } else {
                    // kept on flash as it is (a save replaces it); unreadable to the M4
                    defmt::warn!("rack: system settings record v{} ({} bytes) unsupported; API writes refused until reset from the panel", entry.version, entry.len);
                    SYSTEM_UNREADABLE.store(true, core::sync::atomic::Ordering::Relaxed);
                }
            }
            Ok(None) => {}
            Err(_) => {
                SYSTEM_UNREADABLE.store(true, core::sync::atomic::Ordering::Relaxed);
                store.disable_writes()
            }
        }
    }
    SAVED_SYSTEM.lock(|c| c.set(system));
    let mut pick = None;
    if !store.is_empty() {
        match store.get(&mut nor, "radio/00/pick").await {
            Ok(Some(entry)) => {
                let mut b = [0; 8];
                if entry.version == 1 && entry.len == 8 && flash::read(entry.address, &mut b).is_ok() {
                    let w = [
                        u32::from_le_bytes(b[..4].try_into().unwrap()),
                        u32::from_le_bytes(b[4..].try_into().unwrap()),
                    ];
                    // a pick names the stored frequency; one that does not is ignored (and
                    // replaced at the next save)
                    pick = (w[1] == frequency).then_some(w);
                } else {
                    store.disable_writes();
                }
            }
            Ok(None) => {}
            Err(_) => store.disable_writes(),
        }
    }
    SAVED_PICK.lock(|c| c.set(pick));
    let mut presets = [None; PRESET_SLOTS];
    if !store.is_empty() {
        for (slot, p) in presets.iter_mut().enumerate() {
            match store.get(&mut nor, &preset_key(slot as u8)).await {
                Ok(Some(entry)) if entry.version == 1 && entry.len > 0 && entry.len as usize <= PRESET_BYTES => {
                    let mut b = [0; PRESET_BYTES];
                    if flash::read(entry.address, &mut b[..entry.len as usize]).is_ok() {
                        *p = Some((entry.len as u16, b));
                    }
                }
                // another version or length: kept on flash as it is, the slot reads empty
                Ok(_) => {}
                Err(_) => store.disable_writes(),
            }
        }
    }
    PRESETS.lock(|c| *c.borrow_mut() = presets);
    PRESETS_GENERATION.store(1, Ordering::Release);
    STORED_FREQUENCY.store(frequency != 0, Ordering::Relaxed);
    WRITABLE.store(store.writable(), Ordering::Relaxed);
    RACK_LINK.layouts.boot(layout.clone(),layout_locked);
    REQUESTED_FREQUENCY.store(frequency, Ordering::Relaxed);
    RACK_LINK.mix_names.lock(|c| *c.borrow_mut() = names);
    RACK_LINK.mix_settings.lock(|c| {
        *c.borrow_mut() = mixes.map(|m| {
            m.map(|m| AppliedMix {
                left: m.left,
                right: m.right,
                gain: m.gain,
                mute: m.mute,
            })
        })
    });
    defmt::info!(
        "rack: keyed settings boot generation {} names {} mixes {} migration {} writable {}",
        store.generation(),
        names.iter().filter(|n| n.is_some()).count(),
        mixes.iter().filter(|m| m.is_some()).count(),
        migrate,
        store.writable()
    );
    for (id, name) in names.iter().enumerate() {
        if let Some(name) = name {
            defmt::info!(
                "rack: restored name mix {} = '{=str}'",
                id,
                core::str::from_utf8(name).unwrap_or("")
            );
        }
    }
    unsafe {
        *core::ptr::addr_of_mut!(STORED) = Stored {
            store,
            names,
            mixes,
            extras,
            migrate,
            frequency,
            layout,
            net,
            pick,
            system,
        };
    }
}
#[inline(never)]
#[link_section = ".osrf_cold.mix_snapshot"]
fn current_mixes() -> Mixes {
    RACK_LINK.mix_settings.lock(|c| {
        c.borrow().map(|m| {
            m.map(|m| Mix {
                left: m.left,
                right: m.right,
                gain: m.gain,
                mute: m.mute,
            })
        })
    })
}

async fn save(
    s: &mut Stored,
    names: Names,
    mixes: Mixes,
    frequency: u32,
    layout: Option<LayoutRecord>,
    net: Option<NetBytes>,
    pick: Option<PickWords>,
    preset_op: Option<(u8, Option<PresetRecord>)>,
    system: Option<SystemBytes>,
) -> Result<(), keyed::Error<flash::FErr>> {
    let _g = flash::lock().await;
    let preset_k = preset_op.map(|(slot, _)| preset_key(slot));
    let mut keys: heapless::Vec<heapless::String<24>, 32> = heapless::Vec::new();
    let mut values = [[0; 5]; N];
    for id in 0..N {
        let _ = keys.push(key(id, false));
        let _ = keys.push(key(id, true));
        if let Some(m) = mixes[id] {
            values[id] = [
                m.left,
                m.right,
                m.gain.to_le_bytes()[0],
                m.gain.to_le_bytes()[1],
                m.mute as u8,
            ];
        }
    }
    let freq = frequency.to_le_bytes();
    let layout_bytes = layout.as_ref().map(LayoutRecord::encode).transpose().map_err(|_|keyed::Error::Invalid)?;
    let mut pick_bytes = [0u8; 8];
    if let Some(w) = pick {
        pick_bytes[..4].copy_from_slice(&w[0].to_le_bytes());
        pick_bytes[4..].copy_from_slice(&w[1].to_le_bytes());
    }
    let mut changes: heapless::Vec<Change<'_>, 48> = heapless::Vec::new();
    if let (Some(k), Some((_, rec))) = (preset_k.as_ref(), preset_op.as_ref()) {
        let _ = changes.push(Change {
            key: k,
            value: match rec {
                Some((len, b)) => Value::Put { version: 1, bytes: &b[..*len as usize] },
                None => Value::Delete,
            },
        });
    }
    if s.migrate && !s.extras.as_bytes().is_empty() {
        let _ = changes.push(Change {
            key: "legacy/schema3/extensions",
            value: Value::Put {
                version: 3,
                bytes: s.extras.as_bytes(),
            },
        });
    }
    for id in 0..N {
        let _ = changes.push(Change {
            key: &keys[id * 2],
            value: if mixes[id].is_some() {
                Value::Put {
                    version: 1,
                    bytes: &values[id],
                }
            } else {
                Value::Delete
            },
        });
        let _ = changes.push(Change {
            key: &keys[id * 2 + 1],
            value: match &names[id] {
                Some(n) => Value::Put {
                    version: 1,
                    bytes: n,
                },
                None => Value::Delete,
            },
        });
    }
    if frequency != 0 {
        let _ = changes.push(Change {
            key: "radio/00/frequency",
            value: Value::Put {
                version: 1,
                bytes: &freq,
            },
        });
    }
    if let Some(bytes)=layout_bytes.as_ref() {
        let _=changes.push(Change{key:"radio/00/layout",value:Value::Put{version:LAYOUT_VERSION,bytes}});
    }
    if let Some(bytes) = net.as_ref() {
        let _ = changes.push(Change { key: "net/ipv4", value: Value::Put { version: 1, bytes: &bytes[..10] } });
        let _ = changes.push(Change { key: "net/extra", value: Value::Put { version: 1, bytes: &bytes[10..] } });
    }
    if let Some(bytes) = system.as_ref() {
        let _ = changes.push(Change { key: "system/settings", value: Value::Put { version: 1, bytes } });
    }
    // only when there is one or there was one: a rack that never had a pick writes no key
    if pick.is_some() || s.pick.is_some() {
        let _ = changes.push(Change {
            key: "radio/00/pick",
            value: if pick.is_some() { Value::Put { version: 1, bytes: &pick_bytes } } else { Value::Delete },
        });
    }
    // the store takes changes in strictly ascending key order (keyed::Store::commit, Invalid
    // otherwise): "net/ipv4" sorts before "radio/...", and any key added later may land anywhere
    changes.sort_unstable_by(|a, b| a.key.cmp(b.key));
    s.store.commit(&mut Nor, &changes).await?;
    s.net = net;
    SAVED_NET.lock(|c| c.set(net));
    s.system = system;
    SAVED_SYSTEM.lock(|c| c.set(system));
    s.pick = pick;
    SAVED_PICK.lock(|c| c.set(pick));
    s.layout = layout;
    s.frequency = frequency;
    s.names = names;
    s.mixes = mixes;
    s.migrate = false;
    if let Some((slot, rec)) = preset_op {
        PRESETS.lock(|c| c.borrow_mut()[slot as usize] = rec);
        // the request is done (a newer one cannot have been taken meanwhile: one at a time)
        PRESET_REQUEST.lock(|c| *c.borrow_mut() = None);
        PRESETS_GENERATION.fetch_add(1, Ordering::AcqRel);
    }
    Ok(())
}

#[embassy_executor::task]
pub async fn task() {
    Cold(maintenance()).await;
}

/// Before a firmware update stops the audio: save any applied change now instead of at the next
/// one-second check, wait for that pass (and a save already running) to finish, then hold the
/// flash lock for the rest of this boot, so no save is in flight or starts while the update
/// writes the NOR.  False if the pass did not finish within `timeout`; the lock is then not
/// taken either (a save is still running) and the newest change may be lost at the reset.
/// (The Teensy rack updates through HalfKay, with the app stopped, and does not call it.)
#[allow(dead_code)]
pub async fn quiesce(timeout: embassy_time::Duration) -> bool {
    // the next pass to start reads the settings as they are now
    let target = PASSES_STARTED.load(Ordering::Acquire).wrapping_add(1);
    FLUSH.signal(());
    let done = async {
        while (PASSES_DONE.load(Ordering::Acquire).wrapping_sub(target) as i32) < 0 {
            Timer::after_millis(5).await;
        }
        core::mem::forget(flash::lock().await);
    };
    match embassy_futures::select::select(done, Timer::after(timeout)).await {
        embassy_futures::select::Either::First(()) => true,
        embassy_futures::select::Either::Second(()) => false,
    }
}

async fn maintenance() {
    loop {
        embassy_futures::select::select(Timer::after_secs(1), FLUSH.wait()).await;
        PASSES_STARTED.fetch_add(1, Ordering::AcqRel);
        pass().await;
        PASSES_DONE.fetch_add(1, Ordering::AcqRel);
    }
}

/// One check: save the applied settings if they differ from the stored ones.
async fn pass() {
    {
        let names = RACK_LINK.mix_names.lock(|c| *c.borrow());
        let mixes = current_mixes();
        // SAFETY: boot completed before task spawn; this task is the sole writer now.
        let s = unsafe { &mut *core::ptr::addr_of_mut!(STORED) };
        let desired = REQUESTED_FREQUENCY.load(Ordering::Relaxed);
        let frequency = if desired != 0 && desired == RACK_LINK.channel_khz.load(Ordering::Relaxed)
        {
            desired
        } else {
            s.frequency
        };
        // None means preserve an unsupported/unknown record, never delete it.
        let layout=RACK_LINK.layouts.stored().or_else(||s.layout.clone());
        let net = REQUESTED_NET.lock(|c| c.get()).or(s.net);
        let system = REQUESTED_SYSTEM.lock(|c| c.get()).or(s.system);
        // the pick goes to flash with its frequency: kept while the stored frequency is its
        // channel, dropped when asked or when the stored frequency moved off it
        let pick = match REQUESTED_PICK.lock(|c| c.get()) {
            Some(Some(w)) if w[1] == frequency => Some(w),
            Some(Some(_)) => s.pick.filter(|w| w[1] == frequency),
            Some(None) => None,
            None => s.pick.filter(|w| w[1] == frequency),
        };
        let preset_op = PRESET_REQUEST.lock(|c| *c.borrow());
        if !s.store.writable()
            || (!s.migrate && preset_op.is_none() && names == s.names && mixes == s.mixes && frequency == s.frequency && layout == s.layout && net == s.net && pick == s.pick && system == s.system)
        {
            return;
        }
        MAX_SAVE_POLL_CYCLES.store(0, Ordering::Relaxed);
        let started = embassy_time::Instant::now();
        match Cold(save(s, names, mixes, frequency, layout.clone(), net, pick, preset_op, system)).await {
            Ok(()) => {
                // A later command can arrive while erase/program waits yield. Identify the
                // captured durable snapshot, not whatever happens to be current now.
                let pending =
                    RACK_LINK.mix_names.lock(|c| *c.borrow() != names) || current_mixes() != mixes
                        || RACK_LINK.layouts.stored().is_some_and(|l| Some(l)!=layout);
                if net.is_some() {
                    defmt::info!("rack: network setting saved record {} = {=[u8]}", s.store.generation(), net.as_ref().map_or(&[][..], |n| &n[..]));
                }
                if system.is_some() {
                    // the record holds the password's hash: not logged
                    defmt::info!("rack: system settings saved record {}", s.store.generation());
                }
                let mask = names
                    .iter()
                    .enumerate()
                    .fold(0u16, |m, (i, n)| m | if n.is_some() { 1 << i } else { 0 });
                defmt::info!(
                    "rack: names saved: record {}, overrides mask {}, newer changes pending {}; wall {} us, longest poll {} cycles",
                    s.store.generation(),
                    mask,
                    pending,
                    started.elapsed().as_micros(),
                    MAX_SAVE_POLL_CYCLES.load(Ordering::Relaxed)
                );
                for (id, name) in names.iter().enumerate() {
                    if let Some(name) = name {
                        defmt::info!(
                            "rack: names record {} mix {} = '{=str}'",
                            s.store.generation(),
                            id,
                            core::str::from_utf8(name).unwrap_or("")
                        );
                        Timer::after_micros(10).await;
                    }
                }
                for (id, mix) in mixes.iter().enumerate() {
                    if let Some(m) = mix {
                        defmt::info!("rack: settings saved record {} mix {} inputs {}/{} level {} dB/10 mute {}", s.store.generation(), id, m.left, m.right, m.gain, m.mute);
                        Timer::after_micros(10).await;
                    }
                }
            }
            Err(e) => {
                defmt::warn!(
                    "rack: keyed save failed: {:?}; changes remain volatile",
                    defmt::Debug2Format(&e)
                );
                {
                    // with the lock on the RT1176 rack (its M4 reads the NOR between saves)
                    #[cfg(osrf_m4_nor)]
                    let _g = flash::lock().await;
                    flash::software_reset();
                }
                Timer::after_secs(4).await;
            }
        }
    }
}

// Only settings maintenance runs here. Audio/radio interrupts remain in ITCM.
struct Cold<F>(F);
impl<F: core::future::Future> core::future::Future for Cold<F> {
    type Output = F::Output;
    #[inline(never)]
    #[link_section = ".osrf_cold.settings_poll"]
    fn poll(
        self: core::pin::Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<Self::Output> {
        // SAFETY: projecting the pinned future never moves it.
        let before = cortex_m::peripheral::DWT::cycle_count();
        let result = unsafe { self.map_unchecked_mut(|this| &mut this.0) }.poll(cx);
        MAX_SAVE_POLL_CYCLES.fetch_max(
            cortex_m::peripheral::DWT::cycle_count().wrapping_sub(before),
            Ordering::Relaxed,
        );
        result
    }
}

/// Optional read-only migration evidence after USB enumeration. No settings commands.
pub async fn audit() {
    let _g = flash::lock().await;
    Cold(audit_read()).await;
}
#[inline(never)]
#[link_section = ".osrf_cold.settings_audit"]
async fn audit_read() {
    let (source, writable, have) = legacy_load();
    defmt::info!(
        "rack: audit legacy source record {} present {} writable {}",
        source.seq,
        have,
        writable
    );
    for (id, mix) in source.mixes.iter().enumerate() {
        if let Some(m) = mix {
            defmt::info!(
                "rack: audit legacy mix {} inputs {}/{} level {} dB/10 mute {}",
                id,
                m.left,
                m.right,
                m.gain,
                m.mute
            );
        }
    }
    if let Ok(store) = Store::open(&mut Nor).await {
        defmt::info!(
            "rack: audit keyed generation {} writable {}",
            store.generation(),
            store.writable()
        );
        for id in 0..N {
            if let Ok(Some(entry)) = store.get(&mut Nor, &key(id, false)).await {
                let mut b = [0; 5];
                if entry.version == 1
                    && entry.len == 5
                    && flash::read(entry.address, &mut b).is_ok()
                {
                    defmt::info!(
                        "rack: audit keyed mix {} inputs {}/{} level {} dB/10 mute {}",
                        id,
                        b[0],
                        b[1],
                        i16::from_le_bytes([b[2], b[3]]),
                        b[4] != 0
                    );
                }
            }
        }
    }
}
