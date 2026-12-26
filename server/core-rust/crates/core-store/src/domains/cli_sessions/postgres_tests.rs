use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};

const SYNC_HEAD: &str = "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())";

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
        tx.lock_workflow().await.unwrap();
        tx.cli_link("d", old_socket).await.unwrap();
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
        tx.lock_workflow().await.unwrap();
        sqlx::query(
            "UPDATE app.cli_tasks SET updated_at=0 WHERE wid=app.current_wid() AND source_key=$1",
        )
        .bind(stable)
        .execute(tx.connection())
        .await
        .unwrap();
        tx.cli_recover(true).await.unwrap();
        tx.cli_link("d", socket).await.unwrap();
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
        assert_eq!(queue["entries"][0]["status"], "sent");
        assert_eq!(queue["entries"][1]["status"], "pending");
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
        let c = WorkspaceCipher::from_root(&[19; 32], None).unwrap();
        let body = c.encrypt_json(&json!({"text":"test"})).unwrap();
        // Mix devices so an index on status and time alone would have to skip
        // unrelated receipts. Most outbox rows have left the active queue.
        for start in (1_i64..=10000).step_by(250) {
            if start % 1000 == 1 {
                store.renew_current().await.unwrap()
            }
            let mut tx = store.write(&ctx, &f).await.unwrap();
            sqlx::query("INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
 SELECT app.current_wid(),n::text,CASE WHEN n%100<10 THEN 'd' ELSE 'other-'||(n%100)::text END,
 NULL,'start','{}',CASE WHEN n%10=0 THEN 'unknown' ELSE 'succeeded' END,'test',n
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
        for name in ["cli_agent_items", "cli_agent_ops", "cli_agent_outbox"] {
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
            .fetch_all(read.connection())
            .await
            .unwrap();
        indexed(plan, "cli_agent_outbox", "cli_pending_heads");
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
        assert_eq!(tx.cli_bytes().await.unwrap(), 6);
        assert_eq!(
            tx.cli_media_quota(200 * 1024 * 1024).await,
            Err(CoreError::TooLarge)
        );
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
        assert_eq!(read.cli_bytes().await.unwrap(), 3);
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
 tx.lock_workflow().await.unwrap();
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
