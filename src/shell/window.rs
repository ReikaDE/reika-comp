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
        element::{AsRenderElements, surface::WaylandSurfaceRenderElement},
        gles::GlesRenderer,
    },
    desktop::{Window, WindowSurfaceType, space::SpaceElement, utils::bbox_from_surface_tree},
    output::Output,
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1, shell::server::xdg_toplevel,
        },
        wayland_server::{Weak, protocol::wl_surface::WlSurface},
    },
    render_elements,
    utils::{IsAlive, Logical, Physical, Point, Rectangle, Scale, Size},
    wayland::shell::xdg::ToplevelSurface,
    xwayland::X11Surface,
};

use crate::{
    decoration::{FrameCache, FrameElement, FrameInput, FrameStyle, controls, frame_element},
    focus::KeyboardFocus,
    theme::Theme,
};

/// Width of the invisible band outside the frame that starts a resize.
pub const RESIZE_BAND: i32 = 6;
/// Outline width in logical pixels (drawn as floor(scale) device pixels).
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
    /// Move to another screen (shown with more than one).
    Screens,
    /// Resize handle, as xdg resize edges.
    Edge(xdg_toplevel::ResizeEdge),
}

/// The cursor over a frame part.
pub fn frame_cursor(part: FramePart) -> smithay::input::pointer::CursorIcon {
    use smithay::input::pointer::CursorIcon as C;
    use xdg_toplevel::ResizeEdge as E;
    match part {
        FramePart::Edge(E::Top) => C::NResize,
        FramePart::Edge(E::Bottom) => C::SResize,
        FramePart::Edge(E::Left) => C::WResize,
        FramePart::Edge(E::Right) => C::EResize,
        FramePart::Edge(E::TopLeft) => C::NwResize,
        FramePart::Edge(E::TopRight) => C::NeResize,
        FramePart::Edge(E::BottomLeft) => C::SwResize,
        FramePart::Edge(E::BottomRight) => C::SeResize,
        _ => C::Default,
    }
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

/// A window drawn sliding into its new place (moves and snaps, 140 ms).
#[derive(Debug, Clone, Copy)]
pub struct Anim {
    /// Where it is drawn at the start, relative to its place.
    pub from: Point<f64, Logical>,
    pub start: std::time::Instant,
    pub duration: std::time::Duration,
}

impl Anim {
    /// The offset to draw with now; `None` once the animation is over.
    pub fn offset(&self, now: std::time::Instant) -> Option<Point<f64, Logical>> {
        let p = now.saturating_duration_since(self.start).as_secs_f64() / self.duration.as_secs_f64();
        (p < 1.0).then(|| self.from.upscale(1.0 - ease_out(p)))
    }
}

/// Cubic ease-out: fast start, gentle end (the design's motion is short and mechanical).
pub fn ease_out(p: f64) -> f64 {
    1.0 - (1.0 - p.clamp(0.0, 1.0)).powi(3)
}

#[derive(Debug, Default)]
pub struct WindowData {
    pub restore: Option<Restore>,
    /// Where it goes when its program answers that it is not fullscreen
    /// any more (`Reika::place_when_left`).
    pub leaving: Option<Point<i32, Logical>>,
    /// Frame location when minimized, so restore puts it back there.
    pub minimized_at: Option<Point<i32, Logical>>,
    /// Minimized because its parent was, and restored with it.
    pub minimized_with_parent: bool,
    /// Where it goes when the output it had to leave comes back.
    pub home: Option<super::Home>,
    /// Ready to be mapped, as soon as there is an output.
    pub waiting: bool,
    pub resize: Option<Resize>,
    /// Client size asked of an X11 window, applied by `Reika::place`.
    pub x11_size: Option<Size<i32, Logical>>,
    /// Asked for activation without a valid token (shown by the taskbar, Phase 2).
    pub urgent: bool,
    /// Where a taskbar shows the window, on the taskbar's surface (for a
    /// minimize animation, later).
    pub taskbar_rect: Option<(Weak<WlSurface>, Rectangle<i32, Logical>)>,
    /// Frame part under the pointer, for hover colors.
    pub hover: Option<FramePart>,
    /// The frame has the screens button: more than one screen is on.
    pub screens_button: bool,
    /// The desktop the window is on (`Desk::id`; 0 before it is mapped).
    pub desk: u32,
    /// The tile the window is snapped to.
    pub snap: Option<super::Snap>,
    /// A move being animated: drawn offset from its place until it ends.
    pub anim: Option<Anim>,
    /// Theme values the frame is drawn with.
    pub style: Option<FrameStyle>,
    frame: FrameCache,
}

impl ReikaWindow {
    pub fn new(toplevel: ToplevelSurface, theme: &Theme) -> ReikaWindow {
        let window = ReikaWindow(Window::new_wayland_window(toplevel));
        window.0.user_data().insert_if_missing(|| {
            RefCell::new(WindowData {
                style: Some(FrameStyle::from_theme(theme)),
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

    pub fn new_x11(surface: X11Surface, theme: &Theme) -> ReikaWindow {
        let window = ReikaWindow(Window::new_x11_window(surface));
        window.0.user_data().insert_if_missing(|| {
            RefCell::new(WindowData {
                style: Some(FrameStyle::from_theme(theme)),
                ..Default::default()
            })
        });
        window
    }

    /// Draws the frame with new theme values from the next frame on.
    pub fn set_style(&self, style: FrameStyle) {
        let mut data = self.data();
        data.style = Some(style);
        data.frame = FrameCache::default();
    }

    /// The xdg toplevel of a Wayland window.
    pub fn xdg(&self) -> Option<&ToplevelSurface> {
        self.0.toplevel()
    }

    /// The X11 window of an XWayland window.
    pub fn x11(&self) -> Option<&X11Surface> {
        self.0.x11_surface()
    }

    /// The window's surface; an X11 window has none until Xwayland pairs it.
    pub fn wl_surface(&self) -> Option<WlSurface> {
        match self.xdg() {
            Some(t) => Some(t.wl_surface().clone()),
            None => self.x11().and_then(|x| x.wl_surface()),
        }
    }

    pub fn has_surface(&self, surface: &WlSurface) -> bool {
        match self.xdg() {
            Some(t) => t.wl_surface() == surface,
            None => self
                .x11()
                .is_some_and(|x| x.wl_surface().as_ref() == Some(surface)),
        }
    }

    /// The keyboard focus target for this window.
    /// An X11 menu, tooltip, or the like, which the window manager leaves
    /// alone: placed by its program, never focused or activated.
    pub fn is_override_redirect(&self) -> bool {
        self.x11().is_some_and(|x| x.is_override_redirect())
    }

    pub fn focus_target(&self) -> Option<KeyboardFocus> {
        match self.x11() {
            Some(x) => Some(KeyboardFocus::X11(x.clone())),
            None => self.wl_surface().map(KeyboardFocus::Surface),
        }
    }

    /// Whether the state the client last acknowledged (xdg) or the window
    /// has (X11) includes `state`.
    pub fn has_state(&self, state: xdg_toplevel::State) -> bool {
        use xdg_toplevel::State as S;
        match (self.xdg(), self.x11()) {
            (Some(t), _) => t.with_committed_state(|s| s.is_some_and(|s| s.states.contains(state))),
            (None, Some(x)) => match state {
                S::Fullscreen => x.is_fullscreen(),
                S::Maximized => x.is_maximized(),
                S::Activated => x.is_activated(),
                _ => false,
            },
            (None, None) => false,
        }
    }

    /// Like `has_state`, for the state the compositor asked for last.
    pub fn pending_has(&self, state: xdg_toplevel::State) -> bool {
        match self.xdg() {
            Some(t) => t.with_pending_state(|s| s.states.contains(state)),
            None => self.has_state(state),
        }
    }

    /// Asks for a state. X11 windows get it at once; xdg ones with the next configure.
    pub fn set_pending_state(&self, state: xdg_toplevel::State, on: bool) {
        use xdg_toplevel::State as S;
        if let Some(t) = self.xdg() {
            t.with_pending_state(|s| {
                if on {
                    s.states.set(state);
                } else {
                    s.states.unset(state);
                }
            });
        } else if let Some(x) = self.x11() {
            let _ = match state {
                S::Fullscreen => x.set_fullscreen(on),
                S::Maximized => x.set_maximized(on),
                _ => Ok(()),
            };
        }
    }

    /// Asks for a client size (`None`: the client picks). X11 windows get it
    /// when `Reika::place` configures them.
    pub fn set_pending_size(&self, size: Option<Size<i32, Logical>>) {
        match self.xdg() {
            Some(t) => t.with_pending_state(|s| s.size = size),
            None => self.data().x11_size = size,
        }
    }

    /// Sends what was asked for (xdg); X11 windows are configured by `Reika::place`.
    pub fn send_configure(&self) {
        if let Some(t) = self.xdg() {
            t.send_pending_configure();
        }
    }

    pub fn send_close(&self) {
        match (self.xdg(), self.x11()) {
            (Some(t), _) => t.send_close(),
            (None, Some(x)) => {
                let _ = x.close();
            }
            _ => {}
        }
    }

    /// Minimum and maximum client size (0 for no limit).
    pub fn size_limits(&self) -> (Size<i32, Logical>, Size<i32, Logical>) {
        if let Some(x) = self.x11() {
            return (x.min_size().unwrap_or_default(), x.max_size().unwrap_or_default());
        }
        let Some(surface) = self.wl_surface() else {
            return Default::default();
        };
        smithay::wayland::compositor::with_states(&surface, |states| {
            let mut guard = states
                .cached_state
                .get::<smithay::wayland::shell::xdg::SurfaceCachedState>();
            let data = guard.current();
            (data.min_size, data.max_size)
        })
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

    /// Server-side frame. xdg, by the S7 rules: the toplevel has a decoration
    /// object and its last acknowledged configure says server-side (or it
    /// asked for server-side through the KDE protocol). X11: by Motif hints,
    /// unless the window is override-redirect. Never while fullscreen.
    pub fn has_frame(&self) -> bool {
        !self.is_fullscreen() && self.has_frame_otherwise()
    }

    /// Whether it has a frame when it is not fullscreen, also while it is.
    pub fn has_frame_otherwise(&self) -> bool {
        if let Some(x) = self.x11() {
            return !x.is_override_redirect() && !x.is_decorated();
        }
        let Some(t) = self.xdg() else { return false };
        let xdg = t.with_committed_state(|s| s.and_then(|s| s.decoration_mode));
        xdg == Some(zxdg_toplevel_decoration_v1::Mode::ServerSide)
            || crate::wayland::kde_server_side(t.wl_surface()) == Some(true)
    }

    pub fn titlebar_height(&self) -> i32 {
        self.data().style.as_ref().map_or(0, |s| s.titlebar_height)
    }

    /// Logical pixels the shadow reaches beyond the frame.
    fn shadow_margin(&self) -> i32 {
        self.data().style.as_ref().map_or(0, |s| s.margin)
    }

    pub fn title(&self) -> String {
        if let Some(x) = self.x11() {
            return x.title();
        }
        let Some(surface) = self.wl_surface() else {
            return String::new();
        };
        smithay::wayland::compositor::with_states(&surface, |states| {
            states
                .data_map
                .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                .and_then(|d| d.lock().ok().and_then(|d| d.title.clone()))
                .unwrap_or_default()
        })
    }

    /// Offset of the client's window geometry from the frame's top-left.
    pub fn frame_offset(&self) -> Point<i32, Logical> {
        if self.has_frame() {
            (BORDER, BORDER + self.titlebar_height()).into()
        } else {
            (0, 0).into()
        }
    }

    /// Frame size added to a client size.
    pub fn frame_extra(&self) -> Size<i32, Logical> {
        frame_extra(self.has_frame(), self.titlebar_height())
    }

    /// The frame's size. For a window that is to leave fullscreen, the one
    /// it will have: it may already be at its new place.
    pub fn coming_size(&self) -> Size<i32, Logical> {
        let leaves = self.is_fullscreen() && !self.pending_has(xdg_toplevel::State::Fullscreen);
        let size = self.xdg().filter(|_| leaves);
        match size.and_then(|t| t.with_pending_state(|s| s.size)) {
            Some(size) => size + frame_extra(self.has_frame_otherwise(), self.titlebar_height()),
            None => self.frame_rect().size,
        }
    }

    /// The app ID (xdg) or `WM_CLASS` class (X11).
    pub fn app_id(&self) -> String {
        if let Some(x) = self.x11() {
            return x.class();
        }
        let Some(surface) = self.wl_surface() else {
            return String::new();
        };
        smithay::wayland::compositor::with_states(&surface, |states| {
            states
                .data_map
                .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                .and_then(|d| d.lock().ok().and_then(|d| d.app_id.clone()))
                .unwrap_or_default()
        })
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

    /// The title bar's buttons, from the frame's top left corner.
    fn controls(&self, width: i32) -> Vec<((i32, i32, i32, i32), FramePart)> {
        let screens = self.data().screens_button;
        controls(width, BORDER, |v| v.round() as i32, screens)
    }

    /// The maximize button, from the frame's top left corner. For a window
    /// that draws its own title bar, where it would be.
    pub fn maximize_button(&self) -> Rectangle<i32, Logical> {
        let mut buttons = self.controls(self.frame_rect().size.w).into_iter();
        let ((x, y, w, h), _) = buttons
            .find(|(_, part)| *part == FramePart::Maximize)
            .expect("always there");
        Rectangle::new((x, y).into(), (w, h).into())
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
        let title = self.titlebar_height() as f64;
        if p.y < b + title {
            for ((x, y, w, h), part) in self.controls(frame.size.w) {
                let (x, y, w, h) = (x as f64, y as f64, w as f64, h as f64);
                if p.x >= x && p.x < x + w && p.y >= y && p.y < y + h {
                    return Some(part);
                }
            }
            return Some(FramePart::Title);
        }
        None
    }

    /// The frame's render element, built outward from the client's
    /// device-pixel rectangle. `location` is the client surface's origin.
    fn frame_element(
        &self,
        renderer: &mut GlesRenderer,
        location: Point<i32, Physical>,
        scale: Scale<f64>,
    ) -> Option<FrameElement> {
        let geometry = self.client_geometry();
        let client = Rectangle::new(
            location + geometry.loc.to_physical_precise_round(scale),
            geometry.size.to_physical_precise_round(scale),
        );
        let contents = self
            .wl_surface()
            .map(|s| bbox_from_surface_tree(&s, Point::default() - geometry.loc))
            .and_then(|r| {
                r.to_physical_precise_round(scale)
                    .intersection(Rectangle::from_size(client.size))
            })
            .unwrap_or_default();
        let screens = self.data().screens_button;
        let input = FrameInput {
            client,
            contents,
            scale: scale.x,
            active: self.is_activated(),
            square: self.is_maximized() || self.data().snap.is_some(),
            hover: self.data().hover,
            title: self.title(),
            screens,
        };
        let mut data = self.data();
        let WindowData { style, frame, .. } = &mut *data;
        let style = style.as_ref()?;
        match frame_element(renderer, style, frame, input) {
            Ok(element) => Some(element),
            Err(e) => {
                tracing::warn!("frame: {e:?}");
                None
            }
        }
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
        // The resize band, and for framed windows the glow and shadow, which
        // are drawn (and damaged) but never take input.
        let frame = self.frame_rect();
        let reach = if self.has_frame() {
            self.shadow_margin().max(RESIZE_BAND)
        } else {
            RESIZE_BAND
        };
        let outer = Rectangle::new(
            frame.loc - Point::from((reach, reach)),
            frame.size + Size::from((2 * reach, 2 * reach)),
        );
        bbox.merge(outer)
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
    pub WindowRenderElement<=GlesRenderer>;
    Surface = WaylandSurfaceRenderElement<GlesRenderer>,
    Frame = FrameElement,
}

impl AsRenderElements<GlesRenderer> for ReikaWindow {
    type RenderElement = WindowRenderElement;

    fn render_elements<C: From<Self::RenderElement>>(
        &self,
        renderer: &mut GlesRenderer,
        location: Point<i32, Physical>,
        scale: Scale<f64>,
        alpha: f32,
    ) -> Vec<C> {
        let anim = self.data().anim;
        let location = match anim.and_then(|a| a.offset(std::time::Instant::now())) {
            Some(offset) => location + offset.to_physical(scale).to_i32_round(),
            None => location,
        };
        // Front to back: client (and its popups) above the frame.
        let mut elements: Vec<C> = AsRenderElements::<GlesRenderer>::render_elements::<WindowRenderElement>(
            &self.0, renderer, location, scale, alpha,
        )
        .into_iter()
        .map(C::from)
        .collect();
        if self.has_frame()
            && !SpaceElement::bbox(&self.0).is_empty()
            && let Some(frame) = self.frame_element(renderer, location, scale)
        {
            elements.push(C::from(WindowRenderElement::Frame(frame)));
        }
        elements
    }
}
