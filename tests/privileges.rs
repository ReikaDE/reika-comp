// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Privileged clients, how they are identified, and sandboxed clients.

mod common;

use std::{
    io::{self, Read},
    os::{
        fd::{AsFd, OwnedFd},
        unix::{
            fs::symlink,
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use common::*;
use reika_comp::{
    Options,
    config::Settings,
    privilege::{self, Group, Programs, Trust},
    reika_config::{Layers, write_atomic},
};
use smithay::reexports::wayland_server::Client;
use wayland_client::backend::WaylandError;
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1, wp_security_context_v1::WpSecurityContextV1,
};

/// Globals that sandboxed clients do not see.
const UNSANDBOXED: [&str; 5] = [
    "zwlr_layer_shell_v1",
    "ext_workspace_manager_v1",
    "zwp_input_method_manager_v2",
    "zwp_virtual_keyboard_manager_v1",
    "wp_security_context_manager_v1",
];

const WAIT: Duration = Duration::from_secs(10);

fn groups(client: &Client) -> Vec<Group> {
    Group::ALL
        .into_iter()
        .filter(|g| privilege::has(client, *g))
        .collect()
}

/// The groups of a new client that this test process connects.
fn own_groups(f: &mut Fixture) -> Vec<Group> {
    let (server, _client) = UnixStream::pair().unwrap();
    groups(&f.state.accept_client(server).expect("client"))
}

fn programs(entries: &[(&Path, &str)]) -> Programs {
    let text: String = entries
        .iter()
        .map(|(path, groups)| format!("{:?} = {groups}\n", path.to_str().unwrap()))
        .collect();
    toml::from_str(&text).unwrap()
}

fn sees(client: &TestClient, interface: &str) -> bool {
    client.state.globals.iter().any(|g| g.1 == interface)
}

// Filters.

#[test]
fn each_group_gives_only_itself() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut connect = |trust| {
        let (server, _client) = UnixStream::pair().unwrap();
        f.state.insert_client(server, trust).expect("client")
    };
    for group in Group::ALL {
        let client = connect(Trust::Direct(vec![group]));
        assert_eq!(groups(&client), [group]);
        assert!(privilege::unsandboxed(&client));
    }
    let ordinary = connect(Trust::default());
    assert_eq!(groups(&ordinary), []);
    assert!(privilege::unsandboxed(&ordinary));
    let sandboxed = connect(Trust::Sandboxed);
    assert_eq!(groups(&sandboxed), []);
    assert!(!privilege::unsandboxed(&sandboxed));
}

#[test]
fn ordinary_clients_see_the_unsandboxed_globals() {
    let mut f = Fixture::new(&["1280x800"]);
    let client = f.client();
    for interface in UNSANDBOXED {
        assert!(sees(&client, interface), "{interface}");
    }
}

// Security contexts.

struct Context {
    path: PathBuf,
    /// Closing it ends the context.
    close: OwnedFd,
    _dir: tempfile::TempDir,
}

fn create_context(c: &mut TestClient, listen: impl AsFd, close: impl AsFd) {
    let manager: WpSecurityContextManagerV1 = c.bind_global("wp_security_context_manager_v1", 1, ());
    let context: WpSecurityContextV1 = manager.create_listener(listen.as_fd(), close.as_fd(), &c.qh, ());
    context.set_sandbox_engine("org.example.Sandbox".into());
    context.set_app_id("org.example.App".into());
    context.commit();
    context.destroy();
    manager.destroy();
}

fn context(f: &mut Fixture, c: &mut TestClient) -> Context {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("socket");
    let listener = UnixListener::bind(&path).unwrap();
    let (theirs, ours) = io::pipe().unwrap();
    create_context(c, &listener, &theirs);
    f.roundtrip(c);
    Context {
        path,
        close: ours.into(),
        _dir: dir,
    }
}

#[test]
fn sandboxed_clients_see_no_shell_globals_whatever_their_executable() {
    // This executable has every group, and even --privilege-all does not
    // reach into a sandbox.
    for privilege_all in [false, true] {
        let mut f = Fixture::with_options(
            &["1280x800"],
            Options {
                privilege_all,
                ..Default::default()
            },
        );
        let me = std::env::current_exe().unwrap();
        f.state.settings.privileged =
            programs(&[(&me, r#"["windows", "capture", "outputs", "lock", "clipboard"]"#)]);
        assert_eq!(own_groups(&mut f), Group::ALL, "outside the sandbox");

        let mut creator = f.client();
        let context = context(&mut f, &mut creator);
        let mut sandboxed = f.connect(UnixStream::connect(&context.path).unwrap());
        for interface in UNSANDBOXED {
            assert!(!sees(&sandboxed, interface), "{interface}");
        }
        assert!(!sees(&sandboxed, "ext_data_control_manager_v1"));
        for interface in ["wl_compositor", "xdg_wm_base", "wl_seat", "wl_shm"] {
            assert!(sees(&sandboxed, interface), "{interface}");
        }
        // Its windows work as any other client's.
        sandboxed.state.compositor = Some(sandboxed.bind_global("wl_compositor", 5, ()));
        sandboxed.state.wm_base = Some(sandboxed.bind_global("xdg_wm_base", 6, ()));
        let window = sandboxed.toplevel(false);
        f.roundtrip(&mut sandboxed);
        let client = f.server_client(&window);
        assert!(!privilege::unsandboxed(&client));
        assert_eq!(groups(&client), []);
    }
}

#[test]
fn a_sandboxed_client_cannot_bind_a_hidden_global_by_its_name() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut creator = f.client();
    let context = context(&mut f, &mut creator);
    let mut sandboxed = f.connect(UnixStream::connect(&context.path).unwrap());
    // Names are the same for every client, so they can be guessed.
    f.roundtrip(&mut sandboxed);
    sandboxed.state.globals = creator.state.globals.clone();
    let _: WpSecurityContextManagerV1 = sandboxed.bind_global("wp_security_context_manager_v1", 1, ());
    // Refused: the compositor disconnects it. (The client library keeps
    // only the end of the connection, not the error before it.)
    let disconnected = (0..20).any(|_| {
        let flushed = sandboxed.conn.flush();
        f.dispatch();
        let read = sandboxed.queue.prepare_read().map(|guard| guard.read());
        let ended =
            |e: &WaylandError| !matches!(e, WaylandError::Io(e) if e.kind() == io::ErrorKind::WouldBlock);
        flushed.is_err_and(|e| ended(&e)) || read.is_some_and(|r| r.is_err_and(|e| ended(&e)))
    });
    assert!(disconnected);
    f.roundtrip(&mut creator);
}

#[test]
fn closing_the_context_stops_new_connections_only() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut creator = f.client();
    let Context { path, close, _dir } = context(&mut f, &mut creator);
    let mut first = f.connect(UnixStream::connect(&path).unwrap());
    // The context outlives the client that made it.
    drop(creator);
    for _ in 0..5 {
        f.dispatch();
    }
    let mut second = f.connect(UnixStream::connect(&path).unwrap());

    drop(close);
    for _ in 0..5 {
        f.dispatch();
    }
    let error = UnixStream::connect(&path).expect_err("the listener is closed");
    assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
    f.roundtrip(&mut first);
    f.roundtrip(&mut second);
}

/// An error from an event source ends the event loop, and with it the
/// session, so `dispatch` would panic here. Smithay refuses most bad
/// descriptors with a protocol error, which ends only that client, so each
/// case has its own.
#[test]
fn a_bad_listener_does_not_stop_the_compositor() {
    let mut f = Fixture::new(&["1280x800"]);
    let (close, _keep) = io::pipe().unwrap();
    let bad = |f: &mut Fixture, listen: &dyn AsFd, close: &dyn AsFd| {
        let mut c = f.client();
        create_context(&mut c, listen, close);
        c.conn.flush().unwrap();
        for _ in 0..10 {
            f.dispatch();
            if let Some(guard) = c.queue.prepare_read() {
                let _ = guard.read();
            }
        }
    };

    // Readable, but not a listening socket.
    let (socket, peer) = UnixStream::pair().unwrap();
    drop(peer);
    bad(&mut f, &socket, &close);

    // Not a socket at all, and not something that can be polled.
    let (pipe, writer) = io::pipe().unwrap();
    drop(writer);
    bad(&mut f, &pipe, &close);
    bad(&mut f, &tempfile::tempfile().unwrap(), &close);

    // A good listener, with a close descriptor that cannot be polled.
    let dir = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(dir.path().join("socket")).unwrap();
    bad(&mut f, &listener, &tempfile::tempfile().unwrap());

    let mut c = f.client();
    for _ in 0..5 {
        f.roundtrip(&mut c);
    }
}

// Identity. `child` is this same test program, run again by the tests below.

const SOCKET: &str = "REIKA_TEST_PRIVILEGE_SOCKET";
const LEAVE: &str = "REIKA_TEST_PRIVILEGE_LEAVE";

/// Not a test by itself: connects to the socket and waits to be let go.
#[test]
fn child() {
    let Some(path) = std::env::var_os(SOCKET) else {
        return;
    };
    let mut stream = UnixStream::connect(path).unwrap();
    if std::env::var_os(LEAVE).is_none() {
        let _ = stream.read(&mut [0]);
    }
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Socket {
    listener: UnixListener,
    path: PathBuf,
    dir: tempfile::TempDir,
}

impl Socket {
    fn new() -> Socket {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("socket");
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        Socket { listener, path, dir }
    }

    /// Runs `child` in `command`, a way to start this test program.
    fn run(&self, command: &mut Command) -> Running {
        command
            .args(["--exact", "child"])
            .env(SOCKET, &self.path)
            .stdout(Stdio::null());
        // A copied program is "busy" while another test's new process still
        // has the descriptor it was written through.
        let start = Instant::now();
        loop {
            match command.spawn() {
                Ok(child) => return Running(child),
                Err(e) if e.kind() == io::ErrorKind::ExecutableFileBusy && start.elapsed() < WAIT => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(e) => panic!("{command:?}: {e}"),
            }
        }
    }

    fn accept(&self, child: &mut Running) -> UnixStream {
        let start = Instant::now();
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => return stream,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && start.elapsed() < WAIT => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(e) => panic!("no connection ({e}); child: {:?}", child.0.try_wait()),
            }
        }
    }
}

#[test]
fn a_program_is_its_file_and_not_a_copy_of_it() {
    let socket = Socket::new();
    let me = std::env::current_exe().unwrap();
    let link = socket.dir.path().join("link");
    let copy = socket.dir.path().join("copy");
    symlink(&me, &link).unwrap();
    std::fs::copy(&me, &copy).unwrap();

    let listed = programs(&[(&me, r#"["capture"]"#)]);
    let by_link = programs(&[(&link, r#"["lock"]"#)]);
    for program in [&me, &link] {
        let mut child = socket.run(&mut Command::new(program));
        let stream = socket.accept(&mut child);
        assert_eq!(privilege::identify(&stream, &listed), [Group::Capture]);
        assert_eq!(privilege::identify(&stream, &by_link), [Group::Lock]);
    }
    let mut child = socket.run(&mut Command::new(&copy));
    let stream = socket.accept(&mut child);
    assert_eq!(privilege::identify(&stream, &listed), []);
    let copy_listed = programs(&[(&copy, r#"["windows"]"#)]);
    assert_eq!(privilege::identify(&stream, &copy_listed), [Group::Windows]);

    // Updated while it runs: a new file takes its place.
    let new = socket.dir.path().join("new");
    std::fs::copy(&me, &new).unwrap();
    std::fs::rename(&new, &copy).unwrap();
    assert_eq!(privilege::identify(&stream, &copy_listed), []);
}

/// A sandbox can mount any program over a listed path.
#[test]
fn another_file_at_a_listed_path_has_no_privileges() {
    let bwrap = || {
        let mut command = Command::new("bwrap");
        command.args(["--bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
        command
    };
    if !bwrap().arg("true").status().is_ok_and(|s| s.success()) {
        eprintln!("skipped: bwrap does not work here");
        return;
    }
    let socket = Socket::new();
    let me = std::env::current_exe().unwrap();
    let listed = socket.dir.path().canonicalize().unwrap().join("listed");
    std::fs::copy(&me, &listed).unwrap();
    let programs = programs(&[(&listed, r#"["capture"]"#)]);

    let mut child = socket.run(
        bwrap()
            .arg("--die-with-parent")
            .arg("--ro-bind")
            .args([&me, &listed])
            .arg(&listed),
    );
    let stream = socket.accept(&mut child);
    let pid = smithay::reexports::rustix::net::sockopt::socket_peercred(&stream)
        .unwrap()
        .pid
        .as_raw_nonzero();
    assert_eq!(
        std::fs::read_link(format!("/proc/{pid}/exe")).unwrap(),
        listed,
        "the path looks right"
    );
    assert_eq!(privilege::identify(&stream, &programs), []);
}

#[test]
fn a_process_that_is_gone_has_no_privileges() {
    let socket = Socket::new();
    let me = std::env::current_exe().unwrap();
    let mut child = socket.run(Command::new(&me).env(LEAVE, "1"));
    child.0.wait().unwrap();
    let stream = socket.accept(&mut child);
    let programs = programs(&[(&me, r#"["capture"]"#)]);
    assert_eq!(privilege::identify(&stream, &programs), []);
}

// Settings.

fn layers(dir: &tempfile::TempDir, text: &str) -> (Layers, PathBuf) {
    let path = dir.path().join("config.toml");
    write_atomic(&path, text).unwrap();
    let paths = vec![path.clone()];
    (Layers { paths }, path)
}

#[test]
fn a_user_layer_adds_and_removes_single_programs() {
    let dir = tempfile::tempdir().unwrap();
    let (layers, _) = layers(
        &dir,
        "[privileged]\n\"/opt/bar\" = [\"windows\", \"outputs\"]\n\"/usr/bin/grim\" = []\n",
    );
    let loaded = Settings::load(&layers).unwrap();
    assert_eq!(loaded.warnings, [] as [String; 0]);
    let mut expected = Settings::builtin().privileged;
    assert_eq!(expected.len(), 10);
    expected.extend(programs(&[
        (Path::new("/opt/bar"), r#"["windows", "outputs"]"#),
        (Path::new("/usr/bin/grim"), "[]"),
    ]));
    assert_eq!(loaded.value.privileged, expected);
    assert_eq!(expected.len(), 11, "grim's entry was replaced");
}

#[test]
fn unknown_groups_and_relative_paths_are_refused_with_their_line() {
    for (entry, problem) in [
        ("\"/opt/bar\" = [\"everything\"]", "everything"),
        ("\"bin/bar\" = [\"windows\"]", "absolute"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (layers, path) = layers(&dir, &format!("[privileged]\n\n{entry}\n"));
        let error = Settings::load(&layers).unwrap_err();
        assert_eq!(error.path.as_ref(), Some(&path));
        assert_eq!(error.position.map(|p| p.0), Some(3), "{error}");
        assert!(error.message.contains(problem), "{error}");
    }
}

#[test]
fn an_empty_list_gives_nothing() {
    let mut f = Fixture::new(&["1280x800"]);
    let me = std::env::current_exe().unwrap();
    f.state.settings.privileged = programs(&[(&me, "[]")]);
    assert_eq!(own_groups(&mut f), []);
}

#[test]
fn changed_settings_apply_to_new_connections_only() {
    let me = std::env::current_exe().unwrap();
    let entry = |groups: &str| format!("[privileged]\n{:?} = {groups}\n", me.to_str().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let (layers, path) = layers(&dir, &entry(r#"["capture"]"#));
    let mut f = Fixture::with_options(
        &["1280x800"],
        Options {
            config: Some(layers),
            ..Default::default()
        },
    );
    let (server, _client) = UnixStream::pair().unwrap();
    let old = f.state.accept_client(server).expect("client");
    assert_eq!(groups(&old), [Group::Capture]);

    let before = f.state.settings.privileged.clone();
    write_atomic(&path, &entry(r#"["lock"]"#)).unwrap();
    assert!(
        f.pump_until(WAIT, |s| s.settings.privileged != before),
        "reloaded"
    );
    assert_eq!(groups(&old), [Group::Capture], "unchanged");
    assert_eq!(own_groups(&mut f), [Group::Lock]);
}
