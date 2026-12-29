//! Never open a live user WAL as the controller. Only a separate process
//! running as the installed GUI user touches SQLite's writable side files.
//! Closed inputs are read with immutable=1, even for read-only checks.
use super::*;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{fs, process::ExitCode};

#[derive(Serialize, Deserialize)]
pub(crate) enum Query {
    Owner(String),
    EnrolledOwner {
        issuer: String,
        wid: Uuid,
        armed: bool,
    },
    Activity(String),
    Canary,
    Deleted(String),
    Checkpoint,
    Copy,
    Trash,
    Cut(Uuid),
    Audit,
    Empty,
    Held,
    Enrollment(String),
    #[cfg(unix)]
    ReturnAccess,
}

pub(crate) fn immutable(path: &Path) -> Result<Connection> {
    for suffix in ["-wal", "-journal"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        if !matches!(Path::new(&p).symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
        {
            return Err(Failure::SingleWriter);
        }
    }
    if !path.is_absolute() || !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(Failure::Permission);
    }
    let raw = path.to_str().ok_or(Failure::Permission)?;
    #[cfg(windows)]
    let raw = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let name = raw
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23");
    #[cfg(windows)]
    let name = format!("/{}", name.replace('\\', "/"));
    query_only(Connection::open_with_flags(
        format!("file:{name}?mode=ro&immutable=1"),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    ))
}

fn query_only(result: rusqlite::Result<Connection>) -> Result<Connection> {
    let db = result.map_err(|_| Failure::Restore)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")
        .map_err(|_| Failure::Restore)?;
    Ok(db)
}

pub(crate) fn local(path: &Path) -> Result<bool> {
    let m = path.symlink_metadata().map_err(|_| Failure::Permission)?;
    if !m.is_file() || !path.is_absolute() {
        return Err(Failure::Permission);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = nix::unistd::geteuid().as_raw();
        if m.uid() != uid {
            if uid == 0 && m.uid() == 501 {
                return Ok(false);
            }
            return Err(Failure::Permission);
        }
    }
    Ok(true)
}

pub(crate) fn online(path: &Path) -> Result<Connection> {
    if !local(path)? {
        return Err(Failure::Permission);
    }
    query_only(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    ))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Activity {
    pub key: String,
    pub public: String,
    pub tasks: u64,
    pub outbox: u64,
    pub unknown: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CanaryCounts {
    pub native: u64,
    pub local: u64,
    pub other: u64,
    pub resources: u64,
    pub logins: u64,
}

fn canary_counts(db: &Connection) -> Result<CanaryCounts> {
    db.query_row(
        "WITH live AS (SELECT protocol FROM user_sessions WHERE revoked_at IS NULL AND expires_at>?1)
         SELECT (SELECT count(*) FROM live WHERE protocol='native-v1'),
                (SELECT count(*) FROM live WHERE protocol='local'),
                (SELECT count(*) FROM live WHERE protocol NOT IN ('native-v1','local')),
                (SELECT count(*) FROM login_transactions WHERE status='pending' AND expires_at>?1),
                (SELECT count(*) FROM devices WHERE revoked_at IS NULL)
                + (SELECT count(*) FROM agent_jobs) + (SELECT count(*) FROM agent_messages)
                + (SELECT count(*) FROM agent_routines WHERE deleted_at IS NULL)
                + (SELECT count(*) FROM cli_agent_sessions) + (SELECT count(*) FROM cli_agent_outbox)
                + (SELECT count(*) FROM personal_connectors) + (SELECT count(*) FROM personal_connector_monitors)
                + (SELECT count(*) FROM personal_connector_deliveries) + (SELECT count(*) FROM external_bots)
                + (SELECT count(*) FROM personal_feishu_apps) + (SELECT count(*) FROM personal_wecom_apps)
                + (SELECT count(*) FROM pending_attachment_uploads) + (SELECT count(*) FROM pending_attachment_deletions)
         FROM workspaces w JOIN users u ON u.id=w.owner_user_id
         JOIN memberships m ON m.workspace_id=w.id AND m.user_id=u.id
         WHERE w.id='personal' AND u.id='local-owner' AND u.status='active' AND m.status='active'
         AND (SELECT count(*) FROM external_identities WHERE status='active' AND revoked_at IS NULL)=1",
        [now()], |row| Ok(CanaryCounts {
            native: row.get(0)?, local: row.get(1)?, other: row.get(2)?,
            logins: row.get(3)?, resources: row.get(4)?,
        }),
    ).map_err(|_| Failure::NodeActivityUnavailable)
}

fn execute(path: &Path, query: Query, closed: bool) -> Result<Value> {
    let canary = matches!(query, Query::Canary);
    let query = if canary {
        Query::Activity(core_domain::site::config::ISSUER.into())
    } else {
        query
    };
    let activity = matches!(&query, Query::Activity(_));
    let enrollment = match &query {
        Query::EnrolledOwner { wid, armed, .. } => Some((*wid, *armed)),
        _ => None,
    };
    if activity && (closed || !path.ends_with("core.db")) {
        return Err(Failure::Usage);
    }
    if matches!(query, Query::Checkpoint) {
        backup::checkpoint(path)?;
        return Ok(Value::Null);
    }
    if matches!(query, Query::Trash) {
        let parent = path.parent().ok_or(Failure::Permission)?;
        files::directory(&parent.join("deleted-workspaces"))?;
        return Ok(Value::Null);
    }
    if let Query::Cut(cut) = query {
        let legacy = path
            .parent()
            .filter(|dir| dir.ends_with("legacy"))
            .ok_or(Failure::Permission)?;
        let cuts = legacy.join("cuts");
        let batch = cuts.join(cut.to_string());
        #[cfg(unix)]
        target::check_legacy_socket(&batch)?;
        files::directory(&cuts)?;
        files::directory(&batch)?;
        files::directory(&batch.join("keys"))?;
        return Ok(Value::Null);
    }
    let db = if closed {
        immutable(path)?
    } else {
        online(path)?
    };
    match query {
        Query::Audit => {
            let connected = db
                .query_row("SELECT connected FROM identity_provider LIMIT 1", [], |r| {
                    r.get::<_, bool>(0)
                })
                .ok();
            let valid = db
                .query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .is_ok_and(|v| v == "ok");
            Ok(json!([connected, valid]))
        }
        Query::Empty => Ok(json!(empty_store(&db)?)),
        Query::Enrollment(issuer) => {
            if !path.ends_with("legacy-directory.db") {
                return Err(Failure::Isolation);
            }
            let tx = db.unchecked_transaction().map_err(|_| Failure::Isolation)?;
            let mut stmt = tx
                .prepare("SELECT wid,key,subject FROM enrollment")
                .map_err(|_| Failure::Isolation)?;
            let mut accounts = Accounts::new();
            for row in stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(|_| Failure::Isolation)?
            {
                let (id, key, subject) = row.map_err(|_| Failure::Isolation)?;
                let wid = Uuid::parse_str(&id).map_err(|_| Failure::Isolation)?;
                if wid.is_nil()
                    || wid.to_string() != id
                    || subject.is_empty()
                    || digest(
                        &serde_json::to_vec(&(&issuer, &subject))
                            .map_err(|_| Failure::Isolation)?,
                    ) != key
                    || accounts.insert(wid, key).is_some()
                {
                    return Err(Failure::Isolation);
                }
            }
            let mut stmt = tx
                .prepare("SELECT wid,held FROM quarantine")
                .map_err(|_| Failure::Isolation)?;
            let mut holds = std::collections::BTreeMap::new();
            for row in stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                .map_err(|_| Failure::Isolation)?
            {
                let (id, value) = row.map_err(|_| Failure::Isolation)?;
                let wid = Uuid::parse_str(&id).map_err(|_| Failure::Isolation)?;
                if wid.to_string() != id || !matches!(value, 0 | 1) {
                    return Err(Failure::Isolation);
                }
                *holds.entry(wid).or_insert(false) |= value == 1;
            }
            Ok(json!((accounts, holds)))
        }
        Query::Held => {
            let mut statement = db
                .prepare("SELECT DISTINCT wid FROM quarantine WHERE held=1")
                .map_err(|_| Failure::Isolation)?;
            let rows = statement
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|_| Failure::Isolation)?;
            let mut ids = BTreeSet::new();
            for row in rows {
                ids.insert(
                    Uuid::parse_str(&row.map_err(|_| Failure::Isolation)?)
                        .map_err(|_| Failure::Isolation)?,
                );
            }
            Ok(json!(ids))
        }
        Query::Owner(issuer) | Query::EnrolledOwner { issuer, .. } | Query::Activity(issuer) => {
            // Pin the owner and live counters to one read-only SQLite snapshot.
            let tx = db.unchecked_transaction().map_err(|_| Failure::Health)?;
            let db = &tx;
            let unused: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM identity_provider WHERE connected=0)
                    AND NOT EXISTS(SELECT 1 FROM identity_provider WHERE connected IS NOT 0)
                    AND NOT EXISTS(SELECT 1 FROM external_identities)",
                    [],
                    |r| r.get(0),
                )
                .map_err(|_| Failure::Isolation)?;
            if unused && !activity && empty_store(db)? {
                if let Some((wid, armed)) = enrollment {
                    // Legacy-only writes the real wid before the first login and
                    // has no local session. Ordinary Node seeds its local row
                    // only once takeover is possible. Check in this snapshot.
                    let valid:bool=db.query_row(
                        "SELECT (SELECT count(*) FROM workspaces WHERE id='personal'
                            AND owner_user_id='local-owner' AND core_id=?1)=1
                           AND (SELECT count(*) FROM identity_provider WHERE base_url=?2
                            AND connected=0 AND external_identity_id IS NULL)=1
                           AND NOT EXISTS (SELECT 1 FROM user_sessions WHERE NOT ?3
                            OR external_identity_id IS NOT NULL OR upstream_session_ref IS NOT NULL)",
                        rusqlite::params![wid.to_string(),issuer,armed], |r|r.get(0)
                    ).map_err(|_|Failure::Isolation)?;
                    if !valid {
                        return Err(Failure::Isolation);
                    }
                }
                return Ok(Value::Null);
            }
            let mut q=db.prepare("SELECT e.subject,w.core_id FROM identity_provider p
                JOIN external_identities e ON p.external_identity_id=e.id AND p.base_url=e.issuer
                JOIN workspaces w ON w.owner_user_id=e.user_id WHERE p.connected=1 AND e.status='active'
                AND e.revoked_at IS NULL AND e.issuer=? AND w.status='active' AND w.id='personal'")
                .map_err(|_|Failure::Isolation)?;
            let mut rows = q
                .query_map([&issuer], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(|_| Failure::Isolation)?;
            let (subject, public) = rows
                .next()
                .ok_or(Failure::Isolation)?
                .map_err(|_| Failure::Isolation)?;
            if rows.next().is_some() || subject.is_empty() || public.is_empty() {
                return Err(Failure::Isolation);
            }
            let key =
                digest(&serde_json::to_vec(&(&issuer, subject)).map_err(|_| Failure::Isolation)?);
            if !activity {
                return Ok(json!([key, public]));
            }
            // Old, settled device history is not an outstanding task. Count unresolved
            // workflow starts as in switch::postgres::status, not historical receipts.
            let (tasks, outbox, unknown) = db.query_row(
                "SELECT (SELECT count(*) FROM tasks WHERE status IN ('queued','running','cancelling')),
                        (SELECT count(*) FROM outbox_events WHERE status IN ('pending','processing')),
                        (SELECT count(*) FROM tasks WHERE status='needs_reconciliation')",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).map_err(|_| Failure::Health)?;
            let runtime = path.with_file_name("runtime.db");
            files::live_database(&runtime)?;
            online(&runtime)?
                .query_row(
                    "SELECT 1 FROM sqlite_schema WHERE type='table' LIMIT 1",
                    [],
                    |_| Ok(()),
                )
                .map_err(|_| Failure::Health)?;
            let sample = Activity {
                key,
                public,
                tasks,
                outbox,
                unknown,
            };
            if canary {
                return Ok(json!([sample, canary_counts(db)?]));
            }
            Ok(json!(sample))
        }
        Query::Deleted(issuer) => {
            let mut q = db
                .prepare("SELECT subject FROM deleted_subjects WHERE issuer=?")
                .map_err(|_| Failure::Restore)?;
            let rows = q
                .query_map([&issuer], |r| r.get::<_, String>(0))
                .map_err(|_| Failure::Restore)?;
            let mut keys = BTreeSet::new();
            for subject in rows {
                keys.insert(digest(
                    &serde_json::to_vec(&(&issuer, subject.map_err(|_| Failure::Restore)?))
                        .map_err(|_| Failure::Restore)?,
                ));
            }
            Ok(json!(keys))
        }
        _ => Err(Failure::Usage),
    }
}

pub(crate) fn query<T: serde::de::DeserializeOwned>(
    path: &Path,
    task: Query,
    closed: bool,
) -> Result<T> {
    files::live_database(path)?;
    let result = if closed || local(path)? {
        execute(path, task, closed)?
    } else {
        delegated(path, task, None)?
    };
    serde_json::from_value(result).map_err(|_| Failure::Restore)
}

#[cfg(any(unix, test))]
mod identity;

pub(crate) fn delegated(path: &Path, query: Query, to: Option<&Path>) -> Result<Value> {
    use std::io::{Read, Write};
    #[cfg(not(target_os = "macos"))]
    use std::process::Command;
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    let output = match to {
        Some(dst) => Stdio::from(files::create(dst)?),
        None => Stdio::piped(),
    };
    let cmd = std::env::current_exe().map_err(|_| Failure::Process)?;
    #[cfg(target_os = "macos")]
    let mut worker = identity::bootstrap(&cmd);
    #[cfg(not(target_os = "macos"))]
    let mut worker = {
        let mut worker = Command::new(cmd);
        worker.args(["site", "node-sqlite"]);
        worker
    };
    let mut child = worker
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(output)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Failure::Process)?;
    let mut stdin = child.stdin.take().ok_or(Failure::Process)?;
    let mut stdout = child.stdout.take();
    let data = serde_json::to_vec(&(path, query)).map_err(|_| Failure::Process)?;
    let drain = std::thread::spawn(move || -> Result<Vec<u8>> {
        stdin.write_all(&data).map_err(|_| Failure::Process)?;
        drop(stdin);
        let mut answer = Vec::new();
        if let Some(stream) = stdout.take() {
            stream
                .take(16 * 1024 * 1024)
                .read_to_end(&mut answer)
                .map_err(|_| Failure::Process)?;
        }
        Ok(answer)
    });
    let end = Instant::now() + Duration::from_secs(if to.is_some() { 320 } else { 20 });
    loop {
        match child.try_wait() {
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(10)),
            Ok(Some(status)) if status.success() => break,
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::Process);
            }
        }
    }
    let bytes = drain.join().map_err(|_| Failure::Process)??;
    if let Some(dst) = to {
        let f = fs::OpenOptions::new()
            .write(true)
            .open(dst)
            .map_err(|_| Failure::Disk)?;
        files::full_sync(&f).map_err(|_| Failure::Disk)?;
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).map_err(|_| Failure::Process)
}

pub(crate) fn worker() -> ExitCode {
    if worker_impl().is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(20)
    }
}

#[cfg(not(unix))]
fn worker_impl() -> Result<()> {
    Err(Failure::Permission)
}

#[cfg(unix)]
fn worker_impl() -> Result<()> {
    use std::io::Read;
    identity::enter()?;
    let (path, query): (std::path::PathBuf, Query) =
        serde_json::from_reader(std::io::stdin().lock().take(65536)).map_err(|_| Failure::Usage)?;
    // Grade the same fixed paths with the unprivileged service identity.
    // No caller path is opened, no file (including a challenge) is created.
    if matches!(query, Query::ReturnAccess) {
        use nix::unistd::{AccessFlags, access};
        if ![mode::PRODUCTION, mode::DRILL]
            .iter()
            .any(|base| path == Path::new(base))
        {
            return Err(Failure::Permission);
        }
        let permits = path.join("permits");
        let socket = path.join("legacy");
        access(&permits, AccessFlags::X_OK).map_err(|_| Failure::Permission)?;
        let read_only = |file: &Path| match access(file, AccessFlags::W_OK) {
            Err(nix::errno::Errno::EACCES | nix::errno::Errno::EROFS) => Ok(()),
            _ => Err(Failure::Permission),
        };
        read_only(&permits)?;
        read_only(&path)?;
        access(&socket, AccessFlags::X_OK | AccessFlags::W_OK).map_err(|_| Failure::Permission)?;
        let marker = permits.join("node-return.json");
        if marker.try_exists().map_err(|_| Failure::Permission)? {
            access(&marker, AccessFlags::R_OK).map_err(|_| Failure::Permission)?;
            read_only(&marker)?;
        }
        serde_json::to_writer(std::io::stdout().lock(), &true).map_err(|_| Failure::Process)?;
        return Ok(());
    }
    if !local(&path)?
        || !matches!(
            path.file_name().and_then(|v| v.to_str()),
            Some("core.db" | "runtime.db" | "legacy-directory.db" | "config.json")
        )
    {
        return Err(Failure::Permission);
    }
    files::live_database(&path)?;
    if matches!(query, Query::Copy) {
        // The child gets a write-only descriptor, never the controller path.
        let tmp = files::Temporary::dir(if cfg!(target_os = "macos") {
            Path::new("/private/tmp")
        } else {
            Path::new("/tmp")
        })?;
        let copy = tmp.path().join("backup.db");
        backup::copy_database(&path, &copy, false)?;
        let mut src = fs::File::open(copy).map_err(|_| Failure::Disk)?;
        std::io::copy(&mut src, &mut std::io::stdout().lock()).map_err(|_| Failure::Disk)?;
    } else {
        let data = execute(&path, query, false)?;
        serde_json::to_writer(std::io::stdout().lock(), &data).map_err(|_| Failure::Process)?;
    }
    Ok(())
}

// Never infer an empty workspace from a missing table or a single flag.
// Any unrecognized populated business table keeps the directory blocked.
pub(crate) fn empty_store(db: &Connection) -> Result<bool> {
    let mut names = db
        .prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT GLOB 'sqlite_*'")
        .map_err(|_| Failure::Isolation)?;
    for row in names
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|_| Failure::Isolation)?
    {
        let name = row.map_err(|_| Failure::Isolation)?;
        if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(Failure::Isolation);
        }
        let populated: bool = db
            .query_row(
                &format!(r#"SELECT EXISTS(SELECT 1 FROM "{name}")"#),
                [],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Isolation)?;
        if !populated {
            continue;
        }
        // PersonalStore creates these defaults before the first login.
        // Never infer the absence of user data from a table name alone.
        let seed = match name.as_str() {
            "schema_migrations" => continue,
            "legacy_nonces" => "length(nonce)>0 AND length(request_id)>0 AND deadline>0",
            "legacy_grants" => {
                "length(id)>0 AND length(request_hash)>0 AND session_id='' AND pending_hash='' AND reply IS NULL AND until_ms=0"
            }
            "identity_provider" => "connected=0 AND external_identity_id IS NULL",
            "users" => {
                "id='local-owner' AND display_name='Owner' AND status='active' AND version=1 AND email IS NULL AND nickname IS NULL"
            }
            "workspaces" => {
                "id='personal' AND owner_user_id='local-owner' AND status='active' AND name='Personal' AND version=1"
            }
            "memberships" => {
                "workspace_id='personal' AND user_id='local-owner' AND status='active'"
            }
            "user_sessions" => {
                "id='desktop-owner' AND workspace_id='personal' AND user_id='local-owner' AND protocol='local' AND revocation_mode='local'"
            }
            "sync_state" => "id=1 AND privacy_epoch=0",
            "sync_events" => "kind='state'",
            "agent_bootstrap" => "id=1 AND completed_at>0",
            "library_settings" => "id=1 AND initialized=0 AND compose_enabled=0 AND version=0",
            "group_defaults" => "id=1 AND rules='{}' AND version=1",
            "matter_sorting" => "id=1 AND since>0 AND failures=0 AND next_at=0 AND done_at IS NULL",
            "memory_privacy_maintenance" => "id=1 AND active=0",
            "workspace_memory_settings" => "id=1 AND enabled=0 AND version=0",
            _ if empty_fts_shadow(db, &name)? => continue,
            _ => return Ok(false),
        };
        let clean: bool = db
            .query_row(
                &format!(r#"SELECT NOT EXISTS(SELECT 1 FROM "{name}" WHERE ({seed}) IS NOT TRUE)"#),
                [],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Isolation)?;
        if !clean {
            return Ok(false);
        }
    }
    Ok(true)
}

// Empty FTS5 indexes still have bookkeeping rows. Do not trust a suffix:
// the shadow must belong to a known, empty virtual table.
fn empty_fts_shadow(db: &Connection, name: &str) -> Result<bool> {
    let Some(table) = name
        .strip_suffix("_data")
        .or_else(|| name.strip_suffix("_config"))
    else {
        return Ok(false);
    };
    if !matches!(
        table,
        "memory_search"
            | "assistant_memory_search"
            | "conversation_episode_search"
            | "workspace_memory_search"
            | "document_chunk_search"
    ) {
        return Ok(false);
    }
    db.query_row(&format!(r#"SELECT
        EXISTS(SELECT 1 FROM pragma_table_list WHERE schema='main' AND name=?1 AND type='shadow')
        AND EXISTS(SELECT 1 FROM pragma_table_list WHERE schema='main' AND name=?2 AND type='virtual')
        AND NOT EXISTS(SELECT 1 FROM main."{table}")"#),[name,table],|r| r.get(0))
        .map_err(|_|Failure::Isolation)
}

#[cfg(all(test, unix))]
#[test]
fn cut_worker_checks_socket_before_creating_any_directories() {
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let base = tmp.path().join("x".repeat(104));
    let legacy = base.join("legacy");
    files::directory(&base).unwrap();
    files::directory(&legacy).unwrap();
    assert_eq!(
        execute(
            &legacy.join("config.json"),
            Query::Cut(Uuid::new_v4()),
            false
        ),
        Err(Failure::InvalidConfig)
    );
    assert!(!legacy.join("cuts").exists());
}
