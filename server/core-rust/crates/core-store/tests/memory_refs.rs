#![cfg(feature = "test-support")]

use core_store::{
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};
use sqlx::{Executor, PgConnection, PgPool};
use uuid::Uuid;

const MIGRATION: &str = include_str!("../../../migrations/1035_assistant_memory_refs.sql");
const SEED: &str = r#"
    INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
    INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
    INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','fixture','active');
    INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
    VALUES (app.current_wid(),'same','b','fact','','',
            '[{"id":"msg","hash":"h","botId":"b","extra":"kept"},null,7,{},{"id":"msg"},{"id":"episode:e"}]',1,1),
           (app.current_wid(),'empty','b','fact','','','[]',1,1);
    INSERT INTO app.assistant_memory_versions(wid,id,version,content,refs_json,created_at)
    SELECT app.current_wid(),'same',v,'old',refs,1 FROM (VALUES
        (-1,'[{"id":"past","botId":"a"}]'),
        (0,'[{"id":"episode:e","hash":"old"},false]'),
        (1,jsonb_build_array(jsonb_build_object('id',
            (SELECT string_agg(md5(i::text),'' ORDER BY i) FROM generate_series(1,512) i)))::text)
    ) versions(v,refs);"#;

// Compare multisets in both directions: missing malformed elements, duplicate
// positions and stale references after moving a source key must all fail.
async fn check_projection(conn: &mut PgConnection, count: i64) {
    let result: (i64, bool) = sqlx::query_as(
        "WITH sources AS (
             SELECT wid,id,NULL::bigint AS v,refs_json FROM app.assistant_memories
             UNION ALL SELECT wid,id,version,refs_json FROM app.assistant_memory_versions
         ), expected AS (
             SELECT s.wid,s.id,s.v,r.ord,r.item->>'id',r.item->>'hash',r.item->>'botId'
             FROM sources s, jsonb_array_elements(s.refs_json::jsonb) WITH ORDINALITY r(item,ord)
         ), actual AS (
             SELECT wid,memory_id,history_version,ord,ref_id,ref_hash,ref_bot_id
             FROM app.assistant_memory_refs
         )
         SELECT (SELECT count(*) FROM actual), NOT EXISTS (
             (TABLE expected EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE expected)
         )",
    )
    .fetch_one(conn)
    .await
    .unwrap();
    assert_eq!(result, (count, true));
}

async fn check_grants(db: &Database, shared: &PgPool) {
    for pool in [&db.runtime, &db.shadow, &db.import, shared] {
        let protected: bool = sqlx::query_scalar(
            "SELECT bool_and(row_security_active(relid) AND has_table_privilege(relid,'SELECT')
                AND NOT has_any_column_privilege(relid,'INSERT,UPDATE')
                AND NOT has_table_privilege(relid,'DELETE,TRUNCATE,TRIGGER'))
              AND NOT has_function_privilege('app.index_assistant_memory_refs()','EXECUTE')
              AND NOT has_function_privilege('app.expand_assistant_memory_refs(text)','EXECUTE')
             FROM pg_partition_tree('app.assistant_memory_refs')",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(protected);
    }
}

#[tokio::test]
async fn upgrade_backfills_both_workspaces_and_preserves_scoped_readers() {
    async fn scenario(db: Database) {
        let other: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        let shared = db
            .shared_role_pool(
                &[db.wid, other],
                &format!("refs_{}", Uuid::new_v4().simple()),
                1,
            )
            .await;
        check_grants(&db, &shared).await;

        // Revert only the projection and its dependent view in this disposable
        // fixture. Install identical source keys while no index trigger exists.
        db.admin.execute(
            "DROP VIEW app.memory_erasure_scope;
             DROP TABLE app.assistant_memory_refs;
             DROP FUNCTION app.index_assistant_memory_refs() CASCADE;
             DROP FUNCTION app.expand_assistant_memory_refs(text);
             DROP FUNCTION control.provision(uuid,name,text),control.provision_shared(uuid,name);
             ALTER FUNCTION control.provision_before_memory_refs(uuid,name,text) RENAME TO provision;
             ALTER FUNCTION control.provision_shared_before_memory_refs(uuid,name) RENAME TO provision_shared;"
        ).await.unwrap();
        let store = db.store().await;
        for (wid, store) in [(db.wid, &store), (other, &db.other)] {
            let ctx = workspace(wid, 1).0;
            let fence = ctx.claim(store, &call()).await.unwrap();
            db.seed(store, &ctx, &fence, SEED).await;
        }
        db.admin.execute(MIGRATION).await.unwrap();
        check_grants(&db, &shared).await;
        check_projection(&mut db.admin.acquire().await.unwrap(), 20).await;
        for (pool, wid, count) in [
            (&db.runtime, db.wid, 10),
            (&db.shadow, db.wid, 10),
            (&db.runtime, other, 0),
            (&shared, other, 10),
            (&shared, db.wid, 10),
        ] {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("SELECT set_config('app.wid',$1,true)")
                .bind(wid.to_string())
                .execute(&mut *tx)
                .await
                .unwrap();
            check_projection(&mut tx, count).await;
            tx.rollback().await.unwrap();
        }
    }
    isolated(scenario).await;
}

async fn positions(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT tableoid::text||':'||ctid::text FROM app.assistant_memory_refs ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn live_edits_rekey_reorder_and_clean_only_the_affected_versions() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let seed = |sql| db.seed(&store, &ctx, &fence, sql);
        seed(SEED).await;
        let mut admin = db.admin.acquire().await.unwrap();
        check_projection(&mut admin, 10).await;
        let reverse: Vec<(String, Option<i64>)> = sqlx::query_as(
            "SELECT memory_id,history_version FROM app.assistant_memory_refs
             WHERE wid=$1 AND ref_id IN ('episode:e',
                 (SELECT string_agg(md5(i::text),'' ORDER BY i) FROM generate_series(1,512) i))
             ORDER BY history_version NULLS FIRST",
        )
        .bind(db.wid)
        .fetch_all(&mut *admin)
        .await
        .unwrap();
        assert_eq!(
            reverse,
            [
                ("same".to_owned(), None),
                ("same".to_owned(), Some(0)),
                ("same".to_owned(), Some(1))
            ]
        );
        let before = positions(&db.admin).await;
        seed(
            "UPDATE app.assistant_memories SET version=version+1,refs_json=refs_json;
              UPDATE app.assistant_memory_versions SET content='edit';",
        )
        .await;
        assert_eq!(positions(&db.admin).await, before);
        let mut tx = db.runtime.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(db.wid.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("SELECT control.bind_writer($1,1,$2,1)")
            .bind(db.cut)
            .bind(fence.owner_boot())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.execute(
            "DELETE FROM app.assistant_memories WHERE id='same';
                    UPDATE app.assistant_memory_versions SET refs_json='[]' WHERE version=1;",
        )
        .await
        .unwrap();
        check_projection(&mut tx, 3).await;
        check_projection(&mut admin, 10).await;
        tx.rollback().await.unwrap();
        assert_eq!(positions(&db.admin).await, before);
        seed(r#"UPDATE app.assistant_memories SET id='moved',refs_json='[{"id":"episode:e"},{"id":"msg"}]' WHERE id='same';
                UPDATE app.assistant_memory_versions SET id='past',version=version-5 WHERE version<=0;"#).await;
        check_projection(&mut admin, 6).await;
        seed(r#"UPDATE app.assistant_memory_versions SET refs_json='[null,{"id":"new"}]' WHERE version=1;
                DELETE FROM app.assistant_memory_versions WHERE version=-6;
                UPDATE app.assistant_memories SET refs_json='[]' WHERE id='moved';"#).await;
        check_projection(&mut admin, 4).await;
        seed("DELETE FROM app.assistant_memories; DELETE FROM app.assistant_memory_versions;")
            .await;
        check_projection(&mut admin, 0).await;
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn import_indexes_bulk_rows_in_the_source_transaction_and_rolls_back() {
    async fn scenario(db: Database) {
        db.phase("IMPORTING").await;
        let mut tx = db.import.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(db.wid.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.execute(
            "SELECT control.bind_batch(control.start_batch(decode(repeat('01',32),'hex'),'refs'))",
        )
        .await
        .unwrap();
        tx.execute(r#"INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at,legacy_seq)
                      SELECT app.current_wid(),i::text,'b','fact','','','[{"id":"shared"},null]',1,1,i
                      FROM generate_series(1,128) i;
                      INSERT INTO app.assistant_memory_versions(wid,id,version,content,refs_json,created_at,legacy_seq)
                      SELECT wid,id,0,content,refs_json,created_at,legacy_seq FROM app.assistant_memories;"#)
            .await.unwrap();
        check_projection(&mut tx, 512).await;
        tx.rollback().await.unwrap();
        check_projection(&mut db.admin.acquire().await.unwrap(), 0).await;
    }
    isolated(scenario).await;
}
