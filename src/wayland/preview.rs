// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `reika_window_preview_v1` (from `reika-protocols`): live previews of
//! windows on the shell's surfaces. The shell says where; `render` draws
//! the window's own textures there, small, so nothing is copied.
//!
//! - **Where a preview goes is part of its host surface's state,** and
//!   applies with the host's commit, in step with what is drawn around it.
//! - **Hidden windows** (minimized, on another desktop) keep getting frame
//!   callbacks while a preview shows them (`Reika::only_previewed`).
//!
//! Only clients with the `windows` privilege see it, as the window lists.

use std::collections::HashMap;

use reika_protocols::server::preview::{
    reika_window_preview_manager_v1::{self, ReikaWindowPreviewManagerV1},
    reika_window_preview_v1::{self, ReikaWindowPreviewV1},
};
use smithay::{
    output::Output,
    reexports::wayland_server::{
        Client, DataInit, DisplayHandle, New, Resource,
        backend::{ClientId, ObjectId},
        protocol::wl_surface::WlSurface,
    },
    utils::{IsAlive, Logical, Rectangle, Size},
    wayland::{
        Dispatch2, GlobalDispatch2,
        compositor::{Cacheable, RectangleKind, RegionAttributes, get_region_attributes, with_states},
    },
};

use crate::{
    privilege::{self, Group},
    shell::ReikaWindow,
    state::Reika,
};

#[derive(Debug)]
pub struct PreviewState {
    /// In the order they were made: later ones are on top.
    previews: Vec<Preview>,
}

/// A preview of a window that is still open.
#[derive(Debug)]
struct Preview {
    resource: ReikaWindowPreviewV1,
    host: WlSurface,
    window: ReikaWindow,
    /// The window's size the client was told last.
    size: Option<Size<i32, Logical>>,
}

/// Where a preview goes on its host, in the host's coordinates.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Placement {
    pub area: Rectangle<f64, Logical>,
    /// The visible region, as rectangles that do not overlap; `None` for
    /// everything.
    pub visible: Option<Vec<Rectangle<i32, Logical>>>,
}

impl Placement {
    /// Where a window of this size is drawn: as large as fits, but not
    /// enlarged, and centered. `None` if nothing is.
    pub fn fit(&self, size: Size<i32, Logical>) -> Option<Rectangle<f64, Logical>> {
        let size = size.to_f64();
        let area = self.area;
        if size.w <= 0.0 || size.h <= 0.0 || area.size.w <= 0.0 || area.size.h <= 0.0 {
            return None;
        }
        let scale = (area.size.w / size.w).min(area.size.h / size.h).min(1.0);
        let size = size.upscale(scale);
        let loc = area.loc + (area.size - size).downscale(2.0).to_point();
        Some(Rectangle::new(loc, size))
    }
}

/// The placements on a host, by preview: double-buffered with the surface.
#[derive(Debug, Clone, Default)]
struct HostState {
    placements: HashMap<ObjectId, Placement>,
}

impl Cacheable for HostState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        self.clone()
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

pub struct ManagerGlobal;

pub struct ManagerData;

pub struct PreviewData {
    host: WlSurface,
}

impl PreviewState {
    pub fn new(dh: &DisplayHandle) -> PreviewState {
        dh.create_global::<Reika, ReikaWindowPreviewManagerV1, _>(1, ManagerGlobal);
        PreviewState { previews: Vec::new() }
    }

    /// The previews on a host surface, the top one first, with where they
    /// go as of its last commit.
    pub fn on(&self, host: &WlSurface) -> Vec<(ReikaWindow, Placement)> {
        let mut previews = self
            .previews
            .iter()
            .rev()
            .filter(|p| p.host == *host && p.window.alive())
            .peekable();
        // Most surfaces have none.
        if previews.peek().is_none() || !host.is_alive() {
            return Vec::new();
        }
        with_states(host, |states| {
            let mut cached = states.cached_state.get::<HostState>();
            let placements = &cached.current().placements;
            previews
                .filter_map(|p| Some((p.window.clone(), placements.get(&p.resource.id())?.clone())))
                .collect()
        })
    }
}

impl Reika {
    /// Runs after every round, after the window lists: tells the clients of
    /// windows that closed or have another size.
    pub fn refresh_previews(&mut self) {
        if self.previews.previews.is_empty() {
            return;
        }
        let windows = self.all_windows();
        self.previews.previews.retain_mut(|preview| {
            if !preview.window.alive() || !windows.contains(&preview.window) {
                preview.resource.closed();
                return false;
            }
            let size = preview.window.client_geometry().size;
            if preview.size != Some(size) {
                preview.resource.window_size(size.w, size.h);
                preview.size = Some(size);
            }
            true
        });
    }

    /// The windows no output shows, but previews on this one do. A window
    /// that several outputs preview belongs to the first of them.
    pub fn only_previewed(&self, output: &Output) -> Vec<ReikaWindow> {
        let mut found: Vec<(ReikaWindow, Output)> = Vec::new();
        for preview in &self.previews.previews {
            let window = &preview.window;
            if found.iter().any(|(w, _)| w == window) || self.space.elements().any(|w| w == window) {
                continue;
            }
            let drawn = |(w, placement): &(ReikaWindow, Placement)| {
                w == window && placement.fit(window.client_geometry().size).is_some()
            };
            if preview.host.is_alive()
                && self.previews.on(&preview.host).iter().any(drawn)
                && let Some(output) = self.presenting_output(&preview.host)
            {
                found.push((window.clone(), output));
            }
        }
        found.retain(|(_, o)| o == output);
        found.into_iter().map(|(window, _)| window).collect()
    }
}

/// A region as rectangles that do not overlap, so nothing is drawn twice.
fn rectangles(region: &RegionAttributes) -> Vec<Rectangle<i32, Logical>> {
    let mut rects: Vec<Rectangle<i32, Logical>> = Vec::new();
    for (kind, rect) in &region.rects {
        rects = Rectangle::subtract_rects_many(rects, [*rect]);
        if matches!(kind, RectangleKind::Add) {
            rects.push(*rect);
        }
    }
    rects.retain(|r| !r.is_empty());
    rects
}

impl GlobalDispatch2<ReikaWindowPreviewManagerV1, Reika> for ManagerGlobal {
    fn bind(
        &self,
        _state: &mut Reika,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ReikaWindowPreviewManagerV1>,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        data_init.init(resource, ManagerData);
    }

    fn can_view(&self, client: &Client) -> bool {
        privilege::has(client, Group::Windows)
    }
}

impl Dispatch2<ReikaWindowPreviewManagerV1, Reika> for ManagerData {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        _resource: &ReikaWindowPreviewManagerV1,
        request: reika_window_preview_manager_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        if let reika_window_preview_manager_v1::Request::GetPreview { id, host, window } = request {
            let resource = data_init.init(id, PreviewData { host: host.clone() });
            match state.window_named(&window) {
                Some(window) => state.previews.previews.push(Preview {
                    resource,
                    host,
                    window,
                    size: None,
                }),
                None => resource.closed(),
            }
        }
    }
}

impl PreviewData {
    /// Changes the placement that the host's next commit applies.
    fn change(&self, preview: &ReikaWindowPreviewV1, change: impl FnOnce(&mut Placement)) {
        if self.host.is_alive() {
            with_states(&self.host, |states| {
                let mut cached = states.cached_state.get::<HostState>();
                change(cached.pending().placements.entry(preview.id()).or_default());
            });
        }
    }
}

impl Dispatch2<ReikaWindowPreviewV1, Reika> for PreviewData {
    fn request(
        &self,
        _state: &mut Reika,
        _client: &Client,
        resource: &ReikaWindowPreviewV1,
        request: reika_window_preview_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        use reika_window_preview_v1::Request;
        match request {
            Request::SetRectangle { x, y, width, height } => {
                if width < 0.0 || height < 0.0 {
                    resource.post_error(
                        reika_window_preview_v1::Error::InvalidSize,
                        "the width and height must not be negative",
                    );
                    return;
                }
                let area = Rectangle::new((x, y).into(), (width, height).into());
                self.change(resource, |p| p.area = area);
            }
            Request::SetVisibleRegion { region } => {
                let visible = region.map(|r| rectangles(&get_region_attributes(&r)));
                self.change(resource, |p| p.visible = visible);
            }
            _ => {}
        }
    }

    fn destroyed(&self, state: &mut Reika, _client: ClientId, resource: &ReikaWindowPreviewV1) {
        state.previews.previews.retain(|p| p.resource != *resource);
        state.needs_redraw = true;
        if self.host.is_alive() {
            with_states(&self.host, |states| {
                let mut cached = states.cached_state.get::<HostState>();
                cached.pending().placements.remove(&resource.id());
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placement(x: f64, y: f64, w: f64, h: f64) -> Placement {
        Placement {
            area: Rectangle::new((x, y).into(), (w, h).into()),
            visible: None,
        }
    }

    #[test]
    fn windows_fit_centered_and_are_never_enlarged() {
        let wide = placement(10.0, 20.0, 200.0, 100.0).fit((800, 200).into());
        assert_eq!(
            wide,
            Some(Rectangle::new((10.0, 45.0).into(), (200.0, 50.0).into()))
        );
        let tall = placement(0.0, 0.0, 200.0, 100.0).fit((100, 200).into());
        assert_eq!(
            tall,
            Some(Rectangle::new((75.0, 0.0).into(), (50.0, 100.0).into()))
        );
        let small = placement(0.0, 0.0, 200.0, 100.0).fit((40, 20).into());
        assert_eq!(
            small,
            Some(Rectangle::new((80.0, 40.0).into(), (40.0, 20.0).into()))
        );
        assert_eq!(placement(0.0, 0.0, 0.0, 100.0).fit((40, 20).into()), None);
        assert_eq!(placement(0.0, 0.0, 9.0, 9.0).fit((0, 0).into()), None);
    }

    #[test]
    fn regions_become_rectangles_that_do_not_overlap() {
        let rect = |x, y, w, h| Rectangle::<i32, Logical>::new((x, y).into(), (w, h).into());
        let region = RegionAttributes {
            rects: vec![
                (RectangleKind::Add, rect(0, 0, 100, 100)),
                (RectangleKind::Add, rect(50, 0, 100, 100)),
                (RectangleKind::Subtract, rect(10, 10, 20, 20)),
            ],
        };
        let rects = rectangles(&region);
        let area: i32 = rects.iter().map(|r| r.size.w * r.size.h).sum();
        assert_eq!(area, 150 * 100 - 20 * 20);
        for (i, a) in rects.iter().enumerate() {
            assert!(rects[i + 1..].iter().all(|b| !a.overlaps(*b)));
        }
        assert!(rectangles(&RegionAttributes::default()).is_empty());
    }
}
