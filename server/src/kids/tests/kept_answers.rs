use super::blocked_versions::enter;
use super::release_ratings::{open, stack_with_a_session_cache, FILM, SEASON};
use super::*;
use axum::{
    body::{to_bytes, Body},
    http::{header, Request},
};
use tower::ServiceExt;

const CHILD: &str = "member-token-1";
const PARENT: &str = "parent-token";

struct Page {
    name: &'static str,
    path: String,
    lists_the_season: bool,
    kept_by_the_app: bool,
    while_blocked: u16,
}

#[derive(Debug, PartialEq)]
struct Answer {
    status: u16,
    film: bool,
    season: bool,
}

async fn read(a: &App, token: &str, path: &str, known: Option<&str>) -> (Answer, Option<String>) {
    let mut asked = Request::builder().uri(path).header("authorization", format!("Bearer {token}"));
    if let Some(etag) = known {
        asked = asked.header(header::IF_NONE_MATCH, etag);
    }
    let response = router(a.clone()).oneshot(asked.body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status().as_u16();
    let etag = response.headers().get(header::ETAG).map(|etag| etag.to_str().unwrap().to_owned());
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap();
    let body = String::from_utf8(bytes.to_vec()).unwrap();
    let names = |id: &str| status == 200 && body.contains(&format!("\"{id}\""));
    (Answer { status, film: names(FILM), season: names(SEASON) }, etag)
}

fn pages(child: &str, film: &Value) -> Vec<Page> {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("metadata_origin", &film["metadata_origin"].to_string());
    query.append_pair("card", &film.to_string());
    let page = |name, path: String, lists_the_season, kept_by_the_app, while_blocked| Page {
        name,
        path: format!("/api/v4/profiles/{child}/{path}"),
        lists_the_season,
        kept_by_the_app,
        while_blocked,
    };
    vec![
        page("home", "home/rows".into(), true, true, 200),
        page("saved list", "library".into(), true, true, 200),
        page("history", "history".into(), true, true, 200),
        page("browse", "browse?type=movie&catalog=films&addon_id=16".into(), false, false, 200),
        page("details", format!("detail/movie/{FILM}?{}", query.finish()), false, true, 403),
    ]
}

async fn block(a: &App, token: &str, child: &str, blocked: bool) {
    let path = format!("/api/profiles/{child}/blocked");
    let (status, body) = request(a, token, "POST", &path, json!({"type":"movie","id":FILM,"blocked":blocked})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

async fn save(a: &App, token: &str, profile: &str, card: &Value) {
    let (status, body) = request(a, token, "PUT", &format!("/api/profiles/{profile}/library"), json!({"card":card})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn every_page_follows_a_block_whether_or_not_the_app_kept_the_last_answer() {
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for blocked_from in [CHILD, PARENT] {
        let dir = tempfile::tempdir().unwrap();
        let (a, task) = stack_with_a_session_cache(dir.path()).await;
        a.db.lock()
            .unwrap()
            .execute(
                "INSERT INTO auth_sessions(id,account_id,access_hash,refresh_hash,csrf_hash,kind,device_name,access_expires,refresh_expires,created_at,profile_id)
                 VALUES('s9',1,?1,'refresh9','unused','browser','test',?2,?2,0,1)",
                params![crate::auth::hash(PARENT), util::now() + 3600],
            )
            .unwrap();
        let film = card_of(&catalog(&a, "movie").await, FILM);
        let season = card_of(&catalog(&a, "series").await, SEASON);
        open(&a, &film).await;
        open(&a, &season).await;
        save(&a, PARENT, "1", &film).await;
        let own_path = "/api/v4/profiles/1/library";
        let child = create_kids(&a, json!({"max_age":17})).await;
        let (status, body) = request(&a, PARENT, "POST", "/api/parent/unlock", json!({"pin":"7248"})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        enter(&a, &child).await;
        for (card, kind) in [(&film, "movie"), (&season, "series")] {
            save(&a, CHILD, &child, card).await;
            let id = if kind == "movie" { FILM.to_owned() } else { format!("{SEASON}:1") };
            a.db.lock()
                .unwrap()
                .execute(
                    "INSERT INTO progress(profile_id,id,type,name,position,duration,updated_at,context)VALUES(?1,?2,?3,'Watched',600,6000,?4,?5)",
                    params![child, id, kind, util::now(), json!({"series_id":SEASON,"season":1,"episode":1}).to_string()],
                )
                .unwrap();
        }
        let (own, own_etag) = read(&a, PARENT, own_path, None).await;
        assert_eq!(own, Answer { status: 200, film: true, season: false });
        let pages = pages(&child, &film);
        let mut kept = Vec::new();
        for page in &pages {
            let (first, etag) = read(&a, CHILD, &page.path, None).await;
            let (again, _) = read(&a, CHILD, &page.path, etag.as_deref()).await;
            assert_eq!(etag.is_some(), page.kept_by_the_app, "{}", page.name);
            results.push((blocked_from, page.name, "before", first));
            expected.push((blocked_from, page.name, "before", Answer { status: 200, film: true, season: page.lists_the_season }));
            results.push((blocked_from, page.name, "unchanged", again));
            expected.push((
                blocked_from,
                page.name,
                "unchanged",
                if page.kept_by_the_app {
                    Answer { status: 304, film: false, season: false }
                } else {
                    Answer { status: 200, film: true, season: page.lists_the_season }
                },
            ));
            kept.push(etag);
        }
        block(&a, blocked_from, &child, true).await;
        for (page, etag) in pages.iter().zip(&kept) {
            for (what, known) in [("blocked, kept answer", etag.as_deref()), ("blocked, no answer kept", None)] {
                results.push((blocked_from, page.name, what, read(&a, CHILD, &page.path, known).await.0));
                let season = page.lists_the_season && page.while_blocked == 200;
                expected.push((blocked_from, page.name, what, Answer { status: page.while_blocked, film: false, season }));
            }
        }
        let own_after = read(&a, PARENT, own_path, own_etag.as_deref()).await.0;
        results.push((blocked_from, "saved list of the profile without limits", "unchanged", own_after));
        expected.push((
            blocked_from,
            "saved list of the profile without limits",
            "unchanged",
            Answer { status: 304, film: false, season: false },
        ));
        block(&a, blocked_from, &child, false).await;
        for page in &pages {
            results.push((blocked_from, page.name, "unblocked", read(&a, CHILD, &page.path, None).await.0));
            expected.push((blocked_from, page.name, "unblocked", Answer { status: 200, film: true, season: page.lists_the_season }));
        }
        task.abort();
    }
    let wrong: Vec<_> = results.iter().zip(&expected).filter(|(result, expected)| result != expected).collect();
    assert!(wrong.is_empty(), "result and expectation: {wrong:#?}");
}
