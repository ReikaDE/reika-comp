// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Presentation feedback (`wp_presentation`): when a surface's contents
//! were shown.
//!
//! - **It travels with the frame** it was drawn into, and is sent when that
//!   frame is shown. A frame that is dropped discards its feedback.
//! - **Each surface belongs to one output,** the one it is mostly on, of
//!   those that show anything; only that output's frames answer. A window's
//!   frame callbacks come from its output, too (`render::send_frames`).
//! - **What is not shown is discarded at once:** surfaces that are covered,
//!   hidden, or behind the lock, and those on outputs that show nothing. A
//!   program that waits for its feedback before it draws again would hang.
//! - **Visible contents that change nothing** wait for the next frame: there
//!   is none to report.
//! - **Only surfaces that asked are looked at,** so frames cost nothing more
//!   when no program asks.

use std::time::Duration;

use smithay::{
    backend::renderer::{
        element::{RenderElementPresentationState, RenderElementStates},
        utils::with_renderer_surface_state,
    },
    desktop::utils::SurfacePresentationFeedback,
    input::pointer::CursorImageStatus,
    output::Output,
    reexports::{
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
        wayland_server::{DisplayHandle, protocol::wl_surface::WlSurface},
    },
    utils::{Clock, ClockSource, Logical, Monotonic, Point, Rectangle},
    wayland::{
        compositor::with_states,
        presentation::{PresentationFeedbackCachedState, PresentationState as Global, Refresh},
    },
};

use crate::{shell::root_of, state::Reika};

const CLOCK: u32 = Monotonic::ID as u32;

#[derive(Debug, Default)]
pub struct PresentationState {
    /// Surfaces with feedback for contents that are in no frame yet.
    pub waiting: Vec<WlSurface>,
    /// Outputs that are off or held. (While an output is drawn, the backend
    /// cannot be asked.)
    dark: Vec<Output>,
}

impl PresentationState {
    pub fn new(dh: &DisplayHandle) -> PresentationState {
        Global::new::<Reika>(dh, CLOCK);
        PresentationState::default()
    }
}

/// The feedback for what a frame shows, kept with it until it is shown.
/// Dropped instead, it is discarded.
#[derive(Debug)]
pub struct Feedback {
    surfaces: Vec<SurfacePresentationFeedback>,
    refresh: Refresh,
}

impl Feedback {
    /// The frame was shown on `output`, at a time of the monotonic clock.
    pub fn shown(mut self, output: &Output, time: Duration, sequence: u64, flags: Kind) {
        for surface in &mut self.surfaces {
            surface.presented(output, CLOCK, time, self.refresh, sequence, flags);
        }
    }

    /// Like `shown`, without anything from the hardware: now, with no
    /// sequence number, hardware clock, or vertical sync.
    pub fn shown_now(self, output: &Output) {
        self.shown(output, now(), 0, Kind::empty());
    }
}

/// The time clients are told.
pub fn now() -> Duration {
    Clock::<Monotonic>::new().now().into()
}

/// How long an output shows a frame: at least this long while its refresh
/// rate is variable.
pub fn refresh(output: &Output, variable: bool) -> Refresh {
    let rate = output.current_mode().map_or(0, |m| m.refresh);
    if rate <= 0 {
        return Refresh::Unknown;
    }
    // The rate is in millihertz.
    let interval = Duration::from_nanos(1_000_000_000_000 / rate as u64);
    match variable {
        true => Refresh::Variable(interval),
        false => Refresh::Fixed(interval),
    }
}

fn has_feedback(surface: &WlSurface) -> bool {
    with_states(surface, |states| {
        let cache = &states.cached_state;
        cache.has::<PresentationFeedbackCachedState>()
            && !cache
                .get::<PresentationFeedbackCachedState>()
                .current()
                .callbacks
                .is_empty()
    })
}

fn take(surface: &WlSurface, flags: Kind) -> Option<SurfacePresentationFeedback> {
    with_states(surface, |states| {
        SurfacePresentationFeedback::from_states(states, flags)
    })
}

impl Reika {
    /// Call on every commit, when its contents take effect.
    pub fn presentation_committed(&mut self, surface: &WlSurface) {
        if has_feedback(surface) && !self.presentation.waiting.contains(surface) {
            self.presentation.waiting.push(surface.clone());
        }
    }

    /// Takes the feedback for what an output's frame shows, with the states
    /// it was drawn with, and discards that of its surfaces that are not
    /// visible. Visible ones keep theirs when nothing `changed`: the frame
    /// is not shown then.
    pub fn take_feedback(
        &mut self,
        output: &Output,
        states: &RenderElementStates,
        changed: bool,
        refresh: Refresh,
    ) -> Feedback {
        let mut surfaces = Vec::new();
        for surface in std::mem::take(&mut self.presentation.waiting) {
            if self.presenting_output(&surface).as_ref() != Some(output) {
                self.presentation.waiting.push(surface);
                continue;
            }
            match states
                .element_render_state(&surface)
                .map(|s| s.presentation_state)
            {
                None | Some(RenderElementPresentationState::Skipped) => drop(take(&surface, Kind::empty())),
                Some(_) if !changed => self.presentation.waiting.push(surface),
                // Smithay says so of the cursor plane, too, which shows a copy.
                Some(RenderElementPresentationState::ZeroCopy) if !self.is_cursor(&surface) => {
                    surfaces.extend(take(&surface, Kind::ZeroCopy));
                }
                Some(_) => surfaces.extend(take(&surface, Kind::empty())),
            }
        }
        Feedback { surfaces, refresh }
    }

    /// Runs after every round: discards the feedback of surfaces that no
    /// frame will show.
    pub fn refresh_presentation(&mut self) {
        let mut dark = self.outputs();
        dark.retain(|o| !self.is_on(o) || self.backend.is_held(o));
        self.presentation.dark = dark;
        for surface in std::mem::take(&mut self.presentation.waiting) {
            if self.backend.is_shown() && self.presenting_output(&surface).is_some() {
                self.presentation.waiting.push(surface);
            } else {
                drop(take(&surface, Kind::empty()));
            }
        }
    }

    fn is_cursor(&self, surface: &WlSurface) -> bool {
        matches!(self.effective_cursor(), CursorImageStatus::Surface(s) if s == root_of(surface))
    }

    /// The output whose frames answer for a surface; none if no frame can
    /// show it.
    pub fn presenting_output(&self, surface: &WlSurface) -> Option<Output> {
        self.main_output(surface)
            .filter(|o| !self.presentation.dark.contains(o))
    }

    /// The output that a surface is on; of several, a dark one only if all
    /// are.
    fn main_output(&self, surface: &WlSurface) -> Option<Output> {
        let size = with_renderer_surface_state(surface, |state| state.surface_size())??;
        let at = |point: Point<f64, Logical>| self.space.output_under(point).next().cloned();
        let root = root_of(surface);
        if self.is_cursor(surface) {
            return at(self.seat.get_pointer().expect("pointer").current_location());
        }
        if self.is_locked() {
            let mut outputs = self.space.outputs();
            return outputs.find(|o| self.lock_surface(o) == Some(&root)).cloned();
        }
        if self.dnd_icon.as_ref() == Some(&root) {
            return at(self.drag_location());
        }
        if self.im_popup.as_ref().is_some_and(|p| p.wl_surface() == &root) {
            return at(self.im_popup_location()?.to_f64());
        }
        let rect = Rectangle::new(self.surface_origin(surface)?, size);
        let areas = self.space.outputs().filter_map(|o| {
            let shown = self.space.output_geometry(o)?.intersection(rect)?.size;
            Some((o, i64::from(shown.w) * i64::from(shown.h)))
        });
        let dark = |o: &Output| self.presentation.dark.contains(o);
        let (output, _) = areas.min_by_key(|(o, area)| (dark(o), std::cmp::Reverse(*area)))?;
        Some(output.clone())
    }
}
