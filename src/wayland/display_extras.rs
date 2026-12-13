// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What display settings need beside output management
//! (`reika_displays_v1`): the primary screen, the VRR policy, the bit
//! depth, and the settings `[[outputs]]` fixes, for each head; and for each
//! configuration, those to change and whether it is a trial.
//!
//! - **Heads** get their extras when they are asked for, then whatever
//!   changed, each time with `done`, in the round that changed it.
//! - **Configurations** keep what they are given until they are applied or
//!   tested (`output_management`). A trial ends once: kept, or put back.

use std::sync::{Arc, Mutex};

use reika_protocols::server::displays::{
    reika_display_configuration_v1::{self as configuration, ReikaDisplayConfigurationV1},
    reika_display_head_v1::{self as head, Capability, ReikaDisplayHeadV1, VrrPolicy},
    reika_display_trial_v1::{self as trial, Reason, ReikaDisplayTrialV1},
    reika_displays_manager_v1::{self as manager, ReikaDisplaysManagerV1},
};
use smithay::{
    reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource, WEnum, backend::ClientId},
    wayland::{Dispatch2, GlobalDispatch2},
};

use crate::{
    displays::{Head, Revert, TrialEnd},
    outputs::Vrr,
    privilege::{self, Group},
    state::Reika,
    wayland::output_management::{self, Configuration},
};

const VERSION: u32 = 1;

/// Seconds a trial may last.
const TRIAL_SECONDS: std::ops::RangeInclusive<u32> = 5..=120;

#[derive(Debug, Default)]
pub struct DisplayExtrasState {
    heads: Vec<HeadExtras>,
    /// Trials that run, by the compositor's ID.
    trials: Vec<(u64, ReikaDisplayTrialV1)>,
}

#[derive(Debug)]
struct HeadExtras {
    resource: ReikaDisplayHeadV1,
    head: u64,
    sent: Option<Extras>,
}

/// What a head object was told.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Extras {
    primary: bool,
    vrr_policy: Vrr,
    bit_depth: u8,
    vrr_capable: bool,
    fixed: u32,
}

impl Extras {
    fn of(head: &Head) -> Extras {
        Extras {
            primary: head.primary,
            vrr_policy: head.vrr_policy,
            bit_depth: head.bit_depth,
            vrr_capable: head.monitor.vrr_capable,
            fixed: head.fixed,
        }
    }
}

/// What a configuration object adds to its configuration.
#[derive(Debug, Default)]
pub struct ConfigurationExtras {
    pub extended: bool,
    /// By head ID.
    pub primary: Option<u64>,
    pub vrr: Vec<(u64, Vrr)>,
    pub bit_depth: Vec<(u64, u8)>,
    /// The trial, and its seconds.
    pub trial: Option<(ReikaDisplayTrialV1, u32)>,
}

impl ConfigurationExtras {
    /// The heads it names.
    pub fn heads(&self) -> impl Iterator<Item = u64> + '_ {
        let vrr = self.vrr.iter().map(|(id, _)| *id);
        let bits = self.bit_depth.iter().map(|(id, _)| *id);
        self.primary.into_iter().chain(vrr).chain(bits)
    }
}

pub struct ExtrasGlobal;

pub struct ExtrasManagerData;

pub struct HeadExtrasData;

pub struct ConfigurationExtrasData(Arc<Mutex<Configuration>>);

pub struct TrialData;

impl DisplayExtrasState {
    pub fn new(dh: &DisplayHandle) -> DisplayExtrasState {
        dh.create_global::<Reika, ReikaDisplaysManagerV1, _>(VERSION, ExtrasGlobal);
        DisplayExtrasState::default()
    }

    /// Keeps a trial that was applied, for its end.
    pub fn started(&mut self, id: u64, trial: ReikaDisplayTrialV1) {
        self.trials.push((id, trial));
    }
}

/// A trial that never started ends here.
pub fn not_applied(trial: Option<(ReikaDisplayTrialV1, u32)>) {
    if let Some((trial, _)) = trial.filter(|(t, _)| t.is_alive()) {
        trial.reverted(Reason::NotApplied);
    }
}

impl Reika {
    /// Sends heads what changed, and trials how they ended. Runs with
    /// `refresh_output_management`.
    pub fn refresh_display_extras(&mut self) {
        let heads = self.output_management.heads();
        let state = &mut self.display_extras;
        state.heads.retain(|h| h.resource.is_alive());
        for extras in &mut state.heads {
            let Some((_, head)) = heads.iter().find(|(id, _)| *id == extras.head) else {
                continue;
            };
            let now = Extras::of(head);
            if extras.sent != Some(now) {
                send(&extras.resource, &now, extras.sent.as_ref());
                extras.sent = Some(now);
            }
        }

        for (id, end) in self.displays.take_ended() {
            let trials = &mut self.display_extras.trials;
            let Some(index) = trials.iter().position(|(t, _)| *t == id) else {
                continue;
            };
            let (_, trial) = trials.remove(index);
            if !trial.is_alive() {
                continue;
            }
            match end {
                TrialEnd::Kept => trial.kept(),
                TrialEnd::Reverted(why) => trial.reverted(match why {
                    Revert::Requested => Reason::Requested,
                    Revert::Expired => Reason::Expired,
                    Revert::Monitors => Reason::Monitors,
                    Revert::Failed => Reason::Failed,
                }),
            }
        }
        self.display_extras.trials.retain(|(_, t)| t.is_alive());
    }
}

/// Sends what differs from `old`, then `done`.
fn send(resource: &ReikaDisplayHeadV1, now: &Extras, old: Option<&Extras>) {
    if old.is_none_or(|o| o.primary != now.primary) {
        resource.primary(u32::from(now.primary));
    }
    if old.is_none_or(|o| o.vrr_policy != now.vrr_policy) {
        resource.vrr_policy(match now.vrr_policy {
            Vrr::Off => VrrPolicy::Off,
            Vrr::On => VrrPolicy::On,
            Vrr::Fullscreen => VrrPolicy::Fullscreen,
        });
    }
    if old.is_none_or(|o| o.bit_depth != now.bit_depth) {
        resource.bit_depth(u32::from(now.bit_depth));
    }
    if old.is_none_or(|o| o.vrr_capable != now.vrr_capable) {
        resource.capabilities(match now.vrr_capable {
            true => Capability::Vrr,
            false => Capability::empty(),
        });
    }
    if old.is_none_or(|o| o.fixed != now.fixed) {
        resource.fixed(head::Setting::from_bits_truncate(now.fixed));
    }
    resource.done();
}

impl GlobalDispatch2<ReikaDisplaysManagerV1, Reika> for ExtrasGlobal {
    fn bind(
        &self,
        _state: &mut Reika,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ReikaDisplaysManagerV1>,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        data_init.init(resource, ExtrasManagerData);
    }

    fn can_view(&self, client: &Client) -> bool {
        privilege::has(client, Group::Outputs)
    }
}

impl Dispatch2<ReikaDisplaysManagerV1, Reika> for ExtrasManagerData {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        resource: &ReikaDisplaysManagerV1,
        request: manager::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        match request {
            manager::Request::GetHead { id, head } => {
                let resource = data_init.init(id, HeadExtrasData);
                // A head the client was told of: it has an ID.
                if let Some(head) = output_management::head_id(&head) {
                    state.display_extras.heads.push(HeadExtras {
                        resource,
                        head,
                        sent: None,
                    });
                    state.refresh_display_extras();
                }
            }
            manager::Request::GetConfiguration { id, configuration } => {
                let Some(shared) = output_management::configuration_of(&configuration) else {
                    // Not one of ours: it cannot be used either.
                    let shared = Arc::new(Mutex::new(Configuration::used()));
                    data_init.init(id, ConfigurationExtrasData(shared));
                    return;
                };
                let extras = data_init.init(id, ConfigurationExtrasData(shared.clone()));
                let mut configuration = shared.lock().expect("configuration");
                if configuration.extras.extended {
                    resource.post_error(manager::Error::AlreadyExtended, "it has extras already");
                } else if configuration.used {
                    extras.post_error(configuration::Error::AlreadyUsed, "it was applied or tested");
                } else {
                    configuration.extras.extended = true;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch2<ReikaDisplayHeadV1, Reika> for HeadExtrasData {
    fn request(
        &self,
        _state: &mut Reika,
        _client: &Client,
        _resource: &ReikaDisplayHeadV1,
        _request: head::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        // Only `destroy`.
    }

    fn destroyed(&self, state: &mut Reika, _client: ClientId, resource: &ReikaDisplayHeadV1) {
        state.display_extras.heads.retain(|h| h.resource != *resource);
    }
}

type Set = Result<(), (configuration::Error, &'static str)>;

impl Dispatch2<ReikaDisplayConfigurationV1, Reika> for ConfigurationExtrasData {
    fn request(
        &self,
        _state: &mut Reika,
        _client: &Client,
        resource: &ReikaDisplayConfigurationV1,
        request: configuration::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        use configuration::{Error, Request};
        // A new trial gets its object first, whatever follows.
        let request = match request {
            Request::Trial { id, seconds } => Some((data_init.init(id, TrialData), seconds)),
            Request::Destroy => return,
            other => {
                self.set(resource, other);
                None
            }
        };
        let Some((trial, seconds)) = request else { return };
        let mut configuration = self.0.lock().expect("configuration");
        let result: Set = if configuration.used {
            Err((Error::AlreadyUsed, "it was applied or tested"))
        } else if !TRIAL_SECONDS.contains(&seconds) {
            Err((Error::InvalidTime, "a trial lasts from 5 to 120 seconds"))
        } else if configuration.extras.trial.is_some() {
            Err((Error::AlreadySet, "it is a trial already"))
        } else {
            configuration.extras.trial = Some((trial, seconds));
            Ok(())
        };
        if let Err((error, message)) = result {
            resource.post_error(error, message);
        }
    }
}

impl ConfigurationExtrasData {
    fn set(&self, resource: &ReikaDisplayConfigurationV1, request: configuration::Request) {
        use configuration::{Error, Request};
        let mut configuration = self.0.lock().expect("configuration");
        if configuration.used {
            resource.post_error(Error::AlreadyUsed, "it was applied or tested");
            return;
        }
        let extras = &mut configuration.extras;
        let result: Set = match request {
            Request::SetPrimary { head } => {
                let id = output_management::head_id(&head).unwrap_or_default();
                match extras.primary.replace(id) {
                    None => Ok(()),
                    Some(_) => Err((Error::AlreadySet, "a primary screen was set before")),
                }
            }
            Request::SetVrrPolicy { head, policy } => {
                let id = output_management::head_id(&head).unwrap_or_default();
                let policy = match policy {
                    WEnum::Value(VrrPolicy::Off) => Ok(Vrr::Off),
                    WEnum::Value(VrrPolicy::On) => Ok(Vrr::On),
                    WEnum::Value(VrrPolicy::Fullscreen) => Ok(Vrr::Fullscreen),
                    _ => Err((Error::InvalidPolicy, "not a policy")),
                };
                policy.and_then(|policy| once(&mut extras.vrr, id, policy))
            }
            Request::SetBitDepth { head, bits } => {
                let id = output_management::head_id(&head).unwrap_or_default();
                match u8::try_from(bits)
                    .ok()
                    .filter(|b| crate::outputs::BIT_DEPTHS.contains(b))
                {
                    Some(bits) => once(&mut extras.bit_depth, id, bits),
                    None => Err((Error::InvalidBitDepth, "the bit depth is 8 or 10")),
                }
            }
            _ => Ok(()),
        };
        if let Err((error, message)) = result {
            resource.post_error(error, message);
        }
    }
}

/// Sets a head's value, once.
fn once<T>(values: &mut Vec<(u64, T)>, head: u64, value: T) -> Set {
    if values.iter().any(|(id, _)| *id == head) {
        return Err((configuration::Error::AlreadySet, "it was set before for the head"));
    }
    values.push((head, value));
    Ok(())
}

impl Dispatch2<ReikaDisplayTrialV1, Reika> for TrialData {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        resource: &ReikaDisplayTrialV1,
        request: trial::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        let trials = &state.display_extras.trials;
        let Some(id) = trials.iter().find(|(_, t)| t == resource).map(|(id, _)| *id) else {
            return;
        };
        match request {
            trial::Request::Keep => state.keep_trial(id),
            trial::Request::Revert => state.revert_trial(id, Revert::Requested),
            _ => {}
        }
    }
}
