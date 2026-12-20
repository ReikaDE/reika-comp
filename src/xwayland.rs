// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! XWayland: starting the X server, and the X11 window manager.
//!
//! Rules from the previous attempt (`08-lessons`):
//! - Xwayland's output is captured in the log, and programs are started
//!   after a bounded wait even when it fails to come up;
//! - override-redirect windows (menus, tooltips) are drawn where the X
//!   server last placed them (`last_configure`), not at the window's
//!   surface-relative origin;
//! - fullscreen exists for X11 from the start, including undecorated windows
//!   sized to an output ("borderless", treated as fullscreen as KWin does)
//!   and `_NET_WM_FULLSCREEN_MONITORS` (fork patch);
//! - moves carry the size last asked for (`WindowData::x11_size`).
//!
//! `_NET_WORKAREA` is set on the root window from the usable area, through a
//! connection of our own (smithay's `X11Wm` has no API for it). Programs
//! that place their own windows read it: Steam's toasts (override-redirect,
//! from SDL3's usable display bounds) sat at the bottom of the screen,
//! under the panel, without it.

use std::{
    io::{BufRead, BufReader},
    os::fd::OwnedFd,
    process::Stdio,
    sync::mpsc,
    time::Duration,
};

use smithay::{
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
    },
    utils::{Logical, Rectangle, SERIAL_COUNTER},
    wayland::{
        selection::{
            SelectionTarget,
            data_device::{
                clear_data_device_selection, current_data_device_selection_userdata,
                request_data_device_client_selection, set_data_device_selection,
            },
            primary_selection::{
                clear_primary_selection, current_primary_selection_userdata,
                request_primary_client_selection, set_primary_selection,
            },
        },
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        X11Surface, X11Wm, XWayland, XWaylandEvent, XwmHandler,
        xwm::{Reorder, ResizeEdge as X11ResizeEdge, WmWindowProperty, XwmId},
    },
};

use crate::{limits, shell::ReikaWindow, state::Reika};

/// How long programs wait for Xwayland before starting without `DISPLAY`.
pub const READY_TIMEOUT: Duration = Duration::from_secs(5);

/// Per-window X11 state kept by the compositor.
#[derive(Debug, Default, Clone, Copy)]
pub struct X11Data {
    /// `_NET_WM_FULLSCREEN_MONITORS`: the area a fullscreen window spans.
    pub fullscreen_span: Option<Rectangle<i32, Logical>>,
}

/// Keeps `_NET_WORKAREA` on the X root window. The property is written
/// from a thread with its own X connection: the compositor's thread must
/// never wait for Xwayland, which may itself be waiting for the compositor.
#[derive(Debug)]
pub struct WorkArea {
    sender: mpsc::Sender<[u32; 4]>,
    last: Option<[u32; 4]>,
}

impl WorkArea {
    fn start(display: u32) -> std::io::Result<WorkArea> {
        let (sender, receiver) = mpsc::channel::<[u32; 4]>();
        std::thread::Builder::new()
            .name("x11-work-area".into())
            .spawn(move || {
                if let Err(e) = publish_work_area(display, receiver) {
                    tracing::warn!("_NET_WORKAREA: {e}");
                }
            })?;
        Ok(WorkArea { sender, last: None })
    }

    fn set(&mut self, area: [u32; 4]) {
        if self.last == Some(area) {
            return;
        }
        self.last = Some(area);
        tracing::info!(?area, "_NET_WORKAREA");
        let _ = self.sender.send(area);
    }
}

/// Writes each area it receives to the root window, until the compositor
/// drops the sender or the X server goes away.
fn publish_work_area(
    display: u32,
    areas: mpsc::Receiver<[u32; 4]>,
) -> Result<(), Box<dyn std::error::Error>> {
    use x11rb::{
        connection::Connection,
        protocol::xproto::{AtomEnum, ConnectionExt, PropMode},
        wrapper::ConnectionExt as _,
    };
    let (conn, screen) = x11rb::connect(Some(&format!(":{display}")))?;
    let root = conn.setup().roots[screen].root;
    let atom = conn.intern_atom(false, b"_NET_WORKAREA")?.reply()?.atom;
    for area in areas {
        conn.change_property32(PropMode::REPLACE, root, atom, AtomEnum::CARDINAL, &area)?;
        conn.flush()?;
    }
    Ok(())
}

type Rect = Rectangle<i32, Logical>;

/// The X root window's work area from the outputs' usable areas: their
/// bounding box, less what panels take at its edges. (One rectangle for the
/// whole root window is all `_NET_WORKAREA` can say; programs intersect it
/// with their monitor.)
pub fn work_area(outputs: &[(Rect, Rect)]) -> Option<[u32; 4]> {
    let (first, _) = outputs.first()?;
    let bounds = outputs.iter().fold(*first, |b, (geo, _)| b.merge(*geo));
    let (x0, y0) = (bounds.loc.x, bounds.loc.y);
    let (x1, y1) = (x0 + bounds.size.w, y0 + bounds.size.h);
    let (mut left, mut top, mut right, mut bottom) = (x0, y0, x1, y1);
    for (geo, usable) in outputs {
        if geo.loc.x == x0 {
            left = left.max(usable.loc.x);
        }
        if geo.loc.y == y0 {
            top = top.max(usable.loc.y);
        }
        if geo.loc.x + geo.size.w == x1 {
            right = right.min(usable.loc.x + usable.size.w);
        }
        if geo.loc.y + geo.size.h == y1 {
            bottom = bottom.min(usable.loc.y + usable.size.h);
        }
    }
    // X root coordinates start at 0, 0.
    let (left, top) = (left.max(0), top.max(0));
    if right <= left || bottom <= top {
        return None;
    }
    Some([
        left as u32,
        top as u32,
        (right - left) as u32,
        (bottom - top) as u32,
    ])
}

/// Starts Xwayland; `on_ready` runs once it is ready or failed (at most
/// `READY_TIMEOUT` later), with the X display number if there is one.
pub fn start(state: &mut Reika, on_ready: impl FnOnce(&mut Reika, Option<u32>) + 'static) {
    let (reader, writer) = match std::io::pipe() {
        Ok(pipe) => pipe,
        Err(e) => {
            tracing::warn!("no pipe for Xwayland's output: {e}");
            on_ready(state, None);
            return;
        }
    };
    let stderr = match writer.try_clone() {
        Ok(w) => Stdio::from(OwnedFd::from(w)),
        Err(_) => Stdio::null(),
    };
    let spawned = limits::with_original(|| {
        XWayland::spawn(
            &state.display_handle,
            None,
            std::iter::empty::<(String, String)>(),
            std::iter::empty::<String>(),
            true,
            Stdio::from(OwnedFd::from(writer)),
            stderr,
            |_| (),
        )
    });
    let (xwayland, client) = match spawned {
        Ok(spawned) => spawned,
        Err(e) => {
            tracing::warn!("Xwayland did not start: {e}");
            on_ready(state, None);
            return;
        }
    };
    // Xwayland's own output goes to the log.
    std::thread::spawn(move || {
        for line in BufReader::new(reader).lines().map_while(Result::ok) {
            tracing::info!(target: "xwayland", "{line}");
        }
    });

    let on_ready = std::rc::Rc::new(std::cell::RefCell::new(Some(on_ready)));
    let timeout_ready = on_ready.clone();
    let _ = state
        .loop_handle
        .insert_source(Timer::from_duration(READY_TIMEOUT), move |_, _, state| {
            if let Some(f) = timeout_ready.borrow_mut().take() {
                tracing::warn!("Xwayland not ready after {READY_TIMEOUT:?}; starting programs without it");
                f(state, None);
            }
            TimeoutAction::Drop
        });

    let dh = state.display_handle.clone();
    let inserted = state
        .loop_handle
        .insert_source(xwayland, move |event, _, state| match event {
            XWaylandEvent::Ready {
                x11_socket,
                display_number,
            } => {
                match X11Wm::start_wm(state.loop_handle.clone(), &dh, x11_socket, client.clone()) {
                    Ok(wm) => {
                        tracing::info!(display = display_number, "Xwayland ready");
                        state.xwm = Some(wm);
                        state.xdisplay = Some(display_number);
                        state.set_x11_cursor();
                        match WorkArea::start(display_number) {
                            Ok(area) => state.x11_work_area = Some(area),
                            Err(e) => tracing::warn!("_NET_WORKAREA thread: {e}"),
                        }
                        state.publish_x11_work_area();
                    }
                    Err(e) => tracing::warn!("X11 window manager failed: {e}"),
                }
                if let Some(f) = on_ready.borrow_mut().take() {
                    f(state, state.xdisplay);
                }
            }
            XWaylandEvent::Error => {
                tracing::warn!("Xwayland exited during startup");
                if let Some(f) = on_ready.borrow_mut().take() {
                    f(state, None);
                }
            }
        });
    if let Err(e) = inserted {
        tracing::warn!("Xwayland source: {e}");
    }
}

fn x11_edge(edge: X11ResizeEdge) -> ResizeEdge {
    match edge {
        X11ResizeEdge::Top => ResizeEdge::Top,
        X11ResizeEdge::Bottom => ResizeEdge::Bottom,
        X11ResizeEdge::Left => ResizeEdge::Left,
        X11ResizeEdge::Right => ResizeEdge::Right,
        X11ResizeEdge::TopLeft => ResizeEdge::TopLeft,
        X11ResizeEdge::TopRight => ResizeEdge::TopRight,
        X11ResizeEdge::BottomLeft => ResizeEdge::BottomLeft,
        X11ResizeEdge::BottomRight => ResizeEdge::BottomRight,
    }
}

impl Reika {
    /// Tells X11 programs the usable area (`_NET_WORKAREA`), if it changed.
    pub fn publish_x11_work_area(&mut self) {
        if self.x11_work_area.is_none() {
            return;
        }
        let outputs: Vec<_> = self
            .space
            .outputs()
            .filter_map(|o| Some((self.space.output_geometry(o)?, self.work_area(o))))
            .collect();
        if let (Some(area), Some(publisher)) = (work_area(&outputs), self.x11_work_area.as_mut()) {
            publisher.set(area);
        }
    }

    /// The root window's cursor (what X11 programs show over areas they do
    /// not set a cursor for).
    fn set_x11_cursor(&mut self) {
        let Some(image) = self.cursors.borrow().default_image() else {
            return;
        };
        let Some(wm) = self.xwm.as_mut() else { return };
        // XCursor pixels are little-endian ARGB, which is what X expects.
        let size = (image.width as u16, image.height as u16).into();
        let hot = (image.xhot as u16, image.yhot as u16).into();
        if let Err(e) = wm.set_cursor(&image.argb, size, hot) {
            tracing::warn!("X11 cursor: {e}");
        }
    }

    /// An output an undecorated X11 window exactly covers, if any: such
    /// windows are games in "borderless" mode, treated as fullscreen.
    /// (`is_decorated` means the client asked for no window manager frame.)
    fn borderless_output(&self, x: &X11Surface) -> Option<smithay::output::Output> {
        if !x.is_decorated() {
            return None;
        }
        let geo = x.geometry();
        let configured = x.last_configure();
        self.space
            .outputs()
            .find(|o| {
                self.space.output_geometry(o).is_some_and(|g| {
                    g.size == geo.size && (configured.loc == g.loc || configured.loc == (0, 0).into())
                })
            })
            .cloned()
    }

    fn x11_window(&self, x: &X11Surface) -> Option<ReikaWindow> {
        self.find_x11_window(x)
    }

    fn x11_fullscreen(&mut self, window: &ReikaWindow, x: &X11Surface) {
        let span = x
            .user_data()
            .get::<std::cell::Cell<X11Data>>()
            .and_then(|d| d.get().fullscreen_span);
        let output = self.window_output(window).or_else(|| self.active_output());
        match (span, output.clone()) {
            (Some(rect), Some(output)) => {
                tracing::info!(?rect, "X11 window fullscreen across monitors");
                self.save_restore(window);
                self.fullscreen_rect(window, rect, &output);
                self.raise(window);
            }
            _ => self.fullscreen(window, output),
        }
    }
}

impl XWaylandShellHandler for Reika {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }
}

impl XwmHandler for Reika {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm.as_mut().expect("X11 window manager")
    }

    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn property_notify(&mut self, _xwm: XwmId, _window: X11Surface, property: WmWindowProperty) {
        // The only one that changes the picture without a commit.
        if matches!(property, WmWindowProperty::Opacity) {
            self.needs_redraw = true;
        }
    }

    fn map_window_request(&mut self, _xwm: XwmId, x: X11Surface) {
        if let Err(e) = x.set_mapped(true) {
            tracing::warn!("mapping an X11 window: {e}");
            return;
        }
        let window = ReikaWindow::new_x11(x.clone(), &self.theme);
        if let Some(output) = self.borderless_output(&x) {
            tracing::info!(
                output = output.name(),
                title = x.title(),
                "borderless X11 window treated as fullscreen"
            );
            window.data().desk = self.desks[self.current_desk].id;
            self.space.map_element(
                window.clone(),
                self.space.output_geometry(&output).unwrap_or_default().loc,
                false,
            );
            self.fullscreen(&window, Some(output));
            self.focus_new(&window);
            return;
        }
        let fullscreen = x.is_fullscreen();
        self.map_window(window.clone());
        if fullscreen {
            self.x11_fullscreen(&window, &x);
        }
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, x: X11Surface) {
        // Menus and tooltips: where the X server put them, on top, no frame,
        // no focus. (Surface-relative geometry is always at 0, 0.)
        let loc = x.last_configure().loc;
        tracing::debug!(
            title = x.title(),
            class = x.class(),
            geometry = ?x.last_configure(),
            "X11 override-redirect window mapped"
        );
        let window = ReikaWindow::new_x11(x, &self.theme);
        self.space.map_element(window, loc, false);
        self.needs_redraw = true;
    }

    fn unmapped_window(&mut self, _xwm: XwmId, x: X11Surface) {
        if let Some(window) = self.x11_window(&x) {
            self.window_destroyed(&window);
        }
        if !x.is_override_redirect() {
            let _ = x.set_mapped(false);
        }
    }

    fn destroyed_window(&mut self, _xwm: XwmId, x: X11Surface) {
        if let Some(window) = self.x11_window(&x) {
            self.window_destroyed(&window);
        }
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        x: X11Surface,
        req_x: Option<i32>,
        req_y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        let Some(window) = self.x11_window(&x) else {
            // Not mapped yet: let it have what it asks for; placement happens at map.
            let mut geo = x.last_configure();
            if let Some(v) = req_x {
                geo.loc.x = v;
            }
            if let Some(v) = req_y {
                geo.loc.y = v;
            }
            if let Some(v) = w {
                geo.size.w = v as i32;
            }
            if let Some(v) = h {
                geo.size.h = v as i32;
            }
            let _ = x.configure(geo);
            return;
        };
        if window.is_fullscreen() || window.is_maximized() {
            // Keep the size the compositor gave; tell the client again.
            if let Some(loc) = self.window_location(&window) {
                self.place(&window, loc);
            }
            return;
        }
        // Mapped windows may resize themselves but not move.
        let mut size = window.client_geometry().size;
        if let Some(v) = w {
            size.w = v as i32;
        }
        if let Some(v) = h {
            size.h = v as i32;
        }
        window.set_pending_size(Some(size));
        if let Some(loc) = self.window_location(&window) {
            self.place(&window, loc);
        }
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        x: X11Surface,
        geometry: Rectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
        // Override-redirect windows place themselves.
        if x.is_override_redirect()
            && let Some(window) = self.x11_window(&x)
        {
            self.set_window_location(&window, geometry.loc);
            self.needs_redraw = true;
        }
    }

    fn maximize_request(&mut self, _xwm: XwmId, x: X11Surface) {
        if let Some(window) = self.x11_window(&x) {
            if !x.is_maximized() {
                self.forget_home(&window);
            }
            self.maximize(&window);
        }
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, x: X11Surface) {
        if let Some(window) = self.x11_window(&x) {
            if x.is_maximized() {
                self.forget_home(&window);
            }
            self.unmaximize(&window);
        }
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, x: X11Surface) {
        if let Some(window) = self.x11_window(&x) {
            self.x11_fullscreen(&window, &x);
        }
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, x: X11Surface) {
        if let Some(window) = self.x11_window(&x) {
            self.unfullscreen(&window);
        }
    }

    fn fullscreen_monitors_request(
        &mut self,
        _xwm: XwmId,
        x: X11Surface,
        monitors: [Rectangle<i32, Logical>; 4],
    ) {
        // Edges, in order: top, bottom, left, right.
        let [top, bottom, left, right] = monitors;
        let x0 = left.loc.x;
        let y0 = top.loc.y;
        let span = Rectangle::new(
            (x0, y0).into(),
            (right.loc.x + right.size.w - x0, bottom.loc.y + bottom.size.h - y0).into(),
        );
        tracing::info!(?span, title = x.title(), "_NET_WM_FULLSCREEN_MONITORS");
        let data = x
            .user_data()
            .get_or_insert(|| std::cell::Cell::new(X11Data::default()));
        data.set(X11Data {
            fullscreen_span: Some(span),
        });
        if let Some(window) = self.x11_window(&x)
            && window.is_fullscreen()
        {
            self.x11_fullscreen(&window, &x);
        }
    }

    fn minimize_request(&mut self, _xwm: XwmId, x: X11Surface) {
        if let Some(window) = self.x11_window(&x) {
            self.minimize(&window);
        }
    }

    fn unminimize_request(&mut self, _xwm: XwmId, x: X11Surface) {
        // The focus as in `active_window_request`, but also when nothing
        // has it: games minimize and restore their only window.
        let Some(window) = self.x11_window(&x) else { return };
        if !self.minimized.contains(&window) {
            return;
        }
        if !self.is_locked() && self.keyboard_focus().is_none_or(|f| f.x11().is_some()) {
            self.unminimize(&window);
        } else {
            self.unminimize_behind(&window);
            window.data().urgent = true;
            tracing::info!(
                title = x.title(),
                "X11 window restored without the focus; marked urgent"
            );
        }
    }

    fn resize_request(&mut self, _xwm: XwmId, x: X11Surface, _button: u32, edge: X11ResizeEdge) {
        let Some(window) = self.x11_window(&x) else { return };
        let Some(start) = self.seat.get_pointer().and_then(|p| p.grab_start_data()) else {
            return;
        };
        self.start_resize(&window, x11_edge(edge), start, SERIAL_COUNTER.next_serial());
    }

    fn move_request(&mut self, _xwm: XwmId, x: X11Surface, _button: u32) {
        let Some(window) = self.x11_window(&x) else { return };
        let Some(start) = self.seat.get_pointer().and_then(|p| p.grab_start_data()) else {
            return;
        };
        self.start_move(&window, start, SERIAL_COUNTER.next_serial());
    }

    fn active_window_request(
        &mut self,
        _xwm: XwmId,
        x: X11Surface,
        _serial: u32,
        _current: Option<X11Surface>,
    ) {
        // X11 programs may move focus among their own windows, or when an
        // X11 window already has it; otherwise they only ask for attention.
        // Not for menus: SDL asks for one it raises (Steam's clicked menus).
        let Some(window) = self.x11_window(&x) else { return };
        if window.is_override_redirect() {
            return;
        }
        let focus_is_x11 = self.keyboard_focus().is_some_and(|f| f.x11().is_some());
        if focus_is_x11 && self.may_take_focus(&window) {
            self.activate(&window);
        } else {
            window.data().urgent = true;
            tracing::info!(title = x.title(), "X11 activation request marked urgent");
        }
    }

    fn allow_selection_access(&mut self, _xwm: XwmId, _selection: SelectionTarget) -> bool {
        // Only while an X11 window has the keyboard.
        self.keyboard_focus().is_some_and(|f| f.x11().is_some())
    }

    fn send_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_type: String, fd: OwnedFd) {
        let result = match selection {
            SelectionTarget::Clipboard => {
                request_data_device_client_selection(&self.seat, mime_type, fd).map_err(|e| e.to_string())
            }
            SelectionTarget::Primary => {
                request_primary_client_selection(&self.seat, mime_type, fd).map_err(|e| e.to_string())
            }
        };
        if let Err(e) = result {
            tracing::warn!(?selection, "passing a selection to X11: {e}");
        }
    }

    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        self.x11_selections += 1;
        let id = self.x11_selections;
        match selection {
            SelectionTarget::Clipboard => {
                set_data_device_selection(&self.display_handle, &self.seat, mime_types, id)
            }
            SelectionTarget::Primary => {
                set_primary_selection(&self.display_handle, &self.seat, mime_types, id)
            }
        }
    }

    fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
        match selection {
            SelectionTarget::Clipboard => {
                if current_data_device_selection_userdata(&self.seat).is_some() {
                    clear_data_device_selection(&self.display_handle, &self.seat);
                }
            }
            SelectionTarget::Primary => {
                if current_primary_selection_userdata(&self.seat).is_some() {
                    clear_primary_selection(&self.display_handle, &self.seat);
                }
            }
        }
    }

    fn disconnected(&mut self, _xwm: XwmId) {
        tracing::warn!("X11 window manager disconnected");
        self.xwm = None;
        self.xdisplay = None;
        self.x11_work_area = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn work_area_spans_outputs_less_their_panels() {
        // Side by side, a bottom panel on each.
        let outputs = [
            (rect(0, 0, 2560, 1440), rect(0, 0, 2560, 1396)),
            (rect(2560, 0, 2560, 1440), rect(2560, 0, 2560, 1396)),
        ];
        assert_eq!(work_area(&outputs), Some([0, 0, 5120, 1396]));
        // A left panel on the left output only; a top panel on the right one.
        let outputs = [
            (rect(0, 0, 1920, 1080), rect(48, 0, 1872, 1080)),
            (rect(1920, 0, 1920, 1080), rect(1920, 30, 1920, 1050)),
        ];
        assert_eq!(work_area(&outputs), Some([48, 30, 3792, 1050]));
        assert_eq!(work_area(&[]), None);
    }
}
