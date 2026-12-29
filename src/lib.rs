// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reika DE's Wayland compositor.

pub mod backend;
pub mod capture;
pub mod color;
pub mod config;
pub mod cursor;
pub mod decoration;
pub mod displays;
pub mod focus;
pub mod idle;
pub mod input;
pub mod limits;
pub mod listener;
pub mod lock;
pub mod logging;
pub mod night_light;
pub mod outputs;
pub mod pointer;
pub mod power;
pub mod presentation;
pub mod priority;
pub mod privilege;
pub mod render;
pub mod screenshot;
pub mod script;
pub mod session;
pub mod shell;
pub mod signals;
pub mod state;
pub mod theme;
pub mod touch;
mod wayland;
pub mod xwayland;

pub use reika_config;
pub use state::{Options, Reika};
