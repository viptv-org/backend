use super::*;

pub(super) const CORRECTIONS: [(&str, bool); 5] =
    [("watched", false), ("unwatched", false), ("position", false), ("watched", true), ("unwatched", true)];

pub(super) fn title_of(card: &Value) -> String {
    let title = if card["parent_identity"].is_null() { &card["identity"] } else { &card["parent_identity"] };
    title["id"].as_str().unwrap().to_owned()
}

pub(super) async fn correct(app: &App, card: &Value, action: &str, batch: bool) {
    correct_to(app, card, action, batch, 100, 30).await;
}

pub(super) async fn correct_to(app: &App, card: &Value, action: &str, batch: bool, length_seconds: u64, place_seconds: u64) {
    let identity = &card["identity"];
    let number = json!({"id":identity["id"],"season":identity["episode"]["season"],"episode":identity["episode"]["episode"],"duration":length_seconds});
    let mut item = if batch {
        json!({"id":title_of(card),"type":"series","series_id":title_of(card),"episodes":[number]})
    } else if card["parent_identity"].is_null() {
        json!({"id":identity["id"],"type":identity["kind"],"duration":length_seconds})
    } else {
        let mut item = number;
        item["type"] = identity["kind"].clone();
        item["series_id"] = json!(title_of(card));
        item
    };
    item["name"] = json!("Fixture Show");
    item["action"] = json!(action);
    if action == "position" {
        item["position"] = json!(place_seconds);
    }
    call(app, "PUT", "/api/profiles/1/progress/correct", item).await;
}

pub(super) async fn offered(app: &App) -> std::collections::BTreeSet<String> {
    all(app, "continue").await.iter().map(|entry| title_of(&entry["card"])).collect()
}

pub(super) async fn remove(app: &App, title: &str, context: &str) {
    let entries = all(app, "continue").await;
    let entry = entries
        .iter()
        .find(|entry| title_of(&entry["card"]) == title)
        .unwrap_or_else(|| panic!("{context}: {entries:?}"));
    set_hidden(app, removal(&entry["card"], true)).await;
}

#[tokio::test]
async fn a_removed_title_stays_removed_when_it_is_corrected() {
    let show = show(season(3)).await;
    let app = &show.app;
    let mut cases = Vec::new();
    for (private, scoped) in [(false, false), (false, true), (true, true)] {
        for (state, number, finished) in [
            ("a half-watched film", 0, false),
            ("a half-watched episode", 1, false),
            ("a finished episode", 1, true),
            ("a finale", 3, true),
        ] {
            for (action, batch) in CORRECTIONS {
                if batch && number == 0 {
                    continue;
                }
                let title = if private { format!("private-{}", cases.len()) } else { format!("tt9{:03}", cases.len()) };
                let card = if number == 0 { film(app, &title).await } else { episode(app, 1, &title, 1, number).await };
                let card = held(card, scoped);
                if finished { finish(app, &card).await } else { play(app, &card, 50_000, false).await }
                cases.push((format!("private={private} scoped={scoped}, {state}, {action}, batch={batch}"), title, card, action, batch));
            }
        }
    }
    releases::wait(app, 1).await;
    pass(app, 3 * DAY);
    for (context, title, ..) in &cases {
        remove(app, title, context).await;
    }
    assert_eq!(offered(app).await, Default::default());
    pass(app, DAY);
    for (_, _, card, action, batch) in &cases {
        correct(app, card, action, *batch).await;
    }
    let mut wrong = Vec::new();
    let mut check = |step: &str, offered: std::collections::BTreeSet<String>| {
        wrong.extend(cases.iter().filter(|(_, title, ..)| offered.contains(title)).map(|(context, ..)| format!("{context}: back {step}")));
    };
    check("at once", offered(app).await);
    releases::wait(app, 1).await;
    check("after the refresh", offered(app).await);
    pass(app, DAY);
    load_home(app).await;
    check("a day later", offered(app).await);
    let history = all(app, "history").await;
    for (context, _, card, action, _) in &cases {
        let row = history.iter().find(|item| item["card"]["identity"]["id"] == card["identity"]["id"]);
        let place = row.map(|row| (row["position"].as_f64().unwrap(), row["watched"].as_bool().unwrap()));
        let expected = match *action {
            "watched" => (100.0, true),
            "unwatched" => (0.0, false),
            _ => (30.0, false),
        };
        if place != Some(expected) {
            wrong.push(format!("{context}: History has {row:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn a_series_given_up_in_the_middle_stays_away_when_it_is_corrected_after_a_new_episode_came_out() {
    let mut wrong = Vec::new();
    for (series, scoped) in STORES {
        for (action, batch) in CORRECTIONS {
            let show = show(season(2)).await;
            let app = &show.app;
            let context = format!("{series} scoped={scoped}, {action}, batch={batch}");
            let second = held(episode(app, 1, series, 1, 2).await, scoped);
            play(app, &second, 50_000, false).await;
            releases::wait(app, 1).await;
            remove(app, series, &context).await;
            pass(app, 4 * DAY);
            show.episodes.lock().unwrap().push((1, 3, now() - 3 * DAY));
            load_home(app).await;
            assert_eq!(offered(app).await, Default::default(), "{context}");
            correct(app, &second, action, batch).await;
            for (step, elapsed) in [("at once", 0), ("a day later", DAY)] {
                pass(app, elapsed);
                load_home(app).await;
                if !offered(app).await.is_empty() {
                    wrong.push(format!("{context}: back {step}"));
                }
            }
            if action != "watched" {
                continue;
            }
            pass(app, DAY);
            show.episodes.lock().unwrap().push((1, 4, now() - 60 * MINUTE));
            load_home(app).await;
            if offered(app).await != [series.to_owned()].into() {
                wrong.push(format!("{context}: stays away from the episode after it"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn a_corrected_series_still_returns_for_an_episode_released_after_the_removal() {
    for (series, scoped) in STORES {
        for batch in [false, true] {
            let show = show(season(2)).await;
            let app = &show.app;
            let context = format!("{series} scoped={scoped}, batch={batch}");
            removed_after_the_first_chapter(&show, series, scoped).await;
            pass(app, DAY);
            let second = held(episode(app, 1, series, 1, 2).await, scoped);
            correct(app, &second, "watched", batch).await;
            load_home(app).await;
            assert_eq!(offered(app).await, Default::default(), "{context}");
            pass(app, DAY);
            show.episodes.lock().unwrap().push((1, 3, now() - 60 * MINUTE));
            load_home(app).await;
            assert_eq!(offered(app).await, [series.to_owned()].into(), "{context}");
        }
    }
}

#[tokio::test]
async fn a_series_that_has_returned_stays_when_it_is_corrected() {
    for (series, scoped) in STORES {
        for settled in [false, true] {
            for batch in [false, true] {
                let start = now();
                let show = show(vec![(1, 1, start - 30 * DAY), (1, 2, start - 2 * DAY)]).await;
                let app = &show.app;
                let context = format!("{series} scoped={scoped}, settled={settled}, batch={batch}");
                removed_after_the_first_chapter(&show, series, scoped).await;
                pass(app, 4 * DAY);
                if settled {
                    load_home(app).await;
                }
                assert_eq!(removals(app) == 0, settled, "{context}");
                assert_eq!(offered(app).await, [series.to_owned()].into(), "{context}");
                let second = held(episode(app, 1, series, 1, 2).await, scoped);
                for action in ["watched", "unwatched", "watched"] {
                    correct(app, &second, action, batch).await;
                    assert_eq!(offered(app).await, [series.to_owned()].into(), "{context}, {action}");
                    load_home(app).await;
                    assert_eq!(offered(app).await, [series.to_owned()].into(), "{context}, {action}, after a start");
                }
            }
        }
    }
}
