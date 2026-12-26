//! Build the Node-safe policy on the disposable primary copy only. A domain
//! without a settled, generation-bound ledger may not run its old scheduler.
use super::*;
use core_domain::domains::routines::{Cursor, Cutover};
use rusqlite::{Connection, OpenFlags, params};
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Completed,
    Sending,
    Unknown,
    Cancelled,
    Revoked,
    NotExecuted,
    ClosedUnknown,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Effect {
    /// Digest of the smallest resource whose next write depends on this
    /// effect. Without one only the original operation key is isolated.
    #[serde(default)]
    pub resource_ref: Option<String>,
    /// A digest of the original stable key, never a new operation id.
    pub key: String,
    pub request_hash: String,
    pub outcome: Outcome,
    pub receipt: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutineProof {
    pub authority_epoch: i64,
    pub frozen_at: i64,
    pub skipped: Vec<(String, String, i64)>,
    pub cursors: Vec<(String, i64, Option<i64>, bool)>,
    pub consumed: Vec<(String, i64)>,
    pub manual_ids: Vec<(String, String, i64)>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReturnProof {
    pub domain: Domain,
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub wid: Uuid,
    pub rollback_id: Uuid,
    pub complete: bool,
    pub effects: Vec<Effect>,
    pub routines: Option<RoutineProof>,
}
pub trait ReturnProvider {
    /// Hold the independently observed PostgreSQL fence until the candidate
    /// has accepted or rejected the scheduler ledger.
    fn with_routine_epoch(
        &self,
        s: &State,
        apply: impl FnOnce(i64) -> Result<bool>,
    ) -> Result<bool>;
    /// None means that no trustworthy database snapshot is available.
    fn seals(&mut self, _s: &State) -> Result<Option<postgres::ScopedSeals>> {
        Ok(None)
    }
    /// Implementations may query read-only receipts or a protected local
    /// ledger. They may never start work or acknowledge an unknown send.
    fn prepare_return(&mut self, s: &State, domain: Domain) -> Result<ReturnProof>;
}
fn encode<T: Serialize>(v: &T) -> Result<String> {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .ok_or(Failure::Ledger)
}
fn scope(s: &State, d: Domain, p: &ReturnProof) -> Result<()> {
    let wid = if matches!(
        d,
        Domain::Identity | Domain::SharedFeishu | Domain::PublicAssets
    ) {
        s.edge
    } else {
        s.wid
    };
    if p.domain != d
        || p.cut_id != s.cut_id
        || p.cut_epoch != s.cut_epoch
        || p.wid != wid
        || Some(p.rollback_id) != s.rollback_id
    {
        return Err(Failure::Stale);
    }
    Ok(())
}

fn pin(db: &Connection, s: &State, init: bool) -> Result<()> {
    let rollback = s.rollback_id.ok_or(Failure::Stale)?;
    let values = params![
        s.cut_id.to_string(),
        s.cut_epoch,
        rollback.to_string(),
        s.boot.to_string(),
        s.wid.to_string(),
        s.edge.to_string()
    ];
    if init {
        db.execute("INSERT INTO cut_scope VALUES(1,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET
        cut_id=excluded.cut_id,epoch=excluded.epoch,rollback_id=excluded.rollback_id,boot=excluded.boot
        WHERE cut_scope.wid=excluded.wid AND cut_scope.edge=excluded.edge AND cut_scope.epoch<excluded.epoch",values).map_err(|_|Failure::Ledger)?;
    }
    let matches:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM cut_scope WHERE id=1 AND cut_id=? AND epoch=? AND rollback_id=? AND boot=? AND wid=? AND edge=?)",values,|row|row.get(0)).map_err(|_|Failure::Ledger)?;
    if !matches {
        return Err(Failure::Stale);
    }
    Ok(())
}
fn observe(
    tx: &rusqlite::Transaction<'_>,
    d: Domain,
    e: &Effect,
    existing_only: bool,
) -> Result<bool> {
    use rusqlite::OptionalExtension;
    if !valid_hash(&e.key)
        || e.resource_ref.as_ref().is_some_and(|v| !valid_hash(v))
        || !valid_hash(&e.request_hash)
        || e.receipt.as_ref().is_some_and(|id| {
            id.trim().is_empty() || id.len() > 512 || id.chars().any(char::is_control)
        })
    {
        return Err(Failure::Ledger);
    }
    let domain = encode(&d)?;
    let state = encode(if matches!(e.outcome, Outcome::Sending) {
        &Outcome::Unknown
    } else {
        &e.outcome
    })?;
    let old: Option<(String, String, Option<String>)> = tx
        .query_row(
            "SELECT request_hash,state,receipt FROM cut_effect WHERE domain=? AND op=?",
            params![domain, e.key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|_| Failure::Ledger)?;
    if existing_only && old.is_none() {
        return Err(Failure::Stale);
    }
    if let Some(resource) = &e.resource_ref {
        let n=tx.execute("INSERT INTO cut_resource VALUES(?,?,?) ON CONFLICT(domain,op) DO UPDATE SET resource=excluded.resource
            WHERE cut_resource.resource=excluded.resource",params![domain,e.key,resource]).map_err(|_|Failure::Ledger)?;
        if n != 1 {
            return Err(Failure::Stale);
        }
    }
    if matches!(e.outcome, Outcome::NotExecuted | Outcome::ClosedUnknown) && e.receipt.is_none() {
        return Err(Failure::Ledger);
    }
    tx.execute("INSERT OR IGNORE INTO cut_effect_audit(rollback_id,domain,op,request_hash,state,receipt,observed_ms)
        SELECT rollback_id,?,?,?,?,?,? FROM cut_scope WHERE id=1",
        params![domain,e.key,e.request_hash,state,e.receipt.as_deref().unwrap_or(""),now()]).map_err(|_|Failure::Ledger)?;
    let Some((body, prior, receipt)) = old else {
        tx.execute(
            "INSERT INTO cut_effect VALUES(?,?,?,?,?)",
            params![domain, e.key, e.request_hash, state, e.receipt],
        )
        .map_err(|_| Failure::Ledger)?;
        return Ok(true);
    };
    // Resuming a stale prepare_return must not demote a settled operation.
    // A conflict blocks just this stable key. Never authorize a second send.
    let conflict = body != e.request_hash
        || prior == "conflict"
        || (state != "unknown" && prior != "unknown" && state != prior)
        || (state != "unknown"
            && prior == state
            && receipt.is_some()
            && e.receipt.is_some()
            && receipt != e.receipt)
        || (prior == "unknown"
            && state == "completed"
            && receipt.is_some()
            && receipt != e.receipt);
    if conflict {
        if existing_only {
            return Err(Failure::Stale);
        }
        tx.execute(
            "UPDATE cut_effect SET state='conflict',receipt=NULL WHERE domain=? AND op=?",
            params![domain, e.key],
        )
        .map_err(|_| Failure::Ledger)?;
    } else if state != "unknown" && (prior == "unknown" || receipt.is_none()) {
        // No-receipt completions still block replay. A later matching receipt
        // can fill the missing reference, never manufacture a new operation.
        tx.execute(
            "UPDATE cut_effect SET state=?,receipt=? WHERE domain=? AND op=?",
            params![state, e.receipt, domain, e.key],
        )
        .map_err(|_| Failure::Ledger)?;
    }
    Ok(!conflict && state != "unknown" && (prior == "unknown" || receipt.is_none()))
}

/// Called by the trusted legacy consumer for a local disposition only.
/// Only generation-bound evidence for an existing key is accepted. The
/// caller commits its local disposition and this acknowledgement together.
/// Returns true once only. On false the consumer must not repeat a mutation.
pub fn settle(
    db: &mut Connection,
    s: &State,
    d: Domain,
    p: &ReturnProof,
    record: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<()>,
) -> Result<bool> {
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| Failure::Ledger)?;
    scope(s, d, p)?;
    pin(&tx, s, false)?;
    let [e] = p.effects.as_slice() else {
        return Err(Failure::Ledger);
    };
    if e.receipt.is_none() || matches!(e.outcome, Outcome::Unknown | Outcome::Sending) {
        return Err(Failure::Ledger);
    }
    let changed = observe(&tx, d, e, true)?;
    if changed {
        record(&tx)?;
    }
    tx.commit().map_err(|_| Failure::Ledger)?;
    Ok(changed)
}

fn apply_verified(
    db: &mut Connection,
    s: &State,
    d: Domain,
    p: &ReturnProof,
    provider: &impl ReturnProvider,
) -> Result<bool> {
    if d == Domain::Routines {
        provider.with_routine_epoch(s, |epoch| apply(db, s, d, p, Some(epoch)))
    } else {
        apply(db, s, d, p, None)
    }
}

fn apply(
    db: &mut Connection,
    s: &State,
    d: Domain,
    p: &ReturnProof,
    authority_epoch: Option<i64>,
) -> Result<bool> {
    scope(s, d, p)?;
    let mut safe = p.complete;
    let tx = db.transaction().map_err(|_| Failure::Ledger)?;
    pin(&tx, s, false)?;
    for e in &p.effects {
        observe(&tx, d, e, false)?;
    }
    let unsettled:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM cut_effect WHERE domain=? AND state IN ('conflict','unknown'))",
      [encode(&d)?],|r|r.get(0)).map_err(|_|Failure::Ledger)?;
    tx.commit().map_err(|_| Failure::Ledger)?;
    if d == Domain::Routines {
        let ledger = p.routines.as_ref().map(|r| Cutover {
            wid: s.wid,
            cut_epoch: s.cut_epoch,
            authority_epoch: r.authority_epoch,
            frozen_at: r.frozen_at,
            skipped: r.skipped.clone(),
            unsettled: !p.complete || unsettled,
            cursors: r
                .cursors
                .iter()
                .map(|(id, version, due, enabled)| Cursor {
                    id: id.clone(),
                    version: *version,
                    due: *due,
                    enabled: *enabled,
                })
                .collect(),
            consumed: r.consumed.clone(),
            manual_ids: r.manual_ids.clone(),
        });
        safe &= crate::mapping::routines::prepare_return(
            db,
            (s.wid, s.cut_epoch, authority_epoch.ok_or(Failure::Stale)?),
            ledger.as_ref(),
            now(),
        )
        .map_err(|_| Failure::Ledger)?
        .safe;
    }
    Ok(safe)
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub cut_id: Uuid,
    pub epoch: u64,
    pub rollback_id: Uuid,
    pub boot: Uuid,
    pub paused: BTreeSet<Domain>,
    pub fresh_keys_after: i64,
    pub candidate_hash: String,
    pub runtime_hash: String,
}
pub(super) fn initialize(db: &Connection, s: &State) -> Result<()> {
    db.execute_batch("PRAGMA synchronous=FULL;PRAGMA fullfsync=ON;PRAGMA journal_mode=DELETE;
        CREATE TABLE IF NOT EXISTS cut_denied(event_id TEXT PRIMARY KEY,kind TEXT NOT NULL,object TEXT NOT NULL,version INTEGER NOT NULL) STRICT;
        CREATE TABLE IF NOT EXISTS cut_resource(domain TEXT,op TEXT,resource TEXT NOT NULL,PRIMARY KEY(domain,op)) STRICT;
        CREATE TABLE IF NOT EXISTS cut_resolution(rollback_id TEXT,domain TEXT,op TEXT,settled_ms INTEGER NOT NULL,PRIMARY KEY(rollback_id,domain,op)) STRICT;
        CREATE INDEX IF NOT EXISTS cut_resource_lookup ON cut_resource(domain,resource);
        CREATE TABLE IF NOT EXISTS cut_protection(event_id TEXT PRIMARY KEY,cut_id TEXT NOT NULL,wid TEXT NOT NULL,operation_id TEXT,
            action TEXT NOT NULL,object TEXT NOT NULL,version INTEGER NOT NULL,state TEXT NOT NULL) STRICT;
        CREATE TABLE IF NOT EXISTS cut_effect(domain TEXT,op TEXT,request_hash TEXT NOT NULL,state TEXT NOT NULL,receipt TEXT,PRIMARY KEY(domain,op)) STRICT;
        CREATE TABLE IF NOT EXISTS cut_scope(id INTEGER PRIMARY KEY CHECK(id=1),cut_id TEXT NOT NULL,epoch INTEGER NOT NULL,
        rollback_id TEXT NOT NULL,boot TEXT NOT NULL,wid TEXT NOT NULL,edge TEXT NOT NULL) STRICT;
        CREATE TABLE IF NOT EXISTS cut_effect_audit(rollback_id TEXT,domain TEXT,op TEXT,request_hash TEXT,state TEXT,receipt TEXT,
          observed_ms INTEGER NOT NULL,PRIMARY KEY(rollback_id,domain,op,request_hash,state,receipt)) STRICT;")
        .map_err(|_|Failure::Restore)?;
    pin(db, s, true)
}

pub fn prepare_return(
    dir: &Path,
    protection: &ProtectionDirs,
    s: &mut State,
    provider: &mut impl ReturnProvider,
) -> Result<()> {
    let id = s.rollback_id.ok_or(Failure::Stale)?;
    let dest = dir.join(id.to_string());
    let path = dest.join("core.db");
    files::private(&path, false)?;
    let mut db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|_| Failure::Restore)?;
    initialize(&db, s)?;
    let seals = provider.seals(s)?;
    protections::replay(protection, s, &mut db, seals.as_ref(), true)?;
    for &domain in DOMAINS {
        let applied = provider
            .prepare_return(s, domain)
            .and_then(|p| apply_verified(&mut db, s, domain, &p, provider));
        if !matches!(applied, Ok(true)) {
            if domain == Domain::Routines {
                // A missing legacy module is a local quarantine, not a
                // reason to discard the other proven domains.
                crate::mapping::routines::prepare_return(
                    &mut db,
                    // With no ledger, D11 only disables scheduling. It never
                    // compares epochs or restores any task from this tuple.
                    (s.wid, s.cut_epoch, 0),
                    None,
                    now(),
                )
                .map_err(|_| Failure::Ledger)?;
            }
            s.paused.insert(domain);
        }
    }
    db.close().map_err(|_| Failure::Restore)?;
    let policy = Policy {
        cut_id: s.cut_id,
        epoch: s.epoch(),
        rollback_id: id,
        boot: s.boot,
        paused: s.paused.clone(),
        fresh_keys_after: now(),
        candidate_hash: files::hash(&path)?,
        runtime_hash: files::hash(&dest.join("runtime.db"))?,
    };
    let file = dest.join("return.json");
    files::save(&file, &policy)?;
    s.policy = Some(files::hash(&file)?);
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    ReadOnly,
    New,
    Receipt(String),
    Blocked,
}

fn candidate(dir: &Path, s: &State, write: bool) -> Result<Connection> {
    if !s.switched
        || s.pending
        || s.next != Step::Complete
        || !matches!(s.phase, Phase::NodeActive | Phase::NodeSafe)
    {
        return Err(Failure::Stale);
    }
    let path = dir
        .join(s.rollback_id.ok_or(Failure::Stale)?.to_string())
        .join("core.db");
    files::private(&path, false)?;
    let flag = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, flag | OpenFlags::SQLITE_OPEN_NOFOLLOW)
        .map_err(|_| Failure::Ledger)?;
    db.busy_timeout(std::time::Duration::from_secs(2))
        .map_err(|_| Failure::Ledger)?;
    pin(&db, s, false)?;
    Ok(db)
}
pub fn pending(dir: &Path, s: &State) -> Result<serde_json::Value> {
    let db = candidate(dir, s, false)?;
    let mut stmt = db
        .prepare(
            "SELECT e.domain,e.op,e.state,r.resource FROM cut_effect e
        LEFT JOIN cut_resource r USING(domain,op) WHERE e.state IN ('unknown','conflict')
        UNION ALL SELECT 'protection',event_id,state,NULL FROM cut_protection WHERE state='pending'
        ORDER BY 1,2",
        )
        .map_err(|_| Failure::Ledger)?;
    let items = stmt
        .query_map([], |row| {
            Ok(serde_json::json!({
                "domain":row.get::<_,String>(0)?,"key":row.get::<_,String>(1)?,
                "state":row.get::<_,String>(2)?,"resource":row.get::<_,Option<String>>(3)?
            }))
        })
        .map_err(|_| Failure::Ledger)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| Failure::Ledger)?;
    Ok(serde_json::json!({"paused":s.paused,"pending":items}))
}
/// Enforce that no unsettled rollback effects, pending protection intents,
/// or incomplete-tail domains remain before advancing to a new cut generation.
pub fn check_ready_for_next(dir: &Path, s: &State) -> Result<()> {
    if !s.switched {
        return Ok(());
    }
    if !s.paused.is_empty() || !s.incomplete_protections.is_empty() || !s.preserved {
        return Err(Failure::Ledger);
    }
    let db = candidate(dir, s, false)?;
    let unsettled: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM cut_effect WHERE state IN ('unknown','conflict'))
             OR EXISTS(SELECT 1 FROM cut_protection WHERE state='pending')",
            [],
            |r| r.get(0),
        )
        .map_err(|_| Failure::Ledger)?;
    if unsettled {
        return Err(Failure::Ledger);
    }
    Ok(())
}
/// Only import a verified existing receipt. Never call an external sender.
pub fn reconcile(dir: &Path, s: &State, d: Domain, key: &str, mut p: ReturnProof) -> Result<bool> {
    if !valid_hash(key) {
        return Err(Failure::Usage);
    }
    p.effects.retain(|e| e.key == key);
    let mut db = candidate(dir, s, true)?;
    settle(&mut db, s, d, &p, |tx| {
        tx.execute(
            "INSERT INTO cut_resolution VALUES(?,?,?,?)",
            params![
                s.rollback_id.ok_or(Failure::Stale)?.to_string(),
                encode(&d)?,
                key,
                now()
            ],
        )
        .map_err(|_| Failure::Ledger)?;
        Ok(())
    })
}
pub fn begin_hold_recovery(s: &mut State, mode: HoldRecovery) -> Result<()> {
    if s.rollback_id.is_none()
        || !s.switched
        || s.phase != Phase::Hold
        || !matches!(s.next, Step::RouteLegacy | Step::PrepareReturn)
    {
        return Err(Failure::Stale);
    }
    s.pending = false;
    s.hold_recovery = Some(mode);
    match mode {
        HoldRecovery::OfflineRestricted => s.pg_offline = true,
        HoldRecovery::PgVerified => s.pg_offline = false,
    }
    Ok(())
}

pub fn resume_domain(
    dir: &Path,
    s: &mut State,
    d: Domain,
    p: &ReturnProof,
    provider: &impl ReturnProvider,
    seals: Option<&postgres::ScopedSeals>,
) -> Result<()> {
    if !s.paused.contains(&d) || !p.complete {
        return Err(Failure::Ledger);
    }
    let mut db = candidate(dir, s, true)?;
    if s.incomplete_protections.contains(&d) {
        if !s.preserved {
            return Err(Failure::Ledger);
        }
        let seals = seals.ok_or(Failure::Postgres)?;
        let workspace = if d == Domain::Identity {
            None
        } else {
            Some(s.wid)
        };
        let scope_wid = workspace.unwrap_or(s.edge);
        let pending_count: i64 = db
            .query_row(
                "SELECT count(*) FROM cut_protection WHERE wid=? AND state='pending'",
                [scope_wid.to_string()],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Ledger)?;
        if pending_count != 0 {
            return Err(Failure::Ledger);
        }
        let mut stmt = db
            .prepare("SELECT event_id FROM cut_protection WHERE wid=? AND state='committed'")
            .map_err(|_| Failure::Ledger)?;
        let committed: BTreeSet<String> = stmt
            .query_map([scope_wid.to_string()], |r| r.get(0))
            .map_err(|_| Failure::Ledger)?
            .collect::<rusqlite::Result<BTreeSet<_>>>()
            .map_err(|_| Failure::Ledger)?;
        drop(stmt);
        for event_id in seals.scope(workspace).keys() {
            if !committed.contains(event_id) {
                return Err(Failure::Ledger);
            }
        }
    }
    if !apply_verified(&mut db, s, d, p, provider)? {
        return Err(Failure::Ledger);
    }
    let path = dir
        .join(s.rollback_id.ok_or(Failure::Stale)?.to_string())
        .join("return.json");
    let mut policy: Policy = files::json(&path)?;
    if policy.cut_id != s.cut_id
        || policy.boot != s.boot
        || Some(policy.rollback_id) != s.rollback_id
        || policy.epoch != s.epoch()
    {
        return Err(Failure::Stale);
    }
    let mut next = s.paused.clone();
    next.remove(&d);
    if policy.paused != next {
        if policy.paused != s.paused || s.policy.as_ref() != Some(&files::hash(&path)?) {
            return Err(Failure::Stale);
        }
        policy.paused = next.clone();
        files::save(&path, &policy)?;
    }
    s.policy = Some(files::hash(&path)?);
    s.paused = next;
    s.incomplete_protections.remove(&d);
    s.next = Step::ResumeDomain;
    Ok(())
}

pub fn resolve_protection(
    dir: &Path,
    s: &State,
    key: &str,
    seals: &postgres::ScopedSeals,
) -> Result<bool> {
    use rusqlite::OptionalExtension;
    if !valid_hash(key) {
        return Err(Failure::Usage);
    }
    let mut db = candidate(dir, s, true)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| Failure::Ledger)?;
    pin(&tx, s, false)?;
    let row_wid: Option<String> = tx
        .query_row(
            "SELECT wid FROM cut_protection WHERE cut_id=? AND event_id=? AND state='pending'",
            params![s.cut_id.to_string(), key],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| Failure::Ledger)?;
    let Some(wid_str) = row_wid else {
        tx.commit().map_err(|_| Failure::Ledger)?;
        return Ok(false);
    };
    let workspace = if wid_str == s.edge.to_string() {
        None
    } else if wid_str == s.wid.to_string() {
        Some(s.wid)
    } else {
        return Err(Failure::Stale);
    };
    let committed = seals.contains(workspace, key);
    let changed = tx
        .execute(
            "UPDATE cut_protection SET state=? WHERE cut_id=? AND event_id=? AND state='pending'",
            params![
                if committed { "committed" } else { "aborted" },
                s.cut_id.to_string(),
                key
            ],
        )
        .map_err(|_| Failure::Ledger)?;
    if changed == 1 {
        if committed {
            tx.execute(
                "UPDATE cut_denied SET kind='deleted' WHERE event_id=? AND EXISTS
                (SELECT 1 FROM cut_protection WHERE event_id=? AND action='deleted')",
                [key, key],
            )
            .map_err(|_| Failure::Ledger)?;
            tx.execute("UPDATE user_sessions SET revoked_at=?,version=version+1 WHERE revoked_at IS NULL AND token_hash IN
                (SELECT object FROM cut_denied WHERE event_id=? AND kind='session')",params![now(),key]).map_err(|_|Failure::Ledger)?;
        } else {
            tx.execute("DELETE FROM cut_denied WHERE event_id=?", [key])
                .map_err(|_| Failure::Ledger)?;
        }
    }
    tx.commit().map_err(|_| Failure::Ledger)?;
    Ok(changed == 1)
}
/// A missing key is safe only with evidence of post-return creation under
/// the current boot. A device reconnect by itself proves neither property.
pub fn decide(
    db: &Connection,
    p: &Policy,
    d: Domain,
    key: &str,
    request: &str,
    creation: Option<(Uuid, i64)>,
) -> Result<Decision> {
    decide_for(
        db,
        p,
        d,
        Access::Write {
            key,
            request,
            creation,
            resource: None,
        },
    )
}

pub enum Access<'a> {
    ReadOnly,
    Write {
        key: &'a str,
        request: &'a str,
        creation: Option<(Uuid, i64)>,
        resource: Option<&'a str>,
    },
}
/// Does not grant account access. This only gates external effects after
/// normal authentication, privacy filtering and cut_denied enforcement.
pub fn decide_for(db: &Connection, p: &Policy, d: Domain, access: Access<'_>) -> Result<Decision> {
    use rusqlite::OptionalExtension;
    let same:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM cut_scope WHERE id=1 AND cut_id=? AND epoch+1=? AND rollback_id=? AND boot=?)",
       params![p.cut_id.to_string(),p.epoch,p.rollback_id.to_string(),p.boot.to_string()],|r|r.get(0)).map_err(|_|Failure::Ledger)?;
    if !same {
        return Ok(Decision::Blocked);
    }
    let Access::Write {
        key,
        request,
        creation,
        resource,
    } = access
    else {
        return Ok(Decision::ReadOnly);
    };
    if !valid_hash(key)
        || !valid_hash(request)
        || p.paused.contains(&d)
        || resource.is_some_and(|r| !valid_hash(r))
    {
        return Ok(Decision::Blocked);
    }
    let held: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM cut_resource r JOIN cut_effect e USING(domain,op)
        WHERE r.domain=?1 AND (?2 IS NULL OR r.resource=?2) AND e.state IN ('conflict','unknown'))",
            params![encode(&d)?, resource],
            |r| r.get(0),
        )
        .map_err(|_| Failure::Ledger)?;
    if held {
        return Ok(Decision::Blocked);
    }
    let effect: Option<(String, String, Option<String>)> = db
        .query_row(
            "SELECT request_hash,state,receipt FROM cut_effect WHERE domain=? AND op=?",
            params![encode(&d)?, key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|_| Failure::Ledger)?;
    Ok(match effect {
        Some((body, state, Some(receipt)))
            if body == request && state == encode(&Outcome::Completed)? =>
        {
            Decision::Receipt(receipt)
        }
        None if creation
            .is_some_and(|(boot, ms)| boot == p.boot && ms > p.fresh_keys_after && ms <= now()) =>
        {
            Decision::New
        }
        _ => Decision::Blocked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (Connection, State, ReturnProof, Policy) {
        let mut db = Connection::open_in_memory().unwrap();
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 2).unwrap();
        s.begin_return();
        initialize(&db, &s).unwrap();
        db.execute_batch("CREATE TABLE business(k TEXT PRIMARY KEY);")
            .unwrap();
        let rollback_id = s.rollback_id.unwrap();
        let p = ReturnProof {
            domain: Domain::Devices,
            cut_id: s.cut_id,
            cut_epoch: s.cut_epoch,
            wid: s.wid,
            rollback_id,
            complete: true,
            effects: vec![Effect {
                resource_ref: None,
                key: digest(b"a"),
                request_hash: digest(b"payload"),
                outcome: Outcome::Sending,
                receipt: None,
            }],
            routines: None,
        };
        let policy = Policy {
            cut_id: s.cut_id,
            epoch: s.epoch(),
            rollback_id,
            boot: s.boot,
            paused: BTreeSet::new(),
            fresh_keys_after: now() - 5000,
            candidate_hash: digest(b"primary"),
            runtime_hash: digest(b"runtime"),
        };
        assert!(apply(&mut db, &s, p.domain, &p, None).unwrap());
        (db, s, p, policy)
    }
    fn decision(db: &Connection, p: &Policy, key: &[u8], created: i64) -> Decision {
        decide(
            db,
            p,
            Domain::Devices,
            &digest(key),
            &digest(b"payload"),
            Some((p.boot, created)),
        )
        .unwrap()
    }
    #[test]
    fn resource_hold_does_not_block_reads_or_other_devices_and_returns_original_id() {
        let (mut db, s, mut proof, mut policy) = setup();
        let held = digest(b"device-a");
        proof.effects[0].resource_ref = Some(held.clone());
        apply(&mut db, &s, proof.domain, &proof, None).unwrap();
        let next = |db: &Connection, resource: &str| {
            decide_for(
                db,
                &policy,
                Domain::Devices,
                Access::Write {
                    key: &digest(b"new-action"),
                    request: &digest(b"payload"),
                    creation: Some((policy.boot, now())),
                    resource: Some(resource),
                },
            )
            .unwrap()
        };
        assert_eq!(next(&db, &held), Decision::Blocked);
        assert_eq!(next(&db, &digest(b"device-b")), Decision::New);
        proof.effects[0].outcome = Outcome::Completed;
        proof.effects[0].receipt = Some("om_real_123".into());
        assert!(settle(&mut db, &s, proof.domain, &proof, |_| Ok(())).unwrap());
        assert_eq!(next(&db, &held), Decision::New);
        assert_eq!(
            decision(&db, &policy, b"a", now()),
            Decision::Receipt("om_real_123".into())
        );
        policy.paused.insert(Domain::Devices);
        assert_eq!(
            decide_for(&db, &policy, Domain::Devices, Access::ReadOnly).unwrap(),
            Decision::ReadOnly
        );
    }
    #[test]
    fn late_receipt_and_business_write_rollback_and_commit_together() {
        let (mut db, s, mut p, policy) = setup();
        let old = p.clone();
        let ack = digest(b"ack");
        p.effects[0].outcome = Outcome::Completed;
        p.effects[0].receipt = Some(ack.clone());
        let record = |tx: &rusqlite::Transaction<'_>| {
            tx.execute("INSERT INTO business VALUES('a')", [])
                .map_err(|_| Failure::Ledger)?;
            Ok(())
        };
        assert_eq!(
            settle(&mut db, &s, p.domain, &p, |tx| {
                record(tx)?;
                Err(Failure::Uncertain)
            }),
            Err(Failure::Uncertain)
        );
        assert_eq!(decision(&db, &policy, b"a", now()), Decision::Blocked);
        assert!(settle(&mut db, &s, p.domain, &p, record).unwrap());
        assert!(!settle(&mut db, &s, p.domain, &p, record).unwrap());
        assert!(apply(&mut db, &s, p.domain, &old, None).unwrap());
        assert_eq!(decision(&db, &policy, b"a", now()), Decision::Receipt(ack));
        let count: i64 = db
            .query_row("SELECT count(*) FROM cut_effect_audit", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }
    #[test]
    fn return_recovery_advances_only_matching_keys_and_rejects_stale_proofs() {
        let (mut db, s, mut p, policy) = setup();
        p.effects[0].outcome = Outcome::Completed;
        p.effects[0].receipt = Some(digest(b"receipt"));
        let mut stale = p.clone();
        stale.rollback_id = Uuid::new_v4();
        assert_eq!(
            apply(&mut db, &s, p.domain, &stale, None),
            Err(Failure::Stale)
        );
        assert!(apply(&mut db, &s, p.domain, &p, None).unwrap());
        assert_eq!(
            decision(&db, &policy, b"a", now()),
            Decision::Receipt(digest(b"receipt"))
        );
        stale = p.clone();
        stale.effects[0].request_hash = digest(b"different");
        assert_eq!(
            settle(&mut db, &s, p.domain, &stale, |_| panic!("must not apply")),
            Err(Failure::Stale)
        );
        assert!(apply(&mut db, &s, p.domain, &stale, None).unwrap());
        assert_eq!(decision(&db, &policy, b"a", now()), Decision::Blocked);
        assert_eq!(decision(&db, &policy, b"new", now()), Decision::New);
        assert_eq!(
            decision(&db, &policy, b"new", now() + 60000),
            Decision::Blocked
        );
        let mut other = s.clone();
        other.boot = Uuid::new_v4();
        assert_eq!(
            settle(&mut db, &other, p.domain, &p, |_| panic!(
                "wrong generation"
            )),
            Err(Failure::Stale)
        );
    }
    #[test]
    fn cancellation_and_negative_confirmation_never_make_the_old_key_new() {
        for result in [Outcome::NotExecuted, Outcome::ClosedUnknown] {
            let (mut db, s, mut p, policy) = setup();
            p.effects[0].outcome = result;
            assert_eq!(
                settle(&mut db, &s, p.domain, &p, |_| panic!("no evidence")),
                Err(Failure::Ledger)
            );
            p.effects[0].receipt = Some(digest(b"trusted reference"));
            assert!(
                settle(&mut db, &s, p.domain, &p, |tx| {
                    tx.execute("INSERT INTO business VALUES('release')", [])
                        .map_err(|_| Failure::Ledger)?;
                    Ok(())
                })
                .unwrap()
            );
            assert_eq!(decision(&db, &policy, b"a", now()), Decision::Blocked);
            assert_eq!(decision(&db, &policy, b"new", now()), Decision::New);
        }
    }

    #[test]
    fn scheduler_rejects_a_ledger_from_an_earlier_authority_epoch() {
        let (mut db, s, mut proof, _) = setup();
        db.execute_batch("CREATE TABLE agent_routines(id TEXT,enabled INTEGER,version INTEGER,next_due_at INTEGER);
            CREATE TABLE routine_occurrences(id TEXT,routine_id TEXT,scheduled_at INTEGER,status TEXT,reason TEXT,retry_at INTEGER,finished_at INTEGER,trigger_source TEXT,attempt INTEGER NOT NULL DEFAULT 0);
            INSERT INTO agent_routines VALUES('plan',1,4,20);").unwrap();
        proof.domain = Domain::Routines;
        proof.effects.clear();
        proof.complete = true;
        proof.routines = Some(RoutineProof {
            authority_epoch: 7,
            frozen_at: now(),
            skipped: vec![],
            cursors: vec![("plan".into(), 4, Some(40), true)],
            consumed: vec![],
            manual_ids: vec![],
        });
        assert!(!apply(&mut db, &s, Domain::Routines, &proof, Some(8)).unwrap());
        assert!(
            !db.query_row("SELECT enabled FROM agent_routines", [], |r| r
                .get::<_, bool>(0))
                .unwrap()
        );
        assert!(apply(&mut db, &s, Domain::Routines, &proof, Some(7)).unwrap());
        assert!(
            db.query_row("SELECT enabled FROM agent_routines", [], |r| r
                .get::<_, bool>(0))
                .unwrap()
        );
    }
}
