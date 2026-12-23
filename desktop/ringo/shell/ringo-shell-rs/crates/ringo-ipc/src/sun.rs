//! NOAA Solar Calculator math (ported from `desktop/ringo/extensions/ringo-desktop/lib/sun.js`)
//! for Auto Light/Dark appearance scheduling.

pub const TOKYO_LAT: f64 = 35.6544;
pub const TOKYO_LON: f64 = 139.7447;
const HORIZON: f64 = -0.833;
const RAD: f64 = std::f64::consts::PI / 180.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PolarState {
    Day,
    Night,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SunTimes {
    /// Minutes after local midnight.
    pub sunrise: Option<f64>,
    /// Minutes after local midnight.
    pub sunset: Option<f64>,
    pub polar: Option<PolarState>,
}

fn mod_pos(value: f64, n: f64) -> f64 {
    ((value % n) + n) % n
}

pub fn julian_day(mut year: i32, mut month: i32, day: i32) -> f64 {
    if month <= 2 {
        year -= 1;
        month += 12;
    }
    let a = (year / 100) as f64;
    let b = 2.0 - a + (a / 4.0).floor();
    (365.25 * (year + 4716) as f64).floor()
        + (30.6001 * (month + 1) as f64).floor()
        + day as f64
        + b
        - 1524.5
}

fn solar_position(jd: f64) -> (f64, f64) {
    let t = (jd - 2451545.0) / 36525.0;
    let l0 = mod_pos(280.46646 + t * (36000.76983 + t * 0.0003032), 360.0);
    let m = 357.52911 + t * (35999.05029 - 0.0001537 * t);
    let e = 0.016708634 - t * (0.000042037 + 0.0000001267 * t);
    let c = (m * RAD).sin() * (1.914602 - t * (0.004817 + 0.000014 * t))
        + (2.0 * m * RAD).sin() * (0.019993 - 0.000101 * t)
        + (3.0 * m * RAD).sin() * 0.000289;
    let omega = 125.04 - 1934.136 * t;
    let lambda = l0 + c - 0.00569 - 0.00478 * (omega * RAD).sin();
    let epsilon0 =
        23.0 + (26.0 + (21.448 - t * (46.815 + t * (0.00059 - t * 0.001813))) / 60.0) / 60.0;
    let epsilon = epsilon0 + 0.00256 * (omega * RAD).cos();

    let declination = ((epsilon * RAD).sin() * (lambda * RAD).sin()).asin();
    let y = (epsilon * RAD / 2.0).tan().powi(2);
    let eq_time = 4.0 / RAD
        * (y * (2.0 * l0 * RAD).sin()
            - 2.0 * e * (m * RAD).sin()
            + 4.0 * e * y * (m * RAD).sin() * (2.0 * l0 * RAD).cos()
            - 0.5 * y * y * (4.0 * l0 * RAD).sin()
            - 1.25 * e * e * (2.0 * m * RAD).sin());
    (declination, eq_time)
}

fn hour_angle_cos(latitude: f64, declination: f64) -> f64 {
    ((90.0 - HORIZON) * RAD).cos() / ((latitude * RAD).cos() * declination.cos())
        - (latitude * RAD).tan() * declination.tan()
}

fn solar_noon(jd0: f64, longitude: f64, utc_offset_hours: f64) -> f64 {
    let mut noon = 720.0 - 4.0 * longitude + utc_offset_hours * 60.0;
    for _ in 0..2 {
        let (_, eq_time) = solar_position(jd0 + (noon - utc_offset_hours * 60.0) / 1440.0);
        noon = 720.0 - 4.0 * longitude - eq_time + utc_offset_hours * 60.0;
    }
    noon
}

fn solar_event(
    jd0: f64,
    latitude: f64,
    longitude: f64,
    utc_offset_hours: f64,
    rising: bool,
    noon: f64,
) -> Option<f64> {
    let mut minutes = noon;
    for _ in 0..3 {
        let (declination, eq_time) =
            solar_position(jd0 + (minutes - utc_offset_hours * 60.0) / 1440.0);
        let cos_h = hour_angle_cos(latitude, declination);
        if !(-1.0..=1.0).contains(&cos_h) {
            return None;
        }
        let hour_angle = cos_h.acos() / RAD;
        let event_noon = 720.0 - 4.0 * longitude - eq_time + utc_offset_hours * 60.0;
        minutes = if rising {
            event_noon - 4.0 * hour_angle
        } else {
            event_noon + 4.0 * hour_angle
        };
    }
    Some(minutes)
}

pub fn sun_times(
    year: i32,
    month: i32,
    day: i32,
    latitude: f64,
    longitude: f64,
    utc_offset_hours: f64,
) -> SunTimes {
    if !latitude.is_finite()
        || !longitude.is_finite()
        || !utc_offset_hours.is_finite()
        || latitude.abs() > 90.0
    {
        return SunTimes {
            sunrise: None,
            sunset: None,
            polar: None,
        };
    }
    let jd0 = julian_day(year, month, day);
    let noon = solar_noon(jd0, longitude, utc_offset_hours);
    let sunrise = solar_event(jd0, latitude, longitude, utc_offset_hours, true, noon);
    let sunset = solar_event(jd0, latitude, longitude, utc_offset_hours, false, noon);
    let polar = if sunrise.is_none() || sunset.is_none() {
        let (decl, _) = solar_position(jd0 + (noon - utc_offset_hours * 60.0) / 1440.0);
        if hour_angle_cos(latitude, decl) < -1.0 {
            Some(PolarState::Day)
        } else {
            Some(PolarState::Night)
        }
    } else {
        None
    };
    SunTimes {
        sunrise,
        sunset,
        polar,
    }
}

pub fn local_minutes_to_unix(
    year: i32,
    month: i32,
    day: i32,
    utc_offset_hours: f64,
    minutes: f64,
) -> i64 {
    let jd0 = julian_day(year, month, day);
    let unix_days = jd0 - 2440587.5;
    (unix_days * 86400.0 + (minutes - utc_offset_hours * 60.0) * 60.0).round() as i64
}

/// Returns whether the current local time (in Asia/Tokyo coordinates by default) is daylight.
pub fn is_light_now() -> bool {
    use chrono::{Datelike, Local, Timelike};
    let now = Local::now();
    let offset_hours = now.offset().local_minus_utc() as f64 / 3600.0;
    let st = sun_times(
        now.year(),
        now.month() as i32,
        now.day() as i32,
        TOKYO_LAT,
        TOKYO_LON,
        offset_hours,
    );
    match (st.sunrise, st.sunset, st.polar) {
        (Some(sr), Some(ss), _) => {
            let cur_min = now.hour() as f64 * 60.0 + now.minute() as f64;
            cur_min >= sr && cur_min < ss
        }
        (_, _, Some(PolarState::Day)) => true,
        (_, _, Some(PolarState::Night)) => false,
        _ => {
            let h = now.hour();
            (7..19).contains(&h)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokyo_solstice_times_are_accurate() {
        // Summer solstice 2026-06-21: sunrise ~04:26, sunset ~19:00 JST
        let summer = sun_times(2026, 6, 21, TOKYO_LAT, TOKYO_LON, 9.0);
        let sr = summer.sunrise.unwrap();
        let ss = summer.sunset.unwrap();
        assert!((260.0..275.0).contains(&sr), "summer sunrise {sr}");
        assert!((1135.0..1150.0).contains(&ss), "summer sunset {ss}");

        // Winter solstice 2026-12-21: sunrise ~06:47, sunset ~16:31 JST
        let winter = sun_times(2026, 12, 21, TOKYO_LAT, TOKYO_LON, 9.0);
        let wsr = winter.sunrise.unwrap();
        let wss = winter.sunset.unwrap();
        assert!((400.0..415.0).contains(&wsr), "winter sunrise {wsr}");
        assert!((985.0..1000.0).contains(&wss), "winter sunset {wss}");
    }

    #[test]
    fn polar_latitudes_do_not_nan() {
        let midnight_sun = sun_times(2026, 6, 21, 78.0, 15.0, 2.0);
        assert_eq!(midnight_sun.polar, Some(PolarState::Day));
        let polar_night = sun_times(2026, 12, 21, 78.0, 15.0, 1.0);
        assert_eq!(polar_night.polar, Some(PolarState::Night));
    }
}
