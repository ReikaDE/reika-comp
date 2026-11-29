// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Leaving fullscreen: the window moves when its program answers. Moved
//! before that, it reached another output while it was still fullscreen,
//! and as large, and turned VRR on there for a moment.

mod common;

use common::*;
use reika_comp::{Options, backend::headless, shell::ReikaWindow};
use smithay::utils::{Logical, Point};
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
