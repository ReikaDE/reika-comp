// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Relative pointer motion, pointer locks and confinement, and touchpad
//! gestures.
//!
//! - **Relative motion** (mice and touchpads) goes to clients unchanged
//!   through `relative-pointer-v1`, accelerated and not, whether or not the
//!   pointer moves: games and 3D programs turn the view with it.
//! - **A lock or confinement** (`pointer-constraints-v1`) takes effect only
//!   for a surface of the client that has the keyboard, with the pointer
//!   over the surface and inside its region: a game in the background cannot
//!   hold the pointer, and switching away (Alt+Tab) lets it go. A locked
//!   pointer stays where it is; when the lock ends, it goes to the position
//!   the client hinted. A confined pointer slides along the region's edge.
//! - **Swipes with `[gestures] desktop-swipe` fingers** (4 by default) that
//!   end mostly sideways switch desktops: fingers to the left show the
//!   desktop to the right, as if pushing the desktops along. Every other
//!   swipe, pinch, and hold goes to the client under the pointer through
//!   `pointer-gestures-v1`.

use smithay::{
    input::pointer::{
        GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
        GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent,
        RelativeMotionEvent,
    },
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::{
        pointer_constraints::{PointerConstraint, with_pointer_constraint},
        seat::WaylandFocus,
    },
};

use smithay::backend::input::InputTime;

use crate::state::Reika;

/// Sideways distance a desktop swipe must cover, in libinput's units (about
/// logical pixels of accelerated pointer motion).
pub const DESKTOP_SWIPE_DISTANCE: f64 = 150.0;

/// The touchpad gesture in progress.
#[derive(Debug, Clone, PartialEq)]
pub enum Gesture {
    /// A desktop swipe, with the distance covered so far.
    Desktops(Point<f64, Logical>),
    /// Sent to clients.
    Swipe,
    Pinch,
    Hold,
}

/// What an active constraint on the surface under the pointer does.
enum Held {
    Free,
    Locked,
    Confined(Option<smithay::wayland::compositor::RegionAttributes>),
}

impl Reika {
    /// Relative motion from a mouse or touchpad: sent as relative motion,
    /// then moves the pointer unless a lock or confinement holds it.
    pub fn pointer_motion_relative(
        &mut self,
        delta: Point<f64, Logical>,
        delta_unaccel: Point<f64, Logical>,
        time: InputTime,
    ) {
        if delta != Point::default() || delta_unaccel != Point::default() {
            self.activity(true);
        }
        self.pointer_back();
        let pointer = self.seat.get_pointer().expect("pointer");
        let pos = pointer.current_location();
        let under = self.pointer_target(pos).0;
        let held = match &under {
            Some((surface, _)) => with_pointer_constraint(surface, &pointer, |c| match c {
                Some(c) if c.is_active() => match &*c {
                    PointerConstraint::Locked(_) => Held::Locked,
                    PointerConstraint::Confined(confined) => Held::Confined(confined.region().cloned()),
                },
                _ => Held::Free,
            }),
            None => Held::Free,
        };
        pointer.relative_motion(
            self,
            under.clone(),
            &RelativeMotionEvent {
                delta,
                delta_unaccel,
                time,
            },
        );
        let target = clamp_to_outputs(self, pos + delta);
        let new = match (held, &under) {
            (Held::Locked, _) => {
                pointer.frame(self);
                return;
            }
            (Held::Confined(region), Some((surface, origin))) => {
                let inside = |p: Point<f64, Logical>| {
                    self.pointer_target(p).0.is_some_and(|(s, _)| &s == surface)
                        && region
                            .as_ref()
                            .is_none_or(|r| r.contains((p - *origin).to_i32_floor()))
                };
                // Slides along the edge: each axis on its own when both cannot move.
                [target, (target.x, pos.y).into(), (pos.x, target.y).into()]
                    .into_iter()
                    .find(|&p| inside(p))
                    .unwrap_or(pos)
            }
            _ => target,
        };
        self.pointer_motion_to(new, time);
        self.activate_pointer_constraint();
    }

    /// Activates the constraint of the surface under the pointer, if its
    /// client has the keyboard and the pointer is in its region.
    pub fn activate_pointer_constraint(&mut self) {
        let pointer = self.seat.get_pointer().expect("pointer");
        let pos = pointer.current_location();
        let Some((surface, origin)) = self.pointer_target(pos).0 else {
            return;
        };
        if !self.keyboard_client_owns(&surface) {
            return;
        }
        with_pointer_constraint(&surface, &pointer, |c| {
            let Some(c) = c else { return };
            if c.is_active() {
                return;
            }
            let local = (pos - origin).to_i32_floor();
            if c.region().is_none_or(|r| r.contains(local)) {
                c.activate();
            }
        });
    }

    /// Ends the constraint under the pointer when its client loses the
    /// keyboard; otherwise activates it if it now may.
    pub fn update_pointer_constraint(&mut self) {
        let pointer = self.seat.get_pointer().expect("pointer");
        // Windows may have moved under a still pointer: its focus first.
        let pos = pointer.current_location();
        let under = self.pointer_target(pos).0.map(|(s, _)| s);
        if under != pointer.current_focus() {
            self.pointer_motion_to(pos, InputTime::now());
        }
        let Some(surface) = pointer.current_focus() else {
            return;
        };
        if self.keyboard_client_owns(&surface) {
            self.activate_pointer_constraint();
        } else {
            with_pointer_constraint(&surface, &pointer, |c| {
                if let Some(c) = c
                    && c.is_active()
                {
                    c.deactivate();
                }
            });
        }
    }

    fn keyboard_client_owns(&self, surface: &WlSurface) -> bool {
        let keyboard = self.seat.get_keyboard().expect("keyboard");
        let Some(focus) = keyboard.current_focus() else {
            return false;
        };
        let Some(focused) = focus.wl_surface() else {
            return false;
        };
        focused.client().is_some() && focused.client() == surface.client()
    }

    /// A lock that ended: the pointer goes where the client hinted (in the
    /// surface's coordinates), as for a game's menu after mouse look.
    pub fn pointer_lock_ended(&mut self, surface: &WlSurface, hint: Point<f64, Logical>) {
        let Some(origin) = self.surface_origin(surface).filter(|_| !self.is_locked()) else {
            return;
        };
        let pos = clamp_to_outputs(self, origin.to_f64() + hint);
        self.pointer_motion_to(pos, InputTime::now());
    }

    pub fn swipe_begin(&mut self, fingers: u32, time: InputTime) {
        self.activity(true);
        let swipe = self.settings.gestures.desktop_swipe;
        let pointer = self.seat.get_pointer().expect("pointer");
        if swipe > 0 && fingers == swipe && !self.is_locked() {
            self.gesture = Some(Gesture::Desktops(Point::default()));
            return;
        }
        self.gesture = Some(Gesture::Swipe);
        let serial = SERIAL_COUNTER.next_serial();
        pointer.gesture_swipe_begin(
            self,
            &GestureSwipeBeginEvent {
                serial,
                time,
                fingers,
            },
        );
    }

    pub fn swipe_update(&mut self, delta: Point<f64, Logical>, time: InputTime) {
        self.activity(true);
        match &mut self.gesture {
            Some(Gesture::Desktops(moved)) => *moved += delta,
            Some(Gesture::Swipe) => {
                let pointer = self.seat.get_pointer().expect("pointer");
                pointer.gesture_swipe_update(self, &GestureSwipeUpdateEvent { time, delta });
            }
            _ => {}
        }
    }

    pub fn swipe_end(&mut self, cancelled: bool, time: InputTime) {
        match self.gesture.take() {
            Some(Gesture::Desktops(moved)) => {
                let sideways = moved.x.abs() >= DESKTOP_SWIPE_DISTANCE && moved.x.abs() > moved.y.abs();
                if !cancelled
                    && sideways
                    && let Some(index) = self.desk_step(moved.x < 0.0)
                {
                    self.switch_desktop(index);
                }
            }
            Some(Gesture::Swipe) => {
                let pointer = self.seat.get_pointer().expect("pointer");
                let serial = SERIAL_COUNTER.next_serial();
                pointer.gesture_swipe_end(
                    self,
                    &GestureSwipeEndEvent {
                        serial,
                        time,
                        cancelled,
                    },
                );
            }
            _ => {}
        }
    }

    pub fn pinch_begin(&mut self, fingers: u32, time: InputTime) {
        self.activity(true);
        self.gesture = Some(Gesture::Pinch);
        let pointer = self.seat.get_pointer().expect("pointer");
        let serial = SERIAL_COUNTER.next_serial();
        pointer.gesture_pinch_begin(
            self,
            &GesturePinchBeginEvent {
                serial,
                time,
                fingers,
            },
        );
    }

    pub fn pinch_update(&mut self, delta: Point<f64, Logical>, scale: f64, rotation: f64, time: InputTime) {
        self.activity(true);
        if self.gesture == Some(Gesture::Pinch) {
            let pointer = self.seat.get_pointer().expect("pointer");
            pointer.gesture_pinch_update(
                self,
                &GesturePinchUpdateEvent {
                    time,
                    delta,
                    scale,
                    rotation,
                },
            );
        }
    }

    pub fn pinch_end(&mut self, cancelled: bool, time: InputTime) {
        if self.gesture.take() == Some(Gesture::Pinch) {
            let pointer = self.seat.get_pointer().expect("pointer");
            let serial = SERIAL_COUNTER.next_serial();
            pointer.gesture_pinch_end(
                self,
                &GesturePinchEndEvent {
                    serial,
                    time,
                    cancelled,
                },
            );
        }
    }

    pub fn hold_begin(&mut self, fingers: u32, time: InputTime) {
        self.activity(true);
        self.gesture = Some(Gesture::Hold);
        let pointer = self.seat.get_pointer().expect("pointer");
        let serial = SERIAL_COUNTER.next_serial();
        pointer.gesture_hold_begin(
            self,
            &GestureHoldBeginEvent {
                serial,
                time,
                fingers,
            },
        );
    }

    pub fn hold_end(&mut self, cancelled: bool, time: InputTime) {
        if self.gesture.take() == Some(Gesture::Hold) {
            let pointer = self.seat.get_pointer().expect("pointer");
            let serial = SERIAL_COUNTER.next_serial();
            pointer.gesture_hold_end(
                self,
                &GestureHoldEndEvent {
                    serial,
                    time,
                    cancelled,
                },
            );
        }
    }
}

/// Keeps a point on the outputs (relative motion can leave them): the
/// nearest point of the nearest output.
pub fn clamp_to_outputs(state: &Reika, pos: Point<f64, Logical>) -> Point<f64, Logical> {
    let geos: Vec<_> = state
        .space
        .outputs()
        .filter_map(|o| state.space.output_geometry(o))
        .collect();
    if geos.iter().any(|g| g.to_f64().contains(pos)) || geos.is_empty() {
        return pos;
    }
    geos.iter()
        .map(|g| {
            let g = g.to_f64();
            let x = pos.x.clamp(g.loc.x, g.loc.x + g.size.w - 1.0);
            let y = pos.y.clamp(g.loc.y, g.loc.y + g.size.h - 1.0);
            Point::from((x, y))
        })
        .min_by(|a, b| {
            let d = |p: &Point<f64, Logical>| (p.x - pos.x).hypot(p.y - pos.y);
            d(a).total_cmp(&d(b))
        })
        .unwrap_or(pos)
}
