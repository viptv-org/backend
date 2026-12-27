use super::anime_season_numbering::{brief, clear, finished, key, millis_ago, none, numbers, only_stored, play, stored, video};
use super::anime_show_identity::call;
use super::*;
use crate::engine_v3::{anime_show_migration, continuation::releases, scoped_library};
use crate::test_support::encrypt_fixture_sources;
use axum::response::IntoResponse;
use futures::StreamExt;
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::AtomicBool;

const ADDON: i64 = 15;

const SHOWS: [(&str, &[u32], bool); 5] = [
    ("tt7780001", &[12, 12, 12], true),
    ("tt7780002", &[36], true),
    ("tt7780003", &[12, 12], false),
    ("tt7780004", &[36], false),
    ("tvdb:7780005", &[12, 12], false),
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Season {
    pub(super) id: &'static str,
    episodes: &'static str,
    pub(super) show: &'static str,
    count: u32,
    first: (u32, u32),
    names_show: bool,
    on_simkl: bool,
    shows_numbers: bool,
}

pub(super) const SHIFTED: Season = Season { id: "mal:601", episodes: "mal:601", show: "tt7780001", count: 12, first: (2, 1), names_show: true, on_simkl: true, shows_numbers: false };
const UNNAMED: Season = Season { id: "kitsu:602", episodes: "kitsu:602", names_show: false, ..SHIFTED };
const OTHER_IDS: Season = Season { id: "mal:603", episodes: "kitsu:9603", ..SHIFTED };
pub(super) const SPLIT: Season = Season { id: "mal:604", episodes: "mal:604", show: "tt7780002", count: 24, first: (1, 13), ..SHIFTED };
const TWO_SEASONS: Season = Season { id: "kitsu:605", episodes: "kitsu:605", count: 24, ..SHIFTED };
pub(super) const NO_PAGE: Season = Season { id: "mal:606", episodes: "mal:606", show: "tt7780003", ..SHIFTED };
const SPLIT_NO_PAGE: Season = Season { id: "anilist:607", episodes: "anilist:607", show: "tt7780004", ..SPLIT };
const SEASON_IN_ID: Season = Season { id: "mal:608", episodes: "mal:608:1", ..SHIFTED };
pub(super) const UNMAPPED: Season = Season { id: "mal:609", episodes: "mal:609", on_simkl: false, ..SHIFTED };
pub(super) const UNMAPPED_NO_PAGE: Season = Season { id: "anidb:610", episodes: "anidb:610", on_simkl: false, ..NO_PAGE };
pub(super) const UNMAPPED_SPLIT: Season = Season { id: "kitsu:611", episodes: "kitsu:611", on_simkl: false, ..SPLIT };
/// The add-on numbers these like the show, under ids that say nothing about the season.
pub(super) const NUMBERED: Season = Season { id: "mal:612", episodes: "kitsu:9612", on_simkl: false, shows_numbers: true, ..SHIFTED };
pub(super) const NUMBERED_TWO: Season = Season { id: "mal:613", episodes: "kitsu:9613", count: 24, ..NUMBERED };

/// The show has no IMDb id.
pub(super) const NO_IMDB: Season = Season { id: "mal:614", episodes: "mal:614", show: "tvdb:7780005", names_show: false, ..SHIFTED };

const SEASONS: [Season; 14] = [
    SHIFTED, UNNAMED, OTHER_IDS, SPLIT, TWO_SEASONS, NO_PAGE, SPLIT_NO_PAGE, SEASON_IN_ID, UNMAPPED, UNMAPPED_NO_PAGE, UNMAPPED_SPLIT, NUMBERED, NUMBERED_TWO, NO_IMDB,
];

pub(super) const MAPPED: [(Season, u32); 11] = [
    (SHIFTED, 1),
    (SHIFTED, 7),
    (UNNAMED, 1),
    (OTHER_IDS, 1),
    (SPLIT, 1),
    (SPLIT, 13),
    (TWO_SEASONS, 13),
    (NO_PAGE, 1),
    (SPLIT_NO_PAGE, 1),
    (SPLIT_NO_PAGE, 13),
    (SEASON_IN_ID, 1),
];

pub(super) const WITHOUT_MAPPING: [(Season, u32); 4] = [(UNMAPPED, 1), (UNMAPPED_NO_PAGE, 1), (UNMAPPED_SPLIT, 1), (UNMAPPED_SPLIT, 13)];

fn seasons_of(show: &str) -> &'static [u32] {
    SHOWS.iter().find(|entry| entry.0 == show).unwrap().1
}

fn numbered(seasons: &[u32]) -> impl Iterator<Item = (u32, u32)> + '_ {
    (1..).zip(seasons).flat_map(|(season, count)| (1..=*count).map(move |episode| (season, episode)))
}

impl Season {
    fn number(self) -> &'static str {
        self.id.split_once(':').unwrap().1
    }

    pub(super) fn own_id(self, own: u32) -> String {
        format!("{}:{own}", self.episodes)
    }

    pub(super) fn shown(self, own: u32) -> (u32, u32) {
        numbered(seasons_of(self.show)).skip_while(|numbers| *numbers < self.first).nth(own as usize - 1).unwrap()
    }

    pub(super) fn shown_id(self, own: u32) -> String {
        let (season, episode) = self.shown(own);
        format!("{}:{season}:{episode}", self.show)
    }

    pub(super) fn has_page(self) -> bool {
        SHOWS.iter().any(|(show, _, page)| *show == self.show && *page)
    }

    pub(super) fn earlier(self, own: u32) -> impl Iterator<Item = (u32, u32)> {
        numbered(seasons_of(self.show)).take_while(move |numbers| *numbers < self.shown(own))
    }

    pub(super) fn finish_earlier(self, app: &App, scoped: bool, own: u32) {
        for (index, (season, episode)) in self.earlier(own).enumerate() {
            let id = format!("{}:{season}:{episode}", self.show);
            finished(app, scoped, self.show, &id, (Some(season), episode), millis_ago(200) + index as u64 * 60_000);
        }
    }
}

fn document(id: &str) -> Option<Value> {
    if let Some((_, seasons, _)) = SHOWS.iter().find(|show| show.0 == id && show.2) {
        let videos: Vec<Value> = numbered(seasons)
            .map(|(season, episode)| video(format!("{id}:{season}:{episode}"), season, episode, format!("Show {season}x{episode}")))
            .collect();
        return Some(json!({"meta":{"id":id,"type":"series","name":"Counted Show","tvdb_id":id[2..],"videos":videos}}));
    }
    let season = SEASONS.into_iter().find(|season| season.id == id)?;
    let videos: Vec<Value> = (1..=season.count)
        .map(|own| {
            let (number, episode) = if season.shows_numbers { season.shown(own) } else { (1, own) };
            video(season.own_id(own), number, episode, format!("Own {own}"))
        })
        .collect();
    let field = match id.split_once(':').unwrap().0 {
        "mal" => "_malId",
        "kitsu" => "kitsu_id",
        "anilist" => "anilist_id",
        _ => "anidb_id",
    };
    let mut meta = json!({"id":id,"type":"series","name":"Counted Show",field:season.number(),"videos":videos});
    if season.names_show {
        meta["imdb_id"] = json!(season.show);
    }
    Some(json!({"meta":meta}))
}

fn on_simkl(number: &str) -> Option<Season> {
    SEASONS.into_iter().find(|season| season.on_simkl && season.number() == number)
}

pub(super) struct Stack {
    pub(super) app: App,
    address: String,
    simkl_down: Arc<AtomicBool>,
    addon_down: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Stack {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Stack {
    pub(super) async fn new() -> Self {
        let simkl_down = Arc::new(AtomicBool::new(false));
        let addon_down = Arc::new(AtomicBool::new(false));
        fn answer(down: &AtomicBool, body: Option<Value>) -> axum::response::Response {
            if down.load(Ordering::SeqCst) {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            body.map_or_else(|| StatusCode::NOT_FOUND.into_response(), |body| axum::Json(body).into_response())
        }
        let (addon, titles, episodes, redirects) = (addon_down.clone(), simkl_down.clone(), simkl_down.clone(), simkl_down.clone());
        let routes = Router::new()
            .route(
                "/a/:addon/meta/:kind/:id",
                get(move |Path((id, _, title)): Path<(i64, String, String)>| async move {
                    let up = AtomicBool::new(false);
                    answer(if id == ADDON { &addon } else { &up }, document(title.trim_end_matches(".json")))
                }),
            )
            .route(
                "/anime/:id",
                get(move |Path(id): Path<String>| async move {
                    let title = on_simkl(&id).map(|season| {
                        let mut ids = json!({"simkl":id.parse::<u64>().unwrap(),"tvdb":season.show.trim_start_matches(|c: char| !c.is_ascii_digit()).parse::<u64>().unwrap().to_string()});
                        if season.show.starts_with("tt") {
                            ids["imdb"] = json!(season.show);
                        }
                        ids[season.id.split_once(':').unwrap().0] = json!(id);
                        json!({"title":"Counted Show","type":"anime","anime_type":"tv","ids":ids})
                    });
                    answer(&titles, title)
                }),
            )
            .route(
                "/anime/episodes/:id",
                get(move |Path(id): Path<String>| async move {
                    let rows = on_simkl(&id).map(|season| {
                        (1..=season.count)
                            .map(|own| {
                                let (shown, episode) = season.shown(own);
                                json!({"type":"episode","episode":own,"aired":true,"title":format!("Simkl {own}"),"tvdb":{"season":shown,"episode":episode},"ids":{"simkl_id":id.parse::<u64>().unwrap() * 100 + u64::from(own)}})
                            })
                            .collect::<Vec<_>>()
                    });
                    answer(&episodes, rows.map(Value::Array))
                }),
            )
            .route(
                "/redirect",
                get(move |Query(query): Query<HashMap<String, String>>| async move {
                    if redirects.load(Ordering::SeqCst) {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    let season = SEASONS.into_iter().find(|season| {
                        let (namespace, value) = season.id.split_once(':').unwrap();
                        season.on_simkl && query.get(namespace).is_some_and(|asked| asked == value)
                    });
                    crate::simkl::redirect::fixture::answer(&season.map(|season| format!("anime/{}/counted-show", season.number())).unwrap_or_default())
                }),
            )
            .fallback(|method: axum::http::Method, uri: axum::http::Uri| async move {
                if crate::test_support::is_port_probe(&method, uri.path()) {
                    StatusCode::OK
                } else {
                    StatusCode::NOT_FOUND
                }
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let task = crate::test_support::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let mut app = fixture();
        app.addons = app.addons.clone().for_account(1);
        app.addons.allow_test_loopback = true;
        app.addons.page_deadline = Duration::from_secs(600);
        app.simkl = Arc::new(Service::fixture(&address));
        for (id, name, prefixes) in [(4, "Shows", json!(["tt"])), (ADDON, "Anime", json!(["mal", "kitsu", "anilist", "anidb"]))] {
            let manifest = json!({"id":name,"name":name,"resources":["meta"],"types":["series"],"idPrefixes":prefixes});
            app.db
                .lock()
                .unwrap()
                .execute(
                    "INSERT INTO addons(id,name,manifest_url,manifest,account_id) VALUES(?1,?2,?3,?4,1)",
                    params![id, name, format!("{address}/a/{id}/manifest.json"), manifest.to_string()],
                )
                .unwrap();
        }
        encrypt_fixture_sources(&app);
        Self { app, address, simkl_down, addon_down, task }
    }

    /// Nothing answers from a cache afterwards, nor from a refresh that began before.
    pub(super) async fn set(&mut self, simkl: bool, addon: bool) {
        releases::wait(&self.app, 1).await;
        self.simkl_down.store(!simkl, Ordering::SeqCst);
        self.addon_down.store(!addon, Ordering::SeqCst);
        self.app.simkl = Arc::new(Service::fixture(&self.address));
        self.app.addons.forget_responses();
    }

    fn remove_addon(&self) {
        assert_eq!(self.app.db.lock().unwrap().execute("DELETE FROM addons WHERE id=?1", [ADDON]).unwrap(), 1);
    }

    pub(super) async fn page(&self, season: Season) -> Vec<Value> {
        let path = format!("/api/meta/series/{}?provider_id=stremio&addon_id={ADDON}&limit=128&offset=0", season.id);
        call(&self.app, "GET", &path, Value::Null).await["episodes"].as_array().unwrap().clone()
    }

    pub(super) async fn card(&self, season: Season, own: u32) -> Value {
        let page = self.page(season).await;
        let shown = season.shown(own);
        page.iter()
            .find(|card| card["identity"]["id"] == season.own_id(own))
            .or_else(|| page.iter().find(|card| numbers(card) == shown))
            .unwrap_or_else(|| panic!("{season:?} {own}: {:?}", page.iter().map(brief).collect::<Vec<_>>()))
            .clone()
    }

    pub(super) async fn play(&self, scoped: bool, card: &Value, position: u64) -> Result<(), String> {
        let (status, reply) = play(&self.app, scoped, card, position).await;
        (status == StatusCode::OK).then_some(()).ok_or(format!("{} at {position} refused: {status} {reply}", brief(card)))
    }

    async fn entries(&self) -> Vec<Value> {
        releases::wait(&self.app, 1).await;
        call(&self.app, "GET", "/api/profiles/1/home", Value::Null).await;
        releases::wait(&self.app, 1).await;
        call(&self.app, "GET", "/api/profiles/1/continue", Value::Null).await["entries"].as_array().unwrap().clone()
    }

    pub(super) async fn only_entry(&self) -> Result<Value, String> {
        let mut entries = self.entries().await;
        if entries.len() != 1 {
            let listed: Vec<String> = entries.iter().map(|entry| format!("{} {}", entry["status"], brief(&entry["card"]))).collect();
            return Err(format!("{} entries: {listed:?}", entries.len()));
        }
        Ok(entries.remove(0))
    }

    pub(super) async fn resumes_at(&self, position: u64) -> Result<(), String> {
        let entry = self.only_entry().await?;
        if entry["status"] != "Resume" || entry["record"]["position_millis"] != position {
            return Err(format!("{} {} at {} instead of {position}", entry["status"], brief(&entry["card"]), entry["record"]["position_millis"]));
        }
        Ok(())
    }

    pub(super) async fn offers_after(&self, season: Season, own: u32) -> Result<(), String> {
        let entry = self.only_entry().await?;
        let offered = format!("{} {}", entry["status"], brief(&entry["card"]));
        if entry["status"] != "Next" || numbers(&entry["card"]) != season.shown(own + 1) {
            return Err(format!("offers {offered}"));
        }
        let card = &entry["card"];
        let body = json!({"identity":card["identity"],"parent_identity":card["parent_identity"],"metadata_origin":card["metadata_origin"],"card":card});
        let (status, following) = request(&self.app, "member-token-1", "POST", "/api/profiles/1/continue/next", body).await;
        if status != StatusCode::OK || following["status"] != "Next" || numbers(&following["item"]) != season.shown(own + 2) {
            return Err(format!("offers {offered}, which cannot be opened: {status} {following}"));
        }
        self.play(true, card, 20_000).await?;
        self.resumes_at(20_000).await
    }

    fn position(&self, card: &Value) -> f64 {
        let card = serde_json::from_value(card.clone()).unwrap();
        scoped_library::resume_outcome_db(&self.app.db.lock().unwrap(), 1, &card).map_or(-1.0, |outcome| outcome.position)
    }

    async fn shows(&self, season: Season, own: u32, position: u64) -> Result<(), String> {
        let card = self.card(season, own).await;
        let (progress, resumed) = (&card["progress"], self.position(&card));
        if *progress != json!(position as f64 / 100_000.0) || resumed != position as f64 / 1000.0 {
            return Err(format!("the page shows {} at {progress} and resumes at {resumed} instead of {position}", brief(&card)));
        }
        Ok(())
    }
}

fn changed(before: &BTreeMap<String, Value>, app: &App) -> Vec<String> {
    let after = stored(app);
    before.iter().filter(|(id, row)| after.get(*id) != Some(row)).map(|(id, _)| id.clone()).collect()
}

fn untouched(before: &BTreeMap<String, Value>, app: &App) -> Result<(), String> {
    let changed = changed(before, app);
    changed.is_empty().then_some(()).ok_or(format!("changed {changed:?}"))
}

fn under_the_season(before: &BTreeMap<String, Value>, app: &App, scoped: bool, season: Season, own: u32) -> Result<(), String> {
    untouched(before, app)?;
    let new: Vec<String> = stored(app).into_keys().filter(|id| !before.contains_key(id)).collect();
    let id = format!(" {}", season.own_id(own));
    match new.as_slice() {
        [row] if row.ends_with(&id) && row.starts_with("progress ") != scoped && !row.starts_with("shared ") => Ok(()),
        _ => Err(format!("new rows {new:?}")),
    }
}

pub(super) type Found = Vec<Result<(), String>>;

/// More cases at once make each request slow enough to miss a deadline of the server.
const CASES_AT_ONCE: usize = 8;

pub(super) async fn check<Case, Checked: Future<Output = (String, Found)>>(cases: Vec<Case>, run: impl Fn(Stack, Case) -> Checked) {
    let run = &run;
    let cases = cases.into_iter().map(|case| async move { run(Stack::new().await, case).await });
    let checked: Vec<(String, Found)> = futures::stream::iter(cases).buffered(CASES_AT_ONCE).collect().await;
    let wrong = checked.into_iter().flat_map(|(case, found)| found.into_iter().filter_map(Result::err).map(move |found| format!("{case}: {found}")));
    none(wrong.collect());
}

pub(super) fn label(season: Season, own: u32, scoped: bool) -> String {
    format!("{} {own} {}", season.id, if scoped { "scoped" } else { "legacy" })
}

pub(super) fn each(cases: &[(Season, u32)]) -> Vec<(Season, u32, bool)> {
    cases.iter().flat_map(|(season, own)| [true, false].map(|scoped| (*season, *own, scoped))).collect()
}

#[tokio::test]
async fn an_episode_played_from_a_mapped_season_is_the_shows_and_offers_the_next() {
    check(each(&MAPPED), |stack, (season, own, scoped)| async move {
        let app = &stack.app;
        season.finish_earlier(app, scoped, own);
        let before = stored(app);
        let card = stack.card(season, own).await;
        let mut found = vec![stack.play(scoped, &card, 40_000).await, stack.shows(season, own, 40_000).await, stack.resumes_at(40_000).await];
        found.push(stack.play(scoped, &card, 95_000).await);
        found.push(only_stored(app, scoped, &season.shown_id(own), season.shown(own), before));
        found.push(stack.offers_after(season, own).await);
        (label(season, own, scoped), found)
    })
    .await;
}

#[tokio::test]
async fn an_earlier_episode_of_the_show_played_from_the_seasons_page_offers_the_season() {
    check(each(&[(SHIFTED, 1), (UNNAMED, 1), (SPLIT, 1)]), |stack, (season, own, scoped)| async move {
        let page = stack.page(season).await;
        let at = page.iter().position(|card| numbers(card) == season.shown(own)).unwrap();
        let mut found = vec![stack.play(scoped, &page[at - 1], 95_000).await];
        found.push(stack.only_entry().await.and_then(|entry| {
            let next = numbers(&entry["card"]) == season.shown(own) && entry["status"] == "Next";
            next.then_some(()).ok_or(format!("{} {}", entry["status"], brief(&entry["card"])))
        }));
        (label(season, own, scoped), found)
    })
    .await;
}

#[tokio::test]
async fn a_season_without_a_mapping_keeps_its_episodes() {
    check(each(&WITHOUT_MAPPING), |stack, (season, own, scoped)| async move {
        let app = &stack.app;
        season.finish_earlier(app, scoped, own);
        let before = stored(app);
        let card = stack.card(season, own).await;
        let mut found = vec![
            stack.play(scoped, &card, 40_000).await,
            under_the_season(&before, app, scoped, season, own),
            stack.shows(season, own, 40_000).await,
            stack.resumes_at(40_000).await,
        ];
        found.push(stack.play(scoped, &card, 95_000).await);
        found.push(under_the_season(&before, app, scoped, season, own));
        found.push(stack.only_entry().await.and_then(|entry| {
            let next = entry["status"] == "Next" && entry["card"]["identity"]["id"] == season.own_id(own + 1);
            next.then_some(()).ok_or(format!("offers {} {}", entry["status"], brief(&entry["card"])))
        }));
        (label(season, own, scoped), found)
    })
    .await;
}

#[tokio::test]
async fn an_episode_started_while_simkl_is_down_goes_on_once_it_is_back() {
    check(each(&MAPPED), |mut stack, (season, own, scoped)| async move {
        season.finish_earlier(&stack.app, scoped, own);
        let before = stored(&stack.app);
        stack.set(false, true).await;
        let old = stack.card(season, own).await;
        let mut found = vec![
            stack.play(scoped, &old, 40_000).await,
            under_the_season(&before, &stack.app, scoped, season, own),
            stack.shows(season, own, 40_000).await,
        ];
        if season.names_show {
            found.push(stack.resumes_at(40_000).await);
        }
        stack.set(true, true).await;
        found.push(stack.shows(season, own, 40_000).await);
        if season.names_show {
            found.push(stack.resumes_at(40_000).await);
        }
        let card = stack.card(season, own).await;
        found.push(stack.play(scoped, &old, 50_000).await);
        found.push(stack.shows(season, own, 50_000).await);
        found.push(stack.resumes_at(50_000).await);
        found.push(stack.play(scoped, &card, 95_000).await);
        found.push(untouched(&before, &stack.app));
        let count = stored(&stack.app).get(&key(scoped, &season.shown_id(own))).map(|row| row[if scoped { "times_watched" } else { "count" }].clone());
        found.push((count == Some(json!(1))).then_some(()).ok_or(format!("counted {count:?}")));
        found.push(stack.offers_after(season, own).await);
        (label(season, own, scoped), found)
    })
    .await;
}

#[tokio::test]
async fn an_episode_goes_on_while_simkl_or_the_addon_is_down() {
    let cases = each(&MAPPED).into_iter().flat_map(|case| [(case, "Simkl"), (case, "the add-on")]).collect();
    check(cases, |mut stack, ((season, own, scoped), down)| async move {
        let addon = down == "Simkl";
        season.finish_earlier(&stack.app, scoped, own);
        let before = stored(&stack.app);
        let card = stack.card(season, own).await;
        let mut found = vec![stack.play(scoped, &card, 40_000).await, stack.resumes_at(40_000).await];
        stack.set(!addon, addon).await;
        if addon {
            found.push(stack.shows(season, own, 40_000).await);
        }
        found.push(stack.play(scoped, &card, 50_000).await);
        found.push(stack.resumes_at(50_000).await);
        if addon {
            let card = stack.card(season, own).await;
            found.push(stack.play(scoped, &card, 60_000).await);
            found.push(stack.resumes_at(60_000).await);
        }
        let left = if addon { 60_000 } else { 50_000 };
        stack.set(true, true).await;
        found.push(stack.shows(season, own, left).await);
        found.push(stack.resumes_at(left).await);
        found.push(stack.play(scoped, &card, 95_000).await);
        found.push(untouched(&before, &stack.app));
        found.push(stack.offers_after(season, own).await);
        (format!("{} without {down}", label(season, own, scoped)), found)
    })
    .await;
}

#[tokio::test]
async fn a_season_removed_from_continue_stays_removed_when_its_place_becomes_known_until_it_is_played_again() {
    check(each(&[(SHIFTED, 1), (UNNAMED, 1), (SPLIT, 13), (NO_PAGE, 1)]), |mut stack, (season, own, scoped)| async move {
        stack.set(false, true).await;
        if season.names_show {
            season.finish_earlier(&stack.app, scoped, own);
        }
        let mut found = vec![stack.play(scoped, &stack.card(season, own).await, 40_000).await];
        match stack.only_entry().await {
            Err(error) => found.push(Err(error)),
            Ok(entry) => {
                let card = &entry["card"];
                let mut body = json!({"identity":card["identity"],"parent_identity":card["parent_identity"],"hidden":true});
                if !card["metadata_origin"].is_null() {
                    body["metadata_origin"] = card["metadata_origin"].clone();
                    body["card"] = card.clone();
                }
                let (status, reply) = request(&stack.app, "member-token-1", "PUT", "/api/profiles/1/continue/visibility", body).await;
                found.push((status == StatusCode::OK).then_some(()).ok_or(format!("not removed: {status} {reply}")));
                let left = |entries: Vec<Value>, when: &str| {
                    entries.is_empty().then_some(()).ok_or(format!("{when}: {:?}", entries.iter().map(|entry| brief(&entry["card"])).collect::<Vec<_>>()))
                };
                found.push(left(stack.entries().await, "after the removal"));
                stack.set(true, true).await;
                stack.page(season).await;
                found.push(left(stack.entries().await, "with Simkl back"));
                anime_show_migration::run(&stack.app).await.unwrap();
                found.push(left(stack.entries().await, "after the start-up move"));
                found.push(stack.play(scoped, &stack.card(season, own).await, 10_000).await);
                found.push(stack.only_entry().await.map(|_| ()).map_err(|error| format!("played again: {error}")));
            }
        }
        (label(season, own, scoped), found)
    })
    .await;
}

#[tokio::test]
async fn a_show_only_the_request_names_is_not_the_seasons() {
    let cases = [true, false].into_iter().flat_map(|scoped| [(scoped, true), (scoped, false)]).collect();
    check(cases, |mut stack, (scoped, known)| async move {
        let page = stack.card(SHIFTED, 1).await;
        let mut card = page.clone();
        for title in ["identity", "parent_identity"] {
            for id in card[title]["ids"].as_array_mut().unwrap() {
                match id["namespace"].as_str().unwrap() {
                    "imdb" => id["value"] = json!(NO_PAGE.show),
                    "tvdb" => id["value"] = json!(NO_PAGE.show[2..]),
                    _ => {}
                }
            }
        }
        if !known {
            forget_places(&stack.app);
        }
        stack.set(true, !scoped).await;
        let mut found = vec![stack.play(scoped, &card, 40_000).await];
        found.push(if scoped {
            under_the_season(&BTreeMap::new(), &stack.app, true, SHIFTED, 1)
        } else {
            let rows: Vec<String> = stored(&stack.app).into_keys().collect();
            (rows == [key(false, &SHIFTED.shown_id(1))]).then_some(()).ok_or(format!("saved as {rows:?}"))
        });
        stack.set(true, true).await;
        found.push((stack.card(SHIFTED, 1).await["identity"] == page["identity"]).then_some(()).ok_or("the page names another show".into()));
        (format!("scoped={scoped} known={known}"), found)
    })
    .await;
}

pub(super) fn forget_places(app: &App) {
    let _ = app.db.lock().unwrap().execute("DELETE FROM anime_season_places", []);
}

fn places(app: &App) -> Vec<String> {
    let db = app.db.lock().unwrap();
    let mut query = db.prepare("SELECT release FROM anime_season_places ORDER BY release").unwrap();
    let releases = query.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    releases
}

/// An imported watched mark names nothing but the title and the numbers.
fn only_numbers_in_context(app: &App, id: &str) {
    let change = "UPDATE progress SET context=json_remove(context,'$.engine_identity','$.engine_parent_identity','$.engine_provider_id') WHERE id=?1";
    app.db.lock().unwrap().execute(change, [id]).unwrap();
}

async fn kept(stack: &Stack, scoped: bool, season: Season, own: u32, at: u64) {
    let app = &stack.app;
    if !scoped {
        return finished(app, false, season.id, &season.own_id(own), (Some(1), own), at);
    }
    let origin: viptv_engine::origin::MetadataOrigin = serde_json::from_value(stack.card(season, own).await["metadata_origin"].clone()).unwrap();
    let identity = json!({"id":season.own_id(own),"kind":"series","ids":[],"episode":{"order":"aired","season":1,"episode":own},"edition":null});
    let parent = json!({"id":season.id,"kind":"series","ids":[],"episode":null,"edition":null});
    let provider = origin.connection_id.clone().unwrap();
    let card = json!({"identity":identity,"parent_identity":parent,"metadata_origin":origin,"provider_id":provider,"title":format!("Own {own}"),"badges":[]});
    let value = json!({"identity":identity,"parent_identity":parent,"metadata_origin":origin,"provider_id":provider,"title":format!("Own {own}"),"poster":null,"landscape":null,"position_millis":100_000,"duration_millis":100_000,"updated_at_millis":at,"completed_at_millis":at,"times_watched":1,"presentation":card,"_current_completed":true});
    let lookup = origin.key().unwrap();
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO engine_scoped_records(profile_id,record_kind,identity_scope,kind,identity_id,lookup_origin,lookup_id,lookup_identity,value,added_at_millis,updated_at_millis,verified) VALUES(1,'playback',?1,'series',?2,?1,?2,?3,?4,NULL,?5,1)",
            params![lookup, season.own_id(own), identity.to_string(), value.to_string(), at],
        )
        .unwrap();
}

#[tokio::test]
async fn rows_kept_under_a_season_move_to_the_show_once_its_place_is_known() {
    check(each(&MAPPED), |mut stack, (season, own, scoped)| async move {
        season.finish_earlier(&stack.app, scoped, own);
        let before = stored(&stack.app);
        kept(&stack, scoped, season, own, millis_ago(2)).await;
        forget_places(&stack.app);
        let held = stored(&stack.app);
        stack.set(false, true).await;
        anime_show_migration::run(&stack.app).await.unwrap();
        let mut found = vec![(stored(&stack.app) == held).then_some(()).ok_or(format!("moved without Simkl to {:?}", stored(&stack.app).keys()))];
        stack.set(true, true).await;
        anime_show_migration::run(&stack.app).await.unwrap();
        let moved = stored(&stack.app);
        anime_show_migration::run(&stack.app).await.unwrap();
        found.push((stored(&stack.app) == moved).then_some(()).ok_or("moved again at the next start".into()));
        found.push(only_stored(&stack.app, scoped, &season.shown_id(own), season.shown(own), before));
        found.push(stack.offers_after(season, own).await);
        (label(season, own, scoped), found)
    })
    .await;
}

#[derive(Debug, PartialEq)]
struct Row {
    position: f64,
    duration: f64,
    at: i64,
    watched: bool,
    count: u64,
}

fn progress(app: &App) -> BTreeMap<String, Row> {
    let db = app.db.lock().unwrap();
    let mut query = db
        .prepare("SELECT p.id,p.position,p.duration,p.updated_at,p.context,COALESCE(c.count,0) FROM progress p LEFT JOIN engine_watch_counts c ON c.profile_id=p.profile_id AND c.type=p.type AND c.id=p.id")
        .unwrap();
    let rows = query
        .query_map([], |row| {
            let (position, duration): (f64, f64) = (row.get(1)?, row.get(2)?);
            let context: Value = serde_json::from_str(&row.get::<_, String>(4)?).unwrap();
            let watched = crate::library::watched(&json!({"position":position,"duration":duration}), &context);
            Ok((row.get(0)?, Row { position, duration, at: row.get(3)?, watched, count: row.get(5)? }))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    rows
}

fn imported_row(app: &App, title: &str, id: &str, numbers: (u32, u32), position: f64, at: i64, marked: bool) {
    let undated = at == 0;
    let mut context = json!({"series_id":title,"season":numbers.0,"episode":numbers.1});
    if marked {
        context["stremio_import_watched"] = json!(true);
    }
    if marked && (undated || position == 1400.0) {
        context["watched_override"] = json!(true);
    }
    if undated {
        context["stremio_completion_only"] = json!(true);
        context["stremio_watch_date_unknown"] = json!(true);
    }
    app.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(1,?1,'series','Counted Show',NULL,?2,?3,?4,?5,?6)",
            params![id, position, if undated { 0.0 } else { 1400.0 }, at, context.to_string(), title],
        )
        .unwrap();
}

#[tokio::test]
async fn twelve_imported_marks_move_to_an_empty_show_as_they_are() {
    let stack = Stack::new().await;
    let app = &stack.app;
    for own in 1..=SHIFTED.count {
        let (position, at, marked) = match own {
            11 => (1400.0, 1_700_000_000, true),
            12 => (300.0, 1_700_000_500, false),
            _ => (0.0, 0, true),
        };
        imported_row(app, SHIFTED.id, &SHIFTED.own_id(own), (1, own), position, at, marked);
    }
    let expected: BTreeMap<String, Row> = progress(app)
        .into_iter()
        .map(|(id, row)| {
            let own = id.rsplit_once(':').unwrap().1.parse().unwrap();
            (SHIFTED.shown_id(own), row)
        })
        .collect();
    assert_eq!(expected.values().filter(|row| row.watched).count(), 11);

    anime_show_migration::run(app).await.unwrap();

    assert_eq!(progress(app), expected);
    anime_show_migration::run(app).await.unwrap();
    assert_eq!(progress(app), expected, "the next start changes nothing");
}

#[tokio::test]
async fn an_imported_resume_still_names_the_last_watched_episode_after_the_move() {
    let stack = Stack::new().await;
    let app = &stack.app;
    let at = 1_700_000_000;
    imported_row(app, SHIFTED.id, &SHIFTED.own_id(2), (1, 2), 300.0, at, true);
    imported_row(app, SHIFTED.id, &SHIFTED.own_id(4), (1, 4), 0.0, 0, true);
    let marker = |id: &str| {
        let db = app.db.lock().unwrap();
        let context: String = db.query_row("SELECT context FROM progress WHERE id=?1", [id], |r| r.get(0)).unwrap();
        serde_json::from_str::<Value>(&context).unwrap()["stremio_continuation"].clone()
    };
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE progress SET context=json_set(context,'$.stremio_continuation',json(?2)) WHERE id=?1",
            params![SHIFTED.own_id(2), json!({"id":SHIFTED.own_id(4),"activity_at":at}).to_string()],
        )
        .unwrap();

    anime_show_migration::run(app).await.unwrap();

    assert_eq!(marker(&SHIFTED.shown_id(2)), json!({"id":SHIFTED.shown_id(4),"activity_at":at}));
}

#[tokio::test]
async fn imported_marks_join_a_show_that_already_has_newer_rows() {
    let stack = Stack::new().await;
    let app = &stack.app;
    let under_season = |own: u32, position, at, marked| imported_row(app, SHIFTED.id, &SHIFTED.own_id(own), (1, own), position, at, marked);
    let under_show = |own: u32, position, at, marked| imported_row(app, SHIFTED.show, &SHIFTED.shown_id(own), SHIFTED.shown(own), position, at, marked);
    let (old, new) = (1_700_000_000, 1_700_100_000);
    under_season(1, 0.0, 0, true);
    under_show(1, 1400.0, new, true);
    under_season(2, 0.0, 0, true);
    under_show(2, 700.0, new, false);
    under_season(3, 700.0, new, false);
    under_show(3, 0.0, 0, true);
    under_season(4, 700.0, new, false);
    under_show(4, 300.0, old, false);
    under_season(5, 300.0, old, false);
    under_show(5, 700.0, new, false);
    under_season(6, 0.0, 0, true);
    under_season(7, 0.0, 0, true);
    under_show(7, 0.0, new, false);
    under_season(8, 300.0, old, true);
    under_show(8, 700.0, new, false);
    app.db
        .lock()
        .unwrap()
        .execute(
            "UPDATE progress SET context=json_set(context,'$.watched_override',json('false'),'$.progress_corrected',json('true'),'$.progress_corrected_at',?2) WHERE id=?1",
            params![SHIFTED.shown_id(7), new * 1000],
        )
        .unwrap();

    anime_show_migration::run(app).await.unwrap();

    let expected: BTreeMap<String, (f64, i64, bool)> = [
        (1, (1400.0, new, true)),
        (2, (700.0, new, true)),
        (3, (700.0, new, true)),
        (4, (700.0, new, false)),
        (5, (700.0, new, false)),
        (6, (0.0, 0, true)),
        (7, (0.0, new, false)),
        (8, (700.0, new, true)),
    ]
    .into_iter()
    .map(|(own, row)| (SHIFTED.shown_id(own), row))
    .collect();
    let found: BTreeMap<String, (f64, i64, bool)> =
        progress(app).into_iter().map(|(id, row)| (id, (row.position, row.at, row.watched))).collect();
    assert_eq!(found, expected);
}

#[tokio::test]
async fn rows_of_a_season_without_a_mapping_stay_at_the_start() {
    check(each(&WITHOUT_MAPPING), |stack, (season, own, scoped)| async move {
        season.finish_earlier(&stack.app, scoped, own);
        kept(&stack, scoped, season, own, millis_ago(2)).await;
        let held = stored(&stack.app);
        anime_show_migration::run(&stack.app).await.unwrap();
        (label(season, own, scoped), vec![(stored(&stack.app) == held).then_some(()).ok_or(format!("moved to {:?}", stored(&stack.app).keys()))])
    })
    .await;
}

#[tokio::test]
async fn a_season_no_addon_serves_is_placed_by_simkl_alone() {
    let cases = [(SHIFTED, 1), (UNNAMED, 1), (SPLIT, 13), (NO_PAGE, 1), (SEASON_IN_ID, 1), (UNMAPPED, 1), (UNMAPPED_NO_PAGE, 1)];
    check(each(&cases), |mut stack, (season, own, scoped)| async move {
        season.finish_earlier(&stack.app, scoped, own);
        let before = stored(&stack.app);
        let card = serde_json::from_value(stack.card(season, own).await).unwrap();
        kept(&stack, scoped, season, own, millis_ago(2)).await;
        only_numbers_in_context(&stack.app, &season.own_id(own));
        forget_places(&stack.app);
        stack.remove_addon();
        let held = stored(&stack.app);
        let mut found = Vec::new();
        for (simkl, when) in [(false, "without Simkl"), (true, "with Simkl"), (false, "without Simkl again")] {
            stack.set(simkl, true).await;
            anime_show_migration::run(&stack.app).await.unwrap();
            let moved = season.on_simkl && when != "without Simkl";
            let rows = if moved {
                only_stored(&stack.app, scoped, &season.shown_id(own), season.shown(own), before.clone())
            } else {
                (stored(&stack.app) == held).then_some(()).ok_or(format!("moved to {:?}", stored(&stack.app).keys()))
            };
            found.push(rows.map_err(|error| format!("{when}: {error}")));
            let placed = places(&stack.app);
            found.push((placed.iter().eq(moved.then_some(season.id))).then_some(()).ok_or(format!("{when}: places {placed:?}")));
            let read = scoped_library::resume_outcome_db(&stack.app.db.lock().unwrap(), 1, &card).unwrap().record.map(|key| key.2);
            let expected = if moved { season.shown_id(own) } else { season.own_id(own) };
            found.push((read.as_ref() == Some(&expected)).then_some(()).ok_or(format!("{when}: reads {read:?} instead of {expected}")));
        }
        (label(season, own, scoped), found)
    })
    .await;
}

#[tokio::test]
async fn a_season_and_its_show_answer_with_the_newer_state_of_an_episode() {
    let stack = Stack::new().await;
    let mut wrong = Vec::new();
    for (season, own, scoped) in each(&MAPPED) {
        for (under_season, under_show) in [(40, None), (40, Some(30)), (30, Some(40))] {
            clear(&stack.app);
            stack.page(season).await;
            kept(&stack, scoped, season, own, millis_ago(under_season)).await;
            if let Some(hours) = under_show {
                let (number, episode) = season.shown(own);
                finished(&stack.app, scoped, season.show, &season.shown_id(own), (Some(number), episode), millis_ago(hours));
            }
            let card: viptv_engine::presentation::Card = serde_json::from_value(stack.card(season, own).await).unwrap();
            let record = scoped_library::resume_outcome_db(&stack.app.db.lock().unwrap(), 1, &card).unwrap().record;
            let newest = if under_show.is_some_and(|hours| hours < under_season) { season.shown_id(own) } else { season.own_id(own) };
            if record.as_ref().map(|key| &key.2) != Some(&newest) {
                wrong.push(format!("{} season={under_season}h show={under_show:?}h: reads {:?}", label(season, own, scoped), record.map(|key| key.2)));
            }
        }
    }
    none(wrong);
}

#[tokio::test]
async fn a_season_saved_before_its_show_was_known_becomes_the_show() {
    let mut stack = Stack::new().await;
    let mut wrong = Vec::new();
    for season in [UNNAMED, SHIFTED, SPLIT] {
        clear(&stack.app);
        stack.set(false, true).await;
        let path = format!("/api/meta/series/{}?provider_id=stremio&addon_id={ADDON}", season.id);
        let mut card = call(&stack.app, "GET", &path, Value::Null).await["item"].clone();
        card["identity"]["ids"] = json!([]);
        let origin: viptv_engine::origin::MetadataOrigin = serde_json::from_value(card["metadata_origin"].clone()).unwrap();
        stack
            .app
            .db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO engine_scoped_records(profile_id,record_kind,identity_scope,kind,identity_id,lookup_origin,lookup_id,lookup_identity,value,added_at_millis,updated_at_millis,verified) VALUES(1,'favorite',?1,'series',?2,?1,?2,?3,?4,5,5,1)",
                params![origin.key().unwrap(), season.id, card["identity"].to_string(), card.to_string()],
            )
            .unwrap();
        stack.set(true, true).await;
        anime_show_migration::run(&stack.app).await.unwrap();
        anime_show_migration::run(&stack.app).await.unwrap();
        let saved: Vec<String> = stored(&stack.app).into_keys().collect();
        if saved != [format!("shared {}", season.show)] {
            wrong.push(format!("{}: saved as {saved:?}", season.id));
        }
    }
    none(wrong);
}
