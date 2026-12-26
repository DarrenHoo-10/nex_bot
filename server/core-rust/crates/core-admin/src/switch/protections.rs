//! Resolve frames only after both writers have stopped. A local intent is
//! sufficient to hide an object, never sufficient to declare it deleted.
use super::*;
use core_store::domains::identity::protection::{Action, ProtectionLog, Tail, scan};
use rusqlite::{Connection, params};
use std::fs::File;

pub(crate) fn prepare(dir: &Path, s: &State) -> Result<()> {
    files::private(dir, true)?;
    ProtectionLog::open(dir, s.cut_id, s.edge).map_err(|_| Failure::Ledger)?;
    ProtectionLog::open_workspace(dir, s.cut_id, s.wid).map_err(|_| Failure::Ledger)?;
    Ok(())
}

pub(crate) fn replay(
    dir: &Path,
    s: &mut State,
    db: &mut Connection,
    seals: Option<&BTreeSet<String>>,
    primary: bool,
) -> Result<()> {
    use core_domain::CoreError;
    for workspace in [None, Some(s.wid)] {
        let path = ProtectionLog::path(dir, s.cut_id, workspace);
        files::private(&path, false).map_err(|_| Failure::Ledger)?;
        let mut file = File::open(path).map_err(|_| Failure::Ledger)?;
        file.try_lock().map_err(|_| Failure::Locked)?;
        let tail=scan(&mut file,s.cut_id,|record| {
            let wid=workspace.unwrap_or(s.edge);
            if record.action.edge()!=workspace.is_none() ||
                record.wid.is_some_and(|id|id!=wid) || workspace.is_some() && record.wid.is_none() {
                return Err(CoreError::Invalid);
            }
            let status=match (record.operation_id.as_ref(), seals) {
                (None,_) => "legacy",
                (_,None) => "pending",
                (_,Some(set)) if set.contains(&record.event_id) => "committed",
                _ => "aborted",
            };
            let tx=db.transaction().map_err(|_|CoreError::Busy)?;
            tx.execute("INSERT INTO cut_protection VALUES(?,?,?,?,?,?,?,?)
                ON CONFLICT(event_id) DO UPDATE SET state=excluded.state WHERE cut_protection.state='pending'",
                params![record.event_id,s.cut_id.to_string(),wid.to_string(),record.operation_id,
                    record.action.name(),record.object,record.version,status]).map_err(|_|CoreError::Busy)?;
            // Replaying a failed prepare may improve pending to a definitive
            // outcome. Never downgrade a known outcome when PG goes offline.
            let state:String=tx.query_row("SELECT state FROM cut_protection WHERE event_id=?",
                [&record.event_id],|r|r.get(0)).map_err(|_|CoreError::Busy)?;
            if state=="aborted" {
                tx.execute("DELETE FROM cut_denied WHERE event_id=?",[&record.event_id]).map_err(|_|CoreError::Busy)?;
            } else {
                let action=match record.action {
                    Action::SessionReplacement=>Action::Session,
                    Action::Deleted if state=="pending"=>Action::Isolate,
                    other=>other,
                };
                if primary && action==Action::Session && state!="pending" {
                    tx.execute("UPDATE user_sessions SET revoked_at=?1,version=version+1
                        WHERE token_hash=?2 AND revoked_at IS NULL",params![now(),record.object])
                        .map_err(|_|CoreError::Busy)?;
                }
                tx.execute("INSERT OR REPLACE INTO cut_denied VALUES(?,?,?,?)",
                    params![record.event_id,action.name(),record.object,record.version]).map_err(|_|CoreError::Busy)?;
            }
            tx.commit().map_err(|_|CoreError::Busy)
        }).map_err(|_|Failure::Ledger)?;
        if matches!(tail, Tail::Incomplete(_)) {
            if workspace.is_none() {
                s.paused.insert(Domain::Identity);
            } else {
                s.paused
                    .extend([Domain::Bots, Domain::Conversations, Domain::Memory]);
            }
        }
    }
    Ok(())
}
