// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Protocol handlers.

mod activation;
mod compositor;
mod decoration;
pub mod display_extras;
mod input_method;
mod layer;
pub mod output_management;
pub mod preview;
mod seat;
pub mod shell;
pub mod tearing;
pub mod toplevel_drag;
pub mod window_list;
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

use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

use crate::state::Reika;

impl OutputHandler for Reika {}

impl FractionalScaleHandler for Reika {
    /// A surface asks for its scale before it has a place: the output it
    /// will map on, so its first buffer is already right. A layer or lock
    /// surface names its output (and may ask after its role is set: the
    /// Avalonia fork does); a window maps under the pointer.
    fn new_fractional_scale(
        &mut self,
        surface: smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) {
        let output = self
            .layer_for_surface(&surface)
            .map(|(o, _)| o)
            .or_else(|| self.lock_surface_output(&surface))
            .or_else(|| self.active_output());
        if let Some(output) = output {
            let scale = output.current_scale();
            smithay::wayland::compositor::with_states(&surface, |states| {
                smithay::wayland::fractional_scale::with_fractional_scale(states, |fs| {
                    fs.set_preferred_scale(scale.fractional_scale())
                });
            });
        }
    }
}

// Icon names are read from the surface's state when the window lists
// refresh; pixels are not passed on yet.
impl smithay::wayland::xdg_toplevel_icon::XdgToplevelIconHandler for Reika {}

impl smithay::wayland::xdg_foreign::XdgForeignHandler for Reika {
    fn xdg_foreign_state(&mut self) -> &mut smithay::wayland::xdg_foreign::XdgForeignState {
        &mut self.xdg_foreign_state
    }
}

impl smithay::wayland::pointer_constraints::PointerConstraintsHandler for Reika {
    fn new_constraint(
        &mut self,
        _surface: &WlSurface,
        _pointer: &smithay::input::pointer::PointerHandle<Self>,
    ) {
        self.activate_pointer_constraint();
    }

    fn remove_constraint(
        &mut self,
        surface: &WlSurface,
        _pointer: &smithay::input::pointer::PointerHandle<Self>,
        removed: smithay::wayland::pointer_constraints::ConstraintRemove,
    ) {
        use smithay::wayland::pointer_constraints::{ConstraintRemove, PointerConstraint};
        if let ConstraintRemove::Destroyed(PointerConstraint::Locked(lock)) = removed
            && let Some(hint) = lock.cursor_position_hint()
        {
            self.pointer_lock_ended(surface, hint);
        }
    }
}

/// Programs that ask for every key (virtual machines, remote desktops) get
/// them while they have the keyboard: bindings are off for them, except
/// Ctrl+Alt+F1 to F12, so a console is always reachable.
impl smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitHandler for Reika {
    fn keyboard_shortcuts_inhibit_state(
        &mut self,
    ) -> &mut smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState {
        &mut self.shortcuts_inhibit_state
    }

    fn new_inhibitor(
        &mut self,
        inhibitor: smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitor,
    ) {
        inhibitor.activate();
    }
}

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
