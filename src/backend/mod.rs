// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Backends: winit (nested development), headless (automated tests), and KMS
//! (Phase 1 M4).

pub mod headless;
pub mod winit;

use smithay::backend::allocator::dmabuf::Dmabuf;

pub enum Backend {
    /// Before a backend is set up, and while one is temporarily taken out of
    /// the state to render.
    None,
    Winit(Box<winit::WinitBackend>),
    Headless(Box<headless::HeadlessBackend>),
}

impl Backend {
    pub fn schedule_redraw(&mut self) {
        match self {
            Backend::Winit(b) => b.schedule_redraw(),
            // The headless timer (or a test) renders when `needs_redraw` is set.
            Backend::Headless(_) | Backend::None => {}
        }
    }

    pub fn import_dmabuf(&mut self, dmabuf: &Dmabuf) -> bool {
        match self {
            Backend::Winit(b) => b.import_dmabuf(dmabuf),
            Backend::Headless(_) | Backend::None => false,
        }
    }

    pub fn headless(&mut self) -> Option<&mut headless::HeadlessBackend> {
        match self {
            Backend::Headless(b) => Some(b),
            _ => None,
        }
    }
}
