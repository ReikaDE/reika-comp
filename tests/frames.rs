// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Shader-drawn frames: golden images and the device-pixel rules.
//!
//! Golden images are rendered with Mesa's software rasterizer and compared
//! with a small tolerance. Windows have no titles, so installed fonts do not
//! matter. Regenerate with `REIKA_UPDATE_GOLDEN=1 cargo test --test frames`
//! and look at the images before committing them.

mod common;

use std::path::PathBuf;

use common::*;
use reika_comp::{backend::headless::Snapshot, shell::FramePart, theme::Color};

const CLIENT: u32 = 0xff33_6699;

fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format!("{name}.png"))
}

fn to_rgba(shot: &Snapshot) -> Vec<u8> {
    shot.pixels
        .iter()
        .flat_map(|p| {
            let [b, g, r, _] = p.to_le_bytes();
            [r, g, b, 255]
        })
        .collect()
}

fn write_png(path: &PathBuf, w: usize, h: usize, rgba: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = std::fs::File::create(path).unwrap();
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().unwrap().write_image_data(rgba).unwrap();
}

fn read_png(path: &PathBuf) -> (usize, usize, Vec<u8>) {
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    (info.width as usize, info.height as usize, buf)
}

/// Compares with the stored image: at most 0.5 % of pixels may differ, and
/// none by more than 8 per channel (software rasterizer versions differ in
/// the last bits of the shader's erfc approximation).
fn assert_golden(name: &str, shot: &Snapshot) {
    let path = golden_path(name);
    let rgba = to_rgba(shot);
    if std::env::var_os("REIKA_UPDATE_GOLDEN").is_some() {
        write_png(&path, shot.width, shot.height, &rgba);
        return;
    }
    assert!(
        path.exists(),
        "missing {}; run with REIKA_UPDATE_GOLDEN=1",
        path.display()
    );
    let (w, h, expected) = read_png(&path);
    assert_eq!((w, h), (shot.width, shot.height), "{name}: size");
    let mut differing = 0;
    let mut worst = 0;
    for (a, b) in rgba.as_chunks::<4>().0.iter().zip(expected.as_chunks::<4>().0) {
        let d = (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap();
        if d > 1 {
            differing += 1;
        }
        worst = worst.max(d);
    }
    if differing * 200 > w * h || worst > 8 {
        let actual = std::env::temp_dir().join(format!("reika-golden-{name}.png"));
        write_png(&actual, w, h, &rgba);
        panic!(
            "{name}: {differing} pixels differ, worst by {worst}; actual image in {}",
            actual.display()
        );
    }
}

/// Two 320×160 windows, the left inactive, the right active with the
/// pointer on its close button.
fn scene(theme: &str, scale: f64) -> Snapshot {
    let output = format!("{}x{}*{scale}", (800.0 * scale) as i32, (360.0 * scale) as i32);
    let mut f = Fixture::with_theme(&[&output], theme);
    let mut c = f.client();
    let mut windows = Vec::new();
    for _ in 0..2 {
        let w = c.toplevel(true);
        f.roundtrip(&mut c);
        c.ack_and_draw(&w, Some((320, 160)), CLIENT);
        f.roundtrip(&mut c);
        windows.push(w);
    }
    for (w, x) in windows.iter().zip([40, 420]) {
        let window = f.window(w);
        f.state.space.map_element(window, (x, 80), false);
    }
    // Activate the right window again (its frame moved) and hover its close button.
    let right = f.window(&windows[1]);
    f.state.activate(&right);
    f.roundtrip(&mut c);
    for w in &windows {
        c.ack_and_draw(w, Some((320, 160)), CLIENT);
    }
    f.roundtrip(&mut c);
    f.move_pointer(420.0 + 322.0 - 1.0 - 10.0 - 13.0, 80.0 + 15.0);
    assert_eq!(f.state.frame_hover.as_ref().map(|h| h.1), Some(FramePart::Close));
    f.render();
    f.state
        .backend
        .headless()
        .unwrap()
        .snapshot("HEADLESS-1")
        .unwrap()
}

#[test]
fn golden_night_100() {
    assert_golden("night-100", &scene("night", 1.0));
}

#[test]
fn golden_night_150() {
    assert_golden("night-150", &scene("night", 1.5));
}

#[test]
fn golden_smog_100() {
    assert_golden("smog-100", &scene("smog", 1.0));
}

#[test]
fn golden_smog_150() {
    assert_golden("smog-150", &scene("smog", 1.5));
}

fn rgb(color: Color) -> u32 {
    let c = |v: f32| (v * 255.0).round() as u32;
    0xff00_0000 | c(color.r) << 16 | c(color.g) << 8 | c(color.b)
}

/// S6 rules: straight edges sit on whole device pixels. The outline column
/// is entirely the outline color and the column outside it has none of it;
/// the outline is floor(scale) wide.
#[test]
fn straight_edges_are_crisp_at_every_scale() {
    for scale in [1.0f64, 1.25, 1.5, 2.0] {
        let output = format!("{}x{}*{scale}", (800.0 * scale) as i32, (500.0 * scale) as i32);
        let mut f = Fixture::with_theme(&[&output], "night");
        let mut c = f.client();
        let w = c.toplevel(true);
        f.roundtrip(&mut c);
        c.ack_and_draw(&w, Some((300, 200)), CLIENT);
        f.roundtrip(&mut c);
        c.ack_and_draw(&w, Some((300, 200)), CLIENT);
        f.roundtrip(&mut c);
        f.render();
        let loc = f.frame_location(&w).unwrap();
        let shot = f
            .state
            .backend
            .headless()
            .unwrap()
            .snapshot("HEADLESS-1")
            .unwrap();
        let cyan = rgb(f.state.theme.color("cyan"));

        // Left outline: device x of the client minus the border.
        let title = (30.0 * scale).round() as usize;
        let border = scale.floor().max(1.0) as usize;
        let client_x = ((loc.x + 1) as f64 * scale).round() as usize;
        let client_y = ((loc.y + 31) as f64 * scale).round() as usize;
        let mid_y = client_y + 50;
        for k in 0..border {
            assert_eq!(
                shot.pixel(client_x - border + k, mid_y),
                cyan,
                "scale {scale}: outline column {k}"
            );
        }
        let outside = shot.pixel(client_x - border - 1, mid_y);
        assert_ne!(outside, cyan, "scale {scale}: no outline outside the frame");
        assert_eq!(
            shot.pixel(client_x, mid_y),
            CLIENT,
            "scale {scale}: client starts after the outline"
        );
        // The title bar is exactly round(30 × scale) tall above the client.
        let title_top = client_y - title;
        assert_eq!(
            shot.pixel(client_x + 2, title_top - border),
            cyan,
            "scale {scale}: top outline"
        );
    }
}

#[test]
fn glow_and_shadow_take_no_input() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let w = c.toplevel(true);
    f.roundtrip(&mut c);
    c.ack_and_draw(&w, Some((400, 300)), CLIENT);
    f.roundtrip(&mut c);
    let loc = f.frame_location(&w).unwrap();
    // 20 px left of the frame: inside the glow and shadow, outside the resize band.
    f.move_pointer(loc.x as f64 - 20.0, loc.y as f64 + 100.0);
    assert_eq!(f.state.frame_hover, None);
    assert!(
        f.state
            .window_under((loc.x as f64 - 20.0, loc.y as f64 + 100.0).into())
            .is_none()
    );
}

#[test]
fn maximized_frames_have_no_chamfer() {
    let mut f = Fixture::new(&["1280x720"]);
    let mut c = f.client();
    let w = c.toplevel(true);
    f.roundtrip(&mut c);
    c.ack_and_draw(&w, Some((400, 300)), CLIENT);
    f.roundtrip(&mut c);
    w.toplevel.set_maximized();
    f.roundtrip(&mut c);
    c.ack_and_draw(&w, None, CLIENT);
    f.roundtrip(&mut c);
    f.render();
    let shot = f
        .state
        .backend
        .headless()
        .unwrap()
        .snapshot("HEADLESS-1")
        .unwrap();
    // The top-right corner pixel is outline, not cut away.
    assert_eq!(shot.pixel(1279, 0), rgb(f.state.theme.color("cyan")));
}

/// Phase 2 exit test: a translucent terminal showed the frame's client
/// ground instead of the windows behind it. A framed window blends with what
/// is behind it as one without a frame does, up to its edges.
#[test]
fn translucent_contents_show_what_is_behind_the_window() {
    const HALF: u32 = 0x8000_0080; // Premultiplied.
    for scale in [1.0f64, 1.5, 2.0] {
        let output = format!("{}x{}*{scale}", (800.0 * scale) as i32, (600.0 * scale) as i32);
        let mut f = Fixture::with_theme(&[&output], "night");
        let mut c = f.client();
        let mut add = |f: &mut Fixture, framed: bool, size, color, at: (i32, i32)| {
            let w = c.toplevel(framed);
            f.roundtrip(&mut c);
            c.ack_and_draw(&w, Some(size), color);
            f.roundtrip(&mut c);
            let window = f.window(&w);
            f.state.space.map_element(window.clone(), at, false);
            assert_eq!(window.has_frame(), framed);
            w
        };
        add(&mut f, false, (800, 600), 0xff00_ff00, (0, 0));
        add(&mut f, false, (100, 100), HALF, (20, 20));
        let framed = add(&mut f, true, (300, 200), HALF, (300, 200));
        let window = f.window(&framed);
        f.state.activate(&window); // With its glow.
        f.roundtrip(&mut c);
        c.ack_and_draw(&framed, Some((300, 200)), HALF);
        f.roundtrip(&mut c);
        assert!(window.is_activated());
        f.render();
        let headless = f.state.backend.headless().unwrap();
        let shot = headless.snapshot("HEADLESS-1").unwrap();
        let px = |v: i32| (v as f64 * scale).round() as usize;
        let bare = shot.pixel(px(70), px(70));
        assert_eq!(bare & 0xff, 0x80, "scale {scale}: {bare:08x}");

        // The client area: inside a 1 px outline and the 30 px title bar.
        let (x0, y0) = (px(301), px(231));
        let (x1, y1) = (x0 + px(300) - 1, y0 + px(200) - 1);
        for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1), (px(450), px(330))] {
            assert_eq!(shot.pixel(x, y), bare, "scale {scale}: at {x}, {y}");
        }
        // The outline is still there right beside it.
        let cyan = rgb(f.state.theme.color("cyan"));
        assert_eq!(shot.pixel(x0 - 1, px(330)), cyan, "scale {scale}");
        assert_eq!(shot.pixel(px(450), y1 + 1), cyan, "scale {scale}");
    }
}
