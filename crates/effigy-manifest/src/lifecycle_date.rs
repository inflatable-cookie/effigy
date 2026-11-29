//! Calendar dates for bounded QA group lifecycle metadata.
use time::{format_description::FormatItem, macros::format_description, Date, OffsetDateTime};

const ISO_DATE_FORMAT: &[FormatItem<'_>] = format_description!("[year]-[month]-[day]");

/// Strict `YYYY-MM-DD` lifecycle date used by QA group lifecycle metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ManifestLifecycleDate(Date);

impl ManifestLifecycleDate {
    /// Parse one strict zero-padded `YYYY-MM-DD` calendar date.
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.len() != 10 {
            return Err(format!(
                "`{raw}` is not a strict `YYYY-MM-DD` date; use exactly ten characters such as `2026-09-15`"
            ));
        }
        let bytes = raw.as_bytes();
        let shaped = bytes[4] == b'-'
            && bytes[7] == b'-'
            && bytes
                .iter()
                .enumerate()
                .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit());
        if !shaped {
            return Err(format!(
                "`{raw}` is not a strict `YYYY-MM-DD` date; use exactly ten characters such as `2026-09-15`"
            ));
        }
        Date::parse(raw, ISO_DATE_FORMAT)
            .map(Self)
            .map_err(|_| format!("`{raw}` is not a real calendar date"))
    }

    pub fn to_date(self) -> Date {
        self.0
    }

    /// Canonical zero-padded rendering.
    pub fn as_iso(self) -> String {
        self.0
            .format(ISO_DATE_FORMAT)
            .expect("YYYY-MM-DD lifecycle date formats")
    }

    /// Today's date in the local calendar, used by production inventory and
    /// doctor surfaces. Tests inject an explicit date instead.
    pub fn today_local() -> Self {
        // time 0.3.55 calls `localtime_r` directly in `local_offset_at`, so `now_local`
        // preserves the local date; UTC is only a defensive fallback for `IndeterminateOffset`.
        let now = OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc());
        Self(now.date())
    }
}

impl std::fmt::Display for ManifestLifecycleDate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.as_iso())
    }
}

#[cfg(test)]
mod tests {
    use super::ManifestLifecycleDate;

    #[test]
    fn parse_and_format_round_trip_strict_iso_dates() {
        let parsed = ManifestLifecycleDate::parse("2024-02-29").expect("leap day parses");
        assert_eq!(parsed.as_iso(), "2024-02-29");
        assert_eq!(parsed.to_string(), "2024-02-29");
        assert_eq!(parsed.to_date().year(), 2024);

        let err_len = ManifestLifecycleDate::parse("2026-9-1").unwrap_err();
        assert!(err_len.contains("ten characters"), "{err_len}");

        let err_calendar = ManifestLifecycleDate::parse("2026-02-29").unwrap_err();
        assert!(
            err_calendar.contains("real calendar date"),
            "{err_calendar}"
        );
    }

    #[test]
    fn today_local_returns_valid_iso_date() {
        let today = ManifestLifecycleDate::today_local();
        let rendered = today.as_iso();
        assert_eq!(rendered.len(), 10);
        assert_eq!(ManifestLifecycleDate::parse(&rendered).unwrap(), today);
    }
}
