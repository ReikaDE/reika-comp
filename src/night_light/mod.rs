// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Night light: warmer colors in the evening.
//!
//! It is a curve in the GPU's output ([`Curve`]), not part of the drawing:
//! it costs nothing, fullscreen programs still go straight to the screen,
//! and captures keep their true colors. How warm it is follows the schedule
//! by itself ([`scheduled`]); the action `night-light` overrides that until
//! the schedule has come to the same.

pub mod clock;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use smithay::reexports::calloop::{
    RegistrationToken,
    timer::{TimeoutAction, Timer},
};

use crate::state::Reika;
use clock::Place;

/// The white of the screen itself.
const NEUTRAL: f64 = 6500.0;
/// The change in the evening and in the morning, with fixed times.
const RAMP: f64 = 30.0 * 60.0;
/// The sun's upper edge at the horizon, with the air bending its light.
const SUNSET: f64 = -0.833;
/// Where it is dark enough for the full effect: the end of civil twilight.
const DARK: f64 = -6.0;
/// How often the schedule is looked at. A new curve can cost a frame, so not
/// more often; a step is still hard to see.
const LOOK: Duration = Duration::from_secs(60);
/// A larger step than this, in mired, is a sudden change, and fades. The
/// schedule's own reach 12, at the lowest temperature in the tropics.
const STEP: f64 = 15.0;
const FADE: Duration = Duration::from_secs(1);
const FADE_STEP: Duration = Duration::from_millis(40);
/// How long a new temperature shows, whatever the schedule says.
const PREVIEW: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    pub enabled: bool,
    /// In kelvins; lower is warmer.
    pub temperature: u32,
    pub schedule: Schedule,
    /// "HH:MM", for [`Schedule::Times`].
    pub from: Time,
    pub to: Time,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Schedule {
    #[default]
    Sun,
    Times,
    Always,
}

/// A time of day, in minutes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Time(u32);

impl TryFrom<String> for Time {
    type Error = String;

    fn try_from(text: String) -> Result<Time, String> {
        let parse = || {
            let (hours, minutes) = text.split_once(':')?;
            let number = |t: &str| {
                let digits = (1..=2).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit());
                digits.then(|| t.parse::<u32>().ok()).flatten()
            };
            let (hours, minutes) = (number(hours)?, number(minutes)?);
            (hours < 24 && minutes < 60).then_some(Time(hours * 60 + minutes))
        };
        parse().ok_or_else(|| format!("{text:?} is no time of day, such as \"20:00\""))
    }
}

/// How warm the schedule wants it, from 0 to 1. `local` is the seconds since
/// midnight; without a place, the sun's schedule goes by the fixed times.
fn scheduled(settings: &Settings, time: f64, local: f64, place: Option<Place>) -> f64 {
    const DAY: f64 = 86400.0;
    if !settings.enabled {
        return 0.0;
    }
    match (settings.schedule, place) {
        (Schedule::Always, _) => 1.0,
        (Schedule::Sun, Some(place)) => {
            ((SUNSET - clock::sun_height(time, place)) / (SUNSET - DARK)).clamp(0.0, 1.0)
        }
        (Schedule::Sun, None) | (Schedule::Times, _) => {
            let [from, to] = [settings.from, settings.to].map(|t| f64::from(t.0) * 60.0);
            let length = (to - from).rem_euclid(DAY);
            if length == 0.0 {
                return 1.0;
            }
            let since = (local - from).rem_euclid(DAY);
            // Short nights and short days still reach the end of the change.
            let ramp = RAMP.min(length).min(DAY - length);
            if since < length {
                (since / ramp).min(1.0)
            } else {
                (1.0 - (since - length) / ramp).max(0.0)
            }
        }
    }
}

/// What the GPU multiplies the encoded red, green, and blue by.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Curve(pub [f32; 3]);

impl Curve {
    pub const NEUTRAL: Curve = Curve([1.0; 3]);

    /// White at a color temperature, against the screen's own.
    pub fn of(kelvin: f64) -> Curve {
        if kelvin >= NEUTRAL {
            return Curve::NEUTRAL;
        }
        let (warm, neutral) = (black_body(kelvin), black_body(NEUTRAL));
        let gains = [0, 1, 2].map(|i| (warm[i] / neutral[i]).max(0.0));
        let most = gains.into_iter().fold(0.0, f64::max);
        // The screen's own curve is close to a power of 2.2.
        Curve(gains.map(|g| (g / most).powf(1.0 / 2.2) as f32))
    }

    /// The table a GPU takes, with this many entries: red, green, blue, and
    /// nothing, each up to 65535.
    pub fn table(&self, entries: usize) -> Vec<[u16; 4]> {
        let last = entries.saturating_sub(1).max(1) as f32;
        (0..entries)
            .map(|i| {
                let [r, g, b] = self
                    .0
                    .map(|gain| (i as f32 / last * gain * 65535.0).round() as u16);
                [r, g, b, 0]
            })
            .collect()
    }
}

/// Linear sRGB of a black body, by the cubic approximation of its line in
/// the CIE 1931 diagram (Kim et al., 1667 to 25000 K).
fn black_body(kelvin: f64) -> [f64; 3] {
    let t = 1000.0 / kelvin.clamp(1667.0, 25000.0);
    let cubic = |[a, b, c, d]: [f64; 4], x: f64| ((a * x + b) * x + c) * x + d;
    let x = if kelvin <= 4000.0 {
        cubic([-0.266_123_9, -0.234_358_9, 0.877_695_6, 0.179_910], t)
    } else {
        cubic([-3.025_846_9, 2.107_037_9, 0.222_634_7, 0.240_390], t)
    };
    let y = if kelvin <= 2222.0 {
        cubic([-1.106_381_4, -1.348_110_20, 2.185_558_32, -0.202_196_83], x)
    } else if kelvin <= 4000.0 {
        cubic([-0.954_947_6, -1.374_185_93, 2.091_370_15, -0.167_488_67], x)
    } else {
        cubic([3.081_758_0, -5.873_386_70, 3.751_129_97, -0.370_014_83], x)
    };
    let (big_x, big_z) = (x / y, (1.0 - x - y) / y);
    [
        3.240_454_2 * big_x - 1.537_138_5 - 0.498_531_4 * big_z,
        -0.969_266_0 * big_x + 1.876_010_8 + 0.041_556_0 * big_z,
        0.055_643_4 * big_x - 0.204_025_9 + 1.057_225_2 * big_z,
    ]
}

/// Equal steps of it look about alike, unlike kelvins.
fn mired(kelvin: f64) -> f64 {
    1e6 / kelvin
}

/// The state of it (`Reika::night_light`).
#[derive(Debug)]
pub struct NightLight {
    /// Switched by hand, until the schedule has come to the same.
    by_hand: Option<ByHand>,
    /// The time zone last seen, and its place.
    zone: Option<(Option<String>, Option<Place>)>,
    preview: Option<Instant>,
    /// What shows now, in mired, and the change under way: from where, and
    /// since when.
    shown: f64,
    fade: Option<(f64, Instant)>,
    timer: Option<RegistrationToken>,
    /// When the schedule was looked at last.
    looked: SystemTime,
}

#[derive(Debug, Clone, Copy)]
struct ByHand {
    on: bool,
    /// How far the schedule was from it last, and whether it came closer.
    gap: f64,
    nearing: bool,
}

impl ByHand {
    fn new(on: bool) -> ByHand {
        ByHand {
            on,
            gap: f64::INFINITY,
            nearing: false,
        }
    }
}

impl Default for NightLight {
    fn default() -> Self {
        NightLight {
            by_hand: None,
            zone: None,
            preview: None,
            shown: mired(NEUTRAL),
            fade: None,
            timer: None,
            looked: UNIX_EPOCH,
        }
    }
}

impl NightLight {
    /// What the outputs should show now.
    pub fn curve(&self) -> Curve {
        Curve::of(1e6 / self.shown)
    }

    fn place(&mut self) -> Option<Place> {
        let zone = clock::zone();
        if let Some((known, place)) = &self.zone
            && *known == zone
        {
            return *place;
        }
        let place = zone.as_deref().and_then(clock::place_of);
        match place {
            Some(_) => tracing::info!(?zone, "night light goes by the sun there"),
            None => tracing::warn!(
                ?zone,
                "no place for the time zone; night light goes by the fixed times"
            ),
        }
        self.zone = Some((zone, place));
        place
    }

    /// How warm it should be now, from 0 to 1.
    fn level(&mut self, settings: &Settings, now: Instant) -> f64 {
        if self.preview.is_some_and(|until| now < until) {
            return 1.0;
        }
        self.preview = None;
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let by_sun = settings.enabled && settings.schedule == Schedule::Sun;
        let place = if by_sun { self.place() } else { None };
        let level = scheduled(settings, time, clock::local_seconds(time), place);
        self.with_hand(level)
    }

    /// The schedule's level, or what was switched by hand. That ends once the
    /// schedule is there, or turns back before it: summer nights in the north
    /// do not get fully dark.
    fn with_hand(&mut self, scheduled: f64) -> f64 {
        let Some(hand) = &mut self.by_hand else {
            return scheduled;
        };
        let wanted = f64::from(u8::from(hand.on));
        let gap = (scheduled - wanted).abs();
        if hand.nearing && gap > hand.gap {
            self.by_hand = None;
            return scheduled;
        }
        hand.nearing |= hand.gap.is_finite() && gap < hand.gap;
        hand.gap = gap;
        if gap == 0.0 {
            self.by_hand = None;
        }
        wanted
    }

    /// Moves what shows toward a target. When to do so again.
    fn step(&mut self, target: f64, now: Instant) -> Duration {
        if self.fade.is_none() && (target - self.shown).abs() > STEP {
            self.fade = Some((self.shown, now));
        }
        if let Some((from, since)) = self.fade {
            let part = now.saturating_duration_since(since).as_secs_f64() / FADE.as_secs_f64();
            if part < 1.0 {
                self.shown = from + (target - from) * part;
                return FADE_STEP;
            }
            self.fade = None;
        }
        self.shown = target;
        LOOK
    }
}

impl Reika {
    /// The action `night-light`: on or off, whatever the schedule says.
    pub fn toggle_night_light(&mut self) {
        let settings = self.settings.night_light.clone();
        let night = &mut self.night_light;
        night.preview = None;
        let on = night.level(&settings, Instant::now()) <= 0.5;
        night.by_hand = Some(ByHand::new(on));
        tracing::info!(on, "night light switched by hand");
        self.update_night_light();
    }

    /// Changed settings: a new temperature shows at once, also in the
    /// daytime.
    pub fn night_light_changed(&mut self, old: &Settings) {
        let new = &self.settings.night_light;
        let same_but_warmth = Settings {
            temperature: new.temperature,
            ..old.clone()
        } == *new;
        if !same_but_warmth {
            self.night_light.by_hand = None;
            self.night_light.preview = None;
        } else if new.enabled {
            self.night_light.preview = Some(Instant::now() + PREVIEW);
        }
        self.update_night_light();
    }

    /// Runs after every round. The timer stands still while the computer
    /// sleeps, so the clock tells when a look is due after that.
    pub fn refresh_night_light(&mut self) {
        let night = &self.night_light;
        let asleep = || night.looked.elapsed().is_ok_and(|since| since > 2 * LOOK);
        if night.timer.is_some() && asleep() {
            self.update_night_light();
        }
        self.backend.show_curve(self.night_light.curve());
    }

    /// Looks at the schedule, and shows what it says. Runs again by itself
    /// for as long as there is something to do.
    pub fn update_night_light(&mut self) {
        if let Some(timer) = self.night_light.timer.take() {
            self.loop_handle.remove(timer);
        }
        let Some(next) = self.step_night_light() else {
            return;
        };
        let timer = self
            .loop_handle
            .insert_source(Timer::from_duration(next), |_, _, state| {
                match state.step_night_light() {
                    Some(next) => TimeoutAction::ToDuration(next),
                    None => {
                        state.night_light.timer = None;
                        TimeoutAction::Drop
                    }
                }
            });
        self.night_light.timer = timer.ok();
    }

    fn step_night_light(&mut self) -> Option<Duration> {
        let settings = self.settings.night_light.clone();
        let warm = f64::from(settings.temperature).clamp(1700.0, NEUTRAL);
        let (night, now) = (&mut self.night_light, Instant::now());
        night.looked = SystemTime::now();
        let level = night.level(&settings, now);
        let target = mired(NEUTRAL) + (mired(warm) - mired(NEUTRAL)) * level;
        let next = night.step(target, now);
        let next = match night.preview {
            Some(until) => next.min(until.saturating_duration_since(now) + Duration::from_millis(1)),
            None => next,
        };
        let idle = !settings.enabled && night.by_hand.is_none() && night.fade.is_none();
        (!idle).then_some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn times(from: &str, to: &str) -> Settings {
        Settings {
            enabled: true,
            temperature: 4000,
            schedule: Schedule::Times,
            from: from.to_string().try_into().unwrap(),
            to: to.to_string().try_into().unwrap(),
        }
    }

    fn at(settings: &Settings, hour: f64) -> f64 {
        scheduled(settings, 0.0, hour * 3600.0, None)
    }

    #[test]
    fn fixed_times() {
        let night = times("20:00", "07:00");
        for (hour, level) in [
            (19.9, 0.0),
            (20.25, 0.5),
            (20.5, 1.0),
            (0.0, 1.0),
            (6.9, 1.0),
            (7.25, 0.5),
            (7.6, 0.0),
            (12.0, 0.0),
        ] {
            assert!((at(&night, hour) - level).abs() < 1e-9, "{hour}");
        }
        // Within a day, and a short one.
        assert_eq!(at(&times("13:00", "15:00"), 14.0), 1.0);
        assert_eq!(at(&times("13:00", "15:00"), 2.0), 0.0);
        assert!((at(&times("13:00", "13:10"), 13.0 + 1.0 / 12.0) - 0.5).abs() < 1e-9);
        assert_eq!(at(&times("13:00", "13:00"), 2.0), 1.0);
        let off = Settings {
            enabled: false,
            ..night
        };
        assert_eq!(at(&off, 0.0), 0.0);
    }

    #[test]
    fn by_the_sun() {
        let settings = Settings {
            schedule: Schedule::Sun,
            ..times("20:00", "07:00")
        };
        let london = Some(Place {
            latitude: 51.5074,
            longitude: -0.1278,
        });
        // 2026-12-21, sunset at 15:53 UTC.
        let level = |hour: f64| scheduled(&settings, 20808.0 * 86400.0 + hour * 3600.0, 0.0, london);
        assert_eq!(level(12.0), 0.0);
        assert_eq!(level(15.8), 0.0);
        assert!(level(16.2) > 0.2 && level(16.2) < 0.8, "{}", level(16.2));
        assert_eq!(level(17.0), 1.0);
        // Without a place, by the times.
        assert_eq!(at(&settings, 0.0), 1.0);
    }

    #[test]
    fn times_of_day() {
        for text in ["", "24:00", "7", "12:60", "+1:00", "1:2:3", "-1:00", "012:00"] {
            assert!(Time::try_from(text.to_string()).is_err(), "{text:?}");
        }
        assert_eq!(Time::try_from("7:05".to_string()), Ok(Time(425)));
    }

    #[test]
    fn warmer_takes_blue_then_green() {
        assert_eq!(Curve::of(6500.0), Curve::NEUTRAL);
        let mut last = Curve::NEUTRAL.0;
        for kelvin in [6000.0, 5000.0, 4000.0, 3000.0, 2500.0] {
            let [r, g, b] = Curve::of(kelvin).0;
            assert_eq!(r, 1.0);
            assert!(
                g < last[1] && b < last[2] && b < g && b >= 0.0,
                "{kelvin}: {g} {b}"
            );
            last = [r, g, b];
        }
        // No jump where one approximation ends and the next begins.
        let [a, b] = [3999.0, 4001.0].map(|k| Curve::of(k).0);
        assert!((a[1] - b[1]).abs() < 0.002 && (a[2] - b[2]).abs() < 0.002);
    }

    #[test]
    fn tables() {
        let table = Curve([1.0, 0.5, 0.0]).table(256);
        assert_eq!((table.len(), table[0]), (256, [0; 4]));
        assert_eq!(table[255], [65535, 32768, 0, 0]);
        assert_eq!(Curve::NEUTRAL.table(256)[128], [32896, 32896, 32896, 0]);
    }

    #[test]
    fn by_hand_until_the_schedule_agrees() {
        let mut night = NightLight {
            by_hand: Some(ByHand::new(true)),
            ..NightLight::default()
        };
        // Switched on in the afternoon: it stays through the change.
        assert_eq!(night.with_hand(0.0), 1.0);
        assert_eq!(night.with_hand(0.4), 1.0);
        assert_eq!(night.with_hand(1.0), 1.0);
        assert_eq!(night.with_hand(0.9), 0.9, "and the morning comes as usual");
        // Off for tonight.
        night.by_hand = Some(ByHand::new(false));
        assert_eq!(night.with_hand(1.0), 0.0);
        assert_eq!(night.with_hand(0.0), 0.0);
        assert_eq!(night.with_hand(0.1), 0.1);
        // Off early in the evening, while it still gets darker.
        night.by_hand = Some(ByHand::new(false));
        for level in [0.6, 0.8, 1.0, 1.0, 0.5] {
            assert_eq!(night.with_hand(level), 0.0);
        }
        // On, in a night that does not get fully dark.
        night.by_hand = Some(ByHand::new(true));
        for level in [0.0, 0.3, 0.8, 0.8] {
            assert_eq!(night.with_hand(level), 1.0);
        }
        assert_eq!(night.with_hand(0.7), 0.7);
    }

    #[test]
    fn sudden_changes_fade() {
        let mut night = NightLight::default();
        let (start, now) = (night.shown, Instant::now());
        assert_eq!(night.step(start + 1.0, now), LOOK);
        assert_eq!(night.shown, start + 1.0);
        assert_eq!(night.step(start + 101.0, now), FADE_STEP);
        assert_eq!(night.shown, start + 1.0);
        night.step(start + 101.0, now + FADE / 2);
        assert!((night.shown - (start + 51.0)).abs() < 1e-6);
        assert_eq!(night.step(start + 101.0, now + FADE), LOOK);
        assert_eq!(night.shown, start + 101.0);
    }
}
