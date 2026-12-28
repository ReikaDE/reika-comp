// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 1 M3: snapping, gaps, Meta+arrows, window rules, and animations.

mod common;

use std::time::Duration;

use common::*;
use reika_comp::{
    Options,
    reika_config::{Layers, write_atomic},
    shell::{ReikaWindow, Snap, Zone},
};
use smithay::{
    backend::input::{ButtonState, InputTime, KeyState},
    utils::Rectangle,
};
use wayland_protocols::xdg::shell::client::xdg_toplevel::State;

const BLUE: u32 = 0xff33_6699;
const KEY_LEFTMETA: u32 = 125 + 8;
const KEY_UP: u32 = 103 + 8;
const KEY_LEFT: u32 = 105 + 8;
const KEY_DOWN: u32 = 108 + 8;
const KEY_LEFTCTRL: u32 = 29 + 8;
const KEY_RIGHT: u32 = 106 + 8;
/// Title bar height plus the outline above and below the client.
const FRAME_H: i32 = 30 + 2;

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

/// Acknowledges the latest configure and draws at its size (or 400 × 300).
fn follow(f: &mut Fixture, c: &mut TestClient, w: &TestWindow) {
    let size = c.last_configure(w).size;
    let size = if size.0 > 0 { size } else { (400, 300) };
    c.ack_and_draw(w, Some(size), BLUE);
    f.roundtrip(c);
}

fn keys(f: &mut Fixture, keys: &[u32]) {
    for &k in keys {
        f.key(k, KeyState::Pressed);
    }
    for &k in keys.iter().rev() {
        f.key(k, KeyState::Released);
    }
}

fn frame(f: &Fixture, w: &ReikaWindow) -> Rectangle<i32, smithay::utils::Logical> {
    f.state.space.element_geometry(w).unwrap()
}

fn press(f: &mut Fixture) {
    f.state
        .pointer_button(BTN_LEFT, ButtonState::Pressed, InputTime::now());
    f.state.after_round();
}

fn release(f: &mut Fixture) {
    f.state
        .pointer_button(BTN_LEFT, ButtonState::Released, InputTime::now());
    f.state.after_round();
}

/// Drags a window by its title bar to a point.
fn drag_title(f: &mut Fixture, w: &ReikaWindow, to: (f64, f64)) {
    let at = frame(f, w).loc;
    f.move_pointer(at.x as f64 + 60.0, at.y as f64 + 15.0);
    press(f);
    f.move_pointer(at.x as f64 + 80.0, at.y as f64 + 40.0);
    f.move_pointer(to.0, to.1);
}

fn with_settings(text: &str) -> (Fixture, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("comp/config.toml");
    write_atomic(&path, text).unwrap();
    let f = Fixture::with_options(
        &["1920x1080"],
        Options {
            config: Some(Layers { paths: vec![path] }),
            ..Default::default()
        },
    );
    (f, dir)
}

#[test]
fn meta_arrows_snap_maximize_and_restore() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = mapped(&mut f, &mut c, "a");
    let window = f.window(&w);
    let floating = frame(&f, &window);

    // Meta+Left: the left half, 8 px from the edges and from the other half.
    keys(&mut f, &[KEY_LEFTMETA, KEY_LEFT]);
    f.roundtrip(&mut c);
    let conf = c.last_configure(&w);
    assert_eq!(conf.size, (948 - 2, 1064 - FRAME_H));
    for s in [State::TiledLeft, State::TiledTop, State::TiledBottom] {
        assert!(conf.has(s), "{s:?}");
    }
    assert!(!conf.has(State::TiledRight));
    follow(&mut f, &mut c, &w);
    assert_eq!(
        frame(&f, &window),
        Rectangle::new((8, 8).into(), (948, 1064).into())
    );
    assert_eq!(window.data().snap, Some(Snap::Left));

    // Meta+Up maximizes (no gaps), Meta+Down goes back to the floating geometry.
    keys(&mut f, &[KEY_LEFTMETA, KEY_UP]);
    f.roundtrip(&mut c);
    follow(&mut f, &mut c, &w);
    assert_eq!(frame(&f, &window), Rectangle::from_size((1920, 1080).into()));
    assert!(!c.last_configure(&w).has(State::TiledLeft));
    keys(&mut f, &[KEY_LEFTMETA, KEY_DOWN]);
    f.roundtrip(&mut c);
    follow(&mut f, &mut c, &w);
    assert_eq!(frame(&f, &window), floating, "the geometry from before the snap");

    // From a tile, Meta+Down restores too.
    keys(&mut f, &[KEY_LEFTMETA, KEY_LEFT]);
    f.roundtrip(&mut c);
    follow(&mut f, &mut c, &w);
    keys(&mut f, &[KEY_LEFTMETA, KEY_DOWN]);
    f.roundtrip(&mut c);
    let conf = c.last_configure(&w);
    assert_eq!(conf.size, (400, 300));
    assert!(!conf.has(State::TiledLeft) && !conf.has(State::TiledTop));
    follow(&mut f, &mut c, &w);
    assert_eq!(frame(&f, &window), floating);
    assert_eq!(window.data().snap, None);
}

#[test]
fn dragging_to_edges_and_corners_snaps_with_a_preview() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = mapped(&mut f, &mut c, "a");
    let window = f.window(&w);

    drag_title(&mut f, &window, (0.0, 500.0));
    assert!(matches!(f.state.snap_preview, Some((_, Zone::Snap(Snap::Left)))));
    // The preview: a cyan edge and a cyan-haze inside, where it is not covered.
    f.render();
    let shot = f
        .state
        .backend
        .headless()
        .unwrap()
        .snapshot("HEADLESS-1")
        .unwrap();
    let theme = &f.state.theme;
    let edge = rgb(theme.color("cyan"));
    assert!(
        close(shot.pixel(8, 1000), edge, 4),
        "edge {:08x}",
        shot.pixel(8, 1000)
    );
    let ground = theme.color("surface-000");
    let haze = theme.color("cyan-haze");
    let inside = mix(haze, ground);
    assert!(
        close(shot.pixel(400, 1000), inside, 4),
        "inside {:08x}",
        shot.pixel(400, 1000)
    );
    release(&mut f);
    f.roundtrip(&mut c);
    follow(&mut f, &mut c, &w);
    assert_eq!(window.data().snap, Some(Snap::Left));
    assert!(f.state.snap_preview.is_none());

    // Dragging it out restores the size under the pointer.
    drag_title(&mut f, &window, (900.0, 600.0));
    f.roundtrip(&mut c);
    assert_eq!(c.last_configure(&w).size, (400, 300));
    assert!(f.state.snap_preview.is_none(), "away from the edges");
    release(&mut f);
    follow(&mut f, &mut c, &w);
    let restored = frame(&f, &window);
    assert_eq!(restored.size, (402, 300 + FRAME_H).into());
    assert!(
        restored.contains((900, 600)) && 600 - restored.loc.y < FRAME_H,
        "the title bar under the pointer: {restored:?}"
    );

    // A corner: a quarter.
    drag_title(&mut f, &window, (1919.0, 1079.0));
    assert!(matches!(
        f.state.snap_preview,
        Some((_, Zone::Snap(Snap::BottomRight)))
    ));
    release(&mut f);
    f.roundtrip(&mut c);
    assert_eq!(c.last_configure(&w).size, (948 - 2, 528 - FRAME_H));
    follow(&mut f, &mut c, &w);
    assert_eq!(frame(&f, &window).loc, (8 + 948 + 8, 8 + 528 + 8).into());

    // The top edge: maximized.
    drag_title(&mut f, &window, (900.0, 0.0));
    assert!(matches!(f.state.snap_preview, Some((_, Zone::Maximize))));
    release(&mut f);
    f.roundtrip(&mut c);
    assert!(c.last_configure(&w).has(State::Maximized));
}

#[test]
fn edges_between_screens_do_not_snap() {
    let mut f = Fixture::new(&["1920x1080", "1280x720"]);
    assert!(
        f.state.zone_at((1919.5, 500.0).into()).is_none(),
        "the next screen is there"
    );
    assert!(matches!(
        f.state.zone_at((0.0, 500.0).into()),
        Some((_, Zone::Snap(Snap::Left)))
    ));
    assert!(matches!(
        f.state.zone_at((3199.0, 300.0).into()),
        Some((_, Zone::Snap(Snap::Right)))
    ));
    let _ = &mut f;
}

#[test]
fn resizing_a_snapped_window_leaves_its_tile() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = mapped(&mut f, &mut c, "a");
    let window = f.window(&w);
    keys(&mut f, &[KEY_LEFTMETA, KEY_LEFT]);
    f.roundtrip(&mut c);
    follow(&mut f, &mut c, &w);
    let r = frame(&f, &window);
    f.move_pointer((r.loc.x + r.size.w + 2) as f64, (r.loc.y + r.size.h + 2) as f64);
    press(&mut f);
    f.move_pointer(
        (r.loc.x + r.size.w - 100) as f64,
        (r.loc.y + r.size.h - 100) as f64,
    );
    release(&mut f);
    f.roundtrip(&mut c);
    assert_eq!(window.data().snap, None);
    assert!(!c.last_configure(&w).has(State::TiledLeft));
}

#[test]
fn gaps_come_from_the_settings() {
    let (mut f, _dir) = with_settings("[windows]\ngaps = 0\n");
    let mut c = f.client();
    let w = mapped(&mut f, &mut c, "a");
    keys(&mut f, &[KEY_LEFTMETA, KEY_LEFT]);
    f.roundtrip(&mut c);
    follow(&mut f, &mut c, &w);
    assert_eq!(frame(&f, &f.window(&w)), Rectangle::from_size((960, 1080).into()));
}

#[test]
fn a_window_snaps_to_any_part_of_the_screen() {
    let (mut f, _dir) = with_settings(
        r#"
[bindings]
"Meta+Right" = "snap 1/3 0 1/3 1"
"Meta+Up" = "snap 0.6 0.5 0.4 0.5"

[[rules]]
app-id = "third"
snap = "2/3 0 1/3 1"
"#,
    );
    let mut c = f.client();
    let w = mapped(&mut f, &mut c, "a");
    let window = f.window(&w);
    let floating = frame(&f, &window);

    // The middle third: neighbors on both sides.
    keys(&mut f, &[KEY_LEFTMETA, KEY_RIGHT]);
    f.roundtrip(&mut c);
    let conf = c.last_configure(&w);
    assert!(conf.has(State::TiledTop) && conf.has(State::TiledBottom));
    assert!(!conf.has(State::TiledLeft) && !conf.has(State::TiledRight));
    follow(&mut f, &mut c, &w);
    let middle = frame(&f, &window);
    assert_eq!(middle, Rectangle::new((645, 8).into(), (629, 1064).into()));

    // A rule puts another one beside it, one gap away.
    let third = mapped(&mut f, &mut c, "third");
    follow(&mut f, &mut c, &third);
    let right = frame(&f, &f.window(&third));
    assert_eq!(right.loc.x, middle.loc.x + middle.size.w + 8);
    assert_eq!(right.loc.x + right.size.w, 1920 - 8);

    // From tile to tile, then back to where it was before the first.
    f.state
        .focus_window(Some(&window), smithay::utils::SERIAL_COUNTER.next_serial());
    keys(&mut f, &[KEY_LEFTMETA, KEY_UP]);
    f.roundtrip(&mut c);
    assert!(!c.last_configure(&w).has(State::TiledTop));
    follow(&mut f, &mut c, &w);
    assert_eq!(
        frame(&f, &window),
        Rectangle::new((1155, 544).into(), (757, 528).into())
    );
    keys(&mut f, &[KEY_LEFTMETA, KEY_DOWN]);
    f.roundtrip(&mut c);
    assert!(!c.last_configure(&w).has(State::TiledRight));
    follow(&mut f, &mut c, &w);
    assert_eq!(frame(&f, &window), floating);
}

#[test]
fn a_part_of_the_screen_goes_along_to_another_one() {
    let mut f = Fixture::new(&["1920x1080", "1280x800"]);
    let mut c = f.client();
    let w = mapped(&mut f, &mut c, "a");
    let window = f.window(&w);
    let floating = frame(&f, &window);
    let first = f.state.space.outputs().next().unwrap().clone();
    f.state
        .snap_window(&window, "2/3 0 1/3 1".parse().unwrap(), Some(first));
    f.roundtrip(&mut c);
    follow(&mut f, &mut c, &w);
    assert_eq!(
        frame(&f, &window),
        Rectangle::new((1282, 8).into(), (630, 1064).into())
    );

    // The same third of the smaller screen.
    f.state.move_to_screen(&window, true);
    f.roundtrip(&mut c);
    follow(&mut f, &mut c, &w);
    let there = frame(&f, &window);
    assert_eq!(there, Rectangle::new((1920 + 856, 8).into(), (416, 784).into()));

    f.state.restore_window(&window);
    f.roundtrip(&mut c);
    follow(&mut f, &mut c, &w);
    assert_eq!(frame(&f, &window).size, floating.size);
}

#[test]
fn window_rules_place_size_and_send_windows() {
    let (mut f, _dir) = with_settings(
        r#"
[[rules]]
app-id = "calc*"
position = [100, 50]
size = [640, 480]

[[rules]]
app-id = "calc.second"
desktop = 3

[[rules]]
app-id = "editor"
snap = "right"

[[rules]]
app-id = "player"
maximize = true
"#,
    );
    let mut c = f.client();
    let other = mapped(&mut f, &mut c, "other");
    let calc = mapped(&mut f, &mut c, "calc");
    let window = f.window(&calc);
    assert_eq!(
        frame(&f, &window).loc,
        (100, 50).into(),
        "position from the usable area"
    );
    assert_eq!(c.last_configure(&calc).size, (640, 480));
    follow(&mut f, &mut c, &calc);
    assert_eq!(frame(&f, &window).size, (642, 480 + FRAME_H).into());

    // Matched by two rules: placed by the first, sent away by the second,
    // without taking the keyboard.
    let second = mapped(&mut f, &mut c, "calc.second");
    let second = f.window(&second);
    assert!(!f.state.space.elements().any(|w| w == &second));
    assert_eq!(f.state.window_desk(&second), 2);
    assert_eq!(f.state.focused_window(), Some(window.clone()));
    assert_eq!(f.state.focus_order[1], second, "next in Alt+Tab");

    let editor = mapped(&mut f, &mut c, "editor");
    assert_eq!(f.window(&editor).data().snap, Some(Snap::Right));
    let player = mapped(&mut f, &mut c, "player");
    assert!(c.last_configure(&player).has(State::Maximized));

    // No rule: centered as usual.
    let centered = frame(&f, &f.window(&other));
    assert_eq!(
        centered.loc,
        ((1920 - 402) / 2, (1080 - 300 - FRAME_H) / 2).into()
    );
}

#[test]
fn a_misspelled_rule_is_an_error_not_ignored() {
    let (f, _dir) = with_settings("[[rules]]\napp-id = \"x\"\ndesktp = 2\n");
    assert!(f.state.settings.rules.is_empty(), "the file was refused");
}

#[test]
fn moves_and_desktop_switches_animate() {
    let mut f = Fixture::with_options(
        &["1920x1080"],
        Options {
            animations: Some(true),
            ..Default::default()
        },
    );
    let mut c = f.client();
    let w = mapped(&mut f, &mut c, "a");
    let window = f.window(&w);
    assert!(window.data().anim.is_none(), "mapping does not slide in");

    keys(&mut f, &[KEY_LEFTMETA, KEY_LEFT]);
    let anim = window.data().anim.expect("the snap slides");
    assert!(anim.offset(std::time::Instant::now()).is_some());
    assert!(f.state.animating());
    std::thread::sleep(Duration::from_millis(160));
    assert!(!f.state.animating(), "140 ms");
    assert!(window.data().anim.is_none());

    // A desktop switch: the window left behind is still drawn as it slides out.
    f.roundtrip(&mut c);
    follow(&mut f, &mut c, &w);
    keys(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_RIGHT]);
    assert!(f.state.slide.is_some());
    f.render();
    let shot = f
        .state
        .backend
        .headless()
        .unwrap()
        .snapshot("HEADLESS-1")
        .unwrap();
    let blue = shot.pixel(500, 600) & 0x00ff_ffff;
    assert_eq!(blue, BLUE & 0x00ff_ffff, "drawn at the start of the slide");
    std::thread::sleep(Duration::from_millis(180));
    assert!(!f.state.animating(), "160 ms");
    assert!(f.state.slide.is_none());
}

fn rgb(color: reika_comp::theme::Color) -> u32 {
    let c = |v: f32| (v * 255.0).round() as u32;
    0xff00_0000 | c(color.r) << 16 | c(color.g) << 8 | c(color.b)
}

/// `top` with its alpha over an opaque `under`, as 8-bit sRGB.
fn mix(top: reika_comp::theme::Color, under: reika_comp::theme::Color) -> u32 {
    let a = top.a;
    let c = |t: f32, u: f32| ((t * a + u * (1.0 - a)) * 255.0).round() as u32;
    0xff00_0000 | c(top.r, under.r) << 16 | c(top.g, under.g) << 8 | c(top.b, under.b)
}

fn close(a: u32, b: u32, tolerance: i32) -> bool {
    (0..3).all(|i| {
        let s = 8 * i;
        (((a >> s) & 0xff) as i32 - ((b >> s) & 0xff) as i32).abs() <= tolerance
    })
}

/// Found in M4: fitting a snapped window again (a panel appearing, the gap
/// setting, the theme, an unplugged monitor) panicked on a borrow.
#[test]
fn snapped_windows_are_fitted_again_when_the_usable_area_changes() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = mapped(&mut f, &mut c, "a");
    keys(&mut f, &[KEY_LEFTMETA, KEY_LEFT]);
    f.roundtrip(&mut c);
    follow(&mut f, &mut c, &w);
    let output = f.state.space.outputs().next().unwrap().clone();
    f.state.usable_area_changed(&output);
    f.roundtrip(&mut c);
    assert_eq!(c.last_configure(&w).size, (948 - 2, 1064 - FRAME_H));
    assert_eq!(f.window(&w).data().snap, Some(Snap::Left));
}
