// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A shell that shows previews: a client of `reika_window_preview_v1`.

use reika_protocols::client::preview::{
    reika_window_preview_manager_v1::ReikaWindowPreviewManagerV1,
    reika_window_preview_v1::{self, ReikaWindowPreviewV1},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    protocol::{wl_region::WlRegion, wl_surface::WlSurface},
};

use super::{ClientState, TestClient, capture::Rect};

#[derive(Debug, Default)]
pub struct PreviewEvents {
    /// Every `window_size`, in order.
    pub sizes: Vec<(i32, i32)>,
    pub closed: u32,
}

pub struct TestPreview {
    pub preview: ReikaWindowPreviewV1,
    pub index: usize,
}

impl TestClient {
    pub fn preview_manager(&mut self) -> ReikaWindowPreviewManagerV1 {
        self.bind_global("reika_window_preview_manager_v1", 1, ())
    }

    /// A preview of the window with this identifier, without a rectangle.
    pub fn preview(
        &mut self,
        manager: &ReikaWindowPreviewManagerV1,
        host: &WlSurface,
        window: &str,
    ) -> TestPreview {
        let index = self.state.previews.len();
        self.state.previews.push(PreviewEvents::default());
        let preview = manager.get_preview(host, window.into(), &self.qh, index);
        TestPreview { preview, index }
    }

    pub fn preview_events(&self, preview: &TestPreview) -> &PreviewEvents {
        &self.state.previews[preview.index]
    }

    /// A region of `add` without `subtract`.
    pub fn region(&self, add: &[Rect], subtract: &[Rect]) -> WlRegion {
        let region = self.state.compositor().create_region(&self.qh, ());
        for (x, y, w, h) in add {
            region.add(*x, *y, *w, *h);
        }
        for (x, y, w, h) in subtract {
            region.subtract(*x, *y, *w, *h);
        }
        region
    }
}

impl TestPreview {
    pub fn place(&self, (x, y, w, h): (f64, f64, f64, f64)) {
        self.preview.set_rectangle(x, y, w, h);
    }
}

wayland_client::delegate_noop!(ClientState: ReikaWindowPreviewManagerV1);

impl Dispatch<ReikaWindowPreviewV1, usize> for ClientState {
    fn event(
        state: &mut Self,
        _: &ReikaWindowPreviewV1,
        event: reika_window_preview_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let events = &mut state.previews[*index];
        assert_eq!(events.closed, 0, "nothing comes after closed");
        match event {
            reika_window_preview_v1::Event::WindowSize { width, height } => {
                events.sizes.push((width, height));
            }
            reika_window_preview_v1::Event::Closed => events.closed += 1,
            other => panic!("unexpected {other:?}"),
        }
    }
}
