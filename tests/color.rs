// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 1 M6: color descriptions on every element, the conversion shader
//! against the CPU math, and sRGB output left as it was (the golden images
//! in `frames.rs` are unchanged).

mod common;

use common::*;
use reika_comp::{
    color::{self, Description, OutputColor, Primaries, element::Conversion},
    render::{OutputRenderElement, output_elements},
};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, ExportMem, Frame, ImportMem, Offscreen, Renderer,
            gles::{GlesRenderer, GlesTexture},
        },
    },
    utils::{Rectangle, Transform},
};

const BLUE: u32 = 0xff33_6699;

fn mapped(f: &mut Fixture, c: &mut TestClient) -> TestWindow {
    let w = c.toplevel(true);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    w
}

fn pq_output() -> OutputColor {
    OutputColor {
        signal: Description::BT2100_PQ,
        blending: Description::BT2100_PQ,
        ..OutputColor::default()
    }
}

/// Which conversion each element on the output was made with. (The
/// backend is taken out of the state while drawing, as the renderer does.)
fn conversions(f: &mut Fixture) -> Vec<(&'static str, Conversion)> {
    use reika_comp::backend::Backend;
    let output = f.state.space.outputs().next().unwrap().clone();
    let mut backend = std::mem::replace(&mut f.state.backend, Backend::None);
    let renderer = backend.headless().expect("headless").renderer();
    let out = output_elements(&f.state, renderer, &output)
        .iter()
        .map(|e| match e {
            OutputRenderElement::Frame(e) => ("frame", *e.conversion()),
            OutputRenderElement::Cursor(e) => ("cursor", *e.conversion()),
            OutputRenderElement::Surface(e) => ("surface", *e.conversion()),
            _ => unreachable!(),
        })
        .collect();
    f.state.backend = backend;
    out
}

#[test]
fn every_element_is_drawn_into_the_blending_space() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = mapped(&mut f, &mut c);
    f.move_pointer(10.0, 10.0);

    let all = conversions(&mut f);
    let kinds: Vec<_> = all.iter().map(|(k, _)| *k).collect();
    for kind in ["frame", "cursor", "surface"] {
        assert!(kinds.contains(&kind), "{kinds:?}");
    }
    for (kind, c) in &all {
        assert!(c.is_identity(), "{kind}: sRGB on an SDR output");
        assert_eq!(c.from, Description::SRGB, "{kind}");
    }

    let output = f.state.space.outputs().next().unwrap().clone();
    f.state.set_output_color(&output, pq_output());
    // A client says its surface is Display P3.
    let p3 = Description {
        primaries: Primaries::DisplayP3,
        ..Description::SRGB
    };
    let window = f.window(&w);
    color::set_surface_description(&window.wl_surface().unwrap(), Some(p3));
    for (kind, c) in conversions(&mut f) {
        assert_eq!(c.to, Description::BT2100_PQ, "{kind}");
        let expected = if kind == "surface" { p3 } else { Description::SRGB };
        assert_eq!(c.from, expected, "{kind}");
    }
}

/// Opaque pixels drawn into a PQ blending space are the sRGB ones converted
/// with the CPU math: a client buffer, the frame shader's title bar, and
/// the background fill (8-bit target, within two code values).
#[test]
fn an_output_in_pq_converts_surfaces_frames_and_the_background() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = mapped(&mut f, &mut c);
    let window = f.window(&w);
    let origin = f.state.surface_origin(&window.wl_surface().unwrap()).unwrap();
    let geo = f.state.space.element_geometry(&window).unwrap();
    let points = [
        ("client", (origin.x + 100, origin.y + 100)),
        ("title bar", (geo.loc.x + 5, geo.loc.y + 20)),
        ("background", (5, 1075)),
    ];
    let shot = |f: &mut Fixture| {
        f.state.needs_redraw = true;
        f.render();
        f.state
            .backend
            .headless()
            .unwrap()
            .snapshot("HEADLESS-1")
            .unwrap()
    };
    let srgb = shot(&mut f);
    let output = f.state.space.outputs().next().unwrap().clone();
    f.state.set_output_color(&output, pq_output());
    let pq = shot(&mut f);

    let channels = |p: u32| [(p >> 16) & 0xff, (p >> 8) & 0xff, p & 0xff].map(|v| v as f32 / 255.0);
    for (name, (x, y)) in points {
        let before = srgb.pixel(x as usize, y as usize);
        assert_eq!(before >> 24, 0xff, "{name} is opaque");
        let expected = color::convert_rgb(&Description::SRGB, &Description::BT2100_PQ, channels(before));
        let got = channels(pq.pixel(x as usize, y as usize));
        for i in 0..3 {
            assert!(
                (got[i] - expected[i]).abs() <= 2.0 / 255.0,
                "{name}: {before:08x} gave {got:?}, expected {expected:?}"
            );
        }
        assert_ne!(before, pq.pixel(x as usize, y as usize), "{name} changed");
    }
}

/// The conversion shader, sRGB to BT.2100 PQ into a 10-bit target, against
/// the CPU math: within one code value.
#[test]
fn the_conversion_shader_matches_the_cpu_math() {
    let mut f = Fixture::new(&["64x64"]);
    let renderer: &mut GlesRenderer = f.state.backend.headless().unwrap().renderer();
    // Premultiplied sRGB: white, gray, the accent, the desktop color,
    // green, a dark color, half-transparent white, transparent.
    let colors: [[f32; 4]; 8] = [
        [1.0, 1.0, 1.0, 1.0],
        [0.5, 0.5, 0.5, 1.0],
        [0.0, 0.898, 1.0, 1.0],
        [0.051, 0.063, 0.086, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [0.1, 0.05, 0.2, 1.0],
        [0.5, 0.5, 0.5, 0.5],
        [0.0, 0.0, 0.0, 0.0],
    ];
    let n = colors.len() as i32;
    let bytes: Vec<u8> = colors
        .iter()
        .flat_map(|c| c.map(|v| (v * 255.0).round() as u8))
        .collect();
    let source = renderer
        .import_memory(&bytes, Fourcc::Abgr8888, (n, 1).into(), false)
        .unwrap();
    let mut target: GlesTexture = renderer
        .create_buffer(Fourcc::Abgr2101010, (n, 1).into())
        .unwrap();
    let program = color::element::texture_program(renderer).unwrap();
    let conversion = Conversion::new(Description::SRGB, Description::BT2100_PQ);
    {
        let mut fb = renderer.bind(&mut target).unwrap();
        let mut frame = renderer
            .render(&mut fb, (n, 1).into(), Transform::Normal)
            .unwrap();
        let whole = Rectangle::from_size((n, 1).into());
        frame
            .clear(smithay::backend::renderer::Color32F::TRANSPARENT, &[whole])
            .unwrap();
        frame
            .render_texture_from_to(
                &source,
                Rectangle::from_size((n as f64, 1.0).into()),
                whole,
                &[whole],
                &[],
                Transform::Normal,
                1.0,
                Some(&program),
                &conversion.uniforms(),
            )
            .unwrap();
        let _ = frame.finish().unwrap();
    }
    let fb = renderer.bind(&mut target).unwrap();
    let mapping = renderer
        .copy_framebuffer(&fb, Rectangle::from_size((n, 1).into()), Fourcc::Abgr2101010)
        .unwrap();
    drop(fb);
    let data = renderer.map_texture(&mapping).unwrap().to_vec();
    for (i, c) in colors.iter().enumerate() {
        let quantized = c.map(|v| (v * 255.0).round() / 255.0);
        let expected = color::convert_premultiplied(&Description::SRGB, &Description::BT2100_PQ, quantized);
        let px = u32::from_le_bytes(data[i * 4..i * 4 + 4].try_into().unwrap());
        let got = [px & 0x3ff, (px >> 10) & 0x3ff, (px >> 20) & 0x3ff];
        for ch in 0..3 {
            let want = (expected[ch] * 1023.0).round() as i32;
            assert!(
                (got[ch] as i32 - want).abs() <= 1,
                "color {i} {c:?} channel {ch}: {} vs {want}",
                got[ch]
            );
        }
    }
}
