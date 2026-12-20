// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Drag and drop, with windows that follow the drag
//! (`xdg_toplevel_drag_v1`): how browsers move tabs between windows.

mod common;

use common::{
    dragging::{DragEvent as E, Dragging},
    *,
};
use smithay::{
    backend::input::{ButtonState, InputTime},
    utils::{Logical, Point},
};
use wayland_client::Proxy;
use wayland_protocols::xdg::toplevel_drag::v1::client::xdg_toplevel_drag_v1::XdgToplevelDragV1;

const LEFT: u32 = 0x110;
const BLUE: u32 = 0xff33_6699;

fn button(f: &mut Fixture, state: ButtonState) {
    f.state.pointer_button(LEFT, state, InputTime::now());
}

fn drawn(f: &mut Fixture, c: &mut TestClient, w: &TestWindow, size: (i32, i32)) {
    f.roundtrip(c);
    c.ack_and_draw(w, Some(size), BLUE);
    f.roundtrip(c);
}

/// A window of a client whose content starts at `at`.
fn window_at(f: &mut Fixture, c: &mut TestClient, at: (i32, i32), size: (i32, i32)) -> TestWindow {
    let w = c.toplevel(true);
    drawn(f, c, &w, size);
    let window = f.window(&w);
    let loc = Point::from(at) - window.frame_offset();
    f.state.place(&window, loc);
    w
}

/// Where a window's content is.
fn content(f: &Fixture, w: &TestWindow) -> Point<i32, Logical> {
    f.frame_location(w).expect("a place") + f.window(w).frame_offset()
}

/// Presses on a window's content, and starts a drag that can move a window.
fn pressed(f: &mut Fixture, c: &mut TestClient, w: &TestWindow) -> (Dragging, XdgToplevelDragV1) {
    let at = content(f, w);
    f.move_pointer(at.x as f64 + 50.0, at.y as f64 + 10.0);
    button(f, ButtonState::Pressed);
    f.roundtrip(c);
    let dragging = c.drag_source();
    let drag = c.toplevel_drag(&dragging);
    c.start_drag(&dragging, &w.surface, c.state.pointer_serial);
    f.roundtrip(c);
    (dragging, drag)
}

/// Two windows of a browser, and a tab being dragged out of the first one:
/// a new window under the pointer.
struct Tab {
    f: Fixture,
    c: TestClient,
    first: TestWindow,
    second: TestWindow,
    tab: TestWindow,
    dragging: Dragging,
    drag: XdgToplevelDragV1,
}

const OFFSET: (i32, i32) = (30, 12);

fn torn_off(output: &str) -> Tab {
    let mut f = Fixture::new(&[output]);
    let mut c = f.client();
    let first = window_at(&mut f, &mut c, (100, 100), (400, 300));
    let second = window_at(&mut f, &mut c, (700, 100), (400, 300));
    let (dragging, drag) = pressed(&mut f, &mut c, &first);
    f.move_pointer(300.0, 600.0);
    f.roundtrip(&mut c);
    let tab = c.toplevel(true);
    drag.attach(&tab.toplevel, OFFSET.0, OFFSET.1);
    drawn(&mut f, &mut c, &tab, (300, 200));
    c.heard();
    Tab {
        f,
        c,
        first,
        second,
        tab,
        dragging,
        drag,
    }
}

impl Tab {
    /// The dragged window is where the pointer holds it.
    fn assert_held(&self) {
        let at = self.f.pointer_location().to_i32_round() - Point::from(OFFSET);
        assert_eq!(content(&self.f, &self.tab), at);
    }

    fn go(&mut self, x: f64, y: f64) {
        self.f.move_pointer(x, y);
        self.f.roundtrip(&mut self.c);
        // Its answer to what was offered.
        self.f.roundtrip(&mut self.c);
    }

    fn release(&mut self) {
        button(&mut self.f, ButtonState::Released);
        self.f.roundtrip(&mut self.c);
        self.f.roundtrip(&mut self.c);
    }
}

#[test]
fn a_torn_off_window_follows_the_pointer_and_stays_where_it_is_dropped() {
    for output in ["1920x1080", "1920x1080*1.5"] {
        let mut t = torn_off(output);
        t.assert_held();
        for at in [(350.0, 610.0), (500.0, 580.0)] {
            t.go(at.0, at.1);
            t.assert_held();
        }
        assert_eq!(t.f.windows().last(), Some(&t.f.window(&t.tab)), "on top");
        t.c.heard();
        t.release();
        t.assert_held();
        // Nothing took it, but this is a drop, not an end like Esc.
        assert_eq!(t.c.heard(), [E::DropPerformed, E::Cancelled]);
        let loc = content(&t.f, &t.tab);
        t.drag.destroy();
        t.go(900.0, 600.0);
        assert_eq!(content(&t.f, &t.tab), loc, "let go of");
        assert!(t.f.state.moving.is_none());
    }
}

#[test]
fn what_is_below_the_dragged_window_is_the_target() {
    let mut t = torn_off("1920x1080");
    t.go(750.0, 200.0);
    t.assert_held();
    assert_eq!(t.c.heard(), [E::Enter(t.second.surface.id().protocol_id())]);
    // Into the second window: the dragged one goes away.
    t.tab.decoration.as_ref().unwrap().destroy();
    t.tab.toplevel.destroy();
    t.tab.xdg_surface.destroy();
    t.tab.surface.destroy();
    t.f.roundtrip(&mut t.c);
    assert!(t.f.state.moving.is_none());
    assert_eq!(t.f.windows().len(), 2);
    // Out again, as a new window.
    t.go(650.0, 700.0);
    t.tab = t.c.toplevel(true);
    t.drag.attach(&t.tab.toplevel, OFFSET.0, OFFSET.1);
    drawn(&mut t.f, &mut t.c, &t.tab, (300, 200));
    t.assert_held();
    // And dropped in the first.
    t.go(200.0, 200.0);
    t.c.heard();
    t.release();
    assert_eq!(t.c.heard(), [E::Drop, E::DropPerformed, E::Leave, E::Finished]);
    assert_eq!(content(&t.f, &t.first), (100, 100).into());
}

#[test]
fn a_shown_window_can_be_dragged() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = window_at(&mut f, &mut c, (500, 300), (400, 300));
    let window = f.window(&w);
    f.state.maximize(&window);
    f.roundtrip(&mut c);
    c.ack_and_draw(&w, None, BLUE);
    f.roundtrip(&mut c);
    let (_dragging, drag) = pressed(&mut f, &mut c, &w);
    drag.attach(&w.toplevel, 50, 10);
    f.roundtrip(&mut c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(&mut c);
    f.move_pointer(700.0, 500.0);
    f.roundtrip(&mut c);
    assert!(!window.is_maximized());
    assert_eq!(content(&f, &w), (650, 490).into());
    assert_eq!(window.client_geometry().size, (400, 300).into());
}

#[test]
fn dropped_at_the_edge_it_snaps() {
    let mut t = torn_off("1920x1080");
    t.go(0.0, 540.0);
    assert!(t.f.state.snap_preview.is_some());
    t.release();
    assert!(t.f.state.snap_preview.is_none());
    assert!(t.f.window(&t.tab).data().snap.is_some());
}

#[test]
fn locking_ends_it_without_a_drop() {
    let mut t = torn_off("1920x1080");
    t.go(0.0, 540.0);
    t.c.heard();
    let _lock = t.f.lock(BLUE);
    t.f.roundtrip(&mut t.c);
    assert_eq!(t.c.heard(), [E::Cancelled]);
    assert!(t.f.state.moving.is_none() && t.f.state.snap_preview.is_none());
    assert!(t.f.window(&t.tab).data().snap.is_none());
}

#[test]
fn a_finger_drags_too() {
    let mut f = Fixture::new(&["1920x1080"]);
    f.state.set_touch_available(true);
    let mut c = f.client();
    let first = window_at(&mut f, &mut c, (100, 100), (400, 300));
    c.touch();
    f.roundtrip(&mut c);
    f.touch_down(0, (150.0, 110.0));
    f.roundtrip(&mut c);
    let Some(TouchEvent::Down { serial, .. }) = c.touch_events().last().cloned() else {
        panic!("no touch");
    };
    let dragging = c.drag_source();
    let drag = c.toplevel_drag(&dragging);
    c.start_drag(&dragging, &first.surface, serial);
    let tab = c.toplevel(true);
    drag.attach(&tab.toplevel, OFFSET.0, OFFSET.1);
    drawn(&mut f, &mut c, &tab, (300, 200));
    assert_eq!(content(&f, &tab), (120, 98).into());
    f.touch_move(0, (800.0, 600.0));
    f.roundtrip(&mut c);
    assert_eq!(content(&f, &tab), (770, 588).into());
    // The mouse does not move it.
    f.move_pointer(300.0, 300.0);
    assert_eq!(content(&f, &tab), (770, 588).into());
    c.heard();
    f.touch_up(0);
    f.roundtrip(&mut c);
    assert_eq!(c.heard(), [E::DropPerformed, E::Cancelled]);
    f.touch_down(0, (200.0, 800.0));
    assert_eq!(content(&f, &tab), (770, 588).into());
}

#[test]
fn a_program_that_ends_takes_its_drag_with_it() {
    let mut t = torn_off("1920x1080");
    drop(t.c);
    for _ in 0..3 {
        t.f.dispatch();
    }
    t.f.move_pointer(400.0, 400.0);
    button(&mut t.f, ButtonState::Released);
    t.f.dispatch();
    assert!(t.f.windows().is_empty() && t.f.state.moving.is_none());
    t.f.move_pointer(500.0, 400.0);
}

#[test]
fn a_window_that_gets_smaller_stays_under_the_pointer() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = window_at(&mut f, &mut c, (500, 300), (400, 300));
    let window = f.window(&w);
    f.state.maximize(&window);
    f.roundtrip(&mut c);
    c.ack_and_draw(&w, None, BLUE);
    f.roundtrip(&mut c);
    let (_dragging, drag) = pressed(&mut f, &mut c, &w);
    drag.attach(&w.toplevel, 1500, 10);
    f.roundtrip(&mut c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(&mut c);
    f.move_pointer(900.0, 500.0);
    assert_eq!(content(&f, &w), (900 - 399, 490).into());
}

/// Every drag without it is as before.
#[test]
fn an_ordinary_drag_drops_or_is_cancelled() {
    for taken in [true, false] {
        let mut f = Fixture::new(&["1920x1080"]);
        let mut c = f.client();
        let first = window_at(&mut f, &mut c, (100, 100), (400, 300));
        let second = window_at(&mut f, &mut c, (700, 100), (400, 300));
        f.move_pointer(200.0, 200.0);
        button(&mut f, ButtonState::Pressed);
        f.roundtrip(&mut c);
        let dragging = c.drag_source();
        c.start_drag(&dragging, &first.surface, c.state.pointer_serial);
        f.roundtrip(&mut c);
        let (x, y) = if taken { (800.0, 200.0) } else { (800.0, 800.0) };
        f.move_pointer(x, y);
        f.roundtrip(&mut c);
        f.roundtrip(&mut c);
        if taken {
            assert!(c.heard().contains(&E::Enter(second.surface.id().protocol_id())));
        }
        c.heard();
        button(&mut f, ButtonState::Released);
        f.roundtrip(&mut c);
        f.roundtrip(&mut c);
        let expected: &[E] = if taken {
            &[E::Drop, E::DropPerformed, E::Leave, E::Finished]
        } else {
            &[E::Cancelled]
        };
        assert_eq!(c.heard(), expected);
        assert_eq!(content(&f, &first), (100, 100).into());
    }
}

/// The protocol's errors, each with a client of its own.
#[test]
fn wrong_use_is_an_error() {
    for what in ["source twice", "attached twice", "destroyed early"] {
        let mut t = torn_off("1920x1080");
        match what {
            "source twice" => drop(t.c.toplevel_drag(&t.dragging)),
            "attached twice" => t.drag.attach(&t.second.toplevel, 0, 0),
            _ => t.drag.destroy(),
        }
        t.c.conn.flush().unwrap();
        for _ in 0..3 {
            t.f.dispatch();
        }
        assert!(t.f.windows().is_empty(), "{what}: not disconnected");
    }
}
