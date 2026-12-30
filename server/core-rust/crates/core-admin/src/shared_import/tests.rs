use super::*;
use crate::import::commands::{
    mappings::Registry,
    shared::{
        SharedCheckMode, SharedTargetCheck, empty_for_wid,
        verify_shared_import_role_from_controller, verify_shared_target_controller_inner,
    },
};
use core_store::postgres::fixture::{Database, isolated};
use sqlx::{Executor, PgPool, postgres::PgPoolOptions};

fn sample_config() -> SharedImportConfig {
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap_or_else(|_| std::env::temp_dir());
    SharedImportConfig {
        version: 1,
        source_scope: SourceScope::SubAccount,
        cut_id: Uuid::new_v4(),
        cut_epoch: 1,
        app_wid: Uuid::new_v4(),
        workspace_key: "a".repeat(64),
        release: "b".repeat(64),
        issuer: core_domain::site::config::ISSUER.to_owned(),
        stage_root: root.join("stage"),
        proof_path: root.join("proof.json"),
        activation_receipt_path: Some(root.join("activated.json")),
        vault_root_key_path: root.join("vault-key.bin"),
        target: SharedTargetDatabase {
            socket: root.join("pgsock"),
            port: 55432,
            database: "nex_shared_prod".to_owned(),
            database_oid: 20001,
            pg_system_id: 987_654_321,
            controller_role: "nex_controller".to_owned(),
            shadow_database_oid: Some(10001),
        },
        shared_runtime_role: Some("nex_shared_runtime".to_owned()),
        shared_feishu_app_id: None,
    }
}

#[test]
fn cli_args_and_config_validation_reject_shadow_and_edge_targets() {
    let (action, path) =
        SharedAction::parse(&["import".into(), "--config".into(), "/tmp/cfg.json".into()]).unwrap();
    assert_eq!(action, SharedAction::Import);
    assert_eq!(path, PathBuf::from("/tmp/cfg.json"));

    let (action, path) =
        SharedAction::parse(&["verify".into(), "--config=/tmp/cfg.json".into()]).unwrap();
    assert_eq!(action, SharedAction::Verify);
    assert_eq!(path, PathBuf::from("/tmp/cfg.json"));

    let (action, _) =
        SharedAction::parse(&["activate".into(), "--config".into(), "/tmp/cfg.json".into()])
            .unwrap();
    assert_eq!(action, SharedAction::Activate);

    assert!(SharedAction::parse(&["unknown".into(), "--config".into(), "/tmp/a".into()]).is_err());
    assert!(SharedAction::parse(&["import".into(), "/tmp/a".into()]).is_err());

    let cfg = sample_config();
    cfg.validate(SharedAction::Import).unwrap();
    cfg.validate(SharedAction::Verify).unwrap();
    cfg.validate(SharedAction::Activate).unwrap();

    for forbidden_db in [
        "nex_forward_abc",
        "test_canary_1",
        "postgres",
        "template0",
        "template1",
        "nex_core",
        "nex_drill",
    ] {
        let mut bad = cfg.clone();
        bad.target.database = forbidden_db.to_owned();
        assert_eq!(bad.validate(SharedAction::Import), Err(Error::Invalid));
    }

    let mut edge_key = cfg.clone();
    edge_key.workspace_key = "edge".to_owned();
    assert_eq!(edge_key.validate(SharedAction::Import), Err(Error::Invalid));

    let mut same_oid = cfg.clone();
    same_oid.target.shadow_database_oid = Some(same_oid.target.database_oid);
    assert_eq!(same_oid.validate(SharedAction::Import), Err(Error::Invalid));

    let mut no_runtime = cfg.clone();
    no_runtime.shared_runtime_role = None;
    no_runtime.validate(SharedAction::Import).unwrap();
    assert_eq!(
        no_runtime.validate(SharedAction::Activate),
        Err(Error::Invalid)
    );

    let mut colliding_receipt = cfg;
    colliding_receipt.activation_receipt_path = Some(colliding_receipt.proof_path.clone());
    assert_eq!(
        colliding_receipt.validate(SharedAction::Activate),
        Err(Error::Invalid)
    );
}

fn as_login(admin: &PgPool, login: &str) -> PgPool {
    let auth = format!("SET SESSION AUTHORIZATION {login}");
    PgPoolOptions::new()
        .max_connections(2)
        .after_connect(move |conn, _| {
            let auth = auth.clone();
            Box::pin(async move {
                conn.execute(auth.as_str()).await?;
                Ok(())
            })
        })
        .connect_lazy_with((*admin.connect_options()).clone())
}

async fn setup_shared_controller_role(admin: &PgPool, role: &str, dbname: &str) {
    admin
        .execute(
            format!(
                "REVOKE EXECUTE ON ALL FUNCTIONS IN SCHEMA app, control FROM PUBLIC;
                 CREATE ROLE {role} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION BYPASSRLS;
                 GRANT CONNECT ON DATABASE {dbname} TO {role};
                 GRANT USAGE ON SCHEMA app, control TO {role};
                 GRANT SELECT ON ALL TABLES IN SCHEMA app, control TO {role};
                 GRANT SELECT ON ALL SEQUENCES IN SCHEMA app, control TO {role};
                 GRANT EXECUTE ON FUNCTION pg_catalog.pg_control_system() TO {role};
                 GRANT UPDATE(phase, cut_id, cut_epoch, owner_boot) ON control.authority TO {role};
                 GRANT DELETE ON control.lease TO {role};"
            )
            .as_str(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn shared_guards_allow_coexisting_account_and_reject_residue_shadow_edge_and_overprivileged_role()
 {
    isolated(|db: Database| async move {
        let admin = db.admin.clone();
        let (dbname, db_oid, pg_system_id): (String, i64, i64) = sqlx::query_as(
            "SELECT current_database()::text, oid::bigint, system_identifier
             FROM pg_catalog.pg_database, pg_catalog.pg_control_system()
             WHERE datname = current_database()",
        )
        .fetch_one(&admin)
        .await
        .unwrap();

        let prefix = format!("sh{}_", Uuid::new_v4().simple());
        let controller_role = format!("{prefix}ctrl");
        let import_b_role = format!("{prefix}imp_b");
        let shared_runtime_role = format!("{prefix}rt");
        setup_shared_controller_role(&admin, &controller_role, &dbname).await;

        let edge_wid = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO control.workspace(wid, legacy_key, legacy_core_id, public_core_id, status)
             VALUES($1, 'edge', 'personal', 'public', 'active')",
        )
        .bind(edge_wid)
        .execute(&admin)
        .await
        .unwrap();
        let account_a_wid = db.wid;
        let account_b_wid = Uuid::new_v4();
        let key_b = "b".repeat(64);
        let cut_b = Uuid::new_v4();
        let cut_epoch_b = 2i64;

        // Account A is already active and holds live rows in app.* and control.import_batch.
        let mut seed_a = admin.begin().await.unwrap();
        sqlx::query("SET LOCAL session_replication_role = replica")
            .execute(&mut *seed_a)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO app.users(wid, id, status)
             VALUES($1, 'local-owner', 'active')",
        )
        .bind(account_a_wid)
        .execute(&mut *seed_a)
        .await
        .unwrap();
        let batch_a = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO control.import_batch(wid, batch_id, snapshot, mapping, cut_id, cut_epoch, state)
             VALUES($1, $2, decode(repeat('00', 32), 'hex'), 'm', $3, 1, 'sealed')",
        )
        .bind(account_a_wid)
        .bind(batch_a)
        .bind(db.cut)
        .execute(&mut *seed_a)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO control.import_chunk(wid, batch_id, source, chunk, rows, source_hash, target_hash)
             VALUES($1, $2, '0:users:app.users', 0, 1, decode(repeat('11', 32), 'hex'), decode(repeat('11', 32), 'hex'))",
        )
        .bind(account_a_wid)
        .bind(batch_a)
        .execute(&mut *seed_a)
        .await
        .unwrap();
        seed_a.commit().await.unwrap();

        // Provision Account B in the same shared DB (3 workspaces total: edge + A + B).
        sqlx::query(
            "INSERT INTO control.workspace(wid, legacy_key, legacy_core_id, public_core_id, status)
             VALUES($1, $2, 'personal', 'public', 'active')",
        )
        .bind(account_b_wid)
        .bind(&key_b)
        .execute(&admin)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO control.authority(wid, cut_id, phase, cut_epoch)
             VALUES($1, $2, 'IMPORTING', $3)",
        )
        .bind(account_b_wid)
        .bind(cut_b)
        .bind(cut_epoch_b)
        .execute(&admin)
        .await
        .unwrap();

        // Provision isolated one-shot import role for Account B + shared runtime role.
        admin
            .execute(
                format!(
                    "CREATE ROLE {import_b_role} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS;
                     CREATE ROLE {shared_runtime_role} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS;
                     GRANT CONNECT ON DATABASE {dbname} TO {import_b_role}, {shared_runtime_role};"
                )
                .as_str(),
            )
            .await
            .unwrap();
        sqlx::query("SELECT control.provision($1, $2::text::name, 'import')")
            .bind(account_b_wid)
            .bind(&import_b_role)
            .execute(&admin)
            .await
            .unwrap();
        admin
            .execute(
                format!(
                    "GRANT EXECUTE ON FUNCTION app.session_metadata(text, jsonb) TO {import_b_role};"
                )
                .as_str(),
            )
            .await
            .unwrap();
        sqlx::query("SELECT control.provision_shared($1, $2::text::name)")
            .bind(account_b_wid)
            .bind(&shared_runtime_role)
            .execute(&admin)
            .await
            .unwrap();

        let control_pool = as_login(&admin, &controller_role);

        // 1. empty_for_wid allows Account A's live rows to coexist while Account B is empty.
        {
            let mut conn = control_pool.acquire().await.unwrap();
            empty_for_wid(&mut conn, account_b_wid).await.unwrap();
            assert_eq!(empty_for_wid(&mut conn, account_a_wid).await, Err(Error::BatchConflict));
        }

        let check_b = SharedTargetCheck {
            database: &dbname,
            database_oid: db_oid,
            pg_system_id,
            controller_role: &controller_role,
            app_wid: account_b_wid,
            workspace_key: &key_b,
            cut_id: cut_b,
            cut_epoch: cut_epoch_b,
            shadow_database_oid: None,
            expected_mapping: None,
        };

        // 2. Controller check passes for Account B even though edge + Account A coexist.
        let snap = verify_shared_target_controller_inner(
            &control_pool,
            &check_b,
            SharedCheckMode::Import,
            false,
        )
        .await
        .unwrap();
        assert_eq!(snap.authority_phase, "IMPORTING");

        // 3. Rejects edge wid.
        let check_edge = SharedTargetCheck {
            app_wid: edge_wid,
            workspace_key: "edge",
            ..check_b
        };
        assert_eq!(
            verify_shared_target_controller_inner(
                &control_pool,
                &check_edge,
                SharedCheckMode::Import,
                false,
            )
            .await,
            Err(Error::Invalid)
        );
        let check_edge_spoof = SharedTargetCheck {
            app_wid: edge_wid,
            ..check_b
        };
        assert_eq!(
            verify_shared_target_controller_inner(
                &control_pool,
                &check_edge_spoof,
                SharedCheckMode::Import,
                false,
            )
            .await,
            Err(Error::Integrity)
        );

        // 4. Rejects shadow DBoid match and shadow database marker tables.
        let check_shadow_oid = SharedTargetCheck {
            shadow_database_oid: Some(db_oid),
            ..check_b
        };
        assert_eq!(
            verify_shared_target_controller_inner(
                &control_pool,
                &check_shadow_oid,
                SharedCheckMode::Import,
                false,
            )
            .await,
            Err(Error::BatchConflict)
        );

        // 5. Stray row for Account B causes empty_for_wid & controller check to reject.
        let mut stray_tx = admin.begin().await.unwrap();
        sqlx::query("SET LOCAL session_replication_role = replica")
            .execute(&mut *stray_tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO app.users(wid, id, status)
             VALUES($1, 'local-owner', 'active')",
        )
        .bind(account_b_wid)
        .execute(&mut *stray_tx)
        .await
        .unwrap();
        stray_tx.commit().await.unwrap();
        assert_eq!(
            verify_shared_target_controller_inner(
                &control_pool,
                &check_b,
                SharedCheckMode::Import,
                false,
            )
            .await,
            Err(Error::BatchConflict)
        );
        let mut clean_tx = admin.begin().await.unwrap();
        sqlx::query("SET LOCAL session_replication_role = replica")
            .execute(&mut *clean_tx)
            .await
            .unwrap();
        sqlx::query("DELETE FROM app.users WHERE wid = $1")
            .bind(account_b_wid)
            .execute(&mut *clean_tx)
            .await
            .unwrap();
        clean_tx.commit().await.unwrap();

        // 6. Import role check passes for clean one-shot role, rejects over-privileged grants.
        let registry = Registry::production().unwrap();
        let targets = shared::primary_targets(&registry).unwrap();
        {
            let mut conn = control_pool.acquire().await.unwrap();
            admin.execute(format!("REVOKE SELECT ON app.assistant_memory_refs, app.assistant_memory_refs_short,
                app.assistant_memory_refs_long FROM {import_b_role}").as_str()).await.unwrap();
            let info = verify_shared_import_role_from_controller(
                &mut conn,
                account_b_wid,
                &controller_role,
                &targets,
                true,
            )
            .await
            .unwrap();
            assert_eq!(info.role, import_b_role);
            assert!(!info.retired);

            admin.execute(format!("REVOKE EXECUTE ON FUNCTION app.memory_source_hash(text) FROM {import_b_role}").as_str()).await.unwrap();
            assert_eq!(verify_shared_import_role_from_controller(
                &mut conn, account_b_wid, &controller_role, &targets, true,
            ).await, Err(Error::Database));
            admin.execute(format!("GRANT EXECUTE ON FUNCTION app.memory_source_hash(text) TO {import_b_role}").as_str()).await.unwrap();
            for bad_grant in [
                format!("GRANT INSERT ON app.assistant_memory_refs TO {import_b_role}"),
                format!("GRANT INSERT(ref_id) ON app.assistant_memory_refs_long TO {import_b_role}"),
                format!("GRANT UPDATE ON app.users TO {import_b_role}"),
                format!("GRANT DELETE ON app.users TO {import_b_role}"),
                format!("GRANT INSERT ON control.account_route TO {import_b_role}"),
                format!("GRANT INSERT ON control.account_sessions TO {import_b_role}"),
            ] {
                admin.execute(bad_grant.as_str()).await.unwrap();
                assert_eq!(
                    verify_shared_import_role_from_controller(
                        &mut conn,
                        account_b_wid,
                        &controller_role,
                        &targets,
                        true,
                    )
                    .await,
                    Err(Error::Database),
                    "expected rejection for: {bad_grant}"
                );
                let revoke = bad_grant.replace("GRANT ", "REVOKE ").replace(" TO ", " FROM ");
                admin.execute(revoke.as_str()).await.unwrap();
            }
        }

        control_pool.close().await;
        admin
            .execute(
                format!(
                    "DELETE FROM control.shared_principal WHERE login = '{shared_runtime_role}';
                     DELETE FROM control.principal WHERE login = '{import_b_role}';
                     DROP OWNED BY {controller_role}, {import_b_role}, {shared_runtime_role};
                     DROP ROLE {controller_role}, {import_b_role}, {shared_runtime_role};"
                )
                .as_str(),
            )
            .await
            .unwrap();
    })
    .await;
}
