use super::*;
use viptv_engine::{
    identity::{ExternalId, MediaIdentity},
    presentation::Card,
};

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
    pub(crate) async fn resolve_ids_by_imdb(&self, imdb: &str) -> Option<SimklCrossIds> {
        if !self.public_configured() || imdb_id(&Value::String(imdb.into())).is_none() {
            return None;
        }
        let path = format!("/search/id?imdb={imdb}");
        let document = tokio::time::timeout(
            Duration::from_secs(3),
            self.public_document(&path),
        )
        .await
        .ok()?
        .ok()?;
        cross_ids(&document)
    }

    async fn resolve_ids_by_simkl(&self, id: u64) -> Option<SimklCrossIds> {
        if !self.public_configured() || id == 0 {
            return None;
        }
        let path = format!("/search/id?simkl={id}");
        let document = tokio::time::timeout(
            Duration::from_secs(3),
            self.public_document(&path),
        )
        .await
        .ok()?
        .ok()?;
        cross_ids(&document)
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
        kind: MediaKind,
        imdb: &str,
        limit: usize,
    ) -> Vec<Card> {
        if limit == 0 || !self.public_configured() {
            return Vec::new();
        }
        let Some(parent) = self.resolve_ids_by_imdb(imdb).await else {
            return Vec::new();
        };
        let category = if parent.category.is_empty() {
            kind.category()
        } else {
            parent.category.as_str()
        };
        let Some(document) = self.detail_document(category, parent.simkl_id).await else {
            return Vec::new();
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
        let mut cards = futures::stream::iter(values.into_iter().map(|value| async move {
            recommendation_card(self, &value, category, imdb).await
        }))
        .buffer_unordered(4)
        .filter_map(|card| async move { card })
        .collect::<Vec<_>>()
        .await;
        let mut seen = std::collections::HashSet::new();
        cards.retain(|card| seen.insert(card.identity.id.clone()));
        cards.truncate(limit.min(24));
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
            let resolved = tokio::time::timeout(
                Duration::from_secs(2),
                service.resolve_ids_by_simkl(id),
            )
            .await
            .ok()??
            .imdb_id?;
            resolved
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
        use axum::{extract::Query, routing::get, Router};
        let mock = Router::new()
            .route(
                "/search/id",
                get(|Query(query): Query<HashMap<String, String>>| async move {
                    match query.get("imdb").map(String::as_str) {
                        Some("tt1234567") => axum::Json(json!({
                            "simkl": 42,
                            "type": "movie",
                            "imdb": "tt1234567",
                            "tmdb": 99,
                            "tvdb": 7,
                            "mal": 3
                        })),
                        _ if query.get("simkl").map(String::as_str) == Some("8") => {
                            axum::Json(json!({"simkl": 8, "type": "movie", "imdb": "tt9999999"}))
                        }
                        _ => axum::Json(json!({"error": "id_not_found"})),
                    }
                }),
            )
            .route(
                "/movies/42",
                get(|| async {
                    axum::Json(json!({
                        "title": "Parent",
                        "ids": {"simkl": 42, "imdb": "tt1234567"},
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
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = crate::test_support::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let service = Service::fixture_public(&format!("http://{address}"));
        assert!(service.public_configured());
        assert!(!service.configured());

        let ids = service.resolve_ids_by_imdb("tt1234567").await.unwrap();
        assert_eq!(ids.simkl_id, 42);
        assert_eq!(ids.category, "movie");
        assert_eq!(ids.imdb_id.as_deref(), Some("tt1234567"));
        assert_eq!(ids.tmdb_id, Some(99));
        assert_eq!(ids.tvdb_id, Some(7));
        assert_eq!(ids.mal_id, Some(3));

        let cards = service
            .recommendations_for_imdb(MediaKind::Movie, "tt1234567", 24)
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
                    "/search/id",
                    get(move || {
                        let count = count.clone();
                        async move {
                            count.fetch_add(1, Ordering::SeqCst);
                            (status, axum::Json(json!({"error": error, "code": status.as_u16()})))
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
            let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::WARN);
            let (first, second) = async {
                let first = service.resolve_ids_by_imdb(imdb).await;
                let second = service.resolve_ids_by_imdb("tt9999999").await;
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

    #[test]
    fn media_kind_maps_to_simkl_endpoints() {
        assert_eq!(MediaKind::Movie.endpoint(), "movies");
        assert_eq!(MediaKind::Series.endpoint(), "tv");
        assert_eq!(MediaKind::Anime.endpoint(), "anime");
    }
}
