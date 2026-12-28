// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Snapping: halves, quarters, and any other part of the usable area, with
//! gaps, from a drag to a screen edge or corner, from keys, and from window
//! rules.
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
    /// Any other part of the usable area.
    Part(Part),
}

/// A part of the usable area, by its edges in units of 1/[`Part::WHOLE`] of
/// the area. Parts that meet have the same number for the edge between them,
/// so they meet on the screen, too, whatever its size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

impl Part {
    /// Halves to tenths, sixteenths, and percents are whole numbers of it.
    pub const WHOLE: u32 = 25200;

    /// The whole area.
    pub const ALL: Part = Part {
        left: 0,
        top: 0,
        right: Part::WHOLE,
        bottom: Part::WHOLE,
    };

    /// None if it is empty or not within the area.
    pub fn new(left: u32, top: u32, right: u32, bottom: u32) -> Option<Part> {
        let within = left < right && top < bottom && right <= Part::WHOLE && bottom <= Part::WHOLE;
        within.then_some(Part {
            left,
            top,
            right,
            bottom,
        })
    }
}

/// `X Y WIDTH HEIGHT` as parts of the area: `2/3 0 1/3 1`, `0.6 0 0.4 0.5`.
impl std::str::FromStr for Part {
    type Err = String;

    fn from_str(s: &str) -> Result<Part, String> {
        let number = |s: &str| -> Option<f64> {
            let value = match s.split_once('/') {
                Some((a, b)) => f64::from(a.parse::<u16>().ok()?) / f64::from(b.parse::<u16>().ok()?),
                None => s.parse().ok()?,
            };
            (0.0..=1.0).contains(&value).then_some(value)
        };
        let numbers: Option<Vec<f64>> = s.split_whitespace().map(number).collect();
        let part = match numbers.as_deref() {
            Some(&[x, y, w, h]) => {
                let edge = |v: f64| (v * f64::from(Part::WHOLE)).round() as u32;
                Part::new(edge(x), edge(y), edge(x + w), edge(y + h))
            }
            _ => None,
        };
        part.ok_or_else(|| {
            format!("{s:?} is no part of the screen (X Y WIDTH HEIGHT, from 0 to 1, such as 2/3 0 1/3 1)")
        })
    }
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
            _ if s.starts_with(|c: char| c.is_ascii_digit()) => Snap::Part(s.parse()?),
            _ => {
                return Err(format!(
                    "unknown snap {s:?} (left, right, top-left, top-right, bottom-left, bottom-right, \
                     or X Y WIDTH HEIGHT)"
                ));
            }
        })
    }
}

impl Snap {
    pub fn part(self) -> Part {
        const HALF: u32 = Part::WHOLE / 2;
        const WHOLE: u32 = Part::WHOLE;
        let (left, top, right, bottom) = match self {
            Snap::Left => (0, 0, HALF, WHOLE),
            Snap::Right => (HALF, 0, WHOLE, WHOLE),
            Snap::TopLeft => (0, 0, HALF, HALF),
            Snap::TopRight => (HALF, 0, WHOLE, HALF),
            Snap::BottomLeft => (0, HALF, HALF, WHOLE),
            Snap::BottomRight => (HALF, HALF, WHOLE, WHOLE),
            Snap::Part(part) => return part,
        };
        Part {
            left,
            top,
            right,
            bottom,
        }
    }

    /// The frame rectangle in a usable area, `gap` from the edges and from
    /// the neighboring tiles.
    pub fn rect(self, area: Rectangle<i32, Logical>, gap: i32) -> Rectangle<i32, Logical> {
        // Each tile with the gap after it: these fill the area less the gap
        // before the first one.
        let along = |start: i32, length: i32, from: u32, to: u32| {
            let at = |edge: u32| {
                let length = i64::from((length - gap).max(0));
                (length * i64::from(edge) / i64::from(Part::WHOLE)) as i32
            };
            (start + gap + at(from), (at(to) - at(from) - gap).max(1))
        };
        let part = self.part();
        let (x, w) = along(area.loc.x, area.size.w, part.left, part.right);
        let (y, h) = along(area.loc.y, area.size.h, part.top, part.bottom);
        Rectangle::new((x, y).into(), (w, h).into())
    }

    /// Each tiled state of `xdg_toplevel`, and whether it is set: for the
    /// edges that touch the side of the area.
    fn tiled(self) -> [(State, bool); 4] {
        let part = self.part();
        [
            (State::TiledLeft, part.left == 0),
            (State::TiledRight, part.right == Part::WHOLE),
            (State::TiledTop, part.top == 0),
            (State::TiledBottom, part.bottom == Part::WHOLE),
        ]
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
        set_tiled(window, Some(snap));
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
        set_tiled(window, None);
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
            set_tiled(window, None);
        }
    }
}

/// Sets the tiled states of a tile, or none.
pub fn set_tiled(window: &ReikaWindow, snap: Option<Snap>) {
    // Any will do: none of its states is set.
    for (state, on) in snap.unwrap_or(Snap::Left).tiled() {
        window.set_pending_state(state, on && snap.is_some());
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

    /// The design's six layouts, as the snap menu offers them.
    const LAYOUTS: [&[&str]; 6] = [
        &["0 0 1/2 1", "1/2 0 1/2 1"],
        &["0 0 2/3 1", "2/3 0 1/3 1"],
        &["0 0 1/3 1", "1/3 0 1/3 1", "2/3 0 1/3 1"],
        &["0 0 0.6 1", "0.6 0 0.4 0.5", "0.6 0.5 0.4 0.5"],
        &["0 0 1/2 1/2", "1/2 0 1/2 1/2", "0 1/2 1/2 1/2", "1/2 1/2 1/2 1/2"],
        &["0 0 1 1"],
    ];

    #[test]
    fn layouts_fill_the_area_with_one_gap_everywhere() {
        // Odd sizes, and screens at 125 % and 150 %, too.
        for size in [(1920, 1050), (1537, 863), (2560, 1410), (1280, 770), (1001, 667)] {
            for gap in [0, 1, 7, 8, 64] {
                let area = Rectangle::new((-5, 30).into(), size.into());
                let case = format!("{size:?}, gap {gap}");
                for layout in LAYOUTS {
                    // Each tile with its gap to the right and below.
                    let tiles: Vec<Rectangle<i32, Logical>> = layout
                        .iter()
                        .map(|s| s.parse::<Snap>().unwrap().rect(area, gap))
                        .map(|r| Rectangle::new(r.loc, (r.size.w + gap, r.size.h + gap).into()))
                        .collect();
                    let inner = Rectangle::<i32, Logical>::new(
                        (area.loc.x + gap, area.loc.y + gap).into(),
                        (area.size.w - gap, area.size.h - gap).into(),
                    );
                    for (i, a) in tiles.iter().enumerate() {
                        assert!(inner.contains_rect(*a), "{case}: {layout:?} {a:?}");
                        for b in &tiles[i + 1..] {
                            assert!(!a.overlaps(*b), "{case}: {layout:?} {a:?} {b:?}");
                        }
                    }
                    let covered: i64 = tiles
                        .iter()
                        .map(|t| i64::from(t.size.w) * i64::from(t.size.h))
                        .sum();
                    let whole = i64::from(inner.size.w) * i64::from(inner.size.h);
                    assert_eq!(covered, whole, "{case}: {layout:?}");
                }
            }
        }
    }

    #[test]
    fn named_tiles_are_parts() {
        let area = Rectangle::new((3, 30).into(), (1537, 863).into());
        for (name, part) in [
            ("left", "0 0 1/2 1"),
            ("right", "0.5 0 0.5 1"),
            ("top-left", "0 0 1/2 1/2"),
            ("top-right", "1/2 0 1/2 1/2"),
            ("bottom-left", "0 1/2 1/2 1/2"),
            ("bottom-right", "1/2 1/2 1/2 1/2"),
        ] {
            let (name, part): (Snap, Snap) = (name.parse().unwrap(), part.parse().unwrap());
            assert_eq!(name.rect(area, 8), part.rect(area, 8), "{name:?}");
            assert_eq!(name.tiled(), part.tiled(), "{name:?}");
        }
    }

    #[test]
    fn a_middle_tile_touches_only_above_and_below() {
        let middle: Snap = "1/3 0 1/3 1".parse().unwrap();
        let on: Vec<State> = middle.tiled().iter().filter(|t| t.1).map(|t| t.0).collect();
        assert_eq!(on, [State::TiledTop, State::TiledBottom]);
    }

    #[test]
    fn what_is_no_part_is_refused() {
        for s in [
            "",
            "middle",
            "0 0 1",
            "0 0 1 1 1",
            "0 0 0 1",
            "2/3 0 1/2 1",
            "0 0 1/0 1",
            "0/0 0 1 1",
            "0 0 -1 1",
            "0 0 1.5 1",
            "0 0 nan 1",
            "0 0 1/3/1 1",
            "0 0 0.00001 1",
        ] {
            assert!(s.parse::<Snap>().is_err(), "{s:?}");
        }
    }

    #[test]
    fn a_tiny_area_still_has_a_size() {
        let r = Snap::BottomRight.rect(Rectangle::from_size((40, 20).into()), 64);
        assert_eq!(r.size, (1, 1).into());
    }
}
