use super::*;

pub(super) fn init(db: &Connection) -> Result<(), Error> {
    let has_order: bool = db
        .query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('engine_connections') WHERE name='sort_order')", [], |r| r.get(0))
        .map_err(|_| Error::Storage)?;
    if !has_order {
        db.execute_batch("ALTER TABLE engine_connections ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0;
          UPDATE engine_connections SET sort_order=(SELECT COUNT(*) FROM engine_connections older WHERE older.account=engine_connections.account AND older.id<engine_connections.id);")
            .map_err(|_| Error::Storage)?;
    }
    Ok(())
}

impl Store {
    pub fn set_assignment(
        &mut self,
        profile_id: &str,
        connection_id: &str,
        enabled: bool,
    ) -> Result<(), Error> {
        let connection = self
            .connections("local")?
            .into_iter()
            .find(|c| c.id == connection_id)
            .ok_or(Error::Forbidden)?;
        let scope = Scope {
            connection_id: "local".into(),
            account_id: "local".into(),
            profile_id: profile_id.into(),
            revision: 0,
        };
        if connection.account_id != scope.account_id || connection.private_profile_id.as_ref().is_some_and(|owner|owner!=profile_id) {
            return Err(Error::Forbidden);
        }
        let mut profile = self.profile(&scope)?.ok_or(Error::Forbidden)?;
        let before = profile.scope.revision;
        let assignment = profile
            .assignments
            .iter_mut()
            .find(|a| a.connection_id == connection_id);
        match assignment {
            Some(value) if enabled => value.enabled = connection.capabilities,
            Some(value) => value.enabled.clear(),
            None if enabled => profile.assignments.push(ProfileAssignment {
                connection_id: connection_id.into(),
                enabled: connection.capabilities,
            }),
            None => return Ok(()),
        }
        profile.scope.revision = before.checked_add(1).ok_or(Error::Conflict)?;
        self.save_profile(&profile, Some(before))
    }

    pub fn remove_connection(&mut self, id: &str) -> Result<(), Error> {
        if !self.connections("local")?.iter().any(|c| c.id == id) {
            return Err(Error::Forbidden);
        }
        let tx = self.db.transaction().map_err(|_| Error::Storage)?;
        let profiles = {
            let mut q=tx.prepare("SELECT profile,revision,value FROM engine_profiles WHERE connection='local' AND account='local'").map_err(|_|Error::Storage)?;
            q.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|_| Error::Storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| Error::Storage)?
        };
        for (profile_id, revision, raw) in profiles {
            let mut profile: ProfileConfiguration =
                serde_json::from_str(&raw).map_err(|_| Error::Storage)?;
            let previous = profile.assignments.len();
            profile.assignments.retain(|a| a.connection_id != id);
            if previous == profile.assignments.len() {
                continue;
            }
            profile.scope.revision = revision.checked_add(1).ok_or(Error::Conflict)?;
            tx.execute("UPDATE engine_profiles SET revision=?2,value=?3 WHERE connection='local' AND account='local' AND profile=?1",params![profile_id,profile.scope.revision,serde_json::to_string(&profile).map_err(|_|Error::Storage)?]).map_err(|_|Error::Storage)?;
        }
        tx.execute(
            "DELETE FROM engine_connections WHERE id=?1 AND account='local'",
            [id],
        )
        .map_err(|_| Error::Storage)?;
        tx.commit().map_err(|_| Error::Storage)
    }
    pub fn assign(
        &mut self,
        profile_id: &str,
        connection: &IntegrationConnection,
    ) -> Result<(), Error> {
        let scope = Scope {
            connection_id: "local".into(),
            account_id: "local".into(),
            profile_id: profile_id.into(),
            revision: 0,
        };
        let mut profile = self.profile(&scope)?.ok_or(Error::Forbidden)?;
        if connection.account_id != "local"
            || connection
                .private_profile_id
                .as_deref()
                .is_some_and(|id| id != profile_id)
        {
            return Err(Error::Forbidden);
        }
        if profile
            .assignments
            .iter()
            .any(|a| a.connection_id == connection.id)
        {
            return Ok(());
        }
        let previous = profile.scope.revision;
        profile.scope.revision = previous.checked_add(1).ok_or(Error::Conflict)?;
        profile.assignments.push(ProfileAssignment {
            connection_id: connection.id.clone(),
            enabled: connection.capabilities.clone(),
        });
        self.save_profile(&profile, Some(previous))
    }
    pub fn connections(&self, account: &str) -> Result<Vec<IntegrationConnection>, Error> {
        Self::read_connections(&self.db, account)
    }
    fn read_connections(db: &Connection, account: &str) -> Result<Vec<IntegrationConnection>, Error> {
        let mut query = db
            .prepare("SELECT value FROM engine_connections WHERE account=?1 ORDER BY sort_order,id LIMIT 64")
            .map_err(|_| Error::Storage)?;
        let rows = query
            .query_map([account], |r| r.get::<_, String>(0))
            .map_err(|_| Error::Storage)?;
        rows.map(|r| {
            r.map_err(|_| Error::Storage)
                .and_then(|raw| serde_json::from_str(&raw).map_err(|_| Error::Storage))
        })
        .collect()
    }

    pub fn install(
        &mut self,
        profile_id: &str,
        connection: &IntegrationConnection,
    ) -> Result<(), Error> {
        let tx = self.db.transaction().map_err(|_| Error::Storage)?;
        Self::write_connection(&tx, profile_id, connection)?;
        tx.commit().map_err(|_| Error::Storage)
    }

    pub(super) fn write_connection(
        db: &Connection,
        profile_id: &str,
        connection: &IntegrationConnection,
    ) -> Result<(), Error> {
        if connection.account_id != "local"
            || !((connection.id.starts_with("addon:") && connection.plugin_id == "stremio")
                || ((connection.plugin_id == "vsources"
                    || connection.plugin_id == "xtream"
                    || connection.plugin_id == "m3u")
                    && connection
                        .id
                        .starts_with(&format!("{}:", connection.plugin_id))
                    && connection.private_profile_id.as_deref() == Some(profile_id)))
        {
            return Err(Error::InvalidQuery);
        }
        if Self::read_connections(db, "local")?.len() >= 32 {
            return Err(Error::InvalidQuery);
        }
        let scope = Scope {
            connection_id: "local".into(),
            account_id: "local".into(),
            profile_id: profile_id.into(),
            revision: 0,
        };
        let mut profile = Self::read_profile(db, &scope)?.ok_or(Error::Forbidden)?;
        profile.scope.revision = profile.scope.revision.checked_add(1).ok_or(Error::Conflict)?;
        profile.assignments.push(ProfileAssignment {
            connection_id: connection.id.clone(),
            enabled: connection.capabilities.clone(),
        });
        db.execute(
            "INSERT INTO engine_connections(id,account,value,sort_order) VALUES(?1,'local',?2,(SELECT COALESCE(MAX(sort_order),-1)+1 FROM engine_connections WHERE account='local'))",
            params![
                connection.id,
                serde_json::to_string(connection).map_err(|_| Error::Storage)?
            ],
        )
        .map_err(|_| Error::Storage)?;
        db.execute("UPDATE engine_profiles SET revision=?2,value=?3 WHERE connection='local' AND account='local' AND profile=?1",params![profile_id,profile.scope.revision,serde_json::to_string(&profile).map_err(|_|Error::Storage)?]).map_err(|_|Error::Storage)?;
        Ok(())
    }
}

impl Store {
    pub fn reorder_connections(&mut self, account: &str, ordered_ids: &[String]) -> Result<(), Error> {
        let mut current: Vec<String> = self.connections(account)?.into_iter().map(|c| c.id).collect();
        let mut requested = ordered_ids.to_vec();
        current.sort();
        requested.sort();
        if current != requested {
            return Err(Error::InvalidQuery);
        }
        let tx = self.db.transaction().map_err(|_| Error::Storage)?;
        for (position, id) in ordered_ids.iter().enumerate() {
            tx.execute(
                "UPDATE engine_connections SET sort_order=?3 WHERE id=?1 AND account=?2",
                params![id, account, position as i64],
            )
            .map_err(|_| Error::Storage)?;
        }
        let profiles = {
            let mut q = tx.prepare("SELECT connection,profile,revision,value FROM engine_profiles WHERE account=?1").map_err(|_| Error::Storage)?;
            q.query_map([account], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, u64>(2)?, r.get::<_, String>(3)?)))
                .map_err(|_| Error::Storage)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| Error::Storage)?
        };
        for (connection, profile_id, revision, raw) in profiles {
            let mut profile: ProfileConfiguration = serde_json::from_str(&raw).map_err(|_| Error::Storage)?;
            profile.scope.revision = revision.checked_add(1).ok_or(Error::Conflict)?;
            tx.execute("UPDATE engine_profiles SET revision=?4,value=?5 WHERE connection=?1 AND account=?2 AND profile=?3",params![connection,account,profile_id,profile.scope.revision,serde_json::to_string(&profile).map_err(|_|Error::Storage)?]).map_err(|_|Error::Storage)?;
        }
        tx.execute("DELETE FROM engine_catalog_cache WHERE account=?1", [account])
            .map_err(|_| Error::Storage)?;
        tx.commit().map_err(|_| Error::Storage)
    }

    /// Replace profile-private source credentials without exposing vault data or losing assignments.
    pub fn replace_source_connection(
        &mut self,
        profile_id: &str,
        expected: u64,
        connection: &IntegrationConnection,
    ) -> Result<(), Error> {
        let existing = self
            .connections("local")?
            .into_iter()
            .find(|c| c.id == connection.id)
            .ok_or(Error::Forbidden)?;
        if !["vsources", "xtream", "m3u"].contains(&existing.plugin_id.as_str())
            || connection.plugin_id != existing.plugin_id
            || existing.private_profile_id.as_deref() != Some(profile_id)
            || connection.private_profile_id != existing.private_profile_id
            || connection.account_id != "local"
            || connection.revision != existing.revision.checked_add(1).ok_or(Error::Conflict)?
        {
            return Err(Error::Forbidden);
        }
        let scope = Scope {
            connection_id: "local".into(),
            account_id: "local".into(),
            profile_id: profile_id.into(),
            revision: expected,
        };
        let mut profile = self.profile(&scope)?.ok_or(Error::Forbidden)?;
        if profile.scope.revision != expected {
            return Err(Error::Conflict);
        }
        profile.scope.revision = expected.checked_add(1).ok_or(Error::Conflict)?;
        if let Some(assignment) = profile
            .assignments
            .iter_mut()
            .find(|a| a.connection_id == connection.id)
        {
            assignment.enabled = connection.capabilities.clone();
        } else {
            profile.assignments.push(ProfileAssignment {
                connection_id: connection.id.clone(),
                enabled: connection.capabilities.clone(),
            });
        }
        let tx = self.db.transaction().map_err(|_| Error::Storage)?;
        let updated=tx.execute("UPDATE engine_profiles SET revision=?4,value=?5 WHERE connection=?1 AND account=?2 AND profile=?3 AND revision=?6",params![scope.connection_id,scope.account_id,scope.profile_id,profile.scope.revision,serde_json::to_string(&profile).map_err(|_|Error::Storage)?,expected]).map_err(|_|Error::Storage)?;
        if updated != 1 {
            return Err(Error::Conflict);
        }
        tx.execute(
            "UPDATE engine_connections SET value=?2 WHERE id=?1 AND account='local'",
            params![
                connection.id,
                serde_json::to_string(connection).map_err(|_| Error::Storage)?
            ],
        )
        .map_err(|_| Error::Storage)?;
        tx.commit().map_err(|_| Error::Storage)
    }
}

#[cfg(test)]
mod order_tests {
    use super::*;
    use crate::{capabilities::Capability, presentation::Card};

    fn addon(id: &str) -> IntegrationConnection {
        IntegrationConnection {
            id: id.into(),
            plugin_id: "stremio".into(),
            account_id: "local".into(),
            private_profile_id: None,
            name: id.into(),
            enabled: true,
            revision: 0,
            capabilities: vec![Capability::Discovery],
        }
    }

    fn ids(store: &Store) -> Vec<String> {
        store.connections("local").unwrap().into_iter().map(|c| c.id).collect()
    }

    fn with_profile(store: &mut Store) -> Scope {
        let profile = ProfileConfiguration::local("local".into(), "default".into(), "Default".into());
        store.save_profile(&profile, None).unwrap();
        profile.scope
    }

    #[test]
    fn installs_append_in_installation_order() {
        let mut store = Store::memory().unwrap();
        with_profile(&mut store);
        for id in ["addon:z", "addon:a", "addon:m"] {
            store.install("default", &addon(id)).unwrap();
        }
        assert_eq!(ids(&store), ["addon:z", "addon:a", "addon:m"]);
    }

    #[test]
    fn reorder_persists_across_restart_and_invalidates_catalog_cache() {
        let path = std::env::temp_dir().join(format!("viptv-order-{}-{:?}.sqlite", std::process::id(), std::thread::current().id()));
        {
            let mut store = Store::open(&path).unwrap();
            let scope = with_profile(&mut store);
            for id in ["addon:a", "addon:b", "addon:c"] {
                store.install("default", &addon(id)).unwrap();
            }
            let scope = store.profile(&scope).unwrap().unwrap().scope;
            store.cache_catalog(&scope, "row", &[] as &[Card], 1).unwrap();
            store
                .reorder_connections("local", &["addon:c".into(), "addon:a".into(), "addon:b".into()])
                .unwrap();
            let after = store.profile(&scope).unwrap().unwrap().scope;
            assert_eq!(after.revision, scope.revision + 1);
            let cached: i64 = store.db.query_row("SELECT COUNT(*) FROM engine_catalog_cache", [], |r| r.get(0)).unwrap();
            assert_eq!(cached, 0);
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(ids(&store), ["addon:c", "addon:a", "addon:b"]);
        drop(store);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn reorder_rejects_duplicate_unknown_and_missing_ids_without_changes() {
        let mut store = Store::memory().unwrap();
        let scope = with_profile(&mut store);
        for id in ["addon:a", "addon:b"] {
            store.install("default", &addon(id)).unwrap();
        }
        let revision = store.profile(&scope).unwrap().unwrap().scope.revision;
        for bad in [
            vec!["addon:a", "addon:a"],
            vec!["addon:b", "addon:x"],
            vec!["addon:b"],
            vec!["addon:b", "addon:a", "addon:x"],
        ] {
            let bad: Vec<String> = bad.into_iter().map(Into::into).collect();
            assert_eq!(store.reorder_connections("local", &bad), Err(Error::InvalidQuery));
        }
        assert_eq!(ids(&store), ["addon:a", "addon:b"]);
        assert_eq!(store.profile(&scope).unwrap().unwrap().scope.revision, revision);
    }

    #[test]
    fn legacy_table_migrates_keeping_rows_in_their_previous_order() {
        let path = std::env::temp_dir().join(format!("viptv-legacy-{}-{:?}.sqlite", std::process::id(), std::thread::current().id()));
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch("CREATE TABLE engine_connections(id TEXT PRIMARY KEY, account TEXT NOT NULL, value TEXT NOT NULL);").unwrap();
            for id in ["addon:b", "addon:a", "addon:c"] {
                db.execute(
                    "INSERT INTO engine_connections VALUES(?1,'local',?2)",
                    params![id, serde_json::to_string(&addon(id)).unwrap()],
                )
                .unwrap();
            }
        }
        let mut store = Store::open(&path).unwrap();
        assert_eq!(ids(&store), ["addon:a", "addon:b", "addon:c"]);
        with_profile(&mut store);
        store.install("default", &addon("addon:0")).unwrap();
        assert_eq!(ids(&store), ["addon:a", "addon:b", "addon:c", "addon:0"]);
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(ids(&store), ["addon:a", "addon:b", "addon:c", "addon:0"]);
        drop(store);
        std::fs::remove_file(path).unwrap();
    }
}
