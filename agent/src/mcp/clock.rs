//! Times as the tools give and take them: ISO 8601 with this computer's
//! offset from UTC (`2026-10-05T21:26:16+05:30`), and spans written as a
//! number and a unit (`90m`, `24h`, `7d`). There is no time-zone database
//! here: the agent knows the offset the computer is on now
//! (`platform::tz_offset_s`), as the report file does, and every time in
//! one answer is given in it.

/// `(year, month, day)` of a day count since 1970-01-01 (Howard Hinnant's
/// `civil_from_days`, the calendar the report file's names are written in).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The day count of a civil date, [`civil`]'s inverse (`days_from_civil`).
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in_month(y: i64, m: i64) -> i64 {
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    days(ny, nm, 1) - days(y, m, 1)
}

/// The offset as ISO 8601 writes it: `+05:30`, `-04:00`, `+00:00`.
pub fn offset(tz_offset_s: i32) -> String {
    let sign = if tz_offset_s < 0 { '-' } else { '+' };
    let off = tz_offset_s.unsigned_abs();
    format!("{sign}{:02}:{:02}", off / 3600, (off % 3600) / 60)
}

/// `ts` on this computer's clock, to the second, with its offset.
pub fn iso(ts: i64, tz_offset_s: i32) -> String {
    let local = ts + i64::from(tz_offset_s);
    let (y, m, d) = civil(local.div_euclid(86_400));
    let s = local.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}{}",
        s / 3600,
        (s % 3600) / 60,
        s % 60,
        offset(tz_offset_s)
    )
}

/// The local date of `ts` on this computer's clock, `2026-12-09`: the day
/// the capacity module's allowance is counted in (`modules::budget`).
pub fn date(ts: i64, tz_offset_s: i32) -> String {
    let (y, m, d) = civil((ts + i64::from(tz_offset_s)).div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// The most digits one number in a time or a span may have: enough for
/// any of them, and far from overflowing.
const MAX_DIGITS: usize = 6;

/// A run of ASCII digits at the start of `s`, as a number, and the rest.
fn number(s: &str) -> Option<(i64, &str)> {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    if n == 0 || n > MAX_DIGITS {
        return None;
    }
    Some((s[..n].parse().ok()?, &s[n..]))
}

/// Exactly `n` digits at the start of `s`.
fn fixed(s: &str, n: usize) -> Option<(i64, &str)> {
    let head = s.get(..n)?;
    if !head.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((head.parse().ok()?, &s[n..]))
}

/// A time as a person or an assistant writes one: `2026-10-05`,
/// `2026-10-05T14:00`, `2026-10-05 14:00:30.5`, with `Z`, `+05:30`, `+0530`
/// or `+05` after it when it says which clock, and this computer's offset
/// when it does not. Seconds since the epoch, or a sentence saying what is
/// wrong with it.
pub fn parse_time(text: &str, tz_offset_s: i32) -> Result<i64, String> {
    let bad = || {
        format!(
            "Cannot read {text:?} as a time: write it as 2026-10-05T14:00, \
             with an offset such as +05:30 or Z if it is not this computer's clock."
        )
    };
    let s = text.trim();
    let (y, s) = fixed(s, 4).ok_or_else(bad)?;
    let s = s.strip_prefix('-').ok_or_else(bad)?;
    let (mo, s) = fixed(s, 2).ok_or_else(bad)?;
    let s = s.strip_prefix('-').ok_or_else(bad)?;
    let (d, mut s) = fixed(s, 2).ok_or_else(bad)?;
    if !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo) {
        return Err(bad());
    }
    let (mut h, mut mi, mut sec) = (0, 0, 0);
    if let Some(rest) = s.strip_prefix(['T', 't', ' ']) {
        let (hh, rest) = fixed(rest, 2).ok_or_else(bad)?;
        let rest = rest.strip_prefix(':').ok_or_else(bad)?;
        let (mm, mut rest) = fixed(rest, 2).ok_or_else(bad)?;
        (h, mi) = (hh, mm);
        if let Some(after) = rest.strip_prefix(':') {
            let (ss, after) = fixed(after, 2).ok_or_else(bad)?;
            sec = ss;
            rest = after;
            // A fraction of a second is read and dropped: minutes are the
            // finest thing the history holds.
            if let Some(fraction) = rest.strip_prefix(['.', ',']) {
                let n = fraction.bytes().take_while(u8::is_ascii_digit).count();
                if n == 0 {
                    return Err(bad());
                }
                rest = &fraction[n..];
            }
        }
        if h > 23 || mi > 59 || sec > 59 {
            return Err(bad());
        }
        s = rest;
    }
    let offset = match s {
        "" => i64::from(tz_offset_s),
        "Z" | "z" => 0,
        _ => {
            let sign = match s.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return Err(bad()),
            };
            let (oh, rest) = fixed(&s[1..], 2).ok_or_else(bad)?;
            let rest = rest.strip_prefix(':').unwrap_or(rest);
            let om = if rest.is_empty() {
                0
            } else {
                let (om, rest) = fixed(rest, 2).ok_or_else(bad)?;
                if !rest.is_empty() {
                    return Err(bad());
                }
                om
            };
            if oh > 14 || om > 59 {
                return Err(bad());
            }
            sign * (oh * 3600 + om * 60)
        }
    };
    Ok(days(y, mo, d) * 86_400 + h * 3600 + mi * 60 + sec - offset)
}

/// A span written as numbers with units: `90m`, `24h`, `7d`, `1h30m`, `1w`
/// (`m` minutes, `h` hours, `d` days, `w` weeks; spaces allowed). Seconds,
/// or a sentence saying what is wrong with it.
pub fn parse_span(text: &str) -> Result<i64, String> {
    let bad = || {
        format!(
            "Cannot read {text:?} as a span: write a number and a unit, \
             m, h or d, such as 90m, 24h or 7d."
        )
    };
    let compact: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    let mut rest = compact.as_str();
    if rest.is_empty() {
        return Err(bad());
    }
    let mut total: i64 = 0;
    while !rest.is_empty() {
        let (n, after) = number(rest).ok_or_else(bad)?;
        let unit = after.chars().next().ok_or_else(bad)?;
        let seconds = match unit {
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            'w' => 7 * 86_400,
            _ => return Err(bad()),
        };
        total = total.saturating_add(n.saturating_mul(seconds));
        rest = &after[unit.len_utf8()..];
    }
    if total <= 0 {
        return Err(bad());
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const IST: i32 = 19_800;

    #[test]
    fn a_time_reads_on_this_computers_clock_with_its_offset() {
        // 2026-10-05 15:56:16 UTC.
        let ts = 1_791_215_776;
        assert_eq!(iso(ts, IST), "2026-10-05T21:26:16+05:30");
        assert_eq!(iso(ts, 0), "2026-10-05T15:56:16+00:00");
        assert_eq!(iso(ts, -4 * 3600), "2026-10-05T11:56:16-04:00");
        assert_eq!(iso(0, 0), "1970-01-01T00:00:00+00:00");
        // The day turns on the local clock, not on UTC's.
        assert_eq!(iso(1_791_225_000, IST), "2026-10-06T00:00:00+05:30");
        assert_eq!(offset(-(3 * 3600 + 30 * 60)), "-03:30");
    }

    /// The date turns at local midnight, and is the start of `iso`.
    #[test]
    fn a_date_turns_at_local_midnight() {
        let midnight = 1_791_225_000; // 2026-10-06 00:00 IST
        assert_eq!(date(midnight - 1, IST), "2026-10-05");
        assert_eq!(date(midnight, IST), "2026-10-06");
        assert_eq!(date(midnight, 0), "2026-10-05");
        assert_eq!(date(0, -3600), "1969-12-31");
        for ts in [0, midnight, 1_791_215_776] {
            for tz in [IST, 0, -4 * 3600] {
                assert_eq!(date(ts, tz), iso(ts, tz)[..10]);
            }
        }
    }

    #[test]
    fn every_way_of_writing_a_time_lands_on_the_same_second() {
        let ts = 1_791_215_760; // 2026-10-05 21:26 IST
        for text in [
            "2026-10-05T21:26",
            "2026-10-05T21:26:00",
            "2026-10-05 21:26:00.250",
            "2026-10-05t21:26+05:30",
            "2026-10-05T21:26:00+0530",
            "2026-10-05T15:56:00Z",
            "2026-10-05T10:56:00-05",
            "  2026-10-05T21:26  ",
        ] {
            assert_eq!(parse_time(text, IST), Ok(ts), "{text}");
        }
        // A date alone is the start of that day on this computer's clock.
        assert_eq!(parse_time("2026-10-05", IST), Ok(1_791_138_600));
    }

    #[test]
    fn a_time_that_is_not_one_is_refused_in_words() {
        for text in [
            "",
            "yesterday",
            "2026-13-01",
            "2026-02-29",
            "2026-02-30T10:00",
            "2026-10-05T24:00",
            "2026-10-05T10:60",
            "2026-10-05T10",
            "2026-10-05T10:00+15:00",
            "2026-10-05T10:00+05:30x",
            "2026-10-05T10:00:00.",
            "10:00",
            "2026/10/05",
        ] {
            let err = parse_time(text, IST).expect_err(text);
            assert!(err.contains("2026-10-05T14:00"), "{err}");
        }
        // 2028 is a leap year.
        assert!(parse_time("2028-02-29", 0).is_ok());
    }

    #[test]
    fn a_span_is_numbers_and_units() {
        assert_eq!(parse_span("90m"), Ok(5400));
        assert_eq!(parse_span("24h"), Ok(86_400));
        assert_eq!(parse_span("7d"), Ok(604_800));
        assert_eq!(parse_span("1h30m"), Ok(5400));
        assert_eq!(parse_span(" 2 H "), Ok(7200));
        assert_eq!(parse_span("1w"), Ok(604_800));
        for text in ["", "0h", "h", "24", "24x", "1.5h", "-1h", "9999999h", "1h-"] {
            assert!(parse_span(text).is_err(), "{text}");
        }
    }

    proptest! {
        /// Whatever second is written out is read back as itself, on any
        /// clock an offset can name.
        #[test]
        fn a_written_time_reads_back_as_itself(
            ts in 0i64..4_102_444_800,
            quarter_hours in -48i32..=56,
        ) {
            let tz = quarter_hours * 900;
            prop_assert_eq!(parse_time(&iso(ts, tz), tz), Ok(ts));
            prop_assert_eq!(parse_time(&iso(ts, tz), 0), Ok(ts), "the written offset wins");
        }

        #[test]
        fn the_calendar_round_trips(day in -800_000i64..800_000) {
            let (y, m, d) = civil(day);
            prop_assert!((1..=12).contains(&m) && d >= 1 && d <= days_in_month(y, m));
            prop_assert_eq!(days(y, m, d), day);
        }
    }
}
