// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Keyboard focus targets: a Wayland surface, or an X11 window.
//!
//! X11 windows need the window manager to set X input focus (or send
//! `WM_TAKE_FOCUS`) when they get the keyboard; Smithay's `X11Surface` does
//! that as a keyboard target, then forwards to Xwayland's surface. Pointer
//! and touch input go to Xwayland's surfaces directly.

use std::borrow::Cow;

use smithay::{
    backend::input::{InputTime, KeyState},
    desktop::PopupKind,
    input::{
        Seat,
        keyboard::{KeyboardTarget, KeysymHandle, ModifiersState},
    },
    reexports::wayland_server::{backend::ObjectId, protocol::wl_surface::WlSurface},
    utils::{IsAlive, Serial},
    wayland::seat::WaylandFocus,
    xwayland::X11Surface,
};

use crate::state::Reika;

// One focus value lives in the seat at a time; boxing the X11 variant would
// only add an allocation per focus change.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum KeyboardFocus {
    Surface(WlSurface),
    X11(X11Surface),
}

impl KeyboardFocus {
    /// The X11 window, if this is one.
    pub fn x11(&self) -> Option<&X11Surface> {
        match self {
            KeyboardFocus::X11(x) => Some(x),
            KeyboardFocus::Surface(_) => None,
        }
    }
}

impl From<WlSurface> for KeyboardFocus {
    fn from(surface: WlSurface) -> Self {
        KeyboardFocus::Surface(surface)
    }
}

impl From<PopupKind> for KeyboardFocus {
    fn from(popup: PopupKind) -> Self {
        KeyboardFocus::Surface(popup.wl_surface().clone())
    }
}

/// Popup grabs need a pointer focus from their root; roots of xdg popups are
/// always Wayland surfaces.
impl From<KeyboardFocus> for WlSurface {
    fn from(focus: KeyboardFocus) -> Self {
        match focus {
            KeyboardFocus::Surface(s) => s,
            KeyboardFocus::X11(x) => x.wl_surface().expect("X11 popup roots have a surface"),
        }
    }
}

impl IsAlive for KeyboardFocus {
    fn alive(&self) -> bool {
        match self {
            KeyboardFocus::Surface(s) => s.alive(),
            KeyboardFocus::X11(x) => x.alive(),
        }
    }
}

impl WaylandFocus for KeyboardFocus {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        match self {
            KeyboardFocus::Surface(s) => Some(Cow::Borrowed(s)),
            KeyboardFocus::X11(x) => x.wl_surface().map(Cow::Owned),
        }
    }

    fn same_client_as(&self, object_id: &ObjectId) -> bool {
        match self {
            KeyboardFocus::Surface(s) => s.same_client_as(object_id),
            KeyboardFocus::X11(x) => x.same_client_as(object_id),
        }
    }
}

macro_rules! each {
    ($self:ident, $t:ident => $e:expr) => {
        match $self {
            KeyboardFocus::Surface($t) => $e,
            KeyboardFocus::X11($t) => $e,
        }
    };
}

impl KeyboardTarget<Reika> for KeyboardFocus {
    fn enter(&self, seat: &Seat<Reika>, data: &mut Reika, keys: Vec<KeysymHandle<'_>>, serial: Serial) {
        each!(self, t => KeyboardTarget::enter(t, seat, data, keys, serial))
    }

    fn leave(&self, seat: &Seat<Reika>, data: &mut Reika, serial: Serial) {
        each!(self, t => KeyboardTarget::leave(t, seat, data, serial))
    }

    fn key(
        &self,
        seat: &Seat<Reika>,
        data: &mut Reika,
        key: KeysymHandle<'_>,
        state: KeyState,
        serial: Serial,
        time: InputTime,
    ) {
        each!(self, t => KeyboardTarget::key(t, seat, data, key, state, serial, time))
    }

    fn key_repeat(
        &self,
        seat: &Seat<Reika>,
        data: &mut Reika,
        key: KeysymHandle<'_>,
        serial: Serial,
        time: InputTime,
    ) {
        each!(self, t => KeyboardTarget::key_repeat(t, seat, data, key, serial, time))
    }

    fn modifiers(&self, seat: &Seat<Reika>, data: &mut Reika, modifiers: ModifiersState, serial: Serial) {
        each!(self, t => KeyboardTarget::modifiers(t, seat, data, modifiers, serial))
    }
}
