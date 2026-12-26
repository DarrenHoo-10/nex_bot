//! Counts and stable row digests captured from the exact snapshot exported
//! to pg_dump. No row values or credentials are written to the audit.
use super::*;
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeMap;

pub type Tables = BTreeMap<String, (i64, String)>;
pub async fn tables(conn: &mut PgConnection) -> Result<Tables> {
    sqlx::query("SET LOCAL row_security=off")
        .execute(&mut *conn)
        .await
        .map_err(|_| Failure::Restore)?;
    sqlx::query("SET LOCAL TIME ZONE 'UTC'")
        .execute(&mut *conn)
        .await
        .map_err(|_| Failure::Restore)?;
    sqlx::query("SET LOCAL statement_timeout='180s'")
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
    let mut result = Tables::new();
    for name in names {
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {name}"))
            .fetch_one(&mut *conn)
            .await
            .map_err(|_| Failure::Restore)?;
        let mut sum = ring::digest::Context::new(&ring::digest::SHA256);
        if count != 0
            && matches!(
                name.as_str(),
                "control.authority"
                    | "control.user_sessions"
                    | "control.identity_secrets"
                    | "app.tasks"
                    | "app.outbox"
                    | "app.users"
                    | "app.user_sessions"
                    | "app.secrets"
                    | "app.messages"
                    | "app.bots"
            )
        {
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
        result.insert(name, (count, digest(sum.finish().as_ref())));
    }
    if !result.contains_key("control.authority") || !result.contains_key("app.tasks") {
        return Err(Failure::Restore);
    }
    Ok(result)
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
    isolated(|db| async move {
        let snapshot = || async {
            let mut tx = db.admin.begin().await.unwrap();
            tables(&mut tx).await.unwrap()
        };
        let original = snapshot().await;
        assert!(original.len() > 20);
        isolation(&db.admin).await.unwrap();
        sqlx::query("UPDATE control.authority SET cut_epoch=cut_epoch+1 WHERE wid=$1")
            .bind(db.wid)
            .execute(&db.admin)
            .await
            .unwrap();
        let changed = snapshot().await;
        assert_eq!(
            original["control.authority"].0,
            changed["control.authority"].0
        );
        assert_ne!(
            original["control.authority"].1,
            changed["control.authority"].1
        );
    })
    .await
}
