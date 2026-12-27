use super::*;

pub(super) const BOT: &str = "INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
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

#[tokio::test]
async fn erased_and_replaced_messages_are_never_published() {
    isolated(|db| async move {
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let f=ctx.claim(&store,&call()).await.unwrap();
        let vault=VaultKey::from_root(&[5;32],None).unwrap();
        db.seed(&store,&ctx,&f,SEED).await;
        db.seed(&store,&ctx,&f,BOT).await;
        // One task per message: erased text, replaced text, a forgotten task
        // whose text is not erased yet, and an ordinary reply. The first two
        // also wait for a retry, which reads the message again.
        db.seed(&store,&ctx,&f,"
            INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES(app.current_wid(),'bot','fixture',5);
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'c','bot','fixture','open');
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
                SELECT app.current_wid(),'t'||n,'bot','fixture','c','succeeded',1,100,2 FROM generate_series(1,4) n;
            INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,task_id,created_at,state,conversation_id)
                SELECT app.current_wid(),'a','c','in'||n,'p2p','alice','t'||n,1,'routed','c' FROM generate_series(1,4) n;
            INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,content,source_key,task_id,created_ms)
                SELECT app.current_wid(),'m'||n,'bot','fixture',n,'assistant','message',
                    (ARRAY['[已遗忘]','[已替换]','secret','text'])[n],'src'||n,'t'||n,1 FROM generate_series(1,4) n;
            INSERT INTO app.memory_forgotten_tasks(wid,task_id) VALUES(app.current_wid(),'t3');
            INSERT INTO app.feishu_reply_waiting(wid,message_id,created_at,reason,next_at)
                SELECT app.current_wid(),'m'||n,1,'error',0 FROM generate_series(1,2) n").await;
        let mut tx=store.write(&ctx,&f).await.unwrap();
        assert!(tx.feishu_publish_batch(&vault).await.unwrap());
        assert!(!tx.feishu_waiting(&vault).await.unwrap());
        tx.commit().await.unwrap();
        let replies:Vec<String>=sqlx::query_scalar("SELECT source_key FROM app.feishu_delivery_parts").fetch_all(&db.admin).await.unwrap();
        assert_eq!(replies,["reply:src4"]);
        let idle:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.feishu_reply_waiting)
            AND (SELECT seq=4 FROM app.feishu_reply_cursors)").fetch_one(&db.admin).await.unwrap();
        assert!(idle);
    }).await;
}

#[tokio::test]
async fn owner_state_and_retirement_remove_bindings_before_draining_history() {
    use core_domain::domains::bots::{Cleanup, CleanupOwner, Phase};
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,SEED).await;
        db.seed(&store,&ctx,&fence,BOT).await;
        db.seed(&store,&ctx,&fence,"
            INSERT INTO app.personal_connectors(wid,id,name,url,transport,enabled,version,created_at)
                VALUES(app.current_wid(),'connector','test','','http',1,7,1),(app.current_wid(),'shared','test','','http',1,7,1);
            UPDATE app.personal_connectors SET kind='feishu';
            UPDATE app.bots SET name='Local Bot';
            INSERT INTO app.feishu_reply_cursors VALUES(app.current_wid(),'bot',9);
            INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,created_at,state,payload)
              VALUES(app.current_wid(),'a','c','parked','p2p','alice',1,'parked','{}');
            INSERT INTO app.feishu_shared_apps(wid,connector_id,app_id,brand,bot_id,created_at)
                VALUES(app.current_wid(),'shared','shared-app','feishu','bot',2);
            INSERT INTO app.feishu_group_settings(wid,app_id,chat_id,in_group,updated_at)
                VALUES(app.current_wid(),'a','first',1,1),(app.current_wid(),'a','second',0,1),(app.current_wid(),'shared-app','history',1,1);
            UPDATE app.personal_feishu_apps SET connection='connected',profile_status='sending',
                bot_name='Remote Bot',error='sensitive provider message',app_secret='sensitive key',
                user_token='sensitive token',user_scopes_json='[\"docs\"]',user_token_expires_at=123,refresh_state='sending'").await;
        let cipher=WorkspaceCipher::from_root(&[5;32],None).unwrap();
        let state=store.read(&ctx).await.unwrap().feishu_state(&cipher).await.unwrap();
        assert_eq!(state["apps"],json!([{"id":"connector","appId":"a","brand":"feishu","status":"connected",
            "error":"飞书连接失败，请稍后重试","ownerBound":true,"botId":"bot","botName":"Local Bot","enabled":true,
            "version":7,"name":"Remote Bot","avatarUrl":null,"profileStatus":"sending","groupCount":1,
            "userAuthorized":true,"userScopes":["docs"],"userExpiresAt":123}]));
        assert!(!state.to_string().contains("sensitive"));
        db.seed(&store,&ctx,&fence,"UPDATE app.bots SET status='archived'").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert_eq!(store.read(&ctx).await.unwrap().feishu_state(&cipher).await.unwrap()["apps"][0]["status"],"idle");
        assert!(tx.feishu_private_ids().await.unwrap().is_empty());
        assert!(tx.feishu_next_group_refresh().await.unwrap().is_none());
        tx.feishu_maintenance().await.unwrap();
        tx.commit().await.unwrap();
        let parked:String=sqlx::query_scalar("SELECT state FROM app.personal_feishu_messages").fetch_one(&db.admin).await.unwrap();
        assert_eq!(parked,"parked");
        let statuses:(String,String)=sqlx::query_as("SELECT profile_status,refresh_state FROM app.personal_feishu_apps").fetch_one(&db.admin).await.unwrap();
        assert_eq!(statuses,("sending".into(),"sending".into()));
        db.seed(&store,&ctx,&fence,"UPDATE app.bots SET status='active';UPDATE app.personal_feishu_apps SET profile_status='pending';UPDATE app.bots SET status='deleted'").await;
        assert_eq!(store.read(&ctx).await.unwrap().feishu_state(&cipher).await.unwrap()["apps"],json!([]));
        let (owner,cleaner)=FeishuCleanup::registration();
        assert_eq!(owner,CleanupOwner::D19);
        for _ in 0..2{
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            assert!(tx.feishu_claim_profile().await.unwrap().is_none());
            assert!(cleaner.clean(&mut tx,Cleanup{bot:"bot",operation:"retire",phase:Phase::Finish,cursor:""}).await.unwrap().next.is_none());
            assert!(cleaner.verify(&mut tx,"retire","bot").await.unwrap());
            tx.commit().await.unwrap();
        }
        let apps:Vec<String>=sqlx::query_scalar("SELECT app_id FROM app.feishu_cleanup ORDER BY app_id").fetch_all(&db.admin).await.unwrap();
        assert_eq!(apps,["a","shared-app"]);
        let connectors:i64=sqlx::query_scalar("SELECT count(*) FROM app.personal_connectors WHERE kind='feishu'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(connectors,0);
        for _ in 0..10{
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            let more=tx.feishu_maintenance().await.unwrap();
            tx.commit().await.unwrap();
            if !more{break;}
        }
        let remaining:i64=sqlx::query_scalar("SELECT (SELECT count(*) FROM app.feishu_group_settings)+(SELECT count(*) FROM app.feishu_cleanup)+(SELECT count(*) FROM app.feishu_destinations)").fetch_one(&db.admin).await.unwrap();
        assert_eq!(remaining,0);
    }).await;
}

#[tokio::test]
async fn only_definitive_refusals_switch_cards_and_stickers_once() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,SEED).await;
        db.seed(&store,&ctx,&fence,"
            INSERT INTO app.feishu_stickers(wid,id,name,content_hash,created_at,updated_at)
                VALUES(app.current_wid(),'image','one','d1',1,1),(app.current_wid(),'local','two','d2',1,1);
            INSERT INTO app.feishu_sticker_keys(wid,sticker_id,app_id,sticker_file_key,image_key,updated_at)
                VALUES(app.current_wid(),'image','a','k1','i1',1),(app.current_wid(),'local','a','k2',NULL,1);
            INSERT INTO app.feishu_images VALUES(app.current_wid(),'local',decode('00','hex'))").await;
        for (i,(kind,key,code,expected)) in [
            ("interactive","","api:230011","interactive"),("sticker","k1","api:230001","image"),
            ("sticker","k2","api:230001","upload_image"),("interactive","","api:230000",""),
            ("sticker","missing","api:230001",""),("sticker","k1","before_send",""),
            ("interactive","","unknown",""),("sticker","k1","unknown","")].into_iter().enumerate(){
            let source=format!("reply:case-{i}");
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            assert!(tx.enqueue_feishu(&Intent{source:&source,target:(kind=="interactive").then_some("card"),
                msg_type:kind,content:json!({"file_key":key}).to_string(),..reply(0)}).await.unwrap());
            let a=tx.claim_feishu_part().await.unwrap().unwrap();
            tx.commit().await.unwrap();
            let outcome=Outcome{state:if code=="unknown"{"unknown"}else{"failed"}.into(),message_id:None,
                evidence:Some(if code=="unknown"{"api:230011"}else{code}.into())};
            for _ in 0..2{
                store.register_result(&ctx,&fence,&SendResult{attempt:&a,outcome:&outcome}).await.unwrap();
            }
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            let next=tx.claim_feishu_part().await.unwrap();
            if expected.is_empty(){
                assert!(next.is_none(),"case {i}");
                let part=tx.feishu_part(&a.part.id).await.unwrap();
                assert_eq!(part.state,outcome.state);
                continue;
            }
            let next=next.unwrap();
            assert_eq!(next.part.operation,"send");
            assert_eq!(next.part.msg_type,expected);
            assert_eq!(next.part.id,a.part.id);
            assert_ne!(request(&next.part).source_key,request(&a.part).source_key);
            assert_ne!(request(&next.part).uuid,request(&a.part).uuid);
            let last=if expected=="upload_image"{
                let mut next=next;
                let expected_id=next.part.uuid.clone();
                let replacement=Uuid::new_v4().to_string();
                sqlx::query("UPDATE app.feishu_delivery_parts SET uuid=$1 WHERE id=$2").bind(&replacement).bind(&next.part.id).execute(tx.connection()).await.unwrap();
                next.part.uuid=replacement;
                tx.settle_feishu(&next,&Outcome{state:"sent".into(),message_id:Some("uploaded".into()),evidence:None}).await.unwrap();
                let img=tx.claim_feishu_part().await.unwrap().unwrap();
                assert_eq!(img.part.msg_type,"image");
                assert_eq!(img.part.uuid,expected_id);
                assert_ne!(request(&img.part).uuid,request(&next.part).uuid);
                assert_ne!(request(&img.part).uuid,request(&a.part).uuid);
                img
            }else{next};
            tx.settle_feishu(&last,&outcome).await.unwrap();
            assert!(tx.claim_feishu_part().await.unwrap().is_none());
            tx.commit().await.unwrap();
        }
    }).await;
}
