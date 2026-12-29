// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A client that copies and pastes: the clipboard (`wl_data_device`) and the
//! primary selection.

use std::{
    fs::File,
    io::{Read, Write},
    os::fd::{AsFd, OwnedFd},
    sync::Arc,
};

use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    protocol::{
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::WlDataDeviceManager,
        wl_data_offer::{self, WlDataOffer},
        wl_data_source::{self, WlDataSource},
    },
};
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
    zwp_primary_selection_device_v1::{self, ZwpPrimarySelectionDeviceV1},
    zwp_primary_selection_offer_v1::{self, ZwpPrimarySelectionOfferV1},
    zwp_primary_selection_source_v1::{self, ZwpPrimarySelectionSourceV1},
};

use super::{ClientState, TestClient};

pub const TEXT: &str = "text/plain;charset=utf-8";

/// The clipboard, or what is selected (pasted with the middle button).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Clipboard,
    Primary,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Clipboard, Kind::Primary];
}

#[derive(Debug, Clone, PartialEq)]
pub enum Offer {
    Clipboard(WlDataOffer),
    Primary(ZwpPrimarySelectionOfferV1),
}

/// What a client heard.
#[derive(Debug, Default)]
pub struct ClipboardEvents {
    /// Every offer, by its protocol ID, and its types. (IDs are used again.)
    types: std::collections::HashMap<u32, Vec<String>>,
    pub clipboard: Option<Offer>,
    pub primary: Option<Offer>,
    /// Clipboard selections offered.
    pub offered: u32,
    /// Sources that were replaced.
    pub cancelled: u32,
}

pub enum Device {
    Clipboard(WlDataDevice, WlDataDeviceManager),
    Primary(ZwpPrimarySelectionDeviceV1, ZwpPrimarySelectionDeviceManagerV1),
}

impl TestClient {
    pub fn data_device(&mut self) -> WlDataDevice {
        let manager: WlDataDeviceManager = self.bind_global("wl_data_device_manager", 3, ());
        let seat = self.state.seat.clone().unwrap();
        manager.get_data_device(&seat, &self.qh, ())
    }

    pub fn selection_device(&mut self, kind: Kind) -> Device {
        let seat = self.state.seat.clone().unwrap();
        match kind {
            Kind::Clipboard => {
                let manager: WlDataDeviceManager = self.bind_global("wl_data_device_manager", 3, ());
                Device::Clipboard(manager.get_data_device(&seat, &self.qh, ()), manager)
            }
            Kind::Primary => {
                let manager: ZwpPrimarySelectionDeviceManagerV1 =
                    self.bind_global("zwp_primary_selection_device_manager_v1", 1, ());
                Device::Primary(manager.get_device(&seat, &self.qh, ()), manager)
            }
        }
    }

    /// Copies a text. The client must have the keyboard.
    pub fn copy(&self, device: &Device, text: &str) {
        let data = Arc::new(text.as_bytes().to_vec());
        match device {
            Device::Clipboard(device, manager) => {
                let source = manager.create_data_source(&self.qh, data);
                source.offer(TEXT.into());
                device.set_selection(Some(&source), 0);
            }
            Device::Primary(device, manager) => {
                let source = manager.create_source(&self.qh, data);
                source.offer(TEXT.into());
                device.set_selection(Some(&source), 0);
            }
        }
    }

    /// Takes back what it copied: nothing is selected.
    pub fn clear_selection(&self, device: &Device) {
        match device {
            Device::Clipboard(device, _) => device.set_selection(None, 0),
            Device::Primary(device, _) => device.set_selection(None, 0),
        }
    }

    /// What is offered to this client, and its types.
    pub fn offer(&self, kind: Kind) -> Option<(Offer, Vec<String>)> {
        let events = &self.state.clipboard;
        let offer = match kind {
            Kind::Clipboard => events.clipboard.clone(),
            Kind::Primary => events.primary.clone(),
        }?;
        let types = events.types.get(&offer.id()).cloned().unwrap_or_default();
        Some((offer, types))
    }

    /// Asks for an offer's text; it comes through the returned pipe.
    pub fn receive(&self, offer: &Offer) -> Pipe {
        let (read, write) = rustix_pipe();
        match offer {
            Offer::Clipboard(offer) => offer.receive(TEXT.into(), write.as_fd()),
            Offer::Primary(offer) => offer.receive(TEXT.into(), write.as_fd()),
        }
        self.conn.flush().expect("client flush");
        Pipe::new(read)
    }
}

impl Offer {
    fn id(&self) -> u32 {
        match self {
            Offer::Clipboard(offer) => offer.id().protocol_id(),
            Offer::Primary(offer) => offer.id().protocol_id(),
        }
    }
}

pub fn rustix_pipe() -> (File, OwnedFd) {
    use smithay::reexports::rustix::pipe::{PipeFlags, pipe_with};
    use std::os::fd::IntoRawFd;
    let (read, write) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
    // Only the reading end: the writer may expect a blocking one.
    let raw = read.into_raw_fd();
    use std::os::fd::FromRawFd;
    // Safety: the descriptor was just taken from its owner.
    let read = unsafe { File::from_raw_fd(raw) };
    smithay::reexports::rustix::fs::fcntl_setfl(&read, smithay::reexports::rustix::fs::OFlags::NONBLOCK)
        .expect("non-blocking pipe");
    (read, write)
}

/// What arrives for a paste.
pub struct Pipe {
    file: File,
    pub data: Vec<u8>,
    /// Closed at the other end: that was all.
    pub done: bool,
}

impl Pipe {
    pub fn new(file: File) -> Pipe {
        Pipe {
            file,
            data: Vec::new(),
            done: false,
        }
    }

    /// Reads what there is.
    pub fn read(&mut self) {
        let mut buffer = [0; 65536];
        while !self.done {
            match self.file.read(&mut buffer) {
                Ok(0) => self.done = true,
                Ok(n) => self.data.extend(&buffer[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return,
                Err(e) => panic!("reading: {e}"),
            }
        }
    }
}

wayland_client::delegate_noop!(ClientState: ignore WlDataDeviceManager);
wayland_client::delegate_noop!(ClientState: ignore ZwpPrimarySelectionDeviceManagerV1);

impl Dispatch<WlDataDevice, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_device::Event::Selection { id } = event {
            state.clipboard.offered += u32::from(id.is_some());
            state.clipboard.clipboard = id.map(Offer::Clipboard);
        } else {
            super::dragging::device_event(state, event);
        }
    }

    wayland_client::event_created_child!(ClientState, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<ZwpPrimarySelectionDeviceV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ZwpPrimarySelectionDeviceV1,
        event: zwp_primary_selection_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_primary_selection_device_v1::Event::Selection { id } = event {
            state.clipboard.primary = id.map(Offer::Primary);
        }
    }

    wayland_client::event_created_child!(ClientState, ZwpPrimarySelectionDeviceV1, [
        zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE => (ZwpPrimarySelectionOfferV1, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for ClientState {
    fn event(
        state: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            let types = &mut state.clipboard.types;
            types.entry(offer.id().protocol_id()).or_default().push(mime_type);
        }
    }
}

impl Dispatch<ZwpPrimarySelectionOfferV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        offer: &ZwpPrimarySelectionOfferV1,
        event: zwp_primary_selection_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_primary_selection_offer_v1::Event::Offer { mime_type } = event {
            let types = &mut state.clipboard.types;
            types.entry(offer.id().protocol_id()).or_default().push(mime_type);
        }
    }
}

pub fn write_to(fd: OwnedFd, data: &[u8]) {
    // Short texts only: they fit into the pipe.
    let _ = File::from(fd).write_all(data);
}

impl Dispatch<WlDataSource, Arc<Vec<u8>>> for ClientState {
    fn event(
        state: &mut Self,
        _: &WlDataSource,
        event: wl_data_source::Event,
        data: &Arc<Vec<u8>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { fd, .. } => write_to(fd, data),
            wl_data_source::Event::Cancelled => state.clipboard.cancelled += 1,
            _ => {}
        }
    }
}

impl Dispatch<ZwpPrimarySelectionSourceV1, Arc<Vec<u8>>> for ClientState {
    fn event(
        state: &mut Self,
        _: &ZwpPrimarySelectionSourceV1,
        event: zwp_primary_selection_source_v1::Event,
        data: &Arc<Vec<u8>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_primary_selection_source_v1::Event::Send { fd, .. } => write_to(fd, data),
            zwp_primary_selection_source_v1::Event::Cancelled => state.clipboard.cancelled += 1,
            _ => {}
        }
    }
}
