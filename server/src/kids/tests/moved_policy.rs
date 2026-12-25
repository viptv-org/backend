use super::blocked_versions::{enter, set_block};
use super::release_ratings::{
    approve, forget, open, revision_of, second_kids, stack, stack_holding_the_film, stack_with_a_session_cache, HeldFilm,
    FILM, SEASON,
};
use super::*;

struct Asked {
    what: &'static str,
    method: &'static str,
    path: String,
    body: Value,
}

async fn episode_of(card: &Value) -> Value {
    let (a, task) = stack().await;
    let same = card_of(&catalog(&a, "series").await, SEASON);
    let mut episode = open(&a, &same).await["episodes"][0].clone();
    episode["metadata_origin"] = card["metadata_origin"].clone();
    task.abort();
    episode
}

fn first_requests(child: &str, card: &Value, episode: &Value) -> [Asked; 5] {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("metadata_origin", &card["metadata_origin"].to_string());
    query.append_pair("card", &card.to_string());
    let query = query.finish();
    let coordinates = &episode["identity"]["episode"];
    let search = json!({"type":"series","id":episode["identity"]["id"],"series_id":SEASON,"season":coordinates["season"],"episode":coordinates["episode"],
        "metadata_origin":episode["metadata_origin"],"card":episode,"only_addons":true});
    let read = |what, path| Asked { what, method: "GET", path, body: Value::Null };
    [
        read("Details", format!("/api/meta/series/{SEASON}?{query}")),
        read("Details v4", format!("/api/v4/profiles/{child}/detail/series/{SEASON}?{query}")),
        read("recommendations", format!("/api/v4/profiles/{child}/detail/series/{SEASON}/recommendations?{query}")),
        Asked { what: "source search", method: "POST", path: "/api/streams".into(), body: search },
        Asked { what: "save", method: "PUT", path: format!("/api/profiles/{child}/library"), body: json!({"card":card}) },
    ]
}

async fn ask(a: &App, asked: &Asked) -> (u16, Value) {
    let (status, body) = request(a, "member-token-1", asked.method, &asked.path, asked.body.clone()).await;
    (status.as_u16(), body["error_code"].clone())
}

#[tokio::test]
async fn the_first_request_for_a_title_is_answered_with_the_policy_it_moves() {
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for (max_age, allowed) in [(17, true), (12, false)] {
        for index in 0..5 {
            let (a, task) = stack().await;
            let card = card_of(&catalog(&a, "series").await, SEASON);
            let episode = episode_of(&card).await;
            let child = create_kids(&a, json!({"max_age":max_age})).await;
            let sibling = second_kids(&a).await;
            approve(&a, &sibling, &card).await;
            enter(&a, &child).await;
            assert_eq!(catalog_ids(&a, "series").await, vec![SEASON], "allowed by the season's own rating");
            let start = revision_of(&a, &child);
            let asked = &first_requests(&child, &card, &episode)[index];
            let (status, code) = ask(&a, asked).await;
            let moved = revision_of(&a, &child) - start;
            let listed = catalog_ids(&a, "series").await == vec![SEASON];
            results.push((max_age, asked.what, status, code == "profile_policy_changed", moved, listed));
            expected.push((max_age, asked.what, if allowed { 200 } else { 403 }, false, 1, allowed));
            task.abort();
        }
    }
    assert_eq!(
        results, expected,
        "highest age allowed, request, status, refused for the moved policy, how far the revision moved, listed afterwards"
    );
}

#[tokio::test]
async fn requests_after_a_moved_policy_are_answered_by_a_server_that_caches_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let (a, task) = stack_with_a_session_cache(dir.path()).await;
    let card = card_of(&catalog(&a, "series").await, SEASON);
    let episode = episode_of(&card).await;
    let child = create_kids(&a, json!({"max_age":17})).await;
    let sibling = second_kids(&a).await;
    approve(&a, &sibling, &card).await;
    enter(&a, &child).await;
    assert_eq!(catalog_ids(&a, "series").await, vec![SEASON]);
    let start = revision_of(&a, &child);
    let mut statuses = Vec::new();
    for asked in first_requests(&child, &card, &episode) {
        statuses.push((asked.what, ask(&a, &asked).await));
    }
    assert_eq!(
        statuses,
        ["Details", "Details v4", "recommendations", "source search", "save"].map(|what| (what, (200, Value::Null)))
    );
    assert_eq!(revision_of(&a, &child) - start, 1);
    task.abort();
}

#[tokio::test]
async fn a_read_that_runs_while_the_policy_moves_is_checked_against_the_new_one() {
    let mut results = Vec::new();
    for blocked in [false, true] {
        let held = Arc::new(HeldFilm { holding: Default::default(), asked: Default::default(), answers: tokio::sync::Semaphore::new(0) });
        let (a, task) = stack_holding_the_film(held.clone()).await;
        let season = card_of(&catalog(&a, "series").await, SEASON);
        let film = card_of(&catalog(&a, "movie").await, FILM);
        open(&a, &film).await;
        forget(&a, &film).await;
        held.holding.store(true, Ordering::SeqCst);
        let child = create_kids(&a, json!({"max_age":17})).await;
        let sibling = second_kids(&a).await;
        approve(&a, &sibling, &season).await;
        enter(&a, &child).await;
        let start = revision_of(&a, &child);
        let film_read = detail(&a, "movie", &film);
        let policy_move = async {
            held.asked.notified().await;
            if blocked {
                set_block(&a, &child, ("movie", FILM, true)).await;
            } else {
                detail(&a, "series", &season).await;
            }
            held.answers.add_permits(1);
            revision_of(&a, &child) - start
        };
        let both = async { tokio::join!(film_read, policy_move) };
        let ((status, body), moved) =
            tokio::time::timeout(std::time::Duration::from_secs(30), both).await.expect("the film is asked for once the read runs");
        results.push((blocked, status.as_u16(), body["error_code"] == "profile_policy_changed", moved));
        task.abort();
    }
    assert_eq!(
        results,
        [(false, 200, false, 1), (true, 403, false, 1)],
        "the film blocked meanwhile, status, refused for the moved policy, how far the revision moved"
    );
}
