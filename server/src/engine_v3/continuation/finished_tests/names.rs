use super::*;

const SHOW: &str = "Fixture Show 1";
const KINDS: [(&str, bool); 4] = [("private-show", true), ("tmdb:100", true), ("tt100", true), ("tt100", false)];

#[derive(Clone, Debug, PartialEq)]
struct Named {
    id: String,
    title: String,
    subtitle: Option<String>,
    progress: Option<f64>,
    badges: Vec<Value>,
}

fn named(card: &Value) -> Named {
    Named {
        id: card["identity"]["id"].as_str().unwrap().into(),
        title: card["title"].as_str().unwrap().into(),
        subtitle: card["subtitle"].as_str().map(str::to_owned),
        progress: card["progress"].as_f64(),
        badges: card["badges"].as_array().cloned().unwrap_or_default(),
    }
}

/// The quick answer comes first: a full Home load fills the memory it must do without.
async fn everywhere(app: &App, context: &str) -> Named {
    let profile = viewer(app);
    let mut known = call(app, "GET", &format!("/api/profiles/{profile}/revisions"), Value::Null).await;
    known["library"] = json!("stale");
    let delta = call(app, "GET", &sync_path(profile, &known), Value::Null).await;
    let first = named(&delta["continue_cards"][0]);
    assert_eq!(named(&entries(app).await[0]["card"]), first, "{context}, continue");
    for surface in surfaces(app).await {
        assert_eq!(named(&surface.card), first, "{context}, {}", surface.name);
    }
    first
}

fn restart(app: &App) {
    app.verified_cards.lock().unwrap().clear();
    app.addons.forget_responses();
}

/// The app sends the show's name twice once it has the show's page.
async fn save(app: &App, series: &str, scoped: bool, number: u32, ended: bool) {
    let mut card = episode(app, 1, series, 1, number).await;
    card["title"] = json!(SHOW);
    if !scoped {
        card = legacy(&card);
    }
    play(app, &card, if ended { 100_000 } else { 40_000 }, ended).await;
}

async fn same_after_a_restart(app: &App, scoped: bool, context: &str) -> Named {
    if !scoped {
        releases::wait(app, 1).await;
    }
    let played = everywhere(app, &format!("{context}, straight after playback")).await;
    releases::wait(app, 1).await;
    assert_eq!(everywhere(app, &format!("{context}, settled")).await, played, "{context}");
    restart(app);
    assert_eq!(everywhere(app, &format!("{context}, after a restart")).await, played, "{context}");
    releases::wait(app, 1).await;
    played
}

#[tokio::test]
async fn a_half_watched_series_has_one_card_before_and_after_a_restart() {
    for (series, scoped) in KINDS {
        let show = show(season(3)).await;
        let app = &show.app;
        save(app, series, scoped, 2, false).await;
        let context = format!("{series}, scoped={scoped}");
        let card = same_after_a_restart(app, scoped, &context).await;
        assert_eq!((card.title.as_str(), card.subtitle.as_deref()), (SHOW, Some("S1 E2 · Chapter 2")), "{context}");
        assert_eq!(card.progress, Some(0.4), "{context}");
    }
}

#[tokio::test]
async fn a_finished_series_has_one_card_before_and_after_a_restart() {
    for (series, scoped) in KINDS {
        let show = show(season(3)).await;
        let app = &show.app;
        save(app, series, scoped, 3, false).await;
        releases::wait(app, 1).await;
        save(app, series, scoped, 3, true).await;
        let context = format!("{series}, scoped={scoped}");
        let card = same_after_a_restart(app, scoped, &context).await;
        assert_eq!((card.title.as_str(), card.subtitle), (SHOW, None), "{context}");
        assert_eq!(card.id, format!("{series}:1:3"), "{context}");
        assert_eq!(card.badges, [json!("Watched")], "{context}");
    }
}

#[tokio::test]
async fn the_next_episode_has_one_card_before_and_after_a_restart() {
    for (series, scoped) in KINDS {
        let show = show(season(3)).await;
        let app = &show.app;
        save(app, series, scoped, 1, false).await;
        releases::wait(app, 1).await;
        save(app, series, scoped, 1, true).await;
        let context = format!("{series}, scoped={scoped}");
        let card = same_after_a_restart(app, scoped, &context).await;
        assert_eq!((card.title.as_str(), card.subtitle.as_deref()), (SHOW, Some("S1 E2 · Chapter 2")), "{context}");
        assert_eq!(card.id, format!("{series}:1:2"), "{context}");
    }
}

#[tokio::test]
async fn a_place_saved_under_its_episode_name_heals_and_stays_healed() {
    for number in [2, 3] {
        let show = show(season(3)).await;
        let app = &show.app;
        save(app, "private-show", true, number, number == 3).await;
        releases::wait(app, 1).await;
        {
            let db = app.db.lock().unwrap();
            db.execute("UPDATE engine_scoped_records SET value=json_set(value,'$.title',json_extract(value,'$.presentation.title')) WHERE record_kind='playback'", []).unwrap();
            db.execute("UPDATE continuation_releases SET document=json_remove(document,'$.title')", []).unwrap();
        }
        pass(app, 60 * MINUTE);
        restart(app);
        call(app, "GET", "/api/profiles/1/home", Value::Null).await;
        releases::wait(app, 1).await;
        pass(app, 3 * DAY);
        restart(app);
        let card = everywhere(app, &format!("episode {number}")).await;
        assert_eq!(card.title, SHOW, "episode {number}");
        assert_eq!(card.subtitle.as_deref(), (number == 2).then_some("S1 E2 · Chapter 2"), "episode {number}");
    }
}
