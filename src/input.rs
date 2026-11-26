// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Keyboard and pointer input from any backend.

use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent, InputTime,
        KeyState, KeyboardKeyEvent, Keycode, PointerAxisEvent, PointerButtonEvent,
    },
    input::{
        keyboard::{FilterResult, ModifiersState, keysyms},
        pointer::{AxisFrame, ButtonEvent, GrabStartData, MotionEvent},
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, SERIAL_COUNTER},
};

use crate::{
    shell::{FramePart, Hit, ReikaWindow},
    state::Reika,
};

pub const BTN_LEFT: u32 = 0x110;

/// Longest gap between the presses of a double click on a title bar.
const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(400);

/// What the pointer is over: a client surface with its origin, or a window's frame part.
type PointerTarget = (
    Option<(WlSurface, Point<f64, Logical>)>,
    Option<(ReikaWindow, FramePart)>,
);

/// Compositor actions bound to keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    /// Next window in most-recently-used order (Alt+Tab), or previous.
    Switch {
        backward: bool,
    },
    CloseWindow,
    /// Development: quit the compositor (Ctrl+Alt+Backspace).
    Quit,
}

impl Reika {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        match event {
            InputEvent::Keyboard { event } => {
                self.keyboard_key(event.key_code(), event.state(), Event::time(&event))
            }
            InputEvent::PointerMotionAbsolute { event } => {
                let Some(output) = self.space.outputs().next().cloned() else {
                    return;
                };
                let geo = self.space.output_geometry(&output).unwrap_or_default();
                let pos = event.position_transformed(geo.size) + geo.loc.to_f64();
                self.pointer_motion_to(pos, Event::time(&event));
            }
            InputEvent::PointerButton { event } => {
                self.pointer_button(event.button_code(), event.state(), Event::time(&event))
            }
            InputEvent::PointerAxis { event } => self.pointer_axis::<I>(&event),
            _ => {}
        }
    }

    pub fn keyboard_key(&mut self, code: Keycode, state: KeyState, time: InputTime) {
        let serial = SERIAL_COUNTER.next_serial();
        let keyboard = self.seat.get_keyboard().expect("keyboard");
        let action = keyboard.input(self, code, state, serial, time, |data, modifiers, handle| {
            let sym = handle.modified_sym().raw();
            if state == KeyState::Released {
                // Releasing Alt ends a window switch.
                if data.switcher.is_some() && !modifiers.alt {
                    return FilterResult::Intercept(None);
                }
                return FilterResult::Forward;
            }
            match binding(modifiers, sym) {
                Some(action) => FilterResult::Intercept(Some(action)),
                None => FilterResult::Forward,
            }
        });
        match action {
            Some(Some(action)) => self.run_action(action),
            Some(None) => self.finish_switch(),
            None => {}
        }
    }

    fn run_action(&mut self, action: Action) {
        tracing::debug!(?action, "binding");
        match action {
            Action::Switch { backward } => self.switch_step(backward),
            Action::CloseWindow => {
                if let Some(window) = self.focused_window() {
                    self.close(&window);
                }
            }
            Action::Quit => self.loop_signal.stop(),
        }
    }

    /// Alt+Tab: steps through every window in most-recently-used order,
    /// minimized ones included. Mapped windows are focused as the switcher
    /// passes them; the order is committed when Alt is released, and a
    /// minimized window is restored then.
    fn switch_step(&mut self, backward: bool) {
        let count = self.focus_order.len();
        if count == 0 {
            return;
        }
        let current = self.switcher.unwrap_or(0);
        let next = if backward {
            (current + count - 1) % count
        } else {
            (current + 1) % count
        };
        self.switcher = Some(next);
        let window = self.focus_order[next].clone();
        if !self.minimized.contains(&window) {
            self.raise(&window);
            self.focus_window(Some(&window), SERIAL_COUNTER.next_serial());
        }
    }

    fn finish_switch(&mut self) {
        let Some(index) = self.switcher.take() else { return };
        if let Some(window) = self.focus_order.get(index).cloned() {
            self.activate(&window);
        }
    }

    /// Moves the pointer; frames take the pointer away from clients.
    pub fn pointer_motion_to(&mut self, pos: Point<f64, Logical>, time: InputTime) {
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.seat.get_pointer().expect("pointer");
        let (under, frame) = self.pointer_target(pos);
        self.set_frame_hover(frame);
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location: pos,
                serial,
                time,
            },
        );
        pointer.frame(self);
        // The compositor draws the cursor in every backend.
        self.needs_redraw = true;
    }

    /// The client surface under a point, or the frame part of a window there.
    fn pointer_target(&self, pos: Point<f64, Logical>) -> PointerTarget {
        let (window, origin) = match self.hit(pos) {
            None => return (None, None),
            Some(Hit::Layer { surface, .. }) => return (surface, None),
            Some(Hit::Window { window, origin }) => (window, origin),
        };
        let local = pos - origin.to_f64();
        if let Some(part) = window.frame_part(local) {
            return (None, Some((window, part)));
        }
        let surface = window
            .0
            .surface_under(local, smithay::desktop::WindowSurfaceType::ALL)
            .map(|(surface, loc)| (surface, (loc + origin).to_f64()));
        (surface, None)
    }

    fn set_frame_hover(&mut self, hover: Option<(ReikaWindow, FramePart)>) {
        if self.frame_hover == hover {
            return;
        }
        if let Some((old, _)) = self.frame_hover.take() {
            old.data().hover = None;
        }
        if let Some((window, part)) = &hover {
            window.data().hover = Some(*part);
        }
        self.frame_hover = hover;
        self.needs_redraw = true;
    }

    pub fn pointer_button(&mut self, button: u32, state: ButtonState, time: InputTime) {
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.seat.get_pointer().expect("pointer");
        let pos = pointer.current_location();

        if state == ButtonState::Pressed {
            self.last_button_serial = Some(serial);
            self.dismiss_popups_outside(pos);
        }
        if state == ButtonState::Pressed && !pointer.is_grabbed() {
            match self.hit(pos) {
                Some(Hit::Window { window, .. }) => {
                    self.raise(&window);
                    if !window.is_activated() || !self.wl_focus_is(&window) {
                        self.focus_window(Some(&window), serial);
                    }
                }
                Some(Hit::Layer { layer, .. }) => {
                    // A panel that takes the keyboard gets it on a click;
                    // one that never does leaves focus alone. Never raises windows.
                    use smithay::wayland::shell::wlr_layer::KeyboardInteractivity;
                    if layer.cached_state().keyboard_interactivity != KeyboardInteractivity::None {
                        self.set_keyboard_focus(Some(layer.wl_surface().clone().into()));
                    }
                }
                None => self.focus_window(None, serial),
            }
            if let Some((window, part)) = self.frame_hover.clone() {
                self.frame_pressed = Some((window.clone(), part));
                let start = GrabStartData {
                    focus: None,
                    button,
                    location: pos,
                };
                pointer.button(
                    self,
                    &ButtonEvent {
                        button,
                        state,
                        serial,
                        time,
                    },
                );
                pointer.frame(self);
                if button == BTN_LEFT {
                    match part {
                        FramePart::Title => {
                            // A second press within the double-click time toggles maximize.
                            let now = std::time::Instant::now();
                            let double = self
                                .last_title_press
                                .take()
                                .is_some_and(|(w, at)| w == window && now.duration_since(at) < DOUBLE_CLICK);
                            if double {
                                self.toggle_maximize(&window);
                            } else {
                                self.last_title_press = Some((window.clone(), now));
                                self.start_move(&window, start, serial);
                            }
                        }
                        FramePart::Edge(edges) => self.start_resize(&window, edges, start, serial),
                        _ => {}
                    }
                }
                return;
            }
        }

        pointer.button(
            self,
            &ButtonEvent {
                button,
                state,
                serial,
                time,
            },
        );
        pointer.frame(self);

        if state == ButtonState::Released {
            // Title bar buttons act on release over the button they were pressed on.
            let pressed = self.frame_pressed.take();
            if button == BTN_LEFT
                && let Some((window, part)) = pressed
                && self.frame_hover.as_ref() == Some(&(window.clone(), part))
            {
                match part {
                    FramePart::Close => self.close(&window),
                    FramePart::Maximize => self.toggle_maximize(&window),
                    FramePart::Minimize => self.minimize(&window),
                    _ => {}
                }
            }
        }
    }

    fn pointer_axis<I: InputBackend>(&mut self, event: &I::PointerAxisEvent) {
        let source = event.source();
        let mut frame = AxisFrame::new(Event::time(event)).source(source);
        for axis in [Axis::Horizontal, Axis::Vertical] {
            let v120 = event.amount_v120(axis);
            let amount = event
                .amount(axis)
                .unwrap_or_else(|| v120.unwrap_or(0.0) * 15.0 / 120.0);
            if amount != 0.0 {
                frame = frame.value(axis, amount);
                if let Some(v120) = v120 {
                    frame = frame.v120(axis, v120 as i32);
                }
            } else if source == AxisSource::Finger && event.amount(axis) == Some(0.0) {
                frame = frame.stop(axis);
            }
        }
        let pointer = self.seat.get_pointer().expect("pointer");
        pointer.axis(self, frame);
        pointer.frame(self);
    }
}

fn binding(modifiers: &ModifiersState, sym: u32) -> Option<Action> {
    let m = (modifiers.ctrl, modifiers.alt, modifiers.shift, modifiers.logo);
    match (m, sym) {
        ((false, true, false, false), keysyms::KEY_Tab) => Some(Action::Switch { backward: false }),
        ((false, true, true, false), keysyms::KEY_ISO_Left_Tab | keysyms::KEY_Tab) => {
            Some(Action::Switch { backward: true })
        }
        ((false, true, false, false), keysyms::KEY_F4) => Some(Action::CloseWindow),
        ((true, true, false, false), keysyms::KEY_BackSpace) => Some(Action::Quit),
        _ => None,
    }
}
