// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Keyboard and pointer input from any backend.

use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, GestureBeginEvent, GestureEndEvent,
        GesturePinchUpdateEvent, GestureSwipeUpdateEvent, InputBackend, InputEvent, InputTime, KeyState,
        KeyboardKeyEvent, Keycode, PointerAxisEvent, PointerButtonEvent, TouchEvent,
    },
    input::{
        keyboard::{FilterResult, Keysym},
        pointer::{AxisFrame, ButtonEvent, GrabStartData, MotionEvent},
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, SERIAL_COUNTER},
};

use crate::{
    config::{Action, Mods},
    shell::{FramePart, Hit, ReikaWindow},
    state::Reika,
};

pub const BTN_LEFT: u32 = 0x110;

/// Longest gap between the presses of a double click on a title bar.
const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(400);
/// Farthest apart the presses of a double click may be, logical pixels.
const DOUBLE_CLICK_DISTANCE: f64 = 6.0;

/// What the pointer is over: a client surface with its origin, or a window's frame part.
type PointerTarget = (
    Option<(WlSurface, Point<f64, Logical>)>,
    Option<(ReikaWindow, FramePart)>,
);

impl Reika {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        match event {
            InputEvent::Keyboard { event } => {
                self.keyboard_key(event.key_code(), event.state(), Event::time(&event))
            }
            InputEvent::PointerMotion { event } => {
                // Mice and touchpads: accelerated motion, kept on the outputs.
                use smithay::backend::input::PointerMotionEvent;
                self.pointer_motion_relative(event.delta(), event.delta_unaccel(), Event::time(&event));
            }
            InputEvent::PointerMotionAbsolute { event } => {
                self.activity(true);
                self.pointer_back();
                let Some(output) = self.space.outputs().next().cloned() else {
                    return;
                };
                let geo = self.space.output_geometry(&output).unwrap_or_default();
                let pos = event.position_transformed(geo.size) + geo.loc.to_f64();
                self.pointer_motion_to(pos, Event::time(&event));
            }
            InputEvent::PointerButton { event } => {
                self.pointer_back();
                self.pointer_button(event.button_code(), event.state(), Event::time(&event))
            }
            InputEvent::PointerAxis { event } => {
                self.pointer_back();
                self.pointer_axis::<I>(&event)
            }
            InputEvent::TouchDown { event } => {
                if let Some(pos) = self.touch_position(|size| event.position_transformed(size)) {
                    self.touch_down(event.slot(), pos, Event::time(&event));
                }
            }
            InputEvent::TouchMotion { event } => {
                if let Some(pos) = self.touch_position(|size| event.position_transformed(size)) {
                    self.touch_motion(event.slot(), pos, Event::time(&event));
                }
            }
            InputEvent::TouchUp { event } => self.touch_up(event.slot(), Event::time(&event)),
            InputEvent::TouchFrame { .. } => self.touch_frame(),
            InputEvent::TouchCancel { .. } => self.touch_cancel(),
            InputEvent::GestureSwipeBegin { event } => self.swipe_begin(event.fingers(), Event::time(&event)),
            InputEvent::GestureSwipeUpdate { event } => {
                self.swipe_update(GestureSwipeUpdateEvent::delta(&event), Event::time(&event))
            }
            InputEvent::GestureSwipeEnd { event } => self.swipe_end(event.cancelled(), Event::time(&event)),
            InputEvent::GesturePinchBegin { event } => self.pinch_begin(event.fingers(), Event::time(&event)),
            InputEvent::GesturePinchUpdate { event } => self.pinch_update(
                GesturePinchUpdateEvent::delta(&event),
                event.scale(),
                event.rotation(),
                Event::time(&event),
            ),
            InputEvent::GesturePinchEnd { event } => self.pinch_end(event.cancelled(), Event::time(&event)),
            InputEvent::GestureHoldBegin { event } => self.hold_begin(event.fingers(), Event::time(&event)),
            InputEvent::GestureHoldEnd { event } => self.hold_end(event.cancelled(), Event::time(&event)),
            InputEvent::SwitchToggle { .. } => self.activity(false),
            _ => {}
        }
    }

    /// A key of a physical keyboard. One that wakes the outputs still goes
    /// where it always does: it may be the first of a password.
    pub fn keyboard_key(&mut self, code: Keycode, state: KeyState, time: InputTime) {
        self.activity(state == KeyState::Pressed);
        let keyboard = self.seat.get_keyboard().expect("keyboard");
        if std::mem::take(&mut self.virtual_keymap) {
            // A virtual keyboard typed with its own keymap: back to the configured one.
            let settings = self.keyboard_setting();
            if let Err(e) = keyboard.set_xkb_config(self, settings.xkb()) {
                tracing::warn!("restoring the keymap: {e:?}");
            }
        }
        let locked = self.is_locked();
        if locked && keyboard.is_grabbed() {
            // An input method took the keyboard again: it must not see the password.
            keyboard.unset_grab(self);
        }
        // A program that inhibits shortcuts gets every key while it has the keyboard.
        let inhibited = {
            use smithay::wayland::{
                keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitorSeat, seat::WaylandFocus,
            };
            keyboard
                .current_focus()
                .and_then(|f| f.wl_surface().map(|s| s.into_owned()))
                .and_then(|s| self.seat.keyboard_shortcuts_inhibitor_for_surface(&s))
                .is_some_and(|i| i.is_active())
        };
        let serial = SERIAL_COUNTER.next_serial();
        let mut held = Mods::default();
        let mut end_switch = false;
        let mut tap = false;
        let action = keyboard.input(self, code, state, serial, time, |data, modifiers, handle| {
            held = Mods::from(modifiers);
            // Bindings match the key on a Latin layout without modifiers, so
            // they keep working with other layouts and Shift is a modifier.
            let sym = handle
                .raw_latin_sym_or_raw_current_sym()
                .unwrap_or_else(|| handle.modified_sym());
            let is_meta = matches!(sym, Keysym::Super_L | Keysym::Super_R);
            if state == KeyState::Released {
                let m = data.switch_mods;
                if data.switcher.is_some()
                    && !(m.ctrl && held.ctrl || m.alt && held.alt || m.meta && held.meta)
                {
                    end_switch = true;
                }
                if is_meta && std::mem::take(&mut data.meta_tap) {
                    tap = true;
                }
                // The program never saw the press of a bound key.
                if let Some(i) = data.suppressed_keys.iter().position(|k| *k == code) {
                    data.suppressed_keys.swap_remove(i);
                    return FilterResult::Intercept(None);
                }
                return FilterResult::Forward;
            }
            // Ctrl+Alt+F1 to F12 switch virtual terminals before any binding,
            // so a console is always reachable.
            let raw = handle.modified_sym().raw();
            if (Keysym::XF86_Switch_VT_1.raw()..=Keysym::XF86_Switch_VT_12.raw()).contains(&raw) {
                data.suppressed_keys.push(code);
                let vt = (raw - Keysym::XF86_Switch_VT_1.raw() + 1) as i32;
                return FilterResult::Intercept(Some(Action::SwitchVt(vt)));
            }
            if inhibited {
                data.meta_tap = false;
                return FilterResult::Forward;
            }
            data.meta_tap = is_meta && !held.ctrl && !held.alt && !held.shift && !locked;
            match data.bindings.get(held, sym) {
                // While locked, only what is bound to work then. Quitting
                // would leave a console login without the lock.
                Some(action) if !locked || matches!(action, Action::SpawnLocked(_)) => {
                    data.suppressed_keys.push(code);
                    FilterResult::Intercept(Some(action.clone()))
                }
                _ => FilterResult::Forward,
            }
        });
        if locked && action.is_some() {
            // Only keys that are sent bring changed modifiers along: without
            // this, the Ctrl and Alt of the lock binding would stay down for
            // the lock program, and the password could not be typed.
            keyboard.advertise_modifier_state(self);
        }
        if let Some(Some(action)) = action {
            self.run_action(action, held);
        }
        if tap && let Some(action) = self.bindings.meta_tap.clone() {
            self.run_action(action, Mods::default());
        }
        if end_switch {
            self.finish_switch();
        }
    }

    /// Runs a bound action; `held` are the modifiers held when it was pressed.
    pub fn run_action(&mut self, action: Action, held: Mods) {
        tracing::debug!(?action, "binding");
        let changes = matches!(
            action,
            Action::Maximize | Action::Snap(_) | Action::Restore | Action::Fullscreen
        );
        if changes && let Some(window) = self.focused_window() {
            self.forget_home(&window);
        }
        match action {
            Action::Switch { backward, same_app } => {
                if self.switcher.is_none() {
                    self.switch_mods = held;
                }
                self.switch_step(backward, same_app);
            }
            Action::Close => {
                if let Some(window) = self.focused_window() {
                    self.close(&window);
                }
            }
            Action::Maximize => {
                if let Some(window) = self.focused_window() {
                    self.toggle_maximize(&window);
                }
            }
            Action::Snap(snap) => {
                if let Some(window) = self.focused_window() {
                    match snap {
                        Some(snap) => self.snap_window(&window, snap, None),
                        None if !window.pending_has(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Maximized) => {
                            self.maximize(&window)
                        }
                        None => {}
                    }
                }
            }
            Action::Restore => {
                if let Some(window) = self.focused_window() {
                    self.restore_window(&window);
                }
            }
            Action::Minimize => {
                if let Some(window) = self.focused_window() {
                    self.minimize(&window);
                }
            }
            Action::Fullscreen => {
                if let Some(window) = self.focused_window() {
                    if window.is_fullscreen() {
                        self.unfullscreen(&window);
                    } else {
                        self.fullscreen(&window, None);
                    }
                }
            }
            // A new program would have to be asked to close as well.
            Action::Spawn(command) if self.logging_out() => {
                tracing::info!(command, "not started while logging out")
            }
            Action::Spawn(command) => self.spawn_program(&command),
            Action::MoveToScreen { right } => {
                if let Some(window) = self.focused_window() {
                    self.move_to_screen(&window, right);
                }
            }
            Action::Launcher(_) if self.logging_out() => tracing::info!("no launcher while logging out"),
            Action::Launcher(fallback) => self.ask_for_launcher(fallback.as_deref()),
            Action::SpawnLocked(command) => self.spawn(&command),
            Action::Lock => self.start_locker(),
            Action::SwitchVt(vt) => self.backend.change_vt(vt),
            Action::Desktop(index) => self.switch_desktop(index),
            Action::DesktopStep { forward } => {
                if let Some(index) = self.desk_step(forward) {
                    self.switch_desktop(index);
                }
            }
            Action::MoveToDesktop(index) => {
                if let Some(window) = self.focused_window() {
                    self.move_to_desktop(&window, index);
                }
            }
            Action::MoveToDesktopStep { forward } => {
                if let (Some(window), Some(index)) = (self.focused_window(), self.desk_step(forward)) {
                    self.move_to_desktop(&window, index);
                    self.switch_desktop(index);
                    self.activate(&window);
                }
            }
            Action::Quit => self.quit(),
        }
    }

    /// The window switcher: steps through every window in most-recently-used
    /// order, minimized ones included, or only through the windows of the
    /// app the switch started from. Mapped windows are focused as the
    /// switcher passes them; the order is committed when the binding's
    /// modifiers are released, and a minimized window is restored then.
    fn switch_step(&mut self, backward: bool, same_app: bool) {
        let app = same_app
            .then(|| self.focus_order.first().map(|w| w.app_id()))
            .flatten();
        let candidates: Vec<usize> = (0..self.focus_order.len())
            .filter(|&i| app.as_ref().is_none_or(|a| &self.focus_order[i].app_id() == a))
            .collect();
        if candidates.is_empty() {
            return;
        }
        let current = self.switcher.unwrap_or(0);
        let pos = candidates.iter().position(|&i| i == current).unwrap_or(0);
        let count = candidates.len();
        let next = if backward {
            candidates[(pos + count - 1) % count]
        } else {
            candidates[(pos + 1) % count]
        };
        self.switcher = Some(next);
        let window = self.focus_order[next].clone();
        // Minimized windows and those on other desktops come back when the switch ends.
        if self.space.elements().any(|w| w == &window) {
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
        if self.dnd_touch.is_none() {
            self.move_dragged_window(pos);
        }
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
    pub fn pointer_target(&self, pos: Point<f64, Logical>) -> PointerTarget {
        let (window, origin) = match self.hit(pos) {
            None => return (None, None),
            Some(Hit::Lock { surface, origin } | Hit::Candidates { surface, origin }) => {
                return (Some((surface, origin)), None);
            }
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

    pub(crate) fn set_frame_hover(&mut self, hover: Option<(ReikaWindow, FramePart)>) {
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

    /// A press (click or touch) at a point: raises and focuses the window
    /// there; a panel that takes the keyboard gets it, one that never does
    /// leaves focus alone and never raises windows; the desktop clears focus.
    pub(crate) fn focus_at(&mut self, pos: Point<f64, Logical>, serial: smithay::utils::Serial) {
        match self.hit(pos) {
            Some(Hit::Lock { .. }) => self.set_keyboard_focus(None),
            // The text field keeps the keyboard.
            Some(Hit::Candidates { .. }) => {}
            Some(Hit::Window { window, .. }) => {
                self.raise(&window);
                if !window.is_activated() || !self.wl_focus_is(&window) {
                    self.focus_window(Some(&window), serial);
                }
            }
            Some(Hit::Layer { layer, .. }) => {
                use smithay::wayland::shell::wlr_layer::KeyboardInteractivity;
                if layer.cached_state().keyboard_interactivity != KeyboardInteractivity::None {
                    self.set_keyboard_focus(Some(layer.wl_surface().clone().into()));
                }
            }
            None => self.focus_window(None, serial),
        }
    }

    pub fn pointer_button(&mut self, button: u32, state: ButtonState, time: InputTime) {
        self.activity(state == ButtonState::Pressed);
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.seat.get_pointer().expect("pointer");
        let pos = pointer.current_location();

        if state == ButtonState::Pressed {
            self.meta_tap = false;
            self.last_button_serial = Some(serial);
            self.dismiss_popups_outside(pos);
        }
        if state == ButtonState::Pressed && !pointer.is_grabbed() {
            self.focus_at(pos, serial);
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
                            let double = self.last_title_press.take().is_some_and(|(w, at, p)| {
                                w == window
                                    && now.duration_since(at) < DOUBLE_CLICK
                                    && (pos - p).x.hypot((pos - p).y) < DOUBLE_CLICK_DISTANCE
                            });
                            if double {
                                self.forget_home(&window);
                                self.toggle_maximize(&window);
                            } else {
                                self.last_title_press = Some((window.clone(), now, pos));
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
                    FramePart::Maximize => {
                        self.forget_home(&window);
                        self.toggle_maximize(&window)
                    }
                    FramePart::Minimize => self.minimize(&window),
                    FramePart::Screens => self.move_to_screen(&window, true),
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
                self.activity(true);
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
