// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The window lists: `ext-foreign-toplevel-list-v1`, and
//! `wlr-foreign-toplevel-management-v1`, which can also control windows.
//! Only clients with the `windows` privilege see them.
//!
//! Both come from one list of every mapped window, on every desktop and
//! minimized ones included, without override-redirect windows (menus).
//! Each round it is compared with what each client was told, and only the
//! differences are sent, followed by `done`. That covers every way a window
//! can change, and clients that bind an output after the manager.

use smithay::{
    output::Output,
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_protocols_wlr::foreign_toplevel::v1::server::{
            zwlr_foreign_toplevel_handle_v1::{self as wlr_handle, ZwlrForeignToplevelHandleV1},
            zwlr_foreign_toplevel_manager_v1::{self as wlr_manager, ZwlrForeignToplevelManagerV1},
        },
        wayland_server::{
            Client, DataInit, DisplayHandle, New, Resource, backend::ClientId, protocol::wl_output::WlOutput,
        },
    },
    utils::{IsAlive, Logical, Rectangle, Size},
    wayland::{
        Dispatch2, GlobalDispatch2,
        foreign_toplevel_list::{
            ForeignToplevelHandle, ForeignToplevelListHandler, ForeignToplevelListState,
        },
    },
};

use reika_protocols::server::shell::reika_shell_window_v1::ReikaShellWindowV1;

use crate::{
    privilege::{self, Group},
    shell::ReikaWindow,
    state::Reika,
};

const VERSION: u32 = 3;

#[derive(Debug)]
pub struct WindowListState {
    ext: ForeignToplevelListState,
    /// Every listed window, oldest first.
    listed: Vec<Listed>,
    next_id: u64,
    managers: Vec<Manager>,
}

/// A window in both lists, from when it maps until it goes away.
#[derive(Debug)]
struct Listed {
    /// Never used again for another window.
    id: u64,
    window: ReikaWindow,
    ext: ForeignToplevelHandle,
}

/// A client's `zwlr_foreign_toplevel_manager_v1`.
#[derive(Debug)]
struct Manager {
    manager: ZwlrForeignToplevelManagerV1,
    client: Client,
    /// It wants no new windows. The ones it has are still kept up to date.
    stopped: bool,
    windows: Vec<Sent>,
}

/// What a client was told about a window. It stays while the window does,
/// even when the client destroys the handle, so it is not announced again.
#[derive(Debug)]
struct Sent {
    id: u64,
    handle: ZwlrForeignToplevelHandleV1,
    title: String,
    app_id: String,
    state: Vec<wlr_handle::State>,
    outputs: Vec<WlOutput>,
    parent: Option<u64>,
    /// The shell's `reika_shell_window_v1` objects for this handle.
    extras: Vec<Extras>,
}

/// What a `reika_shell_window_v1` was told; `None` until it is.
#[derive(Debug)]
struct Extras {
    resource: ReikaShellWindowV1,
    attention: Option<bool>,
    desktop: Option<u32>,
    icon: Option<String>,
    /// It never changes.
    identifier: bool,
    place: Option<Place>,
}

/// Where a window's frame is on its output.
#[derive(Debug, Clone, PartialEq)]
struct Place {
    output: String,
    frame: Rectangle<i32, Logical>,
    screen: Size<i32, Logical>,
}

/// A window as the lists show it.
struct View {
    id: u64,
    title: String,
    app_id: String,
    state: Vec<wlr_handle::State>,
    output: Option<Output>,
    parent: Option<u64>,
    attention: bool,
    /// From 1.
    desktop: u32,
    /// The icon theme name from `xdg-toplevel-icon`, or empty.
    icon: String,
    /// The one of the ext list.
    identifier: String,
    /// `None` while minimized, and with no output.
    place: Option<Place>,
    /// Something is dragged: a place that is known can wait, or a window
    /// that is moved would send one each frame.
    dragging: bool,
}

pub struct ManagerGlobal;

pub struct ManagerData;

pub struct HandleData {
    id: u64,
}

impl WindowListState {
    pub fn new(dh: &DisplayHandle) -> WindowListState {
        dh.create_global::<Reika, ZwlrForeignToplevelManagerV1, _>(VERSION, ManagerGlobal);
        WindowListState {
            ext: ForeignToplevelListState::new_with_filter::<Reika>(dh, |client| {
                privilege::has(client, Group::Windows)
            }),
            listed: Vec::new(),
            next_id: 0,
            managers: Vec::new(),
        }
    }
}

impl Reika {
    /// Brings both lists up to date, and sends every client what changed
    /// since it was last told.
    pub fn refresh_window_lists(&mut self) {
        let windows: Vec<ReikaWindow> = self
            .all_windows()
            .into_iter()
            .filter(|w| w.alive() && !w.is_override_redirect())
            .collect();
        let lists = &mut self.window_lists;
        lists.listed.retain(|l| {
            let keep = windows.contains(&l.window);
            if !keep {
                lists.ext.remove_toplevel(&l.ext);
            }
            keep
        });
        for window in windows {
            if !lists.listed.iter().any(|l| l.window == window) {
                let ext = lists.ext.new_toplevel::<Reika>(window.title(), window.app_id());
                let id = lists.next_id;
                lists.next_id += 1;
                lists.listed.push(Listed { id, window, ext });
            }
        }

        let views: Vec<View> = self
            .window_lists
            .listed
            .iter()
            .map(|l| self.window_view(l))
            .collect();
        let lists = &mut self.window_lists;
        for (listed, view) in lists.listed.iter().zip(&views) {
            if listed.ext.title() != view.title || listed.ext.app_id() != view.app_id {
                listed.ext.send_title(&view.title);
                listed.ext.send_app_id(&view.app_id);
                listed.ext.send_done();
            }
        }
        for manager in &mut lists.managers {
            manager.refresh(&self.display_handle, &views);
        }
        // A stopped manager is gone, but its handles may not be.
        lists
            .managers
            .retain(|m| m.manager.is_alive() || m.windows.iter().any(|w| w.handle.is_alive()));
    }

    fn window_view(&self, listed: &Listed) -> View {
        use wlr_handle::State;
        use xdg_toplevel::State as Xdg;
        let window = &listed.window;
        // What the compositor asked for: programs may answer late, and
        // hidden ones perhaps not at all.
        let mut state = Vec::new();
        for (xdg, wlr) in [
            (Xdg::Maximized, State::Maximized),
            (Xdg::Activated, State::Activated),
            (Xdg::Fullscreen, State::Fullscreen),
        ] {
            if window.pending_has(xdg) {
                state.push(wlr);
            }
        }
        if self.minimized.contains(window) {
            state.push(State::Minimized);
        }
        // Not inside the struct below: a borrow of the window's data would
        // last to its end.
        let attention = window.data().urgent;
        View {
            id: listed.id,
            title: window.title(),
            app_id: window.app_id(),
            state,
            // Hidden windows stay on the one where they will show again:
            // taskbars that list each output's windows (Waybar) drop a
            // window that leaves, and it could not be restored.
            output: self.window_output(window),
            parent: self.listed_parent(listed),
            attention,
            desktop: self.window_desk(window) as u32 + 1,
            icon: window.wl_surface().map(|s| icon_name(&s)).unwrap_or_default(),
            identifier: listed.ext.identifier(),
            place: self.window_place(window),
            dragging: self.is_dragging(),
        }
    }

    fn window_place(&self, window: &ReikaWindow) -> Option<Place> {
        if self.minimized.contains(window) {
            return None;
        }
        let output = self.window_output(window)?;
        let screen = self.space.output_geometry(&output)?;
        let loc = self.window_location(window)? - screen.loc;
        Some(Place {
            output: output.name(),
            frame: Rectangle::new(loc, window.coming_size()),
            screen: screen.size,
        })
    }

    /// Whether a button is held or something is dragged.
    fn is_dragging(&self) -> bool {
        self.seat.get_pointer().is_some_and(|p| p.is_grabbed())
            || self.seat.get_touch().is_some_and(|t| t.is_grabbed())
    }

    /// A `reika_shell_window_v1` for a handle: its events go out with the
    /// handle's next `done`, on the next round. A handle that is closed
    /// (or not a window list's) gets nothing.
    pub fn add_window_extras(&mut self, handle: &ZwlrForeignToplevelHandleV1, resource: ReikaShellWindowV1) {
        let managers = &mut self.window_lists.managers;
        let sent = managers
            .iter_mut()
            .flat_map(|m| &mut m.windows)
            .find(|s| s.handle == *handle);
        if let Some(sent) = sent {
            sent.extras.push(Extras {
                resource,
                attention: None,
                desktop: None,
                icon: None,
                identifier: false,
                place: None,
            });
        }
    }

    /// The window a `reika_shell_window_v1` stands for, while it is listed.
    pub fn window_of_extras(&self, resource: &ReikaShellWindowV1) -> Option<ReikaWindow> {
        let managers = &self.window_lists.managers;
        let sent = managers
            .iter()
            .flat_map(|m| &m.windows)
            .find(|s| s.extras.iter().any(|e| e.resource == *resource))?;
        self.listed_window(sent.id)
    }

    /// The window a dialog belongs to.
    fn listed_parent(&self, listed: &Listed) -> Option<u64> {
        let parent = self.parent_of(&listed.window)?;
        let mut listed = self.window_lists.listed.iter();
        listed.find(|l| l.window == parent).map(|l| l.id)
    }

    /// The window of an `ext-foreign-toplevel-list-v1` handle.
    pub fn window_of(&self, handle: &ForeignToplevelHandle) -> Option<ReikaWindow> {
        self.window_named(&handle.identifier())
    }

    /// The window with an identifier (the ext list's).
    pub fn window_named(&self, id: &str) -> Option<ReikaWindow> {
        let mut listed = self.window_lists.listed.iter();
        let id = listed.find(|l| l.ext.identifier() == id)?.id;
        self.listed_window(id)
    }

    /// A window's identifier (the ext list's), once it is listed.
    pub fn identifier_of(&self, window: &ReikaWindow) -> Option<String> {
        let mut listed = self.window_lists.listed.iter();
        listed.find(|l| l.window == *window).map(|l| l.ext.identifier())
    }

    /// A listed window that has not gone away since the last round.
    fn listed_window(&self, id: u64) -> Option<ReikaWindow> {
        let window = &self.window_lists.listed.iter().find(|l| l.id == id)?.window;
        (window.alive() && self.all_windows().contains(window)).then(|| window.clone())
    }

    /// Does what a taskbar asks of a window, as the keys and the frame's
    /// buttons do. Windows that are not shown keep their size and place, so
    /// only activating and restoring (which show them) and closing apply.
    fn window_list_request(&mut self, window: &ReikaWindow, request: wlr_handle::Request) {
        use wlr_handle::Request;
        use xdg_toplevel::State;
        if self.is_locked() {
            return;
        }
        let shown = self.space.elements().any(|w| w == window);
        let maximized = window.pending_has(State::Maximized);
        let fullscreen = window.pending_has(State::Fullscreen);
        let changes = match request {
            Request::SetMaximized => !maximized,
            Request::UnsetMaximized => maximized,
            Request::SetFullscreen { .. } => true,
            Request::UnsetFullscreen => fullscreen,
            _ => false,
        };
        if shown && changes {
            self.forget_home(window);
        }
        match request {
            Request::Activate { .. } => {
                window.data().urgent = false;
                self.drop_switch();
                self.activate(window);
            }
            // Its desktop is shown too, or it would appear on this one.
            Request::UnsetMinimized if self.minimized.contains(window) => self.activate(window),
            Request::SetMinimized if shown => self.minimize(window),
            Request::SetMaximized if shown && !maximized => self.maximize(window),
            Request::UnsetMaximized if shown && maximized && fullscreen => {
                // Still fullscreen, and not maximized after that.
                window.set_pending_state(State::Maximized, false);
                window.send_configure();
            }
            Request::UnsetMaximized if shown && maximized => self.unmaximize(window),
            Request::SetFullscreen { output } if shown => {
                let output = output.as_ref().and_then(|o| self.live_output(o));
                let moves = output.is_some() && output != self.window_output(window);
                if !fullscreen || moves {
                    self.fullscreen(window, output);
                }
            }
            Request::UnsetFullscreen if shown && fullscreen => self.unfullscreen(window),
            Request::Close => self.close(window),
            _ => {}
        }
    }
}

impl Manager {
    fn refresh(&mut self, dh: &DisplayHandle, views: &[View]) {
        self.windows.retain(|sent| {
            let keep = views.iter().any(|v| v.id == sent.id);
            if !keep && sent.handle.is_alive() {
                sent.handle.closed();
            }
            keep
        });

        // Every new window first: one may be the parent of another.
        let mut new = Vec::new();
        if !self.stopped {
            for view in views {
                if self.windows.iter().any(|s| s.id == view.id) {
                    continue;
                }
                let data = HandleData { id: view.id };
                let Ok(handle) = self
                    .client
                    .create_resource::<ZwlrForeignToplevelHandleV1, _, Reika>(
                        dh,
                        self.manager.version(),
                        data,
                    )
                else {
                    // The client is gone.
                    return;
                };
                self.manager.toplevel(&handle);
                new.push(view.id);
                self.windows.push(Sent {
                    id: view.id,
                    handle,
                    title: String::new(),
                    app_id: String::new(),
                    state: Vec::new(),
                    outputs: Vec::new(),
                    parent: None,
                    extras: Vec::new(),
                });
            }
        }

        let handles: Vec<(u64, ZwlrForeignToplevelHandleV1)> =
            self.windows.iter().map(|s| (s.id, s.handle.clone())).collect();
        let handle_of = |id: u64| {
            handles
                .iter()
                .find(|(other, handle)| *other == id && handle.is_alive())
                .map(|(_, handle)| handle)
        };
        for sent in &mut self.windows {
            let Some(view) = views.iter().find(|v| v.id == sent.id) else {
                continue;
            };
            if sent.handle.is_alive() && sent.update(view, &self.client, new.contains(&view.id), handle_of) {
                sent.handle.done();
            }
        }
    }
}

impl Sent {
    /// Sends what changed, or everything; whether there was anything.
    fn update<'a>(
        &mut self,
        view: &View,
        client: &Client,
        new: bool,
        handle_of: impl Fn(u64) -> Option<&'a ZwlrForeignToplevelHandleV1>,
    ) -> bool {
        let mut changed = new;
        if new || self.title != view.title {
            self.handle.title(view.title.clone());
            self.title = view.title.clone();
            changed = true;
        }
        if new || self.app_id != view.app_id {
            self.handle.app_id(view.app_id.clone());
            self.app_id = view.app_id.clone();
            changed = true;
        }
        let version = self.handle.version();
        let state: Vec<wlr_handle::State> = view
            .state
            .iter()
            .copied()
            .filter(|s| *s != wlr_handle::State::Fullscreen || version >= 2)
            .collect();
        if new || self.state != state {
            let array = state.iter().flat_map(|s| (*s as u32).to_ne_bytes()).collect();
            self.handle.state(array);
            self.state = state;
            changed = true;
        }

        let outputs: Vec<WlOutput> = view
            .output
            .iter()
            .flat_map(|o| o.client_outputs(client))
            .collect();
        for output in self.outputs.iter().filter(|o| !outputs.contains(o)) {
            if output.is_alive() {
                self.handle.output_leave(output);
                changed = true;
            }
        }
        for output in outputs.iter().filter(|o| !self.outputs.contains(o)) {
            self.handle.output_enter(output);
            changed = true;
        }
        self.outputs = outputs;

        if self.parent != view.parent {
            if version >= 3 {
                self.handle.parent(view.parent.and_then(handle_of));
                changed = true;
            }
            self.parent = view.parent;
        }

        self.extras.retain(|e| e.resource.is_alive());
        for extras in &mut self.extras {
            if extras.attention != Some(view.attention) {
                extras.resource.attention(view.attention.into());
                extras.attention = Some(view.attention);
                changed = true;
            }
            if extras.desktop != Some(view.desktop) {
                extras.resource.desktop(view.desktop);
                extras.desktop = Some(view.desktop);
                changed = true;
            }
            if extras.icon.as_ref() != Some(&view.icon) {
                extras.resource.icon(view.icon.clone());
                extras.icon = Some(view.icon.clone());
                changed = true;
            }
            if !extras.identifier && extras.resource.version() >= 3 {
                extras.resource.identifier(view.identifier.clone());
                extras.identifier = true;
                changed = true;
            }
            if let Some(place) = &view.place
                && extras.place.as_ref() != Some(place)
                && (extras.place.is_none() || !view.dragging)
                && extras.resource.version() >= 5
            {
                let Rectangle { loc, size } = place.frame;
                let screen = place.screen;
                let output = place.output.clone();
                extras
                    .resource
                    .place(output, loc.x, loc.y, size.w, size.h, screen.w, screen.h);
                extras.place = Some(place.clone());
                changed = true;
            }
        }
        changed
    }
}

impl ForeignToplevelListHandler for Reika {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.window_lists.ext
    }
}

impl GlobalDispatch2<ZwlrForeignToplevelManagerV1, Reika> for ManagerGlobal {
    fn bind(
        &self,
        state: &mut Reika,
        _dh: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        data_init: &mut DataInit<'_, Reika>,
    ) {
        let manager = data_init.init(resource, ManagerData);
        state.window_lists.managers.push(Manager {
            manager,
            client: client.clone(),
            stopped: false,
            windows: Vec::new(),
        });
        state.refresh_window_lists();
    }

    fn can_view(&self, client: &Client) -> bool {
        privilege::has(client, Group::Windows)
    }
}

impl Dispatch2<ZwlrForeignToplevelManagerV1, Reika> for ManagerData {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        resource: &ZwlrForeignToplevelManagerV1,
        request: wlr_manager::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        if let wlr_manager::Request::Stop = request {
            for manager in &mut state.window_lists.managers {
                if &manager.manager == resource {
                    manager.stopped = true;
                }
            }
            // This destroys the manager.
            resource.finished();
        }
    }

    fn destroyed(&self, state: &mut Reika, _client: ClientId, resource: &ZwlrForeignToplevelManagerV1) {
        for manager in &mut state.window_lists.managers {
            if &manager.manager == resource {
                manager.stopped = true;
            }
        }
    }
}

impl Dispatch2<ZwlrForeignToplevelHandleV1, Reika> for HandleData {
    fn request(
        &self,
        state: &mut Reika,
        _client: &Client,
        resource: &ZwlrForeignToplevelHandleV1,
        request: wlr_handle::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Reika>,
    ) {
        let Some(window) = state.listed_window(self.id) else {
            return;
        };
        if let wlr_handle::Request::SetRectangle {
            surface,
            x,
            y,
            width,
            height,
        } = request
        {
            if width < 0 || height < 0 {
                resource.post_error(
                    wlr_handle::Error::InvalidRectangle,
                    "the width and height must not be negative",
                );
                return;
            }
            let rect = Rectangle::new((x, y).into(), (width, height).into());
            window.data().taskbar_rect = (!rect.is_empty()).then(|| (surface.downgrade(), rect));
            return;
        }
        if !matches!(request, wlr_handle::Request::Destroy) {
            tracing::debug!(?request, title = window.title(), "window list");
            state.window_list_request(&window, request);
        }
    }
}

/// The icon theme name a program gave its window (`xdg-toplevel-icon`), or
/// empty. Icons given only as pixels are not passed on yet.
fn icon_name(surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface) -> String {
    use smithay::wayland::{compositor::with_states, xdg_toplevel_icon::ToplevelIconCachedState};
    with_states(surface, |states| {
        let mut cached = states.cached_state.get::<ToplevelIconCachedState>();
        cached.current().icon_name().unwrap_or_default().to_string()
    })
}
