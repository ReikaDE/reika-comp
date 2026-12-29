// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Seat, clipboard, primary selection, and drag and drop.

use std::os::fd::OwnedFd;

use smithay::{
    input::{
        Seat, SeatHandler, SeatState,
        dnd::{DnDGrab, DndGrabHandler, DndTarget, GrabType, Source},
        pointer::{CursorImageStatus, Focus},
    },
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Logical, Point, Serial},
    wayland::selection::{
        SelectionHandler, SelectionSource, SelectionTarget,
        data_device::{
            DataDeviceHandler, DataDeviceState, WaylandDndGrabHandler,
            current_data_device_selection_userdata, set_data_device_focus,
        },
        ext_data_control::{DataControlHandler, DataControlState},
        primary_selection::{
            PrimarySelectionHandler, PrimarySelectionState, current_primary_selection_userdata,
            set_primary_focus,
        },
    },
};

use crate::state::Reika;

impl SeatHandler for Reika {
    type KeyboardFocus = crate::focus::KeyboardFocus;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Reika> {
        &mut self.seat_state
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
        self.needs_redraw = true;
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&crate::focus::KeyboardFocus>) {
        use smithay::wayland::seat::WaylandFocus;
        let dh = &self.display_handle;
        let surface = focused.and_then(|f| f.wl_surface()).map(|s| s.into_owned());
        let client = surface.as_ref().and_then(|s| dh.get_client(s.id()).ok());
        let focused = surface.as_ref();
        if self.is_locked() {
            self.clear_clipboard_focus();
            // No input method for the password.
            use smithay::wayland::text_input::TextInputSeat;
            seat.text_input().leave();
            seat.text_input().set_focus(None);
        } else {
            set_data_device_focus(dh, seat, client.clone());
            set_primary_focus(dh, seat, client);
        }
        self.dismiss_popups_on_focus(focused);
        self.check_pointer_constraint = true;
    }
}

impl SelectionHandler for Reika {
    /// Which of the X11 programs' selections it is (`Reika::x11_selections`).
    type SelectionUserData = u64;

    /// A Wayland program copied something: X11 programs may paste it.
    fn new_selection(&mut self, ty: SelectionTarget, source: Option<SelectionSource>, _seat: Seat<Self>) {
        if let Some(xwm) = &mut self.xwm
            && let Err(e) = xwm.new_selection(ty, source.map(|s| s.mime_types()))
        {
            tracing::warn!(?ty, "offering a selection to X11: {e}");
        }
    }

    /// A Wayland program pastes what an X11 one copied.
    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        seat: Seat<Self>,
        id: &u64,
    ) {
        // X11 sends what is selected now. With an old offer, a program
        // without the keyboard would get what was copied later.
        let current = match ty {
            SelectionTarget::Clipboard => current_data_device_selection_userdata(&seat).map(|id| *id),
            SelectionTarget::Primary => current_primary_selection_userdata(&seat).map(|id| *id),
        };
        if current != Some(*id) || self.is_locked() {
            tracing::debug!(?ty, "an old selection, or the session is locked; nothing is sent");
            return;
        }
        if let Some(xwm) = &mut self.xwm
            && let Err(e) = xwm.send_selection(ty, mime_type, fd)
        {
            tracing::warn!(?ty, "pasting from X11: {e}");
        }
    }
}

impl DataDeviceHandler for Reika {
    fn data_device_state(&mut self) -> &mut DataDeviceState {
        &mut self.data_device_state
    }
}

/// Programs of the `clipboard` group read and set the clipboard without the
/// keyboard (Reika's shell, for the clipboard's history).
impl DataControlHandler for Reika {
    fn data_control_state(&mut self) -> &mut DataControlState {
        &mut self.data_control_state
    }
}

impl PrimarySelectionHandler for Reika {
    fn primary_selection_state(&mut self) -> &mut PrimarySelectionState {
        &mut self.primary_selection_state
    }
}

impl DndGrabHandler for Reika {
    fn dropped(
        &mut self,
        _target: Option<DndTarget<'_, Self>>,
        _validated: bool,
        _seat: Seat<Self>,
        _location: Point<f64, Logical>,
    ) {
        self.end_toplevel_drag(true);
        self.dnd_icon = None;
        self.dnd_touch = None;
        self.needs_redraw = true;
    }

    fn cancelled(&mut self, _seat: Seat<Self>, _location: Point<f64, Logical>) {
        self.end_toplevel_drag(false);
        self.dnd_icon = None;
        self.dnd_touch = None;
        self.needs_redraw = true;
    }
}

impl WaylandDndGrabHandler for Reika {
    fn dnd_requested<S: Source>(
        &mut self,
        source: S,
        icon: Option<WlSurface>,
        seat: Seat<Self>,
        serial: Serial,
        type_: GrabType,
    ) {
        if self.is_locked() {
            source.cancel();
            return;
        }
        let at = match type_ {
            GrabType::Pointer => seat.get_pointer().map(|p| p.current_location()),
            GrabType::Touch => seat
                .get_touch()
                .and_then(|t| t.grab_start_data())
                .map(|start| *self.touch_points.get(&start.slot).unwrap_or(&start.location)),
        };
        match self.toplevel_drag_source(&source) {
            Some(source) => {
                let drag = source.drag();
                self.start_drag(source, icon, seat, serial, type_);
                self.begin_toplevel_drag(drag, at.unwrap_or_default());
            }
            None => self.start_drag(source, icon, seat, serial, type_),
        }
    }
}

impl Reika {
    fn start_drag<S: Source>(
        &mut self,
        source: S,
        icon: Option<WlSurface>,
        seat: Seat<Self>,
        serial: Serial,
        type_: GrabType,
    ) {
        match type_ {
            GrabType::Pointer => {
                let pointer = seat.get_pointer().expect("pointer");
                let Some(start) = pointer.grab_start_data() else {
                    source.cancel();
                    return;
                };
                self.dnd_icon = icon;
                let grab = DnDGrab::new_pointer(&self.display_handle, start, source, seat);
                pointer.set_grab(self, grab, serial, Focus::Keep);
            }
            GrabType::Touch => {
                let Some(touch) = seat.get_touch() else {
                    source.cancel();
                    return;
                };
                let Some(start) = touch.grab_start_data() else {
                    source.cancel();
                    return;
                };
                self.dnd_icon = icon;
                self.dnd_touch = Some(start.slot);
                let grab = DnDGrab::new_touch(&self.display_handle, start, source, seat);
                touch.set_grab(self, grab, serial);
            }
        }
    }
}
