// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Leaving fullscreen: the window moves when its program answers. Moved
//! before that, it reached another output while it was still fullscreen,
//! and as large, and turned VRR on there for a moment.

mod common;

use common::*;
use reika_comp::{
    Options,
    backend::headless,
    config::Rule,
    shell::{ReikaWindow, Snap, Zone},
};
use smithay::utils::{Logical, Point, Rectangle};
use wayland_protocols::xdg::shell::client::xdg_toplevel::State;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
};

const RED: u32 = 0xffff_0000;
const SIZE: (i32, i32) = (400, 300);
/// Where the window is before it is fullscreen.
const PLACE: (i32, i32) = (300, 200);
/// Another monitor beside, and one below.
const BESIDE: [&str; 2] = ["1280x800", "1280x800"];
const BELOW: [&str; 2] = ["1280x800", "1280x800+0,800"];
/// Height of the panel at the top.
const PANEL: i32 = 34;

struct Program {
    f: Fixture,
    c: TestClient,
    w: TestWindow,
    sw: ReikaWindow,
    _panel: TestLayer,
}

/// A fullscreen window on the first output, which has a panel. It was at
/// `PLACE`, or maximized from there.
fn fullscreen(outputs: &[&str], maximized: bool, animations: bool) -> Program {
    let options = Options {
        animations: Some(animations),
        ..Default::default()
    };
    let mut f = Fixture::with_options(outputs, options);
    let mut c = f.client();
    let panel = c.layer(
        Layer::Top,
        Anchor::Top | Anchor::Left | Anchor::Right,
        (0, PANEL as u32),
        PANEL,
        KeyboardInteractivity::None,
    );
    f.roundtrip(&mut c);
    c.draw_layer(&panel, RED);
    f.roundtrip(&mut c);
    let (w, sw) = window(&mut f, &mut c);
    let mut t = Program {
        f,
        c,
        w,
        sw,
        _panel: panel,
    };
    t.f.state.place(&t.sw, PLACE.into());
    if maximized {
        t.f.state.maximize(&t.sw);
        t.answer();
    }
    t.f.state.fullscreen(&t.sw, None);
    t.answer();
    t.sw.data().anim = None;
    assert_eq!(t.covered(), [true, false]);
    t
}

fn window(f: &mut Fixture, c: &mut TestClient) -> (TestWindow, ReikaWindow) {
    let w = c.toplevel(true);
    f.roundtrip(c);
    for _ in 0..2 {
        c.ack_and_draw(&w, Some(SIZE), RED);
        f.roundtrip(c);
    }
    let sw = f.window(&w);
    (w, sw)
}

impl Program {
    /// Sends what the program asked for. It does not answer yet.
    fn ask(&mut self) {
        self.f.roundtrip(&mut self.c);
    }

    fn answer(&mut self) {
        self.ask();
        self.c.ack_and_draw(&self.w, Some(SIZE), RED);
        self.f.roundtrip(&mut self.c);
    }

    fn at(&self) -> Point<i32, Logical> {
        self.f.state.window_location(&self.sw).unwrap()
    }

    /// The outputs with a fullscreen window on top: they use VRR.
    fn covered(&self) -> Vec<bool> {
        let outputs = self.f.state.outputs();
        outputs
            .iter()
            .map(|o| self.f.state.fullscreen_on_top(o))
            .collect()
    }

    /// It still covers the first output, and only that.
    #[track_caller]
    fn assert_waits(&self, case: &str) {
        assert_eq!(self.at(), (0, 0).into(), "{case}");
        assert_eq!(self.covered(), [true, false], "{case}");
        assert!(self.sw.data().anim.is_none(), "{case}: not drawn elsewhere");
    }
}

#[test]
fn a_window_moves_when_its_program_answers() {
    for animations in [false, true] {
        // Asking again before the answer (Meta+F twice) changes nothing.
        for times in [1, 2] {
            let mut t = fullscreen(&BESIDE, false, animations);
            for _ in 0..times {
                t.f.state.unfullscreen(&t.sw);
                t.ask();
                assert!(!t.c.last_configure(&t.w).has(State::Fullscreen));
                assert_eq!(t.c.last_configure(&t.w).size, SIZE);
                t.assert_waits("no answer");
            }
            // Contents without the answer.
            t.c.frame(&t.w.surface);
            t.ask();
            t.assert_waits("a frame without the answer");
            t.answer();
            assert_eq!(t.at(), PLACE.into());
            assert_eq!(t.covered(), [false, false]);

            // It is an ordinary window now: nothing is left to go back to.
            t.f.state.place(&t.sw, (500, 300).into());
            t.w.toplevel.unset_maximized();
            t.answer();
            assert_eq!(t.at(), (500, 300).into());
        }
    }
}

#[test]
fn to_maximized_as_well() {
    for animations in [false, true] {
        for was_maximized in [false, true] {
            let case = format!("animations: {animations}, was maximized: {was_maximized}");
            let mut t = fullscreen(&BELOW, was_maximized, animations);
            if was_maximized {
                t.f.state.unfullscreen(&t.sw);
            } else {
                t.f.state.maximize(&t.sw);
            }
            t.ask();
            assert!(t.c.last_configure(&t.w).has(State::Maximized), "{case}");
            t.assert_waits(&case);
            t.answer();
            assert_eq!(t.at(), (0, PANEL).into(), "{case}");
            t.f.state.unmaximize(&t.sw);
            t.answer();
            assert_eq!(t.at(), PLACE.into(), "{case}");
            assert_eq!(t.c.last_configure(&t.w).size, SIZE, "{case}");

            // To maximized and on to its own place, all before the answer.
            let mut t = fullscreen(&BESIDE, was_maximized, animations);
            t.f.state.maximize(&t.sw);
            t.f.state.unmaximize(&t.sw);
            t.ask();
            t.assert_waits(&case);
            t.answer();
            assert_eq!(t.at(), PLACE.into(), "{case}");
            assert_eq!(t.covered(), [false, false], "{case}");
        }
    }
}

/// Fullscreen windows have no frame. It was left out of the maximized size,
/// and the window reached below the screen.
#[test]
fn the_maximized_size_has_room_for_the_frame() {
    let expected = (1280 - 2, 800 - PANEL - 32);
    for was_maximized in [false, true] {
        for direct in [false, true] {
            let case = format!("was maximized: {was_maximized}, direct: {direct}");
            let mut t = fullscreen(&BESIDE, was_maximized, false);
            if direct {
                t.f.state.maximize(&t.sw);
            } else if was_maximized {
                t.f.state.unfullscreen(&t.sw);
            } else {
                continue;
            }
            t.ask();
            assert_eq!(t.c.last_configure(&t.w).size, expected, "{case}");
            t.answer();
            assert!(t.sw.has_frame(), "{case}");
            let frame = t.f.state.space.element_geometry(&t.sw).unwrap();
            let output = t.f.state.outputs().remove(0);
            assert_eq!(frame, t.f.state.work_area(&output), "{case}");
        }
    }

    // An output that changes before the answer, as well.
    let mut t = fullscreen(&BESIDE, true, false);
    t.f.state.unfullscreen(&t.sw);
    headless::set_connected(&mut t.f.state, "HEADLESS-1", false);
    t.f.state.after_round();
    t.ask();
    assert_eq!(t.c.last_configure(&t.w).size, (1280 - 2, 800 - 32));
}

// Snapped windows go back to their tile. They went to where they were
// before they were snapped, and still counted as snapped.

/// A fullscreen window that was snapped from `PLACE`.
fn fullscreen_from(snap: Snap, outputs: &[&str], animations: bool) -> Program {
    let mut t = fullscreen(outputs, false, animations);
    t.f.state.unfullscreen(&t.sw);
    t.answer();
    t.f.state.snap_window(&t.sw, snap, None);
    t.answer();
    t.f.state.fullscreen(&t.sw, None);
    t.answer();
    t.sw.data().anim = None;
    assert_eq!(t.covered(), [true, false]);
    t
}

impl Program {
    fn tile(&self, output: usize, snap: Snap) -> Rectangle<i32, Logical> {
        let output = &self.f.state.outputs()[output];
        self.f.state.zone_rect(output, Zone::Snap(snap))
    }

    /// It is in its tile, with its frame, and the program knows.
    #[track_caller]
    fn assert_in_tile(&self, output: usize, snap: Snap, case: &str) {
        let tile = self.tile(output, snap);
        assert_eq!(self.at(), tile.loc, "{case}");
        let configure = self.c.last_configure(&self.w);
        assert_eq!(configure.size, (tile.size.w - 2, tile.size.h - 32), "{case}");
        assert!(!configure.has(State::Fullscreen), "{case}");
        let left = matches!(snap, Snap::Left | Snap::TopLeft | Snap::BottomLeft);
        assert_eq!(configure.has(State::TiledLeft), left, "{case}");
        assert_eq!(configure.has(State::TiledRight), !left, "{case}");
        assert_eq!(self.sw.data().snap, Some(snap), "{case}");
    }
}

#[test]
fn a_snapped_window_goes_back_to_its_tile() {
    for snap in [
        Snap::Left,
        Snap::Right,
        Snap::TopLeft,
        Snap::TopRight,
        Snap::BottomLeft,
        Snap::BottomRight,
    ] {
        for animations in [false, true] {
            for times in [1, 2] {
                let case = format!("{snap:?}, animations: {animations}, {times} times");
                let mut t = fullscreen_from(snap, &BESIDE, animations);
                let configures = t.c.events(&t.w).configures.len();
                for _ in 0..times {
                    t.f.state.unfullscreen(&t.sw);
                }
                t.ask();
                t.assert_waits(&case);
                let new = t.c.events(&t.w).configures.len() - configures;
                assert_eq!(new, 1, "{case}: no other size on the way");
                t.answer();
                t.assert_in_tile(0, snap, &case);
                let frame = t.f.state.space.element_geometry(&t.sw).unwrap();
                assert_eq!(frame, t.tile(0, snap), "{case}");
                assert_eq!(t.covered(), [false, false], "{case}");

                // Its own place is still known.
                t.f.state.unsnap(&t.sw);
                t.answer();
                assert_eq!(t.at(), PLACE.into(), "{case}");
                assert_eq!(t.c.last_configure(&t.w).size, SIZE, "{case}");
            }
        }
    }
}

#[test]
fn a_snapped_window_that_changes_again_before_the_answer() {
    // Fullscreen again, and back.
    let mut t = fullscreen_from(Snap::Right, &BESIDE, false);
    t.f.state.unfullscreen(&t.sw);
    t.f.state.fullscreen(&t.sw, None);
    t.answer();
    t.assert_waits("fullscreen again");
    t.f.state.unfullscreen(&t.sw);
    t.answer();
    t.assert_in_tile(0, Snap::Right, "fullscreen again, and back");

    // Out of its tile, to its own place.
    let mut t = fullscreen_from(Snap::Right, &BESIDE, false);
    t.f.state.unfullscreen(&t.sw);
    t.f.state.unsnap(&t.sw);
    t.ask();
    t.assert_waits("out of its tile");
    t.answer();
    assert_eq!(t.at(), PLACE.into());
    assert_eq!(t.c.last_configure(&t.w).size, SIZE);

    // To another tile, also when it was not snapped.
    for snapped in [false, true] {
        let case = format!("another tile, was snapped: {snapped}");
        let mut t = match snapped {
            true => fullscreen_from(Snap::Left, &BESIDE, false),
            false => fullscreen(&BESIDE, false, false),
        };
        t.f.state.unfullscreen(&t.sw);
        t.f.state.snap_window(&t.sw, Snap::Right, None);
        t.ask();
        t.assert_waits(&case);
        t.answer();
        t.assert_in_tile(0, Snap::Right, &case);
        t.f.state.unsnap(&t.sw);
        t.answer();
        assert_eq!(t.at(), PLACE.into(), "{case}");
    }

    // To maximized: not snapped after that.
    let mut t = fullscreen_from(Snap::Left, &BESIDE, false);
    t.f.state.maximize(&t.sw);
    t.answer();
    assert_eq!((t.at(), t.sw.data().snap), ((0, PANEL).into(), None));
}

#[test]
fn snapping_does_nothing_to_a_window_that_is_to_be_fullscreen() {
    let mut t = fullscreen(&BESIDE, false, false);
    t.f.state.unfullscreen(&t.sw);
    t.answer();
    t.f.state.fullscreen(&t.sw, None);
    // It has not answered.
    t.f.state.snap_window(&t.sw, Snap::Right, None);
    t.answer();
    t.assert_waits("fullscreen");
    assert_eq!(t.sw.data().snap, None);
    t.f.state.unfullscreen(&t.sw);
    t.answer();
    assert_eq!(t.at(), PLACE.into());
}

#[test]
fn a_snapped_window_leaves_on_its_output_and_while_hidden() {
    // On the output it was fullscreen on, as maximized windows.
    let mut t = fullscreen_from(Snap::Left, &BESIDE, false);
    let second = t.f.state.outputs()[1].clone();
    t.f.state.fullscreen(&t.sw, Some(second));
    t.answer();
    t.f.state.unfullscreen(&t.sw);
    t.answer();
    t.assert_in_tile(1, Snap::Left, "the other output");

    for how in Hidden::ALL {
        for before in [false, true] {
            let case = format!("{how:?}, hidden before the answer: {before}");
            let mut t = fullscreen_from(Snap::Right, &BESIDE, false);
            if before {
                t.f.state.unfullscreen(&t.sw);
                t.ask();
                t.f.hide(&t.sw, how);
            } else {
                t.f.hide(&t.sw, how);
                t.w.toplevel.unset_fullscreen();
                t.ask();
            }
            assert_eq!(t.at(), t.tile(0, Snap::Right).loc, "{case}");
            t.f.show(&t.sw);
            t.answer();
            t.assert_in_tile(0, Snap::Right, &case);
        }
    }
}

/// The tile follows when the usable area or the outputs change.
#[test]
fn a_tile_that_changes_before_the_answer() {
    let mut t = fullscreen_from(Snap::Right, &BESIDE, false);
    let before = t.tile(0, Snap::Right);
    t.f.state.unfullscreen(&t.sw);
    t.ask();
    t._panel.layer_surface.set_exclusive_zone(100);
    t._panel.surface.commit();
    t.ask();
    assert_ne!(t.tile(0, Snap::Right), before);
    t.assert_waits("a larger panel");
    t.answer();
    t.assert_in_tile(0, Snap::Right, "a larger panel");

    let mut t = fullscreen_from(Snap::Right, &BESIDE, false);
    t.f.state.unfullscreen(&t.sw);
    t.ask();
    headless::set_connected(&mut t.f.state, "HEADLESS-1", false);
    t.f.state.after_round();
    assert_eq!(t.at(), t.tile(0, Snap::Right).loc, "at once");
    t.answer();
    t.assert_in_tile(0, Snap::Right, "the other output");
}

/// The window already has its new place then, but not its size: with its
/// old one, it would count as being on the other output.
#[test]
fn its_output_goes_by_the_size_it_will_have() {
    for snapped in [false, true] {
        let place = (850, 200);
        let case = format!("snapped: {snapped}");
        let mut t = match snapped {
            true => fullscreen_from(Snap::Right, &BESIDE, false),
            false => {
                let t = fullscreen(&BESIDE, false, false);
                t.sw.data().restore.as_mut().unwrap().loc = place.into();
                t
            }
        };
        t.f.state.unfullscreen(&t.sw);
        t.ask();
        headless::set_connected(&mut t.f.state, "HEADLESS-1", false);
        t.f.state.after_round();
        let home = t.sw.data().home.clone().map(|h| h.output);
        assert_eq!(home.as_deref(), Some("HEADLESS-1"), "{case}");
        t.answer();
        headless::set_connected(&mut t.f.state, "HEADLESS-1", true);
        t.f.state.after_round();
        t.answer();
        let output = t.f.state.window_output(&t.sw).unwrap().name();
        assert_eq!(output, "HEADLESS-1", "{case}");
        if !snapped {
            assert_eq!(t.at(), place.into());
        }

        // Asked directly, while it is hidden.
        let mut t = match snapped {
            true => fullscreen_from(Snap::Right, &BESIDE, false),
            false => {
                let t = fullscreen(&BESIDE, false, false);
                t.sw.data().restore.as_mut().unwrap().loc = place.into();
                t
            }
        };
        t.f.hide(&t.sw, Hidden::Minimized);
        t.f.state.unfullscreen(&t.sw);
        let output = t.f.state.window_output(&t.sw).unwrap().name();
        assert_eq!(output, "HEADLESS-1", "{case}: hidden");
    }
}

/// The size a window will have is only used while it leaves fullscreen.
#[test]
fn only_windows_that_leave_have_a_coming_size() {
    let mut t = fullscreen(&BESIDE, false, false);
    assert_eq!(t.sw.coming_size(), (1280, 800).into(), "fullscreen");
    t.f.state.unfullscreen(&t.sw);
    t.ask();
    assert_eq!(t.sw.coming_size(), (402, 332).into(), "leaving, with its frame");
    t.answer();
    assert_eq!(t.sw.coming_size(), (402, 332).into());

    // It makes itself larger than it was asked to be.
    let surface = t.w.surface.clone();
    surface.attach(Some(&t.c.buffer((700, 300), RED)), 0, 0);
    surface.damage_buffer(0, 0, 700, 300);
    surface.commit();
    t.f.state.place(&t.sw, (1000, 100).into());
    t.ask();
    assert_eq!(t.sw.coming_size(), (702, 332).into());
    let output = t.f.state.window_output(&t.sw).unwrap().name();
    assert_eq!(output, "HEADLESS-2");
}

/// A program's fullscreen window is not moved into a tile by a rule.
#[test]
fn fullscreen_wins_over_a_rule_to_snap() {
    for waits in [false, true] {
        let mut f = Fixture::new(&BESIDE);
        f.state.settings.rules = vec![Rule {
            snap: Some("right".into()),
            ..Default::default()
        }];
        let mut c = f.client();
        let w = c.toplevel(true);
        f.roundtrip(&mut c);
        w.toplevel.set_fullscreen(None);
        if waits {
            f.roundtrip(&mut c);
        }
        for _ in 0..2 {
            c.ack_and_draw(&w, Some(SIZE), RED);
            f.roundtrip(&mut c);
        }
        assert_eq!(f.frame_location(&w), Some((0, 0).into()), "waits: {waits}");
        assert!(c.last_configure(&w).has(State::Fullscreen), "waits: {waits}");
        assert_eq!(c.last_configure(&w).size, (1280, 800), "waits: {waits}");
        assert_eq!(f.window(&w).data().snap, None, "waits: {waits}");
    }
}

#[test]
fn fullscreen_again_before_the_answer() {
    let mut t = fullscreen(&BESIDE, false, false);
    t.f.state.unfullscreen(&t.sw);
    t.ask();
    t.f.state.fullscreen(&t.sw, None);
    t.answer();
    t.assert_waits("fullscreen again");
    // It still knows where it was.
    t.f.state.unfullscreen(&t.sw);
    t.ask();
    t.assert_waits("leaving again");
    assert_eq!(t.c.last_configure(&t.w).size, SIZE);
    t.answer();
    assert_eq!(t.at(), PLACE.into());

    // On another output: it stays there when the old answer comes.
    let mut t = fullscreen(&BESIDE, false, false);
    t.f.state.unfullscreen(&t.sw);
    t.ask();
    t.f.state.fullscreen(&t.sw, Some(t.f.state.outputs()[1].clone()));
    t.c.ack_and_draw(&t.w, Some(SIZE), RED);
    t.ask();
    assert_eq!(t.at(), (1280, 0).into());
}

#[test]
fn another_move_before_the_answer_counts() {
    let mut t = fullscreen(&BESIDE, false, false);
    t.f.state.unfullscreen(&t.sw);
    t.ask();
    t.f.state.place(&t.sw, (50, 60).into());
    t.answer();
    assert_eq!(t.at(), (50, 60).into());
    t.w.toplevel.unset_maximized();
    t.answer();
    assert_eq!(t.at(), (50, 60).into(), "nothing is left to go back to");
}

#[test]
fn a_late_answer_does_not_raise_the_window() {
    let mut t = fullscreen(&BESIDE, false, false);
    t.f.state.unfullscreen(&t.sw);
    t.ask();
    let (_other, above) = window(&mut t.f, &mut t.c);
    assert_eq!(t.f.windows(), [t.sw.clone(), above.clone()]);
    t.answer();
    assert_eq!(t.at(), PLACE.into());
    assert_eq!(t.f.windows(), [t.sw.clone(), above]);
}

/// A hidden window moves at once: its program may answer only when it shows.
#[test]
fn hidden_before_the_answer() {
    for how in Hidden::ALL {
        for switch in [false, true] {
            // Switching desktops hides it in another way.
            if switch && how != Hidden::Elsewhere {
                continue;
            }
            let case = format!("{how:?}, by switching: {switch}");
            let mut t = fullscreen(&BESIDE, false, false);
            t.f.state.unfullscreen(&t.sw);
            t.ask();
            if switch {
                t.f.state.switch_desktop(1);
            } else {
                t.f.hide(&t.sw, how);
            }
            assert_eq!(t.at(), PLACE.into(), "{case}");
            if switch {
                t.f.state.switch_desktop(0);
            } else {
                t.f.show(&t.sw);
            }
            assert_eq!(t.at(), PLACE.into(), "{case}");
            t.answer();
            assert_eq!(t.at(), PLACE.into(), "{case}");
            assert_eq!(t.c.last_configure(&t.w).size, SIZE, "{case}");
        }
    }
}

#[test]
fn a_hidden_window_leaves_at_once() {
    for how in Hidden::ALL {
        let mut t = fullscreen(&BESIDE, false, false);
        t.f.hide(&t.sw, how);
        t.w.toplevel.unset_fullscreen();
        t.ask();
        assert_eq!(t.at(), PLACE.into(), "{how:?}");
        t.f.show(&t.sw);
        t.answer();
        assert_eq!(t.at(), PLACE.into(), "{how:?}");
        t.f.state.place(&t.sw, (500, 300).into());
        t.w.toplevel.unset_maximized();
        t.answer();
        assert_eq!(t.at(), (500, 300).into(), "{how:?}: nothing to go back to");
    }
}

/// As any window that is moved.
#[test]
fn a_window_that_is_to_leave_is_raised_at_once() {
    let mut t = fullscreen(&BESIDE, false, false);
    let (_other, above) = window(&mut t.f, &mut t.c);
    assert_eq!(t.f.windows(), [t.sw.clone(), above.clone()]);
    t.f.state.unfullscreen(&t.sw);
    t.ask();
    assert_eq!(t.f.windows(), [above, t.sw.clone()]);
}

/// The old place is not on any output, or on another one, then.
#[test]
fn outputs_that_change_before_the_answer() {
    for maximized in [false, true] {
        let mut t = fullscreen(&BESIDE, maximized, false);
        t.f.state.unfullscreen(&t.sw);
        t.ask();
        let first = |t: &mut Program, connected| {
            headless::set_connected(&mut t.f.state, "HEADLESS-1", connected);
            t.f.state.after_round();
        };
        first(&mut t, false);
        // The other output moves to the origin.
        let on = |t: &Program| t.f.state.window_output(&t.sw).unwrap().name();
        assert_eq!(on(&t), "HEADLESS-2", "maximized: {maximized}");
        assert!(t.sw.data().home.is_some());
        t.answer();
        assert_eq!(on(&t), "HEADLESS-2", "maximized: {maximized}");
        first(&mut t, true);
        t.answer();
        assert_eq!(on(&t), "HEADLESS-1", "maximized: {maximized}");
        let expected = if maximized { (0, PANEL) } else { PLACE };
        assert_eq!(t.sw.is_maximized(), maximized);
        if !maximized {
            assert_eq!(t.at(), expected.into());
        }
    }

    // It is on the output that moves.
    for maximized in [false, true] {
        let mut t = fullscreen(&BESIDE, maximized, false);
        let second = t.f.state.outputs()[1].clone();
        t.f.state.fullscreen(&t.sw, Some(second));
        t.answer();
        t.f.state.unfullscreen(&t.sw);
        t.ask();
        headless::set_connected(&mut t.f.state, "HEADLESS-1", false);
        t.f.state.after_round();
        let geo = t.f.state.space.output_geometry(&t.f.state.outputs()[0]).unwrap();
        assert!(geo.contains(t.at()), "maximized: {maximized}: at once");
        t.answer();
        assert!(geo.contains(t.at()), "maximized: {maximized}");
    }
}
