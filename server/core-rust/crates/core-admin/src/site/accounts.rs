//! Enumerate only at preparation and after the Node stop proof. Later consumers
//! must not infer approval by rediscovering directories on the live volume.
use super::*;
use rusqlite::{Connection, OpenFlags};
use std::fs;

fn legacy_id(key: &str) -> Uuid {
    let bytes = core_domain::domains::identity::sha(format!("first-cut/legacy/{key}").as_bytes());
    let mut id = [0; 16];
    id.copy_from_slice(&bytes[..16]);
    uuid::Builder::from_custom_bytes(id).into_uuid()
}

fn directory(path: &Path, _uid: u32) -> Result<()> {
    files::private(path, true)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = fs::symlink_metadata(path).map_err(|_| Failure::Permission)?;
        if m.uid() != _uid || m.mode() & 0o7777 != 0o700 {
            return Err(Failure::Permission);
        }
    }
    Ok(())
}

fn readable(dir: &Path, _uid: u32) -> Result<()> {
    directory(dir, _uid)?;
    for name in ["core.db", "runtime.db"] {
        let file = dir.join(name);
        files::live_database(&file)?;
        for side in ["-wal", "-shm", "-journal"] {
            let p = dir.join(format!("{name}{side}"));
            match p.symlink_metadata() {
                Ok(_) => files::live_database(&p)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(Failure::Permission),
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let m = fs::symlink_metadata(&file).map_err(|_| Failure::Permission)?;
            if m.uid() != _uid || m.mode() & 0o600 != 0o600 {
                return Err(Failure::Permission);
            }
        }
        fs::File::open(file).map_err(|_| Failure::Permission)?;
    }
    Ok(())
}

// Include committed WAL pages during preparation. Never create a missing DB.
fn identity(dir: &Path, issuer: &str, key: &str, uid: u32) -> Result<String> {
    readable(dir, uid)?;
    let db = Connection::open_with_flags(
        dir.join("core.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| Failure::Isolation)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")
        .map_err(|_| Failure::Isolation)?;
    let mut query = db
        .prepare(
            "SELECT e.subject,w.core_id FROM identity_provider p
        JOIN external_identities e ON p.external_identity_id=e.id AND p.base_url=e.issuer
        JOIN workspaces w ON w.owner_user_id=e.user_id WHERE p.connected=1 AND e.status='active'
        AND e.revoked_at IS NULL AND e.issuer=? AND w.status='active' AND w.id='personal'",
        )
        .map_err(|_| Failure::Isolation)?;
    let mut rows = query
        .query_map([issuer], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|_| Failure::Isolation)?;
    let (subject, public) = rows
        .next()
        .ok_or(Failure::Isolation)?
        .map_err(|_| Failure::Isolation)?;
    if rows.next().is_some() {
        return Err(Failure::Isolation);
    }
    if public.is_empty() || subject.is_empty() || install::workspace_key(issuer, &subject)? != key {
        return Err(Failure::Isolation);
    }
    Ok(public)
}

pub(super) fn scan(data: &Path, issuer: &str, primary: &str, uid: u32) -> Result<Accounts> {
    let mut owners = BTreeSet::from([identity(data, issuer, primary, uid)?]);
    let base = data.join("account-workspaces");
    directory(&base, uid)?;
    let mut found = Accounts::new();
    for entry in fs::read_dir(&base).map_err(|_| Failure::Isolation)? {
        let entry = entry.map_err(|_| Failure::Isolation)?;
        let key = entry
            .file_name()
            .into_string()
            .map_err(|_| Failure::Isolation)?;
        if !valid_hash(&key) || key == primary {
            return Err(Failure::Isolation);
        }
        let id = legacy_id(&key);
        let public =
            identity(&entry.path(), issuer, &key, uid).map_err(|_| Failure::Account(id))?;
        if !owners.insert(public) || found.insert(id, key).is_some() {
            return Err(Failure::Account(id));
        }
    }
    Ok(found)
}

pub(super) fn stopped(ops: &Operations, s: &mut State, dir: &Path) -> Result<()> {
    let current = scan(&ops.data, &ops.issuer, &ops.primary_account, ops.uid)?;
    // A vanished folder without a confirmed retirement is data loss, not
    // a valid change of membership. Never silently drop such a workspace.
    let active = remaining(&ops.data, &ops.issuer, s.preflight_accounts())?;
    for (id, key) in active {
        if current.get(&id) != Some(&key) {
            return Err(Failure::Account(id));
        }
    }
    s.set_stopped(dir, current)
}

pub(super) fn require(data: &Path, uid: u32, accounts: &Accounts) -> Result<()> {
    let base = data.join("account-workspaces");
    directory(&base, uid)?;
    for (id, key) in accounts {
        if !valid_hash(key) || legacy_id(key) != *id || readable(&base.join(key), uid).is_err() {
            return Err(Failure::Account(*id));
        }
    }
    Ok(())
}

pub(super) fn remaining(candidate: &Path, issuer: &str, accounts: &Accounts) -> Result<Accounts> {
    let confirmed = install::tombstones(candidate, issuer)?;
    let mut expected = accounts.clone();
    expected.retain(|_, key| !confirmed.contains(key));
    Ok(expected)
}

/// A read-only backup of a WAL database can recreate an empty WAL and its
/// index. Only the public projection after a fresh stop proof may remove them.
pub(super) fn projection_source(path: &Path) -> Result<()> {
    files::live_database(path)?;
    let base = path.parent().ok_or(Failure::Permission)?;
    let wal = base.join("core.db-wal");
    let shm = base.join("core.db-shm");
    for side in [&wal, &shm] {
        if side.try_exists().map_err(|_| Failure::Backup)? {
            files::live_database(side)?;
            if side == &wal && side.metadata().map_err(|_| Failure::Backup)?.len() != 0 {
                return Err(Failure::SingleWriter);
            }
            fs::remove_file(side).map_err(|_| Failure::Backup)?;
        }
    }
    Ok(())
}

pub(super) fn publish(root: &Path, ops: &Operations, s: &State) -> Result<()> {
    use ring::hmac;
    s.check_roster()?;
    let legacy = root.parent().ok_or(Failure::Permission)?.join("legacy");
    let keys = legacy.join("keys");
    directory(&legacy, ops.uid)?;
    directory(&keys, ops.uid)?;
    let source = legacy.join("config.json");
    let mut config: Value = files::json(&source)?;
    if s.prepared_accounts.is_none()
        || config["primaryWid"] != json!(s.wid)
        || config["primaryKey"] != ops.primary_account
        || config["issuer"] != ops.issuer
        || config["directory"] != json!(ops.data.join("account-workspaces"))
        || config["socket"] != json!(ops.legacy_socket)
    {
        return Err(Failure::Isolation);
    }
    let root_key = install::key(&ops.vault)?;
    let hmac_key = hmac::Key::new(hmac::HMAC_SHA256, &root_key);
    let mut legacy_accounts = Vec::new();
    for (id, key) in &s.accounts {
        let path = keys.join(format!("{id}.bin"));
        let material = hmac::sign(&hmac_key, format!("nexbot-workspace-v1:{key}").as_bytes());
        target::write_as(&path, &source, material.as_ref()).map_err(|_| Failure::Account(*id))?;
        legacy_accounts.push(json!({"wid":id,"key":key,"keyFile":path}));
    }
    config["accounts"] = json!(legacy_accounts);
    config["cutEpoch"] = json!(s.cut_epoch);
    target::write_as(
        &legacy.join(format!("config-{}.json", s.cut_id)),
        &source,
        &serde_json::to_vec(&config).map_err(|_| Failure::InvalidConfig)?,
    )
}

#[cfg(test)]
mod tests;
