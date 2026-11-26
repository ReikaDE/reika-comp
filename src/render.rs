// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Output rendering, shared by the backends, and frame callbacks.

use std::time::Duration;

use smithay::{
    backend::renderer::{
        element::{
            AsRenderElements, Kind,
            surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            texture::TextureRenderElement,
        },
        gles::{GlesRenderer, GlesTexture},
    },
    desktop::{layer_map_for_output, utils::send_frames_surface_tree},
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    output::Output,
    render_elements,
    utils::{Logical, Point, Scale},
    wayland::compositor::with_states,
};

use crate::{
    shell::{Slot, WindowRenderElement},
    state::Reika,
};

render_elements! {
    pub OutputRenderElement<=GlesRenderer>;
    Window = WindowRenderElement,
    Cursor = TextureRenderElement<GlesTexture>,
    Surface = WaylandSurfaceRenderElement<GlesRenderer>,
}

impl Reika {
    /// The cursor to show: the compositor's own over frames, during moves
    /// and resizes, and over nothing; otherwise the client's.
    pub fn effective_cursor(&self) -> CursorImageStatus {
        use smithay::input::pointer::CursorIcon;
        if let Some(icon) = self.grab_cursor {
            return CursorImageStatus::Named(icon);
        }
        if let Some((_, part)) = &self.frame_hover {
            return CursorImageStatus::Named(crate::shell::frame_cursor(*part));
        }
        let pointer = self.seat.get_pointer().expect("pointer").current_location();
        if self.hit(pointer).is_none() {
            return CursorImageStatus::Named(CursorIcon::Default);
        }
        self.cursor_status.clone()
    }
}

/// Background behind every window until the shell draws a wallpaper.
pub fn clear_color(state: &Reika) -> [f32; 4] {
    state.theme.color("surface-000").premultiplied()
}

/// Everything on an output, front to back: drag icon, cursor, windows.
pub fn output_elements(
    state: &Reika,
    renderer: &mut GlesRenderer,
    output: &Output,
) -> Vec<OutputRenderElement> {
    let mut elements = Vec::new();
    let Some(output_geo) = state.space.output_geometry(output) else {
        return elements;
    };
    let scale = output.current_scale().fractional_scale();

    let pointer = state.seat.get_pointer().expect("pointer").current_location();
    if output_geo.to_f64().contains(pointer) {
        let local = pointer - output_geo.loc.to_f64();
        if let Some(icon) = &state.dnd_icon {
            let loc = local.to_physical(scale).to_i32_round();
            elements.extend(
                render_elements_from_surface_tree(renderer, icon, loc, scale, 1.0, Kind::Unspecified)
                    .into_iter()
                    .map(OutputRenderElement::Surface),
            );
        }
        match state.effective_cursor() {
            CursorImageStatus::Surface(surface) => {
                let hotspot = cursor_hotspot(&surface);
                let loc = (local - hotspot.to_f64()).to_physical(scale).to_i32_round();
                elements.extend(
                    render_elements_from_surface_tree(renderer, &surface, loc, scale, 1.0, Kind::Cursor)
                        .into_iter()
                        .map(OutputRenderElement::Surface),
                );
            }
            CursorImageStatus::Named(icon) => {
                let at = local.to_physical(scale);
                if let Some(element) = state.cursors.borrow_mut().element(renderer, icon, at, scale) {
                    elements.push(OutputRenderElement::Cursor(element));
                }
            }
            CursorImageStatus::Hidden => {}
        }
    }

    // Layers and windows in the stacking order (`shell::stack`).
    for slot in state.stacking(output) {
        match slot {
            Slot::Windows => elements.extend(
                state
                    .space
                    .render_elements_for_region(renderer, &output_geo, scale, 1.0)
                    .into_iter()
                    .map(OutputRenderElement::Window),
            ),
            Slot::Layer(layer) => {
                let map = layer_map_for_output(output);
                for surface in map.layers_on(layer).rev() {
                    let Some(geo) = map.layer_geometry(surface) else {
                        continue;
                    };
                    let loc = geo.loc.to_physical_precise_round(scale);
                    elements.extend(
                        AsRenderElements::<GlesRenderer>::render_elements::<
                            WaylandSurfaceRenderElement<GlesRenderer>,
                        >(surface, renderer, loc, Scale::from(scale), 1.0)
                        .into_iter()
                        .map(OutputRenderElement::Surface),
                    );
                }
            }
        }
    }
    elements
}

fn cursor_hotspot(
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> Point<i32, Logical> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<CursorImageSurfaceData>()
            .map(|d| d.lock().expect("cursor data").hotspot)
            .unwrap_or_default()
    })
}

/// Frame callbacks for every surface on an output: windows and their popups,
/// the cursor, and the drag icon. (The previous attempt sent them to windows
/// only, so a panel drew one frame and stopped.)
pub fn send_frames(state: &Reika, output: &Output) {
    let time = state.start_time.elapsed();
    let throttle = Some(Duration::from_secs(1));
    for window in state.space.elements_for_output(output) {
        window
            .0
            .send_frame(output, time, throttle, |_, _| Some(output.clone()));
    }
    // Layer surfaces and their popups (a panel that gets no frame callbacks
    // draws once and stops).
    for layer in layer_map_for_output(output).layers() {
        layer.send_frame(output, time, throttle, |_, _| Some(output.clone()));
    }
    let on_output = state.space.output_geometry(output).is_some_and(|g| {
        g.to_f64()
            .contains(state.seat.get_pointer().expect("pointer").current_location())
    });
    if on_output {
        if let CursorImageStatus::Surface(surface) = &state.cursor_status {
            send_frames_surface_tree(surface, output, time, throttle, |_, _| Some(output.clone()));
        }
        if let Some(icon) = &state.dnd_icon {
            send_frames_surface_tree(icon, output, time, throttle, |_, _| Some(output.clone()));
        }
    }
}
