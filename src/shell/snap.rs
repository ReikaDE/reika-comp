// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Snapping: halves and quarters of the usable area, with gaps, from a drag
//! to a screen edge or corner, from Meta+arrows, and from window rules.
//!
//! A snapped window keeps the geometry it had before, for restoring. It is
//! square (no chamfer), and Wayland clients are told which edges are tiled
//! so client-drawn decorations square their corners too.

use smithay::{
    output::Output,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State,
    utils::{Logical, Point, Rectangle},
};

use super::{ReikaWindow, frame_extra};
use crate::state::Reika;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Snap {
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// What a drag to an edge or corner would do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    Snap(Snap),
    Maximize,
}

impl std::str::FromStr for Snap {
    type Err = String;

    fn from_str(s: &str) -> Result<Snap, String> {
        Ok(match s {
            "left" => Snap::Left,
            "right" => Snap::Right,
            "top-left" => Snap::TopLeft,
            "top-right" => Snap::TopRight,
            "bottom-left" => Snap::BottomLeft,
            "bottom-right" => Snap::BottomRight,
            _ => {
                return Err(format!(
                    "unknown snap {s:?} (left, right, top-left, top-right, bottom-left, bottom-right)"
                ));
            }
        })
    }
}

const TILED: [State; 4] = [
    State::TiledLeft,
    State::TiledRight,
    State::TiledTop,
    State::TiledBottom,
];

impl Snap {
    /// The frame rectangle in a usable area, `gap` from the edges and from
    /// the neighboring tiles.
    pub fn rect(self, area: Rectangle<i32, Logical>, gap: i32) -> Rectangle<i32, Logical> {
        let (x, y) = (area.loc.x + gap, area.loc.y + gap);
        let (w, h) = (area.size.w - 2 * gap, area.size.h - 2 * gap);
        let left_w = (w - gap) / 2;
        let right_w = w - gap - left_w;
        let top_h = (h - gap) / 2;
        let bottom_h = h - gap - top_h;
        let (right_x, bottom_y) = (x + left_w + gap, y + top_h + gap);
        let (x, y, w, h) = match self {
            Snap::Left => (x, y, left_w, h),
            Snap::Right => (right_x, y, right_w, h),
            Snap::TopLeft => (x, y, left_w, top_h),
            Snap::TopRight => (right_x, y, right_w, top_h),
            Snap::BottomLeft => (x, bottom_y, left_w, bottom_h),
            Snap::BottomRight => (right_x, bottom_y, right_w, bottom_h),
        };
        Rectangle::new((x, y).into(), (w.max(1), h.max(1)).into())
    }

    /// The edges that touch the side of the area (`xdg_toplevel` tiled states).
    fn tiled(self) -> &'static [State] {
        match self {
            Snap::Left => &[State::TiledLeft, State::TiledTop, State::TiledBottom],
            Snap::Right => &[State::TiledRight, State::TiledTop, State::TiledBottom],
            Snap::TopLeft => &[State::TiledLeft, State::TiledTop],
            Snap::TopRight => &[State::TiledRight, State::TiledTop],
            Snap::BottomLeft => &[State::TiledLeft, State::TiledBottom],
            Snap::BottomRight => &[State::TiledRight, State::TiledBottom],
        }
    }
}

/// How close to a screen edge the pointer must be to snap.
const EDGE: f64 = 2.0;
/// The same for a finger, which a raised bezel keeps from the very edge.
pub const TOUCH_EDGE: f64 = 32.0;
/// Length of the corner regions along each edge, logical pixels.
const CORNER: f64 = 96.0;

impl Reika {
    /// Gaps between tiles and at the edges, from the settings.
    pub fn gaps(&self) -> i32 {
        self.settings.windows.gaps.min(64) as i32
    }

    /// The zone under the pointer during a drag: at an edge of the screen
    /// that has no other screen beyond it.
    pub fn zone_at(&self, pos: Point<f64, Logical>) -> Option<(Output, Zone)> {
        let output = self.space.output_under(pos).next()?.clone();
        let geo = self.space.output_geometry(&output)?.to_f64();
        let open = |x: f64, y: f64| {
            self.space
                .output_under(Point::<f64, Logical>::from((x, y)))
                .next()
                .is_none()
        };
        let (x0, y0) = (geo.loc.x, geo.loc.y);
        let (x1, y1) = (x0 + geo.size.w, y0 + geo.size.h);
        const { assert!(TOUCH_EDGE < CORNER) };
        let edge = if self.touch_pointer.is_some() {
            TOUCH_EDGE
        } else {
            EDGE
        };
        let left = pos.x < x0 + edge && open(x0 - 1.0, pos.y);
        let right = pos.x >= x1 - edge && open(x1 + 1.0, pos.y);
        let top = pos.y < y0 + edge && open(pos.x, y0 - 1.0);
        let bottom = pos.y >= y1 - edge && open(pos.x, y1 + 1.0);
        let near_top = pos.y < y0 + CORNER;
        let near_bottom = pos.y >= y1 - CORNER;
        let near_left = pos.x < x0 + CORNER;
        let near_right = pos.x >= x1 - CORNER;
        let zone = if (left && near_top) || (top && near_left) {
            Zone::Snap(Snap::TopLeft)
        } else if (right && near_top) || (top && near_right) {
            Zone::Snap(Snap::TopRight)
        } else if (left && near_bottom) || (bottom && near_left) {
            Zone::Snap(Snap::BottomLeft)
        } else if (right && near_bottom) || (bottom && near_right) {
            Zone::Snap(Snap::BottomRight)
        } else if left {
            Zone::Snap(Snap::Left)
        } else if right {
            Zone::Snap(Snap::Right)
        } else if top {
            Zone::Maximize
        } else {
            return None;
        };
        Some((output, zone))
    }

    /// The frame rectangle a zone stands for.
    pub fn zone_rect(&self, output: &Output, zone: Zone) -> Rectangle<i32, Logical> {
        let area = self.work_area(output);
        match zone {
            Zone::Snap(snap) => snap.rect(area, self.gaps()),
            Zone::Maximize => area,
        }
    }

    /// Snaps a window on an output (default: the one it is mostly on). Not
    /// one that is to be fullscreen. One that is still fullscreen, but is to
    /// leave, moves when its program answers.
    pub fn snap_window(&mut self, window: &ReikaWindow, snap: Snap, output: Option<Output>) {
        if window.pending_has(State::Fullscreen) {
            return;
        }
        let Some(output) = output.or_else(|| self.window_output(window)) else {
            return;
        };
        self.save_restore(window);
        let rect = snap.rect(self.work_area(&output), self.gaps());
        let extra = frame_extra(window.has_frame_otherwise(), window.titlebar_height());
        window.data().snap = Some(snap);
        window.set_pending_state(State::Maximized, false);
        set_tiled(window, snap.tiled());
        window.set_pending_size(Some((rect.size.w - extra.w, rect.size.h - extra.h).into()));
        window.send_configure();
        self.place_animated(window, rect.loc);
        tracing::info!(?snap, output = output.name(), "window snapped");
    }

    /// Takes a window out of its tile, back to the geometry it had before.
    pub fn unsnap(&mut self, window: &ReikaWindow) {
        if window.data().snap.take().is_none() {
            return;
        }
        let restore = window.data().restore.take();
        set_tiled(window, &[]);
        window.set_pending_size(restore.map(|r| r.size));
        window.send_configure();
        if let Some(restore) = restore {
            self.place_animated(window, restore.loc);
        }
    }

    /// Meta+Down: a maximized or snapped window goes back to its own geometry.
    pub fn restore_window(&mut self, window: &ReikaWindow) {
        if window.is_maximized() || window.pending_has(State::Maximized) {
            self.unmaximize(window);
        } else {
            self.unsnap(window);
        }
    }

    /// Fits a maximized or snapped window again (the usable area or the
    /// frame changed). Goes by the state asked for last: a window that was
    /// hidden may not have answered yet. Fullscreen windows are left alone.
    pub fn refit(&mut self, window: &ReikaWindow) {
        if window.pending_has(State::Fullscreen) {
            return;
        }
        // Read first: the window's data must not stay borrowed while it is snapped again.
        let snap = window.data().snap;
        if window.pending_has(State::Maximized) {
            self.maximize(window);
        } else if let Some(snap) = snap {
            self.snap_window(window, snap, None);
        }
    }

    /// Forgets the tile when the user resizes a snapped window by hand.
    pub fn leave_tile(&mut self, window: &ReikaWindow) {
        if window.data().snap.take().is_some() {
            window.data().restore = None;
            set_tiled(window, &[]);
        }
    }
}

/// Sets exactly these tiled states.
pub fn set_tiled(window: &ReikaWindow, states: &[State]) {
    for state in TILED {
        window.set_pending_state(state, states.contains(&state));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_share_the_area_with_gaps() {
        let area = Rectangle::new((0, 30).into(), (1920, 1050).into());
        let l = Snap::Left.rect(area, 8);
        let r = Snap::Right.rect(area, 8);
        assert_eq!(l, Rectangle::new((8, 38).into(), (948, 1034).into()));
        assert_eq!(r.loc.x, l.loc.x + l.size.w + 8, "one gap between");
        assert_eq!(r.loc.x + r.size.w, 1920 - 8, "one gap at the edge");
        let tl = Snap::TopLeft.rect(area, 8);
        let bl = Snap::BottomLeft.rect(area, 8);
        assert_eq!(bl.loc.y, tl.loc.y + tl.size.h + 8);
        assert_eq!(bl.loc.y + bl.size.h, 30 + 1050 - 8);
        // No gaps: the halves meet.
        let l0 = Snap::Left.rect(area, 0);
        let r0 = Snap::Right.rect(area, 0);
        assert_eq!(l0.loc.x + l0.size.w, r0.loc.x);
        assert_eq!(l0.size.w + r0.size.w, 1920);
    }
}
