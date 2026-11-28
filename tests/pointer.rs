// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 1 M5: relative pointer motion, pointer locks and confinement,
//! touchpad gestures, and the keyboard-shortcuts inhibitor.

mod common;

use common::*;
use smithay::{
    backend::input::KeyState,
    utils::{Logical, Point},
};
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::Lifetime;

const BLUE: u32 = 0xff33_6699;
const KEY_LEFTCTRL: u32 = 29 + 8;
const KEY_F2: u32 = 60 + 8;
const KEY_F4: u32 = 62 + 8;

fn mapped(f: &mut Fixture, c: &mut TestClient) -> TestWindow {
    let w = c.toplevel(true);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    w
}

/// Screen position of a point in a window's client surface.
fn on(f: &Fixture, w: &TestWindow, (x, y): (f64, f64)) -> Point<f64, Logical> {
    let window = f.window(w);
    let origin = f.state.surface_origin(&window.wl_surface().unwrap()).unwrap();
    origin.to_f64() + Point::from((x, y))
}

/// A focused window with the pointer at (100, 100) in it.
fn pointed(f: &mut Fixture) -> (TestClient, TestWindow) {
    let mut c = f.client();
    let w = mapped(f, &mut c);
    let at = on(f, &w, (100.0, 100.0));
    f.move_pointer(at.x, at.y);
    f.roundtrip(&mut c);
    (c, w)
}

#[test]
fn relative_motion_reaches_the_client() {
    let mut f = Fixture::new(&["1920x1080"]);
    let (mut c, _w) = pointed(&mut f);
    let _relative = c.relative_pointer();
    f.roundtrip(&mut c);
    let before = f.pointer_location();
    f.nudge_pointer(6.0, -4.0);
    f.roundtrip(&mut c);
    assert_eq!(c.state.relative, [(6.0, -4.0, 3.0, -2.0)]);
    assert_eq!(f.pointer_location(), before + Point::from((6.0, -4.0)));
}

#[test]
fn a_lock_holds_the_pointer_and_lets_go_at_the_hint() {
    let mut f = Fixture::new(&["1920x1080"]);
    let (mut c, w) = pointed(&mut f);
    let _relative = c.relative_pointer();
    let lock = c.lock_pointer(&w.surface, Lifetime::Persistent);
    f.roundtrip(&mut c);
    assert_eq!(c.state.constraint, [ConstraintEvent::Locked]);

    let held = f.pointer_location();
    f.nudge_pointer(40.0, 25.0);
    f.roundtrip(&mut c);
    assert_eq!(f.pointer_location(), held, "the pointer stays");
    assert_eq!(
        c.state.relative,
        [(40.0, 25.0, 20.0, 12.5)],
        "motion still arrives"
    );

    lock.set_cursor_position_hint(50.0, 60.0);
    w.surface.commit();
    f.roundtrip(&mut c);
    lock.destroy();
    f.roundtrip(&mut c);
    assert_eq!(f.pointer_location(), on(&f, &w, (50.0, 60.0)), "at the hint");
}

/// A game in the background cannot hold the pointer; switching away lets it
/// go. The pointer stays over the game throughout: only the keyboard moves.
#[test]
fn a_lock_needs_the_keyboard() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = mapped(&mut f, &mut c);
    // (Protocol IDs repeat between clients, so the windows are told apart
    // here, not with `Fixture::window`.)
    let game = f.window(&w);
    let mut other = f.client();
    let _o = mapped(&mut f, &mut other);
    let ow = f.windows().into_iter().find(|x| x != &game).unwrap();
    f.state.place(&ow, (1400, 600).into());
    let at = on(&f, &w, (100.0, 100.0));
    f.move_pointer(at.x, at.y);
    f.state.activate(&ow);
    f.state.after_round();

    // In the background: no lock.
    let _lock = c.lock_pointer(&w.surface, Lifetime::Persistent);
    f.roundtrip(&mut c);
    assert!(c.state.constraint.is_empty());
    f.nudge_pointer(30.0, 0.0);
    assert_eq!(f.pointer_location(), at + Point::from((30.0, 0.0)), "free");

    // Given the keyboard (Alt+Tab): locked.
    f.state.activate(&game);
    f.state.after_round();
    f.roundtrip(&mut c);
    assert_eq!(c.state.constraint, [ConstraintEvent::Locked]);

    // Switched away: let go, and locked again on coming back (persistent).
    f.state.activate(&ow);
    f.state.after_round();
    f.roundtrip(&mut c);
    assert_eq!(c.state.constraint.last(), Some(&ConstraintEvent::Unlocked));
    f.state.activate(&game);
    f.state.after_round();
    f.roundtrip(&mut c);
    assert_eq!(
        c.state.constraint,
        [
            ConstraintEvent::Locked,
            ConstraintEvent::Unlocked,
            ConstraintEvent::Locked
        ]
    );
}

#[test]
fn a_confined_pointer_slides_along_the_edge() {
    let mut f = Fixture::new(&["1920x1080"]);
    let (mut c, w) = pointed(&mut f);
    let _confined = c.confine_pointer(&w.surface, (50, 50, 100, 100));
    f.roundtrip(&mut c);
    assert_eq!(c.state.constraint, [ConstraintEvent::Confined]);

    // Right and a little down: only the downward part fits.
    f.nudge_pointer(200.0, 10.0);
    assert_eq!(f.pointer_location(), on(&f, &w, (100.0, 110.0)));
    // Within the region: moves freely.
    f.nudge_pointer(-20.0, -20.0);
    assert_eq!(f.pointer_location(), on(&f, &w, (80.0, 90.0)));
}

#[test]
fn a_constraint_waits_until_the_pointer_is_in_its_region() {
    let mut f = Fixture::new(&["1920x1080"]);
    let (mut c, w) = pointed(&mut f);
    let _confined = c.confine_pointer(&w.surface, (200, 200, 50, 50));
    f.roundtrip(&mut c);
    assert!(c.state.constraint.is_empty(), "the pointer is outside the region");
    f.nudge_pointer(110.0, 110.0);
    f.roundtrip(&mut c);
    assert_eq!(c.state.constraint, [ConstraintEvent::Confined]);
}

#[test]
fn four_finger_swipes_switch_desktops() {
    let mut f = Fixture::new(&["1920x1080"]);
    let (mut c, _w) = pointed(&mut f);
    let _swipe = c.swipe_gesture();
    f.roundtrip(&mut c);
    assert_eq!(f.state.current_desk, 0);

    // Fingers to the left: the desktop to the right.
    f.swipe(4, (-300.0, 20.0), 6, false);
    assert_eq!(f.state.current_desk, 1);
    f.swipe(4, (300.0, -20.0), 6, false);
    assert_eq!(f.state.current_desk, 0);

    // Too short, mostly vertical, or cancelled: nothing.
    f.swipe(4, (-100.0, 0.0), 4, false);
    f.swipe(4, (-200.0, 300.0), 4, false);
    f.swipe(4, (-300.0, 0.0), 4, true);
    assert_eq!(f.state.current_desk, 0);
    // No wrapping from the first desktop.
    f.swipe(4, (300.0, 0.0), 4, false);
    assert_eq!(f.state.current_desk, 0);

    f.roundtrip(&mut c);
    assert!(
        c.state.gestures.is_empty(),
        "the compositor's swipes stay its own"
    );
}

#[test]
fn other_gestures_go_to_the_client() {
    let mut f = Fixture::new(&["1920x1080"]);
    let (mut c, _w) = pointed(&mut f);
    let _swipe = c.swipe_gesture();
    let _pinch = c.pinch_gesture();
    f.roundtrip(&mut c);

    f.swipe(3, (-300.0, 0.0), 2, false);
    f.roundtrip(&mut c);
    assert_eq!(
        c.state.gestures,
        [
            GestureEvent::SwipeBegin(3),
            GestureEvent::SwipeUpdate(-150.0, 0.0),
            GestureEvent::SwipeUpdate(-150.0, 0.0),
            GestureEvent::SwipeEnd(false),
        ]
    );
    assert_eq!(f.state.current_desk, 0);

    c.state.gestures.clear();
    let now = smithay::backend::input::InputTime::now;
    f.state.pinch_begin(2, now());
    f.state.pinch_update((0.0, 0.0).into(), 1.5, 0.0, now());
    f.state.pinch_end(false, now());
    f.state.after_round();
    f.roundtrip(&mut c);
    assert_eq!(
        c.state.gestures,
        [
            GestureEvent::PinchBegin(2),
            GestureEvent::PinchUpdate(1.5),
            GestureEvent::PinchEnd(false),
        ]
    );
}

#[test]
fn desktop_swipes_follow_the_setting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("comp/config.toml");
    reika_comp::reika_config::write_atomic(&path, "[gestures]\ndesktop-swipe = 3\n").unwrap();
    let mut f = Fixture::with_options(
        &["1920x1080"],
        reika_comp::Options {
            config: Some(reika_comp::reika_config::Layers {
                paths: vec![path.clone()],
            }),
            ..Default::default()
        },
    );
    f.swipe(4, (-300.0, 0.0), 4, false);
    assert_eq!(f.state.current_desk, 0, "four fingers are the client's now");
    f.swipe(3, (-300.0, 0.0), 4, false);
    assert_eq!(f.state.current_desk, 1);

    reika_comp::reika_config::write_atomic(&path, "[gestures]\ndesktop-swipe = 0\n").unwrap();
    f.state.reload_settings();
    f.swipe(3, (300.0, 0.0), 4, false);
    f.swipe(4, (300.0, 0.0), 4, false);
    assert_eq!(f.state.current_desk, 1, "off");
}

/// Virtual machines and remote desktops get every key; Ctrl+Alt+F1 to F12
/// still reach a console.
#[test]
fn an_inhibitor_takes_the_bindings_but_not_the_console_keys() {
    let mut f = Fixture::new(&["1920x1080"]);
    let (mut c, w) = pointed(&mut f);
    let inhibitor = c.inhibit_shortcuts(&w.surface);
    f.roundtrip(&mut c);
    assert_eq!(c.state.inhibitor, [true]);

    c.state.keys.clear();
    f.key(KEY_LEFTALT, KeyState::Pressed);
    f.tap(KEY_F4);
    f.key(KEY_LEFTALT, KeyState::Released);
    f.roundtrip(&mut c);
    assert!(!c.state.windows[w.index].closed, "Alt+F4 went to the program");
    assert!(c.state.keys.contains(&(KEY_F4 - 8, true)));

    c.state.keys.clear();
    f.key(KEY_LEFTCTRL, KeyState::Pressed);
    f.key(KEY_LEFTALT, KeyState::Pressed);
    f.tap(KEY_F2);
    f.key(KEY_LEFTALT, KeyState::Released);
    f.key(KEY_LEFTCTRL, KeyState::Released);
    f.roundtrip(&mut c);
    assert!(
        !c.state.keys.iter().any(|k| k.0 == KEY_F2 - 8),
        "Ctrl+Alt+F2 switched virtual terminals instead"
    );

    // Gone: the bindings are back.
    inhibitor.destroy();
    f.roundtrip(&mut c);
    f.key(KEY_LEFTALT, KeyState::Pressed);
    f.tap(KEY_F4);
    f.key(KEY_LEFTALT, KeyState::Released);
    f.roundtrip(&mut c);
    assert!(c.state.windows[w.index].closed);
}

#[test]
fn an_inhibitor_applies_only_while_its_surface_has_the_keyboard() {
    let mut f = Fixture::new(&["1920x1080"]);
    let (mut c, w) = pointed(&mut f);
    let _inhibitor = c.inhibit_shortcuts(&w.surface);
    f.roundtrip(&mut c);

    let mut other = f.client();
    let o = mapped(&mut f, &mut other);
    f.roundtrip(&mut other);
    f.key(KEY_LEFTALT, KeyState::Pressed);
    f.tap(KEY_F4);
    f.key(KEY_LEFTALT, KeyState::Released);
    f.roundtrip(&mut other);
    assert!(
        other.state.windows[o.index].closed,
        "Alt+F4 closed the other program"
    );
}
