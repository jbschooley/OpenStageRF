// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native single-carrier layout boundary. All adapters submit this revisioned request;
//! only the audio task publishes applied state, after the generation boundary.
use crate::{LinkConfig, MAX_MIXES};
use core::cell::RefCell;
use embassy_sync::{
    blocking_mutex::{raw::CriticalSectionRawMutex, Mutex},
    channel::Channel,
};
use osrf_link_mode::{LinkMode, Width as AirWidth};
pub use osrf_mix_layout::record::Record;
pub use osrf_mix_layout::{
    Admission, Catalog, Entries, Error, Layout, Mix, Request, Row, Usage, Width,
};
#[derive(Clone, Copy)]
pub struct Caps {
    pub modes: &'static [&'static LinkMode],
    pub payload_bytes: usize,
    pub in_band: bool,
    /// Separate encoder cores currently have a fixed compiled layout.
    pub fixed: Option<&'static [AirWidth]>,
    /// Explicit permission for width-dependent coding. A single shared codeword
    /// does not need this override.
    pub mixed_width: bool,
}
impl Caps {
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub fn profile(
        &self,
        layout: &Layout,
    ) -> Result<&'static osrf_link_mode::profiles::LinkProfile, Error> {
        layout.validate()?;
        let mode = *osrf_link_mode::MENU
            .get(layout.mode as usize)
            .ok_or(Error::Invalid)?;
        if !self.modes.iter().any(|m| m.id == mode.id) {
            return Err(Error::Unavailable);
        }
        let mut widths = heapless::Vec::<AirWidth, MAX_MIXES>::new();
        for mix in layout.entries.iter().filter(|m| m.active) {
            widths
                .push(match mix.width {
                    Width::Mono => AirWidth::Mono,
                    Width::Stereo => AirWidth::Stereo,
                })
                .map_err(|_| Error::NoCapacity)?;
        }
        if !self.mixed_width
            && widths.iter().any(|w| *w != widths[0])
            && mode.one_code(&widths).is_none()
        {
            return Err(Error::Unavailable);
        }
        if self.fixed.is_some_and(|f| f != widths.as_slice()) {
            return Err(Error::Unavailable);
        }
        let profile = osrf_link_mode::profiles::find(mode, &widths).ok_or(Error::NoProfile)?;
        // Build support is independent of registry membership (e.g. ten-bit HQ).
        osrf_audio::BlockPlan::new(mode, profile.layout).map_err(|_| Error::Unavailable)?;
        if osrf_link_mode::layouts::units(&widths) > mode.unit_capacity(self.payload_bytes as u32, self.in_band).min(MAX_MIXES as u16) as u32 {
            return Err(Error::NoCapacity);
        }
        let bits = mode.bits_per_block(&widths) - osrf_link_mode::BLOCK_HEADER_BITS;
        if bits + self.in_band as u32 > self.payload_bytes as u32 * 8
            || self.payload_bytes > osrf_audio::MAX_BLOCK_BYTES
        {
            return Err(Error::NoCapacity);
        }
        Ok(profile)
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub fn catalog(&self, mode: u8) -> Result<Catalog, Error> {
        let total = (self.payload_bytes as u32)
            .checked_mul(8)
            .and_then(|n| n.checked_sub(self.in_band as u32))
            .ok_or(Error::Invalid)?;
        let mut out = Catalog::new(mode, total)?;
        for &(_, widths) in &osrf_link_mode::layouts::REGISTRY {
            if widths.len() > MAX_MIXES {
                continue;
            }
            let entries = widths
                .iter()
                .enumerate()
                .map(|(i, w)| Mix {
                    id: i as u8,
                    width: if *w == AirWidth::Mono {
                        Width::Mono
                    } else {
                        Width::Stereo
                    },
                    active: true,
                })
                .collect();
            let layout = Layout { mode, entries };
            if let Ok(used) = self.usage(mode, &layout.entries) {
                let mask = widths.iter().enumerate().fold(0, |bits, (i, w)| {
                    bits | if *w == AirWidth::Stereo { 1 << i } else { 0 }
                });
                out.insert(Row {
                    count: widths.len() as u8,
                    stereo_mask: mask,
                    used: used.used,
                })?;
            }
        }
        Ok(out)
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub fn record(&self, layout: &Layout) -> Result<Record, Error> {
        Ok(Record {
            profile: self.profile(layout)?.id,
            entries: layout.entries.clone(),
        })
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub fn restore(&self, record: &Record) -> Result<Layout, Error> {
        let p = osrf_link_mode::profiles::by_id(record.profile).ok_or(Error::Unavailable)?;
        let mode = osrf_link_mode::menu_index(p.mode).ok_or(Error::Unavailable)?;
        let layout = Layout {
            mode,
            entries: record.entries.clone(),
        };
        if self.profile(&layout)?.id != record.profile {
            return Err(Error::Invalid);
        }
        Ok(layout)
    }
}
impl Admission for Caps {
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    fn usage(&self, mode: u8, entries: &[Mix]) -> Result<Usage, Error> {
        let layout = Layout {
            mode,
            entries: Entries::from_slice(entries).map_err(|_| Error::Invalid)?,
        };
        let p = self.profile(&layout)?;
        Ok(Usage {
            used: p.mode.bits_per_block(p.layout) - osrf_link_mode::BLOCK_HEADER_BITS,
            total: self.payload_bytes as u32 * 8 - self.in_band as u32,
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub revision: u32,
    pub layout: Layout,
}
struct State {
    caps: Option<Caps>,
    current: Option<Snapshot>,
    boot: Option<Record>,
    locked: bool,
    enabled: bool,
    pending: bool,
    result: Option<(u32, Error)>,
}
pub struct Shared {
    state: Mutex<CriticalSectionRawMutex, RefCell<State>>,
    commands: Channel<CriticalSectionRawMutex, Request, 1>,
}
impl Shared {
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(RefCell::new(State {
                caps: None,
                current: None,
                boot: None,
                locked: false,
                enabled: false,
                pending: false,
                result: None,
            })),
            commands: Channel::new(),
        }
    }
    /// Board boot may preserve an unsupported/future record while allowing unrelated keys
    /// to be saved. Such a record must not be overwritten by this build's defaults.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub fn boot(&self, record: Option<Record>, locked: bool) {
        self.state.lock(|s| {
            let mut s = s.borrow_mut();
            s.boot = record;
            s.locked = locked;
        });
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub fn initialize(&self, caps: Caps, cfg: &LinkConfig, enabled: bool) -> Snapshot {
        let mode = osrf_link_mode::menu_index(cfg.mode()).unwrap_or(0);
        let default = Layout {
            mode,
            entries: cfg
                .layout
                .iter()
                .enumerate()
                .map(|(i, w)| Mix {
                    id: i as u8,
                    width: if *w == AirWidth::Mono {
                        Width::Mono
                    } else {
                        Width::Stereo
                    },
                    active: true,
                })
                .collect(),
        };
        self.state.lock(|s| {
            let mut s = s.borrow_mut();
            let layout = match s.boot.as_ref().map(|r| caps.restore(r)) {
                Some(Ok(l)) => l,
                // A record of a retired profile family was written by an older image, not a
                // future one: nothing this build could lose by replacing it. Keep its mixes
                // in the configured mode when they fit, else the default; editing stays on.
                Some(Err(_)) if s.boot.as_ref().is_some_and(|r| {
                    osrf_link_mode::profiles::RETIRED_FAMILIES.contains(&((r.profile >> 8) as u8))
                }) => {
                    let kept = Layout {
                        mode,
                        entries: s.boot.as_ref().map(|r| r.entries.clone()).unwrap_or_default(),
                    };
                    if caps.profile(&kept).is_ok() { kept } else { default }
                }
                Some(Err(_)) => {
                    s.locked = true;
                    default
                }
                None => default,
            };
            let current = Snapshot {
                revision: 1,
                layout,
            };
            s.caps = Some(caps);
            s.enabled = enabled && !s.locked;
            s.current = Some(current.clone());
            current
        })
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    /// Transport-side mirror only: the audio owner remains authoritative. Pending
    /// requests stay pending until its observed revision changes or a failure arrives.
    pub fn observe_remote(&self, caps: Caps, snapshot: Snapshot, result: Option<(u32, Error)>) {
        self.state.lock(|s| {
            let mut s=s.borrow_mut();
            let changed=s.current.as_ref().is_none_or(|v|v.revision!=snapshot.revision);
            s.caps=Some(caps);s.enabled=true;s.current=Some(snapshot);
            if changed || result.is_some() {s.pending=false;}
            s.result=result;
        });
    }
    /// A control core forwards this request without applying it locally.
    pub fn take_for_transport(&self) -> Option<Request> { self.commands.try_receive().ok() }
    pub fn remote_failed(&self, revision:u32, error:Error) { self.failed(revision,error); }
    pub fn has_record(&self) -> bool {
        self.state.lock(|s| s.borrow().boot.is_some())
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub fn snapshot(&self) -> Option<Snapshot> {
        self.state.lock(|s| s.borrow().current.clone())
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub fn caps(&self) -> Option<Caps> {
        self.state.lock(|s| s.borrow().caps)
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub fn editable(&self) -> bool {
        self.state.lock(|s| {
            let s = s.borrow();
            s.enabled && !s.locked
        })
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub fn busy(&self) -> bool {
        self.state.lock(|s| s.borrow().pending)
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub fn stored(&self) -> Option<Record> {
        self.state.lock(|s| {
            let s = s.borrow();
            if s.locked || (!s.enabled && s.boot.is_none()) {
                return None;
            }
            s.current
                .as_ref()
                .and_then(|v| s.caps?.record(&v.layout).ok())
        })
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub fn result(&self) -> Option<(u32, Error)> {
        self.state.lock(|s| s.borrow().result)
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub fn queue(&self, request: Request) -> Result<(), Error> {
        self.state.lock(|s| {
            let mut s = s.borrow_mut();
            if !s.enabled || s.locked || s.pending {
                return Err(Error::Unavailable);
            }
            let current = s.current.as_ref().ok_or(Error::Unavailable)?;
            validate(current, &request, &s.caps.ok_or(Error::Unavailable)?)?;
            if request.layout == current.layout && request.definitions.is_empty() {
                return Ok(());
            }
            self.commands
                .try_send(request)
                .map_err(|_| Error::Unavailable)?;
            s.pending = true;
            s.result = None;
            Ok(())
        })
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub(crate) fn take(&self) -> Option<Request> {
        self.commands.try_receive().ok()
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub(crate) fn applied(&self, request: Request) {
        self.state.lock(|s| {
            let mut s = s.borrow_mut();
            let revision = s.current.as_ref().map_or(1, |v| v.revision.wrapping_add(1));
            s.current = Some(Snapshot {
                revision,
                layout: request.layout,
            });
            s.pending = false;
            s.result = None;
        });
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub(crate) fn failed(&self, revision: u32, error: Error) {
        self.state.lock(|s| {
            let mut s = s.borrow_mut();
            s.pending = false;
            s.result = Some((revision, error));
        });
    }
    /// Legacy operator mode switches still publish complete state and invalidate drafts.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub(crate) fn mode_applied(&self, mode: u8) {
        self.state.lock(|s| {
            let mut s = s.borrow_mut();
            if let Some(v) = s.current.as_mut() {
                if v.layout.mode != mode {
                    v.layout.mode = mode;
                    v.revision = v.revision.wrapping_add(1);
                }
            }
        });
    }
}
#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
#[inline(never)]
pub fn validate(current: &Snapshot, request: &Request, caps: &Caps) -> Result<(), Error> {
    if request.revision != current.revision {
        return Err(Error::Stale);
    }
    if request.radio != 0 || request.layout.clone().canonical() != request.layout {
        return Err(Error::Invalid);
    }
    osrf_mix_layout::validate_definitions(&request.definitions,&request.layout)?;
    caps.profile(&request.layout)?;
    if request.layout.mode != current.layout.mode && !request.confirm_deactivation {
        let n = current
            .layout
            .entries
            .iter()
            .filter(|old| {
                old.active
                    && !request
                        .layout
                        .entries
                        .iter()
                        .any(|m| m.id == old.id && m.active)
            })
            .count();
        if n > 0 {
            return Err(Error::Confirm(n as u8));
        }
    }
    Ok(())
}

/// Current stable definition, including inactive settings and profile defaults.
#[cfg_attr(feature="cold-ocram",link_section=".osrf_cold.layout")]
#[inline(never)]
pub fn definition(link:&crate::RackLink,cfg:&LinkConfig,id:u8)->Option<osrf_mix_layout::Definition> {
    let i=id as usize;if i>=osrf_mix_layout::MAX{return None;}
    let name=link.mix_names.lock(|s|s.borrow()[i]).unwrap_or_else(||osrf_link_mode::label::pad(cfg.labels.get(i).copied().unwrap_or("")).unwrap_or([b' ';8]));
    let settings=link.mix_settings.lock(|s|s.borrow()[i]).map_or(osrf_mix_layout::Settings::SILENT,|v|osrf_mix_layout::Settings{left:v.left,right:v.right,gain:v.gain,mute:v.mute});
    Some(osrf_mix_layout::Definition{name,settings})
}
#[cfg_attr(feature="cold-ocram",link_section=".osrf_cold.layout")]
#[inline(never)]
fn check_definitions<F:osrf_audio::io::MixFeed>(feed:&F,link:&crate::RackLink,cfg:&LinkConfig,request:&Request)->Result<(),Error>{
    osrf_mix_layout::validate_definitions(&request.definitions,&request.layout)?;
    for e in &request.definitions {
        if definition(link,cfg,e.id)!=Some(e.before){return Err(Error::Stale);}
        if [e.after.settings.left,e.after.settings.right].iter().any(|ch|*ch!=255 && *ch as usize>=feed.input_channels()){return Err(Error::Invalid);}
    }
    Ok(())
}
#[cfg_attr(feature="cold-ocram",link_section=".osrf_cold.layout")]
#[inline(never)]
fn store_definitions(link:&crate::RackLink,request:&Request){
    for e in &request.definitions {
        link.mix_names.lock(|s|s.borrow_mut()[e.id as usize]=Some(e.after.name));
        let v=e.after.settings;
        link.mix_settings.lock(|s|s.borrow_mut()[e.id as usize]=Some(crate::AppliedMix{left:v.left,right:v.right,gain:v.gain,mute:v.mute}));
    }
}

/// Capture defaults by stable ID before positions can move. New definitions deliberately
/// begin silent; they never inherit the previous occupant's routes or level.
#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
pub(crate) fn seed<F: osrf_audio::io::MixFeed>(
    feed: &F,
    link: &crate::RackLink,
    labels: &osrf_audio::control::Labels,
    count: usize,
) {
    link.mix_settings.lock(|s| {
        let mut s = s.borrow_mut();
        for p in 0..count {
            if let (Some(id), Some(r)) = (labels.id(p).checked_sub(1), feed.route(p)) {
                if let Some(dst) = s.get_mut(id as usize) {
                    if dst.is_none() {
                        let (gain, mute) = osrf_audio::gain::MASTER.get(p).unwrap_or((0, false));
                        *dst = Some(crate::AppliedMix {
                            left: r.left,
                            right: r.right,
                            gain,
                            mute,
                        });
                    }
                }
            }
        }
    });
}
#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
pub(crate) fn routes<F: osrf_audio::io::MixFeed>(
    feed: &mut F,
    link: &crate::RackLink,
    next: &Layout,
) -> Result<[crate::AppliedMix; MAX_MIXES], Error> {
    routes_with_definitions(feed,link,next,&[])
}
#[cfg_attr(feature="cold-ocram",link_section=".osrf_cold.layout")]
#[inline(never)]
fn routes_with_definitions<F:osrf_audio::io::MixFeed>(feed:&mut F,link:&crate::RackLink,next:&Layout,edits:&[osrf_mix_layout::DefinitionEdit])->Result<[crate::AppliedMix;MAX_MIXES],Error>{
    let saved = link.mix_settings.lock(|s| *s.borrow());
    let silent = crate::AppliedMix {
        left: 255,
        right: 255,
        gain: 0,
        mute: false,
    };
    let mut settings = [silent; MAX_MIXES];
    let mut routes = heapless::Vec::<osrf_audio::input::Route, MAX_MIXES>::new();
    for (p, m) in next.entries.iter().filter(|m| m.active).enumerate() {
        if p >= MAX_MIXES {
            return Err(Error::NoCapacity);
        }
        let v = if let Some(e)=edits.iter().find(|e|e.id==m.id){let v=e.after.settings;crate::AppliedMix{left:v.left,right:v.right,gain:v.gain,mute:v.mute}}
            else {saved.get(m.id as usize).ok_or(Error::Invalid)?.unwrap_or(silent)};
        if !(-900..=100).contains(&v.gain) {
            return Err(Error::Invalid);
        }
        settings[p] = v;
        routes
            .push(osrf_audio::input::Route::stereo(v.left, v.right))
            .map_err(|_| Error::NoCapacity)?;
    }
    feed.set_routes(&routes).map_err(|_| Error::Unavailable)?;
    Ok(settings)
}
#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
pub(crate) fn place(
    link: &crate::RackLink,
    pump: &mut osrf_audio_runtime::TxPump,
    cfg: &LinkConfig,
    next: &Layout,
    settings: &[crate::AppliedMix; MAX_MIXES],
) {
    let names = link.mix_names.lock(|s| *s.borrow());
    let mut p = 0;
    for m in next.entries.iter().filter(|m| m.active) {
        let name = names[m.id as usize]
            .as_ref()
            .and_then(|n| core::str::from_utf8(n).ok())
            .unwrap_or_else(|| cfg.labels.get(m.id as usize).copied().unwrap_or(""));
        let _ = pump.set_label(p, name);
        pump.set_mix_id(p, m.id + 1);
        let v = settings[p];
        osrf_audio::gain::MASTER.set(p, v.gain, v.mute);
        link.mix_settings
            .lock(|s| s.borrow_mut()[m.id as usize] = Some(v));
        p += 1;
    }
    for unused in p..osrf_audio::control::MAX_LABELS {
        let _ = pump.set_label(unused, "");
        pump.set_mix_id(unused, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppliedMix, RackLink};
    use osrf_audio::input::{ChannelBlock, ChannelSource, Route, Router};
    use osrf_link_mode::{DIRECT, DUAL_STEREO, STANDARD};
    const MODES: [&LinkMode; 2] = [&STANDARD, &DIRECT];
    #[cfg(feature = "hq")]
    #[test]
    fn hq_admission_and_persistence_use_menu_indices_and_stable_profiles() {
        let caps = Caps { modes: &[&STANDARD, &osrf_link_mode::HIGH_QUALITY, &osrf_link_mode::MAX_QUALITY], ..caps() };
        for (mode, stable_id, menu) in [(&osrf_link_mode::HIGH_QUALITY, 6, 5), (&osrf_link_mode::MAX_QUALITY, 7, 6)] {
            assert_eq!(mode.id, stable_id);
            assert_eq!(osrf_link_mode::menu_index(mode), Some(menu));
            let mut layout = Layout { mode: menu, entries: heapless::Vec::new() };
            for id in [3, 9] {
                layout.entries.push(Mix { id, width: Width::Mono, active: true }).unwrap();
            }
            layout.entries.push(Mix { id: 14, width: Width::Stereo, active: false }).unwrap();
            assert_eq!(caps.profile(&layout).unwrap().mode.id, stable_id);
            assert_eq!(caps.restore(&caps.record(&layout).unwrap()).unwrap(), layout);
            let mut too_wide = layout.clone();
            too_wide.entries[2].active = true;
            assert!(caps.profile(&too_wide).is_err());
            assert_eq!(caps.catalog(menu).unwrap().rows().len(), 3);
        }
    }

    #[test]
    fn control_mirror_waits_for_audio_revision_or_failure() {
        let shared = Shared::new();
        let observed = shared.initialize(caps(), &cfg(), true);
        let mut desired = observed.layout.clone();
        desired.entries.swap(0, 1);
        let request = Request { radio: 0, revision: observed.revision, layout: desired.clone(), confirm_deactivation: false, definitions: Default::default() };
        shared.queue(request.clone()).unwrap();
        assert!(shared.busy());
        assert_eq!(shared.take_for_transport(), Some(request));
        shared.observe_remote(caps(), observed.clone(), None);
        assert!(shared.busy());
        assert_eq!(shared.snapshot(), Some(observed.clone()));
        let applied = Snapshot { revision: observed.revision + 1, layout: desired };
        shared.observe_remote(caps(), applied.clone(), None);
        assert!(!shared.busy());
        assert_eq!(shared.snapshot(), Some(applied.clone()));
        let request = Request { radio: 0, revision: applied.revision, layout: observed.layout, confirm_deactivation: false, definitions: Default::default() };
        shared.queue(request).unwrap();
        shared.take_for_transport().unwrap();
        shared.observe_remote(caps(), applied.clone(), Some((applied.revision, Error::Unavailable)));
        assert!(!shared.busy());
        assert_eq!(shared.snapshot(), Some(applied.clone()));
        assert_eq!(shared.result(), Some((applied.revision, Error::Unavailable)));
    }

    fn cfg() -> LinkConfig {
        LinkConfig {
            name: "test",
            modes: &MODES,
            layout: &DUAL_STEREO,
            labels: &["A", "B"],
            mix: 0,
            listen: osrf_link_mode::Listen::Stereo,
            rate_match: false,
            stream_crypto: osrf_crypto::stream::StreamKind::ChaCha20Poly1305,
            in_band_control: true,
        }
    }
    fn caps() -> Caps {
        Caps {
            modes: &MODES,
            payload_bytes: osrf_link_mode::radio::SI4463_DUAL_1M.block_payload_bytes,
            in_band: true,
            fixed: None,
            mixed_width: false,
        }
    }
    struct Source;
    impl ChannelSource for Source {
        type Error = ();
        fn channels(&self) -> usize {
            2
        }
        async fn read_channels(&mut self, _: &mut [ChannelBlock]) -> Result<(), ()> {
            Ok(())
        }
    }
    #[test]
    fn admission_and_catalog_intersect_radio_registry_build_and_policy() {
        let c = caps();
        for &(_, widths) in &osrf_link_mode::layouts::REGISTRY {
            let layout = Layout {
                mode: 0,
                entries: widths
                    .iter()
                    .enumerate()
                    .map(|(i, w)| Mix {
                        id: i as u8,
                        width: if *w == AirWidth::Mono {
                            Width::Mono
                        } else {
                            Width::Stereo
                        },
                        active: true,
                    })
                    .collect(),
            };
            let host = c.usage(0, &layout.entries);
            let catalog = c.catalog(0).unwrap();
            assert_eq!(
                catalog.usage(0, &layout.entries),
                host.as_ref().map(|u| *u).map_err(|_| Error::NoProfile)
            );
            if let Ok(usage) = host {
                let p = c.profile(&layout).unwrap();
                let plan = osrf_audio::BlockPlan::new(p.mode, p.layout).unwrap();
                assert_eq!(plan.total_bits, usage.used);
                assert!(widths.len() <= MAX_MIXES);
                assert!(widths.iter().all(|w| *w == widths[0]) || p.mode.one_code(p.layout).is_some());
                assert!(
                    STANDARD.bits_per_block(widths) - osrf_link_mode::BLOCK_HEADER_BITS < osrf_link_mode::radio::SI4463_DUAL_1M.block_payload_bytes as u32 * 8
                );
            }
        }
        let layout = Shared::new().initialize(c, &cfg(), true).layout;
        let mut wrong = layout.clone();
        wrong.mode = osrf_link_mode::menu_index(&osrf_link_mode::RANGE).unwrap();
        assert_eq!(c.usage(wrong.mode, &wrong.entries), Err(Error::Unavailable));
        let mut fixed = c;
        fixed.fixed = Some(&DUAL_STEREO);
        let mut one = layout;
        one.entries.remove(1);
        assert_eq!(fixed.usage(one.mode, &one.entries), Err(Error::Unavailable));
    }
    #[test]
    fn mixed_width_guard_allows_shared_block_codes_but_keeps_other_modes_gated() {
        let mut c = caps();
        c.modes = &[&STANDARD, &osrf_link_mode::LOW_LATENCY];
        let mut layout = Shared::new().initialize(c, &cfg(), true).layout;
        layout.entries[0].width = Width::Mono;
        let p = c.profile(&layout).unwrap();
        assert!(p.mode.one_code(p.layout).is_some());
        assert_eq!(c.catalog(layout.mode).unwrap().usage(layout.mode, &layout.entries), c.usage(layout.mode, &layout.entries));
        // Low latency has no shared BCH codeword. Merely fitting does not
        // bypass the conservative gate for modes outside the explicit exception.
        layout.mode = osrf_link_mode::menu_index(&osrf_link_mode::LOW_LATENCY).unwrap();
        assert!(matches!(c.profile(&layout), Err(Error::Unavailable)));
        let mut permitted = c;
        permitted.mixed_width = true;
        assert!(permitted.profile(&layout).is_ok());
        // The fixed separate-core encoder constraint remains independent.
        layout.mode = osrf_link_mode::menu_index(&STANDARD).unwrap();
        let mut fixed = c;
        fixed.fixed = Some(&DUAL_STEREO);
        assert!(matches!(fixed.profile(&layout), Err(Error::Unavailable)));
    }
    #[test]
    fn revisions_confirmations_and_pending_publication_are_authoritative() {
        let shared = Shared::new();
        let current = shared.initialize(caps(), &cfg(), true);
        let mut next = current.layout.clone();
        next.entries.swap(0, 1);
        let request = Request { definitions:Default::default(),
            radio: 0,
            revision: current.revision,
            layout: next.clone(),
            confirm_deactivation: false,
        };
        shared.queue(request.clone()).unwrap();
        assert!(shared.busy());
        assert_eq!(shared.snapshot(), Some(current.clone()));
        assert_eq!(shared.queue(request.clone()), Err(Error::Unavailable));
        let request = shared.take().unwrap();
        shared.applied(request.clone());
        assert!(!shared.busy());
        assert_eq!(shared.snapshot().unwrap().layout, next);
        assert_eq!(shared.queue(request), Err(Error::Stale));
        let current = shared.snapshot().unwrap();
        let mut next = current.layout.clone();
        next.mode = osrf_link_mode::menu_index(&DIRECT).unwrap();
        next.entries[1].active = false;
        let mut request = Request { definitions:Default::default(),
            radio: 0,
            revision: current.revision,
            layout: next,
            confirm_deactivation: false,
        };
        assert_eq!(shared.queue(request.clone()), Err(Error::Confirm(1)));
        assert_eq!(shared.snapshot(), Some(current));
        request.confirm_deactivation = true;
        shared.queue(request.clone()).unwrap();
        shared.take().unwrap();
        shared.failed(request.revision, Error::Unavailable);
        assert!(!shared.busy());
        assert_eq!(
            shared.result(),
            Some((request.revision, Error::Unavailable))
        );
    }
    #[test]
    fn opaque_unknown_or_unavailable_profiles_preserve_record_and_gate_edits() {
        let shared = Shared::new();
        let initial = shared.initialize(caps(), &cfg(), true);
        let mut saved = caps().record(&initial.layout).unwrap();
        saved.profile = 0xffff;
        shared.boot(Some(saved.clone()), false);
        let state = shared.initialize(caps(), &cfg(), true);
        assert_eq!(state.layout, initial.layout);
        assert!(!shared.editable());
        assert!(shared.stored().is_none());
        assert_eq!(shared.state.lock(|s| s.borrow().boot.clone()), Some(saved));
        assert_eq!(
            shared.queue(Request { definitions:Default::default(),
                radio: 0,
                revision: state.revision,
                layout: state.layout,
                confirm_deactivation: false
            }),
            Err(Error::Unavailable)
        );
        let shared = Shared::new();
        shared.boot(None, true);
        shared.initialize(caps(), &cfg(), true);
        assert!(!shared.editable());
        assert!(shared.stored().is_none());
    }
    #[test]
    fn retired_family_record_does_not_lock_link_mode_changes() {
        // The VisionCB rack (configs/rt1176_visioncb_rack.toml): its seven modes, the 39-byte
        // dual_gapless block, control in band.  Its flash held `standard` [S, S] as profile
        // 0x0700 (family 7, retired 2026-10-24), which restore() refuses as Unavailable.
        static RACK: [&LinkMode; 7] = [
            &STANDARD, &osrf_link_mode::CLEAR, &DIRECT, &osrf_link_mode::LOW_LATENCY,
            &osrf_link_mode::RANGE, &osrf_link_mode::HIGH_QUALITY, &osrf_link_mode::MAX_QUALITY,
        ];
        let cfg = LinkConfig { modes: &RACK, ..cfg() };
        let caps = Caps { modes: &RACK, payload_bytes: 39, in_band: true, fixed: None, mixed_width: false };
        let stereo = |n: u8| -> Entries { (0..n).map(|id| Mix { id, width: Width::Stereo, active: true }).collect() };
        let old = Record { profile: 0x0700, entries: stereo(2) };
        assert!(osrf_link_mode::profiles::by_id(0x0700).is_none());
        assert_eq!(caps.restore(&old), Err(Error::Unavailable));
        let mut targets = std::vec![(&osrf_link_mode::LOW_LATENCY, 2), (&DIRECT, 2)];
        if cfg!(feature = "hq") {
            targets.extend([(&osrf_link_mode::HIGH_QUALITY, 1), (&osrf_link_mode::MAX_QUALITY, 1)]);
        }
        for (mode, n) in targets {
            let shared = Shared::new();
            shared.boot(Some(old.clone()), false);
            let state = shared.initialize(caps, &cfg, true);
            assert_eq!(state.layout, Layout { mode: osrf_link_mode::menu_index(&STANDARD).unwrap(), entries: stereo(2) });
            assert!(shared.editable());
            assert_eq!(shared.stored().map(|r| r.profile), Some(0x1300));
            let layout = Layout { mode: osrf_link_mode::menu_index(mode).unwrap(), entries: stereo(n) };
            assert_eq!(
                shared.queue(Request { definitions: Default::default(), radio: 0, revision: state.revision, layout, confirm_deactivation: true }),
                Ok(()),
                "{}",
                mode.name
            );
        }
        // an unknown family is still a future record: preserved, editing locked
        let shared = Shared::new();
        shared.boot(Some(Record { profile: 0xFE00, entries: stereo(2) }), false);
        shared.initialize(caps, &cfg, true);
        assert!(!shared.editable());
    }
    #[test]
    fn boot_restores_sparse_ids_inactive_definitions_and_mode_from_stable_profile() {
        let shared = Shared::new();
        let initial = shared.initialize(caps(), &cfg(), true);
        let mut layout = initial.layout;
        layout.entries[0].id = 15;
        layout.entries[1].id = 7;
        for id in [0, 1, 2, 3, 4, 5, 6, 8, 9, 10, 11, 12, 13, 14] {
            layout
                .entries
                .push(Mix {
                    id,
                    width: Width::Mono,
                    active: false,
                })
                .unwrap();
        }
        let record = caps().record(&layout).unwrap();
        shared.boot(Some(record.clone()), false);
        assert_eq!(shared.initialize(caps(), &cfg(), true).layout, layout);
        assert_eq!(shared.stored(), Some(record));
        assert_eq!(layout.entries.len(), 16);
    }
    #[test]
    fn format_round_trip_retains_both_input_ids_and_master_settings() {
        let link = RackLink::new();
        let mut layout = link.layouts.initialize(caps(), &cfg(), true).layout;
        let saved = AppliedMix { left: 0, right: 1, gain: -25, mute: false };
        link.mix_settings.lock(|s| s.borrow_mut()[0] = Some(saved));
        let mut feed = Router::new(Source, [Route::stereo(0, 1); MAX_MIXES]);
        for width in [Width::Mono, Width::Stereo] {
            layout.entries[0].width = width;
            let settings = routes(&mut feed, &link, &layout).unwrap();
            assert_eq!(settings[0], saved);
            assert_eq!(feed.routes()[0], Route::stereo(0, 1));
            let bytes = caps().record(&layout).unwrap().encode().unwrap();
            assert_eq!(caps().restore(&Record::decode(&bytes).unwrap()).unwrap(), layout);
            assert_eq!(link.mix_settings.lock(|s| s.borrow()[0]), Some(saved));
        }
    }
    #[test]
    fn routing_names_and_master_follow_ids_and_refused_batch_changes_nothing() {
        let _guard = crate::TEST_AUDIO_STATE.lock().unwrap();
        osrf_audio::gain::MASTER.reset();
        let link = RackLink::new();
        let initial = link.layouts.initialize(caps(), &cfg(), true);
        let mut feed = Router::new(
            Source,
            [Route::mono(0), Route::mono(1), Route::SILENT, Route::SILENT],
        );
        let p = osrf_audio::BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap();
        let mut pump = osrf_audio_runtime::TxPump::new(
            p,
            &[3; osrf_crypto::KEY_LEN],
            1,
            osrf_audio::frame::FrameLayout::bare(39),
            &["A", "B"],
            cfg().stream_crypto,
        );
        osrf_audio::gain::MASTER.set(0, -120, false);
        osrf_audio::gain::MASTER.set(1, -30, true);
        seed(&feed, &link, pump.labels(), 2);
        let mut next = initial.layout.clone();
        next.entries.swap(0, 1);
        let settings = routes(&mut feed, &link, &next).unwrap();
        place(&link, &mut pump, &cfg(), &next, &settings);
        assert_eq!(feed.routes()[0], Route::mono(1));
        assert_eq!(feed.routes()[1], Route::mono(0));
        assert_eq!((pump.labels().id(0), pump.labels().label(0)), (2, "B"));
        assert_eq!(osrf_audio::gain::MASTER.get(0), Some((-30, true)));
        assert_eq!(osrf_audio::gain::MASTER.get(1), Some((-120, false)));
        // New definitions start silent, not from an old position's occupant.
        next.entries[0].id = 15;
        let settings = routes(&mut feed, &link, &next).unwrap();
        place(&link, &mut pump, &cfg(), &next, &settings);
        assert_eq!(feed.routes()[0], Route::SILENT);
        assert_eq!(osrf_audio::gain::MASTER.get(0), Some((0, false)));
        let before = *feed.routes();
        let ids = *pump.labels();
        let saved = link.mix_settings.lock(|s| *s.borrow());
        link.mix_settings.lock(|s| {
            s.borrow_mut()[0] = Some(AppliedMix {
                left: 9,
                right: 0,
                gain: 0,
                mute: false,
            })
        });
        assert_eq!(
            routes(&mut feed, &link, &initial.layout),
            Err(Error::Unavailable)
        );
        assert_eq!(*feed.routes(), before);
        assert_eq!(*pump.labels(), ids);
        link.mix_settings.lock(|s| *s.borrow_mut() = saved);
    }
}

/// Cold, synchronous control work between audio frames. No flash or catalog scans on
/// this path. Route failure cancels before any new-generation descriptor is sent.
#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
#[inline(never)]
pub(crate) fn service<F: osrf_audio::io::MixFeed>(
    feed: &mut F,
    link: &crate::RackLink,
    cfg: &LinkConfig,
    caps: &Caps,
    pump: &mut osrf_audio_runtime::TxPump,
    pending: &mut Option<Request>,
) -> Option<osrf_audio_runtime::Switch> {
    if let Some(request) = link.layouts.take() {
        let result = (|| {
            let current = link.layouts.snapshot().ok_or(Error::Unavailable)?;
            validate(&current, &request, caps)?;
            check_definitions(feed,link,cfg,&request)?;
            if pump.pending_follow().is_some() {
                return Err(Error::Unavailable);
            }
            if current.layout==request.layout && !request.definitions.is_empty(){
                let settings=routes_with_definitions(feed,link,&request.layout,&request.definitions)?;
                store_definitions(link,&request);place(link,pump,cfg,&request.layout,&settings);
                return Ok(false);
            }
            let p = caps.profile(&request.layout)?;
            let at = pump.period().wrapping_add(osrf_audio_runtime::SWITCH_HOLD);
            pump.schedule_layout_switch(p.mode, p.layout, at)
                .map(|_|true).map_err(|_| Error::Unavailable)
        })();
        match result {
            Ok(true) => *pending = Some(request),
            Ok(false) => link.layouts.applied(request),
            Err(e) => link.layouts.failed(request.revision, e),
        }
    }
    if !pump.switch_due() {
        return None;
    }
    let placement = if let Some(request) = pending.as_ref() {
        match check_definitions(feed,link,cfg,request).and_then(|_|routes_with_definitions(feed, link, &request.layout,&request.definitions)) {
            Ok(settings) => Some(settings),
            Err(e) => {
                let revision = request.revision;
                pump.cancel_switch();
                *pending = None;
                link.layouts.failed(revision, e);
                return None;
            }
        }
    } else {
        None
    };
    let sw = pump.apply_switch()?;
    if let Some(p) = sw.plan {
        if let (Some(request), Some(settings)) = (pending.take(), placement) {
            store_definitions(link,&request);
            place(link, pump, cfg, &request.layout, &settings);
            while link.commands.try_receive().is_ok() {}
            link.layouts.applied(request);
        } else {
            link.layouts
                .mode_applied(osrf_link_mode::menu_index(p.mode).unwrap_or(0));
        }
    }
    Some(sw)
}

#[cfg(test)]
mod executor_tests {
    use super::*;
    use crate::{AppliedMix, LinkConfig, RackLink};
    use osrf_audio::{
        frame::FrameLayout,
        input::{ChannelBlock, ChannelSource, Route, Router},
    };
    use osrf_link_mode::{DUAL_STEREO, STANDARD};
    use osrf_phy_api::{
        block_on,
        sim::{shapes, Air, Impairments},
    };
    struct Source;
    impl ChannelSource for Source {
        type Error = ();
        fn channels(&self) -> usize {
            2
        }
        async fn read_channels(&mut self, _: &mut [ChannelBlock]) -> Result<(), ()> {
            Ok(())
        }
    }
    #[test]
    fn inactive_definition_saves_without_a_codec_switch_and_refuses_stale_overwrite() {
        let _guard=crate::TEST_AUDIO_STATE.lock().unwrap();
        osrf_audio::gain::MASTER.reset();
        let cfg=LinkConfig{name:"Rack",modes:&[&STANDARD],layout:&DUAL_STEREO,labels:&["A","B"],mix:0,listen:osrf_link_mode::Listen::Stereo,rate_match:false,stream_crypto:osrf_crypto::stream::StreamKind::ChaCha20Poly1305,in_band_control:true};
        let caps=Caps{modes:cfg.modes,payload_bytes:39,in_band:true,fixed:None,mixed_width:false};
        let link=RackLink::new();let initial=link.layouts.initialize(caps,&cfg,true);
        let mut feed=Router::new(Source,[Route::mono(0),Route::mono(1),Route::SILENT,Route::SILENT]);
        let plan=osrf_audio::BlockPlan::new(&STANDARD,&DUAL_STEREO).unwrap();
        let mut pump=osrf_audio_runtime::TxPump::new(plan,&[7;osrf_crypto::KEY_LEN],4,FrameLayout::bare(39),cfg.labels,cfg.stream_crypto);
        seed(&feed,&link,pump.labels(),2);
        // Retain a spare definition that is not transmitted.
        let mut layout=initial.layout.clone();layout.entries.push(Mix{id:9,width:Width::Mono,active:false}).unwrap();
        link.layouts.applied(Request{definitions:Default::default(),radio:0,revision:initial.revision,layout:layout.clone(),confirm_deactivation:false});
        let before=definition(&link,&cfg,9).unwrap();let after=osrf_mix_layout::Definition{name:*b"Keys    ",settings:osrf_mix_layout::Settings{left:0,right:1,gain:-120,mute:true}};
        let revision=link.layouts.snapshot().unwrap().revision;
        let mut request=Request{definitions:[osrf_mix_layout::DefinitionEdit{id:9,before,after}].into_iter().collect(),radio:0,revision,layout,confirm_deactivation:false};
        let mut pending=None;let routes=*feed.routes();
        link.layouts.queue(request.clone()).unwrap();
        assert!(service(&mut feed,&link,&cfg,&caps,&mut pump,&mut pending).is_none());
        assert_eq!(definition(&link,&cfg,9),Some(after));assert_eq!(*feed.routes(),routes);
        assert!(pump.pending_switch().is_none());assert!(pending.is_none());assert_eq!(pump.plan().generation,0);
        // A current layout revision does not grant permission to overwrite stale settings.
        request.revision=link.layouts.snapshot().unwrap().revision;
        link.layouts.queue(request.clone()).unwrap();service(&mut feed,&link,&cfg,&caps,&mut pump,&mut pending);
        assert_eq!(link.layouts.result(),Some((request.revision,Error::Stale)));
        assert_eq!(definition(&link,&cfg,9),Some(after));
        // Source validation also covers inactive definitions.
        request.definitions[0].before=after;request.definitions[0].after.settings.left=9;
        link.layouts.queue(request.clone()).unwrap();service(&mut feed,&link,&cfg,&caps,&mut pump,&mut pending);
        assert_eq!(link.layouts.result(),Some((request.revision,Error::Invalid)));
        assert_eq!(definition(&link,&cfg,9),Some(after));assert_eq!(*feed.routes(),routes);
    }
    #[test]
    fn real_pump_boundary_commits_count_ids_and_settings_or_cancels_atomically() {
        let _guard = crate::TEST_AUDIO_STATE.lock().unwrap();
        for refuse in [false, true] {
            osrf_audio::gain::MASTER.reset();
            let cfg = LinkConfig {
                name: "Rack",
                modes: &[&STANDARD],
                layout: &DUAL_STEREO,
                labels: &["A", "B"],
                mix: 0,
                listen: osrf_link_mode::Listen::Stereo,
                rate_match: false,
                stream_crypto: osrf_crypto::stream::StreamKind::ChaCha20Poly1305,
                in_band_control: true,
            };
            let caps = Caps {
                modes: cfg.modes,
                payload_bytes: osrf_link_mode::radio::SI4463_DUAL_1M.block_payload_bytes,
                in_band: true,
                fixed: None,
                mixed_width: false,
            };
            let link = RackLink::new();
            let original = link.layouts.initialize(caps, &cfg, true);
            let mut feed = Router::new(
                Source,
                [Route::mono(0), Route::mono(1), Route::SILENT, Route::SILENT],
            );
            let air = Air::new(shapes::STREAM_1);
            let mut phy = air.transmitter();
            let plan = osrf_audio::BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap();
            let mut pump = osrf_audio_runtime::TxPump::new(
                plan,
                &[7; osrf_crypto::KEY_LEN],
                4,
                FrameLayout::bare(39),
                cfg.labels,
                cfg.stream_crypto,
            );
            assert!(pump.set_in_band_control(39));
            seed(&feed, &link, pump.labels(), 2);
            let mut next = original.layout.clone();
            next.entries.swap(0, 1);
            next.entries[1].active = false;
            let request = Request { definitions:Default::default(),
                radio: 0,
                revision: original.revision,
                layout: next.clone(),
                confirm_deactivation: false,
            };
            link.layouts.queue(request).unwrap();
            if refuse {
                link.mix_settings.lock(|s| {
                    s.borrow_mut()[1] = Some(AppliedMix {
                        left: 9,
                        right: 1,
                        gain: 0,
                        mute: false,
                    })
                });
            }
            let mut pending = None;
            let mut codecs = crate::codecs_for(&STANDARD, &DUAL_STEREO);
            let mut switched = 0;
            for period in 0..1600 {
                if period == 1499 {
                    link.commands
                        .try_send(crate::RackCommand::Route {
                            mix: 0,
                            left: 0,
                            right: 0,
                        })
                        .unwrap();
                }
                if let Some(sw) = service(&mut feed, &link, &cfg, &caps, &mut pump, &mut pending) {
                    assert_eq!(period, osrf_audio_runtime::SWITCH_HOLD);
                    let plan = sw.plan.unwrap();
                    crate::rebuild_codecs(&mut codecs, plan.mode, plan.layout);
                    switched += 1;
                }
                if period < osrf_audio_runtime::SWITCH_HOLD {
                    assert_eq!(link.layouts.snapshot(), Some(original.clone()));
                }
                let n = pump.plan().n_mixes;
                let [a, b, c, d] = &mut codecs;
                let mut encoders: [&mut dyn osrf_codec::Encoder; 4] =
                    [a.encoder(), b.encoder(), c.encoder(), d.encoder()];
                block_on(pump.step(&mut phy, &mut feed, &mut encoders[..n])).unwrap();
            }
            if refuse {
                assert_eq!(switched, 0);
                assert_eq!(pump.plan().generation, 0);
                assert_eq!(link.layouts.snapshot(), Some(original));
                assert_eq!(link.layouts.result(), Some((1, Error::Unavailable)));
                assert_eq!(feed.routes()[0], Route::mono(0));
                assert_eq!(feed.routes()[1], Route::mono(1));
                assert!(pump.pending_switch().is_none());
                assert!(pump.beacon().next.is_none());
            } else {
                assert_eq!(switched, 1);
                assert_eq!(pump.plan().generation, 1);
                assert_eq!(pump.plan().n_mixes, 1);
                assert_eq!(
                    link.layouts.snapshot(),
                    Some(Snapshot {
                        revision: 2,
                        layout: next.clone()
                    })
                );
                assert_eq!((pump.labels().id(0), pump.labels().label(0)), (2, "B"));
                assert_eq!(feed.routes()[0], Route::mono(1));
                assert!(link.commands.try_receive().is_err());
                let record = link.layouts.stored().unwrap();
                let encoded = record.encode().unwrap();
                let restored = Shared::new();
                restored.boot(Some(Record::decode(&encoded).unwrap()), false);
                assert_eq!(restored.initialize(caps, &cfg, true).layout, next);
                assert!(link.mix_settings.lock(|s| s.borrow()[0].is_some())); // inactive definition retained
            }
        }
    }
}
