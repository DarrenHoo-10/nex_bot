use super::*;
use core_domain::domains::library::{Change, MemoryWrite, wiki::Page};
use std::sync::Arc;

#[tokio::test]
async fn move_requires_snapshot_membership_even_after_promotion() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,WITH_BOOK).await;
        db.seed(&store,&ctx,&fence,"UPDATE app.memory_documents SET book_id=NULL WHERE id='doc'").await;
        let bridge=LibraryBridge{wid:db.wid,gate:Arc::new(Gate(false))};
        let mut page=Page{id:"doc".into(),version:2,access_level:"L2".into(),..Default::default()};
        // Two callers observed the same legacy page. The first promotion
        // commits between the other's snapshot and its conditional write.
        let mut first=store.write(&ctx,&fence).await.unwrap();
        bridge.change(&mut first,Change::Move{page:&page,source_book:None,book_id:"book",slug:"index",order:0},"owner",3).await.unwrap();
        first.commit().await.unwrap();
        for version in [2,3] {
            page.version=version;
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            for edit in [
                Change::Delete{page:&page,source_book:None},
                Change::Move{page:&page,source_book:None,book_id:"other",slug:"next",order:0},
                Change::Share{page:&page,source_book:None,level:"L3"}
            ]{
                assert!(matches!(bridge.change(&mut tx,edit,"owner",4).await,Err(CoreError::Legacy{status:409,..})));
            }
            tx.commit().await.unwrap();
        }
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        bridge.change(&mut tx,Change::Move{page:&page,source_book:Some("book"),book_id:"other",slug:"next",order:0},"owner",5).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(bridge.change(&mut tx,Change::Move{page:&page,source_book:Some("book"),book_id:"book",slug:"back",order:0},"owner",6).await.is_err());
        let live:(i64,String,String)=sqlx::query_as("SELECT d.version,d.book_id,v.content FROM app.memory_documents d
            JOIN app.memory_document_versions v ON v.document_id=d.id AND v.version=d.version WHERE d.id='doc'")
            .fetch_one(tx.connection()).await.unwrap();
        assert_eq!(live,(4,"other".into(),"secret body".into()));
        tx.commit().await.unwrap();
        for matched in [true,false] {
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            let mut plan=ForgetPlan::default();
            if matched {plan.matched_kb_books=Some(vec!["other".into()])} else {plan.kb_books.push("other".into());}
            tx.queue_forget(&JournalEntry{id:id(),plan},None,Some(&FixtureCleanup)).await.unwrap();
            page.version=4;
            assert!(bridge.change(&mut tx,Change::Move{page:&page,source_book:Some("other"),book_id:"book",slug:"hidden",order:0},"owner",7).await.is_err());
            drop(tx);
        }
    }).await;
}

#[tokio::test]
async fn episode_fields_and_retention_are_bounded_before_writes() {
    isolated(|db|async move {
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let sources=json!([{"id":"msg","sourceHash":"h","conversation":"chat","time":1,"seq":1,"role":"user"},
            {"id":"second","sourceHash":"h2","conversation":"chat","time":2,"seq":2,"role":"user"}]);
        let mut job=Work{id:id(),bot:"a".into(),kind:"episode".into(),organizer:None,input:sources,settings:json!({})};
        let meta=json!({"source_ids":["msg","second"]});
        for extra in [json!({"openItems":"bad"}),json!({"openItems":[1]}),json!({"openItems":["password=unsafe-test"]}),
            json!({"openItems":["长".repeat(5600)]}),json!({"detail":[]}),json!({"detail":{"token":"test-value"}}),
            json!({"detail":{"nested":["password=unsafe-test"]}}),json!({"detail":{"text":"长".repeat(5600)}})] {
            let mut answer=json!({"title":"小结","summary":"正文"});
            answer.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            assert!(tx.apply_memory_answer("fixture",&meta,&job,&answer).await.is_err());
        }
        tx.apply_memory_answer("fixture",&meta,&job,&json!({"title":"小结","summary":"正文","openItems":["计划"]})).await.unwrap();
        let rows:Vec<(String,String)>=sqlx::query_as("SELECT open_items,detail_json FROM app.conversation_episodes").fetch_all(tx.connection()).await.unwrap();
        assert_eq!(rows,[(json!(["计划"]).to_string(),"{}".into())]);
        job.kind="retain".into();
        let item=json!({"title":"计划","content":"周三阅读","sources":["msg","msg"]});
        assert!(tx.apply_memory_answer("fixture",&meta,&job,&json!({"items":vec![item.clone();31]})).await.is_err());
        let mut too_many=item.clone();
        too_many["sources"]=json!(vec!["msg";1000]);
        assert!(tx.apply_memory_answer("fixture",&meta,&job,&json!({"items":[too_many]})).await.is_err());
        tx.apply_memory_answer("fixture",&meta,&job,&json!({"items":[item]})).await.unwrap();
        let sizes:Vec<i32>=sqlx::query_scalar("SELECT jsonb_array_length(refs_json::jsonb) FROM app.assistant_memories WHERE content='周三阅读'")
           .fetch_all(tx.connection()).await.unwrap();
        assert_eq!(sizes,[1]);
    }).await;
}

#[tokio::test]
async fn delegated_messages_and_removed_topic_marks_cannot_be_archived() {
    isolated(|db|async move {
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"DELETE FROM app.assistant_topic_evidence; DELETE FROM app.assistant_topics; DELETE FROM app.assistant_memories;
          INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at,cursor_seq) VALUES(app.current_wid(),'a',1,1,3);
          INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
            VALUES(app.current_wid(),'delegated','a','fixture','chat','succeeded',1,9,4);
          INSERT INTO app.topic_delegations(wid,task_id,topic_id,target_bot_id,created_at) VALUES(app.current_wid(),'delegated','topic','b',3);
          INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms,task_id)
            SELECT app.current_wid(),r,'a','fixture',n,'chat',r,'message',r,'隔离',n,'delegated' FROM (VALUES('peer',2),('assistant',3)) v(r,n);
          INSERT INTO app.conversation_topic_marks(wid,conversation_id,input_seq,created_at) VALUES(app.current_wid(),'chat',3,1)").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(tx.memory_schedule("fixture","a",&Inbox).await.unwrap());
        let row:Value=sqlx::query_scalar("SELECT to_jsonb(w) FROM app.memory_work w").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(row["source_ids"],json!(["msg"]));
        assert!(tx.current_work("fixture",&row).await.unwrap().is_some());
        sqlx::query("DELETE FROM app.conversation_topic_marks").execute(tx.connection()).await.unwrap();
        assert!(tx.current_work("fixture",&row).await.unwrap().is_none());
    }).await;
}

#[tokio::test]
async fn repeated_topic_ids_are_a_validation_error_and_aliases_obey_the_limit() {
    for key in ["items", "topics"] {
        for field in ["body", "content"] {
            assert!(topics::oversized_topic(
                &json!({(key):[{(field):"文".repeat(900)}]})
            ));
        }
    }
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, BASE).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let answer = json!({"items":[{"id":"t","content":"一"},{"id":"t","content":"二"}]});
        assert!(matches!(
            tx.merge_topics("a", &[], &answer).await,
            Err(CoreError::Legacy { status: 400, .. })
        ));
    })
    .await;
}

#[tokio::test]
async fn compact_catalog_preserves_composer_without_exposing_text() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, BASE).await;
        let bridge = LibraryBridge {
            wid: db.wid,
            gate: Arc::new(Gate(false)),
        };
        let mut tx = store.read(&ctx).await.unwrap();
        let catalog = bridge.catalog(&mut tx).await.unwrap();
        let full = bridge.owned_snapshot(&mut tx).await.unwrap();
        assert_eq!(catalog.source.compose_bot.as_deref(), Some("b"));
        assert_eq!(catalog.source.compose_bot, full.source.compose_bot);
        assert!(
            catalog
                .source
                .documents
                .iter()
                .all(|d| d.page.content.is_empty())
        );
        assert!(catalog.source.materials.is_empty());
        drop(tx);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.queue_forget(
            &JournalEntry {
                id: id(),
                plan: ForgetPlan {
                    bots: vec!["b".into()],
                    ..Default::default()
                },
            },
            None,
            Some(&FixtureCleanup),
        )
        .await
        .unwrap();
        assert!(
            bridge
                .catalog(&mut tx)
                .await
                .unwrap()
                .source
                .compose_bot
                .is_none()
        );
        drop(tx);
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.workspace_memory_settings SET enabled=0",
        )
        .await;
        let mut read = store.read(&ctx).await.unwrap();
        assert!(
            bridge
                .catalog(&mut read)
                .await
                .unwrap()
                .source
                .compose_bot
                .is_none()
        );
    })
    .await;
}

#[tokio::test]
async fn whole_book_delete_rechecks_and_invalidates_the_complete_locked_set() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,WITH_BOOK).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,book_id)
              SELECT app.current_wid(),id,'personal','fixture','workspace','题目',id,repeat('a',64),'{}','active',1,1,book FROM (VALUES('second','book'),('unrelated','other')) t(id,book);
          INSERT INTO app.memory_content SELECT wid,id,'正文' FROM app.memory_documents WHERE id<>'doc';
          INSERT INTO app.memory_vectors SELECT wid,'document',id,'v',1,decode('0000803f','hex'),content_hash,1 FROM app.memory_documents WHERE id<>'doc';
          INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,kind,title,content,content_hash,source_ref,created_at,updated_at)
             VALUES(app.current_wid(),'note','personal','fixture','workspace','fact','笔记','正文',repeat('a',64),'doc:second:1',1,2)").await;
        let bridge=LibraryBridge{wid:db.wid,gate:Arc::new(Gate(false))};
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        for bad in [vec![("doc",2)],vec![("doc",1),("second",1)],vec![("doc",2),("doc",2)],vec![("doc",2),("unrelated",1)]] {
            assert!(matches!(bridge.delete_book_pages(&mut tx,"book",&bad,"owner",20).await, Err(CoreError::Legacy{status:409,..})));
        }
        let members=[("doc",2),("second",1)];
        tx.queue_forget(&JournalEntry{id:id(),plan:ForgetPlan{documents:vec!["second".into()],..Default::default()}},None,Some(&FixtureCleanup)).await.unwrap();
        assert!(bridge.delete_book_pages(&mut tx,"book",&members,"owner",20).await.is_err());
        drop(tx);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        bridge.delete_book_pages(&mut tx,"book",&members,"owner",20).await.unwrap();
        tx.commit().await.unwrap();
        let mut read=store.read(&ctx).await.unwrap();
        let counts:(i64,i64,i64,i64)=sqlx::query_as("SELECT
            (SELECT count(*) FROM app.memory_documents WHERE status='deleted' AND (id,version) IN (('doc',3),('second',2))),
            (SELECT count(*) FROM app.memory_vectors WHERE ref_id<>'unrelated'),
            (SELECT count(*) FROM app.workspace_memories WHERE id='note' AND status='deleted'),
            (SELECT count(*) FROM app.memory_changes WHERE action='kb.page.delete')")
            .fetch_one(read.connection()).await.unwrap();
        assert_eq!(counts,(2,0,1,2));
        let ids:Vec<String>=sqlx::query_scalar("SELECT id FROM app.memory_documents WHERE status='active'").fetch_all(read.connection()).await.unwrap();
        assert_eq!(ids,["unrelated"]);
    }).await;
}
