// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 1 M5: input methods, with a test input method in the role fcitx5
//! plays: `input-method-v2` with a keyboard grab and a candidate popup, and a
//! virtual keyboard for the keys it passes on.

mod common;

use common::*;
use smithay::backend::input::KeyState;
use wayland_client::Proxy;
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

const BLUE: u32 = 0xff33_6699;
const RED: u32 = 0xffff_0000;
const KEY_A: u32 = 30 + 8;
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

/// An application with a text field focused at `caret` (surface
/// coordinates), and an input method active on it with a 120 × 60 popup.
struct Typing {
    app: TestClient,
    window: TestWindow,
    ime: TestClient,
    popup: wayland_client::protocol::wl_surface::WlSurface,
    ti: wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ZwpTextInputV3,
    im: wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::ZwpInputMethodV2,
}

fn typing(f: &mut Fixture, caret: (i32, i32, i32, i32)) -> Typing {
    let mut ime = f.client();
    let im = ime.input_method();
    f.roundtrip(&mut ime);

    let mut app = f.client();
    let window = mapped(f, &mut app);
    let ti = app.text_input();
    f.roundtrip(&mut app);
    assert!(
        app.state.text.contains(&TextEvent::Enter),
        "the focused surface's text input entered"
    );
    ti.enable();
    ti.set_cursor_rectangle(caret.0, caret.1, caret.2, caret.3);
    ti.commit();
    f.roundtrip(&mut app);
    f.roundtrip(&mut ime);
    assert!(
        ime.state.im.contains(&ImEvent::Activate),
        "the input method activated"
    );

    let popup_surface = ime.state.compositor().create_surface(&ime.qh, ());
    let _popup = im.get_input_popup_surface(&popup_surface, &ime.qh, ());
    let buffer = ime.buffer((120, 60), RED);
    popup_surface.attach(Some(&buffer), 0, 0);
    popup_surface.damage_buffer(0, 0, 120, 60);
    popup_surface.commit();
    f.roundtrip(&mut ime);
    f.roundtrip(&mut app);
    Typing {
        app,
        window,
        ime,
        popup: popup_surface,
        ti,
        im,
    }
}

#[test]
fn preedit_and_commit_reach_the_application() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut t = typing(&mut f, (10, 20, 0, 16));
    t.im.set_preedit_string("にほんご".into(), 0, 12);
    t.im.commit(t.ime.state.im_done);
    f.roundtrip(&mut t.ime);
    f.roundtrip(&mut t.app);
    assert!(t.app.state.text.contains(&TextEvent::Preedit("にほんご".into())));

    t.im.set_preedit_string(String::new(), 0, 0);
    t.im.commit_string("日本語".into());
    t.im.commit(t.ime.state.im_done);
    f.roundtrip(&mut t.ime);
    f.roundtrip(&mut t.app);
    assert!(t.app.state.text.contains(&TextEvent::Commit("日本語".into())));
    assert_eq!(t.app.state.text.last(), Some(&TextEvent::Done));
}

/// Previous attempt: candidates at the window's corner (zero-width carets,
/// now fixed upstream), and under the panel (spike S1b).
#[test]
fn candidates_open_at_the_caret_above_panels() {
    let mut f = Fixture::new(&["1920x1080"]);
    // A zero-width caret, as GTK and Chromium report it.
    let t = typing(&mut f, (10, 20, 0, 16));
    let origin = {
        let window = f.window(&t.window);
        f.state.surface_origin(&window.wl_surface().unwrap()).unwrap()
    };
    assert_eq!(
        f.state.im_popup_location(),
        Some(origin + smithay::utils::Point::from((10, 36))),
        "below the caret"
    );

    // A panel over that spot: the candidates are drawn above it.
    let mut panel = f.client();
    let loc = f.state.im_popup_location().unwrap();
    let layer = panel.layer(
        zwlr_layer_shell_v1::Layer::Overlay,
        zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Left,
        (1920, (loc.y + 70) as u32),
        0,
        zwlr_layer_surface_v1::KeyboardInteractivity::None,
    );
    f.roundtrip(&mut panel);
    panel.draw_layer(&layer, 0xff00_ff00);
    f.roundtrip(&mut panel);
    f.render();
    let shot = f
        .state
        .backend
        .headless()
        .unwrap()
        .snapshot("HEADLESS-1")
        .unwrap();
    assert_eq!(shot.pixel(loc.x as usize + 60, loc.y as usize + 30), RED);
}

#[test]
fn candidates_get_presentation_feedback() {
    let mut f = Fixture::new(&["800x600", "800x600"]);
    let mut t = typing(&mut f, (10, 100, 0, 16));
    let window = f.window(&t.window);
    let presentation = t.ime.presentation(2);
    for (i, x) in [100, 900].into_iter().enumerate() {
        f.state.place(&window, (x, 100).into());
        let index = t.ime.feedback(&presentation, &t.popup);
        t.ime.draw(&t.popup, (120, 60), RED);
        f.roundtrip(&mut t.ime);
        f.render();
        f.roundtrip(&mut t.ime);
        use wayland_client::Proxy;
        let output = t.ime.state.outputs[i].id().protocol_id();
        assert_eq!(t.ime.presented(index).outputs, [output]);
    }
}

#[test]
fn candidates_go_above_the_caret_near_the_bottom() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut t = typing(&mut f, (10, 20, 0, 16));
    let window = f.window(&t.window);
    // The window down to the bottom edge, the caret on its last line.
    f.state.place(&window, (500, 1080 - 300 - 32).into());
    f.state.after_round();
    t.ti.set_cursor_rectangle(10, 280, 0, 16);
    t.ti.commit();
    f.roundtrip(&mut t.app);
    f.roundtrip(&mut t.ime);
    let origin = f.state.surface_origin(&window.wl_surface().unwrap()).unwrap();
    let loc = f.state.im_popup_location().unwrap();
    assert_eq!(loc.y, origin.y + 280 - 60, "above the caret: no room below");
    assert_eq!(loc.x, origin.x + 10);
}

/// Clicks and touches choose a candidate, also over other windows and
/// panels. Nothing else changes: not the keyboard, the stacking, or menus.
#[test]
fn candidates_get_clicks_and_touches() {
    let mut f = Fixture::new(&["1920x1080"]);
    f.state.set_touch_available(true);
    // Behind the candidates: another program's window, and a panel with an
    // open menu. The text field's window is not the top one.
    let mut panel = f.client();
    let layer = panel.layer(
        zwlr_layer_shell_v1::Layer::Top,
        zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Left,
        (1920, 900),
        0,
        zwlr_layer_surface_v1::KeyboardInteractivity::OnDemand,
    );
    f.roundtrip(&mut panel);
    panel.draw_layer(&layer, BLUE);
    f.roundtrip(&mut panel);
    let mut other = f.client();
    let _other = mapped(&mut f, &mut other);
    let other_window = f.windows().pop().unwrap();
    let mut t = typing(&mut f, (10, 100, 0, 16));
    // The focus stays on the text field.
    f.state.raise(&other_window);
    let _touch = t.ime.touch();
    f.roundtrip(&mut t.ime);
    // Last: it closes when another program gets the keyboard.
    let menu = panel.layer_popup(&layer, (5, 5), (50, 50), false);
    f.roundtrip(&mut panel);
    panel.draw_popup(&menu, BLUE);
    f.roundtrip(&mut panel);
    assert!(panel.state.popups_done.is_empty());
    let order = f.windows();
    assert_eq!(order.last(), Some(&other_window));
    let focus = f.state.keyboard_focus();

    let loc = f.state.im_popup_location().expect("candidates");
    let at = (f64::from(loc.x + 60), f64::from(loc.y + 30));
    t.ime.state.buttons.clear();
    f.click(at.0, at.1);
    f.tap_screen(at);
    for c in [&mut t.ime, &mut t.app, &mut panel, &mut other] {
        f.roundtrip(c);
    }
    assert_eq!(t.ime.state.buttons.len(), 2, "pressed and released");
    assert!(!t.ime.touch_events().is_empty());
    for c in [&t.app, &panel, &other] {
        assert!(c.state.buttons.is_empty(), "nothing gets through");
    }
    assert_eq!(f.state.keyboard_focus(), focus);
    assert_eq!(f.windows(), order);
    assert!(panel.state.popups_done.is_empty(), "the menu stays open");

    // Beside them, the panel has the click, and its menu closes.
    f.click(at.0 + 300.0, at.1);
    f.roundtrip(&mut panel);
    f.roundtrip(&mut t.ime);
    assert_eq!(t.ime.state.buttons.len(), 2);
    assert_eq!(panel.state.buttons.len(), 2);
    assert_eq!(panel.state.popups_done.len(), 1);
}

#[test]
fn candidates_get_nothing_while_locked() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut t = typing(&mut f, (10, 100, 0, 16));
    let loc = f.state.im_popup_location().expect("candidates");
    let at = (f64::from(loc.x + 60), f64::from(loc.y + 30));
    let popup = f.state.im_popup.clone();
    let (mut locker, _lock, _surfaces) = f.lock(0xff00_0000);
    // Locking hides them, as the text field loses the keyboard. Even if
    // they were still there:
    f.state.im_popup = popup;
    assert_eq!(f.state.im_popup_location(), Some(loc));
    f.click(at.0, at.1);
    f.roundtrip(&mut t.ime);
    f.roundtrip(&mut locker);
    assert!(t.ime.state.buttons.is_empty());
    assert_eq!(locker.state.buttons.len(), 2);
}

/// Previous attempt, second console run: keys the input method passed back
/// were counted as held by a second keyboard, so presses and releases were
/// swallowed and keys repeated.
#[test]
fn keys_through_the_input_method_arrive_once() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut t = typing(&mut f, (10, 20, 0, 16));
    let _grab = t.im.grab_keyboard(&t.ime.qh, ());
    f.roundtrip(&mut t.ime);
    let vk = t.ime.virtual_keyboard();
    f.roundtrip(&mut t.ime);

    // The physical key goes to the input method, not the application.
    f.key(KEY_A, KeyState::Pressed);
    f.roundtrip(&mut t.ime);
    f.roundtrip(&mut t.app);
    assert_eq!(t.ime.state.grab_keys, [(KEY_A - 8, true)]);
    assert!(t.app.state.keys.is_empty());

    // It does not want it: passed back while the finger is still down.
    vk.key(0, KEY_A - 8, 1);
    f.roundtrip(&mut t.ime);
    f.roundtrip(&mut t.app);
    f.key(KEY_A, KeyState::Released);
    f.roundtrip(&mut t.ime);
    vk.key(0, KEY_A - 8, 0);
    f.roundtrip(&mut t.ime);
    f.roundtrip(&mut t.app);
    assert_eq!(t.ime.state.grab_keys, [(KEY_A - 8, true), (KEY_A - 8, false)]);
    assert_eq!(
        t.app.state.keys,
        [(KEY_A - 8, true), (KEY_A - 8, false)],
        "once, then released"
    );
}

/// Previous attempt: Ctrl+Alt+Backspace did nothing while the input method
/// held the keyboard.
#[test]
fn bindings_work_while_the_input_method_has_the_keyboard() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut t = typing(&mut f, (10, 20, 0, 16));
    let _grab = t.im.grab_keyboard(&t.ime.qh, ());
    f.roundtrip(&mut t.ime);
    f.key(KEY_LEFTALT, KeyState::Pressed);
    f.key(KEY_F4, KeyState::Pressed);
    f.key(KEY_F4, KeyState::Released);
    f.key(KEY_LEFTALT, KeyState::Released);
    f.roundtrip(&mut t.app);
    assert!(
        t.app.state.windows[t.window.index].closed,
        "Alt+F4 closed the window"
    );
    assert!(
        !t.ime.state.grab_keys.iter().any(|k| k.0 == KEY_F4 - 8),
        "the bound key never reached it"
    );
    let _ = t.window.surface.id();
}
