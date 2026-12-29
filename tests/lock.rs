// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The session lock: what is shown, who gets input, and what happens when
//! the lock program dies.

mod common;

use std::{
    fs,
    time::{Duration, Instant},
};

use common::*;
use reika_comp::{
    Options,
    backend::headless,
    config::Settings,
    focus::KeyboardFocus,
    privilege::{Group, Trust},
    shell::ReikaWindow,
};
use smithay::{
    backend::input::{ButtonState, InputTime, KeyState},
    input::pointer::CursorImageStatus,
};
use wayland_client::Proxy;
use wayland_protocols::{
    wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::Lifetime,
    xdg::shell::client::xdg_toplevel::State as Xdg,
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
};

const RED: u32 = 0xffff_0000;
const GREEN: u32 = 0xff00_ff00;

const KEY_LEFTCTRL: u32 = 29 + 8;
const KEY_LEFTSHIFT: u32 = 42 + 8;
const KEY_LEFTMETA: u32 = 125 + 8;
const KEY_BACKSPACE: u32 = 14 + 8;
const KEY_A: u32 = 30 + 8;
const KEY_L: u32 = 38 + 8;
const KEY_LEFT: u32 = 105 + 8;
const KEY_F2: u32 = 60 + 8;
const KEY_F4: u32 = 62 + 8;

fn window(f: &mut Fixture, c: &mut TestClient) -> TestWindow {
    let w = c.toplevel(true);
    f.roundtrip(c);
    for _ in 0..2 {
        c.ack_and_draw(&w, Some((400, 300)), RED);
        f.roundtrip(c);
    }
    w
}

fn hold(f: &mut Fixture, keys: &[u32]) {
    keys.iter().for_each(|k| f.key(*k, KeyState::Pressed));
}

fn release(f: &mut Fixture, keys: &[u32]) {
    keys.iter().rev().for_each(|k| f.key(*k, KeyState::Released));
}

fn chord(f: &mut Fixture, keys: &[u32]) {
    hold(f, keys);
    release(f, keys);
}

/// Every pixel of an output except near the pointer is `color`.
fn assert_only(f: &mut Fixture, output: &str, color: [i32; 3], when: &str) {
    f.render();
    let location = f.pointer_location();
    let index: i32 = output.strip_prefix("HEADLESS-").unwrap().parse().unwrap();
    let outputs = f.state.outputs();
    let geo = f
        .state
        .space
        .output_geometry(&outputs[index as usize - 1])
        .unwrap();
    let cursor = (location.x as i32 - geo.loc.x, location.y as i32 - geo.loc.y);
    let shot = f.state.backend.headless().unwrap().snapshot(output).unwrap();
    for y in 0..shot.height as i32 {
        for x in 0..shot.width as i32 {
            if (x - cursor.0).abs() < 48 && (y - cursor.1).abs() < 48 {
                continue;
            }
            let p = shot.pixel(x as usize, y as usize);
            let rgb = [16, 8, 0].map(|shift| (p >> shift & 0xff) as i32);
            let close = rgb.iter().zip(color).all(|(a, b)| (a - b).abs() <= 2);
            assert!(close, "{when}: {rgb:?} at {x}, {y} on {output}, not {color:?}");
        }
    }
}

fn theme_rgb(f: &Fixture, name: &str) -> [i32; 3] {
    let c = f.state.theme.color(name);
    [c.r, c.g, c.b].map(|v| (v * 255.0).round() as i32)
}

fn focused_surface(f: &Fixture) -> Option<u32> {
    use smithay::reexports::wayland_server::Resource;
    match f.state.keyboard_focus() {
        Some(KeyboardFocus::Surface(s)) => Some(s.id().protocol_id()),
        Some(KeyboardFocus::X11(_)) => panic!("an X11 window has the keyboard"),
        None => None,
    }
}

// Confirmation.

#[test]
fn only_the_lock_privilege_shows_the_protocol() {
    let mut f = Fixture::new(&["1280x800"]);
    for (groups, expected) in [
        (vec![Group::Lock], true),
        (
            vec![Group::Windows, Group::Capture, Group::Outputs, Group::Clipboard],
            false,
        ),
        (vec![], false),
    ] {
        let c = f.client_with(Trust::Direct(groups.clone()));
        let seen = c
            .state
            .globals
            .iter()
            .any(|g| g.1 == "ext_session_lock_manager_v1");
        assert_eq!(seen, expected, "{groups:?}");
    }
}

#[test]
fn locked_waits_for_a_locked_frame_on_every_output() {
    let mut f = Fixture::new(&["1280x800", "1280x800"]);
    f.render();
    let outputs = f.state.outputs();
    let mut c = f.locker();
    let lock = c.request_lock();
    f.roundtrip(&mut c);
    f.roundtrip(&mut c);
    assert!(f.state.is_locked(), "already locked for everyone else");
    assert!(c.state.lock.events.is_empty(), "no frame was drawn since");

    let generation = f.state.lock_generation();
    for output in &outputs {
        f.state.lock_frame_shown(output, None);
        f.state.lock_frame_shown(output, generation.map(|g| g - 1));
    }
    f.roundtrip(&mut c);
    f.roundtrip(&mut c);
    assert!(c.state.lock.events.is_empty(), "frames drawn before the request");

    f.state.lock_frame_shown(&outputs[0], generation);
    f.roundtrip(&mut c);
    f.roundtrip(&mut c);
    assert!(c.state.lock.events.is_empty(), "one output of two");

    // Not waiting for any lock surface.
    f.render();
    f.roundtrip(&mut c);
    assert_eq!(c.state.lock.events, ["locked"]);

    // A later lock needs new frames.
    lock.unlock_and_destroy();
    f.roundtrip(&mut c);
    assert!(!f.state.is_locked());
    c.request_lock();
    f.roundtrip(&mut c);
    f.state.lock_frame_shown(&outputs[0], generation);
    f.state.lock_frame_shown(&outputs[1], generation);
    f.roundtrip(&mut c);
    f.roundtrip(&mut c);
    assert_eq!(c.state.lock.events, ["locked"], "the earlier lock's frames");
    f.render();
    f.roundtrip(&mut c);
    assert_eq!(c.state.lock.events, ["locked", "locked"]);
}

#[test]
fn an_output_without_a_locked_frame_is_turned_off() {
    let mut f = Fixture::new(&["1280x800", "1280x800"]);
    let mut c = f.locker();
    c.request_lock();
    f.roundtrip(&mut c);
    let outputs = f.state.outputs();
    let generation = f.state.lock_generation();
    f.state.lock_frame_shown(&outputs[0], generation);
    let start = Instant::now();
    while c.state.lock.events.is_empty() {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(20));
        f.roundtrip(&mut c);
    }
    assert!(start.elapsed() > Duration::from_millis(900));
    let backend = f.state.backend.headless().unwrap();
    assert!(!backend.is_off("HEADLESS-1"), "it had confirmed");
    assert!(backend.is_off("HEADLESS-2"));
    // It comes back with a locked frame.
    let background = theme_rgb(&f, "surface-000");
    assert_only(&mut f, "HEADLESS-2", background, "back on");
    assert!(!f.state.backend.headless().unwrap().is_off("HEADLESS-2"));
}

// What is shown.

#[test]
fn nothing_but_the_lock_is_shown() {
    for fullscreen in [false, true] {
        let mut f = Fixture::new(&["1280x800"]);
        let mut c = f.client();
        let below = window(&mut f, &mut c);
        let w = window(&mut f, &mut c);
        let at = f.frame_location(&w).unwrap();
        // A client cursor, a menu, panels on every layer, and a drag icon.
        f.move_pointer(at.x as f64 + 50.0, at.y as f64 + 100.0);
        f.roundtrip(&mut c);
        let cursor = c.state.compositor().create_surface(&c.qh, ());
        let pointer = c.state.pointer.clone().unwrap();
        pointer.set_cursor(c.state.pointer_serial, Some(&cursor), 0, 0);
        let buffer = c.buffer((300, 300), RED);
        cursor.attach(Some(&buffer), 0, 0);
        cursor.commit();
        let menu = c.popup(&w, (20, 20), (200, 200));
        f.roundtrip(&mut c);
        c.draw_popup(&menu, RED);
        for layer in [Layer::Background, Layer::Bottom, Layer::Top, Layer::Overlay] {
            let panel = c.layer(layer, Anchor::Top, (600, 40), 0, KeyboardInteractivity::None);
            f.roundtrip(&mut c);
            c.draw_layer(&panel, RED);
        }
        f.roundtrip(&mut c);
        if fullscreen {
            f.state.fullscreen(&f.window(&below), None);
            f.roundtrip(&mut c);
            c.ack_and_draw(&below, None, RED);
            f.roundtrip(&mut c);
        }
        assert!(matches!(f.state.cursor_status, CursorImageStatus::Surface(_)));
        f.state.dnd_icon = f.window(&w).wl_surface();
        f.render();
        let output = f.state.outputs().remove(0);
        assert_eq!(f.state.fullscreen_on_top(&output), fullscreen);

        let mut locker = f.locker();
        let lock = locker.request_lock();
        f.roundtrip(&mut locker);
        let background = theme_rgb(&f, "surface-000");
        assert!(!f.state.fullscreen_on_top(&output), "for VRR");
        assert!(f.state.dnd_icon.is_none());
        // Not drawn either, whatever sets it.
        f.state.dnd_icon = f.window(&w).wl_surface();
        assert_only(&mut f, "HEADLESS-1", background, "before a lock surface");
        let at = f.pointer_location();
        assert!(
            !matches!(f.state.effective_cursor(), CursorImageStatus::Surface(_)),
            "{at:?}"
        );

        // Whatever programs do behind the lock.
        let new = window(&mut f, &mut c);
        f.state.fullscreen(&f.window(&new), None);
        f.roundtrip(&mut c);
        let menu = c.popup(&w, (20, 20), (200, 200));
        f.roundtrip(&mut c);
        c.draw_popup(&menu, RED);
        f.roundtrip(&mut c);
        assert_only(&mut f, "HEADLESS-1", background, "new windows");
        assert!(!f.state.tearing_on(&output));

        locker.lock_surfaces(&mut f, &lock, GREEN);
        assert_only(&mut f, "HEADLESS-1", [0, 255, 0], "with a lock surface");
    }
}

#[test]
fn a_desktop_switch_being_animated_is_not_shown() {
    let options = Options {
        animations: Some(true),
        ..Default::default()
    };
    let mut f = Fixture::with_options(&["1280x800"], options);
    let mut c = f.client();
    window(&mut f, &mut c);
    f.state.switch_desktop(1);
    assert!(f.state.slide.is_some());
    let mut locker = f.locker();
    locker.request_lock();
    f.roundtrip(&mut locker);
    let background = theme_rgb(&f, "surface-000");
    assert_only(&mut f, "HEADLESS-1", background, "sliding");
}

// Input.

#[test]
fn only_the_lock_surface_gets_input() {
    let mut f = Fixture::new(&["1280x800"]);
    f.state.set_touch_available(true);
    let mut c = f.client();
    let w = window(&mut f, &mut c);
    c.touch();
    let at = f.frame_location(&w).unwrap();
    let inside = (at.x as f64 + 50.0, at.y as f64 + 100.0);
    f.click(inside.0, inside.1);
    f.roundtrip(&mut c);
    assert_eq!(c.state.buttons.len(), 2);

    // Held from before the lock: the lock binding's modifiers, and a key
    // that went to the program.
    hold(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_A]);
    f.state
        .touch_down(Some(0).into(), inside.into(), InputTime::now());
    f.state.touch_frame();
    f.roundtrip(&mut c);
    c.state.keys.clear();
    c.state.buttons.clear();
    c.state.touches.clear();

    let (mut locker, _lock, surfaces) = f.lock(GREEN);
    locker.touch();
    f.roundtrip(&mut locker);
    assert_eq!(locker.state.keyboard_focus, surfaces[0].id());
    assert_eq!(locker.state.pointer_focus, surfaces[0].id());
    assert_eq!(locker.state.enter_keys, [] as [u32; 0]);
    assert_ne!(locker.state.modifiers, 0, "Ctrl and Alt are down");
    release(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_A]);
    f.touch_up(0);
    f.roundtrip(&mut locker);
    assert_eq!(locker.state.keys, [], "not pressed on the lock surface");
    assert_eq!(locker.state.modifiers, 0, "or the password cannot be typed");
    assert_eq!(locker.state.touches, []);

    f.tap(KEY_A);
    f.click(inside.0, inside.1);
    f.tap_screen(inside);
    f.roundtrip(&mut locker);
    assert_eq!(locker.state.keys, [(KEY_A - 8, true), (KEY_A - 8, false)]);
    assert_eq!(locker.state.buttons, [(BTN_LEFT, true), (BTN_LEFT, false)]);
    assert!(!locker.state.touches.is_empty());

    f.roundtrip(&mut c);
    assert_eq!(c.state.keyboard_focus, None);
    assert_eq!(c.state.pointer_focus, None);
    assert_eq!(c.state.keys, []);
    assert_eq!(c.state.buttons, []);
    let touched = |e: &TouchEvent| matches!(e, TouchEvent::Down { .. });
    assert!(!c.state.touches.iter().any(touched), "{:?}", c.state.touches);
}

#[test]
fn nothing_takes_the_focus_from_the_lock_surface() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    let first = window(&mut f, &mut c);
    let second = window(&mut f, &mut c);
    let (f1, f2) = (f.window(&first), f.window(&second));
    let mut bar = f.client_with(Trust::Direct(vec![Group::Windows]));
    bar.wlr_list();
    let pager = bar.workspace_manager();
    f.roundtrip(&mut bar);
    // A token with a valid serial, from before the lock.
    f.tap(KEY_A);
    let at = f.frame_location(&second).unwrap();
    f.click(at.x as f64 + 50.0, at.y as f64 + 100.0);
    f.roundtrip(&mut c);
    c.request_token(Some(c.state.pointer_serial), &second.surface);
    f.roundtrip(&mut c);
    let token = c.state.tokens.pop().unwrap();
    f.state.move_to_desktop(&f1, 1);
    f.state.after_round();

    let (mut locker, _lock, surfaces) = f.lock(GREEN);
    let expected = surfaces[0].id();
    let check = |f: &mut Fixture, what: &str| {
        f.state.after_round();
        assert_eq!(focused_surface(f), expected, "{what}");
        assert_eq!(f.state.current_desk, 0, "{what}");
        let active: Vec<ReikaWindow> = f.state.all_windows();
        let pending =
            smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Activated;
        assert!(!active.iter().any(|w| w.pending_has(pending)), "{what}");
    };
    check(&mut f, "locked");

    // Committed again and again, as a launcher does.
    let exclusive = KeyboardInteractivity::Exclusive;
    let launcher = c.layer(Layer::Overlay, Anchor::Top, (300, 300), 0, exclusive);
    f.roundtrip(&mut c);
    c.draw_layer(&launcher, RED);
    for _ in 0..2 {
        launcher.surface.commit();
        f.roundtrip(&mut c);
        check(&mut f, "an exclusive layer");
    }
    let new = window(&mut f, &mut c);
    check(&mut f, "a new window");
    let activation = c.state.activation.clone().unwrap();
    activation.activate(token, &first.surface);
    f.roundtrip(&mut c);
    check(&mut f, "an activation token");
    assert!(f1.data().urgent);
    let seat = bar.state.seat.clone().unwrap();
    for listed in bar.state.wlr_windows.clone() {
        listed.handle.activate(&seat);
        listed.handle.set_minimized();
        listed.handle.unset_minimized();
    }
    f.roundtrip(&mut bar);
    check(&mut f, "a taskbar");
    assert!(f.state.minimized.is_empty());
    bar.state.workspace_list()[1].handle.activate();
    pager.commit();
    f.roundtrip(&mut bar);
    check(&mut f, "a pager");
    f.swipe(4, (-400.0, 0.0), 4, false);
    check(&mut f, "a desktop swipe");
    let menu = c.popup(&second, (20, 20), (200, 200));
    let seat = c.state.seat.clone().unwrap();
    menu.popup.grab(&seat, c.state.pointer_serial);
    f.roundtrip(&mut c);
    // The grab is asked for when the menu first draws.
    c.draw_popup(&menu, RED);
    f.roundtrip(&mut c);
    check(&mut f, "a menu");
    assert!(!f.state.seat.get_keyboard().unwrap().is_grabbed());
    assert!(!f.state.seat.get_pointer().unwrap().is_grabbed());
    f.roundtrip(&mut c);
    assert_eq!(c.state.popups_done.len(), 1);
    f.state
        .focus_window(Some(&f2), smithay::utils::SERIAL_COUNTER.next_serial());
    check(&mut f, "a window");
    c.lock_pointer(&second.surface, Lifetime::Persistent);
    f.roundtrip(&mut c);
    f.nudge_pointer(5.0, 5.0);
    f.roundtrip(&mut c);
    assert!(c.state.constraint.is_empty());
    check(&mut f, "a pointer constraint");
    f.click(at.x as f64 + 50.0, at.y as f64 + 100.0);
    check(&mut f, "a click");
    f.state.window_destroyed(&f.window(&new));
    check(&mut f, "a window that closes");
    f.roundtrip(&mut locker);
    assert_eq!(locker.state.keyboard_focus, expected);
}

#[test]
fn locking_ends_what_is_in_progress() {
    let names = [
        "move",
        "resize",
        "switcher",
        "gesture",
        "popup grab",
        "touch",
        "constraint",
    ];
    for name in names {
        let mut f = Fixture::new(&["1280x800"]);
        f.state.set_touch_available(true);
        let mut c = f.client();
        let below = window(&mut f, &mut c);
        let w = window(&mut f, &mut c);
        let sw = f.window(&w);
        let at = f.frame_location(&w).unwrap().to_f64();
        let time = InputTime::now();
        let mut held = None;
        let press = |f: &mut Fixture, x: f64, y: f64| {
            f.move_pointer(x, y);
            f.state.pointer_button(BTN_LEFT, ButtonState::Pressed, time);
            f.state.after_round();
        };
        match name {
            "move" => {
                press(&mut f, at.x + 60.0, at.y + 15.0);
                f.move_pointer(1279.0, 400.0);
                assert!(f.state.snap_preview.is_some());
            }
            "resize" => {
                press(&mut f, at.x - 3.0, at.y + 150.0);
                assert!(sw.data().resize.is_some());
            }
            "switcher" => {
                hold(&mut f, &[KEY_LEFTALT, KEY_TAB]);
                assert!(f.state.switcher.is_some());
            }
            "gesture" => {
                f.state.swipe_begin(4, time);
                f.state.swipe_update((-400.0, 0.0).into(), time);
            }
            "popup grab" => {
                press(&mut f, at.x + 50.0, at.y + 100.0);
                f.roundtrip(&mut c);
                let menu = c.popup(&w, (20, 20), (200, 200));
                let seat = c.state.seat.clone().unwrap();
                menu.popup.grab(&seat, c.state.pointer_serial);
                f.roundtrip(&mut c);
                c.draw_popup(&menu, RED);
                f.roundtrip(&mut c);
                assert!(f.state.seat.get_keyboard().unwrap().is_grabbed());
            }
            "touch" => {
                // A finger on the close button, let go after the lock.
                let geo = f.state.space.element_geometry(&sw).unwrap();
                let close = (geo.loc.x as f64 + geo.size.w as f64 - 24.0, at.y + 15.0);
                f.touch_down(0, close);
                assert!(f.state.touch_pointer.is_some());
            }
            "constraint" => {
                f.move_pointer(at.x + 50.0, at.y + 100.0);
                let constraint = c.lock_pointer(&w.surface, Lifetime::Persistent);
                constraint.set_cursor_position_hint(5.0, 5.0);
                w.surface.commit();
                f.roundtrip(&mut c);
                assert_eq!(c.state.constraint, [ConstraintEvent::Locked]);
                held = Some(constraint);
            }
            _ => unreachable!(),
        }
        // A menu has the keyboard itself: back to its window.
        let focused = f.state.focused_window().or(Some(sw.clone()));

        let (mut locker, lock, _) = f.lock(GREEN);
        let pointer = f.state.seat.get_pointer().unwrap();
        assert!(!pointer.is_grabbed(), "{name}");
        assert!(!f.state.seat.get_keyboard().unwrap().is_grabbed(), "{name}");
        assert!(f.state.switcher.is_none(), "{name}");
        assert!(f.state.gesture.is_none(), "{name}");
        assert!(
            f.state.moving.is_none() && f.state.snap_preview.is_none(),
            "{name}"
        );
        assert!(f.state.grab_cursor.is_none(), "{name}");
        match name {
            "switcher" => release(&mut f, &[KEY_LEFTALT, KEY_TAB]),
            "gesture" => f.state.swipe_end(false, time),
            "touch" => f.touch_up(0),
            "constraint" => {
                f.roundtrip(&mut c);
                assert_eq!(c.state.constraint.last(), Some(&ConstraintEvent::Unlocked));
                let before = f.pointer_location();
                held.take().unwrap().destroy();
                f.roundtrip(&mut c);
                assert_eq!(f.pointer_location(), before, "its hint is not used");
                f.nudge_pointer(10.0, 0.0);
                assert_ne!(f.pointer_location(), before, "the pointer moves");
            }
            _ => f.state.pointer_button(BTN_LEFT, ButtonState::Released, time),
        }
        f.state.after_round();
        f.roundtrip(&mut c);
        if name == "popup grab" {
            assert_eq!(c.state.popups_done.len(), 1);
        }
        assert!(!c.events(&w).closed, "{name}");
        assert_eq!(f.state.current_desk, 0, "{name}");

        // Afterwards the keyboard and the pointer work.
        lock.unlock_and_destroy();
        f.roundtrip(&mut locker);
        assert_eq!(f.state.focused_window(), focused, "{name}");
        f.roundtrip(&mut c);
        c.state.keys.clear();
        f.tap(KEY_A);
        f.roundtrip(&mut c);
        assert_eq!(c.state.keys.len(), 2, "{name}");
        let sb = f.window(&below);
        let geo = f.state.space.element_geometry(&sb).unwrap();
        f.click(geo.loc.x as f64 + 10.0, geo.loc.y as f64 + 100.0);
        assert!(f.state.focused_window().is_some(), "{name}");
    }
}

#[test]
fn input_methods_and_virtual_keyboards_never_see_the_password() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut ime = f.client();
    let im = ime.input_method();
    f.roundtrip(&mut ime);
    let mut c = f.client();
    window(&mut f, &mut c);
    let ti = c.text_input();
    f.roundtrip(&mut c);
    ti.enable();
    ti.commit();
    f.roundtrip(&mut c);
    f.roundtrip(&mut ime);
    let _grab = im.grab_keyboard(&ime.qh, ());
    f.roundtrip(&mut ime);
    let vk = ime.virtual_keyboard();
    // Passed on by the input method, and never released.
    f.key(KEY_A, KeyState::Pressed);
    vk.key(0, KEY_A - 8, 1);
    f.roundtrip(&mut ime);
    f.roundtrip(&mut c);
    assert_eq!(c.state.keys, [(KEY_A - 8, true)]);
    f.key(KEY_A, KeyState::Released);
    // Another virtual keyboard holds Shift.
    let mut typist = f.client();
    f.roundtrip(&mut typist);
    let (fd, size) = typist.state.keymap.take().unwrap();
    typist.state.grab_keymap = Some((fd, size));
    let other = typist.virtual_keyboard();
    other.key(0, KEY_LEFTSHIFT - 8, 1);
    f.roundtrip(&mut typist);
    let modifiers = |f: &Fixture| f.state.seat.get_keyboard().unwrap().modifier_state();
    assert!(modifiers(&f).shift);

    let mut locker = f.locker();
    let lock_text = locker.text_input();
    let lock = locker.request_lock();
    f.roundtrip(&mut locker);
    locker.lock_surfaces(&mut f, &lock, GREEN);
    f.roundtrip(&mut ime);
    ime.state.grab_keys.clear();
    assert_eq!(ime.state.im.last(), Some(&ImEvent::Deactivate));
    assert_eq!(locker.state.enter_keys, [] as [u32; 0]);
    assert!(!modifiers(&f).shift);

    // No text input either, even when the lock program asks for it.
    lock_text.enable();
    lock_text.commit();
    f.roundtrip(&mut locker);
    f.roundtrip(&mut ime);
    assert_eq!(ime.state.im.last(), Some(&ImEvent::Deactivate));

    f.tap(KEY_A);
    // The input method takes the keyboard again.
    let _again = im.grab_keyboard(&ime.qh, ());
    f.roundtrip(&mut ime);
    f.tap(KEY_L);
    vk.key(0, KEY_F2 - 8, 1);
    vk.key(0, KEY_F2 - 8, 0);
    f.roundtrip(&mut ime);
    other.key(0, KEY_F4 - 8, 1);
    other.key(0, KEY_F4 - 8, 0);
    f.roundtrip(&mut typist);
    f.roundtrip(&mut locker);
    assert_eq!(ime.state.grab_keys, []);
    let expected = [KEY_A, KEY_L].map(|k| [(k - 8, true), (k - 8, false)]);
    assert_eq!(locker.state.keys, expected.concat());
}

#[test]
fn no_bindings_work_while_locked() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    let w = window(&mut f, &mut c);
    let sw = f.window(&w);
    let before = f.frame_location(&w);
    c.inhibit_shortcuts(&w.surface);
    f.roundtrip(&mut c);
    f.state.bindings = reika_comp::config::Bindings::parse(
        &[
            ("Meta", "desktop 2"),
            ("Alt+F4", "close"),
            ("Meta+Left", "snap left"),
        ]
        .into_iter()
        .chain([("Ctrl+Alt+BackSpace", "quit"), ("Ctrl+F2", "desktop 2")])
        .map(|(k, a)| (k.to_string(), a.to_string()))
        .collect(),
    );
    // A tap of Meta that the lock interrupts.
    f.key(KEY_LEFTMETA, KeyState::Pressed);
    let (mut locker, _lock, _) = f.lock(GREEN);
    f.key(KEY_LEFTMETA, KeyState::Released);

    chord(&mut f, &[KEY_LEFTALT, KEY_F4]);
    chord(&mut f, &[KEY_LEFTMETA, KEY_LEFT]);
    chord(&mut f, &[KEY_LEFTMETA]);
    chord(&mut f, &[KEY_LEFTCTRL, KEY_F2]);
    f.roundtrip(&mut c);
    assert!(!c.events(&w).closed);
    assert_eq!(f.state.current_desk, 0);
    assert_eq!(f.frame_location(&w), before);
    assert!(sw.data().snap.is_none());
    f.roundtrip(&mut locker);
    let sent = locker.state.keys.len();
    assert_eq!(sent, 14, "they go to the lock surface instead");

    // Quitting would stop the loop.
    chord(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_BACKSPACE]);
    f.roundtrip(&mut locker);
    assert_eq!(locker.state.keys.len(), sent + 6, "not a binding");
    // Switching virtual terminals is, always.
    locker.state.keys.clear();
    chord(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_F2]);
    f.roundtrip(&mut locker);
    assert!(!locker.state.keys.iter().any(|(k, _)| *k == KEY_F2 - 8));
    assert_eq!(locker.state.modifiers, 0);
}

#[test]
fn only_spawn_locked_runs_programs_while_locked() {
    let dir = tempfile::tempdir().unwrap();
    let ran = |name: &str| dir.path().join(name).exists();
    let touch = |action: &str, name: &str| format!("{action} touch '{}'", dir.path().join(name).display());
    let mut f = Fixture::new(&["640x480"]);
    f.state.bindings = reika_comp::config::Bindings::parse(
        &[
            ("F2", touch("spawn", "spawn")),
            ("F4", touch("spawn-locked", "locked")),
            ("Alt+F4", touch("spawn-locked", "alt")),
            ("Meta", touch("spawn-locked", "meta")),
        ]
        .into_iter()
        .map(|(k, a)| (k.to_string(), a))
        .collect(),
    );
    let (mut locker, lock, _) = f.lock(GREEN);
    f.roundtrip(&mut locker);
    locker.state.keys.clear();
    f.tap(KEY_F2);
    chord(&mut f, &[KEY_LEFTMETA]);
    f.roundtrip(&mut locker);
    assert_eq!(locker.state.keys.len(), 4, "for the lock program");
    locker.state.keys.clear();
    f.tap(KEY_F4);
    assert!(f.pump_until(Duration::from_secs(5), |_| ran("locked")));
    // Its modifiers do not stay down for the lock program.
    chord(&mut f, &[KEY_LEFTALT, KEY_F4]);
    assert!(f.pump_until(Duration::from_secs(5), |_| ran("alt")));
    f.roundtrip(&mut locker);
    assert!(!locker.state.keys.iter().any(|(k, _)| *k == KEY_F4 - 8));
    assert_eq!(locker.state.modifiers, 0);
    f.pump_until(Duration::from_millis(300), |_| false);
    assert!(!ran("spawn") && !ran("meta"));

    lock.unlock_and_destroy();
    f.roundtrip(&mut locker);
    fs::remove_file(dir.path().join("locked")).unwrap();
    f.tap(KEY_F2);
    f.tap(KEY_F4);
    chord(&mut f, &[KEY_LEFTMETA]);
    let all = || ran("spawn") && ran("locked") && ran("meta");
    assert!(f.pump_until(Duration::from_secs(5), |_| all()));
}

#[test]
fn the_default_media_keys_work_while_locked() {
    use reika_comp::config::{Action, Bindings, Mods};
    use smithay::input::keyboard::Keysym as K;
    let f = Fixture::new(&["640x480"]);
    assert_eq!(f.state.bindings, Bindings::parse(&Settings::builtin().bindings));
    // Evdev's codes, as keyboards send them, and what they run.
    let keys = [
        (115, K::XF86_AudioRaiseVolume, "wpctl set-volume"),
        (114, K::XF86_AudioLowerVolume, "wpctl set-volume"),
        (113, K::XF86_AudioMute, "wpctl set-mute @DEFAULT_AUDIO_SINK@"),
        (248, K::XF86_AudioMicMute, "wpctl set-mute @DEFAULT_AUDIO_SOURCE@"),
        (225, K::XF86_MonBrightnessUp, "brightnessctl set 5%+"),
        (224, K::XF86_MonBrightnessDown, "brightnessctl set 5%-"),
        (164, K::XF86_AudioPlay, "playerctl play-pause"),
        (201, K::XF86_AudioPause, "playerctl pause"),
        (163, K::XF86_AudioNext, "playerctl next"),
        (165, K::XF86_AudioPrev, "playerctl previous"),
        (166, K::XF86_AudioStop, "playerctl stop"),
    ];
    let keymap = smithay::input::keyboard::xkb::Keymap::new_from_names(
        &smithay::input::keyboard::xkb::Context::new(0),
        "",
        "",
        "us",
        "",
        None,
        0,
    )
    .unwrap();
    for (code, sym, command) in keys {
        assert_eq!(keymap.key_get_syms_by_level((code + 8u32).into(), 0, 0), [sym]);
        match f.state.bindings.get(Mods::default(), sym) {
            Some(Action::SpawnLocked(c)) => assert!(c.starts_with(command), "{c}"),
            other => panic!("{sym:?}: {other:?}"),
        }
    }
    let locked = Settings::builtin().bindings;
    let locked = locked.values().filter(|a| a.starts_with("spawn-locked"));
    assert_eq!(locked.count(), keys.len(), "nothing else does");
}

#[test]
fn programs_have_no_clipboard_while_locked() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    window(&mut f, &mut c);
    let offers = |c: &TestClient| c.state.clipboard.offered;
    c.data_device();
    f.roundtrip(&mut c);
    let seat = f.state.seat.clone();
    let offer = |f: &mut Fixture| {
        smithay::wayland::selection::data_device::set_data_device_selection(
            &f.state.display_handle,
            &seat,
            vec!["text/plain".into()],
            0,
        );
    };
    offer(&mut f);
    f.roundtrip(&mut c);
    let before = offers(&c);
    assert!(before > 0);
    // No lock surface: nothing gets the focus.
    let mut locker = f.locker();
    locker.data_device();
    let lock = locker.request_lock();
    f.roundtrip(&mut locker);
    f.roundtrip(&mut c);
    let locked = offers(&c);
    offer(&mut f);
    f.roundtrip(&mut c);
    assert_eq!(offers(&c), locked, "a new selection");
    locker.lock_surfaces(&mut f, &lock, GREEN);
    offer(&mut f);
    f.roundtrip(&mut locker);
    assert_eq!(offers(&locker), 0);
}

// The lock program's death, and others.

#[test]
fn a_dead_lock_program_leaves_the_session_locked() {
    for confirmed in [false, true] {
        let mut f = Fixture::new(&["1280x800"]);
        let mut c = f.client();
        let w = window(&mut f, &mut c);
        let locker = if confirmed {
            f.lock(GREEN).0
        } else {
            let mut locker = f.locker();
            locker.request_lock();
            f.roundtrip(&mut locker);
            locker
        };
        assert!(!f.state.lock_abandoned());

        // A second one is refused while it lives, and cannot unlock.
        let mut second = f.locker();
        let refused = second.request_lock();
        f.roundtrip(&mut second);
        assert_eq!(second.state.lock.events, ["finished"]);
        let output = second.state.outputs[0].clone();
        second.lock_surface(&refused, &output);
        f.roundtrip(&mut second);
        assert!(second.state.lock.configures[0].is_empty(), "never shown");
        refused.destroy();
        f.roundtrip(&mut second);
        assert!(f.state.is_locked());

        drop(locker);
        // Programs that other tests start hold its connection open for a
        // moment, between fork and exec.
        let start = Instant::now();
        while !f.state.lock_abandoned() && start.elapsed() < Duration::from_secs(2) {
            f.dispatch();
        }
        assert!(f.state.is_locked() && f.state.lock_abandoned());
        assert_eq!(focused_surface(&f), None);
        f.tap(KEY_A);
        f.click(640.0, 400.0);
        f.roundtrip(&mut c);
        assert!(c.state.keys.is_empty() && c.state.pointer_focus.is_none());
        assert!(!c.last_configure(&w).has(Xdg::Activated));

        // The red edge, and nothing else.
        f.render();
        let danger = theme_rgb(&f, "danger");
        let background = theme_rgb(&f, "surface-000");
        let shot = f
            .state
            .backend
            .headless()
            .unwrap()
            .snapshot("HEADLESS-1")
            .unwrap();
        let rgb = |x: usize, y: usize| [16, 8, 0].map(|s| (shot.pixel(x, y) >> s & 0xff) as i32);
        for (x, y) in [(600, 1), (600, 798), (1, 200), (1278, 200), (3, 3)] {
            assert_eq!(rgb(x, y), danger, "{x}, {y}");
        }
        for (x, y) in [(600, 5), (5, 200), (500, 300)] {
            assert_eq!(rgb(x, y), background, "{x}, {y}");
        }

        // Another takes over and unlocks.
        let lock = second.request_lock();
        f.roundtrip(&mut second);
        assert!(!f.state.lock_abandoned());
        second.lock_surfaces(&mut f, &lock, GREEN);
        f.render();
        f.roundtrip(&mut second);
        assert_eq!(second.state.lock.events, ["finished", "locked"]);
        assert_only(&mut f, "HEADLESS-1", [0, 255, 0], "taken over");
        lock.unlock_and_destroy();
        f.roundtrip(&mut second);
        assert!(!f.state.is_locked());
        assert_eq!(f.state.focused_window(), Some(f.window(&w)));
    }
}

#[test]
fn a_lock_given_up_before_it_was_confirmed_stays_locked() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut locker = f.locker();
    let lock = locker.request_lock();
    f.roundtrip(&mut locker);
    lock.destroy();
    f.roundtrip(&mut locker);
    f.render();
    f.roundtrip(&mut locker);
    assert!(f.state.is_locked() && f.state.lock_abandoned());
    assert!(locker.state.lock.events.is_empty());
}

#[test]
fn a_dead_locker_is_started_again_at_most_three_times_a_minute() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("started");
    let options = Options {
        // Where its display would be: never the session this test runs in.
        locker: Some(format!("echo \"$WAYLAND_DISPLAY\" >> '{}'", file.display())),
        ..Default::default()
    };
    let mut f = Fixture::with_options(&["640x480"], options);
    let started = || fs::read_to_string(&file).unwrap_or_default();
    let (locker, ..) = f.lock(GREEN);
    f.pump_until(Duration::from_millis(300), |_| false);
    assert_eq!(started(), "", "not while it is alive");
    drop(locker);
    let start = Instant::now();
    assert!(f.pump_until(Duration::from_secs(2), |_| started().lines().count() == 1));
    f.pump_until(Duration::from_millis(500), |_| false);
    assert_eq!(started().lines().count(), 1, "it has time to take the lock");
    assert!(f.pump_until(Duration::from_secs(8), |_| started().lines().count() == 3));
    assert!(start.elapsed() >= Duration::from_secs(4));
    f.pump_until(Duration::from_millis(2500), |_| false);
    assert_eq!(started(), "/nonexistent/wayland\n".repeat(3));
}

#[test]
fn the_lock_binding_runs_the_locker() {
    let builtin = Settings::builtin().session.locker;
    assert!(builtin.contains("/usr/lib/reika-shell/reika-lock") && builtin.contains("swaylock -f"));
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("started");
    let options = Options {
        locker: Some(format!("touch '{}'", file.display())),
        ..Default::default()
    };
    let mut f = Fixture::with_options(&["640x480"], options);
    chord(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_L]);
    assert!(f.pump_until(Duration::from_secs(5), |_| file.exists()));
}

// Outputs, and unlocking.

#[test]
fn outputs_come_go_and_change_while_locked() {
    let mut f = Fixture::new(&["1280x800", "1280x800"]);
    let mut c = f.client();
    let w = window(&mut f, &mut c);
    let sw = f.window(&w);
    f.state.place(&sw, (1400, 100).into());
    let mut locker = f.locker();
    let lock = locker.request_lock();
    f.roundtrip(&mut locker);
    let output = locker.state.outputs[1].clone();
    let background = theme_rgb(&f, "surface-000");
    assert_only(&mut f, "HEADLESS-1", background, "no surface");
    let surface = locker.lock_surface(&lock, &output);
    f.roundtrip(&mut locker);
    locker.draw_lock_surface(&surface, GREEN);
    f.roundtrip(&mut locker);
    f.roundtrip(&mut locker);
    assert_only(&mut f, "HEADLESS-1", background, "a surface elsewhere");
    assert_only(&mut f, "HEADLESS-2", [0, 255, 0], "its surface");
    // The pointer is on the first output, which has none.
    assert_eq!(focused_surface(&f), surface.id());

    // A new output's surface takes the keyboard when the pointer is there.
    let first = locker.state.outputs[0].clone();
    let new = locker.lock_surface(&lock, &first);
    f.roundtrip(&mut locker);
    locker.draw_lock_surface(&new, RED);
    f.roundtrip(&mut locker);
    assert_eq!(focused_surface(&f), new.id());
    f.move_pointer(1500.0, 300.0);
    assert_eq!(focused_surface(&f), surface.id());

    let outputs = f.state.outputs();
    let scale = smithay::output::Scale::Fractional(1.6);
    outputs[1].change_current_state(None, None, Some(scale), None);
    f.roundtrip(&mut locker);
    f.roundtrip(&mut locker);
    let sizes: Vec<_> = locker.state.lock.configures[surface.index]
        .iter()
        .map(|c| c.1)
        .collect();
    assert_eq!(sizes, [(1280, 800), (800, 500)], "once each");

    headless::remove_output(&mut f.state, "HEADLESS-2");
    f.state.after_round();
    f.roundtrip(&mut locker);
    assert_eq!(focused_surface(&f), new.id());
    assert_only(&mut f, "HEADLESS-1", [255, 0, 0], "the one left");
    f.roundtrip(&mut locker);
    assert_eq!(locker.state.lock.events, ["locked"]);
}

#[test]
fn a_destroyed_lock_surface_is_not_shown() {
    let mut f = Fixture::new(&["1280x800"]);
    let (mut locker, _lock, surfaces) = f.lock(GREEN);
    surfaces[0].role.destroy();
    f.roundtrip(&mut locker);
    let background = theme_rgb(&f, "surface-000");
    assert_only(&mut f, "HEADLESS-1", background, "its role is gone");
    assert_eq!(focused_surface(&f), None);
}

#[test]
fn unlocking_brings_everything_back() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    let a = window(&mut f, &mut c);
    let b = window(&mut f, &mut c);
    let (wa, wb) = (f.window(&a), f.window(&b));
    f.state
        .focus_window(Some(&wa), smithay::utils::SERIAL_COUNTER.next_serial());
    f.roundtrip(&mut c);
    let stacking = f.windows();
    f.render();
    let before = f
        .state
        .backend
        .headless()
        .unwrap()
        .snapshot("HEADLESS-1")
        .unwrap();
    let frame = c.frame(&a.surface);
    a.surface.commit();
    f.roundtrip(&mut c);

    let (mut locker, lock, _) = f.lock(GREEN);
    f.render();
    f.roundtrip(&mut c);
    assert_eq!(
        frame.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "no frames behind the lock"
    );
    assert!(!c.last_configure(&a).has(Xdg::Activated));
    // A window opened meanwhile is next in Alt+Tab.
    let late = window(&mut f, &mut c);
    let wl = f.window(&late);
    assert_eq!(f.state.focus_order, [wa.clone(), wl.clone(), wb]);
    f.state.window_destroyed(&wl);

    lock.unlock_and_destroy();
    f.roundtrip(&mut locker);
    f.roundtrip(&mut c);
    assert_eq!(f.state.focused_window(), Some(wa));
    assert_eq!(f.windows(), stacking);
    assert!(c.last_configure(&a).has(Xdg::Activated));
    assert_eq!(c.state.keyboard_focus, Some(a.surface.id().protocol_id()));
    c.ack_and_draw(&a, Some((400, 300)), RED);
    f.roundtrip(&mut c);
    f.render();
    f.roundtrip(&mut c);
    assert_ne!(frame.load(std::sync::atomic::Ordering::SeqCst), 0);
    let after = f
        .state
        .backend
        .headless()
        .unwrap()
        .snapshot("HEADLESS-1")
        .unwrap();
    assert!(before.pixels == after.pixels, "the same picture");
}
