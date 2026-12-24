use crate::{
    auth_integration_tests::fixture,
    test_support::{request, sync_path},
    *,
};
use std::sync::atomic::{AtomicUsize, Ordering};

const ALIGNED_PAGE: usize = 20;
const EXACT_PAGE: usize = 30;

#[derive(Clone, Copy, PartialEq)]
enum Paging {
    Exact,
    Aligned,
    Rest,
    WholeList,
}

struct Catalog {
    id: &'static str,
    paging: Paging,
    metas: Vec<Value>,
}

struct Stack {
    app: App,
    task: tokio::task::JoinHandle<()>,
    reads: Arc<AtomicUsize>,
}

fn title(number: usize) -> Value {
    json!({"id":format!("tt{}", 1_000_000 + number),"type":"movie","name":format!("Title {number}")})
}

fn titles(count: usize) -> Vec<Value> {
    (0..count).map(title).collect()
}

fn ids_of(metas: &[Value]) -> Vec<String> {
    let mut seen = HashSet::new();
    metas
        .iter()
        .filter_map(|meta| meta["id"].as_str())
        .filter(|id| id.len() <= 512 && seen.insert(id.to_string()))
        .map(str::to_owned)
        .collect()
}

fn untidy_titles() -> Vec<Value> {
    let mut metas = titles(97);
    for (at, entry) in [
        (90, title(3)),
        (55, json!({"type":"movie","name":"No id"})),
        (31, title(30)),
        (23, json!({"id":7,"type":"movie","name":"Numeric id"})),
        (22, json!("text")),
        (12, title(11)),
        (11, title(0)),
        (6, json!(42)),
        (4, json!({"id":"x".repeat(513),"type":"movie","name":"Long id"})),
        (3, title(2)),
        (0, json!(null)),
    ] {
        metas.insert(at, entry);
    }
    metas
}

async fn stack(catalogs: Vec<Catalog>) -> Stack {
    let reads = Arc::new(AtomicUsize::new(0));
    let manifest = json!({"id":"fixture","name":"Fixture","resources":["catalog"],"types":["movie"],
        "catalogs":catalogs.iter().map(|catalog| json!({"id":catalog.id,"type":"movie","name":catalog.id,
            "extra":if catalog.paging == Paging::WholeList {json!([])} else {json!([{"name":"skip"}])}})).collect::<Vec<_>>()});
    let lists = Arc::new(
        catalogs
            .into_iter()
            .map(|catalog| (catalog.id.to_owned(), (catalog.paging, catalog.metas)))
            .collect::<HashMap<_, _>>(),
    );
    let counter = reads.clone();
    let mock = Router::new().fallback(move |uri: axum::http::Uri| {
        let (lists, counter) = (lists.clone(), counter.clone());
        async move {
            let Some(path) = uri.path().strip_prefix("/catalog/movie/") else {
                return axum::Json(json!({}));
            };
            counter.fetch_add(1, Ordering::SeqCst);
            let path = path.trim_end_matches(".json");
            let (id, extras) = path.split_once('/').unwrap_or((path, ""));
            let skip = extras
                .strip_prefix("skip=")
                .map_or(0, |skip| skip.parse::<usize>().unwrap());
            let (paging, metas) = &lists[id];
            let (from, size) = match paging {
                Paging::Exact => (skip, EXACT_PAGE),
                Paging::Aligned => (skip / ALIGNED_PAGE * ALIGNED_PAGE, ALIGNED_PAGE),
                Paging::Rest => (skip, usize::MAX),
                Paging::WholeList => (0, usize::MAX),
            };
            let page = metas.iter().skip(from).take(size).cloned().collect::<Vec<_>>();
            axum::Json(json!({"metas":page}))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = crate::test_support::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let mut app = fixture();
    app.addons.allow_test_loopback = true;
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(1,'Fixture',?1,?2,1)",
            params![format!("http://{address}/manifest.json"), manifest.to_string()],
        )
        .unwrap();
    crate::test_support::encrypt_fixture_sources(&app);
    ok(&app, "PUT", "/api/profiles/1/integrations", json!({"revision":0,"browsing_plugin":"stremio",
        "assignments":[{"connection_id":"addon:1","enabled":["Metadata","Discovery"]}]})).await;
    Stack { app, task, reads }
}

async fn ok(app: &App, method: &str, path: &str, body: Value) -> Value {
    let (status, value) = request(app, "member-token-1", method, path, body).await;
    assert_eq!(status, StatusCode::OK, "{method} {path}: {value}");
    value
}

async fn boot(app: &App, cards_per_row: usize) -> Value {
    ok(app, "POST", "/api/v4/boot", json!({"client":"tv","initial_rows":20,"cards_per_row":cards_per_row}))
        .await["home_shell"]
        .take()
}

async fn home_rows(app: &App, cards_per_row: usize) -> Value {
    ok(app, "GET", &format!("/api/v4/profiles/1/home/rows?limit=20&cards_per_row={cards_per_row}"), Value::Null).await
}

fn row<'a>(home: &'a Value, catalog: &str) -> &'a Value {
    let id = format!("addon:1:movie:{catalog}");
    home["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id.as_str())
        .unwrap_or_else(|| panic!("no row {id}: {home}"))
}

fn card_ids(cards: &Value) -> Vec<String> {
    cards
        .as_array()
        .unwrap()
        .iter()
        .map(|card| card["identity"]["id"].as_str().unwrap().to_owned())
        .collect()
}

async fn next_page(app: &App, row: &Value, cursor: &str) -> Value {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("skip", cursor);
    for field in row["browse"]["query"].as_array().unwrap() {
        query.append_pair(field["id"].as_str().unwrap(), field["values"][0].as_str().unwrap());
    }
    ok(app, "GET", &format!("/api/discover?{}", query.finish()), Value::Null).await
}

async fn walk_like_a_client(app: &App, row: &Value) -> Vec<String> {
    let mut shown = card_ids(&row["cards"]);
    let mut cursor = row["next_cursor"].as_str().map(str::to_owned);
    while let Some(skip) = cursor {
        let page = next_page(app, row, &skip).await;
        let before = shown.len();
        for id in card_ids(&page["cards"]) {
            if !shown.contains(&id) {
                shown.push(id);
            }
        }
        cursor = page["next_cursor"]
            .as_str()
            .filter(|_| shown.len() > before)
            .map(str::to_owned);
    }
    shown
}

async fn walk_keeping_repeats(app: &App, row: &Value, shown: &Value, cursor: &Value) -> Vec<String> {
    let mut walked = card_ids(shown);
    let mut cursor = cursor.as_str().map(str::to_owned);
    while let Some(skip) = cursor {
        let page = next_page(app, row, &skip).await;
        walked.extend(card_ids(&page["cards"]));
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        assert_eq!(page["complete"], cursor.is_none(), "{skip}");
        if let Some(next) = &cursor {
            let (next, skip) = (next.parse::<usize>().unwrap(), skip.parse::<usize>().unwrap());
            assert!(next > skip, "cursor {next} does not move past {skip}");
        }
    }
    walked
}

async fn homes_without_parent_pin(app: &App) -> Vec<(String, usize, Value)> {
    let mut homes = Vec::new();
    for limit in [4, 12, 30] {
        homes.push((format!("boot {limit}"), limit.min(24), boot(app, limit).await));
        homes.push((format!("rows {limit}"), limit.min(24), home_rows(app, limit).await));
    }
    homes.push(("sync".into(), 12, ok(app, "GET", "/api/v4/profiles/1/sync", Value::Null).await["home_shell"].take()));
    homes.push(("bootstrap".into(), 24, ok(app, "GET", "/api/bootstrap", Value::Null).await["home"].take()));
    homes
}

async fn every_home(app: &App) -> Vec<(String, usize, Value)> {
    let mut homes = homes_without_parent_pin(app).await;
    homes.push(("home".into(), 24, ok(app, "GET", "/api/profiles/1/home", Value::Null).await));
    homes
}

#[tokio::test]
async fn every_home_response_continues_right_after_its_last_card() {
    let long = titles(97);
    let Stack { app, task, .. } = stack(vec![Catalog { id: "long", paging: Paging::Exact, metas: long.clone() }]).await;
    for (name, sent, home) in every_home(&app).await {
        let row = row(&home, "long");
        assert_eq!(card_ids(&row["cards"]), ids_of(&long[..sent]), "{name}");
        assert_eq!(row["next_cursor"], sent.to_string(), "{name}");
        let next = next_page(&app, row, row["next_cursor"].as_str().unwrap()).await;
        assert_eq!(card_ids(&next["cards"])[0], ids_of(&long)[sent], "{name}");
        assert_eq!(walk_like_a_client(&app, row).await, ids_of(&long), "{name}");
    }
    task.abort();
}

#[tokio::test]
async fn duplicate_and_unreadable_entries_are_neither_skipped_nor_a_dead_end() {
    let untidy = untidy_titles();
    let mut ragged_page = titles(70);
    ragged_page[18] = title(1);
    ragged_page[19] = json!({"type":"movie","name":"No id"});
    let Stack { app, task, .. } = stack(vec![
        Catalog { id: "untidy", paging: Paging::Exact, metas: untidy.clone() },
        Catalog { id: "aligned", paging: Paging::Aligned, metas: ragged_page.clone() },
        Catalog { id: "whole", paging: Paging::WholeList, metas: untidy.clone() },
    ])
    .await;
    for (name, _, home) in every_home(&app).await {
        for (catalog, metas) in [("untidy", &untidy), ("aligned", &ragged_page), ("whole", &untidy)] {
            assert_eq!(walk_like_a_client(&app, row(&home, catalog)).await, ids_of(metas), "{name} {catalog}");
        }
    }
    task.abort();
}

#[tokio::test]
async fn an_answer_longer_than_a_page_is_walked_once_in_order_to_its_end() {
    let long = titles(450);
    let mut untidy = titles(450);
    for (at, entry) in [
        (449, title(12)),
        (430, json!(null)),
        (330, title(329)),
        (200, title(199)),
        (199, json!("text")),
        (90, title(3)),
        (0, json!(null)),
    ] {
        untidy.insert(at, entry);
    }
    let Stack { app, task, reads } = stack(vec![
        Catalog { id: "rest", paging: Paging::Rest, metas: long.clone() },
        Catalog { id: "whole", paging: Paging::WholeList, metas: long.clone() },
        Catalog { id: "untidy", paging: Paging::WholeList, metas: untidy },
    ])
    .await;
    let homes = every_home(&app).await;
    for catalog in ["rest", "whole", "untidy"] {
        for (name, sent, home) in &homes {
            let row = row(home, catalog);
            assert_eq!(card_ids(&row["cards"]).len(), *sent, "{name} {catalog}");
            let walked = walk_keeping_repeats(&app, row, &row["cards"], &row["next_cursor"]).await;
            assert_eq!(walked, ids_of(&long), "{name} {catalog}");
        }
        let row = row(&homes[0].2, catalog);
        let walked = walk_keeping_repeats(&app, row, &json!([]), &json!("0")).await;
        assert_eq!(walked, ids_of(&long), "discover {catalog}");
    }
    let before = reads.load(Ordering::SeqCst);
    let whole = row(&homes[0].2, "whole");
    walk_keeping_repeats(&app, whole, &json!([]), &json!("0")).await;
    assert_eq!(reads.load(Ordering::SeqCst), before, "a whole list is read once");
    task.abort();
}

#[tokio::test]
async fn a_list_that_ends_within_the_sent_cards_has_no_cursor() {
    let Stack { app, task, .. } = stack(vec![
        Catalog { id: "short", paging: Paging::WholeList, metas: titles(5) },
        Catalog { id: "paged", paging: Paging::Exact, metas: titles(5) },
    ])
    .await;
    for (name, sent, home) in every_home(&app).await {
        let short = row(&home, "short");
        assert_eq!(short["next_cursor"].is_null(), sent >= 5, "{name}");
        assert_eq!(walk_like_a_client(&app, short).await, ids_of(&titles(5)), "{name}");
        assert_eq!(walk_like_a_client(&app, row(&home, "paged")).await, ids_of(&titles(5)), "{name}");
    }
    task.abort();
}

#[tokio::test]
async fn a_kids_row_walks_every_allowed_title_in_order() {
    let long = titles(97);
    let Stack { app, task, .. } = stack(vec![
        Catalog { id: "long", paging: Paging::Exact, metas: long.clone() },
        Catalog { id: "whole", paging: Paging::WholeList, metas: long.clone() },
    ])
    .await;
    let allowed = |number: usize| number % 3 != 0 && !(40..75).contains(&number);
    {
        let db = app.db.lock().unwrap();
        db.execute("INSERT INTO kids_profiles(profile_id,enabled,max_age,revision) VALUES(1,1,7,1)", []).unwrap();
        for (number, meta) in long.iter().enumerate() {
            db.execute(
                "INSERT INTO kids_media(account_id,kind,id,parent_id,metadata,age,conflict,updated_at) VALUES(1,'movie',?1,?1,?2,?3,0,1)",
                params![meta["id"].as_str().unwrap(), meta.to_string(), if allowed(number) { 0 } else { 18 }],
            )
            .unwrap();
        }
    }
    let expected = ids_of(&(0..97).filter(|number| allowed(*number)).map(title).collect::<Vec<_>>());
    for (name, _, home) in homes_without_parent_pin(&app).await {
        for catalog in ["long", "whole"] {
            let row = row(&home, catalog);
            let cards = card_ids(&row["cards"]);
            assert_eq!(cards, expected[..cards.len()], "{name} {catalog}");
            assert_eq!(walk_like_a_client(&app, row).await, expected, "{name} {catalog}");
        }
    }
    task.abort();
}

#[tokio::test]
async fn home_reads_each_catalog_once_and_leaves_personal_rows_alone() {
    let Stack { app, task, reads } = stack(vec![
        Catalog { id: "long", paging: Paging::Exact, metas: titles(97) },
        Catalog { id: "whole", paging: Paging::WholeList, metas: titles(97) },
    ])
    .await;
    ok(&app, "PUT", "/api/profiles/1/library", json!({"card":{"identity":{"id":"tt7654321","kind":"movie",
        "ids":[{"namespace":"imdb","value":"tt7654321"}],"edition":null,"episode":null},"provider_id":"stremio","title":"Saved",
        "subtitle":null,"description":null,"poster":null,"landscape":null,"logo":null,"progress":null,"badges":[],"parent_identity":null}})).await;
    app.db.lock().unwrap().execute(
        "INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id)
         VALUES(1,'tt0800369','movie','Started','',1200.0,6900.0,1700000000,'{}','tt0800369')", []).unwrap();
    let home = boot(&app, 12).await;
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    for (id, card) in [("continue", "tt0800369"), ("favorites", "tt7654321")] {
        let row = home["rows"].as_array().unwrap().iter().find(|row| row["id"] == id).unwrap();
        assert_eq!(card_ids(&row["cards"]), [card], "{row}");
        assert!(row["next_cursor"].is_null(), "{row}");
    }
    task.abort();
}

#[tokio::test]
async fn a_client_that_kept_an_older_home_gets_it_again_once() {
    let Stack { app, task, .. } = stack(vec![Catalog { id: "long", paging: Paging::Exact, metas: titles(97) }]).await;
    let current = ok(&app, "GET", "/api/profiles/1/revisions", Value::Null).await;
    let mut older = current.clone();
    older.as_object_mut().unwrap().remove("home");
    let known = |revisions: &Value| json!({"client":"tv","known_revisions":revisions});

    let refreshed = ok(&app, "POST", "/api/v4/boot", known(&older)).await;
    assert_eq!(row(&refreshed["home_shell"], "long")["next_cursor"], "12");
    assert_eq!(refreshed["revisions"], current);
    let synced = ok(&app, "GET", &sync_path(1, &older), Value::Null).await;
    assert_eq!(row(&synced["home_shell"], "long")["next_cursor"], "12");
    assert_eq!(synced["revisions"], current);

    let unchanged = ok(&app, "POST", "/api/v4/boot", known(&current)).await;
    assert!(unchanged["home_shell"].is_null(), "{unchanged}");
    task.abort();
}

#[tokio::test]
async fn a_synced_home_names_the_first_row_it_left_out() {
    let lists = ["one", "two", "three", "four", "five", "six", "seven", "eight"];
    let row_ids = |home: &Value| {
        let rows = home["rows"].as_array().unwrap();
        rows.iter().map(|row| row["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
    };
    for (count, left_out) in [(4, Value::Null), (5, json!(6)), (8, json!(6))] {
        let catalogs = lists[..count]
            .iter()
            .map(|id| Catalog { id, paging: Paging::WholeList, metas: titles(3) })
            .collect();
        let Stack { app, task, .. } = stack(catalogs).await;
        let whole = row_ids(&home_rows(&app, 12).await);
        assert_eq!(whole[..2], ["continue", "favorites"]);
        assert_eq!(whole.len(), count + 2);
        let synced = ok(&app, "GET", "/api/v4/profiles/1/sync", Value::Null).await["home_shell"].take();
        assert_eq!(synced["next_row_offset"], left_out, "{count} catalogs");
        let mut read = row_ids(&synced);
        if let Some(offset) = synced["next_row_offset"].as_u64() {
            let path = format!("/api/v4/profiles/1/home/rows?offset={offset}");
            read.extend(row_ids(&ok(&app, "GET", &path, Value::Null).await));
        }
        assert_eq!(read, whole, "{count} catalogs");
        task.abort();
    }
}
