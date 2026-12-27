use super::*;

const BOT: &str = "INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
    INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'bot','fixture','active')";

async fn short_lock_wait(tx: &mut PgWrite) {
    sqlx::query("SET LOCAL lock_timeout='25ms'")
        .execute(tx.connection())
        .await
        .unwrap();
}

#[tokio::test]
async fn slow_image_retries_the_whole_message_without_blocking_the_next() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, BOT).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[6; 32]).unwrap();
        let media = || Media {
            images: ["a", "b"]
                .into_iter()
                .map(|key| ChatImage {
                    key: key.into(),
                    quoted: false,
                    object: None,
                    upload: core_domain::domains::attachments::upload(
                        &json!({"botId":"bot","name":format!("{key}.png"),"data":"iVBORw0KGgo="}),
                        &cipher,
                    )
                    .unwrap(),
                })
                .collect(),
            ..Default::default()
        };
        let post =
            json!({"content":[[{"tag":"img","image_key":"a"},{"tag":"img","image_key":"b"}]]});
        let payload = json!({"message":{"message_type":"post","content":post.to_string()}});
        let mut tx = store.write(&ctx, &f).await.unwrap();
        sqlx::query("INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,created_at,state,payload)
            VALUES(app.current_wid(),'a','c','slow','p2p','alice',1,'pending',$1)")
            .bind(payload.to_string()).execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
        sqlx::raw_sql(
            "CREATE FUNCTION app.slow_image() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN PERFORM pg_sleep(0.82); RETURN NEW; END $$;
            CREATE TRIGGER slow_image AFTER INSERT ON app.chat_attachments FOR EACH ROW
                WHEN (NEW.name='a.png') EXECUTE FUNCTION app.slow_image()",
        )
        .execute(&db.admin)
        .await
        .unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let (x, _) = tx.feishu_next_inbound().await.unwrap().unwrap();
        assert_eq!(
            tx.route_feishu_media(&x, None, None, &Fixture, &Local, media())
                .await,
            Err(CoreError::Busy)
        );
        let partial: i64 = sqlx::query_scalar("SELECT count(*) FROM app.chat_attachments")
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert_eq!(partial, 1);
        drop(tx);
        sqlx::query("DROP TRIGGER slow_image ON app.chat_attachments")
            .execute(&db.admin)
            .await
            .unwrap();

        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.feishu_inbound_failure(&x, false).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        private_input(
            &mut tx,
            "next",
            "text",
            json!({"text":"next"}),
            Media::default(),
        )
        .await;
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let (retry, _) = tx.feishu_next_inbound().await.unwrap().unwrap();
        assert_eq!(retry.message_id, "slow");
        assert_eq!(retry.attempts, 1);
        tx.route_feishu_media(&retry, None, None, &Fixture, &Local, media())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let counts: (i64, i64) =
            sqlx::query_as("SELECT count(*),count(DISTINCT message_id) FROM app.chat_attachments")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(counts, (2, 1));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn locked_replies_stop_at_the_last_durable_sequence_and_resume() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        let vault = VaultKey::from_root(&[5; 32], None).unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, BOT).await;
        db.seed(&store, &ctx, &f, "
            INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES(app.current_wid(),'bot','fixture',15);
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'conv','bot','fixture','open');
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
                SELECT app.current_wid(),'task'||n,'bot','fixture','conv','succeeded',1,100,2 FROM generate_series(1,14) n;
            INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,task_id,created_at,state,conversation_id)
                SELECT app.current_wid(),'a','c','m'||n,'p2p','alice','task'||n,n,'routed','conv' FROM generate_series(1,14) n;
            INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,content,source_key,task_id,created_ms)
                SELECT app.current_wid(),'answer'||n,'bot','fixture',n,'assistant','message','text','src'||n,'task'||n,n FROM generate_series(1,14) n").await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        for n in 2..=13 {
            let source = format!("placeholder:a:c:m{n}");
            assert!(
                tx.enqueue_feishu(&Intent {
                    source: &source,
                    ..reply(0)
                })
                .await
                .unwrap()
            );
        }
        sqlx::query("UPDATE app.feishu_delivery_parts SET state='cancelled'")
            .execute(tx.connection())
            .await
            .unwrap();
        tx.commit().await.unwrap();

        // Keep all twelve placeholders locked across several writer commits.
        let mut locks = db.admin.begin().await.unwrap();
        let held = sqlx::query("SELECT id FROM app.feishu_delivery_parts FOR UPDATE")
            .fetch_all(&mut *locks)
            .await
            .unwrap();
        assert_eq!(held.len(), 12);
        for (seq, waiting, queued) in [(4, 3, 1), (7, 6, 1), (10, 9, 1), (13, 12, 1), (14, 12, 2)] {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            short_lock_wait(&mut tx).await;
            assert!(tx.feishu_publish_batch(&vault).await.unwrap());
            tx.commit().await.unwrap();
            let saved: (i64, i64, i64) = sqlx::query_as(
                "SELECT seq,(SELECT count(*) FROM app.feishu_reply_waiting WHERE reason='error'),
                 (SELECT count(*) FROM app.feishu_delivery_parts WHERE source_key LIKE 'reply:%')
                 FROM app.feishu_reply_cursors WHERE bot_id='bot'",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(saved, (seq, waiting, queued));
        }
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.feishu_reply_waiting SET next_at=0",
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        short_lock_wait(&mut tx).await;
        assert!(tx.feishu_waiting(&vault).await.unwrap());
        tx.commit().await.unwrap();
        let due: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.feishu_reply_waiting WHERE next_at=0 AND failures=0",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(due, 9);
        locks.rollback().await.unwrap();

        // One permanently busy first item cannot keep its siblings from running.
        let mut locks = db.admin.begin().await.unwrap();
        sqlx::query("SELECT id FROM app.feishu_delivery_parts WHERE source_key='placeholder:a:c:m2' FOR UPDATE")
            .fetch_one(&mut *locks).await.unwrap();
        db.seed(&store, &ctx, &f, "UPDATE app.feishu_reply_waiting SET next_at=0,created_at=CASE WHEN message_id='answer2' THEN 0 ELSE 1 END").await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        short_lock_wait(&mut tx).await;
        assert!(!tx.feishu_waiting(&vault).await.unwrap());
        tx.commit().await.unwrap();
        let left: Vec<String> =
            sqlx::query_scalar("SELECT message_id FROM app.feishu_reply_waiting")
                .fetch_all(&db.admin)
                .await
                .unwrap();
        assert_eq!(left, ["answer2"]);
        locks.rollback().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        sqlx::query("UPDATE app.feishu_reply_waiting SET next_at=0")
            .execute(tx.connection())
            .await
            .unwrap();
        assert!(!tx.feishu_waiting(&vault).await.unwrap());
        assert!(!tx.feishu_publish_batch(&vault).await.unwrap());
        tx.commit().await.unwrap();
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT count(*),(SELECT count(*) FROM app.feishu_reply_waiting)
             FROM app.feishu_delivery_parts WHERE source_key LIKE 'reply:%'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(counts, (14, 0));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn removed_app_cleans_ten_thousand_parts_by_index_and_resumes() {
    use super::super::apps::{REMOVE_PARTS, REMOVE_RECONCILIATIONS, REMOVE_WAITING, REMOVED_PARTS};
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid,1).0;
        let fence = ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.feishu_cleanup VALUES(app.current_wid(),'gone')").await;
        for start in (1..=10000).step_by(500) {
            db.seed(&store,&ctx,&fence,&format!(
                "INSERT INTO app.feishu_delivery_parts(wid,id,source_key,app_id,chat_id,conversation_id,content,part,uuid,created_at)
                   SELECT app.current_wid(),n::text,n::text,'gone','chat','conv','',0,n::text,0 FROM generate_series({start},{end}) n;
                 INSERT INTO app.feishu_reply_waiting(wid,message_id,waiting_for,created_at)
                   SELECT app.current_wid(),n::text,n::text,0 FROM generate_series({start},{end}) n;
                 INSERT INTO app.feishu_delivery_reconciliations(wid,id,part_id,action,actor,evidence,previous_uuid,recorded_at)
                   SELECT app.current_wid(),n::text,n::text,'skip','','','',0 FROM generate_series({start},{end}) n",
                end=start+499)).await;
        }
        db.seed(&store,&ctx,&fence,"INSERT INTO app.feishu_delivery_parts(wid,id,source_key,app_id,chat_id,conversation_id,content,part,uuid,created_at)
            VALUES(app.current_wid(),'keep','keep','live','chat','conv','',0,'keep',0);
            INSERT INTO app.feishu_reply_waiting(wid,message_id,waiting_for,created_at) VALUES(app.current_wid(),'keep','keep',0);
            INSERT INTO app.feishu_delivery_reconciliations(wid,id,part_id,action,actor,evidence,previous_uuid,recorded_at)
            VALUES(app.current_wid(),'keep','keep','skip','','','',0)").await;
        for table in ["feishu_delivery_parts","feishu_reply_waiting","feishu_delivery_reconciliations"] {
            sqlx::query(&format!("ANALYZE app.{table}")).execute(&db.admin).await.unwrap();
        }
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let ids=(1..=64).map(|id|id.to_string()).collect::<Vec<_>>();
        for sql in [REMOVED_PARTS, REMOVE_WAITING, REMOVE_RECONCILIATIONS, REMOVE_PARTS] {
            let statement=format!("EXPLAIN (FORMAT JSON) {sql}");
            let query=sqlx::query_scalar::<_,Value>(&statement).bind(db.wid);
            let query=match sql {
                REMOVED_PARTS=>query.bind("gone"),
                REMOVE_PARTS=>query.bind(&ids).bind("gone"),
                _=>query.bind(&ids),
            };
            let plan=query.fetch_one(tx.connection()).await.unwrap().to_string();
            assert!(!plan.contains("Seq Scan") && plan.contains("Index"),"{plan}");
        }
        assert!(tx.feishu_maintenance().await.unwrap());
        // Interrupted before commit. The first 64 are still present.
        drop(tx);
        let counts=||sqlx::query_as::<_,(i64,i64,i64)>("SELECT (SELECT count(*) FROM app.feishu_delivery_parts),
            (SELECT count(*) FROM app.feishu_reply_waiting),(SELECT count(*) FROM app.feishu_delivery_reconciliations)").fetch_one(&db.admin);
        assert_eq!(counts().await.unwrap(),(10001,10001,10001));
        let mut slowest=std::time::Duration::ZERO;
        for pass in 1..=157 {
            let start=std::time::Instant::now();
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            assert!(tx.feishu_maintenance().await.unwrap());
            tx.commit().await.unwrap();
            slowest=slowest.max(start.elapsed());
            if matches!(pass,1|79|157) {
                let n=(10000i64-pass*64).max(0)+1;
                assert_eq!(counts().await.unwrap(),(n,n,n));
            }
        }
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        tx.feishu_maintenance().await.unwrap();
        tx.commit().await.unwrap();
        let app:String=sqlx::query_scalar("SELECT app_id FROM app.feishu_delivery_parts").fetch_one(&db.admin).await.unwrap();
        assert_eq!(app,"live");
        let left:i64=sqlx::query_scalar("SELECT count(*) FROM app.feishu_cleanup").fetch_one(&db.admin).await.unwrap();
        assert_eq!(left,0);
        eprintln!("D19 10000 parts, 157 batches, maximum {slowest:?}");
        assert!(slowest < std::time::Duration::from_secs(2));
    }).await;
}

#[tokio::test]
async fn retired_inbox_history_never_blocks_a_live_reply() {
    isolated(|db| async move {
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let f=ctx.claim(&store,&call()).await.unwrap();
        let vault=VaultKey::from_root(&[5;32],None).unwrap();
        db.seed(&store,&ctx,&f,SEED).await;
        db.seed(&store,&ctx,&f,BOT).await;
        db.seed(&store,&ctx,&f,"
            INSERT INTO app.bots(wid,id,owner_user_id,status)
                SELECT app.current_wid(),id,'fixture','active' FROM unnest(ARRAY['a-deleted','a-archived']) id;
            INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq)
                SELECT wid,id,'fixture',2 FROM app.bots;
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
                SELECT wid,'c-'||id,id,'fixture','open' FROM app.bots;
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
                SELECT wid,'t-'||id,id,'fixture','c-'||id,'succeeded',1,100,2 FROM app.bots;
            INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,task_id,created_at,state,conversation_id)
                VALUES(app.current_wid(),'a','c','in','p2p','alice','t-bot',1,'routed','c-bot');
            INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,content,source_key,task_id,created_ms)
                SELECT wid,'m-'||id,id,'fixture',1,'assistant','message','text','src-'||id,'t-'||id,1 FROM app.bots;
            UPDATE app.bots SET status=substring(id from 3) WHERE id LIKE 'a-%'").await;
        let mut lock=db.admin.begin().await.unwrap();
        sqlx::query("SELECT id FROM app.bots WHERE id='bot' FOR UPDATE").fetch_one(&mut *lock).await.unwrap();
        let mut tx=store.write(&ctx,&f).await.unwrap();
        short_lock_wait(&mut tx).await;
        assert!(!tx.feishu_publish_batch(&vault).await.unwrap());
        tx.commit().await.unwrap();
        lock.rollback().await.unwrap();
        for publish in [true,false] {
            let mut tx=store.write(&ctx,&f).await.unwrap();
            assert_eq!(tx.feishu_publish_batch(&vault).await.unwrap(),publish);
            tx.commit().await.unwrap();
        }
        let cursors:Vec<(String,i64)>=sqlx::query_as("SELECT bot_id,seq FROM app.feishu_reply_cursors").fetch_all(&db.admin).await.unwrap();
        assert_eq!(cursors,[("bot".into(),1)]);
        let replies:i64=sqlx::query_scalar("SELECT count(*) FROM app.feishu_delivery_parts WHERE source_key LIKE 'reply:%'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(replies,1);
    }).await;
}
