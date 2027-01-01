use super::*;
use crate::domains::cli_sessions::postgres_tests::connect;
use std::time::Duration;
const SEED:&str="INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
VALUES(app.current_wid(),'d:pi:sample','d','pi','sample','','/demo','idle',1,1,1);
INSERT INTO app.cli_agent_workbench(wid,id,session_key,created_at,updated_at) VALUES(app.current_wid(),'w','d:pi:sample',1,1);
INSERT INTO app.cli_agent_queue_state(wid,workbench_id,session_key,updated_at) VALUES(app.current_wid(),'w','d:pi:sample',1);";

async fn plan(tx: &mut PgWrite, c: &WorkspaceCipher, n: i64, error: &str) {
    let v = json!({"type":"cli.turn","reason":"error","turn":n,"endedAt":n,"error":error});
    tx.cli_event(KEY, &v, c, "ws", "owner").await.unwrap();
    tx.cli_plan_turn(KEY, &v, c).await.unwrap();
}
async fn reserve(
    tx: &mut PgWrite,
    c: &WorkspaceCipher,
    socket: Uuid,
    id: &str,
) -> Result<Reservation> {
    tx.cli_reserve(
        &Operation {
            source: &format!("supervision:{id}"),
            device: "d",
            actor: "core",
            op: "send",
            args: &json!({"ref":"pi:sample","text":"continue"}),
            socket,
            via: None,
            timeout: 70000,
        },
        c,
    )
    .await
}
async fn latest(tx: &mut PgWrite) -> (String, String, i64) {
    sqlx::query_as("SELECT id,status,attempt FROM app.cli_agent_supervision_actions WHERE wid=app.current_wid() ORDER BY legacy_seq DESC LIMIT 1").fetch_one(tx.connection()).await.unwrap()
}

#[tokio::test]
async fn reserved_send_survives_new_errors_and_cancellation_without_resetting_limit() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_root(&[22; 32], None).unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        connect(&mut tx, socket).await;
        for (n, attempt) in [(1, 1), (2, 2), (3, 2), (4, 3), (5, 4)] {
            plan(&mut tx, &c, n, "overloaded").await;
            let (id, status, value) = latest(&mut tx).await;
            assert_eq!(value, attempt);
            if n == 5 {
                assert_eq!(status, "skipped");
                break;
            }
            if n == 2 {
                continue;
            }
            reserve(&mut tx, &c, socket, &id).await.unwrap();
            assert_eq!(latest(&mut tx).await.1, "sent");
            tx.cli_recover(true, &c).await.unwrap();
            assert!(matches!(
                reserve(&mut tx, &c, socket, &id).await,
                Err(CoreError::UnknownEffect)
            ));
        }
        tx.cli_set("supervision", &json!({"settings":{"usageLimit":true}}))
            .await
            .unwrap();
        plan(&mut tx, &c, 6, "usage limit reached, resets in 1 hour").await;
        assert_eq!(latest(&mut tx).await.1, "skipped");
        tx.commit().await.unwrap();
    })
    .await
}

#[tokio::test]
async fn restored_turn_preserves_boundary_error() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_root(&[23; 32], None).unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        plan(&mut tx, &c, 1, "overloaded deploy").await;
        sqlx::query("DELETE FROM app.cli_tasks WHERE kind='supervision'")
            .execute(tx.connection())
            .await
            .unwrap();
        sqlx::query("UPDATE app.cli_agent_supervision_actions SET due_at=0")
            .execute(tx.connection())
            .await
            .unwrap();
        tx.cli_restore_actions(&c).await.unwrap();
        let t = tx
            .cli_take_task("supervision", None, &c)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(t.input["error"], "overloaded deploy");
        assert_eq!(
            tx.cli_turn_boundary(KEY, 1).await.unwrap().unwrap()["error"],
            t.input["error"]
        );
        tx.commit().await.unwrap();
    })
    .await
}

#[tokio::test]
async fn turn_and_reservation_serialize_and_queue_always_wins() {
    isolated(|db|async move {
    let store=db.store().await;
    let (ctx,_)=workspace(db.wid,1);
    let fence=ctx.claim(&store,&call()).await.unwrap();
    let c=WorkspaceCipher::from_root(&[24;32],None).unwrap();
    db.seed(&store,&ctx,&fence,SEED).await;
    let socket=Uuid::new_v4();
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    connect(&mut tx, socket).await;
    plan(&mut tx,&c,1,"overloaded").await;
    let id=latest(&mut tx).await.0;
    tx.commit().await.unwrap();
    let mut a=store.write(&ctx,&fence).await.unwrap();
    let mut b=store.write(&ctx,&fence).await.unwrap();
    let v=json!({"type":"cli.turn","reason":"error","turn":2,"endedAt":2,"error":"overloaded"});
    a.cli_event(KEY,&v,&c,"ws","owner").await.unwrap();
    let mut concurrent=Box::pin(reserve(&mut b,&c,socket,&id));
    assert!(tokio::time::timeout(Duration::from_millis(40),&mut concurrent).await.is_err());
    a.cli_plan_turn(KEY,&v,&c).await.unwrap();
    let new=latest(&mut a).await.0;
    a.commit().await.unwrap();
    assert!(concurrent.await.is_err());
    drop(b);
    for sql in ["UPDATE app.cli_agent_queue_state SET paused=1",
        "UPDATE app.cli_agent_workbench SET archived=1",
        "UPDATE app.cli_agent_workbench SET deleted_at=1",
        "UPDATE app.cli_agent_workbench SET pending_handoff_json='{}'",
        "INSERT INTO app.cli_agent_supervision VALUES(app.current_wid(),'*','{\"settings\":{\"transientRetry\":false}}',1)"] {
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        sqlx::query(sql).execute(tx.connection()).await.unwrap();
        assert!(reserve(&mut tx,&c,socket,&new).await.is_err());
    }
    for sql in [
        "INSERT INTO app.cli_turn_wait(wid,session_key,socket,turn) VALUES(app.current_wid(),'d:pi:sample',gen_random_uuid(),3)",
        "INSERT INTO app.cli_board_changes(wid,workbench_id,source,version) VALUES(app.current_wid(),'w','switch:1',1)"
    ] {
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        sqlx::query(sql).execute(tx.connection()).await.unwrap();
        assert!(!tx.cli_eligible(KEY,2).await.unwrap());
        assert!(matches!(reserve(&mut tx,&c,socket,&new).await, Err(CoreError::Conflict)));
        assert_eq!(latest(&mut tx).await.1,"pending");
    }
    for state in ["pending","claimed","uncertain"] {
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        sqlx::query("INSERT INTO app.cli_agent_outbox(wid,id,workbench_id,session_key,seq,client_message_id,request_id,body,delivery,status,created_at,updated_at)
          VALUES(app.current_wid(),'q','w',$1,1,'m','r','x','queue',$2,1,1)").bind(KEY).bind(state).execute(tx.connection()).await.unwrap();
        assert!(!tx.cli_eligible(KEY,2).await.unwrap());
        assert!(reserve(&mut tx,&c,socket,&new).await.is_err());
    }
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    let Reservation::New(op)=reserve(&mut tx,&c,socket,&new).await.unwrap() else {panic!()};
    tx.cli_unsent(&op,Uuid::new_v4(),&c).await.unwrap();
    assert_eq!(latest(&mut tx).await.1,"sent");
    tx.cli_unsent(&op,socket,&c).await.unwrap();
    assert_eq!(latest(&mut tx).await.1,"failed");
    plan(&mut tx,&c,3,"overloaded").await;
    assert_eq!(latest(&mut tx).await.2,1);
    tx.commit().await.unwrap();
 }).await
}

#[tokio::test]
async fn unknown_bot_and_fork_turns_only_refresh_desktop_and_pending_is_deferred() {
    isolated(|db|async move{
    let store=db.store().await;
    let (ctx,_)=workspace(db.wid,1);
    let fence=ctx.claim(&store,&call()).await.unwrap();
    let c=WorkspaceCipher::from_root(&[25;32],None).unwrap();
    db.seed(&store,&ctx,&fence,SEED).await;
    let mut tx=store.write(&ctx,&fence).await.unwrap();
    for (n,actor) in [(1,""),(2,"team:a"),(3,"bot:a"),(4,"core"),(5,"user"),(6,"user")] {
        if !actor.is_empty(){
            sqlx::query("INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
                VALUES(app.current_wid(),$1,'d',$2,'send',$3,'succeeded',$4,$5)")
                .bind(n.to_string()).bind(KEY).bind(json!({"turn":n}).to_string()).bind(actor).bind(i64::from(n)).execute(tx.connection()).await.unwrap();
        }
        if n==5 {
            sqlx::query("UPDATE app.cli_agent_sessions SET derived=true").execute(tx.connection()).await.unwrap();
        }
        let event=json!({"type":"cli.turn","turn":n,"endedAt":n,"reason":"end"});
        tx.cli_event(KEY,&event,&c,"ws","owner").await.unwrap();
        tx.cli_plan_turn(KEY,&event,&c).await.unwrap();
        let at=now_ms()+20000;
        if n<5 {assert_eq!(tx.cli_attention().await.unwrap()["sessions"][0]["turnByBot"],true)}
        if n==6 {
            sqlx::query("UPDATE app.cli_agent_sessions SET derived=false").execute(tx.connection()).await.unwrap();
            sqlx::query("INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
                VALUES(app.current_wid(),'fork','d',$1,'start','{\"forkFrom\":\"parent\"}','succeeded','user',0)").bind(KEY).execute(tx.connection()).await.unwrap();
        }
        assert!(tx.cli_mobile_batch(at,&c).await.unwrap().is_empty());
        let refresh:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_tasks WHERE kind='attention' AND due_at BETWEEN $1::bigint-2000 AND $1)")
            .bind(at).fetch_one(tx.connection()).await.unwrap();
        assert!(refresh);
    }
    sqlx::query("DELETE FROM app.cli_agent_ops WHERE id='fork'").execute(tx.connection()).await.unwrap();
    sqlx::query("UPDATE app.cli_agent_ops SET args_json='{\"turn\":7}' WHERE id='6'").execute(tx.connection()).await.unwrap();
    plan(&mut tx,&c,7,"overloaded").await;
    let at=now_ms()+20000;
    assert!(tx.cli_mobile_batch(at,&c).await.unwrap().is_empty());
    assert!(!tx.cli_mobile_due(at).await.unwrap());
    tx.cli_set("supervision",&json!({"cwd":"/demo","settings":{"transientRetry":false}})).await.unwrap();
    assert_eq!(latest(&mut tx).await.1,"cancelled");
    assert!(tx.cli_mobile_due(at).await.unwrap());
    let batch=tx.cli_mobile_batch(at,&c).await.unwrap();
    assert_eq!(batch.len(),1);
    assert_eq!(batch[0]["error"],"overloaded");
    assert_eq!(batch[0]["mobilePreview"],"overloaded");
    assert!(tx.cli_mobile_batch(at,&c).await.unwrap().is_empty());
    tx.commit().await.unwrap();
 }).await
}

#[tokio::test]
async fn triage_budget_and_cooldown_use_actual_usage() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let task = |id: &str, key: &str| Task {
            attempt: 1,
            source: id.into(),
            kind: "triage".into(),
            key: key.into(),
            input: Value::Null,
            reconcile: false,
        };
        let a = task("a", KEY);
        assert_eq!(tx.cli_book(&a, "m", 1000).await.unwrap(), Booking::Reserved);
        assert_eq!(
            tx.cli_book(&task("b", KEY), "m", 1000).await.unwrap(),
            Booking::Exhausted
        );
        assert_eq!(
            tx.cli_book(&task("c", "other"), "m", 1000).await.unwrap(),
            Booking::Reserved
        );
        assert_eq!(
            tx.cli_book(&task("d", "third"), "m", 1000).await.unwrap(),
            Booking::Exhausted
        );
        tx.cli_finish_triage(
            &a,
            &Ok(json!({"usage":{"inputTokens":100,"outputTokens":10}})),
        )
        .await
        .unwrap();
        assert_eq!(
            tx.cli_book(&task("e", "fourth"), "m", 98891).await.unwrap(),
            Booking::Exhausted
        );
        assert_eq!(
            tx.cli_book(&task("f", "fourth"), "m", 98890).await.unwrap(),
            Booking::Reserved
        );
        tx.commit().await.unwrap();
    })
    .await
}

#[tokio::test]
async fn triage_offline_can_change_answer_but_uncertain_cannot_repeat() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_root(&[26; 32], None).unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let socket = Uuid::new_v4();
        connect(&mut tx, socket).await;
        sqlx::query("INSERT INTO app.cli_agent_supervision_actions(wid,id,session_key,turn,ended_at,kind,attempt,due_at,status,reason,created_at)
            VALUES(app.current_wid(),'card',$1,1,1,'wakeup',1,1,'skipped','triage:card',1)").bind(KEY).execute(tx.connection()).await.unwrap();
        assert!(tx.cli_event(KEY,&json!({"type":"cli.request","id":"card","kind":"question","tool":"nexbot:triage","summary":"choose","questions":[],"expiresAt":now_ms()+10000}),&c,"ws","owner").await.unwrap().is_none());
        sqlx::query("INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,options_json,status,created_at,expires_at)
            VALUES(app.current_wid(),'card',$1,'question','nexbot:triage',$2,$3,'pending',1,$4)")
            .bind(KEY).bind(c.encrypt_json(&json!({"summary":"choose"})).unwrap())
            .bind(c.encrypt_json(&json!({"questions":[]})).unwrap()).bind(now_ms()+60000)
            .execute(tx.connection()).await.unwrap();
        let request = |args| Operation {
            source: "triage_answer:card",
            device: "d",
            actor: "user",
            op: "send",
            args,
            socket,
            via: None,
            timeout: 70000,
        };
        let answer = |text: &str| json!({"ref":"pi:sample","text":text,"_triageDecision":{"id":"card","decision":"allow","answers":{"x":text}}});
        let a = answer("a");
        let b = answer("b");
        let changed = answer("c");
        let Reservation::New(first) = tx.cli_reserve(&request(&a), &c).await.unwrap() else {
            panic!()
        };
        tx.cli_reply(
            "d",
            &json!({"opId":first,"ok":false,"error":{"code":"busy"}}),
            &c,
        )
        .await
        .unwrap();
        assert!(tx.cli_close_triage(&first).await.unwrap().is_none());
        assert_eq!(
            tx.cli_reply_card("d", &first).await.unwrap(),
            Some((KEY.into(), "card".into()))
        );
        let Reservation::New(second) = tx.cli_reserve(&request(&b), &c).await.unwrap() else {
            panic!()
        };
        assert!(matches!(
            tx.cli_receipt_by_op(&first, &c).await,
            Err(CoreError::Cli {
                code: core_wire::public::CliErrorCode::Busy,
                ..
            })
        ));
        tx.cli_reply(
            "d",
            &json!({"opId":second,"ok":false,"error":{"code":"unknown"}}),
            &c,
        )
        .await
        .unwrap();
        assert!(tx.cli_triage_card("card", &c).await.unwrap().is_none());
        assert!(tx.cli_reply_card("d", &second).await.unwrap().is_none());
        tx.cli_recover(true, &c).await.unwrap();
        assert!(matches!(
            tx.cli_reserve(&request(&b), &c).await,
            Err(CoreError::UnknownEffect)
        ));
        assert!(matches!(
            tx.cli_reserve(&request(&changed), &c).await,
            Err(CoreError::Conflict)
        ));
        tx.cli_reply("d",&json!({"opId":second,"ok":true,"result":{"started":true,"turn":2,"delivery":"confirmed"}}),&c).await.unwrap();
        assert_eq!(
            tx.cli_close_triage(&second).await.unwrap(),
            Some((KEY.into(), "card".into()))
        );
        assert!(tx.cli_close_triage(&second).await.unwrap().is_none());
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn translation_replays_completed_parts_and_looks_up_uncertain_parts() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_root(&[27; 32], None).unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut t = Task {
            attempt: 1,
            source: "s".into(),
            key: KEY.into(),
            kind: "translation".into(),
            input: json!({}),
            reconcile: false,
        };
        let TranslationPart::Send(first) = tx
            .cli_translation_part(&t, "first", None, &c)
            .await
            .unwrap()
        else {
            panic!()
        };
        let translated = json!({"text":"译文"});
        tx.cli_translation_result(&t, "first", &first, Some(&translated), &c)
            .await
            .unwrap();
        let TranslationPart::Send(second) = tx
            .cli_translation_part(&t, "second", None, &c)
            .await
            .unwrap()
        else {
            panic!()
        };
        tx.cli_translation_result(&t, "second", &second, None, &c)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let mut retry = store.write(&ctx, &fence).await.unwrap();
        t.attempt += 1;
        assert_eq!(
            retry
                .cli_translation_part(&t, "first", None, &c)
                .await
                .unwrap(),
            TranslationPart::Done(translated)
        );
        let TranslationPart::Send(replacement) = retry
            .cli_translation_part(&t, "second", None, &c)
            .await
            .unwrap()
        else {
            panic!()
        };
        assert_ne!(second, replacement);
        retry.commit().await.unwrap();
        let mut recover = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            recover
                .cli_translation_part(&t, "second", None, &c)
                .await
                .unwrap(),
            TranslationPart::Lookup(replacement.clone())
        );
        t.reconcile = true;
        assert_eq!(
            recover
                .cli_translation_part(&t, "second", None, &c)
                .await
                .unwrap(),
            TranslationPart::Lookup(replacement.clone())
        );
        assert_eq!(
            recover.cli_translation_part(&t, "judge", None, &c).await,
            Err(CoreError::NotFound)
        );
        assert!(
            recover
                .cli_verdict(KEY, "item", "digest")
                .await
                .unwrap()
                .is_none()
        );
        let no_change = json!({"text":"original"});
        recover
            .cli_translation_result(&t, "second", &replacement, Some(&no_change), &c)
            .await
            .unwrap();
        t.reconcile = false;
        assert_eq!(
            recover
                .cli_translation_part(&t, "second", None, &c)
                .await
                .unwrap(),
            TranslationPart::Done(no_change)
        );
        recover.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn external_completions_are_idempotent_and_fenced_by_attempt() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_root(&[33; 32], None).unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.cli_schedule("next_step", KEY, "next", &json!({"endedAt":1}), 0, &c)
            .await
            .unwrap();
        let task = tx
            .cli_take_task("next_step", Some("next"), &c)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            tx.cli_book(&task, "m", 600).await.unwrap(),
            Booking::Reserved
        );
        let old = task;
        sqlx::query("UPDATE app.cli_tasks SET updated_at=0 WHERE wid=app.current_wid() AND kind='next_step' AND source_key='next'")
             .execute(tx.connection()).await.unwrap();
        let task = tx
            .cli_take_task("next_step", Some("next"), &c)
            .await
            .unwrap()
            .unwrap();
        assert!(task.reconcile && task.attempt == old.attempt + 1);
        let judge = Task {
            kind: "triage".into(),
            source: "triage-a".into(),
            key: KEY.into(),
            attempt: 1,
            input: Value::Null,
            reconcile: false,
        };
        assert_eq!(
            tx.cli_book(&judge, "m", 600).await.unwrap(),
            Booking::Reserved
        );
        let part = Task {
            kind: "translation".into(),
            source: "translation-a".into(),
            key: KEY.into(),
            attempt: 1,
            input: Value::Null,
            reconcile: false,
        };
        let TranslationPart::Send(req) =
            tx.cli_translation_part(&part, "a", None, &c).await.unwrap()
        else {
            panic!()
        };
        tx.commit().await.unwrap();
        let reply = Ok(json!({"suggestion":"first","usage":{"inputTokens":40,"outputTokens":10}}));
        let other = Ok(json!({"suggestion":"other","usage":{"inputTokens":10,"outputTokens":5}}));
        for (outcome, different) in [
            (
                Completion::Task(&task, &reply),
                Completion::Task(&task, &other),
            ),
            (
                Completion::Triage(&judge, &reply),
                Completion::Triage(&judge, &other),
            ),
            (
                Completion::Part {
                    task: &part,
                    key: "a",
                    request: &req,
                    response: &reply,
                    accepted: true,
                },
                Completion::Part {
                    task: &part,
                    key: "a",
                    request: &req,
                    response: &other,
                    accepted: true,
                },
            ),
        ] {
            let mut record = CliResult {
                result: outcome,
                cipher: &c,
                id: Uuid::new_v4(),
            };
            let first = store.register_result(&ctx, &fence, &record).await.unwrap();
            assert_eq!(first, record.id);
            record.id = Uuid::new_v4();
            assert_eq!(
                store.register_result(&ctx, &fence, &record).await.unwrap(),
                first
            );
            record.result = different;
            assert_eq!(
                store.register_result(&ctx, &fence, &record).await,
                Err(CoreError::InputMismatch)
            );
        }
        let late = CliResult {
            result: Completion::Task(&old, &other),
            cipher: &c,
            id: Uuid::new_v4(),
        };
        assert_eq!(
            store.register_result(&ctx, &fence, &late).await,
            Err(CoreError::Conflict)
        );
        let mut zero = old;
        zero.attempt = 0;
        let unclaimed = CliResult {
            result: Completion::Task(&zero, &other),
            cipher: &c,
            id: Uuid::new_v4(),
        };
        assert_eq!(
            store.register_result(&ctx, &fence, &unclaimed).await,
            Err(CoreError::Conflict)
        );
        let wrong = CliResult {
            result: Completion::Part {
                task: &part,
                key: "a",
                request: "old",
                response: &other,
                accepted: true,
            },
            cipher: &c,
            id: Uuid::new_v4(),
        };
        assert_eq!(
            store.register_result(&ctx, &fence, &wrong).await,
            Err(CoreError::Conflict)
        );
        let mut read = store.read(&ctx).await.unwrap();
        let State::Done(value) = read.cli_task_state("next_step", "next", &c).await.unwrap() else {
            panic!()
        };
        assert_eq!(value["suggestion"], "first");
        let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.cli_next_step_usage WHERE input_tokens=40 AND output_tokens=10 AND status='succeeded'").fetch_one(read.connection()).await.unwrap();
        assert_eq!(n, 2);
    }
    isolated(run).await
}

#[tokio::test]
async fn uncommitted_user_input_serializes_with_supervisor_admission() {
    isolated(|db| async move{
        let store=db.store().await;
        let (ctx,_)=workspace(db.wid,1);
        let fence=ctx.claim(&store,&call()).await.unwrap();
        let c=WorkspaceCipher::from_root(&[24;32],None).unwrap();
        db.seed(&store,&ctx,&fence,SEED).await;
        let socket=Uuid::new_v4();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        connect(&mut tx,socket).await;
        plan(&mut tx,&c,1,"overloaded").await;
        let id=latest(&mut tx).await.0;
        tx.commit().await.unwrap();
        let mut user=store.write(&ctx,&fence).await.unwrap();
        let mut auto=store.write(&ctx,&fence).await.unwrap();
        // Submit and supervision must coordinate on this board, even without a Hub.
        user.cli_submit(KEY,&json!({"requestId":"human","clientMessageId":"human","text":"user first","delivery":"queue"}),&c).await.unwrap();
        let mut pending=Box::pin(reserve(&mut auto,&c,socket,&id));
        assert!(tokio::time::timeout(Duration::from_millis(50),&mut pending).await.is_err());
        user.commit().await.unwrap();
        assert!(pending.await.is_err());
        drop(auto);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert_eq!(latest(&mut tx).await.1,"pending");
        assert!(!tx.cli_eligible(KEY,1).await.unwrap());
        let dispatch=tx.cli_claim(KEY,socket,Some("rpc"),&c).await.unwrap().unwrap();
        assert_eq!(dispatch.args["text"],"user first");
        tx.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn translation_receipt_backoff_reuses_first_id_then_admits_only_the_next_part() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_root(&[28; 32], None).unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.cli_schedule("translation", KEY, "source", &json!({"itemId":"a"}), 0, &c)
            .await
            .unwrap();
        let mut task = tx
            .cli_take_task("translation", Some("source"), &c)
            .await
            .unwrap()
            .unwrap();
        let TranslationPart::Send(id) = tx
            .cli_translation_part(&task, "first", None, &c)
            .await
            .unwrap()
        else {
            panic!()
        };
        for n in 1..=10 {
            tx.cli_finish(&task, &Err(CoreError::UnknownEffect), &c)
                .await
                .unwrap();
            let (state,due):(String,i64)=sqlx::query_as(
                "SELECT state,due_at FROM app.cli_tasks WHERE wid=app.current_wid() AND kind='translation' AND source_key='source'")
                .fetch_one(tx.connection()).await.unwrap();
            assert_eq!(state, "unknown");
            assert_eq!(due == i64::MAX, n == 10);
            assert!(
                tx.cli_take_task("translation", Some("source"), &c)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                tx.cli_recheck_receipt("translation", "source")
                    .await
                    .unwrap()
            );
            task = tx
                .cli_take_task("translation", Some("source"), &c)
                .await
                .unwrap()
                .unwrap();
            assert!(task.reconcile);
            assert_eq!(
                tx.cli_translation_part(&task, "first", None, &c)
                    .await
                    .unwrap(),
                TranslationPart::Lookup(id.clone())
            );
            assert_eq!(
                tx.cli_translation_part(&task, "second", Some("first"), &c)
                    .await,
                Err(CoreError::NotFound)
            );
        }
        let translated = json!({"text":"first result"});
        tx.cli_translation_result(&task, "first", &id, Some(&translated), &c)
            .await
            .unwrap();
        assert_eq!(
            tx.cli_translation_part(&task, "first", None, &c)
                .await
                .unwrap(),
            TranslationPart::Done(translated)
        );
        task.attempt -= 1;
        assert_eq!(
            tx.cli_translation_part(&task, "second", Some("first"), &c)
                .await,
            Err(CoreError::NotFound)
        );
        task.attempt += 1;
        let TranslationPart::Send(next) = tx
            .cli_translation_part(&task, "second", Some("first"), &c)
            .await
            .unwrap()
        else {
            panic!()
        };
        assert_ne!(id, next);
        assert_eq!(
            tx.cli_translation_part(&task, "second", Some("first"), &c)
                .await
                .unwrap(),
            TranslationPart::Lookup(next.clone())
        );
        tx.cli_translation_result(
            &task,
            "second",
            &next,
            Some(&json!({"text":"second result"})),
            &c,
        )
        .await
        .unwrap();
        tx.cli_schedule(
            "translation",
            KEY,
            "legacy",
            &json!({"generation":"legacy-1"}),
            0,
            &c,
        )
        .await
        .unwrap();
        let mut legacy = tx
            .cli_take_task("translation", Some("legacy"), &c)
            .await
            .unwrap()
            .unwrap();
        legacy.reconcile = true;
        assert_eq!(
            tx.cli_translation_part(&legacy, "absent", None, &c).await,
            Err(CoreError::NotFound)
        );
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

#[tokio::test]
async fn mobile_errors_strip_sensitive_fields_before_truncation_and_keep_supervision_context() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_root(&[29; 32], None).unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        sqlx::query("INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_device_ended_at,turn_reason)
          VALUES(app.current_wid(),$1,'ws','owner','error',1,1,1,'error')").bind(KEY).execute(tx.connection()).await.unwrap();
        let long = "请".repeat(150);
        for (error, private) in [
            ("Bearer synthetic-private-test", true),
            ("api_key=example-1234", true),
            ("https://example.invalid/file?ticket=example", true),
            (
                &format!("{long} https://example.invalid/?x=a&TiCkEt=example"),
                true,
            ),
            (&long, false),
            ("overloaded", false),
        ] {
            sqlx::query("UPDATE app.cli_session_attention SET turn_error=$1 WHERE wid=app.current_wid() AND session_key=$2")
                .bind(error).bind(KEY).execute(tx.connection()).await.unwrap();
            sqlx::query("INSERT INTO app.cli_mobile_pending(wid,session_key,ended_at,due_at,preview) VALUES(app.current_wid(),$1,1,1,$2)")
                .bind(KEY).bind(c.encrypt("stale preview").unwrap()).execute(tx.connection()).await.unwrap();
            let batch = tx.cli_mobile_batch(1, &c).await.unwrap();
            assert_eq!(batch.len(), 1);
            let row = &batch[0];
            assert_eq!(row["phase"], "error");
            assert!(row.get("preview").is_none());
            if private {
                assert!(row.get("error").is_none() && row.get("mobilePreview").is_none());
            } else {
                assert_eq!(row["error"], error);
                assert_eq!(
                    row["mobilePreview"],
                    error.chars().take(140).collect::<String>()
                );
            }
            assert_eq!(
                tx.cli_turn_boundary(KEY, 1).await.unwrap().unwrap()["error"],
                error
            );
        }
        sqlx::query("UPDATE app.cli_session_attention SET phase='done' WHERE wid=app.current_wid() AND session_key=$1")
            .bind(KEY).execute(tx.connection()).await.unwrap();
        sqlx::query("INSERT INTO app.cli_mobile_pending(wid,session_key,ended_at,due_at,preview) VALUES(app.current_wid(),$1,1,1,$2)")
            .bind(KEY).bind(c.encrypt("https://example.invalid/?t=1&ticket=legacy").unwrap()).execute(tx.connection()).await.unwrap();
        let batch = tx.cli_mobile_batch(1, &c).await.unwrap();
        assert!(batch[0].get("mobilePreview").is_none());
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

#[tokio::test]
async fn supervision_skips_stopped_and_handoff_workers_but_keeps_failed_worker() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_root(&[30; 32], None).unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        connect(&mut tx, socket).await;
        tx.cli_set("supervision", &json!({"settings": {"usageLimit": true}}))
            .await
            .unwrap();

        // Seed a team run and a failed (quota-exhausted) worker bound to KEY, NOT handed off.
        sqlx::query(
            "INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,cwd,title,limits_json,status,created_at,updated_at)
             VALUES(app.current_wid(),'run-sup','d:pi:lead','d','/demo','sup','{}','active',1,1)",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,cwd,permissions,status,session_key,created_at,updated_at)
             VALUES(app.current_wid(),'w-sup','run-sup','pi-1','pi','d','/demo','full','failed',$1,1,1)",
        )
        .bind(KEY)
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,launch_json,status,created_at,updated_at)
             VALUES(app.current_wid(),'t-sup','run-sup','w-sup','task','spec','{}','failed',1,1)",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,status,created_at,updated_at,settled_at)
             VALUES(app.current_wid(),'d-sup','t-sup','w-sup','failed',1,1,1)",
        )
        .execute(tx.connection())
        .await
        .unwrap();

        // 1) Failed (quota exhausted) & NOT handed off -> supervision MUST still plan and run!
        plan(&mut tx, &c, 1, "usage limit reached, resets in 1 hour").await;
        let (aid1, st1, _) = latest(&mut tx).await;
        assert_eq!(st1, "pending", "failed non-handed-off worker must still schedule supervision");
        assert!(tx.cli_eligible(KEY, 1).await.unwrap(), "failed non-handed-off worker must stay eligible");
        reserve(&mut tx, &c, socket, &aid1).await.unwrap();
        assert_eq!(latest(&mut tx).await.1, "sent");

        // Mark op finished so session isn't busy, then schedule another pending action.
        sqlx::query("UPDATE app.cli_agent_ops SET status='succeeded' WHERE session_key=$1")
            .bind(KEY)
            .execute(tx.connection())
            .await
            .unwrap();
        plan(&mut tx, &c, 2, "overloaded").await;
        let (aid2, st2, _) = latest(&mut tx).await;
        assert_eq!(st2, "pending");

        // 2) Explicitly stopping the worker must cancel pending supervision, make it ineligible,
        //    and prevent plan_supervision from creating new actions.
        tx.commit().await.unwrap();
        let owner_ctx = crate::domains::teams::tests::test_context(
            db.wid,
            core_domain::access::Principal::User("local-owner".into()),
        )
        .await;
        let mut stop_tx = store.write(&owner_ctx, &fence).await.unwrap();
        stop_tx
            .team_control(
                &c,
                &core_domain::domains::teams::Snapshot::default(),
                "run-sup",
                "pi-1",
                "stop",
                &json!({}),
            )
            .await
            .unwrap();
        stop_tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let st2_after: String = sqlx::query_scalar(
            "SELECT status FROM app.cli_agent_supervision_actions WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(&aid2)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(st2_after, "cancelled", "stopping worker must cancel pending supervision");
        assert!(!tx.cli_eligible(KEY, 2).await.unwrap(), "stopped worker must be ineligible");
        assert!(matches!(
            reserve(&mut tx, &c, socket, &aid2).await,
            Err(CoreError::Conflict)
        ));
        let before_cnt: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_agent_supervision_actions WHERE wid=app.current_wid() AND session_key=$1",
        )
        .bind(KEY)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        plan(&mut tx, &c, 3, "overloaded").await;
        let after_cnt: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_agent_supervision_actions WHERE wid=app.current_wid() AND session_key=$1",
        )
        .bind(KEY)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(before_cnt, after_cnt, "stopped worker must not plan new supervision");

        // 3) Reset worker to failed + schedule pending supervision, then mark in-progress handoff
        //    (requested/stopping) and review_replaced_by -> ineligible & no new plan.
        sqlx::query(
            "UPDATE app.cli_team_workers SET status='failed',review_replaced_by=NULL WHERE wid=app.current_wid() AND id='w-sup'",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,cwd,permissions,status,created_at,updated_at)
             VALUES(app.current_wid(),'w-new','run-sup','pi-2','pi','d','/demo','full','starting',2,2)",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        plan(&mut tx, &c, 4, "overloaded").await;
        let (aid4, st4, _) = latest(&mut tx).await;
        assert_eq!(st4, "pending");

        // In-flight handoff (status='stopping') without even setting status='stopped' or review_replaced_by yet:
        sqlx::query(
            "INSERT INTO app.cli_team_handoffs(wid,request_id,run_id,old_worker_id,new_worker_id,status,engine,created_at,updated_at)
             VALUES(app.current_wid(),'ho-sup','run-sup','w-sup','w-new','stopping','pi',2,2)",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        assert!(!tx.cli_eligible(KEY, 4).await.unwrap(), "stopping handoff must be ineligible");
        assert!(matches!(
            reserve(&mut tx, &c, socket, &aid4).await,
            Err(CoreError::Conflict)
        ));
        let before_ho: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_agent_supervision_actions WHERE wid=app.current_wid() AND session_key=$1",
        )
        .bind(KEY)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        plan(&mut tx, &c, 5, "overloaded").await;
        let after_ho: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_agent_supervision_actions WHERE wid=app.current_wid() AND session_key=$1",
        )
        .bind(KEY)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(before_ho, after_ho, "stopping handoff must not plan new supervision");

        // Handed-off worker (handoff='done', review_replaced_by='w-new'):
        sqlx::query(
            "UPDATE app.cli_team_handoffs SET status='done' WHERE wid=app.current_wid() AND request_id='ho-sup'",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "UPDATE app.cli_team_workers SET review_replaced_by='w-new' WHERE wid=app.current_wid() AND id='w-sup'",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        assert!(!tx.cli_eligible(KEY, 5).await.unwrap(), "handed-off worker must be ineligible");

        // 4) Initiating a real handoff via team_control cancels pending supervision immediately.
        sqlx::query(
            "DELETE FROM app.cli_team_handoffs WHERE wid=app.current_wid() AND request_id='ho-sup'",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "UPDATE app.cli_team_workers SET status='failed',review_replaced_by=NULL WHERE wid=app.current_wid() AND id='w-sup'",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        plan(&mut tx, &c, 6, "overloaded").await;
        let (aid6, st6, _) = latest(&mut tx).await;
        assert_eq!(st6, "pending");
        tx.commit().await.unwrap();

        let mut ho_tx = store.write(&owner_ctx, &fence).await.unwrap();
        let ho_facts = core_domain::domains::teams::Snapshot {
            device: "d".into(),
            key: "d:pi:lead".into(),
            cwd: "/demo".into(),
            synced: true,
            devices: vec![json!({"id": "d", "online": true, "syncing": false, "engines": ["pi", "codex"]})],
            ..Default::default()
        };
        ho_tx
            .team_control(
                &c,
                &ho_facts,
                "run-sup",
                "pi-1",
                "handoff",
                &json!({"requestId": "ho-cancel-sup", "engine": "codex"}),
            )
            .await
            .unwrap();
        ho_tx.commit().await.unwrap();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let st6_after: String = sqlx::query_scalar(
            "SELECT status FROM app.cli_agent_supervision_actions WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(&aid6)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(st6_after, "cancelled", "starting handoff must cancel pending supervision");
        assert!(!tx.cli_eligible(KEY, 6).await.unwrap());

        tx.commit().await.unwrap();
    })
    .await
}
