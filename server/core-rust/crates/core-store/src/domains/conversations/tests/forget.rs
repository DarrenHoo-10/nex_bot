use super::*;
use crate::WriteTx;
use core_domain::{
    access::{Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification},
    domains::{groups as group_domain, todos::Pending, vault::VaultKey, wecom::Receiver},
    ports::Authorize,
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use uuid::Uuid;

struct Actor(Uuid, Principal);
impl GrantVerifier for Actor {
    async fn verify(&self, req: Verification<'_>, _: &core_domain::ports::Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            self.1.clone(),
            Default::default(),
            1,
            matches!(self.1, Principal::User(_)).then_some(Session {
                id: "owner".into(),
                version: 1,
            }),
        ))
    }
}

async fn actor_context(wid: Uuid, principal: Principal) -> WorkspaceContext {
    let owner = matches!(principal, Principal::User(_));
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: owner.then_some("owner".into()),
        session_version: owner.then_some(1),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "forget-test".into(),
    })
    .unwrap();
    Actor(wid, principal)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "POST",
            RouteId("/fixture"),
            &call(),
        )
        .await
        .unwrap()
}

struct GroupStub;
impl<M: Send> group_domain::Reader<crate::postgres::PgTx<M>> for GroupStub {
    fn bot<'a>(
        &'a self,
        _: &'a mut crate::postgres::PgTx<M>,
        b: &'a str,
    ) -> Pending<'a, group_domain::Bot> {
        Box::pin(async move {
            Ok(group_domain::Bot {
                name: b.into(),
                external: false,
                ready: true,
            })
        })
    }
    fn joined<'a>(
        &'a self,
        _: &'a mut crate::postgres::PgTx<M>,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, i64> {
        Box::pin(async { Ok(0) })
    }
}
impl group_domain::Runtime<crate::postgres::PgWrite> for GroupStub {
    fn pending_answers<'a>(
        &'a self,
        _: &'a mut crate::postgres::PgWrite,
        _: &'a str,
    ) -> Pending<'a, Vec<group_domain::PendingAnswer>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn membership<'a>(
        &'a self,
        _: &'a mut crate::postgres::PgWrite,
        _: &'a str,
        _: &'a str,
        _: Option<i64>,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn ancestors<'a>(
        &'a self,
        _: &'a mut crate::postgres::PgWrite,
        _: &'a str,
    ) -> Pending<'a, Vec<String>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn start<'a>(
        &'a self,
        _: &'a mut crate::postgres::PgWrite,
        _: group_domain::Delivery<'a>,
    ) -> Pending<'a, group_domain::Admission> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn task<'a>(
        &'a self,
        _: &'a mut crate::postgres::PgWrite,
        _: &'a str,
        _: &'static str,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn audit<'a>(
        &'a self,
        _: &'a mut crate::postgres::PgWrite,
        _: &'static str,
        _: &'a str,
        _: Value,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn dispatch<'a>(
        &'a self,
        _: &'a mut crate::postgres::PgWrite,
        _: &'a str,
        _: &'static str,
        _: Value,
    ) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn erase<'a>(
        &'a self,
        _: &'a mut crate::postgres::PgWrite,
        _: &'a str,
        _: bool,
    ) -> Pending<'a, Vec<String>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn cleanup<'a>(&'a self, _: &'a mut crate::postgres::PgWrite, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn public_prose(&self, text: &str) -> String {
        text.into()
    }
    fn mime(&self, _: &[u8]) -> Result<String> {
        Ok("application/octet-stream".into())
    }
    fn read_file(&self, _: &str, _: &str, _: &str) -> Result<Value> {
        Err(CoreError::Forbidden)
    }
}

#[tokio::test]
async fn pending_forget_denies_body_and_stale_publication_but_keeps_receipts() {
    isolated(|db| async move {
        let store = db.store().await;
        let c = actor_context(db.wid, Principal::User("local-owner".into())).await;
        let ext_ctx = actor_context(db.wid, Principal::ExternalBot("ext".into())).await;
        let f = c.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &c,
            &f,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
             INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
             VALUES(app.current_wid(),'b','personal','local-owner','active'),
                   (app.current_wid(),'ext','personal','local-owner','active');
             INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,signal_key_hash,created_at,updated_at)
             VALUES(app.current_wid(),'ext','grok',repeat('a',64),repeat('b',64),1,1);",
        )
        .await;
        let sent = send(&store, &c, &f, submission("frozen", "PRIVATE", None))
            .await
            .unwrap();
        let task = sent.task_id.as_deref().unwrap().to_owned();
        let conv = sent.conversation_id.clone();
        let reply = |source| Publication {
            bot: "b",
            role: "assistant",
            kind: "message",
            content: "PRIVATE",
            task: Some(&task),
            conversation: Some(&conv),
            source,
            sender: None,
        };
        let mut tx = store.write(&c, &f).await.unwrap();
        let id = tx.publish_chat_at(reply("answer:r1"), 0).await.unwrap();
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &c,
            &f,
            &format!("UPDATE app.tasks SET run_generation=1 WHERE id='{task}'"),
        )
        .await;
        let mut tx = store.write(&c, &f).await.unwrap();
        assert!(matches!(
            tx.publish_chat_at(reply("late"), 0).await,
            Err(CoreError::StaleFence)
        ));
        assert!(matches!(
            tx.publish_chat(reply("implicit")).await,
            Err(CoreError::StaleFence)
        ));
        tx.publish_chat_at(reply("current"), 1).await.unwrap();
        tx.commit().await.unwrap();
        let sel = Selection {
            bot_id: Some("b".into()),
            message_ids: vec![id.clone()],
            ..Default::default()
        };
        let mut rd = store.read(&c).await.unwrap();
        assert!(
            rd.export_messages(sel.clone(), &Local).await.unwrap()["text"]
                .as_str()
                .unwrap()
                .contains("PRIVATE")
        );
        drop(rd);

        // Seed transcript, todo, group delivery, wecom app/origin/queue, plus >64 messages
        // on the same task so forget_chat queues paged erasure and leaves plaintext in base
        // tables until drain_erasure completes.
        db.seed(
            &store,
            &c,
            &f,
            &format!(
                "UPDATE app.tasks SET status='succeeded',ended_at=created_at+1,result_summary='PRIVATE' WHERE id='{task}';
                 INSERT INTO app.transcript(wid,id,conversation_id,task_id,role,content,source_key,created_at)
                 VALUES(app.current_wid(),'tr-private','{conv}','{task}','assistant','PRIVATE','answer:r1',2);
                 INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,task_id,created_ms,conversation_id)
                 SELECT app.current_wid(),'pad'||i,'personal','b','local-owner',10+i,'assistant','message','PRIVATE','pad:'||i,'{task}',10+i,'{conv}'
                 FROM generate_series(1,66) i;
                 UPDATE app.inbox SET next_seq=80 WHERE bot_id='b';
                 INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,bot_id,title,priority,status,task_id,created_at,updated_at)
                 VALUES(app.current_wid(),'todo-f','personal','local-owner','b','敏感待办','普通','review','{task}',1,2);
                 INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at,lead_bot_id,dispatch_consent)
                 VALUES(app.current_wid(),'grp-f','群','{{}}',1,0,0,1,'b',0);
                 INSERT INTO app.group_members(wid,group_id,bot_id,position,manager)
                 VALUES(app.current_wid(),'grp-f','b',0,1);
                 INSERT INTO app.group_roots(wid,id,used,stopped,session_id,fallback_used)
                 VALUES(app.current_wid(),'root-f',0,0,'owner',0);
                 INSERT INTO app.group_messages(wid,id,group_id,root_id,sender_id,author,content,mentions,route,note,created_at,return_pending)
                 VALUES(app.current_wid(),'gm-ask','grp-f','root-f',NULL,'主人','问一句','[]','discuss','',1,0);
                 INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt)
                 VALUES(app.current_wid(),'gd-f','grp-f','root-f','gm-ask','b','reply','running','','{task}',0,1);
                 INSERT INTO app.personal_connectors(wid,id,workspace_id,owner_user_id,kind,name,enabled,version,url,transport,created_at)
                 VALUES(app.current_wid(),'wc-c','personal','local-owner','wecom','企微',1,1,'wss://example.test','http',1);
                 INSERT INTO app.personal_wecom_apps(wid,connector_id,wecom_bot_id,bot_secret,bot_id,owner_userid,receiver_generation,connection,created_at)
                 VALUES(app.current_wid(),'wc-c','wb1','enc','b','u1',1,'connected',1);
                 INSERT INTO app.personal_wecom_task_origins(wid,task_id,connector_id,bot_id,receiver_generation,chat_id,chat_type,sender_userid)
                 VALUES(app.current_wid(),'{task}','wc-c','b',1,'chat1','single','u1');
                 INSERT INTO app.wecom_queue(wid,connector_id,generation,kind,id,created_at,position)
                 VALUES(app.current_wid(),'wc-c',1,'answer','{id}',1,1) ON CONFLICT DO NOTHING;"
            ),
        )
        .await;

        // Confirm all domains can read PRIVATE before forget_chat.
        let ext_token = "a".repeat(64);
        let receiver = Receiver {
            id: "wc-c".into(),
            bot: "b".into(),
            account: "wb1".into(),
            generation: 1,
            version: 1,
        };
        let check_row = json!({"id": id, "content": "PRIVATE"});
        {
            let mut tx = store.write(&c, &f).await.unwrap();
            assert!(tx.wecom_visible(&task).await.unwrap());
            tx.wecom_allowed(&receiver, &task, Some(&check_row))
                .await
                .unwrap();
            let todos_before = tx.list_todos("local-owner", "2026-12-27").await.unwrap();
            assert_eq!(todos_before[0]["result"], "PRIVATE");
            drop(tx);
            let mut ext_rd = store.read(&ext_ctx).await.unwrap();
            assert_eq!(
                ext_rd.external_task_wait(&ext_token, &task).await.unwrap()["result"],
                "PRIVATE"
            );
        }

        let mut tx = store.write(&c, &f).await.unwrap();
        let job = tx
            .forget_chat(
                "b",
                std::slice::from_ref(&task),
                std::slice::from_ref(&conv),
                &[sent.message_id.clone(), id.clone()],
                &Local,
            )
            .await
            .unwrap()
            .expect("queued erasure job");
        tx.commit().await.unwrap();

        // Confirm erasure is still pending and plaintext still exists in base tables.
        let pending_job: (bool, i64, i64, bool) = sqlx::query_as(
            "SELECT completed_at IS NULL,
                    (SELECT count(*) FROM app.chat_erase_batch WHERE job_id=$1),
                    (SELECT count(*) FROM app.message WHERE content='PRIVATE'),
                    (SELECT result_summary='PRIVATE' FROM app.tasks WHERE id=$2)
             FROM app.message_deletion_jobs WHERE id=$1",
        )
        .bind(&job)
        .bind(&task)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(pending_job.0, "job must not complete before drain_erasure");
        assert!(pending_job.1 > 0, "erase batches must remain pending");
        assert!(pending_job.2 >= 69, "plaintext must still sit in app.message");
        assert!(pending_job.3, "plaintext must still sit in app.tasks");

        // Receipts survive, late publications on forgotten task fail, new turn stays visible.
        let again = send(&store, &c, &f, submission("frozen", "PRIVATE", None))
            .await
            .unwrap();
        assert_eq!(again.message_id, sent.message_id);
        let mut tx = store.write(&c, &f).await.unwrap();
        assert_eq!(tx.publish_chat_at(reply("answer:r1"), 0).await.unwrap(), id);
        assert!(matches!(
            tx.publish_chat_at(reply("too-late"), 1).await,
            Err(CoreError::StaleFence)
        ));
        tx.commit().await.unwrap();
        let new = send(&store, &c, &f, submission("later", "PUBLIC", None))
            .await
            .unwrap();
        assert_eq!(new.conversation_id, conv);

        // 1. 历史 & 2. 搜索 & 3. 导出 & 4. 待办
        let mut rd = store.read(&c).await.unwrap();
        let page = rd
            .chat_messages(
                History {
                    bot: "b".into(),
                    ..Default::default()
                },
                &Local,
            )
            .await
            .unwrap();
        assert!(page.to_string().contains("PUBLIC"));
        assert!(!page.to_string().contains("PRIVATE"));
        let tr = rd.transcript(&conv).await.unwrap();
        assert!(!tr.to_string().contains("PRIVATE"));
        assert_eq!(
            rd.search_history("b", &format!("message:{id}"), &Local)
                .await
                .unwrap(),
            json!([])
        );
        assert_eq!(
            rd.search_chat("PRIVATE", None, &Local).await.unwrap()["results"],
            json!([])
        );
        assert!(rd.export_messages(sel, &Local).await.is_err());
        let todos = rd.list_todos("local-owner", "2026-12-27").await.unwrap();
        assert!(!json!(todos).to_string().contains("PRIVATE"));
        assert_eq!(todos[0]["result"], "");

        // 6. 企业微信（遗忘后、清理前 wecom_answers 读不到原文，wecom_queue 已出队，wecom_visible/wecom_allowed 拦住外发）
        assert!(!rd.wecom_visible(&task).await.unwrap());
        assert!(rd.wecom_answers("wc-c", (0, 0)).await.unwrap().is_empty());
        drop(rd);
        let wecom_left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.wecom_queue WHERE wid=$1 AND kind='answer' AND id=$2",
        )
        .bind(db.wid)
        .bind(&id)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(wecom_left, 0);

        let mut tx = store.write(&c, &f).await.unwrap();
        assert!(matches!(
            tx.wecom_allowed(&receiver, &task, Some(&check_row)).await,
            Err(CoreError::Forbidden)
        ));
        assert!(matches!(
            tx.wecom_allowed(&receiver, &task, None).await,
            Err(CoreError::Forbidden)
        ));

        // 5. 群（结算不能把已遗忘任务的 result_summary 写进 group_messages）
        let key = VaultKey::from_root(&[5; 32], None).unwrap();
        let svc = crate::domains::groups::Services {
            port: &GroupStub,
            key: &key,
        };
        assert!(tx.settle_group(&svc, &task).await.unwrap());
        tx.commit().await.unwrap();
        let group_leaked: (String, i64) = sqlx::query_as(
            "SELECT (SELECT status FROM app.group_deliveries WHERE wid=$1 AND task_id=$2),
                    (SELECT count(*) FROM app.group_messages WHERE wid=$1 AND content LIKE '%PRIVATE%')",
        )
        .bind(db.wid)
        .bind(&task)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(group_leaked, ("stopped".into(), 0));

        // 7. 外部助手
        let mut ext_rd = store.read(&ext_ctx).await.unwrap();
        assert!(ext_rd.external_task_wait(&ext_token, &task).await.is_err());
    })
    .await;
}

/// Exercise the existing visibility views against the same 10,000 messages,
/// transcripts and tasks as the page regression, without disabling seqscan.
pub(super) async fn check_pending_plans(
    db: &Database,
    store: &PgStore,
    c: &WorkspaceContext,
    f: &WriteFence,
) {
    db.seed(
        store,
        c,
        f,
        "INSERT INTO app.memory_forgotten_tasks(wid,task_id)
         SELECT app.current_wid(),'unrelated-'||i FROM generate_series(1,500) i
         ON CONFLICT DO NOTHING;
         UPDATE app.transcript SET task_id='tt5000',source_key='legacy:5000' WHERE id='tr5000'",
    )
    .await;
    for table in ["memory_forgotten_tasks", "tasks", "message", "transcript"] {
        sqlx::query(&format!("ANALYZE app.{table}"))
            .execute(&db.admin)
            .await
            .unwrap();
    }
    let checks = [
        (
            "D07 history/search",
            "SELECT content FROM app.chat_visible WHERE id='m4000'",
        ),
        (
            "D08 transcript",
            "SELECT content FROM app.chat_visible_transcript WHERE id='tr5000'",
        ),
    ];
    for (name, q) in checks {
        let mut rd = store.read(c).await.unwrap();
        let plan: Value = sqlx::query_scalar(&format!("EXPLAIN (ANALYZE, FORMAT JSON) {q}"))
            .fetch_one(rd.connection())
            .await
            .unwrap();
        let root = &plan[0]["Plan"];
        let mut indexes = vec![];
        collect_indexes(root, &mut indexes);
        eprintln!(
            "visibility plan {name} indexes={indexes:?} ms={}",
            plan[0]["Execution Time"]
        );
        let mut nodes = vec![root];
        while let Some(n) = nodes.pop() {
            if matches!(
                n["Relation Name"].as_str(),
                Some("tasks" | "message" | "transcript")
            ) {
                assert_ne!(
                    n["Node Type"], "Seq Scan",
                    "{name} sequential scan of {}",
                    n["Relation Name"]
                );
            }
            nodes.extend(n["Plans"].as_array().into_iter().flatten());
        }
    }
    store.renew(c, f).await.unwrap();
}
