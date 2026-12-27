use super::*;

const LENGTH: u64 = 100_000;
const HALF: u64 = 50_000;
const FINISHED: u64 = 95_000;
const AFTER_ITS_RELEASE: u64 = 1_600_000_000_000;
const LONG_AFTER: u64 = 4_000_000_000_000;

fn restarted(f: &Fixture) -> LocalEngine {
    LocalEngine::without_default_addons(f.dir.join("local.sqlite").to_string_lossy().into(), f.secrets.clone()).unwrap()
}

fn episodes(id: &str, released: &[&str]) -> Value {
    let names = ["First Light", "The Long Way Round", "High Water", "Slow Return"];
    released
        .iter()
        .enumerate()
        .map(|(at, date)| {
            let number = at + 1;
            json!({"id":format!("{id}:1:{number}"),"title":names[at],"season":1,"episode":number,"released":date})
        })
        .collect()
}

fn play(engine: &LocalEngine, card: &Card, position: u64) {
    engine
        .record_progress(
            "default".into(),
            scope(engine).revision,
            serde_json::to_string(card).unwrap(),
            position,
            LENGTH,
        )
        .unwrap()
}

fn played_at(engine: &LocalEngine, card: &Card, position: u64, at: u64) {
    let current = scope(engine);
    engine.store.lock().unwrap().record_playback(&current, card, position, LENGTH, at).unwrap()
}

fn row(engine: &LocalEngine) -> Vec<Card> {
    engine.continue_row(&scope(engine)).unwrap().map_or(vec![], |row| row.cards)
}

fn only(engine: &LocalEngine, context: &str) -> Card {
    let mut cards = row(engine);
    assert_eq!(cards.len(), 1, "{context}");
    cards.remove(0)
}

fn assert_offers(card: &Card, id: &str, line: &str, context: &str) {
    assert_eq!(card.identity.id, id, "{context}");
    assert_eq!(card.title, "Paper Lanterns", "{context}");
    assert_eq!(card.subtitle.as_deref(), Some(line), "{context}");
    assert_eq!(card.progress, None, "{context}");
    assert!(card.badges.is_empty(), "{context}: {:?}", card.badges);
}

fn assert_watched(card: &Card, id: &str, context: &str) {
    assert_eq!(card.identity.id, id, "{context}");
    assert_eq!(card.title, "Paper Lanterns", "{context}");
    assert_eq!(card.subtitle, None, "{context}");
    assert_eq!(card.progress, None, "{context}");
    assert_eq!(card.badges, ["Watched"], "{context}");
}

fn enriched(engine: &LocalEngine, id: &str, videos: Value) -> Vec<Card> {
    let home = engine.home("default".into()).unwrap();
    let plan: Value = serde_json::from_str(&engine.plan_home_enrichment("default".into(), home).unwrap()).unwrap();
    let answer = json!([{"operation":plan["requests"][0]["operation"],"body":series_body(id, videos)}]);
    let home: viptv_engine::presentation::HomeSnapshot = serde_json::from_str(
        &engine.project_home_enrichment(plan["operation"].as_str().unwrap().into(), answer.to_string()).unwrap(),
    )
    .unwrap();
    home.rows.into_iter().find(|row| row.id == "continue").unwrap().cards
}

#[test]
fn a_finished_episode_hands_its_place_to_the_next_one() {
    for id in ["private-show", "tt0000042"] {
        let f = fixture();
        let videos = episodes(id, &["2020-01-06T00:00:00.000Z", "2020-01-13T00:00:00.000Z", "2020-01-20T00:00:00.000Z", "2100-01-27T00:00:00.000Z"]);
        let details = opened_episodes(&f.engine, &f.providers[0], id, videos);
        play(&f.engine, &details.episodes[0], FINISHED);
        assert_offers(&only(&f.engine, id), &format!("{id}:1:2"), "S1 E2 · The Long Way Round", id);

        let second = restarted(&f);
        let next = only(&second, id);
        assert_offers(&next, &format!("{id}:1:2"), "S1 E2 · The Long Way Round", "after a restart");
        play(&second, &next, HALF);
        let resumed = only(&second, id);
        assert_eq!(resumed.progress, Some(0.5), "{id}, played from its own card");
        assert_eq!(resumed.title, "Paper Lanterns", "{id}, played from its own card");
        assert_eq!(resumed.subtitle.as_deref(), Some("S1 E2 · The Long Way Round"), "{id}, played from its own card");

        play(&second, &resumed, FINISHED);
        let third = restarted(&f);
        let last = only(&third, id);
        assert_offers(&last, &format!("{id}:1:3"), "S1 E3 · High Water", "after the second episode");
        play(&third, &last, FINISHED);
        assert_watched(&only(&restarted(&f), id), &format!("{id}:1:3"), "once the next one is not out yet");
    }
}

#[test]
fn a_finished_series_stays_as_watched_while_no_next_episode_is_known() {
    for (known, released) in [
        ("the last episode", vec!["2020-01-06T00:00:00.000Z"]),
        ("the next one without a date", vec!["2020-01-06T00:00:00.000Z", ""]),
        ("the next one not out yet", vec!["2020-01-06T00:00:00.000Z", "2100-01-13T00:00:00.000Z"]),
    ] {
        let f = fixture();
        let details = opened_episodes(&f.engine, &f.providers[0], "private-show", episodes("private-show", &released));
        play(&f.engine, &details.episodes[0], FINISHED);
        assert_watched(&only(&f.engine, known), "private-show:1:1", known);
        assert_watched(&only(&restarted(&f), known), "private-show:1:1", known);
    }
}

#[test]
fn an_episode_finished_before_its_series_was_known_moves_on_with_the_details() {
    let f = fixture();
    let videos = episodes("private-show", &["2020-01-06T00:00:00.000Z", "2020-01-13T00:00:00.000Z"]);
    let mut episode = hint(&f.engine, &f.providers[0], "series", "private-show:1:1");
    episode.identity.episode = Some(EpisodeCoordinates { order: "aired".into(), season: Some(1), episode: 1 });
    episode.parent_identity = Some(MediaIdentity {
        id: "private-show".into(),
        kind: "series".into(),
        ids: vec![],
        episode: None,
        edition: None,
    });
    played_at(&f.engine, &episode, FINISHED, AFTER_ITS_RELEASE);
    assert_eq!(only(&f.engine, "before").badges, ["Watched"]);

    let cards = enriched(&f.engine, "private-show", videos);
    assert_eq!(cards.len(), 1);
    assert_offers(&cards[0], "private-show:1:2", "S1 E2 · The Long Way Round", "with the details");
}

#[test]
fn a_series_has_one_card_at_the_place_the_viewer_reached() {
    let released = ["2020-01-06T00:00:00.000Z", "2020-01-13T00:00:00.000Z", "2020-01-20T00:00:00.000Z", "2020-01-27T00:00:00.000Z"];
    for (played, plays, place, progress) in [
        ("two half-watched episodes", vec![(0, HALF), (1, HALF)], "private-show:1:2", Some(0.5)),
        ("a finished one after a half-watched one", vec![(0, HALF), (1, FINISHED)], "private-show:1:3", None),
        ("an earlier one seen again", vec![(2, FINISHED), (0, FINISHED)], "private-show:1:4", None),
        ("the one after it opened but never started", vec![(0, FINISHED), (1, 0)], "private-show:1:2", None),
        ("an earlier one being seen again", vec![(2, FINISHED), (0, HALF)], "private-show:1:1", Some(0.5)),
    ] {
        let f = fixture();
        let details = opened_episodes(&f.engine, &f.providers[0], "private-show", episodes("private-show", &released));
        for (at, (episode, position)) in plays.into_iter().enumerate() {
            played_at(&f.engine, &details.episodes[episode], position, 10 + at as u64);
        }
        let card = only(&f.engine, played);
        assert_eq!(card.identity.id, place, "{played}");
        assert_eq!(card.progress, progress, "{played}");
    }
}

#[test]
fn an_addon_that_is_gone_no_longer_says_what_comes_next() {
    let f = fixture();
    let videos = episodes("private-show", &["2020-01-06T00:00:00.000Z", "2020-01-13T00:00:00.000Z"]);
    let details = opened_episodes(&f.engine, &f.providers[0], "private-show", videos);
    play(&f.engine, &details.episodes[0], FINISHED);
    f.engine.set_addon_enabled("default".into(), f.providers[0].clone(), false).unwrap();
    assert_watched(&only(&f.engine, "disabled"), "private-show:1:1", "disabled");
    f.engine.set_addon_enabled("default".into(), f.providers[0].clone(), true).unwrap();
    assert_offers(&only(&f.engine, "enabled again"), "private-show:1:2", "S1 E2 · The Long Way Round", "enabled again");
}

#[test]
fn a_next_episode_the_addon_no_longer_lists_is_given_up() {
    let f = fixture();
    let released = ["2020-01-06T00:00:00.000Z", "2020-01-13T00:00:00.000Z"];
    let details = opened_episodes(&f.engine, &f.providers[0], "private-show", episodes("private-show", &released));
    play(&f.engine, &details.episodes[0], FINISHED);
    let mut videos = episodes("private-show", &released);
    videos[1]["id"] = json!("private-show:renamed");
    let engine = restarted(&f);
    assert_watched(&enriched(&engine, "private-show", videos.clone())[0], "private-show:1:1", "its old name is gone");
    let moved_on = enriched(&engine, "private-show", videos);
    assert_offers(&moved_on[0], "private-show:renamed", "S1 E2 · The Long Way Round", "read again");
}

#[test]
fn the_list_says_what_each_card_stands_for() {
    let f = fixture();
    let show = |id: &str, last: &str| {
        let videos = episodes(id, &["2020-01-06T00:00:00.000Z", last]);
        opened_episodes(&f.engine, &f.providers[0], id, videos).episodes.remove(0)
    };
    played_at(&f.engine, &show("half", "2020-01-13T00:00:00.000Z"), HALF, 40);
    played_at(&f.engine, &show("next", "2020-01-13T00:00:00.000Z"), FINISHED, 30);
    played_at(&f.engine, &show("waiting", "2100-01-13T00:00:00.000Z"), FINISHED, 20);
    played_at(&f.engine, &show("undated", ""), FINISHED, 10);
    let page: viptv_engine::continuation::ContinuationPage =
        serde_json::from_str(&f.engine.continue_watching("default".into(), 0, 24).unwrap()).unwrap();
    assert!(page.complete);
    let shown = page
        .entries
        .iter()
        .map(|entry| (entry.card.identity.id.as_str(), format!("{:?}", entry.status)))
        .collect::<Vec<_>>();
    let shown = shown.iter().map(|(id, status)| (*id, status.as_str())).collect::<Vec<_>>();
    assert_eq!(
        shown,
        [("next:1:2", "Next"), ("half:1:1", "Resume"), ("waiting:1:1", "Upcoming"), ("undated:1:1", "Unavailable")]
    );
    assert_eq!(page.entries[0].previous_identity.as_ref().unwrap().id, "next:1:1");
    assert_eq!(page.entries[0].card.badges, ["+1"]);
    let waited_for = page.entries[2].next_episode.as_ref().unwrap();
    assert_eq!(waited_for.identity.id, "waiting:1:2");
    assert_eq!(waited_for.released_at_date.as_deref(), Some("2100-01-13"));
}

#[test]
fn history_names_the_show_and_its_episode() {
    let f = fixture();
    let videos = episodes("private-show", &["2020-01-06T00:00:00.000Z", "2020-01-13T00:00:00.000Z"]);
    let details = opened_episodes(&f.engine, &f.providers[0], "private-show", videos);
    play(&f.engine, &details.episodes[1], HALF);
    let film = detail(&f.engine, &hint(&f.engine, &f.providers[0], "movie", "film"), None);
    played_at(&f.engine, &film, HALF, 10);
    let history: Value = serde_json::from_str(&restarted(&f).history("default".into()).unwrap()).unwrap();
    assert_eq!(history[0]["card"]["identity"]["id"], "private-show:1:2");
    assert_eq!(history[0]["card"]["title"], "Paper Lanterns");
    assert_eq!(history[0]["episode_title"], "The Long Way Round");
    assert_eq!(history[1]["card"]["title"], film.title.as_str());
    assert!(history[1].get("episode_title").is_none());
}

#[test]
fn a_finished_film_leaves_the_row() {
    let f = fixture();
    let film = detail(&f.engine, &hint(&f.engine, &f.providers[0], "movie", "film"), None);
    play(&f.engine, &film, HALF);
    assert_eq!(row(&f.engine).len(), 1);
    play(&f.engine, &film, FINISHED);
    assert!(row(&f.engine).is_empty());
}

fn remove(engine: &LocalEngine, card: &Card) {
    engine.remove_from_continue_watching("default".into(), serde_json::to_string(card).unwrap()).unwrap()
}

fn removed_at(engine: &LocalEngine, card: &Card, at: u64) {
    let current = scope(engine);
    engine.store.lock().unwrap().remove_played_title(&current, card, at).unwrap()
}

fn assert_away(engine: &LocalEngine, context: &str) {
    assert!(row(engine).is_empty(), "{context}");
    let page: Value = serde_json::from_str(&engine.continue_watching("default".into(), 0, 24).unwrap()).unwrap();
    assert_eq!(page["entries"], json!([]), "{context}");
}

#[test]
fn a_removed_title_stays_away_until_it_is_played_again() {
    let released = "2020-01-06T00:00:00.000Z";
    for (title, dates, position) in [
        ("a half-watched film", vec![], HALF),
        ("a half-watched episode", vec![released, "2020-01-13T00:00:00.000Z"], HALF),
        ("a series with a next episode", vec![released, "2020-01-13T00:00:00.000Z"], FINISHED),
        ("a series watched to its end", vec![released], FINISHED),
    ] {
        let f = fixture();
        let played = if dates.is_empty() {
            detail(&f.engine, &hint(&f.engine, &f.providers[0], "movie", "film"), None)
        } else {
            opened_episodes(&f.engine, &f.providers[0], "private-show", episodes("private-show", &dates)).episodes.remove(0)
        };
        play(&f.engine, &played, position);
        let shown = only(&f.engine, title);
        remove(&f.engine, &shown);
        assert_away(&f.engine, title);

        let engine = restarted(&f);
        assert_away(&engine, &format!("{title}, after a restart"));
        let history: Value = serde_json::from_str(&engine.history("default".into()).unwrap()).unwrap();
        assert_eq!(history.as_array().unwrap().len(), 1, "{title} stays in the history");

        played_at(&engine, &played, position, LONG_AFTER);
        assert_eq!(only(&engine, title).identity.id, shown.identity.id, "{title}, played again");
    }
}

#[test]
fn a_removed_series_returns_with_an_episode_that_came_out_after_the_removal() {
    const BEFORE_THE_THIRD: u64 = 1_600_000_000_000;
    const AFTER_THE_THIRD: u64 = 1_700_000_000_000;
    let released = ["2020-01-06T00:00:00.000Z", "2020-01-13T00:00:00.000Z", "2020-12-07T00:00:00.000Z", "2100-01-04T00:00:00.000Z"];
    for (position, place) in [(HALF, "private-show:1:1"), (FINISHED, "private-show:1:2")] {
        let f = fixture();
        let details = opened_episodes(&f.engine, &f.providers[0], "private-show", episodes("private-show", &released));
        played_at(&f.engine, &details.episodes[0], position, 10);
        let film = detail(&f.engine, &hint(&f.engine, &f.providers[0], "movie", "film"), None);
        played_at(&f.engine, &film, HALF, BEFORE_THE_THIRD + 1);

        removed_at(&f.engine, &details.episodes[0], BEFORE_THE_THIRD);
        let shown = row(&f.engine).into_iter().map(|card| card.identity.id).collect::<Vec<_>>();
        assert_eq!(shown, [place, "film"], "it stands at the time of the release");
        removed_at(&f.engine, &details.episodes[0], AFTER_THE_THIRD);
        assert_eq!(only(&f.engine, "removed again").identity.id, "film");
    }
}

#[test]
fn an_undone_removal_brings_the_same_card_back() {
    let f = fixture();
    let videos = episodes("private-show", &["2020-01-06T00:00:00.000Z", "2020-01-13T00:00:00.000Z"]);
    let details = opened_episodes(&f.engine, &f.providers[0], "private-show", videos);
    play(&f.engine, &details.episodes[0], FINISHED);
    let shown = only(&f.engine, "before");
    remove(&f.engine, &shown);
    f.engine.return_to_continue_watching("default".into(), serde_json::to_string(&shown).unwrap()).unwrap();
    let back = only(&f.engine, "after");
    assert_eq!(serde_json::to_value(back).unwrap(), serde_json::to_value(shown).unwrap());
}

#[test]
fn a_removal_leaves_the_same_id_of_another_addon_alone() {
    let f = fixture();
    let shown = |provider: &str| {
        let videos = episodes("private-show", &["2020-01-06T00:00:00.000Z"]);
        opened_episodes(&f.engine, provider, "private-show", videos).episodes.remove(0)
    };
    let (first, second) = (shown(&f.providers[0]), shown(&f.providers[1]));
    play(&f.engine, &first, FINISHED);
    play(&f.engine, &second, FINISHED);
    assert_eq!(row(&f.engine).len(), 2);
    remove(&f.engine, &first);
    assert_eq!(only(&f.engine, "the other one").metadata_origin, second.metadata_origin);
    let stranger = hint(&f.engine, &f.providers[0], "series", "never-played");
    assert!(f.engine.remove_from_continue_watching("default".into(), serde_json::to_string(&stranger).unwrap()).is_err());
}

#[test]
fn the_list_pages_through_every_title_and_the_home_row_has_its_newest_twelve() {
    fn page(engine: &LocalEngine, offset: u32, limit: u32) -> (Vec<String>, Option<u32>) {
        let page: Value = serde_json::from_str(&engine.continue_watching("default".into(), offset, limit).unwrap()).unwrap();
        let next: Option<u32> = page["next_cursor"].as_str().map(|next| next.parse().unwrap());
        assert_eq!(page["complete"], json!(next.is_none()));
        let id = |entry: &Value| entry["card"]["identity"]["id"].as_str().unwrap().to_owned();
        (page["entries"].as_array().unwrap().iter().map(id).collect(), next)
    }
    fn list(engine: &LocalEngine) -> Vec<String> {
        let (mut titles, mut next) = page(engine, 0, 24);
        while let Some(offset) = next {
            let (more, after) = page(engine, offset, 24);
            titles.extend(more);
            next = after;
        }
        titles
    }
    let shelf = |engine: &LocalEngine| row(engine).into_iter().map(|card| card.identity.id).collect::<Vec<_>>();
    let f = fixture();
    let films: Vec<_> = (0..105).map(|number| hint(&f.engine, &f.providers[0], "movie", &format!("film-{number}"))).collect();
    for (at, film) in films.iter().enumerate() {
        played_at(&f.engine, film, HALF, at as u64 + 1);
    }
    let mut newest_first: Vec<_> = films.iter().rev().map(|film| film.identity.id.clone()).collect();
    assert_eq!(list(&f.engine), newest_first);
    assert_eq!(shelf(&f.engine), newest_first[..12]);
    assert_eq!(page(&f.engine, 0, 500), (newest_first[..100].to_vec(), Some(100)), "one read is never longer than a hundred");
    assert_eq!(page(&f.engine, 100, 100), (newest_first[100..].to_vec(), None));
    assert_eq!(page(&f.engine, 105, 24), (vec![], None));

    remove(&f.engine, &films[100]);
    newest_first.retain(|id| *id != films[100].identity.id);
    assert_eq!(list(&f.engine), newest_first);
    assert_eq!(shelf(&f.engine), newest_first[..12], "the next title moves up");
}
