// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! wlr-layer-shell: panels, launchers, wallpapers, notifications.
//!
//! Exclusive zones shrink the output's usable area (kept apart from the
//! output's own geometry, a lesson from the previous attempt); maximized
//! windows follow it. Keyboard interactivity: `exclusive` on the top and
//! overlay layers holds the keyboard while mapped; `on_demand` takes it on a
//! click. Popups are kept on their layer's output (they get their parent
//! late, through `get_popup`, spike S1b).

use smithay::{
    desktop::{LayerSurface, PopupKind, WindowSurfaceType, get_popup_toplevel_coords, layer_map_for_output},
    output::Output,
    reexports::wayland_server::protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    utils::Rectangle,
    wayland::{
        compositor::with_states,
        shell::{
            wlr_layer::{
                KeyboardInteractivity, Layer, LayerSurface as WlrLayerSurface, LayerSurfaceData,
                WlrLayerShellHandler, WlrLayerShellState,
            },
            xdg::PopupSurface,
        },
    },
};

use crate::state::Reika;

impl WlrLayerShellHandler for Reika {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        wl_output: Option<WlOutput>,
        layer: Layer,
        namespace: String,
    ) {
        // On an output that is gone, it would get neither a size nor the
        // `closed` of `output_gone`: the client would wait forever.
        let output = match &wl_output {
            Some(named) => self.live_output(named),
            None => self.active_output(),
        };
        let Some(output) = output else {
            tracing::info!(namespace, "layer surface closed: no output for it");
            surface.send_close();
            return;
        };
        tracing::info!(namespace, ?layer, output = output.name(), "layer surface created");
        if let Err(e) = layer_map_for_output(&output).map_layer(&LayerSurface::new(surface, namespace)) {
            tracing::warn!("mapping a layer surface: {e}");
        }
    }

    fn new_popup(&mut self, parent: WlrLayerSurface, popup: PopupSurface) {
        self.unconstrain_layer_popup(&popup, parent.wl_surface());
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        let had_focus = self.keyboard_on(surface.wl_surface());
        let found = self.space.outputs().find_map(|o| {
            let map = layer_map_for_output(o);
            let layer = map.layers().find(|l| l.layer_surface() == &surface).cloned();
            layer.map(|l| (o.clone(), l))
        });
        if let Some((output, layer)) = found {
            tracing::info!(namespace = layer.namespace(), "layer surface destroyed");
            layer_map_for_output(&output).unmap_layer(&layer);
            self.usable_area_changed(&output);
        }
        if had_focus {
            self.refocus();
        }
        self.needs_redraw = true;
    }
}

impl Reika {
    /// An output is gone for good (unplugged, or its GPU gone): its layer
    /// surfaces get `closed`, as the protocol asks, and are forgotten. A
    /// panel then makes a new surface on an output that is there.
    pub fn output_gone(&mut self, output: &Output) {
        let layers: Vec<LayerSurface> = layer_map_for_output(output).layers().cloned().collect();
        let mut had_focus = false;
        for layer in layers {
            tracing::info!(
                namespace = layer.namespace(),
                output = output.name(),
                "layer surface closed: its output is gone"
            );
            had_focus |= self.keyboard_on(layer.wl_surface());
            layer.layer_surface().send_close();
            layer_map_for_output(output).unmap_layer(&layer);
        }
        if had_focus {
            self.refocus();
        }
    }

    /// The output and layer of a layer surface.
    pub fn layer_for_surface(&self, surface: &WlSurface) -> Option<(Output, LayerSurface)> {
        self.space.outputs().find_map(|o| {
            let layer = layer_map_for_output(o)
                .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                .cloned();
            layer.map(|l| (o.clone(), l))
        })
    }

    /// Called on every commit of a layer surface: arranges the output, sends
    /// the initial configure, and gives an exclusive layer the keyboard.
    pub fn layer_committed(&mut self, surface: &WlSurface) -> bool {
        let Some((output, layer)) = self.layer_for_surface(surface) else {
            return false;
        };
        let initial_sent = with_states(surface, |states| {
            states
                .data_map
                .get::<LayerSurfaceData>()
                .is_some_and(|d| d.lock().expect("layer data").initial_configure_sent)
        });
        let zone_before = layer_map_for_output(&output).non_exclusive_zone();
        layer_map_for_output(&output).arrange();
        // The zone can change on the very first commit (it is set before it).
        if layer_map_for_output(&output).non_exclusive_zone() != zone_before {
            self.usable_area_changed(&output);
        }
        if !initial_sent {
            Self::send_output_scale(&output, surface);
            layer.layer_surface().send_configure();
            return true;
        }
        let state = layer.cached_state();
        if state.keyboard_interactivity == KeyboardInteractivity::Exclusive
            && matches!(state.layer, Layer::Top | Layer::Overlay)
            && !self.keyboard_on(surface)
            && !self.is_locked()
        {
            tracing::info!(
                namespace = layer.namespace(),
                "exclusive layer takes the keyboard"
            );
            self.set_keyboard_focus(Some(surface.clone().into()));
        } else if state.keyboard_interactivity == KeyboardInteractivity::None
            && self.keyboard_on(surface)
            && !self.is_locked()
        {
            // A panel that held the keyboard for its menu gives it up: it
            // goes back to the window that had it.
            tracing::info!(namespace = layer.namespace(), "layer gives the keyboard up");
            self.refocus();
        }
        true
    }

    /// The top-most mapped layer with exclusive keyboard interactivity on the
    /// top or overlay layer, if any: it holds the keyboard.
    pub fn exclusive_layer(&self) -> Option<WlSurface> {
        self.space.outputs().find_map(|o| {
            let map = layer_map_for_output(o);
            [Layer::Overlay, Layer::Top].into_iter().find_map(|l| {
                map.layers_on(l)
                    .rev()
                    .find(|s| s.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive)
                    .map(|s| s.wl_surface().clone())
            })
        })
    }

    /// Keyboard focus after a layer surface went away: an exclusive layer,
    /// else the most recently used window.
    pub fn refocus(&mut self) {
        if let Some(surface) = self.exclusive_layer() {
            self.set_keyboard_focus(Some(surface.into()));
        } else {
            self.focus_next();
        }
    }

    /// Maximized windows follow the usable area when exclusive zones change,
    /// and X11 programs are told (`_NET_WORKAREA`).
    pub fn usable_area_changed(&mut self, output: &Output) {
        tracing::info!(output = output.name(), area = ?self.work_area(output), "usable area");
        let tiled: Vec<_> = self
            .space
            .elements()
            .filter(|w| {
                (w.is_maximized() || w.data().snap.is_some())
                    && self.window_output(w).as_ref() == Some(output)
            })
            .cloned()
            .collect();
        self.keep_stacking(|state| {
            for window in &tiled {
                state.refit(window);
            }
        });
        self.publish_x11_work_area();
        self.needs_redraw = true;
    }

    /// Keeps a layer surface's popup on the layer's output.
    pub fn unconstrain_layer_popup(&self, popup: &PopupSurface, root: &WlSurface) {
        let Some((output, layer)) = self.layer_for_surface(root) else {
            return;
        };
        let map = layer_map_for_output(&output);
        let Some(layer_geo) = map.layer_geometry(&layer) else {
            return;
        };
        let Some(output_geo) = self.space.output_geometry(&output) else {
            return;
        };
        let mut target = Rectangle::from_size(output_geo.size);
        target.loc -= layer_geo.loc;
        target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}
