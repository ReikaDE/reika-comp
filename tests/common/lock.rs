// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A lock program: a client of `ext-session-lock-v1`.

use reika_comp::privilege::{Group, Trust};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    protocol::{wl_output::WlOutput, wl_surface::WlSurface},
};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::{self, ExtSessionLockV1},
};

use super::{ClientState, Fixture, TestClient};

/// What a client heard about its locks and lock surfaces.
#[derive(Debug, Default)]
pub struct LockEvents {
    /// `locked` and `finished`, in order.
    pub events: Vec<&'static str>,
    /// Configures of each lock surface, by index: serial and size.
    pub configures: Vec<Vec<(u32, (u32, u32))>>,
}

pub struct TestLockSurface {
    pub surface: WlSurface,
    pub role: ExtSessionLockSurfaceV1,
    pub index: usize,
}

impl TestLockSurface {
    pub fn id(&self) -> Option<u32> {
        Some(self.surface.id().protocol_id())
    }
}

impl Fixture {
    pub fn locker(&mut self) -> TestClient {
        self.client_with(Trust::Direct(vec![Group::Lock]))
    }

    /// Locks, with a lock surface in `color` on every output, until `locked`.
    pub fn lock(&mut self, color: u32) -> (TestClient, ExtSessionLockV1, Vec<TestLockSurface>) {
        let mut c = self.locker();
        let lock = c.request_lock();
        self.roundtrip(&mut c);
        let surfaces = c.lock_surfaces(self, &lock, color);
        self.render();
        self.roundtrip(&mut c);
        assert_eq!(c.state.lock.events, ["locked"]);
        (c, lock, surfaces)
    }
}

impl TestClient {
    pub fn request_lock(&mut self) -> ExtSessionLockV1 {
        let manager: ExtSessionLockManagerV1 = self.bind_global("ext_session_lock_manager_v1", 1, ());
        manager.lock(&self.qh, ())
    }

    pub fn lock_surface(&mut self, lock: &ExtSessionLockV1, output: &WlOutput) -> TestLockSurface {
        let index = self.state.lock.configures.len();
        self.state.lock.configures.push(Vec::new());
        let surface = self.state.compositor().create_surface(&self.qh, ());
        let role = lock.get_lock_surface(&surface, output, &self.qh, index);
        TestLockSurface { surface, role, index }
    }

    /// Acknowledges the last configure and draws at its size.
    pub fn draw_lock_surface(&mut self, s: &TestLockSurface, color: u32) {
        let (serial, (w, h)) = *self.state.lock.configures[s.index].last().expect("a configure");
        s.role.ack_configure(serial);
        let buffer = self.buffer((w as i32, h as i32), color);
        s.surface.attach(Some(&buffer), 0, 0);
        s.surface.damage_buffer(0, 0, w as i32, h as i32);
        s.surface.commit();
    }

    pub fn lock_surfaces(
        &mut self,
        f: &mut Fixture,
        lock: &ExtSessionLockV1,
        color: u32,
    ) -> Vec<TestLockSurface> {
        let outputs = self.state.outputs.clone();
        let surfaces: Vec<_> = outputs.iter().map(|o| self.lock_surface(lock, o)).collect();
        f.roundtrip(self);
        for s in &surfaces {
            self.draw_lock_surface(s, color);
        }
        f.roundtrip(self);
        f.roundtrip(self);
        surfaces
    }
}

wayland_client::delegate_noop!(ClientState: ignore ExtSessionLockManagerV1);

impl Dispatch<ExtSessionLockV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.lock.events.push(match event {
            ext_session_lock_v1::Event::Locked => "locked",
            ext_session_lock_v1::Event::Finished => "finished",
            other => panic!("unexpected {other:?}"),
        });
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, usize> for ClientState {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            state.lock.configures[*index].push((serial, (width, height)));
        }
    }
}

// The clipboard (`wl_data_device`): counts the selections offered.

use wayland_client::protocol::{
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::WlDataDeviceManager,
    wl_data_offer::WlDataOffer,
};

impl TestClient {
    pub fn data_device(&mut self) -> WlDataDevice {
        let manager: WlDataDeviceManager = self.bind_global("wl_data_device_manager", 3, ());
        let seat = self.state.seat.clone().unwrap();
        manager.get_data_device(&seat, &self.qh, ())
    }
}

wayland_client::delegate_noop!(ClientState: ignore WlDataDeviceManager);
wayland_client::delegate_noop!(ClientState: ignore WlDataOffer);

impl Dispatch<WlDataDevice, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_device::Event::Selection { id: Some(_) } = event {
            state.selections += 1;
        }
    }

    wayland_client::event_created_child!(ClientState, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}
