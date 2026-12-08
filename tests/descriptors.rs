// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Running out of file descriptors.
//!
//! The limit applies to a whole process, so it is only ever lowered in a
//! child process: the compositor itself, or this test program run again.

mod common;

use std::{
    fs,
    io::{self, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use common::*;
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    protocol::wl_registry::{self, WlRegistry},
};
use wayland_protocols::wp::security_context::v1::client::wp_security_context_manager_v1::WpSecurityContextManagerV1;

const WAIT: Duration = Duration::from_secs(10);

/// Set in a child process that runs one test's body.
const CHILD: &str = "REIKA_TEST_DESCRIPTORS_CHILD";

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn set_limit(soft: libc::rlim_t, hard: libc::rlim_t) -> io::Result<()> {
    let limit = libc::rlimit {
        rlim_cur: soft,
        rlim_max: hard,
    };
    // Safety: a valid `rlimit`.
    match unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

fn limited(command: &mut Command, soft: libc::rlim_t, hard: libc::rlim_t) -> &mut Command {
    // Safety: `setrlimit` is only a system call.
    unsafe { command.pre_exec(move || set_limit(soft, hard)) }
}

/// Whether this is the child process for the test `name`. Otherwise the
/// child has been run with these limits, and has passed.
fn in_child(name: &str, soft: libc::rlim_t, hard: libc::rlim_t) -> bool {
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CHILD, "1");
    let output = limited(&mut command, soft, hard).output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < WAIT, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The processor time a process has used.
fn cpu_time(pid: u32) -> Duration {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    // The fields after the name, which is in parentheses: `state` is the
    // first, `utime` and `stime` the 12th and 13th.
    let fields: Vec<&str> = stat.rsplit_once(')').unwrap().1.split_whitespace().collect();
    let ticks: u64 = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
    // Safety: no arguments to get wrong.
    let per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    Duration::from_secs_f64(ticks as f64 / per_second as f64)
}

fn open_descriptors(pid: u32) -> usize {
    fs::read_dir(format!("/proc/{pid}/fd")).unwrap().count()
}

#[derive(Default)]
struct Globals(usize);

impl Dispatch<WlRegistry, ()> for Globals {
    fn event(
        state: &mut Self,
        _: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global { .. } = event {
            state.0 += 1;
        }
    }
}

/// Connects a client, which waits until the compositor has answered it.
fn served(path: &Path) -> bool {
    let stream = UnixStream::connect(path).unwrap();
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let conn = Connection::from_socket(stream).unwrap();
        let mut queue = conn.new_event_queue::<Globals>();
        conn.display().get_registry(&queue.handle(), ());
        let mut globals = Globals::default();
        let answered = queue.roundtrip(&mut globals).is_ok() && globals.0 > 0;
        let _ = done.send(answered);
    });
    finished.recv_timeout(WAIT).unwrap_or(false)
}

#[test]
fn the_compositor_outlives_running_out_of_descriptors() {
    const LIMIT: usize = 100;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wayland-test");
    let log = dir.path().join("stderr");
    let mut command = Command::new(env!("CARGO_BIN_EXE_reika-comp"));
    command
        .args(["--backend", "headless", "--no-xwayland"])
        .args(["--output", "640x480", "--socket", "wayland-test"])
        .env("XDG_RUNTIME_DIR", dir.path())
        .env("XDG_STATE_HOME", dir.path())
        .env("REIKA_CONFIG_DIR", dir.path())
        .env("RUST_LOG", "reika_comp=info")
        .stdout(Stdio::null())
        .stderr(fs::File::create(&log).unwrap());
    let mut compositor = Running(limited(&mut command, LIMIT as _, LIMIT as _).spawn().unwrap());
    let pid = compositor.0.id();
    let log = || fs::read_to_string(&log).unwrap();
    wait_for("ready", || log().contains("ready"));

    // More than it can accept; the rest wait in the socket's queue.
    let idle: Vec<UnixStream> = (0..LIMIT + 20)
        .map(|_| UnixStream::connect(&path).unwrap())
        .collect();
    wait_for("out of descriptors", || {
        if let Some(status) = compositor.0.try_wait().unwrap() {
            panic!("the compositor exited: {status}\n{}", log());
        }
        open_descriptors(pid) == LIMIT
    });

    let before = cpu_time(pid);
    std::thread::sleep(Duration::from_secs(3));
    if let Some(status) = compositor.0.try_wait().unwrap() {
        panic!("the compositor exited: {status}\n{}", log());
    }
    let used = cpu_time(pid) - before;
    assert!(used < Duration::from_secs(1), "spinning: {used:?} in 3 s");
    let logged = |text: &str| log().matches(text).count();
    assert_eq!(logged("cannot accept clients"), 1, "{}", log());

    drop(idle);
    assert!(served(&path), "a client after the descriptors were freed");
    assert!(compositor.0.try_wait().unwrap().is_none());
    assert_eq!(logged("accepting clients again"), 1, "{}", log());
}

/// Uses every descriptor this process may still open.
fn exhaust() -> Vec<fs::File> {
    let mut files = Vec::new();
    loop {
        match fs::File::open("/dev/null") {
            Ok(file) => files.push(file),
            Err(e) if e.raw_os_error() == Some(libc::EMFILE) => return files,
            Err(e) => panic!("{e}"),
        }
    }
}

/// Runs the event loop as the compositor does. Returns its rounds.
fn run_for(f: &mut Fixture, time: Duration) -> u32 {
    let start = Instant::now();
    let mut rounds = 0;
    while let Some(left) = time.checked_sub(start.elapsed()) {
        f.event_loop.dispatch(Some(left), &mut f.state).expect("dispatch");
        f.state.after_round();
        rounds += 1;
    }
    rounds
}

fn create_context(f: &mut Fixture, c: &mut TestClient, listen: impl AsFd, close: impl AsFd) {
    let manager: WpSecurityContextManagerV1 = c.bind_global("wp_security_context_manager_v1", 1, ());
    let context = manager.create_listener(listen.as_fd(), close.as_fd(), &c.qh, ());
    context.commit();
    f.roundtrip(c);
}

#[test]
fn a_security_context_outlives_running_out_of_descriptors() {
    if !in_child("a_security_context_outlives_running_out_of_descriptors", 256, 256) {
        return;
    }
    let mut f = Fixture::new(&["640x480"]);
    let mut creator = f.client();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("socket");
    let listener = UnixListener::bind(&path).unwrap();
    let (theirs, close) = io::pipe().unwrap();
    create_context(&mut f, &mut creator, &listener, &theirs);
    // Only the compositor has them now.
    drop((listener, theirs));

    let first = UnixStream::connect(&path).unwrap();
    let second = UnixStream::connect(&path).unwrap();
    let files = exhaust();
    let rounds = run_for(&mut f, Duration::from_secs(2));
    assert!(rounds < 50, "spinning: {rounds} rounds in 2 s");

    // Accepted once there are descriptors.
    drop(files);
    run_for(&mut f, Duration::from_secs(1));
    f.connect(first);

    // Closed while there are none, and while connections wait: more than
    // the few descriptors that may be freed meanwhile.
    let waiting: Vec<UnixStream> = (0..16).map(|_| UnixStream::connect(&path).unwrap()).collect();
    let mut files = exhaust();
    run_for(&mut f, Duration::from_secs(1));
    drop(close);
    // Closing it freed one.
    files.extend(exhaust());
    run_for(&mut f, Duration::from_secs(2));
    drop(files);
    let error = UnixStream::connect(&path).expect_err("the listener is closed");
    assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
    drop((second, waiting));
}

/// A listening socket that is shut down after the context was made stays
/// readable, but has nothing to accept, ever. The context is removed rather
/// than woken again and again.
#[test]
fn a_security_context_whose_socket_was_shut_down_is_removed() {
    let mut f = Fixture::new(&["640x480"]);
    let mut creator = f.client();
    let dir = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(dir.path().join("socket")).unwrap();
    let (theirs, mut close) = io::pipe().unwrap();
    create_context(&mut f, &mut creator, &listener, &theirs);
    // Safety: the descriptor is open, and owned by `listener`.
    let shut = unsafe { libc::shutdown(listener.as_raw_fd(), libc::SHUT_RDWR) };
    assert_eq!(shut, 0, "{}", io::Error::last_os_error());
    drop((listener, theirs));

    let rounds = run_for(&mut f, Duration::from_secs(1));
    assert!(rounds < 50, "spinning: {rounds} rounds in 1 s");
    let error = close.write(&[0]).expect_err("the compositor closed its end");
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);

    // Others are still served.
    let mut other = f.client();
    f.roundtrip(&mut other);
}

/// A socket that does not listen is refused when the context is made: the
/// creator gets a protocol error, and the compositor keeps nothing of it.
/// (Before Smithay checked this, such a socket failed only later, which a
/// shortage of descriptors could hide for a while.)
#[test]
fn a_security_context_that_does_not_listen_is_refused() {
    let mut f = Fixture::new(&["640x480"]);
    let mut creator = f.client();
    let (socket, _peer) = UnixStream::pair().unwrap();
    let (theirs, mut close) = io::pipe().unwrap();
    let manager: WpSecurityContextManagerV1 = creator.bind_global("wp_security_context_manager_v1", 1, ());
    let context = manager.create_listener(socket.as_fd(), theirs.as_fd(), &creator.qh, ());
    context.commit();
    creator.conn.flush().unwrap();
    drop((socket, theirs));
    for _ in 0..20 {
        f.dispatch();
        if let Some(guard) = creator.queue.prepare_read() {
            let _ = guard.read();
        }
    }
    let error = creator.conn.protocol_error().expect("a protocol error");
    assert_eq!(error.object_interface, "wp_security_context_manager_v1");
    assert_eq!(error.code, 1, "invalid_listen_fd");
    let error = close.write(&[0]).expect_err("the compositor closed its end");
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);

    // Others are still served.
    let mut other = f.client();
    f.roundtrip(&mut other);
}

#[test]
fn programs_start_with_the_original_limit() {
    const SOFT: u64 = 512;
    const HARD: u64 = 2048;
    if !in_child("programs_start_with_the_original_limit", SOFT, HARD) {
        return;
    }
    let limits = |pid: &str| {
        let text = fs::read_to_string(format!("/proc/{pid}/limits")).unwrap();
        let line = text.lines().find(|l| l.starts_with("Max open files")).unwrap();
        let mut numbers = line.split_whitespace().filter_map(|w| w.parse::<u64>().ok());
        (numbers.next().unwrap(), numbers.next().unwrap())
    };
    // If this fails, the log says what went wrong (the only test in this
    // process, whose output is shown then).
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(io::stderr)
        .init();
    assert_eq!(limits("self"), (SOFT, HARD));
    reika_comp::limits::raise();
    assert_eq!(limits("self"), (HARD, HARD));

    // A stand-in for Xwayland: the real one raises its own limit.
    let dir = tempfile::tempdir().unwrap();
    let write_limits = |file: &Path| format!("(ulimit -Sn; ulimit -Hn) > '{}'", file.display());
    let xwayland = dir.path().join("Xwayland");
    let xwayland_limits = dir.path().join("xwayland-limits");
    let script = format!("#!/bin/sh\n{}\n", write_limits(&xwayland_limits));
    fs::write(&xwayland, script).unwrap();
    fs::set_permissions(&xwayland, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var("PATH").unwrap();
    // Safety: the only test in this process, before anything else runs.
    unsafe { std::env::set_var("PATH", format!("{}:{path}", dir.path().display())) };

    let mut f = Fixture::new(&["640x480"]);
    // Nothing runs the event loop here, so only an error calls this.
    let failed = std::rc::Rc::new(std::cell::Cell::new(false));
    let set_failed = failed.clone();
    reika_comp::xwayland::start(&mut f.state, move |_, _| set_failed.set(true));
    assert!(!failed.get(), "Xwayland's stand-in did not start (see the log)");
    let program_limits = dir.path().join("program-limits");
    f.state.spawn(&write_limits(&program_limits));
    let expected = format!("{SOFT}\n{HARD}\n");
    for file in [&xwayland_limits, &program_limits] {
        let start = Instant::now();
        loop {
            let text = fs::read_to_string(file);
            if text.as_ref().is_ok_and(|text| *text == expected) {
                break;
            }
            let late = start.elapsed() >= WAIT;
            assert!(!late, "{file:?} has {text:?}, not {expected:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(limits("self"), (HARD, HARD), "still raised");
}
