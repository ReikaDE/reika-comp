// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Listening sockets that outlive errors.
//!
//! An error from an event source ends the event loop, and with it the
//! session, so errors stop here. Accepting fails without a free file
//! descriptor, while the connection stays in the queue and the socket stays
//! readable: carrying on at once would spin.
//!
//! A listening socket that was shut down stays readable too, with nothing to
//! accept, ever: on Linux it polls as `POLLIN|POLLHUP`, and `accept` returns
//! `EAGAIN`. The event loop reports no hang-up, so a few such wake-ups in a
//! row count as an error.

use std::{
    convert::Infallible,
    io,
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

use smithay::reexports::calloop::{
    self, EventSource, Poll, PostAction, Readiness, Token, TokenFactory,
    timer::{TimeoutAction, Timer},
};

/// How long a socket is left alone after an error.
const PAUSE: Duration = Duration::from_millis(500);

/// The shortest time between two warnings about the same socket.
const WARN_INTERVAL: Duration = Duration::from_secs(60);

/// Wake-ups in a row that accept nothing before the socket counts as dead.
/// A connection waits in the queue until it is accepted, even one closed by
/// its client, so a working socket wakes empty at most by chance.
const IDLE_LIMIT: u32 = 3;

/// For a socket that wakes the event loop but has nothing to accept.
fn dead() -> io::Error {
    io::Error::other("the socket was shut down")
}

/// Whether accepting may work later: the process, the system or the kernel
/// has run out of something. Other errors are about the socket itself.
pub fn is_shortage(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM)
    )
}

/// A source of connections that pauses when accepting fails, then tries
/// again; or, after some errors, is removed.
pub struct Listener<S> {
    source: S,
    /// For the log.
    name: &'static str,
    /// Whether to pause after this error, not remove the source.
    keep: fn(&io::Error) -> bool,
    /// The last attempt failed.
    failed: bool,
    /// Wake-ups in a row that accepted nothing.
    idle: u32,
    paused: bool,
    /// Registered in place of `source` during a pause.
    timer: Option<Timer>,
    warned: Option<Instant>,
    /// The log says that accepting fails, and not yet that it works again.
    reported: bool,
}

impl<S> Listener<S> {
    pub fn new(source: S, name: &'static str, keep: fn(&io::Error) -> bool) -> Listener<S> {
        Listener {
            source,
            name,
            keep,
            failed: false,
            idle: 0,
            paused: false,
            timer: None,
            warned: None,
            reported: false,
        }
    }

    fn warn(&mut self, e: &dyn std::fmt::Display) {
        if self.warned.is_none_or(|t| t.elapsed() >= WARN_INTERVAL) {
            tracing::warn!("{}: cannot accept clients for now: {e}", self.name);
            self.warned = Some(Instant::now());
            self.reported = true;
        }
    }

    fn register_timer(&mut self, poll: &mut Poll, tokens: &mut TokenFactory) -> calloop::Result<()> {
        self.timer
            .insert(Timer::from_duration(PAUSE))
            .register(poll, tokens)
    }
}

impl<S> EventSource for Listener<S>
where
    S: EventSource<Event = UnixStream, Metadata = (), Ret = (), Error = io::Error>,
{
    type Event = UnixStream;
    type Metadata = ();
    type Ret = ();
    type Error = Infallible;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> Result<PostAction, Infallible>
    where
        F: FnMut(UnixStream, &mut ()),
    {
        if let Some(timer) = &mut self.timer {
            let mut over = false;
            // A timer reports no errors.
            let _ = timer.process_events(readiness, token, |_, _| {
                over = true;
                TimeoutAction::Drop
            });
            if !over {
                return Ok(PostAction::Continue);
            }
            self.paused = false;
            return Ok(PostAction::Reregister);
        }

        let mut accepted = false;
        let result = self.source.process_events(readiness, token, |stream, data| {
            accepted = true;
            callback(stream, data);
        });
        let result = match result {
            Ok(PostAction::Continue) if !accepted && readiness.readable => {
                self.idle += 1;
                if self.idle < IDLE_LIMIT {
                    Ok(PostAction::Continue)
                } else {
                    self.idle = 0;
                    Err(dead())
                }
            }
            other => {
                self.idle = 0;
                other
            }
        };
        match result {
            Ok(action) => {
                self.failed = false;
                if accepted && std::mem::take(&mut self.reported) {
                    tracing::info!("{}: accepting clients again", self.name);
                }
                Ok(action)
            }
            Err(e) if !(self.keep)(&e) => {
                tracing::warn!("{}: {e}; it takes no more connections", self.name);
                Ok(PostAction::Remove)
            }
            // A pause discards the source's other events of this round: for
            // a security context, that it was closed. The second failure in
            // a row comes a round later, when they have been handled.
            Err(_) if !self.failed => {
                self.failed = true;
                Ok(PostAction::Continue)
            }
            Err(e) => {
                self.warn(&e);
                self.failed = false;
                self.paused = true;
                Ok(PostAction::Reregister)
            }
        }
    }

    fn register(&mut self, poll: &mut Poll, tokens: &mut TokenFactory) -> calloop::Result<()> {
        if self.paused {
            self.register_timer(poll, tokens)
        } else {
            self.source.register(poll, tokens)
        }
    }

    /// Also enters and leaves a pause.
    fn reregister(&mut self, poll: &mut Poll, tokens: &mut TokenFactory) -> calloop::Result<()> {
        self.unregister(poll)?;
        if !self.paused {
            let Err(e) = self.source.register(poll, tokens) else {
                return Ok(());
            };
            // The kernel may be short of memory too.
            self.warn(&e);
            self.paused = true;
        }
        self.register_timer(poll, tokens)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        match self.timer.take() {
            Some(mut timer) => timer.unregister(poll),
            None => self.source.unregister(poll),
        }
    }
}
