use super::*;
use origins::MetadataProof;

pub(crate) fn normalised(value: &str) -> Option<String> {
    viptv_engine::stremio::original_language(&json!({"original_language": value}))
}

pub(crate) fn known(
    app: &App,
    kind: &str,
    id: Option<&str>,
    proof: Option<&MetadataProof>,
) -> Option<String> {
    let proven = proof.and_then(|proof| proof.card.metadata.as_ref()?.original_language.clone());
    proven.or_else(|| {
        let mut loaded = source_integrations::cached_metadata(app, kind, id?, |metadata| {
            metadata.original_language.clone()
        });
        loaded.sort();
        loaded.dedup();
        if loaded.len() == 1 {
            loaded.pop()
        } else {
            None
        }
    })
}
