use super::anime_show_identity::{call, stack_with_seasons};
use super::*;
use crate::engine_v3::{anime_show_migration, continuation::releases, scoped_library};
use crate::util::now;
use std::collections::BTreeMap;

/// Simkl id, show, number of episodes, the show's (season, episode) of the first one, episodes in that season.
const RELEASES: [(u64, &str, u32, (u32, u32), u32); 13] = [
    (8001, "tt7770001", 12, (1, 1), 12),
    (8002, "tt7770001", 12, (2, 1), 12),
    (8003, "tt7770001", 24, (1, 1), 12),
    (8004, "tt7770003", 24, (1, 13), 36),
    (8012, "tt7770002", 12, (2, 1), 12),
    (8014, "tt7770004", 24, (1, 13), 36),
    (NO_EPISODES, "tt7770001", 12, (2, 1), 12),
    (NO_TITLE, "tt7770001", 12, (2, 1), 12),
    (NO_SHOW, "tt7770004", 24, (1, 13), 36),
    (NO_IMDB, "tt7770005", 12, (2, 1), 12),
    (8032, "tt7770002", 12, (2, 1), 12),
    (8034, "tt7770004", 24, (1, 13), 36),
    (8044, "tt7770004", 24, (1, 13), 36),
];
const NO_EPISODES: u64 = 8021;
const NO_TITLE: u64 = 8022;
const NO_SHOW: u64 = 8024;
const NO_IMDB: u64 = 8042;
/// The add-on already has one episode more than Simkl.
const AHEAD: [u64; 2] = [8032, 8034];
/// The add-on uses the show's numbers itself.
const SHOW_NUMBERED: u64 = 8044;

fn shown((season, episode): (u32, u32), length: u32, number: u32) -> (u32, u32) {
    let index = episode + number - 2;
    (season + index / length, index % length + 1)
}

pub(super) fn video(id: String, season: u32, episode: u32, name: String) -> Value {
    json!({"id":id,"season":season,"episode":episode,"name":name,"released":"2020-01-01T00:00:00.000Z"})
}

pub(super) fn document(id: &str) -> Option<Value> {
    if let Some((_, seasons)) = [("tt7770001", &[12, 12][..]), ("tt7770003", &[36][..])].iter().find(|show| show.0 == id) {
        let videos: Vec<Value> = (1..)
            .zip(*seasons)
            .flat_map(|(season, count)| (1..=*count).map(move |episode| (season, episode)))
            .map(|(season, episode)| video(format!("{id}:{season}:{episode}"), season, episode, format!("Show {season}x{episode}")))
            .collect();
        return Some(json!({"meta":{"id":id,"type":"series","name":"Shifted Show","videos":videos}}));
    }
    let (release, own): (u64, String) = match id.strip_prefix("simkl:anime:") {
        Some(simkl) => (simkl.parse().ok()?, format!("{id}:1")),
        None => (id.strip_prefix("mal:8")?.parse().ok()?, id.to_owned()),
    };
    let (_, show, count, first, length) = RELEASES.into_iter().find(|entry| entry.0 == release)?;
    let videos: Vec<Value> = (1..=count + u32::from(AHEAD.contains(&release)))
        .map(|number| {
            let used = if release == SHOW_NUMBERED { shown(first, length, number).1 } else { number };
            video(format!("{own}:{used}"), 1, used, format!("Own {number}"))
        })
        .collect();
    let mut meta = json!({"id":id,"type":"series","name":"Shifted Show","videos":videos});
    if release != NO_IMDB {
        meta["imdb_id"] = json!(show);
    }
    Some(json!({"meta":meta}))
}

pub(super) fn simkl_title(id: &str) -> Option<Value> {
    let (id, show, ..) = RELEASES.into_iter().find(|entry| entry.0.to_string() == id && entry.0 != NO_TITLE)?;
    let mut ids = json!({"simkl":id,"mal":80000 + id});
    if id != NO_SHOW {
        ids["tvdb"] = json!(show[2..].parse::<u64>().unwrap());
        if id != NO_IMDB {
            ids["imdb"] = json!(show);
        }
    }
    Some(json!({"title":"Shifted Show","type":"anime","anime_type":"tv","ids":ids}))
}

pub(super) fn simkl_episodes(id: &str) -> Option<Value> {
    let (id, _, count, first, length) = RELEASES.into_iter().find(|entry| entry.0.to_string() == id && entry.0 != NO_EPISODES)?;
    Some(Value::Array(
        (1..=count)
            .map(|number| {
                let (season, episode) = shown(first, length, number);
                json!({"type":"episode","episode":number,"aired":true,"title":format!("Simkl {number}"),"tvdb":{"season":season,"episode":episode},"ids":{"simkl_id":id*100+u64::from(number)}})
            })
            .collect(),
    ))
}

async fn page(app: &App, title: &str) -> Vec<Value> {
    let mut cards = Vec::new();
    let mut offset = String::from("0");
    loop {
        let detail = call(app, "GET", &format!("/api/meta/series/{title}?provider_id=simkl&limit=128&offset={offset}"), Value::Null).await;
        cards.extend(detail["episodes"].as_array().unwrap().clone());
        match detail["next_cursor"].as_str() {
            Some(cursor) => offset = cursor.into(),
            None => return cards,
        }
    }
}

pub(super) fn numbers(card: &Value) -> (u32, u32) {
    let episode = &card["identity"]["episode"];
    (episode["season"].as_u64().unwrap() as u32, episode["episode"].as_u64().unwrap() as u32)
}

pub(super) fn brief(card: &Value) -> String {
    let (season, episode) = numbers(card);
    format!("{}@{season}:{episode} {}", card["identity"]["id"].as_str().unwrap(), card["title"].as_str().unwrap())
}

#[derive(Clone, Copy, Debug)]
struct Case {
    release: u64,
    own: u32,
}
impl Case {
    fn title(self) -> String {
        format!("simkl:anime:{}", self.release)
    }

    fn row(self) -> (u64, &'static str, u32, (u32, u32), u32) {
        RELEASES.into_iter().find(|entry| entry.0 == self.release).unwrap()
    }

    fn show(self) -> &'static str {
        self.row().1
    }

    fn documented(self) -> bool {
        document(self.show()).is_some()
    }

    fn shown(self) -> (u32, u32) {
        let (_, _, _, first, length) = self.row();
        shown(first, length, self.own)
    }

    fn shown_id(self) -> String {
        let (season, episode) = self.shown();
        format!("{}:{season}:{episode}", self.show())
    }

    /// Its own number is also the show's number of another episode of this season.
    fn is_ambiguous(self) -> bool {
        self.release == 8014 && self.own == 13
    }

    /// Every episode of the show before this one.
    fn earlier(self) -> Vec<(u32, u32)> {
        let length = self.row().4;
        (1..=self.shown().0)
            .flat_map(|season| (1..=length).map(move |episode| (season, episode)))
            .filter(|numbers| *numbers < self.shown())
            .collect()
    }

    fn card(self, page: &[Value]) -> Value {
        let (season, episode) = self.shown();
        let name = if self.documented() { format!("Show {season}x{episode}") } else { format!("Own {}", self.own) };
        page.iter().find(|card| card["title"] == name).unwrap().clone()
    }
}

const SHIFTED: [Case; 6] = [
    Case { release: 8002, own: 1 },
    Case { release: 8003, own: 13 },
    Case { release: 8004, own: 1 },
    Case { release: 8012, own: 1 },
    Case { release: 8014, own: 1 },
    Case { release: 8014, own: 13 },
];

pub(super) fn millis_ago(hours: u64) -> u64 {
    (now() as u64 - hours * 3600) * 1000
}

pub(super) fn clear(app: &App) {
    app.db
        .lock()
        .unwrap()
        .execute_batch("DELETE FROM progress;DELETE FROM engine_scoped_records;DELETE FROM engine_verified_lookup_bindings;DELETE FROM engine_watch_counts;DELETE FROM continuation_releases;DELETE FROM continuation_cache;DELETE FROM simkl_import_entries;DELETE FROM queue_hidden;DELETE FROM queue_hidden_times;DELETE FROM engine_scoped_queue_hidden;DELETE FROM engine_scoped_queue_hidden_times;")
        .unwrap();
    let _ = app.db.lock().unwrap().execute("DELETE FROM anime_season_places", []);
}

pub(super) fn stored(app: &App) -> BTreeMap<String, Value> {
    let db = app.db.lock().unwrap();
    let mut query = db
        .prepare("SELECT 'progress '||p.id,json_object('position',position,'duration',duration,'updated_at',updated_at,'context',json(context),'count',(SELECT count FROM engine_watch_counts c WHERE c.profile_id=p.profile_id AND c.type=p.type AND c.id=p.id)) FROM progress p UNION ALL SELECT identity_scope||' '||identity_id,value FROM engine_scoped_records")
        .unwrap();
    query
        .query_map([], |r| Ok((r.get(0)?, serde_json::from_str(&r.get::<_, String>(1)?).unwrap())))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

pub(super) fn key(scoped: bool, id: &str) -> String {
    format!("{} {id}", if scoped { "shared" } else { "progress" })
}

/// A finished episode as the store holds it.
pub(super) fn finished(app: &App, scoped: bool, title: &str, id: &str, numbers: (Option<u32>, u32), at: u64) {
    let (season, episode) = numbers;
    let order = if season.is_some() { "aired" } else { "anidb" };
    let identity = json!({"id":id,"kind":"series","ids":[],"episode":{"order":order,"season":season,"episode":episode},"edition":null});
    let parent = json!({"id":title,"kind":"series","ids":[],"episode":null,"edition":null});
    let db = app.db.lock().unwrap();
    if scoped {
        let origin = json!({"provider_id":"simkl","connection_id":null,"incarnation":null});
        let card = json!({"identity":identity,"parent_identity":parent,"metadata_origin":origin,"provider_id":"simkl","title":id,"badges":[]});
        let value = json!({"identity":identity,"parent_identity":parent,"metadata_origin":origin,"provider_id":"simkl","title":id,"poster":null,"landscape":null,"position_millis":100_000,"duration_millis":100_000,"updated_at_millis":at,"completed_at_millis":at,"times_watched":1,"presentation":card,"_current_completed":true});
        db.execute(
            "INSERT INTO engine_scoped_records(profile_id,record_kind,identity_scope,kind,identity_id,lookup_origin,lookup_id,lookup_identity,value,added_at_millis,updated_at_millis,verified) VALUES(1,'playback','shared','series',?1,?2,?1,?3,?4,NULL,?5,1)",
            params![id, origin.to_string(), identity.to_string(), value.to_string(), at],
        )
        .unwrap();
        return;
    }
    let mut context = json!({"series_id":title,"episode":episode,"engine_identity":identity,"engine_parent_identity":parent,"engine_provider_id":"simkl"});
    if let Some(season) = season {
        context["season"] = json!(season);
    }
    db.execute(
        "INSERT INTO progress(profile_id,id,type,name,poster,position,duration,updated_at,context,title_id) VALUES(1,?1,'series',?1,NULL,100.0,100.0,?2,?3,?4)",
        params![id, (at / 1000) as i64, context.to_string(), title],
    )
    .unwrap();
    db.execute("INSERT INTO engine_watch_counts(profile_id,type,id,count) VALUES(1,'series',?1,1)", [id]).unwrap();
}

fn finish_earlier(app: &App, scoped: bool, case: Case) {
    for (index, (season, episode)) in case.earlier().into_iter().enumerate() {
        let id = format!("{}:{season}:{episode}", case.show());
        finished(app, scoped, case.show(), &id, (Some(season), episode), millis_ago(200) + index as u64 * 60_000);
    }
}

pub(super) async fn play(app: &App, scoped: bool, card: &Value, position: u64) -> (StatusCode, Value) {
    let (origin, presentation) = if scoped { (card["metadata_origin"].clone(), card.clone()) } else { (Value::Null, Value::Null) };
    request(app, "member-token-1", "PUT", "/api/profiles/1/progress", json!({"ended":false,"record":{"identity":card["identity"],"parent_identity":card["parent_identity"],"metadata_origin":origin,"provider_id":card["provider_id"],"title":card["title"],"poster":null,"landscape":null,"position_millis":position,"duration_millis":100_000,"updated_at_millis":0,"completed_at_millis":null,"presentation":presentation}})).await
}

fn only_finished(app: &App, scoped: bool, case: Case, before: BTreeMap<String, Value>) -> Result<(), String> {
    only_stored(app, scoped, &case.shown_id(), case.shown(), before)
}

/// The show's episode holds one watch and nothing else changed.
pub(super) fn only_stored(app: &App, scoped: bool, id: &str, shown: (u32, u32), mut before: BTreeMap<String, Value>) -> Result<(), String> {
    let mut after = stored(app);
    let Some(row) = after.remove(&key(scoped, id)) else {
        after.retain(|id, _| !before.contains_key(id));
        return Err(format!("not stored, new rows: {:?}", after.keys()));
    };
    let (done, count, held) = if scoped {
        (row["_current_completed"] == true, &row["times_watched"], &row["identity"]["episode"])
    } else {
        (row["position"].as_f64() >= Some(90.0), &row["count"], &row["context"]["engine_identity"]["episode"])
    };
    let (season, episode) = shown;
    if !done || count != 1 || *held != json!({"order":"aired","season":season,"episode":episode}) {
        return Err(format!("stored as {row}"));
    }
    before.retain(|id, value| after.remove(id).as_ref() != Some(&*value));
    if !before.is_empty() || !after.is_empty() {
        return Err(format!("changed {:?}, new {:?}", before.keys(), after.keys()));
    }
    Ok(())
}

async fn offers_the_next(app: &App, scoped: bool, case: Case) -> Result<(), String> {
    releases::wait(app, 1).await;
    call(app, "GET", "/api/profiles/1/home", Value::Null).await;
    releases::wait(app, 1).await;
    let entries = call(app, "GET", "/api/profiles/1/continue", Value::Null).await["entries"].clone();
    let [entry] = entries.as_array().unwrap().as_slice() else {
        return Err(format!("{} entries", entries.as_array().unwrap().len()));
    };
    if !scoped && !case.documented() {
        return Ok(());
    }
    let next = Case { own: case.own + 1, ..case };
    let offered = format!("{} {}", entry["status"].as_str().unwrap(), brief(&entry["card"]));
    if entry["status"] != "Next" || numbers(&entry["card"]) != next.shown() {
        return Err(format!("offers {offered}"));
    }
    if !scoped {
        return Ok(());
    }
    let card = &entry["card"];
    let (status, following) = request(app, "member-token-1", "POST", "/api/profiles/1/continue/next", json!({"identity":card["identity"],"parent_identity":card["parent_identity"],"metadata_origin":card["metadata_origin"],"card":card})).await;
    let expected = Case { own: case.own + 2, ..case }.shown();
    if status != StatusCode::OK || following["status"] != "Next" || numbers(&following["item"]) != expected {
        return Err(format!("offers {offered}, which cannot be opened: {status} {following}"));
    }
    Ok(())
}

pub(super) fn none(wrong: Vec<String>) {
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

#[tokio::test]
async fn a_season_page_carries_the_shows_numbers() {
    let (app, task) = stack_with_seasons().await;
    let run = |id: &str, season: u32, count: std::ops::RangeInclusive<u32>, name: &dyn Fn(u32) -> String| {
        count.map(|episode| format!("{id}:{season}:{episode}@{season}:{episode} {}", name(episode))).collect::<Vec<_>>()
    };
    let show = |season: u32| move |episode: u32| format!("Show {season}x{episode}");
    let own = |back: u32| move |episode: u32| format!("Own {}", episode - back);
    let mut wrong = Vec::new();
    for (release, expected) in [
        (8001, [run("simkl:anime:8001", 1, 1..=12, &show(1)), run("tt7770001", 2, 1..=12, &show(2))].concat()),
        (8002, [run("tt7770001", 1, 1..=12, &show(1)), run("tt7770001", 2, 1..=12, &show(2))].concat()),
        (8003, [run("simkl:anime:8003", 1, 1..=12, &show(1)), run("tt7770001", 2, 1..=12, &show(2))].concat()),
        (8004, run("tt7770003", 1, 1..=36, &show(1))),
        (8012, run("tt7770002", 2, 1..=12, &own(0))),
        (8014, run("tt7770004", 1, 13..=36, &own(12))),
        (8032, [run("simkl:anime:8032", 1, 13..=13, &own(0)), run("tt7770002", 2, 1..=12, &own(0))].concat()),
        (8034, run("tt7770004", 1, 13..=36, &own(12))),
        (SHOW_NUMBERED, [run("tt7770004", 1, 13..=24, &own(12)), run("simkl:anime:8044", 1, 25..=36, &own(12))].concat()),
        (NO_IMDB, run("simkl:anime:8042", 2, 1..=12, &own(0))),
        (NO_EPISODES, [run("tt7770001", 1, 1..=12, &show(1)), run("tt7770001", 2, 1..=12, &show(2))].concat()),
        (NO_TITLE, run("simkl:anime:8022", 1, 1..=12, &own(0))),
        (NO_SHOW, run("simkl:anime:8024", 1, 1..=24, &own(0))),
    ] {
        let shown: Vec<String> = page(&app, &format!("simkl:anime:{release}")).await.iter().map(brief).collect();
        if shown != expected {
            wrong.push(format!("{release}: {shown:?}"));
        }
    }
    none(wrong);
    task.abort();
}

#[tokio::test]
async fn an_episode_of_a_shifted_season_is_the_shows_episode_in_both_stores() {
    let (app, task) = stack_with_seasons().await;
    let mut wrong = Vec::new();
    for case in SHIFTED {
        for (scoped, imported) in [(true, false), (true, true), (false, false)] {
            clear(&app);
            finish_earlier(&app, scoped, case);
            let title = case.title();
            if imported {
                let card = json!({"identity":{"id":title,"kind":"series","ids":[],"episode":null,"edition":null},"provider_id":"simkl","title":"Shifted Show","badges":[]});
                app.db
                    .lock()
                    .unwrap()
                    .execute("INSERT INTO simkl_import_entries VALUES(1,?1,'series',?2,'series',?3,'{}',1)", params![title, case.show(), card.to_string()])
                    .unwrap();
            }
            let before = stored(&app);
            let card = case.card(&page(&app, &title).await);
            let mut found = Vec::new();
            let (status, reply) = play(&app, scoped, &card, 40_000).await;
            if status != StatusCode::OK {
                found.push(format!("refused: {status} {reply}"));
            }
            let marked: Vec<String> = page(&app, &title).await.iter().filter(|card| !card["progress"].is_null()).map(brief).collect();
            if marked != [brief(&card)] {
                found.push(format!("in progress on the page: {marked:?}"));
            }
            play(&app, scoped, &card, 95_000).await;
            found.extend(only_finished(&app, scoped, case, before).err());
            found.extend(offers_the_next(&app, scoped, case).await.err());
            wrong.extend(found.into_iter().map(|found| format!("{case:?} scoped={scoped} imported={imported}: {found}")));
        }
    }
    none(wrong);
    task.abort();
}

#[tokio::test]
async fn an_episode_without_a_known_place_in_the_show_stays_under_its_season() {
    let (app, task) = stack_with_seasons().await;
    let mut wrong = Vec::new();
    let case = Case { release: NO_SHOW, own: 13 };
    for scoped in [true, false] {
        clear(&app);
        finish_earlier(&app, scoped, case);
        let before = stored(&app);
        let card = case.card(&page(&app, &case.title()).await);
        assert_eq!(play(&app, scoped, &card, 40_000).await.0, StatusCode::OK);
        let mut after = stored(&app);
        let own = after.remove(&key(scoped, "simkl:anime:8024:1:13"));
        if own.is_none() || after != before {
            after.retain(|id, _| !before.contains_key(id));
            wrong.push(format!("scoped={scoped}: under the season {}, elsewhere {:?}", own.is_some(), after.keys()));
        }
        let card = case.card(&page(&app, &case.title()).await);
        if card["progress"] != 0.4 {
            wrong.push(format!("scoped={scoped}: the page shows {card}"));
        }
        let resumed = {
            let card = serde_json::from_value(card).unwrap();
            scoped_library::resume_outcome_db(&app.db.lock().unwrap(), 1, &card).unwrap().position
        };
        if resumed != 40.0 {
            wrong.push(format!("scoped={scoped}: resumes at {resumed}"));
        }
        releases::wait(&app, 1).await;
    }
    clear(&app);
    let page = page(&app, "simkl:anime:8022").await;
    for scoped in [true, false] {
        let (status, _) = play(&app, scoped, &page[0], 95_000).await;
        if status != StatusCode::BAD_GATEWAY || !stored(&app).is_empty() {
            wrong.push(format!("without a Simkl title scoped={scoped}: {status}, {:?}", stored(&app).keys()));
        }
    }
    none(wrong);
    task.abort();
}

#[tokio::test]
async fn a_card_with_the_seasons_own_number_never_reaches_another_episode_of_the_show() {
    let (app, task) = stack_with_seasons().await;
    let mut wrong = Vec::new();
    for case in SHIFTED {
        for scoped in [true, false] {
            clear(&app);
            finish_earlier(&app, scoped, case);
            let title = case.title();
            let before = stored(&app);
            let mut card = case.card(&page(&app, &title).await);
            card["identity"]["id"] = json!(format!("{title}:1:{}", case.own));
            card["identity"]["episode"] = json!({"order":"aired","season":1,"episode":case.own});
            let (status, _) = play(&app, scoped, &card, 40_000).await;
            let mut after = stored(&app);
            after.remove(&key(scoped, &format!("{title}:1:{}", case.own)));
            if after != before {
                after.retain(|id, row| before.get(id) != Some(row));
                wrong.push(format!("{case:?} scoped={scoped}: {status}, changed {:?}", after.keys()));
            }
            releases::wait(&app, 1).await;
        }
    }
    none(wrong);
    task.abort();
}

#[tokio::test]
async fn a_season_and_its_show_answer_with_the_newer_state_of_an_episode() {
    let (app, task) = stack_with_seasons().await;
    let mut wrong = Vec::new();
    for scoped in [true, false] {
        for (own, shown) in [(40, None), (40, Some(30)), (30, Some(40))] {
            clear(&app);
            let page = page(&app, "simkl:anime:8001").await;
            finished(&app, scoped, "simkl:anime:8001", "simkl:anime:8001:1:3", (Some(1), 3), millis_ago(own));
            if let Some(shown) = shown {
                finished(&app, scoped, "tt7770001", "tt7770001:1:3", (Some(1), 3), millis_ago(shown));
            }
            let card: viptv_engine::presentation::Card = serde_json::from_value(page[2].clone()).unwrap();
            let record = scoped_library::resume_outcome_db(&app.db.lock().unwrap(), 1, &card).unwrap().record;
            let newest = if shown.is_some_and(|shown| shown < own) { "tt7770001:1:3" } else { "simkl:anime:8001:1:3" };
            if record.as_ref().map(|key| key.2.as_str()) != Some(newest) {
                wrong.push(format!("scoped={scoped} own={own}h show={shown:?}h: reads {:?}", record.map(|key| key.2)));
            }
        }
    }
    none(wrong);
    task.abort();
}

#[tokio::test]
async fn a_shifted_season_moves_to_the_shows_episodes_in_both_stores() {
    let (app, task) = stack_with_seasons().await;
    let mut wrong = Vec::new();
    for case in SHIFTED {
        for (scoped, own) in [(true, format!("1:{}", case.own)), (false, format!("1:{}", case.own)), (false, format!("anidb:{}", case.own))] {
            if case.is_ambiguous() && own.starts_with("1:") {
                continue;
            }
            clear(&app);
            finish_earlier(&app, scoped, case);
            let before = stored(&app);
            let title = case.title();
            let season = own.starts_with("1:").then_some(1);
            finished(&app, scoped, &title, &format!("{title}:{own}"), (season, case.own), millis_ago(2));
            anime_show_migration::run(&app).await.unwrap();
            let moved = stored(&app);
            anime_show_migration::run(&app).await.unwrap();
            let mut found = Vec::new();
            if stored(&app) != moved {
                found.push("moved again at the next start".into());
            }
            found.extend(only_finished(&app, scoped, case, before).err());
            found.extend(offers_the_next(&app, scoped, case).await.err());
            wrong.extend(found.into_iter().map(|found| format!("{case:?} as {own} scoped={scoped}: {found}")));
        }
    }
    for (release, own) in [(NO_EPISODES, 1), (NO_TITLE, 1), (NO_SHOW, 1), (8014, 13)] {
        for scoped in [true, false] {
            clear(&app);
            let title = format!("simkl:anime:{release}");
            finished(&app, scoped, &title, &format!("{title}:1:{own}"), (Some(1), own), millis_ago(2));
            let before = stored(&app);
            anime_show_migration::run(&app).await.unwrap();
            if stored(&app) != before {
                wrong.push(format!("{release} 1:{own} scoped={scoped}: moved to {:?}", stored(&app).keys()));
            }
        }
    }
    none(wrong);
    task.abort();
}
