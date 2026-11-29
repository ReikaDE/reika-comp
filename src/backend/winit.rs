// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Nested backend: one output in a window of the host compositor.

use smithay::{
    backend::{
        allocator::dmabuf::Dmabuf,
        egl::EGLDevice,
        renderer::{ImportDma, damage::OutputDamageTracker, gles::GlesRenderer},
        winit::{self, WinitEvent, WinitGraphicsBackend},
    },
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::calloop::EventLoop,
    utils::{Rectangle, Transform},
    wayland::{dmabuf::DmabufFeedbackBuilder, presentation::Refresh},
};

use super::{Backend, modes::ModeInfo};
use crate::{
    outputs::{Monitor, OutputRule},
    render,
    state::Reika,
};

const REFRESH: i32 = 60_000;

pub struct WinitBackend {
    graphics: WinitGraphicsBackend<GlesRenderer>,
    output: Output,
    damage_tracker: OutputDamageTracker,
    /// The scale without one in the layout or the settings.
    scale: f64,
    /// Turned off: the window is black.
    off: bool,
}

impl WinitBackend {
    pub fn set_power(&mut self, on: bool) {
        self.off = !on;
        self.schedule_redraw();
    }

    pub fn schedule_redraw(&mut self) {
        self.graphics.window().request_redraw();
    }

    pub fn renderer(&mut self) -> &mut GlesRenderer {
        self.graphics.renderer()
    }

    pub fn import_dmabuf(&mut self, dmabuf: &Dmabuf) -> bool {
        self.graphics.renderer().import_dmabuf(dmabuf, None).is_ok()
    }
}

/// `scale`: the output's fractional scale (from `REIKA_SCALE` until output
/// configuration exists).
pub fn init(
    event_loop: &mut EventLoop<'static, Reika>,
    state: &mut Reika,
    scale: f64,
) -> Result<(), Box<dyn std::error::Error>> {
    let (mut graphics, winit) = winit::init::<GlesRenderer>()?;

    let mode = Mode {
        size: graphics.window_size(),
        refresh: REFRESH,
    };
    let output = Output::new(
        "winit".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Reika".into(),
            model: "Nested".into(),
            serial_number: String::new(),
        },
    );
    output.create_global::<Reika>(&state.display_handle);
    output.change_current_state(
        Some(mode),
        Some(Transform::Flipped180),
        Some(Scale::Fractional(scale)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    // The compositor draws the cursor itself.
    graphics.window().set_cursor_visible(false);
    state.space.map_output(&output, (0, 0));

    // linux-dmabuf with feedback for the render node, when there is one.
    let formats = graphics.renderer().dmabuf_formats();
    let node = EGLDevice::device_for_display(graphics.renderer().egl_context().display())
        .ok()
        .and_then(|d| d.try_get_render_node().ok().flatten());
    match node.and_then(|n| {
        DmabufFeedbackBuilder::new(n.dev_id(), formats.clone())
            .build()
            .ok()
    }) {
        Some(feedback) => {
            state
                .dmabuf_state
                .create_global_with_default_feedback::<Reika>(&state.display_handle, &feedback);
        }
        None => {
            state
                .dmabuf_state
                .create_global::<Reika>(&state.display_handle, formats);
        }
    }

    let damage_tracker = OutputDamageTracker::from_output(&output);
    state.backend = Backend::Winit(Box::new(WinitBackend {
        graphics,
        output,
        damage_tracker,
        scale,
        off: false,
    }));

    state.configure_outputs();

    event_loop
        .handle()
        .insert_source(winit, |event, _, state| match event {
            WinitEvent::Resized { size, .. } => {
                let Backend::Winit(b) = &state.backend else { return };
                b.output.change_current_state(
                    Some(Mode {
                        size,
                        refresh: REFRESH,
                    }),
                    None,
                    None,
                    None,
                );
                state.configure_outputs();
            }
            WinitEvent::Input(event) => state.process_input_event(event),
            WinitEvent::Redraw => redraw(state),
            WinitEvent::CloseRequested => state.loop_signal.stop(),
            WinitEvent::Focus(_) => {}
        })?;
    Ok(())
}

/// Places the output. Its only mode is the window's size, and it is always
/// enabled.
pub fn set_up(state: &mut Reika) -> bool {
    let Backend::Winit(b) = &state.backend else {
        return true;
    };
    let output = b.output.clone();
    let mode = output.current_mode().unwrap_or(Mode {
        size: (0, 0).into(),
        refresh: REFRESH,
    });
    let monitor = Monitor {
        connector: output.name(),
        make: "Reika".into(),
        model: "Nested".into(),
        modes: vec![ModeInfo {
            width: mode.size.w as u16,
            height: mode.size.h as u16,
            refresh: mode.refresh as u32,
            preferred: true,
        }],
        ..Monitor::default()
    };
    let scale = OutputRule {
        matches: output.name(),
        scale: Some(b.scale),
        ..OutputRule::default()
    };
    let plan = state.plan_outputs(vec![monitor], vec![scale]);
    let position = plan.positions[0].unwrap_or_default();
    state.place_outputs(&[(output, plan.resolved[0].scale, position)]);
    true
}

/// Development screenshot: renders the frame's elements again into an
/// offscreen texture and reads that back. (Reading the window surface between
/// rendering and swapping broke the next swap.)
fn capture(
    renderer: &mut GlesRenderer,
    elements: &[render::OutputRenderElement],
    size: smithay::utils::Size<i32, smithay::utils::Physical>,
    scale: f64,
    clear: [f32; 4],
    path: &std::path::Path,
) {
    use smithay::backend::{
        allocator::Fourcc,
        renderer::{Bind, ExportMem, Offscreen, TextureMapping, gles::GlesTexture},
    };
    let result = (|| {
        let buffer_size = (size.w, size.h).into();
        let mut texture: GlesTexture = renderer
            .create_buffer(Fourcc::Abgr8888, buffer_size)
            .map_err(|e| format!("{e:?}"))?;
        let mut target = renderer.bind(&mut texture).map_err(|e| format!("{e:?}"))?;
        let mut tracker = OutputDamageTracker::new(size, scale, Transform::Normal);
        tracker
            .render_output(renderer, &mut target, 0, elements, clear)
            .map_err(|e| format!("{e:?}"))?;
        let rect = Rectangle::from_size(buffer_size);
        let mapping = renderer
            .copy_framebuffer(&target, rect, Fourcc::Abgr8888)
            .map_err(|e| format!("{e:?}"))?;
        let flipped = mapping.flipped();
        let data = renderer.map_texture(&mapping).map_err(|e| format!("{e:?}"))?;
        let stride = size.w as usize * 4;
        let mut rows = Vec::with_capacity(data.len());
        for y in 0..size.h as usize {
            // GL textures are stored bottom row first.
            let src = if flipped { y } else { size.h as usize - 1 - y };
            rows.extend_from_slice(&data[src * stride..src * stride + stride]);
        }
        Ok::<_, String>(rows)
    })();
    match result {
        Ok(rows) => crate::screenshot::write_png(path, size.w as u32, size.h as u32, &rows),
        Err(e) => tracing::warn!("screenshot: {e}"),
    }
}

fn redraw(state: &mut Reika) {
    let Backend::Winit(mut b) = std::mem::replace(&mut state.backend, Backend::None) else {
        return;
    };

    let size = b.graphics.window_size();
    let drawn = state.lock_generation();
    let (elements, clear) = if b.off {
        (Vec::new(), [0.0, 0.0, 0.0, 1.0])
    } else {
        let elements = render::output_elements(state, b.graphics.renderer(), &b.output);
        (elements, render::clear_color(state, &b.output))
    };
    let result = match b.graphics.bind() {
        // The winit surface cannot report its buffer age before binding
        // (EGL_BAD_SURFACE), so the nested backend redraws whole frames.
        Ok((renderer, mut framebuffer)) => b
            .damage_tracker
            .render_output(renderer, &mut framebuffer, 0, &elements, clear)
            .map(|result| result.states)
            .map_err(|e| format!("{e:?}")),
        Err(e) => Err(format!("{e:?}")),
    };
    match result {
        Ok(states) => {
            // The host does not say how often it shows the window.
            let feedback = state.take_feedback(&b.output, &states, true, Refresh::Unknown);
            match b.graphics.submit(Some(&[Rectangle::from_size(size)])) {
                Ok(()) => {
                    state.lock_frame_shown(&b.output, drawn);
                    feedback.shown_now(&b.output);
                }
                Err(e) => tracing::warn!("submitting the frame: {e:?}"),
            }
            state.needs_redraw = false;
            if let Some(path) = state.screenshot.take() {
                let scale = b.output.current_scale().fractional_scale();
                capture(b.graphics.renderer(), &elements, size, scale, clear, &path);
            }
            if !b.off {
                render::send_frames(state, &b.output);
            }
        }
        Err(e) => tracing::warn!("rendering: {e}"),
    }
    state.backend = Backend::Winit(b);
}
