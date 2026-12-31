//! Catalog-driven row counts, content digests, and sequence positions captured
//! from the exact snapshot exported to pg_dump. No row values or credentials
//! are written to the audit.
use super::*;
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotAudit {
    pub tables: BTreeMap<String, (i64, String)>,
    pub sequences: BTreeMap<String, (i64, bool)>,
}

pub async fn snapshot(conn: &mut PgConnection) -> Result<SnapshotAudit> {
    sqlx::query("SET LOCAL row_security=off")
        .execute(&mut *conn)
        .await
        .map_err(|_| Failure::Restore)?;
    sqlx::query("SET LOCAL TIME ZONE 'UTC'")
        .execute(&mut *conn)
        .await
        .map_err(|_| Failure::Restore)?;
    sqlx::query("SET LOCAL statement_timeout='300s'")
        .execute(&mut *conn)
        .await
        .map_err(|_| Failure::Restore)?;
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I.%I',n.nspname,c.relname)
        FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
        WHERE n.nspname IN ('app','control') AND c.relkind='r' ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(|_| Failure::Restore)?;
    let mut tables = BTreeMap::new();
    for name in names {
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {name}"))
            .fetch_one(&mut *conn)
            .await
            .map_err(|_| Failure::Restore)?;
        let mut sum = ring::digest::Context::new(&ring::digest::SHA256);
        if count != 0 {
            let query = format!(
                "DECLARE audit_rows NO SCROLL CURSOR FOR
                SELECT sha256(convert_to(to_jsonb(t)::text,'UTF8')) FROM {name} t ORDER BY 1"
            );
            sqlx::query(&query)
                .execute(&mut *conn)
                .await
                .map_err(|_| Failure::Restore)?;
            let mut seen = 0;
            loop {
                let rows: Vec<Vec<u8>> = sqlx::query_scalar("FETCH FORWARD 1024 FROM audit_rows")
                    .fetch_all(&mut *conn)
                    .await
                    .map_err(|_| Failure::Restore)?;
                if rows.is_empty() {
                    break;
                }
                seen += rows.len() as i64;
                for row in rows {
                    sum.update(&row);
                }
            }
            sqlx::query("CLOSE audit_rows")
                .execute(&mut *conn)
                .await
                .map_err(|_| Failure::Restore)?;
            if seen != count {
                return Err(Failure::Restore);
            }
        }
        tables.insert(name, (count, digest(sum.finish().as_ref())));
    }
    let seq_names: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I.%I',n.nspname,c.relname)
        FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
        WHERE n.nspname IN ('app','control') AND c.relkind='S' ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(|_| Failure::Restore)?;
    let mut sequences = BTreeMap::new();
    for seq in seq_names {
        let state: (i64, bool) =
            sqlx::query_as(&format!("SELECT last_value, is_called FROM {seq}"))
                .fetch_one(&mut *conn)
                .await
                .map_err(|_| Failure::Restore)?;
        sequences.insert(seq, state);
    }
    if !tables.contains_key("control.authority")
        || !tables.contains_key("app.tasks")
        || !tables.contains_key("app.message")
    {
        return Err(Failure::Restore);
    }
    Ok(SnapshotAudit { tables, sequences })
}

// Never execute arbitrary globals.sql or a tablespace path. The fresh drill
// cluster needs role names for ownership and ACLs, not original superusers,
// passwords or inherited cluster-wide privileges.
pub fn role_names(sql: &str) -> Result<Vec<String>> {
    let mut roles = Vec::new();
    for line in sql.lines().map(str::trim) {
        if line.to_ascii_uppercase().contains("TABLESPACE") {
            return Err(Failure::Restore);
        }
        if let Some(name) = line.strip_prefix("CREATE ROLE ") {
            let name = name
                .strip_suffix(';')
                .ok_or(Failure::Restore)?
                .trim_matches('"');
            if name.is_empty()
                || name.len() > 63
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || name.starts_with("pg_")
            {
                return Err(Failure::Restore);
            }
            roles.push(name.to_string());
        }
    }
    if roles.is_empty() {
        return Err(Failure::Restore);
    }
    Ok(roles)
}
pub async fn roles(pool: &PgPool, bootstrap: &str, sql: &str) -> Result<()> {
    let mut tx = pool.begin().await.map_err(|_| Failure::Restore)?;
    for role in role_names(sql)? {
        if role == bootstrap {
            continue;
        }
        let query = format!(r#"CREATE ROLE "{role}" NOLOGIN NOSUPERUSER NOBYPASSRLS"#);
        sqlx::query(&query)
            .execute(&mut *tx)
            .await
            .map_err(|_| Failure::Restore)?;
    }
    tx.commit().await.map_err(|_| Failure::Restore)
}

pub async fn isolation(pool: &PgPool) -> Result<()> {
    let roles: Vec<(String, Uuid, String)> = sqlx::query_as(
        "SELECT p.login::text,p.wid,p.purpose
        FROM control.principal p JOIN pg_roles r ON r.rolname=p.login
        WHERE p.purpose IN ('runtime','edge') AND NOT r.rolsuper AND NOT r.rolbypassrls",
    )
    .fetch_all(pool)
    .await
    .map_err(|_| Failure::Isolation)?;
    if !roles.iter().any(|r| r.2 == "runtime") || !roles.iter().any(|r| r.2 == "edge") {
        return Err(Failure::Isolation);
    }
    for (role, wid, purpose) in roles {
        let table = if purpose == "edge" {
            "control.identity_effect"
        } else {
            "app.users"
        };
        let own: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table} WHERE wid=$1"))
            .bind(wid)
            .fetch_one(pool)
            .await
            .map_err(|_| Failure::Isolation)?;
        let mut tx = pool.begin().await.map_err(|_| Failure::Isolation)?;
        let assume: String =
            sqlx::query_scalar("SELECT format('SET LOCAL SESSION AUTHORIZATION %I',$1::text)")
                .bind(&role)
                .fetch_one(&mut *tx)
                .await
                .map_err(|_| Failure::Isolation)?;
        sqlx::query(&assume)
            .execute(&mut *tx)
            .await
            .map_err(|_| Failure::Isolation)?;
        for (scope, count) in [(wid, own), (Uuid::new_v4(), 0)] {
            sqlx::query("SELECT set_config('app.wid',$1,true)")
                .bind(scope.to_string())
                .execute(&mut *tx)
                .await
                .map_err(|_| Failure::Isolation)?;
            let query = format!(
                "SELECT row_security_active('{table}'),control.allowed(app.current_wid(),ARRAY[$1::text]),(SELECT count(*) FROM {table})"
            );
            let check: (bool, bool, i64) = sqlx::query_as(&query)
                .bind(&purpose)
                .fetch_one(&mut *tx)
                .await
                .map_err(|_| Failure::Isolation)?;
            if check != (true, scope == wid, count) {
                return Err(Failure::Isolation);
            }
        }
        tx.rollback().await.map_err(|_| Failure::Isolation)?;
    }
    Ok(())
}

#[test]
fn globals_do_not_execute_bootstrap_or_tablespace_sql() {
    assert_eq!(
        role_names("CREATE ROLE postgres;\nALTER ROLE postgres SUPERUSER;\nCREATE ROLE _work;")
            .unwrap(),
        ["postgres", "_work"]
    );
    assert!(role_names("CREATE ROLE alice;\nCREATE TABLESPACE x LOCATION '/other';").is_err());
}

#[tokio::test]
async fn restore_checks_every_table_key_content_and_real_restricted_roles() {
    use core_store::postgres::fixture::isolated;
    use sqlx::{
        Executor,
        postgres::{PgConnectOptions, PgPoolOptions},
    };
    isolated(|db| async move {
        let capture = || async {
            let mut tx = db.admin.begin().await.unwrap();
            snapshot(&mut tx).await.unwrap()
        };
        let original = capture().await;
        assert!(original.tables.len() > 100);
        for key in [
            "control.authority",
            "control.protection_commit",
            "app.tasks",
            "app.message",
            "app.conversation_episodes",
            // The audit digests physical leaves once, never the parent again.
            "app.assistant_memory_refs_short",
            "app.assistant_memory_refs_long",
            "app.session_event",
            "app.protection_commit",
            "app.vault_items",
        ] {
            assert!(original.tables.contains_key(key), "missing catalog table {key}");
        }
        assert!(
            !original.sequences.is_empty(),
            "catalog must track app/control sequences"
        );
        isolation(&db.admin).await.unwrap();

        // Reproduces P1-5: mutating app.message (previously skipped due to app.messages typo)
        // and advancing a sequence MUST both change the SnapshotAudit.
        let seq_name = original.sequences.keys().next().unwrap().clone();
        {
            let mut tx = db.admin.begin().await.unwrap();
            sqlx::query("SET LOCAL session_replication_role = 'replica'")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,legacy_seq) VALUES($1,'m1','b1','u1',1,'user','message','src1','hello',1,1)")
                .bind(db.wid)
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        let after_insert = capture().await;
        assert_eq!(after_insert.tables["app.message"].0, original.tables["app.message"].0 + 1);
        assert_ne!(after_insert.tables["app.message"].1, original.tables["app.message"].1);

        // In-place content change with identical row count must change app.message digest.
        {
            let mut tx = db.admin.begin().await.unwrap();
            sqlx::query("SET LOCAL session_replication_role = 'replica'")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("UPDATE app.message SET content='tampered' WHERE wid=$1 AND id='m1'")
                .bind(db.wid)
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        let after_update = capture().await;
        assert_eq!(after_update.tables["app.message"].0, after_insert.tables["app.message"].0);
        assert_ne!(after_update.tables["app.message"].1, after_insert.tables["app.message"].1);

        // Advancing a sequence must change SnapshotAudit.sequences.
        sqlx::query(&format!("SELECT nextval('{seq_name}')"))
            .execute(&db.admin)
            .await
            .unwrap();
        let after_seq = capture().await;
        assert_ne!(after_seq.sequences[&seq_name], original.sequences[&seq_name]);

        // Verify a real non-superuser backup role (pg_read_all_data + BYPASSRLS)
        // can audit all app/control tables and sequences.
        let role = format!("switch_bak_{}", Uuid::new_v4().simple());
        let pass = format!("p_{}", Uuid::new_v4().simple());
        let db_name = db.admin.connect_options().get_database().unwrap().to_owned();
        db.admin
            .execute(
                format!(
                    "CREATE ROLE {role} LOGIN NOSUPERUSER BYPASSRLS PASSWORD '{pass}';
                     GRANT pg_read_all_data TO {role};
                     GRANT CONNECT ON DATABASE \"{db_name}\" TO {role};"
                )
                .as_str(),
            )
            .await
            .unwrap();
        let admin_opts = db.admin.connect_options();
        let bak_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(
                PgConnectOptions::new()
                    .host(admin_opts.get_host())
                    .port(admin_opts.get_port())
                    .database(&db_name)
                    .username(&role)
                    .password(&pass),
            )
            .await
            .unwrap();
        let mut btx = bak_pool.begin().await.unwrap();
        let backup_view = snapshot(&mut btx).await;
        btx.commit().await.unwrap();
        bak_pool.close().await;
        db.admin
            .execute(format!("DROP OWNED BY {role}; DROP ROLE {role}").as_str())
            .await
            .unwrap();

        assert_eq!(backup_view.unwrap(), after_seq);
    })
    .await
}
