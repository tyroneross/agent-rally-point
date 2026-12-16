// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Timestamp formats shared by the ledger, CLI and cockpit.
use time::format_description::well_known::Rfc3339;
pub use time::{Duration, OffsetDateTime as Timestamp, UtcOffset};

pub fn parse(raw: &str) -> Result<Timestamp, time::error::Parse> {
    Timestamp::parse(raw, &Rfc3339).and_then(|t| {
        t.checked_to_offset(UtcOffset::UTC)
            .ok_or(time::error::TryFromParsed::InsufficientInformation.into())
    })
}

/// Preserve the old signed millisecond limit on configured retention periods.
pub fn checked_days(days: i64) -> Option<Duration> {
    days.checked_mul(86_400_000).map(Duration::milliseconds)
}

pub trait TimestampExt {
    fn utc_seconds(self) -> String;
    fn utc_nanos(self) -> String;
    fn utc_auto(self) -> String;
    fn rfc3339_offset(self) -> String;
    fn timestamp_millis(self) -> i64;
}

fn encode(t: Timestamp, precision: usize, zulu: bool) -> String {
    let mut s = format!(
        "{}T{:02}:{:02}:{:02}",
        t.date(),
        t.hour(),
        t.minute(),
        t.second()
    );
    if precision != 0 {
        s.push('.');
        s.push_str(&format!("{:09}", t.nanosecond())[..precision]);
    }
    if zulu {
        s.push('Z');
    } else {
        let m = t.offset().whole_minutes();
        s.push_str(&format!(
            "{}{:02}:{:02}",
            if m < 0 { '-' } else { '+' },
            m.abs() / 60,
            m.abs() % 60
        ));
    }
    s
}

fn precision(t: Timestamp) -> usize {
    match t.nanosecond() {
        0 => 0,
        n if n.is_multiple_of(1_000_000) => 3,
        n if n.is_multiple_of(1_000) => 6,
        _ => 9,
    }
}

impl TimestampExt for Timestamp {
    fn utc_seconds(self) -> String {
        encode(self.to_offset(UtcOffset::UTC), 0, true)
    }
    fn utc_nanos(self) -> String {
        encode(self.to_offset(UtcOffset::UTC), 9, true)
    }
    fn utc_auto(self) -> String {
        encode(self.to_offset(UtcOffset::UTC), precision(self), true)
    }
    fn rfc3339_offset(self) -> String {
        encode(self, precision(self), false)
    }
    fn timestamp_millis(self) -> i64 {
        self.unix_timestamp_nanos().div_euclid(1_000_000) as i64
    }
}

pub mod wire {
    use super::*;
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(value: &Timestamp, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&value.utc_auto())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<Timestamp, D::Error> {
        parse(&String::deserialize(de)?).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_formats() {
        for fraction in ["", ".100", ".123400", ".123456700"] {
            let t = parse(&format!("2026-01-01T01:00:00{fraction}+01:00")).unwrap();
            assert_eq!(t.utc_auto(), format!("2026-01-01T00:00:00{fraction}Z"));
            assert_eq!(
                t.rfc3339_offset(),
                format!("2026-01-01T00:00:00{fraction}+00:00")
            );
            assert_eq!(t.utc_seconds(), "2026-01-01T00:00:00Z");
        }
        assert_eq!(
            Timestamp::UNIX_EPOCH.utc_nanos(),
            "1970-01-01T00:00:00.000000000Z"
        );
        assert_eq!(
            (Timestamp::UNIX_EPOCH - Duration::NANOSECOND).timestamp_millis(),
            -1
        );
        assert!(parse("invalid").is_err());
        assert!(checked_days(i64::MAX).is_none());
    }
}
