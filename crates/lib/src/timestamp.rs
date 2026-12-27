//! UTC timestamps shared by OSC and command headers.

/// Format a Unix epoch timestamp (seconds) as ISO 8601 UTC string.
///
/// Uses the civil-time algorithm from Howard Hinnant's `chrono`-compatible
/// date library to convert days since epoch to (year, month, day). Signed:
/// a timestamp before 1970 formats as its real date (`-1` is
/// `1969-12-31T23:59:59Z`) and [`parse_rfc3339_utc`] reads it back for
/// years 0000 to 9999. Outside that range the output is not in the
/// parser's grammar: a later year has five digits and an earlier one a
/// sign (`-001-01-01T00:00:00Z`), which the parser refuses; an output a
/// pbfhogg reader must read back formats through [`format_rfc3339_utc`].
pub(crate) fn format_epoch_secs(secs: i64) -> String {
    let day_secs = secs.rem_euclid(86400);
    let days = secs.div_euclid(86400);

    // Howard Hinnant's algorithm: days since 1970-01-01 -> (y, m, d)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };

    let h = day_secs / 3600;
    let min = (day_secs % 3600) / 60;
    let s = day_secs % 60;

    format!("{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}Z")
}

/// Format a millisecond epoch timestamp in UTC (RFC 3339 for years 0000 to
/// 9999, otherwise [`format_epoch_secs`]'s expanded year): the second holding
/// the instant (rounded down, so `-1` ms is `1969-12-31T23:59:59.999Z`) as
/// [`format_epoch_secs`] spells it, with a `.SSS` fraction only when the
/// instant is not a whole second. Whole-second values, every timestamp a
/// file at the default `date_granularity` holds, print without a fraction.
/// Defined for every `i64`: the fraction is taken from `millis` itself,
/// never rebuilt from the floored second.
pub(crate) fn format_epoch_millis(millis: i64) -> String {
    let mut out = format_epoch_secs(millis.div_euclid(1000));
    let frac = millis.rem_euclid(1000);
    if frac != 0 {
        out.pop();
        out.push_str(&format!(".{frac:03}Z"));
    }
    out
}

/// [`format_epoch_millis`] for an output that promises RFC 3339: an error
/// when the second holding the instant lies outside years 0000 to 9999,
/// which a four-digit year cannot spell.
pub(crate) fn format_rfc3339_utc_millis(
    millis: i64,
) -> std::result::Result<String, TimestampError> {
    if (RFC3339_MIN_SECS..=RFC3339_MAX_SECS).contains(&millis.div_euclid(1000)) {
        Ok(format_epoch_millis(millis))
    } else {
        Err(TimestampError(
            "timestamp lies outside years 0000 to 9999, which RFC 3339 cannot spell",
        ))
    }
}

/// The earliest instant [`parse_rfc3339_utc`] reads: `0000-01-01T00:00:00Z`.
pub(crate) const RFC3339_MIN_SECS: i64 = -62_167_219_200;
/// The latest instant [`parse_rfc3339_utc`] reads: `9999-12-31T23:59:59Z`.
pub(crate) const RFC3339_MAX_SECS: i64 = 253_402_300_799;

/// Format a Unix second for an output pbfhogg's own readers parse back: the
/// instant as [`format_epoch_secs`] spells it, or an error when it lies
/// outside years 0000 to 9999, where that spelling leaves the grammar of
/// [`parse_rfc3339_utc`]. The range is checked before formatting, so
/// `i64::MIN` never reaches the civil-date arithmetic.
pub(crate) fn format_rfc3339_utc(secs: i64) -> std::result::Result<String, TimestampError> {
    if (RFC3339_MIN_SECS..=RFC3339_MAX_SECS).contains(&secs) {
        Ok(format_epoch_secs(secs))
    } else {
        Err(TimestampError(
            "timestamp lies outside years 0000 to 9999, which YYYY-MM-DDTHH:MM:SSZ cannot spell",
        ))
    }
}

/// Why a timestamp could not be parsed by [`parse_rfc3339_utc`], or formatted
/// for an output a pbfhogg reader must read back. A neutral leaf: the caller
/// decides whether the bad timestamp is an invalid argument (time-filter's
/// cutoff) or invalid data (an OSC attribute).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TimestampError(&'static str);

impl std::fmt::Display for TimestampError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for TimestampError {}
impl crate::error::Leaf for TimestampError {}

/// The text does not have the shape of a date and time at all.
const FORMAT_ERR: TimestampError = TimestampError("timestamp must be YYYY-MM-DDTHH:MM:SSZ");

/// Parse an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`, the OSM XML
/// timestamp format) into Unix epoch seconds.
///
/// Inverse of `format_epoch_secs` for years 0000 to 9999. Strict: exactly
/// 20 bytes, `Z` suffix, every component ASCII digits (no sign), no
/// fractional seconds or offsets (OSM planet/OSC files never carry either).
/// The OSC parser reads element `timestamp` attributes with it, which have no
/// other spelling. An argument goes through [`parse_seconds_or_rfc3339`].
pub(crate) fn parse_rfc3339_utc(input: &str) -> std::result::Result<i64, TimestampError> {
    if input.len() != 20 {
        return Err(FORMAT_ERR);
    }

    let bytes = input.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'Z'
    {
        return Err(FORMAT_ERR);
    }

    // Every component is fixed-width ASCII digits. Not `str::parse`, which
    // takes a leading `+` or `-`: `T-1:00:00Z` would read as hour -1 and
    // roll the date back, turning a malformed timestamp into a different
    // valid one. A pre-1970 instant is spelled with an earlier year; the
    // callers' own integer branches take signed epoch seconds.
    let field = |start: usize, end: usize| -> std::result::Result<i64, TimestampError> {
        bytes[start..end].iter().try_fold(0_i64, |acc, &b| {
            if b.is_ascii_digit() {
                Ok(acc * 10 + i64::from(b - b'0'))
            } else {
                Err(TimestampError("invalid numeric timestamp component"))
            }
        })
    };

    let year = field(0, 4)?;
    let month = field(5, 7)?;
    let day = field(8, 10)?;
    let hour = field(11, 13)?;
    let minute = field(14, 16)?;
    let second = field(17, 19)?;

    if !(1..=12).contains(&month) {
        return Err(TimestampError("invalid month in timestamp"));
    }
    if hour > 23 || minute > 59 || second > 59 {
        return Err(TimestampError("invalid time in timestamp"));
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    };
    if day == 0 || day > max_day {
        return Err(TimestampError("invalid day in timestamp"));
    }

    // Howard Hinnant's civil-date algorithm (inverse of format_epoch_secs).
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;

    Ok(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Parse a timestamp a person gives as an argument, into Unix epoch seconds:
/// any `i64`, or what [`parse_rfc3339_utc`] reads. The error says what is wrong
/// with a date or an integer, and names both spellings for what is neither.
///
/// The one rule for `time-filter`'s cutoff and for the replication timestamp of
/// an output header.
pub(crate) fn parse_seconds_or_rfc3339(input: &str) -> std::result::Result<i64, TimestampError> {
    if is_integer(input) {
        return input.parse().map_err(|_| {
            TimestampError("timestamp in UNIX seconds does not fit a signed 64-bit integer")
        });
    }
    parse_rfc3339_utc(input).map_err(|error| {
        if error == FORMAT_ERR {
            TimestampError("timestamp must be UNIX seconds or YYYY-MM-DDTHH:MM:SSZ")
        } else {
            error
        }
    })
}

/// Whether `text` spells an integer of any size: ASCII digits after at most one
/// sign. The error of `str::parse` does not tell: it finds a number too large
/// before it gets to a letter behind the digits.
pub(crate) fn is_integer(text: &str) -> bool {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `format_rfc3339_utc`'s domain is exactly the parser's: both ends
    /// format and read back, one second past either is refused, and the
    /// extremes of i64 are refused before any calendar arithmetic.
    #[test]
    fn rfc3339_format_domain_is_the_parse_domain() -> std::result::Result<(), TimestampError> {
        for secs in [RFC3339_MIN_SECS, -1, 0, RFC3339_MAX_SECS] {
            assert_eq!(parse_rfc3339_utc(&format_rfc3339_utc(secs)?)?, secs);
        }
        for secs in [
            RFC3339_MIN_SECS - 1,
            RFC3339_MAX_SECS + 1,
            i64::MIN,
            i64::MAX,
        ] {
            assert_eq!(
                format_rfc3339_utc(secs),
                Err(TimestampError(
                    "timestamp lies outside years 0000 to 9999, which YYYY-MM-DDTHH:MM:SSZ cannot spell"
                )),
                "{secs}"
            );
        }
        Ok(())
    }

    /// Milliseconds round down to their second and keep a fraction only
    /// when there is one; the RFC 3339 form refuses a second outside years
    /// 0000 to 9999, and every `i64` formats without overflow.
    #[test]
    fn millisecond_formatting_floors_and_keeps_the_fraction() {
        assert_eq!(format_epoch_millis(1500), "1970-01-01T00:00:01.500Z");
        assert_eq!(format_epoch_millis(-1), "1969-12-31T23:59:59.999Z");
        assert_eq!(format_epoch_millis(1000), "1970-01-01T00:00:01Z");
        assert_eq!(format_epoch_millis(0), "1970-01-01T00:00:00Z");
        let _ = (format_epoch_millis(i64::MIN), format_epoch_millis(i64::MAX));
        let last = RFC3339_MAX_SECS * 1000 + 999;
        assert_eq!(
            format_rfc3339_utc_millis(last).as_deref(),
            Ok("9999-12-31T23:59:59.999Z")
        );
        assert_eq!(
            format_rfc3339_utc_millis(last + 1),
            Err(TimestampError(
                "timestamp lies outside years 0000 to 9999, which RFC 3339 cannot spell"
            ))
        );
        assert!(format_rfc3339_utc_millis(RFC3339_MIN_SECS * 1000).is_ok());
        assert_eq!(
            format_rfc3339_utc_millis(RFC3339_MIN_SECS * 1000 - 1),
            Err(TimestampError(
                "timestamp lies outside years 0000 to 9999, which RFC 3339 cannot spell"
            ))
        );
        assert_eq!(
            format_rfc3339_utc_millis(253_402_300_800_000),
            Err(TimestampError(
                "timestamp lies outside years 0000 to 9999, which RFC 3339 cannot spell"
            ))
        );
        assert!(format_epoch_secs(i64::MIN).ends_with('Z'));
    }

    /// `parse_rfc3339_utc` is the exact inverse of `format_epoch_secs` and
    /// rejects malformed input.
    #[test]
    fn rfc3339_parse_inverts_format() -> std::result::Result<(), TimestampError> {
        // Known anchor values.
        assert_eq!(parse_rfc3339_utc("1970-01-01T00:00:00Z")?, 0);
        assert_eq!(parse_rfc3339_utc("1970-01-02T00:00:00Z")?, 86_400);
        assert_eq!(parse_rfc3339_utc("2004-02-29T12:00:00Z")?, 1_078_056_000);

        // Roundtrip across a spread of epochs (leap years, month ends,
        // century boundary).
        for secs in [
            0_i64,
            951_827_696,     // 2000-02-29 (leap century)
            1_582_934_400,   // 2020-02-29
            1_771_622_445,   // denmark replication timestamp in test data
            4_102_444_799,   // 2099-12-31T23:59:59Z
            -1,              // 1969-12-31T23:59:59Z
            -2_208_988_800,  // 1900-01-01, a non-leap century
            -62_167_219_200, // 0000-01-01, the first four-digit year
        ] {
            let formatted = format_epoch_secs(secs);
            assert_eq!(
                parse_rfc3339_utc(&formatted)?,
                secs,
                "roundtrip failed for {formatted}"
            );
        }
        assert_eq!(format_epoch_secs(-1), "1969-12-31T23:59:59Z");

        // Rejections.
        assert_eq!(
            parse_rfc3339_utc("2026-02-20 21:39:49"),
            Err(TimestampError("timestamp must be YYYY-MM-DDTHH:MM:SSZ"))
        ); // wrong shape
        assert_eq!(
            parse_rfc3339_utc("2026-13-01T00:00:00Z"),
            Err(TimestampError("invalid month in timestamp"))
        ); // month 13
        assert_eq!(
            parse_rfc3339_utc("2026-02-30T00:00:00Z"),
            Err(TimestampError("invalid day in timestamp"))
        ); // Feb 30
        assert_eq!(
            parse_rfc3339_utc("2026-02-20T24:00:00Z"),
            Err(TimestampError("invalid time in timestamp"))
        ); // hour 24
        assert_eq!(
            parse_rfc3339_utc("not-a-timestamp-at-al"),
            Err(TimestampError("timestamp must be YYYY-MM-DDTHH:MM:SSZ"))
        );

        // A sign in any component is malformed, never a rollover.
        for signed in [
            "2026-01-01T-1:00:00Z",
            "2026-01--1T00:00:00Z",
            "2026--1-01T00:00:00Z",
            "2026-01-01T00:-1:00Z",
            "2026-01-01T00:00:-1Z",
            "-001-01-01T00:00:00Z",
            "+026-01-01T00:00:00Z",
            "2026-+1-01T00:00:00Z",
            "2026-01-+1T00:00:00Z",
            "2026-01-01T+1:00:00Z",
            "2026-01-01T00:+1:00Z",
            "2026-01-01T00:00:+1Z",
            "2026-01-01T 1:00:00Z",
        ] {
            assert_eq!(
                parse_rfc3339_utc(signed),
                Err(TimestampError("invalid numeric timestamp component")),
                "{signed}"
            );
        }
        // The formatter's output below year 0000 is outside the grammar.
        assert_eq!(
            parse_rfc3339_utc(&format_epoch_secs(-62_198_755_200)),
            Err(TimestampError("invalid numeric timestamp component"))
        );
        Ok(())
    }
}
