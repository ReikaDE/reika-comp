// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Stacking across layers and windows, hit testing, keyboard focus, and the
//! popup dismissal policy.
//!
//! Order on an output, top first: the input method's candidates; overlay layer; a fullscreen window when it
//! is the top window there; top layer (panels); windows; bottom layer;
//! background layer. (`02-compositor.md`: fullscreen covers panels but not
//! overlays, notifications, or OSDs.)

use smithay::{
    desktop::{LayerSurface, PopupKind, PopupManager, WindowSurfaceType, layer_map_for_output},
    output::Output,
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::compositor::get_parent,
};

use super::ReikaWindow;
use crate::focus::KeyboardFocus;
use crate::outputs::Vrr;
use crate::state::Reika;
use smithay::wayland::seat::WaylandFocus;

/// What is under a point.
#[derive(Debug, Clone)]
pub enum Hit {
    /// The lock program's surface and its global origin.
    Lock {
        surface: WlSurface,
        origin: Point<f64, Logical>,
    },
    /// The input method's candidates. A press there changes neither the
    /// focus, the stacking, nor open menus.
    Candidates {
        surface: WlSurface,
        origin: Point<f64, Logical>,
    },
    /// A layer surface (or its popup); the surface and its global origin.
    Layer {
        layer: LayerSurface,
        surface: Option<(WlSurface, Point<f64, Logical>)>,
    },
    /// A window (its client, popups, or frame); the element's render origin.
    Window {
        window: ReikaWindow,
        origin: Point<i32, Logical>,
    },
}

/// A slot in the stacking order of one output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Layer(smithay::wayland::shell::wlr_layer::Layer),
    Windows,
}

impl Reika {
    /// Whether the top window on an output is fullscreen (it then covers the top layer).
    /// Not while the session is locked: the window is not shown then.
    pub fn fullscreen_on_top(&self, output: &Output) -> bool {
        if self.is_locked() {
            return false;
        }
        self.top_window(output).is_some_and(|w| w.is_fullscreen())
    }

    /// Whether an output whose monitor can do VRR uses it now.
    pub fn uses_vrr(&self, output: &Output, policy: Vrr) -> bool {
        match policy {
            Vrr::Off => false,
            Vrr::On => true,
            // Games.
            Vrr::Fullscreen => self.fullscreen_on_top(output),
        }
    }

    /// The top window on an output. Not X11 windows that place themselves
    /// (menus, tooltips, Steam's toasts): above a fullscreen window, they
    /// must not bring the panels over it.
    pub fn top_window(&self, output: &Output) -> Option<&ReikaWindow> {
        let geo = self.space.output_geometry(output)?;
        self.space
            .elements()
            .rev()
            .filter(|w| !w.is_override_redirect())
            .find(|w| self.space.element_geometry(w).is_some_and(|g| g.overlaps(geo)))
    }

    /// Whether the top window on an output is fullscreen and asks to tear.
    pub fn tearing_on(&self, output: &Output) -> bool {
        if !self.settings.windows.tearing || self.is_locked() {
            return false;
        }
        self.top_window(output)
            .filter(|w| w.is_fullscreen())
            .and_then(|w| w.wl_surface())
            .is_some_and(|s| crate::wayland::tearing::wants_tearing(&s))
    }

    /// The stacking order of an output, top first.
    pub fn stacking(&self, output: &Output) -> [Slot; 5] {
        use smithay::wayland::shell::wlr_layer::Layer as L;
        if self.fullscreen_on_top(output) {
            [
                Slot::Layer(L::Overlay),
                Slot::Windows,
                Slot::Layer(L::Top),
                Slot::Layer(L::Bottom),
                Slot::Layer(L::Background),
            ]
        } else {
            [
                Slot::Layer(L::Overlay),
                Slot::Layer(L::Top),
                Slot::Windows,
                Slot::Layer(L::Bottom),
                Slot::Layer(L::Background),
            ]
        }
    }

    /// The top-most thing under a point.
    pub fn hit(&self, pos: Point<f64, Logical>) -> Option<Hit> {
        // Nothing else while the session is locked.
        if self.is_locked() {
            let (surface, origin) = self.lock_surface_under(pos)?;
            return Some(Hit::Lock { surface, origin });
        }
        if let Some((surface, origin)) = self.candidates_under(pos) {
            return Some(Hit::Candidates { surface, origin });
        }
        let output = self.space.output_under(pos).next()?.clone();
        let output_loc = self.space.output_geometry(&output)?.loc;
        let local = pos - output_loc.to_f64();
        for slot in self.stacking(&output) {
            match slot {
                Slot::Windows => {
                    if let Some((window, origin)) = self.space.element_under(pos) {
                        return Some(Hit::Window {
                            window: window.clone(),
                            origin,
                        });
                    }
                }
                Slot::Layer(layer) => {
                    let map = layer_map_for_output(&output);
                    for surface in map.layers_on(layer).rev() {
                        let Some(geo) = map.layer_geometry(surface) else {
                            continue;
                        };
                        if let Some((s, loc)) =
                            surface.surface_under(local - geo.loc.to_f64(), WindowSurfaceType::ALL)
                        {
                            let origin = (loc + geo.loc + output_loc).to_f64();
                            return Some(Hit::Layer {
                                layer: surface.clone(),
                                surface: Some((s, origin)),
                            });
                        }
                    }
                }
            }
        }
        None
    }

    pub fn keyboard_focus(&self) -> Option<KeyboardFocus> {
        self.seat.get_keyboard()?.current_focus()
    }

    /// Whether the keyboard is on this surface (a layer or a Wayland window).
    pub fn keyboard_on(&self, surface: &WlSurface) -> bool {
        self.keyboard_focus()
            .and_then(|f| f.wl_surface().map(|s| s.into_owned()))
            .as_ref()
            == Some(surface)
    }

    /// Moves the keyboard. While locked, the lock surface keeps it whatever
    /// is asked (checked first); otherwise, an exclusive layer does.
    /// Focus on anything but a window deactivates every window (with a configure).
    pub fn set_keyboard_focus(&mut self, surface: Option<KeyboardFocus>) {
        let surface = if self.is_locked() {
            self.lock_focus().map(KeyboardFocus::Surface)
        } else if let Some(exclusive) = self.exclusive_layer() {
            Some(KeyboardFocus::Surface(exclusive))
        } else {
            surface
        };
        let is_window = surface.as_ref().is_some_and(|s| {
            self.space
                .elements()
                .any(|w| w.focus_target().as_ref() == Some(s))
        });
        if !is_window {
            let all = self.all_windows();
            for w in all {
                if w.0.set_activated(false) {
                    w.send_configure();
                }
            }
        }
        if self.keyboard_focus() != surface {
            let keyboard = self.seat.get_keyboard().expect("keyboard");
            keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
        }
        if self.is_locked() {
            // `focus_changed` does not run when nothing gets the focus.
            self.clear_clipboard_focus();
        }
        self.needs_redraw = true;
    }

    /// Popup chains rooted in layer surfaces, with their root.
    fn layer_popup_chains(&self) -> Vec<(WlSurface, Vec<PopupKind>)> {
        let mut chains = Vec::new();
        for output in self.space.outputs() {
            for layer in layer_map_for_output(output).layers() {
                let root = layer.wl_surface().clone();
                let popups: Vec<PopupKind> = PopupManager::popups_for_surface(&root)
                    .map(|(p, _)| p)
                    .filter(|p| matches!(p, PopupKind::Xdg(_)))
                    .collect();
                if !popups.is_empty() {
                    chains.push((root, popups));
                }
            }
        }
        chains
    }

    /// Spike S9 policy: a press outside a layer surface's popup chain closes
    /// the chain, as an xdg_popup grab would. (Avalonia never grabs popups,
    /// and a panel without keyboard focus gets no focus-leave either.)
    pub fn dismiss_popups_outside(&mut self, pos: Point<f64, Logical>) {
        let hit = self.hit(pos);
        if matches!(hit, Some(Hit::Candidates { .. })) {
            return;
        }
        let clicked = hit.and_then(|h| match h {
            Hit::Lock { surface, .. } | Hit::Candidates { surface, .. } => Some(root_of(&surface)),
            Hit::Layer { surface, .. } => surface.map(|(s, _)| root_of(&s)),
            Hit::Window { window, origin } => window
                .0
                .surface_under(pos - origin.to_f64(), WindowSurfaceType::ALL)
                .map(|(s, _)| root_of(&s)),
        });
        for (root, popups) in self.layer_popup_chains() {
            if clicked
                .as_ref()
                .is_some_and(|c| popups.iter().any(|p| p.wl_surface() == c))
            {
                continue;
            }
            for popup in &popups {
                let _ = PopupManager::dismiss_popup(&root, popup);
            }
            tracing::debug!(count = popups.len(), "dismissed layer popups on an outside press");
        }
    }

    /// The other half of the policy: when another client gets the keyboard,
    /// layer popup chains of every other client close.
    pub fn dismiss_popups_on_focus(&mut self, focused: Option<&WlSurface>) {
        let client = focused.and_then(|s| s.client());
        for (root, popups) in self.layer_popup_chains() {
            if client.is_some() && root.client() == client {
                continue;
            }
            for popup in &popups {
                let _ = PopupManager::dismiss_popup(&root, popup);
            }
        }
    }
}

/// The root of a subsurface tree (each popup is its own root).
pub fn root_of(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    root
}
