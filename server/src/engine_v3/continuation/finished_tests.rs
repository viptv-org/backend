use super::*;
use crate::{
    auth_integration_tests::fixture,
    test_support::{request, sync_path},
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};

mod corrected_private;
mod corrected_removals;
mod names;
mod played_again;
mod unknown_length;

const DAY: u64 = 86_400_000;
const MINUTE: u64 = 60_000;

fn now() -> u64 {
    util::now_millis() as u64
}
fn iso(millis: u64) -> String {
    chrono::DateTime::from_timestamp_millis(millis as i64)
        .unwrap()
        .to_rfc3339()
}

type Episodes = Arc<Mutex<Vec<(u32, u32, u64)>>>;

struct Show {
    app: App,
    episodes: Episodes,
    calls: Arc<AtomicUsize>,
    mature: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Show {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn show(episodes: Vec<(u32, u32, u64)>) -> Show {
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    let episodes = Arc::new(Mutex::new(episodes));
    let calls = Arc::new(AtomicUsize::new(0));
    let mature = Arc::new(AtomicUsize::new(0));
    let (served, counted, rated) = (episodes.clone(), calls.clone(), mature.clone());
    let routes = Router::new().route(
        "/a/:addon/meta/series/:file",
        axum::routing::get(move |axum::extract::Path((addon, file)): axum::extract::Path<(i64, String)>| {
            let id = file.trim_end_matches(".json").to_owned();
            let videos = served
                .lock()
                .unwrap()
                .iter()
                .map(|(season, number, at)| {
                    let rating = if rated.load(Ordering::SeqCst) == *number as usize { "TV-MA" } else { "TV-PG" };
                    json!({"id":format!("{id}:{season}:{number}"),"title":format!("Chapter {number}"),"season":season,"episode":number,"released":iso(*at),"contentRating":rating})
                })
                .collect::<Vec<_>>();
            counted.fetch_add(1, Ordering::SeqCst);
            async move {
                axum::Json(json!({"meta":{"id":id,"type":"series","name":format!("Fixture Show {addon}"),"contentRating":"TV-PG","videos":videos}}))
            }
        }),
    ).route(
        "/a/:addon/meta/movie/:file",
        axum::routing::get(|axum::extract::Path((_, file)): axum::extract::Path<(i64, String)>| async move {
            axum::Json(json!({"meta":{"id":file.trim_end_matches(".json"),"type":"movie","name":"Fixture Film","contentRating":"PG"}}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    for id in [1, 2] {
        app.db.lock().unwrap().execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(?1,'Metadata',?2,?3,1)",params![id,format!("http://{address}/a/{id}/manifest.json"),json!({"id":format!("metadata{id}"),"name":"Metadata","version":"1","resources":["meta"],"types":["series","movie"]}).to_string()]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&app);
    Show {
        app,
        episodes,
        calls,
        mature,
        task,
    }
}

fn viewer(app: &App) -> i64 {
    app.db
        .lock()
        .unwrap()
        .query_row("SELECT profile_id FROM auth_sessions WHERE id='s1'", [], |r| r.get(0))
        .unwrap()
}

async fn call(app: &App, method: &str, path: &str, body: Value) -> Value {
    let (status, value) = request(app, "member-token-1", method, path, body).await;
    assert_eq!(status, StatusCode::OK, "{method} {path}: {value}");
    value
}

async fn episode(app: &App, addon: i64, series: &str, season: u32, number: u32) -> Value {
    let detail = call(
        app,
        "GET",
        &format!("/api/meta/series/{series}?provider_id=stremio&addon_id={addon}"),
        Value::Null,
    )
    .await;
    let id = format!("{series}:{season}:{number}");
    detail["episodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["identity"]["id"] == id)
        .unwrap_or_else(|| panic!("{id} missing: {detail}"))
        .clone()
}

async fn play(app: &App, card: &Value, position: u64, ended: bool) {
    play_for(app, card, position, 100_000, ended, 0).await;
}

async fn play_for(app: &App, card: &Value, position: u64, duration: u64, ended: bool, at: u64) {
    let mut record = json!({"identity":card["identity"],"parent_identity":card["parent_identity"],"metadata_origin":card["metadata_origin"],"provider_id":card["provider_id"],"title":"Fixture Show","poster":null,"landscape":null,"position_millis":position,"duration_millis":duration,"updated_at_millis":at,"completed_at_millis":null,"presentation":card});
    if card["metadata_origin"].is_null() {
        record.as_object_mut().unwrap().remove("metadata_origin");
    }
    call(
        app,
        "PUT",
        &format!("/api/profiles/{}/progress", viewer(app)),
        json!({"ended":ended,"record":record}),
    )
    .await;
}

async fn finish(app: &App, card: &Value) {
    play(app, card, 100_000, true).await;
}

fn legacy(card: &Value) -> Value {
    let mut card = card.clone();
    card.as_object_mut().unwrap().remove("metadata_origin");
    card
}

fn pass(app: &App, millis: u64) {
    let seconds = (millis / 1000) as i64;
    let millis = millis as i64;
    let db = app.db.lock().unwrap();
    db.execute("UPDATE engine_scoped_records SET updated_at_millis=updated_at_millis-?1,value=json_set(value,'$.updated_at_millis',json_extract(value,'$.updated_at_millis')-?1)", [millis]).unwrap();
    db.execute("UPDATE engine_scoped_records SET value=json_set(value,'$.completed_at_millis',json_extract(value,'$.completed_at_millis')-?1) WHERE json_extract(value,'$.completed_at_millis') IS NOT NULL", [millis]).unwrap();
    db.execute("UPDATE progress SET updated_at=updated_at-?1", [seconds]).unwrap();
    db.execute("UPDATE progress SET context=json_set(context,'$.progress_corrected_at',json_extract(context,'$.progress_corrected_at')-?1) WHERE json_extract(context,'$.progress_corrected_at') IS NOT NULL", [millis]).unwrap();
    for time in ["$.correction.at", "$.correction.played.saved_at"] {
        db.execute("UPDATE progress SET context=json_set(context,?2,json_extract(context,?2)-?1) WHERE json_extract(context,?2) IS NOT NULL", rusqlite::params![millis, time]).unwrap();
    }
    db.execute("UPDATE continuation_cache SET updated_at=updated_at-?1", [seconds]).unwrap();
    db.execute("UPDATE queue_hidden_times SET hidden_at=hidden_at-?1", [seconds]).unwrap();
    db.execute("UPDATE engine_scoped_queue_hidden_times SET removed_at_millis=removed_at_millis-?1", [millis]).unwrap();
    db.execute("UPDATE continuation_releases SET checked_at=checked_at-?1,next_check_at=next_check_at-?1", [seconds]).unwrap();
}

async fn entries(app: &App) -> Vec<Value> {
    call(app, "GET", &format!("/api/profiles/{}/continue", viewer(app)), Value::Null).await["entries"]
        .as_array()
        .unwrap()
        .clone()
}

fn continue_row(home: &Value) -> Vec<Value> {
    home["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "continue")
        .unwrap()["cards"]
        .as_array()
        .unwrap()
        .clone()
}

struct Surface {
    name: &'static str,
    card: Value,
    plays: bool,
}

async fn surfaces(app: &App) -> Vec<Surface> {
    let v3 = |name, cards: Vec<Value>| {
        assert_eq!(cards.len(), 1, "{name}: {cards:?}");
        let plays = cards[0]["view"]["preview"]["action"] == "play";
        Surface { name, card: cards[0].clone(), plays }
    };
    let v4 = |name, cards: Vec<Value>| {
        assert_eq!(cards.len(), 1, "{name}: {cards:?}");
        let plays = cards[0]["action"] == "play";
        Surface { name, card: cards[0].clone(), plays }
    };
    let profile = viewer(app);
    let bootstrap = call(app, "GET", "/api/bootstrap", Value::Null).await;
    let rows = call(app, "GET", &format!("/api/v4/profiles/{profile}/home/rows?offset=0&limit=8"), Value::Null).await;
    let mut known = call(app, "GET", &format!("/api/profiles/{profile}/revisions"), Value::Null).await;
    known["library"] = json!("stale");
    let delta = call(app, "GET", &sync_path(profile, &known), Value::Null).await;
    let mut surfaces = vec![
        v3("bootstrap", continue_row(&bootstrap["home"])),
        v4("home rows", continue_row(&rows)),
        v4("sync delta", delta["continue_cards"].as_array().unwrap().clone()),
    ];
    if profile == 1 {
        let home = call(app, "GET", "/api/profiles/1/home", Value::Null).await;
        let boot = call(app, "POST", "/api/v4/boot", json!({"client":"tv"})).await;
        surfaces.push(v3("home", continue_row(&home)));
        surfaces.push(v4("boot", continue_row(&boot["home_shell"])));
    }
    surfaces
}

async fn assert_offers_nothing(app: &App, id: &str, status: &str, context: &str) -> Value {
    let entries = entries(app).await;
    assert_eq!(entries.len(), 1, "{context}: {entries:?}");
    assert_eq!(entries[0]["status"], status, "{context}: {}", entries[0]);
    assert_eq!(entries[0]["card"]["identity"]["id"], id, "{context}: {}", entries[0]);
    assert_eq!(entries[0]["card"]["progress"], Value::Null, "{context}: {}", entries[0]);
    for surface in surfaces(app).await {
        assert_eq!(surface.card["identity"]["id"], id, "{context}, {}: {}", surface.name, surface.card);
        assert!(!surface.plays, "{context}, {}: {}", surface.name, surface.card);
        assert!(surface.card["badges"].as_array().unwrap().contains(&json!("Watched")), "{context}, {}: {}", surface.name, surface.card);
        assert_eq!(surface.card["subtitle"], Value::Null, "{context}, {}: {}", surface.name, surface.card);
    }
    entries[0].clone()
}

async fn assert_resumes(app: &App, id: &str, position: u64, context: &str) {
    let entries = entries(app).await;
    assert_eq!(entries.len(), 1, "{context}: {entries:?}");
    assert_eq!(entries[0]["status"], "Resume", "{context}: {}", entries[0]);
    assert_eq!(entries[0]["card"]["identity"]["id"], id, "{context}: {}", entries[0]);
    assert_eq!(entries[0]["record"]["position_millis"], position, "{context}: {}", entries[0]);
    for surface in surfaces(app).await {
        assert_eq!(surface.card["identity"]["id"], id, "{context}, {}: {}", surface.name, surface.card);
        assert!(surface.plays, "{context}, {}: {}", surface.name, surface.card);
    }
}

async fn assert_continues_with(app: &App, id: &str, context: &str) {
    let entries = entries(app).await;
    assert_eq!(entries.len(), 1, "{context}: {entries:?}");
    assert_eq!(entries[0]["card"]["identity"]["id"], id, "{context}: {}", entries[0]);
    assert_eq!(entries[0]["status"], "Next", "{context}: {}", entries[0]);
    for surface in surfaces(app).await {
        assert_eq!(surface.card["identity"]["id"], id, "{context}, {}: {}", surface.name, surface.card);
        assert!(surface.plays, "{context}, {}: {}", surface.name, surface.card);
    }
}

fn season(count: u32) -> Vec<(u32, u32, u64)> {
    let start = now();
    (1..=count)
        .map(|number| (1, number, start - u64::from(100 - number) * DAY))
        .collect()
}

#[tokio::test]
async fn a_finished_episode_gives_way_to_the_next_one_for_good_whichever_store_holds_it() {
    for scoped in [true, false] {
        let show = show(season(3)).await;
        let app = &show.app;
        let mut card = episode(app, 1, "tt100", 1, 1).await;
        if !scoped {
            card = legacy(&card);
        }
        finish(app, &card).await;
        let rows: i64 = app
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM engine_scoped_records WHERE record_kind='playback'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, i64::from(scoped));
        releases::wait(app, 1).await;
        for (after, elapsed) in [("at once", 0), ("after six minutes", 6 * MINUTE), ("after three days", 3 * DAY)] {
            pass(app, elapsed);
            assert_continues_with(app, "tt100:1:2", &format!("scoped={scoped} {after}")).await;
        }
    }
}

async fn chapter(app: &App, scoped: bool, season: u32, number: u32) -> Value {
    let card = episode(app, 1, "tt100", season, number).await;
    if scoped { card } else { legacy(&card) }
}

#[tokio::test]
async fn the_first_read_after_a_finish_already_offers_the_next_episode() {
    for scoped in [true, false] {
        let show = show(season(3)).await;
        let app = &show.app;
        let card = chapter(app, scoped, 1, 1).await;
        play(app, &card, 50_000, false).await;
        releases::wait(app, 1).await;
        let calls = show.calls.load(Ordering::SeqCst);
        finish(app, &card).await;
        assert_continues_with(app, "tt100:1:2", &format!("scoped={scoped}")).await;
        releases::wait(app, 1).await;
        assert_eq!(show.calls.load(Ordering::SeqCst), calls, "scoped={scoped}");
    }
}

#[tokio::test]
async fn a_changed_configuration_keeps_the_next_episode() {
    let show = show(season(3)).await;
    let app = &show.app;
    let card = chapter(app, true, 1, 1).await;
    finish(app, &card).await;
    releases::wait(app, 1).await;
    pass(app, 6 * MINUTE);
    let saved = call(app, "GET", "/api/profiles/1/integrations", Value::Null).await["configuration"].clone();
    let assigned = saved["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|held| held["connection_id"] != "addon:2")
        .collect::<Vec<_>>();
    assert_eq!(assigned.len() + 1, saved["assignments"].as_array().unwrap().len(), "{saved}");
    call(
        app,
        "PUT",
        "/api/profiles/1/integrations",
        json!({"revision":saved["scope"]["revision"],"browsing_plugin":saved["browsing_plugin"],"assignments":assigned}),
    )
    .await;
    assert_continues_with(app, "tt100:1:2", "at once").await;
    releases::wait(app, 1).await;
    assert_continues_with(app, "tt100:1:2", "refreshed").await;
}

#[tokio::test]
async fn an_episode_already_watched_in_either_store_is_passed_over() {
    for (first, second) in [(true, true), (true, false), (false, true), (false, false)] {
        let show = show(season(4)).await;
        let app = &show.app;
        let context = format!("scoped={first}, then scoped={second}");
        finish(app, &chapter(app, first, 1, 2).await).await;
        releases::wait(app, 1).await;
        pass(app, MINUTE);
        finish(app, &chapter(app, second, 1, 1).await).await;
        releases::wait(app, 1).await;
        pass(app, 6 * MINUTE);
        assert_continues_with(app, "tt100:1:3", &context).await;
    }
}

#[tokio::test]
async fn a_season_end_leads_into_the_next_season_and_a_series_end_offers_nothing() {
    let start = now();
    for scoped in [true, false] {
        let show = show(vec![
            (0, 1, start - 40 * DAY),
            (1, 1, start - 30 * DAY),
            (1, 2, start - 20 * DAY),
            (2, 1, start - 10 * DAY),
        ])
        .await;
        let app = &show.app;
        finish(app, &chapter(app, scoped, 1, 2).await).await;
        releases::wait(app, 1).await;
        pass(app, 6 * MINUTE);
        assert_continues_with(app, "tt100:2:1", &format!("scoped={scoped}")).await;
        finish(app, &chapter(app, scoped, 2, 1).await).await;
        releases::wait(app, 1).await;
        pass(app, 6 * MINUTE);
        assert_offers_nothing(app, "tt100:2:1", "CaughtUp", &format!("scoped={scoped}")).await;
    }
}

#[tokio::test]
async fn an_unreleased_next_episode_is_announced_and_offered_once_it_is_out() {
    let start = now();
    for scoped in [true, false] {
        let show = show(vec![(1, 1, start - 9 * DAY), (1, 2, start + 5 * DAY)]).await;
        let app = &show.app;
        finish(app, &chapter(app, scoped, 1, 1).await).await;
        releases::wait(app, 1).await;
        pass(app, 6 * MINUTE);
        let entry = assert_offers_nothing(app, "tt100:1:1", "Upcoming", &format!("scoped={scoped}")).await;
        assert_eq!(entry["next_episode"]["identity"]["id"], "tt100:1:2", "{entry}");
        assert_eq!(entry["next_episode"]["released_at_millis"], start + 5 * DAY, "{entry}");
        show.episodes.lock().unwrap()[1].2 = start - 60_000;
        pass(app, 6 * DAY);
        call(app, "GET", "/api/profiles/1/home", Value::Null).await;
        releases::wait(app, 1).await;
        assert_continues_with(app, "tt100:1:2", &format!("scoped={scoped}")).await;
        assert_eq!(entries(app).await[0]["card"]["badges"], json!(["+1"]), "scoped={scoped}");
    }
}

#[tokio::test]
async fn a_finished_episode_nobody_can_answer_for_is_never_offered_again() {
    for scoped in [true, false] {
        let show = show(season(3)).await;
        let app = &show.app;
        let card = chapter(app, scoped, 1, 1).await;
        show.episodes.lock().unwrap().clear();
        finish(app, &card).await;
        for elapsed in [0, 6 * MINUTE] {
            releases::wait(app, 1).await;
            pass(app, elapsed);
            assert_offers_nothing(app, "tt100:1:1", "Pending", &format!("scoped={scoped}")).await;
        }
        releases::wait(app, 1).await;
        *show.episodes.lock().unwrap() = season(3);
        pass(app, DAY);
        app.addons.forget_responses();
        call(app, "GET", "/api/profiles/1/home", Value::Null).await;
        releases::wait(app, 1).await;
        assert_continues_with(app, "tt100:1:2", &format!("scoped={scoped}")).await;
    }
}

#[tokio::test]
async fn a_start_that_skips_an_unchanged_home_still_learns_the_next_episode() {
    for scoped in [true, false] {
        let show = show(season(3)).await;
        let app = &show.app;
        let context = format!("scoped={scoped}");
        finish(app, &chapter(app, scoped, 1, 1).await).await;
        releases::wait(app, 1).await;
        pass(app, DAY);
        app.db.lock().unwrap().execute("DELETE FROM continuation_releases", []).unwrap();
        let known = call(app, "GET", "/api/profiles/1/revisions", Value::Null).await;
        let boot = call(app, "POST", "/api/v4/boot", json!({"client":"tv","known_revisions":known})).await;
        assert!(boot.get("home_shell").is_none(), "{context}: {boot}");
        releases::wait(app, 1).await;
        let learned = call(app, "GET", "/api/profiles/1/revisions", Value::Null).await;
        assert_ne!(learned["library"], known["library"], "{context}");
        assert_continues_with(app, "tt100:1:2", &context).await;
    }
}

#[tokio::test]
async fn a_rewatch_resumes_where_it_was_left() {
    for scoped in [true, false] {
        let show = show(season(4)).await;
        let app = &show.app;
        let context = format!("scoped={scoped}");
        for number in [1, 2] {
            finish(app, &chapter(app, scoped, 1, number).await).await;
            releases::wait(app, 1).await;
            pass(app, 6 * MINUTE);
        }
        assert_continues_with(app, "tt100:1:3", &context).await;
        let second = chapter(app, scoped, 1, 2).await;
        play(app, &second, 50_000, false).await;
        assert_resumes(app, "tt100:1:2", 50_000, &context).await;
        releases::wait(app, 1).await;
        pass(app, DAY);
        assert_resumes(app, "tt100:1:2", 50_000, &context).await;
        finish(app, &second).await;
        assert_continues_with(app, "tt100:1:3", &context).await;
    }
}

fn held(card: Value, scoped: bool) -> Value {
    if scoped { card } else { legacy(&card) }
}

async fn film(app: &App, id: &str) -> Value {
    let detail = call(app, "GET", &format!("/api/meta/movie/{id}?provider_id=stremio&addon_id=1"), Value::Null).await;
    assert_eq!(detail["item"]["identity"]["id"], id, "{detail}");
    detail["item"].clone()
}

async fn all(app: &App, list: &str) -> Vec<Value> {
    let page = call(app, "GET", &format!("/api/profiles/1/{list}?limit=100"), Value::Null).await;
    page.as_array().or(page["entries"].as_array()).unwrap_or_else(|| panic!("{page}")).clone()
}

fn stored(app: &App) -> Vec<String> {
    let db = app.db.lock().unwrap();
    let rows = |sql: &str| {
        db.prepare(sql)
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    let mut stored = rows("SELECT json_array(id,position,duration,updated_at,json(context)) FROM progress ORDER BY profile_id,type,id");
    stored.extend(rows("SELECT json_array(id,count) FROM engine_watch_counts ORDER BY profile_id,type,id"));
    stored.extend(rows("SELECT json_array(identity_scope,identity_id,updated_at_millis,json(value)) FROM engine_scoped_records WHERE record_kind='playback' ORDER BY identity_scope,identity_id"));
    stored
}

async fn shown(app: &App) -> Value {
    let bootstrap = call(app, "GET", "/api/bootstrap", Value::Null).await;
    json!({
        "entries": entries(app).await,
        "row": continue_row(&bootstrap["home"]),
        "history": call(app, "GET", "/api/profiles/1/history", Value::Null).await,
    })
}

#[tokio::test]
async fn a_short_open_changes_nothing_about_a_finished_title() {
    for scoped in [true, false] {
        for (title, number) in [("an episode with a next one", 1), ("a finale", 3), ("a film", 0)] {
            let show = show(season(3)).await;
            let app = &show.app;
            let card = if number == 0 { held(film(app, "tt200").await, scoped) } else { chapter(app, scoped, 1, number).await };
            finish(app, &card).await;
            releases::wait(app, 1).await;
            pass(app, 2 * DAY);
            finish(app, &episode(app, 1, "tt300", 1, 1).await).await;
            releases::wait(app, 1).await;
            pass(app, DAY);
            let (kept, visible) = (stored(app), shown(app).await);
            for (position, duration) in [(1, 100_000), (4_999, 100_000), (4_999, 0), (95_000, 0)] {
                let context = format!("scoped={scoped}, {title}, {position} of {duration}");
                play_for(app, &card, position, duration, false, 0).await;
                releases::wait(app, 1).await;
                assert_eq!(stored(app), kept, "{context}");
                assert_eq!(shown(app).await, visible, "{context}");
            }
            let entries = visible["entries"].as_array().unwrap();
            assert_eq!(entries.len(), if number == 0 { 1 } else { 2 }, "scoped={scoped}, {title}: {visible}");
            assert_eq!(entries[0]["card"]["identity"]["id"], "tt300:1:2", "scoped={scoped}, {title}: {visible}");
            let history = visible["history"].as_array().unwrap();
            assert!(history.len() == 2 && history.iter().all(|item| item["watched"] == true), "scoped={scoped}, {title}: {visible}");
        }
    }
}

#[tokio::test]
async fn a_rewatch_begins_at_five_percent_of_the_length() {
    let show = show(season(3)).await;
    let app = &show.app;
    let mut cases = Vec::new();
    for scoped in [true, false] {
        for number in [1, 3, 0] {
            for position in [5_000, 5_001, 50_000] {
                let title = format!("tt9{:03}", cases.len());
                let card = if number == 0 { film(app, &title).await } else { episode(app, 1, &title, 1, number).await };
                let card = held(card, scoped);
                finish(app, &card).await;
                cases.push((format!("scoped={scoped}, title {number}, {position}"), card, position));
            }
        }
    }
    releases::wait(app, 1).await;
    pass(app, 6 * MINUTE);
    for (_, card, position) in &cases {
        play(app, card, *position, false).await;
    }
    let entries = all(app, "continue").await;
    assert_eq!(entries.len(), cases.len(), "{entries:?}");
    for (context, card, position) in &cases {
        let entry = entries.iter().find(|entry| entry["card"]["identity"] == card["identity"]).unwrap_or_else(|| panic!("{context}: {entries:?}"));
        assert_eq!(entry["status"], "Resume", "{context}: {entry}");
        assert_eq!(entry["record"]["position_millis"], *position, "{context}: {entry}");
    }
}

#[tokio::test]
async fn a_short_open_that_goes_on_becomes_a_rewatch_and_stays_one() {
    for scoped in [true, false] {
        let show = show(season(3)).await;
        let app = &show.app;
        let context = format!("scoped={scoped}");
        let card = chapter(app, scoped, 1, 1).await;
        finish(app, &card).await;
        releases::wait(app, 1).await;
        pass(app, 6 * MINUTE);
        play(app, &card, 3_000, false).await;
        assert_continues_with(app, "tt100:1:2", &context).await;
        play(app, &card, 6_000, false).await;
        assert_resumes(app, "tt100:1:1", 6_000, &context).await;
        play(app, &card, 2_000, false).await;
        assert_resumes(app, "tt100:1:1", 2_000, &context).await;
        finish(app, &card).await;
        play(app, &card, 2_000, false).await;
        assert_continues_with(app, "tt100:1:2", &context).await;
    }
}

#[tokio::test]
async fn a_title_that_is_not_finished_shows_up_after_a_short_open() {
    for scoped in [true, false] {
        let show = show(season(3)).await;
        let app = &show.app;
        let card = chapter(app, scoped, 1, 1).await;
        play(app, &card, 1_000, false).await;
        assert_resumes(app, "tt100:1:1", 1_000, &format!("scoped={scoped}, first open")).await;
        finish(app, &card).await;
        releases::wait(app, 1).await;
        assert_continues_with(app, "tt100:1:2", &format!("scoped={scoped}, finished")).await;
        call(
            app,
            "PUT",
            "/api/profiles/1/progress/correct",
            json!({"id":"tt100:1:1","type":"series","name":"Fixture Show","series_id":"tt100","season":1,"episode":1,"action":"unwatched"}),
        )
        .await;
        let history = shown(app).await["history"].clone();
        assert!(history.as_array().unwrap().iter().all(|item| item["watched"] != true), "scoped={scoped}: {history}");
        play(app, &card, 1_000, false).await;
        assert_resumes(app, "tt100:1:1", 1_000, &format!("scoped={scoped}, marked unwatched")).await;
    }
}

#[tokio::test]
async fn a_finish_and_a_later_short_open_settle_alike_in_either_order_and_across_stores() {
    let start = now();
    let (finished_at, opened_at) = (start - 60 * MINUTE, start - 30 * MINUTE);
    let show = show(season(3)).await;
    let app = &show.app;
    let mut cases = Vec::new();
    for (finish_scoped, open_scoped) in [(true, true), (true, false), (false, true), (false, false)] {
        for ended in [true, false] {
            for finish_first in [true, false] {
                for (position, duration) in [(3_000, 100_000), (3_000, 0), (95_000, 0)] {
                    let title = format!("tt9{:03}", cases.len());
                    let card = episode(app, 1, &title, 1, 1).await;
                    for finishes in [finish_first, !finish_first] {
                        if finishes {
                            play_for(app, &held(card.clone(), finish_scoped), if ended { 100_000 } else { 95_000 }, 100_000, ended, finished_at).await;
                        } else {
                            play_for(app, &held(card.clone(), open_scoped), position, duration, false, opened_at).await;
                        }
                    }
                    let context = format!("finish scoped={finish_scoped} ended={ended}, open scoped={open_scoped}, finish first={finish_first}, {position} of {duration}");
                    cases.push((context, title, finish_scoped && open_scoped));
                }
            }
        }
    }
    releases::wait(app, 1).await;
    let (entries, history) = (all(app, "continue").await, all(app, "history").await);
    assert_eq!((entries.len(), history.len()), (cases.len(), cases.len()), "{entries:?}");
    for (context, title, same_scoped_store) in cases {
        let entry = entries.iter().find(|entry| entry["card"]["parent_identity"]["id"] == title).unwrap_or_else(|| panic!("{context}: {entries:?}"));
        assert_eq!(entry["status"], "Next", "{context}: {entry}");
        assert_eq!(entry["card"]["identity"]["id"], format!("{title}:1:2"), "{context}: {entry}");
        if same_scoped_store {
            assert_eq!(entry["record"]["updated_at_millis"], finished_at, "{context}: {entry}");
        }
        let watch = history.iter().find(|item| item["card"]["identity"]["id"] == format!("{title}:1:1")).unwrap_or_else(|| panic!("{context}: {history:?}"));
        assert_eq!((&watch["watched"], &watch["resume_active"]), (&json!(true), &json!(false)), "{context}: {watch}");
    }
}

#[tokio::test]
async fn a_late_finish_never_replaces_a_rewatch_or_a_mark_as_unwatched() {
    for scoped in [true, false] {
        let start = now();
        let finished_at = start - 60 * MINUTE;
        let show = show(season(3)).await;
        let app = &show.app;
        let card = chapter(app, scoped, 1, 1).await;
        play_for(app, &card, 50_000, 100_000, false, start - 30 * MINUTE).await;
        play_for(app, &card, 100_000, 100_000, true, finished_at).await;
        assert_resumes(app, "tt100:1:1", 50_000, &format!("scoped={scoped}, a rewatch")).await;
        call(
            app,
            "PUT",
            "/api/profiles/1/progress/correct",
            json!({"id":"tt100:1:1","type":"series","name":"Fixture Show","series_id":"tt100","season":1,"episode":1,"action":"unwatched"}),
        )
        .await;
        pass(app, 20 * MINUTE);
        play_for(app, &card, 3_000, 100_000, false, start - 10 * MINUTE).await;
        play_for(app, &card, 100_000, 100_000, true, finished_at).await;
        assert_resumes(app, "tt100:1:1", 3_000, &format!("scoped={scoped}, marked unwatched")).await;
    }
}

#[derive(Clone, Copy, Debug)]
struct Event {
    number: u32,
    position: u64,
    minutes_ago: u64,
}

fn orders(count: usize) -> Vec<Vec<usize>> {
    if count == 0 {
        return vec![vec![]];
    }
    orders(count - 1)
        .into_iter()
        .flat_map(|order| {
            (0..count).map(move |at| {
                let mut order = order.clone();
                order.insert(at, count - 1);
                order
            })
        })
        .collect()
}

#[tokio::test]
async fn late_writes_settle_alike_in_any_order_and_across_stores() {
    let start = now();
    let show = show(season(3)).await;
    let app = &show.app;
    let event = |number, position, minutes_ago| Event { number, position, minutes_ago };
    let stories = [
        ("finished, then watched again", vec![event(1, 100_000, 60), event(1, 50_000, 40)], ("Resume", 1, 50_000)),
        ("watched on", vec![event(1, 10_000, 60), event(1, 50_000, 40)], ("Resume", 1, 50_000)),
        ("watched to the end", vec![event(1, 50_000, 60), event(1, 100_000, 40)], ("Next", 2, 100_000)),
        ("on to the next one", vec![event(1, 100_000, 60), event(2, 50_000, 40)], ("Resume", 2, 50_000)),
        ("all of it", vec![event(1, 10_000, 60), event(1, 100_000, 40), event(1, 30_000, 20)], ("Resume", 1, 30_000)),
    ];
    let mut cases = Vec::new();
    for (story, events, expected) in &stories {
        for order in orders(events.len()) {
            for stores in 0..1 << events.len() {
                let title = format!("tt9{:03}", cases.len());
                let mut context = story.to_string();
                for at in &order {
                    let event = events[*at];
                    let scoped = stores >> at & 1 == 1;
                    context += &format!(", {event:?} scoped={scoped}");
                    let card = held(episode(app, 1, &title, 1, event.number).await, scoped);
                    play_for(app, &card, event.position, 100_000, event.position == 100_000, start - event.minutes_ago * MINUTE).await;
                }
                cases.push((context, title, *expected));
            }
        }
    }
    releases::wait(app, 1).await;
    let entries = all(app, "continue").await;
    let wrong = cases
        .iter()
        .filter_map(|(context, title, (status, number, position))| {
            let entry = entries.iter().find(|entry| entry["card"]["parent_identity"]["id"] == *title)?;
            let right = entry["status"] == *status
                && entry["card"]["identity"]["id"] == format!("{title}:1:{number}")
                && entry["record"]["position_millis"] == *position;
            (!right).then(|| format!("{context}: {} {} {}", entry["status"], entry["card"]["identity"]["id"], entry["record"]["position_millis"]))
        })
        .collect::<Vec<_>>();
    assert_eq!(entries.len(), cases.len());
    assert!(wrong.is_empty(), "{} of {}\n{}", wrong.len(), cases.len(), wrong.join("\n"));
}

#[tokio::test]
async fn a_late_finish_behind_a_rewatch_still_counts_as_one_watch() {
    for (first, second) in [(true, true), (true, false), (false, true), (false, false)] {
        for ended in [true, false] {
            let start = now();
            let show = show(season(3)).await;
            let app = &show.app;
            let card = episode(app, 1, "tt100", 1, 1).await;
            play_for(app, &held(card.clone(), first), 50_000, 100_000, false, start - 30 * MINUTE).await;
            for _ in 0..2 {
                play_for(app, &held(card.clone(), second), if ended { 100_000 } else { 95_000 }, 100_000, ended, start - 60 * MINUTE).await;
            }
            let context = format!("rewatch scoped={first}, finish scoped={second} ended={ended}");
            assert_resumes(app, "tt100:1:1", 50_000, &context).await;
            let watches: i64 = app
                .db
                .lock()
                .unwrap()
                .query_row("SELECT COALESCE((SELECT SUM(count) FROM engine_watch_counts),0)+COALESCE((SELECT SUM(json_extract(value,'$.times_watched')) FROM engine_scoped_records WHERE record_kind='playback'),0)", [], |r| r.get(0))
                .unwrap();
            assert_eq!(watches, 1, "{context}");
        }
    }
}

#[tokio::test]
async fn another_source_with_the_same_id_is_not_finished_with_it() {
    let show = show(season(3)).await;
    let app = &show.app;
    finish(app, &episode(app, 1, "opaque", 1, 1).await).await;
    releases::wait(app, 1).await;
    pass(app, 6 * MINUTE);
    let other = episode(app, 2, "opaque", 1, 1).await;
    play(app, &other, 1_000, false).await;
    let entries = entries(app).await;
    let resumed = entries.iter().find(|entry| entry["status"] == "Resume").unwrap_or_else(|| panic!("{entries:?}"));
    assert_eq!(resumed["card"]["metadata_origin"], other["metadata_origin"], "{entries:?}");
}

#[tokio::test]
async fn the_next_episode_card_still_hides_its_series_days_later() {
    let show = show(season(3)).await;
    let app = &show.app;
    finish(app, &chapter(app, true, 1, 1).await).await;
    releases::wait(app, 1).await;
    pass(app, 3 * DAY);
    let card = entries(app).await[0]["card"].clone();
    assert_eq!(card["identity"]["id"], "tt100:1:2");
    let mut input = json!({"identity":card["identity"],"parent_identity":card["parent_identity"],"metadata_origin":card["metadata_origin"],"card":card,"hidden":true});
    call(app, "PUT", "/api/profiles/1/continue/visibility", input.clone()).await;
    assert!(entries(app).await.is_empty());
    input["hidden"] = json!(false);
    call(app, "PUT", "/api/profiles/1/continue/visibility", input).await;
    assert_continues_with(app, "tt100:1:2", "shown again").await;
}

#[tokio::test]
async fn two_sources_with_the_same_series_id_each_keep_their_own_next_episode() {
    let show = show(season(3)).await;
    let app = &show.app;
    for (addon, number) in [(1, 1), (2, 2)] {
        finish(app, &episode(app, addon, "opaque", 1, number).await).await;
    }
    releases::wait(app, 1).await;
    pass(app, 6 * MINUTE);
    let entries = entries(app).await;
    let offered = entries
        .iter()
        .map(|entry| {
            assert_eq!(entry["status"], "Next", "{entry}");
            assert_eq!(entry["card"]["metadata_origin"], entry["record"]["metadata_origin"], "{entry}");
            entry["card"]["identity"]["id"].as_str().unwrap()
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(offered, ["opaque:1:2", "opaque:1:3"].into(), "{entries:?}");
}

#[tokio::test]
async fn an_episode_marked_watched_gives_way_to_the_next_one() {
    let show = show(season(3)).await;
    let app = &show.app;
    call(
        app,
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id":"tt100:1:1","type":"series","name":"Fixture Show","series_id":"tt100","season":1,"episode":1,"duration":100,"action":"watched"}),
    )
    .await;
    releases::wait(app, 1).await;
    pass(app, 6 * MINUTE);
    assert_continues_with(app, "tt100:1:2", "one episode").await;
    call(
        app,
        "PUT",
        "/api/profiles/1/progress/correct",
        json!({"id":"tt100","type":"series","name":"Fixture Show","series_id":"tt100","action":"watched","episodes":[{"id":"tt100:1:2","season":1,"episode":2,"duration":100}]}),
    )
    .await;
    releases::wait(app, 1).await;
    pass(app, 6 * MINUTE);
    assert_continues_with(app, "tt100:1:3", "a batch").await;
}

async fn kids_profile(app: &App) -> i64 {
    let kids = call(app, "POST", "/api/profiles", json!({"name":"Kids"})).await["id"].as_str().unwrap().to_owned();
    call(app, "PUT", "/api/parent/pin", json!({"pin":"7248"})).await;
    call(app, "PUT", &format!("/api/profiles/{kids}/kids"), json!({"enabled":true,"max_age":12,"series_rating":"TV-PG"})).await;
    call(app, "PUT", &format!("/api/profiles/{kids}/pin"), json!({"pin":"4821"})).await;
    call(app, "POST", "/api/auth/profile", json!({"profile_id":kids})).await;
    let profile = viewer(app);
    assert_eq!(profile.to_string(), kids);
    profile
}

#[tokio::test]
async fn a_locked_kids_profile_only_continues_with_permitted_episodes() {
    let show = show(season(4)).await;
    let app = &show.app;
    show.mature.store(3, Ordering::SeqCst);
    let first = episode(app, 1, "tt100", 1, 1).await;
    let second = episode(app, 1, "tt100", 1, 2).await;
    let profile = kids_profile(app).await;

    finish(app, &first).await;
    releases::wait(app, profile).await;
    pass(app, 6 * MINUTE);
    assert_continues_with(app, "tt100:1:2", "permitted").await;
    let (status, _) = request(app, "member-token-1", "GET", "/api/profiles/1/continue", Value::Null).await;
    assert_ne!(status, StatusCode::OK);

    finish(app, &second).await;
    releases::wait(app, profile).await;
    pass(app, 6 * MINUTE);
    let entry = assert_offers_nothing(app, "tt100:1:2", "Unavailable", "above the ceiling").await;
    assert!(!entry.to_string().contains("tt100:1:3"), "{entry}");
}

fn removal(card: &Value, origin: bool) -> Value {
    let mut input = json!({"identity":card["identity"],"parent_identity":card["parent_identity"],"hidden":true});
    if origin && !card["metadata_origin"].is_null() {
        input["metadata_origin"] = card["metadata_origin"].clone();
        input["card"] = card.clone();
    }
    input
}

#[tokio::test]
async fn every_entry_can_be_removed_and_brought_back_whichever_store_holds_it() {
    let show = show(season(3)).await;
    let app = &show.app;
    let mut cases = Vec::new();
    for store in ["scoped", "progress", "both"] {
        for (state, number, status) in [("resume", 1, "Resume"), ("next", 1, "Next"), ("finale", 3, "CaughtUp"), ("film", 0, "Resume")] {
            for origin in [true, false] {
                let title = format!("tt9{:03}", cases.len());
                let card = if number == 0 { film(app, &title).await } else { episode(app, 1, &title, 1, number).await };
                for scoped in [false, true] {
                    if store == "both" || scoped == (store == "scoped") {
                        let card = held(card.clone(), scoped);
                        if status == "Resume" { play(app, &card, 50_000, false).await } else { finish(app, &card).await }
                    }
                }
                cases.push((format!("{store}, {state}, origin sent={origin}"), title, status, origin));
            }
        }
    }
    releases::wait(app, 1).await;
    pass(app, 3 * DAY);
    let mut wrong = Vec::new();
    for (context, title, status, origin) in cases {
        let find = |entries: Vec<Value>| entries.into_iter().find(|entry| {
            entry["card"]["identity"]["id"] == title || entry["card"]["parent_identity"]["id"] == title
        });
        let Some(entry) = find(all(app, "continue").await) else {
            wrong.push(format!("{context}: no entry to remove"));
            continue;
        };
        assert_eq!(entry["status"], status, "{context}: {entry}");
        let (code, receipt) = request(app, "member-token-1", "PUT", "/api/profiles/1/continue/visibility", removal(&entry["card"], origin)).await;
        if code != StatusCode::OK {
            wrong.push(format!("{context}: remove answers {code} {receipt}"));
            continue;
        }
        if receipt["identity"]["id"] != title { wrong.push(format!("{context}: removed {receipt}")); }
        if find(all(app, "continue").await).is_some() { wrong.push(format!("{context}: still shown")); }
        let (code, body) = request(app, "member-token-1", "PUT", "/api/profiles/1/continue/visibility", json!({"identity":receipt["identity"],"hidden":false})).await;
        if code != StatusCode::OK {
            wrong.push(format!("{context}: undo answers {code} {body}"));
            continue;
        }
        match find(all(app, "continue").await) {
            Some(back) if back["card"]["identity"] == entry["card"]["identity"] => {}
            other => wrong.push(format!("{context}: after undo {other:?}")),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

async fn mark_unwatched(app: &App, card: &Value) {
    let identity = &card["identity"];
    let mut item = json!({"id":identity["id"],"type":identity["kind"],"name":"Fixture Show","action":"unwatched"});
    if !card["parent_identity"].is_null() {
        item["series_id"] = card["parent_identity"]["id"].clone();
        item["season"] = identity["episode"]["season"].clone();
        item["episode"] = identity["episode"]["episode"].clone();
    }
    call(app, "PUT", "/api/profiles/1/progress/correct", item).await;
}

#[tokio::test]
async fn a_finish_from_before_a_mark_as_unwatched_changes_nothing() {
    let start = now();
    let finished_at = start - 60 * MINUTE;
    let mut wrong = Vec::new();
    for reopened in [false, true] {
        for finish_scoped in [true, false] {
            for late_scoped in [true, false] {
                for (title, number) in [("an episode", 1), ("a film", 0)] {
                    let show = show(season(3)).await;
                    let app = &show.app;
                    let context = format!("{title}, finish scoped={finish_scoped}, late finish scoped={late_scoped}, reopened={reopened}");
                    let card = if number == 0 { film(app, "tt200").await } else { episode(app, 1, "tt100", 1, number).await };
                    play_for(app, &held(card.clone(), finish_scoped), 100_000, 100_000, true, 0).await;
                    releases::wait(app, 1).await;
                    mark_unwatched(app, &card).await;
                    if reopened {
                        play(app, &held(card.clone(), finish_scoped), 3_000, false).await;
                    }
                    releases::wait(app, 1).await;
                    let (kept, visible) = (stored(app), shown(app).await);
                    assert!(visible["history"].as_array().unwrap().iter().all(|item| item["watched"] != true), "{context}: {visible}");
                    for ended in [true, false] {
                        play_for(app, &held(card.clone(), late_scoped), 95_000, 100_000, ended, finished_at).await;
                        releases::wait(app, 1).await;
                        if stored(app) != kept { wrong.push(format!("{context}, ended={ended}: stored {:?} instead of {kept:?}", stored(app))); }
                        if shown(app).await != visible { wrong.push(format!("{context}, ended={ended}: shown {}", shown(app).await)); }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn a_finish_after_a_mark_as_unwatched_counts() {
    for scoped in [true, false] {
        let show = show(season(3)).await;
        let app = &show.app;
        let context = format!("scoped={scoped}");
        let card = chapter(app, scoped, 1, 1).await;
        finish(app, &card).await;
        mark_unwatched(app, &card).await;
        pass(app, 60 * MINUTE);
        play_for(app, &card, 100_000, 100_000, true, now() - 30 * MINUTE).await;
        releases::wait(app, 1).await;
        assert_continues_with(app, "tt100:1:2", &context).await;
    }
}

#[tokio::test]
async fn an_older_finish_completes_a_title_that_was_never_marked() {
    for scoped in [true, false] {
        let show = show(season(3)).await;
        let app = &show.app;
        let card = chapter(app, scoped, 1, 1).await;
        play(app, &card, 3_000, false).await;
        play_for(app, &card, 100_000, 100_000, true, now() - 60 * MINUTE).await;
        releases::wait(app, 1).await;
        assert_continues_with(app, "tt100:1:2", &format!("scoped={scoped}")).await;
    }
}

async fn set_hidden(app: &App, input: Value) -> Value {
    call(app, "PUT", "/api/profiles/1/continue/visibility", input).await
}

#[tokio::test]
async fn a_removed_series_returns_from_either_store_when_its_next_episode_is_played() {
    for scoped in [true, false] {
        let show = show(season(2)).await;
        let app = &show.app;
        let context = format!("scoped={scoped}");
        finish(app, &chapter(app, false, 1, 1).await).await;
        releases::wait(app, 1).await;
        let entry = entries(app).await[0].clone();
        set_hidden(app, removal(&entry["card"], true)).await;
        assert!(entries(app).await.is_empty(), "{context}");
        play(app, &chapter(app, scoped, 1, 2).await, 50_000, false).await;
        assert_resumes(app, "tt100:1:2", 50_000, &context).await;
        finish(app, &chapter(app, scoped, 1, 2).await).await;
        releases::wait(app, 1).await;
        assert_offers_nothing(app, "tt100:1:2", "CaughtUp", &context).await;
        pass(app, DAY);
        show.episodes.lock().unwrap().push((1, 3, now() - 60 * MINUTE));
        app.addons.forget_responses();
        for _ in 0..2 {
            call(app, "GET", "/api/profiles/1/home", Value::Null).await;
            releases::wait(app, 1).await;
        }
        assert_continues_with(app, "tt100:1:3", &context).await;
        play(app, &chapter(app, true, 1, 3).await, 50_000, false).await;
        assert_resumes(app, "tt100:1:3", 50_000, &context).await;
    }
}

const STORES: [(&str, bool); 3] = [("tt100", false), ("tt100", true), ("opaque", true)];

async fn load_home(app: &App) {
    app.addons.forget_responses();
    for _ in 0..2 {
        call(app, "GET", "/api/bootstrap", Value::Null).await;
        releases::wait(app, viewer(app)).await;
    }
}

fn removals(app: &App) -> i64 {
    app.db
        .lock()
        .unwrap()
        .query_row("SELECT (SELECT COUNT(*) FROM queue_hidden)+(SELECT COUNT(*) FROM engine_scoped_queue_hidden)", [], |r| r.get(0))
        .unwrap()
}

async fn order(app: &App) -> Vec<String> {
    entries(app)
        .await
        .iter()
        .map(|entry| entry["card"]["identity"]["id"].as_str().unwrap().to_owned())
        .collect()
}

async fn removed_after_the_first_chapter(show: &Show, series: &str, scoped: bool) {
    let app = &show.app;
    finish(app, &held(episode(app, 1, series, 1, 1).await, scoped)).await;
    releases::wait(app, 1).await;
    pass(app, 6 * DAY);
    let entries = entries(app).await;
    assert_eq!(entries.len(), 1, "{series} scoped={scoped}: {entries:?}");
    set_hidden(app, removal(&entries[0]["card"], true)).await;
}

#[tokio::test]
async fn a_removed_series_returns_for_an_episode_released_since_whichever_store_holds_it() {
    for (series, scoped) in STORES {
        let show = show(season(2)).await;
        let app = &show.app;
        let context = format!("{series} scoped={scoped}");
        finish(app, &held(episode(app, 1, series, 1, 2).await, scoped)).await;
        releases::wait(app, 1).await;
        set_hidden(app, removal(&entries(app).await[0]["card"], true)).await;
        pass(app, DAY);
        load_home(app).await;
        assert!(entries(app).await.is_empty(), "{context}");
        pass(app, DAY);
        show.episodes.lock().unwrap().push((1, 3, now() - 60 * MINUTE));
        load_home(app).await;
        assert_continues_with(app, &format!("{series}:1:3"), &context).await;
        let badges = entries(app).await[0]["card"]["badges"].clone();
        assert!(badges.as_array().unwrap().contains(&json!("+1")), "{context}: {badges}");
        assert_eq!(removals(app), 0, "{context}");
        let third = held(episode(app, 1, series, 1, 3).await, scoped);
        play(app, &third, 50_000, false).await;
        assert_resumes(app, &format!("{series}:1:3"), 50_000, &context).await;
        finish(app, &third).await;
        releases::wait(app, 1).await;
        assert_offers_nothing(app, &format!("{series}:1:3"), "CaughtUp", &context).await;
    }
}

#[tokio::test]
async fn a_series_removed_in_the_middle_of_an_episode_stays_removed_until_it_is_played_again() {
    let mut wrong = Vec::new();
    for (series, finished_scoped, paused_scoped) in [
        ("tt100", false, false),
        ("tt100", true, true),
        ("tt100", false, true),
        ("tt100", true, false),
        ("opaque", true, true),
    ] {
        let show = show(season(2)).await;
        let app = &show.app;
        finish(app, &held(episode(app, 1, series, 1, 1).await, finished_scoped)).await;
        releases::wait(app, 1).await;
        pass(app, DAY);
        let second = held(episode(app, 1, series, 1, 2).await, paused_scoped);
        play(app, &second, 50_000, false).await;
        releases::wait(app, 1).await;
        assert_resumes(app, &format!("{series}:1:2"), 50_000, series).await;
        set_hidden(app, removal(&entries(app).await[0]["card"], true)).await;
        let mut check = |step: &str, entries: Vec<Value>, expected: &[(u32, &str)]| {
            let offered = entries.iter().map(|entry| (entry["card"]["identity"]["id"].clone(), entry["status"].clone())).collect::<Vec<_>>();
            let expected = expected.iter().map(|(number, status)| (json!(format!("{series}:1:{number}")), json!(status))).collect::<Vec<_>>();
            if offered != expected {
                wrong.push(format!("{series}, first scoped={finished_scoped}, paused scoped={paused_scoped}, {step}: {offered:?}"));
            }
        };
        check("removed", entries(app).await, &[]);
        pass(app, 2 * DAY);
        show.episodes.lock().unwrap().push((1, 3, now() - 60 * MINUTE));
        load_home(app).await;
        check("a new episode is out", entries(app).await, &[]);
        pass(app, DAY);
        load_home(app).await;
        check("a day later", entries(app).await, &[]);
        play(app, &second, 60_000, false).await;
        load_home(app).await;
        check("played again", entries(app).await, &[(2, "Resume")]);
        finish(app, &second).await;
        load_home(app).await;
        check("finished", entries(app).await, &[(3, "Next")]);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn a_film_finished_in_either_store_is_no_longer_offered_from_the_other() {
    let mut wrong = Vec::new();
    for (paused_scoped, finished_scoped) in [(true, false), (false, true), (true, true), (false, false)] {
        let show = show(season(1)).await;
        let app = &show.app;
        let card = film(app, "tt200").await;
        for (position, ended, offered) in [(50_000, false, 1), (100_000, true, 0), (40_000, false, 1)] {
            play(app, &held(card.clone(), if ended { finished_scoped } else { paused_scoped }), position, ended).await;
            let entries = entries(app).await;
            if entries.len() != offered || entries.iter().any(|entry| entry["record"]["position_millis"] != position) {
                wrong.push(format!("paused scoped={paused_scoped}, finished scoped={finished_scoped}, {position}: {entries:?}"));
            }
            pass(app, 60 * MINUTE);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn a_returned_series_stands_at_that_release_until_it_is_watched_again() {
    for (series, scoped) in STORES {
        let start = now();
        let show = show(vec![(1, 1, start - 30 * DAY), (1, 2, start - 20 * DAY), (1, 3, start - 19 * DAY), (1, 4, start - 2 * DAY)]).await;
        let app = &show.app;
        let context = format!("{series} scoped={scoped}");
        let (earlier, later) = (film(app, "tt200").await, film(app, "tt300").await);
        removed_after_the_first_chapter(&show, series, scoped).await;
        pass(app, DAY);
        play(app, &earlier, 50_000, false).await;
        pass(app, 2 * DAY);
        play(app, &later, 50_000, false).await;
        pass(app, DAY);
        let next = format!("{series}:1:2");
        assert_eq!(order(app).await, ["tt300", next.as_str(), "tt200"], "{context}");
        load_home(app).await;
        assert_eq!(removals(app), 0, "{context}");
        assert_eq!(order(app).await, ["tt300", next.as_str(), "tt200"], "{context}, for good");

        finish(app, &held(episode(app, 1, series, 1, 2).await, scoped)).await;
        releases::wait(app, 1).await;
        pass(app, DAY / 4);
        play(app, &later, 50_000, false).await;
        pass(app, DAY * 9 / 4);
        assert_eq!(order(app).await, ["tt300", format!("{series}:1:3").as_str(), "tt200"], "{context}, watched again");
    }
}

#[tokio::test]
async fn removing_a_returned_series_again_waits_for_a_newer_release() {
    for (series, scoped) in STORES {
        for settled in [false, true] {
            let start = now();
            let show = show(vec![(1, 1, start - 30 * DAY), (1, 2, start - 20 * DAY), (1, 3, start - 2 * DAY)]).await;
            let app = &show.app;
            let context = format!("{series} scoped={scoped} settled={settled}");
            removed_after_the_first_chapter(&show, series, scoped).await;
            pass(app, 4 * DAY);
            if settled {
                load_home(app).await;
            }
            assert_eq!(removals(app) == 0, settled, "{context}");
            let page = call(app, "GET", "/api/profiles/1/continue", Value::Null).await;
            assert_eq!(page["entries"][0]["card"]["identity"]["id"], format!("{series}:1:2"), "{context}: {page}");
            let receipt = set_hidden(app, removal(&page["entries"][0]["card"], true)).await;
            assert!(receipt["revision"].as_u64() > page["revision"].as_u64(), "{context}: {receipt}");
            for elapsed in [0, DAY] {
                pass(app, elapsed);
                load_home(app).await;
                assert!(entries(app).await.is_empty(), "{context}");
            }
            pass(app, DAY);
            show.episodes.lock().unwrap().push((1, 4, now() - 60 * MINUTE));
            load_home(app).await;
            assert_continues_with(app, &format!("{series}:1:2"), &context).await;
        }
    }
}

#[tokio::test]
async fn a_removal_without_a_time_counts_from_the_start_that_finds_it() {
    for (series, known) in [("opaque", false), ("tt100", true)] {
        let start = now();
        let show = show(vec![(1, 1, start - 30 * DAY), (1, 2, start - 20 * DAY), (1, 3, start - 2 * DAY)]).await;
        let app = &show.app;
        removed_after_the_first_chapter(&show, series, true).await;
        pass(app, 4 * DAY);
        {
            let db = app.db.lock().unwrap();
            db.execute("DELETE FROM engine_scoped_queue_hidden_times", []).unwrap();
            crate::engine_v3::scoped_library::init(&db).unwrap();
        }
        load_home(app).await;
        assert_eq!(entries(app).await.len(), usize::from(known), "{series}");
        pass(app, DAY);
        show.episodes.lock().unwrap().push((1, 4, now() - 60 * MINUTE));
        load_home(app).await;
        assert_continues_with(app, &format!("{series}:1:2"), series).await;
    }
}

#[tokio::test]
async fn a_removed_series_returns_to_a_kids_profile_only_for_an_episode_within_its_ceiling() {
    for title in ["tt100", "opaque"] {
        for mature in [false, true] {
            let mut episodes = season(2);
            episodes.push((1, 3, now() + 60 * MINUTE));
            let show = show(episodes).await;
            let app = &show.app;
            show.mature.store(if mature { 3 } else { 0 }, Ordering::SeqCst);
            let second = episode(app, 1, title, 1, 2).await;
            let mut rated = url::form_urlencoded::Serializer::new(String::new());
            rated.append_pair("metadata_origin", &second["metadata_origin"].to_string());
            call(app, "GET", &format!("/api/meta/series/{title}?{}", rated.finish()), Value::Null).await;
            let profile = kids_profile(app).await;
            finish(app, &second).await;
            releases::wait(app, profile).await;
            let card = entries(app).await[0]["card"].clone();
            call(app, "PUT", &format!("/api/profiles/{profile}/continue/visibility"), removal(&card, true)).await;
            pass(app, DAY);
            show.episodes.lock().unwrap()[2].2 = now() - 60 * MINUTE;
            load_home(app).await;
            let shown = entries(app).await;
            assert_eq!(shown.is_empty(), mature, "{title}, mature={mature}: {shown:?}");
        }
    }
}

#[tokio::test]
async fn undo_brings_back_the_private_series_that_was_removed_last() {
    let show = show(season(3)).await;
    let app = &show.app;
    let mut cards = Vec::new();
    for addon in [1, 2] {
        let card = episode(app, addon, "opaque", 1, 1).await;
        play(app, &card, 50_000, false).await;
        cards.push(card);
    }
    play(app, &legacy(&cards[0]), 50_000, false).await;
    assert_eq!(entries(app).await.len(), 3);
    for card in &cards {
        let receipt = set_hidden(app, removal(card, true)).await;
        assert_eq!(receipt["identity"]["id"], "opaque");
    }
    let shown = |entries: Vec<Value>| entries.into_iter().map(|entry| entry["card"]["metadata_origin"].clone()).collect::<Vec<_>>();
    assert_eq!(shown(entries(app).await), [Value::Null]);
    set_hidden(app, json!({"identity":cards[1]["parent_identity"],"hidden":false})).await;
    let back = shown(entries(app).await);
    assert_eq!(back.len(), 2, "{back:?}");
    assert!(back.contains(&cards[1]["metadata_origin"]), "{back:?}");
    for card in [&cards[1], &cards[0]] {
        pass(app, MINUTE);
        set_hidden(app, removal(card, true)).await;
    }
    set_hidden(app, json!({"identity":cards[0]["parent_identity"],"hidden":false})).await;
    let back = shown(entries(app).await);
    assert!(back.contains(&cards[0]["metadata_origin"]), "{back:?}");
}

#[tokio::test]
async fn a_title_without_any_record_cannot_be_removed() {
    let show = show(season(3)).await;
    let app = &show.app;
    finish(app, &episode(app, 1, "tt300", 1, 1).await).await;
    let card = episode(app, 1, "tt100", 1, 2).await;
    for origin in [true, false] {
        let (status, body) = request(app, "member-token-1", "PUT", "/api/profiles/1/continue/visibility", removal(&card, origin)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "origin sent={origin}: {body}");
    }
    let hidden: i64 = app.db.lock().unwrap().query_row("SELECT (SELECT COUNT(*) FROM queue_hidden)+(SELECT COUNT(*) FROM engine_scoped_queue_hidden)", [], |r| r.get(0)).unwrap();
    assert_eq!(hidden, 0);
}
