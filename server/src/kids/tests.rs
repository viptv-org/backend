use super::*;
use crate::test_support::request;
use axum::{
    extract::Path as AxumPath,
    routing::{any, get},
    Json, Router,
};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

mod simkl_ids;
mod blocked_elsewhere;
mod blocked_versions;
mod kept_answers;
mod later_rating;
mod lower_rating;
mod moved_policy;
mod release_ratings;
mod recommendations;
mod saved_version;

async fn fixture() -> (App, tokio::task::JoinHandle<()>) {
    let mut a = crate::auth_integration_tests::fixture();
    a.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let meta = get(|AxumPath((kind, id)): AxumPath<(String, String)>| async move {
        let id = id.trim_end_matches(".json").to_owned();
        let mut meta = json!({"id":id,"type":kind,"name":format!("Title {id}")});
        match id.as_str() {
            "pg" => meta["certification"] = json!("PG"),
            "pg13" => meta["certification"] = json!("PG-13"),
            "r" => meta["certification"] = json!("R"),
            "adult" => meta["certification"] = json!("NC-17"),
            "conflict" => {
                meta["contentRating"] = json!("TV-Y");
                meta["certification"] = json!("R");
            }
            "anime-r18" => {
                meta["ageRating"] = json!("R18+");
                meta["genres"] = json!(["Animation"]);
            }
            "adult-plus" => meta["certification"] = json!("18+"),
            "mystery" => meta["certification"] = json!("Zz-Restricted"),
            "hentai" => meta["genres"] = json!(["Animation", " HENTAI "]),
            "blank" => meta["certification"] = json!("  "),
            "cartoon" => meta["contentRating"] = json!("TV-Y"),
            "teen-series" => meta["contentRating"] = json!("TV-14"),
            _ => {}
        }
        if id == "cartoon" {
            meta["videos"] = json!([{"id":"cartoon-1","season":1,"episode":1,"title":"One"}]);
        }
        if id == "teen-series" {
            meta["videos"] = json!([{"id":"teen-1","season":1,"episode":1,"title":"One"}]);
        }
        Json(json!({"meta":meta}))
    });
    let metas = get(|AxumPath((kind, _)): AxumPath<(String, String)>| async move {
        let ids: Vec<&str> = if kind == "series" {
            vec!["cartoon", "teen-series"]
        } else {
            vec![
                "pg",
                "pg13",
                "r",
                "adult",
                "unrated",
                "conflict",
                "anime-r18",
                "adult-plus",
                "mystery",
                "hentai",
                "blank",
            ]
        };
        let items = ids
            .into_iter()
            .map(|id| json!({"id":id,"type":kind,"name":format!("Title {id}")}))
            .collect::<Vec<_>>();
        Json(json!({"metas":items}))
    });
    let service = Router::new()
        .route("/", any(|| async { "ok" }))
        .route("/meta/:kind/:id", meta)
        .route("/catalog/:kind/:catalog/:extra", metas.clone())
        .route("/catalog/:kind/:catalog", metas);
    let task = crate::test_support::spawn(async move { axum::serve(listener, service).await.unwrap() });
    {
        let db = a.db.lock().unwrap();
        db.execute("INSERT INTO addons(account_id,name,manifest_url,manifest) VALUES(1,'Fixture',?1,?2)",params![format!("http://{address}/manifest.json"),json!({"id":"fixture","name":"Fixture","resources":["meta","catalog"],"types":["movie","series"],"catalogs":[{"id":"top","type":"movie"},{"id":"top-series","type":"series"}]}).to_string()]).unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&a);
    crate::test_support::send_port_probe(address).await;
    (a, task)
}

async fn catalog(a: &App, kind: &str) -> Vec<Value> {
    let (status, page) = request(
        a,
        "member-token-1",
        "GET",
        &format!("/api/discover?type={kind}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    page["cards"].as_array().unwrap().clone()
}

fn card_of(cards: &[Value], id: &str) -> Value {
    cards
        .iter()
        .find(|card| card["identity"]["id"] == id)
        .unwrap_or_else(|| panic!("catalog serves {id}"))
        .clone()
}

async fn detail(a: &App, kind: &str, card: &Value) -> (StatusCode, Value) {
    let id = card["identity"]["id"].as_str().unwrap();
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("metadata_origin", &card["metadata_origin"].to_string());
    query.append_pair("card", &card.to_string());
    request(
        a,
        "member-token-1",
        "GET",
        &format!("/api/meta/{kind}/{id}?{}", query.finish()),
        Value::Null,
    )
    .await
}

async fn observe(a: &App, kind: &str, cards: &[Value], id: &str) -> Value {
    let card = card_of(cards, id);
    let (status, body) = detail(a, kind, &card).await;
    assert_eq!(status, StatusCode::OK, "observe {kind}/{id}: {body}");
    body["item"].clone()
}

async fn unlock(a: &App) {
    assert_eq!(
        request(
            a,
            "member-token-1",
            "POST",
            "/api/parent/unlock",
            json!({"pin":"7248"})
        )
        .await
        .0,
        StatusCode::OK
    );
}

async fn switch(a: &App, id: &str) {
    let (status, body) = request(
        a,
        "member-token-1",
        "POST",
        "/api/auth/profile",
        json!({"profile_id":id}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "switch to {id}: {body}");
}

async fn leave(a: &App, pin: Option<&str>) -> (StatusCode, Value) {
    let body = match pin {
        Some(pin) => json!({"profile_id":"1","pin":pin}),
        None => json!({"profile_id":"1"}),
    };
    request(a, "member-token-1", "POST", "/api/auth/profile", body).await
}

async fn create_kids(a: &App, policy: Value) -> String {
    let (_, child) = request(
        a,
        "member-token-1",
        "POST",
        "/api/profiles",
        json!({"name":"Kids"}),
    )
    .await;
    let id = child["id"].as_str().unwrap().to_owned();
    assert_eq!(
        request(
            a,
            "member-token-1",
            "PUT",
            "/api/parent/pin",
            json!({"pin":"7248"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let mut body = json!({"enabled":true,"max_age":12});
    for (key, value) in policy.as_object().unwrap() {
        body[key] = value.clone();
    }
    let (status, saved) = request(
        a,
        "member-token-1",
        "PUT",
        &format!("/api/profiles/{id}/kids"),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "enable kids profile: {saved}");
    id
}

async fn policy(a: &App, id: &str, body: Value) -> Value {
    let (status, saved) = request(
        a,
        "member-token-1",
        "PUT",
        &format!("/api/profiles/{id}/kids"),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "save kids policy: {saved}");
    saved
}

async fn catalog_ids(a: &App, kind: &str) -> Vec<String> {
    catalog(a, kind)
        .await
        .iter()
        .map(|card| card["identity"]["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn rating_ceilings_apply_per_kind_and_keep_the_numeric_fallback() {
    let (a, task) = fixture().await;
    let movies = catalog(&a, "movie").await;
    let series = catalog(&a, "series").await;
    for id in ["pg", "pg13", "r", "adult", "unrated", "conflict"] {
        observe(&a, "movie", &movies, id).await;
    }
    for id in ["cartoon", "teen-series"] {
        observe(&a, "series", &series, id).await;
    }
    let id = create_kids(&a, json!({"max_age":17,"movie_rating":"PG","series_rating":"TV-Y"})).await;
    switch(&a, &id).await;
    assert_eq!(catalog_ids(&a, "movie").await, vec!["pg"]);
    assert_eq!(catalog_ids(&a, "series").await, vec!["cartoon"]);
    assert_eq!(
        detail(&a, "movie", &card_of(&movies, "pg13")).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        detail(&a, "movie", &card_of(&movies, "pg")).await.0,
        StatusCode::OK
    );
    unlock(&a).await;
    switch(&a, "1").await;
    let saved = policy(&a, &id, json!({"enabled":true,"max_age":12})).await;
    assert_eq!(saved["movie_rating"], "PG");
    assert_eq!(saved["series_rating"], "TV-Y");
    let saved = policy(
        &a,
        &id,
        json!({"enabled":true,"max_age":17,"movie_rating":"PG-13","series_rating":null}),
    )
    .await;
    assert_eq!(saved["movie_rating"], "PG-13");
    assert_eq!(saved["series_rating"], Value::Null);
    switch(&a, &id).await;
    assert_eq!(catalog_ids(&a, "movie").await, vec!["pg", "pg13"]);
    assert_eq!(
        catalog_ids(&a, "series").await,
        vec!["cartoon", "teen-series"]
    );
    unlock(&a).await;
    switch(&a, "1").await;
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            &format!("/api/profiles/{id}/kids"),
            json!({"enabled":true,"max_age":12,"movie_rating":"PG-15"})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    task.abort();
}

#[tokio::test]
async fn unrated_titles_stay_hidden_until_the_profile_allows_them() {
    let (a, task) = fixture().await;
    let movies = catalog(&a, "movie").await;
    for title in ["pg", "pg13", "r", "adult", "unrated", "conflict"] {
        observe(&a, "movie", &movies, title).await;
    }
    let id = create_kids(&a, json!({"max_age":17,"movie_rating":"R"})).await;
    switch(&a, &id).await;
    assert_eq!(catalog_ids(&a, "movie").await, vec!["pg", "pg13", "r"]);
    for title in ["unrated", "conflict"] {
        assert_eq!(
            detail(&a, "movie", &card_of(&movies, title)).await.0,
            StatusCode::FORBIDDEN
        );
    }
    unlock(&a).await;
    switch(&a, "1").await;
    let saved = policy(&a, &id, json!({"enabled":true,"max_age":17,"allow_unrated":true})).await;
    assert_eq!(saved["allow_unrated"], true);
    switch(&a, &id).await;
    assert_eq!(
        catalog_ids(&a, "movie").await,
        vec!["pg", "pg13", "r", "unrated", "conflict"]
    );
    assert_eq!(
        detail(&a, "movie", &card_of(&movies, "unrated")).await.0,
        StatusCode::OK
    );
    assert_eq!(
        detail(&a, "movie", &card_of(&movies, "adult")).await.0,
        StatusCode::FORBIDDEN
    );
    unlock(&a).await;
    switch(&a, "1").await;
    policy(&a, &id, json!({"enabled":true,"max_age":17,"movie_rating":"PG"})).await;
    switch(&a, &id).await;
    assert_eq!(catalog_ids(&a, "movie").await, vec!["pg", "unrated"]);
    task.abort();
}

#[test]
fn rating_markers_map_to_minimum_ages_and_unknown_markers_do_not() {
    let cases: [(&str, i64); 40] = [
        ("G", 0),
        ("pg", 10),
        (" PG-13 ", 13),
        ("Rated R", 17),
        ("NC-17", 18),
        ("nc 17", 18),
        ("X", 18),
        ("TV-Y", 0),
        ("tv-y7-fv", 7),
        ("TV-PG", 10),
        ("TV-14", 14),
        ("TV-MA", 18),
        ("AO", 18),
        ("18", 18),
        ("18+", 18),
        ("16", 16),
        ("21+", 18),
        ("FSK 18", 18),
        ("FSK ab 12", 12),
        ("FSK16", 16),
        ("BBFC 18", 18),
        ("12A", 12),
        ("15", 15),
        ("R18", 18),
        ("PEGI 18", 18),
        ("PEGI 7", 7),
        ("KR 19", 18),
        ("KR-15", 15),
        ("JP R18", 18),
        ("R-18", 18),
        ("R15+", 15),
        ("PG12", 12),
        ("MA15+", 15),
        ("R18+", 18),
        ("US:PG-13", 13),
        ("G - All Ages", 0),
        ("PG-13 - Teens 13 or older", 13),
        ("R - 17+ (violence & profanity)", 17),
        ("R+ - Mild Nudity", 17),
        ("Rx - Hentai", 18),
    ];
    for (marker, age) in cases {
        assert_eq!(metadata::known_age(marker), Some(age), "{marker}");
    }
    for marker in ["Zz-Restricted", "Not Rated", "99", "US", "ABC"] {
        assert_eq!(metadata::known_age(marker), None, "{marker}");
    }
}

#[test]
fn present_unknown_ratings_and_adult_genres_are_restricted_but_absent_ones_are_unrated() {
    let restricted = Some(metadata::RESTRICTED_AGE);
    assert_eq!(
        metadata::assessment(&json!({"certification":"Zz-Restricted"})),
        (restricted, true)
    );
    assert_eq!(
        metadata::assessment(&json!({"ageRating":["R18+"]})),
        (restricted, true)
    );
    for genre in ["Hentai", "EROTICA", "adult", "Porn"] {
        assert_eq!(
            metadata::assessment(&json!({"certification":"PG","genres":[genre]})).0,
            restricted,
            "{genre}"
        );
    }
    for meta in [
        json!({}),
        json!({"certification":null}),
        json!({"certification":"  ","contentRating":""}),
    ] {
        assert_eq!(metadata::assessment(&meta), (None, false), "{meta}");
    }
    assert_eq!(
        metadata::assessment(&json!({"certification":"PG-13"})),
        (Some(13), false)
    );
}

#[tokio::test]
async fn allowing_unrated_titles_never_admits_adult_or_unrecognised_ratings() {
    let (a, task) = fixture().await;
    let movies = catalog(&a, "movie").await;
    let hidden = ["anime-r18", "adult-plus", "mystery", "hentai"];
    for title in ["pg", "unrated", "blank"].into_iter().chain(hidden) {
        observe(&a, "movie", &movies, title).await;
    }
    let id = create_kids(&a, json!({"max_age":17,"movie_rating":"R","allow_unrated":true})).await;
    switch(&a, &id).await;
    assert_eq!(catalog_ids(&a, "movie").await, vec!["pg", "unrated", "blank"]);
    for title in hidden {
        assert_eq!(
            detail(&a, "movie", &card_of(&movies, title)).await.0,
            StatusCode::FORBIDDEN,
            "{title}"
        );
    }
    assert_eq!(
        detail(&a, "movie", &card_of(&movies, "unrated")).await.0,
        StatusCode::OK
    );
    task.abort();
}

#[tokio::test]
async fn blocked_titles_hide_allowed_titles_and_outrank_approvals() {
    let (a, task) = fixture().await;
    let movies = catalog(&a, "movie").await;
    let series = catalog(&a, "series").await;
    for id in ["pg", "pg13", "r", "adult"] {
        observe(&a, "movie", &movies, id).await;
    }
    for id in ["cartoon", "teen-series"] {
        observe(&a, "series", &series, id).await;
    }
    let id = create_kids(
        &a,
        json!({"max_age":12,"movie_rating":"PG-13","series_rating":"TV-14"}),
    )
    .await;
    let approved = observe(&a, "movie", &movies, "r").await;
    let (status, approval) = request(
        &a,
        "member-token-1",
        "POST",
        &format!("/api/profiles/{id}/approvals"),
        json!({"type":"movie","id":"r","approved":true,"card":approved}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{approval}");
    switch(&a, &id).await;
    assert_eq!(catalog_ids(&a, "movie").await, vec!["pg", "pg13", "r"]);
    let blocked_path = format!("/api/profiles/{id}/blocked");
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            &blocked_path,
            json!({"type":"movie","id":"pg13","blocked":true,"name":"Title pg13"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    unlock(&a).await;
    for (kind, blocked) in [
        ("movie", json!({"type":"movie","id":"pg13","blocked":true,"name":"Title pg13"})),
        ("series", json!({"type":"series","id":"cartoon","blocked":true})),
        ("movie", json!({"type":"movie","id":"r","blocked":true})),
    ] {
        assert_eq!(
            request(&a, "member-token-1", "POST", &blocked_path, blocked)
                .await
                .0,
            StatusCode::OK,
            "block {kind}"
        );
    }
    let (status, list) = request(&a, "member-token-1", "GET", &blocked_path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["items"].as_array().unwrap().len(), 3);
    assert_eq!(catalog_ids(&a, "movie").await, vec!["pg"]);
    assert_eq!(catalog_ids(&a, "series").await, vec!["teen-series"]);
    assert_eq!(
        detail(&a, "movie", &card_of(&movies, "pg13")).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        detail(&a, "movie", &card_of(&movies, "r")).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        detail(&a, "series", &card_of(&series, "cartoon")).await.0,
        StatusCode::FORBIDDEN
    );
    for body in [
        json!({"type":"movie","id":"pg13","name":"Title pg13"}),
        json!({"type":"series","id":"cartoon-1"}),
    ] {
        assert_eq!(
            request(&a, "member-token-1", "POST", "/api/streams", body)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "POST",
            &blocked_path,
            json!({"type":"movie","id":"pg13","blocked":false})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(catalog_ids(&a, "movie").await, vec!["pg", "pg13"]);
    task.abort();
}

#[tokio::test]
async fn repeated_wrong_leave_pins_lock_the_profile_briefly() {
    let (a, task) = fixture().await;
    let id = create_kids(&a, json!({"max_age":12})).await;
    let pin_path = format!("/api/profiles/{id}/pin");
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            &pin_path,
            json!({"pin":"4821"})
        )
        .await
        .0,
        StatusCode::OK
    );
    switch(&a, &id).await;
    unlock(&a).await;
    for _ in 0..5 {
        let (status, body) = leave(&a, Some("1111")).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error_code"], "leave_pin_invalid");
    }
    let (status, body) = leave(&a, Some("4821")).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error_code"], "rate_limited");
    task.abort();
}

#[tokio::test]
async fn a_profile_leave_pin_gates_switching_away_from_it() {
    let (a, task) = fixture().await;
    let id = create_kids(&a, json!({"max_age":12})).await;
    let pin_path = format!("/api/profiles/{id}/pin");
    let (status, body) = request(&a, "member-token-1", "GET", &pin_path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["availability"], "Available");
    assert_eq!(body["configured"], false);
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            &pin_path,
            json!({"pin":"4821"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, status_body) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/parent/status",
        Value::Null,
    )
    .await;
    assert_eq!(status_body["leave_pin_configured"], false);
    switch(&a, &id).await;
    let (_, status_body) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/parent/status",
        Value::Null,
    )
    .await;
    assert_eq!(status_body["leave_pin_configured"], true);
    let (status, body) = leave(&a, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error_code"], "parent_required");
    unlock(&a).await;
    let (status, body) = leave(&a, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error_code"], "leave_pin_required");
    let (status, body) = leave(&a, Some("1111")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error_code"], "leave_pin_invalid");
    let (status, body) = leave(&a, Some("4821")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            &pin_path,
            json!({"pin":"9999","current_pin":"0000"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            &pin_path,
            json!({"pin":"9999","current_pin":"4821"})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &a,
            "member-token-1",
            "PUT",
            &pin_path,
            json!({"pin":"","current_pin":"9999"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, body) = request(&a, "member-token-1", "GET", &pin_path, Value::Null).await;
    assert_eq!(body["configured"], false);
    switch(&a, &id).await;
    unlock(&a).await;
    assert_eq!(leave(&a, None).await.0, StatusCode::OK);
    task.abort();
}

#[tokio::test]
async fn restricted_catalogs_are_empty_and_discover_stays_filtered() {
    let (a, task) = fixture().await;
    let movies = catalog(&a, "movie").await;
    let series = catalog(&a, "series").await;
    for id in ["pg", "pg13", "r", "adult", "unrated", "conflict"] {
        observe(&a, "movie", &movies, id).await;
    }
    for id in ["cartoon", "teen-series"] {
        observe(&a, "series", &series, id).await;
    }
    let (status, body) = request(&a, "member-token-1", "GET", "/api/catalogs", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids: Vec<&str> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["top", "top-series"]);
    let id = create_kids(
        &a,
        json!({"max_age":17,"movie_rating":"PG","series_rating":"TV-Y"}),
    )
    .await;
    switch(&a, &id).await;
    let (status, body) = request(&a, "member-token-1", "GET", "/api/catalogs", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!([]));
    assert_eq!(catalog_ids(&a, "movie").await, vec!["pg"]);
    assert_eq!(catalog_ids(&a, "series").await, vec!["cartoon"]);
    task.abort();
}

async fn pageable_fixture() -> (App, tokio::task::JoinHandle<()>, Arc<AtomicUsize>) {
    let mut a = crate::auth_integration_tests::fixture();
    a.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let catalog = get(move |AxumPath((kind, _catalog, extra)): AxumPath<(String, String, String)>| {
        let calls = calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let skip = extra
                .trim_end_matches(".json")
                .strip_prefix("skip=")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            let metas = (skip..(skip + 24).min(120))
                .map(|i| {
                    json!({"id": format!("tt{i}"), "type": kind, "name": format!("Title {i}")})
                })
                .collect::<Vec<_>>();
            Json(json!({"metas": metas}))
        }
    });
    let service = Router::new()
        .route("/", any(|| async { "ok" }))
        .route("/catalog/:kind/:catalog/:extra", catalog);
    let task = crate::test_support::spawn(async move { axum::serve(listener, service).await.unwrap() });
    {
        let db = a.db.lock().unwrap();
        db.execute(
            "INSERT INTO addons(account_id,name,manifest_url,manifest) VALUES(1,'Fixture',?1,?2)",
            params![
                format!("http://{address}/manifest.json"),
                json!({"id":"fixture","name":"Fixture","resources":["catalog"],"types":["movie"],"catalogs":[{"id":"top","type":"movie","extra":[{"name":"skip"}]}]})
                    .to_string()
            ],
        )
        .unwrap();
    }
    crate::test_support::encrypt_fixture_sources(&a);
    crate::test_support::send_port_probe(address).await;
    (a, task, count)
}

#[tokio::test]
async fn a_kids_profile_pages_a_mixed_catalog_into_full_filtered_pages_and_ends_cleanly() {
    let (a, task, _) = pageable_fixture().await;
    {
        let db = a.db.lock().unwrap();
        for i in 0..120usize {
            let age = if i % 24 < 6 { Some(0) } else { Some(18) };
            db.execute(
                "INSERT INTO kids_media(account_id,kind,id,parent_id,metadata,age,conflict,updated_at) VALUES(1,'movie',?1,?1,?2,?3,0,1)",
                params![format!("tt{i}"), json!({"name": format!("Title {i}")}).to_string(), age],
            )
            .unwrap();
        }
    }
    let id = create_kids(&a, json!({"max_age": 17})).await;
    switch(&a, &id).await;

    let (status, first) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/discover?type=movie",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let first_cards = first["cards"].as_array().unwrap();
    assert_eq!(first_cards.len(), 24);
    for card in first_cards {
        let index: usize = card["identity"]["id"]
            .as_str()
            .unwrap()
            .strip_prefix("tt")
            .unwrap()
            .parse()
            .unwrap();
        assert!(index % 24 < 6, "adult title {index} leaked into a kids page");
    }
    assert_eq!(first["next_cursor"], "96");
    assert_eq!(first["complete"], false);

    let (status, rest) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/discover?type=movie&skip=96",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rest}");
    assert_eq!(rest["cards"].as_array().unwrap().len(), 6);
    assert_eq!(rest["next_cursor"], Value::Null);
    assert_eq!(rest["complete"], true);
    task.abort();
}

#[tokio::test]
async fn a_fully_restricted_catalog_stops_at_the_page_cap_with_a_cursor_that_advances() {
    let (a, task, calls) = pageable_fixture().await;
    {
        let db = a.db.lock().unwrap();
        for i in 0..120usize {
            db.execute(
                "INSERT INTO kids_media(account_id,kind,id,parent_id,metadata,age,conflict,updated_at) VALUES(1,'movie',?1,?1,?2,18,0,1)",
                params![format!("tt{i}"), json!({"name": format!("Title {i}")}).to_string()],
            )
            .unwrap();
        }
    }
    let id = create_kids(&a, json!({"max_age": 17})).await;
    switch(&a, &id).await;

    let before = calls.load(Ordering::SeqCst);
    let (status, first) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/discover?type=movie",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert!(first["cards"].as_array().unwrap().is_empty());
    assert_eq!(first["next_cursor"], "120");
    assert_eq!(first["complete"], false);
    assert_eq!(
        calls.load(Ordering::SeqCst) - before,
        5,
        "the over-fetch stops at the page cap instead of pages forever"
    );

    let (status, rest) = request(
        &a,
        "member-token-1",
        "GET",
        "/api/discover?type=movie&skip=120",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rest}");
    assert!(rest["cards"].as_array().unwrap().is_empty());
    assert_eq!(rest["next_cursor"], Value::Null);
    assert_eq!(rest["complete"], true);
    task.abort();
}

fn sqlite_steps<T>(db: &rusqlite::Connection, run: impl FnOnce() -> T) -> (T, usize) {
    let steps = Arc::new(AtomicUsize::new(0));
    let counter = steps.clone();
    db.progress_handler(
        10,
        Some(move || {
            counter.fetch_add(1, Ordering::Relaxed);
            false
        }),
    );
    let result = run();
    db.progress_handler(10, None::<fn() -> bool>);
    (result, steps.load(Ordering::Relaxed))
}

struct SeriesCost {
    observe_steps: usize,
    observe_cpu: std::time::Duration,
    check_steps: usize,
}

fn thread_cpu_time() -> std::time::Duration {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    assert_eq!(unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut now) }, 0);
    std::time::Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
}

fn observe_series(episodes: usize) -> SeriesCost {
    let a = crate::auth_integration_tests::fixture();
    let db = a.db.lock().unwrap();
    db.execute("INSERT INTO kids_profiles(profile_id,enabled,max_age)VALUES(1,1,7)", [])
        .unwrap();
    let origin = json!({"provider_id":"stremio","connection_id":"addon:1","incarnation":"0".repeat(32)});
    let card = |id: &str, episode: Value, parent: Value| -> viptv_engine::presentation::Card {
        serde_json::from_value(json!({"identity":{"id":id,"kind":"series","ids":[],"episode":episode,"edition":null},"parent_identity":parent,"metadata_origin":origin,"provider_id":"stremio","title":id,"badges":[]})).unwrap()
    };
    let parent = card("large", Value::Null, Value::Null);
    let cards: Vec<_> = (0..episodes)
        .map(|n| {
            card(
                &format!("large-{n}"),
                json!({"order":"aired","season":1,"episode":n+1}),
                json!(parent.identity),
            )
        })
        .collect();
    let meta = json!({"id":"large","type":"series","contentRating":"TV-Y","videos":(0..episodes).map(|n|json!({"id":format!("large-{n}"),"season":1,"episode":n+1,"description":"x".repeat(512),"contentRating":"TV-Y"})).collect::<Vec<_>>()});
    let started = thread_cpu_time();
    let ((), observe_steps) = sqlite_steps(&db, || {
        for _ in 0..2 {
            scoped::observe_document(&db, 1, &parent, &cards, &meta).unwrap();
        }
    });
    let observe_cpu = thread_cpu_time() - started;
    let stored: usize = db
        .query_row(
            "SELECT count(*) FROM kids_origin_media WHERE account_id=1 AND current=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, episodes + 1);
    let child = auth::Principal::Account {
        account_id: 1,
        role: "owner".into(),
        profile_id: Some(1),
        session_id: None,
    };
    let (allowed, check_steps) =
        sqlite_steps(&db, || scoped::require_card(&db, &child, true, &cards[episodes / 2]));
    assert!(allowed.is_ok());
    SeriesCost {
        observe_steps,
        observe_cpu,
        check_steps,
    }
}

#[tokio::test]
async fn observing_a_large_series_scales_linearly_with_its_episodes() {
    let fastest = |episodes| {
        (0..3)
            .map(|_| observe_series(episodes))
            .min_by_key(|cost| cost.observe_cpu)
            .unwrap()
    };
    let small = fastest(250);
    let large = fastest(4000);
    assert!(
        large.observe_steps <= small.observe_steps * 20,
        "SQLite steps grew {} -> {} for 16x the episodes",
        small.observe_steps,
        large.observe_steps
    );
    assert!(
        large.observe_cpu <= small.observe_cpu * 64,
        "observe CPU time grew {:?} -> {:?} for 16x the episodes",
        small.observe_cpu,
        large.observe_cpu
    );
    assert!(
        large.observe_cpu < std::time::Duration::from_secs(20),
        "{:?}",
        large.observe_cpu
    );
    assert!(
        large.check_steps <= small.check_steps + 2,
        "one card check grew {} -> {} SQLite steps for 16x the episodes",
        small.check_steps,
        large.check_steps
    );
}

#[tokio::test]
async fn a_movie_rating_drop_moves_the_kids_policy_revision_only_when_the_stored_result_changes() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    db.execute(
        "INSERT INTO kids_profiles(profile_id,enabled,max_age) VALUES(1,1,12)",
        [],
    )
    .unwrap();
    let revision = || -> i64 {
        db.query_row(
            "SELECT revision FROM kids_profiles WHERE profile_id=1",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let observe = |certification: Option<&str>| {
        let mut meta = json!({"id":"rated-movie","type":"movie","name":"Rated"});
        if let Some(value) = certification {
            meta["certification"] = json!(value);
        }
        metadata::observe(&db, 1, "movie", &meta, true).unwrap();
    };
    observe(Some("R"));
    let first = revision();
    observe(Some("R"));
    assert_eq!(revision(), first, "the same higher rating");
    observe(Some("PG"));
    let latched = revision();
    assert_eq!(latched, first + 1, "the stored rating conflicts with the lower one");
    observe(Some("PG"));
    assert_eq!(revision(), latched, "the same lower rating");
    observe(None);
    assert_eq!(revision(), latched, "no rating");
    observe(None);
    assert_eq!(revision(), latched, "still no rating");
}

#[tokio::test]
async fn an_episode_rating_drop_moves_the_kids_policy_revision_only_when_the_stored_result_changes() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    db.execute(
        "INSERT INTO kids_profiles(profile_id,enabled,max_age) VALUES(1,1,12)",
        [],
    )
    .unwrap();
    let revision = || -> i64 {
        db.query_row(
            "SELECT revision FROM kids_profiles WHERE profile_id=1",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let observe = |series: &str, certification: Option<&str>| {
        let video = |certification: Option<&str>| {
            let mut video = json!({"id":"rated-episode","season":1,"episode":1,"title":"One"});
            if let Some(value) = certification {
                video["certification"] = json!(value);
            }
            video
        };
        let mut meta = json!({"id":series,"type":"series","name":"Rated","certification":"PG"});
        meta["videos"] = json!([video(certification)]);
        metadata::observe(&db, 1, "series", &meta, true).unwrap();
    };
    observe("parent-one", Some("R"));
    let first = revision();
    observe("parent-one", Some("R"));
    assert_eq!(revision(), first, "the same higher rating");
    observe("parent-one", Some("TV-Y"));
    let dropped = revision();
    assert_eq!(dropped, first + 1, "the stored episode rating drops");
    observe("parent-one", Some("TV-Y"));
    assert_eq!(revision(), dropped, "the same lower rating");
    observe("parent-one", None);
    assert_eq!(revision(), dropped, "no rating");
    observe("parent-two", None);
    assert_eq!(revision(), dropped + 1, "the episode now belongs to another series");
    observe("parent-two", None);
    assert_eq!(revision(), dropped + 1, "the same series again");
}

#[tokio::test]
async fn a_scoped_rating_drop_moves_the_kids_policy_revision_only_when_the_stored_result_changes() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    db.execute(
        "INSERT INTO kids_profiles(profile_id,enabled,max_age) VALUES(1,1,12)",
        [],
    )
    .unwrap();
    let revision = || -> i64 {
        db.query_row(
            "SELECT revision FROM kids_profiles WHERE profile_id=1",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let origin = json!({"provider_id":"stremio","connection_id":"addon:1","incarnation":"0".repeat(32)});
    let card: viptv_engine::presentation::Card = serde_json::from_value(json!({
        "identity":{"id":"observed","kind":"movie","ids":[],"episode":null,"edition":null},
        "metadata_origin":origin,"provider_id":"stremio","title":"Observed","badges":[]
    }))
    .unwrap();
    let observe = |certification: Option<&str>| {
        let mut meta = json!({"id":"observed","type":"movie","name":"Observed"});
        if let Some(value) = certification {
            meta["certification"] = json!(value);
        }
        scoped::observe_document(&db, 1, &card, &[], &meta).unwrap();
    };
    observe(Some("R"));
    let first = revision();
    observe(Some("R"));
    assert_eq!(revision(), first, "the same higher rating");
    observe(Some("PG"));
    let latched = revision();
    assert_eq!(latched, first + 1, "the stored rating conflicts with the lower one");
    observe(Some("PG"));
    assert_eq!(revision(), latched, "the same lower rating");
    observe(None);
    assert_eq!(revision(), latched, "no rating");
    observe(None);
    assert_eq!(revision(), latched, "still no rating");
}

fn kids_policy_revision(db: &rusqlite::Connection) -> i64 {
    db.query_row(
        "SELECT revision FROM kids_profiles WHERE profile_id=1",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

fn restricted_movie_kids(db: &rusqlite::Connection) {
    db.execute(
        "INSERT INTO kids_profiles(profile_id,enabled,max_age) VALUES(1,1,12)",
        [],
    )
    .unwrap();
}

fn kids_viewer() -> auth::Principal {
    auth::Principal::Account {
        account_id: 1,
        role: "owner".into(),
        profile_id: Some(1),
        session_id: None,
    }
}

fn origin_of(connection: &str) -> Value {
    json!({"provider_id":"stremio","connection_id":connection,"incarnation":"0".repeat(32)})
}

fn movie_card(connection: &str, id: &str, ids: Value) -> viptv_engine::presentation::Card {
    serde_json::from_value(json!({
        "identity":{"id":id,"kind":"movie","ids":ids,"episode":null,"edition":null},
        "metadata_origin":origin_of(connection),"provider_id":"stremio","title":id,"badges":[]
    }))
    .unwrap()
}

fn movie_meta(id: &str, certification: &str) -> Value {
    json!({"id":id,"type":"movie","name":id,"certification":certification})
}

#[tokio::test]
async fn a_disagreeing_second_addon_hides_the_title_and_moves_the_kids_policy_revision() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    restricted_movie_kids(&db);
    let viewer = kids_viewer();
    let first = movie_card("addon:1", "tt1234567", json!([]));
    let second = movie_card("addon:2", "tt1234567", json!([]));
    let sees = || scoped::require_card(&db, &viewer, true, &first).is_ok();
    scoped::observe_document(&db, 1, &first, &[], &movie_meta("tt1234567", "PG")).unwrap();
    let reported = kids_policy_revision(&db);
    assert!(sees(), "the kids profile sees the PG title");
    scoped::observe_document(&db, 1, &second, &[], &movie_meta("tt1234567", "R")).unwrap();
    assert!(!sees(), "the disagreeing rating hides the title");
    let hidden = kids_policy_revision(&db);
    assert_eq!(hidden, reported + 1, "hiding the title moves the policy revision");
    scoped::observe_document(&db, 1, &second, &[], &movie_meta("tt1234567", "R")).unwrap();
    assert_eq!(
        kids_policy_revision(&db),
        hidden,
        "the same disagreement again"
    );
    scoped::observe_document(&db, 1, &first, &[], &movie_meta("tt1234567", "PG")).unwrap();
    assert_eq!(kids_policy_revision(&db), hidden, "the first add-on again");
}

#[tokio::test]
async fn an_episode_that_moves_to_another_series_moves_the_kids_policy_revision() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    restricted_movie_kids(&db);
    let viewer = kids_viewer();
    let parent = |id: &str| -> viptv_engine::presentation::Card {
        serde_json::from_value(json!({
            "identity":{"id":id,"kind":"series","ids":[],"episode":null,"edition":null},
            "metadata_origin":origin_of("addon:1"),"provider_id":"stremio","title":id,"badges":[]
        }))
        .unwrap()
    };
    let episode = |parent: &viptv_engine::presentation::Card| -> viptv_engine::presentation::Card {
        serde_json::from_value(json!({
            "identity":{"id":"tt7654321:1:2","kind":"series","ids":[],
                "episode":{"order":"aired","season":1,"episode":2},"edition":null},
            "parent_identity":parent.identity,
            "metadata_origin":origin_of("addon:1"),"provider_id":"stremio","title":"Two","badges":[]
        }))
        .unwrap()
    };
    let meta = |series: &str| {
        json!({"id":series,"type":"series","name":series,"contentRating":"TV-Y",
            "videos":[{"id":"tt7654321:1:2","season":1,"episode":2,"title":"Two","contentRating":"TV-Y"}]})
    };
    let (one, two) = (parent("tt7654321"), parent("tt9999999"));
    let child = episode(&one);
    let sees = || scoped::require_card(&db, &viewer, true, &child).is_ok();
    scoped::observe_document(&db, 1, &one, &[child.clone()], &meta("tt7654321")).unwrap();
    let reported = kids_policy_revision(&db);
    assert!(sees(), "the kids profile sees the episode");
    scoped::observe_document(&db, 1, &two, &[episode(&two)], &meta("tt9999999")).unwrap();
    assert!(!sees(), "the quarantined episode is hidden");
    let hidden = kids_policy_revision(&db);
    assert_eq!(hidden, reported + 1, "quarantining moves the policy revision");
    scoped::observe_document(&db, 1, &two, &[episode(&two)], &meta("tt9999999")).unwrap();
    assert_eq!(kids_policy_revision(&db), hidden, "the same series again");
}

#[tokio::test]
async fn alternating_policy_versions_with_the_same_rating_do_not_move_the_kids_policy_revision() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    restricted_movie_kids(&db);
    let viewer = kids_viewer();
    let shared = movie_card("addon:1", "opaque", json!([{"namespace":"imdb","value":"tt1234567"}]));
    let private = movie_card(
        "addon:1",
        "opaque",
        json!([
            {"namespace":"imdb","value":"tt1234567"},
            {"namespace":"imdb","value":"tt7654321"}
        ]),
    );
    let observe = |card: &viptv_engine::presentation::Card| {
        scoped::observe_document(&db, 1, card, &[], &movie_meta("opaque", "PG")).unwrap();
    };
    observe(&shared);
    let reported = kids_policy_revision(&db);
    assert!(
        scoped::require_card(&db, &viewer, true, &shared).is_ok(),
        "the kids profile sees the shared version"
    );
    for _ in 0..2 {
        observe(&private);
        assert!(
            scoped::require_card(&db, &viewer, true, &private).is_ok(),
            "the private version is served"
        );
        observe(&shared);
        assert!(
            scoped::require_card(&db, &viewer, true, &shared).is_ok(),
            "the shared version is served"
        );
    }
    assert_eq!(
        kids_policy_revision(&db),
        reported,
        "alternating versions with the same rating"
    );
}

fn opaque_versions() -> [(viptv_engine::presentation::Card, &'static str); 2] {
    let imdb = |values: &[&str]| -> Value {
        values
            .iter()
            .map(|value| json!({"namespace":"imdb","value":value}))
            .collect()
    };
    [
        (movie_card("addon:1", "opaque", imdb(&["tt1234567"])), "PG"),
        (movie_card("addon:1", "opaque", imdb(&["tt1234567", "tt7654321"])), "R"),
    ]
}

fn alternate(
    db: &rusqlite::Connection,
    versions: &[(viptv_engine::presentation::Card, &str)],
) -> Vec<(bool, i64)> {
    let viewer = kids_viewer();
    let start = kids_policy_revision(db);
    let mut history = Vec::new();
    for _ in 0..2 {
        for (card, rating) in versions {
            scoped::observe_document(db, 1, card, &[], &movie_meta("opaque", rating)).unwrap();
            history.push((
                scoped::require_card(db, &viewer, true, card).is_ok(),
                kids_policy_revision(db) - start,
            ));
        }
    }
    history
}

#[tokio::test]
async fn alternating_policy_versions_with_different_ratings_hide_the_title_and_move_the_revision_once() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    restricted_movie_kids(&db);
    assert_eq!(
        alternate(&db, &opaque_versions()),
        vec![(true, 0), (false, 1), (false, 1), (false, 1)],
        "allowed, and how far the policy revision moved"
    );
}

#[tokio::test]
async fn a_policy_version_with_a_lower_rating_never_shows_a_title_the_higher_one_hides() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    restricted_movie_kids(&db);
    let [lower, higher] = opaque_versions();
    assert_eq!(
        alternate(&db, &[higher, lower]),
        vec![(false, 0); 4],
        "allowed, and how far the policy revision moved"
    );
}

#[tokio::test]
async fn policy_versions_within_the_limit_keep_the_title_when_their_ratings_differ() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    restricted_movie_kids(&db);
    db.execute("UPDATE kids_profiles SET max_age=13", []).unwrap();
    let [(shared, _), (private, _)] = opaque_versions();
    assert_eq!(
        alternate(&db, &[(shared, "PG"), (private, "PG-13")]),
        vec![(true, 0), (true, 1), (true, 1), (true, 1)],
        "allowed, and how far the policy revision moved"
    );
}

#[tokio::test]
async fn an_unrated_policy_version_keeps_the_rating_of_the_other_one() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    restricted_movie_kids(&db);
    let [(shared, _), (private, _)] = opaque_versions();
    assert_eq!(
        alternate(&db, &[(shared, "PG"), (private, "")]),
        vec![(true, 0); 4],
        "allowed, and how far the policy revision moved"
    );
}

#[tokio::test]
async fn a_rating_never_moves_to_another_title_under_the_same_id() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    restricted_movie_kids(&db);
    let title = |imdb: &str| movie_card("addon:1", "opaque", json!([{"namespace":"imdb","value":imdb}]));
    let (first, second) = (title("tt1234567"), title("tt9999999"));
    assert_eq!(
        alternate(&db, &[(first.clone(), "PG"), (second.clone(), "")]),
        vec![(true, 0), (false, 1), (true, 1), (false, 1)],
        "allowed, and how far the policy revision moved"
    );
    db.execute("UPDATE kids_profiles SET allow_unrated=1", []).unwrap();
    assert!(
        scoped::require_card(&db, &kids_viewer(), true, &second).is_ok(),
        "a profile that allows unrated titles sees it"
    );
    alternate(&db, &[(first, "R")]);
    assert!(
        !alternate(&db, &[(second, "")])[0].0,
        "the higher rating of the other title still counts"
    );
}

#[tokio::test]
async fn an_episode_never_takes_the_rating_of_another_series_under_the_same_id() {
    for (first, second) in [("PG", ""), ("PG", "PG"), ("", "PG")] {
        let app = crate::auth_integration_tests::fixture();
        let db = app.db.lock().unwrap();
        restricted_movie_kids(&db);
        let read = |imdb: &str, series_rating: &str, episode_rating: &str| -> bool {
            let series: viptv_engine::presentation::Card = serde_json::from_value(json!({
                "identity":{"id":"private-show","kind":"series","ids":[{"namespace":"imdb","value":imdb}],"episode":null,"edition":null},
                "metadata_origin":origin_of("addon:1"),"provider_id":"stremio","title":"Show","badges":[]
            }))
            .unwrap();
            let episode: viptv_engine::presentation::Card = serde_json::from_value(json!({
                "identity":{"id":"private-episode","kind":"series","ids":[],
                    "episode":{"order":"aired","season":1,"episode":1},"edition":null},
                "parent_identity":series.identity,
                "metadata_origin":origin_of("addon:1"),"provider_id":"stremio","title":"One","badges":[]
            }))
            .unwrap();
            let meta = json!({"id":"private-show","type":"series","name":"Show","certification":series_rating,
                "videos":[{"id":"private-episode","season":1,"episode":1,"title":"One","certification":episode_rating}]});
            scoped::observe_document(&db, 1, &series, &[episode.clone()], &meta).unwrap();
            scoped::require_card(&db, &kids_viewer(), true, &episode).is_ok()
        };
        assert!(read("tt1234567", "PG", first), "the first series is rated");
        assert!(
            !read("tt9999999", "", second),
            "the second series has no rating, the episodes were rated {first:?} and {second:?}"
        );
    }
}

#[tokio::test]
async fn an_approval_covers_every_policy_version_of_the_same_title() {
    let approvals = [
        "INSERT INTO kids_origin_approvals(profile_id,policy_key,card) SELECT 1,policy_key,card FROM kids_origin_media WHERE json_extract(policy_key,'$[0]')='shared'",
        "INSERT INTO kids_origin_approvals(profile_id,policy_key,card) SELECT 1,policy_key,card FROM kids_origin_media WHERE json_extract(policy_key,'$[0]')<>'shared'",
        "INSERT INTO kids_approvals(profile_id,kind,id) VALUES(1,'movie','tt1234567')",
    ];
    for approval in approvals {
        let app = crate::auth_integration_tests::fixture();
        let db = app.db.lock().unwrap();
        restricted_movie_kids(&db);
        crate::kids::observe(&db, 1, "movie", &movie_meta("tt1234567", "R"), true).unwrap();
        let versions = opaque_versions();
        alternate(&db, &versions);
        assert_eq!(db.execute(approval, []).unwrap(), 1, "{approval}");
        let allowed: Vec<bool> = alternate(&db, &versions).into_iter().map(|(allowed, _)| allowed).collect();
        assert_eq!(allowed, vec![true; 4], "{approval}");
        let other = movie_card("addon:1", "opaque", json!([{"namespace":"imdb","value":"tt9999999"}]));
        assert!(
            !alternate(&db, &[(other, "R")])[0].0,
            "the approval doesn't cover another title under the same id: {approval}"
        );
        alternate(&db, &versions);
        let (shared, _) = &versions[0];
        alternate(&db, &[(shared.clone(), "NC-17")]);
        for (card, rating) in &versions {
            assert!(
                !alternate(&db, &[(card.clone(), rating)])[0].0,
                "an adult rating outranks the approval: {approval}"
            );
        }
    }
}
