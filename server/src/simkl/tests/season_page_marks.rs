use super::addon_season_numbering::{check, each, forget_places, label, Season, Stack, MAPPED, NO_IMDB, NUMBERED, NUMBERED_TWO, UNMAPPED_NO_PAGE, WITHOUT_MAPPING};
use super::anime_season_numbering::{finished, millis_ago, numbers};
use super::anime_show_identity::call;
use super::*;
use std::collections::BTreeSet;

type Numbers = BTreeSet<(u32, u32)>;

fn marked(cards: &[Value]) -> Numbers {
    let marked = |card: &&Value| !card["progress"].is_null() || card["badges"].as_array().unwrap().iter().any(|badge| badge == "Watched");
    cards.iter().filter(marked).map(numbers).collect()
}

fn same(found: Numbers, expected: impl IntoIterator<Item = (u32, u32)>, what: &str) -> Result<(), String> {
    let expected: Numbers = expected.into_iter().collect();
    (found == expected).then_some(()).ok_or(format!("{what} marks {found:?} instead of {expected:?}"))
}

fn half_watched(app: &App, scoped: bool, id: &str) {
    let change = if scoped {
        "UPDATE engine_scoped_records SET value=json_set(value,'$.position_millis',30000,'$.completed_at_millis',NULL,'$._current_completed',json('false')) WHERE identity_id=?1"
    } else {
        "UPDATE progress SET position=30.0 WHERE id=?1"
    };
    assert_eq!(app.db.lock().unwrap().execute(change, [id]).unwrap(), 1, "{id}");
}

impl Stack {
    async fn marks(&self, season: Season) -> Numbers {
        marked(&self.page(season).await)
    }

    async fn resume(&self, card: &Value, position: u64, when: &str) -> Result<(), String> {
        let (status, found) = request(&self.app, "member-token-1", "POST", "/api/resume", json!({"card":card})).await;
        let expected = position as f64 / 1000.0;
        (status == StatusCode::OK && found["position_seconds"] == expected).then_some(()).ok_or(format!("{when}: resumes {} at {status} {found} instead of {expected}", card["identity"]["id"]))
    }

    async fn calendar(&self, title: &str) -> Option<Numbers> {
        let page = call(&self.app, "GET", "/api/calendar?type=all&from=2019-12-31&to=2020-01-02&limit=500", Value::Null).await;
        let entries: Vec<&Value> = page["entries"].as_array().unwrap().iter().filter(|entry| entry["item_id"] == title).collect();
        let watched = entries.iter().filter(|entry| entry["watched"] == true).map(|entry| numbers(&entry["episode_card"])).collect();
        (!entries.is_empty()).then_some(watched)
    }
}

#[tokio::test]
async fn a_season_without_a_place_carries_only_its_own_marks() {
    check(each(&WITHOUT_MAPPING), |stack, (season, own, scoped)| async move {
        season.finish_earlier(&stack.app, scoped, own);
        half_watched(&stack.app, scoped, &format!("{}:1:{}", season.show, own + 1));
        let card = stack.card(season, own).await;
        let mut found = vec![same(stack.marks(season).await, [], "the unplayed season"), stack.resume(&card, 0, "unplayed").await];
        found.push(stack.play(scoped, &card, 40_000).await);
        found.push(same(stack.marks(season).await, [(1, own)], "the started season"));
        found.push(stack.resume(&card, 40_000, "started").await);
        found.push(stack.play(scoped, &card, 95_000).await);
        found.push(same(stack.marks(season).await, [(1, own)], "the played season"));
        match stack.only_entry().await {
            Err(error) => found.push(Err(error)),
            Ok(entry) => {
                let next = &entry["card"];
                let right = entry["status"] == "Next" && next["identity"]["id"] == season.own_id(own + 1);
                found.push(right.then_some(()).ok_or(format!("offers {} {}", entry["status"], next["identity"]["id"])));
                found.push(stack.resume(next, 0, "the next one").await);
            }
        }
        (label(season, own, scoped), found)
    })
    .await;
}

#[tokio::test]
async fn a_season_gets_the_shows_marks_once_its_place_is_known() {
    check(each(&MAPPED), |mut stack, (season, own, scoped)| async move {
        season.finish_earlier(&stack.app, scoped, own);
        half_watched(&stack.app, scoped, &format!("{}:1:1", season.show));
        stack.set(false, true).await;
        let old = stack.card(season, own).await;
        let mut found = vec![same(stack.marks(season).await, [], "the unplayed season"), stack.resume(&old, 0, "unplayed").await];
        found.push(stack.play(scoped, &old, 40_000).await);
        found.push(same(stack.marks(season).await, [(1, own)], "the started season"));
        found.push(stack.resume(&old, 40_000, "started").await);
        stack.set(true, true).await;
        found.push(stack.resume(&old, 40_000, "before the page is opened again").await);
        let page = stack.page(season).await;
        let shown: Numbers = page.iter().map(numbers).collect();
        let expected = season.earlier(own).chain([season.shown(own)]).filter(|numbers| shown.contains(numbers));
        found.push(same(marked(&page), expected, "the placed season"));
        found.push(stack.resume(&old, 40_000, "the card from before").await);
        found.push(stack.resume(&stack.card(season, own).await, 40_000, "placed").await);
        (label(season, own, scoped), found)
    })
    .await;
}

#[tokio::test]
async fn a_placed_season_keeps_its_marks_while_a_source_is_down() {
    let cases = [&MAPPED[..], &[(NUMBERED, 1), (NUMBERED_TWO, 13), (NO_IMDB, 1)]].concat();
    check(each(&cases), |mut stack, (season, own, scoped)| async move {
        season.finish_earlier(&stack.app, scoped, own);
        let card = stack.card(season, own).await;
        let mut found = vec![stack.play(scoped, &card, 40_000).await];
        let marks = stack.marks(season).await;
        found.push(marks.contains(&season.shown(own)).then_some(()).ok_or(format!("the page marks {marks:?}")));
        stack.set(false, true).await;
        found.push(same(stack.marks(season).await, marks.clone(), "without Simkl the page"));
        found.push(stack.resume(&card, 40_000, "without Simkl").await);
        for (simkl, addon, when) in [(true, false, "without the add-on"), (false, false, "without either")] {
            stack.set(simkl, addon).await;
            found.push(stack.resume(&card, 40_000, when).await);
        }
        stack.set(true, true).await;
        found.push(same(stack.marks(season).await, marks.clone(), "with both back the page"));
        forget_places(&stack.app);
        stack.set(true, false).await;
        found.push(stack.play(scoped, &card, 50_000).await);
        found.push(stack.resume(&card, 50_000, "played without the add-on or a known place").await);
        stack.set(true, true).await;
        found.push(same(stack.marks(season).await, marks, "with a new place the page"));
        found.push(stack.resume(&card, 50_000, "with a new place").await);
        (label(season, own, scoped), found)
    })
    .await;
}

#[tokio::test]
async fn a_season_numbered_like_its_show_keeps_its_marks_while_simkl_is_down() {
    check(each(&[(NUMBERED, 1), (NUMBERED_TWO, 13)]), |mut stack, (season, own, scoped)| async move {
        season.finish_earlier(&stack.app, scoped, own);
        stack.set(false, true).await;
        let card = stack.card(season, own).await;
        let mut found = vec![stack.play(scoped, &card, 40_000).await];
        let expected: Numbers = season.earlier(own).chain([season.shown(own)]).collect();
        found.push(same(stack.marks(season).await, expected.clone(), "without Simkl the page"));
        found.push(stack.resume(&card, 40_000, "without Simkl").await);
        stack.set(false, false).await;
        found.push(stack.resume(&card, 40_000, "without either").await);
        stack.set(true, true).await;
        found.push(same(stack.marks(season).await, expected, "with both back the page"));
        found.push(stack.resume(&card, 40_000, "with both back").await);
        (label(season, own, scoped), found)
    })
    .await;
}

#[tokio::test]
async fn the_calendar_marks_an_episode_only_for_the_title_it_belongs_to() {
    let placed = MAPPED.map(|case| (case, true));
    let cases = placed.into_iter().chain([(WITHOUT_MAPPING[0], false), (WITHOUT_MAPPING[1], false), (WITHOUT_MAPPING[2], false)]);
    let cases = cases.flat_map(|((season, own), placed)| [true, false].map(|scoped| (season, own, scoped, placed))).collect();
    check(cases, |mut stack, (season, own, scoped, placed)| async move {
        finished(&stack.app, scoped, season.show, &format!("{}:1:3", season.show), (Some(1), 3), millis_ago(200));
        let card = stack.card(season, own).await;
        let mut found = vec![stack.play(scoped, &card, 95_000).await];
        let shown = if placed { season.shown(own) } else { (1, own) };
        let of_season = if placed { vec![(1, 3), shown] } else { vec![shown] };
        let of_show = if placed { vec![(1, 3), shown] } else { vec![(1, 3)] };
        let mut listed = 0;
        for when in ["with both", "without either"] {
            for (title, expected) in [(season.id, &of_season), (season.show, &of_show)] {
                let Some(marks) = stack.calendar(title).await else {
                    continue;
                };
                listed += 1;
                let expected = expected.iter().copied().filter(|numbers| title == season.show || season.has_page() || !placed || numbers == &shown);
                found.push(same(marks, expected, &format!("{when} the calendar's {title}")));
            }
            stack.set(false, false).await;
        }
        let titles = if season.has_page() && !(placed && !scoped) { 4 } else { 2 };
        let titles = if !scoped && placed && !season.has_page() { 0 } else { titles };
        found.push((listed == titles).then_some(()).ok_or(format!("{listed} lists instead of {titles}")));
        (label(season, own, scoped), found)
    })
    .await;
}

#[tokio::test]
async fn a_show_without_a_page_keeps_its_place_in_the_calendar() {
    let stack = Stack::new().await;
    let card = stack.card(UNMAPPED_NO_PAGE, 1).await;
    stack.play(false, &card, 95_000).await.unwrap();
    assert_eq!(stack.calendar(UNMAPPED_NO_PAGE.id).await, Some(Numbers::from([(1, 1)])));
}
