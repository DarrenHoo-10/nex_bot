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
            let book=core_domain::domains::library::wiki::Book{id:"other".into(),scope:"workspace".into(),..Default::default()};
            let mut edited=page.clone();
            edited.version=5;
            let fresh=Page{id:"new".into(),version:1,..page.clone()};
            assert!(bridge.lock_delete_target(&mut tx,"doc",false).await.is_err());
            for change in [
                Change::Put{book:&book,page:&fresh,previous:None},
                Change::Put{book:&book,page:&edited,previous:Some(4)},
                Change::Delete{page:&page,source_book:Some("other")},
                Change::Share{page:&page,source_book:Some("other"),level:"L1"}
            ]{
                assert!(matches!(bridge.change(&mut tx,change,"owner",7).await,Err(CoreError::Legacy{status:409,..})));
            }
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
          INSERT INTO app.assistant_memory_settings(wid,bot_id,updated_at,cursor_seq) VALUES(app.current_wid(),'a',1,3);
          INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
            VALUES(app.current_wid(),'delegated','a','fixture','chat','succeeded',1,9,4);
          INSERT INTO app.topic_delegations(wid,task_id,topic_id,target_bot_id,created_at) VALUES(app.current_wid(),'delegated','topic','b',3);
          INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms,task_id)
            SELECT app.current_wid(),r,'a','fixture',n,'chat',r,'message',r,'隔离',n,'delegated' FROM (VALUES('peer',2),('assistant',3)) v(r,n);
          INSERT INTO app.conversation_topic_marks(wid,conversation_id,input_seq,created_at) VALUES(app.current_wid(),'chat',3,1)").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(tx.request_memory_archive("fixture","a","chat").await.unwrap());
        assert!(tx.memory_schedule("fixture","a",&Inbox).await.unwrap());
        let row:Value=sqlx::query_scalar("SELECT to_jsonb(w) FROM app.memory_work w").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(row["source_ids"],json!(["msg"]));
        assert!(tx.current_work("fixture",&row).await.unwrap().is_some());
        sqlx::query("DELETE FROM app.conversation_topic_marks").execute(tx.connection()).await.unwrap();
        assert!(tx.current_work("fixture",&row).await.unwrap().is_some());
        sqlx::query("DELETE FROM app.memory_episode_requests").execute(tx.connection()).await.unwrap();
        assert!(tx.current_work("fixture",&row).await.unwrap().is_none());
        assert!(tx.request_memory_archive("fixture","a","chat").await.unwrap());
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
        db.seed(&store,&ctx,&fence,"INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode)
           VALUES(app.current_wid(),'b','personal','fixture','{}','ask')").await;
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

#[tokio::test]
async fn pending_review_and_physical_deletion_have_independent_lifetimes() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        let reader=Reader{owner:"fixture",bot:"b",public:false,search_allowed:true};
        let ids=["f".to_owned()];
        let filter=Filter{ids:&ids,exact:true,..Default::default()};
        let mut read=store.read(&ctx).await.unwrap();
        assert_eq!(read.memory_rows(&reader,Pool::Memory,&filter,1).await.unwrap().len(),1);
        drop(read);
        // Retain the old evidence bytes to distinguish the independent
        // review barrier from filtering by deleted_ms or the tombstone text.
        db.seed(&store,&ctx,&fence,r#"INSERT INTO app.message_deletion_jobs(wid,id,bot_id,message_ids,created_at,cursor,document_cursor)
          VALUES(app.current_wid(),'physical','a','["msg"]',1,0,2),(app.current_wid(),'empty','a','[]',0,3,4);
          UPDATE app.message_deletion_jobs SET cursor=100,completed_at=8 WHERE id='physical'"#).await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        // D07's runtime insert alone is never a source of review rows.
        let absent:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.memory_deletion_reviews)").fetch_one(tx.connection()).await.unwrap();
        assert!(absent);
        let page:Vec<_>=(0..65).map(|i|format!("unreferenced-{i}")).collect();
        tx.memory_revoke_messages("a",&page).await.unwrap();
        let sizes:Vec<i32>=sqlx::query_scalar("SELECT jsonb_array_length(message_ids) FROM app.memory_deletion_reviews ORDER BY 1")
            .fetch_all(tx.connection()).await.unwrap();
        assert_eq!(sizes,[1,64]);
        assert!(tx.review_batch("fixture","a").await.unwrap().is_empty());
        assert!(tx.review_batch("fixture","a").await.unwrap().is_empty());
        let independent:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.memory_deletion_reviews)
           AND EXISTS(SELECT FROM app.message_deletion_jobs WHERE id='empty' AND cursor=3 AND completed_at IS NULL)")
           .fetch_one(tx.connection()).await.unwrap();
        assert!(independent);
        tx.memory_revoke_messages("a",&["msg".into()]).await.unwrap();
        tx.memory_revoke_messages("a",&["msg".into()]).await.unwrap();
        assert!(tx.memory_rows(&reader,Pool::Memory,&filter,1).await.unwrap().is_empty());
        let review:(String,i64,i64)=sqlx::query_as("SELECT id,cursor,document_cursor FROM app.memory_deletion_reviews")
            .fetch_one(tx.connection()).await.unwrap();
        assert_ne!(review.0,"physical");
        assert_eq!((review.1,review.2),(0,0));
        assert_eq!(tx.review_batch("fixture","a").await.unwrap()[0]["job"],review.0);
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.memory_deletion_reviews").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(count,1);
    }).await
}

#[tokio::test]
async fn deletion_review_import_preserves_only_unfinished_legacy_work() {
    isolated(|db|async move{
        db.phase("IMPORTING").await;
        let mut tx=db.import.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)").bind(db.wid.to_string()).execute(&mut *tx).await.unwrap();
        sqlx::query("SELECT control.bind_batch(control.start_batch(decode(repeat('00',32),'hex'),'review'))").execute(&mut *tx).await.unwrap();
        sqlx::query(r#"INSERT INTO app.message_deletion_jobs(wid,id,bot_id,message_ids,created_at,cursor,document_cursor,completed_at)
           VALUES(app.current_wid(),'done','a','["old"]',1,1,2,3),
                 (app.current_wid(),'open','b','["frozen"]',2,3,4,NULL)"#).execute(&mut *tx).await.unwrap();
        let rows:Vec<(String,Value,i64,i64)>=sqlx::query_as("SELECT bot_id,message_ids,cursor,document_cursor FROM app.memory_deletion_reviews")
           .fetch_all(&mut *tx).await.unwrap();
        assert_eq!(rows,vec![("b".into(),json!(["frozen"]),3,4)]);
        tx.rollback().await.unwrap();
    }).await
}

#[tokio::test]
async fn timed_out_publication_rolls_back_the_fence_and_all_projections() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, BASE).await;
        let entry = JournalEntry {
            id: id(),
            plan: ForgetPlan {
                messages: vec!["msg".into()],
                ..Default::default()
            },
        };
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.queue_forget(&entry, None, Some(&FixtureCleanup))
            .await
            .unwrap();
        let error = sqlx::query("SELECT pg_sleep(3)")
            .execute(tx.connection())
            .await
            .unwrap_err();
        assert_eq!(db_error(error), CoreError::Busy);
        drop(tx);
        let mut retry = store.write(&ctx, &fence).await.unwrap();
        let clean: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS(SELECT FROM app.memory_forget_rules)
            AND NOT EXISTS(SELECT FROM app.memory_pending_targets)
            AND NOT EXISTS(SELECT FROM app.message_deletion_jobs)
            AND EXISTS(SELECT FROM app.message WHERE id='msg' AND content='周报')",
        )
        .fetch_one(retry.connection())
        .await
        .unwrap();
        assert!(clean);
        retry
            .queue_forget(&entry, None, Some(&FixtureCleanup))
            .await
            .unwrap();
        retry.commit().await.unwrap();
    })
    .await
}

#[tokio::test]
async fn library_ports_scan_unindexed_sources_and_use_authorized_pool() {
    use core_domain::domains::library::Sources;
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,WITH_BOOK).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,kind,title,content,content_hash,created_at,updated_at)
            SELECT app.current_wid(),k,'personal','fixture','workspace','fact','笔记','内容',repeat('a',64),1,1 FROM unnest(ARRAY['a','b']) k;
            INSERT INTO app.matter_pages VALUES(app.current_wid(),'doc','project','[]','',false,0,'[]','[]',1,'{}',1)").await;
        let bridge=LibraryBridge{wid:db.wid,gate:Arc::new(Gate(false))};
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert_eq!(bridge.document_ids_after(&mut tx,"",4).await.unwrap(),["doc"]);
        assert!(bridge.document_ids_after(&mut tx,"doc",4).await.unwrap().is_empty());
        assert_eq!(bridge.note_ids_after(&mut tx,"a",4).await.unwrap(),["b"]);
        assert_eq!(bridge.automatic_body(&mut tx,"doc",1).await.unwrap().as_deref(),Some("history"));
        assert_eq!(bridge.lexical_pages(&mut tx,"周报",&["doc".into()]).await.unwrap(),["doc"]);
        assert!(bridge.lexical_pages(&mut tx,"周报",&["other".into()]).await.unwrap().is_empty());
        tx.queue_forget(&JournalEntry{id:id(),plan:ForgetPlan{documents:vec!["doc".into()],workspace_memories:vec!["b".into()],..Default::default()}},None,Some(&FixtureCleanup)).await.unwrap();
        assert!(bridge.document_ids_after(&mut tx,"",4).await.unwrap().is_empty());
        assert!(bridge.note_ids_after(&mut tx,"a",4).await.unwrap().is_empty());
        assert!(bridge.automatic_body(&mut tx,"doc",1).await.unwrap().is_none());
    }).await
}

#[tokio::test]
async fn batch_edits_refresh_terms_and_remove_only_affected_vectors() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,kind,title,content,content_hash,created_at,updated_at)
             SELECT app.current_wid(),k,'personal','fixture','workspace','fact','旧版','保留正文',repeat('a',64),1,1 FROM unnest(ARRAY['first','second','other']) k;
           INSERT INTO app.memory_vectors SELECT wid,'workspace_memory',id,'v',1,decode('0000803f','hex'),content_hash,1 FROM app.workspace_memories;
           UPDATE app.workspace_memories SET title='新版新版' WHERE id IN ('first','second');
           UPDATE app.memory_content SET content='修订正文' WHERE document_id='doc';
           UPDATE app.memory_documents SET summary='摘要示例' WHERE id='doc'").await;
        let mut read=store.read(&ctx).await.unwrap();
        let checks:(i64,i64,i64,i64,i64,i64)=sqlx::query_as("SELECT
           (SELECT count(*) FROM app.memory_posting WHERE kind='workspace_memory' AND gram='旧版' AND ref='other'),
           (SELECT count(*) FROM app.memory_posting WHERE kind='workspace_memory' AND gram='新版' AND tf=2),
           (SELECT count(*) FROM app.memory_posting WHERE kind='workspace_memory' AND gram='保留正'),
           (SELECT count(*) FROM app.memory_posting WHERE kind='body' AND gram='修订'),
           (SELECT count(*) FROM app.memory_posting WHERE kind='summary' AND gram='摘要'),
           (SELECT count(*) FROM app.memory_vectors WHERE ref_id<>'other')")
            .fetch_one(read.connection()).await.unwrap();
        assert_eq!(checks,(1,2,3,1,1,0));
        drop(read);
        db.seed(&store,&ctx,&fence,"UPDATE app.workspace_memories SET status='deleted' WHERE id<>'other'; DELETE FROM app.memory_document_versions; DELETE FROM app.memory_content; DELETE FROM app.memory_documents").await;
        let mut read=store.read(&ctx).await.unwrap();
        let leaked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.memory_posting WHERE kind IN ('body','document','summary') OR (kind='workspace_memory' AND ref<>'other'))")
            .fetch_one(read.connection()).await.unwrap();
        assert!(!leaked);
    }).await
}

#[tokio::test]
async fn release_shared_book_preserves_visible_workspace_pages() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,bot_id,status,version,created_at,updated_at)
          VALUES(app.current_wid(),'book','personal','fixture','book','shared','','workspace','a','active',1,1,1);
          UPDATE app.memory_documents SET bot_id='a',book_id='book' WHERE id='doc'").await;
        let bridge=LibraryBridge{wid:db.wid,gate:Arc::new(Gate(false))};
        for set in ["bot_id='b'","bot_id=NULL,status='deleted'","bot_id=NULL,owner_user_id='other'","bot_id=NULL,scope='bot'"]{
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            let e=sqlx::query(&format!("UPDATE app.kb_books SET {set} WHERE id='book'")).execute(tx.connection()).await.unwrap_err();
            assert_eq!(e.as_database_error().unwrap().code().as_deref(),Some("23503"));
        }
        db.seed(&store,&ctx,&fence,"UPDATE app.kb_books SET bot_id=NULL,version=version+1,updated_at=2 WHERE id='book'").await;
        let mut read=store.read(&ctx).await.unwrap();
        let docs=bridge.pages(&mut read,&["doc".into()]).await.unwrap();
        assert_eq!(docs.len(),1);
        assert_eq!(docs[0].page.content,"secret body");
        assert_eq!(docs[0].book_id.as_deref(),Some("book"));
        assert!(docs[0].bot_id.is_none());
    }).await;
}
#[tokio::test]
async fn workspace_settings_preserve_progress_and_retries_including_retired_bots() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, BASE).await;
        db.seed(&store, &ctx, &fence, "
            INSERT INTO app.assistant_memory_settings(wid,bot_id,updated_at,cursor_seq,next_attempt,last_error)
            VALUES(app.current_wid(),'a',10,42,987654321,'retry');
            INSERT INTO app.assistant_memory_steps(wid,bot_id,step,failures,next_at,error,updated_at)
            VALUES(app.current_wid(),'a','retain',3,987654321,'retry',10);
            UPDATE app.bots SET status='archived' WHERE id='b';
            INSERT INTO app.bots(wid,id,owner_user_id,status)
            VALUES(app.current_wid(),'gone','fixture','deleted'),
                  (app.current_wid(),'fresh','fixture','active');").await;

        for enabled in [true,false,true] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let prior = tx.memory_settings("fixture").await.unwrap();
            tx.save_memory_settings("fixture",&json!({"version":prior["version"],"enabled":enabled})).await.unwrap();
            tx.commit().await.unwrap();
            let mut tx = store.read(&ctx).await.unwrap();
            assert_eq!(tx.memory_settings("fixture").await.unwrap()["enabled"], i64::from(enabled));
            let unchanged: bool = sqlx::query_scalar(
                "SELECT (SELECT count(*) FROM app.assistant_memory_settings)=2 AND EXISTS(
                SELECT FROM app.assistant_memory_settings s JOIN app.assistant_memory_steps t USING(wid,bot_id)
                WHERE s.bot_id='a' AND s.cursor_seq=42 AND s.updated_at=10 AND s.next_attempt=987654321
                    AND s.last_error='retry' AND t.failures=3 AND t.next_at=987654321)",
            ).fetch_one(tx.connection()).await.unwrap();
            assert!(unchanged);
            let due=tx.memory_candidates("fixture").await.unwrap();
            assert_eq!(due.contains(&("fresh".into(),true)), enabled);
            assert!(due.iter().all(|(id,_)| id!="b" && id!="gone"));
        }
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.ensure_memory_progress("fixture","fresh").await.unwrap();
        tx.ensure_memory_progress("fixture","fresh").await.unwrap();
        assert!(tx.memory_candidates("fixture").await.unwrap().contains(&("fresh".into(),false)));
        tx.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn memory_queue_survives_model_edits_and_rejects_obsolete_writes() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, BASE).await;
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.assistant_memory_settings(wid,bot_id,updated_at)
            VALUES(app.current_wid(),'a',1)",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(tx.memory_schedule("fixture", "a", &Inbox).await.unwrap());
        let key: String = sqlx::query_scalar("SELECT id FROM app.memory_work WHERE bot_id='a'")
            .fetch_one(tx.connection())
            .await
            .unwrap();
        let input = json!({"version":0,"enabled":true,"memoryModelSource":"platform"});
        tx.save_memory_settings("fixture", &input).await.unwrap();
        assert!(tx.save_memory_settings("fixture", &input).await.is_err());
        let row: Value =
            sqlx::query_scalar("SELECT to_jsonb(w) FROM app.memory_work w WHERE id=$1")
                .bind(&key)
                .fetch_one(tx.connection())
                .await
                .unwrap();
        let pending = tx.current_work("fixture", &row).await.unwrap().unwrap();
        assert_eq!(pending.settings["memoryModelSource"], "platform");
        assert_eq!(pending.settings["version"], 1);
        tx.save_memory_settings(
            "fixture",
            &json!({"version":1,"enabled":true,"memoryModelSource":"custom"}),
        )
        .await
        .unwrap();
        assert!(
            tx.memory_complete("fixture", &key, &json!({"items":[]}), &Inbox)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
    })
    .await;
}
