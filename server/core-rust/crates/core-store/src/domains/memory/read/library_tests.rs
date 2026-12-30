use super::*;
use crate::{
    Store,
    domains::memory::tests::organizer_flow::{OWNER, setup},
    postgres::fixture::{call, isolated},
};

async fn refs_read(tx: &mut PgRead) -> i64 {
    sqlx::query_scalar(
        "SELECT coalesce(sum(seq_tup_read+idx_tup_fetch),0)::bigint
         FROM pg_stat_xact_user_tables WHERE schemaname='app'
           AND relname IN ('assistant_memory_refs_short','assistant_memory_refs_long')",
    )
    .fetch_one(tx.connection())
    .await
    .unwrap()
}

#[tokio::test]
async fn full_library_verifies_once_and_reuses_shared_evidence_across_page_boundaries() {
    isolated(|db| async move {
        let (store, ctx) = setup(&db).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            r#"UPDATE app.assistant_memories SET updated_at=5 WHERE id='f';
               UPDATE app.assistant_topic_evidence SET added_at=10 WHERE topic_id='t';
               INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at,sensitivity)
                 SELECT wid,'sibling',bot_id,'fact','second','second',refs_json,1,4,'restricted'
                 FROM app.assistant_memories WHERE id='f';
               INSERT INTO app.assistant_topic_evidence(wid,topic_id,memory_id,added_at)
                 VALUES(app.current_wid(),'t','sibling',5),(app.current_wid(),'parent','f',6);
               INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
                 SELECT wid,'row'||lpad(i::text,3,'0'),bot_id,'fact','row','row',refs_json,1,2
                 FROM app.assistant_memories CROSS JOIN generate_series(1,512) i WHERE id='f'"#,
        )
        .await;
        sqlx::query("ANALYZE app.assistant_memory_refs,app.assistant_memories,app.assistant_topic_evidence")
            .execute(&db.admin).await.unwrap();

        let mut tx = store.read(&ctx).await.unwrap();
        let before = refs_read(&mut tx).await;
        let (enabled, rows) = tx.library_materials(OWNER).await.unwrap();
        let reads = refs_read(&mut tx).await - before;
        assert!(enabled);
        assert_eq!(rows.len(), 514);
        // 516 current references. Revalidating every 256 winners would
        // traverse all of them three times, even with perfect PK probes.
        assert!(reads < 2 * 516, "reference rows read: {reads}");
        for (i, row) in rows[..512].iter().enumerate() {
            assert_eq!(row["item"]["id"], format!("memory:row{:03}", i + 1));
        }
        let parent = &rows[512];
        let t = &rows[513];
        assert_eq!(parent["item"]["id"], "memory:parent");
        assert_eq!(t["item"]["id"], "memory:t");
        assert_eq!(t["item"]["scope"], "restricted");
        assert_eq!(t["item"]["evidence"][0]["content"], "周报");
        assert_eq!(t["item"]["evidence"][1]["content"], "second");
        assert_eq!(t["evidence"][0]["item"]["id"], "memory:sibling");
        assert_eq!(t["evidence"][1], parent["evidence"][0]);
        assert_eq!(t["evidence"][1]["item"]["id"], "memory:f");

        // The bound callback cannot see parent or the restricted sibling.
        // Neither incomplete topic may suppress the allowed fact.
        let keys = ["memory:t", "memory:f", "memory:sibling", "message:msg"].map(String::from);
        let before = refs_read(&mut tx).await;
        let bound = tx.library_visible_materials(OWNER, Some(&keys)).await.unwrap().1;
        assert_eq!(bound.len(), 1);
        assert_eq!(bound[0]["item"]["id"], "memory:f");
        assert!(tx.library_edit_target(OWNER, "f", true).await.unwrap().is_none());
        let (version, _, title, body) = tx.library_edit_target(OWNER, "t", false).await.unwrap().unwrap();
        assert_eq!(version, 1);
        assert!(title.is_empty() && body.is_empty());
        assert!(refs_read(&mut tx).await - before < 50);
        assert!(matches!(tx.library_edit_target("other", "t", false).await, Err(CoreError::Forbidden)));
    })
    .await;
}

#[tokio::test]
async fn edits_track_coverage_changes_source_withdrawal_and_pending_forget() {
    isolated(|db| async move {
        let (store, ctx) = setup(&db).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let seed = |sql| db.seed(&store, &ctx, &fence, sql);
        seed(r#"INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
                   SELECT wid,'extra',bot_id,'fact','second','second',refs_json,1,1
                   FROM app.assistant_memories WHERE id='f';
                 INSERT INTO app.assistant_topic_evidence(wid,topic_id,memory_id,added_at)
                   VALUES(app.current_wid(),'t','extra',3)"#).await;
        for (change, topic_visible, fact_visible) in [
            ("UPDATE app.assistant_memories SET version=2,title='changed' WHERE id='f'", true, false),
            ("UPDATE app.assistant_memories SET refs_json='[]' WHERE id='extra'", false, true),
            ("UPDATE app.assistant_memories SET refs_json=(SELECT refs_json FROM app.assistant_memories WHERE id='f'),kind='experience' WHERE id='extra'", false, true),
            ("DELETE FROM app.assistant_topic_evidence WHERE memory_id='extra'", true, false),
            (r#"INSERT INTO app.memory_deletion_reviews(wid,id,bot_id,message_ids,created_at)
                  VALUES(app.current_wid(),'review','a','["msg"]',5)"#, false, false),
            ("DELETE FROM app.memory_deletion_reviews WHERE id='review'", true, false),
            (r#"INSERT INTO app.memory_forget_rules(wid,id,selector_hash,plan_json,status,created_at)
                  VALUES(app.current_wid(),'forget','fixture','{"memories":["f"]}','pending',6)"#, false, false),
        ] {
            seed(change).await;
            let mut tx = store.read(&ctx).await.unwrap();
            let rows = tx.library_materials(OWNER).await.unwrap().1;
            for (id, visible) in [("f", fact_visible), ("t", topic_visible)] {
                let edit = tx.library_edit_target(OWNER, id, true).await.unwrap();
                assert_eq!(edit.is_some(), visible, "{id}: {change}");
                let expected = format!("memory:{id}");
                assert_eq!(rows.iter().any(|r| r["item"]["id"] == expected), visible);
                if id == "f" && let Some((version, _, title, content)) = edit {
                    assert_eq!(version, 2);
                    assert_eq!(title, "changed");
                    assert_eq!(content, "周报");
                }
            }
        }
    })
    .await;
}
