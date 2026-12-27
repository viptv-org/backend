use super::scoped_library::{Key, Saved, parent_lookup, raw_key, verified_parent};
use super::*;
use crate::{playback::PlaybackRecord, presentation::Card};
use std::collections::{BTreeMap, HashMap};

pub struct PlayedTitle {
    pub plays: Vec<PlaybackRecord>,
    pub removed_at_millis: Option<u64>,
}

type Strand = Option<(String, bool)>;

pub(super) fn init(db: &Connection) -> Result<(), Error> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS engine_removed_plays(connection TEXT NOT NULL,account TEXT NOT NULL,profile TEXT NOT NULL,identity_scope TEXT NOT NULL,kind TEXT NOT NULL,identity_id TEXT NOT NULL,removed_at_millis INTEGER NOT NULL,PRIMARY KEY(connection,account,profile,identity_scope,kind,identity_id),FOREIGN KEY(connection,account,profile) REFERENCES engine_profiles(connection,account,profile) ON DELETE CASCADE)")
        .map_err(|_| Error::Storage)
}

impl Store {
    pub fn played_titles(&self, scope: &Scope) -> Result<Vec<PlayedTitle>, Error> {
        let removed = self.removed_plays(scope)?;
        let mut titles: BTreeMap<(Key, Strand), PlayedTitle> = BTreeMap::new();
        for (title, saved) in self.plays_by_title(scope)? {
            let strand = saved
                .value
                .identity
                .episode
                .as_ref()
                .map(|at| (at.order.clone(), at.season_number() == 0));
            let title = titles
                .entry((title, strand))
                .or_insert_with(|| PlayedTitle { plays: vec![], removed_at_millis: None });
            title.removed_at_millis = title.removed_at_millis.max(removed.get(&saved.key).copied());
            title.plays.push(saved.value);
        }
        Ok(titles.into_values().collect())
    }

    pub fn remove_played_title(&mut self, scope: &Scope, card: &Card, now_millis: u64) -> Result<(), Error> {
        let plays = self.plays_of(scope, card)?;
        let last = plays.iter().map(|saved| saved.updated).max().ok_or(Error::InvalidQuery)?;
        let tx = self.db.transaction().map_err(|_| Error::Storage)?;
        for Saved { key, .. } in &plays {
            tx.execute(
                "INSERT OR REPLACE INTO engine_removed_plays(connection,account,profile,identity_scope,kind,identity_id,removed_at_millis) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![scope.connection_id, scope.account_id, scope.profile_id, key.0, key.1, key.2, now_millis.max(last)],
            ).map_err(|_| Error::Storage)?;
        }
        tx.commit().map_err(|_| Error::Storage)
    }

    pub fn restore_played_title(&mut self, scope: &Scope, card: &Card) -> Result<(), Error> {
        let plays = self.plays_of(scope, card)?;
        let tx = self.db.transaction().map_err(|_| Error::Storage)?;
        for Saved { key, .. } in &plays {
            tx.execute(
                "DELETE FROM engine_removed_plays WHERE connection=?1 AND account=?2 AND profile=?3 AND identity_scope=?4 AND kind=?5 AND identity_id=?6",
                params![scope.connection_id, scope.account_id, scope.profile_id, key.0, key.1, key.2],
            ).map_err(|_| Error::Storage)?;
        }
        tx.commit().map_err(|_| Error::Storage)
    }

    fn plays_by_title(&self, scope: &Scope) -> Result<Vec<(Key, Saved<PlaybackRecord>)>, Error> {
        let mut records = self.playback_records(scope)?;
        records.sort_by_key(|saved| saved.updated);
        let mut proven: HashMap<Key, Key> = HashMap::new();
        for saved in &records {
            if let (Some(lookup), Some(verified)) = (parent_lookup(saved)?, verified_parent(saved)?) {
                proven.insert(lookup, verified);
            }
        }
        records
            .into_iter()
            .map(|saved| {
                let title = match (verified_parent(&saved)?, parent_lookup(&saved)?) {
                    (Some(verified), _) => verified,
                    (None, Some(lookup)) => proven.get(&lookup).cloned().unwrap_or(lookup),
                    (None, None) => saved.key.clone(),
                };
                Ok((title, saved))
            })
            .collect()
    }

    fn plays_of(&self, scope: &Scope, card: &Card) -> Result<Vec<Saved<PlaybackRecord>>, Error> {
        let mut shown = card.clone();
        if let Some(parent) = shown.parent_identity.take() {
            shown.identity = parent;
        }
        let wanted = raw_key(&shown)?;
        let plays = self.plays_by_title(scope)?;
        let mut titles = std::collections::HashSet::new();
        for (title, saved) in &plays {
            let lookup = parent_lookup(saved)?.map_or_else(|| raw_key(&saved.value.card()), Ok)?;
            if *title == wanted || lookup == wanted {
                titles.insert(title.clone());
            }
        }
        Ok(plays.into_iter().filter(|(title, _)| titles.contains(title)).map(|(_, saved)| saved).collect())
    }

    fn removed_plays(&self, scope: &Scope) -> Result<HashMap<Key, u64>, Error> {
        let mut query = self
            .db
            .prepare_cached("SELECT identity_scope,kind,identity_id,removed_at_millis FROM engine_removed_plays WHERE connection=?1 AND account=?2 AND profile=?3")
            .map_err(|_| Error::Storage)?;
        let rows = query
            .query_map(params![scope.connection_id, scope.account_id, scope.profile_id], |row| {
                Ok((Key(row.get(0)?, row.get(1)?, row.get(2)?), row.get(3)?))
            })
            .map_err(|_| Error::Storage)?;
        rows.collect::<Result<_, _>>().map_err(|_| Error::Storage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        identity::ExternalId,
        store::series::tests::{episode, series, setup},
    };

    #[test]
    fn a_series_is_one_title_before_and_after_its_ids_are_verified() {
        let (mut store, scope, origin) = setup();
        let show = series("show", &origin);
        let mut known = show.clone();
        known.identity.ids = vec![ExternalId { namespace: "imdb".into(), value: "tt0000042".into() }];
        store.record_playback(&scope, &episode(&show, 1, 1), 50, 100, 10).unwrap();
        store.record_playback_verified(&scope, &episode(&known, 1, 2), Some("Show"), 50, 100, 20).unwrap();
        store.record_playback(&scope, &episode(&show, 1, 3), 50, 100, 30).unwrap();
        store.record_playback(&scope, &episode(&show, 0, 1), 50, 100, 40).unwrap();
        store.record_playback(&scope, &episode(&series("elsewhere", &origin), 1, 1), 50, 100, 50).unwrap();
        let mut titles = store
            .played_titles(&scope)
            .unwrap()
            .iter()
            .map(|title| title.plays.iter().map(|record| record.identity.id.clone()).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        titles.sort();
        assert_eq!(
            titles,
            [vec!["elsewhere:1:1"], vec!["show:0:1"], vec!["show:1:1", "show:1:2", "show:1:3"]]
        );
    }

    #[test]
    fn a_removal_covers_the_whole_title_and_goes_with_an_undo_the_history_or_the_profile() {
        let (mut store, scope, origin) = setup();
        let show = series("show", &origin);
        let mut known = show.clone();
        known.identity.ids = vec![ExternalId { namespace: "imdb".into(), value: "tt0000042".into() }];
        store.record_playback(&scope, &episode(&show, 1, 1), 50, 100, 10).unwrap();
        store.record_playback(&scope, &episode(&series("elsewhere", &origin), 1, 1), 50, 100, 20).unwrap();
        let removed = |store: &Store| {
            store
                .played_titles(&scope)
                .unwrap()
                .into_iter()
                .filter_map(|title| title.removed_at_millis.map(|at| format!("{} at {at}", title.plays[0].identity.id)))
                .collect::<Vec<_>>()
        };
        let next = episode(&show, 1, 2);
        store.remove_played_title(&scope, &next, 5).unwrap();
        assert_eq!(removed(&store), ["show:1:1 at 10"], "never older than the last play");
        store.record_playback_verified(&scope, &episode(&known, 1, 2), Some("Show"), 50, 100, 30).unwrap();
        assert_eq!(removed(&store), ["show:1:1 at 10"], "once its ids are verified");
        store.remove_played_title(&scope, &next, 40).unwrap();
        assert_eq!(removed(&store), ["show:1:1 at 40"], "removed again");
        store.restore_played_title(&scope, &next).unwrap();
        assert!(removed(&store).is_empty(), "undone");
        assert!(store.remove_played_title(&scope, &series("unknown", &origin), 50).is_err());

        let left = |store: &Store| -> u32 { store.db.query_row("SELECT count(*) FROM engine_removed_plays", [], |row| row.get(0)).unwrap() };
        store.remove_played_title(&scope, &next, 50).unwrap();
        store.clear_history(&scope).unwrap();
        assert_eq!(left(&store), 0, "with the history");
        store.record_playback(&scope, &next, 50, 100, 60).unwrap();
        store.remove_played_title(&scope, &next, 70).unwrap();
        assert_eq!(left(&store), 1);
        store.delete_profile(&scope, "").unwrap();
        assert_eq!(left(&store), 0, "with the profile");
    }

    #[test]
    fn a_store_without_removals_opens_with_its_plays_and_takes_one() {
        let (mut store, scope, origin) = setup();
        let watched = episode(&series("show", &origin), 1, 1);
        store.record_playback(&scope, &watched, 50, 100, 10).unwrap();
        store.db.execute_batch("DROP TABLE engine_removed_plays").unwrap();
        let mut store = Store::from_connection(store.db).unwrap();
        let removed = |store: &Store| {
            let titles = store.played_titles(&scope).unwrap();
            assert_eq!(titles.len(), 1);
            assert_eq!(titles[0].plays[0].identity, watched.identity);
            titles[0].removed_at_millis
        };
        assert_eq!(removed(&store), None);
        store.remove_played_title(&scope, &watched, 20).unwrap();
        assert_eq!(removed(&Store::from_connection(store.db).unwrap()), Some(20));
    }
}
