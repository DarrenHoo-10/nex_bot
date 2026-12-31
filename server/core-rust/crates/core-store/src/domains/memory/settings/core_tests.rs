use super::*;
use crate::{
    Store, WriteTx,
    domains::memory::tests::FixtureCleanup,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};

const SEED: &str = r#"
INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.users VALUES(app.current_wid(),'fixture','active'),(app.current_wid(),'other','active');
INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES
 (app.current_wid(),'a','fixture','active'),(app.current_wid(),'b','other','active');
INSERT INTO app.workspace_memory_settings(wid,id,enabled) VALUES(app.current_wid(),1,1);
INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'a',1,0);
INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'a','fixture');
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'chat','a','fixture','open');
INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
 VALUES(app.current_wid(),'chat','a','public','{}',0);
INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms)
 VALUES(app.current_wid(),'msg','a','fixture',1,'chat','user','message','src','source',1);
INSERT INTO app.conversation_episodes(wid,id,bot_id,conversation_id,first_entry,last_entry,started_at,ended_at,
 title,summary,open_items,refs_json,tokens,created_at,brief,detail_json)
 VALUES(app.current_wid(),'ep','a','chat','e1','e2',1,2,'archive','summary','','[]',10,2,'','{}');
INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,access_level)
 SELECT app.current_wid(),k,'personal','fixture','workspace',k,k,repeat('a',64),'{}',s,1,1,'L1'
 FROM (VALUES ('doc','active'),('f','deleted')) d(k,s);
INSERT INTO app.memory_content SELECT wid,id,'private document body' FROM app.memory_documents;
INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
 SELECT app.current_wid(),k,'a',CASE WHEN k IN ('f','bad') THEN 'fact' ELSE 'topic' END,k,'private memory body',
   jsonb_build_array(jsonb_build_object('id','msg','hash',
      CASE WHEN k='bad' THEN repeat('0',64) ELSE encode(sha256(convert_to('source','UTF8')),'hex') END))::text,1,1
 FROM unnest(ARRAY['parent','child','outside','f','bad']) k;
INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,owner,sensitivity,parent_id)
 VALUES(app.current_wid(),'parent','a','s','user','restricted',NULL),
       (app.current_wid(),'child','a','s','user','normal','parent'),
       (app.current_wid(),'outside','a','s','user','normal',NULL);
INSERT INTO app.assistant_topic_evidence(wid,topic_id,memory_id,added_at)
 VALUES(app.current_wid(),'child','f',0),(app.current_wid(),'outside','f',0);
UPDATE app.assistant_topics SET role='container',overview_stale=0 WHERE topic_id='parent';
INSERT INTO app.assistant_core_memory VALUES
 (app.current_wid(),'bot','a','{"about":["private"],"topics":[
   {"ref":"memory:doc","title":"document"},{"ref":"memory:f","title":"first"},
   {"ref":"episode:ep"},{"ref":"memory:bad"},{"ref":"memory:parent"},{"ref":"","title":"plain"}]}',3,3),
 (app.current_wid(),'workspace','','{"about":["shared"],"topics":[
   {"ref":"memory:f","title":"second"},{"ref":"memory:child"},{"ref":"memory:missing"}]}',4,4);
"#;

fn refs<'a>(view: &'a Value, scope: &str) -> Vec<&'a str> {
    view[scope]["content"]["topics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| string(v, "ref"))
        .collect()
}

#[tokio::test]
async fn core_scopes_preserve_order_and_recheck_all_evidence() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.read(&ctx).await.unwrap();
        assert!(tx.memory_core("other", "a").await.is_err());
        assert!(tx.memory_core("fixture", "b").await.is_err());
        let private = tx.memory_core("fixture", "a").await.unwrap();
        assert_eq!(private["bot"]["version"], 3);
        assert_eq!(private["workspace"]["version"], 4);
        assert_eq!(
            refs(&private, "bot"),
            ["memory:doc", "memory:f", "episode:ep", "memory:parent", ""]
        );
        assert_eq!(refs(&private, "workspace"), ["memory:f", "memory:child"]);
        let rendered = string(&private, "rendered");
        assert!(rendered.contains("- first") && rendered.contains("- [共享] second"));
        assert!(!rendered.contains("body"));
        let public = tx.core_for_audience("fixture", "a", true).await.unwrap();
        for scope in ["bot", "workspace"] {
            assert_eq!(public[scope]["content"]["about"], json!([]));
            assert!(refs(&public, scope).is_empty());
        }
        drop(tx);

        // A specific allow beats the wildcard at the same level, but a
        // separate topic outside the requested set can still veto the fact.
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.user_topic_access VALUES
          (app.current_wid(),'parent','*','none','a','','',1),
          (app.current_wid(),'parent','a','reader','a','','',1)",
        )
        .await;
        let mut tx = store.read(&ctx).await.unwrap();
        let public = tx.core_for_audience("fixture", "a", true).await.unwrap();
        assert_eq!(refs(&public, "bot"), ["memory:f"]);
        assert_eq!(refs(&public, "workspace"), ["memory:f", "memory:child"]);
        drop(tx);
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.user_topic_access VALUES
          (app.current_wid(),'outside','a','none','a','','',2)",
        )
        .await;
        let mut tx = store.read(&ctx).await.unwrap();
        let private = tx.memory_core("fixture", "a").await.unwrap();
        assert_eq!(refs(&private, "bot"), ["memory:doc", "episode:ep", ""]);
        assert!(refs(&private, "workspace").is_empty());
    })
    .await;
}

#[tokio::test]
async fn exact_headers_and_core_drop_pending_and_withdrawn_sources() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let reader = Reader {
            owner: "fixture",
            bot: "a",
            public: false,
            search_allowed: true,
        };
        let ids = ["f", "f", "bad", "parent", "missing"].map(str::to_owned);
        let filter = Filter {
            ids: &ids,
            exact: true,
            metadata_only: true,
            ..Default::default()
        };
        let mut tx = store.read(&ctx).await.unwrap();
        let rows = tx.memory_rows(&reader, Pool::Memory, &filter, 10).await.unwrap();
        let found = rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>();
        assert_eq!(found, ["f", "parent"]);
        for row in rows {
            assert_eq!(row.title, row.id);
            assert!(row.content.is_empty() && row.vector.is_none());
            assert_eq!(row.extra, json!({}));
        }
        drop(tx);
        let review = r#"INSERT INTO app.memory_deletion_reviews(wid,id,bot_id,message_ids,created_at)
                VALUES(app.current_wid(),'review','a','["msg"]',3)"#;
        let withdraw = "DELETE FROM app.memory_deletion_reviews;
                UPDATE app.message SET deleted_ms=4 WHERE id='msg'";
        for change in [review, withdraw] {
            db.seed(&store, &ctx, &fence, change).await;
            let mut tx = store.read(&ctx).await.unwrap();
            let rows = tx.memory_rows(&reader, Pool::Memory, &filter, 10).await.unwrap();
            assert!(rows.is_empty());
            let private = tx.memory_core("fixture", "a").await.unwrap();
            assert_eq!(refs(&private, "bot"), ["memory:doc", ""]);
            assert!(refs(&private, "workspace").is_empty());
        }
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let entry = JournalEntry {
            id: "forget".into(),
            plan: ForgetPlan {
                documents: vec!["doc".into()],
                ..Default::default()
            },
        };
        tx.queue_forget(&entry, None, Some(&FixtureCleanup)).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.read(&ctx).await.unwrap();
        let private = tx.memory_core("fixture", "a").await.unwrap();
        assert!(!refs(&private, "bot").contains(&"memory:doc"));
    })
    .await;
}

#[tokio::test]
async fn platform_selection_preserves_custom_choices_and_legacy_toggles() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let old = tx.memory_settings("fixture").await.unwrap();
        assert_eq!(old["memoryModelSource"], "custom");
        tx.save_memory_settings(
            "fixture",
            &json!({
                "version":old["version"],"enabled":true,"memoryModelSource":"platform",
                "model":"ignored","modelConnectionId":"ignored"
            }),
        )
        .await
        .unwrap();
        let selected = tx.memory_settings("fixture").await.unwrap();
        assert_eq!(selected["memoryModelSource"], "platform");
        assert_eq!(selected["model"], old["model"]);
        assert_eq!(selected["modelConnectionId"], old["modelConnectionId"]);
        tx.save_memory_settings(
            "fixture",
            &json!({"version":selected["version"],"enabled":false}),
        )
        .await
        .unwrap();
        let updated = tx.memory_settings("fixture").await.unwrap();
        assert_eq!(updated["memoryModelSource"], "platform");
        assert!(
            tx.save_memory_settings(
                "fixture",
                &json!({
                    "version":updated["version"],"enabled":true,"memoryModelSource":"other"
                })
            )
            .await
            .is_err()
        );
        tx.save_memory_settings(
            "fixture",
            &json!({
                "version":updated["version"],"enabled":true,"memoryModelSource":"custom"
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            tx.memory_settings("fixture").await.unwrap()["memoryModelSource"],
            "custom"
        );
        tx.commit().await.unwrap();
    })
    .await;
}
