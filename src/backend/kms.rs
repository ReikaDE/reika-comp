// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! KMS backend: Reika on the hardware, from a text console.
//!
//! - **Session:** libseat (through logind or seatd) opens the GPU and input
//!   devices without root, and pauses the compositor while another virtual
//!   terminal is shown. Ctrl+Alt+F1 to F12 always switch terminals.
//! - **Displays:** the primary GPU (the one that showed the boot console, or
//!   `REIKA_DRM_DEVICE`) drives its connected outputs through Smithay's DRM
//!   output manager, rendering with GLES on GBM. Outputs of other GPUs are
//!   logged and not driven yet.
//! - **Frames:** an output renders when something changed and its previous
//!   frame has been shown, 60 % into the next refresh, so clients get the
//!   first part of the frame to draw. Without a change, they still hear at
//!   most once per refresh that they may draw.
//! - **Outputs** come and go with udev events; every device change checks
//!   the connected outputs again, so a mode list that arrives late (after a
//!   replug, previous attempt) still gets the right mode.
//! - **Signaling:** each output is set to SDR (`Colorspace` default, no HDR
//!   metadata) and VRR off explicitly, so a state left by an earlier session
//!   does not stay (previous attempt: a monitor stayed in HDR).
//! - **Color curves** of the CRTCs (`PIPE_COLORS`) are cleared at the start
//!   and whenever the session is shown again. Smithay never sets them, and
//!   KWin leaves its own there. Its HDR curve made SDR look washed out, on
//!   whichever monitor got that CRTC.
//! - **Leaving:** the DRM device is dropped before the session, so the
//!   display state is restored (changed properties only, fork patch) and DRM
//!   master is released before the terminal comes back. The restore brings
//!   back whatever the previous program left, HDR signaling included (KWin
//!   leaves its HDR state to the text console); so afterwards every monitor
//!   is set to SDR again, which a text console always is (first console
//!   run), and the color curves are cleared again.
//! - **Bit depth:** outputs scan out 8 bits per channel, or 10 when
//!   `[[outputs]] bit-depth = 10` asks. `max bpc` is set to the same, every
//!   time, so a higher one an earlier session left does not stay. The
//!   kernel picks the link's depth up to `max bpc`, with DSC or fewer bits
//!   where the link is too slow (2560x1440 at 360 Hz at 10 bits needs DSC
//!   on DisplayPort 1.4); when the 10-bit test commit fails, the output
//!   stays at 8 bits at the same mode.
//! - `REIKA_DRM_NO_CURSOR_PLANE=1` draws the cursor into the frame instead
//!   of on the hardware cursor plane (diagnosis).

use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        SwapBuffersError,
        allocator::{
            Fourcc,
            dmabuf::Dmabuf,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmEvent, DrmEventMetadata, DrmEventTime, DrmNode, NodeType,
            compositor::FrameFlags,
            exporter::gbm::GbmFramebufferExporter,
            output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements},
        },
        egl::{EGLContext, EGLDevice, EGLDisplay, context::ContextPriority},
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{ImportDma, ImportMemWl, gles::GlesRenderer},
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev::{UdevBackend, UdevEvent, all_gpus, primary_gpu},
    },
    output::{Mode as WlMode, Output, PhysicalProperties},
    reexports::{
        calloop::{
            EventLoop, RegistrationToken,
            timer::{TimeoutAction, Timer},
        },
        drm::control::{ModeTypeFlags, connector, crtc, property},
        input::{DeviceCapability, Libinput},
        rustix::fs::OFlags,
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
        wayland_server::backend::GlobalId,
    },
    utils::{DeviceFd, Transform},
    wayland::dmabuf::DmabufFeedbackBuilder,
};
use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};

use super::{Backend, edid::Identity, modes::ModeInfo, pacing::Pace};
use crate::{
    night_light::Curve,
    outputs::{Monitor, Vrr},
    presentation::{self, Feedback},
    render::{self, OutputRenderElement},
    state::Reika,
};

/// 8-bit scanout formats, in the order tried: every output starts with one.
const FORMATS: &[Fourcc] = &[Fourcc::Abgr8888, Fourcc::Argb8888];
/// 10-bit scanout formats, in the order tried.
const FORMATS_10: &[Fourcc] = &[Fourcc::Abgr2101010, Fourcc::Argb2101010];

/// Kept with each frame until it is shown.
#[derive(Debug)]
struct Drawn {
    /// The lock it was drawn under (`Reika::lock_generation`).
    lock: Option<u64>,
    feedback: Feedback,
    /// It was allowed to tear.
    tearing: bool,
}
type Manager =
    DrmOutputManager<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, Drawn, DrmDeviceFd>;
type KmsOutput =
    DrmOutput<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, Drawn, DrmDeviceFd>;

struct Surface {
    output: Output,
    drm_output: KmsOutput,
    connector: connector::Handle,
    mode: smithay::reexports::drm::control::Mode,
    global: GlobalId,
    /// A frame is on its way to the screen; the next waits for its vblank.
    pending: bool,
    /// Something changed since the last frame.
    dirty: bool,
    /// Turned off: nothing is drawn.
    off: bool,
    /// Its monitor dropped out: kept, but nothing is drawn.
    held: bool,
    /// Turned on, and no frame has been shown since.
    waking: bool,
    /// A render is already scheduled.
    timer: Option<RegistrationToken>,
    /// Frame callbacks: when they were sent last, and the ones that wait
    /// because the last frame had no change.
    pace: Pace,
    callbacks: Option<RegistrationToken>,
    /// The last frame was allowed to tear: the next renders as soon as
    /// this one is shown, not 60 % into the refresh.
    tearing: bool,
    /// Frames shown since `counted_since`, logged every 5 s while tearing
    /// (above the refresh rate means flips did not wait for the vertical blank).
    frames: u32,
    counted_since: Instant,
    /// VRR policy, whether VRR is on now, and whether the monitor can do it.
    vrr: Vrr,
    vrr_on: bool,
    vrr_capable: bool,
    /// The bit depth the settings asked for last (0: not set yet).
    bit_depth_wanted: u8,
    /// A frame has been shown since it was turned on or shown again.
    drawn: bool,
    /// The color curve its CRTC has, if it is known.
    curve: Option<Curve>,
}

impl Surface {
    /// How long one refresh takes.
    fn frame_time(&self) -> Duration {
        let refresh = WlMode::from(self.mode).refresh.max(1000);
        Duration::from_secs_f64(1000.0 / f64::from(refresh))
    }
}

struct Device {
    node: DrmNode,
    // Dropped before the GBM device and fd they use.
    surfaces: HashMap<crtc::Handle, Surface>,
    renderer: GlesRenderer,
    manager: Manager,
    scanner: DrmScanner,
    token: RegistrationToken,
}

pub struct KmsBackend {
    // Field order is drop order: outputs and the DRM device (which restores
    // the display state) go before the session that holds DRM master.
    device: Option<Device>,
    libinput: Libinput,
    /// Input devices, to apply changed settings to.
    pub(super) input_devices: Vec<smithay::reexports::input::Device>,
    primary: DrmNode,
    active: bool,
    frame_flags: FrameFlags,
    /// The GPU, kept to set SDR after the DRM device has restored its state.
    drm_fd: Option<DrmDeviceFd>,
    session: LibSeatSession,
}

impl KmsBackend {
    /// Gives the display back: restores the state from before Reika (fork:
    /// changed properties only), then sets SDR. The DRM device is only
    /// dropped (and restored) once its vblank source is out of the event
    /// loop, which shares it; without this the restore ran after everything
    /// else, when the event loop went, and brought HDR back after the SDR
    /// step had found nothing to do (second console run).
    pub fn shutdown(&mut self, handle: &smithay::reexports::calloop::LoopHandle<'static, Reika>) {
        let Some(device) = self.device.take() else { return };
        let connectors: Vec<connector::Handle> = device.surfaces.values().map(|s| s.connector).collect();
        for surface in device.surfaces.values() {
            for timer in [surface.timer, surface.callbacks].into_iter().flatten() {
                handle.remove(timer);
            }
        }
        handle.remove(device.token);
        drop(device);
        if !self.active {
            // Smithay restores nothing then, either.
            tracing::info!("another virtual terminal is shown; its display state is left alone");
            return;
        }
        tracing::info!("display state restored");
        if let Some(fd) = &self.drm_fd {
            leave_in_sdr(fd, &connectors);
        }
    }
}

/// Whether a descriptor is the GPU's DRM master, as libdrm's `drmIsMaster`
/// tests it: only the master may authenticate clients, and no client has
/// magic 0, so this changes nothing. Others get `EACCES`.
fn is_master(fd: &DrmDeviceFd) -> bool {
    use std::os::fd::{AsFd, AsRawFd};
    // `DRM_IOCTL_AUTH_MAGIC`: `_IOW('d', 0x11, struct drm_auth)`.
    const AUTH_MAGIC: libc::Ioctl = 0x4004_6411_u32 as libc::Ioctl;
    let magic: libc::c_uint = 0;
    // Safety: the request reads a `drm_auth`, which is one `unsigned int`.
    let result = unsafe { libc::ioctl(fd.as_fd().as_raw_fd(), AUTH_MAGIC, &raw const magic) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EACCES)
}

/// What a CRTC does to colors before they go to the monitor. Reika converts
/// them itself, so these do nothing (0: no blob), except for night light's
/// `GAMMA_LUT` ([`KmsBackend::show_curve`]).
const PIPE_COLORS: [&str; 3] = ["DEGAMMA_LUT", "CTM", "GAMMA_LUT"];

/// Adds what clears the color curves of every CRTC to a request: any of them
/// may be used for any monitor. Whether there were any.
fn add_cleared_colors(
    fd: &DrmDeviceFd,
    req: &mut smithay::reexports::drm::control::atomic::AtomicModeReq,
) -> bool {
    use smithay::reexports::drm::control::Device as _;
    let resources = match fd.resource_handles() {
        Ok(resources) => resources,
        Err(e) => {
            tracing::warn!("color curves: {e}");
            return false;
        }
    };
    let mut any = false;
    for &crtc in resources.crtcs() {
        for name in PIPE_COLORS {
            if let Some((prop, current)) = property(fd, crtc, name)
                && current != 0
            {
                tracing::info!(?crtc, name, "clearing a color curve of another program");
                req.add_property(crtc, prop, property::Value::Blob(0));
                any = true;
            }
        }
    }
    any
}

/// Sets a CRTC's color curve; the neutral one is none. False if it has no
/// such property.
fn set_curve(fd: &DrmDeviceFd, crtc: crtc::Handle, curve: Curve) -> std::io::Result<bool> {
    use smithay::reexports::drm::control::{AtomicCommitFlags, Device as _, atomic::AtomicModeReq};
    let Some((prop, current)) = property(fd, crtc, "GAMMA_LUT") else {
        return Ok(false);
    };
    let blob = if curve == Curve::NEUTRAL {
        if current == 0 {
            return Ok(true);
        }
        0
    } else {
        let entries = property(fd, crtc, "GAMMA_LUT_SIZE").map_or(0, |(_, size)| size as usize);
        if entries < 2 {
            return Ok(false);
        }
        create_blob(fd, &curve.table(entries))?
    };
    let mut req = AtomicModeReq::new();
    req.add_property(crtc, prop, property::Value::Blob(blob));
    let result = fd.atomic_commit(AtomicCommitFlags::empty(), req);
    if blob != 0 {
        // The CRTC keeps its own reference.
        let _ = fd.destroy_property_blob(blob);
    }
    result.map(|()| true)
}

/// A property blob with a color table. The `drm` crate only makes them from
/// types whose size is known.
fn create_blob(fd: &DrmDeviceFd, table: &[[u16; 4]]) -> std::io::Result<u64> {
    use std::os::fd::{AsFd, AsRawFd};
    // `struct drm_mode_create_blob`.
    #[repr(C)]
    struct CreateBlob {
        data: u64,
        length: u32,
        blob_id: u32,
    }
    // `DRM_IOCTL_MODE_CREATEPROPBLOB`: `_IOWR('d', 0xBD, ...)`.
    const CREATE_BLOB: libc::Ioctl = 0xC010_64BD_u32 as libc::Ioctl;
    let mut request = CreateBlob {
        data: table.as_ptr() as u64,
        length: std::mem::size_of_val(table) as u32,
        blob_id: 0,
    };
    // Safety: the kernel copies `length` bytes from `data`, and fills in the ID.
    match unsafe { libc::ioctl(fd.as_fd().as_raw_fd(), CREATE_BLOB, &raw mut request) } {
        0 => Ok(request.blob_id.into()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Clears the color curves that another program left.
fn clear_colors(fd: &DrmDeviceFd) {
    use smithay::reexports::drm::control::{AtomicCommitFlags, Device as _, atomic::AtomicModeReq};
    let mut req = AtomicModeReq::new();
    if add_cleared_colors(fd, &mut req)
        && let Err(e) = fd.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req)
    {
        tracing::warn!("clearing the color curves: {e}");
    }
}

/// Sets SDR signaling on the connectors that are not in it, with a modeset,
/// and clears the color curves, which the restore brought back.
fn leave_in_sdr(fd: &DrmDeviceFd, connectors: &[connector::Handle]) {
    use smithay::reexports::drm::control::{AtomicCommitFlags, Device as _, atomic::AtomicModeReq};
    let mut req = AtomicModeReq::new();
    let mut any = add_cleared_colors(fd, &mut req);
    for &conn in connectors {
        tracing::info!(
            ?conn,
            colorspace = ?property(fd, conn, "Colorspace").map(|p| p.1),
            hdr_metadata = ?property(fd, conn, "HDR_OUTPUT_METADATA").map(|p| p.1),
            "signaling after the restore"
        );
        if let Some(default) = enum_value(fd, conn, "Colorspace", "Default")
            && let Some((prop, current)) = property(fd, conn, "Colorspace")
            && current != default
        {
            req.add_property(conn, prop, property::Value::UnsignedRange(default));
            any = true;
        }
        if let Some((prop, current)) = property(fd, conn, "HDR_OUTPUT_METADATA")
            && current != 0
        {
            req.add_property(conn, prop, property::Value::Blob(0));
            any = true;
        }
    }
    if !any {
        tracing::info!("monitors already in SDR");
        return;
    }
    match fd.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req) {
        Ok(()) => tracing::info!("monitors left in SDR for the console"),
        Err(e) => tracing::warn!("leaving the monitors in SDR: {e}"),
    }
}

impl KmsBackend {
    /// Forgets what an output's buffers hold, so its next frame is drawn whole.
    pub fn redraw_whole(&mut self, output: &smithay::output::Output) {
        let Some(device) = &mut self.device else { return };
        for surface in device.surfaces.values_mut() {
            if &surface.output == output {
                surface.drm_output.reset_buffers();
            }
        }
    }

    /// Gives every output that is on this color curve, if it has another.
    /// Waits for the output's next refresh, so it is not for every frame.
    pub fn show_curve(&mut self, curve: Curve) {
        let (true, Some(fd), Some(device)) = (self.active, &self.drm_fd, &mut self.device) else {
            return;
        };
        for (&crtc, surface) in &mut device.surfaces {
            // Its first frame turns it on, before anything else is set.
            let shows = surface.drawn && !surface.off && !surface.held;
            if !shows || surface.curve == Some(curve) {
                continue;
            }
            // Set in any case: what failed once is not tried in each round.
            surface.curve = Some(curve);
            match set_curve(fd, crtc, curve) {
                Ok(true) => tracing::debug!(output = surface.output.name(), ?curve, "color curve"),
                Ok(false) if curve == Curve::NEUTRAL => {}
                Ok(false) => {
                    tracing::warn!(output = surface.output.name(), "the GPU has no color curve here")
                }
                Err(e) => tracing::warn!(output = surface.output.name(), "color curve: {e}"),
            }
        }
    }

    /// Marks every output for a new frame and starts the ones that are idle.
    pub fn schedule_redraw(&mut self, handle: &smithay::reexports::calloop::LoopHandle<'static, Reika>) {
        let Some(device) = &mut self.device else { return };
        for (crtc, surface) in &mut device.surfaces {
            surface.dirty = true;
            if !surface.pending && !surface.off && !surface.held && surface.timer.is_none() && self.active {
                surface.timer = schedule(handle, *crtc, Duration::ZERO);
            }
        }
    }

    pub fn renderer(&mut self) -> Option<&mut GlesRenderer> {
        self.device.as_mut().map(|d| &mut d.renderer)
    }

    pub fn import_dmabuf(&mut self, dmabuf: &Dmabuf) -> bool {
        self.device
            .as_mut()
            .is_some_and(|d| d.renderer.import_dmabuf(dmabuf, None).is_ok())
    }

    /// Whether this session's virtual terminal is shown.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Whether the kernel lets us change the display. The session's pause
    /// comes later than that ends, and other events may come in between.
    pub fn controls_display(&self) -> bool {
        self.active && self.drm_fd.as_ref().is_none_or(is_master)
    }

    /// Turns an output off; its next frame turns it on again.
    pub fn turn_off(&mut self, output: &Output) -> bool {
        let surfaces = self.device.iter_mut().flat_map(|d| d.surfaces.values_mut());
        let Some(surface) = surfaces.into_iter().find(|s| &s.output == output) else {
            return false;
        };
        if let Err(e) = surface.drm_output.with_compositor(|c| c.clear()) {
            tracing::error!(output = output.name(), "turning the output off: {e}");
            return false;
        }
        (surface.pending, surface.drawn) = (false, false);
        surface.dirty = true;
        true
    }

    /// Turns an output off, or on with its next frame, which is drawn whole.
    /// Not off while another virtual terminal is shown: the display is not
    /// ours then.
    pub fn set_power(&mut self, output: &Output, on: bool) -> bool {
        if !on && (!self.active || !self.turn_off(output)) {
            return false;
        }
        let surfaces = self.device.iter_mut().flat_map(|d| d.surfaces.values_mut());
        let Some(surface) = surfaces.into_iter().find(|s| &s.output == output) else {
            return false;
        };
        surface.off = !on;
        surface.held = false;
        surface.waking = on;
        surface.dirty = true;
        surface.drm_output.reset_buffers();
        true
    }

    /// Turns off the outputs whose monitors are gone, or do not offer the
    /// mode in use, and turns those on again whose monitors are back.
    pub fn hold_outputs(&mut self) -> bool {
        use smithay::reexports::drm::control::Device as _;
        let mut again = false;
        if !self.controls_display() {
            return again;
        }
        let Some(device) = &mut self.device else {
            return again;
        };
        let drm = device.manager.device();
        for surface in device.surfaces.values_mut().filter(|s| !s.off) {
            let there = drm.get_connector(surface.connector, true).is_ok_and(|info| {
                info.state() == connector::State::Connected && info.modes().contains(&surface.mode)
            });
            let output = surface.output.name();
            if !there && !surface.held {
                // Off, so that nothing shown before can come back.
                if let Err(e) = surface.drm_output.with_compositor(|c| c.clear()) {
                    tracing::error!(output, "turning off an output that dropped out: {e}");
                    continue;
                }
                tracing::info!(output, "the monitor dropped out after waking; its output is held");
                (surface.held, surface.waking) = (true, false);
                (surface.pending, surface.drawn) = (false, false);
            } else if there && surface.held {
                tracing::info!(output, "the monitor is back");
                (surface.held, surface.waking) = (false, true);
                surface.dirty = true;
                surface.drm_output.reset_buffers();
                again = true;
            }
        }
        again
    }

    pub fn is_held(&self, output: &Output) -> bool {
        let mut surfaces = self.device.iter().flat_map(|d| d.surfaces.values());
        surfaces.any(|s| &s.output == output && s.held)
    }

    pub fn holds_any(&self) -> bool {
        let mut surfaces = self.device.iter().flat_map(|d| d.surfaces.values());
        surfaces.any(|s| s.held)
    }

    pub fn is_waking(&self) -> bool {
        self.device
            .iter()
            .flat_map(|d| d.surfaces.values())
            .any(|s| s.waking)
    }

    /// Ctrl+Alt+F*n*.
    pub fn change_vt(&mut self, vt: i32) {
        tracing::info!(vt, "switching virtual terminal");
        if let Err(e) = self.session.change_vt(vt) {
            tracing::warn!(vt, "switching virtual terminal: {e}");
        }
    }
}

fn schedule(
    handle: &smithay::reexports::calloop::LoopHandle<'static, Reika>,
    crtc: crtc::Handle,
    delay: Duration,
) -> Option<RegistrationToken> {
    handle
        .insert_source(Timer::from_duration(delay), move |_, _, state| {
            render_surface(state, crtc);
            TimeoutAction::Drop
        })
        .ok()
}

/// Starts the session, the primary GPU's outputs, and libinput.
pub fn init(
    event_loop: &mut EventLoop<'static, Reika>,
    state: &mut Reika,
) -> Result<(), Box<dyn std::error::Error>> {
    let (session, notifier) = LibSeatSession::new()
        .map_err(|e| format!("no session to take over ({e}); run Reika from a text console (Ctrl+Alt+F3)"))?;
    if !session.is_active() {
        return Err("the session is not active; run Reika from a text console (Ctrl+Alt+F3)".into());
    }
    let seat = session.seat();
    tracing::info!(seat, "session");

    let primary = match std::env::var("REIKA_DRM_DEVICE") {
        Ok(path) => DrmNode::from_path(path)?,
        Err(_) => primary_gpu(&seat)?
            .and_then(|p| DrmNode::from_path(p).ok())
            .or_else(|| {
                all_gpus(&seat)
                    .ok()?
                    .into_iter()
                    .find_map(|p| DrmNode::from_path(p).ok())
            })
            .ok_or("no GPU found")?,
    };
    let primary = primary
        .node_with_type(NodeType::Primary)
        .and_then(Result::ok)
        .unwrap_or(primary);
    tracing::info!(%primary, "primary GPU");

    let mut libinput =
        Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
    libinput
        .udev_assign_seat(&seat)
        .map_err(|_| "libinput could not take the seat's input devices")?;

    let mut frame_flags = FrameFlags::DEFAULT;
    if std::env::var_os("REIKA_DRM_NO_CURSOR_PLANE").is_some_and(|v| v != "0") {
        tracing::info!("cursor drawn into the frame, not on the cursor plane");
        frame_flags.remove(FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT);
    }
    state.backend = Backend::Kms(Box::new(KmsBackend {
        device: None,
        libinput: libinput.clone(),
        input_devices: Vec::new(),
        primary,
        active: true,
        frame_flags,
        drm_fd: None,
        session,
    }));

    let udev = UdevBackend::new(&seat)?;
    for (device_id, path) in udev.device_list() {
        match DrmNode::from_dev_id(device_id) {
            Ok(node) => device_added(state, node, path),
            Err(e) => tracing::warn!(device_id, "DRM node: {e}"),
        }
    }
    if kms(state).is_some_and(|b| b.device.is_none()) {
        return Err(format!("could not use the primary GPU {primary}").into());
    }

    let handle = event_loop.handle();
    handle.insert_source(udev, |event, _, state| match event {
        UdevEvent::Added { device_id, path } => {
            if let Ok(node) = DrmNode::from_dev_id(device_id) {
                device_added(state, node, &path);
            }
        }
        UdevEvent::Changed { device_id } => {
            if let Ok(node) = DrmNode::from_dev_id(device_id) {
                device_changed(state, node);
            }
        }
        UdevEvent::Removed { device_id } => {
            if let Ok(node) = DrmNode::from_dev_id(device_id) {
                device_removed(state, node);
            }
        }
    })?;

    handle.insert_source(LibinputInputBackend::new(libinput), |mut event, _, state| {
        match &mut event {
            InputEvent::DeviceAdded { device } => {
                log_input_device(device);
                super::devices::apply(device, &state.settings);
                if let Some(b) = kms(state) {
                    b.input_devices.push(device.clone());
                }
                touchscreens_changed(state);
            }
            InputEvent::DeviceRemoved { device } => {
                if let Some(b) = kms(state) {
                    b.input_devices.retain(|d| d != device);
                }
                touchscreens_changed(state);
            }
            _ => {}
        }
        state.process_input_event(event);
    })?;

    handle.insert_source(notifier, |event, _, state| match event {
        SessionEvent::PauseSession => {
            tracing::info!("session paused (another virtual terminal)");
            let Some(b) = kms(state) else { return };
            b.active = false;
            b.libinput.suspend();
            if let Some(device) = &mut b.device {
                device.manager.pause();
                for surface in device.surfaces.values_mut() {
                    (surface.pending, surface.drawn) = (false, false);
                }
            }
        }
        SessionEvent::ActivateSession => {
            tracing::info!("session active again");
            let handle = state.loop_handle.clone();
            let Some(b) = kms(state) else { return };
            b.active = true;
            if let Err(e) = b.libinput.resume() {
                tracing::warn!("resuming input: {e:?}");
            }
            if let Some(device) = &mut b.device
                && let Err(e) = device.manager.lock().activate(false)
            {
                tracing::error!("activating the display again: {e}");
            }
            if let Some(fd) = &b.drm_fd {
                clear_colors(fd);
            }
            for surface in b.device.iter_mut().flat_map(|d| d.surfaces.values_mut()) {
                surface.curve = None;
            }
            b.schedule_redraw(&handle);
            // Someone switched back. The other terminal turned every output
            // on, so ours are, too.
            state.activity(true);
            // Changes waited, and monitors may have come or gone.
            state.update_outputs();
        }
    })?;

    Ok(())
}

fn kms(state: &mut Reika) -> Option<&mut KmsBackend> {
    match &mut state.backend {
        Backend::Kms(b) => Some(b),
        _ => None,
    }
}

fn touchscreens_changed(state: &mut Reika) {
    let any = kms(state).is_some_and(|b| {
        b.input_devices
            .iter()
            .any(|d| d.has_capability(DeviceCapability::Touch))
    });
    state.set_touch_available(any);
}

fn log_input_device(device: &smithay::reexports::input::Device) {
    tracing::info!(
        name = %device.name(),
        keyboard = device.has_capability(DeviceCapability::Keyboard),
        pointer = device.has_capability(DeviceCapability::Pointer),
        touch = device.has_capability(DeviceCapability::Touch),
        "input device"
    );
}

fn device_added(state: &mut Reika, node: DrmNode, path: &Path) {
    let Some(b) = kms(state) else { return };
    let is_primary = node.dev_id() == b.primary.dev_id();
    if !is_primary {
        tracing::info!(%node, "another GPU; its outputs are not driven yet");
        return;
    }
    if b.device.is_some() {
        return;
    }
    let fd = match b.session.open(
        path,
        OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
    ) {
        Ok(fd) => DrmDeviceFd::new(DeviceFd::from(fd)),
        Err(e) => {
            tracing::error!(%node, "opening the GPU: {e}");
            return;
        }
    };
    let result = (|| -> Result<(Device, Option<DrmNode>, DrmDeviceFd), Box<dyn std::error::Error>> {
        let (drm, notifier) = DrmDevice::new(fd.clone(), true)?;
        let kept_fd = fd.clone();
        let gbm = GbmDevice::new(fd)?;
        // Safety: the display lives as long as the renderer that uses it.
        let display = unsafe { EGLDisplay::new(gbm.clone())? };
        let render_node = EGLDevice::device_for_display(&display)
            .ok()
            .and_then(|d| d.try_get_render_node().ok().flatten());
        // Before the programs' own drawing, or a slow game delays every frame.
        let (context, allowed) =
            crate::priority::with(|| EGLContext::new_with_priority(&display, ContextPriority::High));
        // Without the permission, the driver may still report a high priority.
        tracing::info!(allowed, "asked to draw before other programs");
        let context = context.or_else(|e| {
            tracing::warn!("no drawing with high priority: {e}");
            EGLContext::new(&display)
        })?;
        let renderer = unsafe { GlesRenderer::new(context)? };
        let allocator = GbmAllocator::new(gbm.clone(), GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT);
        let exporter = GbmFramebufferExporter::new(gbm.clone(), render_node.into());
        let render_formats = renderer.egl_context().dmabuf_render_formats().clone();
        let manager = DrmOutputManager::new(
            drm,
            allocator,
            exporter,
            Some(gbm),
            FORMATS.iter().copied(),
            render_formats,
        );
        let token = state
            .loop_handle
            .insert_source(notifier, move |event, metadata, state| match event {
                DrmEvent::VBlank(crtc) => vblank(state, crtc, metadata.as_ref()),
                DrmEvent::Error(e) => tracing::error!("DRM: {e}"),
            })?;
        Ok((
            Device {
                node,
                surfaces: HashMap::new(),
                renderer,
                manager,
                scanner: DrmScanner::new(),
                token,
            },
            render_node,
            kept_fd,
        ))
    })();
    let (mut device, render_node, kept_fd) = match result {
        Ok(d) => d,
        Err(e) => {
            tracing::error!(%node, "setting up the GPU: {e}");
            return;
        }
    };

    // linux-dmabuf with the render node's formats.
    let formats = device.renderer.dmabuf_formats();
    match render_node.map(|n| DmabufFeedbackBuilder::new(n.dev_id(), formats.clone()).build()) {
        Some(Ok(feedback)) => {
            state
                .dmabuf_state
                .create_global_with_default_feedback::<Reika>(&state.display_handle, &feedback);
        }
        _ => {
            state
                .dmabuf_state
                .create_global::<Reika>(&state.display_handle, formats);
        }
    }
    let shm = device.renderer.shm_formats();
    state.shm_state.update_formats(shm);
    tracing::info!(%node, render_node = ?render_node, "GPU ready");
    device.node = node;
    // After Smithay has saved them for the restore, before the first frame.
    clear_colors(&kept_fd);
    if let Some(b) = kms(state) {
        b.device = Some(device);
        b.drm_fd = Some(kept_fd);
    }
    device_changed(state, node);
}

fn device_changed(state: &mut Reika, node: DrmNode) {
    let device = kms(state).and_then(|b| b.device.as_ref());
    if device.is_some_and(|d| d.node == node) {
        state.update_outputs();
    }
}

/// Looks at the connections again, and sets every output up. Not while one
/// is off (`Reika::update_outputs`). False if it has to be done again: the
/// display was taken from us meanwhile.
pub fn rescan(state: &mut Reika) -> bool {
    let Some(b) = kms(state) else { return true };
    let Some(device) = b.device.as_mut() else {
        return true;
    };
    match device.scanner.scan_connectors(device.manager.device()) {
        Ok(result) => {
            for event in result {
                match event {
                    DrmScanEvent::Connected { connector, crtc } => {
                        tracing::info!(
                            connector = connector_name(&connector),
                            crtc = crtc.is_some(),
                            "connected"
                        )
                    }
                    DrmScanEvent::Disconnected { connector, .. } => {
                        tracing::info!(connector = connector_name(&connector), "disconnected")
                    }
                    DrmScanEvent::Changed { connector, .. } => {
                        tracing::info!(connector = connector_name(&connector), "changed")
                    }
                }
            }
        }
        Err(e) => {
            tracing::warn!("scanning connectors: {e}");
            return true;
        }
    }
    // Looking can take seconds while the kernel sets up a link.
    if !b.controls_display() {
        tracing::info!("the display was taken away while looking at the connections");
        return false;
    }
    // Every change checks every connected output again: the kernel may list
    // the preferred mode only after it reported the connection (previous attempt).
    state.configure_outputs();
    true
}

fn device_removed(state: &mut Reika, node: DrmNode) {
    let Some(b) = kms(state) else { return };
    if b.device.as_ref().is_none_or(|d| d.node != node) {
        return;
    }
    let crtcs: Vec<crtc::Handle> = b
        .device
        .as_ref()
        .map(|d| d.surfaces.keys().copied().collect())
        .unwrap_or_default();
    for crtc in crtcs {
        remove_surface(state, crtc);
    }
    let handle = state.loop_handle.clone();
    if let Some(device) = kms(state).and_then(|b| b.device.take()) {
        handle.remove(device.token);
    }
    tracing::warn!(%node, "the primary GPU went away");
    state.forget_monitors();
    state.place_outputs(&[]);
}

fn connector_name(connector: &connector::Info) -> String {
    format!("{}-{}", connector.interface().as_str(), connector.interface_id())
}

fn mode_infos(connector: &connector::Info) -> Vec<ModeInfo> {
    connector
        .modes()
        .iter()
        .map(|m| {
            let (width, height) = m.size();
            ModeInfo {
                width,
                height,
                refresh: WlMode::from(*m).refresh.max(0) as u32,
                preferred: m.mode_type().contains(ModeTypeFlags::PREFERRED),
            }
        })
        .collect()
}

/// A connected monitor as the output settings see it.
fn monitor_of(drm: &impl smithay::reexports::drm::control::Device, connector: &connector::Info) -> Monitor {
    let identity = Identity::of(drm, connector.handle());
    let text = |v: Option<String>| v.unwrap_or_else(|| "Unknown".into());
    Monitor {
        connector: connector_name(connector),
        make: text(identity.make),
        model: text(identity.model),
        serial: identity.serial.unwrap_or_default(),
        modes: mode_infos(connector),
        width_mm: connector.size().map_or(0, |s| s.0),
        height_mm: connector.size().map_or(0, |s| s.1),
        vrr_capable: property_value(drm, connector.handle(), "vrr_capable").is_some_and(|v| v != 0),
        internal: matches!(
            connector.interface(),
            connector::Interface::EmbeddedDisplayPort
                | connector::Interface::LVDS
                | connector::Interface::DSI
        ),
    }
}

/// Sets up every connected output by the plan: which are used, at what
/// mode, scale, position, and VRR policy. Runs on every device change and
/// when the settings or the layout change. False if the plan is strict and
/// one does not work; none is placed then.
pub fn set_up(state: &mut Reika) -> bool {
    let Some(b) = kms(state) else { return true };
    let Some(device) = b.device.as_mut() else {
        return true;
    };
    let drm = device.manager.device();
    let connected: Vec<(connector::Info, crtc::Handle, Monitor)> = device
        .scanner
        .crtcs()
        .filter(|(info, _)| {
            let non_desktop = property_value(drm, info.handle(), "non-desktop").is_some_and(|v| v != 0);
            if non_desktop {
                tracing::debug!(
                    connector = connector_name(info),
                    "a non-desktop display (a headset); not used"
                );
            }
            !non_desktop
        })
        .map(|(info, crtc)| (info.clone(), crtc, monitor_of(drm, info)))
        .collect();
    let monitors: Vec<Monitor> = connected.iter().map(|c| c.2.clone()).collect();
    let plan = state.plan_outputs(monitors, Vec::new());
    let (resolved, positions) = (&plan.resolved, &plan.positions);

    let wanted: Vec<crtc::Handle> = connected
        .iter()
        .zip(resolved)
        .filter(|(_, r)| r.enabled && r.mode.is_some())
        .map(|((_, crtc, _), _)| *crtc)
        .collect();
    let surfaces = kms(state).and_then(|b| b.device.as_ref()).map(|d| &d.surfaces);
    let stale: Vec<crtc::Handle> = surfaces
        .into_iter()
        .flat_map(|s| s.keys())
        .filter(|c| !wanted.contains(c))
        .copied()
        .collect();
    for crtc in stale {
        remove_surface(state, crtc);
    }

    let mut placed = Vec::new();
    let mut worked = true;
    for (i, (info, crtc, monitor)) in connected.iter().enumerate() {
        let r = &resolved[i];
        let Some(mode) = r.mode.filter(|_| r.enabled).map(|m| info.modes()[m]) else {
            if r.enabled {
                tracing::warn!(
                    output = monitor.connector,
                    "no modes yet; waiting for the monitor to list them"
                );
            }
            continue;
        };
        let Some((output, mode_set)) = ensure_surface(state, info, *crtc, mode, monitor) else {
            worked = false;
            if plan.strict {
                break;
            }
            continue;
        };
        worked &= mode_set;
        if plan.strict && !worked {
            break;
        }
        if let Some(surface) = kms(state)
            .and_then(|b| b.device.as_mut())
            .and_then(|d| d.surfaces.get_mut(crtc))
        {
            surface.vrr = r.vrr;
        }
        if let Some(bits) = set_bit_depth(state, *crtc, r.bit_depth) {
            let color = crate::color::OutputColor {
                mode: r.color_mode,
                bit_depth: bits,
                ..crate::color::output_color(&output)
            };
            state.set_output_color(&output, color);
        }
        let position = positions[i].unwrap_or_default();
        tracing::info!(
            output = monitor.connector,
            make = monitor.make,
            model = monitor.model,
            mode = format!(
                "{}x{}@{:.2}",
                mode.size().0,
                mode.size().1,
                f64::from(WlMode::from(mode).refresh) / 1000.0
            ),
            scale = r.scale,
            ?position,
            vrr = ?r.vrr,
            bit_depth = crate::color::output_color(&output).bit_depth,
            size_mm = monitor.width_mm,
            "output"
        );
        placed.push((output, r.scale, position));
    }
    if plan.strict && !worked {
        return false;
    }
    state.place_outputs(&placed);
    let handle = state.loop_handle.clone();
    if let Some(b) = kms(state) {
        b.schedule_redraw(&handle);
    }
    true
}

/// The output on a CRTC at a mode: set up, or switched to the mode. Also
/// whether it is at that mode; `None` if there is no output.
fn ensure_surface(
    state: &mut Reika,
    connector: &connector::Info,
    crtc: crtc::Handle,
    mode: smithay::reexports::drm::control::Mode,
    monitor: &Monitor,
) -> Option<(Output, bool)> {
    let dh = state.display_handle.clone();
    let b = kms(state)?;
    let device = b.device.as_mut()?;
    let wl_mode = WlMode::from(mode);
    if let Some(surface) = device.surfaces.get_mut(&crtc) {
        if surface.mode != mode {
            let result = surface.drm_output.use_mode::<_, OutputRenderElement>(
                mode,
                &mut device.renderer,
                &DrmOutputRenderElements::default(),
            );
            if let Err(e) = &result {
                tracing::warn!(output = monitor.connector, "changing the mode: {e}");
            }
            // The result does not say which mode is used now: Smithay only
            // passes some errors on, and may fail after it took the mode.
            let used = surface.drm_output.with_compositor(|c| c.pending_mode());
            if used != surface.mode {
                let wl_mode = WlMode::from(used);
                surface.output.set_preferred(wl_mode);
                surface
                    .output
                    .change_current_state(Some(wl_mode), None, None, None);
                surface.mode = used;
                tracing::info!(output = monitor.connector, "mode changed");
            }
            return Some((surface.output.clone(), result.is_ok() && used == mode));
        }
        return Some((surface.output.clone(), true));
    }

    let (width_mm, height_mm) = connector.size().unwrap_or((0, 0));
    let output = Output::new(
        monitor.connector.clone(),
        PhysicalProperties {
            size: (width_mm as i32, height_mm as i32).into(),
            subpixel: connector.subpixel().into(),
            make: monitor.make.clone(),
            model: monitor.model.clone(),
            serial_number: monitor.serial.clone(),
        },
    );
    let global = output.create_global::<Reika>(&dh);
    output.set_preferred(wl_mode);
    output.change_current_state(Some(wl_mode), Some(Transform::Normal), None, None);
    let drm_output = match device.manager.lock().initialize_output::<_, OutputRenderElement>(
        crtc,
        mode,
        &[connector.handle()],
        &output,
        None,
        &mut device.renderer,
        &DrmOutputRenderElements::default(),
    ) {
        Ok(o) => o,
        Err(e) => {
            tracing::error!(output = monitor.connector, "setting up the output: {e}");
            dh.remove_global::<Reika>(global);
            return None;
        }
    };
    // SDR and no VRR, explicitly (previous attempt: a monitor stayed in HDR
    // mode from an earlier session). VRR follows the policy from the first frame.
    let vrr_capable = drm_output.with_compositor(|c| {
        let surface = c.surface();
        let drm = device.manager.device();
        if let Some(value) = enum_value(drm, connector.handle(), "Colorspace", "Default") {
            let _ = surface.set_connector_property(
                connector.handle(),
                "Colorspace",
                property::Value::UnsignedRange(value),
            );
        }
        if property_value(drm, connector.handle(), "HDR_OUTPUT_METADATA").is_some() {
            let _ = surface.set_connector_property(
                connector.handle(),
                "HDR_OUTPUT_METADATA",
                property::Value::Blob(0),
            );
        }
        let _ = c.use_vrr(false);
        !matches!(
            c.vrr_supported(connector.handle()),
            Ok(smithay::backend::drm::VrrSupport::NotSupported) | Err(_)
        )
    });
    device.surfaces.insert(
        crtc,
        Surface {
            output: output.clone(),
            drm_output,
            connector: connector.handle(),
            mode,
            global,
            pending: false,
            dirty: true,
            off: false,
            held: false,
            waking: false,
            timer: None,
            pace: Pace::default(),
            callbacks: None,
            tearing: false,
            frames: 0,
            counted_since: Instant::now(),
            vrr: Vrr::Off,
            vrr_on: false,
            vrr_capable,
            bit_depth_wanted: 0,
            drawn: false,
            curve: None,
        },
    );
    Some((output, true))
}

/// Scans an output out at the bit depth the settings ask for, or at 8 bits
/// when 10 does not pass the test commit; `max bpc` follows. Returns the
/// depth in use, or `None` when the wanted depth has not changed.
fn set_bit_depth(state: &mut Reika, crtc: crtc::Handle, wanted: u8) -> Option<u8> {
    let device = kms(state)?.device.as_mut()?;
    let surface = device.surfaces.get_mut(&crtc)?;
    if surface.bit_depth_wanted == wanted {
        return None;
    }
    surface.bit_depth_wanted = wanted;
    let allocator = device.manager.allocator().clone();
    let render_formats = device.renderer.egl_context().dmabuf_render_formats().clone();
    let drm = device.manager.device();
    let conn = surface.connector;
    let name = surface.output.name();
    Some(surface.drm_output.with_compositor(|c| {
        let mut use_depth = |bits: u8| -> bool {
            set_max_bpc(drm, c.surface(), conn, bits);
            if bits_of(c.format()) == bits {
                return true;
            }
            let formats = if bits == 10 { FORMATS_10 } else { FORMATS };
            formats.iter().any(|&code| {
                let modifiers = render_formats
                    .iter()
                    .filter(|f| f.code == code)
                    .map(|f| f.modifier);
                match c.set_format(allocator.clone(), code, modifiers) {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::debug!(output = name, ?code, "scanout format: {e:?}");
                        false
                    }
                }
            })
        };
        if wanted == 10 {
            if use_depth(10) {
                return 10;
            }
            tracing::warn!(output = name, "10-bit scanout failed its test; using 8 bits");
        }
        if !use_depth(8) {
            tracing::warn!(output = name, "8-bit scanout format failed its test");
        }
        bits_of(c.format())
    }))
}

fn bits_of(format: Fourcc) -> u8 {
    use Fourcc::*;
    match format {
        Abgr2101010 | Argb2101010 | Xbgr2101010 | Xrgb2101010 => 10,
        _ => 8,
    }
}

/// Sets `max bpc`, within the connector's range, if it has the property.
fn set_max_bpc(
    drm: &impl smithay::reexports::drm::control::Device,
    surface: &smithay::backend::drm::DrmSurface,
    conn: connector::Handle,
    bits: u8,
) {
    let Some((handle, _)) = property(drm, conn, "max bpc") else {
        return;
    };
    let Ok(info) = drm.get_property(handle) else {
        return;
    };
    let property::ValueType::UnsignedRange(min, max) = info.value_type() else {
        return;
    };
    let value = u64::from(bits).clamp(min, max);
    if let Err(e) = surface.set_connector_property(conn, "max bpc", property::Value::UnsignedRange(value)) {
        tracing::warn!("max bpc: {e}");
    }
}

/// Takes away a held output whose monitor did not come back. `rescan` sets
/// up what is connected instead.
pub fn remove_held(state: &mut Reika, output: &Output) {
    let surfaces = kms(state).and_then(|b| b.device.as_ref()).map(|d| &d.surfaces);
    let crtc = surfaces.and_then(|s| s.iter().find(|(_, s)| &s.output == output).map(|(c, _)| *c));
    if let Some(crtc) = crtc {
        remove_surface(state, crtc);
    }
}

/// Takes an output away (unplugged, turned off in the settings, or the GPU gone).
fn remove_surface(state: &mut Reika, crtc: crtc::Handle) {
    let dh = state.display_handle.clone();
    let handle = state.loop_handle.clone();
    let Some(b) = kms(state) else { return };
    let Some(device) = b.device.as_mut() else { return };
    let Some(surface) = device.surfaces.remove(&crtc) else {
        return;
    };
    for timer in [surface.timer, surface.callbacks].into_iter().flatten() {
        handle.remove(timer);
    }
    tracing::info!(output = surface.output.name(), "output removed");
    let output = surface.output.clone();
    // Dropping the output clears its CRTC: a turned-off monitor goes dark.
    drop(surface.drm_output);
    let _ = device
        .manager
        .lock()
        .try_to_restore_modifiers::<_, OutputRenderElement>(
            &mut device.renderer,
            &DrmOutputRenderElements::default(),
        );
    dh.disable_global::<Reika>(surface.global.clone());
    // Clients get a moment to see the global go before it is destroyed.
    let global = surface.global;
    let _ = handle.insert_source(
        Timer::from_duration(Duration::from_secs(5)),
        move |_, _, state| {
            state.display_handle.remove_global::<Reika>(global.clone());
            TimeoutAction::Drop
        },
    );
    state.output_gone(&output);
    output.leave_all();
    state.space.unmap_output(&output);
}

fn property_value(
    drm: &impl smithay::reexports::drm::control::Device,
    conn: connector::Handle,
    name: &str,
) -> Option<u64> {
    property(drm, conn, name).map(|(_, v)| v)
}

/// An object's property's handle and current raw value.
fn property(
    drm: &impl smithay::reexports::drm::control::Device,
    object: impl smithay::reexports::drm::control::ResourceHandle,
    name: &str,
) -> Option<(property::Handle, u64)> {
    let props = drm.get_properties(object).ok()?;
    let (handles, values) = props.as_props_and_values();
    handles.iter().zip(values).find_map(|(h, v)| {
        let info = drm.get_property(*h).ok()?;
        (info.name().to_str() == Ok(name)).then_some((*h, *v))
    })
}

/// The raw value of an enum property's named entry.
fn enum_value(
    drm: &impl smithay::reexports::drm::control::Device,
    conn: connector::Handle,
    name: &str,
    entry: &str,
) -> Option<u64> {
    let props = drm.get_properties(conn).ok()?;
    let (handles, _) = props.as_props_and_values();
    handles.iter().find_map(|h| {
        let info = drm.get_property(*h).ok()?;
        if info.name().to_str() != Ok(name) {
            return None;
        }
        match info.value_type() {
            property::ValueType::Enum(values) => {
                let (raw, entries) = values.values();
                raw.iter()
                    .zip(entries)
                    .find(|(_, e)| e.name().to_str() == Ok(entry))
                    .map(|(r, _)| *r)
            }
            _ => None,
        }
    })
}

fn vblank(state: &mut Reika, crtc: crtc::Handle, metadata: Option<&DrmEventMetadata>) {
    let handle = state.loop_handle.clone();
    let Some(b) = kms(state) else { return };
    let Some(surface) = b.device.as_mut().and_then(|d| d.surfaces.get_mut(&crtc)) else {
        return;
    };
    let mut shown = None;
    match surface.drm_output.frame_submitted() {
        Ok(Some(drawn)) => {
            if std::mem::take(&mut surface.waking) {
                tracing::info!(output = surface.output.name(), "first frame shown after waking");
            }
            surface.drawn = true;
            shown = Some((surface.output.clone(), drawn));
        }
        Ok(None) => {}
        Err(e) => tracing::warn!(output = surface.output.name(), "frame: {e:?}"),
    }
    surface.pending = false;
    if surface.dirty && !surface.off && !surface.held && surface.timer.is_none() {
        // Render 60 % into the next refresh: clients draw in the first part.
        // A tearing output renders at once: that is the point of tearing.
        let delay = if surface.tearing {
            Duration::ZERO
        } else {
            surface.frame_time().mul_f64(0.6)
        };
        surface.timer = schedule(&handle, crtc, delay);
    }
    if let Some((output, drawn)) = shown {
        state.lock_frame_shown(&output, drawn.lock);
        send_feedback(&output, drawn, metadata);
    }
}

/// Answers the feedback of a frame that was shown, with the kernel's time.
fn send_feedback(output: &Output, drawn: Drawn, metadata: Option<&DrmEventMetadata>) {
    let mut flags = Kind::HwCompletion;
    if !drawn.tearing {
        flags |= Kind::Vsync;
    }
    // Drivers without the time say zero.
    let time = match metadata.map(|m| m.time) {
        Some(DrmEventTime::Monotonic(time)) if !time.is_zero() => {
            flags |= Kind::HwClock;
            time
        }
        _ => presentation::now(),
    };
    let sequence = metadata.map_or(0, |m| u64::from(m.sequence));
    drawn.feedback.shown(output, time, sequence, flags);
}

/// Sends the frame callbacks that waited after a frame without a change.
fn send_waiting(state: &mut Reika, crtc: crtc::Handle) {
    let Some(b) = kms(state) else { return };
    let Some(surface) = b.device.as_mut().and_then(|d| d.surfaces.get_mut(&crtc)) else {
        return;
    };
    surface.callbacks = None;
    // An output that is off has its own, slow ones.
    if surface.off || surface.held {
        return;
    }
    surface.pace.sent(Instant::now());
    let output = surface.output.clone();
    render::send_frames(state, &output);
}

fn render_surface(state: &mut Reika, crtc: crtc::Handle) {
    let Backend::Kms(mut b) = std::mem::replace(&mut state.backend, Backend::None) else {
        return;
    };
    if let Some(surface) = b.device.as_mut().and_then(|d| d.surfaces.get_mut(&crtc)) {
        surface.timer = None;
    }
    if b.active {
        render_one(state, &mut b, crtc);
    }
    state.backend = Backend::Kms(b);
}

fn render_one(state: &mut Reika, b: &mut KmsBackend, crtc: crtc::Handle) {
    let Some(device) = b.device.as_mut() else { return };
    let Some(surface) = device.surfaces.get_mut(&crtc) else {
        return;
    };
    let clear = render::clear_color(state, &surface.output);
    if surface.pending || surface.off || surface.held || !surface.dirty {
        return;
    }
    surface.dirty = false;
    // VRR policy: on, off, or while a fullscreen window is on top (games).
    let want_vrr = surface.vrr_capable && state.uses_vrr(&surface.output, surface.vrr);
    if want_vrr != surface.vrr_on {
        match surface.drm_output.with_compositor(|c| c.use_vrr(want_vrr)) {
            Ok(()) => {
                surface.vrr_on = want_vrr;
                tracing::info!(output = surface.output.name(), on = want_vrr, "VRR");
            }
            Err(e) => {
                tracing::warn!(output = surface.output.name(), "VRR: {e:?}");
                surface.vrr_capable = false;
            }
        }
    }
    let tearing = state.tearing_on(&surface.output);
    if tearing != surface.tearing {
        tracing::info!(output = surface.output.name(), tearing, "tearing");
        surface.tearing = tearing;
        surface.frames = 0;
        surface.counted_since = Instant::now();
    }
    let mut flags = b.frame_flags;
    if tearing {
        flags |= FrameFlags::ALLOW_TEARING;
    }
    let lock = state.lock_generation();
    let refresh = presentation::refresh(&surface.output, surface.vrr_on);
    let elements = render::output_elements(state, &mut device.renderer, &surface.output);
    let result = surface
        .drm_output
        .render_frame(&mut device.renderer, &elements, clear, flags)
        .map_err(|e| format!("{e:?}"))
        .and_then(|frame| {
            let feedback = state.take_feedback(&surface.output, &frame.states, !frame.is_empty, refresh);
            if frame.is_empty {
                return Ok(false);
            }
            let drawn = Drawn {
                lock,
                feedback,
                tearing,
            };
            surface.drm_output.queue_frame(drawn).map(|_| true).map_err(|e| {
                let e: SwapBuffersError = e.into();
                format!("{e:?}")
            })
        });
    match result {
        Ok(queued) => {
            surface.pending = queued;
            if !queued {
                // No change from what is shown (no frame was on its way), and
                // no vertical blank to wait for.
                state.lock_frame_shown(&surface.output, lock);
            }
            if queued && surface.tearing {
                surface.frames += 1;
                let elapsed = surface.counted_since.elapsed();
                if elapsed >= Duration::from_secs(5) {
                    tracing::info!(
                        output = surface.output.name(),
                        fps = (f64::from(surface.frames) / elapsed.as_secs_f64()).round(),
                        "tearing frame rate"
                    );
                    surface.frames = 0;
                    surface.counted_since = Instant::now();
                }
            }
        }
        Err(e) => {
            tracing::warn!(output = surface.output.name(), "rendering: {e}");
            // After a terminal switch another program may have left the
            // display in a state the next commit cannot start from.
            if e.contains("TestFailed")
                && let Err(e) = device.manager.device_mut().reset_state()
            {
                tracing::error!("resetting the display state: {e}");
            }
            surface.dirty = true;
        }
    }
    // Without a change there is no vertical blank to wait for, so the
    // callbacks wait for the time of the next one. A real frame does not
    // wait with them.
    let now = Instant::now();
    let wait = match surface.pending {
        true => Duration::ZERO,
        false => surface.pace.wait(now, surface.frame_time()),
    };
    if wait.is_zero() {
        if let Some(timer) = surface.callbacks.take() {
            state.loop_handle.remove(timer);
        }
        surface.pace.sent(now);
        render::send_frames(state, &surface.output);
    } else if surface.callbacks.is_none() {
        surface.callbacks = state
            .loop_handle
            .insert_source(Timer::from_duration(wait), move |_, _, state| {
                send_waiting(state, crtc);
                TimeoutAction::Drop
            })
            .ok();
    }
    if state.screenshot.take().is_some() {
        tracing::warn!("screenshots are not available on the console yet");
    }
}
