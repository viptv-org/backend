use super::release_ratings::{
    approve, approve_named, forget, listed, named_stack, open, revision_of, second_kids, stack, Named, FILM, OTHER,
    SEASON, SHOW,
};
use super::*;

const FILM_IMDB: &str = "tt0371746";

async fn set_block(a: &App, profile: &str, (kind, id, blocked): (&str, &str, bool)) {
    let (status, body) = request(
        a,
        "member-token-1",
        "POST",
        &format!("/api/profiles/{profile}/blocked"),
        json!({"type":kind,"id":id,"blocked":blocked}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{id} blocked: {blocked}: {body}");
}

async fn blocks(a: &App, profile: &str) -> Vec<String> {
    let (status, body) = request(
        a,
        "member-token-1",
        "GET",
        &format!("/api/profiles/{profile}/blocked"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["items"].as_array().unwrap().iter().map(|item| item["id"].as_str().unwrap().to_owned()).collect()
}

async fn enter(a: &App, profile: &str) {
    switch(a, profile).await;
    unlock(a).await;
}

async fn searched(a: &App, id: &str) -> bool {
    let (status, body) = request(a, "member-token-1", "GET", "/api/search?query=Season", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["complete"], true, "{body}");
    body["rows"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| row["cards"].as_array().unwrap())
        .any(|card| card["identity"]["id"] == id)
}

async fn source(a: &App, episode: &Value) -> Result<String, StatusCode> {
    let coordinates = &episode["identity"]["episode"];
    let (status, job) = request(
        a,
        "member-token-1",
        "POST",
        "/api/streams",
        json!({"type":"series","id":episode["identity"]["id"],"series_id":SEASON,"season":coordinates["season"],"episode":coordinates["episode"],
            "metadata_origin":episode["metadata_origin"],"card":episode,"only_addons":true}),
    )
    .await;
    if status != StatusCode::OK {
        return Err(status);
    }
    let poll = format!("/api/streams/{}", job["id"].as_str().unwrap());
    let found = crate::test_support::eventually("the source search finishes", async || {
        let (status, found) = request(a, "member-token-1", "GET", &poll, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        (found["done"] == true).then_some(found)
    })
    .await;
    let id = found["events"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|event| event["streams"].as_array().into_iter().flatten())
        .next()
        .unwrap_or_else(|| panic!("the add-on's source: {found}"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    Ok(id)
}

async fn play(a: &App, source: &str) -> StatusCode {
    let (status, playback) = request(
        a,
        "member-token-1",
        "POST",
        "/api/playback",
        json!({"request_id":uuid::Uuid::new_v4().to_string(),"stream_id":source,"position":0,
            "client":{"platform":"android","can_play_direct":true,"max_width":1920,"max_height":1080,"video_codecs":["h264"],"audio_codecs":["aac"]}}),
    )
    .await;
    if status == StatusCode::ACCEPTED {
        let path = format!("/api/playback/{}", playback["id"].as_str().unwrap());
        let (stopped, body) = request(a, "member-token-1", "DELETE", &path, Value::Null).await;
        assert!(stopped.is_success(), "{body}");
    }
    status
}

struct Season {
    card: Value,
    episode: Value,
    sibling: String,
    own_document: bool,
}

impl Season {
    async fn read(&self, a: &App) {
        if self.own_document {
            approve(a, &self.sibling, &self.card).await;
        }
    }

    async fn served(&self, a: &App) -> Vec<String> {
        let mut served = Vec::new();
        self.read(a).await;
        if catalog_ids(a, "series").await == vec![SEASON] {
            served.push("listed".to_owned());
        }
        self.read(a).await;
        if searched(a, SEASON).await {
            served.push("searched".to_owned());
        }
        self.read(a).await;
        match detail(a, "series", &self.card).await.0 {
            StatusCode::OK => served.push("opened".to_owned()),
            StatusCode::FORBIDDEN => {}
            status => served.push(format!("opened: {status}")),
        }
        self.read(a).await;
        match source(a, &self.episode).await {
            Ok(source) => served.push(match play(a, &source).await {
                StatusCode::ACCEPTED => "played".to_owned(),
                status => format!("played: {status}"),
            }),
            Err(StatusCode::FORBIDDEN) => {}
            Err(status) => served.push(format!("sources: {status}")),
        }
        served
    }
}

#[tokio::test]
async fn a_block_of_the_show_or_the_season_covers_every_version_until_either_is_unblocked() {
    let everywhere = ["listed", "searched", "opened", "played"].map(str::to_owned).to_vec();
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for approved in [false, true] {
        for own_document in [false, true] {
            let (a, task) = stack().await;
            let card = card_of(&catalog(&a, "series").await, SEASON);
            let episode = open(&a, &card).await["episodes"][0].clone();
            let child = create_kids(&a, json!({"max_age":if approved { 12 } else { 17 }})).await;
            let sibling = second_kids(&a).await;
            if approved {
                approve(&a, &child, &card).await;
                open(&a, &card).await;
            }
            let season = Season { card, episode, sibling, own_document };
            enter(&a, &child).await;
            for (step, change, shown) in [
                ("nothing blocked", None, true),
                ("show blocked", Some((SHOW, true)), false),
                ("unblocked from the season", Some((SEASON, false)), true),
                ("show blocked again", Some((SHOW, true)), false),
                ("unblocked from the show", Some((SHOW, false)), true),
                ("season blocked", Some((SEASON, true)), false),
                ("season unblocked", Some((SEASON, false)), true),
            ] {
                if let Some((id, blocked)) = change {
                    set_block(&a, &child, ("series", id, blocked)).await;
                }
                let case = format!("approved: {approved}, the season's own document read last: {own_document}, {step}");
                results.push((case.clone(), season.served(&a).await));
                expected.push((case, if shown { everywhere.clone() } else { Vec::new() }));
            }
            task.abort();
        }
    }
    assert_eq!(results, expected, "where the kids profile still gets the season");
}

#[tokio::test]
async fn a_source_found_before_the_block_no_longer_plays() {
    let (a, task) = stack().await;
    let card = card_of(&catalog(&a, "series").await, SEASON);
    let episode = open(&a, &card).await["episodes"][0].clone();
    let child = create_kids(&a, json!({"max_age":17})).await;
    enter(&a, &child).await;
    let found = source(&a, &episode).await.unwrap();
    set_block(&a, &child, ("series", SHOW, true)).await;
    assert_eq!(play(&a, &found).await, StatusCode::FORBIDDEN);
    task.abort();
}

#[tokio::test]
async fn a_block_of_the_show_stays_with_its_profile() {
    let (a, task) = stack().await;
    let card = card_of(&catalog(&a, "series").await, SEASON);
    open(&a, &card).await;
    let child = create_kids(&a, json!({"max_age":17})).await;
    let sibling = second_kids(&a).await;
    approve(&a, &sibling, &card).await;
    set_block(&a, &child, ("series", SHOW, true)).await;
    assert_eq!(catalog_ids(&a, "series").await, vec![SEASON], "a profile without limits");
    open(&a, &card).await;
    assert!(listed(&a, &sibling).await, "a kids profile without the block");
    assert!(!listed(&a, &child).await, "the profile with the block");
    task.abort();
}

#[tokio::test]
async fn a_block_covers_the_versions_of_one_title_and_not_another_title_under_the_same_id() {
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for (versions, blocked, hidden, left) in [
        (vec![Some(FILM_IMDB)], FILM_IMDB, true, vec![]),
        (vec![Some(FILM_IMDB), None], FILM_IMDB, true, vec![]),
        (vec![None, Some(FILM_IMDB)], FILM_IMDB, true, vec![]),
        (vec![Some(FILM_IMDB), None], FILM, true, vec![]),
        (vec![None], FILM_IMDB, false, vec![FILM_IMDB]),
        (vec![Some(OTHER), Some(FILM_IMDB)], OTHER, false, vec![OTHER]),
        (vec![Some(OTHER), None, Some(FILM_IMDB)], OTHER, false, vec![OTHER]),
    ] {
        let case = format!("documents naming {versions:?}, blocked {blocked}");
        let named = Named::default();
        let (a, task) = named_stack(named.clone()).await;
        let card = card_of(&catalog(&a, "movie").await, FILM);
        let child = create_kids(&a, json!({})).await;
        let sibling = second_kids(&a).await;
        for imdb in versions {
            approve_named(&a, &named, imdb, &sibling, &card).await;
        }
        enter(&a, &child).await;
        let before = catalog_ids(&a, "movie").await.len();
        set_block(&a, &child, ("movie", blocked, true)).await;
        let listed = catalog_ids(&a, "movie").await.len();
        let opened = detail(&a, "movie", &card).await.0;
        set_block(&a, &child, ("movie", FILM, false)).await;
        results.push((case.clone(), before, listed, opened.as_u16(), blocks(&a, &child).await, catalog_ids(&a, "movie").await.len()));
        expected.push((
            case,
            1,
            usize::from(!hidden),
            if hidden { 403 } else { 200 },
            left.into_iter().map(str::to_owned).collect::<Vec<_>>(),
            1,
        ));
        task.abort();
    }
    assert_eq!(results, expected, "listed before, listed, opened, blocks left after unblocking the film, listed then");
}

#[tokio::test]
async fn a_blocked_title_named_for_the_first_time_moves_the_policy_revision_once() {
    let named = Named::default();
    let (a, task) = named_stack(named.clone()).await;
    let card = card_of(&catalog(&a, "movie").await, FILM);
    let child = create_kids(&a, json!({})).await;
    let sibling = second_kids(&a).await;
    approve_named(&a, &named, None, &sibling, &card).await;
    set_block(&a, &child, ("movie", FILM_IMDB, true)).await;
    assert!(film_listed(&a, &child).await, "no document names the blocked film yet");
    let start = revision_of(&a, &child);
    let mut history = Vec::new();
    for imdb in [Some(FILM_IMDB), None, Some(FILM_IMDB)] {
        *named.lock().unwrap() = imdb;
        forget(&a, &card).await;
        open(&a, &card).await;
        history.push((film_listed(&a, &child).await, revision_of(&a, &child) - start));
    }
    assert_eq!(history, vec![(false, 1); 3], "listed, and how far the policy revision moved");
    task.abort();
}

async fn film_listed(a: &App, profile: &str) -> bool {
    enter(a, profile).await;
    let listed = catalog_ids(a, "movie").await == vec![FILM];
    assert_eq!(leave(a, None).await.0, StatusCode::OK);
    listed
}

#[tokio::test]
async fn a_block_outlives_the_pruning_of_older_documents() {
    let named = Named::default();
    let (a, task) = named_stack(named.clone()).await;
    let card = card_of(&catalog(&a, "movie").await, FILM);
    let child = create_kids(&a, json!({})).await;
    let sibling = second_kids(&a).await;
    for imdb in [Some(FILM_IMDB), None] {
        approve_named(&a, &named, imdb, &sibling, &card).await;
    }
    set_block(&a, &child, ("movie", FILM_IMDB, true)).await;
    {
        let db = a.db.lock().unwrap();
        db.execute("DELETE FROM kids_origin_approvals", []).unwrap();
        db.execute("UPDATE kids_origin_media SET updated_at=updated_at+2000000 WHERE current=1", []).unwrap();
        db.execute("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10000) INSERT INTO kids_origin_media(account_id,origin,kind,lookup_id,policy_key,parent_key,card,age,conflict,updated_at) SELECT 1,'filler','movie',i,i,i,'{}',10,0,?1+1000000 FROM n", [util::now()]).unwrap();
    }
    open(&a, &card_of(&catalog(&a, "series").await, SEASON)).await;
    let versions: i64 = a
        .db
        .lock()
        .unwrap()
        .query_row("SELECT count(*) FROM kids_origin_media WHERE lookup_id=?1", [FILM], |r| r.get(0))
        .unwrap();
    assert_eq!((versions, film_listed(&a, &child).await), (2, false), "stored versions of the blocked film, listed");
    task.abort();
}

#[tokio::test]
async fn saved_and_unscoped_entries_of_a_season_follow_the_block_of_its_show() {
    let (a, task) = stack().await;
    let card = card_of(&catalog(&a, "series").await, SEASON);
    open(&a, &card).await;
    let film = card_of(&catalog(&a, "movie").await, FILM);
    open(&a, &film).await;
    let child = create_kids(&a, json!({"max_age":17})).await;
    for (kind, id) in [("series", SEASON), ("movie", FILM)] {
        a.db.lock()
            .unwrap()
            .execute(
                "INSERT INTO favorites(profile_id,id,type,name) VALUES(?1,?2,?3,?2)",
                params![child, id, kind],
            )
            .unwrap();
    }
    enter(&a, &child).await;
    let mut history = vec![saved(&a, &child).await];
    for (id, blocked) in [(SHOW, true), (SEASON, false)] {
        set_block(&a, &child, ("series", id, blocked)).await;
        history.push(saved(&a, &child).await);
    }
    assert_eq!(history, vec![vec![FILM, SEASON], vec![FILM], vec![FILM, SEASON]]);
    task.abort();
}

async fn saved(a: &App, profile: &str) -> Vec<String> {
    let (status, page) = request(
        a,
        "member-token-1",
        "GET",
        &format!("/api/profiles/{profile}/favorites/page"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    page["items"].as_array().unwrap().iter().map(|item| item["id"].as_str().unwrap().to_owned()).collect()
}
