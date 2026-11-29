// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Clients of idle notify, idle inhibit, and output power management.

use reika_comp::privilege::{Group, Trust};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum,
    protocol::{wl_output::WlOutput, wl_surface::WlSurface},
};
use wayland_protocols::{
    ext::idle_notify::v1::client::{
        ext_idle_notification_v1::{self, ExtIdleNotificationV1},
        ext_idle_notifier_v1::ExtIdleNotifierV1,
    },
    wp::idle_inhibit::zv1::client::{
        zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
    },
};
use wayland_protocols_wlr::output_power_management::v1::client::{
    zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1,
    zwlr_output_power_v1::{self, Mode, ZwlrOutputPowerV1},
};

use super::{ClientState, Fixture, TestClient};

#[derive(Debug, Default)]
pub struct PowerEvents {
    /// `idled` (true) and `resumed` of each notification, by index.
    pub idle: Vec<Vec<bool>>,
    /// Modes of each power control, by index; `None` for `failed`.
    pub modes: Vec<Vec<Option<Mode>>>,
}

pub const ON: Option<Mode> = Some(Mode::On);
pub const OFF: Option<Mode> = Some(Mode::Off);

impl Fixture {
    /// A client that may control outputs, with a control for each.
    pub fn power_client(&mut self) -> (TestClient, Vec<ZwlrOutputPowerV1>) {
        let mut c = self.client_with(Trust::Direct(vec![Group::Outputs]));
        let outputs = c.state.outputs.clone();
        let controls = outputs.iter().map(|o| c.power_control(o)).collect();
        self.roundtrip(&mut c);
        (c, controls)
    }
}

impl TestClient {
    /// `input`: ignoring inhibitors (version 2).
    pub fn idle_notification(&mut self, timeout: u32, input: bool) -> ExtIdleNotificationV1 {
        let notifier: ExtIdleNotifierV1 = self.bind_global("ext_idle_notifier_v1", 2, ());
        let seat = self.state.seat.clone().unwrap();
        let index = self.state.power.idle.len();
        self.state.power.idle.push(Vec::new());
        if input {
            notifier.get_input_idle_notification(timeout, &seat, &self.qh, index)
        } else {
            notifier.get_idle_notification(timeout, &seat, &self.qh, index)
        }
    }

    pub fn inhibit_idle(&mut self, surface: &WlSurface) -> ZwpIdleInhibitorV1 {
        let manager: ZwpIdleInhibitManagerV1 = self.bind_global("zwp_idle_inhibit_manager_v1", 1, ());
        manager.create_inhibitor(surface, &self.qh, ())
    }

    pub fn power_control(&mut self, output: &WlOutput) -> ZwlrOutputPowerV1 {
        let manager: ZwlrOutputPowerManagerV1 = self.bind_global("zwlr_output_power_manager_v1", 1, ());
        let index = self.state.power.modes.len();
        self.state.power.modes.push(Vec::new());
        manager.get_output_power(output, &self.qh, index)
    }
}

wayland_client::delegate_noop!(ClientState: ignore ExtIdleNotifierV1);
wayland_client::delegate_noop!(ClientState: ignore ZwpIdleInhibitManagerV1);
wayland_client::delegate_noop!(ClientState: ignore ZwpIdleInhibitorV1);
wayland_client::delegate_noop!(ClientState: ignore ZwlrOutputPowerManagerV1);

impl Dispatch<ExtIdleNotificationV1, usize> for ClientState {
    fn event(
        state: &mut Self,
        _: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let idle = matches!(event, ext_idle_notification_v1::Event::Idled);
        state.power.idle[*index].push(idle);
    }
}

impl Dispatch<ZwlrOutputPowerV1, usize> for ClientState {
    fn event(
        state: &mut Self,
        _: &ZwlrOutputPowerV1,
        event: zwlr_output_power_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.power.modes[*index].push(match event {
            zwlr_output_power_v1::Event::Mode {
                mode: WEnum::Value(mode),
            } => Some(mode),
            zwlr_output_power_v1::Event::Failed => None,
            other => panic!("unexpected {other:?}"),
        });
    }
}
