use crate::call_sign;

const ALIASES: &[(&str, &str)] = &[
    ("USA", "us"),
    ("GB", "uk"),
    ("CAN", "ca"),
    ("ARG", "ar"),
    ("MEX", "mx"),
    ("BRA", "br"),
    ("POR", "pt"),
    ("SP", "es"),
    ("ESP", "es"),
    ("GER", "de"),
    ("FRA", "fr"),
    ("ITA", "it"),
    ("COL", "co"),
    ("CHI", "cl"),
    ("PER", "pe"),
    ("AUS", "au"),
    ("IRE", "ie"),
    ("NED", "nl"),
    ("TUR", "tr"),
    ("IND", "in"),
    ("ECU", "ec"),
    ("URU", "uy"),
    ("PAR", "py"),
    ("VEN", "ve"),
];

const US_STATES: &[&str] = &[
    "AL", "AK", "AZ", "AR", "CA", "CO", "CT", "DE", "DC", "FL", "GA", "HI", "ID", "IL", "IN", "IA",
    "KS", "KY", "LA", "ME", "MD", "MA", "MI", "MN", "MS", "MO", "MT", "NE", "NV", "NH", "NJ", "NM",
    "NY", "NC", "ND", "OH", "OK", "OR", "PA", "RI", "SC", "SD", "TN", "TX", "UT", "VT", "VA", "WA",
    "WV", "WI", "WY",
];

pub fn channel_country(name: &str) -> Option<&'static str> {
    let segments: Vec<&str> = name.split('|').map(str::trim).collect();
    if segments.len() < 2 {
        return None;
    }
    let code: String = segments[0]
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_uppercase();
    if segments.len() >= 3 && US_STATES.contains(&code.as_str()) {
        let canadian = call_sign(name).is_some_and(|c| c.starts_with('C'));
        return Some(if canadian { "ca" } else { "us" });
    }
    prefix_country(&code)
}

pub(crate) fn prefix_country(code: &str) -> Option<&'static str> {
    if let Some((_, country)) = ALIASES
        .iter()
        .find(|(alias, _)| alias.eq_ignore_ascii_case(code))
    {
        return Some(country);
    }
    COUNTRIES
        .iter()
        .copied()
        .find(|c| c.eq_ignore_ascii_case(code))
}

pub fn guide_country(id: &str) -> Option<String> {
    let id = id.split('@').next().unwrap_or(id);
    let (_, suffix) = id.rsplit_once('.')?;
    let code: String = suffix
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_lowercase();
    COUNTRIES.contains(&code.as_str()).then_some(code)
}

const COUNTRIES: &[&str] = &[
    "ad", "ae", "af", "al", "am", "ao", "ar", "at", "au", "aw", "az", "ba", "bb", "bd", "be", "bf",
    "bg", "bh", "bo", "br", "bs", "by", "bz", "ca", "cd", "ch", "ci", "cl", "cm", "cn", "co", "cr",
    "cu", "cw", "cy", "cz", "de", "dk", "do", "dz", "ec", "ee", "eg", "es", "et", "fi", "fr", "ge",
    "gh", "gr", "gt", "hk", "hn", "hr", "ht", "hu", "id", "ie", "il", "in", "iq", "ir", "is", "it",
    "jm", "jo", "jp", "ke", "kr", "kw", "kz", "lb", "lk", "lt", "lu", "lv", "ly", "ma", "md", "me",
    "mk", "mt", "mx", "my", "mz", "ng", "ni", "nl", "no", "np", "nz", "om", "pa", "pe", "ph", "pk",
    "pl", "pr", "pt", "py", "qa", "ro", "rs", "ru", "sa", "se", "sg", "si", "sk", "sn", "sv", "sy",
    "th", "tn", "tr", "tt", "tw", "ua", "ug", "uk", "us", "uy", "ve", "vn", "ye", "za", "zw",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_prefix_gives_the_country() {
        assert_eq!(channel_country("UK | Sky News"), Some("uk"));
        assert_eq!(channel_country("ARG | Canal 10"), Some("ar"));
        assert_eq!(channel_country("AR | Canal 10"), Some("ar"));
        assert_eq!(channel_country("US (Sports+ 214) | Game"), Some("us"));
        assert_eq!(channel_country("Canal 10"), None);
        assert_eq!(channel_country("LATAM | Canal 10"), None);
    }

    #[test]
    fn state_market_network_names_are_us_or_canadian_by_call_sign() {
        assert_eq!(channel_country("GA | ATLANTA | FOX - WAGA"), Some("us"));
        assert_eq!(channel_country("AR | LITTLE ROCK | ABC - KATV"), Some("us"));
        assert_eq!(channel_country("CA | TORONTO | CBC - CBLT"), Some("ca"));
    }

    #[test]
    fn guide_ids_carry_the_country_suffix() {
        assert_eq!(guide_country("NewsChannel.us").as_deref(), Some("us"));
        assert_eq!(guide_country("KRIV-DT.us_locals1").as_deref(), Some("us"));
        assert_eq!(guide_country("Sky.News.uk@HD").as_deref(), Some("uk"));
        assert_eq!(guide_country("Movie.Hub.us2").as_deref(), Some("us"));
        assert_eq!(guide_country("SomeChannel.pluto"), None);
        assert_eq!(guide_country("NoSuffix"), None);
    }
}
