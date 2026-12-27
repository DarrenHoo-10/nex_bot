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
fn intent(p: &Path, id: &str) -> Result<bool> {
    let value: Value = files::json(p)?;
    if value["key"].as_str() != Some(id) {
        return Err(Failure::Isolation);
    }
    match value["state"].as_str() {
        Some("unknown" | "prepared") => Ok(false),
        Some("confirmed") if value["subject"].as_str().is_some_and(|s| !s.is_empty()) => Ok(true),
        _ => Err(Failure::Isolation),
    }
}
pub(super) fn check_accounts(data: &Path) -> Result<()> {
    let live = data.join("account-workspaces");
    let trash = data.join("deleted-workspaces");
    for name in entries(&live)? {
        if !valid_hash(&name) || !real_dir(&live.join(name))? {
            return Err(Failure::Isolation);
        }
    }
    if real_dir(&trash)? {
        for file in entries(&trash)? {
            if let Some(id) = file.strip_suffix(".json") {
                if !valid_hash(id) {
                    return Err(Failure::Isolation);
                }
                let confirmed = intent(&trash.join(&file), id)?;
                if confirmed == real_dir(&live.join(id))?
                    || (!confirmed && real_dir(&trash.join(id))?)
                {
                    return Err(Failure::Isolation);
                }
            } else if !valid_hash(&file)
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
    files::private(parent, true)?;
    if regular(dst)? && files::hash(src)? == files::hash(dst)? {
        return Ok(());
    }
    let stage = parent.join(Uuid::new_v4().to_string());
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

pub(super) fn original(data: &Path) -> Result<()> {
    for name in ["core.db", "runtime.db"] {
        let db = data.join(name);
        backup::checkpoint(&db)?;
        for suffix in ["-wal", "-shm"] {
            let path = data.join(format!("{name}{suffix}"));
            if regular(&path)? {
                files::private(&path, false)?;
                fs::remove_file(path).map_err(|_| Failure::Disk)?;
            }
        }
        check_db(&db)?;
    }
    files::sync_dir(data)
}
fn publish_intents(candidate: &Path, data: &Path, issuer: &str) -> Result<()> {
    let intents = candidate.join("deleted-workspaces");
    if !real_dir(&intents)? {
        return Ok(());
    }
    let live = data.join("account-workspaces");
    let trash = data.join("deleted-workspaces");
    if !real_dir(&live)? {
        return Err(Failure::Isolation);
    }
    if !real_dir(&trash)? {
        files::directory(&trash)?;
        match_owner(data, &trash)?;
    }
    for name in entries(&intents)? {
        let id = name
            .strip_suffix(".json")
            .filter(|v| valid_hash(v))
            .ok_or(Failure::Isolation)?;
        let confirmed = intent(&intents.join(&name), id)?;
        if confirmed {
            let marker: Value = files::json(&intents.join(&name))?;
            let subject = marker["subject"].as_str().ok_or(Failure::Isolation)?;
            let subject_key =
                digest(&serde_json::to_vec(&(issuer, subject)).map_err(|_| Failure::Isolation)?);
            let core = Connection::open_with_flags(
                candidate.join("core.db"),
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )
            .map_err(|_| Failure::Restore)?;
            if subject_key!=id || !core.query_row("SELECT EXISTS(SELECT 1 FROM deleted_subjects WHERE issuer=? AND subject=?)",[issuer,subject],|r|r.get::<_,bool>(0)).map_err(|_|Failure::Isolation)?{
                return Err(Failure::Isolation);
            }
        }
        let marker = trash.join(&name);
        if regular(&marker)? && intent(&marker, id)? && !confirmed {
            return Err(Failure::Isolation);
        }
        let src = live.join(id);
        let dest = trash.join(id);
        let exists = real_dir(&src)?;
        let moved = real_dir(&dest)?;
        if exists == moved || moved && !confirmed {
            return Err(Failure::Isolation);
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
    for suffix in ["-journal", "-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        if regular(Path::new(&name))? {
            return Err(Failure::Restore);
        }
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| Failure::Restore)?;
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

pub(super) fn publish_candidate(candidate: &Path, data: &Path, issuer: &str) -> Result<()> {
    files::private(data, true)?;
    files::private(candidate, true)?;
    for name in ["core.db", "runtime.db"] {
        check_db(&candidate.join(name))?;
        files::private(&data.join(name), false)?;
    }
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
                files::private(&path, false)?;
                fs::remove_file(path).map_err(|_| Failure::Disk)?;
            }
        }
        files::sync_dir(data)?;
        let hash = files::hash(&candidate.join(name))?;
        if published.get(name) != Some(&hash) || files::hash(&data.join(name))? != hash {
            publish(&candidate.join(name), &data.join(name), &data.join(name))?;
            if files::hash(&data.join(name))? != hash {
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
        if files::hash(&data.join(journal))? != hash {
            return Err(Failure::Restore);
        }
        published.insert(journal.into(), hash);
        files::save(&progress, &published)?;
    }
    publish_intents(candidate, data, issuer)?;
    check_accounts(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn non_workspace_entries_and_reversed_deletion_markers_block_boot() {
        let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let data = root.path();
        let live = data.join("account-workspaces");
        let trash = data.join("deleted-workspaces");
        files::directory(&live).unwrap();
        files::directory(&trash).unwrap();
        let id = digest(b"legacy");
        files::directory(&live.join(&id)).unwrap();
        files::save(&live.join("temporary"), &false).unwrap();
        assert!(check_accounts(data).is_err());
        fs::remove_file(live.join("temporary")).unwrap();
        let marker = trash.join(format!("{id}.json"));
        files::save(&marker, &json!({"key":id,"state":"unknown"})).unwrap();
        check_accounts(data).unwrap();
        files::save(
            &marker,
            &json!({"key":id,"state":"confirmed","subject":"test"}),
        )
        .unwrap();
        assert!(check_accounts(data).is_err());
        fs::rename(live.join(&id), trash.join(&id)).unwrap();
        check_accounts(data).unwrap();
        files::save(&marker, &json!({"key":id,"state":"unknown"})).unwrap();
        assert!(check_accounts(data).is_err());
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
}
