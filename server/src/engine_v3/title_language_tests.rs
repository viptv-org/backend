use crate::*;
use crate::{auth_integration_tests::fixture, test_support::request};
use axum::routing::get;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Title {
    app: App,
    meta_requests: Arc<AtomicUsize>,
    episode: Value,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Title {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn title(evidence: Value, streams: Value) -> Title {
    let meta_requests = Arc::new(AtomicUsize::new(0));
    let mut meta = json!({
        "id":"private-show","type":"series","name":"Private show",
        "videos":[{"id":"private-show:1:1","season":1,"episode":1,"title":"Pilot","released":"2020-01-01T00:00:00Z"}]
    });
    for (key, value) in evidence.as_object().unwrap() {
        meta[key] = value.clone();
    }
    let hits = meta_requests.clone();
    let routes = Router::new()
        .route(
            "/meta/:kind/:id",
            get(move || {
                hits.fetch_add(1, Ordering::SeqCst);
                let meta = meta.clone();
                async move { axum::Json(json!({"meta":meta})) }
            }),
        )
        .route(
            "/stream/:kind/:id",
            get(move || {
                let streams = streams.clone();
                async move { axum::Json(json!({"streams":streams})) }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server =
        crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    app.db.lock().unwrap().execute(
        "INSERT INTO addons(id,name,manifest_url,manifest,account_id)VALUES(101,'Origin',?1,?2,1)",
        params![
            format!("http://{address}/manifest.json"),
            json!({"id":"origin","name":"Origin","resources":["meta","stream"],"types":["series"]}).to_string()
        ],
    ).unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    let (status, detail) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/meta/series/private-show?provider_id=stremio&addon_id=101",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let episode = detail["episodes"][0].clone();
    Title { app, meta_requests, episode, server }
}

impl Title {
    async fn discover(&self, body: Value) -> Vec<Value> {
        let (status, job) =
            request(&self.app, "member-token-1", "POST", "/api/streams", body).await;
        assert_eq!(status, StatusCode::OK, "{job}");
        let poll = format!("/api/streams/{}", job["id"].as_str().unwrap());
        let found = crate::test_support::eventually("the source search finishes", async || {
            let (status, found) =
                request(&self.app, "member-token-1", "GET", &poll, Value::Null).await;
            assert_eq!(status, StatusCode::OK, "{found}");
            (found["done"] == true).then_some(found)
        })
        .await;
        found["events"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|event| event["streams"].as_array().into_iter().flatten())
            .cloned()
            .collect()
    }

    async fn sources(&self) -> Vec<Value> {
        let mut card = self.episode.clone();
        card["metadata"].as_object_mut().unwrap().remove("original_language");
        self.discover(json!({
            "type":"series",
            "id":card["identity"]["id"],
            "metadata_origin":card["metadata_origin"],
            "card":card,
        }))
        .await
    }

    async fn rank(&self, sources: &[Value], extra: Value) -> (StatusCode, Value) {
        let mut body = json!({"ids":sources.iter().map(|row| row["id"].clone()).collect::<Vec<_>>()});
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        request(
            &self.app,
            "member-token-1",
            "POST",
            "/api/profiles/1/source-ranking",
            body,
        )
        .await
    }

    async fn order(&self, sources: &[Value], extra: Value) -> Vec<String> {
        let (status, ranked) = self.rank(sources, extra).await;
        assert_eq!(status, StatusCode::OK, "{ranked}");
        ranked["streams"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["name"].as_str().unwrap().to_owned())
            .collect()
    }

    async fn want_audio(&self, language: &str) {
        let (_, saved) = request(
            &self.app,
            "member-token-1",
            "GET",
            "/api/profiles/1/preferences",
            Value::Null,
        )
        .await;
        let mut preferences = saved["preferences"].clone();
        preferences["preferred_audio_language"] = json!(language);
        let (status, body) = request(
            &self.app,
            "member-token-1",
            "PUT",
            "/api/profiles/1/preferences",
            json!({"revision":saved["revision"],"preferences":preferences}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
}

fn dubs() -> Value {
    json!([
        {"url":"https://media.example/a.mp4","name":"A","quality_height":1080,"audio_languages":["zh"]},
        {"url":"https://media.example/b.mp4","name":"B","quality_height":1080,"audio_languages":["en"]},
        {"url":"https://media.example/c.mp4","name":"C","quality_height":720,"audio_languages":["ja"]},
    ])
}

fn unnamed_and_english() -> Value {
    json!([
        {"url":"https://media.example/a.mp4","name":"unnamed","quality_height":1080},
        {"url":"https://media.example/b.mp4","name":"english","quality_height":720,"audio_languages":["en"]},
    ])
}

#[tokio::test]
async fn original_audio_prefers_japanese_over_the_dubs_of_a_japanese_title() {
    for evidence in [
        json!({"country":"Japan"}),
        json!({"_originalLanguage":"jpn","country":"United States"}),
    ] {
        let title = title(evidence, dubs()).await;
        let sources = title.sources().await;
        let requests = title.meta_requests.load(Ordering::SeqCst);
        assert_eq!(title.order(&sources, json!({})).await, ["C", "A", "B"]);
        assert_eq!(title.meta_requests.load(Ordering::SeqCst), requests);
    }
}

#[tokio::test]
async fn unnamed_audio_is_english_on_an_english_title() {
    let title = title(json!({"country":"United States"}), unnamed_and_english()).await;
    title.want_audio("en").await;
    let sources = title.sources().await;
    assert_eq!(title.order(&sources, json!({})).await, ["unnamed", "english"]);
}

#[tokio::test]
async fn unnamed_audio_is_not_english_on_a_japanese_or_unknown_title() {
    for evidence in [json!({"country":"Japan"}), json!({})] {
        let title = title(evidence, unnamed_and_english()).await;
        title.want_audio("en").await;
        let sources = title.sources().await;
        assert_eq!(title.order(&sources, json!({})).await, ["english", "unnamed"]);
    }
}

#[tokio::test]
async fn an_unknown_original_language_changes_nothing() {
    for evidence in [
        json!({}),
        json!({"country":"Japan, China"}),
        json!({"country":"Canada"}),
        json!({"name":"カウボーイビバップ"}),
    ] {
        let title = title(evidence, dubs()).await;
        let sources = title.sources().await;
        assert_eq!(title.order(&sources, json!({})).await, ["A", "B", "C"]);
    }
}

#[tokio::test]
async fn a_saved_audio_choice_wins_over_the_original_language() {
    let title = title(json!({"country":"Japan"}), dubs()).await;
    let sources = title.sources().await;
    let (status, ranked) = title
        .rank(
            &sources,
            json!({"remembered_source":{"provider_id":sources[1]["source_addon_id"],"audio_languages":["en"]}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ranked}");
    assert_eq!(ranked["source_reuse_ids"], json!([sources[1]["id"]]));
}

#[tokio::test]
async fn a_title_opened_without_an_origin_uses_the_loaded_card() {
    let title = title(json!({"country":"Japan"}), dubs()).await;
    let sources = title
        .discover(json!({"type":"series","id":"private-show:1:1"}))
        .await;
    assert_eq!(title.order(&sources, json!({})).await, ["C", "A", "B"]);
}

#[tokio::test]
async fn the_request_language_is_normalised_and_wins() {
    let title = title(json!({"country":"Japan"}), dubs()).await;
    let sources = title.sources().await;
    for (sent, expected) in [
        ("eng", ["B", "A", "C"]),
        ("English", ["B", "A", "C"]),
        ("cn", ["A", "B", "C"]),
        ("und", ["C", "A", "B"]),
    ] {
        assert_eq!(
            title.order(&sources, json!({"original_language":sent})).await,
            expected,
            "{sent}"
        );
    }
    let (status, _) = title.rank(&sources, json!({"original_language":"no/tag"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
