// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    desktop::PopupKind,
    reexports::{
        calloop::Interest,
        wayland_server::{
            Client, Resource,
            protocol::{wl_buffer, wl_surface::WlSurface},
        },
    },
    wayland::{
        buffer::BufferHandler,
        compositor::{
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, SurfaceAttributes,
            add_blocker, add_pre_commit_hook, get_parent, is_sync_subsurface, with_states,
        },
        dmabuf::get_dmabuf,
        shell::xdg::XdgToplevelSurfaceData,
        shm::{ShmHandler, ShmState},
    },
};

use crate::state::{ClientState, Reika};

impl CompositorHandler for Reika {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        // Xwayland's connection carries Smithay's own client data.
        if let Some(xwayland) = client.get_data::<smithay::xwayland::XWaylandClientData>() {
            return &xwayland.compositor_state;
        }
        &client
            .get_data::<ClientState>()
            .expect("client data")
            .compositor_state
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<Self, _>(surface, |state, _, surface| state.wait_for_drawing(surface));
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        crate::wayland::tearing::commit(surface);
        self.needs_redraw = true;

        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some(window) = self.find_window(&root) {
                window.0.on_commit();
                if &root == surface {
                    self.toplevel_committed(&window);
                }
            }
        }

        self.layer_committed(surface);
        self.popups.commit(surface);
        if let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface)
            && !popup.is_initial_configure_sent()
        {
            // The initial configure is always allowed.
            let _ = popup.send_configure();
        }
        self.presentation_committed(surface);
    }
}

impl Reika {
    /// Holds a commit back while the GPU still draws its buffer; the surface
    /// keeps its last finished one until then. Taken at once, the next frame
    /// of the whole output would wait for it: with a slow game, everything
    /// else on the screen, the pointer included, would be as slow.
    fn wait_for_drawing(&mut self, surface: &WlSurface) {
        let dmabuf = with_states(surface, |states| {
            match &states.cached_state.get::<SurfaceAttributes>().pending().buffer {
                Some(BufferAssignment::NewBuffer(buffer)) => get_dmabuf(buffer).ok().cloned(),
                _ => None,
            }
        });
        let Some(dmabuf) = dmabuf else { return };
        // An error means that it is finished already.
        let Ok((blocker, source)) = dmabuf.generate_blocker(Interest::READ) else {
            return;
        };
        let Some(client) = surface.client() else { return };
        let watched = self.loop_handle.insert_source(source, move |_, _, state| {
            let dh = state.display_handle.clone();
            state.client_compositor_state(&client).blocker_cleared(state, &dh);
            Ok(())
        });
        match watched {
            Ok(_) => add_blocker(surface, blocker),
            Err(e) => tracing::warn!("a buffer's fence: {e}"),
        }
    }

    fn toplevel_committed(&mut self, window: &crate::shell::ReikaWindow) {
        let Some(toplevel) = window.xdg() else { return };
        let initial_sent = with_states(toplevel.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .is_some_and(|d| d.lock().expect("toplevel data").initial_configure_sent)
        });
        if !initial_sent {
            self.initial_configure(window);
            return;
        }
        if self.unmapped.contains(window) {
            // Mapped on the first buffer, when the app ID and size are known.
            if window.0.bbox().size.w > 0 {
                self.map_window(window.clone());
            }
            return;
        }
        self.window_committed(window);
    }
}

impl BufferHandler for Reika {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for Reika {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}
