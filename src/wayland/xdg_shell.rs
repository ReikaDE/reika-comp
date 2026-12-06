// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use smithay::{
    desktop::{PopupKind, find_popup_root_surface, get_popup_toplevel_coords},
    input::{Seat, pointer::GrabStartData},
    output::Output,
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            Resource,
            protocol::{wl_output::WlOutput, wl_seat, wl_surface::WlSurface},
        },
    },
    utils::{Rectangle, Serial},
    wayland::shell::xdg::{PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState},
};

use crate::{shell::ReikaWindow, state::Reika};

impl XdgShellHandler for Reika {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.unmapped.push(ReikaWindow::new(surface, &self.theme));
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if let Some(window) = self.find_window(surface.wl_surface()) {
            self.window_destroyed(&window);
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain_popup(&surface);
        if let Err(e) = self.popups.track_popup(PopupKind::Xdg(surface)) {
            tracing::warn!("popup not tracked: {e}");
        }
    }

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    /// xdg_popup.grab (GTK and Qt menus): keyboard and pointer go to the
    /// popup chain until a press outside it, which dismisses the chain. A
    /// grab that cannot be granted dismisses the popup, never leaves it open
    /// without one.
    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        use smithay::desktop::{PopupKeyboardGrab, PopupPointerGrab, PopupUngrabStrategy};
        let Some(seat) = Seat::<Reika>::from_resource(&seat) else {
            return;
        };
        if self.is_locked() {
            surface.send_popup_done();
            return;
        }
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };
        let Ok(mut grab) = self.popups.grab_popup(root.into(), kind, &seat, serial) else {
            return;
        };
        if let Some(keyboard) = seat.get_keyboard() {
            if keyboard.is_grabbed()
                && !(keyboard.has_grab(serial) || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = seat.get_pointer() {
            if pointer.is_grabbed()
                && !(pointer.has_grab(serial)
                    || pointer.has_grab(grab.previous_serial().unwrap_or_else(|| grab.serial())))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            pointer.set_grab(
                self,
                PopupPointerGrab::new(&grab),
                serial,
                smithay::input::pointer::Focus::Keep,
            );
        }
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let Some(window) = self.find_window(surface.wl_surface()) else {
            return;
        };
        let Some(start) = check_grab(&seat, surface.wl_surface(), serial)
            .or_else(|| self.take_touch_for_grab(surface.wl_surface(), serial))
        else {
            return;
        };
        self.start_move(&window, start, serial);
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: wl_seat::WlSeat,
        serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        let Some(window) = self.find_window(surface.wl_surface()) else {
            return;
        };
        let Some(start) = check_grab(&seat, surface.wl_surface(), serial)
            .or_else(|| self.take_touch_for_grab(surface.wl_surface(), serial))
        else {
            return;
        };
        self.start_resize(&window, edges, start, serial);
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        match self.find_window(surface.wl_surface()) {
            Some(window) if !self.unmapped.contains(&window) => {
                // Probably its own button. Some ask again after a change of
                // outputs, which is none.
                if !window.pending_has(xdg_toplevel::State::Maximized) {
                    self.forget_home(&window);
                }
                self.maximize(&window)
            }
            _ => {
                // Before mapping: remembered in the pending state, applied at map time.
                surface.with_pending_state(|s| s.states.set(xdg_toplevel::State::Maximized));
            }
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(window) = self.find_window(surface.wl_surface()) {
            if window.pending_has(xdg_toplevel::State::Maximized) {
                self.forget_home(&window);
            }
            self.unmaximize(&window);
        }
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, output: Option<WlOutput>) {
        let requested = output.as_ref().and_then(Output::from_resource);
        match self.find_window(surface.wl_surface()) {
            Some(window) if !self.unmapped.contains(&window) => self.fullscreen(&window, requested),
            _ => {
                // Before mapping: applied at map time (`map_window`), on the
                // output asked for.
                let size = requested
                    .or_else(|| self.active_output())
                    .and_then(|o| self.space.output_geometry(&o))
                    .map(|g| g.size);
                surface.with_pending_state(|s| {
                    s.states.set(xdg_toplevel::State::Fullscreen);
                    s.size = size;
                    s.fullscreen_output = output;
                });
                // Some programs wait for the answer before they draw.
                if surface.is_initial_configure_sent() {
                    surface.send_pending_configure();
                }
            }
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        if let Some(window) = self.find_window(surface.wl_surface()) {
            self.unfullscreen(&window);
        }
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if let Some(window) = self.find_window(surface.wl_surface())
            && !self.unmapped.contains(&window)
        {
            self.minimize(&window);
        }
    }

    /// Only the stacking changes (`refresh_dialogs`).
    fn parent_changed(&mut self, _surface: ToplevelSurface) {
        self.needs_redraw = true;
    }

    fn title_changed(&mut self, _surface: ToplevelSurface) {
        self.needs_redraw = true;
    }
}

/// The pointer grab a client's move or resize request refers to, if the
/// serial matches a press on that client's surface.
fn check_grab(seat: &wl_seat::WlSeat, surface: &WlSurface, serial: Serial) -> Option<GrabStartData<Reika>> {
    let seat = Seat::<Reika>::from_resource(seat)?;
    let pointer = seat.get_pointer()?;
    if !pointer.has_grab(serial) {
        return None;
    }
    let start = pointer.grab_start_data()?;
    let (focus, _) = start.focus.as_ref()?;
    if !focus.id().same_client_as(&surface.id()) {
        return None;
    }
    Some(start)
}

impl Reika {
    /// Keeps a popup on the output its window or layer surface is on. A
    /// layer surface's own popups come through the layer shell first; their
    /// popups (submenus) and repositions come here.
    fn unconstrain_popup(&self, popup: &PopupSurface) {
        let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(popup.clone())) else {
            return;
        };
        let Some(window) = self.find_window(&root) else {
            self.unconstrain_layer_popup(popup, &root);
            return;
        };
        let Some(loc) = self.space.element_location(&window) else {
            return;
        };
        let Some(output) = self.window_output(&window) else {
            return;
        };
        let Some(output_geo) = self.space.output_geometry(&output) else {
            return;
        };
        // Target in the popup parent's window-geometry coordinates.
        let client_origin = loc + window.frame_offset();
        let mut target: Rectangle<i32, _> = output_geo;
        target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        target.loc -= client_origin;
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}
