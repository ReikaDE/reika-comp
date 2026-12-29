// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The permission to draw before other programs.
//!
//! The kernel hands the GPU its work in the order it was sent, so each frame
//! would wait for what a slow game has sent before. amdgpu lets a program go
//! first only with `CAP_SYS_NICE`. The package gives it to the program file as
//! permitted but not effective, so the program also starts where nobody may
//! have it, such as in a container. It is effective only while the drawing
//! context is made, and given up before anything else is started.

use std::io;

const CAP_SYS_NICE: u32 = 23;

#[repr(C)]
struct Header {
    version: u32,
    pid: libc::c_int,
}

/// One half of the 64 capabilities.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Half {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

type Capabilities = [Half; 2];

/// Version 3, of this thread.
fn header() -> Header {
    Header {
        version: 0x2008_0522,
        pid: 0,
    }
}

fn result(code: libc::c_long) -> io::Result<()> {
    match code {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

fn get() -> io::Result<Capabilities> {
    let mut capabilities = Capabilities::default();
    // Safety: version 3 reads the header and fills in two halves.
    result(unsafe { libc::syscall(libc::SYS_capget, &mut header(), capabilities.as_mut_ptr()) })?;
    Ok(capabilities)
}

fn set(capabilities: &Capabilities) -> io::Result<()> {
    // Safety: version 3 reads the header and two halves.
    result(unsafe { libc::syscall(libc::SYS_capset, &mut header(), capabilities.as_ptr()) })
}

/// Runs `f` with the permission, if the program file has it. Also says
/// whether it did: drivers go on without it, and do not say so.
pub fn with<T>(f: impl FnOnce() -> T) -> (T, bool) {
    let bit = 1 << CAP_SYS_NICE;
    let Some(before) = get().ok().filter(|c| c[0].permitted & bit != 0) else {
        return (f(), false);
    };
    let mut raised = before;
    raised[0].effective |= bit;
    if let Err(e) = set(&raised) {
        tracing::warn!("cannot use the permission to draw first: {e}");
        return (f(), false);
    }
    let value = f();
    if let Err(e) = set(&before) {
        tracing::warn!("cannot put the permission to draw first back: {e}");
    }
    (value, true)
}

/// Gives the permission up for good.
///
/// The kernel also closes a program with one off from the user's other
/// programs: they cannot see what it is, and it leaves no core dump. That
/// ends here too.
pub fn give_up() {
    let bit = 1 << CAP_SYS_NICE;
    let Ok(mut capabilities) = get() else { return };
    // Not for root, whose are not from the program file.
    // Safety: only asks for a number.
    if capabilities[0].permitted & bit == 0 || unsafe { libc::geteuid() } == 0 {
        return;
    }
    for set in [
        &mut capabilities[0].effective,
        &mut capabilities[0].permitted,
        &mut capabilities[0].inheritable,
    ] {
        *set &= !bit;
    }
    // Safety: only sets a flag of this process.
    let opened = || result(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 1, 0, 0, 0) }.into());
    if let Err(e) = set(&capabilities).and_then(|()| opened()) {
        tracing::warn!("cannot give up the permission to draw first: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests have no such permission, or all of them (root).
    #[test]
    fn nothing_changes_without_the_permission() {
        let before = get().unwrap();
        let permitted = before[0].permitted & (1 << CAP_SYS_NICE) != 0;
        assert_eq!(with(|| 5), (5, permitted));
        assert_eq!(get().unwrap(), before);
    }
}
