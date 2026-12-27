//! Resolve frames only after both writers have stopped. A local intent is
//! sufficient to hide an object, never sufficient to declare it deleted.
use super::*;
use core_store::domains::identity::protection::{ProtectionLog, Record, Tail, scan};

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

    fn distinct_dirs(&self, allow_unavailable: bool) -> Result<[bool; 2]> {
        self.validate()?;
        let mut seen = BTreeSet::new();
        let mut present = [false; 2];
        for (i, dir) in [&self.edge.dir, &self.workspace.dir]
            .into_iter()
            .enumerate()
        {
            // An inaccessible scope cannot authorize a read. With a frozen
            // export or explicit emergency, still verify the other scope.
            let checked = files::private(dir, true).and_then(|()| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if dir
                        .symlink_metadata()
                        .map_err(|_| Failure::Permission)?
                        .mode()
                        & 0o7777
                        != 0o700
                    {
                        return Err(Failure::Permission);
                    }
                }
                fs::canonicalize(dir).map_err(|_| Failure::Permission)
            });
            let canonical = match checked {
                Ok(path) => path,
                Err(_) if allow_unavailable => continue,
                Err(e) => return Err(e),
            };
            if !seen.insert(canonical) {
                return Err(Failure::Permission);
            }
            present[i] = true;
        }
        Ok(present)
    }
}

#[cfg(unix)]
#[derive(Clone, Copy)]
struct Owner {
    uid: u32,
    gid: u32,
}

#[cfg(unix)]
fn is_root() -> bool {
    nix::unistd::geteuid().as_raw() == 0
}

#[cfg(unix)]
fn lookup_user(name: &str) -> Result<Owner> {
    let user = nix::unistd::User::from_name(name)
        .map_err(|_| Failure::Permission)?
        .ok_or(Failure::Permission)?;
    let uid = user.uid.as_raw();
    let gid = user.gid.as_raw();
    if uid == 0 {
        return Err(Failure::Permission);
    }
    Ok(Owner { uid, gid })
}

#[cfg(unix)]
fn resolve_owners(dirs: &ProtectionDirs) -> Result<Option<(Owner, Owner)>> {
    if !is_root() {
        return Ok(None);
    }
    let edge = lookup_user(&dirs.edge.user)?;
    let work = lookup_user(&dirs.workspace.user)?;
    if edge.uid == work.uid {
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
fn hand_over(dir: &Path, path: &Path, owner: Owner) -> Result<()> {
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
        || (m.uid() != 0 && m.uid() != owner.uid)
    {
        return Err(Failure::Permission);
    }
    fchown(&file, Some(owner.uid), Some(owner.gid)).map_err(|_| Failure::Permission)?;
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
            || m.mode() & 0o7777 != 0o600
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
    dirs.distinct_dirs(false)?;
    #[cfg(unix)]
    let owners = resolve_owners(dirs)?;
    #[cfg(unix)]
    if let Some((edge_owner, work_owner)) = owners {
        verify_dir_owner(&dirs.edge.dir, edge_owner.uid)?;
        verify_dir_owner(&dirs.workspace.dir, work_owner.uid)?;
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

/// Read-only validation. Never repair a torn tail in place. The offline
/// program receives the original records and the separate PG supplement.
pub fn read(dirs: &ProtectionDirs, s: &State) -> Result<Vec<Record>> {
    let Assessment {
        records, broken, ..
    } = assess(dirs, s)?;
    if !broken.is_empty() {
        return Err(Failure::Ledger);
    }
    Ok(records)
}

pub(crate) struct Assessment {
    pub records: Vec<Record>,
    pub broken: BTreeSet<&'static str>,
    pub sums: [Option<String>; 2],
}

/// Account for each log separately. One bad log must not skip the checks for
/// the other scope. An invalid prefix never supplies an authorization.
pub(crate) fn assess(dirs: &ProtectionDirs, s: &State) -> Result<Assessment> {
    let mut sums = [None, None];
    let mut records = Vec::new();
    let mut broken = BTreeSet::new();
    let present = dirs.distinct_dirs(
        s.emergency || !s.pg_offline && s.supplement.as_ref().is_some_and(|m| m.frozen),
    )?;
    #[cfg(unix)]
    let owners = resolve_owners(dirs)?;
    for (i, workspace) in [None, Some(s.wid)].into_iter().enumerate() {
        let scope = if i == 0 { "edge" } else { "workspace" };
        if !present[i] {
            broken.insert(scope);
            continue;
        }
        let entry = dirs.entry(workspace);
        #[cfg(unix)]
        let expected_uid = owners.map(|(e, w)| if workspace.is_none() { e.uid } else { w.uid });
        #[cfg(not(unix))]
        let expected_uid = None;
        #[cfg(unix)]
        if expected_uid.is_some_and(|uid| verify_dir_owner(&entry.dir, uid).is_err()) {
            broken.insert(scope);
            continue;
        }
        let path = ProtectionLog::path(&entry.dir, s.cut_id, workspace);
        let wid = workspace.unwrap_or(s.edge);
        let Ok(mut file) = open_readonly(&path, expected_uid) else {
            broken.insert(scope);
            continue;
        };
        // Keep the validated descriptor locked for both reads. A readable
        // torn log retains its digest; an unreadable one has no digest.
        let Ok(sum) = files::hash_stream(&mut file) else {
            broken.insert(scope);
            continue;
        };
        sums[i] = Some(sum);
        let count = records.len();
        let tail = scan(&mut file, s.cut_id, |record| {
            if record.action.edge() != workspace.is_none()
                || record.wid.is_some_and(|id| id != wid)
                || workspace.is_some() && record.wid.is_none()
            {
                return Err(core_domain::CoreError::Invalid);
            }
            records.push(record);
            Ok(())
        });
        if !matches!(tail, Ok(Tail::Complete)) {
            if matches!(tail, Err(core_domain::CoreError::Busy)) {
                sums[i] = None;
            }
            broken.insert(scope);
            records.truncate(count);
        }
    }
    Ok(Assessment {
        records,
        broken,
        sums,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use core_store::domains::identity::protection::Action;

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
        assert!(read(&dirs, &s).unwrap().is_empty());
        assert_eq!(files::hash(&edge_log).unwrap(), before_edge);
        assert_eq!(files::hash(&work_log).unwrap(), before_work);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unreadable_log_degrades_only_its_own_scope() {
        let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let edge = root.path().join("edge");
        let workspace = root.path().join("workspace");
        files::directory(&edge).unwrap();
        files::directory(&workspace).unwrap();
        let dirs = test_dirs(edge.clone(), workspace);
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"test"), 1).unwrap();
        s.switched = true;
        s.begin_return();
        s.attempt = Some(Uuid::new_v4());
        s.pg_system_id = Some(1);
        s.frozen_ms = Some(now());
        s.supplement = Some(Supplement {
            cut_id: s.cut_id,
            cut_epoch: s.cut_epoch,
            sha256: digest(b"seal"),
            captured_ms: now(),
            frozen: true,
        });
        prepare(&dirs, &s).unwrap();
        let valid = files::hash(&dirs.path(s.cut_id, Some(s.wid))).unwrap();
        let check = |s: &State| {
            let online = assess(&dirs, s).unwrap();
            assert_eq!(online.broken, BTreeSet::from(["edge"]));
            assert_eq!(online.sums, [None, Some(valid.clone())]);
            let mut seals = postgres::ScopedSeals::default();
            seals.edge.insert("unavailable".into(), "op".into());
            let input = return_check::inputs(s, &dirs, Some(&seals)).unwrap();
            assert_eq!(
                serde_json::to_value(&input).unwrap()["protection"],
                serde_json::json!([null, valid])
            );
            seals.workspace.insert("missing".into(), "op".into());
            assert_eq!(
                return_check::inputs(s, &dirs, Some(&seals)),
                Err(Failure::Ledger)
            );
            let mut offline = s.clone();
            offline.pg_offline = true;
            offline.frozen_ms = None;
            assert!(return_check::inputs(&offline, &dirs, None).is_err());
            offline.emergency = true;
            offline.supplement = None;
            assert!(return_check::inputs(&offline, &dirs, None).is_ok());
        };
        let log = dirs.path(s.cut_id, None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).unwrap();
            check(&s);
            fs::set_permissions(&log, fs::Permissions::from_mode(0o600)).unwrap();
            fs::set_permissions(&edge, fs::Permissions::from_mode(0o755)).unwrap();
            check(&s);
            fs::set_permissions(&edge, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::rename(&log, root.path().join("prior")).unwrap();
        files::directory(&log).unwrap();
        check(&s);
        fs::rename(&edge, root.path().join("prior-dir")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.path().join("prior-dir"), &edge).unwrap();
        #[cfg(not(unix))]
        files::create(&edge).unwrap();
        check(&s);
    }

    #[cfg(unix)]
    fn test_dirs(edge_dir: PathBuf, work_dir: PathBuf) -> ProtectionDirs {
        if is_root() {
            let (u1, u2) = pick_two_unix_users();
            let o1 = lookup_user(&u1).unwrap();
            let o2 = lookup_user(&u2).unwrap();
            std::os::unix::fs::chown(&edge_dir, Some(o1.uid), Some(o1.gid)).unwrap();
            std::os::unix::fs::chown(&work_dir, Some(o2.uid), Some(o2.gid)).unwrap();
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
            if let Ok(owner) = lookup_user(name)
                && found.iter().all(|(_, seen)| *seen != owner.uid)
            {
                found.push((name.to_owned(), owner.uid));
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
        let edge_owner = lookup_user(&edge_user).unwrap();
        let work_owner = lookup_user(&work_user).unwrap();
        let (edge_uid, edge_gid) = (edge_owner.uid, edge_owner.gid);
        let (work_uid, work_gid) = (work_owner.uid, work_owner.gid);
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

        let rows = read(&dirs, &s).unwrap();
        assert_eq!(
            rows.iter().filter(|r| r.action.name() == "session").count(),
            1
        );
        assert_eq!(
            rows.iter()
                .filter(|r| r.action.name() == "bot_delete")
                .count(),
            1
        );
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

        match role.as_str() {
            "edge" => {
                // Edge user can open its own pre-created log and cannot open workspace dir/log.
                let log = ProtectionLog::open_existing_edge(
                    &edge_dir,
                    cut,
                    Uuid::parse_str(&std::env::var("NEX_HELPER_EDGE_WID").unwrap()).unwrap(),
                )
                .unwrap();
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
                assert!(
                    ProtectionLog::open_existing_edge(
                        &edge_dir,
                        cut,
                        Uuid::parse_str(&std::env::var("NEX_HELPER_EDGE_WID").unwrap()).unwrap()
                    )
                    .is_err()
                );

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
