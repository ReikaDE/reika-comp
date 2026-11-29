// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A taskbar: a client of both window lists.

use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, protocol::wl_output};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self as wlr_handle, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self as wlr_manager, ZwlrForeignToplevelManagerV1},
};

use super::{ClientState, TestClient};

pub use wlr_handle::State;

/// A window in `wlr-foreign-toplevel-management-v1`.
#[derive(Debug, Clone)]
pub struct WlrWindow {
    pub handle: ZwlrForeignToplevelHandleV1,
    pub title: String,
    pub app_id: String,
    pub state: Vec<State>,
    pub outputs: Vec<wl_output::WlOutput>,
    pub parent: Option<ZwlrForeignToplevelHandleV1>,
    /// Every event, in order, by name (with the title or app ID).
    pub log: Vec<String>,
}

/// A window in `ext-foreign-toplevel-list-v1`.
#[derive(Debug, Clone)]
pub struct ExtWindow {
    pub handle: ExtForeignToplevelHandleV1,
    pub identifier: String,
    pub title: String,
    pub app_id: String,
    pub log: Vec<String>,
}

impl WlrWindow {
    pub fn has(&self, state: State) -> bool {
        self.state.contains(&state)
    }

    pub fn count(&self, event: &str) -> usize {
        self.log.iter().filter(|e| *e == event).count()
    }
}

impl TestClient {
    pub fn wlr_list(&mut self) -> ZwlrForeignToplevelManagerV1 {
        self.wlr_list_version(3)
    }

    pub fn wlr_list_version(&mut self, version: u32) -> ZwlrForeignToplevelManagerV1 {
        self.bind_global("zwlr_foreign_toplevel_manager_v1", version, ())
    }

    pub fn ext_list(&mut self) -> ExtForeignToplevelListV1 {
        self.bind_global("ext_foreign_toplevel_list_v1", 1, ())
    }

    /// The open window with this title in the wlr list.
    pub fn wlr(&self, title: &str) -> &WlrWindow {
        let open = |w: &&WlrWindow| w.title == title && w.count("closed") == 0;
        let mut found = self.state.wlr_windows.iter().filter(open);
        let window = found.next().unwrap_or_else(|| panic!("no {title:?}"));
        assert!(found.next().is_none(), "two windows {title:?}");
        window
    }

    /// Forgets the events received so far.
    pub fn clear_window_logs(&mut self) {
        self.state.wlr_windows.iter_mut().for_each(|w| w.log.clear());
        self.state.ext_windows.iter_mut().for_each(|w| w.log.clear());
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        event: wlr_manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wlr_manager::Event::Toplevel { toplevel } => state.wlr_windows.push(WlrWindow {
                handle: toplevel,
                title: String::new(),
                app_id: String::new(),
                state: Vec::new(),
                outputs: Vec::new(),
                parent: None,
                log: Vec::new(),
            }),
            wlr_manager::Event::Finished => state.wlr_finished = true,
            _ => {}
        }
    }

    wayland_client::event_created_child!(ClientState, ZwlrForeignToplevelManagerV1, [
        wlr_manager::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        handle: &ZwlrForeignToplevelHandleV1,
        event: wlr_handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let window = state
            .wlr_windows
            .iter_mut()
            .find(|w| &w.handle == handle)
            .expect("an announced window");
        window.log.push(match event {
            wlr_handle::Event::Title { title } => {
                window.title = title.clone();
                format!("title {title}")
            }
            wlr_handle::Event::AppId { app_id } => {
                window.app_id = app_id.clone();
                format!("app_id {app_id}")
            }
            wlr_handle::Event::State { state } => {
                window.state = state
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|s| State::try_from(u32::from_ne_bytes(*s)).expect("a state"))
                    .collect();
                "state".into()
            }
            wlr_handle::Event::OutputEnter { output } => {
                assert!(!window.outputs.contains(&output), "entered twice");
                window.outputs.push(output);
                "enter".into()
            }
            wlr_handle::Event::OutputLeave { output } => {
                assert!(window.outputs.contains(&output), "left without entering");
                window.outputs.retain(|o| *o != output);
                "leave".into()
            }
            wlr_handle::Event::Parent { parent } => {
                window.parent = parent;
                "parent".into()
            }
            wlr_handle::Event::Done => "done".into(),
            wlr_handle::Event::Closed => "closed".into(),
            other => panic!("unexpected {other:?}"),
        });
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            state.ext_windows.push(ExtWindow {
                handle: toplevel,
                identifier: String::new(),
                title: String::new(),
                app_id: String::new(),
                log: Vec::new(),
            });
        }
    }

    wayland_client::event_created_child!(ClientState, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        handle: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_foreign_toplevel_handle_v1::Event;
        let window = state
            .ext_windows
            .iter_mut()
            .find(|w| w.handle.id() == handle.id())
            .expect("an announced window");
        window.log.push(match event {
            Event::Identifier { identifier } => {
                window.identifier = identifier;
                "identifier".into()
            }
            Event::Title { title } => {
                window.title = title.clone();
                format!("title {title}")
            }
            Event::AppId { app_id } => {
                window.app_id = app_id.clone();
                format!("app_id {app_id}")
            }
            Event::Done => "done".into(),
            Event::Closed => "closed".into(),
            other => panic!("unexpected {other:?}"),
        });
    }
}
