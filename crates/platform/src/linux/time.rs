//! Local time, by the C library's calendar (`localtime_r`): the system's time zone and daylight
//! saving rules as `/etc/localtime` and `TZ` give them, with no time zone database of Arke's own.
//! Thread-safe (every call converts on its own), and it reads no file after the first call.

use std::time::{SystemTime, UNIX_EPOCH};

use libc::{localtime_r, time_t, tm};

/// Seconds of `time` since the epoch, for the times the calendar knows (1970 on).
fn seconds(time: SystemTime) -> Option<time_t> {
    i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()
}

/// `secs` in local time.
fn broken_down(secs: time_t) -> Option<tm> {
    // SAFETY: `tm` is plain integers and pointers to the C library's own text; all zeros is a
    // value the call overwrites or leaves.
    let mut out: tm = unsafe { std::mem::zeroed() };
    // SAFETY: `secs` is a `time_t` value and `out` is alive for the call, which fills it.
    let filled = unsafe { localtime_r(&raw const secs, &raw mut out) };
    // Null when the time is out of the calendar's range.
    (!filled.is_null()).then_some(out)
}

/// `time` in local time: `(year, month 1..=12, day 1..=31, hour, minute, second)`. `None` before
/// 1970 and where the calendar has no answer.
pub fn local_parts(time: SystemTime) -> Option<[u16; 6]> {
    let parts = broken_down(seconds(time)?)?;
    let field = |value: i32| u16::try_from(value).ok();
    Some([
        field(parts.tm_year + 1900)?,
        field(parts.tm_mon + 1)?,
        field(parts.tm_mday)?,
        field(parts.tm_hour)?,
        field(parts.tm_min)?,
        field(parts.tm_sec)?,
    ])
}

/// Seconds east of UTC of the local time zone at `time`, daylight saving included. Rounded to
/// whole minutes, as the zones are.
pub fn utc_offset(time: SystemTime) -> Option<i64> {
    let offset = broken_down(seconds(time)?)?.tm_gmtoff;
    Some((offset as f64 / 60.).round() as i64 * 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The epoch is 1970-01-01 in local time too, except where the zone is behind UTC, where it
    /// is still New Year's Eve; its time of day is the zone's offset.
    #[test]
    fn the_epoch_is_in_1970() {
        let parts = local_parts(UNIX_EPOCH).unwrap();
        let offset = utc_offset(UNIX_EPOCH).unwrap();
        assert!(matches!(
            (parts[0], parts[1], parts[2]),
            (1970, 1, _) | (1969, 12, 31)
        ));
        let time_of_day =
            i64::from(parts[3]) * 3600 + i64::from(parts[4]) * 60 + i64::from(parts[5]);
        let days = if parts[0] == 1969 { -1 } else { 0 };
        assert_eq!(days * 86_400 + time_of_day, offset);
    }

    /// Whatever the zone, local time read as UTC is the UTC time plus the offset.
    #[test]
    fn the_offset_is_what_local_time_differs_by() {
        let now = SystemTime::now();
        let [year, month, day, hour, minute, second] = local_parts(now).unwrap();
        let days =
            arke_core::time::days_from_civil(i64::from(year), i64::from(month), i64::from(day));
        let local_as_utc =
            days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second);
        let utc = i64::try_from(now.duration_since(UNIX_EPOCH).unwrap().as_secs()).unwrap();
        // The offset is whole minutes; the second the parts were taken in may have ticked.
        let diff = local_as_utc - utc - utc_offset(now).unwrap();
        assert!(diff.abs() <= 60, "diff {diff}");
    }

    #[test]
    fn before_the_epoch_there_is_nothing() {
        assert_eq!(local_parts(UNIX_EPOCH - Duration::from_secs(1)), None);
        assert_eq!(utc_offset(UNIX_EPOCH - Duration::from_secs(1)), None);
    }
}
