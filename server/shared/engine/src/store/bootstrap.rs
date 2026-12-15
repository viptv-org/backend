use super::*;
impl Store {
    pub fn bootstrap_done(&self, step: &str) -> Result<bool, Error> {
        self.db
            .query_row("SELECT EXISTS(SELECT 1 FROM engine_bootstrap WHERE step=?1)", [step], |r| r.get(0))
            .map_err(|_| Error::Storage)
    }
    pub fn mark_bootstrap_done(&mut self, step: &str) -> Result<(), Error> {
        self.db
            .execute("INSERT OR IGNORE INTO engine_bootstrap(step) VALUES(?1)", [step])
            .map(|_| ())
            .map_err(|_| Error::Storage)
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
}
