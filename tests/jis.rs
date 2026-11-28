// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Phase 1 M5: Japanese (JIS) keyboards. The keys only JIS keyboards have
//! reach programs, can be bound, and the usual bindings keep working with
//! the `jp` layout.

mod common;

use common::*;
use reika_comp::{
    Options,
    reika_config::{Layers, write_atomic},
};
use smithay::backend::input::KeyState;

const BLUE: u32 = 0xff33_6699;

/// Evdev codes plus 8 (xkb keycodes).
const KEY_LEFTCTRL: u32 = 29 + 8;
const KEY_LEFTMETA: u32 = 125 + 8;
const KEY_F1: u32 = 59 + 8;
const KEY_F2: u32 = 60 + 8;
const KEY_F4: u32 = 62 + 8;
/// 半角/全角 (where grave is on other keyboards).
const KEY_ZENKAKUHANKAKU: u32 = 41 + 8;
/// ろ (backslash and underscore).
const KEY_RO: u32 = 89 + 8;
const KEY_HENKAN: u32 = 92 + 8;
/// カタカナ/ひらがな
const KEY_KATAKANAHIRAGANA: u32 = 93 + 8;
const KEY_MUHENKAN: u32 = 94 + 8;
/// ¥ (backslash and bar).
const KEY_YEN: u32 = 124 + 8;

const JIS_KEYS: [u32; 6] = [
    KEY_ZENKAKUHANKAKU,
    KEY_RO,
    KEY_HENKAN,
    KEY_KATAKANAHIRAGANA,
    KEY_MUHENKAN,
    KEY_YEN,
];

fn jis(extra: &str) -> (Fixture, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("comp/config.toml");
    let text = format!("[keyboard]\nlayout = \"jp\"\nmodel = \"jp106\"\n{extra}");
    write_atomic(&path, &text).unwrap();
    let f = Fixture::with_options(
        &["1920x1080"],
        Options {
            config: Some(Layers { paths: vec![path] }),
            ..Default::default()
        },
    );
    (f, dir)
}

fn mapped(f: &mut Fixture, c: &mut TestClient) -> TestWindow {
    let w = c.toplevel(true);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    c.ack_and_draw(&w, Some((400, 300)), BLUE);
    f.roundtrip(c);
    w
}

#[test]
fn programs_get_the_jp_keymap_and_every_jis_key() {
    let (mut f, _dir) = jis("");
    let mut c = f.client();
    let _w = mapped(&mut f, &mut c);
    let keymap = c.keymap_text();
    assert!(keymap.contains("name[1]=\"Japanese\""), "the jp layout");
    // Shift+2 is " on JIS (@ elsewhere), and ろ is backslash and underscore.
    // (libxkbcommon writes keysyms as numbers or, before 1.8, as names.)
    let key = |name: &str, syms: [&str; 2], names: [&str; 2]| {
        let line = keymap
            .lines()
            .find(|l| l.trim_start().starts_with(&format!("key <{name}>")))
            .unwrap_or_else(|| panic!("no key <{name}>"));
        let line: String = line.split_whitespace().collect();
        let has = |s: [&str; 2]| line.contains(&format!("[{},{}]", s[0], s[1]));
        assert!(has(syms) || has(names), "{line}");
    };
    key("AE02", ["0x32", "0x22"], ["2", "quotedbl"]);
    key("AB11", ["0x5c", "0x5f"], ["backslash", "underscore"]);

    c.state.keys.clear();
    for key in JIS_KEYS {
        f.tap(key);
    }
    f.roundtrip(&mut c);
    let expected: Vec<_> = JIS_KEYS
        .iter()
        .flat_map(|&k| [(k - 8, true), (k - 8, false)])
        .collect();
    assert_eq!(
        c.state.keys, expected,
        "each pressed and released once, none taken"
    );
}

#[test]
fn the_usual_bindings_work_with_the_jp_layout() {
    let (mut f, _dir) = jis("");
    let mut c = f.client();
    let w = mapped(&mut f, &mut c);

    f.key(KEY_LEFTCTRL, KeyState::Pressed);
    f.tap(KEY_F2);
    f.key(KEY_LEFTCTRL, KeyState::Released);
    assert_eq!(f.state.current_desk, 1, "Ctrl+F2");
    f.key(KEY_LEFTCTRL, KeyState::Pressed);
    f.tap(KEY_F1);
    f.key(KEY_LEFTCTRL, KeyState::Released);
    assert_eq!(f.state.current_desk, 0, "Ctrl+F1");

    f.key(KEY_LEFTALT, KeyState::Pressed);
    f.tap(KEY_F4);
    f.key(KEY_LEFTALT, KeyState::Released);
    f.roundtrip(&mut c);
    assert!(c.state.windows[w.index].closed, "Alt+F4");
}

#[test]
fn jis_keys_can_be_bound() {
    let (mut f, _dir) =
        jis("[bindings]\n\"Meta+Henkan\" = \"desktop-next\"\n\"Meta+Muhenkan\" = \"desktop-previous\"\n");
    let mut c = f.client();
    let _w = mapped(&mut f, &mut c);
    c.state.keys.clear();
    f.key(KEY_LEFTMETA, KeyState::Pressed);
    f.tap(KEY_HENKAN);
    f.key(KEY_LEFTMETA, KeyState::Released);
    assert_eq!(f.state.current_desk, 1);
    f.key(KEY_LEFTMETA, KeyState::Pressed);
    f.tap(KEY_MUHENKAN);
    f.key(KEY_LEFTMETA, KeyState::Released);
    assert_eq!(f.state.current_desk, 0);
    f.roundtrip(&mut c);
    assert!(
        !c.state
            .keys
            .iter()
            .any(|k| k.0 == KEY_HENKAN - 8 || k.0 == KEY_MUHENKAN - 8),
        "bound keys stay with the compositor"
    );
    // Unbound, Henkan goes to the program (the input method converts with it).
    f.tap(KEY_HENKAN);
    f.roundtrip(&mut c);
    assert!(c.state.keys.contains(&(KEY_HENKAN - 8, true)));
}
