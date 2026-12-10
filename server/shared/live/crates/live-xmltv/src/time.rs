use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeZone, Utc};

pub fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    let value = value.trim();
    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
    let (stamp, rest) = value.split_at(digits);
    let stamp = match stamp.len() {
        14 => stamp.to_owned(),
        12 => format!("{stamp}00"),
        _ => return None,
    };
    let local = NaiveDateTime::parse_from_str(&stamp, "%Y%m%d%H%M%S").ok()?;
    let offset = match rest.trim() {
        "" => FixedOffset::east_opt(0)?,
        zone => offset(zone)?,
    };
    offset
        .from_local_datetime(&local)
        .single()
        .map(|t| t.with_timezone(&Utc))
}

fn offset(zone: &str) -> Option<FixedOffset> {
    if zone.eq_ignore_ascii_case("utc") || zone.eq_ignore_ascii_case("gmt") || zone == "Z" {
        return FixedOffset::east_opt(0);
    }
    let (sign, digits) = match zone.as_bytes().first()? {
        b'+' => (1, &zone[1..]),
        b'-' => (-1, &zone[1..]),
        _ => return None,
    };
    let digits = digits.replace(':', "");
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i32 = digits[..2].parse().ok()?;
    let minutes: i32 = digits[2..].parse().ok()?;
    FixedOffset::east_opt(sign * (hours * 3600 + minutes * 60))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> Option<DateTime<Utc>> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).single()
    }

    #[test]
    fn reads_xmltv_times() {
        assert_eq!(
            parse_time("20261210183000 +0000"),
            utc(2026, 12, 10, 18, 30)
        );
        assert_eq!(
            parse_time("20261210183000 -0500"),
            utc(2026, 12, 10, 23, 30)
        );
        assert_eq!(
            parse_time("20261210183000+01:00"),
            utc(2026, 12, 10, 17, 30)
        );
        assert_eq!(parse_time("202612101830"), utc(2026, 12, 10, 18, 30));
        assert_eq!(parse_time("20261210183000 UTC"), utc(2026, 12, 10, 18, 30));
    }

    #[test]
    fn refuses_malformed_times() {
        for bad in [
            "",
            "2026-12-10",
            "20261310183000 +0000",
            "20261210183000 +5",
            "20261210183000 EST",
        ] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
    }
}
