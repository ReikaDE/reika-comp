// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The connection to `reika-session`, which started this compositor.
//!
//! It is one end of a socket pair that only this process has, so no
//! Wayland client can log out or cancel that. The compositor says when it
//! is ready and what programs get (`Reika::program_environment`), and asks
//! the windows to close when the user logs out:
//!
//! - **Each window is asked once,** hidden ones too. One that opens after
//!   that is probably a program's question: it is waited for, and not asked.
//! - **Nothing is closed by force.** X11 windows that cannot be asked stay
//!   open (Smithay's `X11Surface::close` would destroy them).
//! - **Nothing takes the keyboard from a question,** except its own program
//!   and what the user does. Bindings start no programs, except those that
//!   work while locked.
//!
//! Without the connection, or when it closes, the compositor goes on as
//! before. Bad messages are reported, and never end it.

pub mod wire;

use std::{
    collections::VecDeque,
    ffi::OsString,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::ffi::OsStringExt,
    },
    time::{Duration, Instant},
};

use smithay::{
    reexports::{
        calloop::{
            Interest, LoopHandle, Mode, PostAction,
            generic::Generic,
            timer::{TimeoutAction, Timer},
        },
        wayland_server::Resource,
    },
    utils::IsAlive,
};

use crate::{limits, shell::ReikaWindow, state::Reika};
use wire::{Event, Request};

/// Names the descriptor of the connection.
pub const VARIABLE: &str = "REIKA_SESSION_FD";

/// After the last window closed, how long another one may take to open: a
/// program may close its window and then ask something.
const SETTLE: Duration = Duration::from_millis(300);

/// Windows that are named, and how much of each name.
const NAMES: usize = 20;
const NAME_LENGTH: usize = 100;

#[derive(Debug, Default)]
pub struct SessionLink {
    socket: Option<OwnedFd>,
    /// Messages that the session had no room for yet.
    queue: VecDeque<Event>,
    asking: Option<Asking>,
    /// A session started this compositor. Stays if the connection closes.
    started_by_session: bool,
    /// The last `Request::Lock` that waits for its answer.
    lock_asked: Option<u32>,
    /// The first report went out: later ones only update the cursor.
    reported: bool,
}

impl SessionLink {
    /// Whether programs get scopes of their own.
    pub fn has_scopes(&self) -> bool {
        self.started_by_session
    }
}

#[derive(Debug)]
struct Asking {
    id: u32,
    /// Every window there was. They were asked; later ones are not.
    asked: Vec<ReikaWindow>,
    /// What the session was told last.
    reported: Option<(bool, Vec<Vec<u8>>)>,
    /// Since when there is no window.
    empty: Option<Instant>,
    gone: bool,
    show: bool,
    shown: bool,
}

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    match result {
        -1 => Err(io::Error::last_os_error()),
        value => Ok(value),
    }
}

fn socket_option(fd: RawFd, option: libc::c_int) -> io::Result<libc::c_int> {
    let mut value: libc::c_int = 0;
    let mut len = size_of::<libc::c_int>() as libc::socklen_t;
    // Safety: `value` and `len` are valid for the call to fill in.
    check(unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            option,
            (&raw mut value).cast(),
            &raw mut len,
        )
    })?;
    Ok(value)
}

/// Takes the connection that this process was started with, if any. The
/// variable is removed, and the descriptor is closed in other programs.
///
/// # Safety
///
/// Nothing else may run in this process yet: this changes its environment,
/// and takes over the descriptor.
pub unsafe fn inherit() -> Option<Result<OwnedFd, String>> {
    let value = std::env::var_os(VARIABLE)?;
    // Safety: nothing else runs, says the caller.
    unsafe { std::env::remove_var(VARIABLE) };
    let fd: Option<RawFd> = value.to_str().and_then(|v| v.parse().ok());
    let Some(fd) = fd.filter(|fd| *fd > 2) else {
        return Some(Err("not a descriptor".into()));
    };
    // A number that is something else here must be left alone.
    let is_ours = socket_option(fd, libc::SO_DOMAIN).and_then(|domain| {
        let kind = socket_option(fd, libc::SO_TYPE)?;
        Ok(domain == libc::AF_UNIX && kind == libc::SOCK_SEQPACKET)
    });
    match is_ours {
        Ok(true) => {}
        Ok(false) => return Some(Err("not the right kind of socket".into())),
        Err(e) => return Some(Err(e.to_string())),
    }
    // Safety: it was inherited for this, and nothing else uses it.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    // Safety: plain flag changes on a descriptor this function owns.
    let set = check(unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) });
    Some(set.map(|_| socket).map_err(|e| e.to_string()))
}

/// What there was to read.
enum Received {
    Message(Vec<u8>),
    TooLong,
    Nothing,
    Closed,
}

fn receive(fd: RawFd) -> io::Result<Received> {
    let mut buffer = vec![0u8; wire::MAX];
    let flags = libc::MSG_DONTWAIT | libc::MSG_TRUNC;
    // Safety: the buffer is valid for its length. With `MSG_TRUNC`, the
    // result is the message's length, which may be more than that.
    let len = unsafe { libc::recv(fd, buffer.as_mut_ptr().cast(), buffer.len(), flags) };
    if len < 0 {
        let error = io::Error::last_os_error();
        return match error.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(Received::Nothing),
            io::ErrorKind::ConnectionReset => Ok(Received::Closed),
            _ => Err(error),
        };
    }
    let len = len as usize;
    if len > buffer.len() {
        return Ok(Received::TooLong);
    }
    if len == 0 {
        // Closed, or an empty message.
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLRDHUP,
            revents: 0,
        };
        // Safety: one valid `pollfd`.
        check(unsafe { libc::poll(&raw mut poll, 1, 0) })?;
        if poll.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR) != 0 {
            return Ok(Received::Closed);
        }
    }
    buffer.truncate(len);
    Ok(Received::Message(buffer))
}

fn send(fd: RawFd, message: &[u8]) -> io::Result<()> {
    let flags = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
    // Safety: the message is valid for its length. Packets are sent whole.
    let sent = unsafe { libc::send(fd, message.as_ptr().cast(), message.len(), flags) };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Listens to the session on its connection.
pub fn init(handle: &LoopHandle<'static, Reika>, state: &mut Reika, socket: OwnedFd) -> io::Result<()> {
    let reader = socket.try_clone()?;
    handle
        .insert_source(
            Generic::new(reader, Interest::READ, Mode::Level),
            |_, reader, state| {
                match receive(reader.as_raw_fd()) {
                    Ok(Received::Nothing) => {}
                    Ok(Received::TooLong) => tracing::warn!("a message from the session is too long"),
                    Ok(Received::Message(message)) => match Request::decode(&message) {
                        Ok(request) => state.session_request(request),
                        Err(e) => tracing::warn!("a bad message from the session: {e}"),
                    },
                    Ok(Received::Closed) => {
                        tracing::warn!("the session closed its connection");
                        state.session_closed();
                        return Ok(PostAction::Remove);
                    }
                    Err(e) => {
                        tracing::warn!("reading from the session: {e}");
                        state.session_closed();
                        return Ok(PostAction::Remove);
                    }
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| io::Error::other(e.to_string()))?;
    state.session.socket = Some(socket);
    state.session.started_by_session = true;
    Ok(())
}

/// Asks those X11 windows to close that can be asked, on a connection and
/// a thread of its own: the compositor never waits for Xwayland.
fn ask_x11(display: u32, windows: Vec<u32>) {
    use x11rb::{
        connection::Connection,
        protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt, EventMask},
    };
    let ask = move || -> Result<(), Box<dyn std::error::Error>> {
        let (conn, _) = x11rb::connect(Some(&format!(":{display}")))?;
        let atom = |name: &[u8]| conn.intern_atom(false, name);
        let (protocols, delete) = (atom(b"WM_PROTOCOLS")?, atom(b"WM_DELETE_WINDOW")?);
        let (protocols, delete) = (protocols.reply()?.atom, delete.reply()?.atom);
        for window in windows {
            let property = conn.get_property(false, window, protocols, AtomEnum::ATOM, 0, 1024)?;
            // It may be gone by now.
            let Ok(property) = property.reply() else { continue };
            if !property.value32().is_some_and(|mut v| v.any(|a| a == delete)) {
                tracing::info!(window, "an X11 window that cannot be asked to close");
                continue;
            }
            let data = [delete, x11rb::CURRENT_TIME, 0, 0, 0];
            let event = ClientMessageEvent::new(32, window, protocols, data);
            conn.send_event(false, window, EventMask::NO_EVENT, event)?;
        }
        conn.flush()?;
        // The messages must arrive before this connection closes.
        conn.get_input_focus()?.reply()?;
        Ok(())
    };
    std::thread::spawn(move || {
        if let Err(e) = ask() {
            tracing::warn!("asking X11 windows to close: {e}");
        }
    });
}

/// Windows of one program. X11 programs share Xwayland's connection.
fn same_program(a: &ReikaWindow, b: &ReikaWindow) -> bool {
    match (a.xdg(), b.xdg()) {
        (Some(a), Some(b)) => a.wl_surface().id().same_client_as(&b.wl_surface().id()),
        (None, None) => !a.app_id().is_empty() && a.app_id() == b.app_id(),
        _ => false,
    }
}

fn name(window: &ReikaWindow) -> Vec<u8> {
    let (title, app_id) = (window.title(), window.app_id());
    let name = if title.trim().is_empty() { app_id } else { title };
    let visible = name.chars().filter(|c| !c.is_control());
    visible.take(NAME_LENGTH).collect::<String>().into_bytes()
}

impl Reika {
    /// What programs get on top of the compositor's own environment, and
    /// what is unset for them. `spawn` and the session both use this, so
    /// that programs and services get the same.
    pub fn program_environment(&self) -> Vec<(&'static str, Option<OsString>)> {
        let cursors = self.cursors.borrow();
        // Without a socket (tests), nothing may reach the session that the
        // compositor was started in: a locker would lock that one. Unset,
        // programs try `wayland-0`.
        let socket = self.socket_name.clone();
        let mut variables = vec![
            ("DISPLAY", self.xdisplay.map(|n| format!(":{n}").into())),
            (
                "WAYLAND_DISPLAY",
                Some(socket.unwrap_or_else(|| "/nonexistent/wayland".into())),
            ),
            ("WAYLAND_SOCKET", None),
            ("XCURSOR_THEME", Some(cursors.theme.clone().into())),
            ("XCURSOR_SIZE", Some(cursors.size.to_string().into())),
            ("XDG_SESSION_TYPE", Some("wayland".into())),
            // X11 programs reach the input method through XIM (fcitx5's
            // server); Wayland ones use text-input-v3, so GTK_IM_MODULE and
            // QT_IM_MODULE are left alone. Qt 6 has no XIM: see below.
            (
                "XMODIFIERS",
                Some(std::env::var_os("XMODIFIERS").unwrap_or_else(|| "@im=fcitx".into())),
            ),
        ];
        // Qt 6's input methods, first usable one first: `text-input-v3` on
        // Wayland, else (XWayland, where Qt 6 has no XIM) fcitx5's own
        // plugin. Nothing when the user chose one.
        let chosen = ["QT_IM_MODULE", "QT_IM_MODULES"];
        if chosen.iter().all(|v| std::env::var_os(v).is_none()) {
            variables.push(("QT_IM_MODULES", Some("wayland;fcitx".into())));
        }
        variables
    }

    /// Tells the session that the compositor is ready, and what programs
    /// get. Called once, when Xwayland is ready or was waited for.
    pub fn report_ready(&mut self) {
        let variables = self.program_environment().into_iter();
        let variables = variables.map(|(name, value)| (name.into(), value.map(OsString::into_vec)));
        let event = Event::Environment(variables.collect());
        self.tell_session(event);
        self.session.reported = true;
    }

    /// Tells the session the cursor's theme and size again after they
    /// changed, for programs that start later. Not before the first report,
    /// which the session waits for, and which has them anyway.
    pub fn report_cursors(&mut self) {
        if !self.session.reported {
            return;
        }
        let variables = self.program_environment().into_iter();
        let variables = variables
            .filter(|(name, _)| name.starts_with("XCURSOR_"))
            .map(|(name, value)| (name.into(), value.map(OsString::into_vec)));
        let event = Event::Environment(variables.collect());
        self.tell_session(event);
    }

    /// Logs out, if a session started this compositor; else just ends.
    pub fn quit(&mut self) {
        if self.session.socket.is_some() {
            tracing::info!("asking the session to log out");
            self.tell_session(Event::Logout);
        } else {
            self.loop_signal.stop();
        }
    }

    /// Whether the windows were asked to close, for logging out.
    pub fn logging_out(&self) -> bool {
        self.session.asking.is_some()
    }

    fn tell_session(&mut self, event: Event) {
        if self.session.socket.is_none() {
            return;
        }
        // Only the latest list counts.
        if matches!(event, Event::Open { .. }) {
            self.session.queue.retain(|e| !matches!(e, Event::Open { .. }));
        }
        // The same request again would add nothing (a held key).
        if event != Event::Logout || !self.session.queue.contains(&event) {
            self.session.queue.push_back(event);
        }
        self.flush_session();
    }

    fn flush_session(&mut self) {
        while let (Some(socket), Some(event)) = (&self.session.socket, self.session.queue.front()) {
            let sent = match event.encode() {
                Ok(message) => send(socket.as_raw_fd(), &message),
                Err(e) => Err(io::Error::other(e)),
            };
            match sent {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                // If it is closed, the event loop notices as well. Values
                // and titles are never logged.
                Err(e) => tracing::warn!("a message to the session was not sent: {e}"),
                Ok(()) => {}
            }
            self.session.queue.pop_front();
        }
    }

    fn session_closed(&mut self) {
        if self.session.asking.is_some() {
            tracing::warn!("the logout ends without a session; going on as before");
        }
        self.session = SessionLink {
            started_by_session: self.session.started_by_session,
            ..SessionLink::default()
        };
    }

    fn session_request(&mut self, request: Request) {
        let current = self.session.asking.as_mut();
        match request {
            Request::CloseWindows { id } => {
                if current.is_none_or(|a| a.id != id) {
                    self.ask_to_close(id);
                }
            }
            Request::Cancel { id } => {
                if current.is_some_and(|a| a.id == id) {
                    tracing::info!("the logout was canceled");
                    self.session.asking = None;
                }
            }
            Request::Show { id } => {
                if let Some(asking) = current.filter(|a| a.id == id) {
                    asking.show = true;
                }
            }
            // The session's idle policy, before sleep and after the screens
            // went off. The answer comes in `refresh_session`.
            Request::Lock { id } => {
                self.session.lock_asked = Some(id);
                if !self.is_locked() {
                    tracing::info!("locking, as the session asked");
                    self.start_locker();
                }
            }
        }
    }

    /// What a logout waits for: every window, also when it is hidden or
    /// waits for an output. Not menus, popups, or layer surfaces.
    fn open_windows(&self) -> Vec<ReikaWindow> {
        let waiting = self.unmapped.iter().filter(|w| w.data().waiting).cloned();
        let all = self.all_windows().into_iter().chain(waiting);
        all.filter(|w| w.alive() && !w.is_override_redirect()).collect()
    }

    fn ask_to_close(&mut self, id: u32) {
        let windows = self.open_windows();
        tracing::info!(windows = windows.len(), "logging out: asking windows to close");
        for toplevel in windows.iter().filter_map(|w| w.xdg()) {
            toplevel.send_close();
        }
        let x11: Vec<u32> = windows
            .iter()
            .filter_map(|w| w.x11())
            .map(|x| x.window_id())
            .collect();
        if let Some(display) = self.xdisplay.filter(|_| !x11.is_empty()) {
            limits::with_original(|| ask_x11(display, x11));
        }
        self.session.asking = Some(Asking {
            id,
            asked: windows,
            reported: None,
            empty: None,
            gone: false,
            show: false,
            shown: false,
        });
    }

    /// The focused window, if it opened after the others were asked to
    /// close: probably a question, which the user may be answering.
    fn focused_question(&self) -> Option<ReikaWindow> {
        let asking = self.session.asking.as_ref()?;
        self.focused_window().filter(|w| !asking.asked.contains(w))
    }

    /// Whether a program's window may get the keyboard without the user
    /// choosing it. A dialog of another program may if it belongs to one
    /// of the question's program (a portal's file picker).
    pub fn may_take_focus(&self, window: &ReikaWindow) -> bool {
        self.focused_question().is_none_or(|question| {
            let allowed = |w: &ReikaWindow| question == *w || same_program(&question, w);
            allowed(window) || self.ancestors(window).iter().any(allowed)
        })
    }

    /// Runs after every round: tells the session what is still open, or
    /// that nothing is, and shows a window if it asked for that.
    pub fn refresh_session(&mut self) {
        if self.lock_confirmed()
            && let Some(id) = self.session.lock_asked.take()
        {
            self.tell_session(Event::Locked { id });
        }
        self.flush_session();
        if self.session.asking.as_ref().is_none_or(|a| a.gone) {
            return;
        }
        let (open, locked) = (self.open_windows(), self.is_locked());
        let Some(asking) = &mut self.session.asking else {
            return;
        };
        let id = asking.id;
        if open.is_empty() {
            let since = asking.empty.get_or_insert_with(|| {
                let timer = Timer::from_duration(SETTLE);
                // It only has to wake the loop, which then comes here.
                let _ = self
                    .loop_handle
                    .insert_source(timer, |_, _, _| TimeoutAction::Drop);
                Instant::now()
            });
            if asking.asked.is_empty() || since.elapsed() >= SETTLE {
                asking.gone = true;
                tracing::info!("logging out: every window is closed");
                self.tell_session(Event::Gone { id });
            }
            return;
        }
        asking.empty = None;
        let names: Vec<Vec<u8>> = open.iter().take(NAMES).map(name).collect();
        let report = Some((locked, names.clone()));
        let show = asking.show && !asking.shown && !locked;
        asking.shown |= show;
        if asking.reported != report {
            asking.reported = report;
            self.tell_session(Event::Open { id, locked, names });
        }
        if show && self.focused_question().is_none() {
            self.show_open(&open);
        }
    }

    /// Shows the newest question, else the window that was used last.
    fn show_open(&mut self, open: &[ReikaWindow]) {
        let Some(asking) = &self.session.asking else {
            return;
        };
        let question = open.iter().rfind(|w| !asking.asked.contains(w));
        let window = question
            .or_else(|| self.focus_order.iter().find(|w| open.contains(w)))
            .or(open.first());
        if let Some(window) = window.cloned() {
            self.activate(&window);
        }
    }
}
