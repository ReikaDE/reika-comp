// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A shell: a client of `reika_shell_v1`, on top of the wlr window list.

use reika_protocols::client::shell::{
    reika_shell_manager_v1::{self, ReikaShellManagerV1},
    reika_shell_snap_menu_v1::{self, ReikaShellSnapMenuV1},
    reika_shell_switcher_v1::{self, ReikaShellSwitcherV1},
    reika_shell_window_v1::{self, ReikaShellWindowV1},
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1;

use super::{ClientState, TestClient};

/// What the shell was told.
#[derive(Debug, Default)]
pub struct ShellEvents {
    /// `launcher` events: the output named.
    pub launcher: Vec<String>,
    /// `overview` events: the output named.
    pub overview: Vec<String>,
    /// `clipboard` events: the output named.
    pub clipboard: Vec<String>,
    /// `primary_output` events, in order.
    pub primary: Vec<String>,
    pub windows: Vec<Extras>,
    /// The window switcher's `window` events since its last `show`.
    pub listed: Vec<String>,
    /// Its states, in order; `None` when it hides.
    pub switcher: Vec<Option<Switch>>,
    /// The menu of snap layouts: each one shown, and `None` when it hides.
    pub snap_menu: Vec<Option<Menu>>,
}

/// A state of the window switcher: identifiers, most recently used first.
#[derive(Debug, Clone, PartialEq)]
pub struct Switch {
    pub serial: u32,
    pub output: String,
    pub windows: Vec<String>,
    pub selected: String,
}

/// A `show` event of the menu of snap layouts.
#[derive(Debug, Clone, PartialEq)]
pub struct Menu {
    pub serial: u32,
    pub by_key: bool,
    pub identifier: String,
    pub output: String,
    pub button: (i32, i32, i32, i32),
}

/// A `place` event.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub output: String,
    pub frame: (i32, i32, i32, i32),
    pub screen: (i32, i32),
}

/// One `reika_shell_window_v1`, with the latest of each event.
#[derive(Debug, Clone)]
pub struct Extras {
    pub window: ReikaShellWindowV1,
    pub handle: ZwlrForeignToplevelHandleV1,
    pub attention: Option<bool>,
    pub desktop: Option<u32>,
    pub icon: Option<String>,
    pub identifier: Option<String>,
    pub place: Option<Place>,
    pub log: Vec<String>,
}

impl TestClient {
    pub fn shell(&mut self) -> ReikaShellManagerV1 {
        self.bind_global("reika_shell_manager_v1", 7, ())
    }

    /// Asks for the extras of the window list's handle for `title`.
    pub fn shell_window(&mut self, shell: &ReikaShellManagerV1, title: &str) -> ReikaShellWindowV1 {
        let handle = self.wlr(title).handle.clone();
        let qh = self.queue.handle();
        let window = shell.get_window(&handle, &qh, ());
        self.state.shell.windows.push(Extras {
            window: window.clone(),
            handle,
            attention: None,
            desktop: None,
            icon: None,
            identifier: None,
            place: None,
            log: Vec::new(),
        });
        window
    }

    pub fn extras(&self, title: &str) -> &Extras {
        let handle = &self.wlr(title).handle;
        self.state
            .shell
            .windows
            .iter()
            .find(|e| e.handle == *handle && e.window.is_alive())
            .unwrap_or_else(|| panic!("no extras for {title:?}"))
    }
}

impl Dispatch<ReikaShellManagerV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ReikaShellManagerV1,
        event: reika_shell_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            reika_shell_manager_v1::Event::Launcher { output } => state.shell.launcher.push(output),
            reika_shell_manager_v1::Event::Overview { output } => state.shell.overview.push(output),
            reika_shell_manager_v1::Event::Clipboard { output } => state.shell.clipboard.push(output),
            reika_shell_manager_v1::Event::PrimaryOutput { output } => state.shell.primary.push(output),
            other => panic!("unexpected {other:?}"),
        }
    }
}

impl Dispatch<ReikaShellWindowV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        window: &ReikaShellWindowV1,
        event: reika_shell_window_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let extras = state
            .shell
            .windows
            .iter_mut()
            .find(|e| e.window == *window)
            .expect("a window object");
        extras.log.push(match event {
            reika_shell_window_v1::Event::Attention { asks } => {
                extras.attention = Some(asks == 1);
                format!("attention {asks}")
            }
            reika_shell_window_v1::Event::Desktop { number } => {
                extras.desktop = Some(number);
                format!("desktop {number}")
            }
            reika_shell_window_v1::Event::Icon { name } => {
                extras.icon = Some(name.clone());
                format!("icon {name}")
            }
            reika_shell_window_v1::Event::Identifier { identifier } => {
                extras.identifier = Some(identifier);
                "identifier".into()
            }
            reika_shell_window_v1::Event::Place {
                output,
                x,
                y,
                width,
                height,
                output_width,
                output_height,
            } => {
                extras.place = Some(Place {
                    output,
                    frame: (x, y, width, height),
                    screen: (output_width, output_height),
                });
                "place".into()
            }
            other => panic!("unexpected {other:?}"),
        });
    }
}

impl Dispatch<ReikaShellSwitcherV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ReikaShellSwitcherV1,
        event: reika_shell_switcher_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let shell = &mut state.shell;
        match event {
            reika_shell_switcher_v1::Event::Window { identifier } => shell.listed.push(identifier),
            reika_shell_switcher_v1::Event::Show {
                serial,
                output,
                selected,
            } => {
                let windows = std::mem::take(&mut shell.listed);
                shell.switcher.push(Some(Switch {
                    serial,
                    output,
                    windows,
                    selected,
                }));
            }
            reika_shell_switcher_v1::Event::Hide { .. } => shell.switcher.push(None),
            other => panic!("unexpected {other:?}"),
        }
    }
}

impl Dispatch<ReikaShellSnapMenuV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ReikaShellSnapMenuV1,
        event: reika_shell_snap_menu_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let menus = &mut state.shell.snap_menu;
        match event {
            reika_shell_snap_menu_v1::Event::Show {
                serial,
                source,
                identifier,
                output,
                x,
                y,
                width,
                height,
            } => {
                assert!(!matches!(menus.last(), Some(Some(_))), "one at a time");
                menus.push(Some(Menu {
                    serial,
                    by_key: source.into_result().expect("known") == reika_shell_snap_menu_v1::Source::Key,
                    identifier,
                    output,
                    button: (x, y, width, height),
                }));
            }
            reika_shell_snap_menu_v1::Event::Hide { serial } => {
                let open = menus.last().cloned().flatten().expect("one is open");
                assert_eq!(open.serial, serial);
                menus.push(None);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
