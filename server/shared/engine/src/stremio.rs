//! Bounded Stremio manifest and media projections shared by native and server hosts.
mod manifest;
mod browse;
pub use browse::{
    CatalogQuery, ExtraValues, catalog_controls, catalog_entries, catalog_extras, catalog_pageable,
    discovery_plan, discovery_urls,
};
mod media;
mod original_language;
mod streams;
mod source_metadata;
mod release_facts;
mod release_subtitles;
pub use release_facts::{
    AUDIO_CODECS, AUDIO_FLAGS, BINGE_GROUP_MAX, CONTAINERS, DELIVERIES, DV_BASE_LAYERS,
    DYNAMIC_RANGES, RELEASE_TYPES, VIDEO_CODECS, ReleaseFacts, source_release_facts,
    stream_delivery,
};
pub use source_metadata::{
    parse_size_bytes, source_audio_languages, source_detail, source_quality_height,
    source_size_bytes,
};
mod subtitle_text;
mod subtitle_encoding;
mod subtitles;
pub use manifest::{
    Catalog, Manifest, TrackingEvents, TrackingResource, catalog_url, manifest_url, meta_url,
    parse_manifest, search_urls,
};
pub use media::{cards, detail, detail_document, detail_page, episode_cards};
pub use original_language::original_language;
pub use streams::{PlayableSource, SourceCandidate, SourcePresentation, read_streams, stream_url};
pub use subtitle_text::subtitle_vtt;
pub use subtitle_encoding::subtitle_bytes_vtt;
pub use subtitles::{
    SubtitleCandidate, SubtitleExtras, SubtitleFile, SubtitleProvider, SubtitleSnapshot,
    read_subtitles, subtitle_url,
};
