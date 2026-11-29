// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Windows go back to an output that comes back, unless the user moved them.

mod common;

use common::{taskbar::State as Listed, *};
use reika_comp::{
    Options,
    backend::headless,
    privilege::{Group, Trust},
    shell::{ReikaWindow, Snap},
};
use smithay::{
    backend::input::{ButtonState, InputTime},
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State,
    utils::{Logical, Point},
};

const RED: u32 = 0xffff_0000;
const FIRST: &str = "HEADLESS-1";
const SECOND: &str = "HEADLESS-2";

struct Desk {
    f: Fixture,
    c: TestClient,
}

impl Desk {
    /// Two outputs, the second larger, side by side.
    fn new() -> Desk {
        Desk::with_animations(false)
    }

    fn with_animations(animations: bool) -> Desk {
        let options = Options {
            animations: Some(animations),
            ..Default::default()
        };
        let mut f = Fixture::with_options(&["1280x800", "1600x900"], options);
        let c = f.client();
        Desk { f, c }
    }

    fn window(&mut self, at: (i32, i32)) -> (TestWindow, ReikaWindow) {
        let w = self.c.toplevel(true);
        self.f.roundtrip(&mut self.c);
        for _ in 0..2 {
            self.c.ack_and_draw(&w, Some((400, 300)), RED);
            self.f.roundtrip(&mut self.c);
        }
        let window = self.f.window(&w);
        self.f.state.place(&window, at.into());
        self.f.state.after_round();
        (w, window)
    }

    /// Lets the client answer the last configure.
    fn answer(&mut self, w: &TestWindow) {
        self.f.roundtrip(&mut self.c);
        self.c.ack_and_draw(w, Some((400, 300)), RED);
        self.f.roundtrip(&mut self.c);
    }

    fn connect(&mut self, name: &str, connected: bool) {
        headless::set_connected(&mut self.f.state, name, connected);
        self.f.state.after_round();
        self.f.roundtrip(&mut self.c);
    }

    fn at(&self, w: &ReikaWindow) -> Point<i32, Logical> {
        self.f.state.window_location(w).unwrap()
    }

    fn output(&self, w: &ReikaWindow) -> String {
        self.f.state.window_output(w).unwrap().name()
    }
}

#[test]
fn every_kind_of_window_goes_back() {
    let mut d = Desk::new();
    let names = [
        "plain",
        "maximized",
        "snapped",
        "fullscreen",
        "minimized",
        "elsewhere",
        "hidden max",
    ];
    let mut windows = Vec::new();
    for (i, name) in names.into_iter().enumerate() {
        let place = (1400 + 30 * i as i32, 100 + 20 * i as i32);
        let (w, sw) = d.window(place);
        match name {
            "maximized" | "hidden max" => d.f.state.maximize(&sw),
            "snapped" => d.f.state.snap_window(&sw, Snap::Right, None),
            "fullscreen" => d.f.state.fullscreen(&sw, None),
            "minimized" => d.f.state.minimize(&sw),
            _ => {}
        }
        d.answer(&w);
        if name == "elsewhere" || name == "hidden max" {
            d.f.state.move_to_desktop(&sw, 1);
        }
        windows.push((name, w, sw, Point::from(place)));
    }
    let (_, here) = d.window((100, 100));
    d.f.state.after_round();
    // Focused, but not the top one: focusing does not raise.
    let focused = windows[0].2.clone();
    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
    d.f.state.focus_window(Some(&focused), serial);
    d.f.roundtrip(&mut d.c);
    let stacking = d.f.windows();
    assert_ne!(stacking.last(), Some(&focused));
    let before: Vec<_> = windows
        .iter()
        .map(|(_, w, sw, _)| (d.at(sw), d.c.last_configure(w).size))
        .collect();

    d.connect(SECOND, false);
    for (name, _, sw, _) in &windows {
        assert_eq!(d.output(sw), FIRST, "{name}");
        assert!(sw.data().home.is_some(), "{name}");
    }
    assert_eq!(d.f.windows(), stacking, "the same order");
    assert_eq!(d.f.state.focused_window(), Some(focused.clone()));
    for (name, w, _, _) in &windows {
        if ["maximized", "fullscreen", "snapped"].contains(name) {
            d.answer(w);
        }
    }

    d.connect(SECOND, true);
    for ((name, w, sw, place), (at, size)) in windows.iter().zip(before) {
        assert_eq!((d.at(sw), d.c.last_configure(w).size), (at, size), "{name}");
        assert!(sw.data().home.is_none(), "{name}");
        assert!(sw.data().anim.is_none(), "{name}");
        match *name {
            "maximized" | "hidden max" => assert!(sw.pending_has(State::Maximized)),
            "fullscreen" => assert!(sw.pending_has(State::Fullscreen)),
            "snapped" => assert_eq!(sw.data().snap, Some(Snap::Right)),
            "minimized" => assert!(d.f.state.minimized.contains(sw)),
            _ => {}
        }
        // Where it goes when it is restored.
        if let Some(restore) = sw.data().restore {
            assert_eq!(restore.loc, *place, "{name}");
        }
    }
    assert_eq!(d.f.windows(), stacking, "the same order");
    assert_eq!(d.f.state.focused_window(), Some(focused));
    assert_eq!(d.at(&here), (100, 100).into(), "never left");
    d.f.assert_listed_once();
    let hidden: Vec<_> = d.f.state.hidden_windows().collect();
    assert_eq!(hidden.len(), 2, "on the same desktop");
}

#[test]
fn windows_do_not_slide_between_outputs() {
    let mut d = Desk::with_animations(true);
    let (w, sw) = d.window((1500, 200));
    d.f.state.snap_window(&sw, Snap::Left, None);
    assert!(sw.data().anim.is_some(), "snapping slides");
    d.answer(&w);
    for connected in [false, true] {
        d.connect(SECOND, connected);
        assert!(sw.data().anim.is_none(), "{connected}");
    }
}

/// A panel that appears fits maximized windows again, and raised them.
#[test]
fn a_panel_does_not_change_the_order() {
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1::Layer,
        zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
    };
    let mut d = Desk::new();
    let (w, maximized) = d.window((100, 100));
    d.f.state.maximize(&maximized);
    d.answer(&w);
    let (_, above) = d.window((200, 200));
    let none = KeyboardInteractivity::None;
    let panel = d.c.layer(Layer::Top, Anchor::Top, (1280, 30), 30, none);
    d.f.roundtrip(&mut d.c);
    d.c.draw_layer(&panel, RED);
    d.f.roundtrip(&mut d.c);
    assert_eq!(d.at(&maximized), (0, 30).into());
    assert_eq!(d.f.windows(), [maximized, above]);
}

#[test]
fn windows_the_user_moved_or_changed_stay() {
    let changes = [
        "drag",
        "resize",
        "maximize key",
        "snap key",
        "fullscreen key",
        "maximize button",
        "double click",
        "taskbar",
        "its own button",
    ];
    for change in changes {
        let mut d = Desk::new();
        let (w, sw) = d.window((1500, 200));
        let mut bar = d.f.client_with(Trust::Direct(vec![Group::Windows]));
        bar.wlr_list();
        d.connect(SECOND, false);
        assert!(sw.data().home.is_some());
        let at = d.at(&sw).to_f64();
        let time = InputTime::now();
        use reika_comp::config::{Action, Mods};
        let f = &mut d.f;
        let press = |f: &mut Fixture, x: f64, y: f64| {
            f.move_pointer(x, y);
            f.state.pointer_button(BTN_LEFT, ButtonState::Pressed, time);
        };
        match change {
            "drag" => {
                press(f, at.x + 100.0, at.y + 15.0);
                assert!(sw.data().home.is_some(), "only pressed");
                f.move_pointer(at.x + 60.0, at.y + 45.0);
                f.state.pointer_button(BTN_LEFT, ButtonState::Released, time);
            }
            "resize" => {
                press(f, at.x - 3.0, at.y + 150.0);
                f.move_pointer(at.x - 40.0, at.y + 150.0);
                f.state.pointer_button(BTN_LEFT, ButtonState::Released, time);
            }
            "maximize key" => f.state.run_action(Action::Maximize, Mods::default()),
            "snap key" => f
                .state
                .run_action(Action::Snap(Some(Snap::Left)), Mods::default()),
            "fullscreen key" => f.state.run_action(Action::Fullscreen, Mods::default()),
            "maximize button" => {
                use reika_comp::shell::FramePart;
                let geo = f.state.space.element_geometry(&sw).unwrap();
                let x = (geo.loc.x..geo.loc.x + geo.size.w).find(|&x| {
                    let target = f.state.pointer_target((x as f64, at.y + 15.0).into()).1;
                    target == Some((sw.clone(), FramePart::Maximize))
                });
                f.click(x.unwrap() as f64, at.y + 15.0);
            }
            "double click" => {
                f.click(at.x + 100.0, at.y + 15.0);
                assert!(sw.data().home.is_some(), "only clicked");
                f.click(at.x + 100.0, at.y + 15.0);
            }
            "taskbar" => {
                f.roundtrip(&mut bar);
                bar.state.wlr_windows[0].handle.set_maximized();
                f.roundtrip(&mut bar);
                f.roundtrip(&mut bar);
                assert!(bar.state.wlr_windows[0].has(Listed::Maximized));
            }
            "its own button" => {
                w.toplevel.set_maximized();
                f.roundtrip(&mut d.c);
            }
            _ => unreachable!(),
        }
        assert!(sw.data().home.is_none(), "{change}");
        d.answer(&w);
        d.connect(SECOND, true);
        assert_eq!(d.output(&sw), FIRST, "{change}");
    }
}

#[test]
fn programs_and_other_changes_do_not_make_windows_stay() {
    for change in [
        "fullscreen",
        "fullscreen and back",
        "left fullscreen",
        "maximized again",
        "focus",
        "minimize",
        "desktop",
    ] {
        let mut d = Desk::new();
        let (w, sw) = d.window((1500, 200));
        match change {
            "left fullscreen" => d.f.state.fullscreen(&sw, None),
            "maximized again" => d.f.state.maximize(&sw),
            _ => {}
        }
        d.answer(&w);
        d.connect(SECOND, false);
        d.answer(&w);
        match change {
            "fullscreen" => w.toplevel.set_fullscreen(None),
            "fullscreen and back" => {
                w.toplevel.set_fullscreen(None);
                d.answer(&w);
                w.toplevel.unset_fullscreen();
            }
            // Games do this when they lose their monitor.
            "left fullscreen" => w.toplevel.unset_fullscreen(),
            "maximized again" => w.toplevel.set_maximized(),
            "focus" => d.f.state.activate(&sw),
            "minimize" => {
                d.f.state.minimize(&sw);
                d.f.state.unminimize(&sw);
            }
            "desktop" => d.f.state.move_to_desktop(&sw, 1),
            _ => unreachable!(),
        }
        d.answer(&w);
        assert_eq!(d.output(&sw), FIRST, "{change}");
        d.connect(SECOND, true);
        assert_eq!(d.output(&sw), SECOND, "{change}");
        match change {
            "fullscreen" => {
                assert_eq!(d.at(&sw), (1280, 0).into());
                assert_eq!(d.c.last_configure(&w).size, (1600, 900));
                let restore = sw.data().restore.unwrap();
                assert_eq!(restore.loc, (1500, 200).into());
            }
            "maximized again" => assert!(sw.pending_has(State::Maximized)),
            _ => assert_eq!(d.at(&sw), (1500, 200).into(), "{change}"),
        }
    }
}

#[test]
fn windows_follow_an_output_that_moves() {
    let mut d = Desk::new();
    let (_, on_first) = d.window((100, 100));
    let (_, on_second) = d.window((1500, 200));
    let (w, maximized) = d.window((1600, 250));
    d.f.state.maximize(&maximized);
    d.answer(&w);

    // The second output becomes the first one.
    d.connect(FIRST, false);
    let geo = |d: &Desk| d.f.state.space.output_geometry(&d.f.state.outputs()[0]).unwrap();
    assert_eq!(geo(&d).loc, (0, 0).into());
    assert_eq!(d.at(&on_second), (220, 200).into(), "the same place on it");
    assert_eq!(d.at(&maximized), (0, 0).into());
    assert_eq!(maximized.data().restore.unwrap().loc, (320, 250).into());
    assert!(on_second.data().home.is_none() && on_first.data().home.is_some());

    d.connect(FIRST, true);
    assert_eq!(d.at(&on_first), (100, 100).into());
    assert_eq!(d.at(&on_second), (1500, 200).into());
    assert_eq!(d.at(&maximized), (1280, 0).into());
    assert_eq!(maximized.data().restore.unwrap().loc, (1600, 250).into());
}

#[test]
fn windows_go_back_when_every_output_was_gone() {
    for (leave, back) in [
        ([FIRST, SECOND], [FIRST, SECOND]),
        ([FIRST, SECOND], [SECOND, FIRST]),
        ([SECOND, FIRST], [FIRST, SECOND]),
        ([SECOND, FIRST], [SECOND, FIRST]),
    ] {
        let mut d = Desk::new();
        let (_, a) = d.window((100, 100));
        let (_, b) = d.window((1500, 200));
        let (w, c) = d.window((1600, 250));
        d.f.state.maximize(&c);
        d.answer(&w);
        let stacking = d.f.windows();
        for name in leave {
            d.connect(name, false);
        }
        assert!(d.f.state.outputs().is_empty());
        for name in back {
            d.connect(name, true);
        }
        let case = format!("{leave:?} {back:?}");
        assert_eq!(d.at(&a), (100, 100).into(), "{case}");
        assert_eq!(d.at(&b), (1500, 200).into(), "{case}");
        assert_eq!(d.at(&c), (1280, 0).into(), "{case}");
        assert_eq!(c.data().restore.unwrap().loc, (1600, 250).into(), "{case}");
        assert_eq!(d.f.windows(), stacking, "{case}");
    }
}

/// It was forgotten, and never shown.
#[test]
fn a_window_that_opens_without_an_output_is_shown_later() {
    let mut d = Desk::new();
    d.connect(FIRST, false);
    d.connect(SECOND, false);
    let w = d.c.toplevel(true);
    w.toplevel.set_title("late".into());
    let full = d.c.toplevel(true);
    full.toplevel.set_fullscreen(None);
    d.f.roundtrip(&mut d.c);
    for w in [&w, &full] {
        for _ in 0..2 {
            d.c.ack_and_draw(w, Some((400, 300)), RED);
            d.f.roundtrip(&mut d.c);
        }
    }
    assert!(d.f.windows().is_empty());
    assert_eq!(d.f.state.unmapped.len(), 2);

    d.connect(SECOND, true);
    assert!(d.f.state.unmapped.is_empty());
    assert_eq!(d.f.windows().len(), 2);
    assert!(d.f.state.focused_window().is_some());
    assert_eq!(d.c.last_configure(&full).size, (1600, 900));
    d.connect(FIRST, true);
    assert_eq!(d.output(&d.f.window(&w)), SECOND);
}

#[test]
fn a_fullscreen_window_that_opens_without_an_output_keeps_its_place() {
    let mut d = Desk::new();
    d.connect(FIRST, false);
    d.connect(SECOND, false);
    let w = d.c.toplevel(true);
    d.f.roundtrip(&mut d.c);
    d.c.ack_and_draw(&w, Some((400, 300)), RED);
    w.toplevel.set_fullscreen(None);
    d.f.roundtrip(&mut d.c);
    // Not acknowledged: its frame is not fullscreen yet.
    d.connect(SECOND, true);
    d.f.roundtrip(&mut d.c);
    let sw = d.f.window(&w);
    let origin = d.at(&sw);
    assert_eq!(d.c.last_configure(&w).size, (1600, 900));
    w.toplevel.unset_fullscreen();
    d.f.roundtrip(&mut d.c);
    assert_eq!(d.c.last_configure(&w).size, (400, 300));
    let at = d.at(&sw) - origin;
    assert_eq!((at.x, at.y), (599, 284), "centered");
}

#[test]
fn a_window_restored_while_away_is_on_the_screen() {
    let mut d = Desk::new();
    let (w, sw) = d.window((2300, 500));
    d.f.state.maximize(&sw);
    d.answer(&w);
    d.connect(SECOND, false);
    d.answer(&w);
    d.f.state.unmaximize(&sw);
    d.answer(&w);
    let at = d.at(&sw);
    assert!(at.x < 1280 && at.y < 800, "{at:?}");
}
