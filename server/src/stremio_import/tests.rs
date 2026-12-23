use super::*;
use crate::test_support::request;
use axum::{body::Body, http::Response as HttpResponse, routing::get};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const PATH: &str = "/api/profiles/1/imports/stremio/preview";
const DATE: &str = "2025-01-01T00:00:00.123Z";
const TIME: i64 = 1735689600;
fn movie(id: &str) -> Value {
    json!({"_id":id,"type":"movie","name":"Synthetic title","removed":false,"temp":false,
        "state":{"lastWatched":DATE,"timeOffset":12345,"duration":100000,"timesWatched":2}})
}

#[test]
fn verified_episode_bitfield_marks_only_verified_ids_without_date() {
    let item = json!({"_id":"tt2934286","type":"series","name":"Synthetic title",
        "state":{"watched":"tt2934286:1:2:2:eJxjAgAAAwAD","timesWatched":1}});
    let metadata = HashMap::from([(
        ("series".into(), "tt2934286".into()),
        json!({"videos":[{"id":"tt2934286:1:1","season":1,"episode":1},
            {"id":"tt2934286:1:2","season":1,"episode":2}] }),
    )]);
    let (rows, summary) = mapper::map_verified(&[item], false, true, TIME + 1, &metadata);
    assert_eq!(summary.needs_review, 0);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "tt2934286:1:2");
    let progress = rows[0].progress.as_ref().unwrap();
    assert_eq!(
        (progress.timestamp, progress.position, progress.duration),
        (0, 0.0, 0.0)
    );
    assert_eq!(progress.context["stremio_completion_only"], true);
    assert_eq!(progress.context["stremio_watch_date_unknown"], true);
    let non_imdb = json!({"_id":"series-opaque","type":"series","name":"Synthetic title",
        "state":{"watched":"opaque-episode-2:2:eJxjAgAAAwAD"}});
    let other = HashMap::from([(
        ("series".into(), "series-opaque".into()),
        json!({"videos":[
        {"id":"opaque-episode-1","season":1,"episode":1},
        {"id":"opaque-episode-2","season":1,"episode":2}]}),
    )]);
    let (rows, summary) = mapper::map_verified(&[non_imdb], false, true, TIME + 1, &other);
    assert_eq!(summary.needs_review, 0);
    assert_eq!(rows[0].id, "opaque-episode-2");
    assert_eq!(
        rows[0].progress.as_ref().unwrap().context["series_id"],
        "series-opaque"
    );
}

#[test]
fn verified_current_completion_survives_unusable_resume_and_movie_missing_date() {
    let metadata = HashMap::from([(
        ("series".into(), "tt2934286".into()),
        json!({"videos":[
        {"id":"tt2934286:1:1","season":1,"episode":1},
        {"id":"tt2934286:1:2","season":1,"episode":2}]}),
    )]);
    for (duration, date) in [(Value::Null, json!(DATE)), (json!(100000), Value::Null)] {
        let series = json!({"_id":"tt2934286","type":"series","name":"Synthetic title",
            "state":{"watched":"tt2934286:1:2:2:eJxjAgAAAwAD",
                "video_id":"tt2934286:1:2","timeOffset":12345,"duration":duration,
                "lastWatched":date}});
        let (rows, summary) = mapper::map_verified(&[series], false, true, TIME + 1, &metadata);
        assert!(
            summary.needs_review > 0,
            "missing resume should still require review"
        );
        let completion = rows
            .iter()
            .find(|row| row.id == "tt2934286:1:2")
            .and_then(|row| row.progress.as_ref())
            .expect("verified completion remains mapped");
        assert_eq!(
            (
                completion.position,
                completion.duration,
                completion.timestamp
            ),
            (0.0, 0.0, 0)
        );
        assert_eq!(completion.context["stremio_completion_only"], true);
    }
    for date in [Value::Null, json!("not-a-date")] {
        let mut movie = movie("tt1234567");
        movie["state"]["timeOffset"] = json!(0);
        movie["state"]["lastWatched"] = date;
        let (rows, _) = mapper::map(&[movie], false, true, TIME + 1);
        let completion = rows[0]
            .progress
            .as_ref()
            .expect("undated movie completion remains mapped");
        assert_eq!(
            (
                completion.position,
                completion.duration,
                completion.timestamp
            ),
            (0.0, 0.0, 0)
        );
        assert_eq!(completion.context["stremio_completion_only"], true);
        assert_eq!(completion.context["stremio_watch_date_unknown"], true);
    }
}

#[test]
fn movie_rewatch_without_usable_resume_retains_previous_completion() {
    for (duration, date) in [
        (Value::Null, json!(DATE)),
        (json!(0), json!(DATE)),
        (json!(100000), Value::Null),
        (json!(100000), json!("not-a-date")),
    ] {
        let mut item = movie("tt1234567");
        item["state"]["duration"] = duration;
        item["state"]["lastWatched"] = date;
        let (rows, summary) = mapper::map(&[item], false, true, TIME + 1);
        assert!(
            summary.needs_review > 0,
            "unusable rewatch must still require review"
        );
        let p = rows[0]
            .progress
            .as_ref()
            .expect("prior watched movie fact must survive");
        assert_eq!((p.position, p.duration, p.timestamp), (0.0, 0.0, 0));
        assert_eq!(p.context["stremio_import_watched"], true);
        assert_eq!(p.context["stremio_completion_only"], true);
        assert_eq!(p.context["stremio_watch_date_unknown"], true);
    }
    let (rows, summary) = mapper::map(&[movie("tt1234567")], false, true, TIME + 1);
    assert_eq!(summary.needs_review, 0);
    let p = rows[0].progress.as_ref().unwrap();
    assert_eq!((p.position, p.duration, p.timestamp), (12.345, 100.0, TIME));
    assert_eq!(p.context["stremio_import_watched"], true);
    assert!(p.context.get("stremio_completion_only").is_none());
}
#[tokio::test]
async fn legacy_progress_get_exports_authoritative_completion_fields() {
    let app = crate::auth_integration_tests::fixture();
    app.db.lock().unwrap().execute("INSERT INTO progress(profile_id,type,id,name,position,duration,updated_at,context,title_id) VALUES(1,'movie','tt1234567','Synthetic title',0,0,0,?1,'tt1234567')",
        [json!({"stremio_import_watched":true,"stremio_completion_only":true,"stremio_watch_date_unknown":true,"watched_override":true}).to_string()]).unwrap();
    let (status, rows) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/progress/page",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = rows["items"].clone();
    assert_eq!(rows[0]["watched"], true);
    assert_eq!(rows[0]["completion_only"], true);
    assert_eq!(rows[0]["resume_active"], false);
    assert_eq!(rows[0]["watch_date_known"], false);
    let (status, page) = request(
        &app,
        "member-token-1",
        "GET",
        "/api/profiles/1/progress/page",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    for field in [
        "watched",
        "completion_only",
        "resume_active",
        "watch_date_known",
    ] {
        assert_eq!(rows[0][field], page["items"][0][field]);
    }
}
#[test]
fn bitfield_rejects_missing_anchor_duplicate_ids_and_mismatched_coordinates() {
    let item = json!({"_id":"tt2934286","type":"series","name":"Synthetic title",
        "state":{"watched":"tt2934286:1:2:2:eJxjAgAAAwAD"}});
    let videos = json!([{"id":"tt2934286:1:1","season":1,"episode":1},
        {"id":"tt2934286:1:2","season":1,"episode":2}]);
    let mut meta = HashMap::from([(
        ("series".into(), "tt2934286".into()),
        json!({"videos":videos}),
    )]);
    for invalid in [
        json!([{"id":"tt2934286:1:1","season":1,"episode":1},{"id":"tt2934286:1:3","season":1,"episode":3}]),
        json!([{"id":"tt2934286:1:1","season":1,"episode":1},{"id":"tt2934286:1:1","season":1,"episode":1}]),
        json!([{"id":"tt2934286:1:1","season":1,"episode":1},{"id":"tt2934286:1:2","season":2,"episode":2}]),
    ] {
        meta.get_mut(&("series".into(), "tt2934286".into()))
            .unwrap()["videos"] = invalid;
        let (rows, summary) = mapper::map_verified(&[item.clone()], false, true, TIME + 1, &meta);
        assert!(rows.is_empty());
        assert!(summary.needs_review > 0);
    }
    meta.get_mut(&("series".into(), "tt2934286".into()))
        .unwrap()["videos"] = videos;
    for bitfield in [
        "tt2934286:1:2:2:garbage",
        "missing:2:eJxjAgAAAwAD",
        "tt2934286:1:2:0:eJxjAgAAAwAD",
        "tt2934286:1:2:2:eJxjBgAABwAH",
    ] {
        let mut wrong = item.clone();
        wrong["state"]["watched"] = json!(bitfield);
        let (rows, summary) = mapper::map_verified(&[wrong], false, true, TIME + 1, &meta);
        assert!(rows.is_empty());
        assert!(summary.needs_review > 0);
    }
}

#[tokio::test]
async fn old_receipt_repairs_completion_without_touching_active_resume_or_manual_correction() {
    let f = crate::auth_integration_tests::fixture();
    let db = f.db.lock().unwrap();
    let id = "tt2934286:1:2";
    let title = "tt2934286";
    db.execute("INSERT INTO progress(profile_id,type,id,name,poster,position,duration,updated_at,context,title_id) VALUES(1,'series',?1,'Local',NULL,12,100,?2,?3,?4)",
        params![id,TIME,json!({"series_id":title,"source_name":"local"}).to_string(),title]).unwrap();
    db.execute("INSERT INTO stremio_import_receipts(profile_id,source_account,type,id,progress_timestamp) VALUES(1,'synthetic-source','series',?1,?2)",params![id,TIME]).unwrap();
    let candidate = mapper::Candidate {
        kind: "series".into(),
        id: id.into(),
        title: title.into(),
        name: "Synthetic".into(),
        favorite: false,
        progress: Some(mapper::Progress {
            position: 0.0,
            duration: 0.0,
            timestamp: 0,
            context: json!({"series_id":title,
            "stremio_import_watched":true,"stremio_completion_only":true,"stremio_watch_date_unknown":true,"watched_override":true}),
        }),
        season_ids: Default::default(),
    };
    let first = merge(
        &db,
        1,
        "synthetic-source",
        &[candidate.clone()],
        Summary::default(),
        false,
    )
    .unwrap_or_else(|_| panic!("merge failed"));
    assert_eq!(first.progress_to_update, 1);
    let preview = review_rows(
        &db,
        1,
        "synthetic-source",
        &[candidate.clone()],
        &["opaque-handle".into()],
    )
    .unwrap_or_else(|_| panic!("review failed"));
    assert_eq!(preview[0]["watched"], true);
    assert_eq!(preview[0]["resume_active"], true);
    assert_eq!(preview[0]["completion_only"], false);
    assert_eq!(preview[0]["position"], 12.0);
    merge(
        &db,
        1,
        "synthetic-source",
        &[candidate.clone()],
        Summary::default(),
        true,
    )
    .unwrap_or_else(|_| panic!("merge failed"));
    let (time, position, duration, raw): (i64, f64, f64, String) = db
        .query_row(
            "SELECT updated_at,position,duration,context FROM progress WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    let context: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!((time, position, duration), (TIME, 12.0, 100.0));
    assert_eq!(context["stremio_import_watched"], true);
    assert_eq!(context["source_name"], "local");
    assert!(context.get("stremio_completion_only").is_none());
    assert_eq!(
        merge(
            &db,
            1,
            "synthetic-source",
            &[candidate.clone()],
            Summary::default(),
            false
        )
        .unwrap_or_else(|_| panic!("merge failed"))
        .progress_to_update,
        0
    );
    db.execute(
        "UPDATE progress SET context=?1 WHERE id=?2",
        params![
            json!({"progress_corrected":true,"watched_override":false}).to_string(),
            id
        ],
    )
    .unwrap();
    assert_eq!(
        merge(
            &db,
            1,
            "synthetic-source",
            &[candidate],
            Summary::default(),
            false
        )
        .unwrap_or_else(|_| panic!("merge failed"))
        .progress_to_update,
        0
    );
}

fn watched_series_resume_candidates() -> Vec<mapper::Candidate> {
    series_resume_candidates_with_bits([0xff, 0x0f])
}

fn series_resume_candidates_with_bits(bits: [u8; 2]) -> Vec<mapper::Candidate> {
    series_candidates(
        bits,
        json!({"lastWatched":DATE,"video_id":"tt2934286:2:9","timeOffset":30000,"duration":100000}),
    )
}

fn series_candidates(bits: [u8; 2], mut state: Value) -> Vec<mapper::Candidate> {
    use base64::Engine;
    use std::io::Write;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&bits).unwrap();
    let bits = base64::engine::general_purpose::STANDARD.encode(encoder.finish().unwrap());
    state["watched"] = json!(format!("tt2934286:2:12:12:{bits}"));
    let item = json!({"_id":"tt2934286","type":"series","name":"Synthetic title","state":state});
    let videos: Vec<_> = (1..=12)
        .map(|episode| {
            json!({"id":format!("tt2934286:2:{episode}"),
        "season":2,"episode":episode})
        })
        .collect();
    let metadata = HashMap::from([(
        ("series".into(), "tt2934286".into()),
        json!({"videos":videos}),
    )]);
    mapper::map_verified(&[item], false, true, TIME + 1, &metadata).0
}

#[tokio::test]
async fn a_finished_current_episode_is_a_dated_completion_that_updates_an_undated_one() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    let undated = series_candidates([0xff, 0x0f], json!({"timesWatched":1}));
    merge(&db, 1, "synthetic-source", &undated, Summary::default(), true)
        .unwrap_or_else(|_| panic!("merge failed"));
    let finished = series_candidates(
        [0xff, 0x0f],
        json!({"lastWatched":DATE,"video_id":"tt2934286:2:12","timeOffset":0,"duration":100000,"timesWatched":1}),
    );
    let twelve = finished
        .iter()
        .filter(|c| c.id == "tt2934286:2:12")
        .collect::<Vec<_>>();
    assert_eq!(twelve.len(), 1);
    let progress = twelve[0].progress.as_ref().unwrap();
    assert_eq!(progress.timestamp, TIME);
    assert_eq!(progress.context["watched_override"], true);
    assert_eq!(progress.context["stremio_import_watched"], true);
    assert!(progress.context["stremio_completion_only"].is_null());
    merge(&db, 1, "synthetic-source", &finished, Summary::default(), true)
        .unwrap_or_else(|_| panic!("merge failed"));
    let row: (f64, f64, i64) = db.query_row(
        "SELECT position,duration,updated_at FROM progress WHERE profile_id=1 AND id='tt2934286:2:12'",
        [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!(row, (100.0, 100.0, TIME));
    let queue = continuation::queue(&db, 1, 0, 10).unwrap();
    assert_eq!(queue["items"][0]["id"], "tt2934286:2:12");
    assert_eq!(queue["items"][0]["watched"], true);
}

#[tokio::test]
async fn imported_watched_resume_anchors_queue_on_last_verified_watched_episode() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    let candidates = watched_series_resume_candidates();
    merge(
        &db,
        1,
        "synthetic-source",
        &candidates,
        Summary::default(),
        true,
    )
    .unwrap_or_else(|_| panic!("merge failed"));
    let queue = continuation::queue(&db, 1, 0, 10).unwrap();
    assert_eq!(queue["items"][0]["id"], "tt2934286:2:12");
    assert_eq!(queue["items"][0]["season"], 2);
    assert_eq!(queue["items"][0]["episode"], 12);
    assert_eq!(queue["items"][0]["watched"], true);
    assert_eq!(queue["items"][0]["updated_at"], TIME);
    let original: (f64, f64, i64) = db.query_row(
        "SELECT position,duration,updated_at FROM progress WHERE profile_id=1 AND id='tt2934286:2:9'",
        [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!(original, (30.0, 100.0, TIME));
    let target: (f64, f64, i64) = db.query_row(
        "SELECT position,duration,updated_at FROM progress WHERE profile_id=1 AND id='tt2934286:2:12'",
        [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!(target, (0.0, 0.0, 0));
    let replay = merge(
        &db,
        1,
        "synthetic-source",
        &candidates,
        Summary::default(),
        false,
    )
    .unwrap_or_else(|_| panic!("merge failed"));
    assert_eq!((replay.progress_to_add, replay.progress_to_update), (0, 0));
}

#[tokio::test]
async fn imported_continuation_repairs_legacy_receipt_once_without_changing_playback() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    let candidates = watched_series_resume_candidates();
    let mut legacy = candidates.clone();
    for c in &mut legacy {
        c.progress
            .as_mut()
            .unwrap()
            .context
            .as_object_mut()
            .unwrap()
            .remove("stremio_continuation");
    }
    merge(
        &db,
        1,
        "synthetic-source",
        &legacy,
        Summary::default(),
        true,
    )
    .unwrap_or_else(|_| panic!("merge failed"));
    let rows = |db: &Connection| {
        db.prepare("SELECT id,position,duration,updated_at FROM progress ORDER BY id")
            .unwrap()
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let before = rows(&db);
    assert_eq!(
        continuation::queue(&db, 1, 0, 10).unwrap()["items"][0]["id"],
        "tt2934286:2:9"
    );
    let plan = merge(
        &db,
        1,
        "synthetic-source",
        &candidates,
        Summary::default(),
        false,
    )
    .unwrap_or_else(|_| panic!("merge failed"));
    assert_eq!(plan.progress_to_update, 1);
    let applied = merge(
        &db,
        1,
        "synthetic-source",
        &candidates,
        Summary::default(),
        true,
    )
    .unwrap_or_else(|_| panic!("merge failed"));
    assert_eq!(applied.progress_updated, 1);
    assert_eq!(before, rows(&db));
    assert_eq!(
        continuation::queue(&db, 1, 0, 10).unwrap()["items"][0]["id"],
        "tt2934286:2:12"
    );
    let replay = merge(
        &db,
        1,
        "synthetic-source",
        &candidates,
        Summary::default(),
        false,
    )
    .unwrap_or_else(|_| panic!("merge failed"));
    assert_eq!((replay.progress_to_add, replay.progress_to_update), (0, 0));
}

#[tokio::test]
async fn imported_continuation_does_not_override_new_playback_or_manual_decisions() {
    for action in ["playback", "watched", "unwatched"] {
        let app = crate::auth_integration_tests::fixture();
        let candidates = watched_series_resume_candidates();
        {
            let db = app.db.lock().unwrap();
            merge(
                &db,
                1,
                "synthetic-source",
                &candidates,
                Summary::default(),
                true,
            )
            .unwrap_or_else(|_| panic!("merge failed"));
        }
        let (path, body) = if action == "playback" {
            (
                "/api/profiles/1/progress",
                json!({"record":{"identity":{"id":"tt2934286:2:9","kind":"series","ids":[],"episode":{"order":"aired","season":2,"episode":9},"edition":null},"provider_id":"fixture","title":"Synthetic title","poster":null,"landscape":null,"position_millis":40_000,"duration_millis":100_000,"updated_at_millis":0,"completed_at_millis":null,"parent_identity":{"id":"tt2934286","kind":"series","ids":[],"episode":null,"edition":null}}}),
            )
        } else {
            (
                "/api/profiles/1/progress/correct",
                json!({"id":"tt2934286:2:9","type":"series","name":"Synthetic title","action":action}),
            )
        };
        assert_eq!(
            request(&app, "member-token-1", "PUT", path, body).await.0,
            StatusCode::OK
        );
        let db = app.db.lock().unwrap();
        let queue = continuation::queue(&db, 1, 0, 10).unwrap();
        assert_eq!(queue["items"][0]["id"], "tt2934286:2:9", "{action}");
        if action == "playback" {
            assert_eq!(queue["items"][0]["position"], 40.0);
        }
        let replay = merge(
            &db,
            1,
            "synthetic-source",
            &candidates,
            Summary::default(),
            false,
        )
        .unwrap_or_else(|_| panic!("merge failed"));
        assert_eq!(replay.progress_to_update, 0);
    }
}

#[tokio::test]
async fn imported_continuation_requires_watched_resume_and_selected_valid_target() {
    for case in [
        "unwatched_resume",
        "excluded_target",
        "corrected_target",
        "special_target",
    ] {
        let app = crate::auth_integration_tests::fixture();
        let db = app.db.lock().unwrap();
        let mut candidates = if case == "unwatched_resume" {
            series_resume_candidates_with_bits([0xff, 0x0e])
        } else {
            watched_series_resume_candidates()
        };
        if case == "excluded_target" {
            candidates.retain(|c| c.id != "tt2934286:2:12");
        }
        if case == "corrected_target" || case == "special_target" {
            let target = candidates
                .iter_mut()
                .find(|c| c.id == "tt2934286:2:12")
                .unwrap()
                .progress
                .as_mut()
                .unwrap();
            if case == "corrected_target" {
                target.context["progress_corrected"] = json!(true);
                target.context["watched_override"] = json!(false);
            } else {
                target.context["season"] = json!(0);
            }
        }
        merge(
            &db,
            1,
            "synthetic-source",
            &candidates,
            Summary::default(),
            true,
        )
        .unwrap_or_else(|_| panic!("merge failed"));
        assert_eq!(
            continuation::queue(&db, 1, 0, 10).unwrap()["items"][0]["id"],
            "tt2934286:2:9",
            "{case}"
        );
    }
}

#[tokio::test]
async fn imported_continuation_repair_requires_unchanged_receipt_owned_activity() {
    for case in ["newer_playback", "manual_correction", "different_source"] {
        let app = crate::auth_integration_tests::fixture();
        let db = app.db.lock().unwrap();
        let candidates = watched_series_resume_candidates();
        let mut legacy = candidates.clone();
        for c in &mut legacy {
            c.progress
                .as_mut()
                .unwrap()
                .context
                .as_object_mut()
                .unwrap()
                .remove("stremio_continuation");
        }
        merge(
            &db,
            1,
            "synthetic-source",
            &legacy,
            Summary::default(),
            true,
        )
        .unwrap_or_else(|_| panic!("merge failed"));
        if case == "newer_playback" {
            db.execute(
                "UPDATE progress SET updated_at=?1 WHERE id='tt2934286:2:9'",
                [TIME + 1],
            )
            .unwrap();
        } else if case == "manual_correction" {
            db.execute("UPDATE progress SET context=json_set(context,'$.progress_corrected',json('true')) WHERE id='tt2934286:2:9'", []).unwrap();
        }
        let source = if case == "different_source" {
            "other-source"
        } else {
            "synthetic-source"
        };
        let plan = merge(&db, 1, source, &candidates, Summary::default(), false)
            .unwrap_or_else(|_| panic!("merge failed"));
        assert_eq!(plan.progress_to_update, 0, "{case}");
    }
}

#[tokio::test]
async fn imported_continuation_repairs_old_resume_and_completion_in_one_pass() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    let candidates = watched_series_resume_candidates();
    let mut legacy = candidates
        .iter()
        .find(|c| c.id == "tt2934286:2:9")
        .unwrap()
        .clone();
    let context = legacy
        .progress
        .as_mut()
        .unwrap()
        .context
        .as_object_mut()
        .unwrap();
    context.remove("stremio_continuation");
    context.remove("stremio_import_watched");
    merge(
        &db,
        1,
        "synthetic-source",
        &[legacy],
        Summary::default(),
        true,
    )
    .unwrap_or_else(|_| panic!("merge failed"));
    merge(
        &db,
        1,
        "synthetic-source",
        &candidates,
        Summary::default(),
        true,
    )
    .unwrap_or_else(|_| panic!("merge failed"));
    assert_eq!(
        continuation::queue(&db, 1, 0, 10).unwrap()["items"][0]["id"],
        "tt2934286:2:12"
    );
    let original: (f64, f64, i64) = db
        .query_row(
            "SELECT position,duration,updated_at FROM progress WHERE id='tt2934286:2:9'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(original, (30.0, 100.0, TIME));
}

#[tokio::test]
async fn imported_continuation_keeps_title_order_hiding_and_normal_next_cache() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    merge(
        &db,
        1,
        "synthetic-source",
        &watched_series_resume_candidates(),
        Summary::default(),
        true,
    )
    .unwrap_or_else(|_| panic!("merge failed"));
    db.execute("INSERT INTO progress(profile_id,type,id,name,position,duration,updated_at,context,title_id) VALUES(1,'movie','tt1234567','Other activity',10,100,?1,'{}','tt1234567')", [TIME+1]).unwrap();
    let stale =
        json!({"status":"next","item":{"id":"stale-next","type":"series","queue_status":"next"}});
    db.execute("INSERT INTO continuation_cache(profile_id,series_id,from_id,result,updated_at) VALUES(1,'tt2934286','tt2934286:2:9',?1,?2)", params![stale.to_string(),util::now()]).unwrap();
    let queue = continuation::queue(&db, 1, 0, 10).unwrap();
    assert_eq!(queue["items"][0]["id"], "tt1234567");
    assert_eq!(queue["items"][1]["id"], "tt2934286:2:12");
    assert_eq!(queue["items"][1]["updated_at"], TIME);
    let next = json!({"status":"next","item":{"id":"tt2934286:3:1","type":"series","series_id":"tt2934286","season":3,"episode":1,"position":0,"duration":0,"queue_status":"next"}});
    db.execute("INSERT INTO continuation_cache(profile_id,series_id,from_id,result,updated_at) VALUES(1,'tt2934286','tt2934286:2:12',?1,?2)", params![next.to_string(),util::now()]).unwrap();
    let queue = continuation::queue(&db, 1, 0, 10).unwrap();
    assert_eq!(queue["items"][1]["id"], "tt2934286:3:1");
    assert_eq!(
        queue["items"][1]["previous_episode"]["id"],
        "tt2934286:2:12"
    );
    db.execute(
        "INSERT INTO queue_hidden(profile_id,type,title_id) VALUES(1,'series','tt2934286')",
        [],
    )
    .unwrap();
    assert_eq!(
        continuation::queue(&db, 1, 0, 10).unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn completion_only_never_ranks_over_real_series_activity() {
    let app = crate::auth_integration_tests::fixture();
    {
        let db = app.db.lock().unwrap();
        for (id, position, time, context) in [
            (
                "tt2934286:1:1",
                10.0,
                TIME,
                json!({"series_id":"tt2934286","season":1,"episode":1}),
            ),
            (
                "tt2934286:1:2",
                0.0,
                TIME + 1,
                json!({"series_id":"tt2934286","season":1,"episode":2,"stremio_import_watched":true,"stremio_completion_only":true,"stremio_watch_date_unknown":true,"watched_override":true}),
            ),
        ] {
            db.execute("INSERT INTO progress(profile_id,type,id,name,position,duration,updated_at,context,title_id) VALUES(1,'series',?1,'Synthetic title',?2,100,?3,?4,'tt2934286')",params![id,position,time,context.to_string()]).unwrap();
        }
        let queue = continuation::queue(&db, 1, 0, 10).unwrap();
        assert_eq!(queue["items"][0]["id"], "tt2934286:1:1");
        assert_eq!(queue["items"].as_array().unwrap().len(), 1);
    }
}
fn credentials() -> Value {
    json!({"email":"synthetic@example.invalid","password":"synthetic-private-password","import_library":true,"import_progress":true})
}
fn artifact_directory() -> tempfile::TempDir {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../android/qualification/artifacts/stremio-import-tests");
    std::fs::create_dir_all(&path).unwrap();
    tempfile::tempdir_in(path).unwrap()
}
pub(super) struct Fixture {
    pub(super) app: App,
    _directory: tempfile::TempDir,
    task: tokio::task::JoinHandle<()>,
    calls: Arc<AtomicUsize>,
    addon_response: Arc<Mutex<Value>>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
pub(super) async fn fixture(items: Vec<Value>, login: Value) -> Fixture {
    fixture_with(items, login, None).await
}
async fn fixture_with(
    items: Vec<Value>,
    login: Value,
    on_data: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Fixture {
    let mut app = crate::auth_integration_tests::fixture();
    let directory = artifact_directory();
    let calls = Arc::new(AtomicUsize::new(0));
    let login_calls = calls.clone();
    let addon_response = Arc::new(Mutex::new(json!({"addons":[]})));
    let addon_data = addon_response.clone();
    let source = Router::new()
        .route(
            "/login",
            post(move |Json(body): Json<Value>| {
                let result = login.clone();
                let calls = login_calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(body["type"], "Login");
                    assert_eq!(body["email"], "synthetic@example.invalid");
                    assert_eq!(body["password"], "synthetic-private-password");
                    Json(result)
                }
            }),
        )
        .route(
            "/datastoreGet",
            post(move |Json(body): Json<Value>| {
                let items = items.clone();
                let on_data = on_data.clone();
                async move {
                    assert_eq!(body["authKey"], "synthetic-token");
                    assert_eq!(body["collection"], "libraryItem");
                    assert_eq!(body["all"], true);
                    if let Some(action) = on_data {
                        action();
                    }
                    Json(json!({"result":items}))
                }
            }),
        )
        .route(
            "/addonCollectionGet",
            post(move |Json(body): Json<Value>| {
                let result = addon_data.lock().unwrap().clone();
                async move {
                    assert_eq!(body["authKey"], "synthetic-token");
                    assert_eq!(body["update"], false);
                    assert_eq!(body["addFromURL"], json!([]));
                    Json(json!({"result":result}))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let task = crate::test_support::spawn(async move {
        axum::serve(listener, source).await.unwrap();
    });
    let service = Arc::get_mut(&mut app.stremio_import).unwrap();
    service.public_metadata_endpoint = Some(endpoint.clone());
    service.endpoint = Some(endpoint);
    service.backup_directory = Some(directory.path().join("backups"));
    Fixture {
        app,
        _directory: directory,
        task,
        calls,
        addon_response,
    }
}
pub(super) fn login() -> Value {
    json!({"result":{"authKey":"synthetic-token","user":{"_id":"synthetic-source-account"}}})
}
async fn get_preview(app: &App) -> Value {
    let (status, body) = request(app, "member-token-1", "POST", PATH, credentials()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}
async fn apply_preview(app: &App, preview: &Value) -> (StatusCode, Value) {
    request(
        app,
        "member-token-1",
        "POST",
        &format!(
            "/api/profiles/1/imports/stremio/{}/apply",
            preview["preview_id"].as_str().unwrap()
        ),
        json!({"confirm":true}),
    )
    .await
}
pub(super) fn counts(app: &App) -> (i64, i64, i64) {
    let db = app.db.lock().unwrap();
    let count = |table| {
        db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    };
    (
        count("favorites"),
        count("progress"),
        count("stremio_import_receipts"),
    )
}

pub(super) async fn staged_preview(app: &App) -> Value {
    let mut body = credentials();
    body["inspect_addons"] = json!(true);
    let (status, response) = request(app, "member-token-1", "POST", PATH, body).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    response
}

pub(super) async fn review_selection(app: &App, preview: &Value, ids: Value) -> (StatusCode, Value) {
    request(
        app,
        "member-token-1",
        "POST",
        &format!(
            "/api/profiles/1/imports/stremio/{}/review",
            preview["preview_id"].as_str().unwrap()
        ),
        json!({"selected_addons":ids}),
    )
    .await
}

#[tokio::test]
async fn repeated_review_keeps_handles_and_requires_current_apply_version() {
    let f = fixture(vec![movie("tt0000001"), movie("tt0000002")], login()).await;
    let preview = staged_preview(&f.app).await;
    assert_eq!(preview["review_revision"], 0);
    let (status, first) = review_selection(&f.app, &preview, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["review_revision"], 1);
    let id = preview["preview_id"].as_str().unwrap();
    let review_path = format!("/api/profiles/1/imports/stremio/{id}/review");
    let apply_path = format!("/api/profiles/1/imports/stremio/{id}/apply");
    let (status, second) = request(
        &f.app,
        "member-token-1",
        "POST",
        &review_path,
        json!({"selected_addons":[],"expected_review_revision":1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["review_revision"], 2);
    let first_ids: Vec<_> = first["review_items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["item_id"].clone())
        .collect();
    let second_ids: Vec<_> = second["review_items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["item_id"].clone())
        .collect();
    assert_eq!(first_ids, second_ids);
    assert_eq!(second_ids.len(), 2);
    assert_eq!(counts(&f.app), (0, 0, 0));
    assert_eq!(
        request(
            &f.app,
            "member-token-1",
            "POST",
            &review_path,
            json!({"selected_addons":[],"expected_review_revision":1})
        )
        .await
        .1["error_code"],
        "stremio_preview_stale"
    );
    assert_eq!(
        request(
            &f.app,
            "member-token-1",
            "POST",
            &apply_path,
            json!({"confirm":true,"review_revision":1})
        )
        .await
        .1["error_code"],
        "stremio_preview_stale"
    );
    let confirmed = json!({"confirm":true,"review_revision":2,"excluded_items":[second_ids[0]]});
    let (status, result) = request(
        &f.app,
        "member-token-1",
        "POST",
        &apply_path,
        confirmed.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(counts(&f.app), (1, 1, 1));
    assert_eq!(
        request(&f.app, "member-token-1", "POST", &apply_path, confirmed)
            .await
            .1["already_completed"],
        true
    );
    assert_eq!(
        request(
            &f.app,
            "member-token-1",
            "POST",
            &apply_path,
            json!({"confirm":true,"review_revision":1,"excluded_items":[second_ids[0]]})
        )
        .await
        .1["error_code"],
        "stremio_preview_stale"
    );
}

#[tokio::test]
async fn failed_review_can_retry_from_last_published_version() {
    let f = fixture(vec![movie("tt0000001")], login()).await;
    let preview = staged_preview(&f.app).await;
    let id = preview["preview_id"].as_str().unwrap();
    let review_path = format!("/api/profiles/1/imports/stremio/{id}/review");
    let apply_path = format!("/api/profiles/1/imports/stremio/{id}/apply");
    assert_eq!(
        request(
            &f.app,
            "member-token-1",
            "POST",
            &review_path,
            json!({"selected_addons":["unknown"],"expected_review_revision":0})
        )
        .await
        .1["error_code"],
        "stremio_invalid_request"
    );
    let permits = f.app.stremio_import.fetches.acquire_many(4).await.unwrap();
    assert_eq!(
        request(
            &f.app,
            "member-token-1",
            "POST",
            &review_path,
            json!({"selected_addons":[],"expected_review_revision":0})
        )
        .await
        .1["error_code"],
        "stremio_import_busy"
    );
    assert_ne!(
        request(
            &f.app,
            "member-token-1",
            "POST",
            &apply_path,
            json!({"confirm":true,"review_revision":0})
        )
        .await
        .0,
        StatusCode::OK
    );
    drop(permits);
    let (status, reviewed) = request(
        &f.app,
        "member-token-1",
        "POST",
        &review_path,
        json!({"selected_addons":[],"expected_review_revision":0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert_eq!(reviewed["review_revision"], 1);
    assert_eq!(counts(&f.app), (0, 0, 0));
}

#[tokio::test]
async fn failed_changed_review_preserves_published_plan_and_version() {
    let f = fixture(vec![movie("tt0000001")], login()).await;
    *f.addon_response.lock().unwrap() = json!({"addons":[
        {"transportUrl":"http://127.0.0.1/manifest.json","manifest":{"id":"unsafe","name":"Unavailable","resources":["meta"]}}
    ]});
    let preview = staged_preview(&f.app).await;
    let (status, first) = review_selection(&f.app, &preview, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let id = preview["preview_id"].as_str().unwrap();
    let review_path = format!("/api/profiles/1/imports/stremio/{id}/review");
    let apply_path = format!("/api/profiles/1/imports/stremio/{id}/apply");
    let (status, failure) = request(
        &f.app,
        "member-token-1",
        "POST",
        &review_path,
        json!({"selected_addons":[preview["addons"][0]["item_id"]],"expected_review_revision":1}),
    )
    .await;
    assert_eq!(status, StatusCode::FAILED_DEPENDENCY);
    assert_eq!(failure["error_code"], "stremio_addon_unavailable");
    assert_eq!(
        failure["failed_addon_items"],
        json!([preview["addons"][0]["item_id"]])
    );
    assert!(!failure.to_string().contains("127.0.0.1"));
    assert!(!failure.to_string().contains("manifest.json"));
    {
        let slots = f.app.stremio_import.pending.lock().unwrap();
        let plan = slots.get(id).unwrap().preview.as_ref().unwrap();
        assert_eq!(plan.review_revision, 1);
        assert!(plan.reviewed);
        assert!(!plan.review_in_progress);
        assert_eq!(plan.candidates.len(), 1);
    }
    assert_eq!(counts(&f.app), (0, 0, 0));
    let (status, second) = request(
        &f.app,
        "member-token-1",
        "POST",
        &review_path,
        json!({"selected_addons":[],"expected_review_revision":1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["review_revision"], 2);
    assert_eq!(
        second["review_items"][0]["item_id"],
        first["review_items"][0]["item_id"]
    );
    assert_eq!(
        request(
            &f.app,
            "member-token-1",
            "POST",
            &apply_path,
            json!({"confirm":true,"review_revision":1})
        )
        .await
        .1["error_code"],
        "stremio_preview_stale"
    );
}

#[tokio::test]
async fn no_addon_imdb_bitfields_are_verified_beyond_first_sixteen_without_guessing_opaque() {
    use axum::extract::Path;
    let mut items: Vec<Value> = (0..20)
        .map(|n| {
            json!({"_id":format!("opaque-{n}"),"type":"series","name":"Synthetic title",
        "state":{"watched":"opaque-episode-2:2:eJxjAgAAAwAD"}})
        })
        .collect();
    items.extend((1..=19).map(|n| {
        let id = format!("tt{n:07}");
        json!({"_id":id,"type":"series","name":"Synthetic title",
            "state":{"watched":format!("{id}:1:2:2:eJxjAgAAAwAD")}})
    }));
    let mut f = fixture(items, login()).await;
    f.app.addons.allow_test_loopback = true;
    let calls = Arc::new(AtomicUsize::new(0));
    let received = calls.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upstream = crate::test_support::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/meta/series/:id",
                get(move |Path(id): Path<String>| {
                    let received = received.clone();
                    async move {
                        received.fetch_add(1, Ordering::SeqCst);
                        let title = id.trim_end_matches(".json");
                        Json(json!({"meta":{"id":title,"type":"series","videos":[
                    {"id":format!("{title}:1:1"),"season":1,"episode":1},
                    {"id":format!("{title}:1:2"),"season":1,"episode":2}]}}))
                    }
                }),
            ),
        )
        .await
        .unwrap();
    });
    Arc::get_mut(&mut f.app.stremio_import)
        .unwrap()
        .public_metadata_endpoint = Some(base);
    let preview = staged_preview(&f.app).await;
    let (status, reviewed) = review_selection(&f.app, &preview, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    let rows = reviewed["review_items"].as_array().unwrap();
    assert_eq!(
        rows.iter().filter(|r| r["completion_only"] == true).count(),
        19
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        19,
        "opaque identity must never fetch public IMDb metadata"
    );
    assert!(rows
        .iter()
        .any(|r| r["status"] == "needs_review" && r["selectable"] == false));
    assert_eq!(reviewed["summary"]["needs_review"], 20);
    upstream.abort();
}
#[tokio::test]
async fn metadata_deadline_keeps_fast_verified_results_and_bounds_inflight() {
    use axum::extract::Path;
    use base64::Engine;
    struct Active(Arc<AtomicUsize>);
    impl Drop for Active {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let items: Vec<Value> = (1..=16)
        .map(|n| {
            let id = format!("tt{n:07}");
            json!({"_id":id,"type":"series","name":"Synthetic title",
            "state":{"watched":format!("{id}:1:2:2:eJxjAgAAAwAD")}})
        })
        .collect();
    let mut f = fixture(items, login()).await;
    Arc::get_mut(&mut f.app.stremio_import)
        .unwrap()
        .metadata_deadline = Some(Duration::from_secs(8));
    let vault = Arc::new(crate::secret_store::Vault::from_json(&json!({"active":"fixture","keys":{"fixture":base64::engine::general_purpose::STANDARD.encode([8u8;32])}}).to_string()).unwrap());
    f.app.secret_vault = Some(vault.clone());
    f.app.addons.vault = Some(vault);
    f.app.addons.allow_test_loopback = true;
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/manifest.json", listener.local_addr().unwrap());
    let active_for_route = active.clone();
    let maximum_for_route = maximum.clone();
    let upstream = crate::test_support::spawn(async move {
        axum::serve(listener,Router::new()
            .route("/manifest.json",get(||async {Json(json!({"id":"synthetic.meta","name":"Synthetic","types":["series"],"resources":["meta"]}))}))
            .route("/meta/series/:id",get(move |Path(id):Path<String>| {
                let active = active_for_route.clone();
                let maximum = maximum_for_route.clone();
                async move {
                    let current = active.fetch_add(1,Ordering::SeqCst)+1;
                    maximum.fetch_max(current,Ordering::SeqCst);
                    let _guard = Active(active);
                    if id.starts_with("tt0000001") || id.starts_with("tt0000002") {
                        tokio::time::sleep(Duration::from_secs(12)).await;
                    }
                    let title = id.trim_end_matches(".json");
                    Json(json!({"meta":{"id":title,"type":"series","videos":[
                        {"id":format!("{title}:1:1"),"season":1,"episode":1},
                        {"id":format!("{title}:1:2"),"season":1,"episode":2}]}}))
                }
            }))).await.unwrap();
    });
    *f.addon_response.lock().unwrap() = json!({"addons":[{"manifest":{"id":"synthetic.meta","name":"Synthetic","resources":["meta"]},"transportUrl":url}]});
    let preview = staged_preview(&f.app).await;
    let (status, reviewed) =
        review_selection(&f.app, &preview, json!([preview["addons"][0]["item_id"]])).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert!(
        reviewed["review_items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["completion_only"] == true),
        "completed fast metadata must survive deadline"
    );
    assert!(reviewed["summary"]["needs_review"].as_u64().unwrap() >= 2);
    assert!(maximum.load(Ordering::SeqCst) > 1);
    assert!(maximum.load(Ordering::SeqCst) <= 8);
    upstream.abort();
}
async fn addon_host(delay: Duration) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    use axum::extract::Path;
    struct Active(Arc<AtomicUsize>);
    impl Drop for Active {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let peak = maximum.clone();
    let task = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new()
            .route("/:name/manifest.json", get(move |Path(name): Path<String>| {
                let (active, maximum) = (active.clone(), maximum.clone());
                async move {
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    maximum.fetch_max(current, Ordering::SeqCst);
                    let _guard = Active(active);
                    tokio::time::sleep(delay).await;
                    match name.as_str() {
                        "broken" => "not a manifest".into_response(),
                        "renamed" => Json(json!({"id":"other.id","name":"Renamed","resources":["stream"]})).into_response(),
                        _ => Json(json!({"id":format!("synthetic.{name}"),"name":"Synthetic","resources":["stream"]})).into_response(),
                    }
                }
            })))
            .await.unwrap();
    });
    (base, peak, task)
}
fn collection(base: &str, names: &[&str]) -> Value {
    json!({"addons":names.iter().map(|name| {
        let id = if *name == "renamed" { "synthetic.renamed".to_owned() } else { format!("synthetic.{name}") };
        json!({"transportUrl":format!("{base}/{name}/manifest.json"),"manifest":{"id":id,"name":"Synthetic","resources":["stream"]}})
    }).collect::<Vec<_>>()})
}

#[tokio::test]
async fn review_reports_every_failing_addon_with_a_fixed_reason() {
    let mut f = fixture(vec![movie("tt0000001")], login()).await;
    f.app.addons.allow_test_loopback = true;
    let (base, _, host) = addon_host(Duration::from_millis(20)).await;
    *f.addon_response.lock().unwrap() = collection(&base, &["ok1", "renamed", "ok2", "broken"]);
    let preview = staged_preview(&f.app).await;
    let ids: Vec<Value> = preview["addons"].as_array().unwrap().iter().map(|a| a["item_id"].clone()).collect();
    let (status, failure) = review_selection(&f.app, &preview, json!(ids)).await;
    assert_eq!(status, StatusCode::FAILED_DEPENDENCY, "{failure}");
    assert_eq!(failure["error_code"], "stremio_addon_unavailable");
    assert_eq!(failure["failed_addon_items"], json!([ids[1], ids[3]]));
    let reasons = failure["failed_addon_reasons"].as_object().unwrap();
    assert_eq!(reasons.len(), 2);
    assert_eq!(reasons[ids[1].as_str().unwrap()], "manifest_id_changed");
    assert_eq!(reasons[ids[3].as_str().unwrap()], "addon_protocol_invalid");
    assert!(!failure.to_string().contains(&base) && !failure.to_string().contains("manifest.json"));
    let path = import_path(&preview, "review");
    let (status, reviewed) = request(&f.app, "member-token-1", "POST", &path,
        json!({"selected_addons":[ids[0], ids[2]],"expected_review_revision":0})).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert_eq!(reviewed["addons_to_add"], 2);
    host.abort();
}

#[tokio::test]
async fn many_selected_addons_queue_on_the_manifest_check_limit_instead_of_failing() {
    let mut f = fixture(vec![movie("tt0000001")], login()).await;
    f.app.addons.allow_test_loopback = true;
    let (base, peak, host) = addon_host(Duration::from_millis(150)).await;
    *f.addon_response.lock().unwrap() = collection(&base, &["ok1", "ok2", "ok3", "ok4", "ok5", "ok6"]);
    let preview = staged_preview(&f.app).await;
    let ids: Vec<Value> = preview["addons"].as_array().unwrap().iter().map(|a| a["item_id"].clone()).collect();
    let (status, reviewed) = review_selection(&f.app, &preview, json!(ids)).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert_eq!(reviewed["addons_to_add"], 6);
    let peak = peak.load(Ordering::SeqCst);
    assert!((2..=2).contains(&peak), "server-wide manifest limit is two, observed {peak}");
    host.abort();
}
#[tokio::test]
async fn addon_metadata_follows_collection_order_not_selection_order() {
    let item = json!({"_id":"opaque-show","type":"series","name":"Synthetic title","removed":false,"temp":false,
        "state":{"watched":"opaque-episode-2:2:eJxjAgAAAwAD"}});
    let mut f = fixture(vec![item], login()).await;
    f.app.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let meta = |third: &str| json!({"meta":{"id":"opaque-show","type":"series","videos":[
        {"id":"opaque-episode-1","season":1,"episode":1},
        {"id":format!("opaque-episode-{third}"),"season":1,"episode":third.parse::<i64>().unwrap()}]}});
    let (good, bad) = (meta("2"), meta("3"));
    let upstream = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new()
            .route("/good/manifest.json", get(|| async { Json(json!({"id":"synthetic.good","name":"Good","types":["series"],"resources":["meta"]})) }))
            .route("/bad/manifest.json", get(|| async { Json(json!({"id":"synthetic.bad","name":"Bad","types":["series"],"resources":["meta"]})) }))
            .route("/good/meta/series/opaque-show.json", get(move || async move { Json(good) }))
            .route("/bad/meta/series/opaque-show.json", get(move || async move { Json(bad) })))
            .await.unwrap();
    });
    *f.addon_response.lock().unwrap() = json!({"addons":[
        {"transportUrl":format!("{base}/good/manifest.json"),"manifest":{"id":"synthetic.good","name":"Good","resources":["meta"]}},
        {"transportUrl":format!("{base}/bad/manifest.json"),"manifest":{"id":"synthetic.bad","name":"Bad","resources":["meta"]}}]});
    let preview = staged_preview(&f.app).await;
    let (good, bad) = (preview["addons"][0]["item_id"].clone(), preview["addons"][1]["item_id"].clone());
    let (status, reviewed) = review_selection(&f.app, &preview, json!([bad, good])).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert_eq!(reviewed["summary"]["progress_to_add"], 1, "{reviewed}");
    assert_eq!(reviewed["summary"]["needs_review"], 0, "{reviewed}");
    upstream.abort();
}
#[tokio::test]
async fn removed_entries_without_history_are_not_review_rows() {
    let mut gone = movie("opaque-removed");
    gone["removed"] = json!(true);
    gone["state"] = json!({"timeOffset":0,"timesWatched":0});
    let mut watched = movie("opaque-watched");
    watched["removed"] = json!(true);
    let f = fixture(vec![movie("tt0000001"), gone, watched], login()).await;
    let preview = staged_preview(&f.app).await;
    let (status, reviewed) = review_selection(&f.app, &preview, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    let rows = reviewed["review_items"].as_array().unwrap();
    assert_eq!(rows.iter().filter(|r| r["reason"] == "unmatched_identity").count(), 1, "{reviewed}");
    assert_eq!(reviewed["summary"]["skipped_items"], 1);
    assert_eq!(reviewed["summary"]["needs_review"], 1);
    for key in ["favorites_to_add", "progress_to_add", "progress_to_update", "existing_preserved", "already_imported"] {
        let sum: u64 = rows.iter().map(|r| r["counts"][key].as_u64().unwrap()).sum();
        assert_eq!(json!(sum), reviewed["summary"][key], "{key}");
    }
}
#[tokio::test]
async fn selected_metadata_addon_never_replaces_cinemeta_verification() {
    use axum::extract::Path;
    let id = "tt0000001";
    let items = vec![json!({"_id":id,"type":"series","name":"Synthetic title","removed":false,"temp":false,
        "state":{"watched":format!("{id}:1:2:2:eJxjAgAAAwAD")}})];
    let mut f = fixture(items, login()).await;
    f.app.addons.allow_test_loopback = true;
    let addon_meta_calls = Arc::new(AtomicUsize::new(0));
    let calls = addon_meta_calls.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upstream = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new()
            .route("/meta/series/:id", get(|Path(id): Path<String>| async move {
                let title = id.trim_end_matches(".json").to_owned();
                Json(json!({"meta":{"id":title,"type":"series","videos":[
                    {"id":format!("{title}:1:1"),"season":1,"episode":1},
                    {"id":format!("{title}:1:2"),"season":1,"episode":2}]}}))
            }))
            .route("/addon/manifest.json", get(|| async { Json(json!({"id":"synthetic.meta","name":"Other metadata","types":["series"],"idPrefixes":["tt"],"resources":["meta"]})) }))
            .route("/addon/meta/series/:id", get(move |Path(id): Path<String>| {
                calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    let title = id.trim_end_matches(".json").to_owned();
                    Json(json!({"meta":{"id":title,"type":"series","videos":[
                        {"id":format!("{title}:1:1"),"season":1,"episode":1},
                        {"id":format!("{title}:1:3"),"season":1,"episode":3}]}}))
                }
            })))
            .await.unwrap();
    });
    Arc::get_mut(&mut f.app.stremio_import).unwrap().public_metadata_endpoint = Some(base.clone());
    *f.addon_response.lock().unwrap() = json!({"addons":[{"manifest":{"id":"synthetic.meta","name":"Other metadata","resources":["meta"]},
        "transportUrl":format!("{base}/addon/manifest.json")}]});
    let preview = staged_preview(&f.app).await;
    let (status, without) = review_selection(&f.app, &preview, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{without}");
    let path = import_path(&preview, "review");
    let (status, with) = request(&f.app, "member-token-1", "POST", &path,
        json!({"selected_addons":[preview["addons"][0]["item_id"]],"expected_review_revision":1})).await;
    assert_eq!(status, StatusCode::OK, "{with}");
    assert_eq!(without["summary"]["progress_to_add"], 1, "{without}");
    assert_eq!(with["summary"]["progress_to_add"], without["summary"]["progress_to_add"], "{with}");
    assert_eq!(with["summary"]["needs_review"], without["summary"]["needs_review"]);
    assert_eq!(episode_rows(&with), episode_rows(&without));
    assert_eq!(addon_meta_calls.load(Ordering::SeqCst), 0, "verified identities are not looked up again");
    upstream.abort();
}
#[tokio::test]
async fn removing_metadata_addon_removes_only_its_rows_and_restores_same_handle() {
    use base64::Engine;
    let mut f = fixture(vec![movie("tt0000001"), movie("opaque_movie")], login()).await;
    let vault = Arc::new(crate::secret_store::Vault::from_json(&json!({"active":"fixture","keys":{"fixture":base64::engine::general_purpose::STANDARD.encode([8u8;32])}}).to_string()).unwrap());
    f.app.secret_vault = Some(vault.clone());
    f.app.addons.vault = Some(vault);
    f.app.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/manifest.json", listener.local_addr().unwrap());
    let upstream = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new()
            .route("/manifest.json", get(|| async { Json(json!({"id":"synthetic.meta","name":"Verified metadata","types":["movie"],"resources":["meta"]})) }))
            .route("/meta/movie/opaque_movie.json", get(|| async { Json(json!({"meta":{"id":"opaque_movie","type":"movie","name":"Synthetic title"}})) })))
            .await.unwrap();
    });
    *f.addon_response.lock().unwrap() = json!({"addons":[{"manifest":{"id":"synthetic.meta","name":"Verified metadata","resources":["meta"]},"transportUrl":url}]});
    let preview = staged_preview(&f.app).await;
    let addon_id = preview["addons"][0]["item_id"].clone();
    let id = preview["preview_id"].as_str().unwrap();
    let path = format!("/api/profiles/1/imports/stremio/{id}/review");
    let (status, with_addon) = review_selection(&f.app, &preview, json!([addon_id])).await;
    assert_eq!(status, StatusCode::OK, "{with_addon}");
    let rows = with_addon["review_items"].as_array().unwrap();
    assert_eq!(rows.iter().filter(|r| r["selectable"] == true).count(), 2);
    assert_eq!(with_addon["summary"]["needs_review"], 0);
    let metadata_id = rows
        .iter()
        .find(|r| r["selectable"] == true && r["item_id"] != rows[0]["item_id"])
        .unwrap()["item_id"]
        .clone();
    let (status, removed) = request(
        &f.app,
        "member-token-1",
        "POST",
        &path,
        json!({"selected_addons":[],"expected_review_revision":1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert_eq!(
        removed["review_items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["selectable"] == true)
            .count(),
        1
    );
    assert_eq!(removed["summary"]["needs_review"], 1);
    assert!(!removed["review_items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["item_id"] == metadata_id));
    let (status, restored) = request(
        &f.app,
        "member-token-1",
        "POST",
        &path,
        json!({"selected_addons":[addon_id],"expected_review_revision":2}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(
        restored["review_items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["selectable"] == true)
            .count(),
        2
    );
    assert!(restored["review_items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["item_id"] == metadata_id));
    assert_eq!(counts(&f.app), (0, 0, 0));
    upstream.abort();
}

#[tokio::test]
async fn cancelled_older_review_cannot_clear_newer_pending_generation() {
    let f = fixture(vec![movie("tt0000001")], login()).await;
    let preview = staged_preview(&f.app).await;
    let id = preview["preview_id"].as_str().unwrap().to_owned();
    {
        let mut slots = f.app.stremio_import.pending.lock().unwrap();
        let plan = slots.get_mut(&id).unwrap().preview.as_mut().unwrap();
        plan.review_generation = 2;
        plan.review_in_progress = true;
    }
    drop(ReviewReservation {
        service: f.app.stremio_import.clone(),
        id: id.clone(),
        generation: 1,
    });
    assert!(
        f.app
            .stremio_import
            .pending
            .lock()
            .unwrap()
            .get(&id)
            .unwrap()
            .preview
            .as_ref()
            .unwrap()
            .review_in_progress
    );
    drop(ReviewReservation {
        service: f.app.stremio_import.clone(),
        id: id.clone(),
        generation: 2,
    });
    assert!(
        !f.app
            .stremio_import
            .pending
            .lock()
            .unwrap()
            .get(&id)
            .unwrap()
            .preview
            .as_ref()
            .unwrap()
            .review_in_progress
    );
}

#[tokio::test]
async fn addon_only_scope_requires_a_selected_import() {
    let f = fixture(vec![movie("tt0000001")], login()).await;
    let mut body = credentials();
    body["import_library"] = json!(false);
    body["import_progress"] = json!(false);
    body["inspect_addons"] = json!(true);
    let (status, preview) = request(&f.app, "member-token-1", "POST", PATH, body).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let (status, reviewed) = review_selection(&f.app, &preview, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert!(reviewed["review_items"].as_array().unwrap().is_empty());
    assert_eq!(reviewed["addons_to_add"], 0);
    let path = format!(
        "/api/profiles/1/imports/stremio/{}/apply",
        preview["preview_id"].as_str().unwrap()
    );
    let (status, _) = request(
        &f.app,
        "member-token-1",
        "POST",
        &path,
        json!({"confirm":true,"review_revision":reviewed["review_revision"]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(counts(&f.app), (0, 0, 0));
}

#[tokio::test]
async fn named_review_exclusions_replay_and_scope() {
    let f = fixture(vec![movie("tt0000001"), movie("tt0000002")], login()).await;
    let preview = staged_preview(&f.app).await;
    assert_eq!(preview["stage"], "addons");
    assert_eq!(preview["addons"], json!([]));
    assert_eq!(counts(&f.app), (0, 0, 0));
    let id = preview["preview_id"].as_str().unwrap();
    let path = format!("/api/profiles/1/imports/stremio/{id}/apply");
    assert_eq!(
        request(
            &f.app,
            "member-token-1",
            "POST",
            &path,
            json!({"confirm":true})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        review_selection(&f.app, &preview, json!(["unknown"]))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (status, reviewed) = review_selection(&f.app, &preview, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    let rows = reviewed["review_items"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["name"], "Synthetic title");
    assert_eq!(rows[0]["counts"]["favorites_to_add"], 1);
    assert_eq!(rows[0]["counts"]["progress_to_add"], 1);
    let excluded = rows[0]["item_id"].clone();
    assert_eq!(counts(&f.app), (0, 0, 0));
    assert_eq!(
        request(
            &f.app,
            "member-token-1",
            "POST",
            &path,
            json!({"confirm":true,"review_revision":reviewed["review_revision"],"excluded_items":["unknown"]})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            &f.app,
            "member-token-2",
            "POST",
            &path,
            json!({"confirm":true,"review_revision":reviewed["review_revision"],"excluded_items":[excluded]})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            &f.app,
            "member-token-1",
            "POST",
            &path,
            json!({"confirm":true,"excluded_items":[excluded]})
        )
        .await
        .1["error_code"],
        "stremio_preview_stale"
    );
    let body = json!({"confirm":true,"review_revision":reviewed["review_revision"],"excluded_items":[excluded]});
    let (status, result) = request(&f.app, "member-token-1", "POST", &path, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["excluded_items"], 1);
    assert_eq!(result["summary"]["favorites_added"], 1);
    assert_eq!(counts(&f.app), (1, 1, 1));
    assert_eq!(
        request(&f.app, "member-token-1", "POST", &path, body)
            .await
            .1["already_completed"],
        true
    );
    assert_eq!(
        request(
            &f.app,
            "member-token-1",
            "POST",
            &path,
            json!({"confirm":true,"review_revision":reviewed["review_revision"],"excluded_items":[]})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn real_collection_shape_unsafe_and_duplicate_addons_remain_read_only() {
    let f = fixture(vec![movie("tt0000001")], login()).await;
    *f.addon_response.lock().unwrap() = json!({"addons":[
        {"transportUrl":"http://127.0.0.1/secret/manifest.json","manifest":{"id":"one","name":"Private","resources":["meta"]}},
        {"transportUrl":"https://user:pass@example.com/manifest.json","manifest":{"id":"two","name":"Credentials","resources":["stream"]}}]});
    let preview = staged_preview(&f.app).await;
    assert_eq!(preview["addons"][0]["status"], "unavailable");
    assert_eq!(preview["addons"][1]["status"], "unavailable");
    assert!(!preview.to_string().contains("secret") && !preview.to_string().contains("user:pass"));
    assert_eq!(
        review_selection(&f.app, &preview, json!([preview["addons"][0]["item_id"]]))
            .await
            .0,
        StatusCode::FAILED_DEPENDENCY
    );
    assert_eq!(counts(&f.app), (0, 0, 0));
}
#[tokio::test]
async fn selected_addon_applies_encrypted_only_after_confirmation_and_addon_only() {
    use base64::Engine;
    let mut f = fixture(vec![movie("tt0000001")], login()).await;
    let vault = Arc::new(crate::secret_store::Vault::from_json(&json!({"active":"fixture","keys":{"fixture":base64::engine::general_purpose::STANDARD.encode([7u8;32])}}).to_string()).unwrap());
    f.app.secret_vault = Some(vault.clone());
    f.app.addons.vault = Some(vault);
    f.app.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/secret-token/manifest.json",
        listener.local_addr().unwrap()
    );
    let upstream = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new().route("/secret-token/manifest.json",get(||async {
        Json(json!({"id":"synthetic.meta","name":"Verified addon","types":["movie","series"],"resources":["meta"]}))
    }))).await.unwrap();
    });
    *f.addon_response.lock().unwrap() = json!({"addons":[{"manifest":{"id":"synthetic.meta","name":"Verified addon","resources":["meta"]},"transportUrl":url}]});
    let revision_before = f.app.addons.clone().for_account(1).revision().unwrap();
    let preview = staged_preview(&f.app).await;
    assert_eq!(preview["addons"][0]["status"], "add", "{preview}");
    assert!(!preview.to_string().contains("secret-token"));
    let (status, review) =
        review_selection(&f.app, &preview, json!([preview["addons"][0]["item_id"]])).await;
    assert_eq!(status, StatusCode::OK, "{review}");
    assert_eq!(review["addons_to_add"], 1);
    assert!(!review.to_string().contains("secret-token"));
    assert_eq!(counts(&f.app), (0, 0, 0));
    assert_eq!(
        f.app.addons.clone().for_account(1).revision().unwrap(),
        revision_before
    );
    let rows = review["review_items"].as_array().unwrap();
    let path = format!(
        "/api/profiles/1/imports/stremio/{}/apply",
        preview["preview_id"].as_str().unwrap()
    );
    let (status, result) = request(
        &f.app,
        "member-token-1",
        "POST",
        &path,
        json!({"confirm":true,"review_revision":review["review_revision"],"excluded_items":[rows[0]["item_id"]]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["addons_added"], 1);
    assert_ne!(
        f.app.addons.clone().for_account(1).revision().unwrap(),
        revision_before
    );
    assert_eq!(counts(&f.app), (0, 0, 0));
    let db = f.app.db.lock().unwrap();
    let secret: String = db
        .query_row(
            "SELECT secret FROM addon_credentials_v2 WHERE account_id=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!secret.contains("secret-token"));
    assert!(db
        .query_row(
            "SELECT manifest_url FROM addons WHERE account_id=1",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap()
        .starts_with("sealed:addon:"));
    upstream.abort();
}

#[test]
fn metadata_matches_only_original_identity_and_exact_episode_without_guessing_dates() {
    let mut item = movie("opaque:series");
    item["type"] = json!("series");
    item["state"]["video_id"] = json!("opaque:episode:4");
    let mut evidence = HashMap::new();
    evidence.insert(("series".to_owned(),"opaque:series".to_owned()),
        json!({"id":"opaque:series","type":"series","videos":[{"id":"opaque:episode:4","season":2,"episode":4}]}));
    let (mapped, _) = mapper::map_verified(&[item.clone()], true, true, util::now(), &evidence);
    assert_eq!(mapped.len(), 2);
    assert_eq!(mapped[0].id, "opaque:series");
    assert_eq!(mapped[1].id, "opaque:episode:4");
    assert_eq!(
        mapped[1].progress.as_ref().unwrap().context,
        json!({"series_id":"opaque:series","season":2,"episode":4})
    );
    evidence
        .get_mut(&("series".into(), "opaque:series".into()))
        .unwrap()["videos"] = json!([]);
    let (mapped, summary) =
        mapper::map_verified(&[item.clone()], true, true, util::now(), &evidence);
    assert_eq!(mapped.len(), 1);
    assert!(mapped[0].progress.is_none());
    assert_eq!(summary.needs_review, 1);
    item["state"]["lastWatched"] = Value::Null;
    let (mapped, summary) = mapper::map_verified(&[item], true, true, util::now(), &evidence);
    assert_eq!(mapped.len(), 1);
    assert!(mapped[0].progress.is_none());
    assert_eq!(summary.needs_review, 1);
}

#[tokio::test]
async fn series_watch_flags_without_metadata_are_review_only() {
    let mut item = movie("tt0000001");
    item["type"] = json!("series");
    item["state"]["watched"] = json!("synthetic-bitfield");
    item["state"]["timeOffset"] = json!(0);
    item["state"]["timesWatched"] = json!(0);
    let f = fixture(vec![item], login()).await;
    let preview = staged_preview(&f.app).await;
    let (_, review) = review_selection(&f.app, &preview, json!([])).await;
    let row = review["review_items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["reason"] == "episode_metadata_missing")
        .unwrap();
    assert_eq!(row["selectable"], false);
    assert_eq!(row["status"], "needs_review");
    assert_eq!(counts(&f.app), (0, 0, 0));
}

#[test]
fn mapper_seconds_rewatch_exact_episode_and_movie_completion() {
    let mut series = movie("tt1234567");
    series["type"] = json!("series");
    series["state"]["video_id"] = json!("tt1234567:2:3");
    series["state"]["watched"] = json!("bulk-bitfield-deferred");
    let mut complete = movie("tt7654321");
    complete["state"]["timeOffset"] = json!(0);
    complete["state"]["duration"] = json!(0);
    let (candidates, summary) = mapper::map(
        &[movie("tt0000001"), series, complete],
        true,
        true,
        util::now(),
    );
    assert_eq!(candidates.len(), 4);
    let resume = candidates[0].progress.as_ref().unwrap();
    assert_eq!(resume.position, 12.345);
    assert_eq!(resume.duration, 100.0);
    assert_eq!(resume.timestamp, TIME);
    assert!(resume.context.get("watched_override").is_none());
    assert_eq!(candidates[1].id, "tt1234567");
    assert!(candidates[1].favorite);
    assert_eq!(candidates[2].id, "tt1234567:2:3");
    assert_eq!(candidates[2].title, "tt1234567");
    assert_eq!(
        candidates[2].progress.as_ref().unwrap().context,
        json!({"series_id":"tt1234567","imdb_id":"tt1234567","season":2,"episode":3})
    );
    let watched = candidates[3].progress.as_ref().unwrap();
    assert_eq!(watched.duration, 0.0);
    assert_eq!(watched.position, 0.0);
    assert_eq!(watched.context["watched_override"], true);
    assert_eq!(watched.context["stremio_import_watched"], true);
    assert_eq!(summary.needs_review, 1);
}
#[test]
fn mapper_rejects_missing_future_invalid_dates_offsets_and_episode_ids() {
    for date in [
        Value::Null,
        json!("invalid"),
        json!("2099-01-01T00:00:00Z"),
        json!("1960-01-01T00:00:00Z"),
        json!(TIME),
    ] {
        let mut item = movie("tt0000001");
        item["state"]["lastWatched"] = date;
        let (c, s) = mapper::map(&[item], true, true, util::now());
        let completion = c[0]
            .progress
            .as_ref()
            .expect("watched fact survives missing date");
        assert_eq!(
            (
                completion.position,
                completion.duration,
                completion.timestamp
            ),
            (0.0, 0.0, 0)
        );
        assert_eq!(completion.context["stremio_completion_only"], true);
        assert_eq!(s.needs_review, 1);
    }
    for offset in [json!(-1), json!(100001), json!(1.5), json!("1000")] {
        let mut item = movie("tt0000001");
        item["state"]["timeOffset"] = offset;
        let (c, _) = mapper::map(&[item], true, true, util::now());
        let completion = c[0]
            .progress
            .as_ref()
            .expect("watched fact survives invalid offset");
        assert_eq!(
            (
                completion.position,
                completion.duration,
                completion.timestamp
            ),
            (0.0, 0.0, 0)
        );
        assert_eq!(completion.context["stremio_completion_only"], true);
    }
    for video in [
        "tt9999999:1:1",
        "tt0000001",
        "tt0000001:1:no",
        "tt0000001:100001:1",
        "opaque:episode",
    ] {
        let mut item = movie("tt0000001");
        item["type"] = json!("series");
        item["state"]["video_id"] = json!(video);
        let (c, s) = mapper::map(&[item], true, true, util::now());
        assert!(c[0].progress.is_none());
        assert_eq!(s.needs_review, 1);
    }
}
#[test]
fn mapper_cleared_removed_temp_unsupported_duplicates_and_options() {
    let mut cleared = movie("tt0000001");
    cleared["removed"] = json!(true);
    cleared["state"]["timeOffset"] = json!(0);
    cleared["state"]["timesWatched"] = json!(0);
    let mut retained = movie("tt0000002");
    retained["removed"] = json!(true);
    let mut temp = movie("tt0000003");
    temp["temp"] = json!(true);
    let unsupported = movie("kitsu:42");
    let (c, s) = mapper::map(
        &[
            cleared,
            retained,
            temp,
            unsupported,
            movie("tt0000004"),
            movie("tt0000004"),
        ],
        true,
        true,
        util::now(),
    );
    assert_eq!(c.len(), 2);
    assert!(!c[0].favorite);
    assert!(!c[1].favorite);
    assert_eq!(s.needs_review, 3);
    assert_eq!(s.skipped_items, 1);
    let (c, _) = mapper::map(&[movie("tt0000001")], false, true, util::now());
    assert!(!c[0].favorite);
    let (c, _) = mapper::map(&[movie("tt0000001")], true, false, util::now());
    assert!(c[0].progress.is_none());
}

#[tokio::test]
async fn preview_is_read_only_confirmation_backup_apply_replay_and_removed_favorite() {
    let f = fixture(vec![movie("tt0000001")], login()).await;
    let revision_before = f.app.addons.clone().for_account(1).revision().unwrap();
    let p = get_preview(&f.app).await;
    assert_eq!(counts(&f.app), (0, 0, 0));
    assert_eq!(p["summary"]["favorites_to_add"], 1);
    assert_eq!(p["summary"]["progress_to_add"], 1);
    assert!(p["preview_id"].as_str().unwrap().len() >= 64);
    assert!(!f._directory.path().join("backups").exists());
    let path = format!(
        "/api/profiles/1/imports/stremio/{}/apply",
        p["preview_id"].as_str().unwrap()
    );
    for body in [
        json!({"confirm":false}),
        json!({}),
        json!({"confirm":true,"email":"private"}),
    ] {
        assert_eq!(
            request(&f.app, "member-token-1", "POST", &path, body)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(counts(&f.app), (0, 0, 0));
    }
    let (status, result) = apply_preview(&f.app, &p).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(
        f.app.addons.clone().for_account(1).revision().unwrap(),
        revision_before
    );
    assert_eq!(result["summary"]["favorites_added"], 1);
    assert_eq!(result["summary"]["progress_added"], 1);
    assert_eq!(counts(&f.app), (1, 1, 1));
    let backup_path = std::fs::read_dir(f._directory.path().join("backups"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let backup = Connection::open(&backup_path).unwrap();
    assert_eq!(
        backup
            .query_row("SELECT COUNT(*) FROM favorites", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        backup
            .query_row("SELECT COUNT(*) FROM stremio_import_receipts", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(backup);
    assert_eq!(apply_preview(&f.app, &p).await.1["already_completed"], true);
    assert_eq!(
        std::fs::read_dir(f._directory.path().join("backups"))
            .unwrap()
            .count(),
        1
    );
    f.app
        .db
        .lock()
        .unwrap()
        .execute("DELETE FROM favorites WHERE profile_id=1", [])
        .unwrap();
    let p2 = get_preview(&f.app).await;
    assert_eq!(p2["summary"]["favorites_to_add"], 0);
    assert_eq!(p2["summary"]["already_imported"], 2);
    assert_eq!(apply_preview(&f.app, &p2).await.0, StatusCode::OK);
    assert_eq!(counts(&f.app), (0, 1, 1));
}
#[tokio::test]
async fn merge_preserves_newer_equal_manual_source_context_and_queue_hiding() {
    let items = (1..=5).map(|n| movie(&format!("tt000000{n}"))).collect();
    let f = fixture(items, login()).await;
    {
        let db = f.app.db.lock().unwrap();
        for n in 1..=4 {
            let time = if n == 1 {
                TIME + 1
            } else if n == 2 {
                TIME
            } else {
                TIME - 1
            };
            let context = if n == 3 {
                json!({"progress_corrected":true,"source_name":"local","watched_override":false})
            } else {
                json!({"source_name":"local","source_fingerprint":"original","audio_language":"en"})
            };
            db.execute("INSERT INTO progress(profile_id,type,id,name,poster,position,duration,updated_at,context,title_id) VALUES(1,'movie',?1,'Local name','local-poster',7,77,?2,?3,?1)",params![format!("tt000000{n}"),time,context.to_string()]).unwrap();
        }
        db.execute("INSERT INTO queue_hidden VALUES(1,'movie','tt0000004')", [])
            .unwrap();
    }
    let p = get_preview(&f.app).await;
    assert_eq!(p["summary"]["existing_preserved"], 1);
    assert_eq!(p["summary"]["progress_to_update"], 3);
    let (status, r) = apply_preview(&f.app, &p).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["summary"]["progress_updated"], 3);
    assert_eq!(r["summary"]["progress_added"], 1);
    let db = f.app.db.lock().unwrap();
    for n in 1..=3 {
        assert_eq!(
            db.query_row(
                "SELECT position FROM progress WHERE id=?1",
                [format!("tt000000{n}")],
                |r| r.get::<_, f64>(0)
            )
            .unwrap(),
            7.0
        );
    }
    let row: (String, String, String, f64, i64) = db
        .query_row(
            "SELECT name,poster,context,position,updated_at FROM progress WHERE id='tt0000004'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(row.0, "Local name");
    assert_eq!(row.1, "local-poster");
    assert_eq!(
        serde_json::from_str::<Value>(&row.2).unwrap()["source_fingerprint"],
        "original"
    );
    assert_eq!(row.3, 7.0);
    assert_eq!(
        serde_json::from_str::<Value>(&row.2).unwrap()["stremio_import_watched"],
        true
    );
    assert_eq!(row.4, TIME - 1);
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM queue_hidden", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}
#[tokio::test]
async fn stale_snapshot_cancel_expiry_and_session_binding() {
    let f = fixture(vec![movie("tt0000001")], login()).await;
    let p = get_preview(&f.app).await;
    f.app
        .db
        .lock()
        .unwrap()
        .execute("INSERT INTO queue_hidden VALUES(1,'movie','tt0000001')", [])
        .unwrap();
    let (s, r) = apply_preview(&f.app, &p).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(r["error_code"], "stremio_preview_stale");
    assert_eq!(counts(&f.app), (0, 0, 0));
    let id = p["preview_id"].as_str().unwrap();
    let path = format!("/api/profiles/1/imports/stremio/{id}");
    assert_eq!(
        request(&f.app, "member-token-1", "DELETE", &path, json!({}))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        apply_preview(&f.app, &p).await.1["error_code"],
        "stremio_preview_not_found"
    );
    let p = get_preview(&f.app).await;
    f.app
        .stremio_import
        .pending
        .lock()
        .unwrap()
        .get_mut(p["preview_id"].as_str().unwrap())
        .unwrap()
        .expires = util::now() - 1;
    assert_eq!(
        apply_preview(&f.app, &p).await.1["error_code"],
        "stremio_preview_expired"
    );
    let p = get_preview(&f.app).await;
    {
        let db = f.app.db.lock().unwrap();
        db.execute("INSERT INTO auth_sessions(id,account_id,profile_id,access_hash,refresh_hash,csrf_hash,kind,device_name,access_expires,refresh_expires,created_at) VALUES('s-other',1,1,?1,'refresh-other','unused','browser','test',?2,?2,0)",params![auth::hash("other-token"),util::now()+3600]).unwrap();
    }
    let path = format!(
        "/api/profiles/1/imports/stremio/{}/apply",
        p["preview_id"].as_str().unwrap()
    );
    assert_eq!(
        request(
            &f.app,
            "other-token",
            "POST",
            &path,
            json!({"confirm":true})
        )
        .await
        .1["error_code"],
        "stremio_preview_not_found"
    );
    assert_eq!(counts(&f.app), (0, 0, 0));
}
#[tokio::test]
async fn authorization_unauthorized_foreign_replaced_device_restricted_and_parent() {
    let f = fixture(vec![movie("tt0000001")], login()).await;
    assert_eq!(
        request(&f.app, "invalid-token", "POST", PATH, credentials())
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert!(
        request(&f.app, "member-token-2", "POST", PATH, credentials())
            .await
            .0
            .is_client_error()
    );
    assert_eq!(
        request(
            &f.app,
            "member-token-1",
            "POST",
            "/api/profiles/2/imports/stremio/preview",
            credentials()
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    let p = get_preview(&f.app).await;
    f.app
        .db
        .lock()
        .unwrap()
        .execute("UPDATE auth_sessions SET profile_id=NULL WHERE id='s1'", [])
        .unwrap();
    assert_eq!(apply_preview(&f.app, &p).await.0, StatusCode::FORBIDDEN);
    f.app
        .db
        .lock()
        .unwrap()
        .execute(
            "UPDATE auth_sessions SET profile_id=1,kind='device' WHERE id='s1'",
            [],
        )
        .unwrap();
    let (status, device) = request(&f.app, "member-token-1", "POST", PATH, credentials()).await;
    assert_eq!(status, StatusCode::OK, "{device}");
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    {
        let db = f.app.db.lock().unwrap();
        db.execute("UPDATE auth_sessions SET kind='browser' WHERE id='s1'", [])
            .unwrap();
        db.execute(
            "INSERT INTO kids_profiles(profile_id,enabled) VALUES(1,1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO parent_grants VALUES('s1',?1)",
            [util::now() + 3600],
        )
        .unwrap();
    }
    assert_eq!(
        request(&f.app, "member-token-1", "POST", PATH, credentials())
            .await
            .1["error_code"],
        "stremio_restricted_profile"
    );
    assert_eq!(
        apply_preview(&f.app, &p).await.1["error_code"],
        "stremio_restricted_profile"
    );
    assert_eq!(counts(&f.app), (0, 0, 0));
}
const DEVICE: &str = "device-token-1";
fn pair_device(app: &App, profile: Option<i64>) {
    app.db.lock().unwrap().execute(
        "INSERT INTO auth_sessions(id,account_id,profile_id,access_hash,refresh_hash,csrf_hash,kind,device_name,access_expires,refresh_expires,created_at) VALUES('d1',1,?1,?2,'refresh-device','unused','device','Fixture phone',?3,?3,0)",
        params![profile, auth::hash(DEVICE), util::now() + 3600],
    ).unwrap();
}
fn import_path(preview: &Value, action: &str) -> String {
    let draft = format!(
        "/api/profiles/1/imports/stremio/{}",
        preview["preview_id"].as_str().unwrap()
    );
    if action.is_empty() {
        draft
    } else {
        format!("{draft}/{action}")
    }
}
fn account_side_effects(app: &App) -> (i64, i64, i64) {
    let db = app.db.lock().unwrap();
    let count = |sql: &str| db.query_row(sql, [], |r| r.get(0)).unwrap();
    (
        count("SELECT COUNT(*) FROM addons"),
        count("SELECT COUNT(*) FROM addon_credentials_v2"),
        count("SELECT COUNT(*) FROM simkl_tracking_receipts"),
    )
}
async fn device_staged_preview(app: &App) -> Value {
    let mut body = credentials();
    body["inspect_addons"] = json!(true);
    let (status, preview) = request(app, DEVICE, "POST", PATH, body).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["stage"], "addons", "{preview}");
    preview
}

#[tokio::test]
async fn device_session_previews_reviews_and_applies_into_its_own_profile() {
    let f = fixture(vec![movie("tt0000001"), movie("tt0000002")], login()).await;
    pair_device(&f.app, Some(1));
    *f.addon_response.lock().unwrap() = json!({"addons":[{"transportUrl":"https://addon.example.invalid/manifest.json",
        "manifest":{"id":"listed","name":"Listed addon","resources":["meta"]}}]});
    let revision_before = f.app.addons.clone().for_account(1).revision().unwrap();
    let side_effects = account_side_effects(&f.app);
    let preview = device_staged_preview(&f.app).await;
    assert_eq!(preview["addons"].as_array().unwrap().len(), 1, "{preview}");
    assert_eq!(preview["summary"]["favorites_to_add"], 2);
    assert_eq!(counts(&f.app), (0, 0, 0));
    assert_eq!(
        request(
            &f.app,
            "member-token-1",
            "POST",
            &import_path(&preview, "review"),
            json!({"selected_addons":[]})
        )
        .await
        .1["error_code"],
        "stremio_preview_not_found"
    );
    let (status, reviewed) = request(
        &f.app,
        DEVICE,
        "POST",
        &import_path(&preview, "review"),
        json!({"selected_addons":[]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert_eq!(reviewed["stage"], "review");
    assert_eq!(reviewed["addons_to_add"], 0);
    assert_eq!(
        apply_preview(&f.app, &preview).await.1["error_code"],
        "stremio_preview_not_found"
    );
    let (status, applied) = request(
        &f.app,
        DEVICE,
        "POST",
        &import_path(&preview, "apply"),
        json!({"confirm":true,"review_revision":reviewed["review_revision"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["summary"]["favorites_added"], 2);
    assert_eq!(applied["summary"]["progress_added"], 2);
    assert_eq!(applied["addons_added"], 0);
    assert_eq!(counts(&f.app), (2, 2, 2));
    assert_eq!(account_side_effects(&f.app), side_effects);
    assert_eq!(
        f.app.addons.clone().for_account(1).revision().unwrap(),
        revision_before
    );
    let own = request(&f.app, DEVICE, "POST", PATH, credentials()).await.1;
    let (status, cancelled) = request(
        &f.app,
        DEVICE,
        "DELETE",
        &import_path(&own, ""),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["cancelled"], true);
    let browser = get_preview(&f.app).await;
    assert_eq!(
        request(
            &f.app,
            DEVICE,
            "DELETE",
            &import_path(&browser, ""),
            Value::Null
        )
        .await
        .1["error_code"],
        "stremio_preview_not_found"
    );
    assert_eq!(apply_preview(&f.app, &browser).await.0, StatusCode::OK);
}

#[tokio::test]
async fn device_session_reviews_and_registers_selected_addons_into_its_own_profile() {
    use base64::Engine;
    let mut f = fixture(vec![movie("tt0000001")], login()).await;
    let vault = Arc::new(crate::secret_store::Vault::from_json(&json!({"active":"fixture","keys":{"fixture":base64::engine::general_purpose::STANDARD.encode([7u8;32])}}).to_string()).unwrap());
    f.app.secret_vault = Some(vault.clone());
    f.app.addons.vault = Some(vault);
    f.app.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/secret-token/manifest.json",
        listener.local_addr().unwrap()
    );
    let manifest_calls = Arc::new(AtomicUsize::new(0));
    let served = manifest_calls.clone();
    let upstream = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new().route("/secret-token/manifest.json", get(move || {
            served.fetch_add(1, Ordering::SeqCst);
            async { Json(json!({"id":"synthetic.meta","name":"Verified addon","types":["movie","series"],"resources":["meta"]})) }
        }))).await.unwrap();
    });
    *f.addon_response.lock().unwrap() = json!({"addons":[{"manifest":{"id":"synthetic.meta","name":"Verified addon","resources":["meta"]},"transportUrl":url}]});
    pair_device(&f.app, Some(1));
    let revision_before = f.app.addons.clone().for_account(1).revision().unwrap();
    let (addons, credentials, receipts) = account_side_effects(&f.app);
    let preview = device_staged_preview(&f.app).await;
    assert_eq!(preview["addons"][0]["status"], "add", "{preview}");
    assert!(!preview.to_string().contains("secret-token"));
    let (status, reviewed) = request(
        &f.app,
        DEVICE,
        "POST",
        &import_path(&preview, "review"),
        json!({"selected_addons":[preview["addons"][0]["item_id"]]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert_eq!(reviewed["addons_to_add"], 1);
    assert!(!reviewed.to_string().contains("secret-token"));
    assert!(manifest_calls.load(Ordering::SeqCst) >= 1);
    assert_eq!(counts(&f.app), (0, 0, 0));
    assert_eq!(account_side_effects(&f.app), (addons, credentials, receipts));
    assert_eq!(
        f.app.addons.clone().for_account(1).revision().unwrap(),
        revision_before
    );
    let apply = json!({"confirm":true,"review_revision":reviewed["review_revision"]});
    assert_eq!(
        request(
            &f.app,
            "member-token-1",
            "POST",
            &import_path(&preview, "apply"),
            apply.clone()
        )
        .await
        .1["error_code"],
        "stremio_preview_not_found"
    );
    assert_eq!(account_side_effects(&f.app), (addons, credentials, receipts));
    let (status, applied) = request(
        &f.app,
        DEVICE,
        "POST",
        &import_path(&preview, "apply"),
        apply,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["profile_id"], 1);
    assert_eq!(applied["addons_added"], 1);
    assert_eq!(applied["addons_existing"], 0);
    assert_eq!(counts(&f.app), (1, 1, 1));
    assert_eq!(
        account_side_effects(&f.app),
        (addons + 1, credentials + 1, receipts)
    );
    assert_ne!(
        f.app.addons.clone().for_account(1).revision().unwrap(),
        revision_before
    );
    {
        let db = f.app.db.lock().unwrap();
        let profiles = |table: &str| -> Vec<i64> {
            db.prepare(&format!("SELECT DISTINCT profile_id FROM {table}"))
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        assert_eq!(profiles("favorites"), vec![1]);
        assert_eq!(profiles("progress"), vec![1]);
        let secret: String = db
            .query_row(
                "SELECT secret FROM addon_credentials_v2 WHERE account_id=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!secret.contains("secret-token"));
        assert!(db
            .query_row(
                "SELECT manifest_url FROM addons WHERE account_id=1",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap()
            .starts_with("sealed:addon:"));
    }
    let (status, listed) = request(&f.app, DEVICE, "GET", "/api/addons", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["items"].as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(listed["items"][0]["name"], "Verified addon");
    assert!(!listed.to_string().contains("secret-token"));
    upstream.abort();
}

#[tokio::test]
async fn device_session_without_profile_foreign_or_restricted_is_refused() {
    let f = fixture(vec![movie("tt0000001")], login()).await;
    pair_device(&f.app, None);
    let (status, refused) = request(&f.app, DEVICE, "POST", PATH, credentials()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_ne!(refused["error_code"], "account_session_required");
    f.app
        .db
        .lock()
        .unwrap()
        .execute("UPDATE auth_sessions SET profile_id=1 WHERE id='d1'", [])
        .unwrap();
    assert_eq!(
        request(
            &f.app,
            DEVICE,
            "POST",
            "/api/profiles/2/imports/stremio/preview",
            credentials()
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    let draft = request(&f.app, DEVICE, "POST", PATH, credentials()).await.1;
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    f.app
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO kids_profiles(profile_id,enabled) VALUES(1,1)",
            [],
        )
        .unwrap();
    let (status, refused) = request(&f.app, DEVICE, "POST", PATH, credentials()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    f.app
        .db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO parent_grants VALUES('d1',?1)",
            [util::now() + 3600],
        )
        .unwrap();
    assert_eq!(
        request(&f.app, DEVICE, "POST", PATH, credentials()).await.1["error_code"],
        "stremio_restricted_profile"
    );
    for (method, action, body) in [
        ("POST", "review", json!({"selected_addons":[]})),
        ("POST", "review", json!({"selected_addons":["unknown"]})),
        ("POST", "apply", json!({"confirm":true})),
        ("DELETE", "", Value::Null),
    ] {
        assert_eq!(
            request(&f.app, DEVICE, method, &import_path(&draft, action), body)
                .await
                .1["error_code"],
            "stremio_restricted_profile"
        );
    }
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    assert_eq!(counts(&f.app), (0, 0, 0));
}

#[tokio::test]
async fn imported_history_is_visible_in_v3_continue_and_history_and_dedupes_app_records() {
    let mut f = fixture(vec![movie("tt0000001")], login()).await;
    f.app.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let addon = crate::test_support::spawn(async move {
        let meta = get(|Path((kind, id)): Path<(String, String)>| async move {
            let id = id.trim_end_matches(".json").to_owned();
            Json(json!({"meta":{"id":id,"type":kind,"name":"Addon title"}}))
        });
        axum::serve(listener, Router::new().route("/a/meta/:kind/:id", meta))
            .await
            .unwrap();
    });
    let manifest = json!({"id":"fixture.meta","name":"Fixture","resources":["meta"],"types":["movie","series"]});
    f.app.db.lock().unwrap().execute(
        "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(101,'Fixture',?1,?2,1)",
        params![format!("http://{address}/a/manifest.json"), manifest.to_string()],
    ).unwrap();
    crate::test_support::encrypt_fixture_sources(&f.app);
    pair_device(&f.app, Some(1));
    let call = |path: String| {
        let app = f.app.clone();
        async move {
            let (status, value) = request(&app, DEVICE, "GET", &path, Value::Null).await;
            assert_eq!(status, StatusCode::OK, "{path}: {value}");
            value
        }
    };
    let preview = request(&f.app, DEVICE, "POST", PATH, credentials()).await.1;
    let (status, applied) = request(
        &f.app,
        DEVICE,
        "POST",
        &import_path(&preview, "apply"),
        json!({"confirm":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(counts(&f.app), (1, 1, 1));
    let imported_at = TIME as u64 * 1000;

    let queue = call("/api/profiles/1/continue".into()).await;
    let entries = queue["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{queue}");
    assert_eq!(entries[0]["card"]["identity"]["id"], "tt0000001");
    assert_eq!(entries[0]["record"]["updated_at_millis"], imported_at);
    let history = call("/api/profiles/1/history".into()).await;
    assert_eq!(history.as_array().unwrap().len(), 1, "{history}");
    assert_eq!(history[0]["card"]["identity"]["id"], "tt0000001");
    assert_eq!(history[0]["updated_at_millis"], imported_at);

    let card = call("/api/meta/movie/tt0000001?provider_id=stremio&addon_id=101".into()).await
        ["item"]
        .clone();
    assert!(card["metadata_origin"].is_object(), "{card}");
    let record = json!({"record":{"identity":card["identity"],"metadata_origin":card["metadata_origin"],
        "parent_identity":card["parent_identity"],"provider_id":card["provider_id"],"title":"Addon title",
        "poster":null,"landscape":null,"position_millis":30000,"duration_millis":100000,
        "updated_at_millis":0,"completed_at_millis":null}});
    let (status, saved) = request(&f.app, DEVICE, "PUT", "/api/profiles/1/progress", record).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let scope: String = f.app.db.lock().unwrap().query_row(
        "SELECT identity_scope FROM engine_scoped_records WHERE profile_id=1 AND record_kind='playback' AND kind='movie' AND identity_id='tt0000001'",
        [], |r| r.get(0)).unwrap();
    assert_eq!(scope, "shared");
    assert_eq!(counts(&f.app), (1, 1, 1), "the imported row is kept");

    let queue = call("/api/profiles/1/continue".into()).await;
    let entries = queue["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{queue}");
    assert_eq!(entries[0]["card"]["identity"]["id"], "tt0000001");
    assert_eq!(entries[0]["card"]["progress"], 0.3);
    let history = call("/api/profiles/1/history".into()).await;
    assert_eq!(history.as_array().unwrap().len(), 1, "{history}");
    assert_eq!(history[0]["card"]["progress"], 0.3);
    assert!(history[0]["updated_at_millis"].as_u64().unwrap() > imported_at);

    f.app.db.lock().unwrap().execute(
        "UPDATE engine_scoped_records SET updated_at_millis=1000,value=json_set(value,'$.updated_at_millis',1000) WHERE profile_id=1 AND record_kind='playback'",
        [],
    ).unwrap();
    let history = call("/api/profiles/1/history".into()).await;
    assert_eq!(history.as_array().unwrap().len(), 1, "{history}");
    assert_eq!(history[0]["updated_at_millis"], imported_at);
    addon.abort();
}
#[tokio::test]
async fn credentials_and_parser_errors_do_not_echo_secrets_and_failed_reservations_are_disposed() {
    let f=fixture(vec![],json!({"error":{"message":"synthetic-private-password synthetic@example.invalid https://private.invalid"}})).await;
    for _ in 0..3 {
        let (s, r) = request(&f.app, "member-token-1", "POST", PATH, credentials()).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(r["error_code"], "stremio_credentials_invalid");
        assert!(!r.to_string().contains("synthetic"));
        assert!(!r.to_string().contains("https://"));
        assert!(f.app.stremio_import.pending.lock().unwrap().is_empty());
    }
    let mut body = credentials();
    body["import_library"] = json!("synthetic-private-password");
    let (_, r) = request(&f.app, "member-token-1", "POST", PATH, body).await;
    assert_eq!(r["error_code"], "stremio_invalid_request");
    assert!(!r.to_string().contains("synthetic"));
    assert_eq!(counts(&f.app), (0, 0, 0));
}
#[tokio::test]
async fn backup_and_transaction_failures_abort_every_write_and_receipt() {
    let mut f = fixture(vec![movie("tt0000001")], login()).await;
    let p = get_preview(&f.app).await;
    let bad = f._directory.path().join("not-a-directory");
    std::fs::write(&bad, b"fixture").unwrap();
    Arc::get_mut(&mut f.app.stremio_import)
        .unwrap()
        .backup_directory = Some(bad);
    let (s, r) = apply_preview(&f.app, &p).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r["error_code"], "stremio_backup_failed");
    assert_eq!(counts(&f.app), (0, 0, 0));
    Arc::get_mut(&mut f.app.stremio_import)
        .unwrap()
        .backup_directory = Some(f._directory.path().join("backups"));
    f.app.db.lock().unwrap().execute_batch("CREATE TRIGGER fail_import_receipt BEFORE INSERT ON stremio_import_receipts BEGIN SELECT RAISE(ABORT,'synthetic private source'); END;").unwrap();
    let (s, r) = apply_preview(&f.app, &p).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r["error_code"], STORAGE);
    assert!(!r.to_string().contains("synthetic"));
    assert_eq!(counts(&f.app), (0, 0, 0));
    f.app
        .db
        .lock()
        .unwrap()
        .execute_batch("DROP TRIGGER fail_import_receipt")
        .unwrap();
    assert_eq!(apply_preview(&f.app, &p).await.0, StatusCode::OK);
}
#[tokio::test]
async fn preview_capacity_is_bounded_and_cancel_reclaims_slot() {
    let f = fixture(vec![], login()).await;
    let p = get_preview(&f.app).await;
    get_preview(&f.app).await;
    assert_eq!(
        request(&f.app, "member-token-1", "POST", PATH, credentials())
            .await
            .1["error_code"],
        "stremio_import_busy"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    let path = format!(
        "/api/profiles/1/imports/stremio/{}",
        p["preview_id"].as_str().unwrap()
    );
    assert_eq!(
        request(&f.app, "member-token-1", "DELETE", &path, json!({}))
            .await
            .0,
        StatusCode::OK
    );
    get_preview(&f.app).await;
}
#[tokio::test]
async fn network_reauthorization_rejects_profile_replacement_before_publishing_preview() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.clone();
    let action: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        db.lock()
            .unwrap()
            .execute("UPDATE auth_sessions SET profile_id=NULL WHERE id='s1'", [])
            .unwrap();
    });
    let mut f = fixture_with(vec![movie("tt0000001")], login(), Some(action)).await;
    f.app.db = app.db;
    let (s, _) = request(&f.app, "member-token-1", "POST", PATH, credentials()).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!(counts(&f.app), (0, 0, 0));
    assert!(f.app.stremio_import.pending.lock().unwrap().is_empty());
}
#[tokio::test]
async fn source_redirect_oversize_invalid_and_item_limits_fail_closed() {
    for mode in ["redirect", "oversize", "invalid", "items"] {
        let mut app = crate::auth_integration_tests::fixture();
        let directory = artifact_directory();
        let source = Router::new()
            .route(
                "/login",
                post(move || async move {
                    match mode {
                        "redirect" => HttpResponse::builder()
                            .status(302)
                            .header("location", "http://127.0.0.1:1/never")
                            .body(Body::empty())
                            .unwrap(),
                        "oversize" => HttpResponse::builder()
                            .header("content-length", "8000001")
                            .body(Body::from(vec![b'x'; 8_000_001]))
                            .unwrap(),
                        "invalid" => HttpResponse::builder()
                            .body(Body::from("not-json synthetic-private-password"))
                            .unwrap(),
                        _ => HttpResponse::builder()
                            .header("content-type", "application/json")
                            .body(Body::from(login().to_string()))
                            .unwrap(),
                    }
                }),
            )
            .route(
                "/datastoreGet",
                post(|| async { Json(json!({"result":vec![Value::Null;MAX_ITEMS+1]})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        Arc::get_mut(&mut app.stremio_import).unwrap().endpoint =
            Some(format!("http://{}", listener.local_addr().unwrap()));
        let task = crate::test_support::spawn(async move {
            axum::serve(listener, source).await.unwrap();
        });
        let (s, r) = request(&app, "member-token-1", "POST", PATH, credentials()).await;
        assert_eq!(s, StatusCode::FAILED_DEPENDENCY);
        assert_eq!(r["error_code"], UNAVAILABLE);
        assert!(!r.to_string().contains("synthetic"));
        assert_eq!(counts(&app), (0, 0, 0));
        task.abort();
        drop(directory);
    }
}

#[tokio::test]
async fn episode_identity_survives_http_apply_and_movie_watched_keeps_known_local_runtime() {
    let mut series = movie("tt1234567");
    series["type"] = json!("series");
    series["state"]["video_id"] = json!("tt1234567:2:3");
    let mut completed = movie("tt7654321");
    completed["state"]["timeOffset"] = json!(0);
    completed["state"]["duration"] = json!(0);
    let f = fixture(vec![series, completed], login()).await;
    f.app.db.lock().unwrap().execute("INSERT INTO progress(profile_id,type,id,name,poster,position,duration,updated_at,context,title_id) VALUES(1,'movie','tt7654321','Local',NULL,7,77,?1,'{\"source_name\":\"local\"}','tt7654321')",[TIME-1]).unwrap();
    let p = get_preview(&f.app).await;
    assert_eq!(p["summary"]["favorites_to_add"], 2);
    let (status, result) = apply_preview(&f.app, &p).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let db = f.app.db.lock().unwrap();
    let (title,context,position,duration,time):(String,String,f64,f64,i64)=db.query_row("SELECT title_id,context,position,duration,updated_at FROM progress WHERE id='tt1234567:2:3'",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).unwrap();
    assert_eq!(title, "tt1234567");
    assert_eq!(
        serde_json::from_str::<Value>(&context).unwrap(),
        json!({"series_id":"tt1234567","imdb_id":"tt1234567","season":2,"episode":3})
    );
    assert_eq!((position, duration, time), (12.345, 100.0, TIME));
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM progress WHERE id='tt1234567'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    let (position, duration, context): (f64, f64, String) = db
        .query_row(
            "SELECT position,duration,context FROM progress WHERE id='tt7654321'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((position, duration), (7.0, 77.0));
    let context: Value = serde_json::from_str(&context).unwrap();
    assert_eq!(context["stremio_import_watched"], true);
    assert_eq!(context["source_name"], "local");
}

#[tokio::test]
async fn fetch_concurrency_and_global_preview_capacity_are_bounded() {
    let f = fixture(vec![], login()).await;
    let permits = f.app.stremio_import.fetches.acquire_many(4).await.unwrap();
    let (status, body) = request(&f.app, "member-token-1", "POST", PATH, credentials()).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["error_code"], "stremio_import_busy");
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    assert!(f.app.stremio_import.pending.lock().unwrap().is_empty());
    drop(permits);
    {
        let mut slots = f.app.stremio_import.pending.lock().unwrap();
        for account in 100..164 {
            slots.insert(
                format!("fixture-{account}"),
                Slot {
                    account,
                    scope: "synthetic".into(),
                    session: None,
                    revision: 0,
                    profile: 1,
                    expires: util::now() + TTL,
                    preview: None,
                    completed: None,
                    completed_exclusions: None,
                    completed_addons: 0,
                    completed_existing: 0,
                    completed_review_revision: None,
                },
            );
        }
    }
    assert_eq!(
        request(&f.app, "member-token-1", "POST", PATH, credentials())
            .await
            .1["error_code"],
        "stremio_import_busy"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn upstream_401_is_422_not_viptv_session_expiry() {
    let mut app = crate::auth_integration_tests::fixture();
    let source = Router::new().route(
        "/login",
        post(|| async { (StatusCode::UNAUTHORIZED, "synthetic-private-password") }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    Arc::get_mut(&mut app.stremio_import).unwrap().endpoint =
        Some(format!("http://{}", listener.local_addr().unwrap()));
    let task = crate::test_support::spawn(async move {
        axum::serve(listener, source).await.unwrap();
    });
    let (status, body) = request(&app, "member-token-1", "POST", PATH, credentials()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error_code"], "stremio_credentials_invalid");
    assert!(!body.to_string().contains("synthetic"));
    assert_eq!(
        request(&app, "member-token-1", "GET", "/api/profiles", json!({}))
            .await
            .0,
        StatusCode::OK
    );
    task.abort();
}

#[tokio::test]
async fn real_file_wal_backup_uses_private_directory_and_contains_no_import_credentials_or_preview()
{
    let mut f = fixture(vec![movie("tt0000001")], login()).await;
    let database = f._directory.path().join("fixture.sqlite");
    let mut disk = Connection::open(&database).unwrap();
    {
        let db = f.app.db.lock().unwrap();
        let backup = rusqlite::backup::Backup::new(&db, &mut disk).unwrap();
        backup
            .run_to_completion(256, Duration::from_millis(1), None)
            .unwrap();
    }
    disk.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; PRAGMA foreign_keys=ON; INSERT INTO favorites(profile_id,id,type,name,poster) VALUES(1,'tt9999999','movie','Existing WAL title',NULL)").unwrap();
    f.app.db = Arc::new(Mutex::new(disk));
    Arc::get_mut(&mut f.app.stremio_import)
        .unwrap()
        .backup_directory = None;
    let p = get_preview(&f.app).await;
    assert_eq!(apply_preview(&f.app, &p).await.0, StatusCode::OK);
    let directory = f._directory.path().join("stremio-import-backups");
    let file = std::fs::read_dir(&directory)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let saved = Connection::open(&file).unwrap();
    assert_eq!(
        saved
            .query_row(
                "SELECT COUNT(*) FROM favorites WHERE id='tt9999999'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    assert_eq!(
        saved
            .query_row(
                "SELECT COUNT(*) FROM favorites WHERE id='tt0000001'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert_eq!(
        saved
            .query_row("SELECT COUNT(*) FROM stremio_import_receipts", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(saved);
    let bytes = std::fs::read(&file).unwrap();
    for private in [
        "synthetic-private-password",
        "synthetic@example.invalid",
        "synthetic-token",
        "synthetic-source-account",
        p["preview_id"].as_str().unwrap(),
    ] {
        assert!(!bytes
            .windows(private.len())
            .any(|part| part == private.as_bytes()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[tokio::test]
async fn imported_completion_is_replaced_by_newer_rewatch_resume_and_replay_is_idempotent() {
    let mut completion = movie("tt0000001");
    completion["state"]["timeOffset"] = json!(0);
    let first = fixture(vec![completion], login()).await;
    first.app.db.lock().unwrap().execute("INSERT INTO progress(profile_id,type,id,name,poster,position,duration,updated_at,context,title_id) VALUES(1,'movie','tt0000001','Local title',NULL,7,100,?1,'{\"source_name\":\"local\",\"source_fingerprint\":\"original\"}','tt0000001')",[TIME-1]).unwrap();
    let preview = get_preview(&first.app).await;
    assert_eq!(apply_preview(&first.app, &preview).await.0, StatusCode::OK);
    let (status, history) = request(
        &first.app,
        "member-token-1",
        "GET",
        "/api/profiles/1/progress/page",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(history["items"][0]["watched"], true);
    let (_, queue) = request(
        &first.app,
        "member-token-1",
        "GET",
        "/api/profiles/1/continue",
        Value::Null,
    )
    .await;
    assert_eq!(queue["entries"][0]["record"]["identity"]["id"], "tt0000001");
    assert_eq!(queue["entries"][0]["status"], "Resume");

    let mut resume = movie("tt0000001");
    resume["state"]["lastWatched"] = json!("2025-01-01T01:00:00.123Z");
    let mut second = fixture(vec![resume], login()).await;
    second.app.db = first.app.db.clone();
    let preview = get_preview(&second.app).await;
    let (status, result) = apply_preview(&second.app, &preview).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let row: (f64, f64, i64, String) = second
        .app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT position,duration,updated_at,context FROM progress WHERE id='tt0000001'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!((row.0, row.1, row.2), (12.345, 100.0, TIME + 3600));
    assert_eq!(preview["summary"]["progress_to_update"], 1);
    assert_eq!(result["summary"]["progress_updated"], 1);
    let context: Value = serde_json::from_str(&row.3).unwrap();
    assert!(context.get("watched_override").is_none());
    assert_eq!(context["stremio_import_watched"], true);
    assert_eq!(context["source_name"], "local");
    assert_eq!(context["source_fingerprint"], "original");
    let (_, history) = request(
        &second.app,
        "member-token-1",
        "GET",
        "/api/profiles/1/progress/page",
        Value::Null,
    )
    .await;
    assert_eq!(history["items"][0]["watched"], true);
    assert_eq!(history["items"][0]["resume_active"], true);
    let (_, queue) = request(
        &second.app,
        "member-token-1",
        "GET",
        "/api/profiles/1/continue",
        Value::Null,
    )
    .await;
    assert_eq!(queue["entries"].as_array().unwrap().len(), 1);
    assert_eq!(queue["entries"][0]["record"]["identity"]["id"], "tt0000001");
    assert_eq!(queue["entries"][0]["record"]["position_millis"], 12345);
    assert_eq!(
        apply_preview(&second.app, &preview).await.1["already_completed"],
        true
    );
    let repeated = get_preview(&second.app).await;
    assert_eq!(repeated["summary"]["progress_to_update"], 0);
    assert_eq!(repeated["summary"]["already_imported"], 2);
    assert_eq!(
        apply_preview(&second.app, &repeated).await.0,
        StatusCode::OK
    );
    assert_eq!(counts(&second.app), (1, 1, 1));
    let repeated_row: (f64, f64, i64, String) = second
        .app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT position,duration,updated_at,context FROM progress WHERE id='tt0000001'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(repeated_row, row);
}

#[tokio::test]
async fn genuine_manual_watched_correction_is_preserved_even_with_import_owned_assertion() {
    let mut items = Vec::new();
    for id in ["tt0000001", "tt0000002"] {
        let mut resume = movie(id);
        resume["state"]["lastWatched"] = json!("2025-01-01T01:00:00.123Z");
        items.push(resume);
    }
    let f = fixture(items, login()).await;
    for (id, previously_imported) in [("tt0000001", false), ("tt0000002", true)] {
        let mut context = json!({"source_name":"local","source_fingerprint":"original"});
        if previously_imported {
            context["watched_override"] = json!(true);
            context["stremio_import_watched"] = json!(true);
        }
        f.app.db.lock().unwrap().execute("INSERT INTO progress(profile_id,type,id,name,position,duration,updated_at,context,title_id) VALUES(1,'movie',?1,'Local',7,100,?2,?3,?1)",params![id,TIME-1,context.to_string()]).unwrap();
        let (status, correction) = request(
            &f.app,
            "member-token-1",
            "PUT",
            "/api/profiles/1/progress/correct",
            json!({"id":id,"type":"movie","name":"Local","action":"watched"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(correction["watched"], true);
        assert_eq!(correction["completion_only"], false);
        assert_eq!(correction["watch_date_known"], true);
        assert_eq!(correction["resume_active"], false);
        assert_eq!(
            (
                correction["position"].as_f64(),
                correction["duration"].as_f64()
            ),
            (Some(100.0), Some(100.0))
        );
        f.app
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE progress SET updated_at=?1 WHERE id=?2",
                params![TIME - 1, id],
            )
            .unwrap();
    }
    let preview = get_preview(&f.app).await;
    assert_eq!(preview["summary"]["existing_preserved"], 2);
    assert_eq!(preview["summary"]["progress_to_update"], 0);
    let (status, result) = apply_preview(&f.app, &preview).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["summary"]["existing_preserved"], 2);
    for id in ["tt0000001", "tt0000002"] {
        let row: (f64, i64, String) = f
            .app
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT position,updated_at,context FROM progress WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((row.0, row.1), (100.0, TIME - 1));
        let context: Value = serde_json::from_str(&row.2).unwrap();
        assert_eq!(context["progress_corrected"], true);
        assert_eq!(context["watched_override"], true);
        assert_eq!(context["source_fingerprint"], "original");
    }
    let (_, history) = request(
        &f.app,
        "member-token-1",
        "GET",
        "/api/profiles/1/progress/page",
        Value::Null,
    )
    .await;
    assert!(history["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["watched"] == true));
    let (_, queue) = request(
        &f.app,
        "member-token-1",
        "GET",
        "/api/profiles/1/continue",
        Value::Null,
    )
    .await;
    assert!(queue["entries"].as_array().unwrap().is_empty());
}


const AOT: &str = "tt2560140";
fn aot_meta(s3_episodes: i64, overview: usize) -> Value {
    let mut videos = Vec::new();
    for (season, count) in [(1, 3), (2, 2), (3, s3_episodes)] {
        for e in 1..=count {
            videos.push(json!({"id":format!("{AOT}:{season}:{e}"),"season":season,"episode":e,
                "overview":"o".repeat(overview),"thumbnail":"https://example.invalid/t.jpg"}));
        }
    }
    json!({"meta":{"id":AOT,"type":"series","name":"Attack on Titan","videos":videos}})
}
fn anime_item(id: &str, watched: &str, resume: Option<u64>) -> Value {
    let mut item = json!({"_id":id,"type":"series","name":"Synthetic anime","removed":false,"temp":false,
        "state":{"lastWatched":DATE,"watched":watched}});
    if let Some(n) = resume {
        item["state"]["video_id"] = json!(format!("{id}:{n}"));
        item["state"]["timeOffset"] = json!(5000);
        item["state"]["duration"] = json!(1_400_000);
    }
    item
}
async fn remap_fixture(items: Vec<Value>, s3_episodes: i64, overview: usize, bad_second: bool) -> (Fixture, tokio::task::JoinHandle<()>) {
    use axum::extract::{Path, Query};
    let mut f = fixture(items, login()).await;
    f.app.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upstream = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new()
            .route("/redirect", get(|Query(q): Query<HashMap<String, String>>| async move {
                crate::simkl::redirect::fixture::answer(match q.get("kitsu").map(String::as_str) {
                    Some("41982") => "anime/931899/show",
                    Some("7442") => "anime/39687/show",
                    Some("999") => "anime/1999/show",
                    _ => "",
                })
            }))
            .route("/anime/:id", get(|Path(id): Path<String>| async move {
                match id.as_str() {
                    "931899" => Json(json!({"anime_type":"tv","ids":{"simkl":931899,"kitsu":"41982","imdb":AOT}})).into_response(),
                    "39687" => Json(json!({"anime_type":"tv","ids":{"simkl":39687,"kitsu":"7442","imdb":AOT}})).into_response(),
                    "1999" => Json(json!({"anime_type":"tv","ids":{"simkl":1999,"kitsu":"999","imdb":"tt0000099"}})).into_response(),
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }))
            .route("/anime/episodes/:id", get(move |Path(id): Path<String>| async move {
                let mut episodes: Vec<Value> = if id == "931899" {
                    (1..=10).map(|a| json!({"type":"episode","episode":a,"tvdb":{"season":3,"episode":if bad_second && a == 2 { 99 } else { a + 12 }}})).collect()
                } else {
                    (1..=3).map(|a| json!({"type":"episode","episode":a,"tvdb":{"season":1,"episode":a}})).collect()
                };
                episodes.push(json!({"type":"special","episode":1}));
                Json(Value::Array(episodes))
            }))
            .route("/meta/series/:id", get(move |Path(id): Path<String>| async move {
                if id == format!("{AOT}.json") { Json(aot_meta(s3_episodes, overview)).into_response() } else { StatusCode::NOT_FOUND.into_response() }
            })))
            .await.unwrap();
    });
    f.app.simkl = Arc::new(crate::simkl::Service::fixture_public(&base));
    let service = Arc::get_mut(&mut f.app.stremio_import).unwrap();
    service.public_metadata_endpoint = Some(base.clone());
    (f, upstream)
}
async fn remap_review(items: Vec<Value>, s3_episodes: i64, overview: usize, bad_second: bool) -> Value {
    let (f, upstream) = remap_fixture(items, s3_episodes, overview, bad_second).await;
    let preview = staged_preview(&f.app).await;
    let (status, reviewed) = review_selection(&f.app, &preview, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    upstream.abort();
    reviewed
}
async fn import_anime(app: &App) -> Value {
    let preview = staged_preview(app).await;
    let (status, reviewed) = review_selection(app, &preview, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    let (status, applied) = request(app, "member-token-1", "POST", &import_path(&preview, "apply"),
        json!({"confirm":true,"review_revision":reviewed["review_revision"]})).await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    reviewed["summary"].clone()
}
fn receipt(app: &App, id: &str, favorite: bool, timestamp: i64, version: i64) {
    app.db.lock().unwrap().execute(
        "INSERT INTO stremio_import_receipts(profile_id,source_account,type,id,favorite,progress_timestamp,completion_version) VALUES(1,?1,'series',?2,?3,?4,?5)",
        params![format!("{:x}", Sha256::digest(b"synthetic-source-account")), id, favorite, timestamp, version]).unwrap();
}
fn favorite_ids(app: &App) -> Vec<String> {
    let db = app.db.lock().unwrap();
    let mut query = db.prepare("SELECT id FROM favorites ORDER BY id").unwrap();
    let ids = query.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    ids
}
fn stored_episodes(app: &App) -> Vec<(String, f64, i64, bool)> {
    let db = app.db.lock().unwrap();
    let mut query = db.prepare("SELECT id,position,duration,updated_at,context FROM progress ORDER BY id").unwrap();
    let rows = query.query_map([], |r| {
        let (position, duration): (f64, f64) = (r.get(1)?, r.get(2)?);
        let context: Value = serde_json::from_str(&r.get::<_, String>(4)?).unwrap();
        let watched = crate::library::watched(&json!({"position":position,"duration":duration}), &context);
        Ok((r.get(0)?, position, r.get(3)?, watched))
    }).unwrap().collect::<Result<_, _>>().unwrap();
    rows
}
fn episode_rows(reviewed: &Value) -> Vec<(i64, i64, bool)> {
    let mut rows: Vec<_> = reviewed["review_items"].as_array().unwrap().iter()
        .filter(|r| r["selectable"] == true && r["season"].is_i64())
        .map(|r| (r["season"].as_i64().unwrap(), r["episode"].as_i64().unwrap(), r["resume_active"] == true))
        .collect();
    rows.sort();
    rows
}

#[tokio::test]
async fn kitsu_sequel_cour_remaps_to_verified_imdb_episodes() {
    let reviewed = remap_review(vec![anime_item("kitsu:41982", "kitsu:41982:2:2:eJxjBgAABAAE", Some(3))], 22, 0, false).await;
    assert_eq!(episode_rows(&reviewed), vec![(3, 13, false), (3, 14, false), (3, 15, true)]);
    assert_eq!(reviewed["summary"]["needs_review"], 0, "{reviewed}");
    assert!(!reviewed["review_items"].as_array().unwrap().iter().any(|r| r["status"] == "needs_review"));
}

#[tokio::test]
async fn anime_seasons_and_the_imdb_entry_merge_into_one_show() {
    let mut native = json!({"_id":AOT,"type":"series","name":"Attack on Titan","removed":false,"temp":false,
        "state":{"lastWatched":"2024-01-01T00:00:00.000Z"}});
    native["state"]["timesWatched"] = json!(0);
    let reviewed = remap_review(vec![
        anime_item("kitsu:7442", "kitsu:7442:2:2:eJxjBgAABAAE", None),
        anime_item("kitsu:41982", "kitsu:41982:2:2:eJxjBgAABAAE", None),
        native,
    ], 22, 0, false).await;
    assert_eq!(episode_rows(&reviewed), vec![(1, 1, false), (1, 2, false), (3, 13, false), (3, 14, false)]);
    assert_eq!(reviewed["summary"]["favorites_to_add"], 1, "one show, not three: {reviewed}");
    assert_eq!(reviewed["summary"]["needs_review"], 0, "{reviewed}");
}

#[tokio::test]
async fn anime_imported_once_under_its_own_id_stays_removed_when_it_maps_to_its_show() {
    let first = || anime_item("kitsu:7442", "kitsu:7442:2:2:eJxjBgAABAAE", Some(3));
    let (f, upstream) = remap_fixture(vec![first()], 22, 0, false).await;
    receipt(&f.app, "kitsu:7442", true, 0, 0);
    receipt(&f.app, "kitsu:7442:1", false, 0, 1);
    receipt(&f.app, "kitsu:7442:2", false, 0, 1);
    receipt(&f.app, "kitsu:7442:3", false, TIME, 0);
    let summary = import_anime(&f.app).await;
    assert_eq!(summary["already_imported"], 4, "{summary}");
    assert_eq!(favorite_ids(&f.app), Vec::<String>::new());
    assert_eq!(stored_episodes(&f.app), Vec::new());
    upstream.abort();

    let (f, upstream) = remap_fixture(vec![first(), anime_item("kitsu:41982", "", None)], 22, 0, false).await;
    receipt(&f.app, "kitsu:7442", true, 0, 0);
    import_anime(&f.app).await;
    assert_eq!(favorite_ids(&f.app), [AOT], "a season saved since then brings its show");
    upstream.abort();
}

#[tokio::test]
async fn an_import_goes_on_writing_the_rows_of_a_season_that_is_not_placed_yet() {
    let (f, upstream) = remap_fixture(vec![anime_item("kitsu:41982", "kitsu:41982:2:2:eJxjBgAABAAE", Some(3))], 22, 0, false).await;
    {
        let db = f.app.db.lock().unwrap();
        db.execute("INSERT INTO favorites(profile_id,type,id,name) VALUES(1,'series','kitsu:41982','Season')", []).unwrap();
        for (episode, position, at) in [(1, 700.0, TIME + 3600), (3, 100.0, TIME - 3600)] {
            db.execute("INSERT INTO progress(profile_id,type,id,name,position,duration,updated_at,context,title_id) VALUES(1,'series',?1,'Season',?2,1400,?3,?4,'kitsu:41982')",
                params![format!("kitsu:41982:{episode}"), position, at, json!({"series_id":"kitsu:41982","season":1,"episode":episode}).to_string()]).unwrap();
        }
    }
    let expected: Vec<(String, f64, i64, bool)> = vec![
        ("kitsu:41982:1".into(), 700.0, TIME + 3600, true),
        ("kitsu:41982:3".into(), 5.0, TIME, false),
        (format!("{AOT}:3:14"), 0.0, 0, true),
    ];
    for _ in 0..2 {
        import_anime(&f.app).await;
        assert_eq!(stored_episodes(&f.app), expected);
        assert_eq!(favorite_ids(&f.app), ["kitsu:41982"]);
    }
    upstream.abort();
}

#[tokio::test]
async fn untranslatable_anime_episode_is_reviewed_not_guessed() {
    let reviewed = remap_review(vec![anime_item("kitsu:41982", "kitsu:41982:2:2:eJxjBgAABAAE", None)], 22, 0, true).await;
    assert_eq!(episode_rows(&reviewed), vec![(3, 13, false)]);
    assert_eq!(reviewed["summary"]["needs_review"], 1);
}

#[tokio::test]
async fn long_cinemeta_series_is_not_rejected_by_size() {
    let id = AOT;
    let item = json!({"_id":id,"type":"series","name":"Long series","removed":false,"temp":false,
        "state":{"lastWatched":DATE,"watched":format!("{id}:1:2:2:eJxjBgAABAAE")}});
    let reviewed = remap_review(vec![item], 1495, 600, false).await;
    assert_eq!(episode_rows(&reviewed), vec![(1, 1, false), (1, 2, false)]);
}

async fn counted_remap_fixture(delay: Duration) -> (Fixture, Arc<AtomicUsize>, Arc<AtomicUsize>, tokio::task::JoinHandle<()>, Arc<AtomicBool>) {
    use axum::extract::Path;
    let items = vec![
        anime_item("kitsu:41982", "kitsu:41982:2:2:eJxjBgAABAAE", None),
        json!({"_id":"tt0000001","type":"series","name":"Synthetic title","removed":false,"temp":false,
            "state":{"watched":"tt0000001:1:2:2:eJxjAgAAAwAD"}}),
    ];
    let mut f = fixture(items, login()).await;
    f.app.addons.allow_test_loopback = true;
    let simkl_calls = Arc::new(AtomicUsize::new(0));
    let cinemeta_calls = Arc::new(AtomicUsize::new(0));
    let (simkl, cinemeta) = (simkl_calls.clone(), cinemeta_calls.clone());
    let simkl_down = Arc::new(AtomicBool::new(false));
    let down = simkl_down.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upstream = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new()
            .route("/redirect", get(move || {
                simkl.fetch_add(1, Ordering::SeqCst);
                let down = down.load(Ordering::SeqCst);
                async move {
                    tokio::time::sleep(delay).await;
                    if down { return StatusCode::SERVICE_UNAVAILABLE.into_response(); }
                    crate::simkl::redirect::fixture::answer("anime/931899/show")
                }
            }))
            .route("/anime/:id", get(|| async { Json(json!({"anime_type":"tv","ids":{"simkl":931899,"kitsu":"41982","imdb":AOT}})) }))
            .route("/anime/episodes/:id", get(|| async {
                Json(Value::Array((1..=10).map(|a| json!({"type":"episode","episode":a,"tvdb":{"season":3,"episode":a + 12}})).collect()))
            }))
            .route("/meta/series/:id", get(move |Path(id): Path<String>| {
                cinemeta.fetch_add(1, Ordering::SeqCst);
                async move {
                    let title = id.trim_end_matches(".json").to_owned();
                    if title == AOT { return Json(aot_meta(22, 0)).into_response(); }
                    Json(json!({"meta":{"id":title,"type":"series","videos":[
                        {"id":format!("{title}:1:1"),"season":1,"episode":1},
                        {"id":format!("{title}:1:2"),"season":1,"episode":2}]}})).into_response()
                }
            }))
            .route("/addon/manifest.json", get(|| async { Json(json!({"id":"synthetic.stream","name":"Streams","resources":["stream"]})) }))
            .route("/renamed/manifest.json", get(|| async { Json(json!({"id":"changed","name":"Streams","resources":["stream"]})) })))
            .await.unwrap();
    });
    f.app.simkl = Arc::new(crate::simkl::Service::fixture_public(&base));
    let service = Arc::get_mut(&mut f.app.stremio_import).unwrap();
    service.public_metadata_endpoint = Some(base.clone());
    *f.addon_response.lock().unwrap() = json!({"addons":[
        {"transportUrl":format!("{base}/addon/manifest.json"),"manifest":{"id":"synthetic.stream","name":"Streams","resources":["stream"]}},
        {"transportUrl":format!("{base}/renamed/manifest.json"),"manifest":{"id":"synthetic.renamed","name":"Renamed","resources":["stream"]}}]});
    (f, simkl_calls, cinemeta_calls, upstream, simkl_down)
}

#[tokio::test]
async fn re_reviews_reuse_the_preview_remap_and_metadata() {
    let (f, simkl, cinemeta, upstream, _) = counted_remap_fixture(Duration::ZERO).await;
    let preview = staged_preview(&f.app).await;
    let path = import_path(&preview, "review");
    let addon = preview["addons"][0]["item_id"].clone();
    let (status, first) = review_selection(&f.app, &preview, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let calls = (simkl.load(Ordering::SeqCst), cinemeta.load(Ordering::SeqCst));
    assert_eq!(calls.0, 1, "one Simkl title lookup");
    assert!(calls.1 >= 2, "Cinemeta for the IMDb series and the remap target");
    let mut revision = first["review_revision"].clone();
    for selection in [json!([addon]), json!([]), json!([addon])] {
        let (status, again) = request(&f.app, "member-token-1", "POST", &path,
            json!({"selected_addons":selection,"expected_review_revision":revision})).await;
        assert_eq!(status, StatusCode::OK, "{again}");
        assert_eq!(again["summary"], first["summary"]);
        assert_eq!(episode_rows(&again), episode_rows(&first));
        revision = again["review_revision"].clone();
    }
    assert_eq!((simkl.load(Ordering::SeqCst), cinemeta.load(Ordering::SeqCst)), calls, "no repeated upstream work");
    upstream.abort();
}

#[tokio::test]
async fn baseline_starts_with_the_addon_stage_and_verification_fails_fast_alongside_it() {
    let (f, simkl, _, upstream, _) = counted_remap_fixture(Duration::from_secs(3)).await;
    let preview = staged_preview(&f.app).await;
    let waited = std::time::Instant::now();
    while simkl.load(Ordering::SeqCst) == 0 && waited.elapsed() < Duration::from_secs(2) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(simkl.load(Ordering::SeqCst), 1);
    let renamed = preview["addons"][1]["item_id"].clone();
    let started = std::time::Instant::now();
    let (status, failure) = review_selection(&f.app, &preview, json!([renamed])).await;
    assert_eq!(status, StatusCode::FAILED_DEPENDENCY, "{failure}");
    assert_eq!(failure["failed_addon_reasons"][renamed.as_str().unwrap()], "manifest_id_changed");
    assert!(started.elapsed() < Duration::from_secs(2), "verification must not wait for the remap");
    let (status, reviewed) = review_selection(&f.app, &preview, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert_eq!(simkl.load(Ordering::SeqCst), 1);
    assert_eq!(reviewed["summary"]["needs_review"], 0, "{reviewed}");
    upstream.abort();
}

async fn background_finished(app: &App) {
    let baselines: Vec<_> = app.stremio_import.pending.lock().unwrap().values()
        .filter_map(|s| s.preview.as_ref().map(|p| p.baseline.clone())).collect();
    for baseline in baselines {
        let mut done = baseline.done.subscribe();
        tokio::time::timeout(Duration::from_secs(10), done.wait_for(|d| *d)).await.expect("background finished").unwrap();
    }
}

#[tokio::test]
async fn a_new_preview_does_not_reuse_another_previews_remap() {
    let (f, simkl, cinemeta, upstream, _) = counted_remap_fixture(Duration::ZERO).await;
    let first = staged_preview(&f.app).await;
    background_finished(&f.app).await;
    let (status, reviewed) = review_selection(&f.app, &first, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    assert_eq!(simkl.load(Ordering::SeqCst), 1);
    let cinemeta_after_first = cinemeta.load(Ordering::SeqCst);
    let second = staged_preview(&f.app).await;
    background_finished(&f.app).await;
    assert_eq!(simkl.load(Ordering::SeqCst), 1, "the second preview reuses the stored Simkl id");
    assert!(cinemeta.load(Ordering::SeqCst) > cinemeta_after_first, "and so does its metadata");
    let (status, other) = review_selection(&f.app, &second, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{other}");
    assert_eq!(other["summary"], reviewed["summary"]);
    assert_eq!(episode_rows(&other), episode_rows(&reviewed));
    assert_eq!(simkl.load(Ordering::SeqCst), 1, "reviewing reuses the preview's own result");
    upstream.abort();
}

#[tokio::test]
async fn a_transient_remap_failure_is_retried_once_by_the_first_review() {
    let (f, simkl, _, upstream, simkl_down) = counted_remap_fixture(Duration::ZERO).await;
    simkl_down.store(true, Ordering::SeqCst);
    let preview = staged_preview(&f.app).await;
    background_finished(&f.app).await;
    assert_eq!(simkl.load(Ordering::SeqCst), 1, "the background attempt failed");
    simkl_down.store(false, Ordering::SeqCst);
    let (status, first) = review_selection(&f.app, &preview, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(simkl.load(Ordering::SeqCst), 2, "the review retried the failed remap");
    assert_eq!(first["summary"]["needs_review"], 0, "{first}");
    assert!(episode_rows(&first).iter().any(|r| r.0 == 3), "the anime entry was remapped: {first}");
    let path = import_path(&preview, "review");
    let (status, again) = request(&f.app, "member-token-1", "POST", &path,
        json!({"selected_addons":[],"expected_review_revision":first["review_revision"]})).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(simkl.load(Ordering::SeqCst), 2, "the healed result is kept");
    assert_eq!(again["summary"], first["summary"]);
    upstream.abort();
}

#[tokio::test]
async fn selected_addon_manifests_and_metadata_are_reused_across_reviews_of_one_preview() {
    let item = json!({"_id":"opaque-show","type":"series","name":"Synthetic title","removed":false,"temp":false,
        "state":{"watched":"opaque-episode-2:2:eJxjAgAAAwAD"}});
    let mut f = fixture(vec![item], login()).await;
    f.app.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let counts: Vec<Arc<AtomicUsize>> = (0..4).map(|_| Arc::new(AtomicUsize::new(0))).collect();
    let meta = json!({"meta":{"id":"opaque-show","type":"series","videos":[
        {"id":"opaque-episode-1","season":1,"episode":1},{"id":"opaque-episode-2","season":1,"episode":2}]}});
    let route = |name: &'static str, manifest: Arc<AtomicUsize>, lookups: Arc<AtomicUsize>, meta: Value| {
        Router::new()
            .route(&format!("/{name}/manifest.json"), get(move || { manifest.fetch_add(1, Ordering::SeqCst);
                async move { Json(json!({"id":format!("synthetic.{name}"),"name":name,"types":["series"],"resources":["meta"]})) } }))
            .route(&format!("/{name}/meta/series/opaque-show.json"), get(move || { lookups.fetch_add(1, Ordering::SeqCst);
                let meta = meta.clone(); async move { Json(meta) } }))
    };
    let router = route("one", counts[0].clone(), counts[1].clone(), meta.clone())
        .merge(route("two", counts[2].clone(), counts[3].clone(), meta));
    let upstream = crate::test_support::spawn(async move { axum::serve(listener, router).await.unwrap(); });
    *f.addon_response.lock().unwrap() = json!({"addons":[
        {"transportUrl":format!("{base}/one/manifest.json"),"manifest":{"id":"synthetic.one","name":"One","resources":["meta"]}},
        {"transportUrl":format!("{base}/two/manifest.json"),"manifest":{"id":"synthetic.two","name":"Two","resources":["meta"]}}]});
    let preview = staged_preview(&f.app).await;
    let (one, two) = (preview["addons"][0]["item_id"].clone(), preview["addons"][1]["item_id"].clone());
    let path = import_path(&preview, "review");
    let mut revision = Value::Null;
    let mut summaries = Vec::new();
    for selection in [json!([one]), json!([two, one]), json!([one]), json!([two]), json!([one, two])] {
        let (status, reviewed) = request(&f.app, "member-token-1", "POST", &path,
            json!({"selected_addons":selection,"expected_review_revision":revision})).await;
        assert_eq!(status, StatusCode::OK, "{reviewed}");
        revision = reviewed["review_revision"].clone();
        summaries.push(reviewed["summary"].clone());
    }
    let counts: Vec<_> = counts.iter().map(|c| c.load(Ordering::SeqCst)).collect();
    assert_eq!(counts, vec![1, 1, 1, 1], "each manifest verified once, each title looked up once per add-on: {counts:?}");
    assert!(summaries.windows(2).all(|w| w[0] == w[1]), "{summaries:?}");
    upstream.abort();
}

#[tokio::test]
#[ignore]
async fn real_library_remap_preview() {
    let (Ok(email), Ok(password)) = (std::env::var("STREMIO_EMAIL"), std::env::var("STREMIO_PASSWORD")) else {
        panic!("STREMIO_EMAIL / STREMIO_PASSWORD not set");
    };
    for simkl in [false, true] {
        let directory = artifact_directory();
        let mut app = crate::auth_integration_tests::fixture();
        let service = Arc::get_mut(&mut app.stremio_import).unwrap();
        service.backup_directory = Some(directory.path().join("backups"));
        if !simkl {
            app.simkl = Arc::new(crate::simkl::Service::unconfigured());
        }
        assert_eq!(app.simkl.public_configured(), simkl, "SIMKL_CLIENT_ID not set");
        let body = json!({"email":email,"password":password,"import_library":true,"import_progress":true,"inspect_addons":true});
        let (status, preview) = request(&app, "member-token-1", "POST", PATH, body).await;
        assert_eq!(status, StatusCode::OK, "preview failed: {}", preview["error"]);
        let (status, reviewed) = review_selection(&app, &preview, json!([])).await;
        assert_eq!(status, StatusCode::OK, "review failed: {}", reviewed["error"]);
        let rows = reviewed["review_items"].as_array().unwrap();
        let mut reasons: std::collections::BTreeMap<String, usize> = Default::default();
        for r in rows.iter().filter(|r| r["selectable"] != true) {
            *reasons.entry(r["reason"].as_str().unwrap_or("none").to_owned()).or_default() += 1;
        }
        let episodes = rows.iter().filter(|r| r["selectable"] == true && r["season"].is_i64()).count();
        if simkl {
            let shown: std::collections::HashSet<&str> = rows.iter()
                .filter(|r| r["reason"] == "unmatched_identity").filter_map(|r| r["item_id"].as_str()).collect();
            let slots = app.stremio_import.pending.lock().unwrap();
            let p = slots.values().find_map(|s| s.preview.as_ref()).unwrap();
            let mut families: std::collections::BTreeMap<String, usize> = Default::default();
            for item in p.review_only.iter().filter(|i| shown.contains(i.item_id.as_str())) {
                let family = match item.id.split_once(':') {
                    Some((prefix, _)) => format!("{prefix}:"),
                    None if item.id.starts_with("tt") => "tt(imdb)".into(),
                    None => "no-prefix".into(),
                };
                let source = p.source_items.iter().find(|s| s["_id"] == item.id && s["type"] == item.kind.as_str());
                let removed = source.is_some_and(|s| s["removed"] == true || s["temp"] == true);
                let state = source.map(|s| &s["state"]);
                let has_history = state.is_some_and(|s| s["timeOffset"].as_u64().unwrap_or(0) > 0
                    || s["timesWatched"].as_u64().unwrap_or(0) > 0
                    || s["watched"].as_str().is_some_and(|w| !w.is_empty()));
                *families.entry(format!("{family} {} removed={removed} history={has_history}", item.kind)).or_default() += 1;
            }
            println!("[remap-preview] unmatched breakdown: {families:#?}");
        }
        println!(
            "[remap-preview] simkl={simkl} summary={} importable_rows={} episode_rows={episodes} review_rows_by_reason={reasons:?}",
            reviewed["summary"],
            rows.iter().filter(|r| r["selectable"] == true).count(),
        );
    }
}

fn decoded(field: &str, videos: &[(i64, i64)]) -> Option<Vec<(i64, i64)>> {
    let meta = json!({"videos": videos.iter().map(|(s, e)| json!({"id":format!("tt0000001:{s}:{e}"),"season":s,"episode":e})).collect::<Vec<_>>()});
    let bits = |byte: u8| {
        use base64::Engine;
        use std::io::Write;
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&[byte]).unwrap();
        base64::engine::general_purpose::STANDARD.encode(z.finish().unwrap())
    };
    let (anchor, count, byte) = {
        let mut parts = field.split('|');
        (parts.next().unwrap(), parts.next().unwrap(), u8::from_str_radix(parts.next().unwrap(), 2).unwrap())
    };
    mapper::verified_episodes(&format!("tt0000001:{anchor}:{count}:{}", bits(byte)), "tt0000001", &meta)
        .map(|v| v.into_iter().map(|(_, s, e)| (s, e)).collect())
}

#[test]
fn specials_may_skip_numbers() {
    assert_eq!(
        decoded("1:2|3|00000110", &[(0, 3), (1, 1), (1, 2)]),
        Some(vec![(1, 1), (1, 2)])
    );
    assert_eq!(decoded("1:2|3|00000110", &[(0, 3), (1, 2), (1, 3)]), Some(vec![(0, 3), (1, 2)]), "gaps shift like Stremio");
}

#[test]
fn anchor_aligns_after_videos_were_added_before_it() {
    assert_eq!(
        decoded("1:2|2|00000011", &[(0, 1), (1, 1), (1, 2)]),
        Some(vec![(1, 1), (1, 2)])
    );
}

#[test]
fn bits_after_a_stale_anchor_are_read() {
    assert_eq!(
        decoded("1:2|2|00000111", &[(1, 1), (1, 2), (1, 3)]),
        Some(vec![(1, 1), (1, 2), (1, 3)])
    );
    assert_eq!(decoded("1:2|2|00001111", &[(1, 1), (1, 2), (1, 3)]), Some(vec![(1, 1), (1, 2), (1, 3)]), "bits past the list are ignored");
}

#[tokio::test]
async fn show_missing_from_cinemeta_verifies_against_simkl_episodes() {
    let reviewed = remap_review(vec![anime_item("kitsu:999", "kitsu:999:2:2:eJxjBgAABAAE", Some(3))], 22, 0, false).await;
    assert_eq!(episode_rows(&reviewed), vec![(1, 1, false), (1, 2, false), (1, 3, true)]);
    assert_eq!(reviewed["summary"]["needs_review"], 0, "{reviewed}");
}

#[tokio::test]
async fn resolved_removed_entry_without_history_is_not_flagged_unmatched() {
    let mut item = anime_item("kitsu:41982", "", None);
    item["removed"] = json!(true);
    item["state"]["watched"] = Value::Null;
    let reviewed = remap_review(vec![item], 22, 0, false).await;
    assert!(
        !reviewed["review_items"].as_array().unwrap().iter().any(|r| r["reason"] == "unmatched_identity"),
        "{reviewed}"
    );
}

#[tokio::test]
#[ignore]
async fn real_library_review_timings() {
    let (Ok(email), Ok(password)) = (std::env::var("STREMIO_EMAIL"), std::env::var("STREMIO_PASSWORD")) else {
        panic!("STREMIO_EMAIL / STREMIO_PASSWORD not set");
    };
    let directory = artifact_directory();
    let mut app = crate::auth_integration_tests::fixture();
    let service = Arc::get_mut(&mut app.stremio_import).unwrap();
    service.backup_directory = Some(directory.path().join("backups"));
    assert!(app.simkl.public_configured(), "SIMKL_CLIENT_ID not set");
    let body = json!({"email":email,"password":password,"import_library":true,"import_progress":true,"inspect_addons":true});
    let started = std::time::Instant::now();
    let (status, preview) = request(&app, "member-token-1", "POST", PATH, body).await;
    assert_eq!(status, StatusCode::OK, "preview failed: {}", preview["error"]);
    println!("[timings] preview: {:.1}s addons={}", started.elapsed().as_secs_f64(), preview["addons"].as_array().map_or(0, Vec::len));
    if std::env::var("PROBE_WAIT_BACKGROUND").is_ok() {
        let baseline = {
            let slots = app.stremio_import.pending.lock().unwrap();
            slots.values().find_map(|s| s.preview.as_ref()).unwrap().baseline.clone()
        };
        let waited = std::time::Instant::now();
        let mut done = baseline.done.subscribe();
        let _ = tokio::time::timeout(Duration::from_secs(150), done.wait_for(|d| *d)).await;
        let snapshot = baseline.metadata.lock().unwrap().snapshot();
        println!("[timings] background baseline: {:.1}s attempted={} found={}", waited.elapsed().as_secs_f64(), snapshot.attempted.len(), snapshot.found.len());
    }
    let path = import_path(&preview, "review");
    let mut revision = 0;
    let (status, none) = timed_review(&app, &path, revision, "review none (first)", vec![]).await;
    assert_eq!(status, StatusCode::OK);
    revision = none["review_revision"].as_u64().unwrap();
    let mut selected: Vec<Value> = preview["addons"].as_array().unwrap().iter()
        .filter(|a| a["status"] == "add").map(|a| a["item_id"].clone()).collect();
    for round in 1..=8 {
        let label = format!("review add-ons round {round} ({} selected)", selected.len());
        let (status, body) = timed_review(&app, &path, revision, &label, selected.clone()).await;
        if status == StatusCode::OK {
            revision = body["review_revision"].as_u64().unwrap();
            break;
        }
        let failed: Vec<Value> = body["failed_addon_items"].as_array().cloned().unwrap_or_default();
        assert!(!failed.is_empty(), "review failed: {}", body["error_code"]);
        selected.retain(|id| !failed.contains(id));
    }
    let reversed: Vec<Value> = selected.iter().rev().cloned().collect();
    let (status, body) = timed_review(&app, &path, revision, "review add-ons reversed order", reversed).await;
    assert_eq!(status, StatusCode::OK);
    revision = body["review_revision"].as_u64().unwrap();
    let (status, again) = timed_review(&app, &path, revision, "review add-ons again (unchanged)", selected.clone()).await;
    assert_eq!(status, StatusCode::OK);
    revision = again["review_revision"].as_u64().unwrap();
    let (status, _) = timed_review(&app, &path, revision, "review none (re-review)", vec![]).await;
    assert_eq!(status, StatusCode::OK);
}

async fn timed_review(app: &App, path: &str, revision: u64, label: &str, selected: Vec<Value>) -> (StatusCode, Value) {
    let started = std::time::Instant::now();
    let (status, body) = request(app, "member-token-1", "POST", path,
        json!({"selected_addons":selected,"expected_review_revision":revision})).await;
    let elapsed = started.elapsed();
    let mut statuses: std::collections::BTreeMap<String, usize> = Default::default();
    for r in body["review_items"].as_array().into_iter().flatten() {
        *statuses.entry(format!("{}/{}", r["status"].as_str().unwrap_or(""), r["reason"].as_str().unwrap_or("-"))).or_default() += 1;
    }
    let mut reasons: std::collections::BTreeMap<String, usize> = Default::default();
    for reason in body["failed_addon_reasons"].as_object().into_iter().flat_map(|m| m.values()) {
        *reasons.entry(reason.as_str().unwrap_or("?").to_owned()).or_default() += 1;
    }
    let s = &body["summary"];
    println!("[timings] {label}: {:.1}s status={} favorites_to_add={} progress_to_add={} needs_review={} skipped={} rows={statuses:?} failed={} reasons={reasons:?}",
        elapsed.as_secs_f64(), status.as_u16(), s["favorites_to_add"], s["progress_to_add"], s["needs_review"], s["skipped_items"],
        body["failed_addon_items"].as_array().map_or(0, Vec::len));
    (status, body)
}

fn public_poster(title: &str) -> String {
    format!("https://images.metahub.space/poster/small/{title}/img")
}

#[tokio::test]
async fn imported_titles_get_the_canonical_public_poster_never_the_source_url() {
    let source_poster = "https://private-addon.example.invalid/poster.jpg?token=secret";
    let mut film = movie("tt0000001");
    film["poster"] = json!(source_poster);
    let mut series = movie("tt1234567");
    series["type"] = json!("series");
    series["poster"] = json!(source_poster);
    series["state"]["video_id"] = json!("tt1234567:2:3");
    let mut opaque = movie("kitsu:42");
    opaque["poster"] = json!(source_poster);
    let f = fixture(vec![film, series, opaque], login()).await;
    let preview = staged_preview(&f.app).await;
    let (status, review) = review_selection(&f.app, &preview, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{review}");
    let rendered = review.to_string();
    assert!(!rendered.contains("poster") && !rendered.contains("metahub") && !rendered.contains("private-addon"), "{rendered}");
    let (status, result) = request(
        &f.app,
        "member-token-1",
        "POST",
        &format!("/api/profiles/1/imports/stremio/{}/apply", preview["preview_id"].as_str().unwrap()),
        json!({"confirm":true,"review_revision":review["review_revision"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let db = f.app.db.lock().unwrap();
    let poster = |table: &str, id: &str| -> Option<String> {
        db.query_row(&format!("SELECT poster FROM {table} WHERE profile_id=1 AND id=?1"), [id], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(poster("favorites", "tt0000001"), Some(public_poster("tt0000001")));
    assert_eq!(poster("favorites", "tt1234567"), Some(public_poster("tt1234567")));
    assert_eq!(poster("progress", "tt0000001"), Some(public_poster("tt0000001")));
    assert_eq!(poster("progress", "tt1234567:2:3"), Some(public_poster("tt1234567")));
    let leaked: i64 = db
        .query_row("SELECT (SELECT COUNT(*) FROM favorites WHERE poster LIKE '%private-addon%')+(SELECT COUNT(*) FROM progress WHERE poster LIKE '%private-addon%')", [], |r| r.get(0))
        .unwrap();
    assert_eq!(leaked, 0);
}

#[test]
fn canonical_poster_requires_a_strict_imdb_title() {
    assert_eq!(mapper::poster("tt0000001"), Some(public_poster("tt0000001")));
    assert_eq!(mapper::poster("tt123456789012"), Some(public_poster("tt123456789012")));
    for id in ["", "tt", "tt1234", "tt1234567890123", "kitsu:42", "tt1234567:1:2", "tt12345a7", "TT1234567", "tt1234567/../x"] {
        assert_eq!(mapper::poster(id), None, "{id}");
    }
}

#[tokio::test]
async fn startup_fills_missing_posters_only_for_import_owned_imdb_rows() {
    let app = crate::auth_integration_tests::fixture();
    let db = app.db.lock().unwrap();
    db.execute_batch(
        "INSERT INTO favorites(profile_id,id,type,name,poster) VALUES
            (1,'tt0000001','movie','Imported',NULL),
            (1,'tt0000002','series','Imported with art','https://images.metahub.space/poster/small/tt9999999/img'),
            (1,'kitsu:42','series','Imported opaque',NULL),
            (1,'tt0000003','movie','Manual',NULL);
         INSERT INTO progress(profile_id,type,id,name,poster,position,duration,updated_at,context,title_id) VALUES
            (1,'series','tt0000002:1:4','Imported episode',NULL,0,0,0,'{}','tt0000002'),
            (1,'movie','tt0000001','Imported movie',NULL,0,0,0,'{}','tt0000001'),
            (1,'movie','tt0000003','Manual movie',NULL,5,10,1,'{}','tt0000003');
         INSERT INTO stremio_import_receipts(profile_id,source_account,type,id,favorite,progress_timestamp) VALUES
            (1,'source','movie','tt0000001',1,1),
            (1,'source','series','tt0000002',1,0),
            (1,'source','series','tt0000002:1:4',0,0),
            (1,'source','series','kitsu:42',1,0);",
    )
    .unwrap();
    for _ in 0..2 {
        init(&db).unwrap();
    }
    let poster = |table: &str, id: &str| -> Option<String> {
        db.query_row(&format!("SELECT poster FROM {table} WHERE profile_id=1 AND id=?1"), [id], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(poster("favorites", "tt0000001"), Some(public_poster("tt0000001")));
    assert_eq!(poster("favorites", "tt0000002"), Some(public_poster("tt9999999")), "existing art is kept");
    assert_eq!(poster("favorites", "kitsu:42"), None);
    assert_eq!(poster("favorites", "tt0000003"), None, "rows the import does not own are untouched");
    assert_eq!(poster("progress", "tt0000002:1:4"), Some(public_poster("tt0000002")));
    assert_eq!(poster("progress", "tt0000001"), Some(public_poster("tt0000001")));
    assert_eq!(poster("progress", "tt0000003"), None);
}

#[tokio::test]
async fn imported_titles_get_the_full_details_card_through_owned_metadata_addons() {
    use crate::engine_v3::library::{hydration, hydration_tests};
    let source_poster = "https://private-addon.example.invalid/poster.jpg?token=secret";
    let mut series = movie("tt1234567");
    series["type"] = json!("series");
    series["poster"] = json!(source_poster);
    series["state"] = json!({});
    let mut film = movie("tt0000001");
    film["poster"] = json!(source_poster);
    let mut f = fixture(vec![series, film], login()).await;
    let addon = hydration_tests::metadata_addon(&mut f.app).await;
    let preview = staged_preview(&f.app).await;
    let (status, review) = review_selection(&f.app, &preview, json!([])).await;
    assert_eq!(status, StatusCode::OK, "{review}");
    let rendered = review.to_string();
    assert!(!rendered.contains("poster") && !rendered.contains("images.example"), "review keeps neutral icons: {rendered}");
    let (status, result) = request(
        &f.app,
        "member-token-1",
        "POST",
        &format!("/api/profiles/1/imports/stremio/{}/apply", preview["preview_id"].as_str().unwrap()),
        json!({"confirm":true,"review_revision":review["review_revision"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert!(hydration::running(&f.app, 1) || addon.calls.load(Ordering::SeqCst) > 0, "apply starts filling at once");
    let (status, progress) = request(&f.app, "member-token-1", "GET", "/api/profiles/1/library/details", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{progress}");
    assert!(progress["running"] == true || progress == json!({"running":false,"done":2,"filled":2,"total":2}), "{progress}");
    hydration::settled(&f.app, 1).await;
    let (_, progress) = request(&f.app, "member-token-1", "GET", "/api/profiles/1/library/details", Value::Null).await;
    assert_eq!(progress, json!({"running":false,"done":2,"filled":2,"total":2}), "both imported titles were looked up and filled");
    {
        let db = f.app.db.lock().unwrap();
        let stored = |id: &str| -> Value {
            serde_json::from_str(&db.query_row("SELECT context FROM favorites WHERE profile_id=1 AND id=?1", [id], |r| r.get::<_, String>(0)).unwrap()).unwrap()
        };
        let show = stored("tt1234567");
        assert_eq!(show["identity"]["id"], "tt1234567");
        assert_eq!(show["description"], "Full description of tt1234567");
        assert_eq!(show["metadata"]["year"], 2019);
        assert_eq!(show["landscape"], "https://images.example/tt1234567/background.jpg");
        assert_eq!(show["poster"], public_poster("tt1234567"), "the canonical poster stays");
        assert_eq!(stored("tt0000001")["metadata"]["genres"], json!(["Drama", "Mystery"]));
        let leaked: i64 = db
            .query_row("SELECT COUNT(*) FROM favorites WHERE poster LIKE '%private-addon%' OR context LIKE '%private-addon%' OR context LIKE '%synthetic-token%'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(leaked, 0, "Stremio's own artwork and tokens are never stored");
    }
    f.app.verified_cards.lock().unwrap().clear();
    let (status, page) = request(&f.app, "member-token-1", "GET", "/api/profiles/1/library", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let listed = page["cards"].as_array().unwrap().iter().find(|c| c["identity"]["id"] == "tt1234567").unwrap();
    assert_eq!(listed["description"], "Full description of tt1234567");
    assert_eq!(listed["metadata"]["rating"], 8.4);
    assert_eq!(listed["logo"], "https://images.example/tt1234567/logo.png");
}

#[tokio::test]
async fn imported_continue_watching_opens_cinemeta_metadata_without_a_simkl_link() {
    let mut series = movie("tt13293588");
    series["type"] = json!("series");
    series["name"] = json!("Mushoku Tensei");
    series["state"]["video_id"] = json!("tt13293588:3:4");
    let mut f = fixture(vec![series], login()).await;
    f.app.addons.allow_test_loopback = true;
    f.app.simkl = Arc::new(crate::simkl::Service::fixture("http://127.0.0.1:1"));
    let requested = Arc::new(Mutex::new(Vec::new()));
    let seen = requested.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let addon = crate::test_support::spawn(async move {
        let meta = get(move |Path(id): Path<String>| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(id);
                Json(json!({"meta":{"id":"tt13293588","type":"series",
                    "name":"Mushoku Tensei: Jobless Reincarnation",
                    "description":"Cinemeta description",
                    "videos":[{"id":"tt13293588:3:4","season":3,"episode":4,"name":"Episode 4"}]}}))
            }
        });
        axum::serve(
            listener,
            Router::new()
                .route("/meta/series/:id", meta)
                .route("/", axum::routing::any(|| async { StatusCode::OK })),
        )
        .await
        .unwrap();
    });
    crate::test_support::send_port_probe(address).await;
    let manifest = json!({"id":"cinemeta","name":"Cinemeta","resources":["meta"],"types":["movie","series"]});
    f.app.db.lock().unwrap().execute(
        "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(101,'Cinemeta',?1,?2,1)",
        params![format!("http://{address}/manifest.json"), manifest.to_string()],
    ).unwrap();
    crate::test_support::encrypt_fixture_sources(&f.app);
    let (status, integration) = request(&f.app, "member-token-1", "GET", "/api/profiles/1/integrations", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{integration}");
    assert_eq!(integration["configuration"]["browsing_plugin"], "stremio", "{integration}");
    assert_eq!(f.app.db.lock().unwrap().query_row(
        "SELECT COUNT(*) FROM simkl_links WHERE profile_id=1 AND credential IS NOT NULL", [], |r| r.get::<_, i64>(0)).unwrap(), 0,
        "the fixture profile has no Simkl link");
    assert_eq!(f.app.db.lock().unwrap().query_row(
        "SELECT COUNT(*) FROM engine_verified_lookup_bindings WHERE profile_id=1", [], |r| r.get::<_, i64>(0)).unwrap(), 0,
        "nothing has bound this profile's lookups to a metadata origin yet");

    let preview = get_preview(&f.app).await;
    let (status, applied) = apply_preview(&f.app, &preview).await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let (status, queue) = request(&f.app, "member-token-1", "GET", "/api/profiles/1/continue", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{queue}");
    let card = queue["entries"].as_array().unwrap().iter()
        .find(|entry| entry["card"]["identity"]["id"] == "tt13293588:3:4")
        .unwrap_or_else(|| panic!("the import did not create the episode card: {queue}"));
    assert_eq!(card["card"]["provider_id"], "addon:101");
    assert_eq!(card["card"]["metadata_origin"]["provider_id"], "stremio");

    for path in ["/api/meta/series/tt13293588", "/api/meta/series/tt13293588:3:4"] {
        let (status, detail) = request(&f.app, "member-token-1", "GET", path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{path}: {detail}");
        assert_eq!(detail["item"]["identity"]["id"], "tt13293588", "{path}: {detail}");
        assert_eq!(detail["item"]["description"], "Cinemeta description", "{path}: {detail}");
        assert_eq!(detail["item"]["metadata_origin"]["provider_id"], "stremio", "{path}: {detail}");
        assert_eq!(detail["item"]["metadata_origin"]["connection_id"], "addon:101", "{path}: {detail}");
        assert_eq!(detail["episodes"][0]["identity"]["id"], "tt13293588:3:4", "{path}: {detail}");
    }
    let requested = requested.lock().unwrap();
    assert!(!requested.is_empty(), "the metadata add-on was never asked");
    assert!(requested.iter().all(|id| id == "tt13293588.json"), "{requested:?}");
    addon.abort();
}

#[tokio::test]
async fn imported_continue_watching_entries_carry_the_addon_origin() {
    let mut series = movie("tt13293588");
    series["type"] = json!("series");
    series["name"] = json!("Mushoku Tensei");
    series["state"]["video_id"] = json!("tt13293588:3:4");
    let mut f = fixture(vec![series], login()).await;
    f.app.addons.allow_test_loopback = true;
    f.app.simkl = Arc::new(crate::simkl::Service::fixture("http://127.0.0.1:1"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let addon = crate::test_support::spawn(async move {
        let meta = get(|Path(id): Path<String>| async move {
            axum::Json(json!({"meta":{"id":id.trim_end_matches(".json"),"type":"series",
                "name":"Mushoku Tensei: Jobless Reincarnation",
                "videos":[{"id":"tt13293588:3:4","season":3,"episode":4,"name":"Episode 4",
                    "released":"2024-04-01T00:00:00Z"}]}}))
        });
        let streams = get(|| async {
            axum::Json(json!({"streams":[{"url":"http://fixture.invalid/imported.mp4","name":"Imported fixture"}]}))
        });
        axum::serve(
            listener,
            Router::new()
                .route("/meta/series/:id", meta)
                .route("/stream/series/:id", streams)
                .route("/", axum::routing::any(|| async { StatusCode::OK })),
        )
        .await
        .unwrap();
    });
    crate::test_support::send_port_probe(address).await;
    let manifest = json!({"id":"cinemeta","name":"Cinemeta","resources":["meta","stream"],"types":["movie","series"]});
    f.app.db.lock().unwrap().execute(
        "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(101,'Cinemeta',?1,?2,1)",
        params![format!("http://{address}/manifest.json"), manifest.to_string()],
    ).unwrap();
    crate::test_support::encrypt_fixture_sources(&f.app);
    assert_eq!(f.app.db.lock().unwrap().query_row(
        "SELECT COUNT(*) FROM simkl_links WHERE profile_id=1 AND credential IS NOT NULL", [], |r| r.get::<_, i64>(0)).unwrap(), 0,
        "the fixture profile has no Simkl link");

    let preview = get_preview(&f.app).await;
    let (status, applied) = apply_preview(&f.app, &preview).await;
    assert_eq!(status, StatusCode::OK, "{applied}");

    let entry = |page: &Value| -> Value {
        page["entries"].as_array().unwrap().iter()
            .find(|entry| entry["card"]["identity"]["id"] == "tt13293588:3:4")
            .cloned()
            .unwrap_or_else(|| panic!("the import did not create the episode card: {page}"))
    };
    let (status, page) = request(&f.app, "member-token-1", "GET", "/api/profiles/1/continue", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let resumed = entry(&page);
    let (status, bootstrap) = request(&f.app, "member-token-1", "GET", "/api/bootstrap", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{bootstrap}");
    let bootstrapped = entry(&bootstrap["continuation"]);
    for (path, entry) in [("/continue", &resumed), ("/bootstrap", &bootstrapped)] {
        assert_eq!(entry["card"]["metadata_origin"]["provider_id"], "stremio", "{path}: {entry}");
        assert_eq!(entry["card"]["metadata_origin"]["connection_id"], "addon:101", "{path}: {entry}");
        assert_eq!(entry["card"]["provider_id"], "addon:101", "{path}: {entry}");
        assert_eq!(entry["card"]["parent_identity"]["id"], "tt13293588", "{path}: {entry}");
    }
    let origin = resumed["card"]["metadata_origin"].clone();
    let card = resumed["card"].clone();

    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("metadata_origin", &origin.to_string());
    let (status, detail) = request(&f.app, "member-token-1", "GET",
        &format!("/api/meta/series/tt13293588?{}", query.finish()), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["item"]["metadata_origin"], origin, "{detail}");

    let source = json!({"type":"series","id":card["identity"]["id"],"series_id":"tt13293588",
        "season":card["identity"]["episode"]["season"],"episode":card["identity"]["episode"]["episode"],
        "metadata_origin":origin,"card":card});
    let (status, job) = request(&f.app, "member-token-1", "POST", "/api/streams", source).await;
    assert_eq!(status, StatusCode::OK, "{job}");
    addon.abort();
}


#[tokio::test]
async fn tracking_addon_review_surfaces_capability_and_import_never_grants_consent() {
    use base64::Engine;
    let mut f = fixture(vec![movie("tt0000001")], login()).await;
    let vault = Arc::new(crate::secret_store::Vault::from_json(&json!({"active":"fixture","keys":{"fixture":base64::engine::general_purpose::STANDARD.encode([7u8;32])}}).to_string()).unwrap());
    f.app.secret_vault = Some(vault.clone());
    f.app.addons.vault = Some(vault);
    f.app.addons.allow_test_loopback = true;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/tracker/manifest.json",
        listener.local_addr().unwrap()
    );
    let upstream = crate::test_support::spawn(async move {
        axum::serve(listener, Router::new().route("/tracker/manifest.json", get(|| async {
            Json(json!({
                "id": "com.example.tracker",
                "name": "Tracking addon",
                "version": "1",
                "types": ["movie"],
                "resources": [
                    {"name": "player", "types": ["movie"], "idPrefixes": ["tt"]},
                    {"name": "library", "types": ["movie", "series"], "idPrefixes": ["tt"]}
                ]
            }))
        }))).await.unwrap();
    });
    *f.addon_response.lock().unwrap() = json!({"addons":[{
        "manifest": {"id":"com.example.tracker","name":"Tracking addon","resources":["player","library"]},
        "transportUrl": url
    }]});
    let preview = staged_preview(&f.app).await;
    assert_eq!(preview["addons"][0]["tracking"], true, "{preview}");
    assert_eq!(preview["addons"][0]["tracking_events"], json!(["player", "library"]));
    assert!(preview["addons"][0]["resources"].as_array().unwrap().contains(&json!("player")));
    let (status, review) =
        review_selection(&f.app, &preview, json!([preview["addons"][0]["item_id"]])).await;
    assert_eq!(status, StatusCode::OK, "{review}");
    assert_eq!(review["addons_tracking"], 1, "{review}");
    let rows = review["review_items"].as_array().unwrap();
    let path = format!(
        "/api/profiles/1/imports/stremio/{}/apply",
        preview["preview_id"].as_str().unwrap()
    );
    let (status, result) = request(
        &f.app,
        "member-token-1",
        "POST",
        &path,
        json!({"confirm":true,"review_revision":review["review_revision"],"excluded_items":[rows[0]["item_id"]]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["addons_added"], 1);
    {
        let db = f.app.db.lock().unwrap();
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM addon_tracking_consents", [], |r| r.get::<_, i64>(0)).unwrap(),
            0,
            "import never grants watch-activity consent"
        );
    }
    let (status, listed) = request(&f.app, "member-token-1", "GET", "/api/addons", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["items"][0]["tracking"]["tracking"], true);
    assert_eq!(listed["items"][0]["tracking"]["state"], "not_sharing");
    upstream.abort();
}

#[tokio::test]
async fn an_imported_short_open_keeps_a_finished_title_finished() {
    use viptv_engine::playback::PlaybackRecord;
    let later = json!("2025-01-01T01:00:00.123Z");
    let scoped = |id: &str| {
        let record: PlaybackRecord = serde_json::from_value(json!({"identity":{"id":id,"kind":"movie","ids":[]},"parent_identity":null,"provider_id":"stremio","title":"Local","poster":null,"landscape":null,"position_millis":100000,"duration_millis":100000,"updated_at_millis":TIME*1000,"completed_at_millis":TIME*1000})).unwrap();
        let mut value = serde_json::to_value(record).unwrap();
        value["_current_completed"] = json!(true);
        value.to_string()
    };
    let cases = [
        ("tt0000001", "progress", 1, 100_000, false, false),
        ("tt0000002", "progress", 4_999, 100_000, false, false),
        ("tt0000003", "progress", 4_999, 100_000, true, false),
        ("tt0000004", "imported", 4_999, 100_000, true, false),
        ("tt0000005", "scoped", 4_999, 100_000, false, false),
        ("tt0000006", "progress", 5_000, 100_000, false, true),
        ("tt0000007", "scoped", 5_000, 100_000, false, true),
        ("tt0000008", "unfinished", 1, 100_000, false, true),
    ];
    let items = cases
        .iter()
        .map(|(id, _, offset, duration, watched, _)| {
            let mut item = movie(id);
            item["state"] = json!({"lastWatched":later,"timeOffset":offset,"duration":duration,"timesWatched":u8::from(*watched)});
            item
        })
        .collect();
    let f = fixture(items, login()).await;
    let read = |id: &str| -> Option<(f64, i64)> {
        f.app.db.lock().unwrap().query_row("SELECT position,updated_at FROM progress WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional().unwrap()
    };
    for (id, store, ..) in &cases {
        let db = f.app.db.lock().unwrap();
        if *store == "scoped" {
            db.execute("INSERT INTO engine_scoped_records(profile_id,record_kind,identity_scope,kind,identity_id,lookup_origin,lookup_id,lookup_identity,value,added_at_millis,updated_at_millis,verified) VALUES(1,'playback','shared','movie',?1,'fixture',?1,'{}',?2,NULL,?3,0)", params![id, scoped(id), TIME * 1000]).unwrap();
        } else {
            let position = if *store == "unfinished" { 50.0 } else { 100.0 };
            let context = if *store == "imported" { json!({"stremio_import_watched":true,"watched_override":true}) } else { json!({}) };
            db.execute("INSERT INTO progress(profile_id,type,id,name,position,duration,updated_at,context,title_id) VALUES(1,'movie',?1,'Local',?2,100,?3,?4,?1)", params![id, position, TIME, context.to_string()]).unwrap();
        }
        if *store == "imported" {
            db.execute("INSERT INTO stremio_import_receipts(profile_id,source_account,type,id,favorite,progress_timestamp,completion_version) VALUES(1,?1,'movie',?2,0,?3,1)", params![format!("{:x}", Sha256::digest(b"synthetic-source-account")), id, TIME]).unwrap();
        }
    }
    let preview = get_preview(&f.app).await;
    let (status, result) = apply_preview(&f.app, &preview).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let mut wrong = Vec::new();
    for (id, store, offset, _, watched, applied) in &cases {
        let kept = if *store == "scoped" { None } else { Some((if *store == "unfinished" { 50.0 } else { 100.0 }, TIME)) };
        let expected = if *applied { Some((f64::from(*offset) / 1000.0, TIME + 3600)) } else { kept };
        if read(id) != expected { wrong.push(format!("{id} {store} at {offset}, watched in Stremio={watched}: {:?} instead of {expected:?}", read(id))); }
    }
    assert!(wrong.is_empty(), "{preview}\n{result}\n{}", wrong.join("\n"));
}

fn finished_movie(timestamp: i64) -> [mapper::Candidate; 1] {
    [mapper::Candidate {
        kind: "movie".into(),
        id: "tt1234567".into(),
        title: "tt1234567".into(),
        name: "Movie".into(),
        favorite: false,
        progress: Some(mapper::Progress {
            position: 100.0,
            duration: 100.0,
            timestamp,
            context: json!({"stremio_import_watched":true,"watched_override":true}),
        }),
        season_ids: Default::default(),
    }]
}

fn movie_played_elsewhere(db: &rusqlite::Connection, position: u64, at: i64) {
    let origin = json!({"provider_id":"stremio","connection_id":"addon:1","incarnation":"0".repeat(32)});
    let identity = json!({"id":"tt1234567","kind":"movie","ids":[],"episode":null,"edition":null});
    let value = json!({"identity":identity,"metadata_origin":origin,"provider_id":"addon:1","title":"Movie","poster":null,"landscape":null,"position_millis":position,"duration_millis":100_000,"updated_at_millis":at * 1000,"completed_at_millis":null,"times_watched":0,"_current_completed":false});
    db.execute(
        "INSERT INTO engine_scoped_records(profile_id,record_kind,identity_scope,kind,identity_id,lookup_origin,lookup_id,lookup_identity,value,added_at_millis,updated_at_millis,verified) VALUES(1,'playback','shared','movie','tt1234567',?1,'tt1234567',?2,?3,NULL,?4,1)",
        params![origin.to_string(), identity.to_string(), value.to_string(), at * 1000],
    )
    .unwrap();
}

#[tokio::test]
async fn an_imported_finish_outlasts_a_later_short_open_in_the_other_store_but_no_rewatch() {
    let mut wrong = Vec::new();
    for (position, finished) in [(2_000, true), (50_000, false)] {
        let app = crate::auth_integration_tests::fixture();
        movie_played_elsewhere(&app.db.lock().unwrap(), position, TIME + 60);
        for (timestamp, finished) in [(TIME, finished), (TIME, finished), (TIME + 120, true)] {
            assert!(merge(&app.db.lock().unwrap(), 1, "source", &finished_movie(timestamp), Summary::default(), true).is_ok());
            let read = |list: &'static str| request(&app, "member-token-1", "GET", if list == "history" { "/api/profiles/1/history" } else { "/api/profiles/1/continue" }, Value::Null);
            let (history, page) = (read("history").await.1, read("continue").await.1);
            if (page["entries"] == json!([]), history[0]["resume_active"] == false) != (finished, finished) {
                wrong.push(format!("{position}, finish at {timestamp}: {history} {page}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
