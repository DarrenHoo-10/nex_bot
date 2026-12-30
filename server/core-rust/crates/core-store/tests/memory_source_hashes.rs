#![cfg(feature = "test-support")]

use core_store::{
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};
use sqlx::{Executor, PgConnection};
use uuid::Uuid;

const MIGRATION: &str = include_str!("../../../migrations/1036_memory_source_hashes.sql");
const PARENTS: &str = "
    INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
    INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'a','fixture','active');
    INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'a','fixture');";
const SOURCES: &str = r#"
    INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms)
    VALUES(app.current_wid(),'msg','a','fixture',1,'user','message','src',E'中文😀\r\n第二行\\x00\n',1);
    INSERT INTO app.conversation_episodes(wid,id,bot_id,conversation_id,first_entry,last_entry,
        started_at,ended_at,title,summary,open_items,refs_json,tokens,created_at,brief,detail_json)
    VALUES(app.current_wid(),'ep','a','chat','first','last',1,2,'标题',E'摘要\n第二行','',
           '[ "msg" ]',7,3,'not hashed',E'{"z": 2,\n "a": "好"}');"#;

// Compare bytes against the pre-migration expressions, including JSON whitespace.
async fn hashes(conn: &mut PgConnection) -> (String, String) {
    sqlx::query_as(
        r#"SELECT m.content_hash,e.content_hash
           FROM app.message m JOIN app.conversation_episodes e USING(wid)
           WHERE m.id='msg' AND e.id='ep'
             AND m.content_hash=encode(sha256(convert_to(m.content,'UTF8')),'hex')
             AND e.content_hash=encode(sha256(convert_to(concat_ws(E'\n',
               e.title,e.summary,e.open_items,e.refs_json,e.detail_json),'UTF8')),'hex')"#,
    )
    .fetch_one(conn)
    .await
    .expect("both stored hashes match their exact source")
}

async fn check_roles(db: &Database, shared: &sqlx::PgPool) {
    for (pool, expected) in [
        (&db.runtime, true),
        (&db.import, true),
        (shared, true),
        (&db.shadow, false),
        (&db.edge, false),
    ] {
        let granted: bool = sqlx::query_scalar(
            "SELECT has_function_privilege(current_user,'app.memory_source_hash(text)','EXECUTE')",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(granted, expected);
    }
}

#[tokio::test]
async fn upgrade_backfills_sources_without_replaying_writes_or_changing_visibility() {
    isolated(|db| async move {
        let role = format!("hash_{}", Uuid::new_v4().simple());
        let shared = db.shared_role_pool(&[db.wid], &role, 1).await;
        check_roles(&db, &shared).await;
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let seed = format!(
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             {PARENTS}{SOURCES}"
        );
        db.seed(&store, &ctx, &fence, &seed).await;
        let mut admin = db.admin.acquire().await.unwrap();
        let original = hashes(&mut admin).await;
        let revision = "SELECT revision FROM app.sync_head";
        let before: i64 = sqlx::query_scalar(revision).fetch_one(&mut *admin).await.unwrap();

        // Undo only 1036 in the disposable database. Keep the original tables,
        // legacy sequence registry, RLS, views, triggers and provisioned roles.
        db.admin.execute(
            "DROP TRIGGER grant_memory_source_hash ON control.principal;
             DROP TRIGGER grant_memory_source_hash ON control.shared_principal;
             DROP FUNCTION control.grant_memory_source_hash();
             ALTER TABLE app.message DROP COLUMN content_hash;
             ALTER TABLE app.conversation_episodes DROP COLUMN content_hash;
             DROP FUNCTION app.memory_source_hash(text);"
        ).await.unwrap();
        db.admin.execute(MIGRATION).await.unwrap();
        check_roles(&db, &shared).await;
        db.admin.execute(
            "SELECT control.check_legacy_seq('app.message','legacy_seq'),
                    control.check_legacy_seq('app.conversation_episodes','legacy_seq');"
        ).await.unwrap();
        assert_eq!(hashes(&mut admin).await, original);
        let after: i64 = sqlx::query_scalar(revision).fetch_one(&mut *admin).await.unwrap();
        assert_eq!(before, after);
        db.seed(&store, &ctx, &fence, "
            DO $$ BEGIN
              IF NOT EXISTS(SELECT FROM app.chat_visible m WHERE id='msg' AND NOT (to_jsonb(m) ? 'content_hash'))
              THEN RAISE EXCEPTION 'chat shape changed'; END IF;
              BEGIN
                UPDATE app.message SET content_hash=repeat('0',64);
                RAISE EXCEPTION 'forged message hash';
              EXCEPTION WHEN SQLSTATE '428C9' THEN NULL;
              END;
              BEGIN
                UPDATE app.conversation_episodes SET content_hash=repeat('0',64);
                RAISE EXCEPTION 'forged episode hash';
              EXCEPTION WHEN SQLSTATE '428C9' THEN NULL;
              END;
            END $$;
            UPDATE app.message SET content='[已遗忘]',deleted_ms=4;
            UPDATE app.conversation_episodes SET detail_json='{}';"
        ).await;
        let withdrawn = hashes(&mut admin).await;
        assert_ne!(original.0, withdrawn.0);
        assert_ne!(original.1, withdrawn.1);

        db.seed(&store, &ctx, &fence, "
            UPDATE app.message SET content='',deleted_ms=NULL;
            UPDATE app.conversation_episodes SET open_items='修复',refs_json='[]';"
        ).await;
        let repaired = hashes(&mut admin).await;
        assert_ne!(withdrawn.0, repaired.0);
        assert_ne!(withdrawn.1, repaired.1);
        db.seed(&store, &ctx, &fence, "
            UPDATE app.message SET deleted_ms=5;
            UPDATE app.conversation_episodes SET brief='摘要以外';"
        ).await;
        assert_eq!(hashes(&mut admin).await, repaired);
    }).await;
}

#[tokio::test]
async fn importer_preserves_explicit_legacy_sequences_and_derives_both_hashes() {
    isolated(|db| async move {
        db.phase("IMPORTING").await;
        let mut tx = db.import.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(db.wid.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.execute("SELECT control.bind_batch(control.start_batch(decode(repeat('01',32),'hex'),'hashes'))")
            .await.unwrap();
        tx.execute(PARENTS).await.unwrap();
        tx.execute(
            "INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,legacy_seq)
             VALUES(app.current_wid(),'msg','a','fixture',1,'user','message','src','[已替换]',1,71);
             INSERT INTO app.conversation_episodes(wid,id,bot_id,conversation_id,first_entry,last_entry,
                started_at,ended_at,title,summary,open_items,refs_json,tokens,created_at,brief,detail_json,legacy_seq)
             VALUES(app.current_wid(),'ep','a','chat','first','last',1,2,'','导入','','[]',0,3,'','{}',72);"
        ).await.unwrap();
        hashes(&mut tx).await;
        let seq: (i64, i64) = sqlx::query_as(
            "SELECT m.legacy_seq,e.legacy_seq FROM app.message m JOIN app.conversation_episodes e USING(wid)"
        ).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(seq, (71, 72));
        tx.rollback().await.unwrap();
    }).await;
}
