use live_match::{GuideIndex, Matcher, Overrides, Resolution, call_sign, candidates, resolve};
use live_model::Channel;
use live_xmltv::GuideChannel;

fn guide(id: &str, name: &str) -> GuideChannel {
    GuideChannel {
        id: id.to_owned(),
        names: vec![name.to_owned()],
        icon: None,
    }
}

fn channel(name: &str, id: &str) -> Channel {
    Channel {
        group: Some("USA | Family".to_owned()),
        tvg_id: Some(id.to_owned()),
        ..Channel::named("1", name)
    }
}

fn scheduled(guides: &[(&str, &str)]) -> GuideIndex {
    let mut index = GuideIndex::default();
    for &(id, name) in guides {
        index.add("linear", &guide(id, name));
        index.mark_scheduled(id);
    }
    index
}

const PACIFIC: (&str, &str) = ("Example.Movies.(Pacific).us2", "Example Movies (Pacific)");
const EAST: (&str, &str) = ("examplemovies.us", "Example Movies (E)");

const MAIN: (&str, &str) = ("Example.Channel.HD.us2", "Example Channel HD");
const ARTICLE: (&str, &str) = (
    "The.Example.Channel.HD.(Pacific).us2",
    "The Example Channel HD (Pacific)",
);

#[test]
fn paired_main_and_article_pacific_listings_use_the_original_pacific_times() {
    for pair in [[MAIN, ARTICLE], [ARTICLE, MAIN]] {
        let index = scheduled(&pair);
        for name in [
            "US:* Example Channel West HD",
            "US: Example Channel West HD",
        ] {
            let ch = channel(name, "examplechannel.us");
            assert!(
                matches!(resolve(&ch, &index, &Overrides::default()), Resolution::Applied(m)
                    if m.guide.id == ARTICLE.0 && m.shift_hours == 0),
                "{name}"
            );
        }
    }
}

#[test]
fn a_schedule_gap_does_not_turn_a_distinct_station_into_an_alias() {
    let ch = channel("US:* Example Channel West", "examplechannel.us");
    let brand = ("brand.us", "The Example Channel");
    for guides in [[MAIN, ARTICLE, brand], [brand, ARTICLE, MAIN]] {
        let mut index = GuideIndex::default();
        for (id, name) in guides {
            index.add("linear", &guide(id, name));
        }
        index.mark_scheduled(MAIN.0);
        index.mark_scheduled(ARTICLE.0);
        assert_withheld(&ch, &index);
        index.add("linear", &guide("native.us", "Example Channel West"));
        index.mark_scheduled("native.us");
        assert!(
            matches!(resolve(&ch, &index, &Overrides::default()), Resolution::Applied(m)
            if m.guide.id == "native.us" && m.shift_hours == 0)
        );
    }
}

#[test]
fn leading_articles_need_a_unique_pair_in_the_same_linear_feed() {
    let ch = channel("US:* Example Channel West", "examplechannel.us");
    for pair in [[MAIN, ARTICLE], [ARTICLE, MAIN]] {
        let mut index = GuideIndex::default();
        for (id, name) in pair {
            index.add("linear", &guide(id, name));
        }
        index.mark_scheduled(pair[0].0);
        assert_withheld(&ch, &index);
        let mut split = scheduled(&[pair[0]]);
        split.add("other", &guide(pair[1].0, pair[1].1));
        split.mark_scheduled(pair[1].0);
        assert_withheld(&ch, &split);
        let mut fast = scheduled(&[pair[0]]);
        fast.add_fast("linear", &guide(pair[1].0, pair[1].1));
        fast.mark_scheduled(pair[1].0);
        assert_withheld(&ch, &fast);
        for extra in [
            ("duplicate.us", pair[0].1),
            ("brand.us", "The Example Channel"),
        ] {
            assert_withheld(&ch, &scheduled(&[pair[0], pair[1], extra]));
        }
    }
    let exact = ("native.us", "Example Channel (Pacific)");
    let index = scheduled(&[MAIN, ARTICLE, exact]);
    assert!(
        matches!(resolve(&ch, &index, &Overrides::default()), Resolution::Applied(m) if m.guide.id == exact.0)
    );
    assert_withheld(
        &ch,
        &scheduled(&[MAIN, ARTICLE, exact, ("same.us", exact.1)]),
    );
}

#[test]
fn decorated_labels_and_paired_guides_need_a_plain_us_market_suffix() {
    let direct = ("native.us2", "Example Channel (Pacific)");
    for (name, pair) in [
        ("US:* Example Channel West", [MAIN, direct]),
        ("USA Example Channel West", [MAIN, direct]),
        ("US: Example Channel West", [MAIN, ARTICLE]),
    ] {
        let index = scheduled(&pair);
        for suffix in ["us-west", "us+1", "us[W]", "us_2", "ca", "us@East"] {
            assert_withheld(&channel(name, &format!("examplechannel.{suffix}")), &index);
        }
        for suffix in ["us", "US2", "us@HD"] {
            let ch = channel(name, &format!("examplechannel.{suffix}"));
            assert!(
                matches!(resolve(&ch, &index, &Overrides::default()), Resolution::Applied(m)
                    if m.guide.id == pair[1].0 && m.shift_hours == 0)
            );
        }
    }
}

#[test]
fn both_guide_editions_need_a_plain_us_market_or_quality_tag() {
    for name in ["US:* Example Channel West", "USA Example Channel West"] {
        let ch = channel(name, "examplechannel.us");
        for suffix in ["us+1", "us@+1", "us_E", "us-west", "us@HD@East"] {
            let id = format!("sample.{suffix}");
            assert_withheld(&ch, &scheduled(&[(&id, "Example Channel (Pacific)")]));
            assert_withheld(&ch, &scheduled(&[MAIN, (&id, ARTICLE.1)]));
            assert_withheld(&ch, &scheduled(&[(&id, MAIN.1), ARTICLE]));
        }
        let index = scheduled(&[("main.US@HD", MAIN.1), ("native.us2@FHD", ARTICLE.1)]);
        assert!(
            matches!(resolve(&ch, &index, &Overrides::default()), Resolution::Applied(m)
            if m.guide.id == "native.us2@FHD" && m.shift_hours == 0)
        );
    }
}

#[test]
fn a_delayed_or_opposite_group_cannot_confirm_a_station_edition() {
    for pair in [
        [MAIN, ARTICLE],
        [MAIN, ("native.us", "Example Channel West")],
    ] {
        let index = scheduled(&pair);
        let mut ch = channel("US:* Example Channel West", "examplechannel.us");
        for group in [
            "USA | Family +1",
            "USA | Movies (Delayed)",
            "US | Family East",
            "US | Movies (E)",
            "USA | Family | CA",
            "USA | Family | Canada",
            "US | East | Family",
            "USA | Family | FR",
            "US | Family | MX",
            "USA | Family | DE | HD",
        ] {
            ch.group = Some(group.to_owned());
            assert_withheld(&ch, &index);
        }
        for group in [
            "US | Family Pacific",
            "US | East Coast Movies",
            "US | West Palm Beach",
            "USA | MY NETWORK",
        ] {
            ch.group = Some(group.to_owned());
            assert!(
                matches!(resolve(&ch, &index, &Overrides::default()), Resolution::Applied(m)
                if m.guide.id == pair[1].0 && m.shift_hours == 0)
            );
        }
        let mut east = channel("US: Example Channel East", "examplechannel.us");
        east.group = Some("US | Family West".to_owned());
        assert_withheld(&east, &index);
    }
}

#[test]
fn multi_segment_us_labels_cannot_bypass_group_conflicts_by_id() {
    let index = scheduled(&[("examplechannel.us", "Example Channel West")]);
    let mut ch = channel("US | Family | Example Channel West", "examplechannel.us");
    ch.group = Some("US | East | Family".to_owned());
    assert_withheld(&ch, &index);
    ch.group = Some("US | West | Family".to_owned());
    assert!(
        matches!(resolve(&ch, &index, &Overrides::default()), Resolution::Applied(m)
        if m.matcher == Matcher::TvgId && m.shift_hours == 0)
    );
}

#[test]
fn a_state_like_prefix_cannot_veto_an_exact_foreign_id() {
    let index = scheduled(&[("example.uk", "Example")]);
    let mut ch = channel("IN|UK | Example", "example.uk");
    ch.group = Some("UK | Family".to_owned());
    assert!(
        matches!(resolve(&ch, &index, &Overrides::default()), Resolution::Applied(m)
            if m.matcher == Matcher::TvgId && m.guide.id == "example.uk")
    );
}

#[test]
fn article_matching_never_removes_station_or_market_qualifiers() {
    let index = scheduled(&[MAIN, ARTICLE]);
    for label in [
        "US:** Example Channel West",
        "US: * Example Channel West",
        "US:* Example* Channel West",
        "US:* Example Channel+ West",
        "US:* Example Channel West +1",
        "US:* Example Channel (Spanish) West",
        "CA:* Example Channel West",
        "US:* Event 1 | Example Channel West",
    ] {
        assert_withheld(&channel(label, "examplechannel.us"), &index);
    }
    let mut ch = channel("US:* Example Channel West", "examplechannel.us");
    for other in [
        ("foreign.ca", ARTICLE.1),
        ("late.us", "The Example Channel (+1) (Pacific)"),
        ("east.us", "The Example Channel (East)"),
    ] {
        assert_withheld(&ch, &scheduled(&[MAIN, other]));
    }
    for group in [None, Some("UK | Movies"), Some("US | Events")] {
        ch.group = group.map(str::to_owned);
        assert_withheld(&ch, &index);
    }
}

#[test]
fn country_codes_inside_a_local_group_do_not_override_the_call_sign() {
    let index = scheduled(&[("WXYZ-DT.us_locals1", "Example Affiliate (WXYZ)")]);
    let mut ch = channel("USA MyTV (WXYZ)", "wxyz.us");
    for group in [
        "USA | LOCAL - CW & MY",
        "USA | MY NETWORK",
        "US | West Palm Beach",
    ] {
        ch.group = Some(group.to_owned());
        assert!(
            matches!(resolve(&ch, &index, &Overrides::default()), Resolution::Applied(m) if m.matcher == Matcher::CallSign)
        );
    }
    ch.group = Some("US | Family | CA".to_owned());
    assert_withheld(&ch, &index);
}

#[test]
fn only_one_compatible_scheduled_linear_identity_can_win() {
    let other = ("second.us2", "Example Movies (W)");
    for label in ["USA Example Movies West", "US | Example Movies West"] {
        let ch = channel(label, "examplemovieswest.us");
        for guides in [[PACIFIC, other], [other, PACIFIC]] {
            let mut index = GuideIndex::default();
            for (id, display) in guides {
                index.add("public", &guide(id, display));
            }
            index.add_fast("service", &guide("fast.us", PACIFIC.1));
            index.mark_scheduled("fast.us");
            assert_withheld(&ch, &index);
            index.mark_scheduled(PACIFIC.0);
            assert!(
                matches!(resolve(&ch, &index, &Overrides::default()), Resolution::Applied(m) if m.guide.id == PACIFIC.0)
            );
            index.mark_scheduled(other.0);
            assert_withheld(&ch, &index);
        }
    }
    let ch = channel("USA Example Movies West", "examplemovieswest.us");
    for id in ["examplemovieseast.us", "wrong.ca"] {
        assert_withheld(&ch, &scheduled(&[(id, PACIFIC.1)]));
    }
}

#[test]
fn legacy_candidates_cannot_bypass_conflicting_market_or_edition_evidence() {
    let index = scheduled(&[EAST, PACIFIC]);
    for (name, id, group) in [
        (
            "US | Example Movies West",
            "examplemovieswest.uk",
            "US | Family",
        ),
        (
            "US | Example Movies West",
            "examplemovieswest.us",
            "CA | Family",
        ),
        (
            "US | Example Movies West",
            "examplemovieswest.us",
            "US | PPV Events",
        ),
        (
            "US | Example Movies West",
            "examplemovieswest.us",
            "US | 24/7 Kids",
        ),
        (
            "US | Example Movies East",
            "examplemovieswest.us",
            "US | Family",
        ),
        (
            "US | Example Movies (W)",
            "examplemovieseast.us",
            "US | Family",
        ),
        ("US | Example Movies (Français)", "unused.us", "US | Family"),
        (
            "US | Example Movies (+1)",
            "examplemovies.us",
            "US | Family",
        ),
    ] {
        let mut ch = channel(name, id);
        ch.group = Some(group.to_owned());
        assert_withheld(&ch, &index);
    }
    let mut fast = GuideIndex::default();
    fast.add_fast("fast", &guide("service", PACIFIC.1));
    fast.mark_scheduled("service");
    assert_withheld(&channel("US | Example Movies (W)", EAST.0), &fast);
}

#[test]
fn established_us_labels_prefer_a_native_west_guide_over_the_shifted_base() {
    let mut ch = channel("US | Example Movies West", "examplemovieswest.us");
    ch.group = None;
    let mut index = scheduled(&[EAST]);
    index.add("linear", &guide(PACIFIC.0, PACIFIC.1));
    let pick = |index: &GuideIndex| resolve(&ch, index, &Overrides::default());
    assert!(
        matches!(pick(&index), Resolution::Applied(m) if m.guide.id == EAST.0 && m.shift_hours == 3)
    );
    index.mark_scheduled(PACIFIC.0);
    assert!(
        matches!(pick(&index), Resolution::Applied(m) if m.guide.id == PACIFIC.0 && m.shift_hours == 0)
    );
}

#[test]
fn compatible_west_id_spellings_prefer_the_native_guide() {
    let index = scheduled(&[EAST, PACIFIC]);
    for id in [
        "ExampleMovies-West.us",
        "ExampleMovies-West.us@HD",
        "ExampleMovies_Pacific.us",
    ] {
        let ch = channel("USA Example Movies West", id);
        assert!(
            matches!(resolve(&ch, &index, &Overrides::default()), Resolution::Applied(m) if m.guide.id == PACIFIC.0 && m.shift_hours == 0),
            "{id}"
        );
    }
}

#[test]
fn quality_tags_can_precede_or_follow_the_feed_qualifier() {
    for display in [
        "Example Movies HD (Pacific)",
        "Example Movies (Pacific) HD",
        "Example Movies (W)",
    ] {
        let index = scheduled(&[(PACIFIC.0, display), EAST]);
        let ch = channel("USA Example Movies FHD West", "examplemovieswest.us");
        let result = resolve(&ch, &index, &Overrides::default());
        assert!(
            matches!(&result, Resolution::Applied(m) if m.guide.id == PACIFIC.0 && m.shift_hours == 0),
            "{display}: {result:?}"
        );
    }
}

#[test]
fn a_west_marker_is_not_a_call_sign_or_a_city_edition() {
    let foreign = ("trail.ca", "Cedar Trail (West)");
    let unrelated = ("river.us", "River Drama (West)");
    for guides in [[foreign, unrelated], [unrelated, foreign]] {
        let index = scheduled(&guides);
        assert!(index.by_call_sign("WEST").is_empty());
        for name in ["USA Cedar Trail (West) HD", "US | FOX - WEST"] {
            assert_eq!(call_sign(name), None);
            let mut ch = channel(name, "cedartrailwest.us");
            ch.group = Some("CA | Family".to_owned());
            assert_withheld(&ch, &index);
        }
    }
    let locals = scheduled(&[("local.us_locals1", "Example (West) (WXYZ)")]);
    for label in [
        "West Palm Beach (WXYZ)",
        "West Des Moines (WXYZ)",
        "West Michigan (WXYZ)",
        "US | Example (West) (WXYZ)",
    ] {
        let ch = Channel::named("1", label);
        assert!(
            matches!(resolve(&ch, &locals, &Overrides::default()), Resolution::Applied(m) if m.matcher == Matcher::CallSign),
            "{label}"
        );
    }
}

fn assert_withheld(ch: &Channel, index: &GuideIndex) {
    let result = resolve(ch, index, &Overrides::default());
    assert!(
        !matches!(result, Resolution::Applied(_)),
        "applied an unsafe guide to {ch:?}: {result:?}"
    );
}

#[test]
fn a_us_linear_group_must_corroborate_alternative_country_labels() {
    let index = scheduled(&[PACIFIC]);
    let mut ch = channel("USA Example Movies West", "examplemovieswest.us");
    for group in [
        "USA | Family",
        "| US | Kids",
        "US | Movies",
        "AM | USA FAMILY",
    ] {
        ch.group = Some(group.to_owned());
        assert!(
            matches!(
                resolve(&ch, &index, &Overrides::default()),
                Resolution::Applied(_)
            ),
            "{group}"
        );
    }
    for group in [
        "",
        "Family",
        "CA | Family",
        "US | CA | Movies",
        "USA | PPV",
        "US | Events",
        "US | 24/7 Movies",
        "USA | FAST",
        "USA | Loops",
        "USA | Music Choice",
        "AM | USA EVENT 1",
        "USA | UK Sports",
    ] {
        ch.group = Some(group.to_owned());
        assert_withheld(&ch, &index);
    }
    ch.group = None;
    assert_withheld(&ch, &index);
    let mut no_id = channel("USA Example Movies West", "");
    no_id.tvg_id = None;
    assert_withheld(&no_id, &index);
}

#[test]
fn alternate_country_labels_need_a_specific_station_and_an_exact_edition() {
    for (label, id, name) in [
        ("USA Network", "network.us", "Network"),
        ("USA News", "news.us", "News"),
        ("USA Action", "action.us", "Action"),
        ("USA ABC", "abc.us", "ABC"),
        ("USA 24", "24.us", "24"),
        (
            "USA Example News (Español)",
            "examplenews.us",
            "Example News",
        ),
        (
            "USA Example News",
            "examplenews.us",
            "Example News (Español)",
        ),
        ("USA Example TV News", "examplenews.us", "Example News"),
        ("USA Example TV News", "exampletvnews.us", "Example News"),
        ("USA Example News (+1)", "examplenews.us", "Example News"),
        ("USA Example News", "examplenews.us", "Example News (+1)"),
        (
            "USA Example News (Central)",
            "examplenews.us",
            "Example News",
        ),
        (
            "US: Example News - West East",
            "examplenewswest.us",
            "Example News Pacific",
        ),
        ("USA Example News [Alt]", "examplenews.us", "Example News"),
        ("USA Example News", "examplekids.us", "Example News"),
        ("USA Example News", "examplenews.ca", "Example News"),
        ("USA Example News", "examplenews.us", "Example News!"),
    ] {
        let index = scheduled(&[("public.us2", name)]);
        assert_withheld(&channel(label, id), &index);
    }
}

#[test]
fn a_shared_id_never_puts_east_programmes_on_the_west_channel() {
    for guides in [[EAST, PACIFIC], [PACIFIC, EAST]] {
        let index = scheduled(&guides);
        for (label, guide_id) in [
            ("USA Example Movies West", PACIFIC.0),
            ("USA Example Movies West [HD]", PACIFIC.0),
            ("US | Example Movies West (HD)", PACIFIC.0),
            ("USA Example Movies (W)", PACIFIC.0),
            ("US | Example Movies (W) HD", PACIFIC.0),
            ("USA Example Movies (E)", EAST.0),
            ("USA Example Movies East", EAST.0),
        ] {
            let ch = channel(label, EAST.0);
            let matches = candidates(&ch, &index);
            assert!(
                matches
                    .iter()
                    .all(|m| m.guide.id == guide_id && m.shift_hours == 0),
                "{label}: {matches:?}"
            );
            assert!(
                matches!(
                    resolve(&ch, &index, &Overrides::default()),
                    Resolution::Applied(_)
                ),
                "{label}"
            );
        }
    }
    let only_east = scheduled(&[EAST]);
    for name in ["USA Example Movies West", "US | Example Movies (W)"] {
        assert!(candidates(&channel(name, EAST.0), &only_east).is_empty());
    }
}

#[test]
fn corroborated_us_labels_select_the_scheduled_pacific_edition() {
    let index = scheduled(&[PACIFIC]);
    for name in [
        "USA Example Movies West",
        "US: Example Movies West",
        "US:* Example Movies West HD",
        "USA:* Example Movies West",
        "USA: Example Movies Pacific HD",
        "|US| Example Movies (West)",
        "| USA | Example Movies West",
        "USA | Example Movies West",
    ] {
        let ch = channel(name, "examplemovieswest.us");
        let Resolution::Applied(m) = resolve(&ch, &index, &Overrides::default()) else {
            panic!("no guide applied for {name}");
        };
        assert_eq!(
            (m.guide.id.as_str(), m.shift_hours),
            (PACIFIC.0, 0),
            "{name}"
        );
    }
}
