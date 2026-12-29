use super::*;
use crate::forward::{Source, Watermark};
use core_store::postgres::fixture::{Database, isolated};
use sqlx::{Executor, postgres::PgPoolOptions};

fn hex_of(byte: char, len: usize) -> String {
    std::iter::repeat_n(byte, len).collect()
}

fn checkpoint(key: &str, gen_id: &str, core_seq: i64, runtime_seq: i64) -> Checkpoint {
    Checkpoint {
        core: Watermark {
            source: Source::Core,
            workspace_key: key.to_owned(),
            generation: gen_id.to_owned(),
            schema_version: 143,
            seq: core_seq,
        },
        runtime: Watermark {
            source: Source::Runtime,
            workspace_key: key.to_owned(),
            generation: gen_id.to_owned(),
            schema_version: 2,
            seq: runtime_seq,
        },
    }
}

fn block(projection: &str, part: i64, rows: i64, tag: char, cipher: &str) -> wire::Block {
    wire::Block {
        projection: projection.to_owned(),
        part,
        rows,
        digest: hex_of(tag, 64),
        ciphertext: cipher.to_owned(),
    }
}

fn make_image(
    binding: wire::Binding,
    base: Option<Checkpoint>,
    cp: Checkpoint,
    blocks: Vec<wire::Block>,
) -> wire::Image {
    let payload_digest = wire::payload_digest(&blocks).expect("valid test blocks");
    wire::Image {
        batch: wire::Batch {
            binding,
            base,
            checkpoint: cp,
            payload_digest,
        },
        blocks,
    }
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

struct ShadowFixture {
    wid: Uuid,
    binding: wire::Binding,
    import_pool: PgPool,
    shadow_pool: PgPool,
    import_role: String,
    shadow_role: String,
}

async fn provision_shadow_workspace(
    db: &Database,
    key: &str,
    gen_id: &str,
    cut_epoch: i64,
) -> ShadowFixture {
    let wid = Uuid::new_v4();
    let cut_id = Uuid::new_v4();
    let suffix = Uuid::new_v4().simple().to_string();
    let import_role = format!("fwd_imp_{suffix}");
    let shadow_role = format!("fwd_shd_{suffix}");

    sqlx::query(
        "INSERT INTO control.workspace(wid, legacy_key, legacy_core_id, public_core_id)
         VALUES ($1, $2, 'personal', 'public')",
    )
    .bind(wid)
    .bind(key)
    .execute(&db.admin)
    .await
    .expect("workspace");

    sqlx::query(
        "INSERT INTO control.authority(wid, cut_id, phase, cut_epoch, epoch)
         VALUES ($1, $2, 'IMPORTING', $3, 0)",
    )
    .bind(wid)
    .bind(cut_id)
    .bind(cut_epoch)
    .execute(&db.admin)
    .await
    .expect("authority");

    for (role, purpose) in [(&import_role, "import"), (&shadow_role, "shadow")] {
        db.admin
            .execute(format!("CREATE ROLE {role} NOLOGIN NOSUPERUSER NOBYPASSRLS").as_str())
            .await
            .expect("create role");
        sqlx::query("SELECT control.provision($1, $2::text::name, $3)")
            .bind(wid)
            .bind(role)
            .bind(purpose)
            .execute(&db.admin)
            .await
            .expect("provision role");
    }

    sqlx::query(
        "INSERT INTO control.forward_pin(wid,generation,cut_id,cut_epoch) VALUES($1,$2,$3,$4)",
    )
    .bind(wid)
    .bind(gen_id)
    .bind(cut_id)
    .bind(cut_epoch)
    .execute(&db.admin)
    .await
    .unwrap();
    for sql in [
        format!(
            "GRANT SELECT ON control.forward_block,control.forward_receipt,control.forward_stream TO {import_role},{shadow_role}"
        ),
        format!(
            "GRANT INSERT ON control.forward_block,control.forward_receipt,control.forward_stream TO {import_role}"
        ),
        format!("GRANT UPDATE ON control.forward_stream TO {import_role}"),
        format!("GRANT DELETE ON control.forward_block TO {import_role}"),
        format!(
            "GRANT EXECUTE ON FUNCTION control.forward_lock(uuid,text,text,uuid,bigint) TO {import_role}"
        ),
        format!(
            "GRANT EXECUTE ON FUNCTION control.forward_bound(uuid,text,text,uuid,bigint,text) TO {import_role},{shadow_role}"
        ),
    ] {
        db.admin.execute(sql.as_str()).await.unwrap();
    }

    let binding = wire::Binding {
        workspace_key: key.to_owned(),
        generation: gen_id.to_owned(),
        target_wid: wid,
        cut_id,
        cut_epoch,
    };

    ShadowFixture {
        wid,
        binding,
        import_pool: as_login(&db.admin, &import_role),
        shadow_pool: as_login(&db.admin, &shadow_role),
        import_role,
        shadow_role,
    }
}

async fn cleanup_roles(admin: &PgPool, roles: &[&str]) {
    for role in roles {
        let _ = sqlx::query("DELETE FROM control.principal WHERE login = $1::text::name")
            .bind(*role)
            .execute(admin)
            .await;
        let _ = admin
            .execute(format!("DROP OWNED BY {role}; DROP ROLE IF EXISTS {role}").as_str())
            .await;
    }
}

#[test]
fn group_projections_preserves_order_and_rejects_empty() {
    assert_eq!(group_projections(&[]).err(), Some(Failure::Capacity));
    let blocks = vec![
        block("app.bots", 0, 2, 'a', "cipher_a0"),
        block("app.bots", 1, 1, 'b', "cipher_a1"),
        block("app.devices", 0, 0, 'c', "cipher_empty"),
    ];
    let grouped = group_projections(&blocks).expect("grouped");
    assert_eq!(grouped.len(), 2);
    assert_eq!(grouped[0].0, "app.bots");
    assert_eq!(grouped[0].1.len(), 2);
    assert_eq!(grouped[1].0, "app.devices");
    assert_eq!(grouped[1].1.len(), 1);
    assert_eq!(grouped[1].1[0].rows, 0);
}

#[test]
fn compute_receipt_is_deterministic_and_binds_all_fields() {
    let key = hex_of('1', 64);
    let gen_id = hex_of('2', 32);
    let binding = wire::Binding {
        workspace_key: key.clone(),
        generation: gen_id.clone(),
        target_wid: Uuid::new_v4(),
        cut_id: Uuid::new_v4(),
        cut_epoch: 1,
    };
    let cp = checkpoint(&key, &gen_id, 10, 4);
    let image = make_image(
        binding,
        None,
        cp,
        vec![block("app.devices", 0, 1, 'a', "enc-v1")],
    );
    let batch_id = image.batch.id().unwrap();
    let r1 = compute_receipt(&image.batch, &batch_id, "42", 1_700_000_000_000).unwrap();
    let r2 = compute_receipt(&image.batch, &batch_id, "42", 1_700_000_000_000).unwrap();
    let r3 = compute_receipt(&image.batch, &batch_id, "43", 1_700_000_000_000).unwrap();
    let r4 = compute_receipt(&image.batch, &batch_id, "42", 1_700_000_000_001).unwrap();
    assert!(progress::valid_hex(&r1, 64));
    assert_eq!(r1, r2);
    assert_ne!(r1, r3);
    assert_ne!(r1, r4);
}

#[test]
fn map_commit_error_treats_non_database_errors_as_unknown_commit() {
    assert_eq!(
        map_commit_error(sqlx::Error::PoolTimedOut),
        Failure::UnknownCommit
    );
    assert_eq!(
        map_commit_error(sqlx::Error::WorkerCrashed),
        Failure::UnknownCommit
    );
    assert_eq!(map_db_error(sqlx::Error::PoolTimedOut), Failure::Busy);
}

#[tokio::test]
async fn baseline_incremental_idempotent_empty_projection_and_security_boundaries() {
    isolated(|db| async move {
        let key_a = hex_of('a', 64);
        let gen_a = hex_of('1', 32);
        let fx_a = provision_shadow_workspace(&db, &key_a, &gen_a, 1).await;

        let key_b = hex_of('b', 64);
        let gen_b = hex_of('2', 32);
        let fx_b = provision_shadow_workspace(&db, &key_b, &gen_b, 1).await;

        // 0. Incremental apply before baseline on an empty target is rejected as Conflict.
        let premature_inc = make_image(
            fx_b.binding.clone(),
            Some(checkpoint(&key_b, &gen_b, 1, 0)),
            checkpoint(&key_b, &gen_b, 2, 0),
            vec![block("app.devices", 0, 1, '0', "ct-premature")],
        );
        assert_eq!(
            apply(&fx_b.import_pool, &premature_inc).await.err(),
            Some(Failure::Conflict)
        );

        // Wrong cut_id is rejected as Binding.
        let mut bad_cut = fx_a.binding.clone();
        bad_cut.cut_id = Uuid::new_v4();
        let bad_cut_img = make_image(
            bad_cut,
            None,
            checkpoint(&key_a, &gen_a, 10, 3),
            vec![block("app.devices", 0, 1, '9', "ct-bad-cut")],
        );
        assert_eq!(
            apply(&fx_a.import_pool, &bad_cut_img).await.err(),
            Some(Failure::Binding)
        );

        // 1. Baseline apply succeeds on empty target, returns verified proof with expected_version=None.
        let cp0 = checkpoint(&key_a, &gen_a, 10, 3);
        let base_img = make_image(
            fx_a.binding.clone(),
            None,
            cp0.clone(),
            vec![
                block("app.bots", 0, 2, '1', "ct-bots-p0"),
                block("app.bots", 1, 1, '2', "ct-bots-p1"),
                block("app.devices", 0, 3, '3', "ct-devices-p0"),
            ],
        );

        // Tampered payload_digest is rejected before touching PostgreSQL.
        let mut tampered = wire::Image {
            batch: base_img.batch.clone(),
            blocks: vec![block("app.devices", 0, 3, '3', "ct-devices-p0")],
        };
        assert_eq!(
            apply(&fx_a.import_pool, &tampered).await.err(),
            Some(Failure::Integrity)
        );
        tampered.batch.payload_digest = hex_of('f', 64);
        assert_eq!(
            apply(&fx_a.import_pool, &tampered).await.err(),
            Some(Failure::Integrity)
        );

        // Runtime, edge, shadow, and cross-account import roles are all refused.
        assert_eq!(
            apply(&db.runtime, &base_img).await.err(),
            Some(Failure::Permission)
        );
        assert_eq!(
            apply(&db.edge, &base_img).await.err(),
            Some(Failure::Permission)
        );
        assert_eq!(
            apply(&fx_a.shadow_pool, &base_img).await.err(),
            Some(Failure::Permission)
        );
        assert_eq!(
            apply(&fx_b.import_pool, &base_img).await.err(),
            Some(Failure::Permission)
        );

        // Lookup before commit returns None for both import and shadow.
        assert!(
            lookup(&fx_a.import_pool, &base_img.batch)
                .await
                .expect("import lookup before commit")
                .is_none()
        );
        assert!(
            lookup(&fx_a.shadow_pool, &base_img.batch)
                .await
                .expect("shadow lookup before commit")
                .is_none()
        );

        let proof0 = apply(&fx_a.import_pool, &base_img)
            .await
            .expect("baseline apply");
        assert_eq!(proof0.expected_version, None);
        assert_eq!(proof0.target_wid, fx_a.wid);
        assert_eq!(proof0.batch_id, base_img.batch.id().unwrap());
        assert_eq!(proof0.payload_digest, base_img.batch.payload_digest);
        assert_eq!(proof0.target_checkpoint, cp0);
        assert!(progress::valid_hex(&proof0.target_commit_receipt, 64));

        // Independent lookup via both import and shadow returns identical proof.
        assert!(
            lookup(&fx_a.import_pool, &base_img.batch)
                .await
                .expect("import lookup after commit")
                .as_ref()
                == Some(&proof0)
        );
        assert!(
            lookup(&fx_a.shadow_pool, &base_img.batch)
                .await
                .expect("shadow lookup after commit")
                .as_ref()
                == Some(&proof0)
        );
        assert_eq!(
            lookup(&fx_b.shadow_pool, &base_img.batch).await.err(),
            Some(Failure::Permission)
        );

        // Duplicate replay of exact baseline batch returns the same receipt idempotently.
        let dup0 = apply(&fx_a.import_pool, &base_img)
            .await
            .expect("idempotent duplicate baseline");
        assert!(dup0 == proof0);

        // A second baseline with a different checkpoint or payload is refused as Conflict.
        let cp_other = checkpoint(&key_a, &gen_a, 11, 3);
        let second_base = make_image(
            fx_a.binding.clone(),
            None,
            cp_other,
            vec![block("app.bots", 0, 1, '4', "ct-bots-other")],
        );
        assert_eq!(
            apply(&fx_a.import_pool, &second_base).await.err(),
            Some(Failure::Conflict)
        );

        // 2. Incremental apply replaces `app.bots` with an empty projection (part=0,rows=0)
        //    deleting stale part=1 while leaving untouched `app.devices` intact.
        let cp1 = checkpoint(&key_a, &gen_a, 15, 4);
        let inc1 = make_image(
            fx_a.binding.clone(),
            Some(cp0.clone()),
            cp1.clone(),
            vec![block("app.bots", 0, 0, '5', "ct-bots-empty")],
        );

        // Out-of-order incremental (wrong base) is rejected as Conflict.
        let wrong_base = make_image(
            fx_a.binding.clone(),
            Some(checkpoint(&key_a, &gen_a, 12, 3)),
            cp1.clone(),
            vec![block("app.bots", 0, 0, '5', "ct-bots-empty")],
        );
        assert_eq!(
            apply(&fx_a.import_pool, &wrong_base).await.err(),
            Some(Failure::Conflict)
        );

        let proof1 = apply(&fx_a.import_pool, &inc1)
            .await
            .expect("incremental apply");
        assert_eq!(proof1.expected_version, None);
        assert_eq!(proof1.target_checkpoint, cp1);
        assert_ne!(proof1.target_commit_receipt, proof0.target_commit_receipt);

        // Replaying the older baseline batch still returns its original receipt without overwriting stream.
        let replay0 = apply(&fx_a.import_pool, &base_img)
            .await
            .expect("older duplicate replay");
        assert!(replay0 == proof0);

        // Verify stale part=1 of app.bots was deleted and untouched app.devices remains.
        let rows: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT projection, part, rows_count
             FROM control.forward_block
             WHERE wid = $1
             ORDER BY projection, part",
        )
        .bind(fx_a.wid)
        .fetch_all(&db.admin)
        .await
        .expect("admin verify blocks");
        assert_eq!(
            rows,
            vec![
                ("app.bots".to_owned(), 0, 0),
                ("app.devices".to_owned(), 0, 3),
            ]
        );

        // 3. Unverified forward shadow workspace cannot activate to SHADOW or RUST_ACTIVE.
        for phase in ["SHADOW", "RUST_ACTIVE"] {
            let res = sqlx::query("UPDATE control.authority SET phase = $1 WHERE wid = $2")
                .bind(phase)
                .bind(fx_a.wid)
                .execute(&db.admin)
                .await;
            assert!(
                res.is_err(),
                "phase {phase} must be blocked before sealed import"
            );
        }

        // 4. Shadow role cannot write directly even with app.wid set.
        let mut shd_tx = fx_a.shadow_pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid', $1, true)")
            .bind(fx_a.wid.to_string())
            .execute(&mut *shd_tx)
            .await
            .unwrap();
        assert!(
            sqlx::query("DELETE FROM control.forward_block WHERE wid = $1")
                .bind(fx_a.wid)
                .execute(&mut *shd_tx)
                .await
                .is_err()
        );
        shd_tx.rollback().await.unwrap();

        fx_a.import_pool.close().await;
        fx_a.shadow_pool.close().await;
        fx_b.import_pool.close().await;
        fx_b.shadow_pool.close().await;
        cleanup_roles(
            &db.admin,
            &[
                &fx_a.import_role,
                &fx_a.shadow_role,
                &fx_b.import_role,
                &fx_b.shadow_role,
            ],
        )
        .await;
    })
    .await;
}
