// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Choosing a display mode and a scale for a monitor, without the hardware,
//! so the rules can be tested.

/// What matters of a mode for choosing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeInfo {
    pub width: u16,
    pub height: u16,
    /// Millihertz.
    pub refresh: u32,
    pub preferred: bool,
}

/// The mode to use: the preferred resolution at its highest refresh rate
/// (EDID's preferred mode is often 60 Hz on a 360 Hz monitor, previous
/// attempt), or without a preferred mode the largest resolution at its
/// highest refresh rate. `None` for an empty list.
pub fn choose_mode(modes: &[ModeInfo]) -> Option<usize> {
    let size = |m: &ModeInfo| (m.width, m.height);
    let target = modes.iter().find(|m| m.preferred).map(size).or_else(|| {
        modes
            .iter()
            .map(size)
            .max_by_key(|&(w, h)| u32::from(w) * u32::from(h))
    })?;
    modes
        .iter()
        .enumerate()
        .filter(|(_, m)| size(m) == target)
        .max_by_key(|(_, m)| m.refresh)
        .map(|(i, _)| i)
}

/// A scale from the pixel density, in quarter steps from 1 to 3: about 110
/// pixels per inch is scale 1 (a 27-inch 1440p monitor); a 14-inch
/// 2880 × 1800 panel gets 2.25. Unknown sizes (projectors, some TVs) get 1.
pub fn default_scale(width_px: u16, width_mm: u32) -> f64 {
    if width_mm < 50 {
        return 1.0;
    }
    let dpi = f64::from(width_px) / (f64::from(width_mm) / 25.4);
    ((dpi / 110.0 * 4.0).round() / 4.0).clamp(1.0, 3.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: u16, height: u16, hz: u32, preferred: bool) -> ModeInfo {
        ModeInfo {
            width,
            height,
            refresh: hz * 1000,
            preferred,
        }
    }

    /// Lesson: 360 Hz monitors started at 60 Hz, EDID's preferred mode.
    #[test]
    fn the_preferred_resolution_at_its_highest_refresh() {
        let modes = [
            mode(2560, 1440, 60, true),
            mode(1920, 1080, 360, false),
            mode(2560, 1440, 360, false),
            mode(2560, 1440, 240, false),
        ];
        assert_eq!(choose_mode(&modes), Some(2));
    }

    /// Lesson: right after a replug the preferred mode was not listed yet.
    #[test]
    fn without_a_preferred_mode_the_largest() {
        let modes = [
            mode(1920, 1080, 60, false),
            mode(2560, 1440, 144, false),
            mode(2560, 1440, 60, false),
        ];
        assert_eq!(choose_mode(&modes), Some(1));
        assert_eq!(choose_mode(&[]), None);
    }

    #[test]
    fn scales_from_density() {
        assert_eq!(default_scale(2560, 597), 1.0, "27-inch 1440p");
        assert_eq!(default_scale(3840, 597), 1.5, "27-inch 4K");
        assert_eq!(default_scale(2880, 302), 2.25, "14-inch 2880 × 1800");
        assert_eq!(default_scale(2880, 280), 2.5, "13.5-inch 2880 × 1920");
        assert_eq!(default_scale(1920, 1210), 1.0, "a TV");
        assert_eq!(default_scale(1920, 0), 1.0, "size unknown");
    }
}
