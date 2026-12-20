// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Touchscreens.
//!
//! - **Which output:** a touchscreen covers the output `[touchscreen]
//!   output` names (a connector or "make model", with * and ?), else the
//!   laptop panel, else the first output.
//! - **Touches on programs and panels** go to them through `wl_touch`; the
//!   first finger down raises and focuses what it touches, as a click does,
//!   and closes popups elsewhere.
//! - **Touches on window frames** act as the left button there, so a finger
//!   moves and snaps windows by the title bar, resizes by the edges, and
//!   presses the title bar buttons; a double tap on the title bar maximizes.
//!   The same goes for programs that draw their own title bar and ask to be
//!   moved or resized from a touch: the touch leaves the program and drives
//!   the move.
//! - The seat has touch only while a touchscreen is connected, so programs
//!   do not offer touch layouts without one.

use smithay::{
    backend::input::{ButtonState, InputTime, TouchSlot},
    input::touch::{DownEvent, MotionEvent, UpEvent},
    output::Output,
    utils::{Logical, Point, SERIAL_COUNTER},
};

use crate::{input::BTN_LEFT, state::Reika};

impl Reika {
    /// The output a touchscreen covers.
    pub fn touch_output(&self) -> Option<Output> {
        let pattern = self.settings.touchscreen.output.trim();
        let names = |o: &Output| {
            let p = o.physical_properties();
            [o.name(), format!("{} {}", p.make, p.model)]
        };
        let outputs: Vec<Output> = self.space.outputs().cloned().collect();
        if !pattern.is_empty()
            && let Some(o) = outputs
                .iter()
                .find(|o| names(o).iter().any(|n| crate::config::glob(pattern, n.trim())))
        {
            return Some(o.clone());
        }
        let internal = |o: &&Output| ["eDP", "LVDS", "DSI"].iter().any(|p| o.name().starts_with(p));
        outputs.iter().find(internal).or(outputs.first()).cloned()
    }

    /// A position on the touchscreen (0 to 1 each way) in compositor space.
    pub fn touch_position(
        &self,
        transform: impl Fn(smithay::utils::Size<i32, Logical>) -> Point<f64, Logical>,
    ) -> Option<Point<f64, Logical>> {
        let output = self.touch_output()?;
        let geo = self.space.output_geometry(&output)?;
        Some(transform(geo.size) + geo.loc.to_f64())
    }

    pub fn touch_down(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: InputTime) {
        let Some(touch) = self.seat.get_touch() else {
            return;
        };
        self.activity(true);
        let serial = SERIAL_COUNTER.next_serial();
        self.meta_tap = false;
        self.touch_points.insert(slot, pos);
        self.hide_cursor_for_touch();
        let (under, frame) = self.pointer_target(pos);
        if frame.is_some() && self.touch_pointer.is_none() {
            self.save_pointer_for_touch();
            self.touch_pointer = Some(slot);
            self.pointer_motion_to(pos, time);
            self.pointer_button(BTN_LEFT, ButtonState::Pressed, time);
            return;
        }
        self.dismiss_popups_outside(pos);
        if !touch.is_grabbed() {
            self.focus_at(pos, serial);
        }
        self.last_button_serial = Some(serial);
        self.touch_frame_pending = true;
        touch.down(
            self,
            under,
            &DownEvent {
                slot,
                location: pos,
                serial,
                time,
            },
        );
    }

    pub fn touch_motion(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: InputTime) {
        let Some(touch) = self.seat.get_touch() else {
            return;
        };
        self.activity(true);
        self.touch_points.insert(slot, pos);
        if self.touch_pointer == Some(slot) {
            self.pointer_motion_to(pos, time);
            return;
        }
        if self.dnd_touch == Some(slot) {
            self.move_dragged_window(pos);
            self.needs_redraw = true;
        }
        let under = self.pointer_target(pos).0;
        self.touch_frame_pending = true;
        touch.motion(
            self,
            under,
            &MotionEvent {
                slot,
                location: pos,
                time,
            },
        );
    }

    pub fn touch_up(&mut self, slot: TouchSlot, time: InputTime) {
        let Some(touch) = self.seat.get_touch() else {
            return;
        };
        self.activity(false);
        self.touch_points.remove(&slot);
        if self.touch_pointer == Some(slot) {
            self.touch_pointer = None;
            self.pointer_button(BTN_LEFT, ButtonState::Released, time);
            return;
        }
        let serial = SERIAL_COUNTER.next_serial();
        self.touch_frame_pending = true;
        touch.up(self, &UpEvent { slot, serial, time });
    }

    /// Ends a frame of touch events, if any went to programs since the last
    /// (frames of a finger working a window frame have none).
    pub fn touch_frame(&mut self) {
        if let Some(touch) = self.seat.get_touch()
            && std::mem::take(&mut self.touch_frame_pending)
        {
            touch.frame(self);
        }
    }

    fn hide_cursor_for_touch(&mut self) {
        if !self.cursor_hidden {
            self.cursor_hidden = true;
            self.needs_redraw = true;
        }
    }

    /// Remembers where the pointer was before a finger takes it, once.
    fn save_pointer_for_touch(&mut self) {
        if self.pointer_before_touch.is_none() {
            let pointer = self.seat.get_pointer().expect("pointer");
            self.pointer_before_touch = Some(pointer.current_location());
        }
    }

    /// The mouse or touchpad is used again: the cursor shows, where it was
    /// before a touch moved the pointer (as KDE has it).
    pub fn pointer_back(&mut self) {
        if std::mem::take(&mut self.cursor_hidden) {
            self.needs_redraw = true;
        }
        if self.touch_pointer.is_none()
            && let Some(pos) = self.pointer_before_touch.take()
        {
            self.pointer_motion_to(pos, InputTime::now());
        }
    }

    pub fn touch_cancel(&mut self) {
        let Some(touch) = self.seat.get_touch() else {
            return;
        };
        // Smithay sends a cancel only within a frame: motions open one.
        let points: Vec<_> = self.touch_points.iter().map(|(s, p)| (*s, *p)).collect();
        for (slot, location) in points {
            if self.touch_pointer != Some(slot) {
                let under = self.pointer_target(location).0;
                let time = InputTime::now();
                touch.motion(self, under, &MotionEvent { slot, location, time });
            }
        }
        touch.cancel(self);
        self.touch_frame_pending = false;
        self.touch_points.clear();
        if self.touch_pointer.take().is_some() {
            self.pointer_button(BTN_LEFT, ButtonState::Released, InputTime::now());
        }
    }

    /// A program asked to be moved or resized from a touch (its own title
    /// bar): the touch leaves the program and drives the pointer, and the
    /// pointer grab that follows ends when the finger lifts. Returns where
    /// the grab starts, or `None` when the serial is not a touch of the
    /// program's.
    pub fn take_touch_for_grab(
        &mut self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
        serial: smithay::utils::Serial,
    ) -> Option<smithay::input::pointer::GrabStartData<Reika>> {
        use smithay::reexports::wayland_server::Resource;
        let touch = self.seat.get_touch()?;
        if !touch.has_grab(serial) || self.touch_pointer.is_some() {
            return None;
        }
        let start = touch.grab_start_data()?;
        let (focus, _) = start.focus.as_ref()?;
        if !focus.id().same_client_as(&surface.id()) {
            return None;
        }
        let pos = self
            .touch_points
            .get(&start.slot)
            .copied()
            .unwrap_or(start.location);
        self.save_pointer_for_touch();
        // Smithay sends a cancel only within a frame: a motion opens one.
        touch.motion(
            self,
            start.focus.clone(),
            &MotionEvent {
                slot: start.slot,
                location: pos,
                time: InputTime::now(),
            },
        );
        touch.cancel(self);
        self.touch_pointer = Some(start.slot);
        self.pointer_motion_to(pos, InputTime::now());
        Some(smithay::input::pointer::GrabStartData {
            focus: None,
            button: BTN_LEFT,
            location: pos,
        })
    }

    /// Touchscreens came or went: the seat offers touch while there is one.
    pub fn set_touch_available(&mut self, available: bool) {
        match (available, self.seat.get_touch().is_some()) {
            (true, false) => {
                self.seat.add_touch();
            }
            (false, true) => {
                self.touch_cancel();
                self.seat.remove_touch();
            }
            _ => {}
        }
    }
}
