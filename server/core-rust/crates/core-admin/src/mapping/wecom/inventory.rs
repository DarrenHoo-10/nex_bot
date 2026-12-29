//! Registration-only export of the stopped, independently approved workspaces.
//! Publishing the bytes and binding the cut evidence belong to the controller.
use super::registrations;
use crate::{
    import::{Error, Result},
    switch::{files, node_db},
};
use core_domain::domains::{
    identity::{hash, sha},
    wecom::{Inventory, WINDOW},
};
use rusqlite::Connection;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// The caller supplies the verified Frozen files, the independent stopped
/// roster (including the primary), and directory_at()'s journaled
/// directory_frozen_ms on every retry. The stop budget starts earlier.
pub fn stopped_inventory(
    cut_id: Uuid,
    cut_epoch: u64,
    primary: Uuid,
    expected: &BTreeSet<Uuid>,
    sources: &[(Uuid, PathBuf)],
    at_ms: i64,
) -> Result<Vec<u8>> {
    if cut_id.is_nil()
        || !(1..=i64::MAX as u64).contains(&cut_epoch)
        || !(1..=9_007_199_254_740_991).contains(&at_ms)
        || expected.contains(&Uuid::nil())
        || !expected.contains(&primary)
        || sources.len() != expected.len()
        || sources.iter().map(|(wid, _)| *wid).collect::<BTreeSet<_>>() != *expected
    {
        return Err(Error::Invalid);
    }
    let mut accounts = BTreeMap::new();
    let mut owners = BTreeSet::new();
    for (wid, path) in sources {
        let db = stopped(path)?;
        let key = owner(&db)?;
        let target = if *wid == primary {
            primary_id(&key)
        } else {
            crate::site::accounts::legacy_id(&key)
        };
        if target != *wid || !owners.insert(key) {
            return Err(Error::Integrity);
        }
        let mut rows = registrations(&db)?;
        rows.sort_unstable();
        accounts.insert(*wid, rows);
    }

    let inventory = Inventory {
        cut_id,
        cut_epoch,
        accounts,
    };
    if inventory.validate(expected).is_err() {
        // Newer validators also reject verified collisions across accounts.
        // Only classify a global conflict after ruling out malformed local rows
        // (including duplicate connectors or bots), without parsing error text.
        for (wid, rows) in inventory.accounts {
            Inventory {
                cut_id,
                cut_epoch,
                accounts: BTreeMap::from([(wid, rows)]),
            }
            .validate(&BTreeSet::from([wid]))
            .map_err(|_| Error::Invalid)?;
        }
        return Err(Error::Integrity);
    }
    let mut occupied = BTreeSet::new();
    let mut output = BTreeMap::new();
    for (wid, rows) in inventory.accounts {
        let mut entries = Vec::with_capacity(rows.len());
        for row in rows {
            // Pending claims start at the original creation time, never at
            // extraction or a binding-code renewal. Reject impossible snapshots.
            if !row.verified && row.created_at > at_ms {
                return Err(Error::Integrity);
            }
            // Expiration affects exclusivity only. Keep expired entries in the
            // inventory so the fingerprint stays stable across retries.
            if (row.verified || row.created_at + WINDOW > at_ms)
                && !occupied.insert(row.bot.clone())
            {
                return Err(Error::Integrity);
            }
            entries.push(json!({"bot":row.bot,"connector":row.connector,
                "created_at":row.created_at,"verified":row.verified}));
        }
        output.insert(wid, entries);
    }
    serde_json::to_vec(&json!({"cut_id":cut_id,"cut_epoch":cut_epoch,"accounts":output}))
        .map_err(|_| Error::Invalid)
}

fn stopped(path: &Path) -> Result<Connection> {
    files::live_database(path).map_err(|_| Error::Source)?;
    let mut shm = path.as_os_str().to_owned();
    shm.push("-shm");
    if !matches!(Path::new(&shm).symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
    {
        return Err(Error::Source);
    }
    // immutable also rejects WAL/journal and forces trusted_schema=OFF.
    let db = node_db::immutable(path).map_err(|_| Error::Source)?;
    db.execute_batch("BEGIN")?;
    let table: bool=db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_list WHERE schema='main' AND name='personal_wecom_apps' AND type='table')",
        [],|r|r.get(0))?;
    if !table {
        return Err(Error::Source);
    }
    Ok(db)
}

// Match the active owner used by mapping::identity::prepare_stopped_directory.
// Neither the issuer nor the subject leaves this identity check.
fn owner(db: &Connection) -> Result<String> {
    let mut q=db.prepare(
        "SELECT e.issuer,e.subject FROM identity_provider p
         JOIN external_identities e ON p.external_identity_id=e.id AND p.base_url=e.issuer
         JOIN workspaces w ON w.owner_user_id=e.user_id
         JOIN memberships m ON m.workspace_id=w.id AND m.user_id=e.user_id
         JOIN users u ON u.id=e.user_id
         WHERE p.connected=1 AND e.status='active' AND e.revoked_at IS NULL
           AND w.id='personal' AND u.id='local-owner'
           AND w.status='active' AND m.status='active' AND u.status='active'
           AND NOT EXISTS(SELECT 1 FROM deleted_subjects WHERE issuer=e.issuer AND subject=e.subject)
         LIMIT 2")?;
    let mut rows = q.query([])?;
    let row = rows.next()?.ok_or(Error::Integrity)?;
    let issuer: String = row.get(0)?;
    let subject: String = row.get(1)?;
    if issuer.is_empty() || subject.is_empty() || rows.next()?.is_some() {
        return Err(Error::Integrity);
    }
    Ok(hash(
        &serde_json::to_string(&(issuer, subject)).map_err(|_| Error::Invalid)?,
    ))
}

// site/setup/layout.rs::id("primary", key) is private to the installer.
fn primary_id(key: &str) -> Uuid {
    let digest = sha(format!("first-cut/primary/{key}").as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

#[cfg(test)]
mod tests;
