use chrono::Duration;

const LENGTHS: &[(&[&str], i64)] = &[
    (&["ufc", "ppv", "boxing", "wwe", "aew", "bellator"], 240),
    (&["nfl", "ncaaf", "cfb", "cfl", "xfl", "ufl"], 210),
    (
        &[
            "nba",
            "wnba",
            "ncaab",
            "cbb",
            "nhl",
            "mlb",
            "f1",
            "formula 1",
            "nascar",
            "indycar",
        ],
        180,
    ),
    (
        &[
            "mls",
            "epl",
            "premier league",
            "laliga",
            "la liga",
            "serie a",
            "bundesliga",
            "ligue 1",
            "uefa",
            "champions league",
            "fifa",
            "soccer",
            "liga mx",
            "rugby",
        ],
        120,
    ),
];

const DEFAULT_MINUTES: i64 = 180;

pub(crate) fn for_event(title: &str, channel_name: &str) -> Duration {
    let words = format!(" {} {} ", words(title), words(channel_name));
    let minutes = LENGTHS
        .iter()
        .find(|(keys, _)| keys.iter().any(|k| words.contains(&format!(" {k} "))))
        .map_or(DEFAULT_MINUTES, |(_, minutes)| *minutes);
    Duration::minutes(minutes)
}

fn words(text: &str) -> String {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn league_sets_length() {
        assert_eq!(for_event("NFL: A vs. B", ""), Duration::minutes(210));
        assert_eq!(for_event("A vs. B", "US | NHL 04:"), Duration::minutes(180));
        assert_eq!(
            for_event("Premier League: A v B", ""),
            Duration::minutes(120)
        );
        assert_eq!(for_event("UFC 300", ""), Duration::minutes(240));
    }

    #[test]
    fn unknown_sport_gets_default() {
        assert_eq!(for_event("A vs. B", "Event 03:"), Duration::minutes(180));
    }

    #[test]
    fn league_must_be_a_whole_word() {
        assert_eq!(for_event("Manfl Cup", ""), Duration::minutes(180));
    }
}
