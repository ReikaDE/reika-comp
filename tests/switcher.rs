// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The window switcher with a shell that shows it (`reika_shell_switcher_v1`).
//! Without one, `window_management` and `desktops` have it.

mod common;

use std::time::Duration;

use common::{shell::Switch, *};
use reika_comp::{
    privilege::{Group, Trust},
    shell::ReikaWindow,
};
use reika_protocols::client::shell::reika_shell_switcher_v1::ReikaShellSwitcherV1;
use smithay::{
    backend::input::KeyState, reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State,
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
};

const BLUE: u32 = 0xff33_6699;
/// Longer than the compositor waits before it tells the shell.
const HELD: Duration = Duration::from_millis(200);
const GRAVE: u32 = 41 + 8;
const ESC: u32 = 1 + 8;
const KEY_LEFTSHIFT: u32 = 42 + 8;
const KEY_LEFT: u32 = 105 + 8;

/// Three windows, `c` in front with the keyboard, and a shell.
struct Desk {
    f: Fixture,
    c: TestClient,
    bar: TestClient,
    switcher: ReikaShellSwitcherV1,
    windows: Vec<TestWindow>,
}

fn window(f: &mut Fixture, c: &mut TestClient, title: &str, app: &str) -> TestWindow {
    let w = c.toplevel(true);
    w.toplevel.set_title(title.into());
    w.toplevel.set_app_id(app.into());
    f.roundtrip(c);
    for _ in 0..2 {
        c.ack_and_draw(&w, Some((400, 300)), BLUE);
        f.roundtrip(c);
    }
    w
}

fn close(w: &TestWindow) {
    if let Some(decoration) = &w.decoration {
        decoration.destroy();
    }
    w.toplevel.destroy();
    w.xdg_surface.destroy();
    w.surface.destroy();
}

impl Desk {
    fn new() -> Desk {
        let mut f = Fixture::new(&["1920x1080"]);
        let mut c = f.client();
        let windows = [("a", "one"), ("b", "two"), ("c", "one")]
            .map(|(title, app)| window(&mut f, &mut c, title, app))
            .into();
        let mut bar = f.client_with(Trust::Direct(vec![Group::Windows]));
        bar.wlr_list();
        bar.ext_list();
        let shell = bar.shell();
        let switcher = shell.get_switcher(&bar.queue.handle(), ());
        f.roundtrip(&mut bar);
        Desk {
            f,
            c,
            bar,
            switcher,
            windows,
        }
    }

    fn id(&self, title: &str) -> String {
        let mut windows = self.bar.state.ext_windows.iter();
        windows
            .find(|w| w.title == title)
            .expect("listed")
            .identifier
            .clone()
    }

    fn title(&self, id: &str) -> String {
        let mut windows = self.bar.state.ext_windows.iter();
        windows
            .find(|w| w.identifier == id)
            .expect("listed")
            .title
            .clone()
    }

    fn press(&mut self, keys: &[u32]) {
        for &key in keys {
            self.f.key(key, KeyState::Pressed);
        }
    }

    fn release(&mut self, keys: &[u32]) {
        for &key in keys {
            self.f.key(key, KeyState::Released);
        }
    }

    /// The switcher is open: Alt is held after Alt+Tab.
    fn open(&mut self) {
        self.press(&[KEY_LEFTALT, KEY_TAB]);
        self.release(&[KEY_TAB]);
        self.wait();
        assert_eq!(self.told(), "c [b] a");
    }

    fn wait(&mut self) {
        self.f.pump_until(HELD, |_| false);
        self.sync();
    }

    fn sync(&mut self) {
        self.f.roundtrip(&mut self.bar);
        self.f.roundtrip(&mut self.c);
    }

    fn state(&self) -> Option<Switch> {
        self.bar.state.shell.switcher.last().cloned().flatten()
    }

    /// The state the shell was told last: titles, the selected one in brackets.
    fn told(&self) -> String {
        let Some(state) = self.state() else {
            return "none".into();
        };
        let names = state.windows.iter().map(|id| {
            let title = self.title(id);
            if *id == state.selected {
                format!("[{title}]")
            } else {
                title
            }
        });
        names.collect::<Vec<_>>().join(" ")
    }

    /// The window with the keyboard, which is also the only active one.
    fn focused(&self) -> Option<ReikaWindow> {
        let focused = self.f.state.focused_window();
        let windows = self.f.state.focus_order.iter();
        let active: Vec<_> = windows
            .filter(|w| w.pending_has(State::Activated))
            .cloned()
            .collect();
        assert_eq!(active, Vec::from_iter(focused.clone()));
        focused
    }

    fn server(&self, index: usize) -> ReikaWindow {
        self.f.window(&self.windows[index])
    }

    fn top(&self) -> ReikaWindow {
        self.f.state.space.elements().last().cloned().expect("a window")
    }
}

#[test]
fn a_quick_switch_does_not_involve_the_shell() {
    let mut d = Desk::new();
    assert_eq!(d.focused(), Some(d.server(2)));
    d.press(&[KEY_LEFTALT, KEY_TAB]);
    d.sync();
    // Nobody takes Alt for a request for a menu, and nothing moves yet.
    assert_eq!(d.c.state.keyboard_focus, None);
    assert_eq!(d.top(), d.server(2));
    d.release(&[KEY_TAB, KEY_LEFTALT]);
    assert_eq!(d.focused(), Some(d.server(1)));
    assert_eq!(d.top(), d.server(1));
    d.wait();
    assert_eq!(d.bar.state.shell.switcher, [], "the shell heard nothing");

    // And back: the order changed.
    d.press(&[KEY_LEFTALT, KEY_TAB]);
    d.release(&[KEY_TAB, KEY_LEFTALT]);
    assert_eq!(d.focused(), Some(d.server(2)));
}

#[test]
fn holding_the_keys_shows_it_and_letting_go_switches() {
    let mut d = Desk::new();
    d.open();
    let state = d.state().unwrap();
    assert_eq!(state.output, "HEADLESS-1");
    assert_eq!(d.top(), d.server(2), "windows stay where they are");

    d.f.tap(KEY_TAB);
    d.sync();
    assert_eq!(d.told(), "c b [a]");
    d.f.tap(KEY_TAB);
    d.sync();
    assert_eq!(d.told(), "[c] b a");
    d.press(&[KEY_LEFTSHIFT]);
    d.f.tap(KEY_TAB);
    d.release(&[KEY_LEFTSHIFT]);
    d.sync();
    assert_eq!(d.told(), "c b [a]");
    assert_eq!(d.state().unwrap().serial, state.serial);

    d.release(&[KEY_LEFTALT]);
    d.sync();
    assert_eq!(d.told(), "none");
    assert_eq!(d.focused(), Some(d.server(0)));
    assert_eq!(d.top(), d.server(0));
}

#[test]
fn escape_gives_the_keyboard_back() {
    let mut d = Desk::new();
    let keys = d.c.state.keys.len();
    d.open();
    // What is typed meanwhile goes nowhere.
    d.f.tap(KEY_LEFT);
    d.f.tap(ESC);
    d.sync();
    assert_eq!(d.told(), "none");
    assert_eq!(d.focused(), Some(d.server(2)));
    d.release(&[KEY_LEFTALT]);
    d.sync();
    assert_eq!(d.focused(), Some(d.server(2)));
    let typed: Vec<u32> = d.c.state.keys[keys..].iter().map(|k| k.0).collect();
    assert!(
        !typed.contains(&(ESC - 8)) && !typed.contains(&(KEY_LEFT - 8)),
        "{typed:?}"
    );
    // Escape is an ordinary key again.
    d.f.tap(ESC);
    d.sync();
    assert_eq!(d.c.state.keys.last(), Some(&(ESC - 8, false)));
}

#[test]
fn the_focused_apps_windows_only() {
    let mut d = Desk::new();
    d.press(&[KEY_LEFTALT, GRAVE]);
    d.release(&[GRAVE]);
    d.wait();
    assert_eq!(d.told(), "c [a]");
    // Tab goes on through all of them.
    d.f.tap(KEY_TAB);
    d.sync();
    assert_eq!(d.told(), "[c] b a");
    d.f.tap(GRAVE);
    d.sync();
    assert_eq!(d.told(), "c [a]");
    d.release(&[KEY_LEFTALT]);
    assert_eq!(d.focused(), Some(d.server(0)));
}

#[test]
fn windows_come_and_go_meanwhile() {
    let mut d = Desk::new();
    d.open();
    // The selected one closes: the next in its place is.
    close(&d.windows[1]);
    d.sync();
    d.sync();
    assert_eq!(d.told(), "c [a]");
    // A new one joins them, but gets no keys that are held for the switcher.
    let new = window(&mut d.f, &mut d.c, "new", "three");
    d.sync();
    assert_eq!(d.told(), "c new [a]");
    assert_eq!(d.c.state.keyboard_focus, None);
    d.release(&[KEY_LEFTALT]);
    assert_eq!(d.focused(), Some(d.server(0)));
    drop(new);
}

#[test]
fn the_last_window_closing_ends_it() {
    let mut d = Desk::new();
    d.open();
    for w in &d.windows {
        close(w);
    }
    d.sync();
    d.sync();
    assert_eq!(d.told(), "none");
    d.release(&[KEY_LEFTALT]);
    assert_eq!(d.focused(), None);
}

#[test]
fn a_shell_that_leaves_or_hangs_does_not_matter() {
    let mut d = Desk::new();
    // It hangs: nothing is read from it, or by it.
    d.press(&[KEY_LEFTALT, KEY_TAB]);
    d.release(&[KEY_TAB]);
    d.f.pump_until(HELD, |_| false);
    d.f.tap(KEY_TAB);
    d.release(&[KEY_LEFTALT]);
    assert_eq!(d.focused(), Some(d.server(0)));

    // It leaves while the switcher is open.
    d.press(&[KEY_LEFTALT, KEY_TAB]);
    d.release(&[KEY_TAB]);
    d.wait();
    d.switcher.destroy();
    d.sync();
    d.f.tap(KEY_TAB);
    d.release(&[KEY_LEFTALT]);
    assert_eq!(d.focused(), Some(d.server(1)));

    // Without one, windows come forward as they are passed.
    d.press(&[KEY_LEFTALT, KEY_TAB]);
    d.release(&[KEY_TAB]);
    assert_eq!(d.focused(), Some(d.server(0)));
    assert_eq!(d.top(), d.server(0));
    d.f.tap(ESC);
    assert_eq!(d.focused(), Some(d.server(1)));
    assert_eq!(d.top(), d.server(1));
}

#[test]
fn the_latest_shell_shows_it() {
    let mut d = Desk::new();
    let mut other = d.f.client_with(Trust::Direct(vec![Group::Windows]));
    let shell = other.shell();
    let newer = shell.get_switcher(&other.queue.handle(), ());
    d.f.roundtrip(&mut other);
    d.press(&[KEY_LEFTALT, KEY_TAB]);
    d.wait();
    d.f.roundtrip(&mut other);
    assert_eq!(d.bar.state.shell.switcher, []);
    assert_eq!(other.state.shell.switcher.len(), 1);
    d.release(&[KEY_TAB, KEY_LEFTALT]);
    newer.destroy();
    d.f.roundtrip(&mut other);
    d.press(&[KEY_LEFTALT, KEY_TAB]);
    d.wait();
    assert_eq!(d.told(), "b [c] a");
}

#[test]
fn the_pointer_selects_and_chooses() {
    let mut d = Desk::new();
    d.open();
    let serial = d.state().unwrap().serial;
    let (a, b) = (d.id("a"), d.id("b"));
    d.switcher.select(serial, a.clone());
    d.sync();
    assert_eq!(d.told(), "c b [a]");
    // Neither a window that is not there nor another switcher's counts.
    d.switcher.select(serial, "nothing".into());
    d.switcher.select(serial.wrapping_sub(1), b.clone());
    d.switcher.choose(serial.wrapping_sub(1), b.clone());
    d.switcher.cancel(serial.wrapping_sub(1));
    d.sync();
    assert_eq!(d.told(), "c b [a]");

    d.switcher.choose(serial, b.clone());
    d.sync();
    assert_eq!(d.told(), "none");
    assert_eq!(d.focused(), Some(d.server(1)));
    // It comes too late.
    d.switcher.choose(serial, a);
    d.sync();
    d.release(&[KEY_LEFTALT]);
    assert_eq!(d.focused(), Some(d.server(1)));

    d.press(&[KEY_LEFTALT, KEY_TAB]);
    d.wait();
    let serial = d.state().unwrap().serial;
    d.switcher.cancel(serial);
    d.sync();
    assert_eq!(d.told(), "none");
    assert_eq!(d.focused(), Some(d.server(1)));
}

#[test]
fn a_press_beside_it_cancels() {
    let mut d = Desk::new();
    let anchor = Anchor::Top | Anchor::Left;
    // The shell's surfaces are on another connection than its window list.
    let mut surfaces = d.f.client();
    let host = surfaces.layer(Layer::Overlay, anchor, (200, 200), 0, KeyboardInteractivity::None);
    d.f.roundtrip(&mut surfaces);
    surfaces.draw_layer(&host, BLUE);
    d.f.roundtrip(&mut surfaces);
    d.open();
    d.f.click(100.0, 100.0);
    d.sync();
    assert_eq!(d.told(), "c [b] a", "on the switcher");
    d.f.click(1900.0, 1000.0);
    d.sync();
    assert_eq!(d.told(), "none");
    d.release(&[KEY_LEFTALT]);
    assert_eq!(d.top(), d.server(2), "it did not switch");
}

#[test]
fn a_taskbar_ends_it() {
    let mut d = Desk::new();
    d.open();
    let seat = d.bar.state.seat.clone().expect("a seat");
    d.bar.wlr("a").handle.activate(&seat);
    d.sync();
    assert_eq!(d.told(), "none");
    d.release(&[KEY_LEFTALT]);
    assert_eq!(d.focused(), Some(d.server(0)));
}

#[test]
fn minimized_windows_are_in_it_unless_the_settings_say_no() {
    let mut d = Desk::new();
    let b = d.server(1);
    d.f.state.minimize(&b);
    d.open();
    d.release(&[KEY_LEFTALT]);
    assert_eq!(d.focused(), Some(b.clone()), "restored");

    d.f.state.minimize(&b);
    d.f.state.settings.switcher.minimized = false;
    d.press(&[KEY_LEFTALT, KEY_TAB]);
    d.wait();
    assert_eq!(d.told(), "c [a]");
}

#[test]
fn locking_ends_it() {
    let mut d = Desk::new();
    d.open();
    let (_locker, _lock, _surfaces) = d.f.lock(BLUE);
    d.sync();
    assert_eq!(d.told(), "none");
    d.release(&[KEY_LEFTALT]);
    assert!(d.f.state.is_locked());
}
