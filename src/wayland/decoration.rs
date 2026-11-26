// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Decoration negotiation, by the rules spike S7 verified:
//! - no decoration object: client-decorated;
//! - `server_side` or no preference: server-side (Reika prefers it, as KWin does);
//! - `client_side`: left alone;
//! - the frame is drawn only once a configure saying `server_side` is acknowledged
//!   (`ReikaWindow::has_frame`).
//!
//! GTK 3/4 use the KDE server-decoration protocol instead.

use std::sync::Mutex;

use smithay::{
    reexports::{
        wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode,
        wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration::{
            Mode as KdeMode, OrgKdeKwinServerDecoration,
        },
        wayland_server::{WEnum, protocol::wl_surface::WlSurface},
    },
    wayland::compositor::with_states,
    wayland::shell::{
        kde::decoration::{KdeDecorationHandler, KdeDecorationState},
        xdg::{ToplevelSurface, decoration::XdgDecorationHandler},
    },
};

use crate::state::Reika;

impl Reika {
    fn set_decoration_mode(&mut self, toplevel: &ToplevelSurface, mode: Mode) {
        toplevel.with_pending_state(|state| state.decoration_mode = Some(mode));
        // Before the initial configure the mode goes out with it.
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
        self.needs_redraw = true;
    }
}

impl XdgDecorationHandler for Reika {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        self.set_decoration_mode(&toplevel, Mode::ServerSide);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: Mode) {
        self.set_decoration_mode(&toplevel, mode);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.set_decoration_mode(&toplevel, Mode::ServerSide);
    }

    fn decoration_destroyed(&mut self, _toplevel: ToplevelSurface) {
        self.needs_redraw = true;
    }
}

impl KdeDecorationHandler for Reika {
    fn kde_decoration_state(&self) -> &KdeDecorationState {
        &self.kde_decoration_state
    }

    fn request_mode(
        &mut self,
        surface: &WlSurface,
        decoration: &OrgKdeKwinServerDecoration,
        mode: WEnum<KdeMode>,
    ) {
        let WEnum::Value(mode) = mode else { return };
        decoration.mode(mode);
        set_kde_mode(surface, Some(mode == KdeMode::Server));
        self.needs_redraw = true;
    }

    fn release(&mut self, _decoration: &OrgKdeKwinServerDecoration, surface: &WlSurface) {
        set_kde_mode(surface, None);
        self.needs_redraw = true;
    }
}

/// KDE decoration mode, kept on the surface: GTK may create the decoration
/// object before its xdg_toplevel.
#[derive(Default)]
struct KdeServerSide(Mutex<Option<bool>>);

fn set_kde_mode(surface: &WlSurface, server_side: Option<bool>) {
    with_states(surface, |states| {
        let data = states.data_map.get_or_insert_threadsafe(KdeServerSide::default);
        *data.0.lock().expect("kde mode") = server_side;
    });
}

/// `Some(true)` when the surface asked for server-side decorations through the KDE protocol.
pub fn kde_server_side(surface: &WlSurface) -> Option<bool> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<KdeServerSide>()
            .and_then(|d| *d.0.lock().expect("kde mode"))
    })
}
