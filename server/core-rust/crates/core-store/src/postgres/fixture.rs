//! Synthetic fixtures only. The supplied database is used for CREATE/DROP,
//! never for migrations. All test objects have fresh, unguessable names.
use super::*;
use sqlx::{Executor, postgres::PgConnectOptions};
use std::{path::Path, str::FromStr};
use tokio::time::Instant;

pub struct Database {
    pub admin: PgPool,
    pub wid: Uuid,
    pub cut: Uuid,
    pub runtime: PgPool,
    pub edge: PgPool,
    pub shadow: PgPool,
    pub single: PgPool,
    pub other: PgStore,
    pub import: PgPool,
    pub permit: Permit,
    options: PgConnectOptions,
    extra_roles: Arc<std::sync::Mutex<Vec<String>>>,
}

pub fn call() -> Call {
    Call {
        deadline: Instant::now() + Duration::from_secs(5),
        cancel: CancellationToken::new(),
    }
}
impl Database {
    pub async fn store(&self) -> PgStore {
        PgStore::from_pool(self.runtime.clone(), self.permit.clone())
            .await
            .expect("store")
    }
    pub async fn shadow_store(&self) -> PgStore {
        PgStore::from_pool(self.shadow.clone(), self.permit.clone())
            .await
            .expect("shadow")
    }
    pub async fn single_store(&self) -> PgStore {
        PgStore::from_pool(self.single.clone(), self.permit.clone())
            .await
            .expect("single")
    }
    pub async fn fresh_store(&self) -> PgStore {
        PgStore::from_pool(
            self.runtime.clone(),
            Permit {
                revoked: CancellationToken::new(),
                ..self.permit.clone()
            },
        )
        .await
        .expect("fresh")
    }
    pub async fn edge_store(&self) -> PgStore {
        PgStore::from_pool(self.edge.clone(), self.permit.clone())
            .await
            .expect("edge")
    }
    pub async fn fresh_edge_store(&self) -> PgStore {
        PgStore::from_pool(
            self.edge.clone(),
            Permit {
                revoked: CancellationToken::new(),
                ..self.permit.clone()
            },
        )
        .await
        .expect("fresh_edge")
    }
    pub fn track_role(&self, name: impl Into<String>) {
        self.extra_roles
            .lock()
            .expect("extra_roles lock")
            .push(name.into());
    }
    pub(crate) async fn role_pool(&self, wid: Uuid, name: &str, purpose: &str) -> PgPool {
        self.track_role(name);
        as_role(&self.admin, self.options.clone(), wid, name, purpose).await
    }
    pub async fn shared_role_pool(
        &self,
        wids: &[Uuid],
        name: &str,
        max_connections: u32,
    ) -> PgPool {
        self.track_role(name);
        self.admin
            .execute(format!("CREATE ROLE {name} NOLOGIN NOSUPERUSER NOBYPASSRLS").as_str())
            .await
            .expect("create shared role");
        for &wid in wids {
            sqlx::query("SELECT control.provision_shared($1,$2::text::name)")
                .bind(wid)
                .bind(name)
                .execute(&self.admin)
                .await
                .expect("provision shared");
        }
        self.pool_for_role(name, max_connections)
    }
    pub fn pool_for_role(&self, name: &str, max_connections: u32) -> PgPool {
        let sql = format!("SET SESSION AUTHORIZATION {name}");
        PgPoolOptions::new()
            .max_connections(max_connections)
            .after_connect(move |conn, _| {
                let sql = sql.clone();
                Box::pin(async move {
                    conn.execute(sql.as_str()).await?;
                    Ok(())
                })
            })
            .connect_lazy_with(self.options.clone())
    }
    pub async fn phase(&self, value: &str) {
        sqlx::query("UPDATE control.authority SET phase=$1,owner_boot=NULL WHERE wid=$2")
            .bind(value)
            .bind(self.wid)
            .execute(&self.admin)
            .await
            .expect("phase");
    }
    pub async fn seed_queries<'q>(
        &self,
        store: &PgStore,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        queries: impl IntoIterator<Item = sqlx::query::Query<'q, Postgres, sqlx::postgres::PgArguments>>,
    ) {
        let mut tx = store.write(ctx, fence).await.expect("seed write");
        for query in queries {
            query.execute(tx.connection()).await.expect("seed query");
        }
        tx.commit_sync().await.expect("seed commit");
    }
    pub async fn seed(
        &self,
        store: &PgStore,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        sql: &str,
    ) {
        let mut tx = store.write(ctx, fence).await.expect("seed write");
        tx.sql.execute(sql).await.expect("seed SQL");
        tx.commit_sync().await.expect("seed commit");
    }
}

fn options(url: &str) -> PgConnectOptions {
    let options = PgConnectOptions::from_str(url)
        .unwrap_or_else(|_| panic!("invalid test database configuration"));
    assert!(
        options
            .get_database()
            .is_some_and(|s| s.to_ascii_lowercase().contains("test"))
            && matches!(options.get_host(), "127.0.0.1" | "localhost" | "::1"),
        "refusing non-local or non-test database"
    );
    options
}

async fn as_role(
    admin: &PgPool,
    options: PgConnectOptions,
    wid: Uuid,
    name: &str,
    purpose: &str,
) -> PgPool {
    admin
        .execute(format!("CREATE ROLE {name} NOLOGIN NOSUPERUSER NOBYPASSRLS").as_str())
        .await
        .expect("create role");
    sqlx::query("SELECT control.provision($1,$2::text::name,$3)")
        .bind(wid)
        .bind(name)
        .bind(purpose)
        .execute(admin)
        .await
        .expect("provision");
    let sql = format!("SET SESSION AUTHORIZATION {name}");
    PgPoolOptions::new()
        .max_connections(if name.ends_with("_single") { 1 } else { 5 })
        .after_connect(move |conn, _| {
            let sql = sql.clone();
            Box::pin(async move {
                conn.execute(sql.as_str()).await?;
                Ok(())
            })
        })
        // A case only needs a subset of roles. Avoid holding unused server
        // connections for every isolated database during parallel tests.
        .connect_lazy_with(options)
}

pub async fn isolated<F: Future<Output = ()> + Send + 'static>(
    case: impl FnOnce(Database) -> F + Send + 'static,
) {
    isolated_sources(case, None).await
}

/// D26 unit tests can supply an in-memory Sources port. Those documents
/// have no D27 body rows. Exercise D26's supported standalone schema there
/// and reserve isolated() for every test backed by real D27 sources.
pub async fn isolated_with_memory_double<F: Future<Output = ()> + Send + 'static>(
    case: impl FnOnce(Database) -> F + Send + 'static,
) {
    // The later source-index and sweep migrations depend on D27 tables
    // and on message.archive_redaction from 0847. Full fixtures run them all.
    isolated_sources(case, Some(|v| matches!(v, 830..=847 | 1035..=1039))).await
}
/// Provision the real fixture roles before installing the probe migration.
#[cfg(test)]
pub(super) async fn before_probe_use<F: Future<Output = ()> + Send + 'static>(
    case: impl FnOnce(Database) -> F + Send + 'static,
) {
    isolated_sources(case, Some(|v| v == 997)).await
}
/// Provision roles at dev's latest migration (1050) before applying 1061_cli_team_handoff.sql.
#[cfg(test)]
pub(crate) async fn before_team_handoff<F: Future<Output = ()> + Send + 'static>(
    case: impl FnOnce(Database) -> F + Send + 'static,
) {
    isolated_sources(case, Some(|v| v >= 1061)).await
}

async fn isolated_sources<F: Future<Output = ()> + Send + 'static>(
    case: impl FnOnce(Database) -> F + Send + 'static,
    omit: Option<fn(i64) -> bool>,
) {
    let Ok(url) = std::env::var("CORE_RUST_TEST_DATABASE_URL") else {
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr(),
            "SKIP PostgreSQL: CORE_RUST_TEST_DATABASE_URL unset"
        );
        return;
    };
    let base = options(&url);
    let root = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(base.clone())
        .await
        .unwrap_or_else(|_| panic!("test connection"));
    let empty:bool=sqlx::query_scalar("SELECT current_database()=$1 AND NOT EXISTS(SELECT FROM pg_class c
        JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname NOT LIKE 'pg_%' AND n.nspname<>'information_schema')")
        .bind(base.get_database()).fetch_one(&root).await.expect("check test database");
    assert!(empty, "dedicated empty test database required");
    // Match the strict test-only database name accepted by local-compose.
    let name = format!("test_core_{}", Uuid::new_v4().simple());
    let runtime = format!("{name}_runtime");
    let import = format!("{name}_import");
    root.execute(format!("CREATE DATABASE {name} TEMPLATE template0").as_str())
        .await
        .expect("create test database");
    let opts = base.database(&name);
    let second = format!("{name}_second");
    let edge = format!("{name}_edge");
    let shadow = format!("{name}_shadow");
    let single = format!("{name}_single");
    let roles = [
        shadow.clone(),
        single.clone(),
        runtime.clone(),
        import.clone(),
        second.clone(),
        edge.clone(),
    ];
    let extra_roles: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let scenario_extra_roles = extra_roles.clone();
    let scenario = async move {
        let admin = PgPoolOptions::new()
            .max_connections(3)
            .connect_with(opts.clone())
            .await
            .expect("fixture connection");
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
        if let Some(omit) = omit {
            let mut schema = sqlx::migrate::Migrator::new(path)
                .await
                .expect("migration files");
            schema.migrations.to_mut().retain(|m| !omit(m.version));
            schema.run(&admin).await.expect("fixture subset migrations");
            migrate(&admin, Migration::VerifyImport)
                .await
                .expect("standalone scope");
        } else {
            migrate(&admin, Migration::Apply(&path))
                .await
                .expect("migrations");
        }
        let wid = Uuid::new_v4();
        let cut = Uuid::new_v4();
        let other_wid = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
            VALUES ($1,'one','personal','public'),($2,'two','personal','public')",
        )
        .bind(wid)
        .bind(other_wid)
        .execute(&admin)
        .await
        .expect("workspaces");
        sqlx::query("INSERT INTO control.authority(wid,cut_id,phase,cut_epoch) SELECT wid,$1,'RUST_ACTIVE',1 FROM control.workspace")
            .bind(cut).execute(&admin).await.expect("authority");
        let runtime = as_role(&admin, opts.clone(), wid, &runtime, "runtime").await;
        let second = as_role(&admin, opts.clone(), other_wid, &second, "runtime").await;
        let edge = as_role(&admin, opts.clone(), wid, &edge, "edge").await;
        let shadow = as_role(&admin, opts.clone(), wid, &shadow, "shadow").await;
        let single = as_role(&admin, opts.clone(), wid, &single, "runtime").await;
        let import = as_role(&admin, opts.clone(), wid, &import, "import").await;
        let permit = Permit {
            wid,
            cut_id: cut,
            cut_epoch: 1,
            revoked: CancellationToken::new(),
        };
        let other = PgStore::from_pool(
            second,
            Permit {
                wid: other_wid,
                ..permit.clone()
            },
        )
        .await
        .expect("second");
        case(Database {
            admin,
            wid,
            cut,
            runtime,
            shadow,
            single,
            import,
            permit,
            edge,
            other,
            options: opts,
            extra_roles: scenario_extra_roles,
        })
        .await
    };
    let result = tokio::spawn(scenario).await;
    root.execute(format!("DROP DATABASE {name} WITH (FORCE)").as_str())
        .await
        .expect("drop only fixture");
    let extra = extra_roles
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    for role in roles.into_iter().chain(extra) {
        root.execute(format!("DROP ROLE IF EXISTS {role}").as_str())
            .await
            .expect("drop fixture role");
    }
    if let Err(err) = result {
        std::panic::resume_unwind(err.into_panic());
    }
}

#[test]
#[should_panic(expected = "refusing")]
fn rejects_non_test_name_before_connecting() {
    options("postgres://localhost/core");
}
