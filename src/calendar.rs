//! Date and timestamp conventions shared by journal commands.

use jiff::{civil::Date, fmt::temporal::DateTimePrinter, Span, ZonedDateTime};

pub fn previous_date(now: &ZonedDateTime) -> Result<Date, jiff::Error> {
    // Yesterday means the previous local calendar date, including 23/25-hour days.
    now.date().yesterday()
}

pub fn week_start(today: Date) -> Result<Date, jiff::Error> {
    today.checked_sub(Span::new().days(today.weekday().to_sunday_zero_offset()))
}

pub fn template_timestamp(now: &ZonedDateTime) -> String {
    // Preserve Chrono's 0/3/6/9 fractional digits and numeric UTC offset.
    // ZonedDateTime's default display adds a zone annotation, which is not RFC 3339.
    let nanos = now.subsec_nanosecond();
    let precision = if nanos == 0 {
        0
    } else if nanos % 1_000_000 == 0 {
        3
    } else if nanos % 1_000 == 0 {
        6
    } else {
        9
    };
    DateTimePrinter::new()
        .precision(Some(precision))
        .timestamp_with_offset_to_string(&now.timestamp(), now.offset())
}

pub fn sync_timestamp(now: &ZonedDateTime) -> String {
    // Keep the original RFC 2822 representation, including unpadded day numbers.
    now.strftime("%a, %-d %b %Y %H:%M:%S %z").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_calendar_boundaries_survive_dst_and_year_changes() -> anyhow::Result<()> {
        for (now, previous, sunday) in [
            (
                "2024-03-11T00:30:00-04:00[America/New_York]",
                "2024-03-10",
                "2024-03-10",
            ),
            (
                "2024-11-03T23:30:00-05:00[America/New_York]",
                "2024-11-02",
                "2024-11-03",
            ),
            (
                "2024-03-01T00:30:00+05:45[Asia/Kathmandu]",
                "2024-02-29",
                "2024-02-25",
            ),
            ("2025-01-01T00:30:00+00:00[UTC]", "2024-12-31", "2024-12-29"),
            ("2025-01-05T00:00:00+00:00[UTC]", "2025-01-04", "2025-01-05"),
        ] {
            let now: ZonedDateTime = now.parse()?;
            assert_eq!(previous_date(&now)?.to_string(), previous);
            assert_eq!(week_start(now.date())?.to_string(), sunday);
        }
        Ok(())
    }

    #[test]
    fn timestamps_keep_the_existing_text_formats() -> anyhow::Result<()> {
        for fraction in ["", ".120", ".123400", ".123456700"] {
            let expected = format!("2024-01-02T03:04:05{fraction}+05:45");
            let now: ZonedDateTime = format!("{expected}[Asia/Kathmandu]").parse()?;
            assert_eq!(template_timestamp(&now), expected);
            assert_eq!(sync_timestamp(&now), "Tue, 2 Jan 2024 03:04:05 +0545");
        }
        let utc: ZonedDateTime = "2024-01-02T03:04:05+00:00[UTC]".parse()?;
        assert_eq!(template_timestamp(&utc), "2024-01-02T03:04:05+00:00");
        Ok(())
    }
}
