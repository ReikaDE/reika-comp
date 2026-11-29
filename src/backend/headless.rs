// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Headless backend for automated tests: virtual outputs rendered offscreen
//! with GLES on an EGL device. Mesa's software device is preferred, so tests
//! give the same pixels on every machine and in CI; `REIKA_HEADLESS_GPU=1`
//! picks a hardware device instead.

use std::time::Duration;

use smithay::{
    backend::{
        allocator::{Fourcc, dmabuf::Dmabuf},
        egl::{EGLContext, EGLDevice, EGLDisplay},
        renderer::{
            Bind, ExportMem, ImportDma, Offscreen, TextureMapping,
            damage::OutputDamageTracker,
            gles::{GlesRenderer, GlesTexture},
        },
    },
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::calloop::{
        LoopHandle,
        timer::{TimeoutAction, Timer},
    },
    utils::{Logical, Point, Rectangle, Transform},
};

use super::Backend;
use crate::{color, render, state::Reika};

/// A virtual output: `WIDTHxHEIGHT[@HZ][*SCALE][+X,Y]`, for example `1920x1080@60*1.5`.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputSpec {
    pub width: i32,
    pub height: i32,
    pub refresh_hz: i32,
    pub scale: f64,
    pub position: Option<Point<i32, Logical>>,
}

impl Default for OutputSpec {
    fn default() -> Self {
        OutputSpec {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            scale: 1.0,
            position: None,
        }
    }
}

impl std::str::FromStr for OutputSpec {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let bad = || format!("output {s:?}: expected WIDTHxHEIGHT[@HZ][*SCALE][+X,Y]");
        let (rest, position) = match s.split_once('+') {
            Some((rest, pos)) => {
                let (x, y) = pos.split_once(',').ok_or_else(bad)?;
                (
                    rest,
                    Some(Point::from((
                        x.parse().map_err(|_| bad())?,
                        y.parse().map_err(|_| bad())?,
                    ))),
                )
            }
            None => (s, None),
        };
        let (rest, scale) = match rest.split_once('*') {
            Some((rest, scale)) => (rest, scale.parse().map_err(|_| bad())?),
            None => (rest, 1.0),
        };
        let (size, refresh_hz) = match rest.split_once('@') {
            Some((size, hz)) => (size, hz.parse().map_err(|_| bad())?),
            None => (rest, 60),
        };
        let (w, h) = size.split_once('x').ok_or_else(bad)?;
        let spec = OutputSpec {
            width: w.parse().map_err(|_| bad())?,
            height: h.parse().map_err(|_| bad())?,
            refresh_hz,
            scale,
            position,
        };
        if spec.width <= 0 || spec.height <= 0 || spec.refresh_hz <= 0 || spec.scale <= 0.0 {
            return Err(bad());
        }
        Ok(spec)
    }
}

struct HeadlessOutput {
    output: Output,
    spec: OutputSpec,
    damage_tracker: OutputDamageTracker,
    target: GlesTexture,
    size: (i32, i32),
    rendered: bool,
    /// Turned off until its next frame.
    off: bool,
    /// Turned off until it is turned on.
    asleep: bool,
    /// Whether the (virtual) monitor is plugged in.
    connected: bool,
    /// The monitor offers only other modes than the one in use.
    starting: bool,
    /// Kept while its monitor is gone.
    held: bool,
    /// Frames drawn.
    frames: u64,
}

pub struct HeadlessBackend {
    renderer: GlesRenderer,
    outputs: Vec<HeadlessOutput>,
    /// Another virtual terminal took the (virtual) display.
    taken: bool,
    /// Clients can make dmabufs: only on a hardware device.
    dmabufs: bool,
}

/// Image contents of an output, as `0xAARRGGBB` pixels in rows.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

impl Snapshot {
    pub fn pixel(&self, x: usize, y: usize) -> u32 {
        self.pixels[y * self.width + x]
    }
}

impl HeadlessBackend {
    /// The next frame of an output is drawn whole.
    pub fn redraw_whole(&mut self, output: &Output) {
        for o in &mut self.outputs {
            if &o.output == output {
                o.rendered = false;
            }
        }
    }

    /// Turns an output off until its next frame.
    pub fn turn_off(&mut self, output: &Output) -> bool {
        let o = self.outputs.iter_mut().find(|o| &o.output == output);
        o.map(|o| (o.off, o.rendered) = (true, false)).is_some()
    }

    pub fn set_power(&mut self, output: &Output, on: bool) -> bool {
        let Some(o) = self.outputs.iter_mut().find(|o| &o.output == output) else {
            return false;
        };
        (o.asleep, o.rendered) = (!on, false);
        o.held = false;
        if !on {
            clear(&mut self.renderer, o);
        }
        true
    }

    pub fn import_dmabuf(&mut self, dmabuf: &Dmabuf) -> bool {
        self.renderer.import_dmabuf(dmabuf, None).is_ok()
    }

    pub fn has_dmabufs(&self) -> bool {
        self.dmabufs
    }

    pub fn controls_display(&self) -> bool {
        !self.taken
    }

    pub fn hold_outputs(&mut self) -> bool {
        let mut again = false;
        if self.taken {
            return again;
        }
        for o in self.outputs.iter_mut().filter(|o| !o.asleep) {
            let there = o.connected && !o.starting;
            if !there && !o.held {
                (o.held, o.rendered) = (true, false);
                clear(&mut self.renderer, o);
            } else if there && o.held {
                o.held = false;
                again = true;
            }
        }
        again
    }

    pub fn is_held(&self, output: &Output) -> bool {
        self.outputs.iter().any(|o| &o.output == output && o.held)
    }

    pub fn holds_any(&self) -> bool {
        self.outputs.iter().any(|o| o.held)
    }

    /// Frames an output has drawn.
    pub fn frames(&self, name: &str) -> u64 {
        let output = self.outputs.iter().find(|o| o.output.name() == name);
        output.map_or(0, |o| o.frames)
    }

    pub fn is_off(&self, name: &str) -> bool {
        self.outputs
            .iter()
            .any(|o| o.output.name() == name && (o.off || o.asleep))
    }

    pub fn renderer(&mut self) -> &mut GlesRenderer {
        &mut self.renderer
    }

    pub fn snapshot(&mut self, name: &str) -> Option<Snapshot> {
        let o = self.outputs.iter_mut().find(|o| o.output.name() == name)?;
        let (w, h) = o.size;
        let target = self.renderer.bind(&mut o.target).ok()?;
        let mapping = self
            .renderer
            .copy_framebuffer(&target, Rectangle::from_size((w, h).into()), Fourcc::Abgr8888)
            .ok()?;
        drop(target);
        let flipped = mapping.flipped();
        let data = self.renderer.map_texture(&mapping).ok()?;
        let (w, h) = (w as usize, h as usize);
        let mut pixels = Vec::with_capacity(w * h);
        for y in 0..h {
            // GL textures are stored bottom row first.
            let row = if flipped { y } else { h - 1 - y };
            for px in data[row * w * 4..(row + 1) * w * 4].as_chunks::<4>().0 {
                pixels.push(u32::from_be_bytes([px[3], px[0], px[1], px[2]]));
            }
        }
        Some(Snapshot {
            width: w,
            height: h,
            pixels,
        })
    }
}

impl HeadlessBackend {
    /// Red, green, and blue of one pixel at 10 bits (0 to 1023), read back
    /// from the output's target: an 8-bit target's values scaled up.
    pub fn pixel_10(&mut self, name: &str, x: i32, y: i32) -> Option<[u16; 3]> {
        let o = self.outputs.iter_mut().find(|o| o.output.name() == name)?;
        use smithay::backend::renderer::Texture;
        let ten = o.target.format() == Some(Fourcc::Abgr2101010);
        let format = if ten {
            Fourcc::Abgr2101010
        } else {
            Fourcc::Abgr8888
        };
        let target = self.renderer.bind(&mut o.target).ok()?;
        let at = Rectangle::new((x, y).into(), (1, 1).into());
        let mapping = self.renderer.copy_framebuffer(&target, at, format).ok()?;
        drop(target);
        let data = self.renderer.map_texture(&mapping).ok()?;
        let px = u32::from_le_bytes(data.get(..4)?.try_into().ok()?);
        Some(if ten {
            [px & 0x3ff, (px >> 10) & 0x3ff, (px >> 20) & 0x3ff].map(|v| v as u16)
        } else {
            [px & 0xff, (px >> 8) & 0xff, (px >> 16) & 0xff]
                .map(|v| (v as f32 * 1023.0 / 255.0).round() as u16)
        })
    }
}

/// Makes an output black: what it showed is gone, as on a monitor. Not with
/// the output's own tracker, which would take this for a frame.
fn clear(renderer: &mut GlesRenderer, o: &mut HeadlessOutput) {
    let Ok(mut target) = renderer.bind(&mut o.target) else {
        return;
    };
    let mut tracker = OutputDamageTracker::new(o.size, 1.0, Transform::Normal);
    let (none, black): (&[render::OutputRenderElement], _) = (&[], [0.0, 0.0, 0.0, 1.0]);
    if let Err(e) = tracker.render_output(renderer, &mut target, 0, none, black) {
        tracing::warn!(output = o.output.name(), "clearing: {e:?}");
    }
}

/// A GLES renderer on an EGL device without any window system.
fn renderer() -> Result<GlesRenderer, Box<dyn std::error::Error>> {
    let devices: Vec<EGLDevice> = EGLDevice::enumerate()?.collect();
    let want_gpu = std::env::var_os("REIKA_HEADLESS_GPU").is_some_and(|v| v == "1");
    let device = devices
        .iter()
        .find(|d| d.is_software() != want_gpu)
        .or_else(|| devices.first())
        .ok_or("no EGL device")?
        .clone();
    tracing::info!(software = device.is_software(), "headless EGL device");
    // Safety: the display and context live as long as the renderer.
    let display = unsafe { EGLDisplay::new(device)? };
    let context = EGLContext::new(&display)?;
    Ok(unsafe { GlesRenderer::new(context)? })
}

/// Creates the outputs, placed left to right unless a position is given.
pub fn init(state: &mut Reika, specs: &[OutputSpec]) -> Result<(), Box<dyn std::error::Error>> {
    let mut renderer = renderer()?;
    let mut outputs = Vec::new();
    let mut next_x = 0;
    for (i, spec) in specs.iter().enumerate() {
        let output = Output::new(
            format!("HEADLESS-{}", i + 1),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Reika".into(),
                model: "Headless".into(),
                serial_number: String::new(),
            },
        );
        output.create_global::<Reika>(&state.display_handle);
        let mode = Mode {
            size: (spec.width, spec.height).into(),
            refresh: spec.refresh_hz * 1000,
        };
        let position = spec.position.unwrap_or_else(|| (next_x, 0).into());
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            Some(Scale::Fractional(spec.scale)),
            Some(position),
        );
        output.set_preferred(mode);
        state.space.map_output(&output, position);
        let logical_width = (spec.width as f64 / spec.scale).round() as i32;
        next_x = next_x.max(position.x + logical_width);
        let target: GlesTexture =
            renderer.create_buffer(Fourcc::Abgr8888, (spec.width, spec.height).into())?;
        // Follows the output's scale when the settings change it.
        let damage_tracker = OutputDamageTracker::from_output(&output);
        outputs.push(HeadlessOutput {
            spec: spec.clone(),
            output,
            damage_tracker,
            target,
            size: (spec.width, spec.height),
            rendered: false,
            off: false,
            asleep: false,
            connected: true,
            starting: false,
            held: false,
            frames: 0,
        });
    }
    // With a render node (not software rendering), clients can use dmabufs.
    let dmabufs = EGLDevice::device_for_display(renderer.egl_context().display())
        .is_ok_and(|d| d.try_get_render_node().is_ok_and(|node| node.is_some()));
    if dmabufs {
        let formats = renderer.dmabuf_formats();
        state
            .dmabuf_state
            .create_global::<Reika>(&state.display_handle, formats);
    }
    state.backend = Backend::Headless(Box::new(HeadlessBackend {
        renderer,
        outputs,
        dmabufs,
        taken: false,
    }));
    if state.settings.outputs.is_empty() {
        state.outputs_changed();
    } else {
        reconfigure(state);
    }
    Ok(())
}

/// The output settings for virtual outputs: whether each is used, its
/// scale, and its position (`[[outputs]]` matching `HEADLESS-n`). Without a
/// scale or position there, the output keeps its spec's. Modes stay.
pub fn reconfigure(state: &mut Reika) {
    use crate::outputs::{Monitor, layout, resolve};
    let Backend::Headless(b) = &state.backend else {
        return;
    };
    let monitors: Vec<Monitor> = b
        .outputs
        .iter()
        .map(|o| Monitor {
            connector: o.output.name(),
            make: "Reika".into(),
            model: "Headless".into(),
            serial: String::new(),
            modes: vec![crate::backend::modes::ModeInfo {
                width: o.spec.width as u16,
                height: o.spec.height as u16,
                refresh: o.spec.refresh_hz as u32 * 1000,
                preferred: true,
            }],
            width_mm: 0,
            internal: false,
        })
        .collect();
    let specs: Vec<OutputSpec> = b.outputs.iter().map(|o| o.spec.clone()).collect();
    let connected: Vec<bool> = b.outputs.iter().map(|o| o.connected).collect();
    let outputs: Vec<Output> = b.outputs.iter().map(|o| o.output.clone()).collect();
    let mut resolved = resolve(&monitors, &state.settings.outputs);
    let explicit = |i: usize| {
        state
            .settings
            .outputs
            .iter()
            .filter(|r| r.scale.is_some() && crate::config::glob(&r.matches, &monitors[i].connector))
            .count()
            > 0
    };
    for (i, r) in resolved.iter_mut().enumerate() {
        r.enabled &= connected[i];
        if !explicit(i) {
            r.scale = specs[i].scale;
        }
        if r.position.is_none() {
            r.position = specs[i].position;
        }
    }
    // Bit depth: the target is made again at the new format.
    for (output, r) in outputs.iter().zip(&resolved) {
        set_bit_depth(state, output, r.bit_depth);
    }
    let positions = layout(&monitors, &resolved);
    let mut placed = Vec::new();
    for (i, output) in outputs.iter().enumerate() {
        match positions[i] {
            Some(position) => placed.push((output.clone(), resolved[i].scale, position)),
            None => {
                // Turned off: as if unplugged, but kept for turning on again.
                output.leave_all();
                state.space.unmap_output(output);
            }
        }
    }
    state.place_outputs(&placed);
}

/// Draws an output into an 8-bit or 10-bit target.
fn set_bit_depth(state: &mut Reika, output: &Output, bits: u8) {
    if color::output_color(output).bit_depth == bits {
        return;
    }
    let Backend::Headless(b) = &mut state.backend else {
        return;
    };
    let Some(o) = b.outputs.iter_mut().find(|o| &o.output == output) else {
        return;
    };
    let format = if bits == 10 {
        Fourcc::Abgr2101010
    } else {
        Fourcc::Abgr8888
    };
    match b.renderer.create_buffer(format, o.size.into()) {
        Ok(target) => {
            o.target = target;
            o.rendered = false;
        }
        Err(e) => {
            tracing::warn!(output = output.name(), "{bits}-bit target: {e:?}");
            return;
        }
    }
    let color = color::OutputColor {
        bit_depth: bits,
        ..color::output_color(output)
    };
    state.set_output_color(output, color);
}

/// Plugs a virtual monitor in or out (tests). As on the hardware, it waits
/// while an output is off.
pub fn set_connected(state: &mut Reika, name: &str, connected: bool) {
    let Backend::Headless(b) = &mut state.backend else {
        return;
    };
    for o in b.outputs.iter_mut().filter(|o| o.output.name() == name) {
        o.connected = connected;
    }
    state.update_outputs();
}

/// Makes a connected virtual monitor offer only other modes, as some do at
/// first (tests).
pub fn set_starting(state: &mut Reika, name: &str, starting: bool) {
    let Backend::Headless(b) = &mut state.backend else {
        return;
    };
    for o in b.outputs.iter_mut().filter(|o| o.output.name() == name) {
        o.starting = starting;
    }
    state.update_outputs();
}

/// Takes the display away, as another virtual terminal does, or gives it
/// back (tests).
pub fn set_taken(state: &mut Reika, taken: bool) {
    if let Backend::Headless(b) = &mut state.backend {
        b.taken = taken;
    }
    if !taken {
        state.update_outputs();
    }
}

/// No longer holds an output; `reconfigure` takes it away if its monitor is
/// gone.
pub fn release_held(state: &mut Reika, output: &Output) {
    if let Backend::Headless(b) = &mut state.backend {
        for o in b.outputs.iter_mut().filter(|o| &o.output == output) {
            o.held = false;
        }
    }
}

/// Takes an output away for good, at once (tests).
pub fn remove_output(state: &mut Reika, name: &str) {
    let Backend::Headless(b) = &mut state.backend else {
        return;
    };
    let Some(index) = b.outputs.iter().position(|o| o.output.name() == name) else {
        return;
    };
    let output = b.outputs.remove(index).output;
    output.leave_all();
    state.space.unmap_output(&output);
    state.outputs_changed();
}

/// Renders every output whose contents changed and sends frame callbacks.
/// Tests call this directly; `run_timer` calls it at the refresh rate.
pub fn render(state: &mut Reika) {
    if !state.needs_redraw {
        return;
    }
    let Backend::Headless(mut b) = std::mem::replace(&mut state.backend, Backend::None) else {
        return;
    };
    for o in b.outputs.iter_mut().filter(|o| !o.asleep && !o.held) {
        let drawn = state.lock_generation();
        let clear = render::clear_color(state, &o.output);
        let elements = render::output_elements(state, &mut b.renderer, &o.output);
        let age = if o.rendered { 1 } else { 0 };
        let result = b
            .renderer
            .bind(&mut o.target)
            .map_err(|e| format!("{e:?}"))
            .and_then(|mut fb| {
                o.damage_tracker
                    .render_output(&mut b.renderer, &mut fb, age, &elements, clear)
                    .map(|_| ())
                    .map_err(|e| format!("{e:?}"))
            });
        match result {
            Ok(()) => {
                o.rendered = true;
                o.off = false;
                o.frames += 1;
                state.lock_frame_shown(&o.output, drawn);
                render::send_frames(state, &o.output);
            }
            Err(e) => tracing::warn!(output = o.output.name(), "rendering: {e}"),
        }
    }
    state.needs_redraw = false;
    if let Some(path) = state.screenshot.take() {
        let names: Vec<String> = b.outputs.iter().map(|o| o.output.name()).collect();
        for (i, name) in names.into_iter().enumerate() {
            let Some(shot) = b.snapshot(&name) else { continue };
            // 0xAARRGGBB, premultiplied; outputs are opaque.
            let rgba: Vec<u8> = shot
                .pixels
                .iter()
                .flat_map(|p| {
                    let [b, g, r, _] = p.to_le_bytes();
                    [r, g, b, 255]
                })
                .collect();
            let path = crate::screenshot::output_path(&path, &name, i == 0);
            crate::screenshot::write_png(&path, shot.width as u32, shot.height as u32, &rgba);
        }
    }
    state.backend = Backend::Headless(b);
}

/// Renders at the fastest output's refresh rate while something changed.
pub fn run_timer(handle: &LoopHandle<'static, Reika>, specs: &[OutputSpec]) {
    let hz = specs.iter().map(|s| s.refresh_hz).max().unwrap_or(60);
    let interval = Duration::from_micros(1_000_000 / hz as u64);
    handle
        .insert_source(Timer::from_duration(interval), move |_, _, state| {
            render(state);
            TimeoutAction::ToDuration(interval)
        })
        .expect("headless timer");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_specs() {
        assert_eq!("1920x1080".parse::<OutputSpec>().unwrap(), OutputSpec::default());
        let spec: OutputSpec = "2560x1440@360*1.5+1920,0".parse().unwrap();
        assert_eq!(
            (spec.width, spec.height, spec.refresh_hz, spec.scale),
            (2560, 1440, 360, 1.5)
        );
        assert_eq!(spec.position, Some((1920, 0).into()));
        for bad in ["", "1920", "0x10", "10x10@0", "10x10*x", "10x10+1"] {
            assert!(bad.parse::<OutputSpec>().is_err(), "{bad}");
        }
    }
}
