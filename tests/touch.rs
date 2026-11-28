// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 1 M5: touchscreens. Touches reach programs and panels, focus as
//! clicks do, and work window frames as the left button does.

mod common;

use common::*;
use reika_comp::shell::Snap;
use reika_comp::{
    Options,
    reika_config::{Layers, write_atomic},
    shell::{FramePart, ReikaWindow},
};
use smithay::{
    backend::input::{ButtonState, InputTime},
    input::pointer::CursorImageStatus,
    utils::{Logical, Point},
};
use wayland_client::{Proxy, protocol::wl_seat::Capability};

const BLUE: u32 = 0xff33_6699;

fn mapped(f: &mut Fixture, c: &mut TestClient) -> TestWindow {
    let w = c.toplevel(true);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    w
}

/// A fixture with a touchscreen connected, and a program with a window
/// that listens to touch.
fn touching() -> (Fixture, TestClient, TestWindow) {
    let mut f = Fixture::new(&["1920x1080"]);
    f.state.set_touch_available(true);
    let mut c = f.client();
    let w = mapped(&mut f, &mut c);
    c.touch();
    f.roundtrip(&mut c);
    (f, c, w)
}

fn origin(f: &Fixture, w: &ReikaWindow) -> Point<f64, Logical> {
    f.state.surface_origin(&w.wl_surface().unwrap()).unwrap().to_f64()
}

/// A point on a window's frame part, found along the title bar.
fn part(f: &Fixture, w: &ReikaWindow, want: FramePart) -> (f64, f64) {
    let geo = f.state.space.element_geometry(w).unwrap();
    let y = geo.loc.y as f64 + 15.0;
    (geo.loc.x..geo.loc.x + geo.size.w)
        .map(|x| (x as f64, y))
        .find(|&(x, y)| f.state.pointer_target((x, y).into()).1 == Some((w.clone(), want)))
        .unwrap_or_else(|| panic!("no {want:?}"))
}

#[test]
fn the_seat_has_touch_only_with_a_touchscreen() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let has = |c: &TestClient| c.state.capabilities.unwrap().contains(Capability::Touch);
    assert!(!has(&c));
    f.state.set_touch_available(true);
    f.state.after_round();
    f.roundtrip(&mut c);
    assert!(has(&c));
    f.state.set_touch_available(false);
    f.state.after_round();
    f.roundtrip(&mut c);
    assert!(!has(&c));
}

#[test]
fn touches_reach_the_program() {
    let (mut f, mut c, w) = touching();
    let window = f.window(&w);
    let o = origin(&f, &window);
    f.touch_down(0, (o.x + 50.0, o.y + 60.0));
    f.touch_down(1, (o.x + 200.0, o.y + 100.0));
    f.touch_move(0, (o.x + 70.0, o.y + 65.0));
    f.touch_up(0);
    f.touch_up(1);
    f.roundtrip(&mut c);
    let surface = w.surface.id().protocol_id();
    let events: Vec<_> = c
        .touch_events()
        .into_iter()
        .map(|e| match e {
            TouchEvent::Down {
                serial: _,
                surface,
                id,
                at,
            } => TouchEvent::Down {
                surface,
                id,
                at,
                serial: 0,
            },
            e => e,
        })
        .collect();
    assert_eq!(
        events,
        [
            TouchEvent::Down {
                surface,
                id: 0,
                at: (50.0, 60.0),
                serial: 0
            },
            TouchEvent::Down {
                surface,
                id: 1,
                at: (200.0, 100.0),
                serial: 0
            },
            TouchEvent::Motion {
                id: 0,
                at: (70.0, 65.0)
            },
            TouchEvent::Up { id: 0 },
            TouchEvent::Up { id: 1 },
        ]
    );
    assert!(c.state.touches.contains(&TouchEvent::Frame));
}

#[test]
fn a_touch_focuses_and_raises_as_a_click_does() {
    let (mut f, mut c, w) = touching();
    let game = f.window(&w);
    let mut other = f.client();
    let _o = mapped(&mut f, &mut other);
    let ow = f.windows().into_iter().find(|x| x != &game).unwrap();
    f.state.place(&ow, (1300, 600).into());
    f.state.after_round();
    f.roundtrip(&mut c);
    assert_eq!(c.state.keyboard_focus, None, "the other window has the keyboard");

    let o = origin(&f, &game);
    f.tap_screen((o.x + 20.0, o.y + 20.0));
    f.roundtrip(&mut c);
    assert_eq!(c.state.keyboard_focus, Some(w.surface.id().protocol_id()));
    assert_eq!(f.state.space.elements().last(), Some(&game), "raised");
}

#[test]
fn a_finger_on_the_title_bar_moves_the_window() {
    let (mut f, mut c, w) = touching();
    let window = f.window(&w);
    let before = f.state.space.element_location(&window).unwrap();
    let at = part(&f, &window, FramePart::Title);
    f.touch_down(0, at);
    f.touch_move(0, (at.0 + 20.0, at.1 + 10.0));
    f.touch_move(0, (at.0 + 200.0, at.1 + 100.0));
    f.touch_up(0);
    f.roundtrip(&mut c);
    assert_eq!(
        f.state.space.element_location(&window).unwrap(),
        before + Point::from((200, 100))
    );
    assert!(
        c.state.touches.is_empty(),
        "frame touches stay with the compositor, frames included"
    );
    assert!(
        f.state.seat.get_pointer().unwrap().grab_start_data().is_none(),
        "the move ended"
    );
}

#[test]
fn tapping_the_close_button_closes() {
    let (mut f, mut c, w) = touching();
    let window = f.window(&w);
    let at = part(&f, &window, FramePart::Close);
    f.tap_screen(at);
    f.roundtrip(&mut c);
    assert!(c.state.windows[w.index].closed);
}

#[test]
fn a_double_tap_on_the_title_bar_maximizes() {
    let (mut f, mut c, w) = touching();
    let window = f.window(&w);
    let at = part(&f, &window, FramePart::Title);
    f.tap_screen(at);
    f.tap_screen(at);
    f.roundtrip(&mut c);
    assert!(
        c.last_configure(&w)
            .has(wayland_protocols::xdg::shell::client::xdg_toplevel::State::Maximized)
    );
}

/// Programs that draw their own title bar ask to be moved with the serial
/// of the touch.
#[test]
fn a_program_can_start_a_move_from_a_touch() {
    let (mut f, mut c, w) = touching();
    let window = f.window(&w);
    let before = f.state.space.element_location(&window).unwrap();
    let o = origin(&f, &window);
    f.touch_down(0, (o.x + 30.0, o.y + 10.0));
    f.roundtrip(&mut c);
    let Some(TouchEvent::Down { serial, .. }) = c.touch_events().first().cloned() else {
        panic!("no touch down");
    };
    w.toplevel._move(c.state.seat.as_ref().unwrap(), serial);
    f.roundtrip(&mut c);
    assert!(
        c.state.touches.contains(&TouchEvent::Cancel),
        "the touch left the program"
    );

    f.touch_move(0, (o.x + 130.0, o.y + 60.0));
    f.touch_up(0);
    assert_eq!(
        f.state.space.element_location(&window).unwrap(),
        before + Point::from((100, 50))
    );
    // The next touch goes to the program again.
    f.roundtrip(&mut c);
    c.state.touches.clear();
    let o = origin(&f, &window);
    f.tap_screen((o.x + 5.0, o.y + 5.0));
    f.roundtrip(&mut c);
    assert!(matches!(c.touch_events().first(), Some(TouchEvent::Down { .. })));
}

#[test]
fn a_stale_serial_starts_no_move() {
    let (mut f, mut c, w) = touching();
    let window = f.window(&w);
    let before = f.state.space.element_location(&window).unwrap();
    let o = origin(&f, &window);
    f.tap_screen((o.x + 30.0, o.y + 10.0));
    f.roundtrip(&mut c);
    let Some(TouchEvent::Down { serial, .. }) = c.touch_events().first().cloned() else {
        panic!("no touch down");
    };
    // The finger is up: too late.
    w.toplevel._move(c.state.seat.as_ref().unwrap(), serial);
    f.roundtrip(&mut c);
    f.touch_down(0, (o.x + 30.0, o.y + 10.0));
    f.touch_move(0, (o.x + 130.0, o.y + 60.0));
    f.touch_up(0);
    assert_eq!(f.state.space.element_location(&window).unwrap(), before);
}

#[test]
fn the_touchscreen_covers_the_output_in_the_setting() {
    let middle = |f: &Fixture| {
        f.state
            .touch_position(|size| (size.w as f64 / 2.0, size.h as f64 / 2.0).into())
            .unwrap()
    };
    let f = Fixture::new(&["1920x1080", "1280x720"]);
    assert_eq!(
        middle(&f),
        (960.0, 540.0).into(),
        "no laptop panel: the first output"
    );

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("comp/config.toml");
    write_atomic(&path, "[touchscreen]\noutput = \"HEADLESS-2\"\n").unwrap();
    let f = Fixture::with_options(
        &["1920x1080", "1280x720"],
        Options {
            config: Some(Layers { paths: vec![path] }),
            ..Default::default()
        },
    );
    assert_eq!(middle(&f), (1920.0 + 640.0, 360.0).into());
}

/// libinput cancels touches (a palm, or the screen taking them for itself).
#[test]
fn a_cancelled_touch_is_cancelled_for_the_program() {
    let (mut f, mut c, w) = touching();
    let window = f.window(&w);
    let o = origin(&f, &window);
    f.touch_down(0, (o.x + 30.0, o.y + 30.0));
    f.state.touch_cancel();
    f.state.after_round();
    f.roundtrip(&mut c);
    assert_eq!(c.touch_events().last(), Some(&TouchEvent::Cancel));
}

/// Previous run: the edge zones were hard to reach past the laptop's
/// raised bezel. A finger snaps from 32 pixels off the edge, the mouse
/// still only at the edge.
#[test]
fn a_finger_snaps_short_of_the_edge() {
    let (mut f, _c, w) = touching();
    let window = f.window(&w);
    let at = part(&f, &window, FramePart::Title);
    f.touch_down(0, at);
    f.touch_move(0, (at.0 + 20.0, at.1 + 20.0));
    f.touch_move(0, (20.0, 500.0));
    f.touch_up(0);
    assert_eq!(window.data().snap, Some(Snap::Left));

    // Maximize at the top.
    let window2 = window.clone();
    f.state.restore_window(&window2);
    f.state.after_round();
    let at = part(&f, &window, FramePart::Title);
    f.touch_down(0, at);
    f.touch_move(0, (at.0 + 20.0, at.1 + 20.0));
    f.touch_move(0, (900.0, 25.0));
    assert!(matches!(
        f.state.snap_preview,
        Some((_, reika_comp::shell::Zone::Maximize))
    ));
    f.touch_up(0);

    // The mouse 20 pixels from the edge: no zone.
    let window = f.window(&w);
    f.state.restore_window(&window);
    f.state.after_round();
    let at = part(&f, &window, FramePart::Title);
    f.move_pointer(at.0, at.1);
    f.state
        .pointer_button(BTN_LEFT, ButtonState::Pressed, InputTime::now());
    f.move_pointer(at.0 + 20.0, at.1 + 20.0);
    f.move_pointer(20.0, 500.0);
    assert_eq!(f.state.snap_preview, None);
    f.state
        .pointer_button(BTN_LEFT, ButtonState::Released, InputTime::now());
}

/// Previous run: the cursor followed the finger. It hides from the first
/// touch and comes back, where it was, with the mouse or touchpad.
#[test]
fn the_cursor_hides_for_touch_and_comes_back_where_it_was() {
    let (mut f, _c, w) = touching();
    f.move_pointer(100.0, 100.0);
    assert!(!matches!(f.state.effective_cursor(), CursorImageStatus::Hidden));

    let window = f.window(&w);
    let at = part(&f, &window, FramePart::Title);
    f.touch_down(0, at);
    f.touch_move(0, (at.0 + 150.0, at.1 + 80.0));
    assert!(matches!(f.state.effective_cursor(), CursorImageStatus::Hidden));
    f.touch_up(0);
    assert!(matches!(f.state.effective_cursor(), CursorImageStatus::Hidden));

    f.nudge_pointer(5.0, 0.0);
    assert!(!matches!(f.state.effective_cursor(), CursorImageStatus::Hidden));
    assert_eq!(f.pointer_location(), Point::from((105.0, 100.0)));

    // A tap on a program hides it too, and leaves the pointer alone.
    let o = origin(&f, &window);
    f.tap_screen((o.x + 40.0, o.y + 40.0));
    assert!(matches!(f.state.effective_cursor(), CursorImageStatus::Hidden));
    assert_eq!(f.pointer_location(), Point::from((105.0, 100.0)));
}
