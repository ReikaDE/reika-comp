// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Input methods: `text-input-v3` for applications, `input-method-v2` for
//! the input method (fcitx5) with its keyboard grab and candidate popup, and
//! `virtual-keyboard-v1`, which the input method uses to pass on keys it
//! does not want.
//!
//! - **Keys the input method passes back** go straight to the application,
//!   past the input method's grab, without counting as held. The previous
//!   attempt fed them back as a second keyboard; Smithay counts a key held by
//!   two keyboards once, so presses and releases were swallowed, keys
//!   repeated, and bindings stopped working on the console. Their modifier
//!   updates are ignored: the physical keys already set them.
//! - **Other virtual keyboards** (`wtype`, remote desktops) type with their
//!   own keymap until the next physical key restores the configured one.
//! - **The candidate popup** is drawn by the compositor above every layer
//!   (spike S1b: a window's candidates fell under the panel), below the
//!   text cursor, above it where there is no room below, and kept on the
//!   output. Clicks and touches go to it, and the text field keeps the
//!   keyboard. (Clicks still close a program's own menu that grabs them.)

use smithay::{
    backend::input::{Event, InputEvent, KeyState, KeyboardKeyEvent},
    desktop::{
        PopupManager, WindowSurfaceType, layer_map_for_output,
        utils::{bbox_from_surface_tree, under_from_surface_tree},
    },
    input::keyboard::FilterResult,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::{
        compositor::{SubsurfaceCachedState, get_parent, with_states},
        input_method::{InputMethodHandler, InputMethodSeat, PopupSurface},
        virtual_keyboard::{VirtualKeyboardBackend, VirtualKeyboardHandler, VirtualKeyboardSpecialEvent},
    },
};

use crate::state::Reika;

impl InputMethodHandler for Reika {
    fn new_popup(&mut self, surface: PopupSurface) {
        self.im_popup = Some(surface);
        self.needs_redraw = true;
    }

    fn dismiss_popup(&mut self, surface: PopupSurface) {
        if self.im_popup.as_ref() == Some(&surface) {
            self.im_popup = None;
        }
        self.needs_redraw = true;
    }

    fn popup_repositioned(&mut self, _surface: PopupSurface) {
        self.needs_redraw = true;
    }

    /// The popup's location stays in the text surface's own coordinates (the
    /// compositor places it, `im_popup_location`).
    fn parent_geometry(&self, _parent: &WlSurface) -> Rectangle<i32, Logical> {
        Rectangle::default()
    }
}

impl smithay::wayland::text_input::TextInputActivation for Reika {}

impl VirtualKeyboardHandler for Reika {
    fn process_virtual_keyboard_event(&mut self, event: InputEvent<VirtualKeyboardBackend>) {
        if self.is_locked() {
            return;
        }
        let keyboard = self.seat.get_keyboard().expect("keyboard");
        let im_client = self.seat.input_method().keyboard_grab_client();
        let from_im = |device: &smithay::wayland::virtual_keyboard::VirtualKeyboardDevice| {
            im_client.is_some() && device.client() == im_client
        };
        match event {
            InputEvent::Keyboard { event } => {
                let device = event.device();
                let serial = SERIAL_COUNTER.next_serial();
                if from_im(&device) {
                    keyboard.input_forward_bypassing_grab(
                        self,
                        event.key_code(),
                        event.state(),
                        serial,
                        Event::time(&event),
                        true,
                    );
                } else {
                    if !self.virtual_keymap
                        && let Some(keymap) = device.keymap()
                    {
                        if let Err(e) = keyboard.set_keymap_from_keymap_file(self, keymap) {
                            tracing::warn!("virtual keyboard keymap: {e:?}");
                        }
                        self.virtual_keymap = true;
                    }
                    let key = (device.source(), event.key_code());
                    self.virtual_keys.retain(|k| *k != key);
                    if event.state() == KeyState::Pressed {
                        self.virtual_keys.push(key);
                    }
                    keyboard.input_from_source::<(), _>(
                        device.source(),
                        self,
                        event.key_code(),
                        event.state(),
                        serial,
                        Event::time(&event),
                        |_, _, _| FilterResult::Forward,
                    );
                }
            }
            InputEvent::Special(VirtualKeyboardSpecialEvent::KeymapChanged { device })
                if !from_im(&device) =>
            {
                // Applied with its next key.
                self.virtual_keymap = false;
            }
            // The physical keys already set the modifiers (previous attempt).
            _ => {}
        }
    }
}

impl Reika {
    /// Where a surface's origin is on screen: a window's client surface, a
    /// layer surface, a popup of either, or a subsurface of any of these.
    pub fn surface_origin(&self, surface: &WlSurface) -> Option<Point<i32, Logical>> {
        use smithay::desktop::space::SpaceElement;
        for window in self.space.elements() {
            let Some(loc) = self.space.element_location(window) else {
                continue;
            };
            let origin = loc - SpaceElement::geometry(window).loc;
            let Some(root) = window.wl_surface() else { continue };
            if &root == surface {
                return Some(origin);
            }
            if let Some(at) = popup_offset(&root, surface) {
                return Some(origin + at);
            }
        }
        for output in self.space.outputs() {
            let output_loc = self.space.output_geometry(output)?.loc;
            let map = layer_map_for_output(output);
            for layer in map.layers() {
                let Some(geo) = map.layer_geometry(layer) else {
                    continue;
                };
                let origin = output_loc + geo.loc;
                if layer.wl_surface() == surface {
                    return Some(origin);
                }
                if let Some(at) = popup_offset(layer.wl_surface(), surface) {
                    return Some(origin + at);
                }
            }
        }
        // A subsurface: its parent's origin plus its own position.
        let parent = get_parent(surface)?;
        let own = with_states(surface, |states| {
            states
                .cached_state
                .get::<SubsurfaceCachedState>()
                .current()
                .location
        });
        Some(self.surface_origin(&parent)? + own)
    }

    /// The surface of the candidate popup at a point, and its origin. Only
    /// where it is drawn: on the output with its top-left.
    pub fn candidates_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        let popup = self.im_popup.as_ref().filter(|p| p.alive())?;
        let loc = self.im_popup_location()?;
        let mut outputs = self.space.output_under(pos);
        outputs.find(|o| self.space.output_geometry(o).is_some_and(|g| g.contains(loc)))?;
        let (surface, origin) =
            under_from_surface_tree(popup.wl_surface(), pos, loc, WindowSurfaceType::ALL)?;
        Some((surface, origin.to_f64()))
    }

    /// The candidate popup's top-left on screen: below the text cursor,
    /// above it where there is no room below, kept on the output.
    pub fn im_popup_location(&self) -> Option<Point<i32, Logical>> {
        let popup = self.im_popup.as_ref().filter(|p| p.alive())?;
        let parent = popup.get_parent()?.surface.clone();
        let origin = self.surface_origin(&parent)?;
        let cursor = popup.text_input_rectangle();
        let caret = origin + cursor.loc;
        let size = bbox_from_surface_tree(popup.wl_surface(), (0, 0)).size;
        let area = self
            .output_at(caret.to_f64())
            .and_then(|o| self.space.output_geometry(&o))?;
        let below = caret.y + cursor.size.h;
        let y = if below + size.h > area.loc.y + area.size.h && caret.y - size.h >= area.loc.y {
            caret.y - size.h
        } else {
            below
        };
        let x = caret.x.min(area.loc.x + area.size.w - size.w).max(area.loc.x);
        let y = y.min(area.loc.y + area.size.h - size.h).max(area.loc.y);
        Some((x, y).into())
    }
}

/// Offset of a popup surface from its root's origin, if it is one of the
/// root's popups (as Smithay draws them).
fn popup_offset(root: &WlSurface, surface: &WlSurface) -> Option<Point<i32, Logical>> {
    PopupManager::popups_for_surface(root)
        .find_map(|(popup, offset)| (popup.wl_surface() == surface).then(|| offset - popup.geometry().loc))
}
