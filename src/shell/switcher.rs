// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The window switcher (Alt+Tab): steps through every window in
//! most-recently-used order, across all desktops, or only through those of
//! the app the switch started from. The binding's modifiers end it when
//! they are let go; the order changes only then.
//!
//! - **The compositor decides, the shell shows.** A shell that offers to
//!   (`reika_shell_switcher_v1`) is told the state after `SHOW_DELAY`, so a
//!   quick switch involves nobody else, and one that hangs delays nothing.
//!   Meanwhile no window has the keyboard: the one that had it would take
//!   Alt, pressed and let go, for a request for its menu.
//! - **Without a shell,** the windows are raised and focused as the
//!   switcher passes them. Minimized windows, and those on other desktops,
//!   come when it ends.

use std::time::Duration;

use reika_protocols::server::shell::reika_shell_switcher_v1::ReikaShellSwitcherV1;
use smithay::{
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_server::{Client, Resource},
    },
    utils::{IsAlive, Logical, Point, SERIAL_COUNTER},
    wayland::shell::wlr_layer::Layer,
};

use super::{Hit, ReikaWindow};
use crate::{config::Mods, state::Reika};

/// How long the keys are held before the shell shows the switcher.
const SHOW_DELAY: Duration = Duration::from_millis(100);

/// A switch that is going on.
#[derive(Debug)]
pub struct Switcher {
    /// The modifiers of the binding that started it.
    mods: Mods,
    /// The app it started from, and whether only its windows count.
    app: Option<String>,
    same_app: bool,
    selected: ReikaWindow,
    /// Where the selected window was in the list, for when it goes away.
    position: usize,
    /// The window that had the keyboard.
    before: Option<ReikaWindow>,
    /// Names this switch in the shell's requests.
    serial: u32,
    /// The shell that shows it.
    resource: Option<ReikaShellSwitcherV1>,
    /// The keys were held long enough.
    due: bool,
    output: String,
    /// What the shell was told last.
    told: Option<(Vec<String>, String)>,
}

impl Switcher {
    /// Whether none of its modifiers are held anymore.
    pub fn is_over(&self, held: Mods) -> bool {
        let m = self.mods;
        !(m.ctrl && held.ctrl || m.alt && held.alt || m.meta && held.meta)
    }

    /// Whether the shell shows it.
    pub fn is_shown(&self) -> bool {
        self.told.is_some()
    }
}

impl Reika {
    /// The windows a switch goes through.
    fn switch_list(&self, same_app: bool, app: Option<&String>) -> Vec<ReikaWindow> {
        let minimized = self.settings.switcher.minimized;
        let windows = self.focus_order.iter().filter(|w| {
            w.alive()
                && (minimized || !self.minimized.contains(w))
                && (!same_app || app.is_none_or(|a| &w.app_id() == a))
        });
        windows.cloned().collect()
    }

    /// The switcher's bindings. `held` are the modifiers they were pressed with.
    pub fn switch_step(&mut self, backward: bool, same_app: bool, held: Mods) {
        let app = match &self.switcher {
            Some(s) => s.app.clone(),
            None => self.focus_order.first().map(|w| w.app_id()),
        };
        let list = self.switch_list(same_app, app.as_ref());
        let Some(first) = list.first() else { return };
        let current = self.switcher.as_ref().map_or(first, |s| &s.selected);
        let at = list.iter().position(|w| w == current).unwrap_or(0);
        let next = if backward { at + list.len() - 1 } else { at + 1 } % list.len();
        let selected = list[next].clone();
        match &mut self.switcher {
            Some(s) => {
                s.same_app = same_app;
                s.selected = selected.clone();
                s.position = next;
            }
            None => self.start_switch(Switcher {
                mods: held,
                app,
                same_app,
                selected: selected.clone(),
                position: next,
                before: self.focused_window(),
                serial: 0,
                resource: self.shell.switcher(),
                due: false,
                output: self.active_output().map(|o| o.name()).unwrap_or_default(),
                told: None,
            }),
        }
        let shown_by_shell = self.switcher.as_ref().is_some_and(|s| s.resource.is_some());
        // Minimized windows and those on other desktops come back when the switch ends.
        if !shown_by_shell && self.space.elements().any(|w| w == &selected) {
            self.raise(&selected);
            self.focus_window(Some(&selected), SERIAL_COUNTER.next_serial());
        }
    }

    fn start_switch(&mut self, mut switcher: Switcher) {
        let serial = self.shell.next_switch();
        switcher.serial = serial;
        let shown_by_shell = switcher.resource.is_some();
        self.switcher = Some(switcher);
        if !shown_by_shell {
            return;
        }
        if let Some(window) = self.switcher.as_ref().and_then(|s| s.before.clone()) {
            super::dismiss_popups(&window);
        }
        self.dismiss_popups_on_focus(None);
        // The windows keep their looks: the one before stays active.
        let keyboard = self.seat.get_keyboard().expect("keyboard");
        keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
        let due = move |_, _: &mut (), state: &mut Reika| {
            if let Some(s) = state.switcher.as_mut().filter(|s| s.serial == serial) {
                s.due = true;
            }
            TimeoutAction::Drop
        };
        if let Err(e) = self
            .loop_handle
            .insert_source(Timer::from_duration(SHOW_DELAY), due)
        {
            tracing::error!("the window switcher does not show: no timer: {e}");
        }
    }

    /// The keyboard stays with nobody while the shell shows a switch.
    pub fn switch_holds_keyboard(&self) -> bool {
        self.switcher.as_ref().is_some_and(|s| s.resource.is_some())
    }

    /// Goes on without a window that went away. False when none is left.
    fn settle_switch(&mut self) -> bool {
        let Some(s) = &self.switcher else { return false };
        let list = self.switch_list(s.same_app, s.app.as_ref());
        let s = self.switcher.as_mut().expect("checked");
        match list.iter().position(|w| *w == s.selected) {
            Some(at) => s.position = at,
            None => {
                let Some(last) = list.len().checked_sub(1) else {
                    return false;
                };
                s.position = s.position.min(last);
                s.selected = list[s.position].clone();
            }
        }
        true
    }

    /// The keys were let go: switches to the selected window.
    pub fn finish_switch(&mut self) {
        if !self.settle_switch() {
            return self.cancel_switch();
        }
        if let Some(switcher) = self.drop_switch() {
            self.activate(&switcher.selected);
        }
    }

    /// Ends the switcher; the window that had the keyboard gets it back.
    pub fn cancel_switch(&mut self) {
        let Some(switcher) = self.drop_switch() else {
            return;
        };
        let before = switcher.before.filter(|w| self.space.elements().any(|m| m == w));
        match before {
            Some(window) => {
                if switcher.resource.is_none() {
                    self.raise(&window);
                }
                self.focus_window(Some(&window), SERIAL_COUNTER.next_serial());
            }
            None => self.focus_next(),
        }
    }

    /// A press beside the shown switcher ends it, and goes on to what is
    /// there. The shell's surface may be on another connection of its
    /// program than the switcher.
    pub fn cancel_switch_outside(&mut self, pos: Point<f64, Logical>) {
        let Some(switcher) = self.switcher.as_ref().filter(|s| s.is_shown()) else {
            return;
        };
        let program = |client: Option<Client>| Some(client?.get_credentials(&self.display_handle).ok()?.pid);
        let shell = program(switcher.resource.as_ref().and_then(|r| r.client()));
        let on_it = match self.hit(pos) {
            Some(Hit::Layer { layer, .. }) => {
                layer.layer() == Layer::Overlay
                    && shell.is_some()
                    && program(layer.wl_surface().client()) == shell
            }
            _ => false,
        };
        if !on_it {
            self.cancel_switch();
        }
    }

    /// Forgets the switch, and says so to the shell; the focus stays.
    pub fn drop_switch(&mut self) -> Option<Switcher> {
        let switcher = self.switcher.take()?;
        if switcher.is_shown()
            && let Some(resource) = &switcher.resource
        {
            resource.hide(switcher.serial);
        }
        Some(switcher)
    }

    /// Tells the shell what changed. Runs after the window lists, which
    /// make the identifiers.
    pub fn refresh_switcher(&mut self) {
        if self.switcher.is_none() {
            return;
        }
        if !self.settle_switch() {
            return self.cancel_switch();
        }
        let s = self.switcher.as_ref().expect("checked");
        let Some(resource) = s.resource.clone().filter(|r| s.due && r.is_alive()) else {
            return;
        };
        let list = self.switch_list(s.same_app, s.app.as_ref());
        let windows: Vec<String> = list.iter().filter_map(|w| self.identifier_of(w)).collect();
        let selected = self.identifier_of(&s.selected).unwrap_or_default();
        let state = (windows, selected);
        let s = self.switcher.as_mut().expect("checked");
        if s.told.as_ref() == Some(&state) {
            return;
        }
        for window in &state.0 {
            resource.window(window.clone());
        }
        resource.show(s.serial, s.output.clone(), state.1.clone());
        s.told = Some(state);
    }

    /// The window that a request of the shell means, if its switcher is
    /// still the one that shows.
    fn switch_request(
        &self,
        resource: &ReikaShellSwitcherV1,
        serial: u32,
        identifier: &str,
    ) -> Option<ReikaWindow> {
        let s = self.switcher.as_ref()?;
        if s.serial != serial || !s.is_shown() || s.resource.as_ref() != Some(resource) {
            return None;
        }
        let window = self.window_named(identifier)?;
        self.switch_list(s.same_app, s.app.as_ref())
            .contains(&window)
            .then_some(window)
    }

    pub fn switch_select(&mut self, resource: &ReikaShellSwitcherV1, serial: u32, identifier: &str) {
        if let Some(window) = self.switch_request(resource, serial, identifier)
            && let Some(s) = &mut self.switcher
        {
            s.selected = window;
        }
    }

    pub fn switch_choose(&mut self, resource: &ReikaShellSwitcherV1, serial: u32, identifier: &str) {
        if self.switch_request(resource, serial, identifier).is_some() {
            self.switch_select(resource, serial, identifier);
            self.finish_switch();
        }
    }

    pub fn switch_dismiss(&mut self, resource: &ReikaShellSwitcherV1, serial: u32) {
        let shows =
            |s: &Switcher| s.serial == serial && s.is_shown() && s.resource.as_ref() == Some(resource);
        if self.switcher.as_ref().is_some_and(shows) {
            self.cancel_switch();
        }
    }
}
