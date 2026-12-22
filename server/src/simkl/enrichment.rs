use super::*;
use viptv_engine::{
    identity::{ExternalId, MediaIdentity},
    presentation::Card,
};

const RECOMMENDATION_DEADLINE: Duration = Duration::from_millis(2500);

/// The Simkl category a Stremio title belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MediaKind {
    Movie,
    Series,
    Anime,
}

impl MediaKind {
    pub(crate) fn from_stremio(kind: &str) -> Option<Self> {
        match kind {
            "movie" => Some(Self::Movie),
            "series" => Some(Self::Series),
            "anime" => Some(Self::Anime),
            _ => None,
        }
    }

    fn category(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Series => "tv",
            Self::Anime => "anime",
        }
    }

    fn endpoint(self) -> &'static str {
        match self {
            Self::Movie => "movies",
            Self::Series => "tv",
            Self::Anime => "anime",
        }
    }

    fn stremio_kind(self, anime_movie: bool) -> &'static str {
        if self == Self::Movie || self == Self::Anime && anime_movie {
            "movie"
        } else {
            "series"
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SimklCrossIds {
    pub(crate) simkl_id: u64,
    pub(crate) category: String,
    pub(crate) imdb_id: Option<String>,
    pub(crate) tmdb_id: Option<u64>,
    pub(crate) tvdb_id: Option<u64>,
    pub(crate) mal_id: Option<u64>,
}

fn imdb_id(value: &Value) -> Option<String> {
    let raw = value.as_str()?;
    (raw.len() <= 16
        && raw
            .strip_prefix("tt")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
    .then(|| raw.to_owned())
}

fn cross_ids(value: &Value) -> Option<SimklCrossIds> {
    let ids = if value["ids"].is_object() {
        &value["ids"]
    } else {
        value
    };
    let simkl_id = ids["simkl"]
        .as_u64()
        .or_else(|| ids["simkl_id"].as_u64())
        .filter(|id| *id > 0)?;
    let category = match ids["type"]
        .as_str()
        .or_else(|| ids["endpoint_type"].as_str())
        .or_else(|| value["type"].as_str())
        .or_else(|| value["endpoint_type"].as_str())
    {
        Some("movie" | "movies") => "movie",
        Some("show" | "tv" | "tv_show") => "tv",
        Some("anime") => "anime",
        _ => "movie",
    };
    Some(SimklCrossIds {
        simkl_id,
        category: category.into(),
        imdb_id: imdb_id(&ids["imdb"]),
        tmdb_id: ids["tmdb"].as_u64().filter(|id| *id > 0),
        tvdb_id: ids["tvdb"].as_u64().filter(|id| *id > 0),
        mal_id: ids["mal"].as_u64().filter(|id| *id > 0),
    })
}

impl Service {
    /// Public lookup: the application API key alone is enough, no OAuth link.
    pub(crate) async fn resolve_ids_by_imdb(
        &self,
        db: &Arc<Mutex<Connection>>,
        imdb: &str,
    ) -> Option<SimklCrossIds> {
        if !self.public_configured() || imdb_id(&Value::String(imdb.into())).is_none() {
            return None;
        }
        let record = tokio::time::timeout(
            Duration::from_secs(3),
            self.verified_redirect_record(
                db,
                "imdb",
                imdb,
                crate::simkl::redirect::RedirectPurpose::General,
            ),
        )
        .await
        .ok()?
        .ok()?;
        let mut ids = cross_ids(&record.document)?;
        ids.category = record.kind;
        (ids.imdb_id.as_deref() == Some(imdb)).then_some(ids)
    }

    async fn detail_document(&self, category: &str, id: u64) -> Option<Arc<Value>> {
        let endpoint = match category {
            "movie" | "movies" => MediaKind::Movie.endpoint(),
            "anime" => MediaKind::Anime.endpoint(),
            _ => MediaKind::Series.endpoint(),
        };
        tokio::time::timeout(
            Duration::from_secs(4),
            self.public_document(&format!("/{endpoint}/{id}?extended=full")),
        )
        .await
        .ok()?
        .ok()
    }

    /// Public "More like this" for a Stremio detail page, resolved to `tt...` cards.
    pub(crate) async fn recommendations_for_imdb(
        &self,
        db: &Arc<Mutex<Connection>>,
        kind: MediaKind,
        imdb: &str,
        limit: usize,
    ) -> Vec<Card> {
        if limit == 0 || !self.public_configured() {
            return Vec::new();
        }
        let deadline = tokio::time::Instant::now() + RECOMMENDATION_DEADLINE;
        let parent = match tokio::time::timeout_at(
            deadline,
            self.resolve_ids_by_imdb(db, imdb),
        )
        .await
        {
            Ok(Some(parent)) => parent,
            _ => return Vec::new(),
        };
        let category = if parent.category.is_empty() {
            kind.category()
        } else {
            parent.category.as_str()
        };
        let document = match tokio::time::timeout_at(
            deadline,
            self.detail_document(category, parent.simkl_id),
        )
        .await
        {
            Ok(Some(document)) => document,
            _ => return Vec::new(),
        };
        let values = ["users_recommendations", "similar", "relations"]
            .into_iter()
            .flat_map(|key| document[key].as_array().into_iter().flatten())
            .take(120)
            .cloned()
            .collect::<Vec<_>>();
        if values.is_empty() {
            return Vec::new();
        }
        use futures::StreamExt;
        let cap = limit.min(24);
        let mut pending = Box::pin(
            futures::stream::iter(values.into_iter().enumerate().map(|(index, value)| async move {
                let card = recommendation_card(self, &value, category, imdb).await;
                (index, card)
            }))
            .buffer_unordered(4),
        );
        let mut resolved = std::collections::BTreeMap::new();
        let mut unique_ids = std::collections::HashSet::new();
        loop {
            if unique_ids.len() >= cap {
                break;
            }
            match tokio::time::timeout_at(deadline, pending.next()).await {
                Ok(Some((index, Some(card)))) => {
                    unique_ids.insert(card.identity.id.clone());
                    resolved.insert(index, card);
                }
                Ok(Some((_, None))) => {}
                Ok(None) => break,
                Err(_) => break,
            }
        }
        drop(pending);
        let mut seen = std::collections::HashSet::new();
        let mut cards = Vec::new();
        for card in resolved.into_values() {
            if seen.insert(card.identity.id.clone()) {
                cards.push(card);
                if cards.len() >= cap {
                    break;
                }
            }
        }
        cards
    }
}

async fn recommendation_card(
    service: &Service,
    value: &Value,
    parent_category: &str,
    exclude: &str,
) -> Option<Card> {
    let ids = &value["ids"];
    let category = match ids["endpoint_type"]
        .as_str()
        .or_else(|| ids["type"].as_str())
        .or_else(|| value["endpoint_type"].as_str())
        .or_else(|| value["type"].as_str())
    {
        Some("movie" | "movies") => "movie",
        Some("show" | "tv" | "tv_show") => "tv",
        Some("anime") => "anime",
        Some("ova" | "ona" | "special" | "music") if parent_category == "anime" => "anime",
        _ if parent_category == "anime" => "anime",
        _ => return None,
    };
    let imdb = imdb_id(&ids["imdb"])
        .or_else(|| imdb_id(&value["cross_ids"]["imdb"]))
        .or_else(|| imdb_id(&value["imdb"]));
    let source = projection::card(
        &json!({
            "ids": ids,
            "title": value["title"],
            "poster": value["poster"],
            "fanart": value["fanart"],
            "overview": value["overview"],
            "year": value["year"],
            "type": if category == "movie" { "movie" } else { "show" },
        }),
        category,
    )
    .ok();
    let imdb = match imdb {
        Some(imdb) => imdb,
        None => {
            let id = json_id(value)?;
            let path = crate::simkl::redirect::detail_path(category, id)?;
            let document = tokio::time::timeout(
                Duration::from_secs(2),
                service.public_document(&path),
            )
            .await
            .ok()?
            .ok()?;
            let ids = cross_ids(&document)?;
            if ids.simkl_id != id {
                return None;
            }
            ids.imdb_id?
        }
    };
    if imdb == exclude {
        return None;
    }
    let kind = if category == "movie" {
        MediaKind::Movie
    } else if category == "anime" {
        MediaKind::Anime
    } else {
        MediaKind::Series
    }
    .stremio_kind(value["anime_type"].as_str() == Some("movie"));
    let simkl = source.as_ref();
    let title = simkl
        .map(|card| card.title.clone())
        .or_else(|| {
            value["title"]
                .as_str()
                .map(str::trim)
                .filter(|title| !title.is_empty() && title.len() <= 512)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| imdb.clone());
    let poster = Some(format!(
        "https://images.metahub.space/poster/medium/{imdb}/img"
    ))
    .filter(|_| kind == "movie" || kind == "series")
    .or_else(|| simkl.and_then(|card| card.poster.clone()));
    Some(Card {
        direct_play: false,
        metadata_origin: None,
        identity: MediaIdentity {
            id: imdb.clone(),
            kind: kind.into(),
            ids: vec![ExternalId {
                namespace: "imdb".into(),
                value: imdb,
            }],
            episode: None,
            edition: None,
        },
        category: Some(if kind == "movie" { "movie" } else { "series" }.into()),
        metadata: simkl.and_then(|card| card.metadata.clone()),
        provider_id: "simkl".into(),
        title,
        subtitle: simkl.and_then(|card| card.subtitle.clone()),
        description: simkl.and_then(|card| card.description.clone()),
        poster,
        landscape: simkl.and_then(|card| card.landscape.clone()),
        logo: None,
        progress: None,
        badges: vec!["Simkl".into()],
        parent_identity: None,
        added_at_millis: None,
        released_at_millis: None,
        released_at_date: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db() -> Arc<Mutex<Connection>> {
        let conn = Connection::open_in_memory().unwrap();
        crate::simkl::redirect::init(&conn).unwrap();
        Arc::new(Mutex::new(conn))
    }

    #[test]
    fn cross_ids_read_the_public_search_shape() {
        let ids = cross_ids(&json!({
            "simkl": 42,
            "type": "movie",
            "imdb": "tt1234567",
            "tmdb": 99,
            "tvdb": 7,
            "mal": 3
        }))
        .unwrap();
        assert_eq!(ids.simkl_id, 42);
        assert_eq!(ids.category, "movie");
        assert_eq!(ids.imdb_id.as_deref(), Some("tt1234567"));
        assert_eq!(ids.tmdb_id, Some(99));
        assert_eq!(ids.tvdb_id, Some(7));
        assert_eq!(ids.mal_id, Some(3));
    }

    #[tokio::test]
    async fn client_id_alone_resolves_and_recommends_without_oauth() {
        use axum::response::IntoResponse;
        use axum::{extract::Query, routing::get, Router};
        async fn redirect(Query(query): Query<HashMap<String, String>>) -> axum::response::Response {
            let location = match (
                query.get("imdb").map(String::as_str),
                query.get("simkl").map(String::as_str),
            ) {
                (Some("tt1234567"), _) => "https://simkl.com/movies/42/inception",
                (_, Some("8")) => "https://simkl.com/movies/8/offline",
                _ => "https://simkl.com/",
            };
            (
                StatusCode::MOVED_PERMANENTLY,
                [(axum::http::header::LOCATION, location)],
            )
                .into_response()
        }
        let mock = Router::new()
            .route("/redirect", get(redirect))
            .route(
                "/movies/42",
                get(|| async {
                    axum::Json(json!({
                        "title": "Parent",
                        "ids": {"simkl": 42, "imdb": "tt1234567", "tmdb": 99, "tvdb": 7, "mal": 3},
                        "users_recommendations": [
                            {"title":"Related","type":"movie","ids":{"simkl":7,"imdb":"tt7654321"},"year":2020},
                            {"title":"Offline","type":"movie","ids":{"simkl":8}},
                            {"title":"Parent","type":"movie","ids":{"simkl":42,"imdb":"tt1234567"}}
                        ],
                        "similar": [
                            {"title":"Related","type":"movie","ids":{"simkl":7,"imdb":"tt7654321"}}
                        ]
                    }))
                }),
            )
            .route(
                "/movies/8",
                get(|| async {
                    axum::Json(json!({"title":"Offline","ids":{"simkl":8,"imdb":"tt9999999"}}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = crate::test_support::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let service = Service::fixture_public(&format!("http://{address}"));
        let db = test_db();
        assert!(service.public_configured());
        assert!(!service.configured());

        let ids = service.resolve_ids_by_imdb(&db, "tt1234567").await.unwrap();
        assert_eq!(ids.simkl_id, 42);
        assert_eq!(ids.category, "movie");
        assert_eq!(ids.imdb_id.as_deref(), Some("tt1234567"));
        assert_eq!(ids.tmdb_id, Some(99));
        assert_eq!(ids.tvdb_id, Some(7));
        assert_eq!(ids.mal_id, Some(3));

        let cards = service
            .recommendations_for_imdb(&db, MediaKind::Movie, "tt1234567", 24)
            .await;
        assert_eq!(cards.len(), 2, "{cards:?}");
        assert_eq!(cards[0].identity.id, "tt7654321");
        assert_eq!(cards[0].identity.kind, "movie");
        assert_eq!(
            cards[0].identity.ids,
            vec![ExternalId {
                namespace: "imdb".into(),
                value: "tt7654321".into()
            }]
        );
        assert_eq!(
            cards[0].poster.as_deref(),
            Some("https://images.metahub.space/poster/medium/tt7654321/img")
        );
        assert_eq!(cards[1].identity.id, "tt9999999");
        task.abort();
    }

    #[tokio::test]
    async fn a_refused_public_lookup_logs_one_configuration_fault_and_pauses() {
        use axum::response::IntoResponse;
        use axum::routing::get;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tracing::instrument::WithSubscriber;
        for (status, error, imdb) in [
            (StatusCode::UNAUTHORIZED, "user_token_required", "tt1234567"),
            (StatusCode::FORBIDDEN, "forbidden", "tt7654321"),
        ] {
            let calls = Arc::new(AtomicUsize::new(0));
            let count = calls.clone();
            let mock = Router::new()
                .route(
                    "/redirect",
                    get(move || {
                        let count = count.clone();
                        async move {
                            count.fetch_add(1, Ordering::SeqCst);
                            (
                                status,
                                axum::Json(json!({"error": error, "code": status.as_u16()})),
                            )
                                .into_response()
                        }
                    }),
                )
                .fallback(|method: axum::http::Method, uri: axum::http::Uri| async move {
                    if crate::test_support::is_port_probe(&method, uri.path()) {
                        StatusCode::OK
                    } else {
                        StatusCode::NOT_FOUND
                    }
                });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let task = crate::test_support::spawn(async move { axum::serve(listener, mock).await.unwrap() });
            let service = Service::fixture_public(&format!("http://{address}"));
            let db = test_db();
            let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::WARN);
            let (first, second) = async {
                let first = service.resolve_ids_by_imdb(&db, imdb).await;
                let second = service.resolve_ids_by_imdb(&db, "tt9999999").await;
                (first, second)
            }
            .with_subscriber(subscriber)
            .await;
            task.abort();
            assert!(first.is_none(), "{error}");
            assert!(second.is_none(), "{error}");
            assert_eq!(calls.load(Ordering::SeqCst), 1, "{error} was retried for another title");
            let logs = captured.text();
            assert_eq!(
                logs.matches("Simkl refused the application key").count(),
                1,
                "{logs}"
            );
            assert!(logs.contains(error), "{logs}");
            assert!(logs.contains("configuration fault"), "{logs}");
            assert!(!logs.contains("Simkl authorization is required"), "{logs}");
        }
    }

    #[tokio::test]
    async fn a_refused_search_does_not_pause_a_catalog_lookup() {
        use axum::response::IntoResponse;
        use axum::routing::get;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tracing::instrument::WithSubscriber;
        let searches = Arc::new(AtomicUsize::new(0));
        let catalogs = Arc::new(AtomicUsize::new(0));
        let search_count = searches.clone();
        let catalog_count = catalogs.clone();
        let mock = Router::new()
            .route(
                "/search/id",
                get(move || {
                    let count = search_count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::UNAUTHORIZED,
                            axum::Json(json!({"error":"user_token_required","code":401})),
                        )
                            .into_response()
                    }
                }),
            )
            .route(
                "/anime/5000",
                get(move || {
                    let count = catalog_count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({"title":"Attack on Titan","ids":{"simkl":5000}}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = crate::test_support::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let service = Service::fixture_public(&format!("http://{address}"));
        let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::WARN);
        let (search, paused, catalog) = async {
            let search = service
                .public_document("/search/id?kitsu=49927")
                .await
                .is_err();
            let paused = service
                .public_document("/search/id?kitsu=43801")
                .await
                .is_err();
            let catalog = service
                .public_document("/anime/5000?extended=full")
                .await
                .is_ok();
            (search, paused, catalog)
        }
        .with_subscriber(subscriber)
        .await;
        task.abort();
        assert!(search);
        assert!(paused);
        assert!(catalog);
        assert_eq!(searches.load(Ordering::SeqCst), 1);
        assert_eq!(catalogs.load(Ordering::SeqCst), 1);
        let logs = captured.text();
        assert_eq!(
            logs.matches("Simkl refused the application key").count(),
            1,
            "{logs}"
        );
        assert!(logs.contains("user_token_required"), "{logs}");
    }

    #[tokio::test]
    async fn a_stored_redirect_refreshes_when_the_record_no_longer_matches() {
        use axum::response::IntoResponse;
        use axum::routing::get;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let first = Router::new()
            .route(
                "/redirect",
                get(|| async {
                    (
                        StatusCode::MOVED_PERMANENTLY,
                        [(axum::http::header::LOCATION, "https://simkl.com/movies/42/old")],
                    )
                        .into_response()
                }),
            )
            .route(
                "/movies/42",
                get(|| async {
                    axum::Json(json!({"title":"Movie","ids":{"simkl":42,"imdb":"tt1234567"}}))
                }),
            );
        let redirects = Arc::new(AtomicUsize::new(0));
        let count = redirects.clone();
        let second = Router::new()
            .route(
                "/redirect",
                get(move || {
                    let count = count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::MOVED_PERMANENTLY,
                            [(axum::http::header::LOCATION, "https://simkl.com/movies/43/new")],
                        )
                            .into_response()
                    }
                }),
            )
            .route(
                "/movies/42",
                get(|| async {
                    axum::Json(json!({"title":"Other","ids":{"simkl":42,"imdb":"tt9999999"}}))
                }),
            )
            .route(
                "/movies/43",
                get(|| async {
                    axum::Json(json!({"title":"Movie","ids":{"simkl":43,"imdb":"tt1234567"}}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first_address = listener.local_addr().unwrap();
        let first_task = crate::test_support::spawn(async move {
            axum::serve(listener, first).await.unwrap()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second_address = listener.local_addr().unwrap();
        let second_task = crate::test_support::spawn(async move {
            axum::serve(listener, second).await.unwrap()
        });
        let db = test_db();
        let first_service = Service::fixture_public(&format!("http://{first_address}"));
        assert!(
            first_service
                .resolve_ids_by_imdb(&db, "tt1234567")
                .await
                .is_some()
        );
        let second_service = Service::fixture_public(&format!("http://{second_address}"));
        assert!(
            second_service
                .resolve_ids_by_imdb(&db, "tt1234567")
                .await
                .is_some()
        );
        assert_eq!(redirects.load(Ordering::SeqCst), 1);
        assert!(
            second_service
                .resolve_ids_by_imdb(&db, "tt1234567")
                .await
                .is_some()
        );
        assert_eq!(redirects.load(Ordering::SeqCst), 1);
        first_task.abort();
        second_task.abort();
    }

    #[tokio::test]
    async fn a_fresh_redirect_that_never_verifies_is_asked_once_a_day() {
        use axum::response::IntoResponse;
        use axum::routing::get;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let redirects = Arc::new(AtomicUsize::new(0));
        let details = Arc::new(AtomicUsize::new(0));
        let redirect_count = redirects.clone();
        let detail_count = details.clone();
        let mock = Router::new()
            .route(
                "/redirect",
                get(move || {
                    let count = redirect_count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::MOVED_PERMANENTLY,
                            [(axum::http::header::LOCATION, "https://simkl.com/movies/42/other")],
                        )
                            .into_response()
                    }
                }),
            )
            .route(
                "/movies/42",
                get(move || {
                    let count = detail_count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({"title":"Other","ids":{"simkl":42}}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = crate::test_support::spawn(async move {
            axum::serve(listener, mock).await.unwrap()
        });
        let service = Service::fixture_public(&format!("http://{address}"));
        let db = test_db();
        for _ in 0..3 {
            assert!(
                service
                    .resolve_ids_by_imdb(&db, "tt1234567")
                    .await
                    .is_none()
            );
        }
        assert_eq!(redirects.load(Ordering::SeqCst), 1);
        assert_eq!(details.load(Ordering::SeqCst), 1);
        let unknown: i64 = db
            .lock()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM simkl_redirects WHERE namespace='imdb' AND value='tt1234567' AND unknown=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(unknown, 1);
        task.abort();
    }

    #[tokio::test]
    async fn recommendations_without_imdb_ids_do_not_redirect() {
        use axum::extract::{Path, Query};
        use axum::response::IntoResponse;
        use axum::routing::get;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let redirects = Arc::new(AtomicUsize::new(0));
        let details = Arc::new(AtomicUsize::new(0));
        let redirect_count = redirects.clone();
        let detail_count = details.clone();
        let mock = Router::new()
            .route(
                "/redirect",
                get(move |Query(_query): Query<HashMap<String, String>>| {
                    let count = redirect_count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::MOVED_PERMANENTLY,
                            [(axum::http::header::LOCATION, "https://simkl.com/movies/42/parent")],
                        )
                            .into_response()
                    }
                }),
            )
            .route(
                "/movies/:id",
                get(move |Path(id): Path<String>| {
                    let count = detail_count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        if id == "42" {
                            let recommendations: Vec<Value> = (0..30)
                                .map(|index| {
                                    json!({"title":format!("Rec {index}"),"type":"movie","ids":{"simkl":100+index}})
                                })
                                .collect();
                            axum::Json(json!({"title":"Parent","ids":{"simkl":42,"imdb":"tt1234567"},"users_recommendations":recommendations}))
                        } else {
                            let simkl: u64 = id.parse().unwrap_or(0);
                            axum::Json(json!({"title":format!("Rec {simkl}"),"ids":{"simkl":simkl,"imdb":format!("tt{simkl:07}")}}))
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = crate::test_support::spawn(async move {
            axum::serve(listener, mock).await.unwrap()
        });
        let service = Service::fixture_public(&format!("http://{address}"));
        let db = test_db();
        let first = service
            .recommendations_for_imdb(&db, MediaKind::Movie, "tt1234567", 24)
            .await;
        assert!(!first.is_empty(), "{first:?}");
        for (index, card) in first.iter().enumerate() {
            assert_eq!(card.identity.id, format!("tt{:07}", 100 + index));
        }
        let cards = service
            .recommendations_for_imdb(&db, MediaKind::Movie, "tt1234567", 24)
            .await;
        assert_eq!(cards.len(), 24, "{cards:?}");
        assert_eq!(cards[0].identity.id, "tt0000100");
        assert_eq!(cards[23].identity.id, "tt0000123");
        assert_eq!(redirects.load(Ordering::SeqCst), 1, "only the parent redirects");
        assert_eq!(details.load(Ordering::SeqCst), 25, "parent plus 24 cards");
        task.abort();
    }

    #[tokio::test]
    async fn verified_imdb_id_asks_the_remaining_catalog_endpoints_without_redirect() {
        use axum::routing::get;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let redirects = Arc::new(AtomicUsize::new(0));
        let redirect_count = redirects.clone();
        let mock = Router::new()
            .route(
                "/tv/5000",
                get(|| async { axum::Json(json!({"title":"Show","ids":{"simkl":5000}})) }),
            )
            .route(
                "/movies/5000",
                get(|| async {
                    axum::Json(json!({"title":"Show","ids":{"simkl":5000,"imdb":"tt1234567"}}))
                }),
            )
            .route(
                "/redirect",
                get(move || {
                    let count = redirect_count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        StatusCode::NOT_FOUND
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = crate::test_support::spawn(async move {
            axum::serve(listener, mock).await.unwrap()
        });
        let service = Service::fixture_public(&format!("http://{address}"));
        let imdb = match crate::simkl::verified_imdb_id(&service, "tv", 5000).await {
            crate::simkl::VerifiedImdb::Mapped(imdb) => Some(imdb),
            _ => None,
        };
        assert_eq!(imdb.as_deref(), Some("tt1234567"));
        assert_eq!(redirects.load(Ordering::SeqCst), 0);
        task.abort();
    }

    #[tokio::test]
    async fn slow_recommendation_details_fill_progressively_within_the_deadline() {
        use axum::extract::{Path, Query};
        use axum::response::IntoResponse;
        use axum::routing::get;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let redirects = Arc::new(AtomicUsize::new(0));
        let redirect_count = redirects.clone();
        let mock = Router::new()
            .route(
                "/redirect",
                get(move |Query(_query): Query<HashMap<String, String>>| {
                    let count = redirect_count.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::MOVED_PERMANENTLY,
                            [(axum::http::header::LOCATION, "https://simkl.com/movies/42/parent")],
                        )
                            .into_response()
                    }
                }),
            )
            .route(
                "/movies/:id",
                get(move |Path(id): Path<String>| async move {
                    if id == "42" {
                        let recommendations: Vec<Value> = (0..24)
                            .map(|index| {
                                json!({"title":format!("Rec {index}"),"type":"movie","ids":{"simkl":100+index}})
                            })
                            .collect();
                        return axum::Json(json!({"title":"Parent","ids":{"simkl":42,"imdb":"tt1234567"},"users_recommendations":recommendations}));
                    }
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    let simkl: u64 = id.parse().unwrap_or(0);
                    axum::Json(json!({"title":format!("Rec {simkl}"),"ids":{"simkl":simkl,"imdb":format!("tt{simkl:07}")}}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = crate::test_support::spawn(async move {
            axum::serve(listener, mock).await.unwrap()
        });
        let service = Service::fixture_public(&format!("http://{address}"));
        let db = test_db();
        let first = service
            .recommendations_for_imdb(&db, MediaKind::Movie, "tt1234567", 24)
            .await;
        assert!(!first.is_empty(), "some details finish before the deadline");
        assert!(first.len() < 24, "{}", first.len());
        for (index, card) in first.iter().enumerate() {
            assert_eq!(card.identity.id, format!("tt{:07}", 100 + index));
        }
        let second = service
            .recommendations_for_imdb(&db, MediaKind::Movie, "tt1234567", 24)
            .await;
        assert_eq!(second.len(), 24, "{second:?}");
        for (index, card) in second.iter().enumerate() {
            assert_eq!(card.identity.id, format!("tt{:07}", 100 + index));
        }
        assert_eq!(redirects.load(Ordering::SeqCst), 1, "only the parent redirects");
        task.abort();
    }

    #[test]
    fn media_kind_maps_to_simkl_endpoints() {
        assert_eq!(MediaKind::Movie.endpoint(), "movies");
        assert_eq!(MediaKind::Series.endpoint(), "tv");
        assert_eq!(MediaKind::Anime.endpoint(), "anime");
    }
}
