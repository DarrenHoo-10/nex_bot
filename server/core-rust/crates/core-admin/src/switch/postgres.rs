//! Local peer authentication only. Neither DSNs nor passphrases are part of the CLI.
use super::*;
use files::*;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{path::PathBuf, time::Duration};
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cluster {
    pub socket: PathBuf,
    pub port: u16,
    pub database: String,
    pub role: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pg {
    pub bin: PathBuf,
    pub source: Cluster,
    pub restore: Cluster,
    pub backup_role: String,
}
fn name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 63 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
impl Cluster {
    fn valid(&self) -> bool {
        self.socket.is_absolute() && self.port > 0 && name(&self.database) && name(&self.role)
    }
    pub async fn pool(&self) -> Result<PgPool> {
        if !self.valid() {
            return Err(Failure::InvalidConfig);
        }
        let opts = PgConnectOptions::new()
            .socket(&self.socket)
            .port(self.port)
            .username(&self.role)
            .database(&self.database)
            .options([("statement_timeout", "5000"), ("lock_timeout", "1000")]);
        PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(3))
            .connect_with(opts)
            .await
            .map_err(pg)
    }
}
pub fn run<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| Failure::Process)?
        .block_on(work)
}
#[derive(Serialize, Debug)]
pub struct DbStatus {
    pub writers: Vec<(Uuid, String, i64, i64, bool, bool)>,
    pub queued_tasks: i64,
    pub outbox: i64,
    pub unknown: i64,
}
pub async fn status(pool: &PgPool, s: &State) -> Result<DbStatus> {
    let mut tx = pool.begin().await.map_err(pg)?;
    sqlx::query("SET LOCAL row_security=off")
        .execute(&mut *tx)
        .await
        .map_err(pg)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(pg)?;
    let writers=sqlx::query_as("SELECT a.wid,a.phase,a.cut_epoch,a.epoch,a.first_write_at IS NOT NULL,
        EXISTS(SELECT FROM control.lease l WHERE l.wid=a.wid AND l.boot=a.owner_boot AND l.epoch=a.epoch AND l.lease_until>clock_timestamp())
        FROM control.authority a WHERE a.wid IN ($1,$2) ORDER BY a.wid")
        .bind(s.edge).bind(s.wid).fetch_all(&mut *tx).await.map_err(pg)?;
    let (queued_tasks,outbox,unknown)=sqlx::query_as("SELECT
        (SELECT count(*) FROM app.tasks WHERE wid=$1 AND status IN ('queued','running','cancelling')),
        (SELECT count(*) FROM app.outbox WHERE wid=$1 AND state IN ('ready','claimed','sending'))+
        (SELECT count(*) FROM control.identity_effect WHERE wid=$2 AND state IN ('ready','sending')),
        (SELECT count(*) FROM app.outbox WHERE wid=$1 AND state='unknown')+
        (SELECT count(*) FROM control.identity_effect WHERE wid=$2 AND state='unknown')+
        (SELECT count(*) FROM app.tasks WHERE wid=$1 AND status='needs_reconciliation')")
        .bind(s.wid).bind(s.edge).fetch_one(&mut *tx).await.map_err(pg)?;
    tx.commit().await.map_err(pg)?;
    Ok(DbStatus {
        writers,
        queued_tasks,
        outbox,
        unknown,
    })
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopedSeals {
    /// Sealed event_id -> operation_id from control.protection_commit (edge scope).
    pub edge: std::collections::BTreeMap<String, String>,
    /// Sealed event_id -> operation_id from app.protection_commit (workspace scope).
    pub workspace: std::collections::BTreeMap<String, String>,
}
impl ScopedSeals {
    pub fn scope(&self, workspace: Option<Uuid>) -> &std::collections::BTreeMap<String, String> {
        if workspace.is_none() {
            &self.edge
        } else {
            &self.workspace
        }
    }
    pub fn contains(&self, workspace: Option<Uuid>, event_id: &str) -> bool {
        self.scope(workspace).contains_key(event_id)
    }
}
pub async fn seals(pool: &PgPool, s: &State) -> Result<ScopedSeals> {
    let mut tx = pool.begin().await.map_err(pg)?;
    sqlx::query("SET LOCAL row_security=off")
        .execute(&mut *tx)
        .await
        .map_err(pg)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(pg)?;
    let system: i64 = sqlx::query_scalar("SELECT system_identifier FROM pg_control_system()")
        .fetch_one(&mut *tx)
        .await
        .map_err(pg)?;
    if s.pg_system_id != Some(system) {
        return Err(Failure::Stale);
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM control.authority WHERE wid IN ($1,$2)
       AND phase='FROZEN' AND cut_id=$3 AND cut_epoch=$4",
    )
    .bind(s.edge)
    .bind(s.wid)
    .bind(s.cut_id)
    .bind(s.cut_epoch as i64)
    .fetch_one(&mut *tx)
    .await
    .map_err(pg)?;
    if count != 2 {
        return Err(Failure::Stale);
    }
    let edge_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT event_id, operation_id FROM control.protection_commit WHERE wid=$1 AND cut_id=$2 AND sealed",
    )
    .bind(s.edge)
    .bind(s.cut_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(pg)?;
    let work_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT event_id, operation_id FROM app.protection_commit WHERE wid=$1 AND cut_id=$2 AND sealed",
    )
    .bind(s.wid)
    .bind(s.cut_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(pg)?;
    tx.commit().await.map_err(pg)?;
    Ok(ScopedSeals {
        edge: edge_rows.into_iter().collect(),
        workspace: work_rows.into_iter().collect(),
    })
}
pub(crate) fn pg(error: sqlx::Error) -> Failure {
    match error {
        sqlx::Error::Io(_) | sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => {
            Failure::Postgres
        }
        sqlx::Error::Database(ref db)
            if db
                .code()
                .is_some_and(|code| code == "42501" || code.starts_with("28")) =>
        {
            Failure::InvalidConfig
        }
        sqlx::Error::Database(ref db)
            if db.code().is_some_and(|code| {
                code.starts_with("08")
                    || matches!(
                        code.as_ref(),
                        "53100"
                            | "53200"
                            | "53300"
                            | "55P03"
                            | "57014"
                            | "57P01"
                            | "57P02"
                            | "57P03"
                            | "58030"
                    )
            }) =>
        {
            Failure::Postgres
        }
        _ => Failure::Stale,
    }
}

/// Bind both rows before either import. A half-activated cut can still freeze
/// both scopes atomically. Never adopt another generation on retry.
pub async fn prepare(pool: &PgPool, s: &State) -> Result<()> {
    let mut tx = pool.begin().await.map_err(pg)?;
    for wid in [s.edge, s.wid] {
        let n=sqlx::query("UPDATE control.authority SET cut_id=$2,cut_epoch=$3,phase='IMPORTING'
          WHERE wid=$1 AND owner_boot IS NULL AND first_write_at IS NULL AND
          ((phase IN ('HOLD','NODE_ACTIVE') AND cut_epoch<$3 AND NOT EXISTS(SELECT FROM control.import_batch WHERE wid=$1))
          OR (phase='IMPORTING' AND cut_id=$2 AND cut_epoch=$3))")
          .bind(wid).bind(s.cut_id).bind(s.cut_epoch as i64).execute(&mut *tx).await.map_err(pg)?.rows_affected();
        if n != 1 {
            return Err(Failure::Stale);
        }
    }
    tx.commit().await.map_err(pg)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Public,
    Primary,
    Freeze,
}

pub async fn transition(pool: &PgPool, s: &State, change: Change) -> Result<()> {
    let mut tx = pool.begin().await.map_err(pg)?;
    if let Some(id) = s.pg_system_id {
        let actual: i64 = sqlx::query_scalar("SELECT system_identifier FROM pg_control_system()")
            .fetch_one(&mut *tx)
            .await
            .map_err(pg)?;
        if actual != id {
            return Err(Failure::Stale);
        }
    }
    if change == Change::Freeze && !s.switched {
        let untouched:Vec<bool>=sqlx::query_scalar("SELECT phase IN ('HOLD','NODE_ACTIVE') AND cut_epoch<$3
         AND owner_boot IS NULL AND first_write_at IS NULL FROM control.authority WHERE wid IN ($1,$2)
         ORDER BY (wid=$1) DESC FOR UPDATE")
        .bind(s.edge).bind(s.wid).bind(s.cut_epoch as i64).fetch_all(&mut *tx).await.map_err(pg)?;
        if untouched == [true, true] {
            return tx.commit().await.map_err(pg);
        }
    }
    let mut phases = Vec::new();
    for wid in [s.edge, s.wid] {
        let phase: String = sqlx::query_scalar(
            "SELECT phase FROM control.authority
            WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3 FOR UPDATE",
        )
        .bind(wid)
        .bind(s.cut_id)
        .bind(s.cut_epoch as i64)
        .fetch_one(&mut *tx)
        .await
        .map_err(pg)?;
        phases.push(phase);
    }
    if change == Change::Freeze {
        for wid in [s.edge, s.wid] {
            sqlx::query("SELECT control.freeze($1,$2,$3)")
                .bind(wid)
                .bind(s.cut_id)
                .bind(s.cut_epoch as i64)
                .execute(&mut *tx)
                .await
                .map_err(pg)?;
        }
    } else {
        let public = change == Change::Public;
        let (phase, proof) = if public {
            if phases[1] != "IMPORTING" {
                return Err(Failure::SingleWriter);
            }
            (&phases[0], &s.public_import)
        } else {
            if phases[0] != "RUST_ACTIVE" {
                return Err(Failure::SingleWriter);
            }
            (&phases[1], &s.primary_import)
        };
        let proof = proof.as_ref().ok_or(Failure::Import)?;
        proof.check(s, public)?;
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.import_batch WHERE wid=$1 AND batch_id=$2
                AND cut_id=$3 AND cut_epoch=$4 AND snapshot=decode($5,'hex') AND state='sealed')",
        )
        .bind(proof.wid)
        .bind(proof.batch)
        .bind(s.cut_id)
        .bind(s.cut_epoch as i64)
        .bind(&proof.source_hash)
        .fetch_one(&mut *tx)
        .await
        .map_err(pg)?;
        if !valid {
            return Err(Failure::Import);
        }
        match phase.as_str() {
            "IMPORTING" => {
                let n = sqlx::query(
                    "UPDATE control.authority SET phase='RUST_ACTIVE'
                 WHERE wid=$1 AND owner_boot IS NULL AND first_write_at IS NULL",
                )
                .bind(proof.wid)
                .execute(&mut *tx)
                .await
                .map_err(pg)?
                .rows_affected();
                if n != 1 {
                    return Err(Failure::Stale);
                }
            }
            "RUST_ACTIVE" => (), // already committed, acknowledgement lost
            _ => return Err(Failure::SingleWriter),
        }
    }
    tx.commit().await.map_err(pg)
}

impl Pg {
    fn tool(&self, cluster: &Cluster, role: &str, tool: &str) -> Result<std::process::Command> {
        if !self.bin.is_absolute() || !cluster.valid() || !name(role) {
            return Err(Failure::InvalidConfig);
        }
        let mut cmd = std::process::Command::new(self.bin.join(tool));
        cmd.env_clear()
            .env("PGHOST", &cluster.socket)
            .env("PGPORT", cluster.port.to_string())
            .env("PGUSER", role)
            .env("PGDATABASE", &cluster.database)
            .env("PGCONNECT_TIMEOUT", "3")
            .env("PGAPPNAME", "first-cut")
            .env("LC_ALL", "C")
            .arg("--no-password");
        Ok(cmd)
    }
    fn quiet(cmd: &mut std::process::Command) -> Result<()> {
        use std::process::Stdio;
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Failure::Process)?;
        let deadline = std::time::Instant::now() + Duration::from_secs(300);
        loop {
            match child.try_wait() {
                Ok(Some(s)) => {
                    return if s.success() {
                        Ok(())
                    } else {
                        Err(Failure::Backup)
                    };
                }
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(80))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Failure::Backup);
                }
            }
        }
    }
    fn export(&self, dir: &Path, snapshot: &str) -> Result<()> {
        let bound = format!("--snapshot={snapshot}");
        for (tool, file, args) in [
            (
                "pg_dump",
                "core.dump",
                &["-Fc", "--lock-wait-timeout=2s", "--no-tablespaces", &bound][..],
            ),
            (
                "pg_dumpall",
                "globals.sql",
                &["--roles-only", "--no-role-passwords"][..],
            ),
        ] {
            let path = dir.join(file);
            create(&path)?;
            Self::quiet(
                self.tool(&self.source, &self.backup_role, tool)?
                    .args(args)
                    .arg("-f")
                    .arg(&path),
            )?;
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .and_then(|f| files::full_sync(&f))
                .map_err(|_| Failure::Backup)?;
        }
        Self::quiet(
            self.tool(&self.source, &self.backup_role, "pg_restore")?
                .arg("--list")
                .arg(dir.join("core.dump")),
        )
    }
    pub fn dump(&self, base: &Path, kind: &str) -> Result<String> {
        let target = base.join(kind);
        if !target.exists() {
            let stage = Temporary::dir(base)?;
            let tmp = stage.path();
            run(async {
                let mut source = self.source.clone();
                source.role = self.backup_role.clone();
                let pool = source.pool().await?;
                let mut tx = pool.begin().await.map_err(pg)?;
                sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                    .execute(&mut *tx)
                    .await
                    .map_err(pg)?;
                let id: String = sqlx::query_scalar("SELECT pg_export_snapshot()")
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(pg)?;
                self.export(tmp, &id)?;
                let audit = restore_check::snapshot(&mut tx).await?;
                save(&tmp.join("tables.json"), &audit)?;
                tx.commit().await.map_err(pg)
            })?;
            let pair = [
                hash(&tmp.join("core.dump"))?,
                hash(&tmp.join("globals.sql"))?,
                hash(&tmp.join("tables.json"))?,
            ];
            save(&tmp.join("pg.json"), &pair)?;
            std::fs::rename(tmp, &target).map_err(|_| Failure::Backup)?;
            sync_dir(base)?;
        }
        verify_dump(&target)
    }
    /// The restoration cluster must be a pristine, isolated installation
    /// initialized under a distinct bootstrap role. Never clean an existing DB.
    pub fn drill(&self, dir: &Path) -> Result<()> {
        if self.source.socket == self.restore.socket
            || self.source.port == self.restore.port
            || self.source.role == self.restore.role
        {
            return Err(Failure::Restore);
        }
        let sum = verify_dump(dir)?;
        let stamp = dir.join("restored.json");
        let (source_id, restore_id, done) = run(async {
            let from = self.source.pool().await?;
            let to = self.restore.pool().await?;
            let id = "SELECT system_identifier FROM pg_control_system()";
            let a: i64 = sqlx::query_scalar(id).fetch_one(&from).await.map_err(pg)?;
            let b: i64 = sqlx::query_scalar(id).fetch_one(&to).await.map_err(pg)?;
            let empty:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM pg_namespace WHERE nspname NOT IN ('public','information_schema') AND nspname NOT LIKE 'pg_%') AND NOT EXISTS(SELECT FROM pg_class WHERE relnamespace='public'::regnamespace) AND inet_server_addr() IS NULL").fetch_one(&to).await.map_err(pg)?;
            let bound = (sum.clone(), a, b);
            if a != b && stamp.exists() && json::<(String, i64, i64)>(&stamp)? == bound {
                return Ok((a, b, true));
            }
            if a == b || !empty {
                return Err(Failure::Restore);
            }
            Ok((a, b, false))
        })?;
        if done {
            return Ok(());
        }
        let t = &self.restore;
        let roles =
            std::fs::read_to_string(dir.join("globals.sql")).map_err(|_| Failure::Restore)?;
        run(async { restore_check::roles(&t.pool().await?, &t.role, &roles).await })?;
        Self::quiet(
            self.tool(t, &t.role, "pg_restore")?
                .args(["--exit-on-error", "--single-transaction", "-d", &t.database])
                .arg(dir.join("core.dump")),
        )?;
        run(async {
            let db = t.pool().await?;
            let ok:bool=sqlx::query_scalar("SELECT to_regclass('control.authority') IS NOT NULL AND to_regclass('app.tasks') IS NOT NULL AND NOT EXISTS(SELECT FROM pg_index WHERE NOT indisvalid)").fetch_one(&db).await.map_err(pg)?;
            if !ok {
                return Err(Failure::Restore);
            }
            let mut tx = db.begin().await.map_err(pg)?;
            let expected: restore_check::SnapshotAudit = json(&dir.join("tables.json"))?;
            if restore_check::snapshot(&mut tx).await? != expected {
                return Err(Failure::Restore);
            }
            // Rebind source OIDs exclusively inside the disposable target.
            sqlx::query("UPDATE control.principal p SET role_oid=r.oid FROM pg_roles r WHERE p.login=r.rolname")
                .execute(&mut *tx).await.map_err(pg)?;
            tx.commit().await.map_err(pg)?;
            restore_check::isolation(&db).await
        })?;
        save(&stamp, &(sum, source_id, restore_id))
    }
}
pub fn verify_dump(target: &Path) -> Result<String> {
    private(target, true)?;
    let pair: [String; 3] = json(&target.join("pg.json"))?;
    if pair
        != [
            hash(&target.join("core.dump"))?,
            hash(&target.join("globals.sql"))?,
            hash(&target.join("tables.json"))?,
        ]
    {
        return Err(Failure::Backup);
    }
    hash(&target.join("pg.json"))
}
