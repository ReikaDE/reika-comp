// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Logs go to stderr and to `$XDG_STATE_HOME/reika/comp.log`; the previous
//! run's log is kept as `comp.log.old`. (The previous attempt logged to
//! stdout behind the console, so a console start showed nothing.)

use std::{fs::File, path::PathBuf, sync::Mutex};

use tracing_subscriber::{EnvFilter, fmt, prelude::*};

pub fn init() -> Option<PathBuf> {
    let filter = || EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let stderr = fmt::layer().with_writer(std::io::stderr).with_filter(filter());

    let path = log_path();
    let file = path.as_ref().and_then(|path| {
        std::fs::create_dir_all(path.parent()?).ok()?;
        let _ = std::fs::rename(path, path.with_extension("log.old"));
        File::create(path).ok()
    });
    let file_layer = file.map(|f| {
        fmt::layer()
            .with_ansi(false)
            .with_writer(Mutex::new(f))
            .with_filter(filter())
    });

    tracing_subscriber::registry()
        .with(stderr)
        .with(file_layer)
        .init();
    path
}

fn log_path() -> Option<PathBuf> {
    Some(state_dir()?.join("comp.log"))
}

/// `$XDG_STATE_HOME/reika`, else `~/.local/state/reika`.
pub fn state_dir() -> Option<PathBuf> {
    let env = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let state = env("XDG_STATE_HOME").or_else(|| env("HOME").map(|h| h.join(".local/state")))?;
    Some(state.join("reika"))
}
