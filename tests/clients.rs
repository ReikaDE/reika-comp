// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 1 M2: layer shell, popups, cursors, and activation.

mod common;

use std::sync::atomic::Ordering;

use common::*;
use reika_comp::{
    Options,
    shell::{Hit, ReikaWindow},
};
use smithay::{
    backend::input::{ButtonState, InputTime},
    input::pointer::{CursorIcon, CursorImageStatus},
};
use wayland_client::Proxy;
use wayland_protocols::{
    wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape,
    xdg::shell::client::{xdg_positioner, xdg_toplevel::State},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
};

const BLUE: u32 = 0xff33_6699;
const GRAY: u32 = 0xff40_4040;

fn window(f: &mut Fixture, c: &mut TestClient, size: (i32, i32)) -> TestWindow {
    let w = c.toplevel(true);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some(size), BLUE);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some(size), BLUE);
    f.roundtrip(c);
    w
}

/// A window with a title, to find it by: `Fixture::window` matches surfaces
/// by protocol ID alone, which two clients share.
fn titled(f: &mut Fixture, c: &mut TestClient, title: &str) -> TestWindow {
    let w = c.toplevel(true);
    w.toplevel.set_title(title.into());
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    w
}

fn by_title(f: &Fixture, title: &str) -> ReikaWindow {
    f.state
        .all_windows()
        .into_iter()
        .find(|w| w.title() == title)
        .expect("a window")
}

fn top_panel(f: &mut Fixture, c: &mut TestClient, keyboard: KeyboardInteractivity) -> TestLayer {
    let panel = c.layer(
        Layer::Top,
        Anchor::Top | Anchor::Left | Anchor::Right,
        (0, 44),
        44,
        keyboard,
    );
    f.roundtrip(c);
    assert_eq!(
        c.state.layers[panel.index].size,
        (1920, 44),
        "stretched to the output width"
    );
    c.draw_layer(&panel, GRAY);
    f.roundtrip(c);
    panel
}

fn id(surface: &wayland_client::protocol::wl_surface::WlSurface) -> Option<u32> {
    Some(surface.id().protocol_id())
}

#[test]
fn exclusive_zone_shrinks_the_usable_area_and_maximized_windows_follow() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = window(&mut f, &mut c, (400, 300));
    w.toplevel.set_maximized();
    f.roundtrip(&mut c);
    c.ack_and_draw(&w, None, BLUE);
    f.roundtrip(&mut c);
    assert_eq!(f.frame_location(&w), Some((0, 0).into()));

    let panel = top_panel(&mut f, &mut c, KeyboardInteractivity::None);
    let output = f.state.space.outputs().next().unwrap().clone();
    let area = f.state.work_area(&output);
    assert_eq!((area.loc.y, area.size.h), (44, 1036));
    assert_eq!(
        f.state.space.output_geometry(&output).unwrap().loc.y,
        0,
        "output origin unchanged"
    );
    // The maximized window was re-fitted below the panel.
    assert_eq!(c.last_configure(&w).size, (1918, 1036 - 32));
    assert_eq!(f.frame_location(&w), Some((0, 44).into()));

    // New windows get bounds from the smaller area.
    let next = c.toplevel(true);
    f.roundtrip(&mut c);
    assert_eq!(c.last_configure(&next).bounds, Some((1918, 1036 - 32)));

    // The panel going away gives the space back.
    panel.layer_surface.destroy();
    panel.surface.destroy();
    f.roundtrip(&mut c);
    assert_eq!(c.last_configure(&w).size, (1918, 1048));
}

/// Lesson: Waybar drew one frame and stopped.
#[test]
fn panels_get_frame_callbacks() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let panel = top_panel(&mut f, &mut c, KeyboardInteractivity::None);
    for round in 1..=3 {
        let frames = c.frame(&panel.surface);
        f.roundtrip(&mut c);
        f.render();
        f.roundtrip(&mut c);
        assert_eq!(frames.load(Ordering::SeqCst), 1, "frame {round}");
    }
}

#[test]
fn panels_stack_above_windows_and_fullscreen_above_panels() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let _panel = top_panel(&mut f, &mut c, KeyboardInteractivity::None);
    let w = window(&mut f, &mut c, (400, 300));
    // Drag the window under the panel; the panel still gets the pointer there.
    let win = f.window(&w);
    f.state.space.map_element(win, (100, 10), false);
    assert!(matches!(
        f.state.hit((120.0, 20.0).into()),
        Some(Hit::Layer { .. })
    ));

    // A click on a panel that never takes the keyboard leaves window focus alone.
    f.click(120.0, 20.0);
    f.roundtrip(&mut c);
    assert!(c.last_configure(&w).has(State::Activated));
    assert_eq!(c.state.keyboard_focus, id(&w.surface));

    // A fullscreen window covers the panel.
    w.toplevel.set_fullscreen(None);
    f.roundtrip(&mut c);
    c.ack_and_draw(&w, None, BLUE);
    f.roundtrip(&mut c);
    assert!(matches!(
        f.state.hit((120.0, 20.0).into()),
        Some(Hit::Window { .. })
    ));
}

#[test]
fn on_demand_panels_take_the_keyboard_on_a_click() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let panel = top_panel(&mut f, &mut c, KeyboardInteractivity::OnDemand);
    let w = window(&mut f, &mut c, (400, 300));

    f.click(10.0, 20.0);
    f.roundtrip(&mut c);
    assert_eq!(c.state.keyboard_focus, id(&panel.surface));
    assert!(
        !c.last_configure(&w).has(State::Activated),
        "the window was told it is inactive"
    );

    let loc = f.frame_location(&w).unwrap();
    f.click(loc.x as f64 + 100.0, loc.y as f64 + 100.0);
    f.roundtrip(&mut c);
    assert_eq!(c.state.keyboard_focus, id(&w.surface));
    assert!(c.last_configure(&w).has(State::Activated));
}

#[test]
fn exclusive_layers_hold_the_keyboard() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = window(&mut f, &mut c, (400, 300));
    let launcher = c.layer(
        Layer::Overlay,
        Anchor::empty(),
        (600, 400),
        0,
        KeyboardInteractivity::Exclusive,
    );
    f.roundtrip(&mut c);
    c.draw_layer(&launcher, GRAY);
    f.roundtrip(&mut c);
    assert_eq!(c.state.keyboard_focus, id(&launcher.surface));

    // Clicking the window (outside the launcher) does not take the keyboard away.
    let loc = f.frame_location(&w).unwrap();
    f.click(loc.x as f64 + 5.0, loc.y as f64 + 300.0);
    f.roundtrip(&mut c);
    assert_eq!(c.state.keyboard_focus, id(&launcher.surface));

    // Once it closes, the window gets the keyboard back.
    launcher.layer_surface.destroy();
    launcher.surface.destroy();
    f.roundtrip(&mut c);
    assert_eq!(c.state.keyboard_focus, id(&w.surface));
    assert!(c.last_configure(&w).has(State::Activated));
}

/// A panel holds the keyboard while its menu is open, then gives it up:
/// the window that had it gets it back, or the one clicked meanwhile.
#[test]
fn layers_that_give_the_keyboard_up_give_it_back() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let one = window(&mut f, &mut c, (400, 300));
    let two = window(&mut f, &mut c, (400, 300));
    let panel = c.layer(
        Layer::Top,
        Anchor::Bottom | Anchor::Left | Anchor::Right,
        (0, 44),
        44,
        KeyboardInteractivity::None,
    );
    f.roundtrip(&mut c);
    c.draw_layer(&panel, GRAY);
    f.roundtrip(&mut c);
    assert_eq!(c.state.keyboard_focus, id(&two.surface));

    let hold = |c: &mut TestClient, f: &mut Fixture, on: KeyboardInteractivity| {
        panel.layer_surface.set_keyboard_interactivity(on);
        panel.surface.commit();
        f.roundtrip(c);
    };
    hold(&mut c, &mut f, KeyboardInteractivity::Exclusive);
    assert_eq!(c.state.keyboard_focus, id(&panel.surface));
    hold(&mut c, &mut f, KeyboardInteractivity::None);
    assert_eq!(c.state.keyboard_focus, id(&two.surface));
    assert!(c.last_configure(&two).has(State::Activated));

    // A click on the other window while the panel holds it: that one.
    hold(&mut c, &mut f, KeyboardInteractivity::Exclusive);
    let loc = f.frame_location(&one).unwrap();
    f.click(loc.x as f64 + 5.0, loc.y as f64 + 100.0);
    f.roundtrip(&mut c);
    assert_eq!(c.state.keyboard_focus, id(&panel.surface));
    hold(&mut c, &mut f, KeyboardInteractivity::None);
    assert_eq!(c.state.keyboard_focus, id(&one.surface));
    assert!(c.last_configure(&one).has(State::Activated));
}

/// S9: layer popups close on a press outside them, and when another client
/// gets the keyboard (Avalonia menus never grab).
#[test]
fn layer_popups_close_on_outside_presses() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut panel_client = f.client();
    let mut app = f.client();
    let panel = top_panel(&mut f, &mut panel_client, KeyboardInteractivity::None);
    let w = window(&mut f, &mut app, (400, 300));

    let popup = panel_client.layer_popup(&panel, (10, 44), (200, 150), false);
    f.roundtrip(&mut panel_client);
    panel_client.draw_popup(&popup, GRAY);
    f.roundtrip(&mut panel_client);

    // A press inside the popup keeps it.
    f.click(50.0, 100.0);
    f.roundtrip(&mut panel_client);
    assert!(panel_client.state.popups_done.is_empty());

    // A press on the window closes it.
    let loc = f.frame_location(&w).unwrap();
    f.click(loc.x as f64 + 100.0, loc.y as f64 + 100.0);
    f.roundtrip(&mut panel_client);
    assert_eq!(
        panel_client.state.popups_done,
        vec![popup.popup.id().protocol_id()]
    );
}

#[test]
fn layer_popups_stay_on_the_output() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let panel = c.layer(
        Layer::Top,
        Anchor::Bottom | Anchor::Left | Anchor::Right,
        (0, 44),
        44,
        KeyboardInteractivity::None,
    );
    f.roundtrip(&mut c);
    c.draw_layer(&panel, GRAY);
    f.roundtrip(&mut c);
    // Anchored at the panel's bottom edge and growing downward: off the screen
    // unless flipped up.
    let popup = c.layer_popup(&panel, (10, 44), (200, 150), true);
    f.roundtrip(&mut c);
    let (_, y, _, h) = c.state.popup_geometry.expect("popup configure");
    assert_eq!(h, 150);
    assert!(y + h <= 44, "flipped above the anchor: y = {y}");
    drop(popup);
}

/// A submenu of a panel's menu is a popup of a popup: it is kept on the
/// output too (it used to be placed only for popups of windows).
#[test]
fn popups_of_layer_popups_stay_on_the_output() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let panel = c.layer(
        Layer::Top,
        Anchor::Bottom | Anchor::Left | Anchor::Right,
        (0, 44),
        44,
        KeyboardInteractivity::None,
    );
    f.roundtrip(&mut c);
    c.draw_layer(&panel, GRAY);
    f.roundtrip(&mut c);
    // The menu, flipped above the panel: its bottom at the panel's top.
    let menu = c.layer_popup(&panel, (10, 0), (200, 300), true);
    f.roundtrip(&mut c);
    let (_, menu_y, _, _) = c.state.popup_geometry.take().expect("menu configure");
    c.draw_popup(&menu, GRAY);
    f.roundtrip(&mut c);
    // A submenu from the menu's last entry, growing down past the screen's
    // bottom (the panel's bottom is the screen's) unless slid up.
    let submenu = c.child_popup(&menu, (200, 280), (180, 200), true);
    f.roundtrip(&mut c);
    let (_, y, _, h) = c.state.popup_geometry.expect("submenu configure");
    assert_eq!(h, 200);
    // In the menu's coordinates; on screen the menu starts at 1036 + menu_y.
    let bottom = 1036 + menu_y + y + h;
    assert!(bottom <= 1080, "the submenu ends at {bottom}, below the screen");
    drop(submenu);
}

/// A popup that grows (a "Loading…" menu filled in place) asks to be placed
/// again: the compositor answers with `repositioned` and a configure at the
/// new place, still on the output.
#[test]
fn popups_that_grow_are_placed_again() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let panel = c.layer(
        Layer::Top,
        Anchor::Bottom | Anchor::Left | Anchor::Right,
        (0, 44),
        44,
        KeyboardInteractivity::None,
    );
    f.roundtrip(&mut c);
    c.draw_layer(&panel, GRAY);
    f.roundtrip(&mut c);
    let mut menu = c.layer_popup(&panel, (10, 0), (200, 60), true);
    f.roundtrip(&mut c);
    let (_, y, _, h) = c.state.popup_geometry.expect("menu configure");
    assert_eq!((y, h), (-60, 60));
    c.draw_popup(&menu, GRAY);
    f.roundtrip(&mut c);

    let positioner = c.state.wm_base().create_positioner(&c.qh, ());
    positioner.set_size(200, 400);
    positioner.set_anchor_rect(10, 0, 1, 1);
    positioner.set_anchor(xdg_positioner::Anchor::BottomLeft);
    positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
    positioner.set_constraint_adjustment(xdg_positioner::ConstraintAdjustment::FlipY);
    positioner.set_reactive();
    menu.popup.reposition(&positioner, 7);
    positioner.destroy();
    f.roundtrip(&mut c);
    assert_eq!(c.state.repositioned, [7]);
    let (_, y, _, h) = c.state.popup_geometry.expect("configure after reposition");
    assert_eq!((y, h), (-400, 400), "grown upward, above the panel");
    menu.size = (200, 400);
    c.draw_popup(&menu, GRAY);
    f.roundtrip(&mut c);
}

/// Writes an XCursor file with one solid image.
fn write_xcursor(path: &std::path::Path, size: u32, argb: u32, hot: (u32, u32)) {
    write_xcursor_sizes(path, &[size], argb, hot);
}

/// An XCursor file with one square image per size, all one color.
fn write_xcursor_sizes(path: &std::path::Path, sizes: &[u32], argb: u32, hot: (u32, u32)) {
    let mut out = Vec::new();
    let le = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    // File header: magic, header size, version, table entries.
    out.extend_from_slice(b"Xcur");
    le(&mut out, 16);
    le(&mut out, 0x1_0000);
    le(&mut out, sizes.len() as u32);
    // Table entries: image type, nominal size, position.
    let mut position = 16 + 12 * sizes.len() as u32;
    for &size in sizes {
        le(&mut out, 0xfffd_0002);
        le(&mut out, size);
        le(&mut out, position);
        position += 36 + size * size * 4;
    }
    for &size in sizes {
        // Image chunk: header size, type, size, version, width, height, hotspot, delay.
        for v in [36, 0xfffd_0002, size, 1, size, size, hot.0, hot.1, 0] {
            le(&mut out, v);
        }
        for _ in 0..size * size {
            le(&mut out, argb);
        }
    }
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, out).unwrap();
}

/// First console run: the cursor was blurry at a fractional scale. An image
/// close to the device size is drawn at its own pixel size, at whole pixels.
#[test]
fn cursor_images_are_drawn_at_their_own_pixel_size() {
    let dir = tempfile::tempdir().unwrap();
    write_xcursor_sizes(
        &dir.path().join("red/cursors/default"),
        &[24, 40],
        0xffff_0000,
        (0, 0),
    );
    let options = Options {
        cursor_theme: Some("red".into()),
        cursor_size: Some(24),
        cursor_path: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    // Scale 1.5: 36 device pixels wanted; the 40 px image is close enough.
    let mut f = Fixture::with_options(&["2880x1620*1.5"], options);
    f.move_pointer(500.3, 500.3);
    f.render();
    let shot = f
        .state
        .backend
        .headless()
        .unwrap()
        .snapshot("HEADLESS-1")
        .unwrap();
    let (x, y) = (750, 750); // 500.3 × 1.5 = 750.45, rounded
    assert_eq!(shot.pixel(x, y), 0xffff_0000, "starts at a whole pixel");
    assert_ne!(shot.pixel(x - 1, y), 0xffff_0000);
    assert_eq!(
        shot.pixel(x + 39, y + 39),
        0xffff_0000,
        "40 px, the image's own size"
    );
    assert_ne!(shot.pixel(x + 40, y), 0xffff_0000);
    assert_ne!(shot.pixel(x, y + 40), 0xffff_0000);
}

/// Lesson: XCursor pixels uploaded in the wrong byte order made a red cursor blue.
#[test]
fn cursor_theme_colors_are_right() {
    let dir = tempfile::tempdir().unwrap();
    write_xcursor(&dir.path().join("red/cursors/default"), 24, 0xffff_0000, (0, 0));
    let options = Options {
        cursor_theme: Some("red".into()),
        cursor_size: Some(24),
        cursor_path: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    for scale in ["1920x1080", "2880x1620*1.5"] {
        let mut f = Fixture::with_options(&[scale], options.clone());
        f.move_pointer(500.0, 500.0);
        f.render();
        let shot = f
            .state
            .backend
            .headless()
            .unwrap()
            .snapshot("HEADLESS-1")
            .unwrap();
        let s: f64 = if scale.contains('*') { 1.5 } else { 1.0 };
        let (x, y) = ((500.0 * s) as usize + 5, (500.0 * s) as usize + 5);
        assert_eq!(shot.pixel(x, y), 0xffff_0000, "{scale}: red cursor");
        assert_ne!(
            shot.pixel(x + (36.0 * s) as usize, y),
            0xffff_0000,
            "{scale}: cursor is 24 logical pixels"
        );
    }
}

#[test]
fn a_built_in_arrow_without_a_theme() {
    let dir = tempfile::tempdir().unwrap();
    let options = Options {
        cursor_theme: Some("missing".into()),
        cursor_path: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    let mut f = Fixture::with_options(&["1920x1080"], options);
    f.move_pointer(500.0, 500.0);
    f.render();
    let shot = f
        .state
        .backend
        .headless()
        .unwrap()
        .snapshot("HEADLESS-1")
        .unwrap();
    let background = shot.pixel(10, 10);
    let drawn = (500..520)
        .flat_map(|x| (500..520).map(move |y| (x, y)))
        .filter(|&(x, y)| shot.pixel(x, y) != background)
        .count();
    assert!(drawn > 40, "an arrow is drawn ({drawn} pixels)");
}

#[test]
fn cursor_shapes_and_frame_cursors() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = window(&mut f, &mut c, (400, 300));
    let loc = f.frame_location(&w).unwrap();

    // Over the client: the shape it asks for through cursor-shape-v1.
    f.move_pointer(loc.x as f64 + 100.0, loc.y as f64 + 100.0);
    f.roundtrip(&mut c);
    let pointer = c.state.pointer.clone().unwrap();
    let device = c
        .state
        .cursor_shape
        .clone()
        .unwrap()
        .get_pointer(&pointer, &c.qh, ());
    device.set_shape(c.state.pointer_serial, Shape::Text);
    f.roundtrip(&mut c);
    assert_eq!(
        f.state.effective_cursor(),
        CursorImageStatus::Named(CursorIcon::Text)
    );

    // Over the frame's bottom-right corner: the compositor's resize cursor.
    let title = f.state.theme.titlebar_height as f64;
    f.move_pointer(loc.x as f64 + 402.0 + 2.0, loc.y as f64 + 302.0 + title + 2.0);
    assert_eq!(
        f.state.effective_cursor(),
        CursorImageStatus::Named(CursorIcon::SeResize)
    );
    // It stays while resizing, wherever the pointer goes.
    f.state
        .pointer_button(BTN_LEFT, ButtonState::Pressed, InputTime::now());
    f.move_pointer(loc.x as f64 + 200.0, loc.y as f64 + 100.0);
    assert_eq!(
        f.state.effective_cursor(),
        CursorImageStatus::Named(CursorIcon::SeResize)
    );
    f.state
        .pointer_button(BTN_LEFT, ButtonState::Released, InputTime::now());
    f.roundtrip(&mut c);

    // Over nothing: the default cursor.
    f.move_pointer(1900.0, 1060.0);
    assert_eq!(
        f.state.effective_cursor(),
        CursorImageStatus::Named(CursorIcon::Default)
    );
}

#[test]
fn activation_needs_a_recent_user_serial() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut launcher = f.client();
    let mut app = f.client();
    let target = titled(&mut f, &mut app, "target");
    let front = window(&mut f, &mut launcher, (400, 300));
    let target_window = f.window(&target);
    f.state.space.map_element(target_window, (1200, 500), false);
    f.roundtrip(&mut app);
    assert!(!app.last_configure(&target).has(State::Activated));

    // No serial: the request only marks the window.
    launcher.request_token(None, &front.surface);
    f.roundtrip(&mut launcher);
    let token = launcher.state.tokens.pop().unwrap();
    app.state
        .activation
        .clone()
        .unwrap()
        .activate(token, &target.surface);
    f.roundtrip(&mut app);
    assert!(
        !app.last_configure(&target).has(State::Activated),
        "an invalid token grants nothing"
    );
    assert!(by_title(&f, "target").data().urgent, "but it marks the window");

    // With the serial of the user's click on the launcher: granted.
    let loc = f.frame_location(&front).unwrap();
    f.click(loc.x as f64 + 50.0, loc.y as f64 + 100.0);
    f.roundtrip(&mut launcher);
    launcher.request_token(Some(launcher.state.pointer_serial), &front.surface);
    f.roundtrip(&mut launcher);
    let token = launcher.state.tokens.pop().unwrap();
    app.state
        .activation
        .clone()
        .unwrap()
        .activate(token, &target.surface);
    f.roundtrip(&mut app);
    assert!(app.last_configure(&target).has(State::Activated));
    assert!(!by_title(&f, "target").data().urgent);
    f.roundtrip(&mut launcher);
    assert!(!launcher.last_configure(&front).has(State::Activated));
}

/// A terminal's bell: an unfocused window asks for attention for itself,
/// with a token made without any input serial.
#[test]
fn a_window_asking_for_attention_is_marked() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut term = f.client();
    let mut other = f.client();
    let bell = titled(&mut f, &mut term, "bell");
    let _front = titled(&mut f, &mut other, "front");
    f.state
        .space
        .map_element(by_title(&f, "bell"), (1200, 500), false);
    f.roundtrip(&mut term);
    assert!(!term.last_configure(&bell).has(State::Activated));

    let activate = |term: &mut TestClient, f: &mut Fixture| {
        term.request_token(None, &bell.surface);
        f.roundtrip(term);
        let token = term.state.tokens.pop().expect("a token, even without a serial");
        term.state
            .activation
            .clone()
            .unwrap()
            .activate(token, &bell.surface);
        f.roundtrip(term);
    };
    activate(&mut term, &mut f);
    assert!(by_title(&f, "bell").data().urgent);
    assert!(!term.last_configure(&bell).has(State::Activated));

    // Focusing it ends the request.
    f.click(1250.0, 600.0);
    f.roundtrip(&mut term);
    assert!(term.last_configure(&bell).has(State::Activated));
    assert!(!by_title(&f, "bell").data().urgent);

    // The focused window asking again is not marked.
    activate(&mut term, &mut f);
    assert!(!by_title(&f, "bell").data().urgent);
}
