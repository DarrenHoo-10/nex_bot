use super::*;
use crate::events::{Effect, EffectKey, InputKey, InputScope, RequestHash};

const BOTS: &str = "
INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
INSERT INTO app.workspace_memory_settings(wid,id,enabled) VALUES(app.current_wid(),1,1);
INSERT INTO app.bots(wid,id,owner_user_id,status)
 SELECT app.current_wid(),'b'||lpad(i::text,2,'0'),'fixture','active' FROM generate_series(0,19) i;
INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at)
 SELECT wid,id,1,1 FROM app.bots;
INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq)
 SELECT wid,bot_id,'fixture',2 FROM app.assistant_memory_settings;
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
 SELECT wid,bot_id,bot_id,'fixture','open' FROM app.assistant_memory_settings;
INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms)
 SELECT wid,bot_id,bot_id,'fixture',1,bot_id,'user','message',bot_id,'每周计划',1 FROM app.assistant_memory_settings;";

enum Provider {
    Fallback,
    Busy,
    Stale,
    Slow,
    Broken,
}

pub(super) async fn partial_submission(tx: &mut PgWrite, work: &Work) -> Result<()> {
    tx.reserve_input(
        InputKey {
            scope: InputScope::Bot(work.bot.clone()),
            client_id: work.id.clone(),
        },
        RequestHash::of(b"test"),
    )
    .await?;
    tx.enqueue(Effect {
        wid: tx.context().wid(),
        key: EffectKey::new("post", &work.id, "recipient", 0)?,
        kind: "post".into(),
        payload_ref: "ref".into(),
        due_ms: 1,
    })
    .await?;
    tx.notify_on_commit("rejected");
    Ok(())
}

impl MemoryPorts<PgRead, PgWrite> for Provider {
    fn finance<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, bool> {
        unreachable!()
    }
    fn allowed<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, bool> {
        unreachable!()
    }
    fn reflect<'a>(&'a self, _: &'a str, _: &'a str, _: Vec<Value>) -> Reply<'a, Value> {
        unreachable!()
    }
    fn submit<'a>(&'a self, tx: &'a mut PgWrite, work: &'a Work) -> Reply<'a, ()> {
        Box::pin(async move {
            match self {
                Self::Fallback if work.organizer.is_some() => {
                    partial_submission(tx, work).await?;
                    Err(CoreError::NotFound)
                }
                Self::Busy if matches!(work.bot.as_str(), "b01" | "b02" | "b03") => {
                    Err(CoreError::Busy)
                }
                Self::Stale => Err(CoreError::StaleFence),
                Self::Slow => {
                    exec!(tx, "SELECT pg_sleep(0.82)");
                    Ok(())
                }
                Self::Broken if work.bot == "b01" => {
                    partial_submission(tx, work).await?;
                    exec!(tx, "SELECT 1/0");
                    unreachable!()
                }
                _ => {
                    tx.notify_on_commit("accepted");
                    Ok(())
                }
            }
        })
    }
}

#[tokio::test]
async fn inbox_rollback_discards_reserved_inputs_effects_and_notices() {
    isolated(|db| async move {
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,"INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'external','fixture','active'); INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at) VALUES(app.current_wid(),'external','muse',repeat('e',64),1,1); UPDATE app.workspace_memory_settings SET organizer_bot_id='external';
            INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'a',1,1)").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let mut notices=store.subscribe();
        assert!(tx.memory_schedule("fixture","a",&Provider::Fallback).await.unwrap());
        assert!(tx.commit().await.unwrap().effects.is_empty());
        let mut topics=Vec::new();
        while let Ok(n)=notices.try_recv() {topics.push(n.topic);}
        assert!(topics.contains(&"accepted") && !topics.contains(&"rejected"));
        let count:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.outbox),
            (SELECT count(*) FROM app.memory_work WHERE organizer IS NULL AND NOT uncertain)")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(count,(0,1));
    }).await;
}

#[tokio::test]
async fn locked_head_and_failed_retry_leave_siblings_and_later_pages_runnable() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, BOTS).await;
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.assistant_memory_steps(wid,bot_id,step,updated_at)
            VALUES(app.current_wid(),'b01','schedule',1)",
        )
        .await;
        let mut locks = db.admin.begin().await.unwrap();
        sqlx::query("SELECT FROM app.assistant_memory_settings WHERE bot_id<'b16' FOR UPDATE")
            .execute(&mut *locks)
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            tx.memory_due("fixture").await.unwrap(),
            ["b16", "b17", "b18", "b19"]
        );
        tx.commit().await.unwrap();
        locks.rollback().await.unwrap();

        let mut locks = db.admin.begin().await.unwrap();
        sqlx::query("SELECT FROM app.assistant_memory_steps WHERE bot_id='b01' FOR UPDATE")
            .execute(&mut *locks)
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let due = tx.memory_due("fixture").await.unwrap();
        assert_eq!(due.len(), 16);
        // b01 fails inside PostgreSQL and its own retry record is locked.
        // The rest of the first page is denied during preflight.
        assert_eq!(
            tx.memory_batch(
                "fixture",
                &Provider::Broken,
                &due,
                &due[..3],
                &Default::default()
            )
            .await
            .unwrap(),
            2
        );
        assert!(tx.commit().await.unwrap().effects.is_empty());
        let jobs: Vec<String> =
            sqlx::query_scalar("SELECT bot_id FROM app.memory_work ORDER BY bot_id")
                .fetch_all(&db.admin)
                .await
                .unwrap();
        assert_eq!(jobs, ["b00", "b02"]);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let due = tx.memory_due("fixture").await.unwrap();
        assert_eq!(&due[..5], ["b16", "b17", "b18", "b19", "b01"]);
        tx.commit().await.unwrap();
        locks.rollback().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn budget_stops_on_three_busy_bots_or_elapsed_time_and_never_swallows_fence_loss() {
    isolated(|db|async move {
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BOTS).await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let due=tx.memory_due("fixture").await.unwrap();
        assert_eq!(tx.memory_batch("fixture",&Provider::Busy,&due,&due,&Default::default()).await.unwrap(),1);
        assert!(tx.batch_full());
        tx.commit().await.unwrap();
        let deferred:Vec<String>=sqlx::query_scalar("SELECT bot_id FROM app.assistant_memory_steps WHERE step='schedule' ORDER BY bot_id")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(deferred,["b01","b02","b03"]);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let due=tx.memory_due("fixture").await.unwrap();
        assert_eq!(due[0],"b04");
        assert_eq!(tx.memory_batch("fixture",&Provider::Slow,&due,&due,&Default::default()).await.unwrap(),1);
        assert!(tx.batch_full());
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let due=tx.memory_due("fixture").await.unwrap();
        assert_eq!(due[0],"b05");
        assert_eq!(tx.memory_batch("fixture",&Provider::Stale,&due,&due,&Default::default()).await,Err(CoreError::StaleFence));
        drop(tx);
        let progress:(String,i64)=sqlx::query_as("SELECT after_bot,(SELECT count(*) FROM app.memory_work) FROM app.memory_schedule_cursor")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(progress,("b04".into(),2));
    }).await;
}
