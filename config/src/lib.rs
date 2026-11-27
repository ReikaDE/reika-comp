// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: MIT

//! Layered TOML settings for Reika DE components.
//!
//! A component's settings come from three layers, each overriding the one
//! below key by key:
//!
//! 1. built-in defaults, a commented TOML file compiled into the component,
//!    so the documentation of every setting cannot drift from the code;
//! 2. the system file, `/usr/share/reika/<component>/<file>`, for
//!    distribution overrides (never a full copy of the defaults: an old copy
//!    would override newer built-ins);
//! 3. the user file, `$XDG_CONFIG_HOME/reika/<component>/<file>`
//!    (`$REIKA_CONFIG_DIR/<component>/<file>` when that is set).
//!
//! Tables merge key by key; any other value, arrays included, replaces the
//! one below. Each file may carry a `version`; a file newer than the
//! component is an error, an older one and keys the defaults do not have
//! are warnings. Errors carry the file, line, and column, and a caller keeps
//! its previous settings when loading fails.
//!
//! [`Watcher`] reports changes to any layer through inotify; it watches the
//! directories too, so files that are created later or replaced by a rename
//! (as editors save) are seen.

use std::{
    fmt,
    io::{self, Write},
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::{Path, PathBuf},
};

use rustix::fs::inotify;
use serde::de::DeserializeOwned;
use toml::{Table, Value};

/// The files a component's settings are read from, lowest layer first
/// (above the built-in defaults). Missing files are skipped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Layers {
    pub paths: Vec<PathBuf>,
}

impl Layers {
    /// The system and user files of a component.
    pub fn standard(component: &str, file: &str) -> Layers {
        let system = Path::new("/usr/share/reika").join(component).join(file);
        let user = user_dir().map(|d| d.join(component).join(file));
        Layers {
            paths: std::iter::once(system).chain(user).collect(),
        }
    }

    /// Only the built-in defaults.
    pub fn none() -> Layers {
        Layers::default()
    }
}

/// `$REIKA_CONFIG_DIR`, else `$XDG_CONFIG_HOME/reika`, else `~/.config/reika`.
pub fn user_dir() -> Option<PathBuf> {
    let var = |name| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(dir) = var("REIKA_CONFIG_DIR") {
        return Some(dir);
    }
    var("XDG_CONFIG_HOME")
        .or_else(|| var("HOME").map(|h| h.join(".config")))
        .map(|d| d.join("reika"))
}

/// What a component's settings look like.
#[derive(Debug, Clone, Copy)]
pub struct Schema<'a> {
    /// The built-in defaults (TOML).
    pub defaults: &'a str,
    /// The current schema version.
    pub version: i64,
    /// Tables whose keys are free (for example key bindings), by dotted path.
    pub free_tables: &'a [&'a str],
}

/// Settings and the warnings found while loading them.
#[derive(Debug, Clone)]
pub struct Loaded<T> {
    pub value: T,
    pub warnings: Vec<String>,
}

/// A layer that could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// `None` for the built-in defaults.
    pub path: Option<PathBuf>,
    /// 1-based line and column, when known.
    pub position: Option<(usize, usize)>,
    pub message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(f, "{}", path.display())?,
            None => write!(f, "built-in defaults")?,
        }
        if let Some((line, column)) = self.position {
            write!(f, ":{line}:{column}")?;
        }
        write!(f, ": {}", self.message)
    }
}

impl std::error::Error for Error {}

/// Loads the settings from the defaults and every layer.
///
/// `T` must accept a partial file (`#[serde(default)]` on every struct), so
/// each layer is checked against it on its own and errors point into the
/// file that has them.
pub fn load<T: DeserializeOwned>(schema: &Schema<'_>, layers: &Layers) -> Result<Loaded<T>, Error> {
    let defaults = parse::<T>(None, schema.defaults)?;
    let mut merged = defaults.clone();
    let mut warnings = Vec::new();
    for path in &layers.paths {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(Error {
                    path: Some(path.clone()),
                    position: None,
                    message: e.to_string(),
                });
            }
        };
        let table = parse::<T>(Some(path), &text)?;
        match table.get("version").and_then(Value::as_integer) {
            Some(v) if v > schema.version => {
                return Err(Error {
                    path: Some(path.clone()),
                    position: None,
                    message: format!(
                        "written for settings version {v}; this version understands up to {}",
                        schema.version
                    ),
                });
            }
            Some(v) if v < schema.version => warnings.push(format!(
                "{}: written for settings version {v} (current {}); check it against the defaults",
                path.display(),
                schema.version
            )),
            _ => {}
        }
        for key in unknown_keys(&table, &defaults, "", schema.free_tables) {
            warnings.push(format!("{}: unknown setting `{key}`, ignored", path.display()));
        }
        merge(&mut merged, table);
    }
    let value = T::deserialize(Value::Table(merged)).map_err(|e| Error {
        path: None,
        position: None,
        message: format!("merged settings: {}", e.message()),
    })?;
    Ok(Loaded { value, warnings })
}

/// Parses one layer, checking it against `T`.
fn parse<T: DeserializeOwned>(path: Option<&Path>, text: &str) -> Result<Table, Error> {
    let error = |e: toml::de::Error| Error {
        path: path.map(Path::to_path_buf),
        position: e.span().map(|s| line_column(text, s.start)),
        message: e.message().trim_end().to_string(),
    };
    let table: Table = toml::from_str(text).map_err(error)?;
    toml::from_str::<T>(text).map_err(error)?;
    Ok(table)
}

fn line_column(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..offset.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, column)
}

/// Overrides `base` with `over`, key by key through tables.
pub fn merge(base: &mut Table, over: Table) {
    for (key, value) in over {
        match (base.get_mut(&key), value) {
            (Some(Value::Table(b)), Value::Table(o)) => merge(b, o),
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

/// Keys of `layer` that `defaults` does not have, outside free tables.
fn unknown_keys(layer: &Table, defaults: &Table, prefix: &str, free: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    for (key, value) in layer {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match (defaults.get(key), value) {
            (None, _) if key == "version" && prefix.is_empty() => {}
            (None, _) => found.push(path),
            (Some(Value::Table(d)), Value::Table(l)) if !free.contains(&path.as_str()) => {
                found.extend(unknown_keys(l, d, &path, free));
            }
            _ => {}
        }
    }
    found
}

/// Writes a file atomically: a temporary file next to it, then a rename.
pub fn write_atomic(path: &Path, contents: &str) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// Change notification for every layer of a component.
///
/// Poll the descriptor (it is non-blocking) and call [`Watcher::changed`]
/// when it is readable. Reports may be spurious (another file in a watched
/// directory changed); compare the loaded settings before acting on them.
#[derive(Debug)]
pub struct Watcher {
    fd: OwnedFd,
    paths: Vec<PathBuf>,
}

impl Watcher {
    pub fn new(layers: &Layers) -> io::Result<Watcher> {
        let fd = inotify::init(inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK)?;
        let watcher = Watcher {
            fd,
            paths: layers.paths.clone(),
        };
        watcher.watch();
        Ok(watcher)
    }

    /// Watches each file (following symbolic links) and the closest
    /// existing directory on its path.
    fn watch(&self) {
        use inotify::WatchFlags as W;
        let dir_flags = W::CREATE | W::DELETE | W::MOVED_TO | W::MOVED_FROM | W::CLOSE_WRITE | W::MODIFY;
        for path in &self.paths {
            let _ = inotify::add_watch(&self.fd, path, W::CLOSE_WRITE | W::MODIFY | W::DELETE_SELF);
            let mut dir = path.parent();
            while let Some(d) = dir {
                if inotify::add_watch(&self.fd, d, dir_flags).is_ok() {
                    break;
                }
                dir = d.parent();
            }
        }
    }

    /// Drains pending events; true if there were any. Watches are renewed,
    /// so directories and files created since are covered.
    pub fn changed(&mut self) -> bool {
        let mut buf = [0u8; 4096];
        let mut any = false;
        loop {
            match rustix::io::read(&self.fd, &mut buf) {
                Ok(0) => break,
                Ok(_) => any = true,
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => break,
            }
        }
        if any {
            self.watch();
        }
        any
    }
}

impl AsFd for Watcher {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::collections::BTreeMap;

    #[derive(Debug, Default, Deserialize, PartialEq)]
    #[serde(default, rename_all = "kebab-case")]
    struct Settings {
        version: i64,
        look: Look,
        keys: BTreeMap<String, String>,
        rules: Vec<Rule>,
    }

    #[derive(Debug, Default, Deserialize, PartialEq)]
    #[serde(default, rename_all = "kebab-case")]
    struct Look {
        theme: String,
        gap: u32,
        buttons: Vec<String>,
    }

    #[derive(Debug, Default, Deserialize, PartialEq)]
    #[serde(default)]
    struct Rule {
        app: String,
    }

    const DEFAULTS: &str = r#"
version = 2
rules = []
[look]
theme = "night"
gap = 8
buttons = ["minimize", "maximize", "close"]
[keys]
"Alt+Tab" = "switch"
"Alt+F4" = "close"
"#;

    fn schema() -> Schema<'static> {
        Schema {
            defaults: DEFAULTS,
            version: 2,
            free_tables: &["keys"],
        }
    }

    struct Dir(tempfile::TempDir);

    impl Dir {
        fn new() -> Dir {
            Dir(tempfile::tempdir().unwrap())
        }
        fn file(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.path().join(name);
            std::fs::write(&path, text).unwrap();
            path
        }
    }

    #[test]
    fn defaults_alone() {
        let loaded = load::<Settings>(&schema(), &Layers::none()).unwrap();
        assert_eq!(loaded.value.look.theme, "night");
        assert_eq!(loaded.value.keys.len(), 2);
        assert!(loaded.warnings.is_empty());
    }

    #[test]
    fn layers_override_key_by_key() {
        let dir = Dir::new();
        let system = dir.file("system.toml", "[look]\ngap = 4\n");
        let user = dir.file(
            "user.toml",
            "[look]\ntheme = \"smog\"\nbuttons = [\"close\"]\n[keys]\n\"Alt+F4\" = \"none\"\n\"Meta+Q\" = \"close\"\n",
        );
        let missing = dir.0.path().join("missing.toml");
        let layers = Layers {
            paths: vec![system, missing, user],
        };
        let s = load::<Settings>(&schema(), &layers).unwrap().value;
        assert_eq!(s.look.theme, "smog", "user layer");
        assert_eq!(s.look.gap, 4, "system layer, not overridden by the user");
        assert_eq!(s.look.buttons, ["close"], "arrays replace");
        assert_eq!(s.keys["Alt+Tab"], "switch", "built-in key kept");
        assert_eq!(s.keys["Alt+F4"], "none");
        assert_eq!(s.keys["Meta+Q"], "close");
    }

    #[test]
    fn syntax_errors_have_their_location() {
        let dir = Dir::new();
        let user = dir.file("user.toml", "[look]\ntheme = \"smog\"\ngap = = 3\n");
        let e = load::<Settings>(
            &schema(),
            &Layers {
                paths: vec![user.clone()],
            },
        )
        .unwrap_err();
        assert_eq!(e.path.as_deref(), Some(user.as_path()));
        assert_eq!(e.position.map(|p| p.0), Some(3), "{e}");
        assert!(
            e.to_string().starts_with(&format!("{}:3:", user.display())),
            "{e}"
        );
    }

    #[test]
    fn type_errors_have_their_location() {
        let dir = Dir::new();
        let user = dir.file("user.toml", "[look]\n\ngap = \"wide\"\n");
        let e = load::<Settings>(&schema(), &Layers { paths: vec![user] }).unwrap_err();
        assert_eq!(e.position.map(|p| p.0), Some(3), "{e}");
    }

    #[test]
    fn unknown_keys_and_old_versions_warn() {
        let dir = Dir::new();
        let user = dir.file(
            "user.toml",
            "version = 1\n[look]\ncolour = \"red\"\n[keys]\n\"Meta+X\" = \"close\"\n[extra]\na = 1\n",
        );
        let loaded = load::<Settings>(&schema(), &Layers { paths: vec![user] }).unwrap();
        let w = loaded.warnings.join("\n");
        assert!(w.contains("settings version 1"), "{w}");
        assert!(w.contains("`look.colour`"), "{w}");
        assert!(w.contains("`extra`"), "{w}");
        assert!(!w.contains("Meta+X"), "free table: {w}");
    }

    #[test]
    fn newer_versions_are_errors() {
        let dir = Dir::new();
        let user = dir.file("user.toml", "version = 3\n");
        assert!(load::<Settings>(&schema(), &Layers { paths: vec![user] }).is_err());
    }

    #[test]
    fn watcher_sees_files_created_and_replaced() {
        let dir = Dir::new();
        let path = dir.0.path().join("reika/comp/config.toml");
        let mut watcher = Watcher::new(&Layers {
            paths: vec![path.clone()],
        })
        .unwrap();
        assert!(!watcher.changed());

        // The directories do not exist yet; the closest existing one is watched.
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        assert!(watcher.changed());
        while watcher.changed() {}
        write_atomic(&path, "[look]\ngap = 1\n").unwrap();
        assert!(watcher.changed(), "created by rename");
        std::fs::write(&path, "[look]\ngap = 2\n").unwrap();
        assert!(watcher.changed(), "written in place");
    }
}
