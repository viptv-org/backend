use super::*;
use tracking::{PathA, Target};

/// Simkl may name any title of its anime catalog under `anime`, whatever key it was sent with.
fn title<'a>(answer: &'a Value, sent_as: &str) -> Option<&'a Value> {
    match (&answer[sent_as], &answer["anime"]) {
        (title, Value::Null) | (Value::Null, title) => Some(title),
        _ => None,
    }
}

fn numbered(episode: &Value, [season, number]: [&str; 2], sent: (u32, u32)) -> bool {
    episode[season].as_u64() == Some(u64::from(sent.0))
        && episode[number].as_u64() == Some(u64::from(sent.1))
}

/// `season` and `number` count within Simkl's own title, so TVDB numbers decide whenever there are any.
fn aired(answer: &Value, sent: (u32, u32)) -> bool {
    let episode = &answer["episode"];
    let tvdb = ["tvdb_season", "tvdb_number"];
    let keys = if tvdb.iter().all(|key| episode[key].is_null()) {
        ["season", "number"]
    } else {
        tvdb
    };
    numbered(episode, keys, sent)
}

fn whole(answer: &Value) -> bool {
    answer["anime"].is_null() || answer["episode"].is_null()
}

/// Whether a scrobble answer names the title and episode that were sent.
pub(super) fn scrobbled(
    answer: &Value,
    target: &Target,
    mapped: Option<&PathA>,
    anime_number: Option<u32>,
) -> bool {
    if let Some(mapped) = mapped {
        return title(answer, "show").is_some_and(|show| mapped.names(show))
            && aired(answer, (mapped.season, mapped.episode));
    }
    let own = |sent| numbered(&answer["episode"], ["season", "number"], sent);
    match target {
        Target::Show(_) => false,
        Target::Imdb(sent) => {
            title(answer, if sent.movie { "movie" } else { "show" })
                .is_some_and(|title| title["ids"]["imdb"].as_str() == Some(sent.title.as_str()))
                && sent.season.map_or_else(|| whole(answer), |sent| aired(answer, sent))
        }
        Target::Simkl(sent) => match (sent.category.as_str(), anime_number) {
            ("tv", _) => {
                json_id(&answer["show"]) == Some(sent.id)
                    && sent.season.zip(sent.episode).is_some_and(own)
            }
            (_, Some(number)) => json_id(&answer["anime"]) == Some(sent.id) && own((1, number)),
            _ => title(answer, "movie").and_then(json_id) == Some(sent.id) && whole(answer),
        },
    }
}

/// The documented answer for a title already in the library: nothing missed and every count zero.
fn unchanged(answer: &Value) -> bool {
    ["movies", "shows", "episodes"].into_iter().all(|key| {
        answer["added"][key].as_u64() == Some(0)
            && answer["not_found"][key].as_array().is_some_and(|missed| missed.is_empty())
    })
}

/// Whether a history answer counts the one title or episode that was sent, or reports an already listed one.
pub(super) fn added(answer: &Value, field: &str) -> bool {
    let missed = answer["not_found"]
        .as_object()
        .is_some_and(|o| o.values().any(|v| v.as_array().is_some_and(|a| !a.is_empty())));
    let one = |field: &str| answer["added"][field].as_u64() == Some(1);
    let filed = &answer["added"]["statuses"][0]["response"];
    let anime_film = filed["simkl_type"] == "anime" && filed["anime_type"] == "movie";
    unchanged(answer)
        || !missed
            && match field {
                "movies" => one("movies") || one("shows") && anime_film,
                "shows" => one("shows") || one("movies"),
                _ => one(field),
            }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracking::{Imdb, Watched};

    const IMDB: &str = "tt2560140";

    fn shown(season: u32, episode: u32) -> PathA {
        PathA {
            parent: "simkl:anime:40".into(),
            ids: json!({"tmdb":"1429","tvdb":"267440"}),
            season,
            episode,
        }
    }

    fn named() -> Value {
        json!({"title":"Attack on Titan","ids":{"simkl":40,"imdb":IMDB,"mal":"25777","tmdb":"1429","tvdb":"267440"}})
    }

    fn answer(key: &str, title: Value, episode: Value) -> Value {
        let mut answer = json!({"id":0,"action":"start","progress":0});
        answer[key] = title;
        if !episode.is_null() {
            answer["episode"] = episode;
        }
        answer
    }

    fn imdb(movie: bool, season: Option<(u32, u32)>) -> Target {
        Target::Imdb(Imdb { title: IMDB.into(), movie, season })
    }

    fn simkl(category: &str, episode: Option<(u32, u32)>) -> Target {
        Target::Simkl(Watched {
            category: category.into(),
            id: 40,
            season: episode.map(|(season, _)| season),
            episode: episode.map(|(_, number)| number),
        })
    }

    fn check(rows: impl IntoIterator<Item = (Target, Option<u32>, Value, bool)>) {
        let wrong: Vec<_> = rows
            .into_iter()
            .filter_map(|(target, number, answer, expected)| {
                let mapped = match &target {
                    Target::Show(path) => Some(path.clone()),
                    _ => None,
                };
                (scrobbled(&answer, &target, mapped.as_ref(), number) != expected)
                    .then(|| format!("expected {expected}: {answer}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
    }

    #[test]
    fn a_mapped_episode_is_matched_by_its_tvdb_numbers_under_either_key() {
        let rows = [
            ((2, 4), json!({"season":1,"number":4,"tvdb_season":2,"tvdb_number":4}), true),
            ((1, 1), json!({"season":1,"number":1,"tvdb_season":1,"tvdb_number":1}), true),
            ((1, 5), json!({"season":1,"number":5}), true),
            ((2, 4), json!({"season":2,"number":4}), true),
            ((1, 5), json!({"season":1,"number":5,"tvdb_season":3,"tvdb_number":17}), false),
            ((2, 4), json!({"season":2,"number":4,"tvdb_season":3,"tvdb_number":4}), false),
            ((2, 4), json!({"season":1,"number":4,"tvdb_season":2,"tvdb_number":5}), false),
            ((2, 4), json!({"season":2,"number":4,"tvdb_season":2}), false),
            ((2, 4), json!({"season":2,"number":4,"tvdb_number":4}), false),
            ((2, 4), json!({"season":1,"number":4}), false),
            ((2, 4), Value::Null, false),
        ];
        check(["show", "anime"].into_iter().flat_map(|key| {
            rows.clone().map(|((season, number), episode, expected)| {
                (Target::Show(shown(season, number)), None, answer(key, named(), episode), expected)
            })
        }));
    }

    #[test]
    fn a_mapped_episode_of_another_show_is_refused_under_either_key() {
        let episode = json!({"season":1,"number":4,"tvdb_season":2,"tvdb_number":4});
        let others = [
            json!({"ids":{"simkl":40,"tmdb":"1429","tvdb":"348545"}}),
            json!({"ids":{"simkl":40,"tmdb":"85937","tvdb":"267440"}}),
            json!({"ids":{"simkl":40,"tvdb":"267440"}}),
            json!({"ids":{"simkl":40}}),
            json!({"title":"Attack on Titan"}),
        ];
        let mut both = answer("show", named(), episode.clone());
        both["anime"] = named();
        check(
            ["show", "anime"]
                .into_iter()
                .flat_map(|key| others.clone().map(|title| answer(key, title, episode.clone())))
                .chain([both, answer("movie", named(), episode.clone()), json!({"episode":episode})])
                .map(|answer| (Target::Show(shown(2, 4)), None, answer, false)),
        );
    }

    #[test]
    fn an_imdb_title_is_matched_under_its_own_key_or_as_anime() {
        let other = json!({"ids":{"simkl":40,"imdb":"tt0944947"}});
        let cour = json!({"season":1,"number":4,"tvdb_season":2,"tvdb_number":4});
        let plain = json!({"season":2,"number":4});
        let mut rows = Vec::new();
        for key in ["show", "anime"] {
            for (title, episode, expected) in [
                (named(), plain.clone(), true),
                (named(), cour.clone(), true),
                (other.clone(), plain.clone(), false),
                (other.clone(), cour.clone(), false),
                (named(), json!({"season":2,"number":5}), false),
                (named(), json!({"season":1,"number":4}), false),
                (named(), json!({"season":2,"number":4,"tvdb_season":3,"tvdb_number":4}), false),
            ] {
                rows.push((imdb(false, Some((2, 4))), None, answer(key, title, episode), expected));
            }
        }
        for (key, title, episode, expected) in [
            ("movie", named(), Value::Null, true),
            ("anime", named(), Value::Null, true),
            ("movie", other.clone(), Value::Null, false),
            ("anime", other, Value::Null, false),
            ("anime", named(), json!({"season":1,"number":1}), false),
            ("show", named(), Value::Null, false),
        ] {
            rows.push((imdb(true, None), None, answer(key, title, episode), expected));
        }
        check(rows);
    }

    #[test]
    fn a_simkl_title_is_matched_by_its_exact_id_and_own_numbers() {
        let other = json!({"ids":{"simkl":41}});
        let episode = |season: u32, number: u32| json!({"season":season,"number":number});
        let own = json!({"season":1,"number":36,"tvdb_season":2,"tvdb_number":11});
        let mut rows = vec![
            (simkl("tv", Some((2, 4))), None, answer("show", named(), episode(2, 4)), true),
            (simkl("tv", Some((2, 4))), None, answer("show", other.clone(), episode(2, 4)), false),
            (simkl("tv", Some((2, 4))), None, answer("show", named(), episode(2, 5)), false),
            (simkl("tv", Some((2, 4))), None, answer("anime", named(), episode(2, 4)), false),
            (simkl("anime", Some((2, 11))), Some(36), answer("anime", named(), own.clone()), true),
            (simkl("anime", Some((2, 11))), Some(36), answer("anime", other.clone(), own.clone()), false),
            (simkl("anime", Some((2, 11))), Some(36), answer("anime", named(), episode(2, 11)), false),
            (simkl("anime", Some((2, 11))), Some(36), answer("show", named(), own), false),
        ];
        for category in ["movie", "anime"] {
            for key in ["movie", "anime"] {
                rows.push((simkl(category, None), None, answer(key, named(), Value::Null), true));
                rows.push((simkl(category, None), None, answer(key, other.clone(), Value::Null), false));
            }
            rows.push((simkl(category, None), None, answer("anime", named(), episode(1, 1)), false));
            rows.push((simkl(category, None), None, answer("show", named(), Value::Null), false));
        }
        check(rows);
    }

    #[test]
    fn a_history_write_is_confirmed_by_the_count_of_what_was_sent() {
        let counted = |movies: u64, shows: u64, episodes: u64, kind: &str, anime: Value| {
            json!({
                "added":{"movies":movies,"shows":shows,"episodes":episodes,"statuses":[{"response":{"status":"completed","simkl_type":kind,"anime_type":anime}}]},
                "not_found":{"movies":[],"shows":[],"episodes":[]}
            })
        };
        let mut missing = counted(1, 1, 1, "anime", json!("movie"));
        missing["not_found"]["shows"] = json!([{"ids":{"simkl":40}}]);
        let listed = counted(0, 0, 0, "movie", Value::Null);
        let uncounted = json!({"added":{"movies":0,"shows":0,"episodes":0},"not_found":{"movies":[],"shows":[],"episodes":[]}});
        let mut without_not_found = listed.clone();
        without_not_found.as_object_mut().unwrap().remove("not_found");
        let mut short = listed.clone();
        short["not_found"].as_object_mut().unwrap().remove("episodes");
        let mut missed = listed.clone();
        missed["not_found"]["shows"] = json!([{"ids":{"simkl":40}}]);
        let mut absent = listed.clone();
        absent["added"].as_object_mut().unwrap().remove("episodes");
        let mut not_a_number = listed.clone();
        not_a_number["added"]["movies"] = json!("0");
        let mut two = listed.clone();
        two["added"]["episodes"] = json!(2);
        let mut elsewhere = listed.clone();
        elsewhere["added"]["movies"] = json!(1);
        let wrong: Vec<_> = [
            ("episodes", counted(0, 0, 1, "anime", json!("tv")), true),
            ("episodes", counted(0, 1, 1, "anime", json!("tv")), true),
            ("episodes", counted(0, 1, 0, "anime", json!("tv")), false),
            ("episodes", counted(0, 1, 12, "tv", Value::Null), false),
            ("movies", counted(1, 0, 0, "movie", Value::Null), true),
            ("movies", counted(0, 1, 0, "anime", json!("movie")), true),
            ("movies", counted(0, 1, 0, "anime", json!("tv")), false),
            ("movies", counted(0, 1, 0, "tv", Value::Null), false),
            ("movies", counted(0, 0, 0, "movie", Value::Null), true),
            ("shows", counted(0, 1, 0, "anime", json!("movie")), true),
            ("shows", counted(1, 0, 0, "anime", json!("movie")), true),
            ("shows", counted(0, 0, 0, "anime", json!("movie")), true),
            ("episodes", counted(0, 0, 0, "anime", json!("tv")), true),
            ("movies", uncounted, true),
            ("movies", counted(2, 0, 0, "movie", Value::Null), false),
            ("movies", without_not_found, false),
            ("movies", short, false),
            ("movies", missed, false),
            ("movies", absent, false),
            ("movies", not_a_number, false),
            ("episodes", two, false),
            ("episodes", elsewhere, false),
            ("episodes", missing.clone(), false),
            ("movies", missing.clone(), false),
            ("shows", missing, false),
        ]
        .into_iter()
        .filter(|(field, answer, expected)| added(answer, field) != *expected)
        .map(|(field, answer, expected)| format!("expected {expected} for {field}: {answer}"))
        .collect();
        assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
    }
}
