// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Dialogs: windows with a parent (`xdg_toplevel.set_parent`, also of
//! another program through `xdg-foreign`, or X11's `WM_TRANSIENT_FOR`).
//!
//! A dialog opens on its parent, stays above it, and is minimized,
//! restored, and moved to other desktops with it. Programs can change a
//! parent at any time, and X11 ones can name any window. So:
//! - a parent that is gone, not mapped, or in a loop is none;
//! - a new parent only changes the stacking. It never moves a window, as
//!   that could show a hidden one;
//! - only the user's activation restores a dialog's parents.

use super::ReikaWindow;
use crate::state::Reika;

impl Reika {
    /// The parent that a window's program names, if it is mapped (also
    /// hidden). It may be in a loop.
    fn named_parent(&self, window: &ReikaWindow, all: &[ReikaWindow]) -> Option<ReikaWindow> {
        if window.is_override_redirect() {
            return None;
        }
        let parent = if let Some(toplevel) = window.xdg() {
            let surface = toplevel.parent()?;
            all.iter().find(|w| w.has_surface(&surface))
        } else {
            let id = window.x11()?.is_transient_for()?;
            all.iter().find(|w| w.x11().is_some_and(|x| x.window_id() == id))
        };
        parent.filter(|p| !p.is_override_redirect()).cloned()
    }

    /// A window's parent, that one's parent, and so on. None of them if
    /// they lead into a loop.
    pub fn ancestors(&self, window: &ReikaWindow) -> Vec<ReikaWindow> {
        self.ancestors_in(window, &self.all_windows())
    }

    fn ancestors_in(&self, window: &ReikaWindow, all: &[ReikaWindow]) -> Vec<ReikaWindow> {
        let mut found: Vec<ReikaWindow> = Vec::new();
        while let Some(parent) = self.named_parent(found.last().unwrap_or(window), all) {
            if parent == *window || found.contains(&parent) {
                return Vec::new();
            }
            found.push(parent);
        }
        found
    }

    pub fn parent_of(&self, window: &ReikaWindow) -> Option<ReikaWindow> {
        self.ancestors(window).into_iter().next()
    }

    /// Every dialog of a window, and theirs, as `all_windows` has them:
    /// those that are shown are in their stacking order.
    pub fn dialogs_of(&self, window: &ReikaWindow) -> Vec<ReikaWindow> {
        let all = self.all_windows();
        all.iter()
            .filter(|w| self.ancestors_in(w, &all).contains(window))
            .cloned()
            .collect()
    }

    /// A window with its parents and every dialog of those.
    pub fn family(&self, window: &ReikaWindow) -> Vec<ReikaWindow> {
        let root = self.ancestors(window).pop().unwrap_or_else(|| window.clone());
        let mut family = self.dialogs_of(&root);
        family.insert(0, root);
        family
    }

    /// Runs after every round: puts each dialog that is below its parent
    /// right above it. Menus and other windows above that stay there.
    pub fn refresh_dialogs(&mut self) {
        let all = self.all_windows();
        let shown: Vec<ReikaWindow> = self.space.elements().cloned().collect();
        let parents: Vec<Option<ReikaWindow>> = shown
            .iter()
            .map(|w| self.ancestors_in(w, &all).into_iter().next())
            .map(|parent| parent.filter(|p| shown.contains(p)))
            .collect();
        let mut order: Vec<ReikaWindow> = Vec::with_capacity(shown.len());
        for (i, parent) in parents.iter().enumerate() {
            if parent.as_ref().is_none_or(|p| order.contains(p)) {
                push_with_skipped(i, i, &shown, &parents, &mut order);
            }
        }
        if order.len() == shown.len() && order != shown {
            for window in &order {
                self.space.raise_element(window, false);
            }
            self.needs_redraw = true;
        }
    }
}

/// Adds a window, and then its dialogs, and theirs, that were skipped
/// before `end`.
fn push_with_skipped(
    window: usize,
    end: usize,
    shown: &[ReikaWindow],
    parents: &[Option<ReikaWindow>],
    order: &mut Vec<ReikaWindow>,
) {
    order.push(shown[window].clone());
    for dialog in 0..end {
        if parents[dialog].as_ref() == Some(&shown[window]) {
            push_with_skipped(dialog, end, shown, parents, order);
        }
    }
}
