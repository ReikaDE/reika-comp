// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Design tokens from the installed `reika-theme` (`<id>.toml`, format 1).
//!
//! Searched in `REIKA_THEME_DIR`, then `reika/theme` under `XDG_DATA_HOME` and
//! each `XDG_DATA_DIRS` entry. When nothing is found the compositor uses a
//! built-in copy of the Night theme and logs a warning, so it always starts.

use std::{collections::HashMap, path::PathBuf};

use serde::Deserialize;

const FORMAT: u32 = 1;
const FALLBACK: &str = include_str!("../resources/fallback-theme.toml");

/// Straight-alpha sRGB color, components in 0..=1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub fn parse(hex: &str) -> Option<Color> {
        let digits = hex.strip_prefix('#')?;
        if !matches!(digits.len(), 6 | 8) || !digits.is_ascii() {
            return None;
        }
        let byte = |i: usize| {
            u8::from_str_radix(&digits[i..i + 2], 16)
                .ok()
                .map(|v| v as f32 / 255.0)
        };
        Some(Color {
            r: byte(0)?,
            g: byte(2)?,
            b: byte(4)?,
            a: if digits.len() == 8 { byte(6)? } else { 1.0 },
        })
    }

    /// Premultiplied RGBA, as Smithay's solid color elements expect.
    pub fn premultiplied(self) -> [f32; 4] {
        [self.r * self.a, self.g * self.a, self.b * self.a, self.a]
    }
}

#[derive(Debug, Deserialize)]
struct File {
    format: u32,
    id: String,
    dark: bool,
    color: HashMap<String, String>,
    radius: HashMap<String, i32>,
    size: HashMap<String, i32>,
    shadow: HashMap<String, Vec<ShadowLayer>>,
    font: HashMap<String, Vec<String>>,
    #[serde(rename = "type")]
    type_: HashMap<String, TypeStyle>,
}

/// One layer of a shadow token. `sigma` is the Gaussian standard deviation.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct ShadowLayer {
    pub x: f64,
    pub y: f64,
    pub sigma: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TypeStyle {
    pub family: String,
    pub size: f64,
    #[serde(rename = "line-height")]
    pub line_height: f64,
}

/// The tokens the compositor uses.
#[derive(Debug, Clone)]
pub struct Theme {
    pub id: String,
    pub dark: bool,
    pub source: Option<PathBuf>,
    colors: HashMap<String, Color>,
    pub titlebar_height: i32,
    pub chamfer: i32,
    /// Glow around active windows (the blurred layer of `glow-cyan`).
    pub glow: ShadowLayer,
    /// Window drop shadow (`elevation`).
    pub elevation: ShadowLayer,
    /// Font families of the UI font, in fallback order.
    pub ui_fonts: Vec<String>,
    /// Window titles use the body style.
    pub body: TypeStyle,
}

#[derive(Debug)]
pub struct ThemeError(String);

impl std::fmt::Display for ThemeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ThemeError {}

/// Colors the compositor draws with; a theme missing one is rejected.
const REQUIRED_COLORS: &[&str] = &[
    "surface-000",
    "surface-200",
    "surface-300",
    "surface-400",
    "line-strong",
    "ink",
    "ink-muted",
    "cyan",
    "cyan-glow",
    "danger",
    "on-neon",
    "shade",
];

impl Theme {
    pub fn parse(text: &str) -> Result<Theme, ThemeError> {
        let file: File = toml::from_str(text).map_err(|e| ThemeError(e.to_string()))?;
        if file.format != FORMAT {
            return Err(ThemeError(format!(
                "theme format {} (expected {FORMAT})",
                file.format
            )));
        }
        let mut colors = HashMap::new();
        for (name, value) in &file.color {
            let color = Color::parse(value).ok_or_else(|| ThemeError(format!("color {name}: {value:?}")))?;
            colors.insert(name.clone(), color);
        }
        if let Some(missing) = REQUIRED_COLORS.iter().find(|n| !colors.contains_key(**n)) {
            return Err(ThemeError(format!("missing color {missing}")));
        }
        let length = |map: &HashMap<String, i32>, name: &str| {
            map.get(name)
                .copied()
                .ok_or_else(|| ThemeError(format!("missing length {name}")))
        };
        let shadow = |name: &str| {
            file.shadow
                .get(name)
                .and_then(|layers| layers.iter().rev().find(|l| l.sigma > 0.0).copied())
                .ok_or_else(|| ThemeError(format!("missing blurred shadow {name}")))
        };
        let body = file
            .type_
            .get("body")
            .cloned()
            .ok_or_else(|| ThemeError("missing type body".into()))?;
        let ui_fonts = file.font.get(&body.family).cloned().unwrap_or_default();
        Ok(Theme {
            glow: shadow("glow-cyan")?,
            elevation: shadow("elevation")?,
            ui_fonts,
            body,
            id: file.id,
            dark: file.dark,
            source: None,
            titlebar_height: length(&file.size, "titlebar-height")?,
            chamfer: length(&file.radius, "chamfer")?,
            colors,
        })
    }

    pub fn fallback() -> Theme {
        Theme::parse(FALLBACK).expect("built-in theme parses")
    }

    /// Loads theme `id` from `dir` if given, else from the search path,
    /// falling back to the built-in copy.
    pub fn load(id: &str, dir: Option<&std::path::Path>) -> Theme {
        let dirs = match dir {
            Some(dir) => vec![dir.to_path_buf()],
            None => search_path(),
        };
        for dir in dirs {
            let path = dir.join(format!("{id}.toml"));
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            match Theme::parse(&text) {
                Ok(mut theme) => {
                    tracing::info!(path = %path.display(), "theme loaded");
                    theme.source = Some(path);
                    return theme;
                }
                Err(e) => tracing::warn!(path = %path.display(), "theme rejected: {e}"),
            }
        }
        tracing::warn!(id, "no installed theme found; using the built-in Night theme");
        Theme::fallback()
    }

    /// A color token; every name the compositor uses is checked at load time.
    pub fn color(&self, name: &str) -> Color {
        self.colors[name]
    }
}

fn search_path() -> Vec<PathBuf> {
    let env = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let mut dirs = Vec::new();
    if let Some(dir) = env("REIKA_THEME_DIR") {
        dirs.push(PathBuf::from(dir));
    }
    let data_home = env("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| env("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    dirs.extend(data_home.map(|d| d.join("reika/theme")));
    let data_dirs = env("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(std::env::split_paths(&data_dirs).map(|d| d.join("reika/theme")));
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_parses() {
        let theme = Theme::fallback();
        assert_eq!(theme.id, "night");
        assert!(theme.dark);
        assert_eq!(theme.titlebar_height, 30);
        assert_eq!(theme.color("cyan"), Color::parse("#00e5ff").unwrap());
    }

    #[test]
    fn colors() {
        let c = Color::parse("#00e5ff73").unwrap();
        assert!((c.a - 0x73 as f32 / 255.0).abs() < 1e-6);
        assert_eq!(Color::parse("#fff"), None);
        assert_eq!(Color::parse("00e5ff"), None);
        let p = Color::parse("#ff000080").unwrap().premultiplied();
        assert!((p[0] - p[3]).abs() < 1e-6);
    }

    #[test]
    fn rejects_other_formats_and_missing_colors() {
        let text = FALLBACK.replace("format = 1", "format = 2");
        assert!(Theme::parse(&text).unwrap_err().0.contains("format 2"));
        let text = FALLBACK.replace("\ncyan = ", "\ncyan-x = ");
        assert!(Theme::parse(&text).unwrap_err().0.contains("missing color cyan"));
    }
}
