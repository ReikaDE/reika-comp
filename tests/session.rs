// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The connection to `reika-session`: the report when the compositor is
//! ready, and asking the windows to close. Some tests run the compositor
//! itself, on the headless backend.

mod common;

use std::{
    fs, io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::process::CommandExt,
    },
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use common::*;
use reika_comp::{
    config::{Action, Mods},
    session::{
        self,
        wire::{self, Event, Request},
    },
};
use smithay::backend::input::KeyState;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
};
use x11rb::{
    connection::Connection as _,
    protocol::{
        Event as XEvent,
        xproto::{AtomEnum, ConnectionExt as _, CreateWindowAux, PropMode, WindowClass},
    },
    wrapper::ConnectionExt as _,
};

const RED: u32 = 0xffff_0000;
const WAIT: Duration = Duration::from_secs(10);

fn pair() -> (OwnedFd, OwnedFd) {
    let mut fds: [RawFd; 2] = [-1; 2];
    let kind = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC;
    // Safety: room for two descriptors, which nothing else owns.
    unsafe {
        assert_eq!(libc::socketpair(libc::AF_UNIX, kind, 0, fds.as_mut_ptr()), 0);
        (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
    }
}

/// The session's end.
struct Session(OwnedFd);

impl Session {
    fn raw(&self, message: &[u8]) {
        // Safety: the message is valid for its length.
        let sent = unsafe { libc::send(self.0.as_raw_fd(), message.as_ptr().cast(), message.len(), 0) };
        assert_eq!(sent, message.len() as isize, "{}", io::Error::last_os_error());
    }

    fn send(&self, request: Request) {
        self.raw(&request.encode().unwrap());
    }

    fn next(&self) -> Option<Event> {
        let mut buffer = vec![0u8; wire::MAX];
        let (fd, data) = (self.0.as_raw_fd(), buffer.as_mut_ptr().cast());
        // Safety: the buffer is valid for its length.
        let len = unsafe { libc::recv(fd, data, buffer.len(), libc::MSG_DONTWAIT) };
        (len > 0).then(|| Event::decode(&buffer[..len as usize]).expect("a good message"))
    }

    fn all(&self) -> Vec<Event> {
        std::iter::from_fn(|| self.next()).collect()
    }
}

fn connected(f: &mut Fixture) -> Session {
    let (ours, theirs) = pair();
    session::init(&f.event_loop.handle(), &mut f.state, theirs).unwrap();
    Session(ours)
}

/// Passes a request on, with time for the rounds that answer it.
fn ask(f: &mut Fixture, session: &Session, request: Request) {
    session.send(request);
    settle(f);
}

fn settle(f: &mut Fixture) {
    for _ in 0..5 {
        f.dispatch();
    }
}

fn window(f: &mut Fixture, c: &mut TestClient, title: &str) -> TestWindow {
    let w = c.toplevel(true);
    w.toplevel.set_title(title.into());
    f.roundtrip(c);
    for _ in 0..2 {
        c.ack_and_draw(&w, Some((400, 300)), RED);
        f.roundtrip(c);
    }
    w
}

fn close(f: &mut Fixture, c: &mut TestClient, w: &TestWindow) {
    if let Some(decoration) = &w.decoration {
        decoration.destroy();
    }
    w.toplevel.destroy();
    w.xdg_surface.destroy();
    w.surface.destroy();
    f.roundtrip(c);
}

/// The names that the session heard last, and whether it was locked.
fn open(session: &Session) -> Option<(bool, Vec<String>)> {
    let events = session.all();
    let Some(Event::Open { locked, names, .. }) = events.last() else {
        return None;
    };
    let names = names.iter().map(|n| String::from_utf8(n.clone()).unwrap());
    Some((*locked, names.collect()))
}

fn wait_gone(f: &mut Fixture, session: &Session, id: u32) {
    let start = Instant::now();
    while start.elapsed() < WAIT {
        f.pump_until(Duration::from_millis(50), |_| false);
        if session.all().contains(&Event::Gone { id }) {
            return;
        }
    }
    panic!("the session did not hear that every window is gone");
}

/// A cursor change after the first report tells the session the new
/// theme and size, and nothing else; before it, nothing.
#[test]
fn a_cursor_change_is_reported_after_the_first_report() {
    let mut f = Fixture::new(&["1280x720"]);
    let session = connected(&mut f);
    let mut settings = f.state.settings.clone();
    settings.cursor.theme = "Early".into();
    f.state.apply_settings(settings.clone());
    settle(&mut f);
    assert_eq!(session.all(), [], "not before the first report");

    f.state.report_ready();
    settle(&mut f);
    assert!(matches!(session.all().as_slice(), [Event::Environment(_)]));

    settings.cursor = reika_comp::config::Cursor {
        theme: "Later".into(),
        size: 48,
    };
    f.state.apply_settings(settings.clone());
    settle(&mut f);
    let cursor = |theme: &str, size: &str| {
        Event::Environment(vec![
            (b"XCURSOR_THEME".to_vec(), Some(theme.as_bytes().to_vec())),
            (b"XCURSOR_SIZE".to_vec(), Some(size.as_bytes().to_vec())),
        ])
    };
    assert_eq!(session.all(), [cursor("Later", "48")]);

    // Another setting: nothing.
    settings.windows.gaps = !settings.windows.gaps;
    f.state.apply_settings(settings);
    settle(&mut f);
    assert_eq!(session.all(), []);
}

#[test]
fn without_windows_there_is_no_wait() {
    let mut f = Fixture::new(&["1280x720"]);
    let session = connected(&mut f);
    ask(&mut f, &session, Request::CloseWindows { id: 4 });
    assert_eq!(session.all(), [Event::Gone { id: 4 }]);
    ask(&mut f, &session, Request::CloseWindows { id: 4 });
    assert_eq!(session.all(), [], "once for each request");
}

#[test]
fn every_window_is_asked_once_also_hidden_ones() {
    let mut f = Fixture::new(&["1280x720"]);
    let session = connected(&mut f);
    let mut c = f.client();
    let shown = window(&mut f, &mut c, "shown");
    let mut windows = vec![shown];
    for how in Hidden::ALL {
        let w = window(&mut f, &mut c, &format!("{how:?}"));
        let server = f.window(&w);
        f.hide(&server, how);
        windows.push(w);
    }
    let layer = c.layer(Layer::Top, Anchor::Top, (100, 20), 0, KeyboardInteractivity::None);
    f.roundtrip(&mut c);

    ask(&mut f, &session, Request::CloseWindows { id: 1 });
    let (locked, mut names) = open(&session).expect("a list");
    names.sort();
    assert!(!locked);
    assert_eq!(names, ["Both", "Elsewhere", "Minimized", "shown"]);
    f.roundtrip(&mut c);
    for w in &windows {
        assert_eq!(c.events(w).closes, 1);
    }
    assert!(!c.state.layers.iter().any(|l| l.closed), "layers are not asked");

    // Neither the same request nor time asks again, or closes anything.
    ask(&mut f, &session, Request::CloseWindows { id: 1 });
    f.pump_until(Duration::from_millis(600), |_| false);
    f.roundtrip(&mut c);
    assert!(windows.iter().all(|w| c.events(w).closes == 1));
    assert_eq!(f.state.all_windows().len(), 4);
    assert!(!session.all().contains(&Event::Gone { id: 1 }));

    for w in windows.drain(..) {
        close(&mut f, &mut c, &w);
    }
    wait_gone(&mut f, &session, 1);
    drop(layer);
}

#[test]
fn a_question_is_waited_for_and_not_asked() {
    let mut f = Fixture::new(&["1280x720"]);
    let session = connected(&mut f);
    let mut c = f.client();
    let main = window(&mut f, &mut c, "main");
    ask(&mut f, &session, Request::CloseWindows { id: 1 });
    // Its window goes first, and the question opens right after it.
    close(&mut f, &mut c, &main);
    settle(&mut f);
    let question = window(&mut f, &mut c, "Save?");
    f.pump_until(Duration::from_millis(600), |_| false);
    f.roundtrip(&mut c);
    assert_eq!(c.events(&question).closes, 0);
    assert_eq!(open(&session), Some((false, vec!["Save?".into()])));
    close(&mut f, &mut c, &question);
    wait_gone(&mut f, &session, 1);
}

#[test]
fn nothing_takes_the_keyboard_from_a_question() {
    // By title: windows of two clients can have the same protocol ID.
    let focused = |f: &Fixture| f.state.focused_window().map(|w| w.title()).unwrap_or_default();
    let find = |f: &Fixture, title: &str| {
        let all = f.state.all_windows();
        all.into_iter().find(|w| w.title() == title).expect("a window")
    };
    let mut f = Fixture::new(&["1280x720"]);
    let session = connected(&mut f);
    let (mut a, mut b) = (f.client(), f.client());
    let _main_a = window(&mut f, &mut a, "a");
    let _main_b = window(&mut f, &mut b, "b");
    ask(&mut f, &session, Request::CloseWindows { id: 1 });

    // The first question gets the keyboard, and another program's does not.
    let _first = window(&mut f, &mut a, "first");
    assert_eq!(focused(&f), "first");
    let _second = window(&mut f, &mut b, "second");
    assert_eq!(focused(&f), "first");
    assert_eq!(f.windows().last().unwrap().title(), "first", "still on top");
    assert!(find(&f, "second").data().urgent);

    // Showing what is open does not, either.
    ask(&mut f, &session, Request::Show { id: 1 });
    assert_eq!(focused(&f), "first");

    // Its own program may go on asking (a file name, for example).
    let _file = window(&mut f, &mut a, "file");
    assert_eq!(focused(&f), "file");

    // The user may choose another one.
    let second = find(&f, "second");
    f.state.activate(&second);
    assert_eq!(focused(&f), "second");

    // After a cancel, new windows are focused as always.
    let _third = window(&mut f, &mut a, "third");
    assert_eq!(focused(&f), "second");
    ask(&mut f, &session, Request::Cancel { id: 1 });
    let _new = window(&mut f, &mut a, "new");
    assert_eq!(focused(&f), "new");
}

/// A portal's file picker, to save before logging out.
#[test]
fn another_programs_dialog_needs_the_questions_program() {
    let focused = |f: &Fixture| f.state.focused_window().map(|w| w.title()).unwrap_or_default();
    // From the main window, the question, or a third program's window.
    for (exporter, allowed) in [
        ("main", true),
        ("question", true),
        ("other", false),
        ("none", false),
    ] {
        let mut f = Fixture::new(&["1280x720"]);
        let session = connected(&mut f);
        let (mut app, mut third, mut portal) = (f.client(), f.client(), f.client());
        let other = window(&mut f, &mut third, "other");
        let main = window(&mut f, &mut app, "main");
        ask(&mut f, &session, Request::CloseWindows { id: 1 });
        let question = window(&mut f, &mut app, "question");
        assert_eq!(focused(&f), "question");

        let picker = portal.toplevel(true);
        picker.toplevel.set_title("picker".into());
        f.roundtrip(&mut portal);
        let (client, exported) = match exporter {
            "main" => (&mut app, Some(&main)),
            "question" => (&mut app, Some(&question)),
            _ => (&mut third, (exporter == "other").then_some(&other)),
        };
        let _exported = exported.map(|w| client.export(w));
        f.roundtrip(client);
        let _imported = client.state.foreign_handles.pop().map(|handle| {
            let imported = portal.import(&handle);
            imported.set_parent_of(&picker.surface);
            imported
        });
        f.roundtrip(&mut portal);
        for _ in 0..2 {
            portal.ack_and_draw(&picker, Some((200, 100)), RED);
            f.roundtrip(&mut portal);
        }
        let expected = if allowed { "picker" } else { "question" };
        assert_eq!(focused(&f), expected, "{exporter}");
        let last = f.windows().last().unwrap().title();
        assert_eq!(last, expected, "{exporter}: on top");
        let all = f.state.all_windows();
        let picker = all.iter().find(|w| w.title() == "picker").unwrap();
        assert_eq!(picker.data().urgent, !allowed, "{exporter}");
    }
}

#[test]
fn what_is_open_is_shown_once() {
    for how in Hidden::ALL {
        let mut f = Fixture::new(&["1280x720"]);
        let session = connected(&mut f);
        let mut c = f.client();
        let w = window(&mut f, &mut c, "hidden");
        let server = f.window(&w);
        f.hide(&server, how);
        ask(&mut f, &session, Request::CloseWindows { id: 1 });
        assert!(!f.windows().contains(&server), "{how:?}: not shown before");
        ask(&mut f, &session, Request::Show { id: 2 });
        assert!(!f.windows().contains(&server), "{how:?}: another request's");
        ask(&mut f, &session, Request::Show { id: 1 });
        assert_eq!(f.state.focused_window().as_ref(), Some(&server), "{how:?}");
        // The user hides it again.
        f.state.minimize(&server);
        ask(&mut f, &session, Request::Show { id: 1 });
        assert!(!f.windows().contains(&server), "{how:?}: only once");
    }
}

#[test]
fn a_cancel_goes_on_as_before_and_the_next_logout_asks_again() {
    let mut f = Fixture::new(&["1280x720"]);
    let dir = tempfile::tempdir().unwrap();
    let session = connected(&mut f);
    let mut c = f.client();
    let w = window(&mut f, &mut c, "w");
    let start = |f: &mut Fixture, name: &str, locked: bool| {
        let file = dir.path().join(name);
        let command = format!("touch '{}'", file.display());
        let action = if locked {
            Action::SpawnLocked(command)
        } else {
            Action::Spawn(command)
        };
        f.state.run_action(action, Mods::default());
        let started = Instant::now();
        while !file.exists() && started.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(10));
        }
        file.exists()
    };
    assert!(start(&mut f, "before", false));
    ask(&mut f, &session, Request::CloseWindows { id: 1 });
    assert!(!start(&mut f, "while", false), "no new programs");
    assert!(start(&mut f, "while-locked", true), "except those");
    ask(&mut f, &session, Request::Cancel { id: 7 });
    assert!(f.state.logging_out(), "another request's cancel");

    ask(&mut f, &session, Request::Cancel { id: 1 });
    assert!(!f.state.logging_out());
    assert!(start(&mut f, "after", false));
    session.all();
    ask(&mut f, &session, Request::CloseWindows { id: 2 });
    f.roundtrip(&mut c);
    assert_eq!(c.events(&w).closes, 2);
    close(&mut f, &mut c, &w);
    wait_gone(&mut f, &session, 2);
    // Too late for the windows, but programs can start again.
    ask(&mut f, &session, Request::Cancel { id: 2 });
    assert!(start(&mut f, "late", false));
}

#[test]
fn a_lock_from_the_session_is_answered_once_every_output_shows_it() {
    let mut f = Fixture::new(&["1280x720"]);
    // Nothing is started: the test's locker stands in for it.
    f.state.options.locker = Some(String::new());
    let session = connected(&mut f);
    ask(&mut f, &session, Request::Lock { id: 1 });
    assert_eq!(session.all(), [], "no locker, so no lock");

    let mut locker = f.locker();
    let lock = locker.request_lock();
    f.roundtrip(&mut locker);
    settle(&mut f);
    assert!(f.state.is_locked());
    assert_eq!(session.all(), [], "asked for, and not shown yet");
    let surfaces = locker.lock_surfaces(&mut f, &lock, 0xff00_ff00);
    f.render();
    f.roundtrip(&mut locker);
    settle(&mut f);
    assert_eq!(session.all(), [Event::Locked { id: 1 }]);

    // Already locked: the answer comes at once, and only once.
    ask(&mut f, &session, Request::Lock { id: 2 });
    assert_eq!(session.all(), [Event::Locked { id: 2 }]);
    settle(&mut f);
    assert_eq!(session.all(), []);

    // A dead locker leaves it locked, which counts.
    drop(locker);
    settle(&mut f);
    assert!(f.state.lock_abandoned());
    ask(&mut f, &session, Request::Lock { id: 3 });
    assert_eq!(session.all(), [Event::Locked { id: 3 }]);
    drop(surfaces);
}

#[test]
fn while_locked_nothing_is_shown_or_focused() {
    let mut f = Fixture::new(&["1280x720"]);
    let session = connected(&mut f);
    let mut c = f.client();
    let w = window(&mut f, &mut c, "w");
    let server = f.window(&w);
    f.hide(&server, Hidden::Minimized);
    ask(&mut f, &session, Request::CloseWindows { id: 1 });
    let (mut locker, lock, surfaces) = f.lock(0xff00_ff00);
    let focus = f.state.keyboard_focus();
    settle(&mut f);
    assert_eq!(open(&session), Some((true, vec!["w".into()])));

    ask(&mut f, &session, Request::Show { id: 1 });
    let question = window(&mut f, &mut c, "Save?");
    assert!(!f.windows().contains(&server));
    assert_eq!(f.state.keyboard_focus(), focus, "the locker keeps the keyboard");

    // Once unlocked, it is shown after all: the question, as it is newer.
    lock.unlock_and_destroy();
    f.roundtrip(&mut locker);
    settle(&mut f);
    assert_eq!(f.state.focused_window(), Some(f.window(&question)));
    assert!(!open(&session).expect("a list").0);

    // A locker that dies leaves it locked, also when the last window closes.
    let (second, _lock, _surfaces) = f.lock(0xff00_ff00);
    drop(second);
    settle(&mut f);
    assert!(f.state.lock_abandoned());
    close(&mut f, &mut c, &w);
    close(&mut f, &mut c, &question);
    wait_gone(&mut f, &session, 1);
    assert!(f.state.is_locked());
    drop(surfaces);
}

#[test]
fn what_could_not_be_shown_while_locked_is_shown_after_that() {
    let mut f = Fixture::new(&["1280x720"]);
    let session = connected(&mut f);
    let mut c = f.client();
    let w = window(&mut f, &mut c, "w");
    let server = f.window(&w);
    f.hide(&server, Hidden::Minimized);
    ask(&mut f, &session, Request::CloseWindows { id: 1 });
    let (mut locker, lock, _surfaces) = f.lock(0xff00_ff00);
    ask(&mut f, &session, Request::Show { id: 1 });
    assert!(!f.windows().contains(&server));
    lock.unlock_and_destroy();
    f.roundtrip(&mut locker);
    settle(&mut f);
    assert_eq!(f.state.focused_window(), Some(server));
}

#[test]
fn showing_a_hidden_question_does_not_interrupt_another_one() {
    let mut f = Fixture::new(&["1280x720"]);
    let session = connected(&mut f);
    let mut c = f.client();
    let _main = window(&mut f, &mut c, "main");
    ask(&mut f, &session, Request::CloseWindows { id: 1 });
    let hidden = window(&mut f, &mut c, "hidden");
    let hidden = f.window(&hidden);
    f.hide(&hidden, Hidden::Minimized);
    let answered = window(&mut f, &mut c, "answered");
    ask(&mut f, &session, Request::Show { id: 1 });
    assert_eq!(f.state.focused_window(), Some(f.window(&answered)));
    assert!(!f.windows().contains(&hidden));
}

#[test]
fn bad_messages_change_nothing_and_a_closed_connection_ends_the_wait() {
    let mut f = Fixture::new(&["1280x720"]);
    let session = connected(&mut f);
    let mut c = f.client();
    let w = window(&mut f, &mut c, "w");
    let good = Request::CloseWindows { id: 1 }.encode().unwrap();
    let mut other = good.clone();
    other[0] += 1;
    session.raw(&good[..good.len() - 1]);
    session.raw(&other);
    session.raw(&[]);
    session.raw(b"\x01\x63\x00\x00");
    session.raw(&vec![wire::VERSION; wire::MAX + 1]);
    settle(&mut f);
    settle(&mut f);
    assert!(!f.state.logging_out());
    f.roundtrip(&mut c);
    assert_eq!(c.events(&w).closes, 0);

    ask(&mut f, &session, Request::CloseWindows { id: 1 });
    assert!(f.state.logging_out(), "good ones still work");
    drop(session);
    // A program that another test starts right now has it until exec.
    assert!(f.pump_until(WAIT, |s| !s.logging_out()));
    assert!(f.state.session.has_scopes(), "programs still get scopes");
    assert_eq!(f.windows().len(), 1);
}

#[test]
fn a_session_that_does_not_read_gets_the_latest_list() {
    let mut f = Fixture::new(&["1280x720"]);
    let session = connected(&mut f);
    let mut c = f.client();
    let w = window(&mut f, &mut c, "0");
    ask(&mut f, &session, Request::CloseWindows { id: 1 });
    for i in 1..2000 {
        w.toplevel.set_title(format!("{i} {}", "x".repeat(90)));
        if i % 20 == 0 {
            f.roundtrip(&mut c);
        }
    }
    w.toplevel.set_title("last".into());
    f.roundtrip(&mut c);
    f.state.quit();
    f.state.quit();
    let mut events = Vec::new();
    for _ in 0..20 {
        events.extend(session.all());
        f.dispatch();
    }
    let last = events.iter().rfind(|e| matches!(e, Event::Open { .. }));
    let names = vec![b"last".to_vec()];
    assert_eq!(
        last,
        Some(&Event::Open {
            id: 1,
            locked: false,
            names
        })
    );
    assert!(events.contains(&Event::Logout));
}

/// Like Xt programs without `WM_DELETE_WINDOW`: closing them would kill them.
#[test]
fn x11_windows_are_asked_if_they_can_be_and_never_killed() {
    let mut f = Fixture::new(&["1280x720"]);
    let session = connected(&mut f);
    let display = f.start_xwayland();
    let (x, screen) = x11rb::connect(Some(&format!(":{display}"))).unwrap();
    let root = x.setup().roots[screen].root;
    let atom = |name: &str| {
        let cookie = x.intern_atom(false, name.as_bytes()).unwrap();
        cookie.reply().unwrap().atom
    };
    let (protocols, delete) = (atom("WM_PROTOCOLS"), atom("WM_DELETE_WINDOW"));
    let window = |title: &str, polite: bool, menu: bool| {
        let id = x.generate_id().unwrap();
        let aux = CreateWindowAux::new().override_redirect(u32::from(menu));
        let class = WindowClass::INPUT_OUTPUT;
        x.create_window(0, id, root, 0, 0, 200, 100, 0, class, 0, &aux)
            .unwrap();
        x.change_property8(
            PropMode::REPLACE,
            id,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            title.as_bytes(),
        )
        .unwrap();
        if polite {
            x.change_property32(PropMode::REPLACE, id, protocols, AtomEnum::ATOM, &[delete])
                .unwrap();
        }
        x.map_window(id).unwrap();
        x.flush().unwrap();
        id
    };
    let polite = window("polite", true, false);
    let hidden = window("hidden", true, false);
    let rude = window("rude", false, false);
    let menu = window("menu", true, true);
    assert!(f.pump_until(WAIT, |s| s.all_windows().len() == 4));
    let all = f.state.all_windows();
    let of = |id| all.iter().find(|w| w.x11().unwrap().window_id() == id).unwrap();
    f.state.minimize(of(hidden));

    session.send(Request::CloseWindows { id: 1 });
    let mut asked = Vec::new();
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end {
        f.pump_until(Duration::from_millis(20), |_| false);
        while let Some(event) = x.poll_for_event().unwrap() {
            if let XEvent::ClientMessage(m) = event
                && m.type_ == protocols
                && m.data.as_data32()[0] == delete
            {
                asked.push(m.window);
            }
        }
    }
    asked.sort_unstable();
    let mut expected = [polite, hidden];
    expected.sort_unstable();
    assert_eq!(asked, expected);
    let exists = |id| x.get_window_attributes(id).unwrap().reply().is_ok();
    assert!(exists(rude), "not killed");
    let (_, mut names) = open(&session).expect("a list");
    names.sort();
    assert_eq!(names, ["hidden", "polite", "rude"], "the menu does not count");

    for id in [polite, hidden, rude] {
        x.destroy_window(id).unwrap();
    }
    x.flush().unwrap();
    wait_gone(&mut f, &session, 1);
    assert!(exists(menu));
}

/// Ctrl+Alt+Backspace logs out, and still does nothing while locked.
#[test]
fn the_quit_keys_ask_the_session_to_log_out() {
    let mut f = Fixture::new(&["1280x720"]);
    let session = connected(&mut f);
    let keys = [29 + 8, KEY_LEFTALT, 14 + 8];
    let press = |f: &mut Fixture| {
        keys.iter().for_each(|k| f.key(*k, KeyState::Pressed));
        keys.iter().for_each(|k| f.key(*k, KeyState::Released));
    };
    press(&mut f);
    assert_eq!(session.all(), [Event::Logout]);
    ask(&mut f, &session, Request::CloseWindows { id: 1 });
    session.all();
    press(&mut f);
    assert_eq!(session.all(), [Event::Logout], "also while it waits");
    let _lock = f.lock(0xff00_ff00);
    session.all();
    press(&mut f);
    assert!(!session.all().contains(&Event::Logout));
}

struct Running(Child, tempfile::TempDir);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Running {
    /// Runs the compositor with `fd` open as descriptor 9 (if any), and
    /// with a program that writes down its environment and descriptors.
    fn start(variable: &str, fd: Option<&OwnedFd>, args: &[&str]) -> Running {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().display().to_string();
        let mut command = Command::new(env!("CARGO_BIN_EXE_reika-comp"));
        command
            .args(["--backend", "headless", "--output", "640x480"])
            .args(["--socket", "wayland-test"])
            .args(args)
            .arg("-c")
            .arg(format!(
                "env -0 > '{out}/env'; ls -l /proc/self/fd > '{out}/fds'; touch '{out}/done'; exec sleep 60"
            ))
            .env("XDG_RUNTIME_DIR", dir.path())
            .env("XDG_STATE_HOME", dir.path())
            .env("REIKA_CONFIG_DIR", dir.path())
            .env("XMODIFIERS", "@im=a \"b\" 'c' $d %e\nf")
            .env("QT_IM_MODULES", "wayland;other")
            .env("RUST_LOG", "reika_comp=info")
            .env(session::VARIABLE, variable)
            .stdout(Stdio::null())
            .stderr(fs::File::create(dir.path().join("log")).unwrap());
        let fd = fd.map(|fd| fd.as_raw_fd());
        // Safety: only system calls, which are allowed after a fork.
        unsafe {
            command.pre_exec(move || {
                let done = match fd {
                    // dup2 onto itself changes nothing, so the descriptor
                    // would keep close-on-exec and be gone in the compositor.
                    Some(9) => libc::fcntl(9, libc::F_SETFD, 0),
                    Some(fd) => libc::dup2(fd, 9),
                    None => 0,
                };
                if done < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            })
        };
        Running(command.spawn().unwrap(), dir)
    }

    fn read(&self, name: &str) -> String {
        String::from_utf8_lossy(&fs::read(self.1.path().join(name)).unwrap_or_default()).into_owned()
    }

    fn wait_for(&self, what: &str, done: impl Fn(&Running) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < WAIT, "{what}:\n{}", self.read("log"));
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for_program(&self) {
        self.wait_for("the program", |r| r.1.path().join("done").exists());
    }

    fn running(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

#[test]
fn the_session_hears_once_what_programs_get_and_no_program_has_the_connection() {
    for xwayland in [false, true] {
        let (ours, theirs) = pair();
        let args: &[&str] = if xwayland { &[] } else { &["--no-xwayland"] };
        let mut running = Running::start("9", Some(&theirs), args);
        let link = format!("/proc/self/fd/{}", theirs.as_raw_fd());
        let link = fs::read_link(link).unwrap().display().to_string();
        assert!(link.starts_with("socket:["));
        drop(theirs);
        running.wait_for_program();
        std::thread::sleep(Duration::from_millis(300));
        let session = Session(ours);
        let events = session.all();
        let [Event::Environment(variables)] = events.as_slice() else {
            panic!("{events:?}");
        };
        let environment = running.read("env");
        let environment: Vec<&str> = environment.split('\0').collect();
        for (name, value) in variables {
            let name = std::str::from_utf8(name).unwrap();
            let got = environment
                .iter()
                .find_map(|v| v.strip_prefix(name)?.strip_prefix('='));
            let value = value.as_ref().map(|v| std::str::from_utf8(v).unwrap());
            assert_eq!(got, value, "{name}");
        }
        let value = |name: &str| {
            let found = variables.iter().find(|(n, _)| n == name.as_bytes());
            found.unwrap_or_else(|| panic!("{name} is missing")).1.clone()
        };
        assert_eq!(value("WAYLAND_DISPLAY"), Some(b"wayland-test".to_vec()));
        assert_eq!(value("DISPLAY").is_some(), xwayland);
        assert_eq!(value("XMODIFIERS"), Some(b"@im=a \"b\" 'c' $d %e\nf".to_vec()));
        for name in ["XCURSOR_THEME", "XCURSOR_SIZE", "XDG_SESSION_TYPE"] {
            assert!(value(name).is_some(), "{name}");
        }
        // The user's own.
        assert!(!variables.iter().any(|(n, _)| n == b"QT_IM_MODULES"));
        assert!(!environment.iter().any(|v| v.starts_with(session::VARIABLE)));
        let fds = running.read("fds");
        assert!(fds.contains(" -> ") && !fds.contains(&link), "{link}: {fds}");

        // It goes on without the session, until it gets a signal.
        drop(session);
        running.wait_for("the closed connection", |r| {
            r.read("log").contains("the session closed its connection")
        });
        std::thread::sleep(Duration::from_millis(200));
        assert!(running.running());
    }
}

#[test]
fn without_a_good_descriptor_it_runs_as_always() {
    let file: OwnedFd = fs::File::open("/dev/null").unwrap().into();
    let (stream, _other) = std::os::unix::net::UnixStream::pair().unwrap();
    let stream: OwnedFd = stream.into();
    for (variable, fd) in [
        ("", None),
        ("x", None),
        ("-1", None),
        ("2", None),
        ("99", None),
        ("99999999999", None),
        ("9", Some(&file)),
        ("9", Some(&stream)),
    ] {
        let mut running = Running::start(variable, fd, &["--no-xwayland"]);
        running.wait_for_program();
        assert!(running.running(), "{variable:?}");
        let log = running.read("log");
        assert!(
            log.contains("going on without the session"),
            "{variable:?}: {log}"
        );
        assert!(!running.read("env").contains(session::VARIABLE));
    }
}

/// A `reika-session` that writes down its arguments, and becomes the rest.
fn fake_session(dir: &std::path::Path, works: bool) -> String {
    use std::os::unix::fs::PermissionsExt;
    let program = dir.join("reika-session");
    if works {
        let script = format!(
            "#!/bin/sh\necho \"$1 $2\" >> '{}/wrapped'\nshift 2\nexec \"$@\"\n",
            dir.display()
        );
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    }
    format!("{}:/usr/bin:/bin", dir.display())
}

/// Only what the user starts gets a scope, and it starts in any case.
#[test]
fn programs_get_scopes_in_a_session() {
    for (in_session, works) in [(true, true), (true, false), (false, true)] {
        let dir = tempfile::tempdir().unwrap();
        let path = fake_session(dir.path(), works);
        let out = dir.path().display().to_string();
        let script = dir.path().join("script");
        fs::write(&script, format!("exec echo \"a  b\" > '{out}/program'\n")).unwrap();
        let (ours, theirs) = pair();
        let mut command = Command::new(env!("CARGO_BIN_EXE_reika-comp"));
        command
            .args(["--backend", "headless", "--output", "640x480", "--no-xwayland"])
            .args(["--socket", "wayland-test", "-c"])
            .arg(format!("touch '{out}/direct'"))
            .arg("--script")
            .arg(&script)
            .env("PATH", path)
            .env("XDG_RUNTIME_DIR", dir.path())
            .env("XDG_STATE_HOME", dir.path())
            .env("REIKA_CONFIG_DIR", dir.path())
            .env_remove(session::VARIABLE)
            .stdout(Stdio::null())
            .stderr(fs::File::create(dir.path().join("log")).unwrap());
        if in_session {
            command.env(session::VARIABLE, "9");
            let fd = theirs.as_raw_fd();
            // Safety: only a system call, which is allowed after a fork.
            unsafe {
                command.pre_exec(move || match libc::dup2(fd, 9) {
                    -1 => Err(io::Error::last_os_error()),
                    _ => Ok(()),
                })
            };
        }
        let running = Running(command.spawn().unwrap(), dir);
        running.wait_for("the programs", |r| {
            r.read("program") == "a  b\n" && r.1.path().join("direct").exists()
        });
        let expected = if in_session && works { "run --\n" } else { "" };
        assert_eq!(running.read("wrapped"), expected, "{in_session} {works}");
        drop((ours, theirs));
    }
}
