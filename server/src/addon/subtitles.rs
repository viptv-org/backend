use super::*;
use viptv_engine::stremio::{self, SubtitleExtras, SubtitleFile};

const DISCOVERY: Duration = Duration::from_secs(2);
const LATE_ANSWER: Duration = Duration::from_secs(10);

pub(crate) struct SubtitleResult {
    pub provider_id: String,
    pub name: String,
    pub files: Option<Vec<SubtitleFile>>,
}

impl Addons {
    pub(crate) async fn subtitles(
        &self,
        kind: &str,
        id: &str,
        extras: &SubtitleExtras,
    ) -> Result<Vec<SubtitleResult>, String> {
        let mut results = Vec::new();
        let mut pending = tokio::task::JoinSet::new();
        for (addon_id, base, manifest) in self.async_entries().await?.into_iter().take(12) {
            let Some(url) = stremio::subtitle_url(&base, &manifest, kind, id, extras)
                .map_err(|_| "Invalid subtitle request")?
            else {
                continue;
            };
            let index = results.len();
            results.push(SubtitleResult {
                provider_id: format!("addon:{addon_id}"),
                name: manifest["name"]
                    .as_str()
                    .unwrap_or("Stremio addon")
                    .chars()
                    .take(128)
                    .collect(),
                files: None,
            });
            let addons = self.for_subtitles();
            pending.spawn(async move {
                let files = tokio::time::timeout(LATE_ANSWER, addons.fetch(&url, 60))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .and_then(|response| stremio::read_subtitles(&response.to_string()).ok());
                (index, files)
            });
        }
        let deadline = tokio::time::Instant::now() + DISCOVERY;
        while let Ok(Some(answer)) = tokio::time::timeout_at(deadline, pending.join_next()).await {
            if let Ok((index, files)) = answer {
                results[index].files = files;
            }
        }
        pending.detach_all();
        Ok(results)
    }
}
