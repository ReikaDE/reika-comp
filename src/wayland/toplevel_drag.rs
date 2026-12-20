// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `xdg_toplevel_drag_v1`: a window that follows the pointer (or finger)
//! during a drag and drop. Browsers move tabs between windows with it.
//!
//! The program ties a drag's data source to a window, before or during the
//! drag. That window is moved as by its title bar, with the snap zones at the
//! screen's edges, but is not a target of the drag: what is below it is.

use std::{
    any::Any,
    os::fd::OwnedFd,
    sync::{Arc, Mutex, MutexGuard},
};

use smithay::{
    desktop::space::SpaceElement,
    input::dnd::{DndAction, Source, SourceMetadata},
    reexports::{
        wayland_protocols::xdg::toplevel_drag::v1::server::{
            xdg_toplevel_drag_manager_v1::{self, XdgToplevelDragManagerV1},
            xdg_toplevel_drag_v1::{self, XdgToplevelDragV1},
        },
        wayland_server::{
            Client, DataInit, DisplayHandle, New, Resource,
            backend::ClientId,
            protocol::{wl_data_source::WlDataSource, wl_surface::WlSurface},
        },
    },
    utils::{IsAlive, Logical, Point},
    wayland::{Dispatch2, GlobalDispatch2},
};

use crate::{
    shell::{ReikaWindow, Zone},
    state::Reika,
};

pub struct DragGlobal;
pub struct ManagerData;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Waiting,
    Dragging,
    Ended,
}

#[derive(Debug)]
struct Inner {
    phase: Phase,
    /// The window's surface, and where the pointer is in its geometry.
    attached: Option<(WlSurface, Point<i32, Logical>)>,
}

/// One `xdg_toplevel_drag_v1`.
#[derive(Debug, Clone)]
pub struct ToplevelDrag {
    source: WlDataSource,
    inner: Arc<Mutex<Inner>>,
}

impl ToplevelDrag {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().expect("toplevel drag")
    }
}

/// The drags that programs have prepared, and the one in progress.
#[derive(Debug, Default)]
pub struct ToplevelDrags {
    all: Vec<ToplevelDrag>,
    current: Option<ToplevelDrag>,
    /// Where the pointer or finger is.
    at: Point<f64, Logical>,
}

/// The data source of a drag that can move a window. Smithay cancels a
/// source that is let go of where nothing takes it, the same as when the
/// drag is broken off. For a window that is a place like any other, so the
/// program must hear of the drop (Chromium puts a tab back if it does not).
pub struct DragSource(ToplevelDrag);

impl DragSource {
    pub fn drag(&self) -> ToplevelDrag {
        self.0.clone()
    }
}

impl IsAlive for DragSource {
    fn alive(&self) -> bool {
        self.0.source.alive()
    }
}

impl Source for DragSource {
    fn is_client_local(&self, target: &dyn Any) -> bool {
        self.0.source.is_client_local(target)
    }
    fn metadata(&self) -> Option<SourceMetadata> {
        self.0.source.metadata()
    }
    fn accepted(&self, mime_type: Option<String>) {
        self.0.source.accepted(mime_type);
    }
    fn choose_action(&self, action: DndAction) {
        self.0.source.choose_action(action);
    }
    fn send(&self, mime_type: &str, fd: OwnedFd) {
        Source::send(&self.0.source, mime_type, fd);
    }
    fn drop_performed(&self) {
        self.0.source.drop_performed();
    }
    /// Sent when the drag ends, where it is known if this was a drop.
    fn cancel(&self) {
        self.0.inner().phase = Phase::Ended;
    }
    fn finished(&self) {
        self.0.source.finished();
    }
}

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<Reika, XdgToplevelDragManagerV1, _>(1, DragGlobal);
}

impl Reika {
    /// The source to use for a drag, if it can move a window.
    pub fn toplevel_drag_source<S: Source>(&self, source: &S) -> Option<DragSource> {
        let source = (source as &dyn Any).downcast_ref::<WlDataSource>()?;
        let drag = self.toplevel_drags.all.iter().find(|d| d.source == *source)?;
        drag.inner().phase = Phase::Dragging;
        Some(DragSource(drag.clone()))
    }

    /// The drag has started, with the pointer or finger at `at` (after a
    /// drag that it took the place of has ended), or could not.
    pub fn begin_toplevel_drag(&mut self, drag: ToplevelDrag, at: Point<f64, Logical>) {
        if drag.inner().phase == Phase::Ended {
            Source::cancel(&drag.source);
            return;
        }
        self.toplevel_drags.current = Some(drag);
        self.toplevel_drags.at = at;
        self.take_dragged_window();
        self.move_dragged_window(at);
    }

    /// The window that the current drag moves, mapped or not.
    pub fn dragged_window(&self) -> Option<ReikaWindow> {
        let surface = self.toplevel_drags.current.as_ref()?.inner().attached.clone()?.0;
        self.find_window(&surface)
    }

    /// Where the dragged window's frame belongs now.
    pub fn dragged_location(&self, window: &ReikaWindow) -> Option<Point<i32, Logical>> {
        let (surface, mut offset) = self.toplevel_drags.current.as_ref()?.inner().attached.clone()?;
        if window.wl_surface().as_ref() != Some(&surface) {
            return None;
        }
        // A window that got smaller (no longer maximized) stays in reach.
        let width = window.client_geometry().size.w;
        if width > 0 {
            offset.x = offset.x.min(width - 1);
        }
        let at = self.toplevel_drags.at.to_i32_round();
        Some(at - offset - window.frame_offset())
    }

    /// A mapped window joins the drag: on top, and at its own size.
    fn take_dragged_window(&mut self) {
        let Some(window) = self.dragged_window() else {
            return;
        };
        if self.space.element_location(&window).is_none() {
            return;
        }
        self.forget_home(&window);
        if window.is_fullscreen() {
            self.unfullscreen(&window);
        }
        if window.is_maximized() || window.data().snap.is_some() {
            self.restore_window(&window);
        }
        window.data().anim = None;
        self.raise(&window);
    }

    /// The pointer or finger of the drag is at `at`.
    pub fn move_dragged_window(&mut self, at: Point<f64, Logical>) {
        if self.toplevel_drags.current.is_none() {
            return;
        }
        let moved = self.toplevel_drags.at != at;
        self.toplevel_drags.at = at;
        let window = self
            .dragged_window()
            .filter(|w| self.space.element_location(w).is_some());
        let Some(window) = window else {
            self.moving = None;
            self.snap_preview = None;
            return;
        };
        if let Some(loc) = self.dragged_location(&window) {
            self.place(&window, loc);
        }
        self.snap_preview = if moved { self.zone_at(at) } else { None };
        self.moving = Some(window);
    }

    /// The window is gone, or is not shown any more.
    pub fn detach_dragged_window(&mut self, window: &ReikaWindow) {
        if self.dragged_window().as_ref() != Some(window) {
            return;
        }
        if let Some(drag) = &self.toplevel_drags.current {
            drag.inner().attached = None;
        }
        self.moving = None;
        self.snap_preview = None;
    }

    /// The drag is over: let go of (`dropped`), or broken off.
    pub fn end_toplevel_drag(&mut self, dropped: bool) {
        let Some(drag) = self.toplevel_drags.current.clone() else {
            return;
        };
        let window = self.dragged_window();
        let zone = self.snap_preview.take().filter(|_| dropped);
        self.toplevel_drags.current = None;
        self.moving = None;
        // Cancelled by Smithay: nothing took it.
        let refused = std::mem::replace(&mut drag.inner().phase, Phase::Ended) == Phase::Ended;
        if refused && drag.source.alive() {
            if dropped {
                drag.source.drop_performed();
            }
            Source::cancel(&drag.source);
        }
        if let (Some(window), Some((output, zone))) = (window, zone) {
            match zone {
                Zone::Snap(snap) => self.snap_window(&window, snap, Some(output)),
                Zone::Maximize => self.maximize(&window),
            }
        }
        self.needs_redraw = true;
    }

    /// The top window under a point, and where it is drawn; not the one that
    /// a drag moves.
    pub fn window_for_input(&self, pos: Point<f64, Logical>) -> Option<(ReikaWindow, Point<i32, Logical>)> {
        let Some(dragged) = self.dragged_window() else {
            return self.window_under(pos);
        };
        self.space
            .elements()
            .rev()
            .filter(|w| **w != dragged)
            .find_map(|w| {
                let origin = self.space.element_location(w)? - SpaceElement::geometry(w).loc;
                let inside = SpaceElement::is_in_input_region(w, &(pos - origin.to_f64()));
                inside.then(|| (w.clone(), origin))
            })
    }
}

impl GlobalDispatch2<XdgToplevelDragManagerV1, Reika> for DragGlobal {
    fn bind(
        &self,
        _state: &mut Reika,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelDragManagerV1>,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        data_init.init(resource, ManagerData);
    }
}

impl Dispatch2<XdgToplevelDragManagerV1, Reika> for ManagerData {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        resource: &XdgToplevelDragManagerV1,
        request: xdg_toplevel_drag_manager_v1::Request,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        if let xdg_toplevel_drag_manager_v1::Request::GetXdgToplevelDrag { id, data_source } = request {
            let drags = &mut state.toplevel_drags.all;
            let used = drags.iter().any(|d| d.source == data_source);
            let drag = ToplevelDrag {
                source: data_source,
                inner: Arc::new(Mutex::new(Inner {
                    phase: Phase::Waiting,
                    attached: None,
                })),
            };
            data_init.init(id, drag.clone());
            if used {
                resource.post_error(
                    xdg_toplevel_drag_manager_v1::Error::InvalidSource,
                    "the data source already has a toplevel drag",
                );
                return;
            }
            drags.push(drag);
        }
    }
}

impl Dispatch2<XdgToplevelDragV1, Reika> for ToplevelDrag {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        resource: &XdgToplevelDragV1,
        request: xdg_toplevel_drag_v1::Request,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        match request {
            xdg_toplevel_drag_v1::Request::Attach {
                toplevel,
                x_offset,
                y_offset,
            } => {
                if self.inner().phase == Phase::Ended {
                    return;
                }
                let before = self.inner().attached.clone().map(|(s, _)| s);
                let shown = before
                    .filter(|s| s.alive())
                    .and_then(|s| state.find_window(&s))
                    .is_some_and(|w| !state.unmapped.contains(&w));
                if shown {
                    resource.post_error(
                        xdg_toplevel_drag_v1::Error::ToplevelAttached,
                        "a toplevel is already attached",
                    );
                    return;
                }
                let Some(toplevel) = state.xdg_shell_state.get_toplevel(&toplevel) else {
                    return;
                };
                self.inner().attached = Some((toplevel.wl_surface().clone(), (x_offset, y_offset).into()));
                let at = state.toplevel_drags.at;
                if self.inner().phase == Phase::Dragging {
                    state.take_dragged_window();
                    state.move_dragged_window(at);
                }
            }
            xdg_toplevel_drag_v1::Request::Destroy if self.inner().phase == Phase::Dragging => {
                resource.post_error(xdg_toplevel_drag_v1::Error::OngoingDrag, "the drag has not ended");
            }
            _ => {}
        }
    }

    fn destroyed(&self, state: &mut Reika, _client: ClientId, _resource: &XdgToplevelDragV1) {
        let same = |d: &ToplevelDrag| Arc::ptr_eq(&d.inner, &self.inner);
        state.toplevel_drags.all.retain(|d| !same(d));
    }
}
