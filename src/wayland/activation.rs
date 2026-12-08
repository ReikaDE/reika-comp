// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! xdg-activation: focus passed between programs (a launcher starting a
//! program, a link opening a browser window).
//!
//! A token is valid when it was made with the serial of the user's latest
//! keyboard enter, pointer enter, or button press on this seat, and it is
//! used within 10 seconds. A valid request activates the window (restoring it
//! if minimized); any other request only marks the window as wanting
//! attention, so programs cannot steal focus. Every token is kept, valid or
//! not: a program asking for attention (a terminal's bell) makes one with no
//! serial, and a token that is not kept never reaches `request_activation`.

use std::time::Duration;

use smithay::{
    input::Seat,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    wayland::xdg_activation::{
        XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
    },
};

use crate::state::Reika;

const TOKEN_LIFETIME: Duration = Duration::from_secs(10);

/// How long a token is kept: long past its lifetime, so that a late request
/// still marks the window, but not forever (a bell makes one each time).
const TOKEN_KEPT: Duration = Duration::from_secs(600);

/// Marks a token made with a recent serial of the user's input.
struct ValidToken;

impl XdgActivationHandler for Reika {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        self.xdg_activation_state
            .retain_tokens(|_, d| d.timestamp.elapsed() < TOKEN_KEPT);
        let valid = data.serial.as_ref().is_some_and(|(serial, seat)| {
            if Seat::<Reika>::from_resource(seat).as_ref() != Some(&self.seat) {
                return false;
            }
            let keyboard = self.seat.get_keyboard().and_then(|k| k.last_enter());
            let pointer = self.seat.get_pointer().and_then(|p| p.last_enter());
            [keyboard, pointer, self.last_button_serial]
                .into_iter()
                .flatten()
                .any(|last| serial.is_no_older_than(&last))
        });
        if valid {
            data.user_data.insert_if_missing(|| ValidToken);
        }
        tracing::debug!(valid, app_id = data.app_id.as_deref(), "activation token");
        true
    }

    fn request_activation(
        &mut self,
        _token: XdgActivationToken,
        data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        let Some(window) = self.find_window(&surface) else {
            return;
        };
        let valid = data.user_data.get::<ValidToken>().is_some();
        if !valid {
            if self.focused_window().as_ref() != Some(&window) {
                tracing::info!(
                    title = window.title(),
                    "activation without a user's input; marked urgent"
                );
                window.data().urgent = true;
                self.needs_redraw = true;
            }
        } else if !self.may_take_focus(&window) {
            tracing::info!("not activated over a question while logging out; marked urgent");
            window.data().urgent = true;
        } else if data.timestamp.elapsed() < TOKEN_LIFETIME {
            if self.is_locked() {
                tracing::info!(
                    title = window.title(),
                    "not activated while locked; marked urgent"
                );
            } else {
                tracing::info!(title = window.title(), "activation granted");
            }
            window.data().urgent = false;
            self.activate(&window);
        } else {
            tracing::info!(title = window.title(), "activation token expired; marked urgent");
            window.data().urgent = true;
        }
    }
}
