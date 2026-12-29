use super::*;
use crate::postgres::fixture::{Database, before_probe_use, call, isolated};
use crate::test_support::workspace;
use sqlx::{Executor, PgPool};
use std::path::Path;

const CONSUME: &str = "control.consume_probe(uuid,bigint,uuid,uuid,bigint,bigint,uuid,bigint)";

async fn window(db: &Database) -> Window {
    let at: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(&db.admin)
            .await
            .unwrap();
    Window {
        host_boot: Uuid::new_v4(),
        boot: Uuid::new_v4(),
        issued_ms: at - 1_000,
        probe_deadline_ms: at + 899_000,
    }
}

async fn edge_workspace(db: &Database) {
    sqlx::query("UPDATE control.workspace SET legacy_key='edge' WHERE wid=$1")
        .bind(db.wid)
        .execute(&db.admin)
        .await
        .unwrap();
}

async fn provision(db: &Database) {
    sqlx::query(
        "SELECT control.provision(wid,login,'edge') FROM control.principal WHERE purpose='edge'",
    )
    .execute(&db.admin)
    .await
    .unwrap();
}

async fn access(pool: &PgPool, edge: bool) {
    let (allowed,restricted):(bool,bool)=sqlx::query_as(
        "SELECT has_function_privilege(session_user,$1,'EXECUTE'),
         session_user=current_user
         AND NOT has_function_privilege(session_user,$1,'EXECUTE WITH GRANT OPTION')
         AND NOT has_function_privilege(session_user,'control.grant_probe_use()','EXECUTE')
         AND NOT has_table_privilege(session_user,'control.probe_use','SELECT,INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER,REFERENCES,MAINTAIN')
         AND NOT has_any_column_privilege(session_user,'control.probe_use','SELECT,INSERT,UPDATE,REFERENCES')")
        .bind(CONSUME).fetch_one(pool).await.unwrap();
    assert_eq!((allowed, restricted), (edge, true));
    for statement in [
        "SELECT * FROM control.probe_use",
        "INSERT INTO control.probe_use DEFAULT VALUES",
        "UPDATE control.probe_use SET epoch=epoch+1",
        "DELETE FROM control.probe_use",
        "TRUNCATE control.probe_use",
    ] {
        let error = pool.execute(statement).await.unwrap_err();
        assert_eq!(db_error(error), CoreError::Forbidden);
    }
    if !edge {
        let error = pool
            .execute("SELECT control.consume_probe(NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL)")
            .await
            .unwrap_err();
        assert_eq!(db_error(error), CoreError::Forbidden);
    }
}

async fn verify_access(db: Database) {
    let hardened:bool=sqlx::query_scalar(
        "SELECT c.relrowsecurity AND c.relforcerowsecurity AND p.prosecdef
            AND 'search_path=pg_catalog, pg_temp'=ANY(p.proconfig)
            AND NOT EXISTS(SELECT FROM pg_proc f, LATERAL aclexplode(coalesce(f.proacl,acldefault('f',f.proowner))) a
             WHERE f.oid IN(p.oid,'control.grant_probe_use()'::regprocedure) AND a.grantee=0)
         FROM pg_class c,pg_proc p WHERE c.oid='control.probe_use'::regclass AND p.oid=$1::text::regprocedure")
        .bind(CONSUME).fetch_one(&db.admin).await.unwrap();
    assert!(hardened);
    access(&db.edge, true).await;
    for pool in [&db.runtime, &db.import, &db.shadow] {
        access(pool, false).await;
    }
    provision(&db).await;
    access(&db.edge, true).await;
    let store = db.edge_store().await;
    let ctx = workspace(db.wid, 1).0;
    let fence = ctx.claim(&store, &call()).await.unwrap();
    store
        .consume_probe(&ctx, &fence, window(&db).await)
        .await
        .unwrap();
    // Even an existing execute grant cannot stand in for a live principal.
    db.admin
        .execute("UPDATE control.workspace SET status='disabled' WHERE legacy_key='edge'")
        .await
        .unwrap();
    assert_eq!(
        store.consume_probe(&ctx, &fence, window(&db).await).await,
        Err(CoreError::StaleFence)
    );
}

#[tokio::test]
async fn provision_after_migration_checks_real_edge_scope_and_minimum_grants() {
    isolated(|db| async move {
        access(&db.edge, false).await; // Generic fixture key 'one' is not the edge.
        edge_workspace(&db).await;
        provision(&db).await;
        verify_access(db).await;
    })
    .await;
}

#[tokio::test]
async fn migration_grants_already_registered_edge_only() {
    before_probe_use(|db| async move {
        edge_workspace(&db).await;
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
        crate::postgres::migrate(&db.admin, crate::postgres::Migration::Apply(&path))
            .await
            .unwrap();
        verify_access(db).await;
    })
    .await;
}

#[tokio::test]
async fn one_committed_use_across_concurrency_restart_changed_boot_lease_and_cut_epoch() {
    isolated(|mut db| async move {
        edge_workspace(&db).await;
        provision(&db).await;
        let store=db.edge_store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        let w=window(&db).await;
        let (first,second)=tokio::join!(store.consume_probe(&ctx,&fence,w),store.consume_probe(&ctx,&fence,w));
        assert!(matches!((first,second),(Ok(()),Err(CoreError::Conflict))|(Err(CoreError::Conflict),Ok(()))));
        let actual:bool=sqlx::query_scalar(
            "SELECT p.cut_id=a.cut_id AND p.cut_epoch=a.cut_epoch AND p.owner_boot=a.owner_boot AND p.epoch=a.epoch
                AND p.host_boot=$1 AND p.boot=$2 AND p.issued_ms=$3 AND p.probe_deadline_ms=$4
                AND extract(epoch FROM p.consumed_at)*1000 >= p.issued_ms
                AND extract(epoch FROM p.consumed_at)*1000 < p.probe_deadline_ms
                AND a.first_write_at IS NULL AND NOT EXISTS(SELECT FROM control.edge_head)
                AND NOT EXISTS(SELECT FROM app.sync_head) AND NOT EXISTS(SELECT FROM control.pending_sync)
             FROM control.probe_use p JOIN control.authority a USING(wid) WHERE p.wid=$5")
            .bind(w.host_boot).bind(w.boot).bind(w.issued_ms).bind(w.probe_deadline_ms).bind(db.wid)
            .fetch_one(&db.admin).await.unwrap();
        assert!(actual);
        assert_eq!(store.consume_probe(&ctx,&fence,window(&db).await).await,Err(CoreError::Conflict));
        store.validate(&ctx,&fence).await.unwrap();
        let expire="UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second'";
        db.admin.execute(expire).await.unwrap();
        let fresh=db.edge_store().await;
        let next=ctx.claim(&fresh,&call()).await.unwrap();
        assert_ne!(next.owner_boot(),fence.owner_boot());
        assert!(next.epoch()>fence.epoch());
        assert_eq!(fresh.consume_probe(&ctx,&next,window(&db).await).await,Err(CoreError::Conflict));
        fresh.validate(&ctx,&next).await.unwrap();

        // workspace() always issues cut 1. For cut 2 activate the new
        // store and exercise the function under its actual renewed fence.
        db.admin.execute(expire).await.unwrap();
        sqlx::query("UPDATE control.authority SET cut_epoch=2 WHERE wid=$1")
            .bind(db.wid).execute(&db.admin).await.unwrap();
        db.permit.cut_epoch=2;
        let second=db.edge_store().await;
        second.activate().await.unwrap();
        let epoch=*second.generation.get().unwrap();
        assert!(epoch>next.epoch() as i64);
        let mut tx=second.scoped(false).await.unwrap();
        sqlx::query("SELECT control.bind_writer($1,2,$2,$3)")
            .bind(db.cut).bind(second.boot).bind(epoch).execute(&mut *tx).await.unwrap();
        let again:bool=sqlx::query_scalar("SELECT control.consume_probe($1,2,$2,$3,$4,$5,$6,$7)")
            .bind(db.cut).bind(Uuid::new_v4()).bind(Uuid::new_v4())
            .bind(w.issued_ms).bind(w.probe_deadline_ms).bind(second.boot).bind(epoch)
            .fetch_one(&mut *tx).await.unwrap();
        assert!(!again);
        tx.commit().await.unwrap();
        let n:i64=sqlx::query_scalar("SELECT count(*) FROM control.probe_use").fetch_one(&db.admin).await.unwrap();
        assert_eq!(n,1);
    }).await;
}

#[tokio::test]
async fn uncommitted_attempt_invalid_window_wrong_scope_and_stale_fence_cannot_admit() {
    isolated(|db| async move {
        edge_workspace(&db).await;
        provision(&db).await;
        let g = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&g, &call()).await.unwrap();
        let w = window(&db).await;
        assert_eq!(
            db.store().await.consume_probe(&ctx, &f, w).await,
            Err(CoreError::Forbidden)
        );
        for invalid in [
            Window {
                boot: Uuid::nil(),
                ..w
            },
            Window {
                host_boot: Uuid::nil(),
                ..w
            },
            Window { issued_ms: 0, ..w },
            Window {
                issued_ms: w.issued_ms + 60_000,
                ..w
            },
            Window {
                probe_deadline_ms: w.issued_ms + 1,
                ..w
            },
            Window {
                probe_deadline_ms: w.probe_deadline_ms + 1,
                ..w
            },
        ] {
            assert_eq!(
                g.consume_probe(&ctx, &f, invalid).await,
                Err(CoreError::Invalid)
            );
        }
        for which in ["wid", "cut", "epoch", "owner", "fence", "sync", "rollback"] {
            let mut tx = g.begin(&ctx, false).await.unwrap();
            sqlx::query("SELECT control.bind_writer($1,1,$2,$3)")
                .bind(db.cut)
                .bind(f.owner_boot())
                .bind(f.epoch() as i64)
                .execute(&mut *tx)
                .await
                .unwrap();
            if which == "wid" {
                sqlx::query("SELECT set_config('app.wid',$1,true)")
                    .bind(db.other.permit.wid.to_string())
                    .execute(&mut *tx)
                    .await
                    .unwrap();
            }
            if which == "sync" {
                tx.execute("SET LOCAL synchronous_commit=off")
                    .await
                    .unwrap();
            }
            let used = sqlx::query_scalar::<_, bool>(
                "SELECT control.consume_probe($1,$2,$3,$4,$5,$6,$7,$8)",
            )
            .bind(if which == "cut" {
                Uuid::new_v4()
            } else {
                db.cut
            })
            .bind(if which == "epoch" { 2_i64 } else { 1_i64 })
            .bind(w.host_boot)
            .bind(w.boot)
            .bind(w.issued_ms)
            .bind(w.probe_deadline_ms)
            .bind(if which == "owner" {
                Uuid::new_v4()
            } else {
                f.owner_boot()
            })
            .bind(f.epoch() as i64 + i64::from(which == "fence"))
            .fetch_one(&mut *tx)
            .await;
            match which {
                "rollback" => assert!(used.unwrap()),
                "wid" => assert_eq!(db_error(used.unwrap_err()), CoreError::Forbidden),
                "sync" => assert!(
                    used.unwrap_err()
                        .as_database_error()
                        .is_some_and(|e| e.code().as_deref() == Some("22023"))
                ),
                _ => assert_eq!(db_error(used.unwrap_err()), CoreError::StaleFence),
            }
            tx.rollback().await.unwrap();
        }
        db.admin
            .execute("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second'")
            .await
            .unwrap();
        assert_eq!(
            g.consume_probe(&ctx, &f, w).await,
            Err(CoreError::StaleFence)
        );
        let empty: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS(SELECT FROM control.probe_use)
            AND NOT EXISTS(SELECT FROM control.authority WHERE first_write_at IS NOT NULL)",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(empty);
        db.phase("FROZEN").await;
        assert_eq!(
            g.consume_probe(&ctx, &f, w).await,
            Err(CoreError::StaleFence)
        );
    })
    .await;
}
