use super::anime_show_migration::run;
use super::anime_show_tests::stack;
use crate::*;

const SHOW: &str = "tt2560140";

fn insert(app: &App, id: &str, title_id: &str, context: Value, position: f64, updated_at: i64) {
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(1,?1,'series',?2,'/poster.jpg',?3,24.0,?4,?5,?6)",
            params![id, format!("Episode {id}"), position, updated_at, context.to_string(), title_id],
        )
        .unwrap();
}

fn played(app: &App, id: &str, release: &str, season: u64, episode: u64, position: f64, at: i64) {
    insert(
        app,
        id,
        release,
        json!({"series_id":release,"season":season,"episode":episode,"engine_provider_id":"library"}),
        position,
        at,
    );
}

fn imported(app: &App, id: &str, release: &str, season: u64, episode: u64, position: f64, at: i64) {
    insert(
        app,
        id,
        release,
        json!({
            "engine_identity":{"id":id,"kind":"series","ids":[],"episode":{"order":"aired","season":season,"episode":episode},"edition":null},
            "engine_parent_identity":{"id":release,"kind":"series","ids":[],"episode":null,"edition":null},
            "engine_provider_id":"simkl",
            "series_id":release,
            "season":season,
            "episode":episode,
            "watched_override":true,
        }),
        position,
        at,
    );
}

fn saved(app: &App, id: &str, added_at: i64) {
    let (namespace, value) = id.split_once(':').unwrap();
    let card = json!({
        "identity":{"id":id,"kind":"series","ids":[{"namespace":namespace,"value":value}],"episode":null,"edition":null},
        "provider_id":"library",
        "title":format!("Title {id}"),
        "poster":"/poster.jpg",
        "badges":[],
    });
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO favorites(profile_id,id,type,name,poster,context,added_at_millis) VALUES(1,?1,'series',?2,'/poster.jpg',?3,?4)",
            params![id, format!("Title {id}"), card.to_string(), added_at],
        )
        .unwrap();
}

fn episodes(app: &App) -> Vec<(String, String)> {
    let db = app.db.lock().unwrap();
    let mut query = db
        .prepare("SELECT id,title_id FROM progress WHERE profile_id=1 ORDER BY id")
        .unwrap();
    let rows = query
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    rows
}

fn saved_titles(app: &App) -> Vec<String> {
    let db = app.db.lock().unwrap();
    let mut query = db
        .prepare("SELECT id FROM favorites WHERE profile_id=1 ORDER BY id")
        .unwrap();
    let rows = query
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    rows
}

fn context_of(app: &App, id: &str) -> Value {
    let raw: String = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT context FROM progress WHERE profile_id=1 AND id=?1",
            params![id],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&raw).unwrap()
}

fn snapshot(app: &App) -> Vec<(String, String, String, f64, i64)> {
    let db = app.db.lock().unwrap();
    let mut query = db
        .prepare("SELECT id,title_id,context,position,updated_at FROM progress WHERE profile_id=1 ORDER BY id")
        .unwrap();
    query
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

fn show_document() -> Value {
    json!({"videos":[
        {"id":"tt2560140:1:1","season":1,"episode":1,"title":"To You, in 2000 Years"},
        {"id":"tt2560140:3:13","season":3,"episode":13,"title":"The Town Where It Began"},
        {"id":"tt2560140:3:14","season":3,"episode":14,"title":"The Thunder Spear"},
        {"id":"tt2560140:3:15","season":3,"episode":15,"title":"Descent"}
    ]})
}

#[tokio::test]
async fn three_cours_become_one_saved_title_one_queue_entry_and_keep_every_episode() {
    let (app, task) = stack().await;
    for (index, release) in ["mal:16498", "mal:38524", "simkl:anime:5000"].iter().enumerate() {
        saved(&app, release, index as i64 + 1);
    }
    played(&app, "mal:16498:1:1", "mal:16498", 1, 1, 24.0, 100);
    played(&app, "mal:38524:1:1", "mal:38524", 1, 1, 12.0, 200);
    imported(&app, "simkl:anime:5000:3:14", "simkl:anime:5000", 3, 14, 24.0, 300);

    run(&app).await.unwrap();

    assert_eq!(saved_titles(&app), vec![SHOW]);
    assert_eq!(
        episodes(&app),
        vec![
            ("tt2560140:1:1".into(), SHOW.into()),
            ("tt2560140:3:13".into(), SHOW.into()),
            ("tt2560140:3:14".into(), SHOW.into()),
        ]
    );
    let first = context_of(&app, "tt2560140:1:1");
    assert_eq!(first["season"], 1);
    assert_eq!(first["episode"], 1);
    assert_eq!(first["series_id"], SHOW);
    assert_eq!(first["engine_identity"]["episode"]["season"], 1);
    assert_eq!(first["engine_parent_identity"]["id"], SHOW);
    let ids = first["engine_identity"]["ids"].as_array().unwrap();
    for id in [
        json!({"namespace":"imdb","value":"tt2560140"}),
        json!({"namespace":"tvdb","value":"267440"}),
        json!({"namespace":"tmdb","value":"1429"}),
        json!({"namespace":"mal","value":"16498"}),
    ] {
        assert!(ids.contains(&id), "{id} missing from {ids:?}");
    }

    let queue = {
        let db = app.db.lock().unwrap();
        crate::continuation::queue(&db, 1, 0, 50).unwrap()
    };
    let items = queue["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{queue}");
    assert_eq!(items[0]["queue_title_id"], SHOW);
    assert_eq!(items[0]["id"], "tt2560140:3:14");
    let next = crate::continuation::resolve(&items[0], &show_document(), 0);
    assert_eq!(next["status"], "next", "{next}");
    assert_eq!(next["item"]["id"], "tt2560140:3:15");
    task.abort();
}

#[tokio::test]
async fn two_releases_of_one_episode_keep_the_newest_state() {
    let (app, task) = stack().await;
    played(&app, "simkl:anime:5000:3:13", "simkl:anime:5000", 3, 13, 6.0, 100);
    played(&app, "mal:38524:1:1", "mal:38524", 1, 1, 20.0, 200);

    run(&app).await.unwrap();

    assert_eq!(
        episodes(&app),
        vec![("tt2560140:3:13".into(), SHOW.into())]
    );
    let position: f64 = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT position FROM progress WHERE profile_id=1 AND id='tt2560140:3:13'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(position, 20.0);
    assert_eq!(context_of(&app, "tt2560140:3:13")["season"], 3);
    assert_eq!(context_of(&app, "tt2560140:3:13")["episode"], 13);
    task.abort();
}

#[tokio::test]
async fn running_the_migration_again_changes_nothing() {
    let (app, task) = stack().await;
    saved(&app, "mal:16498", 1);
    saved(&app, "mal:38524", 2);
    played(&app, "mal:16498:1:1", "mal:16498", 1, 1, 24.0, 100);
    played(&app, "mal:38524:1:1", "mal:38524", 1, 1, 12.0, 200);
    imported(&app, "simkl:anime:5000:3:14", "simkl:anime:5000", 3, 14, 3.0, 300);

    run(&app).await.unwrap();
    let before = snapshot(&app);
    run(&app).await.unwrap();

    assert_eq!(snapshot(&app), before);
    assert_eq!(saved_titles(&app), vec![SHOW]);
    assert_eq!(
        app.db
            .lock()
            .unwrap()
            .query_row("SELECT count(*) FROM favorites WHERE profile_id=1", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    task.abort();
}

#[tokio::test]
async fn an_episode_keyed_only_by_its_id_still_finds_its_show() {
    let (app, task) = stack().await;
    insert(
        &app,
        "mal:16498:1:2",
        "",
        json!({"season":1,"episode":2,"engine_provider_id":"library"}),
        24.0,
        100,
    );

    run(&app).await.unwrap();

    assert_eq!(
        episodes(&app),
        vec![("tt2560140:1:2".into(), SHOW.into())]
    );
    task.abort();
}

#[tokio::test]
async fn a_release_without_a_tvdb_or_tmdb_mapping_stays_as_it_is() {
    let (app, task) = stack().await;
    saved(&app, "mal:9", 1);
    played(&app, "mal:9:1:1", "mal:9", 1, 1, 5.0, 100);

    run(&app).await.unwrap();

    assert_eq!(saved_titles(&app), vec!["mal:9"]);
    assert_eq!(
        episodes(&app),
        vec![("mal:9:1:1".into(), "mal:9".into())]
    );
    task.abort();
}

#[tokio::test]
async fn kitsu_release_episodes_move_to_the_show_and_unmapped_ones_stay() {
    let (app, task) = stack().await;
    saved(&app, "kitsu:41982", 1);
    saved(&app, "kitsu:9", 2);
    imported(&app, "kitsu:41982:1", "kitsu:41982", 1, 1, 24.0, 100);
    imported(&app, "kitsu:41982:7", "kitsu:41982", 1, 7, 12.0, 200);
    imported(&app, "kitsu:9:1", "kitsu:9", 1, 1, 5.0, 300);

    run(&app).await.unwrap();

    assert_eq!(saved_titles(&app), vec!["kitsu:9", SHOW]);
    assert_eq!(
        episodes(&app),
        vec![
            ("kitsu:9:1".into(), "kitsu:9".into()),
            ("tt2560140:3:13".into(), SHOW.into()),
            ("tt2560140:3:19".into(), SHOW.into()),
        ]
    );
    let first = context_of(&app, "tt2560140:3:13");
    assert_eq!(first["season"], 3);
    assert_eq!(first["episode"], 13);
    assert_eq!(first["series_id"], SHOW);
    assert_eq!(first["engine_identity"]["episode"]["season"], 3);
    assert_eq!(first["engine_identity"]["episode"]["episode"], 13);
    assert_eq!(first["engine_parent_identity"]["id"], SHOW);
    let ids = first["engine_identity"]["ids"].as_array().unwrap();
    assert!(ids.contains(&json!({"namespace":"tvdb","value":"267440"})), "{ids:?}");
    task.abort();
}

#[tokio::test]
async fn show_level_release_episodes_move_to_the_show_when_simkl_is_unavailable() {
    let (app, task) = stack().await;
    for (id, release, season, number, at) in [
        ("tt2560140:4:1", "mal:44511", 4, 1, 1),
        ("tt2560140:3:13", "anilist:20954", 3, 13, 2),
        ("tt2560140:2:1", "anidb:12345", 2, 1, 3),
    ] {
        imported(&app, id, release, season, number, 24.0, 100 + at);
    }

    run(&app).await.unwrap();

    assert_eq!(
        episodes(&app),
        vec![
            ("tt2560140:2:1".into(), SHOW.into()),
            ("tt2560140:3:13".into(), SHOW.into()),
            ("tt2560140:4:1".into(), SHOW.into()),
        ]
    );
    let row = context_of(&app, "tt2560140:3:13");
    assert_eq!(row["season"], 3);
    assert_eq!(row["episode"], 13);
    assert_eq!(row["series_id"], SHOW);
    assert_eq!(row["engine_parent_identity"]["id"], SHOW);
    let ids = row["engine_parent_identity"]["ids"].as_array().unwrap();
    assert!(ids.contains(&json!({"namespace":"tvdb","value":"267440"})), "{ids:?}");
    task.abort();
}

#[tokio::test]
async fn running_the_migration_again_changes_no_kitsu_episode() {
    let (app, task) = stack().await;
    saved(&app, "kitsu:41982", 1);
    saved(&app, "kitsu:9", 2);
    imported(&app, "kitsu:41982:1", "kitsu:41982", 1, 1, 24.0, 100);
    imported(&app, "kitsu:9:1", "kitsu:9", 1, 1, 5.0, 100);

    run(&app).await.unwrap();
    let before = snapshot(&app);
    run(&app).await.unwrap();

    assert_eq!(snapshot(&app), before);
    assert_eq!(saved_titles(&app), vec!["kitsu:9", SHOW]);
    task.abort();
}

#[tokio::test]
async fn a_title_hidden_from_continue_watching_stays_hidden_under_the_show() {
    let (app, task) = stack().await;
    {
        let db = app.db.lock().unwrap();
        db.execute(
            "INSERT INTO queue_hidden(profile_id,type,title_id) VALUES(1,'series','mal:16498')",
            [],
        )
        .unwrap();
        db.execute(
            "UPDATE queue_hidden_times SET hidden_at=1234 WHERE profile_id=1",
            [],
        )
        .unwrap();
    }

    run(&app).await.unwrap();

    let db = app.db.lock().unwrap();
    let hidden: Vec<String> = {
        let mut query = db
            .prepare("SELECT title_id FROM queue_hidden WHERE profile_id=1")
            .unwrap();
        query
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert_eq!(hidden, vec![SHOW]);
    let times: Vec<(String, i64)> = {
        let mut query = db
            .prepare("SELECT title_id,hidden_at FROM queue_hidden_times WHERE profile_id=1")
            .unwrap();
        query
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert_eq!(times, vec![(SHOW.to_owned(), 1234)]);
    task.abort();
}

const AT: i64 = 1_780_000_000;
const SEASON: &str = "simkl:anime:5000";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Held {
    Finished,
    ShortOpen,
    Rewatch,
    Unwatched,
}
use Held::*;

impl Held {
    fn position(self) -> f64 {
        match self {
            Finished => 24.0,
            ShortOpen => 0.5,
            Rewatch => 12.0,
            Unwatched => 0.0,
        }
    }
}

fn coordinates(id: &str) -> (&str, u64, u64) {
    let mut parts = id.rsplitn(3, ':');
    let episode = parts.next().unwrap().parse().unwrap();
    let season = parts.next().unwrap().parse().unwrap();
    (parts.next().unwrap(), season, episode)
}

fn hold(app: &App, scoped: bool, id: &str, state: Held, at: i64) {
    let (title, season, episode) = coordinates(id);
    let finished = state == Finished;
    let millis = at * 1000;
    if !scoped {
        let mut context = json!({"series_id":title,"season":season,"episode":episode,"engine_provider_id":"library"});
        if state == Unwatched {
            context["progress_corrected"] = json!(true);
            context["progress_corrected_at"] = json!(millis);
            context["watched_override"] = json!(false);
        }
        insert(app, id, title, context, state.position(), at);
        app.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO engine_watch_counts(profile_id,type,id,count) VALUES(1,'series',?1,?2)",
                params![id, i64::from(finished)],
            )
            .unwrap();
        return;
    }
    let origin = if title.starts_with("simkl:") {
        json!({"provider_id":"simkl","connection_id":null,"incarnation":null})
    } else {
        json!({"provider_id":"stremio","connection_id":"addon:4","incarnation":"0".repeat(32)})
    };
    let identity = json!({"id":id,"kind":"series","ids":[],"episode":{"order":"aired","season":season,"episode":episode},"edition":null});
    let value = json!({
        "identity":identity,
        "parent_identity":{"id":title,"kind":"series","ids":[],"episode":null,"edition":null},
        "metadata_origin":origin,
        "provider_id":"simkl",
        "title":"Attack on Titan",
        "poster":null,
        "landscape":null,
        "position_millis":(state.position() * 1000.0) as u64,
        "duration_millis":24_000,
        "updated_at_millis":millis,
        "completed_at_millis":finished.then_some(millis),
        "times_watched":u64::from(finished),
        "_current_completed":finished,
    });
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO engine_scoped_records(profile_id,record_kind,identity_scope,kind,identity_id,lookup_origin,lookup_id,lookup_identity,value,added_at_millis,updated_at_millis,verified) VALUES(1,'playback','shared','series',?1,?2,?1,?3,?4,NULL,?5,1)",
            params![id, origin.to_string(), identity.to_string(), value.to_string(), millis],
        )
        .unwrap();
}

fn clear(app: &App) {
    app.db
        .lock()
        .unwrap()
        .execute_batch("DELETE FROM progress;DELETE FROM engine_watch_counts;DELETE FROM engine_scoped_records;DELETE FROM queue_hidden;DELETE FROM queue_hidden_times;DELETE FROM engine_scoped_queue_hidden;DELETE FROM engine_scoped_queue_hidden_times;")
        .unwrap();
}

fn remove(app: &App, title: &str, at: i64) {
    let db = app.db.lock().unwrap();
    crate::continuation::hide(&db, 1, "series", title).unwrap();
    db.execute("UPDATE queue_hidden_times SET hidden_at=?2 WHERE title_id=?1", params![title, at]).unwrap();
    db.execute("UPDATE engine_scoped_queue_hidden_times SET removed_at_millis=?2 WHERE identity_id=?1", params![title, at * 1000]).unwrap();
}

fn removals(app: &App) -> Vec<(String, String, i64, bool)> {
    let db = app.db.lock().unwrap();
    let mut query = db
        .prepare("SELECT 'progress',title_id,hidden_at,EXISTS(SELECT 1 FROM queue_hidden h WHERE h.profile_id=t.profile_id AND h.type=t.type AND h.title_id=t.title_id) FROM queue_hidden_times t UNION ALL SELECT identity_scope,identity_id,removed_at_millis/1000,EXISTS(SELECT 1 FROM engine_scoped_queue_hidden h WHERE h.profile_id=t.profile_id AND h.identity_scope=t.identity_scope AND h.kind=t.kind AND h.identity_id=t.identity_id) FROM engine_scoped_queue_hidden_times t ORDER BY 1,2")
        .unwrap();
    query
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

fn in_both_stores(title: &str, at: i64, hidden: bool) -> Vec<(String, String, i64, bool)> {
    vec![
        ("progress".into(), title.into(), at, hidden),
        ("shared".into(), title.into(), at, hidden),
    ]
}

fn scoped_records(app: &App) -> Vec<String> {
    let db = app.db.lock().unwrap();
    let mut query = db
        .prepare("SELECT identity_id FROM engine_scoped_records WHERE profile_id=1 ORDER BY identity_id")
        .unwrap();
    query
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

async fn queue(app: &App) -> Vec<Value> {
    let (status, page) =
        crate::test_support::request(app, "member-token-1", "GET", "/api/profiles/1/continue", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    page["entries"].as_array().unwrap().clone()
}

#[tokio::test]
async fn a_removed_season_keeps_its_show_removed_in_both_stores_since_the_same_time() {
    let (app, task) = stack().await;
    let mut wrong = Vec::new();
    for release in ["mal:16498", SEASON] {
        for scoped in [true, false] {
            clear(&app);
            remove(&app, release, AT);
            run(&app).await.unwrap();
            if removals(&app) != in_both_stores(SHOW, AT, true) {
                wrong.push(format!("{release}: {:?}", removals(&app)));
            }
            hold(&app, scoped, "tt2560140:1:1", Rewatch, AT + 60);
            let shown = queue(&app).await.len();
            if shown != 0 {
                wrong.push(format!("{release}, replayed scoped={scoped}: {shown} entries"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    task.abort();
}

#[tokio::test]
async fn a_removed_season_and_its_removed_show_count_from_the_later_removal() {
    let (app, task) = stack().await;
    for (season, show) in [(AT, AT + 60), (AT + 60, AT)] {
        clear(&app);
        remove(&app, SEASON, season);
        remove(&app, SHOW, show);
        run(&app).await.unwrap();
        assert_eq!(removals(&app), in_both_stores(SHOW, AT + 60, true), "{season} {show}");
    }
    task.abort();
}

#[tokio::test]
async fn a_season_a_release_brought_back_keeps_its_place_under_the_show() {
    let (app, task) = stack().await;
    let bring_back = |title: &str, at: i64| {
        remove(&app, title, at);
        crate::continuation::bring_back(&app.db.lock().unwrap(), 1, "series", title, at).unwrap();
    };
    bring_back(SEASON, AT);
    assert_eq!(removals(&app), in_both_stores(SEASON, AT, false));
    run(&app).await.unwrap();
    assert_eq!(removals(&app), in_both_stores(SHOW, AT, false));

    for (returned, removed, hidden) in [(AT, AT + 60, true), (AT + 60, AT, false), (AT, AT, true)] {
        for (one, other) in [(SEASON, SHOW), (SHOW, SEASON)] {
            clear(&app);
            bring_back(one, returned);
            remove(&app, other, removed);
            run(&app).await.unwrap();
            assert_eq!(
                removals(&app),
                in_both_stores(SHOW, returned.max(removed), hidden),
                "{one} returned at {returned}, {other} removed at {removed}"
            );
        }
    }
    task.abort();
}

#[tokio::test]
async fn a_season_played_in_both_stores_stays_one_series_and_stays_removed() {
    let (app, task) = stack().await;
    hold(&app, true, "simkl:anime:5000:3:13", Rewatch, AT);
    hold(&app, false, "simkl:anime:5000:3:14", Rewatch, AT + 60);
    assert_eq!(queue(&app).await.len(), 1);

    run(&app).await.unwrap();

    assert_eq!(episodes(&app), vec![("tt2560140:3:14".into(), SHOW.into())]);
    assert_eq!(scoped_records(&app), vec!["tt2560140:3:13"]);
    assert_eq!(queue(&app).await.len(), 1);

    clear(&app);
    hold(&app, true, "simkl:anime:5000:3:13", Rewatch, AT);
    hold(&app, false, "simkl:anime:5000:3:14", Rewatch, AT + 60);
    remove(&app, SEASON, AT + 120);
    assert_eq!(queue(&app).await.len(), 0);

    run(&app).await.unwrap();

    assert_eq!(queue(&app).await.len(), 0);
    crate::continuation::show(&app.db.lock().unwrap(), 1, "series", SHOW).unwrap();
    assert_eq!(queue(&app).await.len(), 1);
    task.abort();
}

#[tokio::test]
async fn two_rows_of_one_episode_settle_like_two_writes_whichever_store_holds_them() {
    let (app, task) = stack().await;
    let show = "tt2560140:3:13";
    let mut wrong = Vec::new();
    for (first, second, finished, position) in [
        (Finished, ShortOpen, true, 24_000),
        (ShortOpen, Finished, true, 24_000),
        (Finished, Rewatch, false, 12_000),
        (Rewatch, Finished, true, 24_000),
        (Finished, Unwatched, false, 0),
        (Unwatched, Finished, true, 24_000),
        (ShortOpen, Rewatch, false, 12_000),
        (Rewatch, ShortOpen, false, 500),
    ] {
        for (one, other) in [("simkl:anime:5000:3:13", show), (show, "simkl:anime:5000:3:13")] {
            for (left, right) in [(true, true), (true, false), (false, true), (false, false)] {
                if (first == Unwatched && left) || (second == Unwatched && right) {
                    continue;
                }
                let context = format!("{first:?} in {one} scoped={left}, then {second:?} in {other} scoped={right}");
                clear(&app);
                hold(&app, left, one, first, AT);
                hold(&app, right, other, second, AT + 60);
                for again in [false, true] {
                    run(&app).await.unwrap();
                    let watched =
                        crate::library::was_item_watched(&app.db.lock().unwrap(), 1, None, "series", show).unwrap();
                    let entries = queue(&app).await;
                    let stands = entries.iter().map(|entry| entry["record"]["position_millis"].clone()).collect::<Vec<_>>();
                    if watched != finished || stands != [json!(position)] {
                        wrong.push(format!("{context}, again={again}: finished={watched} at {stands:?}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    task.abort();
}

#[tokio::test]
async fn a_finish_behind_a_rewatch_of_the_same_episode_still_counts_as_one_watch() {
    let (app, task) = stack().await;
    let show = "tt2560140:3:13";
    let mut wrong = Vec::new();
    for (finish, rewatch) in [("simkl:anime:5000:3:13", show), (show, "simkl:anime:5000:3:13")] {
        for scoped in [true, false] {
            clear(&app);
            hold(&app, scoped, finish, Finished, AT);
            hold(&app, scoped, rewatch, Rewatch, AT + 60);
            run(&app).await.unwrap();
            let counted: Vec<(Option<i64>, Option<i64>)> = {
                let db = app.db.lock().unwrap();
                let mut query = db
                    .prepare("SELECT count,NULL FROM engine_watch_counts WHERE id=?1 UNION ALL SELECT json_extract(value,'$.times_watched'),json_extract(value,'$.completed_at_millis') FROM engine_scoped_records WHERE identity_id=?1")
                    .unwrap();
                query
                    .query_map([show], |r| Ok((r.get(0)?, r.get(1)?)))
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap()
            };
            if counted != [(Some(1), scoped.then_some(AT * 1000))] {
                wrong.push(format!("finish in {finish} scoped={scoped}: {counted:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    task.abort();
}

#[tokio::test]
async fn a_finish_without_a_length_behind_a_rewatch_keeps_the_time_it_was_first_finished() {
    let (app, task) = stack().await;
    let show = "tt2560140:3:13";
    let first = (AT - 86_400) * 1000;
    hold(&app, true, "simkl:anime:5000:3:13", Finished, AT);
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE engine_scoped_records SET value=json_set(value,'$.duration_millis',0,'$.completed_at_millis',?1)",
            [first],
        )
        .unwrap();
    hold(&app, true, show, Rewatch, AT + 60);
    run(&app).await.unwrap();
    let finished: Option<i64> = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT json_extract(value,'$.completed_at_millis') FROM engine_scoped_records WHERE identity_id=?1",
            [show],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(finished, Some(first));
    task.abort();
}

#[tokio::test]
async fn a_season_in_the_scoped_store_stays_whole_while_its_show_has_no_public_id() {
    let (app, task) = stack().await;
    hold(&app, true, "simkl:anime:403:2:1", Rewatch, AT);
    hold(&app, false, "simkl:anime:403:2:2", Rewatch, AT + 60);

    run(&app).await.unwrap();

    assert_eq!(episodes(&app), vec![("simkl:anime:403:2:2".into(), "simkl:anime:403".into())]);
    assert_eq!(scoped_records(&app), vec!["simkl:anime:403:2:1"]);
    assert_eq!(queue(&app).await.len(), 1);

    remove(&app, "simkl:anime:403", AT + 120);
    run(&app).await.unwrap();
    assert_eq!(removals(&app), in_both_stores("simkl:anime:403", AT + 120, true));
    assert_eq!(queue(&app).await.len(), 0);

    clear(&app);
    hold(&app, false, "simkl:anime:403:2:2", Rewatch, AT);
    run(&app).await.unwrap();
    assert_eq!(episodes(&app), vec![("tvdb:999:2:2".into(), "tvdb:999".into())]);
    task.abort();
}

#[tokio::test]
async fn a_season_saved_in_both_stores_is_one_saved_show() {
    let (app, task) = stack().await;
    saved(&app, SEASON, AT * 1000);
    let origin = json!({"provider_id":"simkl","connection_id":null,"incarnation":null});
    let identity = json!({"id":SEASON,"kind":"series","ids":[],"episode":null,"edition":null});
    let card = json!({"identity":identity,"metadata_origin":origin,"provider_id":"simkl","title":"Attack on Titan","badges":[]});
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO engine_scoped_records(profile_id,record_kind,identity_scope,kind,identity_id,lookup_origin,lookup_id,lookup_identity,value,added_at_millis,updated_at_millis,verified) VALUES(1,'favorite','shared','series',?1,?2,?1,?3,?4,?5,?5,1)",
            params![SEASON, origin.to_string(), identity.to_string(), card.to_string(), AT * 1000],
        )
        .unwrap();

    run(&app).await.unwrap();

    assert_eq!(saved_titles(&app), vec![SHOW]);
    assert_eq!(scoped_records(&app), vec![SHOW]);
    let (status, library) =
        crate::test_support::request(&app, "member-token-1", "GET", "/api/profiles/1/library", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{library}");
    assert_eq!(library["cards"].as_array().unwrap().len(), 1, "{library}");

    app.db
        .lock()
        .unwrap()
        .execute("UPDATE favorites SET context=json_set(context,'$.identity.id',?1)", [SEASON])
        .unwrap();
    run(&app).await.unwrap();
    assert_eq!(saved_titles(&app), vec![SHOW]);
    task.abort();
}

#[tokio::test]
async fn a_season_marked_unwatched_is_unwatched_in_the_shows_scoped_record_too() {
    let (app, task) = stack().await;
    let show = "tt2560140:3:13";
    for scoped in [show, "simkl:anime:5000:3:13"] {
        clear(&app);
        hold(&app, true, scoped, Finished, AT);
        hold(&app, false, "simkl:anime:5000:3:13", Unwatched, AT + 60);
        run(&app).await.unwrap();
        let finished: Vec<(Option<i64>, Option<i64>)> = {
            let db = app.db.lock().unwrap();
            let mut query = db
                .prepare("SELECT json_extract(value,'$.completed_at_millis'),json_extract(value,'$.times_watched') FROM engine_scoped_records WHERE identity_id=?1")
                .unwrap();
            query
                .query_map([show], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        assert!(finished.iter().all(|record| *record == (None, Some(0))), "{scoped}: {finished:?}");
        assert!(!crate::library::was_item_watched(&app.db.lock().unwrap(), 1, None, "series", show).unwrap());
    }
    task.abort();
}

#[tokio::test]
async fn what_an_earlier_run_moved_in_one_store_only_is_completed_unless_the_series_is_shown() {
    let (app, task) = stack().await;
    let removed_in_progress_only = |at: i64| {
        remove(&app, SHOW, at);
        app.db.lock().unwrap().execute("DELETE FROM engine_scoped_queue_hidden", []).unwrap();
    };

    hold(&app, true, "simkl:anime:5000:3:13", Rewatch, AT);
    remove(&app, SEASON, AT + 60);
    app.db
        .lock()
        .unwrap()
        .execute_batch("UPDATE queue_hidden SET title_id='tt2560140';UPDATE queue_hidden_times SET title_id='tt2560140';")
        .unwrap();
    run(&app).await.unwrap();
    assert_eq!(removals(&app), in_both_stores(SHOW, AT + 60, true));
    assert_eq!(scoped_records(&app), vec!["tt2560140:3:13"]);
    assert_eq!(queue(&app).await.len(), 0);

    clear(&app);
    removed_in_progress_only(AT);
    run(&app).await.unwrap();
    assert_eq!(removals(&app), in_both_stores(SHOW, AT, true));
    hold(&app, true, "tt2560140:3:13", Rewatch, AT + 60);
    assert_eq!(queue(&app).await.len(), 0);

    for played_at in [AT - 60, AT + 60] {
        clear(&app);
        hold(&app, true, "tt2560140:3:13", Rewatch, played_at);
        removed_in_progress_only(AT);
        run(&app).await.unwrap();
        assert_eq!(removals(&app), vec![("progress".into(), SHOW.into(), AT, true)]);
        assert_eq!(queue(&app).await.len(), 1, "{played_at}");
    }
    task.abort();
}
