use super::*;
use crate::engine_v3::live::matcher::StreamCandidate;
use std::collections::{BTreeMap, BTreeSet};
use viptv_engine::profile::ProfileConfiguration;

const MAX_STREAMS: usize = 250_000;
const MAX_LINEUP_ROWS: usize = 32_768;

pub(super) const CHANNEL_PROOF: &str = "json_array(
    c.id,c.lineup_id,c.channel_number,c.sort_order,c.channel_name,c.category_name,
    c.logo_url,c.epg_id,c.pinned_epg_id,s.source_id,s.raw_channel_id,
    s.stream_name,s.match_method,s.match_score,s.quality_rank,s.priority)";

#[derive(PartialEq, Eq)]
pub(super) struct Context {
    pub account: i64,
    pub sources: BTreeMap<String, (String, [u8; 32])>,
    pub saved: Saved,
    pub revision: u64,
    pub epoch: Option<String>,
    hidden: BTreeMap<String, BTreeSet<String>>,
    pub generations: BTreeMap<String, i64>,
}

#[derive(Default, PartialEq, Eq)]
pub(super) struct Saved {
    pub occupied: HashSet<u32>,
    pub preset_order: BTreeMap<u32, i32>,
    pub names: HashSet<String>,
    pub used: HashSet<(String, String)>,
    pub fingerprint: String,
}

#[derive(PartialEq, Eq)]
pub(super) struct Candidate {
    pub stream: StreamCandidate,
    pub identity: String,
}

pub(super) fn authorize(
    db: &Connection,
    app: &App,
    lease: &ResourceLease,
) -> Result<Context, ApiError> {
    let account = organize_http::authorize_write(db, lease)?;
    let profile = lease.principal.profile_id().ok_or_else(auth::forbidden)?;
    if !available(db, app, lease, account)? {
        return Err(unavailable());
    }
    let stored: Option<(u64, String)> = db.query_row(
        "SELECT revision,value FROM engine_profile_configuration WHERE account_id=?1 AND profile_id=?2",
        params![account, profile],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional().map_err(db_error)?;
    let revision = stored.as_ref().map_or(0, |(revision, _)| *revision);
    let config = stored
        .map(|(_, value)| serde_json::from_str::<ProfileConfiguration>(&value))
        .transpose()
        .map_err(|_| auth::forbidden())?;
    let sources: BTreeMap<_, _> = connections(db, account, profile)?
        .into_iter()
        .filter(|connection| {
            connection.enabled && connection.capabilities.contains(&Capability::LiveTv)
        })
        .filter(|connection| {
            config.as_ref().map_or_else(
                || connection.private_profile_id.is_none(),
                |config| {
                    config.assignments.iter().any(|assignment| {
                        assignment.connection_id == connection.id
                            && assignment.enabled.contains(&Capability::LiveTv)
                    })
                },
            )
        })
        .map(|connection| {
            let proof =
                crate::sources::source_configuration(db, &connection.id)?.ok_or_else(stale)?;
            Ok((connection.id, (connection.name, proof)))
        })
        .collect::<Result<_, ApiError>>()?;
    let mut generations: BTreeMap<String, i64> = db
        .prepare(
            "SELECT 'iptv:'||g.provider_id,g.generation FROM provider_live_generations g
             JOIN provider_ownership o ON o.provider_id=g.provider_id WHERE o.account_id=?1",
        )
        .map_err(db_error)?
        .query_map([account], |row| Ok((row.get::<_, String>(0)?, row.get(1)?)))
        .map_err(db_error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_error)?;
    generations.retain(|id, _| sources.contains_key(id));
    let mut hidden = BTreeMap::<_, BTreeSet<_>>::new();
    for ((source, category), rule) in categories::load_rules(db, account)? {
        if rule.hidden {
            hidden.entry(source).or_default().insert(category);
        }
    }
    let epoch = db
        .query_row(
            "SELECT epoch FROM live_lineup_gap_batch WHERE account_id=?1",
            [account],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    Ok(Context {
        account,
        sources,
        saved: saved(db, account)?,
        revision,
        epoch,
        hidden,
        generations,
    })
}

fn saved(db: &Connection, account: i64) -> Result<Saved, ApiError> {
    let mut saved = Saved::default();
    let mut statement = db
        .prepare(&format!(
            "SELECT c.channel_number,c.sort_order,c.channel_name,s.source_id,s.raw_channel_id,
                {CHANNEL_PROOF},c.lineup_id=?2
         FROM live_lineup_channels c LEFT JOIN live_lineup_channel_streams s ON s.channel_id=c.id
         WHERE c.account_id=?1 AND (c.lineup_id=?2 OR c.lineup_id LIKE 'custom:%')
         ORDER BY c.id,s.source_id,s.raw_channel_id
         LIMIT ?3",
        ))
        .map_err(db_error)?;
    let mut rows = statement
        .query(params![account, PRESET, MAX_LINEUP_ROWS + 1])
        .map_err(db_error)?;
    let mut hash = Sha256::new();
    let mut count = 0;
    while let Some(row) = rows.next().map_err(db_error)? {
        count += 1;
        if count > MAX_LINEUP_ROWS {
            return Err(unavailable());
        }
        let number = row.get(0).map_err(db_error)?;
        saved.occupied.insert(number);
        if row.get::<_, bool>(6).map_err(db_error)? {
            saved
                .preset_order
                .insert(number, row.get(1).map_err(db_error)?);
        }
        let name: String = row.get(2).map_err(db_error)?;
        saved.names.insert(name.trim().to_lowercase());
        if let Some(source) = row.get::<_, Option<String>>(3).map_err(db_error)? {
            saved.used.insert((source, row.get(4).map_err(db_error)?));
        }
        hash.update(row.get::<_, String>(5).map_err(db_error)?);
    }
    saved.fingerprint = format!("{:x}", hash.finalize());
    Ok(saved)
}

impl Context {
    pub fn caches<'a>(
        &self,
        app: &'a App,
    ) -> Result<Option<tokio::sync::MutexGuard<'a, HashMap<String, Cache>>>, ApiError> {
        self.sources
            .keys()
            .any(|s| !s.starts_with("iptv:"))
            .then(|| app.live_cache.try_lock())
            .transpose()
            .map_err(|_| stale())
    }

    fn hidden(&self, source: &str, id: &str) -> bool {
        self.hidden.get(source).is_some_and(|set| set.contains(id))
    }

    pub fn providers(
        &self,
        db: &Connection,
        wanted: Option<&HashSet<&str>>,
    ) -> Result<Vec<Candidate>, ApiError> {
        let ids: Vec<i64> = self
            .sources
            .keys()
            .filter_map(|s| s.strip_prefix("iptv:")?.parse().ok())
            .collect();
        let mut out = Vec::new();
        let selection = if wanted.is_some() {
            " AND l.id IN (SELECT value FROM json_each(?4))"
        } else {
            ""
        };
        let mut statement = db.prepare(&format!(
            "SELECT l.provider_id,l.id,l.name,l.category, l.epg_channel_id,l.stream_id,l.category_id,
                    c.name
             FROM provider_live l
             LEFT JOIN provider_live_categories_v2 c ON c.provider_id=l.provider_id AND c.id=l.category_id
             LEFT JOIN live_category_rules r ON r.account_id=?1 AND r.source_id='iptv:'||l.provider_id
                    AND r.category_id=l.category_id
             WHERE l.provider_id IN (SELECT value FROM json_each(?2)) AND l.is_adult=0
               AND COALESCE(c.is_adult,0)=0 AND COALESCE(r.hidden,0)=0
               AND length(l.id)<=256 AND length(l.name)<=512 AND length(l.stream_id)<=256
               AND COALESCE(length(l.category),0)<=512 AND COALESCE(length(c.name),0)<=512
               AND COALESCE(length(l.epg_channel_id),0)<=256 AND COALESCE(length(l.category_id),0)<=256
               {selection} LIMIT ?3"
        )).map_err(db_error)?;
        statement
            .raw_bind_parameter(1, self.account)
            .map_err(db_error)?;
        statement
            .raw_bind_parameter(2, json!(ids).to_string())
            .map_err(db_error)?;
        statement
            .raw_bind_parameter(3, MAX_STREAMS + 1)
            .map_err(db_error)?;
        if let Some(selected) = wanted {
            statement
                .raw_bind_parameter(4, json!(selected).to_string())
                .map_err(db_error)?;
        }
        let mut rows = statement.raw_query();
        while let Some(row) = rows.next().map_err(db_error)? {
            if out.len() == MAX_STREAMS {
                return Err(unavailable());
            }
            let source_id = format!("iptv:{}", row.get::<_, i64>(0).map_err(db_error)?);
            let category: Option<String> = row.get(3).map_err(db_error)?;
            let saved_category: Option<String> = row.get(7).map_err(db_error)?;
            if let (Some(raw), Some(saved)) = (&category, &saved_category) {
                if raw != saved
                    && (suggestions::conflicting_group(raw)
                        || suggestions::conflicting_group(saved))
                {
                    continue;
                }
            }
            let stream_id: String = row.get(5).map_err(db_error)?;
            let group_id: Option<String> = row.get(6).map_err(db_error)?;
            let raw_channel_id: String = row.get(1).map_err(db_error)?;
            if raw_channel_id.is_empty()
                || (raw_channel_id.starts_with("iptv:")
                    && raw_channel_id != format!("{source_id}:{stream_id}"))
            {
                continue;
            }
            out.push(Candidate {
                identity: json!([stream_id, group_id, saved_category]).to_string(),
                stream: StreamCandidate {
                    source_id,
                    raw_channel_id,
                    name: row.get(2).map_err(db_error)?,
                    category_name: category.or(saved_category),
                    logo_url: None,
                    epg_id: row.get(4).map_err(db_error)?,
                },
            });
        }
        Ok(out)
    }

    pub fn append_private(
        &self,
        private: Option<&HashMap<String, Cache>>,
        wanted: Option<&HashSet<&str>>,
        out: &mut Vec<Candidate>,
    ) -> Result<(), ApiError> {
        if let Some(caches) = private {
            for source in self.sources.keys().filter(|s| !s.starts_with("iptv:")) {
                let Some(cache) = caches
                    .get(source)
                    .filter(|c| c.expires > Instant::now() && c.revision == self.revision as i64)
                else {
                    continue;
                };
                let blocked = |g: &LiveGroup| {
                    g.is_adult == Some(true)
                        || g.hidden == Some(true)
                        || self.hidden(source, &g.id)
                        || suggestions::conflicting_group(&g.label)
                };
                let excluded: HashSet<_> = cache
                    .groups
                    .iter()
                    .filter(|g| blocked(g))
                    .map(|g| &g.id)
                    .collect();
                for entry in &cache.channels {
                    let ch = &entry.channel;
                    if wanted.is_some_and(|ids| !ids.contains(ch.id.as_str()))
                        || ch.connection_id != *source
                        || entry.sources.len() != 1
                        || ch
                            .group_id
                            .iter()
                            .chain(&ch.group_ids)
                            .any(|id| self.hidden(source, id) || excluded.contains(id))
                        || entry.groups.iter().any(blocked)
                    {
                        continue;
                    }
                    if out.len() == MAX_STREAMS {
                        return Err(unavailable());
                    }
                    let proof = serde_json::to_vec(&(
                        source,
                        &ch.id,
                        &ch.card.title,
                        &entry.epg_id,
                        &entry.stream_id,
                        &entry.sources,
                        &ch.group_name,
                        &ch.group_id,
                        &ch.group_ids,
                        &entry.groups,
                    ))
                    .map_err(|_| unavailable())?;
                    out.push(Candidate {
                        identity: format!("{:x}", Sha256::digest(proof)),
                        stream: StreamCandidate {
                            source_id: source.clone(),
                            raw_channel_id: ch.id.clone(),
                            name: ch.card.title.clone(),
                            category_name: ch.group_name.clone(),
                            logo_url: None,
                            epg_id: entry.epg_id.clone(),
                        },
                    });
                }
            }
        }
        Ok(())
    }

    pub fn private_snapshot(
        &self,
        private: Option<&HashMap<String, Cache>>,
        out: &mut Vec<Candidate>,
    ) -> Result<String, ApiError> {
        let start = out.len();
        self.append_private(private, None, out)?;
        let mut identities: Vec<_> = out[start..].iter().map(|c| &c.identity).collect();
        identities.sort_unstable();
        let mut hash = Sha256::new();
        for identity in identities {
            hash.update(identity);
        }
        Ok(format!("{:x}", hash.finalize()))
    }
}
