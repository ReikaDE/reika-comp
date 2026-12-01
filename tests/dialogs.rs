// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Dialogs: windows with a parent, also of another program. (X11 dialogs:
//! `x11.rs`; questions while logging out: `session.rs`.)

mod common;

use common::*;
use reika_comp::{Options, reika_config::Layers, shell::ReikaWindow};
use smithay::utils::{Logical, Point};
use wayland_protocols::xdg::shell::client::xdg_toplevel::State::Activated;

const BLUE: u32 = 0xff33_6699;

/// A window that is not mapped yet. Windows are found by title: those of
/// two clients can have the same protocol ID.
fn create(f: &mut Fixture, c: &mut TestClient, title: &str) -> TestWindow {
    let w = c.toplevel(true);
    w.toplevel.set_title(title.into());
    f.roundtrip(c);
    w
}

fn map(f: &mut Fixture, c: &mut TestClient, w: &TestWindow, size: (i32, i32)) {
    for _ in 0..2 {
        c.ack_and_draw(w, Some(size), BLUE);
        f.roundtrip(c);
    }
}

fn open(f: &mut Fixture, c: &mut TestClient, title: &str) -> TestWindow {
    let w = create(f, c, title);
    map(f, c, &w, (600, 400));
    w
}

fn dialog(f: &mut Fixture, c: &mut TestClient, title: &str, parent: &TestWindow) -> TestWindow {
    let w = create(f, c, title);
    w.toplevel.set_parent(Some(&parent.toplevel));
    map(f, c, &w, (200, 100));
    w
}

fn destroy(f: &mut Fixture, c: &mut TestClient, w: &TestWindow) {
    w.decoration.as_ref().expect("a decoration").destroy();
    w.toplevel.destroy();
    w.xdg_surface.destroy();
    w.surface.destroy();
    f.roundtrip(c);
}

fn find(f: &Fixture, title: &str) -> ReikaWindow {
    let all = f.state.all_windows();
    all.into_iter().find(|w| w.title() == title).expect("a window")
}

fn order(f: &Fixture) -> Vec<String> {
    f.windows().iter().map(|w| w.title()).collect()
}

fn focused(f: &Fixture) -> String {
    f.state.focused_window().map(|w| w.title()).unwrap_or_default()
}

fn center(f: &Fixture, title: &str) -> Point<i32, Logical> {
    let window = find(f, title);
    let size = window.coming_size();
    f.state.window_location(&window).expect("a place") + Point::from((size.w / 2, size.h / 2))
}

#[test]
fn a_dialog_opens_on_its_parent_and_goes_back_to_it() {
    let mut f = Fixture::new(&["1280x800", "1280x800"]);
    let mut c = f.client();
    let main = open(&mut f, &mut c, "main");
    open(&mut f, &mut c, "other");
    // On the second output, while the pointer is on the first.
    f.state.place(&find(&f, "main"), (1500, 200).into());
    f.move_pointer(10.0, 10.0);
    let file = dialog(&mut f, &mut c, "file", &main);
    assert_eq!(center(&f, "file"), center(&f, "main"));
    assert_eq!(focused(&f), "file");
    assert_eq!(order(&f).last().unwrap(), "file");

    // "other" was used more recently than "main".
    f.state.activate(&find(&f, "other"));
    f.state.activate(&find(&f, "file"));
    destroy(&mut f, &mut c, &file);
    assert_eq!(focused(&f), "main");
}

#[test]
fn a_dialog_stays_on_its_output_and_title_bar_in_reach() {
    let mut f = Fixture::new(&["1280x800", "1280x800"]);
    let mut c = f.client();
    let main = open(&mut f, &mut c, "main");
    // Its center is at the edge of the second output.
    f.state.place(&find(&f, "main"), (1285 - 300, 760).into());
    let _file = dialog(&mut f, &mut c, "file", &main);
    let output = f.state.window_output(&find(&f, "main")).unwrap();
    let area = f.state.work_area(&output);
    let at = f.state.window_location(&find(&f, "file")).unwrap();
    assert!(area.contains(at), "{at:?} in {area:?}");
    assert!(area.contains(center(&f, "file")));
}

#[test]
fn a_dialog_stays_above_its_parent() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    let main = open(&mut f, &mut c, "main");
    let file = dialog(&mut f, &mut c, "file", &main);
    let _name = dialog(&mut f, &mut c, "name", &file);
    let _find = dialog(&mut f, &mut c, "find", &main);
    open(&mut f, &mut c, "other");
    assert_eq!(order(&f), ["main", "file", "name", "find", "other"]);

    // All of it comes up, and the one that was chosen is on top.
    f.state.activate(&find(&f, "file"));
    assert_eq!(order(&f), ["other", "main", "find", "file", "name"]);
    f.state.activate(&find(&f, "other"));
    f.state.raise(&find(&f, "main"));
    assert_eq!(order(&f), ["other", "main", "find", "file", "name"]);
    assert_eq!(focused(&f), "other", "raising leaves the focus");

    // Placing a window puts it on top; not above its dialogs.
    f.state.place(&find(&f, "main"), (10, 10).into());
    f.state.after_round();
    assert_eq!(order(&f), ["other", "main", "find", "file", "name"]);
}

#[test]
fn a_dialog_is_minimized_and_restored_with_its_parent() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    let main = open(&mut f, &mut c, "main");
    let file = dialog(&mut f, &mut c, "file", &main);
    let _name = dialog(&mut f, &mut c, "name", &file);
    let _find = dialog(&mut f, &mut c, "find", &main);
    open(&mut f, &mut c, "other");
    let at = f.state.window_location(&find(&f, "name"));
    // By itself, only with its own dialogs; and not back with "main".
    f.state.minimize(&find(&f, "find"));
    assert_eq!(order(&f), ["main", "file", "name", "other"]);
    f.state.minimize(&find(&f, "main"));
    assert_eq!(order(&f), ["other"]);
    assert_eq!(focused(&f), "other");
    f.assert_listed_once();

    f.state.activate(&find(&f, "main"));
    assert_eq!(order(&f), ["other", "main", "file", "name"]);
    assert_eq!(f.state.window_location(&find(&f, "name")), at);
    assert!(f.state.minimized.contains(&find(&f, "find")));

    // One whose own parent stays minimized does, too.
    f.state.minimize(&find(&f, "file"));
    f.state.minimize(&find(&f, "main"));
    f.state.activate(&find(&f, "main"));
    assert_eq!(order(&f), ["other", "main"]);

    // A dialog brings its parents.
    f.state.minimize(&find(&f, "main"));
    f.state.activate(&find(&f, "name"));
    assert_eq!(order(&f), ["other", "main", "file", "name"]);
    assert_eq!(focused(&f), "name");
    f.assert_listed_once();
}

#[test]
fn a_dialog_moves_to_other_desktops_with_its_parent() {
    for chosen in ["main", "file"] {
        let mut f = Fixture::new(&["1280x800"]);
        let mut c = f.client();
        let main = open(&mut f, &mut c, "main");
        let _file = dialog(&mut f, &mut c, "file", &main);
        let _find = dialog(&mut f, &mut c, "find", &main);
        open(&mut f, &mut c, "other");
        f.state.minimize(&find(&f, "find"));
        f.state.move_to_desktop(&find(&f, chosen), 1);
        assert_eq!(order(&f), ["other"], "{chosen}");
        assert_eq!(focused(&f), "other");
        for title in ["main", "file", "find"] {
            assert_eq!(f.state.window_desk(&find(&f, title)), 1, "{chosen}: {title}");
        }
        assert!(f.state.minimized.contains(&find(&f, "find")));
        f.assert_listed_once();
        f.state.switch_desktop(1);
        assert_eq!(order(&f), ["main", "file"], "{chosen}");
    }
}

#[test]
fn a_dialog_of_a_hidden_window_is_hidden_too() {
    for how in Hidden::ALL {
        let mut f = Fixture::new(&["1280x800"]);
        let mut c = f.client();
        let main = open(&mut f, &mut c, "main");
        open(&mut f, &mut c, "other");
        f.hide(&find(&f, "main"), how);
        let _file = dialog(&mut f, &mut c, "file", &main);
        f.assert_hidden(&find(&f, "file"), how);
        assert_eq!(focused(&f), "other", "{how:?}");
        assert_eq!(find(&f, "file").data().urgent, how != Hidden::Elsewhere);

        // Showing either shows both.
        let shown = find(&f, if how == Hidden::Both { "file" } else { "main" });
        f.show(&shown);
        assert_eq!(order(&f).iter().filter(|t| *t != "other").count(), 2, "{how:?}");
        assert_eq!(order(&f).last().unwrap(), "file", "{how:?}");
        assert_eq!(center(&f, "file"), center(&f, "main"), "{how:?}");
    }
}

/// With nothing else open, the dialog must not have the focus either.
#[test]
fn a_hidden_dialog_is_never_focused() {
    for how in Hidden::ALL {
        let mut f = Fixture::new(&["1280x800"]);
        let mut c = f.client();
        let main = open(&mut f, &mut c, "main");
        f.hide(&find(&f, "main"), how);
        let file = dialog(&mut f, &mut c, "file", &main);
        assert_eq!(f.state.keyboard_focus(), None, "{how:?}");
        assert!(!c.last_configure(&file).has(Activated), "{how:?}");
    }
}

/// A program can name a parent at any time. That must not show a window.
#[test]
fn a_new_parent_only_changes_the_stacking() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    let a = open(&mut f, &mut c, "a");
    let b = open(&mut f, &mut c, "b");
    open(&mut f, &mut c, "c");
    let at = f.frame_location(&a);
    a.toplevel.set_parent(Some(&b.toplevel));
    f.roundtrip(&mut c);
    f.state.after_round();
    assert_eq!(order(&f), ["b", "a", "c"], "right above it, and not on top");
    assert_eq!(f.frame_location(&a), at);
    assert_eq!(focused(&f), "c");
    a.toplevel.set_parent(None);
    f.roundtrip(&mut c);

    for how in Hidden::ALL {
        f.hide(&find(&f, "a"), how);
        a.toplevel.set_parent(Some(&b.toplevel));
        f.roundtrip(&mut c);
        f.state.after_round();
        f.assert_hidden(&find(&f, "a"), how);
        a.toplevel.set_parent(None);
        f.roundtrip(&mut c);
        let a = find(&f, "a");
        f.show(&a);
        f.state.move_to_desktop(&a, 0);
        f.state.switch_desktop(0);
    }
}

#[test]
fn a_parent_that_is_gone_or_not_mapped_changes_nothing() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    let main = open(&mut f, &mut c, "main");
    f.state.place(&find(&f, "main"), (0, 0).into());
    let pending = create(&mut f, &mut c, "pending");
    let _one = dialog(&mut f, &mut c, "one", &pending);
    assert_eq!(f.state.parent_of(&find(&f, "one")), None);
    assert_ne!(center(&f, "one"), center(&f, "main"));
    assert_eq!(focused(&f), "one");

    let _two = dialog(&mut f, &mut c, "two", &main);
    destroy(&mut f, &mut c, &main);
    f.state.after_round();
    assert_eq!(f.state.parent_of(&find(&f, "two")), None);
    f.state.minimize(&find(&f, "two"));
    f.state.activate(&find(&f, "two"));
    assert_eq!(focused(&f), "two");
}

#[test]
fn another_programs_window_needs_its_handle() {
    let mut f = Fixture::new(&["1280x800"]);
    let (mut app, mut portal) = (f.client(), f.client());
    let main = open(&mut f, &mut app, "main");
    f.state.place(&find(&f, "main"), (0, 0).into());
    let exported = app.export(&main);
    f.roundtrip(&mut app);
    let handle = app.state.foreign_handles.pop().expect("a handle");

    // A wrong one ends at once, and changes nothing.
    let wrong = portal.import(&handle.replace(|_: char| true, "x"));
    let guess = create(&mut f, &mut portal, "guess");
    wrong.set_parent_of(&guess.surface);
    f.roundtrip(&mut portal);
    assert_eq!(portal.state.foreign_ended, 1);
    map(&mut f, &mut portal, &guess, (200, 100));
    assert_eq!(f.state.parent_of(&find(&f, "guess")), None);
    assert_ne!(center(&f, "guess"), center(&f, "main"));

    let imported = portal.import(&handle);
    let file = create(&mut f, &mut portal, "file");
    imported.set_parent_of(&file.surface);
    f.roundtrip(&mut portal);
    map(&mut f, &mut portal, &file, (200, 100));
    assert_eq!(f.state.parent_of(&find(&f, "file")), Some(find(&f, "main")));
    assert_eq!(center(&f, "file"), center(&f, "main"));
    f.state.minimize(&find(&f, "main"));
    assert!(f.state.minimized.contains(&find(&f, "file")));
    f.state.activate(&find(&f, "main"));

    // Taken back by its program.
    exported.destroy();
    f.roundtrip(&mut app);
    f.roundtrip(&mut portal);
    assert_eq!(f.state.parent_of(&find(&f, "file")), None);
}

#[test]
fn nothing_of_a_dialog_shows_while_locked() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    let main = open(&mut f, &mut c, "main");
    open(&mut f, &mut c, "other");
    let (mut locker, lock, surfaces) = f.lock(0xff00_0000);
    let file = dialog(&mut f, &mut c, "file", &main);
    let on_lock = |f: &Fixture| {
        f.state
            .keyboard_on(&f.state.lock_focus().expect("a lock surface"))
    };
    assert!(on_lock(&f));
    assert!(!c.last_configure(&file).has(Activated));
    f.state.activate(&find(&f, "file"));
    f.state.minimize(&find(&f, "main"));
    f.state.activate(&find(&f, "main"));
    assert!(on_lock(&f));
    assert!(f.state.minimized.contains(&find(&f, "file")));
    lock.unlock_and_destroy();
    f.roundtrip(&mut locker);
    drop(surfaces);
    assert_eq!(focused(&f), "other");
}

#[test]
fn a_window_rule_only_moves_the_dialog() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        "[[rules]]\ntitle = \"file\"\ndesktop = 2\n",
    )
    .unwrap();
    let layers = Layers {
        paths: vec![dir.path().join("config.toml")],
    };
    let options = Options {
        theme: Some("night".into()),
        config: Some(layers),
        ..Default::default()
    };
    let mut f = Fixture::with_options(&["1280x800"], options);
    let mut c = f.client();
    let main = open(&mut f, &mut c, "main");
    let _file = dialog(&mut f, &mut c, "file", &main);
    assert_eq!(f.state.window_desk(&find(&f, "file")), 1);
    assert_eq!(f.state.window_desk(&find(&f, "main")), 0);
    assert_eq!(focused(&f), "main");
}

/// GTK's file picker does not follow the bounds, and is 1203 x 972.
#[test]
fn a_window_that_is_too_large_is_asked_to_fit() {
    for with_parent in [false, true] {
        // On the larger output, with the pointer on the smaller one.
        let mut f = Fixture::new(&["1280x800", "1920x1080"]);
        let mut c = f.client();
        let main = open(&mut f, &mut c, "main");
        if with_parent {
            f.state.place(&find(&f, "main"), (1500, 200).into());
        }
        let picker = create(&mut f, &mut c, "picker");
        if with_parent {
            picker.toplevel.set_parent(Some(&main.toplevel));
        }
        f.roundtrip(&mut c);
        c.ack_and_draw(&picker, Some((1203, 972)), BLUE);
        f.roundtrip(&mut c);
        let asked = c.last_configure(&picker).size;
        if with_parent {
            assert_eq!(asked, (0, 0), "it fits there");
            continue;
        }
        let title = f.state.theme.titlebar_height;
        assert_eq!(asked, (1203, 800 - 2 - title));
        map(&mut f, &mut c, &picker, (1203, 972));
        let window = find(&f, "picker");
        let at = f.state.window_location(&window).unwrap();
        assert!(at.y >= 0 && at.y + window.coming_size().h <= 800, "{at:?}");
    }
}

#[test]
fn a_window_is_not_asked_to_be_smaller_than_it_can_be() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut c = f.client();
    let title = f.state.theme.titlebar_height;
    for (min, asked) in [
        ((0, 900), (1278, 900)),
        ((1400, 0), (1400, 800 - 2 - title)),
        ((1500, 1000), (0, 0)),
    ] {
        let w = create(&mut f, &mut c, "large");
        w.toplevel.set_min_size(min.0, min.1);
        c.ack_and_draw(&w, Some((1500, 1000)), BLUE);
        f.roundtrip(&mut c);
        assert_eq!(c.last_configure(&w).size, asked, "{min:?}");
        destroy(&mut f, &mut c, &w);
    }
    // Maximized ones never get another size first, and keep their own one
    // to go back to.
    let w = create(&mut f, &mut c, "maximized");
    w.toplevel.set_maximized();
    f.roundtrip(&mut c);
    c.ack_and_draw(&w, Some((1500, 400)), BLUE);
    f.roundtrip(&mut c);
    let sizes: Vec<_> = c.events(&w).configures.iter().map(|c| c.size).collect();
    assert_eq!(sizes.last(), Some(&(1278, 800 - 2 - title)));
    assert!(!sizes.contains(&(1278, 400)), "{sizes:?}");
    let restore = find(&f, "maximized").data().restore.expect("its own size");
    assert_eq!(restore.size, (1500, 400).into());
}
