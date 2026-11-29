// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 2 M1: presentation feedback (`wp_presentation`). The KMS part, the
//! kernel's times and flags, is checked on the hardware.

mod common;

use std::{sync::atomic::Ordering, time::Duration};

use common::{lock::TestLockSurface, presentation::Presented, *};
use reika_comp::{
    Options,
    backend::headless,
    outputs::Vrr,
    presentation,
    reika_config::{Layers, write_atomic},
    render,
};
use smithay::{
    backend::renderer::element::{RenderElementPresentationState, RenderElementState, RenderElementStates},
    desktop::PopupManager,
    output::Output,
    reexports::wayland_server::protocol::wl_surface::WlSurface as ServerSurface,
    wayland::presentation::Refresh,
};
use wayland_client::{Proxy, protocol::wl_surface::WlSurface};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::WpPresentation, wp_presentation_feedback::Kind,
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
};

const RED: u32 = 0xffff_0000;
const GREEN: u32 = 0xff00_ff00;
const SIZE: (i32, i32) = (400, 300);
/// One frame at 60 Hz, nanoseconds.
const FRAME: u32 = 16_666_666;
const TWO_OUTPUTS: [&str; 2] = ["1280x800", "1280x800@120"];

struct Program {
    f: Fixture,
    c: TestClient,
    p: WpPresentation,
    w: TestWindow,
}

/// A fixture, and a program with a window at (100, 100), all of it drawn.
fn program_on(mut f: Fixture, version: u32) -> Program {
    let mut c = f.client();
    let p = c.presentation(version);
    let w = window(&mut f, &mut c, (100, 100));
    f.render();
    f.roundtrip(&mut c);
    Program { f, c, p, w }
}

fn program(outputs: &[&str]) -> Program {
    program_on(Fixture::new(outputs), 2)
}

fn window(f: &mut Fixture, c: &mut TestClient, at: (i32, i32)) -> TestWindow {
    let w = c.toplevel(true);
    f.roundtrip(c);
    for _ in 0..2 {
        c.ack_and_draw(&w, Some(SIZE), RED);
        f.roundtrip(c);
    }
    f.state.place(&f.window(&w), at.into());
    w
}

impl Program {
    /// Draws on a surface, and asks for feedback for that.
    fn draw(&mut self, surface: &WlSurface, size: (i32, i32)) -> usize {
        let index = self.c.feedback(&self.p, surface);
        self.c.draw(surface, size, GREEN);
        self.f.roundtrip(&mut self.c);
        index
    }

    fn draw_window(&mut self) -> usize {
        self.draw(&self.w.surface.clone(), SIZE)
    }

    fn render(&mut self) {
        self.f.render();
        self.f.roundtrip(&mut self.c);
    }

    /// The output that draws what is drawn on a surface now.
    #[track_caller]
    fn output_of(&mut self, surface: &WlSurface, size: (i32, i32)) -> usize {
        let index = self.draw(surface, size);
        assert_eq!(self.c.answer(index), None, "not before it is shown");
        self.render();
        self.output(&self.c.presented(index))
    }

    #[track_caller]
    fn output(&self, presented: &Presented) -> usize {
        let [output] = presented.outputs[..] else {
            panic!("not one output: {presented:?}");
        };
        let mut outputs = self.c.state.outputs.iter();
        let index = outputs.position(|o| o.id().protocol_id() == output);
        index.expect("an output of the client")
    }

    fn server_surface(&self) -> ServerSurface {
        self.f.window(&self.w).wl_surface().unwrap()
    }
}

// What is presented.

#[test]
fn each_shown_frame_is_presented_once() {
    let mut t = program(&["1280x800"]);
    assert_eq!(t.c.state.presentation.clock, Some(libc_monotonic()));
    let mut last = presentation::now();
    for _ in 0..3 {
        let index = t.draw_window();
        assert_eq!(t.c.answer(index), None, "not before it is shown");
        let before = presentation::now();
        t.render();
        let shown = t.c.presented(index);
        assert_eq!(t.output(&shown), 0);
        assert!(shown.time > last && shown.time >= before && shown.time <= presentation::now());
        last = shown.time;
        // No clock or vertical sync of the hardware, and no counter.
        let expected = (FRAME, 0, Kind::empty());
        assert_eq!((shown.refresh, shown.sequence, shown.flags), expected);
        // Later frames do not answer again.
        t.draw_window();
        t.render();
        t.c.presented(index);
    }
}

fn libc_monotonic() -> u32 {
    libc::CLOCK_MONOTONIC as u32
}

#[test]
fn only_surfaces_that_asked_are_looked_at() {
    let mut t = program(&["1280x800"]);
    t.c.draw(&t.w.surface, SIZE, GREEN);
    t.f.roundtrip(&mut t.c);
    assert!(t.f.state.presentation.waiting.is_empty());
    for _ in 0..3 {
        t.draw_window();
        assert_eq!(t.f.state.presentation.waiting.len(), 1);
    }
    t.render();
    assert!(t.f.state.presentation.waiting.is_empty());
}

#[test]
fn several_requests_for_one_commit_are_all_answered() {
    let mut t = program(&["1280x800"]);
    let surface = t.w.surface.clone();
    let first = t.c.feedback(&t.p, &surface);
    let second = t.draw_window();
    t.render();
    assert_eq!(t.c.presented(first), t.c.presented(second));
}

#[test]
fn contents_that_change_nothing_wait_for_the_next_frame() {
    let mut t = program(&["1280x800"]);
    let surface = t.w.surface.clone();
    let index = t.c.feedback(&t.p, &surface);
    surface.commit();
    t.f.roundtrip(&mut t.c);
    for _ in 0..3 {
        t.render();
        assert_eq!(t.c.answer(index), None, "no frame was shown");
    }
    // Any other change brings a frame.
    t.f.move_pointer(700.0, 700.0);
    t.render();
    t.c.presented(index);
}

#[test]
fn every_kind_of_surface_is_answered() {
    let mut t = program(&TWO_OUTPUTS);
    t.f.state.place(&t.f.window(&t.w), (1400, 100).into());
    let window = t.w.surface.clone();
    assert_eq!(t.output_of(&window, SIZE), 1, "a window");

    let menu = t.c.popup(&t.w, (20, 20), (100, 80));
    t.f.roundtrip(&mut t.c);
    t.c.draw_popup(&menu, RED);
    t.f.roundtrip(&mut t.c);
    assert_eq!(t.output_of(&menu.surface, (100, 80)), 1, "a popup");

    let panel =
        t.c.layer(Layer::Top, Anchor::Top, (600, 40), 0, KeyboardInteractivity::None);
    t.f.roundtrip(&mut t.c);
    t.c.draw_layer(&panel, RED);
    t.f.roundtrip(&mut t.c);
    let at = t.output_of(&panel.surface, (600, 40));
    let on = |o: &Output| smithay::desktop::layer_map_for_output(o).layers().count();
    assert_eq!(on(&t.f.state.outputs()[at]), 1, "a panel");

    t.f.move_pointer(1500.0, 300.0);
    t.f.roundtrip(&mut t.c);
    let cursor = t.c.state.compositor().create_surface(&t.c.qh, ());
    let pointer = t.c.state.pointer.clone().unwrap();
    pointer.set_cursor(t.c.state.pointer_serial, Some(&cursor), 0, 0);
    assert_eq!(t.output_of(&cursor, (16, 16)), 1, "a cursor");
    let (part, subsurface) = t.c.subsurface(&cursor, (4, 4));
    subsurface.set_desync();
    cursor.commit();
    assert_eq!(t.output_of(&part, (8, 8)), 1, "a part of a cursor");

    // It follows the pointer, or the finger that drags.
    t.f.state.dnd_icon = Some(t.server_surface());
    assert_eq!(t.output_of(&window, SIZE), 1, "a drag icon");
    let finger = Some(0).into();
    t.f.state.dnd_touch = Some(finger);
    t.f.state.touch_points.insert(finger, (300.0, 300.0).into());
    assert_eq!(t.output_of(&window, SIZE), 0, "a drag icon by touch");
}

#[test]
fn subsurfaces_are_answered_when_their_parent_applies_them() {
    let mut t = program(&["1280x800"]);
    let parent = t.w.surface.clone();
    let (surface, subsurface) = t.c.subsurface(&parent, (10, 10));
    let index = t.draw(&surface, (50, 50));
    t.render();
    assert_eq!(t.c.answer(index), None, "waits for its parent");
    let both = t.draw_window();
    t.render();
    assert_eq!(t.c.presented(index).time, t.c.presented(both).time);

    subsurface.set_desync();
    parent.commit();
    assert_eq!(t.output_of(&surface, (50, 50)), 0);
}

// Which output answers.

#[test]
fn a_surface_is_answered_by_the_output_it_is_mostly_on() {
    let mut t = program(&TWO_OUTPUTS);
    let window = t.f.window(&t.w);
    let surface = t.w.surface.clone();
    // The frame is 402 wide: the outputs meet at 1280.
    for (x, output) in [(1180, 1), (980, 0), (1080, 1), (1078, 0)] {
        t.f.state.place(&window, (x, 100).into());
        assert_eq!(t.output_of(&surface, SIZE), output, "at {x}");
    }
    let index = t.draw_window();
    t.render();
    assert_eq!(t.c.presented(index).refresh, FRAME);
    t.f.state.place(&window, (1180, 100).into());
    let index = t.draw_window();
    t.render();
    assert_eq!(t.c.presented(index).refresh, FRAME / 2);

    // A popup may be mostly on another output than its window.
    t.f.state.place(&window, (900, 100).into());
    let menu = t.c.popup(&t.w, (370, 20), (300, 80));
    t.f.roundtrip(&mut t.c);
    t.c.draw_popup(&menu, RED);
    t.f.roundtrip(&mut t.c);
    let (root, of_menu) = (t.server_surface(), (300, 80));
    let (_, offset) = PopupManager::popups_for_surface(&root).next().unwrap();
    assert!(901 + offset.x + 150 > 1280, "{offset:?}");
    assert_eq!(t.output_of(&menu.surface, of_menu), 1);
    assert_eq!(t.output_of(&surface, SIZE), 0);
}

/// Which outputs' frames bring a window's frame callback. Outputs other
/// than its own only do when there was none for a second.
fn frame_callbacks(t: &mut Program) -> Vec<bool> {
    let mut answers = Vec::new();
    for output in t.f.state.outputs() {
        // Not overdue.
        t.c.frame(&t.w.surface);
        t.f.roundtrip(&mut t.c);
        t.render();
        let frame = t.c.frame(&t.w.surface);
        t.f.roundtrip(&mut t.c);
        render::send_frames(&t.f.state, &output);
        t.f.roundtrip(&mut t.c);
        answers.push(frame.load(Ordering::SeqCst) == 1);
        t.render();
        assert_eq!(frame.load(Ordering::SeqCst), 1, "once every output was drawn");
    }
    answers
}

/// A window on two outputs got frame callbacks from both, and drew twice as
/// often: mpv played its video too fast, and half of it was discarded.
#[test]
fn a_window_on_two_outputs_draws_at_the_pace_of_one() {
    let mut t = program(&TWO_OUTPUTS);
    let window = t.f.window(&t.w);
    for (x, expected) in [
        (100, [true, false]),
        (980, [true, false]),
        (1180, [false, true]),
        (1400, [false, true]),
        // Only its shadow is on the other one.
        (870, [true, false]),
        (1290, [false, true]),
    ] {
        t.f.state.place(&window, (x, 100).into());
        t.f.state.after_round();
        assert_eq!(frame_callbacks(&mut t), expected, "at {x}");
        let own = usize::from(expected[1]);
        assert_eq!(t.output_of(&t.w.surface.clone(), SIZE), own, "at {x}");
    }

    // Its popups follow it, wherever they are.
    t.f.state.place(&window, (900, 100).into());
    let menu = t.c.popup(&t.w, (370, 20), (300, 80));
    t.f.roundtrip(&mut t.c);
    t.c.draw_popup(&menu, RED);
    t.f.roundtrip(&mut t.c);
    t.render();
    for (output, expected) in t.f.state.outputs().iter().zip([1, 0]) {
        let frame = t.c.frame(&menu.surface);
        t.f.roundtrip(&mut t.c);
        render::send_frames(&t.f.state, output);
        t.f.roundtrip(&mut t.c);
        assert_eq!(frame.load(Ordering::SeqCst), expected);
        t.render();
    }
}

#[test]
fn outputs_that_show_nothing_do_not_set_the_pace() {
    let options = Options {
        settle: Some(Duration::from_secs(60)),
        ..Default::default()
    };
    let mut t = program_on(Fixture::with_options(&TWO_OUTPUTS, options), 2);
    // Mostly on the first output.
    t.f.state.place(&t.f.window(&t.w), (980, 100).into());
    let surface = t.w.surface.clone();
    assert_eq!(t.output_of(&surface, SIZE), 0);
    let first = t.f.state.outputs().remove(0);

    let second_only = |t: &mut Program, case: &str| {
        let frames = || t.c.frame(&t.w.surface);
        let frame = frames();
        t.f.roundtrip(&mut t.c);
        t.render();
        assert_eq!(frame.load(Ordering::SeqCst), 1, "{case}");
        let surface = t.w.surface.clone();
        assert_eq!(t.output_of(&surface, SIZE), 1, "{case}");
    };
    assert!(t.f.state.set_power(&first, false));
    t.f.roundtrip(&mut t.c);
    second_only(&mut t, "off");
    assert!(t.f.state.set_power(&first, true));
    t.f.roundtrip(&mut t.c);
    assert_eq!(t.output_of(&surface, SIZE), 0);
    headless::set_connected(&mut t.f.state, "HEADLESS-1", false);
    assert!(t.f.state.backend.is_held(&first));
    t.f.roundtrip(&mut t.c);
    second_only(&mut t, "held");
    headless::set_connected(&mut t.f.state, "HEADLESS-1", true);
    t.f.roundtrip(&mut t.c);
    assert_eq!(t.output_of(&surface, SIZE), 0);
}

// What is discarded.

#[test]
fn replaced_contents_are_discarded() {
    let mut t = program(&["1280x800"]);
    let replaced = t.draw_window();
    let shown = t.draw_window();
    assert_eq!(t.c.answer(replaced), Some(None));
    t.render();
    t.c.presented(shown);
    t.c.answer(replaced);
}

#[test]
fn what_no_frame_shows_is_discarded_at_once() {
    for how in Hidden::ALL {
        let mut t = program(&["1280x800"]);
        let window = t.f.window(&t.w);
        let waiting = t.draw_window();
        t.f.hide(&window, how);
        t.f.roundtrip(&mut t.c);
        assert_eq!(t.c.answer(waiting), Some(None), "{how:?}: before it was drawn");
        let hidden = t.draw_window();
        assert_eq!(t.c.answer(hidden), Some(None), "{how:?}");
        t.render();
        t.f.show(&window);
        let shown = t.draw_window();
        t.render();
        t.c.presented(shown);
        assert_eq!(t.c.answer(hidden), Some(None));
        assert_eq!(t.c.answer(waiting), Some(None));
    }

    // Outside every output, without a role, and without contents.
    let mut t = program(&["1280x800"]);
    t.f.state.place(&t.f.window(&t.w), (5000, 100).into());
    let index = t.draw_window();
    assert_eq!(t.c.answer(index), Some(None));
    let surface = t.c.state.compositor().create_surface(&t.c.qh, ());
    let index = t.draw(&surface, (10, 10));
    assert_eq!(t.c.answer(index), Some(None));
    t.f.state.place(&t.f.window(&t.w), (100, 100).into());
    let (surface, subsurface) = t.c.subsurface(&t.w.surface.clone(), (0, 0));
    subsurface.set_desync();
    t.w.surface.commit();
    let index = t.c.feedback(&t.p, &surface);
    surface.commit();
    t.f.roundtrip(&mut t.c);
    assert_eq!(t.c.answer(index), Some(None));
}

#[test]
fn covered_surfaces_are_discarded_even_when_nothing_changes() {
    let mut t = program(&["1280x800"]);
    let cover = window(&mut t.f, &mut t.c, (100, 100));
    let region = t.c.state.compositor().create_region(&t.c.qh, ());
    region.add(0, 0, SIZE.0, SIZE.1);
    cover.surface.set_opaque_region(Some(&region));
    t.c.draw(&cover.surface, SIZE, RED);
    t.f.roundtrip(&mut t.c);
    t.render();

    let index = t.draw_window();
    assert_eq!(t.c.answer(index), None);
    t.render();
    assert_eq!(t.c.answer(index), Some(None));
    // With other changes, too.
    let (covered, visible) = (t.draw_window(), t.draw(&cover.surface, SIZE));
    t.render();
    assert_eq!(t.c.answer(covered), Some(None));
    t.c.presented(visible);

    // Not the part that can be seen.
    t.f.state.place(&t.f.window(&cover), (150, 100).into());
    assert_eq!(t.output_of(&t.w.surface.clone(), SIZE), 0);
}

#[test]
fn outputs_that_show_nothing_discard() {
    let options = Options {
        settle: Some(Duration::from_secs(60)),
        ..Default::default()
    };
    let mut t = program_on(Fixture::with_options(&TWO_OUTPUTS, options), 2);
    let output = t.f.state.outputs().remove(0);
    // Before it is drawn, and while the output is off.
    let waiting = t.draw_window();
    assert!(t.f.state.set_power(&output, false));
    t.f.roundtrip(&mut t.c);
    assert_eq!(t.c.answer(waiting), Some(None));
    let off = t.draw_window();
    assert_eq!(t.c.answer(off), Some(None));
    t.render();

    assert!(t.f.state.set_power(&output, true));
    assert_eq!(t.output_of(&t.w.surface.clone(), SIZE), 0);
    // Its monitor drops out after waking.
    headless::set_connected(&mut t.f.state, "HEADLESS-1", false);
    assert!(t.f.state.backend.is_held(&output));
    let held = t.draw_window();
    assert_eq!(t.c.answer(held), Some(None));
    headless::set_connected(&mut t.f.state, "HEADLESS-1", true);
    assert_eq!(t.output_of(&t.w.surface.clone(), SIZE), 0);
    assert_eq!(t.c.answer(off), Some(None));
}

#[test]
fn only_the_lock_is_presented_while_locked() {
    let mut t = program(&TWO_OUTPUTS);
    let waiting = t.draw_window();
    let (mut locker, lock, surfaces) = t.f.lock(GREEN);
    t.f.roundtrip(&mut t.c);
    assert_eq!(t.c.answer(waiting), Some(None), "locked before it was drawn");
    let index = t.draw_window();
    assert_eq!(t.c.answer(index), Some(None));

    let p = locker.presentation(2);
    let draw = |locker: &mut TestClient, f: &mut Fixture, s: &TestLockSurface| {
        let index = locker.feedback(&p, &s.surface);
        locker.draw(&s.surface, (1280, 800), RED);
        f.roundtrip(locker);
        assert_eq!(locker.answer(index), None);
        index
    };
    for (i, surface) in surfaces.iter().enumerate() {
        let index = draw(&mut locker, &mut t.f, surface);
        t.f.render();
        t.f.roundtrip(&mut locker);
        let output = locker.state.outputs[i].id().protocol_id();
        assert_eq!(locker.presented(index).outputs, [output]);
    }

    lock.unlock_and_destroy();
    t.f.roundtrip(&mut locker);
    assert_eq!(t.output_of(&t.w.surface.clone(), SIZE), 0);
    assert_eq!(t.c.answer(index), Some(None));
}

#[test]
fn surfaces_and_programs_may_go_before_the_answer() {
    let mut t = program(&["1280x800"]);
    let (surface, subsurface) = t.c.subsurface(&t.w.surface.clone(), (10, 10));
    subsurface.set_desync();
    t.w.surface.commit();
    let index = t.draw(&surface, (50, 50));
    subsurface.destroy();
    surface.destroy();
    t.f.roundtrip(&mut t.c);
    assert_eq!(t.c.answer(index), Some(None));

    // Nor does anything that still names it keep it.
    let surface = t.c.state.compositor().create_surface(&t.c.qh, ());
    let id = surface.id().protocol_id();
    surface.commit();
    t.f.roundtrip(&mut t.c);
    let client = t.f.server_client(&t.w);
    let server = client.object_from_protocol_id(&t.f.state.display_handle, id);
    t.f.state.dnd_icon = Some(server.unwrap());
    let index = t.draw(&surface, (50, 50));
    assert_eq!(t.c.answer(index), None);
    surface.destroy();
    t.f.roundtrip(&mut t.c);
    assert_eq!(t.c.answer(index), Some(None));

    t.draw_window();
    let Program { mut f, c, .. } = t;
    drop(c);
    for _ in 0..3 {
        f.dispatch();
        f.render();
    }
}

// Frames that are shown later (KMS).

fn states(surface: &ServerSurface, state: RenderElementPresentationState) -> RenderElementStates {
    let state = RenderElementState {
        visible_area: 1,
        presentation_state: state,
        needs_capture: false,
    };
    let mut states = RenderElementStates::default();
    states.states.insert(surface.into(), state);
    states
}

#[test]
fn feedback_stays_with_its_frame() {
    let mut t = program(&["1280x800"]);
    let output = t.f.state.outputs().remove(0);
    let surface = t.server_surface();
    let drawn = states(
        &surface,
        RenderElementPresentationState::Rendering { reason: None },
    );
    let refresh = Refresh::Fixed(Duration::from_nanos(5));
    let shown = t.draw_window();
    let frame = t.f.state.take_feedback(&output, &drawn, true, refresh);
    // Newer contents do not replace what is in a frame already.
    let dropped = t.draw_window();
    assert_eq!(t.c.answer(shown), None);
    let next = t.f.state.take_feedback(&output, &drawn, true, refresh);
    t.f.roundtrip(&mut t.c);
    assert_eq!((t.c.answer(shown), t.c.answer(dropped)), (None, None));

    let time = Duration::new(u64::from(u32::MAX) + 7, 9);
    let flags = presentation_kind(true);
    frame.shown(&output, time, (3 << 32) + 4, flags);
    drop(next);
    t.f.roundtrip(&mut t.c);
    let expected = Presented {
        outputs: vec![t.c.state.outputs[0].id().protocol_id()],
        time,
        refresh: 5,
        sequence: (3 << 32) + 4,
        flags: Kind::Vsync | Kind::HwClock,
    };
    assert_eq!(t.c.presented(shown), expected);
    assert_eq!(t.c.answer(dropped), Some(None), "its frame was dropped");
}

fn presentation_kind(
    hardware: bool,
) -> smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind {
    use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
    match hardware {
        true => Kind::Vsync | Kind::HwClock,
        false => Kind::empty(),
    }
}

#[test]
fn surfaces_that_a_frame_does_not_have_are_discarded() {
    let mut t = program(&["1280x800"]);
    let output = t.f.state.outputs().remove(0);
    for changed in [false, true] {
        let index = t.draw_window();
        let none = RenderElementStates::default();
        let frame = t.f.state.take_feedback(&output, &none, changed, Refresh::Unknown);
        t.f.roundtrip(&mut t.c);
        assert_eq!(t.c.answer(index), Some(None), "changed: {changed}");
        frame.shown_now(&output);
        t.f.roundtrip(&mut t.c);
        assert_eq!(t.c.answer(index), Some(None));
    }
}

#[test]
fn zero_copy_is_reported_for_scanout_but_not_for_cursors() {
    let mut t = program(&["1280x800"]);
    let output = t.f.state.outputs().remove(0);
    let surface = t.server_surface();
    let scanned_out = states(&surface, RenderElementPresentationState::ZeroCopy);
    let flags = |t: &mut Program| {
        let index = t.draw_window();
        let frame =
            t.f.state
                .take_feedback(&output, &scanned_out, true, Refresh::Unknown);
        frame.shown(&output, presentation::now(), 0, presentation_kind(false));
        t.f.roundtrip(&mut t.c);
        let presented = t.c.presented(index);
        assert_eq!(presented.refresh, 0, "unknown");
        presented.flags
    };
    assert_eq!(flags(&mut t), Kind::ZeroCopy);
    // The cursor plane shows a copy.
    t.f.move_pointer(300.0, 300.0);
    use smithay::input::pointer::CursorImageStatus;
    t.f.state.cursor_status = CursorImageStatus::Surface(surface.clone());
    assert_eq!(flags(&mut t), Kind::empty());
}

// The refresh rate.

#[test]
fn variable_refresh_is_reported_while_it_is_used() {
    for (version, interval) in [(2, FRAME), (1, 0)] {
        for (policy, on) in [
            (Vrr::Off, [false, false]),
            (Vrr::On, [true, true]),
            (Vrr::Fullscreen, [false, true]),
        ] {
            for capable in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("comp/config.toml");
                let name = format!("{policy:?}").to_lowercase();
                write_atomic(
                    &path,
                    &format!("[[outputs]]\nmatch = \"HEADLESS-1\"\nvrr = \"{name}\"\n"),
                )
                .unwrap();
                let options = Options {
                    config: Some(Layers { paths: vec![path] }),
                    ..Default::default()
                };
                let f = Fixture::with_options(&["1280x800"], options);
                let mut t = program_on(f, version);
                headless::change_monitor(&mut t.f.state, "HEADLESS-1", |m| m.vrr_capable = capable);
                for (fullscreen, on) in [false, true].into_iter().zip(on) {
                    if fullscreen {
                        t.f.state.fullscreen(&t.f.window(&t.w), None);
                        t.f.roundtrip(&mut t.c);
                        t.c.ack_and_draw(&t.w, None, RED);
                        t.f.roundtrip(&mut t.c);
                    }
                    let index = t.draw_window();
                    t.render();
                    // Version 1 cannot say that the rate varies.
                    let expected = if on && capable { interval } else { FRAME };
                    let case = (version, policy, capable, fullscreen);
                    assert_eq!(t.c.presented(index).refresh, expected, "{case:?}");
                }
            }
        }
    }
}

#[test]
fn the_interval_is_the_modes() {
    let t = program(&["640x480@60", "640x480@360"]);
    let outputs = t.f.state.outputs();
    let nanos = Duration::from_nanos;
    let refresh = |i: usize, variable| presentation::refresh(&outputs[i], variable);
    assert_eq!(refresh(0, false), Refresh::Fixed(nanos(16_666_666)));
    assert_eq!(refresh(1, false), Refresh::Fixed(nanos(2_777_777)));
    assert_eq!(refresh(1, true), Refresh::Variable(nanos(2_777_777)));
    let mut mode = outputs[0].current_mode().unwrap();
    mode.refresh = 0;
    outputs[0].change_current_state(Some(mode), None, None, None);
    assert_eq!(refresh(0, true), Refresh::Unknown);
}
