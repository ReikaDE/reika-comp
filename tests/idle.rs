// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Idle notifications, and what inhibits them.

mod common;

use std::time::{Duration, Instant};

use common::*;
use smithay::backend::input::{ButtonState, InputTime, KeyState};
use wayland_client::Proxy;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
};
use wayland_protocols_wlr::output_power_management::v1::client::zwlr_output_power_v1::Mode;

const RED: u32 = 0xffff_0000;
const KEY_A: u32 = 30 + 8;
/// The notifications' timeout, and a wait in which one certainly comes.
const TIMEOUT: u32 = 40;
const LONG: Duration = Duration::from_millis(250);

fn window(f: &mut Fixture, c: &mut TestClient) -> TestWindow {
    let w = c.toplevel(true);
    f.roundtrip(c);
    for _ in 0..2 {
        c.ack_and_draw(&w, Some((400, 300)), RED);
        f.roundtrip(c);
    }
    w
}

/// Waits until notification `index` has received `expected`.
fn wait_idle(f: &mut Fixture, c: &mut TestClient, index: usize, expected: &[bool]) {
    let start = Instant::now();
    while c.state.power.idle[index] != expected {
        let got = &c.state.power.idle[index];
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{got:?}, not {expected:?}"
        );
        f.pump_until(Duration::from_millis(5), |_| false);
        f.roundtrip(c);
    }
}

/// Whether an idle notification comes now, after activity.
fn goes_idle(f: &mut Fixture, c: &mut TestClient) -> bool {
    f.nudge_pointer(1.0, 0.0);
    f.roundtrip(c);
    c.state.power.idle[0].clear();
    f.pump_until(LONG, |_| false);
    f.roundtrip(c);
    c.state.power.idle[0] == [true]
}

#[test]
fn idle_after_the_timeout_and_resumed_on_input() {
    let mut f = Fixture::new(&["1280x800"]);
    f.state.set_touch_available(true);
    let mut c = f.client();
    c.idle_notification(TIMEOUT, false);
    f.roundtrip(&mut c);
    let mut expected = vec![true];
    wait_idle(&mut f, &mut c, 0, &expected);
    type Input<'a> = (&'a str, &'a dyn Fn(&mut Fixture));
    let time = InputTime::now();
    let inputs: [Input; 6] = [
        ("key", &|f| f.key(KEY_A, KeyState::Pressed)),
        ("key release", &|f| f.key(KEY_A, KeyState::Released)),
        ("motion", &|f| f.nudge_pointer(3.0, 0.0)),
        ("button", &|f| {
            f.state.pointer_button(BTN_LEFT, ButtonState::Pressed, time);
            f.state.pointer_button(BTN_LEFT, ButtonState::Released, time);
            f.state.after_round();
        }),
        ("touch", &|f| f.tap_screen((100.0, 100.0))),
        ("gesture", &|f| f.swipe(3, (10.0, 0.0), 1, false)),
    ];
    for (name, input) in inputs {
        input(&mut f);
        f.roundtrip(&mut c);
        expected.push(false);
        assert_eq!(c.state.power.idle[0], expected, "{name}");
        expected.push(true);
        wait_idle(&mut f, &mut c, 0, &expected);
    }
    // A mouse that reports no movement.
    f.nudge_pointer(0.0, 0.0);
    f.roundtrip(&mut c);
    assert_eq!(c.state.power.idle[0], expected);
}

#[test]
fn virtual_keyboards_are_not_activity() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut typist = f.client();
    typist.state.grab_keymap = typist.state.keymap.take();
    let keyboard = typist.virtual_keyboard();
    let mut c = f.client();
    c.idle_notification(TIMEOUT, false);
    f.roundtrip(&mut c);
    wait_idle(&mut f, &mut c, 0, &[true]);
    keyboard.key(0, KEY_A - 8, 1);
    keyboard.key(0, KEY_A - 8, 0);
    f.roundtrip(&mut typist);
    f.roundtrip(&mut c);
    assert_eq!(c.state.power.idle[0], [true]);
}

#[test]
fn activity_is_reported_once_a_round() {
    let mut f = Fixture::new(&["1280x800"]);
    f.dispatch();
    let before = f.state.idle.reports;
    for _ in 0..1000 {
        let delta = (1.0, 0.0).into();
        f.state.pointer_motion_relative(delta, delta, InputTime::now());
    }
    f.state.after_round();
    f.state.after_round();
    assert_eq!(f.state.idle.reports, before + 1);
}

#[test]
fn input_idle_notifications_ignore_inhibitors() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    let w = window(&mut f, &mut c);
    c.inhibit_idle(&w.surface);
    f.roundtrip(&mut c);
    c.idle_notification(TIMEOUT, false);
    c.idle_notification(TIMEOUT, true);
    f.roundtrip(&mut c);
    wait_idle(&mut f, &mut c, 1, &[true]);
    f.pump_until(LONG, |_| false);
    f.roundtrip(&mut c);
    assert!(c.state.power.idle[0].is_empty(), "inhibited");
}

#[test]
fn inhibitors_count_only_while_they_can_be_seen() {
    let mut f = Fixture::new(&["1280x800", "1280x800"]);
    let mut c = f.client();
    let mut player = f.client();
    let w = window(&mut f, &mut player);
    let sw = f.window(&w);
    c.idle_notification(TIMEOUT, false);
    f.roundtrip(&mut c);
    assert!(goes_idle(&mut f, &mut c), "no inhibitor");

    let first = player.inhibit_idle(&w.surface);
    let second = player.inhibit_idle(&w.surface);
    f.roundtrip(&mut player);
    assert!(!goes_idle(&mut f, &mut c), "shown");
    first.destroy();
    f.roundtrip(&mut player);
    assert!(!goes_idle(&mut f, &mut c), "another on the same surface");

    f.state.switch_desktop(1);
    assert!(goes_idle(&mut f, &mut c), "another desktop");
    f.state.switch_desktop(0);
    assert!(!goes_idle(&mut f, &mut c), "shown again");
    f.state.minimize(&sw);
    assert!(goes_idle(&mut f, &mut c), "minimized");
    f.state.unminimize(&sw);
    assert!(!goes_idle(&mut f, &mut c), "restored");

    // Covered, then itself the fullscreen window; then a cover elsewhere.
    let cover = window(&mut f, &mut player);
    let sc = f.window(&cover);
    f.state.fullscreen(&sc, None);
    f.roundtrip(&mut player);
    player.ack_and_draw(&cover, None, RED);
    f.roundtrip(&mut player);
    assert!(goes_idle(&mut f, &mut c), "covered");
    let outputs = f.state.outputs();
    f.state.fullscreen(&sc, Some(outputs[1].clone()));
    f.roundtrip(&mut player);
    assert!(!goes_idle(&mut f, &mut c), "the cover is on the other output");
    f.state.window_destroyed(&sc);
    f.state.fullscreen(&sw, None);
    f.roundtrip(&mut player);
    player.ack_and_draw(&w, None, RED);
    f.roundtrip(&mut player);
    assert!(!goes_idle(&mut f, &mut c), "fullscreen itself");

    // Locked, then unlocked.
    let (mut locker, lock, _) = f.lock(RED);
    assert!(goes_idle(&mut f, &mut c), "locked");
    lock.unlock_and_destroy();
    f.roundtrip(&mut locker);
    assert!(!goes_idle(&mut f, &mut c), "unlocked");

    // The program dies without destroying the inhibitor.
    assert!(second.is_alive());
    drop(player);
    for _ in 0..3 {
        f.dispatch();
    }
    assert!(goes_idle(&mut f, &mut c), "dead");
    assert!(f.state.idle.inhibitors.is_empty(), "or the list only grows");
}

#[test]
fn inhibitors_on_an_output_that_is_off_do_not_count() {
    let mut f = Fixture::new(&["1280x800", "1280x800"]);
    let mut c = f.client();
    let w = window(&mut f, &mut c);
    c.inhibit_idle(&w.surface);
    let (mut power, controls) = f.power_client();
    f.roundtrip(&mut c);
    // Activity would turn the output on: nothing else starts the timers.
    c.idle_notification(TIMEOUT, false);
    f.roundtrip(&mut c);
    f.pump_until(LONG, |_| false);
    f.roundtrip(&mut c);
    assert!(c.state.power.idle[0].is_empty());
    controls[1].set_mode(Mode::Off);
    f.roundtrip(&mut power);
    f.pump_until(LONG, |_| false);
    f.roundtrip(&mut c);
    assert!(c.state.power.idle[0].is_empty(), "another output");
    controls[0].set_mode(Mode::Off);
    f.roundtrip(&mut power);
    wait_idle(&mut f, &mut c, 0, &[true]);
}

#[test]
fn menus_and_panels_inhibit_too() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    c.idle_notification(TIMEOUT, false);
    let mut player = f.client();
    let w = window(&mut f, &mut player);
    let menu = player.popup(&w, (20, 20), (100, 100));
    let inhibitor = player.inhibit_idle(&menu.surface);
    f.roundtrip(&mut player);
    assert!(goes_idle(&mut f, &mut c), "not drawn yet");
    player.draw_popup(&menu, RED);
    f.roundtrip(&mut player);
    assert!(!goes_idle(&mut f, &mut c), "a menu");
    inhibitor.destroy();

    for (layer, seen) in [(Layer::Top, false), (Layer::Overlay, true)] {
        let panel = player.layer(layer, Anchor::Top, (300, 30), 0, KeyboardInteractivity::None);
        f.roundtrip(&mut player);
        player.draw_layer(&panel, RED);
        let inhibitor = player.inhibit_idle(&panel.surface);
        f.roundtrip(&mut player);
        assert!(!goes_idle(&mut f, &mut c), "{layer:?}");
        f.state.fullscreen(&f.window(&w), None);
        f.roundtrip(&mut player);
        player.ack_and_draw(&w, None, RED);
        f.roundtrip(&mut player);
        assert_eq!(!goes_idle(&mut f, &mut c), seen, "{layer:?} under fullscreen");
        f.state.unfullscreen(&f.window(&w));
        f.roundtrip(&mut player);
        player.ack_and_draw(&w, Some((400, 300)), RED);
        inhibitor.destroy();
        f.roundtrip(&mut player);
    }
}
