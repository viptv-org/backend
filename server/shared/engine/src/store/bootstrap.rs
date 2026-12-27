use super::*;
impl Store {
    pub fn bootstrap_done(&self, step: &str) -> Result<bool, Error> {
        self.db
            .query_row("SELECT EXISTS(SELECT 1 FROM engine_bootstrap WHERE step=?1)", [step], |r| r.get(0))
            .map_err(|_| Error::Storage)
    }
    pub fn mark_bootstrap_done(&mut self, step: &str) -> Result<(), Error> {
        Self::write_bootstrap_done(&self.db, step)
    }
    fn write_bootstrap_done(db: &Connection, step: &str) -> Result<(), Error> {
        db.execute("INSERT OR IGNORE INTO engine_bootstrap(step) VALUES(?1)", [step])
            .map(|_| ())
            .map_err(|_| Error::Storage)
    }
    /// A removed add-on leaves the catalog rows that Home loaded with it.
    pub fn never_had_an_addon(&self) -> Result<bool, Error> {
        self.db
            .query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM engine_connections WHERE account='local' AND json_extract(value,'$.plugin_id')='stremio')
                    AND NOT EXISTS(SELECT 1 FROM engine_catalog_cache WHERE account='local')",
                [],
                |r| r.get(0),
            )
            .map_err(|_| Error::Storage)
    }
    pub fn install_default_addon(
        &mut self,
        step: &str,
        new_profile: Option<&ProfileConfiguration>,
        profile_id: &str,
        connection: &IntegrationConnection,
    ) -> Result<(), Error> {
        let tx = self.db.transaction().map_err(|_| Error::Storage)?;
        if let Some(profile) = new_profile {
            Self::write_profile(&tx, profile, None)?;
        }
        Self::write_connection(&tx, profile_id, connection)?;
        Self::write_bootstrap_done(&tx, step)?;
        tx.commit().map_err(|_| Error::Storage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bootstrap_steps_persist_once_marked() {
        let path = std::env::temp_dir().join(format!(
            "viptv-bootstrap-{}-{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let mut store = Store::open(&path).unwrap();
        assert!(!store.bootstrap_done("seed").unwrap());
        store.mark_bootstrap_done("seed").unwrap();
        store.mark_bootstrap_done("seed").unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert!(store.bootstrap_done("seed").unwrap());
        assert!(!store.bootstrap_done("other").unwrap());
        drop(store);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn a_default_addon_is_installed_with_its_profile_and_its_mark_or_not_at_all() {
        let profile = ProfileConfiguration::local("local".into(), "default".into(), "Default".into());
        let addon = IntegrationConnection {
            id: "addon:1".into(),
            plugin_id: "stremio".into(),
            account_id: "local".into(),
            private_profile_id: None,
            name: "Default add-on".into(),
            enabled: true,
            revision: 0,
            capabilities: Default::default(),
        };
        for table in ["engine_profiles", "engine_connections", "engine_bootstrap"] {
            let mut store = Store::memory().unwrap();
            store
                .db
                .execute_batch(&format!(
                    "CREATE TRIGGER full BEFORE INSERT ON {table} BEGIN SELECT RAISE(ABORT,'full'); END"
                ))
                .unwrap();
            assert_eq!(store.install_default_addon("seed", Some(&profile), "default", &addon), Err(Error::Storage), "{table}");
            assert!(store.profiles("local", "local").unwrap().is_empty(), "{table}");
            assert!(store.connections("local").unwrap().is_empty(), "{table}");
            assert!(!store.bootstrap_done("seed").unwrap(), "{table}");
            store.db.execute_batch("DROP TRIGGER full").unwrap();
            store.install_default_addon("seed", Some(&profile), "default", &addon).unwrap();
            assert_eq!(store.profiles("local", "local").unwrap()[0].assignments[0].connection_id, addon.id, "{table}");
            assert_eq!(store.connections("local").unwrap().len(), 1, "{table}");
            assert!(store.bootstrap_done("seed").unwrap(), "{table}");
        }
    }
}
