// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Headless backend for automated tests: virtual outputs rendered in memory
//! with the Pixman renderer.

use std::time::Duration;

use smithay::{
    backend::renderer::{Bind, damage::OutputDamageTracker, pixman::PixmanRenderer},
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        calloop::{
            LoopHandle,
            timer::{TimeoutAction, Timer},
        },
        pixman::{FormatCode, Image},
    },
    utils::{Logical, Point, Transform},
};

use super::Backend;
use crate::{render, state::Reika};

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
    damage_tracker: OutputDamageTracker,
    image: Image<'static, 'static>,
    rendered: bool,
}

pub struct HeadlessBackend {
    renderer: PixmanRenderer,
    outputs: Vec<HeadlessOutput>,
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
    pub fn snapshot(&self, name: &str) -> Option<Snapshot> {
        let o = self.outputs.iter().find(|o| o.output.name() == name)?;
        let (width, height) = (o.image.width(), o.image.height());
        let stride = o.image.stride() / 4;
        // Safety: the image owns `stride * height` pixels and is not written
        // while this borrow of the backend lasts.
        let data = unsafe { std::slice::from_raw_parts(o.image.data(), stride * height) };
        let pixels = (0..height)
            .flat_map(|y| data[y * stride..y * stride + width].iter().copied())
            .collect();
        Some(Snapshot {
            width,
            height,
            pixels,
        })
    }
}

/// Creates the outputs, placed left to right unless a position is given.
pub fn init(state: &mut Reika, specs: &[OutputSpec]) -> Result<(), Box<dyn std::error::Error>> {
    let renderer = PixmanRenderer::new()?;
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
        let image = Image::new(
            FormatCode::A8R8G8B8,
            spec.width as usize,
            spec.height as usize,
            true,
        )
        .map_err(|_| "allocating an output image")?;
        let damage_tracker = OutputDamageTracker::from_output(&output);
        outputs.push(HeadlessOutput {
            output,
            damage_tracker,
            image,
            rendered: false,
        });
    }
    state.backend = Backend::Headless(HeadlessBackend { renderer, outputs });
    Ok(())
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
    let clear = render::clear_color(state);
    for o in &mut b.outputs {
        let elements = render::output_elements(state, &mut b.renderer, &o.output);
        let age = if o.rendered { 1 } else { 0 };
        let result = b
            .renderer
            .bind(&mut o.image)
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
                render::send_frames(state, &o.output);
            }
            Err(e) => tracing::warn!(output = o.output.name(), "rendering: {e}"),
        }
    }
    state.needs_redraw = false;
    if let Some(path) = state.screenshot.take() {
        for (i, o) in b.outputs.iter().enumerate() {
            let name = o.output.name();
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
