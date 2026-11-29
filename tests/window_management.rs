// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Headless protocol tests for Phase 1 M1, including regression tests for the
//! previous attempt's bugs (`08-lessons-from-previous-attempt.md`).

mod common;

use std::sync::atomic::Ordering;

use common::*;
use reika_comp::{shell::FramePart, theme::Color};
use smithay::backend::input::{ButtonState, InputTime, KeyState};
use wayland_protocols::xdg::{
    decoration::zv1::client::zxdg_toplevel_decoration_v1::Mode, shell::client::xdg_toplevel::State,
};

const BLUE: u32 = 0xff33_6699;

/// Maps a decorated 400×300 window and returns it with its server-side frame location.
fn mapped_window(f: &mut Fixture, c: &mut TestClient) -> TestWindow {
    let w = c.toplevel(true);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    // The activation configure that mapping sent.
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    w
}

fn argb(color: Color) -> u32 {
    let [r, g, b, a] = color.premultiplied().map(|v| (v * 255.0).round() as u32);
    a << 24 | r << 16 | g << 8 | b
}

/// Lesson: clients started from a console never appeared because only the
/// nested backend's redraw flushed client messages.
#[test]
fn replies_are_flushed_without_rendering() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = c.toplevel(true);
    f.roundtrip(&mut c);
    assert_eq!(
        c.events(&w).configures.len(),
        1,
        "initial configure arrived with no frame rendered"
    );
}

/// Lesson: Edge opened as large as a monitor because the first configure had
/// bounds of 0×0.
#[test]
fn first_configure_has_bounds_and_prefers_server_side() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = c.toplevel(true);
    f.roundtrip(&mut c);
    let configure = c.last_configure(&w);
    let title = f.state.theme.titlebar_height;
    assert_eq!(configure.size, (0, 0), "the client picks its size");
    assert_eq!(configure.bounds, Some((1920 - 2, 1080 - 2 - title)));
    assert_eq!(configure.decoration, Some(Mode::ServerSide));
}

#[test]
fn window_maps_on_first_buffer_centered_and_focused() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = c.toplevel(true);
    f.roundtrip(&mut c);
    assert!(f.windows().is_empty(), "not mapped before a buffer");
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(&mut c);

    let title = f.state.theme.titlebar_height;
    let (fw, fh) = (402, 302 + title);
    assert_eq!(
        f.frame_location(&w),
        Some(((1920 - fw) / 2, (1080 - fh) / 2).into())
    );
    assert!(c.last_configure(&w).has(State::Activated));
    assert_eq!(
        c.state.keyboard_focus,
        Some(wayland_client::Proxy::id(&w.surface).protocol_id())
    );
    assert!(f.window(&w).has_frame());
}

#[test]
fn new_windows_cascade() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let a = mapped_window(&mut f, &mut c);
    let b = mapped_window(&mut f, &mut c);
    let (la, lb) = (f.frame_location(&a).unwrap(), f.frame_location(&b).unwrap());
    assert_eq!((lb.x - la.x, lb.y - la.y), (32, 32));
}

/// Lesson: raising activated windows without a configure, and minimized
/// windows were never told they were inactive (Chromium ignored input after
/// restore).
#[test]
fn every_activation_change_sends_a_configure() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let a = mapped_window(&mut f, &mut c);
    let b = mapped_window(&mut f, &mut c);
    assert!(
        !c.last_configure(&a).has(State::Activated),
        "A deactivated when B mapped"
    );
    assert!(c.last_configure(&b).has(State::Activated));

    // Click on the part of A that B does not cover.
    let la = f.frame_location(&a).unwrap();
    f.click(la.x as f64 + 10.0, la.y as f64 + 40.0);
    f.roundtrip(&mut c);
    assert!(c.last_configure(&a).has(State::Activated));
    assert!(!c.last_configure(&b).has(State::Activated));
    assert_eq!(f.windows().last(), Some(&f.window(&a)), "A raised");

    // Raising alone (no click) never changes activation.
    let wb = f.window(&b);
    let before = c.events(&b).configures.len();
    f.state.raise(&wb);
    f.dispatch();
    f.roundtrip(&mut c);
    assert_eq!(c.events(&b).configures.len(), before);

    // A minimized window is told it is inactive.
    a.toplevel.set_minimized();
    f.roundtrip(&mut c);
    assert!(!c.last_configure(&a).has(State::Activated));
    assert!(c.last_configure(&b).has(State::Activated), "focus moved to B");
}

/// Lesson: restoring a minimized window reused the maximize geometry and put
/// its title bar off-screen. Also Alt+Tab reaching minimized windows.
#[test]
fn alt_tab_restores_a_minimized_window_where_it_was() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let a = mapped_window(&mut f, &mut c);
    let b = mapped_window(&mut f, &mut c);
    let lb = f.frame_location(&b).unwrap();
    b.toplevel.set_minimized();
    f.roundtrip(&mut c);
    assert_eq!(f.frame_location(&b), None, "unmapped while minimized");
    assert!(c.last_configure(&a).has(State::Activated));

    f.key(KEY_LEFTALT, KeyState::Pressed);
    f.key(KEY_TAB, KeyState::Pressed);
    f.key(KEY_TAB, KeyState::Released);
    f.key(KEY_LEFTALT, KeyState::Released);
    f.roundtrip(&mut c);
    assert_eq!(f.frame_location(&b), Some(lb));
    assert!(c.last_configure(&b).has(State::Activated));
    assert!(!c.last_configure(&a).has(State::Activated));
}

#[test]
fn maximize_fills_the_usable_area_less_the_frame_and_restores() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = mapped_window(&mut f, &mut c);
    let before = f.frame_location(&w).unwrap();
    let title = f.state.theme.titlebar_height;

    w.toplevel.set_maximized();
    f.roundtrip(&mut c);
    let configure = c.last_configure(&w);
    assert!(configure.has(State::Maximized));
    assert_eq!(configure.size, (1920 - 2, 1080 - 2 - title));
    c.ack_and_draw(&w, None, BLUE);
    f.roundtrip(&mut c);
    assert_eq!(f.frame_location(&w), Some((0, 0).into()));

    w.toplevel.unset_maximized();
    f.roundtrip(&mut c);
    assert_eq!(c.last_configure(&w).size, (400, 300));
    c.ack_and_draw(&w, None, BLUE);
    f.roundtrip(&mut c);
    assert_eq!(f.frame_location(&w), Some(before));
}

/// Lesson: games in borderless mode came up as ordinary windows; there was no
/// fullscreen at all.
#[test]
fn fullscreen_covers_the_requested_output_without_a_frame() {
    let mut f = Fixture::new(&["1920x1080", "1280x720"]);
    let mut c = f.client();
    let w = mapped_window(&mut f, &mut c);
    let before = f.frame_location(&w).unwrap();

    let second = c.state.outputs[1].clone();
    w.toplevel.set_fullscreen(Some(&second));
    f.roundtrip(&mut c);
    let configure = c.last_configure(&w);
    assert!(configure.has(State::Fullscreen));
    assert_eq!(configure.size, (1280, 720));
    c.ack_and_draw(&w, None, BLUE);
    f.roundtrip(&mut c);
    assert_eq!(f.frame_location(&w), Some((1920, 0).into()));
    assert!(!f.window(&w).has_frame());

    w.toplevel.unset_fullscreen();
    f.roundtrip(&mut c);
    assert_eq!(c.last_configure(&w).size, (400, 300));
    c.ack_and_draw(&w, None, BLUE);
    f.roundtrip(&mut c);
    assert_eq!(f.frame_location(&w), Some(before));
    assert!(f.window(&w).has_frame());
}

/// As mpv does with `--fullscreen`: it asks after the initial configure,
/// and draws its first frame at its own size before it hears the answer.
#[test]
fn fullscreen_before_mapping_covers_one_output() {
    for (requested, origin, size) in [
        (None, (0, 0), (1920, 1080)),
        (Some(0), (0, 0), (1920, 1080)),
        (Some(1), (1920, 0), (1280, 720)),
    ] {
        // The first frame is drawn before or after the answer.
        for waits in [false, true] {
            let case = format!("{requested:?}, waits: {waits}");
            let mut f = Fixture::new(&["1920x1080", "1280x720"]);
            let mut c = f.client();
            let w = c.toplevel(true);
            f.roundtrip(&mut c);
            let output = requested.map(|i| c.state.outputs[i].clone());
            w.toplevel.set_fullscreen(output.as_ref());
            if waits {
                f.roundtrip(&mut c);
                assert!(c.last_configure(&w).has(State::Fullscreen), "{case}: an answer");
                assert_eq!(c.last_configure(&w).size, size, "{case}");
            }
            c.ack_and_draw(&w, Some((400, 300)), BLUE);
            f.roundtrip(&mut c);
            assert_eq!(f.frame_location(&w), Some(origin.into()), "{case}");
            let configure = c.last_configure(&w);
            assert!(configure.has(State::Fullscreen), "{case}");
            assert_eq!(configure.size, size, "{case}");
            c.ack_and_draw(&w, None, BLUE);
            f.roundtrip(&mut c);
            assert_eq!(f.frame_location(&w), Some(origin.into()), "{case}");
            for (i, output) in f.state.outputs().iter().enumerate() {
                let covered = i == requested.unwrap_or(0);
                assert_eq!(f.state.fullscreen_on_top(output), covered, "{case}");
            }
            if !waits {
                // Back to where, and as large as, it would have been.
                w.toplevel.unset_fullscreen();
                f.roundtrip(&mut c);
                assert_eq!(c.last_configure(&w).size, (400, 300), "{case}");
                c.ack_and_draw(&w, None, BLUE);
                f.roundtrip(&mut c);
                let ((x, y), frame) = ((759, 374), f.frame_location(&w).unwrap());
                assert_eq!((frame.x, frame.y), (x, y), "{case}");
            }
        }
    }
}

/// Before the initial configure, the request is part of it.
#[test]
fn fullscreen_before_the_initial_configure() {
    let mut f = Fixture::new(&["1920x1080", "1280x720"]);
    let mut c = f.client();
    let second = c.state.outputs[1].clone();
    let index = c.state.windows.len();
    c.state.windows.push(WindowEvents::default());
    let surface = c.state.compositor().create_surface(&c.qh, ());
    let xdg_surface = c.state.wm_base().get_xdg_surface(&surface, &c.qh, index);
    let toplevel = xdg_surface.get_toplevel(&c.qh, index);
    let w = TestWindow {
        surface,
        xdg_surface,
        toplevel,
        decoration: None,
        index,
    };
    w.toplevel.set_fullscreen(Some(&second));
    f.roundtrip(&mut c);
    assert!(c.events(&w).configures.is_empty(), "not before the first commit");
    w.surface.commit();
    f.roundtrip(&mut c);
    assert_eq!(c.events(&w).configures.len(), 1);
    assert!(c.last_configure(&w).has(State::Fullscreen));
    c.ack_and_draw(&w, None, BLUE);
    f.roundtrip(&mut c);
    assert_eq!(f.frame_location(&w), Some((1920, 0).into()));

    // Taken back before the window is mapped, or for an output that is gone.
    let w = c.toplevel(true);
    f.roundtrip(&mut c);
    w.toplevel.set_fullscreen(Some(&second));
    w.toplevel.unset_fullscreen();
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(&mut c);
    assert!(!c.last_configure(&w).has(State::Fullscreen));
    let w = c.toplevel(true);
    f.roundtrip(&mut c);
    w.toplevel.set_fullscreen(Some(&second));
    f.roundtrip(&mut c);
    reika_comp::backend::headless::remove_output(&mut f.state, "HEADLESS-2");
    c.ack_and_draw(&w, Some((1280, 720)), BLUE);
    f.roundtrip(&mut c);
    assert_eq!(f.frame_location(&w), Some((0, 0).into()));
    assert_eq!(c.last_configure(&w).size, (1920, 1080));
}

/// Lesson: Waybar drew one frame and stopped; frame callbacks went to
/// windows only.
#[test]
fn frame_callbacks_reach_windows_and_popups() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = mapped_window(&mut f, &mut c);
    let popup = c.popup(&w, (20, 20), (120, 80));
    f.roundtrip(&mut c);
    c.draw_popup(&popup, BLUE);
    f.roundtrip(&mut c);

    let window_frames = c.frame(&w.surface);
    let popup_frames = c.frame(&popup.surface);
    f.roundtrip(&mut c);
    f.render();
    f.roundtrip(&mut c);
    assert_eq!(window_frames.load(Ordering::SeqCst), 1);
    assert_eq!(popup_frames.load(Ordering::SeqCst), 1);
}

/// S7 rules: `client_side` is left alone; no decoration object means
/// client-decorated.
#[test]
fn decoration_negotiation() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();

    let csd = c.toplevel(true);
    csd.decoration.as_ref().unwrap().set_mode(Mode::ClientSide);
    f.roundtrip(&mut c);
    assert_eq!(c.last_configure(&csd).decoration, Some(Mode::ClientSide));
    c.ack_and_draw(&csd, Some((300, 200)), BLUE);
    f.roundtrip(&mut c);
    assert!(!f.window(&csd).has_frame());

    let bare = c.toplevel(false);
    f.roundtrip(&mut c);
    c.ack_and_draw(&bare, Some((300, 200)), BLUE);
    f.roundtrip(&mut c);
    assert!(!f.window(&bare).has_frame());

    // Switching to server-side at run time takes effect once acknowledged.
    csd.decoration.as_ref().unwrap().set_mode(Mode::ServerSide);
    f.roundtrip(&mut c);
    assert!(!f.window(&csd).has_frame(), "not before the ack");
    c.ack_and_draw(&csd, Some((300, 200)), BLUE);
    f.roundtrip(&mut c);
    assert!(f.window(&csd).has_frame());
}

#[test]
fn title_bar_drag_moves_and_close_button_closes() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = mapped_window(&mut f, &mut c);
    let loc = f.frame_location(&w).unwrap();
    let (x, y) = (loc.x as f64, loc.y as f64);

    f.move_pointer(x + 40.0, y + 15.0);
    assert_eq!(f.state.frame_hover.as_ref().map(|h| h.1), Some(FramePart::Title));
    f.state
        .pointer_button(BTN_LEFT, ButtonState::Pressed, InputTime::now());
    f.move_pointer(x + 140.0, y + 115.0);
    f.state
        .pointer_button(BTN_LEFT, ButtonState::Released, InputTime::now());
    f.roundtrip(&mut c);
    assert_eq!(f.frame_location(&w), Some((loc.x + 100, loc.y + 100).into()));

    let loc = f.frame_location(&w).unwrap();
    let close = (loc.x as f64 + 402.0 - 1.0 - 15.0, loc.y as f64 + 15.0);
    f.move_pointer(close.0, close.1);
    assert_eq!(f.state.frame_hover.as_ref().map(|h| h.1), Some(FramePart::Close));
    f.click(close.0, close.1);
    f.roundtrip(&mut c);
    assert!(c.events(&w).closed);
}

#[test]
fn corner_drag_resizes() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = mapped_window(&mut f, &mut c);
    let loc = f.frame_location(&w).unwrap();
    let title = f.state.theme.titlebar_height;
    let corner = (
        loc.x as f64 + 402.0 + 3.0,
        loc.y as f64 + 302.0 + title as f64 + 3.0,
    );

    f.move_pointer(corner.0, corner.1);
    assert!(matches!(
        f.state.frame_hover.as_ref().map(|h| h.1),
        Some(FramePart::Edge(_))
    ));
    f.state
        .pointer_button(BTN_LEFT, ButtonState::Pressed, InputTime::now());
    f.move_pointer(corner.0 + 100.0, corner.1 + 50.0);
    f.roundtrip(&mut c);
    let configure = c.last_configure(&w);
    assert_eq!(configure.size, (500, 350));
    assert!(configure.has(State::Resizing));

    f.state
        .pointer_button(BTN_LEFT, ButtonState::Released, InputTime::now());
    f.roundtrip(&mut c);
    assert!(!c.last_configure(&w).has(State::Resizing));
    c.ack_and_draw(&w, None, BLUE);
    f.roundtrip(&mut c);
    assert_eq!(
        f.frame_location(&w),
        Some(loc),
        "bottom-right resize keeps the top-left"
    );
}

#[test]
fn frame_and_client_pixels() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = mapped_window(&mut f, &mut c);
    f.move_pointer(1900.0, 1070.0); // keep the cursor out of the checked pixels
    f.render();
    let loc = f.frame_location(&w).unwrap();
    let title = f.state.theme.titlebar_height as usize;
    let shot = f
        .state
        .backend
        .headless()
        .unwrap()
        .snapshot("HEADLESS-1")
        .unwrap();
    let (x, y) = (loc.x as usize, loc.y as usize);

    let theme = &f.state.theme;
    assert_eq!(shot.pixel(x, y + 10), argb(theme.color("cyan")), "active outline");
    assert_eq!(
        shot.pixel(x + 40, y + 1),
        argb(theme.color("cyan")),
        "active line on the title bar"
    );
    assert_eq!(
        shot.pixel(x + 40, y + 15),
        argb(theme.color("surface-300")),
        "title bar"
    );
    assert_eq!(shot.pixel(x + 200, y + title + 100), BLUE, "client");
    assert_eq!(shot.pixel(10, 10), argb(theme.color("surface-000")), "background");
}

#[test]
fn double_click_on_the_title_bar_toggles_maximize() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = mapped_window(&mut f, &mut c);
    let loc = f.frame_location(&w).unwrap();
    let (x, y) = (loc.x as f64 + 60.0, loc.y as f64 + 15.0);
    f.click(x, y);
    f.click(x, y);
    f.roundtrip(&mut c);
    assert!(c.last_configure(&w).has(State::Maximized));
}

#[test]
fn double_click_restores_a_maximized_window_and_dragging_unmaximizes() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = mapped_window(&mut f, &mut c);
    let before = f.frame_location(&w).unwrap();
    w.toplevel.set_maximized();
    f.roundtrip(&mut c);
    c.ack_and_draw(&w, None, BLUE);
    f.roundtrip(&mut c);

    // A press alone does not restore.
    f.click(600.0, 15.0);
    f.roundtrip(&mut c);
    assert!(c.last_configure(&w).has(State::Maximized));
    f.state.last_title_press = None;

    // A double click does.
    f.click(600.0, 15.0);
    f.click(600.0, 15.0);
    f.roundtrip(&mut c);
    assert!(!c.last_configure(&w).has(State::Maximized));
    c.ack_and_draw(&w, None, BLUE);
    f.roundtrip(&mut c);
    assert_eq!(f.frame_location(&w), Some(before));

    // Dragging a maximized title bar restores it under the pointer.
    f.state.last_title_press = None;
    w.toplevel.set_maximized();
    f.roundtrip(&mut c);
    c.ack_and_draw(&w, None, BLUE);
    f.roundtrip(&mut c);
    f.move_pointer(960.0, 15.0);
    f.state
        .pointer_button(BTN_LEFT, ButtonState::Pressed, InputTime::now());
    f.move_pointer(1000.0, 200.0);
    f.state
        .pointer_button(BTN_LEFT, ButtonState::Released, InputTime::now());
    f.roundtrip(&mut c);
    assert!(!c.last_configure(&w).has(State::Maximized));
    let loc = f.frame_location(&w).unwrap();
    assert!(
        loc.x < 1000 && loc.x + 402 > 1000,
        "the window is under the pointer: {loc:?}"
    );
}
