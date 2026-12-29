// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 2 M1 part 5: capturing outputs, windows, and the cursor.

mod common;

use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use common::{
    capture::{CaptureBuffer, CursorEvent, FrameEvents, Rect, TestFrame, TestSession},
    *,
};
use reika_comp::{
    Options,
    backend::headless,
    color::{Description, OutputColor},
    privilege::{Group, Trust},
};
use wayland_client::protocol::wl_shm::Format;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_frame_v1::FailureReason;
use wayland_protocols_wlr::output_power_management::v1::client::zwlr_output_power_v1::Mode;

const RED: u32 = 0xffff_0000;
const GREEN: u32 = 0xff00_ff00;
const BLUE: u32 = 0xff00_00ff;
const BLACK: u32 = 0xff00_0000;
const GLOBALS: [&str; 3] = [
    "ext_image_copy_capture_manager_v1",
    "ext_output_image_capture_source_manager_v1",
    "ext_foreign_toplevel_image_capture_source_manager_v1",
];

/// A window with a frame and a title, at a place.
fn window(
    f: &mut Fixture,
    c: &mut TestClient,
    title: &str,
    size: (i32, i32),
    color: u32,
    at: (i32, i32),
) -> TestWindow {
    let w = c.toplevel(true);
    w.toplevel.set_title(title.into());
    f.roundtrip(c);
    for _ in 0..2 {
        c.ack_and_draw(&w, Some(size), color);
        f.roundtrip(c);
    }
    f.state.place(&f.window(&w), at.into());
    f.state.after_round();
    w
}

/// Draws a window in another color, changing only a rectangle of it.
fn change(c: &TestClient, w: &TestWindow, size: (i32, i32), color: u32, (x, y, width, height): Rect) {
    let buffer = c.buffer(size, color);
    w.surface.attach(Some(&buffer), 0, 0);
    w.surface.damage_buffer(x, y, width, height);
    w.surface.commit();
}

/// What an output shows, drawn now.
fn shown(f: &mut Fixture, name: &str) -> Vec<u32> {
    f.render();
    f.state.backend.headless().unwrap().snapshot(name).unwrap().pixels
}

fn differ(a: &[u32], b: &[u32]) -> usize {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).filter(|(a, b)| a != b).count()
}

/// A requested frame, with its buffer.
fn request(c: &mut TestClient, session: &TestSession) -> (CaptureBuffer, TestFrame) {
    let buffer = c.capture_buffer(session);
    let frame = c.capture_into(session, &buffer.buffer);
    (buffer, frame)
}

fn failed(events: &FrameEvents, reason: FailureReason) {
    assert_eq!((events.ready, &events.failed[..]), (0, &[reason][..]));
}

#[test]
fn only_the_capture_privilege_shows_the_protocols() {
    let mut f = Fixture::new(&["800x600"]);
    for (trust, expected) in [
        (Trust::Direct(vec![Group::Capture]), true),
        (
            Trust::Direct(vec![
                Group::Windows,
                Group::Outputs,
                Group::Lock,
                Group::Clipboard,
            ]),
            false,
        ),
        (Trust::default(), false),
    ] {
        let c = f.client_with(trust.clone());
        for name in GLOBALS {
            let sees = c.state.globals.iter().any(|g| g.1 == name);
            assert_eq!(sees, expected, "{name} {trust:?}");
        }
    }
    let (server, client) = std::os::unix::net::UnixStream::pair().unwrap();
    f.state.insert_client(server, Trust::Sandboxed).unwrap();
    let c = f.connect(client);
    for name in GLOBALS {
        assert!(!c.state.globals.iter().any(|g| g.1 == name), "{name}");
    }
}

#[test]
fn outputs_are_captured_as_they_are_shown() {
    for outputs in [["1280x800", "800x600"], ["1280x800*1.5", "900x600*1.5"]] {
        let mut f = Fixture::new(&outputs);
        let mut a = f.client();
        window(&mut f, &mut a, "one", (300, 200), RED, (60, 60));
        let second = f.state.outputs()[1].clone();
        let left = f.state.space.output_geometry(&second).unwrap().loc.x;
        window(&mut f, &mut a, "two", (300, 200), GREEN, (left + 50, 60));
        let mut c = f.capture_client();

        for (i, name) in ["HEADLESS-1", "HEADLESS-2"].into_iter().enumerate() {
            // The cursor is on the other output, and then on this one.
            let other = [left + 20, 20][i];
            f.move_pointer(f64::from(other), 30.0);
            let without = shown(&mut f, name);
            let [plain, painted] = [false, true].map(|cursor| f.output_session(&mut c, i, cursor));
            for session in [&plain, &painted] {
                let (buffer, events) = f.capture(&mut c, session);
                assert_eq!(differ(&buffer.pixels(), &without), 0, "{outputs:?} {name}");
                let (w, h) = buffer.size;
                assert_eq!(events.damage, [(0, 0, w as i32, h as i32)], "all of it");
            }
            f.move_pointer(f64::from([20, left + 20][i]), 30.0);
            let with = shown(&mut f, name);
            assert!(differ(&with, &without) > 50, "the cursor shows");
            let (buffer, _) = f.capture(&mut c, &painted);
            assert_eq!(differ(&buffer.pixels(), &with), 0, "{outputs:?} {name}: once");
            let again = f.output_session(&mut c, i, false);
            let (buffer, _) = f.capture(&mut c, &again);
            assert_eq!(differ(&buffer.pixels(), &without), 0, "{outputs:?} {name}");
        }
    }
}

#[test]
fn formats_have_their_channels_in_order() {
    let mut f = Fixture::new(&["800x600"]);
    let mut a = f.client();
    window(&mut f, &mut a, "red", (200, 200), 0xffff_1020, (10, 10));
    window(&mut f, &mut a, "blue", (200, 200), 0xff10_20ff, (400, 10));
    // Half of the light, premultiplied.
    window(&mut f, &mut a, "half", (100, 100), 0x8040_2010, (10, 400));
    let mut c = f.capture_client();
    let session = f.output_session(&mut c, 0, false);
    assert_eq!(c.session(&session).shm, [Format::Xrgb8888, Format::Argb8888]);
    assert!(c.session(&session).dmabuf.is_empty() || std::env::var_os("REIKA_HEADLESS_GPU").is_some());

    for format in [Format::Xrgb8888, Format::Argb8888] {
        let session = f.output_session(&mut c, 0, false);
        let buffer = c.capture_buffer_with((800, 600), format);
        let frame = c.capture_into(&session, &buffer.buffer);
        assert_eq!(f.finish(&mut c, &frame).ready, 1);
        assert_eq!(buffer.pixel(100, 150), 0xffff_1020, "{format:?}");
        assert_eq!(buffer.pixel(500, 150), 0xff10_20ff, "{format:?}");
    }
    for (format, expected) in [(Format::Argb8888, 0x8040_2010), (Format::Xrgb8888, 0xff40_2010)] {
        let session = f.window_session(&mut c, "half", false);
        let buffer = c.capture_buffer_with((100, 100), format);
        let frame = c.capture_into(&session, &buffer.buffer);
        assert_eq!(f.finish(&mut c, &frame).ready, 1);
        assert_eq!(buffer.pixel(50, 50), expected, "{format:?}");
    }
}

#[test]
fn a_buffer_that_does_not_fit_fails_and_the_session_goes_on() {
    let mut f = Fixture::new(&["800x600"]);
    // A format that clients may use, but not for this.
    let xbgr = smithay::reexports::wayland_server::protocol::wl_shm::Format::Xbgr8888;
    f.state.shm_state.update_formats([xbgr]);
    let mut c = f.capture_client();
    let session = f.output_session(&mut c, 0, false);
    for (size, format) in [
        ((799, 600), Format::Xrgb8888),
        ((800, 599), Format::Xrgb8888),
        // Smithay lets larger ones through.
        ((801, 600), Format::Xrgb8888),
        ((800, 601), Format::Xrgb8888),
        ((800, 600), Format::Xbgr8888),
    ] {
        let buffer = c.capture_buffer_with(size, format);
        let frame = c.capture_into(&session, &buffer.buffer);
        failed(&f.finish(&mut c, &frame), FailureReason::BufferConstraints);
        assert!(buffer.is_untouched(), "{size:?} {format:?}");
        frame.frame.destroy();
    }
    assert_eq!(c.session(&session).stopped, 0);
    f.capture(&mut c, &session);
}

#[test]
fn captures_are_srgb_whatever_the_output_is() {
    let mut f = Fixture::new(&["800x600"]);
    let mut a = f.client();
    window(&mut f, &mut a, "one", (300, 200), 0xff33_6699, (60, 60));
    f.move_pointer(200.0, 150.0);
    let expected = shown(&mut f, "HEADLESS-1");
    let mut c = f.capture_client();
    let output = f.state.outputs()[0].clone();
    for (bit_depth, description) in [
        (8, Description::SRGB),
        (10, Description::SRGB),
        (8, Description::BT2100_PQ),
        (10, Description::BT2100_PQ),
    ] {
        let color = OutputColor {
            signal: description,
            blending: description,
            bit_depth,
            ..OutputColor::default()
        };
        f.state.set_output_color(&output, color);
        f.render();
        let session = f.output_session(&mut c, 0, true);
        let (buffer, _) = f.capture(&mut c, &session);
        for (got, want) in buffer.pixels().iter().zip(&expected) {
            for (g, w) in got.to_le_bytes().into_iter().zip(want.to_le_bytes()) {
                assert!(
                    g.abs_diff(w) <= 1,
                    "{bit_depth} {description:?}: {got:x} {want:x}"
                );
            }
        }
    }
}

#[test]
fn later_frames_wait_for_a_change_and_have_its_damage() {
    let mut f = Fixture::new(&["800x600", "800x600"]);
    let mut a = f.client();
    let w = window(&mut f, &mut a, "one", (200, 200), RED, (100, 100));
    let at = f.window(&w).frame_offset();
    f.render();
    let mut c = f.capture_client();
    let sessions = [false, false].map(|cursor| f.output_session(&mut c, 0, cursor));
    for session in &sessions {
        f.capture(&mut c, session);
    }

    // Nothing changes, also not when the output is drawn again.
    let (buffer, frame) = request(&mut c, &sessions[0]);
    assert!(f.waits(&mut c, &frame));
    f.render();
    f.move_pointer(1000.0, 30.0);
    assert!(f.waits(&mut c, &frame), "the cursor is not captured");
    assert!(buffer.is_untouched());

    // Two small changes: one session sees each by itself, and the other
    // both at once.
    change(&a, &w, (200, 200), GREEN, (10, 20, 30, 40));
    f.roundtrip(&mut a);
    let events = f.finish(&mut c, &frame);
    frame.frame.destroy();
    let covers = |events: &FrameEvents, (x, y, w, h): Rect| {
        let (x, y) = (100 + at.x + x, 100 + at.y + y);
        events
            .damage
            .iter()
            .any(|d| d.0 <= x && d.1 <= y && d.0 + d.2 >= x + w && d.1 + d.3 >= y + h)
    };
    let area = |events: &FrameEvents| events.damage.iter().map(|d| d.2 * d.3).sum::<i32>();
    assert!(covers(&events, (10, 20, 30, 40)), "{events:?}");
    assert!(area(&events) < 5_000, "{events:?}");
    let (x, y) = ((100 + at.x + 20) as u32, (100 + at.y + 30) as u32);
    assert_eq!(buffer.pixel(x, y), GREEN, "all of it is drawn");

    change(&a, &w, (200, 200), BLUE, (150, 150, 20, 20));
    f.roundtrip(&mut a);
    let (_, events) = f.capture(&mut c, &sessions[0]);
    assert!(covers(&events, (150, 150, 20, 20)) && !covers(&events, (10, 20, 30, 40)));
    let (_, events) = f.capture(&mut c, &sessions[1]);
    assert!(
        covers(&events, (150, 150, 20, 20)) && covers(&events, (10, 20, 30, 40)),
        "{events:?}"
    );
}

#[test]
fn captures_come_at_most_at_the_refresh_rate() {
    let mut f = Fixture::new(&["800x600@20"]);
    let mut a = f.client();
    let w = window(&mut f, &mut a, "one", (200, 200), RED, (100, 100));
    let mut c = f.capture_client();
    let session = f.output_session(&mut c, 0, false);
    f.capture(&mut c, &session);
    let start = Instant::now();
    let mut times = Vec::new();
    for i in 0..5 {
        let color = [GREEN, BLUE][i % 2];
        change(&a, &w, (200, 200), color, (0, 0, 200, 200));
        f.roundtrip(&mut a);
        // The last change is captured, too, although nothing follows it.
        let (buffer, events) = f.capture(&mut c, &session);
        assert_eq!(buffer.pixel(200, 250), color);
        times.push(events.time.unwrap());
    }
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(200), "{elapsed:?}");
    assert!(elapsed < Duration::from_millis(600), "{elapsed:?}");
    assert!(times.is_sorted(), "{times:?}");
}

#[test]
fn a_capture_that_came_too_early_wakes_the_event_loop() {
    let mut f = Fixture::new(&["800x600@10"]);
    let mut a = f.client();
    let w = window(&mut f, &mut a, "one", (200, 200), RED, (100, 100));
    f.render();
    let mut c = f.capture_client();
    let session = f.output_session(&mut c, 0, false);
    f.capture(&mut c, &session);
    let (_buffer, frame) = request(&mut c, &session);
    change(&a, &w, (200, 200), GREEN, (0, 0, 200, 200));
    f.roundtrip(&mut a);
    f.roundtrip(&mut c);
    assert!(!c.state.capture.frames[frame.index].is_done(), "too early");

    // Nothing else happens, and the event loop sleeps until something does
    // (here, for five seconds at most).
    let start = Instant::now();
    while !c.state.capture.frames[frame.index].is_done() {
        f.event_loop
            .dispatch(Some(Duration::from_secs(5)), &mut f.state)
            .unwrap();
        f.state.after_round();
        if let Some(guard) = c.queue.prepare_read() {
            let _ = guard.read();
        }
        c.queue.dispatch_pending(&mut c.state).unwrap();
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}

#[test]
fn a_window_is_captured_by_itself() {
    for (scale, name) in [("", "100 %"), ("*1.5", "150 %")] {
        let mut f = Fixture::new(&[&format!("1200x900{scale}")]);
        let mut a = f.client();
        let w = window(&mut f, &mut a, "below", (200, 100), RED, (100, 100));
        let popup = a.popup(&w, (20, 20), (50, 50));
        f.roundtrip(&mut a);
        a.draw_popup(&popup, BLUE);
        f.roundtrip(&mut a);
        window(&mut f, &mut a, "above", (200, 100), GREEN, (150, 120));
        f.move_pointer(700.0, 500.0);
        f.render();

        let mut c = f.capture_client();
        let session = f.window_session(&mut c, "below", true);
        let size = if scale.is_empty() { (200, 100) } else { (300, 150) };
        assert_eq!(c.session(&session).size, size, "{name}");
        let (buffer, _) = f.capture(&mut c, &session);
        assert!(
            buffer.pixels().iter().all(|p| *p == RED),
            "{name}: no frame, popup, or other window"
        );
    }
}

#[test]
fn a_window_with_shadows_of_its_own_is_cut_to_its_geometry() {
    let mut f = Fixture::new(&["800x600"]);
    let mut a = f.client();
    let w = a.toplevel(false);
    w.toplevel.set_title("shadows".into());
    f.roundtrip(&mut a);
    w.xdg_surface.set_window_geometry(10, 20, 100, 80);
    // Green, with red where the geometry is.
    let pixels: Vec<u32> = (0..120 * 120)
        .map(|i| match (i % 120, i / 120) {
            (10..110, 20..100) => RED,
            _ => GREEN,
        })
        .collect();
    let buffer = a.buffer_of((120, 120), &pixels);
    w.xdg_surface.ack_configure(a.events(&w).serial.unwrap());
    w.surface.attach(Some(&buffer), 0, 0);
    w.surface.commit();
    f.roundtrip(&mut a);
    let mut c = f.capture_client();
    let session = f.window_session(&mut c, "shadows", false);
    assert_eq!(c.session(&session).size, (100, 80));
    let (buffer, _) = f.capture(&mut c, &session);
    assert!(buffer.pixels().iter().all(|p| *p == RED));
}

#[test]
fn a_windows_cursor_is_painted_only_on_the_window() {
    let mut f = Fixture::new(&["800x600"]);
    let mut a = f.client();
    let w = window(&mut f, &mut a, "below", (200, 100), RED, (100, 100));
    let at = f.window(&w).frame_offset();
    window(&mut f, &mut a, "above", (100, 100), GREEN, (200, 100));
    let mut c = f.capture_client();
    let content = (f64::from(100 + at.x), f64::from(100 + at.y));
    for (pointer, painted) in [
        ((content.0 + 30.0, content.1 + 40.0), true),
        // Its title bar, and the window above it.
        ((content.0 + 30.0, content.1 - 5.0), false),
        ((content.0 + 150.0, content.1 + 40.0), false),
    ] {
        f.move_pointer(pointer.0, pointer.1);
        f.roundtrip(&mut a);
        let session = f.window_session(&mut c, "below", true);
        let (buffer, _) = f.capture(&mut c, &session);
        let pixels = buffer.pixels();
        let cursor: Vec<usize> = (0..pixels.len()).filter(|i| pixels[*i] != RED).collect();
        assert_eq!(!cursor.is_empty(), painted, "{pointer:?}");
        for i in cursor {
            let (x, y) = (i % 200, i / 200);
            assert!((25..60).contains(&x) && (35..70).contains(&y), "{x},{y}");
        }
        let session = f.window_session(&mut c, "below", false);
        let (buffer, _) = f.capture(&mut c, &session);
        assert!(buffer.pixels().iter().all(|p| *p == RED));
    }
}

#[test]
fn windows_that_are_not_drawn_keep_updating() {
    for how in Hidden::ALL {
        let mut f = Fixture::new(&["800x600"]);
        let mut a = f.client();
        let w = window(&mut f, &mut a, "hidden", (200, 100), RED, (100, 100));
        f.hide(&f.window(&w), how);
        let mut c = f.capture_client();
        let session = f.window_session(&mut c, "hidden", false);
        for color in [GREEN, BLUE, RED] {
            // It draws when it is told to, as programs do.
            let callback = a.frame(&w.surface);
            w.surface.commit();
            f.roundtrip(&mut a);
            let (buffer, frame) = request(&mut c, &session);
            f.exchange(&mut c, Duration::from_millis(60), |_| false);
            f.roundtrip(&mut a);
            assert_eq!(callback.load(Ordering::SeqCst), 1, "{how:?}");
            change(&a, &w, (200, 100), color, (0, 0, 200, 100));
            f.roundtrip(&mut a);
            if f.finish(&mut c, &frame).ready == 1 && buffer.pixel(5, 5) != color {
                // The first frame came before the change.
                frame.frame.destroy();
                let (buffer, _) = f.capture(&mut c, &session);
                assert_eq!(buffer.pixel(5, 5), color, "{how:?}");
            } else {
                frame.frame.destroy();
            }
        }
        f.assert_hidden(&f.window(&w), how);
    }
}

#[test]
fn without_a_capture_hidden_windows_get_no_frame_callbacks() {
    let mut f = Fixture::new(&["800x600"]);
    let mut a = f.client();
    let w = window(&mut f, &mut a, "hidden", (200, 100), RED, (100, 100));
    f.hide(&f.window(&w), Hidden::Minimized);
    let mut c = f.capture_client();
    let session = f.window_session(&mut c, "hidden", false);
    let callback = a.frame(&w.surface);
    w.surface.commit();
    f.roundtrip(&mut a);
    f.exchange(&mut c, Duration::from_millis(60), |_| false);
    f.roundtrip(&mut a);
    assert_eq!(callback.load(Ordering::SeqCst), 0, "no frame was asked for");
    f.capture(&mut c, &session);
    f.roundtrip(&mut a);
    assert_eq!(callback.load(Ordering::SeqCst), 1);
}

#[test]
fn a_new_size_is_told_before_the_next_frame() {
    let mut f = Fixture::new(&["800x600", "800x600*2"]);
    let mut a = f.client();
    let w = window(&mut f, &mut a, "one", (200, 100), RED, (100, 100));
    let mut c = f.capture_client();
    let session = f.window_session(&mut c, "one", false);
    f.capture(&mut c, &session);
    let (old, frame) = request(&mut c, &session);
    f.roundtrip(&mut c);
    change(&a, &w, (150, 120), GREEN, (0, 0, 150, 120));
    f.roundtrip(&mut a);
    failed(&f.finish(&mut c, &frame), FailureReason::BufferConstraints);
    frame.frame.destroy();
    assert!(old.is_untouched());
    assert_eq!(c.session(&session).sizes, [(200, 100), (150, 120)]);
    let (buffer, events) = f.capture(&mut c, &session);
    assert!(buffer.pixels().iter().all(|p| *p == GREEN));
    assert_eq!(events.damage, [(0, 0, 150, 120)], "a complete frame");

    // A frame made before the change, and requested after it: Smithay
    // checks it against the old size.
    let old = c.capture_buffer(&session);
    let frame = c.new_frame(&session);
    f.roundtrip(&mut c);
    f.state.place(&f.window(&w), (850, 50).into());
    f.exchange(&mut c, Duration::from_millis(30), |_| false);
    assert_eq!(c.session(&session).size, (300, 240), "at its output's scale");
    frame.frame.attach_buffer(&old.buffer);
    frame.frame.capture();
    failed(&f.finish(&mut c, &frame), FailureReason::BufferConstraints);
    assert!(old.is_untouched());
    frame.frame.destroy();
    f.capture(&mut c, &session);
}

#[test]
fn sessions_end_with_what_they_capture() {
    let mut f = Fixture::new(&["800x600", "800x600"]);
    let mut a = f.client();
    let w = window(&mut f, &mut a, "one", (200, 100), RED, (100, 100));
    let mut c = f.capture_client();
    let of_window = f.window_session(&mut c, "one", false);
    let of_output = f.output_session(&mut c, 1, false);
    let other = f.output_session(&mut c, 0, false);
    let source = f.window_source(&mut c, "one");
    let output_source = c.output_source(&c.state.outputs[1].clone());
    let mut frames = Vec::new();
    for session in [&of_window, &of_output] {
        f.capture(&mut c, session);
        frames.push(request(&mut c, session));
    }
    f.roundtrip(&mut c);

    w.decoration.as_ref().unwrap().destroy();
    w.toplevel.destroy();
    w.xdg_surface.destroy();
    w.surface.destroy();
    f.roundtrip(&mut a);
    headless::set_connected(&mut f.state, "HEADLESS-2", false);
    for ((buffer, frame), session) in frames.iter().zip([&of_window, &of_output]) {
        failed(&f.finish(&mut c, frame), FailureReason::Stopped);
        assert!(buffer.is_untouched());
        f.roundtrip(&mut c);
        assert_eq!(c.session(session).stopped, 1);
    }
    // Their sources are no good anymore.
    for source in [&source, &output_source] {
        let session = c.capture_session(source, false);
        f.roundtrip(&mut c);
        assert_eq!(
            (c.session(&session).stopped, c.session(&session).size),
            (1, (0, 0))
        );
    }
    assert_eq!(c.session(&other).stopped, 0);
    f.capture(&mut c, &other);
}

#[test]
fn clients_and_buffers_may_go_at_any_time() {
    let mut f = Fixture::new(&["800x600"]);
    let mut a = f.client();
    let w = window(&mut f, &mut a, "one", (200, 100), RED, (100, 100));
    let mut c = f.capture_client();

    // The buffer, while its frame waits.
    let session = f.output_session(&mut c, 0, false);
    f.capture(&mut c, &session);
    let (buffer, frame) = request(&mut c, &session);
    buffer.buffer.destroy();
    f.roundtrip(&mut c);
    change(&a, &w, (200, 100), GREEN, (0, 0, 200, 100));
    f.roundtrip(&mut a);
    failed(&f.finish(&mut c, &frame), FailureReason::BufferConstraints);
    assert!(buffer.is_untouched());
    frame.frame.destroy();
    f.capture(&mut c, &session);

    // The frame, and then the session before its frame.
    let (_buffer, frame) = request(&mut c, &session);
    frame.frame.destroy();
    f.roundtrip(&mut c);
    let (buffer, frame) = request(&mut c, &session);
    session.session.destroy();
    f.roundtrip(&mut c);
    change(&a, &w, (200, 100), BLUE, (0, 0, 200, 100));
    f.roundtrip(&mut a);
    f.exchange(&mut c, Duration::from_millis(50), |_| false);
    assert!(buffer.is_untouched());
    frame.frame.destroy();

    // The client, with a frame that waits.
    let session = f.output_session(&mut c, 0, false);
    f.capture(&mut c, &session);
    request(&mut c, &session);
    f.roundtrip(&mut c);
    drop(c);
    change(&a, &w, (200, 100), RED, (0, 0, 200, 100));
    f.roundtrip(&mut a);

    // A pool that is shorter than it says.
    let mut c = f.capture_client();
    let session = f.output_session(&mut c, 0, false);
    let buffer = c.capture_buffer(&session);
    buffer.truncate(4096);
    c.capture_into(&session, &buffer.buffer);
    let _ = c.conn.flush();
    for _ in 0..20 {
        f.dispatch();
    }
    let mut c = f.capture_client();
    let session = f.output_session(&mut c, 0, false);
    f.capture(&mut c, &session);
}

#[test]
fn locked_screenshots_fail_and_screencasts_turn_black_and_resume() {
    let mut f = Fixture::new(&["800x600"]);
    let mut a = f.client();
    let w = window(&mut f, &mut a, "one", (200, 100), RED, (100, 100));
    f.move_pointer(150.0, 160.0);
    let mut c = f.capture_client();
    let casts = [
        f.output_session(&mut c, 0, true),
        f.window_session(&mut c, "one", true),
    ];
    for session in &casts {
        f.capture(&mut c, session);
    }
    // One frame waits when it locks; the other comes later.
    f.exchange(&mut c, Duration::from_millis(30), |_| false);
    let waiting = request(&mut c, &casts[0]);
    f.roundtrip(&mut c);
    let mut locker = f.locker();
    let lock = locker.request_lock();
    f.roundtrip(&mut locker);

    // Also before `locked`, and with the lock surface.
    let later = request(&mut c, &casts[1]);
    for (buffer, frame) in [waiting, later] {
        let events = f.finish(&mut c, &frame);
        assert_eq!((events.ready, events.failed.len()), (1, 0), "a failure ends it");
        assert!(buffer.pixels().iter().all(|p| *p == BLACK), "no cursor, either");
        let (w, h) = buffer.size;
        assert_eq!(events.damage, [(0, 0, w as i32, h as i32)]);
        frame.frame.destroy();
    }
    locker.lock_surfaces(&mut f, &lock, GREEN);
    f.render();
    f.roundtrip(&mut locker);
    assert_eq!(locker.state.lock.events, ["locked"]);

    let held = casts.each_ref().map(|session| request(&mut c, session));
    change(&a, &w, (200, 100), BLUE, (0, 0, 200, 100));
    f.roundtrip(&mut a);
    f.nudge_pointer(5.0, 5.0);
    for (buffer, frame) in &held {
        assert!(f.waits(&mut c, frame), "one black frame is enough");
        assert!(buffer.is_untouched());
    }
    // New ones, and ones that never had a frame, for both kinds.
    let new = [
        f.output_session(&mut c, 0, false),
        f.window_session(&mut c, "one", false),
    ];
    for session in &new {
        let (buffer, frame) = request(&mut c, session);
        failed(&f.finish(&mut c, &frame), FailureReason::Unknown);
        assert!(buffer.is_untouched());
        frame.frame.destroy();
    }

    // Nothing changes but the lock.
    lock.unlock_and_destroy();
    f.roundtrip(&mut locker);
    for ((buffer, frame), session) in held.iter().zip(&casts) {
        let events = f.finish(&mut c, frame);
        let (w, h) = buffer.size;
        assert_eq!(events.damage, [(0, 0, w as i32, h as i32)], "complete");
        assert!(buffer.pixels().contains(&BLUE));
        assert!(!buffer.pixels().contains(&GREEN));
        assert_eq!(c.session(session).stopped, 0);
        frame.frame.destroy();
    }
    for session in &new {
        let (buffer, _) = f.capture(&mut c, session);
        assert!(buffer.pixels().contains(&BLUE));
    }
}

#[test]
fn outputs_that_are_off_or_held_wait() {
    let options = Options {
        settle: Some(Duration::from_secs(60)),
        ..Default::default()
    };
    let mut f = Fixture::with_options(&["800x600", "800x600"], options);
    let mut a = f.client();
    let w = window(&mut f, &mut a, "one", (200, 100), RED, (1300, 100));
    let mut c = f.capture_client();
    let cast = f.output_session(&mut c, 1, false);
    let of_window = f.window_session(&mut c, "one", false);
    f.capture(&mut c, &cast);
    f.capture(&mut c, &of_window);
    let (mut p, controls) = f.power_client();
    controls[1].set_mode(Mode::Off);
    f.roundtrip(&mut p);

    let (mut buffer, mut frame) = request(&mut c, &cast);
    f.roundtrip(&mut c);
    let mut color = GREEN;
    for held in [false, true] {
        let new = f.output_session(&mut c, 1, false);
        let (untouched, first) = request(&mut c, &new);
        failed(&f.finish(&mut c, &first), FailureReason::Unknown);
        assert!(untouched.is_untouched(), "held: {held}");
        change(&a, &w, (200, 100), color, (0, 0, 200, 100));
        f.roundtrip(&mut a);
        assert!(f.waits(&mut c, &frame), "held: {held}");
        assert!(buffer.is_untouched());
        // Its windows are captured, and go on drawing. (This one's shadow
        // does not reach the other output.)
        let callback = a.frame(&w.surface);
        f.roundtrip(&mut a);
        let (of, asked) = request(&mut c, &of_window);
        f.finish(&mut c, &asked);
        assert_eq!(of.pixel(5, 5), color, "held: {held}");
        asked.frame.destroy();
        f.roundtrip(&mut a);
        assert_eq!(callback.load(Ordering::SeqCst), 1, "held: {held}");
        if !held {
            // It comes once the output is on.
            f.nudge_pointer(1.0, 0.0);
            assert_eq!(f.finish(&mut c, &frame).ready, 1);
            assert!(buffer.pixels().contains(&color));
            frame.frame.destroy();
            (buffer, frame) = request(&mut c, &cast);
            f.roundtrip(&mut c);
            headless::set_connected(&mut f.state, "HEADLESS-2", false);
            assert!(f.state.backend.is_held(&f.state.outputs()[1]));
            color = BLUE;
        }
    }
    headless::set_connected(&mut f.state, "HEADLESS-2", true);
    assert_eq!(f.finish(&mut c, &frame).ready, 1);
    assert!(buffer.pixels().contains(&BLUE));
    assert_eq!(c.session(&cast).stopped, 0);
}

#[test]
fn cursor_sessions_follow_the_cursor() {
    for (spec, scale) in [("800x600", 1), ("1600x1200*2", 2)] {
        let mut f = Fixture::new(&[spec, "800x600"]);
        let mut c = f.capture_client();
        f.move_pointer(900.0, 50.0);
        let source = c.output_source(&c.state.outputs[0].clone());
        let (_cursor, index, session) = c.cursor_session(&source);
        f.roundtrip(&mut c);
        assert_eq!(c.state.capture.cursors[index], []);
        let (buffer, frame) = request(&mut c, &session);
        assert!(f.waits(&mut c, &frame), "the cursor is elsewhere");
        assert!(buffer.is_untouched());

        f.move_pointer(100.0, 50.0);
        f.exchange(&mut c, Duration::from_millis(30), |_| false);
        // The built-in arrow's hotspot.
        let hotspot = CursorEvent::Hotspot(2 * scale, if scale == 1 { 1 } else { 3 });
        let position = CursorEvent::Position(100 * scale, 50 * scale);
        let events = c.state.capture.cursors[index].clone();
        assert_eq!(events, [CursorEvent::Enter, hotspot, position], "{spec}");

        // Its image is the same size as the nominal one.
        assert_eq!(c.session(&session).size, (24 * scale as u32, 24 * scale as u32));
        assert_eq!(f.finish(&mut c, &frame).ready, 1);
        frame.frame.destroy();
        let argb = c.capture_buffer_with(c.session(&session).size, Format::Argb8888);
        let frame = c.capture_into(&session, &argb.buffer);
        assert!(f.waits(&mut c, &frame), "the same image");

        // Moving it is not a new image.
        f.move_pointer(110.0, 50.0);
        assert!(f.waits(&mut c, &frame));
        let moved = CursorEvent::Position(110 * scale, 50 * scale);
        assert_eq!(c.state.capture.cursors[index][3..], [moved]);

        f.move_pointer(900.0, 50.0);
        f.exchange(&mut c, Duration::from_millis(30), |_| false);
        assert_eq!(c.state.capture.cursors[index][4..], [CursorEvent::Leave]);
        // Locked, it is nowhere.
        f.move_pointer(100.0, 50.0);
        f.exchange(&mut c, Duration::from_millis(30), |_| false);
        assert_eq!(c.state.capture.cursors[index].len(), 8);
        f.lock(GREEN);
        f.exchange(&mut c, Duration::from_millis(30), |_| false);
        assert_eq!(c.state.capture.cursors[index][8..], [CursorEvent::Leave]);
        assert!(argb.is_untouched());
    }
}

/// Smithay made no object for the second request, and the compositor
/// panicked (fixed in the fork).
#[test]
fn a_second_session_for_a_cursor_is_a_protocol_error() {
    let mut f = Fixture::new(&["800x600"]);
    let mut c = f.capture_client();
    let source = c.output_source(&c.state.outputs[0].clone());
    let (cursor, _, session) = c.cursor_session(&source);
    f.roundtrip(&mut c);
    cursor.get_capture_session(&c.qh, session.index);
    c.conn.flush().unwrap();
    for _ in 0..20 {
        f.dispatch();
        if let Some(guard) = c.queue.prepare_read() {
            let _ = guard.read();
        }
    }
    let error = c.conn.protocol_error().expect("a protocol error");
    assert_eq!(error.object_interface, "ext_image_copy_capture_cursor_session_v1");
    assert_eq!(error.code, 1, "duplicate_session");

    let mut other = f.capture_client();
    let session = f.output_session(&mut other, 0, false);
    f.capture(&mut other, &session);
}

#[test]
fn a_programs_cursor_image_is_captured() {
    let mut f = Fixture::new(&["800x600"]);
    let mut a = f.client();
    let w = window(&mut f, &mut a, "one", (300, 300), RED, (100, 100));
    f.move_pointer(200.0, 250.0);
    f.roundtrip(&mut a);
    let image = a.state.compositor().create_surface(&a.qh, ());
    let draw = |a: &TestClient, size: (i32, i32), color, hotspot: (i32, i32)| {
        let serial = a.state.pointer_serial;
        let pointer = a.state.pointer.as_ref().unwrap();
        pointer.set_cursor(serial, Some(&image), hotspot.0, hotspot.1);
        image.attach(Some(&a.buffer(size, color)), 0, 0);
        image.damage_buffer(0, 0, size.0, size.1);
        image.commit();
    };
    draw(&a, (16, 12), 0x8000_8000, (5, 6));
    f.roundtrip(&mut a);

    let mut c = f.capture_client();
    let source = f.window_source(&mut c, "one");
    let (_cursor, index, session) = c.cursor_session(&source);
    f.exchange(&mut c, Duration::from_millis(30), |_| false);
    let at = f.window(&w).frame_offset();
    let position = CursorEvent::Position(100 - at.x, 150 - at.y);
    let events = c.state.capture.cursors[index].clone();
    assert_eq!(events, [CursorEvent::Enter, CursorEvent::Hotspot(5, 6), position]);
    assert_eq!(c.session(&session).size, (16, 12));
    let buffer = c.capture_buffer_with((16, 12), Format::Argb8888);
    let frame = c.capture_into(&session, &buffer.buffer);
    assert_eq!(f.finish(&mut c, &frame).ready, 1);
    assert!(buffer.pixels().iter().all(|p| *p == 0x8000_8000));
    frame.frame.destroy();

    // Another image and hotspot, and then another size.
    let (buffer, frame) = request(&mut c, &session);
    f.roundtrip(&mut c);
    draw(&a, (16, 12), BLUE, (1, 2));
    f.roundtrip(&mut a);
    assert_eq!(f.finish(&mut c, &frame).ready, 1);
    frame.frame.destroy();
    assert!(buffer.pixels().iter().all(|p| *p == BLUE));
    let events = &c.state.capture.cursors[index][3..];
    assert_eq!(events, [CursorEvent::Hotspot(1, 2)]);
    draw(&a, (20, 20), GREEN, (1, 2));
    f.roundtrip(&mut a);
    f.exchange(&mut c, Duration::from_millis(30), |_| false);
    assert_eq!(c.session(&session).size, (20, 20));
    let (buffer, _) = f.capture(&mut c, &session);
    assert!(buffer.pixels().iter().all(|p| *p == GREEN));
}

/// On a GPU only: `REIKA_HEADLESS_GPU=1`. Software rendering has no render
/// node. Only opens that node, and reads the buffer from memory, as another
/// program would.
#[test]
fn dmabufs_are_captured_into() {
    use smithay::{
        backend::{
            allocator::{
                Allocator, Buffer, Fourcc, Modifier,
                dmabuf::{AsDmabuf, DmabufMappingMode, DmabufSyncFlags},
                gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            },
            drm::{DrmNode, NodeType},
        },
        reexports::gbm::Device,
    };
    if std::env::var_os("REIKA_HEADLESS_GPU").is_none_or(|v| v != "1") {
        return;
    }
    let mut f = Fixture::new(&["800x600"]);
    let mut a = f.client();
    let w = window(&mut f, &mut a, "red", (300, 200), 0xffff_1020, (60, 20));
    window(&mut f, &mut a, "blue", (200, 100), 0xff10_20ff, (500, 400));
    f.move_pointer(400.0, 300.0);
    let mut c = f.capture_client();
    let session = f.output_session(&mut c, 0, true);
    let events = c.session(&session).clone();
    let device = events.device.expect("a render node");
    let device = u64::from_ne_bytes(device.try_into().unwrap());
    let node = DrmNode::from_dev_id(device).unwrap();
    let path = node.dev_path_with_type(NodeType::Render).expect("a path");
    assert!(path.to_str().unwrap().contains("renderD"), "{path:?}");
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let gbm: GbmDevice<std::fs::File> = Device::new(file).unwrap();
    let mut allocator = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING);

    let codes: Vec<u32> = events.dmabuf.iter().map(|d| d.0).collect();
    assert_eq!(codes, [Fourcc::Xrgb8888 as u32, Fourcc::Argb8888 as u32]);
    // Linear to be read from memory, and whatever the driver likes best.
    let all: Vec<Modifier> = events.dmabuf[0].1.iter().map(|m| Modifier::from(*m)).collect();
    assert!(all.contains(&Modifier::Linear), "{all:?}");
    let choices = [vec![Modifier::Linear], all];
    for (i, modifiers) in choices.into_iter().enumerate() {
        let buffer = allocator
            .create_buffer(800, 600, Fourcc::Xrgb8888, &modifiers)
            .unwrap();
        let dmabuf = buffer.export().unwrap();
        let wl_buffer = c.dmabuf(&dmabuf);
        let frame = c.capture_into(&session, &wl_buffer);
        let done = f.finish(&mut c, &frame);
        assert_eq!((done.ready, done.failed.len()), (1, 0), "{:?}", dmabuf.format());
        frame.frame.destroy();
        if i == 0 {
            let expected = shown(&mut f, "HEADLESS-1");
            let stride = dmabuf.strides().next().unwrap() as usize;
            dmabuf
                .sync_plane(0, DmabufSyncFlags::START | DmabufSyncFlags::READ)
                .unwrap();
            let map = dmabuf.map_plane(0, DmabufMappingMode::READ).unwrap();
            // Safety: the mapping is as long as it says, and nothing writes
            // to the buffer now.
            let bytes = unsafe { std::slice::from_raw_parts(map.ptr().cast::<u8>(), map.length()) };
            let pixels: Vec<u32> = bytes
                .chunks(stride)
                .take(600)
                .flat_map(|row| row[..800 * 4].as_chunks::<4>().0)
                .map(|p| u32::from_le_bytes(*p) | 0xff00_0000)
                .collect();
            dmabuf
                .sync_plane(0, DmabufSyncFlags::END | DmabufSyncFlags::READ)
                .unwrap();
            assert!(pixels.contains(&0xffff_1020) && pixels.contains(&0xff10_20ff));
            assert_eq!(
                differ(&pixels, &expected),
                0,
                "the right way up, in the right colors"
            );
        }
        change(&a, &w, (300, 200), GREEN, (0, 0, 300, 200));
        f.roundtrip(&mut a);
    }

    // One that is too large.
    let buffer = allocator
        .create_buffer(832, 600, Fourcc::Xrgb8888, &[Modifier::Linear])
        .unwrap();
    let wl_buffer = c.dmabuf(&buffer.export().unwrap());
    let frame = c.capture_into(&session, &wl_buffer);
    failed(&f.finish(&mut c, &frame), FailureReason::BufferConstraints);
}
