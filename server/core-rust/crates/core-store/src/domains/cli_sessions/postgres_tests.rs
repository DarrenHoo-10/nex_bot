use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};

const SYNC_HEAD: &str = "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())";

pub(super) async fn connect(tx: &mut PgWrite, socket: Uuid) {
    sqlx::query("INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
        VALUES(app.current_wid(),'d','ws','owner','test','linux','1','bound','[]',1,1,$1)
        ON CONFLICT(wid,id) DO UPDATE SET connection=excluded.connection")
        .bind(socket).execute(tx.connection()).await.unwrap();
    tx.cli_link("d", socket).await.unwrap();
}

#[tokio::test]
async fn migrations_and_restart_preserve_claims_and_only_reconcile_inflight_effects() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let installed:Vec<i64>=sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success AND version BETWEEN 730 AND 769 ORDER BY version").fetch_all(&db.admin).await.unwrap();
        assert!(installed.starts_with(&[730, 731, 732, 733]));
        let cipher = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        let old_socket = Uuid::new_v4();
        let key = "d:pi:sample";
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        connect(&mut tx, old_socket).await;
        tx.cli_directory("d",&json!({"full":true,"seq":1,"removes":[],"upserts":[{"engine":"pi","nativeId":"sample","cwd":"/demo","configDir":"","state":"idle","title":"sample","lastActivityAt":1000}]})).await.unwrap();
        for id in ["first", "second"] {
            tx.cli_submit(
                key,
                &json!({"requestId":id,"clientMessageId":id,"delivery":"queue","text":id}),
                &cipher,
            )
            .await
            .unwrap();
        }
        let dispatched = tx
            .cli_claim(key, old_socket, Some("rpc"), &cipher)
            .await
            .unwrap()
            .unwrap();
        let stable = "summary/request";
        tx.cli_schedule(
            "summary",
            key,
            stable,
            &json!({"input":"synthetic"}),
            0,
            &cipher,
        )
        .await
        .unwrap();
        let claimed = tx
            .cli_take_task("summary", None, &cipher)
            .await
            .unwrap()
            .unwrap();
        assert!(!claimed.reconcile);
        tx.commit().await.unwrap();
        // Lose the socket and the process between dispatch and receipt. Expire the
        // lease in the isolated database so the replacement obtains a different boot.
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE boot IS NOT NULL").execute(&db.admin).await.unwrap();
        let fresh = db.fresh_store().await;
        let next = ctx.claim(&fresh, &call()).await.unwrap();
        assert_ne!(next.owner_boot(), fence.owner_boot());
        assert!(store.write(&ctx, &fence).await.is_err());
        let socket = Uuid::new_v4();
        let mut tx = fresh.write(&ctx, &next).await.unwrap();
        sqlx::query(
            "UPDATE app.cli_tasks SET updated_at=0 WHERE wid=app.current_wid() AND source_key=$1",
        )
        .bind(stable)
        .execute(tx.connection())
        .await
        .unwrap();
        tx.cli_recover(true, &cipher).await.unwrap();
        connect(&mut tx, socket).await;
        assert!(tx.cli_connected("d", old_socket).await.is_err());
        let pending = tx.cli_unknown("d", &sync::Round::default()).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].1, dispatched.id);
        assert!(
            tx.cli_claim(key, socket, Some("rpc"), &cipher)
                .await
                .unwrap()
                .is_none()
        );
        let task = tx
            .cli_take_task("summary", None, &cipher)
            .await
            .unwrap()
            .unwrap();
        assert!(task.reconcile);
        assert_eq!(task.source, stable);
        assert_eq!(task.input, claimed.input);
        assert!(
            tx.cli_take_task("summary", None, &cipher)
                .await
                .unwrap()
                .is_none()
        );
        let reply = json!({"opId":dispatched.id,"ok":true,"result":{"started":true,"turn":1}});
        assert!(tx.cli_reply("d", &reply, &cipher).await.unwrap());
        let queue = tx.cli_queue(key, &cipher).await.unwrap();
        assert_eq!(queue["paused"], true);
        assert_eq!(queue["entries"].as_array().unwrap().len(), 1);
        assert_eq!(queue["entries"][0]["status"], "pending");
        assert_eq!(
            tx.cli_send_receipt(key, "first", "first").await.unwrap()["status"],
            "confirmed"
        );
        assert!(
            tx.cli_claim(key, socket, None, &cipher)
                .await
                .unwrap()
                .is_none()
        );
        tx.cli_edit("queue/resume", &json!({"key":key}), &cipher)
            .await
            .unwrap();
        let second = tx
            .cli_claim(key, socket, None, &cipher)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.args["clientMessageId"], "second");
        assert_ne!(second.id, dispatched.id);
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

fn indexed(plan: Vec<String>, table: &str, index: &str) {
    let plan = plan.join("\n");
    eprintln!("D25 plan for {table} (10000 rows)\n{plan}");
    assert!(!plan.contains(&format!("Seq Scan on {table}")), "{plan}");
    assert!(plan.contains(index), "{plan}");
}

#[tokio::test]
async fn archived_unverifiable_input_keeps_its_receipt_and_paused_queue_visibility() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,SYNC_HEAD).await;
        db.seed(&store,&ctx,&fence,"
        INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
        VALUES(app.current_wid(),'d:pi:n','d','pi','n','','/demo','idle',1,1,1);
        INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,created_at,updated_at)
        VALUES(app.current_wid(),'wb','d:pi:n','d',1,1);
        INSERT INTO app.cli_agent_queue_state(wid,workbench_id,session_key,updated_at,next_seq)
        VALUES(app.current_wid(),'wb','d:pi:n',1,3);
        INSERT INTO app.cli_agent_outbox(wid,id,workbench_id,session_key,seq,client_message_id,request_id,body,delivery,status,op_id,created_at,updated_at)
        VALUES(app.current_wid(),'old','wb','d:pi:n',1,'one','req','opaque','send','uncertain','missing',1,1),
              (app.current_wid(),'proof','wb','d:pi:n',2,'two','req2','opaque','send','uncertain','pending',2,2);
        INSERT INTO app.cli_input_proofs(wid,entry_id,session_key,previous_ids)
        VALUES(app.current_wid(),'proof','d:pi:n','{}');").await;
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        let live: Vec<Value> = sqlx::query_scalar(queue::LIVE_ENTRIES).bind("wb")
            .fetch_all(tx.connection()).await.unwrap();
        assert_eq!(live.len(),1);
        assert_eq!(live[0]["id"],"proof");
        sqlx::query("UPDATE app.cli_agent_queue_state SET paused=1 WHERE workbench_id='wb'")
            .execute(tx.connection()).await.unwrap();
        let paused: Vec<Value> = sqlx::query_scalar(queue::LIVE_ENTRIES).bind("wb")
            .fetch_all(tx.connection()).await.unwrap();
        assert_eq!(paused.len(),2);
        assert_eq!(paused[0]["status"],"uncertain");
        assert_eq!(paused[0]["op_id"],"missing");
    }).await;
}

#[tokio::test]
async fn plans_bound_history_resync_and_live_queue_on_ten_thousand_rows() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        db.seed(&store,&ctx,&f,"
 INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
 VALUES(app.current_wid(),'d:pi:n','d','pi','n','','/demo','idle',1,1,1);
 INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,created_at,updated_at)
 VALUES(app.current_wid(),'wb','d:pi:n','d',1,1);
 INSERT INTO app.cli_agent_queue_state(wid,workbench_id,session_key,updated_at,next_seq)
 VALUES(app.current_wid(),'wb','d:pi:n',1,10001);").await;
        let socket = Uuid::new_v4();
        let mut initial = store.write(&ctx, &f).await.unwrap();
        connect(&mut initial, socket).await;
        sqlx::query("UPDATE app.cli_agent_sessions SET live_in='background' WHERE wid=app.current_wid() AND key='d:pi:n'").execute(initial.connection()).await.unwrap();
        initial.commit().await.unwrap();
        let c = WorkspaceCipher::from_root(&[19; 32], None).unwrap();
        let body = c.encrypt_json(&json!({"text":"test"})).unwrap();
        // Mix devices so an index on status and time alone would have to skip
        // unrelated receipts. Most outbox rows have left the active queue.
        for start in (1_i64..=10000).step_by(250) {
            if start % 1000 == 1 {
                store.renew_current().await.unwrap()
            }
            let mut tx = store.write(&ctx, &f).await.unwrap();
            // Populate the join targets as well as the outbox. One thousand
            // workbenches share the requested device, only one has a ready head.
            let end = (start + 249).min(9999);
            sqlx::query("INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
                SELECT app.current_wid(),CASE WHEN n<1000 THEN 'd' ELSE 'other' END||':pi:'||n,CASE WHEN n<1000 THEN 'd' ELSE 'other' END,
                'pi',n::text,'','/demo','idle',1,1,1 FROM generate_series($1::bigint,$2::bigint)n")
                .bind(start).bind(end).execute(tx.connection()).await.unwrap();
            sqlx::query("INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,created_at,updated_at)
                SELECT app.current_wid(),'w'||n,CASE WHEN n<1000 THEN 'd' ELSE 'other' END||':pi:'||n,
                CASE WHEN n<1000 THEN 'd' ELSE 'other' END,1,1 FROM generate_series($1::bigint,$2::bigint)n")
                .bind(start).bind(end).execute(tx.connection()).await.unwrap();
            sqlx::query("INSERT INTO app.cli_agent_queue_state(wid,workbench_id,session_key,paused,updated_at)
                SELECT app.current_wid(),'w'||n,CASE WHEN n<1000 THEN 'd' ELSE 'other' END||':pi:'||n,n%2,1
                FROM generate_series($1::bigint,$2::bigint)n")
                .bind(start).bind(end).execute(tx.connection()).await.unwrap();
            sqlx::query("INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
 SELECT app.current_wid(),n::text,CASE WHEN n%100<10 THEN 'd' ELSE 'other-'||(n%100)::text END,
 'd:pi:n',CASE WHEN n=1 THEN 'start' ELSE 'send' END,'{}',CASE WHEN n%10=0 THEN 'unknown' ELSE 'succeeded' END,'test',n
 FROM generate_series($1::bigint,$2::bigint) n").bind(start).bind(start+249).execute(tx.connection()).await.unwrap();
            sqlx::query(
                "INSERT INTO app.cli_agent_items(wid,session_key,item_id,ts,seq,body)
 SELECT app.current_wid(),'d:pi:n',n::text,n,n,$3 FROM generate_series($1::bigint,$2::bigint) n",
            )
            .bind(start)
            .bind(start + 249)
            .bind(&body)
            .execute(tx.connection())
            .await
            .unwrap();
            sqlx::query("INSERT INTO app.cli_agent_outbox(wid,id,workbench_id,session_key,seq,client_message_id,request_id,body,delivery,status,created_at,updated_at)
 SELECT app.current_wid(),n::text,'wb','d:pi:n',n,n::text,n::text,$3,'queue',CASE WHEN n>9990 THEN 'pending' ELSE 'confirmed' END,n,n FROM generate_series($1::bigint,$2::bigint) n")
 .bind(start).bind(start+249).bind(&body).execute(tx.connection()).await.unwrap();
            tx.commit().await.unwrap();
        }
        db.seed(&store,&ctx,&f,"INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,turn_device_ended_at)
            VALUES(app.current_wid(),'d:pi:2','ws','owner',9)").await;
        for name in [
            "cli_agent_items",
            "cli_agent_ops",
            "cli_agent_outbox",
            "cli_agent_workbench",
            "cli_agent_sessions",
            "cli_agent_queue_state",
        ] {
            sqlx::query(&format!("ANALYZE app.{name}"))
                .execute(&db.admin)
                .await
                .unwrap();
        }
        let mut read = store.read(&ctx).await.unwrap();
        let explain =
            |sql: &str| format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) {sql}");
        let plan = sqlx::query_scalar(&explain(UNKNOWN_PAGE))
            .bind("d")
            .bind(1000_i64)
            .bind("1000")
            .fetch_all(read.connection())
            .await
            .unwrap();
        indexed(plan, "cli_agent_ops", "cli_resync");
        let plan = sqlx::query_scalar(&explain(nex::SESSION_QUERY))
            .bind("d:pi:n")
            .bind("d")
            .bind(socket)
            .fetch_all(read.connection())
            .await
            .unwrap();
        indexed(plan, "cli_agent_ops", "cli_managed_start");
        let plan = sqlx::query_scalar(&explain(HISTORY_PAGE))
            .bind("d:pi:n")
            .bind("1000")
            .fetch_all(read.connection())
            .await
            .unwrap();
        indexed(plan, "cli_agent_items", "cli_items_order");
        let plan = sqlx::query_scalar(&explain(queue::LIVE_ENTRIES))
            .bind("wb")
            .fetch_all(read.connection())
            .await
            .unwrap();
        indexed(plan, "cli_agent_outbox", "cli_live_entries");
        let plan = sqlx::query_scalar(&explain(queue::READY_HEADS))
            .bind(["d".to_owned()].as_slice())
            .bind(now_ms())
            .fetch_all(read.connection())
            .await
            .unwrap();
        for table in [
            "cli_agent_workbench",
            "cli_agent_sessions",
            "cli_agent_queue_state",
            "cli_agent_outbox",
        ] {
            assert!(
                !plan
                    .iter()
                    .any(|s: &String| s.contains(&format!("Seq Scan on {table}"))),
                "{plan:#?}"
            );
        }
        indexed(plan, "cli_agent_outbox", "cli_pending_heads");
        let plan=sqlx::query_scalar(&explain("SELECT paused FROM app.cli_agent_queue_state WHERE wid=app.current_wid() AND session_key=$1"))
            .bind("d:pi:2").fetch_all(read.connection()).await.unwrap();
        indexed(plan, "cli_agent_queue_state", "cli_queue_state_session");
        let plan = sqlx::query_scalar(&explain(tasks::ELIGIBLE))
            .bind("d:pi:2")
            .bind(9i64)
            .fetch_all(read.connection())
            .await
            .unwrap();
        indexed(plan, "cli_agent_queue_state", "cli_queue_state_session");
        assert!(read.cli_eligible("d:pi:2", 9).await.unwrap());
        let page = read
            .cli_page("d:pi:n", Some("1000"), false, &c)
            .await
            .unwrap();
        assert_eq!(page["items"].as_array().unwrap().len(), 40);
        assert_eq!(page["more"], true);
        let queue = read.cli_queue("wb", &c).await.unwrap();
        assert_eq!(queue["entries"].as_array().unwrap().len(), 10);
        assert_eq!(read.cli_heads(&["d".to_owned()]).await.unwrap(), ["d:pi:n"]);
    }
    isolated(run).await
}

#[tokio::test]
async fn media_grants_are_single_use_and_sweep_skips_published_files() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[19; 32], None).unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let expires = now_ms() + 600000;
        tx.cli_stage_upload("object", expires).await.unwrap();
        tx.cli_claim_upload("object", expires, true).await.unwrap();
        assert_eq!(
            tx.cli_claim_upload("object", expires, true).await,
            Err(CoreError::Conflict)
        );
        assert_eq!(
            tx.cli_claim_upload("object", 0, true).await,
            Err(CoreError::Invalid)
        );
        for id in ["published", "orphan"] {
            tx.cli_save_image(&Image {
                id: id.into(),
                device: "d".into(),
                origin: "https://example.invalid".into(),
                mime: "image/png".into(),
                size: 3,
                ciphertext: c.encrypt("YWJj").unwrap(),
                object: None,
                digest: None,
            })
            .await
            .unwrap();
        }
        assert_eq!(
            tx.cli_publish_image("published", "other").await,
            Err(CoreError::Invalid)
        );
        tx.cli_publish_image("published", "d").await.unwrap();
        sqlx::query("UPDATE app.cli_agent_images SET created_at=0 WHERE wid=app.current_wid()")
            .execute(tx.connection())
            .await
            .unwrap();
        assert!(!tx.cli_clean_images().await.unwrap());
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(read.cli_image("published").await.unwrap().size, 3);
        assert!(matches!(
            read.cli_image("orphan").await,
            Err(CoreError::NotFound)
        ));
    })
    .await;
}

#[tokio::test]
async fn old_note_revision_and_summary_receipts_cannot_replace_newer_state() {
    isolated(|db|async move{
 let store=db.store().await;
 let (ctx,_)=workspace(db.wid,1);
 let f=ctx.claim(&store,&call()).await.unwrap();
 db.seed(&store,&ctx,&f,SYNC_HEAD).await;
 let c=WorkspaceCipher::from_root(&[42;32],None).unwrap();
 let mut tx=store.write(&ctx,&f).await.unwrap();
 let key="d:pi:sample";
 tx.cli_directory("d",&json!({"full":true,"seq":1,"removes":[],"upserts":[{"engine":"pi","nativeId":"sample","cwd":"/demo","configDir":"","state":"idle","title":"sample","lastActivityAt":1}]})).await.unwrap();
 let create=json!({"id":"n","message":"m","body":"note","quote":"quote","key":key});
 let saved=tx.cli_note("notes",&create,&c).await.unwrap();
 assert_eq!(tx.cli_note("notes",&create,&c).await.unwrap(),saved);
 let edit=json!({"id":"n","expectedVersion":1,"body":"revised"});
 tx.cli_note("notes/update",&edit,&c).await.unwrap();
 assert_eq!(tx.cli_note("notes/delete",&edit,&c).await,Err(CoreError::Conflict));
 let notes=tx.cli_notes(key,&c).await.unwrap();
 assert_eq!(notes["notes"][0]["body"],"revised");
 sqlx::query("UPDATE app.cli_agent_notes SET content='invalid' WHERE wid=app.current_wid() AND id='n'").execute(tx.connection()).await.unwrap();
 assert!(tx.cli_note("notes/update",&json!({"id":"n","expectedVersion":2,"body":"lost"}),&c).await.is_err());
 let stored:(i64,String)=sqlx::query_as("SELECT version,content FROM app.cli_agent_notes WHERE wid=app.current_wid() AND id='n'").fetch_one(tx.connection()).await.unwrap();
 assert_eq!(stored,(2,"invalid".into()));
 let selection=json!({"version":0,"selection":{"connectionId":"test","model":"fixture"}});
 tx.cli_set("summary-settings",&selection).await.unwrap();
 let settings=tx.cli_settings("summary-settings").await.unwrap();
 assert_eq!(settings["version"],1);
 assert_eq!(tx.cli_set("summary-settings",&selection).await,Err(CoreError::Conflict));
 let now=now_ms();
 tx.cli_event(key,&json!({"type":"cli.turns","deviceNow":now,"turns":[{"turnId":"turn","startedAt":now-500,"endedAt":now-100,"outcome":"end","prompt":"sample","reply":"sample","events":[]}]}),&c,"ws","owner").await.unwrap();
 tx.cli_plan_summary(key,&settings,&c).await.unwrap();
 let task=tx.cli_take_task("summary",None,&c).await.unwrap().unwrap();
 assert_eq!(task.input["turns"][0]["turnId"],"turn");
 tx.cli_set("summary-settings",&json!({"version":1,"selection":null})).await.unwrap();
 tx.cli_finish(&task,&Ok(json!({"goal":"obsolete"})),&c).await.unwrap();
 assert_eq!(tx.cli_summary(key,&c).await.unwrap(),json!({}));
 tx.commit().await.unwrap();
 }).await;
}

#[tokio::test]
async fn codex_steer_matches_legacy_sqlite_on_late_settlement() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        connect(&mut tx, socket).await;
        let cases: Value =
            serde_json::from_str(include_str!("../../../../../fixtures/D25/recovery.json"))
                .unwrap();
        for (i, case) in cases["outcomes"].as_array().unwrap().iter().enumerate() {
            let key = format!("d:codex:x{i}");
            tx.cli_directory("d",&json!({"full":false,"seq":1,"removes":[],"upserts":[{"engine":"codex","nativeId":format!("x{i}"),"cwd":"/demo","configDir":"","state":"running","title":"sample","lastActivityAt":1000}]})).await.unwrap();
            let req = format!("team-steer:m{i}");
            let a = "team:r:worker";
            let entry=tx.cli_submit(&key,&json!({"requestId":req,"actor":a,"clientMessageId":req,"text":"sample","delivery":"steer"}),&c).await.unwrap();
            let id = entry["messageId"].as_str().unwrap();
            assert!(
                tx.cli_claim(&key, socket, None, &c)
                    .await
                    .unwrap()
                    .is_none()
            );
            let op = tx
                .cli_claim_for(&key, socket, Some("terminal"), &c, Some(id))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(op.op, "steer");
            let next = format!("next{i}");
            tx.cli_submit(&key,&json!({"requestId":next,"clientMessageId":next,"text":"follow up","delivery":"queue"}),&c).await.unwrap();
            sqlx::query("UPDATE app.cli_op_receipts SET deadline=0 WHERE wid=app.current_wid() AND op_id=$1").bind(&op.id).execute(tx.connection()).await.unwrap();
            assert!(!tx.cli_recover(false, &c).await.unwrap());
            let reply = json!({"opId":op.id,"ok":true,"result":{"accepted":false}});
            assert!(tx.cli_reply("d", &reply, &c).await.unwrap());
            let reply = json!({"opId":op.id,"ok":false,"error":{"code":"unknown"}});
            assert!(tx.cli_reply("d", &reply, &c).await.unwrap());
            assert_eq!(tx.cli_op_status(&op.id).await.unwrap().unwrap(), "unknown");
            let v = tx.cli_team_receipt(&key, &req, a, &c).await.unwrap();
            assert_eq!(v["version"], 3);
            assert_eq!(v["uncertain"], true);
            assert!(v.get("proof").is_none());
            assert!(
                tx.cli_team_receipt(&key, &req, "team:b:worker", &c)
                    .await
                    .is_err()
            );
            assert!(!tx.cli_confirm_items(&key,&[json!({"id":"dupe","kind":"user","text":"sample","ts":now_ms(),"clientMessageId":req})],&c).await.unwrap());
            sqlx::query("UPDATE app.cli_agent_queue_state SET paused=1,pause_reason=$2 WHERE wid=app.current_wid() AND session_key=$1").bind(&key).bind(case["pause"].as_str().unwrap()).execute(tx.connection()).await.unwrap();
            let input = json!({"sessionKey":key,"requestId":req,"outboxId":id,"expectedVersion":3,"outcome":case["outcome"]});
            assert!(tx.cli_settle_steer(&input, &c).await.unwrap());
            assert!(!tx.cli_settle_steer(&input, &c).await.unwrap());
            let late =
                json!({"opId":op.id,"ok":true,"result":{"accepted":true,"delivery":"confirmed"}});
            assert!(tx.cli_reply("d", &late, &c).await.unwrap());
            let actual:Value=sqlx::query_scalar("SELECT to_jsonb(o)||to_jsonb(q) FROM app.cli_agent_outbox o JOIN app.cli_agent_queue_state q USING(wid,workbench_id) WHERE o.wid=app.current_wid() AND o.id=$1").bind(id).fetch_one(tx.connection()).await.unwrap();
            for k in ["paused", "pause_reason", "status", "version", "error_code"] {
                assert_eq!(actual[k], case[k], "{case} {k}")
            }
        }
        tx.commit().await.unwrap();
    }
    isolated(run).await
}
#[tokio::test]
async fn workbench_follows_native_titles_and_recovers_only_untouched_codex_placeholders() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let cipher = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        connect(&mut tx, Uuid::new_v4()).await;
        let key = "d:codex:sample-1234abcd";
        let placeholder = "NexAgent 新会话 · 1234abcd";
        let directory = |title: &str, seq: i64| {
            json!({"full":true,"seq":seq,"removes":[],"upserts":[{
                "engine":"codex","nativeId":"sample-1234abcd","cwd":"/demo","configDir":"",
                "state":"idle","title":title,"lastActivityAt":1000
            }]})
        };
        tx.cli_directory("d", &directory(placeholder, 1))
            .await
            .unwrap();
        let id = tx.cli_board_id(key).await.unwrap();
        assert_eq!(tx.cli_view(&id).await.unwrap()["title"], "");
        tx.cli_directory("d", &directory("First prompt", 2))
            .await
            .unwrap();
        assert_eq!(
            tx.cli_list(Some(key)).await.unwrap()[0]["title"],
            "First prompt"
        );
        assert_eq!(tx.cli_view(&id).await.unwrap()["title"], "");

        // Simulate an old root, first with an unrelated suffix, then the exact generated name.
        for title in ["NexAgent 新会话 · 00000000", placeholder] {
            sqlx::query(
                "UPDATE app.cli_agent_workbench SET title=$2 WHERE wid=app.current_wid() AND id=$1",
            )
            .bind(&id)
            .bind(title)
            .execute(tx.connection())
            .await
            .unwrap();
            tx.cli_recover(true, &cipher).await.unwrap();
            let expected = if title == placeholder { "" } else { title };
            assert_eq!(tx.cli_view(&id).await.unwrap()["title"], expected);
        }
        tx.cli_recover(true, &cipher).await.unwrap();
        assert_eq!(tx.cli_view(&id).await.unwrap()["version"], 2);
        tx.cli_mark(
            "sessions/rename",
            &json!({"key":key,"title":placeholder,"expectedVersion":2}),
        )
        .await
        .unwrap();
        tx.cli_recover(true, &cipher).await.unwrap();
        assert_eq!(tx.cli_board().await.unwrap()[0]["title"], placeholder);
        tx.commit().await.unwrap();
    }
    isolated(run).await
}

#[tokio::test]
async fn boot_does_not_replay_or_retire_a_spoofed_steer_and_deduplicates_turn_failures() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        connect(&mut tx, socket).await;
        let key = "d:codex:one";
        tx.cli_directory("d",&json!({"full":true,"seq":1,"removes":[],"upserts":[{"engine":"codex","nativeId":"one","cwd":"/demo","configDir":"","state":"idle","title":"sample","lastActivityAt":1000}]})).await.unwrap();
        for (id, actor) in [
            ("team-steer:real", "team:run:worker"),
            ("team-steer:fake", "user"),
        ] {
            tx.cli_submit(key,&json!({"requestId":id,"clientMessageId":id,"actor":actor,"delivery":"steer","text":"text"}),&c).await.unwrap();
        }
        assert!(tx.cli_boot_page("", &c).await.unwrap().is_none());
        assert_eq!(
            tx.cli_send_receipt(key, "team-steer:real", "team-steer:real")
                .await
                .unwrap()["status"],
            "withdrawn"
        );
        assert_eq!(
            tx.cli_queue(key, &c).await.unwrap()["entries"][0]["clientMessageId"],
            "team-steer:fake"
        );
        let v = json!({"type":"cli.turn","endedAt":1000,"turn":1,"reason":"error","error":"startup failed"});
        assert!(tx.cli_accept_end(key, &v).await.unwrap());
        tx.cli_event(key, &v, &c, "ws", "owner").await.unwrap();
        connect(&mut tx, Uuid::new_v4()).await;
        assert!(!tx.cli_accept_end(key, &v).await.unwrap());
        let error:String=sqlx::query_scalar("SELECT turn_error FROM app.cli_session_attention WHERE wid=app.current_wid() AND session_key=$1").bind(key).fetch_one(tx.connection()).await.unwrap();
        assert_eq!(error, "startup failed");
        tx.commit().await.unwrap();
    }
    isolated(run).await
}

#[tokio::test]
async fn waiting_matches_old_dispatch_frames_and_interrupt_does_not_bypass_cards() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        connect(&mut tx, socket).await;
        let key = "d:claude:x";
        let data: Value =
            serde_json::from_str(include_str!("../../../../../fixtures/D25/waiting.json")).unwrap();
        let mut card = json!({"type":"cli.request","kind":"question","tool":"AskUserQuestion","summary":"question","id":"q","expiresAt":now_ms()+60000});
        for (i, seq) in data["sequences"].as_array().unwrap().iter().enumerate() {
            tx.cli_directory("d",&json!({"full":true,"seq":1,"removes":[],"upserts":[{"engine":"claude","nativeId":"x","cwd":"/demo","configDir":"","state":if i==2{"running"}else{"waiting"},"title":"sample","lastActivityAt":1000,"liveIn":"nexbot","terminal":"term"}]})).await.unwrap();
            if i == 0 {
                tx.cli_event(key, &card, &c, "ws", "owner").await.unwrap();
            }
            let client = format!("client{i}");
            let mut input = seq["waiting"].clone();
            input["requestId"] = json!(client);
            input["clientMessageId"] = json!(client);
            input["delivery"] = json!("steer");
            input["text"] = json!("follow up");
            tx.cli_submit(key, &input, &c).await.unwrap();
            for (j, expected) in seq["frames"].as_array().unwrap().iter().enumerate() {
                let mut op = tx.cli_claim(key, socket, None, &c).await.unwrap().unwrap();
                if op.args.get("clientMessageId").is_some() {
                    assert_eq!(op.args["clientMessageId"], client);
                    op.args["clientMessageId"] = json!("client");
                }
                assert_eq!(
                    json!({"type":"cli.op","opId":format!("op{}",j+1),"op":op.op,"args":op.args,"deadlineMs":op.timeout}),
                    *expected
                );
                let result = match op.op.as_str() {
                    "answer" => json!({"outcome":"ok"}),
                    "interrupt" => json!({"outcome":"interrupted"}),
                    "send" => json!({"turn":1,"started":false}),
                    _ => json!({"accepted":true}),
                };
                tx.cli_reply("d", &json!({"opId":op.id,"ok":true,"result":result}), &c)
                    .await
                    .unwrap();
            }
            assert_eq!(
                tx.cli_send_receipt(key, &client, &client).await.unwrap()["status"],
                "confirmed"
            );
        }
        tx.cli_directory("d",&json!({"full":true,"seq":1,"removes":[],"upserts":[{"engine":"claude","nativeId":"x","cwd":"/demo","configDir":"","state":"waiting","title":"sample","lastActivityAt":1000,"liveIn":"nexbot","terminal":"term"}]})).await.unwrap();
        let b = json!({"requestId":"blocked","clientMessageId":"blocked","text":"follow up","delivery":"steer","interruptWaiting":true});
        tx.cli_submit(key, &b, &c).await.unwrap();
        let op = tx.cli_claim(key, socket, None, &c).await.unwrap().unwrap();
        assert_eq!(op.op, "interrupt");
        card["id"] = json!("new");
        tx.cli_event(key, &card, &c, "ws", "owner").await.unwrap();
        tx.cli_reply(
            "d",
            &json!({"opId":op.id,"ok":true,"result":{"outcome":"interrupted"}}),
            &c,
        )
        .await
        .unwrap();
        assert_eq!(
            tx.cli_send_receipt(key, "blocked", "blocked")
                .await
                .unwrap()["status"],
            "failed"
        );
        assert!(tx.cli_claim(key, socket, None, &c).await.unwrap().is_none());
        tx.commit().await.unwrap();
    }
    isolated(run).await
}
#[tokio::test]
async fn queue_steer_cas_fallback_withdraw_and_wait_for_end() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        connect(&mut tx, socket).await;
        let key = "d:claude:x";
        let directory = |state: &str| json!({"full":true,"seq":1,"removes":[],"upserts":[{"engine":"claude","nativeId":"x","cwd":"/demo","configDir":"","state":state,"title":"sample","lastActivityAt":1000,"liveIn":"nexbot","terminal":"term"}]});
        tx.cli_directory("d", &directory("running")).await.unwrap();
        let mut entries = vec![];
        for id in ["a", "b", "c"] {
            let v=tx.cli_submit(key,&json!({"requestId":id,"clientMessageId":id,"text":"a😊tail","pasteRanges":[{"start":1,"length":2}],"delivery":"queue"}),&c).await.unwrap();
            entries.push(
                json!({"entryId":v["messageId"],"expectedVersion":v["version"],"text":"xxa😊tail"}),
            );
        }
        let edit = tx.cli_edit("queue/edit", &entries[0], &c).await.unwrap();
        assert_eq!(edit["entry"]["pasteRanges"][0]["start"], 3);
        assert!(
            tx.cli_edit("queue/withdraw", &entries[0], &c)
                .await
                .is_err()
        );
        tx.cli_edit("queue/steer", &entries[1], &c).await.unwrap();
        let op = tx.cli_claim(key, socket, None, &c).await.unwrap().unwrap();
        assert_eq!(op.op, "steer");
        tx.cli_reply(
            "d",
            &json!({"opId":op.id,"ok":false,"error":{"code":"turn_changed"}}),
            &c,
        )
        .await
        .unwrap();
        assert!(tx.cli_claim(key, socket, None, &c).await.unwrap().is_none());
        tx.cli_edit("queue/withdraw", &entries[2], &c)
            .await
            .unwrap();
        tx.cli_directory("d", &directory("idle")).await.unwrap();
        let op = tx.cli_claim(key, socket, None, &c).await.unwrap().unwrap();
        assert_eq!(op.args["text"], "xxa😊tail");
        tx.cli_reply(
            "d",
            &json!({"opId":op.id,"ok":true,"result":{"started":true,"turn":3}}),
            &c,
        )
        .await
        .unwrap();
        assert!(tx.cli_claim(key, socket, None, &c).await.unwrap().is_none());
        for t in [2, 3] {
            tx.cli_accept_end(key, &json!({"reason":"end","turn":t,"endedAt":now_ms()+t}))
                .await
                .unwrap();
            let next = tx.cli_claim(key, socket, None, &c).await.unwrap();
            if t == 2 {
                assert!(next.is_none())
            } else {
                assert_eq!(next.unwrap().args["clientMessageId"], "b")
            }
        }
        tx.commit().await.unwrap();
    }
    isolated(run).await
}

#[tokio::test]
async fn handoff_keeps_context_until_exact_first_send_and_handles_unknown_abandonment() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        connect(&mut tx, socket).await;
        let dir = |n: &str| json!({"full":false,"seq":1,"removes":[],"upserts":[{"engine":"claude","nativeId":n,"cwd":"/demo","configDir":"","state":"idle","title":"sample","lastActivityAt":1000}]});
        let old = "d:claude:old";
        let new = "d:claude:new";
        tx.cli_directory("d", &dir("old")).await.unwrap();
        let id = tx.cli_board_id(old).await.unwrap();
        let switch = json!({"id":id,"expectedVersion":1,"key":old,"mode":"handoff","sourceAccountId":"source","accountId":"target","accountName":"other","handoffContext":"context"});
        tx.cli_switch(&switch, &c).await.unwrap();
        assert_eq!(
            tx.cli_switch(&switch, &c).await.unwrap_err(),
            CoreError::Conflict
        );
        tx.cli_submit(
            old,
            &json!({"text":"message","delivery":"queue","requestId":"a","clientMessageId":"a"}),
            &c,
        )
        .await
        .unwrap();
        let start = tx.cli_claim(old, socket, None, &c).await.unwrap().unwrap();
        assert_eq!(start.op, "start");
        assert_eq!(start.args["accountId"], "target");
        assert!(tx.cli_claim(old, socket, None, &c).await.unwrap().is_none());
        tx.cli_recover(true, &c).await.unwrap();
        tx.cli_reply(
            "d",
            &json!({"opId":start.id,"ok":true,"result":{"ref":"claude:new"}}),
            &c,
        )
        .await
        .unwrap();
        tx.cli_directory("d", &dir("new")).await.unwrap();
        assert_eq!(
            tx.cli_resolve_board(old).await.unwrap().unwrap()["session_key"],
            new
        );
        assert_eq!(tx.cli_segments(&id).await.unwrap().len(), 2);
        let op = tx.cli_claim(new, socket, None, &c).await.unwrap().unwrap();
        assert_eq!(op.args["text"], "context\n\n---\n\nmessage");
        assert_eq!(tx.cli_transitions(&id).await.unwrap()[0]["pending"], true);
        tx.cli_reply(
            "d",
            &json!({"opId":op.id,"ok":true,"result":{"started":false,"turn":1}}),
            &c,
        )
        .await
        .unwrap();
        assert_eq!(tx.cli_transitions(&id).await.unwrap()[0]["pending"], false);
        let b = tx.cli_view(&id).await.unwrap();
        assert!(b.get("hasPendingHandoff").is_none());
        tx.cli_switch(&json!({"id":id,"expectedVersion":b["version"],"key":new,"mode":"handoff","accountId":"third"}),&c).await.unwrap();
        tx.cli_submit(
            new,
            &json!({"text":"abandon","delivery":"queue","requestId":"b","clientMessageId":"b"}),
            &c,
        )
        .await
        .unwrap();
        let start = tx.cli_claim(new, socket, None, &c).await.unwrap().unwrap();
        tx.cli_recover(true, &c).await.unwrap();
        let b = tx.cli_view(&id).await.unwrap();
        let mut cancel = json!({"id":id,"expectedVersion":b["version"],"key":new,"mode":"cancel","accountId":"target","expectedStartOpId":"other"});
        assert!(tx.cli_switch(&cancel, &c).await.is_err());
        cancel["expectedStartOpId"] = json!(start.id);
        tx.cli_switch(&cancel, &c).await.unwrap();
        tx.cli_reply(
            "d",
            &json!({"opId":start.id,"ok":true,"result":{"ref":"claude:discard"}}),
            &c,
        )
        .await
        .unwrap();
        let stopped = tx.cli_abandoned(&["d".to_owned()]).await.unwrap();
        assert_eq!(stopped, vec![(start.id, "d:claude:discard".to_string())]);
        assert_eq!(tx.cli_view(&id).await.unwrap()["sessionKey"], new);
        assert_eq!(
            tx.cli_send_receipt(new, "b", "b").await.unwrap()["status"],
            "failed"
        );
        tx.cli_stopped_abandoned(&stopped[0].0, &stopped[0].1)
            .await
            .unwrap();
        assert!(
            tx.cli_abandoned(&["d".to_owned()])
                .await
                .unwrap()
                .is_empty()
        );
        tx.commit().await.unwrap();
    }
    isolated(run).await
}
#[tokio::test]
async fn logical_lifecycle_cascades_only_to_workers_reparents_side_and_prevents_resurrection() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        connect(&mut tx, socket).await;
        let root = "d:pi:lead";
        let mut boards: Vec<String> = vec![];
        for n in ["lead", "worker", "side", "fork", "other"] {
            tx.cli_directory("d",&json!({"full":false,"seq":1,"removes":[],"upserts":[{"engine":"pi","nativeId":n,"cwd":"/same","configDir":"","state":"idle","title":"sample","lastActivityAt":1000}]})).await.unwrap();
            let id = tx.cli_board_id(&format!("d:pi:{n}")).await.unwrap();
            if matches!(n, "worker" | "side" | "fork") {
                sqlx::query("UPDATE app.cli_agent_workbench SET kind=$2,parent_id=$3 WHERE wid=app.current_wid() AND id=$1")
                .bind(&id).bind(n).bind(&boards[0]).execute(tx.connection()).await.unwrap();
            }
            boards.push(id);
        }
        tx.cli_continue_board(&boards[0], 1, root, "d:pi:next", None, &c)
            .await
            .unwrap();
        assert!(
            tx.cli_lifecycle_plan(root, Some(1), &[], true)
                .await
                .is_err()
        );
        assert!(
            tx.cli_lifecycle_plan(root, Some(2), &["d:pi:fork".into()], true)
                .await
                .is_err()
        );
        for (i, path) in ["sessions/archive", "sessions/restore", "sessions/delete"]
            .iter()
            .enumerate()
        {
            let plan = tx
                .cli_lifecycle_plan(root, Some(2 + i as i64), &[], i == 2)
                .await
                .unwrap();
            assert_eq!(plan.len(), 2);
            assert_eq!(plan[1]["keys"], json!([root, "d:pi:next"]));
            let result = tx.cli_finish_lifecycle(&plan, path).await.unwrap();
            if i < 2 {
                assert_eq!(result["session"]["archived"], i == 0);
                assert_eq!(tx.cli_view(&boards[1]).await.unwrap()["archived"], i == 0);
            } else {
                let legacy: Value = serde_json::from_str(include_str!(
                    "../../../../../fixtures/D25/lifecycle.json"
                ))
                .unwrap();
                assert_eq!(result["deletedKeys"], legacy["deletedKeys"]);
                let frames:Vec<_>=plan.iter().flat_map(|b|b["keys"].as_array().unwrap()).map(|k|json!({"op":"delete","args":{"ref":session_key(k.as_str().unwrap()).unwrap().1}})).collect();
                assert_eq!(json!(frames), legacy["frames"])
            }
        }
        assert_eq!(tx.cli_view(&boards[2]).await.unwrap()["kind"], "main");
        assert_eq!(tx.cli_view(&boards[3]).await.unwrap()["kind"], "fork");
        assert_eq!(tx.cli_board().await.unwrap().len(), 3);
        tx.cli_directory("d",&json!({"full":false,"seq":2,"removes":[],"upserts":[{"engine":"pi","nativeId":"lead","cwd":"/same","configDir":"","state":"idle","title":"sample","lastActivityAt":1000}]})).await.unwrap();
        assert!(tx.cli_list(Some(root)).await.unwrap().is_empty());
        tx.commit().await.unwrap();
    }
    isolated(run).await
}

#[tokio::test]
async fn handoff_failure_only_fails_bound_entry_and_resume_checks_the_generation() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        connect(&mut tx, socket).await;
        let key = "d:claude:old";
        tx.cli_directory("d",&json!({"full":true,"seq":1,"removes":[],"upserts":[{"engine":"claude","nativeId":"old","cwd":"/demo","configDir":"","state":"idle","title":"sample","lastActivityAt":1000}]})).await.unwrap();
        let id = tx.cli_board_id(key).await.unwrap();
        let intent = json!({"id":id,"version":1});
        tx.cli_hold_boards("one", std::slice::from_ref(&intent))
            .await
            .unwrap();
        let switch = json!({"id":id,"expectedVersion":1,"key":key,"mode":"handoff","sourceAccountId":"a","accountId":"b","handoffContext":"prior"});
        assert_eq!(tx.cli_switch(&switch, &c).await.unwrap_err(), device_busy());
        assert_eq!(
            tx.cli_hold_boards("two", &[intent]).await.unwrap_err(),
            device_busy()
        );
        tx.cli_release_boards("one").await.unwrap();
        tx.cli_switch(&switch, &c).await.unwrap();
        for client in ["first", "later"] {
            tx.cli_submit(key,&json!({"text":"sample","delivery":"queue","requestId":client,"clientMessageId":client}),&c).await.unwrap();
        }
        let start = tx.cli_claim(key, socket, None, &c).await.unwrap().unwrap();
        tx.cli_reply(
            "d",
            &json!({"opId":start.id,"ok":false,"error":{"code":"cli_missing"}}),
            &c,
        )
        .await
        .unwrap();
        let q = tx.cli_queue(key, &c).await.unwrap();
        assert_eq!(q["entries"][0]["status"], "failed");
        assert_eq!(q["entries"][1]["status"], "pending");
        assert_eq!(q["paused"], true);
        let b = tx.cli_lock_board(&id).await.unwrap();
        let v = counter(&b["version"]).unwrap();
        assert!(
            tx.cli_terminal_launch(&id, "stale", v, socket, &c)
                .await
                .is_err()
        );
        let p = handoff::pending(&b, &c).unwrap();
        let retry = tx
            .cli_terminal_launch(&id, field(&p, "handoffGen").unwrap(), v, socket, &c)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(start.id, retry.id);
        tx.cli_launch_options(&id, &json!({"model":"new-model","accountId":"b"}), &c)
            .await
            .unwrap();
        tx.cli_reply(
            "d",
            &json!({"opId":retry.id,"ok":true,"result":{"ref":"claude:target"}}),
            &c,
        )
        .await
        .unwrap();
        let b = tx.cli_lock_board(&id).await.unwrap();
        let p = handoff::pending(&b, &c).unwrap();
        assert_eq!(p["launchDirty"], true);
        tx.cli_directory("d",&json!({"full":false,"seq":2,"removes":[],"upserts":[{"engine":"claude","nativeId":"target","cwd":"/demo","configDir":"","state":"idle","title":"sample","lastActivityAt":1000}]})).await.unwrap();
        let resume = tx
            .cli_terminal_launch(
                &id,
                field(&p, "handoffGen").unwrap(),
                counter(&b["version"]).unwrap(),
                socket,
                &c,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resume.op, "continue");
        assert_eq!(resume.args["model"], "new-model");
        tx.cli_reply(
            "d",
            &json!({"opId":resume.id,"ok":true,"result":{"ref":"claude:target"}}),
            &c,
        )
        .await
        .unwrap();
        let b = tx.cli_lock_board(&id).await.unwrap();
        assert_eq!(handoff::pending(&b, &c).unwrap()["launchDirty"], false);
        tx.commit().await.unwrap();
    }
    isolated(run).await
}

fn directory(state: &str) -> Value {
    json!({"full":true,"seq":1,"removes":[],"upserts":[{
        "engine":"pi","nativeId":"sample","cwd":"/demo","configDir":"",
        "state":state,"title":"sample","lastActivityAt":1000
    }]})
}
fn queued(id: &str, text: &str) -> Value {
    json!({"requestId":id,"clientMessageId":id,"delivery":"queue","text":text})
}
#[tokio::test]
async fn resume_skips_unknown_send_and_compact_and_requires_correlated_proof() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        let key = "d:pi:sample";
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        connect(&mut tx, socket).await;
        tx.cli_directory("d", &directory("idle")).await.unwrap();
        for id in ["one", "two", "three"] {
            tx.cli_submit(key, &queued(id, "same"), &c).await.unwrap();
        }
        let first = tx.cli_claim(key, socket, None, &c).await.unwrap().unwrap();
        assert_eq!(first.args["clientMessageId"], "one");
        let unknown = |id: &str| json!({"opId":id,"ok":false,"error":{"code":"unknown"}});
        tx.cli_reply("d", &unknown(&first.id), &c).await.unwrap();
        assert_eq!(
            tx.cli_op_status(&first.id).await.unwrap().as_deref(),
            Some("unknown")
        );
        assert_eq!(
            tx.cli_receipt_by_op(&first.id, &c).await,
            Err(CoreError::UnknownEffect)
        );
        let entry = tx.cli_queue(key, &c).await.unwrap()["entries"][0].clone();
        let edit = json!({"entryId":entry["id"],"expectedVersion":entry["version"],"text":"retry"});
        assert_eq!(
            tx.cli_edit("queue/edit", &edit, &c).await,
            Err(CoreError::Conflict)
        );
        assert!(tx.cli_heads(&["d".to_owned()]).await.unwrap().is_empty());
        let resume = json!({"key":key});
        tx.cli_edit("queue/resume", &resume, &c).await.unwrap();
        assert_eq!(tx.cli_heads(&["d".to_owned()]).await.unwrap(), vec![key]);
        let mut item = json!({"kind":"user","id":"fresh","text":"same","ts":now_ms()});
        assert!(
            !tx.cli_confirm_items(key, &[item.clone()], &c)
                .await
                .unwrap()
        );
        item["clientMessageId"] = json!("two");
        assert!(
            !tx.cli_confirm_items(key, &[item.clone()], &c)
                .await
                .unwrap()
        );
        let second = tx.cli_claim(key, socket, None, &c).await.unwrap().unwrap();
        assert_eq!(second.args["clientMessageId"], "two");
        tx.cli_reply(
            "d",
            &json!({"ok":true,"opId":second.id,"result":{"started":false,"turn":2}}),
            &c,
        )
        .await
        .unwrap();
        item["clientMessageId"] = json!("one");
        assert!(tx.cli_confirm_items(key, &[item], &c).await.unwrap());
        tx.cli_compact(key, &json!({"requestId":"compact"}), &c)
            .await
            .unwrap();
        let compact = tx.cli_claim(key, socket, None, &c).await.unwrap().unwrap();
        assert_eq!(compact.op, "compact");
        tx.cli_reply("d", &unknown(&compact.id), &c).await.unwrap();
        tx.cli_missing(
            "d",
            &[(compact.id.clone(), "missing_local_record".to_owned())],
        )
        .await
        .unwrap();
        let queue = tx.cli_queue(key, &c).await.unwrap();
        assert_eq!(queue["paused"], true);
        let command = &queue["entries"][0];
        assert_eq!(command["command"], "compact");
        let retry = json!({"requestId":"again","retryEntryId":command["id"],"expectedVersion":command["version"]});
        assert_eq!(
            tx.cli_compact(key, &retry, &c).await,
            Err(CoreError::Conflict)
        );
        tx.cli_edit("queue/resume", &resume, &c).await.unwrap();
        tx.cli_reply("d", &unknown(&compact.id), &c).await.unwrap();
        let third = tx.cli_claim(key, socket, None, &c).await.unwrap().unwrap();
        assert_eq!(third.args["clientMessageId"], "three");
        assert_eq!(
            tx.cli_receipt_by_op(&compact.id, &c).await,
            Err(CoreError::UnknownEffect)
        );
        tx.cli_reply("d", &json!({"ok":true,"opId":compact.id,"result":{}}), &c)
            .await
            .unwrap();
        assert_eq!(
            tx.cli_queue(key, &c).await.unwrap()["entries"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

#[tokio::test]
async fn rejected_admission_and_transient_replies_return_only_unsent_input() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        let key = "d:pi:sample";
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        connect(&mut tx, socket).await;
        tx.cli_directory("d", &directory("idle")).await.unwrap();
        for id in ["one", "two"] {
            tx.cli_submit(key, &queued(id, "message"), &c)
                .await
                .unwrap();
        }
        let first = tx.cli_claim(key, socket, None, &c).await.unwrap().unwrap();
        tx.cli_unsent(&first.id, Uuid::new_v4(), &c).await.unwrap();
        assert!(tx.cli_claim(key, socket, None, &c).await.unwrap().is_none());
        tx.cli_unsent(&first.id, socket, &c).await.unwrap();
        tx.cli_unsent(&first.id, socket, &c).await.unwrap();
        assert_eq!(
            tx.cli_receipt_by_op(&first.id, &c).await,
            Err(CoreError::NotFound)
        );
        assert_eq!(
            tx.cli_op_status(&first.id).await.unwrap().as_deref(),
            Some("failed")
        );
        for code in ["busy", "paused", "turn_changed", "device_offline"] {
            let op = tx.cli_claim(key, socket, None, &c).await.unwrap().unwrap();
            assert_ne!(first.id, op.id);
            assert_eq!(op.args["clientMessageId"], "one");
            tx.cli_reply(
                "d",
                &json!({"opId":op.id,"ok":false,"error":{"code":code}}),
                &c,
            )
            .await
            .unwrap();
            let view = tx.cli_queue(key, &c).await.unwrap();
            assert_eq!(view["paused"], false);
            assert_eq!(view["entries"][0]["status"], "pending");
        }
        let op = tx.cli_claim(key, socket, None, &c).await.unwrap().unwrap();
        tx.cli_reply(
            "d",
            &json!({"opId":op.id,"ok":true,"result":{"started":true,"turn":7}}),
            &c,
        )
        .await
        .unwrap();
        tx.cli_directory("d", &directory("idle")).await.unwrap();
        assert!(tx.cli_heads(&["d".into()]).await.unwrap().is_empty());
        assert!(tx.cli_claim(key, socket, None, &c).await.unwrap().is_none());
        tx.cli_directory("d", &directory("running")).await.unwrap();
        tx.cli_directory("d", &directory("idle")).await.unwrap();
        assert_eq!(tx.cli_heads(&["d".into()]).await.unwrap(), vec![key]);
        let op = tx.cli_claim(key, socket, None, &c).await.unwrap().unwrap();
        assert_eq!(op.args["clientMessageId"], "two");
        tx.cli_reply(
            "d",
            &json!({"opId":op.id,"ok":true,"result":{"started":false,"turn":7}}),
            &c,
        )
        .await
        .unwrap();
        let args = json!({"ref":"pi:sample"});
        let req = Operation {
            source: "user:interrupt:abc",
            device: "d",
            actor: "test",
            op: "interrupt",
            args: &args,
            socket,
            via: None,
            timeout: 10000,
        };
        let Reservation::New(op) = tx.cli_reserve(&req, &c).await.unwrap() else {
            panic!()
        };
        tx.cli_reply(
            "d",
            &json!({"opId":op,"ok":true,"result":{"outcome":"interrupted"}}),
            &c,
        )
        .await
        .unwrap();
        assert_eq!(tx.cli_queue(key, &c).await.unwrap()["paused"], false);
        assert!(
            tx.cli_queue(key, &c).await.unwrap()["entries"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        tx.cli_submit(key, &queued("held", "native"), &c)
            .await
            .unwrap();
        let held = tx.cli_claim(key, socket, None, &c).await.unwrap().unwrap();
        let mut receipt =
            json!({"opId":held.id,"ok":true,"result":{"started":false,"turn":7,"held":true}});
        tx.cli_reply("d", &receipt, &c).await.unwrap();
        assert_eq!(
            tx.cli_send_receipt(key, "held", "held").await.unwrap()["status"],
            "sent"
        );
        receipt["result"] = json!({"started":false,"turn":7,"delivery":"confirmed"});
        tx.cli_reply("d", &receipt, &c).await.unwrap();
        assert_eq!(
            tx.cli_send_receipt(key, "held", "held").await.unwrap()["status"],
            "confirmed"
        );
        assert_eq!(
            tx.cli_receipt_by_op(&held.id, &c).await.unwrap().unwrap()["held"],
            true
        );
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

#[tokio::test]
async fn card_limits_denial_retry_and_uncertain_answer() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        let key = "d:pi:sample";
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        connect(&mut tx, socket).await;
        tx.cli_directory("d", &directory("idle")).await.unwrap();
        for i in 0..52 {
            tx.cli_event(key,&json!({"type":"cli.request","kind":"permission","tool":"Write","id":format!("q{i}"),"summary":"test","expiresAt":if i==0{1i64}else{9_007_199_254_740_991}}),&c,"ws","user").await.unwrap();
        }
        let rows = tx.cli_requests(Some(key), &c).await.unwrap();
        assert_eq!(rows.len(), 50);
        assert!(rows.iter().any(|r| r["id"] == "q0"));
        assert!(rows.iter().all(|r| r["id"] != "q51"
            && r["expiresAt"].as_i64().unwrap() == r["createdAt"].as_i64().unwrap() + 7200000));
        tx.cli_hold_request(key, "q0", true).await.unwrap();
        assert_eq!(tx.cli_requests(Some(key), &c).await.unwrap().len(), 49);
        assert_eq!(
            tx.cli_held_requests("d").await.unwrap(),
            vec![(key.into(), "q0".into())]
        );
        tx.cli_hold_request(key, "q0", false).await.unwrap();
        let a = json!({"decision":"allow","id":"q1"});
        let b = json!({"decision":"deny","id":"q1"});
        let mut req = Operation {
            source: "answer:q1",
            device: "d",
            actor: "test",
            op: "answer",
            args: &a,
            socket,
            via: None,
            timeout: 10000,
        };
        let Reservation::New(first) = tx.cli_reserve(&req, &c).await.unwrap() else {
            panic!()
        };
        tx.cli_reply(
            "d",
            &json!({"opId":first,"ok":false,"error":{"code":"busy"}}),
            &c,
        )
        .await
        .unwrap();
        req.args = &b;
        let Reservation::New(second) = tx.cli_reserve(&req, &c).await.unwrap() else {
            panic!()
        };
        assert_ne!(first, second);
        tx.cli_reply(
            "d",
            &json!({"opId":second,"ok":false,"error":{"code":"unknown"}}),
            &c,
        )
        .await
        .unwrap();
        assert!(matches!(
            tx.cli_reserve(&req, &c).await,
            Err(CoreError::UnknownEffect)
        ));
        assert_eq!(tx.cli_requests(Some(key), &c).await.unwrap().len(), 49);
        tx.cli_reply("d", &json!({"opId":second,"ok":true,"result":{}}), &c)
            .await
            .unwrap();
        assert!(
            matches!(tx.cli_reserve(&req,&c).await,Ok(Reservation::Replay(v)) if v["outcome"]=="ok")
        );
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

#[tokio::test]
async fn codex_reconnect_repairs_only_proven_answers_and_releases_one_send() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[19; 32], None).unwrap();
        let socket = Uuid::new_v4();
        let key = "d:codex:01900000-0000-7000-8000-000000000042";
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        connect(&mut tx, socket).await;
        tx.cli_directory("d",&json!({"full":true,"seq":1,"removes":[],"upserts":[
            {"engine":"codex","nativeId":"01900000-0000-7000-8000-000000000042","cwd":"/demo","configDir":"","state":"idle","title":"codex","lastActivityAt":1000}
        ]})).await.unwrap();
        let question = |id: &str| json!({"type":"cli.request","kind":"question","id":id,"tool":"request_user_input_async","summary":"pick"});
        for id in ["old", "live", "late"] {
            tx.cli_event(key, &question(id), &c, "ws", "user")
                .await
                .unwrap();
        }
        tx.cli_event(key,&json!({"type":"cli.request","kind":"permission","id":"approve","tool":"Write","summary":"write"}),&c,"ws","user").await.unwrap();
        let input =
            json!({"requestId":"next","clientMessageId":"next","delivery":"send","text":"next"});
        tx.cli_submit(key, &input, &c).await.unwrap();
        for (id, code) in [
            ("old", "turn_changed"),
            ("live", "read_only"),
            ("late", "unknown"),
        ] {
            let Reservation::New(op) = tx
                .cli_reserve(
                    &Operation {
                        source: &format!("answer:{id}"),
                        device: "d",
                        actor: "user",
                        op: "answer",
                        args: &json!({"id":id,"decision":"allow","answers":{"pick":"A"}}),
                        socket,
                        via: None,
                        timeout: 10000,
                    },
                    &c,
                )
                .await
                .unwrap()
            else {
                panic!()
            };
            tx.cli_reply(
                "d",
                &json!({"opId":op,"ok":false,"error":{"code":code}}),
                &c,
            )
            .await
            .unwrap();
            if id == "late" {
                assert_eq!(
                    tx.cli_resolve(id, "d", "terminal")
                        .await
                        .unwrap()
                        .as_deref(),
                    Some(key)
                );
                tx.cli_reply(
                    "d",
                    &json!({"opId":op,"ok":false,"error":{"code":"read_only"}}),
                    &c,
                )
                .await
                .unwrap();
                assert_eq!(
                    tx.cli_card_resolved_by(key, id).await.unwrap().as_deref(),
                    Some("terminal")
                );
            }
        }
        // Simulate the legacy pending row left by a rejected answer.
        sqlx::query("UPDATE app.cli_agent_requests SET status='pending',decided_by=NULL WHERE wid=app.current_wid() AND id='old'")
            .execute(tx.connection()).await.unwrap();
        assert!(
            tx.cli_reconcile_codex_answers("other")
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            tx.cli_reconcile_codex_answers("d").await.unwrap(),
            vec![(key.to_owned(), "old".to_owned(), "terminal".to_owned())]
        );
        assert!(
            tx.cli_reconcile_codex_answers("d")
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            tx.cli_event(key, &question("old"), &c, "ws", "user")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(tx.cli_requests(Some(key), &c).await.unwrap().len(), 2);
        for id in ["live", "approve"] {
            assert!(tx.cli_heads(&["d".into()]).await.unwrap().is_empty());
            assert!(tx.cli_claim(key, socket, None, &c).await.unwrap().is_none());
            assert_eq!(
                tx.cli_resolve(id, "d", "terminal")
                    .await
                    .unwrap()
                    .as_deref(),
                Some(key)
            );
        }
        assert_eq!(tx.cli_heads(&["d".into()]).await.unwrap(), vec![key]);
        let send = tx.cli_claim(key, socket, None, &c).await.unwrap().unwrap();
        assert_eq!(send.op, "send");
        assert_eq!(send.args["clientMessageId"], "next");
        assert!(tx.cli_claim(key, socket, None, &c).await.unwrap().is_none());
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

#[tokio::test]
async fn failed_answer_closes_stale_codex_and_terminal_cards_and_keeps_retryable_ones() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[19; 32], None).unwrap();
        let socket = Uuid::new_v4();
        let codex_key = "d:codex:01900000-0000-7000-8000-000000000042";
        let pi_key = "d:pi:sample";
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        connect(&mut tx, socket).await;
        tx.cli_directory(
            "d",
            &json!({"full":true,"seq":1,"removes":[],"upserts":[
                {"engine":"codex","nativeId":"01900000-0000-7000-8000-000000000042","cwd":"/demo","configDir":"","state":"idle","title":"codex","lastActivityAt":1000},
                {"engine":"pi","nativeId":"sample","cwd":"/demo","configDir":"","state":"idle","title":"pi","lastActivityAt":1000}
            ]}),
        )
        .await
        .unwrap();
        let far = 9_007_199_254_740_991i64;
        tx.cli_event(codex_key, &json!({"type":"cli.request","kind":"question","tool":"request_user_input_async","id":"codex-ask:s1:c1","summary":"pick","expiresAt":far}), &c, "ws", "user").await.unwrap();
        tx.cli_event(codex_key, &json!({"type":"cli.request","kind":"question","tool":"request_user_input_async","id":"codex-ask:s1:c2","summary":"pick 2","expiresAt":far}), &c, "ws", "user").await.unwrap();
        tx.cli_event(pi_key, &json!({"type":"cli.request","kind":"permission","tool":"TerminalPrompt","id":"term-1","summary":"trust","expiresAt":far}), &c, "ws", "user").await.unwrap();
        tx.cli_event(pi_key, &json!({"type":"cli.request","kind":"permission","tool":"Write","id":"pi-write","summary":"write","expiresAt":far}), &c, "ws", "user").await.unwrap();

        // 1. Codex async question failing with turn_changed closes as resolved/terminal.
        let allow_c1 = json!({"id":"codex-ask:s1:c1","decision":"allow","answers":{"pick":"A"}});
        let Reservation::New(op1) = tx
            .cli_reserve(
                &Operation {
                    source: "answer:codex-ask:s1:c1",
                    device: "d",
                    actor: "user",
                    op: "answer",
                    args: &allow_c1,
                    socket,
                    via: None,
                    timeout: 10_000,
                },
                &c,
            )
            .await
            .unwrap()
        else {
            panic!()
        };
        tx.cli_reply(
            "d",
            &json!({"opId":op1,"ok":false,"error":{"code":"turn_changed"}}),
            &c,
        )
        .await
        .unwrap();
        assert_eq!(
            tx.cli_card_resolved_by(codex_key, "codex-ask:s1:c1")
                .await
                .unwrap()
                .as_deref(),
            Some("terminal")
        );
        assert!(matches!(
            tx.cli_reserve(
                &Operation {
                    source: "answer:codex-ask:s1:c1",
                    device: "d",
                    actor: "user",
                    op: "answer",
                    args: &json!({"id":"codex-ask:s1:c1","decision":"deny"}),
                    socket,
                    via: None,
                    timeout: 10_000,
                },
                &c,
            )
            .await,
            Err(CoreError::NotFound)
        ));

        // 2. Retryable read_only failure keeps the Codex async card pending; not_found closes it.
        let allow_c2 = json!({"id":"codex-ask:s1:c2","decision":"allow","answers":{"pick 2":"B"}});
        let Reservation::New(op2a) = tx
            .cli_reserve(
                &Operation {
                    source: "answer:codex-ask:s1:c2",
                    device: "d",
                    actor: "user",
                    op: "answer",
                    args: &allow_c2,
                    socket,
                    via: None,
                    timeout: 10_000,
                },
                &c,
            )
            .await
            .unwrap()
        else {
            panic!()
        };
        tx.cli_reply(
            "d",
            &json!({"opId":op2a,"ok":false,"error":{"code":"read_only"}}),
            &c,
        )
        .await
        .unwrap();
        assert!(
            tx.cli_card_resolved_by(codex_key, "codex-ask:s1:c2")
                .await
                .unwrap()
                .is_none()
        );
        let Reservation::New(op2b) = tx
            .cli_reserve(
                &Operation {
                    source: "answer:codex-ask:s1:c2",
                    device: "d",
                    actor: "user",
                    op: "answer",
                    args: &allow_c2,
                    socket,
                    via: None,
                    timeout: 10_000,
                },
                &c,
            )
            .await
            .unwrap()
        else {
            panic!()
        };
        tx.cli_reply(
            "d",
            &json!({"opId":op2b,"ok":false,"error":{"code":"not_found"}}),
            &c,
        )
        .await
        .unwrap();
        assert_eq!(
            tx.cli_card_resolved_by(codex_key, "codex-ask:s1:c2")
                .await
                .unwrap()
                .as_deref(),
            Some("terminal")
        );
        assert!(
            tx.cli_requests(Some(codex_key), &c)
                .await
                .unwrap()
                .is_empty()
        );

        // 3. TerminalPrompt not_found closes; non-codex regular tool not_found stays pending.
        let allow_term = json!({"id":"term-1","decision":"allow"});
        let Reservation::New(op3) = tx
            .cli_reserve(
                &Operation {
                    source: "answer:term-1",
                    device: "d",
                    actor: "user",
                    op: "answer",
                    args: &allow_term,
                    socket,
                    via: None,
                    timeout: 10_000,
                },
                &c,
            )
            .await
            .unwrap()
        else {
            panic!()
        };
        tx.cli_reply(
            "d",
            &json!({"opId":op3,"ok":false,"error":{"code":"not_found"}}),
            &c,
        )
        .await
        .unwrap();
        assert_eq!(
            tx.cli_card_resolved_by(pi_key, "term-1")
                .await
                .unwrap()
                .as_deref(),
            Some("terminal")
        );

        let allow_write = json!({"id":"pi-write","decision":"allow"});
        let Reservation::New(op4) = tx
            .cli_reserve(
                &Operation {
                    source: "answer:pi-write",
                    device: "d",
                    actor: "user",
                    op: "answer",
                    args: &allow_write,
                    socket,
                    via: None,
                    timeout: 10_000,
                },
                &c,
            )
            .await
            .unwrap()
        else {
            panic!()
        };
        tx.cli_reply(
            "d",
            &json!({"opId":op4,"ok":false,"error":{"code":"not_found"}}),
            &c,
        )
        .await
        .unwrap();
        assert!(
            tx.cli_card_resolved_by(pi_key, "pi-write")
                .await
                .unwrap()
                .is_none()
        );
        let remaining = tx.cli_requests(Some(pi_key), &c).await.unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0]["id"], "pi-write");
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

#[tokio::test]
async fn overview_tracks_only_public_fields_and_withdrawn_ids_are_reusable() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let key = "d:pi:sample";
        let c = WorkspaceCipher::from_root(&[5; 32], None).unwrap();
        let online = ["d".to_string()];
        let socket = Uuid::new_v4();
        connect(&mut tx, socket).await;
        tx.cli_directory("d", &directory("running")).await.unwrap();
        let v = tx.cli_overview(&online, &[]).await.unwrap();
        assert_eq!(
            v,
            json!({"running":1,"waiting":0,"paused":false,"needsYou":0})
        );
        assert_eq!(tx.cli_queue(key, &c).await.unwrap()["entries"], json!([]));
        assert!(tx.cli_board_ref(key).await.unwrap().is_none());
        assert!(
            tx.cli_page(key, None, true, &c)
                .await
                .unwrap()
                .get("epoch")
                .is_none()
        );
        assert_eq!(
            tx.cli_submit(
                key,
                &json!({"delivery":"send","requestId":"r","clientMessageId":"c","text":"m"}),
                &c
            )
            .await,
            Err(device_busy())
        );
        let v = tx.cli_submit(key, &queued("a", "text"), &c).await.unwrap();
        let id = v["messageId"].as_str().unwrap();
        tx.cli_edit(
            "queue/withdraw",
            &json!({"entryId":id,"expectedVersion":1}),
            &c,
        )
        .await
        .unwrap();
        let mut b = queued("a", "new");
        b["requestId"] = json!("second");
        let next = tx.cli_submit(key, &b, &c).await.unwrap();
        assert_ne!(next["messageId"], id);
        tx.cli_history(
            key,
            &json!({"items":[{"id":"i","kind":"assistant","ts":1}]}),
            &c,
        )
        .await
        .unwrap();
        // History is independent of the four live counters.
        assert_eq!(tx.cli_overview(&online, &[]).await.unwrap(), v);
        tx.cli_event(key,&json!({"type":"cli.request","kind":"permission","id":"card","tool":"Write","summary":"s","expiresAt":now_ms()+5000}),&c,"w","o").await.unwrap();
        assert_eq!(tx.cli_overview(&online, &[]).await.unwrap()["waiting"], 1);
        tx.cli_mark("hide", &json!({"key":key,"hidden":true}))
            .await
            .unwrap();
        assert_eq!(tx.cli_overview(&online, &[]).await.unwrap()["waiting"], 0);
        let raw:i64=sqlx::query_scalar("SELECT count(*) FROM pg_trigger WHERE tgname='cli_state' AND tgrelid='app.cli_agent_items'::regclass")
            .fetch_one(tx.connection()).await.unwrap();
        assert_eq!(raw, 0);
        let persisted_overview: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.cli_overview WHERE wid=app.current_wid()")
                .fetch_one(tx.connection())
                .await
                .unwrap();
        assert_eq!(persisted_overview, 0);
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

#[tokio::test]
async fn overview_snapshot_loads_workbench_exclusions_team_holds_vault_and_timed_attention() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let c = WorkspaceCipher::from_root(&[6; 32], None).unwrap();
        let now = now_ms();
        let s1 = Uuid::new_v4();
        let s2 = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection) VALUES
             (app.current_wid(),'d1','personal','owner','d1','macos','1','bound','[]',1,1,$1),
             (app.current_wid(),'d2','personal','owner','d2','linux','1','bound','[]',1,1,$2)",
        )
        .bind(s1)
        .bind(s2)
        .execute(tx.connection())
        .await
        .unwrap();
        tx.cli_link("d1", s1).await.unwrap();
        tx.cli_link("d2", s2).await.unwrap();
        tx.cli_directory(
            "d1",
            &json!({"full":true,"seq":1,"upserts":[
                {"engine":"pi","nativeId":"run","cwd":"/a","configDir":"","state":"running","title":"run","lastActivityAt":1},
                {"engine":"pi","nativeId":"held","cwd":"/a","configDir":"","state":"idle","title":"held","lastActivityAt":1},
                {"engine":"pi","nativeId":"wb-arch","cwd":"/a","configDir":"","state":"running","title":"arch","lastActivityAt":1},
                {"engine":"pi","nativeId":"old-seg","cwd":"/a","configDir":"","state":"running","title":"old","lastActivityAt":1},
                {"engine":"pi","nativeId":"new-seg","cwd":"/a","configDir":"","state":"idle","title":"new","lastActivityAt":1}
            ],"removes":[]}),
        )
        .await
        .unwrap();
        tx.cli_directory(
            "d2",
            &json!({"full":true,"seq":1,"upserts":[
                {"engine":"codex","nativeId":"vault-idle","cwd":"/b","configDir":"","state":"idle","title":"v","lastActivityAt":1}
            ],"removes":[]}),
        )
        .await
        .unwrap();

        // Team-held request must NOT count as waiting.
        tx.cli_event(
            "d1:pi:held",
            &json!({"type":"cli.request","id":"held-1","kind":"permission","tool":"Write","summary":"s"}),
            &c,
            "personal",
            "owner",
        )
        .await
        .unwrap();
        tx.cli_hold_request("d1:pi:held", "held-1", true)
            .await
            .unwrap();

        // Workbench archived row and superseded segment must both be excluded.
        sqlx::query(
            "INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,cwd,archived,created_at,updated_at) VALUES
             (app.current_wid(),'wb1','d1:pi:wb-arch','d1','pi','/a',1,1,1),
             (app.current_wid(),'wb2','d1:pi:new-seg','d1','pi','/a',0,1,1)",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_workbench_segments(wid,workbench_id,seq,session_key,transition,created_at) VALUES
             (app.current_wid(),'wb2',1,'d1:pi:old-seg','initial',1),
             (app.current_wid(),'wb2',2,'d1:pi:new-seg','handoff',2)",
        )
        .execute(tx.connection())
        .await
        .unwrap();

        // Pending CLI vault request promotes d2:codex:vault-idle to waiting until expiry.
        sqlx::query(
            "INSERT INTO app.vault_requests(wid,id,kind,requester,cli_request_id,status,created_at,expires_at)
             VALUES(app.current_wid(),'vr1','fill','cli:d2:codex:vault-idle','sec-req-1','pending',$1,$2)",
        )
        .bind(now)
        .bind(now + 15_000)
        .execute(tx.connection())
        .await
        .unwrap();

        // Attention: one immediate `needs_you`, one immature error (matures in +10s), one interrupted error.
        let recent_err = now - 10_000;
        sqlx::query(
            "INSERT INTO app.cli_session_attention
             (wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_device_ended_at,turn_reason,seen_at) VALUES
             (app.current_wid(),'d1:pi:run','personal','owner','needs_you',1,NULL,NULL,NULL,0),
             (app.current_wid(),'d1:pi:held','personal','owner','error',$1,$1,$1,'error',0),
             (app.current_wid(),'d2:codex:vault-idle','personal','owner','error',1,1,1,'interrupted',0)
             ON CONFLICT(wid,session_key) DO UPDATE SET phase=excluded.phase,phase_since=excluded.phase_since,
               turn_ended_at=excluded.turn_ended_at,turn_device_ended_at=excluded.turn_device_ended_at,
               turn_reason=excluded.turn_reason,seen_at=excluded.seen_at",
        )
        .bind(recent_err)
        .execute(tx.connection())
        .await
        .unwrap();

        tx.cli_set("pause", &json!({"paused": true})).await.unwrap();
        let online = vec!["d1".to_owned(), "d2".to_owned()];
        let snap = tx.cli_overview_snapshot(&online, now).await.unwrap();
        let empty = std::collections::HashSet::new();
        assert_eq!(
            snap.counts(&online, &empty, now),
            CliOverviewCounts {
                running: 1,
                waiting: 1,
                paused: true,
                needs_you: 1,
            }
        );
        // Earliest transition is the immature error maturing at `recent_err + 20_000` (= now + 10_000),
        // ahead of the vault request expiry at `now + 15_000`.
        assert_eq!(
            snap.next_transition_at(&online, &empty, now),
            Some(recent_err + ERROR_NEEDS_YOU_DELAY_MS)
        );
        assert_eq!(
            snap.counts(&online, &empty, recent_err + ERROR_NEEDS_YOU_DELAY_MS),
            CliOverviewCounts {
                running: 1,
                waiting: 1,
                paused: true,
                needs_you: 2,
            }
        );
        assert_eq!(
            snap.counts(&online, &empty, now + 15_000),
            CliOverviewCounts {
                running: 1,
                waiting: 0,
                paused: true,
                needs_you: 2,
            }
        );
        assert_eq!(
            tx.cli_overview(&online, &[]).await.unwrap(),
            json!({"running":1,"waiting":1,"paused":true,"needsYou":1})
        );
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

#[tokio::test]
async fn d24_branch_receipts_bind_only_original_device_and_avoid_unbound_deletes() {
    use core_domain::domains::cli_environment::sessions::branch;
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let c = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        let socket = Uuid::new_v4();
        connect(&mut tx, socket).await;
        tx.cli_directory("d", &directory("idle")).await.unwrap();
        let mut child = None;
        for _ in 0..2 {
            let input = json!({"requestId":"fork","parentKey":"d:pi:sample","title":"Branch"});
            let r = branch(&input).unwrap();
            let parent = tx.cli_parent(r.parent).await.unwrap();
            let fp = r.fingerprint(&parent).unwrap();
            let b = tx.cli_branch(parent, r, fp).await.unwrap();
            assert!(b["sessionKey"].is_null());
            if let Some(old) = child {
                assert_eq!(old, b);
            }
            child = Some(b);
        }
        let child = child.unwrap();
        let id = field(&child, "id").unwrap();
        let plan = tx.cli_lifecycle_plan(id, Some(1), &[], true).await.unwrap();
        assert_eq!(plan[0]["keys"], json!([]));
        assert!(tx.cli_bind_child(id, "other:pi:new").await.is_err());
        let args = json!({"engine":"pi","cwd":"/demo","parentId":id});
        let req = Operation {
            source: "start:child",
            device: "d",
            actor: "test",
            op: "start",
            args: &args,
            socket,
            via: None,
            timeout: 30000,
        };
        let Reservation::New(op) = tx.cli_reserve(&req, &c).await.unwrap() else {
            panic!()
        };
        tx.cli_reply(
            "d",
            &json!({"opId":op,"ok":true,"result":{"ref":"pi:new"}}),
            &c,
        )
        .await
        .unwrap();
        assert_eq!(tx.cli_view(id).await.unwrap()["sessionKey"], "d:pi:new");
        let (_, snapshot) = tx.cli_switch_snapshot("d:pi:new", &c, false).await.unwrap();
        assert_eq!(snapshot.version, 2);
        assert!(
            tx.cli_finish_lifecycle(&plan, "sessions/delete")
                .await
                .is_err()
        );
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

#[tokio::test]
async fn team_resume_cannot_select_a_historical_or_ambiguous_workbench() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        connect(&mut tx, Uuid::new_v4()).await;
        let mut data = directory("stopped");
        data["upserts"][0]["engine"] = json!("codex");
        tx.cli_directory("d", &data).await.unwrap();
        let key = "d:codex:sample";
        assert_eq!(tx.cli_resume_board(key).await.unwrap(), None);
        let id = tx.cli_board_id(key).await.unwrap();
        assert_eq!(tx.cli_resume_board(key).await.unwrap().as_ref(), Some(&id));
        sqlx::query("INSERT INTO app.cli_agent_workbench_segments(wid,workbench_id,seq,session_key,created_at)
                     VALUES(app.current_wid(),$1,1,$2,1)")
            .bind(&id).bind(key).execute(tx.connection()).await.unwrap();
        sqlx::query("UPDATE app.cli_agent_workbench SET session_key='d:codex:new' WHERE wid=app.current_wid() AND id=$1")
            .bind(&id).execute(tx.connection()).await.unwrap();
        assert_eq!(tx.cli_resume_board(key).await, Err(device_busy()));
        sqlx::query("INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,created_at,updated_at)
                     VALUES(app.current_wid(),'duplicate',$1,'d','codex',2,2)")
            .bind(key).execute(tx.connection()).await.unwrap();
        assert_eq!(tx.cli_resume_board(key).await, Err(device_busy()));
    }).await;
}

#[tokio::test]
async fn team_receipts_prove_one_origin_and_never_turn_missing_into_failure() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        let key = "d:pi:sample";
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        connect(&mut tx, socket).await;
        tx.cli_directory("d", &directory("idle")).await.unwrap();
        let a = json!({"op":"send","id":"bot-msg","dispatchId":"x","toolCallId":"call","key":key,"actor":"bot:b","sentAt":13});
        let absent = tx.cli_team_evidence(&a, &c).await.unwrap();
        assert_eq!(absent["status"], "unknown");
        assert!(absent.get("notExecuted").is_none());
        let queued=tx.cli_submit(key,&json!({"requestId":"bot-msg","clientMessageId":"bot-msg","text":"hello","delivery":"send","actor":"bot:b"}),&c).await.unwrap();
        let id = queued["messageId"].as_str().unwrap();
        let op = tx
            .cli_claim_for(key, socket, Some("rpc"), &c, Some(id))
            .await
            .unwrap()
            .unwrap();
        tx.cli_bind_team_effect(&a, Some(&op.id), Some(id), false)
            .await
            .unwrap();
        assert_eq!(
            tx.cli_late_team_effect(&op.id).await.unwrap(),
            Some(("bot-send".into(), "bot-msg".into()))
        );
        assert!(tx.cli_late_team_effect("other").await.unwrap().is_none());
        assert_eq!(
            tx.cli_team_evidence(&a, &c).await.unwrap()["status"],
            "unknown"
        );
        tx.cli_reply(
            "d",
            &json!({"opId":op.id,"ok":true,"result":{"started":true,"turn":3}}),
            &c,
        )
        .await
        .unwrap();
        let wake = json!({"id":"wake:run","op":"wake","deviceId":"d"});
        tx.cli_bind_team_effect(&wake, None, None, true)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut r = store.read(&ctx).await.unwrap();
        let v = r.cli_team_evidence(&a, &c).await.unwrap();
        for k in ["actor", "key", "sentAt", "dispatchId", "toolCallId"] {
            assert_eq!(v[k], a[k]);
        }
        assert_eq!(v["sourceKey"], "bot-msg");
        assert_eq!(v["status"], "sent");
        assert_eq!(v["outboxId"], id);
        let mut other = a.clone();
        other["sentAt"] = json!(12);
        assert_eq!(
            r.cli_team_evidence(&other, &c).await,
            Err(CoreError::Conflict)
        );
        let done = r.cli_team_evidence(&wake, &c).await.unwrap();
        assert_eq!(done["sourceKey"], "wake:run");
        assert_eq!(done["deviceId"], "d");
    }
    isolated(run).await;
}

#[tokio::test]
async fn media_references_distinguish_absence_from_query_failure() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();

        // D14 can ask before the first workspace event exists.
        assert_eq!(tx.cli_object("missing").await, Ok(false));
        sqlx::query(SYNC_HEAD)
            .execute(tx.connection())
            .await
            .unwrap();
        let c = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        tx.cli_save_image(&Image {
            id: "image".into(),
            device: "d".into(),
            origin: "https://example.invalid".into(),
            mime: "image/png".into(),
            size: 3,
            ciphertext: c.encrypt("YWJj").unwrap(),
            object: Some("stored".into()),
            digest: None,
        })
        .await
        .unwrap();
        // The reference check sees uncommitted changes on the caller's PgWrite.
        assert_eq!(tx.cli_object("missing").await, Ok(false));
        assert_eq!(tx.cli_object("stored").await, Ok(true));
        tx.commit().await.unwrap();

        // Block only the image table in this disposable database. PostgreSQL
        // aborts the transaction on lock timeout.
        let mut blocker = db.admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE app.cli_agent_images IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *blocker)
            .await
            .unwrap();
        {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            sqlx::query("SET LOCAL lock_timeout = '50ms'")
                .execute(tx.connection())
                .await
                .unwrap();
            assert_eq!(tx.cli_object("stored").await, Err(CoreError::Busy));
        }
        blocker.rollback().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(read.cli_object("stored").await, Ok(true));
    }
    isolated(run).await;
}

#[tokio::test]
async fn worker_history_late_success_and_reconnect_settle_board_and_queue_once() {
    async fn scenario(mut tx: PgWrite, archive: bool, reconnect: bool) {
        let c = WorkspaceCipher::from_root(&[22; 32], None).unwrap();
        let mut socket = Uuid::new_v4();
        connect(&mut tx, socket).await;
        tx.cli_directory("d", &directory("stopped")).await.unwrap();
        let key = "d:pi:sample";
        let board = tx.cli_board_id(key).await.unwrap();
        sqlx::query("UPDATE app.cli_agent_workbench SET kind='worker',archived=$2 WHERE wid=app.current_wid() AND id=$1")
            .bind(&board).bind(i64::from(!archive)).execute(tx.connection()).await.unwrap();
        let plan = [json!({"id":board,"version":1})];
        let producer = Uuid::new_v4();
        let guard = format!("board:{}", Uuid::new_v4());
        let source = format!("lifecycle:{guard}");
        tx.cli_own_boards(&guard, &plan, producer, std::slice::from_ref(&source))
            .await
            .unwrap();
        let req = Operation {
            source: &source,
            device: "d",
            actor: "user",
            op: "archive",
            socket,
            args: &json!({"ref":"pi:sample","archived":archive,"workerHistoryAt":1000}),
            via: None,
            timeout: 20000,
        };
        let Reservation::New(id) = tx.cli_reserve(&req, &c).await.unwrap() else {
            panic!()
        };
        tx.cli_end_producer(Some(producer), 0).await.unwrap();
        assert!(tx.cli_changing(&board).await.unwrap());
        let success = json!({"opId":id,"ok":true,"result":{}});
        if reconnect {
            socket = Uuid::new_v4();
            connect(&mut tx, socket).await;
            tx.cli_missing("d", &[(id.clone(), "missing_local_record".into())])
                .await
                .unwrap();
            tx.cli_reconcile_changes("d", socket, &Default::default(), &c)
                .await
                .unwrap();
            assert!(tx.cli_changing(&board).await.unwrap());
            let evidence =
                std::collections::HashMap::from([(key.to_owned(), ("stopped".into(), archive))]);
            let mut changed = directory("stopped");
            changed["upserts"][0]["lastActivityAt"] = json!(1001);
            tx.cli_directory("d", &changed).await.unwrap();
            tx.cli_reconcile_changes("d", socket, &evidence, &c)
                .await
                .unwrap();
            assert!(tx.cli_changing(&board).await.unwrap());
            tx.cli_directory("d", &directory("stopped")).await.unwrap();
            tx.cli_reconcile_changes("d", socket, &evidence, &c)
                .await
                .unwrap();
            assert_eq!(
                tx.cli_receipt_by_op(&id, &c).await.unwrap().unwrap()["archived"],
                archive
            );
        } else {
            sqlx::query("UPDATE app.cli_op_receipts SET deadline=0 WHERE wid=app.current_wid() AND op_id=$1")
                .bind(&id).execute(tx.connection()).await.unwrap();
            tx.cli_recover(false, &c).await.unwrap();
            assert_eq!(
                tx.cli_op_status(&id).await.unwrap().as_deref(),
                Some("unknown")
            );
            assert!(tx.cli_changing(&board).await.unwrap());
            if !archive {
                // A delayed restore may not unlock or rewrite a replacement.
                for stale in [
                    "UPDATE app.cli_board_changes SET source='board:replacement' WHERE wid=app.current_wid() AND workbench_id=$1",
                    "UPDATE app.cli_agent_workbench SET version=version+1 WHERE wid=app.current_wid() AND id=$1",
                    "UPDATE app.cli_agent_workbench SET session_key='d:pi:replacement' WHERE wid=app.current_wid() AND id=$1",
                    "UPDATE app.cli_agent_workbench SET kind='main' WHERE wid=app.current_wid() AND id=$1",
                ] {
                    tx.begin_item().await.unwrap();
                    sqlx::query(stale)
                        .bind(&board)
                        .execute(tx.connection())
                        .await
                        .unwrap();
                    let before = tx.cli_view(&board).await.unwrap();
                    assert!(!tx.cli_reply("d", &success, &c).await.unwrap());
                    assert_eq!(tx.cli_view(&board).await.unwrap(), before);
                    assert!(tx.cli_changing(&board).await.unwrap());
                    assert_eq!(
                        tx.end_item(Err::<(), _>(CoreError::Conflict))
                            .await
                            .unwrap(),
                        Err(CoreError::Conflict)
                    );
                }
            }
            assert!(tx.cli_reply("d", &success, &c).await.unwrap());
        }
        assert!(!tx.cli_changing(&board).await.unwrap());
        assert_eq!(
            tx.cli_op_status(&id).await.unwrap().as_deref(),
            Some("succeeded")
        );
        // A replay after settlement cannot increment the board version again.
        assert!(tx.cli_reply("d", &success, &c).await.unwrap());
        let view = tx.cli_view(&board).await.unwrap();
        assert_eq!(view["version"], 2);
        assert_eq!(view["archived"], archive);

        tx.cli_directory("d", &directory("idle")).await.unwrap();
        tx.cli_submit(key, &queued("after", "hello"), &c)
            .await
            .unwrap();
        let heads = tx.cli_heads(&["d".into()]).await.unwrap();
        let claimed = tx.cli_claim(key, socket, Some("rpc"), &c).await.unwrap();
        if archive {
            assert!(heads.is_empty());
            assert!(claimed.is_none());
        } else {
            assert_eq!(heads, [key]);
            assert_eq!(claimed.unwrap().op, "send");
        }
    }
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        for reconnect in [false, true] {
            for archive in [false, true] {
                // Roll back each isolated scenario before reserving the next.
                scenario(store.write(&ctx, &fence).await.unwrap(), archive, reconnect).await;
            }
        }
    })
    .await;
}

#[tokio::test]
async fn producer_loss_releases_only_unadmitted_changes_and_late_failure_unlocks() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[22; 32], None).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let socket = Uuid::new_v4();
        connect(&mut tx, socket).await;
        tx.cli_directory("d", &directory("idle")).await.unwrap();
        let id = tx.cli_board_id("d:pi:sample").await.unwrap();
        let plan = [json!({"id":id,"version":1})];
        let producer = Uuid::new_v4();
        let second = Uuid::new_v4();
        let ops = ["lifecycle:stop".to_owned()];
        tx.cli_own_boards("guard", &plan, producer, &ops)
            .await
            .unwrap();
        tx.cli_end_producer(Some(producer), 0).await.unwrap();
        assert!(!tx.cli_changing(&id).await.unwrap());
        tx.cli_own_boards("guard", &plan, second, &ops)
            .await
            .unwrap();
        tx.cli_end_producer(Some(producer), 0).await.unwrap();
        assert!(tx.cli_changing(&id).await.unwrap());
        let req = Operation {
            source: &ops[0],
            device: "d",
            actor: "user",
            op: "stop_session",
            socket,
            args: &json!({"ref":"pi:sample","force":false}),
            via: None,
            timeout: 30000,
        };
        let Reservation::New(op) = tx.cli_reserve(&req, &c).await.unwrap() else {
            panic!()
        };
        tx.cli_end_producer(Some(second), 0).await.unwrap();
        tx.cli_unsent(&op, socket, &c).await.unwrap();
        assert!(!tx.cli_changing(&id).await.unwrap());
        tx.cli_own_boards("guard", &plan, second, &ops)
            .await
            .unwrap();
        let Reservation::New(op) = tx.cli_reserve(&req, &c).await.unwrap() else {
            panic!()
        };
        tx.cli_reply(
            "d",
            &json!({"opId":op,"ok":false,"error":{"code":"unknown"}}),
            &c,
        )
        .await
        .unwrap();
        tx.cli_end_producer(None, now_ms() + 1).await.unwrap();
        assert!(tx.cli_changing(&id).await.unwrap());
        assert!(matches!(
            tx.cli_reserve(&req, &c).await,
            Err(CoreError::UnknownEffect)
        ));
        tx.cli_reply(
            "d",
            &json!({"opId":op,"ok":false,"error":{"code":"busy"}}),
            &c,
        )
        .await
        .unwrap();
        assert!(!tx.cli_changing(&id).await.unwrap());
    }
    isolated(run).await;
}
#[tokio::test]
async fn unknown_jobs_back_off_stop_and_only_resume_for_the_exact_receipt() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[22; 32], None).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        connect(&mut tx, Uuid::new_v4()).await;
        tx.cli_directory("d", &directory("idle")).await.unwrap();
        let kind = "translation";
        let source = "turn:1";
        tx.cli_schedule(kind, "d:pi:sample", source, &json!({}), 0, &c)
            .await
            .unwrap();
        for i in 0..10u32 {
            let task = tx.cli_take_task(kind, None, &c).await.unwrap().unwrap();
            assert_eq!(task.reconcile, i > 0);
            tx.cli_finish(&task, &Err(CoreError::UnknownEffect), &c)
                .await
                .unwrap();
            let (due,updated):(i64,i64)=sqlx::query_as("SELECT due_at,updated_at FROM app.cli_tasks WHERE wid=app.current_wid() AND source_key=$1").bind(source).fetch_one(tx.connection()).await.unwrap();
            assert!(tx.cli_take_task(kind, None, &c).await.unwrap().is_none());
            if i < 9 {
                assert_eq!(due - updated, (30000i64 << i).min(3600000));
                sqlx::query("UPDATE app.cli_tasks SET due_at=0 WHERE wid=app.current_wid() AND source_key=$1").bind(source).execute(tx.connection()).await.unwrap();
            } else {
                assert_eq!(due, i64::MAX);
            }
        }
        assert!(!tx.cli_recheck_receipt(kind, "turn:other").await.unwrap());
        assert!(tx.cli_take_task(kind, None, &c).await.unwrap().is_none());
        assert!(tx.cli_recheck_receipt(kind, source).await.unwrap());
        assert!(
            tx.cli_take_task(kind, None, &c)
                .await
                .unwrap()
                .unwrap()
                .reconcile
        );
    }
    isolated(run).await;
}

#[tokio::test]
async fn registration_retries_only_results_and_keeps_uncertain_attempts_for_recovery() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let cipher = WorkspaceCipher::from_root(&[22; 32], None).unwrap();
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        connect(&mut tx, socket).await;
        let req = Operation {
            source: "reg:start",
            device: "d",
            actor: "user",
            op: "start",
            socket,
            args: &json!({"engine":"pi","cwd":"/demo"}),
            via: None,
            timeout: 30000,
        };
        let Reservation::New(op) = tx.cli_reserve(&req, &cipher).await.unwrap() else {
            panic!()
        };
        tx.commit().await.unwrap();
        let reply = json!({"type":"cli.reply","opId":op,"ok":true,"result":{"ref":"pi:sample"}});
        let record = DeviceReply {
            observation: Uuid::new_v4(),
            device: "d",
            socket,
            frame: &reply,
            cipher: &cipher,
            teams: None,
        };
        let mut lock = db.admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE app.cli_agent_ops IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *lock)
            .await
            .unwrap();
        assert!(matches!(
            store.register_result(&ctx, &f, &record).await,
            Err(CoreError::UnknownEffect)
        ));
        lock.rollback().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert_eq!(
            tx.cli_op_status(&op).await.unwrap().as_deref(),
            Some("sent")
        );
        assert!(matches!(
            tx.cli_reserve(&req, &cipher).await,
            Err(CoreError::UnknownEffect)
        ));
        tx.commit().await.unwrap();

        let first = store.register_result(&ctx, &f, &record).await.unwrap();
        assert!(first.changed && first.valid);
        let retry = store.register_result(&ctx, &f, &record).await.unwrap();
        assert!(retry.valid && retry.changed);
        let replay = DeviceReply {
            observation: Uuid::new_v4(),
            ..record
        };
        let again = store.register_result(&ctx, &f, &replay).await.unwrap();
        assert!(again.valid && !again.changed);
        assert_eq!(again.status, first.status);
        let different = DeviceReply {
            frame: &json!({"opId":op,"ok":true,"result":{"ref":"pi:wrong"}}),
            ..record
        };
        assert!(matches!(
            store.register_result(&ctx, &f, &different).await,
            Err(CoreError::Conflict)
        ));
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(
            read.cli_receipt_by_op(&op, &cipher).await.unwrap().unwrap()["key"],
            "d:pi:sample"
        );
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_agent_ops WHERE wid=app.current_wid()",
        )
        .fetch_one(read.connection())
        .await
        .unwrap();
        assert_eq!(count, 1);
    }
    isolated(run).await;
}

#[tokio::test]
async fn assistant_registration_rejects_stale_attempt_and_conflicting_receipt() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let cipher = WorkspaceCipher::from_root(&[22; 32], None).unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        connect(&mut tx, Uuid::new_v4()).await;
        tx.cli_directory("d", &directory("idle")).await.unwrap();
        tx.cli_schedule(
            "fork",
            "d:pi:sample",
            "fork-id",
            &json!({"bot":"b"}),
            0,
            &cipher,
        )
        .await
        .unwrap();
        let stale = tx
            .cli_take_task("fork", None, &cipher)
            .await
            .unwrap()
            .unwrap();
        sqlx::query("UPDATE app.cli_tasks SET updated_at=0 WHERE wid=app.current_wid() AND source_key='fork-id'").execute(tx.connection()).await.unwrap();
        let current = tx
            .cli_take_task("fork", None, &cipher)
            .await
            .unwrap()
            .unwrap();
        assert!(current.reconcile);
        tx.commit().await.unwrap();
        let ok = Ok(json!({"id":"topic-1"}));
        let ignored = CliResult {
            id: Uuid::new_v4(),
            cipher: &cipher,
            result: Completion::Task(&stale, &ok),
        };
        assert_eq!(
            store.register_result(&ctx, &f, &ignored).await,
            Err(CoreError::Conflict)
        );
        let first = CliResult {
            id: Uuid::new_v4(),
            cipher: &cipher,
            result: Completion::Task(&current, &ok),
        };
        assert_eq!(store.register_result(&ctx, &f, &first).await, Ok(first.id));
        let second = CliResult {
            id: Uuid::new_v4(),
            cipher: &cipher,
            result: Completion::Task(&current, &ok),
        };
        assert_eq!(store.register_result(&ctx, &f, &second).await, Ok(first.id));
        let different = Ok(json!({"id":"topic-2"}));
        let mismatch = CliResult {
            id: Uuid::new_v4(),
            cipher: &cipher,
            result: Completion::Task(&current, &different),
        };
        assert_eq!(
            store.register_result(&ctx, &f, &mismatch).await,
            Err(CoreError::InputMismatch)
        );
        let mut read = store.read(&ctx).await.unwrap();
        let State::Done(saved) = read
            .cli_task_state("fork", "fork-id", &cipher)
            .await
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(saved, json!({"id":"topic-1"}));
        let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.inbound_receipt WHERE wid=app.current_wid() AND source='cli.assistance'").fetch_one(read.connection()).await.unwrap();
        assert_eq!(n, 1);
    }
    isolated(run).await;
}

#[tokio::test]
async fn restart_after_stop_success_releases_the_abandoned_owner_not_a_live_one() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let socket = Uuid::new_v4();
        connect(&mut tx, socket).await;
        tx.cli_directory("d", &directory("idle")).await.unwrap();
        let board = tx.cli_board_id("d:pi:sample").await.unwrap();
        let plan = [json!({"id":board,"version":1})];
        let source = "switch:crash";
        tx.cli_own_boards(source, &plan, Uuid::new_v4(), &[source.into()])
            .await
            .unwrap();
        let req = Operation {
            source,
            device: "d",
            actor: "user",
            op: "stop_session",
            args: &json!({"ref":"pi:sample","force":false}),
            socket,
            timeout: 30000,
            via: None,
        };
        let Reservation::New(op) = tx.cli_reserve(&req, &c).await.unwrap() else {
            panic!()
        };
        tx.cli_reply(
            "d",
            &json!({"opId":op,"ok":true,"result":{"stopped":true}}),
            &c,
        )
        .await
        .unwrap();
        assert!(tx.cli_changing(&board).await.unwrap());
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.cli_end_producer(None, now_ms() + 1).await.unwrap();
        tx.cli_recover(true, &c).await.unwrap();
        assert!(!tx.cli_changing(&board).await.unwrap());
        assert!(matches!(
            tx.cli_reserve(&req, &c).await.unwrap(),
            Reservation::Replay(_)
        ));
        tx.cli_own_boards("switch:new", &plan, Uuid::new_v4(), &["switch:new".into()])
            .await
            .unwrap();
        tx.cli_recover(false, &c).await.unwrap();
        assert!(tx.cli_changing(&board).await.unwrap());
    }
    isolated(run).await;
}

#[tokio::test]
async fn rejected_targeted_send_reuses_request_only_after_proven_non_admission() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        let key = "d:pi:sample";
        let socket = Uuid::new_v4();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        connect(&mut tx, socket).await;
        tx.cli_directory("d", &directory("running")).await.unwrap();
        let actor = "team:r:worker";
        for (req, mut body) in [
            (
                "team-steer:retry",
                json!({"actor":actor,"delivery":"steer","noQueueFallback":true}),
            ),
            (
                "retry-regenerate",
                json!({"delivery":"send","regenerate":true,"revisesMessageId":"original"}),
            ),
        ] {
            body["text"] = json!("retry me");
            body["clientMessageId"] = json!(req);
            body["requestId"] = json!(req);
            let first = tx.cli_submit(key, &body, &c).await.unwrap();
            let old = first["messageId"].as_str().unwrap();
            let op = tx
                .cli_claim_for(key, socket, Some("rpc"), &c, Some(old))
                .await
                .unwrap()
                .unwrap();
            let team = json!({"op":"send","id":req,"key":key,"actor":actor});
            if body["actor"] == actor {
                tx.cli_bind_team_effect(&team, Some(&op.id), Some(old), false)
                    .await
                    .unwrap();
            }
            tx.cli_unsent(&op.id, Uuid::new_v4(), &c).await.unwrap();
            assert!(!tx.cli_submit_once(key, &body, &c).await.unwrap().1);
            tx.cli_unsent(&op.id, socket, &c).await.unwrap();
            assert_eq!(
                tx.cli_send_receipt(key, req, req).await,
                Err(CoreError::NotFound)
            );
            let (second, created) = tx.cli_submit_once(key, &body, &c).await.unwrap();
            let fresh = second["messageId"].as_str().unwrap();
            assert!(created && fresh != old);
            if body["actor"] == actor {
                assert!(!tx.cli_team_bound(&team).await.unwrap());
                assert_eq!(
                    tx.cli_team_receipt(key, req, actor, &c).await.unwrap()["outboxId"],
                    fresh
                );
            }
            let sent = tx
                .cli_claim_for(key, socket, Some("rpc"), &c, Some(fresh))
                .await
                .unwrap()
                .unwrap();
            assert_ne!(sent.id, op.id);
            tx.cli_unsent(&op.id, socket, &c).await.unwrap();
            let result = if body["actor"] == actor {
                json!({"accepted":true})
            } else {
                json!({"started":false,"turn":1})
            };
            tx.cli_reply("d", &json!({"opId":sent.id,"ok":true,"result":result}), &c)
                .await
                .unwrap();
            let (again, created) = tx.cli_submit_once(key, &body, &c).await.unwrap();
            assert!(!created);
            assert_eq!(again["messageId"], fresh);
            assert_eq!(again["status"], "confirmed");
        }
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

#[tokio::test]
async fn expired_stop_deadline_waits_for_all_matching_receipts_before_unlocking() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let c = WorkspaceCipher::from_root(&[9; 32], None).unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let socket = Uuid::new_v4();
        connect(&mut tx, socket).await;
        tx.cli_directory("d", &directory("idle")).await.unwrap();
        let board = tx.cli_board_id("d:pi:sample").await.unwrap();
        let owner = Uuid::new_v4();
        let sources = ["switch:one".to_owned(), "switch:two".to_owned()];
        tx.cli_own_boards(
            "switch:plan",
            &[json!({"id":board,"version":1})],
            owner,
            &sources,
        )
        .await
        .unwrap();
        let mut ids = Vec::new();
        for source in &sources {
            let req = Operation {
                source,
                device: "d",
                actor: "user",
                op: "stop_session",
                args: &json!({"ref":"pi:sample","force":false}),
                socket,
                timeout: 0,
                via: None,
            };
            let Reservation::New(op) = tx.cli_reserve(&req, &c).await.unwrap() else {
                panic!()
            };
            ids.push(op);
        }
        tx.cli_end_producer(Some(owner), 0).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.cli_recover(false, &c).await.unwrap();
        let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.cli_agent_ops WHERE wid=app.current_wid() AND status='unknown' AND op='stop_session'")
            .fetch_one(tx.connection()).await.unwrap();
        assert_eq!(n, 2);
        for id in ids {
            assert!(tx.cli_changing(&board).await.unwrap());
            tx.cli_reply(
                "d",
                &json!({"opId":id,"ok":true,"result":{"stopped":true}}),
                &c,
            )
            .await
            .unwrap();
        }
        assert!(!tx.cli_changing(&board).await.unwrap());
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

#[tokio::test]
async fn change_retry_after_definitive_busy_keeps_old_receipt_and_never_retries_unknown() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        let c = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let socket = Uuid::new_v4();
        connect(&mut tx, socket).await;
        tx.cli_directory("d", &directory("idle")).await.unwrap();
        let board = tx.cli_board_id("d:pi:sample").await.unwrap();
        let plan = [json!({"id":board,"version":1})];
        for (source, op) in [
            ("lifecycle:a", "archive"),
            ("lifecycle:d", "delete"),
            ("switch:account", "stop_session"),
            ("switch:terminal:a", "stop_session"),
        ] {
            let owner = Uuid::new_v4();
            tx.cli_own_boards(source, &plan, owner, &[source.into()])
                .await
                .unwrap();
            let req = Operation {
                source,
                device: "d",
                op,
                actor: "user",
                socket,
                args: &json!({"ref":"pi:sample"}),
                via: None,
                timeout: 15000,
            };
            let Reservation::New(first) = tx.cli_reserve(&req, &c).await.unwrap() else {
                panic!()
            };
            tx.cli_reply(
                "d",
                &json!({"opId":first,"ok":false,"error":{"code":"busy"}}),
                &c,
            )
            .await
            .unwrap();
            tx.cli_end_producer(Some(owner), 0).await.unwrap();
            let second = Uuid::new_v4();
            tx.cli_own_boards(source, &plan, second, &[source.into()])
                .await
                .unwrap();
            let Reservation::New(id) = tx.cli_reserve(&req, &c).await.unwrap() else {
                panic!()
            };
            assert_ne!(id, first);
            assert!(matches!(
                tx.cli_receipt_by_op(&first, &c).await,
                Err(CoreError::Cli {
                    code: core_wire::public::CliErrorCode::Busy,
                    ..
                })
            ));
            tx.cli_reply(
                "d",
                &json!({"opId":id,"ok":false,"error":{"code":"unknown"}}),
                &c,
            )
            .await
            .unwrap();
            assert!(matches!(
                tx.cli_reserve(&req, &c).await,
                Err(CoreError::UnknownEffect)
            ));
            tx.cli_reply(
                "d",
                &json!({"opId":id,"ok":true,"result":{"stopped":true}}),
                &c,
            )
            .await
            .unwrap();
            assert!(matches!(
                tx.cli_reserve(&req, &c).await,
                Ok(Reservation::Replay(_))
            ));
            tx.cli_end_producer(Some(second), 0).await.unwrap();
        }
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn cli_directory_bulk_upserts_filters_deleted_workbenches_and_deduplicates() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SYNC_HEAD).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let socket = Uuid::new_v4();
        connect(&mut tx, socket).await;

        // Seed deleted workbenches: one matching direct session_key, one via segments.
        sqlx::query(
            "INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,deleted_at,created_at,updated_at)
             VALUES (app.current_wid(),'wb-del-direct','d:agy:del-direct','d',100,1,1),
                    (app.current_wid(),'wb-del-seg',NULL,'d',100,1,1)",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_workbench_segments(wid,workbench_id,seq,session_key,created_at)
             VALUES (app.current_wid(),'wb-del-seg',1,'d:agy:del-seg',1)",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        // Seed a stale session that should be pruned by full=true.
        tx.cli_directory(
            "d",
            &json!({"full":true,"seq":1,"removes":[],"upserts":[{
                "engine":"agy","nativeId":"stale","cwd":"/demo","configDir":"",
                "state":"stopped","title":"stale","lastActivityAt":100
            }]}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        // Build 850 sessions including two deleted keys and one duplicate key.
        let mut upserts = Vec::with_capacity(853);
        for i in 0..850 {
            upserts.push(json!({
                "engine": "agy",
                "nativeId": format!("s-{i}"),
                "cwd": "/demo",
                "configDir": "",
                "state": if i == 0 { "running" } else { "stopped" },
                "title": format!("title-{i}"),
                "lastActivityAt": 1000 + i as i64,
                "repoRoot": if i == 0 { "/demo" } else { "" },
                "createdAt": if i == 0 { json!(500) } else { Value::Null },
                "accountId": if i == 0 { json!("acc-1") } else { Value::Null },
                "forkOf": if i == 0 { json!("parent-0") } else { Value::Null },
            }));
        }
        // Duplicate key for s-0 with same cwd and omitted repoRoot/createdAt/accountId/forkOf.
        upserts.push(json!({
            "engine": "agy",
            "nativeId": "s-0",
            "cwd": "/demo",
            "configDir": "",
            "state": "waiting",
            "title": "title-0-updated",
            "lastActivityAt": 2000,
        }));
        // Two sessions belonging to deleted workbenches (must be ignored).
        upserts.push(json!({
            "engine": "agy",
            "nativeId": "del-direct",
            "cwd": "/demo",
            "configDir": "",
            "state": "stopped",
            "title": "deleted-direct",
            "lastActivityAt": 2000,
        }));
        upserts.push(json!({
            "engine": "agy",
            "nativeId": "del-seg",
            "cwd": "/demo",
            "configDir": "",
            "state": "stopped",
            "title": "deleted-seg",
            "lastActivityAt": 2000,
        }));

        let mut tx = store.write(&ctx, &f).await.unwrap();
        let removed = tx
            .cli_directory(
                "d",
                &json!({"full":true,"seq":2,"removes":[],"upserts":upserts}),
            )
            .await
            .unwrap();
        assert_eq!(removed, vec!["d:agy:stale"]);

        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND device_id='d'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(count, 850);

        let merged: (String, String, Option<String>, Option<i64>, Option<String>, bool) =
            sqlx::query_as(
                "SELECT state, title, repo_root, created_at, account_id, derived
                 FROM app.cli_agent_sessions
                 WHERE wid=app.current_wid() AND key='d:agy:s-0'",
            )
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert_eq!(
            merged,
            (
                "waiting".into(),
                "title-0-updated".into(),
                Some("/demo".into()),
                Some(500),
                Some("acc-1".into()),
                true,
            )
        );
        let idx_exists: bool = sqlx::query_scalar(
            "SELECT to_regclass('app.cli_workbench_deleted') IS NOT NULL",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert!(idx_exists, "migration 1008 partial index must be installed");
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn cli_visible_session_matters_excludes_group_scope_and_keeps_regular_sessions() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        let k_grp_direct = "d:codex:grp-lead";
        let k_grp_worker = "d:codex:grp-worker";
        let k_grp_pending = "d:codex:grp-pending";
        let k_reg_lead = "d:codex:reg-lead";
        let k_reg_worker = "d:codex:reg-worker";
        let k_regular = "d:codex:regular";
        let hash = "a".repeat(64);
        db.seed(
            &store,
            &ctx,
            &f,
            &format!(
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                 INSERT INTO app.group_cli_sessions(wid,session_key,group_id)
                   VALUES(app.current_wid(),'{k_grp_direct}','grp-1');
                 INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
                   VALUES
                     (app.current_wid(),'run-grp','{k_grp_direct}','d','group team','/demo','{{}}','active',1000,1000),
                     (app.current_wid(),'run-reg','{k_reg_lead}','d','regular team','/demo','{{}}','active',1000,1000);
                 INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
                   VALUES
                     (app.current_wid(),'w-grp-1','run-grp','worker-1','codex','d','{k_grp_worker}','/demo','ask','active',1000,1000),
                     (app.current_wid(),'w-grp-pending','run-grp','worker-2','codex','d',NULL,'/demo','ask','starting',1000,1000),
                     (app.current_wid(),'w-reg-1','run-reg','worker-1','codex','d','{k_reg_worker}','/demo','ask','active',1000,1000);
                 INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,status,created_at,updated_at)
                   VALUES
                     (app.current_wid(),'t-grp-pending','run-grp','w-grp-pending','task','spec','running',1000,1000),
                     (app.current_wid(),'t-reg-1','run-reg','w-reg-1','task','spec','running',1000,1000);
                 INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at,finished_at)
                   VALUES
                     (app.current_wid(),'op-grp-pending','d','{k_grp_pending}','start','{{}}','succeeded','team',1000,1100),
                     (app.current_wid(),'op-reg-1','d','{k_reg_worker}','start','{{}}','succeeded','team',1000,1100);
                 INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,start_op_id,status,created_at,updated_at)
                   VALUES
                     (app.current_wid(),'disp-grp-pending','t-grp-pending','w-grp-pending','op-grp-pending','starting',1000,1100),
                     (app.current_wid(),'disp-reg-1','t-reg-1','w-reg-1','op-reg-1','running',1000,1100);
                 INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
                   VALUES(app.current_wid(),'book-ws','personal','local-owner','matters-demo','事项','', 'workspace','active',1,1000,1000,'demo');
                 INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,version,book_id,page_slug,summary)
                   VALUES(app.current_wid(),'doc-1','personal','local-owner','workspace','普通事项','kb/doc-1','{hash}','{{}}','active',1000,1900,1,'book-ws','doc-1','结论');
                 INSERT INTO app.matter_pages(wid,document_id,project_key,aliases_json,open,ongoing,concluded_at,turns_json,absorbed_json,auto_version,edits_json,updated_at)
                   VALUES(app.current_wid(),'doc-1','demo','[]','待办',true,1900,'[]','[]',1,'{{}}',1900);"
            ),
        )
        .await;

        let mut tx = store.read(&ctx).await.unwrap();
        let keys = vec![
            k_grp_direct.to_owned(),
            k_grp_worker.to_owned(),
            k_grp_pending.to_owned(),
            k_reg_worker.to_owned(),
            k_regular.to_owned(),
        ];
        let (allowed, matters) = tx
            .cli_visible_session_matters("local-owner", &keys)
            .await
            .unwrap();
        assert_eq!(allowed, vec![k_reg_worker.to_owned(), k_regular.to_owned()]);
        assert_eq!(matters.len(), 1);
        assert_eq!(matters[0].document_id, "doc-1");
    })
    .await;
}
