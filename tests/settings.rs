// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 1 M3: settings files, hot reload, and key bindings.

mod common;

use std::{path::PathBuf, time::Duration};

use common::*;
use reika_comp::{
    Options,
    reika_config::{Layers, write_atomic},
};
use smithay::backend::input::KeyState;

const WAIT: Duration = Duration::from_secs(5);
const BLUE: u32 = 0xff33_6699;

/// Evdev codes plus 8 (xkb keycodes).
const KEY_LEFTCTRL: u32 = 29 + 8;
const KEY_LEFTMETA: u32 = 125 + 8;
const KEY_Q: u32 = 16 + 8;
const KEY_A: u32 = 30 + 8;
const KEY_F4: u32 = 62 + 8;
const KEY_GRAVE: u32 = 41 + 8;

/// A fixture reading its settings from a user file in a temporary directory.
fn fixture(initial: Option<&str>) -> (Fixture, tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("comp/config.toml");
    if let Some(text) = initial {
        write_atomic(&path, text).unwrap();
    }
    let f = Fixture::with_options(
        &["1280x800"],
        Options {
            config: Some(Layers {
                paths: vec![path.clone()],
            }),
            ..Default::default()
        },
    );
    (f, dir, path)
}

fn mapped(f: &mut Fixture, c: &mut TestClient, app_id: &str) -> TestWindow {
    let w = c.toplevel(true);
    w.toplevel.set_app_id(app_id.into());
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    w
}

fn tap(f: &mut Fixture, code: u32) {
    f.key(code, KeyState::Pressed);
    f.key(code, KeyState::Released);
}

/// `keys` pressed with `modifier` held.
fn chord(f: &mut Fixture, modifier: u32, key: u32) {
    f.key(modifier, KeyState::Pressed);
    tap(f, key);
    f.key(modifier, KeyState::Released);
}

/// Runs the event loop for a while (the reload has nothing to wait for).
fn settle(f: &mut Fixture) {
    f.pump_until(Duration::from_millis(300), |_| false);
}

fn rgb(color: reika_comp::theme::Color) -> [i32; 3] {
    let c = |v: f32| (v * 255.0).round() as i32;
    [c(color.r), c(color.g), c(color.b)]
}

fn pixel(f: &mut Fixture, x: i32, y: i32) -> [i32; 3] {
    f.render();
    let p = f
        .state
        .backend
        .headless()
        .unwrap()
        .snapshot("HEADLESS-1")
        .unwrap()
        .pixel(x as usize, y as usize);
    [(p >> 16 & 0xff) as i32, (p >> 8 & 0xff) as i32, (p & 0xff) as i32]
}

/// Asked to be maximized (the client has not acknowledged it yet).
fn maximized(window: &reika_comp::shell::ReikaWindow) -> bool {
    window.pending_has(
        smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Maximized,
    )
}

fn close_to(a: [i32; 3], b: [i32; 3]) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 2)
}

#[test]
fn saving_the_file_switches_the_theme_without_a_restart() {
    let (mut f, _dir, path) = fixture(None);
    let mut c = f.client();
    let w = mapped(&mut f, &mut c, "a");
    let loc = f.frame_location(&w).unwrap();
    assert_eq!(f.state.theme.id, "night");
    let title = (loc.x + 60, loc.y + 15);
    let night = rgb(f.state.theme.color("surface-300"));
    assert!(close_to(pixel(&mut f, title.0, title.1), night));

    write_atomic(&path, "[appearance]\ntheme = \"smog\"\n").unwrap();
    assert!(f.pump_until(WAIT, |s| s.theme.id == "smog"), "reloaded");
    let smog = rgb(f.state.theme.color("surface-300"));
    assert_ne!(night, smog);
    assert!(
        close_to(pixel(&mut f, title.0, title.1), smog),
        "the frame is redrawn"
    );
    assert_eq!(f.frame_location(&w), Some(loc), "the window stays where it was");
}

#[test]
fn a_file_with_a_mistake_keeps_the_settings_in_effect() {
    let (mut f, _dir, path) = fixture(Some("[appearance]\ntheme = \"smog\"\n"));
    assert_eq!(f.state.theme.id, "smog", "read at start");

    write_atomic(&path, "[appearance]\ntheme = \"night\"\n[bindings\n").unwrap();
    settle(&mut f);
    assert_eq!(f.state.theme.id, "smog", "a syntax error changes nothing");
    write_atomic(&path, "[appearance]\ntheme = 7\n").unwrap();
    settle(&mut f);
    assert_eq!(f.state.theme.id, "smog", "neither does a type error");

    // The watch survives the errors.
    write_atomic(&path, "[appearance]\ntheme = \"night\"\n").unwrap();
    assert!(f.pump_until(WAIT, |s| s.theme.id == "night"));
}

#[test]
fn bindings_come_from_the_settings() {
    let (mut f, _dir, _path) = fixture(Some(
        "[bindings]\n\"Ctrl+q\" = \"close\"\n\"Alt+F4\" = \"none\"\n",
    ));
    let mut c = f.client();
    let w = mapped(&mut f, &mut c, "a");

    // Alt+F4 is unbound: the program gets F4, and nothing closes.
    chord(&mut f, KEY_LEFTALT, KEY_F4);
    f.roundtrip(&mut c);
    assert!(c.state.keys.contains(&(KEY_F4 - 8, true)));
    assert!(c.state.keys.contains(&(KEY_F4 - 8, false)));
    assert!(!c.state.windows[w.index].closed);

    chord(&mut f, KEY_LEFTCTRL, KEY_Q);
    f.roundtrip(&mut c);
    assert!(c.state.windows[w.index].closed, "Ctrl+Q closes");
    assert!(
        !c.state.keys.iter().any(|k| k.0 == KEY_Q - 8),
        "a bound key reaches the program neither pressed nor released"
    );
}

#[test]
fn bound_keys_never_reach_the_program() {
    let (mut f, _dir, _path) = fixture(None);
    let mut c = f.client();
    let a = mapped(&mut f, &mut c, "a");
    mapped(&mut f, &mut c, "b");
    chord(&mut f, KEY_LEFTALT, KEY_TAB);
    f.roundtrip(&mut c);
    assert_eq!(f.state.focused_window(), Some(f.window(&a)), "Alt+Tab switched");
    assert!(
        !c.state.keys.iter().any(|k| k.0 == KEY_TAB - 8),
        "{:?}",
        c.state.keys
    );
}

#[test]
fn bindings_follow_the_key_on_the_layout() {
    let (mut f, _dir, path) = fixture(Some("[bindings]\n\"Ctrl+q\" = \"maximize\"\n"));
    let mut c = f.client();
    let w = mapped(&mut f, &mut c, "a");
    let window = f.window(&w);

    // US layout: the key is A, not Q.
    chord(&mut f, KEY_LEFTCTRL, KEY_A);
    assert!(!maximized(&window));

    // AZERTY puts Q there. The new keymap reaches the program too.
    let keymaps = c.state.keymaps;
    write_atomic(
        &path,
        "[keyboard]\nlayout = \"fr\"\n[bindings]\n\"Ctrl+q\" = \"maximize\"\n",
    )
    .unwrap();
    assert!(f.pump_until(WAIT, |s| s.settings.keyboard.layout == "fr"));
    f.roundtrip(&mut c);
    assert!(c.state.keymaps > keymaps, "keymap sent");
    chord(&mut f, KEY_LEFTCTRL, KEY_A);
    assert!(maximized(&window));
}

#[test]
fn a_meta_tap_runs_its_binding() {
    let (mut f, _dir, _path) = fixture(Some("[bindings]\n\"Meta\" = \"maximize\"\n"));
    let mut c = f.client();
    let w = mapped(&mut f, &mut c, "a");
    let window = f.window(&w);

    tap(&mut f, KEY_LEFTMETA);
    assert!(maximized(&window), "a tap");
    // Meta with another key, or with a click, is not a tap.
    chord(&mut f, KEY_LEFTMETA, KEY_A);
    assert!(maximized(&window));
    f.key(KEY_LEFTMETA, KeyState::Pressed);
    f.click(5.0, 5.0);
    f.key(KEY_LEFTMETA, KeyState::Released);
    assert!(maximized(&window));
}

#[test]
fn the_switcher_ends_when_its_own_modifiers_are_released() {
    let (mut f, _dir, _path) = fixture(Some("[bindings]\n\"Meta+Tab\" = \"switch-next\"\n"));
    let mut c = f.client();
    let a = mapped(&mut f, &mut c, "a");
    let b = mapped(&mut f, &mut c, "b");
    let (a, b) = (f.window(&a), f.window(&b));
    assert_eq!(f.state.focus_order[0], b);

    f.key(KEY_LEFTMETA, KeyState::Pressed);
    tap(&mut f, KEY_TAB);
    assert!(f.state.switcher.is_some(), "still switching while Meta is held");
    assert_eq!(f.state.focus_order[0], b, "order kept during the switch");
    f.key(KEY_LEFTMETA, KeyState::Released);
    assert!(f.state.switcher.is_none());
    assert_eq!(f.state.focus_order[0], a, "committed on release");
}

#[test]
fn switching_within_the_app_skips_other_apps() {
    let (mut f, _dir, _path) = fixture(None);
    let mut c = f.client();
    let one = mapped(&mut f, &mut c, "one");
    mapped(&mut f, &mut c, "two");
    mapped(&mut f, &mut c, "one");
    chord(&mut f, KEY_LEFTALT, KEY_GRAVE);
    assert_eq!(f.state.focused_window(), Some(f.window(&one)));
    assert_eq!(f.state.focus_order[0], f.window(&one));
}

/// Night light by its settings and by hand; how it follows the sun and the
/// clock is tested beside it.
#[test]
fn night_light_by_settings_and_by_hand() {
    use reika_comp::night_light::{Curve, Schedule};
    let mut f = Fixture::new(&["800x600"]);
    let shows = |f: &mut Fixture, curve: Curve| {
        f.pump_until(Duration::from_secs(8), |s| s.night_light.curve() == curve)
    };
    assert_eq!(f.state.night_light.curve(), Curve::NEUTRAL, "off by default");

    let mut settings = f.state.settings.clone();
    settings.night_light.enabled = true;
    settings.night_light.schedule = Schedule::Always;
    f.state.apply_settings(settings.clone());
    assert_ne!(f.state.night_light.curve(), Curve::of(4000.0), "it fades");
    assert!(shows(&mut f, Curve::of(4000.0)));
    settings.night_light.temperature = 3000;
    f.state.apply_settings(settings.clone());
    assert!(shows(&mut f, Curve::of(3000.0)));

    // Off by hand, and on again.
    f.state.toggle_night_light();
    assert!(shows(&mut f, Curve::NEUTRAL));
    f.state.toggle_night_light();
    assert!(shows(&mut f, Curve::of(3000.0)));

    settings.night_light.enabled = false;
    f.state.apply_settings(settings.clone());
    assert!(shows(&mut f, Curve::NEUTRAL));
    // By hand it also comes on without the schedule.
    f.state.toggle_night_light();
    assert!(shows(&mut f, Curve::of(3000.0)));
    // A new temperature leaves that as it is.
    settings.night_light.temperature = 4000;
    f.state.apply_settings(settings);
    assert!(shows(&mut f, Curve::of(4000.0)));
}

/// Switched on in the daytime, night light shows for a few seconds.
#[test]
fn night_light_shows_when_switched_on() {
    use reika_comp::night_light::{Curve, Schedule, clock};
    let mut f = Fixture::new(&["800x600"]);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    // An hour that is ten hours from now.
    let hour = clock::local_seconds(now) as u32 / 3600 + 10;
    let time = |hour: u32| format!("{}:00", hour % 24).try_into().unwrap();
    let mut settings = f.state.settings.clone();
    settings.night_light.enabled = true;
    settings.night_light.schedule = Schedule::Times;
    (settings.night_light.from, settings.night_light.to) = (time(hour), time(hour + 1));
    f.state.apply_settings(settings);
    for curve in [Curve::of(4000.0), Curve::NEUTRAL] {
        assert!(f.pump_until(Duration::from_secs(8), |s| s.night_light.curve() == curve));
    }
}
