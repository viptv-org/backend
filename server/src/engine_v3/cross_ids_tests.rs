use super::cross_ids::{CrossIds, Service};
use crate::test_support::StoppedClock;
use axum::{http::StatusCode, routing::get, Router};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;
use viptv_engine::identity::ExternalId;

async fn source(body: &'static str) -> String {
    let routes = Router::new()
        .route(
            "/",
            get(move || async move { (StatusCode::OK, body) }),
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
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let base = format!("http://{address}");
    std::mem::forget(task);
    base
}

fn ids(pairs: &[(&str, &str)]) -> Vec<ExternalId> {
    pairs
        .iter()
        .map(|(namespace, value)| ExternalId {
            namespace: (*namespace).into(),
            value: (*value).into(),
        })
        .collect()
}

#[tokio::test]
async fn a_mal_id_resolves_to_anidb_tvdb_tmdb_and_imdb_through_the_fribb_file() {
    let base = source(
        r#"[{"type":"TV","anidb_id":5459,"anilist_id":3269,"kitsu_id":2895,"mal_id":3269,
            "imdb_id":["tt1164545"],"themoviedb_id":{"tv":8864},"tvdb_id":79099,
            "season":{"tvdb":0,"tmdb":0},"episode_offset":{"tvdb":11,"tmdb":11}}]"#,
    )
    .await;
    let service = Arc::new(Service::fixture(&base));
    assert_eq!(
        service.resolve(&ids(&[("mal", "3269")])).await,
        CrossIds {
            mal: Some(3269),
            anilist: Some(3269),
            anidb: Some(5459),
            tvdb: Some(79099),
            tmdb: Some(8864),
            imdb: Some("tt1164545".into()),
            season: None,
            episode_offset: Some(11),
        }
    );
}

#[tokio::test]
async fn an_anilist_id_resolves_to_mal_through_the_fribb_file() {
    let base = source(r#"[{"type":"TV","anidb_id":5459,"anilist_id":3269,"mal_id":3269,"tvdb_id":79099}]"#).await;
    let service = Arc::new(Service::fixture(&base));
    assert_eq!(
        service.resolve(&ids(&[("anilist", "3269")])).await,
        CrossIds {
            mal: Some(3269),
            anilist: Some(3269),
            anidb: Some(5459),
            tvdb: Some(79099),
            tmdb: None,
            imdb: None,
            season: None,
            episode_offset: None,
        }
    );
}

#[tokio::test]
async fn an_anidb_id_resolves_back_to_mal_through_the_fribb_file() {
    let base = source(
        r#"[{"type":"TV","anidb_id":5459,"mal_id":3269,"tvdb_id":79099}]"#,
    )
    .await;
    let service = Arc::new(Service::fixture(&base));
    assert_eq!(
        service.resolve(&ids(&[("anidb", "5459")])).await,
        CrossIds {
            mal: Some(3269),
            anilist: None,
            anidb: Some(5459),
            tvdb: Some(79099),
            tmdb: None,
            imdb: None,
            season: None,
            episode_offset: None,
        }
    );
}

#[tokio::test]
async fn ids_that_are_missing_from_the_file_survive_alongside_the_direct_ids() {
    let base = source(r#"[{"type":"TV","anidb_id":5459,"mal_id":3269,"tvdb_id":79099}]"#).await;
    let service = Arc::new(Service::fixture(&base));
    assert_eq!(
        service
            .resolve(&ids(&[("tvdb", "91021"), ("tmdb", "44298")]))
            .await,
        CrossIds {
            mal: None,
            anilist: None,
            anidb: None,
            tvdb: Some(91021),
            tmdb: Some(44298),
            imdb: None,
            season: None,
            episode_offset: None,
        }
    );
}

#[tokio::test]
async fn an_unreachable_mapping_keeps_the_direct_ids() {
    let service = Arc::new(Service::fixture("http://127.0.0.1:1"));
    assert_eq!(
        service.resolve(&ids(&[("mal", "3269")])).await,
        CrossIds {
            mal: Some(3269),
            anilist: None,
            anidb: None,
            tvdb: None,
            tmdb: None,
            imdb: None,
            season: None,
            episode_offset: None,
        }
    );
}

#[tokio::test]
async fn an_odd_row_leaves_the_rest_of_the_file_readable() {
    let base = source(
        r#"[{"type":"TV","mal_id":101,"tvdb_id":201,"season":{"tvdb":1},"episode_offset":{"tvdb":-1}},
            {"type":"TV","mal_id":"102","tvdb_id":202},
            {"type":"TV","mal_id":103,"tvdb_id":203,"imdb_id":null},
            "a note",
            {"type":"TV","mal_id":3269,"tvdb_id":79099}]"#,
    )
    .await;
    let service = Arc::new(Service::fixture(&base));
    for (mal, tvdb) in [("3269", Some(79099)), ("101", Some(201)), ("102", None)] {
        let resolved = service.resolve(&ids(&[("mal", mal)])).await;
        assert_eq!((resolved.tvdb, resolved.episode_offset), (tvdb, None), "{mal}");
    }
}

pub(super) struct Held {
    pub(super) base: String,
    answers: tokio::sync::mpsc::UnboundedSender<(StatusCode, String)>,
    downloads: Arc<AtomicUsize>,
    started: Arc<tokio::sync::Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Held {
    pub(super) async fn started(&self) {
        self.started.notified().await;
    }

    pub(super) fn reply(&self, status: StatusCode, body: String) {
        self.answers.send((status, body)).unwrap();
    }

    pub(super) fn answer(&self, status: StatusCode, mal: u64, tvdb: u64) {
        self.reply(status, format!(r#"[{{"type":"TV","mal_id":{mal},"tvdb_id":{tvdb}}}]"#));
    }

    pub(super) fn downloads(&self) -> usize {
        self.downloads.load(Ordering::SeqCst)
    }
}

pub(super) async fn held() -> Held {
    let (answers, waiting) = tokio::sync::mpsc::unbounded_channel::<(StatusCode, String)>();
    let waiting = Arc::new(tokio::sync::Mutex::new(waiting));
    let downloads = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(tokio::sync::Notify::new());
    let (count, arrived) = (downloads.clone(), started.clone());
    let routes = Router::new().fallback(move |uri: axum::http::Uri| {
        let asked = uri.path().starts_with("/held");
        if asked {
            count.fetch_add(1, Ordering::SeqCst);
            arrived.notify_one();
        }
        let waiting = waiting.clone();
        async move {
            if asked {
                waiting.lock().await.recv().await.unwrap()
            } else {
                (StatusCode::OK, String::new())
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/held", listener.local_addr().unwrap());
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    Held {
        base,
        answers,
        downloads,
        started,
        task,
    }
}

async fn tvdb(service: &Arc<Service>, mal: &str) -> Option<u64> {
    service.resolve(&ids(&[("mal", mal)])).await.tvdb
}

#[tokio::test]
async fn a_slow_mapping_is_downloaded_once_for_every_request_that_wants_it() {
    let mapping = held().await;
    let service = Arc::new(Service::fixture(&mapping.base));
    let given_up = {
        let service = service.clone();
        crate::test_support::spawn(async move { tvdb(&service, "101").await })
    };
    mapping.started().await;
    given_up.abort();
    assert!(given_up.await.is_err());
    let answer = async {
        tokio::task::yield_now().await;
        mapping.answer(StatusCode::OK, 101, 201);
    };
    let (first, second, ()) = tokio::join!(tvdb(&service, "101"), tvdb(&service, "101"), answer);
    assert_eq!((first, second), (Some(201), Some(201)));
    assert_eq!(mapping.downloads(), 1);
}

#[tokio::test]
async fn a_hanging_mapping_holds_a_request_for_a_few_seconds_and_still_lands() {
    let mapping = held().await;
    let service = Arc::new(Service::fixture(&mapping.base));
    let waiting = {
        let service = service.clone();
        crate::test_support::spawn(async move {
            let asked = tokio::time::Instant::now();
            let cross = service.resolve(&ids(&[("mal", "101"), ("tmdb", "301")])).await;
            (cross.tmdb, cross.tvdb, asked.elapsed())
        })
    };
    mapping.started().await;
    tokio::time::pause();
    let (direct, mapped, waited) = waiting.await.unwrap();
    tokio::time::resume();
    assert_eq!((direct, mapped), (Some(301), None));
    assert!(waited < Duration::from_secs(4), "{waited:?}");
    mapping.answer(StatusCode::OK, 101, 201);
    assert_eq!(tvdb(&service, "101").await, Some(201));
    assert_eq!(mapping.downloads(), 1);
}

#[tokio::test]
async fn a_day_old_mapping_answers_while_the_next_one_downloads() {
    let mapping = held().await;
    let service = Arc::new(Service::fixture(&mapping.base));
    mapping.answer(StatusCode::OK, 101, 201);
    assert_eq!(tvdb(&service, "101").await, Some(201));
    mapping.started().await;
    StoppedClock::new().pass(Duration::from_secs(24 * 60 * 60)).await;
    let asked = tokio::time::timeout(Duration::from_secs(5), tvdb(&service, "101")).await;
    assert_eq!(asked, Ok(Some(201)));
    mapping.started().await;
    assert_eq!(tvdb(&service, "101").await, Some(201));
    mapping.answer(StatusCode::OK, 101, 202);
    crate::test_support::eventually("the new mapping", async || {
        (tvdb(&service, "101").await == Some(202)).then_some(())
    })
    .await;
    assert_eq!(mapping.downloads(), 2);
    StoppedClock::new().pass(Duration::from_secs(24 * 60 * 60)).await;
    mapping.answer(StatusCode::BAD_GATEWAY, 101, 203);
    assert_eq!(tvdb(&service, "101").await, Some(202));
    mapping.started().await;
    assert_eq!(tvdb(&service, "101").await, Some(202));
}

#[tokio::test]
async fn a_failed_download_is_not_repeated_by_every_request() {
    let mapping = held().await;
    let service = Arc::new(Service::fixture(&mapping.base));
    for _ in 0..4 {
        mapping.answer(StatusCode::BAD_GATEWAY, 101, 201);
    }
    for _ in 0..3 {
        assert_eq!(tvdb(&service, "101").await, None);
    }
    assert_eq!(mapping.downloads(), 1);
}

#[tokio::test]
async fn a_failed_download_is_tried_again_by_the_time_an_app_has_asked_four_times() {
    let mapping = held().await;
    let service = Arc::new(Service::fixture(&mapping.base));
    mapping.answer(StatusCode::BAD_GATEWAY, 101, 201);
    assert_eq!(tvdb(&service, "101").await, None);
    StoppedClock::new().pass(Duration::from_secs(2 + 5 + 15)).await;
    mapping.answer(StatusCode::OK, 101, 201);
    assert_eq!(tvdb(&service, "101").await, Some(201));
    assert_eq!(mapping.downloads(), 2);
}

#[tokio::test]
#[ignore = "downloads the pinned mapping; run it after changing the pinned commit"]
async fn the_pinned_mapping_loads() {
    let service = Arc::new(Service::from_env().unwrap());
    let resolved = service.resolve(&ids(&[("mal", "3269")])).await;
    assert_eq!((resolved.tvdb, resolved.imdb.as_deref()), (Some(79099), Some("tt1164545")));
}
