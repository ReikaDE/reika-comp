// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Protocol handlers.

mod activation;
mod compositor;
mod decoration;
mod input_method;
mod layer;
mod seat;
pub mod tearing;
pub mod workspace;
mod xdg_shell;

pub use decoration::kde_server_side;

use smithay::{
    backend::allocator::dmabuf::Dmabuf,
    wayland::{
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        fractional_scale::FractionalScaleHandler,
        output::OutputHandler,
    },
};

use crate::state::Reika;

impl OutputHandler for Reika {}

impl FractionalScaleHandler for Reika {
    /// A surface asks for its scale before it has a place: the output it
    /// will map on (under the pointer), so its first buffer is already right.
    fn new_fractional_scale(
        &mut self,
        surface: smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) {
        if let Some(output) = self.active_output() {
            let scale = output.current_scale();
            smithay::wayland::compositor::with_states(&surface, |states| {
                smithay::wayland::fractional_scale::with_fractional_scale(states, |fs| {
                    fs.set_preferred_scale(scale.fractional_scale())
                });
            });
        }
    }
}

impl smithay::wayland::pointer_constraints::PointerConstraintsHandler for Reika {}

// cursor-shape-v1 also covers tablet tools; tablets arrive with the KMS backend.
impl smithay::input::tablet::TabletSeatHandler for Reika {
    type ToolFocus = smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
}

impl DmabufHandler for Reika {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(&mut self, _global: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        if self.backend.import_dmabuf(&dmabuf) {
            let _ = notifier.successful::<Reika>();
        } else {
            notifier.failed();
        }
    }
}

smithay::delegate_dispatch2!(Reika);
