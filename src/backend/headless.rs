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
    reexports::{
        calloop::{
            LoopHandle,
            timer::{TimeoutAction, Timer},
        },
        wayland_server::backend::GlobalId,
    },
    utils::{Logical, Point, Rectangle, Transform},
};

use super::{Backend, modes::ModeInfo};
use crate::{
    color,
    outputs::{Monitor, Vrr},
    presentation, render,
    state::Reika,
};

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
    /// Its `wl_output` global.
    global: GlobalId,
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
    /// What the (virtual) monitor says it is, and its modes.
    monitor: Monitor,
    /// Every change of its mode, and turning it on, fails.
    failing: bool,
    /// The monitor offers only other modes than the one in use.
    starting: bool,
    /// Kept while its monitor is gone.
    held: bool,
    /// Frames drawn.
    frames: u64,
    vrr: Vrr,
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
    let display = display()?;
    let context = EGLContext::new(&display)?;
    // Safety: the context keeps the display alive as long as the renderer.
    Ok(unsafe { GlesRenderer::new(context)? })
}

/// The EGL display of the headless device, made once and kept for the rest
/// of the process.
///
/// EGL has one display per device in a process, and Smithay shares it
/// between all of its `EGLDisplay`s, calling `eglTerminate` when the last
/// one is dropped. With backends made and dropped on several threads at
/// once (the tests), that last drop can run after another thread has
/// already initialized the display again, and terminates it under that
/// thread: `NotInitialized` in `EGLDisplay::new` or `EGLContext::new`.
/// Keeping one, never dropped, means the display is never terminated.
fn display() -> Result<EGLDisplay, Box<dyn std::error::Error>> {
    static DISPLAY: std::sync::Mutex<Option<EGLDisplay>> = std::sync::Mutex::new(None);
    let mut kept = DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(display) = &*kept {
        return Ok(display.clone());
    }
    let devices: Vec<EGLDevice> = EGLDevice::enumerate()?.collect();
    let want_gpu = std::env::var_os("REIKA_HEADLESS_GPU").is_some_and(|v| v == "1");
    let device = devices
        .iter()
        .find(|d| d.is_software() != want_gpu)
        .or_else(|| devices.first())
        .ok_or("no EGL device")?
        .clone();
    tracing::info!(software = device.is_software(), "headless EGL device");
    // Safety: nothing else in the process terminates this display.
    let display = unsafe { EGLDisplay::new(device)? };
    *kept = Some(display.clone());
    Ok(display)
}

/// A connected virtual output with its global, not mapped yet.
fn new_output(
    state: &mut Reika,
    renderer: &mut GlesRenderer,
    name: String,
    spec: &OutputSpec,
    position: Point<i32, Logical>,
) -> Result<HeadlessOutput, Box<dyn std::error::Error>> {
    let output = Output::new(
        name,
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Reika".into(),
            model: "Headless".into(),
            serial_number: String::new(),
        },
    );
    let global = output.create_global::<Reika>(&state.display_handle);
    let mode = Mode {
        size: (spec.width, spec.height).into(),
        refresh: spec.refresh_hz * 1000,
    };
    output.change_current_state(
        Some(mode),
        Some(Transform::Normal),
        Some(Scale::Fractional(spec.scale)),
        Some(position),
    );
    output.set_preferred(mode);
    let target: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, (spec.width, spec.height).into())?;
    // Follows the output's scale when the settings change it.
    let damage_tracker = OutputDamageTracker::from_output(&output);
    let monitor = Monitor {
        connector: output.name(),
        make: "Reika".into(),
        model: "Headless".into(),
        modes: vec![ModeInfo {
            width: spec.width as u16,
            height: spec.height as u16,
            refresh: mode.refresh as u32,
            preferred: true,
        }],
        vrr_capable: true,
        ..Monitor::default()
    };
    Ok(HeadlessOutput {
        spec: spec.clone(),
        output,
        global,
        damage_tracker,
        target,
        size: (spec.width, spec.height),
        rendered: false,
        off: false,
        asleep: false,
        connected: true,
        monitor,
        failing: false,
        starting: false,
        held: false,
        frames: 0,
        vrr: Vrr::Off,
    })
}

/// Creates the outputs, placed left to right unless a position is given.
pub fn init(state: &mut Reika, specs: &[OutputSpec]) -> Result<(), Box<dyn std::error::Error>> {
    let mut renderer = renderer()?;
    let mut outputs = Vec::new();
    // If one has a position, those without keep their place, too.
    // (Otherwise, the layout would put them after the one that has.)
    let any_placed = specs.iter().any(|s| s.position.is_some());
    let mut next_x = 0;
    for (i, spec) in specs.iter().enumerate() {
        let position = spec.position.unwrap_or_else(|| (next_x, 0).into());
        let o = new_output(
            state,
            &mut renderer,
            format!("HEADLESS-{}", i + 1),
            spec,
            position,
        )?;
        state.space.map_output(&o.output, position);
        let logical_width = (spec.width as f64 / spec.scale).round() as i32;
        next_x = next_x.max(position.x + logical_width);
        outputs.push(HeadlessOutput {
            spec: OutputSpec {
                position: any_placed.then_some(position),
                ..spec.clone()
            },
            ..o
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
    state.configure_outputs();
    Ok(())
}

/// Sets up the connected virtual monitors by the plan, as the KMS backend
/// does. Without a scale or position in the layout or the settings, an
/// output keeps its spec's.
pub fn set_up(state: &mut Reika) -> bool {
    use crate::outputs::OutputRule;
    let Backend::Headless(b) = &state.backend else {
        return true;
    };
    let connected: Vec<(Output, Monitor, bool)> = b
        .outputs
        .iter()
        .filter(|o| o.connected)
        .map(|o| (o.output.clone(), o.monitor.clone(), o.failing))
        .collect();
    let specs = b.outputs.iter().map(|o| OutputRule {
        matches: o.output.name(),
        scale: Some(o.spec.scale),
        position: o.spec.position.map(|p| [p.x, p.y]),
        ..OutputRule::default()
    });
    let specs = specs.collect();
    let all: Vec<Output> = b.outputs.iter().map(|o| o.output.clone()).collect();
    let monitors = connected.iter().map(|c| c.1.clone()).collect();
    let plan = state.plan_outputs(monitors, specs);

    let mut wanted = Vec::new();
    for (i, (output, monitor, failing)) in connected.iter().enumerate() {
        if let (Some(position), Some(mode)) = (plan.positions[i], plan.resolved[i].mode) {
            wanted.push((output, monitor.modes[mode], position, &plan.resolved[i], failing));
        }
    }
    for output in all.iter().filter(|o| !wanted.iter().any(|w| w.0 == *o)) {
        // As if unplugged, but kept for turning on again.
        output.leave_all();
        state.space.unmap_output(output);
    }
    let mut placed = Vec::new();
    let mut worked = true;
    for (output, mode, position, resolved, failing) in wanted {
        let mode = Mode {
            size: (i32::from(mode.width), i32::from(mode.height)).into(),
            refresh: mode.refresh as i32,
        };
        let used = state.space.outputs().any(|o| o == output);
        let changes = !used || output.current_mode() != Some(mode);
        if changes && (*failing || !set_mode(state, output, mode)) {
            worked = false;
            if plan.strict {
                break;
            }
            if !used {
                continue;
            }
        }
        // Bit depth: the target is made again at the new format.
        set_bit_depth(state, output, resolved.bit_depth);
        if let Backend::Headless(b) = &mut state.backend
            && let Some(o) = b.outputs.iter_mut().find(|o| &o.output == output)
        {
            o.vrr = resolved.vrr;
        }
        placed.push((output.clone(), resolved.scale, position));
    }
    if plan.strict && !worked {
        return false;
    }
    state.place_outputs(&placed);
    true
}

/// Switches a virtual monitor to a mode. Whether that worked.
fn set_mode(state: &mut Reika, output: &Output, mode: Mode) -> bool {
    let Backend::Headless(b) = &mut state.backend else {
        return false;
    };
    let Some(o) = b.outputs.iter_mut().find(|o| &o.output == output) else {
        return false;
    };
    let size = (mode.size.w, mode.size.h);
    if size != o.size {
        use smithay::backend::renderer::Texture;
        let format = o.target.format().unwrap_or(Fourcc::Abgr8888);
        match b.renderer.create_buffer(format, size.into()) {
            Ok(target) => (o.target, o.size, o.rendered) = (target, size, false),
            Err(e) => {
                tracing::warn!(output = output.name(), "target: {e:?}");
                return false;
            }
        }
    }
    output.change_current_state(Some(mode), None, None, None);
    true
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

/// Like `set_connected`, but nothing hears of it, as while the graphics card
/// sleeps (tests).
pub fn set_connected_unnoticed(state: &mut Reika, name: &str, connected: bool) {
    if let Backend::Headless(b) = &mut state.backend {
        for o in b.outputs.iter_mut().filter(|o| o.output.name() == name) {
            o.connected = connected;
        }
    }
}

/// Changes what a virtual monitor says it is (tests). Nothing hears of it
/// before the next change.
pub fn change_monitor(state: &mut Reika, name: &str, change: impl FnOnce(&mut Monitor)) {
    if let Backend::Headless(b) = &mut state.backend
        && let Some(o) = b.outputs.iter_mut().find(|o| o.output.name() == name)
    {
        change(&mut o.monitor);
    }
}

/// Makes changes of a virtual monitor's mode, and turning it on, fail, or
/// work again (tests).
pub fn set_failing(state: &mut Reika, name: &str, failing: bool) {
    if let Backend::Headless(b) = &mut state.backend {
        for o in b.outputs.iter_mut().filter(|o| o.output.name() == name) {
            o.failing = failing;
        }
    }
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

/// No longer holds an output; `set_up` takes it away if its monitor is
/// gone.
pub fn release_held(state: &mut Reika, output: &Output) {
    if let Backend::Headless(b) = &mut state.backend {
        for o in b.outputs.iter_mut().filter(|o| &o.output == output) {
            o.held = false;
        }
    }
}

/// Plugs in a new virtual monitor, as a new connector would appear: a new
/// output and `wl_output` global, placed by the layout (scripts' `plug`).
/// Its name is `NAME`, or the next free `HEADLESS-N`. Returns the name.
pub fn add_output(state: &mut Reika, spec: &OutputSpec, name: Option<&str>) -> Result<String, String> {
    let Backend::Headless(b) = &state.backend else {
        return Err("not the headless backend".into());
    };
    let taken = |n: &str| b.outputs.iter().any(|o| o.output.name() == n);
    let name = match name {
        Some(n) if taken(n) => return Err(format!("{n} is plugged in already")),
        Some(n) => n.to_string(),
        None => (1..)
            .map(|i| format!("HEADLESS-{i}"))
            .find(|n| !taken(n))
            .expect("a free name"),
    };
    // The renderer is taken out while the state is borrowed for the global.
    let Backend::Headless(mut b) = std::mem::replace(&mut state.backend, Backend::None) else {
        unreachable!()
    };
    let position = spec.position.unwrap_or_default();
    let made = new_output(state, &mut b.renderer, name.clone(), spec, position);
    let result = made.map(|o| b.outputs.push(o)).map_err(|e| e.to_string());
    state.backend = Backend::Headless(b);
    result?;
    tracing::info!(output = name, "output plugged in");
    state.update_outputs();
    Ok(name)
}

/// Takes an output away for good, at once, as an unplugged connector: its
/// layer surfaces are closed, and its global goes (tests, and scripts'
/// `unplug`). Whether there was one.
pub fn remove_output(state: &mut Reika, name: &str) -> bool {
    let Backend::Headless(b) = &mut state.backend else {
        return false;
    };
    let Some(index) = b.outputs.iter().position(|o| o.output.name() == name) else {
        return false;
    };
    let removed = b.outputs.remove(index);
    let output = removed.output;
    tracing::info!(output = name, "output removed");
    state.output_gone(&output);
    // As on the hardware: clients get a moment to see the global go before
    // it is destroyed.
    state
        .display_handle
        .disable_global::<Reika>(removed.global.clone());
    let global = removed.global;
    let _ = state.loop_handle.insert_source(
        Timer::from_duration(Duration::from_secs(5)),
        move |_, _, state| {
            state.display_handle.remove_global::<Reika>(global.clone());
            TimeoutAction::Drop
        },
    );
    output.leave_all();
    state.space.unmap_output(&output);
    state.outputs_changed();
    state.needs_redraw = true;
    true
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
                    .map(|result| (result.damage.is_some(), result.states))
                    .map_err(|e| format!("{e:?}"))
            });
        match result {
            Ok((changed, states)) => {
                o.rendered = true;
                o.off = false;
                o.frames += 1;
                state.lock_frame_shown(&o.output, drawn);
                let vrr = o.monitor.vrr_capable && state.uses_vrr(&o.output, o.vrr);
                let refresh = presentation::refresh(&o.output, vrr);
                state
                    .take_feedback(&o.output, &states, changed, refresh)
                    .shown_now(&o.output);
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
