//! A handoff always has a dedicated database. Its name is derived from
//! the complete cut UUID. Only a receipt in the handoff journal authorizes
//! resuming the same cut. Never adopt an existing database by name.
use super::*;
use host::Site;
use sqlx::{Executor, PgPool};
use std::fs;
mod owner;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::check_extracted_inventory;

pub(super) fn name(cut: Uuid) -> String {
    format!("nexbot_{}", cut.simple())
}
pub(super) fn managed(db: &str) -> bool {
    db.strip_prefix("nexbot_").is_some_and(|s| {
        s.len() == 32
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}

pub(super) async fn identity(pool: &PgPool, cut: Uuid) -> Result<(i64, i64)> {
    let (db,oid,system):(String,i64,i64)=sqlx::query_as("SELECT current_database()::text,oid::bigint,
        (SELECT system_identifier FROM pg_control_system()) FROM pg_database WHERE datname=current_database()")
        .fetch_one(pool).await.map_err(postgres::pg)?;
    if db != name(cut) || oid <= 0 || system == 0 {
        return Err(Failure::Stale);
    }
    Ok((oid, system))
}

pub(crate) async fn verify(pool: &PgPool, s: &State) -> Result<()> {
    let (oid, pg) = identity(pool, s.cut_id).await?;
    if s.database_oid != Some(oid) || s.pg_system_id != Some(pg) {
        return Err(Failure::Stale);
    }
    Ok(())
}

// A tenant-scoped reader could see a false empty result. Force a read-only
// snapshot with RLS filtering disabled and check physical rows, not estimates.
pub(super) async fn empty(pool: &PgPool, s: &State) -> Result<()> {
    verify(pool, s).await?;
    let mut tx = pool.begin().await.map_err(postgres::pg)?;
    tx.execute(
        "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY; SET LOCAL row_security=off",
    )
    .await
    .map_err(postgres::pg)?;
    let clean: bool = sqlx::query_scalar(
        "SELECT current_setting('default_transaction_read_only')='off'
        AND NOT EXISTS(SELECT FROM control.import_batch)
        AND NOT EXISTS(SELECT FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
            WHERE n.nspname IN ('control','app') AND c.relkind IN ('m','f'))",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(postgres::pg)?;
    if !clean {
        return Err(Failure::NotEmpty);
    }
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I.%I',n.nspname,c.relname)
        FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON c.relnamespace=n.oid
        WHERE (n.nspname='app' OR (n.nspname='control' AND c.relname NOT IN
            ('workspace','authority','principal','principal_binding','legacy_binding','bot_table_policy')))
        AND c.relkind IN ('r','p') AND NOT c.relispartition ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(postgres::pg)?;
    if tables.is_empty() {
        return Err(Failure::NotEmpty);
    }
    for block in tables.chunks(32) {
        let probes = block
            .iter()
            .map(|t| format!("EXISTS(SELECT FROM {t})"))
            .collect::<Vec<_>>()
            .join(" OR ");
        if sqlx::query_scalar::<_, bool>(&format!("SELECT {probes}"))
            .fetch_one(&mut *tx)
            .await
            .map_err(postgres::pg)?
        {
            return Err(Failure::NotEmpty);
        }
    }
    tx.commit().await.map_err(postgres::pg)
}

pub(crate) fn write_as(dest: &Path, source: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = dest.parent().ok_or(Failure::Permission)?;
    files::private(source, false)?;
    if dest.try_exists().map_err(|_| Failure::Permission)? {
        files::private(dest, false)?;
        if fs::read(dest).map_err(|_| Failure::Permission)? == data {
            return Ok(());
        }
        if dest != source {
            return Err(Failure::Stale);
        }
    }
    let staging =
        if source.parent().is_some_and(|p| p.ends_with("legacy")) && !node_db::local(source)? {
            let control = source
                .parent()
                .and_then(Path::parent)
                .ok_or(Failure::Permission)?
                .join("control");
            files::private(&control, true)?;
            control
        } else {
            parent.to_owned()
        };
    let stage = staging.join(Uuid::new_v4().to_string());
    let _temp = files::Temporary::file(stage.clone());
    let mut f = files::create(&stage)?;
    f.write_all(data).map_err(|_| Failure::Disk)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, chown};
        let meta = source.symlink_metadata().map_err(|_| Failure::Permission)?;
        chown(&stage, Some(meta.uid()), Some(meta.gid())).map_err(|_| Failure::Permission)?;
    }
    files::full_sync(&f).map_err(|_| Failure::Disk)?;
    drop(f);
    fs::rename(&stage, dest).map_err(|_| Failure::Disk)?;
    files::sync_dir(parent)
}

pub(crate) const LEGACY_SOCKET: &str = "legacy.sock";

pub(super) fn check_legacy_socket(batch: &Path) -> Result<()> {
    // macOS sockaddr_un.sun_path must also contain the terminating NUL.
    const SUN_PATH_BYTES: usize = 104;
    if batch.join(LEGACY_SOCKET).as_os_str().len() >= SUN_PATH_BYTES {
        return Err(Failure::InvalidConfig);
    }
    Ok(())
}

pub(crate) fn legacy_dir(root: &Path, cut: Uuid) -> Result<std::path::PathBuf> {
    Ok(root
        .parent()
        .ok_or(Failure::Permission)?
        .join("legacy")
        .join("cuts")
        .join(cut.to_string()))
}
/// Installation templates are service-readable, so take the expected hashes
/// from root's inventory and decode the same bytes we checked.
pub(crate) fn template(root: &Path, role: &str, path: &Path) -> Result<serde_json::Value> {
    let hashes: serde_json::Value = files::json(&root.join("inventory/configuration.json"))?;
    files::private(path, false)?;
    use std::io::Read;
    let mut input = fs::OpenOptions::new();
    input.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        input.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut raw = Vec::new();
    input
        .open(path)
        .map_err(|_| Failure::Permission)?
        .take(1_048_577)
        .read_to_end(&mut raw)
        .map_err(|_| Failure::Permission)?;
    if raw.len() > 1 << 20 || hashes[role].as_str() != Some(digest(&raw).as_str()) {
        return Err(Failure::Stale);
    }
    serde_json::from_slice(&raw).map_err(|_| Failure::InvalidConfig)
}

/// This cannot run during database allocation. Only the stopped roster is
/// authoritative. After activation revalidate the published files in place.
pub(crate) fn service_files(root: &Path, s: &State, publish: bool) -> Result<()> {
    service_files_for(root, s, publish, backup::wecom::Owners::installed(root)?)
}

fn service_files_for(
    root: &Path,
    s: &State,
    publish: bool,
    owners: backup::wecom::Owners,
) -> Result<()> {
    if s.prepared_accounts.is_none()
        || !s.switched
        || s.rollback_id.is_some()
        || s.primary.as_deref().is_none_or(|x| !valid_hash(x))
        || (publish && (s.next != Step::StartPublic || !s.pending))
    {
        return Err(Failure::Stale);
    }
    s.check_roster()?;
    s.directory_at()?;
    let cut = s.cut_id;
    let config = root.parent().ok_or(Failure::Permission)?.join("config");
    let mut batch = Vec::new();
    for (role, login) in [("workspace", "nex_workspace"), ("edge", "nex_edge")] {
        let path = config.join(format!("{role}.json"));
        let mut value = template(root, role, &path)?;
        let gateway = role == "edge";
        if value["postgres"]["role"] != login
            || value["postgres"]["database"] != "nex_core"
            || value["wid"] != serde_json::json!(if gateway { s.edge } else { s.wid })
            || value[if gateway { "primaryWid" } else { "edge" }]
                != serde_json::json!(if gateway { s.wid } else { s.edge })
            || value["release"] != s.release
            || [
                "cutId",
                "cutEpoch",
                "frozen",
                "shared_feishu",
                "wecom_inventory",
                "wecom_inventory_sha256",
                "wecomInventory",
                "wecomInventorySha256",
            ]
            .iter()
            .any(|k| value.get(*k).is_some())
        {
            return Err(Failure::InvalidConfig);
        }
        // Keep the import split pinned in the templates. Never grant the
        // stopped app to either listener, even with an old handoff receipt.
        match value.get("shared_feishu_app_id") {
            Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::String(id)) if !id.trim().is_empty() => {}
            _ => return Err(Failure::InvalidConfig),
        }
        value["shared_feishu_app_id"] = serde_json::Value::Null;
        value["cutId"] = serde_json::json!(cut);
        value["cutEpoch"] = serde_json::json!(s.cut_epoch);
        value["postgres"]["database"] = serde_json::json!(name(cut));
        if gateway {
            value["legacySocket"] = serde_json::json!(legacy_dir(root, cut)?.join(LEGACY_SOCKET));
            value["frozen"] = serde_json::json!(s.accounts);
            backup::wecom::bind(root, s, &mut value, publish, owners)?;
        }
        let out = config.join(format!("{role}-{cut}.json"));
        let body = serde_json::to_vec(&value).map_err(|_| Failure::InvalidConfig)?;
        if files::armed(&out)? {
            if gateway {
                owners.gateway_config(&out, &body)?;
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let expected = path.symlink_metadata().map_err(|_| Failure::Permission)?;
                let actual = out.symlink_metadata().map_err(|_| Failure::Permission)?;
                if actual.uid() != expected.uid() || actual.mode() & 0o7777 != 0o600 {
                    return Err(Failure::Permission);
                }
            }
            if files::hash(&out)? != digest(&body) {
                return Err(Failure::Stale);
            }
        } else if !publish {
            return Err(Failure::Stale);
        } else {
            batch.push((out, path, body, gateway));
        }
    }
    for (out, path, body, gateway) in batch {
        write_as(&out, &path, &body)?;
        if gateway {
            owners.gateway_config(&out, &body)?;
        }
    }
    Ok(())
}

/// The journal owns the binding. Read-only commands never publish repairs.
pub(super) fn effective(installed: &Site, s: &State) -> Result<Site> {
    let mut site = installed.clone();
    site.postgres.source.database = if s.database_oid.is_some() {
        name(s.cut_id)
    } else {
        "nex_core".to_owned()
    };
    site.bind(s)?;
    Ok(site)
}
pub(super) fn synchronize(root: &Path, installed: &Site, s: &State) -> Result<Site> {
    let site = effective(installed, s)?;
    if site.postgres.source.database != installed.postgres.source.database {
        files::save(&root.join("site.json"), &site)?;
    }
    Ok(site)
}

pub(super) fn record_allocation(
    j: &mut Journal,
    s: &mut State,
    ready: &State,
    system: i64,
) -> Result<()> {
    if system == 0
        || s.database_attempted
        || s.database_oid.is_some()
        || s.cut_id != ready.cut_id
        || s.next != Step::Backup
        || s.pending
        || s.rollback_id.is_some()
    {
        return Err(Failure::Stale);
    }
    let mut allocation = ready.clone();
    allocation.database_attempted = true;
    allocation.pg_system_id = Some(system);
    j.append(&allocation)?;
    *s = allocation;
    Ok(())
}

// Called with the exclusive journal lock. The journal receipt is durable
// before publishing any service configuration. A crash resumes publication.
pub(super) fn prepare(root: &Path, site: &Site, j: &mut Journal, s: &mut State) -> Result<Site> {
    if s.next != Step::Backup || s.pending || s.rollback_id.is_some() {
        return Err(Failure::Stale);
    }
    // Reject the installed path before allocating a database or stopping Node.
    check_legacy_socket(&legacy_dir(root, s.cut_id)?)?;
    let mut effective = site.clone();
    effective.postgres.source.database = name(s.cut_id);
    if s.database_oid.is_none() {
        let mut ready = s.clone();
        let (prepared, skipped) = crate::site::scan_accounts(root, site)?;
        ready.skipped_accounts = skipped;
        ready.set_prepared(prepared)?;
        if s.database_attempted {
            return Err(Failure::Stale);
        }
        let (oid, pg) = owner::create(root, &effective, &ready, |system| {
            record_allocation(j, s, &ready, system)
        })?;
        if s.pg_system_id != Some(pg) {
            return Err(Failure::Stale);
        }
        ready.database_attempted = true;
        ready.database_oid = Some(oid);
        ready.pg_system_id = Some(pg);
        j.append(&ready)?;
        *s = ready;
    }
    postgres::run(async {
        let pool = effective.postgres.source.pool().await?;
        verify(&pool, s).await
    })?;
    let effective = synchronize(root, site, s)?;
    Ok(effective)
}

pub(super) fn retire(root: &Path, site: &Site, s: &State) -> Result<()> {
    if s.allocation_uncertain() {
        return owner::quarantine(root, site, s);
    }
    if s.database_oid.is_none() {
        return Ok(());
    }
    owner::retire(root, site, s)
}

pub(super) fn retained(site: &Site, s: &State) -> Result<bool> {
    if s.database_oid.is_none() {
        return Ok(false);
    }
    postgres::run(async {
        let pool = site.postgres.source.pool().await?;
        verify(&pool, s).await?;
        sqlx::query_scalar("SELECT current_setting('default_transaction_read_only')='on'")
            .fetch_one(&pool)
            .await
            .map_err(postgres::pg)
    })
}

pub(super) fn stopped(root: &Path, site: &Site, s: &State) -> Result<()> {
    owner::reconcile(root, site, s)?;
    crate::site::legacy_config(root, site, s)
}

/// The export role intentionally lacks pg_control_system(). Check the actual
/// database OID on its own socket as well as the controller's cluster binding.
pub(crate) async fn verify_reader(pool: &PgPool, s: &State) -> Result<()> {
    let (db,oid):(String,i64)=sqlx::query_as("SELECT current_database()::text,oid::bigint FROM pg_database WHERE datname=current_database()")
        .fetch_one(pool).await.map_err(postgres::pg)?;
    if db != name(s.cut_id) || Some(oid) != s.database_oid {
        return Err(Failure::Stale);
    }
    Ok(())
}
