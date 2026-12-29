// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `reika_shell_v1` (from `reika-protocols`): what Reika's shell needs from
//! the compositor. The requests for the launcher, the overview, and the
//! clipboard's history (the actions `launcher`, `overview`, and
//! `clipboard`), the primary screen, and per window what the window lists leave out
//! (attention, desktop, icon), on top of the `wlr-foreign-toplevel` handles
//! (`window_list.rs` sends those with each handle's `done`). Version 2:
//! the shell moves windows to another desktop (a task button's menu).
//! Version 3: windows have their identifier (`wayland::preview`).
//! Version 4: a shell shows the window switcher (`shell::switcher`).
//! Version 5: the overview, and where windows are.
//! Version 6: a shell shows the menu of snap layouts (`shell::snap_menu`).
//! Version 7: the clipboard's history.
//!
//! Only clients with the `windows` privilege see it, as the window lists.

use reika_protocols::server::shell::{
    reika_shell_manager_v1::{self, ReikaShellManagerV1},
    reika_shell_snap_menu_v1::{self, ReikaShellSnapMenuV1},
    reika_shell_switcher_v1::{self, ReikaShellSwitcherV1},
    reika_shell_window_v1::{self, ReikaShellWindowV1},
};
use smithay::{
    reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource, backend::ClientId},
    wayland::{Dispatch2, GlobalDispatch2},
};

use crate::{
    privilege::{self, Group},
    shell::Part,
    state::Reika,
};

#[derive(Debug, Default)]
pub struct ShellState {
    managers: Vec<ReikaShellManagerV1>,
    /// The primary screen the shells were last told about.
    primary: String,
    /// Those that offer to show the window switcher; the last one does.
    switchers: Vec<ReikaShellSwitcherV1>,
    /// Those that offer to show the menu of snap layouts; the last one does.
    snap_menus: Vec<ReikaShellSnapMenuV1>,
    /// The serial of the last switch or menu.
    serial: u32,
}

pub struct ShellGlobal;

pub struct ManagerData;

pub struct WindowData;

pub struct SwitcherData;

pub struct SnapMenuData;

impl ShellState {
    pub fn new(dh: &DisplayHandle) -> ShellState {
        dh.create_global::<Reika, ReikaShellManagerV1, _>(7, ShellGlobal);
        ShellState::default()
    }

    /// Who shows the window switcher.
    pub fn switcher(&self) -> Option<ReikaShellSwitcherV1> {
        self.switchers.iter().rfind(|s| s.is_alive()).cloned()
    }

    /// Who shows the menu of snap layouts.
    pub fn snap_menu(&self) -> Option<ReikaShellSnapMenuV1> {
        self.snap_menus.iter().rfind(|s| s.is_alive()).cloned()
    }

    /// The serial for a new switch or menu.
    pub fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1);
        self.serial
    }
}

impl Reika {
    /// Whether a shell listens.
    pub fn has_shell(&self) -> bool {
        self.shell.managers.iter().any(|m| m.is_alive())
    }

    /// The `launcher` action: tells every shell, on the pointer's screen.
    /// Without a shell, `fallback` runs instead, if there is one.
    pub fn ask_for_launcher(&mut self, fallback: Option<&str>) {
        if self.has_shell() {
            let output = self.active_output().map(|o| o.name()).unwrap_or_default();
            tracing::debug!(output, "launcher");
            for manager in &self.shell.managers {
                manager.launcher(output.clone());
            }
        } else if let Some(command) = fallback {
            self.spawn_program(command);
        } else {
            tracing::info!("launcher: no shell, and no other launcher set");
        }
    }

    /// The `overview` action: tells every shell, on the pointer's screen.
    pub fn ask_for_overview(&mut self) {
        self.ask_shells("overview", 5, ReikaShellManagerV1::overview);
    }

    /// The `clipboard` action: the same for what was copied lately.
    pub fn ask_for_clipboard(&mut self) {
        self.ask_shells("clipboard", 7, ReikaShellManagerV1::clipboard);
    }

    /// Asks every shell that knows of it (`version`) to show something on the
    /// pointer's screen.
    fn ask_shells(&self, what: &str, version: u32, ask: impl Fn(&ReikaShellManagerV1, String)) {
        let output = self.active_output().map(|o| o.name()).unwrap_or_default();
        let managers = self.shell.managers.iter();
        let mut told = false;
        for manager in managers.filter(|m| m.is_alive() && m.version() >= version) {
            ask(manager, output.clone());
            told = true;
        }
        if told {
            tracing::debug!(output, "{what}");
        } else {
            tracing::info!("{what}: no shell that has it");
        }
    }

    /// The primary screen: the one `[[outputs]]` marks `primary`, else the
    /// one the layout in use marks (`reika_displays_v1`), else the leftmost
    /// (then topmost) one that is on. Empty when none is on.
    pub fn primary_output(&self) -> String {
        let outputs = self.outputs();
        let monitors = self.displays.monitors();
        let in_settings = monitors.iter().filter(|m| {
            let rules = crate::outputs::matching(monitors, m, &self.settings.outputs);
            rules.filter_map(|r| r.primary).last() == Some(true)
        });
        let resolved = self.displays.resolved();
        let in_layout = monitors
            .iter()
            .zip(resolved)
            .filter(|(_, r)| r.primary)
            .map(|(m, _)| m);
        for monitor in in_settings.chain(in_layout) {
            if outputs.iter().any(|o| o.name() == monitor.connector) {
                return monitor.connector.clone();
            }
        }
        let place = |o: &smithay::output::Output| {
            let p = o.current_location();
            (p.x, p.y)
        };
        outputs
            .iter()
            .min_by_key(|o| place(o))
            .map(|o| o.name())
            .unwrap_or_default()
    }

    /// The title bar's screens button shows while more than one screen is on.
    pub fn refresh_screens_buttons(&mut self) {
        let many = self.space.outputs().nth(1).is_some();
        for window in self.all_windows() {
            let mut data = window.data();
            if data.screens_button != many {
                data.screens_button = many;
                self.needs_redraw = true;
            }
        }
    }

    /// Tells the shells when the primary screen changes.
    pub fn refresh_shell(&mut self) {
        self.shell.managers.retain(|m| m.is_alive());
        if self.shell.managers.is_empty() {
            return;
        }
        let primary = self.primary_output();
        if primary != self.shell.primary {
            tracing::info!(output = primary, "primary screen");
            for manager in &self.shell.managers {
                manager.primary_output(primary.clone());
            }
            self.shell.primary = primary;
        }
    }
}

impl GlobalDispatch2<ReikaShellManagerV1, Reika> for ShellGlobal {
    fn bind(
        &self,
        state: &mut Reika,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ReikaShellManagerV1>,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        let manager = data_init.init(resource, ManagerData);
        let primary = state.primary_output();
        manager.primary_output(primary.clone());
        state.shell.primary = primary;
        state.shell.managers.push(manager);
    }

    fn can_view(&self, client: &Client) -> bool {
        privilege::has(client, Group::Windows)
    }
}

impl Dispatch2<ReikaShellManagerV1, Reika> for ManagerData {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        _resource: &ReikaShellManagerV1,
        request: reika_shell_manager_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        match request {
            reika_shell_manager_v1::Request::GetWindow { id, handle } => {
                let window = data_init.init(id, WindowData);
                state.add_window_extras(&handle, window);
            }
            reika_shell_manager_v1::Request::GetSwitcher { id } => {
                let switcher = data_init.init(id, SwitcherData);
                state.shell.switchers.push(switcher);
            }
            reika_shell_manager_v1::Request::GetSnapMenu { id } => {
                let menu = data_init.init(id, SnapMenuData);
                state.shell.snap_menus.push(menu);
            }
            reika_shell_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(&self, state: &mut Reika, _client: ClientId, resource: &ReikaShellManagerV1) {
        state.shell.managers.retain(|m| m != resource);
    }
}

impl Dispatch2<ReikaShellWindowV1, Reika> for WindowData {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        resource: &ReikaShellWindowV1,
        request: reika_shell_window_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        // Destroy needs nothing: the window list drops dead objects on its
        // next round.
        if let reika_shell_window_v1::Request::MoveToDesktop { number } = request {
            let Some(window) = state.window_of_extras(resource) else {
                return;
            };
            // Numbers count from 1; one with no desktop is ignored.
            let Some(index) = (number as usize)
                .checked_sub(1)
                .filter(|&i| i < state.desk_count())
            else {
                tracing::debug!(number, "move to desktop: no such desktop");
                return;
            };
            tracing::info!(desktop = number, "window moved to a desktop by the shell");
            state.move_to_desktop(&window, index);
        }
    }
}

impl Dispatch2<ReikaShellSwitcherV1, Reika> for SwitcherData {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        resource: &ReikaShellSwitcherV1,
        request: reika_shell_switcher_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        use reika_shell_switcher_v1::Request;
        match request {
            Request::Select { serial, identifier } => state.switch_select(resource, serial, &identifier),
            Request::Choose { serial, identifier } => state.switch_choose(resource, serial, &identifier),
            Request::Cancel { serial } => state.switch_dismiss(resource, serial),
            _ => {}
        }
    }

    fn destroyed(&self, state: &mut Reika, _client: ClientId, resource: &ReikaShellSwitcherV1) {
        state.shell.switchers.retain(|s| s != resource);
    }
}

impl Dispatch2<ReikaShellSnapMenuV1, Reika> for SnapMenuData {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        resource: &ReikaShellSnapMenuV1,
        request: reika_shell_snap_menu_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        use reika_shell_snap_menu_v1::Request;
        match request {
            Request::Choose {
                serial,
                left,
                top,
                right,
                bottom,
            } => match Part::new(left, top, right, bottom) {
                Some(zone) => state.snap_menu_choose(resource, serial, zone),
                None => resource.post_error(
                    reika_shell_snap_menu_v1::Error::InvalidZone,
                    "the zone is empty or not within the area",
                ),
            },
            Request::Cancel { serial } => state.snap_menu_cancel(resource, serial),
            _ => {}
        }
    }

    fn destroyed(&self, state: &mut Reika, _client: ClientId, resource: &ReikaShellSnapMenuV1) {
        state.shell.snap_menus.retain(|s| s != resource);
        state.forget_snap_menu(resource);
    }
}
