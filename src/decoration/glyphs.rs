// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Title bar glyphs on the design's 24-unit line-icon grid (1.5-unit
//! stroke, square caps, mitred joins), rasterized at the device size. They
//! move to `reika-theme` when it exports icons.

use tiny_skia::{LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};

use super::Bitmap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    Window,
    Minimize,
    Maximize,
    Close,
    /// Move to another screen.
    Screens,
}

fn path(glyph: Glyph) -> tiny_skia::Path {
    let mut pb = PathBuilder::new();
    let rect = |pb: &mut PathBuilder, x0: f32, y0: f32, x1: f32, y1: f32| {
        pb.move_to(x0, y0);
        pb.line_to(x1, y0);
        pb.line_to(x1, y1);
        pb.line_to(x0, y1);
        pb.close();
    };
    match glyph {
        Glyph::Window => {
            rect(&mut pb, 3.0, 4.0, 21.0, 20.0);
            pb.move_to(3.0, 8.0);
            pb.line_to(21.0, 8.0);
        }
        Glyph::Minimize => {
            pb.move_to(6.0, 17.0);
            pb.line_to(18.0, 17.0);
        }
        Glyph::Maximize => rect(&mut pb, 6.0, 6.0, 18.0, 18.0),
        Glyph::Screens => {
            rect(&mut pb, 2.0, 5.0, 13.0, 13.0);
            rect(&mut pb, 15.0, 8.0, 22.0, 18.0);
            pb.move_to(5.0, 17.0);
            pb.line_to(10.0, 17.0);
            pb.move_to(7.5, 13.0);
            pb.line_to(7.5, 17.0);
        }
        Glyph::Close => {
            pb.move_to(6.0, 6.0);
            pb.line_to(18.0, 18.0);
            pb.move_to(18.0, 6.0);
            pb.line_to(6.0, 18.0);
        }
    }
    pb.finish().expect("glyph path")
}

/// A glyph `size` device pixels square; `color` is straight sRGB.
pub fn render(glyph: Glyph, size: i32, color: [f32; 4]) -> Bitmap {
    let size = size.max(1);
    let mut pixmap = Pixmap::new(size as u32, size as u32).expect("glyph pixmap");
    let mut paint = Paint::default();
    paint.set_color_rgba8(
        (color[0] * 255.0).round() as u8,
        (color[1] * 255.0).round() as u8,
        (color[2] * 255.0).round() as u8,
        (color[3] * 255.0).round() as u8,
    );
    paint.anti_alias = true;
    let stroke = Stroke {
        width: 1.5,
        line_cap: LineCap::Square,
        line_join: LineJoin::Miter,
        ..Stroke::default()
    };
    let scale = size as f32 / 24.0;
    pixmap.stroke_path(
        &path(glyph),
        &paint,
        &stroke,
        Transform::from_scale(scale, scale),
        None,
    );
    // tiny-skia stores premultiplied RGBA, as the renderer expects.
    Bitmap {
        width: size,
        height: size,
        rgba: pixmap.take(),
    }
}
