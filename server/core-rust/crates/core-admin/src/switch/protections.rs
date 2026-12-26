//! Resolve frames only after both writers have stopped. A local intent is
//! sufficient to hide an object, never sufficient to declare it deleted.
use super::*;
use core_store::domains::identity::protection::{Action, ProtectionLog, Tail, scan};
use rusqlite::{Connection, params};
use std::{
    fs::{self, File, OpenOptions},
    path::PathBuf,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProtectionDir {
    pub dir: PathBuf,
    pub user: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProtectionDirs {
    pub edge: ProtectionDir,
    pub workspace: ProtectionDir,
}

pub(crate) fn valid_user(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name != "root"
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

impl ProtectionDirs {
    pub fn validate(&self) -> Result<()> {
        if !self.edge.dir.is_absolute()
            || !self.workspace.dir.is_absolute()
            || self.edge.dir == self.workspace.dir
            || !valid_user(&self.edge.user)
            || !valid_user(&self.workspace.user)
            || self.edge.user == self.workspace.user
        {
            return Err(Failure::InvalidConfig);
        }
        Ok(())
    }

    pub fn entry(&self, workspace: Option<Uuid>) -> &ProtectionDir {
        if workspace.is_none() {
            &self.edge
        } else {
            &self.workspace
        }
    }

    pub fn path(&self, cut_id: Uuid, workspace: Option<Uuid>) -> PathBuf {
        ProtectionLog::path(&self.entry(workspace).dir, cut_id, workspace)
    }

    fn distinct_dirs(&self) -> Result<()> {
        self.validate()?;
        files::private(&self.edge.dir, true)?;
        files::private(&self.workspace.dir, true)?;
        let edge = fs::canonicalize(&self.edge.dir).map_err(|_| Failure::Permission)?;
        let work = fs::canonicalize(&self.workspace.dir).map_err(|_| Failure::Permission)?;
        if edge == work {
            return Err(Failure::Permission);
        }
        Ok(())
    }
}

#[cfg(unix)]
fn is_root() -> bool {
    nix::unistd::geteuid().as_raw() == 0
}

#[cfg(unix)]
type UnixOwner = (u32, u32);

#[cfg(unix)]
fn lookup_user(name: &str) -> Result<UnixOwner> {
    let user = nix::unistd::User::from_name(name)
        .map_err(|_| Failure::Permission)?
        .ok_or(Failure::Permission)?;
    let uid = user.uid.as_raw();
    let gid = user.gid.as_raw();
    if uid == 0 {
        return Err(Failure::Permission);
    }
    Ok((uid, gid))
}

#[cfg(unix)]
fn resolve_owners(dirs: &ProtectionDirs) -> Result<Option<(UnixOwner, UnixOwner)>> {
    if !is_root() {
        return Ok(None);
    }
    let edge = lookup_user(&dirs.edge.user)?;
    let work = lookup_user(&dirs.workspace.user)?;
    if edge.0 == work.0 {
        return Err(Failure::Permission);
    }
    Ok(Some((edge, work)))
}

#[cfg(unix)]
fn verify_dir_owner(dir: &Path, uid: u32) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::symlink_metadata(dir).map_err(|_| Failure::Permission)?;
    if !m.is_dir() || m.mode() & 0o077 != 0 || m.uid() != uid {
        return Err(Failure::Permission);
    }
    Ok(())
}

#[cfg(unix)]
fn hand_over(dir: &Path, path: &Path, owner: UnixOwner) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| Failure::Permission)?;
    let m = file.metadata().map_err(|_| Failure::Permission)?;
    if !m.is_file()
        || m.nlink() != 1
        || m.mode() & 0o077 != 0
        || (m.uid() != 0 && m.uid() != owner.0)
    {
        return Err(Failure::Permission);
    }
    fchown(&file, Some(owner.0), Some(owner.1)).map_err(|_| Failure::Permission)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|_| Failure::Permission)?;
    files::full_sync(&file).map_err(|_| Failure::Disk)?;
    files::sync_dir(dir)
}

fn open_readonly(path: &Path, expected_uid: Option<u32>) -> Result<File> {
    files::private(path, false).map_err(|_| Failure::Ledger)?;
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path).map_err(|_| Failure::Ledger)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata().map_err(|_| Failure::Ledger)?;
        if !m.is_file()
            || m.nlink() != 1
            || m.mode() & 0o077 != 0
            || expected_uid.is_some_and(|uid| m.uid() != uid)
        {
            return Err(Failure::Ledger);
        }
    }
    #[cfg(not(unix))]
    let _ = expected_uid;
    file.try_lock().map_err(|_| Failure::Locked)?;
    Ok(file)
}

pub(crate) fn prepare(dirs: &ProtectionDirs, s: &State) -> Result<()> {
    dirs.distinct_dirs()?;
    #[cfg(unix)]
    let owners = resolve_owners(dirs)?;
    #[cfg(unix)]
    if let Some(((edge_uid, _), (work_uid, _))) = owners {
        verify_dir_owner(&dirs.edge.dir, edge_uid)?;
        verify_dir_owner(&dirs.workspace.dir, work_uid)?;
    }
    {
        let _edge =
            ProtectionLog::open(&dirs.edge.dir, s.cut_id, s.edge).map_err(|_| Failure::Ledger)?;
    }
    {
        let _work = ProtectionLog::open_workspace(&dirs.workspace.dir, s.cut_id, s.wid)
            .map_err(|_| Failure::Ledger)?;
    }
    #[cfg(unix)]
    if let Some((edge_owner, work_owner)) = owners {
        hand_over(&dirs.edge.dir, &dirs.path(s.cut_id, None), edge_owner)?;
        hand_over(
            &dirs.workspace.dir,
            &dirs.path(s.cut_id, Some(s.wid)),
            work_owner,
        )?;
    }
    Ok(())
}

pub(crate) fn replay(
    dirs: &ProtectionDirs,
    s: &mut State,
    db: &mut Connection,
    seals: Option<&postgres::ScopedSeals>,
    primary: bool,
) -> Result<()> {
    use core_domain::CoreError;
    dirs.distinct_dirs()?;
    if matches!(s.hold_recovery, Some(HoldRecovery::PgVerified)) && seals.is_none() {
        return Err(Failure::Postgres);
    }
    #[cfg(unix)]
    let owners = resolve_owners(dirs)?;
    for workspace in [None, Some(s.wid)] {
        let entry = dirs.entry(workspace);
        #[cfg(unix)]
        let expected_uid = owners.map(|(e, w)| if workspace.is_none() { e.0 } else { w.0 });
        #[cfg(not(unix))]
        let expected_uid = None;
        #[cfg(unix)]
        if let Some(uid) = expected_uid {
            verify_dir_owner(&entry.dir, uid)?;
        }
        let path = ProtectionLog::path(&entry.dir, s.cut_id, workspace);
        let wid = workspace.unwrap_or(s.edge);
        let opened = open_readonly(&path, expected_uid);
        let mut damaged = false;
        let mut incomplete_tail = false;
        match opened {
            Ok(mut file) => {
                let scanned = scan(&mut file, s.cut_id, |record| {
                    if record.action.edge() != workspace.is_none()
                        || record.wid.is_some_and(|id| id != wid)
                        || workspace.is_some() && record.wid.is_none()
                    {
                        return Err(CoreError::Invalid);
                    }
                    let status = match (record.operation_id.as_ref(), seals) {
                        (None, _) => "legacy",
                        (_, None) => "pending",
                        (_, Some(set)) if set.contains(workspace, &record.event_id) => "committed",
                        _ => "aborted",
                    };
                    let tx = db.transaction().map_err(|_| CoreError::Busy)?;
                    tx.execute(
                        "INSERT INTO cut_protection VALUES(?,?,?,?,?,?,?,?)
                        ON CONFLICT(event_id) DO UPDATE SET state=excluded.state WHERE cut_protection.state='pending'",
                        params![
                            record.event_id,
                            s.cut_id.to_string(),
                            wid.to_string(),
                            record.operation_id,
                            record.action.name(),
                            record.object,
                            record.version,
                            status
                        ],
                    )
                    .map_err(|_| CoreError::Busy)?;
                    // Replaying a failed prepare may improve pending to a definitive
                    // outcome. Never downgrade a known outcome when PG goes offline.
                    let state: String = tx
                        .query_row(
                            "SELECT state FROM cut_protection WHERE event_id=?",
                            [&record.event_id],
                            |r| r.get(0),
                        )
                        .map_err(|_| CoreError::Busy)?;
                    if state == "aborted" {
                        tx.execute(
                            "DELETE FROM cut_denied WHERE event_id=?",
                            [&record.event_id],
                        )
                        .map_err(|_| CoreError::Busy)?;
                    } else {
                        let action = match record.action {
                            Action::SessionReplacement => Action::Session,
                            Action::Deleted if state == "pending" => Action::Isolate,
                            other => other,
                        };
                        if primary && action == Action::Session && state != "pending" {
                            tx.execute(
                                "UPDATE user_sessions SET revoked_at=?1,version=version+1
                                WHERE token_hash=?2 AND revoked_at IS NULL",
                                params![now(), record.object],
                            )
                            .map_err(|_| CoreError::Busy)?;
                        }
                        tx.execute(
                            "INSERT OR REPLACE INTO cut_denied VALUES(?,?,?,?)",
                            params![
                                record.event_id,
                                action.name(),
                                record.object,
                                record.version
                            ],
                        )
                        .map_err(|_| CoreError::Busy)?;
                    }
                    tx.commit().map_err(|_| CoreError::Busy)
                });
                match scanned {
                    Ok(Tail::Complete) => {}
                    Ok(Tail::Incomplete(_)) => incomplete_tail = true,
                    Err(_) if s.hold_recovery.is_some() => damaged = true,
                    Err(_) => return Err(Failure::Ledger),
                }
            }
            Err(Failure::Locked) => return Err(Failure::Locked),
            Err(_) if s.hold_recovery.is_some() => damaged = true,
            Err(_) => return Err(Failure::Ledger),
        }

        let pause_scope = |s: &mut State| {
            if workspace.is_none() {
                s.paused.insert(Domain::Identity);
                s.incomplete_protections.insert(Domain::Identity);
            } else {
                let domains = [Domain::Bots, Domain::Conversations, Domain::Memory];
                s.paused.extend(domains);
                s.incomplete_protections.extend(domains);
            }
        };

        match s.hold_recovery {
            None => {
                if incomplete_tail {
                    pause_scope(s);
                }
            }
            Some(HoldRecovery::PgVerified) => {
                let scope_seals = seals.ok_or(Failure::Postgres)?.scope(workspace);
                let mut missing = false;
                let tx = db.transaction().map_err(|_| Failure::Ledger)?;
                for (event_id, op_id) in scope_seals {
                    let present: bool = tx
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM cut_protection WHERE wid=? AND event_id=? AND state='committed')",
                            params![wid.to_string(), event_id],
                            |r| r.get(0),
                        )
                        .map_err(|_| Failure::Ledger)?;
                    if !present {
                        missing = true;
                        tx.execute(
                            "INSERT OR IGNORE INTO cut_protection VALUES(?,?,?,?,?,?,?,?)",
                            params![
                                event_id,
                                s.cut_id.to_string(),
                                wid.to_string(),
                                Some(op_id.as_str()),
                                "unknown_pg_seal",
                                op_id,
                                0i64,
                                "pending"
                            ],
                        )
                        .map_err(|_| Failure::Ledger)?;
                    }
                }
                tx.commit().map_err(|_| Failure::Ledger)?;
                if missing {
                    pause_scope(s);
                    if workspace.is_none() {
                        s.revoke_all_sessions = true;
                    }
                }
            }
            Some(HoldRecovery::OfflineRestricted) => {
                if damaged || incomplete_tail {
                    pause_scope(s);
                    if workspace.is_none() {
                        s.revoke_all_sessions = true;
                    }
                }
            }
        }
    }
    if primary && s.revoke_all_sessions {
        db.execute(
            "UPDATE user_sessions SET revoked_at=?1,version=version+1 WHERE revoked_at IS NULL",
            params![now()],
        )
        .map_err(|_| Failure::Ledger)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_protection_dir_and_duplicate_users_are_rejected() {
        let root = std::env::temp_dir().join(format!("prot-reject-{}", Uuid::new_v4()));
        files::directory(&root).unwrap();
        let dir_a = root.join("edge");
        let dir_b = root.join("workspace");
        files::directory(&dir_a).unwrap();
        files::directory(&dir_b).unwrap();
        let s = State::new(Uuid::new_v4(), Uuid::new_v4(), "a".repeat(64), 1).unwrap();

        let same_dir = ProtectionDirs {
            edge: ProtectionDir {
                dir: dir_a.clone(),
                user: "_nex_edge".into(),
            },
            workspace: ProtectionDir {
                dir: dir_a.clone(),
                user: "_nex_work".into(),
            },
        };
        assert_eq!(same_dir.validate(), Err(Failure::InvalidConfig));
        assert_eq!(prepare(&same_dir, &s), Err(Failure::InvalidConfig));

        let same_user = ProtectionDirs {
            edge: ProtectionDir {
                dir: dir_a.clone(),
                user: "_nex_edge".into(),
            },
            workspace: ProtectionDir {
                dir: dir_b.clone(),
                user: "_nex_edge".into(),
            },
        };
        assert_eq!(same_user.validate(), Err(Failure::InvalidConfig));

        let root_user = ProtectionDirs {
            edge: ProtectionDir {
                dir: dir_a,
                user: "root".into(),
            },
            workspace: ProtectionDir {
                dir: dir_b,
                user: "_nex_work".into(),
            },
        };
        assert_eq!(root_user.validate(), Err(Failure::InvalidConfig));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn split_protection_dirs_keep_edge_and_workspace_logs_separate_and_readonly_on_replay() {
        let root = std::env::temp_dir().join(format!("prot-split-{}", Uuid::new_v4()));
        files::directory(&root).unwrap();
        let edge_dir = root.join("edge");
        let work_dir = root.join("workspace");
        files::directory(&edge_dir).unwrap();
        files::directory(&work_dir).unwrap();
        let dirs = test_dirs(edge_dir.clone(), work_dir.clone());
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), "a".repeat(64), 1).unwrap();
        s.switched = true;
        s.begin_return();

        prepare(&dirs, &s).unwrap();
        let edge_log = dirs.path(s.cut_id, None);
        let work_log = dirs.path(s.cut_id, Some(s.wid));
        assert!(edge_log.starts_with(&edge_dir) && edge_log.is_file());
        assert!(work_log.starts_with(&work_dir) && work_log.is_file());
        assert!(!edge_dir.join(work_log.file_name().unwrap()).exists());
        assert!(!work_dir.join(edge_log.file_name().unwrap()).exists());

        let before_edge = files::hash(&edge_log).unwrap();
        let before_work = files::hash(&work_log).unwrap();
        let mut db = Connection::open_in_memory().unwrap();
        returning::initialize(&db, &s).unwrap();
        replay(&dirs, &mut s, &mut db, None, false).unwrap();
        assert_eq!(files::hash(&edge_log).unwrap(), before_edge);
        assert_eq!(files::hash(&work_log).unwrap(), before_work);

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    fn test_dirs(edge_dir: PathBuf, work_dir: PathBuf) -> ProtectionDirs {
        if is_root() {
            let (u1, u2) = pick_two_unix_users();
            let (uid1, gid1) = lookup_user(&u1).unwrap();
            let (uid2, gid2) = lookup_user(&u2).unwrap();
            std::os::unix::fs::chown(&edge_dir, Some(uid1), Some(gid1)).unwrap();
            std::os::unix::fs::chown(&work_dir, Some(uid2), Some(gid2)).unwrap();
            ProtectionDirs {
                edge: ProtectionDir {
                    dir: edge_dir,
                    user: u1,
                },
                workspace: ProtectionDir {
                    dir: work_dir,
                    user: u2,
                },
            }
        } else {
            ProtectionDirs {
                edge: ProtectionDir {
                    dir: edge_dir,
                    user: "_nex_edge".into(),
                },
                workspace: ProtectionDir {
                    dir: work_dir,
                    user: "_nex_work".into(),
                },
            }
        }
    }

    #[cfg(not(unix))]
    fn test_dirs(edge_dir: PathBuf, work_dir: PathBuf) -> ProtectionDirs {
        ProtectionDirs {
            edge: ProtectionDir {
                dir: edge_dir,
                user: "_nex_edge".into(),
            },
            workspace: ProtectionDir {
                dir: work_dir,
                user: "_nex_work".into(),
            },
        }
    }

    #[cfg(unix)]
    fn pick_two_unix_users() -> (String, String) {
        if let (Ok(e), Ok(w)) = (
            std::env::var("NEX_TEST_EDGE_USER"),
            std::env::var("NEX_TEST_WORK_USER"),
        ) {
            return (e, w);
        }
        let candidates = [
            "_nex_edge",
            "_nex_work",
            "daemon",
            "bin",
            "sys",
            "sync",
            "games",
            "man",
            "lp",
            "mail",
            "nobody",
            "_www",
            "_nobody",
        ];
        let mut found: Vec<(String, u32)> = Vec::new();
        for name in candidates {
            if let Ok((uid, _)) = lookup_user(name)
                && found.iter().all(|(_, seen)| *seen != uid)
            {
                found.push((name.to_owned(), uid));
                if found.len() == 2 {
                    return (found[0].0.clone(), found[1].0.clone());
                }
            }
        }
        panic!(
            "need two distinct non-root Unix users (set NEX_TEST_EDGE_USER / NEX_TEST_WORK_USER)"
        );
    }

    /// Requires root on Unix/Linux with two distinct non-root system accounts
    /// (override via NEX_TEST_EDGE_USER / NEX_TEST_WORK_USER).
    /// Run with:
    ///   sudo cargo test -p core-admin unix_two_user_protection_dirs_isolate_edge_and_workspace -- --ignored --nocapture
    #[cfg(unix)]
    #[test]
    #[ignore = "requires root on Unix/Linux with two distinct non-root users"]
    fn unix_two_user_protection_dirs_isolate_edge_and_workspace() {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, chown};
        use std::os::unix::process::CommandExt;
        use std::process::Command;

        assert!(
            is_root(),
            "unix_two_user_protection_dirs_isolate_edge_and_workspace must run as root"
        );
        let (edge_user, work_user) = pick_two_unix_users();
        let (edge_uid, edge_gid) = lookup_user(&edge_user).unwrap();
        let (work_uid, work_gid) = lookup_user(&work_user).unwrap();
        assert_ne!(edge_uid, work_uid);

        let root = std::env::temp_dir().join(format!("prot-2user-{}", Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o755).create(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let edge_dir = root.join("edge");
        let work_dir = root.join("workspace");
        fs::DirBuilder::new().mode(0o700).create(&edge_dir).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&work_dir).unwrap();

        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), "a".repeat(64), 1).unwrap();
        s.switched = true;
        s.begin_return();
        let dirs = ProtectionDirs {
            edge: ProtectionDir {
                dir: edge_dir.clone(),
                user: edge_user.clone(),
            },
            workspace: ProtectionDir {
                dir: work_dir.clone(),
                user: work_user.clone(),
            },
        };

        // Reproduces P0-1: root-owned 0700 directories cannot be handed to service users.
        assert_eq!(prepare(&dirs, &s), Err(Failure::Permission));

        chown(&edge_dir, Some(edge_uid), Some(edge_gid)).unwrap();
        chown(&work_dir, Some(work_uid), Some(work_gid)).unwrap();
        prepare(&dirs, &s).unwrap();

        let edge_log = dirs.path(s.cut_id, None);
        let work_log = dirs.path(s.cut_id, Some(s.wid));
        let edge_meta = fs::symlink_metadata(&edge_log).unwrap();
        let work_meta = fs::symlink_metadata(&work_log).unwrap();
        assert_eq!(
            (edge_meta.uid(), edge_meta.mode() & 0o777),
            (edge_uid, 0o600)
        );
        assert_eq!(
            (work_meta.uid(), work_meta.mode() & 0o777),
            (work_uid, 0o600)
        );

        // Copy test binary into the 0755 temp root so non-root users can execute it
        // even when cargo target lives under a private build directory.
        let helper_bin = root.join("helper-bin");
        fs::copy(std::env::current_exe().unwrap(), &helper_bin).unwrap();
        fs::set_permissions(&helper_bin, fs::Permissions::from_mode(0o755)).unwrap();
        for (role, uid, gid) in [
            ("edge", edge_uid, edge_gid),
            ("workspace", work_uid, work_gid),
        ] {
            let status = Command::new(&helper_bin)
                .args([
                    "--exact",
                    "switch::protections::tests::unix_two_user_protection_helper",
                    "--ignored",
                    "--nocapture",
                ])
                .env("NEX_HELPER_ROLE", role)
                .env("NEX_HELPER_EDGE_DIR", &edge_dir)
                .env("NEX_HELPER_WORK_DIR", &work_dir)
                .env("NEX_HELPER_CUT_ID", s.cut_id.to_string())
                .env("NEX_HELPER_WID", s.wid.to_string())
                .env("NEX_HELPER_EDGE_WID", s.edge.to_string())
                .uid(uid)
                .gid(gid)
                .status()
                .unwrap();
            assert!(status.success(), "two-user helper failed for role {role}");
        }

        let before_edge_len = fs::symlink_metadata(&edge_log).unwrap().len();
        let before_work_len = fs::symlink_metadata(&work_log).unwrap().len();
        assert!(before_edge_len > 0 && before_work_len > 0);

        let mut db = Connection::open_in_memory().unwrap();
        returning::initialize(&db, &s).unwrap();
        replay(&dirs, &mut s, &mut db, None, true).unwrap();

        let edge_count: i64 = db
            .query_row(
                "SELECT count(*) FROM cut_denied WHERE kind='session'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let work_count: i64 = db
            .query_row(
                "SELECT count(*) FROM cut_denied WHERE kind='bot_delete'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(edge_count, 1);
        assert_eq!(work_count, 1);

        let after_edge = fs::symlink_metadata(&edge_log).unwrap();
        let after_work = fs::symlink_metadata(&work_log).unwrap();
        assert_eq!(
            (
                after_edge.uid(),
                after_edge.mode() & 0o777,
                after_edge.len()
            ),
            (edge_uid, 0o600, before_edge_len)
        );
        assert_eq!(
            (
                after_work.uid(),
                after_work.mode() & 0o777,
                after_work.len()
            ),
            (work_uid, 0o600, before_work_len)
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "internal child helper for unix_two_user_protection_dirs_isolate_edge_and_workspace"]
    fn unix_two_user_protection_helper() {
        use std::io::Write;
        let Ok(role) = std::env::var("NEX_HELPER_ROLE") else {
            return;
        };
        let edge_dir = PathBuf::from(std::env::var("NEX_HELPER_EDGE_DIR").unwrap());
        let work_dir = PathBuf::from(std::env::var("NEX_HELPER_WORK_DIR").unwrap());
        let cut = Uuid::parse_str(&std::env::var("NEX_HELPER_CUT_ID").unwrap()).unwrap();
        let wid = Uuid::parse_str(&std::env::var("NEX_HELPER_WID").unwrap()).unwrap();
        let edge = Uuid::parse_str(&std::env::var("NEX_HELPER_EDGE_WID").unwrap()).unwrap();

        match role.as_str() {
            "edge" => {
                // Edge user can open its own pre-created log and cannot open workspace dir/log.
                let log = ProtectionLog::open_existing_edge(&edge_dir, cut, edge).unwrap();
                drop(log);
                assert!(fs::read_dir(&work_dir).is_err());
                assert!(ProtectionLog::open_existing(&work_dir, cut, Some(wid)).is_err());

                let obj = digest(b"two-user-session");
                let id = digest(format!("{cut}/session/{obj}/1").as_bytes());
                let row = serde_json::to_vec(&serde_json::json!({
                    "cutId": cut,
                    "eventId": id,
                    "object": obj,
                    "action": "session",
                    "version": 1
                }))
                .unwrap();
                let mut f = OpenOptions::new()
                    .append(true)
                    .open(ProtectionLog::path(&edge_dir, cut, None))
                    .unwrap();
                f.write_all(&(row.len() as u32).to_be_bytes()).unwrap();
                f.write_all(&row).unwrap();
                f.write_all(ring::digest::digest(&ring::digest::SHA256, &row).as_ref())
                    .unwrap();
                f.sync_all().unwrap();
            }
            "workspace" => {
                // Workspace user can open its own pre-created log and cannot open edge dir/log.
                let log = ProtectionLog::open_existing(&work_dir, cut, Some(wid)).unwrap();
                drop(log);
                assert!(fs::read_dir(&edge_dir).is_err());
                assert!(ProtectionLog::open_existing_edge(&edge_dir, cut, edge).is_err());

                let op = "op-two-user";
                let obj = "bot-two-user";
                let id = digest(
                    serde_json::to_string(&(cut, wid, op, Action::BotDelete, obj, 1i64))
                        .unwrap()
                        .as_bytes(),
                );
                let row = serde_json::to_vec(&serde_json::json!({
                    "cutId": cut,
                    "eventId": id,
                    "wid": wid,
                    "operationId": op,
                    "action": "bot_delete",
                    "object": obj,
                    "version": 1
                }))
                .unwrap();
                let mut f = OpenOptions::new()
                    .append(true)
                    .open(ProtectionLog::path(&work_dir, cut, Some(wid)))
                    .unwrap();
                f.write_all(&(row.len() as u32).to_be_bytes()).unwrap();
                f.write_all(&row).unwrap();
                f.write_all(ring::digest::digest(&ring::digest::SHA256, &row).as_ref())
                    .unwrap();
                f.sync_all().unwrap();
            }
            other => panic!("unexpected helper role: {other}"),
        }
    }
}
