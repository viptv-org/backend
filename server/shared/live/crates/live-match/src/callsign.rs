use std::sync::LazyLock;

use regex::Regex;

const CALL: &str = r"(?:[KW][A-Z]{2,3}|C[A-Z]{3})";
const SUB: &str = r"(?:-(?:DT|TV|LD|CD|LP|HD)(?P<sub>\d{1,2})?)?";

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| panic!("{pattern}: {e}"))
}

const NETWORKS: &str = r"(?:ABC|CBS|NBC|FOX|CW|PBS|MNT|MYNETWORK|MY ?TV|IND|INDEPENDENT|TELEMUNDO|UNIVISION|UNIMAS|ION|CBC|CTV|GLOBAL|CITY|ME ?TV|COZI|ANTENNA ?TV)";

static AFTER_DASH: LazyLock<Regex> = LazyLock::new(|| {
    regex(&format!(
        r"\b{NETWORKS}(?:\s*\d+)?\s*[-–]\s*(?P<call>{CALL}){SUB}\s*(?:HD|FHD)?\s*$"
    ))
});
static IN_BRACKETS: LazyLock<Regex> =
    LazyLock::new(|| regex(&format!(r"\(\s*(?P<call>{CALL}){SUB}\s*\)")));
static WHOLE: LazyLock<Regex> = LazyLock::new(|| regex(&format!(r"^(?P<call>{CALL}){SUB}$")));
static NETWORK_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"^(?:ABC|CBS|NBC|FOX|CW|PBS|MNT|MYN|ION|UNI|TEL|IND)(?P<call>[KW][A-Z]{3})$")
});

pub fn call_sign(name: &str) -> Option<String> {
    let upper = name.to_uppercase();
    [&AFTER_DASH, &IN_BRACKETS]
        .iter()
        .flat_map(|re| re.captures_iter(&upper))
        .find_map(|c| station_call(&c).map(str::to_owned))
}

fn station_call<'a>(captures: &regex::Captures<'a>) -> Option<&'a str> {
    let call = captures.name("call")?.as_str();
    (call != "WEST").then_some(call)
}

pub(crate) struct GuideCallSign {
    pub call: String,
    pub sub: u8,
}

pub(crate) fn guide_call_signs(id: &str, names: &[String]) -> Vec<GuideCallSign> {
    let mut found = Vec::new();
    let stem = id.split('@').next().unwrap_or(id);
    let stem = stem
        .rsplit_once('.')
        .map_or(stem, |(s, _)| s)
        .to_uppercase();
    if let Some(c) = WHOLE
        .captures(&stem)
        .or_else(|| NETWORK_PREFIX.captures(&stem))
    {
        push(&mut found, &c);
    } else {
        for part in stem.split('-') {
            if let Some(c) = WHOLE
                .captures(part)
                .or_else(|| NETWORK_PREFIX.captures(part))
            {
                push(&mut found, &c);
            }
        }
    }
    for name in names {
        if let Some(c) = IN_BRACKETS
            .captures_iter(&name.to_uppercase())
            .find(|c| station_call(c).is_some())
        {
            push(&mut found, &c);
        }
    }
    found
}

fn push(found: &mut Vec<GuideCallSign>, c: &regex::Captures<'_>) {
    let Some(call) = station_call(c) else { return };
    let sub = c
        .name("sub")
        .and_then(|s| s.as_str().parse().ok())
        .unwrap_or(0);
    if !found.iter().any(|f| f.call == call && f.sub == sub) {
        found.push(GuideCallSign {
            call: call.to_owned(),
            sub,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_call_sign_after_the_network_or_in_brackets() {
        assert_eq!(
            call_sign("GA | ATLANTA | FOX - WAGA").as_deref(),
            Some("WAGA")
        );
        assert_eq!(call_sign("ABC Miami 10 (WPLG)").as_deref(), Some("WPLG"));
        assert_eq!(
            call_sign("XX | TOWN | NBC - KXXX-DT HD").as_deref(),
            Some("KXXX")
        );
        assert_eq!(
            call_sign("CA | TORONTO | CBC - CBLT").as_deref(),
            Some("CBLT")
        );
    }

    #[test]
    fn ordinary_words_are_not_call_signs() {
        for name in [
            "US | WWE Network",
            "UK | Kids Zone",
            "Watch - Kino",
            "News (Weekend)",
        ] {
            assert_eq!(call_sign(name), None, "{name}");
        }
    }

    #[test]
    fn guide_entries_yield_call_signs_and_subchannels() {
        let calls = |id: &str, names: &[&str]| {
            let names: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
            guide_call_signs(id, &names)
                .into_iter()
                .map(|g| (g.call, g.sub))
                .collect::<Vec<_>>()
        };
        assert_eq!(calls("KXXX-DT.us_locals1", &[]), [("KXXX".to_owned(), 0)]);
        assert_eq!(
            calls("x.us_locals1", &["FOX (WXXX-DT2) Springfield, XX"]),
            [("WXXX".to_owned(), 2)]
        );
        assert_eq!(calls("FOXWAGA.us", &[]), [("WAGA".to_owned(), 0)]);
        assert_eq!(calls("CBCTown-CBXX.ca", &[]), [("CBXX".to_owned(), 0)]);
        assert!(calls("NewsChannel.us", &["News Channel"]).is_empty());
    }
}
