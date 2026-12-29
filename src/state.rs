// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{ffi::OsString, time::Instant};

use smithay::utils::IsAlive;

use smithay::{
    desktop::{PopupManager, Space},
    input::{Seat, SeatState, pointer::CursorImageStatus},
    output::Output,
    reexports::{
        calloop::{Interest, LoopHandle, LoopSignal, Mode, PostAction, generic::Generic},
        wayland_server::{
            Display, DisplayHandle,
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
        },
    },
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        dmabuf::DmabufState,
        output::OutputManagerState,
        selection::{
            data_device::DataDeviceState, ext_data_control::DataControlState,
            primary_selection::PrimarySelectionState,
        },
        shell::{
            kde::decoration::KdeDecorationState,
            xdg::{XdgShellState, decoration::XdgDecorationState},
        },
        shm::ShmState,
        socket::ListeningSocketSource,
    },
};

use crate::{
    backend::Backend,
    limits,
    listener::Listener,
    privilege::{self, Group, Trust},
    shell::{FramePart, ReikaWindow},
    theme::Theme,
};

pub struct Reika {
    pub display_handle: DisplayHandle,
    pub loop_handle: LoopHandle<'static, Reika>,
    pub loop_signal: LoopSignal,
    pub start_time: Instant,
    pub socket_name: Option<OsString>,
    pub theme: Theme,
    pub backend: Backend,

    // Settings.
    pub settings: crate::config::Settings,
    pub bindings: crate::config::Bindings,
    /// The settings files, lowest layer first.
    pub config_layers: reika_config::Layers,
    /// The last error loading the settings, so it is logged once.
    pub settings_error: Option<String>,
    /// Command-line options; they override the settings.
    pub options: Options,
    /// Keys whose press went to a binding; their release is not forwarded either.
    pub suppressed_keys: Vec<smithay::backend::input::Keycode>,
    /// Meta is down with nothing else pressed since (a tap so far).
    pub meta_tap: bool,

    // Window management.
    pub space: Space<ReikaWindow>,
    /// The outputs when `outputs_changed` last ran.
    pub layout: crate::shell::Layout,
    pub popups: PopupManager,
    /// Toplevels that have not committed a buffer yet; mapped on their first buffer.
    pub unmapped: Vec<ReikaWindow>,
    pub minimized: Vec<ReikaWindow>,
    /// Virtual desktops, and the one shown.
    pub desks: Vec<crate::shell::Desk>,
    pub current_desk: usize,
    pub next_desk_id: u32,
    pub workspaces: crate::wayland::workspace::WorkspaceState,
    pub window_lists: crate::wayland::window_list::WindowListState,
    pub shell: crate::wayland::shell::ShellState,
    pub previews: crate::wayland::preview::PreviewState,
    pub lock: crate::lock::LockState,
    pub session: crate::session::SessionLink,
    pub idle: crate::idle::IdleState,
    pub power: crate::power::PowerState,
    pub capture: crate::capture::CaptureState,
    pub presentation: crate::presentation::PresentationState,
    pub displays: crate::displays::Displays,
    pub output_management: crate::wayland::output_management::OutputManagementState,
    pub display_extras: crate::wayland::display_extras::DisplayExtrasState,
    /// A desktop switch being animated.
    pub slide: Option<crate::shell::Slide>,
    /// The window being moved by the pointer, and where letting go would snap it.
    pub moving: Option<ReikaWindow>,
    pub snap_preview: Option<(Output, crate::shell::Zone)>,
    pub preview_cache: std::cell::RefCell<crate::decoration::PreviewCache>,
    /// Most recently used first; mapped and minimized windows.
    pub focus_order: Vec<ReikaWindow>,
    /// The window switcher, while Alt is held.
    pub switcher: Option<crate::shell::Switcher>,
    /// Frame part under the pointer, and the one a button press started on.
    pub frame_hover: Option<(ReikaWindow, FramePart)>,
    pub frame_pressed: Option<(ReikaWindow, FramePart)>,
    /// The maximize button the pointer rests on, and the menu of snap
    /// layouts that this opens.
    pub snap_rest: Option<crate::shell::Rest>,
    pub snap_menu: Option<crate::shell::SnapMenu>,
    pub night_light: crate::night_light::NightLight,
    /// Last press on a title bar, for double clicks.
    pub last_title_press: Option<(
        ReikaWindow,
        std::time::Instant,
        smithay::utils::Point<f64, smithay::utils::Logical>,
    )>,

    // Seat.
    pub seat: Seat<Reika>,
    pub cursor_status: CursorImageStatus,
    /// Cursor shown during a compositor move or resize.
    pub grab_cursor: Option<smithay::input::pointer::CursorIcon>,
    pub cursors: std::cell::RefCell<crate::cursor::Cursors>,
    pub dnd_icon: Option<WlSurface>,
    /// Windows that programs move with a drag and drop.
    pub toplevel_drags: crate::wayland::toplevel_drag::ToplevelDrags,
    /// The touchpad gesture in progress.
    pub gesture: Option<crate::pointer::Gesture>,
    /// The keyboard focus changed: pointer constraints are checked after
    /// the round (the keyboard is locked while it reports the change).
    pub check_pointer_constraint: bool,
    /// Where each finger on the touchscreen is.
    pub touch_points: std::collections::HashMap<
        smithay::backend::input::TouchSlot,
        smithay::utils::Point<f64, smithay::utils::Logical>,
    >,
    /// The finger acting as the left button (on a window frame).
    pub touch_pointer: Option<smithay::backend::input::TouchSlot>,
    /// The cursor is hidden: the touchscreen is in use (until the mouse or
    /// touchpad is), and where the pointer was before a touch moved it.
    pub cursor_hidden: bool,
    pub pointer_before_touch: Option<smithay::utils::Point<f64, smithay::utils::Logical>>,
    /// Touch events went to Smithay since the last frame.
    pub touch_frame_pending: bool,
    /// The finger dragging (drag and drop by touch).
    pub dnd_touch: Option<smithay::backend::input::TouchSlot>,

    // Protocol state.
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_decoration_state: XdgDecorationState,
    pub kde_decoration_state: KdeDecorationState,
    pub shm_state: ShmState,
    pub dmabuf_state: DmabufState,
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Reika>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub data_control_state: DataControlState,
    pub layer_shell_state: smithay::wayland::shell::wlr_layer::WlrLayerShellState,
    pub xwayland_shell_state: smithay::wayland::xwayland_shell::XWaylandShellState,
    pub xwm: Option<smithay::xwayland::X11Wm>,
    /// Counts what X11 programs copied, to tell their selections apart.
    pub x11_selections: u64,
    /// X display number once Xwayland is ready.
    pub xdisplay: Option<u32>,
    /// Publishes `_NET_WORKAREA` to X11 programs (`xwayland::WorkArea`).
    pub x11_work_area: Option<crate::xwayland::WorkArea>,
    pub xdg_activation_state: smithay::wayland::xdg_activation::XdgActivationState,
    pub xdg_foreign_state: smithay::wayland::xdg_foreign::XdgForeignState,
    /// `xdg-toplevel-icon`: icon names reach the shell (`reika_shell_v1`).
    pub toplevel_icons: smithay::wayland::xdg_toplevel_icon::XdgToplevelIconManager,
    pub shortcuts_inhibit_state: smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState,
    /// The input method's candidate popup (drawn above every layer).
    pub im_popup: Option<smithay::wayland::input_method::PopupSurface>,
    /// A virtual keyboard's keymap is on the seat; the next physical key
    /// restores the configured one.
    pub virtual_keymap: bool,
    /// Keys that virtual keyboards hold down.
    pub virtual_keys: Vec<(
        smithay::input::keyboard::KeyboardSource,
        smithay::backend::input::Keycode,
    )>,
    /// Serial of the latest pointer button press, for activation tokens.
    pub last_button_serial: Option<smithay::utils::Serial>,

    /// Set when something on screen changed; the backend renders on the next round.
    pub needs_redraw: bool,
    /// Development screenshot requested for the next frame.
    pub screenshot: Option<std::path::PathBuf>,
}

/// Command-line options and test settings. Values that are set override
/// the settings files.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Settings files; `None` for the standard system and user files.
    pub config: Option<reika_config::Layers>,
    /// Animations on or off, over the settings (tests turn them off).
    pub animations: Option<bool>,
    /// Take the system's keyboard (systemd-localed) when the settings name
    /// none (off in tests, which must not depend on the machine).
    pub system_keyboard: bool,
    /// Every client outside a sandbox has every privilege (development;
    /// not a setting, so it cannot stay on by accident).
    pub privilege_all: bool,
    /// Where display layouts are saved; `None`: nowhere (nested, tests).
    pub displays: Option<std::path::PathBuf>,
    /// How long outputs are held after waking, not the default (tests).
    pub settle: Option<std::time::Duration>,
    /// The command that locks the session, over the settings (tests).
    pub locker: Option<String>,
    /// Socket name; `None` picks the first free `wayland-N`. Tests pass `Some("")` for no socket.
    pub socket: Option<String>,
    pub theme: Option<String>,
    /// Cursor theme and size (default: `XCURSOR_THEME`, `XCURSOR_SIZE`, then `default` and 24).
    pub cursor_theme: Option<String>,
    pub cursor_size: Option<u32>,
    /// The only directory searched for cursor themes (tests).
    pub cursor_path: Option<std::path::PathBuf>,
    /// Directory to load the theme from instead of the search path (tests).
    pub theme_dir: Option<std::path::PathBuf>,
    pub xkb_layout: String,
    pub xkb_model: String,
}

impl Reika {
    pub fn new(
        display: Display<Reika>,
        loop_handle: LoopHandle<'static, Reika>,
        loop_signal: LoopSignal,
        options: &Options,
    ) -> Reika {
        let dh = display.handle();

        let compositor_state = CompositorState::new::<Self>(&dh);
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&dh);
        let kde_decoration_state = KdeDecorationState::new::<Self>(
            &dh,
            smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager::Mode::Server,
        );
        let shm_state = ShmState::new::<Self>(&dh, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&dh);
        // For the clipboard's history; not for what is only selected.
        let data_control_state =
            DataControlState::new::<Self, _>(&dh, None, |c| privilege::has(c, Group::Clipboard));
        smithay::wayland::viewporter::ViewporterState::new::<Self>(&dh);
        smithay::wayland::fractional_scale::FractionalScaleManagerState::new::<Self>(&dh);
        smithay::wayland::cursor_shape::CursorShapeManagerState::new::<Self>(&dh);

        let layer_shell_state = smithay::wayland::shell::wlr_layer::WlrLayerShellState::new_with_filter::<
            Self,
            _,
        >(&dh, privilege::unsandboxed);
        smithay::wayland::security_context::SecurityContextState::new::<Self, _>(&dh, privilege::unsandboxed);
        let dh_for_xwayland = dh.clone();
        let xdg_activation_state = smithay::wayland::xdg_activation::XdgActivationState::new::<Self>(&dh);
        // Also for sandboxed programs: a window of another program can only
        // be named by its handle, which cannot be guessed.
        let xdg_foreign_state = smithay::wayland::xdg_foreign::XdgForeignState::new::<Self>(&dh);
        let toplevel_icons = smithay::wayland::xdg_toplevel_icon::XdgToplevelIconManager::new::<Self>(&dh);
        crate::wayland::tearing::init(&dh);
        crate::wayland::toplevel_drag::init(&dh);
        smithay::wayland::text_input::TextInputManagerState::new::<Self>(&dh);
        smithay::wayland::input_method::InputMethodManagerState::new::<Self, _>(&dh, privilege::unsandboxed);
        smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState::new::<Self, _>(
            &dh,
            privilege::unsandboxed,
        );
        smithay::wayland::relative_pointer::RelativePointerManagerState::new::<Self>(&dh);
        smithay::wayland::pointer_constraints::PointerConstraintsState::new::<Self>(&dh);
        smithay::wayland::pointer_gestures::PointerGesturesState::new::<Self>(&dh);
        let shortcuts_inhibit_state =
            smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState::new::<Self>(&dh);

        let mut seat_state = SeatState::new();
        let seat = seat_state.new_wl_seat(&dh, "seat0");
        let config_layers = options
            .config
            .clone()
            .unwrap_or_else(|| reika_config::Layers::standard("comp", "config.toml"));
        let settings = crate::config::Settings::load_logged(&config_layers).unwrap_or_else(|e| {
            tracing::error!("settings: {e}; using the built-in defaults");
            crate::config::Settings::builtin()
        });
        let bindings = crate::config::Bindings::parse(&settings.bindings);
        let theme_id = options
            .theme
            .clone()
            .unwrap_or_else(|| settings.appearance.theme.clone());
        let theme = Theme::load(&theme_id, options.theme_dir.as_deref());

        let socket_name = match options.socket.as_deref() {
            Some("") => None,
            Some(name) => Some(Self::listen(
                ListeningSocketSource::with_name(name).expect("Wayland socket"),
                &loop_handle,
            )),
            None => Some(Self::listen(
                ListeningSocketSource::new_auto().expect("Wayland socket"),
                &loop_handle,
            )),
        };

        // Client requests are dispatched as they arrive; replies are flushed
        // once per event-loop round (`Reika::after_round`).
        loop_handle
            .insert_source(
                Generic::new(display, Interest::READ, Mode::Level),
                |_, display, state| {
                    // Safety: the display is not dropped while the source exists.
                    unsafe {
                        display
                            .get_mut()
                            .dispatch_clients(state)
                            .expect("dispatching clients")
                    };
                    Ok(PostAction::Continue)
                },
            )
            .expect("display source");

        let idle = crate::idle::IdleState::new(&dh, loop_handle.clone());
        let mut state = Reika {
            display_handle: dh,
            loop_handle,
            loop_signal,
            start_time: Instant::now(),
            socket_name,
            theme,
            backend: Backend::None,
            settings,
            bindings,
            config_layers,
            settings_error: None,
            options: options.clone(),
            suppressed_keys: Vec::new(),
            meta_tap: false,
            space: Space::default(),
            layout: Vec::new(),
            popups: PopupManager::default(),
            unmapped: Vec::new(),
            minimized: Vec::new(),
            desks: Vec::new(),
            current_desk: 0,
            next_desk_id: 0,
            workspaces: crate::wayland::workspace::WorkspaceState::new(&dh_for_xwayland),
            window_lists: crate::wayland::window_list::WindowListState::new(&dh_for_xwayland),
            shell: crate::wayland::shell::ShellState::new(&dh_for_xwayland),
            previews: crate::wayland::preview::PreviewState::new(&dh_for_xwayland),
            lock: crate::lock::LockState::new(&dh_for_xwayland),
            session: Default::default(),
            idle,
            power: crate::power::PowerState::new(&dh_for_xwayland),
            capture: crate::capture::CaptureState::new(&dh_for_xwayland),
            presentation: crate::presentation::PresentationState::new(&dh_for_xwayland),
            displays: crate::displays::Displays::load(options.displays.clone()),
            output_management: crate::wayland::output_management::OutputManagementState::new(
                &dh_for_xwayland,
            ),
            display_extras: crate::wayland::display_extras::DisplayExtrasState::new(&dh_for_xwayland),
            slide: None,
            moving: None,
            snap_preview: None,
            preview_cache: Default::default(),
            focus_order: Vec::new(),
            switcher: None,
            frame_hover: None,
            frame_pressed: None,
            snap_rest: None,
            snap_menu: None,
            night_light: Default::default(),
            last_title_press: None,
            seat,
            cursor_status: CursorImageStatus::default_named(),
            grab_cursor: None,
            cursors: std::cell::RefCell::new(crate::cursor::Cursors::new(None, None, None)),
            dnd_icon: None,
            toplevel_drags: Default::default(),
            gesture: None,
            check_pointer_constraint: false,
            touch_points: Default::default(),
            touch_pointer: None,
            dnd_touch: None,
            cursor_hidden: false,
            pointer_before_touch: None,
            touch_frame_pending: false,
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            kde_decoration_state,
            shm_state,
            dmabuf_state: DmabufState::new(),
            output_manager_state,
            seat_state,
            data_device_state,
            primary_selection_state,
            data_control_state,
            layer_shell_state,
            xwayland_shell_state: smithay::wayland::xwayland_shell::XWaylandShellState::new::<Self>(
                &dh_for_xwayland,
            ),
            xwm: None,
            x11_selections: 0,
            xdisplay: None,
            x11_work_area: None,
            xdg_activation_state,
            xdg_foreign_state,
            toplevel_icons,
            shortcuts_inhibit_state,
            last_button_serial: None,
            im_popup: None,
            virtual_keymap: false,
            virtual_keys: Vec::new(),
            needs_redraw: true,
            screenshot: None,
        };

        // Values from the settings, with command-line options over them.
        let (theme, size) = state.cursor_setting();
        *state.cursors.get_mut() = crate::cursor::Cursors::new(theme, size, options.cursor_path.clone());
        let keyboard = state.keyboard_setting();
        state
            .seat
            .add_keyboard(keyboard.xkb(), keyboard.repeat_delay, keyboard.repeat_rate)
            .or_else(|e| {
                tracing::error!(?keyboard, "settings: keyboard layout: {e:?}; using xkb's default");
                state
                    .seat
                    .add_keyboard(Default::default(), keyboard.repeat_delay, keyboard.repeat_rate)
            })
            .expect("keyboard");
        state.seat.add_pointer();
        let desktops = state.settings.desktops.clone();
        state.set_desktops(desktops.count, &desktops.names);
        state.watch_settings();
        state.update_night_light();
        state
    }

    fn listen(socket: ListeningSocketSource, loop_handle: &LoopHandle<'static, Reika>) -> OsString {
        let name = socket.socket_name().to_os_string();
        loop_handle
            .insert_source(
                Listener::new(socket, "Wayland socket", |_| true),
                |stream, _, state| {
                    state.accept_client(stream);
                },
            )
            .expect("socket source");
        name
    }

    /// Runs after every event-loop round, in every backend: cleans up and
    /// flushes queued messages to clients. (The previous attempt flushed only
    /// on redraw, so on the console clients never appeared.)
    pub fn after_round(&mut self) {
        self.space.refresh();
        self.popups.cleanup();
        // Layer surfaces that died without a destroy request leave the map
        // (and give back their exclusive zone).
        for output in self.outputs() {
            let before = smithay::desktop::layer_map_for_output(&output).non_exclusive_zone();
            smithay::desktop::layer_map_for_output(&output).cleanup();
            if smithay::desktop::layer_map_for_output(&output).non_exclusive_zone() != before {
                self.usable_area_changed(&output);
            }
        }
        self.unmapped.retain(|w| w.alive());
        self.minimized.retain(|w| w.alive());
        for desk in &mut self.desks {
            desk.hidden.retain(|(w, _)| w.alive());
        }
        self.refresh_dialogs();
        self.refresh_power();
        self.refresh_lock();
        self.refresh_session();
        self.refresh_idle();
        self.refresh_output_management();
        self.refresh_workspaces();
        self.refresh_shell();
        self.refresh_screens_buttons();
        self.refresh_window_lists();
        self.refresh_switcher();
        self.refresh_snap_menu();
        self.refresh_previews();
        if self.needs_redraw {
            self.update_surface_scales();
        }
        if self.animating() {
            self.needs_redraw = true;
        }
        self.focus_order.retain(|w| w.alive());
        if std::mem::take(&mut self.check_pointer_constraint) {
            self.update_pointer_constraint();
        }
        self.refresh_captures();
        self.refresh_presentation();
        self.refresh_night_light();
        if self.needs_redraw && self.backend.schedule_redraw(&self.loop_handle) {
            self.needs_redraw = false;
        }
        if let Err(e) = self.display_handle.flush_clients() {
            tracing::warn!("flushing clients: {e}");
        }
    }

    /// Starts a program in the session, connected to this compositor and,
    /// once it is ready, to Xwayland. Programs get the cursor theme and size:
    /// on a console login nothing else sets them (previous attempt: wrong
    /// cursor theme in started programs).
    pub fn spawn(&self, command: &str) {
        if let Err(e) = self.start(&["/bin/sh", "-c", command], command) {
            tracing::warn!(command, "could not start: {e}");
        }
    }

    /// The same for what the user starts: in a session, the program gets a
    /// scope of its own, so that it ends at logout. `reika-session run`
    /// becomes the program, so the allow list still knows it. Not for the
    /// locker: scopes end before the compositor, and the session would be
    /// left locked without it.
    pub fn spawn_program(&self, command: &str) {
        if self.session.has_scopes() {
            let words = ["reika-session", "run", "--", "/bin/sh", "-c", command];
            match self.start(&words, command) {
                Ok(()) => return,
                Err(e) => tracing::warn!("no scope, as reika-session did not start: {e}"),
            }
        }
        self.spawn(command);
    }

    /// `command` is for the log.
    fn start(&self, words: &[&str], command: &str) -> std::io::Result<()> {
        let mut child = std::process::Command::new(words[0]);
        child.args(&words[1..]);
        for (name, value) in self.program_environment() {
            match value {
                Some(value) => child.env(name, value),
                None => child.env_remove(name),
            };
        }
        let mut child = limits::restore_in(&mut child).spawn()?;
        tracing::info!(command, pid = child.id(), "started");
        std::thread::spawn(move || child.wait());
        Ok(())
    }

    pub fn outputs(&self) -> Vec<Output> {
        self.space.outputs().cloned().collect()
    }
}

/// Per-client data.
#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    pub trust: Trust,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}
