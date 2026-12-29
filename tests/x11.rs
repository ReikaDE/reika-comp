// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 1 M2: XWayland. Each test starts a real Xwayland and drives it with
//! an X11 client (`x11rb`). Needs the `Xwayland` binary.

mod common;

use std::time::Duration;

use common::{
    clipboard::{Device, Kind, Pipe, TEXT},
    *,
};
use reika_comp::{Reika, focus::KeyboardFocus, shell::ReikaWindow};
use smithay::{
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Activated,
    utils::{Logical, Point, Rectangle},
};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xproto::{
            AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux, ConnectionExt,
            CreateWindowAux, EventMask, PropMode, SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, WindowClass,
        },
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

const WAIT: Duration = Duration::from_secs(10);

struct X {
    conn: RustConnection,
    root: u32,
}

impl X {
    fn connect(display: u32) -> X {
        let (conn, screen) = x11rb::connect(Some(&format!(":{display}"))).expect("X connection");
        let root = conn.setup().roots[screen].root;
        X { conn, root }
    }

    fn atom(&self, name: &str) -> u32 {
        self.conn
            .intern_atom(false, name.as_bytes())
            .unwrap()
            .reply()
            .unwrap()
            .atom
    }

    /// Creates (but does not map) a window.
    fn window(&self, (x, y): (i16, i16), (w, h): (u16, u16), override_redirect: bool) -> u32 {
        let id = self.conn.generate_id().unwrap();
        let aux = CreateWindowAux::new()
            .background_pixel(0x0033_6699)
            .override_redirect(u32::from(override_redirect));
        self.conn
            .create_window(
                0,
                id,
                self.root,
                x,
                y,
                w,
                h,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &aux,
            )
            .unwrap();
        self.conn
            .change_property8(
                PropMode::REPLACE,
                id,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                b"x11 test",
            )
            .unwrap();
        id
    }

    fn transient_for(&self, id: u32, parent: u32) {
        let (property, kind) = (AtomEnum::WM_TRANSIENT_FOR, AtomEnum::WINDOW);
        self.conn
            .change_property32(PropMode::REPLACE, id, property, kind, &[parent])
            .unwrap();
        self.conn.flush().unwrap();
    }

    /// `_MOTIF_WM_HINTS` asking for no window manager decorations.
    fn no_decorations(&self, id: u32) {
        let atom = self.atom("_MOTIF_WM_HINTS");
        // flags = MWM_HINTS_DECORATIONS, functions, decorations = 0, input mode, status
        self.conn
            .change_property32(PropMode::REPLACE, id, atom, atom, &[2, 0, 0, 0, 0])
            .unwrap();
    }

    fn map(&self, id: u32) {
        self.conn.map_window(id).unwrap();
        self.conn.flush().unwrap();
    }

    /// An EWMH client message to the root window.
    fn message(&self, id: u32, kind: &str, data: [u32; 5]) {
        let event = ClientMessageEvent::new(32, id, self.atom(kind), data);
        self.conn
            .send_event(
                false,
                self.root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                event,
            )
            .unwrap();
        self.conn.flush().unwrap();
    }
}

fn x11_window(state: &Reika, id: u32) -> Option<ReikaWindow> {
    state
        .space
        .elements()
        .find(|w| w.x11().is_some_and(|x| x.window_id() == id))
        .cloned()
}

fn mapped(id: u32) -> impl Fn(&Reika) -> bool {
    move |s| x11_window(s, id).is_some_and(|w| w.wl_surface().is_some())
}

#[test]
fn x11_windows_map_framed_centered_and_focused() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let id = x.window((0, 0), (400, 300), false);
    x.map(id);
    assert!(f.pump_until(WAIT, mapped(id)), "mapped");

    let window = x11_window(&f.state, id).unwrap();
    assert!(window.has_frame(), "decorated by the compositor");
    let title = f.state.theme.titlebar_height;
    let loc = f.state.space.element_location(&window).unwrap();
    assert_eq!(loc, ((1920 - 402) / 2, (1080 - 302 - title) / 2).into());
    // The X window sits inside the frame.
    let configured = window.x11().unwrap().last_configure();
    assert_eq!(configured.loc, (loc.x + 1, loc.y + 1 + title).into());
    assert_eq!(window.title(), "x11 test");

    // Keyboard focus is the X11 window, and X input focus follows.
    assert!(matches!(f.state.keyboard_focus(), Some(KeyboardFocus::X11(_))));
    assert!(
        f.pump_until(WAIT, |_| x.conn.get_input_focus().unwrap().reply().unwrap().focus
            == id),
        "X input focus"
    );
}

#[test]
fn motif_hints_turn_the_frame_off() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let id = x.window((0, 0), (400, 300), false);
    x.no_decorations(id);
    x.map(id);
    assert!(f.pump_until(WAIT, mapped(id)));
    assert!(!x11_window(&f.state, id).unwrap().has_frame());
}

/// Lesson: Steam's menus and tooltips all opened at the top left, because
/// X11Surface geometry is surface-relative.
#[test]
fn override_redirect_windows_appear_where_x_put_them() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let id = x.window((300, 200), (120, 80), true);
    x.map(id);
    assert!(f.pump_until(WAIT, mapped(id)));
    let window = x11_window(&f.state, id).unwrap();
    assert_eq!(f.state.space.element_location(&window), Some((300, 200).into()));
    assert!(!window.has_frame());

    // It moves itself; the compositor follows.
    x.conn
        .configure_window(id, &ConfigureWindowAux::new().x(500).y(250))
        .unwrap();
    x.conn.flush().unwrap();
    assert!(f.pump_until(WAIT, |s| s.space.element_location(&window)
        == Some((500, 250).into())));
}

/// Phase 1 exit test: Steam's clicked menus closed as soon as they opened.
/// SDL asks to activate a menu it raises; the program's window must stay
/// active with the keyboard, for that request and for a click on the menu.
#[test]
fn override_redirect_menus_never_take_the_focus() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let main = x.window((0, 0), (800, 600), false);
    x.map(main);
    assert!(f.pump_until(WAIT, mapped(main)));
    let window = x11_window(&f.state, main).unwrap();
    let loc = f.state.space.element_location(&window).unwrap();
    let menu = x.window((loc.x as i16 + 50, loc.y as i16 + 80), (200, 200), true);
    x.map(menu);
    assert!(f.pump_until(WAIT, mapped(menu)));
    let popup = x11_window(&f.state, menu).unwrap();

    // The request, then a marker sent after it on the same connection.
    x.message(menu, "_NET_ACTIVE_WINDOW", [1, 0, main, 0, 0]);
    let marker = x.window((5, 5), (10, 10), true);
    x.map(marker);
    assert!(f.pump_until(WAIT, mapped(marker)), "the request was handled");
    assert_eq!(
        f.state.focused_window().as_ref(),
        Some(&window),
        "after the request"
    );
    assert!(window.is_activated() && !popup.is_activated());

    f.click(f64::from(loc.x) + 100.0, f64::from(loc.y) + 130.0);
    assert_eq!(f.state.focused_window().as_ref(), Some(&window), "after a click");
    assert!(window.is_activated() && !popup.is_activated());
}

/// Raising a program's window (its own activation request, a click) keeps
/// its open menus above it, but does not bring up another program's.
#[test]
fn raising_an_x11_window_keeps_its_menus_above() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let class = |id: u32, name: &[u8]| {
        x.conn
            .change_property8(PropMode::REPLACE, id, AtomEnum::WM_CLASS, AtomEnum::STRING, name)
            .unwrap();
    };
    let main = x.window((0, 0), (800, 600), false);
    let menu = x.window((700, 400), (200, 200), true);
    let game = x.window((0, 0), (640, 480), false);
    class(main, b"steam\0steam\0");
    class(menu, b"steam\0steam\0");
    class(game, b"game\0game\0");
    for id in [main, menu, game] {
        x.map(id);
        assert!(f.pump_until(WAIT, mapped(id)));
    }
    let [main_w, menu_w, game_w] = [main, menu, game].map(|id| x11_window(&f.state, id).unwrap());
    let order = |f: &Fixture| -> Vec<ReikaWindow> { f.state.space.elements().cloned().collect() };

    f.state.raise(&game_w);
    assert_eq!(
        order(&f).last(),
        Some(&game_w),
        "another program's menu stays below"
    );

    x.message(main, "_NET_ACTIVE_WINDOW", [1, 0, 0, 0, 0]);
    assert!(
        f.pump_until(WAIT, |s| s.focused_window().as_ref() == Some(&main_w)),
        "activated"
    );
    assert_eq!(order(&f), [game_w, main_w, menu_w], "the menu above its window");
}

/// Lesson: games in borderless mode came up as ordinary windows.
#[test]
fn borderless_output_sized_windows_are_fullscreen() {
    let mut f = Fixture::new(&["1920x1080", "1280x720"]);
    let x = X::connect(f.start_xwayland());
    let id = x.window((0, 0), (1920, 1080), false);
    x.no_decorations(id);
    x.map(id);
    assert!(f.pump_until(WAIT, mapped(id)));
    let window = x11_window(&f.state, id).unwrap();
    assert!(f.pump_until(WAIT, |_| window.is_fullscreen()), "fullscreen");
    assert_eq!(f.state.space.element_location(&window), Some((0, 0).into()));
    assert!(!window.has_frame());
}

#[test]
fn fullscreen_requests_and_fullscreen_monitors() {
    let mut f = Fixture::new(&["1920x1080", "1280x720"]);
    let x = X::connect(f.start_xwayland());
    let id = x.window((0, 0), (400, 300), false);
    x.map(id);
    assert!(f.pump_until(WAIT, mapped(id)));
    let window = x11_window(&f.state, id).unwrap();
    let before = f.state.space.element_location(&window).unwrap();

    // _NET_WM_STATE add fullscreen: covers the window's output.
    let fullscreen = x.atom("_NET_WM_STATE_FULLSCREEN");
    x.message(id, "_NET_WM_STATE", [1, fullscreen, 0, 1, 0]);
    assert!(f.pump_until(WAIT, |_| window.is_fullscreen()));
    let configured = window.x11().unwrap().last_configure();
    assert_eq!(
        (configured.loc, configured.size),
        ((0, 0).into(), (1920, 1080).into())
    );

    // _NET_WM_FULLSCREEN_MONITORS across both outputs (Xinerama indices:
    // top, bottom, left, right).
    x.message(id, "_NET_WM_FULLSCREEN_MONITORS", [0, 0, 0, 1, 1]);
    assert!(
        f.pump_until(WAIT, |_| window.x11().unwrap().last_configure().size
            == (3200, 1080).into()),
        "spans both"
    );

    // Remove fullscreen: back where it was.
    x.message(id, "_NET_WM_STATE", [0, fullscreen, 0, 1, 0]);
    assert!(f.pump_until(WAIT, |_| !window.is_fullscreen()));
    assert_eq!(f.state.space.element_location(&window), Some(before));
    assert!(window.has_frame());
}

/// Lesson: an X11 window jumped back to an old size when moved, because the
/// move carried a size the client had not confirmed.
#[test]
fn moves_carry_the_size_last_asked_for() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let id = x.window((0, 0), (400, 300), false);
    x.map(id);
    assert!(f.pump_until(WAIT, mapped(id)));
    let window = x11_window(&f.state, id).unwrap();
    let loc = f.state.space.element_location(&window).unwrap();

    // Resize from the corner by 100 × 50, then move by the title bar at once.
    let title = f.state.theme.titlebar_height as f64;
    let corner = (loc.x as f64 + 402.0 + 2.0, loc.y as f64 + 302.0 + title + 2.0);
    f.move_pointer(corner.0, corner.1);
    f.state.pointer_button(
        BTN_LEFT,
        smithay::backend::input::ButtonState::Pressed,
        smithay::backend::input::InputTime::now(),
    );
    f.move_pointer(corner.0 + 100.0, corner.1 + 50.0);
    f.state.pointer_button(
        BTN_LEFT,
        smithay::backend::input::ButtonState::Released,
        smithay::backend::input::InputTime::now(),
    );
    f.move_pointer(loc.x as f64 + 60.0, loc.y as f64 + 15.0);
    f.state.pointer_button(
        BTN_LEFT,
        smithay::backend::input::ButtonState::Pressed,
        smithay::backend::input::InputTime::now(),
    );
    f.move_pointer(loc.x as f64 + 160.0, loc.y as f64 + 15.0);
    f.state.pointer_button(
        BTN_LEFT,
        smithay::backend::input::ButtonState::Released,
        smithay::backend::input::InputTime::now(),
    );
    let configured = window.x11().unwrap().last_configure();
    assert_eq!(configured.size, (500, 350).into(), "the move kept the new size");
    assert_eq!(configured.loc.x, loc.x + 100 + 1);
}

/// Xwayland's client data is Smithay's, not Reika's.
#[test]
fn xwayland_has_no_privileges() {
    use reika_comp::privilege::{self, Group};
    use smithay::reexports::wayland_server::Resource;
    let mut f = Fixture::with_options(
        &["1280x800"],
        reika_comp::Options {
            privilege_all: true,
            ..Default::default()
        },
    );
    let x = X::connect(f.start_xwayland());
    let id = x.window((0, 0), (400, 300), false);
    x.map(id);
    assert!(f.pump_until(WAIT, mapped(id)), "mapped");
    let surface = x11_window(&f.state, id).unwrap().wl_surface().unwrap();
    let xwayland = surface.client().unwrap();
    assert!(
        xwayland
            .get_data::<smithay::xwayland::XWaylandClientData>()
            .is_some()
    );
    assert!(!privilege::unsandboxed(&xwayland));
    assert!(Group::ALL.iter().all(|g| !privilege::has(&xwayland, *g)));
}

#[test]
fn window_lists_have_windows_but_not_menus() {
    use reika_comp::privilege::{Group, Trust};
    let mut f = Fixture::new(&["1280x800"]);
    let x = X::connect(f.start_xwayland());
    let mut bar = f.client_with(Trust::Direct(vec![Group::Windows]));
    bar.wlr_list();
    bar.ext_list();
    let id = x.window((0, 0), (400, 300), false);
    x.map(id);
    assert!(f.pump_until(WAIT, mapped(id)));
    let menu = x.window((50, 50), (100, 100), true);
    x.map(menu);
    assert!(f.pump_until(WAIT, mapped(menu)));
    f.roundtrip(&mut bar);
    assert_eq!(bar.state.wlr_windows.len(), 1);
    assert_eq!(bar.state.ext_windows.len(), 1);
    assert_eq!(bar.wlr("x11 test").outputs.len(), 1);

    let window = x11_window(&f.state, id).unwrap();
    f.state.minimize(&window);
    f.state.switch_desktop(1);
    let seat = bar.state.seat.clone().unwrap();
    bar.wlr("x11 test").handle.activate(&seat);
    f.roundtrip(&mut bar);
    assert_eq!(f.state.current_desk, 0);
    assert_eq!(f.state.focused_window(), Some(window));

    // A dialog, by WM_TRANSIENT_FOR.
    let dialog = x.window((0, 0), (200, 100), false);
    x.conn
        .change_property32(
            PropMode::REPLACE,
            dialog,
            AtomEnum::WM_TRANSIENT_FOR,
            AtomEnum::WINDOW,
            &[id],
        )
        .unwrap();
    x.map(dialog);
    assert!(f.pump_until(WAIT, mapped(dialog)));
    f.roundtrip(&mut bar);
    let listed = &bar.state.wlr_windows;
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[1].parent, Some(listed[0].handle.clone()));
}

#[test]
fn an_x11_dialog_goes_with_its_parent() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let main = x.window((0, 0), (600, 400), false);
    x.map(main);
    assert!(f.pump_until(WAIT, mapped(main)));
    let main_window = x11_window(&f.state, main).unwrap();
    f.state.place(&main_window, (100, 100).into());
    let dialog = x.window((0, 0), (200, 100), false);
    x.transient_for(dialog, main);
    x.map(dialog);
    assert!(f.pump_until(WAIT, mapped(dialog)));
    let dialog_window = x11_window(&f.state, dialog).unwrap();
    let center = |f: &Fixture, w: &ReikaWindow| {
        let size = w.coming_size();
        f.state.window_location(w).unwrap() + Point::from((size.w / 2, size.h / 2))
    };
    assert_eq!(center(&f, &dialog_window), center(&f, &main_window));
    f.state.raise(&main_window);
    assert_eq!(f.windows(), [main_window.clone(), dialog_window.clone()]);

    // A menu that names a parent is left alone, and on top.
    let menu = x.window((700, 500), (50, 50), true);
    x.transient_for(menu, main);
    x.map(menu);
    assert!(f.pump_until(WAIT, mapped(menu)));
    let menu_window = x11_window(&f.state, menu).unwrap();
    assert_eq!(f.state.parent_of(&menu_window), None);
    f.state.after_round();
    assert_eq!(f.windows().last(), Some(&menu_window));
    f.state.minimize(&main_window);
    assert_eq!(f.windows(), [menu_window]);

    // Its program can show the dialog, but not its parent with it: that
    // can be another program's.
    x.message(dialog, "WM_CHANGE_STATE", [1, 0, 0, 0, 0]);
    let restored = dialog_window.clone();
    assert!(f.pump_until(WAIT, move |s| s.space.elements().any(|w| *w == restored)));
    assert!(f.state.minimized.contains(&main_window));
    f.state.activate(&dialog_window);
    assert!(f.windows().contains(&main_window), "the user shows both");
    f.assert_listed_once();
}

/// X11 does not keep programs from this.
#[test]
fn x11_parents_in_a_loop_change_nothing() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let ids = [0, 1, 2].map(|_| x.window((0, 0), (300, 200), false));
    // Two in a loop, one that leads there, and then one that is its own.
    for (id, parent) in [(0, 1), (1, 0), (2, 1)] {
        x.transient_for(ids[id], ids[parent]);
    }
    for id in ids {
        x.map(id);
        assert!(f.pump_until(WAIT, mapped(id)));
    }
    let windows = ids.map(|id| x11_window(&f.state, id).unwrap());
    let check = |f: &mut Fixture| {
        for window in &windows {
            assert_eq!(f.state.parent_of(window), None);
            f.state.activate(window);
            f.state.after_round();
            assert_eq!(f.windows().last(), Some(window));
            f.state.minimize(window);
            assert_eq!(f.windows().len(), 2);
            f.state.activate(window);
            f.state.move_to_desktop(window, 1);
            assert_eq!(f.windows().len(), 2);
            f.state.move_to_desktop(window, 0);
        }
        f.assert_listed_once();
    };
    check(&mut f);
    x.transient_for(ids[2], ids[2]);
    f.pump_until(Duration::from_millis(300), |_| false);
    check(&mut f);
}

/// They had no desktop of their own, so activating one from another
/// desktop gave it the keyboard without showing it.
#[test]
fn activating_a_borderless_window_shows_its_desktop() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let id = x.window((0, 0), (1920, 1080), false);
    x.no_decorations(id);
    x.map(id);
    assert!(f.pump_until(WAIT, mapped(id)));
    let window = x11_window(&f.state, id).unwrap();
    f.state.switch_desktop(1);
    f.state.activate(&window);
    assert_eq!(f.state.current_desk, 0);
    assert_eq!(f.state.focused_window(), Some(window));
}

/// A mapped window, where it is, and its side in the compositor.
fn framed(f: &mut Fixture, x: &X) -> (u32, ReikaWindow, Point<i32, Logical>) {
    let id = x.window((0, 0), (400, 300), false);
    x.map(id);
    assert!(f.pump_until(WAIT, mapped(id)), "mapped");
    let window = x11_window(&f.state, id).unwrap();
    let loc = f.state.space.element_location(&window).unwrap();
    (id, window, loc)
}

fn configured(window: &ReikaWindow) -> Rectangle<i32, Logical> {
    window.x11().unwrap().last_configure()
}

/// Waits until the compositor has handled everything sent before this.
fn handled(f: &mut Fixture, x: &X) {
    let marker = x.window((5, 5), (10, 10), true);
    x.map(marker);
    assert!(f.pump_until(WAIT, mapped(marker)), "handled");
    x.conn.destroy_window(marker).unwrap();
    x.conn.flush().unwrap();
    assert!(
        f.pump_until(WAIT, |s| x11_window(s, marker).is_none()),
        "marker gone"
    );
}

const REMOVE: u32 = 0;
const ADD: u32 = 1;

#[test]
fn size_requests_apply_when_a_hidden_window_shows_again() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let title = f.state.theme.titlebar_height;
    let fullscreen = x.atom("_NET_WM_STATE_FULLSCREEN");
    let (horz, vert) = (
        x.atom("_NET_WM_STATE_MAXIMIZED_HORZ"),
        x.atom("_NET_WM_STATE_MAXIMIZED_VERT"),
    );
    let maximize = |id, action| x.message(id, "_NET_WM_STATE", [action, horz, vert, 1, 0]);
    let set_fullscreen = |id, action| x.message(id, "_NET_WM_STATE", [action, fullscreen, 0, 1, 0]);
    let maximized_size = (1918, 1080 - 2 - title).into();

    for hidden in Hidden::ALL {
        // Out of maximized.
        let (id, window, before) = framed(&mut f, &x);
        f.state.maximize(&window);
        f.hide(&window, hidden);
        maximize(id, REMOVE);
        handled(&mut f, &x);
        f.assert_hidden(&window, hidden);
        assert!(!window.is_maximized(), "{hidden:?}");
        f.show(&window);
        assert_eq!(f.state.space.element_location(&window), Some(before));
        assert_eq!(configured(&window).size, (400, 300).into(), "{hidden:?}");
        f.state.switch_desktop(0);

        // Out of fullscreen.
        let (id, window, before) = framed(&mut f, &x);
        f.state.fullscreen(&window, None);
        f.hide(&window, hidden);
        set_fullscreen(id, REMOVE);
        handled(&mut f, &x);
        f.assert_hidden(&window, hidden);
        assert!(!window.is_fullscreen(), "{hidden:?}");
        f.show(&window);
        assert_eq!(f.state.space.element_location(&window), Some(before));
        assert_eq!(configured(&window).size, (400, 300).into(), "{hidden:?}");
        f.state.switch_desktop(0);

        // Maximized.
        let (id, window, before) = framed(&mut f, &x);
        f.hide(&window, hidden);
        maximize(id, ADD);
        handled(&mut f, &x);
        f.assert_hidden(&window, hidden);
        f.show(&window);
        assert!(window.is_maximized(), "{hidden:?}");
        assert_eq!(
            f.state.space.element_location(&window),
            Some((0, 0).into()),
            "{hidden:?}"
        );
        assert_eq!(configured(&window).size, maximized_size, "{hidden:?}");
        f.state.unmaximize(&window);
        assert_eq!(f.state.space.element_location(&window), Some(before));
        f.state.switch_desktop(0);

        // Fullscreen, on one output and across several.
        for span in [false, true] {
            let (id, window, before) = framed(&mut f, &x);
            f.hide(&window, hidden);
            if span {
                x.message(id, "_NET_WM_FULLSCREEN_MONITORS", [0, 0, 0, 0, 1]);
            }
            set_fullscreen(id, ADD);
            handled(&mut f, &x);
            f.assert_hidden(&window, hidden);
            f.show(&window);
            assert!(window.is_fullscreen(), "{hidden:?}");
            assert_eq!(
                configured(&window),
                Rectangle::from_size((1920, 1080).into()),
                "{hidden:?}"
            );
            f.state.unfullscreen(&window);
            assert_eq!(f.state.space.element_location(&window), Some(before));
            f.state.switch_desktop(0);
        }
    }
}

/// A window on another desktop was never told its new size, not even when
/// its desktop was shown.
#[test]
fn hidden_windows_may_resize_themselves() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let title = f.state.theme.titlebar_height;
    for hidden in Hidden::ALL {
        let (id, window, before) = framed(&mut f, &x);
        f.hide(&window, hidden);
        x.conn
            .configure_window(id, &ConfigureWindowAux::new().x(7).y(7).width(500).height(350))
            .unwrap();
        x.conn.flush().unwrap();
        handled(&mut f, &x);
        f.assert_hidden(&window, hidden);
        f.show(&window);
        assert_eq!(f.state.space.element_location(&window), Some(before));
        let inside = (before.x + 1, before.y + 1 + title);
        assert_eq!(
            configured(&window),
            Rectangle::new(inside.into(), (500, 350).into()),
            "{hidden:?}"
        );
        f.state.switch_desktop(0);
    }
}

/// `WM_CHANGE_STATE` to normal. The window's desktop is not shown for it,
/// and it does not come to the one that is.
#[test]
fn programs_restore_their_windows_on_their_own_desktop() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let (here, here_w, here_at) = framed(&mut f, &x);
    let (there, there_w, there_at) = framed(&mut f, &x);
    let (_, focused, _) = framed(&mut f, &x);
    f.hide(&here_w, Hidden::Minimized);
    f.hide(&there_w, Hidden::Both);
    assert_eq!(f.state.focused_window().as_ref(), Some(&focused));

    x.message(there, "WM_CHANGE_STATE", [1, 0, 0, 0, 0]);
    handled(&mut f, &x);
    f.assert_hidden(&there_w, Hidden::Elsewhere);
    assert_eq!(f.state.focused_window().as_ref(), Some(&focused));
    assert!(!there_w.is_activated());

    x.message(here, "WM_CHANGE_STATE", [1, 0, 0, 0, 0]);
    handled(&mut f, &x);
    f.assert_listed_once();
    assert_eq!(f.state.space.element_location(&here_w), Some(here_at));

    f.show(&there_w);
    assert_eq!(f.state.space.element_location(&there_w), Some(there_at));
}

/// Menus are hidden with their desktop too, and move themselves.
#[test]
fn a_hidden_menu_that_moves_stays_hidden() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let id = x.window((300, 200), (120, 80), true);
    x.map(id);
    assert!(f.pump_until(WAIT, mapped(id)));
    let menu = x11_window(&f.state, id).unwrap();
    f.state.switch_desktop(1);

    x.conn
        .configure_window(id, &ConfigureWindowAux::new().x(500).y(250))
        .unwrap();
    x.conn.flush().unwrap();
    handled(&mut f, &x);
    f.assert_listed_once();
    assert!(!f.windows().contains(&menu), "not shown");

    f.state.switch_desktop(0);
    f.assert_listed_once();
    assert_eq!(
        f.state.space.element_location(&menu),
        Some((500, 250).into()),
        "where it moved"
    );
}

/// Fullscreen from the start, with a rule that opens it on another desktop.
#[test]
fn a_fullscreen_window_opens_on_the_desktop_of_its_rule() {
    let mut f = Fixture::new(&["1920x1080"]);
    f.state.settings.rules = vec![reika_comp::config::Rule {
        title: Some("x11 test".into()),
        desktop: Some(2),
        ..Default::default()
    }];
    let x = X::connect(f.start_xwayland());
    let id = x.window((0, 0), (400, 300), false);
    let (state, fullscreen) = (x.atom("_NET_WM_STATE"), x.atom("_NET_WM_STATE_FULLSCREEN"));
    x.conn
        .change_property32(PropMode::REPLACE, id, state, AtomEnum::ATOM, &[fullscreen])
        .unwrap();
    x.map(id);
    handled(&mut f, &x);
    let window = f.state.desk_windows(1)[0].clone();
    f.assert_hidden(&window, Hidden::Elsewhere);

    f.show(&window);
    assert!(window.is_fullscreen());
    assert_eq!(configured(&window), Rectangle::from_size((1920, 1080).into()));
}

const NORMAL: u32 = 1;
const ICONIC: u32 = 3;

/// A program could minimize its window and restore it to take the keyboard
/// from any other. Its window comes back behind the focused one instead,
/// and is marked urgent, as for `_NET_ACTIVE_WINDOW`.
#[test]
fn restoring_its_window_does_not_take_the_focus() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let mut c = f.client();
    let [focused, above] = [0, 1].map(|_| {
        let w = c.toplevel(true);
        f.roundtrip(&mut c);
        c.ack_and_draw(&w, Some((400, 300)), 0xff33_6699);
        f.roundtrip(&mut c);
        f.window(&w)
    });
    let (here, here_w, here_at) = framed(&mut f, &x);
    let (there, there_w, _) = framed(&mut f, &x);
    f.hide(&there_w, Hidden::Both);

    x.message(here, "WM_CHANGE_STATE", [ICONIC, 0, 0, 0, 0]);
    handled(&mut f, &x);
    f.assert_hidden(&here_w, Hidden::Minimized);
    // Not the top one: focusing does not raise.
    f.state
        .focus_window(Some(&focused), smithay::utils::SERIAL_COUNTER.next_serial());

    for id in [here, there] {
        x.message(id, "WM_CHANGE_STATE", [NORMAL, 0, 0, 0, 0]);
    }
    handled(&mut f, &x);
    assert_eq!(f.state.focused_window().as_ref(), Some(&focused));
    assert!(focused.pending_has(Activated));
    f.assert_listed_once();
    assert_eq!(f.state.space.element_location(&here_w), Some(here_at));
    assert_eq!(f.windows(), [here_w.clone(), focused, above], "behind");
    f.assert_hidden(&there_w, Hidden::Elsewhere);
    for window in [&here_w, &there_w] {
        assert!(!window.is_activated());
        assert!(window.data().urgent);
    }

    // The user goes to it.
    f.state.activate(&here_w);
    assert!(!here_w.data().urgent, "it has the attention it asked for");
}

/// A program may take the focus from an X11 window, or when nothing has it:
/// games minimize and restore their only window.
#[test]
fn restoring_a_window_focuses_it_when_that_is_allowed() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let (id, window, _) = framed(&mut f, &x);
    for other in [false, true] {
        let other = other.then(|| framed(&mut f, &x).1);
        f.state.minimize(&window);
        f.state.after_round();
        assert_eq!(f.state.focused_window(), other);

        x.message(id, "WM_CHANGE_STATE", [NORMAL, 0, 0, 0, 0]);
        handled(&mut f, &x);
        assert_eq!(f.state.focused_window().as_ref(), Some(&window));
        assert_eq!(f.windows().last(), Some(&window), "on top");
        assert!(!window.data().urgent);
    }
}

#[test]
fn x11_programs_take_nothing_from_the_lock_screen() {
    use smithay::backend::input::{ButtonState, InputTime};
    let mut f = Fixture::new(&["1280x800"]);
    let x = X::connect(f.start_xwayland());
    let id = x.window((0, 0), (400, 300), false);
    x.map(id);
    assert!(f.pump_until(WAIT, mapped(id)));
    let window = x11_window(&f.state, id).unwrap();
    let before = f.state.space.element_location(&window);
    let (mut locker, lock, surfaces) = f.lock(0xff00_ff00);
    let on_lock = |f: &Fixture| {
        use smithay::reexports::wayland_server::Resource;
        match f.state.keyboard_focus() {
            Some(KeyboardFocus::Surface(s)) => Some(s.id().protocol_id()) == surfaces[0].id(),
            _ => false,
        }
    };
    assert!(on_lock(&f));

    // Moves are allowed during any press: here, one on the lock surface.
    f.move_pointer(640.0, 400.0);
    f.state
        .pointer_button(BTN_LEFT, ButtonState::Pressed, InputTime::now());
    f.state.after_round();
    for direction in [8, 4] {
        x.message(id, "_NET_WM_MOVERESIZE", [640, 400, direction, 1, 1]);
    }
    x.message(id, "_NET_ACTIVE_WINDOW", [1, 0, 0, 0, 0]);
    f.pump_until(Duration::from_millis(300), |_| false);
    assert!(f.state.moving.is_none() && window.data().resize.is_none());
    f.move_pointer(700.0, 450.0);
    assert_eq!(f.state.space.element_location(&window), before);
    f.roundtrip(&mut locker);
    assert_eq!(locker.state.pointer_focus, surfaces[0].id());
    f.state
        .pointer_button(BTN_LEFT, ButtonState::Released, InputTime::now());
    assert!(on_lock(&f));

    f.state.minimize(&window);
    f.state.after_round();
    window.data().urgent = false;
    x.message(id, "WM_CHANGE_STATE", [NORMAL, 0, 0, 0, 0]);
    assert!(f.pump_until(WAIT, |s| s.minimized.is_empty()));
    assert!(on_lock(&f));
    assert!(window.data().urgent);

    // A new window, and a menu.
    let new = x.window((0, 0), (300, 200), false);
    x.map(new);
    let menu = x.window((50, 50), (100, 100), true);
    x.map(menu);
    assert!(f.pump_until(WAIT, mapped(new)) && f.pump_until(WAIT, mapped(menu)));
    assert!(on_lock(&f));
    lock.unlock_and_destroy();
    f.roundtrip(&mut locker);
    assert!(f.pump_until(WAIT, |s| s.keyboard_focus().is_some_and(|k| k.x11().is_some())));
}

/// With no lock surface nothing has the keyboard, and otherwise X11
/// programs may then take it.
#[test]
fn x11_programs_restore_behind_a_lock_without_a_surface() {
    let mut f = Fixture::new(&["1280x800"]);
    let x = X::connect(f.start_xwayland());
    let ids = [0, 1].map(|_| x.window((0, 0), (400, 300), false));
    for id in ids {
        x.map(id);
        assert!(f.pump_until(WAIT, mapped(id)));
    }
    let window = x11_window(&f.state, ids[0]).unwrap();
    f.state.minimize(&window);
    let mut locker = f.locker();
    locker.request_lock();
    f.roundtrip(&mut locker);
    assert!(f.state.keyboard_focus().is_none());
    x.message(ids[0], "WM_CHANGE_STATE", [NORMAL, 0, 0, 0, 0]);
    assert!(f.pump_until(WAIT, |s| s.minimized.is_empty()));
    assert!(f.state.keyboard_focus().is_none());
    assert!(window.data().urgent);
}

#[test]
fn x11_windows_are_captured_also_while_hidden() {
    let mut f = Fixture::new(&["1920x1080"]);
    let x = X::connect(f.start_xwayland());
    let id = x.window((0, 0), (400, 300), false);
    x.map(id);
    assert!(f.pump_until(WAIT, mapped(id)), "mapped");
    let window = x11_window(&f.state, id).unwrap();
    f.pump_until(Duration::from_millis(300), |_| false);

    let mut c = f.capture_client();
    let session = f.window_session(&mut c, "x11 test", true);
    assert_eq!(c.session(&session).size, (400, 300), "without its frame");
    let (buffer, _) = f.capture(&mut c, &session);
    assert!(buffer.pixels().iter().all(|p| *p == 0xff33_6699));

    f.hide(&window, Hidden::Minimized);
    let buffer = c.capture_buffer(&session);
    let frame = c.capture_into(&session, &buffer.buffer);
    let aux = ChangeWindowAttributesAux::new().background_pixel(0x0099_3311);
    x.conn.change_window_attributes(id, &aux).unwrap();
    x.conn.clear_area(false, id, 0, 0, 0, 0).unwrap();
    x.conn.flush().unwrap();
    assert_eq!(f.finish(&mut c, &frame).ready, 1);
    assert!(buffer.pixels().contains(&0xff99_3311));
    f.assert_hidden(&window, Hidden::Minimized);
}

// Copying and pasting between X11 and Wayland programs. Nothing of this
// worked before: only X11's half was there.

/// An X11 program with a window that has the keyboard, and a Wayland one.
struct Both {
    f: Fixture,
    x: X,
    id: u32,
    c: TestClient,
    w: TestWindow,
    device: Device,
    kind: Kind,
    /// What the X11 program has copied.
    text: String,
    /// What it got when it pasted: nothing, if it was refused.
    pasted: Option<Option<String>>,
}

impl Both {
    fn new(kind: Kind) -> Both {
        let mut f = Fixture::new(&["1920x1080"]);
        let x = X::connect(f.start_xwayland());
        let mut c = f.client();
        let device = c.selection_device(kind);
        let w = c.toplevel(true);
        f.roundtrip(&mut c);
        for _ in 0..2 {
            c.ack_and_draw(&w, Some((300, 200)), 0xffff_0000);
            f.roundtrip(&mut c);
        }
        let id = x.window((0, 0), (400, 300), false);
        x.map(id);
        assert!(f.pump_until(WAIT, mapped(id)));
        let mut t = Both {
            f,
            x,
            id,
            c,
            w,
            device,
            kind,
            text: String::new(),
            pasted: None,
        };
        t.focus_x11();
        t
    }

    fn selection(&self) -> u32 {
        match self.kind {
            Kind::Clipboard => self.x.atom("CLIPBOARD"),
            Kind::Primary => AtomEnum::PRIMARY.into(),
        }
    }

    fn focus_x11(&mut self) {
        let window = x11_window(&self.f.state, self.id).unwrap();
        self.f.state.activate(&window);
        self.run(|_| false, 100);
        assert!(self.f.state.keyboard_focus().is_some_and(|f| f.x11().is_some()));
    }

    fn focus_wayland(&mut self) {
        let window = self.f.window(&self.w);
        self.f.state.activate(&window);
        self.run(|_| false, 100);
        assert!(self.c.state.keyboard_focus.is_some());
    }

    /// Runs all three programs until `done`, for some milliseconds at most.
    fn run(&mut self, mut done: impl FnMut(&mut Both) -> bool, ms: u64) -> bool {
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_millis(ms) {
            self.f.pump_until(Duration::from_millis(2), |_| false);
            self.f.roundtrip(&mut self.c);
            while let Some(event) = self.x.conn.poll_for_event().unwrap() {
                self.x11_event(event);
            }
            if done(self) {
                return true;
            }
        }
        false
    }

    fn x11_event(&mut self, event: Event) {
        let conn = &self.x.conn;
        let utf8 = self.x.atom("UTF8_STRING");
        match event {
            Event::SelectionRequest(r) => {
                let targets = self.x.atom("TARGETS");
                if r.target == targets {
                    conn.change_property32(
                        PropMode::REPLACE,
                        r.requestor,
                        r.property,
                        AtomEnum::ATOM,
                        &[targets, utf8],
                    )
                } else {
                    let text = self.text.as_bytes();
                    conn.change_property8(PropMode::REPLACE, r.requestor, r.property, utf8, text)
                }
                .unwrap();
                let answer = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: r.time,
                    requestor: r.requestor,
                    selection: r.selection,
                    target: r.target,
                    property: r.property,
                };
                conn.send_event(false, r.requestor, EventMask::NO_EVENT, answer)
                    .unwrap();
                conn.flush().unwrap();
            }
            Event::SelectionNotify(n) => {
                let none: u32 = AtomEnum::NONE.into();
                self.pasted = Some((n.property != none).then(|| {
                    let reply = conn
                        .get_property(true, self.id, n.property, AtomEnum::ANY, 0, 1 << 16)
                        .unwrap()
                        .reply()
                        .unwrap();
                    String::from_utf8(reply.value).unwrap()
                }));
            }
            _ => {}
        }
    }

    /// The X11 program copies.
    fn x11_copy(&mut self, text: &str) {
        self.text = text.into();
        let (id, selection) = (self.id, self.selection());
        self.x
            .conn
            .set_selection_owner(id, selection, x11rb::CURRENT_TIME)
            .unwrap();
        self.x.conn.flush().unwrap();
        self.run(|_| false, 200);
    }

    fn x11_request_paste(&mut self) {
        self.pasted = None;
        let (utf8, property) = (self.x.atom("UTF8_STRING"), self.x.atom("PASTED"));
        let selection = self.selection();
        self.x
            .conn
            .convert_selection(self.id, selection, utf8, property, x11rb::CURRENT_TIME)
            .unwrap();
        self.x.conn.flush().unwrap();
    }

    /// What the X11 program gets when it pastes.
    fn x11_paste(&mut self) -> Option<String> {
        self.x11_request_paste();
        assert!(self.run(|t| t.pasted.is_some(), 5000), "an answer");
        self.pasted.take().unwrap()
    }

    /// Waits for the end of a paste.
    fn finish(&mut self, mut pipe: Pipe) -> String {
        let done = self.run(
            |_| {
                pipe.read();
                pipe.done
            },
            5000,
        );
        assert!(done, "the pipe is closed; {} bytes", pipe.data.len());
        String::from_utf8(pipe.data).unwrap()
    }
}

#[test]
fn x11_text_can_be_pasted_into_wayland_programs() {
    for kind in Kind::ALL {
        let mut t = Both::new(kind);
        // The second is longer than a pipe holds.
        for text in ["from X11 \u{65e5}\u{672c}", &"long ".repeat(40_000), "again"] {
            t.focus_x11();
            t.x11_copy(text);
            t.focus_wayland();
            let (offer, types) = t.c.offer(kind).expect("an offer");
            assert!(types.iter().any(|t| t == TEXT), "{kind:?}: {types:?}");
            for _ in 0..2 {
                let pipe = t.c.receive(&offer);
                assert!(t.finish(pipe) == text, "{kind:?}: {} bytes", text.len());
            }
        }
    }
}

#[test]
fn wayland_text_can_be_pasted_into_x11_programs() {
    for kind in Kind::ALL {
        let mut t = Both::new(kind);
        t.focus_x11();
        assert_eq!(t.x11_paste(), None, "{kind:?}: nothing was copied");
        for text in ["from Wayland \u{65e5}\u{672c}", "again"] {
            t.focus_wayland();
            t.c.copy(&t.device, text);
            t.run(|_| false, 100);
            t.focus_x11();
            assert_eq!(t.x11_paste().as_deref(), Some(text), "{kind:?}");
            assert_eq!(t.x11_paste().as_deref(), Some(text), "{kind:?}: again");
        }
        // Not without the keyboard.
        t.focus_wayland();
        assert_eq!(
            t.x11_paste(),
            None,
            "{kind:?}: a Wayland program has the keyboard"
        );
        // And not after it was taken back.
        t.c.clear_selection(&t.device);
        t.run(|_| false, 100);
        t.focus_x11();
        assert_eq!(t.x11_paste(), None, "{kind:?}: taken back");
        let owner = t.x.conn.get_selection_owner(t.selection()).unwrap();
        assert_eq!(
            owner.reply().unwrap().owner,
            x11rb::NONE,
            "{kind:?}: nothing to paste"
        );
    }
}

#[test]
fn the_last_copy_counts_whoever_made_it() {
    for kind in Kind::ALL {
        let mut t = Both::new(kind);
        t.focus_wayland();
        t.c.copy(&t.device, "one");
        t.run(|_| false, 100);
        t.focus_x11();
        t.x11_copy("two");
        assert_eq!(t.c.state.clipboard.cancelled, 1, "{kind:?}");
        t.focus_wayland();
        let (offer, _) = t.c.offer(kind).unwrap();
        let pipe = t.c.receive(&offer);
        assert_eq!(t.finish(pipe), "two", "{kind:?}");
        t.c.copy(&t.device, "three");
        t.run(|_| false, 100);
        t.focus_x11();
        assert_eq!(t.x11_paste().as_deref(), Some("three"), "{kind:?}");

        // It goes with the X11 program that made it.
        t.x11_copy("four");
        let (id, selection) = (x11rb::NONE, t.selection());
        t.x.conn
            .set_selection_owner(id, selection, x11rb::CURRENT_TIME)
            .unwrap();
        t.x.conn.flush().unwrap();
        t.run(|_| false, 200);
        t.focus_wayland();
        assert!(t.c.offer(kind).is_none(), "{kind:?}");
    }
}

/// The clipboard's history keeps what X11 programs copy, and gives it back
/// to them.
#[test]
fn the_history_has_x11_copies() {
    use reika_comp::privilege::{Group, Trust};
    let mut t = Both::new(Kind::Clipboard);
    let mut h = t.f.client_with(Trust::Direct(vec![Group::Clipboard]));
    let control = h.data_control();
    t.f.roundtrip(&mut h);
    // Longer than a pipe holds.
    let text = "from X11 ".repeat(20_000);
    t.x11_copy(&text);
    t.f.roundtrip(&mut h);
    let (types, pipe) = h.control_receive().expect("an offer");
    assert!(types.iter().any(|t| t == TEXT), "{types:?}");
    assert!(t.finish(pipe) == text);

    // The list of the history has the keyboard while one is chosen. (Without
    // the change of focus after it, Smithay does not flush its request to
    // the X server, and the X11 program would still get its own text.)
    t.focus_wayland();
    h.control_copy(&control, "from the history");
    t.f.roundtrip(&mut h);
    t.focus_x11();
    t.x11_request_paste();
    let done = t.run(
        |t| {
            t.f.roundtrip(&mut h);
            t.pasted.is_some()
        },
        5000,
    );
    assert!(done);
    assert_eq!(t.pasted.take().unwrap().as_deref(), Some("from the history"));
}

/// A program that keeps an old offer must not get what is copied later,
/// when it does not have the keyboard.
#[test]
fn an_old_offer_gets_nothing_that_x11_copied_later() {
    for kind in Kind::ALL {
        let mut t = Both::new(kind);
        t.x11_copy("old");
        t.focus_wayland();
        let (old, _) = t.c.offer(kind).unwrap();
        t.focus_x11();
        t.x11_copy("secret");
        let pipe = t.c.receive(&old);
        assert_eq!(t.finish(pipe), "", "{kind:?}");
        // The new one is for whoever gets the keyboard.
        t.focus_wayland();
        let (new, _) = t.c.offer(kind).unwrap();
        let pipe = t.c.receive(&old);
        assert_eq!(t.finish(pipe), "", "{kind:?}");
        let pipe = t.c.receive(&new);
        assert_eq!(t.finish(pipe), "secret", "{kind:?}");
    }
}

#[test]
fn nothing_is_pasted_from_x11_or_into_it_while_locked() {
    for kind in Kind::ALL {
        let mut t = Both::new(kind);
        t.x11_copy("secret");
        t.focus_wayland();
        let (offer, _) = t.c.offer(kind).unwrap();
        let (mut locker, lock, _) = t.f.lock(0xff00_ff00);
        let pipe = t.c.receive(&offer);
        assert_eq!(t.finish(pipe), "", "{kind:?}: locked");
        lock.unlock_and_destroy();
        t.f.roundtrip(&mut locker);
        t.focus_wayland();
        let (offer, _) = t.c.offer(kind).unwrap();
        let pipe = t.c.receive(&offer);
        assert_eq!(t.finish(pipe), "secret", "{kind:?}: unlocked");

        t.c.copy(&t.device, "from Wayland");
        t.run(|_| false, 100);
        t.focus_x11();
        let (mut locker, lock, _) = t.f.lock(0xff00_ff00);
        assert_eq!(t.x11_paste(), None, "{kind:?}: locked");
        lock.unlock_and_destroy();
        t.f.roundtrip(&mut locker);
        t.focus_x11();
        assert_eq!(
            t.x11_paste().as_deref(),
            Some("from Wayland"),
            "{kind:?}: unlocked"
        );
    }
}

/// `_NET_WORKAREA` on the root window, if set.
fn work_area(x: &X) -> Option<[u32; 4]> {
    let atom = x.atom("_NET_WORKAREA");
    let reply = x
        .conn
        .get_property(false, x.root, atom, AtomEnum::CARDINAL, 0, 4)
        .unwrap()
        .reply()
        .unwrap();
    let values: Vec<u32> = reply.value32()?.collect();
    values.try_into().ok()
}

/// Steam's toasts sat under the panel: they are override-redirect windows
/// that Steam places at the bottom right of SDL3's usable display bounds,
/// which come from `_NET_WORKAREA`, which was not set. The test client
/// places a toast as SDL3 does: the display's bounds intersected with the
/// first work area.
#[test]
fn x11_toasts_placed_from_the_work_area_clear_the_panel() {
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1::Layer,
        zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
    };
    const PANEL: i32 = 44;
    const TOAST: (u16, u16) = (300, 100);
    const MARGIN: i32 = 8;

    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let panel = c.layer(
        Layer::Top,
        Anchor::Bottom | Anchor::Left | Anchor::Right,
        (0, PANEL as u32),
        PANEL,
        KeyboardInteractivity::None,
    );
    f.roundtrip(&mut c);
    c.draw_layer(&panel, 0xffff_0000);
    f.roundtrip(&mut c);
    let x = X::connect(f.start_xwayland());

    let expected = [0, 0, 1920, 1080 - PANEL as u32];
    assert!(
        f.pump_until(WAIT, |_| work_area(&x) == Some(expected)),
        "_NET_WORKAREA is the usable area: {:?}",
        work_area(&x)
    );

    // The toast, at the bottom right of the usable bounds.
    let [ax, ay, aw, ah] = work_area(&x).unwrap().map(|v| v as i32);
    let display = Rectangle::<i32, Logical>::new((0, 0).into(), (1920, 1080).into());
    let usable = display
        .intersection(Rectangle::new((ax, ay).into(), (aw, ah).into()))
        .unwrap();
    let toast_x = usable.loc.x + usable.size.w - TOAST.0 as i32 - MARGIN;
    let toast_y = usable.loc.y + usable.size.h - TOAST.1 as i32 - MARGIN;
    let id = x.window((toast_x as i16, toast_y as i16), TOAST, true);
    x.map(id);
    assert!(f.pump_until(WAIT, mapped(id)));

    let window = x11_window(&f.state, id).unwrap();
    let loc = f.state.space.element_location(&window).unwrap();
    let toast = Rectangle::new(loc, (TOAST.0 as i32, TOAST.1 as i32).into());
    let output = f.state.space.outputs().next().unwrap().clone();
    let panel_geo = {
        let map = smithay::desktop::layer_map_for_output(&output);
        let layer = map.layers().next().expect("the panel");
        map.layer_geometry(layer).unwrap()
    };
    assert_eq!(panel_geo.loc.y, 1080 - PANEL, "the panel is at the bottom");
    assert!(
        !toast.overlaps(panel_geo),
        "the toast {toast:?} clears the panel {panel_geo:?}"
    );
    assert_eq!(toast.loc.y + toast.size.h, 1080 - PANEL - MARGIN);

    // The panel goes away: the whole screen is usable again.
    panel.layer_surface.destroy();
    panel.surface.destroy();
    f.roundtrip(&mut c);
    assert!(
        f.pump_until(WAIT, |_| work_area(&x) == Some([0, 0, 1920, 1080])),
        "_NET_WORKAREA follows the usable area: {:?}",
        work_area(&x)
    );
}

/// Phase 2 exit test: the taskbar came over a fullscreen game while a Steam
/// toast showed, because the toast was the top window. A window that places
/// itself shows above the game, and the game still covers the panel; an
/// ordinary window above the game brings the panel back.
#[test]
fn a_toast_over_a_fullscreen_window_leaves_the_panel_covered() {
    use reika_comp::shell::Hit;
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1::Layer,
        zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
    };
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let panel = c.layer(
        Layer::Top,
        Anchor::Bottom | Anchor::Left | Anchor::Right,
        (0, 44),
        44,
        KeyboardInteractivity::None,
    );
    f.roundtrip(&mut c);
    c.draw_layer(&panel, 0xffff_0000);
    f.roundtrip(&mut c);
    let x = X::connect(f.start_xwayland());
    let output = f.state.space.outputs().next().unwrap().clone();
    let window_at = |s: &Reika, x: f64, y: f64| match s.hit((x, y).into()) {
        Some(Hit::Window { window, .. }) => Some(window),
        _ => None,
    };

    let game = x.window((0, 0), (1920, 1080), false);
    x.no_decorations(game);
    x.map(game);
    assert!(f.pump_until(WAIT, mapped(game)));
    let game_w = x11_window(&f.state, game).unwrap();
    assert!(f.pump_until(WAIT, |_| game_w.is_fullscreen()), "fullscreen");
    assert!(f.state.fullscreen_on_top(&output));

    let toast = x.window((1600, 900), (300, 100), true);
    x.map(toast);
    assert!(f.pump_until(WAIT, mapped(toast)));
    let toast_w = x11_window(&f.state, toast).unwrap();
    assert!(f.state.fullscreen_on_top(&output), "with the toast");
    assert_eq!(f.state.top_window(&output), Some(&game_w));
    assert_eq!(window_at(&f.state, 100.0, 1070.0), Some(game_w), "over the panel");
    assert_eq!(
        window_at(&f.state, 1700.0, 950.0),
        Some(toast_w),
        "the toast shows"
    );

    let other = x.window((0, 0), (400, 300), false);
    x.map(other);
    assert!(f.pump_until(WAIT, mapped(other)));
    assert!(!f.state.fullscreen_on_top(&output), "with an ordinary window");
    assert_eq!(window_at(&f.state, 100.0, 1070.0), None, "the panel is back");
}

/// Phase 2 exit test: a game's launcher was invisible. Wine opened it with
/// an opacity of 0, then deleted the property, as a window without it is
/// opaque; it was still drawn with 0.
#[test]
fn a_window_whose_opacity_is_deleted_is_opaque() {
    const OPAQUE: u32 = 0xff33_6699;
    let mut f = Fixture::new(&["800x600"]);
    let x = X::connect(f.start_xwayland());
    let opacity = x.atom("_NET_WM_WINDOW_OPACITY");
    let set = |id: u32, value: u32| {
        x.conn
            .change_property32(PropMode::REPLACE, id, opacity, AtomEnum::CARDINAL, &[value])
            .unwrap();
        x.conn.flush().unwrap();
    };
    let id = x.window((0, 0), (400, 300), false);
    x.no_decorations(id);
    set(id, 0);
    x.map(id);
    assert!(f.pump_until(WAIT, mapped(id)));
    let surface = x11_window(&f.state, id).unwrap().x11().unwrap().clone();
    let center = |f: &mut Fixture| {
        f.render();
        let headless = f.state.backend.headless().unwrap();
        headless.snapshot("HEADLESS-1").unwrap().pixel(400, 300)
    };
    assert_eq!(surface.opacity(), Some(0));
    let ground = center(&mut f);
    assert_ne!(ground, OPAQUE);

    set(id, u32::MAX / 2);
    assert!(f.pump_until(WAIT, |_| surface.opacity() == Some(u32::MAX / 2)));
    let half = center(&mut f);
    assert!(half != ground && half != OPAQUE, "half: {half:08x}");

    x.conn.delete_property(id, opacity).unwrap();
    x.conn.flush().unwrap();
    assert!(f.pump_until(WAIT, |_| surface.opacity().is_none()), "deleted");
    assert_eq!(center(&mut f), OPAQUE);
}
