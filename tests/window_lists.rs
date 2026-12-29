// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The window lists: `ext-foreign-toplevel-list-v1` and
//! `wlr-foreign-toplevel-management-v1`.

mod common;

use common::{taskbar::State, *};
use reika_comp::{
    backend::headless,
    privilege::{Group, Trust},
};
use smithay::{backend::input::KeyState, utils::IsAlive};
use wayland_client::Proxy;
use wayland_protocols::xdg::shell::client::xdg_toplevel::State as Xdg;

const BLUE: u32 = 0xff33_6699;
const KEY_F4: u32 = 62 + 8;
const GLOBALS: [&str; 2] = ["ext_foreign_toplevel_list_v1", "zwlr_foreign_toplevel_manager_v1"];

fn taskbar(f: &mut Fixture) -> TestClient {
    let mut bar = f.client_with(Trust::Direct(vec![Group::Windows]));
    bar.wlr_list();
    bar.ext_list();
    f.roundtrip(&mut bar);
    bar
}

/// A mapped window titled `title`, with app ID `app.TITLE`.
fn window(f: &mut Fixture, c: &mut TestClient, title: &str) -> TestWindow {
    let w = c.toplevel(true);
    w.toplevel.set_title(title.into());
    w.toplevel.set_app_id(format!("app.{title}"));
    f.roundtrip(c);
    draw(f, c, &w);
    draw(f, c, &w);
    w
}

fn destroy(w: &TestWindow) {
    if let Some(decoration) = &w.decoration {
        decoration.destroy();
    }
    w.toplevel.destroy();
    w.xdg_surface.destroy();
    w.surface.destroy();
}

fn draw(f: &mut Fixture, c: &mut TestClient, w: &TestWindow) {
    c.ack_and_draw(w, Some((400, 300)), BLUE);
    f.roundtrip(c);
}

/// Lets the bar's requests take effect, and both clients hear about it.
fn settle(f: &mut Fixture, bar: &mut TestClient, c: &mut TestClient) {
    f.roundtrip(bar);
    f.roundtrip(c);
    f.roundtrip(bar);
}

fn place(f: &mut Fixture, w: &TestWindow, loc: (i32, i32)) {
    let window = f.window(w);
    f.state.place(&window, loc.into());
    f.state.after_round();
}

#[test]
fn only_the_windows_privilege_shows_the_lists() {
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
        for global in GLOBALS {
            let seen = c.state.globals.iter().any(|g| g.1 == global);
            assert_eq!(seen, expected, "{global} with {groups:?}");
        }
    }
}

#[test]
fn a_late_list_gets_every_window_and_new_ones_follow() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    let a = window(&mut f, &mut c, "a");
    let b = window(&mut f, &mut c, "b");
    let hidden = window(&mut f, &mut c, "hidden");
    f.state.move_to_desktop(&f.window(&hidden), 1);
    f.state.minimize(&f.window(&a));
    // Stacking does not change the order: oldest first.
    f.state.raise(&f.window(&b));

    let mut bar = taskbar(&mut f);
    let titles: Vec<&str> = bar.state.wlr_windows.iter().map(|w| w.title.as_str()).collect();
    assert_eq!(titles, ["a", "b", "hidden"]);
    assert_eq!(
        bar.wlr("b").log,
        ["title b", "app_id app.b", "state", "enter", "done"]
    );
    assert_eq!(bar.wlr("a").state, [State::Minimized]);
    assert_eq!(bar.wlr("b").state, [State::Activated]);
    assert_eq!(bar.wlr("hidden").state, []);

    let new = window(&mut f, &mut c, "new");
    f.roundtrip(&mut bar);
    assert_eq!(bar.wlr("new").count("done"), 1);

    let index = bar
        .state
        .wlr_windows
        .iter()
        .position(|w| w.title == "new")
        .unwrap();
    destroy(&new);
    settle(&mut f, &mut bar, &mut c);
    settle(&mut f, &mut bar, &mut c);
    let closed = &bar.state.wlr_windows[index];
    assert_eq!(closed.count("closed"), 1);
    assert_eq!(closed.log.last().unwrap(), "closed", "nothing after it");
    let ext = bar.state.ext_windows.iter().find(|w| w.title == "new").unwrap();
    assert_eq!(ext.log.iter().filter(|e| *e == "closed").count(), 1);
}

/// Avalonia sets its app ID between the first commit and the first buffer.
#[test]
fn a_window_is_listed_when_it_maps_with_its_late_app_id() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut bar = taskbar(&mut f);
    let mut c = f.client();
    let w = c.toplevel(true);
    f.roundtrip(&mut c);
    f.roundtrip(&mut bar);
    assert!(bar.state.wlr_windows.is_empty(), "not mapped yet");
    assert!(bar.state.ext_windows.is_empty(), "not mapped yet");

    w.toplevel.set_app_id("late".into());
    w.toplevel.set_title("w".into());
    draw(&mut f, &mut c, &w);
    f.roundtrip(&mut bar);
    let app_ids =
        |log: &[String]| -> Vec<String> { log.iter().filter(|e| e.starts_with("app_id")).cloned().collect() };
    assert_eq!(app_ids(&bar.state.wlr_windows[0].log), ["app_id late"]);
    assert_eq!(app_ids(&bar.state.ext_windows[0].log), ["app_id late"]);

    draw(&mut f, &mut c, &w);
    f.roundtrip(&mut bar);
    bar.clear_window_logs();
    w.toplevel.set_app_id("later".into());
    settle(&mut f, &mut bar, &mut c);
    settle(&mut f, &mut bar, &mut c);
    assert_eq!(bar.state.wlr_windows[0].log, ["app_id later", "done"]);
    assert_eq!(bar.state.ext_windows[0].log, ["app_id later", "done"]);
}

#[test]
fn both_lists_agree_and_identifiers_stay() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut bar = taskbar(&mut f);
    let mut c = f.client();
    let a = window(&mut f, &mut c, "a");
    let _b = window(&mut f, &mut c, "b");
    f.roundtrip(&mut bar);
    let ids = |bar: &TestClient| -> Vec<String> {
        bar.state
            .ext_windows
            .iter()
            .map(|w| w.identifier.clone())
            .collect()
    };
    let before = ids(&bar);
    assert_eq!(before.len(), 2);
    assert_ne!(before[0], before[1]);

    let wa = f.window(&a);
    f.state.minimize(&wa);
    f.state.after_round();
    f.state.move_to_desktop(&wa, 2);
    f.state.after_round();
    f.state.activate(&wa);
    f.state.after_round();
    a.toplevel.set_title("renamed".into());
    settle(&mut f, &mut bar, &mut c);
    settle(&mut f, &mut bar, &mut c);
    assert_eq!(ids(&bar), before);
    let wlr: Vec<_> = bar
        .state
        .wlr_windows
        .iter()
        .map(|w| (w.title.clone(), w.app_id.clone()))
        .collect();
    let ext: Vec<_> = bar
        .state
        .ext_windows
        .iter()
        .map(|w| (w.title.clone(), w.app_id.clone()))
        .collect();
    assert_eq!(wlr, ext);
    assert_eq!(wlr[0], ("renamed".into(), "app.a".into()));

    // A list bound later has the same identifiers.
    let late = taskbar(&mut f);
    assert_eq!(ids(&late), before);
}

/// The previous attempt's worst bug: restored windows took no typing.
#[test]
fn activating_shows_restores_and_focuses() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut bar = taskbar(&mut f);
    let mut c = f.client();
    let a = window(&mut f, &mut c, "a");
    let wa = f.window(&a);
    f.state.move_to_desktop(&wa, 1);
    f.state.switch_desktop(1);
    f.state.minimize(&wa);
    f.state.switch_desktop(0);
    let b = window(&mut f, &mut c, "b");
    settle(&mut f, &mut bar, &mut c);
    assert!(!c.last_configure(&a).has(Xdg::Activated));
    assert!(c.last_configure(&b).has(Xdg::Activated));

    wa.data().urgent = true;
    let seat = bar.state.seat.clone().unwrap();
    bar.wlr("a").handle.activate(&seat);
    settle(&mut f, &mut bar, &mut c);
    assert_eq!(f.state.current_desk, 1);
    assert!(f.state.minimized.is_empty());
    assert_eq!(f.state.focused_window(), Some(wa.clone()));
    assert!(!wa.data().urgent);
    assert!(c.last_configure(&a).has(Xdg::Activated));
    assert!(!c.last_configure(&b).has(Xdg::Activated));
    assert_eq!(bar.wlr("a").state, [State::Activated]);
    assert_eq!(bar.wlr("b").state, []);
}

/// Not onto the desktop shown while it belongs to another.
#[test]
fn unminimizing_goes_to_the_windows_desktop() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut bar = taskbar(&mut f);
    let mut c = f.client();
    let a = window(&mut f, &mut c, "a");
    let wa = f.window(&a);
    f.state.minimize(&wa);
    f.state.switch_desktop(1);
    f.roundtrip(&mut bar);
    bar.wlr("a").handle.unset_minimized();
    settle(&mut f, &mut bar, &mut c);
    assert_eq!(f.state.current_desk, 0);
    assert_eq!(f.state.focused_window(), Some(wa));
}

#[test]
fn states_by_request_and_by_key() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut bar = taskbar(&mut f);
    let mut other = taskbar(&mut f);
    let mut c = f.client();
    let a = window(&mut f, &mut c, "a");
    let wa = f.window(&a);
    let handle = {
        f.roundtrip(&mut bar);
        bar.wlr("a").handle.clone()
    };
    let before = f.frame_location(&a);
    type Ask<'a> = &'a dyn Fn();
    let steps: [(Ask, State, bool); 6] = [
        (&|| handle.set_maximized(), State::Maximized, true),
        (&|| handle.unset_maximized(), State::Maximized, false),
        (&|| handle.set_fullscreen(None), State::Fullscreen, true),
        (&|| handle.unset_fullscreen(), State::Fullscreen, false),
        (&|| handle.set_minimized(), State::Minimized, true),
        (&|| handle.unset_minimized(), State::Minimized, false),
    ];
    for (ask, state, on) in steps {
        ask();
        settle(&mut f, &mut bar, &mut c);
        f.roundtrip(&mut other);
        assert_eq!(bar.wlr("a").has(state), on, "{state:?}");
        assert_eq!(other.wlr("a").state, bar.wlr("a").state, "every client");
        draw(&mut f, &mut c, &a);

        // Again: nothing changes, so nothing is sent.
        f.roundtrip(&mut bar);
        bar.clear_window_logs();
        let configures = c.events(&a).configures.len();
        ask();
        settle(&mut f, &mut bar, &mut c);
        assert_eq!(bar.wlr("a").log, [] as [String; 0], "{state:?} {on}");
        assert_eq!(c.events(&a).configures.len(), configures, "{state:?} {on}");
    }
    assert_eq!(f.frame_location(&a), before, "back where it was");

    // As the keys and buttons do it.
    f.state.toggle_maximize(&wa);
    f.state.after_round();
    f.roundtrip(&mut bar);
    assert!(bar.wlr("a").has(State::Maximized));
    f.key(KEY_LEFTALT, KeyState::Pressed);
    f.tap(KEY_F4);
    f.key(KEY_LEFTALT, KeyState::Released);
    f.roundtrip(&mut c);
    assert!(c.events(&a).closed, "Alt+F4");

    let b = window(&mut f, &mut c, "b");
    f.roundtrip(&mut bar);
    bar.wlr("b").handle.close();
    settle(&mut f, &mut bar, &mut c);
    assert!(c.events(&b).closed, "by request");
    assert_eq!(bar.wlr("b").count("closed"), 0, "it may stay open");
}

#[test]
fn unmaximizing_a_fullscreen_window_keeps_it_fullscreen() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut bar = taskbar(&mut f);
    let mut c = f.client();
    let a = window(&mut f, &mut c, "a");
    let wa = f.window(&a);
    let before = f.frame_location(&a);
    f.state.maximize(&wa);
    f.roundtrip(&mut c);
    draw(&mut f, &mut c, &a);
    f.state.fullscreen(&wa, None);
    f.roundtrip(&mut c);
    draw(&mut f, &mut c, &a);
    f.roundtrip(&mut bar);
    assert!(bar.wlr("a").has(State::Maximized) && bar.wlr("a").has(State::Fullscreen));

    bar.wlr("a").handle.unset_maximized();
    settle(&mut f, &mut bar, &mut c);
    assert!(!bar.wlr("a").has(State::Maximized) && bar.wlr("a").has(State::Fullscreen));
    assert_eq!(c.last_configure(&a).size, (1280, 800));
    draw(&mut f, &mut c, &a);
    f.state.unfullscreen(&wa);
    f.roundtrip(&mut c);
    draw(&mut f, &mut c, &a);
    assert_eq!(f.frame_location(&a), before);
}

/// These would put a hidden window on the screen while it is also hidden.
#[test]
fn size_requests_leave_hidden_windows_alone() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut bar = taskbar(&mut f);
    let mut c = f.client();
    for minimized in [true, false] {
        let title = format!("minimized {minimized}");
        let w = window(&mut f, &mut c, &title);
        let sw = f.window(&w);
        f.state.maximize(&sw);
        f.roundtrip(&mut c);
        draw(&mut f, &mut c, &w);
        if minimized {
            f.state.minimize(&sw);
        } else {
            f.state.move_to_desktop(&sw, 1);
        }
        f.state.after_round();
        f.roundtrip(&mut bar);
        bar.clear_window_logs();
        let handle = bar.wlr(&title).handle.clone();
        handle.unset_maximized();
        handle.set_maximized();
        handle.set_fullscreen(None);
        handle.unset_fullscreen();
        settle(&mut f, &mut bar, &mut c);
        assert_eq!(f.frame_location(&w), None, "{title}");
        assert_eq!(bar.wlr(&title).log, [] as [String; 0], "{title}");
        assert!(f.state.desks[f.state.current_desk].hidden.is_empty());
    }
}

#[test]
fn outputs_follow_the_window() {
    let mut f = Fixture::new(&["1280x800", "1280x800+1280,0"]);
    let mut bar = taskbar(&mut f);
    let mut c = f.client();
    let a = window(&mut f, &mut c, "a");
    let wa = f.window(&a);
    f.roundtrip(&mut bar);
    let [first, second] = [0, 1].map(|i| bar.state.outputs[i].clone());
    assert_eq!(bar.wlr("a").outputs, std::slice::from_ref(&first));

    bar.clear_window_logs();
    place(&mut f, &a, (1400, 100));
    f.roundtrip(&mut bar);
    assert_eq!(bar.wlr("a").outputs, std::slice::from_ref(&second));
    assert_eq!(bar.wlr("a").log, ["leave", "enter", "done"]);

    // Bound after the manager, as Waybar does.
    bar.clear_window_logs();
    let name = f.state.window_output(&wa).unwrap().name();
    assert_eq!(name, "HEADLESS-2");
    let globals: Vec<_> = bar
        .state
        .globals
        .iter()
        .filter(|g| g.1 == "wl_output")
        .cloned()
        .collect();
    let again = [0, 1].map(|i| -> wayland_client::protocol::wl_output::WlOutput {
        let registry = bar.state.registry.as_ref().unwrap();
        registry.bind(globals[i].0, 4, &bar.qh, ())
    });
    f.roundtrip(&mut bar);
    f.roundtrip(&mut bar);
    assert_eq!(bar.wlr("a").outputs, [second.clone(), again[1].clone()]);
    assert_eq!(bar.wlr("a").log, ["enter", "done"]);

    // Fullscreen on a requested output, and then on the other.
    for (output, expected) in [(&first, [&first, &again[0]]), (&second, [&second, &again[1]])] {
        bar.wlr("a").handle.set_fullscreen(Some(output));
        settle(&mut f, &mut bar, &mut c);
        draw(&mut f, &mut c, &a);
        f.roundtrip(&mut bar);
        assert_eq!(bar.wlr("a").outputs.iter().collect::<Vec<_>>(), expected);
        assert!(bar.wlr("a").has(State::Fullscreen));
    }
    bar.wlr("a").handle.unset_fullscreen();
    settle(&mut f, &mut bar, &mut c);
    draw(&mut f, &mut c, &a);

    // Unplugged: the window goes to the output that is left.
    bar.clear_window_logs();
    place(&mut f, &a, (1400, 100));
    headless::remove_output(&mut f.state, "HEADLESS-2");
    f.state.after_round();
    f.roundtrip(&mut bar);
    assert_eq!(bar.wlr("a").outputs, [first, again[0].clone()]);
    assert_eq!(bar.wlr("a").count("leave"), bar.wlr("a").count("enter"));
}

/// A taskbar that lists each output's windows drops one that leaves.
#[test]
fn hidden_windows_stay_on_their_output() {
    let mut f = Fixture::new(&["1280x800", "1280x800+1280,0"]);
    let mut bar = taskbar(&mut f);
    let mut c = f.client();
    let minimized = window(&mut f, &mut c, "minimized");
    let elsewhere = window(&mut f, &mut c, "elsewhere");
    place(&mut f, &minimized, (1400, 100));
    place(&mut f, &elsewhere, (1400, 100));
    f.roundtrip(&mut bar);
    bar.clear_window_logs();

    f.state.minimize(&f.window(&minimized));
    f.state.move_to_desktop(&f.window(&elsewhere), 1);
    f.state.after_round();
    f.roundtrip(&mut bar);
    let mut late = taskbar(&mut f);
    f.roundtrip(&mut late);
    for title in ["minimized", "elsewhere"] {
        assert_eq!(bar.wlr(title).count("leave"), 0, "{title}");
        assert_eq!(bar.wlr(title).outputs, [bar.state.outputs[1].clone()]);
        assert_eq!(late.wlr(title).outputs, [late.state.outputs[1].clone()], "late");
    }

    // Their output is unplugged while they are hidden.
    headless::remove_output(&mut f.state, "HEADLESS-2");
    f.state.after_round();
    f.roundtrip(&mut bar);
    for title in ["minimized", "elsewhere"] {
        assert_eq!(bar.wlr(title).outputs, [bar.state.outputs[0].clone()], "{title}");
    }
}

#[test]
fn dialogs_name_their_parent() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut bar = taskbar(&mut f);
    let mut c = f.client();
    // The dialog is listed first, so a late list gets it before its parent.
    let dialog = window(&mut f, &mut c, "dialog");
    let main = window(&mut f, &mut c, "main");
    f.roundtrip(&mut bar);
    assert_eq!(bar.wlr("dialog").count("parent"), 0, "none at first");

    dialog.toplevel.set_parent(Some(&main.toplevel));
    settle(&mut f, &mut bar, &mut c);
    settle(&mut f, &mut bar, &mut c);
    assert_eq!(bar.wlr("dialog").parent, Some(bar.wlr("main").handle.clone()));
    let late = taskbar(&mut f);
    assert_eq!(late.wlr("dialog").parent, Some(late.wlr("main").handle.clone()));

    dialog.toplevel.set_parent(None);
    settle(&mut f, &mut bar, &mut c);
    settle(&mut f, &mut bar, &mut c);
    assert_eq!(bar.wlr("dialog").parent, None);
}

#[test]
fn version_1_gets_no_newer_events() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    let dialog = window(&mut f, &mut c, "dialog");
    let main = window(&mut f, &mut c, "main");
    dialog.toplevel.set_parent(Some(&main.toplevel));
    f.roundtrip(&mut c);
    f.state.fullscreen(&f.window(&main), None);
    f.state.after_round();
    let mut bar = f.client_with(Trust::Direct(vec![Group::Windows]));
    bar.wlr_list_version(1);
    f.roundtrip(&mut bar);
    assert_eq!(bar.wlr("main").state, [State::Activated]);
    assert_eq!(bar.wlr("dialog").count("parent"), 0);
}

#[test]
fn dead_handles_do_nothing() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut bar = taskbar(&mut f);
    let mut c = f.client();
    let a = window(&mut f, &mut c, "a");
    let b = window(&mut f, &mut c, "b");
    f.roundtrip(&mut bar);
    let handle = bar.wlr("a").handle.clone();
    let seat = bar.state.seat.clone().unwrap();
    let every_request = || {
        handle.activate(&seat);
        handle.set_maximized();
        handle.unset_maximized();
        handle.set_fullscreen(None);
        handle.unset_fullscreen();
        handle.set_minimized();
        handle.unset_minimized();
        handle.close();
    };

    // Gone, but not told yet: both arrive in the same round.
    let wa = f.window(&a);
    let wb = f.window(&b);
    destroy(&a);
    c.conn.flush().unwrap();
    every_request();
    settle(&mut f, &mut bar, &mut c);
    every_request();
    settle(&mut f, &mut bar, &mut c);
    assert!(!wa.alive());
    assert!(!f.state.all_windows().contains(&wa));
    assert_eq!(f.state.focused_window(), Some(wb.clone()));
    handle.destroy();

    // A destroyed handle is not announced again.
    bar.wlr("b").handle.destroy();
    b.toplevel.set_title("renamed".into());
    settle(&mut f, &mut bar, &mut c);
    settle(&mut f, &mut bar, &mut c);
    let announced = bar.state.wlr_windows.len();
    assert_eq!(announced, 2);

    // A client that leaves right after a request.
    let mut leaving = taskbar(&mut f);
    f.roundtrip(&mut leaving);
    leaving.wlr("renamed").handle.set_minimized();
    leaving.conn.flush().unwrap();
    drop(leaving);
    settle(&mut f, &mut bar, &mut c);
    f.state.activate(&wb);
    settle(&mut f, &mut bar, &mut c);
    assert_eq!(f.state.focused_window(), Some(wb));
}

#[test]
fn stopping_ends_new_windows_only() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut bar = f.client_with(Trust::Direct(vec![Group::Windows]));
    let manager = bar.wlr_list();
    let mut c = f.client();
    let a = window(&mut f, &mut c, "a");
    f.roundtrip(&mut bar);
    manager.stop();
    f.roundtrip(&mut bar);
    assert!(bar.state.wlr_finished);

    window(&mut f, &mut c, "b");
    bar.wlr("a").handle.set_minimized();
    settle(&mut f, &mut bar, &mut c);
    assert_eq!(bar.state.wlr_windows.len(), 1, "no new windows");
    assert_eq!(bar.wlr("a").state, [State::Minimized], "still kept up to date");
    destroy(&a);
    settle(&mut f, &mut bar, &mut c);
    settle(&mut f, &mut bar, &mut c);
    assert_eq!(bar.state.wlr_windows[0].count("closed"), 1);
}

#[test]
fn rectangles_are_kept_and_checked() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut bar = taskbar(&mut f);
    let mut c = f.client();
    let a = window(&mut f, &mut c, "a");
    let wa = f.window(&a);
    f.roundtrip(&mut bar);
    let surface = bar.state.compositor().create_surface(&bar.qh, ());
    let handle = bar.wlr("a").handle.clone();
    handle.set_rectangle(&surface, 10, 20, 30, 40);
    f.roundtrip(&mut bar);
    let rect = wa.data().taskbar_rect.as_ref().map(|(_, rect)| *rect);
    let expected = smithay::utils::Rectangle::new((10, 20).into(), (30, 40).into());
    assert_eq!(rect, Some(expected));
    handle.set_rectangle(&surface, 0, 0, 0, 0);
    f.roundtrip(&mut bar);
    assert!(wa.data().taskbar_rect.is_none());

    handle.set_rectangle(&surface, 0, 0, -1, 5);
    assert!(handle.is_alive());
    bar.conn.flush().unwrap();
    f.dispatch();
    let refused = (0..20).any(|_| {
        f.dispatch();
        let read = bar.queue.prepare_read().map(|guard| guard.read());
        read.is_some_and(|r| r.is_err()) && bar.conn.flush().is_err()
    });
    assert!(refused, "a protocol error");
}
