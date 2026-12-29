// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Buffers that the GPU still draws when their program commits them, as
//! slow games do. On a GPU only: `REIKA_HEADLESS_GPU=1`.

mod common;

use std::{
    io::{BufRead, BufReader},
    os::fd::{AsFd, AsRawFd, OwnedFd},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use common::*;
use smithay::{
    backend::{
        allocator::{
            Allocator, Fourcc, Modifier,
            dmabuf::{AsDmabuf, Dmabuf, DmabufFlags},
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::NodeType,
        egl::{EGLContext, EGLDevice, EGLDisplay},
        renderer::{Bind, Frame, Renderer, gles::GlesRenderer},
    },
    reexports::gbm::Device,
    utils::{DeviceFd, Rectangle, Transform},
};

const RED: u32 = 0xffff_0000;
const GREEN: u32 = 0xff00_ff00;
const BLUE: u32 = 0xff00_00ff;
const SIZE: (i32, i32) = (300, 200);
/// How often the slow program draws the buffer over.
const PIECES: usize = 40;
/// What it is told, and what it says once the GPU has all of its work.
const STRIDE: &str = "REIKA_TEST_STRIDE";
const NODE: &str = "REIKA_TEST_NODE";
const SENT: &str = "all of it is sent";

/// Green in the end, after a lot of work.
const SLOW: &str = "
precision highp float;
//_DEFINES_
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
void main() {
    float x = v_coords.x;
    for (int j = 0; j < 10; j++) {
        for (int i = 0; i < 4000; i++) {
            x = fract(sin(x * 12.9898 + v_coords.y) * 43758.5453);
        }
    }
    // Too little to see, but the driver has to work it out.
    gl_FragColor = vec4(x * 0.001, 1.0, 0.0, 1.0) * alpha;
}
";

/// A window with a frame, in one color, at a place.
fn window(f: &mut Fixture, c: &mut TestClient, color: u32, at: (i32, i32)) -> TestWindow {
    let w = c.toplevel(true);
    f.roundtrip(c);
    for _ in 0..2 {
        c.ack_and_draw(&w, Some(SIZE), color);
        f.roundtrip(c);
    }
    f.state.place(&f.window(&w), at.into());
    f.state.after_round();
    w
}

/// How many pixels of each color the output shows.
fn shown(f: &mut Fixture, colors: [u32; 3]) -> [usize; 3] {
    f.render();
    let pixels = f
        .state
        .backend
        .headless()
        .unwrap()
        .snapshot("HEADLESS-1")
        .unwrap()
        .pixels;
    colors.map(|c| pixels.iter().filter(|p| **p == c).count())
}

fn open(path: &Path) -> GbmDevice<DeviceFd> {
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    Device::new(DeviceFd::from(OwnedFd::from(file))).unwrap()
}

/// Not a test: the slow program of the one below, which starts it with the
/// buffer as its standard input.
#[test]
fn slow_drawing() {
    let (Some(stride), Some(node)) = (std::env::var_os(STRIDE), std::env::var_os(NODE)) else {
        return;
    };
    let fd = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
    let stride = stride.to_str().unwrap().parse().unwrap();
    let mut buffer = Dmabuf::builder(SIZE, Fourcc::Xrgb8888, Modifier::Linear, DmabufFlags::empty());
    buffer.add_plane(fd, 0, stride);
    let mut dmabuf = buffer.build().unwrap();
    // Safety: the display lives as long as the renderer that uses it.
    let display = unsafe { EGLDisplay::new(open(Path::new(&node))).unwrap() };
    let mut renderer = unsafe { GlesRenderer::new(EGLContext::new(&display).unwrap()).unwrap() };
    let program = renderer.compile_custom_pixel_shader(SLOW, &[]).unwrap();
    // Many short pieces of work: a single long one would hold the desktop
    // that runs the test up.
    for _ in 0..PIECES {
        let mut target = renderer.bind(&mut dmabuf).unwrap();
        let mut frame = renderer
            .render(&mut target, SIZE.into(), Transform::Normal)
            .unwrap();
        frame
            .render_pixel_shader_to(
                &program,
                Rectangle::from_size((f64::from(SIZE.0), f64::from(SIZE.1)).into()),
                Rectangle::from_size(SIZE.into()),
                SIZE.into(),
                None,
                1.0,
                &[],
            )
            .unwrap();
        let _ = frame.finish().unwrap();
    }
    println!("{SENT}");
    // The driver drops what is left when the program ends.
    while !is_finished(&dmabuf) {
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Whether the GPU has finished drawing a buffer.
fn is_finished(dmabuf: &Dmabuf) -> bool {
    dmabuf.handles().all(|fd| {
        let mut poll = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // Safety: one valid entry.
        unsafe { libc::poll(&mut poll, 1, 0) == 1 }
    })
}

#[test]
fn a_slow_program_does_not_hold_the_others_up() {
    if std::env::var_os("REIKA_HEADLESS_GPU").is_none_or(|v| v != "1") {
        return;
    }
    let mut f = Fixture::new(&["800x600"]);
    let mut slow = f.client();
    let mut other = f.client();
    let game = window(&mut f, &mut slow, RED, (20, 40));
    let app = window(&mut f, &mut other, RED, (420, 40));

    // The slow program draws in another process, as a real one does: the
    // driver puts all of one process's work in one line.
    let display = f
        .state
        .backend
        .renderer()
        .unwrap()
        .egl_context()
        .display()
        .clone();
    let node = EGLDevice::device_for_display(&display)
        .unwrap()
        .try_get_render_node()
        .unwrap()
        .expect("a render node");
    let path = node.dev_path_with_type(NodeType::Render).unwrap();
    let dmabuf = GbmAllocator::new(open(&path), GbmBufferFlags::RENDERING)
        .create_buffer(
            SIZE.0 as u32,
            SIZE.1 as u32,
            Fourcc::Xrgb8888,
            &[Modifier::Linear],
        )
        .unwrap()
        .export()
        .unwrap();
    let wl_buffer = slow.dmabuf(&dmabuf);
    f.roundtrip(&mut slow);
    let fd = dmabuf.handles().next().unwrap().try_clone_to_owned().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "slow_drawing", "--nocapture"])
        .env(STRIDE, dmabuf.strides().next().unwrap().to_string())
        .env(NODE, &path)
        .stdin(fd)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(lines.any(|l| l.unwrap().contains(SENT)), "the slow program ended");

    let started = Instant::now();
    game.surface.attach(Some(&wl_buffer), 0, 0);
    game.surface.damage_buffer(0, 0, SIZE.0, SIZE.1);
    game.surface.commit();
    let answered = slow.frame(&game.surface);
    f.roundtrip(&mut slow);
    assert!(!is_finished(&dmabuf), "too fast to test anything");

    // The other program is shown meanwhile, and the last picture stays: the
    // loop has not heard yet that the buffer is finished.
    let blue = other.buffer(SIZE, BLUE);
    app.surface.attach(Some(&blue), 0, 0);
    app.surface.damage_buffer(0, 0, SIZE.0, SIZE.1);
    app.surface.commit();
    f.roundtrip(&mut other);
    let area = (SIZE.0 * SIZE.1) as usize;
    let [red, green, blue] = shown(&mut f, [RED, GREEN, BLUE]);
    assert!(red > area / 2 && blue > area / 2, "{red} {blue}");
    assert_eq!(green, 0);
    f.roundtrip(&mut slow);
    assert_eq!(answered.load(Ordering::Relaxed), 0, "not shown yet");

    // Then its own picture.
    let drawn = f.pump_until(Duration::from_secs(20), |_| is_finished(&dmabuf));
    assert!(drawn, "still drawing after {:?}", started.elapsed());
    f.roundtrip(&mut slow);
    let [red, green, _] = shown(&mut f, [RED, GREEN, BLUE]);
    assert!(red == 0 && green > area / 2, "{red} {green}");
    f.roundtrip(&mut slow);
    assert_eq!(answered.load(Ordering::Relaxed), 1);
    assert!(child.wait().unwrap().success());
}
