use super::corrected_removals::{correct, offered, remove, title_of, CORRECTIONS};
use super::*;

const HOUR: u64 = 60 * MINUTE;
const LENGTH: u64 = 40 * MINUTE;
const PLACE: u64 = 10 * MINUTE;

async fn at(app: &App, card: &Value, position: u64) {
    play_for(app, card, position, LENGTH, false, 0).await;
}

async fn watched(app: &App, card: &Value) {
    play_for(app, card, LENGTH, LENGTH, true, 0).await;
}

async fn half_watched(app: &App, title: &str, scoped: bool, film_only: bool) -> Value {
    let card = if film_only { film(app, title).await } else { episode(app, 1, title, 1, 2).await };
    let card = held(card, scoped);
    at(app, &card, PLACE).await;
    releases::wait(app, 1).await;
    card
}

const TITLES: [(&str, bool, bool); 5] =
    [("tt100", false, false), ("tt100", true, false), ("opaque", true, false), ("tt200", false, true), ("tt200", true, true)];

#[tokio::test]
async fn a_removed_title_returns_when_it_is_played_again() {
    let show = show(season(3)).await;
    let app = &show.app;
    let mut cases = Vec::new();
    for (private, scoped) in [(false, false), (false, true), (true, true)] {
        for (left, number, finished) in
            [("a half-watched film", 0, false), ("a half-watched episode", 1, false), ("a finished episode", 1, true), ("a finale", 3, true)]
        {
            for replay in ["further on", "from the start", "to the end", "another episode"] {
                if number == 0 && matches!(replay, "to the end" | "another episode") {
                    continue;
                }
                let title = if private { format!("private-{}", cases.len()) } else { format!("tt9{:03}", cases.len()) };
                let card = if number == 0 { film(app, &title).await } else { episode(app, 1, &title, 1, number).await };
                let card = held(card, scoped);
                if finished { watched(app, &card).await } else { at(app, &card, PLACE).await }
                let replayed = if replay == "another episode" { held(episode(app, 1, &title, 1, 2).await, scoped) } else { card };
                cases.push((format!("private={private} scoped={scoped}, {left}, {replay}"), title, replayed, replay));
            }
        }
    }
    releases::wait(app, 1).await;
    pass(app, 3 * DAY);
    for (context, title, ..) in &cases {
        remove(app, title, context).await;
    }
    pass(app, DAY);
    load_home(app).await;
    assert_eq!(offered(app).await, Default::default());
    for (_, _, card, replay) in &cases {
        match *replay {
            "to the end" => watched(app, card).await,
            "from the start" => at(app, card, 3 * MINUTE).await,
            _ => at(app, card, PLACE + 5 * MINUTE).await,
        }
    }
    let mut wrong = Vec::new();
    let mut check = |step: &str, offered: std::collections::BTreeSet<String>| {
        wrong.extend(cases.iter().filter(|(_, title, ..)| !offered.contains(title)).map(|(context, ..)| format!("{context}: away {step}")));
    };
    check("at once", offered(app).await);
    releases::wait(app, 1).await;
    pass(app, DAY);
    load_home(app).await;
    check("a day later", offered(app).await);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert_eq!(removals(app), 0);

    for (context, title, ..) in &cases {
        remove(app, title, context).await;
    }
    pass(app, DAY);
    load_home(app).await;
    assert_eq!(offered(app).await, Default::default());
}

#[tokio::test]
async fn a_removed_title_that_was_corrected_returns_when_it_is_played_again() {
    let show = show(season(3)).await;
    let app = &show.app;
    let mut cases = Vec::new();
    for (private, scoped) in [(false, false), (false, true), (true, true)] {
        for (action, batch) in CORRECTIONS {
            let title = if private { format!("private-{}", cases.len()) } else { format!("tt9{:03}", cases.len()) };
            let card = held(episode(app, 1, &title, 1, 2).await, scoped);
            at(app, &card, PLACE).await;
            cases.push((format!("private={private} scoped={scoped}, {action}, batch={batch}"), title, card, action, batch));
        }
    }
    releases::wait(app, 1).await;
    pass(app, DAY);
    for (context, title, ..) in &cases {
        remove(app, title, context).await;
    }
    pass(app, HOUR);
    for (_, _, card, action, batch) in &cases {
        correct(app, card, action, *batch).await;
    }
    pass(app, HOUR);
    assert_eq!(offered(app).await, Default::default());
    for (_, _, card, ..) in &cases {
        at(app, card, PLACE + 5 * MINUTE).await;
    }
    for step in ["at once", "after a start"] {
        let offered = offered(app).await;
        let away = cases.iter().filter(|(_, title, ..)| !offered.contains(title)).map(|(context, ..)| context).collect::<Vec<_>>();
        assert!(away.is_empty(), "{step}: {away:#?}");
        load_home(app).await;
    }
}

#[tokio::test]
async fn a_title_opened_again_right_after_its_removal_returns_once_it_plays() {
    for (title, scoped, film_only) in TITLES {
        let show = show(season(3)).await;
        let app = &show.app;
        let context = format!("{title} scoped={scoped}");
        let card = half_watched(app, title, scoped, film_only).await;
        remove(app, title, &context).await;
        pass(app, 35_000);
        at(app, &card, PLACE + 400).await;
        assert_eq!(offered(app).await, Default::default(), "{context}, at the place it was left");
        pass(app, 15_000);
        at(app, &card, PLACE + 15_000).await;
        assert_eq!(offered(app).await, [title.to_owned()].into(), "{context}");
    }
}

#[tokio::test]
async fn the_playback_running_during_a_removal_does_not_bring_the_title_back() {
    for (title, scoped, film_only) in TITLES {
        let show = show(season(2)).await;
        let app = &show.app;
        let context = format!("{title} scoped={scoped}");
        let card = half_watched(app, title, scoped, film_only).await;
        remove(app, title, &context).await;
        for save in 1..=8 {
            pass(app, 10_000);
            at(app, &card, PLACE + save * MINUTE).await;
            assert_eq!(offered(app).await, Default::default(), "{context}, save {save}");
        }
        pass(app, DAY);
        show.episodes.lock().unwrap().push((1, 3, now() - HOUR));
        load_home(app).await;
        assert_eq!(offered(app).await, Default::default(), "{context}, given up before the new episode");
        at(app, &card, PLACE + 10 * MINUTE).await;
        assert_eq!(offered(app).await, [title.to_owned()].into(), "{context}, played again");
    }
}

#[tokio::test]
async fn a_series_the_running_playback_finishes_stays_removed_until_a_new_episode_is_out() {
    for (title, scoped) in STORES {
        let show = show(season(2)).await;
        let app = &show.app;
        let context = format!("{title} scoped={scoped}");
        let card = half_watched(app, title, scoped, false).await;
        remove(app, title, &context).await;
        pass(app, 10_000);
        watched(app, &card).await;
        load_home(app).await;
        assert_eq!(offered(app).await, Default::default(), "{context}");
        pass(app, DAY);
        show.episodes.lock().unwrap().push((1, 3, now() - HOUR));
        load_home(app).await;
        assert_eq!(offered(app).await, [title.to_owned()].into(), "{context}, a new episode");
    }
}

#[tokio::test]
async fn a_save_from_before_the_removal_does_not_bring_the_title_back() {
    for (title, scoped, film_only) in TITLES {
        for ago in [MINUTE, HOUR] {
            for ended in [false, true] {
                let show = show(season(3)).await;
                let app = &show.app;
                let context = format!("{title} scoped={scoped}, {ago} ms before, ended={ended}");
                let card = half_watched(app, title, scoped, film_only).await;
                pass(app, 3 * HOUR);
                remove(app, title, &context).await;
                let position = if ended { LENGTH } else { PLACE + 5 * MINUTE };
                play_for(app, &card, position, LENGTH, ended, now() - ago).await;
                releases::wait(app, 1).await;
                assert_eq!(offered(app).await, Default::default(), "{context}");
                load_home(app).await;
                assert_eq!(offered(app).await, Default::default(), "{context}, after a start");
            }
        }
    }
}

#[tokio::test]
async fn a_title_removed_while_it_is_paused_stays_removed_until_it_goes_on() {
    for (title, scoped, film_only) in TITLES {
        let show = show(season(3)).await;
        let app = &show.app;
        let context = format!("{title} scoped={scoped}");
        let card = half_watched(app, title, scoped, film_only).await;
        remove(app, title, &context).await;
        for save in 1..=6 {
            pass(app, 20_000);
            at(app, &card, PLACE).await;
            assert_eq!(offered(app).await, Default::default(), "{context}, still paused at save {save}");
        }
        pass(app, 20_000);
        at(app, &card, PLACE + 20_000).await;
        assert_eq!(offered(app).await, [title.to_owned()].into(), "{context}");
    }
}

#[tokio::test]
async fn playing_one_title_again_leaves_the_others_removed() {
    let show = show(season(3)).await;
    let app = &show.app;
    let first = episode(app, 1, "opaque", 1, 2).await;
    let second = episode(app, 2, "opaque", 1, 2).await;
    let other = film(app, "tt200").await;
    for card in [&first, &second, &other] {
        at(app, card, PLACE).await;
    }
    releases::wait(app, 1).await;
    for entry in all(app, "continue").await {
        set_hidden(app, removal(&entry["card"], true)).await;
    }
    assert_eq!(removals(app), 4, "both add-ons' series and the film in both stores");
    pass(app, DAY);
    at(app, &second, PLACE + 5 * MINUTE).await;
    let entries = all(app, "continue").await;
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(title_of(&entries[0]["card"]), "opaque");
    assert_eq!(entries[0]["card"]["metadata_origin"], second["metadata_origin"]);
}
