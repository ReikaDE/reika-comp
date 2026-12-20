// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Turning outputs off and on (`wlr-output-power-management-v1`, for
//! clients with the `outputs` privilege).
//!
//! - **Off is not disabled:** an output that is off keeps its global, its
//!   place, its windows, and its lock surface. It only draws nothing.
//! - **Input from a person turns every output on** (`Reika::wake`). Without
//!   any output, it looks for monitors: with none connected, the kernel may
//!   put the graphics card to sleep, and then it does not notice one that
//!   is turned on. Looking wakes the card.
//! - **While any output is off, changes to the outputs wait:** hotplug and
//!   settings. Some monitors drop the connection when they are turned off,
//!   and come back asleep. Setting an output up shows a frame, so taking
//!   such a monitor away and setting it up again would wake it, turn it off,
//!   and make it drop the connection again. It would also take away the
//!   lock surface that the first key of a password goes to. Waking looks at
//!   the connections first, so only monitors that are there are turned on.
//! - **Shortly after waking, an output whose monitor drops out is held:** it
//!   stays, and shows nothing. Some monitors drop the connection as they
//!   wake, for about three seconds, in which the rest of the password would
//!   be lost. Held outputs draw nothing: the kernel tries for seconds to
//!   reach a monitor that is gone. An output is shown again when its monitor
//!   is back with the mode in use (right after it connects, a monitor may
//!   offer others), or taken away when that takes too long. Other changes
//!   wait meanwhile.
//! - **While another virtual terminal is shown,** changes wait, too: the
//!   display is not ours. The kernel is asked, because it takes the display
//!   away before we hear of it: without this, a monitor that dropped out
//!   during the switch was taken away, and the others were set up again
//!   without permission.

use std::time::{Duration, Instant};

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

/// How long after waking outputs are held.
const SETTLE: Duration = Duration::from_secs(8);

/// How often to look again whether an end of holding can take effect.
const RETRY: Duration = Duration::from_secs(1);

/// How often input looks for monitors while there is no output: it can take
/// the kernel a while.
const LOOK: Duration = Duration::from_secs(3);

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
    /// An output was turned on a moment ago: outputs are held.
    settling: bool,
    /// Counts the times outputs were turned on, for the timer.
    woken: u64,
    /// When input last looked for monitors.
    looked: Option<Instant>,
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
        if on && self.power.off.len() == 1 {
            // The last one: changes may have been waiting for it.
            self.wake();
            return self.is_on(output);
        }
        if !self.backend.set_power(output, on) {
            return false;
        }
        tracing::info!(output = output.name(), on, "output power");
        if on {
            self.power.off.retain(|o| o != output);
            self.needs_redraw = true;
            self.start_settling();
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
            self.look_for_monitors();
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
        self.start_settling();
    }

    /// Looks at the connections if there is no output, unless it just did.
    fn look_for_monitors(&mut self) {
        if self.space.outputs().next().is_some() || !self.backend.controls_display() {
            return;
        }
        if self.power.looked.is_some_and(|at| at.elapsed() < LOOK) {
            return;
        }
        tracing::info!("input without an output: looking for monitors");
        self.update_outputs();
        // Not counting the time that it took.
        self.power.looked = Some(Instant::now());
    }

    /// Holds outputs whose monitors drop out, for a while: after turning one
    /// on, also by a layout (it was asleep, too).
    pub fn start_settling(&mut self) {
        self.power.settling = true;
        self.power.woken += 1;
        let woken = self.power.woken;
        let timer = Timer::from_duration(self.options.settle.unwrap_or(SETTLE));
        let end = move |_, _: &mut (), state: &mut Reika| state.end_settling(woken);
        if let Err(e) = self.loop_handle.insert_source(timer, end) {
            tracing::warn!("monitors that drop out on waking are not held: {e}");
            self.power.settling = false;
        }
    }

    /// Takes away the outputs whose monitors did not come back.
    fn end_settling(&mut self, woken: u64) -> TimeoutAction {
        if woken != self.power.woken {
            // Turned on again since.
            return TimeoutAction::Drop;
        }
        if !self.power.off.is_empty() || !self.backend.controls_display() {
            return TimeoutAction::ToDuration(RETRY);
        }
        self.power.settling = false;
        for output in self.outputs() {
            if self.backend.is_held(&output) {
                tracing::info!(output = output.name(), "the monitor did not come back in time");
                match self.backend {
                    Backend::Kms(_) => kms::remove_held(self, &output),
                    Backend::Headless(_) => headless::release_held(self, &output),
                    _ => {}
                }
                self.power.changed = true;
            }
        }
        self.apply_output_changes();
        TimeoutAction::Drop
    }

    /// The connections or the settings of the outputs changed: applied as
    /// soon as that is possible (see the module's description).
    pub fn update_outputs(&mut self) {
        self.power.changed = true;
        if self.power.settling && self.backend.hold_outputs() {
            self.needs_redraw = true;
        }
        if self.outputs_can_change() {
            self.apply_output_changes();
        } else {
            tracing::info!(
                off = self.power.off.len(),
                held = self.backend.holds_any(),
                ours = self.backend.controls_display(),
                "changes to the outputs wait"
            );
        }
    }

    /// Whether outputs can be set up now (see the module's description).
    pub fn outputs_can_change(&self) -> bool {
        self.power.off.is_empty() && !self.backend.holds_any() && self.backend.controls_display()
    }

    fn apply_output_changes(&mut self) {
        if !self.power.changed || !self.backend.controls_display() {
            return;
        }
        self.power.changed = false;
        match self.backend {
            Backend::Kms(_) => self.power.changed = !kms::rescan(self),
            _ => self.configure_outputs(),
        }
    }

    /// Applies what waited, if that is possible now.
    pub fn apply_waiting_changes(&mut self) {
        if self.power.changed && self.outputs_can_change() {
            self.apply_output_changes();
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
        self.apply_waiting_changes();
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
