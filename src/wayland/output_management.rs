// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Listing and arranging monitors (`wlr-output-management-v1`), for clients
//! with the `outputs` privilege. `displays` checks and applies changes.
//!
//! - **Every connected monitor is a head,** enabled or not. Each round, the
//!   heads are compared with what the clients were told. If anything
//!   changed, whatever changed it, there is a new serial, and they are sent
//!   the differences and then `done`.
//! - **A configuration** gets exactly one answer. One that was made for an
//!   older serial is cancelled. What waits or changed in the same round
//!   counts, too, so it is applied and compared first.
//! - A monitor that changes what it says it is (some do shortly after they
//!   connect) is another head. One that changes its modes is not.

use std::sync::{Arc, Mutex};

use smithay::{
    reexports::{
        wayland_protocols_wlr::output_management::v1::server::{
            zwlr_output_configuration_head_v1::{self as config_head, ZwlrOutputConfigurationHeadV1},
            zwlr_output_configuration_v1::{self as config, ZwlrOutputConfigurationV1},
            zwlr_output_head_v1::{self as output_head, AdaptiveSyncState, ZwlrOutputHeadV1},
            zwlr_output_manager_v1::{self as manager, ZwlrOutputManagerV1},
            zwlr_output_mode_v1::{self as output_mode, ZwlrOutputModeV1},
        },
        wayland_server::{
            Client, DataInit, DisplayHandle, New, Resource, WEnum, Weak, backend::ClientId,
            protocol::wl_output::Transform,
        },
    },
    wayland::{Dispatch2, GlobalDispatch2},
};

use crate::{
    backend::modes::ModeInfo,
    displays::{Change, Head, Use},
    privilege::{self, Group},
    state::Reika,
    wayland::display_extras::{self, ConfigurationExtras},
};

const VERSION: u32 = 4;
/// Modes have no version 4.
const MODE_VERSION: u32 = 3;

#[derive(Debug)]
pub struct OutputManagementState {
    /// Every head, with an ID that is never used again for another one.
    heads: Vec<(u64, Head)>,
    next_id: u64,
    serial: u32,
    managers: Vec<Manager>,
}

/// A client's `zwlr_output_manager_v1`.
#[derive(Debug)]
struct Manager {
    manager: ZwlrOutputManagerV1,
    client: Client,
    heads: Vec<SentHead>,
    /// The last serial it was sent.
    serial: Option<u32>,
}

/// What a client was told about a head.
#[derive(Debug)]
struct SentHead {
    id: u64,
    resource: ZwlrOutputHeadV1,
    modes: Vec<ZwlrOutputModeV1>,
    head: Head,
}

pub struct ManagerGlobal;

pub struct ManagerData;

pub struct HeadData {
    id: u64,
}

pub struct ModeData {
    head: u64,
    mode: ModeInfo,
}

/// A configuration that a client puts together.
#[derive(Debug)]
pub struct Configuration {
    serial: u32,
    /// Applied or tested.
    pub used: bool,
    heads: Vec<(u64, Setting)>,
    /// What `reika_displays_v1` adds.
    pub extras: ConfigurationExtras,
}

impl Configuration {
    /// One that cannot be used.
    pub fn used() -> Configuration {
        Configuration {
            serial: 0,
            used: true,
            heads: Vec::new(),
            extras: ConfigurationExtras::default(),
        }
    }
}

/// The ID of a head, if it is one of output management's.
pub fn head_id(head: &ZwlrOutputHeadV1) -> Option<u64> {
    head.data::<HeadData>().map(|data| data.id)
}

/// What a configuration holds, if it is one of output management's.
pub fn configuration_of(configuration: &ZwlrOutputConfigurationV1) -> Option<Arc<Mutex<Configuration>>> {
    configuration
        .data::<ConfigurationData>()
        .map(|data| data.0.clone())
}

/// What it says about a head.
#[derive(Debug, Default)]
struct Setting {
    change: Change,
    mode_set: bool,
    transform: Option<Transform>,
}

impl Setting {
    /// `None`: a mode that is not one of the head's.
    fn set_mode(&mut self, mode: Option<ModeInfo>) -> Set {
        if std::mem::replace(&mut self.mode_set, true) {
            return Err((config_head::Error::AlreadySet, "a mode has been set before"));
        }
        self.change.mode = mode;
        if mode.is_none() {
            self.change.unsupported = Some("custom modes");
        }
        Ok(())
    }
}

pub struct ConfigurationData(Arc<Mutex<Configuration>>);

pub struct ConfigurationHeadData {
    configuration: Weak<ZwlrOutputConfigurationV1>,
    shared: Arc<Mutex<Configuration>>,
    head: u64,
    /// It is the only object for its head.
    valid: bool,
}

impl OutputManagementState {
    pub fn new(dh: &DisplayHandle) -> OutputManagementState {
        dh.create_global::<Reika, ZwlrOutputManagerV1, _>(VERSION, ManagerGlobal);
        OutputManagementState {
            heads: Vec::new(),
            next_id: 0,
            serial: 0,
            managers: Vec::new(),
        }
    }

    pub fn serial(&self) -> u32 {
        self.serial
    }

    /// Every head, by ID.
    pub fn heads(&self) -> &[(u64, Head)] {
        &self.heads
    }
}

impl Reika {
    /// Runs after every round, and before a configuration is looked at:
    /// compares the heads with what the clients were told.
    pub fn refresh_output_management(&mut self) {
        let heads = self.heads();
        let state = &mut self.output_management;
        let mut new = Vec::new();
        for head in heads {
            let old = state.heads.iter().find(|(_, old)| is_same(old, &head));
            let id = old.map(|(id, _)| *id).unwrap_or_else(|| {
                state.next_id += 1;
                state.next_id
            });
            new.push((id, head));
        }
        if new != state.heads {
            state.heads = new;
            state.serial = state.serial.wrapping_add(1);
        }
        state.managers.retain(|m| m.manager.is_alive());
        for manager in &mut state.managers {
            if manager.serial != Some(state.serial) {
                manager.update(&self.display_handle, &state.heads);
                manager.manager.done(state.serial);
                manager.serial = Some(state.serial);
            }
        }
        self.refresh_display_extras();
    }

    fn use_configuration(
        &mut self,
        client: &Client,
        resource: &ZwlrOutputConfigurationV1,
        shared: &Mutex<Configuration>,
        test: bool,
    ) {
        let (serial, mut changes, extras) = {
            let mut configuration = shared.lock().expect("configuration");
            configuration.used = true;
            let changes = configuration.heads.iter();
            let changes: Vec<_> = changes.map(|(id, s)| (*id, s.change.clone())).collect();
            let extras = std::mem::take(&mut configuration.extras);
            (configuration.serial, changes, extras)
        };
        self.apply_waiting_changes();
        self.refresh_output_management();
        let state = &self.output_management;
        if serial != state.serial {
            resource.cancelled();
            display_extras::not_applied(extras.trial);
            return;
        }
        // The extras name heads that are on in this configuration.
        let on = |id: u64| changes.iter().any(|(other, c)| *other == id && c.enabled);
        let off = extras.heads().find(|id| !on(*id));
        if let Some(id) = off {
            let name = state.heads.iter().find(|(other, _)| *other == id);
            let name = name.map_or("a head", |(_, h)| h.monitor.connector.as_str());
            tracing::warn!("display layout not applied: {name} has extras, and is not on in it");
            resource.failed();
            display_extras::not_applied(extras.trial);
            return;
        }
        for (id, change) in &mut changes {
            change.primary = extras.primary == Some(*id);
            if let Some((_, policy)) = extras.vrr.iter().find(|(other, _)| other == id) {
                change.vrr_policy = Some(*policy);
            }
            if let Some((_, bits)) = extras.bit_depth.iter().find(|(other, _)| other == id) {
                change.bit_depth = Some(*bits);
            }
        }

        let mut by_connector = Vec::new();
        for (id, head) in &state.heads {
            let name = &head.monitor.connector;
            if let Some((_, change)) = changes.iter().find(|(other, _)| other == id) {
                by_connector.push((name.clone(), change.clone()));
            } else if state.can_configure(client, *id) {
                resource.post_error(
                    config::Error::UnconfiguredHead,
                    format!("{name} is not configured"),
                );
                display_extras::not_applied(extras.trial);
                return;
            } else {
                // It released the head, so it stays as it is.
                let change = Change {
                    enabled: head.enabled,
                    ..Change::default()
                };
                by_connector.push((name.clone(), change));
            }
        }
        let what = if test { "tested" } else { "applied" };
        let how = match (&extras.trial, test) {
            (_, true) => Use::Test,
            (Some((_, seconds)), false) => Use::Trial(std::time::Duration::from_secs(u64::from(*seconds))),
            (None, false) => Use::Apply,
        };
        match self.change_outputs(&by_connector, how) {
            Ok(trial) => {
                tracing::info!("display layout {what}");
                resource.succeeded();
                match (trial, extras.trial) {
                    (Some(id), Some((object, _))) => self.display_extras.started(id, object),
                    (_, object) => display_extras::not_applied(object),
                }
            }
            Err(e) => {
                tracing::warn!("display layout not {what}: {e}");
                resource.failed();
                display_extras::not_applied(extras.trial);
            }
        }
    }
}

impl OutputManagementState {
    /// Whether the client has the head.
    fn can_configure(&self, client: &Client, id: u64) -> bool {
        let managers = self.managers.iter().filter(|m| m.client.id() == client.id());
        let mut heads = managers.flat_map(|m| &m.heads);
        heads.any(|h| h.id == id && h.resource.is_alive())
    }
}

/// Whether a head is the same one as before. These are only sent once.
fn is_same(a: &Head, b: &Head) -> bool {
    let key = |h: &Head| {
        let m = &h.monitor;
        (
            m.connector.clone(),
            m.make.clone(),
            m.model.clone(),
            m.serial.clone(),
            (m.width_mm, m.height_mm),
        )
    };
    key(a) == key(b)
}

impl Manager {
    /// Sends what changed. `done` has to follow.
    fn update(&mut self, dh: &DisplayHandle, heads: &[(u64, Head)]) {
        self.heads.retain(|sent| {
            let keep = heads.iter().any(|(id, _)| *id == sent.id);
            if !keep {
                sent.finish_modes();
                if sent.resource.is_alive() {
                    sent.resource.finished();
                }
            }
            keep
        });
        for (id, head) in heads {
            match self.heads.iter_mut().find(|sent| sent.id == *id) {
                Some(sent) if sent.resource.is_alive() => sent.update(dh, &self.client, head),
                // Released: the client does not want to hear of it.
                Some(_) => {}
                None => {
                    if let Some(sent) = SentHead::new(dh, &self.client, &self.manager, *id, head) {
                        self.heads.push(sent);
                    }
                }
            }
        }
    }
}

impl SentHead {
    /// Announces a head, with everything about it. `None`: the client is gone.
    fn new(
        dh: &DisplayHandle,
        client: &Client,
        manager: &ZwlrOutputManagerV1,
        id: u64,
        head: &Head,
    ) -> Option<SentHead> {
        let data = HeadData { id };
        let resource = client
            .create_resource::<ZwlrOutputHeadV1, _, Reika>(dh, manager.version(), data)
            .ok()?;
        manager.head(&resource);
        let monitor = &head.monitor;
        resource.name(monitor.connector.clone());
        // As Smithay describes the `wl_output`.
        resource.description(format!(
            "{} - {} - {}",
            monitor.make, monitor.model, monitor.connector
        ));
        if monitor.width_mm > 0 && monitor.height_mm > 0 {
            resource.physical_size(monitor.width_mm as i32, monitor.height_mm as i32);
        }
        if resource.version() >= output_head::EVT_MAKE_SINCE {
            if !monitor.make.is_empty() {
                resource.make(monitor.make.clone());
            }
            if !monitor.model.is_empty() {
                resource.model(monitor.model.clone());
            }
            if !monitor.serial.is_empty() {
                resource.serial_number(monitor.serial.clone());
            }
        }
        let mut sent = SentHead {
            id,
            resource,
            modes: Vec::new(),
            head: head.clone(),
        };
        sent.send_modes(dh, client, head);
        sent.send_state(head, None);
        Some(sent)
    }

    fn update(&mut self, dh: &DisplayHandle, client: &Client, head: &Head) {
        let mut old = self.head.clone();
        if old.monitor.modes != head.monitor.modes {
            self.finish_modes();
            self.send_modes(dh, client, head);
            // It was one of the old ones.
            old.mode = None;
        }
        self.send_state(head, Some(&old));
        self.head = head.clone();
    }

    fn finish_modes(&self) {
        for mode in self.modes.iter().filter(|m| m.is_alive()) {
            mode.finished();
        }
    }

    fn send_modes(&mut self, dh: &DisplayHandle, client: &Client, head: &Head) {
        self.modes.clear();
        let version = self.resource.version().min(MODE_VERSION);
        for mode in &head.monitor.modes {
            let data = ModeData {
                head: self.id,
                mode: *mode,
            };
            let Ok(resource) = client.create_resource::<ZwlrOutputModeV1, _, Reika>(dh, version, data) else {
                return;
            };
            self.resource.mode(&resource);
            resource.size(i32::from(mode.width), i32::from(mode.height));
            if mode.refresh > 0 {
                resource.refresh(mode.refresh as i32);
            }
            if mode.preferred {
                resource.preferred();
            }
            self.modes.push(resource);
        }
    }

    /// Sends what is different from `old`. A head that is turned on gets
    /// everything.
    fn send_state(&self, head: &Head, old: Option<&Head>) {
        let resource = &self.resource;
        if old.is_none_or(|old| old.enabled != head.enabled) {
            resource.enabled(i32::from(head.enabled));
        }
        let old = old.filter(|old| old.enabled);
        if head.enabled {
            if let Some(mode) = head.mode.filter(|m| old.and_then(|o| o.mode) != Some(*m)) {
                let index = head.monitor.modes.iter().position(|m| *m == mode);
                if let Some(mode) = index.and_then(|i| self.modes.get(i)).filter(|m| m.is_alive()) {
                    resource.current_mode(mode);
                }
            }
            if let Some(p) = head.position.filter(|p| old.and_then(|o| o.position) != Some(*p)) {
                resource.position(p.x, p.y);
            }
            if old.is_none() {
                resource.transform(Transform::Normal);
            }
            if let Some(scale) = head.scale.filter(|s| old.and_then(|o| o.scale) != Some(*s)) {
                resource.scale(scale);
            }
        }
        if resource.version() >= output_head::EVT_ADAPTIVE_SYNC_SINCE
            && old.is_none_or(|old| old.vrr != head.vrr)
        {
            resource.adaptive_sync(match head.vrr {
                true => AdaptiveSyncState::Enabled,
                false => AdaptiveSyncState::Disabled,
            });
        }
    }
}

impl GlobalDispatch2<ZwlrOutputManagerV1, Reika> for ManagerGlobal {
    fn bind(
        &self,
        state: &mut Reika,
        _dh: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrOutputManagerV1>,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        state.output_management.managers.push(Manager {
            manager: data_init.init(resource, ManagerData),
            client: client.clone(),
            heads: Vec::new(),
            serial: None,
        });
        state.refresh_output_management();
    }

    fn can_view(&self, client: &Client) -> bool {
        privilege::has(client, Group::Outputs)
    }
}

impl Dispatch2<ZwlrOutputManagerV1, Reika> for ManagerData {
    fn request(
        &self,
        _state: &mut Reika,
        _client: &Client,
        resource: &ZwlrOutputManagerV1,
        request: manager::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        match request {
            manager::Request::CreateConfiguration { id, serial } => {
                let configuration = Configuration {
                    serial,
                    used: false,
                    heads: Vec::new(),
                    extras: ConfigurationExtras::default(),
                };
                data_init.init(id, ConfigurationData(Arc::new(Mutex::new(configuration))));
            }
            manager::Request::Stop => {
                // This destroys the manager, and so ends it.
                resource.finished();
            }
            _ => {}
        }
    }

    fn destroyed(&self, state: &mut Reika, _client: ClientId, resource: &ZwlrOutputManagerV1) {
        let managers = &mut state.output_management.managers;
        managers.retain(|m| &m.manager != resource);
    }
}

impl Dispatch2<ZwlrOutputHeadV1, Reika> for HeadData {
    fn request(
        &self,
        _state: &mut Reika,
        _client: &Client,
        _resource: &ZwlrOutputHeadV1,
        _request: output_head::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        // Only `release`.
    }
}

impl Dispatch2<ZwlrOutputModeV1, Reika> for ModeData {
    fn request(
        &self,
        _state: &mut Reika,
        _client: &Client,
        _resource: &ZwlrOutputModeV1,
        _request: output_mode::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        // Only `release`.
    }
}

impl ConfigurationData {
    /// Adds a head. Whether it was not there yet, and the configuration not
    /// used; a protocol error otherwise.
    fn add(
        &self,
        resource: &ZwlrOutputConfigurationV1,
        head: &ZwlrOutputHeadV1,
        enabled: bool,
    ) -> Option<u64> {
        let id = head.data::<HeadData>()?.id;
        let mut configuration = self.0.lock().expect("configuration");
        if configuration.used {
            resource.post_error(config::Error::AlreadyUsed, "it was applied or tested");
            return None;
        }
        if configuration.heads.iter().any(|(other, _)| *other == id) {
            resource.post_error(
                config::Error::AlreadyConfiguredHead,
                "the head was configured before",
            );
            return None;
        }
        let change = Change {
            enabled,
            ..Change::default()
        };
        let setting = Setting {
            change,
            ..Setting::default()
        };
        configuration.heads.push((id, setting));
        Some(id)
    }
}

impl Dispatch2<ZwlrOutputConfigurationV1, Reika> for ConfigurationData {
    fn request(
        &self,
        state: &mut Reika,
        client: &Client,
        resource: &ZwlrOutputConfigurationV1,
        request: config::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        match request {
            config::Request::EnableHead { id, head } => {
                let added = self.add(resource, &head, true);
                let data = ConfigurationHeadData {
                    configuration: resource.downgrade(),
                    shared: self.0.clone(),
                    head: added.unwrap_or_default(),
                    valid: added.is_some(),
                };
                data_init.init(id, data);
            }
            config::Request::DisableHead { head } => {
                self.add(resource, &head, false);
            }
            config::Request::Apply | config::Request::Test => {
                if self.0.lock().expect("configuration").used {
                    resource.post_error(config::Error::AlreadyUsed, "it was applied or tested");
                    return;
                }
                let test = matches!(request, config::Request::Test);
                state.use_configuration(client, resource, &self.0, test);
            }
            _ => {}
        }
    }
}

impl Dispatch2<ZwlrOutputConfigurationHeadV1, Reika> for ConfigurationHeadData {
    fn request(
        &self,
        _state: &mut Reika,
        _client: &Client,
        resource: &ZwlrOutputConfigurationHeadV1,
        request: config_head::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        use config_head::{Error, Request};
        if !self.valid {
            return;
        }
        let mut configuration = self.shared.lock().expect("configuration");
        if configuration.used {
            if let Ok(configuration) = self.configuration.upgrade() {
                configuration.post_error(config::Error::AlreadyUsed, "it was applied or tested");
            }
            return;
        }
        let mut heads = configuration.heads.iter_mut();
        let Some((_, set)) = heads.find(|(id, _)| *id == self.head) else {
            return;
        };
        let result = match request {
            Request::SetMode { mode } => match mode.data::<ModeData>() {
                Some(data) if data.head == self.head => set.set_mode(Some(data.mode)),
                _ => Err((Error::InvalidMode, "the mode is another head's")),
            },
            Request::SetCustomMode {
                width,
                height,
                refresh,
            } => match width > 0 && height > 0 && refresh >= 0 {
                true => set.set_mode(None),
                false => Err((Error::InvalidCustomMode, "the mode is not valid")),
            },
            Request::SetPosition { x, y } => once(&mut set.change.position, (x, y).into()),
            Request::SetTransform { transform } => match transform {
                WEnum::Value(transform) => {
                    if transform != Transform::Normal {
                        set.change.unsupported = Some("rotation");
                    }
                    once(&mut set.transform, transform)
                }
                WEnum::Unknown(_) => Err((Error::InvalidTransform, "the transform is not valid")),
            },
            Request::SetScale { scale } => match scale > 0.0 {
                true => once(&mut set.change.scale, scale),
                false => Err((Error::InvalidScale, "the scale must be more than 0")),
            },
            Request::SetAdaptiveSync { state } => match state {
                WEnum::Value(state) => once(&mut set.change.vrr, state == AdaptiveSyncState::Enabled),
                WEnum::Unknown(_) => Err((
                    Error::InvalidAdaptiveSyncState,
                    "the adaptive sync state is not valid",
                )),
            },
            _ => Ok(()),
        };
        if let Err((error, message)) = result {
            resource.post_error(error, message);
        }
    }
}

type Set = Result<(), (config_head::Error, &'static str)>;

/// Sets a property that may be set only once.
fn once<T>(property: &mut Option<T>, value: T) -> Set {
    match property.replace(value) {
        None => Ok(()),
        Some(_) => Err((config_head::Error::AlreadySet, "it has been set before")),
    }
}
