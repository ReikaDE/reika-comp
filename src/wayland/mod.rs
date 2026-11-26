// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Protocol handlers.

mod compositor;
mod decoration;
mod seat;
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

impl FractionalScaleHandler for Reika {}

impl smithay::wayland::pointer_constraints::PointerConstraintsHandler for Reika {}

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
