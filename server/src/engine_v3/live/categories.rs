use super::*;
use serde::{Deserialize, Serialize};

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS live_view_settings(
            account_id INTEGER PRIMARY KEY,
            mode TEXT NOT NULL DEFAULT 'raw',
            active_lineup_id TEXT,
            combine_sources INTEGER NOT NULL DEFAULT 1,
            auto_epg_heal INTEGER NOT NULL DEFAULT 1
        );
        CREATE TABLE IF NOT EXISTS live_category_rules(
            account_id INTEGER NOT NULL,
            source_id TEXT NOT NULL,
            category_id TEXT NOT NULL,
            hidden INTEGER NOT NULL DEFAULT 0,
            custom_name TEXT,
            sort_order INTEGER,
            PRIMARY KEY(account_id, source_id, category_id)
        );",
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LiveViewSettings {
    pub mode: String,
    pub active_lineup_id: Option<String>,
    pub combine_sources: bool,
    pub auto_epg_heal: bool,
}

impl Default for LiveViewSettings {
    fn default() -> Self {
        Self {
            mode: "raw".into(),
            active_lineup_id: None,
            combine_sources: true,
            auto_epg_heal: true,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct UpdateSettings {
    pub mode: Option<String>,
    pub active_lineup_id: Option<Option<String>>,
    pub combine_sources: Option<bool>,
    pub auto_epg_heal: Option<bool>,
}

pub(crate) fn get_settings(db: &Connection, account_id: i64) -> Result<LiveViewSettings, ApiError> {
    let row = db
        .query_row(
            "SELECT mode, active_lineup_id, combine_sources, auto_epg_heal
             FROM live_view_settings WHERE account_id=?1",
            [account_id],
            |r| {
                Ok(LiveViewSettings {
                    mode: r.get(0)?,
                    active_lineup_id: r.get(1)?,
                    combine_sources: r.get::<_, i64>(2)? != 0,
                    auto_epg_heal: r.get::<_, i64>(3)? != 0,
                })
            },
        )
        .optional()
        .map_err(db_error)?;
    Ok(row.unwrap_or_default())
}

pub(crate) fn valid_mode(mode: &str) -> bool {
    matches!(mode, "raw" | "combined" | "lineup")
}

pub(crate) fn update_settings(
    db: &Connection,
    account_id: i64,
    patch: UpdateSettings,
) -> Result<LiveViewSettings, ApiError> {
    let mut current = get_settings(db, account_id)?;
    if let Some(mode) = patch.mode {
        if !valid_mode(&mode) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Mode must be one of raw, combined, or lineup".into(),
            ));
        }
        current.mode = mode;
    }
    if let Some(lineup_id) = patch.active_lineup_id {
        let cleaned = lineup_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if cleaned
            .as_deref()
            .is_some_and(|s| s.len() > 128 || s.chars().any(char::is_control))
        {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Invalid active lineup identifier".into(),
            ));
        }
        current.active_lineup_id = cleaned;
    }
    if let Some(combine) = patch.combine_sources {
        current.combine_sources = combine;
    }
    if let Some(auto_heal) = patch.auto_epg_heal {
        current.auto_epg_heal = auto_heal;
    }

    db.execute(
        "INSERT INTO live_view_settings(account_id, mode, active_lineup_id, combine_sources, auto_epg_heal)
         VALUES(?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(account_id) DO UPDATE SET
            mode=excluded.mode,
            active_lineup_id=excluded.active_lineup_id,
            combine_sources=excluded.combine_sources,
            auto_epg_heal=excluded.auto_epg_heal",
        params![
            account_id,
            current.mode,
            current.active_lineup_id,
            i64::from(current.combine_sources),
            i64::from(current.auto_epg_heal),
        ],
    )
    .map_err(db_error)?;
    Ok(current)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct CategoryRule {
    pub hidden: bool,
    pub custom_name: Option<String>,
    pub sort_order: Option<i32>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CategoryRuleInput {
    pub source_id: String,
    pub category_id: String,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub custom_name: Option<String>,
    #[serde(default)]
    pub sort_order: Option<i32>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct AggregatedCategory {
    pub source_id: String,
    pub source_name: String,
    pub category_id: String,
    pub name: String,
    pub custom_name: Option<String>,
    pub channel_count: u64,
    pub is_adult: bool,
    pub hidden: bool,
    pub sort_order: Option<i32>,
}

pub(crate) fn is_adult_category(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.contains("18+") || lower.contains("+18") || lower.contains("x-rated") {
        return true;
    }
    for tok in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        if matches!(
            tok,
            "xxx"
                | "adult"
                | "adults"
                | "adultos"
                | "adulte"
                | "adultes"
                | "porn"
                | "porno"
                | "erotic"
                | "erotica"
                | "erotik"
                | "nsfw"
                | "playboy"
                | "hustler"
                | "brazzers"
                | "redlight"
                | "dorcel"
                | "xrated"
                | "hentai"
                | "onlyfans"
                | "sex"
                | "sexy"
        ) {
            return true;
        }
    }
    false
}

pub(crate) fn load_rules(
    db: &Connection,
    account_id: i64,
) -> Result<HashMap<(String, String), CategoryRule>, ApiError> {
    let mut stmt = db
        .prepare(
            "SELECT source_id, category_id, hidden, custom_name, sort_order
             FROM live_category_rules WHERE account_id=?1",
        )
        .map_err(db_error)?;
    let rows = stmt
        .query_map([account_id], |r| {
            Ok((
                (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
                CategoryRule {
                    hidden: r.get::<_, i64>(2)? != 0,
                    custom_name: r.get(3)?,
                    sort_order: r.get(4)?,
                },
            ))
        })
        .map_err(db_error)?
        .collect::<rusqlite::Result<HashMap<_, _>>>()
        .map_err(db_error)?;
    Ok(rows)
}

pub(crate) fn rules_revision_token(db: &Connection, account_id: i64) -> Result<String, ApiError> {
    let settings = get_settings(db, account_id)?;
    let mut hasher = Sha256::new();
    hasher.update(settings.mode.as_bytes());
    hasher.update([0]);
    if let Some(ref lineup) = settings.active_lineup_id {
        hasher.update(lineup.as_bytes());
    }
    hasher.update([u8::from(settings.combine_sources), u8::from(settings.auto_epg_heal)]);

    let mut stmt = db
        .prepare(
            "SELECT source_id, category_id, hidden, COALESCE(custom_name,''), COALESCE(sort_order,-999999)
             FROM live_category_rules WHERE account_id=?1 ORDER BY source_id, category_id",
        )
        .map_err(db_error)?;
    let mut rows = stmt.query([account_id]).map_err(db_error)?;
    while let Some(row) = rows.next().map_err(db_error)? {
        let s: String = row.get(0).map_err(db_error)?;
        let c: String = row.get(1).map_err(db_error)?;
        let h: i64 = row.get(2).map_err(db_error)?;
        let n: String = row.get(3).map_err(db_error)?;
        let o: i64 = row.get(4).map_err(db_error)?;
        hasher.update(s.as_bytes());
        hasher.update([0]);
        hasher.update(c.as_bytes());
        hasher.update([0]);
        hasher.update(h.to_le_bytes());
        hasher.update(n.as_bytes());
        hasher.update([0]);
        hasher.update(o.to_le_bytes());
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub(crate) fn upsert_rules(
    db: &mut Connection,
    account_id: i64,
    rules: &[CategoryRuleInput],
) -> Result<(), ApiError> {
    if rules.len() > 5000 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Too many category rules in a single update".into(),
        ));
    }
    for rule in rules {
        if rule.source_id.trim().is_empty()
            || rule.source_id.len() > 128
            || rule.source_id.chars().any(char::is_control)
            || rule.category_id.is_empty()
            || rule.category_id.len() > 256
            || rule.category_id.chars().any(char::is_control)
        {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Invalid category rule identifier".into(),
            ));
        }
        if let Some(ref custom) = rule.custom_name {
            if custom.len() > 200 || custom.chars().any(char::is_control) {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "Invalid custom category name".into(),
                ));
            }
        }
    }

    let tx = db.transaction().map_err(db_error)?;
    {
        let mut stmt = tx
            .prepare(
                "INSERT INTO live_category_rules(account_id, source_id, category_id, hidden, custom_name, sort_order)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(account_id, source_id, category_id) DO UPDATE SET
                    hidden=excluded.hidden,
                    custom_name=excluded.custom_name,
                    sort_order=excluded.sort_order",
            )
            .map_err(db_error)?;
        for rule in rules {
            let custom_name = rule
                .custom_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            stmt.execute(params![
                account_id,
                rule.source_id.trim(),
                rule.category_id,
                i64::from(rule.hidden),
                custom_name,
                rule.sort_order,
            ])
            .map_err(db_error)?;
        }
    }
    tx.commit().map_err(db_error)?;
    Ok(())
}

struct CategoryRowInternal {
    ordinal: i64,
    item: AggregatedCategory,
}

pub(crate) fn list_categories(
    db: &Connection,
    live_cache: &HashMap<String, Cache>,
    account_id: i64,
) -> Result<(bool, Vec<AggregatedCategory>), ApiError> {
    let rules = load_rules(db, account_id)?;
    let mut rows: Vec<CategoryRowInternal> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut has_any_source = false;

    let providers: Vec<(i64, String)> = db
        .prepare(
            "SELECT p.id, p.name
             FROM providers p
             JOIN provider_ownership o ON o.provider_id=p.id
             WHERE o.account_id=?1 AND p.enabled=1 AND p.enable_live=1
             ORDER BY p.id",
        )
        .map_err(db_error)?
        .query_map([account_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_error)?;

    if !providers.is_empty() {
        has_any_source = true;
    }

    for (provider_id, provider_name) in providers {
        let source_id = format!("iptv:{provider_id}");
        let counts: HashMap<String, u64> = db
            .prepare(
                "SELECT category_id, COUNT(*)
                 FROM provider_live
                 WHERE provider_id=?1 AND category_id IS NOT NULL
                 GROUP BY category_id",
            )
            .map_err(db_error)?
            .query_map([provider_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?))
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<HashMap<_, _>>>()
            .map_err(db_error)?;

        let mut cat_stmt = db
            .prepare(
                "SELECT id, name, ordinal, is_adult
                 FROM provider_live_categories_v2
                 WHERE provider_id=?1
                 ORDER BY ordinal, id",
            )
            .map_err(db_error)?;
        let cats = cat_stmt
            .query_map([provider_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, bool>(3).unwrap_or(false),
                ))
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;

        for (cat_id, name, ordinal, db_adult) in cats {
            let key = (source_id.clone(), cat_id.clone());
            if !seen.insert(key.clone()) {
                continue;
            }
            let rule = rules.get(&key);
            let channel_count = counts.get(&cat_id).copied().unwrap_or(0);
            let is_adult = db_adult || crate::provider::adult_filter::is_adult_category(&name) || is_adult_category(&name);
            rows.push(CategoryRowInternal {
                ordinal,
                item: AggregatedCategory {
                    source_id: source_id.clone(),
                    source_name: provider_name.clone(),
                    category_id: cat_id,
                    name,
                    custom_name: rule.and_then(|r| r.custom_name.clone()),
                    channel_count,
                    is_adult,
                    hidden: rule.is_some_and(|r| r.hidden),
                    sort_order: rule.and_then(|r| r.sort_order),
                },
            });
        }

        let mut extra_stmt = db
            .prepare(
                "SELECT category_id, COALESCE(category, category_id), MIN(ordinal), COUNT(*)
                 FROM provider_live
                 WHERE provider_id=?1 AND category_id IS NOT NULL
                 GROUP BY category_id
                 ORDER BY MIN(ordinal), category_id",
            )
            .map_err(db_error)?;
        let extras = extra_stmt
            .query_map([provider_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, u64>(3)?,
                ))
            })
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;

        for (cat_id, name, ordinal, channel_count) in extras {
            let key = (source_id.clone(), cat_id.clone());
            if !seen.insert(key.clone()) {
                continue;
            }
            let rule = rules.get(&key);
            let is_adult = is_adult_category(&name);
            rows.push(CategoryRowInternal {
                ordinal: 100_000 + ordinal,
                item: AggregatedCategory {
                    source_id: source_id.clone(),
                    source_name: provider_name.clone(),
                    category_id: cat_id,
                    name,
                    custom_name: rule.and_then(|r| r.custom_name.clone()),
                    channel_count,
                    is_adult,
                    hidden: rule.is_some_and(|r| r.hidden),
                    sort_order: rule.and_then(|r| r.sort_order),
                },
            });
        }
    }

    let mut private_sources: Vec<(String, String)> = Vec::new();
    for (table, prefix, label) in [
        ("engine_m3u_connections", "m3u", "M3U live TV"),
        ("engine_xtream_connections", "xtream", "Xtream live TV"),
    ] {
        let mut stmt = db
            .prepare(&format!(
                "SELECT id FROM {table} WHERE account_id=?1 AND enabled=1 ORDER BY id"
            ))
            .map_err(db_error)?;
        let ids = stmt
            .query_map([account_id], |r| r.get::<_, i64>(0))
            .map_err(db_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?;
        for id in ids {
            has_any_source = true;
            private_sources.push((format!("{prefix}:{id}"), label.into()));
        }
    }

    for (source_id, source_name) in private_sources {
        if let Some(cache) = live_cache.get(&source_id) {
            let mut counts: HashMap<String, u64> = HashMap::new();
            for ch in &cache.channels {
                if let Some(gid) = ch.channel.group_id.as_ref() {
                    *counts.entry(gid.clone()).or_default() += 1;
                }
                for gid in &ch.channel.group_ids {
                    if ch.channel.group_id.as_ref() != Some(gid) {
                        *counts.entry(gid.clone()).or_default() += 1;
                    }
                }
            }
            for (idx, group) in cache.groups.iter().enumerate() {
                let key = (source_id.clone(), group.id.clone());
                if !seen.insert(key.clone()) {
                    continue;
                }
                let rule = rules.get(&key);
                let is_adult = is_adult_category(&group.label);
                rows.push(CategoryRowInternal {
                    ordinal: idx as i64,
                    item: AggregatedCategory {
                        source_id: source_id.clone(),
                        source_name: source_name.clone(),
                        category_id: group.id.clone(),
                        name: group.label.clone(),
                        custom_name: rule.and_then(|r| r.custom_name.clone()),
                        channel_count: counts.get(&group.id).copied().unwrap_or(0),
                        is_adult,
                        hidden: rule.is_some_and(|r| r.hidden),
                        sort_order: rule.and_then(|r| r.sort_order),
                    },
                });
            }
        } else {
            let mut stmt = db
                .prepare(
                    "SELECT group_name, COUNT(*)
                     FROM live_source_channel_v1
                     WHERE source=?1 AND COALESCE(group_name,'')<>''
                     GROUP BY group_name
                     ORDER BY group_name",
                )
                .map_err(db_error)?;
            let indexed = stmt
                .query_map([&source_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?))
                })
                .map_err(db_error)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_error)?;
            for (idx, (group_name, channel_count)) in indexed.into_iter().enumerate() {
                let key = (source_id.clone(), group_name.clone());
                if !seen.insert(key.clone()) {
                    continue;
                }
                let rule = rules.get(&key);
                let is_adult = is_adult_category(&group_name);
                rows.push(CategoryRowInternal {
                    ordinal: idx as i64,
                    item: AggregatedCategory {
                        source_id: source_id.clone(),
                        source_name: source_name.clone(),
                        category_id: group_name.clone(),
                        name: group_name,
                        custom_name: rule.and_then(|r| r.custom_name.clone()),
                        channel_count,
                        is_adult,
                        hidden: rule.is_some_and(|r| r.hidden),
                        sort_order: rule.and_then(|r| r.sort_order),
                    },
                });
            }
        }
    }

    rows.sort_by(|a, b| {
        let sa = a.item.sort_order.unwrap_or(i32::MAX);
        let sb = b.item.sort_order.unwrap_or(i32::MAX);
        sa.cmp(&sb)
            .then_with(|| a.item.source_id.cmp(&b.item.source_id))
            .then_with(|| a.ordinal.cmp(&b.ordinal))
            .then_with(|| a.item.name.cmp(&b.item.name))
    });

    Ok((has_any_source, rows.into_iter().map(|r| r.item).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adult_category_detector_catches_markers_without_false_positives() {
        assert!(is_adult_category("US| XXX Adult 18+"));
        assert!(is_adult_category("For Adults Only"));
        assert!(is_adult_category("Solo Adultos +18"));
        assert!(is_adult_category("Playboy & Hustler"));
        assert!(!is_adult_category("UK Essex Local News"));
        assert!(!is_adult_category("US Sports FHD"));
        assert!(!is_adult_category("Kids & Family"));
    }
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        init(&db).unwrap();
        db
    }

    #[test]
    fn settings_default_roundtrip_and_mode_validation() {
        let db = db();
        assert_eq!(get_settings(&db, 1).unwrap(), LiveViewSettings::default());
        let updated = update_settings(
            &db,
            1,
            UpdateSettings {
                mode: Some("lineup".into()),
                active_lineup_id: Some(Some("US_Combined".into())),
                combine_sources: Some(false),
                auto_epg_heal: Some(false),
            },
        )
        .unwrap();
        assert_eq!(updated.mode, "lineup");
        assert_eq!(updated.active_lineup_id.as_deref(), Some("US_Combined"));
        assert!(!updated.combine_sources);
        assert!(!updated.auto_epg_heal);
        assert_eq!(get_settings(&db, 1).unwrap(), updated);
        assert!(update_settings(
            &db,
            1,
            UpdateSettings {
                mode: Some("channel".into()),
                ..Default::default()
            }
        )
        .is_err());
        assert_eq!(get_settings(&db, 1).unwrap(), updated);
    }

    #[test]
    fn rules_upsert_roundtrip_and_revision_changes() {
        let mut db = db();
        let before = rules_revision_token(&db, 1).unwrap();
        upsert_rules(
            &mut db,
            1,
            &[CategoryRuleInput {
                source_id: "iptv:10".into(),
                category_id: "news".into(),
                hidden: true,
                custom_name: Some("News".into()),
                sort_order: Some(3),
            }],
        )
        .unwrap();
        let rules = load_rules(&db, 1).unwrap();
        let rule = rules.get(&("iptv:10".into(), "news".into())).unwrap();
        assert!(rule.hidden);
        assert_eq!(rule.custom_name.as_deref(), Some("News"));
        assert_eq!(rule.sort_order, Some(3));
        assert_ne!(before, rules_revision_token(&db, 1).unwrap());
        assert!(upsert_rules(
            &mut db,
            1,
            &[CategoryRuleInput {
                source_id: "".into(),
                category_id: "x".into(),
                hidden: false,
                custom_name: None,
                sort_order: None,
            }]
        )
        .is_err());
    }
}
