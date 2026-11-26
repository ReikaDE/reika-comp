// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A managed window: Smithay's `Window` plus its server-side frame.
//!
//! The element works in the client surface's coordinates. The frame lies
//! around the client's window geometry, so the element's geometry (and the
//! location it is mapped at in the `Space`) is the frame's top-left corner.

use std::cell::{RefCell, RefMut};

use smithay::{
    backend::renderer::{
        ImportAll, ImportMem, Renderer, Texture,
        element::{
            AsRenderElements, Kind,
            solid::{SolidColorBuffer, SolidColorRenderElement},
            surface::WaylandSurfaceRenderElement,
        },
    },
    desktop::{Window, WindowSurfaceType, space::SpaceElement},
    output::Output,
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1, shell::server::xdg_toplevel,
        },
        wayland_server::protocol::wl_surface::WlSurface,
    },
    render_elements,
    utils::{IsAlive, Logical, Physical, Point, Rectangle, Scale, Size},
    wayland::shell::xdg::ToplevelSurface,
};

use crate::theme::Theme;

/// Width of the invisible band outside the frame that starts a resize.
pub const RESIZE_BAND: i32 = 6;
/// Outline width in logical pixels (the S6b shader will snap it to device pixels).
pub const BORDER: i32 = 1;

#[derive(Debug, Clone, PartialEq)]
pub struct ReikaWindow(pub Window);

/// Where a frame-relative point falls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramePart {
    Title,
    Minimize,
    Maximize,
    Close,
    /// Resize handle, as xdg resize edges.
    Edge(xdg_toplevel::ResizeEdge),
}

/// Geometry saved before maximize or fullscreen: frame location and client size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Restore {
    pub loc: Point<i32, Logical>,
    pub size: Size<i32, Logical>,
}

/// An interactive resize in progress or waiting for its last commit.
#[derive(Debug, Clone, Copy)]
pub struct Resize {
    pub edges: xdg_toplevel::ResizeEdge,
    /// Frame location and client size when the resize started.
    pub initial_loc: Point<i32, Logical>,
    pub initial_size: Size<i32, Logical>,
    pub done: bool,
}

/// A rectangle of the frame: location, size, color, and its buffer.
type FramePiece = (
    Point<i32, Logical>,
    Size<i32, Logical>,
    [f32; 4],
    fn(&mut FrameBuffers) -> &mut SolidColorBuffer,
);

/// Frame buffers; ids and commit counters let damage tracking skip unchanged parts.
#[derive(Debug, Default)]
struct FrameBuffers {
    title: SolidColorBuffer,
    accent: SolidColorBuffer,
    top: SolidColorBuffer,
    bottom: SolidColorBuffer,
    left: SolidColorBuffer,
    right: SolidColorBuffer,
    button: SolidColorBuffer,
}

#[derive(Debug, Default)]
pub struct WindowData {
    pub restore: Option<Restore>,
    /// Frame location when minimized, so restore puts it back there.
    pub minimized_at: Option<Point<i32, Logical>>,
    pub resize: Option<Resize>,
    /// Frame part under the pointer, for hover colors.
    pub hover: Option<FramePart>,
    /// Theme values the frame is laid out with.
    pub titlebar_height: i32,
    pub colors: FrameColors,
    buffers: FrameBuffers,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct FrameColors {
    pub title: [f32; 4],
    pub active: [f32; 4],
    pub inactive: [f32; 4],
    pub hover: [f32; 4],
    pub close_hover: [f32; 4],
}

impl FrameColors {
    pub fn from_theme(theme: &Theme) -> FrameColors {
        FrameColors {
            title: theme.color("surface-300").premultiplied(),
            active: theme.color("cyan").premultiplied(),
            inactive: theme.color("line-strong").premultiplied(),
            hover: theme.color("surface-400").premultiplied(),
            close_hover: theme.color("danger").premultiplied(),
        }
    }
}

impl ReikaWindow {
    pub fn new(toplevel: ToplevelSurface, theme: &Theme) -> ReikaWindow {
        let window = ReikaWindow(Window::new_wayland_window(toplevel));
        window.0.user_data().insert_if_missing(|| {
            RefCell::new(WindowData {
                titlebar_height: theme.titlebar_height,
                colors: FrameColors::from_theme(theme),
                ..Default::default()
            })
        });
        window
    }

    pub fn data(&self) -> RefMut<'_, WindowData> {
        self.0
            .user_data()
            .get::<RefCell<WindowData>>()
            .expect("window data")
            .borrow_mut()
    }

    pub fn toplevel(&self) -> &ToplevelSurface {
        self.0.toplevel().expect("Wayland window")
    }

    pub fn wl_surface(&self) -> &WlSurface {
        self.toplevel().wl_surface()
    }

    /// Whether the configure the client last acknowledged (and committed) has a state.
    pub fn has_state(&self, state: xdg_toplevel::State) -> bool {
        self.toplevel()
            .with_committed_state(|s| s.is_some_and(|s| s.states.contains(state)))
    }

    pub fn is_fullscreen(&self) -> bool {
        self.has_state(xdg_toplevel::State::Fullscreen)
    }

    pub fn is_maximized(&self) -> bool {
        self.has_state(xdg_toplevel::State::Maximized)
    }

    pub fn is_activated(&self) -> bool {
        self.has_state(xdg_toplevel::State::Activated)
    }

    /// Server-side frame, by the S7 rules: the toplevel has a decoration
    /// object and its last acknowledged configure says server-side (or it
    /// asked for server-side through the KDE protocol). Never while
    /// fullscreen.
    pub fn has_frame(&self) -> bool {
        if self.is_fullscreen() {
            return false;
        }
        let xdg = self
            .toplevel()
            .with_committed_state(|s| s.and_then(|s| s.decoration_mode));
        xdg == Some(zxdg_toplevel_decoration_v1::Mode::ServerSide)
            || crate::wayland::kde_server_side(self.wl_surface()) == Some(true)
    }

    /// Offset of the client's window geometry from the frame's top-left.
    pub fn frame_offset(&self) -> Point<i32, Logical> {
        if self.has_frame() {
            (BORDER, BORDER + self.data().titlebar_height).into()
        } else {
            (0, 0).into()
        }
    }

    /// Frame size added to a client size.
    pub fn frame_extra(&self) -> Size<i32, Logical> {
        frame_extra(self.has_frame(), self.data().titlebar_height)
    }

    /// The client's window geometry in its surface coordinates.
    pub fn client_geometry(&self) -> Rectangle<i32, Logical> {
        SpaceElement::geometry(&self.0)
    }

    /// Frame rectangle in the client surface's coordinates.
    fn frame_rect(&self) -> Rectangle<i32, Logical> {
        let client = self.client_geometry();
        Rectangle::new(client.loc - self.frame_offset(), client.size + self.frame_extra())
    }

    /// Classifies a point in the element's (client surface) coordinates.
    /// Points over the client's input region are not frame points.
    pub fn frame_part(&self, point: Point<f64, Logical>) -> Option<FramePart> {
        if self.0.surface_under(point, WindowSurfaceType::ALL).is_some() {
            return None;
        }
        if self.is_fullscreen() {
            return None;
        }
        let frame = self.frame_rect();
        let p = point - frame.loc.to_f64();
        let (w, h) = (frame.size.w as f64, frame.size.h as f64);
        let band = RESIZE_BAND as f64;
        if p.x < -band || p.y < -band || p.x >= w + band || p.y >= h + band {
            return None;
        }
        // Resize: the band outside the frame and the outline itself, with
        // longer corner handles. Maximized windows do not resize.
        let b = BORDER as f64;
        let (left, right, top, bottom) = (p.x < b, p.x >= w - b, p.y < b, p.y >= h - b);
        if (left || right || top || bottom) && !self.is_maximized() {
            use xdg_toplevel::ResizeEdge as E;
            let corner = 3.0 * band;
            let near_x = p.x < corner || p.x >= w - corner;
            let near_y = p.y < corner || p.y >= h - corner;
            let left = left || (p.x < corner && near_y && (top || bottom));
            let right = right || (p.x >= w - corner && near_y && (top || bottom));
            let top = top || (p.y < corner && near_x && (left || right));
            let bottom = bottom || (p.y >= h - corner && near_x && (left || right));
            return Some(FramePart::Edge(match (top, bottom, left, right) {
                (true, _, true, _) => E::TopLeft,
                (true, _, _, true) => E::TopRight,
                (_, true, true, _) => E::BottomLeft,
                (_, true, _, true) => E::BottomRight,
                (true, ..) => E::Top,
                (_, true, ..) => E::Bottom,
                (_, _, true, _) => E::Left,
                _ => E::Right,
            }));
        }
        if p.x < 0.0 || p.y < 0.0 || p.x >= w || p.y >= h {
            return None;
        }
        if !self.has_frame() {
            return None;
        }
        let title = self.data().titlebar_height as f64;
        if p.y < b + title {
            let from_right = w - b - p.x;
            return Some(match (from_right / title) as i32 {
                0 => FramePart::Close,
                1 => FramePart::Maximize,
                2 => FramePart::Minimize,
                _ => FramePart::Title,
            });
        }
        None
    }

    fn frame_elements(
        &self,
        location: Point<i32, Physical>,
        scale: Scale<f64>,
        alpha: f32,
    ) -> Vec<SolidColorRenderElement> {
        let frame = self.frame_rect();
        let activated = self.is_activated();
        let mut data = self.data();
        let colors = data.colors;
        let title_h = data.titlebar_height;
        let hover = data.hover;
        let outline = if activated { colors.active } else { colors.inactive };
        let (w, h) = (frame.size.w, frame.size.h);
        let b = BORDER;

        let mut parts: Vec<FramePiece> = vec![
            ((0, 0).into(), (w, b).into(), outline, |f| &mut f.top),
            ((0, h - b).into(), (w, b).into(), outline, |f| &mut f.bottom),
            ((0, b).into(), (b, h - 2 * b).into(), outline, |f| &mut f.left),
            ((w - b, b).into(), (b, h - 2 * b).into(), outline, |f| {
                &mut f.right
            }),
        ];
        if activated {
            parts.push(((b, b).into(), (w - 2 * b, 2).into(), colors.active, |f| {
                &mut f.accent
            }));
        }
        let button = match hover {
            Some(FramePart::Close) => Some((0, colors.close_hover)),
            Some(FramePart::Maximize) => Some((1, colors.hover)),
            Some(FramePart::Minimize) => Some((2, colors.hover)),
            _ => None,
        };
        if let Some((index, color)) = button {
            let x = w - b - (index + 1) * title_h;
            parts.push(((x, b).into(), (title_h, title_h).into(), color, |f| &mut f.button));
        }
        parts.push(((b, b).into(), (w - 2 * b, title_h).into(), colors.title, |f| {
            &mut f.title
        }));

        let mut elements = Vec::with_capacity(parts.len());
        for (loc, size, color, buffer) in parts {
            let buffer = buffer(&mut data.buffers);
            buffer.update(size, color);
            let at = location + (frame.loc + loc).to_physical_precise_round(scale);
            elements.push(SolidColorRenderElement::from_buffer(
                buffer,
                at,
                scale,
                alpha,
                Kind::Unspecified,
            ));
        }
        elements
    }
}

pub fn frame_extra(framed: bool, titlebar_height: i32) -> Size<i32, Logical> {
    if framed {
        (2 * BORDER, 2 * BORDER + titlebar_height).into()
    } else {
        (0, 0).into()
    }
}

impl IsAlive for ReikaWindow {
    fn alive(&self) -> bool {
        self.0.alive()
    }
}

impl SpaceElement for ReikaWindow {
    fn geometry(&self) -> Rectangle<i32, Logical> {
        self.frame_rect()
    }

    fn bbox(&self) -> Rectangle<i32, Logical> {
        let bbox = SpaceElement::bbox(&self.0);
        if self.is_fullscreen() {
            return bbox;
        }
        let frame = self.frame_rect();
        let band = Rectangle::new(
            frame.loc - Point::from((RESIZE_BAND, RESIZE_BAND)),
            frame.size + Size::from((2 * RESIZE_BAND, 2 * RESIZE_BAND)),
        );
        bbox.merge(band)
    }

    fn is_in_input_region(&self, point: &Point<f64, Logical>) -> bool {
        SpaceElement::is_in_input_region(&self.0, point) || self.frame_part(*point).is_some()
    }

    fn z_index(&self) -> u8 {
        SpaceElement::z_index(&self.0)
    }

    fn set_activate(&self, activated: bool) {
        SpaceElement::set_activate(&self.0, activated);
    }

    fn output_enter(&self, output: &Output, overlap: Rectangle<i32, Logical>) {
        SpaceElement::output_enter(&self.0, output, overlap);
    }

    fn output_leave(&self, output: &Output) {
        SpaceElement::output_leave(&self.0, output);
    }

    fn refresh(&self) {
        SpaceElement::refresh(&self.0);
    }
}

render_elements! {
    pub WindowRenderElement<R> where R: ImportAll + ImportMem;
    Surface = WaylandSurfaceRenderElement<R>,
    Frame = SolidColorRenderElement,
}

impl<R> AsRenderElements<R> for ReikaWindow
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Texture + 'static,
{
    type RenderElement = WindowRenderElement<R>;

    fn render_elements<C: From<Self::RenderElement>>(
        &self,
        renderer: &mut R,
        location: Point<i32, Physical>,
        scale: Scale<f64>,
        alpha: f32,
    ) -> Vec<C> {
        // Front to back: client (and its popups) above the frame.
        let mut elements: Vec<C> = AsRenderElements::<R>::render_elements::<WindowRenderElement<R>>(
            &self.0, renderer, location, scale, alpha,
        )
        .into_iter()
        .map(C::from)
        .collect();
        if self.has_frame() && !SpaceElement::bbox(&self.0).is_empty() {
            elements.extend(
                self.frame_elements(location, scale, alpha)
                    .into_iter()
                    .map(WindowRenderElement::Frame)
                    .map(C::from),
            );
        }
        elements
    }
}
