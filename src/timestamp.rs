//! UTC and fixed offsets use a Gregorian date conversion with standard
//! library time types. Only system-local offsets need a platform lookup.

use crate::Timestamp;
use std::{
    fmt::{self, Write},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) fn write(out: &mut dyn Write, timestamp: SystemTime, style: Timestamp) -> fmt::Result {
    let millis = match timestamp.duration_since(UNIX_EPOCH) {
        Ok(duration) => {
            i128::from(duration.as_secs()) * 1000 + i128::from(duration.subsec_millis())
        }
        Err(error) => (-(error.duration().as_nanos() as i128)).div_euclid(1_000_000),
    };
    let seconds = millis.div_euclid(1000);
    let milliseconds = millis.rem_euclid(1000);
    let offset = offset(style, seconds);
    if !write_date(out, seconds + i128::from(offset) * 60, milliseconds)? {
        return out.write_str("timestamp-unavailable");
    }
    if offset == 0 && matches!(style, Timestamp::Utc) {
        out.write_char('Z')
    } else if offset == 0 {
        // Local lookup failure and true UTC both resolve to an explicit zero offset.
        out.write_str("+00:00")
    } else {
        let sign = if offset < 0 { '-' } else { '+' };
        let offset = offset.abs();
        write!(out, "{sign}{:02}:{:02}", offset / 60, offset % 60)
    }
}

fn offset(style: Timestamp, _seconds: i128) -> i16 {
    match style {
        Timestamp::Off | Timestamp::Utc => 0,
        Timestamp::Fixed(offset) => offset.minutes(),
        #[cfg(feature = "localtime")]
        Timestamp::Local => i64::try_from(_seconds)
            .ok()
            .and_then(|seconds| time::OffsetDateTime::from_unix_timestamp(seconds).ok())
            .and_then(|instant| time::UtcOffset::local_offset_at(instant).ok())
            .filter(|offset| offset.seconds_past_minute() == 0)
            .map_or(0, |offset| offset.whole_minutes()),
    }
}

fn write_date(out: &mut dyn Write, seconds: i128, milliseconds: i128) -> Result<bool, fmt::Error> {
    // Gregorian civil date from days since 1970, following Howard Hinnant's
    // days-to-civil algorithm. Euclidean division handles negative epochs.
    let shifted = seconds.div_euclid(86_400) + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year_day = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * year_day + 2) / 153;
    let day = year_day - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i128::from(month <= 2);
    if !(0..=9999).contains(&year) {
        return Ok(false);
    }
    let time = seconds.rem_euclid(86_400);
    let hour = time / 3600;
    let minute = time / 60 % 60;
    let second = time % 60;
    write!(
        out,
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{milliseconds:03}"
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn calendar_and_epoch_boundaries() {
        for (instant, expected) in [
            (
                UNIX_EPOCH - Duration::from_micros(1),
                "1969-12-31T23:59:59.999Z",
            ),
            (UNIX_EPOCH, "1970-01-01T00:00:00.000Z"),
            (
                UNIX_EPOCH + Duration::from_secs(951_782_400),
                "2000-02-29T00:00:00.000Z",
            ),
            (
                UNIX_EPOCH + Duration::from_secs(4_107_542_400),
                "2100-03-01T00:00:00.000Z",
            ),
        ] {
            let mut out = String::new();
            write(&mut out, instant, Timestamp::Utc).unwrap();
            assert_eq!(out, expected);
        }
        let mut out = String::new();
        let offset = crate::UtcOffset::from_minutes(-330).unwrap();
        write(&mut out, UNIX_EPOCH, Timestamp::Fixed(offset)).unwrap();
        assert_eq!(out, "1969-12-31T18:30:00.000-05:30");
    }
}
