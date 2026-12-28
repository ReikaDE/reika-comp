// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The session lock (`ext-session-lock-v1`), enforced here: the lock
//! program only draws the prompt and checks the password.
//!
//! - **From the lock request on,** outputs show only the lock program's
//!   surfaces and the cursor, and only those surfaces get input
//!   (`Reika::hit` and `Reika::set_keyboard_focus` check the lock first).
//!   Windows may change behind the lock, but not what is shown or focused.
//! - **`locked` is sent** when every output has shown a frame drawn since
//!   the request. That never waits for the lock program. An output that
//!   shows none within a second is turned off.
//! - **Only the lock program unlocks.** If it dies, the session stays
//!   locked, with a red edge around each output, and the locker from the
//!   settings is started again. Another program may then take over, but
//!   not while the first is alive.

use std::time::{Duration, Instant};

use smithay::{
    backend::{
        input::{InputTime, KeyState, Keycode},
        renderer::element::Id,
    },
    input::pointer::CursorImageStatus,
    output::Output,
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1,
        wayland_server::{
            Resource,
            protocol::{wl_output::WlOutput, wl_surface::WlSurface},
        },
    },
    utils::{Logical, Point, SERIAL_COUNTER, Size},
    wayland::{
        selection::{data_device::set_data_device_focus, primary_selection::set_primary_focus},
        session_lock::{LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker},
    },
};

use crate::{
    focus::KeyboardFocus,
    pointer::Gesture,
    privilege::{self, Group},
    state::Reika,
};

/// How long an output may take to show a locked frame.
const OVERDUE: Duration = Duration::from_secs(1);

/// A dead locker is started again at most this often in `RESTART_PERIOD`,
/// and not before the last one had time to take the lock.
const RESTARTS: usize = 3;
const RESTART_PERIOD: Duration = Duration::from_secs(60);
const RESTART_DELAY: Duration = Duration::from_secs(2);

/// The highest key code there is (`KEY_MAX`, as an xkb key code).
const LAST_KEY: u32 = 0x2ff + 8;

#[derive(Debug)]
pub struct LockState {
    protocol: SessionLockManagerState,
    session: Option<Session>,
    generation: u64,
    /// When the locker was started again.
    restarts: Vec<Instant>,
    /// The red edge's elements: top, bottom, left, right.
    pub edge: [Id; 4],
}

/// The session while it is locked.
#[derive(Debug)]
struct Session {
    /// Tells frames drawn under this lock from any other frame.
    generation: u64,
    owner: Owner,
    surfaces: Vec<(Output, LockSurface)>,
    /// Outputs that cannot be showing a frame from before the lock.
    confirmed: Vec<Output>,
}

#[derive(Debug)]
enum Owner {
    /// Asked for the lock, and has not been told `locked`.
    Asking(SessionLocker),
    /// Told `locked`: it may unlock.
    Locked(ExtSessionLockV1),
    /// Died without unlocking.
    Gone,
}

impl Owner {
    fn lock(&self) -> Option<&ExtSessionLockV1> {
        match self {
            Owner::Asking(locker) => Some(locker.ext_session_lock()),
            Owner::Locked(lock) => Some(lock),
            Owner::Gone => None,
        }
    }

    fn alive(&self) -> bool {
        self.lock().is_some_and(|lock| lock.is_alive())
    }
}

/// Whether a lock surface has contents, and a role to show them in.
fn mapped(surface: &LockSurface) -> bool {
    surface.alive() && surface.with_committed_state(|state| state.is_some())
}

impl LockState {
    pub fn new(dh: &smithay::reexports::wayland_server::DisplayHandle) -> LockState {
        LockState {
            protocol: SessionLockManagerState::new::<Reika, _>(dh, |c| privilege::has(c, Group::Lock)),
            session: None,
            generation: 0,
            restarts: Vec::new(),
            edge: std::array::from_fn(|_| Id::new()),
        }
    }
}

impl Reika {
    /// Whether the session is locked: from the request, not only once the
    /// lock program was told so.
    pub fn is_locked(&self) -> bool {
        self.lock.session.is_some()
    }

    /// Locked, and every output shows it, or the lock program died (which
    /// leaves it locked): what the session's `Request::Lock` waits for.
    pub fn lock_confirmed(&self) -> bool {
        let session = self.lock.session.as_ref();
        session.is_some_and(|s| !matches!(s.owner, Owner::Asking(_)))
    }

    /// Locked, and the lock program has died.
    pub fn lock_abandoned(&self) -> bool {
        matches!(&self.lock.session, Some(s) if matches!(s.owner, Owner::Gone))
    }

    /// What frames drawn now show, for `lock_frame_shown`: a lock, or not.
    pub fn lock_generation(&self) -> Option<u64> {
        self.lock.session.as_ref().map(|s| s.generation)
    }

    /// An output now shows a frame that was drawn while `lock_generation`
    /// was `drawn`.
    pub fn lock_frame_shown(&mut self, output: &Output, drawn: Option<u64>) {
        if let Some(session) = &mut self.lock.session
            && drawn == Some(session.generation)
            && !session.confirmed.contains(output)
        {
            session.confirmed.push(output.clone());
        }
    }

    /// The lock surface to show on an output.
    pub fn lock_surface(&self, output: &Output) -> Option<&WlSurface> {
        let session = self.lock.session.as_ref()?;
        let on_output = |(o, s): &&(Output, LockSurface)| o == output && mapped(s);
        session
            .surfaces
            .iter()
            .find(on_output)
            .map(|(_, s)| s.wl_surface())
    }

    /// The output a lock surface was made for, mapped or not.
    pub fn lock_surface_output(&self, surface: &WlSurface) -> Option<Output> {
        let session = self.lock.session.as_ref()?;
        session
            .surfaces
            .iter()
            .find(|(_, s)| s.wl_surface() == surface)
            .map(|(o, _)| o.clone())
    }

    /// The lock surface that gets the keyboard: the one under the pointer,
    /// else the one that has it, else any.
    pub fn lock_focus(&self) -> Option<WlSurface> {
        let pointer = self.seat.get_pointer().expect("pointer").current_location();
        let under = self.space.output_under(pointer).next();
        if let Some(surface) = under.and_then(|o| self.lock_surface(o)) {
            return Some(surface.clone());
        }
        let surfaces: Vec<&WlSurface> = self
            .space
            .outputs()
            .filter_map(|o| self.lock_surface(o))
            .collect();
        let focused = surfaces.iter().find(|s| self.keyboard_on(s));
        focused.or(surfaces.first()).map(|s| (*s).clone())
    }

    /// Runs after every round: notices that the lock program died, tells it
    /// `locked`, and keeps its surfaces' sizes and the focus right.
    pub fn refresh_lock(&mut self) {
        let Some(session) = &mut self.lock.session else {
            return;
        };
        if !session.owner.alive() && !matches!(session.owner, Owner::Gone) {
            tracing::warn!("the lock program died; the session stays locked");
            session.owner = Owner::Gone;
            session.surfaces.clear();
            self.cursor_status = CursorImageStatus::default_named();
            self.needs_redraw = true;
        }
        session.surfaces.retain(|(_, s)| s.alive());

        let confirmed = !self.backend.is_shown() || {
            let mut outputs = self.space.outputs();
            outputs.all(|o| {
                let dark = self.power.is_off(o) || self.backend.is_held(o);
                dark || session.confirmed.contains(o)
            })
        };
        if confirmed && matches!(session.owner, Owner::Asking(_)) {
            let Owner::Asking(locker) = std::mem::replace(&mut session.owner, Owner::Gone) else {
                unreachable!()
            };
            session.owner = Owner::Locked(locker.ext_session_lock().clone());
            locker.lock();
            tracing::info!("session locked");
        }

        for (output, surface) in &session.surfaces {
            if let Some(geo) = self.space.output_geometry(output) {
                configure(surface, geo.size);
            }
        }

        if self.keyboard_focus() != self.lock_focus().map(KeyboardFocus::Surface) {
            self.set_keyboard_focus(None);
        }
        // A surface may have come or gone under a still pointer.
        let pointer = self.seat.get_pointer().expect("pointer");
        let location = pointer.current_location();
        let under = self.pointer_target(location).0.map(|(s, _)| s);
        if !pointer.is_grabbed() && under != pointer.current_focus() {
            self.pointer_motion_to(location, InputTime::now());
        }
        if self.lock_abandoned() {
            self.restart_locker();
        }
    }

    /// Starts the locker from the settings.
    pub fn start_locker(&self) {
        match self.locker() {
            "" => tracing::warn!("no [session] locker in the settings; not locking"),
            locker => self.spawn(locker),
        }
    }

    fn locker(&self) -> &str {
        let locker = self.options.locker.as_ref();
        locker.unwrap_or(&self.settings.session.locker).trim()
    }

    fn restart_locker(&mut self) {
        let restarts = &mut self.lock.restarts;
        restarts.retain(|at| at.elapsed() < RESTART_PERIOD);
        let too_soon = restarts.last().is_some_and(|at| at.elapsed() < RESTART_DELAY);
        if too_soon || restarts.len() >= RESTARTS || self.locker().is_empty() {
            return;
        }
        self.lock.restarts.push(Instant::now());
        tracing::info!("starting the locker again");
        self.start_locker();
    }

    /// Locks: from here on nothing else is drawn or gets input.
    fn begin_lock(&mut self, locker: SessionLocker) {
        tracing::info!("locking the session");
        // Unlocking goes back to the window focused now (the window
        // switcher may be passing it).
        if let Some(window) = self.focused_window() {
            self.focus_order.retain(|w| w != &window);
            self.focus_order.insert(0, window);
        }
        self.end_interactions();

        self.lock.generation += 1;
        let generation = self.lock.generation;
        self.lock.session = Some(Session {
            generation,
            owner: Owner::Asking(locker),
            surfaces: Vec::new(),
            confirmed: Vec::new(),
        });
        self.cursor_status = CursorImageStatus::default_named();
        self.set_keyboard_focus(None);
        self.release_keys();
        let pointer = self.seat.get_pointer().expect("pointer");
        self.pointer_motion_to(pointer.current_location(), InputTime::now());
        self.redraw_everything();

        let overdue = move |_, _: &mut (), state: &mut Reika| state.lock_overdue(generation);
        if let Err(e) = self
            .loop_handle
            .insert_source(Timer::from_duration(OVERDUE), overdue)
        {
            tracing::error!("session lock: no timer for outputs that do not respond: {e}");
        }
    }

    /// Ends moves, resizes, drags, menus, gestures, touches, the window
    /// switcher, the snap menu, and input method grabs. (Pointer constraints end when the
    /// pointer leaves their surface.)
    fn end_interactions(&mut self) {
        let time = InputTime::now();
        let pointer = self.seat.get_pointer().expect("pointer");
        let keyboard = self.seat.get_keyboard().expect("keyboard");
        self.drop_switch();
        self.close_snap_menu();
        self.snap_rest = None;
        self.meta_tap = false;
        // Nothing is clicked by a button or finger that is let go later.
        self.frame_pressed = None;
        self.last_title_press = None;
        self.slide = None;
        match &self.gesture {
            Some(Gesture::Swipe | Gesture::Desktops(_)) => self.swipe_end(true, time),
            Some(Gesture::Pinch) => self.pinch_end(true, time),
            Some(Gesture::Hold) => self.hold_end(true, time),
            None => {}
        }
        if pointer.is_grabbed() {
            pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
        }
        keyboard.unset_grab(self);
        self.touch_cancel();
        if let Some(touch) = self.seat.get_touch() {
            touch.unset_grab(self);
        }
        self.pointer_before_touch = None;
        self.dnd_icon = None;
        self.dnd_touch = None;
        self.grab_cursor = None;
        for window in self.all_windows() {
            crate::shell::dismiss_popups(&window);
        }
        self.dismiss_popups_on_focus(None);
    }

    /// Makes the lock surface start with no keys pressed, while nothing has
    /// the keyboard. Keys that are down are not sent when they are released.
    fn release_keys(&mut self) {
        let keyboard = self.seat.get_keyboard().expect("keyboard");
        // A key a virtual keyboard holds (Shift, say) would change the password.
        for (source, _) in std::mem::take(&mut self.virtual_keys) {
            keyboard.release_source(self, source);
        }
        for code in keyboard.pressed_keys() {
            if !self.suppressed_keys.contains(&code) {
                self.suppressed_keys.push(code);
            }
        }
        // The next focus is told of every key sent before that was not
        // released. That list cannot be read, and an input method may have
        // passed on keys that are not down any more: so all of them.
        for code in 8..=LAST_KEY {
            let serial = SERIAL_COUNTER.next_serial();
            let (code, time) = (Keycode::new(code), InputTime::now());
            keyboard.input_forward(self, code, KeyState::Released, serial, time, false);
        }
    }

    /// Turns off the outputs that still may show a frame from before the lock.
    fn lock_overdue(&mut self, generation: u64) -> TimeoutAction {
        let Some(session) = &mut self.lock.session else {
            return TimeoutAction::Drop;
        };
        if session.generation != generation {
            return TimeoutAction::Drop;
        }
        let late: Vec<Output> = self
            .space
            .outputs()
            .filter(|o| {
                let dark = self.power.is_off(o) || self.backend.is_held(o);
                !dark && !session.confirmed.contains(o)
            })
            .cloned()
            .collect();
        if late.is_empty() {
            return TimeoutAction::Drop;
        }
        // On another virtual terminal nothing of the session is shown.
        if self.backend.is_shown() {
            for output in late {
                let off = self.backend.turn_off(&output);
                tracing::warn!(output = output.name(), off, "no locked frame in time; turned off");
                if off {
                    session.confirmed.push(output);
                }
            }
            self.needs_redraw = true;
        }
        TimeoutAction::ToDuration(OVERDUE)
    }

    fn redraw_everything(&mut self) {
        for output in self.outputs() {
            self.backend.redraw_whole(&output);
        }
        self.needs_redraw = true;
    }

    /// The lock surface under a point, with its origin.
    pub fn lock_surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        use smithay::desktop::{WindowSurfaceType, utils::under_from_surface_tree};
        let output = self.space.output_under(pos).next()?;
        let origin = self.space.output_geometry(output)?.loc;
        let surface = self.lock_surface(output)?;
        let local = pos - origin.to_f64();
        under_from_surface_tree(surface, local, (0, 0), WindowSurfaceType::ALL)
            .map(|(surface, loc)| (surface, (loc + origin).to_f64()))
    }

    /// Programs have no clipboard while the session is locked, and neither
    /// has the lock program.
    pub fn clear_clipboard_focus(&self) {
        set_data_device_focus(&self.display_handle, &self.seat, None);
        set_primary_focus(&self.display_handle, &self.seat, None);
    }
}

/// Asks for a size, if it is not the one asked for last.
fn configure(surface: &LockSurface, size: Size<i32, Logical>) {
    let size = Size::from((size.w.max(0) as u32, size.h.max(0) as u32));
    surface.with_pending_state(|state| state.size = Some(size));
    surface.send_configure();
}

impl SessionLockHandler for Reika {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.lock.protocol
    }

    /// Dropping the locker refuses the lock.
    fn lock(&mut self, locker: SessionLocker) {
        match &mut self.lock.session {
            Some(session) if session.owner.alive() => {
                tracing::info!("already locked; refused another lock program");
            }
            Some(session) => {
                tracing::info!("another lock program takes over");
                session.owner = Owner::Asking(locker);
                session.surfaces.clear();
                self.needs_redraw = true;
            }
            None => self.begin_lock(locker),
        }
    }

    /// Smithay has checked that this is the lock that was told `locked`.
    fn unlock(&mut self) {
        tracing::info!("session unlocked");
        self.lock.session = None;
        self.cursor_status = CursorImageStatus::default_named();
        self.refocus();
        let pointer = self.seat.get_pointer().expect("pointer");
        self.pointer_motion_to(pointer.current_location(), InputTime::now());
        self.check_pointer_constraint = true;
        self.redraw_everything();
    }

    /// A lock program that gives up before `locked` does not unlock: only
    /// `unlock` does. `refresh_lock` sees that its lock is gone, and starts
    /// the locker again.
    fn lock_destroyed(&mut self, _lock: &ExtSessionLockV1) {}

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        let Some(session) = &mut self.lock.session else {
            return;
        };
        // Surfaces of a refused lock program are never shown.
        if session.owner.lock() != Some(surface.ext_session_lock()) {
            return;
        }
        let Some(output) = Output::from_resource(&output) else {
            return;
        };
        if let Some(geo) = self.space.output_geometry(&output) {
            surface.with_pending_state(|state| {
                state.size = Some((geo.size.w.max(0) as u32, geo.size.h.max(0) as u32).into());
            });
        }
        output.enter(surface.wl_surface());
        Self::send_output_scale(&output, surface.wl_surface());
        session.surfaces.push((output, surface));
    }
}
