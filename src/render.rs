// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Output rendering, shared by the backends, and frame callbacks.

use std::time::Duration;

use smithay::{
    backend::renderer::{
        element::{
            AsRenderElements, Element, Kind,
            solid::SolidColorRenderElement,
            surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            utils::{CropRenderElement, RescaleRenderElement},
        },
        gles::GlesRenderer,
    },
    desktop::{PopupManager, layer_map_for_output, utils::send_frames_surface_tree},
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    output::Output,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    render_elements,
    utils::{Logical, Physical, Point, Scale, Size},
    wayland::compositor::with_states,
};

use smithay::{desktop::space::SpaceElement, utils::Rectangle};

use crate::{
    color::{self, Description, element::ColorElement},
    shell::{ReikaWindow, Slot, WindowRenderElement},
    state::Reika,
};

// Every element carries a color description and is drawn into the
// output's blending space (`color`): client surfaces with their own, the
// cursor and window frames with the theme's sRGB.
render_elements! {
    pub OutputRenderElement<=GlesRenderer>;
    Frame = crate::decoration::FrameElement,
    Cursor = ColorElement<crate::cursor::CursorElement>,
    // Its color is converted before it is made.
    Solid = SolidColorRenderElement,
    Surface = ColorElement<WaylandSurfaceRenderElement<GlesRenderer>>,
    // A window's surface, small, on a surface of the shell.
    Preview = ColorElement<CropRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>>,
}

/// Width of the edge around an output whose lock program died, logical pixels.
const LOCK_EDGE: f64 = 4.0;

/// Where elements are drawn: an output's area, scale, and blending space.
#[derive(Clone, Copy)]
struct Target {
    geo: Rectangle<i32, Logical>,
    scale: f64,
    blending: Description,
}

/// Client surface elements with their surfaces' descriptions (by element
/// Id; `color::tree_descriptions`), drawn into `blending`.
fn surfaces(
    renderer: &mut GlesRenderer,
    elements: impl IntoIterator<Item = WaylandSurfaceRenderElement<GlesRenderer>>,
    descriptions: &[(smithay::backend::renderer::element::Id, Description)],
    blending: Description,
) -> Vec<OutputRenderElement> {
    elements
        .into_iter()
        .map(|e| {
            let description = descriptions
                .iter()
                .find(|(id, _)| id == smithay::backend::renderer::element::Element::id(&e))
                .map(|(_, d)| *d)
                .unwrap_or(Description::SRGB);
            OutputRenderElement::Surface(ColorElement::new(renderer, e, description, blending))
        })
        .collect()
}

/// A surface tree's elements (cursor, drag icon, candidates).
fn surface_tree(
    renderer: &mut GlesRenderer,
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    at: Point<i32, smithay::utils::Physical>,
    scale: f64,
    kind: Kind,
    blending: Description,
) -> Vec<OutputRenderElement> {
    let elements = render_elements_from_surface_tree(renderer, surface, at, scale, 1.0, kind);
    let descriptions = color::tree_descriptions([surface.clone()]);
    surfaces(renderer, elements, &descriptions, blending)
}

impl Reika {
    /// The cursor to show: the compositor's own over frames, during moves
    /// and resizes, and over nothing; otherwise the client's.
    pub fn effective_cursor(&self) -> CursorImageStatus {
        use smithay::input::pointer::CursorIcon;
        if self.cursor_hidden {
            return CursorImageStatus::Hidden;
        }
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

    /// Where the drag icon is: it follows the dragging finger, or the pointer.
    pub fn drag_location(&self) -> Point<f64, Logical> {
        self.dnd_touch
            .and_then(|slot| self.touch_points.get(&slot).copied())
            .unwrap_or_else(|| self.seat.get_pointer().expect("pointer").current_location())
    }
}

/// Background behind every window until the shell draws a wallpaper: the
/// theme's sRGB color in the output's blending space (on the CPU).
pub fn clear_color(state: &Reika, output: &Output) -> [f32; 4] {
    background(state, color::output_color(output).blending)
}

/// The background in any blending space.
pub fn background(state: &Reika, blending: Description) -> [f32; 4] {
    color::convert_premultiplied(
        &Description::SRGB,
        &blending,
        state.theme.color("surface-000").premultiplied(),
    )
}

/// Everything on an output, front to back: drag icon, cursor, windows. While
/// the session is locked, only the cursor and the lock. Every backend draws
/// this, so nothing else is shown anywhere.
pub fn output_elements(
    state: &Reika,
    renderer: &mut GlesRenderer,
    output: &Output,
) -> Vec<OutputRenderElement> {
    scene(
        state,
        renderer,
        output,
        color::output_color(output).blending,
        true,
    )
}

/// Like `output_elements`, in any blending space, and with or without the
/// cursor (captures).
pub fn scene(
    state: &Reika,
    renderer: &mut GlesRenderer,
    output: &Output,
    blending: Description,
    cursor: bool,
) -> Vec<OutputRenderElement> {
    let mut elements = Vec::new();
    let locked = state.is_locked();
    let Some(output_geo) = state.space.output_geometry(output) else {
        return elements;
    };
    let scale = output.current_scale().fractional_scale();

    let pointer = state.seat.get_pointer().expect("pointer").current_location();
    let drag = state.drag_location();
    if let Some(icon) = &state.dnd_icon
        && !locked
        && output_geo.to_f64().contains(drag)
    {
        let loc = (drag - output_geo.loc.to_f64()).to_physical(scale).to_i32_round();
        elements.extend(surface_tree(
            renderer,
            icon,
            loc,
            scale,
            Kind::Unspecified,
            blending,
        ));
    }
    if cursor && output_geo.to_f64().contains(pointer) {
        let at = (pointer - output_geo.loc.to_f64()).to_physical(scale);
        elements.extend(cursor_elements(state, renderer, at, scale, blending));
    }

    if locked {
        elements.extend(lock_elements(
            state, renderer, output, output_geo, scale, blending,
        ));
        return elements;
    }

    // The input method's candidates, above every layer (spike S1b).
    if let Some(popup) = state.im_popup.as_ref().filter(|p| p.alive())
        && let Some(loc) = state.im_popup_location()
        && output_geo.contains(loc)
    {
        let at = (loc - output_geo.loc).to_physical_precise_round(scale);
        elements.extend(surface_tree(
            renderer,
            popup.wl_surface(),
            at,
            scale,
            Kind::Unspecified,
            blending,
        ));
    }

    // Layers and windows in the stacking order (`shell::stack`).
    for slot in state.stacking(output) {
        match slot {
            Slot::Windows => elements.extend(window_elements(
                state, renderer, output, output_geo, scale, blending,
            )),
            Slot::Layer(layer) => {
                let map = layer_map_for_output(output);
                for surface in map.layers_on(layer).rev() {
                    let Some(geo) = map.layer_geometry(surface) else {
                        continue;
                    };
                    let loc = geo.loc.to_physical_precise_round(scale);
                    elements.extend(layer_elements(
                        state,
                        renderer,
                        surface.wl_surface(),
                        loc,
                        scale,
                        blending,
                    ));
                }
            }
        }
    }
    elements
}

/// A layer surface at `at`, front to back: its popups, then itself, each
/// under the previews it hosts.
fn layer_elements(
    state: &Reika,
    renderer: &mut GlesRenderer,
    layer: &WlSurface,
    at: Point<i32, Physical>,
    scale: f64,
    blending: Description,
) -> Vec<OutputRenderElement> {
    let mut hosts = Vec::new();
    for (popup, offset) in PopupManager::popups_for_surface(layer) {
        let offset = (offset - popup.geometry().loc).to_f64().to_physical(scale);
        hosts.push((popup.wl_surface().clone(), at + offset.to_i32_round()));
    }
    hosts.push((layer.clone(), at));
    let mut elements = Vec::new();
    for (host, at) in hosts {
        elements.extend(preview_elements(state, renderer, &host, at, scale, blending));
        elements.extend(surface_tree(
            renderer,
            &host,
            at,
            scale,
            Kind::Unspecified,
            blending,
        ));
    }
    elements
}

/// The previews on a host surface whose origin is at `at`, front to back.
fn preview_elements(
    state: &Reika,
    renderer: &mut GlesRenderer,
    host: &WlSurface,
    at: Point<i32, Physical>,
    scale: f64,
    blending: Description,
) -> Vec<OutputRenderElement> {
    let mut elements = Vec::new();
    for (window, placement) in state.previews.on(host) {
        let Some(surface) = window.wl_surface() else {
            continue;
        };
        let content = window.client_geometry();
        let size: Size<i32, Physical> = content.size.to_physical_precise_round(scale);
        let Some(fitted) = placement.fit(content.size) else {
            continue;
        };
        let fitted = pixels(fitted, at, scale);
        let factor = Scale {
            x: f64::from(fitted.size.w) / f64::from(size.w),
            y: f64::from(fitted.size.h) / f64::from(size.h),
        };
        let descriptions = color::tree_descriptions([surface.clone()]);
        let origin = fitted.loc - content.loc.to_physical_precise_round(scale);
        // One piece for each rectangle of the visible region.
        let pieces = match &placement.visible {
            None => vec![fitted],
            Some(rects) => rects
                .iter()
                .filter_map(|r| pixels(r.to_f64(), at, scale).intersection(fitted))
                .collect(),
        };
        for piece in pieces {
            let tree: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                render_elements_from_surface_tree(renderer, &surface, origin, scale, 1.0, Kind::Unspecified);
            for element in tree {
                let description = descriptions
                    .iter()
                    .find(|(id, _)| id == element.id())
                    .map_or(Description::SRGB, |(_, d)| *d);
                let small = RescaleRenderElement::from_element(element, fitted.loc, factor);
                let Some(cut) = CropRenderElement::from_element(small, scale, piece) else {
                    continue;
                };
                let reduction = factor.x.min(factor.y);
                elements.push(OutputRenderElement::Preview(ColorElement::reduced(
                    renderer,
                    cut,
                    description,
                    blending,
                    reduction,
                )));
            }
        }
    }
    elements
}

/// A rectangle of a surface at `at` in device pixels, with every edge
/// rounded, so neighbors still touch. At least one pixel in size.
fn pixels(rect: Rectangle<f64, Logical>, at: Point<i32, Physical>, scale: f64) -> Rectangle<i32, Physical> {
    let start: Point<i32, Physical> = rect.loc.to_physical(scale).to_i32_round();
    let end: Point<i32, Physical> = (rect.loc + rect.size.to_point())
        .to_physical(scale)
        .to_i32_round();
    let size = ((end.x - start.x).max(1), (end.y - start.y).max(1));
    Rectangle::new(at + start, size.into())
}

/// The cursor with its hotspot at `at`.
pub fn cursor_elements(
    state: &Reika,
    renderer: &mut GlesRenderer,
    at: Point<f64, Physical>,
    scale: f64,
    blending: Description,
) -> Vec<OutputRenderElement> {
    match state.effective_cursor() {
        CursorImageStatus::Surface(surface) => {
            let hotspot = cursor_hotspot(&surface).to_f64().to_physical(scale);
            let loc = (at - hotspot).to_i32_round();
            surface_tree(renderer, &surface, loc, scale, Kind::Cursor, blending)
        }
        CursorImageStatus::Named(icon) => {
            let element = state.cursors.borrow_mut().element(renderer, icon, at, scale);
            // Cursor themes are sRGB.
            let element = element.map(|e| ColorElement::new(renderer, e, Description::SRGB, blending));
            element.map(OutputRenderElement::Cursor).into_iter().collect()
        }
        CursorImageStatus::Hidden => Vec::new(),
    }
}

/// A window's own surface and subsurfaces, without its frame and popups.
/// The top-left corner of its content is at the origin.
pub fn window_content(
    renderer: &mut GlesRenderer,
    window: &ReikaWindow,
    scale: f64,
    blending: Description,
) -> Vec<OutputRenderElement> {
    let Some(surface) = window.wl_surface() else {
        return Vec::new();
    };
    let loc = Point::default() - window.client_geometry().loc;
    let loc = loc.to_physical_precise_round(scale);
    surface_tree(renderer, &surface, loc, scale, Kind::Unspecified, blending)
}

/// The lock program's surface, over the background. Without a lock program,
/// a red edge instead, so it does not look like a hang.
fn lock_elements(
    state: &Reika,
    renderer: &mut GlesRenderer,
    output: &Output,
    output_geo: Rectangle<i32, Logical>,
    scale: f64,
    blending: Description,
) -> Vec<OutputRenderElement> {
    if let Some(surface) = state.lock_surface(output) {
        return surface_tree(
            renderer,
            surface,
            (0, 0).into(),
            scale,
            Kind::Unspecified,
            blending,
        );
    }
    if !state.lock_abandoned() {
        return Vec::new();
    }
    let danger = state.theme.color("danger").premultiplied();
    let color = color::convert_premultiplied(&Description::SRGB, &blending, danger);
    let size = output_geo.size.to_physical_precise_round::<_, i32>(scale);
    let edge = (LOCK_EDGE * scale).round().max(1.0) as i32;
    let rects = [
        Rectangle::new((0, 0).into(), (size.w, edge).into()),
        Rectangle::new((0, size.h - edge).into(), (size.w, edge).into()),
        Rectangle::new((0, edge).into(), (edge, size.h - 2 * edge).into()),
        Rectangle::new((size.w - edge, edge).into(), (edge, size.h - 2 * edge).into()),
    ];
    let elements =
        state.lock.edge.iter().zip(rects).map(|(id, rect)| {
            SolidColorRenderElement::new(id.clone(), rect, 0, color, Kind::Unspecified).into()
        });
    elements.collect()
}

/// Windows on an output, front to back, with the snap preview right under
/// the window being moved, and during a desktop switch the windows left
/// behind sliding out while the shown ones slide in.
fn window_elements(
    state: &Reika,
    renderer: &mut GlesRenderer,
    output: &Output,
    output_geo: Rectangle<i32, Logical>,
    scale: f64,
    blending: Description,
) -> Vec<OutputRenderElement> {
    let mut out = Vec::new();
    let target = Target {
        geo: output_geo,
        scale,
        blending,
    };
    let slide = state
        .slide
        .as_ref()
        .and_then(|s| s.offset(std::time::Instant::now()).map(|e| (s, e)));
    let width = output_geo.size.w as f64;
    let (shift_in, shift_out) = match slide {
        Some((s, e)) => {
            let dir = if s.forward { 1.0 } else { -1.0 };
            (dir * width * (1.0 - e), -dir * width * e)
        }
        None => (0.0, 0.0),
    };
    let mut preview = state
        .snap_preview
        .as_ref()
        .filter(|(o, _)| o == output)
        .map(|(o, zone)| state.zone_rect(o, *zone));
    for window in state.space.elements().rev() {
        if state.moving.as_ref() != Some(window)
            && let Some(rect) = preview.take()
        {
            push_preview(state, renderer, &mut out, rect, target);
        }
        if let Some(loc) = state.space.element_location(window) {
            push_window(renderer, &mut out, window, loc, target, shift_in);
        }
    }
    if let Some(rect) = preview {
        push_preview(state, renderer, &mut out, rect, target);
    }
    if let Some((s, _)) = slide {
        for (window, loc) in s.outgoing.iter().rev() {
            push_window(renderer, &mut out, window, *loc, target, shift_out);
        }
    }
    out
}

/// A window whose frame is at `loc`, drawn `shift` logical pixels to the right.
fn push_window(
    renderer: &mut GlesRenderer,
    out: &mut Vec<OutputRenderElement>,
    window: &ReikaWindow,
    loc: Point<i32, Logical>,
    target: Target,
    shift: f64,
) {
    let Target {
        geo: output_geo,
        scale,
        blending,
    } = target;
    // The element's own origin (its geometry starts inside the shadow margin).
    let origin = loc - SpaceElement::geometry(window).loc;
    let mut bbox = SpaceElement::bbox(window);
    bbox.loc += origin + Point::from((shift.round() as i32, 0));
    if !bbox.overlaps(output_geo) {
        return;
    }
    let at = ((origin - output_geo.loc).to_f64() + Point::from((shift, 0.0)))
        .to_physical(scale)
        .to_i32_round();
    let rendered = AsRenderElements::<GlesRenderer>::render_elements::<WindowRenderElement>(
        window,
        renderer,
        at,
        Scale::from(scale),
        1.0,
    );
    let descriptions = window
        .wl_surface()
        .map(|s| color::tree_descriptions(with_popups(&s)))
        .unwrap_or_default();
    for element in rendered {
        match element {
            WindowRenderElement::Surface(e) => {
                out.extend(surfaces(renderer, [e], &descriptions, blending));
            }
            WindowRenderElement::Frame(mut f) => {
                f.convert_to(renderer, blending);
                out.push(OutputRenderElement::Frame(f));
            }
        }
    }
}

/// A surface and its popups (popups are drawn with their parent).
fn with_popups(
    root: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> Vec<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface> {
    std::iter::once(root.clone())
        .chain(smithay::desktop::PopupManager::popups_for_surface(root).map(|(p, _)| p.wl_surface().clone()))
        .collect()
}

fn push_preview(
    state: &Reika,
    renderer: &mut GlesRenderer,
    out: &mut Vec<OutputRenderElement>,
    rect: Rectangle<i32, Logical>,
    target: Target,
) {
    let Target {
        geo: output_geo,
        scale,
        blending,
    } = target;
    let physical = Rectangle::new(
        (rect.loc - output_geo.loc).to_physical_precise_round(scale),
        rect.size.to_physical_precise_round(scale),
    );
    let style = crate::decoration::FrameStyle::from_theme(&state.theme);
    let mut cache = state.preview_cache.borrow_mut();
    match crate::decoration::preview_element(renderer, &style, &mut cache, physical, scale) {
        Ok(mut element) => {
            element.convert_to(renderer, blending);
            out.push(OutputRenderElement::Frame(element));
        }
        Err(e) => tracing::warn!("snap preview: {e:?}"),
    }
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
    if state.is_locked() {
        if let Some(surface) = state.lock_surface(output) {
            send_frames_surface_tree(surface, output, time, throttle, |_, _| Some(output.clone()));
        }
        send_cursor_frames(state, output, time, throttle);
        return;
    }
    for window in state.space.elements_for_output(output) {
        // On several outputs (its shadow counts), from one only, or the
        // program draws too often: mpv then plays its video too fast.
        let several = state.space.outputs_for_element(window).len() > 1;
        let surface = window.wl_surface().filter(|_| several);
        let main = surface.and_then(|s| state.presenting_output(&s));
        let main = main.unwrap_or_else(|| output.clone());
        window
            .0
            .send_frame(output, time, throttle, |_, _| Some(main.clone()));
    }
    // Layer surfaces and their popups (a panel that gets no frame callbacks
    // draws once and stops).
    for layer in layer_map_for_output(output).layers() {
        layer.send_frame(output, time, throttle, |_, _| Some(output.clone()));
    }
    // Windows that are shown nowhere but in a preview go on drawing for it.
    for window in state.only_previewed(output) {
        window
            .0
            .send_frame(output, time, throttle, |_, _| Some(output.clone()));
    }
    if let Some(popup) = state.im_popup.as_ref().filter(|p| p.alive())
        && let (Some(loc), Some(geo)) = (state.im_popup_location(), state.space.output_geometry(output))
        && geo.contains(loc)
    {
        send_frames_surface_tree(popup.wl_surface(), output, time, throttle, |_, _| {
            Some(output.clone())
        });
    }
    send_cursor_frames(state, output, time, throttle);
}

/// Frame callbacks for the cursor and the drag icon, on the pointer's output.
fn send_cursor_frames(state: &Reika, output: &Output, time: Duration, throttle: Option<Duration>) {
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
