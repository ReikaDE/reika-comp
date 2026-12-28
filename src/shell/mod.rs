// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Window management: placement, focus and activation, minimize, maximize,
//! fullscreen.
//!
//! Rules carried from the previous attempt (`08-lessons`):
//! - raising never activates; every activation change sends a configure,
//!   including to minimized windows;
//! - the first configure carries the usable area less the frame as bounds;
//! - minimize records the window's position;
//! - output geometry and usable area are kept apart;
//! - placement assumes a frame until the client says otherwise.

mod desktops;
mod dialogs;
pub mod grabs;
mod homes;
mod snap;
mod snap_menu;
mod stack;
mod switcher;
pub(crate) mod window;

use smithay::{
    desktop::space::SpaceElement,
    input::pointer::Focus,
    output::Output,
    reexports::{wayland_protocols::xdg::shell::server::xdg_toplevel, wayland_server::Resource},
    utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER, Serial, Size},
};

pub(crate) use desktops::dismiss_popups;
pub use desktops::{Desk, MAX_DESKS, Slide};
pub use homes::{Home, Layout};
pub use snap::{Part, Snap, Zone};
pub use snap_menu::{Rest, SnapMenu};
pub use stack::{Hit, Slot, root_of};
pub use switcher::Switcher;
pub use window::{
    Anim, BORDER, FramePart, ReikaWindow, Resize, Restore, WindowData, WindowRenderElement, frame_cursor,
    frame_extra,
};

use crate::state::Reika;

/// Offset between successive new windows on the same spot.
const CASCADE: i32 = 32;
/// Moves and snaps (design: 140 ms).
const MOVE_ANIMATION: std::time::Duration = std::time::Duration::from_millis(140);

impl Reika {
    /// The output a point is on, or the first output.
    pub fn output_at(&self, point: Point<f64, Logical>) -> Option<Output> {
        self.space
            .output_under(point)
            .next()
            .or_else(|| self.space.outputs().next())
            .cloned()
    }

    /// The output under the pointer.
    pub fn active_output(&self) -> Option<Output> {
        self.output_at(self.seat.get_pointer().expect("pointer").current_location())
    }

    /// The output a client names, unless it is gone: a request can cross with
    /// the monitor going away.
    pub fn live_output(
        &self,
        output: &smithay::reexports::wayland_server::protocol::wl_output::WlOutput,
    ) -> Option<Output> {
        Output::from_resource(output).filter(|o| self.space.outputs().any(|other| other == o))
    }

    /// The output a window is mostly on; for a hidden one, where it will
    /// show again.
    pub fn window_output(&self, window: &ReikaWindow) -> Option<Output> {
        let size = window.coming_size();
        let center = self.window_location(window)?.to_f64() + size.to_f64().downscale(2.0).to_point();
        self.output_at(center)
    }

    /// Where a window's frame is, or will be when a minimized window or one
    /// on another desktop shows again.
    pub fn window_location(&self, window: &ReikaWindow) -> Option<Point<i32, Logical>> {
        if self.minimized.contains(window) {
            return window.data().minimized_at;
        }
        let mut hidden = self.desks.iter().flat_map(|d| &d.hidden);
        match hidden.find(|(w, _)| w == window) {
            Some((_, loc)) => Some(*loc),
            None => self.space.element_location(window),
        }
    }

    /// Moves a window, or maps a new one. Hidden windows stay hidden, and
    /// show there later: everything that moves a window goes through here,
    /// so that programs' requests never show one.
    pub fn set_window_location(&mut self, window: &ReikaWindow, loc: Point<i32, Logical>) {
        // Wherever it goes now, it does not go there later.
        let left = window.data().leaving.take().is_some();
        let keeps_restore = window.pending_has(xdg_toplevel::State::Maximized)
            || window.pending_has(xdg_toplevel::State::Fullscreen)
            || window.data().snap.is_some();
        if left && !keeps_restore {
            window.data().restore = None;
        }
        if self.minimized.contains(window) {
            window.data().minimized_at = Some(loc);
            return;
        }
        let mut hidden = self.desks.iter_mut().flat_map(|d| &mut d.hidden);
        match hidden.find(|(w, _)| w == window) {
            Some((_, hidden_at)) => *hidden_at = loc,
            None => self.space.map_element(window.clone(), loc, false),
        }
    }

    /// Usable area of an output: its geometry less exclusive zones (layer
    /// shell, Phase 1 M2). Never the same value as the output's own geometry
    /// by accident: callers needing the origin use `output_geometry`.
    pub fn work_area(&self, output: &Output) -> Rectangle<i32, Logical> {
        let geo = self.space.output_geometry(output).unwrap_or_default();
        let zone = smithay::desktop::layer_map_for_output(output).non_exclusive_zone();
        Rectangle::new(geo.loc + zone.loc, zone.size)
    }

    pub fn find_window(
        &self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) -> Option<ReikaWindow> {
        self.space
            .elements()
            .chain(&self.minimized)
            .chain(&self.unmapped)
            .chain(self.hidden_windows())
            .find(|w| w.has_surface(surface))
            .cloned()
    }

    /// The window of an X11 surface.
    pub fn find_x11_window(&self, surface: &smithay::xwayland::X11Surface) -> Option<ReikaWindow> {
        self.space
            .elements()
            .chain(&self.minimized)
            .chain(&self.unmapped)
            .chain(self.hidden_windows())
            .find(|w| w.x11() == Some(surface))
            .cloned()
    }

    pub fn focused_window(&self) -> Option<ReikaWindow> {
        let focus = self.seat.get_keyboard()?.current_focus()?;
        self.space
            .elements()
            .find(|w| w.focus_target().as_ref() == Some(&focus))
            .cloned()
    }

    /// Sends the first configure: no size (the client picks), bounds of the
    /// usable area less the frame, server-side decorations preferred.
    pub fn initial_configure(&mut self, window: &ReikaWindow) {
        let parent = self.parent_of(window);
        let output = parent.and_then(|p| self.window_output(&p));
        let bounds = output.or_else(|| self.active_output()).map(|o| {
            let area = self.work_area(&o);
            let extra = frame_extra(true, self.theme.titlebar_height);
            Size::from(((area.size.w - extra.w).max(1), (area.size.h - extra.h).max(1)))
        });
        let Some(toplevel) = window.xdg() else { return };
        toplevel.with_pending_state(|state| state.bounds = bounds);
        toplevel.send_configure();
    }

    /// Maps a toplevel on its first buffer: placed centered on the active
    /// output's usable area, cascaded past windows already there, raised and
    /// focused. A dialog is centered on its parent and hidden with it.
    pub fn map_window(&mut self, window: ReikaWindow) {
        let Some(output) = self.active_output() else {
            // Every monitor may have dropped out: `outputs_changed` maps it.
            if !std::mem::replace(&mut window.data().waiting, true) {
                tracing::info!(title = window.title(), "no output; the window waits for one");
            }
            if !self.unmapped.contains(&window) {
                self.unmapped.push(window);
            }
            return;
        };
        self.unmapped.retain(|w| w != &window);
        let parent = self.parent_of(&window);
        let output = parent
            .as_ref()
            .and_then(|p| self.window_output(p))
            .unwrap_or(output);
        window.data().desk = self.desks[self.current_desk].id;
        let area = self.work_area(&output);
        let rule = self.rule_for(&window);
        if let Some([w, h]) = rule.size {
            window.set_pending_size(Some((w.max(1), h.max(1)).into()));
            window.send_configure();
        }
        let loc = if window.is_fullscreen() {
            self.space.output_geometry(&output).unwrap_or_default().loc
        } else if let Some(loc) = self.dragged_location(&window) {
            loc
        } else {
            // Maximized windows are placed as if not, so restoring has a place to go.
            // Assume a frame for placement until the client says otherwise:
            // GTK sets up its decoration after the first commit (previous
            // attempt: rules misplaced GTK windows).
            let extra = frame_extra(true, self.theme.titlebar_height);
            let client = match rule.size {
                Some([w, h]) => Size::from((w, h)),
                None => fit(&window, area.size - extra),
            };
            let size = client + extra;
            let on = parent
                .as_ref()
                .and_then(|p| Some(Rectangle::new(self.window_location(p)?, p.coming_size())))
                .unwrap_or(area);
            let centered = on.loc + Point::from(((on.size.w - size.w) / 2, (on.size.h - size.h) / 2));
            let mut loc = match rule.position {
                Some([x, y]) => area.loc + Point::from((x, y)),
                None => centered,
            };
            while rule.position.is_none()
                && self
                    .space
                    .elements()
                    .any(|w| Some(w) != parent.as_ref() && self.space.element_location(w) == Some(loc))
            {
                loc += Point::from((CASCADE, CASCADE));
            }
            clamp_to_area(loc, size, area)
        };
        tracing::info!(
            app_id = window.app_id(),
            title = window.title(),
            x11 = window.x11().is_some(),
            ?loc,
            size = ?window.client_geometry().size,
            "window mapped"
        );
        self.place(&window, loc);
        // Asked for maximized before mapping (xdg: in the pending state; X11:
        // in _NET_WM_STATE): size it now, with the restore geometry it had.
        let wants_maximized = window.pending_has(xdg_toplevel::State::Maximized);
        let wants_fullscreen = window.pending_has(xdg_toplevel::State::Fullscreen);
        if wants_maximized && !wants_fullscreen {
            window.data().restore = Some(Restore {
                loc,
                size: window.client_geometry().size,
            });
            self.maximize_unsaved(&window);
        }
        if rule.fullscreen == Some(true) {
            self.fullscreen(&window, Some(output.clone()));
        } else if rule.maximize == Some(true) && !wants_maximized {
            self.maximize(&window);
        } else if let Some(snap) = rule.snap.as_ref().filter(|_| !wants_fullscreen) {
            match snap.parse() {
                Ok(snap) => self.snap_window(&window, snap, Some(output.clone())),
                Err(e) => tracing::warn!("settings: window rule: {e}"),
            }
        } else if wants_fullscreen && let Some(t) = window.xdg() {
            // Also if its first frame is not fullscreen yet (mpv): this
            // places the window, and keeps that frame's place and size to
            // go back to. X11 windows may span outputs (`x11_fullscreen`).
            let requested = t.with_pending_state(|s| s.fullscreen_output.clone());
            let on = requested.and_then(|o| self.live_output(&o));
            self.fullscreen(&window, Some(on.unwrap_or_else(|| output.clone())));
        }
        // Not shown yet: nothing to animate from.
        window.data().anim = None;
        let mut desk = parent.as_ref().map_or(self.current_desk, |p| self.window_desk(p));
        if let Some(desktop) = rule.desktop {
            if (1..=self.desks.len()).contains(&desktop) {
                desk = desktop - 1;
            } else {
                tracing::warn!(
                    desktop,
                    desktops = self.desks.len(),
                    "settings: window rule for a desktop that does not exist"
                );
            }
        }
        let hidden = parent.filter(|p| self.minimized.contains(p) && self.window_desk(p) == desk);
        if hidden.is_some() {
            self.hide_minimized(&window);
            window.data().minimized_with_parent = true;
            window.data().urgent = true;
        }
        if hidden.is_some() || desk != self.current_desk {
            // Opened elsewhere: not focused, next in Alt+Tab.
            self.move_window_to_desktop(&window, desk);
            let at = self.focus_order.len().min(1);
            self.focus_order.insert(at, window.clone());
            if self.focused_window().is_none() {
                self.focus_next();
            }
            return;
        }
        self.focus_new(&window);
    }

    /// Focuses a new window, unless the user is answering a question of
    /// another program while logging out: the next key could answer the
    /// wrong one. Then it stays behind that, next in Alt+Tab.
    pub fn focus_new(&mut self, window: &ReikaWindow) {
        if self.may_take_focus(window) {
            self.focus_window(Some(window), SERIAL_COUNTER.next_serial());
            return;
        }
        window.data().urgent = true;
        let at = self.focus_order.len().min(1);
        self.focus_order.insert(at, window.clone());
        if let Some(focused) = self.focused_window() {
            self.raise(&focused);
        }
    }

    /// Tells a surface the scale of the output it goes on, before its first
    /// buffer: a layer or lock surface names its output, which need not be
    /// the one under the pointer (M3 part 4: a panel on a 150 % output drew
    /// its first frame at 1).
    pub fn send_output_scale(
        output: &Output,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) {
        use smithay::wayland::{
            compositor::{send_surface_state, with_states},
            fractional_scale::with_fractional_scale,
        };
        let scale = output.current_scale();
        with_states(surface, |states| {
            with_fractional_scale(states, |fs| fs.set_preferred_scale(scale.fractional_scale()));
            send_surface_state(surface, states, scale.integer_scale(), output.current_transform());
        });
    }

    /// Tells every Wayland surface the scale of the output it is mostly on
    /// (`wp_fractional_scale_v1`, and `wl_surface.preferred_buffer_scale`
    /// rounded up). Until M4 nothing did: clients drew at the integer scale
    /// above and were scaled down, softer (M1: Avalonia reported 2 at 150 %).
    /// Only changes are sent. X11 windows render at scale 1.
    pub fn update_surface_scales(&self) {
        use smithay::wayland::{compositor::send_surface_state, fractional_scale::with_fractional_scale};
        let apply = |output: &Output,
                     surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
                     states: &smithay::wayland::compositor::SurfaceData| {
            let scale = output.current_scale();
            with_fractional_scale(states, |fs| fs.set_preferred_scale(scale.fractional_scale()));
            send_surface_state(surface, states, scale.integer_scale(), output.current_transform());
        };
        for window in self.space.elements().filter(|w| w.x11().is_none()) {
            if let Some(output) = self.window_output(window) {
                window
                    .0
                    .with_surfaces(|surface, states| apply(&output, surface, states));
            }
        }
        for output in self.space.outputs() {
            let map = smithay::desktop::layer_map_for_output(output);
            for layer in map.layers() {
                layer.with_surfaces(|surface, states| apply(output, surface, states));
            }
            if let Some(surface) = self.lock_surface(output) {
                smithay::desktop::utils::with_surfaces_surface_tree(surface, |surface, states| {
                    apply(output, surface, states)
                });
            }
        }
    }

    /// Every rule that matches a window, merged in order.
    pub fn rule_for(&self, window: &ReikaWindow) -> crate::config::Rule {
        let (app_id, title) = (window.app_id(), window.title());
        let mut rule = crate::config::Rule::default();
        for r in self.settings.rules.iter().filter(|r| r.matches(&app_id, &title)) {
            rule.merge(r);
        }
        if rule != crate::config::Rule::default() {
            tracing::info!(app_id, title, ?rule, "window rule");
        }
        rule
    }

    /// Puts a window's frame at `loc` (hidden windows stay hidden). X11
    /// windows are configured to match (their position is part of their
    /// configure); xdg windows only move.
    pub fn place(&mut self, window: &ReikaWindow, loc: Point<i32, Logical>) {
        self.set_window_location(window, loc);
        if let Some(x) = window.x11() {
            // The X window includes any client-drawn shadow (_GTK_FRAME_EXTENTS):
            // its origin is before the visible geometry, and it is larger.
            let geometry = window.client_geometry();
            let shadow = window.0.bbox().size - geometry.size;
            let size = window.data().x11_size.unwrap_or(geometry.size) + shadow;
            let rect = Rectangle::new(loc + window.frame_offset() - geometry.loc, size);
            if let Err(e) = x.configure(rect) {
                tracing::warn!("configuring an X11 window: {e}");
            }
        }
        self.needs_redraw = true;
    }

    /// For a window that is still fullscreen, until its program answers: it
    /// goes to `loc` then, and keeps its restore geometry until then.
    /// Moved at once, it would reach other outputs while it is as large as
    /// its own, and turn VRR on there. False if it can move now: X11
    /// windows are not fullscreen any more, and hidden ones are not seen
    /// (and may not answer before they are shown).
    fn place_when_left(&mut self, window: &ReikaWindow, loc: Point<i32, Logical>) -> bool {
        let waits =
            window.xdg().is_some() && window.is_fullscreen() && self.space.elements().any(|w| w == window);
        if waits {
            self.raise(window);
            window.data().leaving = Some(loc);
        }
        waits
    }

    /// Moves a window that waits for its program's answer. Like any answer,
    /// this does not raise it.
    pub fn finish_leaving(&mut self, window: &ReikaWindow) {
        let leaving = window.data().leaving;
        if let Some(loc) = leaving {
            self.keep_stacking(|state| state.place(window, loc));
        }
    }

    /// Moves a window to `loc`, drawn sliding there from where it was
    /// (140 ms; moves and snaps animate, `Snap and tiling` in the design).
    /// One that is still fullscreen moves later, and does not slide.
    pub fn place_animated(&mut self, window: &ReikaWindow, loc: Point<i32, Logical>) {
        if self.place_when_left(window, loc) {
            return;
        }
        let old = self.space.element_location(window);
        self.place(window, loc);
        let Some(old) = old.filter(|o| *o != loc && self.animations()) else {
            return;
        };
        let now = std::time::Instant::now();
        // From where it is drawn now, if it was already moving.
        let drawn = window.data().anim.and_then(|a| a.offset(now)).unwrap_or_default();
        window.data().anim = Some(Anim {
            from: (old - loc).to_f64() + drawn,
            start: now,
            duration: MOVE_ANIMATION,
        });
    }

    /// Whether moves, snaps, and desktop switches animate.
    pub fn animations(&self) -> bool {
        self.options
            .animations
            .unwrap_or(self.settings.windows.animations)
    }

    /// Something is moving on screen; frames keep coming until it ends.
    pub fn animating(&mut self) -> bool {
        let now = std::time::Instant::now();
        if self.slide.as_ref().is_some_and(|s| s.offset(now).is_none()) {
            self.slide = None;
        }
        let mut any = self.slide.is_some();
        for window in self.space.elements() {
            let mut data = window.data();
            if data.anim.is_some_and(|a| a.offset(now).is_none()) {
                data.anim = None;
            }
            any |= data.anim.is_some();
        }
        any
    }

    /// Switches the theme: every frame is redrawn, windows keep their
    /// place, and maximized ones are fitted again (the title bar height may
    /// differ).
    pub fn set_theme(&mut self, theme: crate::theme::Theme) {
        tracing::info!(theme = theme.id, "theme");
        self.theme = theme;
        // New elements: drawn again in the new color.
        self.lock.edge = std::array::from_fn(|_| smithay::backend::renderer::element::Id::new());
        let style = crate::decoration::FrameStyle::from_theme(&self.theme);
        let all: Vec<ReikaWindow> = self
            .space
            .elements()
            .chain(&self.minimized)
            .chain(&self.unmapped)
            .chain(self.hidden_windows())
            .cloned()
            .collect();
        for window in &all {
            window.set_style(style.clone());
        }
        let mapped: Vec<ReikaWindow> = self.space.elements().cloned().collect();
        for window in mapped {
            if window.is_fullscreen() {
                continue;
            }
            if window.is_maximized() || window.data().snap.is_some() {
                self.refit(&window);
            } else if let Some(loc) = self.space.element_location(&window) {
                self.place(&window, loc);
            }
        }
        self.needs_redraw = true;
    }

    /// Raises a window with its parents and their dialogs; its own dialogs
    /// are on top. Never changes activation (Smithay's
    /// `raise_element(_, true)` did, without a configure). Hidden windows
    /// keep their stacking, and their program's menus stay where they are.
    pub fn raise(&mut self, window: &ReikaWindow) {
        if !self.space.elements().any(|w| w == window) {
            return;
        }
        let family = self.family(window);
        let dialogs = self.dialogs_of(window);
        let shown: Vec<ReikaWindow> = self.space.elements().cloned().collect();
        let own = |w: &&ReikaWindow| *w == window || dialogs.contains(w);
        let others = shown.iter().filter(|w| family.contains(w) && !own(w));
        for w in others
            .chain([window])
            .chain(dialogs.iter().filter(|w| shown.contains(w)))
        {
            self.space.raise_element(w, false);
        }
        self.refresh_dialogs();
        // A program's X11 menus stay above its windows: programs activate
        // their window with a menu open. Not other programs' (a stray menu
        // over a fullscreen game would turn VRR off).
        if window.x11().is_some() && !window.is_override_redirect() {
            let app = window.app_id();
            let menus: Vec<ReikaWindow> = self
                .space
                .elements()
                .filter(|w| w.is_override_redirect() && w.app_id() == app)
                .cloned()
                .collect();
            for menu in &menus {
                self.space.raise_element(menu, false);
            }
        }
        self.needs_redraw = true;
    }

    /// Gives a window keyboard focus and activation, and deactivates every
    /// other window, minimized ones and those on other desktops included.
    /// Every change sends a configure. Override-redirect windows are left
    /// out: the focus stays where it is (a program whose window loses it
    /// closes its menus, as Steam does).
    pub fn focus_window(&mut self, window: Option<&ReikaWindow>, serial: Serial) {
        if window.is_some_and(|w| w.is_override_redirect()) {
            return;
        }
        if self.is_locked() {
            // Unlocking focuses the first window in the order; new ones are
            // next in Alt+Tab.
            if let Some(window) = window.filter(|w| !self.focus_order.contains(w)) {
                let at = self.focus_order.len().min(1);
                self.focus_order.insert(at, window.clone());
            }
            return;
        }
        let all = self.all_windows();
        for w in &all {
            let active = Some(w) == window;
            if w.0.set_activated(active) {
                w.send_configure();
            }
        }
        if let Some(window) = window {
            // It has the attention it asked for.
            window.data().urgent = false;
            if self.switcher.is_none() {
                self.focus_order.retain(|w| w != window);
                self.focus_order.insert(0, window.clone());
            } else if !self.focus_order.contains(window) {
                let at = self.focus_order.len().min(1);
                self.focus_order.insert(at, window.clone());
            }
        }
        let _ = serial;
        self.set_keyboard_focus(window.and_then(|w| w.focus_target()));
        self.needs_redraw = true;
    }

    /// Focus after the focused window went away: the most recently used
    /// window that is still mapped.
    pub fn focus_next(&mut self) {
        if self.switch_holds_keyboard() {
            return;
        }
        let next = self
            .focus_order
            .iter()
            .find(|w| w.alive() && self.space.elements().any(|m| m == *w))
            .cloned();
        self.focus_window(next.as_ref(), SERIAL_COUNTER.next_serial());
    }

    pub fn window_destroyed(&mut self, window: &ReikaWindow) {
        let was_focused = self.focused_window().as_ref() == Some(window);
        let parent = self.parent_of(window);
        self.detach_dragged_window(window);
        self.space.unmap_elem(window);
        self.unmapped.retain(|w| w != window);
        self.minimized.retain(|w| w != window);
        self.forget_hidden(window);
        self.focus_order.retain(|w| w != window);
        let parent = parent.filter(|p| self.space.elements().any(|w| w == p));
        if was_focused && parent.is_some() {
            self.focus_window(parent.as_ref(), SERIAL_COUNTER.next_serial());
        } else if was_focused || self.focused_window().is_none() {
            self.focus_next();
        }
        self.needs_redraw = true;
    }

    /// Minimizes a window and its dialogs.
    pub fn minimize(&mut self, window: &ReikaWindow) {
        if !self.space.elements().any(|w| w == window) {
            return;
        }
        for dialog in self.dialogs_of(window) {
            if self.space.elements().any(|w| *w == dialog) {
                self.hide_minimized(&dialog);
                dialog.data().minimized_with_parent = true;
            }
        }
        self.hide_minimized(window);
        self.focus_next();
    }

    /// Minimizes only this window, and leaves the focus.
    fn hide_minimized(&mut self, window: &ReikaWindow) {
        self.finish_leaving(window);
        let Some(loc) = self.space.element_location(window) else {
            return;
        };
        window.data().minimized_at = Some(loc);
        self.space.unmap_elem(window);
        self.minimized.push(window.clone());
        tracing::info!(?loc, "window minimized");
        if window.0.set_activated(false) {
            window.send_configure();
        }
        if let Some(x) = window.x11() {
            let _ = x.set_hidden(true);
        }
    }

    /// Maps a minimized window where it was, raised and focused. One of
    /// another desktop goes back there, not shown or focused: programs ask
    /// for this, and may not switch desktops (`activate` does).
    pub fn unminimize(&mut self, window: &ReikaWindow) {
        if self.map_minimized(window) {
            self.focus_window(Some(window), SERIAL_COUNTER.next_serial());
        }
    }

    /// Like `unminimize`, but the focus stays where it is, and the focused
    /// window and those above it stay above this one.
    pub fn unminimize_behind(&mut self, window: &ReikaWindow) {
        let focused = self.focused_window();
        let above: Vec<ReikaWindow> = self
            .space
            .elements()
            .skip_while(|w| Some(*w) != focused.as_ref())
            .cloned()
            .collect();
        if self.map_minimized(window) {
            for w in &above {
                self.space.raise_element(w, false);
            }
        }
    }

    /// Takes a window out of the minimized ones, back to its desktop, with
    /// the dialogs that were minimized with it. Whether it is shown now.
    fn map_minimized(&mut self, window: &ReikaWindow) -> bool {
        if !self.minimized.contains(window) {
            return false;
        }
        let mut dialogs: Vec<(usize, ReikaWindow)> = self
            .dialogs_of(window)
            .into_iter()
            .map(|dialog| (self.ancestors(&dialog).len(), dialog))
            .collect();
        dialogs.sort_by_key(|(depth, _)| *depth);
        let shown = self.map_one_minimized(window);
        for (_, dialog) in dialogs {
            // One whose own parent stays minimized does, too.
            let parent = self.parent_of(&dialog);
            if dialog.data().minimized_with_parent && parent.is_none_or(|p| !self.minimized.contains(&p)) {
                self.map_one_minimized(&dialog);
            }
        }
        shown
    }

    fn map_one_minimized(&mut self, window: &ReikaWindow) -> bool {
        if !self.minimized.contains(window) {
            return false;
        }
        window.data().minimized_with_parent = false;
        self.minimized.retain(|w| w != window);
        let loc = window.data().minimized_at.take().unwrap_or_default();
        if let Some(x) = window.x11() {
            let _ = x.set_hidden(false);
        }
        let desk = self.window_desk(window);
        if desk != self.current_desk {
            self.desks[desk].hidden.push((window.clone(), loc));
            self.place(window, loc);
            return false;
        }
        self.place(window, loc);
        true
    }

    /// Restores a minimized window or focuses and raises a mapped one,
    /// showing its desktop first, and restores its parents. While locked,
    /// it is only marked urgent.
    pub fn activate(&mut self, window: &ReikaWindow) {
        if self.is_locked() {
            window.data().urgent = true;
            return;
        }
        let desk = self.window_desk(window);
        self.switch_desktop(desk);
        for parent in self.ancestors(window).iter().rev() {
            if self.window_desk(parent) == desk {
                self.map_minimized(parent);
            }
        }
        if self.minimized.contains(window) {
            self.unminimize(window);
        } else {
            self.raise(window);
            self.focus_window(Some(window), SERIAL_COUNTER.next_serial());
        }
    }

    pub fn save_restore(&self, window: &ReikaWindow) {
        // Snapped and maximized windows keep the geometry from before.
        if window.is_maximized() || window.is_fullscreen() || window.data().snap.is_some() {
            return;
        }
        if let Some(loc) = self.window_location(window) {
            window.data().restore = Some(Restore {
                loc,
                size: window.client_geometry().size,
            });
        }
    }

    /// Maximize fills the usable area less the frame.
    pub fn maximize(&mut self, window: &ReikaWindow) {
        self.save_restore(window);
        self.maximize_unsaved(window);
    }

    fn maximize_unsaved(&mut self, window: &ReikaWindow) {
        if let Some(output) = self.window_output(window) {
            self.maximize_on(window, &output);
        }
    }

    fn maximize_on(&mut self, window: &ReikaWindow, output: &Output) {
        let area = self.work_area(output);
        // It may still be fullscreen, and have its frame only after that.
        let extra = frame_extra(window.has_frame_otherwise(), window.titlebar_height());
        window.data().snap = None;
        snap::set_tiled(window, None);
        window.set_pending_state(xdg_toplevel::State::Maximized, true);
        window.set_pending_state(xdg_toplevel::State::Fullscreen, false);
        window.set_pending_size(Some((area.size.w - extra.w, area.size.h - extra.h).into()));
        window.send_configure();
        self.place_animated(window, area.loc);
        self.needs_redraw = true;
    }

    pub fn unmaximize(&mut self, window: &ReikaWindow) {
        let restore = window.data().restore.take();
        window.set_pending_state(xdg_toplevel::State::Maximized, false);
        window.set_pending_size(restore.map(|r| r.size));
        window.send_configure();
        if let Some(restore) = restore {
            self.place_animated(window, restore.loc);
        }
        self.needs_redraw = true;
    }

    pub fn toggle_maximize(&mut self, window: &ReikaWindow) {
        let pending = window.pending_has(xdg_toplevel::State::Maximized);
        if pending {
            self.unmaximize(window)
        } else {
            self.maximize(window)
        }
    }

    /// Fullscreen covers one output, without a frame. (The previous attempt
    /// had none until a game failed in daily use.)
    pub fn fullscreen(&mut self, window: &ReikaWindow, output: Option<Output>) {
        let Some(output) = output.or_else(|| self.window_output(window)) else {
            return;
        };
        let Some(geo) = self.space.output_geometry(&output) else {
            return;
        };
        self.save_restore(window);
        self.fullscreen_rect(window, geo, &output);
        self.place(window, geo.loc);
        self.raise(window);
        tracing::info!(output = output.name(), "window fullscreen");
    }

    /// Asks a window to cover `rect` fullscreen (an output, or for X11 the
    /// span of several outputs from `_NET_WM_FULLSCREEN_MONITORS`).
    pub fn fullscreen_rect(&mut self, window: &ReikaWindow, rect: Rectangle<i32, Logical>, output: &Output) {
        if let Some(t) = window.xdg() {
            let client = self.display_handle.get_client(t.wl_surface().id()).ok();
            let wl_output = client.and_then(|c| output.client_outputs(&c).next());
            t.with_pending_state(|state| state.fullscreen_output = wl_output);
        }
        window.set_pending_state(xdg_toplevel::State::Fullscreen, true);
        window.set_pending_size(Some(rect.size));
        window.send_configure();
        self.place(window, rect.loc);
    }

    /// Back to maximized or its tile, else to where it was before.
    pub fn unfullscreen(&mut self, window: &ReikaWindow) {
        // Kept until the window moves: it may be asked for again before.
        let restore = window.data().restore;
        let snap = window.data().snap;
        if let Some(t) = window.xdg() {
            t.with_pending_state(|state| state.fullscreen_output = None);
        }
        window.set_pending_state(xdg_toplevel::State::Fullscreen, false);
        window.set_pending_size(restore.map(|r| r.size));
        if window.pending_has(xdg_toplevel::State::Maximized) {
            self.maximize(window);
        } else if let Some(snap) = snap {
            self.snap_window(window, snap, None);
        } else if let Some(restore) = restore
            && !self.place_when_left(window, restore.loc)
        {
            window.data().restore = None;
            self.place(window, restore.loc);
        }
        // Once, with the size for where it goes.
        window.send_configure();
        self.needs_redraw = true;
    }

    /// Moves a window that has left fullscreen to its place. Keeps the
    /// frame's top-left in place when a client resizes itself, and the
    /// opposite edge in place during an interactive resize from the top or
    /// left. Called on every toplevel commit.
    pub fn window_committed(&mut self, window: &ReikaWindow) {
        if window.data().leaving.is_some() && !window.is_fullscreen() {
            self.finish_leaving(window);
        }
        let Some(loc) = self.space.element_location(window) else {
            return;
        };
        let resize = window.data().resize;
        let Some(resize) = resize else { return };
        use xdg_toplevel::ResizeEdge as E;
        let size = window.client_geometry().size;
        let mut new_loc = loc;
        if matches!(resize.edges, E::Left | E::TopLeft | E::BottomLeft) {
            new_loc.x = resize.initial_loc.x + (resize.initial_size.w - size.w);
        }
        if matches!(resize.edges, E::Top | E::TopLeft | E::TopRight) {
            new_loc.y = resize.initial_loc.y + (resize.initial_size.h - size.h);
        }
        if new_loc != loc {
            self.place(window, new_loc);
        }
        let resizing = window.has_state(xdg_toplevel::State::Resizing);
        if resize.done && !resizing {
            window.data().resize = None;
        }
    }

    pub fn close(&mut self, window: &ReikaWindow) {
        window.send_close();
    }

    /// The window and frame part under a point, top first.
    pub fn window_under(&self, point: Point<f64, Logical>) -> Option<(ReikaWindow, Point<i32, Logical>)> {
        self.space.element_under(point).map(|(w, loc)| (w.clone(), loc))
    }

    /// Starts an interactive move with the pointer.
    pub fn start_move(
        &mut self,
        window: &ReikaWindow,
        start: smithay::input::pointer::GrabStartData<Reika>,
        serial: Serial,
    ) {
        let Some(initial) = self.space.element_location(window).filter(|_| !self.is_locked()) else {
            return;
        };
        self.grab_cursor = Some(smithay::input::pointer::CursorIcon::Move);
        self.moving = Some(window.clone());
        let grab = grabs::MoveGrab {
            start,
            window: window.clone(),
            initial_loc: initial,
            restore_on_drag: window.is_maximized() || window.data().snap.is_some(),
        };
        self.seat
            .get_pointer()
            .expect("pointer")
            .set_grab(self, grab, serial, Focus::Clear);
    }

    /// Starts an interactive resize with the pointer.
    pub fn start_resize(
        &mut self,
        window: &ReikaWindow,
        edges: xdg_toplevel::ResizeEdge,
        start: smithay::input::pointer::GrabStartData<Reika>,
        serial: Serial,
    ) {
        let Some(initial_loc) = self.space.element_location(window).filter(|_| !self.is_locked()) else {
            return;
        };
        let initial_size = window.client_geometry().size;
        self.leave_tile(window);
        window.data().resize = Some(Resize {
            edges,
            initial_loc,
            initial_size,
            done: false,
        });
        window.set_pending_state(xdg_toplevel::State::Resizing, true);
        window.send_configure();
        self.grab_cursor = Some(frame_cursor(FramePart::Edge(edges)));
        let grab = grabs::ResizeGrab {
            start,
            window: window.clone(),
            edges,
            initial_size,
            initial_loc,
            last_size: initial_size,
        };
        self.seat
            .get_pointer()
            .expect("pointer")
            .set_grab(self, grab, serial, Focus::Clear);
    }

    /// Logs geometry for development scripts and tests.
    pub fn describe_window(&self, window: &ReikaWindow) -> String {
        let loc = self.space.element_location(window);
        let geo = SpaceElement::geometry(window);
        format!(
            "frame at {loc:?}, size {:?}, framed {}",
            geo.size,
            window.has_frame()
        )
    }

    pub fn wl_focus_is(&self, window: &ReikaWindow) -> bool {
        self.seat
            .get_keyboard()
            .and_then(|k| k.current_focus())
            .is_some_and(|f| window.focus_target().as_ref() == Some(&f))
    }
}

/// The client size of a new window. One that is larger than the space is
/// asked to be smaller: the bounds that it got are only a hint, which GTK's
/// file picker does not follow, and its lowest part could not be reached.
/// Not below its own minimum, and not X11 ones, where games need their size.
fn fit(window: &ReikaWindow, space: Size<i32, Logical>) -> Size<i32, Logical> {
    let size = window.client_geometry().size;
    let special = window.pending_has(xdg_toplevel::State::Maximized)
        || window.pending_has(xdg_toplevel::State::Fullscreen);
    if window.xdg().is_none() || special {
        return size;
    }
    let (min, _) = window.size_limits();
    let fit = |size: i32, space: i32, min: i32| size.min(space.max(min).max(1));
    let fitted = Size::from((fit(size.w, space.w, min.w), fit(size.h, space.h, min.h)));
    if fitted != size {
        window.set_pending_size(Some(fitted));
        window.send_configure();
    }
    fitted
}

/// Keeps the title bar reachable: the frame's top-left inside the area, and
/// as much of the window as fits.
fn clamp_to_area(
    loc: Point<i32, Logical>,
    size: Size<i32, Logical>,
    area: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    let max_x = (area.loc.x + area.size.w - size.w).max(area.loc.x);
    let max_y = (area.loc.y + area.size.h - size.h).max(area.loc.y);
    (loc.x.clamp(area.loc.x, max_x), loc.y.clamp(area.loc.y, max_y)).into()
}
