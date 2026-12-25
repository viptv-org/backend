use super::blocked_versions::{blocks, enter, find_source, play, saved, set_block, settled_detail, show_card};
use super::release_ratings::{
    approve, forget, open, revision_of, second_kids, two_catalogs, Named, FILM, FILM_ELSEWHERE, FILM_IMDB, OTHER_FILM, SEASON,
    SHOW, SHOW_ELSEWHERE,
};
use super::*;

const SAME_FILM: [&str; 3] = [FILM, FILM_IMDB, FILM_ELSEWHERE];
const FILMS: [&str; 4] = [FILM, FILM_IMDB, FILM_ELSEWHERE, OTHER_FILM];

fn naming(imdb: Option<&'static str>) -> Named {
    Arc::new(std::sync::Mutex::new(imdb))
}

fn id_of(card: &Value) -> String {
    card["identity"]["id"].as_str().unwrap().to_owned()
}

async fn cards(a: &App, kind: &str) -> Vec<Value> {
    let mut cards = Vec::new();
    for addon in [16, 17] {
        let path = format!("/api/discover?type={kind}&addon_id={addon}");
        let (status, page) = request(a, "member-token-1", "GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        cards.extend(page["cards"].as_array().unwrap().iter().cloned());
    }
    cards
}

async fn listed(a: &App) -> Vec<String> {
    cards(a, "movie").await.iter().map(id_of).collect()
}

async fn listed_for(a: &App, profile: &str) -> Vec<String> {
    enter(a, profile).await;
    let listed = listed(a).await;
    assert_eq!(leave(a, None).await.0, StatusCode::OK);
    listed
}

async fn searched(a: &App) -> Vec<String> {
    let (status, body) = request(a, "member-token-1", "GET", "/api/search?query=Film", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["complete"], true, "{body}");
    body["rows"].as_array().unwrap().iter().flat_map(|row| row["cards"].as_array().unwrap()).map(id_of).collect()
}

async fn played(a: &App, film: &Value) -> StatusCode {
    let wanted = json!({"type":"movie","id":film["identity"]["id"],"metadata_origin":film["metadata_origin"],"card":film,"only_addons":true});
    match find_source(a, wanted).await {
        Ok(source) => play(a, &source).await,
        Err(status) => status,
    }
}

async fn served(a: &App, films: &[Value]) -> Vec<(String, bool, bool, u16, u16)> {
    let (listed, searched) = (listed(a).await, searched(a).await);
    let mut served = Vec::new();
    for film in films {
        let id = id_of(film);
        served.push((
            id.clone(),
            listed.contains(&id),
            searched.contains(&id),
            detail(a, "movie", film).await.0.as_u16(),
            played(a, film).await.as_u16(),
        ));
    }
    served
}

fn shown(ids: &[&str]) -> Vec<(String, bool, bool, u16, u16)> {
    FILMS
        .iter()
        .map(|id| {
            let shown = ids.contains(id);
            let (opened, played) = if shown { (200, 202) } else { (403, 403) };
            ((*id).to_owned(), shown, shown, opened, played)
        })
        .collect()
}

#[tokio::test]
async fn a_film_blocked_in_one_add_on_is_hidden_in_every_add_on_until_any_of_its_entries_is_unblocked() {
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for blocked in SAME_FILM {
        let (a, task) = two_catalogs(naming(Some(FILM_IMDB))).await;
        let films = cards(&a, "movie").await;
        assert_eq!(films.iter().map(id_of).collect::<Vec<_>>(), FILMS);
        for film in &films {
            open(&a, film).await;
        }
        let child = create_kids(&a, json!({})).await;
        enter(&a, &child).await;
        assert_eq!(served(&a, &films).await, shown(&FILMS), "nothing blocked");
        for unblocked in SAME_FILM {
            let answered = set_block(&a, &child, ("movie", blocked, true)).await;
            let during = served(&a, &films).await;
            let lifted = set_block(&a, &child, ("movie", unblocked, false)).await;
            let case = format!("blocked as {blocked}, unblocked as {unblocked}");
            results.push((case.clone(), answered, during, lifted, blocks(&a, &child).await, listed(&a).await));
            expected.push((case, true, shown(&[OTHER_FILM]), false, Vec::new(), FILMS.map(str::to_owned).to_vec()));
            for id in SAME_FILM {
                set_block(&a, &child, ("movie", id, false)).await;
            }
        }
        task.abort();
    }
    assert_eq!(
        results, expected,
        "blocked in the reply, (listed, searched, opened, played) while blocked, blocked in the reply to unblocking, blocks left, listed then"
    );
}

#[tokio::test]
async fn a_film_blocked_in_one_add_on_stays_with_the_other_profiles() {
    let (a, task) = two_catalogs(naming(Some(FILM_IMDB))).await;
    for film in cards(&a, "movie").await {
        open(&a, &film).await;
    }
    let child = create_kids(&a, json!({})).await;
    let sibling = second_kids(&a).await;
    set_block(&a, &child, ("movie", FILM, true)).await;
    assert_eq!(listed(&a).await, FILMS, "a profile without limits");
    assert_eq!(listed_for(&a, &sibling).await, FILMS, "a kids profile without the block");
    assert_eq!(listed_for(&a, &child).await, [OTHER_FILM], "the profile with the block");
    task.abort();
}

#[tokio::test]
async fn a_blocked_film_named_for_the_first_time_hides_its_other_entries_and_moves_the_policy_revision_once() {
    let named = naming(None);
    let (a, task) = two_catalogs(named.clone()).await;
    let films = cards(&a, "movie").await;
    for film in &films {
        open(&a, film).await;
    }
    let child = create_kids(&a, json!({})).await;
    set_block(&a, &child, ("movie", FILM, true)).await;
    assert_eq!(listed_for(&a, &child).await, [FILM_IMDB, FILM_ELSEWHERE, OTHER_FILM], "no document links them yet");
    let start = revision_of(&a, &child);
    let mut history = Vec::new();
    for imdb in [Some(FILM_IMDB), None, Some(FILM_IMDB)] {
        *named.lock().unwrap() = imdb;
        forget(&a, &films[0]).await;
        open(&a, &films[0]).await;
        history.push((listed_for(&a, &child).await, revision_of(&a, &child) - start));
    }
    assert_eq!(history, vec![(vec![OTHER_FILM.to_owned()], 1); 3], "listed, and how far the policy revision moved");
    task.abort();
}

#[tokio::test]
async fn another_entry_of_a_blocked_film_moves_the_policy_revision_when_it_is_first_read() {
    let (a, task) = two_catalogs(naming(Some(FILM_IMDB))).await;
    let films = cards(&a, "movie").await;
    open(&a, &films[0]).await;
    let child = create_kids(&a, json!({})).await;
    set_block(&a, &child, ("movie", FILM, true)).await;
    let start = revision_of(&a, &child);
    let mut history = Vec::new();
    for id in [OTHER_FILM, FILM_ELSEWHERE, FILM_ELSEWHERE] {
        open(&a, &card_of(&films, id)).await;
        history.push((id, revision_of(&a, &child) - start));
    }
    assert_eq!(history, vec![(OTHER_FILM, 0), (FILM_ELSEWHERE, 1), (FILM_ELSEWHERE, 1)]);
    task.abort();
}

#[tokio::test]
async fn a_blocked_film_keeps_covering_its_other_entries_after_older_documents_are_pruned() {
    let named = naming(Some(FILM_IMDB));
    let (a, task) = two_catalogs(named.clone()).await;
    let films = cards(&a, "movie").await;
    for film in &films {
        open(&a, film).await;
    }
    *named.lock().unwrap() = None;
    forget(&a, &films[0]).await;
    open(&a, &films[0]).await;
    let child = create_kids(&a, json!({})).await;
    set_block(&a, &child, ("movie", FILM, true)).await;
    {
        let db = a.db.lock().unwrap();
        db.execute("UPDATE kids_origin_media SET updated_at=updated_at+2000000 WHERE current=1 AND lookup_id<>?1", [FILM_ELSEWHERE]).unwrap();
        db.execute("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10000) INSERT INTO kids_origin_media(account_id,origin,kind,lookup_id,policy_key,parent_key,card,age,conflict,updated_at) SELECT 1,'filler','movie',i,i,i,'{}',10,0,?1+1000000 FROM n", [util::now()]).unwrap();
    }
    open(&a, &card_of(&cards(&a, "series").await, SEASON)).await;
    let versions: i64 = a
        .db
        .lock()
        .unwrap()
        .query_row("SELECT count(*) FROM kids_origin_media WHERE lookup_id IN(?1,?2)", [FILM, FILM_ELSEWHERE], |r| r.get(0))
        .unwrap();
    assert_eq!((versions, listed_for(&a, &child).await), (3, vec![OTHER_FILM.to_owned()]), "stored versions of the blocked film's two entries, listed");
    task.abort();
}

#[tokio::test]
async fn saved_entries_of_a_film_follow_its_block_in_another_add_on() {
    let (a, task) = two_catalogs(naming(Some(FILM_IMDB))).await;
    for film in cards(&a, "movie").await {
        open(&a, &film).await;
    }
    let child = create_kids(&a, json!({})).await;
    for id in FILMS {
        a.db.lock()
            .unwrap()
            .execute("INSERT INTO favorites(profile_id,id,type,name) VALUES(?1,?2,'movie',?2)", params![child, id])
            .unwrap();
    }
    enter(&a, &child).await;
    let mut history = Vec::new();
    for change in [None, Some((FILM, true)), Some((FILM_IMDB, false))] {
        if let Some((id, blocked)) = change {
            set_block(&a, &child, ("movie", id, blocked)).await;
        }
        let mut ids = saved(&a, &child).await;
        ids.sort();
        history.push(ids);
    }
    let mut all = FILMS.map(str::to_owned).to_vec();
    all.sort();
    assert_eq!(history, vec![all.clone(), vec![OTHER_FILM.to_owned()], all]);
    task.abort();
}

#[tokio::test]
async fn a_block_on_a_season_leaves_its_show_and_one_on_the_show_covers_its_seasons_in_every_add_on() {
    let (a, task) = two_catalogs(naming(Some(SHOW))).await;
    let mut titles = cards(&a, "series").await;
    titles.push(show_card(&a).await);
    let ids: Vec<String> = titles.iter().map(id_of).collect();
    assert_eq!(ids, [SEASON, SHOW_ELSEWHERE, SHOW]);
    for title in &titles {
        open(&a, title).await;
    }
    let child = create_kids(&a, json!({"max_age":17,"allow_unrated":true})).await;
    enter(&a, &child).await;
    let mut results = Vec::new();
    let mut expected: Vec<(&str, bool, Vec<u16>)> = Vec::new();
    for (step, (id, blocked), answer, opened) in [
        ("season blocked", (SEASON, true), true, [403, 200, 200]),
        ("season unblocked", (SEASON, false), false, [200; 3]),
        ("show blocked in the other add-on", (SHOW_ELSEWHERE, true), true, [403; 3]),
        ("season unblocked while its show is blocked", (SEASON, false), true, [403; 3]),
        ("season blocked too", (SEASON, true), true, [403; 3]),
        ("show unblocked by its IMDb id", (SHOW, false), false, [403, 200, 200]),
        ("season unblocked again", (SEASON, false), false, [200; 3]),
    ] {
        let answered = set_block(&a, &child, ("series", id, blocked)).await;
        let mut statuses = Vec::new();
        for title in &titles {
            statuses.push(settled_detail(&a, title).await.0.as_u16());
        }
        results.push((step, answered, statuses));
        expected.push((step, answer, opened.to_vec()));
    }
    assert_eq!(results, expected, "blocked in the reply, opened: {ids:?}");
    task.abort();
}

#[tokio::test]
async fn an_approved_show_stays_allowed_next_to_a_blocked_season_and_after_its_own_block_is_lifted_elsewhere() {
    let (a, task) = two_catalogs(naming(Some(SHOW))).await;
    let series = cards(&a, "series").await;
    let shows = [card_of(&series, SHOW_ELSEWHERE), show_card(&a).await];
    let season = card_of(&series, SEASON);
    for title in shows.iter().chain([&season]) {
        open(&a, title).await;
    }
    let child = create_kids(&a, json!({})).await;
    approve(&a, &child, &shows[0]).await;
    enter(&a, &child).await;
    let mut history = Vec::new();
    for (id, blocked) in [(SEASON, true), (SHOW, true), (SHOW_ELSEWHERE, false)] {
        set_block(&a, &child, ("series", id, blocked)).await;
        let mut statuses = Vec::new();
        for title in shows.iter().chain([&season]) {
            statuses.push(settled_detail(&a, title).await.0.as_u16());
        }
        history.push(statuses);
    }
    assert_eq!(history, [[200, 200, 403], [403, 403, 403], [200, 200, 403]], "the show in both add-ons, the season");
    task.abort();
}

async fn parent_search(a: &App, profile: Option<&str>) -> (StatusCode, Value) {
    let query = match profile {
        Some(profile) => format!("/api/parent/search?query=Title&profile_id={profile}"),
        None => "/api/parent/search?query=Title".to_owned(),
    };
    request(a, "member-token-1", "GET", &query, Value::Null).await
}

fn parent_items(body: &Value) -> std::collections::HashMap<String, Value> {
    body["rows"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| row["items"].as_array().unwrap().iter())
        .map(|item| (id_of(&item["card"]), item.clone()))
        .collect()
}

#[tokio::test]
async fn parent_search_marks_titles_covered_by_a_block() {
    let (a, task) = two_catalogs(naming(Some(SHOW))).await;
    let mut titles = cards(&a, "series").await;
    titles.push(show_card(&a).await);
    for title in &titles {
        open(&a, title).await;
    }
    let child = create_kids(&a, json!({"max_age":17,"allow_unrated":true})).await;
    let (status, body) = parent_search(&a, Some(&child)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let before = parent_items(&body);
    assert_eq!(before[SEASON]["blocked"], false, "season before its show is blocked: {before:?}");
    assert_eq!(set_block(&a, &child, ("series", SHOW, true)).await, true);
    let (status, body) = parent_search(&a, Some(&child)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let after = parent_items(&body);
    assert_eq!(after[SEASON]["blocked"], true, "season with its show blocked");
    assert_eq!(after[SHOW_ELSEWHERE]["blocked"], true, "show blocked under its own id");
    let (status, body) = parent_search(&a, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(parent_items(&body).values().all(|item| item.get("blocked").is_none()), "no profile names no field");
    for (token, profile) in [("member-token-1", "999"), ("member-token-2", child.as_str())] {
        let path = format!("/api/parent/search?query=Title&profile_id={profile}");
        let (status, body) = request(&a, token, "GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token} {profile}: {body}");
    }
    task.abort();

    let (a, task) = two_catalogs(naming(Some(FILM_IMDB))).await;
    let films = cards(&a, "movie").await;
    for film in &films {
        open(&a, &film).await;
    }
    let child = create_kids(&a, json!({})).await;
    assert_eq!(set_block(&a, &child, ("movie", FILM, true)).await, true);
    let (status, body) = parent_search(&a, Some(&child)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = parent_items(&body);
    for (id, blocked) in [(FILM, true), (FILM_IMDB, true), (FILM_ELSEWHERE, true), (OTHER_FILM, false)] {
        assert_eq!(items[id]["blocked"], blocked, "{id} in {items:?}");
    }
    task.abort();
}
