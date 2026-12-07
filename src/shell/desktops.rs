// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Virtual desktops. They are global: switching changes every output, as
//! in Plasma. Windows on other desktops are taken out of the space with
//! their position and stacking, and come back as they were. They still get
//! every activation change (`08-lessons`), and the window switcher still
//! lists them; activating one switches to its desktop.

use smithay::{
    backend::input::InputTime,
    desktop::{PopupKind, PopupManager},
    input::pointer::MotionEvent,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State,
    utils::{Logical, Point, SERIAL_COUNTER},
};

use super::ReikaWindow;
use crate::state::Reika;

/// The design allows up to six.
pub const MAX_DESKS: usize = 6;

/// The design's desktop switch: the new desktop slides in.
const SLIDE: std::time::Duration = std::time::Duration::from_millis(160);

/// A desktop switch being animated: the windows left behind slide out to
/// one side while the shown ones slide in from the other.
#[derive(Debug, Clone)]
pub struct Slide {
    pub start: std::time::Instant,
    /// To a desktop on the right: everything moves left.
    pub forward: bool,
    pub outgoing: Vec<(ReikaWindow, Point<i32, Logical>)>,
}

impl Slide {
    /// Progress, eased, from 0 to 1; `None` once over.
    pub fn offset(&self, now: std::time::Instant) -> Option<f64> {
        let p = now.saturating_duration_since(self.start).as_secs_f64() / SLIDE.as_secs_f64();
        (p < 1.0).then(|| super::window::ease_out(p))
    }
}

#[derive(Debug, Clone)]
pub struct Desk {
    /// Stable while the compositor runs (indices change when desks are removed).
    pub id: u32,
    /// Empty: the desktop is known by its number.
    pub name: String,
    /// Windows while the desktop is not shown, bottom first, with their frame location.
    pub hidden: Vec<(ReikaWindow, Point<i32, Logical>)>,
}

impl Reika {
    /// Desktops from the settings: as many as named or counted (one to six).
    /// Removed desktops' windows go to the last one left.
    pub fn set_desktops(&mut self, count: usize, names: &[String]) {
        let count = count.max(names.len()).clamp(1, MAX_DESKS);
        while self.desks.len() < count {
            self.push_desk(String::new());
        }
        while self.desks.len() > count {
            let last = self.desks.len() - 1;
            self.merge_desk(last, last - 1);
            self.desks.pop();
        }
        for (i, desk) in self.desks.iter_mut().enumerate() {
            desk.name = names.get(i).cloned().unwrap_or_default();
        }
    }

    fn push_desk(&mut self, name: String) {
        self.next_desk_id += 1;
        self.desks.push(Desk {
            id: self.next_desk_id,
            name,
            hidden: Vec::new(),
        });
    }

    /// Adds a desktop at the end (`ext-workspace-v1`); false at the limit.
    pub fn add_desktop(&mut self, name: String) -> bool {
        if self.desks.len() >= MAX_DESKS {
            return false;
        }
        self.push_desk(name);
        true
    }

    /// Removes an empty desktop (the design removes only empty ones); never the last one.
    pub fn remove_desktop(&mut self, index: usize) -> bool {
        if self.desks.len() <= 1 || index >= self.desks.len() || !self.desk_windows(index).is_empty() {
            return false;
        }
        let other = if index == 0 { 1 } else { index - 1 };
        self.merge_desk(index, other);
        self.desks.remove(index);
        if self.current_desk > index {
            self.current_desk -= 1;
        }
        true
    }

    /// Moves every window of desktop `from` to desktop `to`, showing `to` if
    /// `from` is the one shown.
    fn merge_desk(&mut self, from: usize, to: usize) {
        if from == self.current_desk {
            self.switch_desktop(to);
        }
        for window in self.desk_windows(from) {
            self.move_to_desktop(&window, to);
        }
    }

    /// The desktop next to the shown one, if there is one.
    pub fn desk_step(&self, forward: bool) -> Option<usize> {
        if forward {
            Some(self.current_desk + 1).filter(|&i| i < self.desks.len())
        } else {
            self.current_desk.checked_sub(1)
        }
    }

    /// How many desktops there are.
    pub fn desk_count(&self) -> usize {
        self.desks.len()
    }

    /// The index of a desktop by its ID.
    pub fn desk_index(&self, id: u32) -> Option<usize> {
        self.desks.iter().position(|d| d.id == id)
    }

    /// The desktop a window is on (the shown one if it has none yet).
    pub fn window_desk(&self, window: &ReikaWindow) -> usize {
        self.desk_index(window.data().desk).unwrap_or(self.current_desk)
    }

    /// The name shown for a desktop: its own, or its number.
    pub fn desk_name(&self, index: usize) -> String {
        match self.desks.get(index) {
            Some(d) if !d.name.is_empty() => d.name.clone(),
            _ => (index + 1).to_string(),
        }
    }

    /// Windows on other desktops than the shown one.
    pub fn hidden_windows(&self) -> impl Iterator<Item = &ReikaWindow> {
        self.desks.iter().flat_map(|d| d.hidden.iter().map(|(w, _)| w))
    }

    /// Every mapped window: shown, minimized, or on another desktop.
    pub fn all_windows(&self) -> Vec<ReikaWindow> {
        self.space
            .elements()
            .chain(&self.minimized)
            .chain(self.hidden_windows())
            .cloned()
            .collect()
    }

    /// Every window on a desktop, minimized ones included.
    pub fn desk_windows(&self, index: usize) -> Vec<ReikaWindow> {
        if index >= self.desks.len() {
            return Vec::new();
        }
        self.all_windows()
            .into_iter()
            .filter(|w| self.window_desk(w) == index)
            .collect()
    }

    /// Shows another desktop. The windows shown keep their position and
    /// stacking for when the desktop comes back; the most recently used
    /// window of the new one gets the keyboard.
    pub fn switch_desktop(&mut self, index: usize) {
        if index >= self.desks.len() || index == self.current_desk {
            return;
        }
        let pointer = self.seat.get_pointer().expect("pointer");
        if pointer.is_grabbed() {
            pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), InputTime::now());
        }
        for window in self.space.elements().cloned().collect::<Vec<_>>() {
            self.finish_leaving(&window);
        }
        let shown: Vec<(ReikaWindow, Point<i32, Logical>)> = self
            .space
            .elements()
            .filter_map(|w| Some((w.clone(), self.space.element_location(w)?)))
            .collect();
        for (window, _) in &shown {
            dismiss_popups(window);
            self.space.unmap_elem(window);
        }
        if self.animations() {
            self.slide = Some(Slide {
                start: std::time::Instant::now(),
                forward: index > self.current_desk,
                outgoing: shown.clone(),
            });
        }
        self.desks[self.current_desk].hidden = shown;
        self.current_desk = index;
        for (window, loc) in std::mem::take(&mut self.desks[index].hidden) {
            self.space.map_element(window, loc, false);
        }
        // The usable area may have changed while the desktop was hidden.
        let tiled: Vec<ReikaWindow> = self
            .space
            .elements()
            .filter(|w| w.pending_has(State::Maximized) || w.data().snap.is_some())
            .cloned()
            .collect();
        for window in tiled {
            self.refit(&window);
            window.data().anim = None;
        }
        tracing::info!(desktop = index + 1, name = self.desk_name(index), "desktop shown");
        self.focus_next();
        self.refresh_pointer_focus();
        self.needs_redraw = true;
    }

    /// Moves a window to a desktop, with its parents and their dialogs that
    /// are on the same one. They keep their positions, their stacking on
    /// top, and whether they are minimized.
    pub fn move_to_desktop(&mut self, window: &ReikaWindow, index: usize) {
        let from = self.window_desk(window);
        let family = self.family(window);
        for w in self.all_windows() {
            if family.contains(&w) && self.window_desk(&w) == from {
                self.move_window_to_desktop(&w, index);
            }
        }
        if !family.contains(window) {
            self.move_window_to_desktop(window, index);
        }
    }

    /// Moves only this window.
    pub(super) fn move_window_to_desktop(&mut self, window: &ReikaWindow, index: usize) {
        let Some(id) = self.desks.get(index).map(|d| d.id) else {
            return;
        };
        let from = self.window_desk(window);
        window.data().desk = id;
        if from == index || self.minimized.contains(window) {
            return;
        }
        let loc = if from == self.current_desk {
            self.finish_leaving(window);
            let Some(loc) = self.space.element_location(window) else {
                return;
            };
            dismiss_popups(window);
            self.space.unmap_elem(window);
            loc
        } else {
            let hidden = &mut self.desks[from].hidden;
            let Some(pos) = hidden.iter().position(|(w, _)| w == window) else {
                return;
            };
            hidden.remove(pos).1
        };
        if index == self.current_desk {
            self.space.map_element(window.clone(), loc, false);
        } else {
            self.desks[index].hidden.push((window.clone(), loc));
        }
        if self.focused_window().is_none() {
            self.focus_next();
        }
        self.refresh_pointer_focus();
        self.needs_redraw = true;
    }

    /// Forgets a window that is going away.
    pub fn forget_hidden(&mut self, window: &ReikaWindow) {
        for desk in &mut self.desks {
            desk.hidden.retain(|(w, _)| w != window);
        }
    }

    /// Sends pointer enter and leave for what is under the pointer now.
    pub fn refresh_pointer_focus(&mut self) {
        let pointer = self.seat.get_pointer().expect("pointer");
        if pointer.is_grabbed() {
            return;
        }
        let location = pointer.current_location();
        let (under, frame) = self.pointer_target(location);
        self.set_frame_hover(frame);
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time: InputTime::now(),
            },
        );
        pointer.frame(self);
    }
}

/// Closes a window's menus before it is hidden.
pub(crate) fn dismiss_popups(window: &ReikaWindow) {
    let Some(surface) = window.wl_surface() else {
        return;
    };
    let popups: Vec<PopupKind> = PopupManager::popups_for_surface(&surface)
        .map(|(p, _)| p)
        .collect();
    for popup in popups {
        let _ = PopupManager::dismiss_popup(&surface, &popup);
    }
}
