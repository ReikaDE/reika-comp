// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Capturing outputs, windows, and the cursor (`ext-image-copy-capture-v1`),
//! for clients with the `capture` privilege.
//!
//! - **Every capture is drawn again** from the elements an output or window
//!   is drawn from, into the client's buffer, as 8-bit sRGB whatever the
//!   output shows. Nothing reads a scanout buffer, so a fullscreen game that
//!   is scanned out directly is captured like anything else.
//! - **Captures are drawn after a round, not with the outputs.** The first
//!   frame of a session is drawn at once. Later ones wait until something in
//!   them changed, and come at most at the output's refresh rate (tearing
//!   outputs draw more often than that). Each session has its own damage.
//! - **A window** is captured without its frame, its popups, and anything
//!   over it. Windows that are not drawn get frame callbacks from their
//!   capture, or they would not draw anything new.
//! - **While locked, nothing is captured,** not even the lock surface. A
//!   session that has had a frame gets one black frame, and then waits:
//!   `xdg-desktop-portal-wlr` ends a screencast when a frame fails, and
//!   without the black frame, viewers would keep seeing the last picture.
//!   The first frame of any other session fails, so that a screenshot does
//!   not wait to be taken at the unlocking. An output that is off, or held,
//!   is the same, without the black frame.

use std::time::{Duration, Instant};

use smithay::{
    backend::{
        allocator::Fourcc,
        egl::EGLDevice,
        renderer::{
            Bind, BufferType, ExportMem, Offscreen, TextureMapping, buffer_type,
            damage::OutputDamageTracker,
            element::Element,
            gles::{GlesRenderer, GlesTexture},
            sync::SyncPoint,
        },
    },
    output::{Output, WeakOutput},
    reexports::{
        calloop::{
            Interest, Mode, PostAction, RegistrationToken,
            generic::Generic,
            timer::{TimeoutAction, Timer},
        },
        wayland_server::{
            DisplayHandle, Resource,
            protocol::{wl_buffer::WlBuffer, wl_pointer::WlPointer, wl_shm},
        },
    },
    utils::{Buffer as BufferCoords, Clock, Logical, Monotonic, Physical, Point, Rectangle, Size, Transform},
    wayland::{
        dmabuf::get_dmabuf,
        foreign_toplevel_list::ForeignToplevelHandle,
        image_capture_source::{
            ImageCaptureSource, ImageCaptureSourceHandler, OutputCaptureSourceHandler,
            OutputCaptureSourceState, ToplevelCaptureSourceHandler, ToplevelCaptureSourceState,
        },
        image_copy_capture::{
            BufferConstraints, CaptureFailureReason, CursorSession, CursorSessionRef, DmabufConstraints,
            Frame, FrameRef, ImageCopyCaptureHandler, ImageCopyCaptureState, Session, SessionRef,
        },
        shm::{with_buffer_contents, with_buffer_contents_mut},
    },
};

use crate::{
    backend::Backend,
    color::Description,
    privilege::{self, Group},
    render::{self, OutputRenderElement},
    shell::{Hit, ReikaWindow},
    state::Reika,
};

/// What captures are drawn in.
const COLOR: Description = Description::SRGB;

const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
const TRANSPARENT: [f32; 4] = [0.0; 4];

/// How often at most a window that is not drawn gets frame callbacks, and
/// the rate of captures where no output says another.
const SIXTIETH: Duration = Duration::from_nanos(16_666_667);

pub struct CaptureState {
    outputs: OutputCaptureSourceState,
    toplevels: ToplevelCaptureSourceState,
    copy: ImageCopyCaptureState,
    captures: Vec<Capture>,
    /// Counts the rounds in which something changed.
    changes: u64,
    /// Wakes the event loop when the next capture may be drawn.
    timer: Option<(Instant, RegistrationToken)>,
    /// What dmabufs can be captured into, once it is known.
    dmabufs: Option<Option<DmabufConstraints>>,
}

impl CaptureState {
    pub fn new(dh: &DisplayHandle) -> CaptureState {
        let allowed = |client: &_| privilege::has(client, Group::Capture);
        CaptureState {
            outputs: OutputCaptureSourceState::new_with_filter::<Reika, _>(dh, allowed),
            toplevels: ToplevelCaptureSourceState::new_with_filter::<Reika, _>(dh, allowed),
            copy: ImageCopyCaptureState::new_with_filter::<Reika, _>(dh, allowed),
            captures: Vec::new(),
            changes: 0,
            timer: None,
            dmabufs: None,
        }
    }
}

/// What a source shows, kept with the source.
#[derive(Debug, Clone)]
enum Source {
    Output(WeakOutput),
    Window(ForeignToplevelHandle),
}

/// What a source shows, while that is there.
enum Target {
    Output(Output),
    Window(ReikaWindow),
}

/// How a target is captured.
struct View {
    /// What it is on, or will be once it is shown.
    output: Option<Output>,
    size: Size<i32, Physical>,
    scale: f64,
    /// The shortest time between two captures.
    period: Duration,
    /// A window that gets no frame callbacks from an output.
    undrawn: bool,
}

/// A session is stopped when it is dropped, and its frame fails.
enum Kind {
    Image(Session),
    Cursor(CursorSession),
}

struct Capture {
    kind: Kind,
    source: Source,
    size: Size<i32, Physical>,
    scale: f64,
    /// The damage since the session's last frame.
    tracker: OutputDamageTracker,
    /// A frame that the client waits for.
    pending: Option<Frame>,
    /// It has had a frame.
    started: bool,
    /// The last frame was the black one.
    black: bool,
    /// The next frame is complete, and does not wait for a change.
    complete: bool,
    /// The changes it has looked at.
    seen: u64,
    /// When the next frame may be drawn.
    next: Instant,
    /// What shared memory captures are drawn into first.
    texture: Option<GlesTexture>,
}

/// The cursor as an image of its own.
struct CursorImage {
    size: Size<i32, Physical>,
    hotspot: Point<i32, Physical>,
    elements: Vec<OutputRenderElement>,
}

impl Capture {
    fn new(kind: Kind, source: Source, size: Size<i32, Physical>, scale: f64) -> Capture {
        Capture {
            kind,
            source,
            size,
            scale,
            tracker: OutputDamageTracker::new(size, scale, Transform::Normal),
            pending: None,
            started: false,
            black: false,
            complete: true,
            seen: 0,
            next: Instant::now(),
            texture: None,
        }
    }

    fn resize(&mut self, constraints: BufferConstraints, size: Size<i32, Physical>, scale: f64) {
        if self.size != size {
            match &self.kind {
                Kind::Image(session) => session.update_constraints(constraints),
                Kind::Cursor(session) => session.update_constraints(constraints),
            }
            self.texture = None;
        }
        (self.size, self.scale) = (size, scale);
        self.tracker = OutputDamageTracker::new(size, scale, Transform::Normal);
        self.complete = true;
    }

    /// Draws elements into a buffer. The damage tracker is a new one: the
    /// session's only keeps the damage, and what the buffer holds is not
    /// known, so it is drawn whole.
    fn draw(
        &mut self,
        renderer: &mut GlesRenderer,
        buffer: &WlBuffer,
        elements: &[OutputRenderElement],
        clear: [f32; 4],
    ) -> Result<SyncPoint, String> {
        fn text(e: impl std::fmt::Debug) -> String {
            format!("{e:?}")
        }
        let mut tracker = OutputDamageTracker::new(self.size, self.scale, Transform::Normal);
        if let Ok(dmabuf) = get_dmabuf(buffer) {
            let mut dmabuf = dmabuf.clone();
            let mut target = renderer.bind(&mut dmabuf).map_err(text)?;
            let result = tracker.render_output(renderer, &mut target, 0, elements, clear);
            return result.map(|r| r.sync).map_err(text);
        }

        let size = buffer_size(self.size);
        if self.texture.is_none() {
            let texture = renderer.create_buffer(Fourcc::Abgr8888, size).map_err(text)?;
            self.texture = Some(texture);
        }
        let texture = self.texture.as_mut().expect("just made");
        let mut target = renderer.bind(texture).map_err(text)?;
        tracker
            .render_output(renderer, &mut target, 0, elements, clear)
            .map_err(text)?;
        let mapping = renderer
            .copy_framebuffer(&target, Rectangle::from_size(size), Fourcc::Abgr8888)
            .map_err(text)?;
        let flipped = mapping.flipped();
        let pixels = renderer.map_texture(&mapping).map_err(text)?;
        write_shm(buffer, size, pixels, flipped)?;
        Ok(SyncPoint::signaled())
    }
}

fn buffer_size(size: Size<i32, Physical>) -> Size<i32, BufferCoords> {
    (size.w, size.h).into()
}

/// Whether a buffer still exists, and has exactly the size, and a format
/// captures are made in. Smithay could still write to the memory of a buffer
/// that was destroyed, which its client may use for something else. Smithay checks a frame against what its session asked for when the frame
/// was made, and lets larger buffers through.
fn fits(buffer: &WlBuffer, size: Size<i32, Physical>) -> bool {
    if !buffer.is_alive() {
        return false;
    }
    match buffer_type(buffer) {
        Some(BufferType::Shm) => with_buffer_contents(buffer, |_, _, data| {
            (data.width, data.height) == (size.w, size.h)
                && matches!(data.format, wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888)
        })
        .unwrap_or(false),
        Some(BufferType::Dma) => {
            use smithay::backend::allocator::Buffer;
            get_dmabuf(buffer).is_ok_and(|d| d.size() == buffer_size(size))
        }
        _ => false,
    }
}

/// Copies RGBA rows (as GL has them) into a shared memory buffer, as BGRA.
fn write_shm(
    buffer: &WlBuffer,
    size: Size<i32, BufferCoords>,
    pixels: &[u8],
    flipped: bool,
) -> Result<(), String> {
    let (w, h) = (size.w as usize, size.h as usize);
    let row = w * 4;
    if pixels.len() < row * h {
        return Err("too few pixels were read back".into());
    }
    with_buffer_contents_mut(buffer, |ptr, len, data| {
        let (Ok(offset), Ok(stride)) = (usize::try_from(data.offset), usize::try_from(data.stride)) else {
            return Err("the buffer's layout is invalid".to_string());
        };
        let end = h
            .checked_sub(1)
            .and_then(|rows| rows.checked_mul(stride))
            .and_then(|start| start.checked_add(offset)?.checked_add(row));
        if stride < row || end.is_none_or(|end| end > len) {
            return Err("the buffer's pool is too small".to_string());
        }
        let opaque = data.format == wl_shm::Format::Xrgb8888;
        let mut line = vec![0u8; row];
        for y in 0..h {
            // GL textures are stored bottom row first.
            let from = if flipped { y } else { h - 1 - y };
            let from = &pixels[from * row..][..row];
            for (to, from) in line
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(from.as_chunks::<4>().0)
            {
                let [r, g, b, a] = *from;
                *to = [b, g, r, if opaque { 0xff } else { a }];
            }
            // Safety: every row ends at or before `end`, which is in the
            // pool. The client may change the pool meanwhile, so it is only
            // written through the pointer, never borrowed.
            unsafe { std::ptr::copy_nonoverlapping(line.as_ptr(), ptr.add(offset + y * stride), row) };
        }
        Ok(())
    })
    .map_err(|e| format!("{e:?}"))?
}

/// The cursor, at the origin of an image that it fills.
fn cursor_image(state: &Reika, renderer: &mut GlesRenderer, scale: f64) -> Option<CursorImage> {
    let at_origin = render::cursor_elements(state, renderer, Point::default(), scale, COLOR);
    let area = at_origin
        .iter()
        .map(|e| e.geometry(scale.into()))
        .reduce(|a, b| a.merge(b))
        .filter(|area| !area.is_empty())?;
    let hotspot = Point::default() - area.loc;
    Some(CursorImage {
        size: area.size,
        hotspot,
        elements: render::cursor_elements(state, renderer, hotspot.to_f64(), scale, COLOR),
    })
}

impl Reika {
    fn capture_target(&self, source: &Source) -> Option<Target> {
        match source {
            Source::Output(output) => {
                let output = output.upgrade()?;
                let there = self.space.outputs().any(|o| *o == output);
                there.then_some(Target::Output(output))
            }
            Source::Window(handle) => self.window_of(handle).map(Target::Window),
        }
    }

    /// An output that shows nothing.
    fn is_dark(&self, output: &Output) -> bool {
        !self.is_on(output) || self.backend.is_held(output)
    }

    /// `None` while there is nothing to capture.
    fn capture_view(&self, target: &Target) -> Option<View> {
        let output = match target {
            Target::Output(output) => Some(output.clone()),
            Target::Window(window) => self.window_output(window),
        };
        let mode = output.as_ref().and_then(|o| o.current_mode());
        let refresh = mode.map(|m| m.refresh).filter(|r| *r > 0);
        let mut period = refresh.map_or(SIXTIETH, |r| Duration::from_secs_f64(1000.0 / f64::from(r)));
        let scale = output
            .as_ref()
            .map_or(1.0, |o| o.current_scale().fractional_scale());
        let mut undrawn = false;
        let size = match target {
            Target::Output(_) => mode?.size,
            Target::Window(window) => {
                undrawn = !self.space.elements().any(|w| w == window)
                    || self
                        .space
                        .outputs_for_element(window)
                        .iter()
                        .all(|o| self.is_dark(o));
                if undrawn {
                    period = period.max(SIXTIETH);
                }
                window.client_geometry().size.to_physical_precise_round(scale)
            }
        };
        (size.w > 0 && size.h > 0).then_some(View {
            output,
            size,
            scale,
            period,
            undrawn,
        })
    }

    /// Where the cursor's hotspot is on a target, if the cursor is on it.
    fn cursor_on(&self, target: &Target, scale: f64) -> Option<Point<f64, Physical>> {
        if self.is_locked() {
            return None;
        }
        let pointer = self.seat.get_pointer().expect("pointer").current_location();
        let area: Rectangle<i32, Logical> = match target {
            Target::Output(output) => self.space.output_geometry(output)?,
            Target::Window(window) => {
                let hit = self.hit(pointer)?;
                if !matches!(hit, Hit::Window { window: w, .. } if w == *window) {
                    return None;
                }
                let loc = self.space.element_location(window)? + window.frame_offset();
                Rectangle::new(loc, window.client_geometry().size)
            }
        };
        let area = area.to_f64();
        area.contains(pointer)
            .then(|| (pointer - area.loc).to_physical(scale))
    }

    /// Runs something that draws, if there is a renderer. The backend is
    /// taken out meanwhile.
    fn with_renderer<T>(&mut self, f: impl FnOnce(&Reika, &mut GlesRenderer) -> T) -> Option<T> {
        let mut backend = std::mem::replace(&mut self.backend, Backend::None);
        let result = backend.renderer().map(|renderer| f(self, renderer));
        self.backend = backend;
        result
    }

    /// What a client's buffers have to be like.
    fn buffer_constraints(&mut self, size: Size<i32, Physical>) -> BufferConstraints {
        if self.capture.dmabufs.is_none() {
            self.capture.dmabufs = self.with_renderer(|_, renderer| dmabuf_constraints(renderer));
        }
        BufferConstraints {
            size: buffer_size(size),
            shm: vec![wl_shm::Format::Xrgb8888, wl_shm::Format::Argb8888],
            // Clients can only make them with the linux-dmabuf global.
            dma: self
                .capture
                .dmabufs
                .clone()
                .flatten()
                .filter(|_| self.backend.has_dmabufs()),
        }
    }

    /// Runs after every round, before the outputs are drawn: ends sessions
    /// whose output or window is gone, and draws the captures that are due.
    pub fn refresh_captures(&mut self) {
        self.capture.copy.cleanup();
        if self.capture.captures.is_empty() {
            return;
        }
        if self.needs_redraw {
            self.capture.changes += 1;
        }
        // The same time for all of it: between two readings, a capture could
        // be too early for one and not for the other, and never be drawn.
        let now = Instant::now();
        let mut captures = std::mem::take(&mut self.capture.captures);
        captures.retain_mut(|capture| self.refresh_capture(capture, now));
        // The others wait for a change or a request, not for a time.
        let changes = self.capture.changes;
        let due = captures
            .iter()
            .filter(|c| c.pending.is_some() && (c.complete || c.seen < changes))
            .map(|c| c.next)
            .filter(|next| *next > now)
            .min();
        self.capture.captures = captures;
        if let Some(due) = due {
            self.wake_for_captures(due);
        }
    }

    /// Makes sure that a round runs at `due`, which draws the captures.
    fn wake_for_captures(&mut self, due: Instant) {
        if let Some((at, token)) = self.capture.timer.take() {
            if at <= due {
                self.capture.timer = Some((at, token));
                return;
            }
            self.loop_handle.remove(token);
        }
        let wake = |_, _: &mut (), state: &mut Reika| {
            state.capture.timer = None;
            TimeoutAction::Drop
        };
        match self.loop_handle.insert_source(Timer::from_deadline(due), wake) {
            Ok(token) => self.capture.timer = Some((due, token)),
            Err(e) => tracing::warn!("captures wait for the next event: {e}"),
        }
    }

    /// False when the session ends.
    fn refresh_capture(&mut self, capture: &mut Capture, now: Instant) -> bool {
        let Some(target) = self.capture_target(&capture.source) else {
            return false;
        };
        let Some(view) = self.capture_view(&target) else {
            return true;
        };
        let cursor = self.cursor_on(&target, view.scale);

        let mut image = None;
        let mut size = view.size;
        if let Kind::Cursor(session) = &capture.kind {
            if cursor.is_some() {
                image = self
                    .with_renderer(|s, r| cursor_image(s, r, view.scale))
                    .flatten();
            }
            let Some(image) = &image else {
                // Elsewhere, or hidden: its image is none of the client's
                // business, so frames wait.
                session.set_cursor_pos(None);
                return true;
            };
            size = image.size;
        }
        if (capture.size, capture.scale) != (size, view.scale) {
            capture.resize(self.buffer_constraints(size), size, view.scale);
        }
        if let (Kind::Cursor(session), Some(image), Some(at)) = (&capture.kind, &image, cursor) {
            session.set_cursor_hotspot((image.hotspot.x, image.hotspot.y));
            let at = at.to_i32_round::<i32>();
            session.set_cursor_pos(Some((at.x, at.y).into()));
        }

        let Some(frame) = &capture.pending else {
            return true;
        };
        let buffer = frame.buffer();
        if !fits(&buffer, size) {
            fail(capture, CaptureFailureReason::BufferConstraints);
            return true;
        }
        if self.is_locked() {
            // (The cursor is nowhere then, see above.)
            if !capture.started {
                fail(capture, CaptureFailureReason::Unknown);
            } else if !capture.black {
                let drawn = self.with_renderer(|_, r| capture.draw(r, &buffer, &[], BLACK));
                let whole = vec![Rectangle::from_size(buffer_size(size))];
                self.finish_capture(capture, drawn, whole);
                (capture.black, capture.complete) = (true, true);
            }
            return true;
        }
        if let Target::Output(output) = &target
            && matches!(capture.kind, Kind::Image(_))
            && self.is_dark(output)
        {
            if !capture.started {
                fail(capture, CaptureFailureReason::Unknown);
            }
            return true;
        }

        let changed = capture.complete || capture.seen < self.capture.changes;
        if !changed || now < capture.next {
            return true;
        }
        capture.seen = self.capture.changes;
        capture.next = now + view.period;

        let paint = matches!(&capture.kind, Kind::Image(s) if s.draw_cursor());
        let drawn = self.with_renderer(|state, renderer| {
            let (elements, clear) = match (image, &target) {
                (Some(image), _) => (image.elements, TRANSPARENT),
                (None, Target::Output(output)) => (
                    render::scene(state, renderer, output, COLOR, paint),
                    render::background(state, COLOR),
                ),
                (None, Target::Window(window)) => {
                    let mut elements = match cursor.filter(|_| paint) {
                        Some(at) => render::cursor_elements(state, renderer, at, view.scale, COLOR),
                        None => Vec::new(),
                    };
                    elements.extend(render::window_content(renderer, window, view.scale, COLOR));
                    (elements, TRANSPARENT)
                }
            };
            // Always asked for, so that the next damage is from here on.
            let damage = match capture.tracker.damage_output(1, &elements) {
                Ok((damage, _)) => damage.cloned().unwrap_or_default(),
                Err(e) => return Some((Err(format!("{e:?}")), Vec::new())),
            };
            let whole = Rectangle::from_size(buffer_size(size));
            let damage = match capture.complete {
                true => vec![whole],
                false => damage
                    .into_iter()
                    .map(|d| Rectangle::new((d.loc.x, d.loc.y).into(), buffer_size(d.size)))
                    .filter_map(|d| d.intersection(whole))
                    .collect(),
            };
            (!damage.is_empty()).then(|| (capture.draw(renderer, &buffer, &elements, clear), damage))
        });

        // A window that shows nowhere draws its next frame for this.
        if let (Target::Window(window), Some(output), true) = (&target, &view.output, view.undrawn) {
            let time = self.start_time.elapsed();
            window
                .0
                .send_frame(output, time, Some(Duration::ZERO), |_, _| Some(output.clone()));
        }
        match drawn {
            Some(Some((drawn, damage))) => self.finish_capture(capture, Some(drawn), damage),
            // Nothing in it changed.
            Some(None) => {}
            None => self.finish_capture(capture, None, Vec::new()),
        }
        true
    }

    /// Tells the client that its frame is ready, once the GPU is done, or
    /// that it failed. `None`: there is no renderer.
    fn finish_capture(
        &mut self,
        capture: &mut Capture,
        drawn: Option<Result<SyncPoint, String>>,
        damage: Vec<Rectangle<i32, BufferCoords>>,
    ) {
        let drawn = drawn.unwrap_or_else(|| Err("no renderer".into()));
        let sync = match drawn {
            Ok(sync) => sync,
            Err(e) => {
                tracing::warn!("capture: {e}");
                // Its damage is lost.
                capture.complete = true;
                fail(capture, CaptureFailureReason::Unknown);
                return;
            }
        };
        let Some(frame) = capture.pending.take() else {
            return;
        };
        if !capture.started {
            let source = match &capture.source {
                Source::Output(o) => o.upgrade().map(|o| o.name()).unwrap_or_default(),
                Source::Window(handle) => handle.title(),
            };
            let dmabuf = get_dmabuf(&frame.buffer()).is_ok();
            let cursor = matches!(capture.kind, Kind::Cursor(_));
            tracing::info!(source, cursor, dmabuf, size = ?capture.size, "capturing");
        }
        (capture.started, capture.black, capture.complete) = (true, false, false);

        let time: Duration = Clock::<Monotonic>::new().now().into();
        let fence = if sync.is_reached() { None } else { sync.export() };
        let Some(fence) = fence else {
            // Reached, or cannot be waited for in the event loop.
            if let Err(e) = sync.wait() {
                tracing::warn!("waiting for a capture: {e:?}");
            }
            frame.success(Transform::Normal, damage, time);
            return;
        };
        let mut done = Some((frame, damage));
        let source = Generic::new(fence, Interest::READ, Mode::OneShot);
        let inserted = self.loop_handle.insert_source(source, move |_, _, _| {
            if let Some((frame, damage)) = done.take() {
                frame.success(Transform::Normal, damage, time);
            }
            Ok(PostAction::Remove)
        });
        if let Err(e) = inserted {
            // The frame was dropped with the source, and so failed.
            tracing::warn!("a capture's fence: {e}");
            capture.complete = true;
        }
    }
}

fn fail(capture: &mut Capture, reason: CaptureFailureReason) {
    if let Some(frame) = capture.pending.take() {
        frame.fail(reason);
    }
}

/// The 8-bit dmabufs that can be drawn into; none with software rendering.
fn dmabuf_constraints(renderer: &GlesRenderer) -> Option<DmabufConstraints> {
    let context = renderer.egl_context();
    let device = EGLDevice::device_for_display(context.display()).ok()?;
    let node = device.try_get_render_node().ok().flatten()?;
    let can_draw = context.dmabuf_render_formats();
    let formats: Vec<_> = [Fourcc::Xrgb8888, Fourcc::Argb8888]
        .into_iter()
        .map(|code| {
            let modifiers = can_draw.iter().filter(|f| f.code == code).map(|f| f.modifier);
            (code, modifiers.collect::<Vec<_>>())
        })
        .filter(|(_, modifiers)| !modifiers.is_empty())
        .collect();
    (!formats.is_empty()).then_some(DmabufConstraints { node, formats })
}

impl ImageCaptureSourceHandler for Reika {}

impl OutputCaptureSourceHandler for Reika {
    fn output_capture_source_state(&mut self) -> &mut OutputCaptureSourceState {
        &mut self.capture.outputs
    }

    fn output_source_created(&mut self, source: ImageCaptureSource, output: &Output) {
        let output = Source::Output(output.downgrade());
        source.user_data().insert_if_missing(|| output);
    }
}

impl ToplevelCaptureSourceHandler for Reika {
    fn toplevel_capture_source_state(&mut self) -> &mut ToplevelCaptureSourceState {
        &mut self.capture.toplevels
    }

    fn toplevel_source_created(&mut self, source: ImageCaptureSource, toplevel: ForeignToplevelHandle) {
        source.user_data().insert_if_missing(|| Source::Window(toplevel));
    }
}

impl Reika {
    /// What a client's source shows, and how. `None` if that is gone.
    fn look_up(&self, source: &ImageCaptureSource) -> Option<(Source, View)> {
        let source = source.user_data().get::<Source>()?.clone();
        let view = self.capture_view(&self.capture_target(&source)?)?;
        Some((source, view))
    }

    /// The size of the cursor's image before it is known: it is only told
    /// once the cursor is on the source.
    fn nominal_cursor(&self, scale: f64) -> Size<i32, Physical> {
        let size = (f64::from(self.cursors.borrow().size) * scale).round().max(1.0) as i32;
        (size, size).into()
    }
}

impl ImageCopyCaptureHandler for Reika {
    fn image_copy_capture_state(&mut self) -> &mut ImageCopyCaptureState {
        &mut self.capture.copy
    }

    fn capture_constraints(&mut self, source: &ImageCaptureSource) -> Option<BufferConstraints> {
        let (_, view) = self.look_up(source)?;
        Some(self.buffer_constraints(view.size))
    }

    fn cursor_capture_constraints(
        &mut self,
        source: &ImageCaptureSource,
        _pointer: &WlPointer,
    ) -> Option<BufferConstraints> {
        let (_, view) = self.look_up(source)?;
        Some(self.buffer_constraints(self.nominal_cursor(view.scale)))
    }

    fn new_session(&mut self, session: Session) {
        // Dropped, and so stopped, if it is gone.
        if let Some((source, view)) = self.look_up(&session.source()) {
            let capture = Capture::new(Kind::Image(session), source, view.size, view.scale);
            self.capture.captures.push(capture);
        }
    }

    fn new_cursor_session(&mut self, session: CursorSession) {
        if let Some((source, view)) = self.look_up(&session.source()) {
            let size = self.nominal_cursor(view.scale);
            let capture = Capture::new(Kind::Cursor(session), source, size, view.scale);
            self.capture.captures.push(capture);
        }
    }

    fn frame(&mut self, session: &SessionRef, frame: Frame) {
        let is_its = |c: &&mut Capture| matches!(&c.kind, Kind::Image(s) if *s == *session);
        match self.capture.captures.iter_mut().find(is_its) {
            // Drawn after this round.
            Some(capture) => capture.pending = Some(frame),
            None => frame.fail(CaptureFailureReason::Stopped),
        }
    }

    fn cursor_frame(&mut self, session: &CursorSessionRef, frame: Frame) {
        let is_its = |c: &&mut Capture| matches!(&c.kind, Kind::Cursor(s) if *s == *session);
        match self.capture.captures.iter_mut().find(is_its) {
            Some(capture) => capture.pending = Some(frame),
            None => frame.fail(CaptureFailureReason::Stopped),
        }
    }

    fn frame_aborted(&mut self, frame: FrameRef) {
        for capture in &mut self.capture.captures {
            capture.pending.take_if(|pending| *pending == frame);
        }
    }

    fn session_destroyed(&mut self, session: SessionRef) {
        let captures = &mut self.capture.captures;
        captures.retain(|c| !matches!(&c.kind, Kind::Image(s) if *s == session));
    }

    fn cursor_session_destroyed(&mut self, session: CursorSessionRef) {
        let captures = &mut self.capture.captures;
        captures.retain(|c| !matches!(&c.kind, Kind::Cursor(s) if *s == session));
    }
}
