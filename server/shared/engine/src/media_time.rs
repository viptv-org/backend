use serde_json::Value;

pub(crate) fn release_millis(value: &Value) -> Option<u64> {
    let raw = value.as_str()?;
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .and_then(|date| u64::try_from(date.timestamp_millis()).ok())
        .or_else(|| {
            chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
                .and_then(|date| u64::try_from(date.and_utc().timestamp_millis()).ok())
        })
}

pub(crate) fn release_date(value: &Value) -> Option<String> {
    let raw = value.as_str()?;
    if chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").is_ok() {
        return Some(raw.to_owned());
    }
    let date = chrono::DateTime::parse_from_rfc3339(raw).ok()?;
    let utc = date.with_timezone(&chrono::Utc);
    (utc.time() == chrono::NaiveTime::MIN).then(|| utc.date_naive().to_string())
}

pub(crate) fn runtime_minutes(value: &Value) -> Option<u32> {
    if let Some(n) = value.as_u64().filter(|n| *n > 0 && *n <= 10000) {
        return Some(n as u32);
    }
    let s = value.as_str()?.trim();
    if s.is_empty() || s.len() > 64 {
        return None;
    }
    if let Ok(n) = s.parse::<u32>() {
        return (n > 0 && n <= 10000).then_some(n);
    }
    let mut hours = None;
    let mut minutes = None;
    for word in s.split_whitespace() {
        if word == "min" || word == "m" {
            continue;
        }
        if let Some(n) = word.strip_suffix("min") {
            if minutes.replace(n.parse::<u32>().ok()?).is_some() {
                return None;
            }
        } else if let Some(n) = word.strip_suffix('h') {
            if hours.replace(n.parse::<u32>().ok()?).is_some() {
                return None;
            }
        } else if let Some(n) = word.strip_suffix('m') {
            if minutes.replace(n.parse::<u32>().ok()?).is_some() {
                return None;
            }
        } else if let Ok(n) = word.parse::<u32>() {
            if minutes.replace(n).is_some() {
                return None;
            }
        } else {
            return None;
        }
    }
    let total = hours
        .unwrap_or(0)
        .checked_mul(60)?
        .checked_add(minutes.unwrap_or(0))?;
    (total > 0 && total <= 10000).then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_date_reads_bare_and_midnight_values_as_dates() {
        for (raw, expected) in [
            ("2020-01-01", Some("2020-01-01")),
            ("2020-01-01T00:00:00Z", Some("2020-01-01")),
            ("2020-01-01T00:00:00.000Z", Some("2020-01-01")),
            ("2020-01-01T00:00:00+00:00", Some("2020-01-01")),
            ("2020-01-01T04:00:00Z", None),
            ("2020-01-01T00:00:00+09:00", None),
            ("not a date", None),
        ] {
            assert_eq!(
                release_date(&Value::String(raw.into())).as_deref(),
                expected,
                "{raw}"
            );
        }
    }

    #[test]
    fn runtime_minutes_normalizes_structured_and_rejects_invalid_values() {
        assert_eq!(runtime_minutes(&serde_json::json!(95)), Some(95));
        assert_eq!(runtime_minutes(&serde_json::json!("2h 25m")), Some(145));
        assert_eq!(runtime_minutes(&serde_json::json!("1h 45min")), Some(105));
        assert_eq!(runtime_minutes(&serde_json::json!("N/A")), None);
        assert_eq!(runtime_minutes(&serde_json::json!(0)), None);
    }
}
