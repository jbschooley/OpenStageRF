// SPDX-License-Identifier: AGPL-3.0-or-later
//! Optional semantic layout bridge. Catalog scans and transfers yield in this background
//! task; the audio task alone executes layout requests and publishes applied snapshots.
use crate::RACK_LINK;
use embassy_time::Timer;
use embedded_hal_async::i2c::I2c;
use osrf_app_audio_link::layout::{Caps, Catalog, Error, Row, Snapshot, Width};
use osrf_panel::{
    host::HostError,
    layouts::{self, Metadata, Packet},
    rack::View,
    state::{ACCEPTED, BUSY, INVALID, STALE},
};
pub struct Bridge {
    sent: Option<Metadata>,
    catalog: Option<Catalog>,
    modes: Option<osrf_panel::mode_catalog::Catalog>,
    mode: Option<u8>,
    inflight: Option<Packet>,
    last: layouts::Ledger,
}
impl Bridge {
    pub const fn new() -> Self {
        Self {
            sent: None,
            catalog: None,
            modes: None,
            mode: None,
            inflight: None,
            last: layouts::Ledger::new(),
        }
    }
    pub fn disconnect(&mut self) {
        self.sent = None;
        self.mode = None;
        self.catalog = None;
        self.modes = None;
        self.inflight = None;
        self.last = layouts::Ledger::new();
    }
    pub async fn service<I: I2c>(
        &mut self,
        bus: &mut I,
        session: u32,
        generation: u32,
        fresh: bool,
        view: &View,
        modes_supported: bool,
    ) -> Result<(), HostError<I::Error>> {
        if !RACK_LINK.layouts.editable() {
            return Ok(());
        }
        let Some(current) = RACK_LINK.layouts.snapshot() else {
            return Ok(());
        };
        let Some(caps) = RACK_LINK.layouts.caps() else {
            return Ok(());
        };
        if fresh && matches_view(&current, view) {
            if self.mode != Some(current.layout.mode) {
                self.catalog = Some(
                    catalog(caps, current.layout.mode)
                        .await
                        .map_err(|_| HostError::Protocol)?,
                );
                self.modes = if modes_supported {
                    Some(
                        mode_catalog(caps, current.layout.mode)
                            .await
                            .map_err(|_| HostError::Protocol)?,
                    )
                } else {
                    None
                };
                self.mode = Some(current.layout.mode);
            }
            let m = metadata(
                &current,
                view,
                session,
                generation,
                self.catalog.as_ref().unwrap().clone(),
                self.modes.clone(),
            );
            if self.sent.as_ref() != Some(&m) {
                if let Some(old) = self.sent.as_ref() {
                    let mut unchanged = m.clone();
                    unchanged.generation = old.generation;
                    if &unchanged == old {
                        layouts::rebind(bus, old, &m).await?;
                    } else {
                        layouts::publish(bus, &m).await?;
                    }
                } else {
                    layouts::publish(bus, &m).await?;
                }
                self.sent = Some(m);
            }
        }
        if let Some(p) = self.inflight.as_ref() {
            let result =
                if current.revision != p.request.revision && current.layout == p.request.layout {
                    Some(ACCEPTED)
                } else {
                    RACK_LINK
                        .layouts
                        .result()
                        .filter(|(r, _)| *r == p.request.revision)
                        .map(|(_, e)| status(e))
                };
            if let Some(result) = result {
                let p = self.inflight.take().unwrap();
                self.last.remember(p.clone(), result);
                layouts::result(bus, session, p.sequence, result).await?;
            }
        }
        if let Some(p) = layouts::request(bus).await? {
            if let Some(result) = self.last.lookup(&p) {
                layouts::result(bus, session, p.sequence, result).await?;
                return Ok(());
            }
            if let Some(old) = self.inflight.as_ref() {
                if old != &p {
                    layouts::result(bus, session, p.sequence, BUSY).await?;
                }
                return Ok(());
            }
            let result = if p.session != session || p.generation != generation || !fresh {
                Err(Error::Stale)
            } else {
                RACK_LINK.layouts.queue(p.request.clone())
            };
            match result {
                Ok(()) if current.layout != p.request.layout => self.inflight = Some(p),
                other => {
                    let result = other.map_or_else(status, |_| ACCEPTED);
                    self.last.remember(p.clone(), result);
                    layouts::result(bus, session, p.sequence, result).await?;
                }
            }
        }
        Ok(())
    }
}
fn status(e: Error) -> u8 {
    match e {
        Error::Stale => STALE,
        Error::Unavailable => BUSY,
        _ => INVALID,
    }
}
fn matches_view(current: &Snapshot, view: &View) -> bool {
    if !view.radios.first().is_some_and(|r| {
        osrf_link_mode::MENU
            .get(current.layout.mode as usize)
            .is_some_and(|m| r.profile == m.name)
    }) {
        return false;
    }
    let active = current.layout.entries.iter().filter(|m| m.active);
    if active.clone().count() != view.mixes.len() {
        return false;
    }
    active.enumerate().all(|(i, m)| {
        view.mix_ids[i] == m.id + 1
            && match (m.width, view.mixes[i]) {
                (Width::Mono, osrf_panel::rack::Width::Mono)
                | (Width::Stereo, osrf_panel::rack::Width::Stereo) => true,
                _ => false,
            }
    })
}
fn metadata(
    current: &Snapshot,
    _view: &View,
    session: u32,
    generation: u32,
    catalog: Catalog,
    modes: Option<osrf_panel::mode_catalog::Catalog>,
) -> Metadata {
    let names = RACK_LINK.mix_names.lock(|s| *s.borrow());
    let mut all = [[b' '; 8]; 16];
    for id in 0..16 {
        all[id] = names[id].unwrap_or_else(|| {
            osrf_link_mode::label::pad(crate::LINK.labels.get(id).copied().unwrap_or(""))
                .unwrap_or([b' '; 8])
        });
    }
    Metadata {
        session,
        generation,
        revision: current.revision,
        radio: 0,
        available: u16::MAX,
        layout: current.layout.clone(),
        catalog,
        modes,
        names: all,
        settings: RACK_LINK.mix_settings.lock(|s| {
            core::array::from_fn(|id| {
                s.borrow()[id].map_or(osrf_mix_layout::Settings::SILENT, |v| {
                    osrf_mix_layout::Settings {
                        left: v.left,
                        right: v.right,
                        gain: v.gain,
                        mute: v.mute,
                    }
                })
            })
        }),
    }
}
async fn mode_catalog(caps: Caps, current: u8) -> Result<osrf_panel::mode_catalog::Catalog, Error> {
    let total = caps.payload_bytes as u32 * 8 - caps.in_band as u32;
    let mut out = osrf_panel::mode_catalog::Catalog::new(total).map_err(|_| Error::Invalid)?;
    for mode in caps.modes {
        let id = osrf_link_mode::menu_index(mode).ok_or(Error::Unavailable)?;
        out.add_choice(id, mode.label).map_err(|_| Error::Invalid)?;
    }
    for mode in caps.modes {
        let id = osrf_link_mode::menu_index(mode).ok_or(Error::Unavailable)?;
        if id != current {
            let c = catalog(caps, id).await?;
            for row in c.rows() {
                out.insert(id, *row).map_err(|_| Error::NoCapacity)?;
            }
        }
        Timer::after_micros(10).await;
    }
    Ok(out)
}
async fn catalog(caps: Caps, mode: u8) -> Result<Catalog, Error> {
    use osrf_mix_layout::{Admission, Layout, Mix};
    let mut out = Catalog::new(mode, caps.payload_bytes as u32 * 8 - caps.in_band as u32)?;
    for &(_, widths) in &osrf_link_mode::layouts::REGISTRY {
        if widths.len() <= osrf_audio::MAX_MIXES {
            let entries = widths
                .iter()
                .enumerate()
                .map(|(i, w)| Mix {
                    id: i as u8,
                    width: if *w == osrf_link_mode::Width::Mono {
                        Width::Mono
                    } else {
                        Width::Stereo
                    },
                    active: true,
                })
                .collect();
            let l = Layout { mode, entries };
            if let Ok(usage) = caps.usage(mode, &l.entries) {
                let mask = widths.iter().enumerate().fold(0, |bits, (i, w)| {
                    bits | if *w == osrf_link_mode::Width::Stereo {
                        1 << i
                    } else {
                        0
                    }
                });
                out.insert(Row {
                    count: widths.len() as u8,
                    stereo_mask: mask,
                    used: usage.used,
                })?;
            }
        }
        Timer::after_micros(10).await;
    }
    Ok(out)
}
