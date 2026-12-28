//! Enumerate only at preparation and after the Node stop proof. Later consumers
//! must not infer approval by rediscovering directories on the live volume.
use super::*;
#[cfg(test)]
use rusqlite::Connection;
use std::fs;

pub(crate) fn legacy_id(key: &str) -> Uuid {
    core_domain::site::account::first_cut_id("legacy", key)
}

pub(super) fn directory(path: &Path, _uid: u32) -> Result<()> {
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

pub(super) fn readable(dir: &Path, _uid: u32, open: bool) -> Result<()> {
    if dir
        .parent()
        .is_some_and(|p| p.ends_with("account-workspaces"))
    {
        files::live_directory(dir)?;
    } else {
        directory(dir, _uid)?;
    }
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
        if open {
            fs::File::open(file).map_err(|_| Failure::Permission)?;
        }
    }
    Ok(())
}

// Include committed WAL pages during preparation. Never create a missing DB.
pub(super) fn identity(
    dir: &Path,
    issuer: &str,
    key: &str,
    uid: u32,
    closed: bool,
) -> Result<Option<String>> {
    registered_identity(dir, issuer, key, uid, closed, None)
}

pub(super) fn registered_identity(
    dir: &Path,
    issuer: &str,
    key: &str,
    uid: u32,
    closed: bool,
    enrollment: Option<(Uuid, bool)>,
) -> Result<Option<String>> {
    readable(dir, uid, true)?;
    if closed {
        for db in ["core.db", "runtime.db"] {
            backup::checkpoint(&dir.join(db))?;
        }
    }
    let owner: Option<(String, String)> = node_db::query(
        &dir.join("core.db"),
        match enrollment {
            Some((wid, armed)) => node_db::Query::EnrolledOwner {
                issuer: issuer.to_owned(),
                wid,
                armed,
            },
            None => node_db::Query::Owner(issuer.to_owned()),
        },
        closed,
    )?;
    let Some((actual, public)) = owner else {
        if node_db::query::<bool>(&dir.join("runtime.db"), node_db::Query::Empty, closed)? {
            return Ok(None);
        }
        return Err(Failure::Isolation);
    };
    if actual != key {
        return Err(Failure::Isolation);
    }
    Ok(Some(public))
}

#[cfg(test)]
pub(super) fn scan(data: &Path, issuer: &str, primary: &str, uid: u32) -> Result<Accounts> {
    scan_mode(data, issuer, primary, uid, false).map(|r| r.0)
}
pub(super) fn scan_mode(
    data: &Path,
    issuer: &str,
    primary: &str,
    uid: u32,
    closed: bool,
) -> Result<(Accounts, BTreeSet<Uuid>)> {
    let mut owners =
        BTreeSet::from([identity(data, issuer, primary, uid, closed)?.ok_or(Failure::Isolation)?]);
    let retired = install::tombstones_mode(data, issuer, closed)?;
    let held = install::holds(data, issuer)?;
    if let Some(key) = held.first() {
        return Err(Failure::roster(key, true));
    }
    let mut skipped = BTreeSet::new();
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
        if retired.contains(&key) {
            return Err(Failure::roster(&key, false));
        }
        let Some(public) = identity(&entry.path(), issuer, &key, uid, closed)
            .map_err(|_| Failure::roster(&key, false))?
        else {
            skipped.insert(id);
            continue;
        };
        if !owners.insert(public) || found.insert(id, key).is_some() {
            return Err(Failure::Account(id));
        }
    }
    install::check_accounts_mode(data, issuer, closed)?;
    Ok((found, skipped))
}

pub(super) fn stopped(ops: &Operations, s: &mut State, dir: &Path) -> Result<()> {
    let (current, skipped) =
        scan_mode(&ops.data, &ops.issuer, &ops.primary_account, ops.uid, true)?;
    // A vanished folder without a confirmed retirement is data loss, not
    // a valid change of membership. Never silently drop such a workspace.
    let active = remaining(&ops.data, &ops.issuer, s.preflight_accounts())?;
    for (id, key) in active {
        if current.get(&id) != Some(&key) {
            return Err(Failure::Account(id));
        }
    }
    s.skipped_accounts = skipped;
    s.set_stopped(dir, current)
}

pub(super) fn require(data: &Path, uid: u32, accounts: &Accounts) -> Result<()> {
    let base = data.join("account-workspaces");
    directory(&base, uid)?;
    for (id, key) in accounts {
        if !valid_hash(key)
            || legacy_id(key) != *id
            || readable(&base.join(key), uid, false).is_err()
        {
            return Err(Failure::Account(*id));
        }
    }
    Ok(())
}

pub(super) fn online_remaining(data: &Path, issuer: &str, accounts: &Accounts) -> Result<Accounts> {
    let confirmed = install::tombstones_mode(data, issuer, false)?;
    let mut expected = accounts.clone();
    expected.retain(|_, key| !confirmed.contains(key));
    Ok(expected)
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
    let scope = target::legacy_dir(root, s.cut_id)?;
    let keys = scope.join("keys");
    directory(&legacy, ops.uid)?;
    let source = legacy.join("config.json");
    let mut config = target::template(root, "legacy", &source)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = source.symlink_metadata().map_err(|_| Failure::Permission)?;
        if meta.uid() != ops.uid || meta.mode() & 0o7777 != 0o600 {
            return Err(Failure::Permission);
        }
    }
    if s.prepared_accounts.is_none()
        || config["primaryWid"] != json!(s.wid)
        || config["primaryKey"] != ops.primary_account
        || config["issuer"] != ops.issuer
        || config["directory"] != json!(ops.data.join("account-workspaces"))
        || config["socket"] != json!(ops.legacy_socket)
    {
        return Err(Failure::Isolation);
    }
    node_db::query::<()>(&source, node_db::Query::Cut(s.cut_id), false)?;
    for folder in [&legacy.join("cuts"), &scope, &keys] {
        directory(folder, ops.uid)?;
    }
    #[cfg(target_os = "macos")]
    for folder in [&legacy.join("cuts"), &scope] {
        let acl = Command::new("/bin/ls")
            .arg("-lde")
            .arg(folder)
            .env_clear()
            .output()
            .map_err(|_| Failure::Permission)?;
        if !acl.status.success() {
            return Err(Failure::Permission);
        }
        if !String::from_utf8_lossy(&acl.stdout)
            .lines()
            .any(|line| line.trim_end().ends_with("user:_nex_edge allow search"))
            && !Command::new("/bin/chmod")
                .args(["+a", "user:_nex_edge allow search"])
                .arg(folder)
                .env_clear()
                .status()
                .is_ok_and(|v| v.success())
        {
            return Err(Failure::Permission);
        }
    }
    if s.next == Step::Snapshot
        && scope
            .join("legacy-directory.db")
            .try_exists()
            .map_err(|_| Failure::Disk)?
    {
        return Err(Failure::Stale);
    }
    config["socket"] = json!(scope.join(target::LEGACY_SOCKET));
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
    config["cutId"] = json!(s.cut_id);
    config["edgeWid"] = json!(s.edge);
    config["release"] = json!(s.release);
    target::write_as(
        &scope.join("config.json"),
        &source,
        &serde_json::to_vec(&config).map_err(|_| Failure::InvalidConfig)?,
    )
}

#[cfg(test)]
mod tests;

/// Read-only diagnosis. Never print subjects, full directory names, raw
/// SQLite errors, paths or connection parameters, even for malformed entries.
pub(super) fn report() -> std::process::ExitCode {
    let root = Path::new("/Users/Shared/nexbot-local/control");
    let result = Site::load(root)
        .and_then(|site| Operations::load(root, &site))
        .and_then(|ops| audit(&ops));
    match result {
        Ok(rows) => {
            println!("{}", json!({"accounts":rows}));
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            println!("{}", json!({"error":e}));
            std::process::ExitCode::from(20)
        }
    }
}
fn audit(ops: &Operations) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    let deleted = install::tombstones_mode(&ops.data, &ops.issuer, false)?;
    let trash = ops.data.join("deleted-workspaces");
    for entry in
        fs::read_dir(ops.data.join("account-workspaces")).map_err(|_| Failure::Isolation)?
    {
        let entry = entry.map_err(|_| Failure::Isolation)?;
        let key = entry.file_name().to_str().unwrap_or("").to_owned();
        if !valid_hash(&key) {
            rows.push(json!({"invalid_name":true}));
            continue;
        }
        let dir = entry.path();
        let measure = |file: &str| -> (Option<bool>, bool) {
            node_db::query(&dir.join(file), node_db::Query::Audit, false).unwrap_or((None, false))
        };
        let (connected, core_ok) = measure("core.db");
        let (_, runtime_ok) = measure("runtime.db");
        let path = trash.join(format!("{key}.json"));
        let marker = if path.try_exists().unwrap_or(true) {
            match files::live_json::<Value>(&path)
                .ok()
                .and_then(|v| v.get("state")?.as_str().map(str::to_owned))
                .as_deref()
            {
                Some("confirmed") => "confirmed",
                Some("prepared") => "prepared",
                Some("unknown") => "unknown",
                _ => "invalid",
            }
        } else {
            "none"
        };
        rows.push(json!({"key_prefix":&key[..12],"wid":legacy_id(&key),"connected":connected,"core_ok":core_ok,
                "runtime_ok":runtime_ok,"marker":marker,"deleted":deleted.contains(&key)}));
    }
    rows.sort_by_key(|v| v["wid"].as_str().unwrap_or("").to_string());
    Ok(rows)
}

/// The frozen roster remains intact. Only the business probe changes when
/// a subject is retired or held during the handoff.
fn split(
    expected: &Accounts,
    retired: &BTreeSet<String>,
    held: &BTreeSet<Uuid>,
) -> (Accounts, Accounts) {
    expected
        .iter()
        .filter(|(_, key)| !retired.contains(*key))
        .map(|(id, key)| (*id, key.clone()))
        .partition(|(id, _)| !held.contains(id))
}
#[derive(PartialEq, Eq)]
pub(super) struct Roster {
    pub active: Accounts,
    pub held: Accounts,
    pub node_pending: install::Pending,
    pub retired: usize,
}

impl Session<'_> {
    pub(super) fn probe_context(&self, traffic: Traffic) -> Result<(Value, Roster)> {
        let s = &self.req.state;
        let ops = self.ops;
        s.check_roster()?;
        let expected = s.expected_accounts();
        let (retired, held, node_pending) = if traffic == Traffic::Gateway {
            let retired = postgres::run(async {
                let pool = self.site.postgres.source.pool().await?;
                target::verify(&pool, s).await?;
                let subjects: Vec<String> = sqlx::query_scalar(
                    "SELECT subject FROM control.deleted_subjects WHERE wid=$1 AND issuer=$2",
                )
                .bind(s.edge)
                .bind(&ops.issuer)
                .fetch_all(&pool)
                .await
                .map_err(postgres::pg)?;
                subjects
                    .into_iter()
                    .map(|subject| install::workspace_key(&ops.issuer, &subject))
                    .collect::<Result<BTreeSet<_>>>()
            })?;
            let held: BTreeSet<Uuid> =
                node_db::query(&ops.legacy_directory, node_db::Query::Held, false)?;
            (retired, held, install::Pending::new())
        } else {
            let retired = install::tombstones_mode(&ops.data, &ops.issuer, false)?;
            let markers = install::pending(&ops.data, None, &ops.issuer)?;
            if markers.keys().any(|key| retired.contains(key)) {
                return Err(Failure::Isolation);
            }
            let held = markers.keys().map(|key| legacy_id(key)).collect();
            (retired, held, markers)
        };
        let (active, quarantine) = split(expected, &retired, &held);
        require(&ops.data, ops.uid, &active)?;
        require(&ops.data, ops.uid, &quarantine)?;
        let mut ctx = self.context();
        ctx["accounts"] = json!(active);
        ctx["quarantined_accounts"] = json!(quarantine);
        if traffic == Traffic::Gateway {
            self.pin_gateway(&mut ctx)?;
        }
        let retired = expected.len() - active.len() - quarantine.len();
        Ok((
            ctx,
            Roster {
                active,
                held: quarantine,
                node_pending,
                retired,
            },
        ))
    }
}

impl Session<'_> {
    // Resolve the pinned account independently of the socket being checked.
    fn pin_gateway(&self, ctx: &mut Value) -> Result<()> {
        let uid = self.machine.probe_uid(&self.site.protection.edge.user)?;
        if uid == 0 || uid == self.ops.uid {
            return Err(Failure::Permission);
        }
        ctx["probe_uid"] = json!(uid);
        Ok(())
    }
}
