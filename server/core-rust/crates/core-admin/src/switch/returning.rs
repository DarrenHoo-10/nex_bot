//! Build the Node-safe policy on the disposable primary copy only. A domain
//! without a settled, generation-bound ledger may not run its old scheduler.
use super::*;
use core_domain::domains::routines::{Cursor, Cutover};
use rusqlite::{Connection, OpenFlags, params};
use std::{fs::File, io::Read};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Protection {
    cut_id: Uuid,
    event_id: String,
    action: String,
    object: String,
    version: i64,
}

fn protections(path: &Path, s: &State, db: &mut Connection) -> Result<()> {
    files::private(path, false)?;
    let mut f = File::open(path).map_err(|_| Failure::Ledger)?;
    f.try_lock().map_err(|_| Failure::Locked)?;
    let tx = db.transaction().map_err(|_| Failure::Ledger)?;
    let mut length = [0u8; 4];
    while f.read(&mut length[..1]).map_err(|_| Failure::Ledger)? != 0 {
        f.read_exact(&mut length[1..])
            .map_err(|_| Failure::Ledger)?;
        let n = u32::from_be_bytes(length);
        if !(1..=4096).contains(&n) {
            return Err(Failure::Ledger);
        }
        let mut bytes = vec![0; n as usize];
        let mut checksum = [0; 32];
        f.read_exact(&mut bytes)
            .and_then(|_| f.read_exact(&mut checksum))
            .map_err(|_| Failure::Ledger)?;
        if ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref() != checksum {
            return Err(Failure::Ledger);
        }
        let p: Protection = serde_json::from_slice(&bytes).map_err(|_| Failure::Ledger)?;
        let key = format!("{}/{}/{}/{}", p.cut_id, p.action, p.object, p.version);
        if p.cut_id != s.cut_id || digest(key.as_bytes()) != p.event_id || p.version <= 0 {
            return Err(Failure::Ledger);
        }
        match p.action.as_str() {
            "session" if valid_hash(&p.object) => {
                tx.execute("UPDATE user_sessions SET revoked_at=?1,version=version+1 WHERE token_hash=?2 AND revoked_at IS NULL",
                    params![now(),p.object]).map_err(|_|Failure::Ledger)?;
            }
            "deleted" | "isolate" if Uuid::parse_str(&p.object).is_ok() => (),
            _ => return Err(Failure::Ledger),
        }
        tx.execute(
            "INSERT OR IGNORE INTO cut_denied VALUES(?,?,?,?)",
            params![p.event_id, p.action, p.object, p.version],
        )
        .map_err(|_| Failure::Ledger)?;
    }
    tx.commit().map_err(|_| Failure::Ledger)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Completed,
    Sending,
    Unknown,
    Cancelled,
    Revoked,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Effect {
    /// A digest of the original stable key, never a new operation id.
    pub key: String,
    pub request_hash: String,
    pub outcome: Outcome,
    pub receipt: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutineProof {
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
fn apply(db: &mut Connection, s: &State, d: Domain, p: &ReturnProof) -> Result<bool> {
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
    let mut safe = p.complete;
    let tx = db.transaction().map_err(|_| Failure::Ledger)?;
    let domain = encode(&d)?;
    for e in &p.effects {
        if !valid_hash(&e.key)
            || !valid_hash(&e.request_hash)
            || e.receipt.as_ref().is_some_and(|id| !valid_hash(id))
        {
            return Err(Failure::Ledger);
        }
        let outcome = if e.outcome == Outcome::Sending {
            Outcome::Unknown
        } else {
            e.outcome.clone()
        };
        let state = encode(&outcome)?;
        let n=tx.execute("INSERT INTO cut_effect VALUES(?,?,?,?,?) ON CONFLICT(domain,op) DO UPDATE SET state=excluded.state
            WHERE request_hash=excluded.request_hash AND receipt IS excluded.receipt AND state=excluded.state",
            params![domain,e.key,e.request_hash,state,e.receipt]).map_err(|_|Failure::Ledger)?;
        if n != 1 {
            return Err(Failure::Ledger);
        }
    }
    tx.commit().map_err(|_| Failure::Ledger)?;
    if d == Domain::Routines {
        let ledger = p.routines.as_ref().map(|r| Cutover {
            wid: s.wid,
            cut_epoch: s.cut_epoch,
            unsettled: !p.complete
                || p.effects
                    .iter()
                    .any(|e| matches!(e.outcome, Outcome::Sending | Outcome::Unknown)),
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
            (s.wid, s.cut_epoch),
            ledger.as_ref(),
            now(),
        )
        .map_err(|_| Failure::Ledger)?;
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
pub fn prepare_return(
    dir: &Path,
    protection: &Path,
    s: &mut State,
    provider: &mut impl ReturnProvider,
) -> Result<()> {
    let id = s.rollback_id.ok_or(Failure::Stale)?;
    let dest = dir.join(id.to_string());
    let path = dest.join("core.db");
    files::private(&path, false)?;
    let mut db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|_| Failure::Restore)?;
    db.execute_batch("PRAGMA synchronous=FULL;PRAGMA fullfsync=ON;PRAGMA journal_mode=DELETE;
        CREATE TABLE IF NOT EXISTS cut_denied(event_id TEXT PRIMARY KEY,kind TEXT NOT NULL,object TEXT NOT NULL,version INTEGER NOT NULL) STRICT;
        CREATE TABLE IF NOT EXISTS cut_effect(domain TEXT,op TEXT,request_hash TEXT NOT NULL,state TEXT NOT NULL,receipt TEXT,PRIMARY KEY(domain,op)) STRICT;")
        .map_err(|_|Failure::Restore)?;
    if protections(protection, s, &mut db).is_err() {
        s.paused.insert(Domain::Identity);
    }
    for &domain in DOMAINS {
        let applied = provider
            .prepare_return(s, domain)
            .and_then(|p| apply(&mut db, s, domain, &p));
        if !matches!(applied, Ok(true)) {
            if domain == Domain::Routines {
                // A missing legacy module is a local quarantine, not a
                // reason to discard the other proven domains.
                let _ = crate::mapping::routines::prepare_return(
                    &mut db,
                    (s.wid, s.cut_epoch),
                    None,
                    now(),
                );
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
    New,
    Receipt(String),
    Blocked,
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
    use rusqlite::OptionalExtension;
    if !valid_hash(key) || !valid_hash(request) || p.paused.contains(&d) {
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
        None if creation.is_some_and(|(boot, ms)| boot == p.boot && ms > p.fresh_keys_after) => {
            Decision::New
        }
        _ => Decision::Blocked,
    })
}
