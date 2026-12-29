// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Headless test fixture: the compositor and scripted Wayland clients in one
//! thread, connected through socket pairs, so every step is deterministic.

#![allow(dead_code)]

pub mod capture;
pub mod clipboard;
pub mod data_control;
pub mod displays;
pub mod dragging;
pub mod lock;
pub mod power;
pub mod presentation;
pub mod preview;
pub mod shell;
pub mod taskbar;

use std::{
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};

use reika_comp::{
    Options, Reika,
    backend::headless::{self, OutputSpec},
    privilege::Trust,
    shell::ReikaWindow,
};
use smithay::{
    backend::input::{ButtonState, InputTime, KeyState, Keycode},
    reexports::{
        calloop::EventLoop,
        wayland_server::{Client, Display},
    },
    utils::{Logical, Point},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat,
        wl_shm, wl_shm_pool, wl_surface, wl_touch,
    },
};
use wayland_protocols::ext::workspace::v1::client::{
    ext_workspace_group_handle_v1, ext_workspace_handle_v1, ext_workspace_manager_v1,
};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1, zwp_keyboard_shortcuts_inhibitor_v1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_confined_pointer_v1, zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_pinch_v1, zwp_pointer_gesture_swipe_v1, zwp_pointer_gestures_v1,
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1,
};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1, wp_security_context_v1,
};
use wayland_protocols::wp::tearing_control::v1::client::{
    wp_tearing_control_manager_v1, wp_tearing_control_v1,
};
use wayland_protocols::wp::text_input::zv3::client::{zwp_text_input_manager_v3, zwp_text_input_v3};
use wayland_protocols::xdg::activation::v1::client::{xdg_activation_token_v1, xdg_activation_v1};
use wayland_protocols::xdg::foreign::zv2::client::{
    zxdg_exported_v2, zxdg_exporter_v2, zxdg_imported_v2, zxdg_importer_v2,
};
use wayland_protocols::xdg::{
    decoration::zv1::client::{zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1},
    shell::client::{xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base},
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_keyboard_grab_v2, zwp_input_method_manager_v2, zwp_input_method_v2,
    zwp_input_popup_surface_v2,
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1, zwp_virtual_keyboard_v1,
};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

pub const BTN_LEFT: u32 = 0x110;
/// Evdev codes plus 8 (xkb keycodes).
pub const KEY_LEFTALT: u32 = 56 + 8;
pub const KEY_TAB: u32 = 15 + 8;

/// How a window is not shown, while desktop 1 is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Hidden {
    Minimized,
    /// On desktop 2.
    Elsewhere,
    /// Minimized, and on desktop 2.
    Both,
}

impl Hidden {
    pub const ALL: [Hidden; 3] = [Hidden::Minimized, Hidden::Elsewhere, Hidden::Both];
}

pub struct Fixture {
    pub event_loop: EventLoop<'static, Reika>,
    pub state: Reika,
}

impl Fixture {
    pub fn new(outputs: &[&str]) -> Fixture {
        Self::with_theme(outputs, "night")
    }

    /// A fixture with a theme from `tests/data/theme`.
    pub fn with_theme(outputs: &[&str], theme: &str) -> Fixture {
        Self::with_options(
            outputs,
            Options {
                theme: Some(theme.into()),
                ..Default::default()
            },
        )
    }

    /// A fixture with options; no socket, and themes from `tests/data/theme`.
    pub fn with_options(outputs: &[&str], options: Options) -> Fixture {
        // The same keymap on every machine: xkb's defaults otherwise come
        // from XKB_DEFAULT_* (grp:alt_shift_toggle, for one, takes Shift
        // away while Alt is held).
        static CLEAN_ENV: std::sync::Once = std::sync::Once::new();
        CLEAN_ENV.call_once(|| {
            for var in [
                "XKB_DEFAULT_RULES",
                "XKB_DEFAULT_MODEL",
                "XKB_DEFAULT_LAYOUT",
                "XKB_DEFAULT_VARIANT",
                "XKB_DEFAULT_OPTIONS",
            ] {
                // Safety: every test makes its fixture before anything reads
                // the environment, and `call_once` holds the others back
                // until this is done.
                unsafe { std::env::remove_var(var) };
            }
        });
        let event_loop = EventLoop::<Reika>::try_new().expect("event loop");
        let display = Display::<Reika>::new().expect("display");
        // No cursor themes: the built-in arrow, the same on every machine.
        let no_cursors = std::env::temp_dir().join("reika-test-no-cursors");
        let options = Options {
            socket: Some(String::new()),
            // Never the user's own settings files.
            config: options.config.or(Some(reika_comp::reika_config::Layers::none())),
            // Frames show where things are, not where they are sliding to.
            animations: options.animations.or(Some(false)),
            cursor_path: options.cursor_path.or(Some(no_cursors)),
            // Never a real locker.
            locker: options.locker.or(Some(String::new())),
            theme: options.theme,
            theme_dir: Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/theme")),
            ..options
        };
        let mut state = Reika::new(display, event_loop.handle(), event_loop.get_signal(), &options);
        let specs: Vec<OutputSpec> = outputs.iter().map(|s| s.parse().expect("output spec")).collect();
        headless::init(&mut state, &specs).expect("headless backend");
        Fixture { event_loop, state }
    }

    /// An ordinary client.
    pub fn client(&mut self) -> TestClient {
        self.client_with(Trust::default())
    }

    /// A client outside a sandbox, with the given trust. The compositor
    /// would identify it as the test program, so its trust is set directly.
    pub fn client_with(&mut self, trust: Trust) -> TestClient {
        let (server, client) = UnixStream::pair().expect("socket pair");
        self.state.insert_client(server, trust).expect("insert client");
        let mut client = self.connect(client);
        self.bind_globals(&mut client);
        client
    }

    /// A client on an existing connection: it knows the globals, and has
    /// only bound the registry.
    pub fn connect(&mut self, client: UnixStream) -> TestClient {
        client.set_nonblocking(true).expect("non-blocking client socket");
        let conn = Connection::from_socket(client).expect("client connection");
        let queue = conn.new_event_queue::<ClientState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut client = TestClient {
            conn,
            queue,
            qh,
            state: ClientState::default(),
        };
        client.state.registry = Some(registry);
        self.roundtrip(&mut client);
        client
    }

    fn bind_globals(&mut self, client: &mut TestClient) {
        let registry = client.state.registry.clone().expect("registry");
        let qh = client.qh.clone();
        let globals = std::mem::take(&mut client.state.globals);
        let bind = |interface: &str, version: u32| {
            let (name, available) = globals
                .iter()
                .find(|g| g.1 == interface)
                .map(|g| (g.0, g.2))
                .unwrap_or_else(|| panic!("no {interface}"));
            (name, version.min(available))
        };
        let state = &mut client.state;
        let (n, v) = bind("wl_compositor", 6);
        state.compositor = Some(registry.bind(n, v, &qh, ()));
        let (n, v) = bind("xdg_wm_base", 6);
        state.wm_base = Some(registry.bind(n, v, &qh, ()));
        let (n, v) = bind("wl_shm", 1);
        state.shm = Some(registry.bind(n, v, &qh, ()));
        let (n, v) = bind("wl_seat", 9);
        state.seat = Some(registry.bind(n, v, &qh, ()));
        let (n, v) = bind("zxdg_decoration_manager_v1", 1);
        state.decoration = Some(registry.bind(n, v, &qh, ()));
        let (n, v) = bind("zwlr_layer_shell_v1", 4);
        state.layer_shell = Some(registry.bind(n, v, &qh, ()));
        let (n, v) = bind("xdg_activation_v1", 1);
        state.activation = Some(registry.bind(n, v, &qh, ()));
        let (n, v) = bind("wp_cursor_shape_manager_v1", 1);
        state.cursor_shape = Some(registry.bind(n, v, &qh, ()));
        state.outputs = globals
            .iter()
            .filter(|g| g.1 == "wl_output")
            .map(|g| registry.bind(g.0, 4.min(g.2), &qh, ()))
            .collect();
        client.state.globals = globals;
        let seat = client.state.seat.clone().expect("seat");
        client.state.keyboard = Some(seat.get_keyboard(&client.qh, ()));
        client.state.pointer = Some(seat.get_pointer(&client.qh, ()));
        self.roundtrip(client);
    }

    /// One event-loop round, as the compositor runs it.
    pub fn dispatch(&mut self) {
        self.event_loop
            .dispatch(Some(Duration::ZERO), &mut self.state)
            .expect("dispatch");
        self.state.after_round();
    }

    /// Renders every output (sending frame callbacks) and flushes.
    pub fn render(&mut self) {
        self.state.needs_redraw = true;
        headless::render(&mut self.state);
        self.state.after_round();
    }

    /// Exchanges messages until the client's sync request is answered.
    pub fn roundtrip(&mut self, client: &mut TestClient) {
        let done = Arc::new(AtomicBool::new(false));
        client.conn.display().sync(&client.qh, done.clone());
        for _ in 0..200 {
            client.conn.flush().expect("client flush");
            self.dispatch();
            if let Some(guard) = client.queue.prepare_read() {
                let _ = guard.read();
            }
            client
                .queue
                .dispatch_pending(&mut client.state)
                .expect("client dispatch");
            if done.load(Ordering::SeqCst) {
                return;
            }
        }
        panic!("roundtrip did not finish");
    }

    /// Starts Xwayland and waits (up to 15 s) until it is ready.
    pub fn start_xwayland(&mut self) -> u32 {
        reika_comp::xwayland::start(&mut self.state, |_, _| {});
        assert!(
            self.pump_until(Duration::from_secs(15), |s| s.xwm.is_some()),
            "Xwayland ready"
        );
        self.state.xdisplay.expect("display number")
    }

    /// Runs the event loop (rendering as the headless timer would) until
    /// `done` holds or the timeout passes.
    pub fn pump_until(&mut self, timeout: Duration, done: impl Fn(&Reika) -> bool) -> bool {
        let start = std::time::Instant::now();
        while start.elapsed() < timeout {
            if done(&self.state) {
                return true;
            }
            self.event_loop
                .dispatch(Some(Duration::from_millis(5)), &mut self.state)
                .expect("dispatch");
            self.state.after_round();
            headless::render(&mut self.state);
            self.state.after_round();
        }
        done(&self.state)
    }

    /// The compositor's side of the client that has a test window.
    pub fn server_client(&self, w: &TestWindow) -> Client {
        use smithay::reexports::wayland_server::Resource;
        let surface = self.window(w).wl_surface().expect("surface");
        surface.client().expect("a connected client")
    }

    pub fn windows(&self) -> Vec<ReikaWindow> {
        self.state.space.elements().cloned().collect()
    }

    /// The server-side window of a test window.
    pub fn window(&self, w: &TestWindow) -> ReikaWindow {
        use wayland_client::Proxy;
        let id = w.surface.id().protocol_id();
        self.state
            .space
            .elements()
            .chain(&self.state.minimized)
            .chain(&self.state.unmapped)
            .chain(self.state.hidden_windows())
            .find(|s| {
                use smithay::reexports::wayland_server::Resource;
                s.wl_surface().is_some_and(|s| s.id().protocol_id() == id)
            })
            .cloned()
            .expect("server window")
    }

    pub fn hide(&mut self, window: &ReikaWindow, how: Hidden) {
        if how != Hidden::Elsewhere {
            self.state.minimize(window);
        }
        if how != Hidden::Minimized {
            self.state.move_to_desktop(window, 1);
        }
        self.state.after_round();
        self.assert_hidden(window, how);
    }

    /// Shows a window again, and checks that nothing else lists it as hidden.
    pub fn show(&mut self, window: &ReikaWindow) {
        self.state.switch_desktop(self.state.window_desk(window));
        self.state.activate(window);
        self.state.after_round();
        assert!(self.windows().contains(window), "shown");
        self.assert_listed_once();
    }

    /// Checks that a window is hidden in this way only, with desktop 1 shown.
    pub fn assert_hidden(&self, window: &ReikaWindow, how: Hidden) {
        self.assert_listed_once();
        assert_eq!(self.state.current_desk, 0, "{how:?}: the same desktop");
        assert!(!self.windows().contains(window), "{how:?}: not shown");
        assert_eq!(
            self.state.minimized.contains(window),
            how != Hidden::Elsewhere,
            "{how:?}: minimized"
        );
        assert_eq!(
            self.state.hidden_windows().any(|w| w == window),
            how == Hidden::Elsewhere,
            "{how:?}: hidden with its desktop"
        );
        let desk = usize::from(how != Hidden::Minimized);
        assert_eq!(self.state.window_desk(window), desk, "{how:?}: its desktop");
    }

    /// Every window is shown, minimized, or hidden with its desktop: never
    /// two of them.
    pub fn assert_listed_once(&self) {
        let all = self.state.all_windows();
        for (i, window) in all.iter().enumerate() {
            assert!(
                !all[i + 1..].contains(window),
                "{:?} is in two lists",
                window.title()
            );
        }
    }

    pub fn frame_location(&self, w: &TestWindow) -> Option<Point<i32, Logical>> {
        self.state.space.element_location(&self.window(w))
    }

    pub fn move_pointer(&mut self, x: f64, y: f64) {
        self.state.pointer_motion_to((x, y).into(), InputTime::now());
        self.state.after_round();
    }

    pub fn click(&mut self, x: f64, y: f64) {
        self.move_pointer(x, y);
        self.state
            .pointer_button(BTN_LEFT, ButtonState::Pressed, InputTime::now());
        self.state
            .pointer_button(BTN_LEFT, ButtonState::Released, InputTime::now());
        self.state.after_round();
    }

    pub fn key(&mut self, code: u32, state: KeyState) {
        self.state
            .keyboard_key(Keycode::new(code), state, InputTime::now());
        self.state.after_round();
    }

    /// Presses and releases a key (an xkb keycode).
    pub fn tap(&mut self, code: u32) {
        self.key(code, KeyState::Pressed);
        self.key(code, KeyState::Released);
    }

    /// Mouse or touchpad motion, accelerated as given (unaccelerated: half).
    pub fn nudge_pointer(&mut self, dx: f64, dy: f64) {
        self.state
            .pointer_motion_relative((dx, dy).into(), (dx / 2.0, dy / 2.0).into(), InputTime::now());
        self.state.after_round();
    }

    pub fn pointer_location(&self) -> Point<f64, Logical> {
        self.state.seat.get_pointer().unwrap().current_location()
    }

    /// A finger down on the touchscreen at a point (compositor space).
    pub fn touch_down(&mut self, slot: u32, (x, y): (f64, f64)) {
        self.state
            .touch_down(Some(slot).into(), (x, y).into(), InputTime::now());
        self.state.touch_frame();
        self.state.after_round();
    }

    pub fn touch_move(&mut self, slot: u32, (x, y): (f64, f64)) {
        self.state
            .touch_motion(Some(slot).into(), (x, y).into(), InputTime::now());
        self.state.touch_frame();
        self.state.after_round();
    }

    pub fn touch_up(&mut self, slot: u32) {
        self.state.touch_up(Some(slot).into(), InputTime::now());
        self.state.touch_frame();
        self.state.after_round();
    }

    pub fn tap_screen(&mut self, at: (f64, f64)) {
        self.touch_down(0, at);
        self.touch_up(0);
    }

    /// A touchpad swipe with `fingers`, in `steps` equal updates covering (dx, dy).
    pub fn swipe(&mut self, fingers: u32, (dx, dy): (f64, f64), steps: u32, cancelled: bool) {
        self.state.swipe_begin(fingers, InputTime::now());
        for _ in 0..steps {
            let d = (dx / steps as f64, dy / steps as f64);
            self.state.swipe_update(d.into(), InputTime::now());
        }
        self.state.swipe_end(cancelled, InputTime::now());
        self.state.after_round();
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Configure {
    pub size: (i32, i32),
    pub states: Vec<xdg_toplevel::State>,
    pub bounds: Option<(i32, i32)>,
    pub decoration: Option<zxdg_toplevel_decoration_v1::Mode>,
}

impl Configure {
    pub fn has(&self, state: xdg_toplevel::State) -> bool {
        self.states.contains(&state)
    }
}

#[derive(Default)]
pub struct WindowEvents {
    pub configures: Vec<Configure>,
    pending: Configure,
    pub serial: Option<u32>,
    /// The last serial acknowledged (acknowledging one twice is an error).
    pub acked: Option<u32>,
    pub closed: bool,
    /// How often it was asked to close.
    pub closes: u32,
}

pub struct TestWindow {
    pub surface: wl_surface::WlSurface,
    pub xdg_surface: xdg_surface::XdgSurface,
    pub toplevel: xdg_toplevel::XdgToplevel,
    pub decoration: Option<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1>,
    pub index: usize,
}

pub struct TestLayer {
    pub surface: wl_surface::WlSurface,
    pub layer_surface: zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
    pub index: usize,
}

#[derive(Default)]
pub struct LayerEvents {
    pub serial: Option<u32>,
    pub size: (u32, u32),
    pub closed: bool,
}

pub struct TestPopup {
    pub surface: wl_surface::WlSurface,
    pub xdg_surface: xdg_surface::XdgSurface,
    pub popup: xdg_popup::XdgPopup,
    pub size: (i32, i32),
}

#[derive(Default)]
pub struct ClientState {
    pub capture: capture::CaptureEvents,
    pub displays: displays::DisplayEvents,
    pub display_manager: Option<
        wayland_protocols_wlr::output_management::v1::client::zwlr_output_manager_v1::ZwlrOutputManagerV1,
    >,
    pub lock: lock::LockEvents,
    pub power: power::PowerEvents,
    pub presentation: presentation::PresentationEvents,
    pub clipboard: clipboard::ClipboardEvents,
    pub data_control: data_control::Events,
    pub drags: dragging::DragEvents,
    pub shell: shell::ShellEvents,
    pub previews: Vec<preview::PreviewEvents>,
    /// `xdg-foreign`: handles received, and how many imports have ended.
    pub foreign_handles: Vec<String>,
    pub foreign_ended: u32,
    /// Keys held (evdev codes) at the last `wl_keyboard.enter`.
    pub enter_keys: Vec<u32>,
    /// Depressed modifiers, latest.
    pub modifiers: u32,
    /// Pointer buttons: (code, pressed).
    pub buttons: Vec<(u32, bool)>,
    pub wlr_windows: Vec<taskbar::WlrWindow>,
    pub wlr_finished: bool,
    pub ext_windows: Vec<taskbar::ExtWindow>,
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub wm_base: Option<xdg_wm_base::XdgWmBase>,
    pub shm: Option<wl_shm::WlShm>,
    pub seat: Option<wl_seat::WlSeat>,
    pub decoration: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    pub outputs: Vec<wl_output::WlOutput>,
    pub keyboard: Option<wl_keyboard::WlKeyboard>,
    pub pointer: Option<wl_pointer::WlPointer>,
    pub windows: Vec<WindowEvents>,
    /// Keyboard focus: the surface protocol id, or none.
    pub keyboard_focus: Option<u32>,
    /// Key events received: (evdev code, pressed).
    pub keys: Vec<(u32, bool)>,
    /// Keymaps received.
    pub keymaps: u32,
    pub pointer_focus: Option<u32>,
    pub pointer_serial: u32,
    pub popup_serial: Option<u32>,
    /// Advertised globals: name, interface, version.
    pub globals: Vec<(u32, String, u32)>,
    pub layer_shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    pub activation: Option<xdg_activation_v1::XdgActivationV1>,
    pub cursor_shape: Option<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1>,
    pub layers: Vec<LayerEvents>,
    /// Popups closed by the compositor (`popup_done`), by protocol id.
    pub popups_done: Vec<u32>,
    /// Last popup configure: x, y, width, height.
    pub popup_geometry: Option<(i32, i32, i32, i32)>,
    /// Tokens of `xdg_popup.repositioned`, in order.
    pub repositioned: Vec<u32>,
    /// Activation tokens received.
    pub tokens: Vec<String>,
    pub registry: Option<wl_registry::WlRegistry>,
    /// ext-workspace-v1: workspaces in announcement order, group outputs, and `done` events.
    pub workspaces: Vec<Workspace>,
    pub workspace_outputs: Vec<u32>,
    pub workspace_done: u32,
    pub workspace_group: Option<ext_workspace_group_handle_v1::ExtWorkspaceGroupHandleV1>,
    /// `wp_fractional_scale_v1.preferred_scale` per window index, latest last.
    pub fractional: Vec<(usize, u32)>,
    /// What a text-input client heard (`zwp_text_input_v3`).
    pub text: Vec<TextEvent>,
    /// What an input-method client heard (`zwp_input_method_v2`), and its `done` count.
    pub im: Vec<ImEvent>,
    pub im_done: u32,
    /// Keys through an input method's keyboard grab: (evdev code, pressed).
    pub grab_keys: Vec<(u32, bool)>,
    /// The grab's keymap, for a virtual keyboard to pass on.
    pub grab_keymap: Option<(std::os::fd::OwnedFd, u32)>,
    /// The seat keyboard's latest keymap.
    pub keymap: Option<(std::os::fd::OwnedFd, u32)>,
    /// Relative motion: (dx, dy, unaccelerated dx, dy).
    pub relative: Vec<(f64, f64, f64, f64)>,
    pub constraint: Vec<ConstraintEvent>,
    pub gestures: Vec<GestureEvent>,
    /// Shortcuts inhibitor: true for active, false for inactive.
    pub inhibitor: Vec<bool>,
    /// The seat's latest capabilities.
    pub capabilities: Option<wl_seat::Capability>,
    pub touch: Option<wl_touch::WlTouch>,
    pub touches: Vec<TouchEvent>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TouchEvent {
    /// Surface protocol ID, touch ID, surface-local position, serial.
    Down {
        surface: u32,
        id: i32,
        at: (f64, f64),
        serial: u32,
    },
    Motion {
        id: i32,
        at: (f64, f64),
    },
    Up {
        id: i32,
    },
    Frame,
    Cancel,
}

impl Dispatch<wl_seat::WlSeat, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(c),
        } = event
        {
            state.capabilities = Some(c);
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::Proxy;
        state.touches.push(match event {
            wl_touch::Event::Down {
                surface,
                id,
                x,
                y,
                serial,
                ..
            } => TouchEvent::Down {
                surface: surface.id().protocol_id(),
                id,
                at: (x, y),
                serial,
            },
            wl_touch::Event::Motion { id, x, y, .. } => TouchEvent::Motion { id, at: (x, y) },
            wl_touch::Event::Up { id, .. } => TouchEvent::Up { id },
            wl_touch::Event::Frame => TouchEvent::Frame,
            wl_touch::Event::Cancel => TouchEvent::Cancel,
            _ => return,
        });
    }
}

impl TestClient {
    /// The seat's touch device (once the seat has touch).
    pub fn touch(&mut self) -> wl_touch::WlTouch {
        let seat = self.state.seat.clone().unwrap();
        let touch = seat.get_touch(&self.qh, ());
        self.state.touch = Some(touch.clone());
        touch
    }

    /// Touch events other than frames.
    pub fn touch_events(&self) -> Vec<TouchEvent> {
        self.state
            .touches
            .iter()
            .filter(|e| **e != TouchEvent::Frame)
            .cloned()
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConstraintEvent {
    Locked,
    Unlocked,
    Confined,
    Unconfined,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GestureEvent {
    SwipeBegin(u32),
    SwipeUpdate(f64, f64),
    SwipeEnd(bool),
    PinchBegin(u32),
    PinchUpdate(f64),
    PinchEnd(bool),
}

// Option-wrapped globals keep `Default`; these accessors unwrap them.
macro_rules! global {
    ($name:ident, $ty:ty) => {
        impl ClientState {
            pub fn $name(&self) -> &$ty {
                self.$name.as_ref().expect(stringify!($name))
            }
        }
    };
}
global!(compositor, wl_compositor::WlCompositor);
global!(wm_base, xdg_wm_base::XdgWmBase);
global!(shm, wl_shm::WlShm);

pub struct TestClient {
    pub conn: Connection,
    pub queue: EventQueue<ClientState>,
    pub qh: QueueHandle<ClientState>,
    pub state: ClientState,
}

impl TestClient {
    /// Creates a toplevel and makes the initial (bufferless) commit.
    pub fn toplevel(&mut self, with_decoration: bool) -> TestWindow {
        let index = self.state.windows.len();
        self.state.windows.push(WindowEvents::default());
        let surface = self.state.compositor().create_surface(&self.qh, ());
        let xdg_surface = self.state.wm_base().get_xdg_surface(&surface, &self.qh, index);
        let toplevel = xdg_surface.get_toplevel(&self.qh, index);
        let decoration = if with_decoration {
            self.state
                .decoration
                .as_ref()
                .map(|m| m.get_toplevel_decoration(&toplevel, &self.qh, index))
        } else {
            None
        };
        surface.commit();
        TestWindow {
            surface,
            xdg_surface,
            toplevel,
            decoration,
            index,
        }
    }

    pub fn events(&self, w: &TestWindow) -> &WindowEvents {
        &self.state.windows[w.index]
    }

    pub fn last_configure(&self, w: &TestWindow) -> Configure {
        self.events(w).configures.last().cloned().expect("a configure")
    }

    /// Acks the last configure and commits a buffer of `size` (or the configured size).
    pub fn ack_and_draw(&mut self, w: &TestWindow, size: Option<(i32, i32)>, color: u32) {
        let configure = self.last_configure(w);
        let serial = self.events(w).serial.expect("configure serial");
        if self.state.windows[w.index].acked != Some(serial) {
            w.xdg_surface.ack_configure(serial);
            self.state.windows[w.index].acked = Some(serial);
        }
        let size = match configure.size {
            (0, 0) | (0, _) | (_, 0) => size.expect("a size for an unsized configure"),
            s => s,
        };
        let buffer = self.buffer(size, color);
        w.surface.attach(Some(&buffer), 0, 0);
        w.surface.damage_buffer(0, 0, size.0, size.1);
        w.surface.commit();
    }

    pub fn buffer(&self, (w, h): (i32, i32), color: u32) -> wl_buffer::WlBuffer {
        self.buffer_of((w, h), &vec![color; (w * h) as usize])
    }

    /// A buffer with these pixels, in rows.
    pub fn buffer_of(&self, (w, h): (i32, i32), pixels: &[u32]) -> wl_buffer::WlBuffer {
        let mut file = tempfile::tempfile().expect("shm file");
        let pixels: Vec<u8> = pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
        file.write_all(&pixels).expect("shm write");
        let pool = self
            .state
            .shm()
            .create_pool(file.as_fd(), w * h * 4, &self.qh, ());
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, &self.qh, ());
        pool.destroy();
        buffer
    }

    /// A popup of `parent`, at `(x, y)` in its window geometry, with a buffer.
    pub fn popup(&mut self, parent: &TestWindow, (x, y): (i32, i32), (w, h): (i32, i32)) -> TestPopup {
        let surface = self.state.compositor().create_surface(&self.qh, ());
        let xdg_surface = self
            .state
            .wm_base()
            .get_xdg_surface(&surface, &self.qh, usize::MAX);
        let positioner = self.state.wm_base().create_positioner(&self.qh, ());
        positioner.set_size(w, h);
        positioner.set_anchor_rect(x, y, 1, 1);
        positioner.set_anchor(xdg_positioner::Anchor::TopLeft);
        positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
        let popup = xdg_surface.get_popup(Some(&parent.xdg_surface), &positioner, &self.qh, ());
        surface.commit();
        TestPopup {
            surface,
            xdg_surface,
            popup,
            size: (w, h),
        }
    }

    /// A layer surface with a size, anchors, exclusive zone, and keyboard
    /// interactivity; makes the initial commit.
    pub fn layer(
        &mut self,
        layer: zwlr_layer_shell_v1::Layer,
        anchor: zwlr_layer_surface_v1::Anchor,
        size: (u32, u32),
        zone: i32,
        keyboard: zwlr_layer_surface_v1::KeyboardInteractivity,
    ) -> TestLayer {
        self.layer_on(None, layer, anchor, size, zone, keyboard)
    }

    /// As `layer`, on an output the client names.
    pub fn layer_on(
        &mut self,
        output: Option<&wl_output::WlOutput>,
        layer: zwlr_layer_shell_v1::Layer,
        anchor: zwlr_layer_surface_v1::Anchor,
        size: (u32, u32),
        zone: i32,
        keyboard: zwlr_layer_surface_v1::KeyboardInteractivity,
    ) -> TestLayer {
        let index = self.state.layers.len();
        self.state.layers.push(LayerEvents::default());
        let surface = self.state.compositor().create_surface(&self.qh, ());
        let shell = self.state.layer_shell.clone().expect("layer shell");
        let layer_surface = shell.get_layer_surface(&surface, output, layer, "test".into(), &self.qh, index);
        layer_surface.set_size(size.0, size.1);
        layer_surface.set_anchor(anchor);
        layer_surface.set_exclusive_zone(zone);
        layer_surface.set_keyboard_interactivity(keyboard);
        surface.commit();
        TestLayer {
            surface,
            layer_surface,
            index,
        }
    }

    /// Acks the layer's configure and draws a buffer of the configured size.
    pub fn draw_layer(&mut self, layer: &TestLayer, color: u32) {
        let events = &self.state.layers[layer.index];
        let serial = events.serial.expect("layer configure");
        let (w, h) = events.size;
        layer.layer_surface.ack_configure(serial);
        let buffer = self.buffer((w as i32, h as i32), color);
        layer.surface.attach(Some(&buffer), 0, 0);
        layer.surface.commit();
    }

    /// A popup of a layer surface (through `get_popup`) at an anchor point.
    pub fn layer_popup(
        &mut self,
        parent: &TestLayer,
        (x, y): (i32, i32),
        (w, h): (i32, i32),
        flip: bool,
    ) -> TestPopup {
        let surface = self.state.compositor().create_surface(&self.qh, ());
        let xdg_surface = self
            .state
            .wm_base()
            .get_xdg_surface(&surface, &self.qh, usize::MAX);
        let positioner = self.state.wm_base().create_positioner(&self.qh, ());
        positioner.set_size(w, h);
        positioner.set_anchor_rect(x, y, 1, 1);
        positioner.set_anchor(xdg_positioner::Anchor::BottomLeft);
        positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
        if flip {
            positioner.set_constraint_adjustment(xdg_positioner::ConstraintAdjustment::FlipY);
        }
        let popup = xdg_surface.get_popup(None, &positioner, &self.qh, ());
        parent.layer_surface.get_popup(&popup);
        surface.commit();
        TestPopup {
            surface,
            xdg_surface,
            popup,
            size: (w, h),
        }
    }

    /// A popup of a popup (a submenu): at an anchor point in its parent,
    /// growing right and down, flipped and slid back on screen if allowed.
    pub fn child_popup(
        &mut self,
        parent: &TestPopup,
        (x, y): (i32, i32),
        (w, h): (i32, i32),
        fit: bool,
    ) -> TestPopup {
        let surface = self.state.compositor().create_surface(&self.qh, ());
        let xdg_surface = self
            .state
            .wm_base()
            .get_xdg_surface(&surface, &self.qh, usize::MAX);
        let positioner = self.state.wm_base().create_positioner(&self.qh, ());
        positioner.set_size(w, h);
        positioner.set_anchor_rect(x, y, 1, 1);
        positioner.set_anchor(xdg_positioner::Anchor::TopRight);
        positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
        if fit {
            positioner.set_constraint_adjustment(
                xdg_positioner::ConstraintAdjustment::FlipX
                    | xdg_positioner::ConstraintAdjustment::FlipY
                    | xdg_positioner::ConstraintAdjustment::SlideY,
            );
        }
        let popup = xdg_surface.get_popup(Some(&parent.xdg_surface), &positioner, &self.qh, ());
        surface.commit();
        TestPopup {
            surface,
            xdg_surface,
            popup,
            size: (w, h),
        }
    }

    /// Asks for an activation token, made with `serial` (or none).
    pub fn request_token(&mut self, serial: Option<u32>, surface: &wl_surface::WlSurface) {
        let activation = self.state.activation.clone().expect("activation");
        let token = activation.get_activation_token(&self.qh, ());
        if let Some(serial) = serial {
            token.set_serial(serial, self.state.seat.as_ref().expect("seat"));
        }
        token.set_surface(surface);
        token.commit();
    }

    /// Acks a popup's configure and gives it a buffer.
    pub fn draw_popup(&mut self, popup: &TestPopup, color: u32) {
        let serial = self.state.popup_serial.take().expect("popup configure");
        popup.xdg_surface.ack_configure(serial);
        let buffer = self.buffer(popup.size, color);
        popup.surface.attach(Some(&buffer), 0, 0);
        popup.surface.commit();
    }

    /// Requests a frame callback; the returned counter goes up when it is done.
    pub fn frame(&self, surface: &wl_surface::WlSurface) -> Arc<AtomicU32> {
        let counter = Arc::new(AtomicU32::new(0));
        surface.frame(&self.qh, counter.clone());
        surface.commit();
        counter
    }
}

#[derive(Debug, Clone)]
pub struct Workspace {
    pub handle: ext_workspace_handle_v1::ExtWorkspaceHandleV1,
    pub id: String,
    pub name: String,
    pub coordinates: Vec<u32>,
    pub active: bool,
    pub urgent: bool,
    pub removed: bool,
}

impl ClientState {
    /// Workspaces not removed, in coordinate order.
    pub fn workspace_list(&self) -> Vec<Workspace> {
        let mut list: Vec<Workspace> = self.workspaces.iter().filter(|w| !w.removed).cloned().collect();
        list.sort_by_key(|w| w.coordinates.clone());
        list
    }
}

impl TestClient {
    /// Binds `ext_workspace_manager_v1`.
    pub fn workspace_manager(&mut self) -> ext_workspace_manager_v1::ExtWorkspaceManagerV1 {
        let (name, _, _) = self
            .state
            .globals
            .iter()
            .find(|g| g.1 == "ext_workspace_manager_v1")
            .cloned()
            .expect("ext_workspace_manager_v1");
        self.state.registry.as_ref().unwrap().bind(name, 1, &self.qh, ())
    }

    /// Binds another `wl_output` for the first output.
    pub fn bind_output_again(&mut self) -> wl_output::WlOutput {
        let (name, _, _) = self
            .state
            .globals
            .iter()
            .find(|g| g.1 == "wl_output")
            .cloned()
            .expect("wl_output");
        self.state.registry.as_ref().unwrap().bind(name, 4, &self.qh, ())
    }
}

impl TestClient {
    /// Asks for the window's fractional scale (`wp_fractional_scale_v1`).
    pub fn fractional_scale(&mut self, w: &TestWindow) -> wp_fractional_scale_v1::WpFractionalScaleV1 {
        let (name, _, _) = self
            .state
            .globals
            .iter()
            .find(|g| g.1 == "wp_fractional_scale_manager_v1")
            .cloned()
            .expect("wp_fractional_scale_manager_v1");
        let manager: wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1 =
            self.state.registry.as_ref().unwrap().bind(name, 1, &self.qh, ());
        manager.get_fractional_scale(&w.surface, &self.qh, w.index)
    }

    /// The latest preferred scale for a window, in 120ths.
    pub fn preferred_scale(&self, w: &TestWindow) -> Option<u32> {
        self.state
            .fractional
            .iter()
            .rev()
            .find(|(i, _)| *i == w.index)
            .map(|(_, s)| *s)
    }
}

wayland_client::delegate_noop!(ClientState: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
wayland_client::delegate_noop!(ClientState: ignore zxdg_exporter_v2::ZxdgExporterV2);
wayland_client::delegate_noop!(ClientState: ignore zxdg_importer_v2::ZxdgImporterV2);
wayland_client::delegate_noop!(ClientState: ignore wp_tearing_control_manager_v1::WpTearingControlManagerV1);

impl Dispatch<zxdg_exported_v2::ZxdgExportedV2, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &zxdg_exported_v2::ZxdgExportedV2,
        event: zxdg_exported_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_exported_v2::Event::Handle { handle } = event {
            state.foreign_handles.push(handle);
        }
    }
}

impl Dispatch<zxdg_imported_v2::ZxdgImportedV2, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &zxdg_imported_v2::ZxdgImportedV2,
        event: zxdg_imported_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_imported_v2::Event::Destroyed = event {
            state.foreign_ended += 1;
        }
    }
}

wayland_client::delegate_noop!(ClientState: ignore wp_tearing_control_v1::WpTearingControlV1);
wayland_client::delegate_noop!(ClientState: ignore wp_security_context_manager_v1::WpSecurityContextManagerV1);
wayland_client::delegate_noop!(ClientState: ignore wp_security_context_v1::WpSecurityContextV1);

#[derive(Debug, Clone, PartialEq)]
pub enum TextEvent {
    Enter,
    Leave,
    Preedit(String),
    Commit(String),
    Done,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ImEvent {
    Activate,
    Deactivate,
    Unavailable,
}

impl TestClient {
    pub fn bind_global<I, U>(&mut self, interface: &str, version: u32, data: U) -> I
    where
        I: wayland_client::Proxy + 'static,
        U: Send + Sync + 'static,
        ClientState: Dispatch<I, U>,
    {
        let (name, _, _) = self
            .state
            .globals
            .iter()
            .find(|g| g.1 == interface)
            .cloned()
            .unwrap_or_else(|| panic!("no {interface}"));
        self.state
            .registry
            .as_ref()
            .unwrap()
            .bind(name, version, &self.qh, data)
    }

    /// Offers a window to other programs; its handle comes with the next
    /// round trip.
    pub fn export(&mut self, w: &TestWindow) -> zxdg_exported_v2::ZxdgExportedV2 {
        let exporter: zxdg_exporter_v2::ZxdgExporterV2 = self.bind_global("zxdg_exporter_v2", 1, ());
        exporter.export_toplevel(&w.surface, &self.qh, ())
    }

    /// Another program's window, by its handle.
    pub fn import(&mut self, handle: &str) -> zxdg_imported_v2::ZxdgImportedV2 {
        let importer: zxdg_importer_v2::ZxdgImporterV2 = self.bind_global("zxdg_importer_v2", 1, ());
        importer.import_toplevel(handle.into(), &self.qh, ())
    }

    /// A text input on the seat (`zwp_text_input_v3`), as an application has.
    pub fn text_input(&mut self) -> zwp_text_input_v3::ZwpTextInputV3 {
        let manager: zwp_text_input_manager_v3::ZwpTextInputManagerV3 =
            self.bind_global("zwp_text_input_manager_v3", 1, ());
        let seat = self.state.seat.clone().unwrap();
        manager.get_text_input(&seat, &self.qh, ())
    }

    /// The input method on the seat (`zwp_input_method_v2`), as fcitx5 has.
    pub fn input_method(&mut self) -> zwp_input_method_v2::ZwpInputMethodV2 {
        let manager: zwp_input_method_manager_v2::ZwpInputMethodManagerV2 =
            self.bind_global("zwp_input_method_manager_v2", 1, ());
        let seat = self.state.seat.clone().unwrap();
        manager.get_input_method(&seat, &self.qh, ())
    }

    /// A virtual keyboard with the keymap the grab sent (as fcitx5 makes one).
    pub fn virtual_keyboard(&mut self) -> zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1 {
        let manager: zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1 =
            self.bind_global("zwp_virtual_keyboard_manager_v1", 1, ());
        let seat = self.state.seat.clone().unwrap();
        let keyboard = manager.create_virtual_keyboard(&seat, &self.qh, ());
        let (fd, size) = self.state.grab_keymap.take().expect("the grab's keymap");
        use std::os::fd::AsFd;
        keyboard.keymap(1, fd.as_fd(), size);
        self.state.grab_keymap = Some((fd, size));
        keyboard
    }
}

impl TestClient {
    /// The keymap the seat keyboard last sent, as text.
    pub fn keymap_text(&self) -> String {
        use std::os::unix::fs::FileExt;
        let (fd, size) = self.state.keymap.as_ref().expect("a keymap");
        let file = std::fs::File::from(fd.try_clone().unwrap());
        let mut buf = vec![0; *size as usize];
        file.read_exact_at(&mut buf, 0).unwrap();
        String::from_utf8_lossy(&buf).trim_end_matches('\0').to_owned()
    }

    pub fn relative_pointer(&mut self) -> zwp_relative_pointer_v1::ZwpRelativePointerV1 {
        let manager: zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1 =
            self.bind_global("zwp_relative_pointer_manager_v1", 1, ());
        let pointer = self.state.pointer.clone().expect("pointer");
        manager.get_relative_pointer(&pointer, &self.qh, ())
    }

    fn constraints(&mut self) -> zwp_pointer_constraints_v1::ZwpPointerConstraintsV1 {
        self.bind_global("zwp_pointer_constraints_v1", 1, ())
    }

    pub fn lock_pointer(
        &mut self,
        surface: &wl_surface::WlSurface,
        lifetime: zwp_pointer_constraints_v1::Lifetime,
    ) -> zwp_locked_pointer_v1::ZwpLockedPointerV1 {
        let constraints = self.constraints();
        let pointer = self.state.pointer.clone().expect("pointer");
        constraints.lock_pointer(surface, &pointer, None, lifetime, &self.qh, ())
    }

    /// Confines the pointer to a rectangle of the surface (x, y, w, h).
    pub fn confine_pointer(
        &mut self,
        surface: &wl_surface::WlSurface,
        (x, y, w, h): (i32, i32, i32, i32),
    ) -> zwp_confined_pointer_v1::ZwpConfinedPointerV1 {
        let constraints = self.constraints();
        let pointer = self.state.pointer.clone().expect("pointer");
        let region = self.state.compositor().create_region(&self.qh, ());
        region.add(x, y, w, h);
        let confined = constraints.confine_pointer(
            surface,
            &pointer,
            Some(&region),
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &self.qh,
            (),
        );
        region.destroy();
        confined
    }

    pub fn swipe_gesture(&mut self) -> zwp_pointer_gesture_swipe_v1::ZwpPointerGestureSwipeV1 {
        let gestures: zwp_pointer_gestures_v1::ZwpPointerGesturesV1 =
            self.bind_global("zwp_pointer_gestures_v1", 3, ());
        let pointer = self.state.pointer.clone().expect("pointer");
        gestures.get_swipe_gesture(&pointer, &self.qh, ())
    }

    pub fn pinch_gesture(&mut self) -> zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1 {
        let gestures: zwp_pointer_gestures_v1::ZwpPointerGesturesV1 =
            self.bind_global("zwp_pointer_gestures_v1", 3, ());
        let pointer = self.state.pointer.clone().expect("pointer");
        gestures.get_pinch_gesture(&pointer, &self.qh, ())
    }

    pub fn inhibit_shortcuts(
        &mut self,
        surface: &wl_surface::WlSurface,
    ) -> zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1 {
        let manager: zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1 =
            self.bind_global("zwp_keyboard_shortcuts_inhibit_manager_v1", 1, ());
        let seat = self.state.seat.clone().unwrap();
        manager.inhibit_shortcuts(surface, &seat, &self.qh, ())
    }
}

wayland_client::delegate_noop!(ClientState: ignore zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1);
wayland_client::delegate_noop!(ClientState: ignore zwp_pointer_constraints_v1::ZwpPointerConstraintsV1);
wayland_client::delegate_noop!(ClientState: ignore zwp_pointer_gestures_v1::ZwpPointerGesturesV1);
wayland_client::delegate_noop!(ClientState: ignore zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1);
wayland_client::delegate_noop!(ClientState: ignore wayland_client::protocol::wl_region::WlRegion);

impl Dispatch<zwp_relative_pointer_v1::ZwpRelativePointerV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &zwp_relative_pointer_v1::ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion {
            dx,
            dy,
            dx_unaccel,
            dy_unaccel,
            ..
        } = event
        {
            state.relative.push((dx, dy, dx_unaccel, dy_unaccel));
        }
    }
}

impl Dispatch<zwp_locked_pointer_v1::ZwpLockedPointerV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &zwp_locked_pointer_v1::ZwpLockedPointerV1,
        event: zwp_locked_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.constraint.push(match event {
            zwp_locked_pointer_v1::Event::Locked => ConstraintEvent::Locked,
            _ => ConstraintEvent::Unlocked,
        });
    }
}

impl Dispatch<zwp_confined_pointer_v1::ZwpConfinedPointerV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &zwp_confined_pointer_v1::ZwpConfinedPointerV1,
        event: zwp_confined_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.constraint.push(match event {
            zwp_confined_pointer_v1::Event::Confined => ConstraintEvent::Confined,
            _ => ConstraintEvent::Unconfined,
        });
    }
}

impl Dispatch<zwp_pointer_gesture_swipe_v1::ZwpPointerGestureSwipeV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &zwp_pointer_gesture_swipe_v1::ZwpPointerGestureSwipeV1,
        event: zwp_pointer_gesture_swipe_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_pointer_gesture_swipe_v1::Event as E;
        state.gestures.push(match event {
            E::Begin { fingers, .. } => GestureEvent::SwipeBegin(fingers),
            E::Update { dx, dy, .. } => GestureEvent::SwipeUpdate(dx, dy),
            E::End { cancelled, .. } => GestureEvent::SwipeEnd(cancelled != 0),
            _ => return,
        });
    }
}

impl Dispatch<zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1,
        event: zwp_pointer_gesture_pinch_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_pointer_gesture_pinch_v1::Event as E;
        state.gestures.push(match event {
            E::Begin { fingers, .. } => GestureEvent::PinchBegin(fingers),
            E::Update { scale, .. } => GestureEvent::PinchUpdate(scale),
            E::End { cancelled, .. } => GestureEvent::PinchEnd(cancelled != 0),
            _ => return,
        });
    }
}

impl Dispatch<zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1,
        event: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.inhibitor.push(matches!(
            event,
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active
        ));
    }
}

wayland_client::delegate_noop!(ClientState: ignore zwp_text_input_manager_v3::ZwpTextInputManagerV3);
wayland_client::delegate_noop!(ClientState: ignore zwp_input_method_manager_v2::ZwpInputMethodManagerV2);
wayland_client::delegate_noop!(ClientState: ignore zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2);
wayland_client::delegate_noop!(ClientState: ignore zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1);
wayland_client::delegate_noop!(ClientState: ignore zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1);

impl Dispatch<zwp_text_input_v3::ZwpTextInputV3, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &zwp_text_input_v3::ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_text_input_v3::Event as E;
        state.text.push(match event {
            E::Enter { .. } => TextEvent::Enter,
            E::Leave { .. } => TextEvent::Leave,
            E::PreeditString { text, .. } => TextEvent::Preedit(text.unwrap_or_default()),
            E::CommitString { text } => TextEvent::Commit(text.unwrap_or_default()),
            E::Done { .. } => TextEvent::Done,
            _ => return,
        });
    }
}

impl Dispatch<zwp_input_method_v2::ZwpInputMethodV2, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &zwp_input_method_v2::ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_input_method_v2::Event as E;
        match event {
            E::Activate => state.im.push(ImEvent::Activate),
            E::Deactivate => state.im.push(ImEvent::Deactivate),
            E::Unavailable => state.im.push(ImEvent::Unavailable),
            E::Done => state.im_done += 1,
            _ => {}
        }
    }
}

impl Dispatch<zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2,
        event: zwp_input_method_keyboard_grab_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_input_method_keyboard_grab_v2::Event as E;
        match event {
            E::Keymap { fd, size, .. } => state.grab_keymap = Some((fd, size)),
            E::Key { key, state: s, .. } => state
                .grab_keys
                .push((key, s == WEnum::Value(wl_keyboard::KeyState::Pressed))),
            _ => {}
        }
    }
}

impl TestClient {
    /// The tearing-control manager (`wp_tearing_control_manager_v1`).
    pub fn tearing_manager(&mut self) -> wp_tearing_control_manager_v1::WpTearingControlManagerV1 {
        let (name, _, _) = self
            .state
            .globals
            .iter()
            .find(|g| g.1 == "wp_tearing_control_manager_v1")
            .cloned()
            .expect("wp_tearing_control_manager_v1");
        self.state.registry.as_ref().unwrap().bind(name, 1, &self.qh, ())
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, usize> for ClientState {
    fn event(
        state: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            state.fractional.push((*index, scale));
        }
    }
}

impl Dispatch<ext_workspace_manager_v1::ExtWorkspaceManagerV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ext_workspace_manager_v1::ExtWorkspaceManagerV1,
        event: ext_workspace_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_workspace_manager_v1::Event::Workspace { workspace } => state.workspaces.push(Workspace {
                handle: workspace,
                id: String::new(),
                name: String::new(),
                coordinates: Vec::new(),
                active: false,
                urgent: false,
                removed: false,
            }),
            ext_workspace_manager_v1::Event::WorkspaceGroup { workspace_group } => {
                state.workspace_group = Some(workspace_group)
            }
            ext_workspace_manager_v1::Event::Done => state.workspace_done += 1,
            _ => {}
        }
    }

    wayland_client::event_created_child!(ClientState, ext_workspace_manager_v1::ExtWorkspaceManagerV1, [
        ext_workspace_manager_v1::EVT_WORKSPACE_GROUP_OPCODE => (ext_workspace_group_handle_v1::ExtWorkspaceGroupHandleV1, ()),
        ext_workspace_manager_v1::EVT_WORKSPACE_OPCODE => (ext_workspace_handle_v1::ExtWorkspaceHandleV1, ()),
    ]);
}

impl Dispatch<ext_workspace_group_handle_v1::ExtWorkspaceGroupHandleV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ext_workspace_group_handle_v1::ExtWorkspaceGroupHandleV1,
        event: ext_workspace_group_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::Proxy;
        match event {
            ext_workspace_group_handle_v1::Event::OutputEnter { output } => {
                state.workspace_outputs.push(output.id().protocol_id())
            }
            ext_workspace_group_handle_v1::Event::OutputLeave { output } => {
                let id = output.id().protocol_id();
                state.workspace_outputs.retain(|o| *o != id);
            }
            _ => {}
        }
    }
}

impl Dispatch<ext_workspace_handle_v1::ExtWorkspaceHandleV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        handle: &ext_workspace_handle_v1::ExtWorkspaceHandleV1,
        event: ext_workspace_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(w) = state.workspaces.iter_mut().find(|w| &w.handle == handle) else {
            return;
        };
        match event {
            ext_workspace_handle_v1::Event::Id { id } => w.id = id,
            ext_workspace_handle_v1::Event::Name { name } => w.name = name,
            ext_workspace_handle_v1::Event::Coordinates { coordinates } => {
                w.coordinates = coordinates
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| u32::from_ne_bytes(*c))
                    .collect()
            }
            ext_workspace_handle_v1::Event::State { state: s } => {
                let s = match s {
                    WEnum::Value(s) => s,
                    WEnum::Unknown(_) => ext_workspace_handle_v1::State::empty(),
                };
                w.active = s.contains(ext_workspace_handle_v1::State::Active);
                w.urgent = s.contains(ext_workspace_handle_v1::State::Urgent);
            }
            ext_workspace_handle_v1::Event::Removed => w.removed = true,
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.push((name, interface, version));
        } else if let wl_registry::Event::GlobalRemove { name } = event {
            state.globals.retain(|g| g.0 != name);
        }
    }
}

impl Dispatch<wl_callback::WlCallback, Arc<AtomicBool>> for ClientState {
    fn event(
        _: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        done: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            done.store(true, Ordering::SeqCst);
        }
    }
}

impl Dispatch<wl_callback::WlCallback, Arc<AtomicU32>> for ClientState {
    fn event(
        _: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        count: &Arc<AtomicU32>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            count.fetch_add(1, Ordering::SeqCst);
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for ClientState {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, usize> for ClientState {
    fn event(
        state: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let xdg_surface::Event::Configure { serial } = event else {
            return;
        };
        match state.windows.get_mut(*index) {
            Some(w) => {
                w.serial = Some(serial);
                let configure = w.pending.clone();
                w.configures.push(configure);
            }
            None => state.popup_serial = Some(serial),
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, usize> for ClientState {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let w = &mut state.windows[*index];
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                w.pending.size = (width, height);
                w.pending.states = states
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter_map(|c| xdg_toplevel::State::try_from(u32::from_ne_bytes(*c)).ok())
                    .collect();
            }
            xdg_toplevel::Event::ConfigureBounds { width, height } => {
                w.pending.bounds = Some((width, height))
            }
            xdg_toplevel::Event::Close => {
                w.closed = true;
                w.closes += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, usize> for ClientState {
    fn event(
        state: &mut Self,
        _: &zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure {
            mode: WEnum::Value(mode),
        } = event
        {
            state.windows[*index].pending.decoration = Some(mode);
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::Proxy;
        match event {
            wl_keyboard::Event::Enter { surface, keys, .. } => {
                state.keyboard_focus = Some(surface.id().protocol_id());
                let keys = keys.as_chunks::<4>().0.iter();
                state.enter_keys = keys.map(|k| u32::from_ne_bytes(*k)).collect();
            }
            wl_keyboard::Event::Modifiers { mods_depressed, .. } => state.modifiers = mods_depressed,
            wl_keyboard::Event::Leave { .. } => state.keyboard_focus = None,
            wl_keyboard::Event::Key { key, state: s, .. } => state
                .keys
                .push((key, s == WEnum::Value(wl_keyboard::KeyState::Pressed))),
            wl_keyboard::Event::Keymap { fd, size, .. } => {
                state.keymaps += 1;
                state.keymap = Some((fd, size));
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::Proxy;
        match event {
            wl_pointer::Event::Enter { surface, serial, .. } => {
                state.pointer_focus = Some(surface.id().protocol_id());
                state.pointer_serial = serial;
            }
            wl_pointer::Event::Leave { .. } => state.pointer_focus = None,
            wl_pointer::Event::Button {
                serial,
                button,
                state: s,
                ..
            } => {
                state.pointer_serial = serial;
                let pressed = s == WEnum::Value(wl_pointer::ButtonState::Pressed);
                state.buttons.push((button, pressed));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(ClientState: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(ClientState: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(ClientState: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(ClientState: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(ClientState: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(ClientState: ignore wl_output::WlOutput);
wayland_client::delegate_noop!(ClientState: ignore xdg_positioner::XdgPositioner);
wayland_client::delegate_noop!(ClientState: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);
wayland_client::delegate_noop!(ClientState: ignore xdg_activation_v1::XdgActivationV1);
wayland_client::delegate_noop!(ClientState: ignore wp_cursor_shape_manager_v1::WpCursorShapeManagerV1);
wayland_client::delegate_noop!(ClientState: ignore wp_cursor_shape_device_v1::WpCursorShapeDeviceV1);

impl Dispatch<xdg_popup::XdgPopup, ()> for ClientState {
    fn event(
        state: &mut Self,
        popup: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::Proxy;
        match event {
            xdg_popup::Event::PopupDone => state.popups_done.push(popup.id().protocol_id()),
            xdg_popup::Event::Configure { x, y, width, height } => {
                state.popup_geometry = Some((x, y, width, height))
            }
            xdg_popup::Event::Repositioned { token } => state.repositioned.push(token),
            _ => {}
        }
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, usize> for ClientState {
    fn event(
        state: &mut Self,
        _: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let l = &mut state.layers[*index];
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                l.serial = Some(serial);
                l.size = (width, height);
            }
            zwlr_layer_surface_v1::Event::Closed => l.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<xdg_activation_token_v1::XdgActivationTokenV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &xdg_activation_token_v1::XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            state.tokens.push(token);
        }
    }
}
wayland_client::delegate_noop!(ClientState: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
