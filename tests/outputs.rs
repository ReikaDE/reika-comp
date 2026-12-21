// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 1 M4: what the KMS backend relies on that runs without hardware:
//! outputs going away, the pointer kept on the outputs, and the terminal
//! switch keys.

mod common;

use common::*;
use reika_comp::{backend::headless, pointer::clamp_to_outputs};
use smithay::backend::input::KeyState;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity},
};

const BLUE: u32 = 0xff33_6699;
const KEY_LEFTCTRL: u32 = 29 + 8;
const KEY_F2: u32 = 60 + 8;
const KEY_LEFTMETA: u32 = 125 + 8;
const KEY_RIGHT: u32 = 106 + 8;

fn mapped(f: &mut Fixture, c: &mut TestClient) -> TestWindow {
    let w = c.toplevel(true);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    w
}

fn keys(f: &mut Fixture, keys: &[u32]) {
    for &k in keys {
        f.key(k, KeyState::Pressed);
    }
    for &k in keys.iter().rev() {
        f.key(k, KeyState::Released);
    }
}

/// Previous attempt: unplugging a monitor had to move its windows to the other.
#[test]
fn unplugging_a_monitor_brings_its_windows_over() {
    let mut f = Fixture::new(&["1920x1080", "2560x1440"]);
    let mut c = f.client();
    // On the second output: plain, snapped, and on another desktop.
    f.move_pointer(1920.0 + 1280.0, 720.0);
    let plain = mapped(&mut f, &mut c);
    let snapped = mapped(&mut f, &mut c);
    keys(&mut f, &[KEY_LEFTMETA, KEY_RIGHT]);
    f.roundtrip(&mut c);
    let (wp, ws) = (f.window(&plain), f.window(&snapped));
    assert!(f.frame_location(&plain).unwrap().x >= 1920);

    headless::remove_output(&mut f.state, "HEADLESS-2");
    f.roundtrip(&mut c);
    let geo = f.state.space.element_geometry(&wp).unwrap();
    assert!(
        smithay::utils::Rectangle::<i32, smithay::utils::Logical>::from_size((1920, 1080).into())
            .contains_rect(geo),
        "on the first output: {geo:?}"
    );
    // The snapped window is fitted to the first output's right half.
    assert_eq!(c.last_configure(&snapped).size, (948 - 2, 1064 - 32));
    let _ = ws;
    let pointer = f.state.seat.get_pointer().unwrap().current_location();
    assert!(pointer.x < 1920.0, "the pointer came along: {pointer:?}");
}

#[test]
fn the_pointer_stays_on_the_outputs() {
    let f = Fixture::new(&["1920x1080", "1280x720"]);
    let on = |x: f64, y: f64| clamp_to_outputs(&f.state, (x, y).into());
    assert_eq!(on(100.0, 100.0), (100.0, 100.0).into(), "inside: unchanged");
    assert_eq!(on(-50.0, 500.0), (0.0, 500.0).into());
    assert_eq!(on(5000.0, 300.0), (3199.0, 300.0).into());
    // Below the smaller second output: onto its bottom edge, the nearest point.
    assert_eq!(on(2500.0, 900.0), (2500.0, 719.0).into());
}

/// Ctrl+Alt+F*n* switches terminals before any binding: the program never
/// sees F2 and Ctrl+F2's "desktop 2" does not run.
#[test]
fn terminal_switch_keys_are_never_bindings_or_input() {
    let mut f = Fixture::new(&["1920x1080"]);
    let mut c = f.client();
    mapped(&mut f, &mut c);
    keys(&mut f, &[KEY_LEFTCTRL, KEY_LEFTALT, KEY_F2]);
    f.roundtrip(&mut c);
    assert_eq!(f.state.current_desk, 0);
    assert!(
        !c.state.keys.iter().any(|k| k.0 == KEY_F2 - 8),
        "{:?}",
        c.state.keys
    );
}

/// Found in M4: clients were never told their fractional scale, so they drew
/// at the integer scale above and were scaled down (M1: Avalonia at 2 on a
/// 150 % output).
#[test]
fn clients_learn_the_scale_of_their_output() {
    let mut f = Fixture::new(&["1920x1080", "2880x1620*1.5"]);
    let mut c = f.client();
    f.move_pointer(500.0, 500.0);
    let w = c.toplevel(true);
    c.fractional_scale(&w);
    f.roundtrip(&mut c);
    assert_eq!(
        c.preferred_scale(&w),
        Some(120),
        "before mapping: where it will map"
    );
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(&mut c);

    // Moved onto the 150 % output.
    let window = f.window(&w);
    f.state.place(&window, (1920 + 100, 100).into());
    f.state.after_round();
    f.roundtrip(&mut c);
    assert_eq!(c.preferred_scale(&w), Some(180));
}

fn with_settings(outputs: &[&str], text: &str) -> (Fixture, tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("comp/config.toml");
    reika_comp::reika_config::write_atomic(&path, text).unwrap();
    let f = Fixture::with_options(
        outputs,
        reika_comp::Options {
            config: Some(reika_comp::reika_config::Layers {
                paths: vec![path.clone()],
            }),
            ..Default::default()
        },
    );
    (f, dir, path)
}

fn geometry(f: &Fixture, name: &str) -> Option<smithay::utils::Rectangle<i32, smithay::utils::Logical>> {
    let output = f.state.space.outputs().find(|o| o.name() == name)?.clone();
    f.state.space.output_geometry(&output)
}

#[test]
fn output_settings_place_and_scale_outputs() {
    let (f, _dir, _path) = with_settings(
        &["1920x1080", "2560x1440"],
        "[[outputs]]\nmatch = \"HEADLESS-2\"\nposition = [0, 0]\nscale = 1.25\n",
    );
    assert_eq!(
        geometry(&f, "HEADLESS-2"),
        Some(smithay::utils::Rectangle::new((0, 0).into(), (2048, 1152).into()))
    );
    assert_eq!(
        geometry(&f, "HEADLESS-1").map(|g| g.loc),
        Some((2048, 0).into()),
        "the other to its right"
    );
}

#[test]
fn saving_a_scale_reaches_clients_and_refits_windows() {
    let (mut f, _dir, path) = with_settings(&["1920x1080"], "");
    let mut c = f.client();
    let w = c.toplevel(true);
    c.fractional_scale(&w);
    f.roundtrip(&mut c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(&mut c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(&mut c);
    keys(&mut f, &[KEY_LEFTMETA, 103 + 8]); // Meta+Up: maximized
    f.roundtrip(&mut c);
    assert_eq!(c.last_configure(&w).size, (1918, 1048));
    c.ack_and_draw(&w, None, BLUE);
    f.roundtrip(&mut c);

    reika_comp::reika_config::write_atomic(&path, "[[outputs]]\nmatch = \"*\"\nscale = 1.5\n").unwrap();
    assert!(f.pump_until(std::time::Duration::from_secs(5), |s| {
        s.space
            .outputs()
            .next()
            .unwrap()
            .current_scale()
            .fractional_scale()
            == 1.5
    }));
    f.roundtrip(&mut c);
    assert_eq!(geometry(&f, "HEADLESS-1").unwrap().size, (1280, 720).into());
    assert_eq!(c.preferred_scale(&w), Some(180));
    assert_eq!(
        c.last_configure(&w).size,
        (1278, 688),
        "maximized to the new logical size"
    );
}

#[test]
fn turning_an_output_off_and_on() {
    let (mut f, _dir, path) = with_settings(&["1920x1080", "1280x720"], "");
    let mut c = f.client();
    f.move_pointer(1920.0 + 600.0, 300.0);
    let w = mapped(&mut f, &mut c);
    assert!(f.frame_location(&w).unwrap().x >= 1920);

    reika_comp::reika_config::write_atomic(&path, "[[outputs]]\nmatch = \"HEADLESS-2\"\nenabled = false\n")
        .unwrap();
    assert!(
        f.pump_until(std::time::Duration::from_secs(5), |s| s.space.outputs().count()
            == 1)
    );
    assert!(f.frame_location(&w).unwrap().x < 1920, "its window came over");

    reika_comp::reika_config::write_atomic(&path, "").unwrap();
    assert!(
        f.pump_until(std::time::Duration::from_secs(5), |s| s.space.outputs().count()
            == 2)
    );
    assert_eq!(geometry(&f, "HEADLESS-2").map(|g| g.loc), Some((1920, 0).into()));
}

mod tearing {
    use super::*;
    use wayland_protocols::wp::tearing_control::v1::client::wp_tearing_control_v1::PresentationHint;

    fn fullscreen_window(f: &mut Fixture, c: &mut TestClient) -> TestWindow {
        let w = mapped(f, c);
        let window = f.window(&w);
        f.state.fullscreen(&window, None);
        f.roundtrip(c);
        c.ack_and_draw(&w, None, BLUE);
        f.roundtrip(c);
        w
    }

    fn tearing(f: &Fixture) -> bool {
        let output = f.state.space.outputs().next().unwrap().clone();
        f.state.tearing_on(&output)
    }

    /// `wp_tearing_control_v1`: a fullscreen window on top that asked for
    /// `async` lets its output tear, from its next commit.
    #[test]
    fn a_fullscreen_game_asking_to_tear() {
        let mut f = Fixture::new(&["1920x1080"]);
        let mut c = f.client();
        let w = fullscreen_window(&mut f, &mut c);
        let manager = c.tearing_manager();
        let control = manager.get_tearing_control(&w.surface, &c.qh, ());
        control.set_presentation_hint(PresentationHint::Async);
        f.roundtrip(&mut c);
        assert!(!tearing(&f), "double-buffered: not before the commit");
        w.surface.commit();
        f.roundtrip(&mut c);
        assert!(tearing(&f));

        // Not fullscreen any more: no tearing.
        let window = f.window(&w);
        f.state.unfullscreen(&window);
        f.roundtrip(&mut c);
        c.ack_and_draw(&w, Some((400, 300)), BLUE);
        f.roundtrip(&mut c);
        assert!(!tearing(&f));
        f.state.fullscreen(&window, None);
        f.roundtrip(&mut c);
        c.ack_and_draw(&w, None, BLUE);
        f.roundtrip(&mut c);
        assert!(tearing(&f));

        // Destroying the control goes back to the vertical blank.
        control.destroy();
        w.surface.commit();
        f.roundtrip(&mut c);
        assert!(!tearing(&f));
    }

    #[test]
    fn the_setting_turns_tearing_off() {
        let (mut f, _dir, _path) = with_settings(&["1920x1080"], "[windows]\ntearing = false\n");
        let mut c = f.client();
        let w = fullscreen_window(&mut f, &mut c);
        let control = c.tearing_manager().get_tearing_control(&w.surface, &c.qh, ());
        control.set_presentation_hint(PresentationHint::Async);
        w.surface.commit();
        f.roundtrip(&mut c);
        assert!(!tearing(&f));
    }

    #[test]
    fn a_second_tearing_control_is_a_protocol_error() {
        let mut f = Fixture::new(&["1920x1080"]);
        let mut c = f.client();
        let w = mapped(&mut f, &mut c);
        let manager = c.tearing_manager();
        let _first = manager.get_tearing_control(&w.surface, &c.qh, ());
        let _second = manager.get_tearing_control(&w.surface, &c.qh, ());
        c.conn.flush().unwrap();
        f.dispatch();
        let _ = c.queue.prepare_read().map(|g| g.read());
        let error = c.conn.protocol_error().expect("protocol error");
        assert_eq!(error.object_interface, "wp_tearing_control_manager_v1");
    }
}

/// Scripts plug outputs in and out as the hardware does: a new `wl_output`
/// global, or the global gone and the output's panels closed (`closed`),
/// so a panel can follow hot-plug.
#[test]
fn plugging_and_unplugging_reach_clients() {
    let mut f = Fixture::new(&["1920x1080", "1280x720"]);
    let mut c = f.client();
    let outputs = |c: &TestClient| c.state.globals.iter().filter(|g| g.1 == "wl_output").count();
    assert_eq!(outputs(&c), 2);
    // A panel on the second output, where the pointer is.
    f.move_pointer(1920.0 + 640.0, 360.0);
    let panel = c.layer(
        Layer::Top,
        Anchor::Bottom | Anchor::Left | Anchor::Right,
        (0, 44),
        44,
        KeyboardInteractivity::None,
    );
    f.roundtrip(&mut c);
    assert_eq!(c.state.layers[panel.index].size, (1280, 44));
    c.draw_layer(&panel, 0xff80_8080);
    f.roundtrip(&mut c);

    let spec = |s: &str| s.parse::<headless::OutputSpec>().unwrap();
    assert_eq!(
        headless::add_output(&mut f.state, &spec("640x400*1.5"), None).unwrap(),
        "HEADLESS-3"
    );
    f.roundtrip(&mut c);
    assert_eq!(outputs(&c), 3);
    assert_eq!(f.state.space.outputs().count(), 3);
    assert!(!c.state.layers[panel.index].closed);

    assert!(headless::remove_output(&mut f.state, "HEADLESS-2"));
    f.roundtrip(&mut c);
    assert!(
        c.state.layers[panel.index].closed,
        "the panel on the unplugged output is closed"
    );
    assert_eq!(outputs(&c), 2);
    assert!(f.state.space.outputs().all(|o| o.name() != "HEADLESS-2"));
    assert!(!headless::remove_output(&mut f.state, "HEADLESS-2"));

    // The same connector again: a new global under the old name.
    assert!(headless::add_output(&mut f.state, &spec("1280x720"), Some("HEADLESS-1")).is_err());
    assert_eq!(
        headless::add_output(&mut f.state, &spec("1280x720"), Some("HEADLESS-2")).unwrap(),
        "HEADLESS-2"
    );
    f.roundtrip(&mut c);
    assert_eq!(outputs(&c), 3);
}

/// Phase 2 exit test: both monitors went away at once, and the shell asked
/// for a panel on the second just before it heard so. The panel got neither
/// a size nor `closed`, and the shell waited for either all night.
#[test]
fn a_panel_for_an_output_that_just_went_away_is_closed() {
    let mut f = Fixture::new(&["1920x1080", "1280x720"]);
    let mut c = f.client();
    let outputs = c.state.outputs.clone();
    let panel = |c: &mut TestClient, output| {
        c.layer_on(
            Some(output),
            Layer::Top,
            Anchor::Bottom | Anchor::Left | Anchor::Right,
            (0, 44),
            44,
            KeyboardInteractivity::None,
        )
    };

    // One output is left: the panel does not go there unasked.
    assert!(headless::remove_output(&mut f.state, "HEADLESS-1"));
    let first = panel(&mut c, &outputs[0]);
    f.roundtrip(&mut c);
    assert!(c.state.layers[first.index].closed);
    let other = panel(&mut c, &outputs[1]);
    f.roundtrip(&mut c);
    assert!(!c.state.layers[other.index].closed);
    assert_eq!(c.state.layers[other.index].size, (1280, 44));

    // None is left.
    assert!(headless::remove_output(&mut f.state, "HEADLESS-2"));
    let second = panel(&mut c, &outputs[1]);
    f.roundtrip(&mut c);
    assert!(c.state.layers[second.index].closed);
    assert!(c.state.layers[other.index].closed);
}

/// The same for fullscreen: the window takes the output it is on instead.
#[test]
fn fullscreen_on_an_output_that_just_went_away_uses_another() {
    let mut f = Fixture::new(&["1920x1080", "1280x720"]);
    let mut c = f.client();
    let gone = c.state.outputs[1].clone();
    f.move_pointer(400.0, 400.0);
    let w = mapped(&mut f, &mut c);
    assert!(headless::remove_output(&mut f.state, "HEADLESS-2"));

    w.toplevel.set_fullscreen(Some(&gone));
    f.roundtrip(&mut c);
    assert_eq!(c.last_configure(&w).size, (1920, 1080), "shown");

    let new = c.toplevel(true);
    new.toplevel.set_fullscreen(Some(&gone));
    f.roundtrip(&mut c);
    assert_eq!(c.last_configure(&new).size, (1920, 1080), "before it is shown");
}
