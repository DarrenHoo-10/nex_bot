//! Publish only the primary databases and the privacy journal. The GUI job
//! stays disabled until every rename and the final verification are durable.
use super::*;
use rusqlite::{Connection, OpenFlags};
use std::fs;
use zeroize::Zeroizing;

fn regular(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(Failure::Permission),
    }
}
pub(super) fn key(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    files::private(path, false)?;
    let meta = path.symlink_metadata().map_err(|_| Failure::Permission)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o7777 != 0o600 {
            return Err(Failure::Permission);
        }
    }
    if meta.len() != 32 {
        return Err(Failure::Permission);
    }
    let bytes = Zeroizing::new(fs::read(path).map_err(|_| Failure::Permission)?);
    if bytes.len() != 32 {
        return Err(Failure::Permission);
    }
    Ok(bytes)
}
/// The ordinary launcher looks up vault-key.bin under its own data directory.
/// Checking just the probe's configured path could let Node create a new key.
pub(super) fn check_node_keys(data: &Path, vault: &Path, edge: &Path) -> Result<()> {
    let live = data.join("vault-key.bin");
    let key_on_disk = key(&live)?;
    if (vault != live && *key(vault)? != *key_on_disk) || *key(edge)? != *key_on_disk {
        return Err(Failure::Permission);
    }
    Ok(())
}
fn real_dir(p: &Path) -> Result<bool> {
    match p.symlink_metadata() {
        Ok(m) if m.is_dir() => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(Failure::Isolation),
    }
}
fn entries(path: &Path) -> Result<Vec<String>> {
    if !real_dir(path)? {
        return Err(Failure::Isolation);
    }
    fs::read_dir(path)
        .map_err(|_| Failure::Isolation)?
        .map(|entry| {
            entry
                .map_err(|_| Failure::Isolation)?
                .file_name()
                .into_string()
                .map_err(|_| Failure::Isolation)
        })
        .collect()
}
pub(super) fn workspace_key(issuer: &str, subject: &str) -> Result<String> {
    Ok(digest(
        &serde_json::to_vec(&(issuer, subject)).map_err(|_| Failure::Isolation)?,
    ))
}
// Read the projection built while the old service was stopped. Both cleaner
// invocations must receive exactly this set, including when it is empty.
pub(super) fn stopped_accounts(
    path: &Path,
    issuer: &str,
    primary: Uuid,
) -> Result<BTreeMap<Uuid, String>> {
    files::private(path, false)?;
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| Failure::Isolation)?;
    let mut stmt = db
        .prepare("SELECT issuer,subject,target_wid FROM accounts")
        .map_err(|_| Failure::Isolation)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|_| Failure::Isolation)?;
    let mut accounts = BTreeMap::new();
    let mut keys = BTreeSet::new();
    for row in rows {
        let (provider, subject, target) = row.map_err(|_| Failure::Isolation)?;
        let wid = Uuid::parse_str(&target).map_err(|_| Failure::Isolation)?;
        let key = workspace_key(issuer, &subject)?;
        if provider != issuer
            || subject.is_empty()
            || wid.is_nil()
            || !keys.insert(key.clone())
            || accounts.insert(wid, key).is_some()
        {
            return Err(Failure::Isolation);
        }
    }
    accounts.remove(&primary).ok_or(Failure::Isolation)?;
    Ok(accounts)
}
// The key can outlive both the marker and the directory. Index the rows
// like Node does so even a pending marker with no subject can be checked.
pub(super) fn tombstones(data: &Path, issuer: &str) -> Result<BTreeSet<String>> {
    let path = data.join("core.db");
    files::live_database(&path)?;
    tombstones_mode(data, issuer, true)
}
pub(super) fn tombstones_mode(data: &Path, issuer: &str, closed: bool) -> Result<BTreeSet<String>> {
    node_db::query(
        &data.join("core.db"),
        node_db::Query::Deleted(issuer.into()),
        closed,
    )
}
fn intent(p: &Path, id: &str, issuer: &str, live: bool) -> Result<bool> {
    let value: Value = if live {
        files::live_json(p)?
    } else {
        files::json(p)?
    };
    validate_intent(&value, id, issuer)
}
fn validate_intent(value: &Value, id: &str, issuer: &str) -> Result<bool> {
    // Match normal Node's parseIntent before accepting a pending refusal.
    // A corrupt intent also closes access, but for a different reason.
    if value["key"].as_str() != Some(id)
        || value.get("objects").is_some_and(|v| {
            !v.as_array()
                .is_some_and(|items| items.iter().all(Value::is_string))
        })
    {
        return Err(Failure::Isolation);
    }
    if let Some(subject) = value.get("subject") {
        let subject = subject
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(Failure::Isolation)?;
        if workspace_key(issuer, subject)? != id {
            return Err(Failure::Isolation);
        }
    }
    match value["state"].as_str() {
        Some("unknown" | "prepared") => Ok(false),
        Some("confirmed") if value.get("subject").is_some() => Ok(true),
        _ => Err(Failure::Isolation),
    }
}
fn checked_marker<'a>(
    dir: &Path,
    name: &'a str,
    issuer: &str,
    deleted: &BTreeSet<String>,
    live: bool,
) -> Result<(&'a str, bool)> {
    let id = name
        .strip_suffix(".json")
        .filter(|s| valid_hash(s))
        .ok_or(Failure::Isolation)?;
    let confirmed = intent(&dir.join(name), id, issuer, live)?;
    if confirmed != deleted.contains(id) {
        return Err(Failure::Isolation);
    }
    Ok((id, confirmed))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PendingState {
    Unknown,
    Prepared,
}
pub(super) type Pending = BTreeMap<String, PendingState>;

/// Project the intents that will exist after publication. Keep live markers
/// that the candidate does not replace. Never follow a link to an intent.
pub(super) fn pending(data: &Path, candidate: Option<&Path>, issuer: &str) -> Result<Pending> {
    let mut pending = Pending::new();
    for (root, live) in std::iter::once((data, true)).chain(candidate.map(|p| (p, false))) {
        let trash = root.join("deleted-workspaces");
        if !real_dir(&trash)? {
            continue;
        }
        if live {
            files::live_directory(&trash)?;
        } else {
            files::private(&trash, true)?;
        }
        for name in entries(&trash)? {
            if let Some(key) = name.strip_suffix(".json") {
                if !valid_hash(key) {
                    return Err(Failure::Isolation);
                }
                let path = trash.join(&name);
                let v: Value = if live {
                    files::live_json(&path)?
                } else {
                    files::json(&path)?
                };
                if validate_intent(&v, key, issuer)? {
                    pending.remove(key);
                } else {
                    let state = serde_json::from_value(v["state"].clone())
                        .map_err(|_| Failure::Isolation)?;
                    pending.insert(key.to_owned(), state);
                }
            }
        }
    }
    Ok(pending)
}

pub(super) fn holds(data: &Path, issuer: &str) -> Result<BTreeSet<String>> {
    Ok(pending(data, None, issuer)?.into_keys().collect())
}
pub(super) fn check_accounts(data: &Path, issuer: &str) -> Result<()> {
    check_accounts_mode(data, issuer, true)
}
pub(super) fn check_accounts_mode(data: &Path, issuer: &str, closed: bool) -> Result<()> {
    let deleted = tombstones_mode(data, issuer, closed)?;
    let live = data.join("account-workspaces");
    let trash = data.join("deleted-workspaces");
    for name in entries(&live)? {
        if !valid_hash(&name) || !real_dir(&live.join(&name))? || deleted.contains(&name) {
            return Err(Failure::Isolation);
        }
    }
    if real_dir(&trash)? {
        files::live_directory(&trash)?;
        for file in entries(&trash)? {
            if file.ends_with(".json") {
                let (id, confirmed) = checked_marker(&trash, &file, issuer, &deleted, true)?;
                if confirmed == real_dir(&live.join(id))?
                    || (!confirmed && real_dir(&trash.join(id))?)
                {
                    return Err(Failure::Isolation);
                }
            } else if !valid_hash(&file)
                || !deleted.contains(&file)
                || !regular(&trash.join(format!("{file}.json")))?
                || !real_dir(&trash.join(&file))?
                || real_dir(&live.join(&file))?
            {
                return Err(Failure::Isolation);
            }
        }
    }
    Ok(())
}
#[cfg(unix)]
fn match_owner(src: &Path, dst: &Path) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, chown};
    let m = src.symlink_metadata().map_err(|_| Failure::Permission)?;
    chown(dst, Some(m.uid()), Some(m.gid())).map_err(|_| Failure::Permission)
}
#[cfg(not(unix))]
fn match_owner(_src: &Path, _dst: &Path) -> Result<()> {
    Ok(())
}

fn publish(src: &Path, dst: &Path, owner: &Path) -> Result<()> {
    let parent = dst.parent().ok_or(Failure::Permission)?;
    if parent.ends_with("deleted-workspaces") {
        files::live_directory(parent)?;
    } else {
        files::private(parent, true)?;
    }
    if regular(dst)? && files::hash(src)? == files::live_hash(dst)? {
        return Ok(());
    }
    // Prepare outside the GUI-owned data tree and transfer ownership before
    // atomic publication. A cross-volume install must fail without a partial file.
    let stage = src
        .parent()
        .ok_or(Failure::Permission)?
        .join(Uuid::new_v4().to_string());
    let _cleanup = files::Temporary::file(stage.clone());
    files::copy(src, &stage)?;
    match_owner(owner, &stage)?;
    fs::OpenOptions::new()
        .write(true)
        .open(&stage)
        .and_then(|f| files::full_sync(&f))
        .map_err(|_| Failure::Disk)?;
    fs::rename(stage, dst).map_err(|_| Failure::Disk)?;
    files::sync_dir(parent)
}

pub(super) fn clear_closed(data: &Path) -> Result<()> {
    for name in ["core.db", "runtime.db"] {
        for suffix in ["-wal", "-shm"] {
            let path = data.join(format!("{name}{suffix}"));
            if regular(&path)? {
                files::live_database(&path)?;
                if suffix == "-wal" && path.metadata().map_err(|_| Failure::Restore)?.len() != 0 {
                    return Err(Failure::SingleWriter);
                }
                fs::remove_file(&path).map_err(|_| Failure::Disk)?;
            }
        }
    }
    files::sync_dir(data)
}

/// Checkpoint the stopped original before any immutable readiness read.
/// Both the first rollback and subsequent restarts use this order.
pub(super) fn original(data: &Path, ready: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    for name in ["core.db", "runtime.db"] {
        let db = data.join(name);
        backup::checkpoint(&db)?;
    }
    clear_closed(data)?;
    for name in ["core.db", "runtime.db"] {
        integrity(&data.join(name))?;
    }
    clear_closed(data)?;
    ready(data)?;
    clear_closed(data)
}
/// An interrupted publication can leave confirmed retirements on disk.
/// The cleaner authenticates the pristine copy before its first write.
/// Collect once from the live markers and pass the same set to both calls.
pub(super) fn retain_retirements(data: &Path, issuer: &str) -> Result<BTreeSet<String>> {
    let trash = data.join("deleted-workspaces");
    let mut subjects = BTreeSet::new();
    if !real_dir(&trash)? {
        return Ok(subjects);
    }
    files::live_directory(&trash)?;
    for file in entries(&trash)? {
        let Some(key) = file.strip_suffix(".json") else {
            continue;
        };
        if !valid_hash(key) {
            return Err(Failure::Isolation);
        }
        let value: Value = files::live_json(&trash.join(&file))?;
        if validate_intent(&value, key, issuer)? {
            let subject = value["subject"].as_str().ok_or(Failure::Isolation)?;
            subjects.insert(subject.to_owned());
        }
    }
    Ok(subjects)
}

// Check the entire plan before renaming either database. Recheck on
// application so an interrupted move can be resumed from either location.
fn process_intents(candidate: &Path, data: &Path, issuer: &str, apply: bool) -> Result<()> {
    let intents = candidate.join("deleted-workspaces");
    let have_intents = real_dir(&intents)?;
    let live = data.join("account-workspaces");
    let trash = data.join("deleted-workspaces");
    if !real_dir(&live)? {
        return Err(Failure::Isolation);
    }
    if !real_dir(&trash)? && apply {
        node_db::query::<()>(&data.join("core.db"), node_db::Query::Trash, false)?;
    }
    let deleted = tombstones(candidate, issuer)?;
    // Resolve the final directory layout before any publication, including
    // old markers and interrupted moves that this candidate will not replace.
    if !apply {
        for key in entries(&live)? {
            if !valid_hash(&key) || !real_dir(&live.join(&key))? {
                return Err(Failure::Isolation);
            }
            if deleted.contains(&key) && !regular(&intents.join(format!("{key}.json")))? {
                return Err(Failure::Isolation);
            }
        }
        if real_dir(&trash)? {
            files::live_directory(&trash)?;
            for file in entries(&trash)? {
                if let Some(key) = file.strip_suffix(".json") {
                    if !valid_hash(key) {
                        return Err(Failure::Isolation);
                    }
                    if !regular(&intents.join(&file))? {
                        let (_, done) = checked_marker(&trash, &file, issuer, &deleted, true)?;
                        if real_dir(&live.join(key))? == done {
                            return Err(Failure::Isolation);
                        }
                    }
                } else if !valid_hash(&file)
                    || !deleted.contains(&file)
                    || !real_dir(&trash.join(&file))?
                    || real_dir(&live.join(&file))?
                    || !(regular(&trash.join(format!("{file}.json")))?
                        || regular(&intents.join(format!("{file}.json")))?)
                {
                    return Err(Failure::Isolation);
                }
            }
        }
    }
    if !have_intents {
        return Ok(());
    }
    for name in entries(&intents)? {
        let (id, confirmed) = checked_marker(&intents, &name, issuer, &deleted, false)?;
        let marker = trash.join(&name);
        if regular(&marker)? && intent(&marker, id, issuer, true)? && !confirmed {
            return Err(Failure::Isolation);
        }
        let src = live.join(id);
        let dest = trash.join(id);
        let exists = real_dir(&src)?;
        let moved = real_dir(&dest)?;
        if exists && moved || !confirmed && !exists {
            return Err(Failure::Isolation);
        }
        if !apply {
            continue;
        }
        publish(&intents.join(&name), &marker, data)?;
        if confirmed && exists {
            fs::rename(&src, &dest).map_err(|_| Failure::Disk)?;
            files::sync_dir(&live)?;
            files::sync_dir(&trash)?;
        }
    }
    Ok(())
}

pub(crate) fn check_db(path: &Path) -> Result<()> {
    files::private(path, false)?;
    integrity(path)
}
fn integrity(path: &Path) -> Result<()> {
    let db = node_db::immutable(path)?;
    let ok: String = db
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(|_| Failure::Restore)?;
    let broken: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)",
            [],
            |r| r.get(0),
        )
        .map_err(|_| Failure::Restore)?;
    if ok != "ok" || broken {
        return Err(Failure::Restore);
    }
    Ok(())
}

pub(super) fn preflight_candidate(candidate: &Path, data: &Path, issuer: &str) -> Result<()> {
    files::private(data, true)?;
    files::private(candidate, true)?;
    let journal = "forget-journal.json";
    if regular(&candidate.join(journal))? {
        files::private(&candidate.join(journal), false)?;
    } else if regular(&data.join(journal))? {
        return Err(Failure::Restore);
    }
    if regular(&data.join(journal))? {
        files::live_database(&data.join(journal))?;
    }
    for name in ["core.db", "runtime.db"] {
        files::live_database(&data.join(name))?;
        if regular(&data.join(format!("{name}-journal")))? {
            return Err(Failure::Restore);
        }
        for suffix in ["-wal", "-shm"] {
            let path = data.join(format!("{name}{suffix}"));
            if regular(&path)? {
                files::live_database(&path)?;
            }
        }
    }
    for name in ["core.db", "runtime.db"] {
        check_db(&candidate.join(name))?;
    }
    process_intents(candidate, data, issuer, false)
}

pub(super) fn publish_candidate(candidate: &Path, data: &Path, issuer: &str) -> Result<()> {
    preflight_candidate(candidate, data, issuer)?;
    let progress = candidate.join("published.json");
    let mut published: BTreeMap<String, String> = if regular(&progress)? {
        files::json(&progress)?
    } else {
        BTreeMap::new()
    };
    for name in ["core.db", "runtime.db"] {
        if regular(&data.join(format!("{name}-journal")))? {
            return Err(Failure::Restore);
        }
        for suffix in ["-wal", "-shm"] {
            let path = data.join(format!("{name}{suffix}"));
            if regular(&path)? {
                files::live_database(&path)?;
                fs::remove_file(path).map_err(|_| Failure::Disk)?;
            }
        }
        files::sync_dir(data)?;
        let hash = files::hash(&candidate.join(name))?;
        if published.get(name) != Some(&hash) || files::live_hash(&data.join(name))? != hash {
            publish(&candidate.join(name), &data.join(name), &data.join(name))?;
            if files::live_hash(&data.join(name))? != hash {
                return Err(Failure::Restore);
            }
            published.insert(name.to_owned(), hash);
            files::save(&progress, &published)?;
        }
    }
    let journal = "forget-journal.json";
    if regular(&candidate.join(journal))? {
        publish(
            &candidate.join(journal),
            &data.join(journal),
            &data.join("core.db"),
        )?;
    } else if regular(&data.join(journal))? {
        return Err(Failure::Restore);
    }
    if regular(&candidate.join(journal))? {
        let hash = files::hash(&candidate.join(journal))?;
        if files::live_hash(&data.join(journal))? != hash {
            return Err(Failure::Restore);
        }
        published.insert(journal.into(), hash);
        files::save(&progress, &published)?;
    }
    process_intents(candidate, data, issuer, true)?;
    check_accounts(data, issuer)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rollback_recovers_committed_wal_before_readiness() {
        let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let data = tmp.path().join("data");
        files::directory(&data).unwrap();
        files::directory(&data.join("account-workspaces")).unwrap();
        // Copy the main file and a committed WAL while a writer still holds
        // the synthetic source open. The target models an unclean stop.
        for db in ["core.db", "runtime.db"] {
            let seed = tmp.path().join(db);
            let c = Connection::open(&seed).unwrap();
            c.execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                CREATE TABLE deleted_subjects(issuer TEXT, subject TEXT);
                INSERT INTO deleted_subjects VALUES('issuer','gone');",
            )
            .unwrap();
            for ext in ["", "-wal"] {
                let name = format!("{db}{ext}");
                let mut src = fs::File::open(tmp.path().join(&name)).unwrap();
                let mut dst = files::create(&data.join(name)).unwrap();
                std::io::copy(&mut src, &mut dst).unwrap();
            }
        }
        assert!(check_accounts(&data, "issuer").is_err());
        let mut ready = false;
        original(&data, |dir| {
            check_accounts(dir, "issuer")?;
            assert!(tombstones(dir, "issuer")?.contains(&workspace_key("issuer", "gone")?));
            ready = true;
            Ok(())
        })
        .unwrap();
        assert!(ready);
        for db in ["core.db", "runtime.db"] {
            for suffix in ["-wal", "-shm"] {
                assert!(!data.join(format!("{db}{suffix}")).exists());
            }
        }
    }

    #[test]
    fn non_workspace_entries_and_reversed_deletion_markers_block_boot() {
        let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let data = root.path();
        let live = data.join("account-workspaces");
        let trash = data.join("deleted-workspaces");
        files::directory(&live).unwrap();
        files::directory(&trash).unwrap();
        let id = workspace_key("issuer", "test").unwrap();
        files::create(&data.join("core.db")).unwrap();
        let db = Connection::open(data.join("core.db")).unwrap();
        db.execute_batch("CREATE TABLE deleted_subjects(issuer TEXT,subject TEXT)")
            .unwrap();
        files::directory(&live.join(&id)).unwrap();
        files::save(&live.join("temporary"), &false).unwrap();
        assert!(check_accounts(data, "issuer").is_err());
        fs::remove_file(live.join("temporary")).unwrap();
        let marker = trash.join(format!("{id}.json"));
        db.execute_batch("INSERT INTO deleted_subjects VALUES('other','test')")
            .unwrap();
        for state in ["unknown", "prepared"] {
            files::save(&marker, &json!({"key":id,"state":state})).unwrap();
            check_accounts(data, "issuer").unwrap();
            fs::remove_dir(live.join(&id)).unwrap();
            assert_eq!(check_accounts(data, "issuer"), Err(Failure::Isolation));
            files::directory(&live.join(&id)).unwrap();
        }
        files::save(
            &marker,
            &json!({"key":id,"state":"confirmed","subject":"test"}),
        )
        .unwrap();
        assert!(check_accounts(data, "issuer").is_err());
        fs::rename(live.join(&id), trash.join(&id)).unwrap();
        assert!(check_accounts(data, "issuer").is_err());
        db.execute_batch("INSERT INTO deleted_subjects VALUES('issuer','test')")
            .unwrap();
        check_accounts(data, "issuer").unwrap();
        files::save(
            &marker,
            &json!({"key":id,"state":"confirmed","subject":"different"}),
        )
        .unwrap();
        assert_eq!(check_accounts(data, "issuer"), Err(Failure::Isolation));
        files::save(&marker, &json!({"key":id,"state":"unknown"})).unwrap();
        assert!(check_accounts(data, "issuer").is_err());
    }

    #[test]
    fn missing_or_wrong_size_key_is_never_generated() {
        let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let path = root.path().join("vault");
        assert!(key(&path).is_err() && !path.exists());
        files::create(&path).unwrap();
        fs::write(&path, [1; 31]).unwrap();
        assert!(key(&path).is_err());
        fs::write(&path, [1; 32]).unwrap();
        assert_eq!(key(&path).unwrap().len(), 32);
    }

    #[test]
    fn reentrant_publish_discards_only_closed_sidecars_and_moves_confirmed_accounts() {
        let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let data = root.path().join("data");
        let copy = root.path().join("copy");
        let live = data.join("account-workspaces");
        let trash = data.join("deleted-workspaces");
        let intents = copy.join("deleted-workspaces");
        let confirmed = digest(br#"["issuer","first"]"#);
        let unknown = digest(b"unknown");
        for dir in [
            &data,
            &copy,
            &intents,
            &live,
            &live.join(&confirmed),
            &live.join(&unknown),
        ] {
            files::directory(dir).unwrap();
        }
        files::save(
            &intents.join(format!("{confirmed}.json")),
            &json!({"key":confirmed,"state":"confirmed","subject":"first"}),
        )
        .unwrap();
        files::save(
            &intents.join(format!("{unknown}.json")),
            &json!({"key":unknown,"state":"unknown"}),
        )
        .unwrap();
        for name in ["core.db", "runtime.db"] {
            files::save(&data.join(name), &"stale").unwrap();
            for ext in ["-wal", "-shm"] {
                files::save(&data.join(format!("{name}{ext}")), &"stale").unwrap();
            }
            files::create(&copy.join(name)).unwrap();
            Connection::open(copy.join(name)).unwrap().execute_batch("CREATE TABLE deleted_subjects(issuer TEXT,subject TEXT);INSERT INTO deleted_subjects VALUES('issuer','first')").unwrap();
        }
        files::save(&copy.join("forget-journal.json"), &"journal").unwrap();
        for _ in 0..2 {
            publish_candidate(&copy, &data, "issuer").unwrap();
        }
        let actual = return_check::Candidate::measure(&copy).unwrap();
        assert_eq!(actual.installed(&data).unwrap(), actual);
        assert!(live.join(&unknown).is_dir() && trash.join(&confirmed).is_dir());
        assert!(!live.join(&confirmed).exists());
        for name in ["core.db", "runtime.db"] {
            assert!(!data.join(format!("{name}-wal")).exists());
            assert!(!data.join(format!("{name}-shm")).exists());
            assert_eq!(
                files::hash(&copy.join(name)).unwrap(),
                files::hash(&data.join(name)).unwrap()
            );
        }
    }
    #[test]
    fn foreign_key_violation_is_not_a_bootable_candidate() {
        let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let path = root.path().join("invalid.db");
        files::create(&path).unwrap();
        Connection::open(&path).unwrap().execute_batch("PRAGMA foreign_keys=OFF; CREATE TABLE a(id INTEGER PRIMARY KEY);CREATE TABLE b(id INTEGER REFERENCES a(id));INSERT INTO b VALUES(99)").unwrap();
        assert_eq!(check_db(&path), Err(Failure::Restore));
    }

    #[test]
    fn pending_marker_for_tombstoned_account_cannot_be_published() {
        let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let data = root.path().join("data");
        let copy = root.path().join("copy");
        let live = data.join("account-workspaces");
        let intents = copy.join("deleted-workspaces");
        let id = digest(br#"["issuer","pending"]"#);
        for dir in [&data, &copy, &live, &live.join(&id), &intents] {
            files::directory(dir).unwrap();
        }
        files::save(
            &intents.join(format!("{id}.json")),
            &json!({"key":id,"state":"unknown"}),
        )
        .unwrap();
        for name in ["core.db", "runtime.db"] {
            files::save(&data.join(name), &"original").unwrap();
            files::create(&copy.join(name)).unwrap();
            Connection::open(copy.join(name))
                .unwrap()
                .execute_batch(
                    "CREATE TABLE deleted_subjects(issuer TEXT,subject TEXT);
                 INSERT INTO deleted_subjects VALUES('issuer','pending')",
                )
                .unwrap();
        }
        let original = files::hash(&data.join("core.db")).unwrap();
        assert_eq!(
            publish_candidate(&copy, &data, "issuer"),
            Err(Failure::Isolation)
        );
        assert_eq!(files::hash(&data.join("core.db")).unwrap(), original);
        assert!(live.join(id).is_dir());
        assert!(!copy.join("published.json").exists());
    }

    #[test]
    fn valid_probe_key_cannot_mask_missing_or_changed_node_key() {
        let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let data = root.path();
        let probe = data.join("probe.bin");
        let vault = data.join("vault-key.bin");
        files::create(&probe).unwrap();
        fs::write(&probe, [7; 32]).unwrap();
        assert_eq!(
            check_node_keys(data, &probe, &probe),
            Err(Failure::Permission)
        );
        assert!(!vault.exists());
        files::create(&vault).unwrap();
        fs::write(&vault, [1; 32]).unwrap();
        assert_eq!(
            check_node_keys(data, &probe, &probe),
            Err(Failure::Permission)
        );
        assert_eq!(
            check_node_keys(data, &vault, &probe),
            Err(Failure::Permission)
        );
        fs::write(&vault, [7; 32]).unwrap();
        check_node_keys(data, &probe, &probe).unwrap();
        check_node_keys(data, &vault, &probe).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for mode in [0o400, 0o640, 0o700] {
                fs::set_permissions(&vault, fs::Permissions::from_mode(mode)).unwrap();
                assert!(check_node_keys(data, &probe, &probe).is_err());
            }
        }
    }
    #[test]
    fn workspace_entries_must_be_real_lowercase_hash_directories() {
        let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let data = root.path();
        let accounts = data.join("account-workspaces");
        files::directory(&accounts).unwrap();
        files::create(&data.join("core.db")).unwrap();
        Connection::open(data.join("core.db"))
            .unwrap()
            .execute_batch("CREATE TABLE deleted_subjects(issuer TEXT,subject TEXT)")
            .unwrap();
        let valid = "a".repeat(64);
        for name in [
            ".tmp".to_string(),
            "b".repeat(63),
            "A".repeat(64),
            "g".repeat(64),
        ] {
            let bad = accounts.join(name);
            files::directory(&bad).unwrap();
            assert_eq!(check_accounts(data, "issuer"), Err(Failure::Isolation));
            fs::remove_dir(bad).unwrap();
        }
        let path = accounts.join(valid);
        files::create(&path).unwrap();
        assert_eq!(check_accounts(data, "issuer"), Err(Failure::Isolation));
        fs::remove_file(&path).unwrap();
        let target = data.join("elsewhere");
        files::directory(&target).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &path).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&target, &path).unwrap();
        assert_eq!(check_accounts(data, "issuer"), Err(Failure::Isolation));
    }

    #[test]
    fn review_missing_log_for_forget_blocks_both_database_replacements() {
        let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let data = root.path().join("live");
        let copy = root.path().join("candidate");
        for dir in [&data, &copy, &data.join("account-workspaces")] {
            files::directory(dir).unwrap();
        }
        files::save(&data.join("forget-journal.json"), &"protected").unwrap();
        for name in ["core.db", "runtime.db"] {
            files::save(&data.join(name), &"original").unwrap();
            files::create(&copy.join(name)).unwrap();
            Connection::open(copy.join(name))
                .unwrap()
                .execute_batch("CREATE TABLE deleted_subjects(issuer TEXT,subject TEXT)")
                .unwrap();
        }
        assert_eq!(
            publish_candidate(&copy, &data, "issuer"),
            Err(Failure::Restore)
        );
        for name in ["core.db", "runtime.db"] {
            assert_eq!(files::json::<String>(&data.join(name)).unwrap(), "original");
        }
        assert!(!copy.join("published.json").exists());
    }

    #[test]
    fn stopped_directory_excludes_the_primary_and_binds_each_issuer() {
        let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let file = root.path().join("routes");
        files::create(&file).unwrap();
        let db = Connection::open(&file).unwrap();
        db.execute_batch("CREATE TABLE accounts(issuer TEXT,subject TEXT,target_wid TEXT)")
            .unwrap();
        let main = Uuid::new_v4();
        db.execute(
            "INSERT INTO accounts VALUES('issuer','owner',?)",
            [main.to_string()],
        )
        .unwrap();
        let mut expected = BTreeMap::new();
        for n in 0..=17 {
            if [0, 1, 12, 13, 17].contains(&n) {
                assert_eq!(stopped_accounts(&file, "issuer", main).unwrap(), expected);
            }
            let wid = Uuid::new_v4();
            let subject = n.to_string();
            db.execute(
                "INSERT INTO accounts VALUES('issuer',?,?)",
                [subject.clone(), wid.to_string()],
            )
            .unwrap();
            expected.insert(wid, workspace_key("issuer", &subject).unwrap());
        }
        db.execute_batch("UPDATE accounts SET issuer='changed' WHERE subject='0'")
            .unwrap();
        assert_eq!(
            stopped_accounts(&file, "issuer", main),
            Err(Failure::Isolation)
        );
    }
}

#[cfg(test)]
#[test]
fn confirmed_retirements_are_validated_and_sorted_without_touching_the_candidate() {
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let data = tmp.path().join("data");
    let trash = data.join("deleted-workspaces");
    files::directory(&data).unwrap();
    assert!(retain_retirements(&data, "issuer").unwrap().is_empty());
    files::directory(&trash).unwrap();
    for (subject, state) in [
        ("乙", "confirmed"),
        ("Z", "confirmed"),
        ("a", "confirmed"),
        ("hold", "unknown"),
        ("pending", "prepared"),
    ] {
        let key = workspace_key("issuer", subject).unwrap();
        if state == "confirmed" {
            files::directory(&trash.join(&key)).unwrap();
        }
        files::save(
            &trash.join(format!("{key}.json")),
            &json!({"key":key,"subject":subject,"state":state}),
        )
        .unwrap();
    }
    let actual = retain_retirements(&data, "issuer").unwrap();
    assert_eq!(json!(actual), json!(["Z", "a", "乙"]));
    assert!(retain_retirements(&data, "another-issuer").is_err());
    let key = workspace_key("issuer", "a").unwrap();
    files::save(
        &trash.join(format!("{key}.json")),
        &json!({"key":key,"subject":"other","state":"confirmed"}),
    )
    .unwrap();
    assert_eq!(retain_retirements(&data, "issuer"), Err(Failure::Isolation));
}

#[cfg(all(test, windows))]
mod handback;
