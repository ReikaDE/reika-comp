// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The menu of snap layouts, with a shell that shows it
//! (`reika_shell_snap_menu_v1`).

mod common;

use std::time::Duration;

use common::{shell::Menu, *};
use reika_comp::{
    privilege::{Group, Trust},
    shell::ReikaWindow,
};
use reika_protocols::client::shell::reika_shell_snap_menu_v1::ReikaShellSnapMenuV1;
use smithay::{
    backend::input::{ButtonState, InputTime, KeyState},
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State,
    utils::{Logical, Point, Rectangle},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
};

const BLUE: u32 = 0xff33_6699;
const KEY_LEFTMETA: u32 = 125 + 8;
const KEY_Z: u32 = 44 + 8;
/// Longer than the pointer rests before the menu opens.
const REST: Duration = Duration::from_millis(450);
/// Not long enough for it.
const PASSING: Duration = Duration::from_millis(150);
/// Longer than the pointer may be away from the menu.
const AWAY: Duration = Duration::from_millis(400);
const WHOLE: u32 = 25200;

/// Two windows, `b` in front with the keyboard, and a shell.
struct Desk {
    f: Fixture,
    c: TestClient,
    bar: TestClient,
    menu: ReikaShellSnapMenuV1,
    windows: Vec<TestWindow>,
}

fn window(f: &mut Fixture, c: &mut TestClient, title: &str, framed: bool) -> TestWindow {
    let w = c.toplevel(framed);
    w.toplevel.set_title(title.into());
    f.roundtrip(c);
    for _ in 0..2 {
        c.ack_and_draw(&w, Some((400, 300)), BLUE);
        f.roundtrip(c);
    }
    w
}

fn centre(r: Rectangle<i32, Logical>) -> (f64, f64) {
    let c = r.to_f64();
    (c.loc.x + c.size.w / 2.0, c.loc.y + c.size.h / 2.0)
}

impl Desk {
    fn new(outputs: &[&str]) -> Desk {
        let mut f = Fixture::new(outputs);
        let mut c = f.client();
        let windows = ["a", "b"].map(|t| window(&mut f, &mut c, t, true)).into();
        let mut bar = f.client_with(Trust::Direct(vec![Group::Windows]));
        bar.wlr_list();
        bar.ext_list();
        let menu = bar.shell().get_snap_menu(&bar.queue.handle(), ());
        f.roundtrip(&mut bar);
        let mut d = Desk {
            f,
            c,
            bar,
            menu,
            windows,
        };
        // Apart, so that both buttons are free.
        d.place(0, (100, 500));
        d.place(1, (700, 100));
        d
    }

    fn server(&self, index: usize) -> ReikaWindow {
        self.f.window(&self.windows[index])
    }

    fn place(&mut self, index: usize, at: (i32, i32)) {
        let window = self.server(index);
        self.f.state.set_window_location(&window, at.into());
        self.sync();
    }

    fn sync(&mut self) {
        self.f.roundtrip(&mut self.bar);
        self.f.roundtrip(&mut self.c);
    }

    fn wait(&mut self, time: Duration) {
        self.f.pump_until(time, |_| false);
        self.sync();
    }

    /// A window's maximize button on the screen.
    fn button(&self, index: usize) -> Rectangle<i32, Logical> {
        let window = self.server(index);
        let mut button = window.maximize_button();
        button.loc += self.f.state.window_location(&window).expect("on the screen");
        button
    }

    fn point(&mut self, (x, y): (f64, f64)) {
        self.f.move_pointer(x, y);
    }

    /// The menu that is open.
    fn shown(&self) -> Option<Menu> {
        self.bar.state.shell.snap_menu.last().cloned().flatten()
    }

    fn open(&mut self, index: usize) -> Menu {
        // It has to come to the button.
        self.point((5.0, 1000.0));
        self.point(centre(self.button(index)));
        self.wait(REST);
        self.shown().expect("it opened")
    }

    fn key(&mut self) {
        self.f.key(KEY_LEFTMETA, KeyState::Pressed);
        self.f.tap(KEY_Z);
        self.f.key(KEY_LEFTMETA, KeyState::Released);
        self.sync();
    }

    /// The program draws at the size it was asked for last.
    fn follow(&mut self, index: usize) -> Rectangle<i32, Logical> {
        let size = self.c.last_configure(&self.windows[index]).size;
        self.c.ack_and_draw(&self.windows[index], Some(size), BLUE);
        self.f.roundtrip(&mut self.c);
        self.f
            .state
            .space
            .element_geometry(&self.server(index))
            .expect("on the screen")
    }

    /// The shell's menu, as a surface at the top left corner.
    fn surface(&mut self, layer: Layer, keyboard: KeyboardInteractivity) -> TestLayer {
        let surface = self
            .bar
            .layer(layer, Anchor::Top | Anchor::Left, (228, 140), -1, keyboard);
        self.f.roundtrip(&mut self.bar);
        self.bar.draw_layer(&surface, BLUE);
        self.f.roundtrip(&mut self.bar);
        surface
    }
}

#[test]
fn resting_on_maximize_opens_it_and_a_zone_places_the_window() {
    let mut d = Desk::new(&["1920x1080"]);
    // The window behind, which does not have the keyboard.
    let menu = d.open(0);
    let button = d.button(0);
    assert!(!menu.by_key);
    assert_eq!(menu.output, "HEADLESS-1");
    let (at, size) = (button.loc, button.size);
    assert_eq!(menu.button, (at.x, at.y, size.w, size.h));
    let listed = d.bar.state.ext_windows.iter().find(|w| w.title == "a");
    assert_eq!(menu.identifier, listed.expect("listed").identifier);
    assert_eq!(d.f.state.focused_window(), Some(d.server(1)), "the focus stays");

    // The right third.
    d.menu.choose(menu.serial, WHOLE / 3 * 2, 0, WHOLE, WHOLE);
    d.sync();
    assert_eq!(d.shown(), None);
    assert_eq!(d.follow(0), Rectangle::new((1282, 8).into(), (630, 1064).into()));
    assert_eq!(d.f.state.focused_window(), Some(d.server(0)));
    assert_eq!(d.f.state.space.elements().last(), Some(&d.server(0)), "raised");

    // Its button is elsewhere now, and the pointer is not on it.
    d.wait(REST);
    assert_eq!(d.shown(), None);

    // The whole area is maximized, and choosing it again changes nothing.
    for _ in 0..2 {
        let menu = d.open(0);
        d.menu.choose(menu.serial, 0, 0, WHOLE, WHOLE);
        d.sync();
        assert_eq!(d.follow(0), Rectangle::from_size((1920, 1080).into()));
        assert!(d.server(0).has_state(State::Maximized));
    }
    // From there into a zone, and back to where it was at first.
    let menu = d.open(0);
    d.menu.choose(menu.serial, 0, 0, WHOLE / 2, WHOLE / 2);
    d.sync();
    assert_eq!(d.follow(0).loc, (8, 8).into());
    let window = d.server(0);
    d.f.state.restore_window(&window);
    d.sync();
    assert_eq!(d.follow(0).loc, (100, 500).into());
}

#[test]
fn passing_over_the_button_or_clicking_it_does_not_open_it() {
    let mut d = Desk::new(&["1920x1080"]);
    let button = centre(d.button(1));
    d.point(button);
    d.wait(PASSING);
    d.point((400.0, 50.0));
    d.wait(REST);
    // Minimize and close have none.
    d.point((button.0 + 28.0, button.1));
    d.wait(REST);
    d.point((button.0 - 28.0, button.1));
    d.wait(REST);
    assert_eq!(d.bar.state.shell.snap_menu, []);

    // A press ends the waiting, also when it is let go elsewhere.
    d.point(button);
    d.f.state
        .pointer_button(BTN_LEFT, ButtonState::Pressed, InputTime::now());
    d.point((button.0 + 1.0, button.1));
    d.wait(REST);
    d.point((button.0, button.1 + 60.0));
    d.f.state
        .pointer_button(BTN_LEFT, ButtonState::Released, InputTime::now());
    d.wait(REST);
    assert_eq!(d.bar.state.shell.snap_menu, []);
    assert!(!d.server(1).pending_has(State::Maximized));
}

#[test]
fn a_click_on_the_button_maximizes_while_it_is_open() {
    let mut d = Desk::new(&["1920x1080"]);
    d.open(1);
    // The shell hangs: nothing is read from it until after the click.
    let (x, y) = centre(d.button(1));
    d.f.click(x, y);
    assert!(d.server(1).pending_has(State::Maximized));
    d.wait(REST);
    assert_eq!(d.shown(), None);
}

#[test]
fn it_stays_while_the_pointer_is_on_the_button_or_the_menu() {
    let mut d = Desk::new(&["1920x1080"]);
    let menu = d.open(1);
    let surface = d.surface(Layer::Overlay, KeyboardInteractivity::None);
    // Over the desktop to the menu, quickly.
    d.point((500.0, 300.0));
    d.wait(PASSING);
    d.point((100.0, 100.0));
    d.wait(AWAY);
    assert_eq!(d.shown(), Some(menu.clone()));
    // A press on it is the shell's.
    d.f.click(100.0, 100.0);
    d.sync();
    assert_eq!(d.shown(), Some(menu.clone()));
    // Back to the button, without another menu.
    d.point(centre(d.button(1)));
    d.wait(REST);
    assert_eq!(d.shown(), Some(menu));
    // Away from both.
    d.point((500.0, 300.0));
    d.wait(AWAY);
    assert_eq!(d.shown(), None);
    drop(surface);

    // A panel is not the menu, and a press beside it closes it at once.
    d.surface(Layer::Top, KeyboardInteractivity::None);
    d.open(1);
    d.f.click(500.0, 900.0);
    d.sync();
    assert_eq!(d.shown(), None);
}

#[test]
fn the_key_opens_it_for_the_focused_window() {
    let mut d = Desk::new(&["1920x1080"]);
    d.key();
    let menu = d.shown().expect("it opened");
    let id = wayland_client::Proxy::id(&d.windows[1].surface).protocol_id();
    assert!(menu.by_key);
    let at = d.button(1).loc;
    assert_eq!((menu.button.0, menu.button.1), (at.x, at.y));
    // The pointer does not matter.
    d.point((20.0, 20.0));
    d.point((500.0, 900.0));
    d.wait(AWAY);
    assert_eq!(d.shown(), Some(menu.clone()));
    // The menu has the keyboard; choosing gives it back to the window.
    let surface = d.surface(Layer::Overlay, KeyboardInteractivity::Exclusive);
    d.sync();
    assert_eq!(d.c.state.keyboard_focus, None, "the menu has it");
    d.menu.choose(menu.serial, 0, 0, WHOLE / 3, WHOLE);
    surface.layer_surface.destroy();
    surface.surface.destroy();
    d.sync();
    d.sync();
    assert_eq!(d.shown(), None);
    assert_eq!(d.follow(1), Rectangle::new((8, 8).into(), (629, 1064).into()));
    assert_eq!(d.c.state.keyboard_focus, Some(id));

    // The key again closes it.
    d.key();
    assert!(d.shown().is_some());
    d.key();
    assert_eq!(d.shown(), None);
    assert_eq!(d.f.state.focused_window(), Some(d.server(1)));
}

#[test]
fn a_window_with_its_own_title_bar_has_it_by_key() {
    let mut d = Desk::new(&["1920x1080"]);
    let own = window(&mut d.f, &mut d.c, "own", false);
    d.windows.push(own);
    d.place(2, (300, 200));
    // Where a button would be there is nothing of the compositor's.
    d.point(centre(d.button(2)));
    d.wait(REST);
    assert_eq!(d.shown(), None);
    d.key();
    let menu = d.shown().expect("it opened");
    // At the right of its top.
    let (x, y, w, h) = menu.button;
    let window = Rectangle::<i32, Logical>::new((300, 200).into(), (400, 300).into());
    assert!(window.contains_rect(Rectangle::new(Point::from((x, y)), (w, h).into())));
    assert!(x > 600 && y < 210, "{x}, {y}");
    d.menu.choose(menu.serial, WHOLE / 2, WHOLE / 2, WHOLE, WHOLE);
    d.sync();
    assert_eq!(d.follow(2), Rectangle::new((964, 544).into(), (948, 528).into()));
}

#[test]
fn it_closes_when_its_window_goes_or_moves() {
    let mut d = Desk::new(&["1920x1080", "1280x800"]);
    type Change = fn(&mut Desk);
    let changes: [(&str, Change); 6] = [
        ("moved", |d| d.place(1, (720, 140))),
        ("other screen", |d| {
            let w = d.server(1);
            d.f.state.move_to_screen(&w, true);
        }),
        ("fullscreen", |d| {
            let w = d.server(1);
            d.f.state.fullscreen(&w, None);
            d.sync();
            d.f.state.unfullscreen(&w);
        }),
        ("minimized", |d| {
            let w = d.server(1);
            d.f.state.minimize(&w);
            d.sync();
            d.f.state.activate(&w);
        }),
        ("desktop", |d| {
            d.f.state.switch_desktop(1);
            d.sync();
            d.f.state.switch_desktop(0);
        }),
        ("closed", |d| {
            let w = d.windows.pop().expect("a window");
            w.decoration.as_ref().expect("framed").destroy();
            w.toplevel.destroy();
            w.xdg_surface.destroy();
            w.surface.destroy();
            d.sync();
        }),
    ];
    for (name, change) in changes {
        let w = d.server(1);
        d.f.state.activate(&w);
        d.sync();
        d.key();
        let menu = d.shown().unwrap_or_else(|| panic!("{name}: it opened"));
        change(&mut d);
        d.sync();
        assert_eq!(d.shown(), None, "{name}");
        // Too late.
        d.menu.choose(menu.serial, 0, 0, WHOLE, WHOLE);
        d.menu.cancel(menu.serial);
        d.sync();
        if name != "closed" {
            assert!(!d.server(1).pending_has(State::Maximized), "{name}");
        }
        d.sync();
    }
}

#[test]
fn the_menu_is_on_the_windows_screen() {
    let mut d = Desk::new(&["1920x1080", "1280x800"]);
    d.place(1, (2000, 60));
    let menu = d.open(1);
    assert_eq!(menu.output, "HEADLESS-2");
    let at = d.button(1).loc;
    assert_eq!((menu.button.0, menu.button.1), (at.x - 1920, at.y));
    d.menu.choose(menu.serial, 0, 0, WHOLE / 2, WHOLE);
    d.sync();
    assert_eq!(d.follow(1), Rectangle::new((1928, 8).into(), (628, 784).into()));
}

#[test]
fn a_shell_that_leaves_does_not_matter() {
    let mut d = Desk::new(&["1920x1080"]);
    d.open(1);
    d.menu.destroy();
    d.sync();
    assert!(d.f.state.snap_menu.is_none());
    let seen = d.bar.state.shell.snap_menu.len();
    // Nobody shows one now.
    d.point((500.0, 900.0));
    d.point(centre(d.button(1)));
    d.wait(REST);
    d.key();
    assert!(d.f.state.snap_menu.is_none());
    assert_eq!(d.bar.state.shell.snap_menu.len(), seen);
    // One that comes later does.
    let shell = d.bar.shell();
    d.menu = shell.get_snap_menu(&d.bar.queue.handle(), ());
    d.sync();
    d.bar.state.shell.snap_menu.clear();
    d.key();
    let menu = d.shown().expect("it opened");
    d.menu.cancel(menu.serial);
    d.sync();
    assert_eq!(d.shown(), None);
}
