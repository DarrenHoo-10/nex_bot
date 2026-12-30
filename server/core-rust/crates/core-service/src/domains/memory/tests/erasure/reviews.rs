use super::*;
use core_store::domains::memory::MemoryProgress;

// Observe the real scheduled input without contacting a model. Only a live,
// hash-verified reference may be used in the revision.
impl MemoryPorts<PgRead, PgWrite> for Local {
    fn finance<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn allowed<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn reflect<'a>(&'a self, _: &'a str, _: &'a str, _: Vec<Value>) -> Reply<'a, Value> {
        panic!("unexpected reflection")
    }
    fn submit<'a>(&'a self, _: &'a mut PgWrite, work: &'a Work) -> Reply<'a, ()> {
        Box::pin(async move {
            assert_eq!(work.kind, "message-deletion");
            assert!(work.organizer.is_none());
            let evidence = work.input[0]["evidence"].as_array().unwrap();
            assert_eq!(evidence.len(), 1);
            assert_eq!(evidence[0]["id"], "live");
            Ok(())
        })
    }
}

#[tokio::test]
async fn review_frozen_topic_messages() {
    check_withdrawal("a", "topic-only").await;
}

#[tokio::test]
async fn review_frozen_reply_from_the_same_task() {
    check_withdrawal("a", "reply").await;
}

#[tokio::test]
async fn review_frozen_copy_on_another_bot() {
    check_withdrawal("b", "copy-1").await;
}

async fn check_withdrawal(bot: &'static str, target: &'static str) {
    isolated(move |db| Box::pin(withdraw_and_review(db, bot, target))).await;
}

async fn withdraw_and_review(db: core_store::postgres::fixture::Database, bot: &str, target: &str) {
    let store = db.store().await;
    let parts = Request::get("/api/memory")
        .header("authorization", "owner")
        .body(())
        .unwrap()
        .into_parts()
        .0;
    let ctx = Auth(db.wid)
        .authorize(RouteId("/api/memory"), &parts, &call())
        .await
        .unwrap();
    let fence = ctx.claim(&store, &call()).await.unwrap();
    // More than a D07 page in total. The evidence bytes must still
    // exist at the first read, including the copied assistant response.
    db.seed(&store,&ctx,&fence,&format!(r#"
            INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES
                (app.current_wid(),'a','local-owner','active'),(app.current_wid(),'b','local-owner','active');
            INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES
                (app.current_wid(),'a','local-owner',100),(app.current_wid(),'b','local-owner',100);
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES
                (app.current_wid(),'topic','a','local-owner','open'),(app.current_wid(),'copies','b','local-owner','open'),
                (app.current_wid(),'kept','{bot}','local-owner','open');
            INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
                VALUES(app.current_wid(),'topic','a','private','{{}}',1);
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,objective,created_at,deadline_at,ended_at)
                VALUES(app.current_wid(),'task','a','local-owner','topic','succeeded','old',1,5,2);
            INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms,task_id) VALUES
                (app.current_wid(),'root','a','local-owner',1,'topic','user','message','root','root text',1,'task'),
                (app.current_wid(),'reply','a','local-owner',2,'topic','assistant','message','reply','old text',2,'task'),
                (app.current_wid(),'topic-only','a','local-owner',3,'topic','user','message','topic-only','old text',3,NULL),
                (app.current_wid(),'live','{bot}','local-owner',90,'kept','user','message','live','kept text',90,NULL);
            INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms)
                SELECT app.current_wid(),'copy-'||i,'b','local-owner',i,'copies','assistant','message','copy-'||i,'old text',i
                FROM generate_series(1,64) i;
            INSERT INTO app.chat_copies(wid,original,copy)
                SELECT app.current_wid(),'reply',id FROM app.message WHERE bot_id='b' AND conversation_id='copies';
            INSERT INTO app.workspace_memory_settings(wid,id,enabled) VALUES(app.current_wid(),1,1);
            INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at,cursor_seq)
                VALUES(app.current_wid(),'{bot}',1,0,90);
            INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
                SELECT app.current_wid(),'mixed','{bot}','fact','mixed','combined text',
                   jsonb_agg(jsonb_build_object('id',id,'hash',encode(sha256(convert_to(content,'UTF8')),'hex')))::text,1,1
                FROM app.message WHERE id IN ('{target}','live')
        "#)).await;
    let reader = Reader {
        owner: OWNER,
        bot,
        public: false,
        search_allowed: true,
    };
    let ids = ["mixed".to_string()];
    let filter = Filter {
        ids: &ids,
        exact: true,
        ..Default::default()
    };
    let rows = || async {
        store
            .read(&ctx)
            .await
            .unwrap()
            .memory_rows(&reader, Pool::Memory, &filter, 1)
            .await
            .unwrap()
    };
    assert_eq!(rows().await.len(), 1);
    let mut tx = store.write(&ctx, &fence).await.unwrap();
    if target == "topic-only" {
        tx.delete_topic("a", "topic", &Local).await.unwrap();
    } else {
        tx.revoke_chat("a", &["root".into()], true, &Local)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let state:(bool,bool,i64,i64)=sqlx::query_as("SELECT
            EXISTS(SELECT FROM app.message_deletion_jobs WHERE completed_at IS NULL AND NOT message_ids::jsonb ? $1),
            EXISTS(SELECT FROM app.message WHERE id=$1 AND content='old text'),
            (SELECT count(*) FROM app.memory_deletion_reviews),
            (SELECT count(*) FROM app.memory_deletion_reviews WHERE bot_id=$2 AND message_ids ? $1)")
            .bind(target).bind(bot).fetch_one(&db.admin).await.unwrap();
    assert_eq!(state, (true, true, 2, 1));
    assert!(rows().await.is_empty());
    drain_chat(&store, &ctx, &fence).await;
    let erased: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM app.message_deletion_jobs WHERE completed_at IS NOT NULL)
           AND EXISTS(SELECT FROM app.message WHERE id=$1 AND content='[已遗忘]')",
    )
    .bind(target)
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert!(erased);
    assert!(rows().await.is_empty());
    let page = store
        .read(&ctx)
        .await
        .unwrap()
        .review_maintenance(OWNER)
        .await
        .unwrap()
        .unwrap();
    let mut tx = store.write(&ctx, &fence).await.unwrap();
    tx.maintain_reviews(OWNER, &page).await.unwrap();
    tx.commit().await.unwrap();
    // Migration initialization and dispatch use different transactions.
    // Re-reading the proposal must not consume the deletion review.
    for expected in [MemoryProgress::Continue, MemoryProgress::Moved] {
        let plan = store
            .read(&ctx)
            .await
            .unwrap()
            .prepare_memory(OWNER, bot)
            .await
            .unwrap()
            .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            tx.schedule_memory(OWNER, &Local, plan).await.unwrap(),
            expected
        );
        tx.commit().await.unwrap();
    }
    let key: String = sqlx::query_scalar(
        "SELECT id FROM app.memory_work WHERE bot_id=$1 AND kind='message-deletion'",
    )
    .bind(bot)
    .fetch_one(&db.admin)
    .await
    .unwrap();
    let mut tx = store.write(&ctx, &fence).await.unwrap();
    let answer = json!({"action":"revise","sources":["live"],"title":"kept","content":"kept text"});
    assert!(
        tx.memory_complete(OWNER, &key, &answer, &Local)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    let visible = rows().await;
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].content, "kept text");
    assert_eq!(visible[0].version, 2);
}
