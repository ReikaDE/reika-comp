// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Output settings (`[[outputs]]`): which monitors are used, at what mode,
//! scale, and position, with what VRR policy, color mode, and bit depth. Resolved here without the
//! hardware, so the rules can be tested; the backends apply the result.
//!
//! An entry matches a monitor by connector name (`DP-1`), `make model`, or
//! `make model serial`, as patterns with `*` and `?`. With `setup`, it
//! applies only while exactly those monitors are connected: the same
//! monitor can be placed differently at a desk and on the road (the
//! architecture's "per hardware setup", as KScreen keeps it). Every matching
//! entry applies, later ones key by key.

use serde::{Deserialize, Serialize};
use smithay::utils::{Logical, Point, Size};

use crate::{backend::modes::ModeInfo, config::glob};

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct OutputRule {
    #[serde(rename = "match")]
    pub matches: String,
    pub setup: Option<Vec<String>>,
    pub enabled: Option<bool>,
    pub mode: Option<String>,
    pub scale: Option<f64>,
    pub position: Option<[i32; 2]>,
    pub vrr: Option<Vrr>,
    pub color_mode: Option<crate::color::Mode>,
    pub bit_depth: Option<u8>,
    /// The primary screen: the full panel and the desktop's icons.
    pub primary: Option<bool>,
}

/// Variable refresh rate policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Vrr {
    #[default]
    Off,
    On,
    /// Only while a fullscreen window is on top of the output (games, video).
    Fullscreen,
}

/// A connected monitor, as the rules see it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Monitor {
    pub connector: String,
    pub make: String,
    pub model: String,
    pub serial: String,
    pub modes: Vec<ModeInfo>,
    /// Physical size, millimeters (0: unknown).
    pub width_mm: u32,
    pub height_mm: u32,
    /// It can vary its refresh rate.
    pub vrr_capable: bool,
    /// A laptop panel (eDP, LVDS, DSI).
    pub internal: bool,
}

impl Monitor {
    fn names(&self) -> [String; 3] {
        [
            self.connector.clone(),
            format!("{} {}", self.make, self.model),
            format!("{} {} {}", self.make, self.model, self.serial),
        ]
    }

    fn matches(&self, pattern: &str) -> bool {
        self.names().iter().any(|n| glob(pattern.trim(), n.trim()))
    }
}

/// What a monitor gets.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub enabled: bool,
    /// Index into the monitor's modes.
    pub mode: Option<usize>,
    pub scale: f64,
    /// Explicit position, if set.
    pub position: Option<Point<i32, Logical>>,
    pub vrr: Vrr,
    pub color_mode: crate::color::Mode,
    /// Bits per channel wanted for scanout: 8 or 10.
    pub bit_depth: u8,
    /// Marked as the primary screen.
    pub primary: bool,
}

/// Bit depths an output can be set to.
pub const BIT_DEPTHS: [u8; 2] = [8, 10];

/// Scales an output can have.
pub const SCALES: std::ops::RangeInclusive<f64> = 0.25..=4.0;

/// To the 1/120 steps of `wp_fractional_scale_v1`.
pub fn round_scale(scale: f64) -> f64 {
    (scale * 120.0).round() / 120.0
}

/// The rules for a monitor while these are connected, in order.
pub fn matching<'a>(
    monitors: &'a [Monitor],
    monitor: &'a Monitor,
    rules: &'a [OutputRule],
) -> impl Iterator<Item = &'a OutputRule> {
    rules
        .iter()
        .filter(|r| monitor.matches(&r.matches) && in_setup(monitors, r.setup.as_deref()))
}

/// Applies every matching rule to every monitor, in order.
pub fn resolve(monitors: &[Monitor], rules: &[OutputRule]) -> Vec<Resolved> {
    monitors
        .iter()
        .map(|m| {
            let mut enabled = None;
            let mut mode = None;
            let mut scale = None;
            let mut position = None;
            let mut vrr = None;
            let mut color_mode = None;
            let mut bit_depth = None;
            let mut primary = None;
            for rule in matching(monitors, m, rules) {
                enabled = rule.enabled.or(enabled);
                mode = rule.mode.clone().or(mode);
                scale = rule.scale.or(scale);
                position = rule.position.or(position);
                vrr = rule.vrr.or(vrr);
                color_mode = rule.color_mode.or(color_mode);
                bit_depth = rule.bit_depth.or(bit_depth);
                primary = rule.primary.or(primary);
            }
            let bit_depth = match bit_depth {
                Some(b) if BIT_DEPTHS.contains(&b) => b,
                Some(b) => {
                    tracing::warn!(
                        output = m.connector,
                        bit_depth = b,
                        "settings: bit depth is 8 or 10; using 8"
                    );
                    8
                }
                None => 8,
            };
            let chosen = mode.and_then(|text| match find_mode(&m.modes, &text) {
                Ok(index) => Some(index),
                Err(e) => {
                    tracing::warn!(
                        output = m.connector,
                        "settings: mode {text:?}: {e}; using the default"
                    );
                    None
                }
            });
            let mode = chosen.or_else(|| crate::backend::modes::choose_mode(&m.modes));
            let width = mode.map_or(0, |i| m.modes[i].width);
            let scale = match scale {
                Some(s) if SCALES.contains(&s) => round_scale(s),
                Some(s) => {
                    tracing::warn!(
                        output = m.connector,
                        scale = s,
                        "settings: scale outside 0.25 to 4; using the default"
                    );
                    crate::backend::modes::default_scale(width, m.width_mm, m.internal)
                }
                None => crate::backend::modes::default_scale(width, m.width_mm, m.internal),
            };
            Resolved {
                enabled: enabled.unwrap_or(true),
                mode,
                scale,
                position: position.map(|[x, y]| (x, y).into()),
                vrr: vrr.unwrap_or_default(),
                color_mode: color_mode.unwrap_or_default(),
                bit_depth,
                primary: primary == Some(true),
            }
        })
        .collect()
}

/// Whether exactly the monitors named in `setup` are connected: as many,
/// and each matched by some entry and matching some monitor.
fn in_setup(monitors: &[Monitor], setup: Option<&[String]>) -> bool {
    let Some(setup) = setup else { return true };
    setup.len() == monitors.len()
        && setup.iter().all(|p| monitors.iter().any(|m| m.matches(p)))
        && monitors.iter().all(|m| setup.iter().any(|p| m.matches(p)))
}

/// `WIDTHxHEIGHT` (its highest refresh rate) or `WIDTHxHEIGHT@HZ` (the
/// nearest refresh rate at that size).
pub fn find_mode(modes: &[ModeInfo], text: &str) -> Result<usize, String> {
    let (size, hz) = match text.split_once('@') {
        Some((size, hz)) => (
            size,
            Some(hz.trim().parse::<f64>().map_err(|_| "bad refresh rate")?),
        ),
        None => (text, None),
    };
    let (w, h) = size.split_once('x').ok_or("expected WIDTHxHEIGHT[@HZ]")?;
    let (w, h): (u16, u16) = (
        w.trim().parse().map_err(|_| "bad width")?,
        h.trim().parse().map_err(|_| "bad height")?,
    );
    let candidates = modes
        .iter()
        .enumerate()
        .filter(|(_, m)| (m.width, m.height) == (w, h));
    let best = match hz {
        Some(hz) => {
            let target = hz * 1000.0;
            candidates.min_by(|a, b| {
                (f64::from(a.1.refresh) - target)
                    .abs()
                    .total_cmp(&(f64::from(b.1.refresh) - target).abs())
            })
        }
        None => candidates.max_by_key(|(_, m)| m.refresh),
    };
    best.map(|(i, _)| i)
        .ok_or_else(|| format!("the monitor has no {w}x{h} mode"))
}

/// The size of a mode at a scale, in the layout: rounded up, as smithay's
/// `Space` does, so that neighbors touch without overlapping.
pub fn logical_size(mode: &ModeInfo, scale: f64) -> Size<i32, Logical> {
    (
        (f64::from(mode.width) / scale).ceil() as i32,
        (f64::from(mode.height) / scale).ceil() as i32,
    )
        .into()
}

/// Positions for the enabled monitors: explicit ones where they are asked
/// to be, the rest left to right after them in connector order.
pub fn layout(monitors: &[Monitor], resolved: &[Resolved]) -> Vec<Option<Point<i32, Logical>>> {
    let size = |i: usize| -> Size<i32, Logical> {
        let r = &resolved[i];
        r.mode
            .map_or_else(Size::default, |m| logical_size(&monitors[i].modes[m], r.scale))
    };
    let mut out: Vec<Option<Point<i32, Logical>>> = vec![None; monitors.len()];
    let mut right = 0;
    for i in 0..monitors.len() {
        if let (true, Some(p)) = (resolved[i].enabled, resolved[i].position) {
            out[i] = Some(p);
            right = right.max(p.x + size(i).w);
        }
    }
    let mut auto: Vec<usize> = (0..monitors.len())
        .filter(|&i| resolved[i].enabled && resolved[i].position.is_none())
        .collect();
    auto.sort_by(|&a, &b| monitors[a].connector.cmp(&monitors[b].connector));
    for i in auto {
        out[i] = Some((right, 0).into());
        right += size(i).w;
    }
    out
}

impl crate::state::Reika {
    /// Puts outputs at their scale and position (from the backends, after
    /// they set modes), lays their layer surfaces out again, and brings
    /// windows that are now off every output back.
    pub fn place_outputs(&mut self, placed: &[(smithay::output::Output, f64, Point<i32, Logical>)]) {
        for (output, scale, position) in placed {
            let scale = smithay::output::Scale::Fractional(*scale);
            output.change_current_state(None, None, Some(scale), Some(*position));
            self.space.map_output(output, *position);
            smithay::desktop::layer_map_for_output(output).arrange();
        }
        self.outputs_changed();
        for (output, _, _) in placed {
            self.usable_area_changed(output);
        }
        self.update_surface_scales();
        self.needs_redraw = true;
    }

    /// Applies the output settings again (they changed).
    pub fn reconfigure_outputs(&mut self) {
        self.update_outputs();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(connector: &str, model: &str, modes: &[(u16, u16, u32, bool)]) -> Monitor {
        Monitor {
            connector: connector.into(),
            make: "Microstep".into(),
            model: model.into(),
            serial: "0x01010101".into(),
            modes: modes
                .iter()
                .map(|&(width, height, hz, preferred)| ModeInfo {
                    width,
                    height,
                    refresh: hz,
                    preferred,
                })
                .collect(),
            width_mm: 610,
            ..Monitor::default()
        }
    }

    fn desk() -> Vec<Monitor> {
        let modes = [
            (2560, 1440, 59_951, true),
            (2560, 1440, 359_979, false),
            (2560, 1440, 240_000, false),
            (1920, 1080, 60_000, false),
        ];
        vec![
            monitor("DP-2", "MPG271QX OLED", &modes),
            monitor("DP-1", "MPG271QX OLED", &modes),
        ]
    }

    fn rules(text: &str) -> Vec<OutputRule> {
        #[derive(Deserialize)]
        struct File {
            outputs: Vec<OutputRule>,
        }
        toml::from_str::<File>(text).unwrap().outputs
    }

    #[test]
    fn defaults_without_rules() {
        let m = desk();
        let r = resolve(&m, &[]);
        assert!(r.iter().all(|r| r.enabled && r.scale == 1.0 && r.vrr == Vrr::Off));
        assert!(
            r.iter()
                .all(|r| r.color_mode == crate::color::Mode::Sdr && r.bit_depth == 8)
        );
        assert_eq!(r[0].mode, Some(1), "preferred size at its highest refresh");
        // DP-1 left of DP-2, whatever order the kernel lists them in.
        let p = layout(&m, &r);
        assert_eq!((p[1], p[0]), (Some((0, 0).into()), Some((2560, 0).into())));
    }

    #[test]
    fn rules_by_connector_and_model_merge_in_order() {
        let m = desk();
        let r = resolve(
            &m,
            &rules(
                r#"
[[outputs]]
match = "Microstep MPG271QX*"
vrr = "fullscreen"
mode = "2560x1440@240"

[[outputs]]
match = "DP-2"
scale = 1.25
position = [0, 0]
"#,
            ),
        );
        assert_eq!(r[0].mode, Some(2), "240 Hz");
        assert_eq!((r[0].scale, r[0].vrr), (1.25, Vrr::Fullscreen));
        assert_eq!((r[1].scale, r[1].vrr), (1.0, Vrr::Fullscreen));
        // DP-2 first at the origin (2048 logical wide); DP-1 after it.
        let p = layout(&m, &r);
        assert_eq!((p[0], p[1]), (Some((0, 0).into()), Some((2048, 0).into())));
    }

    #[test]
    fn setups_apply_only_with_exactly_those_monitors() {
        let text = r#"
[[outputs]]
match = "DP-1"
setup = ["DP-1", "DP-2"]
enabled = false
"#;
        let both = desk();
        assert!(!resolve(&both, &rules(text))[1].enabled, "at the desk");
        let one = vec![both[1].clone()];
        assert!(
            resolve(&one, &rules(text))[0].enabled,
            "DP-1 alone: the setup does not apply"
        );
        let p = layout(&both, &resolve(&both, &rules(text)));
        assert_eq!((p[0], p[1]), (Some((0, 0).into()), None), "DP-2 takes the origin");
    }

    #[test]
    fn modes_by_text() {
        let m = &desk()[0].modes;
        assert_eq!(find_mode(m, "2560x1440"), Ok(1));
        assert_eq!(find_mode(m, "2560x1440@360"), Ok(1));
        assert_eq!(find_mode(m, "2560x1440@60"), Ok(0));
        assert_eq!(find_mode(m, "1920x1080@144"), Ok(3), "nearest rate");
        assert!(find_mode(m, "3840x2160").is_err());
        assert!(find_mode(m, "wide").is_err());
    }

    #[test]
    fn bad_values_fall_back() {
        let m = desk();
        let r = resolve(
            &m,
            &rules("[[outputs]]\nmatch = \"*\"\nscale = 9.0\nmode = \"800x600\"\n"),
        );
        assert_eq!((r[0].scale, r[0].mode), (1.0, Some(1)));
        // Scales are kept to the protocol's 1/120 steps.
        let r = resolve(&m, &rules("[[outputs]]\nmatch = \"*\"\nscale = 1.3333\n"));
        assert_eq!(r[0].scale, 160.0 / 120.0);
        let r = resolve(&m, &rules("[[outputs]]\nmatch = \"*\"\nbit-depth = 12\n"));
        assert_eq!(r[0].bit_depth, 8, "only 8 or 10");
    }

    #[test]
    fn color_mode_and_bit_depth() {
        let m = desk();
        let r = resolve(
            &m,
            &rules("[[outputs]]\nmatch = \"DP-1\"\ncolor-mode = \"sdr\"\nbit-depth = 10\n"),
        );
        assert_eq!((r[0].bit_depth, r[1].bit_depth), (8, 10));
        assert_eq!(r[1].color_mode, crate::color::Mode::Sdr);
        // HDR is not a mode yet.
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct File {
            outputs: Vec<OutputRule>,
        }
        assert!(toml::from_str::<File>("[[outputs]]\ncolor-mode = \"hdr\"\n").is_err());
    }
}
