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
struct Local;
#[allow(unused_variables)]
impl Hooks<PgRead, PgWrite> for Local {
    fn selection<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"model":"loopback","botDefault":true})) })
    }
    fn model<'a>(&'a self, tx: &'a mut PgRead, bot: &'a str) -> Pending<'a, Option<BotModel>> {
        Box::pin(async move { Ok(None) })
    }
    fn sync<'a>(&'a self, tx: &'a mut PgRead) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"cursor":tx.cursor().await?.0})) })
    }
    fn references<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        ids: &'a [String],
    ) -> Pending<'a, String> {
        Box::pin(async move { Ok(String::new()) })
    }
    fn change<'a>(&'a self, tx: &'a mut PgWrite, change: Change<'a>) -> Pending<'a, ()> {
        Box::pin(async move { Ok(()) })
    }
    fn destinations<'a>(&'a self, tx: &'a mut PgRead) -> Pending<'a, Vec<Value>> {
        Box::pin(async move { Ok(vec![]) })
    }
    fn episode<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<Value>> {
        Box::pin(async move { Ok(None) })
    }
    fn mark_topic<'a>(&'a self, tx: &'a mut PgWrite, conversation: &'a str) -> Pending<'a, bool> {
        Box::pin(async move { Ok(true) })
    }
    fn remove_topic<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        conversation: &'a str,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"deleted":true})) })
    }
    fn remove_image<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        message: &'a str,
        attachment: &'a str,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Err(CoreError::MissingService) })
    }
    fn group_execution<'a>(&'a self, tx: &'a mut PgRead, conv: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn external<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn external_input<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        content: &'a str,
        client: &'a str,
    ) -> Pending<'a, Sent> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn groups<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        action: &'a str,
        selection: &'a Selection,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Err(CoreError::MissingService) })
    }
    fn copy_files<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        source: &'a str,
        target: &'a str,
        content: &'a str,
    ) -> Pending<'a, String> {
        Box::pin(async move { Ok(content.into()) })
    }
}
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
        let mut tx = store.write(&c, &f).await.unwrap();
        let out = tx
            .message_action("export", sel.clone(), &Local)
            .await
            .unwrap();
        let body = out["text"].as_str().unwrap();
        assert!(body.find("第一").unwrap() < body.find("第二").unwrap());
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
        let mut tx = store.write(&c, &f).await.unwrap();
        assert!(tx.message_action("export", sel, &Local).await.is_err());
    })
    .await;
}

#[tokio::test]
async fn large_history_limits_pages_and_preserves_sqlite_like() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let first=send(&store,&c,&f,submission("new","开始",Some("new"))).await.unwrap();
        let conv=&first.conversation_id;
        for batch in 0..40{
            if batch%5==0{store.renew(&c,&f).await.unwrap();}
            let begin=2+batch*250;
            db.seed(&store,&c,&f,&format!("INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms,conversation_id)
            SELECT app.current_wid(),'m'||i,'personal','b','fixture',i,'assistant','message',
             CASE WHEN i IN (20,9000) THEN '汉字_%ABC' ELSE '普通中文'||i END,'legacy:'||i,100,'{conv}' FROM generate_series({begin},{}) i;
            INSERT INTO app.transcript(wid,id,conversation_id,role,content,source_key,created_at)
            SELECT app.current_wid(),'tr'||i,'{conv}','assistant','历史'||i,'saved:'||i,100 FROM generate_series({begin},{}) i;
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at,workspace_id)
            SELECT app.current_wid(),'tt'||i,'b','fixture','{conv}','succeeded',100,101,101,'personal' FROM generate_series({begin},{}) i;
            UPDATE app.inbox SET next_seq={} WHERE bot_id='b'",begin+249,begin+249,begin+249,begin+250)).await;
        }
        let mut r=store.read(&c).await.unwrap();
        macro_rules! measured {($name:literal,$expr:expr)=>{{let t=Instant::now();let v=$expr.await.unwrap();eprintln!("D07 10001 {} {:?}",$name,t.elapsed());v}}}
        let page=measured!("window",r.chat_messages(History{bot:"b".into(),conversation_id:Some(conv.clone()),before:Some(MAX_SEQ.to_string()),at:Some(now().to_string()),view:Some("window".into()),..Default::default()},&Local));
        assert_eq!(page["messages"][0]["seq"],9962);
        assert_eq!(page["hasOlder"],true);
        let around=measured!("around",r.chat_messages(History{bot:"b".into(),around:Some("m5000".into()),..Default::default()},&Local));
        assert_eq!(around["messages"][40]["seq"],5000);
        let found=measured!("search",r.search_chat("汉字_%abc",None,&Local));
        assert_eq!(found["results"][0]["id"],"m9000");
        assert_eq!(found["results"][1]["id"],"m20");
        assert_eq!(found["results"].as_array().unwrap().len(),2);
        let hist=measured!("history",r.search_history("b","文",&Local));
        assert_eq!(hist.as_array().unwrap().len(),10);
        let topics=measured!("topics",r.topics("b",false,None));
        assert_eq!(topics["topics"][0]["message_count"],10001);
        assert_eq!(measured!("tasks",r.topic_tasks("b",conv))["tasks"].as_array().unwrap().len(),10001);
        measured!("destinations",r.destinations(&Local));
        assert_eq!(measured!("transcript",r.transcript(conv))["messages"].as_array().unwrap().len(),10001);
        measured!("context",r.context_usage("b",Some(conv),&Local));
        drop(r);
        let mut tx=store.write(&c,&f).await.unwrap();
        let t=Instant::now();
        assert!(!tx.drain_chat(&Local).await.unwrap());
        eprintln!("D07 10001 recovery {:?}",t.elapsed());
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
            VALUES(app.current_wid(),'{conv}',2,'summary','answer',1,'summary','{{\"from\":1,\"through\":1,\"content\":[{{\"type\":\"text\",\"text\":\"遗忘标记\"}}]}}',101)")).await;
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
    }).await
}
