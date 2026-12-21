use super::tests::{counts, fixture, login, review_selection, staged_preview};
use super::*;
use crate::test_support::request;
use axum::{extract::Path as UrlPath, routing::get};
use base64::Engine;
use std::io::Write;

const TITLE: &str = "tt7767422";
const TIME: i64 = 1735689600;

fn field(anchor: &str, length: usize, bits: &[usize]) -> String {
    let mut bytes = vec![0u8; length.div_ceil(8).max(bits.iter().max().map_or(0, |b| b / 8 + 1))];
    for bit in bits {
        bytes[bit / 8] |= 1 << (bit % 8);
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    z.write_all(&bytes).unwrap();
    format!("{anchor}:{length}:{}", base64::engine::general_purpose::STANDARD.encode(z.finish().unwrap()))
}

fn videos(title: &str, seasons: &[(i64, i64)]) -> Vec<Value> {
    seasons
        .iter()
        .flat_map(|&(season, count)| {
            (1..=count).map(move |e| json!({"id":format!("{title}:{season}:{e}"),"season":season,"episode":e}))
        })
        .collect()
}

fn meta(videos: Vec<Value>) -> Value {
    json!({ "videos": videos })
}

fn decoded(field: &str, meta: &Value) -> Option<Vec<(i64, i64)>> {
    match mapper::decode_bitfield(field, TITLE, Some(meta)) {
        mapper::Bitfield::Episodes(episodes) => Some(episodes.into_iter().map(|(_, s, e)| (s, e)).collect()),
        _ => None,
    }
}

fn season(season: i64, episodes: impl IntoIterator<Item = i64>) -> Vec<(i64, i64)> {
    episodes.into_iter().map(|e| (season, e)).collect()
}

#[test]
fn stremio_core_fixtures_decode_the_same_way() {
    let nine = meta(videos("tt2934286", &[(1, 9)]));
    assert_eq!(
        mapper::verified_episodes("tt2934286:1:5:5:eJyTZwAAAEAAIA==", "tt2934286", &nine)
            .map(|v| v.into_iter().map(|(_, s, e)| (s, e)).collect::<Vec<_>>()),
        Some(season(1, 1..=5))
    );
    let three_seasons = meta(videos(TITLE, &[(1, 8), (2, 8), (3, 8)]));
    let all: Vec<_> = [season(1, 1..=8), season(2, 1..=8), season(3, 1..=8)].concat();
    assert_eq!(decoded("tt7767422:3:8:24:eJz7//8/AAX9Av4=", &three_seasons), Some(all));
}

#[test]
fn fully_and_partially_watched_seasons() {
    let show = meta(videos(TITLE, &[(1, 8), (2, 10)]));
    let full = field(&format!("{TITLE}:1:8"), 8, &(0..8).collect::<Vec<_>>());
    assert_eq!(decoded(&full, &show), Some(season(1, 1..=8)));
    let partial = field(&format!("{TITLE}:2:5"), 13, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12]);
    let mut expected = season(1, 1..=8);
    expected.extend([(2, 1), (2, 2), (2, 3), (2, 5)]);
    assert_eq!(decoded(&partial, &show), Some(expected));
}

#[test]
fn episodes_appended_after_the_marks_keep_the_anchor() {
    let marked = field(&format!("{TITLE}:1:8"), 8, &(0..8).collect::<Vec<_>>());
    let later = meta(videos(TITLE, &[(1, 8), (2, 8), (3, 4)]));
    assert_eq!(decoded(&marked, &later), Some(season(1, 1..=8)));
    let mut specials = videos(TITLE, &[(0, 3)]);
    specials.extend(videos(TITLE, &[(1, 8)]));
    assert_eq!(decoded(&marked, &meta(specials)), Some(season(1, 1..=8)), "videos inserted before the anchor shift it");
    let removed_before = field(&format!("{TITLE}:1:3"), 24, &[21, 22, 23]);
    assert_eq!(decoded(&removed_before, &meta(videos(TITLE, &[(1, 8), (2, 20)]))), Some(season(1, 1..=3)));
    assert_eq!(decoded(&removed_before, &meta(videos(TITLE, &[(1, 8)]))), Some(vec![]), "Stremio reads old bits only within the current list length");
}

#[test]
fn metadata_is_ordered_the_way_stremio_orders_it() {
    let mut shuffled = videos(TITLE, &[(2, 3), (1, 3)]);
    shuffled.swap(0, 2);
    shuffled.push(json!({"id":"trailer","released":"2020-01-01T00:00:00.000Z"}));
    let marked = field(&format!("{TITLE}:1:3"), 4, &[1, 2, 3]);
    assert_eq!(decoded(&marked, &meta(shuffled)), Some(season(1, 1..=3)));
    let tie = meta(vec![
        json!({"id":format!("{TITLE}:1:1"),"season":1,"episode":1,"released":"2021-01-02T00:00:00.000Z"}),
        json!({"id":"tt7767422:1:1:alt","season":1,"episode":1,"released":"2021-01-01T00:00:00.000Z"}),
    ]);
    let ids: Vec<_> = mapper::stremio_order(&tie).unwrap().into_iter().map(|v| v.id).collect();
    assert_eq!(ids, ["tt7767422:1:1:alt", "tt7767422:1:1"]);
}

#[test]
fn a_cleared_anchor_bit_still_reads_like_stremio() {
    let show = meta(videos(TITLE, &[(0, 1), (1, 2), (2, 6)]));
    let stale = field(&format!("{TITLE}:0:1"), 1, &[3, 4, 5, 6, 7, 8]);
    assert_eq!(decoded(&stale, &show), Some(season(2, 1..=6)));
}

#[test]
fn anchor_mismatch_and_unknown_metadata_go_to_review() {
    let marked = field(&format!("{TITLE}:4:1"), 1, &[0]);
    let show = meta(videos(TITLE, &[(1, 8)]));
    assert_eq!(mapper::decode_bitfield(&marked, TITLE, Some(&show)).reason(), Some("watched_anchor_missing"));
    assert_eq!(mapper::decode_bitfield(&marked, TITLE, None).reason(), Some("episode_metadata_missing"));
    let item = json!({"_id":TITLE,"type":"series","name":"Synthetic show","state":{"watched":marked}});
    let metadata = HashMap::from([(("series".to_owned(), TITLE.to_owned()), show)]);
    let (rows, summary) = mapper::map_verified(&[item], false, true, TIME, &metadata);
    assert!(rows.is_empty());
    assert_eq!(summary.needs_review, 1);
}

#[test]
fn flagged_watched_movie_imports_as_watched() {
    let movie = json!({"_id":"tt0000009","type":"movie","name":"Synthetic film",
        "state":{"timesWatched":0,"flaggedWatched":1,"timeOffset":0}});
    let (rows, summary) = mapper::map(&[movie], false, true, TIME);
    assert_eq!(summary.needs_review, 0);
    let progress = rows[0].progress.as_ref().unwrap();
    assert_eq!(progress.context["stremio_import_watched"], true);
    assert_eq!(progress.context["stremio_completion_only"], true);
}

const PARTIAL: &str = "tt0000101";
const FULL: &str = "tt0000102";
const MISMATCH: &str = "tt0000103";
const UNKNOWN: &str = "tt0000104";

fn library() -> Vec<Value> {
    let series = |id: &str, watched: String| {
        json!({"_id":id,"type":"series","name":format!("Synthetic {id}"),"removed":false,"temp":false,
            "state":{"watched":watched,"timeOffset":0,"timesWatched":1}})
    };
    vec![
        series(PARTIAL, field(&format!("{PARTIAL}:1:4"), 4, &[0, 1, 3])),
        series(FULL, field(&format!("{FULL}:2:3"), 6, &[0, 1, 2, 3, 4, 5])),
        series(MISMATCH, field(&format!("{MISMATCH}:9:9"), 3, &[0, 1, 2])),
        series(UNKNOWN, field(&format!("{UNKNOWN}:1:1"), 1, &[0])),
    ]
}

struct Abort(tokio::task::JoinHandle<()>);
impl Drop for Abort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn with_metadata(f: &mut super::tests::Fixture) -> Abort {
    f.app.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = crate::test_support::spawn(async move {
        let route = get(|UrlPath(id): UrlPath<String>| async move {
            let title = id.trim_end_matches(".json").to_owned();
            let videos = match title.as_str() {
                PARTIAL => videos(&title, &[(1, 6)]),
                FULL => videos(&title, &[(1, 3), (2, 3), (3, 2)]),
                MISMATCH => videos(&title, &[(1, 3)]),
                _ => return axum::http::StatusCode::NOT_FOUND.into_response(),
            };
            Json(json!({"meta":{"id":title,"type":"series","videos":videos}})).into_response()
        });
        axum::serve(listener, Router::new().route("/meta/series/:id", route)).await.unwrap();
    });
    Arc::get_mut(&mut f.app.stremio_import).unwrap().public_metadata_endpoint = Some(base);
    Abort(task)
}

async fn import(app: &App) -> Value {
    let preview = staged_preview(app).await;
    let (status, reviewed) = review_selection(app, &preview, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    let path = format!("/api/profiles/1/imports/stremio/{}/apply", preview["preview_id"].as_str().unwrap());
    let (status, applied) = request(app, "member-token-1", "POST", &path,
        json!({"confirm":true,"review_revision":reviewed["review_revision"]})).await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    json!({"reviewed":reviewed,"applied":applied})
}

fn watched_episodes(app: &App) -> Vec<String> {
    let db = app.db.lock().unwrap();
    let mut statement = db.prepare("SELECT id,position,duration,context FROM progress WHERE profile_id=1 AND type='series' ORDER BY id").unwrap();
    statement
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?, r.get::<_, f64>(2)?, r.get::<_, String>(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .filter(|(_, position, duration, context)| {
            let context: Value = serde_json::from_str(context).unwrap();
            library::watched(&json!({"position":position,"duration":duration}), &context)
        })
        .map(|(id, _, _, _)| id)
        .collect()
}

#[tokio::test]
async fn bitfields_import_as_watched_history_and_reimport_is_idempotent() {
    let mut f = fixture(library(), login()).await;
    let _metadata = with_metadata(&mut f).await;
    let local = format!("{PARTIAL}:1:2");
    let newer = TIME + 1000;
    f.app.db.lock().unwrap().execute(
        "INSERT INTO progress(profile_id,type,id,name,position,duration,updated_at,context,title_id) VALUES(1,'series',?1,'Local',300,1000,?2,?3,?4)",
        params![local, newer, json!({"series_id":PARTIAL,"season":1,"episode":2}).to_string(), PARTIAL],
    ).unwrap();

    let first = import(&f.app).await;
    let reasons: Vec<(String, String)> = first["reviewed"]["review_items"].as_array().unwrap().iter()
        .filter(|row| row["status"] == "needs_review")
        .map(|row| (row["name"].as_str().unwrap().to_owned(), row["reason"].as_str().unwrap().to_owned()))
        .collect();
    assert_eq!(reasons, [
        (format!("Synthetic {MISMATCH}"), "watched_anchor_missing".to_owned()),
        (format!("Synthetic {UNKNOWN}"), "episode_metadata_missing".to_owned()),
    ]);
    let mut expected: Vec<String> = [(1, 1), (1, 2), (1, 4)].iter().map(|(s, e)| format!("{PARTIAL}:{s}:{e}")).collect();
    expected.extend([(1, 1), (1, 2), (1, 3), (2, 1), (2, 2), (2, 3)].iter().map(|(s, e)| format!("{FULL}:{s}:{e}")));
    expected.sort();
    assert_eq!(watched_episodes(&f.app), expected);
    let (position, updated_at): (f64, i64) = f.app.db.lock().unwrap().query_row(
        "SELECT position,updated_at FROM progress WHERE profile_id=1 AND id=?1", [&local], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((position, updated_at), (300.0, newer), "newer local progress keeps its position and time");

    let before = counts(&f.app);
    let second = import(&f.app).await;
    assert_eq!(counts(&f.app), before);
    let summary = &second["applied"]["summary"];
    assert_eq!((summary["progress_added"].as_u64(), summary["progress_updated"].as_u64()), (Some(0), Some(0)), "{summary}");
    assert_eq!(watched_episodes(&f.app), expected);
}
