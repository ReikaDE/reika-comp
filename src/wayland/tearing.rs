// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `wp_tearing_control_v1`: a surface may say it prefers its frames shown
//! at once, tearing, over waiting for the vertical blank (games). The hint
//! is double-buffered: it takes effect on the surface's next commit. The KMS
//! backend acts on it for a fullscreen window on top of an output.

use std::sync::Mutex;

use smithay::{
    reexports::{
        wayland_protocols::wp::tearing_control::v1::server::{
            wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
            wp_tearing_control_v1::{self, PresentationHint, WpTearingControlV1},
        },
        wayland_server::{
            Client, DataInit, DisplayHandle, New, Resource, Weak, protocol::wl_surface::WlSurface,
        },
    },
    wayland::{
        Dispatch2, GlobalDispatch2,
        compositor::{SurfaceData, with_states},
    },
};

use crate::state::Reika;

/// The hint a surface asked for, and the one it has committed.
#[derive(Debug, Default)]
struct Hint {
    /// A tearing-control object exists for the surface.
    attached: bool,
    pending: bool,
    current: bool,
}

pub struct TearingGlobal;
pub struct ManagerData;
pub struct ControlData(Weak<WlSurface>);

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<Reika, WpTearingControlManagerV1, _>(1, TearingGlobal);
}

fn with_hint<T>(states: &SurfaceData, f: impl FnOnce(&mut Hint) -> T) -> T {
    let hint = states
        .data_map
        .get_or_insert_threadsafe(|| Mutex::new(Hint::default()));
    f(&mut hint.lock().expect("tearing hint"))
}

/// Applies a surface's pending hint (call on every commit).
pub fn commit(surface: &WlSurface) {
    with_states(surface, |states| {
        with_hint(states, |h| h.current = h.pending);
    });
}

/// Whether a surface has committed the `async` hint.
pub fn wants_tearing(surface: &WlSurface) -> bool {
    with_states(surface, |states| with_hint(states, |h| h.current))
}

impl GlobalDispatch2<WpTearingControlManagerV1, Reika> for TearingGlobal {
    fn bind(
        &self,
        _state: &mut Reika,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpTearingControlManagerV1>,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        data_init.init(resource, ManagerData);
    }
}

impl Dispatch2<WpTearingControlManagerV1, Reika> for ManagerData {
    fn request(
        &self,
        _state: &mut Reika,
        _client: &Client,
        resource: &WpTearingControlManagerV1,
        request: wp_tearing_control_manager_v1::Request,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        if let wp_tearing_control_manager_v1::Request::GetTearingControl { id, surface } = request {
            let exists = with_states(&surface, |states| {
                with_hint(states, |h| std::mem::replace(&mut h.attached, true))
            });
            if exists {
                resource.post_error(
                    wp_tearing_control_manager_v1::Error::TearingControlExists,
                    "the surface already has a tearing control object",
                );
                return;
            }
            data_init.init(id, ControlData(surface.downgrade()));
        }
    }
}

impl Dispatch2<WpTearingControlV1, Reika> for ControlData {
    fn request(
        &self,
        _state: &mut Reika,
        _client: &Client,
        _resource: &WpTearingControlV1,
        request: wp_tearing_control_v1::Request,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        let Ok(surface) = self.0.upgrade() else { return };
        if let wp_tearing_control_v1::Request::SetPresentationHint { hint } = request {
            let tearing = matches!(hint.into_result(), Ok(PresentationHint::Async));
            with_states(&surface, |states| with_hint(states, |h| h.pending = tearing));
        }
    }

    /// Destroying the object goes back to waiting for the vertical blank,
    /// from the next commit.
    fn destroyed(
        &self,
        _state: &mut Reika,
        _client: smithay::reexports::wayland_server::backend::ClientId,
        _resource: &WpTearingControlV1,
    ) {
        if let Ok(surface) = self.0.upgrade() {
            with_states(&surface, |states| {
                with_hint(states, |h| {
                    h.attached = false;
                    h.pending = false;
                })
            });
        }
    }
}
