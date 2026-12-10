#![allow(clippy::unwrap_used, clippy::unnecessary_wraps)]

use live_match::{
    Choice, Confidence, GuideIndex, Match, Matcher, Override, Overrides, Resolution, best, resolve,
};
use live_model::Channel;
use live_xmltv::GuideChannel;

fn guide(id: &str, names: &[&str]) -> GuideChannel {
    GuideChannel {
        id: id.to_owned(),
        names: names.iter().map(|n| (*n).to_owned()).collect(),
        icon: None,
    }
}

fn index() -> GuideIndex {
    let mut index = GuideIndex::default();
    for g in [
        guide("NewsChannel.us", &["News Channel"]),
        guide("MovieChannel.us", &["Movie Channel"]),
        guide("WXXX-DT.us_locals1", &["FOX (WXXX-DT1) Springfield, XX"]),
        guide("x2.us_locals1", &["FOX (WXXX-DT2) Springfield, XX"]),
        guide("Canal10.uy", &["Canal 10"]),
        guide("Canal10.ar", &["Canal 10"]),
        guide("SportsZone.uk", &["Sports Zone"]),
        guide("Kids.pluto", &["Cartoon Classics"]),
        guide("Nature.World.HD.us2", &["Nature World HD"]),
    ] {
        index.add("feed", &g);
    }
    index
}

fn channel(name: &str, tvg_id: Option<&str>) -> Channel {
    Channel {
        tvg_id: tvg_id.map(str::to_owned),
        ..Channel::named("1", name)
    }
}

fn found(channel: &Channel) -> Option<(String, Matcher, i8)> {
    best(channel, &index()).map(|m: Match| (m.guide.id, m.matcher, m.shift_hours))
}

fn hit(id: &str, matcher: Matcher, shift: i8) -> Option<(String, Matcher, i8)> {
    Some((id.to_owned(), matcher, shift))
}

#[test]
fn tvg_id_matches_case_insensitively_without_the_feed_suffix() {
    assert_eq!(
        found(&channel("Whatever", Some("newschannel.US@HD"))),
        hit("NewsChannel.us", Matcher::TvgId, 0)
    );
}

#[test]
fn tvg_id_matches_a_dotted_guide_id_of_the_same_country() {
    assert_eq!(
        found(&channel("Whatever", Some("NatureWorldHD.us"))),
        hit("Nature.World.HD.us2", Matcher::TvgId, 0)
    );
    assert_eq!(found(&channel("Whatever", Some("NatureWorldHD.uk"))), None);
}

#[test]
fn west_feed_tvg_id_uses_the_base_guide_shifted() {
    assert_eq!(
        found(&channel(
            "Movie Channel West",
            Some("MovieChannelPacific.us")
        )),
        hit("MovieChannel.us", Matcher::FeedVariant, 3)
    );
}

#[test]
fn call_sign_prefers_the_main_subchannel() {
    assert_eq!(
        found(&channel("XX | SPRINGFIELD | FOX - WXXX", None)),
        hit("WXXX-DT.us_locals1", Matcher::CallSign, 0)
    );
}

#[test]
fn name_match_is_scoped_by_the_country_prefix() {
    assert_eq!(
        found(&channel("AR | Canal 10 HD", None)),
        hit("Canal10.ar", Matcher::CountryName, 0)
    );
    assert_eq!(
        found(&channel("UY | Canal 10", None)),
        hit("Canal10.uy", Matcher::CountryName, 0)
    );
}

#[test]
fn name_without_a_country_is_only_a_medium_suggestion() {
    let m = best(&channel("Canal 10", None), &index()).unwrap();
    assert_eq!(m.matcher, Matcher::AnyName);
    assert_eq!(m.confidence(), Confidence::Medium);
    assert_eq!(
        found(&channel("US | Sports Zone", None)),
        hit("SportsZone.uk", Matcher::AnyName, 0)
    );
}

#[test]
fn west_name_falls_back_to_the_shifted_main_feed() {
    assert_eq!(
        found(&channel("US | Movie Channel (West)", None)),
        hit("MovieChannel.us", Matcher::CountryName, 3)
    );
}

#[test]
fn unknown_channels_do_not_match() {
    assert_eq!(
        found(&channel("US | Nothing Like It", Some("Nope.us"))),
        None
    );
    assert_eq!(found(&channel("HD", None)), None);
}

#[test]
fn medium_matches_are_suggested_not_applied() {
    let none = Overrides::default();
    assert!(matches!(
        resolve(&channel("Canal 10", None), &index(), &none),
        Resolution::Suggested(_)
    ));
    assert!(matches!(
        resolve(&channel("AR | Canal 10", None), &index(), &none),
        Resolution::Applied(_)
    ));
    assert_eq!(
        resolve(&channel("US | Nothing", None), &index(), &none),
        Resolution::Unmatched
    );
}

#[test]
fn overrides_win_by_stream_id_then_tvg_id() {
    let overrides: Vec<Override> = serde_json::from_str(
        r#"[
            {"stream_id": "1", "choice": "no_guide"},
            {"tvg_id": "Mine.US", "choice": {"guide": "Canal10.uy"}}
        ]"#,
    )
    .unwrap();
    let overrides = Overrides::new(overrides);
    assert_eq!(
        resolve(&channel("AR | Canal 10", None), &index(), &overrides),
        Resolution::NoGuide
    );
    let other = Channel {
        tvg_id: Some("mine.us".into()),
        ..Channel::named("2", "Canal 10")
    };
    assert_eq!(
        resolve(&other, &index(), &overrides),
        Resolution::Pinned("Canal10.uy".into())
    );
    assert_eq!(
        overrides.choice(&other),
        Some(&Choice::Guide("Canal10.uy".into()))
    );
}

#[test]
fn scheduled_guides_are_tracked_by_id() {
    let mut index = index();
    index.mark_scheduled("newschannel.us");
    index.mark_scheduled("Unknown.us");
    assert!(index.is_scheduled("NewsChannel.us@HD"));
    assert!(!index.is_scheduled("MovieChannel.us"));
    assert_eq!(index.scheduled_len(), 1);
}

#[test]
fn a_guide_with_programmes_beats_an_earlier_empty_one_of_the_same_confidence() {
    let mut index = index();
    index.add("public", &guide("Movie.Channel.us2", &["Movie Channel"]));
    let ch = channel("US | Movie Channel", Some("MovieChannel.us"));
    assert_eq!(best(&ch, &index).unwrap().guide.id, "MovieChannel.us");
    index.mark_scheduled("Movie.Channel.us2");
    let m = best(&ch, &index).unwrap();
    assert_eq!(
        (m.guide.id.as_str(), m.matcher),
        ("Movie.Channel.us2", Matcher::TvgId)
    );

    index.add("public", &guide("Canal.10.br", &["Canal 10"]));
    index.mark_scheduled("Canal.10.br");
    let m = best(&channel("AR | Canal 10", None), &index).unwrap();
    assert_eq!(
        m.guide.id, "Canal10.ar",
        "a scheduled medium never beats a high match"
    );
}

fn fast_index() -> GuideIndex {
    let mut index = index();
    index.add_fast("fast/a", &guide("a1b2", &["Classic Westerns"]));
    index.add_fast("fast/a", &guide("c3d4", &["Game Shows"]));
    index.add_fast("fast/b", &guide("e5f6", &["Game Shows"]));
    index.add_fast("fast/b", &guide("g7h8", &["Sports Zone"]));
    index.add_fast("fast/b", &guide("i9j0", &["Cooking"]));
    index.add_fast("fast/b", &guide("k1l2", &["Cooking"]));
    index
}

#[test]
fn name_of_one_fast_channel_per_feed_is_applied_for_us_prefixed_channels() {
    let none = Overrides::default();
    for (name, id) in [
        ("US | Classic Westerns HD", "a1b2"),
        ("US | Game Shows", "c3d4"),
    ] {
        let Resolution::Applied(m) = resolve(&channel(name, None), &fast_index(), &none) else {
            panic!("{name} not applied");
        };
        assert_eq!(
            (m.guide.id.as_str(), m.matcher),
            (id, Matcher::FastName),
            "{name}"
        );
    }
}

#[test]
fn fast_names_skip_unprefixed_loops_foreign_prefixes_and_ambiguous_feeds() {
    let none = Overrides::default();
    for name in [
        "Classic Westerns",
        "24/7 | Classic Westerns",
        "UK | Classic Westerns",
        "US | Cooking",
        "US-Music Choice | Classic Westerns",
    ] {
        assert!(
            matches!(
                resolve(&channel(name, None), &fast_index(), &none),
                Resolution::Suggested(_)
            ),
            "{name}"
        );
    }
}

#[test]
fn fast_names_rank_below_a_country_match_and_above_any_name() {
    let pick = |name| best(&channel(name, None), &fast_index()).map(|m| (m.guide.id, m.matcher));
    assert_eq!(
        pick("UK | Sports Zone"),
        Some(("SportsZone.uk".to_owned(), Matcher::CountryName))
    );
    assert_eq!(
        pick("US | Sports Zone"),
        Some(("g7h8".to_owned(), Matcher::FastName))
    );
}
