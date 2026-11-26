// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 1 M2: XWayland. Each test starts a real Xwayland and drives it with
//! an X11 client (`x11rb`). Needs the `Xwayland` binary.

mod common;

use std::time::Duration;

use common::*;
use reika_comp::{Reika, focus::KeyboardFocus, shell::ReikaWindow};
use x11rb::{
    connection::Connection,
    protocol::xproto::{
        AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt, CreateWindowAux, EventMask,
        PropMode, WindowClass,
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
