#![cfg(feature = "test-support")]
use core_domain::CoreError;
use core_store::{
    ReadTx, Store, WriteTx,
    events::*,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};
use sqlx::Executor;
use uuid::Uuid;

const HEAD: &str =
    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())";
#[tokio::test]
async fn rls_and_pool_cleanup() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.single_store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, HEAD).await;
        let other: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .expect("second workspace");
        let foreign = workspace(other, 1).0;
        let other_fence = foreign
            .claim(&db.other, &call())
            .await
            .expect("second lease");
        db.seed(&db.other, &foreign, &other_fence, HEAD).await;
        db.seed(
            &db.other,
            &foreign,
            &other_fence,
            "INSERT INTO app.users VALUES(app.current_wid(),'other','active')",
        )
        .await;
        assert!(matches!(
            store.read(&foreign).await,
            Err(CoreError::Forbidden)
        ));
        assert!(matches!(
            store.write(&ctx, &other_fence).await,
            Err(CoreError::Forbidden)
        ));
        let mut forged = db.runtime.begin().await.expect("connection");
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(ctx.wid().to_string())
            .execute(&mut *forged)
            .await
            .expect("own wid");
        assert!(
            forged
                .execute("INSERT INTO app.users VALUES(app.current_wid(),'test','active')")
                .await
                .is_err()
        );
        forged.rollback().await.expect("guarded");
        let mut cross = db.runtime.begin().await.expect("scoped");
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(ctx.wid().to_string())
            .execute(&mut *cross)
            .await
            .expect("own wid");
        sqlx::query("SELECT control.bind_writer($1,1,$2,1)")
            .bind(db.cut)
            .bind(fence.owner_boot())
            .execute(&mut *cross)
            .await
            .expect("fenced");
        let fk = cross
            .execute("INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'id','personal','other','active')")
            .await
            .expect_err("foreign user");
        assert_eq!(
            fk.as_database_error().and_then(|e| e.code()).as_deref(),
            Some("23503")
        );
        cross
            .rollback()
            .await
            .expect("no cross-workspace reference");
        let pid: i32 = sqlx::query_scalar("select pg_backend_pid()")
            .fetch_one(&db.single)
            .await
            .expect("pid");
        drop(store.read(&ctx).await.expect("cancel read"));
        drop(store.write(&ctx, &fence).await.expect("cancel write"));
        store
            .write(&ctx, &fence)
            .await
            .expect("write")
            .commit()
            .await
            .expect("commit");
        let mut tx = db.single.begin().await.expect("connection");
        let reuse: i32 = sqlx::query_scalar("select pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .expect("pid");
        assert_eq!(reuse, pid);
        let empty: bool = sqlx::query_scalar(
            "SELECT app.current_wid() IS NULL AND NOT EXISTS (SELECT FROM app.sync_head)
            AND NOT EXISTS(SELECT FROM unnest(ARRAY['app.cut_id','app.cut_epoch','app.boot','app.epoch']) k WHERE nullif(current_setting(k,true),'') IS NOT NULL)
            AND NOT EXISTS(SELECT FROM pg_settings WHERE name IN ('lock_timeout','statement_timeout','transaction_timeout','idle_in_transaction_session_timeout') AND setting<>reset_val)",
        )
        .fetch_one(&mut *tx)
        .await
        .expect("no context");
        assert!(empty);
        let limited:bool=sqlx::query_scalar("SELECT NOT has_table_privilege('app.sync_head','TRUNCATE')
            AND NOT has_schema_privilege('app','CREATE') AND NOT has_database_privilege(current_database(),'TEMP')")
            .fetch_one(&mut *tx).await.expect("limited privileges");
        assert!(limited);
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(other.to_string())
            .execute(&mut *tx)
            .await
            .expect("override");
        let visible:bool=sqlx::query_scalar("SELECT control.allowed(app.current_wid(),ARRAY['runtime']) OR EXISTS(SELECT FROM app.sync_head)")
            .fetch_one(&mut *tx).await.expect("pinned");
        assert!(!visible);
        assert!(
            tx.execute("INSERT INTO app.users VALUES(app.current_wid(),'forged','active')")
                .await
                .is_err()
        );
        assert!(db.runtime.execute("TRUNCATE app.sync_head").await.is_err());
        assert!(
            db.runtime
                .execute("CREATE TABLE app.forbidden(id int)")
                .await
                .is_err()
        );
        assert!(
            db.runtime
                .execute("SELECT * FROM control.principal")
                .await
                .is_err()
        );
    }
    isolated(scenario).await;
}

const DATA:&str="
INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','local-owner','active');
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'c','b','local-owner','open');
INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
VALUES(app.current_wid(),'t','b','local-owner','c','queued',1,100);
INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'b','local-owner');
INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,content,created_ms,source_key)
VALUES(app.current_wid(),'m','b','local-owner',1,'user','message','',1,'key');";

#[tokio::test]
async fn input_replay_and_crash_recovery() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, HEAD).await;
        db.seed(&store, &ctx, &f, DATA).await;
        let key = InputKey {
            scope: InputScope::Bot("b".into()),
            client_id: "x".into(),
        };
        let hash = RequestHash::of(b"fixture");
        let receipt = InputReceipt {
            task_id: None,
            conversation_id: "c".into(),
            message_id: Some("m".into()),
        };
        let mut tx = store.write(&ctx, &f).await.expect("write");
        assert!(matches!(
            tx.reserve_input(key.clone(), hash).await,
            Ok(ReceiptState::Reserved)
        ));
        tx.complete_input(&key, receipt.clone())
            .await
            .expect("topic without task");
        let conversation = InputKey {
            scope: InputScope::Conversation("c".into()),
            client_id: "x".into(),
        };
        tx.reserve_input(conversation.clone(), hash)
            .await
            .expect("distinct scope");
        tx.complete_input(
            &conversation,
            InputReceipt {
                task_id: Some("t".into()),
                conversation_id: "c".into(),
                message_id: None,
            },
        )
        .await
        .expect("conversation");
        assert_eq!(tx.accept_delivery("hook", "id", hash, "a").await, Ok(None));
        let effect = Effect {
            wid: db.wid,
            key: EffectKey::new("post", "id", "b", 0).expect("key"),
            kind: "post".into(),
            payload_ref: "ref".into(),
            due_ms: 1,
        };
        tx.enqueue(effect.clone()).await.expect("intent");
        tx.commit().await.expect("lost ack");
        let mut tx = store.write(&ctx, &f).await.expect("retry");
        assert!(
            tx.reserve_input(key.clone(), hash).await.expect("replay")
                == ReceiptState::Replay(receipt)
        );
        assert_eq!(
            tx.accept_delivery("hook", "id", hash, "b").await,
            Ok(Some("a".into()))
        );
        assert!(matches!(
            tx.reserve_input(key, RequestHash::of(b"other")).await,
            Err(CoreError::InputMismatch)
        ));
        assert!(matches!(
            tx.accept_delivery("hook", "id", RequestHash::of(b"other"), "b")
                .await,
            Err(CoreError::InputMismatch)
        ));
        let attempt = tx
            .claim_due("post", 1)
            .await
            .expect("claim")
            .pop()
            .expect("due");
        tx.commit().await.expect("claim");
        let mut tx = store.write(&ctx, &f).await.expect("begin");
        tx.sending(&attempt).await.expect("sending");
        tx.commit().await.expect("crash");
        db.admin.execute("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE boot IS NOT NULL").await.expect("expire");
        assert!(matches!(
            store.renew(&ctx, &f).await,
            Err(CoreError::StaleFence)
        ));
        assert!(db.permit.revoked.is_cancelled());
        let next = db.fresh_store().await;
        let new = ctx.claim(&next, &call()).await.expect("takeover");
        assert!(new.epoch() > f.epoch());
        assert!(matches!(
            store.write(&ctx, &f).await,
            Err(CoreError::StaleFence)
        ));
        let mut tx = next.write(&ctx, &new).await.expect("recovery");
        assert_eq!(tx.recover_effects().await, Ok(0));
        assert_eq!(
            tx.effect_state(&effect.key).await,
            Ok(Some(EffectState::Unknown))
        );
        assert!(matches!(
            tx.enqueue(effect).await,
            Err(CoreError::UnknownEffect)
        ));
        assert!(tx.claim_due("post", 1).await.expect("no retry").is_empty());
        let mut fill = bound(&db.runtime, &new).await;
        fill.execute("UPDATE app.input_receipt SET task_id='t' WHERE task_id IS NULL")
            .await
            .expect("topic filled");
        fill.commit().await.expect("commit");
        let mut refill = bound(&db.runtime, &new).await;
        assert!(
            refill
                .execute("UPDATE app.input_receipt SET task_id='t' WHERE scope='bot'")
                .await
                .is_err()
        );
        refill.rollback().await.expect("denied");
        assert!(
            tx.finish(&attempt, core_store::postgres::Outcome::Sent("ack"))
                .await
                .is_err()
        );
        tx.commit().await.expect("commit");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn ordered_events_notify_only_after_commit() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, HEAD).await;
        let mut notices = store.subscribe();
        let mut cancelled = store.write(&ctx, &f).await.expect("cancel");
        cancelled
            .append_event(Change {
                kind: "lost".into(),
                created_ms: 1,
            })
            .await
            .expect("append");
        cancelled.notify_on_commit("rolled_back");
        drop(cancelled);
        let mut a = store.write(&ctx, &f).await.expect("a");
        let mut b = store.write(&ctx, &f).await.expect("b");
        a.notify_on_commit("todos");
        a.append_event(Change {
            kind: "a".into(),
            created_ms: 2,
        })
        .await
        .expect("stage");
        b.append_event(Change {
            kind: "b".into(),
            created_ms: 1,
        })
        .await
        .expect("stage");
        assert!(notices.try_recv().is_err());
        assert_eq!(
            store.read(&ctx).await.expect("read").cursor().await,
            Ok(Cursor(0))
        );
        assert_eq!(b.commit().await.expect("b").cursor, Some(Cursor(1)));
        assert_eq!(a.commit().await.expect("a").cursor, Some(Cursor(2)));
        assert!(
            (0..3)
                .map(|_| notices.try_recv().expect("notice"))
                .any(|n| n.topic == "todos" && n.cursor == Some(Cursor(2)))
        );
        let kinds: Vec<String> = sqlx::query_scalar("SELECT kind FROM app.sync_event ORDER BY seq")
            .fetch_all(&db.admin)
            .await
            .expect("order");
        assert_eq!(kinds, ["b", "a"]);
        store.renew(&ctx, &f).await.expect("renew");
        let mut tx = store.write(&ctx, &f).await.expect("before revoke");
        tx.append_event(Change {
            kind: "stale".into(),
            created_ms: 2,
        })
        .await
        .expect("local event");
        db.permit.revoked.cancel();
        assert!(matches!(tx.commit().await, Err(CoreError::StaleFence)));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn edge_notices_use_topics_without_a_workspace_cursor() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.expect("claim edge");
        assert!(db.edge.execute("SELECT * FROM app.users").await.is_err());
        assert!(
            db.runtime
                .execute("SELECT * FROM control.identity")
                .await
                .is_err()
        );
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO control.identity(wid,issuer,subject,target_wid,verified_at,version)
            VALUES(app.current_wid(),'id','user',app.current_wid(),clock_timestamp(),1)",
        )
        .await;
        let mut notices = store.subscribe();
        let published = store.watch_sync();
        let mut tx = store.write(&ctx, &f).await.expect("write");
        assert_eq!(tx.cursor().await, Err(CoreError::Forbidden));
        tx.notify_on_commit("feishu.card");
        assert_eq!(tx.commit().await.expect("commit").cursor, None);
        let notice = notices.try_recv().expect("card wake");
        assert_eq!(
            (notice.wid, notice.topic, notice.cursor),
            (db.wid, "feishu.card", None)
        );
        assert!(notices.try_recv().is_err());
        assert!(!published.has_changed().unwrap());
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn common_triggers_rollback_and_record_only_ids() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, HEAD).await;
        db.seed(&store, &ctx, &f, DATA).await;
        db.admin
            .execute(
                "CREATE TRIGGER message_removed AFTER UPDATE OF deleted_ms ON app.message
           FOR EACH ROW WHEN (OLD.deleted_ms IS NULL AND NEW.deleted_ms IS NOT NULL)
           EXECUTE FUNCTION app.removed_event('agent');
           CREATE TRIGGER privacy AFTER UPDATE OF content ON app.message FOR EACH ROW
           WHEN (OLD.content IS DISTINCT FROM NEW.content) EXECUTE FUNCTION app.privacy_event();",
            )
            .await
            .expect("install domain triggers");
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.message SET deleted_ms=1,content='[已遗忘]' WHERE wid=app.current_wid();
          INSERT INTO app.user_preferences VALUES(app.current_wid(),'k','{}',1,1)",
        )
        .await;
        let data:(i64,i64,String)=sqlx::query_as("SELECT h.cursor_value,r.privacy_epoch,r.removed_id FROM app.sync_head h JOIN app.removal r USING(wid)")
            .fetch_one(&db.admin).await.expect("event data");
        // DATA also creates a visible personal Bot, advancing the first cursor.
        assert_eq!(data, (2, 1, "m".to_owned()));
        db.admin
            .execute("ALTER TRIGGER privacy ON app.message RENAME TO a_privacy")
            .await
            .expect("reverse order");
        db.seed(&store,&ctx,&f,"UPDATE app.message SET deleted_ms=NULL; UPDATE app.message SET deleted_ms=2,content='again'").await;
        let epochs: Vec<i64> =
            sqlx::query_scalar("SELECT privacy_epoch FROM app.removal ORDER BY seq")
                .fetch_all(&db.admin)
                .await
                .expect("epochs");
        assert_eq!(epochs, [1, 2]);
        let mut tx = db.runtime.begin().await.expect("fixture");
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(db.wid.to_string())
            .execute(&mut *tx)
            .await
            .expect("wid");
        sqlx::query("SELECT control.bind_writer($1,1,$2,1)")
            .bind(db.cut)
            .bind(f.owner_boot())
            .execute(&mut *tx)
            .await
            .expect("writer");
        tx.execute("DELETE FROM app.message WHERE wid=app.current_wid(); UPDATE app.user_preferences SET version=version+1 WHERE wid=app.current_wid()").await.expect("rollback");
        tx.rollback().await.expect("undo");
        assert_eq!(
            store.read(&ctx).await.expect("snapshot").cursor().await,
            Ok(Cursor(3))
        );
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn sqlx_binds_and_decodes_timestamptz_and_jsonb() {
    use sqlx::types::{Json, time::OffsetDateTime};
    isolated(|db| async move {
        let expected = (OffsetDateTime::UNIX_EPOCH, Json(serde_json::json!({"v":1})));
        let actual: (OffsetDateTime, Json<serde_json::Value>) =
            sqlx::query_as("SELECT $1::timestamptz, $2::jsonb")
                .bind(expected.0)
                .bind(&expected.1)
                .fetch_one(&db.runtime)
                .await
                .expect("typed round trip");
        assert_eq!(actual, expected);
    })
    .await;
}

#[tokio::test]
async fn import_guard_5000_rows() {
    isolated(|db| async move {
        db.phase("IMPORTING").await;
        let mut samples = Vec::new();
        for _ in 0..5 {
            let mut tx = db.import.begin().await.expect("import");
            sqlx::query("SELECT set_config('app.wid',$1,true)").bind(db.wid.to_string()).execute(&mut *tx).await.expect("scope");
            tx.execute("SELECT control.bind_batch(control.start_batch(decode(repeat('00',32),'hex'),'timing'))").await.expect("batch");
            let start = std::time::Instant::now();
            let rows = tx.execute("INSERT INTO app.user_preferences(wid,key,value_json,updated_at) SELECT app.current_wid(),n::text,'{}',0 FROM generate_series(1,5000) n").await.expect("insert");
            samples.push(start.elapsed().as_micros());
            assert_eq!(rows.rows_affected(),5000);
            tx.rollback().await.expect("rollback");
        }
        samples.sort();
        eprintln!("5000 preferences, microseconds {samples:?}, median {}",samples[2]);
    }).await;
}

use core_domain::access::WriteFence;
use core_store::postgres::{Decision, Outcome, fixture::Database};
use std::time::Duration;

async fn bound(pool: &sqlx::PgPool, f: &WriteFence) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('app.wid',$1,true),set_config('lock_timeout','2s',true)")
        .bind(f.wid().to_string())
        .execute(&mut *tx)
        .await
        .expect("scope");
    sqlx::query("SELECT control.bind_writer($1,$2,$3,$4)")
        .bind(f.cut_id())
        .bind(f.cut_epoch() as i64)
        .bind(f.owner_boot())
        .bind(f.epoch() as i64)
        .execute(&mut *tx)
        .await
        .expect("bind");
    tx
}

async fn expire(db: &Database) {
    db.admin
        .execute("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second'")
        .await
        .expect("expire");
}

#[tokio::test]
async fn first_write_renewal_duplicate_boot_and_freeze_serialize_correctly() {
    isolated(|db|async move{
        let ctx=workspace(db.wid,1).0;
        let store=db.store().await;
        let f=ctx.claim(&store,&call()).await.expect("first boot");
        assert!(matches!(ctx.claim(&db.fresh_store().await,&call()).await,Err(CoreError::StaleFence)));
        let mut first=bound(&db.runtime,&f).await;
        assert!(sqlx::query_scalar::<_,bool>("SELECT first_write_at IS NULL FROM control.authority WHERE owner_boot IS NOT NULL").fetch_one(&db.admin).await.expect("not marked"));
        let pid:i32=sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *first).await.expect("pid");
        store.validate(&ctx,&f).await.expect("nonlocking validate");
        store.renew(&ctx,&f).await.expect("renew despite first write");
        // Observe a real second bind waiting on the first. Do not spend a
        // production request's 200 ms lock budget on test orchestration.
        let second=bound(&db.runtime,&f);
        tokio::pin!(second);
        let blocked=async {
            loop {
                let waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM pg_stat_activity
                    WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid)))")
                    .bind(pid).fetch_one(&db.admin).await.expect("wait graph");
                if waiting {break;}
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            _=&mut second=>panic!("second bind acquired unmarked authority"),
            result=tokio::time::timeout(Duration::from_secs(1),blocked)=>result.expect("second blocked on authority"),
        }
        first.execute(HEAD).await.expect("seed");
        store.renew(&ctx,&f).await.expect("renew after first write");
        first.commit().await.expect("first");
        let mut next=second.await;
        next.execute("INSERT INTO app.users VALUES(app.current_wid(),'second','active')").await.expect("second write");
        next.commit().await.expect("second commit");
        let writer=store.write(&ctx,&f).await.expect("steady writer");
        let mark:i64=sqlx::query_scalar("SELECT (extract(epoch from first_write_at)*1000000)::bigint FROM control.authority WHERE owner_boot IS NOT NULL").fetch_one(&db.admin).await.expect("first timestamp");
        store.renew(&ctx,&f).await.expect("renew while writing");
        let freeze=sqlx::query("SELECT control.freeze($1,$2,1)").bind(db.wid).bind(db.cut).execute(&db.admin);
        tokio::pin!(freeze);
        assert!(tokio::time::timeout(Duration::from_millis(50),&mut freeze).await.is_err());
        writer.commit().await.expect("ordered before freeze");
        freeze.await.expect("frozen");
        assert!(matches!(store.write(&ctx,&f).await,Err(CoreError::StaleFence)));
        assert_eq!(mark,sqlx::query_scalar::<_,i64>("SELECT (extract(epoch from first_write_at)*1000000)::bigint FROM control.authority WHERE phase='FROZEN'").fetch_one(&db.admin).await.expect("unchanged"));
    }).await;
}

#[tokio::test]
async fn expired_long_writer_rolls_back_before_takeover_and_shadow_cannot_claim() {
    isolated(|db| async move {
        let ctx = workspace(db.wid, 1).0;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, HEAD).await;
        let shadow = db.shadow_store().await;
        assert_eq!(
            shadow.read(&ctx).await.expect("read-only").cursor().await,
            Ok(Cursor(0))
        );
        assert!(matches!(
            ctx.claim(&shadow, &call()).await,
            Err(CoreError::Forbidden)
        ));
        assert!(
            db.shadow
                .execute("INSERT INTO app.users VALUES(gen_random_uuid(),'bad','active')")
                .await
                .is_err()
        );
        let mut writer = store.write(&ctx, &f).await.expect("long");
        writer
            .append_event(Change {
                kind: "stale".into(),
                created_ms: 1,
            })
            .await
            .expect("stage");
        expire(&db).await;
        let next = db.fresh_store().await;
        let takeover = next.activate();
        tokio::pin!(takeover);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut takeover)
                .await
                .is_err()
        );
        assert!(matches!(writer.commit().await, Err(CoreError::StaleFence)));
        takeover.await.expect("takeover");
        assert_eq!(
            next.read(&ctx).await.expect("new").cursor().await,
            Ok(Cursor(0))
        );
        assert!(matches!(
            store.write(&ctx, &f).await,
            Err(CoreError::StaleFence)
        ));
    })
    .await;
}

#[tokio::test]
async fn direct_dml_defers_state_until_after_last_business_lock() {
    isolated(|db|async move{
        let ctx=workspace(db.wid,1).0;
        let store=db.store().await;
        let f=ctx.claim(&store,&call()).await.expect("claim");
        db.seed(&store,&ctx,&f,HEAD).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.user_preferences VALUES(app.current_wid(),'a','{}',1,0),(app.current_wid(),'b','{}',1,0)").await;
        let mut a=bound(&db.runtime,&f).await;
        let mut b=bound(&db.runtime,&f).await;
        let update="UPDATE app.user_preferences SET version=version+1 WHERE key='b'";
        a.execute("UPDATE app.user_preferences SET version=version+1 WHERE key='a';SELECT app.emit(app.current_wid(),'explicit',1)").await.expect("a");
        b.execute(update).await.expect("b takes b, no cursor lock");
        let mut waiting=a.execute(update);
        assert!(tokio::time::timeout(Duration::from_millis(30),&mut waiting).await.is_err());
        b.commit().await.expect("b commit");
        waiting.await.expect("a takes b");
        a.commit().await.expect("a commit");
        let events:Vec<String>=sqlx::query_scalar("SELECT kind FROM app.sync_event ORDER BY seq").fetch_all(&db.admin).await.expect("events");
        assert_eq!(events,["state","state","explicit","state"]);
    }).await;
}

#[tokio::test]
async fn outbox_reclaim_late_receipt_retry_and_audited_decision() {
    isolated(|db|async move{
        let ctx=workspace(db.wid,1).0;
        let store=db.store().await;
        let f=ctx.claim(&store,&call()).await.expect("claim");
        db.seed(&store,&ctx,&f,HEAD).await;
        let mut tx=store.write(&ctx,&f).await.expect("write");
        let key=EffectKey::new("post","x","y",1).expect("key");
        tx.enqueue(Effect{wid:db.wid,key:key.clone(),kind:"post".into(),payload_ref:"ref".into(),due_ms:0}).await.expect("enqueue");
        tx.claim_due("post",1).await.expect("claim");
        tx.commit().await.expect("commit");
        let mut raw=bound(&db.runtime,&f).await;
        assert!(raw.execute("UPDATE app.outbox SET state='unknown',claim_until=NULL").await.is_err());
        raw.rollback().await.expect("rollback");
        let mut raw=bound(&db.runtime,&f).await;
        // Set a short claim deadline using a new, valid claim below.
        raw.execute("UPDATE app.outbox SET state='ready',claim_epoch=NULL,attempt_id=NULL,claim_until=NULL;
        UPDATE app.outbox SET state='claimed',claim_epoch=1,attempt_id=gen_random_uuid(),claim_until=clock_timestamp()-interval '1 second'").await.expect("expired claim");
        raw.commit().await.expect("commit");
        let mut tx=store.write(&ctx,&f).await.expect("write");
        assert_eq!(tx.recover_effects().await,Ok(1));
        let attempt=tx.claim_due("post",1).await.expect("claim").pop().expect("due");
        tx.sending_for(&attempt,Duration::from_millis(1)).await.expect("sending");
        tx.commit().await.expect("commit");
        tokio::time::sleep(Duration::from_millis(5)).await;
        let mut tx=store.write(&ctx,&f).await.expect("write");
        tx.finish(&attempt,Outcome::RetryNotExecuted).await.expect("confirmed not executed");
        assert!(tx.claim_due("post",1).await.expect("backoff").is_empty());
        tx.commit().await.expect("commit");
        tokio::time::sleep(Duration::from_millis(1050)).await;
        let mut tx=store.write(&ctx,&f).await.expect("retry");
        let retry=tx.claim_due("post",1).await.expect("claim").pop().expect("due");
        assert!(retry.key==key && retry.attempt_id!=attempt.attempt_id);
        tx.sending(&retry).await.expect("send");
        tx.finish(&retry,Outcome::Unknown).await.expect("unknown");
        tx.commit().await.expect("commit");
        let mut raw=bound(&db.runtime,&f).await;
        assert!(raw.execute("UPDATE app.outbox SET state='sent',receipt_ref='unverified'").await.is_err());
        raw.rollback().await.expect("rollback");
        let mut tx=store.write(&ctx,&f).await.expect("write");
        let a=tx.unknown_attempt(&key).await.expect("lookup").expect("unknown");
        assert_eq!(tx.recover_effects().await,Ok(0));
        assert_eq!(tx.reconcile(&key,a,"","proof",Decision::ConfirmedSent("ack")).await,Err(CoreError::Invalid));
        tx.reconcile(&key,a,"operator","proof",Decision::ConfirmedSent("ack")).await.expect("verified");
        tx.commit().await.expect("commit");
        let audit:(i32,String,String,String)=sqlx::query_as("SELECT attempts,state,actor,evidence FROM app.outbox JOIN control.effect_decision USING(wid,effect_key,attempt_id)").fetch_one(&db.admin).await.expect("audit");
        assert_eq!(audit,(2,"sent".into(),"operator".into(),"proof".into()));
    }).await;
}

#[tokio::test]
async fn edge_guards_and_role_preflight() {
    isolated(|db|async move{
        let store=db.edge_store().await;
        let ctx=workspace(db.wid,1).0;
        let f=ctx.claim(&store,&call()).await.expect("claim");
        db.seed(&store,&ctx,&f,"INSERT INTO control.revocation VALUES(app.current_wid(),'session',decode(repeat('00',32),'hex'),1,now());
        INSERT INTO control.shared_receipt VALUES(app.current_wid(),'channel','event',app.current_wid(),decode(repeat('00',32),'hex'),'receipt','accepted');
        UPDATE control.shared_receipt SET state='unknown'").await;
        for sql in ["DELETE FROM control.revocation","UPDATE control.revocation SET version=2","DELETE FROM control.shared_receipt","UPDATE control.shared_receipt SET state='accepted'","UPDATE control.shared_receipt SET receipt_id='other'"] {
            let mut tx=bound(&db.edge,&f).await;
            assert!(tx.execute(sql).await.is_err());
        }
        let role:String=sqlx::query_scalar("select session_user::text").fetch_one(&db.shadow).await.expect("role");
        let mut tx=db.admin.begin().await.expect("preflight");
        tx.execute(format!("ALTER ROLE {role} SET search_path=app").as_str()).await.expect("preset");
        assert!(sqlx::query("SELECT control.provision($1,$2::text::name,'shadow')").bind(db.wid).bind(&role).execute(&mut *tx).await.is_err());
        tx.rollback().await.expect("undo role setting");
        let mut tx=db.admin.begin().await.expect("preflight");
        tx.execute(format!("CREATE TABLE app.part(id integer) PARTITION BY HASH(id);GRANT TRUNCATE ON app.part TO {role}").as_str()).await.expect("grant");
        assert!(sqlx::query("SELECT control.provision($1,$2::text::name,'shadow')").bind(db.wid).bind(&role).execute(&mut *tx).await.is_err());
    }).await;
}

#[tokio::test]
async fn late_success_and_proven_non_delivery_decisions() {
    isolated(|db| async move {
        let ctx = workspace(db.wid, 1).0;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, HEAD).await;
        let mut tx = store.write(&ctx, &f).await.expect("write");
        for part in 0..3 {
            tx.enqueue(Effect {
                wid: db.wid,
                key: EffectKey::new("post", "id", "b", part).expect("key"),
                kind: "post".into(),
                payload_ref: "ref".into(),
                due_ms: 1,
            })
            .await
            .expect("enqueue");
        }
        let items = tx.claim_due("post", 3).await.expect("claim");
        for a in &items {
            tx.sending_for(a, Duration::from_millis(2))
                .await
                .expect("send");
        }
        tx.commit().await.expect("commit");
        tokio::time::sleep(Duration::from_millis(10)).await;
        let mut tx = store.write(&ctx, &f).await.expect("finish");
        tx.finish(&items[0], Outcome::Sent("late"))
            .await
            .expect("late success");
        assert_eq!(tx.recover_effects().await, Ok(2));
        for (a, retry) in [(&items[1], false), (&items[2], true)] {
            tx.reconcile(
                &a.key,
                a.attempt_id,
                "operator",
                "rejected",
                Decision::ConfirmedNotExecuted { retry },
            )
            .await
            .expect("evidence");
            assert_eq!(
                tx.effect_state(&a.key).await,
                Ok(Some(if retry {
                    EffectState::Ready
                } else {
                    EffectState::Failed
                }))
            );
        }
        tx.commit().await.expect("audit");
    })
    .await;
}

#[tokio::test]
async fn legacy_sequence_is_shared_and_cursor_writers_lock_before_allocating() {
    const INSERT: &str =
        "INSERT INTO app.legacy_feed(wid,id) VALUES(app.current_wid(),$1) RETURNING legacy_seq";
    const LOCK: &str =
        "SELECT id FROM app.users WHERE wid=app.current_wid() AND id='owner' FOR UPDATE";
    async fn scenario(db: Database) {
        db.admin.execute("CREATE TABLE app.legacy_feed(
                wid uuid,id text,legacy_seq bigint NOT NULL,PRIMARY KEY(wid,id),UNIQUE(wid,legacy_seq));
            SELECT control.protect('app.legacy_feed'),control.guard('app.legacy_feed');
            SELECT control.attach_legacy_seq('app.legacy_feed','legacy_seq');
            SELECT control.provision(wid,login,purpose) FROM control.principal WHERE purpose='runtime';")
            .await.expect("two fresh workspaces");
        let other: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .expect("second workspace");
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        let foreign = workspace(other, 1).0;
        let f2 = foreign
            .claim(&db.other, &call())
            .await
            .expect("other lease");
        let seed =
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users VALUES(app.current_wid(),'owner','active');
            INSERT INTO app.legacy_feed(wid,id) VALUES(app.current_wid(),'first')";
        db.seed(&store, &ctx, &f, seed).await;
        db.seed(&db.other, &foreign, &f2, seed).await;
        let starts: Vec<i64> =
            sqlx::query_scalar("SELECT legacy_seq FROM app.legacy_feed ORDER BY legacy_seq")
                .fetch_all(&db.admin)
                .await
                .expect("shared counter");
        assert_eq!(starts, [1, 2]);
        assert!(
            db.runtime
                .execute("SELECT * FROM control.legacy_binding")
                .await
                .is_err()
        );
        let mut forged = bound(&db.runtime, &f).await;
        assert!(
            forged
                .execute("INSERT INTO app.legacy_feed VALUES(app.current_wid(),'forged',42)")
                .await
                .is_err()
        );
        forged.rollback().await.expect("denied");

        // An ordinary sort key need not describe commit order. A consumer
        // advancing to 4 now would never see 3 on its next incremental page.
        let mut early = bound(&db.runtime, &f).await;
        let mut late = bound(&db.runtime, &f).await;
        let a: i64 = sqlx::query_scalar(INSERT)
            .bind("early")
            .fetch_one(&mut *early)
            .await
            .expect("early");
        let b: i64 = sqlx::query_scalar(INSERT)
            .bind("late")
            .fetch_one(&mut *late)
            .await
            .expect("late");
        assert_eq!((a, b), (3, 4));
        late.commit().await.expect("later allocation commits first");
        let visible: Vec<i64> = sqlx::query_scalar(
            "SELECT legacy_seq FROM app.legacy_feed WHERE wid=$1 ORDER BY legacy_seq",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .expect("visible");
        assert_eq!(visible, [1, 4]);
        early.commit().await.expect("late commit of 2");

        let mut one = bound(&db.runtime, &f).await;
        let mut two = bound(&db.runtime, &f).await;
        sqlx::query(LOCK)
            .fetch_one(&mut *one)
            .await
            .expect("owner lock");
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *one)
            .await
            .expect("pid");
        let first: i64 = sqlx::query_scalar(INSERT)
            .bind("four")
            .fetch_one(&mut *one)
            .await
            .expect("allocate");
        let second = async move {
            sqlx::query(LOCK)
                .fetch_one(&mut *two)
                .await
                .expect("same owner");
            let value = sqlx::query_scalar::<_, i64>(INSERT)
                .bind("five")
                .fetch_one(&mut *two)
                .await
                .expect("allocate next");
            two.commit().await.expect("publish second");
            value
        };
        tokio::pin!(second);
        let blocked = async {
            loop {
                let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT FROM pg_stat_activity
                    WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid)))",
                )
                .bind(pid)
                .fetch_one(&db.admin)
                .await
                .expect("wait graph");
                if waiting {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            _=&mut second=>panic!("second writer passed owner lock"),
            result=tokio::time::timeout(Duration::from_secs(1),blocked)=>result.expect("second waiting"),
        }
        one.commit().await.expect("publish first");
        assert_eq!((first, second.await), (5, 6));

        let mut writer = bound(&db.runtime, &f).await;
        let kept: i64 = sqlx::query_scalar(
            "INSERT INTO app.legacy_feed(wid,id) VALUES(app.current_wid(),'first')
             ON CONFLICT(wid,id) DO UPDATE SET id=excluded.id RETURNING legacy_seq",
        )
        .fetch_one(&mut *writer)
        .await
        .expect("preserve order on upsert");
        assert_eq!(kept, 1);
        assert!(
            writer
                .execute("UPDATE app.legacy_feed SET legacy_seq=NULL WHERE id='first'")
                .await
                .is_err()
        );
        writer
            .rollback()
            .await
            .expect("discard rows but not allocations");
        let mut next = bound(&db.runtime, &f).await;
        let number: i64 = sqlx::query_scalar(INSERT)
            .bind("after rollback")
            .fetch_one(&mut *next)
            .await
            .expect("allocate after rollback");
        assert!(number > 7);
        next.commit().await.expect("publish after gap");
    }
    isolated(scenario).await;
}

mod shared_pg {
    use super::*;
    use core_store::postgres::{Permit, PgStore};
    use tokio_util::sync::CancellationToken;

    async fn create_active_workspace(db: &Database, legacy_key: &str, cut_id: Uuid) -> Uuid {
        let wid = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
             VALUES ($1,$2,'personal','public')",
        )
        .bind(wid)
        .bind(legacy_key)
        .execute(&db.admin)
        .await
        .expect("workspace");
        sqlx::query(
            "INSERT INTO control.authority(wid,cut_id,phase,cut_epoch)
             VALUES ($1,$2,'RUST_ACTIVE',1)",
        )
        .bind(wid)
        .bind(cut_id)
        .execute(&db.admin)
        .await
        .expect("authority");
        wid
    }

    fn permit(wid: Uuid, cut_id: Uuid) -> Permit {
        Permit {
            wid,
            cut_id,
            cut_epoch: 1,
            revoked: CancellationToken::new(),
        }
    }

    #[tokio::test]
    async fn shared_pool_isolates_two_workspaces_and_supports_concurrent_rw() {
        isolated(|db| async move {
            let cut_a = Uuid::new_v4();
            let cut_b = Uuid::new_v4();
            let key_a = "a".repeat(64);
            let key_b = "b".repeat(64);
            let wid_a = create_active_workspace(&db, &key_a, cut_a).await;
            let wid_b = create_active_workspace(&db, &key_b, cut_b).await;

            let shared_role = format!("shared_rt_{}", Uuid::new_v4().simple());
            let pool = db.shared_role_pool(&[wid_a, wid_b], &shared_role, 2).await;

            // Verify minimal & equivalent privileges for the shared runtime login.
            let privs_ok: bool = sqlx::query_scalar(
                "SELECT has_function_privilege(current_user,'app.session_metadata(text,jsonb)','EXECUTE')
                  AND has_function_privilege(current_user,'app.library_retire_matters(uuid,text[],boolean)','EXECUTE')
                  AND has_function_privilege(current_user,'app.library_automatic_content(uuid,text)','EXECUTE')
                  AND has_function_privilege(current_user,'app.chat_group_execution(text)','EXECUTE')
                  AND has_function_privilege(current_user,'control.protection_frozen(uuid)','EXECUTE')
                  AND has_function_privilege(current_user,'app.stock_origin_live(uuid,uuid,uuid,bigint)','EXECUTE')
                  AND has_function_privilege(current_user,'control.reconcile_effect(text,uuid,text,text,text,text)','EXECUTE')
                  AND has_function_privilege(current_user,'control.publish_sync()','EXECUTE')
                  AND has_function_privilege(current_user,'control.finish_sync(uuid,boolean)','EXECUTE')
                  AND NOT has_table_privilege(current_user,'control.sync_outbox','SELECT,INSERT,UPDATE,DELETE')
                  AND NOT has_table_privilege(current_user,'control.account_route','SELECT')
                  AND NOT has_table_privilege(current_user,'control.account_sessions','SELECT')
                  AND NOT has_table_privilege(current_user,'control.identity','SELECT')
                  AND NOT has_table_privilege(current_user,'control.route','SELECT')
                  AND NOT has_table_privilege(current_user,'control.authority','SELECT')
                  AND NOT has_table_privilege(current_user,'control.principal','SELECT')
                  AND NOT has_table_privilege(current_user,'control.shared_principal','SELECT')",
            )
            .fetch_one(&pool)
            .await
            .expect("check privileges");
            assert!(privs_ok);

            let store_a = PgStore::from_shared_pool(pool.clone(), permit(wid_a, cut_a))
                .await
                .expect("store_a");
            let store_b = PgStore::from_shared_pool(pool.clone(), permit(wid_b, cut_b))
                .await
                .expect("store_b");

            let ctx_a = workspace(wid_a, 1).0;
            let ctx_b = workspace(wid_b, 1).0;
            let fence_a = ctx_a.claim(&store_a, &call()).await.expect("claim a");
            let fence_b = ctx_b.claim(&store_b, &call()).await.expect("claim b");
            assert_ne!(fence_a.owner_boot(), fence_b.owner_boot());

            store_a.renew(&ctx_a, &fence_a).await.expect("renew a");
            store_b.renew(&ctx_b, &fence_b).await.expect("renew b");

            let seed_owner = "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                INSERT INTO app.memberships(wid,workspace_id,user_id,status) VALUES(app.current_wid(),'personal','local-owner','active');";
            db.seed(&store_a, &ctx_a, &fence_a, seed_owner).await;
            db.seed(&store_b, &ctx_b, &fence_b, seed_owner).await;

            // pin_shared_workspace accepts a shared DB whose name does not match nexbot_<cut_id>.
            let store_a = store_a
                .pin_shared_workspace(&key_a, "ws-core-a")
                .await
                .expect("pin shared a");
            let store_b = store_b
                .pin_shared_workspace(&key_b, "ws-core-b")
                .await
                .expect("pin shared b");

            // Concurrent writes and reads across two workspaces sharing the same PgPool.
            let write_a = async {
                for i in 0..8 {
                    let mut tx = store_a.write(&ctx_a, &fence_a).await.expect("write a");
                    tx.append_event(Change {
                        kind: format!("a-{i}"),
                        created_ms: i + 1,
                    })
                    .await
                    .expect("event a");
                    tx.commit().await.expect("commit a");
                }
                db.seed(
                    &store_a,
                    &ctx_a,
                    &fence_a,
                    "INSERT INTO app.user_preferences(wid,key,value_json,updated_at)
                     VALUES(app.current_wid(),'only_a','{\"owner\":\"a\"}',1)",
                )
                .await;
            };
            let write_b = async {
                for i in 0..8 {
                    let mut tx = store_b.write(&ctx_b, &fence_b).await.expect("write b");
                    tx.append_event(Change {
                        kind: format!("b-{i}"),
                        created_ms: i + 1,
                    })
                    .await
                    .expect("event b");
                    tx.commit().await.expect("commit b");
                }
                db.seed(
                    &store_b,
                    &ctx_b,
                    &fence_b,
                    "INSERT INTO app.user_preferences(wid,key,value_json,updated_at)
                     VALUES(app.current_wid(),'only_b','{\"owner\":\"b\"}',2)",
                )
                .await;
            };
            tokio::join!(write_a, write_b);

            // Cross-workspace API calls are rejected.
            assert!(matches!(
                store_a.read(&ctx_b).await,
                Err(CoreError::Forbidden)
            ));
            assert!(matches!(
                store_a.write(&ctx_a, &fence_b).await,
                Err(CoreError::Forbidden)
            ));

            // Prove strict RLS isolation even when reusing the exact same PG connection.
            let single = db.pool_for_role(&shared_role, 1);
            let mut tx1 = single.begin().await.expect("tx1");
            sqlx::query("SELECT set_config('app.wid',$1,true)")
                .bind(wid_a.to_string())
                .execute(&mut *tx1)
                .await
                .expect("wid a");
            let pid1: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *tx1)
                .await
                .expect("pid1");
            let keys_a: Vec<String> =
                sqlx::query_scalar("SELECT key FROM app.user_preferences ORDER BY key")
                    .fetch_all(&mut *tx1)
                    .await
                    .expect("keys a");
            assert_eq!(keys_a, ["only_a"]);
            tx1.rollback().await.expect("rb1");

            let mut tx2 = single.begin().await.expect("tx2");
            sqlx::query("SELECT set_config('app.wid',$1,true)")
                .bind(wid_b.to_string())
                .execute(&mut *tx2)
                .await
                .expect("wid b");
            let pid2: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *tx2)
                .await
                .expect("pid2");
            assert_eq!(pid1, pid2, "reused the exact same backend connection");
            let keys_b: Vec<String> =
                sqlx::query_scalar("SELECT key FROM app.user_preferences ORDER BY key")
                    .fetch_all(&mut *tx2)
                    .await
                    .expect("keys b");
            assert_eq!(keys_b, ["only_b"]);
            tx2.rollback().await.expect("rb2");

            // A fresh transaction without app.wid sees zero rows.
            let leaked: i64 = sqlx::query_scalar("SELECT count(*) FROM app.user_preferences")
                .fetch_one(&single)
                .await
                .expect("no leak");
            assert_eq!(leaked, 0);
        })
        .await;
    }

    #[tokio::test]
    async fn revoking_or_freezing_one_shared_workspace_does_not_affect_sibling() {
        isolated(|db| async move {
            let cut_a = Uuid::new_v4();
            let cut_b = Uuid::new_v4();
            let wid_a = create_active_workspace(&db, &"c".repeat(64), cut_a).await;
            let wid_b = create_active_workspace(&db, &"d".repeat(64), cut_b).await;

            let shared_role = format!("shared_iso_{}", Uuid::new_v4().simple());
            let pool = db.shared_role_pool(&[wid_a, wid_b], &shared_role, 2).await;

            let store_a = PgStore::from_shared_pool(pool.clone(), permit(wid_a, cut_a))
                .await
                .expect("store_a");
            let store_b = PgStore::from_shared_pool(pool.clone(), permit(wid_b, cut_b))
                .await
                .expect("store_b");

            let ctx_a = workspace(wid_a, 1).0;
            let ctx_b = workspace(wid_b, 1).0;
            let fence_a = ctx_a.claim(&store_a, &call()).await.expect("claim a");
            let fence_b = ctx_b.claim(&store_b, &call()).await.expect("claim b");
            db.seed(&store_a, &ctx_a, &fence_a, HEAD).await;
            db.seed(&store_b, &ctx_b, &fence_b, HEAD).await;

            // Local revocation of wid_a leaves wid_b completely healthy.
            store_a.revoke();
            assert!(matches!(
                store_a.read(&ctx_a).await,
                Err(CoreError::StaleFence)
            ));
            assert!(matches!(
                store_a.write(&ctx_a, &fence_a).await,
                Err(CoreError::StaleFence)
            ));

            store_b.renew(&ctx_b, &fence_b).await.expect("renew b");
            let mut tx_b = store_b.write(&ctx_b, &fence_b).await.expect("write b");
            tx_b.append_event(Change {
                kind: "still_alive".into(),
                created_ms: 1,
            })
            .await
            .expect("append b");
            assert_eq!(
                tx_b.commit().await.expect("commit b").cursor,
                Some(Cursor(1))
            );

            // Server-side freeze of wid_a leaves wid_b completely healthy.
            sqlx::query("SELECT control.freeze($1,$2,1)")
                .bind(wid_a)
                .bind(cut_a)
                .execute(&db.admin)
                .await
                .expect("freeze a");
            let store_a2 = PgStore::from_shared_pool(pool.clone(), permit(wid_a, cut_a))
                .await
                .expect("store_a2");
            assert!(matches!(
                ctx_a.claim(&store_a2, &call()).await,
                Err(CoreError::StaleFence)
            ));

            store_b
                .renew(&ctx_b, &fence_b)
                .await
                .expect("renew b after freeze a");
            assert_eq!(
                store_b.read(&ctx_b).await.expect("read b").cursor().await,
                Ok(Cursor(1))
            );
            let mut tx_b2 = store_b
                .write(&ctx_b, &fence_b)
                .await
                .expect("write b after freeze a");
            tx_b2
                .append_event(Change {
                    kind: "after_freeze".into(),
                    created_ms: 2,
                })
                .await
                .expect("append b2");
            assert_eq!(
                tx_b2.commit().await.expect("commit b2").cursor,
                Some(Cursor(2))
            );
        })
        .await;
    }

    #[tokio::test]
    async fn from_shared_pool_rejects_unprovisioned_and_edge_scopes() {
        isolated(|db| async move {
            let cut_a = Uuid::new_v4();
            let cut_c = Uuid::new_v4();
            let cut_e = Uuid::new_v4();
            let wid_a = create_active_workspace(&db, &"e".repeat(64), cut_a).await;
            let wid_c = create_active_workspace(&db, &"f".repeat(64), cut_c).await;
            let wid_edge = create_active_workspace(&db, "edge", cut_e).await;

            let shared_role = format!("shared_deny_{}", Uuid::new_v4().simple());
            let pool = db.shared_role_pool(&[wid_a], &shared_role, 2).await;

            // Nil wid or cut_id -> Invalid.
            assert!(matches!(
                PgStore::from_shared_pool(pool.clone(), permit(Uuid::nil(), cut_a)).await,
                Err(CoreError::Invalid)
            ));
            assert!(matches!(
                PgStore::from_shared_pool(pool.clone(), permit(wid_a, Uuid::nil())).await,
                Err(CoreError::Invalid)
            ));

            // Unprovisioned workspace wid_c -> Forbidden.
            assert!(matches!(
                PgStore::from_shared_pool(pool.clone(), permit(wid_c, cut_c)).await,
                Err(CoreError::Forbidden)
            ));

            // Edge workspace on shared pool -> Forbidden.
            assert!(matches!(
                PgStore::from_shared_pool(pool.clone(), permit(wid_edge, cut_e)).await,
                Err(CoreError::Forbidden)
            ));

            // Edge login role on its own edge wid -> Forbidden (must never be accepted as shared runtime).
            assert!(matches!(
                PgStore::from_shared_pool(db.edge.clone(), db.permit.clone()).await,
                Err(CoreError::Forbidden)
            ));
        })
        .await;
    }

    #[tokio::test]
    async fn provision_shared_guards_mutual_exclusion_privileges_and_unprovision() {
        isolated(|db| async move {
            let cut_a = Uuid::new_v4();
            let cut_b = Uuid::new_v4();
            let cut_e = Uuid::new_v4();
            let wid_a = create_active_workspace(&db, &"1".repeat(64), cut_a).await;
            let wid_b = create_active_workspace(&db, &"2".repeat(64), cut_b).await;
            let wid_edge = create_active_workspace(&db, "edge", cut_e).await;

            let shared_role = format!("shared_guard_{}", Uuid::new_v4().simple());
            db.admin
                .execute("REVOKE EXECUTE ON ALL FUNCTIONS IN SCHEMA app, control FROM PUBLIC")
                .await
                .expect("revoke public function execute");
            let pool = db.shared_role_pool(&[wid_a, wid_b], &shared_role, 2).await;

            // Verify hardened runtime function execute grants survive PUBLIC revocation.
            let mem_priv_ok: bool = sqlx::query_scalar(
                "SELECT has_function_privilege($1, 'app.memory_privacy_required(uuid,text)', 'EXECUTE')",
            )
            .bind(&shared_role)
            .fetch_one(&db.admin)
            .await
            .expect("memory_privacy_required grant");
            assert!(mem_priv_ok);

            // Idempotent re-provisioning of the same (wid, login_role).
            sqlx::query("SELECT control.provision_shared($1,$2::text::name)")
                .bind(wid_a)
                .bind(&shared_role)
                .execute(&db.admin)
                .await
                .expect("idempotent provision_shared");

            // Rejects edge workspace.
            let err = sqlx::query("SELECT control.provision_shared($1,$2::text::name)")
                .bind(wid_edge)
                .bind(&shared_role)
                .execute(&db.admin)
                .await
                .expect_err("edge workspace rejected");
            assert_eq!(
                err.as_database_error().and_then(|e| e.code()).as_deref(),
                Some("42501")
            );

            // Rejects privileged role (BYPASSRLS).
            let priv_role = format!("shared_priv_{}", Uuid::new_v4().simple());
            db.track_role(&priv_role);
            db.admin
                .execute(format!("CREATE ROLE {priv_role} NOLOGIN NOSUPERUSER BYPASSRLS").as_str())
                .await
                .expect("create priv role");
            let err = sqlx::query("SELECT control.provision_shared($1,$2::text::name)")
                .bind(wid_a)
                .bind(&priv_role)
                .execute(&db.admin)
                .await
                .expect_err("bypassrls role rejected");
            assert_eq!(
                err.as_database_error().and_then(|e| e.code()).as_deref(),
                Some("42501")
            );

            // Rejects login already bound in control.principal.
            let existing_runtime: String = sqlx::query_scalar("SELECT session_user::text")
                .fetch_one(&db.runtime)
                .await
                .expect("runtime login");
            let err = sqlx::query("SELECT control.provision_shared($1,$2::text::name)")
                .bind(wid_a)
                .bind(&existing_runtime)
                .execute(&db.admin)
                .await
                .expect_err("principal login rejected by provision_shared");
            assert_eq!(
                err.as_database_error().and_then(|e| e.code()).as_deref(),
                Some("42501")
            );

            // Reverse mutual exclusion: control.provision rejects login in control.shared_principal.
            let err = sqlx::query("SELECT control.provision($1,$2::text::name,'edge')")
                .bind(wid_edge)
                .bind(&shared_role)
                .execute(&db.admin)
                .await
                .expect_err("shared login rejected by control.provision");
            assert_eq!(
                err.as_database_error().and_then(|e| e.code()).as_deref(),
                Some("42501")
            );

            // unprovision_shared revokes wid_a immediately without affecting wid_b.
            sqlx::query("SELECT control.unprovision_shared($1,$2::text::name)")
                .bind(wid_a)
                .bind(&shared_role)
                .execute(&db.admin)
                .await
                .expect("unprovision wid_a");

            let allowed_a: bool = sqlx::query_scalar("SELECT control.allowed($1,ARRAY['runtime'])")
                .bind(wid_a)
                .fetch_one(&pool)
                .await
                .expect("allowed a");
            let allowed_b: bool = sqlx::query_scalar("SELECT control.allowed($1,ARRAY['runtime'])")
                .bind(wid_b)
                .fetch_one(&pool)
                .await
                .expect("allowed b");
            assert!(!allowed_a);
            assert!(allowed_b);
            assert!(matches!(
                PgStore::from_shared_pool(pool.clone(), permit(wid_a, cut_a)).await,
                Err(CoreError::Forbidden)
            ));
            PgStore::from_shared_pool(pool.clone(), permit(wid_b, cut_b))
                .await
                .expect("wid_b still allowed");
        })
        .await;
    }

    #[tokio::test]
    async fn account_grants_after_1004_gives_import_select_only() {
        isolated(|db| async move {
            let import_ok: bool = sqlx::query_scalar(
                "SELECT has_table_privilege('control.account_route','SELECT')
                  AND NOT has_table_privilege('control.account_route','INSERT')
                  AND NOT has_table_privilege('control.account_route','UPDATE')
                  AND NOT has_table_privilege('control.account_route','DELETE')
                  AND has_table_privilege('control.account_sessions','SELECT')
                  AND NOT has_table_privilege('control.account_sessions','INSERT')
                  AND NOT has_table_privilege('control.account_sessions','UPDATE')
                  AND NOT has_table_privilege('control.account_sessions','DELETE')",
            )
            .fetch_one(&db.import)
            .await
            .expect("import privileges");
            assert!(import_ok);

            let edge_ok: bool = sqlx::query_scalar(
                "SELECT has_table_privilege('control.account_route','SELECT')
                  AND has_table_privilege('control.account_route','INSERT')
                  AND has_table_privilege('control.account_route','UPDATE')
                  AND has_table_privilege('control.account_route','DELETE')
                  AND has_table_privilege('control.account_sessions','SELECT')
                  AND has_table_privilege('control.account_sessions','INSERT')
                  AND has_table_privilege('control.account_sessions','UPDATE')
                  AND has_table_privilege('control.account_sessions','DELETE')",
            )
            .fetch_one(&db.edge)
            .await
            .expect("edge privileges");
            assert!(edge_ok);
        })
        .await;
    }

    #[tokio::test]
    async fn topic_channel_isolates_state_and_prunes_terminal_queue_rows_safely() {
        isolated(|db| async move {
            let store = db.store().await;
            let ctx = workspace(db.wid, 1).0;
            let fence = ctx.claim(&store, &call()).await.expect("claim");
            db.seed(&store, &ctx, &fence, HEAD).await;

            // 1. subscribe() announces published state. subscribe_topics() suppresses it
            //    and emits fine-grained topics plus "outbox" when effects commit.
            let mut sse = store.subscribe();
            let mut jobs = store.subscribe_topics();
            let mut tx = store.write(&ctx, &fence).await.expect("write");
            tx.append_event(Change {
                kind: "plain".into(),
                created_ms: 1,
            })
            .await
            .expect("append");
            tx.commit().await.expect("commit plain");
            assert_eq!(
                sse.try_recv().expect("sse state").topic,
                core_store::postgres::topics::STATE
            );
            assert!(jobs.try_recv().is_err());

            let mut tx = store.write(&ctx, &fence).await.expect("write effect");
            let key = EffectKey::new("test.queue", "e1", "send", 1).expect("key");
            tx.enqueue(Effect {
                wid: db.wid,
                key: key.clone(),
                kind: "test.queue".into(),
                payload_ref: "p1".into(),
                due_ms: 1_000,
            })
            .await
            .expect("enqueue");
            tx.notify_on_commit(core_store::postgres::topics::CLI_QUEUE);
            tx.commit().await.expect("commit effect");
            let mut sse_topics = Vec::new();
            while let Ok(n) = sse.try_recv() {
                sse_topics.push(n.topic);
            }
            assert!(!sse_topics.contains(&core_store::postgres::topics::STATE));
            assert!(sse_topics.contains(&core_store::postgres::topics::CLI_QUEUE));

            let mut job_topics = Vec::new();
            while let Ok(n) = jobs.try_recv() {
                job_topics.push(n.topic);
            }
            assert!(!job_topics.contains(&core_store::postgres::topics::STATE));
            assert!(job_topics.contains(&core_store::postgres::topics::CLI_QUEUE));
            assert!(job_topics.contains(&core_store::postgres::topics::OUTBOX));

            // 2. Bounded terminal retention prunes only expired terminal rows and
            //    preserves active / recent / referenced rows.
            let mut tx = store.write(&ctx, &fence).await.expect("seed terminal");
            sqlx::query(
                "UPDATE app.outbox SET state='cancelled', claim_until=NULL
                 WHERE wid=$1 AND effect_key=$2",
            )
            .bind(db.wid)
            .bind(key.as_str())
            .execute(&db.admin)
            .await
            .expect("cancel old outbox");
            let live_key = EffectKey::new("test.queue", "e2", "send", 1).expect("live key");
            tx.enqueue(Effect {
                wid: db.wid,
                key: live_key.clone(),
                kind: "test.queue".into(),
                payload_ref: "p2".into(),
                due_ms: 1_000,
            })
            .await
            .expect("enqueue live");
            sqlx::query(
                "INSERT INTO app.outbox_events(wid,id,workspace_id,event_type,aggregate_id,aggregate_version,payload_json,status,available_at,created_at,delivered_at)
                 VALUES($1,'ev-old','personal','t','a',1,'{}','delivered',1000,1000,1000),
                       ($1,'ev-live','personal','t','a',1,'{}','pending',1000,1000,NULL)",
            )
            .bind(db.wid)
            .execute(&db.admin)
            .await
            .expect("seed outbox_events");
            sqlx::query(
                "INSERT INTO app.cli_agent_send_requests(wid,request_id,fingerprint,outbox_id,created_at)
                 VALUES($1,'req-old','fp',NULL,1000),
                       ($1,'req-fresh','fp',NULL,9000)",
            )
            .bind(db.wid)
            .execute(&db.admin)
            .await
            .expect("seed send_requests");
            tx.commit().await.expect("commit seed");

            let mut tx = store.write(&ctx, &fence).await.expect("prune");
            let report = tx
                .prune_terminal_queue_rows(5_000, 100)
                .await
                .expect("prune ok");
            tx.commit().await.expect("commit prune");
            assert_eq!(report.outbox, 1);
            assert_eq!(report.outbox_events, 1);
            assert_eq!(report.send_requests, 1);
            assert!(!report.more);

            let remaining: (i64, i64, i64) = sqlx::query_as(
                "SELECT
                   (SELECT count(*) FROM app.outbox WHERE wid=$1),
                   (SELECT count(*) FROM app.outbox_events WHERE wid=$1),
                   (SELECT count(*) FROM app.cli_agent_send_requests WHERE wid=$1)",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .expect("remaining");
            assert_eq!(remaining, (1, 1, 1));
        })
        .await;
    }

    #[tokio::test]
    async fn graceful_release_allows_immediate_takeover_without_reviving_old_boot() {
        isolated(|db| async move {
            let ctx = workspace(db.wid, 1).0;
            let first = db.store().await;
            let fence1 = ctx.claim(&first, &call()).await.expect("first claim");
            db.seed(&first, &ctx, &fence1, HEAD).await;

            // A second boot hitting P7001 occupied via try_activate stays unrevoked.
            let second = db.fresh_store().await;
            assert_eq!(
                second.try_activate().await,
                Err(core_store::postgres::ActivationError::Occupied)
            );
            assert!(
                !second.revoked().is_cancelled(),
                "occupied try_activate must leave permit unrevoked for retry"
            );

            // Shadow role must never be allowed to execute control.release.
            let mut shadow_tx = db.shadow.begin().await.expect("shadow tx");
            sqlx::query("SELECT set_config('app.wid',$1,true)")
                .bind(db.wid.to_string())
                .execute(&mut *shadow_tx)
                .await
                .expect("shadow wid");
            let shadow_err = sqlx::query("SELECT control.release($1,1,$2,$3)")
                .bind(db.cut)
                .bind(fence1.owner_boot())
                .bind(fence1.epoch() as i64)
                .execute(&mut *shadow_tx)
                .await
                .expect_err("shadow cannot call control.release");
            assert_eq!(
                shadow_err
                    .as_database_error()
                    .and_then(|e| e.code())
                    .as_deref(),
                Some("42501")
            );
            shadow_tx.rollback().await.expect("rollback shadow");

            // Releasing with a mismatched boot or epoch is a no-op returning false.
            let mut wrong_tx = db.runtime.begin().await.expect("runtime tx");
            sqlx::query("SELECT set_config('app.wid',$1,true)")
                .bind(db.wid.to_string())
                .execute(&mut *wrong_tx)
                .await
                .expect("runtime wid");
            let mismatched: bool = sqlx::query_scalar("SELECT control.release($1,1,$2,$3)")
                .bind(db.cut)
                .bind(Uuid::new_v4())
                .bind(fence1.epoch() as i64)
                .fetch_one(&mut *wrong_tx)
                .await
                .expect("mismatched release");
            assert!(!mismatched);
            wrong_tx.rollback().await.expect("rollback mismatch");

            // First boot gracefully releases its lease; second boot takes over immediately.
            assert_eq!(first.release().await.expect("first release"), true);
            assert!(first.revoked().is_cancelled());
            // Second release call is idempotent.
            assert_eq!(first.release().await.expect("repeat release"), false);
            // Lease row is gone, while owner_boot fencing still rejects old boot reclaim.
            let active_rows: i64 =
                sqlx::query_scalar("SELECT count(*) FROM control.lease WHERE wid=$1")
                    .bind(db.wid)
                    .fetch_one(&db.admin)
                    .await
                    .expect("lease count");
            assert_eq!(active_rows, 0);
            let mut reclaim_tx = db.runtime.begin().await.expect("reclaim tx");
            sqlx::query("SELECT set_config('app.wid',$1,true)")
                .bind(db.wid.to_string())
                .execute(&mut *reclaim_tx)
                .await
                .expect("reclaim wid");
            let reclaim_err = sqlx::query("SELECT control.claim($1,1,$2)")
                .bind(db.cut)
                .bind(fence1.owner_boot())
                .execute(&mut *reclaim_tx)
                .await
                .expect_err("released boot must never reclaim");
            assert_eq!(
                reclaim_err.as_database_error().map(|e| e.message()),
                Some("expired")
            );
            reclaim_tx.rollback().await.expect("rollback reclaim");

            // Same PgStore instance from the earlier occupied attempt activates immediately now.
            second.try_activate().await.expect("immediate takeover");
            let fence2 = ctx.claim(&second, &call()).await.expect("second fence");
            assert_ne!(fence2.owner_boot(), fence1.owner_boot());
            assert!(fence2.epoch() > fence1.epoch());

            // First boot's stale release cannot affect second boot's active lease.
            assert_eq!(first.release().await.expect("stale release noop"), false);
            second
                .renew(&ctx, &fence2)
                .await
                .expect("second lease still healthy");
        })
        .await;
    }
}
