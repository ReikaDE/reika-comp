// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows follow their outputs.
//!
//! - **When an output moves** in the layout, its windows move along. (When
//!   the left one of two monitors drops out, the other becomes the left one.)
//! - **When an output goes away,** its windows remember it and their place
//!   on it, and go to an output that is left. When it comes back, they go
//!   back, if the user has not moved, resized, snapped, or maximized them
//!   (or changed whether they are fullscreen) meanwhile. A program that
//!   only goes fullscreen or back by itself does not change where its
//!   window belongs.
//! - That covers minimized windows and other desktops. Neither the stacking
//!   order nor the focus changes.

use smithay::{
    output::Output,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State,
    utils::{Logical, Point, Rectangle},
};

use super::{ReikaWindow, clamp_to_area};
use crate::state::Reika;

/// Where a window goes when its output comes back.
#[derive(Debug, Clone, PartialEq)]
pub struct Home {
    /// By name: an output that comes back is a new one.
    pub output: String,
    /// The frame's place on it when the window is neither maximized,
    /// snapped, nor fullscreen.
    pub loc: Point<i32, Logical>,
}

/// The outputs by name, with their place.
pub type Layout = Vec<(String, Rectangle<i32, Logical>)>;

impl Reika {
    /// The user moved or changed a window: it stays.
    pub fn forget_home(&self, window: &ReikaWindow) {
        window.data().home = None;
    }

    fn current_layout(&self) -> Layout {
        let outputs = self.space.outputs();
        outputs
            .filter_map(|o| Some((o.name(), self.space.output_geometry(o)?)))
            .collect()
    }

    /// After outputs came, went, or moved: every window goes where it
    /// belongs now (see the module's description), maximized, snapped, and
    /// fullscreen ones are fitted there, windows that were waiting for an
    /// output are mapped, and the pointer is kept on an output.
    pub fn outputs_changed(&mut self) {
        let new = self.current_layout();
        let old = std::mem::replace(&mut self.layout, new.clone());
        self.keep_stacking(|state| {
            for window in state.all_windows() {
                state.rehome(&window, &old, &new);
            }
        });
        self.publish_x11_work_area();
        if new.is_empty() {
            return;
        }

        let waiting = |w: &ReikaWindow| std::mem::take(&mut w.data().waiting);
        let waiting: Vec<ReikaWindow> = self.unmapped.iter().filter(|w| waiting(w)).cloned().collect();
        for window in waiting {
            self.map_window(window.clone());
            if window.x11().is_some() && window.pending_has(State::Fullscreen) {
                self.fullscreen(&window, None);
            }
        }

        let pointer = self.seat.get_pointer().expect("pointer").current_location();
        let clamped = crate::pointer::clamp_to_outputs(self, pointer);
        if clamped != pointer {
            self.pointer_motion_to(clamped, smithay::backend::input::InputTime::now());
        }
        self.needs_redraw = true;
    }

    /// Moves or fits windows without changing their order: placing one
    /// raises it.
    pub(crate) fn keep_stacking(&mut self, change: impl FnOnce(&mut Reika)) {
        let stacking: Vec<ReikaWindow> = self.space.elements().cloned().collect();
        change(self);
        for window in &stacking {
            self.space.raise_element(window, false);
        }
    }

    fn rehome(&mut self, window: &ReikaWindow, old: &Layout, new: &Layout) {
        // Its output may be gone or elsewhere now: it does not wait there.
        self.finish_leaving(window);
        let Some(loc) = self.window_location(window) else {
            return;
        };
        let size = window.coming_size();
        let center = |loc: Point<i32, Logical>| loc.to_f64() + size.to_f64().downscale(2.0).to_point();
        let find = |layout: &Layout, name: &str| layout.iter().find(|(n, _)| n == name).map(|(_, g)| *g);
        let special = window.pending_has(State::Maximized)
            || window.pending_has(State::Fullscreen)
            || window.data().snap.is_some();
        // X11 menus belong to their program, which places them.
        let managed = !window.is_override_redirect();

        // The output it was on, as `output_at` has it.
        let was_on = old
            .iter()
            .find(|(_, geo)| geo.to_f64().contains(center(loc)))
            .or(old.first());
        let mut target = loc;
        let mut output = None;
        let mut moved_by = Point::default();
        if managed && let Some((name, old_geo)) = was_on {
            match find(new, name) {
                Some(geo) => {
                    moved_by = geo.loc - old_geo.loc;
                    target += moved_by;
                    output = Some(name.clone());
                }
                None => {
                    let mut data = window.data();
                    let restore = data.restore.filter(|_| special);
                    let plain = restore.map_or(loc, |r| r.loc);
                    data.home.get_or_insert_with(|| Home {
                        output: name.clone(),
                        loc: plain - old_geo.loc,
                    });
                }
            }
        }
        if let Some(restore) = &mut window.data().restore {
            restore.loc += moved_by;
        }

        let home = window.data().home.clone();
        if let Some((home, geo)) = home.and_then(|h| find(new, &h.output).map(|geo| (h, geo))) {
            tracing::info!(title = window.title(), output = home.output, "window goes home");
            window.data().home = None;
            let at = geo.loc + home.loc;
            if special {
                // The output to fit it to is named below.
                target = geo.loc;
                if let Some(restore) = &mut window.data().restore {
                    restore.loc = at;
                }
            } else {
                target = at;
            }
            output = Some(home.output);
        }

        let output = output.and_then(|name| self.space.outputs().find(|o| o.name() == name).cloned());
        let on_any = |loc| new.iter().any(|(_, geo)| geo.to_f64().contains(center(loc)));
        // Its output is gone, or is smaller now: where it is if that is on
        // an output, else the first output.
        let to = output.clone().or_else(|| match on_any(target) {
            true => self.output_at(center(target)),
            false => self.space.outputs().next().cloned(),
        });
        let Some(to) = to else {
            // No outputs at all: it stays until one comes.
            return;
        };
        let area = self.work_area(&to);
        if !special && !on_any(target) {
            target = clamp_to_area(target, size, area);
        }
        if special && let Some(restore) = &mut window.data().restore {
            // Where it goes when it is restored must be on an output, too.
            let center = restore.loc.to_f64() + restore.size.to_f64().downscale(2.0).to_point();
            if !new.iter().any(|(_, geo)| geo.to_f64().contains(center)) {
                restore.loc = clamp_to_area(restore.loc, restore.size, area);
            }
        }
        if special {
            self.fit(window, &to);
            self.finish_leaving(window);
        } else if target != loc {
            self.place(window, target);
        }
        // Not sliding there across the outputs.
        if target != loc || special {
            window.data().anim = None;
        }
    }

    /// Moves a shown window to the next screen to the right (or left),
    /// wrapping around: Meta+Shift+Right and Left, and the title bar's
    /// screens button. It keeps its logical size and its place in the
    /// usable area; maximized, snapped, and fullscreen windows are fitted
    /// there again.
    pub fn move_to_screen(&mut self, window: &ReikaWindow, right: bool) {
        if !self.space.elements().any(|w| w == window) {
            return;
        }
        let mut outputs = self.outputs();
        if outputs.len() < 2 {
            return;
        }
        outputs.sort_by_key(|o| {
            let p = o.current_location();
            (p.x, p.y)
        });
        let (Some(loc), Some(from)) = (self.window_location(window), self.window_output(window)) else {
            return;
        };
        let Some(i) = outputs.iter().position(|o| *o == from) else {
            return;
        };
        let n = outputs.len();
        let to = outputs[if right { (i + 1) % n } else { (i + n - 1) % n }].clone();
        let (from_area, to_area) = (self.work_area(&from), self.work_area(&to));
        let moved =
            |p: Point<i32, Logical>, size| clamp_to_area(to_area.loc + (p - from_area.loc), size, to_area);
        tracing::info!(
            title = window.title(),
            output = to.name(),
            "window moves to another screen"
        );
        self.forget_home(window);
        let special = window.pending_has(State::Maximized)
            || window.pending_has(State::Fullscreen)
            || window.data().snap.is_some();
        if special {
            let restore = window.data().restore;
            if let Some(r) = restore {
                window.data().restore.as_mut().expect("restore").loc = moved(r.loc, r.size);
            }
            self.fit(window, &to);
        } else {
            self.place(window, moved(loc, window.coming_size()));
        }
        window.data().anim = None;
    }

    /// Fits a maximized, snapped, or fullscreen window to an output.
    fn fit(&mut self, window: &ReikaWindow, output: &Output) {
        let snap = window.data().snap;
        if window.pending_has(State::Fullscreen) {
            let geo = self.space.output_geometry(output).unwrap_or_default();
            self.fullscreen_rect(window, geo, output);
        } else if window.pending_has(State::Maximized) {
            self.maximize_on(window, output);
        } else if let Some(snap) = snap {
            self.snap_window(window, snap, Some(output.clone()));
        }
    }
}
