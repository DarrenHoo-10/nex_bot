use super::{KIND, queries::*};
use crate::{
    Store,
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};
use serde_json::Value;
use uuid::Uuid;

fn check_plan(name: &str, node: &Value) {
    assert_ne!(node["Node Type"], "Seq Scan", "{name}: {node}");
    // An ordered index walk of every workspace row is just as costly.
    // Also catch a nested loop that performs thousands of one-row lookups.
    let loops = node["Actual Loops"].as_u64().unwrap();
    let rows = node["Actual Rows"].as_u64().unwrap();
    let removed = node["Rows Removed by Filter"].as_u64().unwrap_or(0);
    assert!(
        loops < 1_000 && (rows + removed) * loops < 1_000,
        "{name}: {node}"
    );
    if let Some(children) = node["Plans"].as_array() {
        for child in children {
            check_plan(name, child);
        }
    }
}

#[tokio::test]
async fn object_queries_skip_ten_thousand_backed_off_or_unrelated_rows_under_runtime_rls() {
    isolated(object_plans).await;
}

async fn object_plans(db: Database) {
    let store = db.store().await;
    let (ctx, _) = workspace(db.wid, 1);
    let fence = ctx.claim(&store, &call()).await.unwrap();
    db.seed(
        &store,
        &ctx,
        &fence,
        "
        INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
        INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
        INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
        VALUES(app.current_wid(),'b','personal','local-owner','active')",
    )
    .await;
    // 9,970 backed off, 10 manually woken, 10 unknown and 10 failed.
    // The first ten avatars have no direct operation but do have waiters.
    for start in (1..=10_000).step_by(250) {
        store.renew(&ctx, &fence).await.unwrap();
        let end = start + 249;
        db.seed(&store, &ctx, &fence, &format!("
            INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at)
              SELECT app.current_wid(),'op-'||i,'p-'||i,'b',i FROM generate_series({start},{end}) i;
            INSERT INTO app.bot_lifecycle_objects(wid,operation_id,object_key,enqueue_at)
              SELECT app.current_wid(),'op-'||i,'obj-'||i,NULL FROM generate_series({start},{end}) i;
            INSERT INTO app.bot_object_cleanup(wid,token,object_key,operation_id,effect_key,check_at)
              SELECT app.current_wid(),'tok-'||i,'obj-'||i,CASE WHEN i>10 THEN 'op-'||i END,'effect-'||i,
                CASE WHEN i<=9970 THEN now()+interval '1 day'
                     WHEN i<=9980 THEN '-infinity'::timestamptz ELSE now() END
              FROM generate_series({start},{end}) i;
            INSERT INTO app.bot_object_reservations(wid,object_key,token)
              SELECT app.current_wid(),'other-'||i,'other-'||i FROM generate_series({start},{end}) i;
            INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,claim_epoch,attempt_id,attempts)
              SELECT app.current_wid(),'effect-'||i,'bots.object.delete','tok-'||i,
                CASE WHEN i<=9980 THEN 'ready' WHEN i<=9990 THEN 'unknown' ELSE 'failed' END,
                now()+interval '1 day',CASE WHEN i>9980 THEN 1 END,
                CASE WHEN i>9980 THEN lpad(i::text,32,'0')::uuid END,1 FROM generate_series({start},{end}) i;
            INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at)
              SELECT app.current_wid(),'image-'||i,'models.image','other','ready',now()+interval '1 day'
              FROM generate_series({start},{end}) i;")).await;
    }
    sqlx::query("ANALYZE app.bot_object_cleanup, app.bot_object_reservations, app.bot_lifecycle_objects, app.outbox")
        .execute(&db.admin).await.unwrap();
    for mode in ["auto", "force_generic_plan"] {
        store.renew(&ctx, &fence).await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let protected: bool = sqlx::query_scalar(
            "SELECT row_security_active('app.outbox'::regclass)
            AND row_security_active('app.bot_object_cleanup'::regclass)
            AND row_security_active('app.bot_lifecycle_objects'::regclass)
            AND row_security_active('app.bot_object_reservations'::regclass)",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert!(protected);
        sqlx::query("SELECT set_config('plan_cache_mode',$1,true)")
            .bind(mode)
            .execute(tx.connection())
            .await
            .unwrap();
        macro_rules! plan {
            ($query:ident, $count:expr $(, $param:expr)*) => {{
                let sql = format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, FORMAT JSON) {}", $query);
                let value: Value = sqlx::query_scalar(&sql)$(.bind($param))*
                    .fetch_one(tx.connection()).await.unwrap();
                let root = &value[0]["Plan"];
                assert_eq!(root["Actual Rows"], $count, "{} {mode}: {root}", stringify!($query));
                check_plan(stringify!($query),root);
            }};
        }
        plan!(PROBE, 1);
        plan!(UNKNOWN, 10);
        plan!(CLOSE, 1, Uuid::from_u128(0x9985));
        plan!(RECHECK_AVATARS, 10);
        plan!(RECHECK_OPERATION, 1, "op-9985");
        plan!(SETTLED, 1, KIND);
        plan!(CLAIM, 1, KIND, 1_i64);
        // Roll back the DML executed by EXPLAIN ANALYZE.
        drop(tx);
    }

    // op-1 only waits on another owner's key. Rechecking it must wake that
    // key exactly once and leave the other unscoped keys alone.
    let mut tx = store.write(&ctx, &fence).await.unwrap();
    tx.lock_workflow().await.unwrap();
    assert_eq!(tx.recheck_bot_objects(Some("op-1")).await.unwrap(), 1);
    assert_eq!(tx.recheck_bot_objects(Some("op-1")).await.unwrap(), 0);
    assert_eq!(tx.recheck_bot_objects(None).await.unwrap(), 9);
    assert_eq!(tx.recheck_bot_objects(Some("op-9985")).await.unwrap(), 1);
}
