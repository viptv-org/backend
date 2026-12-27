use super::playback::public_art;
use super::scoped_library::{Key, parent_lookup, verified_parent};
use super::*;
use crate::{continuation::EpisodeAvailability, playback::PlaybackRecord, presentation::Card};
use std::collections::{BTreeMap, HashMap};

const SERIES_KEPT: u32 = 100;

pub struct SavedSeries {
    pub item: Card,
    pub episodes: Vec<EpisodeAvailability>,
}

pub(super) fn init(db: &Connection) -> Result<(), Error> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS engine_series(connection TEXT NOT NULL,account TEXT NOT NULL,profile TEXT NOT NULL,provider TEXT NOT NULL,id TEXT NOT NULL,saved_at_millis INTEGER NOT NULL,value TEXT NOT NULL,PRIMARY KEY(connection,account,profile,provider,id),FOREIGN KEY(connection,account,profile) REFERENCES engine_profiles(connection,account,profile) ON DELETE CASCADE)")
        .map_err(|_| Error::Storage)
}

fn essentials(card: &Card) -> Card {
    Card {
        identity: card.identity.clone(),
        category: None,
        metadata: None,
        provider_id: card.provider_id.clone(),
        title: card.title.clone(),
        subtitle: None,
        description: None,
        poster: public_art(card.poster.as_deref()),
        landscape: public_art(card.landscape.as_deref()),
        logo: public_art(card.logo.as_deref()),
        progress: None,
        badges: vec![],
        parent_identity: None,
        added_at_millis: None,
        released_at_millis: card.released_at_millis,
        released_at_date: card.released_at_date.clone(),
        metadata_origin: None,
        direct_play: false,
    }
}

impl Store {
    pub fn save_series(
        &mut self,
        scope: &Scope,
        item: &Card,
        episodes: &[Card],
        now_millis: u64,
    ) -> Result<(), Error> {
        self.library_scope(scope, true)?;
        let mut series = essentials(item);
        series.metadata_origin = item.metadata_origin.clone();
        let episodes: Vec<_> = episodes
            .iter()
            .map(|episode| Card { provider_id: String::new(), ..essentials(episode) })
            .collect();
        let value = serde_json::to_string(&(&series, &episodes)).map_err(|_| Error::Storage)?;
        let tx = self.db.transaction().map_err(|_| Error::Storage)?;
        tx.execute(
            "INSERT INTO engine_series(connection,account,profile,provider,id,saved_at_millis,value) VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(connection,account,profile,provider,id) DO UPDATE SET saved_at_millis=excluded.saved_at_millis,value=excluded.value",
            params![scope.connection_id, scope.account_id, scope.profile_id, item.provider_id, item.identity.id, now_millis, value],
        ).map_err(|_| Error::Storage)?;
        tx.execute(
            "DELETE FROM engine_series WHERE rowid IN (SELECT rowid FROM engine_series WHERE connection=?1 AND account=?2 AND profile=?3 ORDER BY saved_at_millis DESC,rowid DESC LIMIT -1 OFFSET ?4)",
            params![scope.connection_id, scope.account_id, scope.profile_id, SERIES_KEPT],
        ).map_err(|_| Error::Storage)?;
        tx.commit().map_err(|_| Error::Storage)
    }

    pub fn forget_series(&mut self, scope: &Scope, provider: &str, id: &str) -> Result<(), Error> {
        self.db
            .execute(
                "DELETE FROM engine_series WHERE connection=?1 AND account=?2 AND profile=?3 AND provider=?4 AND id=?5",
                params![scope.connection_id, scope.account_id, scope.profile_id, provider, id],
            )
            .map(|_| ())
            .map_err(|_| Error::Storage)
    }

    pub fn saved_series(&self, scope: &Scope, id: &str) -> Result<Vec<SavedSeries>, Error> {
        self.library_scope(scope, false)?;
        let mut query = self
            .db
            .prepare_cached("SELECT value FROM engine_series WHERE connection=?1 AND account=?2 AND profile=?3 AND id=?4 ORDER BY saved_at_millis DESC,provider")
            .map_err(|_| Error::Storage)?;
        let values = query
            .query_map(params![scope.connection_id, scope.account_id, scope.profile_id, id], |row| row.get::<_, String>(0))
            .map_err(|_| Error::Storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| Error::Storage)?;
        Ok(values
            .iter()
            .filter_map(|value| serde_json::from_str::<(Card, Vec<Card>)>(value).ok())
            .map(|(item, episodes)| SavedSeries {
                episodes: episodes
                    .into_iter()
                    .map(|mut card| {
                        card.provider_id = item.provider_id.clone();
                        card.parent_identity = Some(item.identity.clone());
                        card.metadata_origin = item.metadata_origin.clone();
                        EpisodeAvailability {
                            released_at_millis: card.released_at_millis,
                            released_at_date: card.released_at_date.clone(),
                            aired: None,
                            card,
                        }
                    })
                    .collect(),
                item,
            })
            .collect())
    }

    pub fn played_titles(&self, scope: &Scope) -> Result<Vec<Vec<PlaybackRecord>>, Error> {
        let mut records = self.playback_records(scope)?;
        records.sort_by_key(|saved| saved.updated);
        let mut proven: HashMap<Key, Key> = HashMap::new();
        for saved in &records {
            if let (Some(lookup), Some(verified)) = (parent_lookup(saved)?, verified_parent(saved)?) {
                proven.insert(lookup, verified);
            }
        }
        let mut titles: BTreeMap<_, Vec<PlaybackRecord>> = BTreeMap::new();
        for saved in records {
            let title = match (verified_parent(&saved)?, parent_lookup(&saved)?) {
                (Some(verified), _) => verified,
                (None, Some(lookup)) => proven.get(&lookup).cloned().unwrap_or(lookup),
                (None, None) => saved.key,
            };
            let strand = saved
                .value
                .identity
                .episode
                .as_ref()
                .map(|at| (at.order.clone(), at.season_number() == 0));
            titles.entry((title, strand)).or_default().push(saved.value);
        }
        Ok(titles.into_values().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        identity::{EpisodeCoordinates, ExternalId, MediaIdentity},
        origin::MetadataOrigin,
    };

    fn setup() -> (Store, Scope, MetadataOrigin) {
        let mut store = Store::memory().unwrap();
        for id in ["p", "other"] {
            store.save_profile(&ProfileConfiguration::local("local".into(), id.into(), "Profile".into()), None).unwrap();
        }
        let scope = store
            .profiles("local", "local")
            .unwrap()
            .into_iter()
            .find(|profile| profile.scope.profile_id == "p")
            .unwrap()
            .scope;
        let connection = IntegrationConnection {
            id: "addon:one".into(),
            plugin_id: "stremio".into(),
            account_id: "local".into(),
            private_profile_id: None,
            name: "Fixture".into(),
            enabled: true,
            revision: 1,
            capabilities: vec![crate::capabilities::Capability::Metadata],
        };
        store.install("p", &connection).unwrap();
        let scope = store.profile(&scope).unwrap().unwrap().scope;
        let origin = store.metadata_origin(&scope, "addon:one").unwrap();
        (store, scope, origin)
    }

    fn series(id: &str, origin: &MetadataOrigin) -> Card {
        let mut card = crate::stremio::cards(
            &serde_json::json!({"metas":[{"id":id,"type":"series","name":format!("Show {id}"),"poster":"https://images.example/a.jpg?key=secret","description":"About"}]}).to_string(),
            "addon:one",
        )
        .unwrap()
        .remove(0);
        card.metadata_origin = Some(origin.clone());
        card
    }

    fn episode(show: &Card, season: u32, number: u32) -> Card {
        let mut card = show.clone();
        card.identity = MediaIdentity {
            id: format!("{}:{season}:{number}", show.identity.id),
            kind: "series".into(),
            ids: vec![],
            episode: Some(EpisodeCoordinates { order: "aired".into(), season: Some(season), episode: number }),
            edition: None,
        };
        card.title = format!("Part {number}");
        card.parent_identity = Some(show.identity.clone());
        card.released_at_millis = Some(u64::from(number));
        card
    }

    #[test]
    fn a_saved_series_comes_back_with_its_newest_episodes_and_no_private_art() {
        let (mut store, scope, origin) = setup();
        let show = series("show", &origin);
        store.save_series(&scope, &show, &[episode(&show, 1, 1)], 10).unwrap();
        store.save_series(&scope, &show, &[episode(&show, 1, 1), episode(&show, 1, 2)], 20).unwrap();
        let saved = store.saved_series(&scope, "show").unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].item.title, "Show show");
        assert_eq!(saved[0].item.metadata_origin.as_ref(), Some(&origin));
        assert_eq!(saved[0].item.poster, None);
        let last = &saved[0].episodes[1];
        assert_eq!(last.released_at_millis, Some(2));
        assert_eq!(last.card.identity, episode(&show, 1, 2).identity);
        assert_eq!(last.card.parent_identity.as_ref(), Some(&show.identity));
        assert_eq!(last.card.provider_id, "addon:one");
        assert_eq!(last.card.metadata_origin.as_ref(), Some(&origin));
        assert!(store.saved_series(&scope, "another").unwrap().is_empty());
    }

    #[test]
    fn only_the_newest_series_are_kept_and_they_go_with_the_history_and_the_profile() {
        let (mut store, scope, origin) = setup();
        for at in 1..=u64::from(SERIES_KEPT) + 1 {
            store.save_series(&scope, &series(&format!("show-{at}"), &origin), &[], at).unwrap();
        }
        assert!(store.saved_series(&scope, "show-1").unwrap().is_empty());
        assert_eq!(store.saved_series(&scope, "show-2").unwrap().len(), 1);
        store.clear_history(&scope).unwrap();
        assert!(store.saved_series(&scope, "show-2").unwrap().is_empty());

        store.save_series(&scope, &series("show", &origin), &[], 1).unwrap();
        store.delete_profile(&scope, "").unwrap();
        let left: u32 = store.db.query_row("SELECT count(*) FROM engine_series", [], |row| row.get(0)).unwrap();
        assert_eq!(left, 0);
    }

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
            .map(|records| records.iter().map(|record| record.identity.id.clone()).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        titles.sort();
        assert_eq!(
            titles,
            [vec!["elsewhere:1:1"], vec!["show:0:1"], vec!["show:1:1", "show:1:2", "show:1:3"]]
        );
    }
}
