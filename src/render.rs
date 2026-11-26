// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Output rendering, shared by the backends, and frame callbacks.

use std::time::Duration;

use smithay::{
    backend::renderer::{
        ImportAll, ImportMem, Renderer, Texture,
        element::{
            Kind,
            surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
        },
    },
    desktop::{
        space::{SpaceRenderElements, space_render_elements},
        utils::send_frames_surface_tree,
    },
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    output::Output,
    render_elements,
    utils::{Logical, Point},
    wayland::compositor::with_states,
};

use crate::{shell::WindowRenderElement, state::Reika};

render_elements! {
    pub OutputRenderElement<R, E> where R: ImportAll + ImportMem;
    Space = SpaceRenderElements<R, E>,
    Surface = WaylandSurfaceRenderElement<R>,
}

/// Background behind every window until the shell draws a wallpaper.
pub fn clear_color(state: &Reika) -> [f32; 4] {
    state.theme.color("surface-000").premultiplied()
}

/// Everything on an output, front to back: drag icon, cursor, windows.
pub fn output_elements<R>(
    state: &Reika,
    renderer: &mut R,
    output: &Output,
) -> Vec<OutputRenderElement<R, WindowRenderElement<R>>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Texture + 'static,
{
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
        if let CursorImageStatus::Surface(surface) = &state.cursor_status {
            let hotspot = cursor_hotspot(surface);
            let loc = (local - hotspot.to_f64()).to_physical(scale).to_i32_round();
            elements.extend(
                render_elements_from_surface_tree(renderer, surface, loc, scale, 1.0, Kind::Cursor)
                    .into_iter()
                    .map(OutputRenderElement::Surface),
            );
        }
    }

    match space_render_elements(renderer, [&state.space], output, 1.0) {
        Ok(space) => elements.extend(space.into_iter().map(OutputRenderElement::Space)),
        Err(e) => tracing::warn!(output = output.name(), "no mode: {e:?}"),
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
