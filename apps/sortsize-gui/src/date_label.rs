//! Presentation only: Gregorian dates, in local time except `sortable_utc`.
use sortsize_core::MetadataValue;
use std::time::{SystemTime, UNIX_EPOCH};

/// The date of a file in the tables and the reports: to the second, in local
/// time (0.7). The machine exports keep the exact UTC instant.
pub(crate) fn format_date(date: MetadataValue<SystemTime>) -> String {
    match known(date) {
        Ok(value) => {
            // Euclidean division: epoch - 1 ns is in the preceding second.
            let seconds = unix_ns(value).div_euclid(1_000_000_000);
            second_label(seconds + i128::from(local_offset(seconds)))
        }
        Err(label) => label,
    }
}

/// The same date to the minute, in local time, for the search results. The
/// exports stay in UTC.
pub(crate) fn format_local_minute(date: MetadataValue<SystemTime>) -> String {
    match known(date) {
        Ok(value) => {
            let seconds = unix_ns(value).div_euclid(1_000_000_000);
            minute_label(seconds + i128::from(local_offset(seconds)))
        }
        Err(label) => label,
    }
}

/// A date recorded to the second, in local time: the saved measures (0.7).
pub(crate) fn local_second(seconds: i64) -> String {
    second_label(local_seconds(seconds))
}

/// Seconds since the epoch as a local clock would count them, to compare days.
pub(crate) fn local_seconds(seconds: i64) -> i128 {
    let seconds = i128::from(seconds);
    seconds + i128::from(local_offset(seconds))
}

/// `UTC+01:00`, the offset in force at that instant: a report is read elsewhere.
pub(crate) fn zone_label(seconds: i64) -> String {
    offset_label(local_offset(i128::from(seconds)))
}

fn offset_label(offset: i32) -> String {
    let minutes = offset.unsigned_abs() / 60;
    let sign = if offset < 0 { '-' } else { '+' };
    format!("UTC{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

fn second_label(seconds: i128) -> String {
    format!("{}:{:02}", minute_label(seconds), seconds.rem_euclid(60))
}

fn minute_label(seconds: i128) -> String {
    let time = seconds.rem_euclid(86_400);
    format!(
        "{} {:02}:{:02}",
        day_label(seconds.div_euclid(86_400)),
        time / 3600,
        time / 60 % 60,
    )
}

/// Seconds to add to a UTC instant for local time; 0 outside the range of
/// the time zone rules.
fn local_offset(seconds: i128) -> i32 {
    use chrono::Offset as _;
    i64::try_from(seconds)
        .ok()
        .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
        .map_or(0, |utc| utc.with_timezone(&chrono::Local).offset().fix().local_minus_utc())
}

fn known(date: MetadataValue<SystemTime>) -> Result<SystemTime, String> {
    Err(match date {
        MetadataValue::Known { value, .. } => return Ok(value),
        MetadataValue::Unknown => tr!("Unknown").into(),
        MetadataValue::Unsupported => tr!("Unsupported").into(),
        MetadataValue::AccessDenied => tr!("Access denied").into(),
        MetadataValue::NotCollected => tr!("Not collected").into(),
        // Future availability states must never invent an instant.
        _ => tr!("Unknown").into(),
    })
}

fn day_label(days_since_epoch: i128) -> String {
    let (year, month, day) = civil_date(days_since_epoch);
    let year = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        format!("{year:+07}")
    };
    // Localize only the selected month for each visible timestamp.
    let month = match month {
        1 => tr!("Jan"),
        2 => tr!("Feb"),
        3 => tr!("Mar"),
        4 => tr!("Apr"),
        5 => tr!("May"),
        6 => tr!("Jun"),
        7 => tr!("Jul"),
        8 => tr!("Aug"),
        9 => tr!("Sep"),
        10 => tr!("Oct"),
        11 => tr!("Nov"),
        12 => tr!("Dec"),
        _ => unreachable!("Gregorian month is in 1..=12"),
    };
    format!("{day:02} {month} {year}")
}

/// Signed nanoseconds since the Unix epoch, exact before 1970 too.
pub(crate) fn unix_ns(value: SystemTime) -> i128 {
    match value.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    }
}

/// `YYYY-MM-DD HH:MM:SS` in UTC, not localized: spreadsheets read it as a
/// date and it sorts as text (E06 exports).
pub(crate) fn sortable_utc(value: SystemTime) -> String {
    let seconds = unix_ns(value).div_euclid(1_000_000_000);
    let time = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_date(seconds.div_euclid(86_400));
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        time / 3600,
        time / 60 % 60,
        time % 60,
    )
}

// Proleptic Gregorian calendar: March-based years grouped in 400-year eras.
// All intermediates fit i128 for SystemTime's u64 duration range. No unsigned
// epoch conversion, local timezone, locale state or date-range fallback to zero.
fn civil_date(days_since_epoch: i128) -> (i128, i128, i128) {
    let shifted = days_since_epoch + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = march_month + if march_month < 10 { 3 } else { -9 };
    year += i128::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sortsize_core::ValueAccuracy;
    use std::time::Duration;

    fn label(value: SystemTime) -> String {
        format_date(MetadataValue::Known {
            value,
            accuracy: ValueAccuracy::Exact,
        })
    }

    #[test]
    fn dates_stop_at_the_second_in_local_time_even_before_the_epoch() {
        assert_eq!(second_label(0), "01 janv. 1970 00:00:00");
        assert_eq!(second_label(-1), "31 déc. 1969 23:59:59");
        assert_eq!(second_label(-315_619_200), "01 janv. 1960 00:00:00");
        assert_eq!(second_label(951_827_696), "29 févr. 2000 12:34:56");
        // The fraction is dropped towards the past, never rounded to the next
        // second; the offset is the one of the date shown.
        for (value, seconds) in [
            (UNIX_EPOCH - Duration::from_nanos(100), -1),
            (UNIX_EPOCH + Duration::new(951_827_696, 765_432_100), 951_827_696),
            (UNIX_EPOCH + Duration::new(1_784_116_800, 999_999_900), 1_784_116_800),
        ] {
            assert_eq!(label(value), local_second(seconds));
            assert!(!label(value).contains("UTC"));
        }
        for (days, expected) in [
            (-719_528, (0, 1, 1)),
            (-25_567, (1900, 1, 1)),
            (47_541, (2100, 3, 1)),
            (2_932_897, (10_000, 1, 1)),
            (-719_529, (-1, 12, 31)),
        ] {
            assert_eq!(civil_date(days), expected);
        }
    }

    #[test]
    fn effective_locale_policy_is_unambiguous_for_fr_us_and_gb() {
        use crate::{locale::LanguagePreference, presentation::Context};
        for (system, expected) in [
            ("fr_FR", "29 févr. 2000 12:34:56"),
            ("fr_CA", "29 févr. 2000 12:34:56"),
            ("en_US", "29 Feb 2000 12:34:56"),
            ("en_GB", "29 Feb 2000 12:34:56"),
            ("de_DE", "29 Feb. 2000 12:34:56"),
            ("de_CH", "29 Feb. 2000 12:34:56"),
            ("es_ES", "29 feb 2000 12:34:56"),
            ("es_MX", "29 feb 2000 12:34:56"),
            ("pt_PT", "29 fev. 2000 12:34:56"),
            ("pt_BR", "29 fev. 2000 12:34:56"),
            ("ja_JP", "29 Feb 2000 12:34:56"),
        ] {
            let language = LanguagePreference::Automatic.resolve(Some(system));

            let _scope = Context {
                language,
                generation: 1,
            }
            .enter();
            assert_eq!(second_label(951_827_696), expected);
        }
    }

    #[test]
    fn search_dates_stop_at_the_minute_and_follow_local_time() {
        use chrono::Offset as _;
        assert_eq!(minute_label(951_827_696), "29 févr. 2000 12:34");
        assert_eq!(minute_label(-1), "31 déc. 1969 23:59");
        // Winter and summer: the offset is the one of the date shown.
        for seconds in [1_768_478_400_i64, 1_784_116_800] {
            let expected = chrono::DateTime::from_timestamp(seconds, 0)
                .unwrap()
                .with_timezone(&chrono::Local)
                .offset()
                .fix()
                .local_minus_utc();
            assert_eq!(local_offset(i128::from(seconds)), expected);
        }
        assert_eq!(local_offset(i128::MAX), 0);
    }

    #[test]
    fn measures_are_dated_to_the_second_in_the_zone_of_their_date() {
        for seconds in [1_768_478_407_i64, 1_784_116_859, -1] {
            let offset = i128::from(local_offset(i128::from(seconds)));
            let shown = i128::from(seconds) + offset;
            assert_eq!(local_seconds(seconds), shown);
            assert_eq!(
                local_second(seconds),
                format!("{}:{:02}", minute_label(shown), shown.rem_euclid(60))
            );
        }
        assert_eq!(offset_label(0), "UTC+00:00");
        assert_eq!(offset_label(7_200), "UTC+02:00");
        assert_eq!(offset_label(-12_600), "UTC-03:30");
    }

    #[test]
    fn unavailable_dates_are_explicit_and_never_epoch_substitutes() {
        for (value, text) in [
            (MetadataValue::Unknown, "Inconnue"),
            (MetadataValue::Unsupported, "Non prise en charge"),
            (MetadataValue::AccessDenied, "Accès refusé"),
            (MetadataValue::NotCollected, "Non collectée"),
        ] {
            assert_eq!(format_date(value), text);
        }
    }
}
