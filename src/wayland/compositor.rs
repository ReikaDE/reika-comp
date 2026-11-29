// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    desktop::PopupKind,
    reexports::wayland_server::{
        Client,
        protocol::{wl_buffer, wl_surface::WlSurface},
    },
    wayland::{
        buffer::BufferHandler,
        compositor::{
            CompositorClientState, CompositorHandler, CompositorState, get_parent, is_sync_subsurface,
            with_states,
        },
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
