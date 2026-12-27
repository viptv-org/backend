use super::*;
use serde_json::Value;
#[derive(Default)]
struct Secrets(Mutex<std::collections::HashMap<String, String>>);
impl SecretStore for Secrets {
    fn get(&self, key: String) -> Result<Option<String>, CoreError> {
        Ok(self.0.lock().unwrap().get(&key).cloned())
    }
    fn put(&self, key: String, value: String) -> Result<(), CoreError> {
        self.0.lock().unwrap().insert(key, value);
        Ok(())
    }
    fn remove(&self, key: String) -> Result<(), CoreError> {
        self.0.lock().unwrap().remove(&key);
        Ok(())
    }
}
struct Fixture {
    dir: std::path::PathBuf,
    engine: LocalEngine,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("viptv-merged-browse-{}", uuid::Uuid::new_v4()));
        let engine = LocalEngine::without_default_addons(
            dir.join("engine.sqlite").to_string_lossy().into(),
            Arc::new(Secrets::default()),
        )
        .unwrap();
        Self { dir, engine }
    }
    fn install(&self, url: &str, catalog: Value) -> String {
        let manifest = json!({"id":"fixture","name":"Provider","version":"1","resources":["catalog"],"catalogs":[catalog]});
        let connection: Value = serde_json::from_str(
            &self
                .engine
                .install_addon("default".into(), url.into(), manifest.to_string())
                .unwrap(),
        )
        .unwrap();
        connection["id"].as_str().unwrap().into()
    }
    fn plan(&self, query: Value) -> Value {
        serde_json::from_str(
            &self
                .engine
                .plan_discover("default".into(), query.to_string())
                .unwrap(),
        )
        .unwrap()
    }
    fn cursor(&self, cursor: &str) -> Value {
        self.plan(json!({"type":"movie","cursor":cursor}))
    }
}
fn pageable_catalog() -> Value {
    json!({"id":"twenty","type":"movie","name":"Twenty","extra":[{"name":"skip"}]})
}
fn single_page_catalog() -> Value {
    json!({"id":"ten","type":"movie","name":"Ten"})
}
fn request<'a>(plan: &'a Value, provider: &str) -> &'a Value {
    plan["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|request| request["provider_id"] == provider)
        .unwrap()
}
fn skip(request: &Value) -> Option<&str> {
    let url = request["url"].as_str().unwrap();
    let rest = url.split("skip=").nth(1)?;
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    Some(&rest[..end])
}
fn page(fixture: &Fixture, plan: &Value, metas: impl Fn(&str) -> Vec<Value>) -> Value {
    let results: Vec<Value> = plan["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|request| {
            json!({"id":request["id"],"body":json!({"metas":metas(request["provider_id"].as_str().unwrap())}).to_string()})
        })
        .collect();
    serde_json::from_str(
        &fixture
            .engine
            .project_discover(
                plan["id"].as_str().unwrap().into(),
                Value::Array(results).to_string(),
            )
            .unwrap(),
    )
    .unwrap()
}
fn metas(prefix: &str, range: std::ops::Range<usize>) -> Vec<Value> {
    range
        .map(|n| json!({"id":format!("{prefix}{n}"),"type":"movie","name":format!("{prefix}{n}")}))
        .collect()
}
fn ids(page: &Value) -> Vec<String> {
    page["cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|card| card["identity"]["id"].as_str().unwrap().to_string())
        .collect()
}
#[test]
fn merged_browse_carries_every_catalog_cursor() {
    let fixture = Fixture::new();
    let pageable = fixture.install("https://pageable.example/manifest.json", pageable_catalog());
    let single = fixture.install("https://single.example/manifest.json", single_page_catalog());
    let first = fixture.plan(json!({"type":"movie"}));
    assert_eq!(first["requests"].as_array().unwrap().len(), 2);
    assert_eq!(skip(request(&first, &pageable)), Some("0"));
    assert_eq!(skip(request(&first, &single)), None);
    let first_page = page(&fixture, &first, |provider| {
        if provider == pageable {
            metas("a", 0..20)
        } else {
            metas("b", 0..10)
        }
    });
    assert_eq!(first_page["cards"].as_array().unwrap().len(), 30);
    assert_eq!(first_page["complete"], false);
    let cursor = first_page["next_cursor"].as_str().unwrap().to_string();
    assert!(
        cursor.parse::<u32>().is_err(),
        "a merged page must not publish one catalog's offset: {cursor}"
    );
    let second = fixture.cursor(&cursor);
    assert_eq!(second["requests"].as_array().unwrap().len(), 1);
    assert_eq!(second["requests"][0]["provider_id"], pageable.as_str());
    assert_eq!(skip(&second["requests"][0]), Some("20"));
    let second_page = page(&fixture, &second, |_| metas("a", 20..40));
    assert_eq!(second_page["complete"], false);
    assert_eq!(
        ids(&second_page),
        (20..40).map(|n| format!("a{n}")).collect::<Vec<_>>()
    );
    let third = fixture.cursor(second_page["next_cursor"].as_str().unwrap());
    assert_eq!(third["requests"].as_array().unwrap().len(), 1);
    assert_eq!(skip(&third["requests"][0]), Some("40"));
    let third_page = page(&fixture, &third, |_| Vec::new());
    assert_eq!(third_page["cards"].as_array().unwrap().len(), 0);
    assert_eq!(third_page["complete"], true);
    assert_eq!(third_page["next_cursor"], Value::Null);
    let mut all = ids(&first_page);
    all.extend(ids(&second_page));
    let mut expected: Vec<String> = (0..40).map(|n| format!("a{n}")).collect();
    expected.extend((0..10).map(|n| format!("b{n}")));
    all.sort();
    expected.sort();
    assert_eq!(all, expected, "no catalog repeats or skips an entry");
}
#[test]
fn merged_browse_pages_the_same_way_whichever_catalog_finishes_last() {
    let fixture = Fixture::new();
    let single = fixture.install("https://single.example/manifest.json", single_page_catalog());
    let pageable = fixture.install("https://pageable.example/manifest.json", pageable_catalog());
    let first = fixture.plan(json!({"type":"movie"}));
    assert_eq!(first["requests"].as_array().unwrap().len(), 2);
    assert_eq!(skip(request(&first, &single)), None);
    let first_page = page(&fixture, &first, |provider| {
        if provider == pageable {
            metas("a", 0..20)
        } else {
            metas("b", 0..10)
        }
    });
    assert_eq!(first_page["complete"], false);
    let second = fixture.cursor(first_page["next_cursor"].as_str().unwrap());
    assert_eq!(second["requests"].as_array().unwrap().len(), 1);
    assert_eq!(second["requests"][0]["provider_id"], pageable.as_str());
    assert_eq!(skip(&second["requests"][0]), Some("20"));
}
#[test]
fn merged_browse_retries_a_catalog_that_did_not_answer() {
    let fixture = Fixture::new();
    let pageable = fixture.install("https://pageable.example/manifest.json", pageable_catalog());
    let single = fixture.install("https://single.example/manifest.json", single_page_catalog());
    let first = fixture.plan(json!({"type":"movie"}));
    let results = json!([
        {"id":request(&first, &pageable)["id"],"body":json!({"metas":metas("a", 0..20)}).to_string()},
        {"id":request(&first, &single)["id"]}
    ]);
    let first_page: Value = serde_json::from_str(
        &fixture
            .engine
            .project_discover(first["id"].as_str().unwrap().into(), results.to_string())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(first_page["cards"].as_array().unwrap().len(), 20);
    assert_eq!(first_page["complete"], false);
    let second = fixture.cursor(first_page["next_cursor"].as_str().unwrap());
    assert_eq!(
        request(&second, &pageable)["url"]
            .as_str()
            .unwrap()
            .contains("skip=20"),
        true
    );
    assert_eq!(skip(request(&second, &single)), None);
}
#[test]
fn merged_browse_rejects_a_cursor_it_did_not_issue() {
    let fixture = Fixture::new();
    fixture.install("https://pageable.example/manifest.json", pageable_catalog());
    for cursor in ["20", "d1;", "d2;discover:addon:a:0=20", "d1;discover:addon:a:0=20000"] {
        assert!(
            fixture
                .engine
                .plan_discover("default".into(), json!({"type":"movie","cursor":cursor}).to_string())
                .is_err(),
            "{cursor}"
        );
    }
}
#[derive(Clone, Copy)]
enum Answers {
    Pages(usize),
    AlignedPages(usize),
    WholeList,
}
struct Shelf {
    provider: String,
    answers: Answers,
    entries: Vec<Value>,
}
impl Shelf {
    fn new(fixture: &Fixture, name: &str, answers: Answers, entries: Vec<Value>) -> Self {
        let extra = match answers {
            Answers::WholeList => json!([]),
            _ => json!([{"name":"skip"}]),
        };
        let provider = fixture.install(
            &format!("https://{name}.example/manifest.json"),
            json!({"id":name,"type":"movie","name":name,"extra":extra}),
        );
        Self { provider, answers, entries }
    }
    fn answer(&self, skip: usize) -> Vec<Value> {
        let (from, size) = match self.answers {
            Answers::Pages(size) => (skip, size),
            Answers::AlignedPages(size) => (skip / size * size, size),
            Answers::WholeList => (0, usize::MAX),
        };
        self.entries.iter().skip(from).take(size).cloned().collect()
    }
}
fn next_query(query: &Value, cursor: &str) -> Value {
    let mut query = query.clone();
    match cursor.parse::<usize>() {
        Ok(skip) => query["skip"] = json!(skip),
        Err(_) => query["cursor"] = json!(cursor),
    }
    query
}
fn walk(fixture: &Fixture, query: Value, shelves: &[Shelf]) -> Vec<Vec<(String, String)>> {
    let mut pages = Vec::new();
    let mut next = query.clone();
    loop {
        let plan = fixture.plan(next);
        let results: Vec<Value> = plan["requests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|request| {
                let shelf = shelves
                    .iter()
                    .find(|shelf| request["provider_id"] == shelf.provider.as_str())
                    .unwrap();
                let skip = skip(request).map_or(0, |skip| skip.parse().unwrap());
                json!({"id":request["id"],"body":json!({"metas":shelf.answer(skip)}).to_string()})
            })
            .collect();
        let page: Value = serde_json::from_str(
            &fixture
                .engine
                .project_discover(
                    plan["id"].as_str().unwrap().into(),
                    Value::Array(results).to_string(),
                )
                .unwrap_or_else(|error| panic!("page {}: {error:?}", pages.len())),
        )
        .unwrap();
        let cards = page["cards"].as_array().unwrap();
        assert!(cards.len() <= 200);
        pages.push(
            cards
                .iter()
                .map(|card| {
                    (
                        card["provider_id"].as_str().unwrap().to_owned(),
                        card["identity"]["id"].as_str().unwrap().to_owned(),
                    )
                })
                .collect(),
        );
        assert_eq!(page["complete"], page["next_cursor"].is_null());
        let Some(cursor) = page["next_cursor"].as_str() else {
            return pages;
        };
        assert!(pages.len() < 40, "the browse does not end: {cursor}");
        next = next_query(&query, cursor);
    }
}
fn from_shelf(pages: &[Vec<(String, String)>], shelf: &Shelf) -> Vec<String> {
    pages
        .iter()
        .flatten()
        .filter(|(provider, _)| *provider == shelf.provider)
        .map(|(_, id)| id.clone())
        .collect()
}
fn names(prefix: &str, count: usize) -> Vec<String> {
    (0..count).map(|n| format!("{prefix}{n}")).collect()
}
#[test]
fn merged_browse_past_the_cap_shows_every_title_once_in_order() {
    use Answers::*;
    for shapes in [
        [Pages(100), Pages(100), Pages(100)],
        [AlignedPages(100), AlignedPages(100), AlignedPages(100)],
        [AlignedPages(100), WholeList, Pages(30)],
        [WholeList, WholeList, WholeList],
        [Pages(250), AlignedPages(100), WholeList],
    ] {
        let fixture = Fixture::new();
        let shelves: Vec<_> = shapes
            .into_iter()
            .zip(["a", "b", "c"])
            .map(|(answers, name)| {
                let count = if matches!(answers, AlignedPages(_)) { 500 } else { 450 };
                Shelf::new(&fixture, name, answers, metas(name, 0..count))
            })
            .collect();
        let pages = walk(&fixture, json!({"type":"movie"}), &shelves);
        for (shelf, name) in shelves.iter().zip(["a", "b", "c"]) {
            assert_eq!(from_shelf(&pages, shelf), names(name, shelf.entries.len()), "{name}");
            assert!(
                pages[..3].iter().flatten().any(|(provider, _)| *provider == shelf.provider),
                "{name} waits for the others to end"
            );
        }
    }
}
#[test]
fn one_catalog_with_a_long_answer_is_paged_to_its_end() {
    for answers in [Answers::Pages(250), Answers::Pages(1000), Answers::WholeList] {
        for count in [200, 201, 250, 450] {
            let fixture = Fixture::new();
            let shelf = Shelf::new(&fixture, "a", answers, metas("a", 0..count));
            let query = json!({"type":"movie","catalog":"a","connection_id":shelf.provider});
            let shelves = [shelf];
            let pages = walk(&fixture, query, &shelves);
            assert_eq!(from_shelf(&pages, &shelves[0]), names("a", count), "{count}");
        }
    }
}
#[test]
fn a_short_last_page_that_is_sent_again_loses_no_title_and_ends() {
    let fixture = Fixture::new();
    let shelves = [Shelf::new(&fixture, "a", Answers::AlignedPages(100), metas("a", 0..450))];
    let mut shown = from_shelf(&walk(&fixture, json!({"type":"movie"}), &shelves), &shelves[0]);
    let mut seen = std::collections::HashSet::new();
    shown.retain(|id| seen.insert(id.clone()));
    assert_eq!(shown, names("a", 450));
}
#[test]
fn repeated_and_unreadable_entries_around_the_cut_lose_no_title() {
    let mut entries = metas("a", 0..450);
    for (at, entry) in [
        (449, entries[12].clone()),
        (430, json!(null)),
        (200, entries[199].clone()),
        (199, json!("text")),
        (90, json!({"type":"movie","name":"No id"})),
        (0, json!(null)),
    ] {
        entries.insert(at, entry);
    }
    let fixture = Fixture::new();
    let shelves = [Shelf::new(&fixture, "a", Answers::WholeList, entries)];
    let pages = walk(&fixture, json!({"type":"movie"}), &shelves);
    assert_eq!(from_shelf(&pages, &shelves[0]), names("a", 450));
}
#[test]
fn an_unreadable_answer_does_not_fail_the_other_catalogs() {
    for body in ["<html>", "{}", r#"{"metas":"none"}"#] {
        let fixture = Fixture::new();
        let good = fixture.install("https://good.example/manifest.json", single_page_catalog());
        let bad = fixture.install("https://bad.example/manifest.json", pageable_catalog());
        let first = fixture.plan(json!({"type":"movie"}));
        let project = |plan: &Value| {
            let results: Vec<Value> = plan["requests"]
                .as_array()
                .unwrap()
                .iter()
                .map(|request| {
                    let good_body = json!({"metas":metas("g", 0..10)}).to_string();
                    let body = if request["provider_id"] == good.as_str() { &good_body } else { body };
                    json!({"id":request["id"],"body":body})
                })
                .collect();
            fixture.engine.project_discover(
                plan["id"].as_str().unwrap().into(),
                Value::Array(results).to_string(),
            )
        };
        let page: Value = serde_json::from_str(&project(&first).expect(body)).unwrap();
        assert_eq!(ids(&page), names("g", 10), "{body}");
        assert_eq!(page["complete"], false, "{body}");
        let retry = fixture.cursor(page["next_cursor"].as_str().unwrap());
        assert_eq!(retry["requests"].as_array().unwrap().len(), 1, "{body}");
        assert_eq!(skip(request(&retry, &bad)), Some("0"), "{body}");
        assert!(project(&retry).is_err(), "nothing answered: {body}");
    }
}
#[test]
fn aggregated_search_stays_one_page() {
    let fixture = Fixture::new();
    fixture.install(
        "https://search.example/manifest.json",
        json!({"id":"search","type":"movie","name":"Search","extra":[{"name":"search"},{"name":"skip"}]}),
    );
    let plan = fixture.plan(json!({"type":"movie","search":"dune"}));
    assert_eq!(plan["requests"].as_array().unwrap().len(), 1);
    let page = page(&fixture, &plan, |_| metas("s", 0..20));
    assert_eq!(page["complete"], true);
    assert_eq!(page["next_cursor"], Value::Null);
}
