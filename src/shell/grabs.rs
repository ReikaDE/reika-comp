// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Interactive move and resize.

use smithay::{
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
        GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
        GestureSwipeUpdateEvent, GrabStartData, MotionEvent, PointerGrab, PointerInnerHandle,
        RelativeMotionEvent,
    },
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel, wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{IsAlive, Logical, Point, Size},
};

use super::ReikaWindow;
use crate::state::Reika;

/// Smallest client size an interactive resize asks for.
const MIN_SIZE: i32 = 64;

/// Everything but motion, button, and the lifecycle forwards to the handle.
macro_rules! forward_rest {
    () => {
        fn relative_motion(
            &mut self,
            data: &mut Reika,
            handle: &mut PointerInnerHandle<'_, Reika>,
            focus: Option<(WlSurface, Point<f64, Logical>)>,
            event: &RelativeMotionEvent,
        ) {
            handle.relative_motion(data, focus, event);
        }
        fn axis(&mut self, data: &mut Reika, handle: &mut PointerInnerHandle<'_, Reika>, details: AxisFrame) {
            handle.axis(data, details);
        }
        fn frame(&mut self, data: &mut Reika, handle: &mut PointerInnerHandle<'_, Reika>) {
            handle.frame(data);
        }
        fn gesture_swipe_begin(
            &mut self,
            d: &mut Reika,
            h: &mut PointerInnerHandle<'_, Reika>,
            e: &GestureSwipeBeginEvent,
        ) {
            h.gesture_swipe_begin(d, e);
        }
        fn gesture_swipe_update(
            &mut self,
            d: &mut Reika,
            h: &mut PointerInnerHandle<'_, Reika>,
            e: &GestureSwipeUpdateEvent,
        ) {
            h.gesture_swipe_update(d, e);
        }
        fn gesture_swipe_end(
            &mut self,
            d: &mut Reika,
            h: &mut PointerInnerHandle<'_, Reika>,
            e: &GestureSwipeEndEvent,
        ) {
            h.gesture_swipe_end(d, e);
        }
        fn gesture_pinch_begin(
            &mut self,
            d: &mut Reika,
            h: &mut PointerInnerHandle<'_, Reika>,
            e: &GesturePinchBeginEvent,
        ) {
            h.gesture_pinch_begin(d, e);
        }
        fn gesture_pinch_update(
            &mut self,
            d: &mut Reika,
            h: &mut PointerInnerHandle<'_, Reika>,
            e: &GesturePinchUpdateEvent,
        ) {
            h.gesture_pinch_update(d, e);
        }
        fn gesture_pinch_end(
            &mut self,
            d: &mut Reika,
            h: &mut PointerInnerHandle<'_, Reika>,
            e: &GesturePinchEndEvent,
        ) {
            h.gesture_pinch_end(d, e);
        }
        fn gesture_hold_begin(
            &mut self,
            d: &mut Reika,
            h: &mut PointerInnerHandle<'_, Reika>,
            e: &GestureHoldBeginEvent,
        ) {
            h.gesture_hold_begin(d, e);
        }
        fn gesture_hold_end(
            &mut self,
            d: &mut Reika,
            h: &mut PointerInnerHandle<'_, Reika>,
            e: &GestureHoldEndEvent,
        ) {
            h.gesture_hold_end(d, e);
        }
        fn start_data(&self) -> &GrabStartData<Reika> {
            &self.start
        }
    };
}

/// Ends a grab when no button is held any more.
fn release_when_idle<G: PointerGrab<Reika>>(
    grab: &mut G,
    data: &mut Reika,
    handle: &mut PointerInnerHandle<'_, Reika>,
    event: &ButtonEvent,
) {
    handle.button(data, event);
    if handle.current_pressed().is_empty() {
        handle.unset_grab(grab, data, event.serial, event.time, true);
    }
}

pub struct MoveGrab {
    pub start: GrabStartData<Reika>,
    pub window: ReikaWindow,
    /// Frame location when the grab started.
    pub initial_loc: Point<i32, Logical>,
    /// A maximized or snapped window is restored once the pointer really
    /// moves, not on the press (which may be the first half of a double click).
    pub restore_on_drag: bool,
}

/// Pointer travel that turns a press on a maximized title bar into a drag.
const DRAG_THRESHOLD: f64 = 6.0;

impl PointerGrab<Reika> for MoveGrab {
    fn motion(
        &mut self,
        data: &mut Reika,
        handle: &mut PointerInnerHandle<'_, Reika>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        let mut delta = event.location - self.start.location;
        if self.restore_on_drag {
            if delta.x.hypot(delta.y) < DRAG_THRESHOLD {
                return;
            }
            // Restore under the pointer, keeping the grabbed point at the same
            // fraction of the title bar's width.
            self.restore_on_drag = false;
            let frame = data.space.element_geometry(&self.window).unwrap_or_default();
            let restored_w = self.window.data().restore.map_or(frame.size.w, |r| r.size.w + 2);
            let fraction =
                ((self.start.location.x - frame.loc.x as f64) / frame.size.w.max(1) as f64).clamp(0.0, 1.0);
            data.restore_window(&self.window);
            // It follows the pointer from here, without sliding.
            self.window.data().anim = None;
            self.initial_loc = Point::from((
                (self.start.location.x - fraction * restored_w as f64).round() as i32,
                frame.loc.y,
            ));
            delta = event.location - self.start.location;
        }
        let loc = (self.initial_loc.to_f64() + delta).to_i32_round();
        if delta != Point::default() {
            data.forget_home(&self.window);
        }
        data.place(&self.window.clone(), loc);
        // Screen edges and corners preview a snap (not before a maximized
        // window has come out).
        let preview = if self.restore_on_drag {
            None
        } else {
            data.zone_at(event.location)
        };
        if data.snap_preview != preview {
            data.snap_preview = preview;
        }
        data.needs_redraw = true;
    }

    fn button(&mut self, data: &mut Reika, handle: &mut PointerInnerHandle<'_, Reika>, event: &ButtonEvent) {
        handle.button(data, event);
        if handle.current_pressed().is_empty() {
            // Letting go over an edge or corner snaps.
            if let Some((output, zone)) = data.snap_preview.take()
                && self.window.alive()
            {
                match zone {
                    super::Zone::Snap(snap) => data.snap_window(&self.window, snap, Some(output)),
                    super::Zone::Maximize => data.maximize(&self.window),
                }
            }
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn unset(&mut self, data: &mut Reika) {
        data.grab_cursor = None;
        data.moving = None;
        data.snap_preview = None;
        data.needs_redraw = true;
        tracing::debug!(window = data.describe_window(&self.window), "move ended");
    }

    forward_rest!();
}

pub struct ResizeGrab {
    pub start: GrabStartData<Reika>,
    pub window: ReikaWindow,
    pub edges: xdg_toplevel::ResizeEdge,
    pub initial_size: Size<i32, Logical>,
    /// Frame location when the resize started.
    pub initial_loc: Point<i32, Logical>,
    pub last_size: Size<i32, Logical>,
}

impl PointerGrab<Reika> for ResizeGrab {
    fn motion(
        &mut self,
        data: &mut Reika,
        handle: &mut PointerInnerHandle<'_, Reika>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        if !self.window.alive() {
            handle.unset_grab(self, data, event.serial, event.time, true);
            return;
        }
        use xdg_toplevel::ResizeEdge as E;
        let delta = (event.location - self.start.location).to_i32_round::<i32>();
        let (mut w, mut h) = (self.initial_size.w, self.initial_size.h);
        match self.edges {
            E::Left | E::TopLeft | E::BottomLeft => w -= delta.x,
            E::Right | E::TopRight | E::BottomRight => w += delta.x,
            _ => {}
        }
        match self.edges {
            E::Top | E::TopLeft | E::TopRight => h -= delta.y,
            E::Bottom | E::BottomLeft | E::BottomRight => h += delta.y,
            _ => {}
        }
        let (min, max) = self.window.size_limits();
        let clamp =
            |v: i32, lo: i32, hi: i32| v.max(lo.max(MIN_SIZE)).min(if hi > 0 { hi } else { i32::MAX });
        let size = Size::from((clamp(w, min.w, max.w), clamp(h, min.h, max.h)));
        if size != self.last_size {
            self.last_size = size;
            data.forget_home(&self.window);
            self.window.set_pending_size(Some(size));
            self.window.send_configure();
            if self.window.x11().is_some() {
                // X11 windows move and resize in one configure: keep the
                // opposite edge in place here.
                let mut loc = self.initial_loc;
                if matches!(self.edges, E::Left | E::TopLeft | E::BottomLeft) {
                    loc.x += self.initial_size.w - size.w;
                }
                if matches!(self.edges, E::Top | E::TopLeft | E::TopRight) {
                    loc.y += self.initial_size.h - size.h;
                }
                data.place(&self.window.clone(), loc);
            }
        }
    }

    fn button(&mut self, data: &mut Reika, handle: &mut PointerInnerHandle<'_, Reika>, event: &ButtonEvent) {
        release_when_idle(self, data, handle, event);
    }

    fn unset(&mut self, data: &mut Reika) {
        data.grab_cursor = None;
        if !self.window.alive() {
            return;
        }
        if let Some(resize) = self.window.data().resize.as_mut() {
            resize.done = true;
        }
        self.window
            .set_pending_state(xdg_toplevel::State::Resizing, false);
        self.window.set_pending_size(Some(self.last_size));
        self.window.send_configure();
    }

    forward_rest!();
}
