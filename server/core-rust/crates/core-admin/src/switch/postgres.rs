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
    pub cursor: i64,
    pub privacy: i64,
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
    if s.database_oid.is_some() {
        target::verify(pool, s).await?;
    }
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
    let floor: Option<(i64, i64)> =
        sqlx::query_as("SELECT cursor_value,privacy_epoch FROM app.sync_head WHERE wid=$1")
            .bind(s.wid)
            .fetch_optional(&mut *tx)
            .await
            .map_err(pg)?;
    if floor.is_none() && s.work_live_ms.is_some() {
        return Err(Failure::Ledger);
    }
    let (cursor, privacy) = floor.unwrap_or_default();
    tx.commit().await.map_err(pg)?;
    Ok(ScopedSeals {
        cursor,
        privacy,
        edge: edge_rows.into_iter().collect(),
        workspace: work_rows.into_iter().collect(),
    })
}
/// Called after the two freezes commit. Scope by both database and the
/// registered role OID, never by a process name shared with another cut.
pub(crate) async fn disconnect_writers(pool: &PgPool) -> Result<()> {
    const ACTIVE: &str = "SELECT a.pid FROM pg_stat_activity a JOIN control.principal p
       ON a.usesysid=p.role_oid AND a.usename=p.login
       WHERE a.datname=current_database() AND a.pid<>pg_backend_pid()
       AND p.purpose IN ('runtime','edge','import','shadow')";
    let end = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let pids: Vec<i32> = sqlx::query_scalar(ACTIVE)
            .fetch_all(pool)
            .await
            .map_err(pg)?;
        if pids.is_empty() {
            return Ok(());
        }
        if std::time::Instant::now() >= end {
            return Err(Failure::SingleWriter);
        }
        sqlx::query(&format!(
            "SELECT pg_terminate_backend(pid) FROM ({ACTIVE}) AS active WHERE pid=ANY($1)"
        ))
        .bind(&pids)
        .execute(pool)
        .await
        .map_err(pg)?;
        tokio::time::sleep(Duration::from_millis(75)).await;
    }
}
pub(crate) fn pg(error: sqlx::Error) -> Failure {
    match error {
        sqlx::Error::Io(_)
        | sqlx::Error::PoolTimedOut
        | sqlx::Error::PoolClosed
        | sqlx::Error::Protocol(_)
        | sqlx::Error::WorkerCrashed => Failure::Postgres,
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
                    || code.starts_with("53")
                    || code.starts_with("58")
                    || code.starts_with("XX")
                    || matches!(
                        code.as_ref(),
                        "55P03" | "57014" | "57P01" | "57P02" | "57P03"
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

/// PostgreSQL can warn and skip an unauthorized table while returning success.
/// Fail during preflight, while the original Node is still serving traffic.
pub async fn analysis_preflight(pool: &PgPool) -> Result<()> {
    let ready: bool = sqlx::query_scalar(
        "SELECT current_setting('track_counts')='on'
             AND has_table_privilege('control.import_chunk','SELECT')
             AND count(DISTINCT n.nspname)=2
             AND bool_and(has_table_privilege(c.oid,'MAINTAIN'))
           FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
          WHERE c.relkind IN ('r','p') AND n.nspname IN ('control','app')",
    )
    .fetch_one(pool)
    .await
    .map_err(pg)?;
    if !ready {
        return Err(Failure::Statistics);
    }
    Ok(())
}

async fn sealed(conn: &mut sqlx::PgConnection, s: &State, public: bool) -> Result<()> {
    let proof = s.import_for(public)?;
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM control.import_batch WHERE wid=$1 AND batch_id=$2
           AND cut_id=$3 AND cut_epoch=$4 AND snapshot=decode($5,'hex') AND state='sealed')",
    )
    .bind(proof.wid)
    .bind(proof.batch)
    .bind(s.cut_id)
    .bind(s.cut_epoch as i64)
    .bind(if public {
        &proof.source_hash
    } else {
        proof.prepared_hash.as_ref().ok_or(Failure::Import)?
    })
    .fetch_one(conn)
    .await
    .map_err(pg)?;
    if !valid {
        return Err(Failure::Import);
    }
    Ok(())
}

// Include empty targets and trigger-maintained tables in the scope. A split
// mapping can also write to the other schema. Only catalog-quoted names, never
// the importer's text, may enter the ANALYZE command.
struct Relations {
    names: Vec<String>,
    digest: String,
    oldest_us: i64,
}
async fn relations(conn: &mut sqlx::PgConnection, s: &State, public: bool) -> Result<Relations> {
    let proof = s.import_for(public)?;
    let rows: Vec<(i64, String, Option<i64>, bool)> = sqlx::query_as(
        "WITH extra AS MATERIALIZED (
           SELECT DISTINCT replace(split_part(source,':',-1),chr(34),'') AS dest
           FROM control.import_chunk WHERE wid=$1 AND batch_id=$2
         )
         SELECT c.oid::bigint,pg_catalog.format('%I.%I',n.nspname,c.relname),
                (extract(epoch FROM st.last_analyze)*1000000)::bigint,
                has_table_privilege(c.oid,'MAINTAIN') AND current_setting('track_counts')='on'
           FROM pg_catalog.pg_class c
           JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
           LEFT JOIN pg_catalog.pg_stat_all_tables st ON st.relid=c.oid
          WHERE c.relkind IN ('r','p') AND n.nspname IN ('control','app')
            AND (n.nspname=$3 OR n.nspname||'.'||c.relname IN (SELECT dest FROM extra)
                 OR (n.nspname='app' AND c.relname::text IN (SELECT dest FROM extra)))
          ORDER BY c.oid",
    )
    .bind(proof.wid)
    .bind(proof.batch)
    .bind(if public { "control" } else { "app" })
    .fetch_all(conn)
    .await
    .map_err(pg)?;
    if rows.is_empty() || rows.iter().any(|row| !row.3) {
        return Err(Failure::Statistics);
    }
    let ids: Vec<_> = rows.iter().map(|(id, name, ..)| (*id, name)).collect();
    let fingerprint = digest(&serde_json::to_vec(&ids).map_err(|_| Failure::Statistics)?);
    let oldest_us = rows.iter().map(|v| v.2.unwrap_or(0)).min().unwrap_or(0);
    Ok(Relations {
        digest: fingerprint,
        names: rows.into_iter().map(|v| v.1).collect(),
        oldest_us,
    })
}

async fn verify_analysis(
    conn: &mut sqlx::PgConnection,
    s: &State,
    public: bool,
    analysis: &Analysis,
) -> Result<()> {
    analysis.check(s.import_for(public)?)?;
    let observed = relations(conn, s, public).await?;
    if observed.digest != analysis.relation_digest
        || observed.names.len() as u64 != analysis.tables
        || observed.oldest_us < analysis.started_us
    {
        return Err(Failure::Statistics);
    }
    Ok(())
}

/// Run outside the authority transaction: sampling must never hold the
/// gateway's writer lock. Only the short final catalog check runs under lock.
pub async fn analyze(
    pool: &PgPool,
    s: &State,
    public: bool,
    remaining_ms: u64,
) -> Result<Analysis> {
    let start = std::time::Instant::now();
    if s.database_oid.is_some() {
        target::verify(pool, s).await?;
    }
    if remaining_ms == 0 {
        return Err(Failure::Window);
    }
    let proof = s.import_for(public)?;
    let mut conn = pool.acquire().await.map_err(pg)?;
    conn.close_on_drop();
    let (system, ready): (i64, bool) = sqlx::query_as(
        "SELECT system_identifier,EXISTS(SELECT FROM control.authority WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3
            AND phase='IMPORTING' AND owner_boot IS NULL AND first_write_at IS NULL) FROM pg_control_system()"
    )
    .bind(proof.wid).bind(s.cut_id).bind(s.cut_epoch as i64)
    .fetch_one(&mut *conn).await.map_err(pg)?;
    if s.pg_system_id != Some(system) || !ready {
        return Err(Failure::Stale);
    }
    sealed(&mut conn, s, public).await?;
    let set = relations(&mut conn, s, public).await?;
    let left = remaining_ms.saturating_sub(start.elapsed().as_millis() as u64);
    if left == 0 {
        return Err(Failure::Window);
    }
    sqlx::query("SELECT set_config('statement_timeout',$1,false)")
        .bind(format!("{left}ms"))
        .execute(&mut *conn)
        .await
        .map_err(pg)?;
    let started_us: i64 =
        sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp())*1000000)::bigint")
            .fetch_one(&mut *conn)
            .await
            .map_err(pg)?;
    sqlx::query(&format!("ANALYZE {}", set.names.join(",")))
        .execute(&mut *conn)
        .await
        .map_err(pg)?;
    sqlx::query("SELECT pg_stat_force_next_flush()")
        .execute(&mut *conn)
        .await
        .map_err(pg)?;
    let mut proof = Analysis {
        batch: proof.batch,
        wid: proof.wid,
        tables: set.names.len() as u64,
        relation_digest: set.digest,
        started_us,
        elapsed_ms: 0,
    };
    verify_analysis(&mut conn, s, public, &proof).await?;
    proof.elapsed_ms = start.elapsed().as_millis() as u64;
    Ok(proof)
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
        sealed(&mut tx, s, public).await?;
        let analysis = s.analysis_for(public)?;
        match phase.as_str() {
            "IMPORTING" => {
                verify_analysis(&mut tx, s, public, analysis).await?;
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
        let shared = child::configure(cmd);
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Failure::Process)?;
        let deadline = std::time::Instant::now() + limits::BACKUP;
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
                    child::terminate(&mut child, shared);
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
