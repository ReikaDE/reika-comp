// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Display layouts that programs apply (`wayland::output_management`):
//! checking them, applying them, and keeping them.
//!
//! - **Order:** the backend's defaults, then the saved layout for exactly
//!   the connected monitors, then `[[outputs]]`, key by key. A layout that
//!   would change a key that `[[outputs]]` sets is refused: it would seem to
//!   work, and then change back.
//! - **All or nothing:** everything is checked first. Then the backend sets
//!   up every output. Only if all of them worked are they placed, and do
//!   windows move. Otherwise the earlier layout is set up again, with its
//!   windows as they were.
//! - **Saved layouts** are in one file, which only the compositor writes. A
//!   file that cannot be used is left as it is, and nothing is saved. A
//!   saved layout that cannot be set up, or that would leave no output on,
//!   is kept, but not used until other monitors are connected, or until
//!   another layout is applied.
//! - **Trials** (`reika_displays_v1`) are used, not saved, and put back
//!   unless they are kept in time: the timer is the compositor's, so a
//!   program that is gone, or a screen with no picture, still gets the
//!   earlier layout back. While one runs, nothing else is applied.
//! - **A monitor** is known by its make, model, and serial number. Its
//!   connector counts, too, if these are unknown, or the same for another
//!   connected monitor (two MPG 271QX both say serial 0x01010101).

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use smithay::{
    output::Output,
    reexports::calloop::timer::{TimeoutAction, Timer},
    utils::{Logical, Point, Rectangle, Size},
};

use crate::{
    backend::{Backend, headless, kms, modes::ModeInfo, winit},
    outputs::{
        BIT_DEPTHS, Monitor, OutputRule, Resolved, SCALES, Vrr, layout, logical_size, matching, resolve,
        round_scale,
    },
    state::Reika,
};

const VERSION: i64 = 1;

/// Positions are within this of 0: X11 has 16 bits, and nothing overflows.
const MAX_POSITION: i32 = 32_767;

/// What tells a monitor from the others that are connected.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MonitorId {
    make: String,
    model: String,
    serial: String,
    /// Only if the others do not tell it apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connector: Option<String>,
}

/// A monitor in a saved layout. A key that is not there has its default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct SavedMonitor {
    #[serde(flatten)]
    id: MonitorId,
    enabled: Option<bool>,
    mode: Option<String>,
    scale: Option<f64>,
    position: Option<[i32; 2]>,
    vrr: Option<Vrr>,
    bit_depth: Option<u8>,
    primary: Option<bool>,
}

/// The layout for one set of monitors, disabled ones included.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SavedLayout {
    monitors: Vec<SavedMonitor>,
}

#[derive(Debug, Serialize, Deserialize)]
struct SavedFile {
    version: i64,
    #[serde(default)]
    layouts: Vec<SavedLayout>,
}

/// What a program asks of a monitor. What it does not mention stays.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Change {
    pub enabled: bool,
    pub mode: Option<ModeInfo>,
    pub position: Option<Point<i32, Logical>>,
    pub scale: Option<f64>,
    pub vrr: Option<bool>,
    /// The policy, in place of `vrr`.
    pub vrr_policy: Option<Vrr>,
    pub bit_depth: Option<u8>,
    /// To be the primary screen. Nothing asked: the primary screen stays.
    pub primary: bool,
    /// Something that is not supported.
    pub unsupported: Option<&'static str>,
}

/// A connected monitor as it is now, enabled or not.
#[derive(Debug, Clone, PartialEq)]
pub struct Head {
    pub monitor: Monitor,
    pub enabled: bool,
    pub vrr: bool,
    pub vrr_policy: Vrr,
    pub bit_depth: u8,
    pub primary: bool,
    /// The settings that `[[outputs]]` fixes, as [`setting`] bits.
    pub fixed: u32,
    /// These are only there while it is enabled.
    pub mode: Option<ModeInfo>,
    pub position: Option<Point<i32, Logical>>,
    pub scale: Option<f64>,
}

/// The settings of a head, as bits (`reika_display_head_v1.setting`).
pub mod setting {
    pub const ENABLED: u32 = 1;
    pub const MODE: u32 = 2;
    pub const SCALE: u32 = 4;
    pub const POSITION: u32 = 8;
    pub const VRR: u32 = 16;
    pub const BIT_DEPTH: u32 = 32;
    pub const PRIMARY: u32 = 64;
}

/// How a layout change is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    /// Only checked.
    Test,
    /// Used and saved.
    Apply,
    /// Used, and put back after this long unless it is kept.
    Trial(Duration),
}

/// How a trial ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrialEnd {
    Kept,
    Reverted(Revert),
}

/// Why the layout from before came back (`reika_display_trial_v1.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Revert {
    Requested,
    Expired,
    Monitors,
    /// It stopped working when it was set up again.
    Failed,
}

#[derive(Debug)]
struct Trial {
    id: u64,
    layout: SavedLayout,
}

/// What a backend sets up.
pub struct Plan {
    pub resolved: Vec<Resolved>,
    /// `None`: not enabled.
    pub positions: Vec<Option<Point<i32, Logical>>>,
    /// If an output cannot be set up, none is placed.
    pub strict: bool,
}

#[derive(Debug, Default)]
pub struct Displays {
    /// Where layouts are saved. `None`: nowhere.
    path: Option<PathBuf>,
    saved: Vec<SavedLayout>,
    /// The file cannot be used, and is not written to.
    unusable: bool,
    /// A layout being applied, in place of the saved one.
    applying: Option<SavedLayout>,
    /// A layout used in place of the saved one until it is kept.
    trial: Option<Trial>,
    last_trial: u64,
    /// Trials that ended, for the clients.
    ended: Vec<(u64, TrialEnd)>,
    /// The saved layout for these monitors does not work.
    ignored: Option<Vec<MonitorId>>,
    /// The last plan used a saved layout.
    uses_saved: bool,
    /// What the last plan was made from, and what it gave each monitor.
    monitors: Vec<Monitor>,
    defaults: Vec<OutputRule>,
    resolved: Vec<Resolved>,
}

/// `$XDG_STATE_HOME/reika/comp/displays.toml`.
pub fn default_path() -> Option<PathBuf> {
    Some(crate::logging::state_dir()?.join("comp/displays.toml"))
}

impl Displays {
    /// The connected monitors, enabled or not.
    pub fn monitors(&self) -> &[Monitor] {
        &self.monitors
    }

    /// What each connected monitor gets, in the order of [`Self::monitors`].
    pub fn resolved(&self) -> &[Resolved] {
        &self.resolved
    }

    /// The trial that runs.
    pub fn trial(&self) -> Option<u64> {
        self.trial.as_ref().map(|t| t.id)
    }

    /// The trials that ended since this was last asked.
    pub fn take_ended(&mut self) -> Vec<(u64, TrialEnd)> {
        std::mem::take(&mut self.ended)
    }

    /// Ends the trial, if one runs. The layout is not set up again.
    fn end_trial(&mut self, end: TrialEnd) -> Option<SavedLayout> {
        let trial = self.trial.take()?;
        self.ended.push((trial.id, end));
        Some(trial.layout)
    }

    pub fn load(path: Option<PathBuf>) -> Displays {
        let mut displays = Displays {
            path,
            ..Displays::default()
        };
        let Some(path) = &displays.path else {
            return displays;
        };
        match read(path) {
            Ok(saved) => displays.saved = saved,
            Err(e) => {
                tracing::error!(
                    "saved display layouts: {}: {e}; they are not used, and the file is left as it is",
                    path.display()
                );
                displays.unusable = true;
            }
        }
        displays
    }

    fn saved_for(&self, ids: &[MonitorId]) -> Option<&SavedLayout> {
        let set = sorted(ids);
        self.saved.iter().find(|layout| layout.set() == set)
    }

    /// Keeps a layout in place of the one for the same monitors.
    fn save(&mut self, layout: SavedLayout) {
        let set = layout.set();
        self.saved.retain(|l| l.set() != set);
        self.saved.push(layout);
        self.ignored = None;
        let Some(path) = &self.path else { return };
        if self.unusable {
            tracing::warn!(
                "the display layout is not saved: {} cannot be used",
                path.display()
            );
            return;
        }
        let file = SavedFile {
            version: VERSION,
            layouts: self.saved.clone(),
        };
        let written = toml::to_string(&file)
            .map_err(|e| e.to_string())
            .and_then(|text| reika_config::write_atomic(path, &text).map_err(|e| e.to_string()));
        if let Err(e) = written {
            tracing::error!("saving the display layout: {}: {e}", path.display());
        }
    }
}

impl SavedLayout {
    fn set(&self) -> Vec<MonitorId> {
        let ids: Vec<MonitorId> = self.monitors.iter().map(|m| m.id.clone()).collect();
        sorted(&ids)
    }

    /// As settings for the connected monitors, by connector.
    fn rules(&self, monitors: &[Monitor]) -> Vec<OutputRule> {
        let ids = identify(monitors);
        let rule = |(monitor, id): (&Monitor, &MonitorId)| {
            let saved = self.monitors.iter().find(|s| s.id == *id)?;
            Some(OutputRule {
                matches: monitor.connector.clone(),
                enabled: saved.enabled,
                mode: saved.mode.clone(),
                scale: saved.scale,
                position: saved.position,
                vrr: saved.vrr,
                bit_depth: saved.bit_depth,
                primary: saved.primary,
                ..OutputRule::default()
            })
        };
        monitors.iter().zip(&ids).filter_map(rule).collect()
    }
}

fn sorted(ids: &[MonitorId]) -> Vec<MonitorId> {
    let mut ids = ids.to_vec();
    ids.sort();
    ids
}

/// No file: no layouts.
fn read(path: &Path) -> Result<Vec<SavedLayout>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    // The version first: a newer file may look different.
    let table: toml::Table = toml::from_str(&text).map_err(|e| e.to_string())?;
    match table.get("version").and_then(toml::Value::as_integer) {
        Some(VERSION) => {}
        Some(v) => return Err(format!("version {v}, and only {VERSION} is known")),
        None => return Err("it has no version".into()),
    }
    let file: SavedFile = toml::from_str(&text).map_err(|e| e.to_string())?;
    for monitor in file.layouts.iter().flat_map(|l| &l.monitors) {
        if monitor.scale.is_some_and(|s| !SCALES.contains(&s)) {
            return Err(format!("{}: a scale out of range", monitor.id.model));
        }
        if monitor.bit_depth.is_some_and(|b| !BIT_DEPTHS.contains(&b)) {
            return Err(format!("{}: a bit depth other than 8 or 10", monitor.id.model));
        }
        if monitor
            .position
            .is_some_and(|[x, y]| !valid_position((x, y).into()))
        {
            return Err(format!("{}: a position out of range", monitor.id.model));
        }
    }
    Ok(file.layouts)
}

fn valid_position(p: Point<i32, Logical>) -> bool {
    let range = -MAX_POSITION..=MAX_POSITION;
    range.contains(&p.x) && range.contains(&p.y)
}

fn identify(monitors: &[Monitor]) -> Vec<MonitorId> {
    let key = |m: &Monitor| (m.make.clone(), m.model.clone(), m.serial.clone());
    let id = |m: &Monitor| {
        let alike = monitors.iter().filter(|other| key(other) == key(m)).count() > 1;
        MonitorId {
            make: m.make.clone(),
            model: m.model.clone(),
            serial: m.serial.clone(),
            connector: (alike || m.model == "Unknown").then(|| m.connector.clone()),
        }
    };
    monitors.iter().map(id).collect()
}

/// A monitor in a layout change, for [`keep_distances`].
#[derive(Debug, Clone, Copy)]
struct Place {
    /// Where it is now, if it is on.
    old: Option<Rectangle<i32, Logical>>,
    /// Its size after the change, if it stays on.
    size: Option<Size<i32, Logical>>,
    /// It may be moved: the change keeps it where it is, and the settings
    /// do not place it.
    movable: bool,
}

/// How far to move each monitor so that the monitors right of and below a
/// monitor that changes size keep their distance to it, as they do in
/// KDE. Programs such as `wlr-randr` send every monitor's position with a
/// new scale, so a monitor at 150 % would otherwise leave a gap that the
/// pointer cannot cross, or overlap its neighbor at 100 %.
fn keep_distances(places: &[Place]) -> Vec<Point<i32, Logical>> {
    let mut shifts = vec![Point::default(); places.len()];
    for (i, place) in places.iter().enumerate() {
        let (Some(old), Some(size)) = (place.old, place.size) else {
            continue;
        };
        let (dw, dh) = (size.w - old.size.w, size.h - old.size.h);
        let right = old.loc.x + old.size.w;
        let bottom = old.loc.y + old.size.h;
        for (j, other) in places.iter().enumerate() {
            let Some(o) = other.old.filter(|_| j != i && other.movable) else {
                continue;
            };
            if o.loc.x >= right {
                shifts[j].x += dw;
            }
            if o.loc.y >= bottom {
                shifts[j].y += dh;
            }
        }
    }
    shifts
}

fn same_mode(a: &ModeInfo, b: &ModeInfo) -> bool {
    (a.width, a.height, a.refresh) == (b.width, b.height, b.refresh)
}

/// As `outputs::find_mode` reads it, with every digit.
fn mode_text(mode: &ModeInfo) -> String {
    let (hz, mhz) = (mode.refresh / 1000, mode.refresh % 1000);
    format!("{}x{}@{hz}.{mhz:03}", mode.width, mode.height)
}

impl Reika {
    /// What each connected monitor gets, for a backend that sets them up.
    /// `defaults` are the backend's own, below all others.
    pub fn plan_outputs(&mut self, monitors: Vec<Monitor>, defaults: Vec<OutputRule>) -> Plan {
        let ids = identify(&monitors);
        let displays = &mut self.displays;
        if displays.ignored.as_ref().is_some_and(|set| *set != sorted(&ids)) {
            displays.ignored = None;
        }
        let rules = |saved: Option<&SavedLayout>| {
            let saved = saved.map(|s| s.rules(&monitors)).unwrap_or_default();
            [&defaults[..], &saved[..], &self.settings.outputs[..]].concat()
        };
        if displays
            .trial
            .as_ref()
            .is_some_and(|t| t.layout.set() != sorted(&ids))
        {
            tracing::info!("display trial: the monitors changed; it ends");
            displays.end_trial(TrialEnd::Reverted(Revert::Monitors));
        }
        let saved = match (&displays.applying, &displays.trial) {
            (Some(layout), _) => Some(layout),
            (None, Some(trial)) => Some(&trial.layout),
            (None, None) if displays.ignored.is_some() => None,
            (None, None) => displays.saved_for(&ids),
        };
        let other = displays.applying.is_some() || displays.trial.is_some();
        let mut uses_saved = saved.is_some() && !other;
        let mut resolved = resolve(&monitors, &rules(saved));
        if uses_saved && !resolved.iter().any(|r| r.enabled) {
            tracing::warn!("the saved display layout would leave no output on; it is not used");
            uses_saved = false;
            resolved = resolve(&monitors, &rules(None));
        }
        let positions = layout(&monitors, &resolved);
        let strict = uses_saved || other;
        displays.uses_saved = uses_saved;
        displays.monitors = monitors;
        displays.defaults = defaults;
        displays.resolved = resolved.clone();
        Plan {
            resolved,
            positions,
            strict,
        }
    }

    /// Forgets the monitors: their GPU is gone.
    pub fn forget_monitors(&mut self) {
        self.displays.monitors.clear();
        self.displays.resolved.clear();
    }

    /// Sets the outputs up by the plan. If it is strict, and an output does
    /// not work, none is placed, and this is false.
    fn set_up_outputs(&mut self) -> bool {
        match self.backend {
            Backend::Kms(_) => kms::set_up(self),
            Backend::Headless(_) => headless::set_up(self),
            Backend::Winit(_) => winit::set_up(self),
            Backend::None => true,
        }
    }

    /// Sets up every output. Every change of the monitors, the settings, or
    /// the layout ends up here, or in `change_outputs`.
    pub fn configure_outputs(&mut self) {
        if self.set_up_outputs() {
            return;
        }
        if self
            .displays
            .end_trial(TrialEnd::Reverted(Revert::Failed))
            .is_some()
        {
            tracing::warn!("display trial: it does not work any more; the earlier layout is back");
            if self.set_up_outputs() {
                return;
            }
        }
        // Only a strict plan fails. The display may have been taken away
        // meanwhile, which says nothing about the layout.
        if self.backend.controls_display() {
            tracing::warn!("the saved display layout does not work; using the defaults, and keeping it");
        }
        self.displays.ignored = Some(sorted(&identify(&self.displays.monitors)));
        self.set_up_outputs();
        if !self.backend.controls_display() {
            self.displays.ignored = None;
        }
    }

    /// The connected monitors by connector, enabled or not.
    pub fn heads(&self) -> Vec<Head> {
        let displays = &self.displays;
        let primary = self.primary_output();
        let head = |(monitor, resolved): (&Monitor, &Resolved)| {
            let output = self.output_of(monitor);
            let mode = output.and_then(|o| o.current_mode()).and_then(|mode| {
                let is_it = |m: &&ModeInfo| {
                    (i32::from(m.width), i32::from(m.height)) == (mode.size.w, mode.size.h)
                        && i64::from(m.refresh) == i64::from(mode.refresh)
                };
                monitor.modes.iter().find(is_it).copied()
            });
            let fixed = self.fixed(monitor);
            let bits = [
                setting::ENABLED,
                setting::MODE,
                setting::SCALE,
                setting::POSITION,
                setting::VRR,
                setting::BIT_DEPTH,
                setting::PRIMARY,
            ];
            let fixed = bits.iter().zip(fixed).filter(|(_, r)| r.is_some());
            Head {
                enabled: output.is_some(),
                vrr: resolved.vrr != Vrr::Off && monitor.vrr_capable,
                vrr_policy: resolved.vrr,
                bit_depth: resolved.bit_depth,
                primary: output.is_some() && monitor.connector == primary,
                fixed: fixed.fold(0, |all, (bit, _)| all | bit),
                mode,
                position: output.map(|o| o.current_location()),
                scale: output.map(|o| o.current_scale().fractional_scale()),
                monitor: monitor.clone(),
            }
        };
        let mut heads: Vec<Head> = displays
            .monitors
            .iter()
            .zip(&displays.resolved)
            .map(head)
            .collect();
        heads.sort_by(|a, b| a.monitor.connector.cmp(&b.monitor.connector));
        heads
    }

    /// The rules of `[[outputs]]` that fix each setting of a monitor, in
    /// the order of [`setting`]. Marking another monitor primary fixes
    /// this one's, too.
    fn fixed<'a>(&'a self, monitor: &'a Monitor) -> [Option<&'a OutputRule>; 7] {
        let (monitors, settings) = (self.displays.monitors(), &self.settings.outputs[..]);
        let set_by = |has: fn(&OutputRule) -> bool| {
            let rules = matching(monitors, monitor, settings);
            rules.filter(|r| has(r)).last()
        };
        let primary = set_by(|r| r.primary.is_some()).or_else(|| {
            let others = monitors.iter().filter(|m| m.connector != monitor.connector);
            let mut rules = others.flat_map(|m| matching(monitors, m, settings));
            rules.find(|r| r.primary == Some(true))
        });
        [
            set_by(|r| r.enabled.is_some()),
            set_by(|r| r.mode.is_some()),
            set_by(|r| r.scale.is_some()),
            set_by(|r| r.position.is_some()),
            set_by(|r| r.vrr.is_some()),
            set_by(|r| r.bit_depth.is_some()),
            primary,
        ]
    }

    fn output_of(&self, monitor: &Monitor) -> Option<&Output> {
        self.space.outputs().find(|o| o.name() == monitor.connector)
    }

    /// The layout with these changes (by connector), if it is possible.
    fn changed_layout(&self, changes: &[(String, Change)]) -> Result<SavedLayout, String> {
        let displays = &self.displays;
        let (monitors, settings) = (&displays.monitors, &self.settings.outputs);
        let heads = self.heads();
        let ids = identify(monitors);
        let old = displays.saved_for(&ids);
        let mut layout_now = SavedLayout { monitors: Vec::new() };
        // What each is to have, to compare with what it would get.
        let mut wanted = Vec::new();
        let mut places = Vec::new();
        let mut asked_primary = changes
            .iter()
            .filter(|(_, c)| c.primary)
            .map(|(name, c)| (name, c.enabled));
        let primary = match (asked_primary.next(), asked_primary.next()) {
            (Some(_), Some(_)) => return Err("two primary screens".into()),
            (Some((name, false)), _) => return Err(format!("{name}: a primary screen that is off")),
            (one, _) => one.map(|(name, _)| name),
        };
        for ((monitor, id), current) in monitors.iter().zip(&ids).zip(&displays.resolved) {
            let name = &monitor.connector;
            let head = heads.iter().find(|h| h.monitor.connector == *name);
            let head = head.ok_or("a monitor is missing")?;
            let change = changes.iter().find(|(connector, _)| connector == name);
            let (_, change) = change.ok_or_else(|| format!("{name}: nothing is said about it"))?;
            if let Some(what) = change.unsupported {
                return Err(format!("{name}: {what}: not supported"));
            }

            let default_mode = current.mode.map(|i| monitor.modes[i]);
            let mode = change.mode.or(head.mode).or(default_mode);
            if change.enabled && !mode.is_some_and(|m| monitor.modes.iter().any(|o| same_mode(o, &m))) {
                return Err(format!("{name}: it does not have that mode"));
            }
            let scale = match change.scale {
                Some(scale) if SCALES.contains(&scale) => round_scale(scale),
                Some(scale) => return Err(format!("{name}: scale {scale} is out of range")),
                None => current.scale,
            };
            let vrr = match (change.vrr_policy, change.vrr) {
                (Some(policy), _) => match policy {
                    Vrr::On | Vrr::Fullscreen if policy != current.vrr && !monitor.vrr_capable => {
                        return Err(format!("{name}: it has no adaptive sync"));
                    }
                    policy => policy,
                },
                (None, Some(on)) if on != head.vrr => match on {
                    true if !monitor.vrr_capable => {
                        return Err(format!("{name}: it has no adaptive sync"));
                    }
                    true => Vrr::On,
                    false => Vrr::Off,
                },
                // Also "fullscreen", which is on for programs.
                _ => current.vrr,
            };
            let bit_depth = match change.bit_depth {
                Some(bits) if BIT_DEPTHS.contains(&bits) => bits,
                Some(bits) => return Err(format!("{name}: bit depth {bits} is not 8 or 10")),
                None => current.bit_depth,
            };
            let is_primary = primary == Some(name);

            // Keys of `[[outputs]]` keep their values, and are not saved. A
            // value that was saved before is kept for when they are gone.
            let fixed = self.fixed(monitor);
            let fixed_position = fixed[3].and_then(|r| r.position).map(|[x, y]| (x, y).into());
            let position = change.position.or(fixed_position).or(head.position);
            if position.is_some_and(|p| !valid_position(p)) {
                return Err(format!("{name}: its position is out of range"));
            }
            let mode_changes = match (&mode, &default_mode) {
                (Some(a), Some(b)) => !same_mode(a, b),
                _ => false,
            };
            let changed = [
                ("enabled", change.enabled != current.enabled),
                ("mode", change.enabled && mode_changes),
                ("scale", change.enabled && scale != current.scale),
                ("position", change.enabled && position != fixed_position),
                ("vrr", change.enabled && vrr != current.vrr),
                ("bit depth", change.enabled && bit_depth != current.bit_depth),
                (
                    "primary screen",
                    primary.is_some() && is_primary != current.primary,
                ),
            ];
            for ((key, changed), rule) in changed.into_iter().zip(fixed) {
                if let (true, Some(rule)) = (changed, rule) {
                    return Err(format!(
                        "{name}: its {key} is set in the settings, by [[outputs]] match = {:?}",
                        rule.matches
                    ));
                }
            }

            let old_place = match (head.position, head.mode, head.scale) {
                (Some(p), Some(m), Some(s)) => Some(Rectangle::new(p, logical_size(&m, s))),
                _ => None,
            };
            places.push(Place {
                old: old_place,
                size: mode.filter(|_| change.enabled).map(|m| logical_size(&m, scale)),
                movable: change.enabled && fixed[3].is_none() && position == head.position,
            });

            let old = old.and_then(|l| l.monitors.iter().find(|m| m.id == *id));
            let position = position.filter(|_| change.enabled);
            let saved = SavedMonitor {
                id: id.clone(),
                enabled: match fixed[0] {
                    Some(_) => old.and_then(|o| o.enabled),
                    None => Some(change.enabled),
                },
                mode: match fixed[1] {
                    Some(_) => old.and_then(|o| o.mode.clone()),
                    None => mode.as_ref().map(mode_text),
                },
                scale: match fixed[2] {
                    Some(_) => old.and_then(|o| o.scale),
                    None => Some(scale),
                },
                position: match fixed[3] {
                    Some(_) => old.and_then(|o| o.position),
                    None => position.map(|p| [p.x, p.y]),
                },
                vrr: match fixed[4] {
                    Some(_) => old.and_then(|o| o.vrr),
                    None => Some(vrr),
                },
                bit_depth: match fixed[5] {
                    Some(_) => old.and_then(|o| o.bit_depth),
                    None => Some(bit_depth),
                },
                primary: match (fixed[6], primary) {
                    (None, Some(_)) => is_primary.then_some(true),
                    _ => old.and_then(|o| o.primary),
                },
            };
            layout_now.monitors.push(saved);
            wanted.push((change.enabled, mode, scale, position, vrr, bit_depth));
        }
        if !wanted.iter().any(|w| w.0) {
            return Err("no output would be left on".into());
        }
        let shifts = keep_distances(&places);
        for (i, shift) in shifts.into_iter().enumerate() {
            let Some(p) = wanted[i].3.filter(|_| shift != Point::default()) else {
                continue;
            };
            let p = p + shift;
            if !valid_position(p) {
                return Err(format!("{}: there is no room for it", monitors[i].connector));
            }
            wanted[i].3 = Some(p);
            layout_now.monitors[i].position = Some([p.x, p.y]);
        }

        // Outputs without a place get one now, and keep it.
        let rules = [&displays.defaults[..], &layout_now.rules(monitors), &settings[..]].concat();
        let resolved = resolve(monitors, &rules);
        let positions = layout(monitors, &resolved);
        for (i, (enabled, mode, scale, position, vrr, bit_depth)) in wanted.into_iter().enumerate() {
            let (r, name) = (&resolved[i], &monitors[i].connector);
            let mode_is = |m: ModeInfo| r.mode.is_some_and(|i2| same_mode(&monitors[i].modes[i2], &m));
            let as_wanted = r.enabled == enabled
                && (!enabled
                    || (mode.is_some_and(mode_is)
                        && r.scale == scale
                        && r.vrr == vrr
                        && r.bit_depth == bit_depth
                        && position.is_none_or(|p| positions[i] == Some(p))));
            if !as_wanted {
                return Err(format!("{name}: the settings would change it"));
            }
            let saved = &mut layout_now.monitors[i].position;
            if let (true, None, Some(p), None) = (enabled, position, positions[i], *saved) {
                if !valid_position(p) {
                    return Err(format!("{name}: there is no room for it"));
                }
                *saved = Some([p.x, p.y]);
            }
        }
        Ok(layout_now)
    }

    /// Applies changes to the layout, for every connected monitor (by
    /// connector), and saves it. All of them, or none. A test only checks
    /// them: whether the hardware can do them is only known by trying. A
    /// trial gives its ID.
    pub fn change_outputs(&mut self, changes: &[(String, Change)], how: Use) -> Result<Option<u64>, String> {
        if self.is_locked() {
            return Err("the session is locked".into());
        }
        if !self.outputs_can_change() {
            return Err("an output is off or missing, or another terminal is shown".into());
        }
        if how != Use::Test && self.displays.trial.is_some() {
            return Err("a trial runs".into());
        }
        let layout = self.changed_layout(changes)?;
        if how == Use::Test {
            return Ok(None);
        }
        let outputs = self.outputs();
        self.displays.applying = Some(layout);
        let worked = self.set_up_outputs();
        let layout = self.displays.applying.take().expect("the layout");
        if !worked {
            self.configure_outputs();
            return Err("an output could not be set up; the earlier layout is back".into());
        }
        let trial = match how {
            Use::Trial(time) => {
                self.displays.last_trial += 1;
                let id = self.displays.last_trial;
                self.displays.trial = Some(Trial { id, layout });
                let expire = move |_, _: &mut (), state: &mut Reika| {
                    state.revert_trial(id, Revert::Expired);
                    TimeoutAction::Drop
                };
                if let Err(e) = self.loop_handle.insert_source(Timer::from_duration(time), expire) {
                    tracing::error!("display trial: no timer ({e}); it is put back now");
                    self.revert_trial(id, Revert::Expired);
                    return Err("no timer for the trial".into());
                }
                tracing::info!("display trial {id}: for {} s", time.as_secs());
                Some(id)
            }
            _ => {
                self.displays.save(layout);
                None
            }
        };
        if self.space.outputs().any(|o| !outputs.contains(o)) {
            self.start_settling();
        }
        Ok(trial)
    }

    /// Saves the trial's layout, if it still runs.
    pub fn keep_trial(&mut self, id: u64) {
        if self.displays.trial() != Some(id) {
            return;
        }
        let layout = self.displays.end_trial(TrialEnd::Kept).expect("the trial");
        tracing::info!("display trial {id}: kept");
        self.displays.save(layout);
        self.displays.uses_saved = true;
    }

    /// Puts the layout from before the trial back, if it still runs.
    pub fn revert_trial(&mut self, id: u64, why: Revert) {
        if self.displays.trial() != Some(id) {
            return;
        }
        tracing::info!("display trial {id}: put back ({why:?})");
        self.displays.end_trial(TrialEnd::Reverted(why));
        let outputs = self.outputs();
        self.configure_outputs();
        if self.space.outputs().any(|o| !outputs.contains(o)) {
            self.start_settling();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(connector: &str, model: &str, serial: &str) -> Monitor {
        Monitor {
            connector: connector.into(),
            make: "Maker".into(),
            model: model.into(),
            serial: serial.into(),
            ..Monitor::default()
        }
    }

    #[test]
    fn the_connector_counts_only_when_nothing_else_tells_monitors_apart() {
        let ids = identify(&[
            monitor("DP-1", "Twin", "1"),
            monitor("DP-2", "Twin", "1"),
            monitor("DP-3", "Twin", "2"),
            monitor("DP-4", "Unknown", ""),
        ]);
        let connectors: Vec<_> = ids.iter().map(|id| id.connector.as_deref()).collect();
        assert_eq!(connectors, [Some("DP-1"), Some("DP-2"), None, Some("DP-4")]);
    }

    fn place(x: i32, y: i32, w: i32, h: i32, size: Option<(i32, i32)>) -> Place {
        Place {
            old: Some(Rectangle::new((x, y).into(), (w, h).into())),
            size: size.map(Size::from),
            movable: true,
        }
    }

    #[test]
    fn monitors_right_of_a_new_scale_keep_their_distance() {
        // DP-1 at 150 %, as wlr-randr asks: DP-2 follows its right edge.
        let places = [
            place(0, 0, 2560, 1440, Some((1707, 960))),
            place(2560, 0, 2560, 1440, Some((2560, 1440))),
        ];
        assert_eq!(keep_distances(&places), [(0, 0).into(), (-853, 0).into()]);
        // And back to 100 %: no overlap.
        let places = [
            place(0, 0, 1707, 960, Some((2560, 1440))),
            place(1707, 0, 2560, 1440, Some((2560, 1440))),
        ];
        assert_eq!(keep_distances(&places), [(0, 0).into(), (853, 0).into()]);
    }

    #[test]
    fn only_monitors_beyond_the_edge_and_left_in_place_move() {
        let mut places = [
            place(1920, 0, 1920, 1080, Some((1280, 720))),
            place(0, 0, 1920, 1080, Some((1920, 1080))),
            place(1920, 1080, 1920, 1080, Some((1920, 1080))),
            place(3840, 0, 1920, 1080, Some((1920, 1080))),
        ];
        let shifts = keep_distances(&places);
        assert_eq!(
            shifts,
            [(0, 0).into(), (0, 0).into(), (0, -360).into(), (-640, 0).into()]
        );
        // A monitor the program moves itself stays where it asks.
        places[3].movable = false;
        assert_eq!(keep_distances(&places)[3], (0, 0).into());
        // A monitor that goes off moves nothing.
        places[0].size = None;
        assert!(keep_distances(&places).iter().all(|s| *s == (0, 0).into()));
    }

    #[test]
    fn modes_keep_every_digit() {
        let mode = |refresh| ModeInfo {
            width: 2560,
            height: 1440,
            refresh,
            preferred: false,
        };
        assert_eq!(mode_text(&mode(59_951)), "2560x1440@59.951");
        assert_eq!(mode_text(&mode(60_005)), "2560x1440@60.005");
        let modes = [mode(60_000), mode(60_005), mode(59_951)];
        for (i, m) in modes.iter().enumerate() {
            assert_eq!(crate::outputs::find_mode(&modes, &mode_text(m)), Ok(i));
        }
    }
}
