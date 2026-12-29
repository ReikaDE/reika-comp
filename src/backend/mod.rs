// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Backends: winit (nested development), headless (automated tests), and KMS
//! (the hardware, from a text console).

pub mod devices;
mod edid;
pub mod headless;
pub mod kms;
pub mod modes;
mod pacing;
pub mod winit;

use smithay::backend::{allocator::dmabuf::Dmabuf, renderer::gles::GlesRenderer};

pub enum Backend {
    /// Before a backend is set up, and while one is temporarily taken out of
    /// the state to render.
    None,
    Winit(Box<winit::WinitBackend>),
    Headless(Box<headless::HeadlessBackend>),
    Kms(Box<kms::KmsBackend>),
}

impl Backend {
    /// Asks for a new frame. True when the backend took the request (KMS
    /// marks its outputs); the others render while `needs_redraw` is set.
    pub fn schedule_redraw(
        &mut self,
        handle: &smithay::reexports::calloop::LoopHandle<'static, crate::Reika>,
    ) -> bool {
        match self {
            Backend::Winit(b) => {
                b.schedule_redraw();
                false
            }
            Backend::Kms(b) => {
                b.schedule_redraw(handle);
                true
            }
            // The headless timer (or a test) renders when `needs_redraw` is set.
            Backend::Headless(_) | Backend::None => false,
        }
    }

    /// Sets the outputs' color curve, where it is not set yet. Only real
    /// monitors have one.
    pub fn show_curve(&mut self, curve: crate::night_light::Curve) {
        if let Backend::Kms(b) = self {
            b.show_curve(curve);
        }
    }

    /// Gives the hardware back before the compositor exits.
    pub fn shutdown(&mut self, handle: &smithay::reexports::calloop::LoopHandle<'static, crate::Reika>) {
        if let Backend::Kms(b) = self {
            b.shutdown(handle);
        }
    }

    /// Applies the mouse and touchpad settings to every input device.
    pub fn configure_input_devices(&mut self, settings: &crate::config::Settings) {
        if let Backend::Kms(b) = self {
            for device in &mut b.input_devices {
                devices::apply(device, settings);
            }
        }
    }

    /// The next frame of an output is drawn whole (winit always draws whole frames).
    pub fn redraw_whole(&mut self, output: &smithay::output::Output) {
        match self {
            Backend::Kms(b) => b.redraw_whole(output),
            Backend::Headless(b) => b.redraw_whole(output),
            Backend::Winit(_) | Backend::None => {}
        }
    }

    /// Whether anything is shown: not while another virtual terminal is.
    pub fn is_shown(&self) -> bool {
        match self {
            Backend::Kms(b) => b.is_active(),
            _ => true,
        }
    }

    /// Whether the outputs can be changed now. When another virtual terminal
    /// takes over, this is false before `is_shown` is.
    pub fn controls_display(&self) -> bool {
        match self {
            Backend::Kms(b) => b.controls_display(),
            Backend::Headless(b) => b.controls_display(),
            Backend::Winit(_) | Backend::None => true,
        }
    }

    /// Turns an output off until its next frame, so what it shows is gone.
    /// Whether that worked.
    pub fn turn_off(&mut self, output: &smithay::output::Output) -> bool {
        match self {
            Backend::Kms(b) => b.turn_off(output),
            Backend::Headless(b) => b.turn_off(output),
            // A host that asks for no frames does not show the window.
            Backend::Winit(_) => true,
            Backend::None => false,
        }
    }

    /// Turns an output off until it is turned on, or on. An output that is
    /// turned on is drawn whole. Whether that worked.
    pub fn set_power(&mut self, output: &smithay::output::Output, on: bool) -> bool {
        match self {
            Backend::Kms(b) => b.set_power(output, on),
            Backend::Headless(b) => b.set_power(output, on),
            Backend::Winit(b) => {
                b.set_power(on);
                true
            }
            Backend::None => false,
        }
    }

    /// Holds the outputs whose monitors are gone, and shows those again
    /// whose monitors are back. Whether any is to be shown again.
    pub fn hold_outputs(&mut self) -> bool {
        match self {
            Backend::Kms(b) => b.hold_outputs(),
            Backend::Headless(b) => b.hold_outputs(),
            Backend::Winit(_) | Backend::None => false,
        }
    }

    /// Whether an output is held. It shows nothing then.
    pub fn is_held(&self, output: &smithay::output::Output) -> bool {
        match self {
            Backend::Kms(b) => b.is_held(output),
            Backend::Headless(b) => b.is_held(output),
            Backend::Winit(_) | Backend::None => false,
        }
    }

    pub fn holds_any(&self) -> bool {
        match self {
            Backend::Kms(b) => b.holds_any(),
            Backend::Headless(b) => b.holds_any(),
            Backend::Winit(_) | Backend::None => false,
        }
    }

    /// Whether an output that was turned on has shown no frame yet.
    pub fn is_waking(&self) -> bool {
        match self {
            Backend::Kms(b) => b.is_waking(),
            _ => false,
        }
    }

    /// Ctrl+Alt+F*n*: only on the console.
    pub fn change_vt(&mut self, vt: i32) {
        if let Backend::Kms(b) = self {
            b.change_vt(vt);
        }
    }

    pub fn import_dmabuf(&mut self, dmabuf: &Dmabuf) -> bool {
        match self {
            Backend::Winit(b) => b.import_dmabuf(dmabuf),
            Backend::Kms(b) => b.import_dmabuf(dmabuf),
            Backend::Headless(b) => b.import_dmabuf(dmabuf),
            Backend::None => false,
        }
    }

    /// Whether clients can make dmabufs (linux-dmabuf).
    pub fn has_dmabufs(&self) -> bool {
        match self {
            Backend::Winit(_) | Backend::Kms(_) => true,
            Backend::Headless(b) => b.has_dmabufs(),
            Backend::None => false,
        }
    }

    /// The renderer, for drawing that is not for an output.
    pub fn renderer(&mut self) -> Option<&mut GlesRenderer> {
        match self {
            Backend::Winit(b) => Some(b.renderer()),
            Backend::Kms(b) => b.renderer(),
            Backend::Headless(b) => Some(b.renderer()),
            Backend::None => None,
        }
    }

    pub fn headless(&mut self) -> Option<&mut headless::HeadlessBackend> {
        match self {
            Backend::Headless(b) => Some(b),
            _ => None,
        }
    }
}
