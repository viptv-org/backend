use super::corrected_removals::{correct, offered, remove, title_of, CORRECTIONS};
use super::*;

const SERIES: &str = "opaque";

async fn part(app: &App, number: u32) -> Value {
    episode(app, 1, SERIES, 1, number).await
}

async fn entries_of(app: &App, title: &str) -> Vec<Value> {
    all(app, "continue").await.into_iter().filter(|entry| title_of(&entry["card"]) == title).collect()
}

async fn rows_of(app: &App, card: &Value) -> Vec<Value> {
    let id = &card["identity"]["id"];
    all(app, "history").await.into_iter().filter(|row| row["card"]["identity"]["id"] == *id).collect()
}

fn place(row: &Value) -> (f64, bool) {
    (row["position"].as_f64().unwrap(), row["watched"].as_bool().unwrap())
}

struct Case {
    context: String,
    title: String,
    played: Value,
    before: (f64, bool),
    corrected: Value,
    after: (f64, bool),
    entries: usize,
}

#[tokio::test]
async fn a_corrected_private_title_keeps_one_entry_and_one_row_in_history() {
    let show = show(season(3)).await;
    let app = &show.app;
    let mut cases = Vec::new();
    for (state, played, corrected, finished) in [
        ("a half-watched film", 0, 0, false),
        ("a finished film", 0, 0, true),
        ("a half-watched episode", 1, 1, false),
        ("a finished episode", 1, 1, true),
        ("the episode after a finished one", 1, 2, true),
        ("the episode before a half-watched one", 2, 1, false),
    ] {
        for (action, batch) in CORRECTIONS {
            let film_only = played == 0;
            if batch && film_only {
                continue;
            }
            let title = format!("private-{}", cases.len());
            let (played, corrected) = if film_only {
                let card = film(app, &title).await;
                (card.clone(), card)
            } else {
                (episode(app, 1, &title, 1, played).await, episode(app, 1, &title, 1, corrected).await)
            };
            if finished { finish(app, &played).await } else { play(app, &played, 50_000, false).await }
            cases.push((
                Case {
                    context: format!("{state}, {action}, batch={batch}"),
                    title,
                    played,
                    before: if finished { (100.0, true) } else { (50.0, false) },
                    corrected,
                    after: match action {
                        "watched" => (100.0, true),
                        "unwatched" => (0.0, false),
                        _ => (30.0, false),
                    },
                    entries: usize::from(!film_only || action == "position"),
                },
                action,
                batch,
            ));
        }
    }
    releases::wait(app, 1).await;
    pass(app, DAY);
    for (case, action, batch) in &cases {
        correct(app, &case.corrected, action, *batch).await;
    }
    let mut wrong = Vec::new();
    for step in ["at once", "a day later"] {
        for (case, ..) in &cases {
            let context = format!("{}, {step}", case.context);
            let entries = entries_of(app, &case.title).await;
            if entries.len() != case.entries || entries.iter().any(|entry| entry["card"]["metadata_origin"] != case.played["metadata_origin"]) {
                wrong.push(format!("{context}: Continue Watching has {entries:?}"));
            }
            let mut expected = vec![(&case.corrected, case.after)];
            if case.played != case.corrected {
                expected.push((&case.played, case.before));
            }
            for (card, state) in expected {
                let rows = rows_of(app, card).await;
                if rows.len() != 1 || place(&rows[0]) != state || rows[0]["card"]["metadata_origin"] != card["metadata_origin"] {
                    wrong.push(format!("{context}: History has {rows:?}"));
                }
            }
        }
        pass(app, DAY);
        load_home(app).await;
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    for (case, ..) in cases.iter().filter(|(case, ..)| case.entries == 1) {
        remove(app, &case.title, &case.context).await;
    }
    assert_eq!(offered(app).await, Default::default());
    load_home(app).await;
    assert_eq!(offered(app).await, Default::default());
}

#[tokio::test]
async fn an_episode_marked_before_a_private_series_is_played_belongs_to_it() {
    for batch in [false, true] {
        let show = show(season(3)).await;
        let app = &show.app;
        let context = format!("batch={batch}");
        let (first, second) = (part(app, 1).await, part(app, 2).await);
        correct(app, &first, "watched", batch).await;
        assert_eq!(entries_of(app, SERIES).await.len(), 1, "{context}");
        pass(app, DAY);
        play(app, &second, 50_000, false).await;
        for (card, state) in [(&first, (100.0, true)), (&second, (50.0, false))] {
            let rows = rows_of(app, card).await;
            assert_eq!(rows.iter().map(place).collect::<Vec<_>>(), [state], "{context}: {rows:?}");
            assert_eq!(rows[0]["card"]["metadata_origin"], card["metadata_origin"], "{context}: {rows:?}");
        }
        let entries = entries_of(app, SERIES).await;
        assert_eq!(entries.len(), 1, "{context}: {entries:?}");
        assert_eq!(entries[0]["card"]["identity"]["id"], second["identity"]["id"], "{context}: {entries:?}");
        assert_eq!(entries[0]["status"], "Resume", "{context}: {entries:?}");
    }
}

#[tokio::test]
async fn a_private_series_goes_on_after_the_episode_marked_watched() {
    for batch in [false, true] {
        let show = show(season(3)).await;
        let app = &show.app;
        let context = format!("batch={batch}");
        finish(app, &part(app, 1).await).await;
        releases::wait(app, 1).await;
        assert_continues_with(app, "opaque:1:2", &context).await;
        correct(app, &part(app, 2).await, "watched", batch).await;
        assert_continues_with(app, "opaque:1:3", &format!("{context}, at once")).await;
        pass(app, DAY);
        load_home(app).await;
        assert_continues_with(app, "opaque:1:3", &format!("{context}, a day later")).await;
    }
}

#[tokio::test]
async fn an_unplayed_private_episode_starts_where_it_was_set_and_stays_watched_when_it_is_only_opened() {
    let show = show(season(3)).await;
    let app = &show.app;
    let (first, second) = (part(app, 1).await, part(app, 2).await);
    finish(app, &first).await;
    pass(app, DAY);
    correct(app, &second, "position", false).await;
    let found = call(app, "POST", "/api/resume", json!({"card":second})).await;
    assert_eq!((&found["position_seconds"], &found["reason"]), (&json!(30.0), &json!("found")), "{found}");
    correct(app, &second, "watched", false).await;
    let found = call(app, "POST", "/api/resume", json!({"card":second})).await;
    assert_eq!((&found["position_seconds"], &found["reason"]), (&json!(0.0), &json!("not_resumable")), "{found}");
    pass(app, DAY);
    play(app, &second, 1_000, false).await;
    let rows = rows_of(app, &second).await;
    assert_eq!(rows.iter().map(place).collect::<Vec<_>>(), [(100.0, true)], "{rows:?}");
    for card in [&first, &second] {
        play(app, card, 50_000, false).await;
        let rows = rows_of(app, card).await;
        assert_eq!(rows.iter().map(place).collect::<Vec<_>>(), [(50.0, true)], "{rows:?}");
    }
}

#[tokio::test]
async fn titles_of_two_add_ons_with_one_id_stay_apart_when_it_is_corrected() {
    let show = show(season(3)).await;
    let app = &show.app;
    let ours = part(app, 1).await;
    let theirs = episode(app, 2, SERIES, 1, 1).await;
    let unknown = legacy(&ours);
    for card in [&ours, &theirs, &unknown] {
        play(app, card, 50_000, false).await;
    }
    assert_eq!(entries_of(app, SERIES).await.len(), 3);
    correct(app, &part(app, 2).await, "watched", false).await;
    let origins = |items: &[Value]| {
        let mut origins = items.iter().map(|item| item["card"]["metadata_origin"]["connection_id"].to_string()).collect::<Vec<_>>();
        origins.sort();
        origins
    };
    let every = origins(&[json!({"card":ours}), json!({"card":theirs}), json!({"card":unknown})]);
    let known = origins(&[json!({"card":ours}), json!({"card":theirs})]);
    let entries = entries_of(app, SERIES).await;
    assert_eq!(origins(&entries), every, "{entries:?}");
    let rows = rows_of(app, &ours).await;
    assert_eq!(origins(&rows), every, "{rows:?}");
    let rows = rows_of(app, &part(app, 2).await).await;
    assert_eq!(origins(&rows), known, "{rows:?}");
}
