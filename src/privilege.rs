// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which protocols a client may use (`[privileged]` in
//! `resources/config.toml`, which also states the limits).
//!
//! A client is known by its executable: the file itself (device and inode),
//! not its path, because a sandbox can put any program at any path. It is
//! checked once, when it connects. Clients that connect through a security
//! context (`wp_security_context_v1`) are sandboxed: they never have
//! privileges, whatever their executable.

use std::{
    collections::BTreeMap,
    convert::Infallible,
    ffi::c_int,
    fs, io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::MetadataExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::Deserialize;
use smithay::{
    reexports::{
        calloop::{self, EventSource, Poll, PostAction, Readiness, Token, TokenFactory},
        wayland_server::Client,
    },
    wayland::security_context::{SecurityContext, SecurityContextHandler, SecurityContextListenerSource},
};

use crate::state::{ClientState, Reika};

/// Protocols that need a privilege.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Group {
    /// Listing and controlling windows.
    Windows,
    /// Capturing outputs and windows.
    Capture,
    /// Arranging outputs and turning them off.
    Outputs,
    /// Locking the session.
    Lock,
}

impl Group {
    pub const ALL: [Group; 4] = [Group::Windows, Group::Capture, Group::Outputs, Group::Lock];
}

/// What a client may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trust {
    /// Connected through a security context.
    Sandboxed,
    /// Connected directly, with these groups.
    Direct(Vec<Group>),
}

impl Default for Trust {
    fn default() -> Trust {
        Trust::Direct(Vec::new())
    }
}

/// A program in the settings: an absolute path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(try_from = "String")]
pub struct Program(PathBuf);

impl TryFrom<String> for Program {
    type Error = String;

    fn try_from(path: String) -> Result<Program, String> {
        if Path::new(&path).is_absolute() {
            Ok(Program(path.into()))
        } else {
            Err(format!("{path:?} is not an absolute path"))
        }
    }
}

/// The `[privileged]` table.
pub type Programs = BTreeMap<Program, Vec<Group>>;

/// Whether the client has a group. Xwayland, whose client data is
/// Smithay's, has none.
pub fn has(client: &Client, group: Group) -> bool {
    client
        .get_data::<ClientState>()
        .is_some_and(|c| matches!(&c.trust, Trust::Direct(groups) if groups.contains(&group)))
}

/// Whether the client may use the protocols sandboxed clients do not see.
/// Xwayland needs none of them.
pub fn unsandboxed(client: &Client) -> bool {
    client
        .get_data::<ClientState>()
        .is_some_and(|c| matches!(c.trust, Trust::Direct(_)))
}

/// The groups of the program at the other end of a connection; none when
/// any step fails.
pub fn identify(stream: &UnixStream, programs: &Programs) -> Vec<Group> {
    match peer_groups(stream, programs) {
        Ok(groups) => groups,
        Err(e) => {
            tracing::debug!("a client could not be identified; it has no privileges: {e}");
            Vec::new()
        }
    }
}

fn peer_groups(stream: &UnixStream, programs: &Programs) -> io::Result<Vec<Group>> {
    // Both describe the process that connected.
    let pidfd = peer_pidfd(stream)?;
    let pid = peer_pid(stream)?;
    let exe = format!("/proc/{pid}/exe");
    let file = fs::metadata(&exe)?;
    let name = fs::read_link(&exe)?;
    // Alive after `exe` was read, so `pid` was this process all along.
    if !alive(&pidfd)? {
        return Err(io::Error::other(format!("process {pid} has ended")));
    }

    let mut groups = Vec::new();
    for (Program(path), listed) in programs {
        if listed.is_empty() {
            continue;
        }
        if fs::metadata(path).is_ok_and(|m| (m.dev(), m.ino()) == (file.dev(), file.ino())) {
            for group in listed {
                if !groups.contains(group) {
                    groups.push(*group);
                }
            }
        } else if same_name(&name, path) {
            tracing::warn!(
                pid,
                program = %path.display(),
                "no privileges from this entry: the client is not running the file now at that path \
                 (restart the program if it was updated)"
            );
        }
    }
    if !groups.is_empty() {
        tracing::info!(pid, program = %name.display(), ?groups, "privileged client");
    }
    Ok(groups)
}

/// Whether `/proc/PID/exe` reads as a listed path. Only for the log: the
/// name proves nothing.
fn same_name(name: &Path, listed: &Path) -> bool {
    let name = name.as_os_str().as_bytes();
    let name = name.strip_suffix(b" (deleted)").unwrap_or(name);
    let listed = fs::canonicalize(listed).unwrap_or_else(|_| listed.to_path_buf());
    name == listed.as_os_str().as_bytes()
}

fn peer_pid(stream: &UnixStream) -> io::Result<libc::pid_t> {
    let none = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    // Safety: SO_PEERCRED fills in a `ucred`.
    let cred = unsafe { socket_option(stream, libc::SO_PEERCRED, none) }?;
    // 0: the process is outside this PID namespace.
    if cred.pid > 0 {
        Ok(cred.pid)
    } else {
        Err(io::Error::other("the process has no PID here"))
    }
}

/// A descriptor for the process that connected. Unlike its PID, it never
/// comes to mean another process.
fn peer_pidfd(stream: &UnixStream) -> io::Result<OwnedFd> {
    // Safety: SO_PEERPIDFD fills in a descriptor.
    let fd: c_int = unsafe { socket_option(stream, libc::SO_PEERPIDFD, -1) }?;
    if fd < 0 {
        return Err(io::Error::other("no pidfd"));
    }
    // Safety: the kernel just made this descriptor for us; nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Reads a `SOL_SOCKET` option over `value`.
///
/// # Safety
///
/// `T` must be the type the kernel writes for `option`, valid for any bytes.
unsafe fn socket_option<T>(stream: &UnixStream, option: c_int, mut value: T) -> io::Result<T> {
    let size = size_of::<T>() as libc::socklen_t;
    let mut len = size;
    // Safety: `value` has room for `len` bytes, and the caller vouches for its type.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            option,
            (&raw mut value).cast(),
            &mut len,
        )
    };
    match result {
        0 if len == size => Ok(value),
        0 => Err(io::Error::other("unexpected socket option size")),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Whether the process is still running (a pidfd is readable once it ended).
fn alive(pidfd: &OwnedFd) -> io::Result<bool> {
    let mut poll = libc::pollfd {
        fd: pidfd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // Safety: one valid `pollfd`; a zero timeout does not block.
    match unsafe { libc::poll(&mut poll, 1, 0) } {
        -1 => Err(io::Error::last_os_error()),
        n => Ok(n == 0),
    }
}

impl Reika {
    /// Adds a client that connected to the compositor's own socket.
    pub fn accept_client(&mut self, stream: UnixStream) -> Option<Client> {
        let groups = if self.options.privilege_all {
            Group::ALL.to_vec()
        } else {
            identify(&stream, &self.settings.privileged)
        };
        self.insert_client(stream, Trust::Direct(groups))
    }

    /// Adds a client with the given trust.
    pub fn insert_client(&mut self, stream: UnixStream, trust: Trust) -> Option<Client> {
        let data = ClientState {
            trust,
            ..Default::default()
        };
        match self.display_handle.insert_client(stream, Arc::new(data)) {
            Ok(client) => Some(client),
            Err(e) => {
                tracing::warn!("rejected a client: {e}");
                None
            }
        }
    }
}

impl SecurityContextHandler for Reika {
    fn context_created(&mut self, source: SecurityContextListenerSource, context: SecurityContext) {
        tracing::info!(
            engine = context.sandbox_engine,
            app_id = context.app_id,
            instance = context.instance_id,
            "security context"
        );
        let inserted = self
            .loop_handle
            .insert_source(ContextListener(source), |stream, _, state| {
                state.insert_client(stream, Trust::Sandboxed);
            });
        if let Err(e) = inserted {
            tracing::warn!("security context: cannot listen: {e}");
        }
    }
}

/// Smithay's listener, removed when it fails. Its descriptors come from a
/// client, and an error from a source ends the event loop: one that is not
/// a listening socket would end the session.
struct ContextListener(SecurityContextListenerSource);

impl EventSource for ContextListener {
    type Event = UnixStream;
    type Metadata = ();
    type Ret = ();
    type Error = Infallible;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        callback: F,
    ) -> Result<PostAction, Infallible>
    where
        F: FnMut(UnixStream, &mut ()),
    {
        Ok(self
            .0
            .process_events(readiness, token, callback)
            .unwrap_or_else(|e| {
                tracing::warn!("security context: {e}; it takes no more connections");
                PostAction::Remove
            }))
    }

    fn register(&mut self, poll: &mut Poll, tokens: &mut TokenFactory) -> calloop::Result<()> {
        self.0.register(poll, tokens)
    }

    fn reregister(&mut self, poll: &mut Poll, tokens: &mut TokenFactory) -> calloop::Result<()> {
        self.0.reregister(poll, tokens)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.0.unregister(poll)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pidfd_shows_that_its_process_ended() {
        let mut child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        // Safety: pidfd_open returns a new descriptor, checked below.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0) };
        assert!(fd >= 0, "{}", io::Error::last_os_error());
        let pidfd = unsafe { OwnedFd::from_raw_fd(fd as c_int) };
        assert!(alive(&pidfd).unwrap());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!alive(&pidfd).unwrap());
    }

    #[test]
    fn names_for_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let (file, link) = (dir.join("program"), dir.join("link"));
        fs::write(&file, "").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let deleted = PathBuf::from(format!("{} (deleted)", file.display()));
        assert!(same_name(&file, &link), "through a link");
        assert!(same_name(&deleted, &file), "updated while running");
        assert!(!same_name(&dir.join("other"), &file));
    }
}
