// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `reika_window_preview_v1`: live previews of windows on the shell's
//! surfaces.

mod common;

use std::sync::atomic::Ordering;

use common::{capture::CaptureBuffer, preview::TestPreview, *};
use reika_comp::privilege::{Group, Trust};
use reika_protocols::client::preview::reika_window_preview_manager_v1::ReikaWindowPreviewManagerV1;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
};

const RED: u32 = 0xffff_0000;
const GREEN: u32 = 0xff00_ff00;
const BLUE: u32 = 0xff00_00ff;
/// The host surface's color, and its popup's.
const HOST: u32 = 0xff20_2020;
const POPUP: u32 = 0xffff_ffff;

/// A program's window, drawn in one color.
fn window(f: &mut Fixture, c: &mut TestClient, title: &str, size: (i32, i32), color: u32) -> TestWindow {
    let w = c.toplevel(true);
    w.toplevel.set_title(title.into());
    f.roundtrip(c);
    for _ in 0..2 {
        c.ack_and_draw(&w, Some(size), color);
        f.roundtrip(c);
    }
    w
}

/// The shell, with an overlay surface in the output's top left corner.
struct Switcher {
    c: TestClient,
    manager: ReikaWindowPreviewManagerV1,
    host: TestLayer,
}

impl Switcher {
    fn new(f: &mut Fixture, size: (u32, u32)) -> Switcher {
        let mut c = f.capture_client();
        c.ext_list();
        let manager = c.preview_manager();
        let host = c.layer(
            Layer::Overlay,
            Anchor::Top | Anchor::Left,
            size,
            0,
            KeyboardInteractivity::None,
        );
        f.roundtrip(&mut c);
        c.draw_layer(&host, HOST);
        f.roundtrip(&mut c);
        Switcher { c, manager, host }
    }

    fn identifier(&self, title: &str) -> String {
        let mut windows = self.c.state.ext_windows.iter();
        let window = windows.find(|w| w.title == title && !w.log.contains(&"closed".into()));
        window.expect("listed").identifier.clone()
    }

    /// A preview of a window on the host; it shows with the next commit.
    fn preview(&mut self, title: &str, at: (f64, f64, f64, f64)) -> TestPreview {
        let host = self.host.surface.clone();
        let window = self.identifier(title);
        let preview = self.c.preview(&self.manager, &host, &window);
        preview.place(at);
        preview
    }

    fn commit(&mut self, f: &mut Fixture) {
        self.host.surface.commit();
        f.roundtrip(&mut self.c);
    }

    /// The first output, as a screenshot has it.
    fn shot(&mut self, f: &mut Fixture) -> CaptureBuffer {
        let session = f.output_session(&mut self.c, 0, false);
        f.capture(&mut self.c, &session).0
    }
}

#[test]
fn only_the_windows_privilege_shows_the_global() {
    let mut f = Fixture::new(&["1280x800"]);
    for (groups, expected) in [
        (vec![Group::Windows], true),
        (
            vec![Group::Capture, Group::Outputs, Group::Lock, Group::Clipboard],
            false,
        ),
        (vec![], false),
    ] {
        let c = f.client_with(Trust::Direct(groups.clone()));
        let seen = c
            .state
            .globals
            .iter()
            .any(|g| g.1 == "reika_window_preview_manager_v1");
        assert_eq!(seen, expected, "{groups:?}");
    }
}

#[test]
fn the_shell_gets_the_same_identifier_as_the_ext_list() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut a = f.client();
    window(&mut f, &mut a, "one", (400, 300), RED);
    let mut bar = f.client_with(Trust::Direct(vec![Group::Windows]));
    bar.wlr_list();
    bar.ext_list();
    let shell = bar.shell();
    f.roundtrip(&mut bar);
    bar.shell_window(&shell, "one");
    f.roundtrip(&mut bar);
    let expected = bar.state.ext_windows[0].identifier.clone();
    assert!(!expected.is_empty());
    assert_eq!(bar.extras("one").identifier, Some(expected));
}

#[test]
fn a_preview_shows_with_its_hosts_commit() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut a = f.client();
    window(&mut f, &mut a, "one", (400, 200), RED);
    let mut s = Switcher::new(&mut f, (600, 400));
    // 400x200 in 200x200: 200x100, in the middle.
    let preview = s.preview("one", (100.0, 50.0, 200.0, 200.0));
    f.roundtrip(&mut s.c);
    assert_eq!(s.c.preview_events(&preview).sizes, [(400, 200)]);
    let before = s.shot(&mut f);
    assert_eq!(before.pixel(200, 150), HOST, "not before the commit");

    s.commit(&mut f);
    let shot = s.shot(&mut f);
    for (x, y, expected) in [
        (100, 100, RED),
        (299, 199, RED),
        (99, 150, HOST),
        (300, 150, HOST),
        (200, 99, HOST),
        (200, 200, HOST),
    ] {
        assert_eq!(shot.pixel(x, y), expected, "{x},{y}");
    }

    // Moved: nothing stays behind.
    preview.place((300.0, 50.0, 200.0, 200.0));
    s.commit(&mut f);
    let shot = s.shot(&mut f);
    assert_eq!(shot.pixel(150, 150), HOST);
    assert_eq!(shot.pixel(400, 150), RED);

    // Gone without a commit.
    preview.preview.destroy();
    f.roundtrip(&mut s.c);
    assert_eq!(s.shot(&mut f).pixel(400, 150), HOST);
}

#[test]
fn previews_follow_their_windows() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut a = f.client();
    let one = window(&mut f, &mut a, "one", (400, 200), RED);
    let mut s = Switcher::new(&mut f, (600, 400));
    let preview = s.preview("one", (0.0, 0.0, 200.0, 100.0));
    let small = s.preview("one", (300.0, 0.0, 40.0, 20.0));
    s.commit(&mut f);
    a.ack_and_draw(&one, Some((400, 200)), GREEN);
    f.roundtrip(&mut a);
    let shot = s.shot(&mut f);
    assert_eq!(shot.pixel(100, 50), GREEN);
    assert_eq!(shot.pixel(320, 10), GREEN, "in both");

    // Another size, and small: never enlarged.
    a.ack_and_draw(&one, Some((100, 50)), BLUE);
    f.roundtrip(&mut a);
    f.roundtrip(&mut s.c);
    assert_eq!(s.c.preview_events(&preview).sizes, [(400, 200), (100, 50)]);
    let shot = s.shot(&mut f);
    assert_eq!(shot.pixel(51, 26), BLUE);
    assert_eq!(shot.pixel(48, 50), HOST);
    assert_eq!(shot.pixel(100, 23), HOST);

    // Closed: told once, and requests after that are fine.
    one.decoration.as_ref().unwrap().destroy();
    one.toplevel.destroy();
    one.xdg_surface.destroy();
    one.surface.destroy();
    f.roundtrip(&mut a);
    f.roundtrip(&mut s.c);
    assert_eq!(s.c.preview_events(&preview).closed, 1);
    assert_eq!(s.c.preview_events(&small).closed, 1);
    preview.place((0.0, 0.0, 50.0, 50.0));
    s.commit(&mut f);
    assert_eq!(s.shot(&mut f).pixel(100, 50), HOST);
}

#[test]
fn a_window_that_is_not_there_is_closed_at_once() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut s = Switcher::new(&mut f, (600, 400));
    let host = s.host.surface.clone();
    let preview = s.c.preview(&s.manager, &host, "nothing");
    preview.place((0.0, 0.0, 100.0, 100.0));
    s.commit(&mut f);
    assert_eq!(s.c.preview_events(&preview).closed, 1);
    assert!(s.c.preview_events(&preview).sizes.is_empty());
}

#[test]
fn only_the_visible_region_is_drawn() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut a = f.client();
    window(&mut f, &mut a, "one", (400, 200), RED);
    let mut s = Switcher::new(&mut f, (600, 400));
    let preview = s.preview("one", (0.0, 0.0, 400.0, 200.0));
    // A label at the bottom, and the right side scrolled out of view.
    let region =
        s.c.region(&[(0, 0, 300, 200), (100, 0, 200, 200)], &[(10, 160, 80, 20)]);
    preview.preview.set_visible_region(Some(&region));
    region.destroy();
    s.commit(&mut f);
    let shot = s.shot(&mut f);
    for (x, y, expected) in [
        (5, 170, RED),
        (10, 160, HOST),
        (89, 179, HOST),
        (90, 170, RED),
        (50, 159, RED),
        (50, 180, RED),
        (299, 100, RED),
        (300, 100, HOST),
    ] {
        assert_eq!(shot.pixel(x, y), expected, "{x},{y}");
    }
    // An empty region hides it; none shows everything.
    let empty = s.c.region(&[], &[]);
    preview.preview.set_visible_region(Some(&empty));
    s.commit(&mut f);
    assert_eq!(s.shot(&mut f).pixel(150, 100), HOST);
    preview.preview.set_visible_region(None);
    s.commit(&mut f);
    assert_eq!(s.shot(&mut f).pixel(350, 170), RED);
}

#[test]
fn translucent_windows_are_drawn_once_in_every_piece() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut a = f.client();
    window(&mut f, &mut a, "half", (400, 200), 0x8000_0000);
    let mut s = Switcher::new(&mut f, (600, 400));
    let preview = s.preview("half", (0.0, 0.0, 400.0, 200.0));
    let region = s.c.region(&[(0, 0, 200, 200), (100, 0, 300, 200)], &[]);
    preview.preview.set_visible_region(Some(&region));
    s.commit(&mut f);
    let shot = s.shot(&mut f);
    let alone = shot.pixel(50, 100);
    assert_ne!(alone, HOST);
    assert_eq!(shot.pixel(150, 100), alone, "where the rectangles overlap");
    assert_eq!(shot.pixel(300, 100), alone);
}

#[test]
fn hidden_windows_draw_on_while_a_preview_shows_them() {
    for hidden in Hidden::ALL {
        let mut f = Fixture::new(&["1280x800"]);
        let mut a = f.client();
        let one = window(&mut f, &mut a, "one", (400, 200), RED);
        let mut s = Switcher::new(&mut f, (600, 400));
        let shown = f.window(&one);
        f.hide(&shown, hidden);

        let frames = a.frame(&one.surface);
        f.roundtrip(&mut a);
        f.render();
        f.roundtrip(&mut a);
        assert_eq!(frames.load(Ordering::SeqCst), 0, "{hidden:?}: nobody sees it");

        // Not with a preview that is not placed, either.
        let preview = s.preview("one", (0.0, 0.0, 0.0, 0.0));
        s.commit(&mut f);
        f.render();
        f.roundtrip(&mut a);
        assert_eq!(frames.load(Ordering::SeqCst), 0, "{hidden:?}: not placed");

        preview.place((0.0, 0.0, 200.0, 100.0));
        s.commit(&mut f);
        f.render();
        f.roundtrip(&mut a);
        assert_eq!(frames.load(Ordering::SeqCst), 1, "{hidden:?}");
        assert_eq!(s.shot(&mut f).pixel(100, 50), RED, "{hidden:?}");
        a.ack_and_draw(&one, Some((400, 200)), GREEN);
        f.roundtrip(&mut a);
        assert_eq!(s.shot(&mut f).pixel(100, 50), GREEN, "{hidden:?}");
        f.assert_hidden(&shown, hidden);

        preview.preview.destroy();
        f.roundtrip(&mut s.c);
        let frames = a.frame(&one.surface);
        f.roundtrip(&mut a);
        f.render();
        f.roundtrip(&mut a);
        assert_eq!(frames.load(Ordering::SeqCst), 0, "{hidden:?}: over");
    }
}

#[test]
fn a_hosts_popups_are_above_and_can_host_previews_too() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut a = f.client();
    window(&mut f, &mut a, "one", (400, 200), RED);
    let mut s = Switcher::new(&mut f, (600, 400));
    s.preview("one", (0.0, 0.0, 400.0, 200.0));
    s.commit(&mut f);
    let popup = s.c.layer_popup(&s.host, (100, 49), (200, 100), false);
    f.roundtrip(&mut s.c);
    s.c.draw_popup(&popup, POPUP);
    f.roundtrip(&mut s.c);
    let shot = s.shot(&mut f);
    assert_eq!(shot.pixel(50, 100), RED);
    assert_eq!(shot.pixel(200, 100), POPUP);

    let window = s.identifier("one");
    let preview = s.c.preview(&s.manager, &popup.surface, &window);
    preview.place((10.0, 10.0, 100.0, 50.0));
    popup.surface.commit();
    f.roundtrip(&mut s.c);
    let shot = s.shot(&mut f);
    assert_eq!(shot.pixel(111, 61), RED, "in the popup's coordinates");
    assert_eq!(shot.pixel(209, 109), RED);
    assert_eq!(shot.pixel(108, 61), POPUP);
    assert_eq!(shot.pixel(212, 111), POPUP);
}

#[test]
fn later_previews_are_on_top() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut a = f.client();
    window(&mut f, &mut a, "one", (400, 200), RED);
    window(&mut f, &mut a, "two", (400, 200), GREEN);
    let mut s = Switcher::new(&mut f, (600, 400));
    s.preview("one", (0.0, 0.0, 400.0, 200.0));
    s.preview("two", (100.0, 50.0, 400.0, 200.0));
    s.commit(&mut f);
    let shot = s.shot(&mut f);
    assert_eq!(shot.pixel(50, 100), RED);
    assert_eq!(shot.pixel(200, 100), GREEN);
}

/// Reduced to a sixteenth, stripes are an even mix: one sample for each
/// pixel would find only one of the colors, or a pattern.
#[test]
fn small_previews_average_what_they_cover() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut a = f.client();
    let one = window(&mut f, &mut a, "one", (640, 320), RED);
    for turned in [false, true] {
        let stripes: Vec<u32> = (0..640 * 320)
            .map(|i| if turned { i / 640 } else { i % 640 })
            .map(|at| if at % 8 < 4 { 0xffff_ffff } else { 0xff00_0000 })
            .collect();
        let buffer = a.buffer_of((640, 320), &stripes);
        one.surface.attach(Some(&buffer), 0, 0);
        one.surface.damage_buffer(0, 0, 640, 320);
        one.surface.commit();
        f.roundtrip(&mut a);
        let mut s = Switcher::new(&mut f, (600, 400));
        s.preview("one", (0.0, 0.0, 40.0, 20.0));
        s.commit(&mut f);
        let shot = s.shot(&mut f);
        for (x, y) in [(1, 1), (17, 9), (18, 10), (38, 18)] {
            let level = shot.pixel(x, y) & 0xff;
            assert!((0x78..=0x88).contains(&level), "{turned} {x},{y}: {level:x}");
        }
        s.host.layer_surface.destroy();
        s.host.surface.destroy();
        f.roundtrip(&mut s.c);
    }
}

#[test]
fn fractional_scales_have_whole_edges() {
    let mut f = Fixture::new(&["1280x800*1.5"]);
    let mut a = f.client();
    window(&mut f, &mut a, "one", (400, 200), RED);
    let mut s = Switcher::new(&mut f, (600, 400));
    // 67 to 333.5 across, and 33 to 166.5 down, in device pixels.
    let preview = s.preview("one", (44.667, 22.0, 177.667, 89.0));
    let region = s.c.region(&[(0, 0, 600, 400)], &[(60, 40, 33, 11)]);
    preview.preview.set_visible_region(Some(&region));
    s.commit(&mut f);
    let shot = s.shot(&mut f);
    for y in 0..180 {
        for x in 0..350 {
            let pixel = shot.pixel(x, y);
            assert!(pixel == RED || pixel == HOST, "{x},{y}: {pixel:x} is a mix");
        }
    }
    assert_eq!(shot.pixel(67, 100), RED);
    assert_eq!(shot.pixel(66, 100), HOST);
    assert_eq!(shot.pixel(100, 65), HOST, "cut out");
}

#[test]
fn a_negative_size_is_a_protocol_error() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut a = f.client();
    window(&mut f, &mut a, "one", (400, 200), RED);
    let mut s = Switcher::new(&mut f, (600, 400));
    s.preview("one", (0.0, 0.0, -1.0, 100.0));
    s.c.conn.flush().expect("flush");
    f.dispatch();
    let _ = s.c.queue.prepare_read().map(|g| g.read());
    let _ = s.c.queue.dispatch_pending(&mut s.c.state);
    let error = s.c.conn.protocol_error().expect("a protocol error");
    assert_eq!(error.object_interface, "reika_window_preview_v1");
    assert_eq!(error.code, 0);
}

#[test]
fn a_host_or_a_shell_that_goes_takes_its_previews_along() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut a = f.client();
    window(&mut f, &mut a, "one", (400, 200), RED);
    let mut s = Switcher::new(&mut f, (600, 400));
    let preview = s.preview("one", (0.0, 0.0, 400.0, 200.0));
    s.commit(&mut f);
    s.host.layer_surface.destroy();
    s.host.surface.destroy();
    f.roundtrip(&mut s.c);
    f.render();
    preview.place((0.0, 0.0, 10.0, 10.0));
    preview.preview.destroy();
    f.roundtrip(&mut s.c);

    let mut s = Switcher::new(&mut f, (600, 400));
    s.preview("one", (0.0, 0.0, 400.0, 200.0));
    s.commit(&mut f);
    drop(s);
    for _ in 0..5 {
        f.dispatch();
        f.render();
    }
    f.roundtrip(&mut a);
}

#[test]
fn nothing_is_previewed_while_the_session_is_locked() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut a = f.client();
    let one = window(&mut f, &mut a, "one", (400, 200), RED);
    let mut s = Switcher::new(&mut f, (600, 400));
    s.preview("one", (0.0, 0.0, 400.0, 200.0));
    s.commit(&mut f);
    let shown = f.window(&one);
    f.hide(&shown, Hidden::Minimized);
    let (_locker, _lock, _surfaces) = f.lock(BLUE);
    assert!(f.state.is_locked());
    f.render();
    let frames = a.frame(&one.surface);
    f.roundtrip(&mut a);
    f.render();
    f.roundtrip(&mut a);
    assert_eq!(frames.load(Ordering::SeqCst), 0);
    let shot = f
        .state
        .backend
        .headless()
        .expect("headless")
        .snapshot("HEADLESS-1")
        .expect("a picture");
    assert!(!shot.pixels.contains(&RED));
}
