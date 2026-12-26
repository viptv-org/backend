use super::anime_show_tests::stack;
use super::segments::{
    animeskip_segments, animeskip_shows_for, answer, choose, parse, parse_skipdb, parse_theintrodb, target, Service, Target,
};
use crate::{auth, test_support::StoppedClock, ResourceLease};
use axum::{
    extract::{Path, RawQuery},
    http::StatusCode,
    routing::{get, post},
    Router,
};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;
use viptv_engine::presentation::Card;

struct Source {
    base: String,
    reads: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Source {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn source(rows: Value) -> Source {
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let routes = Router::new()
        .route(
            "/v2/skip-times/:mal/:episode",
            get(
                move |Path((mal, episode)): Path<(String, String)>, RawQuery(query): RawQuery| {
                    let count = count.clone();
                    let rows = rows.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        let query = query.unwrap_or_default();
                        assert!(
                            query.contains("types[]=op")
                                && query.contains("types[]=ed")
                                && query.contains("types[]=mixed-op")
                                && query.contains("types[]=mixed-ed")
                                && query.contains("types[]=recap")
                                && query.contains("episodeLength=0"),
                            "{query}"
                        );
                        let key = format!("{mal}/{episode}");
                        match rows.get(key.as_str()) {
                            Some(results) => (
                                StatusCode::OK,
                                axum::Json(json!({"found":true,"results":results,"message":"Successfully found skip times","statusCode":200})),
                            ),
                            None => (
                                StatusCode::NOT_FOUND,
                                axum::Json(json!({"found":false,"results":[],"message":"No skip times found","statusCode":404})),
                            ),
                        }
                    }
                },
            ),
        )
        .route("/", get(|| async { StatusCode::OK }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    Source {
        base: format!("http://{address}"),
        reads,
        task,
    }
}

async fn fribb(mut body: Value) -> Source {
    body.as_array_mut().unwrap().push(json!({"type":"TV","mal_id":99999,"tvdb_id":79999}));
    let routes = Router::new()
        .route("/", get(move || async move { (StatusCode::OK, axum::Json(body.clone())) }))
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
    Source {
        base: format!("http://{address}"),
        reads: Arc::new(AtomicUsize::new(0)),
        task,
    }
}

async fn segments_fake(path: &str, body: Value) -> Source {
    let routes = Router::new()
        .route(path, get(move || async move { (StatusCode::OK, axum::Json(body.clone())) }))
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
    Source {
        base: format!("http://{address}"),
        reads: Arc::new(AtomicUsize::new(0)),
        task,
    }
}

fn fixture_rows() -> Value {
    json!({
        "38524/10": [
            {"interval":{"startTime":310.571,"endTime":400.571},"skipType":"op","skipId":"op","episodeLength":1443.984},
            {"interval":{"startTime":1290.0,"endTime":1380.0},"skipType":"ed","skipId":"ed","episodeLength":1443.984}
        ]
    })
}

fn lease() -> ResourceLease {
    ResourceLease {
        policy_revision: 0,
        principal: auth::Principal::Account {
            account_id: 1,
            role: "owner".into(),
            profile_id: Some(1),
            session_id: Some("s1".into()),
        },
        session_id: Some("s1".into()),
    }
}

fn ids() -> Value {
    json!([
        {"namespace":"imdb","value":"tt2560140"},
        {"namespace":"tvdb","value":"267440"},
        {"namespace":"tmdb","value":"1429"},
        {"namespace":"mal","value":"38524"},
        {"namespace":"anilist","value":"104578"}
    ])
}

fn episode_card(season: u32, episode: u32) -> Card {
    serde_json::from_value(json!({
        "identity":{"id":"tt2560140","kind":"series","ids":ids(),"episode":{"order":"aired","season":season,"episode":episode},"edition":null},
        "provider_id":"simkl","title":"Attack on Titan Season 3 Part 2","subtitle":null,"description":null,
        "poster":null,"landscape":null,"logo":null,"progress":null,"badges":[],
        "parent_identity":{"id":"tt2560140","kind":"series","ids":ids(),"episode":null,"edition":null}
    }))
    .unwrap()
}

#[test]
fn skip_types_convert_to_milliseconds_prefer_pure_over_mixed_and_ignore_impossible_intervals() {
    let document = json!({"found":true,"results":[
        {"interval":{"startTime":300.0,"endTime":390.0},"skipType":"mixed-op"},
        {"interval":{"startTime":310.571,"endTime":400.571},"skipType":"op"},
        {"interval":{"startTime":1290.0,"endTime":1380.0},"skipType":"ed"},
        {"interval":{"startTime":400.0,"endTime":500.0},"skipType":"mixed-op"},
        {"interval":{"startTime":1280.0,"endTime":1370.0},"skipType":"mixed-ed"},
        {"interval":{"startTime":0.0,"endTime":30.0},"skipType":"recap"},
        {"interval":{"startTime":100.0,"endTime":90.0},"skipType":"ed"},
        {"interval":{"startTime":-5.0,"endTime":10.0},"skipType":"op"},
        {"interval":{"startTime":"1","endTime":10.0},"skipType":"ed"}
    ]});
    assert_eq!(
        wire(choose(parse(&document), None)),
        json!([
            {"kind":"recap","start_ms":0,"end_ms":30000},
            {"kind":"intro","start_ms":310571,"end_ms":400571},
            {"kind":"credits","start_ms":1290000,"end_ms":1380000}
        ])
    );
    let mixed_only = json!({"found":true,"results":[
        {"interval":{"startTime":1300.5,"endTime":1390.0},"skipType":"mixed-ed"},
        {"interval":{"startTime":80.0,"endTime":170.0},"skipType":"mixed-op"},
        {"interval":{"startTime":90.0,"endTime":180.0},"skipType":"mixed-op"}
    ]});
    assert_eq!(
        wire(choose(parse(&mixed_only), None)),
        json!([
            {"kind":"intro","start_ms":80000,"end_ms":170000,"mixed":true},
            {"kind":"credits","start_ms":1300500,"end_ms":1390000,"mixed":true}
        ])
    );
    assert!(parse(&json!({"found":false,"results":[]})).is_empty());
    assert!(parse(&json!({"statusCode":500})).is_empty());
}

#[tokio::test]
async fn a_known_episode_returns_its_opening_and_credits_and_an_unknown_one_returns_none() {
    let source = source(fixture_rows()).await;
    let service = Service::fixture(Some(&source.base), None, None, None);
    let target = Target {
        season: None,
        episode: 10,
        mal: Some(38524),
        anilist: None,
        release_episode: Some(10),
        tvdb: None,
        tmdb: None,
        imdb: None,
        unplaced: false,
    };
    assert_eq!(
        serde_json::to_value(service.lookup(&target, None).await).unwrap(),
        json!([
            {"kind":"intro","start_ms":310571,"end_ms":400571},
            {"kind":"credits","start_ms":1290000,"end_ms":1380000}
        ])
    );
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
    service.lookup(&target, None).await;
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
    let empty = Target {
        season: None,
        episode: 11,
        mal: Some(38524),
        anilist: None,
        release_episode: Some(11),
        tvdb: None,
        tmdb: None,
        imdb: None,
        unplaced: false,
    };
    assert!(service.lookup(&empty, None).await.is_empty());
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
    assert!(service
        .lookup(&Target {
            season: None,
            episode: 1,
            mal: Some(0),
            anilist: None,
            release_episode: Some(1),
            tvdb: None,
            tmdb: None,
            imdb: None,
            unplaced: false,
        }, None)
        .await
        .is_empty());
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_upstream_failure_reports_no_segments_and_backs_off() {
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let routes = Router::new()
        .route(
            "/v2/skip-times/:mal/:episode",
            get(move || {
                let count = count.clone();
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    StatusCode::INTERNAL_SERVER_ERROR
                }
            }),
        )
        .route("/", get(|| async { StatusCode::OK }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let service = Service::fixture(Some(&format!("http://{address}")), None, None, None);
    let target = Target {
        season: None,
        episode: 10,
        mal: Some(38524),
        anilist: None,
        release_episode: Some(10),
        tvdb: None,
        tmdb: None,
        imdb: None,
        unplaced: false,
    };
    assert!(service.lookup(&target, None).await.is_empty());
    assert!(service.lookup(&target, None).await.is_empty());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    task.abort();
}

fn wire(segments: impl serde::Serialize) -> Value {
    serde_json::to_value(segments).unwrap()
}

#[test]
fn theintrodb_groups_timestamps_mapping_nulls_to_media_bounds() {
    let document = json!({
        "tvdb_id":71663,"type":"tv","season":1,"episode":1,
        "intro":[{"start_ms":null,"end_ms":24716}],
        "credits":[{"start_ms":1320000,"end_ms":null}],
        "recap":[{"start_ms":90000,"end_ms":80000}]
    });
    assert_eq!(
        wire(parse_theintrodb(&document)),
        json!([
            {"kind":"intro","start_ms":0,"end_ms":24716},
            {"kind":"credits","start_ms":1320000,"end_ms":1920000,"open_ended":true}
        ])
    );
}

#[test]
fn theintrodb_keeps_only_an_outro_without_an_end() {
    for (name, document) in [
        ("an intro", json!({"intro":[{"start_ms":90000,"end_ms":null}]})),
        ("a recap", json!({"recap":[{"start_ms":5000,"end_ms":null}]})),
        ("an empty pair", json!({"credits":[{"start_ms":0,"end_ms":0}]})),
        ("an outro with no start", json!({"credits":[{"start_ms":null,"end_ms":null}]})),
        ("an outro over the whole episode", json!({"credits":[{"start_ms":0,"end_ms":null}]})),
        ("an unreadable end", json!({"credits":[{"start_ms":1320000,"end_ms":"later"}]})),
    ] {
        assert_eq!(wire(parse_theintrodb(&document)), json!([]), "{name}");
    }
    assert_eq!(
        wire(parse_theintrodb(&json!({
            "intro":[{"start_ms":90000,"end_ms":null},{"start_ms":95000,"end_ms":180000}],
            "credits":[{"start_ms":0,"end_ms":0},{"start_ms":1320000,"end_ms":null}]
        }))),
        json!([
            {"kind":"intro","start_ms":95000,"end_ms":180000},
            {"kind":"credits","start_ms":1320000,"end_ms":1920000,"open_ended":true}
        ])
    );
}

#[test]
fn skipdb_keeps_an_outro_without_an_end() {
    let document = json!({"segments":{
        "intro":{"start_ms":229500,"end_ms":null},
        "recap":{"start_ms":0,"end_ms":null},
        "outro":{"start_ms":3434000,"end_ms":null}
    }});
    assert_eq!(
        wire(parse_skipdb(&document)),
        json!([{"kind":"credits","start_ms":3434000,"end_ms":4034000,"open_ended":true}])
    );
}

#[test]
fn skipdb_maps_outro_to_credits_and_ignores_preview() {
    let document = json!({
        "imdb_id":"tt0903747","season":1,"episode":1,
        "segments":{
            "intro":{"start_ms":229500,"end_ms":246500,"confidence":0.75},
            "recap":null,
            "outro":{"start_ms":3434000,"end_ms":3500000,"confidence":0.75},
            "preview":{"start_ms":3500000,"end_ms":3520000,"confidence":0.5}
        }
    });
    assert_eq!(
        wire(parse_skipdb(&document)),
        json!([
            {"kind":"intro","start_ms":229500,"end_ms":246500},
            {"kind":"credits","start_ms":3434000,"end_ms":3500000}
        ])
    );
}

#[tokio::test]
async fn theintrodb_adapter_serves_segments_from_a_fake_server() {
    let source = segments_fake(
        "/media",
        json!({"tvdb_id":71663,"type":"tv","season":1,"episode":1,"intro":[{"start_ms":1000,"end_ms":90000}],"credits":[{"start_ms":1320000,"end_ms":1380000}]}),
    )
    .await;
    let service = Service::fixture(None, None, Some(&source.base), None);
    let target = Target {
        season: Some(1),
        episode: 1,
        mal: None,
        anilist: None,
        release_episode: None,
        tvdb: Some(71663),
        tmdb: None,
        imdb: None,
        unplaced: false,
    };
    assert_eq!(
        serde_json::to_value(service.lookup(&target, None).await).unwrap(),
        json!([
            {"kind":"intro","start_ms":1000,"end_ms":90000},
            {"kind":"credits","start_ms":1320000,"end_ms":1380000}
        ])
    );
}

#[tokio::test]
async fn skipdb_adapter_serves_segments_from_a_fake_server() {
    let source = segments_fake(
        "/api/segments",
        json!({
            "segments":{
                "intro":{"start_ms":229500,"end_ms":246500},
                "recap":null,
                "outro":{"start_ms":3434000,"end_ms":3500000},
                "preview":null
            }
        }),
    )
    .await;
    let service = Service::fixture(None, None, None, Some(&source.base));
    let target = Target {
        season: Some(1),
        episode: 1,
        mal: None,
        anilist: None,
        release_episode: None,
        tvdb: None,
        tmdb: None,
        imdb: Some("tt0903747".into()),
        unplaced: false,
    };
    assert_eq!(
        serde_json::to_value(service.lookup(&target, None).await).unwrap(),
        json!([
            {"kind":"intro","start_ms":229500,"end_ms":246500},
            {"kind":"credits","start_ms":3434000,"end_ms":3500000}
        ])
    );
}

#[tokio::test]
async fn two_sources_merge_in_priority_order_one_segment_per_kind() {
    let theintrodb = segments_fake(
        "/media",
        json!({"tvdb_id":71663,"type":"tv","season":1,"episode":1,"intro":[{"start_ms":1000,"end_ms":90000}]}),
    )
    .await;
    let skipdb = segments_fake(
        "/api/segments",
        json!({
            "segments":{
                "intro":{"start_ms":500,"end_ms":80000},
                "recap":{"start_ms":0,"end_ms":30000},
                "outro":{"start_ms":1300000,"end_ms":1390000},
                "preview":null
            }
        }),
    )
    .await;
    let service = Service::fixture(None, None, Some(&theintrodb.base), Some(&skipdb.base));
    let target = Target {
        season: Some(1),
        episode: 1,
        mal: None,
        anilist: None,
        release_episode: None,
        tvdb: Some(71663),
        tmdb: Some(46260),
        imdb: Some("tt0903747".into()),
        unplaced: false,
    };
    assert_eq!(
        serde_json::to_value(service.lookup(&target, None).await).unwrap(),
        json!([
            {"kind":"recap","start_ms":0,"end_ms":30000},
            {"kind":"intro","start_ms":1000,"end_ms":90000},
            {"kind":"credits","start_ms":1300000,"end_ms":1390000}
        ])
    );
}

#[tokio::test]
async fn an_anime_episode_asks_for_its_mal_release_episode_and_serves_both_segments() {
    let (mut app, stack_task) = stack().await;
    let source = source(fixture_rows()).await;
    let fribb = fribb(json!([])).await;
    app.segments = Arc::new(Service::fixture(Some(&source.base), None, None, None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    let card = episode_card(3, 22);
    let resolved = target(&app, &lease(), &card).await.unwrap();
    assert_eq!(resolved.mal, Some(38524));
    assert_eq!(resolved.release_episode, Some(10));
    assert_eq!(
        answer(&app, &lease(), Some(&card), None).await.unwrap(),
        json!({"segments":[
            {"kind":"intro","start_ms":310571,"end_ms":400571},
            {"kind":"credits","start_ms":1290000,"end_ms":1380000}
        ]})
    );
    assert_eq!(
        answer(&app, &lease(), Some(&episode_card(3, 23)), None).await.unwrap(),
        json!({"segments":[]})
    );
    assert_eq!(answer(&app, &lease(), None, None).await.unwrap(), json!({"segments":[]}));
    stack_task.abort();
}

#[tokio::test]
async fn episode_zero_and_an_absent_season_still_name_a_target() {
    let (mut app, stack_task) = stack().await;
    let source = source(fixture_rows()).await;
    let fribb = fribb(json!([])).await;
    app.segments = Arc::new(Service::fixture(Some(&source.base), None, None, None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    let prologue = episode_card(3, 0);
    let resolved = target(&app, &lease(), &prologue).await.unwrap();
    assert_eq!(resolved.season, Some(3));
    assert_eq!(resolved.episode, 0);
    assert_eq!(resolved.mal, Some(38524));
    let mut flat = episode_card(3, 23);
    flat.identity.episode.as_mut().unwrap().season = None;
    let resolved = target(&app, &lease(), &flat).await.unwrap();
    assert_eq!(resolved.season, Some(1));
    assert_eq!(resolved.episode, 23);
    assert_eq!(answer(&app, &lease(), Some(&prologue), None).await.unwrap(), json!({"segments":[]}));
    stack_task.abort();
}

#[tokio::test]
async fn an_episode_card_whose_own_ids_are_opaque_uses_its_parent_show() {
    let (mut app, stack_task) = stack().await;
    let source = source(fixture_rows()).await;
    let fribb = fribb(json!([])).await;
    app.segments = Arc::new(Service::fixture(Some(&source.base), None, None, None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    let mut card = episode_card(3, 22);
    card.identity.ids = vec![viptv_engine::identity::ExternalId {
        namespace: "opaque".into(),
        value: "release-1x10".into(),
    }];
    let resolved = target(&app, &lease(), &card).await.unwrap();
    assert_eq!(resolved.mal, Some(38524));
    assert_eq!(resolved.release_episode, Some(10));
    assert_eq!(
        answer(&app, &lease(), Some(&card), None).await.unwrap(),
        json!({"segments":[
            {"kind":"intro","start_ms":310571,"end_ms":400571},
            {"kind":"credits","start_ms":1290000,"end_ms":1380000}
        ]})
    );
    stack_task.abort();
}
fn show_episode_card(id: &str, show_ids: Value, season: u32, episode: u32) -> Card {
    serde_json::from_value(json!({
        "identity":{"id":format!("{id}:{season}:{episode}"),"kind":"series","ids":[],"episode":{"order":"aired","season":season,"episode":episode},"edition":null},
        "provider_id":"cinemeta","title":"Episode","subtitle":null,"description":null,
        "poster":null,"landscape":null,"logo":null,"progress":null,"badges":[],
        "parent_identity":{"id":id,"kind":"series","ids":show_ids,"episode":null,"edition":null}
    }))
    .unwrap()
}

fn shippuden_card(season: u32, episode: u32) -> Card {
    show_episode_card(
        "tt0988824",
        json!([
            {"namespace":"imdb","value":"tt0988824"},
            {"namespace":"tmdb","value":"31910"},
            {"namespace":"tvdb","value":"79824"}
        ]),
        season,
        episode,
    )
}

fn shippuden_fribb() -> Value {
    json!([
        {"type":"TV","mal_id":1735,"anilist_id":1735,"tvdb_id":79824,"themoviedb_id":{"tv":31910},"imdb_id":["tt0988824"]},
        {"type":"MOVIE","mal_id":2472,"anilist_id":2472,"tvdb_id":79824,"themoviedb_id":{"tv":31910},"imdb_id":["tt0988982"],"season":{"tvdb":0,"tmdb":0}},
        {"type":"OVA","mal_id":10075,"anilist_id":10075,"tvdb_id":79824,"themoviedb_id":{"tv":31910},"imdb_id":["tt0988824"],"season":{"tvdb":0,"tmdb":0}}
    ])
}

fn shippuden_rows() -> Value {
    json!({
        "1735/72": [
            {"interval":{"startTime":90.0,"endTime":180.0},"skipType":"op","skipId":"op","episodeLength":1420.0}
        ]
    })
}

#[tokio::test]
async fn a_show_episode_without_anime_ids_asks_aniskip_for_its_listed_release_episode() {
    let (mut app, stack_task) = stack().await;
    let source = source(shippuden_rows()).await;
    let fribb = fribb(shippuden_fribb()).await;
    app.segments = Arc::new(Service::fixture(Some(&source.base), None, None, None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    let card = shippuden_card(4, 1);
    let resolved = target(&app, &lease(), &card).await.unwrap();
    assert_eq!(resolved.mal, Some(1735));
    assert_eq!(resolved.anilist, Some(1735));
    assert_eq!(resolved.release_episode, Some(72));
    assert_eq!((resolved.season, resolved.episode), (Some(4), 1));
    assert_eq!(resolved.tvdb, Some(79824));
    assert_eq!(
        answer(&app, &lease(), Some(&card), None).await.unwrap(),
        json!({"segments":[{"kind":"intro","start_ms":90000,"end_ms":180000}]})
    );
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
    stack_task.abort();
}

#[tokio::test]
async fn a_show_episode_the_anime_episode_list_does_not_name_asks_for_no_release_episode() {
    let (mut app, stack_task) = stack().await;
    let source = source(shippuden_rows()).await;
    let fribb = fribb(shippuden_fribb()).await;
    app.segments = Arc::new(Service::fixture(Some(&source.base), None, None, None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    for card in [shippuden_card(4, 3), shippuden_card(1, 1), shippuden_card(0, 1)] {
        let resolved = target(&app, &lease(), &card).await.unwrap();
        assert_eq!(resolved.release_episode, None);
        assert_eq!(answer(&app, &lease(), Some(&card), None).await.unwrap(), json!({"segments":[]}));
    }
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);
    stack_task.abort();
}

#[tokio::test]
async fn two_anime_entries_listing_the_same_show_episode_ask_for_no_release_episode() {
    let (mut app, stack_task) = stack().await;
    let source = source(json!({"99001/1": [], "99002/1": []})).await;
    let fribb = fribb(json!([
        {"type":"TV","mal_id":99001,"anilist_id":99001,"tvdb_id":79900,"themoviedb_id":{"tv":7990},"imdb_id":["tt5559900"]},
        {"type":"TV","mal_id":99002,"anilist_id":99002,"tvdb_id":79900,"themoviedb_id":{"tv":7990},"imdb_id":["tt5559900"]}
    ]))
    .await;
    app.segments = Arc::new(Service::fixture(Some(&source.base), None, None, None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    let card = show_episode_card(
        "tt5559900",
        json!([
            {"namespace":"imdb","value":"tt5559900"},
            {"namespace":"tvdb","value":"79900"}
        ]),
        1,
        1,
    );
    let resolved = target(&app, &lease(), &card).await.unwrap();
    assert_eq!(resolved.release_episode, None);
    assert_eq!(answer(&app, &lease(), Some(&card), None).await.unwrap(), json!({"segments":[]}));
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);
    stack_task.abort();
}

#[tokio::test]
async fn a_split_cour_show_episode_reaches_the_cour_whose_season_and_episode_list_name_it() {
    let (mut app, stack_task) = stack().await;
    let source = source(fixture_rows()).await;
    let fribb = fribb(json!([
        {"type":"TV","mal_id":16498,"anilist_id":16498,"tvdb_id":267440,"themoviedb_id":{"tv":1429},"imdb_id":["tt2560140"],"season":{"tvdb":1}},
        {"type":"TV","mal_id":35760,"anilist_id":99147,"tvdb_id":267440,"themoviedb_id":{"tv":1429},"imdb_id":["tt2560140"],"season":{"tvdb":3}},
        {"type":"TV","mal_id":38524,"anilist_id":104578,"tvdb_id":267440,"themoviedb_id":{"tv":1429},"imdb_id":["tt2560140"],"season":{"tvdb":3},"episode_offset":{"tvdb":12}}
    ]))
    .await;
    app.segments = Arc::new(Service::fixture(Some(&source.base), None, None, None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    let card = show_episode_card(
        "tt2560140",
        json!([
            {"namespace":"imdb","value":"tt2560140"},
            {"namespace":"tvdb","value":"267440"},
            {"namespace":"tmdb","value":"1429"}
        ]),
        3,
        22,
    );
    let resolved = target(&app, &lease(), &card).await.unwrap();
    assert_eq!(resolved.mal, Some(38524));
    assert_eq!(resolved.anilist, Some(104578));
    assert_eq!(resolved.release_episode, Some(10));
    assert_eq!(
        answer(&app, &lease(), Some(&card), None).await.unwrap(),
        json!({"segments":[
            {"kind":"intro","start_ms":310571,"end_ms":400571},
            {"kind":"credits","start_ms":1290000,"end_ms":1380000}
        ]})
    );
    stack_task.abort();
}

fn animeskip_listed(id: &str, service: &str, url: &str) -> Value {
    json!({"id":id,"deletedAt":null,"externalLinks":[{"service":service,"url":url}]})
}

#[test]
fn an_animeskip_show_is_used_only_when_its_anilist_link_names_the_anime_asked_for() {
    let other = animeskip_listed("other", "anilist.co", "https://anilist.co/anime/9104578");
    let mut deleted = animeskip_listed("deleted", "anilist.co", "https://anilist.co/anime/104578");
    deleted["deletedAt"] = json!("2026-01-01T00:00:00Z");
    for (service, url, used) in [
        ("anilist.co", "https://anilist.co/anime/104578", true),
        ("ANILIST", "https://anilist.co/anime/104578", true),
        ("anilist.co", "https://anilist.co/anime/104578/", true),
        ("anilist.co", "https://anilist.co/anime/104578/A-Made-Up-Show?tab=staff#top", true),
        ("anilist.co", "https://anilist.co/anime/1045781", false),
        ("anilist.co", "https://anilist.co/anime/10457", false),
        ("anilist.co", "https://anilist.co/manga/104578", false),
        ("anilist.co", "https://anilist.co/manga/1/anime/104578", false),
        ("anilist.co", "https://anilist.co.example/anime/104578", false),
        ("anilist.co", "anime/104578", false),
        ("example.com", "https://anilist.co/anime/104578", false),
    ] {
        let shows = [other.clone(), deleted.clone(), animeskip_listed("asked-for", service, url)];
        let document = json!({"data":{"findShowsByExternalId":shows}});
        assert_eq!(
            animeskip_shows_for(&document, 104578),
            if used { vec!["asked-for".to_owned()] } else { Vec::new() },
            "{service} {url}"
        );
    }
    let unlinked = json!({"data":{"findShowsByExternalId":[{"id":"unlinked","deletedAt":null,"externalLinks":[]},{"id":"unlinked","deletedAt":null}]}});
    assert_eq!(animeskip_shows_for(&unlinked, 104578), Vec::<String>::new());
    let first = animeskip_listed("first", "anilist.co", "https://anilist.co/anime/104578");
    let repeated = animeskip_listed("first", "anilist.co", "https://anilist.co/anime/104578");
    let second = animeskip_listed("second", "anilist.co", "https://anilist.co/anime/104578");
    let third = animeskip_listed("third", "anilist.co", "https://anilist.co/anime/104578");
    let fourth = animeskip_listed("fourth", "anilist.co", "https://anilist.co/anime/104578");
    let document = json!({"data":{"findShowsByExternalId":[first, repeated, second, third, fourth]}});
    assert_eq!(animeskip_shows_for(&document, 104578), vec!["first", "second", "third"]);
}

async fn animeskip_source(episodes: Value) -> Source {
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let routes = Router::new()
        .route(
            "/graphql",
            post(
                move |headers: axum::http::HeaderMap, body: String| {
                    let count = count.clone();
                    let episodes = episodes.clone();
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(
                            headers
                                .get("x-client-id")
                                .and_then(|value| value.to_str().ok()),
                            Some(super::segments::ANIMESKIP_CLIENT_ID)
                        );
                        let body: Value = serde_json::from_str(&body).unwrap();
                        let query = body["query"].as_str().unwrap();
                        let data = if query.contains("findShowsByExternalId") {
                            assert_eq!(body["variables"]["serviceId"], "104578");
                            json!({"findShowsByExternalId":[animeskip_listed("show-1", "anilist.co", "https://anilist.co/anime/104578")]})
                        } else {
                            assert!(query.contains("findEpisodesByShowId"), "{query}");
                            assert_eq!(body["variables"]["showId"], "show-1");
                            json!({"findEpisodesByShowId": episodes})
                        };
                        (StatusCode::OK, axum::Json(json!({"data": data})))
                    }
                },
            ),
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
    Source {
        base: format!("http://{address}/graphql"),
        reads,
        task,
    }
}

async fn animeskip_shows_source(
    shows: Value,
    episodes: Value,
) -> (Source, Arc<std::sync::Mutex<Vec<String>>>) {
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = asked.clone();
    let routes = Router::new()
        .route(
            "/graphql",
            post(move |body: String| {
                let count = count.clone();
                let recorded = recorded.clone();
                let shows = shows.clone();
                let episodes = episodes.clone();
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    let body: Value = serde_json::from_str(&body).unwrap();
                    let query = body["query"].as_str().unwrap();
                    let data = if query.contains("findShowsByExternalId") {
                        json!({"findShowsByExternalId": shows})
                    } else {
                        assert!(query.contains("findEpisodesByShowId"), "{query}");
                        let show = body["variables"]["showId"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        recorded.lock().unwrap().push(show.clone());
                        let rows = episodes.get(show.as_str()).cloned().unwrap_or_else(|| json!([]));
                        json!({"findEpisodesByShowId": rows})
                    };
                    (StatusCode::OK, axum::Json(json!({"data": data})))
                }
            }),
        )
        .fallback(|method: axum::http::Method| async move {
            if method.is_safe() {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            }
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    (
        Source {
            base: format!("http://{address}/graphql"),
            reads,
            task,
        },
        asked,
    )
}

async fn attack_on_titan_fribb() -> Source {
    fribb(json!([
        {"type":"TV","mal_id":16498,"anilist_id":16498,"tvdb_id":267440,"themoviedb_id":{"tv":1429},"imdb_id":["tt2560140"],"season":{"tvdb":1}},
        {"type":"TV","mal_id":35760,"anilist_id":99147,"tvdb_id":267440,"themoviedb_id":{"tv":1429},"imdb_id":["tt2560140"],"season":{"tvdb":3}},
        {"type":"TV","mal_id":38524,"anilist_id":104578,"tvdb_id":267440,"themoviedb_id":{"tv":1429},"imdb_id":["tt2560140"],"season":{"tvdb":3},"episode_offset":{"tvdb":12}}
    ]))
    .await
}

async fn recording_animeskip_source(
    episodes: Value,
) -> (Source, Arc<std::sync::Mutex<Vec<String>>>) {
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = asked.clone();
    let routes = Router::new()
        .route(
            "/graphql",
            post(move |body: String| {
                let count = count.clone();
                let recorded = recorded.clone();
                let episodes = episodes.clone();
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    let body: Value = serde_json::from_str(&body).unwrap();
                    let query = body["query"].as_str().unwrap();
                    let data = if query.contains("findShowsByExternalId") {
                        recorded.lock().unwrap().push(
                            body["variables"]["serviceId"]
                                .as_str()
                                .unwrap_or_default()
                                .to_owned(),
                        );
                        json!({"findShowsByExternalId":[{"id":"show-1","deletedAt":null}]})
                    } else {
                        assert!(query.contains("findEpisodesByShowId"), "{query}");
                        json!({"findEpisodesByShowId": episodes})
                    };
                    (StatusCode::OK, axum::Json(json!({"data": data})))
                }
            }),
        )
        .fallback(|method: axum::http::Method| async move {
            if method.is_safe() {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            }
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    (
        Source {
            base: format!("http://{address}/graphql"),
            reads,
            task,
        },
        asked,
    )
}

#[tokio::test]
async fn a_show_mapped_to_several_fribb_entries_asks_animeskip_for_no_mismatched_anime() {
    let (mut app, stack_task) = stack().await;
    let (source, asked) = recording_animeskip_source(animeskip_episodes()).await;
    let fribb = attack_on_titan_fribb().await;
    app.segments = Arc::new(Service::fixture(None, Some(&source.base), None, None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    let card = show_episode_card(
        "tt2560140",
        json!([
            {"namespace":"imdb","value":"tt2560140"},
            {"namespace":"tvdb","value":"267440"},
            {"namespace":"tmdb","value":"1429"}
        ]),
        2,
        1,
    );
    let resolved = target(&app, &lease(), &card).await.unwrap();
    assert_eq!(resolved.mal, None);
    assert_eq!(resolved.anilist, None);
    assert_eq!(answer(&app, &lease(), Some(&card), None).await.unwrap(), json!({"segments":[]}));
    assert!(asked.lock().unwrap().is_empty());
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);
    stack_task.abort();
}

#[tokio::test]
async fn a_show_mapped_to_one_fribb_entry_still_asks_animeskip_for_its_anime() {
    let (mut app, stack_task) = stack().await;
    let source = animeskip_source(json!([
        {"season":"3","number":"23","absoluteNumber":"23","deletedAt":null,"timestamps":[
            {"at":90.0,"type":{"name":"Intro"}},
            {"at":180.0,"type":{"name":"Canon"}}
        ]}
    ]))
    .await;
    let fribb = fribb(json!([
        {"type":"TV","mal_id":38524,"anilist_id":104578,"tvdb_id":267440,"themoviedb_id":{"tv":1429},"imdb_id":["tt2560140"],"season":{"tvdb":3},"episode_offset":{"tvdb":12}}
    ]))
    .await;
    app.segments = Arc::new(Service::fixture(None, Some(&source.base), None, None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    let card = show_episode_card(
        "tt2560140",
        json!([
            {"namespace":"imdb","value":"tt2560140"},
            {"namespace":"tvdb","value":"267440"},
            {"namespace":"tmdb","value":"1429"}
        ]),
        3,
        23,
    );
    let resolved = target(&app, &lease(), &card).await.unwrap();
    assert_eq!(resolved.mal, Some(38524));
    assert_eq!(resolved.anilist, Some(104578));
    assert_eq!(resolved.release_episode, None);
    assert_eq!(
        answer(&app, &lease(), Some(&card), None).await.unwrap(),
        json!({"segments":[{"kind":"intro","start_ms":90000,"end_ms":180000}]})
    );
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
    stack_task.abort();
}

fn animeskip_episodes() -> Value {
    json!([
        {"season":"1","number":"9","absoluteNumber":"9","deletedAt":null,"timestamps":[
            {"at":300.0,"type":{"name":"Intro"}}
        ]},
        {"season":"1","number":"10","absoluteNumber":"10","deletedAt":null,"timestamps":[
            {"at":0.0,"type":{"name":"Recap"}},
            {"at":24.5,"type":{"name":"Canon"}},
            {"at":90.0,"type":{"name":"Intro"}},
            {"at":180.0,"type":{"name":"Canon"}},
            {"at":1290.0,"type":{"name":"Credits"}},
            {"at":1350.0,"type":{"name":"Canon"}}
        ]}
    ])
}

fn animeskip_target() -> Target {
    Target {
        season: Some(3),
        episode: 22,
        mal: Some(38524),
        anilist: Some(104578),
        release_episode: Some(10),
        tvdb: None,
        tmdb: None,
        imdb: None,
        unplaced: false,
    }
}

#[test]
fn animeskip_timestamps_end_at_the_next_timestamp_and_ignore_unknown_types() {
    let document = json!({"data":{"findEpisodesByShowId":[
        {"season":"1","number":"10","absoluteNumber":"10","deletedAt":null,"timestamps":[
            {"at":1290.0,"type":{"name":"Credits"}},
            {"at":0.0,"type":{"name":"Recap"}},
            {"at":24.5,"type":{"name":"Canon"}},
            {"at":90.0,"type":{"name":"Intro"}},
            {"at":180.0,"type":{"name":"Canon"}},
            {"at":1350.0,"type":{"name":"Mixed Credits"}},
            {"at":1380.0,"type":{"name":"Canon"}},
            {"at":1400.0,"type":{"name":"Preview"}},
            {"at":-4.0,"type":{"name":"Intro"}}
        ]}
    ]}});
    assert_eq!(
        wire(animeskip_segments(&document, &animeskip_target())),
        json!([
            {"kind":"recap","start_ms":0,"end_ms":24500},
            {"kind":"intro","start_ms":90000,"end_ms":180000},
            {"kind":"credits","start_ms":1290000,"end_ms":1350000}
        ])
    );
    assert_eq!(
        animeskip_segments(&json!({"data":{"findEpisodesByShowId":[]}}), &animeskip_target()),
        None
    );
    let runaway = json!({"data":{"findEpisodesByShowId":[
        {"season":"3","number":"10","deletedAt":null,"timestamps":[
            {"at":90.0,"type":{"name":"Intro"}},
            {"at":900.0,"type":{"name":"Canon"}}
        ]}
    ]}});
    assert_eq!(animeskip_segments(&runaway, &animeskip_target()), None);
    let deleted = json!({"data":{"findEpisodesByShowId":[
        {"season":"3","number":"10","deletedAt":"2024-01-01T00:00:00Z","timestamps":[
            {"at":90.0,"type":{"name":"Intro"}},
            {"at":180.0,"type":{"name":"Canon"}}
        ]}
    ]}});
    assert_eq!(animeskip_segments(&deleted, &animeskip_target()), None);
}

fn animeskip_document(timestamps: Value) -> Value {
    json!({"data":{"findEpisodesByShowId":[
        {"season":"1","number":"10","absoluteNumber":"10","deletedAt":null,"timestamps":timestamps}
    ]}})
}

#[test]
fn animeskip_keeps_an_outro_that_no_later_timestamp_ends() {
    let document = animeskip_document(json!([
        {"at":90.0,"type":{"name":"Intro"}},
        {"at":180.0,"type":{"name":"Canon"}},
        {"at":1330.03,"type":{"name":"Credits"}}
    ]));
    assert_eq!(
        wire(animeskip_segments(&document, &animeskip_target())),
        json!([
            {"kind":"intro","start_ms":90000,"end_ms":180000},
            {"kind":"credits","start_ms":1330030,"end_ms":1930030,"open_ended":true}
        ])
    );
    for (name, timestamps) in [
        ("an intro", json!([{"at":90.0,"type":{"name":"Intro"}}])),
        ("a recap", json!([{"at":0.0,"type":{"name":"Recap"}}])),
        ("an outro over the whole episode", json!([{"at":0.0,"type":{"name":"Credits"}}])),
        ("an unknown type", json!([{"at":1330.0,"type":{"name":"Preview"}}])),
    ] {
        assert_eq!(animeskip_segments(&animeskip_document(timestamps), &animeskip_target()), None, "{name}");
    }
}

#[test]
fn animeskip_falls_back_to_the_season_coordinates_when_no_release_episode_is_known() {
    let document = json!({"data":{"findEpisodesByShowId":[
        {"season":"2","number":"1","deletedAt":null,"timestamps":[
            {"at":10.0,"type":{"name":"Intro"}},
            {"at":100.0,"type":{"name":"Canon"}}
        ]},
        {"season":"2","number":"2","deletedAt":null,"timestamps":[
            {"at":20.0,"type":{"name":"Intro"}},
            {"at":110.0,"type":{"name":"Canon"}}
        ]}
    ]}});
    let coordinates = Target {
        season: Some(2),
        episode: 2,
        mal: None,
        anilist: Some(104578),
        release_episode: None,
        tvdb: None,
        tmdb: None,
        imdb: None,
        unplaced: false,
    };
    assert_eq!(
        wire(animeskip_segments(&document, &coordinates)),
        json!([{"kind":"intro","start_ms":20000,"end_ms":110000}])
    );
    let missing = Target {
        season: Some(2),
        episode: 3,
        mal: None,
        anilist: Some(104578),
        release_episode: None,
        tvdb: None,
        tmdb: None,
        imdb: None,
        unplaced: false,
    };
    assert_eq!(animeskip_segments(&document, &missing), None);
}

#[test]
fn an_animeskip_show_that_lists_several_seasons_answers_only_for_the_one_that_plays() {
    let listed = |season: Value, number: &str, at: u64| {
        json!({"season":season,"number":number,"absoluteNumber":null,"deletedAt":null,"timestamps":[
            {"at":at,"type":{"name":"Intro"}},
            {"at":at + 90,"type":{"name":"Canon"}}
        ]})
    };
    let mut counted = listed(json!("66"), "3", 80);
    counted["absoluteNumber"] = json!("8");
    let mut empty = listed(json!("1"), "20", 0);
    empty["timestamps"] = json!([]);
    let second_half = Target {
        season: Some(1),
        episode: 20,
        release_episode: Some(8),
        ..animeskip_target()
    };
    let other = listed(json!("2"), "8", 20);
    for (name, episodes, start_ms) in [
        ("the season's own number", [other.clone(), listed(json!("1"), "8", 10), listed(json!("1"), "20", 50)], Some(50_000)),
        ("a count over all seasons", [counted, other.clone(), listed(json!("1"), "20", 50)], Some(50_000)),
        ("an entry without times first", [other.clone(), empty, listed(json!("1"), "20", 50)], Some(50_000)),
        ("the release's number", [other.clone(), listed(json!("1"), "8", 10), listed(json!("1"), "9", 60)], Some(10_000)),
        ("no season", [other.clone(), listed(Value::Null, "8", 30), listed(Value::Null, "9", 60)], Some(30_000)),
        ("other seasons", [other, listed(json!("66"), "8", 40), listed(json!("66"), "20", 70)], None),
    ] {
        let document = json!({"data":{"findEpisodesByShowId":episodes}});
        let found = animeskip_segments(&document, &second_half).map(|segments| segments[0].start_ms);
        assert_eq!(found, start_ms, "{name}");
    }
}

#[tokio::test]
async fn the_animeskip_adapter_asks_the_anilist_show_and_serves_the_episode() {
    let source = animeskip_source(animeskip_episodes()).await;
    let service = Service::fixture(None, Some(&source.base), None, None);
    assert_eq!(
        serde_json::to_value(service.lookup(&animeskip_target(), None).await).unwrap(),
        json!([
            {"kind":"recap","start_ms":0,"end_ms":24500},
            {"kind":"intro","start_ms":90000,"end_ms":180000},
            {"kind":"credits","start_ms":1290000,"end_ms":1350000}
        ])
    );
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
    service.lookup(&animeskip_target(), None).await;
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
    let unknown = Target {
        season: Some(3),
        episode: 23,
        mal: Some(38524),
        anilist: Some(104578),
        release_episode: Some(11),
        tvdb: None,
        tmdb: None,
        imdb: None,
        unplaced: false,
    };
    assert!(service.lookup(&unknown, None).await.is_empty());
    assert_eq!(source.reads.load(Ordering::SeqCst), 4);
}

fn animeskip_duplicate_shows() -> Value {
    json!([
        animeskip_listed("show-empty", "anilist.co", "https://anilist.co/anime/104578"),
        animeskip_listed("show-times", "anilist.co", "https://anilist.co/anime/104578")
    ])
}

fn animeskip_known_segments() -> Value {
    json!([
        {"kind":"recap","start_ms":0,"end_ms":24500},
        {"kind":"intro","start_ms":90000,"end_ms":180000},
        {"kind":"credits","start_ms":1290000,"end_ms":1350000}
    ])
}

#[tokio::test]
async fn animeskip_tries_the_next_show_when_the_first_lists_no_episodes() {
    let (source, asked) = animeskip_shows_source(
        animeskip_duplicate_shows(),
        json!({"show-times": animeskip_episodes()}),
    )
    .await;
    let service = Service::fixture(None, Some(&source.base), None, None);
    assert_eq!(
        serde_json::to_value(service.lookup(&animeskip_target(), None).await).unwrap(),
        animeskip_known_segments()
    );
    assert_eq!(*asked.lock().unwrap(), vec!["show-empty".to_string(), "show-times".to_string()]);
    assert_eq!(source.reads.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn animeskip_tries_the_next_show_when_the_first_episode_has_no_times() {
    let silent = json!([
        {"season":"1","number":"10","absoluteNumber":"10","deletedAt":null,"timestamps":[]}
    ]);
    let (source, asked) = animeskip_shows_source(
        animeskip_duplicate_shows(),
        json!({"show-empty": silent, "show-times": animeskip_episodes()}),
    )
    .await;
    let service = Service::fixture(None, Some(&source.base), None, None);
    assert_eq!(
        serde_json::to_value(service.lookup(&animeskip_target(), None).await).unwrap(),
        animeskip_known_segments()
    );
    assert_eq!(*asked.lock().unwrap(), vec!["show-empty".to_string(), "show-times".to_string()]);
    assert_eq!(source.reads.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn animeskip_keeps_the_first_show_that_has_the_episode() {
    let (source, asked) = animeskip_shows_source(
        animeskip_duplicate_shows(),
        json!({"show-empty": animeskip_episodes(), "show-times": animeskip_episodes()}),
    )
    .await;
    let service = Service::fixture(None, Some(&source.base), None, None);
    assert_eq!(
        serde_json::to_value(service.lookup(&animeskip_target(), None).await).unwrap(),
        animeskip_known_segments()
    );
    assert_eq!(*asked.lock().unwrap(), vec!["show-empty".to_string()]);
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn animeskip_tries_three_shows_at_most_and_caches_the_miss() {
    let shows = json!([
        animeskip_listed("show-1", "anilist.co", "https://anilist.co/anime/104578"),
        animeskip_listed("show-2", "anilist.co", "https://anilist.co/anime/104578"),
        animeskip_listed("show-3", "anilist.co", "https://anilist.co/anime/104578"),
        animeskip_listed("show-4", "anilist.co", "https://anilist.co/anime/104578")
    ]);
    let (source, asked) =
        animeskip_shows_source(shows, json!({"show-4": animeskip_episodes()})).await;
    let service = Service::fixture(None, Some(&source.base), None, None);
    assert!(service.lookup(&animeskip_target(), None).await.is_empty());
    assert_eq!(*asked.lock().unwrap(), vec!["show-1".to_string(), "show-2".to_string(), "show-3".to_string()]);
    assert_eq!(source.reads.load(Ordering::SeqCst), 4);
    assert!(service.lookup(&animeskip_target(), None).await.is_empty());
    assert_eq!(*asked.lock().unwrap(), vec!["show-1".to_string(), "show-2".to_string(), "show-3".to_string()]);
    assert_eq!(source.reads.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn animeskip_stays_off_unless_enabled_and_an_anilist_id_is_known() {
    let source = animeskip_source(animeskip_episodes()).await;
    let off = Service::fixture(None, None, None, None);
    assert!(off.lookup(&animeskip_target(), None).await.is_empty());
    let service = Service::fixture(None, Some(&source.base), None, None);
    let unmapped = Target {
        season: Some(3),
        episode: 22,
        mal: Some(38524),
        anilist: None,
        release_episode: Some(10),
        tvdb: None,
        tmdb: None,
        imdb: None,
        unplaced: false,
    };
    assert!(service.lookup(&unmapped, None).await.is_empty());
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn animeskip_merges_after_aniskip_and_fills_the_kinds_it_lacks() {
    let aniskip = source(fixture_rows()).await;
    let animeskip = animeskip_source(json!([
        {"season":"1","number":"10","absoluteNumber":"10","deletedAt":null,"timestamps":[
            {"at":0.0,"type":{"name":"Recap"}},
            {"at":20.0,"type":{"name":"Canon"}},
            {"at":95.0,"type":{"name":"Intro"}},
            {"at":185.0,"type":{"name":"Canon"}}
        ]}
    ]))
    .await;
    let service = Service::fixture(Some(&aniskip.base), Some(&animeskip.base), None, None);
    assert_eq!(
        serde_json::to_value(service.lookup(&animeskip_target(), None).await).unwrap(),
        json!([
            {"kind":"recap","start_ms":0,"end_ms":20000},
            {"kind":"intro","start_ms":310571,"end_ms":400571},
            {"kind":"credits","start_ms":1290000,"end_ms":1380000}
        ])
    );
}

#[tokio::test]
async fn a_source_without_an_outro_leaves_it_to_a_later_source() {
    let aniskip = source(json!({"38524/10": [
        {"interval":{"startTime":310.571,"endTime":400.571},"skipType":"op"}
    ]}))
    .await;
    let animeskip = animeskip_source(json!([
        {"season":"1","number":"10","absoluteNumber":"10","deletedAt":null,"timestamps":[
            {"at":95.0,"type":{"name":"Intro"}},
            {"at":185.0,"type":{"name":"Canon"}}
        ]}
    ]))
    .await;
    let theintrodb = segments_fake("/media", json!({"credits":[{"start_ms":1330030,"end_ms":null}]})).await;
    let service = Service::fixture(Some(&aniskip.base), Some(&animeskip.base), Some(&theintrodb.base), None);
    let target = Target { tvdb: Some(71663), ..animeskip_target() };
    let expected = json!([
        {"kind":"intro","start_ms":310571,"end_ms":400571},
        {"kind":"credits","start_ms":1330030,"end_ms":1930030,"open_ended":true}
    ]);
    assert_eq!(wire(service.lookup(&target, None).await), expected);
    assert_eq!(wire(service.lookup(&target, None).await), expected);
}

#[tokio::test]
async fn an_outro_without_an_end_leaves_it_to_a_later_source_that_knows_the_end() {
    let animeskip = animeskip_source(json!([
        {"season":"1","number":"10","absoluteNumber":"10","deletedAt":null,"timestamps":[
            {"at":1290.0,"type":{"name":"Credits"}}
        ]}
    ]))
    .await;
    let theintrodb = segments_fake("/media", json!({"credits":[{"start_ms":1291000,"end_ms":1381000}]})).await;
    let service = Service::fixture(None, Some(&animeskip.base), Some(&theintrodb.base), None);
    let target = Target { tvdb: Some(71663), ..animeskip_target() };
    assert_eq!(
        wire(service.lookup(&target, None).await),
        json!([{"kind":"credits","start_ms":1291000,"end_ms":1381000}])
    );
}

async fn served(sources: [Value; 4], length_ms: Option<u64>) -> Value {
    let [aniskip, animeskip, theintrodb, skipdb] = sources;
    let (mut app, stack_task) = stack().await;
    let fribb = fribb(json!([])).await;
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    let aniskip = source(json!({"38524/10": aniskip})).await;
    let animeskip = animeskip_source(json!([
        {"season":"1","number":"10","absoluteNumber":"10","deletedAt":null,"timestamps":animeskip}
    ]))
    .await;
    let theintrodb = segments_fake("/media", theintrodb).await;
    let skipdb = segments_fake("/api/segments", json!({"segments":skipdb})).await;
    app.segments = Arc::new(Service::fixture(
        Some(&aniskip.base),
        Some(&animeskip.base),
        Some(&theintrodb.base),
        Some(&skipdb.base),
    ));
    let answer = answer(&app, &lease(), Some(&episode_card(3, 22)), length_ms).await.unwrap();
    stack_task.abort();
    answer["segments"].clone()
}

#[tokio::test]
async fn a_row_that_cannot_be_right_leaves_its_kind_to_the_next_row() {
    let outro = json!({"outro":{"start_ms":1332000,"end_ms":1422000}});
    let right = json!([{"kind":"credits","start_ms":1332000,"end_ms":1422000}]);
    for (name, sources, expected) in [
        (
            "an outro long before the end",
            [
                json!([{"interval":{"startTime":534.6,"endTime":624.6},"skipType":"ed","episodeLength":1422.0}]),
                json!([]),
                json!({}),
                outro.clone(),
            ],
            right.clone(),
        ),
        (
            "an outro long before the length its own source states",
            [
                json!([{"interval":{"startTime":775.7,"endTime":869.1},"skipType":"ed","episodeLength":1422.0}]),
                json!([]),
                json!({}),
                json!({}),
            ],
            json!([]),
        ),
        (
            "a mixed outro long before the end",
            [
                json!([{"interval":{"startTime":24.4,"endTime":114.4},"skipType":"mixed-ed","episodeLength":1422.0}]),
                json!([]),
                json!({}),
                outro.clone(),
            ],
            right.clone(),
        ),
        (
            "an outro before a later one of the same source",
            [
                json!([]),
                json!([]),
                json!({"credits":[{"start_ms":263514,"end_ms":311812},{"start_ms":1332000,"end_ms":1422000}]}),
                json!({}),
            ],
            right.clone(),
        ),
        (
            "an intro in the last third",
            [
                json!([{"interval":{"startTime":1332.0,"endTime":1422.0},"skipType":"ed","episodeLength":1480.0}]),
                json!([{"at":1230.0,"type":{"name":"New Intro"}},{"at":1320.0,"type":{"name":"Canon"}}]),
                json!({"intro":[{"start_ms":1270167,"end_ms":1330014}]}),
                json!({}),
            ],
            right.clone(),
        ),
        (
            "a recap in the last third",
            [
                json!([{"interval":{"startTime":1332.0,"endTime":1422.0},"skipType":"ed","episodeLength":1480.0}]),
                json!([]),
                json!({}),
                json!({"recap":{"start_ms":1316500,"end_ms":1328400}}),
            ],
            right.clone(),
        ),
        (
            "a start below 0",
            [
                json!([{"interval":{"startTime":-5.0,"endTime":90.0},"skipType":"op","episodeLength":1422.0}]),
                json!([{"at":-1375.0,"type":{"name":"Intro"}},{"at":90.0,"type":{"name":"Canon"}}]),
                json!({"intro":[{"start_ms":-1375000,"end_ms":90000}],"recap":[{"start_ms":-1,"end_ms":30000}]}),
                json!({"intro":{"start_ms":-5000,"end_ms":90000}}),
            ],
            json!([]),
        ),
    ] {
        assert_eq!(served(sources, None).await, expected, "{name}");
    }
}

#[tokio::test]
async fn rows_at_the_edge_of_what_real_answers_hold_are_served() {
    assert_eq!(
        served(
            [
                json!([
                    {"interval":{"startTime":640.0,"endTime":730.0},"skipType":"op","episodeLength":1422.0},
                    {"interval":{"startTime":1066.0,"endTime":1156.0},"skipType":"mixed-ed","episodeLength":1422.0}
                ]),
                json!([{"at":656.4,"type":{"name":"Recap"}},{"at":664.9,"type":{"name":"Canon"}}]),
                json!({}),
                json!({}),
            ],
            None
        )
        .await,
        json!([
            {"kind":"intro","start_ms":640000,"end_ms":730000},
            {"kind":"recap","start_ms":656400,"end_ms":664900},
            {"kind":"credits","start_ms":1066000,"end_ms":1156000,"mixed":true}
        ])
    );
}

#[tokio::test]
async fn the_playing_files_length_decides_where_a_row_can_be() {
    let rows = || {
        [
            json!([]),
            json!([]),
            json!({}),
            json!({"intro":{"start_ms":900000,"end_ms":990000},"outro":{"start_ms":1200000,"end_ms":1290000}}),
        ]
    };
    let intro = json!({"kind":"intro","start_ms":900000,"end_ms":990000});
    let outro = json!({"kind":"credits","start_ms":1200000,"end_ms":1290000});
    assert_eq!(served(rows(), None).await, json!([intro, outro]));
    assert_eq!(served(rows(), Some(1_300_000)).await, json!([outro]));
    assert_eq!(served(rows(), Some(2_500_000)).await, json!([intro]));
}

#[tokio::test]
#[ignore = "asks the real SkipDB; run it to see whether its address or its answers changed"]
async fn the_real_skipdb_answers_at_its_address() {
    let service = Service::fixture(None, None, None, Some(super::segments::SKIPDB_BASE));
    let target = Target {
        season: Some(1),
        episode: 1,
        mal: None,
        anilist: None,
        release_episode: None,
        tvdb: None,
        tmdb: None,
        imdb: Some("tt0903747".into()),
        unplaced: false,
    };
    let segments = wire(service.lookup(&target, None).await);
    let kinds: Vec<&str> = segments.as_array().unwrap().iter().filter_map(|segment| segment["kind"].as_str()).collect();
    assert_eq!(kinds, ["intro", "credits"], "{segments}");
}

fn twin_cour_card(episode: u32) -> Card {
    show_episode_card(
        "tt5559900",
        json!([
            {"namespace":"imdb","value":"tt5559900"},
            {"namespace":"tmdb","value":"7990"},
            {"namespace":"tvdb","value":"79900"}
        ]),
        1,
        episode,
    )
}

fn unlisted_cour(mal: u64, place: Value) -> Value {
    let mut entry = json!({"type":"TV","mal_id":mal,"anilist_id":mal,"tvdb_id":79900,"themoviedb_id":{"tv":7990},"imdb_id":["tt5559900"]});
    for (key, value) in place.as_object().unwrap() {
        entry[key] = value.clone();
    }
    entry
}

#[tokio::test]
async fn a_cour_without_an_episode_list_is_counted_by_the_id_mapping() {
    let (mut app, stack_task) = stack().await;
    let source = source(json!({
        "99011/1": [{"interval":{"startTime":1290.0,"endTime":1380.0},"skipType":"ed"}],
        "99012/1": [{"interval":{"startTime":1300.0,"endTime":1390.0},"skipType":"ed"}]
    }))
    .await;
    let fribb = fribb(json!([
        unlisted_cour(99011, json!({"season":{"tvdb":1}})),
        unlisted_cour(99012, json!({"season":{"tvdb":1},"episode_offset":{"tvdb":1}})),
        unlisted_cour(99013, json!({"season":{"tvdb":2}}))
    ]))
    .await;
    app.segments = Arc::new(Service::fixture(Some(&source.base), None, None, None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    for (episode, mal, start_ms) in [(1, 99011, 1290000), (2, 99012, 1300000)] {
        let card = twin_cour_card(episode);
        let resolved = target(&app, &lease(), &card).await.unwrap();
        assert_eq!((resolved.mal, resolved.anilist, resolved.release_episode), (Some(mal), Some(mal), Some(1)));
        assert_eq!(
            answer(&app, &lease(), Some(&card), None).await.unwrap(),
            json!({"segments":[{"kind":"credits","start_ms":start_ms,"end_ms":start_ms + 90000}]})
        );
    }
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
    stack_task.abort();
}

#[tokio::test]
async fn an_id_mapping_that_does_not_place_one_cour_names_no_release_episode() {
    let (mut app, stack_task) = stack().await;
    for (name, entries) in [
        ("no season", json!([unlisted_cour(99011, json!({}))])),
        ("another season", json!([unlisted_cour(99011, json!({"season":{"tvdb":2}}))])),
        ("a later start", json!([unlisted_cour(99011, json!({"season":{"tvdb":1},"episode_offset":{"tvdb":12}}))])),
        ("a start before the season", json!([unlisted_cour(99011, json!({"season":{"tvdb":1},"episode_offset":{"tvdb":-1}}))])),
        ("another show", json!([unlisted_cour(99011, json!({"season":{"tvdb":1},"imdb_id":["tt5559901"]}))])),
        ("two cours at one place", json!([
            unlisted_cour(99011, json!({"season":{"tvdb":1}})),
            unlisted_cour(99012, json!({"season":{"tvdb":1}}))
        ])),
    ] {
        let fribb = fribb(entries).await;
        app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
        let resolved = target(&app, &lease(), &twin_cour_card(2)).await.unwrap();
        assert_eq!(resolved.release_episode, None, "{name}");
    }
    stack_task.abort();
}

#[tokio::test]
async fn an_anime_episode_asks_animeskip_with_its_anilist_show_and_release_episode() {
    let (mut app, stack_task) = stack().await;
    let source = animeskip_source(animeskip_episodes()).await;
    let fribb = fribb(json!([])).await;
    app.segments = Arc::new(Service::fixture(None, Some(&source.base), None, None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    let card = episode_card(3, 22);
    let resolved = target(&app, &lease(), &card).await.unwrap();
    assert_eq!(resolved.anilist, Some(104578));
    assert_eq!(resolved.release_episode, Some(10));
    assert_eq!(
        answer(&app, &lease(), Some(&card), None).await.unwrap(),
        json!({"segments":[
            {"kind":"recap","start_ms":0,"end_ms":24500},
            {"kind":"intro","start_ms":90000,"end_ms":180000},
            {"kind":"credits","start_ms":1290000,"end_ms":1350000}
        ]})
    );
    stack_task.abort();
}

async fn by_title(app: &crate::App, token: Option<&str>, body: String) -> (StatusCode, Value) {
    use tower::ServiceExt;
    let mut request = axum::http::Request::builder()
        .method("POST")
        .uri("/api/segments")
        .header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = crate::router(app.clone())
        .oneshot(request.body(axum::body::Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn title_body(card: &Card) -> String {
    json!({ "card": card }).to_string()
}

#[tokio::test]
async fn a_title_lookup_answers_what_the_playback_route_answers_for_the_same_card() {
    let (mut app, stack_task) = stack().await;
    let source = source(fixture_rows()).await;
    let fribb = fribb(json!([])).await;
    app.segments = Arc::new(Service::fixture(Some(&source.base), None, None, None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    for card in [episode_card(3, 22), episode_card(3, 23)] {
        let (status, value) = by_title(&app, Some("member-token-1"), title_body(&card)).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value, answer(&app, &lease(), Some(&card), None).await.unwrap());
    }
    let (_, known) = by_title(&app, Some("member-token-1"), title_body(&episode_card(3, 22))).await;
    assert_eq!(
        known,
        json!({"segments":[
            {"kind":"intro","start_ms":310571,"end_ms":400571},
            {"kind":"credits","start_ms":1290000,"end_ms":1380000}
        ]})
    );
    let mut movie = episode_card(3, 22);
    movie.identity.episode = None;
    movie.parent_identity = None;
    let (status, value) = by_title(&app, Some("member-token-1"), title_body(&movie)).await;
    assert_eq!((status, value), (StatusCode::OK, json!({"segments":[]})));
    stack_task.abort();
}

fn asked(app: &crate::App, card: Card) -> tokio::task::JoinHandle<(StatusCode, Value)> {
    let app = app.clone();
    crate::test_support::spawn(async move { by_title(&app, Some("member-token-1"), title_body(&card)).await })
}

fn an_intro() -> Value {
    json!({"segments":[{"kind":"intro","start_ms":90000,"end_ms":180000}]})
}

#[tokio::test]
async fn a_hanging_id_mapping_leaves_the_times_that_arrive_without_it() {
    let (mut app, stack_task) = stack().await;
    let mapping = super::cross_ids_tests::held().await;
    let theintrodb = segments_fake("/media", json!({"intro":[{"start_ms":90000,"end_ms":180000}]})).await;
    app.segments = Arc::new(Service::fixture(None, None, Some(&theintrodb.base), None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&mapping.base));
    let clock = StoppedClock::new();
    let asked = asked(&app, twin_cour_card(1));
    mapping.started().await;
    clock.pass(Duration::from_secs(3)).await;
    assert_eq!(asked.await.unwrap(), (StatusCode::OK, an_intro()));
    stack_task.abort();
}

#[tokio::test]
async fn a_hanging_id_mapping_and_a_hanging_source_still_leave_what_is_known_in_time() {
    let (mut app, stack_task) = stack().await;
    let mapping = super::cross_ids_tests::held().await;
    let theintrodb = segments_fake("/media", json!({"intro":[{"start_ms":90000,"end_ms":180000}]})).await;
    let skipdb = super::cross_ids_tests::held().await;
    let service = Service::fixture(None, None, Some(&theintrodb.base), Some(&skipdb.base));
    let known = Target {
        season: Some(1),
        episode: 1,
        mal: None,
        anilist: None,
        release_episode: None,
        tvdb: Some(79900),
        tmdb: None,
        imdb: None,
        unplaced: false,
    };
    assert_eq!(json!({"segments": service.lookup(&known, None).await}), an_intro());
    app.segments = Arc::new(service);
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&mapping.base));
    let clock = StoppedClock::new();
    let asked = asked(&app, twin_cour_card(1));
    mapping.started().await;
    clock.pass(Duration::from_secs(7)).await;
    assert_eq!(asked.await.unwrap(), (StatusCode::OK, an_intro()));
    stack_task.abort();
}

#[tokio::test]
async fn an_episode_that_takes_too_long_to_place_keeps_the_times_its_own_ids_find() {
    let (mut app, stack_task) = stack().await;
    let fribb = fribb(json!([
        unlisted_cour(99011, json!({"season":{"tvdb":1}})),
        unlisted_cour(99012, json!({"season":{"tvdb":1},"episode_offset":{"tvdb":1}}))
    ]))
    .await;
    let simkl = super::cross_ids_tests::held().await;
    let theintrodb = segments_fake("/media", json!({"intro":[{"start_ms":90000,"end_ms":180000}]})).await;
    app.segments = Arc::new(Service::fixture(None, None, Some(&theintrodb.base), None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    app.simkl = Arc::new(crate::simkl::Service::fixture(&simkl.base));
    let asked = asked(&app, twin_cour_card(1));
    simkl.started().await;
    let clock = StoppedClock::new();
    clock.pass(Duration::from_secs(5)).await;
    assert_eq!(asked.await.unwrap(), (StatusCode::OK, an_intro()));
    stack_task.abort();
}

async fn answering(status: StatusCode, body: Value) -> Source {
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let routes = Router::new()
        .route(
            "/source/*asked",
            get(move || {
                count.fetch_add(1, Ordering::SeqCst);
                let body = body.clone();
                async move { (status, axum::Json(body)) }
            }),
        )
        .fallback(|| async { StatusCode::OK });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/source", listener.local_addr().unwrap());
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    Source { base, reads, task }
}

async fn asked_once(app: &crate::App, card: &Card) -> (StatusCode, Value) {
    let (status, value) = by_title(app, Some("member-token-1"), title_body(card)).await;
    let code = value["error_code"].clone();
    (status, if code.is_null() { value } else { code })
}

fn nothing() -> (StatusCode, Value) {
    (StatusCode::OK, json!({"segments":[]}))
}

fn unfinished() -> (StatusCode, Value) {
    (StatusCode::SERVICE_UNAVAILABLE, json!("segments_unfinished"))
}

fn theintrodb_intro() -> Value {
    json!({"intro":[{"start_ms":90000,"end_ms":180000}]})
}

#[tokio::test]
async fn an_empty_lookup_is_final_only_when_every_source_that_was_asked_answered() {
    let (mut app, stack_task) = stack().await;
    let fribb = fribb(json!([])).await;
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    let unknown = || (StatusCode::NOT_FOUND, json!({"error":"no submissions for this media"}));
    let failed = |status| (status, json!({"error":"made up"}));
    for (name, theintrodb, skipdb, expected) in [
        ("nobody knows it", unknown(), (StatusCode::OK, json!({"segments":{"intro":null}})), nothing()),
        ("one is broken", failed(StatusCode::INTERNAL_SERVER_ERROR), unknown(), unfinished()),
        ("one is over its limit", unknown(), failed(StatusCode::TOO_MANY_REQUESTS), unfinished()),
        ("one refuses the server", unknown(), failed(StatusCode::FORBIDDEN), unfinished()),
        ("one answers and one is broken", (StatusCode::OK, theintrodb_intro()), failed(StatusCode::BAD_GATEWAY), (StatusCode::OK, an_intro())),
        (
            "the only row can't be right and one is broken",
            (StatusCode::OK, json!({"credits":[{"start_ms":1000,"end_ms":900000}]})),
            failed(StatusCode::BAD_GATEWAY),
            unfinished(),
        ),
        ("one can't read the id", failed(StatusCode::BAD_REQUEST), unknown(), nothing()),
        (
            "one doesn't list the episode",
            (StatusCode::INTERNAL_SERVER_ERROR, json!({"error":"Failed to resolve episode mapping"})),
            unknown(),
            nothing(),
        ),
    ] {
        let theintrodb = answering(theintrodb.0, theintrodb.1).await;
        let skipdb = answering(skipdb.0, skipdb.1).await;
        app.segments = Arc::new(Service::fixture(None, None, Some(&theintrodb.base), Some(&skipdb.base)));
        assert_eq!(asked_once(&app, &twin_cour_card(1)).await, expected, "{name}");
        assert_eq!(asked_once(&app, &twin_cour_card(1)).await, expected, "{name}, remembered");
        for source in [theintrodb, skipdb] {
            assert_eq!(source.reads.load(Ordering::SeqCst), 1, "{name}");
        }
    }
    stack_task.abort();
}

#[tokio::test]
async fn a_source_that_is_off_or_has_no_id_to_ask_with_leaves_an_empty_lookup_final() {
    let (mut app, stack_task) = stack().await;
    let broken = answering(StatusCode::BAD_GATEWAY, Value::Null).await;
    let on = Some(broken.base.as_str());
    let mapping = super::cross_ids_tests::held().await;
    mapping.answer(StatusCode::BAD_GATEWAY, 1, 1);
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&mapping.base));
    let mut movie = twin_cour_card(1);
    movie.identity.episode = None;
    let opaque = show_episode_card("made-up:1", json!([{"namespace":"made-up","value":"1"}]), 1, 1);
    for (name, sources, card) in [
        ("every source off", Service::fixture(None, None, None, None), twin_cour_card(1)),
        ("a movie", Service::fixture(on, on, on, on), movie),
        ("ids nobody can use", Service::fixture(on, on, on, on), opaque),
    ] {
        app.segments = Arc::new(sources);
        assert_eq!(asked_once(&app, &card).await, nothing(), "{name}");
    }
    let fribb = fribb(json!([])).await;
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    app.segments = Arc::new(Service::fixture(on, on, None, on));
    let only_tvdb = show_episode_card("tvdb:79900", json!([{"namespace":"tvdb","value":"79900"}]), 1, 1);
    assert_eq!(asked_once(&app, &only_tvdb).await, nothing());
    assert_eq!(broken.reads.load(Ordering::SeqCst), 0);
    stack_task.abort();
}

#[tokio::test]
async fn an_empty_lookup_that_needed_the_id_mapping_is_unfinished_until_the_mapping_is_there() {
    let (mut app, stack_task) = stack().await;
    let mapping = super::cross_ids_tests::held().await;
    let theintrodb = answering(StatusCode::OK, theintrodb_intro()).await;
    app.segments = Arc::new(Service::fixture(None, None, Some(&theintrodb.base), None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&mapping.base));
    let card = show_episode_card("mal:99011", json!([{"namespace":"mal","value":"99011"}]), 1, 1);
    mapping.answer(StatusCode::BAD_GATEWAY, 99011, 79900);
    assert_eq!(asked_once(&app, &card).await, unfinished());
    assert_eq!(theintrodb.reads.load(Ordering::SeqCst), 0);
    let clock = StoppedClock::new();
    clock.pass(Duration::from_secs(2 + 5 + 15)).await;
    mapping.answer(StatusCode::OK, 99011, 79900);
    assert_eq!(asked_once(&app, &card).await, (StatusCode::OK, an_intro()));
    stack_task.abort();
}

#[tokio::test]
async fn an_episode_that_took_too_long_to_place_is_unfinished_when_a_source_needed_its_number() {
    for (aniskip_on, expected) in [(true, unfinished()), (false, nothing())] {
        let (mut app, stack_task) = stack().await;
        let fribb = fribb(json!([unlisted_cour(99011, json!({"season":{"tvdb":1}}))])).await;
        let simkl = super::cross_ids_tests::held().await;
        let unknown = answering(StatusCode::NOT_FOUND, Value::Null).await;
        let aniskip = aniskip_on.then_some(unknown.base.as_str());
        app.segments = Arc::new(Service::fixture(aniskip, None, Some(&unknown.base), None));
        app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
        app.simkl = Arc::new(crate::simkl::Service::fixture(&simkl.base));
        let asked = {
            let app = app.clone();
            crate::test_support::spawn(async move { asked_once(&app, &twin_cour_card(1)).await })
        };
        simkl.started().await;
        let clock = StoppedClock::new();
        clock.pass(Duration::from_secs(5)).await;
        assert_eq!(asked.await.unwrap(), expected, "AniSkip on: {aniskip_on}");
        assert_eq!(unknown.reads.load(Ordering::SeqCst), 1);
        stack_task.abort();
    }
}

#[tokio::test]
async fn a_remembered_failure_is_no_answer_and_is_over_when_an_app_asks_for_the_last_time() {
    let (mut app, stack_task) = stack().await;
    let fribb = fribb(json!([])).await;
    let theintrodb = super::cross_ids_tests::held().await;
    app.segments = Arc::new(Service::fixture(None, None, Some(&theintrodb.base), None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    let card = twin_cour_card(1);
    let clock = StoppedClock::new();
    theintrodb.reply(StatusCode::BAD_GATEWAY, String::new());
    for _ in 0..2 {
        assert_eq!(asked_once(&app, &card).await, unfinished());
    }
    assert_eq!(theintrodb.downloads(), 1);
    clock.pass(Duration::from_secs(45)).await;
    theintrodb.reply(StatusCode::OK, theintrodb_intro().to_string());
    assert_eq!(asked_once(&app, &card).await, (StatusCode::OK, an_intro()));
    stack_task.abort();
}

#[tokio::test]
async fn an_error_from_animeskip_is_not_an_answer() {
    let (mut app, stack_task) = stack().await;
    let fribb = fribb(json!([])).await;
    let mut animeskip = slow_animeskip().await;
    app.segments = Arc::new(Service::fixture(None, Some(&animeskip.source.base), None, None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    let asked = {
        let app = app.clone();
        crate::test_support::spawn(async move { asked_once(&app, &episode_card(3, 22)).await })
    };
    let shows = animeskip.asked.recv().await.unwrap();
    shows.send(json!({"errors":[{"message":"made up"}],"data":null})).unwrap();
    assert_eq!(asked.await.unwrap(), unfinished());
    stack_task.abort();
}

struct SlowAnimeSkip {
    source: Source,
    asked: tokio::sync::mpsc::UnboundedReceiver<tokio::sync::oneshot::Sender<Value>>,
}

async fn slow_animeskip() -> SlowAnimeSkip {
    let (requests, asked) = tokio::sync::mpsc::unbounded_channel();
    let routes = Router::new()
        .route(
            "/graphql",
            post(move || {
                let (answer, answered) = tokio::sync::oneshot::channel::<Value>();
                requests.send(answer).unwrap();
                async move { axum::Json(answered.await.unwrap_or_default()) }
            }),
        )
        .fallback(|| async { StatusCode::OK });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/graphql", listener.local_addr().unwrap());
    let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    SlowAnimeSkip {
        source: Source {
            base,
            reads: Arc::default(),
            task,
        },
        asked,
    }
}

#[tokio::test]
async fn a_source_that_is_still_busy_when_the_time_is_up_does_not_cost_the_others_theirs() {
    let (mut app, stack_task) = stack().await;
    let fribb = fribb(json!([])).await;
    let aniskip = source(fixture_rows()).await;
    let mut animeskip = slow_animeskip().await;
    app.segments = Arc::new(Service::fixture(Some(&aniskip.base), Some(&animeskip.source.base), None, None));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&fribb.base));
    let card = episode_card(3, 22);
    let asked = asked(&app, card.clone());
    let shows = animeskip.asked.recv().await.unwrap();
    crate::test_support::eventually("the AniSkip answer", async || {
        (aniskip.reads.load(Ordering::SeqCst) == 1).then_some(())
    })
    .await;
    let clock = StoppedClock::new();
    clock.pass(Duration::from_secs(4)).await;
    shows
        .send(json!({"data":{"findShowsByExternalId":[{"id":"show-1","deletedAt":null,"externalLinks":[
            {"service":"ANILIST","url":"https://anilist.co/anime/104578"}
        ]}]}}))
        .unwrap();
    let _episodes = animeskip.asked.recv().await.unwrap();
    clock.pass(Duration::from_millis(3500)).await;
    let known = json!({"segments":[
        {"kind":"intro","start_ms":310571,"end_ms":400571},
        {"kind":"credits","start_ms":1290000,"end_ms":1380000}
    ]});
    assert_eq!(asked.await.unwrap(), (StatusCode::OK, known.clone()));
    assert_eq!(answer(&app, &lease(), Some(&card), None).await.unwrap(), known);
    assert!(animeskip.asked.try_recv().is_err());
    stack_task.abort();
}

#[tokio::test]
async fn a_title_lookup_needs_a_profile_session() {
    let app = crate::auth_integration_tests::fixture();
    let body = title_body(&episode_card(3, 22));
    let (status, _) = by_title(&app, None, body.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = by_title(&app, Some("not-a-token"), body.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = by_title(&app, Some("member-token-2"), body).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn malformed_title_lookups_are_rejected() {
    let app = crate::auth_integration_tests::fixture();
    let card = serde_json::to_value(episode_card(3, 22)).unwrap();
    let mut unsafe_id = card.clone();
    unsafe_id["identity"]["ids"][0]["value"] = json!("tt1&x=y");
    let mut many_ids = card.clone();
    many_ids["identity"]["ids"] =
        json!((0..33).map(|n| json!({"namespace":"tmdb","value":n.to_string()})).collect::<Vec<_>>());
    let mut oversized = card.clone();
    oversized["description"] = json!("a".repeat(70 * 1024));
    for body in [
        json!({"card":card,"extra":1}).to_string(),
        json!({"card":{"title":"x"}}).to_string(),
        json!({"card":unsafe_id}).to_string(),
        json!({"card":many_ids}).to_string(),
        json!({"card":oversized}).to_string(),
        "[]".into(),
        String::new(),
    ] {
        let (status, value) = by_title(&app, Some("member-token-1"), body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{}", &body[..body.len().min(120)]);
        assert_eq!(value["error_code"], "invalid_segments_request");
    }
}

#[tokio::test]
async fn title_lookups_beyond_the_hourly_allowance_are_refused() {
    let app = crate::auth_integration_tests::fixture();
    let mut movie = episode_card(3, 22);
    movie.identity.episode = None;
    let body = title_body(&movie);
    for _ in 1..600 {
        assert!(app.segment_lookup_limits.admit("1:1", std::time::Instant::now()));
    }
    let (status, value) = by_title(&app, Some("member-token-1"), body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let (status, value) = by_title(&app, Some("member-token-1"), body).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(value["error_code"], "segments_rate_limited");
}
