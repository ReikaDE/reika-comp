// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Where the sun is, and the local time. The place is the main city of the
//! time zone, from the time zone database, so nothing asks where the
//! computer is, and a new time zone is enough on a trip.

use std::path::Path;

/// Degrees, north and east positive.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub latitude: f64,
    pub longitude: f64,
}

const DATABASE: &str = "/usr/share/zoneinfo";

/// The system's time zone, such as `Europe/Berlin`.
pub fn zone() -> Option<String> {
    if let Some(zone) = std::env::var("TZ").ok().filter(|z| !z.is_empty()) {
        return Some(zone.trim_start_matches(':').to_string());
    }
    let link = std::fs::read_link("/etc/localtime").ok()?;
    let (_, zone) = link.to_str()?.split_once("zoneinfo/")?;
    Some(zone.to_string())
}

/// The main city of a time zone; none for one like UTC.
pub fn place_of(zone: &str) -> Option<Place> {
    let read = |file: &str| std::fs::read_to_string(Path::new(DATABASE).join(file)).unwrap_or_default();
    let table = read("zone.tab");
    place_in(&table, zone).or_else(|| place_in(&table, &renamed(&read("tzdata.zi"), zone)?))
}

/// A zone's line in `zone.tab`: country, place, zone, and comments.
fn place_in(table: &str, zone: &str) -> Option<Place> {
    table.lines().filter(|l| !l.starts_with('#')).find_map(|line| {
        let mut fields = line.split('\t').skip(1);
        let place = fields.next()?;
        (fields.next()? == zone).then(|| parse_place(place)).flatten()
    })
}

/// The present name of a zone with an old one (`L NEW OLD` in `tzdata.zi`).
fn renamed(rules: &str, zone: &str) -> Option<String> {
    rules.lines().find_map(|line| {
        let mut fields = line.strip_prefix("L ")?.split(' ');
        let name = fields.next()?;
        (fields.next()? == zone).then(|| name.to_string())
    })
}

/// ISO 6709: `+DDMM+DDDMM` or `+DDMMSS+DDDMMSS`.
fn parse_place(text: &str) -> Option<Place> {
    let at = text.get(1..)?.find(['+', '-'])? + 1;
    let (latitude, longitude) = text.split_at(at);
    let degrees = |text: &str, digits: usize| {
        let sign = if text.starts_with('-') { -1.0 } else { 1.0 };
        let text = text.get(1..)?;
        let part = |from: usize, to: usize| text.get(from..to)?.parse::<f64>().ok();
        let seconds = part(digits + 2, digits + 4).unwrap_or(0.0);
        Some(sign * (part(0, digits)? + part(digits, digits + 2)? / 60.0 + seconds / 3600.0))
    };
    Some(Place {
        latitude: degrees(latitude, 2)?,
        longitude: degrees(longitude, 3)?,
    })
}

/// How high the sun stands, in degrees, `time` seconds after 1970 (UTC). By
/// the Astronomical Almanac's short formula, to about 0.01°.
pub fn sun_height(time: f64, place: Place) -> f64 {
    // Days since noon on 2000-01-01.
    let days = time / 86400.0 - 10957.5;
    let anomaly = (357.529 + 0.985_600_28 * days).to_radians();
    let mean = 280.459 + 0.985_647_36 * days;
    let longitude = (mean + 1.915 * anomaly.sin() + 0.020 * (2.0 * anomaly).sin()).to_radians();
    let tilt = (23.439 - 0.000_000_36 * days).to_radians();
    let ascension = (tilt.cos() * longitude.sin()).atan2(longitude.cos());
    let declination = (tilt.sin() * longitude.sin()).asin();
    let sidereal = (18.697_374_558 + 24.065_709_824_419_08 * days) * 15.0;
    let hour = (sidereal + place.longitude).to_radians() - ascension;
    let latitude = place.latitude.to_radians();
    (latitude.sin() * declination.sin() + latitude.cos() * declination.cos() * hour.cos())
        .asin()
        .to_degrees()
}

/// Seconds since midnight, local time. Follows a new time zone.
pub fn local_seconds(time: f64) -> f64 {
    unsafe extern "C" {
        fn tzset();
    }
    let seconds = time.floor() as libc::time_t;
    // Safety: all zeros are valid, and `localtime_r` fills it in. `tzset`
    // reads the zone again; nothing here changes the environment meanwhile.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        tzset();
        libc::localtime_r(&seconds, &mut tm);
        tm
    };
    f64::from(tm.tm_hour * 3600 + tm.tm_min * 60 + tm.tm_sec)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "# comment\nDE\t+5230+01322\tEurope/Berlin\tmost of Germany\n\
        JP\t+353916+1394441\tAsia/Tokyo\nIN\t+2232+08822\tAsia/Kolkata\n\
        AR\t-3436-05827\tAmerica/Argentina/Buenos_Aires\tBuenos Aires\n";

    /// When the sun's upper edge crosses the horizon, within a day.
    fn crossings(midnight: f64, place: Place) -> Vec<f64> {
        let up = |t: f64| sun_height(t, place) > -0.833;
        (0..24 * 60)
            .map(|m| midnight + f64::from(m) * 60.0)
            .filter(|t| up(*t) != up(t + 60.0))
            .map(|t| (t - midnight) / 60.0)
            .collect()
    }

    #[test]
    fn places_of_zones() {
        let berlin = place_in(TABLE, "Europe/Berlin").unwrap();
        assert!((berlin.latitude - 52.5).abs() < 1e-9);
        assert!((berlin.longitude - 13.3667).abs() < 1e-3);
        let tokyo = place_in(TABLE, "Asia/Tokyo").unwrap();
        assert!((tokyo.latitude - 35.6544).abs() < 1e-3);
        let south_west = place_in(TABLE, "America/Argentina/Buenos_Aires").unwrap();
        assert!(south_west.latitude < -34.0 && south_west.longitude < -58.0);
        assert_eq!(place_in(TABLE, "UTC"), None);
        let old = renamed("R x\nL Asia/Kolkata Asia/Calcutta\n", "Asia/Calcutta");
        assert_eq!(old.as_deref(), Some("Asia/Kolkata"));
    }

    /// Against published times (minutes after midnight UTC), to 3 minutes.
    #[test]
    fn sunrise_and_sunset() {
        let day = |days: f64| days * 86400.0;
        for (midnight, latitude, longitude, expected) in [
            // London, 2026-06-21: 03:43 and 20:21 UTC.
            (day(20625.0), 51.5074, -0.1278, vec![223.0, 1221.0]),
            // London, 2026-12-21: 08:03 and 15:53 UTC.
            (day(20808.0), 51.5074, -0.1278, vec![483.0, 953.0]),
            // Sydney, 2026-12-21: sunset 20:05 and sunrise 05:41 (UTC+11).
            (day(20808.0), -33.8688, 151.2093, vec![545.0, 1121.0]),
        ] {
            let place = Place { latitude, longitude };
            let found = crossings(midnight, place);
            assert_eq!(found.len(), expected.len(), "{found:?}");
            for (found, expected) in found.iter().zip(&expected) {
                assert!((found - expected).abs() <= 3.0, "{found} {expected}");
            }
        }
        // Tromsø has none in June.
        let tromso = Place {
            latitude: 69.65,
            longitude: 18.96,
        };
        assert!(crossings(day(20625.0), tromso).is_empty());
    }
}
