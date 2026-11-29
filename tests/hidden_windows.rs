// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Programs' own requests never show a window that is minimized or on
//! another desktop. What they ask for applies when it is shown again.
//! (X11 programs: `x11.rs`.)

mod common;

use common::*;
use reika_comp::shell::ReikaWindow;
use smithay::backend::input::{ButtonState, InputTime};
use wayland_protocols::xdg::shell::client::xdg_toplevel::State;

const BLUE: u32 = 0xff33_6699;

fn draw(f: &mut Fixture, c: &mut TestClient, w: &TestWindow) {
    c.ack_and_draw(w, Some((400, 300)), BLUE);
    f.roundtrip(c);
}

fn mapped(f: &mut Fixture, c: &mut TestClient) -> (TestWindow, ReikaWindow) {
    let w = c.toplevel(true);
    f.roundtrip(c);
    draw(f, c, &w);
    draw(f, c, &w);
    let window = f.window(&w);
    (w, window)
}

/// Sends the client's requests and answers the configures.
fn settle(f: &mut Fixture, c: &mut TestClient, w: &TestWindow) {
    f.roundtrip(c);
    draw(f, c, w);
}

#[test]
fn unmaximizing_applies_when_the_window_shows_again() {
    for hidden in Hidden::ALL {
        let mut f = Fixture::new(&["1280x800"]);
        let mut c = f.client();
        let (w, window) = mapped(&mut f, &mut c);
        let before = f.frame_location(&w);
        f.state.maximize(&window);
        settle(&mut f, &mut c, &w);
        f.hide(&window, hidden);

        w.toplevel.unset_maximized();
        settle(&mut f, &mut c, &w);
        f.assert_hidden(&window, hidden);
        assert!(!c.last_configure(&w).has(State::Maximized), "{hidden:?}");
        assert_eq!(c.last_configure(&w).size, (400, 300), "{hidden:?}");

        f.show(&window);
        assert_eq!(f.frame_location(&w), before, "{hidden:?}");
        assert!(!window.is_maximized(), "{hidden:?}");
    }
}

/// Programs wait for a frame callback before they draw, and hidden windows
/// get none.
#[test]
fn unmaximizing_applies_when_the_answer_comes_after_showing() {
    for hidden in Hidden::ALL {
        let mut f = Fixture::new(&["1280x800"]);
        let mut c = f.client();
        let (w, window) = mapped(&mut f, &mut c);
        let before = f.frame_location(&w);
        f.state.maximize(&window);
        settle(&mut f, &mut c, &w);
        f.hide(&window, hidden);

        w.toplevel.unset_maximized();
        f.roundtrip(&mut c);
        f.assert_hidden(&window, hidden);

        f.show(&window);
        settle(&mut f, &mut c, &w);
        assert_eq!(f.frame_location(&w), before, "{hidden:?}");
        assert!(!window.is_maximized(), "{hidden:?}");
        assert_eq!(c.last_configure(&w).size, (400, 300), "{hidden:?}");
    }
}

#[test]
fn leaving_fullscreen_applies_when_the_window_shows_again() {
    for hidden in Hidden::ALL {
        for maximized in [false, true] {
            let mut f = Fixture::new(&["1280x800"]);
            let mut c = f.client();
            let (w, window) = mapped(&mut f, &mut c);
            let before = f.frame_location(&w);
            if maximized {
                f.state.maximize(&window);
                settle(&mut f, &mut c, &w);
            }
            f.state.fullscreen(&window, None);
            settle(&mut f, &mut c, &w);
            f.hide(&window, hidden);

            w.toplevel.unset_fullscreen();
            settle(&mut f, &mut c, &w);
            f.assert_hidden(&window, hidden);

            f.show(&window);
            settle(&mut f, &mut c, &w);
            assert!(!window.is_fullscreen(), "{hidden:?}");
            assert_eq!(window.is_maximized(), maximized, "{hidden:?}");
            let expected = if maximized { Some((0, 0).into()) } else { before };
            assert_eq!(f.frame_location(&w), expected, "{hidden:?}");

            f.state.unmaximize(&window);
            f.state.after_round();
            assert_eq!(f.frame_location(&w), before, "{hidden:?}: where it was at first");
        }
    }
}

#[test]
fn maximizing_applies_when_the_window_shows_again() {
    for hidden in Hidden::ALL {
        let mut f = Fixture::new(&["1280x800", "1280x800+1280,0"]);
        let mut c = f.client();
        let (w, window) = mapped(&mut f, &mut c);
        f.state.place(&window, (1400, 100).into());
        f.hide(&window, hidden);

        w.toplevel.set_maximized();
        settle(&mut f, &mut c, &w);
        f.assert_hidden(&window, hidden);

        f.show(&window);
        settle(&mut f, &mut c, &w);
        assert!(window.is_maximized(), "{hidden:?}");
        assert_eq!(
            f.frame_location(&w),
            Some((1280, 0).into()),
            "{hidden:?}: on its output"
        );

        w.toplevel.unset_maximized();
        settle(&mut f, &mut c, &w);
        assert_eq!(f.frame_location(&w), Some((1400, 100).into()), "{hidden:?}");
        assert_eq!(c.last_configure(&w).size, (400, 300), "{hidden:?}");
    }
}

#[test]
fn fullscreen_applies_when_the_window_shows_again() {
    for hidden in Hidden::ALL {
        for maximized in [false, true] {
            for to_second in [false, true] {
                let mut f = Fixture::new(&["1280x800", "1920x1080+1280,0"]);
                let mut c = f.client();
                let (w, window) = mapped(&mut f, &mut c);
                let before = f.frame_location(&w);
                if maximized {
                    f.state.maximize(&window);
                    settle(&mut f, &mut c, &w);
                }
                f.hide(&window, hidden);

                let output = to_second.then(|| c.state.outputs[1].clone());
                w.toplevel.set_fullscreen(output.as_ref());
                settle(&mut f, &mut c, &w);
                f.assert_hidden(&window, hidden);

                f.show(&window);
                settle(&mut f, &mut c, &w);
                let case = format!("{hidden:?}, maximized {maximized}, second output {to_second}");
                assert!(window.is_fullscreen(), "{case}");
                let (loc, size) = if to_second {
                    ((1280, 0), (1920, 1080))
                } else {
                    ((0, 0), (1280, 800))
                };
                assert_eq!(f.frame_location(&w), Some(loc.into()), "{case}");
                assert_eq!(c.last_configure(&w).size, size, "{case}");

                if !maximized {
                    w.toplevel.unset_fullscreen();
                    settle(&mut f, &mut c, &w);
                    assert_eq!(f.frame_location(&w), before, "{case}");
                }
            }
        }
    }
}

/// The move goes on after the window is gone from under it.
#[test]
fn a_window_that_minimizes_itself_while_moved_stays_hidden() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    let (w, window) = mapped(&mut f, &mut c);
    let loc = f.frame_location(&w).unwrap().to_f64();
    f.move_pointer(loc.x + 60.0, loc.y + 15.0);
    f.state
        .pointer_button(BTN_LEFT, ButtonState::Pressed, InputTime::now());
    f.move_pointer(loc.x + 80.0, loc.y + 15.0);
    assert_eq!(f.state.moving.as_ref(), Some(&window));

    w.toplevel.set_minimized();
    f.roundtrip(&mut c);
    f.assert_hidden(&window, Hidden::Minimized);
    f.move_pointer(loc.x + 100.0, loc.y + 15.0);
    f.assert_hidden(&window, Hidden::Minimized);
    // Letting go at the edge snaps.
    f.move_pointer(0.0, 400.0);
    f.state
        .pointer_button(BTN_LEFT, ButtonState::Released, InputTime::now());
    f.state.after_round();
    f.assert_hidden(&window, Hidden::Minimized);
}

/// Restoring a window puts it on its own desktop, which is not shown for it.
#[test]
fn restoring_a_window_of_another_desktop_keeps_it_there() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    let (w, window) = mapped(&mut f, &mut c);
    let before = f.frame_location(&w);
    let (_, other) = mapped(&mut f, &mut c);
    f.hide(&window, Hidden::Both);

    f.state.unminimize(&window);
    f.state.after_round();
    f.assert_hidden(&window, Hidden::Elsewhere);
    assert_eq!(f.state.focused_window(), Some(other));

    f.show(&window);
    assert_eq!(f.frame_location(&w), before);
}
