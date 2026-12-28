// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The menu of snap layouts: resting the pointer on a window's maximize
//! button opens it, and so does the `snap-menu` action for the focused
//! window. A shell that offers to shows it (`reika_shell_snap_menu_v1`).
//!
//! The compositor opens and closes it, and places the window. A click on the
//! button maximizes as ever, whether or not the menu is open: a shell that
//! hangs is in nobody's way.

use std::time::Duration;

use reika_protocols::server::shell::reika_shell_snap_menu_v1::{ReikaShellSnapMenuV1, Source};
use smithay::{
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_protocols::xdg::shell::server::xdg_toplevel::State,
        wayland_server::{Client, Resource},
    },
    utils::{IsAlive, Logical, Point, Rectangle},
    wayland::shell::wlr_layer::Layer,
};

use super::{FramePart, Hit, Part, ReikaWindow, Snap};
use crate::state::Reika;

/// How long the pointer rests on the button before the menu opens (design).
const REST: Duration = Duration::from_millis(350);
/// How long it may be away from the button and the menu: there is a gap
/// between them.
const AWAY: Duration = Duration::from_millis(300);

/// The pointer is on a window's maximize button.
#[derive(Debug)]
pub struct Rest {
    window: ReikaWindow,
    /// Names the timer that opens the menu; none once the menu was opened,
    /// or the button pressed. The pointer has to leave it first then.
    timer: Option<u32>,
}

/// The menu that is open.
#[derive(Debug)]
pub struct SnapMenu {
    window: ReikaWindow,
    /// Names this menu in the shell's requests.
    serial: u32,
    /// The shell that shows it.
    resource: ReikaShellSnapMenuV1,
    source: Source,
    /// The button, as the shell was told.
    button: (String, Rectangle<i32, Logical>),
    /// The pointer is neither on the button nor on the menu; names the
    /// timer that closes it.
    away: Option<u32>,
}

impl Reika {
    /// The pointer moved, and may have come to a maximize button, or left it
    /// or the menu.
    pub fn snap_menu_pointer(&mut self, pos: Point<f64, Logical>) {
        // A finger moves the pointer, too, but does not rest on anything;
        // nor does a pointer that drags something.
        let busy = self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) || self.touch_pointer.is_some();
        let on = match &self.frame_hover {
            Some((window, FramePart::Maximize)) => Some(window.clone()),
            _ => None,
        };
        if self.snap_rest.as_ref().map(|r| &r.window) != on.as_ref() {
            self.snap_rest = on.clone().map(|window| Rest { window, timer: None });
            // Back on the button from its own menu, that one stays.
            let open = self.snap_menu.as_ref().map(|m| &m.window);
            let new = on.is_some() && on.as_ref() != open;
            if new && !busy && self.shell.snap_menu().is_some() {
                let id = self.after(REST, |state, id| {
                    let rest = state.snap_rest.as_mut().filter(|r| r.timer == Some(id));
                    if let Some(rest) = rest {
                        rest.timer = None;
                        let window = rest.window.clone();
                        // It may have moved away under the pointer.
                        let pos = state.seat.get_pointer().expect("pointer").current_location();
                        let (_, part) = state.pointer_target(pos);
                        if part == Some((window.clone(), FramePart::Maximize)) {
                            state.open_snap_menu(&window, Source::Pointer);
                        }
                    }
                });
                if let Some(rest) = &mut self.snap_rest {
                    rest.timer = id;
                }
            }
        }

        let Some(menu) = &self.snap_menu else { return };
        if menu.source == Source::Key {
            return;
        }
        if on.as_ref() == Some(&menu.window) || self.on_overlay_of(pos, menu.resource.client()) {
            self.snap_menu.as_mut().expect("checked").away = None;
        } else if menu.away.is_none() {
            let id = self.after(AWAY, |state, id| {
                if state.snap_menu.as_ref().is_some_and(|m| m.away == Some(id)) {
                    state.close_snap_menu();
                }
            });
            self.snap_menu.as_mut().expect("checked").away = id;
        }
    }

    /// Runs something later, with the name it is given back here.
    fn after(&mut self, delay: Duration, then: impl Fn(&mut Reika, u32) + 'static) -> Option<u32> {
        let id = self.shell.next_serial();
        let due = move |_, _: &mut (), state: &mut Reika| {
            then(state, id);
            TimeoutAction::Drop
        };
        match self.loop_handle.insert_source(Timer::from_duration(delay), due) {
            Ok(_) => Some(id),
            Err(e) => {
                tracing::error!("the snap menu has no timer: {e}");
                None
            }
        }
    }

    /// Whether the topmost thing at a point is an overlay surface of a
    /// client's program. The shell's surfaces may be on another connection
    /// than its other objects.
    pub(super) fn on_overlay_of(&self, pos: Point<f64, Logical>, client: Option<Client>) -> bool {
        let program = |client: Option<Client>| Some(client?.get_credentials(&self.display_handle).ok()?.pid);
        match self.hit(pos) {
            Some(Hit::Layer { layer, .. }) if layer.layer() == Layer::Overlay => {
                let shell = program(client);
                shell.is_some() && program(layer.wl_surface().client()) == shell
            }
            _ => false,
        }
    }

    /// The `snap-menu` action: opens it for the focused window, or closes it.
    pub fn toggle_snap_menu(&mut self) {
        if self.snap_menu.is_some() {
            self.close_snap_menu();
        } else if self.shell.snap_menu().is_none() {
            tracing::info!("snap menu: no shell that has one");
        } else if let Some(window) = self.focused_window() {
            self.open_snap_menu(&window, Source::Key);
        }
    }

    /// Where the button of a window is on its screen, while it can have the
    /// menu.
    fn snap_button(&self, window: &ReikaWindow) -> Option<(String, Rectangle<i32, Logical>)> {
        let shown = window.alive() && self.space.elements().any(|w| w == window);
        if !shown || self.is_locked() || self.switcher.is_some() || window.pending_has(State::Fullscreen) {
            return None;
        }
        // Where the window goes, not where it is drawn while it slides there.
        let output = self.window_output(window)?;
        let screen = self.space.output_geometry(&output)?;
        let mut button = window.maximize_button();
        button.loc += self.window_location(window)? - screen.loc;
        Some((output.name(), button))
    }

    fn open_snap_menu(&mut self, window: &ReikaWindow, source: Source) {
        self.close_snap_menu();
        let Some(resource) = self.shell.snap_menu() else {
            return;
        };
        let (Some(button), Some(identifier)) = (self.snap_button(window), self.identifier_of(window)) else {
            return;
        };
        let serial = self.shell.next_serial();
        let (output, at) = button.clone();
        resource.show(
            serial, source, identifier, output, at.loc.x, at.loc.y, at.size.w, at.size.h,
        );
        tracing::debug!(?source, "snap menu");
        self.snap_menu = Some(SnapMenu {
            window: window.clone(),
            serial,
            resource,
            source,
            button,
            away: None,
        });
    }

    /// Closes it, if it is open.
    pub fn close_snap_menu(&mut self) {
        if let Some(menu) = self.snap_menu.take() {
            menu.resource.hide(menu.serial);
        }
    }

    /// A press beside the menu closes it, and goes on to what is there. A
    /// press on the button does what the button does, and nothing opens
    /// after it.
    pub fn snap_menu_press(&mut self, pos: Point<f64, Logical>) {
        if let Some(rest) = &mut self.snap_rest {
            rest.timer = None;
        }
        let beside = |m: &SnapMenu| !self.on_overlay_of(pos, m.resource.client());
        if self.snap_menu.as_ref().is_some_and(beside) {
            self.close_snap_menu();
        }
    }

    /// Closes it when its window goes away, or its button to another place.
    pub fn refresh_snap_menu(&mut self) {
        if self.snap_rest.as_ref().is_some_and(|r| !r.window.alive()) {
            self.snap_rest = None;
        }
        let Some(menu) = &self.snap_menu else { return };
        if self.snap_button(&menu.window).as_ref() != Some(&menu.button) {
            self.close_snap_menu();
        }
    }

    /// The shell does not show it anymore.
    pub fn forget_snap_menu(&mut self, resource: &ReikaShellSnapMenuV1) {
        if self.snap_menu.as_ref().is_some_and(|m| m.resource == *resource) {
            self.snap_menu = None;
        }
    }

    fn is_snap_menu(&self, resource: &ReikaShellSnapMenuV1, serial: u32) -> bool {
        let menu = self.snap_menu.as_ref();
        menu.is_some_and(|m| m.serial == serial && m.resource == *resource)
    }

    pub fn snap_menu_choose(&mut self, resource: &ReikaShellSnapMenuV1, serial: u32, zone: Part) {
        if !self.is_snap_menu(resource, serial) {
            return;
        }
        // It may have gone since the last look.
        self.refresh_snap_menu();
        let Some(window) = self.snap_menu.as_ref().map(|m| m.window.clone()) else {
            return;
        };
        self.close_snap_menu();
        self.forget_home(&window);
        self.activate(&window);
        if zone == Part::ALL {
            if !window.pending_has(State::Maximized) {
                self.maximize(&window);
            }
        } else {
            self.snap_window(&window, Snap::Part(zone), None);
        }
    }

    pub fn snap_menu_cancel(&mut self, resource: &ReikaShellSnapMenuV1, serial: u32) {
        if self.is_snap_menu(resource, serial) {
            self.close_snap_menu();
        }
    }
}
