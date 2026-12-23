use crate::engine_v3::anime_show::{resolve, ReleaseEpisode, TvdbEpisode};
use crate::{
    auth_integration_tests::fixture, test_support::encrypt_fixture_sources,
    test_support::request,
};
use crate::*;
use axum::routing::get;
use viptv_engine::identity::{EpisodeCoordinates, ExternalId, MediaIdentity};

fn release(id: &str, ids: &[(&str, &str)]) -> MediaIdentity {
    MediaIdentity {
        id: id.into(),
        kind: "series".into(),
        ids: ids
            .iter()
            .map(|(namespace, value)| ExternalId {
                namespace: (*namespace).into(),
                value: (*value).into(),
            })
            .collect(),
        episode: None,
        edition: None,
    }
}

fn episode(season: u32, episode: u32) -> EpisodeCoordinates {
    EpisodeCoordinates {
        order: "aired".into(),
        season: Some(season),
        episode,
    }
}

fn id_of(identity: &MediaIdentity, namespace: &str) -> Option<String> {
    identity
        .ids
        .iter()
        .find(|id| id.namespace == namespace)
        .map(|id| id.value.clone())
}

fn videos(prefix: &str, numbers: &[u32]) -> Value {
    Value::Array(
        numbers
            .iter()
            .map(|number| json!({"id":format!("{prefix}:{number}"),"season":1,"episode":number}))
            .collect(),
    )
}

fn tvdb_videos(prefix: &str, seasons: &[(u32, u32)]) -> Value {
    Value::Array(
        seasons
            .iter()
            .flat_map(|(season, count)| {
                (1..=*count).map(move |episode| {
                    json!({"id":format!("{prefix}:{season}:{episode}"),"season":season,"episode":episode,"name":format!("Episode {season}x{episode}"),"released":"2020-01-01T00:00:00.000Z"})
                })
            })
            .collect(),
    )
}

fn kitsu_videos(prefix: &str, count: u64, season: u64, offset: u64) -> Value {
    Value::Array(
        (1..=count)
            .map(|number| {
                json!({"id":format!("{prefix}:{number}"),"season":1,"episode":number,"imdbSeason":season,"imdbEpisode":offset+number,"absoluteEpisode":offset+number})
            })
            .collect(),
    )
}

const ATTACK_ON_TITAN_SEASONS: [(u32, u32); 5] = [(0, 2), (1, 3), (2, 3), (3, 22), (4, 3)];

fn episode_at(body: &Value, season: u64, episode: u64) -> String {
    body["episodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| {
            card["identity"]["episode"]["season"] == season
                && card["identity"]["episode"]["episode"] == episode
        })
        .map(|card| card["identity"]["id"].as_str().unwrap().to_owned())
        .unwrap_or_else(|| panic!("no {season}x{episode} in {}", body["episodes"]))
}

fn seasons(body: &Value) -> Vec<u64> {
    body["seasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|season| season["season"].as_u64().unwrap())
        .collect()
}

fn meta_of(addon: i64, id: &str) -> Value {
    match (addon, id.trim_end_matches(".json")) {
        (4, "tt0409591") => json!({"meta":{"id":"tt0409591","type":"series","name":"Naruto","tvdb":"78857","moviedb_id":"46260",
            "videos":tvdb_videos("tt0409591", &[(1,2),(2,2),(3,2)])}}),
        (4, "tt2560140") => json!({"meta":{"id":"tt2560140","type":"series","name":"Attack on Titan","tvdb_id":"267440","moviedb_id":"1429",
            "videos":tvdb_videos("tt2560140", &ATTACK_ON_TITAN_SEASONS)}}),
        (4, "tt0388629") => json!({"meta":{"id":"tt0388629","type":"series","name":"One Piece","tvdb":"81797","moviedb_id":"37854",
            "videos":tvdb_videos("tt0388629", &[(1,2),(2,2)])}}),
        (4, "tt5550001") => json!({"meta":{"id":"tt5550001","type":"series","name":"Seasoned Show","tvdb_id":"70973","moviedb_id":"5551",
            "videos":tvdb_videos("tt5550001", &[(1,2),(2,3)])}}),
        (4, "tt9876543") => json!({"meta":{"id":"tt9876543","type":"series","name":"Mob Psycho 100","tvdb_id":"79999","moviedb_id":"7999",
            "videos":tvdb_videos("tt9876543", &[(1,1),(2,1),(3,1)])}}),
        (4, "tt7441658") => json!({"meta":{"id":"tt7441658","type":"series","name":"Black Clover","tvdb_id":"364223","moviedb_id":"73223",
            "videos":tvdb_videos("tt7441658", &[(1,30)])}}),
        (4, "tt0988824") => json!({"meta":{"id":"tt0988824","type":"series","name":"Naruto Shippuden","tvdb_id":"79824","moviedb_id":"31910",
            "videos":tvdb_videos("tt0988824", &[(3,18),(4,2)])}}),
        (4, "tt5559900") => json!({"meta":{"id":"tt5559900","type":"series","name":"Twin Cour","tvdb_id":"79900","moviedb_id":"7990",
            "videos":tvdb_videos("tt5559900", &[(1,2)])}}),
        (15, "mal:20") => json!({"meta":{"id":"mal:20","type":"series","name":"Naruto","imdb_id":"tt0409591","_tmdbId":"46260","_tvdbId":"78857","_malId":"20","_kitsuId":"11",
            "videos":videos("kitsu:11", &[1,2,3])}}),
        (15, "mal:16498") => json!({"meta":{"id":"mal:16498","type":"series","name":"Attack on Titan","imdb_id":"tt2560140","_tvdbId":"267440","_tmdbId":"1429","_malId":"16498",
            "videos":videos("kitsu:16498", &[1,2,3])}}),
        (15, "mal:38524") => json!({"meta":{"id":"mal:38524","type":"series","name":"Attack on Titan Season 3 Part 2","imdb_id":"tt2560140","_tvdbId":"267440","_malId":"38524",
            "videos":videos("kitsu:38524", &[1,2,3,4,5,6,7,8,9,10])}}),
        (15, "mal:21") => json!({"meta":{"id":"mal:21","type":"series","name":"One Piece","imdb_id":"tt0388629","_tvdbId":"81797","_malId":"21",
            "videos":videos("kitsu:21", &[1,2,3,199,200])}}),
        (15, "mal:31") => json!({"meta":{"id":"mal:31","type":"series","name":"Coordinates missing","_tvdbId":"999","_malId":"31",
            "videos":[{"id":"mal:31:1","season":1,"episode":1}]}}),
        (15, "mal:9") => json!({"meta":{"id":"mal:9","type":"series","name":"Unmapped","_malId":"9",
            "videos":[{"id":"mal:9:1","season":1,"episode":1}]}}),
        (15, "mal:44511") => json!({"meta":{"id":"mal:44511","type":"series","name":"Attack on Titan","imdb_id":"tt2560140","_tvdbId":"267440","_tmdbId":"1429","_malId":"44511",
            "videos":tvdb_videos("tt2560140", &ATTACK_ON_TITAN_SEASONS)}}),
        (16, "kitsu:11") => json!({"meta":{"id":"kitsu:11","type":"series","name":"Naruto","imdb_id":"tt0409591","kitsu_id":"11"}}),
        (16, "kitsu:41982") => json!({"meta":{"id":"kitsu:41982","type":"series","name":"Attack on Titan Season 3 Part 2","imdb_id":"tt2560140","kitsu_id":"41982",
            "videos":kitsu_videos("kitsu:41982", 10, 3, 12)}}),
        (16, "kitsu:41983") => json!({"meta":{"id":"kitsu:41983","type":"series","name":"Attack on Titan Season 3 Part 2","imdb_id":"tt2560140","kitsu_id":"41983",
            "videos":kitsu_videos("kitsu:41983", 10, 3, 12)}}),
        (16, "kitsu:9") => json!({"meta":{"id":"kitsu:9","type":"series","name":"Unmapped Kitsu","kitsu_id":"9"}}),
        (18, "anilist:6702") => json!({"meta":{"id":"anilist:6702","type":"series","name":"Fairy Tail","anilist_id":"6702",
            "videos":[{"id":"anilist:6702:1:1","season":1,"episode":1,"name":"The Fairy Tail","released":"2009-10-12T00:00:00.000Z"},{"id":"anilist:6702:1:2","season":1,"episode":2,"name":"Fire Dragon, Monkey, and Bull","released":"2009-10-19T00:00:00.000Z"}]}}),
        (18, "anilist:20954") => json!({"meta":{"id":"anilist:20954","type":"series","name":"Attack on Titan","imdb_id":"tt2560140","_tvdbId":"267440","_tmdbId":"1429","anilist_id":"20954",
            "videos":tvdb_videos("tt2560140", &ATTACK_ON_TITAN_SEASONS)}}),
        (19, "anidb:12345") => json!({"meta":{"id":"anidb:12345","type":"series","name":"Attack on Titan","imdb_id":"tt2560140","_tvdbId":"267440","_tmdbId":"1429","anidb_id":"12345",
            "videos":tvdb_videos("tt2560140", &ATTACK_ON_TITAN_SEASONS)}}),
        _ => json!({}),
    }
}

async fn addons_meta(Path((addon, _, id)): Path<(i64, String, String)>) -> axum::Json<Value> {
    axum::Json(meta_of(addon, &id))
}

async fn addon_catalog_search(
    Path((_, kind, _, extras)): Path<(i64, String, String, String)>,
) -> axum::Json<Value> {
    let query = extras
        .trim_end_matches(".json")
        .split('&')
        .find_map(|part| part.strip_prefix("search="))
        .unwrap_or("")
        .replace('+', " ");
    axum::Json(catalog_search_metas(&kind, &query))
}

fn catalog_search_metas(kind: &str, query: &str) -> Value {
    if kind != "series" {
        return json!({"metas": []});
    }
    let metas = match query {
        "Mob Psycho 100" => {
            vec![json!({"id":"tt9876543","type":"series","name":"Mob Psycho 100","releaseInfo":"2016"})]
        }
        "Ambiguous Anime" => vec![
            json!({"id":"tt5550002","type":"series","name":"Ambiguous Anime"}),
            json!({"id":"tt5550003","type":"series","name":"Ambiguous Anime"}),
        ],
        "Old Anime" => {
            vec![json!({"id":"tt5550004","type":"series","name":"Old Anime","releaseInfo":"2018"})]
        }
        _ => vec![],
    };
    json!({"metas": metas})
}

async fn simkl_search() -> axum::response::Response {
    use axum::response::IntoResponse;
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(json!({"error":"user_token_required","code":401})),
    )
        .into_response()
}

async fn simkl_redirect(
    Query(query): Query<HashMap<String, String>>,
) -> axum::response::Response {
    let id = match (
        query.get("mal").map(String::as_str),
        query.get("kitsu").map(String::as_str),
    ) {
        (Some("38524"), _) => Some(5000),
        (Some("16498"), _) => Some(5001),
        (Some("21"), _) => Some(402),
        (Some("31"), _) => Some(403),
        (Some("1735"), _) => Some(7000),
        (Some("99001"), _) => Some(7001),
        (Some("99002"), _) => Some(7002),
        (Some("20"), _) | (_, Some("11")) => Some(401),
        (_, Some("41983")) => Some(404),
        _ => None,
    };
    crate::simkl::redirect::fixture::answer(&id.map(|id| format!("anime/{id}/show")).unwrap_or_default())
}

async fn simkl_title(Path(id): Path<String>) -> axum::Json<Value> {
    axum::Json(match id.as_str() {
        "401" => json!({"title":"Naruto","ids":{"simkl":401,"mal":"20","kitsu":"11","imdb":"tt0409591","tmdb":"46260","tvdb":"78857"}}),
        "402" => json!({"title":"One Piece","ids":{"simkl":402,"mal":"21","imdb":"tt0388629","tvdb":"81797"}}),
        "403" => json!({"title":"Coordinates missing","ids":{"simkl":403,"mal":"31","tvdb":"999"}}),
        "404" => json!({"title":"Attack on Titan Season 3 Part 2","ids":{"simkl":404,"kitsu":"41983","imdb":"tt2560140","tvdb":"267440"}}),
        "5000" => json!({"title":"Attack on Titan Season 3 Part 2","type":"anime","anime_type":"tv","ids":{"simkl":5000,"mal":"38524","imdb":"tt2560140","tmdb":"1429","tvdb":"267440"}}),
        "5001" => json!({"title":"Attack on Titan","type":"anime","anime_type":"tv","ids":{"simkl":5001,"mal":"16498","imdb":"tt2560140","tmdb":"1429","tvdb":"267440"}}),
        "7000" => json!({"title":"Naruto Shippuden","type":"anime","anime_type":"tv","ids":{"simkl":7000,"mal":"1735","imdb":"tt0988824","tmdb":"31910","tvdb":"79824"}}),
        "7001" => json!({"title":"Twin Cour","type":"anime","anime_type":"tv","ids":{"simkl":7001,"mal":"99001","imdb":"tt5559900","tmdb":"7990","tvdb":"79900"}}),
        "7002" => json!({"title":"Twin Cour Recap","type":"anime","anime_type":"tv","ids":{"simkl":7002,"mal":"99002","imdb":"tt5559900","tmdb":"7990","tvdb":"79900"}}),
        "6000" => json!({"title":"Black Clover Second Season","type":"anime","anime_type":"tv","ids":{"simkl":6000,"imdb":"tt7441658","tmdb":"336735","tvdb":"364223"}}),
        _ => Value::Null,
    })
}

async fn simkl_episodes(Path(id): Path<String>) -> axum::Json<Value> {
    let rows = match id.as_str() {
        "401" => (1..=3)
            .map(|n| json!({"type":"episode","episode":n,"aired":true,"tvdb":{"season":1,"episode":n},"ids":{"simkl_id":4100+n}}))
            .collect::<Vec<_>>(),
        "402" => [(1, 1, 1), (2, 1, 2), (3, 1, 3), (199, 10, 4), (200, 10, 5)]
            .into_iter()
            .map(|(number, season, episode)| {
                json!({"type":"episode","episode":number,"aired":true,"tvdb":{"season":season,"episode":episode},"ids":{"simkl_id":4200+number}})
            })
            .collect::<Vec<_>>(),
        "403" | "404" => (1..=2)
            .map(|n| json!({"type":"episode","episode":n,"aired":true,"ids":{"simkl_id":4300+n}}))
            .collect::<Vec<_>>(),
        "5000" => (1..=10)
            .map(|n| json!({"type":"episode","episode":n,"aired":true,"tvdb":{"season":3,"episode":12+n},"ids":{"simkl_id":5000+n}}))
            .collect::<Vec<_>>(),
        "5001" => (1..=3)
            .map(|n| json!({"type":"episode","episode":n,"aired":true,"tvdb":{"season":1,"episode":n},"ids":{"simkl_id":5100+n}}))
            .collect::<Vec<_>>(),
        "7000" => [(71, 3, 18), (72, 4, 1), (73, 4, 2)]
            .into_iter()
            .map(|(number, season, episode)| {
                json!({"type":"episode","episode":number,"aired":true,"tvdb":{"season":season,"episode":episode},"ids":{"simkl_id":7000+number}})
            })
            .collect::<Vec<_>>(),
        "7001" | "7002" => (1..=2)
            .map(|n| json!({"type":"episode","episode":n,"aired":true,"tvdb":{"season":1,"episode":n},"ids":{"simkl_id":7100+n}}))
            .collect::<Vec<_>>(),
        "6000" => (1..=30)
            .map(|n| json!({"type":"episode","episode":n,"aired":true,"tvdb":{"season":1,"episode":n},"ids":{"simkl_id":6000+n}}))
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    axum::Json(Value::Array(rows))
}

fn fribb_body() -> Value {
    json!([
        {"type":"TV","anidb_id":69,"anilist_id":21,"mal_id":21,"kitsu_id":12,"tvdb_id":81797,"themoviedb_id":{"tv":37854},"imdb_id":["tt0388629"]},
        {"type":"TV","anilist_id":1225,"mal_id":1225,"tvdb_id":70973,"themoviedb_id":{"tv":5551},"imdb_id":["tt5550001"],"season":{"tvdb":2},"episode_offset":{"tvdb":13}}
    ])
}

pub(super) async fn stack() -> (App, tokio::task::JoinHandle<()>) {
    let routes = Router::new()
        .route("/a/:addon/meta/:kind/:id", get(addons_meta))
        .route("/a/:addon/catalog/:kind/:catalog_id/:extras", get(addon_catalog_search))
        .route("/search/id", get(simkl_search))
        .route("/redirect", get(simkl_redirect))
        .route("/anime/:id", get(simkl_title))
        .route("/anime/episodes/:id", get(simkl_episodes))
        .route("/", get(|| async { axum::Json(fribb_body()) }))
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
    let mut app = fixture();
    app.addons = app.addons.clone().for_account(1);
    app.addons.allow_test_loopback = true;
    app.simkl = Arc::new(crate::simkl::Service::fixture(&format!("http://{address}")));
    app.cross_ids = Arc::new(super::cross_ids::Service::fixture(&format!("http://{address}")));
    for (id, name, manifest) in [
        (
            4i64,
            "Cinemeta",
            json!({"id":"cinemeta","name":"Cinemeta","resources":["meta","catalog"],"types":["movie","series"],"idPrefixes":["tt"],"catalogs":[{"type":"series","id":"top","name":"Popular series","extra":[{"name":"search"}]}]}),
        ),
        (
            15i64,
            "AIO Metadata",
            json!({"id":"aio","name":"AIO Metadata","resources":["meta"],"types":["movie","series"],"idPrefixes":["mal"]}),
        ),
        (
            16i64,
            "Anime Kitsu",
            json!({"id":"kitsu","name":"Anime Kitsu","resources":["meta"],"types":["movie","series"],"idPrefixes":["kitsu"]}),
        ),
        (
            17i64,
            "Anime Catalogs",
            json!({"id":"animecatalogs","name":"Anime Catalogs","resources":["catalog"],"types":["movie","series"],"catalogs":[{"type":"series","id":"anime:CURRENT","name":"Currently watching Anime"}],"idPrefixes":["anilist"]}),
        ),
        (
            18i64,
            "Animeo Meta",
            json!({"id":"animeometa","name":"Animeo Meta","resources":["meta"],"types":["movie","series"],"idPrefixes":["anilist"]}),
        ),
        (
            19i64,
            "AniDB Metadata",
            json!({"id":"anidbmeta","name":"AniDB Metadata","resources":["meta"],"types":["movie","series"],"idPrefixes":["anidb"]}),
        ),
    ] {
        app.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO addons(id,name,manifest_url,manifest,account_id)VALUES(?1,?2,?3,?4,1)",
                params![
                    id,
                    name,
                    format!("http://{address}/a/{id}/manifest.json"),
                    manifest.to_string()
                ],
            )
            .unwrap();
    }
    encrypt_fixture_sources(&app);
    (app, task)
}

#[tokio::test]
async fn naruto_from_an_anime_catalog_resolves_to_its_tvdb_and_tmdb_show() {
    let (app, task) = stack().await;
    for (id, ids) in [
        ("mal:20", &[("mal", "20")][..]),
        ("kitsu:11", &[("kitsu", "11")][..]),
    ] {
        let show = resolve(&app, &release(id, ids)).await.unwrap();
        assert_eq!(show.identity().id, "tt0409591", "{id}");
        assert_eq!(id_of(show.identity(), "tvdb"), Some("78857".into()), "{id}");
        assert_eq!(id_of(show.identity(), "tmdb"), Some("46260".into()), "{id}");
        assert_eq!(
            show.tvdb_episode(&episode(1, 2)),
            Some(TvdbEpisode {
                season: 1,
                episode: 2
            }),
            "{id}"
        );
    }
    task.abort();
}

#[tokio::test]
async fn an_attack_on_titan_cour_lands_on_its_show_and_tvdb_season() {
    let (app, task) = stack().await;
    let cour = resolve(&app, &release("mal:38524", &[("mal", "38524")]))
        .await
        .unwrap();
    assert_eq!(cour.identity().id, "tt2560140");
    assert_eq!(id_of(cour.identity(), "tvdb"), Some("267440".into()));
    assert_eq!(
        cour.tvdb_episode(&episode(1, 1)),
        Some(TvdbEpisode {
            season: 3,
            episode: 13
        })
    );
    assert_eq!(
        cour.tvdb_episode(&episode(1, 10)),
        Some(TvdbEpisode {
            season: 3,
            episode: 22
        })
    );
    assert_eq!(
        cour.release_episode(TvdbEpisode {
            season: 3,
            episode: 22
        }),
        Some(ReleaseEpisode {
            season: Some(1),
            episode: 10
        })
    );
    let from_simkl = resolve(&app, &release("simkl:anime:5000", &[("simkl", "5000")]))
        .await
        .unwrap();
    assert_eq!(id_of(from_simkl.identity(), "tvdb"), Some("267440".into()));
    assert_eq!(
        from_simkl.tvdb_episode(&episode(3, 13)),
        Some(TvdbEpisode {
            season: 3,
            episode: 13
        })
    );
    assert_eq!(
        from_simkl.release_episode(TvdbEpisode {
            season: 3,
            episode: 13
        }),
        Some(ReleaseEpisode {
            season: None,
            episode: 1
        })
    );
    task.abort();
}

#[tokio::test]
async fn an_episode_zero_keeps_its_coordinates_and_an_absent_season_counts_from_one() {
    let (app, task) = stack().await;
    let show = resolve(&app, &release("simkl:anime:5000", &[("simkl", "5000")]))
        .await
        .unwrap();
    assert_eq!(
        show.tvdb_episode(&episode(3, 0)),
        Some(TvdbEpisode {
            season: 3,
            episode: 0
        })
    );
    assert_eq!(
        show.release_episode(TvdbEpisode {
            season: 3,
            episode: 0
        }),
        Some(ReleaseEpisode {
            season: Some(3),
            episode: 0
        })
    );
    let mut flat = episode(3, 5);
    flat.season = None;
    assert_eq!(
        show.tvdb_episode(&flat),
        Some(TvdbEpisode {
            season: 3,
            episode: 17
        })
    );
    assert_eq!(
        show.canonical_episode(&flat),
        Some(TvdbEpisode {
            season: 3,
            episode: 17
        })
    );
    task.abort();
}

#[tokio::test]
async fn absolute_numbering_maps_to_tvdb_coordinates_in_both_directions() {
    let (app, task) = stack().await;
    let show = resolve(&app, &release("mal:21", &[("mal", "21")]))
        .await
        .unwrap();
    assert_eq!(id_of(show.identity(), "tvdb"), Some("81797".into()));
    assert_eq!(
        show.tvdb_episode(&episode(1, 199)),
        Some(TvdbEpisode {
            season: 10,
            episode: 4
        })
    );
    assert_eq!(
        show.release_episode(TvdbEpisode {
            season: 10,
            episode: 4
        }),
        Some(ReleaseEpisode {
            season: Some(1),
            episode: 199
        })
    );
    assert_eq!(
        show.release_episode(TvdbEpisode {
            season: 1,
            episode: 3
        }),
        Some(ReleaseEpisode {
            season: Some(1),
            episode: 3
        })
    );
    assert_eq!(show.tvdb_episode(&episode(1, 100)), None);
    task.abort();
}

#[tokio::test]
async fn a_release_without_a_tvdb_or_tmdb_mapping_keeps_its_identity() {
    let (app, task) = stack().await;
    assert!(resolve(&app, &release("mal:9", &[("mal", "9")]))
        .await
        .is_none());
    assert!(resolve(&app, &release("tt0903747", &[("imdb", "tt0903747")]))
        .await
        .is_none());
    assert!(resolve(&app, &release("kitsu:9", &[("kitsu", "9")]))
        .await
        .is_none());
    task.abort();
}

#[tokio::test]
async fn a_kitsu_release_document_maps_its_episodes_to_the_show_without_simkl() {
    let (app, task) = stack().await;
    let show = resolve(&app, &release("kitsu:41982", &[("kitsu", "41982")]))
        .await
        .unwrap();
    assert_eq!(show.identity().id, "tt2560140");
    assert_eq!(id_of(show.identity(), "tvdb"), Some("267440".into()));
    assert_eq!(
        show.tvdb_episode(&episode(1, 1)),
        Some(TvdbEpisode {
            season: 3,
            episode: 13
        })
    );
    assert_eq!(
        show.tvdb_episode(&episode(1, 10)),
        Some(TvdbEpisode {
            season: 3,
            episode: 22
        })
    );
    assert_eq!(show.tvdb_episode(&episode(1, 11)), None);
    assert_eq!(
        show.release_episode(TvdbEpisode {
            season: 3,
            episode: 22
        }),
        Some(ReleaseEpisode {
            season: Some(1),
            episode: 10
        })
    );
    task.abort();
}

#[tokio::test]
async fn a_show_level_release_document_maps_its_episodes_without_simkl() {
    let (app, task) = stack().await;
    for (release_id, namespace, value, season, number) in [
        ("mal:44511", "mal", "44511", 4, 1),
        ("anilist:20954", "anilist", "20954", 3, 13),
        ("anidb:12345", "anidb", "12345", 2, 1),
    ] {
        let show = resolve(&app, &release(release_id, &[(namespace, value)]))
            .await
            .unwrap_or_else(|| panic!("{release_id} did not resolve"));
        assert_eq!(show.identity().id, "tt2560140", "{release_id}");
        assert_eq!(id_of(show.identity(), "tvdb"), Some("267440".into()), "{release_id}");
        assert_eq!(
            show.tvdb_episode(&episode(season, number)),
            Some(TvdbEpisode {
                season,
                episode: number
            }),
            "{release_id}"
        );
        assert_eq!(
            show.release_episode(TvdbEpisode {
                season,
                episode: number
            }),
            Some(ReleaseEpisode {
                season: Some(season),
                episode: number
            }),
            "{release_id}"
        );
    }
    task.abort();
}

#[tokio::test]
async fn a_show_resolves_through_redirect_with_a_refused_search_endpoint() {
    use tracing::instrument::WithSubscriber;
    let (app, task) = stack().await;
    let (subscriber, captured) = crate::test_support::capture_logs(tracing::Level::WARN);
    let show = async { resolve(&app, &release("mal:38524", &[("mal", "38524")])).await }
        .with_subscriber(subscriber)
        .await;
    task.abort();
    let show = show.unwrap();
    assert_eq!(show.identity().id, "tt2560140");
    assert_eq!(id_of(show.identity(), "tvdb"), Some("267440".into()));
    assert_eq!(
        show.tvdb_episode(&episode(1, 1)),
        Some(TvdbEpisode {
            season: 3,
            episode: 13
        })
    );
    let logs = captured.text();
    assert!(!logs.contains("Simkl refused the application key"), "{logs}");
}

#[tokio::test]
async fn series_detail_episode_numbering_uses_redirect_with_a_refused_search_endpoint() {
    let (app, task) = stack().await;
    let body = detail(
        &app,
        "/api/meta/series/mal:38524?provider_id=stremio&addon_id=15",
    )
    .await;
    task.abort();
    assert_eq!(body["item"]["identity"]["id"], "mal:38524");
    assert_eq!(seasons(&body), vec![0, 1, 2, 3, 4]);
    assert_eq!(episode_at(&body, 3, 13), "kitsu:38524:1");
    assert_eq!(body["episodes"][0]["identity"]["episode"]["season"], 0);
}

#[tokio::test]
async fn a_simkl_episode_list_without_tvdb_coordinates_still_resolves_the_show() {
    let (app, task) = stack().await;
    let show = resolve(&app, &release("mal:31", &[("mal", "31")]))
        .await
        .unwrap();
    assert_eq!(id_of(show.identity(), "tvdb"), Some("999".into()));
    assert_eq!(show.tvdb_episode(&episode(1, 1)), None);
    assert_eq!(
        show.release_episode(TvdbEpisode {
            season: 1,
            episode: 1
        }),
        None
    );
    task.abort();
}

#[tokio::test]
async fn a_season_simkl_knows_without_tvdb_coordinates_keeps_the_place_its_addon_gives() {
    let (app, task) = stack().await;
    let show = resolve(&app, &release("kitsu:41983", &[("kitsu", "41983")]))
        .await
        .unwrap();
    let found: i64 = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT simkl_id FROM simkl_redirects WHERE namespace='kitsu' AND value='41983'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(found, 404);
    assert_eq!(
        show.tvdb_episode(&episode(1, 1)),
        Some(TvdbEpisode {
            season: 3,
            episode: 13
        })
    );
    task.abort();
}

#[tokio::test]
async fn a_simkl_that_never_answers_holds_a_page_for_one_short_wait_not_one_per_id() {
    let (mut app, task) = stack().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let silent = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new().fallback(std::future::pending::<StatusCode>)).await.unwrap()
    });
    app.simkl = Arc::new(crate::simkl::Service::fixture(&format!("http://{address}")));
    let release = release("kitsu:41982", &[("mal", "38524"), ("kitsu", "41982")]);
    let show = tokio::time::timeout(Duration::from_secs(9), resolve(&app, &release))
        .await
        .expect("the page stops waiting before a single lookup runs out")
        .unwrap();
    assert_eq!(
        show.tvdb_episode(&episode(1, 1)),
        Some(TvdbEpisode {
            season: 3,
            episode: 13
        })
    );
    silent.abort();
    task.abort();
}

async fn detail(app: &App, path: &str) -> Value {
    let (status, body) = request(app, "member-token-1", "GET", path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    body
}

fn addon_origin(app: &App, addon: i64) -> Value {
    let db = app.db.lock().unwrap();
    let origin = super::origins::for_provider_db(&db, 1, &format!("addon:{addon}"))
        .unwrap()
        .unwrap();
    serde_json::to_value(origin).unwrap()
}

fn card_selector(id: &str, title: &str, year: Option<u32>) -> Value {
    json!({
        "identity": {"id": id, "kind": "series", "ids": []},
        "provider_id": "addon:17",
        "title": title,
        "badges": [],
        "metadata": {"year": year},
    })
}

fn card_query(path: &str, origin: &Value, card: &Value) -> String {
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    q.append_pair("provider_id", "stremio");
    q.append_pair("addon_id", "17");
    q.append_pair("metadata_origin", &origin.to_string());
    q.append_pair("card", &card.to_string());
    format!("{path}?{}", q.finish())
}

#[tokio::test]
async fn details_from_cinemeta_lists_the_show_seasons() {
    let (app, task) = stack().await;
    let body = detail(&app, "/api/meta/series/tt2560140").await;
    assert_eq!(body["item"]["identity"]["id"], "tt2560140");
    assert_eq!(seasons(&body), vec![0, 1, 2, 3, 4]);
    assert_eq!(body["episodes"][0]["identity"]["id"], "tt2560140:0:1");
    assert_eq!(body["episodes"][0]["identity"]["episode"]["season"], 0);
    task.abort();
}

#[tokio::test]
async fn details_from_an_anime_catalog_release_lists_the_show_seasons() {
    let (app, task) = stack().await;
    let body = detail(
        &app,
        "/api/meta/series/mal:38524?provider_id=stremio&addon_id=15",
    )
    .await;
    assert_eq!(body["item"]["identity"]["id"], "mal:38524");
    assert_eq!(body["item"]["title"], "Attack on Titan");
    assert_eq!(seasons(&body), vec![0, 1, 2, 3, 4]);
    assert_eq!(body["episodes"][0]["identity"]["id"], "tt2560140:0:1");
    assert_eq!(body["episodes"][0]["identity"]["episode"]["season"], 0);
    assert_eq!(body["episodes"][0]["parent_identity"]["id"], "mal:38524");
    assert_eq!(episode_at(&body, 3, 13), "kitsu:38524:1");
    let ids = body["item"]["identity"]["ids"].as_array().unwrap();
    assert!(ids.contains(&json!({"namespace":"imdb","value":"tt2560140"})), "{ids:?}");
    assert!(ids.contains(&json!({"namespace":"tvdb","value":"267440"})), "{ids:?}");
    task.abort();
}

#[tokio::test]
async fn details_from_anime_kitsu_lists_the_tvdb_shows_seasons() {
    let (app, task) = stack().await;
    let body = detail(
        &app,
        "/api/meta/series/kitsu:11?provider_id=stremio&addon_id=16",
    )
    .await;
    assert_eq!(body["item"]["identity"]["id"], "kitsu:11");
    assert_eq!(body["item"]["title"], "Naruto");
    assert_eq!(seasons(&body), vec![1, 2, 3]);
    assert_eq!(body["episodes"][0]["identity"]["id"], "tt0409591:1:1");
    task.abort();
}

#[tokio::test]
async fn a_release_without_a_show_document_keeps_its_own_episode_list_with_tvdb_coordinates() {
    let (app, task) = stack().await;
    let body = detail(
        &app,
        "/api/meta/series/mal:31?provider_id=stremio&addon_id=15",
    )
    .await;
    assert_eq!(body["item"]["identity"]["id"], "mal:31");
    assert_eq!(body["episodes"][0]["identity"]["id"], "mal:31:1");
    assert_eq!(body["episodes"][0]["identity"]["episode"]["season"], 1);
    task.abort();
}

#[tokio::test]
async fn a_simkl_anime_release_resolves_to_the_show_for_write_time_canonicalisation() {
    let (app, task) = stack().await;
    let show = crate::engine_v3::anime_show::canonical_show(
        &app,
        &release("simkl:anime:5000", &[("simkl", "5000")]),
    )
    .await
    .unwrap();
    assert_eq!(show.id, "tt2560140");
    assert_eq!(id_of(&show, "tvdb"), Some("267440".into()));
    let (show, tvdb) = crate::engine_v3::anime_show::canonical_episode(
        &app,
        &release("mal:38524", &[("mal", "38524")]),
        &episode(3, 13),
    )
    .await
    .unwrap();
    assert_eq!(show.id, "tt2560140");
    assert_eq!(
        tvdb,
        TvdbEpisode {
            season: 3,
            episode: 13
        }
    );
    task.abort();
}

fn parent(id: &str, namespace: &str, value: &str) -> Value {
    json!({"id":id,"kind":"series","ids":[{"namespace":namespace,"value":value}],"episode":null,"edition":null})
}

fn episode_write(id: &str, season: u64, episode: u64, parent: &Value) -> Value {
    json!({
        "record": {
            "identity": {"id":id,"kind":"series","ids":[],"episode":{"order":"aired","season":season,"episode":episode},"edition":null},
            "provider_id": "stremio",
            "title": "Attack on Titan",
            "poster": "/poster.jpg",
            "landscape": null,
            "position_millis": 60_000,
            "duration_millis": 1_440_000,
            "updated_at_millis": 0,
            "completed_at_millis": null,
            "parent_identity": parent,
            "metadata_origin": null
        },
        "parent_identity": parent,
        "ended": false,
    })
}

fn progress_row(app: &App, id: &str) -> (String, String, Value) {
    app.db
        .lock()
        .unwrap()
        .query_row(
            "SELECT id,title_id,context FROM progress WHERE profile_id=1 AND id=?1",
            params![id],
            |r| {
                let context: String = r.get(2)?;
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    serde_json::from_str(&context).unwrap_or(Value::Null),
                ))
            },
        )
        .unwrap()
}

#[tokio::test]
async fn a_release_episode_write_is_stored_under_the_show_and_its_tvdb_coordinates() {
    let (app, task) = stack().await;
    let parent = parent("mal:38524", "mal", "38524");
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress",
        episode_write("kitsu:38524:1", 3, 13, &parent),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (id, title_id, context) = progress_row(&app, "tt2560140:3:13");
    assert_eq!(id, "tt2560140:3:13");
    assert_eq!(title_id, "tt2560140");
    assert_eq!(context["season"], 3);
    assert_eq!(context["episode"], 13);
    assert_eq!(context["series_id"], "tt2560140");
    assert_eq!(context["engine_identity"]["id"], "tt2560140:3:13");
    assert_eq!(context["engine_parent_identity"]["id"], "tt2560140");
    let ids = context["engine_parent_identity"]["ids"].as_array().unwrap();
    assert!(ids.contains(&json!({"namespace":"imdb","value":"tt2560140"})), "{ids:?}");
    assert!(ids.contains(&json!({"namespace":"tvdb","value":"267440"})), "{ids:?}");
    let rows: i64 = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT count(*) FROM progress WHERE profile_id=1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);
    task.abort();
}

#[tokio::test]
async fn a_kitsu_release_episode_write_is_stored_under_the_show() {
    let (app, task) = stack().await;
    let parent = parent("kitsu:41982", "kitsu", "41982");
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress",
        episode_write("kitsu:41982:1", 1, 1, &parent),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (id, title_id, context) = progress_row(&app, "tt2560140:3:13");
    assert_eq!(id, "tt2560140:3:13");
    assert_eq!(title_id, "tt2560140");
    assert_eq!(context["series_id"], "tt2560140");
    assert_eq!(context["season"], 3);
    assert_eq!(context["episode"], 13);
    task.abort();
}

#[tokio::test]
async fn a_simkl_release_episode_write_is_stored_under_the_show() {
    let (app, task) = stack().await;
    let parent = parent("simkl:anime:5000", "simkl", "5000");
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/progress",
        episode_write("simkl:anime:5000:3:14", 3, 14, &parent),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, title_id, context) = progress_row(&app, "tt2560140:3:14");
    assert_eq!(title_id, "tt2560140");
    assert_eq!(context["series_id"], "tt2560140");
    assert_eq!(context["season"], 3);
    assert_eq!(context["episode"], 14);
    task.abort();
}

#[tokio::test]
async fn a_saved_release_favorite_is_stored_under_the_show() {
    let (app, task) = stack().await;
    let card = json!({
        "identity": parent("mal:38524", "mal", "38524"),
        "provider_id": "stremio",
        "title": "Attack on Titan",
        "subtitle": null,
        "description": null,
        "poster": null,
        "landscape": null,
        "logo": null,
        "progress": null,
        "badges": [],
        "parent_identity": null,
        "added_at_millis": null,
    });
    let (status, _) = request(
        &app,
        "member-token-1",
        "PUT",
        "/api/profiles/1/library",
        json!({"card": card}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let saved: Vec<String> = {
        let db = app.db.lock().unwrap();
        let mut query = db
            .prepare("SELECT id FROM favorites WHERE profile_id=1 ORDER BY id")
            .unwrap();
        query
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert_eq!(saved, vec!["tt2560140"]);
    task.abort();
}

#[tokio::test]
async fn an_anilist_catalog_card_opens_the_canonical_show_through_the_fribb_mapping() {
    let (app, task) = stack().await;
    let body = detail(
        &app,
        "/api/meta/series/anilist:21?provider_id=stremio&addon_id=17",
    )
    .await;
    assert_eq!(body["item"]["identity"]["id"], "anilist:21");
    assert_eq!(body["item"]["title"], "One Piece");
    assert_eq!(body["item"]["metadata_origin"]["connection_id"], "addon:17");
    let ids = body["item"]["identity"]["ids"].as_array().unwrap();
    assert!(
        ids.contains(&json!({"namespace":"tvdb","value":"81797"})),
        "{ids:?}"
    );
    assert!(
        ids.contains(&json!({"namespace":"imdb","value":"tt0388629"})),
        "{ids:?}"
    );
    assert_eq!(body["episodes"][0]["identity"]["id"], "tt0388629:1:1");
    task.abort();
}

#[tokio::test]
async fn an_unmapped_anilist_id_falls_back_to_the_addons_meta_resource() {
    let (app, task) = stack().await;
    let body = detail(
        &app,
        "/api/meta/series/anilist:6702?provider_id=stremio&addon_id=18",
    )
    .await;
    assert_eq!(body["item"]["identity"]["id"], "anilist:6702");
    assert_eq!(body["item"]["title"], "Fairy Tail");
    assert_eq!(body["item"]["metadata_origin"]["connection_id"], "addon:18");
    assert_eq!(body["episodes"][0]["identity"]["id"], "anilist:6702:1:1");
    task.abort();
}

#[tokio::test]
async fn an_unmapped_anilist_id_without_a_meta_resource_returns_title_needs_search() {
    let (app, task) = stack().await;
    let (status, body) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/meta/series/anilist:9998?provider_id=stremio&addon_id=17",
        Value::Null,
    )
    .await;
    task.abort();
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error_code"], "title_needs_search");
    assert_eq!(body["type"], "series");
    assert_eq!(body["query"], "");
    assert!(body["season"].is_null());
}

#[tokio::test]
async fn an_anilist_card_with_a_foreign_origin_is_refused() {
    let (app, task) = stack().await;
    app.db
        .lock()
        .unwrap()
        .execute_batch(
            "INSERT INTO profiles(id,name,avatar_seed,presentation_complete) VALUES(2,'Two','two',1);
             INSERT INTO profile_owners(profile_id,account_id,created_at) VALUES(2,2,0);
             UPDATE auth_sessions SET profile_id=2 WHERE account_id=2;",
        )
        .unwrap();
    let first = detail(
        &app,
        "/api/meta/series/anilist:21?provider_id=stremio&addon_id=17",
    )
    .await;
    let origin = first["item"]["metadata_origin"].clone();
    let card = first["item"].clone();
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    q.append_pair("provider_id", "stremio");
    q.append_pair("addon_id", "17");
    q.append_pair("metadata_origin", &origin.to_string());
    q.append_pair("card", &card.to_string());
    let (status, body) = request(
        &app,
        "member-token-2",
        "GET",
        &format!("/api/meta/series/anilist:21?{}", q.finish()),
        Value::Null,
    )
    .await;
    task.abort();
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn an_anilist_mapping_with_a_season_returns_focus_season() {
    let (app, task) = stack().await;
    let body = detail(
        &app,
        "/api/meta/series/anilist:1225?provider_id=stremio&addon_id=17",
    )
    .await;
    assert_eq!(body["item"]["identity"]["id"], "anilist:1225");
    assert_eq!(body["focus_season"], 2);
    assert_eq!(body["focus_episode"], 13);
    task.abort();
}

#[tokio::test]
async fn a_roman_numeral_season_on_the_card_title_focuses_the_matched_show() {
    let (app, task) = stack().await;
    let origin = addon_origin(&app, 17);
    let card = card_selector("anilist:9999", "Mob Psycho 100 III", None);
    let (status, body) = request(
        &app,
        "member-token-1",
        "GET",
        &card_query("/api/meta/series/anilist:9999", &origin, &card),
        Value::Null,
    )
    .await;
    task.abort();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["item"]["identity"]["id"], "anilist:9999");
    assert_eq!(body["item"]["title"], "Mob Psycho 100");
    assert_eq!(body["focus_season"], 3);
    assert!(body["focus_episode"].is_null());
}

#[tokio::test]
async fn a_parsed_season_absent_from_the_matched_show_focuses_nothing() {
    let (app, task) = stack().await;
    let origin = addon_origin(&app, 17);
    let card = card_selector("anilist:9999", "Mob Psycho 100 V", None);
    let (status, body) = request(
        &app,
        "member-token-1",
        "GET",
        &card_query("/api/meta/series/anilist:9999", &origin, &card),
        Value::Null,
    )
    .await;
    task.abort();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["item"]["title"], "Mob Psycho 100");
    assert!(body["focus_season"].is_null());
}

#[tokio::test]
async fn title_needs_search_carries_the_base_query_and_season() {
    let (app, task) = stack().await;
    let origin = addon_origin(&app, 17);
    let card = card_selector("anilist:9998", "Some Unknown Anime S2", None);
    let (status, body) = request(
        &app,
        "member-token-1",
        "GET",
        &card_query("/api/meta/series/anilist:9998", &origin, &card),
        Value::Null,
    )
    .await;
    task.abort();
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error_code"], "title_needs_search");
    assert_eq!(body["query"], "Some Unknown Anime");
    assert_eq!(body["season"], 2);
    assert_eq!(body["type"], "series");
}

#[tokio::test]
async fn two_equally_good_title_matches_return_title_needs_search() {
    let (app, task) = stack().await;
    let origin = addon_origin(&app, 17);
    let card = card_selector("anilist:9998", "Ambiguous Anime", None);
    let (status, body) = request(
        &app,
        "member-token-1",
        "GET",
        &card_query("/api/meta/series/anilist:9998", &origin, &card),
        Value::Null,
    )
    .await;
    task.abort();
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error_code"], "title_needs_search");
    assert_eq!(body["query"], "Ambiguous Anime");
}

#[tokio::test]
async fn a_year_mismatch_does_not_resolve() {
    let (app, task) = stack().await;
    let origin = addon_origin(&app, 17);
    let card = card_selector("anilist:9998", "Old Anime", Some(2016));
    let (status, body) = request(
        &app,
        "member-token-1",
        "GET",
        &card_query("/api/meta/series/anilist:9998", &origin, &card),
        Value::Null,
    )
    .await;
    task.abort();
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error_code"], "title_needs_search");
}
