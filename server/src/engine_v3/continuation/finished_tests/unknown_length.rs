use super::*;

const LENGTH: u64 = 2_400_000;

async fn lookup(app: &App, card: &Value) -> Value {
    let shown = match card["identity"]["episode"]["episode"].as_u64() {
        Some(number) => chapter(app, true, 1, number as u32).await,
        None => film(app, card["identity"]["id"].as_str().unwrap()).await,
    };
    call(app, "POST", "/api/resume", json!({"card":shown})).await
}

async fn place(app: &App, card: &Value) -> (f64, String) {
    let found = lookup(app, card).await;
    (found["position_seconds"].as_f64().unwrap(), found["reason"].as_str().unwrap().to_owned())
}

async fn assert_place(app: &App, card: &Value, seconds: f64, context: &str) {
    assert_eq!(place(app, card).await, (seconds, "found".to_owned()), "{context}");
}

async fn assert_no_place(app: &App, card: &Value, context: &str) {
    assert_eq!(place(app, card).await, (0.0, "not_resumable".to_owned()), "{context}");
}

async fn watch(app: &App, card: &Value) -> Value {
    let history = all(app, "history").await;
    history
        .iter()
        .find(|item| item["card"]["identity"]["id"] == card["identity"]["id"])
        .unwrap_or_else(|| panic!("{card}: {history:?}"))
        .clone()
}

async fn mark_watched(app: &App, card: &Value) {
    let identity = &card["identity"];
    let mut item = json!({"id":identity["id"],"type":identity["kind"],"name":"Fixture Show","action":"watched"});
    if !card["parent_identity"].is_null() {
        item["series_id"] = card["parent_identity"]["id"].clone();
        item["season"] = identity["episode"]["season"].clone();
        item["episode"] = identity["episode"]["episode"].clone();
    }
    call(app, "PUT", "/api/profiles/1/progress/correct", item).await;
}

fn film_or_episode() -> [(&'static str, u32); 2] {
    [("an episode", 1), ("a film", 0)]
}

async fn title(app: &App, scoped: bool, number: u32) -> Value {
    if number == 0 { held(film(app, "tt200").await, scoped) } else { chapter(app, scoped, 1, number).await }
}

async fn assert_over(app: &App, card: &Value, context: &str) {
    releases::wait(app, 1).await;
    if card["identity"]["kind"] == "movie" {
        let entries = entries(app).await;
        assert!(entries.is_empty(), "{context}: {entries:?}");
    } else {
        assert_continues_with(app, "tt100:1:2", context).await;
        let shown = episode(app, 1, "tt100", 1, 1).await;
        assert_eq!(shown["progress"], Value::Null, "{context}: {shown}");
        assert!(shown["badges"].as_array().unwrap().contains(&json!("Watched")), "{context}: {shown}");
    }
    let watch = watch(app, card).await;
    assert_eq!((&watch["watched"], &watch["resume_active"]), (&json!(true), &json!(false)), "{context}: {watch}");
    assert_no_place(app, card, context).await;
}

#[tokio::test]
async fn a_place_saved_without_a_length_comes_back_on_every_page() {
    for scoped in [true, false] {
        for (name, number) in film_or_episode() {
            let show = show(season(3)).await;
            let app = &show.app;
            let context = format!("scoped={scoped}, {name}");
            let card = title(app, scoped, number).await;
            let id = card["identity"]["id"].as_str().unwrap();
            play_for(app, &card, 300_000, 0, false, 0).await;
            for elapsed in [0, 3 * DAY] {
                pass(app, elapsed);
                assert_resumes(app, id, 300_000, &context).await;
                assert_place(app, &card, 300.0, &context).await;
            }
            releases::wait(app, 1).await;
            let entry = entries(app).await.remove(0);
            assert_eq!(entry["card"]["progress"], Value::Null, "{context}: {entry}");
            assert_eq!(entry["card"]["subtitle"], if number == 0 { Value::Null } else { json!("S1 E1 · Chapter 1") }, "{context}: {entry}");
            for surface in surfaces(app).await {
                assert_eq!(surface.card["progress"], Value::Null, "{context}, {}: {}", surface.name, surface.card);
                assert!(!surface.card.to_string().contains(" left"), "{context}, {}: {}", surface.name, surface.card);
            }
            if number != 0 {
                let shown = episode(app, 1, "tt100", 1, number).await;
                assert_eq!(shown["progress"], Value::Null, "{context}: {shown}");
                assert!(!shown["badges"].as_array().unwrap().contains(&json!("Watched")), "{context}: {shown}");
            }
            let watch = watch(app, &card).await;
            assert_eq!((&watch["watched"], &watch["resume_active"]), (&json!(false), &json!(true)), "{context}: {watch}");
        }
    }
}

#[tokio::test]
async fn a_save_without_a_length_keeps_the_length_known_to_either_store() {
    for (first, second) in [(true, true), (false, false), (true, false), (false, true)] {
        for (name, number) in film_or_episode() {
            let show = show(season(3)).await;
            let app = &show.app;
            let context = format!("length scoped={first}, place scoped={second}, {name}");
            play_for(app, &title(app, first, number).await, 600_000, LENGTH, false, 0).await;
            let card = title(app, second, number).await;
            let id = card["identity"]["id"].as_str().unwrap();
            pass(app, 6 * MINUTE);
            play_for(app, &card, 1_200_000, 0, false, 0).await;
            assert_resumes(app, id, 1_200_000, &context).await;
            let entry = entries(app).await.remove(0);
            assert_eq!(entry["record"]["duration_millis"], LENGTH, "{context}: {entry}");
            assert_eq!(entry["card"]["progress"], 0.5, "{context}: {entry}");
            if number != 0 {
                assert_eq!(episode(app, 1, "tt100", 1, number).await["progress"], 0.5, "{context}");
            }
            pass(app, 6 * MINUTE);
            play_for(app, &card, 2_300_000, 0, false, 0).await;
            assert_resumes(app, id, 2_300_000, &format!("{context}, past the known length's credits")).await;
            if first == second {
                assert_place(app, &card, 2_300.0, &context).await;
            }
        }
    }
}

#[tokio::test]
async fn a_finished_title_played_again_without_a_length_is_a_rewatch_only_in_its_middle() {
    for scoped in [true, false] {
        for (name, number) in film_or_episode() {
            let show = show(season(3)).await;
            let app = &show.app;
            let card = title(app, scoped, number).await;
            let id = card["identity"]["id"].as_str().unwrap();
            play_for(app, &card, LENGTH, LENGTH, true, 0).await;
            releases::wait(app, 1).await;
            pass(app, 6 * MINUTE);
            for position in [1, 119_999, 2_160_000, LENGTH + 60_000] {
                play_for(app, &card, position, 0, false, 0).await;
                assert_over(app, &card, &format!("scoped={scoped}, {name}, {position}")).await;
            }
            play_for(app, &card, 1_200_000, 0, false, 0).await;
            let context = format!("scoped={scoped}, {name}, a rewatch");
            assert_resumes(app, id, 1_200_000, &context).await;
            assert_place(app, &card, 1_200.0, &context).await;
            assert_eq!(entries(app).await[0]["card"]["progress"], 0.5, "{context}");
        }
    }
}

#[tokio::test]
async fn a_late_save_without_a_length_never_brings_a_finished_title_back() {
    let start = now();
    for (finish_scoped, late_scoped) in [(true, true), (true, false), (false, true), (false, false)] {
        for (name, number) in film_or_episode() {
            let show = show(season(3)).await;
            let app = &show.app;
            let finished = title(app, finish_scoped, number).await;
            let late = title(app, late_scoped, number).await;
            play_for(app, &finished, LENGTH, LENGTH, true, start - 60 * MINUTE).await;
            for (position, minutes_ago) in [(300_000, 90), (1_200_000, 61), (2_300_000, 90), (2_300_000, 30), (10_000, 30)] {
                play_for(app, &late, position, 0, false, start - minutes_ago * MINUTE).await;
                let context = format!("finish scoped={finish_scoped}, late save scoped={late_scoped}, {name}, {position} from {minutes_ago} minutes ago");
                assert_over(app, &finished, &context).await;
            }
        }
    }
}

#[tokio::test]
async fn a_title_marked_watched_part_way_through_without_a_length_is_not_half_watched() {
    for scoped in [true, false] {
        for (name, number) in film_or_episode() {
            let show = show(season(3)).await;
            let app = &show.app;
            let context = format!("scoped={scoped}, {name}");
            let card = title(app, scoped, number).await;
            let id = card["identity"]["id"].as_str().unwrap();
            play_for(app, &card, 300_000, 0, false, 0).await;
            assert_resumes(app, id, 300_000, &context).await;
            mark_watched(app, &card).await;
            assert_over(app, &card, &context).await;
            pass(app, 6 * MINUTE);
            play_for(app, &card, 179_999, 0, false, 0).await;
            assert_over(app, &card, &format!("{context}, opened again")).await;
            play_for(app, &card, 180_000, 0, false, 0).await;
            assert_resumes(app, id, 180_000, &format!("{context}, a rewatch")).await;
            mark_watched(app, &card).await;
            assert_over(app, &card, &format!("{context}, marked again")).await;
        }
    }
}

#[tokio::test]
async fn a_title_that_ends_without_a_length_is_finished_and_starts_again_from_where_it_ended() {
    for scoped in [true, false] {
        for (name, number) in film_or_episode() {
            for known in [0, LENGTH] {
                let show = show(season(3)).await;
                let app = &show.app;
                let context = format!("scoped={scoped}, {name}, known length {known}");
                let card = title(app, scoped, number).await;
                let id = card["identity"]["id"].as_str().unwrap();
                play_for(app, &card, 300_000, known, false, 0).await;
                pass(app, 6 * MINUTE);
                play_for(app, &card, LENGTH, 0, true, 0).await;
                assert_over(app, &card, &context).await;
                pass(app, 6 * MINUTE);
                assert_over(app, &card, &format!("{context}, later")).await;
                play_for(app, &card, 119_999, 0, false, 0).await;
                assert_over(app, &card, &format!("{context}, opened again")).await;
                play_for(app, &card, 120_000, 0, false, 0).await;
                assert_resumes(app, id, 120_000, &format!("{context}, a rewatch")).await;
                assert_place(app, &card, 120.0, &context).await;
            }
        }
    }
}

#[tokio::test]
async fn a_title_that_ends_with_a_length_is_finished_wherever_it_stopped() {
    for scoped in [true, false] {
        for (name, number) in film_or_episode() {
            for position in [LENGTH / 100, LENGTH * 88 / 100] {
                for watched in [false, true] {
                    let show = show(season(3)).await;
                    let app = &show.app;
                    let context = format!("scoped={scoped}, {name}, ended at {position}, watched before {watched}");
                    let card = title(app, scoped, number).await;
                    if watched {
                        play_for(app, &card, LENGTH, LENGTH, true, 0).await;
                        assert_over(app, &card, &format!("{context}, the first time")).await;
                        pass(app, 6 * MINUTE);
                    }
                    play_for(app, &card, position, LENGTH, true, 0).await;
                    assert_over(app, &card, &context).await;
                    pass(app, 6 * MINUTE);
                    assert_over(app, &card, &format!("{context}, later")).await;
                    assert_eq!(crate::engine_v3::rewatch::known_length(position, LENGTH, 0, true), (LENGTH, LENGTH), "{context}");
                }
            }
        }
    }
}

#[tokio::test]
async fn a_rewatch_keeps_the_time_of_the_first_finish() {
    let show = show(season(3)).await;
    let app = &show.app;
    let card = film(app, "tt200").await;
    play_for(app, &card, 1_200_000, 0, true, 0).await;
    let first = i64::try_from(now() - DAY).unwrap();
    app.db
        .lock()
        .unwrap()
        .execute("UPDATE engine_scoped_records SET value=json_set(value,'$.completed_at_millis',?1)", [first])
        .unwrap();
    play_for(app, &card, 600_000, 0, false, 0).await;
    assert_resumes(app, "tt200", 600_000, "a rewatch").await;
    let kept: i64 = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT json_extract(value,'$.completed_at_millis') FROM engine_scoped_records", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kept, first);
}

#[tokio::test]
async fn a_stored_finish_without_a_length_stays_finished_and_a_stored_place_becomes_resumable() {
    for finished in [true, false] {
        let show = show(season(3)).await;
        let app = &show.app;
        let card = film(app, "tt200").await;
        play_for(app, &card, 1_200_000, LENGTH, false, 0).await;
        app.db
            .lock()
            .unwrap()
            .execute(
                "UPDATE engine_scoped_records SET value=json_set(value,'$.duration_millis',0,'$.completed_at_millis',updated_at_millis-?1,'$._current_completed',json(?2))",
                params![DAY as i64, json!(finished).to_string()],
            )
            .unwrap();
        if finished {
            assert_no_place(app, &card, "finished again").await;
            let entries = entries(app).await;
            assert!(entries.is_empty(), "{entries:?}");
        } else {
            assert_resumes(app, "tt200", 1_200_000, "a rewatch").await;
            assert_place(app, &card, 1_200.0, "a rewatch").await;
        }
    }
}

#[tokio::test]
async fn the_resume_lookup_says_when_the_title_was_last_played_or_marked() {
    let start = now();
    for scoped in [true, false] {
        for (name, number) in film_or_episode() {
            let show = show(season(3)).await;
            let app = &show.app;
            let context = format!("scoped={scoped}, {name}");
            let card = title(app, scoped, number).await;
            assert_eq!(lookup(app, &card).await["saved_at_millis"], Value::Null, "{context}");
            for (position, length, ended, reason, minutes_ago) in [(300_000, 0, false, "found", 60), (LENGTH, LENGTH, true, "not_resumable", 30)] {
                let at = start - minutes_ago * MINUTE;
                play_for(app, &card, position, length, ended, at).await;
                let found = lookup(app, &card).await;
                assert_eq!(found["reason"], reason, "{context}: {found}");
                assert_eq!(found["saved_at_millis"].as_u64().unwrap() / 1000, at / 1000, "{context}: {found}");
            }
            mark_watched(app, &card).await;
            let found = lookup(app, &card).await;
            assert_eq!(found["reason"], "not_resumable", "{context}: {found}");
            assert!(found["saved_at_millis"].as_u64().unwrap() / 1000 >= start / 1000, "{context}: {found}");
        }
    }
}

#[tokio::test]
async fn an_unwatched_episode_starts_at_the_beginning_whether_its_length_is_known_or_not() {
    for length in [0, LENGTH] {
        for scoped in [true, false] {
            for (before, position, ended) in [("unplayed", 0, false), ("half-watched", 300_000, false), ("finished", 1_200_000, true)] {
                for batch in [false, true] {
                    let show = show(season(3)).await;
                    let app = &show.app;
                    let context = format!("length {length}, scoped={scoped}, {before}, batch={batch}");
                    let card = chapter(app, scoped, 1, 1).await;
                    if position > 0 {
                        play_for(app, &card, position, length, ended, 0).await;
                    }
                    let number = json!({"id":"tt100:1:1","season":1,"episode":1,"duration":length / 1000});
                    let mut item = json!({"id":"tt100","type":"series","series_id":"tt100","name":"Fixture Show","action":"unwatched"});
                    if batch {
                        item["episodes"] = json!([number]);
                    } else {
                        item.as_object_mut().unwrap().extend(number.as_object().unwrap().clone());
                    }
                    call(app, "PUT", "/api/profiles/1/progress/correct", item).await;
                    for elapsed in [0, DAY] {
                        pass(app, elapsed);
                        let entries = entries(app).await;
                        assert_eq!(entries.len(), 1, "{context}: {entries:?}");
                        let entry = &entries[0];
                        assert_eq!((&entry["card"]["identity"]["id"], &entry["status"]), (&json!("tt100:1:1"), &json!("Resume")), "{context}: {entry}");
                        assert_eq!(entry["card"]["progress"], 0.0, "{context}: {entry}");
                        for surface in surfaces(app).await {
                            let start = if matches!(surface.name, "bootstrap" | "home") { json!(0.0) } else { Value::Null };
                            assert_eq!(surface.card["progress"], start, "{context}, {}: {}", surface.name, surface.card);
                        }
                    }
                }
            }
        }
    }
}
