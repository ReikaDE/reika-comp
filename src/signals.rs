// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! SIGTERM, SIGINT, and SIGHUP end the compositor cleanly, so the display
//! state is restored.
//!
//! A handler writes to a pipe that the event loop reads. Programs the
//! compositor starts (Xwayland too) get the default action for these
//! signals; blocking them for a signalfd would leave them blocked there
//! (previous attempt: started programs ignored SIGTERM).

use std::{
    ffi::c_int,
    io::{self, Read},
    os::fd::{AsRawFd, IntoRawFd},
    sync::atomic::{AtomicI32, Ordering},
};

use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction, generic::Generic};

use crate::state::Reika;

const SIGNALS: [(c_int, &str); 3] = [
    (libc::SIGTERM, "SIGTERM"),
    (libc::SIGINT, "SIGINT"),
    (libc::SIGHUP, "SIGHUP"),
];

/// The pipe's writing end, never closed once it is set.
static PIPE: AtomicI32 = AtomicI32::new(-1);

/// Only does what a signal handler may: write, and leave `errno` alone.
extern "C" fn handle_signal(signal: c_int) {
    let byte = signal as u8;
    // Safety: `errno` is this thread's own, and `byte` lives through the
    // write. A full pipe already wakes the event loop.
    unsafe {
        let errno = *libc::__errno_location();
        libc::write(PIPE.load(Ordering::Relaxed), (&raw const byte).cast(), 1);
        *libc::__errno_location() = errno;
    }
}

/// Stops the event loop when one of the signals arrives.
pub fn init(handle: &LoopHandle<'static, Reika>) -> io::Result<()> {
    // Both ends are closed in programs the compositor starts.
    let (reader, writer) = io::pipe()?;
    // Safety: plain flag changes on a descriptor this function owns.
    let set = unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
    if set < 0 {
        return Err(io::Error::last_os_error());
    }
    handle
        .insert_source(
            Generic::new(reader, Interest::READ, Mode::Level),
            |_, reader, state| {
                let mut byte = [0];
                // Safety: the reader is not dropped while the source exists.
                if let Ok(1) = unsafe { reader.get_mut() }.read(&mut byte) {
                    let name = SIGNALS.iter().find(|(s, _)| *s == c_int::from(byte[0]));
                    tracing::info!(signal = name.map(|(_, n)| n), "ending on a signal");
                    state.loop_signal.stop();
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| io::Error::other(e.to_string()))?;
    PIPE.store(writer.into_raw_fd(), Ordering::Relaxed);

    // Safety: `action` and `mask` are fully set up before they are used, and
    // the handler only does what a handler may.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handle_signal as extern "C" fn(c_int) as usize;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        let mut mask: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        for (signal, _) in SIGNALS {
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
            libc::sigaddset(&mut mask, signal);
        }
        // Whatever started the compositor may have blocked them.
        match libc::pthread_sigmask(libc::SIG_UNBLOCK, &mask, std::ptr::null_mut()) {
            0 => Ok(()),
            e => Err(io::Error::from_raw_os_error(e)),
        }
    }
}
