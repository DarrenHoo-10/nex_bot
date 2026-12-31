use super::*;
use crate::domains::routines::WorkflowBatch;
use crate::postgres::PgStore;
use core_domain::access::WriteFence;
use std::time::Duration;

pub(super) async fn setup(db: &Database) -> (PgStore, WorkspaceContext, WriteFence) {
    let ctx = context(db.wid).await;
    let store = db.store().await;
    let fence = ctx.claim(&store, &call()).await.expect("claim");
    db.seed(&store, &ctx, &fence, SEED).await;
    db.seed(&store,&ctx,&fence,"INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at) VALUES(app.current_wid(),'d','muse',repeat('f',64),1,1);
    INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at,lead_bot_id)
    SELECT app.current_wid(),g,g,'{}',1,0,0,1,'b' FROM unnest(ARRAY['one','two']) g;
    INSERT INTO app.group_members(wid,group_id,bot_id,position,manager)
    SELECT app.current_wid(),g,id,p,0 FROM unnest(ARRAY['one','two']) g CROSS JOIN (VALUES ('b',1),('d',2),('c',3)) x(id,p);
    INSERT INTO app.group_roots VALUES(app.current_wid(),'root',0,0,'owner',0);
    INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
    VALUES(app.current_wid(),'old','one','root','owner','ask','[]','quiet','',1,0);
    INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) SELECT app.current_wid(),'conv'||t,'b','local-owner','open' FROM unnest(ARRAY['t','t2','t3','late']) t;
    INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
    SELECT app.current_wid(),t,'b','local-owner','conv'||t,'running',1,100 FROM unnest(ARRAY['t','t2','t3','late']) t;").await;
    (store, ctx, fence)
}

#[tokio::test]
async fn group_results_claim_once_and_only_the_current_round_reaches_the_lead() {
    isolated(|db| async move {
        let (store, ctx, fence) = setup(&db).await;
        let port = Adapter::default();
        let key = VaultKey::from_root(&[1; 32], None).unwrap();
        let svc = Services { key: &key, port: &port };
        db.seed(&store, &ctx, &fence, "
            UPDATE app.native_groups SET dispatch_consent=1 WHERE wid=app.current_wid() AND id='one';
            INSERT INTO app.group_messages(wid,id,group_id,root_id,sender_id,author,content,mentions,route,note,created_at,return_pending)
              VALUES(app.current_wid(),'card','one','root','b','b','开始：修复','[]','quiet','',2,0);
            INSERT INTO app.group_cli_sessions VALUES(app.current_wid(),'dev:pi:group','one'),(app.current_wid(),'dev:pi:other','two');
            INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at,group_id,group_root_id,group_message_id)
              VALUES(app.current_wid(),'dispatch','b','dev:pi:group','修复','running',10,1,1,'one','root','card');").await;
        let mut sent = 10_i64;
        for (status, reason, has_result, notify) in [
            ("cancelled", "end", true, false),
            ("cancelled", "interrupted", false, false),
            ("cancelled", "interrupted", true, true),
            ("reviewing", "error", true, true),
            ("accepted", "end", true, true),
            ("failed", "error", true, true),
            ("completed", "end", true, true),
        ] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            sent += 1;
            let row: Value = sqlx::query_scalar(
                "UPDATE app.bot_cli_dispatches d SET status=$2,result_reason=$3,sent_at=$4,
                   result_at=CASE WHEN $5 THEN $4::bigint+1 END,result_text='internal-result',delivered_at=NULL,delivery_attempts=0
                 WHERE wid=$1 AND id='dispatch' RETURNING to_jsonb(d)"
            ).bind(db.wid).bind(status).bind(reason).bind(sent).bind(has_result)
                .fetch_one(tx.connection()).await.unwrap();
            assert_eq!(tx.queue_group_dispatch(&port, &row).await.unwrap(), notify);
            assert!(!tx.queue_group_dispatch(&port, &row).await.unwrap());
            let mut probe = json!({"id":"dispatch","botId":"b","rootId":"root","sentAt":sent});
            assert_eq!(tx.team_group_dispatch("one", "current-review", &probe).await.unwrap(), notify);
            assert!(!tx.team_group_dispatch("two", "current-review", &probe).await.unwrap());
            probe["botId"] = json!("c");
            assert!(!tx.team_group_dispatch("one", "current-review", &probe).await.unwrap());
            probe["botId"] = json!("b");
            probe["sentAt"] = json!(sent - 1);
            assert!(!tx.team_group_dispatch("one", "current-review", &probe).await.unwrap());
            assert!(!tx.team_group_dispatch("one", "has-open", &Value::Null).await.unwrap());
            if !notify {
                tx.commit().await.unwrap();
                continue;
            }
            tx.drain_groups(&svc, false).await.unwrap();
            let (bot, input) = port.dispatch_inputs.lock().unwrap().pop().unwrap();
            assert_eq!(bot, "b");
            assert!(input.contains("internal-result") && input.contains(reason));
            assert!(input.contains("dev:pi:group") && input.contains(r#""dispatchId":"dispatch""#));
            let expected = match status {
                "accepted" => "completed",
                "reviewing" => "failed",
                other => other,
            };
            assert!(input.contains(&format!(r#""status":"{expected}""#)));
            let task: String = sqlx::query_scalar(
                "SELECT task_id FROM app.group_deliveries WHERE wid=$1 AND dispatch_sent_at=$2 AND status='running'"
            ).bind(db.wid).bind(sent).fetch_one(tx.connection()).await.unwrap();
            let implicit = json!({"key":"dev:pi:group","text":"继续"});
            let explicit = json!({"key":"dev:pi:group","text":"继续","dispatchId":"dispatch"});
            for args in [&implicit, &explicit] {
                let permission = tx.check_group_tool(&port, &task, "cli.send", args).await;
                assert_eq!(matches!(permission, Ok(ToolPermission::Allowed)), status != "cancelled");
            }
            for args in [
                json!({"key":"dev:pi:other","dispatchId":"dispatch"}),
                json!({"key":"dev:pi:group","dispatchId":"wrong"}),
            ] {
                assert!(tx.check_group_tool(&port, &task, "cli.send", &args).await.is_err());
            }
            if status == "completed" {
                sqlx::query("UPDATE app.bot_cli_dispatches SET sent_at=sent_at+1,status='running',delivered_at=NULL WHERE wid=$1")
                    .bind(db.wid).execute(tx.connection()).await.unwrap();
                assert!(tx.check_group_tool(&port, &task, "cli.send", &implicit).await.is_err());
            }
            sqlx::query("UPDATE app.tasks SET status='succeeded',ended_at=5,result_summary='public-summary' WHERE wid=$1 AND id=$2")
                .bind(db.wid).bind(&task).execute(tx.connection()).await.unwrap();
            tx.settle_group(&svc, &task).await.unwrap();
            tx.commit().await.unwrap();
        }
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let counts: (i64, i64, i64) = sqlx::query_as(
            "SELECT count(*),count(*) FILTER(WHERE status='stopped'),count(*) FILTER(WHERE status='done')
             FROM app.group_deliveries WHERE wid=$1 AND dispatch_id='dispatch'"
        ).bind(db.wid).fetch_one(tx.connection()).await.unwrap();
        assert_eq!(counts, (5, 1, 4));
        let leaked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.group_messages WHERE wid=$1 AND (content LIKE '%internal-result%' OR content LIKE '%dev:pi:group%'))"
        ).bind(db.wid).fetch_one(tx.connection()).await.unwrap();
        assert!(!leaked);
        tx.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn ordinary_group_turn_needs_explicit_id_and_replacement_fences_queued_result() {
    isolated(|db| async move {
        let (store, ctx, fence) = setup(&db).await;
        let port = Adapter::default();
        let key = VaultKey::from_root(&[1; 32], None).unwrap();
        let svc = Services { key: &key, port: &port };
        db.seed(&store, &ctx, &fence, "
            UPDATE app.native_groups SET dispatch_consent=1 WHERE wid=app.current_wid() AND id='one';
            INSERT INTO app.group_cli_sessions VALUES(app.current_wid(),'dev:pi:group','one');
            INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt)
              VALUES(app.current_wid(),'source','one','root','old','b','reply','running','','t',0,1);
            INSERT INTO app.group_task_origins VALUES(app.current_wid(),'t','root','one',1);
            INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at,group_id,group_root_id,group_message_id,result_at,result_reason)
              VALUES(app.current_wid(),'dispatch','b','dev:pi:group','修复','completed',10,1,11,'one','root','old',11,'end');").await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let row: Value = sqlx::query_scalar("SELECT to_jsonb(d) FROM app.bot_cli_dispatches d WHERE wid=$1")
            .bind(db.wid).fetch_one(tx.connection()).await.unwrap();
        assert!(tx.queue_group_dispatch(&port, &row).await.unwrap());
        let mut args = json!({"key":"dev:pi:group","text":"继续"});
        assert!(tx.check_group_tool(&port, "t", "cli.send", &args).await.is_err());
        args["dispatchId"] = json!("dispatch");
        assert!(matches!(tx.check_group_tool(&port, "t", "cli.send", &args).await,
            Ok(ToolPermission::Allowed)));
        sqlx::query("INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at,group_id,group_root_id,group_message_id)
                VALUES($1,'new','b','dev:pi:group','替代','cancelled',12,12,13,'one','root','old')")
            .bind(db.wid).execute(tx.connection()).await.unwrap();
        assert!(tx.check_group_tool(&port, "t", "cli.send", &args).await.is_err());
        tx.cancel_deliveries(&port, "one", None, None, Some("source")).await.unwrap();
        tx.drain_groups(&svc, false).await.unwrap();
        let state: String = sqlx::query_scalar("SELECT status FROM app.group_deliveries WHERE wid=$1 AND dispatch_id='dispatch'")
            .bind(db.wid).fetch_one(tx.connection()).await.unwrap();
        assert_eq!(state, "stopped");
        assert!(port.dispatch_inputs.lock().unwrap().is_empty());
        tx.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn source_cli_labels_protect_cross_group_send() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[1; 32], None).expect("key");
        let svc = Services {
            key: &key,
            port: &p,
        };
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        tx.bind_group_session("private-session", "one")
            .await
            .expect("cli");
        sqlx::query("INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt)
            VALUES($1,'source','one','root','old','b','reply','running','','t',0,1)").bind(db.wid).execute(tx.connection()).await.expect("source");
        sqlx::query("INSERT INTO app.group_task_origins VALUES($1,'t','root','one',1)")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .expect("origin");
        // A native delivery has no ordinary owner input or agent_task_link.
        let caller = tx.tool_caller("t").await.expect("group caller");
        assert_eq!(
            caller.source,
            core_domain::domains::runtime::source::Source::Group
        );
        assert!(caller.public);
        tx.group_tool(
            &svc,
            &json!({"id":"op","tool_name":"group.send","task_id":"t","bot_id":"b"}),
            &json!({"groupId":"two","content":"private-session","mentions":["d"]}),
            "owner",
        )
        .await
        .expect("send");
        let raw: String = sqlx::query_scalar(
            "SELECT content FROM app.group_messages WHERE wid=$1 AND group_id='two'",
        )
        .bind(db.wid)
        .fetch_one(tx.connection())
        .await
        .expect("stored");
        assert_eq!(raw, "[filtered]");
        tx.commit().await.expect("sent");
        let mut read = store.read(&ctx).await.expect("read");
        let view = read
            .read_group(&p, &svc, "history", &json!({"groupId":"two"}))
            .await
            .expect("history");
        assert!(!view.to_string().contains("private-session"));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn transfer_fences_review_consent_and_moves_only_the_live_answer() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[1; 32], None).expect("key");
        let svc = Services {
            key: &key,
            port: &p,
        };
        db.seed(&store,&ctx,&f,"INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,quote_id,route,note,created_at,return_pending)
          VALUES(app.current_wid(),'answer','one','root','owner','pending answer','[]','old','quiet','',2,0);
          INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt,dispatch_id)
          SELECT app.current_wid(),id,'one','root',message,'b',stage,status,'',task,0,1,dispatch FROM (VALUES
           ('review','old','review:1','running','t','dispatch'),('consent','old','consent:allow:1','running','t2',NULL),
           ('pending','old','review:2','queued',NULL,'dispatch'),('answer','answer','reply','running','t3',NULL)) x(id,message,stage,status,task,dispatch)").await;
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        tx.group_command(
            &svc,
            "update",
            &json!({"groupId":"one","clientId":"lead","version":1,"leadId":"c"}),
        )
        .await
        .expect("transfer");
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.tasks WHERE wid=$1 AND status='cancelled'",
        )
        .bind(db.wid)
        .fetch_one(tx.connection())
        .await
        .expect("cancelled");
        assert_eq!(count, 3);
        let moved:bool=sqlx::query_scalar("SELECT bool_and(CASE WHEN id='answer' THEN bot_id='c' AND attempt=2 AND status='queued' AND task_id IS NULL ELSE status='stopped' END) FROM app.group_deliveries WHERE wid=$1").bind(db.wid).fetch_one(tx.connection()).await.expect("new owner");
        assert!(moved);
        sqlx::query("INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt,dispatch_id)
          VALUES($1,'stale','one','root','old','b','review:late','running','','late',0,1,'x')").bind(db.wid).execute(tx.connection()).await.expect("late review");
        sqlx::query("UPDATE app.tasks SET status='succeeded',ended_at=2,result_summary='stale result' WHERE wid=$1 AND id='late'").bind(db.wid).execute(tx.connection()).await.expect("finish");
        tx.settle_group(&svc, "late").await.expect("settle");
        let status: String = sqlx::query_scalar(
            "SELECT status FROM app.group_deliveries WHERE wid=$1 AND id='stale'",
        )
        .bind(db.wid)
        .fetch_one(tx.connection())
        .await
        .expect("guard");
        assert_eq!(status, "stopped");
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn bot_retirement_queues_before_group_write_while_history_remains_readable() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[1; 32], None).expect("key");
        let svc = Services {
            key: &key,
            port: &p,
        };
        let mut archive = store.write(&ctx, &f).await.expect("archive");
        sqlx::query("SELECT id FROM app.bots WHERE wid=$1 AND id='b' FOR UPDATE")
            .bind(db.wid)
            .execute(archive.connection())
            .await
            .expect("bot lock");
        let mut writer = store.write(&ctx, &f).await.expect("writer");
        {
            let input = json!({"groupId":"one","clientId":"send","content":"hello"});
            let mut write = std::pin::pin!(writer.group_command(&svc, "send", &input));
            assert!(
                tokio::time::timeout(Duration::from_millis(50), &mut write)
                    .await
                    .is_err()
            );
            let mut read = store.read(&ctx).await.expect("snapshot");
            for op in ["get", "history", "list", "defaults", "search"] {
                read.read_group(&p, &svc, op, &json!({"groupId":"one","query":"ask"}))
                    .await
                    .expect("no writer lock");
            }
            drop(read);
            sqlx::query("UPDATE app.bots SET status='archived' WHERE wid=$1 AND id='b'")
                .bind(db.wid)
                .execute(archive.connection())
                .await
                .expect("trigger");
            archive.commit().await.expect("release");
            write.await.expect("writer proceeds");
        }
        let lead: String = sqlx::query_scalar(
            "SELECT lead_bot_id FROM app.native_groups WHERE wid=$1 AND id='one'",
        )
        .bind(db.wid)
        .fetch_one(writer.connection())
        .await
        .expect("lead");
        assert_eq!(lead, "c");
        writer.commit().await.expect("commit");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn bad_delivery_does_not_rollback_other_bot_or_delay_full_cleanup() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[1; 32], None).expect("key");
        let svc = Services {
            key: &key,
            port: &p,
        };
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        sqlx::query("INSERT INTO app.group_projection_cleanup(wid,runtime_id) SELECT $1,'cleanup:'||n FROM generate_series(1,25)n").bind(db.wid).execute(tx.connection()).await.expect("cleanup");
        for (bot, content) in [("b", "bad item"), ("c", "ok")] {
            tx.group_command(
                &svc,
                "send",
                &json!({"groupId":"one","clientId":bot,"content":content,"mentions":[bot]}),
            )
            .await
            .expect("message");
        }
        assert!(tx.drain_groups(&svc, false).await.expect("full cleanup"));
        let statuses: Vec<String> = sqlx::query_scalar(
            "SELECT status FROM app.group_deliveries WHERE wid=$1 ORDER BY legacy_seq",
        )
        .bind(db.wid)
        .fetch_all(tx.connection())
        .await
        .expect("rows");
        assert_eq!(statuses, ["failed", "running"]);
        tx.commit().await.expect("commit");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn returns_choose_a_live_local_fallback_and_continue_full_batches() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        sqlx::query("UPDATE app.native_groups SET lead_bot_id=NULL WHERE wid=$1")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .expect("old snapshot");
        sqlx::query("UPDATE app.group_messages SET return_pending=1 WHERE wid=$1")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .expect("pending");
        sqlx::query("INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,external_unread,attempt) VALUES($1,'h','one','root','old','c','handoff','done','',0,1)").bind(db.wid).execute(tx.connection()).await.expect("handoff");
        sqlx::query("INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
           SELECT $1,'pending'||n,'one','root','owner','no reply','[]','quiet','',1,1 FROM generate_series(1,24)n").bind(db.wid).execute(tx.connection()).await.expect("pending batch");
        assert!(tx.group_returns(&p).await.expect("again"));
        assert!(!tx.group_returns(&p).await.expect("last"));
        let lead: String = sqlx::query_scalar(
            "SELECT bot_id FROM app.group_deliveries WHERE wid=$1 AND stage='return'",
        )
        .bind(db.wid)
        .fetch_one(tx.connection())
        .await
        .expect("fallback");
        assert_eq!(lead, "b");
    }
    isolated(scenario).await;
}

async fn queued_workers(
    db: &Database,
    store: &crate::postgres::PgStore,
    ctx: &core_domain::access::WorkspaceContext,
    f: &core_domain::access::WriteFence,
    count: i64,
) {
    db.seed(store,ctx,f,&format!("INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
            SELECT app.current_wid(),'recover'||i,'b','local-owner','open' FROM generate_series(1,{count})i;
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
            SELECT app.current_wid(),'queued'||i,'b','local-owner','recover'||i,'queued',1,100 FROM generate_series(1,{count})i;
            INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
            SELECT app.current_wid(),'m'||i,'one','root','owner','q','[]','quiet','',1,0 FROM generate_series(1,{count})i;
            INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,external_unread,attempt,task_id)
            SELECT app.current_wid(),'d'||i,'one','root','m'||i,'b','reply','running','',0,1,'queued'||i FROM generate_series(1,{count})i ORDER BY i;")).await;
}
#[tokio::test]
async fn recover_continues_past_first_page_of_queued_workers() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[1; 32], None).expect("key");
        let svc = Services {
            key: &key,
            port: &p,
        };
        queued_workers(&db, &store, &ctx, &f, 25).await;
        for (recovery, more, total) in [(true, true, 24), (false, false, 25), (false, false, 25)] {
            let mut tx = store.write(&ctx, &f).await.expect("tx");
            assert_eq!(tx.drain_groups(&svc, recovery).await.expect("drain"), more);
            tx.commit().await.expect("commit");
            assert_eq!(p.recovered.load(Ordering::Relaxed), total);
        }
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn external_summary_matches_preview_and_respects_previous_round_upper_bound() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[2; 32], None).expect("key");
        let svc = Services {
            key: &key,
            port: &p,
        };
        db.seed(&store,&ctx,&f,"UPDATE app.group_messages SET route='discuss' WHERE wid=app.current_wid() AND id='old';
            INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending,source_task,quote_id)
            SELECT app.current_wid(),m,'one','root','author',body,'[]','discuss','',1,0,task,q FROM
            (VALUES (1,'valid','opinion','v',NULL),(2,'failed','private-failure','f',NULL),(3,'prior','prior summary','s','old'),(4,'late','late-canary','v',NULL),(5,'next','new question',NULL,'prior'),(6,'reply','next opinion','a',NULL))x(i,m,body,task,q) ORDER BY i;
            INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt)
            SELECT app.current_wid(),task,'one','root',msg,bot,stage,status,'',task,1,1 FROM
            (VALUES('v','old','b','opinion','done'),('f','old','c','opinion','failed'),('s','old','b','summary','done'),('a','next','b','respond','done'),('ext:1:delivery','next','d','summary','running')) x(task,msg,bot,stage,status);").await;
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        let msg: Value = sqlx::query_scalar(
            "SELECT to_jsonb(m) FROM app.group_messages m WHERE m.wid=$1 AND id='next'",
        )
        .bind(db.wid)
        .fetch_one(tx.connection())
        .await
        .expect("question");
        let text = tx
            .group_inbox_material(&svc, &msg, "d", 0, "summary")
            .await
            .expect("inbox");
        let k = EffectKey::new("groups.external", "ext:1:delivery:1", "d", 0).expect("key");
        assert_eq!(
            text,
            tx.external_group_material(&svc, "ext:1:delivery", &k)
                .await
                .expect("preview")
        );
        for expected in [
            "本轮发言：",
            "author [reply] next opinion",
            "缺席：c",
            "原问题：ask",
            "上一轮意见：",
            "author [valid] opinion",
            "上一轮收尾：prior summary",
        ] {
            assert!(text.contains(expected), "{expected} in {text}");
        }
        assert!(!text.contains("private-failure") && !text.contains("late-canary"));
        assert!(
            tx.group_inbox_material(&svc, &msg, "d", 999999, "summary")
                .await
                .is_err()
        );
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}
#[tokio::test]
async fn busy_delivery_stays_queued_while_sibling_commits() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[1; 32], None).expect("key");
        let svc = Services {
            key: &key,
            port: &p,
        };
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        sqlx::query("INSERT INTO app.group_projection_cleanup(wid,runtime_id) SELECT $1,'cleanup:'||n FROM generate_series(1,25)n").bind(db.wid).execute(tx.connection()).await.expect("cleanup");
        for (bot, content) in [("b", "busy item"), ("c", "ok")] {
            tx.group_command(
                &svc,
                "send",
                &json!({"groupId":"one","clientId":bot,"content":content,"mentions":[bot]}),
            )
            .await
            .expect("message");
        }
        assert!(tx.drain_groups(&svc, false).await.expect("full cleanup"));
        let statuses: Vec<String> = sqlx::query_scalar(
            "SELECT status FROM app.group_deliveries WHERE wid=$1 ORDER BY legacy_seq",
        )
        .bind(db.wid)
        .fetch_all(tx.connection())
        .await
        .expect("rows");
        assert_eq!(statuses, ["queued", "running"]);
        // A shutdown after the commit but before the caller observes its
        // result cannot turn partial progress into an error.
        let committed = tx.commit_workflow_batch(DRAIN).await;
        assert_eq!(
            committed,
            Ok(WorkflowBatch::Deferred(Duration::from_millis(250)))
        );
        let mut tx = store.write(&ctx, &f).await.expect("shutdown");
        tx.drain_groups(&svc, false).await.expect("deferred");
        assert_eq!(
            tx.commit_workflow_batch(DRAIN).await,
            Ok(WorkflowBatch::Deferred(Duration::from_millis(500)))
        );
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn concurrent_invites_append_under_the_parent_lock() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES
            (app.current_wid(),'x','local-owner','active'),(app.current_wid(),'y','local-owner','active')").await;
        let adapter = Adapter::default();
        let invite = async |bot: &str| {
            let mut tx = store.write(&ctx, &f).await?;
            let room = tx.room(&adapter, "one").await?;
            let mut ids = room.members.into_iter().map(|m| m.id).collect::<Vec<_>>();
            ids.push(bot.into());
            tx.change_members(&adapter, "one", &ids, &[]).await?;
            tx.commit().await
        };
        let (a, b) = tokio::join!(invite("x"), invite("y"));
        a.expect("first");
        b.expect("second");
        let mut read = store.read(&ctx).await.expect("read");
        let positions:Vec<i64>=sqlx::query_scalar("SELECT position FROM app.group_members WHERE wid=$1 AND group_id='one' AND bot_id IN ('x','y') ORDER BY position")
            .bind(db.wid).fetch_all(read.connection()).await.expect("positions");
        assert_eq!(positions, [4, 5]);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn recovery_retries_only_the_busy_second_page_item_after_the_third_page() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[1; 32], None).expect("key");
        let svc = Services {
            key: &key,
            port: &p,
        };
        queued_workers(&db, &store, &ctx, &f, 60).await;
        let mut holder = db.admin.begin().await.expect("holder");
        sqlx::query("SELECT FROM app.group_deliveries WHERE wid=$1 AND id='d25' FOR UPDATE")
            .bind(db.wid)
            .fetch_one(&mut *holder)
            .await
            .expect("row");
        for (expected, busy) in [(24, false), (47, true), (59, true), (59, true)] {
            let mut tx = store.write(&ctx, &f).await.expect("page");
            assert!(tx.drain_groups(&svc, true).await.expect("recover"));
            let result = tx.commit_workflow_batch(DRAIN).await;
            if busy {
                assert!(matches!(result, Ok(WorkflowBatch::Deferred(_))));
            } else {
                result.expect("commit");
            }
            assert_eq!(p.recovered.load(Ordering::Relaxed), expected);
        }
        holder.rollback().await.expect("release");
        for _ in 0..2 {
            let mut tx = store.write(&ctx, &f).await.expect("catch up");
            assert!(!tx.drain_groups(&svc, true).await.expect("recovery"));
            tx.commit_workflow_batch(DRAIN).await.expect("done");
            assert_eq!(p.recovered.load(Ordering::Relaxed), 60);
        }
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn locked_external_timeout_is_revisited_even_on_a_short_page() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let key = VaultKey::from_root(&[1; 32], None).expect("key");
        let p = Adapter::default();
        let svc = Services {
            key: &key,
            port: &p,
        };
        db.seed(&store,&ctx,&f,"INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,external_unread,attempt,task_id)
            SELECT app.current_wid(),n::text,'one','root','old','d','reply'||n,'running','',0,1,'ext:1:'||n FROM generate_series(1,2)n ORDER BY n").await;
        let mut holder = db.admin.begin().await.expect("holder");
        sqlx::query("SELECT FROM app.group_deliveries WHERE wid=$1 AND id='1' FOR UPDATE")
            .bind(db.wid)
            .fetch_one(&mut *holder)
            .await
            .expect("lock");
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        assert!(tx.drain_groups(&svc, false).await.expect("partial"));
        assert!(matches!(
            tx.commit_workflow_batch(DRAIN).await,
            Ok(WorkflowBatch::Deferred(_))
        ));
        let states: Vec<String> =
            sqlx::query_scalar("SELECT status FROM app.group_deliveries WHERE wid=$1 ORDER BY id")
                .bind(db.wid)
                .fetch_all(&db.admin)
                .await
                .expect("states");
        assert_eq!(states, ["running", "failed"]);
        holder.rollback().await.expect("release");
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        assert!(!tx.drain_groups(&svc, false).await.expect("complete"));
        tx.commit_workflow_batch(DRAIN).await.expect("committed");
        let failed: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.group_deliveries WHERE wid=$1 AND status='failed'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .expect("expired");
        assert_eq!(failed, 2);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn file_access_checks_identity_membership_and_archive_before_upload() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        assert!(matches!(
            principal(db.wid, Principal::User("local-owner".into()), false).await,
            Err(CoreError::Unauthorized)
        ));
        for (actor, session, expected) in [
            (
                Principal::User("member".into()),
                true,
                error(403, "群聊不属于此账号"),
            ),
            (
                Principal::ExternalBot("absent".into()),
                false,
                CoreError::Forbidden,
            ),
        ] {
            let other = principal(db.wid, actor, session)
                .await
                .expect("other principal");
            let mut tx = store.read(&other).await.expect("read");
            for group in ["one", "not-found"] {
                let result = tx.group_file_snapshot(&p, group, "file").await;
                assert_eq!(result.err().as_ref(), Some(&expected));
            }
        }
        let bot = principal(db.wid, Principal::ExternalBot("d".into()), false)
            .await
            .expect("external bot");
        let hash = "f".repeat(64);
        let mut tx = store.read(&bot).await.expect("read");
        assert!(
            tx.check_external_group_upload(&p, "wrong", "one")
                .await
                .is_err()
        );
        tx.check_external_group_upload(&p, &hash, "one")
            .await
            .expect("allowed");
        drop(tx);
        db.seed(&store,&ctx,&f,"UPDATE app.native_groups SET archived=1 WHERE wid=app.current_wid() AND id='one';
            DELETE FROM app.group_members WHERE wid=app.current_wid() AND bot_id='d' AND group_id='two'").await;
        let mut tx = store.read(&bot).await.expect("read");
        assert_eq!(
            tx.check_external_group_upload(&p, &hash, "one").await,
            Err(error(409, "群已归档"))
        );
        assert_eq!(
            tx.check_external_group_upload(&p, &hash, "two").await,
            Err(CoreError::Forbidden)
        );
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn remote_group_files_keep_membership_boundary_and_no_workspace_size_limit() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[1; 32], None).unwrap();
        let svc = Services {
            port: &p,
            key: &key,
        };
        let encrypted = key.encrypt("YWJj").unwrap();
        let digest = core_domain::legacy_digest::hash(&encrypted);
        db.seed(&store,&ctx,&f,&format!("INSERT INTO app.group_files(wid,id,group_id,message_id,session_id,name,size,mime,ciphertext,created_at,object_key,ciphertext_hash)
            VALUES(app.current_wid(),'remote','one','old','owner','old.txt',3,'text/plain','',1,'key','{digest}'),
                  (app.current_wid(),'archive','one','old','owner','existing.zip',209715200,'application/zip','local',1,NULL,NULL)")).await;
        let upload =
            PreparedUpload::prepare(&svc, &json!({"name":"new.txt","data":"dGVzdA=="})).unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.store_group_upload(&svc, "one", upload).await.unwrap();
        tx.commit().await.unwrap();
        let bot = principal(db.wid, Principal::ExternalBot("d".into()), false)
            .await
            .unwrap();
        let mut read = store.read(&bot).await.unwrap();
        let file = read.group_file_snapshot(&p, "one", "remote").await.unwrap();
        let (_, object, hash, size) = file.remote().unwrap().unwrap();
        assert_eq!((object, hash, size), ("key", digest.as_str(), 3));
        assert_eq!(file.open(&key, Some(encrypted)).unwrap()["data"], "YWJj");
        p.boundary.store(i64::MAX, Ordering::Relaxed);
        assert!(read.group_file_snapshot(&p, "one", "remote").await.is_err());
        assert!(read.group_file_snapshot(&p, "two", "remote").await.is_err());
    }
    isolated(scenario).await;
}
