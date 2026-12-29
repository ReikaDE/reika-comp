// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 2 M1 part 6: listing and arranging monitors, and saved layouts.

mod common;

use std::{path::Path, time::Duration};

use common::{displays::Ask, *};
use reika_comp::{
    Options,
    backend::{headless, modes::ModeInfo},
    outputs::Vrr,
    privilege::{Group, Trust},
    reika_config::{Layers, write_atomic},
};
use wayland_client::{Proxy, protocol::wl_output::Transform};
use wayland_protocols_wlr::{
    output_management::v1::client::zwlr_output_head_v1::AdaptiveSyncState,
    output_power_management::v1::client::zwlr_output_power_v1::Mode,
};

const RED: u32 = 0xffff_0000;
const GREEN: u32 = 0xff00_ff00;
const ONE: &str = "HEADLESS-1";
const TWO: &str = "HEADLESS-2";

fn mode(width: u16, height: u16, refresh: u32, preferred: bool) -> ModeInfo {
    ModeInfo {
        width,
        height,
        refresh,
        preferred,
    }
}

/// 1280x800 at 60 and 120 Hz, and 800x600.
fn modes() -> Vec<ModeInfo> {
    vec![
        mode(1280, 800, 120_000, true),
        mode(1280, 800, 59_951, false),
        mode(800, 600, 60_000, false),
    ]
}

fn window(f: &mut Fixture, c: &mut TestClient) -> TestWindow {
    let w = c.toplevel(true);
    f.roundtrip(c);
    for _ in 0..2 {
        c.ack_and_draw(&w, Some((400, 300)), RED);
        f.roundtrip(c);
    }
    w
}

/// Two monitors that both say the same, with several modes.
fn fixture_with(options: Options) -> Fixture {
    let mut f = Fixture::with_options(&["1280x800@120", "1280x800@120"], options);
    for name in [ONE, TWO] {
        headless::change_monitor(&mut f.state, name, |m| {
            m.modes = modes();
            m.serial = "0x01010101".into();
            (m.width_mm, m.height_mm) = (610, 340);
        });
    }
    f.state.configure_outputs();
    f
}

fn fixture() -> Fixture {
    fixture_with(Options::default())
}

/// With settings, and layouts saved in `dir`.
fn fixture_in(dir: &Path, settings: &str) -> Fixture {
    let path = dir.join("config.toml");
    write_atomic(&path, settings).unwrap();
    fixture_with(Options {
        config: Some(Layers { paths: vec![path] }),
        displays: Some(dir.join("state/displays.toml")),
        ..Options::default()
    })
}

fn set(f: impl FnOnce(&mut Ask)) -> Ask {
    let mut ask = Ask::default();
    f(&mut ask);
    ask
}

fn off() -> Ask {
    set(|a| a.enabled = Some(false))
}

/// Place, size, and scale.
type Geometry = ((i32, i32), (i32, i32), f64);

/// Of an output that is on.
fn geometry(f: &Fixture, name: &str) -> Option<Geometry> {
    let output = f.state.space.outputs().find(|o| o.name() == name)?;
    let geo = f.state.space.output_geometry(output)?;
    let scale = output.current_scale().fractional_scale();
    Some(((geo.loc.x, geo.loc.y), (geo.size.w, geo.size.h), scale))
}

fn connect(f: &mut Fixture, name: &str, connected: bool) {
    headless::set_connected(&mut f.state, name, connected);
    f.state.after_round();
}

fn saved(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join("state/displays.toml")).ok()
}

/// Sends what is queued, and expects this protocol error.
fn protocol_error(f: &mut Fixture, c: &mut TestClient, interface: &str, code: u32) {
    c.conn.flush().unwrap();
    for _ in 0..10 {
        f.dispatch();
        if let Some(guard) = c.queue.prepare_read() {
            let _ = guard.read();
        }
    }
    let error = c.conn.protocol_error().expect("a protocol error");
    assert_eq!((&error.object_interface[..], error.code), (interface, code));
}

#[test]
fn only_the_outputs_privilege_shows_the_protocol() {
    let mut f = fixture();
    for (groups, expected) in [
        (vec![Group::Outputs], true),
        (
            vec![Group::Windows, Group::Capture, Group::Lock, Group::Clipboard],
            false,
        ),
        (vec![], false),
    ] {
        let c = f.client_with(Trust::Direct(groups.clone()));
        let sees = c.state.globals.iter().any(|g| g.1 == "zwlr_output_manager_v1");
        assert_eq!(sees, expected, "{groups:?}");
    }
}

#[test]
fn every_monitor_is_listed_with_everything_about_it() {
    let mut f = fixture();
    let mut c = f.display_client();
    assert_eq!(c.head_names(), [ONE, TWO]);
    assert_eq!(c.state.displays.serials.len(), 1);
    let two = c.head(TWO).clone();
    let output = f.state.outputs()[1].clone();
    assert_eq!(two.description, output.description());
    assert_eq!(two.id, ["Reika", "Headless", "0x01010101"]);
    assert_eq!(two.size_mm, Some((610, 340)));
    let listed: Vec<_> = two
        .modes
        .iter()
        .map(|m| (m.size, m.refresh, m.preferred))
        .collect();
    assert_eq!(
        listed,
        [
            ((1280, 800), 120_000, true),
            ((1280, 800), 59_951, false),
            ((800, 600), 60_000, false)
        ]
    );
    assert_eq!(two.mode(), Some((1280, 800, 120_000)));
    assert_eq!((two.enabled, two.position), (true, Some((1280, 0))));
    assert_eq!((two.scale, two.vrr), (Some(1.0), Some(false)));
    assert_eq!(two.transform, Some(Transform::Normal));

    // Turned off, it is still listed, for new clients, too.
    assert_eq!(f.ask(&mut c, false, &[(TWO, off())]), "succeeded");
    assert!(!c.head(TWO).enabled);
    let mut new = f.display_client();
    let two = new.head(TWO).clone();
    assert!(!two.enabled && two.modes.len() == 3);
    assert_eq!((two.current, two.position, two.scale), (None, None, None));
    assert_eq!(two.transform, None);
    f.roundtrip(&mut new);
    assert_eq!(new.state.displays.serials, c.state.displays.serials[1..]);
}

#[test]
fn old_clients_get_only_what_they_know() {
    let mut f = fixture();
    for (version, known) in [(1, (false, false)), (2, (true, false)), (4, (true, true))] {
        let mut c = f.client_with(Trust::Direct(vec![Group::Outputs]));
        c.display_manager(version);
        f.roundtrip(&mut c);
        let head = c.head(ONE);
        let got = (head.log.contains(&"make"), head.log.contains(&"adaptive_sync"));
        assert_eq!(got, known, "version {version}");
        assert_eq!(head.mode(), Some((1280, 800, 120_000)));
    }
}

#[test]
fn only_differences_are_sent_whatever_caused_them() {
    let mut f = fixture();
    let mut c = f.display_client();
    let mut other = f.display_client();
    let clear = |c: &mut TestClient| c.state.displays.heads.iter_mut().for_each(|h| h.log.clear());
    clear(&mut c);
    f.render();
    f.roundtrip(&mut c);
    assert_eq!(c.state.displays.serials.len(), 1, "nothing changed");

    let ask = set(|a| (a.scale, a.position) = (Some(1.5), Some((1280, 40))));
    assert_eq!(f.ask(&mut c, false, &[(TWO, ask)]), "succeeded");
    f.roundtrip(&mut other);
    for c in [&c, &other] {
        assert_eq!(c.head(TWO).scale, Some(1.5));
        assert_eq!(c.head(TWO).position, Some((1280, 40)));
        assert_eq!(c.state.displays.serials.len(), 2);
    }
    assert_eq!(c.state.displays.serials, other.state.displays.serials);
    assert_eq!(c.head(TWO).log, ["position", "scale"]);
    assert!(c.head(ONE).log.is_empty());

    // A monitor is unplugged, and plugged in as a new head.
    let old = c.head(TWO).handle.clone();
    connect(&mut f, TWO, false);
    f.roundtrip(&mut c);
    assert_eq!(c.head_names(), [ONE]);
    let gone = c.state.displays.heads.iter().find(|h| h.handle == old).unwrap();
    assert!(gone.modes.iter().all(|m| m.finished));
    connect(&mut f, TWO, true);
    f.roundtrip(&mut c);
    assert_ne!(c.head(TWO).handle, old);
    assert_eq!(c.state.displays.serials.len(), 4);

    // Its modes change (as right after it connects): the same head. What
    // it says it is changes: another one.
    let old = c.head(TWO).handle.clone();
    clear(&mut c);
    headless::change_monitor(&mut f.state, TWO, |m| m.modes = modes()[..2].to_vec());
    f.state.configure_outputs();
    f.roundtrip(&mut c);
    let two = c.head(TWO);
    assert_eq!(two.handle, old);
    assert_eq!(two.log, ["mode", "mode", "current_mode"]);
    assert_eq!(two.modes.iter().filter(|m| m.finished).count(), 3);
    assert_eq!(two.mode(), Some((1280, 800, 120_000)));
    headless::change_monitor(&mut f.state, TWO, |m| m.model = "NOVATEK".into());
    f.state.configure_outputs();
    f.roundtrip(&mut c);
    assert_ne!(c.head(TWO).handle, old);
}

#[test]
fn a_client_may_stop_or_release_what_it_has() {
    let mut f = fixture();
    let mut c = f.display_client();
    let mut stopped = f.display_client();
    stopped.state.display_manager.clone().unwrap().stop();
    f.roundtrip(&mut stopped);
    assert_eq!(stopped.state.displays.finished, 1);

    // It keeps the released one as it is, and hears nothing of it. Only
    // its place follows the edge of the one that shrinks.
    c.head(TWO).handle.release();
    c.head(ONE).modes[1].handle.release();
    let at = c.state.displays.heads.iter().position(|h| h.name == TWO).unwrap();
    c.state.displays.heads[at].finished = true;
    f.roundtrip(&mut c);
    let ask = set(|a| a.scale = Some(2.0));
    assert_eq!(f.ask(&mut c, false, &[(ONE, ask)]), "succeeded");
    assert_eq!(geometry(&f, TWO), Some(((640, 0), (1280, 800), 1.0)));
    connect(&mut f, TWO, false);
    f.roundtrip(&mut c);
    f.roundtrip(&mut stopped);
    assert_eq!(stopped.state.displays.serials.len(), 1);
    assert_eq!(c.state.displays.serials.len(), 3);
}

#[test]
fn changes_are_applied_together_and_windows_follow() {
    let mut f = fixture();
    let mut a = f.client();
    let w = window(&mut f, &mut a);
    let sw = f.window(&w);
    f.state.place(&sw, (1400, 100).into());
    let maximized = window(&mut f, &mut a);
    f.state.maximize(&f.window(&maximized));
    f.roundtrip(&mut a);
    let mut c = f.display_client();

    // Swapped, with another mode and scale.
    let asks = [
        (
            ONE,
            set(|a| (a.position, a.scale, a.mode) = (Some((1280, 0)), Some(1.25), Some(1))),
        ),
        (TWO, set(|a| (a.position, a.vrr) = (Some((0, 0)), Some(true)))),
    ];
    assert_eq!(f.ask(&mut c, false, &asks), "succeeded");
    assert_eq!(geometry(&f, ONE), Some(((1280, 0), (1024, 640), 1.25)));
    assert_eq!(geometry(&f, TWO), Some(((0, 0), (1280, 800), 1.0)));
    let one = c.head(ONE);
    assert_eq!(one.mode(), Some((1280, 800, 59_951)));
    assert_eq!((one.position, one.scale), (Some((1280, 0)), Some(1.25)));
    assert_eq!(c.head(TWO).vrr, Some(true));
    assert_eq!(f.frame_location(&w), Some((120, 100).into()), "it moved along");
    f.roundtrip(&mut a);
    assert_eq!(a.last_configure(&maximized).size.0, 1024 - 2, "refitted");

    // A smaller one, which is drawn at its size. The one right of it
    // follows its edge.
    let ask = set(|a| a.mode = Some(2));
    assert_eq!(f.ask(&mut c, false, &[(TWO, ask)]), "succeeded");
    assert_eq!(geometry(&f, ONE), Some(((800, 0), (1024, 640), 1.25)));
    f.render();
    let shot = f.state.backend.headless().unwrap().snapshot(TWO).unwrap();
    assert_eq!((shot.width, shot.height), (800, 600));
    assert!(shot.pixels.contains(&RED));

    // Off and on again: it keeps its mode, and its window comes back.
    let at = f.frame_location(&w);
    assert_eq!(f.ask(&mut c, false, &[(TWO, off())]), "succeeded");
    assert_eq!(geometry(&f, TWO), None);
    assert!(f.frame_location(&w).unwrap().x >= 800);
    let on = set(|a| (a.enabled, a.position) = (Some(true), Some((0, 0))));
    assert_eq!(f.ask(&mut c, false, &[(TWO, on)]), "succeeded");
    assert_eq!(c.head(TWO).mode(), Some((800, 600, 60_000)));
    assert_eq!(f.frame_location(&w), at);
    // Without a position, it goes to the right of the others. Everything
    // that only a head that is on has is sent again.
    assert_eq!(f.ask(&mut c, false, &[(TWO, off())]), "succeeded");
    let two = c.state.displays.heads.iter_mut().find(|h| h.name == TWO);
    two.unwrap().log.clear();
    let on = set(|a| a.enabled = Some(true));
    assert_eq!(f.ask(&mut c, false, &[(TWO, on)]), "succeeded");
    assert_eq!(c.head(TWO).position, Some((800 + 1024, 0)));
    let all = [
        "enabled",
        "current_mode",
        "position",
        "transform",
        "scale",
        "adaptive_sync",
    ];
    assert_eq!(c.head(TWO).log, all);
}

/// As after any other wake: it stays, and the other one does not change to
/// the layout it has by itself.
#[test]
fn a_monitor_that_drops_out_after_it_is_turned_on_keeps_its_output() {
    let mut f = fixture_with(Options {
        settle: Some(Duration::from_secs(60)),
        ..Options::default()
    });
    let mut c = f.display_client();
    connect(&mut f, TWO, false);
    f.roundtrip(&mut c);
    let ask = set(|a| a.scale = Some(2.0));
    assert_eq!(f.ask(&mut c, false, &[(ONE, ask)]), "succeeded");
    connect(&mut f, TWO, true);
    f.roundtrip(&mut c);

    // Other changes hold nothing.
    let ask = set(|a| a.position = Some((1280, 20)));
    assert_eq!(f.ask(&mut c, false, &[(TWO, ask)]), "succeeded");
    connect(&mut f, TWO, false);
    assert!(!f.state.backend.holds_any());
    connect(&mut f, TWO, true);
    f.roundtrip(&mut c);

    assert_eq!(f.ask(&mut c, false, &[(TWO, off())]), "succeeded");
    let on = set(|a| a.enabled = Some(true));
    assert_eq!(f.ask(&mut c, false, &[(TWO, on)]), "succeeded");
    let before = [ONE, TWO].map(|name| geometry(&f, name));
    connect(&mut f, TWO, false);
    assert!(f.state.backend.holds_any());
    assert_eq!([ONE, TWO].map(|name| geometry(&f, name)), before);
    f.roundtrip(&mut c);
    assert_eq!(f.ask(&mut c, false, &[]), "failed", "not meanwhile");
    connect(&mut f, TWO, true);
    assert!(!f.state.backend.holds_any());
    assert_eq!([ONE, TWO].map(|name| geometry(&f, name)), before);
}

#[test]
fn a_place_that_was_found_is_saved() {
    let dir = tempfile::tempdir().unwrap();
    let mut f = fixture_in(dir.path(), "");
    let mut c = f.display_client();
    assert_eq!(f.ask(&mut c, false, &[(TWO, off())]), "succeeded");
    let on = set(|a| a.enabled = Some(true));
    assert_eq!(f.ask(&mut c, false, &[(TWO, on)]), "succeeded");
    assert_eq!(geometry(&f, TWO).unwrap().0, (1280, 0));
    // The first one gets smaller: the other one stays.
    let settings = "[[outputs]]\nmatch = \"HEADLESS-1\"\nscale = 2.0\n";
    let f = fixture_in(dir.path(), settings);
    assert_eq!(geometry(&f, ONE).unwrap().1, (640, 400));
    assert_eq!(geometry(&f, TWO).unwrap().0, (1280, 0));
}

#[test]
fn scales_survive_the_round_trip_through_the_protocol() {
    let mut f = fixture();
    let mut c = f.display_client();
    // Fixed-point numbers have 1/256 steps, and scales 1/120.
    for steps in (30..=480).step_by(7) {
        let scale = f64::from(steps) / 120.0;
        let ask = set(|a| a.scale = Some(scale));
        assert_eq!(f.ask(&mut c, false, &[(ONE, ask)]), "succeeded");
        assert_eq!(geometry(&f, ONE).unwrap().2, scale);
        let told = c.head(ONE).scale;
        let serials = c.state.displays.serials.len();
        assert_eq!(
            f.ask(&mut c, false, &[(ONE, set(|a| a.scale = told))]),
            "succeeded"
        );
        assert_eq!(geometry(&f, ONE).unwrap().2, scale, "as told");
        assert_eq!(c.state.displays.serials.len(), serials, "no change");
    }
}

#[test]
fn fullscreen_vrr_counts_as_on_and_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let settings = "[[outputs]]\nmatch = \"HEADLESS-1\"\nvrr = \"fullscreen\"\n";
    let mut f = fixture_in(dir.path(), settings);
    headless::change_monitor(&mut f.state, TWO, |m| m.vrr_capable = false);
    f.state.configure_outputs();
    let mut c = f.display_client();
    assert_eq!((c.head(ONE).vrr, c.head(TWO).vrr), (Some(true), Some(false)));
    let on = set(|a| a.vrr = Some(true));
    let no = set(|a| a.vrr = Some(false));
    assert_eq!(f.ask(&mut c, false, &[(ONE, on)]), "succeeded", "as it is");
    assert_eq!(
        f.ask(&mut c, false, &[(ONE, no)]),
        "failed",
        "set by the settings"
    );
    assert_eq!(f.ask(&mut c, false, &[(TWO, on)]), "failed", "it cannot");
    assert_eq!(f.ask(&mut c, false, &[(TWO, no)]), "succeeded");
    assert!(!saved(dir.path()).unwrap().contains("fullscreen"));

    // The entry for a monitor that cannot do it: it is off, and asking for
    // what it has is fine.
    let settings = "[[outputs]]\nmatch = \"HEADLESS-2\"\nvrr = \"fullscreen\"\n";
    let mut f = fixture_in(dir.path(), settings);
    headless::change_monitor(&mut f.state, TWO, |m| m.vrr_capable = false);
    f.state.configure_outputs();
    let mut c = f.display_client();
    assert_eq!(c.head(TWO).vrr, Some(false));
    assert_eq!(f.ask(&mut c, false, &[(TWO, no)]), "succeeded");

    // Without the entry, it can be changed.
    let mut f = fixture();
    let mut c = f.display_client();
    for (ask, policy) in [(on, Vrr::On), (no, Vrr::Off)] {
        assert_eq!(f.ask(&mut c, false, &[(ONE, ask)]), "succeeded");
        assert_eq!(c.head(ONE).vrr, Some(policy != Vrr::Off));
    }
}

#[test]
fn impossible_requests_fail_and_tests_change_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut f = fixture_in(dir.path(), "");
    let mut c = f.display_client();
    let before = [ONE, TWO].map(|name| geometry(&f, name));
    let good = set(|a| (a.mode, a.scale, a.position) = (Some(2), Some(1.5), Some((2000, 100))));
    for (heads, answer) in [
        (vec![(TWO, good)], "succeeded"),
        (vec![(TWO, off())], "succeeded"),
        (vec![(ONE, off()), (TWO, off())], "failed"),
        (
            vec![(TWO, set(|a| a.custom_mode = Some((1000, 700, 0))))],
            "failed",
        ),
        (vec![(TWO, set(|a| a.transform = Some(Transform::_90)))], "failed"),
        (
            vec![(TWO, set(|a| a.transform = Some(Transform::Normal)))],
            "succeeded",
        ),
        (vec![(TWO, set(|a| a.scale = Some(0.1)))], "failed"),
        (vec![(TWO, set(|a| a.scale = Some(5.0)))], "failed"),
        (vec![(TWO, set(|a| a.position = Some((i32::MAX, 0))))], "failed"),
        (vec![(TWO, set(|a| a.position = Some((0, -40_000))))], "failed"),
    ] {
        assert_eq!(f.ask(&mut c, true, &heads), answer, "test {heads:?}");
        assert_eq!([ONE, TWO].map(|name| geometry(&f, name)), before);
        assert_eq!((saved(dir.path()), c.state.displays.serials.len()), (None, 1));
        if answer == "failed" {
            assert_eq!(f.ask(&mut c, false, &heads), answer, "apply {heads:?}");
            assert_eq!([ONE, TWO].map(|name| geometry(&f, name)), before);
            assert_eq!((saved(dir.path()), c.state.displays.serials.len()), (None, 1));
        }
    }
}

#[test]
fn old_serials_are_cancelled() {
    let mut f = fixture();
    let mut c = f.display_client();
    let old = *c.state.displays.serials.last().unwrap();
    let ask = [(ONE, set(|a| a.scale = Some(2.0)))];
    assert_eq!(f.ask_with(&mut c, old.wrapping_add(1), false, &ask), "cancelled");
    for test in [true, false] {
        connect(&mut f, TWO, test);
        connect(&mut f, TWO, !test);
        f.roundtrip(&mut c);
        assert_eq!(f.ask_with(&mut c, old, test, &ask), "cancelled");
        assert_eq!(geometry(&f, ONE).unwrap().2, 1.0);
    }
    if geometry(&f, TWO).is_none() {
        connect(&mut f, TWO, true);
        f.roundtrip(&mut c);
    }

    // Both in one round: the first one changes what the second was made for.
    let serial = *c.state.displays.serials.last().unwrap();
    let sent = [1.5, 2.0].map(|scale| {
        let (configuration, index) = c.configuration(serial);
        c.fill(&configuration, &[(ONE, set(|a| a.scale = Some(scale)))]);
        configuration.apply();
        index
    });
    f.roundtrip(&mut c);
    let answers = sent.map(|i| c.state.displays.answers[i].clone());
    assert_eq!(answers, [vec!["succeeded"], vec!["cancelled"]]);
    assert_eq!(geometry(&f, ONE).unwrap().2, 1.5);

    // The monitor goes in the same round.
    let serial = *c.state.displays.serials.last().unwrap();
    let (configuration, index) = c.configuration(serial);
    c.fill(&configuration, &[(ONE, set(|a| a.scale = Some(2.0)))]);
    configuration.apply();
    c.conn.flush().unwrap();
    headless::set_connected(&mut f.state, TWO, false);
    f.roundtrip(&mut c);
    assert_eq!(c.state.displays.answers[index], ["cancelled"]);
    assert_eq!(geometry(&f, ONE).unwrap().2, 1.0, "by itself, the default");
}

#[test]
fn nothing_changes_while_locked_or_while_outputs_cannot_be_set_up() {
    let mut f = fixture();
    let mut c = f.display_client();
    let ask = [(ONE, set(|a| a.scale = Some(2.0)))];
    let refused = |f: &mut Fixture, c: &mut TestClient, why: &str| {
        for test in [true, false] {
            assert_eq!(f.ask(c, test, &ask), "failed", "{why}");
        }
        assert_eq!(geometry(f, ONE).unwrap().2, 1.0, "{why}");
    };

    let (mut p, controls) = f.power_client();
    controls[1].set_mode(Mode::Off);
    f.roundtrip(&mut p);
    refused(&mut f, &mut c, "off");
    assert!(!f.state.is_on(&f.state.outputs()[1]), "it stays off");
    controls[1].set_mode(Mode::On);
    f.roundtrip(&mut p);
    headless::set_taken(&mut f.state, true);
    refused(&mut f, &mut c, "another terminal");
    headless::set_taken(&mut f.state, false);
    f.state.after_round();

    let (mut locker, lock, _) = f.lock(GREEN);
    refused(&mut f, &mut c, "locked");
    // Monitors still come and go, and the lock covers them.
    connect(&mut f, TWO, false);
    connect(&mut f, TWO, true);
    f.roundtrip(&mut c);
    assert_eq!(c.head_names(), [ONE, TWO]);
    refused(&mut f, &mut c, "still locked");
    lock.unlock_and_destroy();
    f.roundtrip(&mut locker);
    assert_eq!(f.ask(&mut c, false, &ask), "succeeded");
}

#[test]
fn if_one_output_fails_everything_is_as_before() {
    let dir = tempfile::tempdir().unwrap();
    let mut f = fixture_in(dir.path(), "");
    let mut a = f.client();
    let w = window(&mut f, &mut a);
    // Near the corner of the first output, where it would not fit later.
    f.state.place(&f.window(&w), (820, 430).into());
    let mut c = f.display_client();
    let before = [ONE, TWO].map(|name| geometry(&f, name));
    headless::set_failing(&mut f.state, TWO, true);
    let asks = [
        (
            ONE,
            set(|a| (a.mode, a.scale, a.position) = (Some(2), Some(2.0), Some((0, 50)))),
        ),
        (TWO, set(|a| a.mode = Some(2))),
    ];
    assert_eq!(f.ask(&mut c, false, &asks), "failed");
    assert_eq!([ONE, TWO].map(|name| geometry(&f, name)), before);
    assert_eq!(f.frame_location(&w), Some((820, 430).into()), "it never moved");
    assert_eq!(c.head(ONE).mode(), Some((1280, 800, 120_000)));
    assert_eq!(c.state.displays.serials.len(), 1, "nothing to tell");
    assert_eq!(saved(dir.path()), None);

    // Turning one off for another that fails: it is back on.
    assert_eq!(f.ask(&mut c, false, &[(TWO, off())]), "succeeded");
    let before = geometry(&f, ONE);
    let file = saved(dir.path());
    let asks = [(ONE, off()), (TWO, set(|a| a.enabled = Some(true)))];
    assert_eq!(f.ask(&mut c, false, &asks), "failed");
    assert_eq!((geometry(&f, ONE), geometry(&f, TWO)), (before, None));
    assert_eq!(f.frame_location(&w), Some((820, 430).into()));
    assert_eq!(saved(dir.path()), file);

    headless::set_failing(&mut f.state, TWO, false);
    assert_eq!(f.ask(&mut c, false, &asks), "succeeded");
    assert_eq!(geometry(&f, ONE), None);
}

#[test]
fn layouts_are_kept_for_each_set_of_monitors() {
    let dir = tempfile::tempdir().unwrap();
    let mut f = fixture_in(dir.path(), "");
    let mut c = f.display_client();
    let asks = [
        (ONE, set(|a| (a.position, a.mode) = (Some((1280, 0)), Some(1)))),
        (TWO, set(|a| (a.position, a.scale) = (Some((0, 0)), Some(1.25)))),
    ];
    assert_eq!(f.ask(&mut c, false, &asks), "succeeded");
    let both = [ONE, TWO].map(|name| geometry(&f, name));
    connect(&mut f, TWO, false);
    f.roundtrip(&mut c);
    assert_eq!(geometry(&f, ONE), Some(((0, 0), (1280, 800), 1.0)), "its own");
    let ask = set(|a| a.scale = Some(2.0));
    assert_eq!(f.ask(&mut c, false, &[(ONE, ask)]), "succeeded");
    connect(&mut f, TWO, true);
    assert_eq!([ONE, TWO].map(|name| geometry(&f, name)), both);
    connect(&mut f, TWO, false);
    assert_eq!(geometry(&f, ONE).unwrap().2, 2.0);

    // After a restart. Both monitors say the same: each keeps its own.
    let mut f = fixture_in(dir.path(), "");
    assert_eq!([ONE, TWO].map(|name| geometry(&f, name)), both);
    let c = f.display_client();
    assert_eq!(c.head(ONE).mode(), Some((1280, 800, 59_951)));
    let text = saved(dir.path()).unwrap();
    assert!(text.starts_with("version = 1\n"), "{text}");
    assert_eq!(text.matches("[[layouts]]").count(), 2, "{text}");

    // One that is off stays off.
    let mut f = fixture_in(dir.path(), "");
    let mut c = f.display_client();
    assert_eq!(f.ask(&mut c, false, &[(ONE, off())]), "succeeded");
    let f = fixture_in(dir.path(), "");
    assert_eq!(geometry(&f, ONE), None);
}

#[test]
fn a_unique_monitor_keeps_its_layout_on_another_connector() {
    let dir = tempfile::tempdir().unwrap();
    let mut f = fixture_in(dir.path(), "");
    headless::change_monitor(&mut f.state, TWO, |m| m.serial = "unique".into());
    f.state.configure_outputs();
    let mut c = f.display_client();
    let ask = set(|a| a.scale = Some(1.5));
    assert_eq!(f.ask(&mut c, false, &[(TWO, ask)]), "succeeded");
    assert!(!saved(dir.path()).unwrap().contains("connector"));

    let mut f = fixture_in(dir.path(), "");
    assert_eq!(geometry(&f, TWO).unwrap().2, 1.0, "other monitors");
    headless::change_monitor(&mut f.state, ONE, |m| m.serial = "unique".into());
    f.state.configure_outputs();
    let scales = [ONE, TWO].map(|name| geometry(&f, name).unwrap().2);
    assert_eq!(scales, [1.5, 1.0]);
}

#[test]
fn the_settings_win_key_by_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut f = fixture_in(dir.path(), "");
    let mut c = f.display_client();
    let ask = set(|a| (a.scale, a.position) = (Some(2.0), Some((1280, 30))));
    assert_eq!(f.ask(&mut c, false, &[(TWO, ask)]), "succeeded");

    let settings = "[[outputs]]\nmatch = \"HEADLESS-2\"\nscale = 1.25\n";
    let mut f = fixture_in(dir.path(), settings);
    let placed = Some(((1280, 30), (1024, 640), 1.25));
    assert_eq!(geometry(&f, TWO), placed, "the place is still the saved one");
    let mut c = f.display_client();
    let file = saved(dir.path());
    for test in [true, false] {
        let ask = set(|a| (a.scale, a.position) = (Some(1.5), Some((1280, 0))));
        assert_eq!(f.ask(&mut c, test, &[(TWO, ask)]), "failed");
        assert_eq!((geometry(&f, TWO), saved(dir.path())), (placed, file.clone()));
    }
    // Asking for the value it has is fine, and so are other keys.
    let ask = set(|a| (a.scale, a.position) = (Some(1.25), Some((1280, 60))));
    assert_eq!(f.ask(&mut c, false, &[(TWO, ask)]), "succeeded");
    assert_eq!(geometry(&f, TWO).unwrap().0, (1280, 60));

    // The scale that was saved is still there for when the entry is gone.
    let mut f = fixture_in(dir.path(), "");
    assert_eq!(geometry(&f, TWO), Some(((1280, 60), (640, 400), 2.0)));

    // Every key, also changed while it runs.
    for (key, ask) in [
        ("enabled = true", off()),
        ("mode = \"1280x800@120\"", set(|a| a.mode = Some(1))),
        ("scale = 2.0", set(|a| a.scale = Some(1.0))),
        ("position = [1280, 60]", set(|a| a.position = Some((1280, 0)))),
        ("vrr = \"off\"", set(|a| a.vrr = Some(true))),
    ] {
        let mut c = f.display_client();
        assert_eq!(f.ask(&mut c, true, &[(TWO, ask)]), "succeeded", "{key}");
        let mut settings = f.state.settings.clone();
        let text = format!("[[outputs]]\nmatch = \"HEADLESS-2\"\n{key}\n");
        // Not where the settings are watched: they would be loaded again.
        let elsewhere = tempfile::tempdir().unwrap();
        let path = elsewhere.path().join("one.toml");
        write_atomic(&path, &text).unwrap();
        let layers = Layers { paths: vec![path] };
        let one = reika_comp::config::Settings::load(&layers).unwrap();
        settings.outputs = one.value.outputs;
        f.state.apply_settings(settings.clone());
        f.roundtrip(&mut c);
        assert_eq!(f.ask(&mut c, true, &[(TWO, ask)]), "failed", "{key}");
        assert_eq!(
            f.ask(&mut c, true, &[(ONE, Ask::default())]),
            "succeeded",
            "{key}"
        );
        settings.outputs.clear();
        f.state.apply_settings(settings);
    }
}

#[test]
fn files_that_cannot_be_used_are_left_alone() {
    for bad in [
        "version = 1\n[[layouts",
        "version = 2\nsomething = \"new\"\n",
        "layouts = []\n",
        "version = 1\n[[layouts]]\nmonitors = 3\n",
        "version = 1\n[[layouts]]\n[[layouts.monitors]]\nmake = \"\"\nmodel = \"\"\nserial = \"\"\nscale = 100.0\n",
        "version = 1\n[[layouts]]\n[[layouts.monitors]]\nmake = \"\"\nmodel = \"\"\nserial = \"\"\nposition = [2147483647, 0]\n",
    ] {
        let dir = tempfile::tempdir().unwrap();
        write_atomic(&dir.path().join("state/displays.toml"), bad).unwrap();
        let mut f = fixture_in(dir.path(), "");
        assert_eq!(geometry(&f, TWO), Some(((1280, 0), (1280, 800), 1.0)));
        // Changes work, and last until the end.
        let mut c = f.display_client();
        let ask = set(|a| a.scale = Some(2.0));
        assert_eq!(f.ask(&mut c, false, &[(TWO, ask)]), "succeeded");
        connect(&mut f, TWO, false);
        connect(&mut f, TWO, true);
        assert_eq!(geometry(&f, TWO).unwrap().2, 2.0);
        assert_eq!(saved(dir.path()).as_deref(), Some(bad));
    }
}

#[test]
fn a_saved_layout_that_does_not_work_is_kept_but_not_used() {
    let dir = tempfile::tempdir().unwrap();
    let mut f = fixture_in(dir.path(), "");
    let mut c = f.display_client();
    let asks = [
        (ONE, set(|a| a.scale = Some(2.0))),
        (TWO, set(|a| a.mode = Some(2))),
    ];
    assert_eq!(f.ask(&mut c, false, &asks), "succeeded");
    let file = saved(dir.path());

    // At the start: only the defaults work.
    let options = Options {
        displays: Some(dir.path().join("state/displays.toml")),
        ..Options::default()
    };
    let mut f = Fixture::with_options(&["1280x800@120", "1280x800@120"], options);
    headless::set_failing(&mut f.state, TWO, true);
    for name in [ONE, TWO] {
        headless::change_monitor(&mut f.state, name, |m| {
            m.modes = modes();
            m.serial = "0x01010101".into();
        });
    }
    f.state.configure_outputs();
    let defaults = [((0, 0), (1280, 800), 1.0), ((1280, 0), (1280, 800), 1.0)];
    assert_eq!([ONE, TWO].map(|name| geometry(&f, name).unwrap()), defaults);
    assert_eq!(saved(dir.path()), file, "not overwritten");
    // Not tried again with the same monitors, but with others in between.
    headless::set_failing(&mut f.state, TWO, false);
    f.state.configure_outputs();
    assert_eq!(geometry(&f, ONE).unwrap().2, 1.0);
    connect(&mut f, ONE, false);
    connect(&mut f, ONE, true);
    assert_eq!(geometry(&f, ONE).unwrap().2, 2.0);
    assert_eq!(geometry(&f, TWO).unwrap().1, (800, 600));
}

#[test]
fn a_saved_layout_never_leaves_every_output_off() {
    let dir = tempfile::tempdir().unwrap();
    let mut f = fixture_in(dir.path(), "");
    let mut c = f.display_client();
    let asks = [(ONE, off()), (TWO, set(|a| a.scale = Some(2.0)))];
    assert_eq!(f.ask(&mut c, false, &asks), "succeeded");
    let file = saved(dir.path());
    // The other one is turned off in the settings later.
    let settings = "[[outputs]]\nmatch = \"HEADLESS-2\"\nenabled = false\n";
    let mut f = fixture_in(dir.path(), settings);
    assert!(geometry(&f, ONE).is_some());
    assert_eq!((geometry(&f, TWO), saved(dir.path())), (None, file));
    let mut c = f.display_client();
    assert_eq!(f.ask(&mut c, false, &[(ONE, off())]), "failed");
}

#[test]
fn a_saved_mode_that_is_gone_gives_the_default() {
    let dir = tempfile::tempdir().unwrap();
    let mut f = fixture_in(dir.path(), "");
    let mut c = f.display_client();
    let asks = [(TWO, set(|a| (a.mode, a.scale) = (Some(2), Some(1.5))))];
    assert_eq!(f.ask(&mut c, false, &asks), "succeeded");
    headless::change_monitor(&mut f.state, TWO, |m| m.modes = modes()[..2].to_vec());
    f.state.configure_outputs();
    f.roundtrip(&mut c);
    assert_eq!(c.head(TWO).mode(), Some((1280, 800, 120_000)));
    assert_eq!(c.head(TWO).scale, Some(1.5));
}

#[test]
fn misuse_is_a_protocol_error() {
    const CONFIGURATION: &str = "zwlr_output_configuration_v1";
    const HEAD: &str = "zwlr_output_configuration_head_v1";
    type Misuse = fn(&mut TestClient, u32);
    let cases: [(&str, u32, Misuse); 10] = [
        (CONFIGURATION, 1, |c, serial| {
            let (configuration, _) = c.configuration(serial);
            c.fill(&configuration, &[]);
            configuration.enable_head(&c.head(ONE).handle, &c.qh, ());
        }),
        (CONFIGURATION, 1, |c, serial| {
            let (configuration, _) = c.configuration(serial);
            configuration.disable_head(&c.head(ONE).handle);
            configuration.disable_head(&c.head(ONE).handle);
        }),
        (CONFIGURATION, 2, |c, serial| {
            let (configuration, _) = c.configuration(serial);
            configuration.enable_head(&c.head(ONE).handle, &c.qh, ());
            configuration.apply();
        }),
        (CONFIGURATION, 3, |c, serial| {
            let (configuration, _) = c.configuration(serial);
            c.fill(&configuration, &[]);
            configuration.test();
            configuration.apply();
        }),
        (CONFIGURATION, 3, |c, serial| {
            let (configuration, _) = c.configuration(serial);
            configuration.disable_head(&c.head(TWO).handle);
            let one = configuration.enable_head(&c.head(ONE).handle, &c.qh, ());
            configuration.test();
            one.set_position(0, 0);
        }),
        (HEAD, 1, |c, serial| {
            let (configuration, _) = c.configuration(serial);
            let one = configuration.enable_head(&c.head(ONE).handle, &c.qh, ());
            one.set_scale(1.0);
            one.set_scale(1.0);
        }),
        (HEAD, 1, |c, serial| {
            let (configuration, _) = c.configuration(serial);
            let one = configuration.enable_head(&c.head(ONE).handle, &c.qh, ());
            one.set_custom_mode(800, 600, 0);
            one.set_mode(&c.head(ONE).modes[0].handle);
        }),
        (HEAD, 2, |c, serial| {
            let (configuration, _) = c.configuration(serial);
            let one = configuration.enable_head(&c.head(ONE).handle, &c.qh, ());
            one.set_mode(&c.head(TWO).modes[0].handle);
        }),
        (HEAD, 3, |c, serial| {
            let (configuration, _) = c.configuration(serial);
            let one = configuration.enable_head(&c.head(ONE).handle, &c.qh, ());
            one.set_custom_mode(0, 600, 0);
        }),
        (HEAD, 5, |c, serial| {
            let (configuration, _) = c.configuration(serial);
            let one = configuration.enable_head(&c.head(ONE).handle, &c.qh, ());
            one.set_adaptive_sync(AdaptiveSyncState::Disabled);
            one.set_scale(0.0);
        }),
    ];
    let mut f = fixture();
    for (interface, code, misuse) in cases {
        let mut c = f.display_client();
        let serial = *c.state.displays.serials.last().unwrap();
        misuse(&mut c, serial);
        protocol_error(&mut f, &mut c, interface, code);
    }
    // The compositor goes on.
    let mut c = f.display_client();
    let ask = set(|a| a.scale = Some(2.0));
    assert_eq!(f.ask(&mut c, false, &[(ONE, ask)]), "succeeded");
    assert!(c.head(ONE).handle.is_alive());
    f.pump_until(Duration::from_millis(10), |_| false);
}

// reika_displays_v1: the primary screen, the VRR policy, the bit depth,
// fixed settings, and trials (Phase 2 M6 part 3).

mod extras {
    use std::sync::{Arc, Mutex};

    use reika_protocols::client::displays::{
        reika_display_configuration_v1::ReikaDisplayConfigurationV1,
        reika_display_head_v1::{self as head, ReikaDisplayHeadV1, VrrPolicy},
        reika_display_trial_v1::{self as trial, ReikaDisplayTrialV1},
        reika_displays_manager_v1::ReikaDisplaysManagerV1,
    };
    use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};

    use super::common::{ClientState, TestClient};

    /// What a head object was told, as it is after its last `done`.
    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct Told {
        pub primary: bool,
        pub vrr: Option<VrrPolicy>,
        pub bits: u32,
        pub vrr_capable: bool,
        pub fixed: u32,
        pub dones: usize,
    }

    #[derive(Debug, Default)]
    pub struct HeadLog {
        pending: Told,
        pub told: Told,
    }

    pub type Shared<T> = Arc<Mutex<T>>;

    pub fn manager(c: &mut TestClient) -> ReikaDisplaysManagerV1 {
        c.bind_global("reika_displays_manager_v1", 1, ())
    }

    pub fn head(c: &TestClient, manager: &ReikaDisplaysManagerV1, name: &str) -> Shared<HeadLog> {
        let log = Shared::default();
        manager.get_head(&c.head(name).handle, &c.qh, log.clone());
        log
    }

    /// The trial's events.
    pub fn trial(
        c: &TestClient,
        configuration: &ReikaDisplayConfigurationV1,
        seconds: u32,
    ) -> Shared<Vec<String>> {
        let log = Shared::default();
        configuration.trial(seconds, &c.qh, log.clone());
        log
    }

    impl Dispatch<ReikaDisplaysManagerV1, ()> for ClientState {
        fn event(
            _: &mut Self,
            _: &ReikaDisplaysManagerV1,
            _: <ReikaDisplaysManagerV1 as wayland_client::Proxy>::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<ReikaDisplayHeadV1, Shared<HeadLog>> for ClientState {
        fn event(
            _: &mut Self,
            _: &ReikaDisplayHeadV1,
            event: head::Event,
            log: &Shared<HeadLog>,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let mut log = log.lock().unwrap();
            let p = &mut log.pending;
            match event {
                head::Event::Primary { primary } => p.primary = primary != 0,
                head::Event::VrrPolicy { policy } => p.vrr = policy.into_result().ok(),
                head::Event::BitDepth { bits } => p.bits = bits,
                head::Event::Capabilities { capabilities } => {
                    p.vrr_capable =
                        matches!(capabilities, WEnum::Value(c) if c.contains(head::Capability::Vrr));
                }
                head::Event::Fixed { settings } => {
                    p.fixed = match settings {
                        WEnum::Value(s) => s.bits(),
                        WEnum::Unknown(bits) => bits,
                    };
                }
                head::Event::Done => {
                    p.dones += 1;
                    log.told = log.pending.clone();
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    impl Dispatch<ReikaDisplayTrialV1, Shared<Vec<String>>> for ClientState {
        fn event(
            _: &mut Self,
            _: &ReikaDisplayTrialV1,
            event: trial::Event,
            log: &Shared<Vec<String>>,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            log.lock().unwrap().push(match event {
                trial::Event::Kept => "kept".into(),
                trial::Event::Reverted { reason } => format!("reverted {:?}", reason.into_result().unwrap()),
                other => panic!("unexpected {other:?}"),
            });
        }
    }

    wayland_client::delegate_noop!(ClientState: ignore ReikaDisplayConfigurationV1);
}

use extras::Told;
use reika_protocols::client::displays::{
    reika_display_configuration_v1::ReikaDisplayConfigurationV1, reika_display_head_v1::VrrPolicy,
    reika_displays_manager_v1::ReikaDisplaysManagerV1,
};

/// What a test adds to a configuration.
type Extras = fn(&TestClient, &ReikaDisplayConfigurationV1);

/// What a configuration asks that cannot be, the heads, and the extras.
type Impossible = (&'static str, Vec<(&'static str, Ask)>, Extras);

const FIXED_PRIMARY: u32 = 64;
const FIXED_BIT_DEPTH: u32 = 32;

/// Applies (or tests) a configuration with extras, and waits for its answer.
fn ask_extras(
    f: &mut Fixture,
    c: &mut TestClient,
    manager: &ReikaDisplaysManagerV1,
    test: bool,
    heads: &[(&str, Ask)],
    extras: impl FnOnce(&TestClient, &ReikaDisplayConfigurationV1),
) -> &'static str {
    let serial = *c.state.displays.serials.last().unwrap();
    let (configuration, index) = c.configuration(serial);
    c.fill(&configuration, heads);
    let more = manager.get_configuration(&configuration, &c.qh, ());
    extras(c, &more);
    if test {
        configuration.test();
    } else {
        configuration.apply();
    }
    f.roundtrip(c);
    more.destroy();
    configuration.destroy();
    f.roundtrip(c);
    let answers = &c.state.displays.answers[index];
    assert_eq!(answers.len(), 1, "one answer: {answers:?}");
    answers[0]
}

fn told(log: &extras::Shared<extras::HeadLog>) -> Told {
    log.lock().unwrap().told.clone()
}

#[test]
fn heads_tell_the_primary_screen_vrr_policy_and_bit_depth() {
    let dir = tempfile::tempdir().unwrap();
    let mut f = fixture_in(dir.path(), "");
    headless::change_monitor(&mut f.state, TWO, |m| m.vrr_capable = false);
    f.state.configure_outputs();
    let mut c = f.display_client();
    let manager = extras::manager(&mut c);
    let (one, two) = (extras::head(&c, &manager, ONE), extras::head(&c, &manager, TWO));
    f.roundtrip(&mut c);
    let first = |primary, vrr_capable| Told {
        primary,
        vrr: Some(VrrPolicy::Off),
        bits: 8,
        vrr_capable,
        fixed: 0,
        dones: 1,
    };
    assert_eq!((told(&one), told(&two)), (first(true, true), first(false, false)));
    assert_eq!(f.state.primary_output(), ONE, "the leftmost");

    // The second becomes primary, and the first gets 10 bits and VRR for
    // fullscreen windows; both are saved.
    let answer = ask_extras(&mut f, &mut c, &manager, false, &[], |c, more| {
        more.set_primary(&c.head(TWO).handle);
        more.set_bit_depth(&c.head(ONE).handle, 10);
        more.set_vrr_policy(&c.head(ONE).handle, VrrPolicy::Fullscreen);
    });
    assert_eq!(answer, "succeeded");
    let one_now = Told {
        primary: false,
        vrr: Some(VrrPolicy::Fullscreen),
        bits: 10,
        dones: 2,
        ..first(false, true)
    };
    assert_eq!((told(&one), told(&two).primary), (one_now, true));
    assert_eq!(c.head(ONE).vrr, Some(true), "fullscreen is on for wlr");
    assert_eq!(f.state.primary_output(), TWO);
    let file = saved(dir.path()).unwrap();
    assert!(
        file.contains("bit-depth = 10") && file.contains("primary = true"),
        "{file}"
    );
    assert!(file.contains("vrr = \"fullscreen\""), "{file}");

    // A program that knows only wlr changes nothing of it.
    let ask = set(|a| a.scale = Some(2.0));
    assert_eq!(f.ask(&mut c, false, &[(ONE, ask)]), "succeeded");
    f.roundtrip(&mut c);
    assert_eq!(
        (told(&one).bits, told(&one).vrr, told(&two).primary),
        (10, Some(VrrPolicy::Fullscreen), true)
    );

    // And it is there at the next start.
    let f = fixture_in(dir.path(), "");
    assert_eq!(f.state.primary_output(), TWO);

    // What cannot be.
    let mut f = fixture_in(dir.path(), "");
    headless::change_monitor(&mut f.state, TWO, |m| m.vrr_capable = false);
    f.state.configure_outputs();
    let mut c = f.display_client();
    let manager = extras::manager(&mut c);
    let impossible: [Impossible; 3] = [
        ("vrr on a monitor without it", vec![], |c, more| {
            more.set_vrr_policy(&c.head(TWO).handle, VrrPolicy::On);
        }),
        ("a primary screen that is off", vec![(ONE, off())], |c, more| {
            more.set_primary(&c.head(ONE).handle);
        }),
        ("extras for a head that is off", vec![(ONE, off())], |c, more| {
            more.set_bit_depth(&c.head(ONE).handle, 10);
        }),
    ];
    let before = saved(dir.path());
    for (what, heads, extras) in impossible {
        assert_eq!(
            ask_extras(&mut f, &mut c, &manager, false, &heads, extras),
            "failed",
            "{what}"
        );
        assert_eq!(saved(dir.path()), before, "{what}");
    }
}

#[test]
fn settings_fix_extras_and_say_so() {
    let dir = tempfile::tempdir().unwrap();
    let settings = "[[outputs]]\nmatch = \"HEADLESS-2\"\nprimary = true\nbit-depth = 10\n";
    let mut f = fixture_in(dir.path(), settings);
    let mut c = f.display_client();
    let manager = extras::manager(&mut c);
    let (one, two) = (extras::head(&c, &manager, ONE), extras::head(&c, &manager, TWO));
    f.roundtrip(&mut c);
    assert_eq!(told(&one).fixed, FIXED_PRIMARY, "another is marked primary");
    assert_eq!(told(&two).fixed, FIXED_PRIMARY | FIXED_BIT_DEPTH);
    assert_eq!((told(&two).primary, told(&two).bits), (true, 10));
    for (what, extras) in [
        (
            "primary",
            (|c, more| more.set_primary(&c.head(ONE).handle)) as Extras,
        ),
        ("bit depth", |c, more| more.set_bit_depth(&c.head(TWO).handle, 8)),
    ] {
        assert_eq!(
            ask_extras(&mut f, &mut c, &manager, true, &[], extras),
            "failed",
            "{what}"
        );
    }
    // What they already are is fine.
    let answer = ask_extras(&mut f, &mut c, &manager, false, &[], |c, more| {
        more.set_primary(&c.head(TWO).handle);
        more.set_bit_depth(&c.head(TWO).handle, 10);
        more.set_bit_depth(&c.head(ONE).handle, 10);
    });
    assert_eq!(answer, "succeeded");
    let file = saved(dir.path()).unwrap();
    assert!(!file.contains("primary"), "fixed, so not saved: {file}");
}

/// Two clients: one with a trial, and a wlr one.
fn trial_fixture(dir: &Path) -> (Fixture, TestClient, ReikaDisplaysManagerV1) {
    let mut f = fixture_in(dir, "");
    let mut c = f.display_client();
    let manager = extras::manager(&mut c);
    (f, c, manager)
}

/// Asks for TWO at 2x as a trial.
fn start_trial(
    f: &mut Fixture,
    c: &mut TestClient,
    manager: &ReikaDisplaysManagerV1,
) -> (
    extras::Shared<Vec<String>>,
    reika_protocols::client::displays::reika_display_trial_v1::ReikaDisplayTrialV1,
) {
    let serial = *c.state.displays.serials.last().unwrap();
    let (configuration, index) = c.configuration(serial);
    c.fill(&configuration, &[(TWO, set(|a| a.scale = Some(2.0)))]);
    let more = manager.get_configuration(&configuration, &c.qh, ());
    let log = extras::Shared::default();
    let trial = more.trial(15, &c.qh, log.clone());
    configuration.apply();
    f.roundtrip(c);
    assert_eq!(c.state.displays.answers[index], ["succeeded"]);
    assert_eq!(geometry(f, TWO).unwrap().2, 2.0, "it is used");
    (log, trial)
}

const BEFORE: Option<Geometry> = Some(((1280, 0), (1280, 800), 1.0));

#[test]
fn a_kept_trial_is_saved_and_one_put_back_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, mut c, manager) = trial_fixture(dir.path());
    let (log, trial) = start_trial(&mut f, &mut c, &manager);
    assert_eq!(saved(dir.path()), None, "not saved yet");
    // Nothing else is applied meanwhile, but tests are fine.
    let mut other = f.display_client();
    assert_eq!(
        f.ask(&mut other, false, &[(ONE, set(|a| a.scale = Some(2.0)))]),
        "failed"
    );
    assert_eq!(
        f.ask(&mut other, true, &[(ONE, set(|a| a.scale = Some(2.0)))]),
        "succeeded"
    );
    trial.keep();
    f.roundtrip(&mut c);
    assert_eq!(*log.lock().unwrap(), ["kept"]);
    assert!(saved(dir.path()).unwrap().contains("scale = 2.0"));
    trial.revert();
    f.roundtrip(&mut c);
    assert_eq!(*log.lock().unwrap(), ["kept"], "nothing after the end");
    assert_eq!(geometry(&f, TWO).unwrap().2, 2.0);

    let dir = tempfile::tempdir().unwrap();
    let (mut f, mut c, manager) = trial_fixture(dir.path());
    let (log, trial) = start_trial(&mut f, &mut c, &manager);
    trial.revert();
    f.roundtrip(&mut c);
    assert_eq!(*log.lock().unwrap(), ["reverted Requested"]);
    assert_eq!((geometry(&f, TWO), saved(dir.path())), (BEFORE, None));
    // Applying works again.
    assert_eq!(
        f.ask(&mut c, false, &[(ONE, set(|a| a.scale = Some(2.0)))]),
        "succeeded"
    );
}

#[test]
fn a_trial_left_alone_comes_back_also_without_its_program() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, mut c, manager) = trial_fixture(dir.path());
    let (log, _trial) = start_trial(&mut f, &mut c, &manager);
    let started = std::time::Instant::now();
    assert!(f.pump_until(Duration::from_secs(30), |state| state.displays.trial().is_none()));
    // The program reads the end on its next roundtrip.
    f.roundtrip(&mut c);
    assert_eq!(*log.lock().unwrap(), ["reverted Expired"]);
    assert!(
        started.elapsed() >= Duration::from_secs(14),
        "{:?}",
        started.elapsed()
    );
    assert_eq!((geometry(&f, TWO), saved(dir.path())), (BEFORE, None));

    // The program is gone: the compositor still puts it back.
    let dir = tempfile::tempdir().unwrap();
    let (mut f, mut c, manager) = trial_fixture(dir.path());
    start_trial(&mut f, &mut c, &manager);
    drop(c);
    f.dispatch();
    assert!(f.pump_until(Duration::from_secs(30), |state| state.displays.trial().is_none()));
    assert_eq!((geometry(&f, TWO), saved(dir.path())), (BEFORE, None));
}

#[test]
fn trials_end_when_the_monitors_change_or_never_start() {
    let dir = tempfile::tempdir().unwrap();
    let (mut f, mut c, manager) = trial_fixture(dir.path());
    let (log, _trial) = start_trial(&mut f, &mut c, &manager);
    connect(&mut f, ONE, false);
    f.roundtrip(&mut c);
    assert_eq!(*log.lock().unwrap(), ["reverted Monitors"]);
    assert_eq!(geometry(&f, TWO).unwrap().2, 1.0);
    assert_eq!(saved(dir.path()), None);

    // A test, a failure, and an old serial start none.
    let mut f = fixture();
    let mut c = f.display_client();
    let manager = extras::manager(&mut c);
    for (test, heads) in [(true, vec![]), (false, vec![(ONE, off()), (TWO, off())])] {
        let log = std::cell::RefCell::new(None);
        let answer = ask_extras(&mut f, &mut c, &manager, test, &heads, |c, more| {
            *log.borrow_mut() = Some(extras::trial(c, more, 15));
        });
        f.roundtrip(&mut c);
        assert_eq!(answer, if test { "succeeded" } else { "failed" });
        assert_eq!(
            *log.into_inner().unwrap().lock().unwrap(),
            ["reverted NotApplied"]
        );
        assert_eq!(f.state.displays.trial(), None);
    }
    let (configuration, _) = c.configuration(0);
    c.fill(&configuration, &[]);
    let more = manager.get_configuration(&configuration, &c.qh, ());
    let log = extras::trial(&c, &more, 15);
    configuration.apply();
    f.roundtrip(&mut c);
    assert_eq!(*log.lock().unwrap(), ["reverted NotApplied"], "cancelled");
}

#[test]
fn misused_extras_are_protocol_errors() {
    const MANAGER: &str = "reika_displays_manager_v1";
    const MORE: &str = "reika_display_configuration_v1";
    type Misuse = fn(&mut TestClient, &ReikaDisplaysManagerV1, u32);
    let cases: [(&str, u32, Misuse); 6] = [
        (MANAGER, 1, |c, manager, serial| {
            let (configuration, _) = c.configuration(serial);
            manager.get_configuration(&configuration, &c.qh, ());
            manager.get_configuration(&configuration, &c.qh, ());
        }),
        (MORE, 1, |c, manager, serial| {
            let (configuration, _) = c.configuration(serial);
            c.fill(&configuration, &[]);
            let more = manager.get_configuration(&configuration, &c.qh, ());
            configuration.test();
            more.set_primary(&c.head(ONE).handle);
        }),
        (MORE, 2, |c, manager, serial| {
            let (configuration, _) = c.configuration(serial);
            let more = manager.get_configuration(&configuration, &c.qh, ());
            more.set_bit_depth(&c.head(ONE).handle, 8);
            more.set_bit_depth(&c.head(ONE).handle, 10);
        }),
        (MORE, 4, |c, manager, serial| {
            let (configuration, _) = c.configuration(serial);
            let more = manager.get_configuration(&configuration, &c.qh, ());
            more.set_bit_depth(&c.head(ONE).handle, 12);
        }),
        (MORE, 5, |c, manager, serial| {
            let (configuration, _) = c.configuration(serial);
            let more = manager.get_configuration(&configuration, &c.qh, ());
            extras::trial(c, &more, 4);
        }),
        (MORE, 5, |c, manager, serial| {
            let (configuration, _) = c.configuration(serial);
            let more = manager.get_configuration(&configuration, &c.qh, ());
            extras::trial(c, &more, 121);
        }),
    ];
    let mut f = fixture();
    for (interface, code, misuse) in cases {
        let mut c = f.display_client();
        let manager = extras::manager(&mut c);
        let serial = *c.state.displays.serials.last().unwrap();
        misuse(&mut c, &manager, serial);
        protocol_error(&mut f, &mut c, interface, code);
    }
    let mut c = f.display_client();
    assert_eq!(f.ask(&mut c, false, &[(TWO, off())]), "succeeded");
}
