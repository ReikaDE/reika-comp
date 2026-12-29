// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The clipboard's history: programs of the `clipboard` group read and set
//! the clipboard without the keyboard. (With X11 programs: `x11.rs`.)

mod common;

use std::time::Duration;

use common::{
    clipboard::{Device, Kind, Pipe, TEXT},
    *,
};
use reika_comp::privilege::{Group, Trust};

const WAIT: Duration = Duration::from_secs(5);

/// A program with a window that has the keyboard.
fn program(f: &mut Fixture) -> (TestClient, Device) {
    let mut c = f.client();
    let device = c.selection_device(Kind::Clipboard);
    let w = c.toplevel(true);
    f.roundtrip(&mut c);
    for _ in 0..2 {
        c.ack_and_draw(&w, Some((300, 200)), 0xffff_0000);
        f.roundtrip(&mut c);
    }
    assert!(c.state.keyboard_focus.is_some());
    (c, device)
}

fn history(f: &mut Fixture) -> TestClient {
    f.client_with(Trust::Direct(vec![Group::Clipboard]))
}

/// The end of a paste, with the program that sends it running.
fn finish(f: &mut Fixture, from: &mut TestClient, mut pipe: Pipe) -> String {
    let start = std::time::Instant::now();
    while !pipe.done && start.elapsed() < WAIT {
        f.roundtrip(from);
        pipe.read();
    }
    assert!(pipe.done);
    String::from_utf8(pipe.data).unwrap()
}

#[test]
fn only_the_clipboard_privilege_shows_the_global() {
    let mut f = Fixture::new(&["1280x800"]);
    let others = Group::ALL
        .into_iter()
        .filter(|g| *g != Group::Clipboard)
        .collect();
    for (trust, expected) in [
        (Trust::Direct(vec![Group::Clipboard]), true),
        (Trust::Direct(others), false),
        (Trust::default(), false),
    ] {
        let c = f.client_with(trust.clone());
        let sees = |name: &str| c.state.globals.iter().any(|g| g.1 == name);
        assert_eq!(sees("ext_data_control_manager_v1"), expected, "{trust:?}");
        assert!(!sees("zwlr_data_control_manager_v1"), "{trust:?}");
    }
}

#[test]
fn the_history_sees_each_copy_without_the_keyboard() {
    let mut f = Fixture::new(&["1280x800"]);
    let (mut c, device) = program(&mut f);
    c.copy(&device, "before");
    f.roundtrip(&mut c);

    // What was copied before it came, and what comes after.
    let mut h = history(&mut f);
    h.data_control();
    f.roundtrip(&mut h);
    for text in ["before", "one", "two \u{65e5}\u{672c}"] {
        if text != "before" {
            c.copy(&device, text);
            f.roundtrip(&mut c);
            f.roundtrip(&mut h);
        }
        let (types, pipe) = h.control_receive().expect("an offer");
        assert_eq!(types, [TEXT]);
        assert_eq!(finish(&mut f, &mut c, pipe), text);
    }
    assert_eq!(h.state.data_control.selections, 3, "each once");

    // Another program with the keyboard: nothing new was copied.
    let _other = program(&mut f);
    f.roundtrip(&mut h);
    assert_eq!(h.state.data_control.selections, 3);

    // Selecting text is not copying.
    let selected = c.selection_device(Kind::Primary);
    c.copy(&selected, "selected");
    f.roundtrip(&mut c);
    f.roundtrip(&mut h);
    assert_eq!(h.state.data_control.selections, 3);
}

#[test]
fn a_copy_stays_when_its_program_closes() {
    let mut f = Fixture::new(&["1280x800"]);
    let mut h = history(&mut f);
    let control = h.data_control();
    f.roundtrip(&mut h);
    let (mut c, device) = program(&mut f);
    c.copy(&device, "kept");
    f.roundtrip(&mut c);
    f.roundtrip(&mut h);
    let (_, pipe) = h.control_receive().unwrap();
    let kept = finish(&mut f, &mut c, pipe);

    drop(c);
    f.pump_until(Duration::from_millis(50), |_| false);
    f.roundtrip(&mut h);
    assert!(h.state.data_control.offer.is_none(), "it went with its program");
    h.control_copy(&control, &kept);
    f.roundtrip(&mut h);

    let (mut other, device) = program(&mut f);
    f.roundtrip(&mut other);
    let (offer, types) = other.offer(Kind::Clipboard).expect("an offer");
    assert_eq!(types, [TEXT]);
    let pipe = other.receive(&offer);
    assert_eq!(finish(&mut f, &mut h, pipe), "kept");

    // A new copy replaces it.
    other.copy(&device, "new");
    f.roundtrip(&mut other);
    f.roundtrip(&mut h);
    assert_eq!(h.state.data_control.cancelled, 1);
}

#[test]
fn the_lock_screen_gets_nothing_from_the_history() {
    let mut f = Fixture::new(&["1280x800"]);
    let (mut c, _device) = program(&mut f);
    let mut h = history(&mut f);
    let control = h.data_control();
    let (mut locker, _lock, _surfaces) = f.lock(0xff00_ff00);
    locker.data_device();
    f.roundtrip(&mut locker);
    f.roundtrip(&mut c);
    let before = c.state.clipboard.offered;
    h.control_copy(&control, "secret");
    f.roundtrip(&mut h);
    f.roundtrip(&mut locker);
    f.roundtrip(&mut c);
    assert_eq!(locker.state.clipboard.offered, 0);
    assert_eq!(c.state.clipboard.offered, before);
}
