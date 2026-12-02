// SPDX-License-Identifier: AGPL-3.0-or-later
//! Live adapter for the existing capability-checked semantic protocol. The legacy
//! controller remains the command/readback validator; the revised UI owns gestures
//! and composes the same widgets as the review gallery. Unsupported commands are
//! never fabricated from preview fixtures.
use super::{
    components as c, font,
    screens::{self, Mix, Radio, Screen},
    theme as t,
};
use crate::{
    graphics::Frame as Observed,
    rack::{self, Command, View, Width},
};
use core::fmt::Write;
use embedded_graphics::{pixelcolor::Rgb565, prelude::*};
use heapless::{String, Vec};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MixSettingsContext {
    pub original:osrf_mix_layout::Definition,
    pub staged:bool,
    pub active:bool,
    pub format_changed:bool,
}
/// The Group / Ch picker: a group list on the left, its channels on the right, from the plan
/// the rack sent (`crate::chanplan`).  The operator picks; saving sends the pick, and the picker
/// closes only when the rack reports that group and channel back on the radio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelPicker {
    pub radio: u8,
    pub group: usize,
    pub channel: usize,
    pub channel_focus: bool,
    /// Sent, waiting for the readback: (group index, channel kHz).
    pub saving: Option<(usize, u32)>,
}
/// The System entry and screens: the rack's report, the open screens, the home focus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemFrame {
    pub status: crate::system::Status,
    pub open: Option<super::system::System>,
    pub focus: bool,
}
struct MixChild {
    return_ui:rack::Ui,
    id:u8,
    staged:bool,
    before:osrf_mix_layout::Definition,
    format_open:bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub observed: Observed,
    pub frequency: bool,
    pub buffered_steps: i16,
    pub buffered_mute: Option<bool>,
    pub layout: Option<crate::layouts::Metadata>,
    pub mixes: Option<super::mixes::Controller>,
    pub modes: Option<super::modes::Controller>,
    pub child:Option<MixSettingsContext>,
    pub plan: Option<crate::chanplan::Plan>,
    pub channels: Option<ChannelPicker>,
    /// With a rack that reports its system settings (configuration schema 7).
    pub system: Option<SystemFrame>,
    /// A firmware update in progress, shown over everything (schema 9; `None` once put away).
    pub updating: Option<crate::system::Progress>,
    /// The rack's RF switches (schema 10): RF OFF over a radio's column, or over the screen.
    pub rf: Option<crate::system::Rf>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Close {
    None,
    Name,
    Frequency,
    Mix,
}
pub struct Controller {
    ui: rack::Ui,
    frequency: bool,
    close: Close,
    steps: i16,
    mute: Option<bool>,
    completed: bool,
    layout: Option<crate::layouts::Metadata>,
    layout_fresh: bool,
    mixes: Option<super::mixes::Controller>,
    modes: Option<super::modes::Controller>,
    queued_layout: Option<osrf_mix_layout::Request>,
    child:Option<MixChild>,
    format_return:Option<rack::Ui>,
    plan: Option<crate::chanplan::Plan>,
    channels: Option<ChannelPicker>,
    system_status: Option<crate::system::Status>,
    system: Option<super::system::System>,
    system_focus: bool,
    system_out: Option<crate::system::Request>,
    /// The staged update whose prompt was opened (each new one opens once).
    update_seen: u32,
    /// The upload whose Updating screen was put away (component, stage).
    updating_hidden: Option<(u8, u8)>,
}
impl Controller {
    pub fn new() -> Self {
        Self {
            ui: rack::Ui::new(),
            frequency: false,
            close: Close::None,
            steps: 0,
            mute: None,
            completed: false,
            layout: None,
            layout_fresh: false,
            mixes: None,
            modes: None,
            queued_layout: None,
            child:None,
            format_return:None,
            plan: None,
            channels: None,
            system_status: None,
            system: None,
            system_focus: false,
            system_out: None,
            update_seen: 0,
            updating_hidden: None,
        }
    }
    /// The update in progress to show, unless put away.
    fn updating(&self) -> Option<crate::system::Progress> {
        self.system_status.as_ref()?.progress.filter(|p| self.updating_hidden != Some((p.component, p.stage)))
    }
    pub fn graphics(&self, fresh: bool, khz: u32, adc: u8) -> Frame {
        Frame {
            observed: self.ui.graphics(fresh, khz, adc),
            frequency: self.frequency,
            buffered_steps: self.steps,
            buffered_mute: self.mute,
            layout: self
                .layout
                .clone()
                .filter(|_| self.layout_fresh || self.mixes.is_some() || self.modes.is_some()),
            mixes: if self.child.as_ref().is_some_and(|c|!c.format_open){None}else{self.mixes.clone()},
            modes: self.modes.clone(),
            child:self.child.as_ref().filter(|c|!c.format_open).and_then(|c|{
                let m=self.mixes.as_ref()?.selected_mix()?;
                let observed=c.return_ui.view.mix_ids[..c.return_ui.view.mixes.len()].iter().position(|id|*id==c.id+1);
                Some(MixSettingsContext{original:c.before,staged:c.staged,active:m.active,format_changed:observed.is_some_and(|p|matches!((c.return_ui.view.mixes[p],m.width),(Width::Mono,osrf_mix_layout::Width::Stereo)|(Width::Stereo,osrf_mix_layout::Width::Mono)))})
            }),
            plan: self.plan.clone(),
            channels: self.channels.clone(),
            system: self.system_status.clone().map(|status| SystemFrame { status, open: self.system.clone(), focus: self.system_focus }),
            updating: self.updating(),
            rf: self.system_status.as_ref().and_then(|s| s.rf),
        }
    }
    /// The rack's system settings for this session (`state::Snapshot::system`); without them the
    /// home screen has no System entry.
    pub fn observe_system(&mut self, status: Option<crate::system::Status>) {
        match &status {
            None => {
                self.system = None;
                self.system_focus = false;
                self.system_out = None;
            }
            Some(st) => {
                if let Some(s) = self.system.as_mut() {
                    s.observe(st);
                }
                // a newly staged update opens its prompt over the home screens (not over an
                // editor: the System entry then reads "Update waiting")
                if let Some(u) = st.update.filter(|u| !u.installing && u.id != self.update_seen) {
                    self.update_seen = u.id;
                    let busy = self.mixes.is_some() || self.modes.is_some() || self.child.is_some() || self.channels.is_some();
                    match self.system.as_mut() {
                        Some(s) if !s.waiting() => s.show_update(st),
                        None if !busy => self.system = Some(super::system::System::update_prompt(st)),
                        _ => {}
                    }
                }
            }
        }
        self.system_status = status;
    }
    /// A settings request for the rack (once).
    pub fn take_system_request(&mut self) -> Option<crate::system::Request> {
        self.system_out.take()
    }
    /// Waiting for the rack to report a settings change.
    pub fn system_waiting(&self) -> bool {
        self.system.as_ref().is_some_and(|s| s.waiting())
    }
    /// The rack's answer to the settings request (`system::Ack`).
    pub fn system_result(&mut self, code: u8) {
        if let Some(s) = self.system.as_mut() {
            s.result(code);
        }
    }
    /// No readback in time, or the request could not be queued.
    pub fn system_timed_out(&mut self) {
        if let Some(s) = self.system.as_mut() {
            s.timed_out();
        }
    }
    pub fn awaiting(&self) -> bool {
        self.ui.awaiting() || self.layout_awaiting() || self.pick_saving()
    }
    fn pick_saving(&self) -> bool {
        self.channels.as_ref().is_some_and(|c| c.saving.is_some())
    }
    /// The rack's channel plan for this session (`state::Snapshot::plan`); without one the
    /// Group / Ch row stays disabled.
    pub fn observe_plan(&mut self, plan: Option<crate::chanplan::Plan>) {
        if plan.as_ref() != self.plan.as_ref() {
            self.channels = None;
        }
        self.plan = plan;
    }
    /// Whether radio `index` can take a pick from this panel: a plan for it, and the same rule
    /// as a typed frequency (`frequency_editable`).
    fn pick_available(&self, index: usize) -> bool {
        self.plan.as_ref().is_some_and(|p| p.radio as usize == index)
            && self.ui.view.radios.get(index).is_some_and(|r| r.frequency_editable)
    }
    fn open_channels(&mut self, index: usize) {
        let Some(plan) = self.plan.as_ref() else { return };
        let Some(r) = self.ui.view.radios.get(index) else { return };
        // where the radio's reported pick is, when it has one; never guessed from the frequency
        let current = r.channel.and_then(|n| {
            let g = plan.group_index(&r.group)?;
            let c = (n as usize).checked_sub(1)?;
            (plan.channels(g).get(c) == Some(&r.khz)).then_some((g, c))
        });
        self.channels = Some(match current {
            Some((group, channel)) => ChannelPicker { radio: index as u8, group, channel, channel_focus: true, saving: None },
            None => ChannelPicker { radio: index as u8, group: 0, channel: 0, channel_focus: false, saving: None },
        });
    }
    /// The picker's keys: Up/Down move in the focused column, Left/Right switch columns, A on a
    /// group moves to its channels, A or B on a channel saves, B on the groups or X closes.
    fn channels_input(&mut self, key: u8, locked: bool) -> Option<Command> {
        let p = self.channels.as_mut()?;
        if p.saving.is_some() {
            return None;
        }
        let Some(plan) = self.plan.as_ref() else {
            self.channels = None;
            return None;
        };
        let groups = plan.groups().len();
        let count = plan.channels(p.group).len();
        match key {
            1 | 2 => {
                let delta = if key == 1 { -1 } else { 1 };
                if p.channel_focus {
                    p.channel = (p.channel as i32 + delta).rem_euclid(count.max(1) as i32) as usize;
                } else {
                    p.group = (p.group as i32 + delta).rem_euclid(groups.max(1) as i32) as usize;
                    p.channel = 0;
                }
            }
            3 => p.channel_focus = false,
            4 => p.channel_focus = true,
            5 if !p.channel_focus => p.channel_focus = true,
            5 | 7 if p.channel_focus => {
                let radio = p.radio;
                let (group, channel) = (p.group, p.channel);
                let khz = *plan.channels(group).get(channel)?;
                let r = self.ui.view.radios.get(radio as usize)?;
                if r.khz == khz
                    && r.channel == Some(channel as u16 + 1)
                    && plan.groups()[group].name == r.group
                {
                    self.channels = None; // already the radio's pick
                    return None;
                }
                if locked {
                    self.ui.rejected("Unlock to change channel");
                    return None;
                }
                p.saving = Some((group, khz));
                self.ui.begin_pick(khz);
                return Some(Command::Pick { radio, group: group as u8, khz });
            }
            7 | 8 => self.channels = None,
            _ => {}
        }
        None
    }
    /// After an observation: the picker closes once the radio reports the pick it sent.
    fn finish_pick(&mut self) {
        let Some(p) = self.channels.as_ref() else { return };
        let Some((group, khz)) = p.saving else { return };
        let Some(plan) = self.plan.as_ref() else { return };
        let Some(channel) = plan.channel_index(group, khz) else { return };
        if self.ui.view.radios.get(p.radio as usize).is_some_and(|r| {
            r.khz == khz && r.channel == Some(channel as u16 + 1) && plan.groups()[group].name == r.group
        }) {
            self.channels = None;
            self.completed = false;
        }
    }
    pub fn layout_awaiting(&self) -> bool {
        self.mixes.as_ref().is_some_and(|m| m.pending()) || self.modes.as_ref().is_some_and(|m| m.pending())
    }
    pub fn take_layout_request(&mut self) -> Option<osrf_mix_layout::Request> {
        self.queued_layout.take()
    }
    pub fn layout_failed(&mut self, error: osrf_mix_layout::Error) {
        if let Some(m) = self.mixes.as_mut() {
            m.failed(error);
        }
        if let Some(m) = self.modes.as_mut() {
            m.failed(error);
        }
    }
    pub fn observe_layout(&mut self, metadata: Option<crate::layouts::Metadata>) {
        let metadata = metadata.filter(|m| {
            let host=self.child.as_ref().map_or(&self.ui.view,|c|&c.return_ui.view);
            let Some(r) = host.radios.get(m.radio as usize) else {
                return false;
            };
            let active = m.layout.entries.iter().filter(|m| m.active);
            active.clone().count() == r.count as usize
                && active.enumerate().all(|(p, m)| {
                    let p = p + r.first as usize;
                    host.mix_ids[p] == m.id + 1
                        && matches!(
                            (host.mixes[p], m.width),
                            (Width::Mono, osrf_mix_layout::Width::Mono)
                                | (Width::Stereo, osrf_mix_layout::Width::Stereo)
                        )
                })
        });
        self.layout_fresh = metadata.is_some();
        if let Some(metadata) = metadata {
            if let Some(m) = self.mixes.as_mut() {
                if !m.definitions_verified(&metadata) && m.pending() && metadata.revision.wrapping_sub(m.draft().request().revision) as i32 > 0 {m.failed(osrf_mix_layout::Error::Unverified);}
                if m.definitions_verified(&metadata) && matches!(
                    m.observe(metadata.revision, &metadata.layout),
                    Some(super::mixes::Event::Closed)
                ) {
                    self.mixes = None;
                    if let Some(mut back)=self.format_return.take(){back.observe(self.ui.view.clone());self.ui=back;self.ui.field=4;}
                    else {self.ui.open_radio(metadata.radio as usize);}
                }
            }
            if let Some(m) = self.modes.as_mut() {
                if matches!(m.observe(metadata.revision, &metadata.layout), Some(super::modes::Event::Closed)) {
                    self.modes = None;
                    self.ui.open_radio(metadata.radio as usize);
                    self.ui.field = 1;
                }
            }
            self.layout = Some(metadata);
        }
    }
    pub fn disconnect(&mut self) {
        self.ui.disconnect();
        self.plan = None;
        self.channels = None;
        self.system_status = None;
        self.system = None;
        self.system_focus = false;
        self.system_out = None;
        self.layout = None;
        self.layout_fresh = false;
        self.mixes = None;
        self.modes = None;
        self.queued_layout = None;
        self.child=None;self.format_return=None;
        self.frequency = false;
        self.close = Close::None;
        self.steps = 0;
        self.mute = None;
        self.completed = false;
    }
    pub fn submitted(&mut self, accepted: bool) {
        self.completed = false;
        self.ui.submitted(accepted);
    }
    pub fn timed_out(&mut self) {
        self.completed = false;
        self.close = Close::None;
        self.ui.timed_out();
        if let Some(p) = self.channels.as_mut() {
            if p.saving.take().is_some() {
                self.ui.end_pick();
            }
        }
    }
    pub fn rejected(&mut self, message: &'static str) {
        self.completed = false;
        self.close = Close::None;
        self.ui.rejected(message);
        if let Some(p) = self.channels.as_mut() {
            if p.saving.take().is_some() {
                self.ui.end_pick();
            }
        }
    }
    pub fn observe(&mut self, view: View) {
        if let Some(child)=self.child.as_mut(){child.return_ui.observe(view.clone());}
        let view=if self.child.as_ref().is_some_and(|c|c.staged){self.child_view(view)}else{self.with_draft_width(view)};
        self.observe_current(view);self.finish_child();self.finish_pick();
    }
    fn observe_current(&mut self, view:View) {
        let before = self.ui.graphics(true, 0, 0);
        let i = before.selected;
        let changed = i < before.view.mixes.len()
            && (before.view.routes[i] != view.routes[i]
                || before.view.masters[i] != view.masters[i]);
        let untouched = i < before.view.mixes.len()
            && before.draft == before.view.routes[i]
            && before.master == before.view.masters[i];
        let verified = if let Some(r) = before.radio_screen {
            view.radios
                .get(r)
                .is_some_and(|r| r.khz == before.radio_draft)
        } else {
            i < view.mixes.len()
                && view.mix_ids[i] == before.view.mix_ids[i]
                && if let Some(editor) = before.name_editor {
                    editor.valid() == Some(view.labels[i])
                } else {
                    view.routes[i] == before.draft
                        && (!view.master_supported || view.masters[i] == before.master)
                }
        };
        self.ui.observe(view);
        if before.awaiting && !self.ui.awaiting() && verified {
            self.completed = true;
            match self.close {
                Close::Name => {
                    self.ui.input(7, true);
                }
                Close::Frequency => self.frequency = false,
                Close::Mix => {
                    self.ui.input(7, true);
                }
                Close::None => {}
            }
            self.close = Close::None;
        } else if before.awaiting && !self.ui.awaiting() {
            self.completed = false;
            self.close = Close::None;
            self.steps = 0;
            self.mute = None;
        } else if changed
            && untouched
            && before.editing
            && before.picker.is_none()
            && before.name_editor.is_none()
            && !before.awaiting
            && i < self.ui.view.mixes.len()
        {
            self.ui.reset_draft();
        }
    }
    fn buffered(&mut self) -> Option<Command> {
        let f = self.ui.graphics(true, 0, 0);
        if self.ui.awaiting()
            || !f.editing
            || f.name_editor.is_some()
            || f.picker.is_some()
            || f.radio_screen.is_some()
        {
            return None;
        }
        let field = self.ui.field;
        let steps = core::mem::take(&mut self.steps);
        self.ui.field = 2;
        for _ in 0..steps.unsigned_abs() {
            self.ui.input(if steps > 0 { 4 } else { 3 }, true);
        }
        if let Some(mute) = self.mute.take() {
            self.ui.field = 3;
            self.ui.input(if mute { 4 } else { 3 }, true);
        }
        self.ui.field = field;
        self.ui.input(6, true)
    }
    /// Drain only after verified readback. Timeout/refusal never auto-retries.
    pub fn poll(&mut self,fresh:bool)->Option<Command>{let command=self.poll_inner(fresh);let out=self.child_command(command);self.finish_child();out}
    fn poll_inner(&mut self, fresh: bool) -> Option<Command> {
        if !fresh || !core::mem::take(&mut self.completed) {
            return None;
        }
        if self.steps != 0 || self.mute.is_some() {
            self.buffered()
        } else {
            None
        }
    }
    fn save_name(&mut self) -> Option<Command> {
        let f = self.ui.graphics(true, 0, 0);
        let command = self.ui.input(6, true);
        if command.is_some() {
            self.close = Close::Name;
        } else if f.name_editor.and_then(|e| e.valid()) == Some(f.view.labels[f.selected]) {
            self.ui.input(7, true);
        }
        command
    }
    fn with_draft_width(&self,mut view:View)->View{
        if let (Some(child),Some(m))=(&self.child,&self.mixes){
            if let Some(entry)=m.draft().layout().entries.iter().find(|m|m.id==child.id){
                if let Some(p)=view.mix_ids[..view.mixes.len()].iter().position(|v|*v==child.id+1){view.mixes[p]=if entry.width==osrf_mix_layout::Width::Mono{Width::Mono}else{Width::Stereo};}
            }
        }view
    }
    fn child_view(&self,mut view:View)->View{
        let Some(child)=&self.child else{return view;};let Some(m)=&self.mixes else{return view;};
        let value=m.draft().definition(child.id,child.before);let width=m.draft().layout().entries.iter().find(|m|m.id==child.id).map_or(Width::Mono,|m|if m.width==osrf_mix_layout::Width::Mono{Width::Mono}else{Width::Stereo});
        view.mixes.clear();let _=view.mixes.push(width);view.routes.fill((rack::NO_INPUT,rack::NO_INPUT));view.masters.fill((0,false));view.mix_ids.fill(0);view.labels.fill([b' ';8]);
        view.routes[0]=(value.settings.left,value.settings.right);view.masters[0]=(value.settings.gain,value.settings.mute);view.labels[0]=value.name;view.mix_ids[0]=child.id+1;
        view.radios.clear();let _=view.radios.push(rack::Radio::new(0,1,0));view.name_supported=true;view.master_supported=true;view
    }
    fn open_child(&mut self){
        let Some(m)=self.mixes.as_ref() else{return;};let Some(entry)=m.selected_mix() else{return;};let Some(meta)=&self.layout else{return;};let Some(before)=meta.definition(entry.id) else{return;};
        let position=self.ui.view.mix_ids[..self.ui.view.mixes.len()].iter().position(|v|*v==entry.id+1);
        self.child=Some(MixChild{return_ui:self.ui.clone(),id:entry.id,staged:position.is_none(),before,format_open:false});
        if let Some(p)=position {let view=self.with_draft_width(self.ui.view.clone());self.ui.observe(view);self.ui.open_mix(p);}
        else {let view=self.child_view(self.ui.view.clone());self.ui=rack::Ui::new();self.ui.observe(view);self.ui.open_mix(0);}
    }
    fn open_format(&mut self,id:u8){
        if self.child.is_some(){
            if let Some(m)=self.mixes.as_mut(){if m.open_format(id,false).is_ok(){self.child.as_mut().unwrap().format_open=true;}}
            return;
        }
        if !self.layout_fresh{return;}
        if let Some(meta)=self.layout.as_ref(){
            if let Ok(draft)=osrf_mix_layout::Draft::new(meta.radio,meta.revision,meta.layout.clone(),meta.available,&meta.catalog){
                let mut m=super::mixes::Controller::new(draft);if m.open_format(id,true).is_ok(){self.format_return=Some(self.ui.clone());self.mixes=Some(m);}
            }
        }
    }
    fn finish_child(&mut self){
        if self.child.as_ref().is_some_and(|c|!c.format_open) && !self.ui.graphics(true,0,0).editing {
            if let Some(c)=self.child.take(){self.ui=c.return_ui;}
            if let Some(m)=self.mixes.as_mut(){m.page=super::mixes::Page::List;}
        }
    }
    fn child_command(&mut self,command:Option<Command>)->Option<Command>{
        if !self.child.as_ref().is_some_and(|c|c.staged){return command;}
        let command=command?;let child=self.child.as_ref().unwrap();let id=child.id;let before=child.before;
        let Some(m)=self.mixes.as_mut() else{return None;};let mut after=m.draft().definition(id,before);
        match command {
            Command::Rename{name,..}=>after.name=name,
            Command::Settings{route,master}=>{after.settings.left=route.left;after.settings.right=route.right;if let Some((gain,mute))=master{after.settings.gain=gain;after.settings.mute=mute;}},
            _=>return None,
        }
        if m.edit_definition(id,before,after).is_err(){self.ui.rejected("Could not stage settings");return None;}
        self.ui.submitted(true);let view=self.child_view(self.child.as_ref().unwrap().return_ui.view.clone());self.observe_current(view);self.completed=false;None
    }
    pub fn input(&mut self,key:u8,fresh:bool)->Option<Command>{let command=self.input_inner(key,fresh);let out=self.child_command(command);self.finish_child();out}
    fn input_inner(&mut self, key: u8, fresh: bool) -> Option<Command> {
        // the Updating screen takes every key; an upload's (audio running) can be put away
        if let Some(p) = self.updating() {
            if super::updating::dismissable(&p) && matches!(key, 7 | 8) {
                self.updating_hidden = Some((p.component, p.stage));
            }
            return None;
        }
        // the system RF switch: X held RF_HOLD_MS (the panel's own show lock refuses it, as
        // Install); the rack's report of the switch, not its answer, shows it turned
        if let Some(rf) = self.system_status.as_ref().and_then(|s| s.rf).filter(|_| fresh) {
            match key {
                RF_HOLD_KEY if self.ui.locked => self.ui.say("Show lock on: RF switch refused"),
                RF_HOLD_KEY => {
                    self.system_out = Some(crate::system::Request::RfSystem(!rf.system));
                    self.ui.say(if rf.system { "RF OFF: all radios" } else { "RF back on" });
                }
                // X's ordinary hold: what holding on does
                0x88 => self.ui.say(if rf.system { "Keep holding X 5 s: RF off" } else { "Keep holding X 5 s: RF on" }),
                _ => {}
            }
            if matches!(key, RF_HOLD_KEY | 0x88) {
                return None;
            }
        }
        let f = self.ui.graphics(fresh, 0, 0);
        if let Some(editor) = self.modes.as_mut() {
            if (!fresh || !self.layout_fresh) && key != 8 { return None; }
            let Some(meta) = self.layout.as_ref() else { return None; };
            let Some(catalog) = meta.modes.as_ref() else { return None; };
            let choices: Vec<super::modes::Choice<'_>, {crate::mode_catalog::MAX_MODES}> = catalog.choices().iter()
                .map(|c| super::modes::Choice { id:c.id, name:&c.label }).collect();
            match editor.input(key, &choices, meta) {
                Ok(Some(super::modes::Event::Save(request))) => self.queued_layout = Some(request),
                Ok(Some(super::modes::Event::Closed)) => {
                    self.modes = None;
                    self.ui.open_radio(meta.radio as usize);
                    self.ui.field = 1;
                }
                _ => {}
            }
            return None;
        }
        if self.mixes.is_some() && self.child.as_ref().is_none_or(|c|c.format_open) {
            let m=self.mixes.as_mut().unwrap();
            let key = match key {
                1 => super::mixes::Key::Up,
                2 => super::mixes::Key::Down,
                3 => super::mixes::Key::Left,
                4 => super::mixes::Key::Right,
                5 => super::mixes::Key::Center,
                0x85 => super::mixes::Key::HoldCenter,
                6 | 7 => super::mixes::Key::Back,
                8 => super::mixes::Key::Cancel,
                _ => return None,
            };
            if (!fresh || !self.layout_fresh) && key != super::mixes::Key::Cancel {
                return None;
            }
            let Some(meta) = self.layout.as_ref() else {
                return None;
            };
            match m.input(key, &meta.catalog) {
                Ok(Some(super::mixes::Event::Save(request))) => self.queued_layout = Some(request),
                Ok(Some(super::mixes::Event::Closed | super::mixes::Event::Cancelled)) => {
                    self.mixes=None;
                    if let Some(c)=self.child.take(){self.ui=c.return_ui;}
                    if let Some(back)=self.format_return.take(){self.ui=back;}
                }
                _ => {}
            }
            if self.mixes.as_ref().is_some_and(|m|m.page==super::mixes::Page::Item){
                if let Some(c)=self.child.as_mut(){c.format_open=false;
                    let view=c.return_ui.view.clone();let view=if c.staged{self.child_view(view)}else{self.with_draft_width(view)};self.ui.observe(view);
                }
                else {self.open_child();}
            }
            return None;
        }
        if !fresh {
            return None;
        }
        if let Some(sys) = self.system.as_mut() {
            if key == 0x85 {
                if !sys.waiting() {
                    self.system = None;
                    self.system_focus = false;
                }
                return None;
            }
            let Some(st) = self.system_status.as_ref() else {
                self.system = None;
                return None;
            };
            sys.show_locked = self.ui.locked;
            match sys.input(key, st) {
                super::system::Out::Close => self.system = None,
                super::system::Out::Send(r) => self.system_out = Some(r),
                super::system::Out::None => {}
            }
            return None;
        }
        if key == 0x85 {
            self.system_focus = false;
            if !f.awaiting {
                self.frequency = false;
                self.steps = 0;
                self.mute = None;
                self.close = Close::None;
            }
            return self.ui.input(key, fresh);
        }
        if key & 0x80 != 0 {
            return self.ui.input(key, fresh);
        }
        if f.awaiting {
            if f.editing
                && f.picker.is_none()
                && f.name_editor.is_none()
                && f.radio_screen.is_none()
                && !f.locked
                && f.view.master_supported
            {
                match (f.field, key) {
                    (2, 3 | 4) => {
                        self.steps = (self.steps + if key == 4 { 1 } else { -1 }).clamp(-200, 200);
                        return None;
                    }
                    (3, 3 | 4 | 5) => {
                        let value = self.mute.unwrap_or(f.master.1);
                        self.mute = Some(if key == 5 { !value } else { key == 4 });
                        return None;
                    }
                    _ => {}
                }
            }
            return self.ui.input(key, fresh);
        }
        if let Some(editor) = f.name_editor {
            if key == 8 || (key == 5 && editor.focus == 72) {
                self.close = Close::None;
                self.ui.input(8, true);
                self.ui.input(7, true);
                return None;
            }
            if key == 7 || (key == 5 && editor.focus >= 73) {
                return self.save_name();
            }
            if key == 9 {
                if let Some(e) = &mut self.ui.name_editor {
                    e.text[e.position] = b' ';
                    e.position = e.position.saturating_sub(1);
                }
                return None;
            }
            if editor.focus >= 72 && matches!(key, 3 | 4) {
                if let Some(e) = &mut self.ui.name_editor {
                    e.focus = if e.focus == 72 { 73 } else { 72 };
                }
                return None;
            }
            let cmd = self.ui.input(if key == 6 { 5 } else { key }, fresh);
            if let Some(e) = &mut self.ui.name_editor {
                e.focus = e.focus.min(73);
            }
            return cmd;
        }
        if f.picker.is_some() {
            self.ui.input(key, fresh);
            let after = self.ui.graphics(fresh, 0, 0);
            if after.picker.is_none() && after.draft != f.draft {
                return self.ui.input(6, true);
            }
            return None;
        }
        if self.channels.is_some() {
            if f.radio_screen.is_none() {
                self.channels = None;
            } else {
                return self.channels_input(key, f.locked);
            }
        }
        if let Some(index) = f.radio_screen {
            if self.frequency {
                if key == 8 {
                    self.close = Close::None;
                    self.ui.input(8, true);
                    self.frequency = false;
                    return None;
                }
                if matches!(key, 5 | 6 | 7) {
                    let cmd = self.ui.input(6, true);
                    if cmd.is_some() {
                        self.close = Close::Frequency;
                    } else if self
                        .ui
                        .view
                        .radios
                        .get(index)
                        .is_some_and(|r| r.khz == f.radio_draft)
                    {
                        self.frequency = false;
                    }
                    return cmd;
                }
                return if matches!(key, 3 | 4) {
                    self.ui.input(key, true)
                } else {
                    None
                };
            }
            if key == 5 {
                if f.field == 1 && !f.locked && self.layout_fresh {
                    if let Some(m) = self.layout.as_ref().filter(|m| m.radio as usize == index) {
                        if let Some(catalog) = m.modes.as_ref() {
                            let choices: Vec<super::modes::Choice<'_>, {crate::mode_catalog::MAX_MODES}> = catalog.choices().iter()
                                .map(|c| super::modes::Choice { id:c.id, name:&c.label }).collect();
                            if let Ok(draft) = osrf_mix_layout::Draft::new(m.radio,m.revision,m.layout.clone(),m.available,m) {
                                self.modes = super::modes::Controller::new(draft,&choices).ok();
                            }
                        }
                    }
                    return None;
                }
                if f.field == 3 && !f.locked && self.layout_fresh {
                    if let Some(m) = self.layout.as_ref().filter(|m| m.radio as usize == index) {
                        if let Ok(draft) = osrf_mix_layout::Draft::new(
                            m.radio,
                            m.revision,
                            m.layout.clone(),
                            m.available,
                            &m.catalog,
                        ) {
                            self.mixes = Some(super::mixes::Controller::new(draft));
                        }
                    }
                    return None;
                }
                if f.field == 0
                    && self
                        .ui
                        .view
                        .radios
                        .get(index)
                        .is_some_and(|r| r.frequency_editable)
                    && !f.locked
                {
                    self.frequency = true;
                    return None;
                }
                if f.field == 2 && !f.locked && self.pick_available(index) {
                    self.open_channels(index);
                    return None;
                }
                if f.field >= 4 {
                    return self.ui.input(7, true);
                }
                self.ui.rejected("Control unavailable");
                return None;
            }
            return if matches!(key, 1 | 2 | 7 | 8) {
                self.ui.input(key, true)
            } else {
                None
            };
        }
        if f.editing {
            if f.picker.is_none() && f.name_editor.is_none() {
                if self.child.is_some() {
                    if matches!(key,1|2){self.ui.field=(f.field+if key==1{7}else{1})%8;return None;}
                    if key==5 && matches!(f.field,5|6){
                        let result=if let (Some(m),Some(meta))=(self.mixes.as_mut(),self.layout.as_ref()) {
                            if f.field==5 {m.toggle_selected(&meta.catalog)} else {m.remove_selected(&meta.catalog)}
                        }else{Err(osrf_mix_layout::Error::Unavailable)};
                        if result.is_ok(){if let Some(c)=self.child.take(){self.ui=c.return_ui;}}
                        else {self.ui.rejected("Keep at least one mix");}
                        return None;
                    }
                    if key==7 || (key==5 && f.field==7){
                        if f.awaiting{return None;}
                        if self.steps!=0 || self.mute.is_some(){let command=self.buffered();if command.is_some(){self.close=Close::Mix;}return command;}
                        if let Some(c)=self.child.take(){self.ui=c.return_ui;}
                        if let Some(m)=self.mixes.as_mut(){m.page=super::mixes::Page::List;}
                        return None;
                    }
                }
                if key==5 && f.field==4 && !f.locked {
                    self.open_format(f.view.mix_ids[f.selected].saturating_sub(1));return None;
                }
            }
            if key == 8 {
                self.steps = 0;
                self.mute = None;
                self.close = Close::None;
            }
            if key == 7 || (key == 5 && f.field >= 5) {
                if f.draft != f.view.routes[f.selected]
                    || (f.view.master_supported && f.master != f.view.masters[f.selected])
                    || self.steps != 0
                    || self.mute.is_some()
                {
                    let cmd = self.buffered();
                    if cmd.is_some() {
                        self.close = Close::Mix;
                    }
                    return cmd;
                }
                self.steps = 0;
                self.mute = None;
                self.close = Close::None;
                return self.ui.input(7, true);
            }
            if key == 6 && (self.steps != 0 || self.mute.is_some()) {
                return self.buffered();
            }
            let cmd = self.ui.input(key, fresh);
            if cmd.is_some() {
                return cmd;
            }
            if (f.field == 2 && matches!(key, 3 | 4)) || (f.field == 3 && matches!(key, 3 | 4 | 5))
            {
                return self.ui.input(6, true);
            }
            return None;
        }
        // The System entry joins the home cycle below the mix tiles: Down from the bottom row,
        // Up from a radio header; Down from it to the first radio's header.
        if let Some(st) = self.system_status.as_ref().filter(|_| !f.show_lock && !f.view.mixes.is_empty()) {
            if self.system_focus {
                match key {
                    1 => {
                        self.system_focus = false;
                        self.ui.selected = crate::grid::edge(&self.ui.view, 0, true, 60);
                    }
                    2 => {
                        self.system_focus = false;
                        self.ui.focus_header(Some(0), 120);
                    }
                    5 => self.system = Some(super::system::System::new(st)),
                    _ => {}
                }
                return None;
            }
            if f.radio_focus.is_some() && key == 1 {
                self.ui.focus_header(None, 0);
                self.system_focus = true;
                return None;
            }
            if f.radio_focus.is_none() && key == 2 {
                let command = self.ui.input(2, fresh);
                if self.ui.graphics(fresh, 0, 0).radio_focus.is_some() {
                    self.ui.focus_header(None, 0);
                    self.system_focus = true;
                }
                return command;
            }
        }
        self.ui.input(key, fresh)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Update {
    None,
    Full,
    Meters,
}
pub struct Renderer {
    previous: Option<Frame>,
}
impl Renderer {
    pub fn new() -> Self {
        Self { previous: None }
    }
    pub fn plan(&mut self, f: &Frame) -> Update {
        let update = if let Some(old) = &self.previous {
            if old == f {
                Update::None
            } else {
                let mut a = old.clone();
                let mut b = f.clone();
                a.observed.view.levels.fill(0);
                b.observed.view.levels.fill(0);
                a.observed.view.mix_levels.fill((0, 0));
                b.observed.view.mix_levels.fill((0, 0));
                if a == b {
                    if f.observed.fresh
                        && f.system.as_ref().is_none_or(|s| s.open.is_none())
                        && (f.observed.picker.is_some()
                            || (!f.observed.editing && f.observed.radio_screen.is_none()))
                    {
                        Update::Meters
                    } else {
                        Update::None
                    }
                } else {
                    Update::Full
                }
            }
        } else {
            Update::Full
        };
        self.previous = Some(f.clone());
        update
    }
}
fn name(f: &Observed) -> &str {
    f.view
        .labels
        .get(f.selected)
        .and_then(|s| core::str::from_utf8(s).ok())
        .unwrap_or("Mix")
        .trim_end()
}
fn status(f: &Observed) -> &'static str {
    if f.awaiting {
        "Saving..."
    } else if f.message.contains("elsewhere") {
        "Changed elsewhere. X: reset"
    } else if f.message.contains("read back") {
        "Saved"
    } else if f.message.contains("busy") {
        "Busy. A: retry"
    } else if f.message.contains("Not verified") {
        "Not verified. A: retry"
    } else if f.message.contains("fixed") {
        "Format is fixed"
    } else if f.message.contains("Unlock") {
        "Locked"
    } else if f.message.contains("unavailable") {
        "Unavailable"
    } else if f.message.is_empty() {
        ""
    } else {
        "Could not save. A: retry"
    }
}
fn source(v: &View, route: (u8, u8), width: Width) -> String<48> {
    let mut s = String::new();
    if route.0 == rack::NO_INPUT {
        let _ = s.push_str("Off");
    } else if let Some(slot) = v.slot_of(route.0) {
        let _ = write!(s, "{} / {}", slot.name, route.0 - slot.first + 1);
        if route.0 != route.1 {
            if v.slot_of(route.1) == Some(slot) {
                let _ = write!(s, "{}{}", if width == Width::Mono { "+" } else { "-" }, route.1 - slot.first + 1);
            } else {
                let _ = s.push_str(if width == Width::Mono { " / sum" } else { " / split" });
            }
        }
    } else {
        let _ = s.push_str("Unavailable");
    }
    s
}
pub fn paint<D: DrawTarget<Color = Rgb565>>(
    f: &Frame,
    update: Update,
    d: &mut D,
) -> Result<(), D::Error> {
    if let Some(p) = &f.updating {
        // repainted when it changes, not at the meters' rate
        if update != Update::Full {
            return Ok(());
        }
        return super::updating::paint(d, p);
    }
    let o = &f.observed;
    let mut fallback=String::<8>::new();let _=write!(fallback,"Mix {}",o.view.mix_ids.get(o.selected).copied().unwrap_or(0));
    let mix_title=if name(o).is_empty(){fallback.as_str()}else{name(o)};

    if let (Some(editor),Some(metadata)) = (&f.modes,&f.layout) {
        if update == Update::None { return Ok(()); }
        if let Some(catalog) = &metadata.modes {
            let choices: Vec<super::modes::Choice<'_>, {crate::mode_catalog::MAX_MODES}> = catalog.choices().iter()
                .map(|c| super::modes::Choice {id:c.id,name:&c.label}).collect();
            return editor.paint(d,&choices,&metadata.names,metadata);
        }
    }
    if let (Some(mixes), Some(metadata)) = (&f.mixes, &f.layout) {
        if update == Update::None {
            return Ok(());
        }
        let names = core::array::from_fn(|id| {
            core::str::from_utf8(&metadata.names[id])
                .unwrap_or("")
                .trim_end()
        });
        return mixes.paint(d, &names, &metadata.catalog);
    }
    if update == Update::None {
        return Ok(());
    }
    if let Some((s, sf)) = f.system.as_ref().and_then(|sf| Some((sf.open.as_ref()?, sf))).filter(|_| o.fresh) {
        return super::system::paint(d, s, &sf.status);
    }
    if update == Update::Meters {
        if let Some(p) = o.picker {
            return super::source::grid(d, &o.view, p, o.view.mixes[o.selected], true);
        }
        home(o, d, true, false)?;
        return rf_off(d, f.rf, o.view.radios.len());
    }
    if !o.fresh || o.view.mixes.is_empty() {
        return super::boot::paint(d);
    }
    if let Some(editor) = o.name_editor {
        let value = core::str::from_utf8(&editor.text).unwrap_or("").trim_end();
        screens::paint(
            &Screen::Name {
                name: value,
                key: editor.focus.wrapping_sub(8),
                changed: editor.text != o.view.labels[o.selected],
            },
            d,
        )?;
        c::fill(d, c::rect(0, 43, 240, 33), t::BACKGROUND)?;
        for (i, &ch) in editor.text.iter().enumerate() {
            let b = [ch];
            let text = core::str::from_utf8(&b).unwrap_or("?");
            c::button(
                d,
                c::rect(20 + i as i32 * 25, 45, 25, 28),
                text,
                font::LARGE,
                editor.focus < 8 && editor.position == i,
                t::BACKGROUND,
            )?;
            if editor.position == i {
                c::fill(d, c::rect(23 + i as i32 * 25, 74, 19, 1), t::ACCENT)?;
            }
        }
        c::fill(d, c::rect(0, t::FOOTER, 240, 22), t::BACKGROUND)?;
        c::button(
            d,
            c::rect(2, 220, 116, 19),
            "Cancel",
            font::BODY,
            editor.focus == 72,
            t::BACKGROUND,
        )?;
        c::button(
            d,
            c::rect(122, 220, 116, 19),
            if o.awaiting { "Saving..." } else { "Save" },
            font::BODY,
            editor.focus == 73,
            t::BACKGROUND,
        )?;
        if !status(o).is_empty() {
            c::fill(d, c::rect(0, 200, 240, 16), t::BACKGROUND)?;
            c::text(
                d,
                status(o),
                c::rect(6, 201, 228, 14),
                font::SMALL,
                t::SECONDARY,
                t::BACKGROUND,
            )?;
        }
        return Ok(());
    }
    if let Some(picker) = o.picker {
        return screens::paint(
            &Screen::Sources {
                view: &o.view,
                picker,
                width: o.view.mixes[o.selected],
                name: mix_title,
            },
            d,
        );
    }
    if let Some(index) = o.radio_screen {
        let Some(r) = o.view.radios.get(index) else {
            return Ok(());
        };
        if let (Some(p), Some(plan)) = (&f.channels, &f.plan) {
            return paint_channels(d, p, plan, status(o));
        }
        if f.frequency {
            return screens::paint(
                &Screen::Frequency {
                    khz: o.radio_draft,
                    changed: o.radio_draft != r.khz,
                    status: status(o),
                },
                d,
            );
        }
        let mut title = String::<20>::new();
        let _ = write!(title, "Radio {}", index + 1);
        let mut frequency = String::<24>::new();
        let _ = write!(frequency, "{}.{:03} MHz", r.khz / 1000, r.khz % 1000);
        let mut group = String::<24>::new();
        if let Some(ch) = r.channel {
            let _ = write!(group, "{} / {}", r.group, ch);
        } else {
            let _ = group.push_str("Custom");
        }
        let mut count = String::<24>::new();
        let _ = write!(count, "{} {}", r.count, if r.count == 1 { "mix" } else { "mixes" });
        let mode_label = f.layout.as_ref().filter(|m| m.radio as usize == index)
            .and_then(|m| m.modes.as_ref().and_then(|modes| modes.choices().iter().find(|c| c.id == m.layout.mode)))
            .map(|c| c.label.as_str()).unwrap_or(&r.profile);
        let rows = [
            c::Row {
                label: "Frequency",
                value: &frequency,
                enabled: r.frequency_editable,
                changed: false,
            },
            c::Row {
                label: "Mode",
                value: if mode_label.is_empty() {
                    "Fixed"
                } else {
                    mode_label
                },
                enabled: f.layout.as_ref().is_some_and(|m| m.radio as usize == index && m.modes.is_some()),
                changed: false,
            },
            c::Row {
                label: "Group / Ch",
                value: &group,
                enabled: r.frequency_editable && f.plan.as_ref().is_some_and(|p| p.radio as usize == index),
                changed: false,
            },
            c::Row {
                label: "Mixes",
                value: &count,
                enabled: f.layout.as_ref().is_some_and(|m| m.radio as usize == index),
                changed: false,
            },
            c::Row::new("Back", ""),
        ];
        return screens::paint(
            &Screen::List {
                title: &title,
                context: status(o),
                rows: &rows,
                list: c::ListState::new(o.field.min(4), 5, 5),
                note: "",
                footer: ("B: Back", "Select"),
            },
            d,
        );
    }
    if o.editing {
        let input = source(&o.view, o.draft, o.view.mixes[o.selected]);
        let gain = (o.master.0 + f.buffered_steps * 5).clamp(-900, 100);
        let mut level = String::<20>::new();
        let _ = write!(
            level,
            "{}{}.{:01} dB",
            if gain < 0 { "-" } else { "" },
            gain.unsigned_abs() / 10,
            gain.unsigned_abs() % 10
        );
        let observed = f.child.as_ref().filter(|c|c.staged).map_or(o.view.masters[o.selected],|c|(c.original.settings.gain,c.original.settings.mute));
        let original_route=f.child.as_ref().filter(|c|c.staged).map_or(o.view.routes[o.selected],|c|(c.original.settings.left,c.original.settings.right));
        let mute = f.buffered_mute.unwrap_or(o.master.1);
        let mut rows=Vec::<c::Row<'_>,8>::new();
        for row in [
            c::Row {
                label: "Name",
                value: mix_title,
                enabled: o.view.name_supported,
                changed: f.child.as_ref().is_some_and(|c|c.staged && o.view.labels[o.selected]!=c.original.name),
            },
            c::Row {
                label: "Input",
                value: &input,
                enabled: !o.locked,
                changed: o.draft != original_route,
            },
            c::Row {
                label: "Level",
                value: &level,
                enabled: o.view.master_supported,
                changed: gain != observed.0,
            },
            c::Row {
                label: "Mute",
                value: if mute { "On" } else { "Off" },
                enabled: o.view.master_supported,
                changed: mute != observed.1,
            },
            c::Row {
                label: "Format",
                value: if o.view.mixes[o.selected] == Width::Stereo {
                    "Stereo"
                } else {
                    "Mono"
                },
                enabled: f.child.is_some() || f.layout.as_ref().is_some_and(|m|m.layout.entries.iter().any(|v|v.id+1==o.view.mix_ids[o.selected])),
                changed: f.child.as_ref().is_some_and(|c|c.format_changed),
            },
        ] {let _=rows.push(row);}
        if let Some(child)=&f.child {
            let _=rows.push(c::Row::new(if child.active {"Deactivate"} else {"Reactivate"},""));
            let _=rows.push(c::Row::new("Remove mix",""));
        }
        let _=rows.push(c::Row::new("Back",""));
        return screens::paint(
            &Screen::List {
                title: mix_title,
                context: if f.child.as_ref().is_some_and(|c|c.staged){"Pending layout save"}else{status(o)},
                rows: &rows,
                list: c::ListState::new(o.field.min(rows.len()-1), rows.len(), 5),
                note: "",
                footer: (
                    "B: Back",
                    if matches!(o.field, 2 | 3) {
                        "L/R: Adjust"
                    } else {
                        "Select"
                    },
                ),
            },
            d,
        );
    }
    let focus = f.system.as_ref().is_some_and(|s| s.focus);
    home(o, d, false, focus)?;
    rf_off(d, f.rf, o.view.radios.len())?;
    if let Some(sf) = &f.system {
        // the System entry in the footer's left half
        c::footer(d, "", if focus { "System settings" } else if o.radio_focus.is_some() { "Radio settings" } else { "Mix settings" })?;
        let label = super::system::entry(&sf.status);
        let area = c::rect(2, t::FOOTER + 2, 110, 19);
        if focus {
            c::button(d, area, &label, font::BODY, true, t::BACKGROUND)?;
        } else {
            let attention = sf.status.trial.is_some_and(|t| t.applied);
            c::text(d, &label, c::rect(t::MARGIN, t::FOOTER + 5, 106, 16), font::BODY, if attention { t::CHANGED } else { t::SECONDARY }, t::BACKGROUND)?;
        }
    }
    Ok(())
}
/// The key code of X held [`crate::system::RF_HOLD_MS`] (the Pico's input task sends it once a
/// hold).
pub const RF_HOLD_KEY: u8 = 0xC8;
/// RF OFF on the home screen: a red box over the column of each radio whose own switch is off,
/// and a red banner across the screen while the system switch is off (drawn over the tiles, after
/// every repaint of them, meters included).
fn rf_off<D: DrawTarget<Color = Rgb565>>(d: &mut D, rf: Option<crate::system::Rf>, radios: usize) -> Result<(), D::Error> {
    let Some(rf) = rf else { return Ok(()) };
    if !rf.system {
        c::fill(d, c::rect(0, 92, 240, 62), t::RED)?;
        c::centered(d, "RF OFF", c::rect(0, 98, 240, 26), font::LARGE, t::TEXT, t::RED)?;
        return c::centered(d, "All radios: hold X 5 s for on", c::rect(0, 130, 240, 18), font::SMALL, t::TEXT, t::RED);
    }
    let n = radios.clamp(1, 2);
    let width = if n == 1 { 236 } else { 117 };
    for r in 0..n {
        if rf.radios[r] {
            continue;
        }
        let x = t::TILE_MARGIN + r as i32 * 119;
        c::fill(d, c::rect(x, 100, width, 46), t::RED)?;
        c::centered(d, "RF OFF", c::rect(x, 110, width, 26), font::LARGE, t::TEXT, t::RED)?;
    }
    Ok(())
}
fn paint_channels<D: DrawTarget<Color = Rgb565>>(
    d: &mut D,
    p: &ChannelPicker,
    plan: &crate::chanplan::Plan,
    status: &str,
) -> Result<(), D::Error> {
    let groups: Vec<c::Row<'_>, { crate::chanplan::MAX_GROUPS }> =
        plan.groups().iter().map(|g| c::Row::new(&g.name, "")).collect();
    let khz = plan.channels(p.group);
    let mut numbers = Vec::<String<4>, { crate::chanplan::MAX_CHANNELS }>::new();
    let mut mhz = Vec::<String<8>, { crate::chanplan::MAX_CHANNELS }>::new();
    for (i, k) in khz.iter().enumerate() {
        let mut n = String::new();
        let _ = write!(n, "{}", i + 1);
        let _ = numbers.push(n);
        let mut m = String::new();
        let _ = write!(m, "{}.{:03}", k / 1000, k % 1000);
        let _ = mhz.push(m);
    }
    let channels: Vec<c::Row<'_>, { crate::chanplan::MAX_CHANNELS }> =
        numbers.iter().zip(mhz.iter()).map(|(n, m)| c::Row::new(n, m)).collect();
    let mut title = String::<20>::new();
    let _ = write!(title, "Radio {}", p.radio + 1);
    screens::paint(
        &Screen::Channels {
            groups: &groups,
            channels: &channels,
            group: c::ListState::new(p.group, groups.len(), 5),
            channel: c::ListState::new(p.channel, channels.len(), 5),
            channel_focus: p.channel_focus,
            context: if status.is_empty() { &title } else { status },
        },
        d,
    )
}
fn home<D: DrawTarget<Color = Rgb565>>(
    o: &Observed,
    d: &mut D,
    meters_only: bool,
    system_focus: bool,
) -> Result<(), D::Error> {
    let names: Vec<String<8>, 16> = o
        .view
        .labels
        .iter()
        .take(o.view.mixes.len())
        .enumerate()
        .map(|(i, n)| {
            let text = core::str::from_utf8(n).unwrap_or("").trim_end();
            if text.is_empty() {
                let mut name = String::new();
                let _ = write!(name, "Mix {}", o.view.mix_ids[i]);
                name
            } else {
                text.try_into().unwrap_or_default()
            }
        })
        .collect();
    let sources: Vec<String<48>, 16> = o
        .view
        .routes
        .iter()
        .take(o.view.mixes.len())
        .enumerate()
        .map(|(i, &r)| source(&o.view, r, o.view.mixes[i]))
        .collect();
    let mixes: Vec<Mix<'_>, 16> = (0..o.view.mixes.len())
        .map(|i| Mix {
            name: &names[i],
            source: &sources[i],
            stereo: o.view.mixes[i] == Width::Stereo,
            levels: o.view.mix_level(i),
        })
        .collect();
    let groups: Vec<String<24>, 2> = o
        .view
        .radios
        .iter()
        .map(|r| {
            let mut s = String::new();
            if let Some(ch) = r.channel {
                let _ = write!(s, "{} / Ch {}", r.group, ch);
            }
            s
        })
        .collect();
    let mut radios = Vec::<Radio<'_>, 2>::new();
    for (i, r) in o.view.radios.iter().enumerate() {
        let start = (r.first as usize).min(mixes.len());
        let end = (start + r.count as usize).min(mixes.len());
        let _ = radios.push(Radio {
            khz: r.khz,
            group_channel: (!groups[i].is_empty()).then_some(groups[i].as_str()),
            mixes: &mixes[start..end],
        });
    }
    if radios.is_empty() {
        let _ = radios.push(Radio {
            khz: o.khz,
            group_channel: None,
            mixes: &mixes,
        });
    }
    if meters_only {
        let n = radios.len();
        let width = if n == 1 { 236 } else { 117 };
        for (r, radio) in radios.iter().enumerate() {
            let area = c::rect(2 + r as i32 * 119, 43, width, 172);
            for (i, m) in radio.mixes.iter().enumerate() {
                c::tile_meters(
                    d,
                    c::grid_cell(area, radio.mixes.len(), i, n == 2),
                    c::Tile {
                        name: m.name,
                        source: m.source,
                        stereo: m.stereo,
                        levels: m.levels,
                        selected: false,
                    },
                )?;
            }
        }
        return Ok(());
    }
    screens::paint(
        &Screen::Home {
            radios: &radios,
            selected: if system_focus { usize::MAX } else { o.selected },
            header: o.radio_focus,
        },
        d,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ready() -> Controller {
        let mut c = Controller::new();
        c.ui = rack::Ui::with_show_lock(false);
        let mut v = View::empty();
        v.master_supported = true;
        v.name_supported = true;
        v.slots
            .push(rack::Slot {
                name: "Analog 1".try_into().unwrap(),
                first: 0,
                channels: 2,
                lock: None,
            })
            .unwrap();
        v.mixes.push(Width::Stereo).unwrap();
        v.routes[0] = (0, 1);
        v.mix_ids[0] = 1;
        v.labels[0] = *b"Mix 69  ";
        let mut r = rack::Radio::new(0, 1, 471552);
        r.frequency_editable = true;
        r.min_khz = 470750;
        r.max_khz = 607000;
        r.step_khz = 25;
        v.radios.push(r).unwrap();
        c.observe(v);
        c
    }
    fn metadata(c: &Controller) -> crate::layouts::Metadata {
        let mut catalog = osrf_mix_layout::Catalog::new(0, 303).unwrap();
        catalog
            .insert(osrf_mix_layout::Row {
                count: 1,
                stereo_mask: 1,
                used: 151,
            })
            .unwrap();
        catalog
            .insert(osrf_mix_layout::Row {
                count: 2,
                stereo_mask: 3,
                used: 302,
            })
            .unwrap();
        let mut names = [[b' '; 8]; 16];
        names[0] = c.ui.view.labels[0];
        crate::layouts::Metadata {
            session: 3,
            generation: 4,
            revision: 10,
            radio: 0,
            available: u16::MAX,
            layout: osrf_mix_layout::Layout {
                mode: 0,
                entries: [osrf_mix_layout::Mix {
                    id: 0,
                    width: osrf_mix_layout::Width::Stereo,
                    active: true,
                }]
                .into_iter()
                .collect(),
            },
            catalog,
            modes: None,
            names,
            settings:[osrf_mix_layout::Settings::SILENT;16],
        }
    }
    fn mode_metadata(c:&Controller, mode:u8)->crate::layouts::Metadata {
        let mut m=metadata(c);m.layout.mode=mode;
        let mut catalog=osrf_mix_layout::Catalog::new(mode,303).unwrap();
        catalog.insert(osrf_mix_layout::Row{count:1,stereo_mask:1,used:159}).unwrap();m.catalog=catalog;
        let mut modes=crate::mode_catalog::Catalog::new(303).unwrap();
        modes.add_choice(0,"Standard").unwrap();modes.add_choice(4,"Clear").unwrap();
        modes.insert(if mode==0{4}else{0},osrf_mix_layout::Row{count:1,stereo_mask:1,used:159}).unwrap();
        m.modes=Some(modes);m
    }
    #[test]
    fn mode_picker_is_capability_gated_and_waits_for_complete_readback() {
        let mut c=ready();c.ui.open_radio(0);c.ui.field=1;
        c.observe_layout(Some(metadata(&c)));c.input(5,true);assert!(c.modes.is_none());
        let m=mode_metadata(&c,0);c.observe_layout(Some(m));c.input(5,true);assert!(c.modes.is_some());
        for key in [2,5] {assert_eq!(c.input(key,true),None);}
        assert!(c.take_layout_request().is_none());
        c.input(7,true);let request=c.take_layout_request().unwrap();
        assert_eq!(request.layout.mode,4);assert!(c.layout_awaiting());
        c.input(7,true);assert!(c.take_layout_request().is_none());
        c.observe_layout(Some(mode_metadata(&c,0)));assert!(c.modes.is_some());
        c.layout_failed(osrf_mix_layout::Error::Unverified);assert!(!c.layout_awaiting());
        c.input(7,true);assert!(c.take_layout_request().is_none());
        let mut applied=mode_metadata(&c,4);applied.revision=11;
        c.observe_layout(Some(applied));assert!(c.modes.is_none());
        assert_eq!(c.ui.graphics(true,0,0).radio_screen,Some(0));
        assert_eq!(c.ui.field,1);
    }
    #[test]
    fn mode_editor_rejects_stale_metadata_and_drops_drafts_on_disconnect() {
        let mut c=ready();c.ui.open_radio(0);c.ui.field=1;
        c.observe_layout(Some(mode_metadata(&c,0)));c.input(5,true);
        for key in [2,5] {c.input(key,true);}
        c.observe_layout(None);c.input(7,true);assert!(c.take_layout_request().is_none());
        c.input(8,true);assert!(c.modes.is_none());
        c.observe_layout(Some(mode_metadata(&c,0)));c.input(5,true);
        for key in [2,5] {c.input(key,true);}
        c.disconnect();assert!(c.modes.is_none());assert!(c.take_layout_request().is_none());
    }
    #[test]
    fn live_editor_uses_capabilities_and_saves_once_on_back_with_complete_readback() {
        let mut c = ready();
        c.ui.open_radio(0);
        c.ui.field = 3;
        c.input(5, true);
        assert!(c.mixes.is_none()); // old host has no layout capability
        let meta = metadata(&c);
        c.observe_layout(Some(meta.clone()));
        c.input(5, true);
        assert!(c.mixes.is_some());
        for key in [2, 5] {
            c.input(key, true);
        } // Add: choose a width explicitly
        assert_eq!(
            c.mixes.as_ref().unwrap().page,
            super::super::mixes::Page::Add
        );
        for key in [2, 5] {
            c.input(key, true);
        } // this host offers stereo rows only
        assert_eq!(c.mixes.as_ref().unwrap().draft().layout().entries.len(), 2);
        assert!(c.take_layout_request().is_none());
        c.input(7, true);
        let request = c.take_layout_request().unwrap();
        assert_eq!(request.revision, 10);
        assert!(c.layout_awaiting());
        assert!(c.take_layout_request().is_none());
        c.observe_layout(Some(meta.clone()));
        assert!(c.layout_awaiting());
        let mut next = meta;
        next.revision = 11;
        next.layout = request.layout.clone();
        c.observe_layout(Some(next.clone()));
        assert!(c.layout_awaiting()); // metadata alone disagrees with old view
        let mut view = c.ui.view.clone();
        view.mixes.push(Width::Stereo).unwrap();
        view.mix_ids[1] = 2;
        view.labels[1] = *b"Mix B   ";
        view.radios[0].count = 2;
        c.observe(view);
        c.observe_layout(Some(next));
        assert!(c.mixes.is_none());
        assert!(!c.awaiting());
        assert_eq!(c.graphics(true, 0, 0).observed.radio_screen, Some(0));
    }
    #[test]
    fn stale_layout_metadata_and_cancel_never_submit_or_discard_another_identity() {
        let mut c = ready();
        c.ui.open_radio(0);
        c.ui.field = 3;
        let meta = metadata(&c);
        c.observe_layout(Some(meta.clone()));
        c.input(5, true);
        for key in [2, 5, 2, 5] {
            c.input(key, true);
        }
        c.observe_layout(None);
        c.input(7, true);
        assert!(c.take_layout_request().is_none());
        assert!(c.mixes.is_some());
        c.input(8, true);
        assert!(c.mixes.is_none());
        assert!(c.take_layout_request().is_none());
        c.observe_layout(Some(meta));
        c.input(5, true);
        for key in [2, 5, 2, 5, 7] {
            c.input(key, true);
        }
        let request = c.take_layout_request().unwrap();
        c.layout_failed(osrf_mix_layout::Error::Unverified);
        assert_eq!(c.mixes.as_ref().unwrap().draft().layout(), &request.layout);
        c.disconnect();
        assert!(c.take_layout_request().is_none());
        assert!(c.mixes.is_none());
    }
    #[test]
    fn mix_list_active_settings_use_the_existing_immediate_command_path() {
        let mut c=ready();c.observe_layout(Some(metadata(&c)));
        c.ui.open_radio(0);c.ui.field=3;c.input(5,true);c.input(5,true);
        assert!(c.child.is_some());assert!(!c.child.as_ref().unwrap().staged);
        c.input(2,true);c.input(2,true);
        assert!(matches!(c.input(4,true),Some(Command::Settings{master:Some((5,false)),..})));
        assert!(c.mixes.as_ref().unwrap().draft().request().definitions.is_empty());
    }
    #[test]
    fn inactive_settings_stage_by_id_and_old_metadata_is_not_a_failed_save() {
        let mut c=ready();let mut meta=metadata(&c);
        meta.settings[0]=osrf_mix_layout::Settings{left:0,right:1,gain:0,mute:false};
        meta.layout.entries.push(osrf_mix_layout::Mix{id:2,width:osrf_mix_layout::Width::Mono,active:false}).unwrap();
        c.observe_layout(Some(meta.clone()));c.ui.open_radio(0);c.ui.field=3;c.input(5,true);
        c.input(2,true);c.input(5,true);assert!(c.child.as_ref().unwrap().staged);
        for key in [2,2,4] {assert_eq!(c.input(key,true),None);}
        assert_eq!(c.ui.view.masters[0],(5,false));
        c.input(7,true);assert!(c.child.is_none());c.input(7,true);
        let request=c.take_layout_request().unwrap();assert_eq!(request.definitions.len(),1);
        let edit=request.definitions[0];assert_eq!(edit.id,2);assert_eq!(edit.after.settings.gain,5);
        c.observe_layout(Some(meta.clone()));assert!(c.layout_awaiting());
        meta.revision+=1;c.observe_layout(Some(meta.clone()));
        assert_eq!(c.mixes.as_ref().unwrap().error(),Some(osrf_mix_layout::Error::Unverified));
        meta.settings[2]=edit.after.settings;meta.names[2]=edit.after.name;
        c.observe_layout(Some(meta));assert!(c.mixes.is_none());
    }
    #[test]
    fn inactive_name_and_sum_input_remain_local_until_layout_save() {
        let mut c=ready();let mut meta=metadata(&c);
        meta.layout.entries.push(osrf_mix_layout::Mix{id:2,width:osrf_mix_layout::Width::Mono,active:false}).unwrap();
        c.observe_layout(Some(meta));c.ui.open_radio(0);c.ui.field=3;
        for key in [5,2,5,5]{assert_eq!(c.input(key,true),None);}
        c.ui.name_editor.as_mut().unwrap().text=*b"Guitar  ";assert_eq!(c.input(7,true),None);
        assert!(c.ui.name_editor.is_none());assert_eq!(c.ui.view.labels[0],*b"Guitar  ");
        c.input(2,true);c.input(5,true);
        c.input(4,true);c.input(5,true);assert!(c.graphics(true,0,0).observed.picker.unwrap().summed);
        assert_eq!(c.input(5,true),None);
        assert_eq!(c.ui.view.routes[0],(0,1));
        c.input(7,true);c.input(7,true);let r=c.take_layout_request().unwrap();
        assert_eq!(r.definitions.len(),1);assert_eq!(r.definitions[0].id,2);
        assert_eq!(r.definitions[0].after.name,*b"Guitar  ");
        assert_eq!((r.definitions[0].after.settings.left,r.definitions[0].after.settings.right),(0,1));
    }
    #[test]
    fn main_live_format_change_saves_once_and_waits_for_host_readback() {
        let mut c=ready();let mut m=metadata(&c);
        m.catalog.insert(osrf_mix_layout::Row{count:1,stereo_mask:0,used:80}).unwrap();
        c.observe_layout(Some(m.clone()));c.input(5,true);c.ui.field=4;c.input(5,true);
        c.input(1,true);c.input(5,true);let r=c.take_layout_request().unwrap();
        assert_eq!(r.layout.entries[0].width,osrf_mix_layout::Width::Mono);assert!(c.layout_awaiting());
        c.observe_layout(Some(m.clone()));assert!(c.layout_awaiting());
        let mut view=c.ui.view.clone();view.mixes[0]=Width::Mono;c.observe(view);
        m.revision+=1;m.layout=r.layout;c.observe_layout(Some(m));
        assert!(c.mixes.is_none());assert!(c.graphics(true,0,0).observed.editing);assert_eq!(c.ui.field,4);
    }
    #[test]
    fn main_live_format_opens_the_same_editor_and_cancel_returns_to_settings() {
        let mut c=ready();c.observe_layout(Some(metadata(&c)));c.input(5,true);c.ui.field=4;
        c.input(5,true);assert_eq!(c.mixes.as_ref().unwrap().page,super::super::mixes::Page::Format);
        c.input(8,true);assert!(c.mixes.is_none());assert!(c.graphics(true,0,0).observed.editing);
        assert_eq!(c.ui.field,4);assert!(c.take_layout_request().is_none());
    }
    #[test]
    fn stable_ids_keep_focus_when_another_client_reorders() {
        let mut c = ready();
        let mut view = c.ui.view.clone();
        view.mixes.push(Width::Mono).unwrap();
        view.mix_ids[1] = 2;
        view.labels[1] = *b"Other   ";
        view.radios[0].count = 2;
        c.observe(view.clone());
        view.mix_ids.swap(0, 1);
        view.labels.swap(0, 1);
        view.mixes.swap(0, 1);
        c.observe(view);
        assert_eq!(c.ui.selected, 1);
        assert_eq!(c.ui.view.mix_ids[c.ui.selected], 1);
    }
    #[test]
    fn level_is_immediate_and_repeated_input_coalesces_after_readback() {
        let mut c = ready();
        for k in [5, 2, 2] {
            assert_eq!(c.input(k, true), None);
        }
        assert!(matches!(
            c.input(4, true),
            Some(Command::Settings {
                master: Some((5, false)),
                ..
            })
        ));
        c.submitted(true);
        assert_eq!(c.input(4, true), None);
        assert_eq!(c.input(4, true), None);
        assert_eq!(c.poll(true), None);
        let mut v = c.ui.view.clone();
        v.masters[0] = (5, false);
        c.observe(v);
        assert!(matches!(
            c.poll(true),
            Some(Command::Settings {
                master: Some((15, false)),
                ..
            })
        ));
        c.submitted(true);
        c.input(4, true);
        c.timed_out();
        assert_eq!(c.poll(true), None);
        assert_eq!(c.input(6, false), None); // disconnected timeouts cannot retry
    }
    #[test]
    fn completed_source_selection_submits_without_extra_apply() {
        let mut c = ready();
        for k in [5, 2, 5, 2] {
            assert_eq!(c.input(k, true), None);
        }
        assert!(matches!(
            c.input(5, true),
            Some(Command::Settings {
                route: rack::Route {
                    left: rack::NO_INPUT,
                    right: rack::NO_INPUT,
                    ..
                },
                ..
            })
        ));
    }
    #[test]
    fn name_back_saves_but_failure_and_cancel_do_not_hide_a_draft() {
        let mut c = ready();
        c.input(5, true);
        c.input(5, true);
        c.ui.name_editor.as_mut().unwrap().text = *b"Vocals  ";
        assert_eq!(
            c.input(7, true),
            Some(Command::Rename {
                mix: 0,
                name: *b"Vocals  "
            })
        );
        c.submitted(true);
        c.rejected("Host refused change");
        assert!(c.ui.name_editor.is_some());
        assert_eq!(c.input(8, true), None);
        assert!(c.ui.name_editor.is_none());
        assert_eq!(c.ui.view.labels[0], *b"Mix 69  ");
    }
    #[test]
    fn name_editor_closes_only_after_verified_value() {
        let mut c = ready();
        c.input(5, true);
        c.input(5, true);
        c.ui.name_editor.as_mut().unwrap().text = *b"Vocals  ";
        c.input(7, true);
        c.submitted(true);
        c.observe(c.ui.view.clone());
        assert!(c.ui.name_editor.is_some());
        let mut v = c.ui.view.clone();
        v.labels[0] = *b"Vocals  ";
        c.observe(v);
        assert!(c.ui.name_editor.is_none());
        assert!(!c.awaiting());
    }
    #[test]
    fn frequency_has_own_editor_snaps_and_saves_on_back() {
        let mut c = ready();
        c.input(1, true);
        c.input(5, true);
        c.input(4, true);
        assert!(!c.frequency);
        c.input(5, true);
        assert!(c.frequency);
        c.input(4, true);
        assert_eq!(
            c.input(7, true),
            Some(Command::Frequency {
                radio: 0,
                khz: 471575
            })
        );
        c.submitted(true);
        c.observe(c.ui.view.clone());
        assert!(c.frequency);
        let mut v = c.ui.view.clone();
        v.radios[0].khz = 471575;
        c.observe(v);
        assert!(!c.frequency);
        c.input(5, true);
        c.input(4, true);
        assert_eq!(c.input(8, true), None);
        assert!(!c.frequency);
        assert_eq!(c.ui.graphics(true, 0, 0).radio_draft, 471575);
    }
    #[test]
    fn unsupported_controls_never_emit_a_command() {
        let mut c = ready();
        c.input(1, true);
        c.input(5, true);
        for _ in 0..3 {
            c.input(2, true);
            assert_eq!(c.input(5, true), None);
        }
        assert_eq!(c.ui.view.radios[0].khz, 471552);
    }
    #[test]
    fn meters_do_not_repaint_an_editor() {
        let mut c = ready();
        let mut r = Renderer::new();
        assert_eq!(r.plan(&c.graphics(true, 471552, 1)), Update::Full);
        c.ui.view.levels[0] = 70;
        assert_eq!(r.plan(&c.graphics(true, 471552, 1)), Update::Meters);
        c.input(5, true);
        assert_eq!(r.plan(&c.graphics(true, 471552, 1)), Update::Full);
        c.ui.view.levels[0] = 60;
        assert_eq!(r.plan(&c.graphics(true, 471552, 1)), Update::None);
    }
    #[test]
    fn cancel_after_timeout_clears_buffered_changes_before_leaving() {
        let mut c = ready();
        for key in [5, 2, 2] {
            c.input(key, true);
        }
        c.input(4, true);
        c.submitted(true);
        c.input(4, true);
        c.timed_out();
        assert_eq!(c.input(8, true), None);
        assert_eq!(c.steps, 0);
        assert_eq!(c.input(7, true), None);
        assert!(!c.ui.graphics(true, 0, 0).editing);
        assert_eq!(c.poll(true), None);
    }
    #[test]
    fn layout_invalidation_is_not_successful_readback() {
        let mut c = ready();
        for key in [5, 2, 2] {
            c.input(key, true);
        }
        c.input(4, true);
        c.submitted(true);
        c.input(4, true);
        let mut v = c.ui.view.clone();
        v.mixes.push(Width::Mono).unwrap();
        v.radios[0].count = 2;
        c.observe(v);
        assert_eq!(c.poll(true), None);
        assert_eq!(c.steps, 0);
        assert!(!c.completed);
    }
    fn plan() -> crate::chanplan::Plan {
        let mut p = crate::chanplan::Plan::new(0);
        p.push("G1", &[471_750, 481_350, 483_900, 514_650, 520_900]).unwrap();
        p.push("C1", &[477_750, 487_350, 490_050]).unwrap();
        p
    }
    /// Home -> radio screen -> the Group / Ch row.
    fn to_group_row(c: &mut Controller) {
        c.input(1, true);
        c.input(5, true);
        c.input(2, true);
        c.input(2, true);
        assert_eq!(c.ui.graphics(true, 0, 0).field, 2);
    }
    #[test]
    fn group_channel_row_needs_a_plan() {
        let mut c = ready();
        to_group_row(&mut c);
        assert_eq!(c.input(5, true), None);
        assert!(c.channels.is_none());
        c.observe_plan(Some(plan()));
        assert_eq!(c.input(5, true), None);
        assert!(c.channels.is_some());
        // a plan for another radio does not open it
        let mut c = ready();
        let mut other = plan();
        other.radio = 1;
        c.observe_plan(Some(other));
        to_group_row(&mut c);
        c.input(5, true);
        assert!(c.channels.is_none());
    }
    #[test]
    fn picker_navigates_saves_and_closes_on_readback() {
        let mut c = ready();
        c.observe_plan(Some(plan()));
        to_group_row(&mut c);
        c.input(5, true);
        let p = c.channels.clone().unwrap();
        // 471.552 is no channel and the radio reports no pick: the picker starts at the top
        assert_eq!((p.group, p.channel, p.channel_focus), (0, 0, false));
        c.input(2, true); // groups: C1
        c.input(1, true); // back to G1
        c.input(2, true); // C1
        assert_eq!(c.channels.as_ref().unwrap().group, 1);
        c.input(5, true); // into the channels
        assert!(c.channels.as_ref().unwrap().channel_focus);
        c.input(2, true);
        c.input(2, true);
        c.input(2, true); // wraps to the first of three
        c.input(2, true);
        assert_eq!(c.channels.as_ref().unwrap().channel, 1);
        assert_eq!(c.input(7, true), Some(Command::Pick { radio: 0, group: 1, khz: 487_350 }));
        c.submitted(true);
        assert!(c.awaiting());
        // keys wait for the answer
        assert_eq!(c.input(5, true), None);
        // the frequency alone is not the readback
        let mut v = c.ui.view.clone();
        v.radios[0].khz = 487_350;
        c.observe(v.clone());
        assert!(c.channels.is_some() && c.awaiting());
        v.radios[0].group = "C1".try_into().unwrap();
        v.radios[0].channel = Some(2);
        c.observe(v);
        assert!(c.channels.is_none());
        assert!(!c.awaiting());
        // reopened: on the radio's pick
        c.input(5, true);
        let p = c.channels.clone().unwrap();
        assert_eq!((p.group, p.channel, p.channel_focus), (1, 1, true));
        // saving the pick the radio already has sends nothing
        assert_eq!(c.input(5, true), None);
        assert!(c.channels.is_none());
    }
    #[test]
    fn picker_cancel_failure_and_custom() {
        let mut c = ready();
        c.observe_plan(Some(plan()));
        to_group_row(&mut c);
        c.input(5, true);
        c.input(4, true);
        assert!(c.channels.as_ref().unwrap().channel_focus);
        c.input(3, true);
        assert!(!c.channels.as_ref().unwrap().channel_focus);
        assert_eq!(c.input(8, true), None); // X: closed, nothing sent
        assert!(c.channels.is_none());
        assert_eq!(c.ui.view.radios[0].khz, 471_552);
        c.input(5, true);
        c.input(5, true);
        assert_eq!(c.input(5, true), Some(Command::Pick { radio: 0, group: 0, khz: 471_750 }));
        c.submitted(true);
        c.rejected("Rack busy; press A again");
        assert!(!c.awaiting());
        assert!(c.channels.as_ref().is_some_and(|p| p.saving.is_none()));
        assert_eq!(c.ui.graphics(true, 0, 0).radio_draft, 471_552);
        c.input(5, true);
        c.timed_out();
        assert!(!c.awaiting());
        c.input(8, true);
        // the rack reports a channel's frequency with no pick (a typed frequency): Custom, and
        // the picker does not take the frequency for a pick
        let mut v = c.ui.view.clone();
        v.radios[0].khz = 481_350;
        c.observe(v);
        c.input(5, true);
        let p = c.channels.clone().unwrap();
        assert_eq!((p.group, p.channel, p.channel_focus), (0, 0, false));
        c.input(8, true);
        // a new session's plan replaces the old and closes an open picker
        c.input(5, true);
        let mut other = plan();
        other.push("G2", &[500_000]).unwrap();
        c.observe_plan(Some(other));
        assert!(c.channels.is_none());
        c.observe_plan(None);
        c.input(5, true);
        assert!(c.channels.is_none());
    }
    extern crate std;
    struct Screen240(std::vec::Vec<Rgb565>);
    impl OriginDimensions for Screen240 {
        fn size(&self) -> Size {
            Size::new(240, 240)
        }
    }
    impl DrawTarget for Screen240 {
        type Color = Rgb565;
        type Error = core::convert::Infallible;
        fn draw_iter<I: IntoIterator<Item = Pixel<Rgb565>>>(&mut self, pixels: I) -> Result<(), Self::Error> {
            for Pixel(p, c) in pixels {
                if (0..240).contains(&p.x) && (0..240).contains(&p.y) {
                    self.0[(p.y * 240 + p.x) as usize] = c;
                }
            }
            Ok(())
        }
    }
    #[test]
    fn radio_screen_and_picker_paint() {
        let mut c = ready();
        c.observe_plan(Some(plan()));
        to_group_row(&mut c);
        let mut d = Screen240(std::vec![Rgb565::BLACK; 240 * 240]);
        paint(&c.graphics(true, 471_552, 1), Update::Full, &mut d).unwrap();
        let radio = d.0.clone();
        c.input(5, true);
        c.input(4, true);
        paint(&c.graphics(true, 471_552, 1), Update::Full, &mut d).unwrap();
        assert_ne!(d.0, radio);
    }
    fn system_status() -> crate::system::Status {
        let mut s = crate::system::Status::empty();
        s.name = crate::system::text("OSRF Rack");
        s.firmware = crate::system::text("0.1.0");
        s.stored = Some(crate::system::Net::DHCP);
        s
    }
    #[test]
    fn rf_off_is_drawn_from_the_rack_state_and_the_hold_turns_the_system_switch() {
        use crate::system::{Request, Rf};
        let red = |d: &Screen240| d.0.iter().filter(|p| **p == t::RED).count();
        let mut c = ready();
        let mut d = Screen240(std::vec![Rgb565::BLACK; 240 * 240]);
        // a rack without the RF switches (schema 9): nothing drawn, the hold does nothing
        c.observe_system(Some(system_status()));
        paint(&c.graphics(true, 471_552, 1), Update::Full, &mut d).unwrap();
        let none = red(&d);
        c.input(RF_HOLD_KEY, true);
        assert_eq!(c.take_system_request(), None);
        // everything on: no RF OFF
        let mut st = system_status();
        st.rf = Some(Rf::ON);
        c.observe_system(Some(st.clone()));
        paint(&c.graphics(true, 471_552, 1), Update::Full, &mut d).unwrap();
        assert_eq!(red(&d), none);
        // the radio's own switch off: a red box over its column, kept over the meters' repaint
        st.rf = Some(Rf { system: true, radios: [false, true] });
        c.observe_system(Some(st.clone()));
        paint(&c.graphics(true, 471_552, 1), Update::Full, &mut d).unwrap();
        let radio = red(&d);
        assert!(radio >= none + 236 * 30, "{radio}");
        paint(&c.graphics(true, 471_552, 1), Update::Meters, &mut d).unwrap();
        assert_eq!(red(&d), radio);
        // the system switch off: the banner across the screen
        st.rf = Some(Rf { system: false, radios: [false, true] });
        c.observe_system(Some(st.clone()));
        let mut d = Screen240(std::vec![Rgb565::BLACK; 240 * 240]);
        paint(&c.graphics(true, 471_552, 1), Update::Full, &mut d).unwrap();
        assert!(red(&d) >= 240 * 40, "{}", red(&d));
        assert_eq!(d.0[120 * 240 + 1], t::RED, "full width");
        // the hold turns the system switch: on from off
        c.input(0x88, true);
        assert_eq!(c.take_system_request(), None, "X's ordinary hold only says to keep holding");
        c.input(RF_HOLD_KEY, true);
        assert_eq!(c.take_system_request(), Some(Request::RfSystem(true)));
        st.rf = Some(Rf::ON);
        c.observe_system(Some(st.clone()));
        c.input(RF_HOLD_KEY, true);
        assert_eq!(c.take_system_request(), Some(Request::RfSystem(false)));
        // the panel's own show lock refuses it (as Install); the web page's panel lock does not
        c.ui.locked = true;
        c.input(RF_HOLD_KEY, true);
        assert_eq!(c.take_system_request(), None);
        c.ui.locked = false;
        st.lock = true;
        c.observe_system(Some(st.clone()));
        c.input(RF_HOLD_KEY, true);
        assert_eq!(c.take_system_request(), Some(Request::RfSystem(false)));
        // not without a live rack session
        c.input(RF_HOLD_KEY, false);
        assert_eq!(c.take_system_request(), None);
    }
    #[test]
    fn system_entry_joins_the_home_cycle_only_with_a_report() {
        let mut c = ready();
        // without a report: Down from the only tile reaches the radio header, as before
        c.input(2, true);
        assert!(c.graphics(true, 0, 0).observed.radio_focus.is_some());
        c.input(2, true);
        c.observe_system(Some(system_status()));
        c.input(2, true);
        let f = c.graphics(true, 0, 0);
        assert!(f.system.as_ref().is_some_and(|s| s.focus) && f.observed.radio_focus.is_none());
        // Down from it to the header, Up from the header back to it, Up again to the tile
        c.input(2, true);
        assert_eq!(c.graphics(true, 0, 0).observed.radio_focus, Some(0));
        c.input(1, true);
        assert!(c.graphics(true, 0, 0).system.unwrap().focus);
        c.input(1, true);
        let f = c.graphics(true, 0, 0);
        assert!(!f.system.unwrap().focus && f.observed.radio_focus.is_none() && !f.observed.editing);
        // open it, paint it, rename through it
        c.input(2, true);
        c.input(5, true);
        let f = c.graphics(true, 0, 0);
        assert!(f.system.as_ref().unwrap().open.is_some());
        let mut d = Screen240(std::vec![Rgb565::BLACK; 240 * 240]);
        paint(&f, Update::Full, &mut d).unwrap();
        let list = d.0.clone();
        c.input(5, true); // Rack name
        paint(&c.graphics(true, 0, 0), Update::Full, &mut d).unwrap();
        assert_ne!(d.0, list);
        c.input(9, true); // delete the first character
        c.input(7, true);
        assert_eq!(c.take_system_request(), Some(crate::system::Request::Name(crate::system::text("SRF Rack"))));
        assert!(c.system_waiting());
        // meters never repaint over it
        let mut r = Renderer::new();
        let mut f = c.graphics(true, 0, 0);
        r.plan(&f);
        f.observed.view.levels[0] = 50;
        assert_eq!(r.plan(&f), Update::None);
        // the report closes it on readback; a lost report closes the screens
        let mut st = system_status();
        st.name = crate::system::text("SRF Rack");
        c.observe_system(Some(st));
        assert!(!c.system_waiting());
        c.observe_system(None);
        assert!(c.graphics(true, 0, 0).system.is_none());
    }
    #[test]
    fn a_staged_update_prompts_and_installs_only_after_two_confirmations() {
        use super::super::system::Page;
        use crate::system::{Request, Update as Staged, UpdateKind};
        let page = |c: &Controller| c.graphics(true, 0, 0).system.and_then(|s| s.open).map(|s| (s.page, s.field));
        let mut c = ready();
        let mut st = system_status();
        c.observe_system(Some(st.clone()));
        assert_eq!(page(&c), None);
        // staged: the prompt opens by itself, Cancel focused, and paints
        st.update = Some(Staged { id: 4, kind: UpdateKind::Rack, installing: false, left_s: 300 });
        c.observe_system(Some(st.clone()));
        assert_eq!(page(&c), Some((Page::Update(1), 0)));
        let mut d = Screen240(std::vec![Rgb565::BLACK; 240 * 240]);
        paint(&c.graphics(true, 0, 0), Update::Full, &mut d).unwrap();
        let prompt = d.0.clone();
        // Back: closed, the update keeps waiting, the prompt does not reopen for the same one
        c.input(7, true);
        assert_eq!(page(&c), Some((Page::List, 0)));
        assert_eq!(c.take_system_request(), None);
        c.input(8, true);
        c.observe_system(Some(st.clone()));
        assert_eq!(page(&c), None);
        // the System list's first row reopens it
        c.input(2, true);
        c.input(5, true);
        assert_eq!(page(&c), Some((Page::List, 0)));
        c.input(5, true);
        assert_eq!(page(&c), Some((Page::Update(1), 0)));
        // Install, then the second step starts on Cancel again: a double press installs nothing
        c.input(4, true);
        c.input(5, true);
        assert_eq!(page(&c), Some((Page::Update(2), 0)));
        paint(&c.graphics(true, 0, 0), Update::Full, &mut d).unwrap();
        assert_ne!(d.0, prompt);
        assert_eq!(c.take_system_request(), None);
        // the panel's own show lock engaged: Install refused
        c.ui.locked = true;
        c.input(4, true);
        c.input(5, true);
        assert_eq!(c.take_system_request(), None);
        assert_eq!(page(&c), Some((Page::Update(2), 1)));
        // show lock off, the web page's panel lock on: Install goes (that lock is not the update's)
        c.ui.locked = false;
        let mut web = st.clone();
        web.lock = true;
        c.observe_system(Some(web.clone()));
        c.input(5, true);
        assert_eq!(c.take_system_request(), Some(Request::UpdateConfirm(4)));
        c.observe_system(Some(st.clone()));
        assert!(c.system_waiting());
        // done once the rack shows it installing
        st.update = Some(Staged { id: 4, kind: UpdateKind::Rack, installing: true, left_s: 0 });
        c.observe_system(Some(st.clone()));
        assert!(!c.system_waiting());
        assert_eq!(page(&c), Some((Page::Installing, 0)));
        paint(&c.graphics(true, 0, 0), Update::Full, &mut d).unwrap();
        // a new one replaced the old while it was asked about: its own prompt, from step 1
        let mut c = ready();
        let mut st = system_status();
        st.update = Some(Staged { id: 5, kind: UpdateKind::Panel, installing: false, left_s: 300 });
        c.observe_system(Some(st.clone()));
        c.input(4, true);
        c.input(5, true);
        st.update = Some(Staged { id: 6, kind: UpdateKind::Panel, installing: false, left_s: 300 });
        c.observe_system(Some(st.clone()));
        assert_eq!(page(&c), Some((Page::Update(1), 0)));
        // Cancel (the focused button) drops it at the rack, show lock or not; done when the rack
        // shows none
        c.ui.locked = true;
        c.input(5, true);
        assert_eq!(c.take_system_request(), Some(Request::UpdateCancel(6)));
        st.update = None;
        c.observe_system(Some(st.clone()));
        assert!(!c.system_waiting());
        assert_eq!(page(&c), Some((Page::List, 0)));
        // not over an editor: a staged update while the channel picker is open waits in the list
        let mut c = ready();
        let st0 = system_status();
        c.observe_system(Some(st0));
        c.channels = Some(ChannelPicker { radio: 0, group: 0, channel: 0, channel_focus: false, saving: None });
        st.update = Some(Staged { id: 9, kind: UpdateKind::Rack, installing: false, left_s: 300 });
        c.observe_system(Some(st.clone()));
        assert!(c.system.is_none());
        assert_eq!(super::super::system::entry(&st).as_str(), "Update waiting");
    }
    #[test]
    fn an_update_in_progress_takes_the_screen_and_only_an_upload_can_be_put_away() {
        use crate::system::{component, stage, step, Progress};
        let mut c = ready();
        let mut st = system_status();
        c.observe_system(Some(st.clone()));
        let mut d = Screen240(std::vec![Rgb565::BLACK; 240 * 240]);
        paint(&c.graphics(true, 0, 0), Update::Full, &mut d).unwrap();
        let home = d.0.clone();
        // uploading (audio running): shown, keys do nothing but Back, which puts it away
        let up = Progress { component: component::MAIN, stage: stage::UPLOADING, step: step::RECEIVE, reason: 0, index: 1, count: 9, done: 100_000, total: 450_000 };
        st.progress = Some(up);
        c.observe_system(Some(st.clone()));
        assert_eq!(c.graphics(true, 0, 0).updating, Some(up));
        paint(&c.graphics(true, 0, 0), Update::Full, &mut d).unwrap();
        assert_ne!(d.0, home);
        let uploading = d.0.clone();
        assert_eq!(c.input(2, true), None);
        assert_eq!(c.graphics(true, 0, 0).updating, Some(up));
        c.input(8, true);
        assert_eq!(c.graphics(true, 0, 0).updating, None);
        // its progress moving does not bring it back; the next stage does
        st.progress = Some(Progress { done: 200_000, ..up });
        c.observe_system(Some(st.clone()));
        assert_eq!(c.graphics(true, 0, 0).updating, None);
        let check = Progress { stage: stage::CHECKING, step: step::CHECK, index: 2, ..up };
        st.progress = Some(check);
        c.observe_system(Some(st.clone()));
        assert_eq!(c.graphics(true, 0, 0).updating, Some(check));
        // installing (audio stopped): Back does not put it away; each step, done and failed paint
        for p in [
            Progress { stage: stage::INSTALLING, step: step::STOP_AUDIO, index: 4, done: 0, total: 0, ..up },
            Progress { stage: stage::INSTALLING, step: step::ERASE, index: 6, done: 0, total: 0, ..up },
            Progress { stage: stage::INSTALLING, step: step::WRITE, index: 7, done: 300_000, total: 696_816, ..up },
            Progress { component: component::UI, stage: stage::INSTALLING, step: step::SEND, index: 5, count: 6, ..up },
            Progress { component: component::RADIO, stage: stage::INSTALLING, step: 40, index: 0, count: 0, ..up },
            Progress { component: component::IO, stage: stage::INSTALLING, step: 41, index: 0, count: 0, ..up },
            Progress { stage: stage::DONE, step: step::RESTART, index: 9, done: 696_816, total: 696_816, ..up },
            Progress { stage: stage::FAILED, step: step::WRITE, index: 7, reason: 0x2a, ..up },
        ] {
            st.progress = Some(p);
            c.observe_system(Some(st.clone()));
            c.input(8, true);
            c.input(7, true);
            assert_eq!(c.graphics(true, 0, 0).updating, Some(p));
            paint(&c.graphics(true, 0, 0), Update::Full, &mut d).unwrap();
            assert_ne!(d.0, uploading);
            // the meters' updates do not repaint it
            let before = d.0.clone();
            d.0.fill(Rgb565::BLACK);
            paint(&c.graphics(true, 0, 0), Update::Meters, &mut d).unwrap();
            assert!(d.0.iter().all(|p| *p == Rgb565::BLACK));
            d.0 = before;
        }
        // over, back to the screens
        st.progress = None;
        c.observe_system(Some(st.clone()));
        assert_eq!(c.graphics(true, 0, 0).updating, None);
    }
    #[test]
    fn the_boot_screen_names_the_product_until_the_rack_answers() {
        let c = Controller::new();
        let mut d = Screen240(std::vec![Rgb565::BLACK; 240 * 240]);
        paint(&c.graphics(false, 0, 0), Update::Full, &mut d).unwrap();
        assert!(d.0.iter().any(|p| *p != Rgb565::BLACK));
        assert_eq!(super::super::boot::PRODUCT_NAME, "OpenStageRF");
        let mut e = Screen240(std::vec![Rgb565::BLACK; 240 * 240]);
        super::super::boot::paint(&mut e).unwrap();
        assert!(d.0 == e.0);
    }
}