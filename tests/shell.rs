// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `reika_shell_v1` (the launcher, the primary screen, and the window
//! extras), and moving windows to another screen.

mod common;

use common::{shell::Place, *};
use reika_comp::{
    config::{Action, Mods},
    outputs::OutputRule,
    privilege::{Group, Trust},
    shell::FramePart,
};
use smithay::{
    backend::input::{ButtonState, InputTime, KeyState},
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as Xdg,
};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::xdg::toplevel_icon::v1::client::{
    xdg_toplevel_icon_manager_v1::{self, XdgToplevelIconManagerV1},
    xdg_toplevel_icon_v1::XdgToplevelIconV1,
};

const BLUE: u32 = 0xff33_6699;
const ONE: &str = "HEADLESS-1";
const TWO: &str = "HEADLESS-2";

/// A shell: the window list and the shell protocol.
fn shell(
    f: &mut Fixture,
) -> (
    TestClient,
    reika_protocols::client::shell::reika_shell_manager_v1::ReikaShellManagerV1,
) {
    let mut bar = f.client_with(Trust::Direct(vec![Group::Windows]));
    bar.wlr_list();
    let shell = bar.shell();
    f.roundtrip(&mut bar);
    (bar, shell)
}

fn window(f: &mut Fixture, c: &mut TestClient, title: &str) -> TestWindow {
    let w = c.toplevel(true);
    w.toplevel.set_title(title.into());
    w.toplevel.set_app_id(format!("app.{title}"));
    f.roundtrip(c);
    for _ in 0..2 {
        c.ack_and_draw(&w, Some((400, 300)), BLUE);
        f.roundtrip(c);
    }
    w
}

/// Disconnects a monitor, as its cable going.
fn unplug(f: &mut Fixture, name: &str) {
    reika_comp::backend::headless::set_connected(&mut f.state, name, false);
    f.state.configure_outputs();
    f.state.after_round();
}

#[test]
fn only_the_windows_privilege_shows_the_shell_global() {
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
        let seen = c.state.globals.iter().any(|g| g.1 == "reika_shell_manager_v1");
        assert_eq!(seen, expected, "{groups:?}");
    }
}

#[test]
fn the_launcher_goes_to_the_shell_on_the_pointers_screen() {
    let mut f = Fixture::new(&["1280x800", "1920x1080"]);
    // No shell yet: nothing to tell, and no fallback.
    f.state.run_action(Action::Launcher(None), Mods::default());
    let (mut bar, _shell) = shell(&mut f);
    f.move_pointer(100.0, 100.0);
    f.state
        .run_action(Action::Launcher(Some("false".into())), Mods::default());
    f.move_pointer(1500.0, 100.0);
    f.state.run_action(Action::Launcher(None), Mods::default());
    f.roundtrip(&mut bar);
    assert_eq!(bar.state.shell.launcher, [ONE, TWO]);
    assert!(f.state.has_shell());
    // A tap of Meta, parsed as the built-in setting has it.
    assert_eq!("launcher".parse::<Action>(), Ok(Action::Launcher(None)));
    assert_eq!(
        "launcher fuzzel --dmenu".parse::<Action>(),
        Ok(Action::Launcher(Some("fuzzel --dmenu".into())))
    );
}

#[test]
fn the_overview_goes_to_the_shell_on_the_pointers_screen() {
    let mut f = Fixture::new(&["1280x800", "1920x1080"]);
    // No shell yet: nothing happens.
    f.state.run_action(Action::Overview, Mods::default());
    let (mut bar, _shell) = shell(&mut f);
    f.move_pointer(1500.0, 100.0);
    // Meta+W, as the built-in settings have it.
    f.key(125 + 8, KeyState::Pressed);
    f.tap(17 + 8);
    f.key(125 + 8, KeyState::Released);
    f.roundtrip(&mut bar);
    assert_eq!(bar.state.shell.overview, [TWO]);
    assert!(bar.state.shell.launcher.is_empty(), "not a tap of Meta");
}

#[test]
fn the_clipboards_history_is_asked_for_on_the_pointers_screen() {
    let mut f = Fixture::new(&["1280x800", "1920x1080"]);
    f.state.run_action(Action::Clipboard, Mods::default());
    let (mut bar, _shell) = shell(&mut f);
    f.move_pointer(1500.0, 100.0);
    // Meta+V, as the built-in settings have it.
    f.key(125 + 8, KeyState::Pressed);
    f.tap(47 + 8);
    f.key(125 + 8, KeyState::Released);
    f.roundtrip(&mut bar);
    assert_eq!(bar.state.shell.clipboard, [TWO]);
    assert!(bar.state.shell.launcher.is_empty(), "not a tap of Meta");
    // Not over the lock screen.
    f.lock(0xff00_ff00);
    f.key(125 + 8, KeyState::Pressed);
    f.tap(47 + 8);
    f.key(125 + 8, KeyState::Released);
    f.roundtrip(&mut bar);
    assert_eq!(bar.state.shell.clipboard, [TWO]);
}

#[test]
fn windows_have_their_place_on_their_screen() {
    let mut f = Fixture::new(&["1280x800", "1920x1080"]);
    f.state.set_desktops(2, &[]);
    let mut c = f.client();
    let w = window(&mut f, &mut c, "one");
    let sw = f.window(&w);
    f.state.place(&sw, (1380, 60).into());
    let (mut bar, shell) = shell(&mut f);
    bar.shell_window(&shell, "one");
    bar.clear_window_logs();
    sync(&mut f, &mut bar);
    let size = f.state.space.element_geometry(&sw).unwrap().size;
    let at = |x, y| {
        Some(Place {
            output: TWO.into(),
            frame: (x, y, size.w, size.h),
            screen: (1920, 1080),
        })
    };
    assert_eq!(bar.extras("one").place, at(100, 60));
    assert_eq!(bar.wlr("one").log, ["done"], "applied with the handle's done");

    // On a desktop that is not shown, it keeps its place.
    f.state.move_to_desktop(&sw, 1);
    sync(&mut f, &mut bar);
    f.state.set_window_location(&sw, (1400, 60).into());
    sync(&mut f, &mut bar);
    assert_eq!(bar.extras("one").place, at(120, 60));
    f.state.move_to_desktop(&sw, 0);

    // Dragged by its title bar: the new place comes once, at the end.
    let places = |bar: &TestClient| bar.extras("one").log.iter().filter(|e| *e == "place").count();
    sync(&mut f, &mut bar);
    let before = places(&bar);
    f.move_pointer(1500.0, 70.0);
    let time = InputTime::now();
    f.state.pointer_button(BTN_LEFT, ButtonState::Pressed, time);
    for i in 1..=5 {
        f.move_pointer(1500.0 + 10.0 * f64::from(i), 170.0);
        sync(&mut f, &mut bar);
    }
    assert_eq!(places(&bar), before);
    f.state.pointer_button(BTN_LEFT, ButtonState::Released, time);
    sync(&mut f, &mut bar);
    assert_eq!(places(&bar), before + 1);
    assert_eq!(bar.extras("one").place, at(170, 160));

    // Minimized: nothing new. On the other screen: that one's.
    f.state.minimize(&sw);
    sync(&mut f, &mut bar);
    assert_eq!(places(&bar), before + 1);
    f.state.activate(&sw);
    f.state.move_to_screen(&sw, false);
    sync(&mut f, &mut bar);
    let place = bar.extras("one").place.clone().unwrap();
    assert_eq!((place.output.as_str(), place.screen), (ONE, (1280, 800)));
}

fn sync(f: &mut Fixture, bar: &mut TestClient) {
    f.state.after_round();
    f.roundtrip(bar);
}

#[test]
fn the_primary_screen_is_the_leftmost_unless_the_settings_say() {
    let mut f = Fixture::new(&["1280x800", "1920x1080"]);
    let (mut bar, _shell) = shell(&mut f);
    assert_eq!(bar.state.shell.primary, [ONE]);

    let mut settings = f.state.settings.clone();
    settings.outputs = vec![OutputRule {
        matches: TWO.into(),
        primary: Some(true),
        ..OutputRule::default()
    }];
    f.state.apply_settings(settings.clone());
    f.state.after_round();
    f.roundtrip(&mut bar);
    assert_eq!(bar.state.shell.primary, [ONE, TWO]);

    // The marked one is unplugged: the leftmost of the rest, and back.
    unplug(&mut f, TWO);
    f.state.after_round();
    f.roundtrip(&mut bar);
    assert_eq!(bar.state.shell.primary.last().map(String::as_str), Some(ONE));
    settings.outputs.clear();
    f.state.apply_settings(settings);
    f.state.after_round();
    f.roundtrip(&mut bar);
    let sent = bar.state.shell.primary.len();
    f.state.after_round();
    f.roundtrip(&mut bar);
    assert_eq!(
        bar.state.shell.primary.len(),
        sent,
        "nothing changed, nothing sent"
    );
}

#[test]
fn window_extras_come_with_the_handles_done() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    let w = window(&mut f, &mut c, "one");
    let (mut bar, shell) = shell(&mut f);
    bar.shell_window(&shell, "one");
    bar.clear_window_logs();
    f.state.after_round();
    f.roundtrip(&mut bar);
    let extras = bar.extras("one").clone();
    assert_eq!(extras.attention, Some(false));
    assert_eq!(extras.desktop, Some(1));
    assert_eq!(extras.icon.as_deref(), Some(""));
    assert_eq!(bar.wlr("one").log, ["done"], "applied with the handle's done");

    // Attention, and it ends when the window is activated.
    f.window(&w).data().urgent = true;
    f.state.after_round();
    f.roundtrip(&mut bar);
    assert_eq!(bar.extras("one").attention, Some(true));
    bar.wlr("one").handle.activate(bar.state.seat.as_ref().unwrap());
    f.roundtrip(&mut bar);
    f.state.after_round();
    f.roundtrip(&mut bar);
    assert_eq!(bar.extras("one").attention, Some(false));

    // Another desktop.
    f.state.move_to_desktop(&f.window(&w), 2);
    f.state.after_round();
    f.roundtrip(&mut bar);
    assert_eq!(bar.extras("one").desktop, Some(3));

    // An icon name from xdg-toplevel-icon.
    let icons: XdgToplevelIconManagerV1 = c.bind_global("xdg_toplevel_icon_manager_v1", 1, ());
    let qh = c.queue.handle();
    let icon = icons.create_icon(&qh, ());
    icon.set_name("org.example.one".into());
    icons.set_icon(&w.toplevel, Some(&icon));
    w.surface.commit();
    f.roundtrip(&mut c);
    f.state.after_round();
    f.roundtrip(&mut bar);
    assert_eq!(bar.extras("one").icon.as_deref(), Some("org.example.one"));
    let log = &bar.extras("one").log;
    assert_eq!(log.iter().filter(|e| e.starts_with("icon")).count(), 2, "{log:?}");

    // Nothing more once the object is destroyed; the handle goes on.
    bar.extras("one").window.destroy();
    f.window(&w).data().urgent = true;
    f.state.after_round();
    f.roundtrip(&mut bar);
    assert_eq!(bar.state.shell.windows[0].attention, Some(false));
}

#[test]
fn the_shell_moves_windows_to_other_desktops() {
    let mut f = Fixture::new(&["1280x800"]);
    f.state.set_desktops(3, &[]);
    let mut c = f.client();
    let w = window(&mut f, &mut c, "one");
    let (mut bar, shell) = shell(&mut f);
    let extras = bar.shell_window(&shell, "one");
    f.state.after_round();
    f.roundtrip(&mut bar);
    assert_eq!(bar.extras("one").desktop, Some(1));

    extras.move_to_desktop(3);
    f.roundtrip(&mut bar);
    f.state.after_round();
    f.roundtrip(&mut bar);
    assert_eq!(f.state.window_desk(&f.window(&w)), 2);
    assert_eq!(bar.extras("one").desktop, Some(3));

    // Numbers with no desktop change nothing.
    for number in [0, 4] {
        extras.move_to_desktop(number);
        f.roundtrip(&mut bar);
        f.state.after_round();
        f.roundtrip(&mut bar);
        assert_eq!(bar.extras("one").desktop, Some(3));
    }
}

#[test]
fn windows_move_to_the_other_screen_and_back() {
    let mut f = Fixture::new(&["1280x800", "1920x1080"]);
    let mut c = f.client();
    let w = window(&mut f, &mut c, "one");
    let sw = f.window(&w);
    f.state.place(&sw, (100, 50).into());
    f.state.after_round();
    let size = f.state.space.element_geometry(&sw).unwrap().size;

    // The screens button shows with two screens.
    assert!(sw.data().screens_button);
    f.state.move_to_screen(&sw, true);
    let geo = f.state.space.element_geometry(&sw).unwrap();
    assert_eq!((geo.loc.x, geo.loc.y), (1280 + 100, 50));
    assert_eq!(geo.size, size, "the same logical size");
    // Around at the end: right from the rightmost is the leftmost.
    f.state.move_to_screen(&sw, true);
    assert_eq!(f.state.space.element_location(&sw), Some((100, 50).into()));
    f.state.move_to_screen(&sw, false);
    assert_eq!(f.state.space.element_location(&sw), Some((1380, 50).into()));

    // A maximized window is maximized there.
    f.state.maximize(&sw);
    f.roundtrip(&mut c);
    f.state.move_to_screen(&sw, true);
    assert!(sw.pending_has(Xdg::Maximized));
    assert_eq!(f.state.window_output(&sw).unwrap().name(), ONE);

    // With one screen, no button and no move.
    unplug(&mut f, TWO);
    f.state.after_round();
    assert!(!sw.data().screens_button);
    let before = f.state.space.element_location(&sw);
    f.state.move_to_screen(&sw, true);
    assert_eq!(f.state.space.element_location(&sw), before);
    assert_eq!(
        "move-to-screen left".parse::<Action>(),
        Ok(Action::MoveToScreen { right: false })
    );
    assert!("move-to-screen up".parse::<Action>().is_err());
    let _ = FramePart::Screens;
}

impl Dispatch<XdgToplevelIconManagerV1, ()> for ClientState {
    fn event(
        _: &mut Self,
        _: &XdgToplevelIconManagerV1,
        _: xdg_toplevel_icon_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgToplevelIconV1, ()> for ClientState {
    fn event(
        _: &mut Self,
        _: &XdgToplevelIconV1,
        _: <XdgToplevelIconV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
