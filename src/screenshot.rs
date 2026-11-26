// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Development screenshots (`--screenshot SECONDS:PATH`): the next frame
//! after the delay is written as PNG, one file per output.

use std::{
    io::BufWriter,
    path::{Path, PathBuf},
    time::Duration,
};

use smithay::reexports::calloop::{
    LoopHandle,
    timer::{TimeoutAction, Timer},
};

use crate::state::Reika;

/// Requests a screenshot of the frame rendered after `delay`.
pub fn schedule(handle: &LoopHandle<'static, Reika>, delay: Duration, path: PathBuf) {
    handle
        .insert_source(Timer::from_duration(delay), move |_, _, state| {
            state.screenshot = Some(path.clone());
            state.needs_redraw = true;
            TimeoutAction::Drop
        })
        .expect("screenshot timer");
}

/// The file for an output: `PATH` for the first, `PATH` with `-NAME` before
/// the extension for the others.
pub fn output_path(path: &Path, output: &str, first: bool) -> PathBuf {
    if first {
        return path.to_path_buf();
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("screenshot");
    path.with_file_name(format!("{stem}-{output}.png"))
}

/// Writes straight RGBA rows.
pub fn write_png(path: &Path, width: u32, height: u32, rgba: &[u8]) {
    let result = std::fs::File::create(path)
        .map_err(|e| e.to_string())
        .and_then(|file| {
            let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
            writer.write_image_data(rgba).map_err(|e| e.to_string())
        });
    match result {
        Ok(()) => tracing::info!(path = %path.display(), "screenshot written"),
        Err(e) => tracing::warn!(path = %path.display(), "screenshot failed: {e}"),
    }
}
