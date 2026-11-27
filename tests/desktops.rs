// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 1 M3: virtual desktops and `ext-workspace-v1`.

mod common;

use std::time::Duration;

use common::*;
use reika_comp::{
    Options,
    reika_config::{Layers, write_atomic},
    shell::ReikaWindow,
};
use smithay::backend::input::KeyState;
use wayland_protocols::xdg::shell::client::xdg_toplevel::State;

const BLUE: u32 = 0xff33_6699;
const WAIT: Duration = Duration::from_secs(5);

const KEY_LEFTCTRL: u32 = 29 + 8;
const KEY_LEFTSHIFT: u32 = 42 + 8;
const KEY_LEFT: u32 = 105 + 8;
const KEY_RIGHT: u32 = 106 + 8;
const KEY_F2: u32 = 60 + 8;
const KEY_LEFTMETA: u32 = 125 + 8;

fn mapped(f: &mut Fixture, c: &mut TestClient) -> TestWindow {
    let w = c.toplevel(true);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    w
}

/// Presses `keys` in order, then releases them in reverse.
fn keys(f: &mut Fixture, keys: &[u32]) {
    for &k in keys {
        f.key(k, KeyState::Pressed);
    }
    for &k in keys.iter().rev() {
        f.key(k, KeyState::Released);
    }
}

fn shown(f: &Fixture) -> Vec<ReikaWindow> {
    f.state.space.elements().cloned().collect()
}

#[test]
fn switching_hides_windows_and_brings_them_back_as_they_were() {
    let mut f = Fixture::new(&["1920x1080"]);
    assert_eq!(f.state.desks.len(), 4, "four by default");
    let mut c = f.client();
    let a = mapped(&mut f, &mut c);
    let b = mapped(&mut f, &mut c);
    let (wa, wb) = (f.window(&a), f.window(&b));
    let (la, lb) = (f.frame_location(&a), f.frame_location(&b));
    assert_eq!(shown(&f), [wa.clone(), wb.clone()], "b on top");

    keys(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_RIGHT]);
    f.roundtrip(&mut c);
    assert_eq!(f.state.current_desk, 1);
    assert!(shown(&f).is_empty());
    assert!(f.state.focused_window().is_none());
    // Lesson: windows that are not shown are still told they lost activation.
    assert!(
        !c.last_configure(&b).has(State::Activated),
        "b deactivated with a configure"
    );

    let other = mapped(&mut f, &mut c);
    assert_eq!(shown(&f), [f.window(&other)]);

    // Back to desktop 1: a and b as they were.
    keys(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_LEFT]);
    f.roundtrip(&mut c);
    assert_eq!(f.state.current_desk, 0);
    assert_eq!(shown(&f), [wa.clone(), wb.clone()], "stacking kept");
    assert_eq!(
        (f.frame_location(&a), f.frame_location(&b)),
        (la, lb),
        "positions kept"
    );
    assert_eq!(
        f.state.focused_window(),
        Some(wb.clone()),
        "the most recent window here"
    );
    assert!(c.last_configure(&b).has(State::Activated));
    assert!(
        !c.last_configure(&other).has(State::Activated),
        "the window left on desktop 2 is deactivated with a configure"
    );

    // No wrapping at the ends.
    keys(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_LEFT]);
    assert_eq!(f.state.current_desk, 0);
}

#[test]
fn activating_a_window_on_another_desktop_goes_there() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let a = mapped(&mut f, &mut c);
    keys(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_RIGHT]);
    mapped(&mut f, &mut c);

    // Alt+Tab lists every desktop's windows; releasing Alt goes to a's.
    keys(&mut f, &[KEY_LEFTALT, KEY_TAB]);
    assert_eq!(f.state.current_desk, 0);
    assert_eq!(f.state.focused_window(), Some(f.window(&a)));
}

#[test]
fn windows_move_between_desktops() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let a = mapped(&mut f, &mut c);
    let b = mapped(&mut f, &mut c);
    let lb = f.frame_location(&b);

    // Ctrl+Shift+F2: b to desktop 2; this desktop stays, a gets the keyboard.
    keys(&mut f, &[KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_F2]);
    assert_eq!(f.state.current_desk, 0);
    assert_eq!(shown(&f), [f.window(&a)]);
    assert_eq!(f.state.focused_window(), Some(f.window(&a)));
    keys(&mut f, &[KEY_LEFTCTRL, KEY_F2]);
    assert_eq!(f.state.current_desk, 1);
    assert_eq!(shown(&f), [f.window(&b)]);
    assert_eq!(f.frame_location(&b), lb);

    // Ctrl+Meta+Shift+Right: b goes to desktop 3, and so does the view.
    keys(&mut f, &[KEY_LEFTCTRL, KEY_LEFTMETA, KEY_LEFTSHIFT, KEY_RIGHT]);
    assert_eq!(f.state.current_desk, 2);
    assert_eq!(shown(&f), [f.window(&b)]);
    assert_eq!(f.state.focused_window(), Some(f.window(&b)));
}

#[test]
fn closing_a_window_on_another_desktop_forgets_it() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let a = mapped(&mut f, &mut c);
    keys(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_RIGHT]);
    if let Some(d) = &a.decoration {
        d.destroy();
    }
    a.toplevel.destroy();
    a.xdg_surface.destroy();
    a.surface.destroy();
    f.roundtrip(&mut c);
    assert!(f.state.desks[0].hidden.is_empty());
    keys(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_LEFT]);
    assert!(shown(&f).is_empty());
}

#[test]
fn desktops_come_from_the_settings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("comp/config.toml");
    write_atomic(&path, "[desktops]\nnames = [\"Ops\", \"Net\", \"Media\"]\n").unwrap();
    let mut f = Fixture::with_options(
        &["1920x1080"],
        Options {
            config: Some(Layers {
                paths: vec![path.clone()],
            }),
            ..Default::default()
        },
    );
    assert_eq!(f.state.desks.len(), 4, "the count, or as many as named");
    assert_eq!(f.state.desk_name(1), "Net");
    assert_eq!(f.state.desk_name(3), "4");

    // Fewer desktops on save: windows of the removed ones go to the last one left.
    let mut c = f.client();
    keys(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_RIGHT]);
    keys(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_RIGHT]);
    let w = mapped(&mut f, &mut c);
    write_atomic(&path, "[desktops]\ncount = 2\nnames = [\"Ops\"]\n").unwrap();
    assert!(f.pump_until(WAIT, |s| s.desks.len() == 2));
    assert_eq!(f.state.current_desk, 1);
    assert_eq!(shown(&f), [f.window(&w)]);
    assert_eq!(f.state.desk_name(1), "2");
}

#[test]
fn pagers_see_desktops_through_ext_workspace() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let manager = c.workspace_manager();
    f.roundtrip(&mut c);
    let list = c.state.workspace_list();
    assert_eq!(list.len(), 4);
    assert_eq!(
        list.iter().map(|w| w.name.as_str()).collect::<Vec<_>>(),
        ["1", "2", "3", "4"]
    );
    assert!(list[0].active && !list[1].active);
    assert_eq!(c.state.workspace_outputs.len(), 1, "the group is on the output");
    assert!(c.state.workspace_done > 0);

    // A switch by key reaches the pager.
    let done = c.state.workspace_done;
    keys(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_RIGHT]);
    f.roundtrip(&mut c);
    let list = c.state.workspace_list();
    assert!(!list[0].active && list[1].active);
    assert!(c.state.workspace_done > done);

    // The pager switches desktops; nothing happens before the commit.
    list[2].handle.activate();
    f.roundtrip(&mut c);
    assert_eq!(f.state.current_desk, 1);
    manager.commit();
    f.roundtrip(&mut c);
    assert_eq!(f.state.current_desk, 2);
    assert!(c.state.workspace_list()[2].active);
}

#[test]
fn pagers_add_and_remove_desktops() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    let manager = c.workspace_manager();
    f.roundtrip(&mut c);

    let group = c.state.workspace_group.clone().expect("group");

    // Up to six.
    for name in ["Extra", "More", "Too many"] {
        group.create_workspace(name.into());
    }
    manager.commit();
    f.roundtrip(&mut c);
    assert_eq!(f.state.desks.len(), 6);
    let list = c.state.workspace_list();
    assert_eq!(list.len(), 6);
    assert_eq!(list[4].name, "Extra");
    assert_eq!(list[5].name, "More");

    let _ = mapped(&mut f, &mut c); // on desktop 1

    // Removing a desktop with a window on it is refused; an empty one goes.
    let list = c.state.workspace_list();
    list[0].handle.remove();
    list[3].handle.remove();
    manager.commit();
    f.roundtrip(&mut c);
    assert_eq!(f.state.desks.len(), 5);
    let list = c.state.workspace_list();
    assert_eq!(list.len(), 5);
    assert_eq!(list[0].name, "1");
    assert_eq!(list[3].name, "Extra", "renumbered after the removed one");
    assert_eq!(list[3].coordinates, [3]);
}

/// Lesson: Waybar binds outputs after the workspace manager and showed no
/// desktops until it was told about the output.
#[test]
fn outputs_bound_later_join_the_group() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    c.workspace_manager();
    f.roundtrip(&mut c);
    assert_eq!(c.state.workspace_outputs.len(), 1);
    c.bind_output_again();
    f.roundtrip(&mut c);
    f.roundtrip(&mut c);
    assert_eq!(
        c.state.workspace_outputs.len(),
        2,
        "the new wl_output entered the group"
    );
}
