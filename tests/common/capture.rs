// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A screenshot and screencast program: a client of image copy capture.

use std::{
    fs::File,
    io::Write,
    os::{fd::AsFd, unix::fs::FileExt},
    time::{Duration, Instant},
};

use reika_comp::privilege::{Group, Trust};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum,
    protocol::{wl_buffer::WlBuffer, wl_output::WlOutput, wl_shm},
};
use wayland_protocols::ext::{
    foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
    image_capture_source::v1::client::{
        ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
        ext_image_capture_source_v1::ExtImageCaptureSourceV1,
        ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
    },
    image_copy_capture::v1::client::{
        ext_image_copy_capture_cursor_session_v1::{self as cursor, ExtImageCopyCaptureCursorSessionV1},
        ext_image_copy_capture_frame_v1::{self as frame, ExtImageCopyCaptureFrameV1, FailureReason},
        ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options},
        ext_image_copy_capture_session_v1::{self as session, ExtImageCopyCaptureSessionV1},
    },
};

use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};

use super::{ClientState, Fixture, TestClient};

/// What capture buffers hold before a capture.
pub const UNTOUCHED: u32 = 0x1234_5678;

#[derive(Debug, Default, Clone)]
pub struct SessionEvents {
    pub size: (u32, u32),
    /// Every size, in order; one for each `done`.
    pub sizes: Vec<(u32, u32)>,
    pub shm: Vec<wl_shm::Format>,
    pub device: Option<Vec<u8>>,
    /// Formats and their modifiers.
    pub dmabuf: Vec<(u32, Vec<u64>)>,
    pub stopped: u32,
}

/// A rectangle: x, y, width, height.
pub type Rect = (i32, i32, i32, i32);

#[derive(Debug, Default, Clone)]
pub struct FrameEvents {
    pub ready: u32,
    pub failed: Vec<FailureReason>,
    pub damage: Vec<Rect>,
    pub time: Option<Duration>,
}

impl FrameEvents {
    pub fn is_done(&self) -> bool {
        self.ready > 0 || !self.failed.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CursorEvent {
    Enter,
    Leave,
    Position(i32, i32),
    Hotspot(i32, i32),
}

#[derive(Debug, Default)]
pub struct CaptureEvents {
    pub sessions: Vec<SessionEvents>,
    pub frames: Vec<FrameEvents>,
    pub cursors: Vec<Vec<CursorEvent>>,
}

#[derive(Clone)]
pub struct TestSession {
    pub session: ExtImageCopyCaptureSessionV1,
    pub index: usize,
}

pub struct TestFrame {
    pub frame: ExtImageCopyCaptureFrameV1,
    pub index: usize,
}

/// A shared memory buffer that can be read again.
pub struct CaptureBuffer {
    pub buffer: WlBuffer,
    file: File,
    pub size: (u32, u32),
}

impl CaptureBuffer {
    /// As stored: `0xAARRGGBB` in both formats.
    pub fn pixels(&self) -> Vec<u32> {
        let mut bytes = vec![0; (self.size.0 * self.size.1 * 4) as usize];
        self.file.read_exact_at(&mut bytes, 0).expect("shm read");
        let pixels = bytes.as_chunks::<4>().0.iter();
        pixels.map(|p| u32::from_le_bytes(*p)).collect()
    }

    pub fn pixel(&self, x: u32, y: u32) -> u32 {
        self.pixels()[(y * self.size.0 + x) as usize]
    }

    /// Makes the memory smaller than the pool says.
    pub fn truncate(&self, len: u64) {
        self.file.set_len(len).expect("truncate");
    }

    pub fn is_untouched(&self) -> bool {
        self.pixels().iter().all(|p| *p == UNTOUCHED)
    }
}

impl Fixture {
    /// A client that may capture, and list windows to capture them.
    pub fn capture_client(&mut self) -> TestClient {
        self.client_with(Trust::Direct(vec![Group::Capture, Group::Windows]))
    }

    /// Runs the event loop and the client, without drawing the outputs,
    /// until `done` or the time is over. Whether it was done.
    pub fn exchange(
        &mut self,
        c: &mut TestClient,
        time: Duration,
        done: impl Fn(&ClientState) -> bool,
    ) -> bool {
        let start = Instant::now();
        while start.elapsed() < time && !done(&c.state) {
            c.conn.flush().expect("client flush");
            self.event_loop
                .dispatch(Some(Duration::from_millis(2)), &mut self.state)
                .expect("dispatch");
            self.state.after_round();
            if let Some(guard) = c.queue.prepare_read() {
                let _ = guard.read();
            }
            c.queue.dispatch_pending(&mut c.state).expect("client dispatch");
        }
        done(&c.state)
    }

    /// Waits for a frame to be ready or to fail.
    pub fn finish(&mut self, c: &mut TestClient, frame: &TestFrame) -> FrameEvents {
        let index = frame.index;
        let done = self.exchange(c, Duration::from_secs(5), |s| s.capture.frames[index].is_done());
        assert!(done, "the frame is not done");
        c.state.capture.frames[index].clone()
    }

    /// Whether a frame still waits after some time.
    pub fn waits(&mut self, c: &mut TestClient, frame: &TestFrame) -> bool {
        let index = frame.index;
        !self.exchange(c, Duration::from_millis(120), |s| {
            s.capture.frames[index].is_done()
        })
    }

    /// Captures one frame that must be ready.
    pub fn capture(&mut self, c: &mut TestClient, session: &TestSession) -> (CaptureBuffer, FrameEvents) {
        let buffer = c.capture_buffer(session);
        let frame = c.capture_into(session, &buffer.buffer);
        let events = self.finish(c, &frame);
        assert_eq!((events.ready, &events.failed[..]), (1, &[][..]));
        frame.frame.destroy();
        self.roundtrip(c);
        (buffer, events)
    }

    /// The session of an output, once its constraints are known.
    pub fn output_session(&mut self, c: &mut TestClient, output: usize, cursor: bool) -> TestSession {
        let output = c.state.outputs[output].clone();
        let source = c.output_source(&output);
        let session = c.capture_session(&source, cursor);
        self.roundtrip(c);
        session
    }

    /// The session of the window with this title.
    pub fn window_session(&mut self, c: &mut TestClient, title: &str, cursor: bool) -> TestSession {
        let source = self.window_source(c, title);
        let session = c.capture_session(&source, cursor);
        self.roundtrip(c);
        session
    }

    pub fn window_source(&mut self, c: &mut TestClient, title: &str) -> ExtImageCaptureSourceV1 {
        if c.state.ext_windows.is_empty() {
            c.ext_list();
            self.roundtrip(c);
            self.roundtrip(c);
        }
        let mut windows = c.state.ext_windows.iter();
        let handle = windows.find(|w| w.title == title).expect("listed").handle.clone();
        c.window_source(&handle)
    }
}

impl TestClient {
    pub fn output_source(&mut self, output: &WlOutput) -> ExtImageCaptureSourceV1 {
        let manager: ExtOutputImageCaptureSourceManagerV1 =
            self.bind_global("ext_output_image_capture_source_manager_v1", 1, ());
        manager.create_source(output, &self.qh, ())
    }

    pub fn window_source(&mut self, handle: &ExtForeignToplevelHandleV1) -> ExtImageCaptureSourceV1 {
        let manager: ExtForeignToplevelImageCaptureSourceManagerV1 =
            self.bind_global("ext_foreign_toplevel_image_capture_source_manager_v1", 1, ());
        manager.create_source(handle, &self.qh, ())
    }

    fn new_session(&mut self) -> usize {
        self.state.capture.sessions.push(SessionEvents::default());
        self.state.capture.sessions.len() - 1
    }

    pub fn capture_session(&mut self, source: &ExtImageCaptureSourceV1, cursor: bool) -> TestSession {
        let manager: ExtImageCopyCaptureManagerV1 =
            self.bind_global("ext_image_copy_capture_manager_v1", 1, ());
        let index = self.new_session();
        let options = if cursor {
            Options::PaintCursors
        } else {
            Options::empty()
        };
        let session = manager.create_session(source, options, &self.qh, index);
        TestSession { session, index }
    }

    /// The cursor session's index, and its image's session.
    pub fn cursor_session(
        &mut self,
        source: &ExtImageCaptureSourceV1,
    ) -> (ExtImageCopyCaptureCursorSessionV1, usize, TestSession) {
        let manager: ExtImageCopyCaptureManagerV1 =
            self.bind_global("ext_image_copy_capture_manager_v1", 1, ());
        let pointer = self.state.pointer.clone().expect("pointer");
        let cursor = self.state.capture.cursors.len();
        self.state.capture.cursors.push(Vec::new());
        let cursor_session = manager.create_pointer_cursor_session(source, &pointer, &self.qh, cursor);
        let index = self.new_session();
        let session = cursor_session.get_capture_session(&self.qh, index);
        (cursor_session, cursor, TestSession { session, index })
    }

    pub fn session(&self, session: &TestSession) -> &SessionEvents {
        &self.state.capture.sessions[session.index]
    }

    /// A buffer as the session asked for last.
    pub fn capture_buffer(&self, session: &TestSession) -> CaptureBuffer {
        self.capture_buffer_with(self.session(session).size, wl_shm::Format::Xrgb8888)
    }

    pub fn capture_buffer_with(&self, (w, h): (u32, u32), format: wl_shm::Format) -> CaptureBuffer {
        let mut file = tempfile::tempfile().expect("shm file");
        let bytes = UNTOUCHED.to_le_bytes().repeat((w * h) as usize);
        file.write_all(&bytes).expect("shm write");
        let (w, h) = (w as i32, h as i32);
        let pool = self
            .state
            .shm()
            .create_pool(file.as_fd(), w * h * 4, &self.qh, ());
        let buffer = pool.create_buffer(0, w, h, w * 4, format, &self.qh, ());
        pool.destroy();
        CaptureBuffer {
            buffer,
            file,
            size: (w as u32, h as u32),
        }
    }

    /// The buffer of a dmabuf, through `linux-dmabuf`.
    pub fn dmabuf(&mut self, dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf) -> WlBuffer {
        use smithay::backend::allocator::Buffer;
        let global: ZwpLinuxDmabufV1 = self.bind_global("zwp_linux_dmabuf_v1", 3, ());
        let params = global.create_params(&self.qh, ());
        let modifier = u64::from(dmabuf.format().modifier);
        let planes = dmabuf.handles().zip(dmabuf.offsets()).zip(dmabuf.strides());
        for (i, ((fd, offset), stride)) in planes.enumerate() {
            let (high, low) = ((modifier >> 32) as u32, modifier as u32);
            params.add(fd, i as u32, offset, stride, high, low);
        }
        let (size, code) = (dmabuf.size(), dmabuf.format().code as u32);
        let flags = zwp_linux_buffer_params_v1::Flags::empty();
        params.create_immed(size.w, size.h, code, flags, &self.qh, ())
    }

    /// A frame without a buffer, not requested yet.
    pub fn new_frame(&mut self, session: &TestSession) -> TestFrame {
        let index = self.state.capture.frames.len();
        self.state.capture.frames.push(FrameEvents::default());
        let frame = session.session.create_frame(&self.qh, index);
        TestFrame { frame, index }
    }

    /// Requests a frame.
    pub fn capture_into(&mut self, session: &TestSession, buffer: &WlBuffer) -> TestFrame {
        let frame = self.new_frame(session);
        frame.frame.attach_buffer(buffer);
        frame.frame.capture();
        frame
    }
}

wayland_client::delegate_noop!(ClientState: ignore ZwpLinuxDmabufV1);
wayland_client::delegate_noop!(ClientState: ignore ZwpLinuxBufferParamsV1);
wayland_client::delegate_noop!(ClientState: ignore ExtImageCaptureSourceV1);
wayland_client::delegate_noop!(ClientState: ignore ExtOutputImageCaptureSourceManagerV1);
wayland_client::delegate_noop!(ClientState: ignore ExtForeignToplevelImageCaptureSourceManagerV1);
wayland_client::delegate_noop!(ClientState: ignore ExtImageCopyCaptureManagerV1);

impl Dispatch<ExtImageCopyCaptureSessionV1, usize> for ClientState {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: session::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let s = &mut state.capture.sessions[*index];
        match event {
            session::Event::BufferSize { width, height } => {
                s.size = (width, height);
                s.shm.clear();
                s.dmabuf.clear();
            }
            session::Event::ShmFormat {
                format: WEnum::Value(format),
            } => s.shm.push(format),
            session::Event::DmabufDevice { device } => s.device = Some(device),
            session::Event::DmabufFormat { format, modifiers } => {
                let modifiers = modifiers.as_chunks::<8>().0.iter();
                let modifiers = modifiers.map(|m| u64::from_ne_bytes(*m)).collect();
                s.dmabuf.push((format, modifiers));
            }
            session::Event::Done => s.sizes.push(s.size),
            session::Event::Stopped => s.stopped += 1,
            other => panic!("unexpected {other:?}"),
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, usize> for ClientState {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: frame::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let f = &mut state.capture.frames[*index];
        match event {
            frame::Event::Transform { transform } => {
                use wayland_client::protocol::wl_output::Transform;
                assert_eq!(transform, WEnum::Value(Transform::Normal));
            }
            frame::Event::Damage { x, y, width, height } => f.damage.push((x, y, width, height)),
            frame::Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                let seconds = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
                f.time = Some(Duration::new(seconds, tv_nsec));
            }
            frame::Event::Ready => f.ready += 1,
            frame::Event::Failed {
                reason: WEnum::Value(reason),
            } => f.failed.push(reason),
            other => panic!("unexpected {other:?}"),
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, usize> for ClientState {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureCursorSessionV1,
        event: cursor::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.capture.cursors[*index].push(match event {
            cursor::Event::Enter => CursorEvent::Enter,
            cursor::Event::Leave => CursorEvent::Leave,
            cursor::Event::Position { x, y } => CursorEvent::Position(x, y),
            cursor::Event::Hotspot { x, y } => CursorEvent::Hotspot(x, y),
            other => panic!("unexpected {other:?}"),
        });
    }
}
