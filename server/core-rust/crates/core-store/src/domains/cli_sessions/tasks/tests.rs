use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};
const KEY: &str = "d:pi:sample";

async fn scenario(db: Database) {
    let store = db.store().await;
    let (ctx, _) = workspace(db.wid, 1);
    let f = ctx.claim(&store, &call()).await.unwrap();
    let c = WorkspaceCipher::from_root(&[13; 32], None).unwrap();
    db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
        INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
        VALUES(app.current_wid(),'d:pi:sample','d','pi','sample','','/demo','idle',1,1,1);
        INSERT INTO app.cli_summary_settings(wid,id,connection_id,model,version) VALUES(app.current_wid(),1,'provider','model',1);").await;
    let mut tx = store.write(&ctx, &f).await.unwrap();
    let now = now_ms();
    tx.cli_event(KEY,&json!({"type":"cli.turns","deviceNow":now,"turns":[{"turnId":"t1","startedAt":now-500,"endedAt":now-100,"outcome":"end","events":[]}]}),&c,"ws","owner").await.unwrap();
    let meta = tx.cli_timeline_sessions(&[KEY], true, false).await.unwrap();
    assert_eq!(meta[0]["hasLedger"], true);
    let window = tx
        .cli_window(now - 2000, now + 1000, now + 1000, true)
        .await
        .unwrap();
    assert_eq!(window[0]["id"], "t1");
    let settings = tx.cli_settings("summary-settings").await.unwrap();
    for i in 1..=3 {
        tx.cli_plan_summary(KEY, &settings, &c).await.unwrap();
        let t = tx
            .cli_take_task("summary", None, &c)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(t.input["batch"], json!(["t1"]));
        assert_eq!(tx.cli_book(&t, "m", 1000).await.unwrap(), Booking::NoBot);
        tx.cli_finish(&t, &Ok(json!({"invalid":true})), &c)
            .await
            .unwrap();
        let (a,b,d):(i64,i64,i64)=sqlx::query_as("SELECT parse_failures,covered_until,retry_at FROM app.cli_agent_summaries WHERE wid=app.current_wid() AND session_key=$1").bind(KEY).fetch_one(tx.connection()).await.unwrap();
        if i < 3 {
            assert_eq!(a, i);
            assert_eq!(b, 0);
            assert!(d >= now + 600000 * (1 << i));
        } else {
            assert_eq!(a, 0);
            assert!(b > 0);
            assert_eq!(d, 0)
        }
        sqlx::query("UPDATE app.cli_agent_summaries SET retry_at=0 WHERE wid=app.current_wid() AND session_key=$1").bind(KEY).execute(tx.connection()).await.unwrap();
        sqlx::query("UPDATE app.cli_agent_sessions SET summary_attempt_at=0 WHERE wid=app.current_wid() AND key=$1").bind(KEY).execute(tx.connection()).await.unwrap();
    }
    tx.cli_schedule("next_step", KEY, "s", &json!({}), now, &c)
        .await
        .unwrap();
    let t = tx
        .cli_take_task("next_step", None, &c)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        tx.cli_book(&t, "m", 400001).await.unwrap(),
        Booking::Exhausted
    );
    assert_eq!(tx.cli_book(&t, "m", 1000).await.unwrap(), Booking::Reserved);
    assert_eq!(tx.cli_book(&t, "m", 1000).await.unwrap(), Booking::Existing);
    tx.cli_finish(
        &t,
        &Ok(json!({"suggestion":"ok","usage":{"inputTokens":24,"outputTokens":6,"cacheRead":12}})),
        &c,
    )
    .await
    .unwrap();
    assert_eq!(
        tx.cli_finish(&t, &Ok(json!({"suggestion":"again"})), &c)
            .await,
        Err(CoreError::Conflict)
    );
    let receipt:(String,i64,i64,i64)=sqlx::query_as("SELECT status,input_tokens,output_tokens,cache_read FROM app.cli_next_step_usage WHERE wid=app.current_wid() AND id='s'").fetch_one(tx.connection()).await.unwrap();
    assert_eq!(receipt, ("succeeded".into(), 24, 6, 12));
    tx.cli_schedule(
        "next_step",
        KEY,
        "recover",
        &json!({"endedAt":now}),
        now,
        &c,
    )
    .await
    .unwrap();
    let live = tx
        .cli_take_task("next_step", Some("recover"), &c)
        .await
        .unwrap()
        .unwrap();
    sqlx::query("INSERT INTO app.cli_agent_conversation(wid,session_key,item_id,turn_id,ts,seq,epoch,body) VALUES(app.current_wid(),$1,'compact','turn-1',1,1,1,$2)")
        .bind(KEY).bind(c.encrypt_json(&json!({"id":"compact","kind":"assistant","text":"from conversation"})).unwrap()).execute(tx.connection()).await.unwrap();
    assert_eq!(
        tx.cli_next_context(KEY, &c).await.unwrap().1[0]["id"],
        "compact"
    );
    tx.cli_pin_suggestion(&live, "turn-1", &c).await.unwrap();
    tx.cli_finish(&live, &Err(CoreError::UnknownEffect), &c)
        .await
        .unwrap();
    tx.cli_recheck_receipt("next_step", "recover")
        .await
        .unwrap();
    let restored = tx
        .cli_take_task("next_step", Some("recover"), &c)
        .await
        .unwrap()
        .unwrap();
    assert!(restored.reconcile);
    assert_eq!(restored.input["sourceTurnId"], "turn-1");
    tx.cli_accept_native(KEY, "t1", "", &c).await.unwrap();
    assert!(tx.cli_native(KEY, "t1").await.unwrap());
    assert!(!tx.cli_native(KEY, "t2").await.unwrap());
    tx.commit().await.unwrap();
}
#[tokio::test]
async fn summary_retry_budget_and_native_precedence() {
    isolated(scenario).await
}

#[tokio::test]
async fn supervision_intent_survives_restart_and_mobile_grace_is_consumed_once() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_root(&[21; 32], None).unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let socket = Uuid::new_v4();
        super::super::postgres_tests::connect(&mut tx, socket).await;
        let keys = ["d:pi:sample", "d:pi:other", "d:pi:seen", "d:pi:gone"];
        let upserts=keys.iter().map(|k|json!({"engine":"pi","nativeId":k.rsplit(':').next().unwrap(),"cwd":"/demo","configDir":"","state":"idle","title":"sample","lastActivityAt":1000})).collect::<Vec<_>>();
        tx.cli_directory(
            "d",
            &json!({"full":true,"seq":1,"removes":[],"upserts":upserts}),
        )
        .await
        .unwrap();
        let mut notices = store.subscribe_topics();
        assert!(tx.cli_task_deadline("attention").await.unwrap().is_none());
        assert!(!tx.cli_queue_active().await.unwrap());
        // A saved legacy opt-in must not enqueue a prediction after retirement.
        sqlx::query("INSERT INTO app.cli_next_step_settings(wid,id,enabled,updated_at) VALUES(app.current_wid(),1,1,1)")
            .execute(tx.connection()).await.unwrap();
        let early = now_ms();
        for (i, key) in keys.iter().enumerate() {
            sqlx::query("INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
              VALUES(app.current_wid(),$1,'d',$1,'send','{\"turn\":1}','succeeded','user',1)").bind(key).execute(tx.connection()).await.unwrap();
            let event = json!({"type":"cli.turn","turn":1,"reason":if i==0{"error"}else{"end"},"error":"overloaded","endedAt":early});
            tx.cli_event(key, &event, &c, "ws", "owner").await.unwrap();
            tx.cli_plan_turn(key, &event, &c).await.unwrap();
            tx.cli_plan_turn(key, &event, &c).await.unwrap();
        }
        assert!(tx.cli_task_deadline("attention").await.unwrap().unwrap() >= early + 300);
        assert!(tx.cli_task_deadline("next_step").await.unwrap().is_none());
        assert!(tx.cli_mobile_deadline().await.unwrap().is_some());
        let snapshot = tx.cli_attention().await.unwrap();
        assert_eq!(snapshot["unread"], 0);
        assert_eq!(snapshot["needsYou"], 0);
        assert_eq!(snapshot["sessions"][0]["pendingResult"], true);
        assert!(
            tx.cli_mobile_batch(early + 19999, &c)
                .await
                .unwrap()
                .is_empty()
        );
        tx.cli_mobile_seen(Some(keys[1]), true).await.unwrap();
        tx.cli_mobile_seen(Some(keys[2]), false).await.unwrap();
        let batch = tx.cli_mobile_batch(now_ms() + 20000, &c).await.unwrap();
        assert_eq!(batch.len(), 2);
        assert!(
            batch
                .iter()
                .all(|v| v["key"] == keys[1] || v["key"] == keys[3])
        );
        assert!(
            tx.cli_mobile_batch(now_ms() + 20000, &c)
                .await
                .unwrap()
                .is_empty()
        );
        sqlx::query(
            "UPDATE app.cli_tasks SET due_at=0 WHERE wid=app.current_wid() AND kind='supervision'",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        let task = tx
            .cli_take_task("supervision", None, &c)
            .await
            .unwrap()
            .unwrap();
        assert!(!task.reconcile);
        assert!(
            tx.cli_take_task("supervision", None, &c)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            tx.cli_action(&task).await.unwrap().unwrap()["kind"],
            "retry"
        );
        let source = format!("supervision:{}", task.source);
        let args = json!({"ref":"pi:sample","text":"continue"});
        let req = Operation {
            source: &source,
            device: "d",
            actor: "core",
            op: "send",
            args: &args,
            socket,
            via: None,
            timeout: 70000,
        };
        let Reservation::New(id) = tx.cli_reserve(&req, &c).await.unwrap() else {
            panic!("fresh intent")
        };
        assert!(tx.cli_queue_active().await.unwrap());
        assert!(notices.try_recv().is_err());
        tx.commit().await.unwrap();
        let mut topics = Vec::new();
        while let Ok(notice) = notices.try_recv() {
            topics.push(notice.topic);
        }
        assert!(topics.contains(&"cli.attention"));
        assert!(topics.contains(&"cli.supervision"));
        db.seed(&store,&ctx,&fence,"UPDATE app.cli_tasks SET updated_at=0 WHERE wid=app.current_wid() AND kind='supervision'").await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            tx.cli_task_deadline("supervision").await.unwrap(),
            Some(120001)
        );
        let resumed = tx
            .cli_take_task("supervision", None, &c)
            .await
            .unwrap()
            .unwrap();
        assert!(resumed.reconcile);
        assert_eq!(task.source, resumed.source);
        assert!(matches!(
            tx.cli_reserve(&req, &c).await,
            Err(CoreError::UnknownEffect)
        ));
        assert_eq!(
            tx.cli_finish(&task, &Ok(json!({"sent":true})), &c).await,
            Err(CoreError::Conflict)
        );
        assert!(
            tx.cli_reply(
                "d",
                &json!({"opId":id,"ok":true,"result":{"started":true,"turn":2,"delivery":"confirmed"}}),
                &c
            )
            .await
            .unwrap()
        );
        assert!(matches!(
            tx.cli_reserve(&req, &c).await,
            Ok(Reservation::Replay(_))
        ));
        tx.cli_finish(&resumed, &Ok(json!({"sent":true})), &c)
            .await
            .unwrap();
        assert!(!tx.cli_restore_actions(&c).await.unwrap());
        assert!(
            tx.cli_take_task("supervision", None, &c)
                .await
                .unwrap()
                .is_none()
        );
        tx.commit().await.unwrap();
    }
    isolated(run).await
}

#[tokio::test]
async fn verdicts_are_versioned_and_aborted_replies_are_not_automatic() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_root(&[4; 32], None).unwrap();
        db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
           INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
           VALUES(app.current_wid(),'d:pi:sample','d','pi','sample','','/demo','running',1,1,1);").await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let frame = json!({"items":[{"id":"a","kind":"assistant","text":"test","replyPhase":"final","ts":1,"seq":1},{"id":"b","kind":"turn","phase":"aborted","ts":2,"seq":2}],"epoch":1});
        tx.cli_history(KEY, &frame, &c).await.unwrap();
        assert!(!tx.cli_translatable(KEY, "a", &c).await.unwrap());
        let mut v = json!({"sourceHash":"h","verdict":"non_chinese","decision":"translate","policyVersion":2,"offerManual":true,"decidedBy":"jev","confidence":0.8,"selected":[0,2]});
        tx.cli_save_verdict(KEY, "a", &v).await.unwrap();
        assert_eq!(
            tx.cli_verdict(KEY, "a", "h").await.unwrap(),
            Some(v.clone())
        );
        v["decidedBy"] = json!("rule");
        v["confidence"] = Value::Null;
        v["retryAt"] = json!(now_ms() + 300000);
        tx.cli_save_verdict(KEY, "a", &v).await.unwrap();
        assert_eq!(
            tx.cli_verdict(KEY, "a", "h").await.unwrap().unwrap()["decidedBy"],
            "jev"
        );
        v["sourceHash"] = json!("new");
        v["selected"] = json!([1, 1]);
        tx.cli_save_verdict(KEY, "a", &v).await.unwrap();
        assert!(tx.cli_verdict(KEY, "a", "h").await.unwrap().is_none());
        assert!(tx.cli_verdict(KEY, "a", "new").await.unwrap().is_none());
        tx.commit().await.unwrap();
    }
    isolated(run).await
}

#[tokio::test]
async fn child_sessions_never_report_unread_attention() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        let old = now_ms() - 60_000;
        db.seed(
            &store,
            &ctx,
            &f,
            &format!(
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                 INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,derived,last_activity_at,first_seen_at,updated_at) VALUES
                   (app.current_wid(),'d:pi:root','d','pi','root','','/demo','idle',false,1,1,1),
                   (app.current_wid(),'d:pi:fork','d','pi','fork','','/demo','idle',false,1,1,1),
                   (app.current_wid(),'d:pi:worker','d','pi','worker','','/demo','idle',false,1,1,1),
                   (app.current_wid(),'d:pi:derived','d','pi','derived','','/demo','idle',true,1,1,1);
                 INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,parent_id,kind,title,created_at,updated_at) VALUES
                   (app.current_wid(),'wb-root','d:pi:root','d','pi',NULL,'main','root',1,1),
                   (app.current_wid(),'wb-fork','d:pi:fork','d','pi','wb-root','fork','fork',1,1);
                 INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
                   VALUES(app.current_wid(),'run-1','d:pi:root','d','team','/demo','{{}}','active',1,1);
                 INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
                   VALUES(app.current_wid(),'w-1','run-1','w1','pi','d','d:pi:worker','/demo','full','active',1,1);
                 INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_device_ended_at,turn_reason,seen_at) VALUES
                   (app.current_wid(),'d:pi:root','ws','owner','done',{old},{old},{old},'end',0),
                   (app.current_wid(),'d:pi:fork','ws','owner','done',{old},{old},{old},'end',0),
                   (app.current_wid(),'d:pi:worker','ws','owner','done',{old},{old},{old},'end',0),
                   (app.current_wid(),'d:pi:derived','ws','owner','done',{old},{old},{old},'end',0);"
            ),
        )
        .await;
        let mut tx = store.read(&ctx).await.unwrap();
        let snap = tx.cli_attention().await.unwrap();
        assert_eq!(snap["unread"], 1);
        let sessions = snap["sessions"].as_array().unwrap();
        let phase_of = |key: &str| {
            sessions
                .iter()
                .find(|s| s["key"] == key)
                .and_then(|s| s["phase"].as_str())
                .unwrap()
        };
        assert_eq!(phase_of("d:pi:root"), "done");
        assert_eq!(phase_of("d:pi:fork"), "idle");
        assert_eq!(phase_of("d:pi:worker"), "idle");
        assert_eq!(phase_of("d:pi:derived"), "idle");
        assert!(sessions.iter().all(|s| s.get("isChild").is_none()));
    }
    isolated(run).await
}

mod guard;
