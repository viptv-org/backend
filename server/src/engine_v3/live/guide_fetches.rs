use futures::future::{BoxFuture, FutureExt, Shared};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use viptv_engine::live::LiveGuide;

pub(crate) const GUIDE_BUDGET: Duration = Duration::from_secs(3);
const KEEP: Duration = Duration::from_secs(120);
const MAX_ENTRIES: usize = 4096;
const PER_SOURCE: usize = 4;

pub(crate) type GuideResult = Option<LiveGuide>;
type Fetch = Shared<BoxFuture<'static, GuideResult>>;

#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub(super) struct GuideSource {
    pub id: String,
    pub revision: String,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct GuideKey {
    pub account: i64,
    pub profile: i64,
    pub revision: u64,
    pub connections: Arc<[(String, u64)]>,
    pub(super) source: GuideSource,
    pub channel: String,
    pub from: i64,
    pub to: i64,
}

struct Entry {
    fetch: Fetch,
    finished: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct GuideFetches {
    entries: Mutex<HashMap<GuideKey, Entry>>,
    sources: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl GuideFetches {
    pub(super) fn invalidate(&self, account: i64, channel: &str) {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
            .retain(|key, _| key.account != account || key.channel != channel);
    }

    fn source_gate(&self, source: &str) -> Arc<Semaphore> {
        let mut sources = self.sources.lock().unwrap_or_else(|e| e.into_inner());
        sources
            .entry(source.to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(PER_SOURCE)))
            .clone()
    }

    pub(crate) fn start(
        self: &Arc<Self>,
        key: GuideKey,
        fetch: impl std::future::Future<Output = GuideResult> + Send + 'static,
    ) -> Fetch {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        entries.retain(|_, entry| entry.finished.map_or(true, |at| now - at < KEEP));
        if let Some(entry) = entries.get(&key) {
            return entry.fetch.clone();
        }
        let gate = self.source_gate(&key.source.id);
        let fetch: Fetch = async move {
            let _permit = gate.acquire_owned().await.ok();
            fetch.await
        }
        .boxed()
        .shared();
        let registered = entries.len() < MAX_ENTRIES;
        if registered {
            entries.insert(
                key.clone(),
                Entry {
                    fetch: fetch.clone(),
                    finished: None,
                },
            );
        }
        drop(entries);
        let (driver, fetches) = (fetch.clone(), Arc::downgrade(self));
        tokio::spawn(async move {
            let result = driver.await;
            let Some(fetches) = fetches.upgrade().filter(|_| registered) else {
                return;
            };
            let mut entries = fetches.entries.lock().unwrap_or_else(|e| e.into_inner());
            let keep = result.as_ref().map_or(true, |guide| {
                guide.availability != viptv_engine::capabilities::Availability::TemporarilyUnavailable
            });
            if keep {
                if let Some(entry) = entries.get_mut(&key) {
                    entry.finished = Some(Instant::now());
                }
            } else {
                entries.remove(&key);
            }
        });
        fetch
    }
}
