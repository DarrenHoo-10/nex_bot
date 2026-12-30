use super::fixture::Local;
use super::*;
use crate::{
    Store,
    postgres::{
        PgStore,
        fixture::{Database, call, isolated},
    },
    test_support::workspace,
};
use core_domain::access::{WorkspaceContext, WriteFence};
use std::time::Instant;
async fn setup(db: &Database) -> (PgStore, WorkspaceContext, WriteFence) {
    let store = db.store().await;
    let ctx = workspace(db.wid, 1).0;
    let fence = ctx.claim(&store, &call()).await.unwrap();
    db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
     INSERT INTO app.users VALUES(app.current_wid(),'fixture','active'),(app.current_wid(),'another','active');
     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','fixture','active'),(app.current_wid(),'foreign','personal','another','active')").await;
    (store, ctx, fence)
}
fn submission<'a>(key: &'a str, content: &'a str, topic: Option<&str>) -> Submission<'a> {
    Submission {
        bot: "b",
        content,
        client: key,
        session: "fixture",
        queued_model: None,
        options: Topic {
            new_conversation: topic == Some("new"),
            conversation_id: topic.filter(|id| *id != "new").map(String::from),
            ..Default::default()
        },
    }
}
async fn send(
    store: &PgStore,
    c: &WorkspaceContext,
    f: &WriteFence,
    s: Submission<'_>,
) -> Result<Sent> {
    let mut t = store.write(c, f).await?;
    let r = t.send_chat(s, &Local).await?;
    t.commit().await?;
    Ok(r)
}
#[tokio::test]
async fn lost_ack_steer_queue_edit_and_recover() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let request=||send(&store,&c,&f,submission("one","hello",None));
        let (a,b)=tokio::join!(request(),request());
        let a=a.unwrap();
        assert_eq!(a,b.unwrap());
        assert_eq!(request().await.unwrap(),a);
        assert!(send(&store,&c,&f,submission("one","changed",None)).await.is_err());
        assert!(send(&store,&c,&f,submission("one","hello",Some("new"))).await.is_err());
        let steer=send(&store,&c,&f,submission("two","引导",None)).await.unwrap();
        assert_eq!(steer.task_id,a.task_id);
        let count:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.tasks),(SELECT count(*) FROM app.message),(SELECT count(*) FROM app.runtime_input_deliveries)").fetch_one(&db.admin).await.unwrap();
        assert_eq!(count,(1,2,2));
        let first=send(&store,&c,&f,submission("topic","话题",Some("new"))).await.unwrap();
        assert_eq!(first.queued,Some(false));
        let conv=&first.conversation_id;
        let queued=send(&store,&c,&f,submission("waiting","旧内容",Some(conv))).await.unwrap();
        assert_eq!(queued.queued,Some(true));
        let positions:Vec<(String,i64)>=sqlx::query_as("SELECT client_id,legacy_seq FROM app.agent_topic_inputs ORDER BY legacy_seq")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(positions.len(),2);
        assert_eq!(positions[0].0,"topic");
        assert_eq!(positions[1].0,"waiting");
        assert!(positions[0].1<positions[1].1);
        let mut t=store.write(&c,&f).await.unwrap();
        let edited=t.edit_queued(conv,&queued.message_id,submission("edit","新内容",Some(conv)),&Local).await.unwrap();
        assert_eq!(edited.queued,Some(true));
        t.commit().await.unwrap();
        db.seed(&store,&c,&f,&format!("UPDATE app.tasks SET status='succeeded',ended_at=created_at+1 WHERE conversation_id='{conv}'")).await;
        let reopened=db.store().await;
        let fresh=workspace(db.wid,1).0;
        db.phase("RUST_ACTIVE").await;
        let new_f=fresh.claim(&reopened,&call()).await.unwrap();
        let mut t=reopened.write(&fresh,&new_f).await.unwrap();
        assert!(t.drain_chat(&Local).await.unwrap());
        assert!(!t.drain_chat(&Local).await.unwrap());
        t.commit().await.unwrap();
        let r=send(&reopened,&fresh,&new_f,submission("edit","新内容",Some(conv))).await.unwrap();
        assert!(r.task_id.is_some());
        let mut t=reopened.write(&fresh,&new_f).await.unwrap();
        t.stop_chat("b",Some(conv),Some(&r.message_id),&Local).await.unwrap();
        t.commit().await.unwrap();
        assert!(reopened.write(&c,&f).await.is_err());
        let s=Submission{bot:"foreign",..submission("denied","private",None)};
        assert!(matches!(send(&reopened,&fresh,&new_f,s).await,Err(CoreError::Forbidden)));
        assert!(db.other.read(&fresh).await.is_err());
    }).await;
}
#[tokio::test]
async fn export_forward_and_forget_are_ordered_and_atomic() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let a = send(&store, &c, &f, submission("a", "第一行机密", None))
            .await
            .unwrap();
        let b = send(&store, &c, &f, submission("b", "第二行", None))
            .await
            .unwrap();
        let sel = Selection {
            bot_id: Some("b".into()),
            target_bot_id: Some("b".into()),
            mode: "merged".into(),
            client_id: "copy".into(),
            message_ids: vec![b.message_id.clone(), a.message_id.clone()],
            ..Default::default()
        };
        let mut read = store.read(&c).await.unwrap();
        let out = read.export_messages(sel.clone(), &Local).await.unwrap();
        let body = out["text"].as_str().unwrap();
        assert!(body.find("第一").unwrap() < body.find("第二").unwrap());
        drop(read);
        let mut tx = store.write(&c, &f).await.unwrap();
        for _ in 0..2 {
            tx.message_action("forward", sel.clone(), &Local)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        let mut r = store.read(&c).await.unwrap();
        assert_eq!(
            r.search_chat("机密", None, &Local).await.unwrap()["results"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let mut tx = store.write(&c, &f).await.unwrap();
        let result = tx
            .message_action("delete", sel.clone(), &Local)
            .await
            .unwrap();
        assert!(result["jobId"].is_string());
        tx.commit().await.unwrap();
        let mut r = store.read(&c).await.unwrap();
        assert_eq!(
            r.search_chat("机密", None, &Local).await.unwrap()["results"],
            json!([])
        );
        assert!(
            !r.transcript(&a.conversation_id)
                .await
                .unwrap()
                .to_string()
                .contains("机密")
        );
        assert!(r.export_messages(sel, &Local).await.is_err());
    })
    .await;
}

#[tokio::test]
async fn large_history_limits_pages_and_preserves_sqlite_like() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let first=send(&store,&c,&f,submission("new","开始",Some("new"))).await.unwrap();
        let conv=&first.conversation_id;
        for batch in 0..125{
            if batch%4==0{store.renew(&c,&f).await.unwrap();}
            let begin=2+batch*80;
            db.seed(&store,&c,&f,&format!("INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms,conversation_id)
            SELECT app.current_wid(),'m'||i,'personal','b','fixture',i,'assistant','message',
             CASE WHEN i IN (20,9000) THEN '汉字_%ABC' ELSE '普通中文'||i END,'legacy:'||i,100,'{conv}' FROM generate_series({begin},{}) i;
            INSERT INTO app.transcript(wid,id,conversation_id,role,content,source_key,created_at)
            SELECT app.current_wid(),'tr'||i,'{conv}','assistant','历史'||i,'saved:'||i,100 FROM generate_series({begin},{}) i;
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at,workspace_id)
            SELECT app.current_wid(),'tt'||i,'b','fixture','{conv}','succeeded',100,101,101,'personal' FROM generate_series({begin},{}) i;
            UPDATE app.inbox SET next_seq={} WHERE bot_id='b'",begin+79,begin+79,begin+79,begin+80)).await;
        }
        // Keep the production read role and RLS. Report only node types
        // and row counts, never predicates with user data or identifiers.
        for analyzed in [false,true] {
            if analyzed {
                sqlx::query("ANALYZE app.message").execute(&db.admin).await.unwrap();
            }
            let mut r=store.read(&c).await.unwrap();
            let plan:Value=sqlx::query_scalar("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
                SELECT m.* FROM app.chat_visible m WHERE m.bot_id=$1 AND m.seq<$2 AND m.seq>$3
                  AND ($4::bigint IS NULL OR m.created_at<=$4) AND m.conversation_id=$5
                ORDER BY m.seq DESC LIMIT 41")
                .bind("b").bind(MAX_SEQ).bind(-1_i64).bind(now()).bind(conv)
                .fetch_one(r.connection()).await.unwrap();
            let root=&plan[0]["Plan"];
            assert_eq!(root["Actual Rows"],41);
            let mut indexes=Vec::new();
            collect_indexes(root,&mut indexes);
            eprintln!("D07 page plan analyzed={analyzed} rows={} indexes={indexes:?} ms={}",root["Actual Rows"],plan[0]["Execution Time"]);
            if analyzed {
                assert!(bounded_message_page(root));
            }
        }
        forget::check_pending_plans(&db,&store,&c,&f).await;
        macro_rules! measured {($name:literal,$r:ident.$method:ident($($arg:expr),*))=>{{let mut $r=store.read(&c).await.unwrap();let t=Instant::now();let v=$r.$method($($arg),*).await.unwrap();eprintln!("D07 10001 {} {:?}",$name,t.elapsed());v}}}
        let page=measured!("window",r.chat_messages(History{bot:"b".into(),conversation_id:Some(conv.clone()),before:Some(MAX_SEQ.to_string()),at:Some(now().to_string()),view:Some("window".into()),..Default::default()},&Local));
        assert_eq!(page["messages"][0]["seq"],9962);
        assert_eq!(page["hasOlder"],true);
        let around=measured!("around",r.chat_messages(History{bot:"b".into(),around:Some("m5000".into()),..Default::default()},&Local));
        assert_eq!(around["messages"][40]["seq"],5000);
        let found=measured!("search",r.search_chat("汉字_%abc",None,&Local));
        assert_eq!(found["results"][0]["id"],"m9000");
        assert_eq!(found["results"][1]["id"],"m20");
        assert_eq!(found["results"].as_array().unwrap().len(),2);
        // A page boundary is the last returned storage position. It is
        // independent of both message seq and the number of rows returned.
        let first_page=measured!("search-page",r.search_chat("普通中文",None,&Local));
        let before=first_page["nextBefore"].as_i64().unwrap();
        let key:i64=sqlx::query_scalar("SELECT legacy_seq FROM app.message WHERE id='m9952'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(before,key);
        let second_page=measured!("search-continuation",r.search_chat("普通中文",Some(&before.to_string()),&Local));
        assert_eq!(second_page["results"][0]["id"],"m9951");
        let hist=measured!("history",r.search_history("b","文",&Local));
        assert_eq!(hist.as_array().unwrap().len(),10);
        let topics=measured!("topics",r.topics("b",false,None));
        assert_eq!(topics["topics"][0]["message_count"],10001);
        assert_eq!(measured!("tasks",r.topic_tasks("b",conv))["tasks"].as_array().unwrap().len(),10001);
        measured!("destinations",r.destinations(&Local));
        assert_eq!(measured!("transcript",r.transcript(conv))["messages"].as_array().unwrap().len(),10001);
        measured!("context",r.context_usage("b",Some(conv),&Local));
        store.renew(&c,&f).await.unwrap();
        let mut tx=store.write(&c,&f).await.unwrap();
        let t=Instant::now();
        assert!(!tx.drain_chat(&Local).await.unwrap());
        eprintln!("D07 10001 recovery {:?}",t.elapsed());
        drop(tx);
        // Same predicate, same bot. Only the conversation selectivity
        // changes compared with the one-topic population above.
        db.seed(&store,&c,&f,"INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
            VALUES(app.current_wid(),'sparse','b','fixture','open','personal');
            INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms,conversation_id)
            SELECT app.current_wid(),'s'||i,'personal','b','fixture',10001+i,'assistant','message','page','s:'||i,100,'sparse'
            FROM generate_series(1,50) i;
            UPDATE app.inbox SET next_seq=10052 WHERE bot_id='b'").await;
        sqlx::query("ANALYZE app.message").execute(&db.admin).await.unwrap();
        let mut r=store.read(&c).await.unwrap();
        let plan:Value=sqlx::query_scalar("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
            SELECT m.* FROM app.chat_visible m WHERE m.bot_id=$1 AND m.seq<$2 AND m.seq>$3
              AND ($4::bigint IS NULL OR m.created_at<=$4) AND m.conversation_id=$5
            ORDER BY m.seq DESC LIMIT 41")
            .bind("b").bind(MAX_SEQ).bind(-1_i64).bind(now()).bind("sparse")
            .fetch_one(r.connection()).await.unwrap();
        let mut indexes=Vec::new();
        collect_indexes(&plan[0]["Plan"],&mut indexes);
        eprintln!("D07 sparse 50/10051 page indexes={indexes:?} ms={}",plan[0]["Execution Time"]);
        assert_eq!(plan[0]["Plan"]["Actual Rows"],41);
        assert!(bounded_message_page(&plan[0]["Plan"]));
    }).await;
}

#[tokio::test]
async fn topic_tombstone_rejects_late_drains_and_scrubs_attached_context() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let sent=send(&store,&c,&f,submission("new","遗忘标记",Some("new"))).await.unwrap();
        let conv=&sent.conversation_id;
        let task=sent.task_id.as_deref().unwrap();
        send(&store,&c,&f,submission("waiting","遗忘标记",Some(conv))).await.unwrap();
        db.seed(&store,&c,&f,&format!("INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms)
            SELECT wid,conversation_id,1,'answer',event_id,1,'assistant','{{\"content\":[{{\"type\":\"text\",\"text\":\"遗忘标记\"}}]}}',100 FROM app.session_event WHERE conversation_id='{conv}' AND seq=0;
            INSERT INTO app.chat_provenance VALUES(app.current_wid(),'{conv}','answer','{task}');
            INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms)
            VALUES(app.current_wid(),'{conv}',2,'summary','answer',1,'summary','{{\"from\":1,\"through\":1,\"content\":[{{\"type\":\"text\",\"text\":\"遗忘标记\"}}]}}',101);
            UPDATE app.session_branch SET head_id='summary' WHERE conversation_id='{conv}';
            INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,model,pending_input_ids,summary_id)
              VALUES(app.current_wid(),'{conv}',2,'summary','mock','{{}}','summary')")).await;
        let mut tx=store.write(&c,&f).await.unwrap();
        for _ in 0..2{
            assert_eq!(tx.delete_topic("b",conv,&Local).await.unwrap()["deleted"],true);
        }
        tx.commit().await.unwrap();
        let mut tx=store.write(&c,&f).await.unwrap();
        assert!(!tx.drain_chat(&Local).await.unwrap());
        let remains:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.session_event WHERE payload::text LIKE '%遗忘标记%')
          OR EXISTS(SELECT FROM app.agent_topic_inputs WHERE content='遗忘标记')
          OR EXISTS(SELECT FROM app.message WHERE content='遗忘标记')
          OR EXISTS(SELECT FROM app.conversation_inputs WHERE content_json LIKE '%遗忘标记%')
          OR EXISTS(SELECT FROM app.transcript WHERE content='遗忘标记')").fetch_one(tx.connection()).await.unwrap();
        assert!(!remains);
        let revoked:(i64,String,Vec<String>)=sqlx::query_as("SELECT c.through,e.kind,ARRAY(SELECT jsonb_array_elements_text(e.payload->'event_ids')) FROM app.session_checkpoint c
           JOIN app.session_event e ON e.conversation_id=c.conversation_id AND e.event_id=c.branch_head
           WHERE c.conversation_id=$1 ORDER BY c.through DESC LIMIT 1").bind(conv).fetch_one(tx.connection()).await.unwrap();
        assert_eq!(revoked,(3,"redaction".into(),vec!["answer".into(),"summary".into()]));
    }).await
}

#[tokio::test]
async fn admission_pins_only_the_target_inbox_and_allows_export() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let mut seed = store.write(&c, &f).await.unwrap();
        seed.lock_inbox("b").await.unwrap();
        seed.commit().await.unwrap();
        let available = || async {
            sqlx::query(
                "SELECT 1 FROM app.inbox WHERE wid=$1 AND bot_id='b' FOR UPDATE SKIP LOCKED",
            )
            .bind(db.wid)
            .fetch_optional(&db.admin)
            .await
            .unwrap()
            .is_some()
        };
        let mut tx = store.write(&c, &f).await.unwrap();
        let accepted = tx
            .send_chat(submission("test", "public", None), &Local)
            .await
            .unwrap();
        assert!(!available().await);
        tx.commit().await.unwrap();
        assert!(available().await);
        let mut tx = store.write(&c, &f).await.unwrap();
        tx.lock_inbox("b").await.unwrap();
        sqlx::query("SELECT id FROM app.message FOR UPDATE")
            .execute(tx.connection())
            .await
            .unwrap();
        let mut read = store.read(&c).await.unwrap();
        let s = Selection {
            bot_id: Some("b".into()),
            message_ids: vec![accepted.message_id],
            ..Default::default()
        };
        assert!(
            read.export_messages(s.clone(), &Local).await.unwrap()["text"]
                .as_str()
                .unwrap()
                .contains("public")
        );
        assert!(
            read.export_messages(
                Selection {
                    bot_id: Some("foreign".into()),
                    ..s.clone()
                },
                &Local
            )
            .await
            .is_err()
        );
        assert!(
            read.export_messages(
                Selection {
                    group_id: Some("unrelated".into()),
                    ..s
                },
                &Local
            )
            .await
            .is_err()
        );
        assert!(
            read.search_history("foreign", "public", &Local)
                .await
                .is_err()
        );
        let read_only: bool =
            sqlx::query_scalar("SELECT current_setting('transaction_read_only')='on'")
                .fetch_one(read.connection())
                .await
                .unwrap();
        assert!(read_only);
        let before: i64 = sqlx::query_scalar("SELECT count(*) FROM app.outbox")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        drop(read);
        tx.commit().await.unwrap();
        assert_eq!(before, 0);
    })
    .await;
}

mod locking;

#[tokio::test]
async fn imported_retry_restores_override_and_legacy_request_hash() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        for (default, status) in [(false, "failed"), (true, "cancelled")] {
            let original = send(&store, &c, &f, submission(status, "retry", Some("new")))
                .await
                .unwrap();
            let task = original.task_id.unwrap();
            let conv = original.conversation_id;
            let selection = core_wire::domains::models::Selection {
                connection_id: "legacy".into(),
                provider: "fixture".into(),
                endpoint: "local".into(),
                model: "override".into(),
                reasoning: "off".into(),
                bot_default: default,
            };
            let mut tx = store.write(&c, &f).await.unwrap();
            tx.remember_selection(&task, &selection).await.unwrap();
            sqlx::query("UPDATE app.tasks SET status=$2,ended_at=created_at+1 WHERE id=$1")
                .bind(&task)
                .bind(status)
                .execute(tx.connection())
                .await
                .unwrap();
            if default {
                sqlx::query("UPDATE app.chat_dispatch SET selection='{}' WHERE task_id=$1")
                    .bind(&task)
                    .execute(tx.connection())
                    .await
                    .unwrap();
            } else {
                sqlx::query("DELETE FROM app.chat_dispatch WHERE task_id=$1")
                    .bind(&task)
                    .execute(tx.connection())
                    .await
                    .unwrap();
            }
            tx.commit().await.unwrap();
            let client = format!("again-{status}");
            let mut tx = store.write(&c, &f).await.unwrap();
            let accepted = tx
                .retry_topic("b", &conv, &task, &client, "fixture", &Local)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let mut tx = store.write(&c, &f).await.unwrap();
            assert_eq!(
                tx.retry_topic("b", &conv, &task, &client, "fixture", &Local)
                    .await
                    .unwrap(),
                accepted
            );
            let (digest, saved): (String, Value) = sqlx::query_as(
                "SELECT request_hash,model_selection_json::jsonb
                FROM app.agent_topic_inputs WHERE client_id=$1",
            )
            .bind(client)
            .fetch_one(tx.connection())
            .await
            .unwrap();
            let options = Topic {
                conversation_id: Some(conv),
                model_selection: (!default).then(|| json!(selection)),
                ..Default::default()
            };
            assert_eq!(digest, topic_hash("retry", &options).unwrap());
            assert_eq!(
                saved["model"],
                if default { "loopback" } else { "override" }
            );
        }
    })
    .await;
}

mod batches;

#[tokio::test]
async fn history_entry_projects_withdrawals_and_omits_group_executions() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let sent=send(&store,&c,&f,submission("proof","test",Some("new"))).await.unwrap();
        let conv=&sent.conversation_id;
        db.seed(&store,&c,&f,&format!(r#"
            INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms)
            SELECT wid,conversation_id,1,'req',event_id,1,'tool_request',
              '{{"callId":"call","providerId":"p","name":"f","arguments":{{}}}}',1 FROM app.session_event
              WHERE conversation_id='{conv}' AND seq=0;
            INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms)
              VALUES(app.current_wid(),'{conv}',2,'res','req',1,'tool_result',
                '{{"callId":"call","outcome":"succeeded","result":{{"text":"完整原文"}},"media":[]}}',2),
              (app.current_wid(),'{conv}',3,'old','res',1,'notice','{{"role":"user","content":[{{"type":"text","text":"gone"}}]}}',3),
              (app.current_wid(),'{conv}',4,'edited','old',1,'excerpt','{{"target_id":"old","content":[{{"type":"text","text":"gone"}}]}}',4),
              (app.current_wid(),'{conv}',5,'summary','edited',1,'summary','{{"from":1,"through":2,"history_through":3,"content":[{{"type":"text","text":"gone"}}]}}',5),
              (app.current_wid(),'{conv}',6,'mask','summary',1,'redaction','{{"event_ids":["old"],"reason":"deleted","privacy_epoch":1}}',6);
            INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,model,pending_input_ids,privacy_epoch)
                VALUES(app.current_wid(),'{conv}',6,'mask','mock','{{}}',1);
        "#)).await;
        let mut read=store.read(&c).await.unwrap();
        for key in ["entry:old","entry:edited","entry:summary"] {
            assert_eq!(read.search_history("b",key,&Local).await.unwrap(),json!([]));
        }
        let result=read.search_history("b","entry:res",&Local).await.unwrap();
        assert_eq!(result[0]["content"],r#"{"text":"完整原文"}"#);
        drop(read);
        // Older deliveries can predate the execution origin table.
        db.seed(&store,&c,&f,"INSERT INTO app.group_roots VALUES(app.current_wid(),'root',0,0,'fixture',0);
            INSERT INTO app.native_groups VALUES(app.current_wid(),'g','group','',1,0,0,0,NULL,NULL);
            INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
              VALUES(app.current_wid(),'m','g','root','tester','group','[]','direct','',0,0);
            INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt)
              SELECT wid,'d','g','root','m','b','reply','done','',id,0,1 FROM app.tasks").await;
        assert_eq!(store.read(&c).await.unwrap().search_history("b","entry:res",&Local).await.unwrap(),json!([]));
        db.seed(&store,&c,&f,"DELETE FROM app.group_deliveries WHERE id='d';
            INSERT INTO app.group_task_origins SELECT wid,id,'root','dissolved',1 FROM app.tasks").await;
        assert_eq!(store.read(&c).await.unwrap().search_history("b","entry:res",&Local).await.unwrap(),json!([]));
    }).await;
}

// Several indexes can satisfy this page. Check the executed message
// scan itself, so an index on a visibility subquery cannot mask a scan
// of the entire inbox. The sparse fixture has only 50 matching rows.
fn bounded_message_page(node: &Value) -> bool {
    let loops = node["Actual Loops"].as_u64().unwrap_or(0);
    if node["Relation Name"] == "message" && loops > 0 {
        let visited = (node["Actual Rows"].as_u64().unwrap()
            + node["Rows Removed by Filter"].as_u64().unwrap_or(0)
            + node["Rows Removed by Index Recheck"].as_u64().unwrap_or(0))
            * loops;
        eprintln!("D07 message page inspected {visited} rows");
        return matches!(
            node["Node Type"].as_str(),
            Some("Index Scan" | "Index Only Scan" | "Bitmap Heap Scan")
        ) && visited <= 50;
    }
    node["Plans"]
        .as_array()
        .is_some_and(|plans| plans.iter().any(bounded_message_page))
}

fn collect_indexes<'a>(node: &'a Value, out: &mut Vec<&'a str>) {
    if let Some(name) = node["Index Name"].as_str() {
        out.push(name);
    }
    if let Some(plans) = node["Plans"].as_array() {
        for child in plans {
            collect_indexes(child, out)
        }
    }
}

mod forget;
mod history_plans;
