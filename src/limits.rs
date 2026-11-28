// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The limit on open file descriptors.
//!
//! The usual soft limit, 1024, is low for a compositor: every client and
//! every buffer it shares takes descriptors. It is that low for programs
//! that use `select`, which cannot handle higher descriptors, so programs
//! the compositor starts get the original limit back.

use std::{io, os::unix::process::CommandExt, process::Command, sync::OnceLock};

/// The limit before `raise` changed it.
static ORIGINAL: OnceLock<libc::rlimit> = OnceLock::new();

fn get() -> io::Result<libc::rlimit> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // Safety: `limit` is valid for the call to fill in.
    match unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } {
        0 => Ok(limit),
        _ => Err(io::Error::last_os_error()),
    }
}

fn set(limit: &libc::rlimit) -> io::Result<()> {
    // Safety: a valid `rlimit`.
    match unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, limit) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Raises the soft limit to the hard limit, for the whole process.
pub fn raise() {
    let raised = get().and_then(|original| {
        if original.rlim_cur < original.rlim_max {
            set(&libc::rlimit {
                rlim_cur: original.rlim_max,
                ..original
            })?;
            let _ = ORIGINAL.set(original);
            tracing::info!(
                from = original.rlim_cur,
                to = original.rlim_max,
                "raised the file descriptor limit"
            );
        }
        Ok(())
    });
    if let Err(e) = raised {
        tracing::warn!("cannot raise the file descriptor limit: {e}");
    }
}

/// Makes a program start with the original limit.
pub fn restore_in(command: &mut Command) -> &mut Command {
    if let Some(original) = ORIGINAL.get() {
        // Safety: `setrlimit` is only a system call, and an error from
        // `last_os_error` does not allocate.
        unsafe { command.pre_exec(|| set(original)) };
    }
    command
}

/// Runs `f`, which starts a program in a way `restore_in` cannot reach,
/// with the original limit. Meanwhile the whole process has it: descriptors
/// already open stay open, but with that many, new ones are refused.
pub fn with_original<T>(f: impl FnOnce() -> T) -> T {
    let Some(original) = ORIGINAL.get() else {
        return f();
    };
    let raised = get();
    if let Err(e) = set(original) {
        tracing::warn!("cannot restore the file descriptor limit: {e}");
    }
    let result = f();
    if let Err(e) = raised.and_then(|raised| set(&raised)) {
        tracing::warn!("cannot raise the file descriptor limit again: {e}");
    }
    result
}
