// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! SIGTERM, SIGINT, and SIGHUP end the compositor cleanly. Each test runs
//! the compositor itself, on the headless backend.

use std::{
    fs, io,
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(10);
const SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < WAIT, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn kill(pid: i32, signal: libc::c_int) {
    // Safety: only sends a signal, to a process this test started.
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
}

/// Blocks the signals, as whatever starts the compositor may have done.
fn block_signals() -> io::Result<()> {
    // Safety: `mask` is set up before it is used.
    unsafe {
        let mut mask: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        for signal in SIGNALS {
            libc::sigaddset(&mut mask, signal);
        }
        match libc::pthread_sigmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut()) {
            0 => Ok(()),
            e => Err(io::Error::from_raw_os_error(e)),
        }
    }
}

#[test]
fn signals_end_the_compositor_cleanly() {
    for signal in SIGNALS {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("stderr");
        let pid_file = dir.path().join("pid");
        let mut command = Command::new(env!("CARGO_BIN_EXE_reika-comp"));
        command
            .args(["--backend", "headless", "--no-xwayland", "--output", "640x480"])
            .args(["--socket", "wayland-test", "-c"])
            // The shell's PID becomes the program's.
            .arg(format!("echo $$ > '{}'; exec sleep 60", pid_file.display()))
            .env("XDG_RUNTIME_DIR", dir.path())
            .env("XDG_STATE_HOME", dir.path())
            .env("REIKA_CONFIG_DIR", dir.path())
            .env("RUST_LOG", "reika_comp=info")
            .stdout(Stdio::null())
            .stderr(fs::File::create(&log).unwrap());
        // Safety: only calls that are allowed after a fork.
        unsafe { command.pre_exec(block_signals) };
        let mut compositor = Running(command.spawn().unwrap());
        let mut program = 0;
        wait_for("the program", || {
            let pid = fs::read_to_string(&pid_file).unwrap_or_default();
            program = pid.trim().parse().unwrap_or(0);
            let name = fs::read_to_string(format!("/proc/{program}/comm"));
            name.is_ok_and(|n| n.trim() == "sleep")
        });

        kill(compositor.0.id() as i32, signal);
        let mut status = None;
        wait_for("the compositor to exit", || {
            status = compositor.0.try_wait().unwrap();
            status.is_some()
        });
        let log = fs::read_to_string(&log).unwrap();
        assert_eq!(status.unwrap().code(), Some(0), "{signal}:\n{log}");
        assert!(log.contains("ending on a signal"), "{log}");
        assert!(log.contains("reika-comp exiting"), "{log}");

        // The program does not block or ignore it.
        kill(program, libc::SIGTERM);
        wait_for("the program to end", || {
            let stat = fs::read_to_string(format!("/proc/{program}/stat")).unwrap_or_default();
            // Gone, or not yet collected.
            stat.rsplit_once(") ")
                .is_none_or(|(_, state)| state.starts_with('Z'))
        });
    }
}
