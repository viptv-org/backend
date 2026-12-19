//! Canonical live channel/guide contracts; private URI resolution stays inside the host.
use crate::{
    Error, capabilities::Availability, presentation::Card, profile::IntegrationConnection,
};
use facet::Facet;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use url::Url;
mod guide;
#[cfg(feature = "source-runtime")]
mod xmltv_body;
#[cfg(feature = "source-runtime")]
pub use xmltv_body::{decode_body, decode_xmltv_body};
mod m3u;
pub use guide::{parse_xmltv, parse_xtream_guide};
pub use m3u::parse_m3u;
/// Upper bound on a playlist document (M3U or Xtream JSON) the live runtime will
/// fetch, decode and parse. Past it the fetch errors with a distinct code rather
/// than truncating, so large channel lists never silently lose entries.
pub const LIVE_PLAYLIST_LIMIT: usize = 50 * 1024 * 1024;
#[derive(Clone, Debug, Serialize, Deserialize, Facet)]
pub struct LiveGroup {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_adult: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_count: Option<u64>,
}
#[derive(Clone, Debug, Serialize, Deserialize, Facet)]
pub struct LiveChannel {
    pub id: String,
    pub connection_id: String,
    pub card: Card,
    pub group_id: Option<String>,
    pub group_name: Option<String>,
    #[serde(default)]
    pub group_ids: Vec<String>,
    #[serde(default)]
    pub number: u32,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epg_source: Option<String>,
}
impl LiveChannel {
    pub fn in_group(&self, id: &str) -> bool {
        self.group_id.as_deref() == Some(id) || self.group_ids.iter().any(|group| group == id)
    }
}
pub fn provider_channel_number(value: Option<&str>) -> Option<u32> {
    value?.trim().parse().ok().filter(|number| *number > 0)
}
pub fn channel_numbers(provider: impl IntoIterator<Item = Option<u32>>) -> Vec<u32> {
    let mut taken = std::collections::HashSet::new();
    let mut numbers: Vec<Option<u32>> = provider
        .into_iter()
        .map(|number| number.filter(|number| taken.insert(*number)))
        .collect();
    for (position, number) in numbers.iter_mut().enumerate() {
        if number.is_none() {
            let mut fallback = position as u32 + 1;
            while !taken.insert(fallback) {
                fallback += 1;
            }
            *number = Some(fallback);
        }
    }
    numbers.into_iter().flatten().collect()
}
pub fn number_channels(channels: &mut [PrivateChannel], provider: Vec<Option<u32>>) {
    for (channel, number) in channels.iter_mut().zip(channel_numbers(provider)) {
        channel.channel.number = number;
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, Facet)]
pub struct LivePage {
    pub channels: Vec<LiveChannel>,
    pub groups: Vec<LiveGroup>,
    pub connections: Vec<IntegrationConnection>,
    pub next_cursor: Option<String>,
    pub complete: bool,
    pub availability: Availability,
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineup_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_group_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adult_filtered: Option<bool>,
}
#[derive(Clone, Debug, Serialize, Deserialize, Facet)]
pub struct LiveProgram {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub start_millis: u64,
    pub end_millis: u64,
    #[serde(default)]
    pub new: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, Facet)]
pub struct LiveGuide {
    pub channel_id: String,
    pub programs: Vec<LiveProgram>,
    pub availability: Availability,
    pub reason: Option<String>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, Facet)]
#[serde(deny_unknown_fields)]
pub struct LiveQuery {
    pub connection_id: Option<String>,
    pub group_id: Option<String>,
    pub search: Option<String>,
    #[serde(default)]
    pub offset: u32,
    pub limit: Option<u32>,
    /// Retain the navigation budget when a reverse slice near zero is shorter.
    /// Older requests/serializers omit this optional remote paging fact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
}
impl LiveQuery {
    pub fn validate(&self) -> Result<(), Error> {
        // The offset addresses the server's directory; it is not a page-size
        // budget. In particular, emitted cursors must remain valid after 10k.
        if self.limit.is_some_and(|v| v == 0 || v > 200)
            || self.page_size.is_some_and(|v| v == 0 || v > 200)
            || self
                .search
                .as_ref()
                .is_some_and(|v| v.len() > 200 || v.chars().any(char::is_control))
            || self.connection_id.as_ref().is_some_and(|v| v.len() > 128)
            || self.group_id.as_ref().is_some_and(|v| v.len() > 256)
        {
            return Err(Error::InvalidQuery);
        }
        Ok(())
    }
}
/// Vault-only data. Never serialize this into live directory or guide responses.
#[derive(Clone, Serialize, Deserialize)]
pub struct LiveSource {
    pub url: String,
    pub headers: BTreeMap<String, String>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct PrivateChannel {
    pub channel: LiveChannel,
    pub epg_id: Option<String>,
    pub stream_id: Option<String>,
    pub sources: Vec<LiveSource>,
    #[serde(default)]
    pub groups: Vec<LiveGroup>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct M3uConfiguration {
    pub playlist_url: String,
    #[serde(default)]
    pub epg_url: Option<String>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct XtreamConfiguration {
    pub server_url: String,
    pub username: String,
    pub password: String,
}
impl M3uConfiguration {
    pub fn validate(&self) -> Result<(), Error> {
        let url = Url::parse(&self.playlist_url).map_err(|_| Error::InvalidQuery)?;
        viptv_provider::validate_url(url.as_str()).map_err(|_| Error::InvalidQuery)?;
        if url.as_str().len() > 16384 {
            return Err(Error::InvalidQuery);
        }
        if let Some(epg) = self.epg_url.as_ref().filter(|s| !s.is_empty()) {
            viptv_provider::validate_url(epg).map_err(|_| Error::InvalidQuery)?;
        }
        Ok(())
    }
}
impl XtreamConfiguration {
    pub fn validate(&self) -> Result<(), Error> {
        viptv_provider::normalize::base_url(&self.server_url).map_err(|_| Error::InvalidQuery)?;
        if [&self.username, &self.password]
            .iter()
            .any(|v| v.is_empty() || v.len() > 256 || v.chars().any(char::is_control))
        {
            return Err(Error::InvalidQuery);
        }
        Ok(())
    }
}
pub fn channel_id(connection: &str, identity: &str) -> String {
    use sha2::Digest;
    format!(
        "live:{:x}",
        sha2::Sha256::digest(format!("{connection}\0{identity}").as_bytes())
    )
}
pub fn live_card(id: String, name: String, logo: Option<String>, provider_id: String) -> Card {
    Card {
        metadata_origin:None,
        direct_play: false,
        identity: crate::identity::MediaIdentity {
            id,
            kind: "live".into(),
            ids: vec![],
            episode: None,
            edition: None,
        },
        provider_id,
        title: name,
        subtitle: None,
        description: None,
        poster: logo.clone(),
        landscape: logo,
        logo: None,
        progress: None,
        badges: vec![],
        parent_identity: None,
        added_at_millis: None,
        released_at_millis: None,
        released_at_date: None,
        category: Some("live".into()),
        metadata: None,
    }
}
pub fn artwork(raw: Option<&str>) -> Option<String> {
    let url = Url::parse(raw?).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(url.to_string())
}
pub fn xtream_request(
    configuration: &XtreamConfiguration,
    action: &str,
    stream: Option<&str>,
) -> Result<Url, Error> {
    configuration.validate()?;
    if !["get_live_streams", "get_live_categories", "get_short_epg"].contains(&action) {
        return Err(Error::InvalidQuery);
    }
    let mut url = viptv_provider::normalize::endpoint(&configuration.server_url, "player_api.php")
        .map_err(|_| Error::InvalidQuery)?;
    url.query_pairs_mut()
        .append_pair("username", &configuration.username)
        .append_pair("password", &configuration.password)
        .append_pair("action", action);
    if let Some(id) = stream {
        url.query_pairs_mut().append_pair("stream_id", id);
    }
    Ok(url)
}
pub fn parse_xtream(
    raw: &str,
    connection: &str,
    configuration: &XtreamConfiguration,
) -> Result<Vec<PrivateChannel>, Error> {
    if raw.len() > LIVE_PLAYLIST_LIMIT {
        return Err(Error::TooLarge);
    }
    let values: Vec<serde_json::Value> =
        serde_json::from_str(raw).map_err(|_| Error::InvalidQuery)?;
    let mut output = Vec::new();
    let mut numbers = Vec::new();
    for value in values.into_iter() {
        let Some(stream) = viptv_provider::normalize::scalar(&value["stream_id"]) else {
            continue;
        };
        let Some(name) = value["name"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 512)
        else {
            continue;
        };
        let id = channel_id(connection, &stream);
        let url = viptv_provider::normalize::media_url(
            &configuration.server_url,
            &configuration.username,
            &configuration.password,
            "live",
            &stream,
            "ts",
        )
        .map_err(|_| Error::InvalidQuery)?;
        numbers.push(provider_channel_number(
            viptv_provider::normalize::scalar(&value["num"]).as_deref(),
        ));
        output.push(PrivateChannel {
            channel: LiveChannel {
                id: id.clone(),
                connection_id: connection.into(),
                card: live_card(
                    id,
                    name.into(),
                    artwork(value["stream_icon"].as_str()),
                    connection.into(),
                ),
                group_id: viptv_provider::normalize::scalar(&value["category_id"]),
                group_name: None,
                group_ids: viptv_provider::normalize::scalar(&value["category_id"])
                    .into_iter()
                    .collect(),
                number: 0,
                display_name: None,
                source_count: None,
                health: None,
                quality_label: None,
                epg_source: None,
            },
            epg_id: value["epg_channel_id"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 256)
                .map(str::to_owned),
            stream_id: Some(stream),
            groups: vec![],
            sources: vec![LiveSource {
                url,
                headers: BTreeMap::new(),
            }],
        });
    }
    number_channels(&mut output, numbers);
    Ok(output)
}

pub fn xtream_groups(raw: &str) -> Result<Vec<LiveGroup>, Error> {
    let values: Vec<serde_json::Value> =
        serde_json::from_str(raw).map_err(|_| Error::InvalidQuery)?;
    Ok(values
        .into_iter()
        .filter_map(|v| {
            Some(LiveGroup {
                id: viptv_provider::normalize::scalar(&v["category_id"])?,
                label: v["category_name"].as_str()?.to_owned(),
                hidden: None,
                is_adult: None,
                connection_id: None,
                channel_count: None,
            })
        })
        .collect())
}
