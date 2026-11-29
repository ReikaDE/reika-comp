// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `ext-workspace-v1`: the virtual desktops for pagers.
//!
//! One workspace group holds every desktop and spans every output (the
//! desktops are global). Each round, every pager's view is compared with
//! the desktops and only the differences are sent, followed by `done`. That
//! also covers pagers that bind an output after the workspace manager, as
//! Waybar does: the previous attempt had to tell them about the output when
//! they bound it.
//!
//! Pagers may activate a desktop, add one (up to six), and remove an empty
//! one; requests take effect on `commit`.

use smithay::{
    reexports::{
        wayland_protocols::ext::workspace::v1::server::{
            ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1, GroupCapabilities},
            ext_workspace_handle_v1::{self, ExtWorkspaceHandleV1, WorkspaceCapabilities},
            ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
        },
        wayland_server::{
            Client, DataInit, DisplayHandle, New, Resource,
            backend::{ClientId, ObjectId},
            protocol::wl_output::WlOutput,
        },
    },
    wayland::{Dispatch2, GlobalDispatch2},
};

use crate::state::Reika;

#[derive(Debug, Default)]
pub struct WorkspaceState {
    managers: Vec<Manager>,
}

#[derive(Debug)]
struct Manager {
    manager: ExtWorkspaceManagerV1,
    group: Option<ExtWorkspaceGroupHandleV1>,
    /// Outputs the group was announced on.
    outputs: Vec<WlOutput>,
    workspaces: Vec<Sent>,
    pending: Vec<Request>,
    stopped: bool,
}

/// What a pager was told about a desktop.
#[derive(Debug)]
struct Sent {
    desk: u32,
    handle: ExtWorkspaceHandleV1,
    name: String,
    index: u32,
    state: ext_workspace_handle_v1::State,
}

#[derive(Debug, Clone)]
enum Request {
    Activate(u32),
    Create(String),
    Remove(u32),
}

/// A desktop as pagers see it.
struct DeskView {
    id: u32,
    name: String,
    index: u32,
    state: ext_workspace_handle_v1::State,
}

pub struct WorkspaceGlobal;

pub struct ManagerData;

pub struct GroupData {
    manager: ObjectId,
}

pub struct WorkspaceData {
    manager: ObjectId,
    desk: u32,
}

impl WorkspaceState {
    pub fn new(dh: &DisplayHandle) -> WorkspaceState {
        dh.create_global::<Reika, ExtWorkspaceManagerV1, _>(1, WorkspaceGlobal);
        WorkspaceState::default()
    }

    fn manager(&mut self, id: &ObjectId) -> Option<&mut Manager> {
        self.managers.iter_mut().find(|m| &m.manager.id() == id)
    }
}

impl Reika {
    /// Sends every pager what changed since it was last told.
    pub fn refresh_workspaces(&mut self) {
        if self.workspaces.managers.is_empty() {
            return;
        }
        let desks: Vec<DeskView> = (0..self.desks.len())
            .map(|i| {
                let mut state = ext_workspace_handle_v1::State::empty();
                if i == self.current_desk {
                    state |= ext_workspace_handle_v1::State::Active;
                }
                if self.desk_windows(i).iter().any(|w| w.data().urgent) {
                    state |= ext_workspace_handle_v1::State::Urgent;
                }
                DeskView {
                    id: self.desks[i].id,
                    name: self.desk_name(i),
                    index: i as u32,
                    state,
                }
            })
            .collect();
        let outputs = self.outputs();
        let dh = self.display_handle.clone();
        self.workspaces.managers.retain(|m| m.manager.is_alive());
        for manager in &mut self.workspaces.managers {
            if !manager.stopped {
                manager.refresh(&dh, &desks, &outputs);
            }
        }
    }

    fn apply_workspace_requests(&mut self, requests: Vec<Request>) {
        for request in requests {
            tracing::debug!(?request, "ext-workspace");
            match request {
                Request::Activate(id) => {
                    if let Some(index) = self.desk_index(id) {
                        self.switch_desktop(index);
                    }
                }
                Request::Create(name) => {
                    if !self.add_desktop(name) {
                        tracing::info!(
                            "a pager asked for a desktop past the limit of {}",
                            crate::shell::MAX_DESKS
                        );
                    }
                }
                Request::Remove(id) => {
                    if let Some(index) = self.desk_index(id)
                        && !self.remove_desktop(index)
                    {
                        tracing::info!(
                            desktop = index + 1,
                            "a pager asked to remove a desktop that is not empty, or the last one"
                        );
                    }
                }
            }
        }
        self.refresh_workspaces();
    }
}

impl Manager {
    fn refresh(&mut self, dh: &DisplayHandle, desks: &[DeskView], outputs: &[smithay::output::Output]) {
        let Ok(client) = dh.get_client(self.manager.id()) else {
            return;
        };
        let version = self.manager.version();
        let mut changed = false;

        let group = match &self.group {
            Some(g) => g.clone(),
            None => {
                let data = GroupData {
                    manager: self.manager.id(),
                };
                let Ok(group) =
                    client.create_resource::<ExtWorkspaceGroupHandleV1, _, Reika>(dh, version, data)
                else {
                    return;
                };
                self.manager.workspace_group(&group);
                group.capabilities(GroupCapabilities::CreateWorkspace);
                self.group = Some(group.clone());
                changed = true;
                group
            }
        };

        let bound: Vec<WlOutput> = outputs.iter().flat_map(|o| o.client_outputs(&client)).collect();
        for output in bound.iter().filter(|o| !self.outputs.contains(o)) {
            group.output_enter(output);
            changed = true;
        }
        for output in self.outputs.iter().filter(|o| !bound.contains(o)) {
            if output.is_alive() {
                group.output_leave(output);
                changed = true;
            }
        }
        self.outputs = bound;

        self.workspaces.retain(|sent| {
            if desks.iter().any(|d| d.id == sent.desk) {
                return true;
            }
            group.workspace_leave(&sent.handle);
            sent.handle.removed();
            changed = true;
            false
        });

        for desk in desks {
            match self.workspaces.iter_mut().find(|s| s.desk == desk.id) {
                Some(sent) => {
                    if sent.name != desk.name {
                        sent.handle.name(desk.name.clone());
                        sent.name = desk.name.clone();
                        changed = true;
                    }
                    if sent.index != desk.index {
                        sent.handle.coordinates(desk.index.to_ne_bytes().to_vec());
                        sent.index = desk.index;
                        changed = true;
                    }
                    if sent.state != desk.state {
                        sent.handle.state(desk.state);
                        sent.state = desk.state;
                        changed = true;
                    }
                }
                None => {
                    let data = WorkspaceData {
                        manager: self.manager.id(),
                        desk: desk.id,
                    };
                    let Ok(handle) =
                        client.create_resource::<ExtWorkspaceHandleV1, _, Reika>(dh, version, data)
                    else {
                        continue;
                    };
                    self.manager.workspace(&handle);
                    handle.id(format!("reika-desktop-{}", desk.id));
                    handle.name(desk.name.clone());
                    handle.coordinates(desk.index.to_ne_bytes().to_vec());
                    handle.state(desk.state);
                    handle.capabilities(WorkspaceCapabilities::Activate | WorkspaceCapabilities::Remove);
                    group.workspace_enter(&handle);
                    self.workspaces.push(Sent {
                        desk: desk.id,
                        handle,
                        name: desk.name.clone(),
                        index: desk.index,
                        state: desk.state,
                    });
                    changed = true;
                }
            }
        }
        if changed {
            self.manager.done();
        }
    }
}

impl GlobalDispatch2<ExtWorkspaceManagerV1, Reika> for WorkspaceGlobal {
    fn bind(
        &self,
        state: &mut Reika,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtWorkspaceManagerV1>,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        let manager = data_init.init(resource, ManagerData);
        state.workspaces.managers.push(Manager {
            manager,
            group: None,
            outputs: Vec::new(),
            workspaces: Vec::new(),
            pending: Vec::new(),
            stopped: false,
        });
        state.refresh_workspaces();
    }

    fn can_view(&self, client: &Client) -> bool {
        crate::privilege::unsandboxed(client)
    }
}

impl Dispatch2<ExtWorkspaceManagerV1, Reika> for ManagerData {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        resource: &ExtWorkspaceManagerV1,
        request: ext_workspace_manager_v1::Request,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        let Some(manager) = state.workspaces.manager(&resource.id()) else {
            return;
        };
        match request {
            ext_workspace_manager_v1::Request::Commit => {
                let mut requests = std::mem::take(&mut manager.pending);
                if state.is_locked() {
                    requests.clear();
                }
                state.apply_workspace_requests(requests);
            }
            ext_workspace_manager_v1::Request::Stop => {
                manager.stopped = true;
                resource.finished();
            }
            _ => {}
        }
    }

    fn destroyed(&self, state: &mut Reika, _client: ClientId, resource: &ExtWorkspaceManagerV1) {
        state.workspaces.managers.retain(|m| &m.manager != resource);
    }
}

impl Dispatch2<ExtWorkspaceGroupHandleV1, Reika> for GroupData {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        _resource: &ExtWorkspaceGroupHandleV1,
        request: ext_workspace_group_handle_v1::Request,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        if let ext_workspace_group_handle_v1::Request::CreateWorkspace { workspace } = request
            && let Some(manager) = state.workspaces.manager(&self.manager)
        {
            manager.pending.push(Request::Create(workspace));
        }
    }
}

impl Dispatch2<ExtWorkspaceHandleV1, Reika> for WorkspaceData {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        _resource: &ExtWorkspaceHandleV1,
        request: ext_workspace_handle_v1::Request,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        let Some(manager) = state.workspaces.manager(&self.manager) else {
            return;
        };
        match request {
            ext_workspace_handle_v1::Request::Activate => manager.pending.push(Request::Activate(self.desk)),
            ext_workspace_handle_v1::Request::Remove => manager.pending.push(Request::Remove(self.desk)),
            // One active desktop at a time, and one group: nothing to deactivate or assign.
            _ => {}
        }
    }
}
