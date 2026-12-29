// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Turning outputs off and on, also when the monitors drop the connection
//! while they are off.

mod common;

use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use common::{power::*, *};
use reika_comp::{
    Options,
    backend::headless,
    privilege::{Group, Trust},
    reika_config::{Layers, write_atomic},
};
use smithay::backend::input::{ButtonState, InputTime, KeyState};
use wayland_client::Proxy;
use wayland_protocols_wlr::output_power_management::v1::client::zwlr_output_power_v1::Mode;

const RED: u32 = 0xffff_0000;
const GREEN: u32 = 0xff00_ff00;
const KEY_ENTER: u32 = 28 + 8;
const KEY_A: u32 = 30 + 8;

fn window(f: &mut Fixture, c: &mut TestClient) -> TestWindow {
    let w = c.toplevel(true);
    f.roundtrip(c);
    for _ in 0..2 {
        c.ack_and_draw(&w, Some((400, 300)), RED);
        f.roundtrip(c);
    }
    w
}

fn frames(f: &mut Fixture, name: &str) -> u64 {
    f.state.backend.headless().unwrap().frames(name)
}

fn all_off(f: &mut Fixture) -> (TestClient, usize) {
    let (mut c, controls) = f.power_client();
    controls.iter().for_each(|o| o.set_mode(Mode::Off));
    f.roundtrip(&mut c);
    assert!(f.state.outputs().iter().all(|o| !f.state.is_on(o)));
    (c, controls.len())
}

#[test]
fn only_the_outputs_privilege_shows_the_protocol() {
    let mut f = Fixture::new(&["1280x800"]);
    for (groups, expected) in [
        (vec![Group::Outputs], true),
        (
            vec![Group::Windows, Group::Capture, Group::Lock, Group::Clipboard],
            false,
        ),
        (vec![], false),
    ] {
        let c = f.client_with(Trust::Direct(groups.clone()));
        let seen = c
            .state
            .globals
            .iter()
            .any(|g| g.1 == "zwlr_output_power_manager_v1");
        assert_eq!(seen, expected, "{groups:?}");
    }
}

#[test]
fn every_client_hears_of_every_change() {
    let mut f = Fixture::new(&["1280x800", "1280x800"]);
    let (mut a, controls) = f.power_client();
    assert_eq!(a.state.power.modes, [vec![ON], vec![ON]]);
    controls[0].set_mode(Mode::On);
    f.roundtrip(&mut a);
    assert_eq!(a.state.power.modes[0], [ON], "no change");
    controls[0].set_mode(Mode::Off);
    f.roundtrip(&mut a);
    let (mut b, others) = f.power_client();
    assert_eq!(b.state.power.modes, [vec![OFF], vec![ON]], "the mode at first");
    others[0].set_mode(Mode::On);
    others[1].set_mode(Mode::Off);
    f.roundtrip(&mut b);
    f.roundtrip(&mut a);
    assert_eq!(a.state.power.modes, [vec![ON, OFF, ON], vec![ON, OFF]]);
    assert_eq!(b.state.power.modes, [vec![OFF, ON], vec![ON, OFF]]);
    // Input turns them on.
    f.nudge_pointer(1.0, 0.0);
    f.roundtrip(&mut a);
    assert_eq!(a.state.power.modes[1], [ON, OFF, ON]);

    headless::remove_output(&mut f.state, "HEADLESS-2");
    f.state.after_round();
    f.roundtrip(&mut a);
    assert_eq!(a.state.power.modes[1], [ON, OFF, ON, None], "failed");
    controls[1].set_mode(Mode::Off);
    f.roundtrip(&mut a);
    assert_eq!(a.state.power.modes[1].len(), 4, "nothing after it");
    assert_eq!(a.state.power.modes[0], [ON, OFF, ON]);
    // A control for an output that is gone.
    let gone = a.state.outputs[1].clone();
    a.power_control(&gone);
    f.roundtrip(&mut a);
    assert_eq!(a.state.power.modes[2], [None]);
}

#[test]
fn an_output_that_is_off_stays_and_draws_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    write_atomic(&path, "").unwrap();
    let options = Options {
        config: Some(Layers {
            paths: vec![path.clone()],
        }),
        ..Default::default()
    };
    let mut f = Fixture::with_options(&["1280x800"], options);
    let mut c = f.client();
    let w = window(&mut f, &mut c);
    let before = f.frame_location(&w);
    f.render();
    let _power = all_off(&mut f);
    let drawn = frames(&mut f, "HEADLESS-1");
    let callback = c.frame(&w.surface);
    c.ack_and_draw(&w, Some((400, 300)), GREEN);
    f.roundtrip(&mut c);
    f.render();
    f.roundtrip(&mut c);
    assert_eq!(frames(&mut f, "HEADLESS-1"), drawn);
    assert_eq!(callback.load(Ordering::SeqCst), 0, "not with each frame");
    let output = f.state.outputs().remove(0);
    assert_eq!(f.frame_location(&w), before);
    assert_eq!(f.state.work_area(&output).size, (1280, 800).into());

    // But about once a second.
    let start = Instant::now();
    while callback.load(Ordering::SeqCst) == 0 {
        assert!(start.elapsed() < Duration::from_secs(3));
        f.pump_until(Duration::from_millis(20), |_| false);
        f.roundtrip(&mut c);
    }

    // Settings wait until it is on.
    write_atomic(&path, "[[outputs]]\nmatch = \"HEADLESS-1\"\nscale = 1.6\n").unwrap();
    assert!(f.pump_until(Duration::from_secs(5), |s| s.settings.outputs.len() == 1));
    f.pump_until(Duration::from_millis(50), |_| false);
    assert!(!f.state.is_on(&output));
    assert_eq!(frames(&mut f, "HEADLESS-1"), drawn);
    assert_eq!(output.current_scale().fractional_scale(), 1.0);
    f.nudge_pointer(1.0, 0.0);
    assert_eq!(output.current_scale().fractional_scale(), 1.6);

    // Drawn whole.
    f.render();
    assert_eq!(frames(&mut f, "HEADLESS-1"), drawn + 1);
    let shot = f
        .state
        .backend
        .headless()
        .unwrap()
        .snapshot("HEADLESS-1")
        .unwrap();
    assert!(shot.pixels.contains(&GREEN));
}

#[test]
fn an_output_that_wakes_is_drawn_whole() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    window(&mut f, &mut c);
    let shot = |f: &mut Fixture| {
        f.state
            .backend
            .headless()
            .unwrap()
            .snapshot("HEADLESS-1")
            .unwrap()
    };
    f.render();
    let before = shot(&mut f);
    let (mut power, controls) = f.power_client();
    controls[0].set_mode(Mode::Off);
    f.roundtrip(&mut power);
    assert!(shot(&mut f).pixels.iter().all(|p| p & 0xff_ffff == 0), "black");
    // Nothing changed meanwhile, the pointer included.
    controls[0].set_mode(Mode::On);
    f.roundtrip(&mut power);
    f.render();
    assert!(shot(&mut f).pixels == before.pixels);
}

#[test]
fn presses_wake_and_releases_do_not() {
    type Input<'a> = (&'a str, bool, &'a dyn Fn(&mut Fixture));
    let time = InputTime::now();
    let inputs: [Input; 8] = [
        ("key release", false, &|f| f.key(KEY_ENTER, KeyState::Released)),
        ("key press", true, &|f| f.key(KEY_A, KeyState::Pressed)),
        ("motion", true, &|f| f.nudge_pointer(1.0, 0.0)),
        ("no motion", false, &|f| f.nudge_pointer(0.0, 0.0)),
        ("button", true, &|f| {
            f.state.pointer_button(BTN_LEFT, ButtonState::Pressed, time)
        }),
        ("button release", false, &|f| {
            f.state.pointer_button(BTN_LEFT, ButtonState::Released, time)
        }),
        ("touch", true, &|f| f.touch_down(0, (10.0, 10.0))),
        ("finger up", false, &|f| f.touch_up(0)),
    ];
    let mut f = Fixture::new(&["1280x800", "1280x800"]);
    f.state.set_touch_available(true);
    f.key(KEY_ENTER, KeyState::Pressed);
    for (name, wakes, input) in inputs {
        let _power = all_off(&mut f);
        input(&mut f);
        for output in f.state.outputs() {
            assert_eq!(f.state.is_on(&output), wakes, "{name}");
        }
        f.state.wake();
    }
}

#[test]
fn the_lock_is_the_first_thing_shown_and_gets_the_waking_key() {
    let mut f = Fixture::new(&["1280x800", "1280x800"]);
    let mut c = f.client();
    window(&mut f, &mut c);
    f.render();
    let _power = all_off(&mut f);
    let drawn = frames(&mut f, "HEADLESS-1");
    let mut locker = f.locker();
    let lock = locker.request_lock();
    f.roundtrip(&mut locker);
    f.roundtrip(&mut locker);
    assert_eq!(locker.state.lock.events, ["locked"], "at once: nothing is shown");
    assert_eq!(frames(&mut f, "HEADLESS-1"), drawn);
    locker.lock_surfaces(&mut f, &lock, GREEN);

    // The monitors drop the connection, and come back, while they sleep.
    for connected in [false, true] {
        for name in ["HEADLESS-1", "HEADLESS-2"] {
            headless::set_connected(&mut f.state, name, connected);
            f.dispatch();
            f.roundtrip(&mut locker);
        }
        assert_eq!(f.state.outputs().len(), 2, "kept");
        assert_eq!(frames(&mut f, "HEADLESS-1"), drawn, "nothing wakes them");
    }
    f.tap(KEY_A);
    f.roundtrip(&mut locker);
    assert_eq!(locker.state.keys, [(KEY_A - 8, true), (KEY_A - 8, false)]);
    f.render();
    let shot = f
        .state
        .backend
        .headless()
        .unwrap()
        .snapshot("HEADLESS-1")
        .unwrap();
    assert!(!shot.pixels.contains(&RED) && shot.pixels.contains(&GREEN));
}

#[test]
fn monitors_that_drop_out_while_off_change_nothing_until_they_wake() {
    let mut f = Fixture::new(&["1280x800", "1280x800"]);
    let mut c = f.client();
    let w = window(&mut f, &mut c);
    let sw = f.window(&w);
    f.state.place(&sw, (1400, 100).into());
    f.render();
    let (mut power, _) = all_off(&mut f);
    let drawn = frames(&mut f, "HEADLESS-2");
    let drop_out = |f: &mut Fixture, connected: bool| {
        for name in ["HEADLESS-1", "HEADLESS-2"] {
            headless::set_connected(&mut f.state, name, connected);
            f.state.after_round();
            f.render();
            assert_eq!(f.state.outputs().len(), 2);
            assert_eq!(f.frame_location(&w), Some((1400, 100).into()));
            assert!(sw.data().home.is_none());
        }
    };
    drop_out(&mut f, false);
    drop_out(&mut f, true);
    assert_eq!(frames(&mut f, "HEADLESS-2"), drawn);
    f.roundtrip(&mut power);
    assert_eq!(power.state.power.modes[1], [ON, OFF]);
    f.nudge_pointer(1.0, 0.0);
    f.render();
    assert_eq!(frames(&mut f, "HEADLESS-2"), drawn + 1);
    assert_eq!(f.frame_location(&w), Some((1400, 100).into()));

    // Still gone when the others wake: taken away then, and not before.
    let (mut power, _) = all_off(&mut f);
    headless::set_connected(&mut f.state, "HEADLESS-2", false);
    f.state.after_round();
    assert_eq!(f.state.outputs().len(), 2);
    f.nudge_pointer(1.0, 0.0);
    assert_eq!(f.state.outputs().len(), 1);
    assert!(f.frame_location(&w).unwrap().x < 1280);
    f.roundtrip(&mut power);
    assert_eq!(power.state.power.modes[1], [ON, OFF, None]);
    headless::set_connected(&mut f.state, "HEADLESS-2", true);
    f.state.after_round();
    assert_eq!(f.frame_location(&w), Some((1400, 100).into()), "back home");
}

#[test]
fn turning_the_last_output_on_applies_what_waited() {
    let mut f = Fixture::new(&["1280x800", "1280x800"]);
    let (mut c, controls) = f.power_client();
    controls[0].set_mode(Mode::Off);
    f.roundtrip(&mut c);
    headless::set_connected(&mut f.state, "HEADLESS-2", false);
    f.state.after_round();
    assert_eq!(f.state.outputs().len(), 2);
    controls[0].set_mode(Mode::On);
    f.roundtrip(&mut c);
    f.roundtrip(&mut c);
    assert_eq!(f.state.outputs().len(), 1);
}

#[test]
fn an_unknown_mode_is_a_protocol_error() {
    let mut f = Fixture::new(&["1280x800"]);
    let (c, controls) = f.power_client();
    let request = wayland_client::backend::protocol::Message {
        sender_id: controls[0].id(),
        opcode: 0,
        args: [wayland_client::backend::protocol::Argument::Uint(7)]
            .into_iter()
            .collect(),
    };
    c.conn.backend().send_request(request, None, None).unwrap();
    let refused = (0..20).any(|_| {
        let flushed = c.conn.flush();
        f.dispatch();
        let read = c.queue.prepare_read().map(|guard| guard.read());
        read.is_some_and(|r| r.is_err()) && flushed.is_err()
    });
    assert!(refused);
    assert!(f.state.is_on(&f.state.outputs()[0]));
}

// Monitors that drop out after waking, as the MPG 271QX does: both within
// 0.4 s, and back 3 s after waking.

const BOTH: [&str; 2] = ["HEADLESS-1", "HEADLESS-2"];
const SETTLE: Duration = Duration::from_millis(400);

fn settling(settle: Duration) -> Fixture {
    let options = Options {
        settle: Some(settle),
        ..Default::default()
    };
    Fixture::with_options(&["1280x800", "1280x800"], options)
}

fn connect(f: &mut Fixture, name: &str, connected: bool) {
    headless::set_connected(&mut f.state, name, connected);
    f.state.after_round();
}

fn is_held(f: &Fixture, i: usize) -> bool {
    f.state.backend.is_held(&f.state.outputs()[i])
}

#[test]
fn a_password_typed_while_the_monitors_drop_out_is_not_lost() {
    let mut f = settling(Duration::from_secs(60));
    let mut c = f.client();
    let w = window(&mut f, &mut c);
    f.state.place(&f.window(&w), (1400, 100).into());
    let (mut locker, _lock, surfaces) = f.lock(GREEN);
    f.render();
    let (mut power, _) = all_off(&mut f);
    f.tap(KEY_A);
    f.render();
    for name in BOTH {
        connect(&mut f, name, false);
        f.tap(KEY_A);
    }
    assert!(is_held(&f, 0) && is_held(&f, 1));
    f.tap(KEY_A);

    // Nothing is drawn to a monitor that is gone, or not ready.
    let drawn = BOTH.map(|name| frames(&mut f, name));
    f.render();
    for name in BOTH {
        headless::set_starting(&mut f.state, name, true);
        connect(&mut f, name, true);
        f.tap(KEY_A);
        f.render();
    }
    assert!(is_held(&f, 0) && is_held(&f, 1), "they offer other modes");
    assert_eq!(BOTH.map(|name| frames(&mut f, name)), drawn);
    for name in BOTH {
        let shot = f.state.backend.headless().unwrap().snapshot(name).unwrap();
        assert!(
            shot.pixels.iter().all(|p| p & 0xff_ffff == 0),
            "{name} shows nothing"
        );
        headless::set_starting(&mut f.state, name, false);
        f.state.after_round();
        f.tap(KEY_A);
    }
    assert!(!is_held(&f, 0) && !is_held(&f, 1));
    f.render();

    // The whole password, to the same surface.
    f.roundtrip(&mut locker);
    assert_eq!(
        locker.state.keys,
        [(KEY_A - 8, true), (KEY_A - 8, false)].repeat(8)
    );
    assert_eq!(locker.state.keyboard_focus, surfaces[0].id());
    for name in BOTH {
        let shot = f.state.backend.headless().unwrap().snapshot(name).unwrap();
        assert!(
            shot.pixels.contains(&GREEN) && !shot.pixels.contains(&RED),
            "{name}"
        );
    }
    assert_eq!(f.frame_location(&w), Some((1400, 100).into()));
    assert!(f.window(&w).data().home.is_none(), "it never left");
    f.roundtrip(&mut power);
    assert_eq!(power.state.power.modes, [[ON, OFF, ON], [ON, OFF, ON]]);
}

#[test]
fn a_monitor_that_does_not_come_back_is_taken_away() {
    let mut f = settling(SETTLE);
    let mut c = f.client();
    let w = window(&mut f, &mut c);
    let sw = f.window(&w);
    f.state.place(&sw, (1400, 100).into());
    let _power = all_off(&mut f);
    f.nudge_pointer(1.0, 0.0);
    connect(&mut f, "HEADLESS-2", false);
    assert!(is_held(&f, 1) && !is_held(&f, 0));
    assert_eq!(f.state.outputs().len(), 2);
    let start = Instant::now();
    assert!(f.pump_until(Duration::from_secs(5), |s| s.outputs().len() == 1));
    assert!(start.elapsed() > SETTLE / 2);
    assert!(f.frame_location(&w).unwrap().x < 1280);
    assert!(!f.state.backend.holds_any());

    // It comes back later, and so does its window.
    connect(&mut f, "HEADLESS-2", true);
    assert_eq!(f.frame_location(&w), Some((1400, 100).into()));
    // From now on, one that drops out is taken away at once.
    connect(&mut f, "HEADLESS-2", false);
    assert_eq!(f.state.outputs().len(), 1);
}

#[test]
fn a_new_monitor_waits_only_while_an_output_is_held() {
    let mut f = settling(Duration::from_secs(60));
    connect(&mut f, "HEADLESS-2", false);
    let _power = all_off(&mut f);
    f.nudge_pointer(1.0, 0.0);
    connect(&mut f, "HEADLESS-2", true);
    assert_eq!(f.state.outputs().len(), 2, "none is held");
    connect(&mut f, "HEADLESS-2", false);
    connect(&mut f, "HEADLESS-1", false);
    assert_eq!(f.state.outputs().len(), 2);
    connect(&mut f, "HEADLESS-1", true);
    assert!(is_held(&f, 1) && !is_held(&f, 0), "each by itself");
    assert_eq!(f.state.outputs().len(), 2);
}

#[test]
fn waking_again_holds_outputs_for_the_whole_time_again() {
    let mut f = settling(SETTLE);
    let _first = all_off(&mut f);
    f.nudge_pointer(1.0, 0.0);
    f.pump_until(SETTLE * 3 / 4, |_| false);
    let _second = all_off(&mut f);
    f.nudge_pointer(1.0, 0.0);
    connect(&mut f, "HEADLESS-2", false);
    // Past the first time's end.
    f.pump_until(SETTLE / 2, |_| false);
    assert!(is_held(&f, 1));
    assert!(f.pump_until(Duration::from_secs(5), |s| s.outputs().len() == 1));
}

#[test]
fn turning_a_held_output_off_and_on_shows_it_again() {
    let mut f = settling(SETTLE);
    let _power = all_off(&mut f);
    f.nudge_pointer(1.0, 0.0);
    connect(&mut f, "HEADLESS-2", false);
    assert!(is_held(&f, 1));
    let _again = all_off(&mut f);
    assert!(!f.state.backend.holds_any());
    // The first time ends while they are off: nothing changes.
    f.pump_until(SETTLE * 2, |_| false);
    assert_eq!(f.state.outputs().len(), 2);
    connect(&mut f, "HEADLESS-2", true);
    assert!(!f.state.is_on(&f.state.outputs()[1]));
    f.nudge_pointer(1.0, 0.0);
    let drawn = frames(&mut f, "HEADLESS-2");
    f.render();
    assert_eq!(frames(&mut f, "HEADLESS-2"), drawn + 1);
}

#[test]
fn locking_does_not_wait_for_a_held_output() {
    let mut f = settling(Duration::from_secs(60));
    let _power = all_off(&mut f);
    f.nudge_pointer(1.0, 0.0);
    f.render();
    connect(&mut f, "HEADLESS-2", false);
    let mut locker = f.locker();
    locker.request_lock();
    f.roundtrip(&mut locker);
    assert!(locker.state.lock.events.is_empty(), "the other one counts");
    f.render();
    f.roundtrip(&mut locker);
    assert_eq!(locker.state.lock.events, ["locked"]);
}

#[test]
fn a_monitor_that_is_gone_is_not_turned_on_first() {
    let mut f = Fixture::new(&["1280x800", "1280x800"]);
    let (mut c, controls) = f.power_client();
    controls[1].set_mode(Mode::Off);
    f.roundtrip(&mut c);
    connect(&mut f, "HEADLESS-2", false);
    controls[1].set_mode(Mode::On);
    f.roundtrip(&mut c);
    f.roundtrip(&mut c);
    assert_eq!(c.state.power.modes[1], [ON, OFF, None]);
    assert_eq!(f.state.outputs().len(), 1);
}

/// The graphics card may sleep while no monitor is connected, and not notice
/// one that is turned on.
#[test]
fn input_without_an_output_looks_for_monitors() {
    let mut f = Fixture::new(&["1280x800", "1280x800"]);
    connect(&mut f, "HEADLESS-1", false);
    connect(&mut f, "HEADLESS-2", false);
    assert!(f.state.outputs().is_empty());
    for name in ["HEADLESS-1", "HEADLESS-2"] {
        headless::set_connected_unnoticed(&mut f.state, name, true);
    }
    for _ in 0..3 {
        f.dispatch();
    }
    assert!(f.state.outputs().is_empty());
    f.key(KEY_A, KeyState::Pressed);
    f.state.after_round();
    assert_eq!(f.state.outputs().len(), 2);
    // With an output, input does not look.
    headless::set_connected_unnoticed(&mut f.state, "HEADLESS-2", false);
    f.key(KEY_A, KeyState::Released);
    f.key(KEY_A, KeyState::Pressed);
    f.state.after_round();
    assert_eq!(f.state.outputs().len(), 2);
}

// While another virtual terminal takes the display, the kernel refuses
// changes before the session's pause arrives.

#[test]
fn a_monitor_that_drops_out_during_a_terminal_switch_keeps_its_output() {
    let mut f = Fixture::new(&["1280x800", "1280x800"]);
    let mut c = f.client();
    let w = window(&mut f, &mut c);
    f.state.place(&f.window(&w), (1400, 100).into());
    headless::set_taken(&mut f.state, true);
    connect(&mut f, "HEADLESS-2", false);
    assert_eq!(f.state.outputs().len(), 2);
    connect(&mut f, "HEADLESS-2", true);
    headless::set_taken(&mut f.state, false);
    f.state.after_round();
    assert_eq!(f.state.outputs().len(), 2);
    assert_eq!(f.frame_location(&w), Some((1400, 100).into()));
    assert!(f.window(&w).data().home.is_none(), "it never left");

    // One that is still gone is taken away afterwards.
    headless::set_taken(&mut f.state, true);
    connect(&mut f, "HEADLESS-2", false);
    headless::set_taken(&mut f.state, false);
    f.state.after_round();
    assert_eq!(f.state.outputs().len(), 1);
}

#[test]
fn waking_while_the_display_is_taken_changes_no_connections() {
    let mut f = settling(Duration::from_secs(60));
    let _power = all_off(&mut f);
    connect(&mut f, "HEADLESS-2", false);
    headless::set_taken(&mut f.state, true);
    f.nudge_pointer(1.0, 0.0);
    f.state.after_round();
    assert_eq!(f.state.outputs().len(), 2, "it waits");
    connect(&mut f, "HEADLESS-1", false);
    assert!(!f.state.backend.holds_any(), "nothing can be turned off");
    connect(&mut f, "HEADLESS-1", true);
    connect(&mut f, "HEADLESS-2", true);
    headless::set_taken(&mut f.state, false);
    f.state.after_round();
    assert_eq!(f.state.outputs().len(), 2);
}

#[test]
fn holding_does_not_end_while_the_display_is_taken() {
    let mut f = settling(SETTLE);
    let _power = all_off(&mut f);
    f.nudge_pointer(1.0, 0.0);
    connect(&mut f, "HEADLESS-2", false);
    assert!(is_held(&f, 1));
    headless::set_taken(&mut f.state, true);
    f.pump_until(SETTLE * 2, |_| false);
    assert!(is_held(&f, 1));
    headless::set_taken(&mut f.state, false);
    assert!(f.pump_until(Duration::from_secs(5), |s| s.outputs().len() == 1));
}
