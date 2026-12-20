// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A client that drags and drops, also with a window that follows the drag
//! (`xdg_toplevel_drag_v1`), as browsers move tabs.

use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    protocol::{
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::{DndAction, WlDataDeviceManager},
        wl_data_offer::WlDataOffer,
        wl_data_source::{self, WlDataSource},
        wl_surface::WlSurface,
    },
};
use wayland_protocols::xdg::toplevel_drag::v1::client::{
    xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1, xdg_toplevel_drag_v1::XdgToplevelDragV1,
};

use super::{ClientState, TestClient};

pub const TAB: &str = "test/tab";

/// What a client heard of drags.
#[derive(Debug, Clone, PartialEq)]
pub enum DragEvent {
    /// The surface's protocol ID.
    Enter(u32),
    Leave,
    Drop,
    DropPerformed,
    Finished,
    Cancelled,
}

#[derive(Debug, Default)]
pub struct DragEvents {
    pub heard: Vec<DragEvent>,
    offer: Option<WlDataOffer>,
}

/// User data of a source that is dragged.
pub struct Dragged;

pub struct Dragging {
    pub device: WlDataDevice,
    pub manager: WlDataDeviceManager,
    pub source: WlDataSource,
}

impl TestClient {
    /// A source to drag. Start the drag with `start_drag`.
    pub fn drag_source(&mut self) -> Dragging {
        let seat = self.state.seat.clone().unwrap();
        let manager: WlDataDeviceManager = self.bind_global("wl_data_device_manager", 3, ());
        let device = manager.get_data_device(&seat, &self.qh, ());
        let source = manager.create_data_source(&self.qh, Dragged);
        source.offer(TAB.into());
        source.set_actions(DndAction::Move);
        Dragging {
            device,
            manager,
            source,
        }
    }

    pub fn toplevel_drag_manager(&mut self) -> XdgToplevelDragManagerV1 {
        self.bind_global("xdg_toplevel_drag_manager_v1", 1, ())
    }

    pub fn toplevel_drag(&mut self, dragging: &Dragging) -> XdgToplevelDragV1 {
        let manager = self.toplevel_drag_manager();
        manager.get_xdg_toplevel_drag(&dragging.source, &self.qh, ())
    }

    pub fn start_drag(&self, dragging: &Dragging, origin: &WlSurface, serial: u32) {
        dragging
            .device
            .start_drag(Some(&dragging.source), origin, None, serial);
    }

    /// What it heard of drags since the last time.
    pub fn heard(&mut self) -> Vec<DragEvent> {
        std::mem::take(&mut self.state.drags.heard)
    }
}

/// A data device's event, if it is of a drag: takes what is offered.
pub fn device_event(state: &mut ClientState, event: wl_data_device::Event) {
    let drags = &mut state.drags;
    match event {
        wl_data_device::Event::Enter {
            serial, surface, id, ..
        } => {
            drags.heard.push(DragEvent::Enter(surface.id().protocol_id()));
            if let Some(offer) = &id {
                offer.accept(serial, Some(TAB.into()));
                offer.set_actions(DndAction::Move, DndAction::Move);
            }
            drags.offer = id;
        }
        wl_data_device::Event::Leave => {
            drags.heard.push(DragEvent::Leave);
            drags.offer = None;
        }
        wl_data_device::Event::Drop => {
            drags.heard.push(DragEvent::Drop);
            if let Some(offer) = drags.offer.take() {
                offer.finish();
            }
        }
        _ => {}
    }
}

wayland_client::delegate_noop!(ClientState: ignore XdgToplevelDragManagerV1);
wayland_client::delegate_noop!(ClientState: ignore XdgToplevelDragV1);

impl Dispatch<WlDataSource, Dragged> for ClientState {
    fn event(
        state: &mut Self,
        _: &WlDataSource,
        event: wl_data_source::Event,
        _: &Dragged,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let heard = match event {
            wl_data_source::Event::DndDropPerformed => DragEvent::DropPerformed,
            wl_data_source::Event::DndFinished => DragEvent::Finished,
            wl_data_source::Event::Cancelled => DragEvent::Cancelled,
            _ => return,
        };
        state.drags.heard.push(heard);
    }
}
