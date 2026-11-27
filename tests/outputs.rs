// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 1 M4: what the KMS backend relies on that runs without hardware:
//! outputs going away, the pointer kept on the outputs, and the terminal
//! switch keys.

mod common;

use common::*;
use reika_comp::backend::{headless, kms::clamp_to_outputs};
use smithay::backend::input::KeyState;

const BLUE: u32 = 0xff33_6699;
const KEY_LEFTCTRL: u32 = 29 + 8;
const KEY_F2: u32 = 60 + 8;
const KEY_LEFTMETA: u32 = 125 + 8;
const KEY_RIGHT: u32 = 106 + 8;

fn mapped(f: &mut Fixture, c: &mut TestClient) -> TestWindow {
    let w = c.toplevel(true);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    w
}

fn keys(f: &mut Fixture, keys: &[u32]) {
    for &k in keys {
        f.key(k, KeyState::Pressed);
    }
    for &k in keys.iter().rev() {
        f.key(k, KeyState::Released);
    }
}

/// Previous attempt: unplugging a monitor had to move its windows to the other.
#[test]
fn unplugging_a_monitor_brings_its_windows_over() {
    let mut f = Fixture::new(&["1920x1080", "2560x1440"]);
    let mut c = f.client();
    // On the second output: plain, snapped, and on another desktop.
    f.move_pointer(1920.0 + 1280.0, 720.0);
    let plain = mapped(&mut f, &mut c);
    let snapped = mapped(&mut f, &mut c);
    keys(&mut f, &[KEY_LEFTMETA, KEY_RIGHT]);
    f.roundtrip(&mut c);
    let (wp, ws) = (f.window(&plain), f.window(&snapped));
    assert!(f.frame_location(&plain).unwrap().x >= 1920);

    headless::remove_output(&mut f.state, "HEADLESS-2");
    f.roundtrip(&mut c);
    let geo = f.state.space.element_geometry(&wp).unwrap();
    assert!(
        smithay::utils::Rectangle::<i32, smithay::utils::Logical>::from_size((1920, 1080).into())
            .contains_rect(geo),
        "on the first output: {geo:?}"
    );
    // The snapped window is fitted to the first output's right half.
    assert_eq!(c.last_configure(&snapped).size, (948 - 2, 1064 - 32));
    let _ = ws;
    let pointer = f.state.seat.get_pointer().unwrap().current_location();
    assert!(pointer.x < 1920.0, "the pointer came along: {pointer:?}");
}

#[test]
fn the_pointer_stays_on_the_outputs() {
    let f = Fixture::new(&["1920x1080", "1280x720"]);
    let on = |x: f64, y: f64| clamp_to_outputs(&f.state, (x, y).into());
    assert_eq!(on(100.0, 100.0), (100.0, 100.0).into(), "inside: unchanged");
    assert_eq!(on(-50.0, 500.0), (0.0, 500.0).into());
    assert_eq!(on(5000.0, 300.0), (3199.0, 300.0).into());
    // Below the smaller second output: onto its bottom edge, the nearest point.
    assert_eq!(on(2500.0, 900.0), (2500.0, 719.0).into());
}

/// Ctrl+Alt+F*n* switches terminals before any binding: the program never
/// sees F2 and Ctrl+F2's "desktop 2" does not run.
#[test]
fn terminal_switch_keys_are_never_bindings_or_input() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    mapped(&mut f, &mut c);
    keys(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_F2]);
    f.roundtrip(&mut c);
    assert_eq!(f.state.current_desk, 0);
    assert!(
        !c.state.keys.iter().any(|k| k.0 == KEY_F2 - 8),
        "{:?}",
        c.state.keys
    );
}
