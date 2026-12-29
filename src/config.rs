// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The compositor's settings (`resources/config.toml` documents each one),
//! their key bindings, and reloading them when a file changes.

use std::collections::{BTreeMap, HashMap};

use reika_config::{Layers, Loaded, Schema, Watcher};
use serde::Deserialize;
use smithay::{
    input::keyboard::{Keysym, ModifiersState, XkbConfig, xkb},
    reexports::calloop::{Interest, Mode, PostAction, generic::Generic},
};

use crate::state::Reika;

pub const DEFAULTS: &str = include_str!("../resources/config.toml");

pub const SCHEMA: Schema<'static> = Schema {
    defaults: DEFAULTS,
    version: 1,
    free_tables: &["bindings", "privileged"],
};

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    pub version: i64,
    pub appearance: Appearance,
    pub cursor: Cursor,
    pub keyboard: Keyboard,
    pub desktops: Desktops,
    pub windows: Windows,
    pub switcher: Switcher,
    pub night_light: crate::night_light::Settings,
    pub mouse: Pointer,
    pub touchpad: Touchpad,
    pub gestures: Gestures,
    pub touchscreen: Touchscreen,
    pub rules: Vec<Rule>,
    pub outputs: Vec<crate::outputs::OutputRule>,
    pub privileged: crate::privilege::Programs,
    pub session: Session,
    pub bindings: BTreeMap<String, String>,
}

/// A window rule: what to do with matching windows when they first show
/// (`resources/config.toml` explains each key). Unknown keys are errors,
/// so a misspelled rule is not silently ignored.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct Rule {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub desktop: Option<usize>,
    pub position: Option<[i32; 2]>,
    pub size: Option<[i32; 2]>,
    pub maximize: Option<bool>,
    pub fullscreen: Option<bool>,
    pub snap: Option<String>,
}

impl Rule {
    pub fn matches(&self, app_id: &str, title: &str) -> bool {
        self.app_id.as_deref().is_none_or(|p| glob(p, app_id))
            && self.title.as_deref().is_none_or(|p| glob(p, title))
    }

    /// Later rules override earlier ones key by key.
    pub fn merge(&mut self, over: &Rule) {
        macro_rules! take {
            ($($f:ident),*) => { $( if over.$f.is_some() { self.$f = over.$f.clone(); } )* };
        }
        take!(desktop, position, size, maximize, fullscreen, snap);
    }
}

/// Glob matching with `*` (any run) and `?` (one character); case matters.
pub fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Session {
    /// The command that locks the session; empty for none.
    pub locker: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Windows {
    pub gaps: u32,
    pub animations: bool,
    pub tearing: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Switcher {
    pub minimized: bool,
}

/// Settings every pointing device has (`[mouse]`; `[touchpad]` has them too).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Pointer {
    /// -1 to 1; 0 is libinput's default.
    pub speed: f64,
    pub acceleration: Acceleration,
    pub natural_scroll: bool,
    pub left_handed: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Acceleration {
    #[default]
    Adaptive,
    Flat,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Touchpad {
    pub speed: f64,
    pub acceleration: Acceleration,
    pub natural_scroll: bool,
    pub left_handed: bool,
    pub tap: bool,
    pub disable_while_typing: bool,
    pub scroll: ScrollMethod,
    pub click: ClickMethod,
}

impl Touchpad {
    /// The settings it shares with mice.
    pub fn pointer(&self) -> Pointer {
        Pointer {
            speed: self.speed,
            acceleration: self.acceleration,
            natural_scroll: self.natural_scroll,
            left_handed: self.left_handed,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScrollMethod {
    #[default]
    TwoFinger,
    Edge,
    None,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClickMethod {
    /// The touchpad's own default.
    #[default]
    Default,
    Areas,
    Fingers,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Touchscreen {
    /// The output it covers, as `[[outputs]] match` names them; empty: the
    /// laptop panel, else the first output.
    pub output: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Gestures {
    /// Fingers of the horizontal swipe that switches desktops; 0 for none.
    pub desktop_swipe: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Desktops {
    pub count: usize,
    pub names: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Appearance {
    pub theme: String,
    /// Read by Reika's programs (the toolkit's `Appearance`), not here.
    pub han: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Cursor {
    pub theme: String,
    pub size: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Keyboard {
    pub layout: String,
    pub variant: String,
    pub model: String,
    pub options: String,
    pub repeat_delay: i32,
    pub repeat_rate: i32,
}

impl Settings {
    /// The built-in defaults.
    pub fn builtin() -> Settings {
        reika_config::load(&SCHEMA, &Layers::none())
            .expect("built-in settings")
            .value
    }

    /// Loads every layer.
    pub fn load(layers: &Layers) -> Result<Loaded<Settings>, reika_config::Error> {
        reika_config::load::<Settings>(&SCHEMA, layers)
    }

    /// Loads every layer, logging warnings.
    pub fn load_logged(layers: &Layers) -> Result<Settings, reika_config::Error> {
        let Loaded { value, warnings } = Settings::load(layers)?;
        for warning in warnings {
            tracing::warn!("settings: {warning}");
        }
        Ok(value)
    }
}

impl Keyboard {
    pub fn xkb(&self) -> XkbConfig<'_> {
        XkbConfig {
            layout: &self.layout,
            variant: &self.variant,
            model: &self.model,
            options: (!self.options.is_empty()).then(|| self.options.clone()),
            ..Default::default()
        }
    }
}

/// Compositor actions bound to keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// The window switcher: forward or backward, among every window or the
    /// focused app's.
    Switch {
        backward: bool,
        same_app: bool,
    },
    Close,
    Maximize,
    /// Snap to a tile, or maximize (`None`).
    Snap(Option<crate::shell::Snap>),
    /// Opens or closes the shell's menu of snap layouts.
    SnapMenu,
    /// Night light on or off, until the schedule has come to the same.
    NightLight,
    /// Back from a tile or from maximized.
    Restore,
    Minimize,
    Fullscreen,
    Spawn(String),
    /// Move the focused window to the next screen to the right or left.
    MoveToScreen {
        right: bool,
    },
    /// Asks the shell for the launcher; without a shell, runs the command,
    /// if there is one.
    Launcher(Option<String>),
    /// Asks the shell for the overview of the desktops and their windows.
    Overview,
    /// Asks the shell for what was copied lately.
    Clipboard,
    /// The same, also while the session is locked.
    SpawnLocked(String),
    /// Run the locker.
    Lock,
    Quit,
    /// Ctrl+Alt+F*n* (built in, not a setting).
    SwitchVt(i32),
    /// Show a desktop (0-based).
    Desktop(usize),
    /// Show the next or previous desktop (no wrapping).
    DesktopStep {
        forward: bool,
    },
    /// Move the focused window to a desktop (0-based), staying here.
    MoveToDesktop(usize),
    /// Move the focused window to the next or previous desktop, and go with it.
    MoveToDesktopStep {
        forward: bool,
    },
}

impl std::str::FromStr for Action {
    type Err = String;

    /// Parses an action; "none" is not one (see [`Bindings::parse`]).
    fn from_str(s: &str) -> Result<Action, String> {
        let s = s.trim();
        let (name, arg) = s.split_once(char::is_whitespace).unwrap_or((s, ""));
        let arg = arg.trim();
        let switch = |backward, same_app| Action::Switch { backward, same_app };
        let action = match name {
            "switch-next" => switch(false, false),
            "switch-previous" => switch(true, false),
            "switch-app" => switch(false, true),
            "switch-app-previous" => switch(true, true),
            "close" => Action::Close,
            "maximize" => Action::Maximize,
            "restore" => Action::Restore,
            "snap" if arg == "maximize" => return Ok(Action::Snap(None)),
            "snap" => return arg.parse().map(|s| Action::Snap(Some(s))),
            "snap-menu" => Action::SnapMenu,
            "night-light" => Action::NightLight,
            "minimize" => Action::Minimize,
            "fullscreen" => Action::Fullscreen,
            "lock" => Action::Lock,
            "quit" => Action::Quit,
            "desktop-next" => Action::DesktopStep { forward: true },
            "desktop-previous" => Action::DesktopStep { forward: false },
            "move-to-desktop-next" => Action::MoveToDesktopStep { forward: true },
            "move-to-desktop-previous" => Action::MoveToDesktopStep { forward: false },
            "desktop" | "move-to-desktop" => {
                let n: usize = arg
                    .parse()
                    .ok()
                    .filter(|n| (1..=crate::shell::MAX_DESKS).contains(n))
                    .ok_or_else(|| {
                        format!(
                            "{name} needs a desktop number from 1 to {}",
                            crate::shell::MAX_DESKS
                        )
                    })?;
                return Ok(if name == "desktop" {
                    Action::Desktop(n - 1)
                } else {
                    Action::MoveToDesktop(n - 1)
                });
            }
            "move-to-screen" => {
                return match arg {
                    "right" => Ok(Action::MoveToScreen { right: true }),
                    "left" => Ok(Action::MoveToScreen { right: false }),
                    _ => Err("move-to-screen needs left or right".into()),
                };
            }
            "overview" => Action::Overview,
            "clipboard" => Action::Clipboard,
            "launcher" => return Ok(Action::Launcher((!arg.is_empty()).then(|| arg.to_string()))),
            "spawn" | "spawn-locked" if arg.is_empty() => return Err(format!("{name} needs a command")),
            "spawn" => return Ok(Action::Spawn(arg.to_string())),
            "spawn-locked" => return Ok(Action::SpawnLocked(arg.to_string())),
            _ => return Err(format!("unknown action {name:?}")),
        };
        if !arg.is_empty() {
            return Err(format!("{name} takes no argument"));
        }
        Ok(action)
    }
}

/// Modifiers a binding needs: exactly these are held.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

impl From<&ModifiersState> for Mods {
    fn from(m: &ModifiersState) -> Mods {
        Mods {
            ctrl: m.ctrl,
            alt: m.alt,
            shift: m.shift,
            meta: m.logo,
        }
    }
}

/// Key bindings, parsed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bindings {
    keys: HashMap<(Mods, Keysym), Action>,
    /// A tap of Meta.
    pub meta_tap: Option<Action>,
}

impl Bindings {
    /// Parses the `[bindings]` table. Entries that cannot be used are
    /// skipped with a warning; the rest still apply.
    pub fn parse(table: &BTreeMap<String, String>) -> Bindings {
        let mut bindings = Bindings::default();
        let mut removed = Vec::new();
        for (keys, action) in table {
            let action = match action.trim() {
                "none" => None,
                a => match a.parse::<Action>() {
                    Ok(a) => Some(a),
                    Err(e) => {
                        tracing::warn!("settings: binding {keys:?}: {e}; skipped");
                        continue;
                    }
                },
            };
            if keys.trim().eq_ignore_ascii_case("meta") {
                bindings.meta_tap = action;
                continue;
            }
            let combo = match parse_keys(keys) {
                Ok(combo) => combo,
                Err(e) => {
                    tracing::warn!("settings: binding {keys:?}: {e}; skipped");
                    continue;
                }
            };
            match action {
                Some(a) => {
                    if let Some(old) = bindings.keys.insert(combo, a) {
                        tracing::warn!("settings: {keys:?} is bound twice; {old:?} is dropped");
                    }
                }
                None => removed.push(combo),
            }
        }
        // "none" wins over another spelling of the same keys, whatever the order.
        for combo in removed {
            bindings.keys.remove(&combo);
        }
        bindings
    }

    /// The action for a key with these modifiers held. `sym` is the key's
    /// symbol on a Latin layout, without modifiers.
    pub fn get(&self, mods: Mods, sym: Keysym) -> Option<&Action> {
        self.keys.get(&(mods, sym))
    }
}

/// Parses "Ctrl+Alt+BackSpace".
fn parse_keys(text: &str) -> Result<(Mods, Keysym), String> {
    let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
    let key = parts.pop().filter(|k| !k.is_empty()).ok_or("no key")?;
    let mut mods = Mods::default();
    for part in parts {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods.ctrl = true,
            "alt" => mods.alt = true,
            "shift" => mods.shift = true,
            "meta" | "super" | "logo" => mods.meta = true,
            _ => return Err(format!("unknown modifier {part:?}")),
        }
    }
    let sym = xkb::keysym_from_name(key, xkb::KEYSYM_CASE_INSENSITIVE);
    if sym.raw() == xkb::keysyms::KEY_NoSymbol {
        return Err(format!("unknown key {key:?}"));
    }
    Ok((mods, sym))
}

impl Reika {
    /// Watches the settings files and reloads them when they change.
    pub fn watch_settings(&mut self) {
        let watcher = match Watcher::new(&self.config_layers) {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!("settings will not reload on change: {e}");
                return;
            }
        };
        let source = Generic::new(watcher, Interest::READ, Mode::Level);
        let inserted = self.loop_handle.insert_source(source, |_, watcher, state| {
            // Safety: the watcher is not dropped while the source exists.
            if unsafe { watcher.get_mut() }.changed() {
                state.reload_settings();
            }
            Ok(PostAction::Continue)
        });
        if let Err(e) = inserted {
            tracing::warn!("settings will not reload on change: {e}");
        }
    }

    /// Loads the settings again; on an error the current ones stay. One
    /// save can be reported more than once; each result is logged once.
    pub fn reload_settings(&mut self) {
        match Settings::load(&self.config_layers) {
            Ok(loaded) => {
                self.settings_error = None;
                if loaded.value == self.settings {
                    return;
                }
                for warning in loaded.warnings {
                    tracing::warn!("settings: {warning}");
                }
                tracing::info!("settings changed; applying");
                self.apply_settings(loaded.value);
            }
            Err(e) => {
                let message = e.to_string();
                if self.settings_error.as_ref() != Some(&message) {
                    tracing::error!("settings: {message}; keeping the settings in effect");
                    self.settings_error = Some(message);
                }
            }
        }
    }

    /// Applies changed settings without a restart. Command-line options
    /// still win.
    pub fn apply_settings(&mut self, settings: Settings) {
        let old_theme = self.theme_id();
        let old = std::mem::replace(&mut self.settings, settings);
        let new = &self.settings.clone();
        self.bindings = Bindings::parse(&new.bindings);

        // Compared as asked for: a missing theme loads the fallback, whose ID differs.
        if self.theme_id() != old_theme {
            self.set_theme(crate::theme::Theme::load(
                &self.theme_id(),
                self.options.theme_dir.as_deref(),
            ));
        }
        if old.cursor != new.cursor {
            let (theme, size) = self.cursor_setting();
            *self.cursors.borrow_mut() =
                crate::cursor::Cursors::new(theme, size, self.options.cursor_path.clone());
            self.needs_redraw = true;
            self.report_cursors();
        }
        if old.windows.gaps != new.windows.gaps {
            let tiled: Vec<_> = self
                .space
                .elements()
                .filter(|w| w.data().snap.is_some())
                .cloned()
                .collect();
            for window in tiled {
                self.refit(&window);
            }
        }
        if old.night_light != new.night_light {
            self.night_light_changed(&old.night_light);
        }
        if old.outputs != new.outputs {
            self.reconfigure_outputs();
        }
        if old.desktops != new.desktops {
            self.set_desktops(new.desktops.count, &new.desktops.names);
        }
        if old.mouse != new.mouse || old.touchpad != new.touchpad {
            self.backend.configure_input_devices(new);
        }
        let keyboard = self.seat.get_keyboard().expect("keyboard");
        if old.keyboard.repeat_delay != new.keyboard.repeat_delay
            || old.keyboard.repeat_rate != new.keyboard.repeat_rate
        {
            keyboard.change_repeat_info(new.keyboard.repeat_rate, new.keyboard.repeat_delay);
        }
        let keymap = |k: &Keyboard| {
            (
                k.layout.clone(),
                k.variant.clone(),
                k.model.clone(),
                k.options.clone(),
            )
        };
        if keymap(&old.keyboard) != keymap(&new.keyboard) {
            let settings = self.keyboard_setting();
            if let Err(e) = keyboard.set_xkb_config(self, settings.xkb()) {
                tracing::error!(
                    ?settings,
                    "settings: keyboard layout: {e:?}; keeping the current one"
                );
            }
        }
    }

    /// The theme ID in effect.
    pub fn theme_id(&self) -> String {
        self.options
            .theme
            .clone()
            .unwrap_or_else(|| self.settings.appearance.theme.clone())
    }

    /// Cursor theme and size in effect (`None`: environment, then default).
    pub fn cursor_setting(&self) -> (Option<String>, Option<u32>) {
        let c = &self.settings.cursor;
        (
            self.options
                .cursor_theme
                .clone()
                .or((!c.theme.is_empty()).then(|| c.theme.clone())),
            self.options.cursor_size.or((c.size > 0).then_some(c.size)),
        )
    }

    /// Keyboard settings in effect.
    pub fn keyboard_setting(&self) -> Keyboard {
        let mut k = self.settings.keyboard.clone();
        // Unset in the settings: the system's keyboard (as GNOME and KDE take
        // it), unless XKB_DEFAULT_* says otherwise (a console login sets
        // neither, so xkb fell back to US on the first console runs).
        let env_set = [
            "XKB_DEFAULT_LAYOUT",
            "XKB_DEFAULT_MODEL",
            "XKB_DEFAULT_VARIANT",
            "XKB_DEFAULT_OPTIONS",
        ]
        .iter()
        .any(|v| std::env::var_os(v).is_some_and(|v| !v.is_empty()));
        if k.layout.is_empty() && !env_set && self.options.system_keyboard {
            let system = system_keyboard();
            if let Some(system) = system {
                tracing::info!(?system, "keyboard from the system settings");
                k.layout = system.layout;
                if k.model.is_empty() {
                    k.model = system.model;
                }
                if k.variant.is_empty() {
                    k.variant = system.variant;
                }
                if k.options.is_empty() {
                    k.options = system.options;
                }
            }
        }
        if !self.options.xkb_layout.is_empty() {
            k.layout = self.options.xkb_layout.clone();
        }
        if !self.options.xkb_model.is_empty() {
            k.model = self.options.xkb_model.clone();
        }
        k
    }
}

/// The system keyboard as systemd-localed keeps it: `XKB*` in
/// `/etc/vconsole.conf` (newer systemd), else `/etc/X11/xorg.conf.d/00-keyboard.conf`,
/// else the console keymap through systemd's `kbd-model-map`.
pub fn system_keyboard() -> Option<Keyboard> {
    let read = |p: &str| std::fs::read_to_string(p).ok();
    let vconsole = read("/etc/vconsole.conf");
    vconsole
        .as_deref()
        .and_then(keyboard_from_vconsole)
        .or_else(|| {
            read("/etc/X11/xorg.conf.d/00-keyboard.conf")
                .as_deref()
                .and_then(keyboard_from_xorg)
        })
        .or_else(|| {
            let keymap = vconsole.as_deref().and_then(|v| shell_var(v, "KEYMAP"))?;
            keyboard_from_model_map(&read("/usr/share/systemd/kbd-model-map")?, &keymap)
        })
}

/// `NAME=value` or `NAME="value"` in a shell-style file.
fn shell_var(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.trim().split_once('=')?;
        (k.trim() == name).then(|| v.trim().trim_matches('"').trim_matches('\'').to_string())
    })
}

fn keyboard_from_vconsole(text: &str) -> Option<Keyboard> {
    let layout = shell_var(text, "XKBLAYOUT").filter(|l| !l.is_empty())?;
    Some(Keyboard {
        layout,
        model: shell_var(text, "XKBMODEL").unwrap_or_default(),
        variant: shell_var(text, "XKBVARIANT").unwrap_or_default(),
        options: shell_var(text, "XKBOPTIONS").unwrap_or_default(),
        ..Default::default()
    })
}

fn keyboard_from_xorg(text: &str) -> Option<Keyboard> {
    let option = |name: &str| {
        text.lines().find_map(|l| {
            let rest = l.trim().strip_prefix("Option")?.trim();
            let mut parts = rest.split('"').filter(|p| !p.trim().is_empty());
            (parts.next()? == name).then(|| parts.next().unwrap_or_default().to_string())
        })
    };
    Some(Keyboard {
        layout: option("XkbLayout").filter(|l| !l.is_empty())?,
        model: option("XkbModel").unwrap_or_default(),
        variant: option("XkbVariant").unwrap_or_default(),
        options: option("XkbOptions").unwrap_or_default(),
        ..Default::default()
    })
}

/// A console keymap's xkb equivalent (columns: console layout, xkb layout,
/// model, variant, options; `-` for none).
fn keyboard_from_model_map(map: &str, keymap: &str) -> Option<Keyboard> {
    let fields: Vec<&str> = map
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        .find(|f| f.first() == Some(&keymap))?
        .into_iter()
        .collect();
    let field = |i: usize| fields.get(i).filter(|f| **f != "-").unwrap_or(&"").to_string();
    Some(Keyboard {
        layout: field(1),
        model: field(2),
        variant: field(3),
        options: field(4),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_keyboard_files() {
        let vconsole =
            "# comment\nKEYMAP=jp106\nXKBLAYOUT=jp\nXKBMODEL=jp106\nXKBOPTIONS=terminate:ctrl_alt_bksp\n";
        let k = keyboard_from_vconsole(vconsole).unwrap();
        assert_eq!((k.layout.as_str(), k.model.as_str()), ("jp", "jp106"));
        assert_eq!(k.options, "terminate:ctrl_alt_bksp");
        assert!(
            keyboard_from_vconsole("KEYMAP=jp106\n").is_none(),
            "older systemd: no XKB keys"
        );

        let xorg = "Section \"InputClass\"\n        Identifier \"system-keyboard\"\n        Option \"XkbLayout\" \"us,jp\"\n        Option \"XkbOptions\" \"grp:alt_shift_toggle\"\nEndSection\n";
        let k = keyboard_from_xorg(xorg).unwrap();
        assert_eq!((k.layout.as_str(), k.model.as_str()), ("us,jp", ""));
        assert_eq!(k.options, "grp:alt_shift_toggle");

        let map = "# Generated\nus\t\t\tus\tpc105\t\t-\t\t\tterminate:ctrl_alt_bksp\njp106\t\t\tjp\tjp106\t\t-\t\tterminate:ctrl_alt_bksp\n";
        let k = keyboard_from_model_map(map, "jp106").unwrap();
        assert_eq!(
            (k.layout.as_str(), k.model.as_str(), k.variant.as_str()),
            ("jp", "jp106", "")
        );
        assert!(keyboard_from_model_map(map, "de").is_none());
    }

    #[test]
    fn builtin_defaults_load_and_bind() {
        let s = Settings::builtin();
        assert_eq!(s.appearance.theme, "night");
        assert_eq!(s.keyboard.repeat_rate, 25);
        let b = Bindings::parse(&s.bindings);
        let alt = Mods {
            alt: true,
            ..Default::default()
        };
        assert_eq!(
            b.get(alt, Keysym::Tab),
            Some(&Action::Switch {
                backward: false,
                same_app: false
            })
        );
        assert_eq!(b.get(alt, Keysym::F4), Some(&Action::Close));
        let meta = Mods {
            meta: true,
            ..Default::default()
        };
        assert_eq!(b.get(meta, Keysym::w), Some(&Action::Overview));
        assert_eq!(b.get(meta, Keysym::v), Some(&Action::Clipboard));
        assert_eq!(b.get(meta, Keysym::z), Some(&Action::SnapMenu));
        // A tap of Meta asks the shell for the launcher.
        assert_eq!(b.meta_tap, Some(Action::Launcher(None)));
        // The power key asks the shell for its power prompt, but not while locked.
        assert_eq!(
            b.get(Mods::default(), Keysym::XF86_PowerOff),
            Some(&Action::Spawn(
                "/usr/lib/reika-shell/reika-shell --power-key".into()
            ))
        );
        // Reika's lock screen locks, else swaylock; it may lock.
        assert!(s.session.locker.contains("exec /usr/lib/reika-shell/reika-lock;"));
        assert!(s.session.locker.contains("exec swaylock -f;"));
        assert!(DEFAULTS.contains("\n\"/usr/lib/reika-shell/reika-lock\" = [\"lock\"]\n"));
        // Every built-in binding parses (the tap is not a key).
        assert_eq!(b.keys.len() + 1, s.bindings.len());
    }

    /// Every key in the defaults is a setting the compositor reads (a key
    /// under the wrong table would be ignored without a word).
    #[test]
    fn the_defaults_file_has_only_known_keys() {
        let table: toml::Table = toml::from_str(DEFAULTS).unwrap();
        let keys = |t: &toml::Table| t.keys().cloned().collect::<Vec<_>>();
        assert_eq!(
            keys(&table),
            [
                "appearance",
                "bindings",
                "cursor",
                "desktops",
                "gestures",
                "keyboard",
                "mouse",
                "night-light",
                "outputs",
                "privileged",
                "rules",
                "session",
                "switcher",
                "touchpad",
                "touchscreen",
                "version",
                "windows"
            ]
        );
        let sub = |name: &str| keys(table[name].as_table().unwrap());
        assert_eq!(sub("appearance"), ["han", "theme"]);
        assert_eq!(sub("cursor"), ["size", "theme"]);
        assert_eq!(sub("desktops"), ["count", "names"]);
        assert_eq!(
            sub("night-light"),
            ["enabled", "from", "schedule", "temperature", "to"]
        );
        assert_eq!(
            sub("keyboard"),
            [
                "layout",
                "model",
                "options",
                "repeat-delay",
                "repeat-rate",
                "variant"
            ]
        );
        assert_eq!(sub("session"), ["locker"]);
        assert_eq!(sub("switcher"), ["minimized"]);
        assert_eq!(sub("windows"), ["animations", "gaps", "tearing"]);
        let pointer = ["acceleration", "left-handed", "natural-scroll", "speed"];
        assert_eq!(sub("mouse"), pointer);
        assert_eq!(
            sub("touchpad"),
            [
                "acceleration",
                "click",
                "disable-while-typing",
                "left-handed",
                "natural-scroll",
                "scroll",
                "speed",
                "tap"
            ]
        );
        assert_eq!(sub("gestures"), ["desktop-swipe"]);
        assert_eq!(sub("touchscreen"), ["output"]);
    }

    #[test]
    fn globs() {
        assert!(glob("org.kde.*", "org.kde.kcalc"));
        assert!(glob("*Steam*", "Friends - Steam - x"));
        assert!(glob("a?c", "abc"));
        assert!(!glob("a?c", "ac"));
        assert!(!glob("kcalc", "org.kde.kcalc"), "whole names, not substrings");
        assert!(glob("*", ""));
    }

    #[test]
    fn rules_merge_in_order() {
        let a = Rule {
            app_id: Some("x".into()),
            desktop: Some(2),
            size: Some([800, 600]),
            ..Default::default()
        };
        let b = Rule {
            desktop: Some(3),
            ..Default::default()
        };
        let mut merged = Rule::default();
        merged.merge(&a);
        merged.merge(&b);
        assert_eq!((merged.desktop, merged.size), (Some(3), Some([800, 600])));
        assert!(a.matches("x", "anything") && !a.matches("y", "anything"));
        assert!(
            b.matches("y", "z"),
            "a rule without patterns matches every window"
        );
    }

    #[test]
    fn binding_syntax() {
        let table: BTreeMap<String, String> = [
            ("ctrl+SHIFT+q", "close"),
            ("Meta", "spawn fuzzel --dmenu"),
            ("Meta+A", "maximize"),
            ("Alt+F4", "none"),
            ("Hyper+x", "close"),
            ("Ctrl+NoSuchKey", "close"),
            ("Ctrl+x", "dance"),
            ("Ctrl+y", "close now"),
            ("Ctrl+z", "spawn-locked"),
            ("XF86AudioStop", "spawn-locked playerctl stop"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let b = Bindings::parse(&table);
        let m = |ctrl, shift, meta| Mods {
            ctrl,
            alt: false,
            shift,
            meta,
        };
        assert_eq!(b.get(m(true, true, false), Keysym::q), Some(&Action::Close));
        assert_eq!(
            b.get(m(false, false, true), Keysym::a),
            Some(&Action::Maximize),
            "letters fold"
        );
        assert_eq!(b.meta_tap, Some(Action::Spawn("fuzzel --dmenu".into())));
        assert_eq!(
            b.get(m(false, false, false), Keysym::XF86_AudioStop),
            Some(&Action::SpawnLocked("playerctl stop".into()))
        );
        assert_eq!(b.keys.len(), 3, "bad entries skipped: {b:?}");
    }
}
