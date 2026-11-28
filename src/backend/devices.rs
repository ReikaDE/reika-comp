// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! libinput device settings: `[mouse]` for mice and trackpoints, `[touchpad]`
//! for touchpads. Applied when a device is added and again whenever the
//! settings change. A setting the device cannot do is left as it is.

use smithay::reexports::input::{self, AccelProfile, DeviceCapability};

use crate::config::{Acceleration, ClickMethod, ScrollMethod, Settings};

/// Which settings section a device follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mouse,
    Touchpad,
}

/// The values to set on one device.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub speed: f64,
    pub profile: Acceleration,
    pub natural_scroll: bool,
    pub left_handed: bool,
    /// Touchpads only.
    pub tap: Option<bool>,
    pub disable_while_typing: Option<bool>,
    pub scroll: Option<ScrollMethod>,
    /// `None` also for `default`: the touchpad's own method.
    pub click: Option<ClickMethod>,
}

/// Touchpads are the devices that can tap; other pointing devices are mice.
pub fn kind(device: &input::Device) -> Option<Kind> {
    if device.config_tap_finger_count() > 0 {
        Some(Kind::Touchpad)
    } else if device.has_capability(DeviceCapability::Pointer) {
        Some(Kind::Mouse)
    } else {
        None
    }
}

pub fn config(kind: Kind, settings: &Settings) -> Config {
    let speed = |s: f64| if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 };
    match kind {
        Kind::Mouse => {
            let m = &settings.mouse;
            Config {
                speed: speed(m.speed),
                profile: m.acceleration,
                natural_scroll: m.natural_scroll,
                left_handed: m.left_handed,
                tap: None,
                disable_while_typing: None,
                scroll: None,
                click: None,
            }
        }
        Kind::Touchpad => {
            let t = &settings.touchpad;
            Config {
                speed: speed(t.speed),
                profile: t.acceleration,
                natural_scroll: t.natural_scroll,
                left_handed: t.left_handed,
                tap: Some(t.tap),
                disable_while_typing: Some(t.disable_while_typing),
                scroll: Some(t.scroll),
                click: Some(t.click),
            }
        }
    }
}

/// Sets a device up from the settings.
pub fn apply(device: &mut input::Device, settings: &Settings) {
    let Some(kind) = kind(device) else { return };
    let c = config(kind, settings);
    let name = device.name().to_string();
    let mut failed = Vec::new();
    let mut check = |what: &'static str, ok: bool| {
        if !ok {
            failed.push(what);
        }
    };
    if device.config_accel_is_available() {
        check("speed", device.config_accel_set_speed(c.speed).is_ok());
        let profile = match c.profile {
            Acceleration::Adaptive => AccelProfile::Adaptive,
            Acceleration::Flat => AccelProfile::Flat,
        };
        if device.config_accel_profiles().contains(&profile) {
            check("acceleration", device.config_accel_set_profile(profile).is_ok());
        }
    }
    if device.config_scroll_has_natural_scroll() {
        check(
            "natural-scroll",
            device
                .config_scroll_set_natural_scroll_enabled(c.natural_scroll)
                .is_ok(),
        );
    }
    if device.config_left_handed_is_available() {
        check(
            "left-handed",
            device.config_left_handed_set(c.left_handed).is_ok(),
        );
    }
    if let Some(tap) = c.tap {
        check("tap", device.config_tap_set_enabled(tap).is_ok());
    }
    if let Some(dwt) = c.disable_while_typing
        && device.config_dwt_is_available()
    {
        check("disable-while-typing", device.config_dwt_set_enabled(dwt).is_ok());
    }
    if let Some(scroll) = c.scroll {
        let method = match scroll {
            ScrollMethod::TwoFinger => input::ScrollMethod::TwoFinger,
            ScrollMethod::Edge => input::ScrollMethod::Edge,
            ScrollMethod::None => input::ScrollMethod::NoScroll,
        };
        if device.config_scroll_methods().contains(&method) {
            check("scroll", device.config_scroll_set_method(method).is_ok());
        } else {
            tracing::info!(device = %name, ?scroll, "the touchpad cannot scroll this way");
        }
    }
    if let Some(click) = c.click {
        let method = match click {
            ClickMethod::Default => device.config_click_default_method(),
            ClickMethod::Areas => Some(input::ClickMethod::ButtonAreas),
            ClickMethod::Fingers => Some(input::ClickMethod::Clickfinger),
        };
        if let Some(method) = method
            && device.config_click_methods().contains(&method)
        {
            check("click", device.config_click_set_method(method).is_ok());
        }
    }
    if failed.is_empty() {
        tracing::info!(device = %name, ?kind, ?c, "input device settings");
    } else {
        tracing::warn!(device = %name, ?kind, ?failed, "input device settings not taken");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let s = Settings::builtin();
        let mouse = config(Kind::Mouse, &s);
        assert_eq!(mouse.speed, 0.0);
        assert_eq!(mouse.profile, Acceleration::Adaptive);
        assert!(!mouse.natural_scroll);
        assert_eq!(mouse.tap, None, "mice have no tapping");
        let pad = config(Kind::Touchpad, &s);
        assert_eq!(pad.tap, Some(true), "tap to click on touchpads");
        assert_eq!(pad.disable_while_typing, Some(true));
        assert_eq!(pad.scroll, Some(ScrollMethod::TwoFinger));
        assert_eq!(pad.click, Some(ClickMethod::Default));
        assert_eq!(s.gestures.desktop_swipe, 4);
    }

    #[test]
    fn sections_are_separate_and_speed_is_kept_in_range() {
        let mut s = Settings::builtin();
        s.mouse.speed = 3.0;
        s.mouse.acceleration = Acceleration::Flat;
        s.touchpad.natural_scroll = true;
        assert_eq!(config(Kind::Mouse, &s).speed, 1.0);
        assert_eq!(config(Kind::Mouse, &s).profile, Acceleration::Flat);
        assert!(!config(Kind::Mouse, &s).natural_scroll);
        assert_eq!(config(Kind::Touchpad, &s).profile, Acceleration::Adaptive);
        assert!(config(Kind::Touchpad, &s).natural_scroll);
        s.mouse.speed = f64::NAN;
        assert_eq!(config(Kind::Mouse, &s).speed, 0.0);
    }
}
