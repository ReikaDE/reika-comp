// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A client that keeps the clipboard's history: `ext-data-control-v1`.

use std::{collections::HashMap, os::fd::AsFd, sync::Arc};

use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};

use super::{
    ClientState, TestClient,
    clipboard::{Pipe, TEXT, rustix_pipe, write_to},
};

/// What a client heard.
#[derive(Debug, Default)]
pub struct Events {
    types: HashMap<u32, Vec<String>>,
    /// What is on the clipboard.
    pub offer: Option<ExtDataControlOfferV1>,
    /// `selection` events.
    pub selections: u32,
    /// Sources that were replaced.
    pub cancelled: u32,
}

pub struct DataControl {
    device: ExtDataControlDeviceV1,
    manager: ExtDataControlManagerV1,
}

impl TestClient {
    pub fn data_control(&mut self) -> DataControl {
        let manager: ExtDataControlManagerV1 = self.bind_global("ext_data_control_manager_v1", 1, ());
        let seat = self.state.seat.clone().unwrap();
        DataControl {
            device: manager.get_data_device(&seat, &self.qh, ()),
            manager,
        }
    }

    /// Puts a text on the clipboard, with or without the keyboard.
    pub fn control_copy(&self, control: &DataControl, text: &str) {
        let data = Arc::new(text.as_bytes().to_vec());
        let source = control.manager.create_data_source(&self.qh, data);
        source.offer(TEXT.into());
        control.device.set_selection(Some(&source));
    }

    /// The types on the clipboard, and its text through the returned pipe.
    pub fn control_receive(&self) -> Option<(Vec<String>, Pipe)> {
        let events = &self.state.data_control;
        let offer = events.offer.as_ref()?;
        let types = events.types.get(&offer.id().protocol_id()).cloned();
        let (read, write) = rustix_pipe();
        offer.receive(TEXT.into(), write.as_fd());
        self.conn.flush().expect("client flush");
        Some((types.unwrap_or_default(), Pipe::new(read)))
    }
}

wayland_client::delegate_noop!(ClientState: ignore ExtDataControlManagerV1);

impl Dispatch<ExtDataControlDeviceV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_device_v1::Event::Selection { id } = event {
            state.data_control.selections += 1;
            state.data_control.offer = id;
        }
    }

    wayland_client::event_created_child!(ClientState, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        offer: &ExtDataControlOfferV1,
        event: ext_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event {
            let types = &mut state.data_control.types;
            types.entry(offer.id().protocol_id()).or_default().push(mime_type);
        }
    }
}

impl Dispatch<ExtDataControlSourceV1, Arc<Vec<u8>>> for ClientState {
    fn event(
        state: &mut Self,
        _: &ExtDataControlSourceV1,
        event: ext_data_control_source_v1::Event,
        data: &Arc<Vec<u8>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_source_v1::Event::Send { fd, .. } => write_to(fd, data),
            ext_data_control_source_v1::Event::Cancelled => state.data_control.cancelled += 1,
            _ => {}
        }
    }
}
