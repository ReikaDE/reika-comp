// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A program that arranges monitors: a client of output management.

use reika_comp::privilege::{Group, Trust};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum, event_created_child, protocol::wl_output::Transform,
};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1,
    zwlr_output_configuration_v1::{self as config, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self as head, AdaptiveSyncState, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self as manager, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self as mode, ZwlrOutputModeV1},
};

use super::{ClientState, Fixture, TestClient};

#[derive(Debug, Clone)]
pub struct TestMode {
    pub handle: ZwlrOutputModeV1,
    pub size: (i32, i32),
    pub refresh: i32,
    pub preferred: bool,
    pub finished: bool,
}

#[derive(Debug, Clone)]
pub struct TestHead {
    pub handle: ZwlrOutputHeadV1,
    pub name: String,
    pub description: String,
    pub size_mm: Option<(i32, i32)>,
    /// Make, model, and serial number.
    pub id: [String; 3],
    pub enabled: bool,
    pub modes: Vec<TestMode>,
    pub current: Option<ZwlrOutputModeV1>,
    pub position: Option<(i32, i32)>,
    pub transform: Option<Transform>,
    pub scale: Option<f64>,
    pub vrr: Option<bool>,
    pub finished: bool,
    /// Events, by name.
    pub log: Vec<&'static str>,
}

impl TestHead {
    /// Size and refresh rate (mHz).
    pub fn mode(&self) -> Option<(i32, i32, i32)> {
        let current = self.current.as_ref()?;
        let mode = self.modes.iter().find(|m| m.handle == *current).expect("a mode");
        assert!(!mode.finished, "the current mode is there");
        Some((mode.size.0, mode.size.1, mode.refresh))
    }
}

#[derive(Debug, Default)]
pub struct DisplayEvents {
    pub heads: Vec<TestHead>,
    /// The serials of `done`.
    pub serials: Vec<u32>,
    pub finished: u32,
    /// The answers to each configuration.
    pub answers: Vec<Vec<&'static str>>,
}

/// What to ask of a head. Nothing: it stays as it is.
#[derive(Debug, Clone, Copy, Default)]
pub struct Ask {
    pub enabled: Option<bool>,
    /// An index into its modes.
    pub mode: Option<usize>,
    pub custom_mode: Option<(i32, i32, i32)>,
    pub position: Option<(i32, i32)>,
    pub scale: Option<f64>,
    pub transform: Option<Transform>,
    pub vrr: Option<bool>,
}

impl Fixture {
    pub fn display_client(&mut self) -> TestClient {
        let mut c = self.client_with(Trust::Direct(vec![Group::Outputs]));
        c.display_manager(4);
        self.roundtrip(&mut c);
        c
    }

    /// Asks for changes with the last serial, and waits for the answer.
    /// Heads that are not named stay as they are.
    pub fn ask(&mut self, c: &mut TestClient, test: bool, heads: &[(&str, Ask)]) -> &'static str {
        let serial = *c.state.displays.serials.last().unwrap();
        self.ask_with(c, serial, test, heads)
    }

    pub fn ask_with(
        &mut self,
        c: &mut TestClient,
        serial: u32,
        test: bool,
        heads: &[(&str, Ask)],
    ) -> &'static str {
        let (configuration, index) = c.configuration(serial);
        c.fill(&configuration, heads);
        if test {
            configuration.test();
        } else {
            configuration.apply();
        }
        self.roundtrip(c);
        configuration.destroy();
        self.roundtrip(c);
        let answers = &c.state.displays.answers[index];
        assert_eq!(answers.len(), 1, "one answer: {answers:?}");
        answers[0]
    }
}

impl TestClient {
    pub fn display_manager(&mut self, version: u32) -> ZwlrOutputManagerV1 {
        self.bind_global("zwlr_output_manager_v1", version, ())
    }

    /// The head with this name that is there.
    pub fn head(&self, name: &str) -> &TestHead {
        let heads = &self.state.displays.heads;
        let mut found = heads.iter().filter(|h| h.name == name && !h.finished);
        let head = found.next().unwrap_or_else(|| panic!("no {name}"));
        assert!(found.next().is_none(), "two of {name}");
        head
    }

    /// The names of the heads that are there.
    pub fn head_names(&self) -> Vec<String> {
        let heads = self.state.displays.heads.iter().filter(|h| !h.finished);
        heads.map(|h| h.name.clone()).collect()
    }

    pub fn configuration(&mut self, serial: u32) -> (ZwlrOutputConfigurationV1, usize) {
        let manager = self.state.display_manager.clone().expect("a manager");
        let index = self.state.displays.answers.len();
        self.state.displays.answers.push(Vec::new());
        (manager.create_configuration(serial, &self.qh, index), index)
    }

    pub fn fill(&self, configuration: &ZwlrOutputConfigurationV1, heads: &[(&str, Ask)]) {
        for (name, _) in heads {
            self.head(name);
        }
        for head in self.state.displays.heads.iter().filter(|h| !h.finished) {
            let ask = heads.iter().find(|(name, _)| *name == head.name);
            let ask = ask.map(|(_, ask)| *ask).unwrap_or_default();
            if !ask.enabled.unwrap_or(head.enabled) {
                configuration.disable_head(&head.handle);
                continue;
            }
            let set = configuration.enable_head(&head.handle, &self.qh, ());
            if let Some(i) = ask.mode {
                let modes: Vec<_> = head.modes.iter().filter(|m| !m.finished).collect();
                set.set_mode(&modes[i].handle);
            }
            if let Some((w, h, refresh)) = ask.custom_mode {
                set.set_custom_mode(w, h, refresh);
            }
            if let Some((x, y)) = ask.position {
                set.set_position(x, y);
            }
            if let Some(scale) = ask.scale {
                set.set_scale(scale);
            }
            if let Some(transform) = ask.transform {
                set.set_transform(transform);
            }
            match ask.vrr {
                Some(true) => set.set_adaptive_sync(AdaptiveSyncState::Enabled),
                Some(false) => set.set_adaptive_sync(AdaptiveSyncState::Disabled),
                None => {}
            }
        }
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputManagerV1,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.display_manager = Some(proxy.clone());
        match event {
            manager::Event::Head { head } => state.displays.heads.push(TestHead {
                handle: head,
                name: String::new(),
                description: String::new(),
                size_mm: None,
                id: Default::default(),
                enabled: false,
                modes: Vec::new(),
                current: None,
                position: None,
                transform: None,
                scale: None,
                vrr: None,
                finished: false,
                log: Vec::new(),
            }),
            manager::Event::Done { serial } => state.displays.serials.push(serial),
            manager::Event::Finished => state.displays.finished += 1,
            other => panic!("unexpected {other:?}"),
        }
    }

    event_created_child!(ClientState, ZwlrOutputManagerV1, [
        manager::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputHeadV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputHeadV1,
        event: head::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut heads = state.displays.heads.iter_mut();
        let h = heads.find(|h| h.handle == *proxy).expect("an announced head");
        assert!(!h.finished, "nothing after `finished`");
        h.log.push(match event {
            head::Event::Name { name } => {
                h.name = name;
                "name"
            }
            head::Event::Description { description } => {
                h.description = description;
                "description"
            }
            head::Event::PhysicalSize { width, height } => {
                h.size_mm = Some((width, height));
                "physical_size"
            }
            head::Event::Mode { mode } => {
                h.modes.push(TestMode {
                    handle: mode,
                    size: (0, 0),
                    refresh: 0,
                    preferred: false,
                    finished: false,
                });
                "mode"
            }
            head::Event::Enabled { enabled } => {
                h.enabled = enabled != 0;
                "enabled"
            }
            head::Event::CurrentMode { mode } => {
                h.current = Some(mode);
                "current_mode"
            }
            head::Event::Position { x, y } => {
                h.position = Some((x, y));
                "position"
            }
            head::Event::Transform { transform } => {
                h.transform = transform.into_result().ok();
                "transform"
            }
            head::Event::Scale { scale } => {
                h.scale = Some(scale);
                "scale"
            }
            head::Event::Finished => {
                h.finished = true;
                "finished"
            }
            head::Event::Make { make } => {
                h.id[0] = make;
                "make"
            }
            head::Event::Model { model } => {
                h.id[1] = model;
                "model"
            }
            head::Event::SerialNumber { serial_number } => {
                h.id[2] = serial_number;
                "serial_number"
            }
            head::Event::AdaptiveSync { state } => {
                h.vrr = Some(state == WEnum::Value(AdaptiveSyncState::Enabled));
                "adaptive_sync"
            }
            other => panic!("unexpected {other:?}"),
        });
    }

    event_created_child!(ClientState, ZwlrOutputHeadV1, [
        head::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputModeV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputModeV1,
        event: mode::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let modes = state.displays.heads.iter_mut().flat_map(|h| &mut h.modes);
        let mut modes = modes.filter(|m| m.handle.id() == proxy.id());
        let m = modes.next().expect("an announced mode");
        assert!(!m.finished, "nothing after `finished`");
        match event {
            mode::Event::Size { width, height } => m.size = (width, height),
            mode::Event::Refresh { refresh } => m.refresh = refresh,
            mode::Event::Preferred => m.preferred = true,
            mode::Event::Finished => m.finished = true,
            other => panic!("unexpected {other:?}"),
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, usize> for ClientState {
    fn event(
        state: &mut Self,
        _: &ZwlrOutputConfigurationV1,
        event: config::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.displays.answers[*index].push(match event {
            config::Event::Succeeded => "succeeded",
            config::Event::Failed => "failed",
            config::Event::Cancelled => "cancelled",
            other => panic!("unexpected {other:?}"),
        });
    }
}

wayland_client::delegate_noop!(ClientState: ignore ZwlrOutputConfigurationHeadV1);
