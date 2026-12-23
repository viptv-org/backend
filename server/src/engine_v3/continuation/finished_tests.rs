use super::*;
use crate::{auth_integration_tests::fixture, test_support::request};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};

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
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    for id in [1, 2] {
        app.db.lock().unwrap().execute("INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(?1,'Metadata',?2,?3,1)",params![id,format!("http://{address}/a/{id}/manifest.json"),json!({"id":format!("metadata{id}"),"name":"Metadata","version":"1","resources":["meta"],"types":["series"]}).to_string()]).unwrap();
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
    let mut record = json!({"identity":card["identity"],"parent_identity":card["parent_identity"],"metadata_origin":card["metadata_origin"],"provider_id":card["provider_id"],"title":"Fixture Show","poster":null,"landscape":null,"position_millis":position,"duration_millis":100_000,"updated_at_millis":0,"completed_at_millis":null,"presentation":card});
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
    db.execute("UPDATE continuation_cache SET updated_at=updated_at-?1", [seconds]).unwrap();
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
    let known = call(app, "GET", &format!("/api/profiles/{profile}/revisions"), Value::Null).await;
    let known = ["configuration", "addons", "policy", "preferences", "profiles"]
        .map(|key| format!("{key}={}", known[key].as_str().unwrap_or_default()))
        .join("&");
    let delta = call(
        app,
        "GET",
        &format!("/api/v4/profiles/{profile}/sync?library=stale&{known}"),
        Value::Null,
    )
    .await;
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

#[tokio::test]
async fn opening_a_finished_episode_for_a_few_seconds_moves_the_entry_back_to_it() {
    for scoped in [true, false] {
        let show = show(season(4)).await;
        let app = &show.app;
        let context = format!("scoped={scoped}");
        let first = chapter(app, scoped, 1, 1).await;
        finish(app, &first).await;
        releases::wait(app, 1).await;
        pass(app, 6 * MINUTE);
        play(app, &first, 5_000, false).await;
        assert_resumes(app, "tt100:1:1", 5_000, &context).await;
    }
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

#[tokio::test]
async fn a_locked_kids_profile_only_continues_with_permitted_episodes() {
    let show = show(season(4)).await;
    let app = &show.app;
    show.mature.store(3, Ordering::SeqCst);
    let first = episode(app, 1, "tt100", 1, 1).await;
    let second = episode(app, 1, "tt100", 1, 2).await;
    let kids = call(app, "POST", "/api/profiles", json!({"name":"Kids"})).await["id"].as_str().unwrap().to_owned();
    call(app, "PUT", "/api/parent/pin", json!({"pin":"7248"})).await;
    call(app, "PUT", &format!("/api/profiles/{kids}/kids"), json!({"enabled":true,"max_age":12,"series_rating":"TV-PG"})).await;
    call(app, "PUT", &format!("/api/profiles/{kids}/pin"), json!({"pin":"4821"})).await;
    call(app, "POST", "/api/auth/profile", json!({"profile_id":kids})).await;
    let profile = viewer(app);
    assert_eq!(profile.to_string(), kids);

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
