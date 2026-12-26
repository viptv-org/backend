use super::*;
use viptv_engine::{
    identity::MediaIdentity,
    origin::{
        metadata_assertions_match, shared_identity, verified_storage_identity, MetadataOrigin,
    },
    presentation::Card,
};
pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS kids_origin_media(account_id INTEGER NOT NULL REFERENCES auth_accounts(id)ON DELETE CASCADE,origin TEXT NOT NULL,kind TEXT NOT NULL,lookup_id TEXT NOT NULL,policy_key TEXT NOT NULL,parent_key TEXT NOT NULL,card TEXT NOT NULL,age INTEGER,conflict INTEGER NOT NULL,current INTEGER NOT NULL DEFAULT 1,updated_at INTEGER NOT NULL,PRIMARY KEY(account_id,origin,kind,lookup_id,policy_key));CREATE INDEX IF NOT EXISTS kids_origin_policy ON kids_origin_media(account_id,policy_key);CREATE INDEX IF NOT EXISTS kids_origin_lookup ON kids_origin_media(account_id,kind,lookup_id);CREATE TABLE IF NOT EXISTS kids_origin_approvals(profile_id INTEGER NOT NULL REFERENCES profiles(id)ON DELETE CASCADE,policy_key TEXT NOT NULL,card TEXT NOT NULL,PRIMARY KEY(profile_id,policy_key));")?;
    let has: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('kids_origin_media')WHERE name='current')",
        [],
        |r| r.get(0),
    )?;
    if !has {
        db.execute_batch(
            "ALTER TABLE kids_origin_media ADD COLUMN current INTEGER NOT NULL DEFAULT 1",
        )?;
    }
    db.execute_batch("CREATE TABLE IF NOT EXISTS kids_origin_ambiguous(account_id INTEGER NOT NULL REFERENCES auth_accounts(id)ON DELETE CASCADE,origin TEXT NOT NULL,kind TEXT NOT NULL,lookup_id TEXT NOT NULL,PRIMARY KEY(account_id,origin,kind,lookup_id));")?;
    init_titles(db)?;
    let has: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('kids_origin_media')WHERE name='mismatched')",
        [],
        |r| r.get(0),
    )?;
    if !has {
        db.execute_batch(
            "ALTER TABLE kids_origin_media ADD COLUMN mismatched INTEGER NOT NULL DEFAULT 0",
        )?;
    }
    Ok(())
}
fn init_titles(db: &Connection) -> rusqlite::Result<()> {
    let has: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('kids_origin_media')WHERE name='title_key')",
        [],
        |r| r.get(0),
    )?;
    if !has {
        db.execute_batch("ALTER TABLE kids_origin_media ADD COLUMN title_key TEXT NOT NULL DEFAULT ''")?;
    }
    db.execute_batch("CREATE INDEX IF NOT EXISTS kids_origin_title ON kids_origin_media(account_id,title_key);")?;
    let unnamed = db
        .prepare("SELECT rowid,card FROM kids_origin_media WHERE title_key='' AND lookup_id GLOB 'simkl:*'")?
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (row, card) in unnamed {
        let Some(title) = serde_json::from_str::<Card>(&card).ok().and_then(|card| title_key(&card).ok()) else {
            continue;
        };
        db.execute("UPDATE kids_origin_media SET title_key=?2 WHERE rowid=?1", params![row, title])?;
    }
    db.execute("UPDATE kids_origin_media SET title_key=policy_key WHERE title_key=''", [])?;
    Ok(())
}
pub(crate) fn addon_claims_simkl_id(provider: &str, id: &str) -> bool {
    provider == "stremio" && id.starts_with("simkl:")
}
fn claims_simkl_id(card: &Card) -> bool {
    card.metadata_origin.as_ref().is_some_and(|origin| {
        let claims = |identity: &MediaIdentity| addon_claims_simkl_id(&origin.provider_id, &identity.id);
        claims(&card.identity) || card.parent_identity.as_ref().is_some_and(claims)
    })
}
fn key(card: &Card) -> Result<String, ApiError> {
    let claimed = claims_simkl_id(card);
    let identity = if claimed { card.identity.clone() } else { verified_storage_identity(card) };
    let origin = card
        .metadata_origin
        .as_ref()
        .ok_or("Metadata origin is required")?;
    let scope = if !claimed
        && shared_identity(&identity)
        && (!identity.id.starts_with("simkl:") || origin.provider_id == "simkl")
    {
        "shared".to_owned()
    } else {
        place(origin, claimed)?
    };
    Ok(json!([scope, identity.kind, identity.id]).to_string())
}
pub(super) fn named_identity(card: &Card) -> MediaIdentity {
    let own = verified_storage_identity(card);
    if !own.id.starts_with("simkl:") {
        return own;
    }
    let mut private = card.clone();
    private.identity.id = "title".into();
    if let Some(parent) = &mut private.parent_identity {
        parent.id = "title".into();
    }
    Some(verified_storage_identity(&private)).filter(shared_identity).unwrap_or(own)
}
pub(super) fn names_title(identity: &MediaIdentity) -> bool {
    shared_identity(identity) && !identity.id.starts_with("simkl:")
}
fn title_key(card: &Card) -> Result<String, ApiError> {
    let named = named_identity(card);
    if names_title(&named) && !claims_simkl_id(card) {
        Ok(json!(["shared", named.kind, named.id]).to_string())
    } else {
        key(card)
    }
}
fn origin_key(origin: &MetadataOrigin) -> Result<String, ApiError> {
    origin
        .key()
        .map_err(|_| ApiError::from("Invalid metadata origin"))
}
fn place(origin: &MetadataOrigin, claimed: bool) -> Result<String, ApiError> {
    let origin = origin_key(origin)?;
    Ok(if claimed { json!([origin, "simkl"]).to_string() } else { origin })
}
type Verdict = (Option<i64>, bool);
struct Version {
    policy: String,
    age: Option<i64>,
    conflict: bool,
    card: String,
}
fn stored_versions(
    db: &Connection,
    account: Option<i64>,
    origin: &str,
    kind: &str,
    lookup: &str,
) -> Result<Vec<Version>, ApiError> {
    db.prepare_cached("SELECT policy_key,age,conflict,card FROM kids_origin_media WHERE account_id=?1 AND origin=?2 AND kind=?3 AND lookup_id=?4")
        .and_then(|mut q| {
            q.query_map(params![account, origin, kind, lookup], |r| {
                Ok(Version { policy: r.get(0)?, age: r.get(1)?, conflict: r.get(2)?, card: r.get(3)? })
            })?
            .collect()
        })
        .map_err(db_error)
}
fn stricter(one: Verdict, other: Verdict) -> Verdict {
    (one.0.max(other.0), one.1 || other.1)
}
fn strictest(versions: &[Version]) -> Option<Verdict> {
    versions.iter().map(|version| (version.age, version.conflict)).reduce(stricter)
}
fn same_title<'a>(
    versions: &'a [Version],
    shown: &'a Card,
) -> impl Iterator<Item = (&'a Version, Card)> + 'a {
    versions.iter().filter_map(move |version| {
        let card: Card = serde_json::from_str(&version.card).ok()?;
        (!another_title(&card, shown)).then_some((version, card))
    })
}
fn shown_card(versions: &[Version], policy: &str) -> Option<Card> {
    let shown = versions.iter().find(|version| version.policy == policy)?;
    serde_json::from_str(&shown.card).ok()
}
fn rated(versions: &[Version], policy: &str) -> bool {
    versions.iter().any(|version| version.policy == policy && version.age.is_some())
        || versions.iter().any(|version| version.age.is_some())
            && shown_card(versions, policy)
                .is_some_and(|shown| same_title(versions, &shown).any(|(version, _)| version.age.is_some()))
}
fn is_adult(verdict: Option<Verdict>) -> bool {
    verdict.is_some_and(|(age, _)| age >= Some(metadata::RESTRICTED_AGE))
}
fn shared_identities(card: &Card, versions: &[Version]) -> Vec<(String, String)> {
    let mut identities: Vec<(String, String)> = Vec::new();
    for candidate in std::iter::once(card.clone())
        .chain(same_title(versions, card).map(|(_, stored)| stored))
    {
        let identity = verified_storage_identity(&candidate);
        if shared_identity(&identity)
            && !identities
                .iter()
                .any(|(kind, id)| *kind == identity.kind && *id == identity.id)
        {
            identities.push((identity.kind, identity.id));
        }
    }
    identities
}
fn media_row(
    db: &Connection,
    account: Option<i64>,
    kind: &str,
    id: &str,
) -> Result<Option<(String, Option<i64>, bool)>, ApiError> {
    db.prepare_cached(
        "SELECT parent_id,age,conflict FROM kids_media WHERE account_id=?1 AND kind=?2 AND id=?3",
    )
    .and_then(|mut q| {
        q.query_row(params![account, kind, id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()
    })
    .map_err(db_error)
}
fn legacy_verdicts(
    db: &Connection,
    p: &auth::Principal,
    shared: &[(String, String)],
) -> Result<(Option<Verdict>, Option<Verdict>), ApiError> {
    let account = p.account_id();
    let mut title: Option<Verdict> = None;
    let mut root: Option<Verdict> = None;
    for (kind, id) in shared {
        let Some((parent, age, conflict)) = media_row(db, account, kind, id)? else {
            continue;
        };
        let row = age.map(|age| (Some(age), conflict));
        if let Some(verdict) = row {
            title = Some(title.map_or(verdict, |held| stricter(held, verdict)));
        }
        let root_row = if parent == *id {
            row
        } else {
            media_row(db, account, kind, &parent)?
                .and_then(|(_, age, conflict)| age.map(|age| (Some(age), conflict)))
        };
        if let Some(verdict) = root_row {
            root = Some(root.map_or(verdict, |held| stricter(held, verdict)));
        }
    }
    Ok((title, root))
}
fn shared_approved(
    db: &Connection,
    account: Option<i64>,
    profile: i64,
    shared: &[(String, String)],
) -> Result<bool, ApiError> {
    for (kind, id) in shared {
        let approved: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM kids_approvals a WHERE a.profile_id=?1 AND a.kind=?2 AND (a.id=?3 OR a.id=(SELECT m.parent_id FROM kids_media m WHERE m.account_id=?4 AND m.kind=?2 AND m.id=?3)))",
                params![profile, kind, id, account],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        if approved {
            return Ok(true);
        }
    }
    Ok(false)
}
fn allowed_rating(
    db: &Connection,
    profile: i64,
    kind: &str,
    title: Verdict,
    root: Verdict,
    parent_key: &str,
    rated: bool,
) -> Result<bool, ApiError> {
    let ceiling = super::limits::ceiling("m.kind");
    let unrated = super::limits::unrated_sql();
    let age = super::limits::age_sql(&ceiling);
    db.query_row(&format!("SELECT EXISTS(SELECT 1 FROM kids_profiles k,(SELECT ?2 AS kind,?3 AS age,?4 AS conflict) m,(SELECT ?5 AS age,?6 AS conflict) root WHERE k.profile_id=?1 AND (EXISTS(SELECT 1 FROM kids_origin_approvals a WHERE a.profile_id=?1 AND a.policy_key=?7) OR ({unrated} AND {age} AND (k.allow_unrated=1 OR ?8))))"),params![profile,kind,title.0,title.1,root.0,root.1,parent_key,rated],|r|r.get(0)).map_err(db_error)
}
fn observe(
    db: &Connection,
    account: i64,
    origin: &str,
    card: &Card,
    parent_key: Option<&str>,
    meta: &Value,
) -> Result<bool, ApiError> {
    let policy = key(card)?;
    let inherited = parent_key.is_some();
    let parent_key = parent_key.unwrap_or(&policy);
    let stored = serde_json::to_string(card).map_err(|_| ApiError::from("Invalid metadata"))?;
    let versions = stored_versions(db, Some(account), origin, &card.identity.kind, &card.identity.id)?;
    let held = strictest(&versions);
    db.prepare_cached("UPDATE kids_origin_media SET current=0 WHERE account_id=?1 AND origin=?2 AND kind=?3 AND lookup_id=?4 AND policy_key<>?5").and_then(|mut q|q.execute(params![account,origin,card.identity.kind,card.identity.id,policy])).map_err(db_error)?;
    let title = title_key(card)?;
    let (prior_parent, prior_title): (Option<String>, Option<String>)=db.prepare_cached("SELECT parent_key,title_key FROM kids_origin_media WHERE account_id=?1 AND origin=?2 AND kind=?3 AND lookup_id=?4 AND policy_key=?5").and_then(|mut q|q.query_row(params![account,origin,card.identity.kind,card.identity.id,policy],|r|Ok((r.get(0)?,r.get(1)?))).optional()).map_err(db_error)?.unzip();
    let title = prior_title.clone().filter(|_| title == policy).unwrap_or(title);
    let mut hidden = false;
    if prior_parent.is_some_and(|prior| prior != parent_key) {
        hidden = db.prepare_cached("INSERT OR IGNORE INTO kids_origin_ambiguous(account_id,origin,kind,lookup_id)VALUES(?1,?2,?3,?4)").and_then(|mut q|q.execute(params![account,origin,card.identity.kind,card.identity.id])).map_err(db_error)? > 0;
    }
    let (mut age, mut conflict) = metadata::assessment(meta);
    if inherited {
        let(parent_age,parent_conflict):(Option<i64>,bool)=db.prepare_cached("SELECT MAX(age),COALESCE(MAX(conflict),0) FROM kids_origin_media WHERE account_id=?1 AND policy_key=?2").and_then(|mut q|q.query_row(params![account,parent_key],|r|Ok((r.get(0)?,r.get(1)?)))).map_err(db_error)?;
        age = age.into_iter().chain(parent_age).max();
        conflict |= parent_conflict;
    }
    let old:Option<(Option<i64>,bool)>=db.prepare_cached("SELECT age,conflict FROM kids_origin_media WHERE account_id=?1 AND origin=?2 AND kind=?3 AND lookup_id=?4 AND policy_key=?5").and_then(|mut q|q.query_row(params![account,origin,card.identity.kind,card.identity.id,policy],|r|Ok((r.get(0)?,r.get(1)?))).optional()).map_err(db_error)?;
    if let Some(age) = age {
        let disagrees:bool=db.prepare_cached("SELECT EXISTS(SELECT 1 FROM kids_origin_media WHERE account_id=?1 AND policy_key=?2 AND age IS NOT NULL AND age<>?3)").and_then(|mut q|q.query_row(params![account,policy,age],|r|r.get(0))).map_err(db_error)?;
        conflict |= disagrees;
        if disagrees {
            hidden |= db.prepare_cached(
                "UPDATE kids_origin_media SET conflict=1 WHERE account_id=?1 AND policy_key=?2 AND conflict=0",
            )
            .and_then(|mut q| q.execute(params![account, policy]))
            .map_err(db_error)? > 0;
        }
    }
    let conflict = conflict
        || old.as_ref().is_some_and(|(previous, bad)| {
            *bad || previous.is_some() && age.is_some() && *previous != age
        });
    let loses_rating = old.is_none()
        && age.is_none()
        && held.is_some_and(|(age, _)| age.is_some())
        && !same_title(&versions, card).any(|(version, _)| version.age.is_some());
    let newly_blocked =
        prior_title.as_ref() != Some(&title) && !inherited && super::blocked::names_blocked_title(db, account, card)?;
    let age = age.into_iter().chain(old.and_then(|(age, _)| age)).max();
    let changed = old.as_ref().is_some_and(|(prior_age, prior_conflict)| {
        *prior_age != age || !*prior_conflict && conflict
    }) || held.is_some_and(|held| held != stricter(held, (age, conflict)));
    db.prepare_cached("INSERT INTO kids_origin_media(account_id,origin,kind,lookup_id,policy_key,parent_key,card,age,conflict,updated_at,title_key)VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11) ON CONFLICT(account_id,origin,kind,lookup_id,policy_key)DO UPDATE SET current=1,mismatched=0,title_key=excluded.title_key,parent_key=excluded.parent_key,card=excluded.card,age=excluded.age,conflict=excluded.conflict,updated_at=excluded.updated_at").and_then(|mut q|q.execute(params![account,origin,card.identity.kind,card.identity.id,policy,parent_key,stored,age,conflict,util::now(),title])).map_err(db_error)?;
    Ok(changed || hidden || loses_rating || newly_blocked)
}
fn approved(
    db: &Connection,
    p: &auth::Principal,
    profile: i64,
    versions: &[Version],
    policy: &str,
) -> Result<bool, ApiError> {
    let Some(shown) = shown_card(versions, policy) else {
        return Ok(false);
    };
    let mut approved = false;
    for (version, card) in same_title(versions, &shown) {
        let named = title_key(&card)?;
        let own: bool = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM kids_origin_approvals WHERE profile_id=?1 AND (policy_key=?2 OR policy_key=?3 AND NOT EXISTS(SELECT 1 FROM kids_origin_media WHERE account_id=?4 AND policy_key=?3 AND age>=18)))").and_then(|mut q|q.query_row(params![profile,version.policy,named,p.account_id()],|r|r.get(0))).map_err(db_error)?;
        approved |= own;
        for title in [verified_storage_identity(&card), named_identity(&card)] {
            let shared: bool = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM kids_approvals WHERE profile_id=?1 AND kind=?2 AND id=?3)").and_then(|mut q|q.query_row(params![profile,title.kind,title.id],|r|r.get(0))).map_err(db_error)?;
            approved |= shared && shared_identity(&title) && policy::allow_item(db, p, &title.kind, &title.id)?;
        }
    }
    Ok(approved)
}
fn another_title(one: &Card, other: &Card) -> bool {
    let imdb = |card: &Card| -> HashSet<String> {
        card.parent_identity
            .as_ref()
            .unwrap_or(&card.identity)
            .ids
            .iter()
            .filter(|id| id.namespace == "imdb")
            .map(|id| id.value.clone())
            .collect()
    };
    let (one, other) = (imdb(one), imdb(other));
    !one.is_empty() && !other.is_empty() && one.is_disjoint(&other)
}
pub(super) fn rated_for_adults(db: &Connection, account: Option<i64>, policy: &str) -> Result<bool, ApiError> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM kids_origin_media m WHERE m.account_id=?1 AND m.policy_key IN(SELECT ?2 UNION ALL SELECT parent_key FROM kids_origin_media WHERE account_id=?1 AND policy_key=?2) AND m.age>=18)",params![account,policy],|r|r.get(0)).map_err(db_error)
}
fn imdb_title_rated_for_adults(
    db: &Connection,
    p: &auth::Principal,
    card: &Card,
    versions: &[Version],
) -> Result<bool, ApiError> {
    let mut named = HashSet::new();
    for card in std::iter::once(card.clone()).chain(same_title(versions, card).map(|(_, stored)| stored)) {
        let mut title = card.clone();
        if let Some(parent) = title.parent_identity.take() {
            title.identity = parent;
        }
        named.extend([&card, &title].map(named_identity).into_iter().filter(names_title).map(|named| (named.kind, named.id)));
    }
    for (kind, id) in named {
        let policy = json!(["shared", kind, id]).to_string();
        let (title, root) = legacy_verdicts(db, p, &[(kind, id)])?;
        if is_adult(title) || is_adult(root) || rated_for_adults(db, p.account_id(), &policy)? {
            return Ok(true);
        }
    }
    Ok(false)
}
struct Ratings {
    versions: Vec<Version>,
    parents: Vec<Version>,
    shared: Vec<(String, String)>,
    title: Option<Verdict>,
    series: Option<Verdict>,
    legacy_title: Option<Verdict>,
    legacy_root: Option<Verdict>,
    adult: bool,
}
fn ratings(
    db: &Connection,
    p: &auth::Principal,
    card: &Card,
    (origin, policy): (&str, &str),
    parent: Option<&str>,
) -> Result<Ratings, ApiError> {
    let (account, kind) = (p.account_id(), &card.identity.kind);
    let versions = stored_versions(db, account, origin, kind, &card.identity.id)?;
    let parents = match parent {
        Some(parent) => stored_versions(db, account, origin, kind, parent)?,
        None => Vec::new(),
    };
    let series = strictest(&parents);
    let shared = shared_identities(card, &versions);
    let (legacy_title, legacy_root) = legacy_verdicts(db, p, &shared)?;
    let title = match (strictest(&versions), legacy_title) {
        (Some(one), Some(other)) => Some(stricter(one, other)),
        (one, other) => one.or(other),
    };
    let adult = [title, series, legacy_root].into_iter().any(is_adult)
        || rated_for_adults(db, account, policy)?
        || claims_simkl_id(card) && imdb_title_rated_for_adults(db, p, card, &versions)?;
    Ok(Ratings { versions, parents, shared, title, series, legacy_title, legacy_root, adult })
}
fn permitted(
    db: &Connection,
    p: &auth::Principal,
    restricted: bool,
    card: &Card,
) -> Result<bool, ApiError> {
    if !restricted {
        return Ok(true);
    }
    let auth::Principal::Account {
        profile_id: Some(profile),
        ..
    } = p
    else {
        return Ok(false);
    };
    let origin = card.metadata_origin.as_ref().ok_or_else(forbidden)?;
    if origin.provider_id == "iptv" {
        return Ok(false);
    }
    let policy = key(card)?;
    let account = p.account_id();
    let claimed = claims_simkl_id(card);
    let origin = place(origin, claimed)?;
    let (kind, lookup) = (&card.identity.kind, &card.identity.id);
    let ambiguous:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM kids_origin_ambiguous WHERE account_id=?1 AND origin=?2 AND kind=?3 AND lookup_id=?4)",params![account,origin,kind,lookup],|r|r.get(0)).map_err(db_error)?;
    if ambiguous {
        return Ok(false);
    }
    let version:Option<(bool,bool,String,Option<String>)>=db.query_row("SELECT current,mismatched,parent_key,json_extract(card,'$.parent_identity.id') FROM kids_origin_media WHERE account_id=?1 AND origin=?2 AND kind=?3 AND lookup_id=?4 AND policy_key=?5",params![account,origin,kind,lookup,policy],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(db_error)?;
    let parent = version
        .as_ref()
        .and_then(|(_, _, _, parent)| parent.as_deref())
        .or_else(|| {
            version
                .is_none()
                .then(|| card.parent_identity.as_ref().map(|parent| parent.id.as_str()))
                .flatten()
        });
    if super::blocked::card_blocked(db, account, *profile, card, parent)? {
        return Ok(false);
    }
    let Ratings { versions, parents, shared, title, series, legacy_title, legacy_root, adult } =
        ratings(db, p, card, (&origin, &policy), parent)?;
    if adult {
        return Ok(false);
    }
    for (legacy_kind, legacy_id) in &shared {
        let ambiguous: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM kids_ambiguous WHERE account_id=?1 AND kind=?2 AND id=?3)",
                params![account, legacy_kind, legacy_id],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        if ambiguous {
            return Ok(false);
        }
    }
    if version.as_ref().is_some_and(|(_, mismatched, _, _)| *mismatched) {
        return Ok(false);
    }
    if claimed {
        let Some((_, _, parent_key, _)) = &version else {
            return Ok(false);
        };
        return db
            .query_row("SELECT EXISTS(SELECT 1 FROM kids_origin_approvals a JOIN kids_origin_media m ON m.policy_key=a.policy_key AND m.parent_key=m.policy_key WHERE a.profile_id=?1 AND a.policy_key=?2 AND m.account_id=?3 AND m.mismatched=0)", params![profile, parent_key, account], |r| r.get(0))
            .map_err(db_error);
    }
    let (Some((_, _, parent_key, _)), Some(title)) = (&version, title) else {
        let Some(title) = title else {
            return shared_approved(db, account, *profile, &shared);
        };
        let root = match series {
            Some(series) => legacy_root.map_or(series, |legacy| stricter(legacy, series)),
            None => legacy_root.map_or(title, |legacy| stricter(title, legacy)),
        };
        if is_adult(Some(root)) {
            return Ok(false);
        }
        let allowed = allowed_rating(db, *profile, kind, title, root, &policy, title.0.is_some())?;
        return Ok(shared_approved(db, account, *profile, &shared)? || allowed);
    };
    let roots = db
        .prepare_cached("SELECT age,conflict,mismatched FROM kids_origin_media WHERE account_id=?1 AND policy_key=?2 AND parent_key=policy_key")
        .and_then(|mut q| {
            q.query_map(params![account, parent_key], |r| {
                Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, bool>(1)?, r.get::<_, bool>(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()
        })
        .map_err(db_error)?;
    if !roots.iter().any(|(_, _, mismatched)| !*mismatched) {
        return Ok(false);
    }
    let Some(root) = roots.into_iter().map(|(age, conflict, _)| (age, conflict)).reduce(stricter) else {
        return Ok(false);
    };
    let root = legacy_root.map_or(root, |legacy| stricter(root, legacy));
    let rated = rated(&versions, &policy)
        && (*parent_key == policy || root.0.is_some() || rated(&parents, parent_key));
    let rated = rated || legacy_title.is_some();
    let root = match series {
        Some(series) => stricter(root, series),
        None if *parent_key == policy => title,
        None => root,
    };
    if is_adult(Some(root)) {
        return Ok(false);
    }
    let allowed = allowed_rating(db, *profile, kind, title, root, parent_key, rated)?;
    let titles = if parent.is_some() { &parents } else { &versions };
    Ok(approved(db, p, *profile, titles, parent_key)?
        || shared_approved(db, account, *profile, &shared)?
        || allowed)
}
pub(crate) fn require_card_db(
    db: &Connection,
    p: &auth::Principal,
    card: &Card,
) -> Result<(), ApiError> {
    require_card(db, p, restricted(db, p)?, card)
}
pub(crate) fn require_card(
    db: &Connection,
    p: &auth::Principal,
    restricted: bool,
    card: &Card,
) -> Result<(), ApiError> {
    if permitted(db, p, restricted, card)? {
        Ok(())
    } else {
        Err(forbidden())
    }
}
fn current_cards(
    db: &Connection,
    account: Option<i64>,
    origin: &str,
    kind: &str,
    id: &str,
) -> Result<Vec<Card>, ApiError> {
    let rows = db
        .prepare_cached("SELECT card FROM kids_origin_media WHERE current=1 AND account_id=?1 AND origin=?2 AND kind=?3 AND lookup_id=?4 ORDER BY policy_key LIMIT 32")
        .and_then(|mut q| {
            q.query_map(params![account, origin, kind, id], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()
        })
        .map_err(db_error)?;
    Ok(rows.iter().filter_map(|raw| serde_json::from_str(raw).ok()).collect())
}
pub(crate) fn listed_blocked(db: &Connection, account: i64, profile: i64, listed: &Value) -> Result<bool, ApiError> {
    let kind = listed["identity"]["kind"].as_str().unwrap_or("");
    let id = listed["identity"]["id"].as_str().unwrap_or("");
    if addon_claims_simkl_id(listed["metadata_origin"]["provider_id"].as_str().unwrap_or(""), id) {
        let origin: MetadataOrigin = serde_json::from_value(listed["metadata_origin"].clone())
            .map_err(|_| ApiError::from("Invalid metadata origin"))?;
        let stored = current_cards(db, Some(account), &place(&origin, true)?, kind, id)?;
        if !stored.is_empty() {
            for card in &stored {
                if super::blocked::card_blocked(db, Some(account), profile, card, None)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
    }
    super::blocked::title_blocked(db, account, profile, kind, id)
}
pub(super) fn entries_blocked(db: &Connection, account: i64, profile: i64, kind: &str, id: &str) -> Result<bool, ApiError> {
    if !id.starts_with("simkl:") {
        return Ok(false);
    }
    let rows = db
        .prepare_cached("SELECT card FROM kids_origin_media WHERE current=1 AND account_id=?1 AND kind=?2 AND lookup_id=?3")
        .and_then(|mut q| q.query_map(params![account, kind, id], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>())
        .map_err(db_error)?;
    for card in rows.iter().filter_map(|raw| serde_json::from_str::<Card>(raw).ok()).filter(claims_simkl_id) {
        if super::blocked::card_blocked(db, Some(account), profile, &card, None)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) fn lookup_db(
    db: &Connection,
    p: &auth::Principal,
    origin: &MetadataOrigin,
    kind: &str,
    id: &str,
    expected: Option<&Card>,
) -> Result<Card, ApiError> {
    let claimed = addon_claims_simkl_id(&origin.provider_id, id) || expected.is_some_and(claims_simkl_id);
    let mut matching = current_cards(db, p.account_id(), &place(origin, claimed)?, kind, id)?
        .into_iter()
        .filter(|card| expected.is_none_or(|expected| metadata_assertions_match(expected, card)));
    let card = matching.next().ok_or_else(forbidden)?;
    if matching.next().is_some() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Title identity is ambiguous. Select the saved title again.".into(),
        ));
    }
    require_card_db(db, p, &card)?;
    Ok(card)
}
pub(crate) fn require(
    app: &App,
    origin: &MetadataOrigin,
    kind: &str,
    id: &str,
    expected: Option<&Card>,
) -> Result<Option<Card>, ApiError> {
    let db = app
        .db
        .lock()
        .map_err(|_| ApiError::from("Database unavailable"))?;
    app.request_lease().validate(&db)?;
    crate::engine_v3::origins::validate_db(
        &db,
        app.identity().account_id().ok_or_else(auth::forbidden)?,
        origin,
    )?;
    if !restricted(&db, &app.identity())? {
        return Ok(None);
    }
    if titles::canonical(&origin.provider_id, kind, id)
        && policy::allow_item(&db, &app.identity(), kind, id)?
    {
        return Ok(None);
    }
    lookup_db(&db, &app.identity(), origin, kind, id, expected).map(Some)
}
pub(crate) fn approve_db(
    db: &Connection,
    app: &App,
    profile: i64,
    card: &Card,
    approved: bool,
) -> Result<Value, ApiError> {
    manager(db, &app.identity(), Some(profile))?;
    let policy = key(card)?;
    let origin = card.metadata_origin.as_ref().ok_or("Metadata origin is required")?;
    let origin = place(origin, claims_simkl_id(card))?;
    if approved {
        let parent = card.parent_identity.as_ref().map(|parent| parent.id.as_str());
        if ratings(db, &app.identity(), card, (&origin, &policy), parent)?.adult {
            return Err("Adult titles cannot be approved for kids profiles".into());
        }
        let count:i64=db.query_row("SELECT(SELECT count(*)FROM kids_origin_approvals WHERE profile_id=?1)+(SELECT count(*)FROM kids_approvals WHERE profile_id=?1)",[profile],|r|r.get(0)).map_err(db_error)?;
        let exists:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM kids_origin_approvals WHERE profile_id=?1 AND policy_key=?2)",params![profile,policy],|r|r.get(0)).map_err(db_error)?;
        if count >= 500 && !exists {
            return Err("A profile can have at most 500 approved titles".into());
        }
        db.execute("INSERT INTO kids_origin_approvals(profile_id,policy_key,card)VALUES(?1,?2,?3)ON CONFLICT(profile_id,policy_key)DO UPDATE SET card=excluded.card",params![profile,policy,serde_json::to_string(card).map_err(|_|ApiError::from("Invalid title approval"))?]).map_err(db_error)?;
    } else {
        let stored: Option<String> = db
            .query_row(
                "SELECT card FROM kids_origin_approvals WHERE profile_id=?1 AND policy_key=?2",
                params![profile, policy],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_error)?;
        if let Some(stored) = stored {
            let stored: Card = serde_json::from_str(&stored)
                .map_err(|_| ApiError::from("Approval unavailable"))?;
            if another_title(card, &stored) {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    "Approval identity changed".into(),
                ));
            }
        }
        let versions =
            stored_versions(db, app.identity().account_id(), &origin, &card.identity.kind, &card.identity.id)?;
        let others = same_title(&versions, card).map(|(version, _)| version.policy.as_str());
        for policy in std::iter::once(policy.as_str()).chain(others) {
            db.execute(
                "DELETE FROM kids_origin_approvals WHERE profile_id=?1 AND policy_key=?2",
                params![profile, policy],
            )
            .map_err(db_error)?;
        }
        if claims_simkl_id(card) && !approved_in_account(db, app.identity().account_id(), &policy)? {
            db.execute(
                "DELETE FROM kids_origin_media WHERE account_id=?1 AND parent_key=?2",
                params![app.identity().account_id(), policy],
            )
            .map_err(db_error)?;
        }
    }
    db.execute("INSERT INTO kids_profiles(profile_id,revision)VALUES(?1,1)ON CONFLICT(profile_id)DO UPDATE SET revision=revision+1",[profile]).map_err(db_error)?;
    Ok(json!({"approved":approved}))
}
pub(crate) fn list_db(db: &Connection, profile: i64) -> Result<Vec<Value>, ApiError> {
    let mut query=db.prepare("SELECT card FROM kids_origin_approvals WHERE profile_id=?1 ORDER BY policy_key LIMIT 501").map_err(db_error)?;
    let result=query.query_map([profile],|r|r.get::<_,String>(0)).map_err(db_error)?.map(|raw|{
        let card:Card=serde_json::from_str(&raw.map_err(db_error)?).map_err(|_|ApiError::from("Approval unavailable"))?;
        Ok(json!({"id":card.identity.id,"type":card.identity.kind,"name":card.title,"poster":card.poster,"metadata_provider_id":card.metadata_origin.as_ref().map(|o|o.provider_id.clone()),"metadata_addon_id":card.metadata_origin.as_ref().and_then(|o|o.connection_id.as_deref()).and_then(|id|id.strip_prefix("addon:")).and_then(|id|id.parse::<i64>().ok()),"metadata_origin":card.metadata_origin,"card":card,"approval_supported":true}))
    }).collect();
    result
}

fn approved_in_account(db: &Connection, account: Option<i64>, policy: &str) -> Result<bool, ApiError> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM kids_origin_approvals a JOIN profile_owners o ON o.profile_id=a.profile_id WHERE o.account_id=?1 AND a.policy_key=?2)", params![account, policy], |r| r.get(0))
        .map_err(db_error)
}
pub(crate) fn observe_document(
    db: &Connection,
    account: i64,
    parent: &Card,
    episodes: &[Card],
    meta: &Value,
) -> Result<(), ApiError> {
    if claims_simkl_id(parent) && !approved_in_account(db, Some(account), &key(parent)?)? {
        return Ok(());
    }
    store_document(db, account, parent, episodes, meta)
}
pub(super) fn store_document(
    db: &Connection,
    account: i64,
    parent: &Card,
    episodes: &[Card],
    meta: &Value,
) -> Result<(), ApiError> {
    let claimed = claims_simkl_id(parent);
    let origin = place(
        parent
            .metadata_origin
            .as_ref()
            .ok_or("Metadata origin is required")?,
        claimed,
    )?;
    let parent_key = key(parent)?;
    let mut changed = observe(db, account, &origin, parent, None, meta)?;
    db.execute("UPDATE kids_origin_media SET current=0 WHERE account_id=?1 AND origin=?2 AND parent_key=?3 AND policy_key<>parent_key",params![account,origin,parent_key]).map_err(db_error)?;
    let mut rows = std::collections::HashMap::new();
    for raw in meta["videos"].as_array().into_iter().flatten() {
        if let Some(id) = raw["id"].as_str() {
            rows.entry(id).or_insert(raw);
        }
    }
    for episode in episodes.iter().filter(|episode| claimed || !claims_simkl_id(episode)) {
        let raw = rows
            .get(episode.identity.id.as_str())
            .ok_or("Episode metadata unavailable")?;
        let own = episode
            .metadata_origin
            .as_ref()
            .ok_or("Metadata origin is required")?;
        let own = if Some(own) == parent.metadata_origin.as_ref() {
            origin.clone()
        } else {
            place(own, claims_simkl_id(episode))?
        };
        changed |= observe(db, account, &own, episode, Some(&parent_key), raw)?;
    }
    if changed {
        db.execute("UPDATE kids_profiles SET revision=revision+1 WHERE enabled=1 AND profile_id IN(SELECT profile_id FROM profile_owners WHERE account_id=?1)",[account]).map_err(db_error)?;
    }
    let blocked = super::blocked::sql_blocked_policies("?1");
    db.execute(&format!("DELETE FROM kids_origin_media WHERE account_id=?1 AND rowid NOT IN(SELECT rowid FROM kids_origin_media WHERE account_id=?1 ORDER BY updated_at DESC,rowid DESC LIMIT 10000) AND title_key NOT IN({blocked}) AND NOT EXISTS(SELECT 1 FROM kids_origin_approvals a JOIN profile_owners o ON o.profile_id=a.profile_id WHERE o.account_id=?1 AND a.policy_key IN(kids_origin_media.policy_key,kids_origin_media.parent_key) AND (kids_origin_media.current=1 OR kids_origin_media.policy_key=kids_origin_media.parent_key))"),[account]).map_err(db_error)?;
    Ok(())
}

pub(crate) fn invalidate_mismatch(
    db: &Connection,
    account: i64,
    actual: &Card,
) -> Result<(), ApiError> {
    let Some(origin) = actual.metadata_origin.as_ref() else {
        return Ok(());
    };
    let mut query=db.prepare("SELECT policy_key,card FROM kids_origin_media WHERE account_id=?1 AND origin=?2 AND kind=?3 AND lookup_id=?4").map_err(db_error)?;
    let origin = place(origin, claims_simkl_id(actual))?;
    let rows = query
        .query_map(
            params![
                account,
                origin,
                actual.identity.kind,
                actual.identity.id
            ],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .map_err(db_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_error)?;
    for (key, stored) in rows {
        let stored: Card =
            serde_json::from_str(&stored).map_err(|_| ApiError::from("Metadata unavailable"))?;
        if !metadata_assertions_match(&stored, actual) {
            db.execute("UPDATE kids_origin_media SET current=0,mismatched=1 WHERE account_id=?1 AND origin=?2 AND kind=?3 AND lookup_id=?4 AND policy_key=?5",params![account,origin,actual.identity.kind,actual.identity.id,key]).map_err(db_error)?;
        }
    }
    Ok(())
}

pub(crate) fn require_identity(
    db: &Connection,
    p: &auth::Principal,
    restricted: bool,
    origin: &viptv_engine::origin::MetadataOrigin,
    identity: &viptv_engine::identity::MediaIdentity,
    parent: Option<&viptv_engine::identity::MediaIdentity>,
) -> Result<(), ApiError> {
    if !restricted {
        return Ok(());
    }
    let card:Card=serde_json::from_value(json!({"identity":identity,"parent_identity":parent,"metadata_origin":origin,"provider_id":origin.provider_id,"title":"Stored title","badges":[]})).map_err(|_|ApiError::from("Stored identity unavailable"))?;
    require_card(db, p, restricted, &card)
}
