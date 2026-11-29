// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Turning outputs off and on (`wlr-output-power-management-v1`, for
//! clients with the `outputs` privilege).
//!
//! - **Off is not disabled:** an output that is off keeps its global, its
//!   place, its windows, and its lock surface. It only draws nothing.
//! - **Input from a person turns every output on** (`Reika::wake`).
//! - **While any output is off, changes to the outputs wait:** hotplug and
//!   settings. Some monitors drop the connection when they are turned off,
//!   and come back asleep. Setting an output up shows a frame, so taking
//!   such a monitor away and setting it up again would wake it, turn it off,
//!   and make it drop the connection again. It would also take away the
//!   lock surface that the first key of a password goes to. Waking looks at
//!   the connections first, so only monitors that are there are turned on.

use std::time::Duration;

use smithay::{
    output::Output,
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_protocols_wlr::output_power_management::v1::server::{
            zwlr_output_power_manager_v1::{self as manager, ZwlrOutputPowerManagerV1},
            zwlr_output_power_v1::{self as control, Mode, ZwlrOutputPowerV1},
        },
        wayland_server::{Client, DataInit, DisplayHandle, New, Resource, WEnum, backend::ClientId},
    },
    wayland::{Dispatch2, GlobalDispatch2},
};

use crate::{
    backend::{Backend, headless, kms},
    privilege::{self, Group},
    render,
    state::Reika,
};

/// How often surfaces on an output that is off get frame callbacks:
/// programs that wait for their next frame would hang without.
const FRAMES: Duration = Duration::from_secs(1);

#[derive(Debug, Default)]
pub struct PowerState {
    off: Vec<Output>,
    /// The outputs' connections or settings changed while one was off.
    changed: bool,
    controls: Vec<(ZwlrOutputPowerV1, Output)>,
    /// The frame callback timer runs.
    frames: bool,
}

pub struct ManagerGlobal;

pub struct ManagerData;

pub struct ControlData;

impl PowerState {
    pub fn new(dh: &DisplayHandle) -> PowerState {
        dh.create_global::<Reika, ZwlrOutputPowerManagerV1, _>(1, ManagerGlobal);
        PowerState::default()
    }

    pub fn is_off(&self, output: &Output) -> bool {
        self.off.contains(output)
    }
}

impl Reika {
    pub fn is_on(&self, output: &Output) -> bool {
        !self.power.is_off(output)
    }

    /// Turns an output on or off. Whether it is so now.
    pub fn set_power(&mut self, output: &Output, on: bool) -> bool {
        if self.is_on(output) == on {
            return true;
        }
        if !self.backend.set_power(output, on) {
            return false;
        }
        tracing::info!(output = output.name(), on, "output power");
        if on {
            self.power.off.retain(|o| o != output);
            self.needs_redraw = true;
        } else {
            self.power.off.push(output.clone());
            self.start_slow_frames();
        }
        self.send_power(output);
        true
    }

    /// Tells every client about an output's power.
    fn send_power(&self, output: &Output) {
        let mode = self.power_mode(output);
        let controls = self.power.controls.iter().filter(|(_, o)| o == output);
        controls.for_each(|(control, _)| control.mode(mode));
    }

    fn power_mode(&self, output: &Output) -> Mode {
        if self.is_on(output) { Mode::On } else { Mode::Off }
    }

    /// Turns every output on.
    pub fn wake(&mut self) {
        if self.power.off.is_empty() {
            if self.backend.is_waking() {
                // Turning one on failed, or is not done: try (again).
                self.needs_redraw = true;
            }
            return;
        }
        let off = std::mem::take(&mut self.power.off);
        // First: an output may be gone.
        self.apply_output_changes();
        for output in off {
            if !self.space.outputs().any(|o| o == &output) {
                continue;
            }
            let on = self.backend.set_power(&output, true);
            tracing::info!(output = output.name(), on, "output woken");
            if !on {
                self.power.off.push(output);
                continue;
            }
            self.send_power(&output);
        }
        self.needs_redraw = true;
    }

    /// The connections or the settings of the outputs changed: applied now,
    /// or on waking while an output is off.
    pub fn update_outputs(&mut self) {
        self.power.changed = true;
        if self.power.off.is_empty() {
            self.apply_output_changes();
        } else {
            tracing::info!("an output is off; changes to the outputs wait until it is on");
        }
    }

    fn apply_output_changes(&mut self) {
        if !std::mem::take(&mut self.power.changed) {
            return;
        }
        match self.backend {
            Backend::Kms(_) => kms::rescan(self),
            Backend::Headless(_) => headless::reconfigure(self),
            _ => {}
        }
    }

    /// Runs after every round: outputs may have gone away.
    pub fn refresh_power(&mut self) {
        let outputs: Vec<Output> = self.outputs();
        let power = &mut self.power;
        power.off.retain(|o| outputs.contains(o));
        power.controls.retain(|(control, output)| {
            let keep = outputs.contains(output);
            if !keep {
                control.failed();
            }
            keep && control.is_alive()
        });
        if self.power.off.is_empty() {
            self.apply_output_changes();
        }
    }

    fn start_slow_frames(&mut self) {
        if self.power.frames {
            return;
        }
        let send = |_, _: &mut (), state: &mut Reika| {
            for output in &state.power.off {
                render::send_frames(state, output);
            }
            state.power.frames = !state.power.off.is_empty();
            match state.power.frames {
                true => TimeoutAction::ToDuration(FRAMES),
                false => TimeoutAction::Drop,
            }
        };
        match self.loop_handle.insert_source(Timer::from_duration(FRAMES), send) {
            Ok(_) => self.power.frames = true,
            Err(e) => tracing::warn!("no frame callbacks while outputs are off: {e}"),
        }
    }
}

impl GlobalDispatch2<ZwlrOutputPowerManagerV1, Reika> for ManagerGlobal {
    fn bind(
        &self,
        _state: &mut Reika,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrOutputPowerManagerV1>,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        data_init.init(resource, ManagerData);
    }

    fn can_view(&self, client: &Client) -> bool {
        privilege::has(client, Group::Outputs)
    }
}

impl Dispatch2<ZwlrOutputPowerManagerV1, Reika> for ManagerData {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        _resource: &ZwlrOutputPowerManagerV1,
        request: manager::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        if let manager::Request::GetOutputPower { id, output } = request {
            let control = data_init.init(id, ControlData);
            let output = Output::from_resource(&output);
            match output.filter(|o| state.space.outputs().any(|other| other == o)) {
                Some(output) => {
                    control.mode(state.power_mode(&output));
                    state.power.controls.push((control, output));
                }
                None => control.failed(),
            }
        }
    }
}

impl Dispatch2<ZwlrOutputPowerV1, Reika> for ControlData {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        resource: &ZwlrOutputPowerV1,
        request: control::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        let control::Request::SetMode { mode } = request else {
            return;
        };
        let WEnum::Value(mode) = mode else {
            resource.post_error(control::Error::InvalidMode, "no such power mode");
            return;
        };
        let controls = &state.power.controls;
        let Some((_, output)) = controls.iter().find(|(c, _)| c == resource) else {
            // Its output is gone.
            return;
        };
        let output = output.clone();
        if !state.set_power(&output, mode == Mode::On) {
            state.power.controls.retain(|(c, _)| c != resource);
            resource.failed();
        }
    }

    fn destroyed(&self, state: &mut Reika, _client: ClientId, resource: &ZwlrOutputPowerV1) {
        state.power.controls.retain(|(c, _)| c != resource);
    }
}
