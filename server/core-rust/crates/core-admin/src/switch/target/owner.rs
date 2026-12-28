//! Only the local PG owner can allocate and retire databases. This module
//! never accepts an operator-supplied database name or deletes a database.
use super::*;
use std::{
    io::Write,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const BIN: &str = "/opt/homebrew/opt/postgresql@17/bin";
const OWNER: &str = "nex_bootstrap";
const WRITERS: &str = "nex_edge,nex_workspace,nex_import_edge,nex_import_workspace,nex_shadow";

pub(super) fn create_sql(cut: Uuid) -> String {
    format!(
        "CREATE DATABASE {} WITH TEMPLATE template0 ALLOW_CONNECTIONS false",
        name(cut)
    )
}
pub(super) fn restrict_sql(cut: Uuid) -> String {
    let db = name(cut);
    format!(
        "BEGIN; REVOKE ALL ON DATABASE {db} FROM PUBLIC;
             ALTER DATABASE {db} SET nexbot.cut_id='{cut}';
             ALTER DATABASE {db} ALLOW_CONNECTIONS true; COMMIT;"
    )
}

pub(super) fn archive_sql(cut: Uuid, oid: i64, system: i64) -> String {
    let db = name(cut);
    format!("BEGIN READ WRITE;
        DO $check$ BEGIN
            IF current_database()<>'{db}' OR (SELECT oid::bigint FROM pg_database WHERE datname=current_database())<>{oid}
             OR (SELECT system_identifier FROM pg_control_system())<>{system}
             OR EXISTS(SELECT FROM control.authority WHERE phase NOT IN ('FROZEN','HOLD','NODE_ACTIVE') OR owner_boot IS NOT NULL)
            THEN RAISE EXCEPTION 'unconfirmed handoff'; END IF;
        END $check$;
        ALTER DATABASE {db} SET default_transaction_read_only=on;
        REVOKE CONNECT,CREATE,TEMPORARY ON DATABASE {db} FROM PUBLIC,{WRITERS};
        REVOKE UPDATE(phase,cut_id,cut_epoch,owner_boot) ON control.authority FROM nex_controller;
        REVOKE DELETE ON control.lease FROM nex_controller;
        REVOKE EXECUTE ON FUNCTION control.freeze(uuid,uuid,bigint) FROM nex_controller;
        COMMIT;
        SELECT pg_terminate_backend(pid,5000) FROM pg_stat_activity
          WHERE datname=current_database() AND pid<>pg_backend_pid() AND backend_type='client backend'
           AND usename NOT IN ('nex_return_reader','nex_backup');
        DO $check$ BEGIN
            IF EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database() AND pid<>pg_backend_pid()
                AND backend_type='client backend' AND usename NOT IN ('nex_return_reader','nex_backup'))
               OR EXISTS(SELECT FROM pg_roles WHERE rolname IN ('nex_edge','nex_workspace','nex_import_edge',
                     'nex_import_workspace','nex_shadow') AND has_database_privilege(oid,current_database(),'CONNECT'))
            THEN RAISE EXCEPTION 'target still writable'; END IF;
        END $check$;")
}

fn safe_install(root: &Path, site: &Site) -> Result<()> {
    let source = &site.postgres.source;
    if !cfg!(target_os = "macos")
        || root != Path::new(site.mode.targets().base).join("control")
        || site.postgres.bin != Path::new(BIN)
        || source.socket != Path::new(site.mode.targets().base).join("run/pg")
        || source.port != site.mode.targets().pg
        || source.role != "nex_controller"
    {
        return Err(Failure::InvalidConfig);
    }
    Ok(())
}

fn run(tool: &str, args: &[&str], input: &str, limit: Duration) -> Result<()> {
    let tag = format!("cut-admin-{}", Uuid::new_v4().simple());
    let result = run_tagged(tool, args, input, limit, &tag);
    if matches!(result, Err(Failure::Uncertain)) {
        // An interrupted local client may leave a server-side migration.
        // Address only this invocation on the fixed bootstrap socket.
        let cleanup=format!("SELECT pg_terminate_backend(pid,3000) FROM pg_stat_activity WHERE
            usename=current_user AND application_name='{tag}' AND pid<>pg_backend_pid();
            DO $verify$ BEGIN PERFORM pg_stat_clear_snapshot(); IF EXISTS(SELECT FROM pg_stat_activity WHERE usename=current_user AND application_name='{tag}')
            THEN RAISE EXCEPTION 'owner command still active'; END IF; END $verify$;");
        run_tagged(
            &format!("{BIN}/psql"),
            &[
                "-X",
                "-w",
                "-qAt",
                "-v",
                "ON_ERROR_STOP=1",
                "-U",
                OWNER,
                "-h",
                "/Users/Shared/nexbot-local/run/pg",
                "-p",
                "55432",
                "-d",
                "postgres",
            ],
            &cleanup,
            Duration::from_secs(8),
            "cut-owner-cancel",
        )?;
    }
    result
}
fn run_tagged(tool: &str, args: &[&str], input: &str, limit: Duration, tag: &str) -> Result<()> {
    let mut cmd = Command::new("/usr/bin/sudo");
    let shared = child::configure(&mut cmd);
    let mut child = cmd
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .args([
            "-n",
            "-u",
            "_nex_pg",
            "--",
            "/usr/bin/env",
            &format!("PGAPPNAME={tag}"),
            tool,
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Failure::Process)?;
    let mut stdin = child.stdin.take().ok_or(Failure::Process)?;
    let bytes = input.as_bytes().to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&bytes));
    let end = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() || !writer.join().is_ok_and(|result| result.is_ok()) {
                    return Err(Failure::Postgres);
                }
                return Ok(());
            }
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                child::terminate(&mut child, shared);
                return Err(Failure::Uncertain);
            }
        }
    }
}

fn sql(site: &Site, db: &str, statement: &str) -> Result<()> {
    if db != "postgres" && !managed(db) {
        return Err(Failure::InvalidConfig);
    }
    run(
        &format!("{BIN}/psql"),
        &[
            "-X",
            "-w",
            "-qAt",
            "-v",
            "ON_ERROR_STOP=1",
            "-U",
            OWNER,
            "-h",
            &format!("{}/run/pg", site.mode.targets().base),
            "-p",
            &site.mode.targets().pg.to_string(),
            "-d",
            db,
        ],
        statement,
        limits::OWNER,
    )
}

// Extend only the installer's existing named peer mappings. Workload roles
// cannot connect to the new database until its explicit CONNECT grants.
pub(super) fn hba(original: &str, cut: Uuid) -> Result<String> {
    let db = name(cut);
    let mut rules = Vec::new();
    for role in [
        "nex_bootstrap",
        "nex_controller",
        "nex_return_reader",
        "nex_backup",
        "nex_edge",
        "nex_workspace",
        "nex_import_edge",
        "nex_import_workspace",
        "nex_shadow",
    ] {
        let pattern = if role == OWNER {
            "postgres,nex_core"
        } else {
            "nex_core"
        };
        let expected = format!("local {pattern} {role} peer map=nex");
        if !original.lines().any(|line| line == expected) {
            return Err(Failure::InvalidConfig);
        }
        rules.push(format!("local {db} {role} peer map=nex"));
    }
    let generated = rules.join("\n") + "\n";
    if original.starts_with(&generated) {
        return Ok(original.to_string());
    }
    Ok(generated + original)
}

fn enable_peer(site: &Site, cut: Uuid) -> Result<()> {
    let file = Path::new(site.mode.targets().base).join("config/pg17/pg_hba.conf");
    files::private(&file, false)?;
    let before = fs::read_to_string(&file).map_err(|_| Failure::Permission)?;
    write_as(&file, &file, hba(&before, cut)?.as_bytes())?;
    sql(
        site,
        "postgres",
        "DO $gate$ BEGIN IF EXISTS(SELECT FROM pg_hba_file_rules WHERE error IS NOT NULL)
        OR NOT pg_reload_conf() THEN RAISE EXCEPTION 'peer configuration'; END IF; END $gate$;",
    )
}

// Reuse the installer's pinned grant plan. Only the three explicit database
// references change. Do not rewrite identifiers embedded in user data.
pub(super) fn grants(
    plan: &str,
    s: &State,
    accounts: &std::collections::BTreeMap<Uuid, String>,
) -> Result<String> {
    let database = name(s.cut_id);
    let mut out = plan.to_string();
    for (needle, replacement) in [
        (
            "current_database() <> 'nex_core'",
            format!("current_database() <> '{database}'"),
        ),
        (
            "ON DATABASE nex_core FROM PUBLIC",
            format!("ON DATABASE {database} FROM PUBLIC"),
        ),
        (
            "ON DATABASE nex_core TO nex_controller",
            format!("ON DATABASE {database} TO nex_controller"),
        ),
    ] {
        if out.matches(needle).count() != 1 {
            return Err(Failure::InvalidConfig);
        }
        out = out.replacen(needle, &replacement, 1);
    }
    if !out.contains(&s.wid.to_string())
        || !out.contains(&s.edge.to_string())
        || !out.trim_end().ends_with("COMMIT;")
        || out.contains('\\')
    {
        return Err(Failure::InvalidConfig);
    }
    out.truncate(out.rfind("COMMIT;").ok_or(Failure::InvalidConfig)?);
    for (wid, key) in accounts {
        if !valid_hash(key) || wid.is_nil() || *wid == s.wid || *wid == s.edge {
            return Err(Failure::Isolation);
        }
        out.push_str(&format!("INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
            SELECT '{wid}','{key}','personal',public_core_id FROM control.workspace WHERE wid='{}';\n",s.wid));
    }
    out.push_str(
        "ALTER ROLE nex_import_edge LOGIN;\nALTER ROLE nex_import_workspace LOGIN;\nCOMMIT;\n",
    );
    Ok(out)
}

pub(super) fn create(
    root: &Path,
    site: &Site,
    s: &State,
    before_create: impl FnOnce(i64) -> Result<()>,
) -> Result<(i64, i64)> {
    safe_install(root, site)?;
    let db = name(s.cut_id);
    if site.postgres.source.database != db || s.database_oid.is_some() || s.cut_id.is_nil() {
        return Err(Failure::Stale);
    }
    let file = root.join("grants.sql");
    files::private(&file, false)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if file
            .symlink_metadata()
            .map_err(|_| Failure::Permission)?
            .uid()
            != 0
        {
            return Err(Failure::Permission);
        }
    }
    let plan = grants(
        &fs::read_to_string(&file).map_err(|_| Failure::Permission)?,
        s,
        &s.accounts,
    )?;
    let base = site.mode.targets().base;
    let port = site.mode.targets().pg;
    let admin = format!("{base}/current/bin/core-admin");
    let migrations = format!("{base}/current/migrations");
    if !Path::new(&admin).is_file() || !Path::new(&migrations).is_dir() {
        return Err(Failure::InvalidConfig);
    }
    let mut template = site.postgres.source.clone();
    template.database = "nex_core".into();
    let system: i64 = postgres::run(async {
        sqlx::query_scalar("SELECT system_identifier FROM pg_control_system()")
            .fetch_one(&template.pool().await?)
            .await
            .map_err(postgres::pg)
    })?;
    // Configuration errors, cluster outages and name collisions must not
    // invalidate the cut. The durable intent is the final step before CREATE.
    let preflight = format!(
        "DO $check$ BEGIN IF current_setting('server_version_num')::int/10000<>17
          OR current_setting('data_directory')<>'{base}/pg17' OR inet_server_addr() IS NOT NULL
          OR (SELECT system_identifier FROM pg_control_system())<>{system}
          OR EXISTS(SELECT FROM pg_database WHERE datname='{db}')
          OR NOT (SELECT rolcreatedb OR rolsuper FROM pg_roles WHERE rolname=current_user)
          THEN RAISE EXCEPTION 'cluster or allocation mismatch'; END IF; END $check$;"
    );
    sql(site, "postgres", &preflight)?;
    before_create(system)?;
    sql(
        site,
        "postgres",
        &format!(
            "SELECT pg_advisory_lock(hashtextextended('{db}',0));\n{preflight}\n{};",
            create_sql(s.cut_id)
        ),
    )?;
    enable_peer(site, s.cut_id)?;
    sql(site, "postgres", &restrict_sql(s.cut_id))?;
    let url = format!(
        "CORE_RUST_MIGRATION_DATABASE_URL=postgresql://{OWNER}@localhost:{port}/{db}?host={base}/run/pg"
    );
    run(
        "/usr/bin/env",
        &[&url, &admin, "migrate", &migrations],
        "",
        limits::MIGRATE,
    )?;
    sql(site, &db, &plan)?;
    postgres::run(async {
        let pool = site.postgres.source.pool().await?;
        identity(&pool, s.cut_id).await
    })
}

pub(super) fn isolate_sql(cut: Uuid, system: i64) -> String {
    let db = name(cut);
    format!("BEGIN;
        DO $guard$ BEGIN
            IF (SELECT system_identifier FROM pg_control_system())<>{system}
                OR NOT EXISTS(SELECT FROM pg_database WHERE datname='{db}' AND datdba=current_user::regrole)
            THEN RAISE EXCEPTION 'wrong database owner or cluster'; END IF;
        END $guard$;
        REVOKE ALL ON DATABASE {db} FROM PUBLIC;
        DO $revoke$ DECLARE member name;
        BEGIN
          FOR member IN SELECT rolname FROM pg_roles WHERE rolname IN
            ('nex_controller','nex_backup','nex_return_reader','nex_edge','nex_workspace',
             'nex_import_edge','nex_import_workspace','nex_shadow')
          LOOP
            EXECUTE format('REVOKE ALL ON DATABASE {db} FROM %I',member);
          END LOOP;
        END $revoke$;
        ALTER DATABASE {db} SET default_transaction_read_only=on;
        ALTER DATABASE {db} ALLOW_CONNECTIONS false;
        COMMIT;
        SELECT pg_terminate_backend(pid,5000) FROM pg_stat_activity WHERE datname='{db}' AND pid<>pg_backend_pid();
        DO $verify$ BEGIN PERFORM pg_stat_clear_snapshot();
          IF EXISTS(SELECT FROM pg_stat_activity WHERE datname='{db}')
          OR NOT EXISTS(SELECT FROM pg_database d JOIN pg_db_role_setting r ON r.setdatabase=d.oid
             WHERE d.datname='{db}' AND NOT datallowconn AND r.setrole=0
               AND 'default_transaction_read_only=on'=ANY(r.setconfig))
          THEN RAISE EXCEPTION 'target not isolated'; END IF; END $verify$;")
}

pub(super) fn revoke_partial_sql(cut: Uuid, system: i64) -> String {
    let db = name(cut);
    format!("BEGIN READ WRITE;
        DO $guard$ BEGIN
          IF current_database()<>'{db}' OR (SELECT system_identifier FROM pg_control_system())<>{system}
             OR current_setting('nexbot.cut_id',true) IS DISTINCT FROM '{cut}'
          THEN RAISE EXCEPTION 'missing allocation marker'; END IF;
          IF to_regnamespace('control') IS NOT NULL AND EXISTS(SELECT FROM pg_roles WHERE rolname='nex_controller') THEN
            IF to_regclass('control.authority') IS NOT NULL THEN
              REVOKE UPDATE(phase,cut_id,cut_epoch,owner_boot) ON control.authority FROM nex_controller;
            END IF;
            IF to_regclass('control.lease') IS NOT NULL THEN
              REVOKE DELETE ON control.lease FROM nex_controller;
            END IF;
            IF to_regprocedure('control.freeze(uuid,uuid,bigint)') IS NOT NULL THEN
              REVOKE EXECUTE ON FUNCTION control.freeze(uuid,uuid,bigint) FROM nex_controller;
            END IF;
          END IF;
        END $guard$;
        COMMIT;")
}

/// A crash may precede CREATE, leave a closed template, or interrupt a
/// migration. Never reopen a closed target. No command adopts it for import.
pub(super) fn quarantine(root: &Path, site: &Site, s: &State) -> Result<()> {
    safe_install(root, site)?;
    if !s.allocation_uncertain() || s.switched || s.pg_touched || s.rollback_id.is_none() {
        return Err(Failure::Stale);
    }
    let db = name(s.cut_id);
    let system = s.pg_system_id.ok_or(Failure::Stale)?;
    let revoke = revoke_partial_sql(s.cut_id, system);
    let isolate = isolate_sql(s.cut_id, system);
    sql(
        site,
        "postgres",
        &format!(
            r"SELECT pg_advisory_lock(hashtextextended('{db}',0));
DO $guard$ BEGIN IF (SELECT system_identifier FROM pg_control_system())<>{system}
  THEN RAISE EXCEPTION 'wrong cluster'; END IF; END $guard$;
SELECT EXISTS(SELECT FROM pg_database WHERE datname='{db}') AS found,
       EXISTS(SELECT FROM pg_database WHERE datname='{db}' AND datallowconn) AS available \gset
\if :found
\if :available
\connect {db}
{revoke}
\connect postgres
\endif
{isolate}
\endif
"
        ),
    )
}

pub(super) fn retire(root: &Path, site: &Site, s: &State) -> Result<()> {
    safe_install(root, site)?;
    let db = name(s.cut_id);
    if s.rollback_id.is_none() || site.postgres.source.database != db {
        return Err(Failure::Stale);
    }
    sql(
        site,
        &db,
        &archive_sql(
            s.cut_id,
            s.database_oid.ok_or(Failure::Stale)?,
            s.pg_system_id.ok_or(Failure::Stale)?,
        ),
    )
}

// Compare the entire bootstrap inventory so interrupted retries cannot adopt
// an unrelated row. Only the two authorities may exist at this point.
pub(super) fn roster_sql(s: &State) -> Result<String> {
    s.check_roster()?;
    let prepared = s.prepared_accounts.as_ref().ok_or(Failure::Stale)?;
    // All keys are UUIDs and values validated lowercase SHA-256. No issuer,
    // subject, path or other untrusted string is substituted in this command.
    let before = serde_json::to_string(prepared).map_err(|_| Failure::Stale)?;
    let after = serde_json::to_string(&s.accounts).map_err(|_| Failure::Stale)?;
    let main = s.wid;
    let edge = s.edge;
    let db = name(s.cut_id);
    let oid = s.database_oid.ok_or(Failure::Stale)?;
    let system = s.pg_system_id.ok_or(Failure::Stale)?;
    let epoch = s.cut_epoch;
    let cut = s.cut_id;
    Ok(format!("BEGIN;
        SET LOCAL lock_timeout='2s';
        LOCK TABLE control.authority,control.workspace,control.import_batch IN SHARE ROW EXCLUSIVE MODE;
        DO $roster$
        DECLARE prior jsonb := '{before}'; approved jsonb := '{after}'; present jsonb;
        BEGIN
          IF current_database() <> '{db}'
            OR (SELECT oid::bigint FROM pg_database WHERE datname=current_database()) <> {oid}
            OR (SELECT system_identifier FROM pg_control_system()) <> {system}
            OR EXISTS(SELECT FROM control.import_batch)
            OR (SELECT count(*) FROM control.authority)<>2
            OR (SELECT count(*) FROM control.authority WHERE wid IN ('{main}','{edge}')
                AND owner_boot IS NULL AND first_write_at IS NULL AND
                ((phase IN ('HOLD','NODE_ACTIVE') AND cut_epoch < {epoch})
                OR (phase='IMPORTING' AND cut_id='{cut}' AND cut_epoch={epoch}))) <> 2
          THEN RAISE EXCEPTION 'wrong cut or imported'; END IF;
          SELECT coalesce(jsonb_object_agg(wid,legacy_key),'{{}}') INTO present FROM control.workspace
              WHERE wid NOT IN ('{main}','{edge}');
          IF present <> prior AND present <> approved THEN RAISE EXCEPTION 'unexpected roster'; END IF;
          DELETE FROM control.workspace w WHERE w.wid NOT IN ('{main}','{edge}')
             AND prior->>w.wid::text=w.legacy_key AND NOT (approved ? w.wid::text);
          INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
             SELECT r.key::uuid,r.value,'personal',w.public_core_id FROM jsonb_each_text(approved) r
             CROSS JOIN control.workspace w WHERE w.wid='{main}'
             ON CONFLICT(wid) DO NOTHING;
          SELECT coalesce(jsonb_object_agg(wid,legacy_key),'{{}}') INTO present FROM control.workspace
              WHERE wid NOT IN ('{main}','{edge}');
          IF present <> approved THEN RAISE EXCEPTION 'roster mismatch'; END IF;
        END $roster$;
        COMMIT;"))
}

pub(super) fn reconcile(root: &Path, site: &Site, s: &State) -> Result<()> {
    safe_install(root, site)?;
    sql(site, &name(s.cut_id), &roster_sql(s)?)
}
