// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Idle notifications (`ext-idle-notify-v1`) and what holds them back
//! (`idle-inhibit-unstable-v1`).
//!
//! - **Activity** is input from a person. Virtual keyboards do not count.
//!   It is reported once a round: Smithay restarts every timer each time,
//!   and a gaming mouse sends thousands of events a second.
//! - **An inhibitor counts only while its surface can be seen,** and never
//!   while the session is locked.

use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    desktop::{find_popup_root_surface, layer_map_for_output},
    reexports::{
        calloop::LoopHandle,
        wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    },
    utils::IsAlive,
    wayland::{
        compositor::get_parent,
        idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState},
        idle_notify::{IdleNotifierHandler, IdleNotifierState},
        shell::wlr_layer::Layer,
    },
};

use crate::state::Reika;

pub struct IdleState {
    notifier: IdleNotifierState<Reika>,
    /// One entry per inhibitor: a surface may have several.
    pub inhibitors: Vec<WlSurface>,
    /// There was activity since the last round.
    active: bool,
    /// Times activity was reported.
    pub reports: u64,
}

impl IdleState {
    pub fn new(dh: &DisplayHandle, loop_handle: LoopHandle<'static, Reika>) -> IdleState {
        IdleInhibitManagerState::new::<Reika>(dh);
        IdleState {
            notifier: IdleNotifierState::new(dh, loop_handle),
            inhibitors: Vec::new(),
            active: false,
            reports: 0,
        }
    }
}

impl Reika {
    /// Input from a person. With `wake`, it also turns the outputs on.
    /// Letting go of a key or button does not: the Enter that ran
    /// `wlopm --off` is let go after it (previous attempt).
    pub fn activity(&mut self, wake: bool) {
        self.idle.active = true;
        if wake {
            self.wake();
        }
    }

    /// Runs after every round.
    pub fn refresh_idle(&mut self) {
        // Smithay reports only inhibitors that are destroyed explicitly.
        self.idle.inhibitors.retain(|s| s.alive());
        let inhibited = !self.is_locked() && self.idle.inhibitors.iter().any(|s| self.can_be_seen(s));
        if inhibited != self.idle.notifier.is_inhibited() {
            tracing::info!(inhibited, "idle inhibitors");
            self.idle.notifier.set_is_inhibited(inhibited);
        }
        if std::mem::take(&mut self.idle.active) {
            self.idle.reports += 1;
            self.idle.notifier.notify_activity(&self.seat);
        }
    }

    /// Whether a surface has contents, and its window or layer surface is
    /// shown on an output that is on, not covered by a fullscreen window.
    /// (A subsurface or popup goes by its root.)
    fn can_be_seen(&self, surface: &WlSurface) -> bool {
        let mapped =
            |s: &WlSurface| with_renderer_surface_state(s, |state| state.buffer().is_some()) == Some(true);
        if !mapped(surface) {
            return false;
        }
        let mut root = surface.clone();
        loop {
            if let Some(parent) = get_parent(&root) {
                root = parent;
            } else if let Some(popup) = self.popups.find_popup(&root)
                && let Ok(of) = find_popup_root_surface(&popup)
                && of != root
            {
                root = of;
            } else {
                break;
            }
        }
        if !mapped(&root) {
            return false;
        }
        if let Some(window) = self.space.elements().find(|w| w.has_surface(&root)) {
            return self.window_output(window).is_some_and(|output| {
                // Below the fullscreen window (a menu can be above it).
                let top = self.top_window(&output);
                let mut below = self.space.elements().take_while(|w| Some(*w) != top);
                let covered = self.fullscreen_on_top(&output) && below.any(|w| w == window);
                self.is_on(&output) && !covered
            });
        }
        self.space.outputs().any(|output| {
            let layer = layer_map_for_output(output)
                .layers()
                .find(|l| l.wl_surface() == &root)
                .map(|l| l.layer());
            // Fullscreen windows cover everything but the overlay layer.
            layer.is_some_and(|l| l == Layer::Overlay || !self.fullscreen_on_top(output))
                && self.is_on(output)
        })
    }
}

impl IdleNotifierHandler for Reika {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Reika> {
        &mut self.idle.notifier
    }
}

impl IdleInhibitHandler for Reika {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle.inhibitors.push(surface);
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        if let Some(at) = self.idle.inhibitors.iter().position(|s| s == &surface) {
            self.idle.inhibitors.swap_remove(at);
        }
    }
}
